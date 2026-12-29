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

/// Shared list of pre-rotated circular cover frames for pill vinyl spin.
pub type CoverFrames = Arc<Vec<Arc<Image>>>;

#[cfg(windows)]
type ThumbResult = (Arc<Image>, Option<CoverFrames>, Option<MusicAccent>);

#[derive(Debug, Clone, Default)]
pub struct MediaSnapshot {
    pub revision: u64,
    pub has_session: bool,
    pub status: PlaybackStatus,
    pub track: Option<TrackKey>,
    pub source_label: String,
    pub cover: Option<Arc<Image>>,
    /// Pre-rotated circular frames for smooth vinyl spin inside the collapsed pill.
    pub cover_frames: Option<CoverFrames>,
    pub cover_id: u64,
    pub accent: Option<MusicAccent>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub can_seek: bool,
    /// Monotonic instant corresponding to `position_ms` for smooth interpolation.
    pub captured_at: Option<Instant>,
}

impl MediaSnapshot {
    /// Returns the interpolated playback position in milliseconds at `now`.
    pub fn current_position_ms(&self, now: Instant) -> u64 {
        let base = if self.status == PlaybackStatus::Playing {
            let elapsed = self
                .captured_at
                .map_or(0, |t| now.saturating_duration_since(t).as_millis() as u64);
            self.position_ms.saturating_add(elapsed)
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
/// clamped to `[0, 60_000]` so stale/bogus timestamps from buggy players never overshoot.
pub fn winrt_age_ms(last_updated_100ns: i64, now_unix_ms: i64) -> u64 {
    const UNIX_EPOCH_IN_FILETIME_MS: i64 = 11_644_473_600_000;
    if last_updated_100ns <= 0 {
        return 0;
    }
    let updated_ms = last_updated_100ns / 10_000;
    let now_filetime_ms = now_unix_ms.saturating_add(UNIX_EPOCH_IN_FILETIME_MS);
    let age = now_filetime_ms.saturating_sub(updated_ms);
    if (0..=60_000).contains(&age) {
        age as u64
    } else {
        0
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use windows::{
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
        let frames = build_rotating_cover_frames(&buf).map(Arc::new);
        Some((Arc::new(Image::from_bytes(fmt, buf)), frames, accent))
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
        let mut cached_frames: Option<Arc<Vec<Arc<Image>>>> = None;
        let mut cached_cover_id: u64 = 0;
        let mut cached_accent: Option<MusicAccent> = None;
        let mut last_cover_try = Instant::now() - COVER_RETRY_INTERVAL;
        let mut revision: u64 = 0;
        let mut last_status = PlaybackStatus::Stopped;
        let mut last_pos_ms: u64 = 0;
        let mut last_pos_at: Option<Instant> = None;
        let mut last_dur_ms: u64 = 0;
        let mut last_has_session = false;

        loop {
            if manager.is_none() {
                manager = SessionManager::RequestAsync()
                    .ok()
                    .and_then(|op| op.get().ok());
            }

            let mut force_refresh = false;
            while let Ok(cmd) = cmd_rx.try_recv() {
                if let Some(ref mgr) = manager {
                    handle_command(mgr, cmd);
                    force_refresh = true;
                }
            }

            let wait = if last_status == PlaybackStatus::Playing {
                POLL_ACTIVE
            } else {
                POLL_IDLE
            };

            let mut next_snap: Option<MediaSnapshot> = None;
            let mut active_now = false;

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
                            cached_frames = None;
                            cached_cover_id = 0;
                            cached_accent = None;
                            last_pos_at = None;
                            last_cover_try = Instant::now() - COVER_RETRY_INTERVAL;
                        }

                        if cached_cover.is_none()
                            && last_cover_try.elapsed() >= COVER_RETRY_INTERVAL
                        {
                            last_cover_try = Instant::now();
                            if let Some(ref p) = props {
                                if let Some((img, frames, accent)) = read_thumbnail_image(p) {
                                    cached_cover_id = img.id();
                                    cached_cover = Some(img);
                                    cached_frames = frames;
                                    cached_accent = accent;
                                }
                            }
                        }

                        let (position_ms, duration_ms) = match sess.GetTimelineProperties() {
                            Ok(tl) => {
                                let start = tl.StartTime().map_or(0, |t| t.Duration);
                                let end = tl.EndTime().map_or(0, |t| t.Duration);
                                let pos = tl.Position().map_or(0, |t| t.Duration);
                                let base_pos = ticks_to_ms(pos, start);
                                let dur = ticks_to_ms(end, start);
                                let age = if status == PlaybackStatus::Playing {
                                    tl.LastUpdatedTime()
                                        .map_or(0, |dt| winrt_age_ms(dt.UniversalTime, now_unix_ms()))
                                } else {
                                    0
                                };
                                let adj = base_pos.saturating_add(age);
                                (if dur > 0 { adj.min(dur) } else { adj }, dur)
                            }
                            Err(_) => (0, 0),
                        };

                        // Keep monotonic playback interpolation during normal playing;
                        // only re-anchor when the player clock diverges noticeably (real seek/stall).
                        let now_inst = Instant::now();
                        let predicted_ms = if status == PlaybackStatus::Playing
                            && last_status == PlaybackStatus::Playing
                            && !track_changed
                        {
                            last_pos_at
                                .map(|t| {
                                    last_pos_ms.saturating_add(
                                        now_inst.saturating_duration_since(t).as_millis() as u64,
                                    )
                                })
                                .unwrap_or(position_ms)
                        } else {
                            position_ms
                        };
                        let clock_drifted = position_ms.abs_diff(predicted_ms) >= 750;
                        let changed = force_refresh
                            || !last_has_session
                            || track_changed
                            || status != last_status
                            || duration_ms != last_dur_ms
                            || clock_drifted
                            || (status != PlaybackStatus::Playing && position_ms != last_pos_ms)
                            || (cached_cover.is_some()
                                && shared
                                    .lock()
                                    .map(|s| s.cover_id != cached_cover_id)
                                    .unwrap_or(false));

                        if changed {
                            let use_pos = if status == PlaybackStatus::Playing
                                && last_status == PlaybackStatus::Playing
                                && !track_changed
                                && !force_refresh
                                && !clock_drifted
                            {
                                predicted_ms
                            } else {
                                position_ms
                            };
                            revision = revision.wrapping_add(1);
                            last_status = status;
                            last_pos_ms = use_pos;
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
                                cover_frames: cached_frames.clone(),
                                cover_id: cached_cover_id,
                                accent: cached_accent,
                                position_ms: use_pos,
                                duration_ms,
                                can_seek,
                                captured_at: Some(now_inst),
                            });
                        }
                    } else if last_has_session {
                        last_track_id.clear();
                        cached_cover = None;
                        cached_frames = None;
                        cached_cover_id = 0;
                        cached_accent = None;
                        last_status = PlaybackStatus::Stopped;
                        last_has_session = false;
                        last_pos_ms = 0;
                        last_pos_at = None;
                        last_dur_ms = 0;
                        revision = revision.wrapping_add(1);
                        next_snap = Some(MediaSnapshot {
                            revision,
                            ..MediaSnapshot::default()
                        });
                    }
                } else if last_has_session {
                    last_track_id.clear();
                    cached_cover = None;
                    cached_frames = None;
                    cached_cover_id = 0;
                    cached_accent = None;
                    last_status = PlaybackStatus::Stopped;
                    last_has_session = false;
                    last_pos_ms = 0;
                    last_pos_at = None;
                    last_dur_ms = 0;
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

/// Pre-generate anti-aliased circular rotated PNG frames (96 frames, 3.75°/step, 64×64)
/// for zero-overhead vinyl spin inside the collapsed pill.
#[cfg(windows)]
fn build_rotating_cover_frames(bytes: &[u8]) -> Option<Vec<Arc<Image>>> {
    use image::{
        codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder},
        ColorType, ImageEncoder,
    };

    const SIZE: u32 = 64;
    const FRAMES: usize = 96;

    let decoded = image::load_from_memory(bytes).ok()?;
    let (dw, dh) = (decoded.width(), decoded.height());
    let side = dw.min(dh).max(1);
    let sx = (dw - side) / 2;
    let sy = (dh - side) / 2;
    let cropped = decoded.crop_imm(sx, sy, side, side);
    let base = cropped
        .resize_exact(SIZE, SIZE, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let src = base.as_raw();

    let center = (SIZE as f32 - 1.0) * 0.5;
    let max_r = SIZE as f32 * 0.5 - 0.8;
    let mut frames = Vec::with_capacity(FRAMES);

    for f in 0..FRAMES {
        let angle = -(f as f32) * std::f32::consts::TAU / (FRAMES as f32);
        let (sin_a, cos_a) = angle.sin_cos();
        let mut out = vec![0u8; (SIZE * SIZE * 4) as usize];

        for y in 0..SIZE {
            let dy = y as f32 - center;
            for x in 0..SIZE {
                let dx = x as f32 - center;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist > max_r + 1.0 {
                    continue;
                }
                let mask = ((max_r + 0.6 - dist) / 1.2).clamp(0.0, 1.0);
                if mask <= 0.0 {
                    continue;
                }
                let u = dx * cos_a - dy * sin_a + center;
                let v = dx * sin_a + dy * cos_a + center;
                if u < 0.0 || v < 0.0 || u >= (SIZE - 1) as f32 || v >= (SIZE - 1) as f32 {
                    continue;
                }
                let x0 = u.floor() as u32;
                let y0 = v.floor() as u32;
                let fx = u - x0 as f32;
                let fy = v - y0 as f32;

                let sample = |px_x: u32, px_y: u32| -> [f32; 4] {
                    let idx = ((px_y * SIZE + px_x) * 4) as usize;
                    [
                        src[idx] as f32,
                        src[idx + 1] as f32,
                        src[idx + 2] as f32,
                        src[idx + 3] as f32,
                    ]
                };
                let p00 = sample(x0, y0);
                let p10 = sample(x0 + 1, y0);
                let p01 = sample(x0, y0 + 1);
                let p11 = sample(x0 + 1, y0 + 1);

                let dst_idx = ((y * SIZE + x) * 4) as usize;
                for c in 0..4 {
                    let top = p00[c] + (p10[c] - p00[c]) * fx;
                    let bot = p01[c] + (p11[c] - p01[c]) * fx;
                    let val = top + (bot - top) * fy;
                    out[dst_idx + c] = if c == 3 {
                        (val * mask).round().clamp(0.0, 255.0) as u8
                    } else {
                        val.round().clamp(0.0, 255.0) as u8
                    };
                }
            }
        }

        let mut encoded = Vec::with_capacity(6_144);
        let enc =
            PngEncoder::new_with_quality(&mut encoded, CompressionType::Fast, PngFilter::NoFilter);
        if enc.write_image(&out, SIZE, SIZE, ColorType::Rgba8.into()).is_ok() {
            frames.push(Arc::new(Image::from_bytes(ImageFormat::Png, encoded)));
        }
    }

    if frames.len() == FRAMES {
        Some(frames)
    } else {
        None
    }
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
        // Bogus 10 minutes ago -> clamped to 0.
        assert_eq!(winrt_age_ms((filetime_ms - 600_000) * 10_000, now_unix_ms), 0);
        // Future timestamp -> clamped to 0.
        assert_eq!(winrt_age_ms((filetime_ms + 5_000) * 10_000, now_unix_ms), 0);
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
