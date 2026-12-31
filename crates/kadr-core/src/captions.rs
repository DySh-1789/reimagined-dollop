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

/// Optional word-level timing produced by ASR (e.g. Telegram TinyASR) for exact karaoke/pop sync.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptionWord {
    pub start: Time,
    pub end: Time,
    pub text: String,
}

/// Single subtitle / AI-generated caption cue on the timeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptionCue {
    pub id: CaptionId,
    pub start: Time,
    pub end: Time,
    pub text: String,
    /// Optional word-level timestamps within `[start, end]`. Defaults to empty for imported SRT/VTT
    /// and older `.kadr` projects (which fall back to syllable-weighted timing).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<CaptionWord>,
}

impl CaptionCue {
    pub fn new(start: Time, end: Time, text: impl Into<String>) -> Self {
        Self {
            id: CaptionId::new(),
            start,
            end,
            text: text.into(),
            words: Vec::new(),
        }
    }

    pub fn with_words(
        start: Time,
        end: Time,
        text: impl Into<String>,
        words: Vec<CaptionWord>,
    ) -> Self {
        Self {
            id: CaptionId::new(),
            start,
            end,
            text: text.into(),
            words,
        }
    }

    /// Shifts this cue and all attached word timestamps by `delta`, clamping to `>= 0`.
    pub fn shift_by(&mut self, delta: Time) {
        self.start = Time(self.start.0.saturating_add(delta.0).max(0));
        self.end = Time(self.end.0.saturating_add(delta.0).max(0));
        for w in &mut self.words {
            w.start = Time(w.start.0.saturating_add(delta.0).max(0));
            w.end = Time(w.end.0.saturating_add(delta.0).max(0));
        }
    }

    /// Clamps attached word timestamps into `[self.start, self.end]` after a trim.
    pub fn clamp_words_to_bounds(&mut self) {
        for w in &mut self.words {
            w.start = w.start.clamp(self.start, self.end);
            w.end = w.end.clamp(w.start, self.end);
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
            Self::ShortsPop => "Шортс Поп",
            Self::KaraokeHighlight => "Караоке",
            Self::BoldBox => "Жирная плашка",
        }
    }
}

/// Visual styling parameters shared between preview overlay rendering, ASS export, and video burn-in.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptionAppearance {
    pub style: CaptionStyle,
    /// Vertical anchor position as a normalized fraction of frame height (`0.10..=0.95`).
    pub y_pos_norm: f32,
    /// Relative font size multiplier (`0.50..=2.00`).
    pub font_scale: f32,
    /// Background box opacity (`0.0..=1.0`, used by Classic and boxed presets).
    pub bg_opacity: f32,
    /// Active word accent RGBA color (used by KaraokeHighlight / BoldBox).
    pub accent_color: [u8; 4],
    /// Default state for the Export dialog's burn-in toggle.
    pub burn_in_default: bool,
}

impl Default for CaptionAppearance {
    fn default() -> Self {
        Self {
            style: CaptionStyle::Classic,
            y_pos_norm: 0.84,
            font_scale: 1.0,
            bg_opacity: 0.76,
            accent_color: [217, 155, 38, 255],
            burn_in_default: false,
        }
    }
}

impl CaptionAppearance {
    pub fn sanitized(mut self) -> Self {
        self.y_pos_norm = if self.y_pos_norm.is_finite() {
            self.y_pos_norm.clamp(0.10, 0.95)
        } else {
            0.84
        };
        self.font_scale = if self.font_scale.is_finite() {
            self.font_scale.clamp(0.50, 2.00)
        } else {
            1.0
        };
        self.bg_opacity = if self.bg_opacity.is_finite() {
            self.bg_opacity.clamp(0.0, 1.0)
        } else {
            0.76
        };
        self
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
            | 'ә'
            | 'ө'
            | 'ү'
            | 'ұ'
            | 'і'
            | 'ї'
            | 'є'
            | 'Ә'
            | 'Ө'
            | 'Ү'
            | 'Ұ'
            | 'І'
            | 'Ї'
            | 'Є'
    )
}

/// Zero-allocation speech timing weight for a whitespace-delimited word.
/// Estimates syllable count (vowel clusters for Latin, individual vowels for Cyrillic/Turkic)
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

    let trimmed = word.trim_end_matches(['"', '\'', '’', '»', '”', ')', ']', '}']);
    let pause: u128 = match trimmed.chars().next_back() {
        Some(',' | ';' | ':' | '—' | '–') => 4,
        Some('.' | '!' | '?' | '…') => 8,
        _ => 0,
    };

    if has_alnum {
        syllables.max(1) * 10 + pause
    } else {
        pause.max(4)
    }
}

/// Returns `(active_word_index, elapsed_in_word_slice)` for `playhead` within `[cue.start, cue.end)`.
/// Uses exact word-level timestamps (`cue.words`) when available and aligned with whitespace-split
/// words, falling back to syllable/vowel weighting otherwise.
fn caption_active_word_slice(cue: &CaptionCue, playhead: Time) -> Option<(usize, Time)> {
    if playhead < cue.start || playhead >= cue.end {
        return None;
    }
    let total_ticks_i128 = (cue.end.0 as i128) - (cue.start.0 as i128);
    if total_ticks_i128 <= 0 {
        return None;
    }

    let mut word_count: usize = 0;
    let mut total_weight: u128 = 0;
    for w in cue.text.split_whitespace() {
        word_count += 1;
        total_weight += word_timing_weight(w);
    }
    if word_count == 0 {
        return None;
    }

    // Prefer exact ASR word timestamps when present and aligned 1:1 with the rendered words.
    if cue.words.len() == word_count {
        let mut active_idx: usize = 0;
        for (idx, w) in cue.words.iter().enumerate() {
            if playhead < w.start {
                break;
            }
            active_idx = idx;
            if playhead < w.end {
                break;
            }
        }
        let w_start = cue.words[active_idx].start;
        let elapsed_i128 = ((playhead.0 as i128) - (w_start.0 as i128)).max(0);
        return Some((active_idx, Time(elapsed_i128.min(i64::MAX as i128) as i64)));
    }

    if total_weight == 0 {
        return None;
    }
    let elapsed_ticks = ((playhead.0 as i128) - (cue.start.0 as i128)).max(0) as u128;
    let total_ticks_u128 = total_ticks_i128 as u128;
    let elapsed_scaled = elapsed_ticks.saturating_mul(total_weight);

    let mut acc_weight: u128 = 0;
    for (idx, w) in cue.text.split_whitespace().enumerate() {
        let start_weight = acc_weight;
        acc_weight += word_timing_weight(w);
        if idx + 1 == word_count || elapsed_scaled < acc_weight.saturating_mul(total_ticks_u128) {
            let slice_start = start_weight.saturating_mul(total_ticks_u128) / total_weight;
            let elapsed_in_word = elapsed_ticks.saturating_sub(slice_start);
            return Some((idx, Time(elapsed_in_word.min(i64::MAX as u128) as i64)));
        }
    }
    None
}

/// Returns the 0-based index of the active word in `cue` at `playhead`, using exact word-level
/// timestamps when present or weighting each whitespace-delimited word by estimated syllable/vowel
/// count plus trailing punctuation pauses across `[cue.start, cue.end)`.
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

    if mins >= 60 || secs >= 60 {
        return None;
    }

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

/// Returns `true` if `input` starts with a `WEBVTT` header (ignoring optional UTF-8 BOM and whitespace).
pub fn is_webvtt_content(input: &str) -> bool {
    let cleaned = input.strip_prefix('\u{feff}').unwrap_or(input).trim_start();
    cleaned
        .strip_prefix("WEBVTT")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t', '\r', '\n']))
}

fn parse_blocks(input: &str, is_vtt: bool) -> Vec<CaptionCue> {
    let cleaned = input.strip_prefix('\u{feff}').unwrap_or(input);
    let normalized;
    let src = if cleaned.contains('\r') {
        normalized = cleaned.replace("\r\n", "\n").replace('\r', "\n");
        normalized.as_str()
    } else {
        cleaned
    };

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
                        words: Vec::new(),
                    });
                }
            }
        }
        lines.clear();
    };

    for line in src.split('\n') {
        if line.trim().is_empty() {
            flush(&mut block, &mut cues);
        } else {
            block.push(line);
        }
    }
    flush(&mut block, &mut cues);

    cues.sort_by_key(|c| (c.start, c.end, c.id));
    cues
}

/// Parses SubRip (`.srt`) subtitle text into sorted `CaptionCue` entries.
pub fn parse_srt(input: &str) -> Vec<CaptionCue> {
    parse_blocks(input, false)
}

fn sanitize_cue_text(text: &str, escape_arrow: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut first = true;
    for raw_line in text.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        if raw_line.trim().is_empty() {
            continue;
        }
        if !first {
            out.push('\n');
        }
        first = false;
        if escape_arrow && raw_line.contains("-->") {
            let mut escaped = raw_line.replace("-->", "->");
            while escaped.contains("-->") {
                escaped = escaped.replace("-->", "->");
            }
            out.push_str(&escaped);
        } else {
            out.push_str(raw_line);
        }
    }
    out
}

/// Formats `CaptionCue` entries as SubRip (`.srt`) subtitle text, skipping invalid or empty cues.
pub fn format_srt(cues: &[CaptionCue]) -> String {
    let mut out = String::new();
    let mut seq = 0usize;
    for cue in cues {
        if cue.start.0 < 0 || cue.end <= cue.start {
            continue;
        }
        let body = sanitize_cue_text(&cue.text, true);
        if body.is_empty() {
            continue;
        }
        if seq > 0 {
            out.push('\n');
        }
        seq += 1;
        let _ = writeln!(out, "{seq}");
        let _ = writeln!(
            out,
            "{} --> {}",
            format_timestamp(cue.start, ','),
            format_timestamp(cue.end, ',')
        );
        let _ = writeln!(out, "{body}");
    }
    out
}

/// Parses WebVTT (`.vtt`) subtitle text into sorted `CaptionCue` entries.
pub fn parse_vtt(input: &str) -> Vec<CaptionCue> {
    parse_blocks(input, true)
}

/// Formats `CaptionCue` entries as WebVTT (`.vtt`) subtitle text, skipping invalid or empty cues.
pub fn format_vtt(cues: &[CaptionCue]) -> String {
    let mut out = String::from("WEBVTT\n");
    for cue in cues {
        if cue.start.0 < 0 || cue.end <= cue.start {
            continue;
        }
        let body = sanitize_cue_text(&cue.text, true);
        if body.is_empty() {
            continue;
        }
        out.push('\n');
        let _ = writeln!(
            out,
            "{} --> {}",
            format_timestamp(cue.start, '.'),
            format_timestamp(cue.end, '.')
        );
        let _ = writeln!(out, "{body}");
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

fn build_ass_karaoke_text(cue: &CaptionCue, body: &str, tag: &str) -> String {
    let total_cs = rescale_i128(
        cue.end.0.saturating_sub(cue.start.0).max(0),
        1,
        TICKS_PER_SECOND,
        1,
        100,
    )
    .max(1);
    let words: Vec<&str> = body.split_whitespace().collect();
    if words.is_empty() {
        return escape_ass_text(body);
    }

    let mut leading_cs = 0i64;
    let durations_cs: Vec<i64> = if cue.words.len() == words.len() {
        if let Some(first_w) = cue.words.first() {
            let lead_ticks = first_w
                .start
                .clamp(cue.start, cue.end)
                .0
                .saturating_sub(cue.start.0)
                .max(0);
            leading_cs = rescale_i128(lead_ticks, 1, TICKS_PER_SECOND, 1, 100).max(0);
        }
        cue.words
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let w_start = w.start.clamp(cue.start, cue.end);
                let w_end = w.end.clamp(w_start, cue.end);
                let next_start = cue
                    .words
                    .get(i + 1)
                    .map(|nw| nw.start.clamp(w_end, cue.end))
                    .unwrap_or(cue.end);
                let span = next_start.0.saturating_sub(w_start.0).max(0);
                rescale_i128(span, 1, TICKS_PER_SECOND, 1, 100).max(1)
            })
            .collect()
    } else {
        let weights: Vec<u128> = words.iter().map(|w| word_timing_weight(w)).collect();
        let sum_w: u128 = weights.iter().sum::<u128>().max(1);
        let mut cum_w: u128 = 0;
        let mut prev_cs: i64 = 0;
        let total_cs_i128 = total_cs as i128;
        let sum_w_i128 = sum_w as i128;
        weights
            .into_iter()
            .enumerate()
            .map(|(i, w)| {
                cum_w = cum_w.saturating_add(w);
                let target_cs = if i + 1 == words.len() {
                    total_cs
                } else {
                    ((cum_w as i128).saturating_mul(total_cs_i128) / sum_w_i128)
                        .clamp(0, total_cs_i128) as i64
                };
                let cs = target_cs.saturating_sub(prev_cs).max(1);
                prev_cs = prev_cs.saturating_add(cs);
                cs
            })
            .collect()
    };

    let mut out = String::new();
    if leading_cs > 0 {
        let _ = write!(out, "{{\\{tag}{leading_cs}}}");
    }
    let mut word_idx = 0usize;
    for (line_idx, line) in body.split('\n').enumerate() {
        if line_idx > 0 {
            out.push_str("\\N");
        }
        let mut first_in_line = true;
        for w in line.split_whitespace() {
            if !first_in_line {
                out.push(' ');
            }
            first_in_line = false;
            let cs = durations_cs.get(word_idx).copied().unwrap_or(10);
            let _ = write!(out, "{{\\{tag}{cs}}}{}", escape_ass_text(w));
            word_idx += 1;
        }
    }
    out
}

/// Formats `CaptionCue` entries as SubStation Alpha v4+ (`.ass`) subtitle text using `Classic` styling.
pub fn format_ass(cues: &[CaptionCue], width: u32, height: u32) -> String {
    format_ass_styled(cues, width, height, CaptionStyle::Classic)
}

/// Formats `CaptionCue` entries as SubStation Alpha v4+ (`.ass`) subtitle text honoring `CaptionStyle`.
pub fn format_ass_styled(
    cues: &[CaptionCue],
    width: u32,
    height: u32,
    style: CaptionStyle,
) -> String {
    let appearance = CaptionAppearance {
        style,
        ..CaptionAppearance::default()
    };
    format_ass_with_appearance(cues, width, height, &appearance)
}

/// Formats `CaptionCue` entries as SubStation Alpha v4+ (`.ass`) subtitle text honoring full `CaptionAppearance`.
pub fn format_ass_with_appearance(
    cues: &[CaptionCue],
    width: u32,
    height: u32,
    appearance: &CaptionAppearance,
) -> String {
    let app = appearance.sanitized();
    let play_res_x = width.max(2);
    let play_res_y = height.max(2);
    let ref_dim = play_res_y.min(play_res_x);
    let base_font = ((play_res_y as f32 * 0.048).min(ref_dim as f32 * 0.085) * app.font_scale)
        .round()
        .max(12.0) as u32;
    let margin_v = (((1.0 - app.y_pos_norm) * play_res_y as f32).round() as u32)
        .clamp(12, play_res_y.saturating_sub(24).max(12));
    let margin_lr = (play_res_x / 20).max(16);

    let bg_alpha_ass = ((1.0 - app.bg_opacity) * 255.0).round().clamp(0.0, 255.0) as u8;
    let classic_back = format!("&H{bg_alpha_ass:02X}100C0A");
    let [ar, ag, ab, _] = app.accent_color;
    let accent_ass = format!("&H00{ab:02X}{ag:02X}{ar:02X}");

    // ASS colors are &HAABBGGRR.
    let (font_size, primary, secondary, outline_col, back_col, bold, border_style, outline, shadow) =
        match app.style {
            CaptionStyle::Classic => (
                base_font.max(14),
                "&H00FFFFFF".to_string(),
                "&H00FFFFFF",
                "&H00000000",
                classic_back,
                0,
                3,
                4,
                0,
            ),
            CaptionStyle::ShortsPop => (
                ((base_font as f32 * 1.25).round() as u32).max(18),
                "&H00FFFFFF".to_string(),
                "&H00FFFFFF",
                "&H00000000",
                "&H80000000".to_string(),
                -1,
                1,
                4,
                1,
            ),
            CaptionStyle::KaraokeHighlight => (
                ((base_font as f32 * 1.15).round() as u32).max(16),
                accent_ass,
                "&H00FFFFFF",
                "&H00000000",
                "&H80000000".to_string(),
                -1,
                1,
                3,
                1,
            ),
            CaptionStyle::BoldBox => (
                ((base_font as f32 * 1.15).round() as u32).max(16),
                accent_ass,
                "&H00FFFFFF",
                "&H00000000",
                classic_back,
                -1,
                1,
                3,
                1,
            ),
        };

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
        "Style: Default,Arial,{font_size},{primary},{secondary},{outline_col},{back_col},{bold},0,0,0,100,100,0,0,{border_style},{outline},{shadow},2,{margin_lr},{margin_lr},{margin_v},1"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "[Events]");
    let _ = writeln!(
        out,
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text"
    );

    for cue in cues {
        if cue.start.0 < 0 || cue.end <= cue.start {
            continue;
        }
        let body = sanitize_cue_text(&cue.text, false);
        if body.is_empty() {
            continue;
        }
        let start = format_ass_timestamp(cue.start);
        let end = format_ass_timestamp(cue.end);
        let formatted = match app.style {
            CaptionStyle::Classic => escape_ass_text(&body),
            CaptionStyle::ShortsPop => {
                format!(
                    "{{\\fscx114\\fscy114\\t(0,120,\\fscx100\\fscy100)}}{}",
                    escape_ass_text(&body.to_uppercase())
                )
            }
            CaptionStyle::KaraokeHighlight => build_ass_karaoke_text(cue, &body, "kf"),
            CaptionStyle::BoldBox => build_ass_karaoke_text(cue, &body, "k"),
        };
        let _ = writeln!(out, "Dialogue: 0,{start},{end},Default,,0,0,0,,{formatted}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_timestamp_rejects_minutes_or_seconds_60_or_more() {
        assert!(parse_timestamp("00:59:59,999").is_some());
        assert!(parse_timestamp("00:60:00,000").is_none());
        assert!(parse_timestamp("00:00:60,000").is_none());
        assert!(parse_timestamp("00:99:99,000").is_none());
        assert!(parse_timestamp("60:00.000").is_none());
    }

    #[test]
    fn srt_vtt_roundtrip_cyrillic_and_bare_cr() {
        let raw_srt = "1\r00:00:01,000 --> 00:00:02,500\rПривет, мир!\rВторая строка\r\r2\r00:00:03,000 --> 00:00:04,000\rСәлем, әлем!";
        let cues = parse_srt(raw_srt);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "Привет, мир!\nВторая строка");
        assert_eq!(cues[1].text, "Сәлем, әлем!");

        let vtt = format_vtt(&cues);
        assert!(is_webvtt_content(&vtt));
        let parsed_vtt = parse_vtt(&vtt);
        assert_eq!(parsed_vtt.len(), 2);
        assert_eq!(parsed_vtt[0].text, cues[0].text);
        assert_eq!(parsed_vtt[1].text, cues[1].text);
    }

    #[test]
    fn formatters_skip_invalid_and_empty_cues_and_escape_arrows() {
        let cues = vec![
            CaptionCue::new(Time::from_secs_f64(-1.0), Time::from_secs_f64(1.0), "neg"),
            CaptionCue::new(Time::from_secs_f64(2.0), Time::from_secs_f64(2.0), "zero"),
            CaptionCue::new(Time::from_secs_f64(1.0), Time::from_secs_f64(2.0), "   \n "),
            CaptionCue::new(
                Time::from_secs_f64(1.0),
                Time::from_secs_f64(3.0),
                "A --> B",
            ),
        ];
        let srt = format_srt(&cues);
        assert!(srt.contains("A -> B"));
        assert!(!srt.contains("neg"));
        assert_eq!(parse_srt(&srt).len(), 1);
    }

    #[test]
    fn caption_active_word_prefers_exact_word_timestamps() {
        let cue = CaptionCue::with_words(
            Time::from_secs_f64(1.0),
            Time::from_secs_f64(4.0),
            "Привет мир тест",
            vec![
                CaptionWord {
                    start: Time::from_secs_f64(1.0),
                    end: Time::from_secs_f64(1.4),
                    text: "Привет".into(),
                },
                CaptionWord {
                    start: Time::from_secs_f64(2.5),
                    end: Time::from_secs_f64(3.0),
                    text: "мир".into(),
                },
                CaptionWord {
                    start: Time::from_secs_f64(3.2),
                    end: Time::from_secs_f64(3.9),
                    text: "тест".into(),
                },
            ],
        );
        assert_eq!(
            caption_active_word_index(&cue, Time::from_secs_f64(1.2)),
            Some(0)
        );
        // Pause between word 0 and word 1 keeps word 0 active until word 1 starts at 2.5s
        assert_eq!(
            caption_active_word_index(&cue, Time::from_secs_f64(2.0)),
            Some(0)
        );
        assert_eq!(
            caption_active_word_index(&cue, Time::from_secs_f64(2.6)),
            Some(1)
        );
        assert_eq!(
            caption_active_word_index(&cue, Time::from_secs_f64(3.5)),
            Some(2)
        );
    }

    #[test]
    fn format_ass_styled_distinguishes_styles() {
        let cues = vec![CaptionCue::new(
            Time::from_secs_f64(0.0),
            Time::from_secs_f64(2.0),
            "Hello world",
        )];
        let classic = format_ass_styled(&cues, 1920, 1080, CaptionStyle::Classic);
        let pop = format_ass_styled(&cues, 1920, 1080, CaptionStyle::ShortsPop);
        let karaoke = format_ass_styled(&cues, 1920, 1080, CaptionStyle::KaraokeHighlight);
        let bold_box = format_ass_styled(&cues, 1920, 1080, CaptionStyle::BoldBox);

        assert!(classic.contains("Hello world"));
        assert!(pop.contains("HELLO WORLD"));
        assert!(pop.contains("\\fscx114"));
        assert!(karaoke.contains("\\kf"));
        assert!(bold_box.contains("\\k"));
        assert_ne!(classic, karaoke);
    }
}
