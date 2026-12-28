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
    source: Option<SourceFrames>,
    invalid_source: bool,
}

// The optional extension belongs to timing heartbeats only. Do not turn
// absent/invalid evidence into a source timestamp or invalidate normal lc1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SourceFrames {
    prefix: u64,
    packet: u32,
    prefill: u64,
    // sq4 measures the distance from the first decoded packet to the
    // requested frame. Both this and the discarded prefix may be zero.
    trim: Option<u64>,
    // sq2 and sq4 can attest continuity across an endpoint restart. Zero
    // means the existing media counter already includes the entire run.
    carried: Option<u64>,
    // Only sq3 can continue an already consumed gapless boundary.
    boundary: Option<(u64, u64)>,
}

impl SourceFrames {
    fn parse(body: &str, rate: u32) -> Option<Self> {
        let mut fields = body.split(':');
        let version = fields.next()?;
        if version == "sq3" {
            let media = fields.next()?.parse::<u64>().ok()?;
            let tail = fields.next()?.parse::<u64>().ok()?;
            let frames = fields.next()?.parse::<u64>().ok()?;
            return (fields.next().is_none()
                && (44_100..=192_000).contains(&rate)
                && media != 0 && tail != 0
                && (1..=u64::from(rate) * 86_400).contains(&frames))
                .then_some(Self {
                    prefix: 0, packet: 0, prefill: 0, trim: None, carried: Some(frames),
                    boundary: Some((media, tail)),
                });
        }
        if !matches!(version, "sq1" | "sq2" | "sq4") {
            return None;
        }
        let prefix = fields.next()?.parse::<u64>().ok()?;
        let packet = fields.next()?.parse::<u32>().ok()?;
        if version == "sq4" {
            let trim = fields.next()?.parse::<u64>().ok()?;
            let carried = fields.next().map(str::parse::<u64>).transpose().ok()?;
            let rate = u64::from(rate);
            return (fields.next().is_none()
                && (44_100..=192_000).contains(&rate)
                && (1024..=8192).contains(&packet)
                && packet.is_power_of_two()
                && prefix <= rate * 2
                && trim <= rate * 3 / 4
                && carried.is_none_or(|frames| frames <= rate * 86_400))
            .then_some(Self {
                prefix,
                packet,
                prefill: 0,
                trim: Some(trim),
                carried,
                boundary: None,
            });
        }
        let prefill = fields.next()?.parse::<u64>().ok()?;
        let carried = if version == "sq2" {
            let frames = fields.next()?.parse::<u64>().ok()?;
            if frames > u64::from(rate) * 86_400
                || !(44_100..=192_000).contains(&rate)
                || !packet.is_power_of_two()
                || !(1024..=8192).contains(&packet)
                || (prefix == 0 && !(1..=2 * u64::from(rate)).contains(&prefill))
            {
                return None;
            }
            Some(frames)
        } else {
            None
        };
        let limit = 4 * u64::from(rate);
        (fields.next().is_none()
            && (prefix != 0 || prefill != 0)
            && prefix <= limit
            && prefill <= limit
            && packet <= 16384)
            .then_some(Self {
                prefix,
                packet,
                prefill,
                trim: None,
                carried,
                boundary: None,
            })
    }
}

/// An advancing, single-source ASIO stream. Its zero is measured in
/// submission time. The lyric renderer accounts for output latency once.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LyricCursor {
    pub run: u64,
    pub zero: Instant,
    pub rate: u32,
    pub latency: u64,
    pub prefix: u64,
    pub packet: u32,
    pub prefill: u64,
    pub trim: Option<u64>,
    pub carried: Option<u64>,
}

impl LyricCursor {
    /// Native ALAC queues with a missing cold start can still have an exact
    /// seek prefix. Limit inference to the observed 15-block queue and its
    /// two burst sizes. Never round partial blocks or other packet formats.
    pub(crate) fn has_standard_seek_queue(self) -> bool {
        let block = u64::from(self.rate) / 10;
        self.trim.is_none()
            && matches!(self.rate, 44_100 | 48_000)
            && self.packet == 4096
            && [15, 17, 19].contains(&(self.prefix / block))
            && self.prefix % block == 0
    }
}

#[derive(Clone, Copy)]
pub(super) struct Prefill {
    item: u64,
    rate: u32,
    packet: u32,
    frames: u64,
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
        let payload = msg.decode_format();
        let source = SourceFrames::parse(&payload, rate);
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
            source,
            // SendAgentEvent falls back to FormatText(nullptr) when the
            // optional display string is empty. Both wire encodings mean
            // "no observation", never a malformed or conflicting sq record.
            invalid_source: !matches!(payload.as_str(), "" | "format=null") && source.is_none(),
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
    pub(super) fn matches_item(self, item: u64) -> bool {
        self.before.item == item
    }

    // An sq3 is never an independent track origin. Bind it to the exact
    // boundary heard on the preceding graph, including the device session.
    fn permits_continuation(self, engine: &ExclusiveStateMachine, pid: u32,
                            sample: Sample, src: SourceFrames) -> bool {
        self.pid == pid && self.session == engine.current_intent_token
            && self.matches_item(sample.item) && sample.revision > self.latest_revision
            && sample.at > self.paused && sample.stream.media > self.before.stream.media
            && sample.stream.seek_epoch == self.before.stream.seek_epoch
            && sample.stream.rate == self.before.stream.rate && sample.stream.continuity == 1
            && src.boundary == Some((self.before.stream.media, self.tail))
            && src.carried.is_some_and(|n| {
                let minimum = self.before.submitted.saturating_sub(self.tail);
                n >= minimum && Duration::from_secs_f64((n - minimum) as f64 / f64::from(sample.stream.rate))
                    <= sample.at.saturating_duration_since(self.before.at) + FRAME_TOLERANCE
            })
    }

    fn startup_delay(self, sample: Sample, resumed: Instant) -> Option<Duration> {
        if sample.item != self.before.item
            || sample.stream.media != self.before.stream.media
            || sample.stream.seek_epoch != self.before.stream.seek_epoch
            || sample.stream.rate != self.before.stream.rate
            || (sample.tail != 0 && sample.tail != self.tail)
        {
            return None;
        }
        // Reopening the endpoint can consume part of the interval after
        // Play. It cannot erase frames from before Pause or add media time.
        let before = self.paused.checked_duration_since(self.before.at)?;
        let after = sample.at.checked_duration_since(resumed)?;
        let played = sample.since_frame(self.before.submitted)?;
        let available = before + after;
        if before.saturating_sub(played) > FRAME_TOLERANCE
            || played.saturating_sub(available) > FRAME_TOLERANCE
        {
            return None;
        }
        Some(available.saturating_sub(played))
    }

    fn consistent_with(self, first: Sample, last: Sample, resumed: Instant) -> bool {
        let (Some(initial), Some(latest)) = (
            self.startup_delay(first, resumed),
            self.startup_delay(last, resumed),
        ) else {
            return false;
        };
        if initial <= FRAME_TOLERANCE && latest <= FRAME_TOLERANCE {
            return true;
        }
        // A longer gap must precede two stable, independently advancing
        // samples. A stall between them cannot certify the reopened device.
        let Some(span) = last.at.checked_duration_since(first.at) else {
            return false;
        };
        first.stream == last.stream
            && first.latency != 0
            && first.latency == last.latency
            && span >= Duration::from_millis(80)
            && last.since_frame(first.submitted).is_some_and(|played| {
                span.abs_diff(played) <= Duration::from_millis(35)
            })
    }
}

pub(super) struct OutputRun {
    id: u64,
    first: Sample,
    last: Sample,
    // A DAC and QPC have independent oscillators. Validate local continuity
    // without discarding the opening evidence for the entire track.
    timing_reference: (Instant, u64),
    advancing: bool,
    // The first heartbeat can beat the decoder's item attribution by a
    // single scheduling interval. Keep the opening sample as proof of
    // origin independently of the current hardware feedback.
    source_origin: Option<SourceFrames>,
    verified_at: Option<Instant>,
    source_lost: bool,
    // A short, proven zero-read ASIO wait can interrupt the same measured
    // seek. This identifies the old display only, never a timing proof.
    rechecking: Option<u64>,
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
    source: Option<SourceFrames>,
    proof: Option<&'static str>,
    span_error_us: i64,
}

impl TracePoint {
    pub(super) fn advanced_from(self, previous: Self, now: Instant) -> bool {
        self.run == previous.run && self.advancing && self.at > previous.at
            && self.submitted > previous.submitted
            && now.checked_duration_since(self.at).is_some_and(|age| age <= MAX_AGE)
    }
}

impl OutputRun {
    fn stable_timing(&self) -> bool {
        let (at, frames) = self.timing_reference;
        self.last.at.checked_duration_since(at)
            .zip(self.last.since_frame(frames))
            .is_some_and(|(wall, audio)| wall.abs_diff(audio) <= Duration::from_millis(35))
    }

    fn verified_source(&self, now: Instant) -> Option<SourceFrames> {
        if self.source_lost || now.checked_duration_since(self.verified_at?)? > FRESH {
            return None;
        }
        self.source_origin
    }

    fn prefill(&self, old: Option<Prefill>, seek: Option<u64>) -> Option<Prefill> {
        let sample = self.last;
        let rate = sample.stream.rate;
        let mut prior = old.filter(|p| p.rate == rate);
        if self.verified_source(sample.at).is_some() && self.first.item == sample.item && sample.tail == 0 {
            if let Some(src) = sample.source.filter(|s| {
                s.prefill > 0 && s.packet > 1 && match seek {
                    Some(epoch) => s.prefix != 0 && epoch != 0 && epoch == sample.stream.seek_epoch,
                    None => s.prefix == 0,
                }
            }) {
                return Some(Prefill {
                    item: sample.item,
                    rate,
                    packet: src.packet,
                    frames: src.prefill,
                });
            }
        }
        // Carry a measured decoder depth only across a confirmed source
        // boundary on this uninterrupted ASIO stream.
        if self.boundary.is_some()
            && self.restored_from.is_none()
            && sample.tail != 0
            && self.used_tail == sample.tail
        {
            if let Some(p) = &mut prior {
                p.item = sample.item;
            }
        }
        prior
    }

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
            source: self.last.source,
            proof: (self.source_origin.is_some() || self.last.invalid_source).then(|| {
                if self.source_lost { "retired" }
                else if self.verified_source(self.last.at).is_none() { "pending" }
                else if self.last.source.is_none() { "missing" }
                else { "verified" }
            }),
            span_error_us: self.last.at.saturating_duration_since(self.first.at).as_micros() as i64
                - self.last.since_frame(self.first.submitted).unwrap_or_default().as_micros() as i64,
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
        if !b.advanced_from(a, now) {
            return None;
        }
        let age = now.duration_since(b.at);
        let first = !a.advancing;
        let crossed = b.natural_boundary && b.used_tail > a.used_tail && b.tail == b.used_tail;
        let prev = a.at.checked_duration_since(b.start)?;
        let span = b.at.checked_duration_since(b.start)?;
        let milestone = [1, 3, 6].into_iter().any(|sec| {
            let target = Duration::from_secs(sec);
            prev < target && span >= target
        });
        let evidence_changed = a.proof != b.proof || (b.proof.is_some()
            && (a.span_error_us.unsigned_abs() <= 35_000) != (b.span_error_us.unsigned_abs() <= 35_000));
        if !first && !crossed && !milestone && !evidence_changed
            && prev.as_secs() / 30 == span.as_secs() / 30 {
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
        let mut suffix = b.source.map_or_else(String::new, |src| {
            let mut s = format!(
                " prefix={} packet={} prefill={}",
                src.prefix, src.packet, src.prefill
            );
            if let Some(trim) = src.trim {
                s.push_str(&format!(" trim={trim}"));
            }
            if let Some(frames) = src.carried {
                s.push_str(&format!(" carried={frames}"));
            }
            if let Some((generation, tail)) = src.boundary {
                s.push_str(&format!(" prior_media={generation} prior_tail={tail}"));
            }
            s
        });
        if let Some(proof) = b.proof {
            suffix.push_str(&format!(" proof={proof} span_error_us={}", b.span_error_us));
        }
        Some(format!(
            "output run={} seek_epoch={} rate={} submitted={} tail={} latency={} age_us={} dt_us={} dframes={} span_us={} first={} crossed={}{}",
            b.run, b.seek_epoch, b.rate, b.submitted, b.tail, b.latency, age.as_micros(),
            b.at.duration_since(a.at).as_micros(), b.submitted - a.submitted, span.as_micros(),
            u8::from(first), u8::from(crossed), suffix,
        ))
    }
}

impl OutputRun {
    fn new(sample: Sample) -> Self {
        Self {
            id: NEXT_RUN.fetch_add(1, Ordering::Relaxed),
            first: sample,
            last: sample,
            timing_reference: (sample.at, sample.submitted),
            advancing: false,
            source_origin: sample.source,
            verified_at: None,
            source_lost: sample.invalid_source,
            rechecking: None,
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
        let wait = next.stream.continuity > before.stream.continuity
            && Stream { continuity: next.stream.continuity, ..before.stream } == next.stream
            && next.item == before.item && before.tail == 0 && next.tail == 0
            && before.latency == next.latency && next.stream.seek_epoch != 0;
        if wait && next.submitted == before.submitted {
            // An unchanged pre-wait QPC can round a few microseconds later
            // when converted from IPC. It cannot date the first new frame.
            return;
        }
        if next.stream != before.stream
            || next.submitted < before.submitted
            || dt > FRESH
            || (seconds - dt.as_secs_f64()).abs() > FRAME_TOLERANCE.as_secs_f64()
        {
            let mut fresh = Self::new(next);
            if wait && advanced > 0 && dt <= MAX_AGE && !next.invalid_source
                && self.stable_timing() && self.boundary.is_none() && self.changed_at.is_none()
            {
                if let Some(old) = self.verified_source(next.at)
                    .filter(|s| s.trim.is_some() && s.carried.is_some())
                {
                    // Within this same generation neither the trim nor the
                    // previous generation's carry can legitimately change.
                    fresh.source_lost |= next.source.is_some_and(|s| s != old);
                    if next.source == Some(old) && seconds <= dt.as_secs_f64() + 0.035 {
                        fresh.rechecking = Some(self.id);
                    }
                }
            }
            *self = fresh;
            return;
        }
        // Multiple callbacks in one ASIO period provide no new evidence.
        if advanced == 0 {
            return;
        }
        // Move only to the previous verified point. A sudden stall must
        // still fail even when it happens on the rollover sample.
        if before.at.saturating_duration_since(self.timing_reference.0) >= Duration::from_secs(60)
            && self.stable_timing()
        {
            self.timing_reference = (before.at, before.submitted);
        }
        // The decoder reserves a packet before publishing it to the sink.
        // A poll in that interval has valid lc1 but no optional sq payload.
        // Never refresh evidence from an empty poll. An existing origin can
        // bridge a short omission, and two matching polls can re-certify it.
        self.source_lost |= next.item != before.item || next.tail != 0
            || next.latency != before.latency || next.invalid_source;
        if let Some(src) = next.source {
            if let Some(origin) = self.source_origin {
                self.source_lost |= src != origin;
            } else {
                self.source_lost |= src.carried.is_none()
                    && next.since_frame(0).is_none_or(|t| t > Duration::from_secs(1));
                self.source_origin = Some(src);
            }
            if !self.source_lost && (before.source == Some(src) || self.verified_source(next.at).is_some()) {
                self.verified_at = Some(next.at);
            }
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
    pub(super) fn rechecking_seek(&self, pid: u32, item: u64, seek: Option<u64>,
                                  now: Instant) -> Option<u64> {
        let run = self.progress.as_ref()?;
        let epoch = run.first.stream.seek_epoch;
        (self.live_for(pid, item) && !self.output_endpoint.is_empty()
            && !run.advancing && !run.source_lost && run.first.item == item
            && seek == Some(epoch) && self.progress_seek_epoch.is_none_or(|e| e == epoch)
            && now.checked_duration_since(run.first.at)? <= MAX_AGE)
            .then_some(run.rechecking?)
    }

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
            || !proof.consistent_with(run.first, run.last, resumed)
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
        if let Some(run) = &self.progress {
            if run.last == sample {
                self.source_prefill = run.prefill(self.source_prefill, self.progress_seek_epoch);
            }
        }
    }

    pub(super) fn lyric_cursor(
        &self,
        pid: u32,
        item: u64,
        seek: Option<u64>,
        now: Instant,
    ) -> Option<LyricCursor> {
        let run = self.progress.as_ref()?;
        let first = run.first;
        let last = run.last;
        let src = run.verified_source(now)?;
        // Pause clears the live transport epoch. Only a fresh, independently
        // verified continuation may rejoin the exact seek confirmed by Apple.
        let rejoined = src.carried.is_some() && self.progress_seek_epoch.is_none();
        if !self.live_for(pid, item)
            || self.output_endpoint.is_empty()
            || !run.advancing
            || run.changed_at.is_some()
            || run.boundary.is_some()
            || run.restored_from.is_some()
            || first.item != item
            || last.item != item
            || first.stream != last.stream
            || first.tail != 0
            || last.tail != 0
            || first.latency != last.latency
            || last.latency == 0
            || now.checked_duration_since(last.at)? > FRESH
            || (!rejoined && self.progress_seek_epoch != seek)
            || seek.is_some_and(|e| e == 0 || e != last.stream.seek_epoch)
            || seek.is_some() != (src.trim.is_some() || src.prefix != 0)
            || (src.packet < 2 && src.boundary.is_none())
        {
            return None;
        }
        // An ordinary sq1 has no evidence that frames before this run still
        // belong to this song. With a carry, submitted already includes short
        // pauses. Add *only* prior generations from this same decoder.
        let frames = first.submitted.checked_add(src.carried.unwrap_or(0))?;
        let start = Duration::try_from_secs_f64(frames as f64 / f64::from(first.stream.rate)).ok()?;
        let span = last.at.checked_duration_since(first.at)?;
        if (src.carried.is_none() && start > Duration::from_secs(1))
            || start > Duration::from_secs(86_400)
            || span < Duration::from_millis(80)
            || !run.stable_timing()
        {
            return None;
        }
        let prefill = if src.trim.is_some() {
            // A measured seek is self-contained, even with no discarded
            // prefix. Don't borrow a queue depth from an earlier seek.
            0
        } else if src.boundary.is_some() {
            if seek.is_some() || !self.lyric_tail?.permits_continuation(self, pid, first, src) {
                return None;
            }
            0
        } else { match self.source_prefill {
            Some(p) if src.carried.is_some()
                && (p.item != item || p.rate != last.stream.rate || p.packet != src.packet
                    || (src.prefill != 0 && p.frames != src.prefill)) => return None,
            Some(p) if p.item == item && p.rate == last.stream.rate && p.packet == src.packet => p.frames,
            None if src.carried.is_some() => src.prefill,
            // Missing first-open evidence is distinct from conflicting
            // evidence. Do not cache the estimate as a measurement.
            None if seek.is_some() && src.prefill == 0 => 0,
            _ => return None,
        }};
        // The first sample proves which song/seek this is. Use the newest
        // accepted ASIO submission for phase, not a stopwatch started at the
        // first IPC reply. A carried frame precedes this endpoint exactly once.
        let played = last.submitted.checked_add(src.carried.unwrap_or(0))?;
        let elapsed = Duration::try_from_secs_f64(played as f64 / f64::from(last.stream.rate)).ok()?;
        let cursor = LyricCursor {
            run: run.id,
            zero: last.at.checked_sub(elapsed)?,
            rate: last.stream.rate,
            latency: last.latency,
            prefix: src.prefix,
            packet: src.packet,
            prefill,
            trim: src.trim,
            carried: src.carried,
        };
        (src.trim.is_some() || src.boundary.is_some() || prefill != 0 || cursor.has_standard_seek_queue())
            .then_some(cursor)
    }

    // Only a crossover acknowledged by both the queue and the transport can
    // identify the source of a continuing stream. Keep the original boundary
    // immutable for pause/seek proofs. Refresh only the visual clock.
    pub(super) fn gapless_cursor(
        &self, pid: u32, item: u64, epoch: u64, boundary: Instant, now: Instant,
    ) -> Option<LyricCursor> {
        let run = self.progress.as_ref()?;
        let last = run.last;
        if !self.output_endpoint.starts_with("asio:")
            || self.output_epoch(pid, item, boundary, now)? != (epoch, Some(boundary))
            || run.changed_at.is_some()
            || run.used_tail == 0
            || last.submitted <= run.used_tail
            || last.latency == 0
            || last.latency != run.first.latency
            || (last.tail != run.used_tail && !(last.tail == 0 && run.restored_from.is_some()))
            || self.progress_seek_epoch.is_some_and(|e| e != last.stream.seek_epoch)
        {
            return None;
        }
        let played = last.since_frame(run.used_tail)?;
        if last.at.checked_duration_since(boundary)?.abs_diff(played) > FRAME_TOLERANCE {
            return None;
        }
        Some(LyricCursor {
            run: run.id,
            zero: last.at.checked_sub(played)?,
            rate: last.stream.rate,
            latency: last.latency,
            prefix: 0, packet: 0, prefill: 0, trim: None, carried: None,
        })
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
            source: None,
            invalid_source: false,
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
            source: None,
            invalid_source: false,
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

    #[test]
    fn gapless_cursor_refreshes_from_submitted_frames_without_moving_the_proven_boundary() {
        let (mut sm, proof, _) = paused_engine();
        sm.output_endpoint = "asio:mock".into();
        let run = sm.progress.as_mut().unwrap();
        let boundary = run.boundary.unwrap();
        let epoch = run.id;
        // A new callback measures 1.005 s since the last one for a second
        // of frames. Use that new phase without changing the pause proof.
        let now = run.last.at + millis(1005);
        run.accept(Sample { at: now, submitted: run.last.submitted + 48000, ..run.last });
        let cursor = sm.gapless_cursor(7, 9, epoch, boundary, now).unwrap();
        assert_eq!(cursor.zero, boundary + millis(5));
        assert_eq!(cursor.latency, proof.before.latency);
        assert_eq!(sm.progress.as_ref().unwrap().boundary, Some(boundary));
        assert!(sm.gapless_cursor(7, 8, epoch, boundary, now).is_none());
        assert!(sm.gapless_cursor(7, 9, epoch + 1, boundary, now).is_none());
        assert!(sm.gapless_cursor(7, 9, epoch, boundary + millis(1), now).is_none());
        assert!(sm.gapless_cursor(7, 9, epoch, boundary, now + FRESH + millis(1)).is_none());
        sm.progress.as_mut().unwrap().last.tail += 1;
        assert!(sm.gapless_cursor(7, 9, epoch, boundary, now).is_none());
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
    fn gapless_resume_proof_excludes_device_startup_and_uses_the_next_real_tail() {
        let (mut sm, saved, _) = paused_engine();
        let paused = saved.paused + millis(200);
        let proof = sm
            .pause_proof(7, 9, saved.epoch, saved.paused - millis(30_000), paused)
            .unwrap();
        let resumed = paused + millis(600_000);
        let (mut first, mut last) = resume_samples(&mut sm, proof, resumed);
        for sample in [&mut first, &mut last] {
            sample.submitted += 9600; // 200 ms between the last sample and Pause
            sample.at += millis(450); // reopening the device submitted no media
        }
        let mut run = OutputRun::new(first);
        run.accept(last);
        sm.progress = Some(run);
        let (epoch, boundary) = sm.resume_proof(proof, resumed, last.at).unwrap();
        assert_eq!(last.at.duration_since(boundary), millis(30_500));
        assert!(sm.pause_proof(7, 9, epoch, boundary, last.at).is_some());

        let revision = sm.enqueue_transport(ExclusiveTransportEvent::PlaybackState {
            playing: true,
            queue_item: 10,
        });
        let successor = Sample {
            item: 10,
            revision,
            at: last.at + millis(250),
            submitted: last.submitted + 12000,
            tail: last.submitted + 2400,
            ..last
        };
        sm.progress.as_mut().unwrap().accept(successor);
        assert_eq!(
            sm.output_epoch(7, 10, resumed, successor.at),
            Some((epoch, Some(last.at + millis(50))))
        );
        assert!(sm.resume_proof(proof, resumed, successor.at).is_none());
    }

    #[test]
    fn gapless_resume_proof_requires_a_stable_same_media_restart_after_a_delay() {
        let (mut sm, saved, _) = paused_engine();
        let paused = saved.paused + millis(300);
        let proof = sm
            .pause_proof(7, 9, saved.epoch, saved.paused - millis(30_000), paused)
            .unwrap();
        let resumed = paused + millis(20_000);
        let (mut first, mut last) = resume_samples(&mut sm, proof, resumed);
        for sample in [&mut first, &mut last] {
            sample.submitted += 14400;
            sample.at += millis(450);
        }
        assert!(proof.consistent_with(first, last, resumed));
        for change in [
            (|s: &mut Sample| s.stream.media += 1) as fn(&mut Sample),
            |s| s.stream.seek_epoch += 1,
            |s| s.item += 1,
            |s| s.latency = 0,
            |s| s.submitted -= 9600, // missing pre-pause frames
            |s| s.submitted += 28800, // more frames than active time
        ] {
            let (mut a, mut b) = (first, last);
            change(&mut a);
            change(&mut b);
            assert!(!proof.consistent_with(a, b, resumed));
        }
        for change in [
            (|s: &mut Sample| s.latency += 1) as fn(&mut Sample),
            |s| s.stream.continuity += 1,
            |s| s.submitted -= 2400, // 50 ms of missing audio between samples
            |s| {
                s.at -= millis(200);
                s.submitted -= 9600;
            },
        ] {
            let mut b = last;
            change(&mut b);
            assert!(!proof.consistent_with(first, b, resumed));
        }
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
    fn lyric_cursor_extension_is_optional_and_does_not_replace_audio_format() {
        let mut sm = engine();
        let mut m = message(&sm);
        let at = Instant::now();
        for text in [
            "",
            "24-bit",
            "sq1:1",
            "sq1:0:4096:0",
            "sq1:-1:4096:0",
            "sq1:999999:4096:0",
            "sq1:1:4096:1:1",
        ] {
            m.format = encode_utf16_fixed_buf(text);
            let s = Sample::from_wire(&m, 9, at, query_qpc(), query_qpc_freq()).unwrap();
            assert!(s.source.is_none());
            assert_eq!(s.invalid_source, !matches!(text, "" | "format=null"));
        }
        for missing in ["", "format=null"] {
            m.format = encode_utf16_fixed_buf(missing);
            let s = Sample::from_wire(&m, 9, at, query_qpc(), query_qpc_freq()).unwrap();
            assert!(s.source.is_none() && !s.invalid_source);
        }
        m.format = encode_utf16_fixed_buf("sq1:0:4096:144000");
        let before = sm.snapshot().format_text;
        assert!(!sm.on_agent_message(&m));
        assert_eq!(sm.snapshot().format_text, before);
        assert_eq!(sm.progress.unwrap().last.source.unwrap().prefill, 144000);
    }

    #[test]
    fn lyric_cursor_sq4_validates_trim_without_reinterpreting_legacy_queue_depth() {
        for text in [
            "sq4:0:4096",
            "sq4:0:4096:",
            "sq4:0:4096:-1",
            "sq4:0:4096:0:",
            "sq4:0:4096:0:1:2",
            "sq4:0:4096:0:3810240001",
            "sq4:88201:4096:0",
            "sq4:0:4096:33076",
            "sq4:0:4095:0",
            "sq4:0:512:0",
            "sq4:0:16384:0",
        ] {
            assert!(SourceFrames::parse(text, 44100).is_none(), "{text}");
        }
        for rate in [44099, 192001] {
            assert!(SourceFrames::parse("sq4:0:4096:0", rate).is_none());
        }
        let start = SourceFrames::parse("sq4:0:1024:0", 192000).unwrap();
        assert_eq!((start.trim, start.prefill, start.carried), (Some(0), 0, None));
        let edge = SourceFrames::parse("sq4:88200:8192:33075:0", 44100).unwrap();
        assert_eq!((edge.trim, edge.prefill, edge.carried), (Some(33075), 0, Some(0)));
        let legacy = SourceFrames::parse("sq1:88200:8192:33075", 44100).unwrap();
        assert_eq!((legacy.trim, legacy.prefill), (None, 33075));
    }

    #[test]
    fn lyric_cursor_sq4_requires_two_matching_observations_and_the_active_seek() {
        let t = Instant::now();
        let mut sm = engine();
        sm.output_endpoint = "asio:mock".into();
        sm.progress_seek_epoch = Some(41);
        let beat = |ms, text: &str| {
            let mut s = sample(t, ms, 9, 0);
            s.stream.seek_epoch = 41;
            s.stream.rate = 176400;
            s.submitted = ms * 176400 / 1000;
            s.source = SourceFrames::parse(text, s.stream.rate);
            s
        };
        let origin = "sq4:0:4096:78656";
        let now = t + millis(550);
        let mut run = OutputRun::new(beat(100, ""));
        run.accept(beat(300, origin));
        assert!(run.verified_source(now).is_none());
        run.accept(beat(550, origin));
        assert!(run.prefill(None, Some(41)).is_none());
        sm.progress = Some(run);
        // Stale queue depth is neither a prerequisite nor an input to sq4.
        sm.source_prefill = Some(Prefill { item: 8, rate: 176400, packet: 1024, frames: 264600 });
        let cursor = sm.lyric_cursor(7, 9, Some(41), now).unwrap();
        assert_eq!((cursor.trim, cursor.prefill, cursor.zero), (Some(78656), 0, t));
        assert!(sm.lyric_cursor(7, 9, None, now).is_none());
        assert!(sm.lyric_cursor(7, 9, Some(42), now).is_none());
        assert!(sm.lyric_cursor(7, 8, Some(41), now).is_none());
        assert!(sm.lyric_cursor(7, 9, Some(41), now + FRESH + millis(1)).is_none());
        sm.output_endpoint.clear();
        assert!(sm.lyric_cursor(7, 9, Some(41), now).is_none());
        sm.output_endpoint = "asio:mock".into();
        sm.progress.as_mut().unwrap().accept(beat(750, "sq4:0:4096:78657"));
        assert!(sm.lyric_cursor(7, 9, Some(41), t + millis(750)).is_none());
    }

    #[test]
    fn lyric_cursor_sq4_resume_counts_previous_generations_once_and_never_becomes_cold() {
        let t = Instant::now() + Duration::from_secs(600);
        let mut sm = engine();
        sm.output_endpoint = "asio:mock".into();
        let now = t + millis(500);
        for (text, carried) in [
            ("sq4:35280:4096:87142", None),
            ("sq4:35280:4096:87142:0", Some(0u64)),
            ("sq4:35280:4096:87142:1764000", Some(10)),
        ] {
            let beat = |ms| {
                let mut s = sample(t, ms, 9, 0);
                s.stream.seek_epoch = 41;
                s.stream.rate = 176400;
                s.submitted = ms * 176400 / 1000;
                s.source = SourceFrames::parse(text, s.stream.rate);
                s
            };
            let mut run = OutputRun::new(beat(250));
            run.accept(beat(500));
            sm.progress = Some(run);
            assert!(sm.lyric_cursor(7, 9, None, now).is_none());
            assert!(sm.lyric_cursor(7, 9, Some(42), now).is_none());
            let result = sm.lyric_cursor(7, 9, Some(41), now);
            assert_eq!(result.is_some(), carried.is_some());
            if let Some(seconds) = carried {
                let c = result.unwrap();
                assert_eq!(c.zero, t - Duration::from_secs(seconds));
                assert_eq!((c.trim, c.prefix, c.prefill), (Some(87142), 35280, 0));
            }
        }
    }

    #[test]
    fn lyric_cursor_continuation_crosses_long_and_short_pauses_exactly_once() {
        let t = Instant::now();
        let mut sm = engine();
        sm.output_endpoint = "asio:mock".into();
        let make = |media, carried: u64, submitted, at, count: u64, latency| {
            let mut s = sample(t, at, 9, 0);
            s.stream.media = media;
            s.stream.seek_epoch = 275; // belongs to a previous song
            s.stream.rate = 44100;
            s.submitted = submitted;
            s.latency = latency;
            s.source = SourceFrames::parse(&format!("sq2:0:4096:66150:{carried}"), 44100);
            let mut run = OutputRun::new(s);
            s.at += millis(100);
            s.submitted += count;
            run.accept(s);
            run
        };
        // At 44.1 kHz, a 512-frame period is slightly longer than 11 ms.
        // The second run shares the previous media counter. Only the third
        // run starts a new decoder generation and gets a larger carry.
        for (media, prior, submitted, at) in [
            (24, 943711u64, 20480u64, 768000),
            (24, 943711, 966144, 792000),
            (25, 2190741, 13824, 841000),
        ] {
            let run = make(media, prior, submitted, at, 4608, 551);
            let now = run.last.at;
            sm.progress = Some(run);
            let c = sm.lyric_cursor(7, 9, None, now).unwrap();
            assert_eq!(c.carried, Some(prior));
            assert_eq!(c.latency, 551);
            let frames = (now.duration_since(c.zero).as_secs_f64() * 44100.).round();
            assert_eq!(frames, (prior + submitted + 4608) as f64);
            assert!(sm.lyric_cursor(7, 8, None, now).is_none());
            assert!(sm.lyric_cursor(7, 9, Some(275), now).is_none());
            assert!(sm.lyric_cursor(7, 9, None, now + FRESH + millis(1)).is_none());
        }
        // Malformed or changing evidence must not authorize a middle-of-run clock.
        for src in ["sq1:0:4096:66150", "sq2:0:4096:66150:943712", "sq2:bad"] {
            let mut run = make(24, 943711, 966144, 792000, 4608, 551);
            let mut next = run.last;
            next.at += millis(100);
            next.submitted += 4608;
            next.source = SourceFrames::parse(src, 44100);
            next.invalid_source = next.source.is_none();
            run.accept(next);
            sm.progress = Some(run);
            assert!(sm.lyric_cursor(7, 9, None, next.at).is_none());
        }
    }

    #[test]
    fn lyric_cursor_tracks_a_long_running_dac_but_rejects_a_sudden_stall() {
        let t = Instant::now();
        let mut sm = engine();
        sm.output_endpoint = "asio:mock".into();
        for slow in [false, true] {
            let sample_at = |seconds: u64| {
                let mut s = sample(t, seconds * 1000, 9, 0);
                s.source = SourceFrames::parse("sq2:0:4096:144000:0", s.stream.rate);
                // A stable relative clock error of 40 ppm accumulates
                // 72 ms over a half-hour, with no missing audio.
                let drift = Duration::from_micros(40 * seconds);
                s.at = if slow { s.at + drift } else { s.at - drift };
                s
            };
            sm.progress = Some(OutputRun::new(sample_at(0)));
            for seconds in 1..=1800 {
                let next = sample_at(seconds);
                sm.progress.as_mut().unwrap().accept(next);
                let c = sm.lyric_cursor(7, 9, None, next.at).unwrap();
                assert_eq!(next.at.duration_since(c.zero), Duration::from_secs(seconds));
            }
            for seconds in 1801..=1806 {
                let mut next = sample_at(seconds);
                next.at += millis(75);
                sm.progress.as_mut().unwrap().accept(next);
                assert!(sm.lyric_cursor(7, 9, None, next.at).is_none());
            }
        }
    }

    #[test]
    fn lyric_cursor_176k_survives_a_missing_decoder_snapshot_at_261_seconds() {
        let t = Instant::now();
        let mut sm = engine();
        sm.output_endpoint = "asio:mock".into();
        let beat = |ms: u64| {
            let mut s = sample(t, ms, 9, 0);
            s.stream.rate = 176400;
            s.stream.media = 6;
            s.latency = 2205;
            // Reproduce the observed 2,048-frame driver cadence and the
            // two previous generations, including the intervening short pause.
            s.submitted = 2048 * (1 + ms * 176400 / 2_048_000);
            s.source = SourceFrames::parse("sq2:0:4096:264600:4658872", s.stream.rate);
            s
        };
        sm.progress = Some(OutputRun::new(beat(0)));
        let mut trace = ProgressTrace::default();
        for ms in (100..=333500).step_by(100) {
            let mut s = beat(ms);
            if ms == 261300 {
                let mut wire = message(&sm);
                wire.format = encode_utf16_fixed_buf("format=null");
                let update = Sample::from_wire(&wire, 9, s.at, query_qpc(), query_qpc_freq()).unwrap();
                s.source = update.source;
                s.invalid_source = update.invalid_source;
            }
            let line = trace_step(&mut trace, sm.progress.as_mut().unwrap(), s);
            if ms == 261300 { assert!(line.as_ref().is_some_and(|l| l.contains("proof=missing"))); }
            if ms == 261400 { assert!(line.as_ref().is_some_and(|l| l.contains("proof=verified"))); }
            let cursor = sm.lyric_cursor(7, 9, None, s.at).unwrap();
            let played = s.at.duration_since(cursor.zero).as_secs_f64();
            assert!((played - (s.submitted + 4658872) as f64 / 176400.).abs() < 1e-6);
        }
        // Retire even a previously valid projection if the decoder stops
        // attesting it. An exact pair must re-establish it after that.
        for ms in [334500, 335500, 336500] {
            sm.progress.as_mut().unwrap().accept(Sample {source: None, ..beat(ms)});
        }
        assert!(sm.lyric_cursor(7, 9, None, t + millis(336500)).is_none());
        sm.progress.as_mut().unwrap().accept(beat(336600));
        assert!(sm.lyric_cursor(7, 9, None, t + millis(336600)).is_none());
        sm.progress.as_mut().unwrap().accept(beat(336700));
        assert!(sm.lyric_cursor(7, 9, None, t + millis(336700)).is_some());
        let mut stale = beat(336800);
        stale.source = None;
        sm.progress.as_mut().unwrap().accept(stale);
        let mut changed = beat(336900);
        changed.source.as_mut().unwrap().carried = Some(4658873);
        sm.progress.as_mut().unwrap().accept(changed);
        for ms in [337000, 337100] { sm.progress.as_mut().unwrap().accept(beat(ms)); }
        assert!(sm.lyric_cursor(7, 9, None, t + millis(337100)).is_none());
    }

    #[test]
    fn lyric_cursor_gapless_restart_requires_the_original_consumed_boundary() {
        for value in ["sq3:0:480000:1440001", "sq3:12:0:1440001", "sq3:12:480000:0",
                      "sq3:12:480000:1440001:", "sq3:12:480000:4147200001"] {
            assert!(SourceFrames::parse(value, 48000).is_none());
        }
        let (mut sm, proof, resumed) = paused_engine();
        sm.output_endpoint = "asio:mock".into();
        sm.lyric_tail = Some(proof);
        sm.enqueue_transport(ExclusiveTransportEvent::PlayPause);
        sm.enqueue_transport(ExclusiveTransportEvent::PlaybackState {playing: false, queue_item: 9});
        sm.enqueue_transport(ExclusiveTransportEvent::PlayPause);
        let rev = sm.enqueue_transport(ExclusiveTransportEvent::PlaybackState {playing: true, queue_item: 9});
        let make = |media, value: &str| {
            let mut s = Sample {
                at: resumed + millis(200), tail: 0, submitted: 4800, revision: rev,
                source: SourceFrames::parse(value, 48000),
                ..proof.before
            };
            s.stream.media = media;
            let mut run = OutputRun::new(s);
            s.at += millis(100);
            s.submitted += 4800;
            run.accept(s);
            run
        };
        let now = resumed + millis(300);
        for (media, value) in [(12, "sq3:12:480000:1440001"), (13, "sq3:11:480000:1440001"),
            (13, "sq3:12:480001:1440001"), (13, "sq3:12:480000:1439999"), (13, "sq3:12:480000:2999999")] {
            sm.progress = Some(make(media, value));
            assert!(sm.lyric_cursor(7, 9, None, now).is_none());
        }
        for (media, carried) in [(13, 1440000), (14, 1600000)] {
            sm.progress = Some(make(media, &format!("sq3:12:480000:{carried}")));
            let c = sm.lyric_cursor(7, 9, None, now).unwrap();
            assert_eq!((c.carried, c.prefill, c.packet), (Some(carried), 0, 0));
            assert!((now.duration_since(c.zero).as_secs_f64() - carried as f64 / 48000. - 0.2).abs() < 1e-6);
            assert!(sm.lyric_cursor(7, 9, Some(8), now).is_none());
            assert!(sm.resume_proof(proof, resumed, now).is_none());
        }
        sm.lyric_tail = None;
        assert!(sm.lyric_cursor(7, 9, None, now).is_none());
        for ev in [ExclusiveTransportEvent::SeekBegin, ExclusiveTransportEvent::SkipArm,
                   ExclusiveTransportEvent::PlaybackUnavailable, ExclusiveTransportEvent::SelectionArm,
                   ExclusiveTransportEvent::PlaybackState {playing: true, queue_item: 10}] {
            sm.lyric_tail = Some(proof);
            sm.enqueue_transport(ev);
            assert!(sm.lyric_tail.is_none());
        }
    }

    #[test]
    fn lyric_cursor_rechecks_the_same_seek_after_three_silent_asio_periods() {
        let t = Instant::now() + Duration::from_secs(120);
        let mut sm = engine();
        sm.output_endpoint = "asio:mock".into();
        let mut s = sample(t, 900, 9, 0);
        s.stream.rate = 44100;
        s.stream.seek_epoch = 92;
        s.submitted = 39690;
        s.latency = 551;
        s.source = SourceFrames::parse("sq4:83790:4096:23241:408576", 44100);
        let mut run = OutputRun::new(s);
        s.at += millis(100);
        s.submitted += 4410;
        run.accept(s);
        let previous = run.id;
        let mut resumed = s;
        resumed.stream.continuity = 1538;
        resumed.at += Duration::from_micros(1);
        run.accept(resumed);
        assert_eq!(run.id, previous);
        let wait = Duration::from_secs_f64(1536.0 / 44100.0);
        resumed.at = s.at + millis(100) + wait;
        resumed.submitted += 4410;
        run.accept(resumed);
        assert_ne!(run.id, previous);
        sm.progress = Some(run);
        let now = resumed.at;
        assert_eq!(sm.rechecking_seek(7, 9, Some(92), now), Some(previous));
        assert_eq!(sm.rechecking_seek(7, 9, Some(91), now), None);
        assert_eq!(sm.rechecking_seek(7, 8, Some(92), now), None);
        assert_eq!(sm.rechecking_seek(7, 9, Some(92), now + millis(451)), None);
        assert!(sm.lyric_cursor(7, 9, Some(92), now).is_none());
        resumed.at += millis(100);
        resumed.submitted += 4410;
        sm.progress.as_mut().unwrap().accept(resumed);
        assert!(sm.rechecking_seek(7, 9, Some(92), resumed.at).is_none());
        let c = sm.lyric_cursor(7, 9, Some(92), resumed.at).unwrap();
        assert_eq!(c.trim, Some(23241));
        assert_eq!(c.carried, Some(408576));
        let played = resumed.at.duration_since(c.zero).as_secs_f64();
        assert!((played - (52920.0 + 408576.0) / 44100.0).abs() < 1e-8);
        // A contradictory carry in the very same generation cannot become
        // valid by repeating it on the next heartbeat.
        resumed.stream.continuity += 513;
        resumed.source.as_mut().unwrap().carried = Some(408577);
        for _ in 0..2 {
            resumed.at += millis(100);
            resumed.submitted += 4410;
            sm.progress.as_mut().unwrap().accept(resumed);
            assert!(sm.rechecking_seek(7, 9, Some(92), resumed.at).is_none());
            assert!(sm.lyric_cursor(7, 9, Some(92), resumed.at).is_none());
        }
    }

    #[test]
    fn lyric_cursor_rejoins_only_verified_seek_after_playback_revision_change() {
        let t = Instant::now();
        let mut sm = engine();
        sm.output_endpoint = "asio:mock".into();
        let mut s = sample(t, 250, 9, 0);
        s.stream.seek_epoch = 41;
        s.source = SourceFrames::parse("sq2:163200:4096:144000:96000", 96000);
        let mut run = OutputRun::new(s);
        s.at += millis(100);
        s.submitted += 9600;
        run.accept(s);
        sm.progress = Some(run);
        let now = s.at;
        assert!(sm.lyric_cursor(7, 9, None, now).is_none());
        assert!(sm.lyric_cursor(7, 9, Some(42), now).is_none());
        let c = sm.lyric_cursor(7, 9, Some(41), now).unwrap();
        assert_eq!((c.prefix, c.prefill, c.carried), (163200, 144000, Some(96000)));
        assert_eq!(now.duration_since(c.zero), millis(1350));
        sm.progress_seek_epoch = Some(42);
        assert!(sm.lyric_cursor(7, 9, Some(41), now).is_none());
        sm.progress_seek_epoch = None;
        sm.source_prefill = Some(Prefill { item: 9, rate: 96000, packet: 4096, frames: 96001 });
        assert!(sm.lyric_cursor(7, 9, Some(41), now).is_none());
        sm.source_prefill = None;
        sm.progress.as_mut().unwrap().boundary = Some(t);
        assert!(sm.lyric_cursor(7, 9, Some(41), now).is_none());
        for text in ["sq2:0:4096:66150", "sq2:0:0:66150:0", "sq2:0:4096:0:100",
                     "sq2:0:4096:66150:-1", "sq2:0:4096:66150:4000000000",
                     "sq2:0:4096:66150:0:123", "sq3:0:4096:66150:0"] {
            assert!(SourceFrames::parse(text, 44100).is_none(), "{text}");
        }
        assert_eq!(SourceFrames::parse("sq2:0:4096:66150:0", 44100).unwrap().carried, Some(0));
    }

    #[test]
    fn lyric_cursor_needs_same_rate_item_and_advancing_continuous_epoch() {
        let start = Instant::now();
        let mut sm = engine();
        sm.output_endpoint = "asio:mock".into();
        let mut cold = sample(start, 250, 9, 0);
        cold.source = Some(SourceFrames {
            prefix: 0,
            packet: 4096,
            prefill: 144000,
            trim: None,
            carried: None,
            boundary: None,
        });
        let mut run = OutputRun::new(cold);
        assert!(run.prefill(None, None).is_none());
        run.accept(Sample {
            source: cold.source,
            ..sample(start, 500, 9, 0)
        });
        sm.source_prefill = run.prefill(None, None);
        sm.progress = Some(run);
        assert_eq!(
            sm.lyric_cursor(7, 9, None, start + millis(500))
                .unwrap()
                .zero,
            start
        );
        let epoch = sm.enqueue_transport(ExclusiveTransportEvent::SeekBegin);
        assert_eq!(
            epoch,
            sm.enqueue_transport(ExclusiveTransportEvent::SeekCommit)
        );
        let next = |ms| {
            let mut s = sample(start, ms, 9, 0);
            s.stream.seek_epoch = epoch;
            s.source = Some(SourceFrames {
                prefix: 144000,
                packet: 4096,
                prefill: 0,
                trim: None,
                carried: None,
                boundary: None,
            });
            s
        };
        let now = start + millis(500);
        sm.progress = Some(OutputRun::new(next(250)));
        assert!(sm.lyric_cursor(7, 9, Some(epoch), now).is_none());
        sm.progress.as_mut().unwrap().accept(next(500));
        assert_eq!(
            sm.lyric_cursor(7, 9, Some(epoch), now).unwrap().prefill,
            144000
        );
        assert!(sm.lyric_cursor(7, 9, Some(epoch + 1), now).is_none());
        assert!(sm.lyric_cursor(17, 9, Some(epoch), now).is_none());
        assert!(sm.lyric_cursor(7, 8, Some(epoch), now).is_none());
        assert!(sm
            .lyric_cursor(7, 9, Some(epoch), now + FRESH + millis(1))
            .is_none());
        sm.source_prefill.as_mut().unwrap().rate = 48000;
        assert!(sm.lyric_cursor(7, 9, Some(epoch), now).is_none());
        sm.source_prefill.as_mut().unwrap().rate = 96000;
        sm.progress.as_mut().unwrap().accept(Sample {
            source: None,
            ..next(750)
        });
        assert!(sm.lyric_cursor(7, 9, Some(epoch), now + millis(250)).is_some());
        sm.progress.as_mut().unwrap().accept(Sample {
            source: None,
            ..next(2900)
        });
        assert!(sm
            .lyric_cursor(7, 9, Some(epoch), now + millis(2400))
            .is_none());
        sm.on_agent_disconnected();
        assert!(sm.source_prefill.is_none());
    }

    #[test]
    fn lyric_cursor_missing_depth_still_requires_the_live_verified_seek() {
        let at = Instant::now();
        let mut sm = engine();
        sm.output_endpoint = "asio:test".into();
        let epoch = sm.enqueue_transport(ExclusiveTransportEvent::SeekBegin);
        sm.enqueue_transport(ExclusiveTransportEvent::SeekCommit);
        let frame = |ms| {
            let mut s = sample(at, ms, 9, 0);
            s.stream.seek_epoch = epoch;
            s.stream.rate = 44100;
            s.submitted = ms * 441 / 10;
            s.source = Some(SourceFrames { prefix: 83790, packet: 4096, prefill: 0, trim: None, carried: None, boundary: None });
            s
        };
        let now = at + millis(500);
        sm.progress = Some(OutputRun::new(frame(250)));
        assert!(sm.lyric_cursor(7, 9, Some(epoch), now).is_none());
        sm.progress.as_mut().unwrap().accept(frame(500));
        assert_eq!(sm.lyric_cursor(7, 9, Some(epoch), now).unwrap().prefill, 0);
        assert!(sm.source_prefill.is_none());
        assert!(sm.lyric_cursor(7, 9, None, now).is_none());
        assert!(sm.lyric_cursor(7, 9, Some(epoch + 1), now).is_none());
        assert!(sm.lyric_cursor(7, 8, Some(epoch), now).is_none());
        sm.source_prefill = Some(Prefill { item: 8, rate: 44100, packet: 4096, frames: 66150 });
        assert!(sm.lyric_cursor(7, 9, Some(epoch), now).is_none());
    }

    #[test]
    fn lyric_cursor_accepts_delayed_attribution_but_drops_changed_measurements() {
        let at = Instant::now();
        let mut sm = engine();
        sm.output_endpoint = "asio:test".into();
        let epoch = sm.enqueue_transport(ExclusiveTransportEvent::SeekBegin);
        sm.enqueue_transport(ExclusiveTransportEvent::SeekCommit);
        let heartbeat = |ms, prefix| {
            let mut s = sample(at, ms, 9, 0);
            s.stream.seek_epoch = epoch;
            s.source = (prefix != 0).then_some(SourceFrames { prefix, packet: 4096, prefill: 144000, trim: None, carried: None, boundary: None });
            s
        };
        let mut run = OutputRun::new(heartbeat(150, 0));
        run.accept(heartbeat(400, 163200));
        assert!(run.prefill(None, Some(epoch)).is_none());
        run.accept(heartbeat(650, 163200));
        assert!(run.prefill(None, Some(epoch + 1)).is_none());
        sm.source_prefill = run.prefill(None, Some(epoch));
        sm.progress = Some(run);
        let cursor = sm.lyric_cursor(7, 9, Some(epoch), at + millis(650)).unwrap();
        assert_eq!((cursor.zero, cursor.prefill, cursor.prefix), (at, 144000, 163200));
        let run = sm.progress.as_mut().unwrap();
        run.accept(heartbeat(900, 144000));
        run.accept(heartbeat(1150, 144000));
        assert!(sm.lyric_cursor(7, 9, Some(epoch), at + millis(1150)).is_none());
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
