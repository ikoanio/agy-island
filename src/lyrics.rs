//! Synced lyrics fetching (LRCLIB + NetEase read-only fallback), LRC parsing
//! via the `lrc` crate, and local disk caching under `%LOCALAPPDATA%\agy-island\cache\lyrics`.

use crate::config;
use lrc::Lyrics as ParsedLrc;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::PathBuf,
    time::Duration,
};

const USER_AGENT: &str = "agy-island/0.1.0 (https://github.com/ikoanio/agy-island)";
const HTTP_TIMEOUT: Duration = Duration::from_secs(8);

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
    /// Returns per-character / per-word illumination levels at `position_ms`.
    /// Uses exact `yrc` word timestamps when available, otherwise falls back to
    /// weighted per-character / per-word timing across the line window.
    pub fn glow_tokens(&self, position_ms: u64, line_end_ms: u64) -> Vec<GlowToken> {
        let span_end = self
            .end_ms
            .filter(|&e| e > self.time_ms)
            .unwrap_or(line_end_ms);
        let fallback_span = span_end.saturating_sub(self.time_ms).clamp(1_200, 18_000);
        let fallback_owned;
        let words: &[LyricWord] = if !self.words.is_empty() {
            &self.words
        } else {
            fallback_owned = distribute_fallback_words(&self.text, self.time_ms, fallback_span);
            &fallback_owned
        };
        if words.is_empty() {
            return Vec::new();
        }

        let mut out = Vec::with_capacity(words.len());
        let now = position_ms as f32;
        let pre_ramp = 140.0_f32;
        for w in words {
            let dur = w.duration_ms.max(120) as f32;
            let start = w.start_ms as f32;
            let end = start + dur;
            let lit = ((now - (start - pre_ramp)) / (dur + pre_ramp)).clamp(0.0, 1.0);
            let focus = if now < start - pre_ramp || now > end + 260.0 {
                0.0
            } else if now <= start {
                ((now - (start - pre_ramp)) / pre_ramp).clamp(0.0, 1.0)
            } else if now <= end {
                1.0
            } else {
                (1.0 - (now - end) / 260.0).clamp(0.0, 1.0)
            };
            out.push(GlowToken {
                text: w.text.clone(),
                lit,
                focus,
            });
        }
        out
    }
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
        format!("yrc2_{hash:016x}.json")
    } else {
        format!("{slug}_yrc2_{hash:016x}.json")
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
/// Order:
/// 1. Local cache (`%LOCALAPPDATA%\agy-island\cache\lyrics\*_yrc2_*.json`)
/// 2. NetEase `yrc` (`yv=1`) — if true word-by-word timing exists, return immediately.
/// 3. Fallback to normal synced LRC (for non-CJK prefer LRCLIB if richer; otherwise NetEase LRC),
///    where UI smoothly subdivides lines by weighted characters/words.
pub fn fetch_lyrics(
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    proxy_url: Option<&str>,
) -> LyricsData {
    let clean_title = clean_title_noise(title);
    let clean_artist = artist.trim();
    if clean_title.is_empty() {
        return LyricsData::NotFound;
    }

    let cache_path =
        lyrics_cache_dir().map(|dir| dir.join(cache_filename(&clean_title, clean_artist, duration_ms)));
    if let Some(ref p) = cache_path {
        if let Some(hit) = read_cache(p) {
            return hit;
        }
    }

    let netease = fetch_netease(&clean_title, clean_artist, duration_ms);
    let result = if netease.has_word_timing()
        || matches!(netease, LyricsData::Instrumental { .. })
    {
        netease
    } else if contains_cjk(&clean_title) || contains_cjk(clean_artist) {
        if matches!(netease, LyricsData::Synced { .. }) {
            netease
        } else {
            let lrclib = fetch_lrclib(&clean_title, clean_artist, album, duration_ms, proxy_url);
            if !matches!(lrclib, LyricsData::NotFound) {
                lrclib
            } else {
                netease
            }
        }
    } else {
        let lrclib = fetch_lrclib(&clean_title, clean_artist, album, duration_ms, proxy_url);
        if matches!(lrclib, LyricsData::Synced { .. } | LyricsData::Instrumental { .. }) {
            lrclib
        } else if !matches!(netease, LyricsData::NotFound) {
            netease
        } else {
            lrclib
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
struct NeteaseSong {
    id: u64,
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

fn fetch_netease(title: &str, artist: &str, duration_ms: u64) -> LyricsData {
    // Direct connection for domestic endpoint to avoid unnecessary proxy hops.
    let agent = build_agent(None);
    let query = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{title} {artist}")
    };
    let search_url = format!(
        "https://music.163.com/api/search/get/web?s={}&type=1&offset=0&limit=5",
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
    let best = if duration_ms > 0 {
        songs
            .into_iter()
            .min_by_key(|s| s.duration.abs_diff(duration_ms))
    } else {
        songs.into_iter().next()
    };
    let Some(song) = best else {
        return LyricsData::NotFound;
    };

    let lyric_url = format!(
        "https://music.163.com/api/song/lyric?id={}&lv=1&tv=-1&yv=1",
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
    // Prefer true word-by-word `yrc` lyrics when available.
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

        // At 10450 ms, word 1 ("好") is at peak focus while word 3 ("界") is unlit.
        let tokens = lines[0].glow_tokens(10_450, 12_000);
        assert_eq!(tokens.len(), 4);
        assert!(tokens[0].lit >= 0.99);
        assert!(tokens[1].focus >= 0.99);
        assert!(tokens[3].lit <= 0.01);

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
}
