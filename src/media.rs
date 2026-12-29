//! Windows System Media Transport Controls (SMTC) monitor and playback controller.
//!
//! Runs on a dedicated background WinRT MTA thread, exposes cheap snapshots
//! with cover art deduplication (`Arc<gpui_kit::Image>`), and accepts non-blocking
//! transport commands (`PlayPause`, `Prev`, `Next`, `Seek`).

use gpui_kit::{Hsla, Image, ImageFormat};
use std::{
    sync::{mpsc, Arc, Mutex},
    time::Instant,
};

/// Adaptive cover-extracted accent pair clamped for dark and light island themes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MusicAccent {
    pub dark: Hsla,
    pub light: Hsla,
}

impl MusicAccent {
    pub fn for_theme(self, is_dark: bool) -> Hsla {
        if is_dark {
            self.dark
        } else {
            self.light
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlaybackStatus {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TrackKey {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub source_app: String,
}

impl TrackKey {
    pub fn display_id(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.source_app, self.title, self.artist, self.album
        )
    }

    pub fn is_valid(&self) -> bool {
        !self.title.trim().is_empty()
    }
}

/// Tiny pre-cropped square RGBA base image for real-time arbitrary-angle circular rotation
/// inside the collapsed pill (native VSync 60–144 FPS with ~20 KB RAM per track).
#[derive(Clone)]
pub struct CoverBase {
    size: u32,
    rgba: Vec<u8>,
}

impl std::fmt::Debug for CoverBase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoverBase")
            .field("size", &self.size)
            .finish()
    }
}

impl CoverBase {
    /// Rotate the base square cover to `angle_rad` with bilinear sampling and a
    /// smooth anti-aliased circular alpha mask into a reusable BGRA buffer
    /// (zero per-frame heap allocation; skips `sqrt()` for interior pixels).
    pub fn size(&self) -> u32 {
        self.size
    }

    pub fn render_rotated_into(&self, angle_rad: f32, out_bgra: &mut Vec<u8>) -> bool {
        let size = self.size;
        let expected = (size as usize).saturating_mul(size as usize).saturating_mul(4);
        if size < 2 || self.rgba.len() < expected {
            return false;
        }
        if out_bgra.len() != expected {
            out_bgra.resize(expected, 0);
        }
        let src = &self.rgba;
        let center = (size as f32 - 1.0) * 0.5;
        let max_r = size as f32 * 0.5 - 0.8;
        let inner_r = (max_r - 0.6).max(0.0);
        let outer_r = max_r + 0.6;
        let inner_r_sq = inner_r * inner_r;
        let outer_r_sq = outer_r * outer_r;
        let inv_aa = 1.0 / 1.2;
        let (sin_a, cos_a) = (-angle_rad).sin_cos();
        let max_coord = (size - 1) as f32;
        let stride = (size * 4) as usize;

        for y in 0..size {
            let dy = y as f32 - center;
            let dy_sq = dy * dy;
            let row_dst = (y as usize) * stride;
            if dy_sq >= outer_r_sq {
                out_bgra[row_dst..row_dst + stride].fill(0);
                continue;
            }
            for x in 0..size {
                let dx = x as f32 - center;
                let dist_sq = dx * dx + dy_sq;
                let dst_idx = row_dst + (x as usize) * 4;
                if dist_sq >= outer_r_sq {
                    out_bgra[dst_idx..dst_idx + 4].fill(0);
                    continue;
                }
                let u = dx * cos_a - dy * sin_a + center;
                let v = dx * sin_a + dy * cos_a + center;
                if u < 0.0 || v < 0.0 || u >= max_coord || v >= max_coord {
                    out_bgra[dst_idx..dst_idx + 4].fill(0);
                    continue;
                }
                let mask = if dist_sq <= inner_r_sq {
                    1.0
                } else {
                    ((outer_r - dist_sq.sqrt()) * inv_aa).clamp(0.0, 1.0)
                };
                if mask <= 0.0 {
                    out_bgra[dst_idx..dst_idx + 4].fill(0);
                    continue;
                }
                let x0 = u as u32;
                let y0 = v as u32;
                let fx = u - x0 as f32;
                let fy = v - y0 as f32;
                let row0 = (y0 as usize) * stride;
                let row1 = row0 + stride;
                let i00 = row0 + (x0 as usize) * 4;
                let i10 = i00 + 4;
                let i01 = row1 + (x0 as usize) * 4;
                let i11 = i01 + 4;

                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;

                let r = src[i00] as f32 * w00
                    + src[i10] as f32 * w10
                    + src[i01] as f32 * w01
                    + src[i11] as f32 * w11;
                let g = src[i00 + 1] as f32 * w00
                    + src[i10 + 1] as f32 * w10
                    + src[i01 + 1] as f32 * w01
                    + src[i11 + 1] as f32 * w11;
                let b = src[i00 + 2] as f32 * w00
                    + src[i10 + 2] as f32 * w10
                    + src[i01 + 2] as f32 * w01
                    + src[i11 + 2] as f32 * w11;
                let a = src[i00 + 3] as f32 * w00
                    + src[i10 + 3] as f32 * w10
                    + src[i01 + 3] as f32 * w01
                    + src[i11 + 3] as f32 * w11;

                // `gpui_kit::DynamicTexture` / `RenderImage` expects BGRA byte order.
                out_bgra[dst_idx] = b.round().clamp(0.0, 255.0) as u8;
                out_bgra[dst_idx + 1] = g.round().clamp(0.0, 255.0) as u8;
                out_bgra[dst_idx + 2] = r.round().clamp(0.0, 255.0) as u8;
                out_bgra[dst_idx + 3] = (a * mask).round().clamp(0.0, 255.0) as u8;
            }
        }
        true
    }
}

#[cfg(windows)]
type ThumbResult = (Arc<Image>, Option<Arc<CoverBase>>, Option<MusicAccent>);

#[derive(Debug, Clone)]
pub struct MediaSnapshot {
    pub revision: u64,
    pub has_session: bool,
    pub status: PlaybackStatus,
    pub track: Option<TrackKey>,
    pub source_label: String,
    pub cover: Option<Arc<Image>>,
    /// Compact 56×56 square base for smooth real-time arbitrary-angle pill rotation.
    pub cover_base: Option<Arc<CoverBase>>,
    pub cover_id: u64,
    pub accent: Option<MusicAccent>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub can_seek: bool,
    /// Playback clock rate multiplier for smooth PLL drift convergence without rewinding.
    pub clock_rate: f64,
    /// Monotonic instant corresponding to `position_ms` for smooth interpolation.
    pub captured_at: Option<Instant>,
}

impl Default for MediaSnapshot {
    fn default() -> Self {
        Self {
            revision: 0,
            has_session: false,
            status: PlaybackStatus::default(),
            track: None,
            source_label: String::new(),
            cover: None,
            cover_base: None,
            cover_id: 0,
            accent: None,
            position_ms: 0,
            duration_ms: 0,
            can_seek: false,
            clock_rate: 1.0,
            captured_at: None,
        }
    }
}

impl MediaSnapshot {
    /// Returns the interpolated playback position in milliseconds at `now`.
    pub fn current_position_ms(&self, now: Instant) -> u64 {
        let base = if self.status == PlaybackStatus::Playing {
            let elapsed_ms = self
                .captured_at
                .map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f64() * 1000.0);
            let rate = if self.clock_rate.is_finite() && self.clock_rate > 0.1 {
                self.clock_rate
            } else {
                1.0
            };
            self.position_ms
                .saturating_add((elapsed_ms * rate).round() as u64)
        } else {
            self.position_ms
        };
        if self.duration_ms > 0 {
            base.min(self.duration_ms)
        } else {
            base
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq)]
struct TimelineDecision {
    use_pos: u64,
    next_rate: f64,
    should_emit: bool,
    record_raw: bool,
    zero_drop_streak: u8,
    behind_streak: u8,
    back_seek_streak: u8,
}

/// Guards against stale WinRT `LastUpdatedTime` when resuming from pause or auto-advancing tracks.
#[cfg(any(windows, test))]
#[allow(clippy::too_many_arguments)]
fn compute_effective_position_ms(
    status: PlaybackStatus,
    raw_base_pos: u64,
    raw_age: u64,
    duration_ms: u64,
    resumed_from_pause: bool,
    track_changed: bool,
    last_has_session: bool,
    last_raw_pos_ms: u64,
    last_raw_updated_100ns: i64,
    raw_updated_100ns: i64,
    last_pos_ms: u64,
) -> u64 {
    let ignore_age = status != PlaybackStatus::Playing
        || (resumed_from_pause
            && (raw_updated_100ns == last_raw_updated_100ns || raw_age > 2_500))
        || (last_has_session && track_changed && raw_base_pos == 0 && raw_age > 5_000);
    let eff_age = if ignore_age { 0 } else { raw_age };
    let mut adj = raw_base_pos.saturating_add(eff_age);
    if resumed_from_pause
        && eff_age == 0
        && raw_base_pos == last_raw_pos_ms
        && last_pos_ms >= raw_base_pos
        && last_pos_ms < raw_base_pos.saturating_add(1_200)
    {
        adj = last_pos_ms;
    }
    if duration_ms > 0 {
        adj.min(duration_ms)
    } else {
        adj
    }
}

/// Monotonic PLL stabilizer for steady playback: absorbs Apple Music's 1-second SMTC
/// quantization without ever rewinding `use_pos` on minor/moderate negative diffs.
#[cfg(any(windows, test))]
#[allow(clippy::too_many_arguments)]
fn stabilize_steady_timeline(
    predicted_ms: u64,
    position_ms: u64,
    raw_base_pos: u64,
    last_raw_pos_ms: u64,
    raw_unchanged: bool,
    is_apple_music: bool,
    last_clock_rate: f64,
    zero_drop_streak: u8,
    behind_streak: u8,
    back_seek_streak: u8,
) -> TimelineDecision {
    let bogus_zero_drop = is_apple_music && predicted_ms > 5_000 && position_ms == 0;
    let next_zero_streak = if bogus_zero_drop {
        zero_drop_streak.saturating_add(1)
    } else {
        0
    };
    let ignore_sample =
        (is_apple_music && raw_unchanged) || (bogus_zero_drop && next_zero_streak < 2);
    if ignore_sample {
        return TimelineDecision {
            use_pos: predicted_ms,
            next_rate: last_clock_rate,
            should_emit: false,
            record_raw: false,
            zero_drop_streak: next_zero_streak,
            behind_streak,
            back_seek_streak,
        };
    }

    let signed_diff = position_ms as i64 - predicted_ms as i64;
    if signed_diff >= 2_500 {
        // Genuine forward seek.
        TimelineDecision {
            use_pos: position_ms,
            next_rate: 1.0,
            should_emit: true,
            record_raw: true,
            zero_drop_streak: 0,
            behind_streak: 0,
            back_seek_streak: 0,
        }
    } else if signed_diff <= -2_500 {
        // Possible backward seek: require raw base drop OR 2 distinct ticks.
        let next_back = if raw_unchanged {
            back_seek_streak
        } else {
            back_seek_streak.saturating_add(1)
        };
        if raw_base_pos < last_raw_pos_ms || next_back >= 2 {
            TimelineDecision {
                use_pos: position_ms,
                next_rate: 1.0,
                should_emit: true,
                record_raw: true,
                zero_drop_streak: 0,
                behind_streak: 0,
                back_seek_streak: 0,
            }
        } else {
            TimelineDecision {
                use_pos: predicted_ms,
                next_rate: last_clock_rate,
                should_emit: false,
                record_raw: false,
                zero_drop_streak: 0,
                behind_streak: 0,
                back_seek_streak: next_back,
            }
        }
    } else if signed_diff >= 250 {
        // Moderate forward drift: smoothly speed up without jumping.
        let next_rate = (1.0 + signed_diff as f64 / 4_000.0).clamp(1.06, 1.25);
        TimelineDecision {
            use_pos: predicted_ms,
            next_rate,
            should_emit: (next_rate - last_clock_rate).abs() > 0.02,
            record_raw: true,
            zero_drop_streak: 0,
            behind_streak: 0,
            back_seek_streak: 0,
        }
    } else if signed_diff > -1_100 {
        // Apple Music 1s integer quantization window & normal jitter: hold steady at 1.0x.
        TimelineDecision {
            use_pos: predicted_ms,
            next_rate: 1.0,
            should_emit: (last_clock_rate - 1.0).abs() > 0.01,
            record_raw: true,
            zero_drop_streak: 0,
            behind_streak: 0,
            back_seek_streak: 0,
        }
    } else {
        // Moderate backward drift (-2500 < signed_diff <= -1100): never rewind `use_pos`.
        let next_behind = if raw_unchanged {
            behind_streak
        } else {
            behind_streak.saturating_add(1)
        };
        let next_rate = if next_behind >= 2 { 0.85 } else { 1.0 };
        TimelineDecision {
            use_pos: predicted_ms,
            next_rate,
            should_emit: (last_clock_rate - next_rate).abs() > 0.01,
            record_raw: true,
            zero_drop_streak: 0,
            behind_streak: next_behind,
            back_seek_streak: 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum MediaCommand {
    PlayPause,
    Prev,
    Next,
    SeekMs(u64),
}

pub struct MediaHandle {
    shared: Arc<Mutex<MediaSnapshot>>,
    cmd_tx: mpsc::Sender<MediaCommand>,
}

impl MediaHandle {
    pub fn spawn() -> Self {
        let shared = Arc::new(Mutex::new(MediaSnapshot::default()));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let worker_shared = shared.clone();

        #[cfg(windows)]
        std::thread::Builder::new()
            .name("agy-island-smtc".to_string())
            .spawn(move || win::run_worker(worker_shared, cmd_rx))
            .ok();

        #[cfg(not(windows))]
        let _ = (worker_shared, cmd_rx);

        Self { shared, cmd_tx }
    }

    pub fn snapshot(&self) -> MediaSnapshot {
        self.shared
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn send(&self, cmd: MediaCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
}

/// Detect image format from magic header bytes so GPUI decodes PNG/JPEG/WebP/GIF/BMP accurately.
pub fn sniff_image_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.len() >= 8 && bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(ImageFormat::Png)
    } else if bytes.len() >= 3 && bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::Webp)
    } else if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        Some(ImageFormat::Gif)
    } else if bytes.len() >= 2 && bytes.starts_with(b"BM") {
        Some(ImageFormat::Bmp)
    } else {
        None
    }
}

/// Human-friendly short label for common Windows SMTC `SourceAppUserModelId` values.
pub fn friendly_source_label(app_id: &str) -> String {
    let lower = app_id.to_ascii_lowercase();
    if lower.contains("cloudmusic") || lower.contains("netease") {
        "网易云音乐".to_string()
    } else if lower.contains("qqmusic") {
        "QQ 音乐".to_string()
    } else if lower.contains("kugou") {
        "酷狗音乐".to_string()
    } else if lower.contains("kuwo") {
        "酷我音乐".to_string()
    } else if lower.contains("sodamusic") || lower.contains("soda") {
        "汽水音乐".to_string()
    } else if lower.contains("spotify") {
        "Spotify".to_string()
    } else if lower.contains("applemusic") || lower.contains("itunes") {
        "Apple Music".to_string()
    } else if lower.contains("bilibili") {
        "哔哩哔哩".to_string()
    } else if lower.contains("potplayer") {
        "PotPlayer".to_string()
    } else if lower.contains("vlc") {
        "VLC".to_string()
    } else if lower.contains("chrome") {
        "Chrome".to_string()
    } else if lower.contains("msedge") || lower.contains("edge") {
        "Edge".to_string()
    } else if lower.contains("firefox") {
        "Firefox".to_string()
    } else if lower.contains("foobar") {
        "foobar2000".to_string()
    } else if lower.contains("lx-music") {
        "LX Music".to_string()
    } else {
        let base = app_id
            .rsplit(['\\', '/', '!'])
            .next()
            .unwrap_or(app_id)
            .trim();
        let trimmed = base.strip_suffix(".exe").unwrap_or(base);
        let trimmed = trimmed.strip_suffix(".EXE").unwrap_or(trimmed);
        if trimmed.is_empty() {
            "媒体".to_string()
        } else {
            trimmed.chars().take(14).collect()
        }
    }
}

/// Convert WinRT `TimeSpan` (100 ns ticks) delta `(value - start)` to milliseconds.
pub fn ticks_to_ms(ticks: i64, start_ticks: i64) -> u64 {
    let delta = ticks.saturating_sub(start_ticks).max(0);
    (delta / 10_000) as u64
}

/// Convert milliseconds to WinRT `TimeSpan` (100 ns ticks) offset from `start_ticks`.
pub fn ms_to_ticks(ms: u64, start_ticks: i64) -> i64 {
    let offset = (ms.min(i64::MAX as u64 / 10_000)) as i64 * 10_000;
    start_ticks.saturating_add(offset)
}

/// Compute elapsed ms since a WinRT `DateTime::UniversalTime` (100 ns since 1601-01-01 UTC),
/// clamped to `[0, 3_600_000]` so songs longer than 60s never reset back to 0 when a player
/// updates `LastUpdatedTime` infrequently.
pub fn winrt_age_ms(last_updated_100ns: i64, now_unix_ms: i64) -> u64 {
    const UNIX_EPOCH_IN_FILETIME_MS: i64 = 11_644_473_600_000;
    const MAX_REASONABLE_AGE_MS: i64 = 3_600_000;
    if last_updated_100ns <= 0 {
        return 0;
    }
    let updated_ms = last_updated_100ns / 10_000;
    let now_filetime_ms = now_unix_ms.saturating_add(UNIX_EPOCH_IN_FILETIME_MS);
    let age = now_filetime_ms.saturating_sub(updated_ms);
    if (0..=MAX_REASONABLE_AGE_MS).contains(&age) {
        age as u64
    } else {
        0
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use windows::{
        Foundation::{EventRegistrationToken, TypedEventHandler},
        Media::Control::{
            GlobalSystemMediaTransportControlsSession as Session,
            GlobalSystemMediaTransportControlsSessionManager as SessionManager,
            GlobalSystemMediaTransportControlsSessionPlaybackStatus as WinPlaybackStatus,
        },
        Storage::Streams::DataReader,
        Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED},
    };

    const POLL_IDLE: Duration = Duration::from_millis(450);
    const POLL_ACTIVE: Duration = Duration::from_millis(250);
    const MAX_COVER_BYTES: u64 = 8 * 1024 * 1024;
    const COVER_RETRY_INTERVAL: Duration = Duration::from_secs(2);

    fn now_unix_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64)
    }

    fn map_status(s: WinPlaybackStatus) -> PlaybackStatus {
        match s {
            WinPlaybackStatus::Playing => PlaybackStatus::Playing,
            WinPlaybackStatus::Paused => PlaybackStatus::Paused,
            _ => PlaybackStatus::Stopped,
        }
    }

    fn pick_best_session(mgr: &SessionManager) -> Option<Session> {
        let current = mgr.GetCurrentSession().ok();
        if let Some(ref sess) = current {
            if let Ok(info) = sess.GetPlaybackInfo() {
                if let Ok(status) = info.PlaybackStatus() {
                    if status == WinPlaybackStatus::Playing {
                        return current;
                    }
                }
            }
        }
        // Prefer any actively Playing session over a Paused "current" session.
        if let Ok(list) = mgr.GetSessions() {
            let count = list.Size().unwrap_or(0);
            for i in 0..count {
                if let Ok(sess) = list.GetAt(i) {
                    if let Ok(info) = sess.GetPlaybackInfo() {
                        if matches!(info.PlaybackStatus(), Ok(WinPlaybackStatus::Playing)) {
                            return Some(sess);
                        }
                    }
                }
            }
        }
        current
    }

    fn read_thumbnail_image(
        props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties,
    ) -> Option<ThumbResult> {
        let thumb_ref = props.Thumbnail().ok()?;
        let stream = thumb_ref.OpenReadAsync().ok()?.get().ok()?;
        let size = stream.Size().ok()?;
        if size == 0 || size > MAX_COVER_BYTES {
            return None;
        }
        let reader = DataReader::CreateDataReader(&stream).ok()?;
        let loaded = reader.LoadAsync(size as u32).ok()?.get().ok()?;
        if loaded == 0 {
            return None;
        }
        let mut buf = vec![0u8; loaded as usize];
        reader.ReadBytes(&mut buf).ok()?;
        let fmt = sniff_image_format(&buf)?;
        let accent = extract_accent_from_encoded(&buf);
        let base = build_cover_base(&buf).map(Arc::new);
        Some((Arc::new(Image::from_bytes(fmt, buf)), base, accent))
    }

    fn handle_command(mgr: &SessionManager, cmd: MediaCommand) {
        let Some(sess) = pick_best_session(mgr) else {
            return;
        };
        match cmd {
            MediaCommand::PlayPause => {
                if let Ok(op) = sess.TryTogglePlayPauseAsync() {
                    let _ = op.get();
                }
            }
            MediaCommand::Prev => {
                if let Ok(op) = sess.TrySkipPreviousAsync() {
                    let _ = op.get();
                }
            }
            MediaCommand::Next => {
                if let Ok(op) = sess.TrySkipNextAsync() {
                    let _ = op.get();
                }
            }
            MediaCommand::SeekMs(target_ms) => {
                let start_ticks = sess
                    .GetTimelineProperties()
                    .and_then(|tl| tl.StartTime())
                    .map_or(0, |t| t.Duration);
                let target_ticks = ms_to_ticks(target_ms, start_ticks);
                if let Ok(op) = sess.TryChangePlaybackPositionAsync(target_ticks) {
                    let _ = op.get();
                }
            }
        }
    }

    pub fn run_worker(shared: Arc<Mutex<MediaSnapshot>>, cmd_rx: mpsc::Receiver<MediaCommand>) {
        // Initialize WinRT as multithreaded on this dedicated worker thread.
        // Ignore RPC_E_CHANGED_MODE if already initialized.
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
        }

        let mut manager: Option<SessionManager> = None;
        let mut last_track_id = String::new();
        let mut cached_cover: Option<Arc<Image>> = None;
        let mut cached_base: Option<Arc<CoverBase>> = None;
        let mut cached_cover_id: u64 = 0;
        let mut cached_accent: Option<MusicAccent> = None;
        let mut last_cover_try = Instant::now() - COVER_RETRY_INTERVAL;
        let mut revision: u64 = 0;
        let mut last_status = PlaybackStatus::Stopped;
        let mut last_pos_ms: u64 = 0;
        let mut last_pos_at: Option<Instant> = None;
        let mut last_dur_ms: u64 = 0;
        let mut last_has_session = false;
        let mut last_raw_pos_ms: u64 = 0;
        let mut last_raw_updated_100ns: i64 = 0;
        let mut last_clock_rate: f64 = 1.0;
        let mut zero_drop_streak: u8 = 0;
        let mut behind_streak: u8 = 0;
        let mut back_seek_streak: u8 = 0;
        let mut subscribed_app = String::new();
        let mut sub_timeline_tok: Option<EventRegistrationToken> = None;
        let mut sub_playback_tok: Option<EventRegistrationToken> = None;
        let mut sub_session: Option<Session> = None;
        let event_dirty = Arc::new(AtomicBool::new(false));

        loop {
            if manager.is_none() {
                manager = SessionManager::RequestAsync()
                    .ok()
                    .and_then(|op| op.get().ok());
            }

            let mut user_cmd_refresh = false;
            while let Ok(cmd) = cmd_rx.try_recv() {
                if let Some(ref mgr) = manager {
                    handle_command(mgr, cmd);
                    user_cmd_refresh = true;
                }
            }

            let wait = if last_status == PlaybackStatus::Playing {
                POLL_ACTIVE
            } else {
                POLL_IDLE
            };

            let mut next_snap: Option<MediaSnapshot> = None;
            let mut active_now = false;
            let _event_triggered = event_dirty.swap(false, Ordering::AcqRel);

            if let Some(ref mgr) = manager {
                if let Some(sess) = pick_best_session(mgr) {
                    let status = sess
                        .GetPlaybackInfo()
                        .and_then(|i| i.PlaybackStatus())
                        .map(map_status)
                        .unwrap_or(PlaybackStatus::Stopped);
                    let can_seek = sess
                        .GetPlaybackInfo()
                        .and_then(|i| i.Controls())
                        .and_then(|c| c.IsPlaybackPositionEnabled())
                        .unwrap_or(false);
                    let source_app = sess
                        .SourceAppUserModelId()
                        .map(|s| s.to_string_lossy())
                        .unwrap_or_default();

                    if source_app != subscribed_app {
                        if let Some(old) = sub_session.take() {
                            if let Some(tok) = sub_timeline_tok.take() {
                                let _ = old.RemoveTimelinePropertiesChanged(tok);
                            }
                            if let Some(tok) = sub_playback_tok.take() {
                                let _ = old.RemovePlaybackInfoChanged(tok);
                            }
                        }
                        subscribed_app = source_app.clone();
                        let flag_tl = event_dirty.clone();
                        if let Ok(tok) = sess.TimelinePropertiesChanged(&TypedEventHandler::new(
                            move |_, _| {
                                flag_tl.store(true, Ordering::Release);
                                Ok(())
                            },
                        )) {
                            sub_timeline_tok = Some(tok);
                        }
                        let flag_pb = event_dirty.clone();
                        if let Ok(tok) = sess.PlaybackInfoChanged(&TypedEventHandler::new(
                            move |_, _| {
                                flag_pb.store(true, Ordering::Release);
                                Ok(())
                            },
                        )) {
                            sub_playback_tok = Some(tok);
                        }
                        sub_session = Some(sess.clone());
                    }
                    let props = sess
                        .TryGetMediaPropertiesAsync()
                        .ok()
                        .and_then(|op| op.get().ok());

                    let (title, artist, album) = match props.as_ref() {
                        Some(p) => {
                            let t = p.Title().map(|s| s.to_string_lossy()).unwrap_or_default();
                            let a = p.Artist().map(|s| s.to_string_lossy()).unwrap_or_default();
                            let al = p
                                .AlbumTitle()
                                .map(|s| s.to_string_lossy())
                                .unwrap_or_default();
                            (t.trim().to_string(), a.trim().to_string(), al.trim().to_string())
                        }
                        None => (String::new(), String::new(), String::new()),
                    };

                    let track = TrackKey {
                        title,
                        artist,
                        album,
                        source_app: source_app.clone(),
                    };

                    if track.is_valid() {
                        active_now = status == PlaybackStatus::Playing;
                        let track_id = track.display_id();
                        let track_changed = track_id != last_track_id;
                        if track_changed {
                            last_track_id = track_id;
                            cached_cover = None;
                            cached_base = None;
                            cached_cover_id = 0;
                            cached_accent = None;
                            last_pos_at = None;
                            last_clock_rate = 1.0;
                            zero_drop_streak = 0;
                            behind_streak = 0;
                            back_seek_streak = 0;
                            last_cover_try = Instant::now() - COVER_RETRY_INTERVAL;
                        }

                        if cached_cover.is_none()
                            && last_cover_try.elapsed() >= COVER_RETRY_INTERVAL
                        {
                            last_cover_try = Instant::now();
                            if let Some(ref p) = props {
                                if let Some((img, base, accent)) = read_thumbnail_image(p) {
                                    cached_cover_id = img.id();
                                    cached_cover = Some(img);
                                    cached_base = base;
                                    cached_accent = accent;
                                }
                            }
                        }

                        let is_apple_music = source_app.to_ascii_lowercase().contains("applemusic");
                        let resumed_from_pause = status == PlaybackStatus::Playing
                            && last_status == PlaybackStatus::Paused
                            && !track_changed;
                        let (raw_base_pos, raw_updated_100ns, position_ms, duration_ms) =
                            match sess.GetTimelineProperties() {
                                Ok(tl) => {
                                    let start = tl.StartTime().map_or(0, |t| t.Duration);
                                    let end = tl.EndTime().map_or(0, |t| t.Duration);
                                    let pos = tl.Position().map_or(0, |t| t.Duration);
                                    let base_pos = ticks_to_ms(pos, start);
                                    let dur = ticks_to_ms(end, start);
                                    let updated_100ns = tl
                                        .LastUpdatedTime()
                                        .map_or(0, |dt| dt.UniversalTime);
                                    let raw_age = if status == PlaybackStatus::Playing {
                                        winrt_age_ms(updated_100ns, now_unix_ms())
                                    } else {
                                        0
                                    };
                                    let eff_pos = compute_effective_position_ms(
                                        status,
                                        base_pos,
                                        raw_age,
                                        dur,
                                        resumed_from_pause,
                                        track_changed,
                                        last_has_session,
                                        last_raw_pos_ms,
                                        last_raw_updated_100ns,
                                        updated_100ns,
                                        last_pos_ms,
                                    );
                                    (base_pos, updated_100ns, eff_pos, dur)
                                }
                                Err(_) => (0, 0, 0, 0),
                            };

                        // Monotonic PLL timeline stabilizer:
                        // - WinRT `TimelinePropertiesChanged` never sets `user_cmd_refresh`, so
                        //   quantized Apple Music heartbeats cannot force backward snaps.
                        // - Absorbs 1s integer quantization without rewinding; uses gentle rate
                        //   steering (`0.85x`..`1.25x`) for moderate drift and snaps on genuine seeks.
                        let now_inst = Instant::now();
                        let steady_play = status == PlaybackStatus::Playing
                            && last_status == PlaybackStatus::Playing
                            && !track_changed;
                        let predicted_ms = if steady_play {
                            last_pos_at
                                .map(|t| {
                                    let elapsed_ms =
                                        now_inst.saturating_duration_since(t).as_secs_f64() * 1000.0;
                                    last_pos_ms
                                        .saturating_add((elapsed_ms * last_clock_rate).round() as u64)
                                })
                                .unwrap_or(position_ms)
                        } else {
                            position_ms
                        };
                        let raw_unchanged = steady_play
                            && raw_base_pos == last_raw_pos_ms
                            && raw_updated_100ns == last_raw_updated_100ns;
                        let decision = if steady_play && !user_cmd_refresh {
                            stabilize_steady_timeline(
                                predicted_ms,
                                position_ms,
                                raw_base_pos,
                                last_raw_pos_ms,
                                raw_unchanged,
                                is_apple_music,
                                last_clock_rate,
                                zero_drop_streak,
                                behind_streak,
                                back_seek_streak,
                            )
                        } else {
                            TimelineDecision {
                                use_pos: position_ms,
                                next_rate: 1.0,
                                should_emit: true,
                                record_raw: true,
                                zero_drop_streak: 0,
                                behind_streak: 0,
                                back_seek_streak: 0,
                            }
                        };
                        zero_drop_streak = decision.zero_drop_streak;
                        behind_streak = decision.behind_streak;
                        back_seek_streak = decision.back_seek_streak;

                        let changed = user_cmd_refresh
                            || !last_has_session
                            || track_changed
                            || status != last_status
                            || duration_ms != last_dur_ms
                            || decision.should_emit
                            || (status != PlaybackStatus::Playing && position_ms != last_pos_ms)
                            || (cached_cover.is_some()
                                && shared
                                    .lock()
                                    .map(|s| s.cover_id != cached_cover_id)
                                    .unwrap_or(false));

                        if changed {
                            if decision.record_raw {
                                last_raw_pos_ms = raw_base_pos;
                                last_raw_updated_100ns = raw_updated_100ns;
                            }
                            last_clock_rate = if status == PlaybackStatus::Playing {
                                decision.next_rate
                            } else {
                                1.0
                            };
                            revision = revision.wrapping_add(1);
                            last_status = status;
                            last_pos_ms = decision.use_pos;
                            last_pos_at = Some(now_inst);
                            last_dur_ms = duration_ms;
                            last_has_session = true;
                            next_snap = Some(MediaSnapshot {
                                revision,
                                has_session: true,
                                status,
                                track: Some(track),
                                source_label: friendly_source_label(&source_app),
                                cover: cached_cover.clone(),
                                cover_base: cached_base.clone(),
                                cover_id: cached_cover_id,
                                accent: cached_accent,
                                position_ms: decision.use_pos,
                                duration_ms,
                                can_seek,
                                clock_rate: last_clock_rate,
                                captured_at: Some(now_inst),
                            });
                        }
                    } else if last_has_session {
                        last_track_id.clear();
                        cached_cover = None;
                        cached_base = None;
                        cached_cover_id = 0;
                        cached_accent = None;
                        last_status = PlaybackStatus::Stopped;
                        last_has_session = false;
                        last_pos_ms = 0;
                        last_pos_at = None;
                        last_dur_ms = 0;
                        last_clock_rate = 1.0;
                        zero_drop_streak = 0;
                        behind_streak = 0;
                        back_seek_streak = 0;
                        revision = revision.wrapping_add(1);
                        next_snap = Some(MediaSnapshot {
                            revision,
                            ..MediaSnapshot::default()
                        });
                    }
                } else if last_has_session {
                    last_track_id.clear();
                    cached_cover = None;
                    cached_base = None;
                    cached_cover_id = 0;
                    cached_accent = None;
                    last_status = PlaybackStatus::Stopped;
                    last_has_session = false;
                    last_pos_ms = 0;
                    last_pos_at = None;
                    last_dur_ms = 0;
                    last_clock_rate = 1.0;
                    zero_drop_streak = 0;
                    behind_streak = 0;
                    back_seek_streak = 0;
                    revision = revision.wrapping_add(1);
                    next_snap = Some(MediaSnapshot {
                        revision,
                        ..MediaSnapshot::default()
                    });
                }
            }

            if let Some(snap) = next_snap {
                if let Ok(mut guard) = shared.lock() {
                    *guard = snap;
                }
            }

            // Sleep or wake promptly on user transport command.
            let sleep_dur = if active_now { POLL_ACTIVE } else { wait };
            if let Ok(cmd) = cmd_rx.recv_timeout(sleep_dur) {
                if let Some(ref mgr) = manager {
                    handle_command(mgr, cmd);
                    // Short pause so the player updates SMTC state before our next read.
                    std::thread::sleep(Duration::from_millis(80));
                }
            }
        }
    }
}

/// Decode and center-crop an encoded cover image into a compact 56×56 RGBA base
/// for smooth real-time arbitrary-angle circular rotation at native display refresh rate.
#[cfg(windows)]
fn build_cover_base(bytes: &[u8]) -> Option<CoverBase> {
    const SIZE: u32 = 56;

    let decoded = image::load_from_memory(bytes).ok()?;
    let (dw, dh) = (decoded.width(), decoded.height());
    let side = dw.min(dh).max(1);
    let sx = (dw - side) / 2;
    let sy = (dh - side) / 2;
    let cropped = decoded.crop_imm(sx, sy, side, side);
    let base = cropped
        .resize_exact(SIZE, SIZE, image::imageops::FilterType::Triangle)
        .to_rgba8();
    Some(CoverBase {
        size: SIZE,
        rgba: base.into_raw(),
    })
}

/// Decode and downsample an encoded cover image to 32×32 RGBA, then extract a restrained accent pair.
pub fn extract_accent_from_encoded(bytes: &[u8]) -> Option<MusicAccent> {
    let decoded = image::load_from_memory(bytes).ok()?;
    let small = decoded
        .resize_exact(32, 32, image::imageops::FilterType::Triangle)
        .to_rgba8();
    extract_music_accent(small.as_raw())
}

/// 12-hue-bucket saturation-weighted dominant color extraction with anti-neon guardrails.
/// Returns `None` for grayscale/monochrome covers so callers fall back to `theme.win_accent`.
pub fn extract_music_accent(rgba_pixels: &[u8]) -> Option<MusicAccent> {
    let mut bucket_w = [0.0_f32; 12];
    let mut bucket_rgb = [[0.0_f32; 3]; 12];
    let mut valid_pixels = 0_usize;

    for px in rgba_pixels.as_chunks::<4>().0 {
        if px[3] < 180 {
            continue;
        }
        let r = px[0] as f32 / 255.0;
        let g = px[1] as f32 / 255.0;
        let b = px[2] as f32 / 255.0;
        let (h, s, l) = rgb_to_hsl(r, g, b);
        if !(0.14..=0.88).contains(&l) || s < 0.18 {
            continue;
        }
        let weight = s * (1.0 - (l - 0.5).abs() * 1.4).max(0.15);
        let idx = ((h / 30.0) as usize).min(11);
        bucket_w[idx] += weight;
        bucket_rgb[idx][0] += r * weight;
        bucket_rgb[idx][1] += g * weight;
        bucket_rgb[idx][2] += b * weight;
        valid_pixels += 1;
    }

    if valid_pixels < 16 {
        return None;
    }
    let best = (0..12).max_by(|&a, &b| bucket_w[a].total_cmp(&bucket_w[b]))?;
    let w = bucket_w[best];
    if w <= 1e-4 {
        return None;
    }

    let (h, raw_s, _) = rgb_to_hsl(
        bucket_rgb[best][0] / w,
        bucket_rgb[best][1] / w,
        bucket_rgb[best][2] / w,
    );
    // Anti-"AI neon" guardrail: dampen oversaturated purple/magenta hues.
    let neon_cap: f32 = if (255.0..=305.0).contains(&h) {
        0.50
    } else {
        0.66
    };

    Some(MusicAccent {
        dark: Hsla {
            h: h / 360.0,
            s: raw_s.clamp(0.32, neon_cap.min(0.62)),
            l: 0.64,
            a: 1.0,
        },
        light: Hsla {
            h: h / 360.0,
            s: raw_s.clamp(0.38, neon_cap),
            l: 0.41,
            a: 1.0,
        },
    })
}

fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d <= 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min).max(1e-6)
    } else {
        d / (max + min).max(1e-6)
    };
    let h = if (max - r).abs() <= 1e-6 {
        ((g - b) / d).rem_euclid(6.0)
    } else if (max - g).abs() <= 1e-6 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } * 60.0;
    (h.rem_euclid(360.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_clamped_accent_and_skips_grayscale() {
        let gray = [128_u8, 128, 128, 255].repeat(32);
        assert!(extract_music_accent(&gray).is_none());

        let amber = [224_u8, 142, 104, 255].repeat(32);
        let acc = extract_music_accent(&amber).expect("amber accent");
        assert!((acc.dark.l - 0.64).abs() < 1e-4);
        assert!((acc.light.l - 0.41).abs() < 1e-4);
        assert!(acc.dark.s <= 0.62 && acc.dark.s >= 0.32);

        // Saturated neon violet should be capped at <= 0.50.
        let neon = [180_u8, 40, 255, 255].repeat(32);
        let cap = extract_music_accent(&neon).expect("capped violet");
        assert!(cap.dark.s <= 0.50 + 1e-4);
        assert!(cap.light.s <= 0.50 + 1e-4);
    }

    #[test]
    fn sniffs_common_cover_formats() {
        assert_eq!(
            sniff_image_format(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0]),
            Some(ImageFormat::Png)
        );
        assert_eq!(
            sniff_image_format(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some(ImageFormat::Jpeg)
        );
        assert_eq!(
            sniff_image_format(b"RIFF\x00\x00\x00\x00WEBPVP8 "),
            Some(ImageFormat::Webp)
        );
        assert_eq!(sniff_image_format(b"GIF89a\x01\x00"), Some(ImageFormat::Gif));
        assert_eq!(sniff_image_format(b"BM\x00\x00"), Some(ImageFormat::Bmp));
        assert_eq!(sniff_image_format(b"nope"), None);
    }

    #[test]
    fn maps_friendly_source_labels() {
        assert_eq!(friendly_source_label("cloudmusic.exe"), "网易云音乐");
        assert_eq!(friendly_source_label("QQMusic.exe"), "QQ 音乐");
        assert_eq!(
            friendly_source_label("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"),
            "Spotify"
        );
        assert_eq!(
            friendly_source_label("C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"),
            "Chrome"
        );
    }

    #[test]
    fn converts_winrt_ticks_and_clamps_age() {
        // 1 second = 10_000_000 (100 ns) ticks.
        assert_eq!(ticks_to_ms(25_000_000, 10_000_000), 1_500);
        assert_eq!(ms_to_ticks(1_500, 10_000_000), 25_000_000);
        let now_unix_ms = 1_700_000_000_000_i64;
        let filetime_ms = now_unix_ms + 11_644_473_600_000_i64;
        // 3 seconds ago.
        assert_eq!(winrt_age_ms((filetime_ms - 3_000) * 10_000, now_unix_ms), 3_000);
        // 3 minutes ago (songs > 60s must NOT reset back to 0).
        assert_eq!(winrt_age_ms((filetime_ms - 180_000) * 10_000, now_unix_ms), 180_000);
        // Bogus > 1 hour ago -> clamped to 0.
        assert_eq!(winrt_age_ms((filetime_ms - 4_000_000) * 10_000, now_unix_ms), 0);
        // Future timestamp -> clamped to 0.
        assert_eq!(winrt_age_ms((filetime_ms + 5_000) * 10_000, now_unix_ms), 0);
    }

    #[test]
    fn renders_rotated_cover_into_reusable_bgra_buffer() {
        let sz = 16_u32;
        let base = CoverBase {
            size: sz,
            rgba: [220_u8, 120, 40, 255].repeat((sz * sz) as usize),
        };
        let mut buf = Vec::new();
        assert!(base.render_rotated_into(0.0, &mut buf));
        let ptr0 = buf.as_ptr();
        assert_eq!(buf.len(), (sz * sz * 4) as usize);
        // Corner pixel must be transparent.
        assert_eq!(buf[3], 0);
        // Center pixel must be opaque and BGRA-ordered (b=40, g=120, r=220).
        let center_idx = (((sz / 2) * sz + (sz / 2)) * 4) as usize;
        assert_eq!(buf[center_idx], 40);
        assert_eq!(buf[center_idx + 1], 120);
        assert_eq!(buf[center_idx + 2], 220);
        assert_eq!(buf[center_idx + 3], 255);
        // Second render must reuse exact buffer allocation.
        assert!(base.render_rotated_into(1.23, &mut buf));
        assert_eq!(buf.as_ptr(), ptr0);
    }

    #[test]
    fn stabilizer_prevents_apple_music_rewind_and_handles_seeks() {
        // 1. Quantized Apple Music heartbeat (predicted=17880ms, reported=17000ms) never rewinds.
        let d_quant = stabilize_steady_timeline(
            17_880, 17_000, 17_000, 16_000, false, true, 1.0, 0, 0, 0,
        );
        assert_eq!(d_quant.use_pos, 17_880);
        assert!((d_quant.next_rate - 1.0).abs() < 1e-6);
        assert!(!d_quant.should_emit);

        // 2. Stale pause/resume (age=107_000ms) must NOT jump forward by +107s or truncate to 85s.
        let eff_resume = compute_effective_position_ms(
            PlaybackStatus::Playing,
            85_000,
            107_000,
            217_000,
            true,
            false,
            true,
            85_000,
            100,
            100,
            85_600,
        );
        assert_eq!(eff_resume, 85_600);

        // 3. Auto-advance track with stale LastUpdatedTime starts at 0ms.
        let eff_track = compute_effective_position_ms(
            PlaybackStatus::Playing,
            0,
            50_000,
            200_000,
            false,
            true,
            true,
            190_000,
            100,
            100,
            190_000,
        );
        assert_eq!(eff_track, 0);

        // 4. Genuine backward seek (-15_000ms with lower raw_base_pos) snaps cleanly.
        let d_back = stabilize_steady_timeline(
            60_000, 45_000, 45_000, 59_000, false, true, 1.0, 0, 0, 0,
        );
        assert_eq!(d_back.use_pos, 45_000);
        assert!(d_back.should_emit);
        assert!((d_back.next_rate - 1.0).abs() < 1e-6);

        // 5. Genuine forward seek (+15_000ms) snaps cleanly.
        let d_fwd = stabilize_steady_timeline(
            60_000, 75_000, 75_000, 59_000, false, true, 1.0, 0, 0, 0,
        );
        assert_eq!(d_fwd.use_pos, 75_000);
        assert!(d_fwd.should_emit);

        // 6. Moderate forward drift (+700ms) steers rate > 1.0 without jumping.
        let d_catch = stabilize_steady_timeline(
            30_000, 30_700, 30_000, 29_000, false, true, 1.0, 0, 0, 0,
        );
        assert_eq!(d_catch.use_pos, 30_000);
        assert!(d_catch.next_rate > 1.06 && d_catch.next_rate <= 1.25);
        assert!(d_catch.should_emit);

        // 7. Persistent moderate backward drift (-1500ms x 2 distinct ticks) slows to 0.85x, NEVER rewinds.
        let d_b1 = stabilize_steady_timeline(
            30_000, 28_500, 28_000, 29_000, false, true, 1.0, 0, 0, 0,
        );
        assert_eq!(d_b1.use_pos, 30_000);
        assert!((d_b1.next_rate - 1.0).abs() < 1e-6);
        assert_eq!(d_b1.behind_streak, 1);

        let d_b2 = stabilize_steady_timeline(
            30_250, 28_750, 28_500, 28_000, false, true, 1.0, 0, d_b1.behind_streak, 0,
        );
        assert_eq!(d_b2.use_pos, 30_250);
        assert!((d_b2.next_rate - 0.85).abs() < 1e-6);
        assert!(d_b2.should_emit);
    }

    #[test]
    fn interpolates_position_only_while_playing() {
        let start = Instant::now();
        let snap = MediaSnapshot {
            status: PlaybackStatus::Playing,
            position_ms: 10_000,
            duration_ms: 12_000,
            captured_at: Some(start),
            ..MediaSnapshot::default()
        };
        assert_eq!(
            snap.current_position_ms(start + std::time::Duration::from_millis(1_200)),
            11_200
        );
        assert_eq!(
            snap.current_position_ms(start + std::time::Duration::from_millis(5_000)),
            12_000
        );
        let paused = MediaSnapshot {
            status: PlaybackStatus::Paused,
            ..snap
        };
        assert_eq!(
            paused.current_position_ms(start + std::time::Duration::from_millis(5_000)),
            10_000
        );
    }
}
