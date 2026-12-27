//! Driver ownership stays on one STA, including partial-open cleanup.
use super::*;

#[cfg(not(test))]
unsafe fn activate(id: &Guid) -> Result<Driver, i32> {
    let mut driver: Driver = null_mut();
    // IASIO drivers expose the CLSID itself as their interface ID.
    let hr = CoCreateInstance(id, null_mut(), 1, id, &mut driver);
    if hr < 0 { return Err(hr); }
    if driver.is_null() { return Err(FAILED); }
    Ok(driver)
}

#[cfg(test)]
use tests::activate;

fn status(code: i32) -> i32 {
    match code {
        -994 => NO_MEMORY,
        -998 => INVALID,
        -1000 | -999 | -996 | -995 => DEVICE_LOST,
        _ => BUSY,
    }
}

unsafe fn sample_rate(d: Driver, req: Request, rollback: &mut Option<(f64, f64)>) -> Result<u32, i32> {
    let api = &**d;
    let mut current = 0.;
    if (api.get_rate)(d, &mut current) != 0 { current = 0.; }
    let original = current;
    for candidate in pcm::rates(req.rate, current as u32, req.convert) {
        if candidate == 0 { break; }
        let requested = candidate as f64;
        if !current.is_finite() || (current - requested).abs() >= 0.5 {
            if (api.can_rate)(d, requested) != 0 { continue; }
            let hr = (api.set_rate)(d, requested);
            if hr != 0 {
                if hr == -997 { return Err(BUSY); }
                continue;
            }
            if (8000.0..=768000.0).contains(&original) {
                *rollback = Some((original, requested));
            }
        }
        if (api.get_rate)(d, &mut current) == 0 && (current - requested).abs() < 0.5 {
            return Ok(candidate);
        }
    }
    Err(UNSUPPORTED)
}

unsafe fn query(d: Driver, req: Request, rollback: &mut Option<(f64, f64)>) -> Result<Format, i32> {
    let api = &**d;
    #[cfg(not(test))]
    let window = GetDesktopWindow();
    #[cfg(test)]
    let window = null_mut();
    if (api.init)(d, window) == 0 { return Err(BUSY); }
    let rate = sample_rate(d, req, rollback)?;
    let (mut inputs, mut outputs) = (0, 0);
    if (api.channels)(d, &mut inputs, &mut outputs) != 0 || outputs < 2 {
        return Err(UNSUPPORTED);
    }
    let mut kind = 0;
    for ch in 0..2 {
        let mut info = Channel { channel:ch, ..Channel::default() };
        let err = (api.channel_info)(d, &mut info);
        if err != 0 { return Err(status(err)); }
        if info.input != 0 || info.channel != ch || (ch == 1 && info.kind != kind) {
            return Err(UNSUPPORTED);
        }
        kind = info.kind;
    }
    let mut format = pcm::layout(kind, req.bits, req.convert)?;
    let (mut low, mut high, mut frames, mut step) = (0, 0, 0, 0);
    if (api.size)(d, &mut low, &mut high, &mut frames, &mut step) != 0
        || low < 1 || frames < low || frames > high || frames > MAX_FRAMES as i32
    {
        return Err(BAD_SIZE);
    }
    format.sample_rate = rate;
    format.period_frames = frames as u32;
    Ok(format)
}

unsafe fn latency(d: Driver, s: &AmlAsio) -> u32 {
    let (mut input, mut output) = (0, 0);
    let delay = if ((**d).latencies)(d, &mut input, &mut output) == OK && output >= 0 {
        output as u32
    } else {
        s.period.load(Acquire) * 2
    };
    s.delay.store(delay, Release);
    delay
}

struct Session {
    driver: Driver,
    channels: UnsafeCell<[Buffer;2]>,
    scratch: *mut i32,
    created: bool,
    started: bool,
    rollback: Option<(f64, f64)>,
}

impl Session {
    unsafe fn open(&mut self, s: &AmlAsio, req: Request) -> Result<(),i32> {
        let d = self.driver;
        let mut format = query(d, req, &mut self.rollback)?;
        let n = format.period_frames;
        self.scratch = HeapAlloc(GetProcessHeap(), 8, n as usize * 8).cast();
        if self.scratch.is_null() { return Err(NO_MEMORY); }
        s.period.store(n, Release);
        s.rate.store(format.sample_rate, Release);
        let callbacks = render::callbacks(s)?;
        render::publish(s);
        let err = ((**d).create)(d, self.channels.get().cast(), 2, n as i32, callbacks);
        if err != OK { return Err(status(err)); }
        self.created = true;
        // Keep the descriptors and callbacks stable until disposeBuffers.
        let buffers = *self.channels.get();
        let planes = [buffers[0].halves, buffers[1].halves];
        let bytes = (n * (format.container_bits / 8)) as usize;
        for (i, plane) in planes.iter().flatten().enumerate() {
            if plane.is_null() || planes.iter().flatten().take(i).any(|other| other == plane) {
                return Err(FAILED);
            }
            core::ptr::write_bytes(*plane, 0, bytes);
        }
        format.output_latency_frames = latency(d,s);
        let ready = ((**d).ready)(d) == OK;
        *s.render.get() = render::Render {
            format, planes, ready, driver:d, scratch:self.scratch, quiet:0,
        };
        if s.reopen.load(Acquire) { return Err(DEVICE_LOST); }
        *s.negotiated.get() = format;
        s.state.store(OPEN, Release);
        Ok(())
    }

    unsafe fn start(&mut self, s: &AmlAsio) -> i32 {
        if self.started || !self.created { return UNEXPECTED; }
        if s.reopen.load(Acquire) { return DEVICE_LOST; }
        let r = &mut *s.render.get();
        r.quiet = 0;
        let bytes = (r.format.period_frames * (r.format.container_bits / 8)) as usize;
        // A stop/restart may leave old media in either half. A synchronous
        // switch from start() sees a zeroed period and cannot consume PCM if
        // the driver subsequently reports that it failed to start.
        for &plane in r.planes.iter().flatten() { core::ptr::write_bytes(plane, 0, bytes); }
        render::publish(s);
        let err = ((**self.driver).start)(self.driver);
        if err != 0 { return status(err); }
        self.started = true;
        self.rollback = None;
        s.starts.fetch_add(1, Relaxed);
        s.state.store(RUNNING, Release);
        OK
    }

    unsafe fn stop(&mut self, s: &AmlAsio) {
        render::unpublish();
        if self.started {
            let err = ((**self.driver).stop)(self.driver);
            s.stop_result.store(err, Release);
            if err != OK { s.teardown_error(STOP_FAILED); }
            self.started = false;
        }
        if self.created {
            s.state.store(if s.error.load(Acquire) < 0 { FAULTED } else { OPEN }, Release);
        }
    }

    unsafe fn release(&mut self, s: &AmlAsio) {
        self.stop(s);
        let d = self.driver;
        if self.created {
            let status = ((**d).dispose)(d);
            s.dispose_result.store(status, Release);
            if status != OK { s.teardown_error(DISPOSE_FAILED); }
            self.created = false;
        }
        // Only undo our own rate request if startup never committed. A newer
        // external clock change wins. Do not issue further commands after a
        // failed dispose, when the driver's buffer ownership is uncertain.
        if let Some((before, requested)) = self.rollback.take() {
            let mut current = 0.0;
            if matches!(s.dispose_result.load(Acquire), i32::MIN | OK)
                && before != requested && ((**d).get_rate)(d, &mut current) == OK
                && (current - requested).abs() < 0.5
            {
                let _ = ((**d).set_rate)(d, before);
            }
        }
        s.refs.store(((**d).release)(d), Release);
        if !self.scratch.is_null() { HeapFree(GetProcessHeap(), 0, self.scratch.cast()); }
        *s.render.get() = render::Render::default();
    }

    unsafe fn run(&mut self, s: &AmlAsio) {
        let handles = [s.wake, s.latency];
        let mut last_seen = GetTickCount64();
        let mut last_count = 0;
        let watchdog_ms = (4000 * u64::from(s.period.load(Acquire))
            / u64::from(s.rate.load(Acquire).max(1)) + 250).max(1500);
        loop {
            match wait_command(&handles) {
                0 => {
                    let hr = match s.command.load(Acquire) {
                        CMD_START => {
                            let result = self.start(s);
                            // Vendor startup may block longer than the running
                            // callback watchdog. Count from its return.
                            last_count = s.callbacks.load(Acquire);
                            last_seen = GetTickCount64();
                            result
                        }
                        CMD_STOP => {
                            self.stop(s);
                            s.error.load(Acquire)
                        }
                        _ => break,
                    };
                    s.result.store(hr, Release);
                    SetEvent(s.reply);
                }
                1 => { latency(self.driver, s); }
                TIMEOUT => {}
                _ => { s.fail(FAILED); break; }
            }
            if self.started && s.state.load(Acquire) == RUNNING
                && !s.reopen.load(Acquire) && !s.complete.load(Acquire)
            {
                let count = s.callbacks.load(Acquire);
                let now = GetTickCount64();
                if count != last_count {
                    last_count = count;
                    last_seen = now;
                } else if now.wrapping_sub(last_seen) >= watchdog_ms {
                    s.underruns.fetch_add(1, Relaxed);
                    if s.eos.load(Acquire) { s.fail(DRAIN_TIMEOUT); }
                    else { s.reopen.store(true, Release); }
                }
            }
        }
    }
}

unsafe fn worker(s: &AmlAsio) -> Result<(),i32> {
    let _ = s.command.load(Acquire);
    let req = *s.request.get();
    let driver = activate(&req.clsid)?;
    let mut session = Session {
        driver, created:false, started:false, scratch:null_mut(), rollback:None,
        channels:UnsafeCell::new([Buffer::default(), Buffer { channel:1, ..Buffer::default() }]),
    };
    let result = session.open(s, req);
    if result.is_ok() {
        s.result.store(OK, Release);
        SetEvent(s.reply);
        session.run(s);
    }
    if let Err(err) = result { s.record(err); }
    session.release(s);
    result
}

pub unsafe extern "system" fn entry(ctx: Handle) -> u32 {
    let s = &*ctx.cast::<AmlAsio>();
    #[cfg(not(test))]
    let com = CoInitializeEx(null_mut(), 2); // COINIT_APARTMENTTHREADED
    #[cfg(test)]
    let com = OK;
    let result = if com < 0 { Err(com) } else { worker(s) };
    #[cfg(not(test))]
    if com >= 0 { CoUninitialize(); }
    s.state.store(CLOSED, Release);
    if let Err(err) = result {
        s.record(err);
        s.result.store(err, Release);
        SetEvent(s.reply);
    }
    0
}
