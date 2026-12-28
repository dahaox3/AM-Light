//! Geometry of the single player bar that stays in front of a Folia page transition.
//! The sheet spring is the only clock. Each frame is reversible, including after resize.
use super::*;

#[derive(Clone, Copy, Debug)]
pub(crate) struct BarOrigin {
    pub bar: RectF,
    pub compact: bool,
    pub buttons: [Option<RectF>; 5],
    pub lyrics: Option<RectF>,
    pub cover: Option<RectF>,
    pub title: RectF,
    pub artist: RectF,
    pub progress: Option<RectF>,
    pub labels: Option<(RectF, RectF)>,
}

impl BarOrigin {
    pub(crate) fn compact(bar: RectF, single_line: bool, with_progress: bool, folia: bool) -> Self {
        let reserve = if folia { 36.0 } else { 0.0 };
        let mut buttons = [None; 5];
        for (i, slot) in buttons[1..4].iter_mut().enumerate() {
            *slot = Some(RectF::new(
                bar.right() - 132.0 - reserve + i as f32 * 40.0,
                bar.y + 8.0,
                40.0,
                40.0,
            ));
        }
        let y = if single_line { 17.0 } else { 7.0 };
        Self {
            bar,
            buttons,
            lyrics: folia.then(|| RectF::new(bar.right() - 44.0, bar.center_y() - 16.0, 32.0, 32.0)),
            compact: true,
            cover: Some(RectF::new(bar.x + 10.0, bar.y + 8.0, 40.0, 40.0)),
            title: RectF::new(bar.x + 60.0, bar.y + y, bar.w - 198.0 - reserve, 22.0),
            artist: RectF::new(bar.x + 60.0, bar.y + 28.0, bar.w - 198.0 - reserve, 20.0),
            progress: with_progress
                .then(|| RectF::new(bar.x + 24.0, bar.bottom() - 4.0, bar.w - 48.0, 2.0)),
            labels: None,
        }
    }
}

/// Default home transport spacing and right-aligned controls. When there is
/// little room, keep the three compact transport keys and all four utilities.
pub(super) struct FoliaBarLayout {
    pub transport: [Option<RectF>; 5],
    pub utilities: [RectF; 4],
    pub cover: RectF,
    pub title: RectF,
    pub artist: RectF,
    pub time: Option<RectF>,
    pub line: RectF,
}

impl FoliaBarLayout {
    pub fn new(bar: RectF, duration: f64) -> Self {
        let modes = bar.w >= 562.0;
        let cy = bar.center_y();
        let mut x = bar.x + 12.0;
        let transport = std::array::from_fn(|i| {
            if !modes && matches!(i, 0 | 4) {
                return None;
            }
            let w = [28.0, 32.0, 38.0, 32.0, 28.0][i];
            let slot = RectF::new(x, cy - w * 0.5, w, w);
            x += w + 4.0;
            Some(slot)
        });
        let utilities = std::array::from_fn(|i| {
            RectF::new(bar.right() - 158.0 + i as f32 * 36.0, cy - 16.0, 32.0, 32.0)
        });
        let cover = RectF::new(x + 4.0, cy - 21.0, 42.0, 42.0);
        let left = cover.right() + 12.0;
        let right = utilities[0].x;
        let width = right - left - 6.0;
        let time = (duration > 0.5 && width >= 150.0)
            .then(|| RectF::new(left + width - 92.0, bar.y + 30.0, 92.0, 18.0));
        Self {
            transport,
            utilities,
            cover,
            title: RectF::new(left, bar.y + 11.0, width, 20.0),
            artist: RectF::new(left, bar.y + 30.0, width - if time.is_some() { 98.0 } else { 0.0 }, 18.0),
            time,
            line: RectF::new(cover.x, bar.bottom() - 6.0, right - cover.x - 8.0, 3.0),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BarMotion {
    pub from: BarOrigin,
    pub t: f32,
    pub shell: RectF,
    pub target: RectF,
    pub outgoing: f32,
    pub incoming: f32,
    pub ink: Color,
    pub secondary: Color,
    pub tint: Color,
    pub rim: Color,
    pub track: Color,
    pub elapsed: Color,
    pub light: bool,
    pub ink_t: f32,
    pub marquee_elapsed: f32,
    marquee_overflow: bool,
    pub progress_hover: f32,
    pub closing: bool,
    lift: f32,
}

fn ramp(start: f32, end: f32, value: f32) -> f32 {
    let t = ((value - start) / (end - start)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(super) fn blend_rect(a: RectF, b: RectF, t: f32) -> RectF {
    RectF::new(
        a.x + (b.x - a.x) * t,
        a.y + (b.y - a.y) * t,
        a.w + (b.w - a.w) * t,
        a.h + (b.h - a.h) * t,
    )
}

impl BarMotion {
    pub(crate) fn new(from: BarOrigin, win: RectF, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let target = custom_bottom_bar_rect(win);
        let mut shell = blend_rect(from.bar, target, t);
        // Compact transport starts to the right of the title and ends to its left.
        // Open a second lane inside the same glass while the two are crossing.
        let lift = if from.compact {
            44.0 * ramp(0.0, 0.22, t) * (1.0 - ramp(0.81, 1.0, t))
        } else {
            0.0
        };
        shell.y -= lift;
        shell.h += lift;
        let light = Theme::is_light();
        Self {
            from,
            t,
            shell,
            target,
            lift,
            outgoing: 1.0 - ramp(0.0, 0.44, t),
            incoming: if from.compact {
                ramp(0.80, 0.99, t)
            } else if Self::bubble_has_to_cross(from) {
                ramp(0.69, 0.97, t)
            } else {
                ramp(0.44, 0.83, t)
            },
            ink: Theme::text_primary(),
            secondary: Theme::text_secondary(),
            tint: Theme::glass_bar_fill(),
            rim: Theme::glass_rim_light(),
            track: if from.compact || light {
                Theme::ink(0.12)
            } else {
                PROGRESS_TRACK_BG_COLOR
            },
            elapsed: if from.compact {
                Theme::ink(0.72)
            } else if light {
                Color::rgba(29, 29, 31, 0.82)
            } else {
                Color::rgba(255, 255, 255, 0.86)
            },
            light,
            ink_t: if light { ramp(0.26, 0.40, t) } else { t },
            marquee_elapsed: 0.0,
            marquee_overflow: false,
            progress_hover: 0.0,
            closing: false,
        }
    }

    /// Follow the actual home marquee, including its rest interval. Unwrap its
    /// phase around the previous frame so the nearest resting edge never flips
    /// while the sheet is reversing. No title timer runs on the settled page.
    pub(crate) fn follow_marquee(&mut self, elapsed: f32, width: f32, previous: &mut Option<f32>) {
        use crate::d2d_renderer::{eval_marquee_scroll, MARQUEE_DEFAULT_GAP_DIP as GAP,
            MARQUEE_DEFAULT_PAUSE_SEC as PAUSE, MARQUEE_DEFAULT_SPEED_DIP_S as SPEED};
        if width <= self.from.title.w + 0.5 || self.from.compact {
            *previous = None;
            return;
        }
        self.marquee_overflow = true;
        let offset = eval_marquee_scroll(elapsed, width, self.from.title.w, SPEED, GAP, PAUSE).0;
        let span = width + GAP;
        let prior = previous.unwrap_or(0.0);
        let signed = offset + ((prior - offset) / span).round() * span;
        *previous = Some(signed);
        let weight = 1.0 - ramp(0.0, 0.82, self.t);
        if weight > 0.0 && signed.abs() > 0.01 {
            self.marquee_elapsed = (signed * weight).rem_euclid(span) / SPEED;
        }
    }

    fn bubble_has_to_cross(from: BarOrigin) -> bool {
        from.lyrics.is_some_and(|rect| (from.bar.right() - rect.x - 122.0).abs() > 0.1)
    }

    /// Keep the home Lyrics key alive throughout. With custom slot ordering
    /// it travels between the old group fading out and the new one fading in.
    pub(super) fn lyrics_button(&self, target: RectF) -> (RectF, f32) {
        let mut dest = target;
        dest.x += self.shell.right() - self.target.right();
        dest.y = self.shell.bottom() - (self.shell.h - self.lift + dest.h) * 0.5;
        let Some(source) = self.from.lyrics else { return (dest, self.incoming) };
        let phase = if self.from.compact { ramp(0.49, 0.80, self.t) }
                    else { ramp(0.41, 0.69, self.t) };
        dest.x += (self.from.bar.right() - source.x - 122.0) * (phase - 1.0);
        (dest, 1.0)
    }

    pub(super) fn button(&self, i: usize, target: RectF) -> (RectF, f32) {
        if let Some(source) = self.from.buttons[i] {
            let t = if self.from.compact {
                ramp(0.18, 0.87, self.t)
            } else {
                self.t
            };
            let mut rect = blend_rect(source, target, t);
            // The lower lane follows the physical bottom of the capsule.
            rect.y = self.shell.bottom() - (self.shell.h - self.lift + rect.h) * 0.5;
            (rect, 1.0)
        } else {
            let mut rect = target;
            rect.x += self.shell.x - self.target.x;
            rect.y = self.shell.bottom() - (self.shell.h - self.lift + rect.h) * 0.5;
            // Missing home slots only materialize once their neighbours have
            // cleared the gap, particularly the compact cover moving past Repeat.
            let start = if self.from.compact { 0.89 } else { 0.84 };
            (rect, ramp(start, 1.0, self.t))
        }
    }

    pub(super) fn artwork_alpha(&self) -> f32 {
        if self.from.cover.is_some() {
            1.0
        } else {
            ramp(0.86, 1.0, self.t)
        }
    }

    // The compact cover and its text clear the last button while the two
    // lanes are still separated. Keep them at a constant gap on that path.
    fn metadata_x(&self, source: RectF, target: RectF) -> f32 {
        if self.from.compact {
            let old = source.x - self.from.bar.x;
            let new = target.x - self.target.x;
            self.shell.x + old + (new - old) * ramp(0.0, 0.89, self.t)
        } else {
            source.x + (target.x - source.x) * self.t
        }
    }

    pub(super) fn artwork(&self, target: RectF) -> RectF {
        let source = self.from.cover.unwrap_or_else(|| {
            RectF::new(
                self.from.title.x - 52.0,
                self.from.title.y,
                target.w,
                target.h,
            )
        });
        let mut rect = blend_rect(source, target, self.t);
        rect.x = self.metadata_x(source, target);
        rect.y = self.shell.y + (self.shell.h - self.lift - rect.h) * 0.5;
        rect
    }

    // Width follows the moving right edge. Reserve room before the new
    // utility group appears and release space only after the old one leaves.
    fn right_edge(&self, source: RectF, target: RectF) -> f32 {
        let old = self.from.bar.right() - source.right();
        let new = self.target.right() - target.right();
        let phase = if new > old {
            ramp(0.0, 0.44, self.t)
        } else {
            ramp(0.44, 0.97, self.t)
        };
        self.shell.right() - (old + (new - old) * phase)
    }

    pub(super) fn text(&self, target: RectF, artist: bool) -> RectF {
        let source = if artist {
            self.from.artist
        } else {
            self.from.title
        };
        let mut rect = blend_rect(source, target, self.t);
        rect.y -= self.lift;
        if self.from.compact {
            let right = rect.right();
            rect.x = self.metadata_x(source, target);
            rect.w = (right - rect.x).max(1.0);
        } else {
            rect.w = (self.right_edge(source, target) - rect.x).max(1.0);
            // The marquee renderer deliberately resets when the label fits.
            // Finish aligning the title before giving it the extra room.
            if !artist && self.marquee_overflow && rect.w > source.w {
                rect.w = source.w + (rect.w - source.w) * ramp(0.82, 1.0, self.t);
            }
        }
        rect
    }

    pub(super) fn line(&self, target: RectF) -> RectF {
        let Some(source) = self.from.progress else {
            return RectF::new(
                self.shell.x + target.x - self.target.x,
                self.shell.bottom() + target.y - self.target.bottom(),
                (self.shell.w + target.w - self.target.w).max(1.0),
                target.h,
            );
        };
        let mut rect = blend_rect(source, target, self.t);
        if !self.from.compact {
            rect.w = (self.right_edge(source, target) - rect.x).max(1.0);
        }
        rect
    }

    pub(super) fn paint_glass(&self, r: &mut D2DRenderer, glass_off: bool) {
        let t = self.t;
        let radius = self.shell.h * 0.5;
        r.draw_player_bar_glass(
            self.shell,
            radius,
            glass_off,
            self.light.then_some((self.tint, self.rim, t)),
        );
        // The solid and frosted backends use the renderer's current appearance
        // for their substrate, independently of the specified tint.
        if self.light && t < 1.0 {
            let strength = if glass_off { 1.0 } else { 0.44 };
            r.fill_rounded_rect(
                self.shell,
                radius,
                self.tint.with_alpha(strength * (1.0 - t)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn separate(a: RectF, b: RectF) -> bool {
        a.right() <= b.x + 0.001
            || b.right() <= a.x + 0.001
            || a.bottom() <= b.y + 0.001
            || b.bottom() <= a.y + 0.001
    }

    #[test]
    fn webview_overlay_folia_bar_compact_cover_and_controls_pass_without_overlapping() {
        for width in [420.0, 440.0, 468.0, 510.0, 609.0, 610.0, 619.0] {
            let win = RectF::new(0.0, 0.0, width, 780.0);
            let bar = RectF::new(14.0, 649.0, width - 28.0, 56.0);
            let from = BarOrigin::compact(bar, false, true, true);
            let target = custom_bottom_bar_rect(win);
            let FoliaBarLayout { cover, title, artist, line, utilities, transport, .. } =
                FoliaBarLayout::new(target, 180.0);
            let home = BarMotion::new(from, win, 0.0);
            let end = BarMotion::new(from, win, 1.0);
            assert_eq!(home.shell, bar);
            assert_eq!(home.artwork(cover), from.cover.unwrap());
            assert_eq!(home.text(title, false), from.title);
            assert_eq!(home.line(line), from.progress.unwrap());
            assert_eq!(home.lyrics_button(utilities[1]), (from.lyrics.unwrap(), 1.0));
            assert_eq!(end.shell, target);
            assert_eq!(end.artwork(cover), cover);
            assert_eq!(end.text(title, false), title);
            assert_eq!(end.line(line), line);
            assert_eq!(end.lyrics_button(utilities[1]), (utilities[1], 1.0));
            for frame in 0..=200 {
                let t = frame as f32 / 200.0;
                let motion = BarMotion::new(from, win, t);
                let art = motion.artwork(cover);
                let title = motion.text(title, false);
                let artist = motion.text(artist, true);
                let (bubble, visibility) = motion.lyrics_button(utilities[1]);
                assert_eq!(visibility, 1.0);
                for rect in [art, title, artist] {
                    assert!(separate(rect, bubble), "w={width} t={t} {rect:?} vs {bubble:?}");
                }
                if motion.incoming > 0.004 {
                    for i in [0, 2, 3] {
                        let mut rect = utilities[i];
                        rect.x += motion.shell.right() - target.right();
                        rect.y += motion.shell.bottom() - target.bottom();
                        assert!(separate(rect, bubble));
                        assert!(separate(rect, title) && separate(rect, artist));
                    }
                }
                assert!(art.right() + 8.0 <= title.x && title.w >= 50.0);
                assert!(motion.line(line).bottom() <= motion.shell.bottom());
                let mut prev = None;
                for (i, slot) in transport.into_iter().enumerate() {
                    let Some(dest) = slot else { continue };
                    let (btn, alpha) = motion.button(i, dest);
                    if alpha <= 0.004 {
                        continue;
                    }
                    if let Some(previous) = prev {
                        assert!(separate(previous, btn), "w={width} t={t} i={i}");
                    }
                    prev = Some(btn);
                    for rect in [art, title, artist, bubble] {
                        assert!(
                            separate(rect, btn),
                            "w={width} t={t} i={i}: {rect:?} vs {btn:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn webview_overlay_folia_bar_marquee_keeps_the_same_phase_across_the_loop_seam() {
        let win = RectF::new(0.0, 0.0, 3840.0 / 2.25, 960.0);
        let bar = RectF::new(605.3333, 884.0, 760.0, 62.0);
        let mut from = BarOrigin::compact(bar, false, true, false);
        from.compact = false;
        from.title = RectF::new(bar.x + 248.0, bar.y + 11.0, 312.0, 20.0);
        from.lyrics = Some(RectF::new(bar.right() - 122.0, bar.y + 15.0, 32.0, 32.0));
        let mut prior = None;
        let layout = FoliaBarLayout::new(custom_bottom_bar_rect(win), 180.0);
        for (t, elapsed) in [(0.0, 5.0), (0.5, 5.0), (1.0, 5.0), (0.0, 5.0)] {
            let mut motion = BarMotion::new(from, win, t);
            motion.follow_marquee(elapsed, 340.0, &mut prior);
            let (bubble, visibility) = motion.lyrics_button(layout.utilities[1]);
            assert_eq!(visibility, 1.0);
            assert!((motion.shell.right() - bubble.x - 122.0).abs() < 0.001);
            if t == 0.0 { assert_eq!(motion.marquee_elapsed, elapsed); }
            if t == 1.0 { assert_eq!(motion.marquee_elapsed, 0.0); }
            if t == 0.5 {
                assert!(motion.marquee_elapsed > 0.0 && motion.marquee_elapsed < elapsed);
                assert!(motion.text(layout.title, false).w <= from.title.w);
            }
        }
        // Crossing the halfway point must not flip the chosen return direction.
        let mut motion = BarMotion::new(from, win, 0.45);
        motion.follow_marquee(6.39, 340.0, &mut prior);
        let before = motion.marquee_elapsed;
        motion.follow_marquee(6.41, 340.0, &mut prior);
        assert!((motion.marquee_elapsed - before).abs() < 0.03);
    }
}
