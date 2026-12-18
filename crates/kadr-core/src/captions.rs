use crate::time::{TICKS_PER_SECOND, Time, rescale_i128};
use serde::{Deserialize, Serialize};
use std::fmt::Write;
use uuid::Uuid;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CaptionId(pub Uuid);

impl CaptionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for CaptionId {
    fn default() -> Self {
        Self::new()
    }
}

/// Single subtitle / AI-generated caption cue on the timeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptionCue {
    pub id: CaptionId,
    pub start: Time,
    pub end: Time,
    pub text: String,
}

impl CaptionCue {
    pub fn new(start: Time, end: Time, text: impl Into<String>) -> Self {
        Self {
            id: CaptionId::new(),
            start,
            end,
            text: text.into(),
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CaptionStyle {
    #[default]
    Classic,
    ShortsPop,
    KaraokeHighlight,
    BoldBox,
}

impl CaptionStyle {
    pub const ALL: &'static [CaptionStyle] = &[
        Self::Classic,
        Self::ShortsPop,
        Self::KaraokeHighlight,
        Self::BoldBox,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Classic => "Classic",
            Self::ShortsPop => "Shorts Pop",
            Self::KaraokeHighlight => "Karaoke Highlight",
            Self::BoldBox => "Bold Box",
        }
    }

    pub const fn label_ru(self) -> &'static str {
        match self {
            Self::Classic => "Классический",
            Self::ShortsPop => "Shorts Pop",
            Self::KaraokeHighlight => "Караоке",
            Self::BoldBox => "Жирная плашка",
        }
    }
}

#[inline]
fn is_latin_vowel(ch: char) -> bool {
    matches!(
        ch,
        'a' | 'e' | 'i' | 'o' | 'u' | 'y' | 'A' | 'E' | 'I' | 'O' | 'U' | 'Y'
    )
}

#[inline]
fn is_cyrillic_vowel(ch: char) -> bool {
    matches!(
        ch,
        'а' | 'е'
            | 'ё'
            | 'и'
            | 'о'
            | 'у'
            | 'ы'
            | 'э'
            | 'ю'
            | 'я'
            | 'А'
            | 'Е'
            | 'Ё'
            | 'И'
            | 'О'
            | 'У'
            | 'Ы'
            | 'Э'
            | 'Ю'
            | 'Я'
    )
}

/// Zero-allocation speech timing weight for a whitespace-delimited word.
/// Estimates syllable count (vowel clusters for Latin, individual vowels for Cyrillic)
/// scaled by 10, plus a small trailing pause weight for clause/sentence punctuation.
#[inline]
fn word_timing_weight(word: &str) -> u128 {
    let mut syllables: u128 = 0;
    let mut in_latin_vowel_cluster = false;
    let mut has_alnum = false;

    for ch in word.chars() {
        if ch.is_alphanumeric() {
            has_alnum = true;
        }
        if is_cyrillic_vowel(ch) {
            syllables += 1;
            in_latin_vowel_cluster = false;
        } else if is_latin_vowel(ch) {
            if !in_latin_vowel_cluster {
                syllables += 1;
                in_latin_vowel_cluster = true;
            }
        } else {
            in_latin_vowel_cluster = false;
        }
    }

    let trimmed = word.trim_end_matches(['"', '\'', '»', '”', ')', ']', '}']);
    let pause: u128 = match trimmed.chars().next_back() {
        Some(',' | ';' | ':' | '—') => 4,
        Some('.' | '!' | '?') => 8,
        _ => 0,
    };

    if has_alnum {
        syllables.max(1) * 10 + pause
    } else {
        pause.max(4)
    }
}

/// Returns `(active_word_index, elapsed_in_word_slice)` for `playhead` within `[cue.start, cue.end)`.
/// Zero-allocation 2-pass weighting by estimated syllable/vowel count plus punctuation pauses.
fn caption_active_word_slice(cue: &CaptionCue, playhead: Time) -> Option<(usize, Time)> {
    if playhead < cue.start || playhead >= cue.end {
        return None;
    }
    let total_ticks = (cue.end - cue.start).0;
    if total_ticks <= 0 {
        return None;
    }
    let mut word_count: usize = 0;
    let mut total_weight: u128 = 0;
    for w in cue.text.split_whitespace() {
        word_count += 1;
        total_weight += word_timing_weight(w);
    }
    if word_count == 0 || total_weight == 0 {
        return None;
    }
    let elapsed_ticks = (playhead - cue.start).0 as u128;
    let total_ticks_u128 = total_ticks as u128;
    let elapsed_scaled = elapsed_ticks * total_weight;

    let mut acc_weight: u128 = 0;
    for (idx, w) in cue.text.split_whitespace().enumerate() {
        let start_weight = acc_weight;
        acc_weight += word_timing_weight(w);
        if idx + 1 == word_count || elapsed_scaled < acc_weight * total_ticks_u128 {
            let slice_start = (start_weight * total_ticks_u128) / total_weight;
            let elapsed_in_word = elapsed_ticks.saturating_sub(slice_start);
            return Some((idx, Time(elapsed_in_word.min(i64::MAX as u128) as i64)));
        }
    }
    None
}

/// Returns the 0-based index of the active word in `cue` at `playhead`, weighting each
/// whitespace-delimited word by estimated syllable/vowel count (Latin and Cyrillic) plus
/// trailing punctuation pauses across `[cue.start, cue.end)`.
pub fn caption_active_word_index(cue: &CaptionCue, playhead: Time) -> Option<usize> {
    caption_active_word_slice(cue, playhead).map(|(idx, _)| idx)
}

/// Returns a smooth pop scale (`1.0..=1.18`) during the first `120ms` of the active
/// word's time slice, settling back to `1.0`.
pub fn caption_pop_scale(cue: &CaptionCue, playhead: Time) -> f32 {
    let Some((_, elapsed)) = caption_active_word_slice(cue, playhead) else {
        return 1.0;
    };
    const POP_WINDOW_MS: f64 = 120.0;
    let elapsed_ms = (elapsed.as_secs_f64() * 1000.0).max(0.0);
    if elapsed_ms >= POP_WINDOW_MS {
        return 1.0;
    }
    let u = (elapsed_ms / POP_WINDOW_MS) as f32;
    let ease = 0.5 * (1.0 + (std::f32::consts::PI * u).cos());
    (1.0 + 0.18 * ease).clamp(1.0, 1.18)
}

fn parse_non_neg_digits(s: &str) -> Option<i64> {
    let trimmed = s.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<i64>().ok()
}

/// Parses a timestamp in `HH:MM:SS,mmm`, `HH:MM:SS.mmm`, `MM:SS,mmm`, or `MM:SS.mmm` format.
fn parse_timestamp(raw: &str) -> Option<Time> {
    let token = raw.split_whitespace().next()?;
    let (hms, ms_str) = token
        .rsplit_once(',')
        .or_else(|| token.rsplit_once('.'))
        .unwrap_or((token, "0"));

    let ms_digits = ms_str.trim();
    if !ms_digits.is_empty() && !ms_digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ms: i64 = match ms_digits.len() {
        0 => 0,
        1 => ms_digits.parse::<i64>().ok()? * 100,
        2 => ms_digits.parse::<i64>().ok()? * 10,
        _ => ms_digits.get(..3)?.parse::<i64>().ok()?,
    };

    let (first, rest) = hms.split_once(':')?;
    let (hours, mins, secs) = if let Some((second, third)) = rest.split_once(':') {
        (
            parse_non_neg_digits(first)?,
            parse_non_neg_digits(second)?,
            parse_non_neg_digits(third)?,
        )
    } else {
        (0, parse_non_neg_digits(first)?, parse_non_neg_digits(rest)?)
    };

    let total_ms = hours
        .checked_mul(3_600_000)?
        .checked_add(mins.checked_mul(60_000)?)?
        .checked_add(secs.checked_mul(1_000)?)?
        .checked_add(ms)?;
    Some(Time::from_millis(total_ms))
}

fn format_timestamp(t: Time, sep: char) -> String {
    let total_ms = rescale_i128(t.0.max(0), 1, TICKS_PER_SECOND, 1, 1_000).max(0);
    let ms = total_ms % 1_000;
    let total_secs = total_ms / 1_000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3_600;
    format!("{hours:02}:{mins:02}:{secs:02}{sep}{ms:03}")
}

fn format_ass_timestamp(t: Time) -> String {
    let total_cs = rescale_i128(t.0.max(0), 1, TICKS_PER_SECOND, 1, 100).max(0);
    let cs = total_cs % 100;
    let total_secs = total_cs / 100;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3_600;
    format!("{hours}:{mins:02}:{secs:02}.{cs:02}")
}

fn is_vtt_non_cue_header(first_line: &str) -> bool {
    let trimmed = first_line.trim_start();
    for kw in ["NOTE", "STYLE", "REGION", "WEBVTT"] {
        if let Some(rest) = trimmed.strip_prefix(kw)
            && (rest.is_empty() || rest.starts_with([' ', '\t']))
        {
            return true;
        }
    }
    false
}

fn parse_blocks(input: &str, is_vtt: bool) -> Vec<CaptionCue> {
    let cleaned = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut cues = Vec::new();
    let mut block: Vec<&str> = Vec::new();

    let flush = |lines: &mut Vec<&str>, out: &mut Vec<CaptionCue>| {
        if lines.is_empty() {
            return;
        }
        if is_vtt && is_vtt_non_cue_header(lines[0]) {
            lines.clear();
            return;
        }
        if let Some(arrow_idx) = lines.iter().position(|l| l.contains("-->")) {
            let timing = lines[arrow_idx];
            if let Some((lhs, rhs)) = timing.split_once("-->")
                && let (Some(start), Some(end)) = (parse_timestamp(lhs), parse_timestamp(rhs))
                && end > start
            {
                let text = lines[arrow_idx + 1..].join("\n");
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    out.push(CaptionCue {
                        id: CaptionId::new(),
                        start,
                        end,
                        text: trimmed.to_string(),
                    });
                }
            }
        }
        lines.clear();
    };

    for raw_line in cleaned.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            flush(&mut block, &mut cues);
        } else {
            block.push(line);
        }
    }
    flush(&mut block, &mut cues);

    cues.sort_by_key(|c| c.start);
    cues
}

/// Parses SubRip (`.srt`) subtitle text into sorted `CaptionCue` entries.
pub fn parse_srt(input: &str) -> Vec<CaptionCue> {
    parse_blocks(input, false)
}

fn sanitize_cue_text(text: &str, escape_arrow: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut first = true;
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        if !first {
            out.push('\n');
        }
        first = false;
        if escape_arrow && line.contains("-->") {
            let mut escaped = line.replace("-->", "->");
            while escaped.contains("-->") {
                escaped = escaped.replace("-->", "->");
            }
            out.push_str(&escaped);
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Formats `CaptionCue` entries as SubRip (`.srt`) subtitle text.
pub fn format_srt(cues: &[CaptionCue]) -> String {
    let mut out = String::new();
    for (idx, cue) in cues.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let _ = writeln!(out, "{}", idx + 1);
        let _ = writeln!(
            out,
            "{} --> {}",
            format_timestamp(cue.start, ','),
            format_timestamp(cue.end, ',')
        );
        let _ = writeln!(out, "{}", sanitize_cue_text(&cue.text, false));
    }
    out
}

/// Parses WebVTT (`.vtt`) subtitle text into sorted `CaptionCue` entries.
pub fn parse_vtt(input: &str) -> Vec<CaptionCue> {
    parse_blocks(input, true)
}

/// Formats `CaptionCue` entries as WebVTT (`.vtt`) subtitle text.
pub fn format_vtt(cues: &[CaptionCue]) -> String {
    let mut out = String::from("WEBVTT\n");
    for cue in cues {
        out.push('\n');
        let _ = writeln!(
            out,
            "{} --> {}",
            format_timestamp(cue.start, '.'),
            format_timestamp(cue.end, '.')
        );
        let _ = writeln!(out, "{}", sanitize_cue_text(&cue.text, true));
    }
    out
}

fn escape_ass_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\\N");
            }
            '\n' => out.push_str("\\N"),
            '\\' => {
                out.push_str("\\\\");
                if matches!(chars.peek(), Some('N' | 'n' | 'h')) {
                    out.push('\u{200b}');
                }
            }
            '{' => out.push('('),
            '}' => out.push(')'),
            other => out.push(other),
        }
    }
    out
}

/// Formats `CaptionCue` entries as SubStation Alpha v4+ (`.ass`) subtitle text.
pub fn format_ass(cues: &[CaptionCue], width: u32, height: u32) -> String {
    let play_res_x = width.max(2);
    let play_res_y = height.max(2);
    let font_size = (play_res_y / 20).max(16);
    let margin_v = (play_res_y / 18).max(12);
    let margin_lr = (play_res_x / 32).max(10);

    let mut out = String::new();
    let _ = writeln!(out, "[Script Info]");
    let _ = writeln!(out, "Title: kadr Subtitles");
    let _ = writeln!(out, "ScriptType: v4.00+");
    let _ = writeln!(out, "PlayResX: {play_res_x}");
    let _ = writeln!(out, "PlayResY: {play_res_y}");
    let _ = writeln!(out, "WrapStyle: 0");
    let _ = writeln!(out, "ScaledBorderAndShadow: yes");
    let _ = writeln!(out);
    let _ = writeln!(out, "[V4+ Styles]");
    let _ = writeln!(
        out,
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding"
    );
    let _ = writeln!(
        out,
        "Style: Default,Arial,{font_size},&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,1,2,{margin_lr},{margin_lr},{margin_v},1"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "[Events]");
    let _ = writeln!(
        out,
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text"
    );

    for cue in cues {
        let start = format_ass_timestamp(cue.start);
        let end = format_ass_timestamp(cue.end);
        let escaped = escape_ass_text(&cue.text);
        let _ = writeln!(out, "Dialogue: 0,{start},{end},Default,,0,0,0,,{escaped}");
    }
    out
}
