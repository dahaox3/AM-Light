//! Project a supplied Simplified Chinese mirror onto Folia's display copy.
//! The original timing, provider data and the document used by other stages stay intact.

use super::{WebViewLyricLine, WebViewLyricsPayload, FOLIA_WEBVIEW_PLUGIN_ID};
use crate::lyrics::{
    is_hangul_char, is_hanzi_char, is_ja_or_ko_lang_tag, is_kana_char, trad_to_simp, ParsedLyrics,
};

impl WebViewLyricsPayload {
    pub(super) fn for_stage(parsed: &ParsedLyrics, plugin_id: &str, prefer_simplified: bool) -> Self {
        let mut payload = Self::from_parsed_lyrics(parsed);
        if !prefer_simplified
            || plugin_id != FOLIA_WEBVIEW_PLUGIN_ID
            || !parsed.lines.iter().any(|line| line.translation.is_some())
            || !chinese_context(parsed)
        {
            return payload;
        }
        for (source, line) in parsed.lines.iter().zip(&mut payload.lines) {
            let language = known(source.language.as_deref()).or_else(|| known(parsed.source_lang.as_deref()));
            if language.is_some_and(|tag| !chinese(tag))
                || known(source.translation_language.as_deref()).is_some_and(|tag| !chinese(tag))
            {
                continue;
            }
            promote_mirror(line);
        }
        payload
    }
}

fn known(tag: Option<&str>) -> Option<&str> {
    tag.map(str::trim)
        .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("und") && !t.eq_ignore_ascii_case("mul"))
}

fn chinese(tag: &str) -> bool {
    let base = tag.trim().split(['-', '_']).next().unwrap_or_default();
    ["zh", "yue", "cmn", "zho"].iter().any(|s| base.eq_ignore_ascii_case(s))
}

fn untagged_chinese(text: &str) -> bool {
    const STRONG: &[char] = &[
        '你', '妳', '她', '們', '们', '嗎', '吗', '呢', '這', '这', '麼', '么', '唔', '佢',
        '哋', '嘅', '咗', '喺',
    ];
    const SHARED: &[char] = &[
        '我', '他', '它', '的', '了', '在', '是', '也', '不', '個', '个', '把', '讓', '让', '還', '还',
    ];
    // Shared characters can form short Japanese words or repeat in a name.
    // Count distinct clues within the same line, not repeated occurrences.
    let mut seen = 0_u32;
    for c in text.chars() {
        if STRONG.contains(&c) {
            return true;
        }
        if let Some(i) = SHARED.iter().position(|&s| s == c) {
            seen |= 1 << i;
            if seen.count_ones() >= 3 {
                return true;
            }
        }
    }
    false
}

fn chinese_context(parsed: &ParsedLyrics) -> bool {
    // An isolated kanji line may look exactly like a Chinese mirror. Check the
    // entire source (including background vocals) before converting any line.
    if parsed.source_lang.as_deref().is_some_and(is_ja_or_ko_lang_tag) {
        return false;
    }
    let foreign_script = |c| (is_kana_char(c) && !matches!(c, '・' | '･')) || is_hangul_char(c);
    let mut positive = parsed.source_lang.as_deref().is_some_and(chinese);
    for line in &parsed.lines {
        if line.language.as_deref().is_some_and(is_ja_or_ko_lang_tag)
            || line.language_spans.iter().any(|(_, _, tag)| is_ja_or_ko_lang_tag(tag))
            || line.text.chars().any(foreign_script)
            || line.syllables.iter().any(|s| s.text.chars().any(foreign_script))
            || line.bg_text.as_deref().is_some_and(|s| s.chars().any(foreign_script))
            || line.bg_syllables.iter().any(|s| s.text.chars().any(foreign_script))
        {
            return false;
        }
        // Untagged LRC/YRC: require a Chinese context, not just a title like
        // 東京 or a Chinese *translation* tag supplied for a foreign song.
        positive = positive
            || line.language.as_deref().is_some_and(chinese)
            || line.language_spans.iter().any(|(_, _, tag)| chinese(tag))
            || untagged_chinese(&line.text);
    }
    positive
}

fn hanzi(s: &str) -> impl Iterator<Item = char> + '_ {
    s.chars().filter(|&c| is_hanzi_char(c))
}

// Only ignore punctuation and spacing around Hanzi. Keep foreign words,
// numbers (including decimal points), symbols and their order significant.
fn between_hanzi(s: &str) -> impl Iterator<Item = &str> {
    s.split(is_hanzi_char).map(|part| {
        if part.chars().any(|c| c.is_numeric()) {
            return part.trim();
        }
        part.trim_matches(|c: char| {
            c.is_whitespace() || "，。！？；：、…～—·・･“”‘’（）【】「」『』《》,.!?;:()[]~".contains(c)
        })
    })
}

fn promote_mirror(line: &mut WebViewLyricLine) {
    let Some(caption) = line.translation.as_deref() else { return };
    if !line.text.chars().any(is_hanzi_char)
        || !between_hanzi(&line.text).eq(between_hanzi(caption))
        || (!line.words.is_empty()
            && !line.words.iter().flat_map(|w| hanzi(&w.text)).eq(hanzi(&line.text)))
    {
        return;
    }
    // The split above also proves the Hanzi counts match. The fuzzy native
    // duplicate filter is unsuitable for replacement: even one different word
    // could be a genuine Cantonese -> Mandarin translation.
    if !hanzi(&line.text).eq(hanzi(caption)) {
        let simplified = trad_to_simp(&line.text);
        let mut mapped = hanzi(&simplified);
        for (from, to) in hanzi(&line.text).zip(hanzi(caption)) {
            let Some(candidate) = mapped.next() else { return };
            if to != from && (to != candidate || to.len_utf16() != from.len_utf16()) {
                return;
            }
        }
        if mapped.next().is_some() {
            return;
        }
        // Use only glyphs present in the actual caption. A character such as
        // 乾 may deliberately be retained even when the generic table maps it.
        replace_hanzi(&mut line.text, &mut hanzi(caption));
        let mut glyphs = hanzi(caption);
        for word in &mut line.words {
            replace_hanzi(&mut word.text, &mut glyphs);
        }
    }
    line.translation = None;
}

fn replace_hanzi(text: &mut String, glyphs: &mut impl Iterator<Item = char>) {
    *text = text
        .chars()
        .map(|c| if is_hanzi_char(c) { glyphs.next().unwrap_or(c) } else { c })
        .collect();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::{parse_ttml_lyrics, LyricLine, LyricSyllable};

    fn pair(text: &str, caption: &str) -> LyricLine {
        LyricLine {
            text: text.into(),
            translation: Some(caption.into()),
            ..Default::default()
        }
    }

    fn folia(parsed: &ParsedLyrics) -> WebViewLyricsPayload {
        WebViewLyricsPayload::for_stage(parsed, FOLIA_WEBVIEW_PLUGIN_ID, true)
    }

    #[test]
    fn folia_zh_preserves_word_boundaries_timing_background_and_source() {
        let mut line = pair("反而 連一個，吻也留不住！", "反而连一个吻也留不住");
        line.start_sec = 1.0;
        line.end_sec = 4.0;
        line.is_duet_secondary = true;
        line.romaji = Some("fan er".into());
        line.bg_text = Some("（這個）".into());
        line.bg_syllables = vec![LyricSyllable {
            text: "這個".into(), start_sec: 1.3, end_sec: 2.7, ..Default::default()
        }];
        line.syllables = ["反而 ", "連", "一個", "吻也", "留不住！"]
            .into_iter()
            .enumerate()
            .map(|(i, text)| LyricSyllable {
                text: text.into(),
                start_sec: 1.0 + i as f64 * 0.5,
                end_sec: 1.5 + i as f64 * 0.5,
                is_explicit_emphasis: i == 2,
                ..Default::default()
            })
            .collect();
        let parsed = ParsedLyrics { lines: vec![line], ..Default::default() };
        let mut expected = WebViewLyricsPayload::from_parsed_lyrics(&parsed);
        let actual = folia(&parsed);
        assert_eq!(expected, WebViewLyricsPayload::from_parsed_lyrics(&parsed));
        assert_eq!(expected, WebViewLyricsPayload::for_stage(&parsed, FOLIA_WEBVIEW_PLUGIN_ID, false));
        assert_eq!(expected, WebViewLyricsPayload::for_stage(&parsed, "other.plugin", true));
        expected.lines[0].text = "反而 连一个，吻也留不住！".into();
        expected.lines[0].words[1].text = "连".into();
        expected.lines[0].words[2].text = "一个".into();
        expected.lines[0].translation = None;
        assert_eq!(actual, expected);
        let wire = super::super::serialize_envelope("lyrics", &actual);
        let msg: serde_json::Value = serde_json::from_str(wire.as_str()).unwrap();
        assert_eq!(msg["lines"][0]["words"][2]["text"], "一个");
        assert!(msg["lines"][0].get("translation").is_none());
    }

    #[test]
    fn folia_zh_ttml_uses_the_caption_not_blind_character_conversion() {
        let parsed = parse_ttml_lyrics(r#"<tt xml:lang="zh-Hant"><body><div>
          <p begin="00:01.000" end="00:03.000"><span begin="00:01.000" end="00:02.000">乾坤</span><span begin="00:02.000" end="00:03.000">連夢</span><span ttm:role="x-translation" xml:lang="zh-Hans">乾坤连梦</span></p>
          <p begin="00:04.000" end="00:06.000">星空<span ttm:role="x-translation">星空</span></p>
        </div></body></tt>"#, "TTML").unwrap();
        let payload = folia(&parsed);
        assert_eq!(payload.lines[0].text.replace(' ', ""), "乾坤连梦");
        assert_eq!(payload.lines[0].words[1].text.trim(), "连梦");
        assert!(payload.lines.iter().all(|line| line.translation.is_none()));
    }

    #[test]
    fn folia_zh_preserves_meaningful_translations_and_misaligned_words() {
        let mut bad_words = pair("這個", "这个");
        bad_words.syllables.push(LyricSyllable { text: "這".into(), ..Default::default() });
        let mut wrong_script = pair("这个", "这个");
        wrong_script.syllables.push(LyricSyllable { text: "這個".into(), ..Default::default() });
        let mut foreign = pair("這個", "这个");
        foreign.translation_language = Some("ja-JP".into());
        let parsed = ParsedLyrics {
            source_lang: Some("yue-Hant-HK".into()),
            lines: vec![
                pair("Baby, 我愛你", "Baby 我爱你"),
                pair("愛你", "我爱你"),
                pair("今夜陪你看星星", "今夜陪你数星星"),
                pair("點解你會唔開心", "为什么你会不开心"),
                pair("Baby 我愛你", "宝贝 我爱你"),
                pair("只有1.2個", "只有12个"),
                pair("只有.5個", "只有5个"),
                pair("Love", "爱"),
                pair("Love", "Love"),
                pair("這個", "This"),
                LyricLine { text: "這個".into(), ..Default::default() },
                bad_words,
                wrong_script,
                foreign,
            ],
            ..Default::default()
        };
        let mut expected = WebViewLyricsPayload::from_parsed_lyrics(&parsed);
        expected.lines[0].text = "Baby, 我爱你".into();
        expected.lines[0].translation = None;
        assert_eq!(folia(&parsed), expected);
    }

    #[test]
    fn folia_zh_keeps_all_kanji_lines_in_japanese_or_korean_context() {
        let mut parsed = ParsedLyrics {
            lines: vec![pair("東京", "东京"), pair("個人的意見", "个人的意见")],
            ..Default::default()
        };
        let unchanged = |p: &ParsedLyrics| assert_eq!(folia(p), WebViewLyricsPayload::from_parsed_lyrics(p));
        unchanged(&parsed);
        parsed.lines.push(pair("我愛你", "我爱你"));
        for tag in ["ja_JP", "ko-KR", "en-US"] {
            parsed.source_lang = Some(tag.into());
            unchanged(&parsed);
        }
        parsed.source_lang = None;
        parsed.lines[0].language_spans = vec![(0, 2, "ja".into())];
        unchanged(&parsed);
        parsed.lines[0].language_spans.clear();
        parsed.lines[0].bg_text = Some("あ".into());
        unchanged(&parsed);
        parsed.lines[0].bg_text = None;
        parsed.lines[0].syllables.push(LyricSyllable { text: "か".into(), ..Default::default() });
        unchanged(&parsed);
        parsed.lines[0].syllables.clear();
        for other in ["この道", "여기"] {
            parsed.lines.push(pair(other, "这里"));
            unchanged(&parsed);
            parsed.lines.pop();
        }
    }
}
