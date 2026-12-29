use crate::quota::{atomic_write, UsageDisplay};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub const APP_DIR_NAME: &str = "agy-island";
pub const UI_SCALE_MIN: f32 = 0.65;
pub const UI_SCALE_MAX: f32 = 1.50;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DockEdge {
    #[default]
    Top,
    Left,
    Right,
    Bottom,
    Free,
}

impl DockEdge {
    pub fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    pub fn next_cycle(self) -> Self {
        match self {
            Self::Top => Self::Right,
            Self::Right => Self::Bottom,
            Self::Bottom => Self::Left,
            Self::Left | Self::Free => Self::Top,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Top => "顶部居中",
            Self::Right => "右侧贴边",
            Self::Left => "左侧贴边",
            Self::Bottom => "底部贴边",
            Self::Free => "自由悬浮",
        }
    }

    pub fn parse_cli(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "top" => Some(Self::Top),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "bottom" => Some(Self::Bottom),
            "free" => Some(Self::Free),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TokenAccount {
    #[default]
    All,
    Win,
    Wsl,
}

impl TokenAccount {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::All => "汇总",
            Self::Win => "Win",
            Self::Wsl => "WSL",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TokenMetric {
    #[default]
    Effective,
    Cache,
}

impl TokenMetric {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Effective => "有效",
            Self::Cache => "含缓存",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct AppConfig {
    pub poll_interval_secs: u64,
    pub proxy_url: Option<String>,
    pub timeout_secs: u64,
    pub win_agy_path: Option<String>,
    pub wsl_agy_path: String,
    pub wsl_distro: Option<String>,
    pub win_label: String,
    pub wsl_label: String,
    pub usage_display: UsageDisplay,
    pub token_account: TokenAccount,
    pub token_metric: TokenMetric,
    pub dock_edge: DockEdge,
    pub edge_ratio: f32,
    pub free_x: Option<i32>,
    pub free_y: Option<i32>,
    pub locked: bool,
    pub hover_expand: bool,
    pub hide_on_fullscreen: bool,
    pub music_enabled: bool,
    pub music_lyrics_enabled: bool,
    pub music_glow_enabled: bool,
    pub music_pause_hide_secs: u64,
    pub music_lyric_offset_ms: i64,
    pub music_track_offsets: BTreeMap<String, i64>,
    pub music_lyrics_api_url: Option<String>,
    pub aria2_enabled: bool,
    pub aria2_rpc_url: String,
    pub aria2_rpc_secret: Option<String>,
    pub aria2_conf_path: Option<String>,
    pub aria2_done_hide_secs: u64,
    pub theme: String,
    pub ui_scale: f32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            poll_interval_secs: 180,
            proxy_url: None,
            timeout_secs: 20,
            win_agy_path: None,
            wsl_agy_path: "agy".to_string(),
            wsl_distro: None,
            win_label: "Windows CLI".to_string(),
            wsl_label: "WSL CLI".to_string(),
            usage_display: UsageDisplay::Remaining,
            token_account: TokenAccount::All,
            token_metric: TokenMetric::Effective,
            dock_edge: DockEdge::Top,
            edge_ratio: 0.5,
            free_x: None,
            free_y: None,
            locked: false,
            hover_expand: true,
            hide_on_fullscreen: true,
            music_enabled: true,
            music_lyrics_enabled: true,
            music_glow_enabled: true,
            music_pause_hide_secs: 20,
            music_lyric_offset_ms: 0,
            music_track_offsets: BTreeMap::new(),
            music_lyrics_api_url: None,
            aria2_enabled: true,
            aria2_rpc_url: "http://127.0.0.1:6800/jsonrpc".to_string(),
            aria2_rpc_secret: None,
            aria2_conf_path: None,
            aria2_done_hide_secs: 6,
            theme: "dark".to_string(),
            ui_scale: 1.0,
        }
    }
}

impl AppConfig {
    pub fn normalized(mut self) -> Self {
        self.poll_interval_secs = self.poll_interval_secs.clamp(30, 3600);
        self.timeout_secs = self.timeout_secs.clamp(5, 120);
        self.music_pause_hide_secs = self.music_pause_hide_secs.clamp(0, 600);
        self.music_lyric_offset_ms = self.music_lyric_offset_ms.clamp(-5_000, 5_000);
        for v in self.music_track_offsets.values_mut() {
            *v = (*v).clamp(-5_000, 5_000);
        }
        while self.music_track_offsets.len() > 200 {
            if let Some(first_key) = self.music_track_offsets.keys().next().cloned() {
                self.music_track_offsets.remove(&first_key);
            } else {
                break;
            }
        }
        self.music_lyrics_api_url = self
            .music_lyrics_api_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.aria2_done_hide_secs = self.aria2_done_hide_secs.clamp(0, 60);
        if self.aria2_rpc_url.trim().is_empty() {
            self.aria2_rpc_url = "http://127.0.0.1:6800/jsonrpc".to_string();
        } else {
            self.aria2_rpc_url = self.aria2_rpc_url.trim().to_string();
        }
        self.aria2_rpc_secret = self
            .aria2_rpc_secret
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.aria2_conf_path = self
            .aria2_conf_path
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.edge_ratio = if self.edge_ratio.is_finite() {
            self.edge_ratio.clamp(0.0, 1.0)
        } else {
            0.5
        };
        self.ui_scale = if self.ui_scale.is_finite() {
            self.ui_scale.clamp(UI_SCALE_MIN, UI_SCALE_MAX)
        } else {
            1.0
        };
        self.proxy_url = self
            .proxy_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.win_agy_path = self
            .win_agy_path
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.wsl_distro = self
            .wsl_distro
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if self.wsl_agy_path.trim().is_empty() {
            self.wsl_agy_path = "agy".to_string();
        } else {
            self.wsl_agy_path = self.wsl_agy_path.trim().to_string();
        }
        if self.win_label.trim().is_empty() {
            self.win_label = "Windows CLI".to_string();
        }
        if self.wsl_label.trim().is_empty() {
            self.wsl_label = "WSL CLI".to_string();
        }
        if !matches!(self.theme.as_str(), "dark" | "light" | "system") {
            self.theme = "dark".to_string();
        }
        self
    }

    pub fn resolve_proxy(&self) -> Option<String> {
        if let Some(url) = self.proxy_url.as_deref() {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
            if let Ok(val) = std::env::var(key) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        read_user_registry_proxy()
    }

    pub fn resolve_win_agy_path(&self) -> Option<PathBuf> {
        if let Some(custom) = self.win_agy_path.as_deref() {
            let p = PathBuf::from(custom);
            if p.is_file() {
                return Some(p);
            }
        }
        if let Some(local_data) = dirs::data_local_dir() {
            let candidate = local_data.join("agy").join("bin").join("agy.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        find_in_path("agy.exe")
    }
}

#[cfg(windows)]
fn read_user_registry_proxy() -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let env = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Environment")
        .ok()?;
    for key in ["HTTPS_PROXY", "HTTP_PROXY"] {
        if let Ok(val) = env.get_value::<String, _>(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn read_user_registry_proxy() -> Option<String> {
    None
}

fn find_in_path(exe_name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join(APP_DIR_NAME).join("config.json"))
}

pub fn cache_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join(APP_DIR_NAME).join("cache"))
}

pub fn load() -> AppConfig {
    let Some(path) = config_path() else {
        return AppConfig::default();
    };
    load_from(&path)
}

pub fn save(config: &AppConfig) -> Result<(), String> {
    let path = config_path().ok_or_else(|| "无法定位配置目录 (%APPDATA%)".to_string())?;
    save_to(&path, config)
}

fn load_from(path: &Path) -> AppConfig {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<AppConfig>(&raw)
            .map(AppConfig::normalized)
            .unwrap_or_default(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let defaults = AppConfig::default();
            let _ = save_to(path, &defaults);
            defaults
        }
        Err(_) => AppConfig::default(),
    }
}

fn save_to(path: &Path, config: &AppConfig) -> Result<(), String> {
    let json = serde_json::to_string_pretty(config)
        .map_err(|error| format!("cannot serialize config: {error}"))?;
    atomic_write(path, json.as_bytes())
}

pub fn ensure_config_file() -> Result<PathBuf, String> {
    let path = config_path().ok_or_else(|| "无法定位用户配置目录 (%APPDATA%)".to_string())?;
    if !path.exists() {
        save_to(&path, &AppConfig::default())?;
    }
    Ok(path)
}

#[cfg(windows)]
pub fn open_config_file() -> Result<(), String> {
    let path = ensure_config_file()?;
    std::process::Command::new("notepad.exe")
        .arg(&path)
        .spawn()
        .map_err(|error| format!("无法打开配置文件 {}: {error}", path.display()))?;
    Ok(())
}

#[cfg(not(windows))]
pub fn open_config_file() -> Result<(), String> {
    let path = ensure_config_file()?;
    std::process::Command::new("xdg-open")
        .arg(&path)
        .spawn()
        .map_err(|error| format!("无法打开配置文件 {}: {error}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn defaults_dock_top_centered_dark_remaining() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.dock_edge, DockEdge::Top);
        assert!((cfg.edge_ratio - 0.5).abs() < 1e-6);
        assert_eq!(cfg.theme, "dark");
        assert_eq!(cfg.usage_display, UsageDisplay::Remaining);
        assert_eq!(cfg.token_account, TokenAccount::All);
        assert_eq!(cfg.token_metric, TokenMetric::Effective);
        assert!(cfg.hover_expand);
        assert!(cfg.hide_on_fullscreen);
        assert!((cfg.ui_scale - 1.0).abs() < 1e-6);
    }

    #[test]
    fn normalized_clamps_ui_scale_and_rejects_non_finite() {
        let low = AppConfig {
            ui_scale: 0.1,
            ..AppConfig::default()
        }
        .normalized();
        assert!((low.ui_scale - UI_SCALE_MIN).abs() < 1e-6);

        let high = AppConfig {
            ui_scale: 3.0,
            ..AppConfig::default()
        }
        .normalized();
        assert!((high.ui_scale - UI_SCALE_MAX).abs() < 1e-6);

        let nan = AppConfig {
            ui_scale: f32::NAN,
            ..AppConfig::default()
        }
        .normalized();
        assert!((nan.ui_scale - 1.0).abs() < 1e-6);

        let inf = AppConfig {
            ui_scale: f32::INFINITY,
            ..AppConfig::default()
        }
        .normalized();
        assert!((inf.ui_scale - 1.0).abs() < 1e-6);
    }

    #[test]
    fn dock_edge_cycle_visits_four_edges() {
        assert_eq!(DockEdge::Top.next_cycle(), DockEdge::Right);
        assert_eq!(DockEdge::Right.next_cycle(), DockEdge::Bottom);
        assert_eq!(DockEdge::Bottom.next_cycle(), DockEdge::Left);
        assert_eq!(DockEdge::Left.next_cycle(), DockEdge::Top);
        assert!(DockEdge::Left.is_vertical());
        assert!(DockEdge::Right.is_vertical());
        assert!(!DockEdge::Top.is_vertical());
    }

    #[test]
    fn load_creates_default_config_when_missing() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("agy-island-cfg-{unique}"));
        let path = dir.join("config.json");
        let cfg = load_from(&path);
        assert_eq!(cfg.poll_interval_secs, 180);
        assert!(path.exists());
        let _ = fs::remove_dir_all(dir);
    }
}
