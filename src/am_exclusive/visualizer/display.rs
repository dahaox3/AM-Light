//! Render information from one authenticated display packet. Expensive
//! transforms happen once on the meter publisher, never on the UI thread.
use super::*;
use crate::audio_viz::estimate_cutoff_from_bins;

fn db(amplitude: f32) -> f32 {
    20. * amplitude.max(1.0e-6).log10()
}
fn spectrum_db(x: u8) -> f32 {
    (x as f32 - 254.) * 0.5
}

pub(super) fn decode(msg: &WireIpcMessage, asio: bool) -> Option<LiveVisualizerSnapshot> {
    let raw = &msg.as_bytes()[HEADER..];
    let word = |off: usize| u32::from_le_bytes(raw[off..off + 4].try_into().unwrap());
    let value = |off: usize| f32::from_bits(word(off));
    let rate = word(wire::RATE);
    let n = word(wire::FRAMES);
    let bits = msg.hardware_buffer_ms;
    let grid = word(wire::GRID);
    let clips = word(wire::CLIPS);
    let pl = value(wire::PEAK_L);
    let pr = value(wire::PEAK_R);
    let ll = value(wire::POWER_L);
    let rr = value(wire::POWER_R);
    let lr = value(wire::CROSS);
    let scale = value(wire::SCALE);
    if &raw[..4] != wire::TAG
        || !(8000..=768000).contains(&rate)
        || rate != msg.active_sample_rate
        || n as usize != wire::window_len(rate)
        || !(matches!(bits, 16 | 24 | 32) || (asio && matches!(bits, 18 | 20)))
        || !matches!(msg.ui_pid, 0 | 8000..=768000)
        || !matches!(msg.hresult, 0 | 16 | 24 | 32)
        || grid > 32
        || clips > n
        || !(1. / 64. ..=1.).contains(&scale)
        || ![pl, pr, ll, rr].iter().all(|v| (0.0..=1.).contains(v))
        || !lr.is_finite()
        || lr.abs() > (ll * rr).sqrt() + 1.0e-6
        || ll > pl * pl + 1.0e-6
        || rr > pr * pr + 1.0e-6
        || raw[wire::DB..].contains(&255)
        || raw[wire::SCOPE..wire::STAGE]
            .chunks_exact(2)
            .any(|s| s[0] > s[1])
    {
        return None;
    }
    let mean = (ll + rr) * 0.5;
    let peak = pl.max(pr);
    let rms = mean.sqrt();
    let active = peak > 0.00003162;
    let nyquist = rate as f32 * 0.5;
    let mut s = LiveVisualizerSnapshot {
        active_signal: active,
        audio_seq: NEXT_FRAME.fetch_add(1, Ordering::Relaxed),
        device_id: "am-exclusive".into(),
        device_name: if asio { "ASIO" } else { "WASAPI" }.into(),
        sample_rate: rate,
        bit_depth: bits as u16,
        channels: 2,
        nyquist_hz: nyquist,
        analyzed_frames: n as u64,
        clip_count: clips as u64,
        peak_db_l: db(pl),
        peak_db_r: db(pr),
        rms_db: db(rms),
        stereo_balance: ((rr.sqrt() - ll.sqrt()) / (rr.sqrt() + ll.sqrt()).max(1.0e-10))
            .clamp(-1., 1.),
        phase_correlation: (lr / (ll * rr).sqrt().max(1.0e-16)).clamp(-1., 1.),
        stereo_width_pct: if mean > 1.0e-15 {
            ((1. - lr / mean).clamp(0., 2.) * 0.5).sqrt() * 100.
        } else {
            0.
        },
        detected_bit_grid: if grid == 0 {
            "-".into()
        } else {
            format!("{grid}-bit")
        },
        soundstage_lr: Vec::with_capacity(wire::MONO_POINTS),
        soundstage_band_pts: Vec::with_capacity(wire::BAND_POINTS * wire::BANDS),
        tier_code: "exclusive".into(),
        verdict_title: if asio { "ASIO" } else { "WASAPI" }.into(),
        forensic_notes: String::new(),
        ..Default::default()
    };
    for (i, v) in raw[wire::DB..wire::LOW].iter().copied().enumerate() {
        s.inst_spectrum_db[i] = spectrum_db(v);
        s.inst_spectrum_low24_db[i] = spectrum_db(raw[wire::LOW + i]);
    }
    s.inst_cutoff_hz = estimate_cutoff_from_bins(&s.inst_spectrum_db, nyquist).0;
    let headroom = (-db(peak)).clamp(0., 18.);
    let unit = |x: u8| ((spectrum_db(x) + headroom + 66.) / 66.).clamp(0., 1.);
    if active {
        for i in 0..64 {
            s.spectrum_l_64[i] = unit(raw[wire::LEFT + i]);
            s.spectrum_r_64[i] = unit(raw[wire::RIGHT + i]);
            s.spectrum_64[i] = s.spectrum_l_64[i].max(s.spectrum_r_64[i]);
        }
    }
    for i in 0..32 {
        s.spectrum_32[i] = s.spectrum_64[2 * i].max(s.spectrum_64[2 * i + 1]);
    }
    for (i, v) in s.radial_120.iter_mut().enumerate() {
        let p = i as f32 * 63. / 119.;
        let a = p as usize;
        *v = s.spectrum_64[a] + (s.spectrum_64[(a + 1).min(63)] - s.spectrum_64[a]) * p.fract();
    }
    let mean_band = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
    s.bass_energy = mean_band(&s.spectrum_32[..9]);
    s.mid_energy = mean_band(&s.spectrum_32[9..22]);
    s.high_energy = mean_band(&s.spectrum_32[22..]);
    let point = |b: u8| (b as f32 - 127.) / 127. * scale;
    for (i, p) in raw[wire::SCOPE..wire::STAGE].chunks_exact(4).enumerate() {
        for j in 0..2 {
            s.wave_l[i * 2 + j] = point(p[j]);
            s.wave_r[i * 2 + j] = point(p[j + 2]);
        }
    }
    for (i, p) in raw[wire::STAGE..].chunks_exact(2).enumerate() {
        let (l, r) = (point(p[0]), point(p[1]));
        if i < wire::MONO_POINTS {
            s.soundstage_lr.push([l, r]);
        } else if l != 0. || r != 0. {
            s.soundstage_band_pts.push([
                l,
                r,
                ((i - wire::MONO_POINTS) / wire::BAND_POINTS) as f32,
            ]);
        }
    }
    Some(s)
}

pub(super) fn accumulate(
    mut s: LiveVisualizerSnapshot,
    prev: Option<(&LiveVisualizerSnapshot, Duration)>,
) -> LiveVisualizerSnapshot {
    let decay = prev.map_or(1., |(_, dt)| dt.as_secs_f32() * 1.15);
    let old = prev.map(|p| p.0);
    if let Some(p) = old {
        s.clip_count += p.clip_count;
        s.analyzed_frames += p.analyzed_frames;
        let rise = s.bass_energy - p.bass_energy;
        s.beat_triggered = s.active_signal && rise > 0.09;
        s.beat_pulse = if s.active_signal {
            (p.beat_pulse - decay * 3.).max(rise * 4.).clamp(0., 1.)
        } else {
            0.
        };
    }
    for i in 0..256 {
        s.peak_envelope_db[i] =
            s.inst_spectrum_db[i].max(old.map_or(-127., |p| p.peak_envelope_db[i]));
        s.peak_envelope_low24_db[i] =
            s.inst_spectrum_low24_db[i].max(old.map_or(-127., |p| p.peak_envelope_low24_db[i]));
    }
    for i in 0..64 {
        s.peaks_l_64[i] = s.spectrum_l_64[i].max(old.map_or(0., |p| p.peaks_l_64[i]) - decay);
        s.peaks_r_64[i] = s.spectrum_r_64[i].max(old.map_or(0., |p| p.peaks_r_64[i]) - decay);
        s.peaks_64[i] = s.peaks_l_64[i].max(s.peaks_r_64[i]);
    }
    for i in 0..32 {
        s.peaks_32[i] = s.peaks_64[i * 2].max(s.peaks_64[i * 2 + 1]);
    }
    (s.cutoff_hz, s.brickwall_drop_db, s.has_brickwall_cut) =
        estimate_cutoff_from_bins(&s.peak_envelope_db, s.nyquist_hz);
    s
}

pub(super) fn frame(s: &LiveVisualizerSnapshot) -> AudioVizFrame {
    AudioVizFrame {
        active_signal: s.active_signal,
        waveform: s
            .wave_l
            .chunks_exact(2)
            .zip(s.wave_r.chunks_exact(2))
            .map(|(l, r)| {
                l.iter()
                    .chain(r)
                    .copied()
                    .fold(0.0f32, |a, x| if a.abs() > x.abs() { a } else { x })
            })
            .collect(),
        spectrum: s.spectrum_32.to_vec(),
        peak_db_l: s.peak_db_l,
        peak_db_r: s.peak_db_r,
        rms_db: s.rms_db,
        crest_db: (s.peak_db_l.max(s.peak_db_r) - s.rms_db).max(0.),
        phase_correlation: s.phase_correlation,
        stereo_width_pct: s.stereo_width_pct,
        device_id: s.device_id.clone(),
        device_name: s.device_name.clone(),
        device_sample_rate: s.sample_rate,
        device_bit_depth: s.bit_depth,
        device_channels: s.channels,
    }
}
