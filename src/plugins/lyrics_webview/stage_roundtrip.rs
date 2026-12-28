//! Optional integration check against a *local* Folia entry, never the
//! registered plugin or its private model directory. Only the hidden test
//! window receives messages. No AppUi, player, catalog or audio device.
use super::*;
use windows::core::w;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, TranslateMessage, MSG,
    PM_REMOVE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

// The observer acknowledges the first real glyph,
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

// Exercise the same directory-backed HTTP and CSP code path as a real
// installation. Only public, content-addressed images and fonts are copied.
struct PublicFixture {
    root: PathBuf,
    media: Vec<String>,
}

impl PublicFixture {
    fn new(input: &std::path::Path) -> Self {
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
        let script = OBSERVE.replace("/*MEDIA*/", &serde_json::to_string(&fixture.media).unwrap());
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

#[test]
#[ignore = "requires AM_LIGHT_TEST_SANDBOX=1 and AM_LIGHT_TEST_FOLIA_HTML pointing to a trusted public build"]
fn folia_webview2_offscreen_roundtrip() {
    assert_eq!(std::env::var("AM_LIGHT_TEST_SANDBOX").as_deref(), Ok("1"));
    let input = std::env::var_os("AM_LIGHT_TEST_FOLIA_HTML").expect("Set AM_LIGHT_TEST_FOLIA_HTML");
    let fixture_dir = PublicFixture::new(std::path::Path::new(&input));
    eprintln!("source=directory media={}", fixture_dir.media.len());
    assert!(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok());
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("Lyrics test"),
            WS_POPUP,
            -32000,
            -32000,
            1280,
            720,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap();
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
        while t.elapsed() < Duration::from_secs(14) {
            pump();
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
        eprintln!("cycle={cycle} synchronous_mount={call:?} stage={mounted:?} DOM={arrivals:?} sockets={clients} synchronous_close={:?}",destroy.elapsed());
        assert_eq!(active_instance_count(), 0);
        assert!(mounted.is_some() && clients == 1 && arrivals.len() == 3);
    }
    let end = Instant::now() + Duration::from_secs(12);
    while (active_bridge_server_count() != 0 || profiles.iter().any(|dir| dir.exists()))
        && Instant::now() < end
    {
        pump();
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(host);
    unsafe {
        let _ = DestroyWindow(hwnd);
        CoUninitialize();
    }
    assert_eq!(active_bridge_server_count(), 0);
    assert!(profiles.iter().all(|dir| !dir.exists()));
    let directory = fixture_dir.root.clone();
    drop(fixture_dir);
    assert!(!directory.exists());
}
