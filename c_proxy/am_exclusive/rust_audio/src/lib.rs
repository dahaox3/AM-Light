//! Private ASIO host for the AM-Light hook. No Rust heap or runtime in the DLL.
#![cfg_attr(not(test), no_std)]
#![allow(clippy::missing_safety_doc)] // C API contracts live in aml_asio.h.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("aml_asio requires x86_64-pc-windows-msvc");

mod analysis;
mod viz_packet;
mod driver;
mod pcm;
mod render;
mod win;
#[cfg(test)]
mod tests;

use core::cell::UnsafeCell;
use core::mem::size_of;
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::*};
use win::*;

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    extern "C" { fn abort() -> !; }
    unsafe { abort() }
}

const OK: i32 = 0;
const INVALID: i32 = 0x80070057u32 as i32;
const FAILED: i32 = 0x80004005u32 as i32;
const UNEXPECTED: i32 = 0x8000ffffu32 as i32;
const NO_MEMORY: i32 = 0x8007000eu32 as i32;
const DEVICE_LOST: i32 = 0x88890004u32 as i32;
const UNSUPPORTED: i32 = 0x88890008u32 as i32;
const BUSY: i32 = 0x8889000au32 as i32;
const BAD_SIZE: i32 = 0x88890016u32 as i32;
const WOULD_BLOCK: i32 = 0x88770001u32 as i32;
const DRAIN_TIMEOUT: i32 = 0x80040204u32 as i32;
const STOP_FAILED: i32 = 0x80040205u32 as i32;
const DISPOSE_FAILED: i32 = 0x80040206u32 as i32;
const CLOSED: u32 = 0;
const OPEN: u32 = 1;
const RUNNING: u32 = 2;
const FAULTED: u32 = 3;
const CMD_START: u32 = 1;
const CMD_STOP: u32 = 2;
const CMD_EXIT: u32 = 3;
const MAX_FRAMES: u32 = 65536;

// No ASIO callback carries a context pointer. Keep one lease from before
// driver activation until after its STA has terminated, including failed opens.
static LEASE: AtomicBool = AtomicBool::new(false);

type Read = unsafe extern "C" fn(Handle, *mut i32, u32, *mut u32, *mut u32) -> i32;

#[derive(Default, Copy, Clone, Debug)]
#[repr(C)]
pub struct Format {
    sample_rate: u32,
    valid_bits: u32,
    container_bits: u32,
    is_float: u32,
    period_frames: u32,
    output_latency_frames: u32,
}

#[derive(Default, Copy, Clone)]
#[repr(C)]
pub struct Stats {
    submitted_frames: u64,
    submitted_buffers: u64,
    silence_frames: u64,
    source_waits: u64,
    client_starts: u64,
    underruns: u64,
    drain_ms: u64,
    state: u32,
    waiting: u32,
    eos: u32,
    complete: u32,
    reopen: u32,
    period_frames: u32,
    output_latency_frames: u32,
    last_error: i32,
    stop_result: i32,
    dispose_result: i32,
    remaining_refs: u32,
    wait_recovered: u32,
    submitted_qpc: u64,
}

const _: () = assert!(size_of::<Format>() == 24 && size_of::<Stats>() == 112);
const _: () = assert!(core::mem::offset_of!(Stats, submitted_qpc) == 104);

// A render callback is the only writer while running. Reset and restart
// publish with callbacks idle, without reusing a previous session's version.
#[derive(Default)]
struct SubmissionClock {
    version: AtomicU64,
    frames: AtomicU64,
    qpc: AtomicU64,
}

impl SubmissionClock {
    fn publish(&self, frames: u64, qpc: u64) {
        let version = self.version.load(Relaxed);
        self.version.store(version.wrapping_add(1), Relaxed);
        self.frames.store(frames, Release);
        self.qpc.store(qpc, Release);
        self.version.store(version.wrapping_add(2), Release);
    }

    fn sample(&self) -> (u64, u64) {
        let version = self.version.load(Acquire);
        // Seeing either new field also makes the preceding odd version
        // visible to the final check. Always return the counter, never
        // retry or attach a time to a potentially mixed observation.
        let frames = self.frames.load(Acquire);
        let qpc = self.qpc.load(Acquire);
        let stable = version & 1 == 0 && self.version.load(Acquire) == version;
        (frames, if stable { qpc } else { 0 })
    }
}

#[derive(Default, Clone, Copy)]
#[repr(C)]
struct Request {
    clsid: Guid,
    rate: u32,
    bits: u32,
    convert: bool,
}

#[derive(Default)]
pub struct AmlAsio {
    // The caller serializes these operations. The worker consumes Request on
    // entry. Release/acquire of result publishes Format when the STA replies.
    request: UnsafeCell<Request>,
    negotiated: UnsafeCell<Format>,
    thread: UnsafeCell<Handle>,
    wake: Handle,
    reply: Handle,
    drained: Handle,
    latency: Handle,
    command: AtomicU32,
    result: AtomicI32,
    source: UnsafeCell<Option<(Handle, Read)>>,
    render: UnsafeCell<render::Render>,
    callback_slot: AtomicU32,
    rendering: AtomicBool,
    state: AtomicU32,
    error: AtomicI32,
    rate: AtomicU32,
    period: AtomicU32,
    delay: AtomicU32,
    submitted: SubmissionClock,
    packets: AtomicU64,
    silence: AtomicU64,
    wait_frames: AtomicU64,
    waits: AtomicU64,
    starts: AtomicU64,
    underruns: AtomicU64,
    callbacks: AtomicU64,
    drain_ms: AtomicU64,
    waiting: AtomicBool,
    eos: AtomicBool,
    complete: AtomicBool,
    reopen: AtomicBool,
    drain: AtomicBool,
    blocked: AtomicBool,
    stop_result: AtomicI32,
    dispose_result: AtomicI32,
    refs: AtomicU32,
}

impl AmlAsio {
    fn reset(&self) {
        self.submitted.publish(0, 0);
        for n in [&self.packets, &self.silence, &self.wait_frames, &self.waits, &self.starts,
                  &self.underruns, &self.callbacks, &self.drain_ms] {
            n.store(0, Relaxed);
        }
        for b in [&self.waiting, &self.eos, &self.complete, &self.reopen,
                  &self.drain, &self.blocked] {
            b.store(false, Relaxed);
        }
        self.stop_result.store(i32::MIN, Relaxed);
        self.callback_slot.store(u32::MAX, Relaxed);
        self.dispose_result.store(i32::MIN, Relaxed);
        self.refs.store(0, Relaxed);
        self.rate.store(0, Relaxed);
        self.period.store(0, Relaxed);
        self.delay.store(0, Relaxed);
        self.command.store(0, Relaxed);
        self.error.store(OK, Release);
    }

    fn record(&self, hr: i32) {
        if hr < 0 {
            let _ = self.error.compare_exchange(OK, hr, AcqRel, Acquire);
        }
    }

    fn fail(&self, hr: i32) {
        self.record(hr);
        self.state.store(FAULTED, Release);
        unsafe { SetEvent(self.drained); }
    }

    fn teardown_error(&self, hr: i32) {
        // If stop/dispose failed, never reuse that driver's callback table.
        // A release error takes precedence over a retryable open error.
        render::quarantine(self);
        self.error.store(hr, Release);
    }

    fn drain_periods(&self) -> u32 {
        let n = self.period.load(Acquire).max(1);
        self.delay.load(Acquire).div_ceil(n).saturating_add(1).max(2)
    }

    unsafe fn wait_reply(&self) -> i32 {
        let handles = [self.reply, *self.thread.get()];
        if WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) == 0 {
            self.result.load(Acquire)
        } else {
            let error = self.error.load(Acquire);
            if error < 0 { error } else { FAILED }
        }
    }

    unsafe fn command(&self, command: u32) -> i32 {
        self.command.store(command, Release);
        SetEvent(self.wake);
        self.wait_reply()
    }

    unsafe fn drain(&self) {
        if self.state.load(Acquire) != RUNNING || self.complete.load(Acquire) { return; }
        let start = GetTickCount64();
        self.drain.store(true, SeqCst);
        // This pairs with the callback's entry flag and drain check. An
        // immediate pause before any media was submitted has no device tail.
        if !self.rendering.load(SeqCst) && self.submitted.frames.load(Acquire) == 0 { return; }
        let ms = (u64::from(self.drain_periods()) + 1) * self.period.load(Acquire) as u64 * 1000
            / self.rate.load(Acquire).max(1) as u64;
        let wait = WaitForSingleObject(self.drained, (ms + 250).clamp(300, 2000) as u32);
        self.drain_ms.store(GetTickCount64().wrapping_sub(start), Release);
        if wait != 0 { self.record(if wait == TIMEOUT { DRAIN_TIMEOUT } else { FAILED }); }
    }

    unsafe fn close(&self, drain: bool) -> i32 {
        let thread = *self.thread.get();
        if thread.is_null() { return self.error.load(Acquire); }
        if drain { self.drain(); }
        self.command.store(CMD_EXIT, Release);
        SetEvent(self.wake);
        // Never detach a blocked vendor call. The thread and the driver's
        // callbacks may still hold the caller's source and our scratch buffer.
        while WaitForSingleObject(thread, INFINITE) != 0 { Sleep(1); }
        CloseHandle(thread);
        *self.thread.get() = null_mut();
        *self.source.get() = None;
        self.waiting.store(false, Release);
        LEASE.store(false, Release);
        self.error.load(Acquire)
    }
}

#[no_mangle]
pub unsafe extern "C" fn aml_asio_create() -> *mut AmlAsio {
    let p = HeapAlloc(GetProcessHeap(), 0, size_of::<AmlAsio>()).cast::<AmlAsio>();
    if p.is_null() { return p; }
    p.write(AmlAsio::default());
    (*p).wake = CreateEventW(null_mut(), 0, 0, null());
    (*p).reply = CreateEventW(null_mut(), 0, 0, null());
    (*p).latency = CreateEventW(null_mut(), 0, 0, null());
    (*p).drained = CreateEventW(null_mut(), 1, 0, null());
    if [(*p).wake, (*p).reply, (*p).latency, (*p).drained].iter().any(|h| h.is_null()) {
        aml_asio_destroy(p);
        return null_mut();
    }
    (*p).reset();
    p
}

#[no_mangle]
pub unsafe extern "C" fn aml_asio_destroy(p: *mut AmlAsio) {
    if let Some(s) = p.as_ref() {
        s.close(false);
        for h in [s.wake, s.reply, s.latency, s.drained] {
            if !h.is_null() { CloseHandle(h); }
        }
        core::ptr::drop_in_place(p);
        HeapFree(GetProcessHeap(), 0, p.cast());
    }
}

#[no_mangle]
pub unsafe extern "C" fn aml_asio_open(
    p: *mut AmlAsio, id: *const Guid, rate: u32, bits: u32, convert: u32, out: *mut Format,
) -> i32 {
    let (Some(s), Some(id), Some(out)) = (p.as_ref(), id.as_ref(), out.as_mut()) else {
        return INVALID;
    };
    *out = Format::default();
    if *id == [0;16] || !(8000..=768000).contains(&rate) || !matches!(bits,16|24|32) || convert>1 {
        return INVALID;
    }
    if !(*s.thread.get()).is_null() { return UNEXPECTED; }
    if LEASE.swap(true, AcqRel) { return BUSY; }
    s.reset();
    for h in [s.wake, s.reply, s.latency, s.drained] { ResetEvent(h); }
    *s.request.get() = Request { clsid:*id, rate, bits, convert:convert!=0 };
    s.command.store(0, Release);
    *s.thread.get() = CreateThread(null_mut(), 0, driver::entry, p.cast(), 0, null_mut());
    if (*s.thread.get()).is_null() {
        LEASE.store(false, Release);
        s.record(NO_MEMORY);
        return NO_MEMORY;
    }
    let result = s.wait_reply();
    if result < 0 {
        s.record(result);
        return s.close(false);
    } else {
        *out = *s.negotiated.get();
    }
    result
}

#[no_mangle]
pub unsafe extern "C" fn aml_asio_start(p: *mut AmlAsio, ctx: Handle, read: Option<Read>) -> i32 {
    let (Some(s), Some(read)) = (p.as_ref(), read) else { return INVALID; };
    if s.state.load(Acquire) != OPEN { return UNEXPECTED; }
    if s.reopen.load(Acquire) { return DEVICE_LOST; }
    // A stop/start retains the frame counter but breaks the wall clock.
    s.submitted.publish(s.submitted.frames.load(Acquire), 0);
    *s.source.get() = Some((ctx, read));
    ResetEvent(s.drained);
    s.drain.store(false, Release);
    s.eos.store(false, Release);
    s.complete.store(false, Release);
    let hr = s.command(CMD_START);
    if hr < 0 { *s.source.get() = None; }
    hr
}

#[no_mangle]
pub unsafe extern "C" fn aml_asio_stop(p: *mut AmlAsio, drain: u32) -> i32 {
    let Some(s) = p.as_ref() else { return INVALID; };
    if matches!(s.state.load(Acquire), RUNNING | FAULTED) {
        if drain != 0 { s.drain(); }
        s.record(s.command(CMD_STOP));
        *s.source.get() = None;
        s.waiting.store(false, Release);
    }
    s.error.load(Acquire)
}

#[no_mangle]
pub unsafe extern "C" fn aml_asio_close(p: *mut AmlAsio, drain: u32) -> i32 {
    match p.as_ref() { Some(s) => s.close(drain != 0), None => INVALID }
}

#[no_mangle]
pub unsafe extern "C" fn aml_asio_set_blocked(p: *mut AmlAsio, blocked: u32) {
    if let Some(s) = p.as_ref() { s.blocked.store(blocked != 0, Release); }
}

#[no_mangle]
pub unsafe extern "C" fn aml_asio_stats(p: *const AmlAsio, out: *mut Stats) {
    let Some(out) = out.as_mut() else { return; };
    let Some(s) = p.as_ref() else { *out = Stats::default(); return; };
    // A positive result must refer to a *new* media submission after the
    // wait. Pair the waiting flag with the callback's post-publish store.
    let silence_frames = s.silence.load(Acquire);
    let source_waits = s.waits.load(Acquire);
    let waiting = s.waiting.load(Acquire);
    let (submitted_frames, submitted_qpc) = s.submitted.sample();
    let wait_recovered = source_waits > 0 && silence_frames > 0 && !waiting
        && s.wait_frames.load(Acquire) == silence_frames && submitted_qpc != 0
        && !s.blocked.load(Acquire) && !s.reopen.load(Acquire) && !s.drain.load(Acquire)
        && !s.eos.load(Acquire) && s.state.load(Acquire) == RUNNING
        && s.underruns.load(Acquire) == 0 && s.error.load(Acquire) == OK;
    *out = Stats {
        state: s.state.load(Acquire),
        submitted_frames,
        submitted_buffers: s.packets.load(Acquire),
        silence_frames,
        source_waits,
        client_starts: s.starts.load(Acquire),
        underruns: s.underruns.load(Acquire),
        drain_ms: s.drain_ms.load(Acquire),
        waiting: waiting as u32,
        eos: s.eos.load(Acquire) as u32,
        complete: s.complete.load(Acquire) as u32,
        reopen: s.reopen.load(Acquire) as u32,
        period_frames: s.period.load(Acquire),
        output_latency_frames: s.delay.load(Acquire),
        last_error: s.error.load(Acquire),
        stop_result: s.stop_result.load(Acquire),
        dispose_result: s.dispose_result.load(Acquire),
        remaining_refs: s.refs.load(Acquire),
        wait_recovered: wait_recovered as u32,
        submitted_qpc,
    };
}
