//! A continuing exclusive stream has no new WASAPI meter onset. Remember the
//! successor notification only as a freshness check. The audio queue's proven
//! boundary is the origin, even when Apple announces the new item late.
use super::*;

mod resume;
pub(super) use resume::PausedOutput;

fn callback_lag(boundary: Instant, at: Instant, position: f64) -> f64 {
    at.saturating_duration_since(boundary).as_secs_f64() - (position + 0.018)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ClockSource {
    AwaitingProof,
    ContinuousOutput {
        boundary: Instant,
        verified: Instant,
        late_by: Option<f64>,
        last_late: Option<(Instant, f64)>,
        aligned: Option<(Instant, f64)>,
        anchored_to_output: bool,
    },
    Agent,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct GaplessStart {
    pid: u32,
    previous: u64,
    next: u64,
    cmd: u64,
    output: u64,
    detected: Instant,
    playing: Option<Instant>,
    source: ClockSource,
}

impl SharedSnapshot {
    fn uninterrupted(&self) -> bool {
        self.connected
            && self.active
            && !self.cmd_in_flight
            && !self.pending_play_tracks
            && self.transition_from_pqi.is_none()
            && self.seeking_in_flight == 0
            && self.optimistic_seek_target.is_none()
            && self.pending_reload_seek.is_none()
            && self.optimistic_pause_until.is_none()
            && self.post_resume_resync_until.is_none()
            && !self.scrubber_indeterminate
    }

    fn gapless_candidate(
        &self,
        next: u64,
        placeholder: bool,
        now: Instant,
        output_epoch: impl FnOnce(u32, u64, Instant) -> Option<(u64, Option<Instant>)>,
    ) -> Option<GaplessStart> {
        let previous = self.pqi_id?;
        let pid = self.agent_pid?;
        let started = self.track_started_at?;
        if next == 0
            || previous == 0
            || previous == next
            || placeholder
            || !self.uninterrupted()
            || self.status != "Playing"
            || !self.desired_playing
            || self.awaiting_audio_onset
            || self.anchor_instant.is_none()
            || self.pending_expectation.is_some()
            || !self.duration_sec.is_finite()
            || self.duration_sec <= AUDIO_ONSET_FALLBACK_TIMEOUT.as_secs_f64()
            || now.saturating_duration_since(started) < AUDIO_ONSET_FALLBACK_TIMEOUT
            || self.duration_sec - self.current_position_sec()
                > AUDIO_ONSET_FALLBACK_TIMEOUT.as_secs_f64()
        {
            return None;
        }
        // The output lookup is try-lock only. A busy owner falls back to the
        // ordinary cold-start path, as does any non-exclusive playback.
        let (output, _) = output_epoch(pid, previous, started).filter(|&(v, _)| v != 0)?;
        Some(GaplessStart {
            pid,
            previous,
            next,
            cmd: self.cmd_epoch,
            output,
            detected: now,
            playing: None,
            source: ClockSource::AwaitingProof,
        })
    }

    pub(super) fn observe_gapless_change(&mut self, next: u64, placeholder: bool, now: Instant) {
        self.paused_output = None;
        self.gapless = self.gapless_candidate(
            next,
            placeholder,
            now,
            crate::am_exclusive::gapless_output_epoch,
        );
    }

    fn same_transition(&self, g: GaplessStart, now: Instant) -> bool {
        self.agent_pid == Some(g.pid)
            && self.pqi_id == Some(g.next)
            && self.cmd_epoch == g.cmd
            && self.uninterrupted()
            && (matches!(g.source, ClockSource::ContinuousOutput { .. })
                || now.saturating_duration_since(g.detected) < AUDIO_ONSET_FALLBACK_TIMEOUT)
    }

    pub(super) fn lyric_boundary(&self, pid: u32, item: u64, now: Instant) -> Option<(u64, Instant)> {
        let g = self.gapless?;
        let ClockSource::ContinuousOutput { boundary, .. } = g.source else { return None };
        (g.pid == pid && g.next == item && self.same_transition(g, now))
            .then_some((g.output, boundary))
    }

    fn gapless_lyrics_output(&self, pid: u32) -> Option<(u64, u64)> {
        let g = self.gapless?;
        (g.pid == pid
            && self.status == "Playing"
            && self.desired_playing
            && matches!(
                g.source,
                ClockSource::ContinuousOutput {
                    anchored_to_output: true,
                    ..
                }
            )
            && self.same_transition(g, Instant::now()))
        .then_some((g.next, g.output))
    }

    pub(super) fn reject_gapless_outgoing(&self, item: u64, now: Instant) -> bool {
        self.gapless.is_some_and(|g| {
            g.previous == item
                && self.same_transition(g, now)
                && now.saturating_duration_since(g.detected) < OUTGOING_PQI_GUARD_MAX_AGE
        })
    }

    pub(super) fn observe_gapless_playback(&mut self, status: Option<&str>, now: Instant) {
        self.observe_gapless_playback_with(status, now, crate::am_exclusive::gapless_output_epoch);
    }

    fn observe_gapless_playback_with(
        &mut self,
        status: Option<&str>,
        now: Instant,
        output_epoch: impl FnOnce(u32, u64, Instant) -> Option<(u64, Option<Instant>)>,
    ) {
        let Some(mut g) = self.gapless else { return };
        if !self.same_transition(g, now) || matches!(status, Some("Paused" | "Stopped")) {
            self.gapless = None;
            return;
        }
        // Revalidate on control events only. A short lock collision cannot
        // undo an established origin. A changed epoch invalidates it at once.
        if let ClockSource::ContinuousOutput {
            boundary,
            ref mut verified,
            ..
        } = g.source
        {
            if let Some(playing) = g.playing {
                match output_epoch(g.pid, g.next, playing) {
                    Some((epoch, Some(at))) if epoch == g.output && at == boundary => {
                        *verified = now;
                    }
                    None if now.saturating_duration_since(*verified)
                        < AUDIO_ONSET_FALLBACK_TIMEOUT => {}
                    _ => {
                        self.gapless = None;
                        return;
                    }
                }
            }
        }
        // Queue polling can precede sound. Never use that poll as the origin.
        if status == Some("Playing") && self.desired_playing {
            g.playing.get_or_insert(now);
        }
        self.gapless = Some(g);
    }

    pub(super) fn awaiting_gapless_proof(&self, now: Instant) -> bool {
        self.gapless.is_some_and(|g| {
            g.source == ClockSource::AwaitingProof
                && self.status == "Playing"
                && self.desired_playing
                && self.same_transition(g, now)
                && g.playing.is_some_and(|start| {
                    now.checked_duration_since(start)
                        .is_some_and(|age| age < AUDIO_ONSET_FALLBACK_TIMEOUT)
                })
        })
    }

    /// A packet with a new queue item and an advancing currentTime need not
    /// include any transport controls. The caller passes only a sample accepted
    /// by the normal onset and seek guards, never a queue poll or elapsed time.
    pub(super) fn gapless_started_from_time(
        &mut self,
        accepted: Option<f64>,
        now: Instant,
    ) -> bool {
        let Some(g) = self.gapless else { return false };
        if g.source != ClockSource::AwaitingProof
            || g.playing.is_some()
            || !accepted.is_some_and(|t| t.is_finite() && t > AUDIO_ONSET_MIN_ADVANCE_SEC)
            || self.status != "Playing"
            || !self.desired_playing
            || self.awaiting_audio_onset
            || self.anchor_instant.is_none()
            || !self.same_transition(g, now)
        {
            return false;
        }
        self.gapless = Some(GaplessStart {
            playing: Some(now),
            ..g
        });
        true
    }

    pub(super) fn gapless_delay_ms(&self) -> Option<u64> {
        match self.gapless?.source {
            ClockSource::ContinuousOutput {
                late_by: Some(sec), ..
            } => Some((sec * 1000.0).round() as u64),
            _ => None,
        }
    }

    pub(super) fn gapless_event_time(&mut self, time: Option<f64>, now: Instant) -> Option<f64> {
        let Some(g) = self.gapless.as_mut() else {
            return time;
        };
        let t = time?;
        let elapsed = now.saturating_duration_since(g.detected);
        // An untagged time packet can contain the entire outgoing track.
        // Permit a genuine successor position when its title arrived late.
        if !t.is_finite()
            || (elapsed < OUTGOING_PQI_GUARD_MAX_AGE
                && t > elapsed.as_secs_f64() + AUDIO_ONSET_FALLBACK_TIMEOUT.as_secs_f64())
        {
            return None;
        }
        if t <= AUDIO_ONSET_MIN_ADVANCE_SEC {
            if let ClockSource::ContinuousOutput { aligned, .. } = &mut g.source {
                *aligned = None;
            }
            let already_advancing = self.pqi_id == Some(g.next)
                && !self.awaiting_audio_onset
                && self.anchor_instant.is_some();
            return (g.source == ClockSource::AwaitingProof && !already_advancing).then_some(t);
        }
        if let ClockSource::ContinuousOutput {
            boundary,
            late_by,
            last_late,
            aligned,
            ..
        } = &mut g.source
        {
            let lag = callback_lag(*boundary, now, t);
            // A duplicated nonzero callback must not manufacture a second
            // discontinuity. Bound the hold from the original observation.
            if last_late.is_some_and(|(at, value)| {
                value == t && now.saturating_duration_since(at) < AUDIO_ONSET_FALLBACK_TIMEOUT
            }) {
                *aligned = None;
                return None;
            }
            // Apple can keep ticking from a second, later zero. Feeding it to
            // the usual PLL would snap the clock backwards at >= 140 ms. Only
            // ignore samples which retain that measured delay.
            if lag >= 0.14
                && lag <= 2.0 * AUDIO_ONSET_FALLBACK_TIMEOUT.as_secs_f64()
                && late_by.is_none_or(|first| (lag - first).abs() <= 0.35)
            {
                late_by.get_or_insert(lag);
                *last_late = Some((now, t));
                *aligned = None;
                return None;
            }
            // A single accurate timestamp can be interleaved with callbacks
            // from the delayed origin. Pass it to the PLL immediately, but
            // require two independently advancing samples for a hand-off.
            if lag.abs() < 0.14 {
                let converged = aligned.is_some_and(|(at, previous)| {
                    let dt = now.saturating_duration_since(at).as_secs_f64();
                    let delta = t - previous;
                    dt >= AUDIO_ONSET_MIN_ADVANCE_SEC
                        && delta >= AUDIO_ONSET_MIN_ADVANCE_SEC
                        && (delta - dt).abs() < 0.14
                });
                if !converged {
                    if aligned.is_none_or(|(at, previous)| {
                        t < previous || now.saturating_duration_since(at).as_secs_f64() >= 0.14
                    }) {
                        *aligned = Some((now, t));
                    }
                    return Some(t);
                }
            }
            // A different, conflicting position still takes precedence.
            g.source = ClockSource::Agent;
        }
        Some(t)
    }

    fn promote_gapless(
        &mut self,
        g: GaplessStart,
        proof: (u64, Option<Instant>),
        now: Instant,
    ) -> bool {
        let (Some(playing), (epoch, Some(boundary))) = (g.playing, proof) else {
            return false;
        };
        if self.gapless != Some(g)
            || !self.awaiting_gapless_proof(now)
            || g.output != epoch
            || boundary > now
            || playing.saturating_duration_since(boundary) > AUDIO_ONSET_FALLBACK_TIMEOUT
        {
            return false;
        }
        // Progress may already have arrived before the queue evidence. Never
        // rewind an active, current clock or replace a valid seek.
        let running = !self.awaiting_audio_onset && self.anchor_instant.is_some();
        let lag =
            now.saturating_duration_since(boundary).as_secs_f64() - self.current_position_sec();
        if running && lag <= -0.14 {
            self.gapless = Some(GaplessStart {
                source: ClockSource::Agent,
                ..g
            });
            return false;
        }
        // If Apple was already aligned before proof arrived, keep its anchor
        // and acoustic calibration. Guard the next packets all the same.
        let anchored_to_output = !running || lag >= 0.14;
        self.gapless = Some(GaplessStart {
            source: ClockSource::ContinuousOutput {
                boundary,
                verified: now,
                late_by: None,
                last_late: None,
                aligned: None,
                anchored_to_output,
            },
            ..g
        });
        if !anchored_to_output {
            return false;
        }
        self.anchor_pos_sec = 0.0;
        self.anchor_instant = Some(boundary);
        self.awaiting_audio_onset = false;
        self.onset_playing_confirmed_at = None;
        true
    }
}

/// Only an anchor based on submitted frames needs this output's acoustic
/// delay. Release the snapshot lock before querying the matching output.
pub(crate) fn gapless_lyrics_delay_sec(pid: u32) -> Option<f64> {
    let (item, epoch) = SHARED.try_read().ok()?.gapless_lyrics_output(pid)?;
    crate::am_exclusive::gapless_latency(pid, item, epoch)
}

/// Called after transport notification and by the existing onset poll. The
/// proof read and state update never wait on either the agent or the broker.
pub(super) fn try_promote() -> bool {
    let Ok(state) = SHARED.try_read() else {
        return false;
    };
    if state.awaiting_output_resume(Instant::now()) {
        drop(state);
        return resume::try_restore();
    }
    let Some(g) = state.gapless else { return false };
    let Some(start) = g.playing else { return false };
    if !state.awaiting_gapless_proof(Instant::now()) {
        return false;
    }
    drop(state);
    let Some(proof) = crate::am_exclusive::gapless_output_epoch(g.pid, g.next, start) else {
        return false;
    };
    let now = Instant::now();
    let promoted = SHARED
        .try_write()
        .is_ok_and(|mut state| state.promote_gapless(g, proof, now));
    if promoted {
        AGENT_STATE_SEQ.fetch_add(1, Ordering::Release);
        crate::audio_viz::wake_registered_ui_window();
        if let Some(boundary) = proof.1 {
            let age_ms = now.saturating_duration_since(boundary).as_millis() as i64;
            let playing_lag_ms = age_ms - now.saturating_duration_since(start).as_millis() as i64;
            crate::logger::info(
                "audio-clock",
                &format!(
                    "gapless confirmed boundary_age_ms={age_ms} playing_lag_ms={playing_lag_ms}"
                ),
            );
        }
    }
    promoted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outgoing(at: Instant) -> SharedSnapshot {
        let mut s = SharedSnapshot::default();
        s.connected = true;
        s.active = true;
        s.desired_playing = true;
        s.status = "Playing".into();
        s.agent_pid = Some(31);
        s.pqi_id = Some(804);
        s.track_started_at = Some(at - Duration::from_secs(238));
        s.duration_sec = 239.0;
        s.anchor_pos_sec = 238.96;
        s.anchor_instant = Some(at);
        s
    }

    pub(super) fn successor(at: Instant) -> SharedSnapshot {
        let mut s = outgoing(at);
        s.gapless = s.gapless_candidate(805, false, at, |pid, item, _| {
            assert_eq!((pid, item), (31, 804));
            Some((9, None))
        });
        assert!(s.gapless.is_some());
        s.pqi_id = Some(805);
        s.track_started_at = Some(at);
        s.duration_sec = 344.826;
        s.anchor_pos_sec = 0.0;
        s.anchor_instant = None;
        s.awaiting_audio_onset = true;
        s
    }

    #[test]
    fn gapless_uses_only_the_proven_audio_boundary_when_confirmation_arrives_later() {
        // First new playing notification 02:30:23.167, repeats at .260 and
        // .408. The trace at 02:31:30.187 is 67.020 s past this boundary.
        let at = Instant::now() - Duration::from_millis(67_020);
        let mut s = successor(at);
        assert!(!s.promote_gapless(s.gapless.unwrap(), (9, Some(at)), at));
        for delay in [0, 93, 241] {
            s.observe_gapless_playback(Some("Playing"), at + Duration::from_millis(delay));
        }
        let g = s.gapless.unwrap();
        let confirmed = at + Duration::from_millis(241);
        assert!(!s.promote_gapless(g, (9, None), confirmed));
        assert!(!s.promote_gapless(
            g,
            (9, Some(confirmed + Duration::from_millis(1))),
            confirmed
        ));
        assert!(!s.promote_gapless(g, (9, Some(at - Duration::from_secs(3))), confirmed));
        assert!(!s.promote_gapless(g, (10, Some(at)), confirmed));
        assert!(s.promote_gapless(g, (9, Some(at)), confirmed));
        assert_eq!(s.anchor_instant, Some(at));
        assert_eq!(s.anchor_pos_sec, 0.0);
        assert!(!s.awaiting_audio_onset);
        assert!(s.current_position_sec() >= 67.020);
        assert_eq!(
            s.gapless_event_time(Some(0.0), at + Duration::from_millis(988)),
            None
        );
        assert!(!s.promote_gapless(g, (9, Some(at)), confirmed));
        assert_eq!(s.anchor_instant, Some(at));
    }

    #[test]
    fn gapless_lyrics_delay_requires_the_matching_live_submission_clock() {
        let at = Instant::now();
        let mut s = successor(at);
        s.observe_gapless_playback(Some("Playing"), at);
        assert_eq!(s.gapless_lyrics_output(31), None);
        assert!(s.promote_gapless(s.gapless.unwrap(), (9, Some(at)), at));
        assert_eq!(s.gapless_lyrics_output(31), Some((805, 9)));
        assert_eq!(s.gapless_lyrics_output(32), None);
        s.status = "Paused".into();
        assert_eq!(s.gapless_lyrics_output(31), None);
        s.status = "Playing".into();
        s.pqi_id = Some(807);
        assert_eq!(s.gapless_lyrics_output(31), None);
        s.pqi_id = Some(805);
        s.seeking_in_flight = 1;
        assert_eq!(s.gapless_lyrics_output(31), None);
        s.seeking_in_flight = 0;
        assert_eq!(
            s.gapless_event_time(Some(0.982), at + Duration::from_secs(1)),
            Some(0.982)
        );
        assert_eq!(s.gapless_lyrics_output(31), Some((805, 9)));
        assert_eq!(
            s.gapless_event_time(Some(1.982), at + Duration::from_secs(2)),
            Some(1.982)
        );
        assert_eq!(s.gapless_lyrics_output(31), None);
    }

    #[test]
    fn gapless_late_first_positive_packet_cannot_rewind_a_running_successor() {
        let at = Instant::now();
        let mut s = successor(at);
        s.observe_gapless_playback(Some("Playing"), at);
        assert_eq!(s.gapless_event_time(Some(0.000009), at), Some(0.000009));
        assert!(s.promote_gapless(s.gapless.unwrap(), (9, Some(at)), at));
        let at_ms = |ms| at + Duration::from_millis(ms);
        assert_eq!(s.gapless_event_time(Some(0.000002), at_ms(638)), None);
        assert_eq!(s.gapless_event_time(Some(0.173485), at_ms(1269)), None);
        assert_eq!(s.anchor_instant, Some(at));
        assert!(!s.awaiting_audio_onset);
        // The same nonzero callback can be delivered again much later.
        assert_eq!(s.gapless_event_time(Some(0.173485), at_ms(1700)), None);
        let mut repeated = s.clone();
        assert_eq!(repeated.gapless_event_time(Some(0.173485), at_ms(3100)), None);
        assert_eq!(repeated.gapless_event_time(Some(0.173485), at_ms(3500)), Some(0.173485));
        let mut catch_up = s.clone();
        assert_eq!(
            catch_up.gapless_event_time(Some(1.486), at_ms(1500)),
            Some(1.486)
        );
        // A second tick from the same late origin is still a second behind the
        // output. Accurate time and independent discontinuities take priority.
        assert_eq!(s.gapless_event_time(Some(0.804485), at_ms(1900)), None);
        assert_eq!(s.gapless_event_time(Some(0.0), at_ms(2000)), None);
        assert_eq!(s.gapless_event_time(Some(3.904485), at_ms(5000)), None);
        assert_eq!(s.gapless_event_time(Some(5.082), at_ms(5100)), Some(5.082));
    }

    #[test]
    fn gapless_audio_may_precede_the_new_playing_announcement() {
        // A late title notification is not a new media origin.
        let at = Instant::now();
        let mut s = successor(at);
        s.observe_gapless_playback(Some("Playing"), at);
        let boundary = at - Duration::from_millis(1111);
        assert!(s.promote_gapless(s.gapless.unwrap(), (9, Some(boundary)), at));
        assert_eq!(s.anchor_instant, Some(boundary));
        assert!(s.current_position_sec() >= 1.111);
        assert_eq!(s.gapless_event_time(Some(0.002090), at), None);
        assert_eq!(
            s.gapless_event_time(Some(0.31), at + Duration::from_millis(328)),
            None
        );
        assert_eq!(
            s.gapless_event_time(Some(1.493), at + Duration::from_millis(400)),
            Some(1.493)
        );
    }

    #[test]
    fn gapless_fast_poll_expires_without_further_playback_callbacks() {
        let at = Instant::now();
        let mut s = successor(at);
        assert!(!s.awaiting_gapless_proof(at));
        let first = at + Duration::from_millis(150);
        s.observe_gapless_playback(Some("Playing"), first);
        s.awaiting_audio_onset = false;
        s.anchor_instant = Some(first);
        assert!(s.awaiting_gapless_proof(first));
        assert!(s.awaiting_gapless_proof(at + Duration::from_millis(2199)));
        assert!(!s.awaiting_gapless_proof(at + Duration::from_millis(2200)));
        assert!(!s.awaiting_gapless_proof(at + Duration::from_secs(20)));
        let interruptions: &[fn(&mut SharedSnapshot)] = &[
            |s| s.status = "Paused".into(),
            |s| s.desired_playing = false,
            |s| s.active = false,
            |s| s.connected = false,
            |s| s.seeking_in_flight = 1,
            |s| s.cmd_epoch += 1,
            |s| s.pqi_id = Some(900),
        ];
        for interrupt in interruptions {
            let mut inactive = s.clone();
            interrupt(&mut inactive);
            assert!(!inactive.awaiting_gapless_proof(first));
        }
    }

    #[test]
    fn gapless_single_aligned_update_cannot_disarm_the_delayed_origin_guard() {
        let at = Instant::now();
        let ms = |t| at + Duration::from_millis(t);
        let mut s = successor(at);
        s.observe_gapless_playback(Some("Playing"), at);
        assert!(s.promote_gapless(s.gapless.unwrap(), (9, Some(at)), at));
        assert_eq!(s.gapless_event_time(Some(0.782), ms(800)), Some(0.782));
        let mut duplicate = s.clone();
        assert_eq!(
            duplicate.gapless_event_time(Some(0.782), ms(840)),
            Some(0.782)
        );
        assert_eq!(duplicate.gapless_event_time(Some(0.173485), ms(1269)), None);
        assert_eq!(s.gapless_event_time(Some(0.173485), ms(1269)), None);
        assert_eq!(s.gapless_event_time(Some(1.482), ms(1500)), Some(1.482));
        assert_eq!(s.gapless_event_time(Some(0.804485), ms(1900)), None);
        assert_eq!(s.gapless_event_time(Some(2.102), ms(2120)), Some(2.102));
        assert_eq!(s.gapless_lyrics_output(31), Some((805, 9)));
        assert_eq!(s.gapless_event_time(Some(2.732), ms(2750)), Some(2.732));
        assert_eq!(s.gapless.unwrap().source, ClockSource::Agent);
    }

    #[test]
    fn gapless_guard_keeps_an_aligned_preproof_anchor_and_releases_on_discontinuity() {
        let at = Instant::now();
        let ms = |t| at + Duration::from_millis(t);
        let mut s = successor(at);
        s.observe_gapless_playback(Some("Playing"), at);
        s.awaiting_audio_onset = false;
        s.anchor_pos_sec = 0.8;
        s.anchor_instant = Some(ms(800));
        assert!(!s.promote_gapless(s.gapless.unwrap(), (9, Some(at)), ms(800)));
        assert_eq!(s.anchor_instant, Some(ms(800)));
        assert_eq!(s.gapless_lyrics_output(31), None);
        assert_eq!(s.gapless_event_time(Some(0.173485), ms(1269)), None);
        let mut changed = s.clone();
        changed.observe_gapless_playback_with(None, ms(1300), |_, _, _| Some((10, Some(at))));
        assert!(changed.gapless.is_none());
        let mut seek = s.clone();
        seek.seeking_in_flight = 1;
        seek.observe_gapless_playback(None, ms(1300));
        assert!(seek.gapless.is_none());
        assert_eq!(seek.gapless_event_time(Some(137.5), ms(1300)), Some(137.5));
        assert_eq!(s.gapless_event_time(Some(1.8), ms(1300)), Some(1.8));
        assert_eq!(s.gapless.unwrap().source, ClockSource::Agent);
    }

    #[test]
    fn gapless_time_only_successor_notifies_once_and_later_proof_beats_delayed_time() {
        let at = Instant::now();
        let at_ms = |ms| at + Duration::from_millis(ms);
        let mut s = successor(at);
        s.observe_gapless_playback(None, at);
        assert!(!s.gapless_started_from_time(Some(0.0), at));
        assert!(!s.awaiting_gapless_proof(at));
        // A real sample can be the first playback evidence for this queue
        // item even while the previous item was already advancing.
        let first = at_ms(1269);
        let sample = s.gapless_event_time(Some(0.173485), first);
        s.awaiting_audio_onset = false;
        s.anchor_pos_sec = sample.unwrap() + 0.018;
        s.anchor_instant = Some(first);
        assert!(s.gapless_started_from_time(sample, first));
        assert!(s.awaiting_gapless_proof(first));
        let pending = s.gapless.unwrap();
        assert_eq!(pending.playing, Some(first));
        assert!(!s.promote_gapless(pending, (9, None), first));
        assert_eq!(s.gapless_event_time(Some(0.0), at_ms(1450)), None);
        assert!(!s.gapless_started_from_time(Some(0.51), at_ms(1600)));
        assert_eq!(s.gapless.unwrap().playing, Some(first));
        assert!(s.awaiting_gapless_proof(at_ms(1600)));
        assert!(s.promote_gapless(pending, (9, Some(at)), at_ms(1600)));
        assert_eq!(s.anchor_instant, Some(at));
        assert!(!s.awaiting_gapless_proof(at_ms(1600)));
        assert_eq!(s.gapless_event_time(Some(0.804485), at_ms(1900)), None);
        assert_eq!(s.gapless_delay_ms(), Some(1078));
    }

    #[test]
    fn gapless_time_only_requires_confirmed_progress_and_preserves_first_playing() {
        let at = Instant::now();
        let mut s = successor(at);
        assert!(!s.gapless_started_from_time(Some(0.12), at));
        s.awaiting_audio_onset = false;
        s.anchor_instant = Some(at);
        for value in [
            None,
            Some(0.000002),
            Some(0.02),
            Some(f64::NAN),
            Some(f64::INFINITY),
        ] {
            assert!(!s.gapless_started_from_time(value, at));
        }
        let interruptions: &[fn(&mut SharedSnapshot)] = &[
            |s| s.status = "Paused".into(),
            |s| s.desired_playing = false,
            |s| s.scrubber_indeterminate = true,
            |s| s.seeking_in_flight = 1,
            |s| s.pqi_id = Some(804),
            |s| s.cmd_epoch += 1,
            |s| s.anchor_instant = None,
        ];
        for interrupt in interruptions {
            let mut inactive = s.clone();
            interrupt(&mut inactive);
            assert!(!inactive.gapless_started_from_time(Some(0.12), at));
        }
        assert!(!s.gapless_started_from_time(Some(0.12), at + AUDIO_ONSET_FALLBACK_TIMEOUT));
        assert!(!s.awaiting_gapless_proof(at));
        let first = at + Duration::from_millis(42);
        s.observe_gapless_playback(Some("Playing"), first);
        assert!(!s.gapless_started_from_time(Some(0.12), at + Duration::from_millis(120)));
        assert_eq!(s.gapless.unwrap().playing, Some(first));
    }

    #[test]
    fn gapless_queue_poll_is_not_an_onset_and_real_progress_takes_priority() {
        let at = Instant::now();
        let mut s = successor(at);
        let first = at + Duration::from_millis(120);
        s.observe_gapless_playback(None, at);
        assert!(!s.awaiting_gapless_proof(at));
        assert!(!s.promote_gapless(s.gapless.unwrap(), (9, Some(at)), at));
        s.observe_gapless_playback(Some("Playing"), first);
        assert!(s.awaiting_gapless_proof(first));
        let pending = s.gapless.unwrap();
        assert_eq!(pending.playing, Some(first));
        assert!(s.reject_gapless_outgoing(804, first));
        assert!(!s.reject_gapless_outgoing(805, first));
        assert_eq!(s.gapless_event_time(Some(238.99), first), None);
        assert_eq!(s.gapless_event_time(Some(0.105), first), Some(0.105));
        s.awaiting_audio_onset = false;
        s.anchor_instant = Some(first);
        s.anchor_pos_sec = 0.123;
        assert!(!s.promote_gapless(pending, (9, Some(at)), first));
        assert!(!s.awaiting_gapless_proof(first));
        assert!(!s.promote_gapless(s.gapless.unwrap(), (9, Some(at)), first));
        assert_eq!(s.anchor_instant, Some(first));
        assert_eq!(s.anchor_pos_sec, 0.123);
        assert_eq!(
            s.gapless_event_time(Some(0.206), first + Duration::from_millis(100)),
            Some(0.206)
        );
        assert!(!s.reject_gapless_outgoing(804, at + AUDIO_ONSET_FALLBACK_TIMEOUT));
    }

    #[test]
    fn gapless_rejects_cold_start_manual_changes_and_unconfirmed_outputs() {
        let at = Instant::now();
        let s = outgoing(at);
        assert!(s
            .gapless_candidate(805, false, at, |_, _, _| None)
            .is_none());
        assert!(s
            .gapless_candidate(805, true, at, |_, _, _| Some((9, None)))
            .is_none());
        assert!(s
            .gapless_candidate(804, false, at, |_, _, _| Some((9, None)))
            .is_none());
        let interruptions: &[fn(&mut SharedSnapshot)] = &[
            |s| s.connected = false,
            |s| s.status = "Paused".into(),
            |s| s.desired_playing = false,
            |s| s.pending_play_tracks = true,
            |s| s.cmd_in_flight = true,
            |s| s.transition_from_pqi = Some(804),
            |s| s.seeking_in_flight = 1,
            |s| s.pending_reload_seek = Some(12.0),
            |s| s.scrubber_indeterminate = true,
            |s| s.optimistic_seek_target = Some((0.0, Instant::now())),
        ];
        for interrupt in interruptions {
            let mut old = outgoing(at);
            interrupt(&mut old);
            assert!(old
                .gapless_candidate(805, false, at, |_, _, _| Some((9, None)))
                .is_none());
            let mut next = successor(at);
            next.observe_gapless_playback(Some("Playing"), at);
            let proof = next.gapless.unwrap();
            interrupt(&mut next);
            assert!(!next.promote_gapless(proof, (9, Some(at)), at));
        }
        let mut cold = outgoing(at);
        cold.awaiting_audio_onset = true;
        assert!(cold
            .gapless_candidate(805, false, at, |_, _, _| Some((9, None)))
            .is_none());
        let mut middle = outgoing(at);
        middle.anchor_pos_sec = 36.0;
        assert!(middle
            .gapless_candidate(805, false, at, |_, _, _| Some((9, None)))
            .is_none());
        let mut next = successor(at);
        next.observe_gapless_playback(Some("Playing"), at);
        let proof = next.gapless.unwrap();
        assert!(!next.promote_gapless(proof, (9, Some(at)), at + AUDIO_ONSET_FALLBACK_TIMEOUT));
        next.observe_gapless_playback(Some("Paused"), at);
        assert!(next.gapless.is_none());
    }
}
