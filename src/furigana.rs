//! Readings (furigana) for the kanji of Japanese lyrics.
//!
//! The readings come from the Japanese analyser that is part of Windows, so they need neither the
//! network nor a dictionary of our own. A pronunciation line that came with the lyrics decides
//! between the readings of words with several common ones. It decides nothing else: such lines are
//! written by machines too, and are wrong more often than the analyser.
//! A word that cannot be read for certain gets no reading at all.

use crate::lyrics::ParsedLyrics;
use std::sync::{Arc, Mutex};
use windows::Globalization::JapanesePhoneticAnalyzer;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::core::HSTRING;

/// The reading of one kanji, or of several that are only read together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    /// Where the kanji stand in the line, in UTF-16 units.
    pub start: u32,
    pub len: u32,
    pub kana: String,
}

/// The readings of every line of a song.
pub type SongReadings = Arc<Vec<Vec<Reading>>>;

/// Words the analyser splits in the wrong place.
const FIXED: &[(&str, &str)] = &[
    ("二度", "にど"),
    ("今夜", "こんや"),
    ("空回", "からまわ"),
    ("他人事", "ひとごと"),
    ("最前", "さいぜん"),
];

/// Words with several common readings: the pronunciation line picks one of these. 何 is not among
/// them, as such lines often have なに for なん.
const SEVERAL: &[(&str, &[&str])] = &[
    ("上", &["うえ", "うわ", "あ", "のぼ"]),
    ("他", &["た", "ほか"]),
    ("側", &["そば", "がわ", "かわ"]),
    ("傍", &["そば", "かたわら"]),
    ("入", &["はい", "い"]),
    ("切", &["き", "きり", "せつ"]),
    ("君", &["きみ", "くん"]),
    ("埋", &["う", "うず"]),
    ("夜", &["よる", "よ"]),
    ("家", &["いえ", "うち", "や"]),
    ("寂", &["さび", "さみ"]),
    ("後", &["あと", "うし", "のち", "ご"]),
    ("怒", &["おこ", "いか"]),
    ("憂", &["うれ", "う"]),
    ("抱", &["だ", "いだ", "かか"]),
    ("描", &["か", "えが"]),
    ("明日", &["あした", "あす"]),
    ("昨日", &["きのう", "さくじつ"]),
    ("歪", &["ゆが", "ひず"]),
    ("止", &["と", "や", "とど"]),
    ("汚", &["よご", "きたな", "けが"]),
    ("注", &["そそ", "つ"]),
    ("潜", &["もぐ", "ひそ"]),
    ("玉", &["たま", "だま"]),
    ("瞬", &["またた", "まばた"]),
    ("私", &["わたし", "わたくし", "あたし"]),
    ("空", &["そら", "から", "あ"]),
    ("細", &["ほそ", "こま"]),
    ("縁", &["ふち", "えん"]),
    ("良", &["よ", "い"]),
    ("行", &["い", "ゆ", "おこな"]),
    ("解", &["と", "ほど", "ほつ"]),
    ("辛", &["つら", "から"]),
    ("通", &["とお", "かよ"]),
    ("開", &["あ", "ひら"]),
    ("降", &["ふ", "お"]),
    ("陰", &["いん", "かげ"]),
    ("陽", &["よう", "ひ"]),
    ("隙", &["すき", "ひま"]),
    ("頬", &["ほお", "ほほ"]),
    ("風", &["かぜ", "ふう"]),
];

fn is_kanji(c: char) -> bool {
    matches!(c, '々' | '\u{3400}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{3347F}')
}

fn is_kana(c: char) -> bool {
    matches!(c, '\u{3041}'..='\u{3096}' | '\u{30A1}'..='\u{30FA}' | 'ー')
}

fn hiragana(c: char) -> char {
    match c {
        '\u{30A1}'..='\u{30F6}' => char::from_u32(c as u32 - 0x60).unwrap_or(c),
        _ => c,
    }
}

/// Part of a line: text as it is written, and how it is read.
#[derive(Clone, Debug, PartialEq)]
struct Piece {
    text: Vec<char>,
    kana: Vec<char>,
    /// Kanji, together with the digits that are read as one word with them.
    kanji: bool,
}

/// Gives each run of kanji in a word its share of the word's reading: the kana between them stand
/// in both. The shortest share that fits comes first.
fn share_reading(word: &[char], kana: &[char]) -> Option<Vec<Piece>> {
    let base = |c: char| is_kanji(c) || c.is_numeric();
    if word.is_empty() {
        return kana.is_empty().then(Vec::new);
    }
    let kanji = base(word[0]);
    let len = word.iter().take_while(|&&c| base(c) == kanji).count();
    let (text, rest) = word.split_at(len);
    let piece = |n: usize| Piece { text: text.to_vec(), kana: kana[..n].to_vec(), kanji };
    if kanji {
        return (1..=kana.len()).find_map(|n| {
            let mut after = share_reading(rest, &kana[n..])?;
            after.insert(0, piece(n));
            Some(after)
        });
    }
    let same = kana.len() >= len && text.iter().zip(kana).all(|(&a, &b)| hiragana(a) == b);
    let mut after = same.then(|| share_reading(rest, &kana[len..])).flatten()?;
    after.insert(0, piece(len));
    Some(after)
}

/// The words of `text` with their readings; `single` splits them into single kanji where possible.
fn analyse(text: &str, single: bool) -> Option<Vec<(Vec<char>, Vec<char>)>> {
    // The analyser takes less than 100 characters at a time. Lyrics have spaces to cut at.
    const MOST: usize = 96;
    let mut parts: Vec<String> = vec![String::new()];
    let mut len = 0;
    for word in text.split_inclusive(char::is_whitespace) {
        let n = word.encode_utf16().count();
        if n > MOST {
            return None;
        }
        if len + n > MOST {
            parts.push(String::new());
            len = 0;
        }
        parts.last_mut()?.push_str(word);
        len += n;
    }
    let mut out = Vec::new();
    for part in parts.iter().filter(|p| !p.trim().is_empty()) {
        let words =
            JapanesePhoneticAnalyzer::GetWordsWithMonoRubyOption(&HSTRING::from(part.as_str()), single)
                .ok()?;
        for word in words {
            let shown = word.DisplayText().ok()?.to_string_lossy();
            let read = word.YomiText().ok()?.to_string_lossy();
            out.push((shown.chars().collect(), read.chars().map(hiragana).collect()));
        }
    }
    Some(out)
}

/// The Latin spelling of kana, close enough to compare it with a pronunciation line.
fn latin(kana: &[char]) -> String {
    const ROWS: [(&str, &str); 15] = [
        ("あいうえお", ""), ("かきくけこ", "k"), ("がぎぐげご", "g"), ("さしすせそ", "s"),
        ("ざじずぜぞ", "z"), ("たちつてと", "t"), ("だぢづでど", "d"), ("なにぬねの", "n"),
        ("はひふへほ", "h"), ("ばびぶべぼ", "b"), ("ぱぴぷぺぽ", "p"), ("まみむめも", "m"),
        ("ゃ_ゅ_ょ", "y"), ("らりるれろ", "r"), ("ぁぃぅぇぉ", ""),
    ];
    let mut out = String::new();
    let mut double = false;
    for &c in kana {
        let one: String = match c {
            'し' => "shi".into(),
            'じ' | 'ぢ' => "ji".into(),
            'ち' => "chi".into(),
            'つ' => "tsu".into(),
            'づ' => "zu".into(),
            'ふ' => "fu".into(),
            'や' => "ya".into(),
            'ゆ' => "yu".into(),
            'よ' => "yo".into(),
            'わ' => "wa".into(),
            'を' => "o".into(),
            'ん' => "n".into(),
            'ゔ' => "vu".into(),
            'っ' => {
                double = true;
                continue;
            }
            'ー' => out.chars().last().map(String::from).unwrap_or_default(),
            _ => ROWS
                .iter()
                .find_map(|(row, head)| {
                    let at = row.chars().position(|k| k == c)?;
                    Some(format!("{head}{}", ["a", "i", "u", "e", "o"][at]))
                })
                .unwrap_or_else(|| c.to_lowercase().filter(char::is_ascii_alphabetic).collect()),
        };
        // しゃ is one sound: the first loses its vowel, and "sh", "ch" and "j" take no "y".
        if matches!(c, 'ゃ' | 'ゅ' | 'ょ') && out.ends_with('i') {
            out.pop();
            let short = out.ends_with("sh") || out.ends_with("ch") || out.ends_with('j');
            out.push_str(if short { &one[1..] } else { &one });
            continue;
        }
        if std::mem::take(&mut double) {
            out.extend(one.chars().next());
        }
        out.push_str(&one);
    }
    out
}

/// How many letters have to change to turn one text into the other.
fn distance(a: &[u8], b: &[u8]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.iter().enumerate() {
            let change = diagonal + usize::from(x != y);
            diagonal = row[j + 1];
            row[j + 1] = change.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

/// Puts the words of [`FIXED`] right, where they begin and end with words of the analyser.
fn fix_words(words: &mut Vec<(Vec<char>, Vec<char>)>) {
    for (wrong, kana) in FIXED {
        let wrong: Vec<char> = wrong.chars().collect();
        let mut i = 0;
        while i < words.len() {
            let mut text = Vec::new();
            let mut n = 0;
            while text.len() < wrong.len() && i + n < words.len() {
                text.extend_from_slice(&words[i + n].0);
                n += 1;
            }
            if text == wrong {
                words.splice(i..i + n, [(text, kana.chars().collect())]);
            }
            i += 1;
        }
    }
}

/// Lets the pronunciation line choose the reading of words that have several.
fn choose(pieces: &mut [Piece], spoken: &str) {
    let spoken: String =
        spoken.chars().filter(char::is_ascii_alphabetic).map(|c| c.to_ascii_lowercase()).collect();
    if spoken.is_empty() {
        return;
    }
    let far = |pieces: &[Piece]| {
        let all: Vec<char> = pieces.iter().flat_map(|p| p.kana.iter().copied()).collect();
        distance(latin(&all).as_bytes(), spoken.as_bytes())
    };
    let own_pieces = pieces.to_vec();
    let mut best = far(pieces);
    for i in 0..pieces.len() {
        if !pieces[i].kanji {
            continue;
        }
        // 陽キャ and 陰キャ are always read よう and いん.
        if pieces.get(i + 1).is_some_and(|p| p.text.starts_with(&['キ', 'ャ'])) {
            continue;
        }
        let word: String = pieces[i].text.iter().collect();
        let own: String = pieces[i].kana.iter().collect();
        let Some((_, kana)) = SEVERAL.iter().find(|(w, k)| *w == word && k.contains(&own.as_str()))
        else {
            continue;
        };
        let mut chosen = pieces[i].kana.clone();
        for other in kana.iter().filter(|k| **k != own) {
            pieces[i].kana = other.chars().collect();
            let now = far(pieces);
            if now < best {
                best = now;
                chosen = pieces[i].kana.clone();
            }
        }
        pieces[i].kana = chosen;
    }
    // Still too different: this is the pronunciation of other words.
    if best * 4 > spoken.len() {
        pieces.clone_from_slice(&own_pieces);
    }
}

/// Splits a run of kanji into single ones if the readings of these make up the same reading.
fn single_kanji(piece: &Piece, at: usize, singles: &[(usize, Piece)]) -> Vec<(usize, Piece)> {
    let end = at + piece.text.len();
    let parts: Vec<(usize, Piece)> =
        singles.iter().filter(|(s, p)| *s >= at && s + p.text.len() <= end).cloned().collect();
    let text: Vec<char> = parts.iter().flat_map(|(_, p)| p.text.iter().copied()).collect();
    let kana: Vec<char> = parts.iter().flat_map(|(_, p)| p.kana.iter().copied()).collect();
    if text == piece.text && kana == piece.kana { parts } else { vec![(at, piece.clone())] }
}

fn pieces_of(words: &[(Vec<char>, Vec<char>)]) -> Vec<Piece> {
    let mut out = Vec::new();
    for (word, kana) in words {
        // A number alone needs no reading.
        let shared = word.iter().any(|&c| is_kanji(c)).then(|| share_reading(word, kana)).flatten();
        match shared {
            Some(pieces) => out.extend(pieces),
            None => out.push(Piece { text: word.clone(), kana: kana.clone(), kanji: false }),
        }
    }
    out
}

/// The readings of one line. `spoken` is its pronunciation in Latin letters, if there is one.
fn read_line(text: &str, spoken: Option<&str>) -> Vec<Reading> {
    if !text.chars().any(is_kanji) {
        return Vec::new();
    }
    let Some(mut words) = analyse(text, false) else {
        return Vec::new();
    };
    fix_words(&mut words);
    let mut pieces = pieces_of(&words);
    // Characters that Japanese does not have come back as they are: this line is Chinese.
    if pieces.iter().any(|p| p.kana.iter().any(|&c| is_kanji(c))) {
        return Vec::new();
    }
    if let Some(spoken) = spoken {
        choose(&mut pieces, spoken);
    }
    let line: Vec<char> = text.chars().collect();
    let singles = analyse(text, true).map(|w| locate(&line, pieces_of(&w))).unwrap_or_default();
    let units = |chars: &[char]| chars.iter().map(|c| c.len_utf16() as u32).sum::<u32>();
    locate(&line, pieces)
        .iter()
        .filter(|(_, p)| p.kanji && p.kana.iter().all(|&c| is_kana(c)))
        .flat_map(|(at, p)| single_kanji(p, *at, &singles))
        .map(|(at, p)| Reading {
            start: units(&line[..at]),
            len: units(&p.text),
            kana: p.kana.iter().collect(),
        })
        .collect()
}

/// Finds the pieces with kanji in the line. The analyser may write spaces and signs differently,
/// but every kanji comes back in its order.
fn locate(line: &[char], pieces: Vec<Piece>) -> Vec<(usize, Piece)> {
    let mut place = 0;
    let mut out = Vec::new();
    for piece in pieces.into_iter().filter(|p| p.text.iter().any(|&c| is_kanji(c))) {
        let n = piece.text.len();
        let Some(skip) = line[place..].windows(n).position(|w| w == &piece.text[..]) else {
            continue;
        };
        out.push((place + skip, piece));
        place += skip + n;
    }
    out
}

/// How many lines have kana, and how many kanji alone.
fn kana_and_han_lines(lyrics: &ParsedLyrics) -> (usize, usize) {
    let (mut kana, mut han) = (0usize, 0usize);
    // The names of those who made the song do not tell its language.
    let sung = |text: &str| !crate::lyrics::is_credit_or_meta_line(text);
    for line in lyrics.lines.iter().filter(|l| sung(&l.text)) {
        if line.text.chars().any(|c| is_kana(c) && c != 'ー') {
            kana += 1;
        } else if line.text.chars().any(is_kanji) {
            han += 1;
        }
    }
    (kana, han)
}

/// Whether the song is sung in Japanese: a good part of its lines have kana.
pub fn is_japanese(lyrics: &ParsedLyrics) -> bool {
    let (kana, han) = kana_and_han_lines(lyrics);
    kana > 0 && kana * 3 >= han
}

/// Runs `work` on a thread of its own, of the kind the analyser asks for (it refuses all others).
fn on_reading_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<T>> {
    std::thread::Builder::new().name("furigana".into()).spawn(move || {
        let ready = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let done = work();
        if ready {
            unsafe { CoUninitialize() };
        }
        done
    })
}

/// Whether Windows can read Japanese here. Without its Japanese typing feature the analyser finds
/// no words in any text and reports no error.
static READER: Mutex<Option<bool>> = Mutex::new(None);

fn look_for_reader() -> bool {
    let found = analyse("明日", false)
        .is_some_and(|words| words.iter().any(|(_, read)| read.iter().any(|c| is_kana(*c))));
    let before = READER.lock().unwrap_or_else(|e| e.into_inner()).replace(found);
    if found && before == Some(false) {
        // Installed since: the songs so far were left without readings.
        songs().clear();
    }
    found
}

/// Finds out in the background whether Windows can read Japanese, unless that is known.
pub fn prepare_reader() {
    if *READER.lock().unwrap_or_else(|e| e.into_inner()) != Some(true) {
        let _ = on_reading_thread(look_for_reader);
    }
}

/// Whether it is known that Windows cannot read Japanese here.
pub fn reader_missing() -> bool {
    *READER.lock().unwrap_or_else(|e| e.into_inner()) == Some(false)
}

#[cfg(test)]
pub fn set_reader_for_test(found: Option<bool>) {
    *READER.lock().unwrap() = found;
}

/// Whether tests can expect readings: the machines that check pull requests may have no Japanese.
#[cfg(test)]
pub fn can_read() -> bool {
    on_reading_thread(look_for_reader).is_ok_and(|t| t.join().unwrap_or(false))
}

fn read_song(lines: &[(String, Option<String>)]) -> Vec<Vec<Reading>> {
    lines.iter().map(|(text, spoken)| read_line(text, spoken.as_deref())).collect()
}

/// The songs read last; `None` while a thread is still reading.
static SONGS: Mutex<Vec<(u64, Option<SongReadings>)>> = Mutex::new(Vec::new());

fn songs() -> std::sync::MutexGuard<'static, Vec<(u64, Option<SongReadings>)>> {
    SONGS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The readings of a song, or `None` while they are being worked out: ask again then.
/// `hash` is the song's [`ParsedLyrics::content_hash`].
pub fn for_song(hash: u64, lyrics: &ParsedLyrics) -> Option<SongReadings> {
    let mut songs = songs();
    if let Some((_, readings)) = songs.iter().find(|(h, _)| *h == hash) {
        return readings.clone();
    }
    if songs.len() >= 8 {
        songs.remove(0);
    }
    if !is_japanese(lyrics) {
        let none = SongReadings::default();
        songs.push((hash, Some(none.clone())));
        return Some(none);
    }
    songs.push((hash, None));
    drop(songs);
    // In a song that is half Chinese, a line of kanji alone is Chinese.
    let (kana, han) = kana_and_han_lines(lyrics);
    let mixed = han >= 3 && han * 2 >= kana;
    let spelled = lyrics.source_name.contains("音译");
    let lines: Vec<(String, Option<String>)> = lyrics
        .lines
        .iter()
        .map(|l| {
            // A line in another language keeps its text.
            let other = l.language.as_deref().is_some_and(|tag| !tag.starts_with("ja"));
            let credit = crate::lyrics::is_credit_or_meta_line(&l.text);
            let chinese = mixed && !l.text.chars().any(is_kana);
            // Lyrics saved by earlier versions have the pronunciation in place of a translation.
            let spoken = l.romaji.clone().or_else(|| l.translation.clone().filter(|_| spelled));
            (if other || credit || chinese { String::new() } else { l.text.clone() }, spoken)
        })
        .collect();
    let finish = move |readings: Vec<Vec<Reading>>| {
        if let Some(song) = self::songs().iter_mut().find(|(h, _)| *h == hash) {
            song.1 = Some(Arc::new(readings));
        }
    };
    let started = on_reading_thread(move || {
        // A failure must not leave the song waiting.
        finish(std::panic::catch_unwind(|| read_song(&lines)).unwrap_or_default());
    });
    if started.is_err() {
        if let Some(song) = self::songs().iter_mut().find(|(h, _)| *h == hash) {
            song.1 = Some(SongReadings::default());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: &str, spoken: Option<&str>) -> String {
        let units: Vec<u16> = text.encode_utf16().collect();
        let line = vec![(text.to_string(), spoken.map(String::from))];
        let read = on_reading_thread(move || read_song(&line)).unwrap().join().unwrap();
        read[0]
            .iter()
            .map(|r| {
                let at = r.start as usize..(r.start + r.len) as usize;
                format!("{}={}", String::from_utf16_lossy(&units[at]), r.kana)
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn kanji_take_their_own_part_of_the_reading() {
        let word = |s: &str| s.chars().collect::<Vec<_>>();
        let parts = |a: &str, b: &str| {
            share_reading(&word(a), &word(b)).map(|p| {
                p.iter()
                    .filter(|p| p.kanji)
                    .map(|p| p.kana.iter().collect::<String>())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(parts("食べ物", "たべもの").unwrap(), ["た", "もの"]);
        assert_eq!(parts("聞こえ", "きこえ").unwrap(), ["き"]);
        assert_eq!(parts("1人", "ひとり").unwrap(), ["ひとり"]);
        assert_eq!(parts("繰り返し", "くりかえし").unwrap(), ["く", "かえ"]);
        assert_eq!(parts("食べ", "のむ"), None);
    }

    #[test]
    fn only_japanese_lines_are_read() {
        let song = |lines: &[&str]| {
            let line = |text: &&str| crate::lyrics::LyricLine {
                text: (*text).into(),
                ..Default::default()
            };
            ParsedLyrics { lines: lines.iter().map(line).collect(), ..Default::default() }
        };
        let read = |lyrics: &ParsedLyrics| loop {
            if let Some(found) = for_song(lyrics.content_hash(), lyrics) {
                return found.iter().map(|line| !line.is_empty()).collect::<Vec<bool>>();
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let english = song(&["作曲：さくら", "Sing it all night long", "One more time"]);
        assert!(!is_japanese(&english));
        assert!(read(&english).is_empty());
        let chinese = song(&["明天的天空", "清晨的一封信", "窗外的雨声", "一个人的路", "我们の故事"]);
        assert!(!is_japanese(&chinese));
        assert!(read(&chinese).is_empty());
        // Half Chinese: only the Japanese lines are read.
        let both = song(&["明天的天空", "清晨的一封信", "窗外的雨声", "明日の空", "朝の手紙"]);
        assert!(is_japanese(&both));
        if !can_read() {
            return;
        }
        assert_eq!(read(&both), [false, false, false, true, true]);
        // A Japanese song may have a line of kanji alone.
        let japanese = song(&["一期一会", "明日の空", "朝の手紙", "Hello again"]);
        assert_eq!(read(&japanese), [true, true, true, false]);
    }

    #[test]
    fn windows_reads_the_kanji_of_a_line() {
        if !can_read() {
            return;
        }
        assert_eq!(shown("明日の空", None), "明日=あした 空=そら");
        assert_eq!(shown("  感情の海へ", None), "感=かん 情=じょう 海=うみ");
        assert_eq!(shown("もう二度と", None), "二度=にど");
        assert_eq!(shown("ひらがなだけ", None), "");
        assert_eq!(shown("lonely night", None), "");
        // Simplified Chinese stays as it is.
        assert_eq!(shown("纯音乐，请欣赏", None), "");
    }

    #[test]
    fn the_pronunciation_line_only_settles_words_with_several_readings() {
        if !can_read() {
            return;
        }
        assert_eq!(shown("明日の空", Some("a su no so ra")), "明日=あす 空=そら");
        assert_eq!(shown("明日の空", Some("a shi ta no so ra")), "明日=あした 空=そら");
        // 海 has one reading; a wrong pronunciation line does not change it.
        assert_eq!(shown("海の空", Some("u ni no so ra")), "海=うみ 空=そら");
        // The pronunciation of some other line.
        assert_eq!(shown("明日の空", Some("ko i wo shi te i ru")), "明日=あした 空=そら");
    }

    #[test]
    fn kana_are_spelled_like_a_pronunciation_line() {
        let spell = |s: &str| latin(&s.chars().collect::<Vec<_>>());
        assert_eq!(spell("ちきゅうじゃない"), "chikyuujanai");
        assert_eq!(spell("とっちゃった"), "tocchatta");
        assert_eq!(spell("しゅっぱつ"), "shuppatsu");
        assert_eq!(distance(b"tama", b"dama"), 1);
        assert_eq!(distance(b"", b"abc"), 3);
    }

    #[test]
    fn a_song_is_read_on_its_own_thread() {
        let song = crate::lyrics::parse_lrc_lyrics(
            "[00:01.00]夜空の中を\n[00:05.00]漂って\n[00:09.00]lonely night",
            None,
            "test",
        )
        .expect("lyrics");
        assert!(is_japanese(&song));
        let start = std::time::Instant::now();
        let can_read = can_read();
        let readings = loop {
            if let Some(r) = for_song(song.content_hash(), &song) {
                break r;
            }
            assert!(start.elapsed().as_secs() < 20, "the thread never finished");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(readings.len(), song.lines.len());
        assert!(readings[0].is_empty() != can_read && readings[2].is_empty());
        let chinese = crate::lyrics::parse_lrc_lyrics("[00:01.00]夜空中最亮的星", None, "test").unwrap();
        assert!(for_song(chinese.content_hash(), &chinese).expect("at once").is_empty());
    }

    /// Reads a file of lines (`id, time, text, pronunciation`) and writes the readings beside it.
    #[test]
    #[ignore = "needs a file of lyrics, named by AM_FURIGANA_LINES"]
    fn read_a_file_of_lines() {
        let path = std::env::var("AM_FURIGANA_LINES").expect("AM_FURIGANA_LINES");
        let start = std::time::Instant::now();
        let mut out = String::new();
        let lines = std::fs::read_to_string(&path).expect("lines");
        let song: Vec<_> = lines
            .lines()
            .map(|line| {
                let cells: Vec<&str> = line.split('\t').collect();
                (cells[2].to_string(), cells.get(3).map(|s| s.to_string()))
            })
            .collect();
        let read = on_reading_thread(move || read_song(&song)).unwrap().join().unwrap();
        for (line, readings) in lines.lines().zip(&read) {
            let marks: Vec<String> = readings
                .iter()
                .map(|r| format!("{},{},{}", r.start, r.len, r.kana))
                .collect();
            out.push_str(&format!("{line}\t{}\n", marks.join("|")));
        }
        std::fs::write(format!("{path}.out"), out).expect("write");
        eprintln!("{} lines in {:?}", lines.lines().count(), start.elapsed());
    }
}
