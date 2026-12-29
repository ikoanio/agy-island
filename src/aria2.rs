//! Lightweight local `aria2c` JSON-RPC monitor.
//!
//! Polls `aria2.tellActive`, `aria2.tellWaiting`, and `aria2.tellStopped` on a
//! background thread with loopback proxy bypass, silent backoff when offline,
//! and optional read-only `rpc-secret` lookup from `aria2.conf` (in memory only,
//! never logged or persisted).

use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

const POLL_ACTIVE: Duration = Duration::from_secs(1);
const POLL_IDLE: Duration = Duration::from_millis(2_500);
const RPC_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_RPC_URL: &str = "http://127.0.0.1:6800/jsonrpc";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStatus {
    Active,
    Waiting,
    Paused,
    Complete,
    Error,
    Removed,
}

impl DownloadStatus {
    pub fn from_rpc(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "active" => Self::Active,
            "waiting" => Self::Waiting,
            "paused" => Self::Paused,
            "complete" => Self::Complete,
            "error" => Self::Error,
            "removed" => Self::Removed,
            _ => Self::Waiting,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Active => "下载中",
            Self::Waiting => "等待中",
            Self::Paused => "已暂停",
            Self::Complete => "下载完成",
            Self::Error => "下载失败",
            Self::Removed => "已移除",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DownloadTask {
    pub gid: String,
    pub name: String,
    pub status: DownloadStatus,
    pub total_bytes: u64,
    pub completed_bytes: u64,
    pub speed_bps: u64,
    pub progress: f32,
    pub eta_secs: Option<u64>,
    pub error_message: Option<String>,
    pub completed_at: Option<Instant>,
}

#[derive(Debug, Clone, Default)]
pub struct Aria2Snapshot {
    pub revision: u64,
    pub connected: bool,
    pub active: Vec<DownloadTask>,
    pub waiting: Vec<DownloadTask>,
    /// Newly completed/failed tasks observed during this session (not historical startup items).
    pub recent_done: Vec<DownloadTask>,
    pub total_speed_bps: u64,
    pub aggregate_progress: f32,
}

impl Aria2Snapshot {
    pub fn has_in_flight(&self) -> bool {
        !self.active.is_empty() || !self.waiting.is_empty()
    }

    pub fn primary_task(&self) -> Option<&DownloadTask> {
        self.active
            .first()
            .or_else(|| self.waiting.first())
            .or_else(|| self.recent_done.first())
    }

    pub fn is_showing_done(&self, grace: Duration, now: Instant) -> bool {
        if self.has_in_flight() {
            return false;
        }
        self.recent_done.iter().any(|t| {
            t.completed_at
                .is_some_and(|done_at| now.saturating_duration_since(done_at) < grace)
        })
    }

    pub fn visible_recent_done(&self, grace: Duration, now: Instant) -> Vec<&DownloadTask> {
        self.recent_done
            .iter()
            .filter(|t| {
                t.completed_at
                    .is_some_and(|done_at| now.saturating_duration_since(done_at) < grace)
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct Aria2Config {
    pub enabled: bool,
    pub rpc_url: String,
    pub rpc_secret: Option<String>,
    pub conf_path: Option<String>,
}

impl Default for Aria2Config {
    fn default() -> Self {
        Self {
            enabled: true,
            rpc_url: DEFAULT_RPC_URL.to_string(),
            rpc_secret: None,
            conf_path: None,
        }
    }
}

pub struct Aria2Handle {
    shared: Arc<Mutex<Aria2Snapshot>>,
    cfg_tx: mpsc::Sender<Aria2Config>,
}

impl Aria2Handle {
    pub fn spawn(initial: Aria2Config) -> Self {
        let shared = Arc::new(Mutex::new(Aria2Snapshot::default()));
        let (cfg_tx, cfg_rx) = mpsc::channel();
        let worker_shared = shared.clone();
        std::thread::Builder::new()
            .name("agy-island-aria2".to_string())
            .spawn(move || run_worker(worker_shared, cfg_rx, initial))
            .ok();
        Self { shared, cfg_tx }
    }

    pub fn update_config(&self, cfg: Aria2Config) {
        let _ = self.cfg_tx.send(cfg);
    }

    pub fn snapshot(&self) -> Aria2Snapshot {
        self.shared
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }
}

fn run_worker(
    shared: Arc<Mutex<Aria2Snapshot>>,
    cfg_rx: mpsc::Receiver<Aria2Config>,
    mut cfg: Aria2Config,
) {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(RPC_TIMEOUT)
        .timeout_read(RPC_TIMEOUT)
        .timeout_write(RPC_TIMEOUT)
        .build();

    let mut revision: u64 = 0;
    let mut backoff_secs: u64 = 4;
    let mut initialized_baseline = false;
    let mut known_stopped: HashSet<String> = HashSet::new();
    let mut tracked_active: HashSet<String> = HashSet::new();
    let mut recent_done: Vec<DownloadTask> = Vec::new();
    let mut cached_secret: Option<String> = resolve_secret(&cfg);

    loop {
        while let Ok(new_cfg) = cfg_rx.try_recv() {
            let url_or_conf_changed = new_cfg.rpc_url != cfg.rpc_url
                || new_cfg.rpc_secret != cfg.rpc_secret
                || new_cfg.conf_path != cfg.conf_path;
            cfg = new_cfg;
            if url_or_conf_changed {
                cached_secret = resolve_secret(&cfg);
                initialized_baseline = false;
                known_stopped.clear();
                tracked_active.clear();
                recent_done.clear();
                backoff_secs = 4;
            }
        }

        if !cfg.enabled {
            let changed = shared
                .lock()
                .map(|mut s| {
                    if s.connected || s.has_in_flight() || !s.recent_done.is_empty() {
                        revision = revision.wrapping_add(1);
                        *s = Aria2Snapshot {
                            revision,
                            ..Aria2Snapshot::default()
                        };
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            let _ = changed;
            let _ = cfg_rx.recv_timeout(Duration::from_secs(2));
            continue;
        }

        let rpc_url = if cfg.rpc_url.trim().is_empty() {
            DEFAULT_RPC_URL
        } else {
            cfg.rpc_url.trim()
        };

        let result = fetch_batch(&agent, rpc_url, cached_secret.as_deref());
        let sleep_dur = match result {
            Ok((active, waiting, stopped)) => {
                backoff_secs = 4;
                let now = Instant::now();

                if !initialized_baseline {
                    initialized_baseline = true;
                    for t in &stopped {
                        known_stopped.insert(t.gid.clone());
                    }
                } else {
                    for mut t in stopped {
                        if !known_stopped.contains(&t.gid) {
                            known_stopped.insert(t.gid.clone());
                            if matches!(t.status, DownloadStatus::Complete | DownloadStatus::Error)
                                || tracked_active.contains(&t.gid)
                            {
                                t.completed_at = Some(now);
                                if t.status == DownloadStatus::Complete {
                                    t.progress = 1.0;
                                    t.completed_bytes = t.total_bytes.max(t.completed_bytes);
                                }
                                recent_done.insert(0, t);
                            }
                        }
                    }
                }

                // Keep only the latest 8 finished items and prune items older than 90 s.
                recent_done.retain(|t| {
                    t.completed_at
                        .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(90))
                });
                recent_done.truncate(8);

                for t in &active {
                    tracked_active.insert(t.gid.clone());
                }
                for t in &waiting {
                    tracked_active.insert(t.gid.clone());
                }
                // Trim memory if aria2 processed many tasks.
                if known_stopped.len() > 256 {
                    known_stopped.clear();
                    for t in &recent_done {
                        known_stopped.insert(t.gid.clone());
                    }
                }

                let total_speed_bps: u64 = active.iter().map(|t| t.speed_bps).sum();
                let aggregate_progress = compute_aggregate_progress(&active, &waiting);
                let has_active = !active.is_empty();

                revision = revision.wrapping_add(1);
                let snap = Aria2Snapshot {
                    revision,
                    connected: true,
                    active,
                    waiting,
                    recent_done: recent_done.clone(),
                    total_speed_bps,
                    aggregate_progress,
                };
                if let Ok(mut guard) = shared.lock() {
                    *guard = snap;
                }

                if has_active {
                    POLL_ACTIVE
                } else {
                    POLL_IDLE
                }
            }
            Err(_) => {
                // Re-read secret from config file in case user restarted aria2c with a new config.
                if cfg.rpc_secret.is_none() {
                    cached_secret = resolve_secret(&cfg);
                }
                if let Ok(mut guard) = shared.lock() {
                    if guard.connected || guard.has_in_flight() {
                        revision = revision.wrapping_add(1);
                        *guard = Aria2Snapshot {
                            revision,
                            connected: false,
                            ..Aria2Snapshot::default()
                        };
                    }
                }
                let wait = Duration::from_secs(backoff_secs);
                backoff_secs = (backoff_secs * 2).min(15);
                wait
            }
        };

        let _ = cfg_rx.recv_timeout(sleep_dur);
    }
}

fn resolve_secret(cfg: &Aria2Config) -> Option<String> {
    if let Some(s) = cfg.rpc_secret.as_deref() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(custom) = cfg.conf_path.as_deref() {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".aria2").join("aria2.conf"));
    }

    for path in candidates {
        if let Some(secret) = read_rpc_secret_from_conf(&path) {
            return Some(secret);
        }
    }
    None
}

fn read_rpc_secret_from_conf(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("rpc-secret") {
            let rest = rest.trim_start();
            if let Some(val) = rest.strip_prefix('=') {
                let secret = val.trim().trim_matches('"').trim_matches('\'');
                if !secret.is_empty() {
                    return Some(secret.to_string());
                }
            }
        }
    }
    None
}

type BatchTasks = (Vec<DownloadTask>, Vec<DownloadTask>, Vec<DownloadTask>);

fn fetch_batch(
    agent: &ureq::Agent,
    rpc_url: &str,
    secret: Option<&str>,
) -> Result<BatchTasks, String> {
    let keys = json!([
        "gid",
        "status",
        "totalLength",
        "completedLength",
        "downloadSpeed",
        "files",
        "bittorrent",
        "errorMessage"
    ]);
    let mut p_active = Vec::new();
    let mut p_waiting = Vec::new();
    let mut p_stopped = Vec::new();
    if let Some(sec) = secret {
        let tok = json!(format!("token:{sec}"));
        p_active.push(tok.clone());
        p_waiting.push(tok.clone());
        p_stopped.push(tok);
    }
    p_active.push(keys.clone());
    p_waiting.push(json!(0));
    p_waiting.push(json!(20));
    p_waiting.push(keys.clone());
    p_stopped.push(json!(0));
    p_stopped.push(json!(12));
    p_stopped.push(keys);

    let payload = json!([
        {"jsonrpc": "2.0", "id": "a", "method": "aria2.tellActive", "params": p_active},
        {"jsonrpc": "2.0", "id": "w", "method": "aria2.tellWaiting", "params": p_waiting},
        {"jsonrpc": "2.0", "id": "s", "method": "aria2.tellStopped", "params": p_stopped}
    ]);

    let body = payload.to_string();
    let resp = agent
        .post(rpc_url)
        .set("Content-Type", "application/json")
        .send_string(&body)
        .map_err(|e| format!("aria2 rpc failed: {e}"))?;

    let text = resp
        .into_string()
        .map_err(|e| format!("aria2 body read failed: {e}"))?;
    parse_batch_response(&text)
}

#[derive(Deserialize)]
struct RpcEnvelope {
    id: Option<String>,
    result: Option<Vec<Value>>,
    error: Option<Value>,
}

pub fn parse_batch_response(raw: &str) -> Result<BatchTasks, String> {
    let items: Vec<RpcEnvelope> =
        serde_json::from_str(raw).map_err(|e| format!("aria2 json parse failed: {e}"))?;
    let mut active = Vec::new();
    let mut waiting = Vec::new();
    let mut stopped = Vec::new();

    for env in items {
        if env.error.is_some() {
            return Err("aria2 rpc error".to_string());
        }
        let Some(list) = env.result else {
            continue;
        };
        let parsed: Vec<DownloadTask> = list.iter().filter_map(parse_task).collect();
        match env.id.as_deref() {
            Some("a") => active = parsed,
            Some("w") => waiting = parsed,
            Some("s") => stopped = parsed,
            _ => {}
        }
    }
    Ok((active, waiting, stopped))
}

fn parse_u64_field(v: &Value, key: &str) -> u64 {
    match v.get(key) {
        Some(Value::String(s)) => s.parse::<u64>().unwrap_or(0),
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        _ => 0,
    }
}

fn parse_task(v: &Value) -> Option<DownloadTask> {
    let gid = v.get("gid")?.as_str()?.to_string();
    let status = v
        .get("status")
        .and_then(Value::as_str)
        .map(DownloadStatus::from_rpc)
        .unwrap_or(DownloadStatus::Waiting);
    let total_bytes = parse_u64_field(v, "totalLength");
    let completed_bytes = parse_u64_field(v, "completedLength");
    let speed_bps = parse_u64_field(v, "downloadSpeed");
    let progress = if status == DownloadStatus::Complete {
        1.0
    } else if total_bytes > 0 {
        (completed_bytes as f64 / total_bytes as f64).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let eta_secs = if status == DownloadStatus::Active && speed_bps > 0 && total_bytes > completed_bytes {
        Some((total_bytes - completed_bytes) / speed_bps)
    } else {
        None
    };
    let error_message = v
        .get("errorMessage")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    Some(DownloadTask {
        gid,
        name: extract_task_name(v),
        status,
        total_bytes,
        completed_bytes,
        speed_bps,
        progress,
        eta_secs,
        error_message,
        completed_at: None,
    })
}

fn extract_task_name(v: &Value) -> String {
    if let Some(bt_name) = v
        .pointer("/bittorrent/info/name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return bt_name.to_string();
    }
    if let Some(path) = v
        .pointer("/files/0/path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(base) = path.rsplit(['/', '\\']).next().filter(|s| !s.is_empty()) {
            return base.to_string();
        }
    }
    if let Some(uri) = v
        .pointer("/files/0/uris/0/uri")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let stripped = uri.split('?').next().unwrap_or(uri);
        if let Some(seg) = stripped
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
        {
            return seg.to_string();
        }
    }
    "下载任务".to_string()
}

fn compute_aggregate_progress(active: &[DownloadTask], waiting: &[DownloadTask]) -> f32 {
    let mut total: u64 = 0;
    let mut done: u64 = 0;
    for t in active.iter().chain(waiting.iter()) {
        if t.total_bytes > 0 {
            total = total.saturating_add(t.total_bytes);
            done = done.saturating_add(t.completed_bytes.min(t.total_bytes));
        }
    }
    if total > 0 {
        (done as f64 / total as f64).clamp(0.0, 1.0) as f32
    } else if !active.is_empty() {
        active.iter().map(|t| t.progress).sum::<f32>() / active.len() as f32
    } else {
        0.0
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_speed(bps: u64) -> String {
    if bps == 0 {
        return "0 B/s".to_string();
    }
    format!("{}/s", format_bytes(bps))
}

pub fn format_eta(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    } else {
        format!("{}s", secs.max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_batch_active_waiting_and_stopped() {
        let raw = r#"[
            {"jsonrpc":"2.0","id":"a","result":[
                {"gid":"g1","status":"active","totalLength":"1000","completedLength":"450","downloadSpeed":"100","files":[{"path":"D:\\Downloads\\demo-file.zip"}]}
            ]},
            {"jsonrpc":"2.0","id":"w","result":[
                {"gid":"g2","status":"waiting","totalLength":"500","completedLength":"0","downloadSpeed":"0","files":[{"uris":[{"uri":"https://example.com/archive.tar.gz?token=1"}]}]}
            ]},
            {"jsonrpc":"2.0","id":"s","result":[
                {"gid":"g3","status":"complete","totalLength":"2048","completedLength":"2048","downloadSpeed":"0","bittorrent":{"info":{"name":"ubuntu.iso"}}}
            ]}
        ]"#;

        let (a, w, s) = parse_batch_response(raw).expect("valid batch");
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].name, "demo-file.zip");
        assert!((a[0].progress - 0.45).abs() < 1e-4);
        assert_eq!(a[0].eta_secs, Some(5));
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].name, "archive.tar.gz");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].name, "ubuntu.iso");
        assert_eq!(s[0].status, DownloadStatus::Complete);
        assert!((s[0].progress - 1.0).abs() < 1e-4);
    }

    #[test]
    fn formats_bytes_speed_and_eta() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_speed(2 * 1024 * 1024), "2.0 MB/s");
        assert_eq!(format_eta(42), "42s");
        assert_eq!(format_eta(125), "02:05");
        assert_eq!(format_eta(3725), "1h2m");
    }

    #[test]
    fn detects_done_grace_window() {
        let start = Instant::now();
        let snap = Aria2Snapshot {
            recent_done: vec![DownloadTask {
                gid: "g1".to_string(),
                name: "ok.zip".to_string(),
                status: DownloadStatus::Complete,
                total_bytes: 100,
                completed_bytes: 100,
                speed_bps: 0,
                progress: 1.0,
                eta_secs: None,
                error_message: None,
                completed_at: Some(start),
            }],
            ..Aria2Snapshot::default()
        };
        assert!(snap.is_showing_done(Duration::from_secs(6), start + Duration::from_secs(3)));
        assert!(!snap.is_showing_done(Duration::from_secs(6), start + Duration::from_secs(7)));
    }
}
