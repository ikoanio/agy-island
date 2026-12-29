use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UsageDisplay {
    Used,
    #[default]
    Remaining,
}

impl UsageDisplay {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Remaining => "剩余",
            Self::Used => "已用",
        }
    }

    pub fn displayed_percent(self, used_percent: f64) -> f64 {
        let used = used_percent.clamp(0.0, 100.0);
        match self {
            Self::Remaining => 100.0 - used,
            Self::Used => used,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Remaining => Self::Used,
            Self::Used => Self::Remaining,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaTone {
    Ok,
    Warning,
    Critical,
}

/// Unified color severity driven strictly by true *remaining* quota:
/// - remaining >= 35% -> Ok (green)
/// - remaining 15-35% -> Warning (amber)
/// - remaining < 15%  -> Critical (red)
///
/// Switching between Remaining / Used display modes never reverses colors.
pub fn quota_tone(used_percent: f64) -> QuotaTone {
    let remaining = 100.0 - used_percent.clamp(0.0, 100.0);
    if remaining < 15.0 {
        QuotaTone::Critical
    } else if remaining < 35.0 {
        QuotaTone::Warning
    } else {
        QuotaTone::Ok
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct QuotaWindow {
    pub label: String,
    /// Percentage of allowance consumed (0.0..=100.0).
    pub percent: f64,
    /// Unix timestamp in seconds when this bucket resets.
    pub resets_at: Option<i64>,
    /// Total duration of the quota window in seconds, when known.
    pub window_seconds: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Stale {
    pub source: String,
    pub observed_at: Option<i64>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum ProviderQuota {
    Ok {
        provider: &'static str,
        plan: Option<String>,
        windows: Vec<QuotaWindow>,
        fetched_at: i64,
        stale: Option<Stale>,
    },
    #[serde(rename = "not_configured")]
    NotConfigured {
        provider: &'static str,
        message: String,
        fetched_at: i64,
    },
    #[serde(rename = "action_required")]
    ActionRequired {
        provider: &'static str,
        message: String,
        fetched_at: i64,
    },
    Error {
        provider: &'static str,
        message: String,
        fetched_at: i64,
    },
}

impl ProviderQuota {
    pub fn ok(provider: &'static str, plan: Option<String>, windows: Vec<QuotaWindow>) -> Self {
        Self::Ok {
            provider,
            plan,
            windows,
            fetched_at: now(),
            stale: None,
        }
    }

    pub fn ok_stale(
        provider: &'static str,
        plan: Option<String>,
        windows: Vec<QuotaWindow>,
        stale: Stale,
    ) -> Self {
        Self::Ok {
            provider,
            plan,
            windows,
            fetched_at: now(),
            stale: Some(stale),
        }
    }

    pub fn not_configured(provider: &'static str, message: impl Into<String>) -> Self {
        Self::NotConfigured {
            provider,
            message: message.into(),
            fetched_at: now(),
        }
    }

    pub fn action_required(provider: &'static str, message: impl Into<String>) -> Self {
        Self::ActionRequired {
            provider,
            message: message.into(),
            fetched_at: now(),
        }
    }

    pub fn error(provider: &'static str, message: impl Into<String>) -> Self {
        Self::Error {
            provider,
            message: message.into(),
            fetched_at: now(),
        }
    }

    pub fn observed_at(&self) -> Option<i64> {
        match self {
            Self::Ok {
                fetched_at, stale, ..
            } => stale
                .as_ref()
                .and_then(|s| s.observed_at)
                .or(Some(*fetched_at)),
            _ => None,
        }
    }
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let staging = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&staging, bytes)
        .map_err(|error| format!("cannot write {}: {error}", staging.display()))?;
    std::fs::rename(&staging, path).map_err(|error| {
        let _ = std::fs::remove_file(&staging);
        format!("cannot replace {}: {error}", path.display())
    })
}

pub fn rfc3339_to_unix(s: &str) -> Option<i64> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    chrono::DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|dt| dt.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn quota_tone_uses_true_remaining_thresholds() {
        assert_eq!(quota_tone(0.0), QuotaTone::Ok);
        assert_eq!(quota_tone(65.0), QuotaTone::Ok);
        assert_eq!(quota_tone(66.0), QuotaTone::Warning);
        assert_eq!(quota_tone(85.0), QuotaTone::Warning);
        assert_eq!(quota_tone(86.0), QuotaTone::Critical);
        assert_eq!(quota_tone(100.0), QuotaTone::Critical);
    }

    #[test]
    fn usage_display_conversion_is_exact() {
        assert!((UsageDisplay::Remaining.displayed_percent(20.5) - 79.5).abs() < 1e-6);
        assert!((UsageDisplay::Used.displayed_percent(20.5) - 20.5).abs() < 1e-6);
        assert_eq!(UsageDisplay::Remaining.toggle(), UsageDisplay::Used);
    }

    #[test]
    fn atomic_write_replaces_existing_file() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("agy-island-atomic-{unique}"));
        let path = dir.join("state.json");
        atomic_write(&path, b"old").unwrap();
        atomic_write(&path, b"new bytes").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new bytes");
        let _ = std::fs::remove_dir_all(dir);
    }
}
