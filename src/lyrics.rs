//! Synced lyrics fetching (LrcApi Apple Music TTML primary, LyricsPlus & Kugou KRC
//! syllable fallbacks, LRCLIB & NetEase read-only fallbacks), LRC/KRC/YRC/TTML
//! parsing, and local disk caching under `%LOCALAPPDATA%\agy-island\cache\lyrics`.

use crate::config;
use base64::{engine::general_purpose::STANDARD as BASE64_STD, Engine as _};
use flate2::read::ZlibDecoder;
use lrc::Lyrics as ParsedLrc;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::PathBuf,
    time::Duration,
};

const USER_AGENT: &str = "agy-island/0.1.0 (https://github.com/ikoanio/agy-island)";
const DEFAULT_LRC_API_BASE: &str = "https://api.lrc.cx";
const HTTP_TIMEOUT: Duration = Duration::from_secs(6);
const KRC_XOR_KEY: [u8; 16] = [
    64, 71, 97, 119, 94, 50, 116, 71, 81, 54, 49, 45, 206, 210, 110, 105,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricWord {
    pub start_ms: u64,
    pub duration_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricLine {
    pub time_ms: u64,
    #[serde(default)]
    pub end_ms: Option<u64>,
    pub text: String,
    /// Optional true word-by-word timestamps (e.g. from NetEase `yrc`).
    #[serde(default)]
    pub words: Vec<LyricWord>,
}

/// One renderable glowing token inside the active lyric line with its
/// illumination state (`lit`: `0.0` unplayed → `1.0` sung, `focus`: `0.0..=1.0` active glow peak).
#[derive(Debug, Clone)]
pub struct GlowToken {
    pub text: String,
    pub lit: f32,
    pub focus: f32,
}

impl LyricLine {
    /// Returns the exact display string aligned with `resolved_words()` concatenation
    /// so UTF-8 byte offsets returned by `sweep_byte_pos()` match `LineLayout::x_for_index`.
    pub fn aligned_text(&self) -> String {
        if self.words.is_empty() {
            return self.text.clone();
        }
        let mut s = String::new();
        for w in &self.words {
            s.push_str(&w.text);
        }
        let trimmed_end = s.trim_end().len();
        s.truncate(trimmed_end);
        s
    }

    /// Resolves exact syllable/word timings when present, otherwise synthesizes
    /// weighted per-character / per-word timings clamped to natural singing duration.
    pub fn resolved_words(&self, line_end_ms: u64) -> Vec<LyricWord> {
        if !self.words.is_empty() {
            let mut out = self.words.clone();
            while let Some(last) = out.last_mut() {
                let trimmed_len = last.text.trim_end().len();
                if trimmed_len == 0 {
                    out.pop();
                } else {
                    last.text.truncate(trimmed_len);
                    break;
                }
            }
            return out;
        }
        let span_end = self
            .end_ms
            .filter(|&e| e > self.time_ms)
            .unwrap_or(line_end_ms);
        let raw_span = span_end.saturating_sub(self.time_ms);
        let natural_span = estimate_natural_singing_ms(&self.text);
        // Never stretch a short lyric across a long multi-second instrumental gap.
        let fallback_span = raw_span
            .min(natural_span.saturating_add(700))
            .clamp(1_200, 18_000);
        distribute_fallback_words(&self.text, self.time_ms, fallback_span)
    }

    /// Computes exact UTF-8 byte range `(byte_start, byte_end)` inside `aligned_text()`,
    /// smooth intra-word progress `word_frac` in `0.0..=1.0`, and leading-edge glow
    /// intensity `crest_strength` in `0.0..=1.0` at `position_ms`.
    pub fn sweep_byte_pos(&self, position_ms: u64, line_end_ms: u64) -> (usize, usize, f32, f32) {
        let words = self.resolved_words(line_end_ms);
        if words.is_empty() {
            return (0, 0, 0.0, 0.0);
        }
        let total_bytes: usize = words.iter().map(|w| w.text.len()).sum();
        let first_start = words[0].start_ms;
        if position_ms < first_start {
            let crest = smoothstep(
                first_start.saturating_sub(120) as f32,
                first_start as f32,
                position_ms as f32,
            ) * 0.55;
            return (0, words[0].text.len(), 0.0, crest);
        }

        let mut cursor = 0_usize;
        let mut last_end = first_start;
        for w in &words {
            let w_start = w.start_ms;
            let w_dur = w.duration_ms.max(60);
            let w_end = w_start.saturating_add(w_dur);
            let b0 = cursor;
            let b1 = cursor + w.text.len();
            if position_ms < w_start {
                return (b0, b0, 0.0, 0.55);
            }
            if position_ms <= w_end {
                let frac = ((position_ms - w_start) as f32 / w_dur as f32).clamp(0.0, 1.0);
                return (b0, b1, frac, 1.0);
            }
            last_end = w_end;
            cursor = b1;
        }

        let after = position_ms.saturating_sub(last_end) as f32;
        let crest = (1.0 - smoothstep(0.0, 600.0, after)).clamp(0.0, 1.0);
        (total_bytes, total_bytes, 1.0, crest)
    }

    /// Returns per-character / per-word illumination levels at `position_ms`.
    /// Uses exact syllable word timestamps when available, otherwise falls back to
    /// weighted per-character / per-word timing across the line window.
    pub fn glow_tokens(&self, position_ms: u64, line_end_ms: u64) -> Vec<GlowToken> {
        let words = self.resolved_words(line_end_ms);
        if words.is_empty() {
            return Vec::new();
        }

        let mut out = Vec::with_capacity(words.len());
        let now = position_ms as f32;
        for w in words {
            let dur = w.duration_ms.max(120) as f32;
            let start = w.start_ms as f32;
            let end = start + dur;
            let lit = smoothstep(start - 35.0, end + 30.0, now);
            // Tight C¹-smooth raised-cosine crest so multi-second words don't stay frozen at peak.
            let center = start + dur * 0.5;
            let half_w = (dur * 0.45 + 110.0).clamp(150.0, 420.0);
            let dist = (now - center).abs();
            let focus = if dist >= half_w {
                0.0
            } else {
                0.5 * (1.0 + (dist / half_w * std::f32::consts::PI).cos())
            };
            out.push(GlowToken {
                text: w.text,
                lit,
                focus,
            });
        }
        out
    }
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let span = (edge1 - edge0).max(1.0);
    let t = ((x - edge0) / span).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Estimates natural singing duration for a plain LRC line so trailing instrumental gaps
/// don't drag the wave glow painfully slow across a short phrase.
fn estimate_natural_singing_ms(text: &str) -> u64 {
    let mut ms: u64 = 350;
    let mut in_word = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '\'' {
            if !in_word {
                ms += 360;
                in_word = true;
            } else {
                ms += 35;
            }
        } else {
            in_word = false;
            if ch.is_whitespace() {
                ms += 40;
            } else if is_punct_like(ch) {
                ms += 240;
            } else {
                // CJK / Hangul / Kana character.
                ms += 290;
            }
        }
    }
    ms.clamp(1_200, 12_000)
}

/// Split a plain LRC line into weighted word/character tokens for smooth
/// word-by-word glow fallback when true `yrc` timestamps are unavailable.
fn distribute_fallback_words(text: &str, start_ms: u64, span_ms: u64) -> Vec<LyricWord> {
    let mut parts: Vec<(String, f32)> = Vec::new();
    let mut ascii_buf = String::new();
    let flush_ascii = |buf: &mut String, out: &mut Vec<(String, f32)>| {
        if !buf.is_empty() {
            let len = buf.chars().count().min(8) as f32;
            out.push((std::mem::take(buf), 0.70 + 0.30 * len));
        }
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '\'' {
            ascii_buf.push(ch);
        } else if ch.is_whitespace() {
            flush_ascii(&mut ascii_buf, &mut parts);
            if let Some((last, _)) = parts.last_mut() {
                last.push(' ');
            }
        } else if is_punct_like(ch) {
            flush_ascii(&mut ascii_buf, &mut parts);
            if let Some((last, w)) = parts.last_mut() {
                last.push(ch);
                *w += 0.20;
            } else {
                parts.push((ch.to_string(), 0.35));
            }
        } else {
            // CJK / symbol / emoji character gets its own glow cell.
            flush_ascii(&mut ascii_buf, &mut parts);
            parts.push((ch.to_string(), 1.0));
        }
    }
    flush_ascii(&mut ascii_buf, &mut parts);

    let total_w: f32 = parts.iter().map(|(_, w)| *w).sum();
    if total_w <= 1e-4 {
        return Vec::new();
    }

    let mut cursor = start_ms as f32;
    parts
        .into_iter()
        .map(|(txt, w)| {
            let dur = (span_ms as f32 * (w / total_w)).max(80.0);
            let word = LyricWord {
                start_ms: cursor.round() as u64,
                duration_ms: dur.round() as u64,
                text: txt,
            };
            cursor += dur;
            word
        })
        .collect()
}

fn is_punct_like(ch: char) -> bool {
    matches!(
        ch,
        ',' | '.' | '!' | '?' | ';' | ':' | '"' | ')' | ']' | '，' | '。' | '！' | '？' | '；' | '：' | '、' | '”' | '’' | '）' | '】'
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum LyricsData {
    Synced {
        source: String,
        lines: Vec<LyricLine>,
    },
    Plain {
        source: String,
        lines: Vec<String>,
    },
    Instrumental {
        source: String,
    },
    NotFound,
}

impl LyricsData {
    /// Returns the index of the active lyric line for `position_ms`, if synced.
    pub fn active_index(&self, position_ms: u64) -> Option<usize> {
        let Self::Synced { lines, .. } = self else {
            return None;
        };
        if lines.is_empty() {
            return None;
        }
        let idx = lines.partition_point(|l| l.time_ms <= position_ms);
        idx.checked_sub(1)
    }

    /// Returns the active lyric line index while singing, returning `None` during
    /// song intro (`position_ms < lines[0].time_ms`) and clear instrumental interludes
    /// (`end_ms` known, past `end_ms + 1200ms`, and next line/end `>= 2500ms` away).
    pub fn active_line_if_singing(&self, position_ms: u64, duration_ms: u64) -> Option<usize> {
        let Self::Synced { lines, .. } = self else {
            return None;
        };
        if lines.is_empty() || position_ms < lines[0].time_ms {
            return None;
        }
        let idx = self.active_index(position_ms)?;
        let line = &lines[idx];
        if let Some(end_ms) = line.end_ms.filter(|&e| e > line.time_ms) {
            if position_ms > end_ms.saturating_add(1_200) {
                let next_start = lines
                    .get(idx + 1)
                    .map(|l| l.time_ms)
                    .unwrap_or_else(|| duration_ms.max(end_ms.saturating_add(5_000)));
                if next_start.saturating_sub(position_ms) >= 2_500 {
                    return None;
                }
            }
        }
        Some(idx)
    }

    #[cfg(test)]
    pub fn active_line_text(&self, position_ms: u64) -> Option<&str> {
        let Self::Synced { lines, .. } = self else {
            return None;
        };
        self.active_index(position_ms)
            .and_then(|i| lines.get(i))
            .map(|l| l.text.as_str())
    }

    /// Returns `(active_index, line_progress_0_to_1)` for sheen/progress lighting.
    /// Clamps line duration to `[1200, 18000]` ms so rapid or outro lines feel balanced.
    pub fn active_line_window(&self, position_ms: u64, duration_ms: u64) -> Option<(usize, f32)> {
        let Self::Synced { lines, .. } = self else {
            return None;
        };
        let idx = self.active_index(position_ms)?;
        let line = &lines[idx];
        let start = line.time_ms;
        let raw_end = line
            .end_ms
            .filter(|&e| e > start)
            .or_else(|| lines.get(idx + 1).map(|l| l.time_ms).filter(|&t| t > start))
            .unwrap_or_else(|| {
                if duration_ms > start {
                    duration_ms
                } else {
                    start + 4_000
                }
            });
        let span = raw_end.saturating_sub(start).clamp(1_200, 18_000);
        let progress = (position_ms.saturating_sub(start) as f32 / span as f32).clamp(0.0, 1.0);
        Some((idx, progress))
    }

    /// End timestamp hint for line `idx` (used for fallback word glow timing).
    pub fn line_end_hint(&self, idx: usize, duration_ms: u64) -> u64 {
        let Self::Synced { lines, .. } = self else {
            return duration_ms;
        };
        let Some(line) = lines.get(idx) else {
            return duration_ms;
        };
        line.end_ms
            .filter(|&e| e > line.time_ms)
            .or_else(|| {
                lines
                    .get(idx + 1)
                    .map(|l| l.time_ms)
                    .filter(|&t| t > line.time_ms)
            })
            .unwrap_or_else(|| {
                if duration_ms > line.time_ms {
                    duration_ms
                } else {
                    line.time_ms + 4_000
                }
            })
    }

    pub fn has_word_timing(&self) -> bool {
        matches!(self, Self::Synced { lines, .. } if lines.iter().any(|l| !l.words.is_empty()))
    }
}

pub fn format_mmss(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// Sanitize a track cache key into a deterministic, Windows-safe filename stem.
pub fn cache_filename(title: &str, artist: &str, duration_ms: u64) -> String {
    let dur_bucket = duration_ms / 1000;
    let raw = format!(
        "{}|{}|{}",
        artist.trim().to_ascii_lowercase(),
        title.trim().to_ascii_lowercase(),
        dur_bucket
    );
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in raw.bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let slug: String = format!("{artist}-{title}")
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(36)
        .collect();
    let slug = slug.trim_matches('_');
    if slug.is_empty() {
        format!("am6_{hash:016x}.json")
    } else {
        format!("{slug}_am6_{hash:016x}.json")
    }
}

fn lyrics_cache_dir() -> Option<PathBuf> {
    config::cache_dir().map(|d| d.join("lyrics"))
}

fn read_cache(path: &PathBuf) -> Option<LyricsData> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_cache(path: &PathBuf, data: &LyricsData) {
    if matches!(data, LyricsData::NotFound) {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(data) {
        let _ = fs::write(path, json);
    }
}

/// Parse an LRC string using the `lrc` crate. Falls back to line-by-line
/// filtering if a stray non-standard line trips strict document parsing.
pub fn parse_lrc(raw: &str) -> Vec<LyricLine> {
    let normalized = normalize_lrc_for_crate(raw);
    let parsed = ParsedLrc::from_str(&normalized).or_else(|_| {
        // Retry keeping only lines that start with a bracketed numeric timestamp tag.
        let filtered: String = normalized
            .lines()
            .filter(|line| {
                let t = line.trim();
                t.starts_with('[')
                    && t.as_bytes()
                        .get(1)
                        .is_some_and(|b| b.is_ascii_digit())
            })
            .collect::<Vec<_>>()
            .join("\n");
        ParsedLrc::from_str(&filtered)
    });

    let Ok(doc) = parsed else {
        return Vec::new();
    };

    let mut out: Vec<LyricLine> = doc
        .get_timed_lines()
        .iter()
        .filter_map(|(tag, text)| {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return None;
            }
            let ts = tag.get_timestamp();
            if ts < 0 {
                return None;
            }
            Some(LyricLine {
                time_ms: ts as u64,
                end_ms: None,
                text: trimmed.to_string(),
                words: Vec::new(),
            })
        })
        .collect();
    out.sort_by_key(|l| l.time_ms);
    out
}

/// Convert CRLF to LF and clamp 3-digit millisecond fractions (e.g. `[01:02.345]`)
/// to 2-digit centiseconds so `lrc 0.2.0` parses timestamps accurately.
fn normalize_lrc_for_crate(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        let mut rest = line.trim();
        while rest.starts_with('[') {
            let Some(end) = rest.find(']') else {
                break;
            };
            let inside = &rest[1..end];
            if let Some((min, sec_frac)) = inside.split_once(':') {
                if !min.is_empty()
                    && min.bytes().all(|b| b.is_ascii_digit())
                    && sec_frac.contains('.')
                {
                    if let Some((sec, frac)) = sec_frac.split_once('.') {
                        if sec.bytes().all(|b| b.is_ascii_digit())
                            && frac.bytes().all(|b| b.is_ascii_digit())
                            && frac.len() > 2
                        {
                            out.push('[');
                            out.push_str(min);
                            out.push(':');
                            out.push_str(sec);
                            out.push('.');
                            out.push_str(&frac[..2]);
                            out.push(']');
                            rest = &rest[end + 1..];
                            continue;
                        }
                    }
                }
            }
            out.push_str(&rest[..=end]);
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        out.push('\n');
    }
    out
}

fn build_agent(proxy_url: Option<&str>) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(HTTP_TIMEOUT)
        .timeout_write(Duration::from_secs(5))
        .user_agent(USER_AGENT);
    if let Some(url) = proxy_url {
        if let Ok(proxy) = ureq::Proxy::new(url) {
            builder = builder.proxy(proxy);
        }
    }
    builder.build()
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => {
                out.push('%');
                out.push_str(&format!("{b:02X}"));
            }
        }
    }
    out
}

fn clean_title_noise(title: &str) -> String {
    let mut t = title.trim();
    for suffix in [
        " - YouTube",
        " - YouTube Music",
        " - 哔哩哔哩",
        " - Bilibili",
        " - bilibili",
        "_哔哩哔哩_bilibili",
        " (Official Music Video)",
        " (Official Video)",
        " (Official Audio)",
        " (Lyrics)",
        " (Lyric Video)",
    ] {
        if let Some(stripped) = t.strip_suffix(suffix) {
            let trimmed = stripped.trim();
            if !trimmed.is_empty() {
                t = trimmed;
            }
        }
    }
    t.to_string()
}

fn contains_cjk(s: &str) -> bool {
    s.chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c))
}

/// Parse NetEase `yrc` word-by-word lyrics (`[line_ms,dur_ms](w_ms,w_dur,0)word...`).
pub fn parse_yrc(raw: &str) -> Vec<LyricLine> {
    let mut out = Vec::new();
    for raw_line in raw.replace("\r\n", "\n").replace('\r', "\n").lines() {
        let line = raw_line.trim();
        // Skip empty lines and JSON metadata headers like `{"t":0,"c":[...]}`.
        if line.is_empty() || line.starts_with('{') || !line.starts_with('[') {
            continue;
        }
        let Some(header_end) = line.find(']') else {
            continue;
        };
        let header = &line[1..header_end];
        let mut hparts = header.split(',');
        let Some(Ok(line_start)) = hparts.next().map(str::parse::<u64>) else {
            continue;
        };
        let line_dur = hparts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);

        let mut rest = &line[header_end + 1..];
        let mut words: Vec<LyricWord> = Vec::new();
        let mut full_text = String::new();

        while let Some(open) = rest.find('(') {
            let Some(close_rel) = rest[open + 1..].find(')') else {
                break;
            };
            let close = open + 1 + close_rel;
            let meta = &rest[open + 1..close];
            let after_meta = &rest[close + 1..];
            let next_open = after_meta.find('(').unwrap_or(after_meta.len());
            let word_text = &after_meta[..next_open];
            rest = &after_meta[next_open..];

            let mut mparts = meta.split(',');
            let Some(Ok(w_start)) = mparts.next().map(str::parse::<u64>) else {
                continue;
            };
            let w_dur = mparts
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);

            if !word_text.is_empty() {
                full_text.push_str(word_text);
                words.push(LyricWord {
                    start_ms: w_start,
                    duration_ms: w_dur.max(60),
                    text: word_text.to_string(),
                });
            }
        }

        let trimmed_text = full_text.trim();
        if trimmed_text.is_empty() || words.is_empty() {
            continue;
        }
        let end_ms = if line_dur > 0 {
            Some(line_start.saturating_add(line_dur))
        } else {
            words
                .last()
                .map(|w| w.start_ms.saturating_add(w.duration_ms))
        };
        out.push(LyricLine {
            time_ms: line_start,
            end_ms,
            text: trimmed_text.to_string(),
            words,
        });
    }
    out.sort_by_key(|l| l.time_ms);
    out
}

/// Fetch lyrics with disk caching, **prioritizing NetEase `yrc` true word-by-word timestamps**.
///
/// Split Apple Music's packed `"Artist — Album"` string (e.g. `"IU — Palette"`, `"IU — Single"`)
/// into clean `(artist, album)` fields so lyric searches match the real studio track.
pub fn split_artist_album(raw_artist: &str, raw_album: &str) -> (String, String) {
    let mut artist = raw_artist.trim().to_string();
    let mut album = raw_album.trim().to_string();
    for sep in [" — ", " – "] {
        if let Some((a, b)) = artist.split_once(sep) {
            let a = a.trim();
            let b = b.trim();
            if !a.is_empty() {
                if album.is_empty() && !b.is_empty() {
                    album = b.to_string();
                }
                artist = a.to_string();
                break;
            }
        }
    }
    for suffix in [" - Single", " - EP", " (Single)", " (EP)"] {
        if album.ends_with(suffix) {
            let trimmed = album[..album.len() - suffix.len()].trim();
            album = trimmed.to_string();
        }
    }
    (artist, album)
}

/// Decode a base64-encoded Kugou `krc` lyric payload (`"krc1"` header + XOR + zlib → UTF-8).
pub fn decode_krc_content(b64: &str) -> Option<String> {
    let raw = BASE64_STD.decode(b64.trim()).ok()?;
    if raw.len() <= 4 || &raw[..4] != b"krc1" {
        return None;
    }
    let mut xored = Vec::with_capacity(raw.len() - 4);
    for (i, &b) in raw[4..].iter().enumerate() {
        xored.push(b ^ KRC_XOR_KEY[i & 15]);
    }
    let mut decoder = ZlibDecoder::new(xored.as_slice());
    let mut out = String::new();
    decoder.read_to_string(&mut out).ok()?;
    Some(out)
}

fn is_kugou_credit_line(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    for prefix in [
        "作词：",
        "作词:",
        "作曲：",
        "作曲:",
        "编曲：",
        "编曲:",
        "制作人：",
        "制作人:",
        "混音：",
        "混音:",
        "母带：",
        "母带:",
        "录音：",
        "录音:",
        "和声：",
        "和声:",
        "吉他：",
        "吉他:",
        "词：",
        "词:",
        "曲：",
        "曲:",
        "lyrics by",
        "composed by",
        "arranged by",
        "produced by",
        "mixed by",
        "mastered by",
    ] {
        if t.starts_with(prefix) || lower.starts_with(prefix) {
            return true;
        }
    }
    false
}

/// Parse decoded Kugou `krc` lyrics (`[line_start_ms,line_dur_ms]<w_off,w_dur,flag>text`).
pub fn parse_krc(raw: &str) -> Vec<LyricLine> {
    let mut out = Vec::new();
    for raw_line in raw.replace("\r\n", "\n").replace('\r', "\n").lines() {
        let line = raw_line.trim();
        if line.is_empty() || !line.starts_with('[') {
            continue;
        }
        let Some(header_end) = line.find(']') else {
            continue;
        };
        let header = &line[1..header_end];
        let mut hparts = header.split(',');
        let Some(Ok(line_start)) = hparts.next().map(str::parse::<u64>) else {
            continue;
        };
        let Some(line_dur) = hparts.next().and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };

        let mut rest = &line[header_end + 1..];
        let mut words: Vec<LyricWord> = Vec::new();
        let mut full_text = String::new();

        while let Some(open) = rest.find('<') {
            let Some(close_rel) = rest[open + 1..].find('>') else {
                break;
            };
            let close = open + 1 + close_rel;
            let meta = &rest[open + 1..close];
            let after_meta = &rest[close + 1..];
            let next_open = after_meta.find('<').unwrap_or(after_meta.len());
            let word_text = &after_meta[..next_open];
            rest = &after_meta[next_open..];

            let mut mparts = meta.split(',');
            let Some(Ok(w_off)) = mparts.next().map(str::parse::<u64>) else {
                continue;
            };
            let w_dur = mparts
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);

            if !word_text.is_empty() {
                full_text.push_str(word_text);
                words.push(LyricWord {
                    start_ms: line_start.saturating_add(w_off),
                    duration_ms: w_dur.max(60),
                    text: word_text.to_string(),
                });
            }
        }

        let trimmed = full_text.trim();
        if trimmed.is_empty() || words.is_empty() || is_kugou_credit_line(trimmed) {
            continue;
        }
        let end_ms = if line_dur > 0 {
            Some(line_start.saturating_add(line_dur))
        } else {
            words
                .last()
                .map(|w| w.start_ms.saturating_add(w.duration_ms))
        };
        out.push(LyricLine {
            time_ms: line_start,
            end_ms,
            text: trimmed.to_string(),
            words,
        });
    }
    out.sort_by_key(|l| l.time_ms);
    // Filter pure title/artist splash lines such as `"Song - Artist"` at the very start.
    if out.len() >= 2
        && out[0].time_ms <= 5_000
        && out[0].text.contains(" - ")
        && (out[1]
            .time_ms
            .saturating_sub(out[0].end_ms.unwrap_or(out[0].time_ms))
            >= 4_000
            || out[1].time_ms.saturating_sub(out[0].time_ms) >= 6_000)
    {
        out.remove(0);
    }
    out
}

#[derive(Deserialize)]
struct KugouSongSearchResp {
    data: Option<KugouSongSearchData>,
}

#[derive(Deserialize)]
struct KugouSongSearchData {
    info: Option<Vec<KugouSongInfo>>,
}

#[derive(Deserialize)]
struct KugouSongInfo {
    #[serde(default)]
    hash: String,
    #[serde(default)]
    songname: String,
    #[serde(default)]
    singername: String,
    #[serde(default)]
    duration: u64,
}

#[derive(Deserialize)]
struct KugouLyricSearchResp {
    candidates: Option<Vec<KugouLyricCandidate>>,
}

#[derive(Deserialize)]
struct KugouLyricCandidate {
    #[serde(default)]
    id: String,
    #[serde(default)]
    accesskey: String,
    #[serde(default)]
    song: String,
    #[serde(default)]
    singer: String,
    #[serde(default)]
    duration: u64,
    #[serde(default)]
    krctype: i64,
}

#[derive(Deserialize)]
struct KugouLyricDownloadResp {
    content: Option<String>,
}

fn score_kugou_match(
    name: &str,
    singer: &str,
    cand_dur_ms: u64,
    krctype: i64,
    query_title: &str,
    query_artist: &str,
    target_ms: u64,
) -> i64 {
    let mut score: i64 = 0;
    let qt = query_title.trim().to_ascii_lowercase();
    let sn = name.trim().to_ascii_lowercase();
    if !qt.is_empty() {
        let qt_core = qt.split(['(', '（', '[']).next().unwrap_or(&qt).trim();
        let sn_core = sn.split(['(', '（', '[']).next().unwrap_or(&sn).trim();
        if sn_core == qt_core {
            score += 700;
        } else if sn_core.contains(qt_core) || qt_core.contains(sn_core) {
            score += 320;
        } else {
            score -= 550;
        }
    }
    if target_ms > 0 && cand_dur_ms > 0 {
        let diff = cand_dur_ms.abs_diff(target_ms);
        score += if diff <= 2_000 {
            1_000
        } else if diff <= 4_000 {
            650
        } else if diff <= 10_000 {
            150
        } else if diff <= 20_000 {
            -250
        } else {
            -1_000
        };
    }

    let qa = query_artist.trim().to_ascii_lowercase();
    if !qa.is_empty() {
        let qa_primary = qa
            .split(&['&', ',', '/'][..])
            .next()
            .unwrap_or(&qa)
            .trim();
        let an = singer.to_ascii_lowercase();
        if an.contains(&qa) || (!qa_primary.is_empty() && an.contains(qa_primary)) {
            score += 500;
        } else {
            score -= 250;
        }
    }

    if krctype == 1 {
        score += 120;
    }

    for bad in [
        "live",
        "cover",
        "翻唱",
        "remix",
        "mashup",
        "串烧",
        "medley",
        "dj",
        "sped up",
        "slowed",
        "instrumental",
        "伴奏",
    ] {
        if sn.contains(bad) && !qt.contains(bad) {
            score -= 650;
        }
    }
    score
}

fn fetch_kugou(title: &str, artist: &str, duration_ms: u64) -> LyricsData {
    // Domestic endpoint: direct connection without proxy hops.
    let agent = build_agent(None);
    let query = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{title} {artist}")
    };

    // 1. Optional song lookup to obtain a matching track hash & exact duration hint.
    let song_url = format!(
        "http://mobilecdn.kugou.com/api/v3/search/song?format=json&keyword={}&page=1&pagesize=8",
        percent_encode(&query)
    );
    let mut best_hash = String::new();
    let mut hint_dur_ms = duration_ms;
    if let Ok(resp) = agent.get(&song_url).call() {
        if let Ok(body) = resp.into_string() {
            if let Ok(parsed) = serde_json::from_str::<KugouSongSearchResp>(&body) {
                if let Some(songs) = parsed.data.and_then(|d| d.info) {
                    if let Some((_, s)) = songs
                        .into_iter()
                        .enumerate()
                        .map(|(rank, s)| {
                            let dur_ms = s.duration.saturating_mul(1_000);
                            let rank_bonus = (8_usize.saturating_sub(rank) as i64) * 25;
                            let sc = score_kugou_match(
                                &s.songname,
                                &s.singername,
                                dur_ms,
                                0,
                                title,
                                artist,
                                duration_ms,
                            ) + rank_bonus;
                            (sc, s)
                        })
                        .filter(|(sc, _)| *sc >= 250)
                        .max_by_key(|(sc, _)| *sc)
                    {
                        best_hash = s.hash;
                        if hint_dur_ms == 0 && s.duration > 0 {
                            hint_dur_ms = s.duration.saturating_mul(1_000);
                        }
                    }
                }
            }
        }
    }

    // 2. Query KRC lyric candidates (with hash when available, else keyword-only).
    let mut search_urls = Vec::with_capacity(2);
    if !best_hash.is_empty() {
        search_urls.push(format!(
            "http://lyrics.kugou.com/search?ver=1&man=yes&client=pc&keyword={}&duration={}&hash={}",
            percent_encode(&query),
            hint_dur_ms,
            percent_encode(&best_hash)
        ));
    }
    search_urls.push(format!(
        "http://lyrics.kugou.com/search?ver=1&man=yes&client=pc&keyword={}&duration={}",
        percent_encode(&query),
        hint_dur_ms
    ));

    let mut ranked: Vec<(i64, KugouLyricCandidate)> = Vec::new();
    for url in search_urls {
        let Ok(resp) = agent.get(&url).call() else {
            continue;
        };
        let Ok(body) = resp.into_string() else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<KugouLyricSearchResp>(&body) else {
            continue;
        };
        let Some(cands) = parsed.candidates else {
            continue;
        };
        ranked = cands
            .into_iter()
            .filter(|c| !c.id.is_empty() && !c.accesskey.is_empty())
            .enumerate()
            .map(|(rank, c)| {
                let rank_bonus = (10_usize.saturating_sub(rank) as i64) * 15;
                let sc = score_kugou_match(
                    &c.song,
                    &c.singer,
                    c.duration,
                    c.krctype,
                    title,
                    artist,
                    hint_dur_ms,
                ) + rank_bonus;
                (sc, c)
            })
            .filter(|(sc, _)| *sc >= 250)
            .collect();
        if !ranked.is_empty() {
            break;
        }
    }
    if ranked.is_empty() {
        return LyricsData::NotFound;
    }
    ranked.sort_by_key(|a| std::cmp::Reverse(a.0));

    // 3. Download and decode top candidate(s) as true word-by-word KRC.
    for (_, cand) in ranked.into_iter().take(2) {
        let dl_url = format!(
            "http://lyrics.kugou.com/download?ver=1&client=pc&id={}&accesskey={}&fmt=krc&charset=utf8",
            percent_encode(&cand.id),
            percent_encode(&cand.accesskey)
        );
        let Ok(resp) = agent.get(&dl_url).call() else {
            continue;
        };
        let Ok(body) = resp.into_string() else {
            continue;
        };
        let Ok(dl) = serde_json::from_str::<KugouLyricDownloadResp>(&body) else {
            continue;
        };
        let Some(b64) = dl.content else {
            continue;
        };
        let Some(decoded) = decode_krc_content(&b64) else {
            continue;
        };
        let lines = parse_krc(&decoded);
        if !lines.is_empty() {
            return LyricsData::Synced {
                source: "酷狗·逐字".to_string(),
                lines,
            };
        }
    }

    LyricsData::NotFound
}

#[derive(Deserialize)]
struct LrcApiItem {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    artist: Option<String>,
    #[serde(default)]
    album: Option<String>,
    #[serde(default)]
    duration: Option<serde_json::Value>,
    #[serde(default)]
    lrc_ttml: Option<String>,
    #[serde(default)]
    lrc: Option<String>,
    #[serde(default)]
    score: Option<f64>,
}

fn parse_duration_secs_ms(val: Option<&serde_json::Value>) -> u64 {
    let Some(v) = val else {
        return 0;
    };
    let secs = match v {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    match secs {
        Some(s) if s.is_finite() && s > 0.0 => (s * 1000.0).round() as u64,
        _ => 0,
    }
}

fn score_lrcapi_candidate(
    item: &LrcApiItem,
    query_title: &str,
    query_artist: &str,
    query_album: &str,
    target_ms: u64,
) -> i64 {
    let mut score: i64 = 0;
    let qt = query_title.trim().to_ascii_lowercase();
    let sn = item.title.as_deref().unwrap_or("").trim().to_ascii_lowercase();
    if !qt.is_empty() && !sn.is_empty() {
        let qt_core = qt.split(['(', '（', '[']).next().unwrap_or(&qt).trim();
        let sn_core = sn.split(['(', '（', '[']).next().unwrap_or(&sn).trim();
        if sn_core == qt_core {
            score += 700;
        } else if sn_core.contains(qt_core) || qt_core.contains(sn_core) {
            score += 320;
        } else {
            score -= 550;
        }
    }

    let qa = query_artist.trim().to_ascii_lowercase();
    if !qa.is_empty() {
        let qa_primary = qa
            .split(&['&', ',', '/'][..])
            .next()
            .unwrap_or(&qa)
            .trim();
        let an = item.artist.as_deref().unwrap_or("").to_ascii_lowercase();
        if an.contains(&qa) || (!qa_primary.is_empty() && an.contains(qa_primary)) {
            score += 500;
        } else if !an.is_empty() {
            score -= 250;
        }
    }

    let qal = query_album.trim().to_ascii_lowercase();
    if !qal.is_empty() {
        let al = item.album.as_deref().unwrap_or("").to_ascii_lowercase();
        if !al.is_empty() && (al == qal || al.contains(&qal) || qal.contains(&al)) {
            score += 180;
        }
    }

    let cand_ms = parse_duration_secs_ms(item.duration.as_ref());
    if target_ms > 0 && cand_ms > 0 {
        let diff = cand_ms.abs_diff(target_ms);
        score += if diff <= 2_000 {
            1_000
        } else if diff <= 4_000 {
            650
        } else if diff <= 10_000 {
            150
        } else if diff <= 20_000 {
            -250
        } else {
            -1_000
        };
    }

    if item
        .lrc_ttml
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        score += 350;
    } else if item.lrc.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        score += 80;
    }

    if let Some(api_score) = item.score {
        if api_score.is_finite() {
            score += (api_score.clamp(0.0, 100.0) * 1.5).round() as i64;
        }
    }

    for bad in [
        "live",
        "cover",
        "翻唱",
        "remix",
        "mashup",
        "串烧",
        "medley",
        "dj",
        "sped up",
        "slowed",
        "instrumental",
        "伴奏",
    ] {
        if sn.contains(bad) && !qt.contains(bad) {
            score -= 650;
        }
    }
    score
}

fn parse_lrcapi_response(
    body: &str,
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
) -> (Option<LyricsData>, Option<LyricsData>) {
    let Ok(items) = serde_json::from_str::<Vec<LrcApiItem>>(body) else {
        return (None, None);
    };
    let mut ranked: Vec<(i64, LrcApiItem)> = items
        .into_iter()
        .enumerate()
        .map(|(rank, it)| {
            let rank_bonus = (10_usize.saturating_sub(rank) as i64) * 10;
            let sc = score_lrcapi_candidate(&it, title, artist, album, duration_ms) + rank_bonus;
            (sc, it)
        })
        .filter(|(sc, _)| *sc >= 250)
        .collect();
    ranked.sort_by_key(|a| std::cmp::Reverse(a.0));

    let mut line_fallback: Option<LyricsData> = None;
    for (_, item) in ranked.into_iter().take(3) {
        if let Some(ttml) = item.lrc_ttml.as_deref() {
            if !ttml.trim().is_empty() {
                let lines = parse_ttml(ttml);
                if lines.iter().any(|l| !l.words.is_empty()) {
                    return (
                        Some(LyricsData::Synced {
                            source: "Apple·逐字".to_string(),
                            lines,
                        }),
                        None,
                    );
                }
                if !lines.is_empty() && line_fallback.is_none() {
                    line_fallback = Some(LyricsData::Synced {
                        source: "LrcApi".to_string(),
                        lines,
                    });
                }
            }
        }
        if line_fallback.is_none() {
            if let Some(lrc_raw) = item.lrc.as_deref() {
                let lines = parse_lrc(lrc_raw);
                if !lines.is_empty() {
                    line_fallback = Some(LyricsData::Synced {
                        source: "LrcApi".to_string(),
                        lines,
                    });
                }
            }
        }
    }
    (None, line_fallback)
}

fn fetch_lrcapi(
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    api_base_url: Option<&str>,
) -> (Option<LyricsData>, Option<LyricsData>) {
    let base = api_base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_LRC_API_BASE)
        .trim_end_matches('/');
    let url = if artist.is_empty() {
        format!("{base}/jsonapi?title={}", percent_encode(title))
    } else {
        format!(
            "{base}/jsonapi?title={}&artist={}",
            percent_encode(title),
            percent_encode(artist)
        )
    };
    // Direct domestic connection without proxy hops.
    let agent = build_agent(None);
    let Ok(resp) = agent.get(&url).call() else {
        return (None, None);
    };
    let Ok(body) = resp.into_string() else {
        return (None, None);
    };
    parse_lrcapi_response(&body, title, artist, album, duration_ms)
}

#[derive(Deserialize)]
struct LyricsPlusResp {
    #[serde(default)]
    metadata: Option<LyricsPlusMeta>,
    #[serde(default)]
    lyrics: Option<Vec<LyricsPlusLine>>,
}

#[derive(Deserialize)]
struct LyricsPlusMeta {
    #[serde(default)]
    source: Option<String>,
}

#[derive(Deserialize)]
struct LyricsPlusLine {
    #[serde(default)]
    time: u64,
    #[serde(default)]
    duration: u64,
    #[serde(default)]
    text: String,
    #[serde(default)]
    syllabus: Option<Vec<LyricsPlusSyllable>>,
}

#[derive(Deserialize)]
struct LyricsPlusSyllable {
    #[serde(default)]
    time: u64,
    #[serde(default)]
    duration: u64,
    #[serde(default)]
    text: String,
}

fn parse_lyricsplus_response(body: &str) -> LyricsData {
    let Ok(parsed) = serde_json::from_str::<LyricsPlusResp>(body) else {
        return LyricsData::NotFound;
    };
    let Some(raw_lines) = parsed.lyrics else {
        return LyricsData::NotFound;
    };
    let mut lines = Vec::with_capacity(raw_lines.len());
    for rl in raw_lines {
        let mut words = Vec::new();
        let mut joined = String::new();
        if let Some(syls) = rl.syllabus {
            for s in syls {
                if s.text.is_empty() {
                    continue;
                }
                joined.push_str(&s.text);
                words.push(LyricWord {
                    start_ms: s.time,
                    duration_ms: s.duration.max(60),
                    text: s.text,
                });
            }
        }
        let text = if !joined.trim().is_empty() {
            joined.trim().to_string()
        } else {
            rl.text.trim().to_string()
        };
        if text.is_empty() {
            continue;
        }
        let end_ms = if rl.duration > 0 {
            Some(rl.time.saturating_add(rl.duration))
        } else {
            words
                .last()
                .map(|w| w.start_ms.saturating_add(w.duration_ms))
        };
        lines.push(LyricLine {
            time_ms: rl.time,
            end_ms,
            text,
            words,
        });
    }
    if lines.is_empty() {
        return LyricsData::NotFound;
    }
    lines.sort_by_key(|l| l.time_ms);
    let has_words = lines.iter().any(|l| !l.words.is_empty());
    let src_tag = parsed
        .metadata
        .and_then(|m| m.source)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let is_apple = src_tag == "apple" || src_tag == "lrc.red";
    let source = if has_words && is_apple {
        "Apple·逐字"
    } else if has_words {
        "LyricsPlus·逐字"
    } else {
        "LyricsPlus"
    };
    LyricsData::Synced {
        source: source.to_string(),
        lines,
    }
}

fn fetch_lyricsplus(
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    proxy_url: Option<&str>,
) -> LyricsData {
    let mut url = format!(
        "https://lyricsplus.binimum.org/v2/lyrics/get?title={}&artist={}",
        percent_encode(title),
        percent_encode(artist)
    );
    if !album.trim().is_empty() {
        url.push_str("&album=");
        url.push_str(&percent_encode(album.trim()));
    }
    if duration_ms > 0 {
        url.push_str("&duration=");
        url.push_str(&((duration_ms as f64 / 1000.0).round() as u64).to_string());
    }
    let agent = build_agent(proxy_url);
    let Ok(resp) = agent.get(&url).call() else {
        return LyricsData::NotFound;
    };
    let Ok(body) = resp.into_string() else {
        return LyricsData::NotFound;
    };
    parse_lyricsplus_response(&body)
}

fn is_placeholder_title(title: &str) -> bool {
    matches!(
        title.trim().to_ascii_lowercase().as_str(),
        "正在连接" | "连接中" | "加载中" | "connecting" | "connecting..." | "loading" | "loading..."
    )
}

/// Fetch synced lyrics with Apple Music syllable priority:
/// 1. Local cache (`%LOCALAPPDATA%\agy-island\cache\lyrics\*_am6_*.json`)
/// 2. LrcApi (`api.lrc.cx`, direct, official Apple Music TTML syllable lyrics)
/// 3. LyricsPlus (`lyricsplus.binimum.org`, proxy, multi-source syllable JSON)
/// 4. Kugou KRC (`酷狗·逐字`, direct)
/// 5. Line-synced fallbacks: LrcApi / LyricsPlus line-synced → LRCLIB / NetEase v1
pub fn fetch_lyrics(
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    proxy_url: Option<&str>,
    api_base_url: Option<&str>,
) -> LyricsData {
    let clean_title = clean_title_noise(title);
    let (clean_artist, clean_album) = split_artist_album(artist, album);
    if clean_title.is_empty() || is_placeholder_title(&clean_title) {
        return LyricsData::NotFound;
    }

    let cache_path =
        lyrics_cache_dir().map(|dir| dir.join(cache_filename(&clean_title, &clean_artist, duration_ms)));
    if let Some(ref p) = cache_path {
        if let Some(hit) = read_cache(p) {
            return hit;
        }
    }

    let (lrcapi_word, lrcapi_line) =
        fetch_lrcapi(&clean_title, &clean_artist, &clean_album, duration_ms, api_base_url);
    let result = if let Some(word) = lrcapi_word {
        word
    } else {
        let lp = fetch_lyricsplus(&clean_title, &clean_artist, &clean_album, duration_ms, proxy_url);
        if lp.has_word_timing() {
            lp
        } else {
            let kugou = fetch_kugou(&clean_title, &clean_artist, duration_ms);
            if kugou.has_word_timing() {
                kugou
            } else if let Some(line) = lrcapi_line {
                line
            } else if matches!(lp, LyricsData::Synced { .. }) {
                lp
            } else if contains_cjk(&clean_title) || contains_cjk(&clean_artist) {
                let netease = fetch_netease(&clean_title, &clean_artist, duration_ms, proxy_url);
                if netease.has_word_timing()
                    || matches!(netease, LyricsData::Synced { .. } | LyricsData::Instrumental { .. })
                {
                    netease
                } else {
                    let lrclib =
                        fetch_lrclib(&clean_title, &clean_artist, &clean_album, duration_ms, proxy_url);
                    if !matches!(lrclib, LyricsData::NotFound) {
                        lrclib
                    } else {
                        netease
                    }
                }
            } else {
                let lrclib =
                    fetch_lrclib(&clean_title, &clean_artist, &clean_album, duration_ms, proxy_url);
                if matches!(lrclib, LyricsData::Synced { .. } | LyricsData::Instrumental { .. }) {
                    lrclib
                } else {
                    let netease = fetch_netease(&clean_title, &clean_artist, duration_ms, proxy_url);
                    if !matches!(netease, LyricsData::NotFound) {
                        netease
                    } else {
                        lrclib
                    }
                }
            }
        }
    };

    if let Some(ref p) = cache_path {
        write_cache(p, &result);
    }
    result
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibTrack {
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    instrumental: bool,
    #[serde(default)]
    synced_lyrics: Option<String>,
    #[serde(default)]
    plain_lyrics: Option<String>,
}

fn pick_best_lrclib(tracks: Vec<LrclibTrack>, target_ms: u64) -> Option<LrclibTrack> {
    tracks.into_iter().max_by_key(|t| {
        let synced_score: i64 = if t
            .synced_lyrics
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            1000
        } else if t.instrumental {
            600
        } else if t
            .plain_lyrics
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            200
        } else {
            0
        };
        let dur_score: i64 = if target_ms > 0 {
            if let Some(d_secs) = t.duration {
                let diff_ms = ((d_secs * 1000.0) as i64).abs_diff(target_ms as i64);
                if diff_ms <= 3_000 {
                    300
                } else if diff_ms <= 8_000 {
                    150
                } else if diff_ms <= 20_000 {
                    0
                } else {
                    -200
                }
            } else {
                0
            }
        } else {
            0
        };
        synced_score + dur_score
    })
}

fn lrclib_to_data(track: LrclibTrack) -> LyricsData {
    if let Some(synced) = track.synced_lyrics.as_deref() {
        let lines = parse_lrc(synced);
        if !lines.is_empty() {
            return LyricsData::Synced {
                source: "LRCLIB".to_string(),
                lines,
            };
        }
    }
    if track.instrumental {
        return LyricsData::Instrumental {
            source: "LRCLIB".to_string(),
        };
    }
    if let Some(plain) = track.plain_lyrics.as_deref() {
        let lines: Vec<String> = plain
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if !lines.is_empty() {
            return LyricsData::Plain {
                source: "LRCLIB".to_string(),
                lines,
            };
        }
    }
    LyricsData::NotFound
}

fn fetch_lrclib(
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    proxy_url: Option<&str>,
) -> LyricsData {
    let agent = build_agent(proxy_url);

    // Try exact lookup first when artist and duration are available.
    if !artist.is_empty() && duration_ms > 0 {
        let dur_secs = (duration_ms as f64 / 1000.0).round() as u64;
        let mut url = format!(
            "https://lrclib.net/api/get?track_name={}&artist_name={}&duration={}",
            percent_encode(title),
            percent_encode(artist),
            dur_secs
        );
        if !album.trim().is_empty() {
            url.push_str("&album_name=");
            url.push_str(&percent_encode(album.trim()));
        }
        if let Ok(resp) = agent.get(&url).call() {
            if let Ok(body) = resp.into_string() {
                if let Ok(track) = serde_json::from_str::<LrclibTrack>(&body) {
                    let data = lrclib_to_data(track);
                    if !matches!(data, LyricsData::NotFound) {
                        return data;
                    }
                }
            }
        }
    }

    // Fallback to fuzzy search endpoint.
    let search_url = if !artist.is_empty() {
        format!(
            "https://lrclib.net/api/search?track_name={}&artist_name={}",
            percent_encode(title),
            percent_encode(artist)
        )
    } else {
        format!("https://lrclib.net/api/search?q={}", percent_encode(title))
    };

    let Ok(resp) = agent.get(&search_url).call() else {
        return LyricsData::NotFound;
    };
    let Ok(body) = resp.into_string() else {
        return LyricsData::NotFound;
    };
    let Ok(tracks) = serde_json::from_str::<Vec<LrclibTrack>>(&body) else {
        return LyricsData::NotFound;
    };
    match pick_best_lrclib(tracks, duration_ms) {
        Some(best) => lrclib_to_data(best),
        None => LyricsData::NotFound,
    }
}

#[derive(Deserialize)]
struct NeteaseSearchResp {
    result: Option<NeteaseSearchResult>,
}

#[derive(Deserialize)]
struct NeteaseSearchResult {
    songs: Option<Vec<NeteaseSong>>,
}

#[derive(Deserialize)]
struct NeteaseArtist {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct NeteaseSong {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    artists: Vec<NeteaseArtist>,
    #[serde(default)]
    duration: u64,
}

#[derive(Deserialize)]
struct NeteaseLyricResp {
    yrc: Option<NeteaseLyricBody>,
    lrc: Option<NeteaseLyricBody>,
    #[serde(default)]
    nolyric: bool,
}

#[derive(Deserialize)]
struct NeteaseLyricBody {
    lyric: Option<String>,
}

fn score_netease_candidate(
    song: &NeteaseSong,
    query_title: &str,
    query_artist: &str,
    duration_ms: u64,
) -> i64 {
    let mut score: i64 = 0;
    let qt = query_title.trim().to_ascii_lowercase();
    let sn = song.name.trim().to_ascii_lowercase();
    if !qt.is_empty() {
        let qt_core = qt.split(['(', '（', '[']).next().unwrap_or(&qt).trim();
        let sn_core = sn.split(['(', '（', '[']).next().unwrap_or(&sn).trim();
        if sn_core == qt_core {
            score += 600;
        } else if sn_core.contains(qt_core) || qt_core.contains(sn_core) {
            score += 300;
        } else {
            score -= 500;
        }
    }
    if duration_ms > 0 && song.duration > 0 {
        let diff = song.duration.abs_diff(duration_ms);
        score += if diff <= 2_000 {
            1_000
        } else if diff <= 4_000 {
            650
        } else if diff <= 10_000 {
            150
        } else if diff <= 20_000 {
            -250
        } else {
            -1_000
        };
    }

    let qa = query_artist.trim().to_ascii_lowercase();
    if !qa.is_empty() {
        let qa_primary = qa
            .split(&['&', ',', '/'][..])
            .next()
            .unwrap_or(&qa)
            .trim();
        let matched = song.artists.iter().any(|a| {
            let an = a.name.to_ascii_lowercase();
            an.contains(&qa) || (!qa_primary.is_empty() && an.contains(qa_primary))
        });
        if matched {
            score += 500;
        } else {
            score -= 250;
        }
    }

    for bad in [
        "live",
        "cover",
        "翻唱",
        "remix",
        "mashup",
        "串烧",
        "medley",
        "dj",
        "sped up",
        "slowed",
        "instrumental",
        "伴奏",
    ] {
        if sn.contains(bad) && !qt.contains(bad) {
            score -= 600;
        }
    }
    score
}

fn fetch_amll_ttml(ncm_id: u64, proxy_url: Option<&str>) -> Option<Vec<LyricLine>> {
    let url = format!(
        "https://raw.githubusercontent.com/amll-dev/amll-ttml-db/refs/heads/main/ncm-lyrics/{ncm_id}.ttml"
    );
    let agent = build_agent(proxy_url);
    let resp = agent.get(&url).timeout(Duration::from_secs(4)).call().ok()?;
    let body = resp.into_string().ok()?;
    let lines = parse_ttml(&body);
    if lines.iter().any(|l| !l.words.is_empty()) {
        Some(lines)
    } else {
        None
    }
}

fn parse_ttml_time_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let parts: Vec<&str> = s.split(':').collect();
    let (h, m, sec_str) = match parts.as_slice() {
        [sec] => (0.0_f64, 0.0_f64, *sec),
        [min, sec] => (0.0, min.parse::<f64>().ok()?, *sec),
        [hr, min, sec] => (hr.parse::<f64>().ok()?, min.parse::<f64>().ok()?, *sec),
        _ => return None,
    };
    let sec = sec_str.trim_end_matches('s').parse::<f64>().ok()?;
    Some(((h * 3600.0 + m * 60.0 + sec) * 1000.0).round() as u64)
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
}

fn extract_xml_attr(attrs: &str, name: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let needle = format!("{name}={quote}");
        if let Some(start) = attrs.find(&needle).map(|i| i + needle.len()) {
            if let Some(end) = attrs[start..].find(quote).map(|i| start + i) {
                return Some(attrs[start..end].to_string());
            }
        }
    }
    None
}

fn strip_xml_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    unescape_xml(&out)
}

/// Parses Apple Music / LrcApi / BetterLyrics / AMLL TTML `<p begin="..." end="...">`
/// (both syllable `<span begin="..." end="...">` and plain line-synced `<p>`)
/// while cleanly tracking nested `<span>` depth to ignore `x-bg` / `x-translation` / `x-roman`.
pub fn parse_ttml(raw: &str) -> Vec<LyricLine> {
    enum SpanFrame {
        Skip,
        Vocal { start_ms: u64, end_ms: u64, text: String },
    }

    let body = raw.find("<body").map(|i| &raw[i..]).unwrap_or(raw);
    let mut lines = Vec::new();
    let mut cursor = body;

    while let Some(p_idx) = cursor.find("<p ") {
        let after_p = &cursor[p_idx + 3..];
        let Some(p_tag_end) = after_p.find('>') else {
            break;
        };
        let p_attrs = &after_p[..p_tag_end];
        let after_open = &after_p[p_tag_end + 1..];
        let Some(p_close) = after_open.find("</p>") else {
            break;
        };
        let inner = &after_open[..p_close];
        cursor = &after_open[p_close + 4..];

        let Some(line_start) = extract_xml_attr(p_attrs, "begin").and_then(|v| parse_ttml_time_ms(&v)) else {
            continue;
        };
        let line_end = extract_xml_attr(p_attrs, "end").and_then(|v| parse_ttml_time_ms(&v));

        let mut words: Vec<LyricWord> = Vec::new();
        let mut full_text = String::new();
        let mut stack: Vec<SpanFrame> = Vec::new();
        let mut sc = inner;

        let handle_text = |chunk: &str,
                           stack: &mut [SpanFrame],
                           words: &mut Vec<LyricWord>,
                           full_text: &mut String| {
            if chunk.is_empty() {
                return;
            }
            if stack.iter().any(|f| matches!(f, SpanFrame::Skip)) {
                return;
            }
            let decoded = unescape_xml(chunk);
            if let Some(SpanFrame::Vocal { text, .. }) = stack.last_mut() {
                text.push_str(&decoded);
            } else if decoded.trim().is_empty() && !words.is_empty() {
                if let Some(last) = words.last_mut() {
                    if !last.text.ends_with(' ') {
                        last.text.push(' ');
                        full_text.push(' ');
                    }
                }
            }
        };

        while !sc.is_empty() {
            let next_open = sc.find("<span");
            let next_close = sc.find("</span>");
            match (next_open, next_close) {
                (Some(oi), Some(ci)) if oi < ci => {
                    handle_text(&sc[..oi], &mut stack, &mut words, &mut full_text);
                    let after_span = &sc[oi + 5..];
                    let Some(tag_end) = after_span.find('>') else {
                        break;
                    };
                    let raw_attrs = &after_span[..tag_end];
                    let self_closing = raw_attrs.trim_end().ends_with('/');
                    let attrs = raw_attrs.trim_end().trim_end_matches('/');
                    sc = &after_span[tag_end + 1..];
                    if self_closing {
                        continue;
                    }
                    let role = extract_xml_attr(attrs, "ttm:role");
                    let skipping = stack.iter().any(|f| matches!(f, SpanFrame::Skip))
                        || matches!(role.as_deref(), Some("x-translation" | "x-roman" | "x-bg"));
                    if skipping {
                        stack.push(SpanFrame::Skip);
                    } else {
                        let w_start = extract_xml_attr(attrs, "begin")
                            .and_then(|v| parse_ttml_time_ms(&v))
                            .unwrap_or(line_start);
                        let w_end = extract_xml_attr(attrs, "end")
                            .and_then(|v| parse_ttml_time_ms(&v))
                            .unwrap_or(w_start + 180);
                        stack.push(SpanFrame::Vocal {
                            start_ms: w_start,
                            end_ms: w_end,
                            text: String::new(),
                        });
                    }
                }
                (_, Some(ci)) => {
                    handle_text(&sc[..ci], &mut stack, &mut words, &mut full_text);
                    sc = &sc[ci + 7..];
                    if let Some(SpanFrame::Vocal {
                        start_ms,
                        end_ms,
                        text,
                    }) = stack.pop()
                    {
                        if !text.is_empty() {
                            full_text.push_str(&text);
                            words.push(LyricWord {
                                start_ms,
                                duration_ms: end_ms.saturating_sub(start_ms).max(60),
                                text,
                            });
                        }
                    }
                }
                (Some(oi), None) => {
                    handle_text(&sc[..oi], &mut stack, &mut words, &mut full_text);
                    break;
                }
                (None, None) => {
                    handle_text(sc, &mut stack, &mut words, &mut full_text);
                    break;
                }
            }
        }

        let trimmed = full_text.trim().to_string();
        if !trimmed.is_empty() && !words.is_empty() {
            lines.push(LyricLine {
                time_ms: line_start,
                end_ms: line_end,
                text: trimmed,
                words,
            });
        } else {
            // Line-synced TTML fallback when `<p>` has no timed vocal `<span>` children.
            let plain = strip_xml_tags(inner).trim().to_string();
            if !plain.is_empty() {
                lines.push(LyricLine {
                    time_ms: line_start,
                    end_ms: line_end,
                    text: plain,
                    words: Vec::new(),
                });
            }
        }
    }

    lines.sort_by_key(|l| l.time_ms);
    lines
}

fn fetch_netease(
    title: &str,
    artist: &str,
    duration_ms: u64,
    proxy_url: Option<&str>,
) -> LyricsData {
    // Direct connection for domestic endpoint to avoid unnecessary proxy hops.
    let agent = build_agent(None);
    let query = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{title} {artist}")
    };
    let search_url = format!(
        "https://music.163.com/api/search/get/web?s={}&type=1&offset=0&limit=8",
        percent_encode(&query)
    );
    let Ok(resp) = agent
        .get(&search_url)
        .set("Referer", "https://music.163.com/")
        .call()
    else {
        return LyricsData::NotFound;
    };
    let Ok(body) = resp.into_string() else {
        return LyricsData::NotFound;
    };
    let Ok(parsed) = serde_json::from_str::<NeteaseSearchResp>(&body) else {
        return LyricsData::NotFound;
    };
    let Some(songs) = parsed.result.and_then(|r| r.songs) else {
        return LyricsData::NotFound;
    };
    let best = songs
        .into_iter()
        .map(|s| {
            let sc = score_netease_candidate(&s, title, artist, duration_ms);
            (sc, s)
        })
        .filter(|(sc, _)| *sc >= 200)
        .max_by_key(|(sc, _)| *sc)
        .map(|(_, s)| s);
    let Some(song) = best else {
        return LyricsData::NotFound;
    };

    // 1. Prefer Apple Music-aligned AMLL TTML syllable lyrics (zero login, direct GitHub raw).
    if let Some(ttml_lines) = fetch_amll_ttml(song.id, proxy_url) {
        return LyricsData::Synced {
            source: "AMLL·逐字".to_string(),
            lines: ttml_lines,
        };
    }

    // 2. Next try NetEase v1 lyric API for true `yrc` word-by-word timestamps.
    let lyric_url = format!(
        "https://music.163.com/api/song/lyric/v1?id={}&lv=-1&tv=-1&rv=-1&kv=-1&yv=-1&ytv=-1&yrv=-1",
        song.id
    );
    let Ok(lresp) = agent
        .get(&lyric_url)
        .set("Referer", "https://music.163.com/")
        .call()
    else {
        return LyricsData::NotFound;
    };
    let Ok(lbody) = lresp.into_string() else {
        return LyricsData::NotFound;
    };
    let Ok(lparsed) = serde_json::from_str::<NeteaseLyricResp>(&lbody) else {
        return LyricsData::NotFound;
    };
    if lparsed.nolyric {
        return LyricsData::Instrumental {
            source: "网易云".to_string(),
        };
    }
    if let Some(raw_yrc) = lparsed.yrc.and_then(|y| y.lyric) {
        let yrc_lines = parse_yrc(&raw_yrc);
        if !yrc_lines.is_empty() {
            return LyricsData::Synced {
                source: "网易云·逐字".to_string(),
                lines: yrc_lines,
            };
        }
    }
    let Some(raw_lrc) = lparsed.lrc.and_then(|l| l.lyric) else {
        return LyricsData::NotFound;
    };
    let lines = parse_lrc(&raw_lrc);
    if !lines.is_empty() {
        LyricsData::Synced {
            source: "网易云".to_string(),
            lines,
        }
    } else {
        let plain: Vec<String> = raw_lrc
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('['))
            .map(ToOwned::to_owned)
            .collect();
        if !plain.is_empty() {
            LyricsData::Plain {
                source: "网易云".to_string(),
                lines: plain,
            }
        } else {
            LyricsData::NotFound
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lrc_with_3digit_ms_and_cjk() {
        let raw = "\
[ti:测试曲目]\r\n\
[ar:歌手]\r\n\
[00:05.120]第一句歌词\r\n\
[00:12.50]第二句歌词\r\n\
[00:20.00]\r\n\
[01:02.345]第三句歌词\r\n";
        let lines = parse_lrc(raw);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].time_ms, 5_120);
        assert_eq!(lines[0].text, "第一句歌词");
        assert_eq!(lines[1].time_ms, 12_500);
        assert_eq!(lines[2].time_ms, 62_340);
        assert_eq!(lines[2].text, "第三句歌词");

        let data = LyricsData::Synced {
            source: "test".to_string(),
            lines,
        };
        assert_eq!(data.active_index(1_000), None);
        assert_eq!(data.active_index(5_120), Some(0));
        assert_eq!(data.active_line_text(15_000), Some("第二句歌词"));
        assert_eq!(data.active_line_text(90_000), Some("第三句歌词"));
        let (idx, p) = data.active_line_window(8_810, 90_000).unwrap();
        assert_eq!(idx, 0);
        assert!((p - 0.5).abs() < 0.01);
        let (last_idx, last_p) = data.active_line_window(71_340, 90_000).unwrap();
        assert_eq!(last_idx, 2);
        assert!((last_p - 0.5).abs() < 0.01);
    }

    #[test]
    fn sanitizes_cache_filename_and_formats_mmss() {
        let name = cache_filename("A/B:C*?", "Artist\\Name", 215_400);
        assert!(name.ends_with(".json"));
        assert!(!name.contains('/'));
        assert!(!name.contains('\\'));
        assert!(!name.contains(':'));
        assert!(!name.contains('*'));
        assert!(!name.contains('?'));
        assert_eq!(format_mmss(0), "00:00");
        assert_eq!(format_mmss(65_900), "01:05");
        assert_eq!(format_mmss(3_600_000), "60:00");
    }

    #[test]
    fn rejects_transient_placeholder_titles() {
        assert!(is_placeholder_title("正在连接"));
        assert!(is_placeholder_title(" 加载中 "));
        assert!(is_placeholder_title("Connecting..."));
        assert!(is_placeholder_title("loading"));
        assert!(!is_placeholder_title("Palette"));
        assert!(matches!(
            fetch_lyrics("正在连接", "", "", 0, None, None),
            LyricsData::NotFound
        ));
    }

    #[test]
    fn cleans_browser_suffixes_and_prefers_synced_lrclib() {
        assert_eq!(
            clean_title_noise("晴天 - YouTube Music"),
            "晴天"
        );
        let picked = pick_best_lrclib(
            vec![
                LrclibTrack {
                    duration: Some(200.0),
                    instrumental: false,
                    synced_lyrics: None,
                    plain_lyrics: Some("plain".to_string()),
                },
                LrclibTrack {
                    duration: Some(211.0),
                    instrumental: false,
                    synced_lyrics: Some("[00:01.00]hi".to_string()),
                    plain_lyrics: None,
                },
            ],
            210_000,
        )
        .unwrap();
        assert!(picked.synced_lyrics.is_some());
    }

    #[test]
    fn parses_netease_yrc_and_computes_per_word_glow() {
        let raw = r#"{"t":0,"c":[{"tx":"作词: "},{"tx":"测试"}]}
[10000,1500](10000,300,0)你(10300,300,0)好(10600,400,0)世(11000,500,0)界
[12000,1200](12000,400,0)Hello (12400,800,0)world"#;
        let lines = parse_yrc(raw);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "你好世界");
        assert_eq!(lines[0].words.len(), 4);
        assert_eq!(lines[0].end_ms, Some(11_500));
        assert_eq!(lines[1].text, "Hello world");
        assert_eq!(lines[1].words.len(), 2);

        // At 10450 ms, word 1 ("好") is near the peak of its raised-cosine wave while word 3 ("界") is unlit.
        let tokens = lines[0].glow_tokens(10_450, 12_000);
        assert_eq!(tokens.len(), 4);
        assert!(tokens[0].lit >= 0.99);
        assert!(tokens[1].focus >= 0.90);
        assert!(tokens[3].focus < 0.15);

        // Short phrase inside a long 10s instrumental gap finishes in natural singing time, not 10s.
        let short_gap = LyricLine {
            time_ms: 0,
            end_ms: None,
            text: "晚风停靠".to_string(),
            words: Vec::new(),
        };
        let end_toks = short_gap.glow_tokens(3_000, 10_000);
        assert!(end_toks.last().expect("last").lit >= 0.95);

        // Fallback LRC distribution splits CJK individually and keeps English words intact.
        let fallback = LyricLine {
            time_ms: 0,
            end_ms: None,
            text: "晚风Hi你".to_string(),
            words: Vec::new(),
        };
        let ftoks = fallback.glow_tokens(1_200, 3_000);
        assert_eq!(ftoks.len(), 4);
        assert_eq!(ftoks[0].text, "晚");
        assert_eq!(ftoks[2].text, "Hi");
    }

    #[test]
    fn splits_apple_music_artist_and_album() {
        let (a1, al1) = split_artist_album("IU — Palette", "");
        assert_eq!(a1, "IU");
        assert_eq!(al1, "Palette");
        let (a2, al2) = split_artist_album("9Lana & AKUGETSU — Single", "MONOLOG - Single");
        assert_eq!(a2, "9Lana & AKUGETSU");
        assert_eq!(al2, "MONOLOG");
    }

    #[test]
    fn parses_amll_ttml_word_timings() {
        let sample = r#"<tt><body dur="00:02.000"><div><p begin="00:00.542" end="00:01.491"><span begin="00:00.542" end="00:00.943">Hello</span> <span begin="00:00.943" end="00:01.491">world &amp; sky</span><span ttm:role="x-translation" begin="00:00.542" end="00:01.491">ignored</span></p><p begin="00:02.000" end="00:03.500" itunes:key="L2"><span begin="00:02.000" end="00:02.500">목소</span><span begin="00:02.500" end="00:03.000">리</span><span ttm:role="x-bg"><span begin="00:02.600" end="00:03.200">(echo)</span></span> <span begin="00:03.000" end="00:03.500">야</span></p><p begin="00:05.000" end="00:07.000">Plain &amp; simple</p></div></body></tt>"#;
        let lines = parse_ttml(sample);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].time_ms, 542);
        assert_eq!(lines[0].end_ms, Some(1_491));
        assert_eq!(lines[0].words.len(), 2);
        assert_eq!(lines[0].text, "Hello world & sky");
        assert_eq!(lines[0].words[0].text, "Hello ");
        assert_eq!(lines[0].words[1].text, "world & sky");

        // Adjacent syllables stay joined; nested x-bg spans are skipped completely.
        assert_eq!(lines[1].words.len(), 3);
        assert_eq!(lines[1].words[0].text, "목소");
        assert_eq!(lines[1].words[1].text, "리 ");
        assert_eq!(lines[1].words[2].text, "야");
        assert_eq!(lines[1].text, "목소리 야");
        assert!(!lines[1].text.contains("echo"));

        // Plain `<p>` line-synced fallback.
        assert_eq!(lines[2].time_ms, 5_000);
        assert_eq!(lines[2].end_ms, Some(7_000));
        assert!(lines[2].words.is_empty());
        assert_eq!(lines[2].text, "Plain & simple");
    }

    #[test]
    fn parses_lrcapi_and_lyricsplus_and_filters_krc_splash() {
        let lrcapi_json = r#"[
            {"title":"Ending Scene (Live)","artist":"IU","album":"Live","duration":249.2,"lrc_ttml":"<tt><body><p begin=\"1.0\" end=\"2.0\"><span begin=\"1.0\" end=\"2.0\">live</span></p></body></tt>","score":95.0},
            {"title":"Ending Scene","artist":"IU","album":"Palette","duration":249.242,"lrc_ttml":"<tt><body><p begin=\"16.524\" end=\"19.948\"><span begin=\"16.524\" end=\"17.367\">안녕</span> <span begin=\"17.367\" end=\"19.948\">오랜만이야</span></p></body></tt>","score":84.4}
        ]"#;
        let (word_hit, fallback) =
            parse_lrcapi_response(lrcapi_json, "Ending Scene", "IU", "Palette", 249_000);
        assert!(fallback.is_none());
        match word_hit.expect("word hit") {
            LyricsData::Synced { source, lines } => {
                assert_eq!(source, "Apple·逐字");
                assert_eq!(lines.len(), 1);
                assert_eq!(lines[0].time_ms, 16_524);
                assert_eq!(lines[0].text, "안녕 오랜만이야");
            }
            _ => panic!("expected synced"),
        }

        let missing_dur_json = r#"[{"title":"Track","artist":"Artist","lrc":"[00:02.00]Line one"}]"#;
        let (word_none, line_fb) =
            parse_lrcapi_response(missing_dur_json, "Track", "Artist", "", 0);
        assert!(word_none.is_none());
        assert!(matches!(line_fb, Some(LyricsData::Synced { source, .. }) if source == "LrcApi"));

        let lp_json = r#"{"metadata":{"source":"Apple"},"lyrics":[{"time":16524,"duration":3424,"text":"안녕 오랜만이야","syllabus":[{"time":16524,"duration":843,"text":"안녕 "},{"time":17367,"duration":2581,"text":"오랜만이야"}]}]}"#;
        match parse_lyricsplus_response(lp_json) {
            LyricsData::Synced { source, lines } => {
                assert_eq!(source, "Apple·逐字");
                assert_eq!(lines.len(), 1);
                assert_eq!(lines[0].end_ms, Some(19_948));
                assert_eq!(lines[0].words.len(), 2);
            }
            _ => panic!("expected synced"),
        }

        let krc_splash = "\
[0,4220]<0,600,0>이런 <600,600,0>엔딩 <1200,600,0>- <1800,600,0>아이유\r\n\
[16919,2917]<0,662,0>안녕 <662,2255,0>오랜만이야\r\n";
        let kl = parse_krc(krc_splash);
        assert_eq!(kl.len(), 1);
        assert_eq!(kl[0].text, "안녕 오랜만이야");
    }

    #[test]
    fn handles_intro_interlude_and_sweep_byte_offsets() {
        let data = LyricsData::Synced {
            source: "Apple·逐字".to_string(),
            lines: vec![
                LyricLine {
                    time_ms: 10_000,
                    end_ms: Some(12_000),
                    text: "안녕 세계".to_string(),
                    words: vec![
                        LyricWord {
                            start_ms: 10_000,
                            duration_ms: 1_000,
                            text: "안녕 ".to_string(),
                        },
                        LyricWord {
                            start_ms: 11_000,
                            duration_ms: 1_000,
                            text: "세계".to_string(),
                        },
                    ],
                },
                LyricLine {
                    time_ms: 20_000,
                    end_ms: Some(22_000),
                    text: "다시".to_string(),
                    words: Vec::new(),
                },
            ],
        };
        assert_eq!(data.active_line_if_singing(5_000, 30_000), None);
        assert_eq!(data.active_line_if_singing(10_500, 30_000), Some(0));
        // Short tail after end_ms still keeps line visible.
        assert_eq!(data.active_line_if_singing(12_800, 30_000), Some(0));
        // Long instrumental interlude (>= 2.5s before next line, > 1.2s after end_ms).
        assert_eq!(data.active_line_if_singing(14_000, 30_000), None);
        // Back near next line.
        assert_eq!(data.active_line_if_singing(20_100, 30_000), Some(1));

        let LyricsData::Synced { lines, .. } = &data else {
            unreachable!();
        };
        let aligned = lines[0].aligned_text();
        assert_eq!(aligned, "안녕 세계");
        let (b0, b1, f0, c0) = lines[0].sweep_byte_pos(10_500, 20_000);
        assert!(aligned.is_char_boundary(b0) && aligned.is_char_boundary(b1));
        assert_eq!(&aligned[b0..b1], "안녕 ");
        assert!((f0 - 0.5).abs() < 0.01);
        assert_eq!(c0, 1.0);
        let (nb0, nb1, nf1, _) = lines[0].sweep_byte_pos(11_250, 20_000);
        assert!(aligned.is_char_boundary(nb0) && aligned.is_char_boundary(nb1));
        assert_eq!(&aligned[nb0..nb1], "세계");
        assert!((nf1 - 0.25).abs() < 0.01);
        assert!(nb0 >= b1);
    }

    #[test]
    fn decodes_and_parses_kugou_krc_and_filters_credits() {
        use flate2::{write::ZlibEncoder, Compression};
        use std::io::Write;

        let sample = "\
[ti:Santa Tell Me]\r\n\
[ar:Ariana Grande]\r\n\
[1000,1200]<0,400,0>作词：<400,800,0>Tester\r\n\
[10963,4088]<0,632,0>Santa <632,368,0>tell <1000,296,0>me\r\n";

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(sample.as_bytes()).unwrap();
        let compressed = enc.finish().unwrap();

        let mut payload = Vec::with_capacity(4 + compressed.len());
        payload.extend_from_slice(b"krc1");
        for (i, b) in compressed.into_iter().enumerate() {
            payload.push(b ^ KRC_XOR_KEY[i & 15]);
        }
        let b64 = BASE64_STD.encode(payload);

        let decoded = decode_krc_content(&b64).expect("decode krc");
        let lines = parse_krc(&decoded);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].time_ms, 10_963);
        assert_eq!(lines[0].end_ms, Some(15_051));
        assert_eq!(lines[0].text, "Santa tell me");
        assert_eq!(lines[0].words.len(), 3);
        assert_eq!(lines[0].words[0].start_ms, 10_963);
        assert_eq!(lines[0].words[0].duration_ms, 632);
        assert_eq!(lines[0].words[1].start_ms, 11_595);
        assert_eq!(lines[0].words[2].start_ms, 11_963);
    }
}
