//! Native pointer targets above the windowed lyrics browser. The foreground
//! visual supplies the pixels. This sibling owns only the controls' hit area.

use crate::theme::RectF;
use std::sync::OnceLock;
use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RPC_E_WRONG_THREAD, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, SetWindowRgn, ValidateRect, HRGN, RGN_ERROR,
    RGN_OR,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetParent, GetTopWindow,
    GetWindowThreadProcessId, IsChild, RegisterClassExW, SendMessageW, SetWindowPos, ShowWindow,
    WindowFromPoint, HWND_TOP, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOREDRAW, SWP_SHOWWINDOW, SW_HIDE,
    WM_ERASEBKGND, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MOUSEFIRST,
    WM_MOUSELAST, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_SETCURSOR, WM_XBUTTONDBLCLK,
    WM_XBUTTONDOWN, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_NOACTIVATE, WS_EX_NOPARENTNOTIFY,
    SetLayeredWindowAttributes, LWA_ALPHA, WS_EX_LAYERED,
};

const WM_MOUSELEAVE: u32 = 0x02a3;

unsafe extern "system" fn input_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(Some(hwnd), None);
            LRESULT(0)
        }
        WM_MOUSEFIRST..=WM_MOUSELAST | WM_MOUSELEAVE | WM_SETCURSOR => {
            let Ok(owner) = GetParent(hwnd) else { return LRESULT(0) };
            // Never send into the WebView STA, including during teardown.
            if GetWindowThreadProcessId(owner, None) != GetCurrentThreadId() {
                return LRESULT(0);
            }
            if msg == WM_MOUSELEAVE && GetCapture() == owner {
                // The owner now tracks the seek drag, including outside our region.
                return LRESULT(0);
            }
            // The player class handles a double click as two down/up pairs.
            let routed = match msg {
                WM_LBUTTONDBLCLK => WM_LBUTTONDOWN,
                WM_RBUTTONDBLCLK => WM_RBUTTONDOWN,
                WM_MBUTTONDBLCLK => WM_MBUTTONDOWN,
                WM_XBUTTONDBLCLK => WM_XBUTTONDOWN,
                _ => msg,
            };
            let w = if msg == WM_SETCURSOR { WPARAM(owner.0 as usize) } else { w };
            // Both client origins are (0,0). Wheel coordinates are already in
            // screen pixels. Dispatch now so SetCapture runs before the next move.
            let result = SendMessageW(owner, routed, Some(w), Some(l));
            if msg == WM_MOUSEMOVE && IsChild(owner, hwnd).as_bool() {
                // Arm after the owner has processed its own tracking request.
                let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                });
            }
            result
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hit {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    diameter: i32,
}

impl Hit {
    fn new(rect: RectF, radius: f32, scale: f32, size: (i32, i32)) -> Option<Self> {
        if !(rect.w > 0.0 && rect.h > 0.0) {
            return None;
        }
        // Preserve the entire outline when the moving player crosses an edge.
        // The child clips the region to its client, including at fractional DPI.
        let left = (rect.x * scale).floor() as i32;
        let top = (rect.y * scale).floor() as i32;
        let right = (rect.right() * scale).ceil() as i32;
        let bottom = (rect.bottom() * scale).ceil() as i32;
        if left >= size.0 || top >= size.1 || right <= 0 || bottom <= 0 || right <= left || bottom <= top {
            return None;
        }
        let diameter = ((radius * 2.0 * scale).round() as i32)
            .clamp(0, right.saturating_sub(left).min(bottom.saturating_sub(top)));
        Some(Self { left, top, right, bottom, diameter })
    }
}

struct Region(HRGN);

impl Drop for Region {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

fn install_region(hwnd: HWND, hits: &[Hit]) -> bool {
    unsafe {
        let all = CreateRectRgn(0, 0, 0, 0);
        if all.is_invalid() {
            return false;
        }
        let all = Region(all);
        for &Hit { left, top, right, bottom, diameter } in hits {
            let part = if diameter <= 1 {
                CreateRectRgn(left, top, right, bottom)
            } else {
                CreateRoundRectRgn(left, top, right, bottom, diameter, diameter)
            };
            if part.is_invalid() {
                return false;
            }
            let part = Region(part);
            if CombineRgn(Some(all.0), Some(all.0), Some(part.0), RGN_OR) == RGN_ERROR {
                return false;
            }
        }
        // The input window has no pixels to invalidate. The OS takes ownership
        // only on success, so failures leave the previous region intact.
        if SetWindowRgn(hwnd, Some(all.0), false) == 0 {
            return false;
        }
        std::mem::forget(all);
        true
    }
}

pub(super) struct StageInput {
    owner: HWND,
    hwnd: HWND,
    size: (i32, i32),
    hits: Vec<Hit>,
    visible: bool,
}

impl StageInput {
    pub(super) fn create(owner: HWND) -> Result<Self> {
        static CLASS: OnceLock<u16> = OnceLock::new();
        unsafe {
            if GetWindowThreadProcessId(owner, None) != GetCurrentThreadId() {
                return Err(Error::from_hresult(RPC_E_WRONG_THREAD));
            }
            let name = w!("AMLightLyricsStageInput");
            let instance = GetModuleHandleW(None)?;
            if *CLASS.get_or_init(|| {
                RegisterClassExW(&WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(input_proc),
                    hInstance: instance.into(),
                    lpszClassName: name,
                    ..Default::default()
                })
            }) == 0
            {
                return Err(Error::from_thread());
            }
            // Start hidden and empty. No full-client input window is ever shown.
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_NOPARENTNOTIFY,
                name,
                w!(""),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                0,
                0,
                Some(owner),
                None,
                Some(instance.into()),
                None,
            )?;
            // An unredirected child still occludes the browser in the DWM
            // sibling clip. Layer this input mask instead, so the browser
            // renders underneath it. Zero alpha passes clicks through too.
            if let Err(e) = SetLayeredWindowAttributes(hwnd, Default::default(), 1, LWA_ALPHA) {
                let _ = DestroyWindow(hwnd);
                return Err(e);
            }
            Ok(Self { owner, hwnd, size: (0, 0), hits: Vec::new(), visible: false })
        }
    }

    pub(super) fn show(&mut self, width: u32, height: u32, scale: f32, rects: &[(RectF, f32)]) -> bool {
        let size = (width as i32, height as i32);
        if rects.is_empty() || size.0 <= 0 || size.1 <= 0 {
            self.hide();
            return true;
        }
        if !scale.is_finite() || scale <= 0.0 || !unsafe { IsChild(self.owner, self.hwnd) }.as_bool() {
            self.hide();
            return false;
        }
        let mut hits = rects.iter().filter_map(|&(r, radius)| Hit::new(r, radius, scale, size));
        if hits.clone().next().is_none() {
            self.hide();
            return true;
        }
        if !self.hits.iter().copied().eq(hits.clone()) {
            self.hits.clear();
            self.hits.extend(&mut hits);
            if !install_region(self.hwnd, &self.hits) {
                self.hits.clear();
                self.hide();
                return false;
            }
        }
        // A newly created or resumed browser can become the first sibling.
        // Restore ordering only when needed, without touching that other HWND.
        if !self.visible
            || self.size != size
            || unsafe { GetTopWindow(Some(self.owner)) }.ok() != Some(self.hwnd)
        {
            let placed = unsafe {
                SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOP),
                    0,
                    0,
                    size.0,
                    size.1,
                    SWP_NOACTIVATE | SWP_NOREDRAW | SWP_NOCOPYBITS | SWP_SHOWWINDOW,
                )
            };
            if placed.is_err() {
                self.hide();
                return false;
            }
            self.size = size;
            self.visible = true;
        }
        true
    }

    pub(super) fn owns_cursor(&self) -> bool {
        let mut point = POINT::default();
        self.visible && unsafe { GetCursorPos(&mut point).is_ok() && WindowFromPoint(point) == self.hwnd }
    }

    pub(super) fn hide(&mut self) {
        if self.visible && unsafe { IsChild(self.owner, self.hwnd) }.as_bool() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        self.visible = false;
    }
}

impl Drop for StageInput {
    fn drop(&mut self) {
        unsafe {
            if IsChild(self.owner, self.hwnd).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use windows::Win32::Graphics::Gdi::{GetWindowRgn, PtInRegion};
    use windows::Win32::UI::WindowsAndMessaging::{
        ChildWindowFromPointEx, GetClassLongPtrW, GetWindowLongPtrW, IsWindow, CWP_SKIPDISABLED,
        GCLP_HBRBACKGROUND, GWL_EXSTYLE, GWL_STYLE, WM_LBUTTONUP, WM_MOUSEWHEEL, WS_EX_TOOLWINDOW, WS_POPUP,
        WS_VISIBLE,
    };

    thread_local! {
        static LAST: Cell<(u32, usize, isize)> = const { Cell::new((0, 0, 0)) };
    }

    unsafe extern "system" fn receive(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if matches!(msg, WM_MOUSEFIRST..=WM_MOUSELAST | WM_MOUSELEAVE | WM_SETCURSOR) {
            LAST.set((msg, w.0, l.0));
            return LRESULT(17);
        }
        DefWindowProcW(h, msg, w, l)
    }

    struct HiddenOwner(HWND);

    impl HiddenOwner {
        fn new() -> Self {
            static CLASS: OnceLock<u16> = OnceLock::new();
            unsafe {
                let name = w!("AMLightStageInputTestOwner");
                let instance = GetModuleHandleW(None).unwrap();
                assert_ne!(
                    *CLASS.get_or_init(|| RegisterClassExW(&WNDCLASSEXW {
                        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                        lpfnWndProc: Some(receive),
                        hInstance: instance.into(),
                        lpszClassName: name,
                        ..Default::default()
                    })),
                    0
                );
                Self(
                    CreateWindowExW(
                        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                        name,
                        w!(""),
                        WS_POPUP,
                        -32000,
                        -32000,
                        800,
                        600,
                        None,
                        None,
                        Some(instance.into()),
                        None,
                    )
                    .unwrap(),
                )
            }
        }
    }

    impl Drop for HiddenOwner {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    #[test]
    fn stage_input_scales_rounds_and_ignores_empty_rectangles() {
        let hit = |r| Hit::new(r, 32.0, 2.25, (800, 600));
        assert_eq!(
            hit(RectF::new(1., 2., 19., 12.)),
            Some(Hit { left: 2, top: 4, right: 45, bottom: 32, diameter: 28 })
        );
        assert_eq!(hit(RectF::new(-10., 4., 20., 20.)).unwrap().left, -23);
        assert_eq!(hit(RectF::new(1.2, 0., 0., 22.)), None);
        assert_eq!(hit(RectF::new(370., 0., 20., 20.)), None);
    }

    #[test]
    fn stage_input_regions_are_disjoint_and_recover_sibling_order() {
        let owner = HiddenOwner::new();
        let mut input = StageInput::create(owner.0).unwrap();
        let hwnd = input.hwnd;
        let rects = [(RectF::new(12., 8., 40., 40.), 20.), (RectF::new(100., 300., 320., 60.), 30.)];
        assert!(input.show(800, 600, 1.5, &rects));
        unsafe {
            assert_eq!(GetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND), 0);
            let flags = (WS_EX_NOACTIVATE | WS_EX_LAYERED).0 as isize;
            assert_eq!(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & flags, flags);
            let mut alpha = 0;
            let mut mode = Default::default();
            windows::Win32::UI::WindowsAndMessaging::GetLayeredWindowAttributes(
                hwnd, None, Some(&mut alpha), Some(&mut mode),
            ).unwrap();
            assert_eq!(mode, LWA_ALPHA);
            assert_eq!(alpha, 1);
            let mask = Region(CreateRectRgn(0, 0, 1, 1));
            assert_ne!(GetWindowRgn(hwnd, mask.0), RGN_ERROR);
            assert!(!PtInRegion(mask.0, 18, 12).as_bool());
            assert!(PtInRegion(mask.0, 48, 42).as_bool());
            assert!(PtInRegion(mask.0, 390, 495).as_bool());
            assert!(!PtInRegion(mask.0, 390, 320).as_bool());
            let browser = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!(""),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                800,
                600,
                Some(owner.0),
                None,
                None,
                None,
            )
            .unwrap();
            SetWindowPos(browser, Some(HWND_TOP), 0, 0, 800, 600, SWP_NOACTIVATE).unwrap();
            assert_eq!(GetTopWindow(Some(owner.0)).unwrap(), browser);
            assert!(input.show(800, 600, 1.5, &rects));
            let hit = |x, y| ChildWindowFromPointEx(owner.0, POINT { x, y }, CWP_SKIPDISABLED);
            assert_eq!(hit(48, 42), hwnd);
            assert_eq!(hit(390, 495), hwnd);
            assert_eq!(hit(390, 320), browser);
            assert!(input.show(800, 600, 1.5, &rects[..1]));
            assert_eq!(hit(390, 495), browser);
            assert!(input.show(800, 600, 1.5, &[]));
            assert_eq!(GetWindowLongPtrW(hwnd, GWL_STYLE) & WS_VISIBLE.0 as isize, 0);
            assert!(input.show(800, 600, 1.5, &rects));
            assert_ne!(GetWindowLongPtrW(hwnd, GWL_STYLE) & WS_VISIBLE.0 as isize, 0);
            drop(input);
            assert!(!IsWindow(Some(hwnd)).as_bool());
            assert!(IsWindow(Some(browser)).as_bool());
        }
    }

    #[test]
    fn stage_input_routes_player_messages_in_order_and_survives_owner_teardown() {
        let owner = HiddenOwner::new();
        let mut input = StageInput::create(owner.0).unwrap();
        assert!(input.show(800, 600, 1.0, &[(RectF::new(10., 10., 40., 40.), 20.)]));
        for (msg, expected) in [
            (WM_MOUSEMOVE, WM_MOUSEMOVE),
            (WM_LBUTTONDOWN, WM_LBUTTONDOWN),
            (WM_LBUTTONUP, WM_LBUTTONUP),
            (WM_LBUTTONDBLCLK, WM_LBUTTONDOWN),
            (WM_RBUTTONDOWN, WM_RBUTTONDOWN),
            (WM_MOUSEWHEEL, WM_MOUSEWHEEL),
            (WM_MOUSELEAVE, WM_MOUSELEAVE),
        ] {
            let result =
                unsafe { SendMessageW(input.hwnd, msg, Some(WPARAM(0x780000)), Some(LPARAM(0x1e001e))) };
            assert_eq!(result, LRESULT(17));
            assert_eq!(LAST.get(), (expected, 0x780000, 0x1e001e));
        }
        drop(owner);
        assert!(!unsafe { IsWindow(Some(input.hwnd)) }.as_bool());
        input.hide();
        drop(input);
    }
}
