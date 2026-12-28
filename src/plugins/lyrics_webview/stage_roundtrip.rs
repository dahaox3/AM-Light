//! Optional integration check against a *local* Folia entry, never the
//! registered plugin or its private model directory. Only the hidden test
//! window receives messages. No AppUi, player, catalog or audio device.
use super::*;
use crate::theme::RectF;
use windows::core::w;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgn, DeleteObject, GetWindowRgn, MapWindowPoints, PtInRegion, RGN_ERROR,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    ChildWindowFromPointEx, CreateWindowExW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetWindow, GetWindowLongPtrW, IsChild, IsWindow, PeekMessageW, TranslateMessage,
    CWP_SKIPDISABLED, GWL_STYLE, GW_CHILD, GW_HWNDNEXT, MSG, PM_REMOVE, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
};

// The ignored checks observe the process-wide live instance counters.
static SERIAL: Mutex<()> = Mutex::new(());

#[test]
#[ignore = "requires an isolated AM_LIGHT_TEST_FOLIA_HTML public bundle"]
fn folia_webview2_offscreen_prewarm_sleep_and_resume() {
    prewarm_sleep_and_resume("classic", WebViewBounds::new(0, 58, 1280, 585), FoliaDisplay::default(), false);
}

#[test]
#[ignore = "requires an isolated AM_LIGHT_TEST_FOLIA_HTML public bundle"]
fn folia_webview2_offscreen_prewarm_interrupted_by_open() {
    prewarm_sleep_and_resume("classic", WebViewBounds::new(0, 58, 1280, 585), FoliaDisplay::default(), true);
}

#[test]
#[ignore = "requires an isolated AM_LIGHT_TEST_FOLIA_HTML public bundle"]
fn folia_webview2_offscreen_prewarm_partita_latent_4k() {
    let display = serde_json::from_value(serde_json::json!({
        "local-folia-display-2": r#"{"mode":"partita","opts":{"bg":"latent","background":true}}"#
    })).unwrap();
    prewarm_sleep_and_resume("partita", WebViewBounds::new(0, 0, 3840, 2160), display, false);
}

// Observe only the two real Paper Shader instances in this disposable page.
// Never acquire a context, request a draw or read back pixels on their behalf.
#[test]
#[ignore = "requires AM_LIGHT_TEST_SANDBOX=1 and an isolated AM_LIGHT_TEST_FOLIA_HTML public bundle"]
fn folia_webview2_offscreen_latent_both_draws_after_wake_fullscreen_and_track() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let display: FoliaDisplay = serde_json::from_value(serde_json::json!({
        "local-folia-display-2": r#"{"mode":"partita","opts":{"bg":"latent","background":true,"quality":"native"}}"#,
        "latent_background_tuning": r#"{"displayMode":"both","dynamicOnlyInPlayer":true,"ditheringOpacity":0.55}"#
    })).unwrap();
    let files = public_fixture_with(r#"<script>
    (() => {
      const draws = new WeakMap();
      let epoch = 0, sequence = 0, last = 0, expectHide = false;
      function observe() {
        const pair = {};
        for (const node of document.querySelectorAll("main.scene [data-paper-shader]")) {
          const mount = node.paperShaderMount;
          const gl = mount?.gl, uniforms = mount?.uniformLocations;
          const kind = uniforms?.u_pxSize ? "pixel" : uniforms?.u_distortion ? "mesh" : null;
          if (!kind || !gl || mount.hasBeenDisposed) continue;
          pair[kind] = mount;
          if (draws.has(gl)) continue;
          const sample = {epoch:-1, sequence:0};
          draws.set(gl, sample);
          const draw = gl.drawArrays;
          gl.drawArrays = function(mode, first, count) {
            const result = draw.apply(this, arguments);
            if (!document.hidden && count > 0 && !this.isContextLost() &&
                this.getParameter(this.CURRENT_PROGRAM) === mount.program &&
                this.getError() === this.NO_ERROR) {
              sample.epoch = epoch;
              sample.sequence = ++sequence;
              sample.width = this.drawingBufferWidth;
              sample.height = this.drawingBufferHeight;
            }
            return result;
          };
        }
        return pair;
      }
      new MutationObserver(observe).observe(document.body, {
        subtree:true, childList:true, attributes:true, attributeFilter:["data-paper-shader"]
      });
      observe();
      document.addEventListener("visibilitychange", () => {
        if (!document.hidden) return;
        ++epoch;
        if (expectHide) {
          expectHide = false;
          window.chrome.webview.postMessage({cmd:"folia_handwriting",enabled:false});
        }
      });
      window.AMLyrics.onClock(c => {
        const step = c.anchorPosMs / 1000;
        if (![1,2,3,4,4.5,5,6,7].includes(step) || step <= last) return;
        last = step;
        const start = performance.now();
        let baseline;
        function check() {
          const main = document.querySelector("main.scene");
          const scene = main?.querySelector("[data-visualizer-style=partita]:not([inert])");
          const full = document.documentElement.dataset.amFullscreen === "true";
          const ready = !document.hidden && scene && full === (step === 2) &&
            main.dataset.paused === String(c.paused) &&
            (step !== 7 || scene.textContent.includes("Bravo"));
          // Playing requires a new draw after the scene change. A paused page
          // may hold one frame, but it must belong to this visible interval.
          if (ready && baseline === undefined) baseline = c.playing ? sequence : 0;
          const {pixel, mesh} = observe();
          let mask = ready ? 1 : 0;
          if (pixel && mesh && pixel.gl !== mesh.gl) mask |= 2;
          for (const [mount, valid, drawn] of [[pixel,4,16],[mesh,8,32]]) {
            if (!mount) continue;
            const gl = mount.gl, canvas = gl.canvas, sample = draws.get(gl);
            if (!canvas.isConnected || !canvas.clientWidth || !canvas.clientHeight ||
                !canvas.width || !canvas.height || canvas.width !== gl.drawingBufferWidth ||
                canvas.height !== gl.drawingBufferHeight || gl.isContextLost() || !mount.program ||
                !gl.getProgramParameter(mount.program, gl.LINK_STATUS)) continue;
            mask |= valid;
            if (sample.epoch === epoch && sample.sequence > baseline &&
                sample.width === canvas.width && sample.height === canvas.height) mask |= drawn;
          }
          if (mask !== 63 && performance.now() - start < 7000) {
            requestAnimationFrame(check);
            return;
          }
          expectHide = step === 4;
          // Only this test's isolated host receives these diagnostic bits.
          window.chrome.webview.postMessage({cmd:"seek", ms:mask});
        }
        requestAnimationFrame(check);
      });
    })();
    </script>"#);
    let parent = HiddenParent::new();
    let hwnd = parent.0.0 as isize;
    let mut host = LyricsWebViewHost::new();
    let spec = || WebViewPluginSpec::Directory {
        plugin_id: FOLIA_WEBVIEW_PLUGIN_ID.into(),
        root_dir: files.root.clone(),
        entry: "index.html".into(),
    };
    let large = WebViewBounds::new(0, 0, 1280, 720);
    let small = WebViewBounds::new(0, 0, 960, 540);
    let clock = |pos, playing| {
        WebViewClockState::for_stage(pos, 10., playing, 60, FOLIA_WEBVIEW_PLUGIN_ID, false)
    };
    let song = |host: &mut LyricsWebViewHost, title: &str| {
        host.push_track(WebViewTrackState {
            title: title.into(), duration_ms: 10000., ..Default::default()
        });
        let mut doc = fixture();
        if title == "Second" {
            for line in &mut doc.lines {
                line.text = "Bravo".into();
                line.words[0].text = line.text.clone();
            }
        }
        host.push_lyrics_payload(&doc);
    };
    assert!(host.prewarm_folia(hwnd, large, spec(), false, &display));
    let state = Arc::clone(&host.session.as_ref().unwrap().bridge.shared.fullscreen);
    let cycle = state.cycle.get().unwrap();
    let asleep = || {
        assert!(!cycle.failed.load(Ordering::Acquire));
        cycle.suspended.load(Ordering::Acquire)
    };
    pump_until("mixed background prewarm", asleep);
    let browser = host.browser_pid().unwrap();
    let child = unsafe { GetWindow(parent.0, GW_CHILD) }.unwrap();
    let mount = |host: &mut LyricsWebViewHost, bounds, full| {
        let waking = host.is_parked();
        host.mount_with_display(hwnd, bounds, spec(), false, &display, full);
        host.set_visible(true);
        if waking {
            song(host, "First");
            host.push_clock(if cycle.generation() == 2 { clock(0.25, true) } else { clock(4.75, false) });
            host.present_folia_frame();
        }
        pump_until("mixed background visible", || {
            assert!(!cycle.failed.load(Ordering::Acquire));
            host.poll_state();
            cycle.shown() && stage_matches(parent.0, child, bounds)
        });
        assert_eq!(host.browser_pid(), Some(browser));
    };
    let probe = |host: &mut LyricsWebViewHost, label: &str, pos, playing| {
        host.push_clock(clock(pos, playing));
        pump_until(label, || {
            assert!(!cycle.failed.load(Ordering::Acquire));
            let commands = host.drain_commands();
            if commands.is_empty() { return false; }
            assert_eq!(commands, [WebViewLyricsCommand::SeekMs(63.)],
                "{label}: mask 1=scene 2=distinct 4/8=pixel/mesh live 16/32=pixel/mesh drawn");
            true
        });
    };
    mount(&mut host, large, false);
    probe(&mut host, "first playing frame", 1., true);
    mount(&mut host, large, true);
    probe(&mut host, "fullscreen", 2., true);
    mount(&mut host, small, false);
    probe(&mut host, "restored size", 3., true);
    probe(&mut host, "paused", 4., false);
    host.set_visible(false);
    wait_ack(&mut host, false);
    host.set_visible(true);
    probe(&mut host, "paused controller visible again", 4.5, false);
    assert!(host.park_folia());
    pump_until("mixed background suspend", asleep);
    mount(&mut host, small, false);
    probe(&mut host, "paused wake", 5., false);
    probe(&mut host, "playback resumed", 6., true);
    song(&mut host, "Second");
    probe(&mut host, "new song", 7., true);
    stress_close(&mut host);
}

fn paused_word_document(rows: usize, prefix: &str) -> WebViewLyricsPayload {
    let mut doc = fixture();
    doc.lines.clear();
    for i in 0..rows {
        let start_ms = i as f64 * 7200.;
        let words: Vec<_> = [format!("{prefix}{i} "), "Another ".into(), "synthetic ".into(),
            "row ".into(), "of ".into(), "timed ".into(), "words ".into(), "here".into()]
            .into_iter().enumerate().map(|(j, text)| WebViewLyricWord {
                start_ms: start_ms + j as f64 * 900.,
                end_ms: start_ms + (j+1) as f64 * 900.,
                text, emphasized: false,
            }).collect();
        doc.lines.push(WebViewLyricLine {
            start_ms, end_ms: start_ms + 7200., text: words.iter().map(|w| w.text.as_str()).collect(),
            vocal_part: "main".into(), words, ..Default::default()
        });
    }
    doc
}

// Reopen at the same paused position on the same song, then switch while
// parked. Timing is diagnostic. Correctness requires real canvas identity
// across reopens and the replacement of both old layers on the next song.
#[test]
#[ignore = "requires an isolated AM_LIGHT_TEST_FOLIA_HTML public bundle"]
fn folia_webview2_offscreen_prewarm_paused_same_song_reopen() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let display = serde_json::from_value(serde_json::json!({
        "local-folia-display-2": r#"{"mode":"partita","opts":{"bg":"latent","quality":"native","background":true}}"#,
        "latent_background_tuning": r#"{"displayMode":"both","dynamicOnlyInPlayer":true,"overlayOpacity":0.2}"#
    })).unwrap();
    let files = public_fixture_with(r#"<script>
    (() => {
      let first, blank = false;
      window.AMLyrics.onTrack(t => { if (first && !t.foliaWake) blank = true; });
      window.AMLyrics.onLyrics(d => { if (first && !d.foliaWake) blank = true; });
      window.AMLyrics.onClock(c => {
        if (!c.foliaWake || c.anchorPosMs < 27700) return;
        const main = document.querySelector("main.scene");
        const active = main?.querySelector("[data-visualizer-style=partita]:not([inert])");
        const layers = [...document.querySelectorAll("main.scene [data-paper-shader] canvas")];
        first ??= layers;
        const changed = c.foliaWake === 8;
        const ok = !blank && !document.hidden && main?.dataset.paused === "true" &&
          main.dataset.active === "3" && active?.textContent.includes(changed ? "Fresh3" : "Probe3") &&
          !active.textContent.includes(changed ? "Probe3" : "Fresh3") &&
          layers.length === 2 && layers.every(canvas => canvas.width && canvas.height &&
            !canvas.getContext("webgl2").isContextLost()) &&
          (changed ? first.every(canvas => !canvas.isConnected)
                   : first.every((canvas,i) => layers[i] === canvas));
        window.chrome.webview.postMessage({cmd:"folia_handwriting",enabled:!!ok});
      });
    })();
    </script>"#);
    let parent = HiddenParent::with_size(3840, 2052);
    let hwnd = parent.0.0 as isize;
    let bounds = WebViewBounds::new(0, 0, 3840, 2160);
    let spec = || WebViewPluginSpec::Directory {
        plugin_id: FOLIA_WEBVIEW_PLUGIN_ID.into(),
        root_dir: files.root.clone(),
        entry: "index.html".into(),
    };
    let mut host = LyricsWebViewHost::new();
    assert!(host.prewarm_folia(hwnd, bounds, spec(), false, &display));
    let state = Arc::clone(&host.session.as_ref().unwrap().bridge.shared.fullscreen);
    let cycle = state.cycle.get().unwrap();
    let clock = |pos| WebViewClockState::for_stage(pos, 345.6, false, 160, FOLIA_WEBVIEW_PLUGIN_ID, false);
    let before = paused_word_document(48, "Probe");
    let after = paused_word_document(48, "Fresh");
    for id in [2, 4, 6, 8] {
        pump_until("suspended, socket closed", || {
            assert!(!cycle.failed.load(Ordering::Acquire));
            cycle.suspended.load(Ordering::Acquire) &&
                host.session.as_ref().unwrap().bridge.ws_client_count() == 0
        });
        let idle = Instant::now();
        pump_until("paused idle interval", || {
            assert!(cycle.suspended.load(Ordering::Acquire) && !state.visible_frame());
            idle.elapsed() >= Duration::from_millis(820)
        });
        let start = Instant::now();
        host.mount_with_display(hwnd, bounds, spec(), false, &display, false);
        assert_eq!(cycle.generation(), id);
        host.set_visible(true);
        host.push_track(WebViewTrackState {
            title: if id == 8 { "Next" } else { "Same" }.into(),
            artist: "Fixture".into(), duration_ms: 345600., ..Default::default()
        });
        host.push_lyrics_payload(if id == 8 { &after } else { &before });
        host.push_clock(clock(27.666));
        host.present_folia_frame();
        pump_until("paused 4K reopen", || {
            assert!(!cycle.failed.load(Ordering::Acquire));
            host.poll_state();
            cycle.shown()
        });
        let show = start.elapsed();
        host.push_clock(clock(27.75));
        wait_ack(&mut host, true);
        eprintln!("Folia paused 4K generation={id} show={show:?} DOM={:?}", start.elapsed());
        if id != 8 { assert!(host.park_folia()); }
    }
    stress_close(&mut host);
}

// Use an actual suspended WebView with a full synthetic document. No catalog,
// application window, player or model directory participates in this test.
#[test]
#[ignore = "requires an isolated AM_LIGHT_TEST_FOLIA_HTML public bundle"]
fn folia_webview2_offscreen_prewarm_paused_word_document() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let display = serde_json::from_value(serde_json::json!({
        "local-folia-display-2": r#"{"mode":"partita","opts":{"bg":"latent","background":true}}"#
    })).unwrap();
    let files = public_fixture_with(r#"<script>
    (() => {
      let start, old, packet, layout, frame1, frame2, effects;
      const elapsed = () => performance.now() - start;
      const current = () => document.querySelector('[data-visualizer-style=partita]:not([inert])');
      const observe = new MutationObserver(() => {
        if (!start || layout !== undefined) return;
        const node = current();
        if (!node || node === old || !node.textContent.includes("Probe20")) return;
        layout = elapsed();
        effects = document.querySelectorAll("[data-paper-shader] canvas").length;
        requestAnimationFrame(() => {
          frame1 = elapsed();
          requestAnimationFrame(() => { frame2 = elapsed(); });
        });
      });
      window.chrome.webview.addEventListener("message", ({data}) => {
        if (data?.type === "am-folia-park") old = current();
        if (data?.type === "am-folia-wake") {
          start = performance.now();
          observe.observe(document.body, {subtree: true, childList: true});
        }
      });
      window.AMLyrics.onLyrics(doc => { if (doc.foliaWake) packet = elapsed(); });
      window.AMLyrics.onClock(c => {
        if (!c.foliaWake || c.anchorPosMs < 147350) return;
        observe.disconnect();
        const main = document.querySelector("main.scene");
        const ok = main?.dataset.active === "20" && main.dataset.paused === "true" &&
          current()?.textContent.includes("Probe20") && !old?.isConnected;
        // The isolated test host consumes these numbers locally as timings.
        for (const ms of [packet, layout, frame1, frame2, effects, elapsed()]) {
          window.chrome.webview.postMessage({cmd:"seek", ms:ms ?? 0});
        }
        window.chrome.webview.postMessage({cmd:"folia_handwriting",enabled:!!ok});
      });
    })();
    </script>"#);
    let parent = HiddenParent::with_size(3840, 2052);
    let hwnd = parent.0.0 as isize;
    let bounds = WebViewBounds::new(0, 0, 3840, 2160);
    let spec = || WebViewPluginSpec::Directory {
        plugin_id: FOLIA_WEBVIEW_PLUGIN_ID.into(),
        root_dir: files.root.clone(),
        entry: "index.html".into(),
    };
    let mut host = LyricsWebViewHost::new();
    let doc = paused_word_document(26, "Probe");
    assert!(host.prewarm_folia(hwnd, bounds, spec(), false, &display));
    let state = Arc::clone(&host.session.as_ref().unwrap().bridge.shared.fullscreen);
    let cycle = state.cycle.get().unwrap();
    pump_until("4K prime and suspend", || {
        assert!(!cycle.failed.load(Ordering::Acquire));
        cycle.suspended.load(Ordering::Acquire) &&
            host.session.as_ref().unwrap().bridge.ws_client_count() == 0
    });
    let idle_ms = std::env::var("AM_LIGHT_TEST_FOLIA_IDLE_MS").ok()
        .and_then(|s| s.parse::<u64>().ok()).unwrap_or(9600).min(30_000);
    // Each message-pump deadline is 15 s. Keep longer suspension trials
    // within that bound without extending the timeout of unrelated tests.
    let sleep = Instant::now();
    let duration = Duration::from_millis(idle_ms);
    while sleep.elapsed() < duration {
        let until = duration.min(sleep.elapsed() + Duration::from_secs(10));
        pump_until("suspended idle interval", || {
            assert!(cycle.suspended.load(Ordering::Acquire) && !state.visible_frame());
            sleep.elapsed() >= until
        });
    }
    assert_eq!(cycle.stroke_requests.load(Ordering::Acquire), 0);
    let start = Instant::now();
    host.mount_with_display(hwnd, bounds, spec(), false, &display, false);
    host.set_visible(true);
    host.push_track(WebViewTrackState {
        title: "Anonymous".into(), artist: "Fixture".into(), duration_ms: 187200., ..Default::default()
    });
    host.push_lyrics_payload(&doc);
    let clock = |sec| WebViewClockState::for_stage(sec, 187.2, false, 160, FOLIA_WEBVIEW_PLUGIN_ID, false);
    host.push_clock(clock(147.302));
    host.present_folia_frame();
    pump_until("current word-synced document", || {
        assert!(!cycle.failed.load(Ordering::Acquire));
        host.poll_state();
        cycle.shown()
    });
    let show = start.elapsed();
    host.push_clock(clock(147.4));
    let mut timings = Vec::new();
    pump_until("probe word and timings", || {
        for cmd in host.drain_commands() {
            match cmd {
                WebViewLyricsCommand::SeekMs(ms) => timings.push(ms),
                WebViewLyricsCommand::FoliaHandwriting(true) => return true,
                other => panic!("unexpected probe result {other:?}, timings {timings:?}"),
            }
        }
        false
    });
    assert_eq!(timings.len(), 6);
    eprintln!("Folia word probe idle_ms={idle_ms} show={show:?} [lyrics,layout,raf1,raf2,canvases,ack]={timings:.1?}");
    stress_close(&mut host);
}

fn prewarm_sleep_and_resume(mode: &str, bounds: WebViewBounds, display: FoliaDisplay, interrupt: bool) {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let files = public_fixture_with(&r#"<script>
    (() => {
      // Attempts from a sleeping/preparing page must not reach the transport.
      window.chrome.webview.postMessage({cmd:"next"});
      let warmLayer, badPrime = false;
      window.AMLyrics.onLyrics(doc => {
        if (doc.foliaPrime) badPrime ||= doc.lines?.length !== 1 || doc.lines[0].text !== "\u200b";
      });
      document.addEventListener("visibilitychange", () => {
        if (document.hidden) warmLayer = document.querySelector("[data-visualizer-style]:not([inert])");
      });
      window.AMLyrics.onClock(c => {
        if (!c.foliaWake) return;
        const second = c.anchorPosMs > 5000;
        const expected = second ? "Omega" : "Alpha";
        const acknowledge = () => {
          const main = document.querySelector("main.scene");
          if (!badPrime && !warmLayer?.isConnected && !document.hidden &&
              main?.dataset.mode === "TEST_MODE" && main.dataset.paused === "true" &&
              main.dataset.active === String(Number(second)) &&
              main.querySelector("[data-visualizer-style=TEST_MODE]:not([inert])")?.textContent.includes(expected) &&
              ("TEST_MODE" !== "partita" || main.querySelector("[data-paper-shader] canvas"))) {
            window.chrome.webview.postMessage({cmd:"folia_handwriting",enabled:second});
          }
        };
        // Ask again after the input gate opens. Only the second test packet
        // for this wake is sent after the actual HWND has become visible.
        acknowledge();
      });
    })();
    </script>"#.replace("TEST_MODE", mode));
    let parent = HiddenParent::with_size(bounds.width, bounds.height.max(720));
    let hwnd = parent.0.0 as isize;
    let mut host = LyricsWebViewHost::new();
    let spec = || WebViewPluginSpec::Directory {
        plugin_id: FOLIA_WEBVIEW_PLUGIN_ID.into(),
        root_dir: files.root.clone(),
        entry: "index.html".into(),
    };
    let start = Instant::now();
    assert!(host.prewarm_folia(hwnd, bounds, spec(), false, &display));
    let profile = host.user_data_dir().unwrap().to_owned();
    let state = Arc::clone(&host.session.as_ref().unwrap().bridge.shared.fullscreen);
    let cycle = state.cycle.get().unwrap();
    pump_until("initial Folia DOM", || {
        assert!(!cycle.failed.load(Ordering::Acquire));
        cycle.dom.load(Ordering::Acquire)
    });
    let child = unsafe { GetWindow(parent.0, GW_CHILD) }.unwrap();
    let shown = || unsafe { GetWindowLongPtrW(child, GWL_STYLE) } & WS_VISIBLE.0 as isize != 0;
    let wait_sleep = |host: &LyricsWebViewHost| {
        assert!(host.has_session() && host.is_parked() && !host.is_mounted());
        assert!(!host.is_mounting() && !host.folia_presented());
        pump_until("WebView2 TrySuspend", || {
            assert!(!cycle.failed.load(Ordering::Acquire), "suspend rejected");
            if cycle.generation() == 1 {
                assert!(!shown() && !state.accepts_controls() && !state.visible_frame());
            }
            cycle.suspended.load(Ordering::Acquire)
                && host.session.as_ref().unwrap().bridge.ws_client_count() == 0
        });
        assert_eq!(cycle.stroke_requests.load(Ordering::Acquire), 0);
        assert!(!state.accepts_controls());
    };
    if interrupt {
        // Activate while the synthetic scene is still awaiting animation
        // frames. No first park or suspend may hold back the real snapshot.
        assert!(!cycle.primed.load(Ordering::Acquire));
        assert!(!cycle.suspended.load(Ordering::Acquire));
        eprintln!("Folia opening during prewarm at {:?}", start.elapsed());
    } else {
        wait_sleep(&host);
        assert!(cycle.primed.load(Ordering::Acquire));
        assert_eq!(cycle.hidden.load(Ordering::Acquire), 1);
        eprintln!("Folia prewarmed and suspended in {:?}", start.elapsed());
    }
    assert!(!shown());
    let browser = host.browser_pid().unwrap();
    for (n, second) in [false, true, false].into_iter().enumerate() {
        let started = Instant::now();
        assert!(host.can_reuse(hwnd, &spec()));
        host.mount_with_display(hwnd, bounds, spec(), false, &display, false);
        assert!(host.is_mounted() && !host.is_parked() && !host.folia_presented());
        assert!(host.drain_commands().is_empty());
        host.set_visible(false);
        let clock = || WebViewClockState::for_stage(
            if second { 6.5 } else { 1.5 }, 10., false, 60, FOLIA_WEBVIEW_PLUGIN_ID, false);
        host.push_track(WebViewTrackState {
            title: format!("Anonymous {n}"), duration_ms: 10000., ..Default::default()
        });
        host.push_lyrics_payload(&fixture());
        host.present_folia_frame();
        assert!(!host.folia_presented() && !shown());
        host.push_clock(clock());
        host.present_folia_frame();
        host.present_folia_frame();
        pump_until("current Folia layout", || {
            assert!(!cycle.failed.load(Ordering::Acquire));
            assert!(!shown());
            host.poll_state();
            host.folia_presented()
        });
        let primed = started.elapsed();
        host.set_visible(true);
        pump_until("visible Folia child", || stage_matches(parent.0, child, bounds) && cycle.shown());
        let visible = started.elapsed();
        if interrupt && n == 0 {
            assert!(!cycle.primed.load(Ordering::Acquire));
            assert_eq!(cycle.hidden.load(Ordering::Acquire), 0);
        }
        host.push_clock(clock());
        wait_ack(&mut host, second);
        eprintln!("Folia {mode} reuse {n}: frame={primed:?}, show={visible:?}, DOM={:?}", started.elapsed());
        assert_eq!(host.browser_pid(), Some(browser));
        assert_eq!(host.user_data_dir(), Some(profile.as_path()));
        assert!(host.park_folia());
        assert!(host.park_folia());
        wait_sleep(&host);
        assert!(!shown());
    }
    for _ in 0..4 {
        host.mount_with_display(hwnd, bounds, spec(), false, &display, false);
        host.set_visible(true);
        assert!(!host.folia_presented());
        assert!(host.park_folia());
    }
    wait_sleep(&host);
    assert_eq!(host.browser_pid(), Some(browser));
    stress_close(&mut host);
    assert!(!host.has_session());
    pump_until("warm page cleanup", || {
        active_bridge_server_count() == 0 && active_instance_count() == 0
            && stage_runner::pump_count() == 0 && !profile.exists()
    });
}

// Exercise the real UI store through two disposable WebView profiles. The
// observer sees every committed scene, including any transient default mode.
#[test]
#[ignore = "requires an isolated AM_LIGHT_TEST_FOLIA_HTML public bundle"]
fn folia_webview2_offscreen_preferences_and_fullscreen() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let parent = HiddenParent::new();
    let mut host = LyricsWebViewHost::new();
    let mut profiles = Vec::new();
    let mut display: FoliaDisplay = serde_json::from_value(serde_json::json!({
        "local-folia-display-2": r#"{"mode":"tilt","opts":{"preset":"original","background":false},"scale":1.1,"offset":10}"#
    })).unwrap();
    for (open_mode, pick) in [("tilt", true), ("still", false)] {
        let observer = r#"<script>
        (() => {
          const expected = "OPEN_MODE";
          let stage, first = true, done = false, notified, sawWrongMode = false;
          const check = () => {
            const main = document.querySelector("main.scene");
            if (!main || done) return;
            const full = document.documentElement.dataset.amFullscreen === "true";
            if (!stage) stage = main;
            if (main !== stage || main.hasAttribute("data-preset") ||
                (first && main.dataset.mode !== expected)) sawWrongMode = true;
            if (main.dataset.paused !== "true" || main.dataset.active !== "0") return;
            const panel = main.querySelector(".panelAnchor");
            if (!panel || panel.hidden !== full || notified === full) return;
            if (sawWrongMode) {
              done = true;
              window.chrome.webview.postMessage({cmd:"prev"});
              return;
            }
            first = false;
            notified = full;
            window.chrome.webview.postMessage({cmd:"folia_handwriting",enabled:full});
            if (full || expected !== "tilt") return;
            done = true;
            main.querySelector(".chip").click();
            setTimeout(() => main.querySelector('button[data-pick="still"]').click(), 30);
          };
          new MutationObserver(check).observe(document.documentElement,
           {subtree:true,childList:true,attributes:true,attributeFilter:["data-mode","data-active","hidden","data-paused"]});
          check();
        })();
        </script>"#.replace("OPEN_MODE", open_mode);
        let fixture_dir = public_fixture_with(&observer);
        let spec = || WebViewPluginSpec::Directory {
            plugin_id: FOLIA_WEBVIEW_PLUGIN_ID.into(),
            root_dir: fixture_dir.root.clone(),
            entry: "index.html".into(),
        };
        let normal = WebViewBounds::new(0, 58, 1280, 585);
        let full = WebViewBounds::new(0, 0, 1280, 720);
        let t = Instant::now();
        let state = host.mount_with_display(parent.0.0 as isize, normal, spec(), false, &display, false);
        assert!(!matches!(state, WebViewMountState::FallbackNative { .. }));
        let path = host.user_data_dir().unwrap().to_owned();
        assert!(!profiles.contains(&path));
        profiles.push(path.clone());
        host.set_visible(true);
        host.push_track(WebViewTrackState {
            title:"Anonymous".into(), duration_ms:10000., ..Default::default()
        });
        host.push_lyrics_payload(&fixture());
        host.push_clock(WebViewClockState::for_stage(1.5, 10., false, 60, FOLIA_WEBVIEW_PLUGIN_ID, false));
        wait_ack(&mut host, false);
        pump_until("presentation gate", || matches!(host.poll_state(), WebViewMountState::Mounted { .. }));
        let signals = &host.session.as_ref().unwrap().bridge.shared.fullscreen;
        assert!(signals.backdrop_verified.load(Ordering::Acquire));
        eprintln!("restored first mode {open_mode} in {:?}", t.elapsed());
        if pick {
            pump_until("changed Folia display saved before unmount", || {
                let Some(next) = host.take_folia_display() else { return false };
                let values = serde_json::to_value(&next).unwrap();
                let main: JsonValue = serde_json::from_str(values["local-folia-display-2"].as_str().unwrap()).unwrap();
                if main["mode"] != "still" { return false; }
                assert_eq!(main["offset"],10);
                assert_eq!(main["scale"],1.1);
                assert_eq!(main["opts"]["background"],false);
                assert!(main["opts"].get("preset").is_none());
                display = serde_json::from_value(values).unwrap();
                true
            });
        } else {
            assert!(host.take_folia_display().is_none());
            let browser = host.browser_pid();
            let child = unsafe { GetWindow(parent.0, GW_CHILD) }.unwrap();
            for active in [true,false,true,false] {
                let bounds = if active { full } else { normal };
                let state = host.mount_with_display(parent.0.0 as isize, bounds, spec(), false, &display, active);
                assert!(matches!(state,WebViewMountState::Mounted{..}));
                wait_ack(&mut host,active);
                assert_eq!(host.browser_pid(),browser);
                assert_eq!(host.user_data_dir(),Some(path.as_path()));
                assert!(stage_matches(parent.0, child, bounds));
                assert_ne!(unsafe { GetWindowLongPtrW(child,GWL_STYLE) } & WS_VISIBLE.0 as isize, 0);
            }
            assert!(host.take_folia_display().is_none());
        }
        stress_close(&mut host);
    }
    drop(host);
    pump_until("display fixture teardown", || {
        active_bridge_server_count() == 0 && active_instance_count() == 0
            && stage_runner::pump_count() == 0 && profiles.iter().all(|p| !p.exists())
    });
}


#[test]
#[ignore = "requires an isolated AM_LIGHT_TEST_FOLIA_HTML public bundle"]
fn folia_webview2_offscreen_glass_geometry_and_clear() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let files = public_fixture_with(r#"<script>
    (() => {
      const nodes = () => [...document.querySelectorAll("body > [data-am-folia-glass]")];
      let index = 0, full = false, parked = false, woke = false, broken = false;
      const ack = enabled => window.chrome.webview.postMessage(
        broken ? {cmd:"prev"} : {cmd:"folia_handwriting", enabled});
      const near = (actual, expected) => Math.abs(actual * devicePixelRatio - expected) < .2;
      window.chrome.webview.addEventListener("message", ({data}) => {
        const list = nodes();
        if (data?.type === "am-folia-glass") {
          const count = [6, 1, 0, 6, 6, 1][index++];
          broken ||= list.length !== count || data.generation !== (woke ? 2 : 0);
          list.forEach((node, i) => {
            const bar = i === 0;
            const [x, y, w, h] = bar ? [66.5, 455.25, 760, 62] : [[23.5, 736, 784, 826, 868][i - 1], 21.5, 34, 34];
            const box = node.getBoundingClientRect(), style = getComputedStyle(node);
            broken ||= !near(box.x, x * 2.25 - 25) || !near(box.y, y * 2.25 - 38) ||
              !near(box.width, w * 2.25) || !near(box.height, h * 2.25) ||
              !near(parseFloat(style.borderTopLeftRadius), h * 2.25 / 2) ||
              node.dataset.amFoliaGlass !== (bar ? "player" : "button") ||
              style.pointerEvents !== "none" || !style.backdropFilter.includes("blur(") ||
              !style.backdropFilter.includes("saturate(") || !style.backdropFilter.includes("am-glass-light") ||
              !style.backdropFilter.includes("am-glass-warp-" + node.dataset.amFoliaGlass);
            if (i === 2 && innerWidth > 555) {
              const chip = document.querySelector("main.scene .panelAnchor .chip");
              const picker = chip?.getBoundingClientRect();
              broken ||= !picker || !near(picker.y, box.y * devicePixelRatio) ||
                !near(picker.height, box.height * devicePixelRatio) ||
                !near(box.x - picker.right, 14 * 2.25) ||
                getComputedStyle(chip).backdropFilter.replace("warp-picker", "warp-button") !== style.backdropFilter;
            }
          });
          ack(count > 0);
        } else if (data?.type === "am-fullscreen" && full !== data.value) {
          full = data.value;
          broken ||= list.length !== 0;
          ack(!full);
        } else if (data?.type === "am-folia-park") {
          parked = list.length === 0;
        } else if (data?.type === "am-folia-wake") {
          woke = parked && list.length === 0;
        }
      });
      window.AMLyrics.onClock(c => {
        if (c.foliaWake === 2 && c.anchorPosMs === 3500) ack(woke && !nodes().length);
      });
    })();
    </script>"#);
    let parent = HiddenParent::with_size(2304, 1350);
    let mut host = LyricsWebViewHost::new();
    let bounds = WebViewBounds::new(25, 38, 2048, 1200);
    let clock = |pos| WebViewClockState::for_stage(pos, 10., false, 60, FOLIA_WEBVIEW_PLUGIN_ID, false);
    let open = |host: &mut LyricsWebViewHost| {
        let spec = WebViewPluginSpec::Directory {
            plugin_id: FOLIA_WEBVIEW_PLUGIN_ID.into(),
            root_dir: files.root.clone(),
            entry: "index.html".into(),
        };
        host.mount_with_display(parent.0.0 as isize, bounds, spec, false, &FoliaDisplay::default(), false);
        host.set_visible(true);
        host.push_track(WebViewTrackState { title: "Anonymous".into(), duration_ms: 10000., ..Default::default() });
        host.push_lyrics_payload(&fixture());
        host.push_clock(clock(1.5));
        host.present_folia_frame();
        pump_until("visible glass test scene", || {
            host.poll_state();
            host.session.as_ref().unwrap().bridge.shared.fullscreen.cycle.get().unwrap().shown()
        });
    };
    open(&mut host);
    let mut rects = vec![(RectF::new(66.5, 455.25, 760., 62.), 31.)];
    for x in [23.5, 736., 784., 826., 868.] {
        rects.push((RectF::new(x, 21.5, 34., 34.), 17.));
    }
    for len in [6, 1, 0, 6] {
        host.set_folia_glass(&rects[..len], 2.25);
        wait_ack(&mut host, len != 0);
        host.set_folia_glass(&rects[..len], 2.25); // Publishing again must be a no-op.
    }
    host.set_fullscreen(true);
    wait_ack(&mut host, false);
    host.set_folia_glass(&rects, 2.25);
    host.set_fullscreen(false);
    wait_ack(&mut host, true);
    host.set_folia_glass(&rects, 2.25);
    wait_ack(&mut host, true);
    assert!(host.park_folia());
    pump_until("glass test suspension", || {
        host.session.as_ref().unwrap().bridge.shared.fullscreen.cycle.get().unwrap()
            .suspended.load(Ordering::Acquire)
    });
    host.set_folia_glass(&rects, 2.25);
    open(&mut host);
    host.push_clock(clock(3.5));
    wait_ack(&mut host, true);
    host.set_folia_glass(&rects[..1], 2.25);
    wait_ack(&mut host, true);
    stress_close(&mut host);
}

#[test]
#[ignore = "requires an isolated AM_LIGHT_TEST_FOLIA_HTML public bundle"]
fn folia_webview2_offscreen_maximized_keeps_scene_and_canvas_across_fullscreen() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let parent = HiddenParent::new();
    let mut host = LyricsWebViewHost::new();
    let display: FoliaDisplay = serde_json::from_value(serde_json::json!({
        "local-folia-display-2": r#"{"mode":"partita","opts":{"bg":"latent","background":true}}"#
    })).unwrap();
    let files = public_fixture_with(r#"<script>
    (() => {
      let root, layer, width, height, broken = false, sent, checking = false;
      addEventListener('resize', () => { if (root) broken = true; });
      document.addEventListener('visibilitychange', () => { if (root && document.hidden) broken = true; });
      document.addEventListener('webglcontextlost', () => { broken = true; }, true);
      function inspect() {
        const full = document.documentElement.dataset.amFullscreen === 'true';
        const main = document.querySelector('main.scene');
        const scene = main?.querySelector('[data-visualizer-style=partita]:not([inert])');
        if (!scene?.firstElementChild || main.dataset.active !== '0' || checking ||
            main.querySelector('.panelAnchor')?.hidden !== full || sent === full) return;
        checking = true;
        requestAnimationFrame(() => requestAnimationFrame(() => {
          if (!root) { root = main; layer = scene; width = innerWidth; height = innerHeight; }
          const box = main.getBoundingClientRect();
          broken ||= main !== root || layer !== scene || !scene.isConnected || innerWidth !== width ||
            innerHeight !== height || box.x !== 0 || box.y !== 0 ||
            Math.abs(box.width - width) > 1 || Math.abs(box.height - height) > 1;
          sent = full;
          checking = false;
          window.chrome.webview.postMessage(broken ? {cmd:'prev'} : {cmd:'folia_handwriting',enabled:full});
        }));
      }
      new MutationObserver(inspect).observe(document.documentElement, {
        subtree:true,childList:true,attributes:true,attributeFilter:['hidden','data-mode','data-active','data-am-fullscreen']
      });
      inspect();
    })();
    </script>"#);
    let spec = || WebViewPluginSpec::Directory {
        plugin_id: FOLIA_WEBVIEW_PLUGIN_ID.into(),
        root_dir: files.root.clone(),
        entry: "index.html".into(),
    };
    let hwnd = parent.0.0 as isize;
    let size = WebViewBounds::new(0, 0, 1280, 720);
    host.mount_with_display(hwnd, size, spec(), false, &display, false);
    host.set_visible(true);
    host.push_track(WebViewTrackState { title: "Anonymous".into(), duration_ms: 10000., ..Default::default() });
    host.push_lyrics_payload(&fixture());
    host.push_clock(WebViewClockState::for_stage(1.5, 10., false, 160, FOLIA_WEBVIEW_PLUGIN_ID, false));
    wait_ack(&mut host, false);
    let child = unsafe { GetWindow(parent.0, GW_CHILD) }.unwrap();
    pump_until("visible initial scene", || {
        host.poll_state();
        stage_matches(parent.0, child, size)
    });
    let browser = host.browser_pid().unwrap();
    for (i, full) in [false, true, false, true, false, true, false].into_iter().enumerate() {
        assert!(matches!(host.mount_with_display(hwnd, size, spec(), false, &display, full),
                         WebViewMountState::Mounted { .. }));
        if !full {
            host.record_surface(StageSurface::Back, RectF::new(18., 6., 38., 38.), 19., 1.);
            host.record_surface(StageSurface::WindowControls, RectF::new(1080., 6., 180., 38.), 19., 1.);
            host.record_surface(StageSurface::Player, RectF::new(260., 610., 760., 62.), 31., 1.);
        }
        host.finish_legacy_menus();
        pump_until("chrome masks without hiding the stage", || {
            assert!(stage_matches(parent.0, child, size));
            let hit = |x, y| unsafe {
                ChildWindowFromPointEx(parent.0, POINT { x, y }, CWP_SKIPDISABLED) == child
            };
            hit(640, 1) && hit(640, 719) && hit(2, 640) && hit(36, 25) == full &&
                hit(1100, 25) == full && hit(640, 640) == full
        });
        if i > 0 {
            wait_ack(&mut host, full);
        }
        assert_eq!(host.browser_pid(), Some(browser));
    }
    stress_close(&mut host);
}

#[test]
#[ignore = "requires an isolated AM_LIGHT_TEST_FOLIA_HTML public bundle"]
fn folia_webview2_offscreen_loading_fullscreen() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let fixture_dir = public_fixture_with(r#"<script>
    (() => {
      const ack = enabled => window.chrome.webview.postMessage({cmd:"folia_handwriting", enabled});
      let waiting = false, sent = false;
      const check = () => {
        const panel = document.querySelector("main.scene .panelAnchor");
        if (!waiting || !panel || sent || !panel.hidden ||
            document.documentElement.dataset.amFullscreen !== "true") return;
        sent = true;
        ack(true);
      };
      new MutationObserver(check).observe(document.documentElement, {subtree:true,childList:true,
        attributes:true,attributeFilter:["hidden","data-am-fullscreen"]});
      window.AMLyrics.onLyrics(doc => {
        if (!waiting && doc.loading && doc.lines.length === 0) {
          waiting = true;
          ack(false);
          check();
        }
      });
    })();
    </script>"#);
    let parent = HiddenParent::new();
    let mut host = LyricsWebViewHost::new();
    let spec = || WebViewPluginSpec::Directory {
        plugin_id: FOLIA_WEBVIEW_PLUGIN_ID.into(),
        root_dir: fixture_dir.root.clone(),
        entry: "index.html".into(),
    };
    let normal = WebViewBounds::new(0, 58, 1280, 585);
    let full = WebViewBounds::new(0, 0, 1280, 720);
    let settings = FoliaDisplay::default();
    host.mount_with_display(parent.0.0 as isize, normal, spec(), false, &settings, false);
    host.set_visible(true);
    host.push_track(WebViewTrackState {
        title: "Anonymous".into(), duration_ms: 10000., ..Default::default()
    });
    host.push_clock(WebViewClockState::for_stage(1.5, 10., false, 60, FOLIA_WEBVIEW_PLUGIN_ID, false));
    wait_ack(&mut host, false);
    let child = unsafe { GetWindow(parent.0, GW_CHILD) }.unwrap();
    let profile = host.user_data_dir().unwrap().to_owned();
    host.mount_with_display(parent.0.0 as isize, full, spec(), false, &settings, true);
    wait_ack(&mut host, true);
    // Neither the two-rAF fallback nor the HUD update may show the silence
    // page while a lyrics download is outstanding.
    let start = Instant::now();
    pump_until("no transient silence", || {
        assert!(!matches!(host.poll_state(), WebViewMountState::Mounted { .. }));
        assert_eq!(unsafe { GetWindowLongPtrW(child, GWL_STYLE) } & WS_VISIBLE.0 as isize, 0);
        start.elapsed() >= Duration::from_millis(250)
    });
    host.push_lyrics_payload(&fixture());
    pump_until("fullscreen presentation", || {
        matches!(host.poll_state(), WebViewMountState::Mounted { .. })
            && stage_matches(parent.0, child, full)
    });
    stress_close(&mut host);
    pump_until("pending stage cleanup", || {
        active_bridge_server_count() == 0 && active_instance_count() == 0
            && stage_runner::pump_count() == 0 && !profile.exists()
    });
}

// The original timing observer acknowledges matching text on the active line,
// a host clock jump, and fullscreen round trips using the isolated channel.
// The test drains that channel into assertions. No commands are dispatched.
const OBSERVE: &str = r#"<script>
(() => {
 let phase = 0;
 const tick = () => {
  const main = document.querySelector('main.scene');
  if (!main || main.dataset.paused !== 'true') return;
  const full = document.documentElement.dataset.amFullscreen === 'true';
  const title = phase ? 'Omega' : 'Alpha';
  const active = main.dataset.active === (phase ? '1' : '0');
  if (phase > 2 || full !== (phase === 1) || !active || !main.textContent.includes(title)) return;
  const step = phase++;
  const ack = enabled => window.chrome.webview.postMessage({cmd:'folia_handwriting', enabled});
  if (step < 2) return ack(step === 1);
  clearInterval(timer);
  // Decode public files only after startup and seek timings were collected.
  const files = /*MEDIA*/;
  Promise.all(files.map(async path => {
    const url = window.AMLyrics.assetUrl(path);
    if (path.endsWith('.woff2')) {
      await new FontFace('LocalFixture','url("'+url+'")').load();
    } else {
      const image = new Image();
      image.src = url;
      await image.decode();
    }
  })).then(() => ack(false), () => ack(true));
 };
 const timer = setInterval(tick, 10);
 new MutationObserver(tick).observe(document.documentElement,
   {childList:true, subtree:true, attributes:true, attributeFilter:['data-active','data-am-fullscreen','data-paused']});
})();
</script>"#;

// Keep the stricter check separate so the timing fixture and its three
// acknowledgements stay identical. Classic renders the text twice. Check
// GlowWord's body inside the expected timed line, excluding the glow layer,
// subtitles, exiting lines and the error boundary's plain-text fallback.
const OBSERVE_WORDS: &str = r#"<script>
(() => {
 let phase = 0;
 const tick = () => {
  const main = document.querySelector('main.scene[data-mode="classic"]:not([data-preset])');
  if (!main || main.dataset.paused !== 'true') return;
  const expected = phase % 2;
  const failed = !!main.querySelector('.recovery');
  if (!failed) {
   if (main.dataset.active !== String(expected)) return;
   const line = main.querySelector('.max-w-6xl[data-overlap-fit-line="' + expected * 5 + '"]');
   const body = line?.querySelector('.origin-center.whitespace-nowrap > span.relative.z-10.block:not([aria-hidden="true"])');
   if (!body || body.textContent.trim() !== (expected ? 'Omega' : 'Alpha')) return;
   const rect = body.getBoundingClientRect();
   if (!(rect.width > 0 && rect.height > 0)) return;
  }
  ++phase;
  if (failed || phase === 3) {
   clearInterval(timer);
   watcher.disconnect();
  }
  // The opposite acknowledgement makes a recovery fail immediately.
  window.chrome.webview.postMessage({cmd:'folia_handwriting', enabled:failed ? expected === 0 : expected === 1});
 };
 const timer = setInterval(tick, 10);
 const watcher = new MutationObserver(tick);
 watcher.observe(document.documentElement, {childList:true, subtree:true, attributes:true,
   attributeFilter:['data-active','data-paused','data-overlap-fit-line']});
})();
</script>"#;

#[test]
#[ignore = "requires an isolated AM_LIGHT_TEST_FOLIA_HTML public bundle"]
fn folia_webview2_offscreen_pending_lyrics_after_first_paint() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let fixture_dir = public_fixture_with(r#"<script>
(() => {
  // Arm only after the host sees the hard presentation deadline. Check
  // actual computed styles rather than treating DOM presence as visibility.
  let step = 0, armed = false, enriched = false;
  const visible = el => el && getComputedStyle(el).visibility === "visible" &&
    el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0;
  function check() {
    if (!armed || step > 8) return;
    const main = document.querySelector("main.scene");
    if (!main) return;
    const silence = main.querySelector(".silence");
    const lines = step === 1 || step === 8;
    const empty = step === 3 || step === 4 || step === 6;
    if (lines) {
      if (silence || !main.querySelector("[data-visualizer-style]")) return;
    } else {
      const bg = main.querySelector(".underlay");
      const label = silence?.querySelector("small");
      const demo = silence?.querySelector(".tryDemo");
      if (step === 4 && !enriched) return;
      if (!visible(bg) || getComputedStyle(bg).backgroundImage === "none" ||
          !visible(silence) || !label || !demo ||
          silence.querySelector("h1")?.textContent !== (step === 0 ? "First" : "Second") ||
          !!visible(label) !== empty || !!visible(demo) !== empty) return;
    }
    step++;
    window.chrome.webview.postMessage({cmd:"folia_handwriting",enabled:lines || empty});
  }
  new MutationObserver(check).observe(document.documentElement, {childList:true, subtree:true,
    characterData:true, attributes:true, attributeFilter:["data-am-lyrics-empty"]});
  window.AMLyrics.onClock(clock => {
    if (clock.anchorPosMs === 1500) { armed = true; queueMicrotask(check); }
  });
  window.AMLyrics.onTrack(track => {
    if (track.album === "Updated") { enriched = true; queueMicrotask(check); }
  });
})();
</script>"#);
    let parent = HiddenParent::new();
    let mut host = LyricsWebViewHost::new();
    let mut profiles = Vec::new();
    let started = Instant::now();
    stress_mount(&mut host, parent.0, &fixture_dir, &mut profiles);
    let track = |title: &str, id: &str, album: &str| WebViewTrackState {
        title: title.into(), catalog_id: Some(id.into()), album: album.into(),
        duration_ms: 10000., ..Default::default()
    };
    host.set_visible(true);
    host.push_track(track("First", "1", ""));
    pump_until("waiting scene after presentation deadline", || {
        matches!(host.poll_state(), WebViewMountState::Mounted { .. })
    });
    assert!(started.elapsed() >= Duration::from_millis(2200));
    host.push_clock(WebViewClockState::for_stage(1.5, 10., false, 60, FOLIA_WEBVIEW_PLUGIN_ID, false));
    wait_ack(&mut host, false);
    host.push_lyrics_payload(&fixture());
    wait_ack(&mut host, true);

    host.push_track(track("Second", "2", ""));
    wait_ack(&mut host, false);
    host.push_lyrics_payload(&WebViewLyricsPayload::default());
    wait_ack(&mut host, true);
    host.push_track(track("Second", "2", "Updated"));
    wait_ack(&mut host, true);
    host.push_lyrics_payload(&WebViewLyricsPayload { loading: true, ..Default::default() });
    wait_ack(&mut host, false);
    host.push_lyrics_payload(&WebViewLyricsPayload::default());
    wait_ack(&mut host, true);
    // A different catalog item with the same title must reset an old empty
    // result immediately, even before its first lyrics packet.
    host.push_track(track("Second", "3", ""));
    wait_ack(&mut host, false);
    host.push_lyrics_payload(&fixture());
    wait_ack(&mut host, true);
    stress_close(&mut host);
    pump_until("pending lyrics profile cleanup", || {
        active_bridge_server_count() == 0 && active_instance_count() == 0
            && stage_runner::pump_count() == 0 && profiles.iter().all(|p| !p.exists())
    });
}

// Exercise the same directory-backed HTTP and CSP code path as a real
// installation. Only public, content-addressed images and fonts are copied.
struct PublicFixture {
    root: PathBuf,
    media: Vec<String>,
}

impl PublicFixture {
    fn new(input: &std::path::Path, observer: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "amlight-folia-test-{}-{}",
            std::process::id(),
            SESSION_DIR_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let mut fixture = Self {
            root,
            media: Vec::new(),
        };
        let assets = input.parent().unwrap().join("media");
        if assets.is_dir() {
            std::fs::create_dir(fixture.root.join("media")).unwrap();
            for entry in std::fs::read_dir(&assets).unwrap() {
                let entry = entry.unwrap();
                let name = entry.file_name().into_string().unwrap();
                let (hash, ext) = name.split_once('.').unwrap();
                assert!(entry.file_type().unwrap().is_file());
                assert!(hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
                assert!(matches!(ext, "woff2" | "png"));
                let relative = format!("media/{name}");
                std::fs::copy(entry.path(), fixture.root.join(&relative)).unwrap();
                fixture.media.push(relative);
            }
        }
        let html = std::fs::read_to_string(input).unwrap();
        assert!(html.trim_end().ends_with("</body></html>"));
        let script = observer.replace("/*MEDIA*/", &serde_json::to_string(&fixture.media).unwrap());
        let html = html.replacen("</body></html>", &format!("{script}</body></html>"), 1);
        std::fs::write(fixture.root.join("index.html"), html).unwrap();
        fixture
    }
}

impl Drop for PublicFixture {
    fn drop(&mut self) {
        for name in &self.media {
            let _ = std::fs::remove_file(self.root.join(name));
        }
        let _ = std::fs::remove_file(self.root.join("index.html"));
        let _ = std::fs::remove_dir(self.root.join("media"));
        let _ = std::fs::remove_dir(&self.root);
    }
}

fn fixture() -> WebViewLyricsPayload {
    let mut lyrics = WebViewLyricsPayload {
        has_word_sync: true,
        source_name: "Apple Music 逐词歌词".into(),
        ..Default::default()
    };
    for (start_ms, text) in [(0.0, "Alpha"), (5000.0, "Omega")] {
        let end_ms = start_ms + 5000.0;
        lyrics.lines.push(WebViewLyricLine {
            start_ms,
            end_ms,
            text: text.into(),
            vocal_part: "main".into(),
            words: vec![WebViewLyricWord {
                start_ms,
                end_ms,
                text: text.into(),
                emphasized: false,
            }],
            ..Default::default()
        });
    }
    lyrics
}

fn pump() {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn public_fixture() -> PublicFixture {
    public_fixture_with(OBSERVE)
}

fn public_fixture_with(observer: &str) -> PublicFixture {
    assert_eq!(std::env::var("AM_LIGHT_TEST_SANDBOX").as_deref(), Ok("1"));
    let input = std::env::var_os("AM_LIGHT_TEST_FOLIA_HTML").expect("Set AM_LIGHT_TEST_FOLIA_HTML");
    PublicFixture::new(std::path::Path::new(&input), observer)
}

struct HiddenParent(HWND);

impl HiddenParent {
    fn new() -> Self {
        Self::with_size(1280, 720)
    }

    fn with_size(width: i32, height: i32) -> Self {
        assert!(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok());
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("Lyrics test"),
                WS_POPUP,
                -32000,
                -32000,
                width,
                height,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        Self(hwnd)
    }
}

impl Drop for HiddenParent {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
            CoUninitialize();
        }
    }
}

#[test]
#[ignore = "requires AM_LIGHT_TEST_SANDBOX=1 and AM_LIGHT_TEST_FOLIA_HTML pointing to a trusted public build"]
fn folia_webview2_offscreen_roundtrip() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let fixture_dir = public_fixture();
    eprintln!("source=directory media={}", fixture_dir.media.len());
    let parent = HiddenParent::new();
    let hwnd = parent.0;
    let mut profiles = Vec::new();
    let mut host = LyricsWebViewHost::new();
    for cycle in 1..=3 {
        let spec = WebViewPluginSpec::Directory {
            plugin_id: FOLIA_WEBVIEW_PLUGIN_ID.to_owned(),
            root_dir: fixture_dir.root.clone(),
            entry: "index.html".into(),
        };
        let t = Instant::now();
        let state = host.mount(
            hwnd.0 as isize,
            WebViewBounds::new(0, 0, 1280, 720),
            spec,
            false,
        );
        let call = t.elapsed();
        if let WebViewMountState::FallbackNative { reason } = state {
            panic!("mount: {reason}");
        }
        let path = host.user_data_dir().unwrap().to_owned();
        assert!(!profiles.contains(&path));
        profiles.push(path);
        host.set_visible(true);
        host.push_track(WebViewTrackState {
            title: "Anonymous".into(),
            duration_ms: 10000.,
            ..Default::default()
        });
        host.push_lyrics_payload(&fixture());
        host.push_clock(WebViewClockState::for_stage(
            1.5,
            10.,
            false,
            60,
            FOLIA_WEBVIEW_PLUGIN_ID,
            false,
        ));
        let mut arrivals = Vec::new();
        let mut mounted = None;
        let mut max_pump = Duration::ZERO;
        let mut max_calls = Duration::ZERO;
        let mut max_dispatch = Duration::ZERO;
        while t.elapsed() < Duration::from_secs(14) {
            let turn = Instant::now();
            pump();
            let calls = Instant::now();
            max_dispatch = max_dispatch.max(calls.duration_since(turn));
            match host.poll_state() {
                WebViewMountState::FallbackNative { reason } => panic!("stage: {reason}"),
                WebViewMountState::Mounted { .. } if mounted.is_none() => {
                    mounted = Some(t.elapsed())
                }
                _ => {}
            }
            for msg in host.drain_commands() {
                let i = arrivals.len();
                assert_eq!(msg, WebViewLyricsCommand::FoliaHandwriting(i == 1));
                arrivals.push(t.elapsed());
                match i {
                    0 => {
                        host.set_bounds(WebViewBounds::new(0, 0, 961, 541));
                        host.set_fullscreen(true);
                        host.push_clock(WebViewClockState::for_stage(
                            6.5,
                            10.,
                            false,
                            120,
                            FOLIA_WEBVIEW_PLUGIN_ID,
                            false,
                        ));
                    }
                    1 => host.set_fullscreen(false),
                    2 => {}
                    _ => panic!("unexpected extra acknowledgement"),
                }
            }
            max_calls = max_calls.max(calls.elapsed());
            max_pump = max_pump.max(turn.elapsed());
            if mounted.is_some() && arrivals.len() == 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(3));
        }
        let clients = host
            .session
            .as_ref()
            .map_or(0, |s| s.bridge.ws_client_count());
        let destroy = Instant::now();
        host.unmount();
        eprintln!("cycle={cycle} synchronous_mount={call:?} stage={mounted:?} DOM={arrivals:?} sockets={clients} synchronous_close={:?} max_test_pump={max_pump:?} max_dispatch={max_dispatch:?} max_host_calls={max_calls:?}",destroy.elapsed());
        assert!(!host.is_mounted());
        assert!(mounted.is_some() && clients == 1 && arrivals.len() == 3);
    }
    let end = Instant::now() + Duration::from_secs(12);
    while (active_bridge_server_count() != 0
        || active_instance_count() != 0
        || profiles.iter().any(|dir| dir.exists()))
        && Instant::now() < end
    {
        pump();
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(host);
    drop(parent);
    assert_eq!(active_bridge_server_count(), 0);
    assert_eq!(active_instance_count(), 0);
    assert!(profiles.iter().all(|dir| !dir.exists()));
    let directory = fixture_dir.root.clone();
    drop(fixture_dir);
    assert!(!directory.exists());
}

fn pump_until(label: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        pump();
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "timeout waiting for {label}");
        std::thread::sleep(Duration::from_millis(3));
    }
}

fn stress_mount(
    host: &mut LyricsWebViewHost,
    parent: HWND,
    fixture: &PublicFixture,
    profiles: &mut Vec<PathBuf>,
) {
    let state = host.mount(
        parent.0 as isize,
        WebViewBounds::new(0, 0, 1280, 720),
        WebViewPluginSpec::Directory {
            plugin_id: FOLIA_WEBVIEW_PLUGIN_ID.into(),
            root_dir: fixture.root.clone(),
            entry: "index.html".into(),
        },
        false,
    );
    if let WebViewMountState::FallbackNative { reason } = state {
        panic!("mount: {reason}");
    }
    let dir = host.user_data_dir().unwrap().to_owned();
    assert!(dir.is_dir() && !profiles.contains(&dir));
    profiles.push(dir);
}

fn stress_close(host: &mut LyricsWebViewHost) {
    host.unmount();
    assert!(!host.is_mounted() && !host.is_mounting());
    assert!(host.user_data_dir().is_none() && host.drain_commands().is_empty());
}

fn stage_matches(parent: HWND, child: HWND, bounds: WebViewBounds) -> bool {
    let mut rect = RECT::default();
    let mut origin = [POINT::default()];
    unsafe {
        if !IsChild(parent, child).as_bool() || GetClientRect(child, &mut rect).is_err() {
            return false;
        }
        let _ = MapWindowPoints(Some(child), Some(parent), &mut origin);
        GetWindowLongPtrW(child, GWL_STYLE) & WS_VISIBLE.0 as isize != 0
            && (origin[0].x, origin[0].y, rect.right, rect.bottom)
                == (bounds.x, bounds.y, bounds.width, bounds.height)
    }
}

fn check_menu(parent: HWND, child: HWND, main: bool, sub: bool) -> bool {
    unsafe {
        let region = CreateRectRgn(0, 0, 1, 1);
        assert!(!region.is_invalid());
        let clipped = GetWindowRgn(child, region) != RGN_ERROR;
        let matches = clipped == main
            && (!clipped
                || (!PtInRegion(region, 360, 120).as_bool()
                    && PtInRegion(region, 518, 270).as_bool()
                    && PtInRegion(region, 600, 260).as_bool() != sub));
        let _ = DeleteObject(region.into());
        matches
            && IsWindowEnabled(child).as_bool() != main
            && ChildWindowFromPointEx(parent, POINT { x: 30, y: 130 }, CWP_SKIPDISABLED)
                == if main { parent } else { child }
    }
}

fn wait_ack(host: &mut LyricsWebViewHost, enabled: bool) {
    pump_until("synthetic DOM acknowledgement", || {
        if let WebViewMountState::FallbackNative { reason } = host.poll_state() {
            panic!("stage: {reason}");
        }
        let commands = host.drain_commands();
        if commands.is_empty() {
            return false;
        }
        assert_eq!(commands, [WebViewLyricsCommand::FoliaHandwriting(enabled)]);
        true
    });
}

#[test]
#[ignore = "requires AM_LIGHT_TEST_SANDBOX=1 and AM_LIGHT_TEST_FOLIA_HTML pointing to a trusted public build"]
fn folia_webview2_offscreen_words() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let fixture_dir = public_fixture_with(OBSERVE_WORDS);
    let parent = HiddenParent::new();
    let mut host = LyricsWebViewHost::new();
    let mut profiles = Vec::new();
    stress_mount(&mut host, parent.0, &fixture_dir, &mut profiles);
    host.set_visible(true);
    host.push_track(WebViewTrackState {
        title: "Anonymous".into(),
        duration_ms: 10000.,
        ..Default::default()
    });
    host.push_lyrics_payload(&fixture());
    for (position, second) in [(1.5, false), (6.5, true), (1.5, false)] {
        host.push_clock(WebViewClockState::for_stage(
            position,
            10.,
            false,
            60,
            FOLIA_WEBVIEW_PLUGIN_ID,
            false,
        ));
        wait_ack(&mut host, second);
    }
    stress_close(&mut host);
    drop(host);
    pump_until("word fixture teardown", || {
        active_bridge_server_count() == 0
            && active_instance_count() == 0
            && stage_runner::pump_count() == 0
            && unsafe { GetWindow(parent.0, GW_CHILD) }.is_err()
            && profiles.iter().all(|p| !p.exists())
    });
    drop(parent);
    let directory = fixture_dir.root.clone();
    drop(fixture_dir);
    assert!(!directory.exists());
}

#[test]
#[ignore = "requires AM_LIGHT_TEST_SANDBOX=1 and AM_LIGHT_TEST_FOLIA_HTML pointing to a trusted public build"]
fn folia_webview2_offscreen_stress() {
    use super::win32_com::ComPhase;

    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let fixture_dir = public_fixture();
    let parent = HiddenParent::new();
    let hwnd = parent.0;
    let mut host = LyricsWebViewHost::new();
    let mut profiles = Vec::new();

    // No pump or cleanup wait between cancellation and the next mount.
    stress_mount(&mut host, hwnd, &fixture_dir, &mut profiles);
    stress_close(&mut host);
    for wait_for_page in [false, true] {
        stress_mount(&mut host, hwnd, &fixture_dir, &mut profiles);
        pump_until("in-flight WebView2 initialization", || {
            let phase = host.session.as_ref().unwrap().com.phase_and_pid().0;
            match phase {
                ComPhase::CreatingEnv => false,
                ComPhase::CreatingController => !wait_for_page,
                ComPhase::WaitingForPage => true,
                other => panic!("missed cancellation phase: {other:?}"),
            }
        });
        stress_close(&mut host);
    }
    stress_mount(&mut host, hwnd, &fixture_dir, &mut profiles);
    host.push_track(WebViewTrackState {
        title: "Anonymous".into(),
        duration_ms: 10000.,
        ..Default::default()
    });
    host.push_lyrics_payload(&fixture());
    let clock = |position| {
        WebViewClockState::for_stage(position, 10., false, 60, FOLIA_WEBVIEW_PLUGIN_ID, false)
    };
    host.push_clock(clock(1.5));
    wait_ack(&mut host, false);
    pump_until("only the reopened stage", || {
        match host.poll_state() {
            WebViewMountState::FallbackNative { reason } => panic!("stage: {reason}"),
            WebViewMountState::Mounted { .. } => {}
            _ => return false,
        }
        let Ok(child) = (unsafe { GetWindow(hwnd, GW_CHILD) }) else {
            return false;
        };
        active_instance_count() == 1
            && active_bridge_server_count() == 1
            && host.session.as_ref().unwrap().bridge.ws_client_count() == 1
            && unsafe { GetWindow(child, GW_HWNDNEXT) }.is_err()
            && stage_matches(hwnd, child, WebViewBounds::new(0, 0, 1280, 720))
    });
    let child = unsafe { GetWindow(hwnd, GW_CHILD) }.unwrap();
    let menu_bounds = WebViewBounds::new(0, 90, 750, 420);
    host.set_bounds(menu_bounds);
    pump_until("menu stage geometry", || {
        stage_matches(hwnd, child, menu_bounds)
    });
    let main = RectF::new(200., 120., 140., 250.);
    let sub = RectF::new(350., 200., 100., 90.);
    host.block_stage_input(true);
    host.record_legacy_menu(false, main, 28., 1.5);
    host.record_legacy_menu(true, sub, 22., 1.5);
    host.finish_legacy_menus();
    pump_until("disabled stage and both menu clips", || {
        check_menu(hwnd, child, true, true)
    });
    host.record_legacy_menu(false, main, 28., 1.5);
    host.finish_legacy_menus();
    pump_until("submenu clip removed", || {
        check_menu(hwnd, child, true, false)
    });
    host.finish_legacy_menus();
    host.block_stage_input(false);
    pump_until("stage input and region restored", || {
        check_menu(hwnd, child, false, false)
    });

    // Rapid geometry updates may coalesce. The final HWND and DOM must agree.
    for i in 0..32 {
        host.set_bounds(WebViewBounds::new(i, 2 * i, 901 + i, 501 + i));
        host.set_fullscreen(i % 2 != 0);
    }
    let full = WebViewBounds::new(0, 0, 1280, 720);
    host.set_bounds(full);
    pump_until("final fullscreen bounds", || {
        stage_matches(hwnd, child, full)
    });
    host.push_clock(clock(6.5));
    wait_ack(&mut host, true);
    host.set_fullscreen(false);
    host.set_bounds(menu_bounds);
    wait_ack(&mut host, false);
    pump_until("restored windowed bounds", || {
        stage_matches(hwnd, child, menu_bounds)
    });
    stress_close(&mut host);
    drop(host);

    let clean = || {
        active_instance_count() == 0
            && active_bridge_server_count() == 0
            && unsafe { IsWindow(Some(hwnd)) }.as_bool()
            && unsafe { GetWindow(hwnd, GW_CHILD) }.is_err()
            && profiles.iter().all(|p| !p.exists())
    };
    pump_until("worker teardown and all profile removals", clean);
    let quiet = Instant::now();
    pump_until("late initialization callbacks", || {
        assert!(clean(), "retired stage or profile reappeared");
        quiet.elapsed() >= Duration::from_secs(2)
    });
    drop(parent);
    let directory = fixture_dir.root.clone();
    drop(fixture_dir);
    assert!(!directory.exists());
}

#[test]
#[ignore = "requires AM_LIGHT_TEST_SANDBOX=1 and AM_LIGHT_TEST_FOLIA_HTML pointing to a trusted public build"]
fn folia_webview2_offscreen_owner_exit() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let fixture_dir = public_fixture();
    let mut profiles = Vec::new();
    for loaded in [false, true] {
        let parent = HiddenParent::new();
        let mut host = LyricsWebViewHost::new();
        stress_mount(&mut host, parent.0, &fixture_dir, &mut profiles);
        pump_until("child before parent teardown", || {
            let phase = host.session.as_ref().unwrap().com.phase_and_pid().0;
            if loaded {
                matches!(phase, win32_com::ComPhase::Ready)
            } else {
                unsafe { GetWindow(parent.0, GW_CHILD) }.is_ok()
            }
        });
        let start = Instant::now();
        stress_close(&mut host);
        let hwnd = parent.0;
        drop(parent);
        assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
        eprintln!("parent gone loaded={loaded} after={:?}", start.elapsed());
        pump_until("no children or profiles after owner destruction", || {
            active_bridge_server_count() == 0
                && active_instance_count() == 0
                && stage_runner::pump_count() == 0
                && profiles.iter().all(|p| !p.exists())
        });
    }
}
