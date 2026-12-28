//! Minimal x64 Windows bindings. Driver-facing ASIO records are packed to 4 bytes.
//! Method order and sample identifiers follow the public ASIO 2 ABI. See NOTICE.
use core::ffi::c_void;

pub type Handle = *mut c_void;
pub type Driver = *mut *const VTable;
pub type Guid = [u8; 16];
pub const INFINITE: u32 = u32::MAX;
pub const TIMEOUT: u32 = 258;

#[link(name = "kernel32")]
extern "system" {
    pub fn GetProcessHeap() -> Handle;
    pub fn HeapAlloc(heap: Handle, flags: u32, size: usize) -> Handle;
    pub fn HeapFree(heap: Handle, flags: u32, p: Handle) -> i32;
    pub fn CreateEventW(sa: Handle, manual: i32, initial: i32, name: *const u16) -> Handle;
    pub fn SetEvent(event: Handle) -> i32;
    pub fn ResetEvent(event: Handle) -> i32;
    pub fn CloseHandle(handle: Handle) -> i32;
    pub fn CreateThread(sa: Handle, stack_size: usize,
        entry: unsafe extern "system" fn(Handle) -> u32,
        ctx: Handle, flags: u32, tid: *mut u32) -> Handle;
    pub fn WaitForSingleObject(handle: Handle, ms: u32) -> u32;
    pub fn WaitForMultipleObjects(n: u32, handles: *const Handle, all: i32, ms: u32) -> u32;
    pub fn GetTickCount64() -> u64;
    pub fn QueryPerformanceCounter(value: *mut i64) -> i32;
    pub fn Sleep(ms: u32);
}

#[cfg(not(test))]
#[link(name = "ole32")]
extern "system" {
    pub fn CoInitializeEx(reserved: Handle, flags: u32) -> i32;
    pub fn CoUninitialize();
    pub fn CoCreateInstance(cls: *const Guid, outer: Handle, flags: u32, iid: *const Guid,
                            object: *mut Driver) -> i32;
}

#[cfg(not(test))]
#[repr(C)]
struct Msg {
    window: Handle, msg: u32, wp: usize, lp: isize, time: u32, x: i32, y: i32, private: u32,
}

#[cfg(not(test))]
#[link(name = "user32")]
extern "system" {
    pub fn GetDesktopWindow() -> Handle;
    fn MsgWaitForMultipleObjectsEx(n: u32, handles: *const Handle, ms: u32,
                                   mask: u32, flags: u32) -> u32;
    fn PeekMessageW(m: *mut Msg, win: Handle, min: u32, max: u32, remove: u32) -> i32;
    fn TranslateMessage(m: *const Msg) -> i32;
    fn DispatchMessageW(m: *const Msg) -> isize;
}

// A vendor STA may receive messages even with no visible driver panel.
// Bound each batch so stop and reset commands cannot starve.
#[cfg(not(test))]
pub unsafe fn wait_command(handles: &[Handle; 2]) -> u32 {
    let result = MsgWaitForMultipleObjectsEx(2, handles.as_ptr(), 250, 0x04ff, 4);
    if result == 2 {
        let mut msg = core::mem::zeroed();
        for _ in 0..32 {
            if PeekMessageW(&mut msg, core::ptr::null_mut(), 0, 0, 1) == 0 { break; }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        return TIMEOUT;
    }
    result
}

#[cfg(test)]
pub unsafe fn wait_command(handles: &[Handle; 2]) -> u32 {
    WaitForMultipleObjects(2, handles.as_ptr(), 0, 250)
}

#[derive(Copy, Clone, Default)]
#[repr(C, packed(4))]
pub struct Channel {
    pub channel: i32,
    pub input: i32,
    pub active: i32,
    pub group: i32,
    pub kind: i32,
    pub name: [u8; 32],
}

#[derive(Copy, Clone, Default)]
#[repr(C, packed(4))]
pub struct Buffer {
    pub input: i32,
    pub channel: i32,
    pub halves: [*mut u8; 2],
}

#[repr(C, packed(4))]
pub struct Callbacks {
    pub switch: unsafe extern "C" fn(i32, i32),
    pub rate: unsafe extern "C" fn(f64),
    pub message: unsafe extern "C" fn(i32, i32, Handle, *mut f64) -> i32,
    pub time: unsafe extern "C" fn(Handle, i32, i32) -> Handle,
}

#[repr(C)]
pub struct VTable {
    pub unknown: [usize; 2], // QueryInterface, AddRef
    pub release: unsafe extern "system" fn(Driver) -> u32,
    pub init: unsafe extern "system" fn(Driver, Handle) -> i32,
    pub info: [usize; 3], // name, version, error string
    pub start: unsafe extern "system" fn(Driver) -> i32,
    pub stop: unsafe extern "system" fn(Driver) -> i32,
    pub channels: unsafe extern "system" fn(Driver, *mut i32, *mut i32) -> i32,
    pub latencies: unsafe extern "system" fn(Driver, *mut i32, *mut i32) -> i32,
    pub size: unsafe extern "system" fn(Driver, *mut i32, *mut i32, *mut i32, *mut i32) -> i32,
    pub can_rate: unsafe extern "system" fn(Driver, f64) -> i32,
    pub get_rate: unsafe extern "system" fn(Driver, *mut f64) -> i32,
    pub set_rate: unsafe extern "system" fn(Driver, f64) -> i32,
    pub clocks: [usize; 3], // get/set clock source, sample position
    pub channel_info: unsafe extern "system" fn(Driver, *mut Channel) -> i32,
    pub create: unsafe extern "system" fn(Driver, *mut Buffer, i32, i32, *const Callbacks) -> i32,
    pub dispose: unsafe extern "system" fn(Driver) -> i32,
    pub other: [usize; 2], // controlPanel, future
    pub ready: unsafe extern "system" fn(Driver) -> i32,
}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<Channel>() == 52 && offset_of!(Channel, kind) == 16);
    assert!(size_of::<Buffer>() == 24 && offset_of!(Buffer, halves) == 8);
    assert!(size_of::<Callbacks>() == 32);
    assert!(offset_of!(VTable, start) == 7 * 8);
    assert!(offset_of!(VTable, channel_info) == 18 * 8);
    assert!(offset_of!(VTable, ready) == 23 * 8);
};
