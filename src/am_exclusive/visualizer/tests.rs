use super::*;

fn live_ticket() -> Ticket {
    Ticket {
        epoch: 6,
        token: WireGuid {
            data1: 21,
            ..WireGuid::ZERO
        },
        pid: 825,
        item: Some(329),
        enabled: true,
    }
}
fn timestamp(ticks: u64) -> WireFileTime {
    WireFileTime {
        dw_low_date_time: ticks as u32,
        dw_high_date_time: (ticks >> 32) as u32,
    }
}
fn packet(rate: u32, k: usize) -> (Ticket, WireIpcMessage) {
    let t = live_ticket();
    let mut msg = WireIpcMessage::new(FRAME, WIRE_ROLE_AGENT, t.pid, t.token);
    msg.agent_pid = t.pid;
    msg.enabled_intent = 1;
    msg.generation = t.epoch;
    msg.state = WIRE_STATE_ACTIVE;
    msg.active_sample_rate = rate;
    msg.ui_pid = rate;
    msg.hresult = 24;
    msg.hardware_buffer_ms = 32;
    msg.timestamp_utc = timestamp(50_000_000_000);
    let mut raw = *msg.as_bytes();
    let n = wire::window_len(rate);
    let pcm: Vec<_> = (0..n)
        .flat_map(|i| {
            let phase = (i * k) as f64 / n as f64 * std::f64::consts::TAU;
            let left = 0.4 * phase.sin() + 0.24 * (phase * 3.).cos() + 0.17 * (phase * 13.).sin();
            let right = 0.41 * (phase + 0.32).sin() + 0.19 * (phase * 2.).sin()
                - 0.09 * (phase * 11.).cos();
            [left, right].map(|x| (x * 8_388_607.).round() as i32 * 256)
        })
        .collect();
    assert_eq!(
        unsafe {
            analysis::aml_viz_analyze(
                pcm.as_ptr(),
                n as u32,
                rate,
                raw[HEADER..].as_mut_ptr(),
                wire::LENGTH as u32,
            )
        },
        1
    );
    (t, WireIpcMessage::from_bytes(&raw))
}

#[test]
fn no_messages_without_explicit_negotiation_and_active_sink() {
    let t = live_ticket();
    let mut hello = WireIpcMessage::new(WIRE_MSG_HELLO, WIRE_ROLE_AGENT, t.pid, t.token);
    hello.set_format("lc1");
    let mut ack = WireIpcMessage::new(WIRE_MSG_HELLO_ACK, WIRE_ROLE_BROKER, 2, t.token);
    assert!(Session::negotiate(&hello, &mut ack)
        .request(Some(t))
        .is_none());
    assert_eq!(ack.decode_format(), "");
    hello.endpoint_name = encode_utf16_fixed_buf::<IPC_ENDPOINT_NAME_CHARS>("viz1");
    let session = Session::negotiate(&hello, &mut ack);
    if !ASIO_AVAILABLE {
        assert!(session.request(Some(t)).is_none());
        return;
    }
    assert_eq!(ack.decode_format(), "viz1");
    assert_eq!(hello.decode_format(), "lc1");
    assert!(session
        .request(Some(Ticket {
            enabled: false,
            epoch: 5,
            ..t
        }))
        .is_none());
    let sub = session.request(Some(t)).unwrap();
    assert!(sub.msg_type == SUBSCRIBE && sub.enabled_intent == 1 && sub.generation == t.epoch);
    assert!(session.request(Some(t)).is_none());
    let disable = session
        .request(Some(Ticket {
            enabled: false,
            epoch: 9,
            ..t
        }))
        .unwrap();
    assert!(disable.enabled_intent == 0 && disable.generation > sub.generation);
    let renew = session.request(Some(Ticket { epoch: 14, ..t })).unwrap();
    assert!(renew.enabled_intent == 1 && renew.generation > disable.generation);
    assert!(session.request(None).is_none());
}

#[test]
fn visualizer_packets_require_live_intent_and_fresh_epoch() {
    let (t, msg) = packet(44100, 15);
    let now = timestamp(50_000_040_000);
    assert!(t.accepts(&msg, now));
    assert!(!t.accepts(&msg, timestamp(50_005_500_000)));
    assert!(!t.accepts(&msg, timestamp(49_995_500_000)));
    for wrong in [
        Ticket {
            enabled: false,
            ..t
        },
        Ticket {
            pid: t.pid + 1,
            ..t
        },
        Ticket {
            token: WireGuid::ZERO,
            ..t
        },
        Ticket { epoch: 10, ..t },
    ] {
        assert!(!wrong.accepts(&msg, now));
    }
    let mut bad = msg;
    bad.role = WIRE_ROLE_BROKER;
    assert!(!t.accepts(&bad, now));
    let mut sm = ExclusiveStateMachine::new();
    sm.snapshot.desired_enabled = true;
    sm.on_agent_connected(t.pid, t.token);
    sm.enqueue_transport(ExclusiveTransportEvent::PlaybackState {
        playing: true,
        queue_item: t.item.unwrap(),
    });
    assert_eq!(Ticket::from_state(&sm, 6, t.pid), Some(t));
    sm.enqueue_transport(ExclusiveTransportEvent::SeekBegin);
    assert!(!Ticket::from_state(&sm, 10, t.pid).unwrap().enabled);
    sm.enqueue_transport(ExclusiveTransportEvent::SeekCommit);
    assert!(Ticket::from_state(&sm, 14, t.pid).unwrap().enabled);
    sm.enqueue_transport(ExclusiveTransportEvent::PlaybackState {
        playing: false,
        queue_item: 0,
    });
    assert!(!Ticket::from_state(&sm, 18, 0).unwrap().enabled);
    // Reattaching while already playing may have no matching queue identity.
    // Metering can resume, but it cannot describe any track's decoded format.
    sm.snapshot.phase = ExclusiveRuntimePhase::Active;
    assert!(!Ticket::from_state(&sm, 18, 0).unwrap().enabled);
    assert!(!Ticket::from_state(&sm, 18, t.pid + 1).unwrap().enabled);
    let live = Ticket::from_state(&sm, 18, t.pid).unwrap();
    assert!(live.enabled && live.item.is_none());
    assert!(!Ticket::from_state(&sm, 21, t.pid).unwrap().enabled);
    sm.snapshot.external_broker = true;
    assert_eq!(Ticket::from_state(&sm, 22, t.pid), None);
}

#[test]
fn silent_output_respects_hold_and_expiry_without_reusing_stale_frames() {
    let now = Instant::now();
    let recent = Published {
        ticket: live_ticket(),
        when: now,
        last_signal: Some(now),
        snap: test_snapshot(48000, 5, false, None),
        source_rate: 0,
        source_bits: 0,
    };
    assert!(recent.fresh(now + Duration::from_millis(290)));
    assert!(!recent.fresh(now + Duration::from_millis(301)));
    assert!(recent.keep_history(now + Duration::from_millis(2199), true));
    assert!(!recent.keep_history(now + Duration::from_millis(2200), true));
    assert!(recent.keep_history(now + Duration::from_secs(3), false));
}

#[test]
fn asio_slot_precision_is_independent_of_source_precision() {
    let (_, mut msg) = packet(48000, 15);
    for slot in [18, 20] {
        msg.hardware_buffer_ms = slot;
        msg.hresult = 16;
        let sample = display::decode(&msg, true).unwrap();
        assert_eq!(sample.bit_depth, slot as u16);
        assert!(sample.active_signal);
        assert!(display::decode(&msg, false).is_none());
        msg.hresult = slot as i32;
        assert!(display::decode(&msg, true).is_none());
    }
}

#[test]
fn invalid_meter_payloads_never_publish() {
    let (_, msg) = packet(96000, 10);
    for (off, v) in [
        (0, 0),
        (wire::RATE, 44100),
        (wire::FRAMES, 0),
        (wire::CROSS, f32::NAN.to_bits()),
        (wire::PEAK_R, 2.0f32.to_bits()),
        (wire::GRID, 33),
        (wire::DB, 255),
        (wire::SCALE, 0),
    ] {
        let mut raw = *msg.as_bytes();
        raw[HEADER + off..HEADER + off + 4].copy_from_slice(&v.to_le_bytes());
        assert!(display::decode(&WireIpcMessage::from_bytes(&raw), true).is_none());
    }
    let mut bad = msg;
    bad.hardware_buffer_ms = 224;
    assert!(display::decode(&bad, true).is_none());
    let mut bad = msg;
    bad.hresult = 0x10018;
    assert!(display::decode(&bad, true).is_none());
}

pub(crate) fn test_snapshot(
    rate: u32,
    k: usize,
    asio: bool,
    previous: Option<&LiveVisualizerSnapshot>,
) -> LiveVisualizerSnapshot {
    let (_, msg) = packet(rate, k);
    let new = display::decode(&msg, asio).unwrap();
    display::accumulate(new, previous.map(|s| (s, Duration::from_millis(33))))
}
#[test]
fn actual_stereo_features_reach_inspector_and_lyrics_for_both_routes() {
    for (rate, asio) in [(44100, true), (96000, true), (192000, true), (48000, false)] {
        let s = test_snapshot(rate, 5, asio, None);
        assert_eq!(s.device_name, if asio { "ASIO" } else { "WASAPI" });
        assert_eq!((s.sample_rate, s.bit_depth, s.channels), (rate, 32, 2));
        assert_eq!(s.detected_bit_grid, "24-bit");
        let f = display::frame(&s);
        assert!(f.active_signal && f.spectrum.len() == 32 && f.spectrum.iter().any(|v| *v > 0.6));
        assert!(f.spectrum.iter().all(|v| (0.0..=1.0).contains(v)));
        assert!(f.rms_db > -16. && f.rms_db < -6.);
        assert!(f.waveform.iter().any(|v| v.abs() > 0.2));
        assert!(s
            .soundstage_lr
            .iter()
            .any(|lr| lr[0].abs() > 0.1 && lr[1].abs() > 0.1));
        assert!(s.soundstage_band_pts.iter().any(|p| p[2] >= 2.));
        assert!(s.inst_spectrum_db.iter().any(|v| *v > -12.));
        assert!(s.inst_spectrum_low24_db.iter().any(|v| *v > -12.));
        assert!(s.phase_correlation.is_finite());
        let next = test_snapshot(rate, 40, asio, Some(&s));
        assert!(next.audio_seq > s.audio_seq && next.analyzed_frames > s.analyzed_frames);
        assert!(next
            .peak_envelope_db
            .iter()
            .zip(&s.peak_envelope_db)
            .all(|(n, p)| n >= p));
    }
}
