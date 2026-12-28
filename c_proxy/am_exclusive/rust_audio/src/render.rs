//! Interrupt-side code. No COM activation, allocation, waits, logs or locks.
use super::*;
use core::sync::atomic::AtomicPtr;

#[cfg(not(test))]
extern "C" {
    // Internal, bounded, synchronous observer in the same DLL. The scratch
    // buffer remains owned by this callback. Zero marks a discontinuity.
    fn aml_viz_asio_ticket() -> u64;
    fn aml_viz_asio_period(ticket: u64, lr: *const i32, frames: u32);
}

static ACTIVE: AtomicPtr<AmlAsio> = AtomicPtr::new(null_mut());
static READERS: AtomicU32 = AtomicU32::new(0);

// Enter before loading the pointer. After swap(null) a new reader cannot
// obtain the old handle, even when a driver races stop with a callback.
struct Reader;
impl Drop for Reader {
    fn drop(&mut self) { READERS.fetch_sub(1, SeqCst); }
}

fn with_sink(slot: u32, f: impl FnOnce(&AmlAsio)) {
    READERS.fetch_add(1, SeqCst);
    let _guard = Reader;
    if let Some(s) = unsafe { ACTIVE.load(SeqCst).as_ref() } {
        if s.callback_slot.load(Acquire) == slot { f(s); }
    }
}

pub fn publish(s: &AmlAsio) {
    ACTIVE.store(core::ptr::from_ref(s).cast_mut(), SeqCst);
}

pub fn unpublish() {
    ACTIVE.store(null_mut(), SeqCst);
    while READERS.load(SeqCst) != 0 { unsafe { Sleep(1); } }
}

#[derive(Default)]
pub struct Render {
    pub format: Format,
    pub driver: Driver,
    pub ready: bool,
    pub scratch: *mut i32,
    pub planes: [[*mut u8; 2]; 2],
    pub quiet: u32,
}

impl Render {
    unsafe fn period(&mut self, s: &AmlAsio, half: usize) {
        let n = self.format.period_frames;
        #[cfg(not(test))]
        let viz_ticket = aml_viz_asio_ticket();
        let mut written = 0;
        let mut end = 0;
        if !s.reopen.load(Acquire) && !s.drain.load(SeqCst)
            && !s.blocked.load(Acquire) && !s.eos.load(Acquire)
            && s.state.load(Acquire) == RUNNING
        {
            let hr = match *s.source.get() {
                Some((ctx,read)) => read(ctx, self.scratch, n, &mut written, &mut end),
                None => UNEXPECTED,
            };
            match hr {
                OK if written <= n && (written == n || end != 0) => {}
                1 => {
                    s.waiting.store(false, Release);
                    written = 0;
                    end = 1;
                }
                WOULD_BLOCK => {
                    if !s.waiting.swap(true, AcqRel) { s.waits.fetch_add(1, Relaxed); }
                    // Check the source response *before* zero-filling. A
                    // partial read followed by starvation has consumed PCM.
                    if written == 0 && end == 0 {
                        s.wait_frames.fetch_add(u64::from(n), Relaxed);
                    }
                    written = 0;
                    end = 0;
                }
                _ => {
                    s.fail(if hr < 0 { hr } else { UNEXPECTED });
                    written = 0;
                    end = 0;
                }
            }
        }
        for ch in 0..2 {
            pcm::pack(self.planes[ch][half], self.scratch.add(ch), written, self.format);
        }
        if self.ready { ((**self.driver).ready)(self.driver); }
        if written > 0 {
            let mut tick = 0i64;
            let qpc = if QueryPerformanceCounter(&mut tick) != 0 && tick > 0 { tick as u64 } else { 0 };
            let frames = s.submitted.frames.load(Relaxed).wrapping_add(u64::from(written));
            s.submitted.publish(frames, qpc);
            s.packets.fetch_add(1, Release);
            s.waiting.store(false, Release);
            self.quiet = 0;
        } else {
            if end != 0 { s.waiting.store(false, Release); }
            self.quiet = self.quiet.saturating_add(1);
        }
        s.silence.fetch_add((n - written) as u64, Release);
        #[cfg(not(test))]
        if viz_ticket != 0 { aml_viz_asio_period(viz_ticket, self.scratch, written); }
        if end != 0 { s.eos.store(true, Release); }
        let eos = s.eos.load(Acquire);
        if (s.drain.load(Acquire) || (eos && !s.complete.load(Acquire)))
            && self.quiet >= s.drain_periods()
        {
            if eos { s.complete.store(true, Release); }
            SetEvent(s.drained);
        }
    }
}

#[inline(never)]
unsafe fn render_half(slot: u32, half: i32) {
    with_sink(slot, |s| {
        if !matches!(s.state.load(Acquire), RUNNING | FAULTED) { return; }
        if !(0..=1).contains(&half) || s.rendering.swap(true, SeqCst) {
            s.underruns.fetch_add(1, Relaxed);
            s.fail(UNEXPECTED);
            return;
        }
        s.callbacks.fetch_add(1, Release);
        (*s.render.get()).period(s, half as usize);
        s.rendering.store(false, SeqCst);
    });
}

unsafe extern "C" fn switch<const SLOT: u32>(half: i32, _: i32) {
    render_half(SLOT, half);
}

unsafe extern "C" fn time<const SLOT: u32>(time: Handle, half: i32, _: i32) -> Handle {
    render_half(SLOT, half);
    time
}

unsafe extern "C" fn rate<const SLOT: u32>(rate: f64) {
    with_sink(SLOT, |s| {
        let expected = s.rate.load(Acquire);
        if expected != 0 && (!rate.is_finite() || (rate - expected as f64).abs() >= 0.5) {
            s.reopen.store(true, Release);
        }
    });
}

unsafe extern "C" fn message<const SLOT: u32>(
    selector: i32, value: i32, _: Handle, _: *mut f64,
) -> i32 {
    match selector {
        1 => (2..=7).contains(&value) as i32, // selectors supported
        2 => 2, // engine version
        3..=6 => {
            with_sink(SLOT, |s| {
                if selector == 6 { SetEvent(s.latency); }
                else { s.reopen.store(true, Release); } // reset, resize, resync
            });
            1
        }
        7 => 1, // time info
        _ => 0,
    }
}

// The ASIO API has no callback context. Keep descriptors at stable addresses
// even after close and rotate distinct entry points across device sessions.
// Normal reuse relies on a successful driver stop/dispose contract. A failed
// stop or dispose permanently disqualifies its slot in this process.
const fn table<const SLOT: u32>() -> Callbacks {
    Callbacks {
        switch: switch::<SLOT>,
        time: time::<SLOT>,
        rate: rate::<SLOT>,
        message: message::<SLOT>,
    }
}

static TABLES: [Callbacks; 32] = [
    table::<0>(), table::<1>(), table::<2>(), table::<3>(),
    table::<4>(), table::<5>(), table::<6>(), table::<7>(),
    table::<8>(), table::<9>(), table::<10>(), table::<11>(),
    table::<12>(), table::<13>(), table::<14>(), table::<15>(),
    table::<16>(), table::<17>(), table::<18>(), table::<19>(),
    table::<20>(), table::<21>(), table::<22>(), table::<23>(),
    table::<24>(), table::<25>(), table::<26>(), table::<27>(),
    table::<28>(), table::<29>(), table::<30>(), table::<31>(),
];
static NEXT: AtomicU32 = AtomicU32::new(0);
static RETIRED: AtomicU32 = AtomicU32::new(0);

pub fn callbacks(s: &AmlAsio) -> Result<&'static Callbacks, i32> {
    let retired = RETIRED.load(Acquire);
    for _ in 0..TABLES.len() {
        let slot = NEXT.fetch_add(1, Relaxed) % TABLES.len() as u32;
        if retired & (1 << slot) == 0 {
            s.callback_slot.store(slot, Release);
            return Ok(&TABLES[slot as usize]);
        }
    }
    Err(DEVICE_LOST)
}

pub fn quarantine(s: &AmlAsio) {
    let slot = s.callback_slot.load(Acquire);
    if slot < TABLES.len() as u32 {
        RETIRED.fetch_or(1 << slot, AcqRel);
    }
}
