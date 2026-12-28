//! Folia runs in a windowed STA of its own. The browser, all of its COM
//! callbacks, the stage HWND and their destruction stay on that same STA.
//! The player's render thread publishes only the latest geometry and flags.
//! It never sends a synchronous window message to or waits for the worker.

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

type Menus = [Option<(RectF, f32, f32)>; 2];
#[derive(Clone, Copy, PartialEq)]
struct View {
    bounds: WebViewBounds,
    fullscreen: bool,
    visible: bool,
    blocked: bool,
    menus: Menus,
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
            let signals = self.signals;
            match LiveWebViewCom::create(
                &self.loader,
                parent,
                bounds,
                &directory,
                self.entry,
                self.origin,
                self.commands,
                Arc::clone(&signals),
                Arc::clone(&mailbox.closing),
            ) {
                Err(reason) => mailbox.report(parent, (ComPhase::Failed(reason), None)),
                Ok(mut live) => {
                    let mut last = None;
                    let mut fullscreen = None;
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
                        // Also update the in-flight page: the selected visualizer
                        // may still be linking shaders after DOMContentLoaded.
                        let full = requested.fullscreen;
                        if (ready || phase.0 == ComPhase::WaitingForPage) && fullscreen != Some(full) {
                            live.post_fullscreen(full);
                            fullscreen = Some(full);
                        }
                        if last != Some(requested) {
                            live.set_bounds(requested.bounds);
                            live.stage.block_input(requested.blocked);
                            for (i, m) in requested.menus.iter().enumerate() {
                                if let Some((rect, radius, scale)) = *m {
                                    live.stage.record_menu(i != 0, rect, radius, scale);
                                }
                            }
                            live.stage.finish_menus();
                            last = Some(requested);
                        }
                        if mailbox.closing.load(Ordering::Acquire) {
                            break;
                        }
                        live.sync_visibility(Some(requested.visible));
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
                        let timeout = if ready { INFINITE } else { 32 };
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
        };
        let raw = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| e.to_string())?;
        // The handle remains owned until both the caller and the STA have exited.
        let event = unsafe { OwnedHandle::from_raw_handle(raw.0 as _) };
        let inbox = Arc::new(Mailbox {
            view: Mutex::new(View {
                bounds,
                fullscreen: init.signals.active.load(Ordering::Acquire),
                visible: true,
                blocked: false,
                menus: [None; 2],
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
            pending: [None; 2],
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
            Kind::Folia(worker) => worker.inbox.update(|v| {
                v.bounds = bounds;
                v.fullscreen = full;
            }),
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
                    worker.inbox.update(|v| v.visible = show)
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn post_fullscreen(&self, active: bool) {
        match &self.0 {
            Kind::Local(live) => live.post_fullscreen(active),
            Kind::Folia(worker) => worker.inbox.update(|v| v.fullscreen = active),
        }
    }

    pub(super) fn block_input(&mut self, blocked: bool) {
        match &mut self.0 {
            Kind::Local(live) => live.stage.block_input(blocked),
            Kind::Folia(worker) => worker.inbox.update(|v| v.blocked = blocked),
        }
    }

    pub(super) fn record_menu(&mut self, submenu: bool, rect: RectF, radius: f32, scale: f32) {
        match &mut self.0 {
            Kind::Local(live) => live.stage.record_menu(submenu, rect, radius, scale),
            Kind::Folia(worker) => {
                worker.pending[usize::from(submenu)] = Some((rect, radius, scale))
            }
        }
    }

    pub(super) fn finish_menus(&mut self) {
        match &mut self.0 {
            Kind::Local(live) => live.stage.finish_menus(),
            Kind::Folia(worker) => {
                let menus = std::mem::take(&mut worker.pending);
                worker.inbox.update(|v| v.menus = menus);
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
