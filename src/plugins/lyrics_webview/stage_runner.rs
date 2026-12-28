//! Folia runs in a windowed STA of its own. The browser, all of its COM
//! callbacks, the stage HWND and their destruction stay on that same STA.
//! The player's render thread publishes only the latest geometry and flags.
//! It never sends a synchronous window message to or waits for the worker.

use super::stage_window::MenuShape;
use super::win32_com::{ComPhase, LiveWebViewCom};
use super::*;
use crate::theme::RectF;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HWND, WAIT_FAILED};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject, INFINITE};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetWindowThreadProcessId, IsChild, MsgWaitForMultipleObjectsEx, PeekMessageW,
    TranslateMessage, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, WM_QUIT,
};

type Menus = [Option<(RectF, f32, f32)>; SURFACE_COUNT];

// Parent physical pixels. Keep subpixel alignment at fractional DPI and
// avoid allocating JSON or posting a message on every native render pass.
#[derive(Clone, Copy, Default, PartialEq)]
struct Glass {
    rects: [[f32; 5]; 6],
    len: usize,
    material: StageGlassMaterial,
}

impl Glass {
    fn new(rects: &[(RectF, f32)], scale: f32, material: StageGlassMaterial) -> Self {
        // The HTML style picker can be visible independently of the native
        // rectangles. Keep its material even when those fade or become solid.
        let mut glass = Self { material, ..Self::default() };
        for &(r, radius) in rects.iter().take(glass.rects.len()) {
            let px = [r.x, r.y, r.w, r.h, radius].map(|n| n * scale);
            if scale > 0. && px.iter().all(|n| n.is_finite()) && px[2] > 0. && px[3] > 0. && px[4] >= 0. {
                glass.rects[glass.len] = px;
                glass.len += 1;
            }
        }
        glass
    }

    fn local(mut self, bounds: WebViewBounds) -> Self {
        for r in &mut self.rects[..self.len] {
            r[0] -= bounds.x as f32;
            r[1] -= bounds.y as f32;
        }
        self
    }
}

#[derive(Clone, Copy, PartialEq)]
struct View {
    bounds: WebViewBounds,
    fullscreen: bool,
    visible: bool,
    blocked: bool,
    sheet: Option<MenuShape>,
    menus: Menus,
    glass: Glass,
}

struct Mailbox {
    view: Mutex<View>,
    phase: Mutex<(ComPhase, Option<u32>)>,
    closing: Arc<AtomicBool>,
    revision: AtomicU64,
    event: OwnedHandle,
}

impl Mailbox {
    fn handle(&self) -> HANDLE {
        HANDLE(self.event.as_raw_handle() as _)
    }

    fn signal(&self) {
        self.revision.fetch_add(1, Ordering::Release);
        unsafe {
            let _ = SetEvent(self.handle());
        }
    }

    fn update(&self, apply: impl FnOnce(&mut View)) {
        let mut view = self.view.lock().unwrap_or_else(|p| p.into_inner());
        let before = *view;
        apply(&mut view);
        if *view != before {
            drop(view);
            self.signal();
        }
    }

    fn report(&self, parent: isize, phase: (ComPhase, Option<u32>)) {
        let mut current = self.phase.lock().unwrap_or_else(|p| p.into_inner());
        if *current != phase {
            *current = phase;
            drop(current);
            if !self.closing.load(Ordering::Acquire) {
                crate::app_ui::AppUi::post_ui_wake(parent as usize);
            }
        }
    }

    fn exit(&self) {
        self.closing.store(true, Ordering::Release);
        self.signal();
    }
}

struct Worker {
    inbox: Arc<Mailbox>,
    pending: Menus,
    pending_sheet: Option<MenuShape>,
    show_with_sheet: bool,
    task: std::thread::JoinHandle<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.inbox.exit();
    }
}

struct Init {
    parent: isize,
    owner_thread: u32,
    loader: PathBuf,
    directory: PathBuf,
    entry: String,
    origin: String,
    commands: SyncSender<WebViewLyricsCommand>,
    signals: Arc<StageSignals>,
    disconnect: watch::Sender<bool>,
}

fn parent_thread(parent: isize) -> u32 {
    let mut pid = 0;
    let tid = unsafe { GetWindowThreadProcessId(HWND(parent as _), Some(&mut pid)) };
    if pid == std::process::id() {
        tid
    } else {
        0
    }
}

// At most two Folia browser environments can be opening or draining at once.
// New requests are interruptible while the two previous STAs retire.
static ACTIVE_PUMPS: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(super) fn pump_count() -> usize {
    ACTIVE_PUMPS.load(Ordering::Acquire)
}
struct Permit;

impl Permit {
    fn obtain(mailbox: &Mailbox) -> Option<Self> {
        let start = Instant::now();
        while !mailbox.closing.load(Ordering::Acquire) && start.elapsed() < WEBVIEW_MOUNT_TIMEOUT {
            let active = ACTIVE_PUMPS.load(Ordering::Acquire);
            if active < 2
                && ACTIVE_PUMPS
                    .compare_exchange(active, active + 1, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                return Some(Self);
            }
            if unsafe { WaitForSingleObject(mailbox.handle(), 20) } == WAIT_FAILED {
                break;
            }
        }
        None
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        ACTIVE_PUMPS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn pump(interrupted: impl Fn() -> bool) -> Option<bool> {
    // Do not let a busy browser starve shutdown or geometry updates.
    let mut message = MSG::default();
    let mut dispatched = false;
    for _ in 0..64 {
        if interrupted() {
            return Some(true);
        }
        unsafe {
            if !PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                break;
            }
            if message.message == WM_QUIT {
                return None;
            }
            dispatched = true;
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Some(dispatched)
}

// A pending creation callback is apartment-bound too. Continue dispatching
// its cancellation before releasing COM and deleting the session directory.
fn drain_creation(live: &mut LiveWebViewCom) {
    live.stage.show(false);
    let start = Instant::now();
    while live.creation_pending() && start.elapsed() < Duration::from_secs(5) {
        if pump(|| false).is_none() {
            break;
        }
        if live.creation_pending() {
            unsafe {
                let _ = MsgWaitForMultipleObjectsEx(None, 25, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }
}

#[derive(Default)]
struct Sleep {
    requested: Option<(u32, Instant)>,
    pending: Option<win32_com::SuspendAttempt>,
    suspended: bool,
    notified: bool,
    disposing: Option<Instant>,
}

impl Sleep {
    // A finite wait is used only while hiding or waiting for a COM callback.
    // The sleeping STA blocks indefinitely on its ordinary message/event pump.
    fn sync(
        &mut self, live: &mut LiveWebViewCom, signals: &StageSignals,
    ) -> Result<Option<u32>, ()> {
        let Some(c) = signals.cycle.get() else { return Ok(None) };
        if c.failed.load(Ordering::Acquire) { return Err(()); }
        let generation = c.generation();
        let parked = generation & 1 != 0;
        if let Some(attempt) = &self.pending {
            match attempt.completed() {
                None if self.requested.is_some_and(|(_, t)| t.elapsed() < Duration::from_secs(2)) => {
                    return Ok(Some(16));
                }
                Some(true) => {
                    self.pending = None;
                    self.suspended = true;
                    c.suspended.store(true, Ordering::Release);
                    c.log("suspended");
                }
                _ => return Err(()),
            }
        }
        if !parked {
            if self.suspended {
                if !live.resume() { return Err(()); }
                self.suspended = false;
                c.suspended.store(false, Ordering::Release);
                c.log("resumed");
            }
            self.requested = None;
            self.disposing = None;
            self.notified = false;
            return Ok(None);
        }
        if self.suspended { return Ok(Some(INFINITE)); }
        if self.requested.is_none_or(|(id, _)| id != generation) {
            // Only the synthetic first layout needs Chromium's animation
            // frames. Keep its native child hidden and all input gated.
            // A cold navigation also reaches generation one on first close,
            // but it started primed and must hide immediately.
            let priming = generation == 1 && !c.primed.load(Ordering::Acquire);
            live.sync_stage_visibility(Some(priming), false);
            self.requested = Some((generation, Instant::now()));
            self.notified = false;
        }
        let elapsed = self.requested.unwrap().1.elapsed();
        if !signals.can_sleep() || elapsed > WEBVIEW_MOUNT_TIMEOUT { return Err(()); }
        if !c.dom.load(Ordering::Acquire) { return Ok(Some(32)); }
        if c.generation() != generation { return Ok(Some(0)); }
        if !self.notified {
            if generation == 1 {
                // Bound the optional first draw separately from the park
                // acknowledgement. A wake interrupts either wait.
                if !c.primed.load(Ordering::Acquire) && elapsed < Duration::from_secs(2) {
                    return Ok(Some(32));
                }
                // TrySuspend requires an invisible controller. The page also
                // waits for visibilitychange before acknowledging the park.
                live.sync_stage_visibility(Some(false), false);
            }
            if !live.notify_cycle(generation) { return Err(()); }
            self.notified = true;
            self.requested = Some((generation, Instant::now()));
        } else if c.hidden.load(Ordering::Acquire) == generation {
            // Its dispose acknowledgement is asynchronous, with a 1 s
            // terminate fallback. Do not freeze a still-live WebGPU worker.
            if c.stroke_worker.load(Ordering::Acquire) {
                let elapsed = self.disposing.get_or_insert_with(Instant::now).elapsed();
                if elapsed < Duration::from_millis(1100) {
                    return Ok(Some(1100 - elapsed.as_millis() as u32));
                }
                c.stroke_worker.store(false, Ordering::Release);
            }
            self.requested = Some((generation, Instant::now()));
            self.pending = Some(live.try_suspend().ok_or(())?);
        } else if elapsed > Duration::from_secs(2) {
            return Err(());
        }
        Ok(Some(16))
    }
}

impl Init {
    fn run(self, mailbox: &Mailbox) {
        let parent = self.parent;
        let directory = self.directory;
        let mut browser_pid = None;
        let mut guard = None;
        let permit = Permit::obtain(mailbox);
        if permit.is_some()
            && !mailbox.closing.load(Ordering::Acquire)
            && parent_thread(parent) == self.owner_thread
        {
            let bounds = mailbox
                .view
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .bounds;
            let signals = &self.signals;
            match LiveWebViewCom::create(
                &self.loader,
                parent,
                bounds,
                &directory,
                self.entry,
                self.origin,
                self.commands,
                Arc::clone(signals),
                Arc::clone(&mailbox.closing),
            ) {
                Err(reason) => mailbox.report(parent, (ComPhase::Failed(reason), None)),
                Ok(mut live) => {
                    let mut last_layout = None;
                    let mut fullscreen = None;
                    let mut posted_glass = Glass::default();
                    let mut sleep = Sleep::default();
                    let mut notified = 0;
                    while !mailbox.closing.load(Ordering::Acquire) {
                        let revision = mailbox.revision.load(Ordering::Acquire);
                        if mailbox.closing.load(Ordering::Acquire)
                            || !unsafe {
                                IsChild(HWND(parent as _), HWND(live.stage.hwnd() as _)).as_bool()
                            }
                        {
                            break;
                        }
                        // No lock survives a call to Win32, WebView2 or its callbacks.
                        let requested = *mailbox.view.lock().unwrap_or_else(|p| p.into_inner());
                        let phase = live.phase_and_pid();
                        let ready = phase.0 == ComPhase::Ready;
                        let failed = matches!(phase.0, ComPhase::Closed | ComPhase::Failed(_));
                        let idle = match sleep.sync(&mut live, signals) {
                            Ok(wait) => wait,
                            Err(()) => {
                                signals.step("sleep-unavailable");
                                break;
                            }
                        };
                        if idle.is_some() { fullscreen = None; }
                        // Also update the in-flight page: the selected visualizer
                        // may still be linking shaders after DOMContentLoaded.
                        let full = requested.fullscreen;
                        if idle.is_some() || full { posted_glass = Glass::default(); }
                        if idle.is_none() && (ready || phase.0 == ComPhase::WaitingForPage)
                            && fullscreen != Some(full)
                        {
                            live.post_fullscreen(full);
                            fullscreen = Some(full);
                        }
                        // A lens movement or a changed preset only affects
                        // the WebView filters, not the native window region.
                        let sheet = if full { None } else { requested.sheet };
                        let layout = (requested.bounds, full, requested.visible, requested.blocked, sheet, requested.menus);
                        if last_layout != Some(layout) {
                            live.set_bounds(requested.bounds);
                            live.stage.block_input(requested.blocked);
                            if !full {
                                for (i, m) in requested.menus.iter().enumerate() {
                                    if let Some((rect, radius, scale)) = *m {
                                        live.stage.record_surface(i, rect, radius, scale);
                                    }
                                }
                            }
                            live.stage.finish_sheet(sheet);
                            last_layout = Some(layout);
                        }
                        if mailbox.closing.load(Ordering::Acquire) {
                            break;
                        }
                        if idle.is_none() {
                            let cycle = signals.cycle.get();
                            let generation = cycle.map(|c| c.generation());
                            let prime = cycle.is_some_and(|c| !c.shown());
                            let expose = ready && requested.visible && signals.visible_frame();
                            if mailbox.revision.load(Ordering::Acquire) != revision { continue; }
                            live.sync_stage_visibility(Some(requested.visible || prime), expose);
                            if let (Some(c), Some(id)) = (cycle, generation) {
                                if id != notified && c.frame_sent(id) && live.notify_cycle(id) {
                                    notified = id;
                                    posted_glass = Glass::default();
                                    c.log("wake-posted");
                                }
                                // The injected listener is installed at DOM ready.
                                // A wake first retires all geometry from the old song.
                                if !full && id == notified && c.dom.load(Ordering::Acquire)
                                    && c.generation() == id
                                {
                                    let glass = requested.glass.local(requested.bounds);
                                    if glass != posted_glass
                                        && live.post_folia_glass(
                                            id, &glass.rects[..glass.len], glass.material,
                                        )
                                    {
                                        posted_glass = glass;
                                    }
                                }
                            }
                            if expose {
                                if let (Some(c), Some(id)) = (cycle, generation) {
                                    if !c.shown() && id == c.generation() { c.record_show(id); }
                                }
                            }
                        }
                        mailbox.report(parent, phase);
                        if failed {
                            break;
                        }
                        // Apply modal/input/visibility changes BEFORE dispatching
                        // additional pointer or keyboard messages.
                        match pump(|| {
                            mailbox.revision.load(Ordering::Acquire) != revision
                                || mailbox.closing.load(Ordering::Acquire)
                        }) {
                            None => break,
                            Some(true) => continue,
                            Some(false) => {}
                        }
                        // Page-ready can also be set by the loopback server.
                        let timeout = idle.unwrap_or(if ready { INFINITE } else { 32 });
                        let result = unsafe {
                            MsgWaitForMultipleObjectsEx(
                                Some(&[mailbox.handle()]),
                                timeout,
                                QS_ALLINPUT,
                                MWMO_INPUTAVAILABLE,
                            )
                        };
                        if result == WAIT_FAILED {
                            break;
                        }
                    }
                    if !mailbox.closing.load(Ordering::Acquire) {
                        if let Some(c) = signals.cycle.get() {
                            c.failed.store(true, Ordering::Release);
                        }
                        let phase = live.phase_and_pid();
                        if !matches!(phase.0, ComPhase::Failed(_)) {
                            mailbox.report(
                                parent,
                                (ComPhase::Failed("WebView2 stopped".into()), phase.1),
                            );
                        }
                    }
                    mailbox.closing.store(true, Ordering::Release);
                    drain_creation(&mut live);
                    guard = live.module_guard();
                    browser_pid = live.close();
                }
            }
        } else if !mailbox.closing.load(Ordering::Acquire) {
            mailbox.report(
                parent,
                (ComPhase::Failed("WebView2 parent closed".into()), None),
            );
        }
        if let Some(c) = self.signals.cycle.get() {
            c.failed.store(true, Ordering::Release);
        }
        let _ = self.disconnect.send(true);
        drop(permit);
        cleanup_ephemeral_dir(browser_pid, directory);
        drop(guard);
    }
}

enum Kind {
    Local(LiveWebViewCom),
    Folia(Worker),
}
pub(super) struct Runner(Kind);
impl Runner {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn create(
        own_sta: bool,
        loader: &Path,
        parent: isize,
        bounds: WebViewBounds,
        directory: &Path,
        entry: String,
        origin: String,
        commands: SyncSender<WebViewLyricsCommand>,
        signals: Arc<StageSignals>,
        disconnect: watch::Sender<bool>,
    ) -> Result<Self, String> {
        if !own_sta {
            return LiveWebViewCom::create(
                loader,
                parent,
                bounds,
                directory,
                entry,
                origin,
                commands,
                signals,
                Arc::new(AtomicBool::new(false)),
            )
            .map(|v| Self(Kind::Local(v)));
        }
        let owner_thread = parent_thread(parent);
        if owner_thread == 0 {
            return Err("WebView2 parent unavailable".into());
        }
        let init = Init {
            parent,
            owner_thread,
            loader: loader.to_owned(),
            directory: directory.to_owned(),
            entry,
            origin,
            commands,
            signals,
            disconnect,
        };
        let raw = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| e.to_string())?;
        // The handle remains owned until both the caller and the STA have exited.
        let event = unsafe { OwnedHandle::from_raw_handle(raw.0 as _) };
        let inbox = Arc::new(Mailbox {
            view: Mutex::new(View {
                bounds,
                fullscreen: init.signals.active.load(Ordering::Acquire),
                visible: !init.signals.parked(),
                blocked: false,
                sheet: None,
                menus: [None; SURFACE_COUNT],
                glass: Glass::default(),
            }),
            phase: Mutex::new((ComPhase::CreatingEnv, None)),
            closing: Arc::new(AtomicBool::new(false)),
            revision: AtomicU64::new(0),
            event,
        });
        let mailbox = Arc::clone(&inbox);
        let task = std::thread::Builder::new()
            .name("amlight-folia-sta".into())
            .spawn(move || {
                init.run(&mailbox);
            })
            .map_err(|e| e.to_string())?;
        Ok(Self(Kind::Folia(Worker {
            inbox,
            task,
            pending: [None; SURFACE_COUNT],
            pending_sheet: None,
            show_with_sheet: false,
        })))
    }

    pub(super) fn phase_and_pid(&self) -> (ComPhase, Option<u32>) {
        match &self.0 {
            Kind::Local(live) => live.phase_and_pid(),
            Kind::Folia(worker) => {
                let state = worker
                    .inbox
                    .phase
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();
                if worker.task.is_finished() && !matches!(state.0, ComPhase::Failed(_)) {
                    return (ComPhase::Failed("WebView2 stopped".into()), None);
                }
                state
            }
        }
    }

    // Deliver the DOM flag and client rectangle as a single revision. A
    // fullscreen change must not expose the previous chrome at the new size.
    pub(super) fn set_viewport(&mut self, bounds: WebViewBounds, full: bool, changed: bool) {
        match &mut self.0 {
            Kind::Local(live) => {
                live.set_bounds(bounds);
                if changed { live.post_fullscreen(full); }
            }
            Kind::Folia(worker) => {
                if full {
                    worker.pending_sheet = None;
                    worker.show_with_sheet = false;
                }
                worker.inbox.update(|v| {
                    v.bounds = bounds;
                    v.fullscreen = full;
                    if full {
                        v.sheet = None;
                        v.glass = Glass::default();
                    }
                });
            }
        }
    }

    pub(super) fn set_bounds(&mut self, bounds: WebViewBounds) {
        match &mut self.0 {
            Kind::Local(live) => live.set_bounds(bounds),
            Kind::Folia(worker) => worker.inbox.update(|v| v.bounds = bounds),
        }
    }

    pub(super) fn sync_visibility(&mut self, visible: Option<bool>) {
        match &mut self.0 {
            Kind::Local(live) => live.sync_visibility(visible),
            Kind::Folia(worker) => {
                if let Some(show) = visible {
                    // Don't show an unclipped HWND while the native frame
                    // still has to register this frame's player and menus.
                    worker.show_with_sheet = show && worker.pending_sheet.is_some();
                    if !worker.show_with_sheet {
                        worker.inbox.update(|v| v.visible = show)
                    }
                }
            }
        }
    }

    pub(super) fn signal(&self) {
        if let Kind::Folia(worker) = &self.0 { worker.inbox.signal(); }
    }

    pub(super) fn park(&mut self) {
        if let Kind::Folia(worker) = &mut self.0 {
            worker.pending = [None; SURFACE_COUNT];
            worker.pending_sheet = None;
            worker.show_with_sheet = false;
            worker.inbox.update(|v| {
                v.visible = false;
                v.blocked = false;
                v.sheet = None;
                v.menus = [None; SURFACE_COUNT];
                v.glass = Glass::default();
            });
            // The child may already be hidden by the native opening animation.
            worker.inbox.signal();
        }
    }

    #[cfg(test)]
    pub(super) fn post_fullscreen(&self, active: bool) {
        match &self.0 {
            Kind::Local(live) => live.post_fullscreen(active),
            Kind::Folia(worker) => worker.inbox.update(|v| {
                v.fullscreen = active;
                if active {
                    v.sheet = None;
                    v.glass = Glass::default();
                }
            }),
        }
    }

    pub(super) fn block_input(&mut self, blocked: bool) {
        match &mut self.0 {
            Kind::Local(live) => live.stage.block_input(blocked),
            Kind::Folia(worker) => worker.inbox.update(|v| v.blocked = blocked),
        }
    }

    pub(super) fn record_surface(&mut self, slot: usize, rect: RectF, radius: f32, scale: f32) {
        match &mut self.0 {
            Kind::Local(live) => live.stage.record_surface(slot, rect, radius, scale),
            Kind::Folia(worker) => {
                worker.pending[slot] = Some((rect, radius, scale))
            }
        }
    }

    pub(super) fn set_folia_glass(
        &mut self,
        rects: &[(RectF, f32)],
        scale: f32,
        material: StageGlassMaterial,
    ) {
        if let Kind::Folia(worker) = &self.0 {
            let glass = Glass::new(rects, scale, material);
            worker.inbox.update(|v| {
                if !v.fullscreen { v.glass = glass; }
            });
        }
    }

    pub(super) fn set_legacy_sheet(&mut self, card: Option<(RectF, f32)>, dpi: f32) {
        if let Kind::Folia(worker) = &mut self.0 {
            worker.pending_sheet = MenuShape::sheet(card, dpi);
        }
    }

    pub(super) fn finish_menus(&mut self) {
        match &mut self.0 {
            Kind::Local(live) => live.stage.finish_menus(),
            Kind::Folia(worker) => {
                let menus = std::mem::take(&mut worker.pending);
                let sheet = worker.pending_sheet;
                let show = std::mem::take(&mut worker.show_with_sheet);
                worker.inbox.update(|v| {
                    v.menus = menus;
                    v.sheet = if v.fullscreen { None } else { sheet };
                    if show { v.visible = true; }
                });
            }
        }
    }

    pub(super) fn retire(&mut self, bridge: &mut WebViewBridgeServer, directory: PathBuf) {
        match &mut self.0 {
            Kind::Local(live) => bridge.retire(live.close(), directory),
            Kind::Folia(worker) => {
                // The STA owns the ephemeral profile. Stop accepting commands and
                // disconnect the bridge independently of browser shutdown.
                worker.inbox.exit();
                bridge.signal_stop();
                drop(bridge.worker_thread.take());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::liquid_glass_gpu::LiquidGlassStyle;

    #[test]
    fn folia_glass_optics_use_native_dips_and_change_without_moving_the_bar() {
        let rects = [(RectF::new(20., 90., 760., 62.), 31.)];
        let normal = Glass::new(&rects, 1., StageGlassMaterial::default());
        let zoomed = Glass::new(&rects, 2.25, StageGlassMaterial::default());
        assert!(normal == Glass::new(&rects, 1., StageGlassMaterial::default()));
        assert_ne!(normal.rects, zoomed.rects);
        let optics = serde_json::json!(zoomed.material.optics());
        assert_eq!(optics, serde_json::json!(normal.material.optics()));
        for (role, blur, refr, reach, edge) in [
            ("player", 1.6, 66., 0.15, 0.22),
            ("button", 1.2, 56. * 34. / 62., 0.145, 0.24),
        ] {
            for (key, value) in [
                ("blur", blur), ("refr", refr), ("reach", reach), ("edge", edge),
                ("saturation", 1.26),
            ] {
                assert!((optics[role][key].as_f64().unwrap() - value).abs() < 1e-5);
            }
        }
        let clear = StageGlassMaterial::Liquid {
            style: LiquidGlassStyle::Clear, strength: 0.5, blend: 1.,
        };
        assert!(normal != Glass::new(&rects, 1., clear));
        let optics = serde_json::json!(clear.optics());
        assert_eq!(optics["player"]["refr"].as_f64(), Some(35.));
        assert!(Glass::new(&[], 1., clear) != Glass::default());
        assert_eq!(serde_json::json!(StageGlassMaterial::Solid.optics())["solid"], true);
    }

    #[test]
    fn folia_glass_optics_distinguish_soft_liquid_from_plain_frost() {
        let soft = StageGlassMaterial::Liquid {
            style: LiquidGlassStyle::Frosted, strength: 1., blend: 1.,
        };
        let liquid = serde_json::json!(soft.optics());
        assert_eq!(liquid["player"]["refr"].as_f64(), Some(44.));
        assert!(liquid["player"]["blur"].as_f64().unwrap() > 5.);
        let frost = serde_json::json!(StageGlassMaterial::Frosted.optics());
        for role in ["player", "button"] {
            assert_eq!(frost[role]["blur"].as_f64(), Some(20.));
            assert_eq!(frost[role]["refr"].as_f64(), Some(0.));
            assert_eq!(frost[role]["reach"].as_f64(), Some(0.));
        }
    }
}
