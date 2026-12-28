//! Only the selected, directory-based Folia can retain one sleeping page.
//! Even generations are opens, odd generations are hidden. Generation zero
//! keeps the normal first-navigation handshake and all legacy plugins intact.

use super::*;
use std::sync::atomic::AtomicU32;

fn candidate(spec: &WebViewPluginSpec) -> bool {
    matches!(spec, WebViewPluginSpec::Directory { plugin_id, entry, .. }
        if plugin_id == FOLIA_WEBVIEW_PLUGIN_ID && entry == "index.html")
}

pub(super) struct Cycle {
    start: Instant,
    activated_ms: AtomicU64,
    generation: AtomicU32,
    released: AtomicU32,
    painted: AtomicU32,
    shown: AtomicU32,
    pub(super) dom: AtomicBool,
    pub(super) primed: AtomicBool,
    pub(super) hidden: AtomicU32,
    pub(super) suspended: AtomicBool,
    pub(super) stroke_worker: AtomicBool,
    #[cfg(test)]
    pub(super) stroke_requests: AtomicUsize,
    pub(super) failed: AtomicBool,
}

impl Cycle {
    pub(super) fn new(parked: bool) -> Self {
        Self {
            start: Instant::now(),
            activated_ms: AtomicU64::new(0),
            generation: AtomicU32::new(u32::from(parked)),
            released: AtomicU32::new(0),
            painted: AtomicU32::new(0),
            shown: AtomicU32::new(u32::MAX),
            dom: AtomicBool::new(false),
            primed: AtomicBool::new(!parked),
            hidden: AtomicU32::new(0),
            suspended: AtomicBool::new(false),
            stroke_worker: AtomicBool::new(false),
            #[cfg(test)]
            stroke_requests: AtomicUsize::new(0),
            failed: AtomicBool::new(false),
        }
    }

    pub(super) fn generation(&self) -> u32 {
        self.generation.load(Ordering::Acquire)
    }

    pub(super) fn parked(&self) -> bool {
        self.generation() & 1 != 0
    }

    // Called only by the host. Never reuse a token, including at wraparound.
    fn advance(&self) -> bool {
        let Some(next) = self.generation().checked_add(1) else {
            return false;
        };
        self.activated_ms
            .store(self.start.elapsed().as_millis() as u64, Ordering::Release);
        self.generation.store(next, Ordering::Release);
        self.log(if next & 1 == 0 { "wake" } else { "park" });
        true
    }

    pub(super) fn log(&self, step: &str) {
        let age = self.start.elapsed().as_millis() as u64;
        let elapsed = age.saturating_sub(self.activated_ms.load(Ordering::Acquire));
        #[cfg(test)]
        eprintln!(
            "Folia {step} generation={} elapsed_ms={elapsed} session_ms={age}",
            self.generation()
        );
        crate::logger::info(
            "webview",
            &format!(
                "Folia {step} generation={} elapsed_ms={elapsed} session_ms={age}",
                self.generation()
            ),
        );
    }

    pub(super) fn available(&self) -> bool {
        let current = self.generation();
        current & 1 == 0
            && self.released.load(Ordering::Acquire) == current
            && self.painted.load(Ordering::Acquire) == current
            && !self.failed.load(Ordering::Acquire)
    }

    pub(super) fn frame_sent(&self, id: u32) -> bool {
        id != 0
            && id & 1 == 0
            && id == self.released.load(Ordering::Acquire)
            && self.dom.load(Ordering::Acquire)
    }

    pub(super) fn shown(&self) -> bool {
        self.shown.load(Ordering::Acquire) == self.generation()
    }

    pub(super) fn record_show(&self, current: u32) {
        if self.shown.swap(current, Ordering::AcqRel) != current {
            self.log("show");
        }
    }

    fn release(&self) -> bool {
        let current = self.generation();
        current != 0
            && current & 1 == 0
            && self.released.load(Ordering::Relaxed) != current
            && self.released.swap(current, Ordering::AcqRel) != current
    }

    // The WS clock, track and lyrics carry the same id. They may arrive
    // before the UI has finished its first batch. Both gates are required.
    pub(super) fn acknowledge(&self, id: u32) -> bool {
        id != 0
            && id & 1 == 0
            && id == self.generation()
            && self.painted.swap(id, Ordering::AcqRel) != id
    }
}

impl StageSignals {
    pub(super) fn init_cycle(&self, spec: &WebViewPluginSpec, parked: bool) {
        if candidate(spec) {
            let _ = self.cycle.set(Cycle::new(parked));
            self.step(if parked { "prewarm" } else { "cold" });
        }
    }

    pub(super) fn step(&self, step: &str) {
        if let Some(c) = self.cycle.get() {
            c.log(step);
        }
    }

    pub(super) fn parked(&self) -> bool {
        self.cycle.get().is_some_and(Cycle::parked)
    }

    pub(super) fn can_stream_snapshot(&self) -> bool {
        self.cycle.get().is_none_or(|c| {
            let id = c.generation();
            // The only hidden page allowed a snapshot is the synthetic
            // prewarm. A cold page also reaches ID 1 on its first close.
            id & 1 == 0 || (id == 1 && !c.primed.load(Ordering::Acquire))
        })
    }

    pub(super) fn resume_id(&self) -> Option<u32> {
        self.cycle
            .get()
            .map(Cycle::generation)
            .filter(|&id| id != 0 && id & 1 == 0)
    }

    pub(super) fn available(&self) -> bool {
        self.cycle.get().is_none_or(Cycle::available)
    }

    pub(super) fn accepts_controls(&self) -> bool {
        self.available()
            && self
                .cycle
                .get()
                .is_none_or(|c| c.generation() == 0 || c.shown())
    }

    pub(super) fn visible_frame(&self) -> bool {
        self.page_ready.load(Ordering::Acquire) && self.available()
    }

    pub(super) fn can_sleep(&self) -> bool {
        self.cycle
            .get()
            .is_some_and(|c| !c.failed.load(Ordering::Acquire))
            && !self.entry_failed.load(Ordering::Acquire)
            && (self.folia.get().is_some_and(|f| f.enabled())
                || !self
                    .cycle
                    .get()
                    .is_some_and(|c| c.dom.load(Ordering::Acquire)))
    }

    pub(super) fn hidden_ack(&self, id: u32) {
        if let Some(c) = self
            .cycle
            .get()
            .filter(|c| c.generation() == id && c.parked())
        {
            c.hidden.store(id, Ordering::Release);
        }
    }

    pub(super) fn resume_ack(&self, id: u32) -> bool {
        let Some(c) = self.cycle.get() else {
            return false;
        };
        if !self.folia.get().is_some_and(|f| f.enabled()) || !c.acknowledge(id) {
            return false;
        }
        self.page_ready.store(true, Ordering::Release);
        c.log("frame");
        true
    }

    pub(super) fn permits_asset(&self, name: &str) -> bool {
        let Some(c) = self.cycle.get() else {
            return true;
        };
        let stroke = name.eq_ignore_ascii_case("stroke-engine.js");
        if stroke
            || Path::new(name).components().any(|part| {
                part.as_os_str()
                    .eq_ignore_ascii_case(std::ffi::OsStr::new("private"))
            })
        {
            #[cfg(test)]
            c.stroke_requests.fetch_add(1, Ordering::Relaxed);
            if c.parked() {
                return false;
            }
        }
        if stroke {
            c.stroke_worker.store(true, Ordering::Release);
        }
        true
    }
}

impl LyricsWebViewHost {
    pub(crate) fn has_session(&self) -> bool {
        self.session.is_some()
    }

    pub(crate) fn is_parked(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.bridge.shared.fullscreen.parked())
    }

    pub(crate) fn prewarm_folia(
        &mut self,
        parent_hwnd: isize,
        bounds: WebViewBounds,
        spec: WebViewPluginSpec,
        safe_mode: bool,
        display: &FoliaDisplay,
    ) -> bool {
        if safe_mode
            || parent_hwnd == 0
            || !candidate(&spec)
            || bounds.width <= 0
            || bounds.height <= 0
        {
            return false;
        }
        if self.has_session() {
            return self.is_parked() && self.can_reuse(parent_hwnd, &spec);
        }
        self.begin_mount(parent_hwnd, bounds, spec, false, display, false, true);
        self.is_parked()
    }

    pub(crate) fn park_folia(&mut self) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        let signals = &s.bridge.shared.fullscreen;
        if !signals.can_sleep() {
            return false;
        }
        if signals.parked() {
            return true;
        }
        if !signals.cycle.get().is_some_and(Cycle::advance) {
            return false;
        }
        signals.take_fullscreen_request();
        self.last_clock = None;
        self.last_state = WebViewMountState::Unmounted;
        if let Some(rx) = &self.cmd_rx {
            while rx.try_recv().is_ok() {}
        }
        #[cfg(target_os = "windows")]
        s.com.park();
        s.bridge.evict_parked_media();
        true
    }

    pub(super) fn activate_folia(&mut self) {
        if !self.is_parked() {
            return;
        }
        let Some(s) = &mut self.session else { return };
        if let Some(rx) = &self.cmd_rx {
            while rx.try_recv().is_ok() {}
        }
        self.last_clock = None;
        s.started_at = Instant::now();
        let signals = &s.bridge.shared.fullscreen;
        signals.take_fullscreen_request();
        if !signals.cycle.get().is_some_and(Cycle::advance) {
            self.unmount();
            return;
        }
        #[cfg(target_os = "windows")]
        s.com.signal();
    }

    pub(crate) fn present_folia_frame(&mut self) {
        let Some(s) = &self.session else { return };
        if self.last_clock.is_some()
            && s.bridge
                .shared
                .fullscreen
                .cycle
                .get()
                .is_some_and(Cycle::release)
        {
            s.bridge.shared.fullscreen.step("frame-sent");
            #[cfg(target_os = "windows")]
            s.com.signal();
        }
    }

    pub(crate) fn folia_presented(&self) -> bool {
        self.session.as_ref().is_some_and(|s| {
            s.plugin_id == FOLIA_WEBVIEW_PLUGIN_ID && s.bridge.shared.fullscreen.visible_frame()
        })
    }

    // The STA may still be waiting to show the child after the first paint
    // acknowledgement. Its visibility request must never depend on this flag.
    pub(crate) fn folia_on_screen(&self) -> bool {
        self.folia_presented() && self.session.as_ref().is_some_and(|s| {
            s.bridge.shared.fullscreen.cycle.get().is_none_or(Cycle::shown)
        })
    }
}

impl WebViewBridgeServer {
    // The STA closes the page's socket asynchronously. Eviction must never
    // look like a track change to that socket, or React will discard the two
    // warmed shaders. Empty *real* documents are still published as Some.
    pub(super) fn evict_parked_media(&self) {
        let shared = &self.shared;
        *shared.cover_state.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *shared.track_state.lock().unwrap_or_else(|e| e.into_inner()) = WebViewTrackState::default();
        shared.clock_tx.send_replace(None);
        shared.track_tx.send_replace(None);
        shared.lyrics_tx.send_replace(None);
        shared.audio_tx.send_replace(AudioFrameSlot::default());
    }

    // The renderer mounts only when supplied with a non-empty layout. This
    // hidden document contains one zero-width, non-model character and is
    // never acknowledged as a presentable open. No track or preview is sent.
    pub(super) fn prime_layout(&self) {
        let empty = serde_json::json!({
            "foliaPrime":true,
            "loading":true,
            "lines":[{"text":"\u{200B}", "startMs":0, "endMs":1}]
        });
        self.shared
            .lyrics_tx
            .send_replace(Some(serialize_envelope("lyrics", &empty)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> WebViewPluginSpec {
        WebViewPluginSpec::Directory {
            plugin_id: FOLIA_WEBVIEW_PLUGIN_ID.into(),
            root_dir: "test-only".into(),
            entry: "index.html".into(),
        }
    }

    #[test]
    fn webview_overlay_folia_prewarm_is_opt_in_and_preserves_legacy_commands() {
        let mut host = LyricsWebViewHost::new();
        let display = FoliaDisplay::default();
        let size = WebViewBounds::new(0, 0, 640, 360);
        assert!(!host.prewarm_folia(1, size, spec(), true, &display));
        assert!(!host.prewarm_folia(0, size, spec(), false, &display));
        assert!(!host.prewarm_folia(1, WebViewBounds::default(), spec(), false, &display));
        for other in [
            WebViewPluginSpec::BuiltinShowcase,
            WebViewPluginSpec::InlineHtml {
                plugin_id: FOLIA_WEBVIEW_PLUGIN_ID.into(),
                html: "".into(),
            },
            WebViewPluginSpec::Directory {
                plugin_id: "local.other".into(),
                root_dir: "other".into(),
                entry: "index.html".into(),
            },
            WebViewPluginSpec::Directory {
                plugin_id: FOLIA_WEBVIEW_PLUGIN_ID.into(),
                root_dir: "other".into(),
                entry: "demo.html".into(),
            },
        ] {
            let signals = StageSignals::default();
            signals.init_cycle(&other, true);
            assert!(signals.accepts_controls() && signals.permits_asset("private/file.dat"));
            assert!(signals.presented(false));
            assert!(!host.prewarm_folia(1, size, other, false, &display));
        }
        assert!(!host.has_session() && !host.is_parked() && !host.park_folia());
    }

    #[test]
    fn bridge_ws_folia_park_evicts_without_sending_a_blank_song() {
        use super::super::tests::{ws_connect_blocking, ws_read_server_frame};
        use std::io::Write;
        use std::net::TcpStream;

        // Use the bridge alone, with the real Folia cycle and no installed
        // page. Deliberately keep the old client alive throughout the park.
        let server = WebViewBridgeServer::start(WebViewPluginSpec::BuiltinShowcase).unwrap();
        let signals = &server.shared.fullscreen;
        signals.init_cycle(&spec(), false);
        let cycle = signals.cycle.get().unwrap();
        server.push_clock(WebViewClockState { anchor_pos_ms: 27666., ..Default::default() });
        server.push_track(WebViewTrackState { title: "Before".into(), ..Default::default() });
        server.set_cover(vec![0xff, 0xd8, 0xff, 0xe0], "image/jpeg");
        server.push_lyrics(&WebViewLyricsPayload {
            lines: vec![WebViewLyricLine { text: "Earlier".into(), ..Default::default() }],
            ..Default::default()
        });
        let connect = || ws_connect_blocking(server.addr(), server.token());
        let read = |ws: &mut TcpStream| -> JsonValue {
            let (opcode, data) = ws_read_server_frame(ws).unwrap();
            assert_eq!(opcode, 1);
            serde_json::from_slice(&data).unwrap()
        };
        let mut old = connect();
        assert_eq!(read(&mut old)["type"], "clock");
        assert_eq!(read(&mut old)["title"], "Before");
        assert_eq!(read(&mut old)["type"], "theme");
        assert_eq!(read(&mut old)["lines"][0]["text"], "Earlier");
        assert!(server.push_audio_frame(&WebViewAudioFrameInput::default()));
        assert_eq!(ws_read_server_frame(&mut old).unwrap().0, 2);
        assert!(!server.current_cover_url().is_empty());
        assert!(cycle.advance());
        assert!(signals.parked() && !signals.can_stream_snapshot());
        server.evict_parked_media();
        assert!(server.current_cover_url().is_empty());
        assert_eq!(*server.shared.track_state.lock().unwrap(), WebViewTrackState::default());
        assert!(server.shared.clock_tx.borrow().is_none());
        assert!(server.shared.track_tx.borrow().is_none());
        assert!(server.shared.lyrics_tx.borrow().is_none());
        assert_eq!(server.shared.audio_tx.borrow().seq, 0);

        let mut late = connect();
        for ws in [&mut old, &mut late] {
            // A masked ping acts as a barrier: watch updates have priority
            // over inbound frames. No timeout or scheduling race required.
            ws.write_all(&[0x89, 0x80, 1, 2, 3, 4]).unwrap();
            assert_eq!(ws_read_server_frame(ws).unwrap(), (0xA, vec![]));
        }
        assert!(cycle.advance() && signals.can_stream_snapshot());
        server.push_track(WebViewTrackState { title: "Next".into(), ..Default::default() });
        server.push_lyrics(&WebViewLyricsPayload::default());
        for ws in [&mut old, &mut late] {
            let track = read(ws);
            assert_eq!(track["title"], "Next");
            assert_eq!(track["coverUrl"], "");
            assert_eq!(track["foliaWake"], 2);
            let empty = read(ws);
            assert_eq!(empty["type"], "lyrics");
            assert_eq!(empty["foliaWake"], 2);
            assert_eq!(empty["lines"], serde_json::json!([]));
        }
    }

    #[test]
    fn webview_overlay_folia_sleep_blocks_commands_models_and_old_frames() {
        let signals = StageSignals::default();
        signals.init_cycle(&spec(), true);
        let cycle = signals.cycle.get().unwrap();
        let presentation = signals
            .folia
            .get_or_init(|| folia_display::Presentation::new(&FoliaDisplay::default()));
        let (tx, rx) = mpsc::sync_channel(1);
        assert!(signals.parked());
        assert!(signals.can_stream_snapshot());
        assert!(!signals.route_native_command(&tx, WebViewLyricsCommand::Next));
        assert!(!signals.route_native_command(&tx, WebViewLyricsCommand::FoliaHandwriting(true)));
        assert!(rx.try_recv().is_err() && presentation.take_handwriting().is_none());
        for name in ["private/f.dat", "PRIVATE/file", "stroke-engine.js"] {
            assert!(!signals.permits_asset(name));
        }
        assert!(signals.permits_asset("media/test.woff2"));
        assert!(presentation.script_for("<html></html>").is_none());
        cycle.dom.store(true, Ordering::Release);
        assert!(!signals.can_sleep());
        assert!(presentation
            .script_for("/*am-folia-assets-v1*/local-folia-display-2")
            .is_some());
        assert!(signals.can_sleep());
        for generation in (2..=12).step_by(2) {
            assert!(cycle.advance());
            assert_eq!(signals.resume_id(), Some(generation));
            assert!(!signals.visible_frame() && !signals.accepts_controls());
            assert!(!signals.presented(false) && !signals.presented(true));
            assert!(!signals.resume_ack(generation - 2));
            assert!(!signals.resume_ack(generation + 2));
            if generation % 4 == 0 {
                assert!(cycle.release());
                assert!(!signals.visible_frame());
                assert!(signals.resume_ack(generation));
            } else {
                assert!(signals.resume_ack(generation));
                assert!(!signals.visible_frame());
                assert!(cycle.release());
            }
            assert!(!cycle.release() && !signals.resume_ack(generation));
            assert!(signals.visible_frame() && !signals.accepts_controls());
            cycle.record_show(generation);
            assert!(signals.accepts_controls() && signals.permits_asset("private/full.dat"));
            signals.set(true);
            signals.set(false);
            assert!(signals.visible_frame());
            assert!(cycle.advance());
            assert!(signals.parked() && !signals.resume_ack(generation));
            assert!(!signals.can_stream_snapshot());
            assert!(!signals.visible_frame() && !signals.accepts_controls());
            signals.hidden_ack(generation - 1);
            assert_ne!(cycle.hidden.load(Ordering::Acquire), generation + 1);
            signals.hidden_ack(generation + 1);
            assert_eq!(cycle.hidden.load(Ordering::Acquire), generation + 1);
        }
    }

    #[test]
    fn webview_overlay_folia_wake_markers_are_local_to_resume_envelopes() {
        let clock = WebViewClockState::default();
        let original = serialize_envelope("clock", &clock);
        assert!(!original.contains("foliaWake"));
        let resumed = stage_envelope("clock", &clock, Some(4));
        let mut value: JsonValue = serde_json::from_str(&resumed).unwrap();
        assert_eq!(value["foliaWake"], 4);
        value.as_object_mut().unwrap().remove("foliaWake");
        assert_eq!(value, serde_json::from_str::<JsonValue>(&original).unwrap());
    }
}
