// Included in win32_com. All calls here are made by the Folia STA.
// WebView2.h: ICoreWebView2_2 adds slots 61..67 (response, navigation,
// DOMContentLoaded, cookies and environment). Query _3 before using 68..70.
#[repr(C)]
struct SuspendViewVtbl {
    base: ICoreWebView2Vtbl,
    webview2: [usize; 7],
    try_suspend: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    resume: unsafe extern "system" fn(*mut c_void) -> i32,
    get_is_suspended: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32,
}
const IID_SUSPEND_VIEW: GUID = GUID::from_u128(0xa0d6df20_3b92_416d_aa0c_437a9c727857);
const IID_SUSPEND_CALLBACK: GUID = GUID::from_u128(0x00f206a7_9d17_4605_91f6_4e8e4de192e3);

#[repr(C)]
struct SuspendVtbl {
    base: IUnknownVtbl,
    invoke: unsafe extern "system" fn(*mut c_void, i32, i32) -> i32,
}

// Never capture the controller, page or host here. A late completion belongs
// only to this operation and cannot suspend or wake a replacement browser.
#[repr(C)]
struct SuspendCallback {
    vtbl: &'static SuspendVtbl,
    refs: AtomicU32,
    result: Arc<AtomicU32>,
    _module: Arc<WebView2Module>,
}
static SUSPEND_CALLBACK: SuspendVtbl = SuspendVtbl {
    base: IUnknownVtbl {
        query_interface: suspend_qi,
        add_ref: suspend_add,
        release: suspend_release,
    },
    invoke: suspend_complete,
};

unsafe extern "system" fn suspend_qi(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    *out = ptr::null_mut();
    if iid.is_null() {
        return E_POINTER;
    }
    if *iid != IID_IUNKNOWN && *iid != IID_SUSPEND_CALLBACK {
        return E_NOINTERFACE;
    }
    *out = this;
    suspend_add(this);
    S_OK
}

unsafe extern "system" fn suspend_add(this: *mut c_void) -> u32 {
    let cb = &*this.cast::<SuspendCallback>();
    cb.refs.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
}

unsafe extern "system" fn suspend_release(this: *mut c_void) -> u32 {
    let cb = &*this.cast::<SuspendCallback>();
    let n = cb.refs.fetch_sub(1, Ordering::Release);
    if n == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(Box::from_raw(this.cast::<SuspendCallback>()));
    }
    n.wrapping_sub(1)
}

unsafe extern "system" fn suspend_complete(this: *mut c_void, hr: i32, success: i32) -> i32 {
    let cb = &*this.cast::<SuspendCallback>();
    cb.result.store(
        if hr == S_OK && success != 0 { 1 } else { 2 },
        Ordering::Release,
    );
    S_OK
}

pub(super) struct SuspendAttempt(Arc<AtomicU32>);
impl SuspendAttempt {
    pub(super) fn completed(&self) -> Option<bool> {
        match self.0.load(Ordering::Acquire) {
            0 => None,
            1 => Some(true),
            _ => Some(false),
        }
    }
}

impl LiveWebViewCom {
    fn with_suspend_view<T>(
        &self,
        run: impl FnOnce(*mut c_void, &SuspendViewVtbl) -> T,
    ) -> Option<T> {
        let webview = self.slot.lock().ok()?.webview as *mut c_void;
        if webview.is_null() {
            return None;
        }
        unsafe {
            let mut ext = ptr::null_mut();
            let base = vtbl_of::<IUnknownVtbl>(webview);
            if (base.query_interface)(webview, &IID_SUSPEND_VIEW, &mut ext) != S_OK || ext.is_null()
            {
                return None;
            }
            let result = run(ext, vtbl_of::<SuspendViewVtbl>(ext));
            com_release(ext);
            Some(result)
        }
    }

    pub(super) fn try_suspend(&self) -> Option<SuspendAttempt> {
        let module = self.module_guard()?;
        self.with_suspend_view(|ext, vt| unsafe {
            let result = Arc::new(AtomicU32::new(0));
            let handler = Box::into_raw(Box::new(SuspendCallback {
                vtbl: &SUSPEND_CALLBACK,
                refs: AtomicU32::new(1),
                result: result.clone(),
                _module: module,
            }))
            .cast();
            let hr = (vt.try_suspend)(ext, handler);
            com_release(handler);
            (hr == S_OK).then_some(SuspendAttempt(result))
        })?
    }

    pub(super) fn resume(&self) -> bool {
        self.with_suspend_view(|ext, vt| unsafe { (vt.resume)(ext) == S_OK })
            .unwrap_or(false)
    }

    pub(super) fn notify_cycle(&self, generation: u32) -> bool {
        let Some(webview) = self.slot.lock().ok().map(|s| s.webview as *mut c_void) else {
            return false;
        };
        if webview.is_null() {
            return false;
        }
        let action = if generation & 1 == 0 { "wake" } else { "park" };
        let json = to_wide_nul(&format!(
            r#"{{"type":"am-folia-{action}","generation":{generation}}}"#
        ));
        unsafe {
            (vtbl_of::<ICoreWebView2Vtbl>(webview).post_web_message_as_json)(webview, json.as_ptr())
                == S_OK
        }
    }
}
