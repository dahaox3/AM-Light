//! Optional read-only visualizer for the embedded exclusive output.
//! The sink publishes display statistics only. No clock, device or playback
//! transitions are driven by this channel, and no audio stream is exposed.
use super::*;
use crate::audio_viz::{AudioVizFrame, LiveVisualizerSnapshot};
use std::cell::Cell;
use std::sync::atomic::AtomicU32;

#[cfg(test)]
#[path = "../../c_proxy/am_exclusive/rust_audio/src/analysis.rs"]
mod analysis;
mod display;
#[cfg(test)]
pub(crate) mod tests;
#[path = "../../c_proxy/am_exclusive/rust_audio/src/viz_packet.rs"]
mod viz_packet;
use viz_packet as wire;

pub(super) const SUBSCRIBE: u16 = 15;
pub(super) const FRAME: u16 = 16;
const HEADER: usize = std::mem::offset_of!(WireIpcMessage, endpoint_id);
const _: () = assert!(HEADER + wire::LENGTH == std::mem::size_of::<WireIpcMessage>());
const EXPIRE: Duration = Duration::from_millis(300);

// Low bits: 0 = use the regular source, 1 = exclusive but idle, 2 = live.
// High bits tag every change, including newer seeks within the same song.
static REQUEST: AtomicU64 = AtomicU64::new(4);
// Only the UI can confirm which playing agent currently owns a visible surface.
// A late broker attachment may have no queue item until the next track change.
static UI_PID: AtomicU32 = AtomicU32::new(0);
static LATEST: Mutex<Option<Published>> = Mutex::new(None);
static NEXT_FRAME: AtomicU64 = AtomicU64::new(1);

fn advance(mode: Option<u64>, force: bool) -> bool {
    REQUEST
        .try_update(Ordering::AcqRel, Ordering::Acquire, |old| {
            if !force && mode == Some(old & 3) {
                return None;
            }
            Some(((old & !3).wrapping_add(4)).max(4) | mode.unwrap_or(old & 3))
        })
        .is_ok()
}

pub(crate) fn select(exclusive: bool, stream: Option<u32>) {
    let pid = if exclusive { stream.unwrap_or(0) } else { 0 };
    let switched = UI_PID.swap(pid, Ordering::AcqRel) != pid;
    let mode = if !exclusive {
        0
    } else if pid != 0 {
        2
    } else {
        1
    };
    if advance(Some(mode), switched) {
        *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = None;
        win_runtime::signal_runtime_wake();
    }
}

pub(super) fn invalidate() {
    advance(None, true);
}

pub(crate) fn reset() {
    if selected() {
        invalidate();
        win_runtime::signal_runtime_wake();
    }
}

pub(crate) fn selected() -> bool {
    REQUEST.load(Ordering::Acquire) & 3 != 0
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Ticket {
    epoch: u64,
    token: WireGuid,
    pid: u32,
    item: Option<u64>,
    enabled: bool,
}

impl Ticket {
    fn current(st: &ExclusiveStateMachine) -> Option<Self> {
        Self::from_state(
            st,
            REQUEST.load(Ordering::Acquire),
            UI_PID.load(Ordering::Acquire),
        )
    }

    fn from_state(st: &ExclusiveStateMachine, epoch: u64, requested_pid: u32) -> Option<Self> {
        let status = &st.snapshot;
        let pid = status.connected_agent_pid?;
        if !status.desired_enabled
            || status.external_broker
            || st.failed_release_pid.is_some()
            || pid == 0
            || st.current_intent_token.is_zero()
        {
            return None;
        }
        Some(Self {
            epoch,
            token: st.current_intent_token,
            pid,
            item: st.playing_item,
            enabled: epoch & 3 == 2
                && pid == requested_pid
                && (st.playing_item.is_some() || status.phase == ExclusiveRuntimePhase::Active)
                && st.active_seek_epoch == 0,
        })
    }

    fn accepts(self, msg: &WireIpcMessage, now: WireFileTime) -> bool {
        fn ticks(t: WireFileTime) -> u64 {
            ((t.dw_high_date_time as u64) << 32) | t.dw_low_date_time as u64
        }
        let token = msg.request_id;
        let sample_time = ticks(msg.timestamp_utc);
        let now = ticks(now);
        self.enabled
            && msg.is_valid()
            && msg.minor == IPC_PROTOCOL_MINOR
            && msg.msg_type == FRAME
            && msg.role == WIRE_ROLE_AGENT
            && msg.sender_pid == self.pid
            && msg.agent_pid == self.pid
            && token == self.token
            && msg.generation == self.epoch
            && msg.enabled_intent == 1
            && msg.state == WIRE_STATE_ACTIVE
            && sample_time != 0
            && sample_time <= now.saturating_add(100_000)
            && now.saturating_sub(sample_time) <= 2_500_000
    }
}

#[derive(Default)]
pub(super) struct Session {
    pub(super) capable: bool,
    sent: Cell<Option<Ticket>>,
    last_timestamp: Cell<u64>,
    reported: Cell<bool>,
}
impl Session {
    pub(super) fn negotiate(hello: &WireIpcMessage, ack: &mut WireIpcMessage) -> Self {
        let name = hello.endpoint_name;
        let capable = ASIO_AVAILABLE
            && hello.minor == IPC_PROTOCOL_MINOR
            && decode_utf16_fixed_buf(&name) == "viz1";
        if capable {
            ack.set_format("viz1");
        }
        Self {
            capable,
            ..Self::default()
        }
    }

    // Called only after the matching status and transport intents are sent.
    pub(super) fn change(&self) -> Option<WireIpcMessage> {
        if !self.capable {
            return None;
        }
        let state = lock_state();
        if state.config_dirty_for_agent || !state.pending_transport.is_empty() {
            return None;
        }
        let ticket = Ticket::current(&state);
        drop(state);
        self.request(ticket)
    }

    fn request(&self, ticket: Option<Ticket>) -> Option<WireIpcMessage> {
        if !self.capable {
            return None;
        }
        let prev = self.sent.replace(ticket);
        let t = ticket?;
        if prev == ticket || (!t.enabled && !prev.is_some_and(|s| s.enabled && s.token == t.token))
        {
            return None;
        }
        self.last_timestamp.set(0);
        let mut m = WireIpcMessage::new(SUBSCRIBE, WIRE_ROLE_BROKER, 0, t.token);
        m.generation = t.epoch;
        m.agent_pid = t.pid;
        m.enabled_intent = u8::from(t.enabled);
        Some(m)
    }

    pub(super) fn receive(&self, msg: &WireIpcMessage, now: WireFileTime) {
        let Some(t) = self.sent.get() else {
            return;
        };
        if !self.capable || !t.accepts(msg, now) {
            return;
        }
        let time = msg.timestamp_utc;
        let ticks = ((time.dw_high_date_time as u64) << 32) | time.dw_low_date_time as u64;
        if ticks <= self.last_timestamp.get() {
            return;
        }
        let asio = {
            let st = lock_state();
            if st.snapshot.phase != ExclusiveRuntimePhase::Active || Ticket::current(&st) != Some(t)
            {
                return;
            }
            !st.output_endpoint.is_empty()
        };
        let Some(sample) = display::decode(msg, asio) else {
            return;
        };
        self.last_timestamp.set(ticks);
        let now = Instant::now();
        let mut latest = LATEST.lock().unwrap_or_else(|e| e.into_inner());
        if REQUEST.load(Ordering::Acquire) != t.epoch || UI_PID.load(Ordering::Acquire) != t.pid {
            return;
        }
        let fresh = latest.as_ref().filter(|p| {
            p.ticket == t
                && p.fresh(now)
                && p.snap.sample_rate == sample.sample_rate
                && p.snap.bit_depth == sample.bit_depth
        });
        let last_signal = if sample.active_signal {
            Some(now)
        } else {
            fresh.and_then(|p| p.last_signal)
        };
        let fresh =
            fresh.filter(|p| p.keep_history(now, crate::audio_viz::is_auto_reset_silence()));
        let snap = display::accumulate(
            sample,
            fresh.map(|p| (&p.snap, now.saturating_duration_since(p.when))),
        );
        *latest = Some(Published {
            ticket: t,
            when: now,
            last_signal,
            snap,
            source_rate: msg.ui_pid,
            source_bits: msg.hresult as u16,
        });
        drop(latest);
        if !self.reported.replace(true) {
            let (rate, bits) = (msg.active_sample_rate, msg.hardware_buffer_ms);
            let route = if asio { "ASIO" } else { "WASAPI" };
            crate::logger::info(
                "am_exclusive",
                &format!(
                    "first authenticated visualizer frame: {route} rate={rate} output_bits={bits}"
                ),
            );
        }
    }
}

struct Published {
    ticket: Ticket,
    when: Instant,
    last_signal: Option<Instant>,
    snap: LiveVisualizerSnapshot,
    source_rate: u32,
    source_bits: u16,
}
impl Published {
    fn keep_history(&self, now: Instant, auto_reset: bool) -> bool {
        !auto_reset
            || self
                .last_signal
                .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(2200))
    }

    fn fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.when) <= EXPIRE
    }
}
fn read<T>(f: impl FnOnce(&Published) -> T) -> Option<T> {
    let latest = LATEST.lock().unwrap_or_else(|e| e.into_inner());
    let p = latest.as_ref()?;
    let epoch = REQUEST.load(Ordering::Acquire);
    (p.ticket.epoch == epoch
        && epoch & 3 == 2
        && p.ticket.pid == UI_PID.load(Ordering::Acquire)
        && p.fresh(Instant::now()))
    .then(|| f(p))
}
pub(crate) fn snapshot() -> LiveVisualizerSnapshot {
    read(|p| p.snap.clone()).unwrap_or_else(|| LiveVisualizerSnapshot {
        device_id: "am-exclusive".into(),
        device_name: String::new(),
        sample_rate: 0,
        bit_depth: 0,
        nyquist_hz: 0.,
        ..Default::default()
    })
}
pub(crate) fn audio_frame() -> AudioVizFrame {
    read(|p| display::frame(&p.snap)).unwrap_or_default()
}
pub(crate) fn rhythm() -> (bool, f32, f32, f32, f32, [f32; 32]) {
    read(|p| {
        let s = &p.snap;
        (
            s.active_signal,
            s.bass_energy,
            s.mid_energy,
            s.high_energy,
            s.beat_pulse,
            s.spectrum_32,
        )
    })
    .unwrap_or_default()
}
pub(crate) fn source_for(pid: u32, item: u64, since: Instant) -> Option<(u32, Option<u16>)> {
    read(|p| {
        let owner =
            p.ticket.pid == pid && p.ticket.item == Some(item) && item != 0 && p.when >= since;
        (owner && p.source_rate != 0)
            .then_some((p.source_rate, (p.source_bits != 0).then_some(p.source_bits)))
    })
    .flatten()
}
