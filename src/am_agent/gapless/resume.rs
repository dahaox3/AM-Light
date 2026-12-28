//! A wall-clock origin cannot survive a pause. Keep just enough identity to
//! reconstruct the same track from a second, advancing output run.
use super::*;
use crate::am_exclusive::{self, PauseProof};

#[derive(Debug, Clone, Copy)]
pub(in crate::am_agent) struct PausedOutput {
    original: GaplessStart,
    proof: PauseProof,
    client: u32,
    track: Instant,
    frozen: f64,
    late_by: f64,
    paused: Instant,
    resumed: Option<Instant>,
    resumed_time: Option<(Instant, f64)>,
    acknowledged: bool,
    playing: bool,
}

impl PausedOutput {
    fn matches(self, state: &SharedSnapshot) -> bool {
        let g = self.original;
        state.active
            && state.connected
            && state.client_id == self.client
            && state.track_started_at == Some(self.track)
            && state.agent_pid == Some(g.pid)
            && state.pqi_id == Some(g.next)
            && state.cmd_epoch == g.cmd
            && !state.awaiting_audio_onset
            && !state.scrubber_indeterminate
            && !state.pending_play_tracks
            && !state.cmd_in_flight
            && state.seeking_in_flight == 0
            && state.pending_reload_seek.is_none()
            && state.optimistic_seek_target.is_none()
            && state.transition_from_pqi.is_none()
            && state.pending_expectation.is_none()
    }
}

impl SharedSnapshot {
    pub(in crate::am_agent) fn capture_output_pause(&mut self, frozen: f64, now: Instant) {
        self.paused_output = self.pause_candidate(frozen, now, am_exclusive::gapless_pause_proof);
        self.gapless = None;
    }

    fn pause_candidate(
        &self,
        frozen: f64,
        now: Instant,
        proof: impl FnOnce(u32, u64, u64, Instant, Instant) -> Option<PauseProof>,
    ) -> Option<PausedOutput> {
        let g = self.gapless?;
        let ClockSource::ContinuousOutput {
            boundary, late_by: Some(late_by), anchored_to_output: true, ..
        } = g.source else {return None};
        if !self.same_transition(g, now)
            || self.status != "Playing" || !self.desired_playing
            || self.anchor_instant.is_none() || !frozen.is_finite()
            || frozen <= late_by
            || (now.checked_duration_since(boundary)?.as_secs_f64() - frozen).abs() >= 0.14
        {
            return None;
        }
        let saved = PausedOutput {
            original: g,
            proof: proof(g.pid, g.next, g.output, boundary, now)?,
            client: self.client_id,
            track: self.track_started_at?,
            frozen,
            late_by,
            paused: now,
            resumed: None,
            resumed_time: None,
            acknowledged: false,
            playing: false,
        };
        saved.matches(self).then_some(saved)
    }

    pub(in crate::am_agent) fn begin_output_resume(&mut self, now: Instant) {
        let Some(mut saved) = self.paused_output.take() else {return};
        if !saved.matches(self) || saved.resumed.is_some() || self.status != "Paused"
            || self.anchor_instant.is_some() || now <= saved.paused
        {return;}
        saved.resumed = Some(now);
        self.paused_output = Some(saved);
    }

    pub(in crate::am_agent) fn finish_output_command(&mut self, play: bool, ok: bool) {
        if !ok {
            self.paused_output = None;
        } else if let Some(saved) = &mut self.paused_output {
            if play && saved.resumed.is_some() {
                saved.acknowledged = true;
            }
        }
    }

    // Do not keep advancing from the old boundary. A position incompatible
    // with either measured clock is an independent seek and takes priority.
    pub(in crate::am_agent) fn observe_output_resume(
        &mut self, value: Option<f64>, status: Option<&str>, now: Instant,
    ) -> Option<f64> {
        let Some(mut saved) = self.paused_output.take() else {return value};
        if !saved.matches(self) || status == Some("Stopped") {
            return value;
        }
        let elapsed = match saved.resumed {
            None if self.status == "Paused" => 0.0,
            Some(start) if now.saturating_duration_since(start) < AUDIO_ONSET_FALLBACK_TIMEOUT => {
                if status == Some("Playing") && self.desired_playing {
                    saved.playing = true;
                } else if status == Some("Paused") && saved.playing {
                    return value;
                }
                now.saturating_duration_since(start).as_secs_f64()
            }
            _ => return value,
        };
        let mut keep = value;
        if let Some(t) = value {
            let delay = saved.frozen - saved.late_by;
            let near = |pos:f64| t >= pos - 0.14 && t <= pos + elapsed + 0.14;
            if !t.is_finite() || (!near(saved.frozen) && !near(delay)) {
                return value;
            }
            if saved.playing && self.status == "Playing" && self.desired_playing
                && saved.resumed.is_some_and(|start| now >= start)
                && t > AUDIO_ONSET_MIN_ADVANCE_SEC
            {
                saved.resumed_time = Some((now, t));
            }
            // Protect only a local pause acknowledgement in the existing
            // optimistic window. With no new device proof, normal callbacks
            // still drive the resumed position.
            if saved.resumed.is_none() && near(delay) && !near(saved.frozen)
                && now.saturating_duration_since(saved.paused)
                  < Duration::from_millis(OPTIMISTIC_PAUSE_WINDOW_MS) {
                keep = None;
            }
        }
        self.paused_output = Some(saved);
        keep
    }

    pub(in crate::am_agent) fn awaiting_output_resume(&self, now: Instant) -> bool {
        self.paused_output.is_some_and(|s| {
            s.acknowledged && s.playing && self.status == "Playing"
            && self.desired_playing && self.optimistic_pause_until.is_none()
            && s.matches(self)
            && s.resumed.is_some_and(|start|
                now.checked_duration_since(start).is_some_and(|age| age < AUDIO_ONSET_FALLBACK_TIMEOUT))
        })
    }

    fn restore_output(
        &mut self,
        now: Instant,
        lookup: impl FnOnce(PauseProof, Instant, Instant) -> Option<(u64, Instant)>,
    ) -> bool {
        if !self.awaiting_output_resume(now) {return false;}
        let Some(saved) = self.paused_output else {return false};
        let Some(start) = saved.resumed else {return false};
        let Some((epoch,boundary)) = lookup(saved.proof, start, now) else {return false};
        self.paused_output = None;
        let Some(progress) = now.checked_duration_since(boundary) else {return false};
        let elapsed = now.duration_since(start).as_secs_f64();
        let advanced = progress.as_secs_f64() - saved.frozen;
        if epoch == 0 || epoch == saved.original.output
            || advanced < -0.14 || advanced > elapsed + 0.14
            || progress.as_secs_f64() > self.duration_sec
        {return false;}
        // Apple may count from the Play command while the device is still
        // opening. Only remeasure a known delay if a matching callback saw
        // that exact head start. The frame proof remains the sole origin.
        let startup = elapsed - advanced;
        let late_by = saved.resumed_time
            .map(|(at, t)| callback_lag(boundary, at, t))
            .filter(|&lag| {
                startup > 0.14 && lag >= 0.14
                    && (lag - (saved.late_by - startup)).abs() < 0.14
            })
            .unwrap_or(saved.late_by);
        self.post_resume_resync_until = None;
        self.gapless = Some(GaplessStart {
            output: epoch,
            playing: Some(start),
            source: ClockSource::ContinuousOutput {
                boundary,
                verified: now,
                late_by: Some(late_by),
                last_late: None,
                aligned: None,
                anchored_to_output: true,
            },
            ..saved.original
        });
        self.anchor_pos_sec = 0.0;
        self.anchor_instant = Some(boundary);
        true
    }
}

pub(super) fn try_restore() -> bool {
    let restored = SHARED.try_write().is_ok_and(|mut state| {
        state.restore_output(Instant::now(), am_exclusive::gapless_resume_proof)
    });
    if restored {
        AGENT_STATE_SEQ.fetch_add(1, Ordering::Release);
        crate::audio_viz::wake_registered_ui_window();
        crate::logger::info("audio-clock", "gapless resume confirmed by cumulative output frames");
    }
    restored
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::am_exclusive::test_pause_proof;

    fn before_pause(at: Instant) -> SharedSnapshot {
        let start=at-Duration::from_secs(30);
        let mut s = super::super::tests::successor(start);
        s.observe_gapless_playback(Some("Playing"),start);
        assert!(s.promote_gapless(s.gapless.unwrap(),(9,Some(start)),start));
        assert_eq!(s.gapless_event_time(Some(28.982),at),None);
        s
    }
    fn paused(at:Instant) -> SharedSnapshot {
        let mut s=before_pause(at);
        s.paused_output=s.pause_candidate(30.0,at, |pid,pqi,epoch,boundary,when|{
            assert_eq!((pid,pqi,epoch,boundary,when),(31,805,9,at-Duration::from_secs(30),at));
            Some(test_pause_proof(at))
        });
        assert!(s.paused_output.is_some());
        s.gapless=None;
        s.anchor_pos_sec=30.0;
        s.anchor_instant=None;
        s.desired_playing=false;
        s.status="Paused".into();
        assert_eq!(s.observe_output_resume(Some(29.0),Some("Paused"),at + Duration::from_millis(120)),None);
        s.finish_output_command(false,true);
        s
    }
    fn playing(at:Instant) -> SharedSnapshot {
        let mut s=paused(at-Duration::from_secs(20));
        s.begin_output_resume(at);
        s.finish_output_command(true,true);
        s.status="Playing".into();
        s.desired_playing=true;
        s.post_resume_resync_until=Some(at+POST_RESUME_RESYNC_WINDOW);
        assert!(!s.awaiting_output_resume(at));
        let sample=at+Duration::from_millis(300);
        assert_eq!(s.observe_output_resume(Some(29.282),Some("Playing"),sample),Some(29.282));
        s.anchor_pos_sec=29.3;
        s.anchor_instant=Some(sample);
        assert!(s.awaiting_output_resume(sample));
        s
    }
    #[test]
    fn gapless_resume_only_advancing_frame_proof_can_restore_the_original_audio_position() {
        let start=Instant::now()-Duration::from_millis(300);
        let at=start+Duration::from_millis(300);
        let origin=start-Duration::from_secs(30);
        let mut s=playing(start);
        assert!(!s.restore_output(at, |_,_,_| None));
        assert_eq!(s.anchor_pos_sec,29.3);
        assert!(s.restore_output(at, |_,resumed,now| {
            assert_eq!((resumed,now),(start,at));
            Some((12,origin))
        }));
        assert_eq!(s.anchor_instant,Some(origin));
        assert_eq!(s.anchor_pos_sec,0.0);
        assert_eq!(at.duration_since(origin),Duration::from_millis(30_300));
        assert_eq!(s.post_resume_resync_until,None);
        assert_eq!(s.gapless_lyrics_output(31),Some((805,12)));
        assert!(!s.awaiting_output_resume(at));
        assert_eq!(s.gapless_event_time(Some(29.282),at),None);
        assert_eq!(s.gapless_event_time(Some(12.1),at),Some(12.1));
        assert_eq!(s.gapless_lyrics_output(31),None);
    }

    #[test]
    fn gapless_resume_slow_device_remeasures_only_a_correlated_playing_callback() {
        let start = Instant::now() - Duration::from_secs(1);
        let at = start + Duration::from_millis(750);
        // 450 ms of startup, then 300 ms of real output on the same media.
        let boundary = at - Duration::from_millis(30_300);
        for (callback, delay_ms) in [
            (Some(29.682), 550), // Apple started at the Play command
            (Some(29.232), 1000), // Apple waited for the device too
            (Some(29.432), 1000), // does not match the measured head start
            (None, 1000),
        ] {
            let mut s = paused(start - Duration::from_secs(600));
            s.begin_output_resume(start);
            s.finish_output_command(true, true);
            s.status = "Playing".into();
            s.desired_playing = true;
            s.post_resume_resync_until = Some(start + POST_RESUME_RESYNC_WINDOW);
            let sample = start + Duration::from_millis(700);
            assert_eq!(s.observe_output_resume(callback, Some("Playing"), sample), callback);
            assert!(s.restore_output(at, |_, _, _| Some((12, boundary))));
            assert_eq!(s.anchor_instant, Some(boundary));
            assert_eq!(s.gapless_delay_ms(), Some(delay_ms));
            let tick = start + Duration::from_secs(1);
            let position = 30.55 - delay_ms as f64 / 1000.0 - 0.018;
            assert_eq!(s.gapless_event_time(Some(position), tick), None);
            assert_eq!(s.gapless_lyrics_output(31), Some((805, 12)));
            assert_eq!(s.gapless_event_time(Some(12.1), tick), Some(12.1));
            assert_eq!(s.gapless_lyrics_output(31), None);
        }
    }

    #[test]
    fn gapless_resume_slow_device_never_loses_pre_pause_time_or_invents_progress() {
        let start = Instant::now();
        let at = start + Duration::from_millis(750);
        for millis in [29_850, 30_900] {
            let mut s = playing(start);
            let boundary = at - Duration::from_millis(millis);
            assert!(!s.restore_output(at, |_, _, _| Some((12, boundary))));
            assert_eq!(s.anchor_pos_sec, 29.3);
            assert_eq!(s.gapless_lyrics_output(31), None);
        }
    }

    #[test]
    fn gapless_resume_rejects_bad_or_stale_runs_and_callbacks() {
        let start=Instant::now();
        let t=start+Duration::from_millis(300);
        let origin=start-Duration::from_secs(30);
        let s=playing(start);
        for value in [(9,origin),(0,origin),(10,origin-Duration::from_secs(20)),(10,t+Duration::from_secs(1))] {
            let mut invalid=s.clone();
            assert!(!invalid.restore_output(t, |_,_,_| Some(value)));
            assert_eq!(invalid.anchor_pos_sec,29.3);
        }
        for change in [
            (|s: &mut SharedSnapshot| s.pqi_id=Some(806)) as fn(&mut SharedSnapshot),
            |s|s.cmd_epoch+=1,|s|s.client_id+=1,|s|s.agent_pid=Some(99),
            |s|s.pending_play_tracks=true,|s|s.track_started_at=None,
            |s|s.awaiting_audio_onset=true, |s|s.scrubber_indeterminate=true,
            |s|s.finish_output_command(true,false), |s|s.mark_connection_lost(),
        ] {
            let mut invalid=s.clone();
            change(&mut invalid);
            assert!(!invalid.restore_output(t,|_,_,_|panic!("must not query a different stream")));
        }
        let mut expired=s.clone();
        assert!(!expired.awaiting_output_resume(start + AUDIO_ONSET_FALLBACK_TIMEOUT));
        assert_eq!(expired.observe_output_resume(Some(29.0),None,start+AUDIO_ONSET_FALLBACK_TIMEOUT),Some(29.0));
        assert!(expired.paused_output.is_none());
        let mut external=s.clone();
        assert_eq!(external.observe_output_resume(Some(17.0),None,t),Some(17.0));
        assert!(external.paused_output.is_none());
    }
    #[test]
    fn gapless_resume_does_not_follow_a_manual_seek_or_a_failed_pause() {
        let at=Instant::now();
        let mut s=paused(at);
        assert!(s.queue_manual_seek(12.0,at).is_some());
        assert!(s.paused_output.is_none());
        let mut s=paused(at);
        s.finish_output_command(false,false);
        assert!(s.paused_output.is_none());
        let mut s=paused(at);
        assert_eq!(s.observe_output_resume(Some(12.0),Some("Paused"),at),Some(12.0));
        assert!(s.paused_output.is_none());
        let mut s=before_pause(at);
        assert!(s.pause_candidate(30.0,at,|_,_,_,_,_|None).is_none());
        s.gapless=None;
        assert!(s.pause_candidate(30.0,at,|_,_,_,_,_|panic!()).is_none());
    }
}
