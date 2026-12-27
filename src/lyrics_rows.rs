//! The readings, the pronunciation and the translation of the lyrics make room for themselves and
//! fade in when they are switched on, and go back the same way.

use crate::pace;

/// The place of the readings in [`ExtraRows`]; the pronunciation and the translation follow.
pub const READINGS: usize = 0;

/// How far each of them has come, from 0 to 1.
#[derive(Clone, Debug, Default)]
pub struct ExtraRows {
    on: [bool; 3],
    shown: [f32; 3],
    speed: [f32; 3],
}

impl ExtraRows {
    /// Other lyrics: what is switched on is there at once.
    pub fn snap(&mut self, on: [bool; 3]) {
        *self = Self { on, shown: on.map(f32::from), speed: [0.0; 3] };
    }

    pub fn aim(&mut self, on: [bool; 3]) {
        self.on = on;
    }

    pub fn step(&mut self, dt: f32, reduce_motion: bool) {
        if reduce_motion {
            self.snap(self.on);
            return;
        }
        for i in 0..3 {
            let target = f32::from(self.on[i]);
            pace::glide(&mut self.shown[i], &mut self.speed[i], target, dt, pace::PANEL, 0.002);
        }
    }

    pub fn shown(&self) -> [f32; 3] {
        self.shown
    }

    pub fn is_moving(&self) -> bool {
        self.shown != self.on.map(f32::from)
    }
}

/// The opacity of a row: it appears once there is some room, and is gone before that closes.
pub fn opacity(shown: f32) -> f32 {
    smooth((shown - 0.3) / 0.7)
}

/// The opacity of a text that wraps elsewhere once it has readings: it changes while unseen.
pub fn opacity_while_rewrapped(shown: f32) -> f32 {
    smooth((shown * 2.0 - 1.0).abs())
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_row_moves_alone_and_can_turn_back() {
        let mut rows = ExtraRows::default();
        rows.snap([true, false, true]);
        assert!(!rows.is_moving());
        rows.aim([true, true, true]);
        let mut last = 0.0;
        for _ in 0..8 {
            rows.step(1.0 / 60.0, false);
            let [readings, pronunciation, translation] = rows.shown();
            assert_eq!((readings, translation), (1.0, 1.0), "the others stay as they are");
            assert!(pronunciation > last && pronunciation < 1.0);
            last = pronunciation;
        }
        // Switched off on the way: it goes back from where it is.
        rows.aim([true, false, true]);
        rows.step(1.0 / 60.0, false);
        assert!((rows.shown()[1] - last).abs() < 0.15);
        for _ in 0..90 {
            rows.step(1.0 / 60.0, false);
        }
        assert!(!rows.is_moving());
        assert_eq!(rows.shown()[1], 0.0);
        rows.aim([false; 3]);
        rows.step(1.0 / 60.0, true);
        assert_eq!(rows.shown(), [0.0; 3], "no movement for those who do not want it");
    }
}
