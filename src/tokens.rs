//! Incremental `transcript.jsonl` token usage scanner for Windows CLI and WSL CLI.
//! Scans `PLANNER_RESPONSE` entries, converts UTC timestamps to local dates,
//! deduplicates by `step_index` within each session file, and caches per-file
//! `(len, mtime)` metadata so subsequent refreshes only re-read modified files.

use crate::config::{AppConfig, TokenAccount, TokenMetric};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Weekday};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub const HEAT_WEEKS: usize = 12;
pub const HEAT_DAYS: usize = 7;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenDay {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
}

impl TokenDay {
    pub fn effective(self) -> u64 {
        self.input.saturating_add(self.output)
    }

    pub fn with_cache(self) -> u64 {
        self.effective().saturating_add(self.cache_read)
    }

    pub fn value(self, metric: TokenMetric) -> u64 {
        match metric {
            TokenMetric::Effective => self.effective(),
            TokenMetric::Cache => self.with_cache(),
        }
    }

    pub fn add_assign(&mut self, other: TokenDay) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
    }
}

#[derive(Debug, Clone, Default)]
pub struct TokenHistory {
    pub win: BTreeMap<NaiveDate, TokenDay>,
    pub wsl: BTreeMap<NaiveDate, TokenDay>,
    #[allow(dead_code)]
    pub scanned_at: Option<i64>,
}

impl TokenHistory {
    pub fn day_for(&self, account: TokenAccount, date: NaiveDate) -> Option<TokenDay> {
        let mut total = TokenDay::default();
        let mut found = false;
        if matches!(account, TokenAccount::All | TokenAccount::Win) {
            if let Some(d) = self.win.get(&date) {
                total.add_assign(*d);
                found = true;
            }
        }
        if matches!(account, TokenAccount::All | TokenAccount::Wsl) {
            if let Some(d) = self.wsl.get(&date) {
                total.add_assign(*d);
                found = true;
            }
        }
        found.then_some(total)
    }
}

#[derive(Debug, Clone)]
pub struct HeatCell {
    pub date: NaiveDate,
    #[allow(dead_code)]
    pub day: TokenDay,
    pub level: u8,
}

#[derive(Debug, Clone)]
pub struct TokenStats {
    pub today_val: u64,
    pub week_val: u64,
    pub total_effective: u64,
    pub total_cache_read: u64,
    pub total_with_cache: u64,
    pub active_days: usize,
    pub has_any_data: bool,
    pub months: Vec<(usize, u32)>,
    pub grid: [[Option<HeatCell>; HEAT_DAYS]; HEAT_WEEKS],
}

impl TokenStats {
    pub fn total_for(&self, metric: TokenMetric) -> u64 {
        match metric {
            TokenMetric::Effective => self.total_effective,
            TokenMetric::Cache => self.total_with_cache,
        }
    }
}

#[derive(Debug, Clone)]
struct CachedFile {
    len: u64,
    mtime: Option<SystemTime>,
    days: BTreeMap<NaiveDate, TokenDay>,
}

#[derive(Debug, Default)]
pub struct TokenScanner {
    win_cache: HashMap<PathBuf, CachedFile>,
    wsl_cache: HashMap<PathBuf, CachedFile>,
    cached_wsl_distro: Option<String>,
    wsl_distro_checked: bool,
    last_wsl_days: BTreeMap<NaiveDate, TokenDay>,
}

impl TokenScanner {
    pub fn scan(&mut self, cfg: &AppConfig) -> TokenHistory {
        let win = if let Some(dir) = win_brain_dir() {
            scan_brain_dir(&dir, &mut self.win_cache)
        } else {
            BTreeMap::new()
        };

        let wsl_dir = self.resolve_wsl_brain_dir(cfg);
        let wsl = if let Some(dir) = wsl_dir {
            if dir.is_dir() {
                let scanned = scan_brain_dir(&dir, &mut self.wsl_cache);
                self.last_wsl_days = scanned.clone();
                scanned
            } else {
                self.last_wsl_days.clone()
            }
        } else {
            self.last_wsl_days.clone()
        };

        TokenHistory {
            win,
            wsl,
            scanned_at: Some(Local::now().timestamp()),
        }
    }

    fn resolve_wsl_brain_dir(&mut self, cfg: &AppConfig) -> Option<PathBuf> {
        let distro = if let Some(d) = cfg.wsl_distro.as_deref() {
            let trimmed = d.trim();
            if !trimmed.is_empty() {
                Some(trimmed.to_string())
            } else {
                None
            }
        } else {
            if !self.wsl_distro_checked {
                self.wsl_distro_checked = true;
                self.cached_wsl_distro = detect_default_wsl_distro();
            }
            self.cached_wsl_distro.clone()
        }?;

        let home_rel = infer_wsl_home_rel(&cfg.wsl_agy_path)?;
        let base_rel = format!(
            "{}\\.gemini\\antigravity-cli\\brain",
            home_rel.trim_matches(['/', '\\']).replace('/', "\\")
        );

        let localhost = PathBuf::from(format!(r"\\wsl.localhost\{distro}\{base_rel}"));
        if localhost.is_dir() {
            return Some(localhost);
        }
        let legacy = PathBuf::from(format!(r"\\wsl$\{distro}\{base_rel}"));
        if legacy.is_dir() {
            return Some(legacy);
        }
        Some(localhost)
    }
}

fn win_brain_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|home| {
        home.join(".gemini")
            .join("antigravity-cli")
            .join("brain")
    })
}

fn infer_wsl_home_rel(wsl_agy_path: &str) -> Option<String> {
    let parts: Vec<&str> = wsl_agy_path
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() >= 2 && parts[0] == "home" {
        Some(format!("home\\{}", parts[1]))
    } else if parts.first() == Some(&"root") {
        Some("root".to_string())
    } else {
        None
    }
}

fn detect_default_wsl_distro() -> Option<String> {
    let mut cmd = std::process::Command::new("wsl.exe");
    cmd.args(["-l", "-q"]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    // `wsl.exe -l -q` prints UTF-16LE on Windows.
    let bytes = &output.stdout;
    let text = if bytes.len() >= 2 && bytes.len() % 2 == 0 && bytes.contains(&0) {
        let u16s: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    text.lines()
        .map(|l| l.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}' || c == '\0'))
        .find(|l| !l.is_empty())
        .map(ToString::to_string)
}

fn scan_brain_dir(
    brain_dir: &Path,
    cache: &mut HashMap<PathBuf, CachedFile>,
) -> BTreeMap<NaiveDate, TokenDay> {
    let mut seen_paths = HashSet::new();
    let Ok(entries) = fs::read_dir(brain_dir) else {
        return BTreeMap::new();
    };

    for entry in entries.flatten() {
        let path = entry
            .path()
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        let mtime = meta.modified().ok();
        seen_paths.insert(path.clone());

        let up_to_date = cache
            .get(&path)
            .is_some_and(|c| c.len == len && c.mtime == mtime);
        if up_to_date {
            continue;
        }

        if let Ok(days) = parse_transcript_file(&path) {
            cache.insert(path, CachedFile { len, mtime, days });
        }
    }

    cache.retain(|p, _| seen_paths.contains(p));

    let mut totals: BTreeMap<NaiveDate, TokenDay> = BTreeMap::new();
    for file in cache.values() {
        for (date, day) in &file.days {
            totals.entry(*date).or_default().add_assign(*day);
        }
    }
    totals
}

#[derive(Deserialize)]
struct TranscriptLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    step_index: Option<i64>,
    created_at: Option<String>,
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_tokens: u64,
}

fn parse_transcript_file(path: &Path) -> Result<BTreeMap<NaiveDate, TokenDay>, std::io::Error> {
    let file = fs::File::open(path)?;
    let reader = BufReader::new(file);
    parse_transcript_reader(reader)
}

fn parse_transcript_reader<R: BufRead>(mut reader: R) -> Result<BTreeMap<NaiveDate, TokenDay>, std::io::Error> {
    let mut by_step: HashMap<i64, (NaiveDate, TokenDay)> = HashMap::new();
    let mut unindexed: Vec<(NaiveDate, TokenDay)> = Vec::new();
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        if !line.contains("PLANNER_RESPONSE") {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<TranscriptLine>(&line) else {
            continue;
        };
        if parsed.kind.as_deref() != Some("PLANNER_RESPONSE") {
            continue;
        }
        let Some(created_at) = parsed.created_at.as_deref() else {
            continue;
        };
        let Ok(dt) = DateTime::parse_from_rfc3339(created_at) else {
            continue;
        };
        let date = dt.with_timezone(&Local).date_naive();
        let day = TokenDay {
            input: parsed.input_tokens,
            output: parsed.output_tokens,
            cache_read: parsed.cache_read_tokens,
        };
        if let Some(idx) = parsed.step_index {
            by_step.insert(idx, (date, day));
        } else {
            unindexed.push((date, day));
        }
    }

    let mut days: BTreeMap<NaiveDate, TokenDay> = BTreeMap::new();
    for (date, day) in by_step.into_values().chain(unindexed) {
        days.entry(date).or_default().add_assign(day);
    }
    Ok(days)
}

pub fn window_start(today: NaiveDate) -> NaiveDate {
    let days_from_mon = today.weekday().num_days_from_monday() as i64;
    let this_mon = today - Duration::days(days_from_mon);
    this_mon - Duration::weeks((HEAT_WEEKS - 1) as i64)
}

pub fn month_labels(start: NaiveDate, today: NaiveDate) -> Vec<(usize, u32)> {
    let mut labels: Vec<(usize, u32)> = Vec::new();
    for col in 0..HEAT_WEEKS {
        let col_start = start + Duration::weeks(col as i64);
        for row in 0..HEAT_DAYS {
            let d = col_start + Duration::days(row as i64);
            if d > today {
                continue;
            }
            if d.day() == 1 {
                labels.push((col, d.month()));
                break;
            }
        }
    }
    if labels.first().is_none_or(|(col, _)| *col > 1) {
        labels.insert(0, (0, start.month()));
    }
    labels
}

pub fn heat_level(val: u64, metric: TokenMetric) -> u8 {
    if val == 0 {
        return 0;
    }
    match metric {
        TokenMetric::Effective => {
            if val < 2_000_000 {
                1
            } else if val < 5_000_000 {
                2
            } else if val < 10_000_000 {
                3
            } else {
                4
            }
        }
        TokenMetric::Cache => {
            if val < 50_000_000 {
                1
            } else if val < 100_000_000 {
                2
            } else if val < 160_000_000 {
                3
            } else {
                4
            }
        }
    }
}

pub fn compute_stats(
    history: &TokenHistory,
    account: TokenAccount,
    metric: TokenMetric,
    today: NaiveDate,
) -> TokenStats {
    let start = window_start(today);
    let week_start = today - Duration::days(6);

    let mut merged: BTreeMap<NaiveDate, TokenDay> = BTreeMap::new();
    if matches!(account, TokenAccount::All | TokenAccount::Win) {
        for (d, v) in &history.win {
            merged.entry(*d).or_default().add_assign(*v);
        }
    }
    if matches!(account, TokenAccount::All | TokenAccount::Wsl) {
        for (d, v) in &history.wsl {
            merged.entry(*d).or_default().add_assign(*v);
        }
    }

    let mut total_effective = 0_u64;
    let mut total_cache_read = 0_u64;
    let mut week_val = 0_u64;
    let mut active_days = 0_usize;

    for (d, day) in &merged {
        let eff = day.effective();
        if eff > 0 {
            active_days += 1;
        }
        total_effective = total_effective.saturating_add(eff);
        total_cache_read = total_cache_read.saturating_add(day.cache_read);
        if *d >= week_start && *d <= today {
            week_val = week_val.saturating_add(day.value(metric));
        }
    }

    let today_val = merged
        .get(&today)
        .map_or(0, |d| d.value(metric));
    let total_with_cache = total_effective.saturating_add(total_cache_read);
    let has_any_data = !merged.is_empty() && (total_effective > 0 || total_cache_read > 0);

    let grid: [[Option<HeatCell>; HEAT_DAYS]; HEAT_WEEKS] = std::array::from_fn(|col| {
        std::array::from_fn(|row| {
            let date = start + Duration::days((col * HEAT_DAYS + row) as i64);
            if date > today {
                return None;
            }
            let day = merged.get(&date).copied().unwrap_or_default();
            let level = heat_level(day.value(metric), metric);
            Some(HeatCell { date, day, level })
        })
    });

    TokenStats {
        today_val,
        week_val,
        total_effective,
        total_cache_read,
        total_with_cache,
        active_days,
        has_any_data,
        months: month_labels(start, today),
        grid,
    }
}

pub fn fmt_tok(n: u64) -> String {
    let f = n as f64;
    if n >= 1_000_000_000 {
        format!("{:.2}B", f / 1e9)
    } else if n >= 100_000_000 {
        format!("{:.1}M", f / 1e6)
    } else if n >= 1_000_000 {
        format!("{:.2}M", f / 1e6)
    } else if n >= 100_000 {
        format!("{:.0}K", f / 1e3)
    } else if n >= 1_000 {
        format!("{:.1}K", f / 1e3)
    } else {
        n.to_string()
    }
}

pub fn fmt_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(*b as char);
    }
    out
}

pub fn weekday_zh(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "周一",
        Weekday::Tue => "周二",
        Weekday::Wed => "周三",
        Weekday::Thu => "周四",
        Weekday::Fri => "周五",
        Weekday::Sat => "周六",
        Weekday::Sun => "周日",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn fmt_tok_matches_spec_tiers() {
        assert_eq!(fmt_tok(1_280_000_000), "1.28B");
        assert_eq!(fmt_tok(202_160_000), "202.2M");
        assert_eq!(fmt_tok(6_430_000), "6.43M");
        assert_eq!(fmt_tok(401_000), "401K");
        assert_eq!(fmt_tok(12_340), "12.3K");
        assert_eq!(fmt_tok(850), "850");
    }

    #[test]
    fn fmt_commas_formats_thousands() {
        assert_eq!(fmt_commas(0), "0");
        assert_eq!(fmt_commas(999), "999");
        assert_eq!(fmt_commas(1_000), "1,000");
        assert_eq!(fmt_commas(5_678_908), "5,678,908");
        assert_eq!(fmt_commas(61_557_510), "61,557,510");
    }

    #[test]
    fn heat_levels_follow_fixed_thresholds() {
        assert_eq!(heat_level(0, TokenMetric::Effective), 0);
        assert_eq!(heat_level(1_999_999, TokenMetric::Effective), 1);
        assert_eq!(heat_level(2_000_000, TokenMetric::Effective), 2);
        assert_eq!(heat_level(5_000_000, TokenMetric::Effective), 3);
        assert_eq!(heat_level(10_000_000, TokenMetric::Effective), 4);

        assert_eq!(heat_level(0, TokenMetric::Cache), 0);
        assert_eq!(heat_level(49_999_999, TokenMetric::Cache), 1);
        assert_eq!(heat_level(50_000_000, TokenMetric::Cache), 2);
        assert_eq!(heat_level(100_000_000, TokenMetric::Cache), 3);
        assert_eq!(heat_level(160_000_000, TokenMetric::Cache), 4);
    }

    #[test]
    fn window_and_months_match_dec_29_2026() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 29).unwrap();
        let start = window_start(today);
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 10, 12).unwrap());
        let labels = month_labels(start, today);
        assert_eq!(labels, vec![(0, 10), (2, 11), (7, 12)]);
    }

    #[test]
    fn parser_deduplicates_by_step_index_and_filters_type() {
        let sample = concat!(
            r#"{"type":"USER_INPUT","step_index":0,"created_at":"2026-12-29T01:00:00Z","input_tokens":999}"#, "\n",
            r#"{"type":"PLANNER_RESPONSE","step_index":1,"created_at":"2026-12-29T01:00:05Z","input_tokens":100,"output_tokens":20,"cache_read_tokens":500}"#, "\n",
            r#"{"type":"PLANNER_RESPONSE","step_index":1,"created_at":"2026-12-29T01:00:06Z","input_tokens":120,"output_tokens":25,"cache_read_tokens":600}"#, "\n",
            r#"{"type":"PLANNER_RESPONSE","step_index":2,"created_at":"2026-12-29T02:00:00Z","input_tokens":300,"output_tokens":50,"cache_read_tokens":1000}"#, "\n",
            "not valid json\n"
        );
        let days = parse_transcript_reader(Cursor::new(sample)).unwrap();
        assert_eq!(days.len(), 1);
        let total = days.values().next().unwrap();
        assert_eq!(total.input, 420);
        assert_eq!(total.output, 75);
        assert_eq!(total.cache_read, 1600);
    }

    #[test]
    fn infer_wsl_home_extracts_user() {
        assert_eq!(
            infer_wsl_home_rel("/home/user/.local/bin/agy"),
            Some("home\\user".to_string())
        );
        assert_eq!(
            infer_wsl_home_rel("/root/.local/bin/agy"),
            Some("root".to_string())
        );
        assert_eq!(infer_wsl_home_rel("agy"), None);
    }
}
