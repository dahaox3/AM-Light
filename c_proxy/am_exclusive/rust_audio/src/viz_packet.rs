//! Fixed-size, non-audio payload shared by the private analyzer and the player.
//! The existing wire envelope has exactly 1600 bytes after its 80-byte header.
//! Only reduced display features cross that boundary. All integers and floats
//! are little-endian. Byte 0 of an FFT bucket represents the -127 dBFS floor.
pub const LENGTH: usize = 1600;
pub const TAG: &[u8; 4] = b"AVZ1";
pub const RATE: usize = 4;
pub const FRAMES: usize = 8;
pub const GRID: usize = 12;
pub const PEAK_L: usize = 16;
pub const PEAK_R: usize = 20;
pub const POWER_L: usize = 24;
pub const POWER_R: usize = 28;
pub const CROSS: usize = 32;
pub const CLIPS: usize = 36;
pub const SCALE: usize = 40; // inverse display gain for scope and stereo density
pub const DB: usize = 64; // 256 buckets up to Nyquist
pub const LOW: usize = DB + 256; // 256 buckets up to min(Nyquist, 24 kHz)
pub const LEFT: usize = LOW + 256; // 64 logarithmic bands per channel
pub const RIGHT: usize = LEFT + 64;
pub const SCOPE: usize = RIGHT + 64; // 96 columns of stereo min/max levels
pub const COLUMNS: usize = 96;
pub const STAGE: usize = SCOPE + 4 * COLUMNS;
pub const MONO_POINTS: usize = 96;
pub const BAND_POINTS: usize = 32;
pub const BANDS: usize = 5;
const _: () = assert!(STAGE + (MONO_POINTS + BANDS * BAND_POINTS) * 2 == LENGTH);

pub const fn window_len(rate: u32) -> usize {
    if rate <= 48_000 {
        2048
    } else if rate <= 96_000 {
        4096
    } else {
        8192
    }
}
