//! A manual seek has two separate acknowledgements. A currentTime event can
//! precede the command reply, and old events can still follow both. These
//! deadlines bound event arbitration only. They never offset the playhead.
use super::*;

static NEXT_SEEK: AtomicU64 = AtomicU64::new(1);
const UI_WAIT: Duration = Duration::from_millis(1600);
const RPC_WAIT: Duration = Duration::from_millis(2400);
#[cfg(target_os = "windows")]
pub(super) const CONTROL_TIMEOUT: Duration = Duration::from_secs(15);
const OLD_EVENT_WINDOW: Duration = Duration::from_millis(1200);
const POSITION_SLOP: f64 = 0.35;

#[derive(Default)]
struct SeekOrder {
    latest: AtomicU64,
    claimed: AtomicU64,
}

static UI_ORDER: SeekOrder = SeekOrder {
    latest: AtomicU64::new(0),
    claimed: AtomicU64::new(0),
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Song {
    agent: Option<u32>,
    client: u32,
    item: Option<u64>,
    track_start: Option<Instant>,
    command: u64,
}

impl Song {
    fn of(s: &SharedSnapshot) -> Self {
        Self {
            agent: s.agent_pid,
            client: s.client_id,
            item: s.pqi_id,
            track_start: s.track_started_at,
            command: s.cmd_epoch,
        }
    }

    fn identified(self) -> bool {
        self.agent.is_some_and(|pid| pid != 0) && self.item.is_some_and(|id| id != 0)
    }
}

#[derive(Clone, Copy, Debug)]
enum Binding {
    External,
    Unavailable,
    Agent { song: Song, staged: bool },
}

/// A single UI drag, ordered before any asynchronous dispatch. No snapshot
/// lock or mutable state is retained across the blocking worker boundary.
#[derive(Clone, Copy, Debug)]
pub struct SeekIntent {
    id: u64,
    target: f64,
    requested: Instant,
    binding: Binding,
}

impl SeekIntent {
    fn issue(target: f64, now: Instant, order: &SeekOrder) -> Self {
        let id = NEXT_SEEK.fetch_add(1, Ordering::Relaxed);
        order.latest.fetch_max(id, Ordering::AcqRel);
        Self {
            id,
            target,
            requested: now,
            binding: Binding::Unavailable,
        }
    }

    fn bind(&mut self, snap: &SharedSnapshot, staged: bool) {
        self.binding = if snap.active {
            Binding::Agent {
                song: Song::of(snap),
                staged,
            }
        } else if snap.connected {
            Binding::Unavailable
        } else {
            Binding::External
        };
    }

    fn latest(self, order: &SeekOrder) -> bool {
        self.id == order.latest.load(Ordering::Acquire)
    }

    pub fn is_current(self) -> bool {
        self.latest(&UI_ORDER) && self.requested.elapsed() < UI_WAIT
    }

    pub fn requires_agent(self) -> bool {
        !matches!(self.binding, Binding::External)
    }

    fn clock(self, snap: &SharedSnapshot, order: &SeekOrder, now: Instant) -> Option<f64> {
        let Binding::Agent { song, .. } = self.binding else {
            return None;
        };
        let s = snap.manual_seek?;
        if !snap.connected
            || !song.identified()
            || s.song != song
            || !s.same_item(snap)
            || s.id != self.id
            || !self.latest(order)
            || now >= s.expires
            || !matches!(snap.status.as_str(), "Playing" | "Paused")
        {
            return None;
        }
        Some(if s.observed.is_some() || s.phase == Phase::Confirmed {
            snap.current_position_sec()
        } else {
            s.target
        })
    }

    pub fn position(self) -> Option<f64> {
        let snap = SHARED.try_read().ok()?;
        self.clock(&snap, &UI_ORDER, Instant::now())
    }
}

pub fn notify_optimistic_seek(pos_sec: f64) -> Option<SeekIntent> {
    if !pos_sec.is_finite() {
        return None;
    }
    let now = Instant::now();
    let mut intent = SeekIntent::issue(pos_sec.max(0.0), now, &UI_ORDER);
    clear_optimistic_pause_atomic();
    let mut snap = match SHARED.try_write() {
        Ok(s) => s,
        Err(TryLockError::WouldBlock) => {
            // A reader can still provide a binding. With a writer in flight
            // we cannot safely guess a song, reconnect, or fall back to SMTC.
            if let Ok(s) = SHARED.try_read() {
                intent.bind(&s, false);
            }
            return Some(intent);
        }
        Err(TryLockError::Poisoned(p)) => {
            report_shared_poison_once("notify_optimistic_seek");
            p.into_inner()
        }
    };
    intent.bind(&snap, true);
    if snap.active && intent.latest(&UI_ORDER) {
        snap.stage_seek_with_id(intent.id, intent.target, now);
        bump_state_seq();
    }
    Some(intent)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Staged,
    Queued,
    Sent,
    Confirmed,
}

// Keep a few dispatched origins and destinations in case several drags
// finish before the oldest callback arrives. Never extend their deadlines.
const MAX_PREVIOUS_SEEKS: usize = 4;

#[derive(Clone, Copy, Debug)]
struct PreviousSeek {
    from: f64,
    target: f64,
    advancing: bool,
    requested: Instant,
    expires: Instant,
}

impl PreviousSeek {
    fn matches(self, t: f64, now: Instant) -> bool {
        let elapsed = if self.advancing {
            now.saturating_duration_since(self.requested).as_secs_f64()
        } else {
            0.0
        };
        now < self.expires
            && [self.from, self.target].into_iter().any(|position| {
                (position - POSITION_SLOP..=position + elapsed + POSITION_SLOP).contains(&t)
            })
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ManualSeek {
    id: u64,
    song: Song,
    target: f64,
    previous: [Option<PreviousSeek>; MAX_PREVIOUS_SEEKS],
    from: f64,
    advancing: bool,
    requested: Instant,
    expires: Instant,
    phase: Phase,
    // The transport floor advances independently of the exact command echo.
    observed: Option<f64>,
    // Only accepted, continuously playing callbacks can repeat a PLL sample.
    // A target, an RPC acknowledgement or a paused time is not a sample.
    last_playing_sample: Option<f64>,
    logged_repeat: bool,
    logged_progress: bool,
    ui_ordered: bool,
}

pub(super) struct SeekClockNote {
    pub(super) kind: &'static str,
    pub(super) current_ms: u64,
    pub(super) after_confirm_ms: u128,
    pub(super) target_delta_ms: i64,
    pub(super) projected_delta_ms: i64,
}

fn same_playing_sample(a: f64, b: f64) -> bool {
    // A provider can echo one timestamp in single and double precision.
    // Avoid a millisecond-wide deadband that could eat genuine progress.
    let delta = (a - b).abs();
    delta <= 1e-6 || (delta < 0.0001 && (a == f64::from(b as f32) || b == f64::from(a as f32)))
}

/// A successful, paired seek survives the short callback arbitration window.
/// This is an identity and an observation, never a new transport position.
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug)]
pub(super) struct LyricSeek {
    song: Song,
    pub(super) epoch: u64,
    // A measured decoder trim is relative to the actual seek argument.
    // Keep the accepted Apple echo separately for the legacy queue estimate.
    pub(super) command_target: f64,
    pub(super) target: f64,
    pub(super) confirmed: Instant,
}

// The UI must stop quarantining events after RPC_WAIT even if the COM
// call is still pending. Keep only the identity and the two independent
// acknowledgements for lyrics. This never extends the UI or retry deadline.
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug)]
pub(super) struct LyricPair {
    id: u64,
    ui_ordered: bool,
    song: Song,
    target: f64,
    expires: Instant,
    echo: Option<f64>,
    reply: Option<(u64, Instant)>,
}

#[cfg(target_os = "windows")]
impl SharedSnapshot {
    fn take_lyric_pair(&mut self, now: Instant) -> Option<LyricPair> {
        self.lyric_pair.take().filter(|p| {
            now < p.expires
                && (!p.ui_ordered || p.id == UI_ORDER.latest.load(Ordering::Acquire))
                && p.song == Song::of(self)
                && self.active && self.connected && self.desired_playing
                && self.status == "Playing" && self.optimistic_pause_until.is_none()
        })
    }

    fn pair_lyric_seek(&mut self, pair: LyricPair) {
        if let (Some(target), Some((epoch, confirmed))) = (pair.echo, pair.reply) {
            self.lyric_seek = Some(LyricSeek {
                song: pair.song, epoch, command_target: pair.target, target, confirmed,
            });
        } else {
            self.lyric_pair = Some(pair);
        }
    }

    pub(super) fn bind_lyric_seek(&mut self, id: u64, epoch: u64, now: Instant) {
        if epoch == 0
            || !self.lyric_pair.is_some_and(|p| p.id == id && p.reply.is_none())
            || self.manual_seek.is_some_and(|s| s.id != id || s.phase != Phase::Confirmed)
        {
            return;
        }
        let Some(mut pair) = self.take_lyric_pair(now) else { return };
        pair.reply = Some((epoch, now));
        pair.expires = now + OLD_EVENT_WINDOW;
        self.pair_lyric_seek(pair);
    }

    fn observe_lyric_echo(&mut self, t: f64, now: Instant) {
        let Some(mut pair) = self.take_lyric_pair(now) else { return };
        if pair.reply.is_some_and(|(_, confirmed)| now < confirmed) {
            self.lyric_pair = Some(pair);
            return;
        }
        // After the UI has stopped filtering old packets, never accept an
        // unrelated jump as part of this command, or keep a superseded echo.
        if self.manual_seek.is_none() {
            let elapsed = pair.reply.map_or(0.0, |(_, at)| now.duration_since(at).as_secs_f64());
            if !(pair.target - POSITION_SLOP..=pair.target + elapsed + POSITION_SLOP).contains(&t) {
                return;
            }
        }
        if (t - pair.target).abs() <= 0.010 {
            pair.echo = Some(t);
        }
        self.pair_lyric_seek(pair);
    }

    pub(super) fn current_lyric_seek(&self) -> Option<LyricSeek> {
        self.lyric_seek.filter(|s| s.song == Song::of(self))
    }
}

impl ManualSeek {
    fn latest(self) -> bool {
        !self.ui_ordered || self.id == UI_ORDER.latest.load(Ordering::Acquire)
    }

    fn same_item(self, s: &SharedSnapshot) -> bool {
        s.active && self.song == Song::of(s)
    }

    fn history(self, now: Instant) -> [Option<PreviousSeek>; MAX_PREVIOUS_SEEKS] {
        // A coalesced preview never reached the player. It cannot displace
        // a dispatched seek or introduce a false match for an external seek.
        let latest = matches!(self.phase, Phase::Sent | Phase::Confirmed).then_some(PreviousSeek {
            from: self.from,
            target: self.target,
            advancing: self.advancing,
            requested: self.requested,
            expires: self.expires,
        });
        let mut recent = latest
            .into_iter()
            .chain(self.previous.into_iter().flatten())
            .filter(|seek| now < seek.expires);
        std::array::from_fn(|_| recent.next())
    }

    fn previous_at(self, now: Instant) -> f64 {
        self.from
            + if self.advancing {
                now.saturating_duration_since(self.requested).as_secs_f64()
            } else {
                0.0
            }
    }
}

impl SharedSnapshot {
    fn stage_manual_seek(&mut self, target: f64, now: Instant) {
        self.stage_seek_with_id(NEXT_SEEK.fetch_add(1, Ordering::Relaxed), target, now);
    }

    fn stage_seek_with_id(&mut self, id: u64, target: f64, now: Instant) {
        #[cfg(target_os = "windows")]
        {
            self.paused_output = None;
            self.lyric_pair = None;
            self.lyric_seek = None;
        }
        self.expire_manual_seek(now);
        let advancing =
            self.status == "Playing" && !self.awaiting_audio_onset && !self.scrubber_indeterminate;
        let old = self
            .manual_seek
            .filter(|s| s.same_item(self) && now < s.expires);
        let previous = old.map_or([None; MAX_PREVIOUS_SEEKS], |s| s.history(now));
        // A second drag can supersede a frozen target before the first RPC
        // returns. In that case rollback still belongs to the original clock.
        let (from, advancing) = match old {
            Some(old) if old.observed.is_none() && old.phase != Phase::Confirmed => {
                (old.previous_at(now), advancing && old.advancing)
            }
            _ => {
                let clock = self.anchor_instant.filter(|_| advancing);
                let elapsed =
                    clock.map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f64());
                (self.anchor_pos_sec + elapsed, clock.is_some())
            }
        };
        self.manual_seek = Some(ManualSeek {
            id,
            song: Song::of(self),
            target,
            previous,
            from,
            advancing,
            requested: now,
            expires: now + UI_WAIT,
            phase: Phase::Staged,
            observed: None,
            last_playing_sample: None,
            logged_repeat: false,
            logged_progress: false,
            ui_ordered: false,
        });
        self.anchor_pos_sec = target;
        self.anchor_instant = None;
        self.optimistic_pause_until = None;
        self.post_resume_resync_until = None;
        self.optimistic_seek_target = Some((target, now + UI_WAIT));
    }

    fn claim_intent(
        &mut self,
        intent: SeekIntent,
        target: f64,
        now: Instant,
        order: &SeekOrder,
    ) -> Option<u64> {
        let Binding::Agent { song, staged } = intent.binding else {
            return None;
        };
        if !intent.latest(order)
            || target != intent.target
            || !self.active
            || !self.connected
            || Song::of(self) != song
            || now.saturating_duration_since(intent.requested) >= UI_WAIT
        {
            return None;
        }
        if staged
            && !self
                .manual_seek
                .is_some_and(|s| s.id == intent.id && s.phase == Phase::Staged && now < s.expires)
        {
            return None;
        }
        if order.claimed.fetch_max(intent.id, Ordering::AcqRel) >= intent.id
            || !intent.latest(order)
        {
            return None;
        }
        if !staged {
            self.stage_seek_with_id(intent.id, intent.target, now);
        }
        self.queue_manual_seek(target, now)
    }

    pub(super) fn queue_seek_intent(
        &mut self,
        intent: Option<SeekIntent>,
        target: f64,
        now: Instant,
    ) -> Option<u64> {
        match intent {
            Some(intent) => {
                let id = self.claim_intent(intent, target, now, &UI_ORDER)?;
                self.manual_seek.as_mut()?.ui_ordered = true;
                Some(id)
            }
            None => self.queue_manual_seek(target, now),
        }
    }

    pub(super) fn manual_seek_wait(&self, now: Instant) -> Option<Duration> {
        self.manual_seek
            .map(|s| s.expires.saturating_duration_since(now))
    }

    pub(super) fn queue_manual_seek(&mut self, target: f64, now: Instant) -> Option<u64> {
        if !self.active {
            self.clear_manual_seek();
            return None;
        }
        // Direct controls and a contended UI try_write have no staged intent.
        if let Some(s) = self
            .manual_seek
            .filter(|s| s.phase == Phase::Staged && now < s.expires)
        {
            if !s.same_item(self) {
                self.clear_manual_seek();
                return None;
            }
            if s.target != target {
                return None;
            }
        } else {
            self.stage_manual_seek(target, now);
        }
        let seek = self.manual_seek.as_mut()?;
        seek.phase = Phase::Queued;
        // COM is serialized. Only the newest intent may own the clock.
        self.seeking_in_flight = 1;
        Some(seek.id)
    }

    pub(super) fn begin_manual_seek(&mut self, id: u64, now: Instant, grace: Duration) -> bool {
        let Some(mut s) = self
            .manual_seek
            .filter(|s| s.id == id && s.phase == Phase::Queued)
        else {
            return false;
        };
        if !s.latest() || !s.same_item(self) || now >= s.expires {
            self.finish_manual_seek(id, false, now);
            return false;
        }
        s.phase = Phase::Sent;
        s.expires = now + grace + RPC_WAIT;
        #[cfg(target_os = "windows")]
        {
            // Match the outer playback-control timeout. Repeated echoes
            // cannot renew it. A paused or unidentifiable seek never arms it.
            self.lyric_pair = (s.advancing && s.song.identified()).then_some(LyricPair {
                id, ui_ordered: s.ui_ordered, song: s.song, target: s.target,
                expires: now + CONTROL_TIMEOUT, echo: None, reply: None,
            });
        }
        self.manual_seek = Some(s);
        self.optimistic_seek_target = Some((s.target, s.expires));
        true
    }

    pub(super) fn manual_seek_current(&self, id: u64, now: Instant) -> bool {
        self.manual_seek.is_some_and(|s| {
            s.id == id
                && s.latest()
                && s.phase == Phase::Sent
                && s.same_item(self)
                && now < s.expires
        })
    }

    fn clear_manual_seek(&mut self) {
        if self.manual_seek.take().is_some() {
            self.seeking_in_flight = 0;
            self.optimistic_seek_target = None;
        }
    }

    pub(super) fn abandon_manual_seek(&mut self, now: Instant) {
        if let Some(s) = self.manual_seek {
            self.finish_manual_seek(s.id, false, now);
            self.clear_manual_seek();
        }
    }

    pub(super) fn finish_manual_seek(&mut self, id: u64, ok: bool, now: Instant) {
        #[cfg(target_os = "windows")]
        if !ok && self.lyric_pair.is_some_and(|p| p.id == id) {
            self.lyric_pair = None;
        }
        self.finish_seek_ui(id, ok, now);
    }

    fn finish_seek_ui(&mut self, id: u64, ok: bool, now: Instant) {
        let Some(mut s) = self
            .manual_seek
            .filter(|s| s.id == id && s.phase != Phase::Confirmed)
        else {
            return;
        };
        self.clear_manual_seek();
        if !s.same_item(self) || !matches!(self.status.as_str(), "Playing" | "Paused") {
            return;
        }
        let playing = self.status == "Playing" && self.optimistic_pause_until.is_none();
        if !ok || !s.latest() || now >= s.expires {
            // A valid time packet is stronger evidence than a failed RPC.
            // Otherwise undo the optimistic freeze, including on send errors.
            if s.observed.is_none() {
                self.anchor_pos_sec = if playing { s.previous_at(now) } else { s.from };
                self.anchor_instant = (playing
                    && s.advancing
                    && !self.awaiting_audio_onset
                    && !self.scrubber_indeterminate)
                    .then_some(now);
            }
            return;
        }
        self.awaiting_audio_onset = false;
        self.onset_playing_confirmed_at = None;
        self.scrubber_indeterminate = false;
        if s.observed.is_none() {
            self.anchor_pos_sec = s.target;
            self.anchor_instant = playing.then_some(now);
        } else if playing {
            self.anchor_instant.get_or_insert(now);
        } else {
            self.anchor_instant = None;
        }
        // No broad exclusion after success. Only an identified item can
        // quarantine a packet still following its pre-seek trajectory.
        if self.connected && s.song.identified() {
            s.phase = Phase::Confirmed;
            s.expires = now + OLD_EVENT_WINDOW;
            self.manual_seek = Some(s);
        }
    }

    pub(super) fn expire_manual_seek(&mut self, now: Instant) -> bool {
        let Some(s) = self.manual_seek else {
            return false;
        };
        if !s.same_item(self) || !matches!(self.status.as_str(), "Playing" | "Paused") {
            #[cfg(target_os = "windows")]
            { self.lyric_pair = None; }
            self.clear_manual_seek();
        } else if now >= s.expires {
            // UI timeout alone does not establish whether an in-flight RPC
            // succeeded. In particular it must not discard an exact echo.
            self.finish_seek_ui(s.id, false, now);
            self.clear_manual_seek();
            return s.phase != Phase::Confirmed;
        }
        false
    }

    // A control change can be real even if its attached time is stale.
    pub(super) fn settle_filtered_seek_status(
        &mut self,
        confirmed_playing: bool,
        before: f64,
        now: Instant,
    ) -> bool {
        if self.status == "Paused" && self.anchor_instant.is_some() {
            self.anchor_pos_sec = before;
            self.anchor_instant = None;
            return true;
        }
        if confirmed_playing
            && self.status == "Playing"
            && self.desired_playing
            && self.anchor_instant.is_none()
            && self.optimistic_pause_until.is_none()
            && !self.scrubber_indeterminate
            && !self.awaiting_audio_onset
            && self.seeking_in_flight == 0
            && self.optimistic_seek_target.is_none()
            && self.pending_reload_seek.is_none()
            && !self.pending_play_tracks
            && !self.cmd_in_flight
            && self.transition_from_pqi.is_none()
            && self.manual_seek.is_some_and(|s| {
                s.phase == Phase::Confirmed && s.latest() && s.same_item(self) && now < s.expires
            })
        {
            self.anchor_instant = Some(now);
            return true;
        }
        false
    }

    /// Called for status-only events as well. A pause, a buffering indication
    /// or the first packet after a resume breaks sample continuity.
    pub(super) fn continuing_seek_playback(&mut self, controls_ready: bool, now: Instant) -> bool {
        let Some(s) = self.manual_seek else {
            return false;
        };
        let continuous = controls_ready
            && s.phase == Phase::Confirmed
            && s.latest()
            && s.same_item(self)
            && now < s.expires
            && self.connected
            && self.status == "Playing"
            && self.desired_playing
            && self.anchor_instant.is_some()
            && !self.awaiting_audio_onset
            && !self.scrubber_indeterminate
            && self.optimistic_pause_until.is_none()
            && self.post_resume_resync_until.is_none()
            && self.seeking_in_flight == 0
            && self.pending_reload_seek.is_none()
            && !self.pending_play_tracks
            && !self.cmd_in_flight
            && self.transition_from_pqi.is_none();
        if !continuous {
            if let Some(s) = &mut self.manual_seek {
                s.last_playing_sample = None;
            }
        }
        continuous
    }

    /// Only suppress an actual backwards PLL correction from an exact replay.
    /// Leave packet acceptance, status, transport and the original expiry alone.
    pub(super) fn filter_repeated_seek_pll(
        &mut self,
        t: f64,
        now: Instant,
        projected: f64,
        correction: &mut Option<f64>,
    ) -> Option<SeekClockNote> {
        // An external jump accepted by reject_stale_seek_time clears this seek.
        let s = self.manual_seek.as_mut()?;
        let repeated = s
            .last_playing_sample
            .is_some_and(|last| same_playing_sample(last, t));
        if !repeated {
            s.last_playing_sample = Some(t);
        }
        let kind = if repeated && correction.is_some_and(|position| position < projected) {
            *correction = None;
            if s.logged_repeat {
                return None;
            }
            s.logged_repeat = true;
            "repeated"
        } else if !s.logged_progress && t - s.target > AUDIO_ONSET_MIN_ADVANCE_SEC {
            s.logged_progress = true;
            "progress"
        } else {
            return None;
        };
        Some(SeekClockNote {
            kind,
            current_ms: (t * 1000.0).round() as u64,
            after_confirm_ms: OLD_EVENT_WINDOW
                .saturating_sub(s.expires.saturating_duration_since(now))
                .as_millis(),
            target_delta_ms: ((t - s.target) * 1000.0).round() as i64,
            projected_delta_ms: ((t - projected) * 1000.0).round() as i64,
        })
    }

    pub(super) fn reject_stale_seek_time(&mut self, t: f64, now: Instant) -> bool {
        self.expire_manual_seek(now);
        let Some(mut s) = self.manual_seek else {
            // Previous/restart has its own one-shot guard, with no manual RPC.
            if let Some((target, until)) = self.optimistic_seek_target {
                if matches!(self.status.as_str(), "Playing" | "Paused")
                    && now < until
                    && (t - target).abs() > POSITION_SLOP
                {
                    return true;
                }
                self.optimistic_seek_target = None;
            }
            #[cfg(target_os = "windows")]
            if self.lyric_pair.is_some() && t.is_finite() && t >= 0.0 {
                self.observe_lyric_echo(t, now);
            }
            return false;
        };
        if !t.is_finite() || t < 0.0 {
            return true;
        }
        // Arrival time is only an upper bound on progress. Never use it to
        // advance an observed packet or to infer device/lyrics latency.
        let elapsed = if self.status == "Playing" {
            now.saturating_duration_since(s.requested).as_secs_f64()
        } else {
            0.0
        };
        let upper = (s.target + elapsed + POSITION_SLOP).max(s.observed.unwrap_or(s.target));
        if (s.target - POSITION_SLOP..=upper).contains(&t) {
            // Only accepted backend samples form the floor. A wall clock
            // advancing through a buffering interval cannot raise it.
            if s.observed.is_some_and(|last| t < last) {
                return true;
            }
            s.observed = Some(t);
            self.manual_seek = Some(s);
            #[cfg(target_os = "windows")]
            self.observe_lyric_echo(t, now);
            return false;
        }
        if s.phase != Phase::Confirmed
            || (s.from - POSITION_SLOP..=s.previous_at(now) + POSITION_SLOP).contains(&t)
            || s.previous
                .iter()
                .flatten()
                .any(|previous| previous.matches(t, now))
        {
            return true;
        }
        // An unrelated discontinuity (e.g. an external seek) takes over now.
        #[cfg(target_os = "windows")]
        {
            self.lyric_pair = None;
            self.lyric_seek = None;
        }
        self.clear_manual_seek();
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playing(at: Instant) -> SharedSnapshot {
        let mut s = SharedSnapshot::default();
        s.connected = true;
        s.active = true;
        s.agent_pid = Some(7);
        s.pqi_id = Some(3);
        s.cmd_epoch = 8;
        s.status = "Playing".into();
        s.anchor_pos_sec = 80.0;
        s.anchor_instant = Some(at);
        s
    }

    fn start(s: &mut SharedSnapshot, target: f64, at: Instant) -> u64 {
        s.stage_manual_seek(target, at);
        let id = s.queue_manual_seek(target, at).unwrap();
        assert!(s.begin_manual_seek(id, at, Duration::ZERO));
        assert_eq!(s.seeking_in_flight, 1);
        id
    }

    fn confirmed_clock(at: Instant, target: f64) -> SharedSnapshot {
        let mut s = playing(at);
        s.desired_playing = true;
        s.can_be_positioned = true;
        let id = start(&mut s, target, at);
        s.finish_manual_seek(id, true, at);
        s
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn lyric_cursor_slow_confirmation_keeps_evidence_without_extending_ui_or_retry() {
        let t = Instant::now();
        let reply = t + Duration::from_millis(2631);
        for early_echo in [true, false] {
            for early_timeout in [true, false] {
                let mut s = playing(t);
                s.desired_playing = true;
                let id = start(&mut s, 176.812, t);
                if early_echo {
                    assert!(!s.reject_stale_seek_time(176.8121, t + Duration::from_millis(2300)));
                }
                assert!(!s.manual_seek_current(id, t + RPC_WAIT));
                if early_timeout {
                    assert!(s.expire_manual_seek(t + RPC_WAIT));
                    assert!(s.manual_seek.is_none());
                    assert!(s.optimistic_seek_target.is_none());
                    assert_eq!(s.seeking_in_flight, 0);
                }
                s.finish_manual_seek(id, true, reply);
                let before = (s.anchor_pos_sec, s.anchor_instant);
                s.bind_lyric_seek(id, 45, reply);
                if !early_echo {
                    assert!(s.current_lyric_seek().is_none());
                    assert!(!s.reject_stale_seek_time(176.8121, reply + Duration::from_millis(22)));
                }
                let bound = s.current_lyric_seek().unwrap();
                assert_eq!((bound.command_target, bound.epoch, bound.confirmed), (176.812, 45, reply));
                assert_eq!((s.anchor_pos_sec, s.anchor_instant), before);
                assert!(s.manual_seek.is_none());
                assert!(s.optimistic_seek_target.is_none());
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn lyric_cursor_late_confirmation_cannot_resurrect_a_failed_or_replaced_seek() {
        let t = Instant::now();
        let reply = t + Duration::from_millis(2631);
        let mut initial = playing(t);
        initial.desired_playing = true;
        let id = start(&mut initial, 176.812, t);
        assert!(!initial.reject_stale_seek_time(176.812, t + Duration::from_millis(2234)));
        initial.bind_lyric_seek(id, 44, t + Duration::from_millis(2250));
        assert!(initial.current_lyric_seek().is_none());
        initial.expire_manual_seek(t + RPC_WAIT);
        for case in 0..8 {
            let mut s = initial.clone();
            let when = if case == 0 { t + CONTROL_TIMEOUT } else { reply };
            match case {
                1 => s.pqi_id = Some(12),
                2 => s.status = "Paused".into(),
                3 => s.agent_pid = Some(100),
                4 => s.finish_manual_seek(id, false, when),
                5 => { start(&mut s, 176.812, when); }
                6 => assert!(!s.reject_stale_seek_time(42., when)),
                7 => s.cmd_epoch += 1,
                _ => {}
            }
            s.finish_manual_seek(id, true, when);
            s.bind_lyric_seek(id, 45, when);
            assert!(s.current_lyric_seek().is_none(), "case {case}");
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn lyric_cursor_requires_echo_and_success_for_the_latest_playing_command() {
        let t = Instant::now();
        let mut s = playing(t);
        s.desired_playing = true;
        s.can_be_positioned = true;
        let id = start(&mut s, 29.5, t);
        s.finish_manual_seek(id, true, t);
        s.bind_lyric_seek(id, 1, t);
        assert!(s.current_lyric_seek().is_none());
        assert!(!s.reject_stale_seek_time(29.5001, t + Duration::from_millis(30)));
        let late = s.current_lyric_seek().unwrap();
        assert_eq!((late.confirmed, late.epoch), (t, 1));
        assert_eq!((late.command_target, late.target), (29.5, 29.5001));
        let t = t + Duration::from_millis(50);
        let id = start(&mut s, 65.47959, t);
        assert!(s.current_lyric_seek().is_none());
        assert!(!s.reject_stale_seek_time(65.479591, t));
        s.finish_manual_seek(id, true, t);
        s.bind_lyric_seek(id, 2, t);
        let confirmed = s.current_lyric_seek().unwrap();
        assert_eq!(confirmed.epoch, 2);
        assert_eq!(confirmed.command_target, 65.47959);
        assert_eq!(confirmed.target, 65.479591);
        s.expire_manual_seek(t + Duration::from_secs(3));
        assert_eq!(s.current_lyric_seek().unwrap().epoch, 2);
        s.pqi_id = Some(100);
        assert!(s.current_lyric_seek().is_none());
        s.pqi_id = Some(3);
        let next = start(&mut s, 25.0, t + Duration::from_secs(4));
        s.bind_lyric_seek(id, 2, t);
        assert!(s.current_lyric_seek().is_none());
        s.finish_manual_seek(next, false, t + Duration::from_secs(4));
        s.bind_lyric_seek(next, 3, t + Duration::from_secs(4));
        assert!(s.current_lyric_seek().is_none());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn lyric_cursor_echo_survives_progress_before_the_seek_reply() {
        let t = Instant::now();
        let mut s = playing(t);
        s.desired_playing = true;
        let id = start(&mut s, 65.0, t);
        assert!(!s.reject_stale_seek_time(65.001, t + Duration::from_millis(10)));
        assert!(!s.reject_stale_seek_time(65.040, t + Duration::from_millis(50)));
        assert!(s.current_lyric_seek().is_none());
        let reply = t + Duration::from_millis(70);
        s.finish_manual_seek(id, true, reply);
        s.bind_lyric_seek(id, 41, reply);
        let seek = s.current_lyric_seek().unwrap();
        assert_eq!((seek.epoch, seek.confirmed), (41, reply));
        assert_eq!((seek.command_target, seek.target), (65.0, 65.001));
        assert_eq!(s.manual_seek.unwrap().observed, Some(65.040));
        assert!(s.reject_stale_seek_time(65.001, reply));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn lyric_cursor_weak_observation_cannot_consume_the_pending_echo() {
        let t = Instant::now();
        for before_reply in [true, false] {
            let mut s = playing(t);
            s.desired_playing = true;
            let id = start(&mut s, 65.0, t);
            if before_reply {
                assert!(!s.reject_stale_seek_time(64.9, t));
            }
            let reply = t + Duration::from_millis(20);
            s.finish_manual_seek(id, true, reply);
            s.bind_lyric_seek(id, 42, reply);
            if !before_reply {
                assert!(!s.reject_stale_seek_time(64.9, reply));
            }
            assert!(s.current_lyric_seek().is_none());
            assert_eq!(s.manual_seek.unwrap().observed, Some(64.9));
            let echo = reply + Duration::from_millis(30);
            assert!(!s.reject_stale_seek_time(65.0, echo));
            let seek = s.current_lyric_seek().unwrap();
            assert_eq!((seek.epoch, seek.confirmed, seek.target), (42, reply, 65.0));
            assert_eq!(s.manual_seek.unwrap().expires, reply + OLD_EVENT_WINDOW);
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn lyric_cursor_echo_must_belong_to_a_live_dispatched_command() {
        let t = Instant::now();
        let mut s = playing(t);
        s.desired_playing = true;
        let id = s.queue_manual_seek(65.0, t).unwrap();
        assert!(!s.reject_stale_seek_time(65.0, t));
        assert!(s.begin_manual_seek(id, t, Duration::ZERO));
        s.finish_manual_seek(id, true, t);
        s.bind_lyric_seek(id, 43, t);
        assert!(s.current_lyric_seek().is_none());
        assert!(!s.reject_stale_seek_time(65.0, t + OLD_EVENT_WINDOW));
        assert!(s.current_lyric_seek().is_none());

        let later = t + Duration::from_secs(3);
        let id = start(&mut s, 65.0, later);
        s.finish_manual_seek(id, true, later);
        s.bind_lyric_seek(id, 44, later);
        assert!(!s.reject_stale_seek_time(64.9, later));
        s.pqi_id = Some(99);
        assert!(!s.reject_stale_seek_time(65.0, later));
        assert!(s.current_lyric_seek().is_none());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn lyric_cursor_sq4_keeps_only_the_current_echoed_command_through_pause() {
        let t = Instant::now();
        let mut s = playing(t);
        s.desired_playing = true;
        let target = 323.923083;
        for (epoch, echo, accepted) in [(1, target + 0.009, true), (2, target + 0.011, false)] {
            let id = start(&mut s, target, t);
            assert!(s.current_lyric_seek().is_none());
            assert!(!s.reject_stale_seek_time(echo, t));
            s.finish_manual_seek(id, true, t);
            s.bind_lyric_seek(id, epoch, t);
            assert_eq!(s.current_lyric_seek().is_some(), accepted);
            if accepted {
                s.status = "Paused".into();
                s.desired_playing = false;
                s.expire_manual_seek(t + Duration::from_secs(45));
                s.status = "Playing".into();
                s.desired_playing = true;
                let resumed = s.current_lyric_seek().unwrap();
                assert_eq!((resumed.epoch, resumed.command_target), (epoch, target));
                assert_eq!(resumed.target, echo);
            }
        }
    }

    // Use a synthetic Instant and projection. No callbacks, timers or devices.
    fn playing_packet(
        s: &mut SharedSnapshot,
        t: f64,
        now: Instant,
        projected: f64,
    ) -> (Option<f64>, Option<SeekClockNote>) {
        let continuous = s.continuing_seek_playback(true, now);
        assert!(!s.reject_stale_seek_time(t, now));
        let mut pll = compute_playing_pll_position(projected, t + 0.018, false);
        let note = if continuous {
            s.filter_repeated_seek_pll(t, now, projected, &mut pll)
        } else {
            None
        };
        (pll, note)
    }

    #[test]
    fn manual_seek_repeated_playing_echo_cannot_rewind_in_either_direction() {
        let at = Instant::now();
        let ms = |n| at + Duration::from_millis(n);
        for target in [47.844, 93.372, 81.797] {
            let mut s = confirmed_clock(at, target);
            let (pll, note) = playing_packet(&mut s, target, ms(13), target + 0.013);
            assert!(pll.is_none() && note.is_none());
            // A synthetic replay, not an assertion about the source of any
            // particular observed discrepancy. The old PLL rewinds by 942 ms.
            let projected = target + 0.960;
            assert_eq!(
                compute_playing_pll_position(projected, target + 0.018, false),
                Some(target + 0.018)
            );
            let (pll, note) = playing_packet(&mut s, target, ms(960), projected);
            assert!(pll.is_none());
            let note = note.unwrap();
            assert_eq!(note.kind, "repeated");
            assert_eq!(note.after_confirm_ms, 960);
            assert_eq!(note.projected_delta_ms, -960);
            let (pll, note) = playing_packet(&mut s, target + 0.0000001, ms(990), target + 0.990);
            assert!(pll.is_none() && note.is_none());
            // A different sample takes over immediately even when it implies
            // that real playback waited while the optimistic clock advanced.
            let current = target + 0.25;
            let (pll, note) = playing_packet(&mut s, current, ms(1000), target + 1.0);
            assert_eq!(pll, Some(current + 0.018));
            let note = note.unwrap();
            assert_eq!(note.kind, "progress");
            assert_eq!(note.target_delta_ms, 250);
            assert_eq!(note.current_ms, (current * 1000.0).round() as u64);
            let (pll, note) = playing_packet(&mut s, current + 0.05, ms(1050), current + 0.05);
            assert!(pll.is_none() && note.is_none());
            assert_eq!(s.manual_seek.unwrap().expires, at + OLD_EVENT_WINDOW);
        }
        assert!(same_playing_sample(81.797, f64::from(81.797_f32)));
        assert!(!same_playing_sample(81.797, 81.7971));
        assert!(!same_playing_sample(36_000.0, 36_000.001));
    }

    #[test]
    fn manual_seek_repeated_playing_guard_restarts_after_buffering_pause_or_resume() {
        let at = Instant::now();
        let mut s = confirmed_clock(at, 12.0);
        let _ = playing_packet(&mut s, 12.0, at, 12.0);
        let later = at + Duration::from_millis(500);
        for interrupt in [
            |s: &mut SharedSnapshot| s.status = "Paused".into(),
            |s: &mut SharedSnapshot| s.scrubber_indeterminate = true,
            |s: &mut SharedSnapshot| s.awaiting_audio_onset = true,
            |s: &mut SharedSnapshot| s.post_resume_resync_until = s.anchor_instant,
            |s: &mut SharedSnapshot| s.optimistic_pause_until = s.anchor_instant,
            |s: &mut SharedSnapshot| s.anchor_instant = None,
            |s: &mut SharedSnapshot| s.pending_reload_seek = Some(12.0),
            |s: &mut SharedSnapshot| s.pqi_id = Some(13),
        ] {
            let mut interrupted = s.clone();
            interrupt(&mut interrupted);
            assert!(!interrupted.continuing_seek_playback(true, later));
            assert!(interrupted
                .manual_seek
                .unwrap()
                .last_playing_sample
                .is_none());
        }
        assert!(!s.continuing_seek_playback(false, later));
        let (pll, note) = playing_packet(&mut s, 12.0, later, 12.5);
        assert_eq!(pll, Some(12.0 + 0.018));
        assert!(note.is_none());
    }

    #[test]
    fn manual_seek_repeated_playing_guard_expires_and_yields_to_new_or_external_seeks() {
        let at = Instant::now();
        let mut s = confirmed_clock(at, 12.0);
        let _ = playing_packet(&mut s, 12.0, at, 12.0);
        let later = at + Duration::from_millis(500);
        let mut expired = s.clone();
        let (pll, note) = playing_packet(&mut expired, 12.0, at + OLD_EVENT_WINDOW, 13.2);
        assert_eq!(pll, Some(12.0 + 0.018));
        assert!(note.is_none() && expired.manual_seek.is_none());
        let mut external = s.clone();
        let (pll, note) = playing_packet(&mut external, 43.0, later, 12.5);
        assert_eq!(pll, Some(43.0 + 0.018));
        assert!(note.is_none() && external.manual_seek.is_none());
        let next = start(&mut s, 12.0, later);
        assert!(!s.continuing_seek_playback(true, later));
        s.finish_manual_seek(next, true, later);
        let (pll, note) = playing_packet(&mut s, 12.0, later + Duration::from_millis(500), 12.5);
        assert_eq!(pll, Some(12.0 + 0.018));
        assert!(note.is_none());
    }

    #[test]
    fn manual_seek_target_before_reply_does_not_unlock_old_packets() {
        let at = Instant::now();
        for target in [12.0, 139.0] {
            let mut s = playing(at);
            let id = start(&mut s, target, at);
            let observed = at + Duration::from_millis(600);
            assert!(!s.reject_stale_seek_time(target + 0.54, observed));
            // Mimic the callback's accepted, advancing clock.
            s.anchor_pos_sec = target + 0.54;
            s.anchor_instant = Some(observed);
            assert!(s.reject_stale_seek_time(80.1, observed));
            s.finish_manual_seek(id, true, at + Duration::from_millis(720));
            assert_eq!(s.anchor_pos_sec, target + 0.54);
            assert_eq!(s.anchor_instant, Some(observed));
            assert_eq!(s.seeking_in_flight, 0);
            assert!(s.optimistic_seek_target.is_none());
            assert!(s.reject_stale_seek_time(80.2, at + Duration::from_millis(810)));
            assert!(!s.reject_stale_seek_time(target + 0.9, at + Duration::from_secs(1)));
        }
    }

    #[test]
    fn manual_seek_reply_first_allows_external_seek_and_expires_unconditionally() {
        let at = Instant::now();
        let mut s = playing(at);
        let id = start(&mut s, 12.0, at);
        s.finish_manual_seek(id, true, at);
        assert_eq!(s.anchor_instant, Some(at));
        assert!(s.reject_stale_seek_time(80.0, at));
        assert!(!s.reject_stale_seek_time(12.0, at));
        assert!(s.reject_stale_seek_time(80.8, at + Duration::from_millis(900)));
        let mut timeout = s.clone();
        assert!(!timeout.reject_stale_seek_time(80.8, at + OLD_EVENT_WINDOW));
        assert!(timeout.manual_seek.is_none());
        assert!(!s.reject_stale_seek_time(40.0, at + Duration::from_secs(1)));
        assert!(!s.reject_stale_seek_time(80.0, at + Duration::from_secs(1)));
        assert!(s.manual_seek.is_none());
    }

    #[test]
    fn manual_seek_failure_and_timeouts_restore_only_unconfirmed_clock() {
        let at = Instant::now();
        for phase in [Phase::Staged, Phase::Queued, Phase::Sent] {
            let mut s = playing(at);
            s.stage_manual_seek(130.0, at);
            let id = if phase == Phase::Staged {
                s.manual_seek.unwrap().id
            } else {
                s.queue_manual_seek(130.0, at).unwrap()
            };
            if phase == Phase::Sent {
                assert!(s.begin_manual_seek(id, at, Duration::ZERO));
            }
            let mut timeout = s.clone();
            let deadline = timeout.manual_seek.unwrap().expires;
            timeout.expire_manual_seek(deadline);
            assert_eq!(timeout.seeking_in_flight, 0);
            assert!(timeout.manual_seek.is_none());
            assert!(timeout.optimistic_seek_target.is_none());
            assert!(!timeout.reject_stale_seek_time(81.0, deadline));
            timeout.finish_manual_seek(id, true, deadline);
            assert!(timeout.anchor_pos_sec < 90.0);
            let failed = at + Duration::from_millis(250);
            s.finish_manual_seek(id, false, failed);
            assert_eq!(s.anchor_pos_sec, 80.25);
            assert_eq!(s.anchor_instant, Some(failed));
            assert_eq!(s.seeking_in_flight, 0);
            assert!(s.optimistic_seek_target.is_none());
            assert!(!s.reject_stale_seek_time(80.25, failed));
        }
        let mut s = playing(at);
        let id = start(&mut s, 9.0, at);
        assert!(!s.reject_stale_seek_time(9.1, at));
        s.anchor_pos_sec = 9.1;
        s.anchor_instant = Some(at);
        s.finish_manual_seek(id, false, at);
        assert_eq!(s.anchor_pos_sec, 9.1);
        assert!(s.manual_seek.is_none());
    }

    #[test]
    fn manual_seek_new_generation_wins_even_when_target_repeats() {
        let at = Instant::now();
        for target in [13.0, 29.0] {
            let mut s = playing(at);
            let old = start(&mut s, 13.0, at);
            let new = start(&mut s, target, at);
            assert_ne!(old, new);
            s.finish_manual_seek(old, false, at);
            s.finish_manual_seek(old, true, at);
            assert_eq!(s.seeking_in_flight, 1);
            assert_eq!(s.anchor_pos_sec, target);
            assert!(!s.begin_manual_seek(old, at, Duration::ZERO));
            s.finish_manual_seek(new, true, at);
            assert_eq!(s.seeking_in_flight, 0);
            assert_eq!(s.reject_stale_seek_time(13.0, at), target != 13.0);
            assert!(s.reject_stale_seek_time(80.0, at));
        }
    }

    #[test]
    fn manual_seek_identity_change_never_reanchors_new_song() {
        let at = Instant::now();
        let changes: [fn(&mut SharedSnapshot); 5] = [
            |s| s.pqi_id = Some(4),
            |s| s.agent_pid = Some(11),
            |s| s.cmd_epoch += 1,
            |s| s.track_started_at = Some(Instant::now()),
            |s| s.active = false,
        ];
        for change in changes {
            let mut s = playing(at);
            let id = start(&mut s, 12.0, at);
            change(&mut s);
            s.anchor_pos_sec = 0.0;
            assert!(!s.reject_stale_seek_time(0.0, at));
            s.finish_manual_seek(id, true, at);
            assert_eq!(s.anchor_pos_sec, 0.0);
            assert_eq!(s.seeking_in_flight, 0);
            assert!(s.optimistic_seek_target.is_none());
        }
        let mut s = playing(at);
        s.pqi_id = None;
        let id = start(&mut s, 12.0, at);
        s.finish_manual_seek(id, true, at);
        assert!(!s.reject_stale_seek_time(80.0, at));
    }

    #[test]
    fn manual_seek_paused_clock_does_not_advance_or_disarm_a_new_pause() {
        let at = Instant::now();
        let mut s = playing(at);
        s.status = "Paused".into();
        s.anchor_instant = None;
        let id = start(&mut s, 14.0, at);
        let later = at + Duration::from_secs(1);
        assert!(s.reject_stale_seek_time(15.0, later));
        s.finish_manual_seek(id, false, later);
        assert_eq!(s.anchor_pos_sec, 80.0);
        assert!(s.anchor_instant.is_none());
        let mut s = playing(at);
        let id = start(&mut s, 14.0, at);
        s.status = "Paused".into();
        s.optimistic_pause_until = Some(later);
        let mut failed = s.clone();
        failed.finish_manual_seek(id, false, later);
        assert_eq!(failed.anchor_pos_sec, 80.0);
        assert!(failed.anchor_instant.is_none());
        s.finish_manual_seek(id, true, at);
        assert_eq!(s.optimistic_pause_until, Some(later));
        assert!(s.anchor_instant.is_none());
        assert!(s.reject_stale_seek_time(80.0, later));
        assert_eq!(s.anchor_pos_sec, 14.0);
        assert!(s.anchor_instant.is_none());
        assert!(!s.reject_stale_seek_time(80.0, at + OLD_EVENT_WINDOW));
        assert!(s.manual_seek.is_none());
        assert!(s.anchor_instant.is_none());
    }

    #[test]
    fn manual_seek_two_confirmations_keep_both_old_clocks_until_their_deadline() {
        let at = Instant::now();
        let mut s = playing(at);
        let first = start(&mut s, 12.0, at);
        assert!(!s.reject_stale_seek_time(12.0, at));
        s.anchor_instant = Some(at);
        s.finish_manual_seek(first, true, at);
        let second_at = at + Duration::from_millis(600);
        let second = start(&mut s, 139.0, second_at);
        s.finish_manual_seek(second, true, second_at);
        assert!(!s.reject_stale_seek_time(139.54, at + Duration::from_millis(1150)));
        let late = at + Duration::from_millis(1170);
        for stale in [80.2, 12.0, 12.7, 139.0] {
            assert!(s.reject_stale_seek_time(stale, late));
        }
        assert!(!s.reject_stale_seek_time(139.55, late));
        let mut expired = s.clone();
        assert!(!expired.reject_stale_seek_time(80.2, at + OLD_EVENT_WINDOW));
        assert!(!s.reject_stale_seek_time(47.0, late));
        assert!(s.manual_seek.is_none());
    }

    fn three_confirmed_seeks(at: Instant) -> SharedSnapshot {
        let mut s = playing(at);
        for (ms, target) in [(0, 12.0), (200, 139.0), (400, 45.0)] {
            let now = at + Duration::from_millis(ms);
            let id = start(&mut s, target, now);
            s.finish_manual_seek(id, true, now);
        }
        s
    }

    #[test]
    fn manual_seek_three_confirmations_reject_old_clocks_but_allow_a_return_and_external_seek() {
        let at = Instant::now();
        let mut s = three_confirmed_seeks(at);
        let late = at + Duration::from_millis(900);
        assert!(!s.reject_stale_seek_time(45.4, late));
        for stale in [80.2, 12.1, 139.2] {
            assert!(s.reject_stale_seek_time(stale, late));
        }
        assert!(!s.reject_stale_seek_time(45.5, late));
        // The requested target wins even when it overlaps the original clock.
        let id = start(&mut s, 80.0, late);
        s.finish_manual_seek(id, true, late);
        assert!(!s.reject_stale_seek_time(80.2, late + Duration::from_millis(200)));
        assert!(!s.reject_stale_seek_time(67.0, late + Duration::from_millis(210)));
        assert!(s.manual_seek.is_none());
    }

    #[test]
    fn manual_seek_history_expires_independently_and_never_crosses_songs() {
        let at = Instant::now();
        let mut s = three_confirmed_seeks(at);
        let first_deadline = at + OLD_EVENT_WINDOW;
        let second_deadline = first_deadline + Duration::from_millis(200);
        let mut expiry = s.clone();
        assert!(expiry.reject_stale_seek_time(12.4, first_deadline));
        assert!(!expiry.reject_stale_seek_time(80.2, first_deadline));
        let mut expiry = s.clone();
        assert!(expiry.reject_stale_seek_time(139.4, second_deadline));
        assert!(!expiry.reject_stale_seek_time(12.4, second_deadline));

        let next = at + Duration::from_millis(700);
        s.pqi_id = Some(4);
        s.anchor_pos_sec = 2.0;
        s.anchor_instant = Some(next);
        let id = start(&mut s, 90.0, next);
        s.finish_manual_seek(id, true, next);
        assert!(!s.reject_stale_seek_time(80.2, next));
    }

    #[test]
    fn manual_seek_history_keeps_recent_dispatches_without_counting_previews() {
        let at = Instant::now();
        let mut s = playing(at);
        for i in 0..MAX_PREVIOUS_SEEKS + 2 {
            let now = at + Duration::from_millis(i as u64 * 50);
            let id = start(&mut s, 10.0 + i as f64 * 5.0, now);
            s.finish_manual_seek(id, true, now);
        }
        let late = at + Duration::from_millis(500);
        assert!(s.reject_stale_seek_time(10.2, late));
        assert!(!s.clone().reject_stale_seek_time(80.2, late));
        for _ in 0..MAX_PREVIOUS_SEEKS + 1 {
            s.stage_manual_seek(69.0, late);
        }
        let id = start(&mut s, 42.0, late);
        s.finish_manual_seek(id, true, late);
        assert!(s.reject_stale_seek_time(15.2, late));
        assert!(!s.reject_stale_seek_time(69.0, late));
    }

    #[test]
    fn manual_seek_paused_success_and_late_pause_hold_until_external_seek() {
        let at = Instant::now();
        for paused_first in [false, true] {
            let mut s = playing(at);
            if paused_first {
                s.status = "Paused".into();
                s.anchor_instant = None;
            }
            let id = start(&mut s, 14.0, at);
            s.finish_manual_seek(id, true, at);
            s.status = "Paused".into();
            let later = at + Duration::from_millis(300);
            let before = if paused_first { 14.0 } else { 14.3 };
            assert!(s.reject_stale_seek_time(80.0, later));
            s.settle_filtered_seek_status(false, before, later);
            assert_eq!(s.anchor_pos_sec, before);
            assert!(s.anchor_instant.is_none());
            assert!(!s.reject_stale_seek_time(47.0, later));
            assert!(s.manual_seek.is_none());
        }
    }

    #[test]
    fn manual_seek_rejected_time_can_only_resume_a_confirmed_playing_clock() {
        let at = Instant::now();
        let mut s = playing(at);
        s.status = "Paused".into();
        s.anchor_instant = None;
        let id = start(&mut s, 14.0, at);
        let mut pending = s.clone();
        s.finish_manual_seek(id, true, at);
        let later = at + Duration::from_millis(300);
        for snapshot in [&mut s, &mut pending] {
            snapshot.status = "Playing".into();
            snapshot.desired_playing = true;
            assert!(snapshot.reject_stale_seek_time(80.1, later));
            assert!(!snapshot.settle_filtered_seek_status(false, 14.0, later));
        }
        assert!(!pending.settle_filtered_seek_status(true, 14.0, later));
        assert!(pending.anchor_instant.is_none());
        assert!(s.settle_filtered_seek_status(true, 14.0, later));
        assert_eq!(s.anchor_instant, Some(later));
        assert_eq!(s.anchor_pos_sec, 14.0);
    }

    #[test]
    fn manual_seek_expired_stage_cannot_supply_the_next_rollback_clock() {
        let at = Instant::now();
        let mut s = playing(at);
        s.stage_manual_seek(14.0, at);
        assert_eq!(s.manual_seek_wait(at), Some(UI_WAIT));
        let later = at + UI_WAIT + Duration::from_millis(1);
        assert_eq!(s.manual_seek_wait(later), Some(Duration::ZERO));
        let id = start(&mut s, 139.0, later);
        s.finish_manual_seek(id, false, later);
        assert!((s.anchor_pos_sec - 81.601).abs() < 1e-6);
        assert_eq!(s.anchor_instant, Some(later));
        assert_eq!(s.manual_seek_wait(later), None);
    }

    #[test]
    fn manual_seek_reordered_ui_intents_are_one_shot_and_bound_to_song() {
        let at = Instant::now();
        let order = SeekOrder::default();
        let mut s = playing(at);
        let mut older = SeekIntent::issue(14.0, at, &order);
        older.bind(&s, true);
        s.stage_seek_with_id(older.id, older.target, at);
        assert_eq!(older.clock(&s, &order, at), Some(14.0));
        // A newer UI try_write contended, but it could capture a read binding.
        let mut newer = SeekIntent::issue(14.0, at, &order);
        newer.bind(&s, false);
        assert!(newer.requires_agent());
        assert_eq!(older.clock(&s, &order, at), None);
        assert_eq!(newer.clock(&s, &order, at), None);
        assert_eq!(s.claim_intent(newer, 14.0, at, &order), Some(newer.id));
        assert!(s.claim_intent(older, 14.0, at, &order).is_none());
        assert!(s.claim_intent(newer, 14.0, at, &order).is_none());
        assert_eq!(newer.clock(&s, &order, at), Some(14.0));
        assert!(s.begin_manual_seek(newer.id, at, Duration::ZERO));
        assert!(!s.reject_stale_seek_time(14.1, at));
        s.anchor_pos_sec = 14.1;
        assert_eq!(newer.clock(&s, &order, at), Some(14.1));
        s.pqi_id = Some(4);
        assert_eq!(newer.clock(&s, &order, at), None);
        let mut next = SeekIntent::issue(34.0, at, &order);
        next.bind(&s, false);
        s.client_id += 1;
        assert!(s.claim_intent(next, 34.0, at, &order).is_none());
        let mut unknown = SeekIntent::issue(30.0, at, &order);
        assert!(unknown.requires_agent());
        assert!(s.claim_intent(unknown, 30.0, at, &order).is_none());
        unknown.bind(&SharedSnapshot::default(), false);
        assert!(!unknown.requires_agent());
        assert!(s.claim_intent(unknown, 30.0, at, &order).is_none());
    }

    #[test]
    fn manual_seek_previous_restart_keeps_existing_one_shot_filter() {
        let at = Instant::now();
        let mut s = playing(at);
        s.optimistic_seek_target = Some((0.0, at + UI_WAIT));
        assert!(s.reject_stale_seek_time(80.0, at));
        assert!(!s.reject_stale_seek_time(0.1, at));
        assert!(!s.reject_stale_seek_time(80.0, at));
        assert!(s.optimistic_seek_target.is_none());
    }

    #[test]
    fn manual_seek_stale_dispatch_and_grace_wait_recheck_ownership() {
        let at = Instant::now();
        let mut s = playing(at);
        s.stage_manual_seek(30.0, at);
        assert!(s.queue_manual_seek(12.0, at).is_none());
        assert_eq!(s.anchor_pos_sec, 30.0);
        let id = s.queue_manual_seek(30.0, at).unwrap();
        let grace = Duration::from_millis(2400);
        assert!(s.begin_manual_seek(id, at, grace));
        assert!(s.manual_seek_current(id, at + grace));
        assert!(!s.manual_seek_current(id, at + grace + RPC_WAIT));
        s.pqi_id = Some(4);
        assert!(!s.manual_seek_current(id, at + grace));
        let mut s = playing(at);
        let id = s.queue_manual_seek(11.0, at).unwrap();
        s.cmd_epoch += 1;
        assert!(!s.begin_manual_seek(id, at, Duration::ZERO));
        assert_eq!(s.seeking_in_flight, 0);
    }

    #[test]
    fn manual_seek_invalid_packet_and_disconnect_do_not_persist_the_target() {
        let at = Instant::now();
        let mut s = playing(at);
        s.status = "Paused".into();
        s.anchor_instant = None;
        let id = start(&mut s, 130.0, at);
        for t in [f64::NAN, f64::INFINITY, -1.0] {
            assert!(s.reject_stale_seek_time(t, at));
            assert!(s.manual_seek_current(id, at));
        }
        s.mark_connection_lost();
        assert_eq!(s.anchor_pos_sec, 80.0);
        assert!(s.anchor_instant.is_none());
        assert!(s.manual_seek.is_none());
        assert_eq!(s.seeking_in_flight, 0);
        s.finish_manual_seek(id, true, at);
        assert_eq!(s.anchor_pos_sec, 80.0);
    }
}
