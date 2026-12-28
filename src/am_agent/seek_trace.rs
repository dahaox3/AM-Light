//! Seek diagnostics use existing command replies and playback events only.
//! Never log a plist, an error payload or a track identifier. A command's
//! currentTime, when present, is an observation, not an audio frame timestamp.
use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct SeekTrace {
    started: Instant,
    item: u64,
    command: u64,
    requested: f64,
    during_ms: Option<u64>,
    completed: Option<Instant>,
}

fn position_ms(t: f64) -> Option<u64> {
    (0.0..=86_400.0)
        .contains(&t)
        .then(|| (t * 1000.0).round() as u64)
}

fn reply_ms(reply: &PlistValue) -> Option<u64> {
    let root = reply.get("responseDict").unwrap_or(reply);
    root.get("currentTime")
        .or_else(|| root.get("time")?.get("currentTime"))
        .or_else(|| root.get("nowplaying")?.get("currentTime"))
        .and_then(PlistValue::as_f64)
        .and_then(position_ms)
}

impl SharedSnapshot {
    pub(super) fn start_seek_trace(&mut self, requested: f64, started: Instant) {
        self.seek_trace = self.pqi_id.filter(|&item| item != 0).map(|item| SeekTrace {
            started,
            item,
            command: self.cmd_epoch,
            requested,
            during_ms: None,
            completed: None,
        });
    }

    fn finish_seek_trace(&mut self, started: Instant, ok: bool, now: Instant) -> Option<u64> {
        let trace = self.seek_trace.as_mut().filter(|t| t.started == started)?;
        let during = trace.during_ms;
        if ok && self.pqi_id == Some(trace.item) && self.cmd_epoch == trace.command {
            trace.completed = Some(now);
        } else {
            self.seek_trace = None;
        }
        during
    }

    pub(super) fn seek_event_ms(&mut self, t: f64, now: Instant) -> Option<(u64, u128)> {
        let trace = self.seek_trace.as_mut()?;
        if self.pqi_id != Some(trace.item)
            || self.cmd_epoch != trace.command
            || !self.active
            || !self.connected
            || (trace.completed.is_none() && self.seeking_in_flight == 0)
        {
            self.seek_trace = None;
            return None;
        }
        let current = position_ms(t)?;
        let Some(complete) = trace.completed else {
            if self.seeking_in_flight > 0 && (t - trace.requested).abs() <= 0.35 {
                trace.during_ms.get_or_insert(current);
            }
            return None;
        };
        let elapsed = now.checked_duration_since(complete)?;
        if elapsed > Duration::from_secs(5) {
            self.seek_trace = None;
            return None;
        }
        if t <= AUDIO_ONSET_MIN_ADVANCE_SEC
            || self.seeking_in_flight > 0
            || (t - trace.requested).abs() > elapsed.as_secs_f64() + 1.0
        {
            return None;
        }
        self.seek_trace = None;
        Some((current, elapsed.as_millis()))
    }
}

pub(super) fn record_result(
    started: Instant,
    requested: f64,
    name: &str,
    reply: Option<&PlistValue>,
) {
    let now = Instant::now();
    let (kind, reply_time) = match name {
        "SetPositionWithConfirmation" => ("confirmed", reply.and_then(reply_ms)),
        "SetPosition" => ("fallback", reply.and_then(reply_ms)),
        // The reconnect helper returns the queue-start reply. Its nested
        // seek reply is not available here, so do not label it a position.
        "StartOrQueuePlayback" => ("reconnect-start", None),
        _ => ("unavailable", None),
    };
    let ok = reply.is_some_and(|r| r.get("err").and_then(PlistValue::as_i64).unwrap_or(0) == 0);
    let during = SHARED
        .try_write()
        .ok()
        .and_then(|mut s| s.finish_seek_trace(started, ok, now));
    crate::logger::info("audio-clock", &format!(
        "seek result={kind} ok={ok} request_ms={:?} reply_ms={:?} during_ms={during:?} elapsed_ms={}",
        position_ms(requested), reply_time, now.saturating_duration_since(started).as_millis()
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_clock_whitelists_only_numeric_current_time() {
        let v = PlistValue::dict([(
            "responseDict",
            PlistValue::dict([
                (
                    "time",
                    PlistValue::dict([("currentTime", PlistValue::Real(139.246541))]),
                ),
                ("duration", PlistValue::UInt(30)),
            ]),
        )]);
        assert_eq!(reply_ms(&v), Some(139_247));
        assert_eq!(
            reply_ms(&PlistValue::dict([("duration", PlistValue::UInt(30))])),
            None
        );
        for bad in [
            PlistValue::String("42".into()),
            PlistValue::Bool(true),
            PlistValue::Real(f64::NAN),
            PlistValue::Int(-1),
            PlistValue::UInt(u64::MAX),
        ] {
            assert_eq!(reply_ms(&PlistValue::dict([("currentTime", bad)])), None);
        }
    }

    #[test]
    fn seek_clock_reports_once_and_expires_on_failure_or_change() {
        let at = Instant::now();
        let done = at + Duration::from_millis(111);
        let event = done + Duration::from_millis(520);
        let mut s = SharedSnapshot::default();
        s.active = true;
        s.connected = true;
        s.pqi_id = Some(12);
        s.start_seek_trace(139.2, at);
        s.seeking_in_flight = 1;
        assert_eq!(s.seek_event_ms(139.21, at), None);
        assert_eq!(s.finish_seek_trace(at, true, done), Some(139_210));
        s.seeking_in_flight = 0;
        let mut changed = s.clone();
        changed.pqi_id = Some(13);
        assert_eq!(changed.seek_event_ms(139.5, event), None);
        assert_eq!(s.seek_event_ms(31.0, event), None);
        assert_eq!(s.seek_event_ms(139.5, event), Some((139_500, 520)));
        assert_eq!(s.seek_event_ms(139.5, event), None);
        s.start_seek_trace(139.2, at);
        s.finish_seek_trace(at, false, done);
        assert_eq!(s.seek_event_ms(139.5, event), None);
        s.start_seek_trace(139.2, at);
        s.finish_seek_trace(at, true, done);
        assert_eq!(s.seek_event_ms(139.5, done + Duration::from_secs(6)), None);
    }
}
