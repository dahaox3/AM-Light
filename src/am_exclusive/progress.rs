//! Epoch-scoped, optional output timing. Format reports keep their stricter
//! ownership checks. A heartbeat cannot turn a waiting or failed output on.
use super::*;
use crate::plugins::clock_shm::{query_qpc, query_qpc_freq};

const FRESH: Duration = Duration::from_millis(2300); // normal Playing heartbeat ~1 s
const MAX_AGE: Duration = Duration::from_millis(450);
const FRAME_TOLERANCE: Duration = Duration::from_millis(130);
static NEXT_RUN: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stream {
    media: u64,
    continuity: u64,
    seek_epoch: u64,
    rate: u32,
}

#[derive(Clone, Copy, PartialEq)]
struct Sample {
    stream: Stream,
    at: Instant,
    item: u64,
    revision: u64,
    submitted: u64,
    tail: u64,
    latency: u64,
}

impl Sample {
    fn from_wire(
        msg: &WireIpcMessage,
        item: u64,
        now: Instant,
        tick: i64,
        freq: i64,
    ) -> Option<Self> {
        let rate = msg.active_sample_rate;
        if msg.enabled_intent != 1
            || msg.state != WIRE_STATE_ACTIVE
            || msg.error != WIRE_ERR_NONE
            || msg.hresult != 0
            || msg.agent_pid != msg.sender_pid
            || !(8000..=768000).contains(&rate)
            || freq <= 1
        {
            return None;
        }
        // lc1:QPC:media-generation:continuity:submitted:source-tail:device-latency:seek-epoch
        let body = msg.decode_detail();
        let mut parts = body.strip_prefix("lc1:")?.split(':');
        let mut number = || parts.next()?.parse::<u64>().ok();
        let sampled = i64::try_from(number()?).ok()?;
        let media = number()?;
        let continuity = number()?;
        let submitted = number()?;
        let tail = number()?;
        let latency = number()?;
        let seek_epoch = number()?;
        if sampled <= 0
            || sampled > tick
            || media == 0
            || continuity == 0
            || submitted == 0
            || tail > submitted
            || latency > u64::from(rate)
            || parts.next().is_some()
        {
            return None;
        }
        let age = Duration::try_from_secs_f64((tick - sampled) as f64 / freq as f64).ok()?;
        if age > MAX_AGE {
            return None;
        }
        Some(Self {
            stream: Stream {
                media,
                continuity,
                seek_epoch,
                rate,
            },
            at: now.checked_sub(age)?,
            item,
            revision: msg.generation,
            submitted,
            tail,
            latency,
        })
    }

    fn crossing(self) -> Option<Instant> {
        if self.tail == 0 {
            return None;
        }
        let frames = self.submitted.checked_sub(self.tail)?;
        let dt = frames as f64 / self.stream.rate as f64;
        if dt > FRESH.as_secs_f64() {
            return None;
        }
        // The common lyric calibration layer already applies an acoustic
        // delay. Keep this in submitted-frame time; never subtract it twice.
        self.at.checked_sub(Duration::from_secs_f64(dt))
    }

    fn since_frame(self, frame: u64) -> Option<Duration> {
        let frames = self.submitted.checked_sub(frame)?;
        Duration::try_from_secs_f64(frames as f64 / self.stream.rate as f64).ok()
    }
}

/// Immutable evidence captured before a local pause retires the endpoint.
/// It carries no handles and never changes playback or device state.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct PauseProof {
    session: WireGuid,
    pid: u32,
    epoch: u64,
    paused: Instant,
    before: Sample,
    tail: u64,
    latest_revision: u64,
}

impl std::fmt::Debug for PauseProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Avoid propagating session or queue identifiers into diagnostics.
        f.debug_struct("PauseProof").finish_non_exhaustive()
    }
}

impl PauseProof {
    fn consistent_with(self, sample: Sample, resumed: Instant) -> bool {
        if sample.item != self.before.item
            || sample.stream.media != self.before.stream.media
            || sample.stream.seek_epoch != self.before.stream.seek_epoch
            || sample.stream.rate != self.before.stream.rate
            || (sample.tail != 0 && sample.tail != self.tail)
        {
            return false;
        }
        // A reopened endpoint resets its own continuity counters. Its source
        // frame cursor survives, and must agree with the two playing spans,
        // excluding the entire pause. Wall time never supplies a position.
        let Some(after) = sample.at.checked_duration_since(resumed) else {
            return false;
        };
        let Some(played) = sample.since_frame(self.before.submitted) else {
            return false;
        };
        let before = self.paused.saturating_duration_since(self.before.at);
        played.abs_diff(before + after) <= FRAME_TOLERANCE
    }
}

pub(super) struct OutputRun {
    id: u64,
    first: Sample,
    last: Sample,
    advancing: bool,
    // Only an observed change of queue item within this very run may claim
    // an end frame. The Playing message may arrive before OR after the tail.
    changed_at: Option<Instant>,
    used_tail: u64,
    boundary: Option<Instant>,
    // A caller may lose its snapshot try_write after obtaining proof. Only
    // the same pause and resume can retry an already restored boundary.
    restored_from: Option<(u64, Instant)>,
}

// Only numeric timing fields may leave the broker lock. A submission is
// neither a track position nor the time a sample reached the listener.
#[derive(Clone, Copy)]
pub(super) struct TracePoint {
    run: u64,
    start: Instant,
    at: Instant,
    advancing: bool,
    seek_epoch: u64,
    rate: u32,
    submitted: u64,
    latency: u64,
    tail: u64,
    used_tail: u64,
    natural_boundary: bool,
}

impl OutputRun {
    pub(super) fn trace_point(&self) -> TracePoint {
        TracePoint {
            run: self.id,
            start: self.first.at,
            at: self.last.at,
            advancing: self.advancing,
            seek_epoch: self.last.stream.seek_epoch,
            rate: self.last.stream.rate,
            submitted: self.last.submitted,
            latency: self.last.latency,
            tail: self.last.tail,
            used_tail: self.used_tail,
            natural_boundary: self.boundary.is_some() && self.restored_from.is_none(),
        }
    }
}

// Per connection. The extra cap bounds reporting even if a faulty endpoint
// repeatedly changes runs. Neither diagnostics nor the budget affect playback.
#[derive(Default)]
pub(super) struct ProgressTrace {
    window: Option<Instant>,
    lines: u8,
}

impl ProgressTrace {
    pub(super) fn line(
        &mut self,
        before: Option<TracePoint>,
        after: Option<TracePoint>,
        now: Instant,
    ) -> Option<String> {
        let (a, b) = (before?, after?);
        let age = now.checked_duration_since(b.at)?;
        if a.run != b.run
            || !b.advancing
            || b.at <= a.at
            || b.submitted <= a.submitted
            || age > MAX_AGE
        {
            return None;
        }
        let first = !a.advancing;
        let crossed = b.natural_boundary && b.used_tail > a.used_tail && b.tail == b.used_tail;
        let prev = a.at.checked_duration_since(b.start)?;
        let span = b.at.checked_duration_since(b.start)?;
        let milestone = [1, 3, 6].into_iter().any(|sec| {
            let target = Duration::from_secs(sec);
            prev < target && span >= target
        });
        if !first && !crossed && !milestone {
            return None;
        }
        if self
            .window
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(10))
        {
            self.window = Some(now);
            self.lines = 0;
        }
        if self.lines >= 16 {
            return None;
        }
        self.lines += 1;
        Some(format!(
            "output run={} seek_epoch={} rate={} submitted={} tail={} latency={} age_us={} dt_us={} dframes={} span_us={} first={} crossed={}",
            b.run, b.seek_epoch, b.rate, b.submitted, b.tail, b.latency, age.as_micros(),
            b.at.duration_since(a.at).as_micros(), b.submitted - a.submitted, span.as_micros(),
            u8::from(first), u8::from(crossed),
        ))
    }
}

impl OutputRun {
    fn new(sample: Sample) -> Self {
        Self {
            id: NEXT_RUN.fetch_add(1, Ordering::Relaxed),
            first: sample,
            last: sample,
            advancing: false,
            changed_at: None,
            used_tail: sample.tail,
            boundary: None,
            restored_from: None,
        }
    }

    fn accept(&mut self, next: Sample) {
        let before = self.last;
        // A timing poll can legitimately observe a later QPC on the same
        // transport revision. Never reuse that revision with another item.
        if next.revision < before.revision
            || next.at <= before.at
            || (next.revision == before.revision && next.item != before.item)
        {
            return;
        }
        let dt = next.at.duration_since(before.at);
        let advanced = next.submitted.saturating_sub(before.submitted);
        let seconds = advanced as f64 / next.stream.rate as f64;
        if next.stream != before.stream
            || next.submitted < before.submitted
            || dt > FRESH
            || (seconds - dt.as_secs_f64()).abs() > FRAME_TOLERANCE.as_secs_f64()
        {
            *self = Self::new(next);
            return;
        }
        // Multiple callbacks in one ASIO period provide no new evidence.
        if advanced == 0 {
            return;
        }
        self.last = next;
        self.advancing = true;
        if next.item != before.item {
            self.changed_at = Some(next.at);
            self.boundary = None;
            self.restored_from = None;
        }
        if let Some(changed) = self.changed_at {
            if next.at.duration_since(changed) > FRESH {
                self.changed_at = None;
            } else if next.tail > self.used_tail {
                if let Some(at) = next.crossing() {
                    self.boundary = Some(at);
                    self.used_tail = next.tail;
                    self.changed_at = None;
                }
            }
        }
    }
}

impl ExclusiveStateMachine {
    pub(super) fn pause_proof(
        &self,
        pid: u32,
        item: u64,
        epoch: u64,
        boundary: Instant,
        now: Instant,
    ) -> Option<PauseProof> {
        let run = self.progress.as_ref()?;
        let last = run.last;
        let (first, latest) = self.playing_revisions?;
        if self.output_epoch(pid, item, boundary, now)? != (epoch, Some(boundary))
            || self.current_intent_token.is_zero()
            || self
                .progress_seek_epoch
                .is_some_and(|id| id != last.stream.seek_epoch)
            || run.changed_at.is_some()
            || run.used_tail == 0
            || last.submitted <= run.used_tail
            || (last.tail != run.used_tail && !(last.tail == 0 && run.restored_from.is_some()))
            || !(first..=latest).contains(&last.revision)
            || now.checked_duration_since(last.at)? > MAX_AGE
            || last
                .at
                .checked_duration_since(boundary)?
                .abs_diff(last.since_frame(run.used_tail)?)
                > FRAME_TOLERANCE
        {
            return None;
        }
        Some(PauseProof {
            session: self.current_intent_token,
            pid,
            epoch,
            paused: now,
            before: last,
            tail: run.used_tail,
            latest_revision: latest,
        })
    }

    pub(super) fn resume_proof(
        &mut self,
        proof: PauseProof,
        resumed: Instant,
        now: Instant,
    ) -> Option<(u64, Instant)> {
        let (first, latest) = self.playing_revisions?;
        if !self.live_for(proof.pid, proof.before.item)
            || self.current_intent_token != proof.session
            || first <= proof.latest_revision
            || resumed <= proof.paused
            || now.checked_duration_since(resumed)? > FRESH
            || self
                .progress_seek_epoch
                .is_some_and(|id| id != proof.before.stream.seek_epoch)
        {
            return None;
        }
        let run = self.progress.as_mut()?;
        if run.id <= proof.epoch
            || !run.advancing
            || run.changed_at.is_some()
            || (run.used_tail != 0 && run.used_tail != proof.tail)
            || !(first..=latest).contains(&run.first.revision)
            || !(first..=latest).contains(&run.last.revision)
            || run.last.submitted <= run.first.submitted
            || now.checked_duration_since(run.last.at)? > MAX_AGE
            || !proof.consistent_with(run.first, resumed)
            || !proof.consistent_with(run.last, resumed)
        {
            return None;
        }
        let origin = (proof.epoch, resumed);
        if let Some(boundary) = run.boundary {
            return (run.restored_from == Some(origin) && run.used_tail == proof.tail)
                .then_some((run.id, boundary));
        }
        // Use only the cumulative frame cursor. A pre-pause boundary Instant
        // includes time spent paused and cannot be extrapolated across it.
        let boundary = run.last.at.checked_sub(run.last.since_frame(proof.tail)?)?;
        run.boundary = Some(boundary);
        run.used_tail = proof.tail;
        run.restored_from = Some(origin);
        Some((run.id, boundary))
    }

    fn live_for(&self, pid: u32, item: u64) -> bool {
        item != 0
            && pid != 0
            && self.snapshot.desired_enabled
            && !self.snapshot.external_broker
            && self.snapshot.phase == ExclusiveRuntimePhase::Active
            && self.snapshot.connected_agent_pid == Some(pid)
            && self.playing_item == Some(item)
            && self.failed_release_pid.is_none()
            && self.active_seek_epoch == 0
    }

    pub(super) fn observe_progress(&mut self, msg: &WireIpcMessage) {
        let Some(item) = self.correlated_item(msg) else {
            return;
        };
        if !self.live_for(msg.sender_pid, item) {
            return;
        }
        let Some(sample) =
            Sample::from_wire(msg, item, Instant::now(), query_qpc(), query_qpc_freq())
        else {
            return;
        };
        // A same-song heartbeat may have been queued before seek_begin.
        // Advancing QPC alone cannot prove that the new graph owns it.
        if self
            .progress_seek_epoch
            .is_some_and(|id| sample.stream.seek_epoch != id)
        {
            return;
        }
        if let Some(run) = &mut self.progress {
            run.accept(sample);
        } else {
            self.progress = Some(OutputRun::new(sample));
        }
    }

    pub(super) fn output_latency(
        &self,
        pid: u32,
        item: u64,
        epoch: u64,
        now: Instant,
    ) -> Option<f64> {
        let run = self.progress.as_ref()?;
        let last = run.last;
        if epoch != run.id
            || !self.live_for(pid, item)
            || item != last.item
            || run.boundary.is_none()
            || now.checked_duration_since(last.at)? > FRESH
            || last.latency == 0
        {
            return None;
        }
        Some(last.latency as f64 / last.stream.rate as f64)
    }

    pub(super) fn output_epoch(
        &self,
        pid: u32,
        item: u64,
        since: Instant,
        now: Instant,
    ) -> Option<(u64, Option<Instant>)> {
        let run = self.progress.as_ref()?;
        let last = run.last;
        if !self.live_for(pid, item)
            || !run.advancing
            || item != last.item
            || last.at < since
            || now.checked_duration_since(last.at)? > FRESH
        {
            return None;
        }
        Some((run.id, run.boundary))
    }
}

#[cfg(test)]
pub(crate) fn test_pause_proof(at: Instant) -> PauseProof {
    PauseProof {
        session: WireGuid {
            data1: 1,
            ..WireGuid::ZERO
        },
        pid: 7,
        epoch: 1,
        paused: at,
        before: Sample {
            stream: Stream {
                media: 12,
                continuity: 1,
                seek_epoch: 8,
                rate: 48000,
            },
            at,
            item: 9,
            revision: 34,
            submitted: 1_920_000,
            tail: 480_000,
            latency: 1024,
        },
        tail: 480_000,
        latest_revision: 36,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn millis(t: u64) -> Duration {
        Duration::from_millis(t)
    }

    fn sample(zero: Instant, ms: u64, item: u64, tail: u64) -> Sample {
        Sample {
            stream: Stream {
                media: 12,
                continuity: 1,
                seek_epoch: 0,
                rate: 96000,
            },
            at: zero + millis(ms),
            item,
            revision: ms,
            submitted: ms * 96,
            latency: 2048,
            tail,
        }
    }

    fn trace_step(trace: &mut ProgressTrace, run: &mut OutputRun, next: Sample) -> Option<String> {
        let before = run.trace_point();
        run.accept(next);
        trace.line(
            Some(before),
            Some(run.trace_point()),
            next.at + Duration::from_micros(1250),
        )
    }

    #[test]
    fn gapless_output_trace_numeric_first_step_and_milestones() {
        let t = Instant::now();
        let mut trace = ProgressTrace::default();
        let event = |ms: u64| {
            let mut s = sample(t, ms, 987654321, 0);
            s.stream.seek_epoch = 33;
            s
        };
        let mut run = OutputRun::new(event(250));
        assert!(trace
            .line(None, Some(run.trace_point()), run.last.at)
            .is_none());
        let line = trace_step(&mut trace, &mut run, event(500)).unwrap();
        assert_eq!(
            line,
            format!(
                "output run={} seek_epoch=33 rate=96000 submitted=48000 tail=0 latency=2048 age_us=1250 dt_us=250000 dframes=24000 span_us=250000 first=1 crossed=0",
                run.id
            )
        );
        let mut emitted = Vec::new();
        for ms in (750..=10_000).step_by(250) {
            if let Some(line) = trace_step(&mut trace, &mut run, event(ms)) {
                assert!(line.ends_with("first=0 crossed=0"));
                emitted.push(ms);
            }
            assert!(trace_step(&mut trace, &mut run, event(ms)).is_none());
        }
        assert_eq!(emitted, [1250, 3250, 6250]);
    }

    #[test]
    fn gapless_output_trace_crossing_needs_a_new_claimed_tail() {
        let t = Instant::now();
        let mut trace = ProgressTrace::default();
        let mut run = OutputRun::new(sample(t, 10, 51, 0));
        let mut step = |ms: u64, item: u64, tail: u64| {
            trace_step(&mut trace, &mut run, sample(t, ms, item, tail * 96))
        };
        assert!(step(250, 51, 0).is_some());
        assert!(step(500, 51, 400).is_none()); // old queue item still observed
        let late = step(650, 52, 400).unwrap();
        assert!(late.contains("tail=38400 ") && late.ends_with("first=0 crossed=1"));
        assert!(step(700, 53, 400).is_none()); // same tail cannot be reused
        let early = step(800, 53, 750).unwrap();
        assert!(early.contains("tail=72000 ") && early.ends_with("first=0 crossed=1"));
        assert!(step(900, 53, 750).is_none());
    }

    #[test]
    fn gapless_output_trace_restoring_an_old_tail_is_not_a_crossing() {
        let (mut sm, proof, resumed) = paused_engine();
        let (first, last) = resume_samples(&mut sm, proof, resumed);
        let mut run = OutputRun::new(first);
        run.accept(last);
        let before = run.trace_point();
        sm.progress = Some(run);
        assert!(sm.resume_proof(proof, resumed, last.at).is_some());
        let mut trace = ProgressTrace::default();
        let run = sm.progress.as_mut().unwrap();
        assert!(trace
            .line(Some(before), Some(run.trace_point()), last.at)
            .is_none());
        let next = Sample {
            at: last.at + millis(1000),
            submitted: last.submitted + 48000,
            ..last
        };
        let line = trace_step(&mut trace, run, next).unwrap();
        assert!(line.ends_with("first=0 crossed=0"));
    }

    #[test]
    fn gapless_output_trace_rejects_discontinuity_stale_and_unadvanced_data() {
        let t = Instant::now();
        let mut trace = ProgressTrace::default();
        let mut run = OutputRun::new(sample(t, 10, 51, 0));
        let mut changed = sample(t, 250, 51, 0);
        changed.stream.seek_epoch = 4;
        assert!(trace_step(&mut trace, &mut run, changed).is_none());
        let before = run.trace_point();
        let mut next = sample(t, 500, 51, 0);
        next.stream = changed.stream;
        run.accept(next);
        let after = run.trace_point();
        for now in [next.at - millis(1), next.at + MAX_AGE + millis(1)] {
            assert!(trace.line(Some(before), Some(after), now).is_none());
        }
        assert!(trace.line(Some(after), Some(after), next.at).is_none());
        assert!(trace_step(&mut trace, &mut run, changed).is_none());
        assert_eq!(trace.lines, 0);
    }

    #[test]
    fn gapless_output_trace_rate_limits_repeated_restarts_per_connection() {
        let t = Instant::now();
        let mut trace = ProgressTrace::default();
        let mut restart = |ms: u64| {
            let mut run = OutputRun::new(sample(t, ms, 51, 0));
            trace_step(&mut trace, &mut run, sample(t, ms + 100, 51, 0))
        };
        for i in 0..20 {
            assert_eq!(restart(1 + i * 200).is_some(), i < 16);
        }
        assert!(restart(10_001).is_some());
    }

    #[test]
    fn gapless_output_waits_for_pcm_and_handles_early_and_late_playing() {
        let t = Instant::now();
        let mut run = OutputRun::new(sample(t, 10, 51, 0));
        run.accept(sample(t, 1010, 51, 0));
        let id = run.id;
        assert!(run.advancing);
        run.accept(sample(t, 1200, 52, 0)); // notification before crossing
        assert_eq!(run.boundary, None);
        run.accept(sample(t, 2000, 52, 1350 * 96));
        assert_eq!(run.boundary, Some(t + millis(1350)));
        run.accept(sample(t, 3000, 52, 1350 * 96));
        assert_eq!(run.boundary, Some(t + millis(1350)));
        run.accept(sample(t, 4000, 52, 3960 * 96)); // outgoing item still reported
        assert_eq!(run.boundary, Some(t + millis(1350)));
        run.accept(sample(t, 5070, 53, 3960 * 96)); // notification 1110ms late
        assert_eq!(run.boundary, Some(t + millis(3960)));
        assert_eq!(id, run.id);
        run.accept(sample(t, 5270, 54, 3960 * 96)); // already claimed, no second use
        assert_eq!(run.boundary, None);
        run.accept(sample(t, 5260, 53, 5160 * 96)); // out of order
        assert_eq!(run.last.item, 54);
        assert_eq!(run.boundary, None);
    }

    #[test]
    fn gapless_output_periodic_samples_can_complete_a_single_playing_notification() {
        let t = Instant::now();
        let mut run = OutputRun::new(sample(t, 1, 51, 0));
        run.accept(Sample {
            revision: 1,
            ..sample(t, 250, 51, 0)
        });
        assert!(run.advancing);
        let id = run.id;
        run.accept(Sample {
            revision: 2,
            ..sample(t, 300, 52, 0)
        });
        assert_eq!(run.boundary, None);
        run.accept(Sample {
            revision: 2,
            ..sample(t, 550, 52, 408 * 96)
        });
        assert_eq!(run.boundary, Some(t + millis(408)));
        assert_eq!(run.id, id);
        run.accept(Sample {
            revision: 2,
            ..sample(t, 800, 53, 704 * 96)
        });
        assert_eq!(run.last.item, 52);
        assert_eq!(run.boundary, Some(t + millis(408)));
    }

    #[test]
    fn gapless_output_rejects_discontinuities_and_expired_silent_counters() {
        let t = Instant::now();
        for change in [
            (|s: &mut Sample| s.stream.continuity += 1) as fn(&mut Sample),
            |s| s.stream.media += 1,
            |s| s.stream.rate = 48000,
            |s| s.submitted = 1,
            |s| s.submitted += 96000,
            |s| s.at += millis(3000),
        ] {
            let mut run = OutputRun::new(sample(t, 100, 4, 0));
            run.accept(sample(t, 1100, 4, 0));
            let mut next = sample(t, 1500, 5, 1270 * 96);
            change(&mut next);
            let id = run.id;
            run.accept(next);
            assert_ne!(run.id, id);
            assert!(!run.advancing);
            assert_eq!(run.boundary, None);
        }
        let mut run = OutputRun::new(sample(t, 1, 8, 0));
        run.accept(sample(t, 1001, 8, 0));
        let mut halted = sample(t, 1050, 9, 1000 * 96);
        halted.submitted = 1001 * 96;
        run.accept(halted);
        assert_eq!(run.last.item, 8);
        assert_eq!(run.boundary, None);
    }

    fn engine() -> ExclusiveStateMachine {
        let mut sm = ExclusiveStateMachine::new();
        sm.snapshot.connected_agent_pid = Some(7);
        sm.snapshot.phase = ExclusiveRuntimePhase::Active;
        sm.snapshot.desired_enabled = true;
        sm.playing_item = Some(9);
        sm.playing_revisions = Some((32, 36));
        sm
    }

    // Synthetic 48 kHz stream. The first ten seconds belong to the old
    // song. Pause exactly 30 seconds into the next song, resume 20 s later.
    fn paused_engine() -> (ExclusiveStateMachine, PauseProof, Instant) {
        let zero = Instant::now();
        let input = test_pause_proof(zero + millis(40_000));
        let mut sm = engine();
        sm.current_intent_token = input.session;
        sm.next_transport_epoch = input.latest_revision;
        sm.progress_seek_epoch = Some(input.before.stream.seek_epoch);
        let mut run = OutputRun::new(Sample {
            item: 8,
            revision: 31,
            at: zero + millis(9000),
            submitted: 432000,
            tail: 0,
            ..input.before
        });
        for second in 11..=40 {
            run.accept(Sample {
                at: zero + millis(second * 1000),
                submitted: second * 48000,
                ..input.before
            });
        }
        let epoch = run.id;
        let boundary = zero + millis(10_000);
        sm.progress = Some(run);
        let proof = sm.pause_proof(7, 9, epoch, boundary, input.paused).unwrap();
        (sm, proof, input.paused + millis(20_000))
    }

    fn resume_samples(
        sm: &mut ExclusiveStateMachine,
        proof: PauseProof,
        resumed: Instant,
    ) -> (Sample, Sample) {
        sm.enqueue_transport(ExclusiveTransportEvent::PlaybackState {
            playing: false,
            queue_item: 9,
        });
        let revision = sm.enqueue_transport(ExclusiveTransportEvent::PlaybackState {
            playing: true,
            queue_item: 9,
        });
        let sample = |ms| Sample {
            stream: Stream {
                continuity: 7,
                ..proof.before.stream
            },
            at: resumed + millis(ms),
            submitted: proof.before.submitted + ms * 48,
            tail: 0, // reopening the endpoint no longer publishes the previous tail
            revision,
            ..proof.before
        };
        (sample(50), sample(300))
    }

    #[test]
    fn gapless_pause_proof_requires_the_live_origin_and_a_fresh_cursor() {
        let (mut sm, proof, _) = paused_engine();
        let at = proof.paused;
        let epoch = proof.epoch;
        let boundary = at - millis(30_000);
        assert_eq!(sm.pause_proof(7, 9, epoch, boundary, at), Some(proof));
        assert!(sm.pause_proof(8, 9, epoch, boundary, at).is_none());
        assert!(sm.pause_proof(7, 10, epoch, boundary, at).is_none());
        assert!(sm.pause_proof(7, 9, epoch + 1, boundary, at).is_none());
        assert!(sm
            .pause_proof(7, 9, epoch, boundary + millis(1), at)
            .is_none());
        assert!(sm
            .pause_proof(7, 9, epoch, boundary, at + MAX_AGE + millis(1))
            .is_none());
        assert!(sm
            .pause_proof(7, 9, epoch, boundary, at - millis(1))
            .is_none());
        sm.progress.as_mut().unwrap().last.submitted += 48000;
        assert!(sm.pause_proof(7, 9, epoch, boundary, at).is_none());
        sm.progress.as_mut().unwrap().last = proof.before;
        sm.progress.as_mut().unwrap().last.tail += 1;
        assert!(sm.pause_proof(7, 9, epoch, boundary, at).is_none());
        sm.progress.as_mut().unwrap().last = proof.before;
        sm.progress.as_mut().unwrap().advancing = false;
        assert!(sm.pause_proof(7, 9, epoch, boundary, at).is_none());
        assert_eq!(format!("{proof:?}"), "PauseProof { .. }");
    }

    #[test]
    fn gapless_resume_proof_uses_only_new_advancing_frames_and_retries_idempotently() {
        let (mut sm, proof, resumed) = paused_engine();
        assert!(sm.resume_proof(proof, resumed, resumed).is_none());
        let (first, last) = resume_samples(&mut sm, proof, resumed);
        sm.progress = Some(OutputRun::new(first));
        assert!(sm.resume_proof(proof, resumed, first.at).is_none());
        sm.progress.as_mut().unwrap().accept(last);
        let epoch = sm.progress.as_ref().unwrap().id;
        let boundary = resumed - millis(30_000);
        assert_eq!(
            sm.resume_proof(proof, resumed, last.at),
            Some((epoch, boundary))
        );
        assert_eq!(last.at.duration_since(boundary), millis(30_300));
        assert_eq!(
            sm.output_epoch(7, 9, resumed, last.at),
            Some((epoch, Some(boundary)))
        );
        assert_eq!(
            sm.output_latency(7, 9, epoch, last.at),
            Some(1024.0 / 48_000.0)
        );
        assert_eq!(sm.progress.as_ref().unwrap().used_tail, proof.tail);
        // Retry after another heartbeat with one period of timestamp jitter.
        let next = Sample {
            at: last.at + millis(260),
            submitted: last.submitted + 12000,
            ..last
        };
        sm.progress.as_mut().unwrap().accept(next);
        assert_eq!(
            sm.resume_proof(proof, resumed, next.at),
            Some((epoch, boundary))
        );
        assert!(sm
            .resume_proof(proof, resumed + millis(1), next.at)
            .is_none());
        assert!(sm.pause_proof(7, 9, epoch, boundary, next.at).is_some());
        // A real later queue transition owns a new tail, not this restored one.
        let revision = sm.enqueue_transport(ExclusiveTransportEvent::PlaybackState {
            playing: true,
            queue_item: 10,
        });
        let successor = Sample {
            item: 10,
            revision,
            at: next.at + millis(250),
            submitted: next.submitted + 12000,
            tail: next.submitted,
            ..next
        };
        sm.progress.as_mut().unwrap().accept(successor);
        assert_eq!(
            sm.output_epoch(7, 10, resumed, successor.at),
            Some((epoch, Some(next.at)))
        );
        assert!(sm.resume_proof(proof, resumed, successor.at).is_none());
    }

    #[test]
    fn gapless_resume_proof_checks_both_sides_of_the_pause_and_ignores_its_duration() {
        let (mut sm, saved, _) = paused_engine();
        let paused = saved.paused + millis(200);
        let proof = sm
            .pause_proof(7, 9, saved.epoch, saved.paused - millis(30_000), paused)
            .unwrap();
        let resumed = paused + millis(600_000);
        let (mut first, mut last) = resume_samples(&mut sm, proof, resumed);
        first.submitted += 9600;
        last.submitted += 9600;
        let mut run = OutputRun::new(first);
        run.accept(last);
        sm.progress = Some(run);
        let (_, boundary) = sm.resume_proof(proof, resumed, last.at).unwrap();
        assert_eq!(last.at.duration_since(boundary), millis(30_500));
    }

    #[test]
    fn gapless_resume_proof_rejects_other_runs_seeks_and_stale_samples_without_writes() {
        let mutations: &[fn(&mut ExclusiveStateMachine, &mut OutputRun, &PauseProof)] = &[
            |s, _, _| s.snapshot.connected_agent_pid = Some(99),
            |s, _, _| s.current_intent_token.data1 += 1,
            |s, _, _| s.snapshot.external_broker = true,
            |s, _, _| s.snapshot.phase = ExclusiveRuntimePhase::WaitingForStream,
            |s, _, _| s.playing_item = Some(10),
            |s, _, _| s.playing_revisions = Some((32, 38)),
            |s, _, _| s.progress_seek_epoch = Some(9),
            |s, _, _| s.active_seek_epoch = 9,
            |_, r, p| r.id = p.epoch,
            |_, r, _| r.advancing = false,
            |_, r, _| r.first.at -= millis(100),
            |_, r, _| r.first.revision -= 1,
            |_, r, _| r.first.stream.media += 1,
            |_, r, _| r.last.stream.media += 1,
            |_, r, _| r.last.stream.rate = 96000,
            |_, r, _| r.last.stream.seek_epoch += 1,
            |_, r, _| r.last.item += 1,
            |_, r, p| r.last.tail = p.tail + 96,
            |_, r, p| r.used_tail = p.tail + 96,
            |_, r, _| r.changed_at = Some(r.last.at),
            |_, r, _| r.boundary = Some(r.first.at),
            |_, r, _| r.last.submitted += 48000,
            |_, r, _| r.last.submitted = r.first.submitted,
            |_, r, p| r.first.submitted = p.before.submitted - 1,
        ];
        for (index, mutate) in mutations.iter().enumerate() {
            let (mut sm, proof, resumed) = paused_engine();
            let (first, last) = resume_samples(&mut sm, proof, resumed);
            let mut run = OutputRun::new(first);
            run.accept(last);
            mutate(&mut sm, &mut run, &proof);
            let original = (run.boundary, run.used_tail, run.restored_from);
            sm.progress = Some(run);
            assert!(
                sm.resume_proof(proof, resumed, last.at).is_none(),
                "case {index}"
            );
            let r = sm.progress.as_ref().unwrap();
            assert_eq!((r.boundary, r.used_tail, r.restored_from), original);
        }
        let (mut sm, proof, resumed) = paused_engine();
        let (first, last) = resume_samples(&mut sm, proof, resumed);
        sm.progress = Some(OutputRun::new(first));
        sm.progress.as_mut().unwrap().accept(last);
        assert!(sm
            .resume_proof(proof, resumed, last.at - millis(1))
            .is_none());
        assert!(sm
            .resume_proof(proof, resumed, last.at + MAX_AGE + millis(1))
            .is_none());
        assert!(sm
            .resume_proof(proof, resumed, resumed + FRESH + millis(1))
            .is_none());
        assert!(sm.progress.as_ref().unwrap().boundary.is_none());
    }

    fn message(sm: &ExclusiveStateMachine) -> WireIpcMessage {
        let mut msg = WireIpcMessage::new(
            WIRE_MSG_HEARTBEAT,
            WIRE_ROLE_AGENT,
            7,
            sm.current_intent_token,
        );
        msg.enabled_intent = 1;
        msg.agent_pid = 7;
        msg.state = WIRE_STATE_ACTIVE;
        msg.generation = 34;
        msg.endpoint_name = encode_utf16_fixed_buf("pqi:9");
        msg.active_sample_rate = 96000;
        msg.detail = encode_utf16_fixed_buf(&format!("lc1:{}:12:1:48000:0:2048:0", query_qpc()));
        msg
    }

    #[test]
    fn gapless_output_wire_rejects_spoofed_old_or_malformed_progress_without_changing_format() {
        let mut sm = engine();
        let t = Instant::now();
        for change in [
            (|m: &mut WireIpcMessage| m.sender_pid = 2) as fn(&mut WireIpcMessage),
            |m| m.agent_pid = 3,
            |m| m.request_id = WireGuid::ZERO,
            |m| m.generation = 31,
            |m| m.generation = 37,
            |m| m.endpoint_name = encode_utf16_fixed_buf("pqi:8"),
            |m| m.active_sample_rate = 0,
            |m| m.state = WIRE_STATE_OFF,
            |m| m.error = 1,
            |m| m.detail = encode_utf16_fixed_buf("lc1:1:12:1:48000:0:200:0"),
            |m| {
                m.detail =
                    encode_utf16_fixed_buf(&format!("lc1:{}:12:1:48000:49000:100:0", query_qpc()))
            },
            |m| {
                m.detail =
                    encode_utf16_fixed_buf(&format!("lc1:{}:12:1:48000:1:100:2:3", query_qpc()))
            },
        ] {
            let mut msg = message(&sm);
            change(&mut msg);
            assert!(!sm.on_agent_message(&msg));
            assert!(sm.progress.is_none());
        }
        let valid = message(&sm);
        let snapshot = sm.snapshot();
        assert!(!sm.on_agent_message(&valid));
        assert!(sm.progress.is_some());
        assert_eq!(sm.confirmed_output(7, 9, t), None);
        assert_eq!(sm.snapshot(), snapshot);
        let mut stamped = valid;
        stamped.detail = encode_utf16_fixed_buf("lc1:900:12:1:48000:38400:512:0");
        let sample = Sample::from_wire(&stamped, 9, t, 1000, 1000).unwrap();
        assert_eq!(sample.crossing(), Some(t - millis(200)));
    }

    #[test]
    fn gapless_output_same_item_after_seek_needs_fresh_graph_and_no_extra_play() {
        let mut sm = engine();
        let old = message(&sm);
        assert!(!sm.on_agent_message(&old));
        assert!(sm.progress.is_some());
        let seek = sm.enqueue_transport(ExclusiveTransportEvent::SeekBegin);
        assert!(!sm.on_agent_message(&old));
        assert!(sm.progress.is_none());
        assert_eq!(
            seek,
            sm.enqueue_transport(ExclusiveTransportEvent::SeekCommit)
        );
        assert!(!sm.on_agent_message(&message(&sm)));
        assert!(sm.progress.is_none());
        let mut fresh = message(&sm);
        fresh.detail =
            encode_utf16_fixed_buf(&format!("lc1:{}:13:1:2048:0:512:{seek}", query_qpc()));
        assert!(!sm.on_agent_message(&fresh));
        let resumed = sm.progress.as_ref().unwrap();
        assert_eq!(resumed.last.stream.seek_epoch, seek);
        assert!(resumed.boundary.is_none());
        let next = sm.enqueue_transport(ExclusiveTransportEvent::SeekBegin);
        assert_ne!(seek, next);
        sm.enqueue_transport(ExclusiveTransportEvent::SeekCommit);
        assert!(!sm.on_agent_message(&fresh));
        assert!(sm.progress.is_none());
    }

    #[test]
    fn gapless_output_invalidation_and_latency_are_bound_to_one_session() {
        let t = Instant::now();
        for event in [
            ExclusiveTransportEvent::PlayPause,
            ExclusiveTransportEvent::SeekBegin,
            ExclusiveTransportEvent::SeekCommit,
            ExclusiveTransportEvent::SelectionArm,
            ExclusiveTransportEvent::SkipArm,
            ExclusiveTransportEvent::Skip,
            ExclusiveTransportEvent::PlaybackUnavailable,
            ExclusiveTransportEvent::PlaybackState {
                playing: false,
                queue_item: 9,
            },
            ExclusiveTransportEvent::PlaybackState {
                playing: true,
                queue_item: 0,
            },
        ] {
            let mut sm = engine();
            let mut run = OutputRun::new(sample(t, 100, 8, 0));
            run.accept(sample(t, 1100, 8, 0));
            run.accept(sample(t, 2100, 9, 1550 * 96));
            let id = run.id;
            sm.progress = Some(run);
            let now = t + millis(2300);
            assert_eq!(
                sm.output_epoch(7, 9, t, now),
                Some((id, Some(t + millis(1550))))
            );
            assert_eq!(sm.output_latency(7, 9, id, now), Some(2048. / 96000.));
            assert_eq!(sm.output_latency(7, 9, id + 1, now), None);
            assert_eq!(sm.output_epoch(7, 8, t, now), None);
            assert_eq!(sm.output_epoch(8, 9, t, now), None);
            assert_eq!(sm.output_epoch(7, 9, now, now), None);
            assert_eq!(sm.output_epoch(7, 9, t, now + FRESH), None);
            sm.enqueue_transport(event);
            assert!(sm.progress.is_none());
        }
    }
}
