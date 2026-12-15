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

    let parts: Vec<&str> = hms.split(':').collect();
    let (hours, mins, secs) = match parts.as_slice() {
        [h, m, s] => (
            parse_non_neg_digits(h)?,
            parse_non_neg_digits(m)?,
            parse_non_neg_digits(s)?,
        ),
        [m, s] => (0, parse_non_neg_digits(m)?, parse_non_neg_digits(s)?),
        _ => return None,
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
        let _ = writeln!(out, "{}", cue.text);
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
        let _ = writeln!(out, "{}", cue.text);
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
