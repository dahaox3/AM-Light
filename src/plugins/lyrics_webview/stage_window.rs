//! A host-owned input boundary for the windowed WebView2 controller.
//! Keep all HWND operations on the UI thread and outside the COM session lock.

use super::WebViewBounds;
use crate::theme::RectF;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, SetWindowRgn, RGN_AND, RGN_DIFF, RGN_ERROR,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetForegroundWindow, IsChild, RegisterClassExW,
    SetWindowPos, ShowWindow, WNDCLASSEXW,
    SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOWNA, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct MenuShape {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    diameter: i32,
}

impl MenuShape {
    fn from_dips(stage: WebViewBounds, rect: RectF, radius: f32, scale: f32) -> Option<Self> {
        Self::physical(rect, radius, scale)?.local(stage)
    }

    // Keep the rounded card in parent pixels until the STA knows the actual
    // child origin. An explicit empty card clips everything, unlike None.
    pub(super) fn sheet(card: Option<(RectF, f32)>, dpi: f32) -> Option<Self> {
        card.map(|(r, radius)| Self::physical(r, radius, dpi).unwrap_or_default())
    }

    fn physical(rect: RectF, radius: f32, scale: f32) -> Option<Self> {
        let [x, y, right, bottom, diameter] =
            [rect.x, rect.y, rect.right(), rect.bottom(), 2.0 * radius].map(|v| v * scale);
        if scale <= 0.0 || right <= x || bottom <= y
            || ![x, y, right, bottom, diameter].iter().all(|v| v.is_finite())
        {
            return None;
        }
        let (left, top) = (x.floor() as i32, y.floor() as i32);
        let (right, bottom) = (right.ceil() as i32, bottom.ceil() as i32);
        let max_diameter = right.checked_sub(left)?.min(bottom.checked_sub(top)?);
        let diameter = (diameter.round() as i32).clamp(0, max_diameter);
        Some(Self { left, top, right, bottom, diameter })
    }

    fn local(self, stage: WebViewBounds) -> Option<Self> {
        // Translate the complete outline before clipping. Intersecting the menu and
        // stage first would introduce spurious rounded corners at the control bar.
        let left = self.left.checked_sub(stage.x)?;
        let top = self.top.checked_sub(stage.y)?;
        let right = self.right.checked_sub(stage.x)?;
        let bottom = self.bottom.checked_sub(stage.y)?;
        if left >= stage.width || top >= stage.height || right <= 0 || bottom <= 0
            || right <= left || bottom <= top
        {
            return None;
        }
        Some(Self { left, top, right, bottom, diameter: self.diameter })
    }
}

type MenuShapes = [Option<MenuShape>; super::SURFACE_COUNT];

pub(super) struct StageWindow {
    owner: isize,
    hwnd: isize,
    bounds: WebViewBounds,
    visible: bool,
    input_blocked: bool,
    pending: MenuShapes,
    applied: Option<(WebViewBounds, Option<MenuShape>, MenuShapes)>,
}

unsafe extern "system" fn stage_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

impl StageWindow {
    pub(super) fn create(owner: isize, bounds: WebViewBounds) -> Result<Self, String> {
        // A dedicated parent avoids depending on Edge's private HWND names or
        // disabling unrelated controls. It stays hidden until the controller is ready.
        // A STATIC control erases newly exposed pixels with the Windows
        // control color before Edge catches up. Use a brushless clipping
        // parent. The player always paints an opaque stage underneath it.
        static CLASS: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
        let name = w!("AMLightLyricsStageWindow");
        let instance = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
        if *CLASS.get_or_init(|| unsafe {
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(stage_proc),
                hInstance: instance.into(),
                lpszClassName: name,
                ..Default::default()
            })
        }) == 0 {
            let error = windows::core::Error::from_thread();
            return Err(format!("创建 WebView2 歌词舞台窗口失败: {error}"));
        }
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                name,
                w!(""),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                bounds.x,
                bounds.y,
                bounds.width.max(0),
                bounds.height.max(0),
                Some(HWND(owner as _)),
                None,
                Some(instance.into()),
                None,
            )
        }.map_err(|e| format!("创建 WebView2 歌词舞台窗口失败: {e}"))?;
        Ok(Self {
            owner,
            hwnd: hwnd.0 as isize,
            bounds,
            visible: false,
            input_blocked: false,
            pending: [None; super::SURFACE_COUNT],
            applied: None,
        })
    }

    pub(super) fn hwnd(&self) -> isize {
        self.hwnd
    }

    pub(super) fn local_bounds(&self) -> WebViewBounds {
        WebViewBounds::new(0, 0, self.bounds.width, self.bounds.height)
    }

    pub(super) fn set_bounds(&mut self, bounds: WebViewBounds) -> bool {
        if self.bounds == bounds {
            return false;
        }
        let moved = unsafe {
            SetWindowPos(
                HWND(self.hwnd as _),
                None,
                bounds.x,
                bounds.y,
                bounds.width.max(0),
                bounds.height.max(0),
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        };
        if moved.is_err() {
            return false;
        }
        self.bounds = bounds;
        true
    }

    pub(super) fn show(&mut self, visible: bool) {
        if self.visible != visible {
            self.visible = visible;
            unsafe {
                // The parent can already have destroyed this child on exit.
                let child = HWND(self.hwnd as _);
                if IsChild(HWND(self.owner as _), child).as_bool() {
                    let _ = ShowWindow(child, if visible { SW_SHOWNA } else { SW_HIDE });
                }
            }
        }
    }

    pub(super) fn block_input(&mut self, blocked: bool) {
        if self.input_blocked == blocked {
            return;
        }
        self.input_blocked = blocked;
        unsafe {
            let owner = HWND(self.owner as _);
            // Disabled children are skipped by Win32 hit testing, including clicks
            // outside the menu and in the hover corridor to a cascading submenu.
            let _ = EnableWindow(HWND(self.hwnd as _), !blocked);
            if blocked && GetForegroundWindow() == owner {
                // The browser may still own keyboard focus after a lyric seek.
                let _ = SetFocus(Some(owner));
            }
        }
    }

    pub(super) fn record_surface(&mut self, slot: usize, rect: RectF, radius: f32, scale: f32) {
        self.pending[slot] = MenuShape::from_dips(self.bounds, rect, radius, scale);
    }

    #[cfg(test)]
    fn record_menu(&mut self, submenu: bool, rect: RectF, radius: f32, scale: f32) {
        self.record_surface(usize::from(submenu), rect, radius, scale)
    }

    /// Expose only the native control silhouettes in the opaque host beneath the
    /// browser. This works for both DirectComposition and HWND swap chains.
    pub(super) fn finish_menus(&mut self) {
        self.finish_sheet(None);
    }

    pub(super) fn finish_sheet(&mut self, sheet: Option<MenuShape>) {
        let shapes = std::mem::take(&mut self.pending);
        let sheet = sheet.map(|s| s.local(self.bounds).unwrap_or_default());
        let next = (sheet.is_some() || shapes.iter().any(Option::is_some))
            .then_some((self.bounds, sheet, shapes));
        if self.applied == next {
            return;
        }
        let hwnd = HWND(self.hwnd as _);
        unsafe {
            if next.is_none() {
                if SetWindowRgn(hwnd, None, true) != 0 {
                    self.applied = None;
                }
                return;
            }
            let region = CreateRectRgn(0, 0, self.bounds.width, self.bounds.height);
            if region.is_invalid() {
                return;
            }
            // First intersect with the sheet, then subtract every native
            // surface. A single SetWindowRgn prevents exposing the player bar
            // between two updates. Only the final region goes to Windows.
            let operations = sheet.into_iter().map(|s| (s, RGN_AND))
                .chain(shapes.into_iter().flatten().map(|s| (s, RGN_DIFF)));
            for (m, operation) in operations {
                let cut = if m.diameter == 0 {
                    CreateRectRgn(m.left, m.top, m.right, m.bottom)
                } else {
                    CreateRoundRectRgn(m.left, m.top, m.right, m.bottom, m.diameter, m.diameter)
                };
                if cut.is_invalid() {
                    let _ = DeleteObject(region.into());
                    return;
                }
                let result = CombineRgn(Some(region), Some(region), Some(cut), operation);
                let _ = DeleteObject(cut.into());
                if result == RGN_ERROR {
                    let _ = DeleteObject(region.into());
                    return;
                }
            }
            // Win32 takes ownership only after a successful SetWindowRgn.
            if SetWindowRgn(hwnd, Some(region), true) != 0 {
                self.applied = next;
            } else {
                let _ = DeleteObject(region.into());
            }
        }
    }
}

impl Drop for StageWindow {
    fn drop(&mut self) {
        unsafe {
            let child = HWND(self.hwnd as _);
            if IsChild(HWND(self.owner as _), child).as_bool() {
                let _ = DestroyWindow(child);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{GetWindowRgn, PtInRegion};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    use windows::Win32::UI::WindowsAndMessaging::{
        ChildWindowFromPointEx, GetWindowLongPtrW, IsWindow, CWP_SKIPDISABLED, GWL_STYLE,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
    };

    struct HiddenPlayer(HWND);

    impl HiddenPlayer {
        fn new() -> Self {
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
                Self(CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("STATIC"), w!(""), WS_POPUP, -32000, -32000, 800, 600,
                    None, None, None, None,
                ).unwrap())
            }
        }
    }

    impl Drop for HiddenPlayer {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
                CoUninitialize();
            }
        }
    }

    #[test]
    fn webview_overlay_stage_keeps_one_brushless_window_across_fullscreen() {
        use windows::Win32::UI::WindowsAndMessaging::{GetClassLongPtrW, GCLP_HBRBACKGROUND};
        let parent = HiddenPlayer::new();
        let normal = WebViewBounds::new(0, 131, 3105, 1494);
        let full = WebViewBounds::new(0, 0, 3840, 2160);
        let mut stage = StageWindow::create(parent.0.0 as isize, normal).unwrap();
        stage.show(true);
        let original = stage.hwnd();
        for bounds in [full, normal, full, normal] {
            assert!(stage.set_bounds(bounds));
            assert_eq!(original, stage.hwnd());
            assert!(stage.visible);
            unsafe {
                let child = HWND(original as _);
                assert_eq!(GetClassLongPtrW(child, GCLP_HBRBACKGROUND), 0);
                assert_ne!(GetWindowLongPtrW(child, GWL_STYLE) & WS_VISIBLE.0 as isize, 0);
            }
        }
    }

    #[test]
    fn webview_overlay_routes_input_without_hiding_stage_and_releases_hwnd() {
        let parent = HiddenPlayer::new();
        let mut stage = StageWindow::create(
            parent.0.0 as isize, WebViewBounds::new(10, 90, 700, 400),
        ).unwrap();
        stage.show(true);
        let child = HWND(stage.hwnd() as _);
        for blocked in [false, true, true, false, true, false] {
            stage.block_input(blocked);
            unsafe {
                assert_eq!(IsWindowEnabled(child).as_bool(), !blocked);
                assert_ne!(GetWindowLongPtrW(child, GWL_STYLE) & WS_VISIBLE.0 as isize, 0);
                assert_eq!(
                    ChildWindowFromPointEx(parent.0, POINT { x: 300, y: 150 }, CWP_SKIPDISABLED),
                    if blocked { parent.0 } else { child },
                );
            }
        }
        drop(stage);
        assert!(!unsafe { IsWindow(Some(child)) }.as_bool());
    }

    #[test]
    fn webview_overlay_legacy_clips_both_rounded_menus_and_restores_stage() {
        let parent = HiddenPlayer::new();
        let mut stage = StageWindow::create(
            parent.0.0 as isize, WebViewBounds::new(0, 90, 750, 420),
        ).unwrap();
        let child = HWND(stage.hwnd() as _);
        let main = RectF::new(200.0, 120.0, 140.0, 250.0);
        let sub = RectF::new(350.0, 200.0, 100.0, 90.0);
        let visible = |x, y| unsafe {
            let region = CreateRectRgn(0, 0, 1, 1);
            let clipped = GetWindowRgn(child, region) != RGN_ERROR;
            let result = !clipped || PtInRegion(region, x, y).as_bool();
            let _ = DeleteObject(region.into());
            result
        };
        for _ in 0..2 {
            stage.record_menu(false, main, 28.0, 1.5);
            stage.record_menu(true, sub, 22.0, 1.5);
            stage.finish_menus();
            assert!(visible(300, 90), "rounded corner must retain the lyrics");
            assert!(!visible(360, 120), "main menu uses stage-local pixels");
            assert!(!visible(360, 419), "the main menu extends below the stage");
            assert!(visible(518, 270), "gap between menus must retain the lyrics");
            assert!(!visible(600, 260), "submenu");
            stage.record_menu(false, main, 28.0, 1.5);
            stage.finish_menus();
            assert!(visible(600, 260));
            assert!(!visible(360, 120));
            stage.finish_menus();
            assert!(visible(360, 120));
        }
        assert!(stage.set_bounds(WebViewBounds::new(12, 130, 780, 400)));
        assert_eq!(stage.local_bounds(), WebViewBounds::new(0, 0, 780, 400));
        stage.record_menu(false, main, 28.0, 2.25);
        stage.finish_menus();
        assert!(visible(360, 120));
        assert!(!visible(580, 200));
    }

    #[test]
    fn webview_overlay_legacy_sheet_clips_menu_buttons_and_moving_player_at_fractional_dpi() {
        use crate::plugins::lyrics_webview::StageSurface;
        let parent = HiddenPlayer::new();
        let bounds = WebViewBounds::new(43, 51, 720, 480);
        let mut stage = StageWindow::create(parent.0.0 as isize, bounds).unwrap();
        let hwnd = HWND(stage.hwnd() as _);
        let visible = |x, y| unsafe {
            let region = CreateRectRgn(0, 0, 1, 1);
            let clipped = GetWindowRgn(hwnd, region) != RGN_ERROR;
            let result = !clipped || PtInRegion(region, x, y).as_bool();
            let _ = DeleteObject(region.into());
            result
        };
        let dpi = 2.25;
        let card = RectF::new(40.25, 35.5, 276., 175.);
        let sheet = MenuShape::sheet(Some((card, 18.)), dpi);
        assert_eq!(sheet, MenuShape::sheet(Some((RectF::new(40.26, 35.51, 276., 175.), 18.)), dpi));
        assert_eq!(sheet.unwrap().local(bounds).unwrap(), MenuShape {
            left: 47, top: 28, right: 669, bottom: 423, diameter: 81,
        });
        let controls = |stage: &mut StageWindow, bar_y| {
            stage.record_menu(false, RectF::new(76., 78., 58., 55.), 9., dpi);
            stage.record_menu(true, RectF::new(140., 90., 43., 43.), 8., dpi);
            stage.record_surface(StageSurface::Close as usize, RectF::new(261., 49., 34., 34.), 17., dpi);
            stage.record_surface(StageSurface::Player as usize, RectF::new(78., bar_y, 202., 45.), 22.5, dpi);
        };
        for _ in 0..2 {
            controls(&mut stage, 166.);
            stage.finish_sheet(sheet);
            assert!(!visible(48, 29), "original rounded corner");
            assert!(visible(350, 29), "inside the card");
            assert!(!visible(350, 25), "above the card");
            assert!(!visible(350, 430), "below the card");
            assert!(visible(420, 230));
            assert!(!visible(190, 175) && !visible(318, 175), "menus");
            assert!(!visible(582, 97), "native button");
            assert!(!visible(360, 380), "native player");
            assert!(visible(135, 324), "outside rounded player");
        }
        controls(&mut stage, 128.);
        stage.finish_sheet(sheet);
        assert!(visible(360, 380), "old player opening released");
        assert!(!visible(360, 305), "new player opening kept");
        controls(&mut stage, 128.);
        stage.finish_sheet(None);
        assert!(visible(48, 29), "sheet cleared");
        assert!(!visible(360, 305) && !visible(582, 97), "controls remain cut out");
        stage.finish_menus();
        assert!(stage.applied.is_none() && visible(360, 305));

        assert!(stage.set_bounds(WebViewBounds::new(143, 101, 650, 460)));
        stage.finish_sheet(sheet);
        assert!(visible(1, 1), "translate before clipping, no invented corner");
        assert!(!visible(566, 370), "actual lower right corner");
        assert!(visible(540, 220) && !visible(590, 220));
        for empty in [
            MenuShape::sheet(Some((RectF::new(0., 0., 25., 25.), 10.)), dpi),
            MenuShape::sheet(Some((RectF::new(93.2, 80., 0., 62.), 31.)), dpi),
            MenuShape::sheet(Some((card, 18.)), f32::NAN),
        ] {
            stage.finish_sheet(empty);
            assert!(!visible(1, 1) && !visible(300, 250), "empty does not mean unclipped");
        }
        stage.finish_sheet(None);
        assert!(visible(1, 1) && visible(300, 250));
        assert_eq!(stage.hwnd(), hwnd.0 as isize);
    }

    #[test]
    fn webview_overlay_fullscreen_retains_the_composition_target_and_client_size() {
        use crate::d2d_renderer::D2DRenderer;
        use crate::theme::Color;
        let parent = HiddenPlayer::new();
        let mut r = D2DRenderer::new_for_player(parent.0, 640, 360, 2.25).unwrap();
        let reserve = crate::player_surface_height((640, 360), (640, 400), 2.25, true);
        assert_eq!(reserve, 400);
        r.resize_player(640, 360, 2.25, reserve);
        if !r.premultiplied_swapchain {
            assert_eq!(unsafe { r.swap_chain.GetDesc1().unwrap() }.Height, 360);
            return;
        }
        let surface = r.target_bitmap.clone().unwrap();
        for h in [400, 360, 400, 360, 400, 360] {
            r.resize_player(640, h, 2.25, reserve);
            assert_eq!(r.target_bitmap.as_ref(), Some(&surface));
            assert_eq!(unsafe { r.swap_chain.GetDesc1().unwrap() }.Height, 400);
            assert_eq!(r.height_px, h);
            r.begin_draw(Color::rgba(23, 32, 51, 1.0));
            unsafe { r.dc.EndDraw(None, None).unwrap() };
            let (w, height, data) = r.readback_backbuffer_bgra().unwrap();
            assert_eq!((w, height), (640, h));
            assert!(data.chunks_exact(4).all(|pixel| pixel == [51, 32, 23, 255]));
        }
        drop(surface);
        r.resize(480, 320, 1.0);
        assert_eq!(unsafe { r.swap_chain.GetDesc1().unwrap() }.Height, 320);
    }

    #[test]
    fn webview_overlay_folia_transmits_live_background_only_above_opaque_backing() {
        use crate::d2d_renderer::{D2DRenderer, GlassBtnVariant};
        use crate::theme::Color;
        let parent = HiddenPlayer::new();
        let mut r = D2DRenderer::new_for_player(parent.0, 960, 540, 2.25).unwrap();
        let owner = parent.0.0 as isize;
        if !r.premultiplied_swapchain {
            r.begin_stage_frame(owner, true);
            assert!(!r.reveal_live_stage());
            return;
        }
        let surface = r.target_bitmap.clone().unwrap();
        for _ in 0..3 {
            r.begin_stage_frame(owner, true);
            assert!(r.composes_above_children);
            r.begin_draw(Color::rgb(19, 19, 22));
            assert!(r.reveal_live_stage());
            let button = RectF::new(10., 10., 34., 34.);
            let bar = RectF::new(44., 160., 336., 62.);
            r.record_stage_lens(button, 17.);
            r.record_stage_lens(bar, 31.);
            r.draw_liquid_glass_floating_button(button, 17., GlassBtnVariant::Regular,
                false, false, (-9., -9.), false);
            r.draw_player_bar_glass(bar, 31., false, None);
            assert_eq!(r.sync_stage_lenses(true).len(), 2);
            unsafe { r.dc.EndDraw(None, None).unwrap() };
            let (w, _, raw) = r.readback_backbuffer_bgra().unwrap();
            let alpha = |x: usize, y: usize| raw[4*(y*w as usize+x)+3];
            for (x,y) in [(61,61), (477,430)] {
                let a = alpha(x,y);
                assert!((20..225).contains(&a), "lens at {x},{y} alpha {a}");
            }
            assert_eq!(alpha(480,250), 0);
            r.begin_stage_frame(owner, true);
            r.begin_draw(Color::rgb(19, 19, 22));
            assert!(r.reveal_live_stage());
            assert!(r.sync_stage_lenses(false).is_empty());
            r.end_draw_and_present(false);
            assert!(r.composes_above_children);
            r.begin_stage_frame(owner, false);
            assert!(!r.reveal_live_stage());
            assert!(r.composes_above_children, "retain the backing through dismissal");
            r.begin_draw(Color::rgb(19, 19, 22));
            r.end_draw_and_present(false);
            assert!(!r.composes_above_children);
            assert_eq!(r.target_bitmap.as_ref(), Some(&surface));
        }
    }

    #[test]
    fn webview_overlay_player_keeps_stage_opaque_without_dpi_seams() {
        use crate::d2d_renderer::D2DRenderer;
        use crate::plugins::lyrics_canvas::{on_render_webview_stage, WebViewStageRenderContext};
        use crate::theme::Color;

        let parent = HiddenPlayer::new();
        let mut renderer = D2DRenderer::new_for_player(parent.0, 480, 320, 2.25).unwrap();
        assert!(!renderer.composes_above_children);
        for (is_mounted, menu) in [(false, false), (true, false), (true, true), (true, false)] {
            renderer.begin_draw(Color::rgba(0, 0, 0, 0.0));
            let ctx = WebViewStageRenderContext {
                rect: RectF::new(0.0, 0.0, 480.0 / 2.25, 320.0 / 2.25),
                plugin_id: "fixture",
                title: "",
                artist: "",
                is_playing: false,
                position_sec: 0.0,
                duration_sec: 0.0,
                glass_off: false,
                is_mounted,
                status_message: None,
            };
            let _ = on_render_webview_stage(&mut renderer, &ctx);
            if menu {
                renderer.fill_rounded_rect(
                    RectF::new(40.0, 40.0, 80.0, 50.0), 12.0, Color::rgba(30, 30, 35, 0.85),
                );
            }
            unsafe { renderer.dc.EndDraw(None, None).unwrap() };
            let (width, _, pixels) = renderer.readback_backbuffer_bgra().unwrap();
            let alpha = |x: u32, y: u32| pixels[((y * width + x) * 4 + 3) as usize];
            for (x, y) in [(0, 0), (479, 319), (7, 31), (468, 270), (90, 90), (180, 135)] {
                assert_eq!(alpha(x, y), 255, "stage ({x}, {y}), mounted={is_mounted}, menu={menu}");
            }
        }
    }
}
