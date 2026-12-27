//! Sample format negotiation and packing for ASIO's two planar output buffers.
use super::{Format, UNSUPPORTED};

pub fn layout(kind: i32, bits: u32, convert: bool) -> Result<Format, i32> {
    let (valid_bits, container_bits) = match kind {
        16 => (16, 16), 17 => (24, 24), 18 | 19 => (32, 32),
        24 => (16, 32), 25 => (18, 32), 26 => (20, 32), 27 => (24, 32),
        _ => return Err(UNSUPPORTED),
    };
    // The C++ converter quantizes only 16/24/32-bit output. Widening 16-bit
    // Q31 into an 18/20-bit slot is exact. Never silently truncate to those.
    if (!convert && (valid_bits < bits || kind == 19))
        || (matches!(valid_bits, 18 | 20) && valid_bits < bits)
    {
        return Err(UNSUPPORTED);
    }
    Ok(Format { valid_bits, container_bits, is_float: (kind == 19) as u32,
                ..Format::default() })
}

// Match the WASAPI conversion policy. The source rate is always tried first.
pub fn rates(source: u32, hint: u32, convert: bool) -> [u32; 20] {
    let mut result = [0; 20];
    result[0] = source;
    if !convert { return result; }
    let mut count = 1;
    for r in [hint, 8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000,
              64000, 88200, 96000, 176400, 192000, 352800, 384000, 705600, 768000] {
        if !(8000..=768000).contains(&r) || result[..count].contains(&r) { continue; }
        let key = |x: u32| (x < source, x.abs_diff(source));
        let mut i = count;
        while i > 1 && key(result[i-1]) > key(r) {
            result[i] = result[i-1];
            i -= 1;
        }
        result[i] = r;
        count += 1;
    }
    result
}

// All integer inputs have their sign bit at bit 31. ASIO Int32LSBxx uses
// signed, *right justified* values. Packed 16/24 use the high 2/3 Q31 bytes.
pub unsafe fn pack(dst: *mut u8, src: *const i32, count: u32, format: Format) {
    let bytes = (format.container_bits / 8) as usize;
    for frame in 0..count as usize {
        let sample = *src.add(frame * 2);
        let value = if format.is_float != 0 {
            (sample as f32 * (1.0 / 2147483648.0)).to_bits()
        } else {
            (sample >> (32 - format.valid_bits)) as u32
        };
        let p = dst.add(frame * bytes);
        match bytes {
            4 => p.cast::<u32>().write_unaligned(value),
            3 => {
                p.cast::<u16>().write_unaligned(value as u16);
                *p.add(2) = (value >> 16) as u8;
            }
            _ => p.cast::<u16>().write_unaligned(value as u16),
        }
    }
    let tail = (format.period_frames - count) as usize;
    core::ptr::write_bytes(dst.add(count as usize * bytes), 0, tail * bytes);
}
