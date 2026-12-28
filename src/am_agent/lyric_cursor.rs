//! Visual timing only. Never feed an inferred source position back into
//! currentTime, the system transport, audio buffers or user offset settings.
use super::manual_seek::LyricSeek;
use super::*;
use crate::am_exclusive::LyricCursor;
use crate::am_exclusive::PendingCursor;
use crate::smtc::SmtcState;

#[derive(Clone, Copy)]
struct Request {
    pid: u32,
    item: u64,
    client: u32,
    command: u64,
    start: Instant,
    seek: Option<LyricSeek>,
}

impl SharedSnapshot {
    fn lyric_request(&self, ui: &SmtcState) -> Option<Request> {
        let pid = ui.agent_pid?;
        if self.agent_pid != Some(pid)
            || !self.connected
            || !self.active
            || !matches!(self.status.as_str(), "Playing" | "Paused")
            || self.title != ui.title
            || self
                .adam_id
                .as_ref()
                .zip(ui.adam_id.as_ref())
                .is_some_and(|(a, b)| a != b)
            || self.pending_play_tracks
            || self.cmd_in_flight
            || self.transition_from_pqi.is_some()
            || self.seeking_in_flight != 0
            || self.optimistic_seek_target.is_some()
            || self.pending_reload_seek.is_some()
            || self.scrubber_indeterminate
        {
            return None;
        }
        Some(Request {
            pid,
            item: self.pqi_id?,
            client: self.client_id,
            command: self.cmd_epoch,
            start: self.track_started_at?,
            seek: self.current_lyric_seek(),
        })
    }
}

/// Estimate the source frame at the start of this new endpoint. The
/// decoder works in whole compressed packets, but the queue can be retired
/// partway through one. Neither the dropped prefix alone nor the time of
/// the RPC is a media timestamp. Use the actual cold prefill of this stream
/// as the upper edge, remove the observed prefix, then restore that prefix
/// after aligning the decoder origin. The uncertainty is about one packet.
fn first_frame(c: LyricCursor, target: f64) -> Option<u64> {
    let rate = u64::from(c.rate);
    let packet = u64::from(c.packet);
    if !target.is_finite()
        || !(1.0..=86_400.0).contains(&target)
        || !(44_100..=192_000).contains(&rate)
        || !packet.is_power_of_two()
        || !(1024..=8192).contains(&packet)
        || packet * 8 > rate
        || !(rate / 2..=rate * 2).contains(&c.prefill)
        || c.prefix == 0
        || c.prefill.abs_diff(c.prefix) > rate / 2
    {
        return None;
    }
    let edge = (target * rate as f64).round() as u64 + c.prefill;
    Some(edge.checked_sub(c.prefix)? / packet * packet + c.prefix)
}

/// On the standard queue, independently observed EOF tails land on
/// either of two adjacent packet boundaries, even with a measured prefill.
/// Center that one-packet uncertainty for rendering only. A rate change
/// can lose the cold measurement, but never replace an inconsistent one.
fn seek_frame(c: LyricCursor, target: f64) -> Option<u64> {
    if let Some(trim) = c.trim {
        // The trim starts at the first complete source packet. Round its
        // origin first, then add the exact (possibly partial) discarded
        // prefix. At track start a sub-packet measurement error may round
        // back to zero, but a negative packet index is never valid.
        let rate = u64::from(c.rate);
        let packet = u64::from(c.packet);
        if !(0.0..=86_400.0).contains(&target)
            || !(44_100..=192_000).contains(&rate)
            || !(1024..=8192).contains(&packet)
            || !packet.is_power_of_two()
            || trim > rate * 3 / 4
            || c.prefix > rate * 2
            || c.prefill != 0
        {
            return None;
        }
        let requested = (target * rate as f64).round() as u64;
        let index = (requested + packet / 2).checked_sub(trim)? / packet;
        return Some(index * packet + c.prefix);
    }
    let standard = u64::from(c.rate) * 3 / 2;
    if !c.has_standard_seek_queue() || (c.prefill != 0 && c.prefill != standard) {
        return first_frame(c, target);
    }
    let ceiling = first_frame(LyricCursor { prefill: standard, ..c }, target)?;
    ceiling.checked_sub(u64::from(c.packet) / 2)
}

impl Request {
    fn same_source(self, other: Self) -> bool {
        self.pid == other.pid && self.client == other.client && self.item == other.item
            && self.start == other.start && self.command == other.command
            && self.seek.map(|s| s.epoch) == other.seek.map(|s| s.epoch)
    }

    fn position(self, cursor: LyricCursor, raw: f64, duration: f64, now: Instant) -> Option<f64> {
        let measured = cursor.trim.is_some();
        if !raw.is_finite()
            || !duration.is_finite()
            || duration <= 0.0
            || raw <= 0.0
            || raw > duration
            || cursor.rate == 0
        {
            return None;
        }
        let elapsed = now.checked_duration_since(cursor.zero)?.as_secs_f64();
        // A verified continuation already excludes paused wall time. Its
        // virtual zero moves forward by the pause, so the original cold-open
        // deadline and the RPC-to-output window no longer describe it.
        let continued = cursor.carried.is_some();
        let anchor = if let Some(seek) = self.seek {
            // A request that has been superseded, restored or rebuffered
            // must never project a previous endpoint onto this item.
            let wait = cursor.zero.checked_duration_since(seek.confirmed)?;
            // Once the decoder supplies an independent trim, a late first
            // Playing sample is not evidence against that frame origin.
            let target = if measured { seek.command_target } else { seek.target };
            if seek.confirmed < self.start
                || (measured && target > duration)
                || (!continued && wait > Duration::from_secs(2))
                || (!continued && !measured && (raw - target - elapsed - wait.as_secs_f64()).abs() > 0.4)
            {
                return None;
            }
            seek_frame(cursor, target)? as f64 / f64::from(cursor.rate)
        } else {
            // Independently verified first media on a fresh endpoint. Do
            // not use the prefill as a delay at initial play or rate change.
            if measured
                || cursor.prefix != 0
                || self.start.saturating_duration_since(cursor.zero) > Duration::from_secs(12)
                // track_started_at may precede the first decoder by a long
                // network load. A verified cold prefill for this very item
                // is independent evidence of origin. Still check the media
                // time, the old-output direction and unmeasured starts.
                || (!continued && ((cursor.packet != 0 && cursor.prefill == 0
                    && cursor.zero.saturating_duration_since(self.start)
                    > Duration::from_secs(12)) || (elapsed - raw).abs() > 0.8))
            {
                return None;
            }
            0.0
        };
        let projected = anchor + elapsed;
        // Reject implausible stale samples even if the device stayed live.
        // Pauses can lose an entire queued block each time, so give a
        // verified decoder more room than an uncorroborated cold estimate.
        let tolerance = if continued { 8.0 } else { 1.6 };
        if (projected - raw).abs() > tolerance || projected > duration + 2.0 {
            return None;
        }
        Some(projected.min(duration))
    }
}

// A pause changes the device, not the lyric position. Keep the last visual
// sample only for the identical item, command and confirmed seek. In
// particular, a stopped/reloaded item with the same title cannot inherit it.
#[derive(Clone, Copy)]
struct Projection {
    request: Request,
    at: Instant,
    raw: f64,
    position: f64,
    // A gapless transition can expose two Apple positions for the same
    // music. Remember the observed echo only to recognize stale callbacks.
    // Never add it to the ASIO position or to a user preference.
    late_by: Option<f64>,
    paused: bool,
    resuming: Option<Instant>,
}

impl Projection {
    fn known_gapless_time(&self, raw: f64, elapsed: f64) -> bool {
        self.late_by.is_some_and(|lag| {
            // After a long pause raw itself may already use the late
            // origin. Compare both alternatives to the device position.
            let near = |p: f64| raw >= p - 0.35 && raw <= p + elapsed + 0.35;
            near(self.position) || near(self.position - lag)
        })
    }

    fn frozen(&self) -> bool {
        self.paused && (self.resuming.is_none() || self.late_by.is_some())
    }

    fn correction(&self, raw: f64) -> f64 {
        // Keep the last confirmed sample pending a fresh ASIO submission.
        // For ordinary resumptions still accept a forward transport tick.
        self.position - if self.frozen() { raw } else { raw.min(self.raw) }
    }

    fn hold(&mut self, request: Request, raw: f64, paused: bool, now: Instant) -> bool {
        if !request.same_source(self.request) || !raw.is_finite() || raw <= 0.0 {
            return false;
        }
        if paused {
            if !self.paused {
                // Project the last frame up to the button press, never
                // through a long pause or a seek performed while paused.
                let dt = now.saturating_duration_since(self.at).as_secs_f64();
                let switched = (raw - self.raw).abs() > dt + 0.14;
                if dt > 0.35 || (switched && !self.known_gapless_time(raw, dt)) {
                    return false;
                }
                if !switched {
                    self.position += (raw - self.raw).clamp(0.0, dt);
                }
                self.paused = true;
                self.raw = raw;
            }
            // Another pause can arrive before the previous re-open produced
            // a single frame. Its next Play gets a new re-acquisition window.
            self.resuming = None;
            self.at = now;
            return (raw - self.raw).abs() < 0.15 || self.known_gapless_time(raw, 0.0);
        }
        if !self.paused {
            return false;
        }
        let start = *self.resuming.get_or_insert(now);
        let elapsed = now.saturating_duration_since(start);
        self.at = now;
        elapsed < POST_RESUME_RESYNC_WINDOW
            && ((raw - self.raw).abs() < elapsed.as_secs_f64() + 0.4
                || self.known_gapless_time(raw, elapsed.as_secs_f64()))
    }
}

struct Calibrated {
    cursor: LyricCursor,
    position: f64,
    late_by: Option<f64>,
}

#[derive(Default)]
pub(crate) struct LyricOutputClock {
    pub(crate) advance: f64,
    latency: Option<f64>,
    last: Option<Projection>,
    // A verified device run supersedes a scrub preview even when both
    // samples came from the same transport command.
    pub(crate) bound_run: Option<(u32, u64, u64)>,
    bound_track: Option<String>,
    logged: Option<(Instant, bool)>,
}

impl LyricOutputClock {
    pub(crate) fn holding(&self) -> bool {
        self.last.is_some_and(|last| last.frozen())
    }

    fn read(ui: &SmtcState, now: Instant) -> Result<Option<(Request, Option<Calibrated>)>, (Option<Request>, PendingCursor)> {
        // Never hold the shared snapshot while looking up an output.
        let (r, playing, resync, boundary, late_by) = {
            let state = SHARED.try_read().map_err(|_| (None, PendingCursor::Busy))?;
            let Some(r) = state.lyric_request(ui) else { return Ok(None) };
            let playing = ui.status == "Playing" && state.status == "Playing"
                && state.desired_playing && state.optimistic_pause_until.is_none()
                && !state.awaiting_audio_onset && state.anchor_instant.is_some();
            (r, playing, state.post_resume_resync_until.is_some_and(|until| now < until),
                state.lyric_boundary(r.pid, r.item, now), state.gapless_delay_ms())
        };
        if !playing {
            return Ok(Some((r, None)));
        }
        let cursor = crate::am_exclusive::lyric_cursor(
            r.pid, r.item, r.seek.map(|s| s.epoch), boundary, now,
        ).map_err(|pending| (Some(r), pending))?;
        let sample = cursor.filter(|c| !resync || c.carried.is_some()).and_then(|c| {
            let lag = late_by.filter(|_| boundary.is_some() && c.packet == 0)
                .map(|ms| ms as f64 / 1000.0);
            r.position(c, ui.position_sec, ui.duration_sec, now)
                .map(|position| Calibrated { cursor: c, position, late_by: lag })
        });
        Ok(Some((r, sample)))
    }

    pub(crate) fn update(&mut self, ui: &SmtcState, enabled: bool, offset: f64) -> Option<f64> {
        let now = Instant::now();
        let raw = ui.position_sec;
        let pid = ui.agent_pid.filter(|_| enabled && ui.active &&
            matches!(ui.status.as_str(), "Playing" | "Paused"));
        if let Some(pid) = pid {
            match Self::read(ui, now) {
                Ok(Some((request, Some(Calibrated { cursor: c, position: pos, mut late_by })))) => {
                    let delay = c.latency as f64 / f64::from(c.rate);
                    if c.packet == 0 && c.carried.is_some() && request.seek.is_none() {
                        // A proven continuation can outlive its old endpoint
                        // and the transport's original gapless boundary.
                        late_by = late_by.or_else(|| self.last
                            .filter(|p| request.same_source(p.request))
                            .and_then(|p| p.late_by));
                    }
                    self.advance = pos - raw;
                    self.latency = Some(delay);
                    self.last = Some(Projection {
                        request, at: now, raw, position: pos, late_by, paused: false, resuming: None,
                    });
                    let binding = (pid, request.item, c.run);
                    let first = self.bound_run.replace(binding) != Some(binding);
                    if first {
                        self.bound_track.clone_from(&ui.adam_id);
                    }
                    if first
                        || self.logged.is_some_and(|(t, repeat)| {
                            now.duration_since(t) >= Duration::from_secs(if repeat { 30 } else { 3 })
                        })
                    {
                        self.logged = Some((now, !first));
                        let kind = if c.carried.is_some() { "continuation" }
                            else if c.packet == 0 { "gapless" }
                            else if c.trim.is_some() || c.prefix != 0 { "seek" } else { "start" };
                        let trim = c.trim.map_or_else(String::new, |frames| format!(" trim={frames}"));
                        crate::logger::info("lyrics-clock", &format!(
                            "cursor run={} kind={} raw_ms={:.3} calibrated_ms={:.3} anchor_ms={:.3} prefix={} prefill={} packet={} rate={} latency={} offset_ms={:.3} estimated_depth={} carried={}{trim} origin_wait_ms={}",
                            c.run, kind, raw * 1000.0, (pos - delay + offset).max(0.0) * 1000.0,
                            (pos - now.duration_since(c.zero).as_secs_f64()) * 1000.0,
                            c.prefix, c.prefill, c.packet, c.rate, c.latency, offset * 1000.0,
                            u8::from(c.trim.is_none() && c.prefill == 0 && c.prefix != 0), c.carried.unwrap_or_default(),
                            c.zero.saturating_duration_since(request.seek.map_or(request.start, |s| s.confirmed)).as_millis(),
                        ));
                    }
                    return self.latency;
                }
                Ok(Some((request, None))) => {
                    if let Some(last) = self.last.as_mut() {
                        if last.hold(request, raw, ui.status == "Paused", now) {
                            self.advance = last.correction(raw);
                            return self.latency;
                        }
                    }
                }
                Err((Some(request), PendingCursor::ConfirmingSeek(previous))) => {
                    if self.hold_wait(request, previous, raw, now) {
                        return self.latency;
                    }
                }
                Err((identity, PendingCursor::Busy)) => {
                    if self.hold_busy(identity, pid, ui, now) {
                        return self.latency;
                    }
                }
                _ => {}
            }
        }
        self.last = None;
        self.latency = None;
        self.advance = 0.0;
        // A renderer that saw fallback time must accept the next confirmed
        // sample even if the driver is still on the same run. The pause and
        // contention holds above deliberately keep the existing binding.
        self.bound_run = None;
        self.bound_track = None;
        pid.filter(|_| ui.status == "Playing").and_then(super::gapless_lyrics_delay_sec)
    }

    fn hold_wait(&mut self, request: Request, previous: u64, raw: f64, now: Instant) -> bool {
        let Some(last) = self.last else { return false };
        if self.bound_run != Some((request.pid, request.item, previous))
            || request.seek.is_none() || !request.same_source(last.request) || last.paused
            || !raw.is_finite() || (raw - last.raw).abs() > 0.6
            || now.saturating_duration_since(last.at) > Duration::from_millis(500) {
            return false;
        }
        // Keep the last trusted position until the second media heartbeat.
        // Do not renew the deadline or count the wait as music.
        self.advance = last.position - raw;
        true
    }

    fn hold_busy(&mut self, identity: Option<Request>, pid: u32, ui: &SmtcState, now: Instant) -> bool {
        let Some(prev) = self.last.as_mut() else { return false };
        let raw = ui.position_sec;
        if pid != prev.request.pid || !raw.is_finite()
            || identity.is_some_and(|r| !prev.request.same_source(r))
            || (identity.is_none() && self.bound_track != ui.adam_id)
        {
            return false;
        }
        if prev.paused && (identity.is_some() || self.bound_track.is_some()) {
            if !prev.hold(prev.request, raw, ui.status == "Paused", now) {
                return false;
            }
            self.advance = prev.correction(raw);
            return true;
        }
        (raw - prev.raw).abs() < 0.075 && now.duration_since(prev.at) <= Duration::from_millis(60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(zero: Instant, rate: u32, prefix: u64) -> LyricCursor {
        LyricCursor {
            run: 5,
            zero,
            rate,
            latency: u64::from(rate) / 80,
            prefix,
            packet: 4096,
            prefill: u64::from(rate) * 3 / 2,
            trim: None,
            carried: None,
        }
    }

    #[test]
    fn lyric_cursor_sq4_rounds_the_decoder_origin_before_adding_the_exact_prefix() {
        let c = LyricCursor {
            prefill: 0,
            ..stream(Instant::now(), 176400, 0)
        };
        // Packet indices recovered independently from the outgoing EOF
        // counters. The second seek discarded 200 ms before commit.
        for (target, trim, prefix, index) in [
            (323.923083, 78656, 0, 13931),
            (231.462892, 87142, 35280, 9947),
            (268.176011, 9736, 0, 11547),
            (221.936248, 57330, 0, 9544),
            (209.865473, 621, 0, 9038),
            (0.000000, 0, 0, 0),
            (0.002000, 354, 10, 0),
        ] {
            let measured = LyricCursor { trim: Some(trim), prefix, ..c };
            assert_eq!(seek_frame(measured, target), Some(index * 4096 + prefix));
        }
        assert_eq!(seek_frame(c, 323.923083), None);
        let measured = LyricCursor { trim: Some(78656), ..c };
        for target in [0.0, -1.0, f64::INFINITY, f64::NAN] {
            assert_eq!(seek_frame(measured, target), None);
        }
        assert_eq!(seek_frame(LyricCursor { prefill: 264600, ..measured }, 323.923083), None);
    }

    #[test]
    fn lyric_cursor_sq4_uses_the_command_despite_a_late_apple_clock_and_keeps_latency_separate() {
        let t = Instant::now();
        let mut s = SharedSnapshot::default();
        s.connected = true;
        s.active = true;
        s.agent_pid = Some(7);
        s.pqi_id = Some(9);
        s.track_started_at = Some(t);
        s.status = "Playing".into();
        s.desired_playing = true;
        s.anchor_instant = Some(t);
        let target = 323.923083;
        let id = s.queue_manual_seek(target, t).unwrap();
        assert!(s.begin_manual_seek(id, t, Duration::ZERO));
        assert!(!s.reject_stale_seek_time(target + 0.009, t));
        s.finish_manual_seek(id, true, t);
        s.bind_lyric_seek(id, 41, t);
        let request = Request {
            pid: 7, item: 9, client: s.client_id, command: s.cmd_epoch, start: t,
            seek: s.current_lyric_seek(),
        };
        let zero = t + Duration::from_millis(840);
        let now = zero + Duration::from_millis(750);
        let c = LyricCursor {
            prefill: 0,
            // A small measurement error plus the 9 ms echo error would
            // select the next packet if the echo were used as the target.
            trim: Some(77856),
            ..stream(zero, 176400, 0)
        };
        let raw = target + 0.596;
        let expected = 13931.0 * 4096.0 / 176400.0 + 0.75;
        let position = request.position(c, raw, 359.0, now).unwrap();
        assert!((position - expected).abs() < 1e-8);
        let delay = c.latency as f64 / f64::from(c.rate);
        assert!((position - delay - (expected - 0.0125)).abs() < 1e-8);
        assert!(Request { seek: None, ..request }.position(c, raw, 359.0, now).is_none());
        assert!(request.position(c, 30.0, 359.0, now).is_none());
        assert!(request.position(c, raw, 320.0, now).is_none());
        let late = LyricCursor { zero: t + Duration::from_secs(3), ..c };
        assert!(request.position(late, raw, 359.0, late.zero).is_none());
        // The broker's virtual zero already includes 10 s of prior output.
        let resumed = LyricCursor {
            zero: zero + Duration::from_secs(600),
            carried: Some(1764000),
            ..c
        };
        let after = now + Duration::from_secs(610);
        let pos = request.position(resumed, raw + 10.0, 359.0, after).unwrap();
        assert!((pos - expected - 10.0).abs() < 1e-8);
        // Between the first and second post-wait stamps, never expose the
        // older transport clock or silently renew the grace period.
        let mut clock = LyricOutputClock {
            last: Some(Projection { request, at: after, raw: raw + 10.0,
                position: pos, late_by: None, paused: false, resuming: None }),
            bound_run: Some((7, 9, 5)), latency: Some(delay), ..Default::default()
        };
        let next = after + Duration::from_millis(128);
        let reported = raw + 10.13;
        assert!(clock.hold_wait(request, 5, reported, next));
        assert_eq!(reported + clock.advance, pos);
        assert_eq!(clock.bound_run, Some((7, 9, 5)));
        assert!(!clock.hold_wait(request, 6, reported, next));
        assert!(!clock.hold_wait(Request { item: 8, ..request }, 5, reported, next));
        assert!(!clock.hold_wait(request, 5, reported, after + Duration::from_millis(501)));
    }

    #[test]
    fn lyric_cursor_tail_replay_is_bounded_by_one_packet_plus_duration_rounding() {
        let now = Instant::now();
        // Anonymized target, source rate, discarded frames and first source
        // frame inferred independently from duration minus the remaining tail.
        for (target, rate, prefix, actual) in [
            (65.479591, 44100, 66150, 2949734.3969),
            (169.002909, 44100, 66150, 7516788.4795),
            (231.069611, 48000, 91200, 11162672.048),
            (199.060997, 44100, 57330, 8844491.3882),
            (251.380751, 48000, 72000, 12130603.376),
        ] {
            let c = stream(now, rate, prefix);
            let predicted = first_frame(c, target).unwrap() as f64;
            assert!((predicted - actual).abs() < f64::from(c.packet) + 24.0);
            assert!(predicted <= target * f64::from(rate) + c.prefill as f64 + 0.5);
        }
        assert_eq!(
            first_frame(stream(now, 44100, 66150), 65.479591),
            Some(2949734)
        );
    }

    #[test]
    fn lyric_cursor_replays_whole_block_tails_with_or_without_cold_measurement() {
        let now = Instant::now();
        for (target, rate, prefix, tail_origin) in [
            (238.754753, 44100, 83790, 10590045.0),
            (308.901697, 44100, 74970, 13681897.0),
            (224.382705, 44100, 66150, 9957990.0),
            (238.384020, 44100, 66150, 10572376.0),
            (231.069611, 48000, 91200, 11162672.0),
            (251.380751, 48000, 72000, 12130603.0),
            (311.125302, 44100, 74970, 13780201.0),
            (65.479591, 44100, 66150, 2949734.0),
            (169.002909, 44100, 66150, 7516788.0),
            (278.182317, 44100, 66150, 12329589.0),
            (253.883901, 44100, 66150, 11256437.0),
            (169.617005, 44100, 66150, 7541350.0),
            (224.893273, 44100, 66150, 9982552.0),
        ] {
            let measured = stream(now, rate, prefix);
            for c in [measured, LyricCursor { prefill: 0, ..measured }] {
                let predicted = seek_frame(c, target).unwrap() as f64;
                assert!((predicted - tail_origin).abs() <= f64::from(c.packet) / 2.0 + 24.0);
            }
        }
        let c = LyricCursor {
            prefill: 0,
            ..stream(now, 48000, 72000)
        };
        for prefix in [0, 52800, 53248, 62400, 71999, 72001, 100800, u64::MAX] {
            assert_eq!(seek_frame(LyricCursor { prefix, ..c }, 50.0), None);
        }
        assert_eq!(seek_frame(c, f64::NAN), None);
        assert_eq!(
            seek_frame(
                LyricCursor {
                    rate: 96000,
                    prefix: 144000,
                    ..c
                },
                50.0
            ),
            None
        );
        assert_eq!(seek_frame(LyricCursor { packet: 2048, ..c }, 50.0), None);
        assert_eq!(seek_frame(LyricCursor { prefill: 7872, ..c }, 50.0), None);
        let measured = LyricCursor { prefill: 62400, ..stream(now, 48000, 72000) };
        assert_eq!(seek_frame(measured, 50.0), first_frame(measured, 50.0));
    }

    #[test]
    fn lyric_cursor_rejects_missing_or_inconsistent_source_data() {
        let mut c = stream(Instant::now(), 48000, 72000);
        for target in [f64::INFINITY, f64::NAN, -1.0, 0.0, 0.2] {
            assert_eq!(first_frame(c, target), None);
        }
        for prefix in [0, 1, 120000, u64::MAX] {
            assert_eq!(first_frame(LyricCursor { prefix, ..c }, 50.0), None);
        }
        for packet in [0, 1, 255, 4410, 65536] {
            assert_eq!(first_frame(LyricCursor { packet, ..c }, 50.0), None);
        }
        c.prefill = 0;
        assert_eq!(first_frame(c, 50.0), None);
    }

    #[test]
    fn lyric_cursor_pause_replay_matches_the_measured_tail_without_counting_idle_time() {
        let start = Instant::now();
        let request = Request { pid: 7, item: 9, client: 3, command: 1, start, seek: None };
        let resume = start + Duration::from_secs(861);
        let now = resume + Duration::from_secs(8);
        let carried = 943711 + 1247030;
        let mut cursor = stream(resume - Duration::from_secs_f64(carried as f64 / 44100.), 44100, 0);
        let raw = 56.54;
        let duration = 239.229004;
        assert_eq!(request.position(cursor, raw, duration, now), None);
        cursor.carried = Some(carried);
        let pos = request.position(cursor, raw, duration, now).unwrap();
        // 8,358,164 frames played from this endpoint to the real next-track boundary.
        let reference = duration - 8358164. / 44100. + 8.;
        assert!((pos - reference).abs() < 0.026);
        assert!(pos > raw + 1.);
        assert!(request.position(cursor, 5.0, duration, now).is_none());
        assert!(request.position(cursor, raw, 42., now).is_none());
        assert!(request.position(cursor, raw, duration, start).is_none());
    }

    #[test]
    fn lyric_cursor_fallback_needs_a_fresh_sync_even_for_the_same_run() {
        let mut clock = LyricOutputClock {
            bound_run: Some((7, 9, 5)),
            advance: 1.25,
            latency: Some(0.0125),
            ..Default::default()
        };
        // A frame has fallen back to the transport. Reacquiring run 5
        // must reset the renderer even though its numeric id didn't change.
        assert_eq!(clock.update(&SmtcState::default(), true, 0.0), None);
        assert_eq!(clock.advance, 0.0);
        assert_eq!(clock.latency, None);
        assert_eq!(clock.bound_run, None);
    }

    #[test]
    fn lyric_cursor_pause_holds_only_the_current_track_and_releases_on_a_new_command() {
        let start = Instant::now();
        let request = Request { pid: 7, item: 9, client: 3, command: 1, start, seek: None };
        let mut projection = Projection {
            request, at: start, raw: 20.7, position: 21.025, late_by: None, paused: false, resuming: None,
        };
        let pause = start + Duration::from_millis(25);
        let resume = pause + Duration::from_secs(765);
        assert!(projection.hold(request, 20.65, true, pause));
        assert!(projection.hold(request, 20.65, true, resume));
        assert_eq!(projection.position, 21.025);
        for other in [
            Request { pid: 8, ..request },
            Request { client: 4, ..request },
            Request { item: 10, ..request },
            Request { command: 2, ..request },
            Request { start: pause, ..request },
        ] {
            assert!(!projection.hold(other, 20.65, true, resume));
        }
        assert!(!projection.hold(request, 83., true, resume));
        assert!(projection.hold(request, 20.66, false, resume));
        assert!(!projection.hold(request, 21., false, resume + POST_RESUME_RESYNC_WINDOW));
    }

    #[test]
    fn lyric_cursor_gapless_pause_rejects_the_previous_apple_origin_until_new_output() {
        let start = Instant::now();
        let request = Request { pid: 7, item: 9, client: 3, command: 1, start, seek: None };
        let mut p = Projection {
            request, at: start, raw: 24.017, position: 24.019, late_by: Some(1.103),
            paused: false, resuming: None,
        };
        let resume = start + Duration::from_secs(12);
        assert!(p.hold(request, 24.017, true, start));
        assert!(p.hold(request, 22.914, true, resume));
        for (ms, raw) in [(0, 23.104), (100, 24.100), (350, 23.375)] {
            assert!(p.hold(request, raw, false, resume + Duration::from_millis(ms)));
            assert!(p.frozen());
            assert!((raw + p.correction(raw) - 24.019).abs() < 0.000001);
        }
        assert!(!p.hold(request, 19., false, resume + Duration::from_millis(400)));
        assert!(!p.hold(Request { command: 2, ..request }, 23.104, false, resume));
        assert!(!p.hold(request, 23.104, false, resume + POST_RESUME_RESYNC_WINDOW));
        p.late_by = None;
        assert!(!p.hold(request, 23.104, false, resume));
        assert!(p.hold(request, 23.94, false, resume));
        assert!(!p.frozen());
        assert!((23.94 + p.correction(23.94) - 24.019).abs() < 0.000001);
        assert!((24.517 + p.correction(24.517) - 24.519).abs() < 0.000001);
    }

    #[test]
    fn lyric_cursor_repeated_gapless_resume_holds_across_contention_and_reopen() {
        let t = Instant::now();
        let r = Request { pid: 7, item: 9, client: 3, command: 1, start: t, seek: None };
        let mut ui = SmtcState::default();
        ui.adam_id = Some("9".into());
        ui.status = "Playing".into();
        ui.position_sec = 16.586;
        let mut clock = LyricOutputClock {
            bound_track: ui.adam_id.clone(),
            last: Some(Projection {
                request: r, at: t, raw: 17.585, position: 17.585, late_by: Some(1.103),
                paused: true, resuming: None,
            }),
            ..Default::default()
        };
        assert!(clock.hold_busy(None, 7, &ui, t));
        assert!((ui.position_sec + clock.advance - 17.585).abs() < 1e-6);
        assert!(clock.holding());
        ui.status = "Paused".into();
        assert!(clock.hold_busy(Some(r), 7, &ui, t + Duration::from_millis(100)));
        assert!(clock.last.unwrap().resuming.is_none());
        ui.status = "Playing".into();
        let next = t + Duration::from_secs(5);
        assert!(clock.hold_busy(Some(r), 7, &ui, next));
        assert!(!clock.hold_busy(Some(Request { command: 2, ..r }), 7, &ui, next));
        assert!(!clock.hold_busy(None, 8, &ui, next));
        ui.adam_id = Some("10".into());
        assert!(!clock.hold_busy(None, 7, &ui, next));
        // Re-opened stream. Apple now reports from the late origin first.
        let p = clock.last.as_mut().unwrap();
        p.raw = 16.586;
        assert!(p.hold(r, 17.585, false, next));
        assert_eq!(p.correction(17.585), 0.);
        let zero = t + Duration::from_secs(15);
        let mut c = stream(zero, 176400, 0);
        c.packet = 0;
        let at = zero + Duration::from_secs(18);
        assert_eq!(r.position(c, 18., 258., at), Some(18.));
        c.packet = 4096;
        c.prefill = 0;
        assert_eq!(r.position(c, 18., 258., at), None);
    }

    #[test]
    fn lyric_cursor_verified_cold_start_excludes_network_wait_but_never_accepts_old_output() {
        let start = Instant::now();
        let zero = start + Duration::from_millis(15214);
        let now = zero + Duration::from_millis(488);
        let r = Request { pid: 1, item: 2, client: 3, command: 4, start, seek: None };
        let c = stream(zero, 176400, 0);
        assert_eq!(r.position(c, 0.24, 358.807, now), Some(0.488));
        assert_eq!(r.position(c, 5., 358.807, now), None);
        assert_eq!(r.position(LyricCursor { prefill: 0, ..c }, 0.24, 358.807, now), None);
        let stale = Request { start: zero + Duration::from_secs(13), ..r };
        assert_eq!(stale.position(c, 13., 358.807, stale.start), None);
    }

    #[test]
    fn lyric_cursor_cold_start_uses_only_output_elapsed_without_prefill_or_offsets() {
        let start = Instant::now();
        let c = stream(start, 44100, 0);
        let r = Request {
            pid: 7,
            item: 5,
            client: 1,
            command: 1,
            start,
            seek: None,
        };
        let now = start + Duration::from_secs_f64(12.327);
        assert_eq!(r.position(c, 11.868, 234.373, now), Some(12.327));
        assert_eq!(r.position(c, 11.868, 234.373, start), None);
        assert_eq!(r.position(c, 54.0, 234.373, now), None);
        assert_eq!(r.position(c, f64::NAN, 234.373, now), None);
        assert_eq!(r.position(c, 0.0, 234.373, now), None);
    }
}
