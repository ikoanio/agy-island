//! Dual-account Antigravity quota reader invoking official `agy usage --json`
//! using synchronous background threads (no tokio runtime required) with
//! deadlock-free piped stdout/stderr draining and strict timeout kill.

use crate::{
    config::{self, AppConfig},
    quota::{atomic_write, now, rfc3339_to_unix, ProviderQuota, QuotaWindow, Stale, UsageDisplay},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub const WIN_PROVIDER_ID: &str = "agy_win";
pub const WSL_PROVIDER_ID: &str = "agy_wsl";
const SNAPSHOT_MAX_AGE_SECONDS: i64 = 24 * 60 * 60;
const MAX_TOOLTIP_CHARS: usize = 120;
const FIVE_HOUR_SECONDS: i64 = 5 * 3600;
const WEEKLY_SECONDS: i64 = 7 * 86_400;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Deserialize, Serialize)]
struct CachedSnapshot {
    plan: Option<String>,
    windows: Vec<QuotaWindow>,
    observed_at: i64,
}

#[derive(Debug, Deserialize)]
struct AgyEnvelope {
    status: Option<String>,
    command: Option<AgyCommand>,
}

#[derive(Debug, Deserialize)]
struct AgyCommand {
    data: Option<AgyUsageData>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageData {
    #[serde(default)]
    groups: Vec<AgyGroup>,
}

#[derive(Debug, Deserialize)]
struct AgyGroup {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    buckets: Vec<AgyBucket>,
}

#[derive(Debug, Deserialize)]
struct AgyBucket {
    #[serde(default)]
    window: String,
    remaining_fraction: f64,
    #[serde(default)]
    reset_time: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconTone {
    Healthy,
    Warning,
    Critical,
    Offline,
}

pub fn fetch_windows_cli(cfg: &AppConfig) -> ProviderQuota {
    let Some(agy_path) = cfg.resolve_win_agy_path() else {
        return ProviderQuota::not_configured(
            WIN_PROVIDER_ID,
            "未找到 Windows 版 agy.exe，请在 config.json 设置 win_agy_path。",
        );
    };

    let mut cmd = Command::new(&agy_path);
    cmd.args(["usage", "--json"]);
    if let Some(proxy) = cfg.resolve_proxy() {
        cmd.env("HTTPS_PROXY", &proxy);
        cmd.env("HTTP_PROXY", &proxy);
    }
    run_and_parse(WIN_PROVIDER_ID, "Windows CLI", cmd, cfg.timeout_secs)
}

pub fn fetch_wsl_cli(cfg: &AppConfig) -> ProviderQuota {
    let mut cmd = Command::new("wsl.exe");
    if let Some(distro) = cfg.wsl_distro.as_deref() {
        cmd.args(["-d", distro]);
    }
    cmd.arg("--exec");
    if let Some(proxy) = cfg.resolve_proxy() {
        cmd.args([
            "env",
            &format!("HTTPS_PROXY={proxy}"),
            &format!("HTTP_PROXY={proxy}"),
            &cfg.wsl_agy_path,
            "usage",
            "--json",
        ]);
    } else {
        cmd.args([&cfg.wsl_agy_path, "usage", "--json"]);
    }
    run_and_parse(WSL_PROVIDER_ID, "WSL CLI", cmd, cfg.timeout_secs)
}

struct RunOutput {
    success: bool,
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Spawn process silently with piped stdout/stderr drained on helper threads so
/// pipe buffers can never deadlock, enforcing a hard wall-clock timeout.
fn run_command_with_timeout(mut cmd: Command, timeout: Duration) -> Result<RunOutput, RunError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(RunError::NotFound(e)),
        Err(e) => return Err(RunError::Spawn(e)),
    };

    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();

    let out_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = out_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let err_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = err_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_thread.join();
                    let _ = err_thread.join();
                    return Err(RunError::Timeout);
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_thread.join();
                let _ = err_thread.join();
                return Err(RunError::Spawn(e));
            }
        }
    };

    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok(RunOutput {
        success: status.success(),
        code: status.code(),
        stdout,
        stderr,
    })
}

enum RunError {
    NotFound(std::io::Error),
    Spawn(std::io::Error),
    Timeout,
}

fn run_and_parse(
    provider_id: &'static str,
    source_name: &str,
    cmd: Command,
    timeout_secs: u64,
) -> ProviderQuota {
    let RunOutput {
        success: ok,
        code,
        stdout: out_bytes,
        stderr: err_bytes,
    } = match run_command_with_timeout(cmd, Duration::from_secs(timeout_secs)) {
            Ok(res) => res,
            Err(RunError::NotFound(error)) => {
                return ProviderQuota::not_configured(
                    provider_id,
                    format!("{source_name} 命令不可用：{error}"),
                );
            }
            Err(RunError::Spawn(error)) => {
                return fallback_or_error(
                    provider_id,
                    source_name,
                    format!("启动 {source_name} 失败：{error}"),
                );
            }
            Err(RunError::Timeout) => {
                return fallback_or_error(
                    provider_id,
                    source_name,
                    format!("{source_name} 查询超时（>{timeout_secs}s），请检查代理或网络。"),
                );
            }
        };

    let stdout = decode_cli_bytes(&out_bytes);
    let stderr = decode_cli_bytes(&err_bytes);

    if !ok {
        let combined = format!("{stderr}\n{stdout}");
        if looks_unauthenticated(&combined) {
            return ProviderQuota::action_required(
                provider_id,
                format!("{source_name} 尚未登录或凭据已失效，请执行 agy login。"),
            );
        }
        let detail = first_meaningful_line(&stderr)
            .or_else(|| first_meaningful_line(&stdout))
            .unwrap_or_else(|| format!("退出码 {code:?}"));
        return fallback_or_error(
            provider_id,
            source_name,
            format!("{source_name} 查询失败：{detail}"),
        );
    }

    match parse_agy_usage_json(&stdout) {
        Ok((plan, windows)) => {
            let observed_at = now();
            save_cache(
                provider_id,
                &CachedSnapshot {
                    plan: plan.clone(),
                    windows: windows.clone(),
                    observed_at,
                },
            );
            ProviderQuota::ok(provider_id, plan, windows)
        }
        Err(reason) => {
            if looks_unauthenticated(&format!("{stdout}\n{stderr}")) {
                return ProviderQuota::action_required(
                    provider_id,
                    format!("{source_name} 尚未登录或凭据已失效，请执行 agy login。"),
                );
            }
            fallback_or_error(provider_id, source_name, reason)
        }
    }
}

fn decode_cli_bytes(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes.len().is_multiple_of(2) {
        let odd_zeros = bytes.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
        let pairs = bytes.len() / 2;
        if odd_zeros * 4 >= pairs {
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            return String::from_utf16_lossy(&units);
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn first_meaningful_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.contains("starship::print"))
        .map(|line| line.chars().take(120).collect())
}

fn looks_unauthenticated(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("not logged in")
        || lower.contains("not signed in")
        || lower.contains("please sign in")
        || lower.contains("please log in")
        || lower.contains("run `agy login`")
        || lower.contains("unauthenticated")
        || lower.contains("login required")
}

/// Unit/sign contract: `remaining_fraction` (0..1 remaining) -> `percent` (0..100 consumed).
pub fn parse_agy_usage_json(raw: &str) -> Result<(Option<String>, Vec<QuotaWindow>), String> {
    let start = raw
        .find('{')
        .ok_or_else(|| "agy 输出中未找到 JSON 对象".to_string())?;
    let end = raw
        .rfind('}')
        .ok_or_else(|| "agy 输出中的 JSON 未正常闭合".to_string())?;
    if end < start {
        return Err("agy JSON 边界异常".to_string());
    }
    let env: AgyEnvelope = serde_json::from_str(&raw[start..=end])
        .map_err(|error| format!("解析 agy JSON 失败：{error}"))?;

    if let Some(status) = env.status.as_deref() {
        if !status.eq_ignore_ascii_case("SUCCESS") {
            return Err(format!("agy 返回非成功状态：{status}"));
        }
    }

    let groups = env
        .command
        .and_then(|c| c.data)
        .map(|d| d.groups)
        .ok_or_else(|| "agy JSON 缺少 command.data.groups 字段".to_string())?;

    let mut windows = Vec::new();
    for group in &groups {
        let mut buckets: Vec<&AgyBucket> = group.buckets.iter().collect();
        buckets.sort_by_key(|b| match b.window.as_str() {
            "5h" => 0,
            "weekly" => 1,
            _ => 2,
        });
        for bucket in buckets {
            if !bucket.remaining_fraction.is_finite() {
                continue;
            }
            let consumed = ((1.0 - bucket.remaining_fraction) * 100.0).clamp(0.0, 100.0);
            let resets_at = bucket.reset_time.as_deref().and_then(rfc3339_to_unix);
            let window_seconds = match bucket.window.as_str() {
                "5h" => Some(FIVE_HOUR_SECONDS),
                "weekly" => Some(WEEKLY_SECONDS),
                _ => None,
            };
            windows.push(QuotaWindow {
                label: format_window_label(&group.name, &bucket.window),
                percent: consumed,
                resets_at,
                window_seconds,
            });
        }
    }

    if windows.is_empty() {
        return Err("agy 未返回任何可用额度窗口".to_string());
    }

    Ok((summarize_models(&groups), windows))
}

fn format_window_label(group_name: &str, window: &str) -> String {
    let lower = group_name.to_ascii_lowercase();
    let short_group = if lower.contains("gemini") {
        "Gemini"
    } else if lower.contains("claude") || lower.contains("gpt") {
        "Claude/GPT"
    } else {
        group_name
    };
    let short_window = match window {
        "5h" => "5h",
        "weekly" => "周限",
        other => other,
    };
    format!("{short_group} · {short_window}")
}

fn summarize_models(groups: &[AgyGroup]) -> Option<String> {
    let mut labels = Vec::new();
    for group in groups {
        let Some(desc) = group.description.as_deref() else {
            continue;
        };
        let list = desc.split_once(':').map(|(_, rest)| rest).unwrap_or(desc);
        for item in list.split(',') {
            let trimmed = item.trim();
            if trimmed.is_empty() || trimmed.starts_with("Orchestrator") {
                continue;
            }
            let short = if let Some(rest) = trimmed.strip_prefix("Gemini ") {
                rest.to_string()
            } else if trimmed.starts_with("Claude ") {
                "Claude".to_string()
            } else {
                trimmed.to_string()
            };
            if !labels.contains(&short) {
                labels.push(short);
            }
        }
    }
    if labels.is_empty() {
        return None;
    }
    if labels.len() > 3 && labels.iter().any(|l| l == "Claude") {
        let mut pick: Vec<String> = labels.iter().take(2).cloned().collect();
        pick.push("Claude".to_string());
        Some(pick.join(" · "))
    } else {
        Some(labels.into_iter().take(3).collect::<Vec<_>>().join(" · "))
    }
}

fn cache_path(provider_id: &str) -> Option<PathBuf> {
    config::cache_dir().map(|dir| dir.join(format!("{provider_id}.json")))
}

fn save_cache(provider_id: &str, snapshot: &CachedSnapshot) {
    let Some(path) = cache_path(provider_id) else {
        return;
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(snapshot) {
        let _ = atomic_write(&path, &bytes);
    }
}

pub fn load_fresh_cache_as_quota(provider_id: &'static str, source_name: &str) -> Option<ProviderQuota> {
    let snap = load_fresh_cache(provider_id)?;
    Some(ProviderQuota::ok_stale(
        provider_id,
        snap.plan,
        snap.windows,
        Stale {
            source: format!("{source_name} 缓存"),
            observed_at: Some(snap.observed_at),
            reason: "正在拉取最新数据…".to_string(),
        },
    ))
}

fn load_fresh_cache(provider_id: &str) -> Option<CachedSnapshot> {
    let path = cache_path(provider_id)?;
    let raw = fs::read_to_string(path).ok()?;
    let snap: CachedSnapshot = serde_json::from_str(&raw).ok()?;
    (now().saturating_sub(snap.observed_at) <= SNAPSHOT_MAX_AGE_SECONDS).then_some(snap)
}

fn fallback_or_error(provider_id: &'static str, source_name: &str, reason: String) -> ProviderQuota {
    if let Some(snap) = load_fresh_cache(provider_id) {
        ProviderQuota::ok_stale(
            provider_id,
            snap.plan,
            snap.windows,
            Stale {
                source: format!("{source_name} 本地缓存"),
                observed_at: Some(snap.observed_at),
                reason,
            },
        )
    } else {
        ProviderQuota::error(provider_id, reason)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PillQuota {
    pub tag: &'static str,
    pub displayed_pct: f64,
    pub used_pct: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PillAccountSummary {
    pub five_hour: Option<PillQuota>,
    pub weekly: Option<PillQuota>,
}

fn pick_five_hour_strict(windows: &[QuotaWindow], mode: UsageDisplay) -> Option<PillQuota> {
    let five_hour_windows: Vec<&QuotaWindow> = windows
        .iter()
        .filter(|w| w.window_seconds == Some(FIVE_HOUR_SECONDS) || w.label.contains("5h"))
        .collect();
    if five_hour_windows.is_empty() {
        return None;
    }
    let gemini_5h = five_hour_windows
        .iter()
        .copied()
        .find(|w| w.label.contains("Gemini"));
    let tightest_5h = five_hour_windows
        .iter()
        .copied()
        .max_by(|a, b| a.percent.total_cmp(&b.percent))?;
    let (chosen, tag) = match gemini_5h {
        Some(g) if tightest_5h.percent <= g.percent + 1e-6 => (g, "5h"),
        _ => {
            let tag = if tightest_5h.label.contains("Claude") {
                "C·5h"
            } else {
                "5h"
            };
            (tightest_5h, tag)
        }
    };
    Some(PillQuota {
        tag,
        displayed_pct: mode.displayed_percent(chosen.percent),
        used_pct: chosen.percent,
    })
}

/// Extract the 5-hour quota bucket for compact pill rendering.
/// Always prioritizes 5h windows (preferring Gemini 5h unless Claude/GPT 5h is
/// strictly more consumed) and never silently swaps to weekly when a 5h window
/// exists.
#[cfg(test)]
pub fn pill_five_hour_quota(
    quota: Option<&ProviderQuota>,
    mode: UsageDisplay,
) -> Option<PillQuota> {
    let ProviderQuota::Ok { windows, .. } = quota? else {
        return None;
    };
    if let Some(fh) = pick_five_hour_strict(windows, mode) {
        return Some(fh);
    }

    let fallback = windows
        .iter()
        .max_by(|a, b| a.percent.total_cmp(&b.percent))?;
    Some(PillQuota {
        tag: "周",
        displayed_pct: mode.displayed_percent(fallback.percent),
        used_pct: fallback.percent,
    })
}

/// Extract the weekly quota bucket, preferring Gemini weekly unless Claude/GPT
/// weekly is strictly more consumed.
pub fn pill_weekly_quota(
    quota: Option<&ProviderQuota>,
    mode: UsageDisplay,
) -> Option<PillQuota> {
    let ProviderQuota::Ok { windows, .. } = quota? else {
        return None;
    };
    let weekly_windows: Vec<&QuotaWindow> = windows
        .iter()
        .filter(|w| {
            w.window_seconds == Some(WEEKLY_SECONDS)
                || w.label.contains('周')
                || w.label.to_ascii_lowercase().contains("weekly")
        })
        .collect();
    if weekly_windows.is_empty() {
        return None;
    }
    let gemini_wk = weekly_windows
        .iter()
        .copied()
        .find(|w| w.label.contains("Gemini"));
    let tightest_wk = weekly_windows
        .iter()
        .copied()
        .max_by(|a, b| a.percent.total_cmp(&b.percent))?;
    let (chosen, tag) = match gemini_wk {
        Some(g) if tightest_wk.percent <= g.percent + 1e-6 => (g, "周"),
        _ => {
            let tag = if tightest_wk.label.contains("Claude") {
                "C·周"
            } else {
                "周"
            };
            (tightest_wk, tag)
        }
    };
    Some(PillQuota {
        tag,
        displayed_pct: mode.displayed_percent(chosen.percent),
        used_pct: chosen.percent,
    })
}

/// Extract both strict 5-hour and weekly buckets for dual-ring pill rendering
/// without duplicating a weekly bucket into `five_hour`.
pub fn pill_account_summary(
    quota: Option<&ProviderQuota>,
    mode: UsageDisplay,
) -> Option<PillAccountSummary> {
    let ProviderQuota::Ok { windows, .. } = quota? else {
        return None;
    };
    Some(PillAccountSummary {
        five_hour: pick_five_hour_strict(windows, mode),
        weekly: pill_weekly_quota(quota, mode),
    })
}

pub fn format_tooltip(
    win: Option<&ProviderQuota>,
    wsl: Option<&ProviderQuota>,
    mode: UsageDisplay,
) -> String {
    let header = match mode {
        UsageDisplay::Remaining => "Antigravity 剩余额度",
        UsageDisplay::Used => "Antigravity 已用额度",
    };
    let full = format!(
        "{header}\nWin: {}\nWSL: {}",
        summarize_quota_line(win, mode),
        summarize_quota_line(wsl, mode)
    );
    if full.chars().count() <= MAX_TOOLTIP_CHARS {
        full
    } else {
        let mut s: String = full.chars().take(MAX_TOOLTIP_CHARS - 1).collect();
        s.push('…');
        s
    }
}

fn summarize_quota_line(quota: Option<&ProviderQuota>, mode: UsageDisplay) -> String {
    match quota {
        None => "读取中…".to_string(),
        Some(ProviderQuota::Error { .. }) => "读取失败".to_string(),
        Some(ProviderQuota::ActionRequired { .. }) => "需登录".to_string(),
        Some(ProviderQuota::NotConfigured { .. }) => "未配置".to_string(),
        Some(ProviderQuota::Ok { windows, stale, .. }) => {
            let pct = |w: &QuotaWindow| format!("{}%", mode.displayed_percent(w.percent).round() as i32);
            let g_5h = windows.iter().find(|w| w.label == "Gemini · 5h").map(pct);
            let g_wk = windows.iter().find(|w| w.label == "Gemini · 周限").map(pct);
            let c_5h = windows.iter().find(|w| w.label == "Claude/GPT · 5h").map(pct);
            let c_wk = windows
                .iter()
                .find(|w| w.label == "Claude/GPT · 周限")
                .map(pct);

            let mut parts = Vec::new();
            if g_5h.is_some() || g_wk.is_some() {
                let mut g = String::from("G");
                if let Some(v) = g_5h {
                    g.push_str(&format!(" 5h {v}"));
                }
                if let Some(v) = g_wk {
                    g.push_str(&format!(" 周 {v}"));
                }
                parts.push(g);
            }
            if let Some(v5) = c_5h {
                if c_wk.as_deref() == Some(v5.as_str()) || c_wk.is_none() {
                    parts.push(format!("C {v5}"));
                } else if let Some(vw) = c_wk {
                    parts.push(format!("C {v5}/{vw}"));
                }
            }
            if parts.is_empty() {
                parts.push(
                    windows
                        .iter()
                        .take(2)
                        .map(|w| format!("{} {}", w.label, pct(w)))
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            }
            let suffix = if stale.is_some() { " (缓存)" } else { "" };
            format!("{}{suffix}", parts.join(" | "))
        }
    }
}

pub fn compute_icon_tone(win: Option<&ProviderQuota>, wsl: Option<&ProviderQuota>) -> IconTone {
    let mut min_remaining: Option<f64> = None;
    for q in [win, wsl].into_iter().flatten() {
        if let ProviderQuota::Ok { windows, .. } = q {
            for w in windows {
                let rem = (100.0 - w.percent).clamp(0.0, 100.0);
                min_remaining = Some(min_remaining.map_or(rem, |cur| cur.min(rem)));
            }
        }
    }
    match min_remaining {
        None => IconTone::Offline,
        Some(r) if r < 10.0 => IconTone::Critical,
        Some(r) if r < 20.0 => IconTone::Warning,
        Some(_) => IconTone::Healthy,
    }
}

pub fn render_tray_icon_rgba(tone: IconTone) -> Vec<u8> {
    const SIZE: usize = 32;
    let (r, g, b) = match tone {
        IconTone::Healthy => (34_u8, 197_u8, 94_u8),
        IconTone::Warning => (245_u8, 158_u8, 11_u8),
        IconTone::Critical => (239_u8, 68_u8, 68_u8),
        IconTone::Offline => (100_u8, 116_u8, 139_u8),
    };
    let mut buf = vec![0_u8; SIZE * SIZE * 4];
    let center = (SIZE as f32 - 1.0) * 0.5;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let outer_alpha = (15.0 - dist).clamp(0.0, 1.0) * 255.0;
            if outer_alpha <= 0.0 {
                continue;
            }
            let ring_mix = if dist >= 10.6 {
                ((dist - 10.2).clamp(0.0, 1.0)).min((14.6 - dist).clamp(0.0, 1.0))
            } else {
                0.0
            };
            let ny = (dy + 2.0) / 8.0;
            let leg_half_width = (ny + 0.8) * 3.4;
            let on_left_leg = (-0.85..=0.9).contains(&ny) && (dx + leg_half_width).abs() <= 1.25;
            let on_right_leg = (-0.85..=0.9).contains(&ny) && (dx - leg_half_width).abs() <= 1.25;
            let on_cross = (0.15..=0.38).contains(&ny) && dx.abs() <= leg_half_width;
            let glyph = if on_left_leg || on_right_leg || on_cross {
                1.0_f32
            } else {
                0.0_f32
            };

            let mut cr = 18.0_f32 * (1.0 - ring_mix) + r as f32 * ring_mix;
            let mut cg = 23.0_f32 * (1.0 - ring_mix) + g as f32 * ring_mix;
            let mut cb = 33.0_f32 * (1.0 - ring_mix) + b as f32 * ring_mix;
            if glyph > 0.0 {
                cr = cr * (1.0 - glyph) + 244.0 * glyph;
                cg = cg * (1.0 - glyph) + 248.0 * glyph;
                cb = cb * (1.0 - glyph) + 255.0 * glyph;
            }
            let idx = (y * SIZE + x) * 4;
            buf[idx] = cr.round().clamp(0.0, 255.0) as u8;
            buf[idx + 1] = cg.round().clamp(0.0, 255.0) as u8;
            buf[idx + 2] = cb.round().clamp(0.0, 255.0) as u8;
            buf[idx + 3] = outer_alpha.round().clamp(0.0, 255.0) as u8;
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN_SAMPLE: &str = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","description":"Models within this group: Gemini Neon, Gemini Carbon, Gemini Helium, Gemini Hydrogen, Orchestrator (Neon), Orchestrator (Carbon)","buckets":[{"id":"gemini-weekly","window":"weekly","remaining_fraction":0.92,"reset_time":"2027-01-01T07:41:17Z"},{"id":"gemini-5h","window":"5h","remaining_fraction":0.79,"reset_time":"2026-12-29T05:44:33Z"}]},{"name":"Claude and GPT models","description":"Models within this group: Claude Opus 5.5, Claude Sonnet 5.5","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":1},{"id":"3p-5h","window":"5h","remaining_fraction":1}]}]}}}"#;
    const WSL_SAMPLE: &str = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","description":"Models within this group: Gemini Helium, Gemini Hydrogen","buckets":[{"id":"gemini-weekly","window":"weekly","remaining_fraction":1,"reset_time":"2027-01-04T08:13:03Z"},{"id":"gemini-5h","window":"5h","remaining_fraction":1,"reset_time":"2026-12-29T05:57:21Z"}]}]}}}"#;

    #[test]
    fn parses_dual_group_and_headline() {
        let (plan, windows) = parse_agy_usage_json(WIN_SAMPLE).unwrap();
        assert_eq!(plan.as_deref(), Some("Neon · Carbon · Claude"));
        assert_eq!(windows.len(), 4);
        assert_eq!(windows[0].label, "Gemini · 5h");
        assert!((windows[0].percent - 21.0).abs() < 1e-6);

        let q = ProviderQuota::ok(WIN_PROVIDER_ID, plan, windows);
        let pq = pill_five_hour_quota(Some(&q), UsageDisplay::Remaining).unwrap();
        assert_eq!(pq.tag, "5h");
        assert!((pq.displayed_pct - 79.0).abs() < 1e-6);
        assert!((pq.used_pct - 21.0).abs() < 1e-6);
    }

    #[test]
    fn pill_prefers_5h_even_when_weekly_is_tighter() {
        let q = ProviderQuota::ok(
            WIN_PROVIDER_ID,
            None,
            vec![
                QuotaWindow {
                    label: "Gemini · 5h".into(),
                    percent: 0.0,
                    resets_at: None,
                    window_seconds: Some(FIVE_HOUR_SECONDS),
                },
                QuotaWindow {
                    label: "Gemini · 周限".into(),
                    percent: 60.0,
                    resets_at: None,
                    window_seconds: Some(WEEKLY_SECONDS),
                },
            ],
        );
        let pq = pill_five_hour_quota(Some(&q), UsageDisplay::Remaining).unwrap();
        assert_eq!(pq.tag, "5h");
        assert!((pq.displayed_pct - 100.0).abs() < 1e-6);
        assert!((pq.used_pct - 0.0).abs() < 1e-6);
    }

    #[test]
    fn pill_surfaces_tighter_claude_5h() {
        let q = ProviderQuota::ok(
            WIN_PROVIDER_ID,
            None,
            vec![
                QuotaWindow {
                    label: "Gemini · 5h".into(),
                    percent: 10.0,
                    resets_at: None,
                    window_seconds: Some(FIVE_HOUR_SECONDS),
                },
                QuotaWindow {
                    label: "Claude/GPT · 5h".into(),
                    percent: 70.0,
                    resets_at: None,
                    window_seconds: Some(FIVE_HOUR_SECONDS),
                },
            ],
        );
        let rem = pill_five_hour_quota(Some(&q), UsageDisplay::Remaining).unwrap();
        assert_eq!(rem.tag, "C·5h");
        assert!((rem.displayed_pct - 30.0).abs() < 1e-6);
        assert!((rem.used_pct - 70.0).abs() < 1e-6);

        let used = pill_five_hour_quota(Some(&q), UsageDisplay::Used).unwrap();
        assert_eq!(used.tag, "C·5h");
        assert!((used.displayed_pct - 70.0).abs() < 1e-6);
        assert!((used.used_pct - 70.0).abs() < 1e-6);
    }

    #[test]
    fn pill_account_summary_extracts_both_5h_and_weekly() {
        let (plan, windows) = parse_agy_usage_json(WIN_SAMPLE).unwrap();
        let q = ProviderQuota::ok(WIN_PROVIDER_ID, plan, windows);

        let rem = pill_account_summary(Some(&q), UsageDisplay::Remaining).unwrap();
        let fh = rem.five_hour.unwrap();
        let wk = rem.weekly.unwrap();
        assert_eq!(fh.tag, "5h");
        assert!((fh.displayed_pct - 79.0).abs() < 1e-6);
        assert!((fh.used_pct - 21.0).abs() < 1e-6);
        assert_eq!(wk.tag, "周");
        assert!((wk.displayed_pct - 92.0).abs() < 1e-6);
        assert!((wk.used_pct - 8.0).abs() < 1e-6);

        let used = pill_account_summary(Some(&q), UsageDisplay::Used).unwrap();
        let fh_u = used.five_hour.unwrap();
        let wk_u = used.weekly.unwrap();
        assert!((fh_u.displayed_pct - 21.0).abs() < 1e-6);
        assert!((fh_u.used_pct - 21.0).abs() < 1e-6);
        assert!((wk_u.displayed_pct - 8.0).abs() < 1e-6);
        assert!((wk_u.used_pct - 8.0).abs() < 1e-6);
    }

    #[test]
    fn tooltip_respects_120_char_limit() {
        let (wp, ww) = parse_agy_usage_json(WIN_SAMPLE).unwrap();
        let (sp, sw) = parse_agy_usage_json(WSL_SAMPLE).unwrap();
        let win = ProviderQuota::ok(WIN_PROVIDER_ID, wp, ww);
        let wsl = ProviderQuota::ok(WSL_PROVIDER_ID, sp, sw);
        let tip = format_tooltip(Some(&win), Some(&wsl), UsageDisplay::Remaining);
        assert!(tip.chars().count() <= MAX_TOOLTIP_CHARS);
        assert!(tip.contains("Win: G 5h 79% 周 92% | C 100%"));
        assert!(tip.contains("WSL: G 5h 100% 周 100%"));
    }

    #[test]
    fn icon_tone_reflects_tightest_account() {
        let (wp, ww) = parse_agy_usage_json(WIN_SAMPLE).unwrap();
        let win = ProviderQuota::ok(WIN_PROVIDER_ID, wp, ww);
        assert_eq!(compute_icon_tone(Some(&win), None), IconTone::Healthy);
        let crit = ProviderQuota::ok(
            WSL_PROVIDER_ID,
            None,
            vec![QuotaWindow {
                label: "Gemini · 5h".into(),
                percent: 94.0,
                resets_at: None,
                window_seconds: Some(FIVE_HOUR_SECONDS),
            }],
        );
        assert_eq!(compute_icon_tone(Some(&win), Some(&crit)), IconTone::Critical);
    }
}
