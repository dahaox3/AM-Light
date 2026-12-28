//! Read-only, no-heap analysis on the non-realtime side of the output meter.
//! The callback never enters this module. No PCM, phase arrays or ordered
//! soundstage points are put in the outgoing message.
use super::viz_packet as wire;

const MAX: usize = 8192;
const SCALE: f32 = 1.0 / 2147483648.0;
type Packet = [u8; wire::LENGTH];

fn set(out: &mut Packet, offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

// cos and sin of 2π / 2^k, indexed by k. Reuse a rotation per FFT stage,
// keeping the recurrence in double precision even for the longest window.
const ROT: [(f64, f64); 14] = [
    (1., 0.),
    (-1., 0.),
    (0., 1.),
    (0.7071067811865476, 0.7071067811865475),
    (0.9238795325112867, 0.3826834323650898),
    (0.9807852804032304, 0.19509032201612825),
    (0.9951847266721969, 0.0980171403295606),
    (0.9987954562051724, 0.049067674327418015),
    (0.9996988186962042, 0.024541228522912288),
    (0.9999247018391445, 0.012271538285719925),
    (0.9999811752826011, 0.006135884649154475),
    (0.9999952938095762, 0.003067956762965976),
    (0.9999988234517019, 0.0015339801862847655),
    (0.9999997058628822, 0.0007669903187427045),
];

fn fft(work: &mut [[f32; 2]]) {
    let bits = work.len().trailing_zeros();
    for i in 0..work.len() {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if j > i {
            work.swap(i, j);
        }
    }
    for (k, &(dc, ds)) in ROT.iter().enumerate().take(1 + bits as usize).skip(1) {
        let block = 1 << k;
        for group in work.chunks_exact_mut(block) {
            let mut c = 1.0_f64;
            let mut s = 0.0_f64;
            let (start, end) = group.split_at_mut(block / 2);
            for (u, v) in start.iter_mut().zip(end) {
                let re = c as f32 * v[0] + s as f32 * v[1];
                let im = c as f32 * v[1] - s as f32 * v[0];
                *v = [u[0] - re, u[1] - im];
                u[0] += re;
                u[1] += im;
                (c, s) = (c * dc - s * ds, s * dc + c * ds);
            }
        }
    }
}

// 0.5 dB cells. At this precision three terms of the atanh series on
// the normalized mantissa suffice and avoid any CRT dependency for log10.
fn power_byte(x: f32) -> u8 {
    if x < 1.0e-13 {
        return 0;
    }
    let bits = x.to_bits();
    let e = (bits >> 23) as i32 - 127;
    let m = f32::from_bits((bits & 0x7fffff) | 0x3f800000);
    let u = (m - 1.) / (m + 1.);
    let t = u * u;
    let ln = 2. * u * (1. + t * (1. / 3. + t * 0.2));
    (254.5 + 6.0206 * (e as f32 + ln * core::f32::consts::LOG2_E)).clamp(0., 254.) as u8
}

fn spectra(pcm: &[i32], rate: u32, out: &mut Packet) {
    // One packed real/imaginary transform for both channels. Keep the two
    // powers separate so polarity-inverted stereo never disappears in mono.
    let n = pcm.len() / 2;
    let mut work = [[0.0_f32; 2]; MAX];
    let data = &mut work[..n];
    let (dc, ds) = ROT[n.trailing_zeros() as usize];
    let (mut c, mut s) = (1., 0.);
    for (pair, slot) in pcm.chunks_exact(2).zip(data.iter_mut()) {
        // Periodic four-term Blackman-Harris; coherent gain = 0.35875.
        let c2 = 2. * c * c - 1.;
        let c3 = 2. * c * c2 - c;
        let w = (0.35875 - 0.48829 * c + 0.14128 * c2 - 0.01168 * c3) as f32 * SCALE;
        *slot = [pair[0] as f32 * w, pair[1] as f32 * w];
        (c, s) = (c * dc - s * ds, s * dc + c * ds);
    }
    fft(data);
    let norm = 1. / (n as f32 * 0.35875);
    let norm = norm * norm;
    let df = rate as f32 / n as f32;
    let zoom = 256. / (0.5 * rate as f32).min(24000.);
    let mut band = 0;
    let mut edge = 28.0;
    const STEP: f32 = 1.1067835968151638;
    let power = |r: f32, i: f32| (r * r + i * i) * norm;
    for i in 1..n / 2 {
        let [a, b] = data[i];
        let [c, d] = data[n - i];
        let l = power_byte(power(a + c, b - d));
        let r = power_byte(power(b + d, a - c));
        let both = l.max(r);
        let linear = wire::DB + i * 512 / n;
        out[linear] = out[linear].max(both);
        let hz = df * i as f32;
        let low = (hz * zoom) as usize;
        if low < 256 {
            out[wire::LOW + low] = out[wire::LOW + low].max(both);
        }
        // Take the maximum overlapping bin per musical band. At low
        // frequencies an FFT bin may straddle more than one band.
        while band < 64 && edge * STEP <= hz - 0.5 * df {
            band += 1;
            edge *= STEP;
        }
        let mut f = edge;
        for k in band..64 {
            if f >= hz + 0.5 * df {
                break;
            }
            out[wire::LEFT + k] = out[wire::LEFT + k].max(l);
            out[wire::RIGHT + k] = out[wire::RIGHT + k].max(r);
            f *= STEP;
        }
    }
}

// Scale only the *display* cells; the receiver applies the inverse factor.
// A single gain preserves the relative levels of the stereo pair and bands.
fn display_byte(value: f32) -> u8 {
    (value.clamp(-1., 1.) * 127. + 127.5) as u8
}

fn levels(pcm: &[i32], out: &mut Packet) -> f32 {
    let mut peak = [0.0f32; 2];
    let mut power = [0.0f64; 2];
    let mut cross = 0.0f64;
    let mut grid = 0u32;
    let mut clips = 0u32;
    let n = pcm.len() / 2;
    for lr in pcm.chunks_exact(2) {
        grid |= (lr[0] | lr[1]) as u32;
        for ch in 0..2 {
            let v = lr[ch] as f64 * SCALE as f64;
            peak[ch] = peak[ch].max(v.abs() as f32);
            power[ch] += v * v;
        }
        cross += lr[0] as f64 * lr[1] as f64 * (SCALE as f64 * SCALE as f64);
        if lr.iter().any(|&x| x == i32::MIN || x == i32::MAX) {
            clips += 1;
        }
    }
    set(out, wire::GRID, 32 - grid.trailing_zeros());
    set(out, wire::CLIPS, clips);
    set(out, wire::PEAK_L, peak[0].to_bits());
    set(out, wire::PEAK_R, peak[1].to_bits());
    set(out, wire::POWER_L, ((power[0] / n as f64) as f32).to_bits());
    set(out, wire::POWER_R, ((power[1] / n as f64) as f32).to_bits());
    set(out, wire::CROSS, ((cross / n as f64) as f32).to_bits());
    let scale = peak[0].max(peak[1]);
    let gain = if scale == 0. {
        1.
    } else {
        (0.88 / scale).clamp(1., 64.)
    };
    set(out, wire::SCALE, (1. / gain).to_bits());
    if grid == 0 {
        out[wire::SCOPE..].fill(127);
        return 0.;
    }
    for i in 0..wire::COLUMNS {
        let mut lo = [i32::MAX; 2];
        let mut hi = [i32::MIN; 2];
        let start = i * n / wire::COLUMNS;
        let end = (i + 1) * n / wire::COLUMNS;
        for pair in pcm[2 * start..2 * end].chunks_exact(2) {
            for ch in 0..2 {
                lo[ch] = lo[ch].min(pair[ch]);
                hi[ch] = hi[ch].max(pair[ch]);
            }
        }
        for ch in 0..2 {
            let p = wire::SCOPE + i * 4 + ch * 2;
            out[p] = display_byte(lo[ch] as f32 * SCALE * gain);
            out[p + 1] = display_byte(hi[ch] as f32 * SCALE * gain);
        }
    }
    gain
}

const SIDE: usize = 63;
type Density = [u16; SIDE * SIDE];
fn hit(bins: &mut Density, l: f32, r: f32) {
    let bin = |v: f32| (v.clamp(-1., 1.) * 31. + 31.5) as usize;
    bins[bin(l) * SIDE + bin(r)] += 1;
}

// Equal-mass quantiles of the 2D histogram. The packet holds a plot of
// stereo density, not a decimated time series or raw samples.
fn emit_density(bins: &Density, total: usize, out: &mut [u8]) {
    let mut accum = 0;
    let mut j = 0;
    for (i, &count) in bins.iter().enumerate() {
        accum += count as usize;
        while j < out.len() && (j + 1) * total <= accum * out.len() {
            out[j] = (i / SIDE * 4 + 3) as u8;
            out[j + 1] = (i % SIDE * 4 + 3) as u8;
            j += 2;
        }
        if j == out.len() {
            break;
        }
    }
}

fn soundstage(pcm: &[i32], rate: u32, gain: f32, out: &mut Packet) {
    let a = [160., 500., 2000., 6000.].map(|fc: f32| {
        let x = (core::f32::consts::TAU * fc / rate as f32).min(2.64);
        // [1/1] Pade of exp(-x/256), followed by repeated squaring.
        let mut y = (1.0 - x / 512.) / (1.0 + x / 512.);
        for _ in 0..8 {
            y *= y;
        }
        1. - y
    });
    let mut bins = [[0u16; SIDE * SIDE]; 6];
    let mut lp = [[0f32; 2]; 4];
    let n = pcm.len() / 2;
    let warmup = n / 5;
    for (i, lr) in pcm.chunks_exact(2).enumerate() {
        let pair = [lr[0] as f32 * SCALE * gain, lr[1] as f32 * SCALE * gain];
        hit(&mut bins[0], pair[0], pair[1]);
        for (state, alpha) in lp.iter_mut().zip(a) {
            state[0] += alpha * (pair[0] - state[0]);
            state[1] += alpha * (pair[1] - state[1]);
        }
        if i < warmup {
            continue;
        }
        let mut prev = [0., 0.];
        for (band, tilt) in [0.88, 1.04, 1.18, 1.42, 1.78].into_iter().enumerate() {
            let next = if band == 4 { pair } else { lp[band] };
            hit(
                &mut bins[band + 1],
                (next[0] - prev[0]) * tilt,
                (next[1] - prev[1]) * tilt,
            );
            prev = next;
        }
    }
    let (all, per_band) = out[wire::STAGE..].split_at_mut(wire::MONO_POINTS * 2);
    emit_density(&bins[0], n, all);
    for (band, cells) in bins[1..]
        .iter()
        .zip(per_band.chunks_exact_mut(wire::BAND_POINTS * 2))
    {
        emit_density(band, n - warmup, cells);
    }
}

/// Only called from the non-realtime meter publisher.
///
/// # Safety
/// Input must point to `frames` readable interleaved Q31 stereo frames.
/// Output must be a disjoint writable buffer of `capacity` bytes.
#[no_mangle]
pub unsafe extern "C" fn aml_viz_analyze(
    q31_lr: *const i32,
    frames: u32,
    rate: u32,
    out: *mut u8,
    capacity: u32,
) -> i32 {
    if q31_lr.is_null()
        || !q31_lr.is_aligned()
        || out.is_null()
        || (capacity as usize) < wire::LENGTH
        || !(8_000..=768_000).contains(&rate)
        || frames as usize != wire::window_len(rate)
    {
        return 0;
    }
    let pcm = unsafe { core::slice::from_raw_parts(q31_lr, frames as usize * 2) };
    let out = unsafe { &mut *out.cast::<Packet>() };
    out.fill(0);
    out[..4].copy_from_slice(wire::TAG);
    set(out, wire::RATE, rate);
    set(out, wire::FRAMES, frames);
    let gain = levels(pcm, out);
    if gain > 0. {
        spectra(pcm, rate, out);
        soundstage(pcm, rate, gain, out);
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tone(rate: u32, bin: usize) -> Vec<i32> {
        let n = wire::window_len(rate);
        (0..n)
            .flat_map(|i| {
                let phase = core::f64::consts::TAU * (i * bin) as f64 / n as f64;
                let x = (phase.sin() * 16_384.).round() as i32 * 65536;
                [x, -x]
            })
            .collect()
    }

    fn analyze(pcm: &[i32], rate: u32) -> Packet {
        let before = pcm.to_vec();
        let mut buffer = [0xa5u8; wire::LENGTH + 2];
        let ptr = buffer[1..].as_mut_ptr();
        assert_eq!(
            unsafe {
                aml_viz_analyze(
                    pcm.as_ptr(),
                    (pcm.len() / 2) as u32,
                    rate,
                    ptr,
                    wire::LENGTH as u32,
                )
            },
            1
        );
        assert_eq!(pcm, before.as_slice());
        assert_eq!(buffer[0], 0xa5);
        assert_eq!(buffer[wire::LENGTH + 1], 0xa5);
        buffer[1..1 + wire::LENGTH].try_into().unwrap()
    }
    #[test]
    fn stereo_meters_detect_inverted_tone_and_preserve_bits() {
        for rate in [44100, 48000, 88200, 96000, 176400, 192000, 384000] {
            let pcm = tone(rate, 40);
            let packet = analyze(&pcm, rate);
            let word = |p| u32::from_le_bytes(packet[p..p + 4].try_into().unwrap());
            assert_eq!(&packet[..4], wire::TAG);
            assert_eq!(word(wire::RATE), rate);
            assert_eq!(word(wire::GRID), 16);
            assert_eq!(word(wire::CLIPS), 0);
            assert_eq!(word(wire::PEAK_L), 0.5f32.to_bits());
            assert!((f32::from_bits(word(wire::POWER_L)) - 0.125).abs() < 0.00001);
            assert!((f32::from_bits(word(wire::CROSS)) + 0.125).abs() < 0.00001);
            let n = pcm.len() / 2;
            assert_eq!(packet[wire::DB + 40 * 512 / n], 242);
            let low =
                (40.0 * rate as f32 / n as f32 * 256. / (0.5 * rate as f32).min(24000.)) as usize;
            assert_eq!(packet[wire::LOW + low], 242);
            assert_eq!(
                &packet[wire::LEFT..wire::RIGHT],
                &packet[wire::RIGHT..wire::SCOPE]
            );
            assert!(packet[wire::STAGE..wire::STAGE + 192]
                .chunks_exact(2)
                .all(|p| (p[0] as i32 + p[1] as i32 - 254).abs() <= 4));
            assert!(packet[wire::STAGE + 192..].iter().any(|v| *v != 127));
        }
    }
    #[test]
    fn silence_is_valid_and_single_channel_is_not_mirrored() {
        let mut pcm = tone(192000, 1732);
        for p in pcm.chunks_exact_mut(2) {
            p[1] = 0;
        }
        let packet = analyze(&pcm, 192000);
        assert_eq!(packet[wire::DB + 1732 * 512 / 8192], 242);
        assert!(packet[wire::LOW..wire::LEFT].iter().all(|b| *b < 70));
        assert!(packet[wire::RIGHT..wire::SCOPE].iter().all(|b| *b < 20));
        pcm.fill(0);
        let silence = analyze(&pcm, 192000);
        assert!(silence[wire::DB..wire::SCOPE].iter().all(|b| *b == 0));
        assert!(silence[wire::SCOPE..].iter().all(|b| *b == 127));
        assert_eq!(silence[wire::GRID], 0);
    }
    #[test]
    fn analyzer_declines_invalid_inputs_without_writing() {
        let input = vec![0; 4096];
        let mut out = [0xadu8; wire::LENGTH];
        for (n, rate, cap) in [
            (2047, 44100, 1600),
            (2048, 96000, 1600),
            (2048, 0, 1600),
            (2048, 44100, 1599),
        ] {
            assert_eq!(
                unsafe { aml_viz_analyze(input.as_ptr(), n, rate, out.as_mut_ptr(), cap) },
                0
            );
        }
        assert_eq!(
            unsafe { aml_viz_analyze(core::ptr::null(), 2048, 44100, out.as_mut_ptr(), 1600) },
            0
        );
        assert!(out.iter().all(|b| *b == 0xad));
    }
}
