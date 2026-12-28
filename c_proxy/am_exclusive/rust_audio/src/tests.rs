//! In tests driver activation is replaced at compile time. No COM or sound device.
use super::*;
use core::sync::atomic::AtomicPtr;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

const ID: Guid = [1;16];
const FRAMES: u32 = 8;
static SERIAL: Mutex<()> = Mutex::new(());
static DEVICE: AtomicPtr<Mock> = AtomicPtr::new(null_mut());

#[repr(C)]
struct Mock {
    table: *const VTable,
    api: AtomicPtr<Callbacks>,
    kind: [AtomicI32;2],
    planes: UnsafeCell<[[[u8; 32]; 2]; 2]>,
    output_count: AtomicI32,
    period: AtomicI32,
    latency: AtomicI32,
    current: AtomicU32,
    support: AtomicU32,
    error: AtomicI32,
    starts: AtomicU32,
    stops: AtomicU32,
    disposes: AtomicU32,
    releases: AtomicU32,
}

impl Default for Mock {
    fn default() -> Self {
        Self {
            table:&VTABLE, api:AtomicPtr::new(null_mut()),
            kind:[27.into(),27.into()], planes:UnsafeCell::new([[[0xaa;32];2];2]),
            output_count:2.into(), period:(FRAMES as i32).into(), latency:12.into(),
            current:44100.into(), support:48000.into(), error:0.into(), starts:0.into(),
            stops:0.into(), disposes:0.into(), releases:0.into(),
        }
    }
}

pub(super) unsafe fn activate(id: &Guid) -> Result<Driver,i32> {
    if *id != ID { return Err(INVALID); }
    let d = DEVICE.load(Acquire);
    if d.is_null() { return Err(FAILED); }
    Ok(d.cast())
}

unsafe fn mock<'a>(d: Driver) -> &'a Mock { &*d.cast::<Mock>() }
unsafe extern "system" fn init(d:Driver,_:Handle)->i32 {
    (mock(d).error.load(Acquire)!=1) as i32
}
unsafe extern "system" fn release(d:Driver)->u32 {
    mock(d).releases.fetch_add(1,Relaxed); 0
}
unsafe extern "system" fn start(d:Driver)->i32 {
    let f=mock(d);
    f.starts.fetch_add(1,Relaxed);
    if f.error.load(Acquire) == 7 { thread::sleep(Duration::from_millis(1630)); }
    let cb=&*f.api.load(Acquire);
    (cb.switch)(0,0); // Must not consume PCM until successful start.
    if f.error.load(Acquire)==3 { -997 } else { OK }
}
unsafe extern "system" fn stop(d:Driver)->i32 {
    mock(d).stops.fetch_add(1,Relaxed);
    if mock(d).error.load(Acquire)==4 { -999 } else { OK }
}
unsafe extern "system" fn channels(d:Driver,i:*mut i32,o:*mut i32)->i32 {
    *i=0; *o=mock(d).output_count.load(Acquire); OK
}
unsafe extern "system" fn latency(d:Driver,i:*mut i32,o:*mut i32)->i32 {
    *i=0; *o=mock(d).latency.load(Acquire); OK
}
unsafe extern "system" fn size(d:Driver,a:*mut i32,b:*mut i32,p:*mut i32,g:*mut i32)->i32 {
    *a=1; *b=8; *p=mock(d).period.load(Acquire); *g=1; OK
}
unsafe extern "system" fn can_rate(d:Driver,r:f64)->i32 {
    if mock(d).support.load(Acquire)==r as u32 { OK } else { -1000 }
}
unsafe extern "system" fn get_rate(d:Driver,r:*mut f64)->i32 {
    *r=mock(d).current.load(Acquire) as f64; OK
}
unsafe extern "system" fn set_rate(d:Driver,r:f64)->i32 {
    mock(d).current.store(r as u32,Release); OK
}
unsafe extern "system" fn info(d:Driver,p:*mut Channel)->i32 {
    (*p).kind=mock(d).kind[(*p).channel as usize].load(Acquire); OK
}
unsafe extern "system" fn create(d:Driver,b:*mut Buffer,n:i32,size:i32,cb:*const Callbacks)->i32 {
    let f=mock(d);
    if f.error.load(Acquire)==2 {return -997;}
    if n!=2 || size!=8 {return -998;}
    f.api.store(cb.cast_mut(),Release);
    for ch in 0..2 {
        let p=b.add(ch);
        if (*p).channel != ch as i32 || (*p).input!=0 {return -998;}
        let plane=(*f.planes.get())[ch].as_mut_ptr();
        (*p).halves=[plane.cast(),plane.add(1).cast()];
    }
    if f.error.load(Acquire)==6 { (*b).halves=[null_mut();2]; }
    OK
}
unsafe extern "system" fn dispose(d:Driver)->i32 {
    mock(d).disposes.fetch_add(1,Relaxed);
    if mock(d).error.load(Acquire)==5 { -999 } else { OK }
}
unsafe extern "system" fn ready(_:Driver)->i32 { OK }

static VTABLE:VTable=VTable{
    unknown:[0;2],release,init,info:[0;3],start,stop,channels,latencies:latency,size,
    can_rate,get_rate,set_rate,clocks:[0;3],channel_info:info,create,dispose,other:[0;2],ready,
};

struct Trial {
    f:Box<Mock>,
    sink:*mut AmlAsio,
    _lock:std::sync::MutexGuard<'static,()>,
}
impl Trial {
    fn new()->Self {
        let _lock=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let f=Box::<Mock>::default();
        DEVICE.store(core::ptr::from_ref(&*f).cast_mut(),Release);
        let sink=unsafe{aml_asio_create()};
        assert!(!sink.is_null());
        Self {f,sink,_lock}
    }
    fn open(&self,rate:u32,bits:u32,allow:u32)->Result<Format,i32> {
        let mut fmt=Format::default();
        let hr=unsafe {aml_asio_open(self.sink,&ID,rate,bits,allow,&mut fmt)};
        if hr==OK {Ok(fmt)} else {Err(hr)}
    }
    fn status(&self)->Stats {
        let mut stats=Stats::default();
        unsafe {aml_asio_stats(self.sink,&mut stats);}
        stats
    }
    unsafe fn cb(&self)->&Callbacks { &*self.f.api.load(Acquire) }
}
impl Drop for Trial {
    fn drop(&mut self) {
        unsafe {aml_asio_destroy(self.sink);}
        DEVICE.store(null_mut(),Release);
    }
}

#[derive(Default)]
struct Feed {
    calls:AtomicU32,
    mode:AtomicI32,
    entered:AtomicBool,
    release:AtomicBool,
}
impl Feed {
    fn ctx(&self)->Handle { core::ptr::from_ref(self).cast_mut().cast() }
}
unsafe extern "C" fn read(ctx:Handle,pcm:*mut i32,n:u32,w:*mut u32,end:*mut u32)->i32 {
    let f=&*ctx.cast::<Feed>();
    f.calls.fetch_add(1,Relaxed);
    match f.mode.load(Acquire) {
        1=>return WOULD_BLOCK,
        2=>{*w=3;*end=1;}
        3=>return 1,
        4=>{*w=n+1;return OK;}
        6=>{*w=2;return WOULD_BLOCK;}
        5=>{
            f.entered.store(true,Release);
            while !f.release.load(Acquire) {thread::yield_now();}
            *w=n;
        }
        _=>*w=n,
    }
    for i in 0..*w as usize {
        *pcm.add(2*i)=0x7fffff00;
        *pcm.add(2*i+1)=i32::MIN;
    }
    OK
}

fn until(test:impl Fn()->bool) {
    let deadline=Instant::now()+Duration::from_secs(3);
    while !test() {
        assert!(Instant::now()<deadline,"worker timeout");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn layout_endian_and_sign_extension() {
    for (kind,bits,container) in [(16,16,16),(17,24,24),(18,32,32),(24,16,32),
                                  (25,18,32),(26,20,32),(27,24,32)] {
        let mut f=pcm::layout(kind,16,false).unwrap();
        assert_eq!((f.valid_bits,f.container_bits),(bits,container));
        f.period_frames=4;
        let input=[i32::MIN,0,-1,0,i32::MAX,0];
        let mut dest=[0xccu8;18];
        unsafe { pcm::pack(dest.as_mut_ptr().add(1),input.as_ptr(),3,f); }
        let len=(container/8) as usize;
        for (i,v) in [i32::MIN>>(32-bits),-1,i32::MAX>>(32-bits),0].iter().enumerate() {
            assert_eq!(&dest[1+i*len..1+(i+1)*len],&v.to_le_bytes()[..len]);
        }
        assert_eq!(dest[0],0xcc);
        assert_eq!(dest[1+4*len],0xcc);
    }
    assert!(pcm::layout(19,24,false).is_err());
    assert!(pcm::layout(24,24,false).is_err());
    assert!(pcm::layout(20,16,true).is_err());
    assert!(pcm::layout(3,24,true).is_err());
    let mut float=pcm::layout(19,24,true).unwrap();
    float.period_frames=2;
    let samples=[i32::MIN,0,1<<30,0];
    let mut out=[0u8;8];
    unsafe {pcm::pack(out.as_mut_ptr(),samples.as_ptr(),2,float);}
    assert_eq!(&out[..4], &(-1.0f32).to_le_bytes());
    assert_eq!(&out[4..], &0.5f32.to_le_bytes());
}

#[test]
fn native_first_strict_then_explicit_compatibility() {
    let t=Trial::new();
    assert_eq!(t.open(176400,24,0).unwrap_err(),UNSUPPORTED);
    assert_eq!(t.f.current.load(Acquire),44100);
    let fmt=t.open(176400,24,1).unwrap();
    assert_eq!((fmt.sample_rate,fmt.container_bits,fmt.valid_bits),(48000,32,24));
    assert_eq!((fmt.period_frames,fmt.output_latency_frames),(8,12));
    let other=unsafe{aml_asio_create()};
    let mut out=Format::default();
    assert_eq!(unsafe{aml_asio_open(other,&ID,48000,24,0,&mut out)},BUSY);
    unsafe {aml_asio_destroy(other);}
    assert_eq!(unsafe{aml_asio_close(t.sink,0)},OK);
    t.f.kind[1].store(16,Release);
    assert_eq!(t.open(48000,16,1).unwrap_err(),UNSUPPORTED);
    t.f.kind[0].store(16,Release);
    assert_eq!(t.open(48000,24,0).unwrap_err(),UNSUPPORTED);
    assert_eq!(t.open(48000,24,1).unwrap().valid_bits,16);
}

#[test]
fn submission_clock_never_pairs_different_publications() {
    let clock = SubmissionClock::default();
    assert_eq!(clock.sample(), (0, 0));
    clock.publish(1, 107);
    assert_eq!(clock.sample(), (1, 107));
    // Stop a publication between its frame and timestamp stores.
    clock.version.store(3, Relaxed);
    clock.frames.store(2, Release);
    assert_eq!(clock.sample(), (2, 0));
    clock.qpc.store(207, Release);
    assert_eq!(clock.sample(), (2, 0));
    clock.version.store(4, Release);
    assert_eq!(clock.sample(), (2, 207));

    thread::scope(|scope| {
        let writer = scope.spawn(|| {
            for frames in 3..=100_000 {
                if frames % 1000 == 0 { clock.publish(0, 0); }
                clock.publish(frames, frames * 100 + 7);
            }
        });
        while !writer.is_finished() {
            let (frames, qpc) = clock.sample();
            if qpc != 0 { assert_eq!(qpc, frames * 100 + 7); }
        }
    });
    assert_eq!(clock.sample(), (100_000, 10_000_007));
}

#[test]
fn submission_clock_ignores_empty_periods_and_restarts_cleanly() {
    let f = Feed::default();
    let t = Trial::new();
    let stamp = || {
        let s = t.status();
        (s.submitted_frames, s.submitted_qpc)
    };
    unsafe {
        t.open(48000, 24, 0).unwrap();
        assert_eq!(aml_asio_start(t.sink, f.ctx(), Some(read)), OK);
        let sw = t.cb().switch;
        assert_eq!(stamp(), (0, 0));
        let mut before = 0;
        let mut after = 0;
        assert_ne!(QueryPerformanceCounter(&mut before), 0);
        sw(0, 0);
        assert_ne!(QueryPerformanceCounter(&mut after), 0);
        let first = stamp();
        assert_eq!(first.0, FRAMES as u64);
        assert!(first.1 != 0 && (before as u64..=after as u64).contains(&first.1));

        aml_asio_set_blocked(t.sink, 1);
        sw(1, 0);
        aml_asio_set_blocked(t.sink, 0);
        f.mode.store(1, Release);
        sw(0, 0);
        assert_eq!(stamp(), first);
        assert_eq!(aml_asio_stop(t.sink, 0), OK);
        assert_eq!(aml_asio_start(t.sink, f.ctx(), Some(read)), OK);
        assert_eq!(stamp(), (first.0, 0));
        f.mode.store(0, Release);
        (t.cb().time)(null_mut(), 1, 0);
        let second = stamp();
        assert_eq!(second.0, 2 * FRAMES as u64);
        assert!(second.1 >= first.1);

        let handle = t.sink as usize;
        let closing = thread::spawn(move || aml_asio_close(handle as *mut AmlAsio, 1));
        until(|| (*t.sink).drain.load(Acquire));
        sw(0, 0);
        sw(1, 0);
        sw(0, 0);
        assert_eq!(closing.join().unwrap(), OK);
        assert_eq!(stamp(), second);

        t.open(48000, 24, 0).unwrap();
        assert_eq!(stamp(), (0, 0));
        assert_eq!(aml_asio_start(t.sink, f.ctx(), Some(read)), OK);
        sw(1, 0); // stale callback from the previous session
        assert_eq!(stamp(), (0, 0));
        f.mode.store(2, Release);
        (t.cb().switch)(0, 0); // partial terminal buffer with three real frames
        let last = stamp();
        assert_eq!(last.0, 3);
        assert!(last.1 >= second.1);
        (t.cb().switch)(1, 0);
        assert_eq!(stamp(), last);
        assert_eq!(aml_asio_close(t.sink, 0), OK);
    }
}

#[test]
fn waits_need_fresh_media_and_only_zero_read_silence() {
    let f = Feed::default();
    let t = Trial::new();
    unsafe {
        for failure in [0, 1, 2] {
            t.open(48000, 24, 0).unwrap();
            assert_eq!(aml_asio_start(t.sink, f.ctx(), Some(read)), OK);
            let sw = t.cb().switch;
            f.mode.store(0, Release);
            sw(0, 0);
            let before = t.status();
            assert_eq!(before.wait_recovered, 0);
            f.mode.store(if failure == 1 { 6 } else { 1 }, Release);
            sw(1, 0);
            f.mode.store(1, Release);
            aml_asio_set_blocked(t.sink, (failure == 2) as u32);
            sw(0, 0);
            aml_asio_set_blocked(t.sink, 0);
            sw(1, 0);
            let waiting = t.status();
            assert_eq!((waiting.source_waits, waiting.silence_frames, waiting.wait_recovered), (1, 24, 0));
            assert_eq!((waiting.submitted_frames, waiting.submitted_qpc),
                       (before.submitted_frames, before.submitted_qpc));
            f.mode.store(0, Release);
            sw(0, 0);
            sw(1, 0);
            let after = t.status();
            assert_eq!(after.submitted_frames, 24);
            assert_eq!(after.wait_recovered, (failure == 0) as u32);
            f.mode.store(2, Release);
            sw(0, 0);
            assert_eq!(t.status().wait_recovered, 0);
            assert_eq!(aml_asio_close(t.sink, 0), OK);
        }
    }
}

#[test]
fn waits_blocking_tail_drain_and_counters() {
    let f=Feed::default();
    let t=Trial::new();
    t.open(48000,24,0).unwrap();
    unsafe {
        assert_eq!(aml_asio_start(t.sink,f.ctx(),Some(read)),OK);
        let sw=t.cb().switch;
        assert_eq!(f.calls.load(Acquire),0);
        assert_eq!(*t.f.planes.get(), [[[0;32];2];2]);
        f.mode.store(1,Release);
        sw(0,0);sw(1,0);
        assert_eq!(t.status().source_waits,1);
        assert_eq!(t.status().waiting,1);
        aml_asio_set_blocked(t.sink,1);
        sw(0,0);
        assert_eq!(f.calls.load(Acquire),2);
        aml_asio_set_blocked(t.sink,0);
        f.mode.store(0,Release);
        (t.cb().time)(null_mut(),1,0);
        assert_eq!(t.status().waiting,0);
        f.mode.store(2,Release);
        sw(0,0);
        let buffers=*t.f.planes.get();
        assert_eq!(&buffers[0][0][..4],&0x007fffffi32.to_le_bytes());
        assert_eq!(&buffers[1][0][..4],&(-8388608i32).to_le_bytes());
        assert_eq!(&buffers[1][0][12..],&[0;20]);
        assert_eq!(t.status().eos,1);
        sw(1,0); sw(0,0);
        assert_eq!(t.status().complete,0);
        sw(1,0);
        assert_eq!(t.status().complete,1);
        assert_eq!(aml_asio_close(t.sink,1),OK);
        sw(0,0); // no callback can reach the previous source after close
        let stats=t.status();
        assert_eq!((stats.submitted_frames,stats.submitted_buffers,stats.silence_frames),(11,2,53));
        assert_eq!((stats.client_starts,stats.state,stats.last_error),(1,CLOSED,OK));
        assert_eq!((stats.stop_result,stats.dispose_result,stats.remaining_refs),(0,0,0));
        assert_eq!(f.calls.load(Acquire),4);
    }
}

#[test]
fn failure_cleanup_reuses_handle() {
    let f=Feed::default();
    let t=Trial::new();
    for code in [1,2,6] {
        t.f.error.store(code,Release);
        assert!(t.open(48000,24,0).is_err());
        assert_eq!(t.f.current.load(Acquire), 44100);
    }
    assert_eq!(t.f.releases.load(Acquire),3);
    assert_eq!(t.f.disposes.load(Acquire),1);
    t.f.error.store(0,Release);
    t.f.output_count.store(1,Release);
    assert_eq!(t.open(48000,24,0).unwrap_err(),UNSUPPORTED);
    t.f.output_count.store(2,Release);
    t.f.period.store(65537,Release);
    assert_eq!(t.open(48000,24,0).unwrap_err(),BAD_SIZE);
    t.f.period.store(8,Release);
    unsafe {
        for (code,expected) in [(3,OK),(4,STOP_FAILED),(5,DISPOSE_FAILED),(0,OK)] {
            t.f.error.store(code,Release);
            t.open(48000,24,0).unwrap();
            let hr=aml_asio_start(t.sink,f.ctx(),Some(read));
            assert_eq!(hr,if code==3 {BUSY} else {OK});
            assert_eq!(aml_asio_close(t.sink,0),expected);
        }
    }
    assert_eq!(t.f.stops.load(Acquire),3);
}

#[test]
fn pause_restart_and_driver_notices() {
    let f=Feed::default();
    let t=Trial::new();
    t.open(48000,24,0).unwrap();
    unsafe {
        assert_eq!(aml_asio_start(t.sink,f.ctx(),Some(read)),OK);
        let sw=t.cb().switch;
        sw(0,0);
        let sink=t.sink as usize;
        let stop=thread::spawn(move||aml_asio_stop(sink as *mut AmlAsio,1));
        until(||(*t.sink).drain.load(Acquire));
        sw(1,0); sw(0,0); sw(1,0);
        assert_eq!(stop.join().unwrap(),OK);
        assert_eq!(f.calls.load(Acquire),1);
        assert_eq!(t.status().state,OPEN);
        assert_eq!(aml_asio_start(t.sink,f.ctx(),Some(read)),OK);
        let msg=t.cb().message;
        t.f.latency.store(28,Release);
        assert_eq!(msg(6,0,null_mut(),null_mut()),1);
        until(||t.status().output_latency_frames==28);
        (t.cb().rate)(48000.);
        assert_eq!(t.status().reopen,0);
        sw(0,0);
        (t.cb().rate)(44100.);
        sw(1,0);
        assert_eq!(t.status().reopen,1);
        assert_eq!(f.calls.load(Acquire),2);
        assert_eq!(aml_asio_close(t.sink,0),OK);
        for kind in 3..=5 {
            t.open(48000,24,0).unwrap();
            assert_eq!(aml_asio_start(t.sink,f.ctx(),Some(read)),OK);
            let msg=t.cb().message;
            assert_eq!(msg(1,kind,null_mut(),null_mut()),1);
            assert_eq!(msg(kind,0,null_mut(),null_mut()),1);
            assert_eq!(t.status().reopen,1);
            assert_eq!(aml_asio_close(t.sink,0),OK);
        }
    }
}

#[test]
fn in_flight_callback_keeps_source_alive() {
    let f=Feed::default();
    let t=Trial::new();
    t.open(48000,24,0).unwrap();
    f.mode.store(5,Release);
    unsafe {
        assert_eq!(aml_asio_start(t.sink,f.ctx(),Some(read)),OK);
        let sw=t.cb().switch;
        let render=thread::spawn(move||sw(0,0));
        until(||f.entered.load(Acquire));
        let sink=t.sink as usize;
        let closing=thread::spawn(move||aml_asio_close(sink as *mut AmlAsio,0));
        thread::sleep(Duration::from_millis(20));
        let released=t.f.releases.load(Acquire);
        f.release.store(true,Release);
        render.join().unwrap();
        assert_eq!(closing.join().unwrap(),OK);
        assert_eq!(released,0);
        assert_eq!(t.f.releases.load(Acquire),1);
    }
}

#[test]
fn broken_source_and_no_callback_timeout() {
    let f=Feed::default();
    let t=Trial::new();
    unsafe {
        t.open(48000,24,0).unwrap();
        f.mode.store(4,Release);
        assert_eq!(aml_asio_start(t.sink,f.ctx(),Some(read)),OK);
        (t.cb().switch)(0,0);
        assert_eq!(t.status().submitted_frames,0);
        assert_eq!(t.status().state,FAULTED);
        assert_eq!(aml_asio_close(t.sink,0),UNEXPECTED);
        t.open(48000,24,0).unwrap();
        assert_eq!(aml_asio_start(t.sink,f.ctx(),Some(read)),OK);
        f.mode.store(0,Release);
        (t.cb().switch)(0,0);
        assert_eq!(t.status().submitted_frames,FRAMES as u64);
        assert_eq!(aml_asio_close(t.sink,1),DRAIN_TIMEOUT);
        assert_eq!(t.f.releases.load(Acquire),2);
    }
}

#[test]
fn slow_vendor_start_does_not_trip_the_running_callback_watchdog() {
    let t = Trial::new();
    let source = Feed::default();
    unsafe {
        t.open(48000, 24, 0).unwrap();
        t.f.error.store(7, Release);
        assert_eq!(aml_asio_start(t.sink, source.ctx(), Some(read)), OK);
        thread::sleep(Duration::from_millis(120));
        assert_eq!(t.status().reopen, 0);
        assert_eq!(t.status().underruns, 0);
        (t.cb().switch)(0, 0);
        assert_eq!(source.calls.load(Acquire), 1);
        assert_eq!(aml_asio_close(t.sink, 0), OK);
    }
}

#[test]
fn cancelled_before_media_and_stalled_callback() {
    let t = Trial::new();
    let source = Feed::default();
    unsafe {
        t.open(48000, 24, 0).unwrap();
        assert_eq!(aml_asio_start(t.sink, source.ctx(), Some(read)), OK);
        let old = t.cb().switch;
        assert_eq!(aml_asio_close(t.sink, 1), OK);
        assert_eq!(t.status().drain_ms, 0);
        old(0, 0);
        t.open(48000, 24, 0).unwrap();
        assert_eq!(aml_asio_start(t.sink, source.ctx(), Some(read)), OK);
        old(1, 0);
        assert_eq!(source.calls.load(Acquire), 0);
        until(|| t.status().reopen != 0);
        assert_eq!(t.status().underruns, 1);
        assert_eq!(aml_asio_close(t.sink, 0), OK);
    }
}

#[test]
fn retired_driver_never_touches_a_new_source() {
    let t = Trial::new();
    let old_feed = Feed::default();
    let new_feed = Feed::default();
    unsafe {
        t.open(48000, 24, 0).unwrap();
        assert_eq!(aml_asio_start(t.sink, old_feed.ctx(), Some(read)), OK);
        let (sw, msg, rate, time) = (t.cb().switch, t.cb().message, t.cb().rate, t.cb().time);
        t.f.error.store(5, Release);
        assert_eq!(aml_asio_close(t.sink, 0), DISPOSE_FAILED);
        t.f.error.store(0, Release);
        // Wrap every table at least once, including any quarantined slot.
        for i in 0..34 {
            t.open(48000, 24, 0).unwrap();
            assert_eq!(aml_asio_start(t.sink, new_feed.ctx(), Some(read)), OK);
            assert_eq!(*t.f.planes.get(), [[[0;32];2];2]);
            sw(0, 0);
            time(null_mut(), 1, 0);
            msg(3, 0, null_mut(), null_mut());
            rate(44100.);
            assert_eq!(t.status().reopen, 0);
            assert_eq!(new_feed.calls.load(Acquire), i);
            (t.cb().switch)(0, 0);
            assert_eq!(new_feed.calls.load(Acquire), i + 1);
            aml_asio_set_blocked(t.sink, 1);
            (t.cb().switch)(0, 0);
            assert_eq!(*t.f.planes.get(), [[[0;32];2];2]);
            assert_eq!(new_feed.calls.load(Acquire), i + 1);
            assert_eq!(aml_asio_close(t.sink, 0), OK);
        }
        assert_eq!(old_feed.calls.load(Acquire), 0);
    }
}
