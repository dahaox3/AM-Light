//! Lays out the readings above the kanji of a lyric line.

use crate::d2d_renderer::{D2DRenderer, LyricsLatinLetterSpacing, RowShift, RubyText, TextAlign};
use crate::furigana::Reading;
use std::ops::Range;
use windows::core::Interface;
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextLayout, IDWriteTextLayout1, DWRITE_LINE_METRICS, DWRITE_LINE_SPACING_METHOD_UNIFORM,
    DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE,
};

/// Size of the readings beside their text.
const SIZE: f32 = 0.42;
/// The least space between two readings, in characters of the readings.
const JOINT: f32 = 0.1;
/// More space than any reading needs.
const FAR: f32 = 10_000.0;

/// The readings of a line in their places.
pub struct LineReadings {
    pub texts: Vec<RubyText>,
    /// The space above the text in a row that has readings.
    pub room: f32,
    /// How the rows of the layout move, because not all are equally high; empty if they are.
    pub rows: Vec<RowShift>,
}

struct Part {
    layout: IDWriteTextLayout,
    w: f32,
    h: f32,
}

fn part(r: &mut D2DRenderer, kana: &str, size: f32) -> Option<Part> {
    let (layout, h) = r.create_lyrics_text_layout_localized(
        kana,
        size,
        500,
        2000.0,
        TextAlign::Left,
        LyricsLatinLetterSpacing::Standard,
        Some("ja"),
        &[],
    )?;
    let mut m = DWRITE_TEXT_METRICS::default();
    unsafe { layout.GetMetrics(&mut m) }.ok()?;
    Some(Part { layout, w: m.widthIncludingTrailingWhitespace, h })
}

/// How far a reading may stand over the character beside its kanji, in characters of the reading:
/// one over hiragana and spaces, half of one over katakana and signs, and never over kanji
/// (Requirements for Japanese Text Layout, 3.3.8).
fn overhang(unit: u16) -> f32 {
    match unit {
        0x3041..=0x309F | 0x30FC | 0x20 | 0x3000 => 1.0,
        0x3400..=0x9FFF | 0xF900..=0xFAFF | 0x3005 | 0xD800..=0xDFFF => 0.0,
        _ => 0.5,
    }
}

/// The kanji of a word that stand side by side share the space above them.
struct Word {
    /// Its readings.
    of: Range<usize>,
    /// How far these may reach beyond the kanji on the left and on the right.
    free: (f32, f32),
    /// The space added before and after the kanji.
    added: (f32, f32),
}

fn end(x: &Reading) -> u32 {
    x.start + x.len
}

/// Finds the words, and the space after each character (by its UTF-16 place) that their readings
/// need. `widths` are those of the kanji and of the reading, `char_w` is the width of a character
/// and `em` the size of a character of the readings.
fn plan(
    text: &[u16],
    readings: &[Reading],
    widths: &[(f32, f32)],
    char_w: impl Fn(u32) -> f32,
    em: f32,
    align: TextAlign,
) -> (Vec<Word>, Vec<(u32, f32)>) {
    let mut words: Vec<Word> = Vec::new();
    for i in 0..readings.len() {
        match words.last_mut() {
            Some(w) if end(&readings[i - 1]) == readings[i].start => w.of.end = i + 1,
            _ => words.push(Word { of: i..i + 1, free: (0.0, 0.0), added: (0.0, 0.0) }),
        }
    }
    let gap = JOINT * em;
    // Two words need more than that between them, or their readings look like one.
    let between = 0.5 * em;
    let mut space: Vec<(u32, f32)> = Vec::new();
    for n in 0..words.len() {
        let of = words[n].of.clone();
        let (from, to) = (readings[of.start].start, end(&readings[of.end - 1]));
        // One character between two words is shared by them.
        let over = |at: u32, shared: bool| {
            let w = char_w(at);
            let most = if shared { (w - between) * 0.5 } else { w };
            (overhang(text[at as usize]) * em).min(most).max(0.0)
        };
        let after_other = n > 0 && end(&readings[words[n - 1].of.end - 1]) + 1 == from;
        let before_other = words.get(n + 1).is_some_and(|w| readings[w.of.start].start == to + 1);
        let at_end = to as usize >= text.len();
        // Beyond the edge on which the line stands there is no space, beyond the other there is.
        let on_right = align == TextAlign::Right;
        let left = match from {
            0 => {
                if on_right {
                    FAR
                } else {
                    0.0
                }
            }
            _ => over(from - 1, after_other),
        };
        let right = match at_end {
            true => {
                if on_right {
                    0.0
                } else {
                    FAR
                }
            }
            false => over(to, before_other),
        };
        words[n].free = (left, right);
        let base: f32 = widths[of.clone()].iter().map(|w| w.0).sum();
        let need: f32 =
            widths[of.clone()].iter().map(|w| w.1).sum::<f32>() + gap * (of.len() - 1) as f32;
        let missing = need - (base + left + right);
        if missing <= 0.25 {
            continue;
        }
        let before = if from == 0 { 0.0 } else { 0.5 };
        let mut after = if at_end && on_right { 0.0 } else { 0.5 };
        let inner = (of.len() - 1) as f32;
        if before + after + inner == 0.0 {
            after = 1.0;
        }
        let share = missing / (before + after + inner);
        words[n].added = (before * share, after * share);
        if before > 0.0 {
            space.push((from - 1, before * share));
        }
        for x in &readings[of.start..of.end - 1] {
            space.push((end(x) - 1, share));
        }
        if after > 0.0 {
            space.push((to - 1, after * share));
        }
    }
    (words, space)
}

/// The left edges of texts in a row, each as near as possible to its `wish`, that keep `gap`
/// apart and stay between `low` and `high`. Each text is its wished left edge and its width.
fn side_by_side(texts: &[(f32, f32)], gap: f32, low: f32, high: f32) -> Vec<f32> {
    // Without the widths of those before, equal places touch: find the nearest rising places.
    let mut offsets = Vec::with_capacity(texts.len());
    let mut offset = 0.0;
    let mut blocks: Vec<(f32, usize)> = Vec::new();
    for &(wish, w) in texts {
        offsets.push(offset);
        blocks.push((wish - offset, 1));
        offset += w + gap;
        while let [.., (a, n), (b, m)] = blocks[..] {
            if a <= b {
                break;
            }
            blocks.truncate(blocks.len() - 2);
            blocks.push(((a * n as f32 + b * m as f32) / (n + m) as f32, n + m));
        }
    }
    let high = high - (offset - gap);
    let places = blocks.iter().flat_map(|&(at, n)| std::iter::repeat_n(at, n));
    places.zip(offsets).map(|(at, offset)| at.min(high).max(low) + offset).collect()
}

/// What a line needs for its readings, worked out once. They can then be placed as often as the
/// room for them changes.
pub struct RubyLine {
    readings: Vec<Reading>,
    parts: Vec<Part>,
    words: Vec<Word>,
    /// Characters and the space after them.
    space: Vec<(DWRITE_TEXT_RANGE, f32)>,
    /// The rows of the text without that space, and with it.
    rows: [Vec<DWRITE_LINE_METRICS>; 2],
    size: f32,
    room: f32,
    gap: f32,
    max_w: f32,
}

fn rows_of(line: &IDWriteTextLayout) -> Option<Vec<DWRITE_LINE_METRICS>> {
    let mut rows = [DWRITE_LINE_METRICS::default(); 24];
    let mut count = 0u32;
    unsafe { line.GetLineMetrics(Some(&mut rows), &mut count) }.ok()?;
    Some(rows[..(count as usize).min(rows.len())].to_vec())
}

fn add_space(
    line: &IDWriteTextLayout,
    space: &[(DWRITE_TEXT_RANGE, f32)],
    amount: f32,
) -> Option<()> {
    if !space.is_empty() {
        let spaced = line.cast::<IDWriteTextLayout1>().ok()?;
        for &(range, w) in space {
            let _ = unsafe { spaced.SetCharacterSpacing(0.0, w * amount, 0.0, range) };
        }
    }
    Some(())
}

impl RubyLine {
    /// `line` is a layout just made, `text` its text and `font_size` its size before the user's own
    /// scale, as for the layout itself.
    pub fn new(
        r: &mut D2DRenderer,
        line: &IDWriteTextLayout,
        text: &str,
        readings: &[Reading],
        font_size: f32,
        max_w: f32,
        align: TextAlign,
    ) -> Option<Self> {
        let units: Vec<u16> = text.encode_utf16().collect();
        if readings.is_empty() || readings.iter().any(|x| end(x) as usize > units.len()) {
            return None;
        }
        let size = font_size * SIZE;
        let parts: Vec<Part> =
            readings.iter().map(|x| part(r, &x.kana, size)).collect::<Option<_>>()?;
        let rects = |start, len| D2DRenderer::hit_test_syllable_rects(line, start, len, 0.0, 0.0);
        let width = |start, len| rects(start, len).iter().map(|c| c.w).sum::<f32>();
        let widths: Vec<(f32, f32)> =
            readings.iter().zip(&parts).map(|(x, p)| (width(x.start, x.len), p.w)).collect();
        let em = parts.iter().map(|p| p.h).fold(0.0, f32::max) / 1.22;
        // The width of a kana, measured: the font decides it.
        let kana_w = readings
            .iter()
            .zip(&parts)
            .map(|(x, p)| p.w / x.kana.chars().count().max(1) as f32)
            .fold(0.0, f32::max);
        let gap = JOINT * kana_w;
        let (words, space) = plan(&units, readings, &widths, |at| width(at, 1), kana_w, align);
        let space: Vec<(DWRITE_TEXT_RANGE, f32)> = space
            .into_iter()
            .map(|(at, w)| {
                // A character of two units takes its space as a whole.
                let low = units.get(at as usize).is_some_and(|u| (0xDC00..0xE000).contains(u));
                let start = at - u32::from(low && at > 0);
                (DWRITE_TEXT_RANGE { startPosition: start, length: at + 1 - start }, w)
            })
            .collect();
        let without = rows_of(line)?;
        add_space(line, &space, 1.0)?;
        let rows = [without, rows_of(line)?];
        let readings = readings.to_vec();
        Some(Self { readings, parts, words, space, rows, size, room: em * 1.04, gap, max_w })
    }

    /// Whether the text wraps elsewhere with the space for its readings.
    pub fn rewraps(&self) -> bool {
        let [without, with] = &self.rows;
        without.len() != with.len() || without.iter().zip(with).any(|(a, b)| a.length != b.length)
    }

    /// The height of the line with all its readings.
    pub fn height(&self) -> f32 {
        let mut from = 0;
        let mut height = 0.0;
        for row in &self.rows[1] {
            let to = from + row.length;
            let has = self.readings.iter().any(|x| x.start < to && end(x) > from);
            height += row.height + if has { self.room } else { 0.0 };
            from = to;
        }
        height
    }

    /// Makes room in `line` for the readings and places them. `amount` is how much of the room they
    /// have by now, from 0 to 1.
    pub fn place(
        &self,
        r: &mut D2DRenderer,
        line: &IDWriteTextLayout,
        amount: f32,
    ) -> Option<LineReadings> {
        let Self { readings, parts, words, space, size, gap, max_w, .. } = self;
        let (size, gap, max_w) = (*size, *gap, *max_w);
        // A text that wraps elsewhere does so once, half way.
        let wide = if self.rewraps() { f32::from(amount >= 0.5) } else { amount };
        add_space(line, space, wide)?;
        let rects = |start, len| D2DRenderer::hit_test_syllable_rects(line, start, len, 0.0, 0.0);
        let rows = &self.rows[usize::from(wide > 0.0)];
        let row_h = rows.iter().map(|m| m.height).fold(0.0, f32::max);
        let baseline = rows.iter().map(|m| m.baseline).fold(0.0, f32::max);
        let room = self.room * amount;
        let pitch = row_h + room;
        unsafe { line.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, pitch, baseline + room) }
            .ok()?;

        let mut texts: Vec<RubyText> = Vec::with_capacity(parts.len());
        // The row of each text.
        let mut row_of: Vec<usize> = Vec::with_capacity(parts.len());
        for word in words {
            // The texts of this word: the row, the place and width of their kanji.
            let mut own: Vec<(usize, f32, f32)> = Vec::new();
            let first = texts.len();
            for (i, p) in word.of.clone().zip(&parts[word.of.clone()]) {
                let x = &readings[i];
                let after = space
                    .iter()
                    .find(|(range, _)| range.startPosition + range.length == end(x))
                    .map_or(0.0, |s| s.1 * wide);
                let cells = rects(x.start, x.len);
                // Kanji read together may be torn apart at the end of a row: so is the reading then.
                let kana: Vec<char> = x.kana.chars().collect();
                let all: f32 = cells.iter().map(|c| c.w).sum::<f32>().max(1.0);
                let mut from = 0;
                for (n, cell) in cells.iter().enumerate() {
                    let last = n + 1 == cells.len();
                    let to = if last {
                        kana.len()
                    } else {
                        (from + (kana.len() as f32 * cell.w / all).round() as usize).min(kana.len())
                    };
                    let piece = if cells.len() == 1 {
                        Part { layout: p.layout.clone(), w: p.w, h: p.h }
                    } else if to > from {
                        part(r, &kana[from..to].iter().collect::<String>(), size)?
                    } else {
                        continue;
                    };
                    from = to;
                    let row = (cell.y / pitch).round() as usize;
                    row_of.push(row);
                    own.push((row, cell.x, cell.w - if last { after } else { 0.0 }));
                    texts.push(RubyText {
                        layout: piece.layout,
                        shaped: None,
                        w: piece.w,
                        h: piece.h,
                        x: 0.0,
                        // The foot of the reading stands just above the head of the kanji.
                        y: row as f32 * pitch + room - piece.h * 0.80,
                        start: x.start,
                        len: x.len,
                    });
                }
            }
            let mut from = 0;
            while from < own.len() {
                let to = from + own[from..].iter().take_while(|o| o.0 == own[from].0).count();
                let wishes: Vec<(f32, f32)> = own[from..to]
                    .iter()
                    .zip(&texts[first + from..])
                    .map(|(&(_, x, w), t)| (x + (w - t.w) * 0.5, t.w))
                    .collect();
                let (_, last_x, last_w) = own[to - 1];
                let low = (own[from].1 - word.added.0 * wide - word.free.0).max(0.0);
                let high = (last_x + last_w + word.added.1 * wide + word.free.1).min(max_w);
                for (n, x) in side_by_side(&wishes, gap, low, high).into_iter().enumerate() {
                    texts[first + from + n].x = x;
                }
                from = to;
            }
        }
        // At the ends of a row there may be less space than planned: those there push the others.
        for i in 1..texts.len() {
            if row_of[i - 1] == row_of[i] {
                texts[i].x = texts[i].x.max(texts[i - 1].x + texts[i - 1].w + gap * 0.8);
            }
        }
        for i in (0..texts.len()).rev() {
            let limit = match texts.get(i + 1).filter(|_| row_of[i + 1] == row_of[i]) {
                Some(next) => next.x - gap * 0.8,
                None => max_w,
            };
            texts[i].x = texts[i].x.min(limit - texts[i].w).max(0.0);
        }

        // The layout has the same height for each row. In truth each has its own (a row of Latin text
        // is lower), and only those with readings need the room above.
        let mut height = 0.0;
        let mut shifts: Vec<RowShift> = Vec::with_capacity(rows.len());
        for (n, row) in rows.iter().enumerate() {
            let has = row_of.contains(&n);
            height += if has { room } else { 0.0 };
            let at = n as f32 * pitch;
            let top = at + room * 0.3;
            let dy = (height + row.baseline) - (at + room + baseline);
            shifts.push(RowShift { top, bottom: top + pitch, dy });
            height += row.height;
        }
        for (t, row) in texts.iter_mut().zip(&row_of) {
            t.y += shifts.get(*row).map_or(0.0, |s| s.dy);
        }
        if shifts.iter().all(|s| s.dy.abs() < 0.05) {
            shifts.clear();
        }
        Some(LineReadings { texts, room, rows: shifts })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: u32, len: u32) -> Reading {
        Reading { start, len, kana: String::new() }
    }

    /// Characters are 50 wide and those of the readings 10.
    fn space(
        text: &str,
        words: &[Reading],
        widths: &[(f32, f32)],
        align: TextAlign,
    ) -> Vec<(u32, f32)> {
        let units: Vec<u16> = text.encode_utf16().collect();
        plan(&units, words, widths, |_| 50.0, 10.0, align).1
    }

    #[test]
    fn readings_get_space_only_where_they_need_it() {
        let left = |text: &str, words: &[Reading], widths: &[(f32, f32)]| {
            space(text, words, widths, TextAlign::Left)
        };
        // Two readings share the space above their word and beside it.
        let two = [at(1, 1), at(2, 1)];
        assert!(left("の夜空の", &two, &[(50.0, 40.0), (50.0, 40.0)]).is_empty());
        assert!(left("の夜空の", &two, &[(50.0, 70.0), (50.0, 45.0)]).is_empty());
        assert_eq!(
            left("の夜空の", &two, &[(50.0, 70.0), (50.0, 69.0)]),
            vec![(0, 5.0), (1, 10.0), (2, 5.0)]
        );
        // The first ones of a line cannot reach to the left.
        assert_eq!(
            left("夜空の", &[at(0, 1), at(1, 1)], &[(50.0, 60.0), (50.0, 64.0)]),
            vec![(0, 10.0), (1, 5.0)]
        );
        // Over hiragana by one character of the reading, over katakana by half, over kanji never.
        let one = [at(1, 1)];
        assert_eq!(left("の志を", &one, &[(50.0, 80.0)]), vec![(0, 5.0), (1, 5.0)]);
        assert_eq!(left("ノ志ヲ", &one, &[(50.0, 80.0)]), vec![(0, 10.0), (1, 10.0)]);
        assert_eq!(left("乙志乙", &one, &[(50.0, 80.0)]), vec![(0, 15.0), (1, 15.0)]);
        // A line that stands on the right has space on its left and none on its right.
        let on_right =
            |text: &str, words: &[Reading]| space(text, words, &[(50.0, 80.0)], TextAlign::Right);
        assert_eq!(on_right("の志", &one), vec![(0, 20.0)]);
        assert!(on_right("志の", &[at(0, 1)]).is_empty());
        assert_eq!(left("志の", &[at(0, 1)], &[(50.0, 80.0)]), vec![(0, 20.0)]);
        assert_eq!(on_right("志", &[at(0, 1)]).len(), 0);
    }

    #[test]
    fn readings_stay_near_their_kanji() {
        // Space enough: each in its place.
        assert_eq!(side_by_side(&[(5.0, 40.0), (55.0, 40.0)], 1.0, 0.0, 100.0), vec![5.0, 55.0]);
        // The wide one and its neighbour share the way.
        let got = side_by_side(&[(-5.0, 60.0), (55.0, 40.0)], 1.0, -10.0, 110.0);
        assert_eq!(got, vec![-5.5, 55.5]);
        // Neither goes beyond the limits.
        let got = side_by_side(&[(-5.0, 60.0), (55.0, 40.0)], 1.0, 0.0, 110.0);
        assert_eq!(got, vec![0.0, 61.0]);
        assert_eq!(side_by_side(&[(80.0, 30.0)], 1.0, 0.0, 100.0), vec![70.0]);
    }
}
