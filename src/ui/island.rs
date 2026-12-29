use crate::{
    antigravity_cli::{self, WIN_PROVIDER_ID, WSL_PROVIDER_ID},
    aria2::{self, Aria2Config, Aria2Handle, Aria2Snapshot, DownloadStatus, DownloadTask},
    config::{self, AppConfig, DockEdge, TokenAccount, TokenMetric},
    dock,
    lyrics::{self, LyricsData},
    media::{MediaCommand, MediaHandle, MediaSnapshot, PlaybackStatus},
    quota::{self, ProviderQuota, QuotaTone, QuotaWindow, UsageDisplay},
    startup,
    tokens::{self, TokenHistory, TokenScanner, HEAT_DAYS, HEAT_WEEKS},
    tray::{AppTray, TrayAction},
    ui::{
        ring::{cover_progress_ring, dual_quota_ring, CoverRingSpec, DualRingSpec},
        theme::IslandTheme,
    },
};
use chrono::{Datelike, Local, NaiveDate, TimeZone};
use gpui_kit::{
    canvas, div, img, linear_color_stop, linear_gradient, point, prelude::*, px, quad, radians,
    svg, transparent_black, BorderStyle, Bounds, BoxShadow, ContentMask, Context, Corners,
    CursorStyle, DecorationRun, DevicePixels, Div, DynamicTexture, Edges, Font, FontWeight, Hsla,
    InteractiveElement, LineCap, LineJoin, LineLayout, MouseButton, MouseMoveEvent, ObjectFit,
    PathBuilder, PathStyle, Pixels, Render, Rgba, ScrollDelta, SharedString, SpringConfig,
    SpringState, Stateful, StrokeOptions, StyledImage, TextAlign, TextRun, Transformation, Window,
};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const HOVER_EXPAND_DELAY: Duration = Duration::from_millis(140);
const HOVER_COLLAPSE_DELAY: Duration = Duration::from_millis(320);
const HOVER_POLL_INTERVAL: Duration = Duration::from_millis(50);
const PACE_TOLERANCE: f64 = 4.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum IslandTab {
    #[default]
    Quota,
    Music,
    Downloads,
}

// Critically-damped native physics springs (ζ ≈ 1.0): zero overshoot past the
// clipped HWND edge, with velocity-preserving mid-flight interruption.
const SPRING_LEAD_EXPAND: SpringConfig = SpringConfig::new(520.0, 45.6, 1.0);
const SPRING_FOLLOW_EXPAND: SpringConfig = SpringConfig::new(360.0, 38.0, 1.0);
const SPRING_LEAD_COLLAPSE: SpringConfig = SpringConfig::new(620.0, 49.8, 1.0);
const SPRING_FOLLOW_COLLAPSE: SpringConfig = SpringConfig::new(500.0, 44.7, 1.0);
const SPRING_EPSILON: f32 = 0.0015;

// Music lyric motion springs (soft, fluid critically-damped glide).
const SPRING_LYRIC_Y: SpringConfig = SpringConfig::new(180.0, 26.8, 1.0);
const SPRING_LYRIC_FOCUS: SpringConfig = SpringConfig::new(220.0, 29.6, 1.0);
const SPRING_PILL_LYRIC: SpringConfig = SpringConfig::new(210.0, 29.0, 1.0);
const LYRIC_SPRING_EPSILON: f32 = 0.002;

struct CachedLyricLayout {
    key_text: String,
    font_sz_q: u32,
    weight_q: u32,
    layout: Arc<LineLayout>,
    byte_len: usize,
}

pub struct LaunchOptions {
    pub start_expanded: bool,
    pub dock_override: Option<DockEdge>,
    pub scale_override: Option<f32>,
}

pub struct IslandView {
    config: AppConfig,
    dock_override: Option<DockEdge>,
    scale_override: Option<f32>,
    win_quota: Option<ProviderQuota>,
    wsl_quota: Option<ProviderQuota>,
    win_loading: bool,
    wsl_loading: bool,
    token_scanner: Arc<Mutex<TokenScanner>>,
    token_history: TokenHistory,
    token_loading: bool,
    hover_day: Option<NaiveDate>,
    heat_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    target_expanded: bool,
    spring_w: SpringState,
    spring_h: SpringState,
    pill_w_cur: f32,
    pill_h_cur: f32,
    pill_size_anim_at: Option<Instant>,
    animating: bool,
    last_anim_at: Option<Instant>,
    last_rgn: Option<dock::RgnParams>,
    last_dpi_scale: f32,
    hover_enter_since: Option<Instant>,
    hover_leave_since: Option<Instant>,
    suppress_hover_until_leave: bool,
    pinned: bool,
    dragging: bool,
    resizing: bool,
    resize_canvas_scale: Option<f32>,
    scale_settle_gen: u64,
    slider_track_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    hidden_by_user: bool,
    hidden_by_fullscreen: bool,
    last_updated_at: Option<i64>,
    next_refresh_at: Instant,
    media: MediaHandle,
    media_snap: MediaSnapshot,
    music_active: bool,
    music_paused_since: Option<Instant>,
    active_tab: IslandTab,
    user_dismissed_music_for_run: bool,
    lyrics_track_id: String,
    lyrics_loading: bool,
    lyrics_data: LyricsData,
    lyrics_gen: u64,
    last_lyric_idx: Option<usize>,
    spring_lyric_y: SpringState,
    spring_lyric_focus: SpringState,
    spring_pill_lyric: SpringState,
    lyric_anim_at: Option<Instant>,
    pill_lyric_scroll_x: f32,
    pill_lyric_max_scroll: f32,
    pill_lyric_vp_w: Rc<Cell<f32>>,
    pill_scroll_at: Option<Instant>,
    pill_lyric_layout: Option<CachedLyricLayout>,
    exp_lyric_layout: Option<CachedLyricLayout>,
    last_sweep_pos_ms: u64,
    pill_sweep_line: Option<usize>,
    pill_sweep_x: f32,
    exp_sweep_line: Option<usize>,
    exp_sweep_x: f32,
    cover_spin_rad: f32,
    cover_spin_at: Option<Instant>,
    cover_dyn_tex: Option<DynamicTexture>,
    cover_dyn_size: u32,
    cover_bgra_buf: Vec<u8>,
    cover_rotated_id: u64,
    cover_rotated_angle: f32,
    music_accent_rgb: Option<[f32; 3]>,
    media_progress_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    aria2: Aria2Handle,
    aria2_snap: Aria2Snapshot,
    downloads_active: bool,
    user_dismissed_downloads_for_run: bool,
    hwnd_raw: isize,
    tray: Option<AppTray>,
}

impl IslandView {
    pub fn new(
        hwnd_raw: isize,
        mut cfg: AppConfig,
        opts: LaunchOptions,
        tray: Option<AppTray>,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(edge) = opts.dock_override {
            cfg.dock_edge = edge;
        }
        if let Some(sc) = opts.scale_override {
            cfg.ui_scale = sc.clamp(config::UI_SCALE_MIN, config::UI_SCALE_MAX);
        }
        let win_cached = antigravity_cli::load_fresh_cache_as_quota(WIN_PROVIDER_ID, "Windows CLI");
        let wsl_cached = antigravity_cli::load_fresh_cache_as_quota(WSL_PROVIDER_ID, "WSL CLI");
        let last_updated_at = win_cached
            .as_ref()
            .and_then(ProviderQuota::observed_at)
            .max(wsl_cached.as_ref().and_then(ProviderQuota::observed_at));

        let aria2_handle = Aria2Handle::spawn(Aria2Config {
            enabled: cfg.aria2_enabled,
            rpc_url: cfg.aria2_rpc_url.clone(),
            rpc_secret: cfg.aria2_rpc_secret.clone(),
            conf_path: cfg.aria2_conf_path.clone(),
        });
        let (init_pill_w, init_pill_h, _) =
            dock::pill_logical_size(cfg.dock_edge, 1.0);
        let init_pos = if opts.start_expanded { 1.0 } else { 0.0 };
        let poll_interval = Duration::from_secs(cfg.poll_interval_secs);
        let mut this = Self {
            config: cfg,
            dock_override: opts.dock_override,
            scale_override: opts.scale_override,
            win_quota: win_cached,
            wsl_quota: wsl_cached,
            win_loading: false,
            wsl_loading: false,
            token_scanner: Arc::new(Mutex::new(TokenScanner::default())),
            token_history: TokenHistory::default(),
            token_loading: false,
            hover_day: None,
            heat_bounds: Rc::new(Cell::new(None)),
            target_expanded: opts.start_expanded,
            spring_w: SpringState {
                position: init_pos,
                velocity: 0.0,
            },
            spring_h: SpringState {
                position: init_pos,
                velocity: 0.0,
            },
            pill_w_cur: init_pill_w,
            pill_h_cur: init_pill_h,
            pill_size_anim_at: None,
            animating: false,
            last_anim_at: None,
            last_rgn: None,
            last_dpi_scale: dock::scale_factor_for(dock::make_hwnd(hwnd_raw)),
            hover_enter_since: None,
            hover_leave_since: None,
            suppress_hover_until_leave: false,
            pinned: opts.start_expanded,
            dragging: false,
            resizing: false,
            resize_canvas_scale: None,
            scale_settle_gen: 0,
            slider_track_bounds: Rc::new(Cell::new(None)),
            hidden_by_user: false,
            hidden_by_fullscreen: false,
            last_updated_at,
            next_refresh_at: Instant::now() + poll_interval,
            media: MediaHandle::spawn(),
            media_snap: MediaSnapshot::default(),
            music_active: false,
            music_paused_since: None,
            active_tab: IslandTab::Quota,
            user_dismissed_music_for_run: false,
            lyrics_track_id: String::new(),
            lyrics_loading: false,
            lyrics_data: LyricsData::NotFound,
            lyrics_gen: 0,
            last_lyric_idx: None,
            spring_lyric_y: SpringState {
                position: 0.0,
                velocity: 0.0,
            },
            spring_lyric_focus: SpringState {
                position: 1.0,
                velocity: 0.0,
            },
            spring_pill_lyric: SpringState {
                position: 0.0,
                velocity: 0.0,
            },
            lyric_anim_at: None,
            pill_lyric_scroll_x: 0.0,
            pill_lyric_max_scroll: 0.0,
            pill_lyric_vp_w: Rc::new(Cell::new(0.0)),
            pill_scroll_at: None,
            pill_lyric_layout: None,
            exp_lyric_layout: None,
            last_sweep_pos_ms: 0,
            pill_sweep_line: None,
            pill_sweep_x: 0.0,
            exp_sweep_line: None,
            exp_sweep_x: 0.0,
            cover_spin_rad: 0.0,
            cover_spin_at: None,
            cover_dyn_tex: None,
            cover_dyn_size: 0,
            cover_bgra_buf: Vec::new(),
            cover_rotated_id: 0,
            cover_rotated_angle: -1.0,
            music_accent_rgb: None,
            media_progress_bounds: Rc::new(Cell::new(None)),
            aria2: aria2_handle,
            aria2_snap: Aria2Snapshot::default(),
            downloads_active: false,
            user_dismissed_downloads_for_run: false,
            hwnd_raw,
            tray,
        };

        let (tw, th, _) = this.target_pill_base_size();
        this.pill_w_cur = tw;
        this.pill_h_cur = th;
        this.reposition();
        this.sync_tray();
        this.start_refresh_all(cx);
        this.start_timers(cx);
        this
    }

    fn effective_dock(&self) -> DockEdge {
        self.config.dock_edge
    }

    fn effective_max_scale(&self) -> f32 {
        let hwnd = dock::make_hwnd(self.hwnd_raw);
        match dock::monitor_bounds(hwnd) {
            Some((_, work)) => {
                let dpi = dock::scale_factor_for(hwnd);
                dock::max_scale_for_work(work, dpi)
            }
            None => config::UI_SCALE_MAX,
        }
    }

    fn effective_ui_scale(&self) -> f32 {
        self.config
            .ui_scale
            .clamp(config::UI_SCALE_MIN, self.effective_max_scale())
    }

    fn active_canvas_scale(&self) -> f32 {
        let us = self.effective_ui_scale();
        self.resize_canvas_scale.unwrap_or(us).max(us)
    }

    fn save_config(&self) {
        if self.dock_override.is_none() && self.scale_override.is_none() {
            let _ = config::save(&self.config);
        } else {
            let mut persisted = config::load();
            persisted.usage_display = self.config.usage_display;
            persisted.token_account = self.config.token_account;
            persisted.token_metric = self.config.token_metric;
            persisted.locked = self.config.locked;
            persisted.hover_expand = self.config.hover_expand;
            persisted.hide_on_fullscreen = self.config.hide_on_fullscreen;
            persisted.music_enabled = self.config.music_enabled;
            persisted.music_lyrics_enabled = self.config.music_lyrics_enabled;
            persisted.music_glow_enabled = self.config.music_glow_enabled;
            persisted.music_pause_hide_secs = self.config.music_pause_hide_secs;
            persisted.music_lyric_offset_ms = self.config.music_lyric_offset_ms;
            persisted.music_track_offsets = self.config.music_track_offsets.clone();
            persisted.music_lyrics_api_url = self.config.music_lyrics_api_url.clone();
            persisted.aria2_enabled = self.config.aria2_enabled;
            persisted.aria2_rpc_url = self.config.aria2_rpc_url.clone();
            persisted.aria2_rpc_secret = self.config.aria2_rpc_secret.clone();
            persisted.aria2_conf_path = self.config.aria2_conf_path.clone();
            persisted.aria2_done_hide_secs = self.config.aria2_done_hide_secs;
            persisted.theme = self.config.theme.clone();
            if self.dock_override.is_none() {
                persisted.dock_edge = self.config.dock_edge;
                persisted.edge_ratio = self.config.edge_ratio;
                persisted.free_x = self.config.free_x;
                persisted.free_y = self.config.free_y;
            }
            if self.scale_override.is_none() {
                persisted.ui_scale = self.config.ui_scale;
            }
            let _ = config::save(&persisted);
        }
    }

    fn sync_tray(&mut self) {
        if let Some(tray) = self.tray.as_mut() {
            tray.update_status(self.win_quota.as_ref(), self.wsl_quota.as_ref(), &self.config);
        }
    }

    fn spring_configs(&self) -> (SpringConfig, SpringConfig) {
        match (self.effective_dock().is_vertical(), self.target_expanded) {
            (false, true) => (SPRING_LEAD_EXPAND, SPRING_FOLLOW_EXPAND),
            (false, false) => (SPRING_FOLLOW_COLLAPSE, SPRING_LEAD_COLLAPSE),
            (true, true) => (SPRING_FOLLOW_EXPAND, SPRING_LEAD_EXPAND),
            (true, false) => (SPRING_LEAD_COLLAPSE, SPRING_FOLLOW_COLLAPSE),
        }
    }

    fn advance_springs(&mut self, now: Instant) -> bool {
        if !self.animating {
            return false;
        }
        let dt = self
            .last_anim_at
            .map_or(1.0 / 60.0, |prev| now.saturating_duration_since(prev).as_secs_f32())
            .clamp(0.0005, 0.05);
        self.last_anim_at = Some(now);
        let target = if self.target_expanded { 1.0_f32 } else { 0.0_f32 };
        let (cfg_w, cfg_h) = self.spring_configs();

        self.spring_w = cfg_w.step(self.spring_w, target, dt);
        self.spring_h = cfg_h.step(self.spring_h, target, dt);

        if cfg_w.is_settled(self.spring_w, target, SPRING_EPSILON)
            && cfg_h.is_settled(self.spring_h, target, SPRING_EPSILON)
        {
            self.spring_w = SpringState {
                position: target,
                velocity: 0.0,
            };
            self.spring_h = SpringState {
                position: target,
                velocity: 0.0,
            };
            self.animating = false;
            self.last_anim_at = None;
            return false;
        }
        true
    }

    fn blend_progress(&self) -> f32 {
        (self.spring_w.position.clamp(0.0, 1.0) + self.spring_h.position.clamp(0.0, 1.0)) * 0.5
    }

    fn target_pill_base_size(&self) -> (f32, f32, f32) {
        let edge = self.effective_dock();
        if edge.is_vertical() {
            let h = if self.downloads_active && self.active_tab == IslandTab::Downloads {
                dock::PILL_V_DOWNLOAD_H
            } else if self.music_active && self.active_tab == IslandTab::Music {
                dock::PILL_V_MUSIC_H
            } else if self.music_active || self.downloads_active {
                dock::PILL_V_QUOTA_MUSIC_H
            } else {
                dock::PILL_V_H
            };
            (dock::PILL_V_W, h, 18.0)
        } else if self.downloads_active && self.active_tab == IslandTab::Downloads {
            (dock::PILL_H_DOWNLOAD_W, dock::PILL_H_H, 20.0)
        } else if self.music_active && self.active_tab == IslandTab::Music {
            (dock::PILL_H_MUSIC_W, dock::PILL_H_H, 20.0)
        } else {
            let mode = self.config.usage_display;
            let win_w = estimate_account_cell_width(self.win_quota.as_ref(), self.win_loading, mode);
            let wsl_w = estimate_account_cell_width(self.wsl_quota.as_ref(), self.wsl_loading, mode);
            let gap = if self.music_active || self.downloads_active { 10.0 } else { 11.0 };
            let music_dot = if self.music_active { 10.0 + 28.0 } else { 0.0 };
            let dl_dot = if self.downloads_active { 8.0 + 26.0 } else { 0.0 };
            // Symmetric 12px horizontal padding + 1px divider + 10px font-metric cushion.
            let raw_w = 12.0 + win_w + gap + 1.0 + gap + wsl_w + music_dot + dl_dot + 12.0 + 10.0;
            let w = raw_w.clamp(216.0, 396.0).round();
            (w, dock::PILL_H_H, 20.0)
        }
    }

    fn advance_pill_size(&mut self, now: Instant) -> bool {
        let (tw, th, _) = self.target_pill_base_size();
        let dw = tw - self.pill_w_cur;
        let dh = th - self.pill_h_cur;
        if dw.abs() < 0.35 && dh.abs() < 0.35 {
            self.pill_w_cur = tw;
            self.pill_h_cur = th;
            self.pill_size_anim_at = None;
            return false;
        }
        // Snap immediately when expanded so only the collapsed pill visibly morphs.
        if self.target_expanded && self.blend_progress() > 0.9 {
            self.pill_w_cur = tw;
            self.pill_h_cur = th;
            self.pill_size_anim_at = None;
            return false;
        }
        let dt = self
            .pill_size_anim_at
            .map_or(1.0 / 60.0, |prev| now.saturating_duration_since(prev).as_secs_f32())
            .clamp(0.0005, 0.05);
        self.pill_size_anim_at = Some(now);
        let k = 1.0 - (-dt / 0.085).exp();
        self.pill_w_cur += dw * k;
        self.pill_h_cur += dh * k;
        true
    }

    fn current_subrect(&self) -> dock::SubRect {
        let (_, _, pill_r) = self.target_pill_base_size();
        dock::morph_subrect_with_pill(
            self.effective_dock(),
            self.pill_w_cur,
            self.pill_h_cur,
            pill_r,
            self.spring_w.position,
            self.spring_h.position,
            self.effective_ui_scale(),
            self.active_canvas_scale(),
        )
    }

    fn sync_window_region(&mut self, sub: dock::SubRect, redraw: bool) {
        let hwnd = dock::make_hwnd(self.hwnd_raw);
        let scale = dock::scale_factor_for(hwnd);
        self.sync_window_region_with_dpi(sub, scale, redraw);
    }

    fn sync_window_region_with_dpi(&mut self, sub: dock::SubRect, dpi: f32, redraw: bool) {
        let hwnd = dock::make_hwnd(self.hwnd_raw);
        let params = dock::compute_rgn_params(sub, self.effective_dock(), dpi);
        if self.last_rgn != Some(params) {
            dock::apply_rgn_params(hwnd, params, redraw);
            self.last_rgn = Some(params);
        }
    }

    fn reposition(&mut self) {
        let hwnd = dock::make_hwnd(self.hwnd_raw);
        let Some((monitor, work)) = dock::monitor_bounds(hwnd) else {
            return;
        };
        let dpi_scale = dock::scale_factor_for(hwnd);
        let free_pos = self.config.free_x.zip(self.config.free_y);
        let rect = dock::compute_window_rect(
            monitor,
            work,
            self.effective_dock(),
            self.config.edge_ratio,
            free_pos,
            self.active_canvas_scale(),
            dpi_scale,
        );
        dock::apply_rect(hwnd, rect);
        self.last_rgn = None;
        self.sync_window_region(self.current_subrect(), true);
    }

    fn enter_live_resize(&mut self) {
        if self.resize_canvas_scale.is_some() {
            return;
        }
        let hwnd = dock::make_hwnd(self.hwnd_raw);
        let (Some(hwnd_rect), Some((monitor, work))) =
            (dock::window_rect(hwnd), dock::monitor_bounds(hwnd))
        else {
            return;
        };
        let dpi = dock::scale_factor_for(hwnd);
        let vis_start = dock::visible_screen_rect(hwnd_rect, self.current_subrect(), dpi);
        let max_s = dock::max_scale_for_work(work, dpi);
        self.resize_canvas_scale = Some(max_s);
        let rect = dock::live_resize_window_rect(
            vis_start,
            monitor,
            work,
            self.effective_dock(),
            max_s,
            dpi,
        );
        dock::apply_rect(hwnd, rect);
        self.last_rgn = None;
        self.sync_window_region(self.current_subrect(), false);
    }

    fn finish_live_resize(&mut self, cx: &mut Context<Self>) {
        if self.effective_dock() == DockEdge::Free {
            let hwnd = dock::make_hwnd(self.hwnd_raw);
            if let Some(hwnd_rect) = dock::window_rect(hwnd) {
                let dpi = dock::scale_factor_for(hwnd);
                let vis_now = dock::visible_screen_rect(hwnd_rect, self.current_subrect(), dpi);
                let new_w = (dock::EXPANDED_W * self.effective_ui_scale() * dpi).round() as i32;
                self.config.free_x = Some(vis_now.center_x() - new_w / 2);
                self.config.free_y = Some(vis_now.top);
            }
        }
        self.resize_canvas_scale = None;
        self.scale_override = None;
        self.save_config();
        self.reposition();
        self.sync_tray();
        cx.notify();
    }

    fn set_scale_immediate(&mut self, target: f32, cx: &mut Context<Self>) {
        self.scale_settle_gen = self.scale_settle_gen.wrapping_add(1);
        self.resize_canvas_scale = None;
        self.scale_override = None;
        self.config.ui_scale = target.clamp(config::UI_SCALE_MIN, self.effective_max_scale());
        self.save_config();
        self.reposition();
        self.sync_tray();
        cx.notify();
    }

    fn apply_stepless_zoom_delta(&mut self, delta: f32, cx: &mut Context<Self>) {
        if !delta.is_finite() || delta.abs() < 1e-5 {
            return;
        }
        let max_s = self.effective_max_scale();
        let cur = self.effective_ui_scale();
        let next = (cur + delta).clamp(config::UI_SCALE_MIN, max_s);
        if (next - cur).abs() < 0.0005 {
            return;
        }
        self.hover_enter_since = None;
        self.enter_live_resize();
        self.scale_override = None;
        self.config.ui_scale = next;
        self.sync_window_region(self.current_subrect(), false);
        cx.notify();

        self.scale_settle_gen = self.scale_settle_gen.wrapping_add(1);
        let gen = self.scale_settle_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(450))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.scale_settle_gen == gen && !view.resizing {
                    view.finish_live_resize(cx);
                }
            });
        })
        .detach();
    }

    fn begin_slider_scale_drag(&mut self, cx: &mut Context<Self>) {
        let hwnd = dock::make_hwnd(self.hwnd_raw);
        let Some(start_hwnd_rect) = dock::window_rect(hwnd) else {
            return;
        };
        let dpi = dock::scale_factor_for(hwnd);
        let min_s = config::UI_SCALE_MIN;
        let max_s = self.effective_max_scale();
        let (anchor_left_px, anchor_width_px) = if let Some(b) = self.slider_track_bounds.get() {
            (
                start_hwnd_rect.left + (b.origin.x.as_f32() * dpi).round() as i32,
                (b.size.width.as_f32() * dpi).max(1.0),
            )
        } else {
            let sub = self.current_subrect();
            let us = self.effective_ui_scale();
            (
                start_hwnd_rect.left + ((sub.x + 36.0 * us) * dpi).round() as i32,
                (118.0 * us * dpi).max(1.0),
            )
        };

        self.resizing = true;
        self.scale_settle_gen = self.scale_settle_gen.wrapping_add(1);
        self.enter_live_resize();

        let span = (max_s - min_s).max(0.01);
        if let Some((cx_pos, _)) = dock::cursor_pos() {
            let t = ((cx_pos - anchor_left_px) as f32 / anchor_width_px).clamp(0.0, 1.0);
            let next = min_s + span * t;
            self.scale_override = None;
            self.config.ui_scale = next;
            self.sync_window_region(self.current_subrect(), false);
            cx.notify();
        }

        cx.spawn(async move |this, cx| {
            while dock::left_button_down() {
                if let Some((cx_pos, _)) = dock::cursor_pos() {
                    let t = ((cx_pos - anchor_left_px) as f32 / anchor_width_px).clamp(0.0, 1.0);
                    let next = min_s + span * t;
                    let alive = this.update(cx, |view, cx| {
                        if (next - view.config.ui_scale).abs() >= 0.0005 {
                            view.scale_override = None;
                            view.config.ui_scale = next;
                            view.sync_window_region(view.current_subrect(), false);
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        return;
                    }
                }
                cx.background_executor()
                    .timer(Duration::from_millis(7))
                    .await;
            }

            let _ = this.update(cx, |view, cx| {
                view.resizing = false;
                view.finish_live_resize(cx);
            });
        })
        .detach();
    }

    fn begin_corner_scale_drag(&mut self, cx: &mut Context<Self>) {
        let Some(start_cursor) = dock::cursor_pos() else {
            return;
        };
        let hwnd = dock::make_hwnd(self.hwnd_raw);
        let dpi = dock::scale_factor_for(hwnd);
        let start_scale = self.effective_ui_scale();
        let edge = self.effective_dock();
        let min_s = config::UI_SCALE_MIN;
        let max_s = self.effective_max_scale();

        self.resizing = true;
        self.scale_settle_gen = self.scale_settle_gen.wrapping_add(1);
        self.enter_live_resize();

        cx.spawn(async move |this, cx| {
            while dock::left_button_down() {
                if let Some((cx_pos, cy_pos)) = dock::cursor_pos() {
                    let next = dock::compute_corner_drag_scale(
                        start_scale,
                        (cx_pos - start_cursor.0) as f32,
                        (cy_pos - start_cursor.1) as f32,
                        edge,
                        dpi,
                        min_s,
                        max_s,
                    );
                    let alive = this.update(cx, |view, cx| {
                        if (next - view.config.ui_scale).abs() >= 0.0005 {
                            view.scale_override = None;
                            view.config.ui_scale = next;
                            view.sync_window_region(view.current_subrect(), false);
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        return;
                    }
                }
                cx.background_executor()
                    .timer(Duration::from_millis(7))
                    .await;
            }

            let _ = this.update(cx, |view, cx| {
                view.resizing = false;
                view.finish_live_resize(cx);
            });
        })
        .detach();
    }

    fn update_visibility(&mut self) {
        let hwnd = dock::make_hwnd(self.hwnd_raw);
        let show = !self.hidden_by_user && !self.hidden_by_fullscreen;
        dock::set_visible(hwnd, show);
        if show {
            self.reposition();
        }
    }

    fn start_morph(&mut self, expand: bool, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self.animating {
            self.advance_springs(now);
        }
        if self.target_expanded == expand && !self.animating {
            return;
        }
        self.target_expanded = expand;
        self.hover_enter_since = None;
        self.hover_leave_since = None;
        self.animating = true;
        self.last_anim_at = Some(now);
        cx.notify();
    }

    fn set_dock_edge(&mut self, edge: DockEdge, cx: &mut Context<Self>) {
        self.dock_override = None;
        self.config.dock_edge = edge;
        self.config.edge_ratio = 0.5;
        self.config.free_x = None;
        self.config.free_y = None;
        self.save_config();
        self.reposition();
        self.sync_tray();
        cx.notify();
    }

    fn start_refresh_all(&mut self, cx: &mut Context<Self>) {
        self.start_refresh_win(cx);
        self.start_refresh_wsl(cx);
        self.start_refresh_tokens(cx);
        self.next_refresh_at = Instant::now() + Duration::from_secs(self.config.poll_interval_secs);
    }

    fn start_refresh_tokens(&mut self, cx: &mut Context<Self>) {
        if self.token_loading {
            return;
        }
        self.token_loading = true;
        let scanner = self.token_scanner.clone();
        let cfg = self.config.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let history = cx
                .background_executor()
                .spawn(async move {
                    scanner
                        .lock()
                        .map(|mut s| s.scan(&cfg))
                        .unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.token_loading = false;
                view.token_history = history;
                cx.notify();
            });
        })
        .detach();
    }

    fn start_refresh_win(&mut self, cx: &mut Context<Self>) {
        if self.win_loading {
            return;
        }
        self.win_loading = true;
        let cfg = self.config.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let quota = cx
                .background_executor()
                .spawn(async move { antigravity_cli::fetch_windows_cli(&cfg) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.win_loading = false;
                if let Some(ts) = quota.observed_at() {
                    view.last_updated_at = Some(view.last_updated_at.map_or(ts, |c| c.max(ts)));
                }
                view.win_quota = Some(quota);
                view.sync_tray();
                cx.notify();
            });
        })
        .detach();
    }

    fn start_refresh_wsl(&mut self, cx: &mut Context<Self>) {
        if self.wsl_loading {
            return;
        }
        self.wsl_loading = true;
        let cfg = self.config.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let quota = cx
                .background_executor()
                .spawn(async move { antigravity_cli::fetch_wsl_cli(&cfg) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.wsl_loading = false;
                if let Some(ts) = quota.observed_at() {
                    view.last_updated_at = Some(view.last_updated_at.map_or(ts, |c| c.max(ts)));
                }
                view.wsl_quota = Some(quota);
                view.sync_tray();
                cx.notify();
            });
        })
        .detach();
    }

    fn start_timers(&self, cx: &mut Context<Self>) {
        // Post-open re-assertion: undo any late SetWindowPlacement offset from
        // open_window and force a clean transparent redraw.
        cx.spawn(async move |this, cx| {
            for delay_ms in [40_u64, 180] {
                cx.background_executor()
                    .timer(Duration::from_millis(delay_ms))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.dragging || view.resizing || view.resize_canvas_scale.is_some() {
                        return;
                    }
                    let hwnd = dock::make_hwnd(view.hwnd_raw);
                    dock::configure_island_hwnd(hwnd);
                    view.reposition();
                    cx.notify();
                });
            }
        })
        .detach();

        // Tray event pump (60 ms, non-blocking).
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(60))
                .await;
            let actions = AppTray::poll_actions();
            if actions.is_empty() {
                continue;
            }
            let alive = this.update(cx, |view, cx| {
                for action in actions {
                    view.handle_tray_action(action, cx);
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();

        // 50 ms authoritative Win32 hover state machine + (every 1 s)
        // fullscreen avoidance, countdown, and periodic auto-refresh.
        // Active music playback schedules native VSync `window.request_animation_frame()` in `render()`.
        cx.spawn(async move |this, cx| {
            let mut tick: u32 = 0;
            loop {
                cx.background_executor().timer(HOVER_POLL_INTERVAL).await;
                tick = tick.wrapping_add(1);
                let alive = this.update(cx, |view, cx| {
                    view.poll_hover_state(cx);

                    // 200 ms SMTC media poll & 250 ms aria2 snapshot poll.
                    // Playing music now schedules VSync request_animation_frame() directly inside render().
                    if tick.is_multiple_of(4) {
                        view.poll_media_state(cx);
                    }
                    if tick.is_multiple_of(5) {
                        view.poll_aria2_state(cx);
                    }

                    if !tick.is_multiple_of(20) {
                        return;
                    }

                    if view.config.hide_on_fullscreen {
                        let hwnd = dock::make_hwnd(view.hwnd_raw);
                        let fs = dock::is_foreground_fullscreen(hwnd);
                        if fs != view.hidden_by_fullscreen {
                            view.hidden_by_fullscreen = fs;
                            view.update_visibility();
                        }
                    } else if view.hidden_by_fullscreen {
                        view.hidden_by_fullscreen = false;
                        view.update_visibility();
                    }

                    if Instant::now() >= view.next_refresh_at {
                        view.start_refresh_all(cx);
                    } else if view.target_expanded {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn handle_tray_action(&mut self, action: TrayAction, cx: &mut Context<Self>) {
        match action {
            TrayAction::ToggleVisible => {
                self.hidden_by_user = !self.hidden_by_user;
                self.update_visibility();
                cx.notify();
            }
            TrayAction::ToggleExpand => {
                if self.hidden_by_user {
                    self.hidden_by_user = false;
                    self.update_visibility();
                }
                let next = !self.target_expanded;
                self.pinned = next;
                if !next {
                    self.suppress_hover_until_leave = true;
                    self.hover_enter_since = None;
                    self.hover_leave_since = None;
                }
                self.start_morph(next, cx);
            }
            TrayAction::RefreshNow => self.start_refresh_all(cx),
            TrayAction::SetDock(edge) => {
                self.hidden_by_user = false;
                self.set_dock_edge(edge, cx);
                self.update_visibility();
            }
            TrayAction::ToggleLocked => {
                self.config.locked = !self.config.locked;
                self.save_config();
                self.sync_tray();
                cx.notify();
            }
            TrayAction::ToggleHoverExpand => {
                self.config.hover_expand = !self.config.hover_expand;
                self.save_config();
                self.sync_tray();
            }
            TrayAction::ToggleHideFullscreen => {
                self.config.hide_on_fullscreen = !self.config.hide_on_fullscreen;
                if !self.config.hide_on_fullscreen && self.hidden_by_fullscreen {
                    self.hidden_by_fullscreen = false;
                    self.update_visibility();
                }
                self.save_config();
                self.sync_tray();
            }
            TrayAction::ToggleMusic => {
                self.config.music_enabled = !self.config.music_enabled;
                if !self.config.music_enabled {
                    self.music_active = false;
                    self.music_paused_since = None;
                    if self.active_tab == IslandTab::Music {
                        self.active_tab = if self.downloads_active {
                            IslandTab::Downloads
                        } else {
                            IslandTab::Quota
                        };
                    }
                    self.user_dismissed_music_for_run = false;
                }
                self.save_config();
                self.sync_tray();
                cx.notify();
            }
            TrayAction::ToggleAria2 => {
                self.config.aria2_enabled = !self.config.aria2_enabled;
                self.aria2.update_config(Aria2Config {
                    enabled: self.config.aria2_enabled,
                    rpc_url: self.config.aria2_rpc_url.clone(),
                    rpc_secret: self.config.aria2_rpc_secret.clone(),
                    conf_path: self.config.aria2_conf_path.clone(),
                });
                if !self.config.aria2_enabled {
                    self.downloads_active = false;
                    self.user_dismissed_downloads_for_run = false;
                    if self.active_tab == IslandTab::Downloads {
                        self.active_tab = if self.music_active {
                            IslandTab::Music
                        } else {
                            IslandTab::Quota
                        };
                    }
                }
                self.save_config();
                self.sync_tray();
                cx.notify();
            }
            TrayAction::ToggleUsageDisplay => {
                self.config.usage_display = self.config.usage_display.toggle();
                self.save_config();
                self.sync_tray();
                cx.notify();
            }
            TrayAction::ResetScale => {
                self.set_scale_immediate(1.0, cx);
            }
            TrayAction::ToggleAutostart => {
                let enable = !startup::enabled();
                let _ = startup::set_enabled(enable);
                self.sync_tray();
            }
            TrayAction::OpenConfig => {
                let _ = config::open_config_file();
            }
            TrayAction::Quit => {
                cx.quit();
            }
        }
    }

    fn poll_media_state(&mut self, cx: &mut Context<Self>) {
        if !self.config.music_enabled {
            if self.music_active || self.active_tab == IslandTab::Music {
                self.music_active = false;
                self.music_paused_since = None;
                self.active_tab = IslandTab::Quota;
                self.user_dismissed_music_for_run = false;
                cx.notify();
            }
            return;
        }

        let snap = self.media.snapshot();
        let rev_changed = snap.revision != self.media_snap.revision;
        let pause_grace = Duration::from_secs(self.config.music_pause_hide_secs);
        let (next_active, next_paused_since) = next_music_active(
            self.music_active,
            self.music_paused_since,
            snap.has_session,
            snap.status,
            pause_grace,
            Instant::now(),
        );
        self.music_paused_since = next_paused_since;

        let was_active = self.music_active;
        let prev_tab = self.active_tab;
        self.music_active = next_active;

        if next_active && !was_active {
            if !self.user_dismissed_music_for_run {
                self.active_tab = IslandTab::Music;
            }
        } else if !next_active && was_active {
            self.active_tab = IslandTab::Quota;
            self.user_dismissed_music_for_run = false;
            self.lyrics_track_id.clear();
            self.lyrics_data = LyricsData::NotFound;
            self.lyrics_loading = false;
            self.pill_lyric_layout = None;
            self.exp_lyric_layout = None;
            self.pill_lyric_max_scroll = 0.0;
            self.pill_lyric_scroll_x = 0.0;
            self.last_sweep_pos_ms = 0;
            self.pill_sweep_line = None;
            self.pill_sweep_x = 0.0;
            self.exp_sweep_line = None;
            self.exp_sweep_x = 0.0;
        }

        self.media_snap = snap;

        if self.music_active {
            let track_id = self
                .media_snap
                .track
                .as_ref()
                .map(|t| t.display_id())
                .unwrap_or_default();
            if !track_id.is_empty() && track_id != self.lyrics_track_id {
                self.lyrics_track_id = track_id;
                self.lyrics_data = LyricsData::NotFound;
                self.pill_lyric_layout = None;
                self.exp_lyric_layout = None;
                self.pill_lyric_max_scroll = 0.0;
                self.pill_lyric_scroll_x = 0.0;
                self.last_sweep_pos_ms = 0;
                self.pill_sweep_line = None;
                self.pill_sweep_x = 0.0;
                self.exp_sweep_line = None;
                self.exp_sweep_x = 0.0;
                self.cover_spin_rad = 0.0;
                self.cover_spin_at = None;
                if self.config.music_lyrics_enabled {
                    self.start_fetch_lyrics(cx);
                } else {
                    self.lyrics_loading = false;
                }
            }
        }

        if rev_changed || was_active != self.music_active || prev_tab != self.active_tab {
            cx.notify();
        }
    }

    fn start_fetch_lyrics(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.media_snap.track.clone() else {
            return;
        };
        let duration_ms = self.media_snap.duration_ms;
        let proxy_url = self.config.resolve_proxy();
        let api_base_url = self.config.music_lyrics_api_url.clone();
        self.lyrics_gen = self.lyrics_gen.wrapping_add(1);
        let gen = self.lyrics_gen;
        self.lyrics_loading = true;
        cx.spawn(async move |this, cx| {
            let data = cx
                .background_executor()
                .spawn(async move {
                    lyrics::fetch_lyrics(
                        &track.title,
                        &track.artist,
                        &track.album,
                        duration_ms,
                        proxy_url.as_deref(),
                        api_base_url.as_deref(),
                    )
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.lyrics_gen == gen {
                    view.lyrics_loading = false;
                    view.lyrics_data = data;
                    view.pill_lyric_layout = None;
                    view.exp_lyric_layout = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn resolve_music_accent(&self, t: &IslandTheme) -> Hsla {
        if let Some(rgb) = self.music_accent_rgb {
            Rgba {
                r: rgb[0],
                g: rgb[1],
                b: rgb[2],
                a: 1.0,
            }
            .into()
        } else {
            self.target_music_accent(t)
        }
    }

    fn target_music_accent(&self, t: &IslandTheme) -> Hsla {
        self.media_snap
            .accent
            .map(|a| a.for_theme(t.is_dark))
            .unwrap_or(t.win_accent)
    }

    fn poll_aria2_state(&mut self, cx: &mut Context<Self>) {
        if !self.config.aria2_enabled {
            if self.downloads_active || self.active_tab == IslandTab::Downloads {
                self.downloads_active = false;
                self.user_dismissed_downloads_for_run = false;
                if self.active_tab == IslandTab::Downloads {
                    self.active_tab = if self.music_active {
                        IslandTab::Music
                    } else {
                        IslandTab::Quota
                    };
                }
                cx.notify();
            }
            return;
        }

        let snap = self.aria2.snapshot();
        let rev_changed = snap.revision != self.aria2_snap.revision;
        let grace = Duration::from_secs(self.config.aria2_done_hide_secs);
        let now = Instant::now();
        let next_active = snap.has_in_flight() || snap.is_showing_done(grace, now);

        let was_active = self.downloads_active;
        let prev_tab = self.active_tab;
        self.downloads_active = next_active;

        if next_active && !was_active {
            if !self.user_dismissed_downloads_for_run {
                self.active_tab = IslandTab::Downloads;
            }
        } else if !next_active && was_active {
            self.user_dismissed_downloads_for_run = false;
            if self.active_tab == IslandTab::Downloads {
                self.active_tab = if self.music_active && !self.user_dismissed_music_for_run {
                    IslandTab::Music
                } else {
                    IslandTab::Quota
                };
            }
        }

        self.aria2_snap = snap;
        if rev_changed || was_active != self.downloads_active || prev_tab != self.active_tab {
            cx.notify();
        }
    }

    fn sync_rotated_cover(&mut self, window: &mut Window) {
        let Some(base) = self.media_snap.cover_base.as_ref() else {
            if let Some(old) = self.cover_dyn_tex.take() {
                window.remove_dynamic_texture(old);
            }
            self.cover_dyn_size = 0;
            self.cover_rotated_id = 0;
            self.cover_rotated_angle = -1.0;
            return;
        };
        let cover_id = self.media_snap.cover_id;
        let sz = base.size();
        let same_cover = self.cover_rotated_id == cover_id
            && self.cover_dyn_tex.is_some()
            && self.cover_dyn_size == sz;
        if same_cover && self.target_expanded && !self.animating {
            return;
        }
        let angle_delta = (self.cover_spin_rad - self.cover_rotated_angle).abs();
        if same_cover && angle_delta < 0.0020 {
            return;
        }
        if !base.render_rotated_into(self.cover_spin_rad, &mut self.cover_bgra_buf) {
            return;
        }
        let tex_size = gpui_kit::size(DevicePixels(sz as i32), DevicePixels(sz as i32));
        let stride = sz * 4;
        if self.cover_dyn_tex.is_none() || self.cover_dyn_size != sz {
            if let Some(old) = self.cover_dyn_tex.take() {
                window.remove_dynamic_texture(old);
            }
            if let Ok(tex) = window.create_dynamic_texture(tex_size, &self.cover_bgra_buf, stride) {
                self.cover_dyn_tex = Some(tex);
                self.cover_dyn_size = sz;
                self.cover_rotated_id = cover_id;
                self.cover_rotated_angle = self.cover_spin_rad;
            }
        } else if let Some(tex) = self.cover_dyn_tex {
            let full_bounds = Bounds {
                origin: point(DevicePixels(0), DevicePixels(0)),
                size: tex_size,
            };
            if window
                .update_dynamic_texture(tex, full_bounds, &self.cover_bgra_buf, stride)
                .is_ok()
            {
                self.cover_rotated_id = cover_id;
                self.cover_rotated_angle = self.cover_spin_rad;
            }
        }
    }

    fn sync_lyric_layouts(
        &mut self,
        window: &mut Window,
        t: &IslandTheme,
        now: Instant,
        ui_scale: f32,
    ) {
        if !self.music_active || !self.config.music_lyrics_enabled {
            self.pill_lyric_max_scroll = 0.0;
            self.pill_lyric_scroll_x = 0.0;
            self.pill_scroll_at = None;
            self.last_sweep_pos_ms = 0;
            self.pill_sweep_line = None;
            self.pill_sweep_x = 0.0;
            self.exp_sweep_line = None;
            self.exp_sweep_x = 0.0;
            return;
        }
        let pos_ms = self.lyric_pos_ms(self.media_snap.current_position_ms(now));
        let backward_seek = pos_ms.saturating_add(2_000) < self.last_sweep_pos_ms;
        self.last_sweep_pos_ms = pos_ms;
        let dur_ms = self.media_snap.duration_ms;
        let singing_idx = self.lyrics_data.active_line_if_singing(pos_ms, dur_ms);
        let Some(idx) = singing_idx else {
            self.pill_lyric_max_scroll = 0.0;
            self.pill_lyric_scroll_x = 0.0;
            self.pill_scroll_at = None;
            self.pill_sweep_line = None;
            self.pill_sweep_x = 0.0;
            self.exp_sweep_line = None;
            self.exp_sweep_x = 0.0;
            return;
        };
        let LyricsData::Synced { lines, .. } = &self.lyrics_data else {
            self.pill_lyric_max_scroll = 0.0;
            self.pill_lyric_scroll_x = 0.0;
            self.pill_scroll_at = None;
            self.pill_sweep_line = None;
            self.pill_sweep_x = 0.0;
            self.exp_sweep_line = None;
            self.exp_sweep_x = 0.0;
            return;
        };
        let line = &lines[idx];
        let end_ms = self.lyrics_data.line_end_hint(idx, dur_ms);
        let aligned = line.aligned_text();
        if aligned.is_empty() {
            self.pill_lyric_max_scroll = 0.0;
            self.pill_lyric_scroll_x = 0.0;
            self.pill_scroll_at = None;
            self.pill_sweep_line = None;
            self.pill_sweep_x = 0.0;
            self.exp_sweep_line = None;
            self.exp_sweep_x = 0.0;
            return;
        }

        let p = self.blend_progress();
        let is_playing = self.media_snap.status == PlaybackStatus::Playing;
        if p < 0.38 {
            let font_sz = 11.0 * ui_scale;
            let font_sz_q = (font_sz * 4.0).round() as u32;
            let weight = FontWeight::SEMIBOLD;
            let weight_q = weight.0.round() as u32;
            let need_shape = self.pill_lyric_layout.as_ref().is_none_or(|c| {
                c.key_text != aligned || c.font_sz_q != font_sz_q || c.weight_q != weight_q
            });
            if need_shape {
                let run = TextRun {
                    len: aligned.len(),
                    font: Font {
                        family: t.sans.clone(),
                        weight,
                        ..Default::default()
                    },
                    color: t.ink,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let layout = window.text_system().layout_line(
                    SharedString::from(aligned.clone()),
                    px(font_sz),
                    &[run],
                    None,
                );
                self.pill_lyric_layout = Some(CachedLyricLayout {
                    byte_len: aligned.len(),
                    key_text: aligned.clone(),
                    font_sz_q,
                    weight_q,
                    layout,
                });
                self.pill_lyric_scroll_x = 0.0;
                self.pill_sweep_line = None;
                self.pill_sweep_x = 0.0;
            }
            if let Some(ref cached) = self.pill_lyric_layout {
                let (b0, b1, frac, _crest) = line.sweep_byte_pos(pos_ms, end_ms);
                let total_w = cached.layout.width.as_f32();
                let x0 = cached
                    .layout
                    .x_for_index(b0.min(cached.byte_len))
                    .as_f32();
                let x1 = if b1 >= cached.byte_len {
                    total_w
                } else {
                    cached.layout.x_for_index(b1).as_f32()
                };
                let raw_sweep_x = x0 + (x1 - x0) * frac;
                let sweep_x =
                    if self.pill_sweep_line == Some(idx) && !backward_seek && is_playing {
                        raw_sweep_x.max(self.pill_sweep_x)
                    } else {
                        self.pill_sweep_line = Some(idx);
                        raw_sweep_x
                    };
                self.pill_sweep_x = sweep_x;
                let measured_vp = self.pill_lyric_vp_w.get();
                let dl_extra = if self.downloads_active { 31.5 } else { 0.0 };
                let viewport_w = if measured_vp > 20.0 {
                    measured_vp
                } else {
                    ((self.pill_w_cur - 122.0 - dl_extra) * ui_scale).max(60.0)
                };
                let max_scroll = (total_w - viewport_w).max(0.0);
                self.pill_lyric_max_scroll = max_scroll;
                let target_scroll = if max_scroll <= 0.5 {
                    0.0
                } else {
                    (sweep_x - viewport_w * 0.45).clamp(0.0, max_scroll)
                };
                let dt = self
                    .pill_scroll_at
                    .map_or(1.0 / 144.0, |prev| {
                        now.saturating_duration_since(prev).as_secs_f32()
                    })
                    .clamp(0.0005, 0.05);
                self.pill_scroll_at = Some(now);
                let sd = target_scroll - self.pill_lyric_scroll_x;
                if sd.abs() <= 0.15 {
                    self.pill_lyric_scroll_x = target_scroll;
                } else {
                    let k = 1.0 - (-dt / 0.14).exp();
                    self.pill_lyric_scroll_x += sd * k;
                }
            }
        }

        if p > 0.20 {
            let font_sz = 16.5 * ui_scale;
            let font_sz_q = (font_sz * 4.0).round() as u32;
            let weight = FontWeight::BOLD;
            let weight_q = weight.0.round() as u32;
            let need_shape = self.exp_lyric_layout.as_ref().is_none_or(|c| {
                c.key_text != aligned || c.font_sz_q != font_sz_q || c.weight_q != weight_q
            });
            if need_shape {
                let run = TextRun {
                    len: aligned.len(),
                    font: Font {
                        family: t.sans.clone(),
                        weight,
                        ..Default::default()
                    },
                    color: t.ink,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let layout = window.text_system().layout_line(
                    SharedString::from(aligned.clone()),
                    px(font_sz),
                    &[run],
                    None,
                );
                self.exp_lyric_layout = Some(CachedLyricLayout {
                    byte_len: aligned.len(),
                    key_text: aligned,
                    font_sz_q,
                    weight_q,
                    layout,
                });
                self.exp_sweep_line = None;
                self.exp_sweep_x = 0.0;
            }
            if let Some(ref cached) = self.exp_lyric_layout {
                let (b0, b1, frac, _crest) = line.sweep_byte_pos(pos_ms, end_ms);
                let total_w = cached.layout.width.as_f32();
                let x0 = cached
                    .layout
                    .x_for_index(b0.min(cached.byte_len))
                    .as_f32();
                let x1 = if b1 >= cached.byte_len {
                    total_w
                } else {
                    cached.layout.x_for_index(b1).as_f32()
                };
                let raw_sweep_x = x0 + (x1 - x0) * frac;
                let sweep_x =
                    if self.exp_sweep_line == Some(idx) && !backward_seek && is_playing {
                        raw_sweep_x.max(self.exp_sweep_x)
                    } else {
                        self.exp_sweep_line = Some(idx);
                        raw_sweep_x
                    };
                self.exp_sweep_x = sweep_x;
            }
        }
    }

    fn pick_pill_cover(&self) -> Option<CoverArt> {
        if let Some(tex) = self.cover_dyn_tex {
            return Some(CoverArt::Dynamic(tex));
        }
        self.media_snap.cover.clone().map(CoverArt::Static)
    }

    fn static_cover_art(&self) -> Option<CoverArt> {
        self.media_snap.cover.clone().map(CoverArt::Static)
    }

    fn current_lyric_offset_key(&self) -> Option<String> {
        let tr = self.media_snap.track.as_ref()?;
        let (artist, _) = lyrics::split_artist_album(&tr.artist, &tr.album);
        let key = format!(
            "{}|{}",
            tr.title.trim().to_ascii_lowercase(),
            artist.trim().to_ascii_lowercase()
        );
        if key == "|" { None } else { Some(key) }
    }

    fn effective_lyric_offset_ms(&self) -> i64 {
        if let Some(key) = self.current_lyric_offset_key() {
            if let Some(&v) = self.config.music_track_offsets.get(&key) {
                return v.clamp(-5_000, 5_000);
            }
        }
        self.config.music_lyric_offset_ms.clamp(-5_000, 5_000)
    }

    fn lyric_pos_ms(&self, pos_ms: u64) -> u64 {
        let off = self.effective_lyric_offset_ms();
        (pos_ms as i64).saturating_add(off).max(0) as u64
    }

    fn adjust_lyric_offset(&mut self, delta_ms: i64, reset: bool, cx: &mut Context<Self>) {
        let Some(key) = self.current_lyric_offset_key() else {
            return;
        };
        let next = if reset {
            0
        } else {
            self.effective_lyric_offset_ms()
                .saturating_add(delta_ms)
                .clamp(-5_000, 5_000)
        };
        if next == 0 {
            self.config.music_track_offsets.remove(&key);
        } else {
            self.config.music_track_offsets.insert(key, next);
        }
        self.pill_sweep_line = None;
        self.pill_sweep_x = 0.0;
        self.exp_sweep_line = None;
        self.exp_sweep_x = 0.0;
        self.last_sweep_pos_ms = 0;
        self.save_config();
        cx.notify();
    }

    fn advance_music_motion(&mut self, now: Instant, t: &IslandTheme) -> bool {
        if !self.music_active {
            self.lyric_anim_at = None;
            self.cover_spin_at = None;
            self.last_lyric_idx = None;
            return false;
        }

        // Smooth vinyl rotation (18s / turn) strictly while Playing; freezes cleanly when Paused.
        // Driven at native display refresh rate (VSync) via `window.request_animation_frame()` in `render()`.
        let is_playing = self.media_snap.status == PlaybackStatus::Playing;
        if is_playing {
            if let Some(prev) = self.cover_spin_at {
                let dt = now.saturating_duration_since(prev).as_secs_f32().clamp(0.0, 0.08);
                self.cover_spin_rad =
                    (self.cover_spin_rad + dt * (std::f32::consts::TAU / 18.0))
                        .rem_euclid(std::f32::consts::TAU);
            }
            self.cover_spin_at = Some(now);
        } else {
            self.cover_spin_at = None;
        }
        let dt = self
            .lyric_anim_at
            .map_or(1.0 / 60.0, |prev| now.saturating_duration_since(prev).as_secs_f32())
            .clamp(0.0005, 0.05);
        self.lyric_anim_at = Some(now);

        let pos_ms = self.lyric_pos_ms(self.media_snap.current_position_ms(now));
        let current_idx = if self.config.music_lyrics_enabled {
            self.lyrics_data.active_index(pos_ms)
        } else {
            None
        };

        if current_idx != self.last_lyric_idx {
            let delta_rows = match (self.last_lyric_idx, current_idx) {
                (Some(prev), Some(next)) => (next as f32 - prev as f32).clamp(-2.0, 2.0),
                _ => 0.0,
            };
            self.last_lyric_idx = current_idx;
            self.pill_lyric_scroll_x = 0.0;
            if delta_rows.abs() > 0.01 {
                self.spring_lyric_y.position = delta_rows * 30.0;
                self.spring_lyric_focus.position = 0.55;
                self.spring_pill_lyric.position = if delta_rows >= 0.0 { 1.0 } else { -1.0 };
            }
        }

        let mut active = false;
        if !SPRING_LYRIC_Y.is_settled(self.spring_lyric_y, 0.0, LYRIC_SPRING_EPSILON) {
            self.spring_lyric_y = SPRING_LYRIC_Y.step(self.spring_lyric_y, 0.0, dt);
            active = true;
        } else {
            self.spring_lyric_y = SpringState {
                position: 0.0,
                velocity: 0.0,
            };
        }
        if !SPRING_LYRIC_FOCUS.is_settled(self.spring_lyric_focus, 1.0, LYRIC_SPRING_EPSILON) {
            self.spring_lyric_focus = SPRING_LYRIC_FOCUS.step(self.spring_lyric_focus, 1.0, dt);
            active = true;
        } else {
            self.spring_lyric_focus = SpringState {
                position: 1.0,
                velocity: 0.0,
            };
        }
        if !SPRING_PILL_LYRIC.is_settled(self.spring_pill_lyric, 0.0, LYRIC_SPRING_EPSILON) {
            self.spring_pill_lyric = SPRING_PILL_LYRIC.step(self.spring_pill_lyric, 0.0, dt);
            active = true;
        } else {
            self.spring_pill_lyric = SpringState {
                position: 0.0,
                velocity: 0.0,
            };
        }

        // Smooth exponential color transition on track change (~450 ms settle).
        let target_rgba: Rgba = self.target_music_accent(t).into();
        let target_rgb = [target_rgba.r, target_rgba.g, target_rgba.b];
        if let Some(ref mut cur) = self.music_accent_rgb {
            let k = 1.0 - (-dt / 0.16).exp();
            let mut max_diff = 0.0_f32;
            for i in 0..3 {
                let d = target_rgb[i] - cur[i];
                max_diff = max_diff.max(d.abs());
                cur[i] += d * k;
            }
            if max_diff > 0.004 {
                active = true;
            } else {
                *cur = target_rgb;
            }
        } else {
            self.music_accent_rgb = Some(target_rgb);
        }

        if !active {
            self.lyric_anim_at = None;
        }
        active
    }

    fn switch_to_tab(&mut self, tab: IslandTab, cx: &mut Context<Self>) {
        if tab == IslandTab::Music && !self.music_active {
            return;
        }
        if tab == IslandTab::Downloads && !self.downloads_active {
            return;
        }
        self.active_tab = tab;
        if self.music_active {
            self.user_dismissed_music_for_run = tab != IslandTab::Music;
        }
        if self.downloads_active {
            self.user_dismissed_downloads_for_run = tab != IslandTab::Downloads;
        }
        cx.notify();
    }

    fn poll_hover_state(&mut self, cx: &mut Context<Self>) {
        let hwnd = dock::make_hwnd(self.hwnd_raw);
        let scale = dock::scale_factor_for(hwnd);
        if (scale - self.last_dpi_scale).abs() > 0.001 {
            self.last_dpi_scale = scale;
            self.last_rgn = None;
            if !self.dragging && !self.resizing {
                self.reposition();
            }
            cx.notify();
        }
        if self.dragging || self.resizing || self.hidden_by_user || self.hidden_by_fullscreen {
            self.hover_enter_since = None;
            self.hover_leave_since = None;
            return;
        }
        let sub = self.current_subrect();
        let hitting_pill = dock::is_cursor_hitting_hwnd(hwnd)
            && dock::is_cursor_inside_subrect(hwnd, sub, scale, 2.0);
        let inside_expanded = dock::is_cursor_inside_subrect(hwnd, sub, scale, 8.0);

        if self.suppress_hover_until_leave {
            if !hitting_pill && !inside_expanded {
                self.suppress_hover_until_leave = false;
            }
            self.hover_enter_since = None;
            if !self.target_expanded {
                return;
            }
        }

        if !self.target_expanded {
            self.hover_leave_since = None;
            if self.config.hover_expand && hitting_pill {
                if self.blend_progress() > 0.05 {
                    self.hover_enter_since = None;
                    self.start_morph(true, cx);
                } else {
                    let since = *self.hover_enter_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= HOVER_EXPAND_DELAY {
                        self.hover_enter_since = None;
                        self.start_morph(true, cx);
                    }
                }
            } else {
                self.hover_enter_since = None;
            }
        } else {
            self.hover_enter_since = None;
            if self.pinned {
                self.hover_leave_since = None;
                return;
            }
            if inside_expanded {
                self.hover_leave_since = None;
            } else {
                if self.hover_day.is_some() {
                    self.hover_day = None;
                    cx.notify();
                }
                let since = *self.hover_leave_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= HOVER_COLLAPSE_DELAY {
                    self.hover_leave_since = None;
                    self.start_morph(false, cx);
                }
            }
        }
    }

    fn begin_drag_or_click(&mut self, toggle_on_click: bool, cx: &mut Context<Self>) {
        let hwnd_raw = self.hwnd_raw;
        let hwnd = dock::make_hwnd(hwnd_raw);
        let (Some(start_cursor), Some(start_rect)) = (dock::cursor_pos(), dock::window_rect(hwnd))
        else {
            if toggle_on_click {
                let next = !self.target_expanded;
                self.pinned = next;
                if !next {
                    self.suppress_hover_until_leave = true;
                    self.hover_enter_since = None;
                    self.hover_leave_since = None;
                }
                self.start_morph(next, cx);
            }
            return;
        };
        let locked = self.config.locked;
        self.dragging = true;

        cx.spawn(async move |this, cx| {
            let mut dragged = false;
            let mut last_drag_dpi = dock::scale_factor_for(hwnd);

            while dock::left_button_down() {
                if !locked {
                    if let Some((cx_pos, cy_pos)) = dock::cursor_pos() {
                        let dx = cx_pos - start_cursor.0;
                        let dy = cy_pos - start_cursor.1;
                        if dx.abs() > 4 || dy.abs() > 4 {
                            dragged = true;
                        }
                        if dragged {
                            dock::move_only(hwnd, start_rect.left + dx, start_rect.top + dy);
                            let now_dpi = dock::scale_factor_for(hwnd);
                            if (now_dpi - last_drag_dpi).abs() > 0.001 {
                                last_drag_dpi = now_dpi;
                                let _ = this.update(cx, |view, cx| {
                                    view.last_dpi_scale = now_dpi;
                                    view.last_rgn = None;
                                    view.sync_window_region_with_dpi(
                                        view.current_subrect(),
                                        now_dpi,
                                        true,
                                    );
                                    cx.notify();
                                });
                            }
                        }
                    }
                }
                cx.background_executor()
                    .timer(Duration::from_millis(8))
                    .await;
            }

            let _ = this.update(cx, |view, cx| {
                view.dragging = false;
                if dragged {
                    let hwnd = dock::make_hwnd(view.hwnd_raw);
                    if let (Some(win_r), Some((mon, work))) =
                        (dock::window_rect(hwnd), dock::monitor_bounds(hwnd))
                    {
                        let scale = dock::scale_factor_for(hwnd);
                        let vis_rect =
                            dock::visible_screen_rect(win_r, view.current_subrect(), scale);
                        let (edge, ratio, free_pos) = dock::detect_snap(
                            vis_rect,
                            mon,
                            work,
                            view.effective_ui_scale(),
                            scale,
                        );
                        view.dock_override = None;
                        view.config.dock_edge = edge;
                        view.config.edge_ratio = ratio;
                        if let Some((fx, fy)) = free_pos {
                            view.config.free_x = Some(fx);
                            view.config.free_y = Some(fy);
                        } else {
                            view.config.free_x = None;
                            view.config.free_y = None;
                        }
                        view.last_dpi_scale = scale;
                        view.last_rgn = None;
                        view.save_config();
                        view.reposition();
                        view.sync_tray();
                        cx.notify();

                        // Post-drop settle pass for cross-DPI monitor transitions where
                        // WM_DPICHANGED / GPUI swapchain resize arrives asynchronously.
                        cx.spawn(async move |this, cx| {
                            for delay_ms in [40_u64, 150] {
                                cx.background_executor()
                                    .timer(Duration::from_millis(delay_ms))
                                    .await;
                                let _ = this.update(cx, |view, cx| {
                                    if view.dragging || view.resizing {
                                        return;
                                    }
                                    let hwnd = dock::make_hwnd(view.hwnd_raw);
                                    view.last_dpi_scale = dock::scale_factor_for(hwnd);
                                    view.last_rgn = None;
                                    view.reposition();
                                    cx.notify();
                                });
                            }
                        })
                        .detach();
                    }
                } else if toggle_on_click {
                    let next = !view.target_expanded;
                    view.pinned = next;
                    if !next {
                        view.suppress_hover_until_leave = true;
                        view.hover_enter_since = None;
                        view.hover_leave_since = None;
                    }
                    view.start_morph(next, cx);
                }
            });
        })
        .detach();
    }

    fn apply_dock_corners(&self, d: Div, radius: f32) -> Div {
        match self.effective_dock() {
            DockEdge::Top => d.rounded_bl(px(radius)).rounded_br(px(radius)),
            DockEdge::Bottom => d.rounded_tl(px(radius)).rounded_tr(px(radius)),
            DockEdge::Left => d.rounded_tr(px(radius)).rounded_br(px(radius)),
            DockEdge::Right => d.rounded_tl(px(radius)).rounded_bl(px(radius)),
            DockEdge::Free => d.rounded(px(radius)),
        }
    }

    fn render_pill_horizontal(
        &self,
        t: &IslandTheme,
        ui_scale: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if self.downloads_active && self.active_tab == IslandTab::Downloads {
            return self.render_download_pill_horizontal(t, ui_scale, cx);
        }
        if self.music_active && self.active_tab == IslandTab::Music {
            return self.render_music_pill_horizontal(t, ui_scale, cx);
        }
        let s = |v: f32| px(v * ui_scale);
        let mode = self.config.usage_display;
        let win_cell = pill_account_cell(
            "Win",
            self.win_quota.as_ref(),
            self.win_loading,
            mode,
            t.win_accent,
            ui_scale,
            t,
        );
        let wsl_cell = pill_account_cell(
            "WSL",
            self.wsl_quota.as_ref(),
            self.wsl_loading,
            mode,
            t.wsl_accent,
            ui_scale,
            t,
        );

        let mut pill = div()
            .id("island-pill-h")
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .gap(s(if self.music_active { 10.0 } else { 11.0 }))
            .px(s(12.0))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.begin_drag_or_click(true, cx)),
            )
            .child(win_cell)
            .child(div().w(px(1.0)).h(s(20.0)).bg(t.rule))
            .child(wsl_cell);

        if self.music_active {
            let now = Instant::now();
            let pos_ms = self.media_snap.current_position_ms(now);
            let progress = if self.media_snap.duration_ms > 0 {
                (pos_ms as f32 / self.media_snap.duration_ms as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let accent = self.resolve_music_accent(t);
            let is_playing = self.media_snap.status == PlaybackStatus::Playing;
            let mini_art = render_circular_cover_with_ring(
                self.pick_pill_cover(),
                28.0,
                20.0,
                1.8,
                9.5,
                progress,
                accent,
                is_playing,
                self.config.music_glow_enabled,
                false,
                false,
                pos_ms,
                ui_scale,
                t,
            );
            let status_dot = div()
                .absolute()
                .right(px(-ui_scale))
                .bottom(px(-ui_scale))
                .w(s(9.0))
                .h(s(9.0))
                .rounded_full()
                .bg(if is_playing { accent } else { t.ink_dim })
                .border(s(1.5))
                .border_color(t.island_bg);

            pill = pill.child(
                div()
                    .id("pill-switch-to-music-h")
                    .relative()
                    .w(s(28.0))
                    .h(s(28.0))
                    .flex_shrink_0()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|st| st.opacity(0.9))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.switch_to_tab(IslandTab::Music, cx);
                    }))
                    .child(mini_art)
                    .child(status_dot),
            );
        }

        if self.downloads_active {
            pill = pill.child(self.render_mini_download_dot(ui_scale, t, cx));
        }

        pill
    }

    fn render_mini_download_dot(
        &self,
        ui_scale: f32,
        t: &IslandTheme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let s = |v: f32| px(v * ui_scale);
        let done = self.aria2_snap.is_showing_done(
            Duration::from_secs(self.config.aria2_done_hide_secs),
            Instant::now(),
        );
        let accent = if done {
            if t.is_dark {
                Hsla { h: 0.43, s: 0.68, l: 0.56, a: 1.0 }
            } else {
                Hsla { h: 0.43, s: 0.80, l: 0.34, a: 1.0 }
            }
        } else {
            t.win_accent
        };
        let p = if done {
            1.0
        } else {
            self.aria2_snap.aggregate_progress
        };
        div()
            .id("pill-switch-to-dl-h")
            .relative()
            .w(s(24.0))
            .h(s(24.0))
            .flex_shrink_0()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|st| st.opacity(0.9))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|view, _, _, cx| {
                view.switch_to_tab(IslandTab::Downloads, cx);
            }))
            .child(cover_progress_ring(CoverRingSpec {
                size: 24.0 * ui_scale,
                stroke: 2.0 * ui_scale,
                progress: p,
                accent,
                track: t.rule,
                show_bead: false,
                is_dark: t.is_dark,
                show_glow: false,
            }))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(render_download_glyph(done, 10.5 * ui_scale, accent)),
            )
    }

    fn render_download_pill_horizontal(
        &self,
        t: &IslandTheme,
        ui_scale: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let s = |v: f32| px(v * ui_scale);
        let done = self.aria2_snap.is_showing_done(
            Duration::from_secs(self.config.aria2_done_hide_secs),
            Instant::now(),
        );
        let primary = self.aria2_snap.primary_task();
        let is_err = primary.is_some_and(|task| task.status == DownloadStatus::Error);
        let accent = if is_err {
            t.crit
        } else if done {
            if t.is_dark {
                Hsla { h: 0.43, s: 0.68, l: 0.56, a: 1.0 }
            } else {
                Hsla { h: 0.43, s: 0.80, l: 0.34, a: 1.0 }
            }
        } else if t.is_dark {
            Hsla { h: 0.59, s: 0.78, l: 0.66, a: 1.0 }
        } else {
            Hsla { h: 0.60, s: 0.78, l: 0.46, a: 1.0 }
        };
        let progress = if done {
            1.0
        } else {
            self.aria2_snap.aggregate_progress.clamp(0.0, 1.0)
        };
        let pct = (progress * 100.0).round() as i32;
        let title = primary.map(|p| p.name.as_str()).unwrap_or("aria2c 下载");
        let status_label = if is_err {
            "下载失败".to_string()
        } else if done {
            "下载完成".to_string()
        } else if self.aria2_snap.active.is_empty() {
            "等待中".to_string()
        } else {
            let count = self.aria2_snap.active.len();
            if count > 1 {
                format!(
                    "下载中 ({count}) · {}",
                    aria2::format_speed(self.aria2_snap.total_speed_bps)
                )
            } else {
                format!(
                    "下载中 · {}",
                    aria2::format_speed(self.aria2_snap.total_speed_bps)
                )
            }
        };

        let switch_agy = div()
            .id("pill-dl-to-agy-h")
            .w(s(40.0))
            .h(s(22.0))
            .flex_shrink_0()
            .rounded(s(6.5))
            .bg(t.surface_subtle)
            .border_1()
            .border_color(t.badge_border)
            .flex()
            .items_center()
            .justify_center()
            .gap(s(2.5))
            .cursor_pointer()
            .hover(|st| st.bg(t.hover_bg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|view, _, _, cx| {
                view.switch_to_tab(IslandTab::Quota, cx);
            }))
            .child(svg().path("icons/gauge.svg").size(s(9.5)).text_color(t.ink_secondary))
            .child(
                div()
                    .text_size(s(8.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.ink_secondary)
                    .child("AGY"),
            );

        let icon_ring = div()
            .relative()
            .w(s(28.0))
            .h(s(28.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(cover_progress_ring(CoverRingSpec {
                size: 28.0 * ui_scale,
                stroke: 2.0 * ui_scale,
                progress,
                accent,
                track: t.rule,
                show_bead: false,
                is_dark: t.is_dark,
                show_glow: false,
            }))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(render_download_glyph(done, 12.0 * ui_scale, accent)),
            );

        let mut row = div()
            .id("island-dl-pill-h")
            .size_full()
            .flex()
            .items_center()
            .pl(s(8.0))
            .pr(s(9.0))
            .gap(s(8.0))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.begin_drag_or_click(true, cx)),
            )
            .child(icon_ring)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(s(2.5))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(s(6.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(s(10.5))
                                    .line_height(s(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .truncate()
                                    .child(title.to_string()),
                            )
                            .child(
                                div()
                                    .font(t.mono.clone())
                                    .text_size(s(9.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(accent)
                                    .flex_shrink_0()
                                    .child(if done {
                                        "100%".to_string()
                                    } else {
                                        format!("{pct}%")
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(s(3.0))
                            .rounded_full()
                            .bg(t.rule)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui_kit::relative(progress))
                                    .rounded_full()
                                    .bg(accent),
                            ),
                    )
                    .child(
                        div()
                            .text_size(s(8.5))
                            .line_height(s(10.5))
                            .text_color(if done || is_err { accent } else { t.ink_dim })
                            .truncate()
                            .child(status_label),
                    ),
            );

        if self.music_active {
            row = row.child(
                div()
                    .id("pill-dl-to-music-h")
                    .w(s(22.0))
                    .h(s(22.0))
                    .flex_shrink_0()
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|st| st.bg(t.hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.switch_to_tab(IslandTab::Music, cx);
                    }))
                    .child(
                        svg()
                            .path("icons/music.svg")
                            .size(s(11.0))
                            .text_color(t.ink_secondary),
                    ),
            );
        }

        row.child(div().w(px(1.0)).h(s(16.0)).flex_shrink_0().bg(t.rule))
            .child(switch_agy)
    }

    fn render_music_pill_horizontal(
        &self,
        t: &IslandTheme,
        ui_scale: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let s = |v: f32| px(v * ui_scale);
        let now = Instant::now();
        let pos_ms = self.media_snap.current_position_ms(now);
        let lpos_ms = self.lyric_pos_ms(pos_ms);
        let dur_ms = self.media_snap.duration_ms;
        let is_playing = self.media_snap.status == PlaybackStatus::Playing;
        let accent = self.resolve_music_accent(t);
        let glow = self.config.music_glow_enabled;
        let track_progress = if dur_ms > 0 {
            (pos_ms as f32 / dur_ms as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let title = self
            .media_snap
            .track
            .as_ref()
            .map(|tr| tr.title.as_str())
            .unwrap_or("正在播放");
        let artist = self
            .media_snap
            .track
            .as_ref()
            .map(|tr| tr.artist.as_str())
            .unwrap_or("");
        let singing_idx = if self.config.music_lyrics_enabled {
            self.lyrics_data.active_line_if_singing(lpos_ms, dur_ms)
        } else {
            None
        };
        let active_lyric = singing_idx.and_then(|idx| match &self.lyrics_data {
            LyricsData::Synced { lines, .. } => lines.get(idx).map(|l| l.text.as_str()),
            _ => None,
        });
        let top_line = active_lyric.unwrap_or(title).to_string();
        let sub_line = if !is_playing {
            if artist.is_empty() {
                format!("已暂停 · {title}")
            } else {
                format!("已暂停 · {title} · {artist}")
            }
        } else if active_lyric.is_some() {
            if artist.is_empty() {
                title.to_string()
            } else {
                format!("{title} · {artist}")
            }
        } else if artist.is_empty() {
            self.media_snap.source_label.clone()
        } else {
            format!("{artist} · {}", self.media_snap.source_label)
        };

        let cover = render_circular_cover_with_ring(
            self.pick_pill_cover(),
            30.0,
            21.0,
            1.9,
            10.0,
            track_progress,
            accent,
            is_playing,
            glow,
            false,
            is_playing && track_progress > 0.01,
            pos_ms,
            ui_scale,
            t,
        );
        let eq = render_mini_eq(is_playing, pos_ms, 9.5, ui_scale, accent, t.ink_dim);

        let switch_agy = div()
            .id("pill-switch-to-agy-h")
            .w(s(40.0))
            .h(s(22.0))
            .flex_shrink_0()
            .rounded(s(6.5))
            .bg(t.surface_subtle)
            .border_1()
            .border_color(t.badge_border)
            .flex()
            .items_center()
            .justify_center()
            .gap(s(2.5))
            .cursor_pointer()
            .hover(|st| st.bg(t.hover_bg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|view, _, _, cx| {
                view.switch_to_tab(IslandTab::Quota, cx);
            }))
            .child(
                svg()
                    .path("icons/gauge.svg")
                    .size(s(9.5))
                    .text_color(t.ink_secondary),
            )
            .child(
                div()
                    .text_size(s(8.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.ink_secondary)
                    .child("AGY"),
            );

        // Spring slide & fade on lyric change inside the horizontal pill.
        let pill_slide_t = self.spring_pill_lyric.position.clamp(-1.0, 1.0);
        let top_offset_y = pill_slide_t * 8.0 * ui_scale;
        let top_alpha = (1.0 - pill_slide_t.abs() * 0.72).clamp(0.25, 1.0);

        let pill = div()
            .id("island-music-pill-h")
            .relative()
            .size_full()
            .overflow_hidden()
            .flex()
            .items_center()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.begin_drag_or_click(true, cx)),
            );

        // Cached `LineLayout` pixel-smooth karaoke sweep with soft left/right edge feathers.
        let pill_top_el = if let (Some(idx), Some(cached)) = (singing_idx, self.pill_lyric_layout.as_ref()) {
            let LyricsData::Synced { lines, .. } = &self.lyrics_data else {
                unreachable!()
            };
            let line = &lines[idx];
            let end_ms = self.lyrics_data.line_end_hint(idx, dur_ms);
            let (b0, b1, frac, crest) = line.sweep_byte_pos(lpos_ms, end_ms);
            let sweep_x = if self.pill_sweep_line == Some(idx) {
                self.pill_sweep_x
            } else {
                let total_w = cached.layout.width.as_f32();
                let x0 = cached.layout.x_for_index(b0.min(cached.byte_len)).as_f32();
                let x1 = if b1 >= cached.byte_len {
                    total_w
                } else {
                    cached.layout.x_for_index(b1).as_f32()
                };
                x0 + (x1 - x0) * frac
            };
            let dim_color = t.ink_muted.opacity(if t.is_dark { 0.42 } else { 0.46 });
            let sung_color = t.ink;
            let peak_color = if t.is_dark {
                lerp_hsla(
                    Hsla { h: 0.0, s: 0.0, l: 1.0, a: 1.0 },
                    accent,
                    0.32,
                )
            } else {
                accent
            };
            let scroll_x = self.pill_lyric_scroll_x;
            let max_scroll = self.pill_lyric_max_scroll;
            let mut vp = div()
                .relative()
                .w_full()
                .h(s(14.5))
                .overflow_hidden()
                .child(render_karaoke_line_canvas(
                    cached.layout.clone(),
                    cached.byte_len,
                    sweep_x,
                    crest,
                    scroll_x,
                    false,
                    14.5 * ui_scale,
                    dim_color,
                    sung_color,
                    peak_color,
                    accent,
                    glow,
                    ui_scale,
                    t.is_dark,
                    Some(self.pill_lyric_vp_w.clone()),
                ));
            if scroll_x > 1.0 {
                vp = vp.child(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .top(px(0.0))
                        .bottom(px(0.0))
                        .w(s(14.0))
                        .bg(linear_gradient(
                            90.0,
                            linear_color_stop(t.island_bg, 0.0),
                            linear_color_stop(t.island_bg.opacity(0.0), 1.0),
                        )),
                );
            }
            if scroll_x + 1.0 < max_scroll {
                vp = vp.child(
                    div()
                        .absolute()
                        .right(px(0.0))
                        .top(px(0.0))
                        .bottom(px(0.0))
                        .w(s(14.0))
                        .bg(linear_gradient(
                            270.0,
                            linear_color_stop(t.island_bg, 0.0),
                            linear_color_stop(t.island_bg.opacity(0.0), 1.0),
                        )),
                );
            }
            vp
        } else {
            div()
                .h(s(14.5))
                .text_size(s(11.0))
                .line_height(s(14.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.ink)
                .truncate()
                .child(top_line)
        };

        // Solid pill background without gradient wash (user preference).
        let mut row = div()
            .relative()
            .size_full()
            .flex()
            .items_center()
            .pl(s(8.0))
            .pr(s(9.0))
            .gap(s(7.5))
            .child(cover)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(
                        div()
                            .relative()
                            .top(px(top_offset_y))
                            .opacity(top_alpha)
                            .overflow_hidden()
                            .child(pill_top_el),
                    )
                    .child(
                        div()
                            .text_size(s(9.0))
                            .line_height(s(11.5))
                            .text_color(t.ink_dim)
                            .truncate()
                            .child(sub_line),
                    ),
            )
            .child(eq);
        if self.downloads_active {
            row = row.child(self.render_mini_download_dot(ui_scale, t, cx));
        }
        pill.child(
            row.child(div().w(px(1.0)).h(s(16.0)).flex_shrink_0().bg(t.rule))
                .child(switch_agy),
        )
    }

    fn render_pill_vertical(
        &self,
        t: &IslandTheme,
        ui_scale: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if self.downloads_active && self.active_tab == IslandTab::Downloads {
            return self.render_download_pill_vertical(t, ui_scale, cx);
        }
        if self.music_active && self.active_tab == IslandTab::Music {
            return self.render_music_pill_vertical(t, ui_scale, cx);
        }
        let s = |v: f32| px(v * ui_scale);
        let mode = self.config.usage_display;
        let win_block = vertical_account_block(
            "Win",
            self.win_quota.as_ref(),
            self.win_loading,
            mode,
            t.win_accent,
            ui_scale,
            t,
        );
        let wsl_block = vertical_account_block(
            "WSL",
            self.wsl_quota.as_ref(),
            self.wsl_loading,
            mode,
            t.wsl_accent,
            ui_scale,
            t,
        );

        let mut pill = div()
            .id("island-pill-v")
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(s(if self.music_active { 8.0 } else { 10.0 }))
            .py(s(12.0))
            .px(s(8.0))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.begin_drag_or_click(true, cx)),
            )
            .child(win_block)
            .child(div().w(s(46.0)).h(px(1.0)).bg(t.rule))
            .child(wsl_block);

        if self.music_active {
            let accent = self.resolve_music_accent(t);
            let is_playing = self.media_snap.status == PlaybackStatus::Playing;
            let mini_cover = render_circular_cover_only(
                self.pick_pill_cover(),
                16.0,
                8.0,
                is_playing,
                0,
                ui_scale,
                t,
            );
            pill = pill.child(
                div()
                    .id("pill-switch-to-music-v")
                    .px(s(8.0))
                    .h(s(22.0))
                    .rounded_full()
                    .bg(accent.opacity(if t.is_dark { 0.14 } else { 0.10 }))
                    .border_1()
                    .border_color(accent.opacity(0.28))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(s(4.0))
                    .cursor_pointer()
                    .hover(|st| st.bg(accent.opacity(0.24)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.switch_to_tab(IslandTab::Music, cx);
                    }))
                    .child(mini_cover)
                    .child(
                        div()
                            .text_size(s(8.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(accent)
                            .child("返回"),
                    ),
            );
        }

        pill
    }

    fn render_download_pill_vertical(
        &self,
        t: &IslandTheme,
        ui_scale: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let s = |v: f32| px(v * ui_scale);
        let done = self.aria2_snap.is_showing_done(
            Duration::from_secs(self.config.aria2_done_hide_secs),
            Instant::now(),
        );
        let primary = self.aria2_snap.primary_task();
        let is_err = primary.is_some_and(|task| task.status == DownloadStatus::Error);
        let accent = if is_err {
            t.crit
        } else if done {
            if t.is_dark {
                Hsla { h: 0.43, s: 0.68, l: 0.56, a: 1.0 }
            } else {
                Hsla { h: 0.43, s: 0.80, l: 0.34, a: 1.0 }
            }
        } else if t.is_dark {
            Hsla { h: 0.59, s: 0.78, l: 0.66, a: 1.0 }
        } else {
            Hsla { h: 0.60, s: 0.78, l: 0.46, a: 1.0 }
        };
        let progress = if done {
            1.0
        } else {
            self.aria2_snap.aggregate_progress.clamp(0.0, 1.0)
        };
        let pct = (progress * 100.0).round() as i32;
        let label = if is_err {
            "下载失败"
        } else if done {
            "下载完成"
        } else {
            "下载中"
        };

        div()
            .id("island-dl-pill-v")
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px(s(8.0))
            .py(s(10.0))
            .gap(s(6.0))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.begin_drag_or_click(true, cx)),
            )
            .child(
                div()
                    .relative()
                    .w(s(48.0))
                    .h(s(48.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(cover_progress_ring(CoverRingSpec {
                        size: 48.0 * ui_scale,
                        stroke: 3.0 * ui_scale,
                        progress,
                        accent,
                        track: t.rule,
                        show_bead: false,
                        is_dark: t.is_dark,
                        show_glow: false,
                    }))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(if done {
                                render_download_glyph(true, 18.0 * ui_scale, accent)
                            } else {
                                div()
                                    .font(t.mono.clone())
                                    .text_size(s(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.ink)
                                    .child(format!("{pct}%"))
                                    .into_any_element()
                            }),
                    ),
            )
            .child(
                div()
                    .text_size(s(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if done || is_err { accent } else { t.ink_secondary })
                    .child(label),
            )
            .child(
                div()
                    .w(s(64.0))
                    .h(s(3.0))
                    .rounded_full()
                    .bg(t.rule)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(gpui_kit::relative(progress))
                            .rounded_full()
                            .bg(accent),
                    ),
            )
            .child(div().my(s(2.0)).w(s(44.0)).h(px(1.0)).bg(t.rule))
            .child(
                div()
                    .id("pill-dl-to-agy-v")
                    .w(s(54.0))
                    .h(s(22.0))
                    .rounded(s(6.5))
                    .bg(t.surface_subtle)
                    .border_1()
                    .border_color(t.badge_border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(s(2.5))
                    .cursor_pointer()
                    .hover(|st| st.bg(t.hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.switch_to_tab(IslandTab::Quota, cx);
                    }))
                    .child(svg().path("icons/gauge.svg").size(s(9.5)).text_color(t.ink_secondary))
                    .child(
                        div()
                            .text_size(s(8.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.ink_secondary)
                            .child("AGY"),
                    ),
            )
    }

    fn render_music_pill_vertical(
        &self,
        t: &IslandTheme,
        ui_scale: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let s = |v: f32| px(v * ui_scale);
        let pos_ms = self.media_snap.current_position_ms(Instant::now());
        let dur_ms = self.media_snap.duration_ms;
        let is_playing = self.media_snap.status == PlaybackStatus::Playing;
        let accent = self.resolve_music_accent(t);
        let progress = if dur_ms > 0 {
            (pos_ms as f32 / dur_ms as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let title = self
            .media_snap
            .track
            .as_ref()
            .map(|tr| tr.title.as_str())
            .unwrap_or("音乐")
            .to_string();
        let artist = self
            .media_snap
            .track
            .as_ref()
            .map(|tr| tr.artist.as_str())
            .unwrap_or("");
        let sub = if is_playing {
            if artist.is_empty() {
                lyrics::format_mmss(pos_ms)
            } else {
                format!("{} · {artist}", lyrics::format_mmss(pos_ms))
            }
        } else {
            "已暂停".to_string()
        };

        let cover = render_circular_cover_with_ring(
            self.pick_pill_cover(),
            56.0,
            44.0,
            2.3,
            18.0,
            progress,
            accent,
            is_playing,
            self.config.music_glow_enabled,
            false,
            is_playing && progress > 0.01,
            pos_ms,
            ui_scale,
            t,
        );

        div()
            .id("island-music-pill-v")
            .relative()
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px(s(8.0))
            .py(s(10.0))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.begin_drag_or_click(true, cx)),
            )
            .child(cover)
            .child(
                div()
                    .mt(s(7.0))
                    .w(s(72.0))
                    .text_size(s(10.0))
                    .line_height(s(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .text_center()
                    .truncate()
                    .child(title),
            )
            .child(
                div()
                    .mt(s(2.0))
                    .w(s(72.0))
                    .font(t.mono.clone())
                    .text_size(s(8.5))
                    .line_height(s(12.0))
                    .text_color(t.ink_dim)
                    .text_center()
                    .truncate()
                    .child(sub),
            )
            .child(div().mt(s(8.0)).mb(s(8.0)).w(s(44.0)).h(px(1.0)).bg(t.rule))
            .child(
                div()
                    .id("pill-switch-to-agy-v")
                    .w(s(54.0))
                    .h(s(22.0))
                    .rounded(s(6.5))
                    .bg(t.surface_subtle)
                    .border_1()
                    .border_color(t.badge_border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(s(2.5))
                    .cursor_pointer()
                    .hover(|st| st.bg(t.hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.switch_to_tab(IslandTab::Quota, cx);
                    }))
                    .child(
                        svg()
                            .path("icons/gauge.svg")
                            .size(s(9.5))
                            .text_color(t.ink_secondary),
                    )
                    .child(
                        div()
                            .text_size(s(8.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.ink_secondary)
                            .child("AGY"),
                    ),
            )
    }

    fn render_expanded(
        &self,
        t: &IslandTheme,
        ui_scale: f32,
        max_scale: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let s = |v: f32| px(v * ui_scale);
        let edge = self.effective_dock();
        let mode = self.config.usage_display;
        let updated_str = self
            .last_updated_at
            .and_then(|ts| Local.timestamp_opt(ts, 0).single())
            .map(|dt| format!("更新 {}", dt.format("%H:%M:%S")))
            .unwrap_or_else(|| "等待数据".to_string());
        let left_secs = self
            .next_refresh_at
            .saturating_duration_since(Instant::now())
            .as_secs();
        let next_str = if self.win_loading || self.wsl_loading {
            "刷新中…".to_string()
        } else {
            format!("{}后刷新", duration_zh(left_secs as i64))
        };

        let dock_icon = match edge {
            DockEdge::Top => "icons/panel-top.svg",
            DockEdge::Right => "icons/panel-right.svg",
            DockEdge::Left => "icons/panel-left.svg",
            DockEdge::Bottom => "icons/panel-bottom.svg",
            DockEdge::Free => "icons/layout-dashboard.svg",
        };
        let pin_icon = if self.pinned {
            "icons/pin-off.svg"
        } else {
            "icons/pin.svg"
        };
        let theme_icon = if t.is_dark {
            "icons/sun.svg"
        } else {
            "icons/moon.svg"
        };

        let is_rem = mode == UsageDisplay::Remaining;
        let seg_btn = |id: &'static str, text: &'static str, active: bool, target: UsageDisplay| {
            let mut el = div()
                .id(id)
                .px(s(7.0))
                .py(s(2.0))
                .rounded(s(6.0))
                .text_size(s(10.0))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _, _, cx| {
                    if view.config.usage_display != target {
                        view.config.usage_display = target;
                        view.save_config();
                        view.sync_tray();
                        cx.notify();
                    }
                }))
                .child(text);
            if active {
                el = el
                    .bg(t.active_bg)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink);
            } else {
                el = el
                    .text_color(t.ink_muted)
                    .hover(|st| st.text_color(t.ink));
            }
            el
        };

        let segmented_mode = div()
            .flex()
            .items_center()
            .gap(s(2.0))
            .p(s(2.0))
            .rounded(s(8.0))
            .bg(t.surface_subtle)
            .border_1()
            .border_color(t.badge_border)
            .child(seg_btn(
                "btn-mode-remaining",
                UsageDisplay::Remaining.label_zh(),
                is_rem,
                UsageDisplay::Remaining,
            ))
            .child(seg_btn(
                "btn-mode-used",
                UsageDisplay::Used.label_zh(),
                !is_rem,
                UsageDisplay::Used,
            ));

        let is_music_tab = self.music_active && self.active_tab == IslandTab::Music;
        let is_downloads_tab = self.downloads_active && self.active_tab == IslandTab::Downloads;
        let header_title = if is_downloads_tab {
            "下载进度"
        } else if is_music_tab {
            "正在播放"
        } else {
            "Antigravity"
        };
        let header_subtitle = if is_downloads_tab {
            let done = self.aria2_snap.is_showing_done(
                Duration::from_secs(self.config.aria2_done_hide_secs),
                Instant::now(),
            );
            if done {
                "aria2c · 下载完成".to_string()
            } else if !self.aria2_snap.active.is_empty() {
                format!(
                    "aria2c · {} 项进行中 · {}",
                    self.aria2_snap.active.len(),
                    aria2::format_speed(self.aria2_snap.total_speed_bps)
                )
            } else {
                "aria2c · 等待中".to_string()
            }
        } else if is_music_tab {
            let state_label = match self.media_snap.status {
                PlaybackStatus::Playing => "播放中",
                PlaybackStatus::Paused => "已暂停",
                PlaybackStatus::Stopped => "已停止",
            };
            format!("{} · {state_label}", self.media_snap.source_label)
        } else {
            format!("{updated_str} · {next_str}")
        };

        let header_switch = if self.music_active || self.downloads_active {
            let tab_btn = |id: &'static str, label: &'static str, target: IslandTab| {
                let active = self.active_tab == target;
                let mut el = div()
                    .id(id)
                    .px(s(7.0))
                    .py(s(2.0))
                    .rounded(s(6.0))
                    .text_size(s(10.0))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.switch_to_tab(target, cx);
                    }))
                    .child(label);
                if active {
                    el = el
                        .bg(t.active_bg)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.ink);
                } else {
                    el = el.text_color(t.ink_muted).hover(|st| st.text_color(t.ink));
                }
                el
            };
            let mut seg = div()
                .flex()
                .items_center()
                .gap(s(2.0))
                .p(s(2.0))
                .rounded(s(8.0))
                .bg(t.surface_subtle)
                .border_1()
                .border_color(t.badge_border);
            if self.downloads_active {
                seg = seg.child(tab_btn("btn-tab-dl", "下载", IslandTab::Downloads));
            }
            if self.music_active {
                seg = seg.child(tab_btn("btn-tab-music", "音乐", IslandTab::Music));
            }
            seg.child(tab_btn("btn-tab-quota", "用量", IslandTab::Quota))
        } else {
            segmented_mode
        };

        let header = div()
            .id("island-header-drag")
            .flex()
            .items_center()
            .gap(s(5.0))
            .pl(s(if edge == DockEdge::Bottom { 18.0 } else { 14.0 }))
            .pr(s(14.0))
            .py(s(8.0))
            .border_b_1()
            .border_color(t.rule)
            .cursor_grab()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.begin_drag_or_click(false, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(s(13.0))
                            .line_height(s(18.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.ink)
                            .child(header_title),
                    )
                    .child(
                        div()
                            .text_size(s(9.5))
                            .line_height(s(13.0))
                            .text_color(t.ink_dim)
                            .truncate()
                            .child(header_subtitle),
                    ),
            )
            .child(header_switch)
            .child(icon_btn(
                "btn-refresh",
                "icons/refresh-cw.svg",
                false,
                ui_scale,
                t,
                cx.listener(|view, _, _, cx| view.start_refresh_all(cx)),
            ))
            .child(icon_btn(
                "btn-dock",
                dock_icon,
                false,
                ui_scale,
                t,
                cx.listener(|view, _, _, cx| {
                    let next = view.effective_dock().next_cycle();
                    view.set_dock_edge(next, cx);
                }),
            ))
            .child(icon_btn(
                "btn-pin",
                pin_icon,
                self.pinned,
                ui_scale,
                t,
                cx.listener(|view, _, _, cx| {
                    view.pinned = !view.pinned;
                    cx.notify();
                }),
            ))
            .child(icon_btn(
                "btn-theme",
                theme_icon,
                false,
                ui_scale,
                t,
                cx.listener(|view, _, _, cx| {
                    view.config.theme = if view.config.theme == "light" {
                        "dark".to_string()
                    } else {
                        "light".to_string()
                    };
                    view.save_config();
                    cx.notify();
                }),
            ))
            .child(icon_btn(
                "btn-collapse",
                "icons/minimize-2.svg",
                false,
                ui_scale,
                t,
                cx.listener(|view, _, _, cx| {
                    view.pinned = false;
                    view.suppress_hover_until_leave = true;
                    view.hover_enter_since = None;
                    view.hover_leave_since = None;
                    view.start_morph(false, cx);
                }),
            ));

        let main_body = if is_downloads_tab {
            self.render_downloads_body(ui_scale, t)
        } else if is_music_tab {
            self.render_music_body(ui_scale, t, cx)
        } else {
            let win_card = self.render_account_card(
                "card-win",
                &self.config.win_label,
                t.win_accent,
                self.win_quota.as_ref(),
                self.win_loading,
                mode,
                ui_scale,
                t,
                cx.listener(|view, _, _, cx| view.start_refresh_win(cx)),
            );
            let wsl_card = self.render_account_card(
                "card-wsl",
                &self.config.wsl_label,
                t.wsl_accent,
                self.wsl_quota.as_ref(),
                self.wsl_loading,
                mode,
                ui_scale,
                t,
                cx.listener(|view, _, _, cx| view.start_refresh_wsl(cx)),
            );
            let token_card = self.render_token_card(ui_scale, t, cx);
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(s(9.0))
                .px(s(12.0))
                .py(s(10.0))
                .child(win_card)
                .child(wsl_card)
                .child(token_card)
        };

        let min_s = config::UI_SCALE_MIN;
        let span = (max_scale - min_s).max(0.01);
        let norm = ((ui_scale - min_s) / span).clamp(0.0, 1.0);
        let norm_100 = ((1.0 - min_s) / span).clamp(0.0, 1.0);
        let slider_w = 118.0 * ui_scale;
        let thumb_d = 10.5 * ui_scale;
        let fill_w = (slider_w * norm).max(0.0);
        let thumb_left = (slider_w * norm - thumb_d * 0.5).clamp(0.0, (slider_w - thumb_d).max(0.0));
        let is_non_default_scale = (ui_scale - 1.0).abs() >= 0.005;
        let bounds_cell = self.slider_track_bounds.clone();

        let slider = div()
            .id("scale-slider")
            .relative()
            .w(px(slider_w))
            .h(s(18.0))
            .flex()
            .items_center()
            .cursor(CursorStyle::ResizeLeftRight)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    cx.stop_propagation();
                    view.begin_slider_scale_drag(cx);
                }),
            )
            .child(
                canvas(
                    move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut gpui_kit::App| {
                        bounds_cell.set(Some(bounds));
                    },
                    |_bounds, _, _window: &mut Window, _cx: &mut gpui_kit::App| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(s(3.5))
                    .rounded_full()
                    .bg(t.track)
                    .overflow_hidden()
                    .child(div().h_full().w(px(fill_w)).rounded_full().bg(t.win_accent)),
            )
            .child(
                div()
                    .absolute()
                    .left(px((slider_w * norm_100 - 0.75).clamp(0.0, (slider_w - 1.5).max(0.0))))
                    .w(px(1.5))
                    .h(s(6.0))
                    .rounded_full()
                    .bg(t.ink_dim.opacity(0.45)),
            )
            .child(
                div()
                    .absolute()
                    .left(px(thumb_left))
                    .w(px(thumb_d))
                    .h(px(thumb_d))
                    .rounded_full()
                    .bg(t.ink)
                    .border_1()
                    .border_color(t.island_bg),
            );

        let mut scale_reset_btn = div()
            .id("btn-scale-reset")
            .px(s(4.5))
            .py(s(1.0))
            .rounded(s(4.5))
            .font(t.mono.clone())
            .text_size(s(9.5))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|view, _, _, cx| {
                view.set_scale_immediate(1.0, cx);
            }))
            .child(format!("{}%", (ui_scale * 100.0).round() as i32));
        if is_non_default_scale {
            scale_reset_btn = scale_reset_btn
                .bg(t.surface_subtle)
                .border_1()
                .border_color(t.badge_border)
                .text_color(t.ink)
                .hover(|st| st.bg(t.hover_bg));
        } else {
            scale_reset_btn = scale_reset_btn
                .text_color(t.ink_muted)
                .hover(|st| st.bg(t.hover_bg).text_color(t.ink));
        }

        let (foot_pl, foot_pr) = match edge {
            DockEdge::Top | DockEdge::Left | DockEdge::Free => (14.0, 21.0),
            DockEdge::Right => (21.0, 14.0),
            DockEdge::Bottom => (14.0, 14.0),
        };
        let footer = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(s(6.0))
            .pl(s(foot_pl))
            .pr(s(foot_pr))
            .py(s(6.5))
            .border_t_1()
            .border_color(t.rule)
            .text_size(s(9.5))
            .text_color(t.ink_dim)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.0))
                    .child("大小")
                    .child(slider)
                    .child(scale_reset_btn),
            )
            .child(format!(
                "{} · {}",
                edge.label_zh(),
                if self.pinned { "已固定" } else { "移出收起" }
            ));

        let grip_color = t.ink_dim.opacity(0.68);
        let (grip_cursor, grip_kind) = match edge {
            DockEdge::Top | DockEdge::Left | DockEdge::Free => {
                (CursorStyle::ResizeUpLeftDownRight, 0_u8)
            }
            DockEdge::Right => (CursorStyle::ResizeUpRightDownLeft, 1_u8),
            DockEdge::Bottom => (CursorStyle::ResizeUpLeftDownRight, 2_u8),
        };
        let grip_size = 18.0 * ui_scale;
        let mut corner_grip = div()
            .id("corner-resize-grip")
            .absolute()
            .w(px(grip_size))
            .h(px(grip_size))
            .cursor(grip_cursor)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    cx.stop_propagation();
                    view.begin_corner_scale_drag(cx);
                }),
            )
            .child(
                canvas(
                    move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut gpui_kit::App| {
                        bounds
                    },
                    move |_bounds, bounds: Bounds<Pixels>, window: &mut Window, _cx: &mut gpui_kit::App| {
                        let ox = bounds.origin.x.as_f32();
                        let oy = bounds.origin.y.as_f32();
                        let w = bounds.size.width.as_f32();
                        let h = bounds.size.height.as_f32();
                        let lw = (1.25 * ui_scale).clamp(1.0, 2.0);
                        let mut b =
                            PathBuilder::stroke(px(lw)).with_style(PathStyle::Stroke(StrokeOptions {
                                line_width: lw,
                                line_cap: LineCap::Round,
                                line_join: LineJoin::Round,
                                ..Default::default()
                            }));
                        // Inset past the 20px rounded corner arc so grip lines stay unclipped.
                        let pad = w * 0.34;
                        let d1 = w * 0.17;
                        let d2 = w * 0.37;
                        match grip_kind {
                            0 => {
                                // Bottom-right diagonal lines
                                b.move_to(point(px(ox + w - pad - d1), px(oy + h - pad)));
                                b.line_to(point(px(ox + w - pad), px(oy + h - pad - d1)));
                                b.move_to(point(px(ox + w - pad - d2), px(oy + h - pad)));
                                b.line_to(point(px(ox + w - pad), px(oy + h - pad - d2)));
                            }
                            1 => {
                                // Bottom-left diagonal lines
                                b.move_to(point(px(ox + pad + d1), px(oy + h - pad)));
                                b.line_to(point(px(ox + pad), px(oy + h - pad - d1)));
                                b.move_to(point(px(ox + pad + d2), px(oy + h - pad)));
                                b.line_to(point(px(ox + pad), px(oy + h - pad - d2)));
                            }
                            _ => {
                                // Top-left diagonal lines
                                b.move_to(point(px(ox + pad + d1), px(oy + pad)));
                                b.line_to(point(px(ox + pad), px(oy + pad + d1)));
                                b.move_to(point(px(ox + pad + d2), px(oy + pad)));
                                b.line_to(point(px(ox + pad), px(oy + pad + d2)));
                            }
                        }
                        if let Ok(path) = b.build() {
                            window.paint_path(path, grip_color);
                        }
                    },
                )
                .size_full(),
            );
        corner_grip = match grip_kind {
            0 => corner_grip.bottom(px(0.0)).right(px(0.0)),
            1 => corner_grip.bottom(px(0.0)).left(px(0.0)),
            _ => corner_grip.top(px(0.0)).left(px(0.0)),
        };

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(main_body)
            .child(footer)
            .child(corner_grip)
    }

    fn render_music_body(
        &self,
        ui_scale: f32,
        t: &IslandTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let s = |v: f32| px(v * ui_scale);
        let now = Instant::now();
        let pos_ms = self.media_snap.current_position_ms(now);
        let dur_ms = self.media_snap.duration_ms;
        let is_playing = self.media_snap.status == PlaybackStatus::Playing;
        let can_seek = self.media_snap.can_seek && dur_ms > 0;
        let glow = self.config.music_glow_enabled;
        let accent = self.resolve_music_accent(t);
        let ratio = if dur_ms > 0 {
            (pos_ms as f32 / dur_ms as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };

        // Breathing sine wave phase (3.8s aura, 3.6s lyric capsule).
        let breathe_aura = if glow && is_playing {
            (pos_ms as f32 / 1000.0 * std::f32::consts::TAU / 3.8).sin() * 0.5 + 0.5
        } else {
            0.5
        };
        let breathe_lyric = if glow && is_playing {
            (pos_ms as f32 / 1000.0 * std::f32::consts::TAU / 3.6).sin() * 0.5 + 0.5
        } else {
            0.5
        };

        let title = self
            .media_snap
            .track
            .as_ref()
            .map(|tr| tr.title.as_str())
            .unwrap_or("未检测到曲目")
            .to_string();
        let artist = self
            .media_snap
            .track
            .as_ref()
            .map(|tr| tr.artist.as_str())
            .unwrap_or("")
            .to_string();
        let album = self
            .media_snap
            .track
            .as_ref()
            .map(|tr| tr.album.as_str())
            .unwrap_or("")
            .to_string();
        let meta_sub = match (artist.is_empty(), album.is_empty()) {
            (false, false) if album != title => format!("{artist} · {album}"),
            (false, _) => artist,
            (true, false) => album,
            (true, true) => self.media_snap.source_label.clone(),
        };

        let cover = render_circular_cover_with_ring(
            self.static_cover_art(),
            114.0,
            94.0,
            3.0,
            34.0,
            ratio,
            accent,
            is_playing,
            glow,
            true,
            is_playing && ratio > 0.01,
            pos_ms,
            ui_scale,
            t,
        );
        let eq = render_mini_eq(is_playing, pos_ms, 12.0, ui_scale, accent, t.ink_dim);

        let prog_bounds = self.media_progress_bounds.clone();
        let thumb_d = if t.is_dark { 9.0 } else { 10.0 };
        let mut progress_track = div()
            .id("music-progress-track")
            .relative()
            .w_full()
            .h(s(14.0))
            .flex()
            .items_center()
            .child(
                canvas(
                    move |bounds: Bounds<Pixels>, _w: &mut Window, _cx: &mut gpui_kit::App| {
                        prog_bounds.set(Some(bounds));
                    },
                    |_bounds, _, _w: &mut Window, _cx: &mut gpui_kit::App| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(s(4.0))
                    .rounded_full()
                    .bg(t.track)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(gpui_kit::relative(ratio))
                            .rounded_full()
                            .bg(linear_gradient(
                                90.0,
                                linear_color_stop(accent.opacity(0.62), 0.0),
                                linear_color_stop(accent, 1.0),
                            )),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left(gpui_kit::relative(ratio))
                    .ml(s(-thumb_d * 0.5))
                    .w(s(thumb_d))
                    .h(s(thumb_d))
                    .rounded_full()
                    .bg(if t.is_dark {
                        Hsla {
                            h: 0.0,
                            s: 0.0,
                            l: 0.99,
                            a: 1.0,
                        }
                    } else {
                        Hsla {
                            h: 0.0,
                            s: 0.0,
                            l: 1.0,
                            a: 1.0,
                        }
                    })
                    .when(!t.is_dark, |el| el.border(s(2.0)).border_color(accent))
                    .when(glow && t.is_dark, |el| {
                        el.shadow(vec![BoxShadow {
                            color: accent.opacity(0.45),
                            offset: point(px(0.0), px(0.0)),
                            blur_radius: s(8.0),
                            spread_radius: px(0.0),
                            inset: false,
                        }])
                    }),
            );
        if can_seek {
            let seek_bounds = self.media_progress_bounds.clone();
            progress_track = progress_track.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, ev: &gpui_kit::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if let Some(b) = seek_bounds.get() {
                        let width = b.size.width.as_f32().max(1.0);
                        let frac = ((ev.position.x.as_f32() - b.origin.x.as_f32()) / width)
                            .clamp(0.0, 1.0);
                        let target_ms = (dur_ms as f64 * frac as f64).round() as u64;
                        view.media.send(MediaCommand::SeekMs(target_ms));
                    }
                }),
            );
        }

        let play_icon = if is_playing {
            "icons/pause.svg"
        } else {
            "icons/play.svg"
        };
        let play_bg: Hsla = if t.is_dark {
            Rgba {
                r: 0.98,
                g: 0.98,
                b: 0.98,
                a: 1.0,
            }
            .into()
        } else {
            Rgba {
                r: 0.035,
                g: 0.035,
                b: 0.043,
                a: 1.0,
            }
            .into()
        };
        let play_ink: Hsla = if t.is_dark {
            Rgba {
                r: 0.035,
                g: 0.035,
                b: 0.043,
                a: 1.0,
            }
            .into()
        } else {
            Rgba {
                r: 0.98,
                g: 0.98,
                b: 0.98,
                a: 1.0,
            }
            .into()
        };

        let controls = div()
            .h(s(46.0))
            .flex()
            .items_center()
            .justify_center()
            .gap(s(22.0))
            .child(
                div()
                    .id("btn-media-prev")
                    .w(s(36.0))
                    .h(s(36.0))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|st| st.bg(t.hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|view, _, _, _| view.media.send(MediaCommand::Prev)))
                    .child(
                        svg()
                            .path("icons/skip-back.svg")
                            .size(s(17.0))
                            .text_color(t.ink_secondary),
                    ),
            )
            .child(
                div()
                    .id("btn-media-play")
                    .w(s(46.0))
                    .h(s(46.0))
                    .rounded_full()
                    .bg(play_bg)
                    .when(glow, |el| {
                        el.shadow(vec![
                            BoxShadow {
                                color: accent.opacity(if t.is_dark { 0.26 } else { 0.20 }),
                                offset: point(px(0.0), s(6.0)),
                                blur_radius: s(20.0),
                                spread_radius: px(0.0),
                                inset: false,
                            },
                            BoxShadow {
                                color: Rgba {
                                    r: 0.0,
                                    g: 0.0,
                                    b: 0.0,
                                    a: if t.is_dark { 0.45 } else { 0.16 },
                                }
                                .into(),
                                offset: point(px(0.0), s(2.0)),
                                blur_radius: s(6.0),
                                spread_radius: px(0.0),
                                inset: false,
                            },
                        ])
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|st| st.opacity(0.90))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|view, _, _, _| {
                        view.media.send(MediaCommand::PlayPause);
                    }))
                    .child(svg().path(play_icon).size(s(19.0)).text_color(play_ink)),
            )
            .child(
                div()
                    .id("btn-media-next")
                    .w(s(36.0))
                    .h(s(36.0))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|st| st.bg(t.hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|view, _, _, _| view.media.send(MediaCommand::Next)))
                    .child(
                        svg()
                            .path("icons/skip-forward.svg")
                            .size(s(17.0))
                            .text_color(t.ink_secondary),
                    ),
            );

        // Hero card (exact 240px height per MUSIC_DESIGN_SPEC §2.3).
        let mut hero_card = div()
            .relative()
            .h(s(240.0))
            .flex_shrink_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .justify_between()
            .p(s(15.0))
            .rounded(s(14.0))
            .bg(t.card_bg)
            .border_1()
            .border_color(t.card_border);

        if glow {
            hero_card = hero_card.child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(linear_gradient(
                        135.0,
                        linear_color_stop(
                            accent.opacity(
                                if t.is_dark { 0.12 } else { 0.065 }
                                    + breathe_aura * if t.is_dark { 0.03 } else { 0.015 },
                            ),
                            0.0,
                        ),
                        linear_color_stop(accent.opacity(0.0), 0.72),
                    )),
            );
        }

        hero_card = hero_card
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap(s(16.0))
                    .child(cover)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(s(5.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(s(7.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(s(4.5))
                                            .px(s(6.5))
                                            .py(s(1.5))
                                            .rounded(s(5.5))
                                            .bg(t.surface_subtle)
                                            .border_1()
                                            .border_color(t.badge_border)
                                            .child(
                                                div()
                                                    .w(s(5.0))
                                                    .h(s(5.0))
                                                    .rounded_full()
                                                    .bg(if is_playing { accent } else { t.ink_dim }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(s(9.0))
                                                    .line_height(s(12.0))
                                                    .text_color(t.ink_secondary)
                                                    .child(self.media_snap.source_label.clone()),
                                            ),
                                    )
                                    .child(eq),
                            )
                            .child(
                                div()
                                    .text_size(s(18.0))
                                    .line_height(s(24.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.ink)
                                    .truncate()
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(s(11.5))
                                    .line_height(s(16.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.ink_secondary)
                                    .truncate()
                                    .child(meta_sub),
                            ),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(s(1.0))
                    .child(progress_track)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .font(t.mono.clone())
                            .text_size(s(9.5))
                            .line_height(s(13.0))
                            .text_color(t.ink_dim)
                            .child(lyrics::format_mmss(pos_ms))
                            .child(if dur_ms > 0 {
                                lyrics::format_mmss(dur_ms)
                            } else {
                                "--:--".to_string()
                            }),
                    ),
            )
            .child(div().relative().child(controls));

        // Lyrics card (exact 348px height per MUSIC_DESIGN_SPEC §2.3).
        let lyric_badge = match &self.lyrics_data {
            LyricsData::Synced { source, .. }
            | LyricsData::Plain { source, .. }
            | LyricsData::Instrumental { source } => Some(source.clone()),
            LyricsData::NotFound => None,
        };

        let lyrics_head = div()
            .flex()
            .items_center()
            .justify_between()
            .mb(s(6.0))
            .h(s(20.0))
            .flex_shrink_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.0))
                    .child(
                        div()
                            .w(s(5.0))
                            .h(s(5.0))
                            .rounded_full()
                            .bg(if is_playing { accent } else { t.ink_dim }),
                    )
                    .child(
                        div()
                            .text_size(s(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink_secondary)
                            .child("实时歌词"),
                    ),
            )
            .when_some(lyric_badge, |el, src| {
                el.child(
                    div()
                        .px(s(5.5))
                        .py(s(1.0))
                        .rounded(s(4.5))
                        .bg(t.surface_subtle)
                        .border_1()
                        .border_color(t.badge_border)
                        .text_size(s(8.5))
                        .text_color(t.ink_dim)
                        .child(src),
                )
            })
            .child({
                let off_ms = self.effective_lyric_offset_ms();
                let off_label = if off_ms == 0 {
                    "0.0s".to_string()
                } else {
                    format!("{:+.1}s", off_ms as f32 / 1000.0)
                };
                let off_active = off_ms != 0;
                div()
                    .flex()
                    .items_center()
                    .gap(s(1.5))
                    .p(s(1.0))
                    .rounded(s(5.0))
                    .bg(t.surface_subtle)
                    .border_1()
                    .border_color(t.badge_border)
                    .child(
                        div()
                            .id("btn-lyric-off-minus")
                            .px(s(4.0))
                            .py(s(0.5))
                            .rounded(s(3.5))
                            .font(t.mono.clone())
                            .text_size(s(9.0))
                            .text_color(t.ink_muted)
                            .cursor_pointer()
                            .hover(|st| st.bg(t.hover_bg).text_color(t.ink))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.adjust_lyric_offset(-100, false, cx);
                            }))
                            .child("−"),
                    )
                    .child(
                        div()
                            .id("btn-lyric-off-reset")
                            .px(s(3.5))
                            .py(s(0.5))
                            .rounded(s(3.5))
                            .font(t.mono.clone())
                            .text_size(s(8.5))
                            .text_color(if off_active { accent } else { t.ink_dim })
                            .cursor_pointer()
                            .hover(|st| st.bg(t.hover_bg).text_color(t.ink))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.adjust_lyric_offset(0, true, cx);
                            }))
                            .child(off_label),
                    )
                    .child(
                        div()
                            .id("btn-lyric-off-plus")
                            .px(s(4.0))
                            .py(s(0.5))
                            .rounded(s(3.5))
                            .font(t.mono.clone())
                            .text_size(s(9.0))
                            .text_color(t.ink_muted)
                            .cursor_pointer()
                            .hover(|st| st.bg(t.hover_bg).text_color(t.ink))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.adjust_lyric_offset(100, false, cx);
                            }))
                            .child("+"),
                    )
            });

        let lyrics_content = self.render_lyrics_lines(
            self.lyric_pos_ms(pos_ms),
            dur_ms,
            can_seek,
            accent,
            glow,
            breathe_lyric,
            ui_scale,
            t,
            cx,
        );

        let lyrics_card = div()
            .relative()
            .h(s(348.0))
            .flex_shrink_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .px(s(14.0))
            .pt(s(13.0))
            .pb(s(12.0))
            .rounded(s(14.0))
            .bg(t.card_bg)
            .border_1()
            .border_color(t.card_border)
            .child(lyrics_head)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(lyrics_content)
                    // Top & bottom 34px gradient feather masks (Apple Music style fade-out).
                    .child(
                        div()
                            .absolute()
                            .left(px(0.0))
                            .right(px(0.0))
                            .top(px(0.0))
                            .h(s(34.0))
                            .bg(linear_gradient(
                                180.0,
                                linear_color_stop(t.card_bg, 0.0),
                                linear_color_stop(t.card_bg.opacity(0.0), 1.0),
                            )),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(0.0))
                            .right(px(0.0))
                            .bottom(px(0.0))
                            .h(s(34.0))
                            .bg(linear_gradient(
                                0.0,
                                linear_color_stop(t.card_bg, 0.0),
                                linear_color_stop(t.card_bg.opacity(0.0), 1.0),
                            )),
                    ),
            );

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(s(10.0))
            .px(s(12.0))
            .py(s(10.0))
            .child(hero_card)
            .child(lyrics_card)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_lyrics_lines(
        &self,
        pos_ms: u64,
        dur_ms: u64,
        can_seek: bool,
        accent: Hsla,
        glow: bool,
        breathe: f32,
        ui_scale: f32,
        t: &IslandTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let s = |v: f32| px(v * ui_scale);
        if !self.config.music_lyrics_enabled {
            return empty_lyrics_hint("icons/music.svg", "歌词显示已关闭", ui_scale, t);
        }
        if self.lyrics_loading {
            return empty_lyrics_hint("icons/audio-lines.svg", "正在搜索歌词…", ui_scale, t);
        }

        match &self.lyrics_data {
            LyricsData::Synced { lines, .. } => {
                if lines.is_empty() {
                    return empty_lyrics_hint("icons/music.svg", "暂无歌词", ui_scale, t);
                }
                let is_intro = pos_ms < lines[0].time_ms;
                let singing_now = self.lyrics_data.active_line_if_singing(pos_ms, dur_ms);
                let (active, _line_progress) = self
                    .lyrics_data
                    .active_line_window(pos_ms, dur_ms)
                    .unwrap_or((0, 0.0));
                let scroll_offset_y = self.spring_lyric_y.position * ui_scale;
                let focus_alpha = self.spring_lyric_focus.position.clamp(0.55, 1.0);

                let mut col = div()
                    .relative()
                    .top(px(scroll_offset_y))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(s(10.0))
                    .w_full();

                for offset in -3_isize..=3 {
                    let idx_i = active as isize + offset;
                    if idx_i < 0 || idx_i >= lines.len() as isize {
                        continue;
                    }
                    let idx = idx_i as usize;
                    let line = &lines[idx];
                    let dist = offset.abs();
                    let (font_sz, lh, color, weight) = match dist {
                        0 if is_intro || singing_now.is_none() => {
                            (13.5, 20.0, t.ink_secondary.opacity(0.68), FontWeight::MEDIUM)
                        }
                        0 => (16.5, 24.0, t.ink, FontWeight::BOLD),
                        1 => (12.5, 18.0, t.ink_secondary.opacity(0.76), FontWeight::MEDIUM),
                        2 => (11.5, 16.0, t.ink_muted.opacity(0.52), FontWeight::NORMAL),
                        _ => (10.5, 14.5, t.ink_dim.opacity(0.34), FontWeight::NORMAL),
                    };
                    let target_ms = line.time_ms;

                    let mut row = if dist == 0 && !is_intro && singing_now == Some(idx) {
                        let line_end = self.lyrics_data.line_end_hint(idx, dur_ms);
                        let aligned = line.aligned_text();
                        if let Some(cached) = self
                            .exp_lyric_layout
                            .as_ref()
                            .filter(|c| c.key_text == aligned && c.layout.width.as_f32() <= 352.0 * ui_scale)
                        {
                            let (b0, b1, frac, crest) = line.sweep_byte_pos(pos_ms, line_end);
                            let sweep_x = if self.exp_sweep_line == Some(idx) {
                                self.exp_sweep_x
                            } else {
                                let total_w = cached.layout.width.as_f32();
                                let x0 = cached.layout.x_for_index(b0.min(cached.byte_len)).as_f32();
                                let x1 = if b1 >= cached.byte_len {
                                    total_w
                                } else {
                                    cached.layout.x_for_index(b1).as_f32()
                                };
                                x0 + (x1 - x0) * frac
                            };
                            let dim_color = t.ink_muted.opacity(if t.is_dark { 0.36 } else { 0.42 });
                            let sung_color = if t.is_dark {
                                lerp_hsla(t.ink, accent, 0.14)
                            } else {
                                t.ink
                            };
                            let peak_color = if t.is_dark {
                                lerp_hsla(Hsla { h: 0.0, s: 0.0, l: 1.0, a: 1.0 }, accent, 0.30)
                            } else {
                                lerp_hsla(accent, t.ink, 0.22)
                            };
                            div()
                                .id(("lyric-line", idx))
                                .w_full()
                                .h(s(30.0))
                                .my(s(3.0))
                                .px(s(12.0))
                                .opacity(focus_alpha)
                                .child(render_karaoke_line_canvas(
                                    cached.layout.clone(),
                                    cached.byte_len,
                                    sweep_x,
                                    crest * (0.90 + 0.10 * breathe),
                                    0.0,
                                    true,
                                    24.0 * ui_scale,
                                    dim_color,
                                    sung_color,
                                    peak_color,
                                    accent,
                                    glow,
                                    ui_scale,
                                    t.is_dark,
                                    None,
                                ))
                        } else {
                            let tokens = line.glow_tokens(pos_ms, line_end);
                            render_glowing_lyric_line(
                                idx,
                                tokens,
                                font_sz,
                                lh,
                                accent,
                                glow,
                                breathe,
                                focus_alpha,
                                ui_scale,
                                t,
                            )
                        }
                    } else {
                        div()
                            .id(("lyric-line", idx))
                            .w_full()
                            .px(s(10.0))
                            .py(s(1.5))
                            .rounded(s(8.0))
                            .text_size(s(font_sz))
                            .line_height(s(lh))
                            .font_weight(weight)
                            .text_color(color)
                            .text_center()
                            .truncate()
                            .child(line.text.clone())
                    };

                    if can_seek {
                        row = row
                            .cursor_pointer()
                            .hover(|st| st.text_color(t.ink))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |view, _, _, _| {
                                view.media.send(MediaCommand::SeekMs(target_ms));
                            }));
                    }
                    col = col.child(row);
                }
                col
            }
            LyricsData::Plain { lines, .. } => {
                let mut col = div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(s(7.0))
                    .w_full();
                for (idx, text) in lines.iter().take(9).enumerate() {
                    col = col.child(
                        div()
                            .id(("plain-lyric", idx))
                            .w_full()
                            .text_size(s(11.5))
                            .line_height(s(16.0))
                            .text_color(t.ink_secondary)
                            .text_center()
                            .truncate()
                            .child(text.clone()),
                    );
                }
                col
            }
            LyricsData::Instrumental { .. } => {
                empty_lyrics_hint("icons/disc-3.svg", "纯音乐，请欣赏", ui_scale, t)
            }
            LyricsData::NotFound => empty_lyrics_hint("icons/music.svg", "暂无歌词", ui_scale, t),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_downloads_body(&self, ui_scale: f32, t: &IslandTheme) -> Div {
        let s = |v: f32| px(v * ui_scale);
        let now = Instant::now();
        let grace = Duration::from_secs(self.config.aria2_done_hide_secs);
        let done = self.aria2_snap.is_showing_done(grace, now);
        let ok_green = if t.is_dark {
            Hsla { h: 0.43, s: 0.68, l: 0.56, a: 1.0 }
        } else {
            Hsla { h: 0.43, s: 0.80, l: 0.34, a: 1.0 }
        };
        let dl_blue = if t.is_dark {
            Hsla { h: 0.59, s: 0.78, l: 0.66, a: 1.0 }
        } else {
            Hsla { h: 0.60, s: 0.78, l: 0.46, a: 1.0 }
        };
        let hero_accent = if done { ok_green } else { dl_blue };
        let agg = if done {
            1.0
        } else {
            self.aria2_snap.aggregate_progress.clamp(0.0, 1.0)
        };
        let hero_title = if done {
            "下载完成"
        } else if !self.aria2_snap.active.is_empty() {
            "下载中"
        } else {
            "等待中"
        };
        let hero_pct = (agg * 100.0).round() as i32;

        let hero = div()
            .w_full()
            .p(s(14.0))
            .rounded(s(14.0))
            .bg(t.card_bg)
            .border_1()
            .border_color(t.card_border)
            .flex()
            .flex_col()
            .gap(s(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(10.0))
                            .child(
                                div()
                                    .w(s(36.0))
                                    .h(s(36.0))
                                    .rounded_full()
                                    .bg(hero_accent.opacity(if t.is_dark { 0.14 } else { 0.10 }))
                                    .border_1()
                                    .border_color(hero_accent.opacity(0.30))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(render_download_glyph(done, 16.0 * ui_scale, hero_accent)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(s(1.5))
                                    .child(
                                        div()
                                            .text_size(s(14.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(t.ink)
                                            .child(hero_title),
                                    )
                                    .child(
                                        div()
                                            .font(t.mono.clone())
                                            .text_size(s(10.0))
                                            .text_color(t.ink_muted)
                                            .child(if done {
                                                "aria2c 任务已就绪".to_string()
                                            } else {
                                                format!(
                                                    "速率 {} · 进行 {} / 等待 {}",
                                                    aria2::format_speed(
                                                        self.aria2_snap.total_speed_bps
                                                    ),
                                                    self.aria2_snap.active.len(),
                                                    self.aria2_snap.waiting.len()
                                                )
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .font(t.mono.clone())
                            .text_size(s(18.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(hero_accent)
                            .child(format!("{hero_pct}%")),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(s(5.0))
                    .rounded_full()
                    .bg(t.rule)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(gpui_kit::relative(agg))
                            .rounded_full()
                            .bg(hero_accent),
                    ),
            );

        let mut list_card = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .p(s(12.0))
            .rounded(s(14.0))
            .bg(t.card_bg)
            .border_1()
            .border_color(t.card_border)
            .flex()
            .flex_col()
            .gap(s(8.0))
            .overflow_hidden()
            .child(
                div()
                    .text_size(s(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink_secondary)
                    .child("任务列表"),
            );

        let mut items: Vec<&DownloadTask> = Vec::new();
        items.extend(self.aria2_snap.active.iter());
        items.extend(self.aria2_snap.waiting.iter());
        items.extend(self.aria2_snap.visible_recent_done(grace, now));

        for task in items.into_iter().take(6) {
            let color = match task.status {
                DownloadStatus::Complete => ok_green,
                DownloadStatus::Error => t.crit,
                DownloadStatus::Active => dl_blue,
                _ => t.ink_muted,
            };
            let p = if task.status == DownloadStatus::Complete {
                1.0
            } else {
                task.progress.clamp(0.0, 1.0)
            };
            let meta = match task.status {
                DownloadStatus::Complete => format!(
                    "已完成 · {}",
                    aria2::format_bytes(task.total_bytes.max(task.completed_bytes))
                ),
                DownloadStatus::Error => task
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "下载出错".to_string()),
                DownloadStatus::Active => {
                    let eta = task
                        .eta_secs
                        .map(|e| format!(" · 剩余 {}", aria2::format_eta(e)))
                        .unwrap_or_default();
                    format!(
                        "{} / {} · {}{eta}",
                        aria2::format_bytes(task.completed_bytes),
                        aria2::format_bytes(task.total_bytes),
                        aria2::format_speed(task.speed_bps)
                    )
                }
                _ => format!(
                    "{} · {} / {}",
                    task.status.label_zh(),
                    aria2::format_bytes(task.completed_bytes),
                    aria2::format_bytes(task.total_bytes)
                ),
            };
            list_card = list_card.child(
                div()
                    .w_full()
                    .p(s(9.0))
                    .rounded(s(10.0))
                    .bg(t.surface_subtle)
                    .border_1()
                    .border_color(t.badge_border)
                    .flex()
                    .flex_col()
                    .gap(s(5.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(s(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(s(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .truncate()
                                    .child(task.name.clone()),
                            )
                            .child(
                                div()
                                    .px(s(6.0))
                                    .py(s(1.5))
                                    .rounded(s(5.0))
                                    .bg(color.opacity(if t.is_dark { 0.16 } else { 0.11 }))
                                    .text_size(s(9.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(color)
                                    .flex_shrink_0()
                                    .child(task.status.label_zh()),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(s(3.5))
                            .rounded_full()
                            .bg(t.rule)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui_kit::relative(p))
                                    .rounded_full()
                                    .bg(color),
                            ),
                    )
                    .child(
                        div()
                            .font(t.mono.clone())
                            .text_size(s(9.0))
                            .text_color(t.ink_dim)
                            .truncate()
                            .child(meta),
                    ),
            );
        }

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(s(10.0))
            .child(hero)
            .child(list_card)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_account_card(
        &self,
        id: &'static str,
        label: &str,
        accent: Hsla,
        quota: Option<&ProviderQuota>,
        loading: bool,
        mode: UsageDisplay,
        ui_scale: f32,
        t: &IslandTheme,
        on_refresh: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
    ) -> Div {
        let s = |v: f32| px(v * ui_scale);
        let mut head = div()
            .flex()
            .items_center()
            .gap(s(8.0))
            .h(s(24.0))
            .mb(s(8.0))
            .child(build_account_ring(24.0 * ui_scale, quota, mode, accent, t))
            .child(
                div()
                    .text_size(s(12.5))
                    .line_height(s(18.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.ink)
                    .whitespace_nowrap()
                    .child(label.to_string()),
            );

        if let Some(ProviderQuota::Ok { plan: Some(p), .. }) = quota {
            head = head.child(
                div()
                    .px(s(6.5))
                    .py(s(1.0))
                    .rounded_full()
                    .bg(t.surface_subtle)
                    .border_1()
                    .border_color(t.badge_border)
                    .text_size(s(9.0))
                    .line_height(s(12.0))
                    .text_color(t.ink_muted)
                    .whitespace_nowrap()
                    .child(p.clone()),
            );
        }
        if let Some(ProviderQuota::Ok { stale: Some(_), .. }) = quota {
            head = head.child(
                div()
                    .px(s(5.5))
                    .py(s(1.0))
                    .rounded_full()
                    .bg(t.warn.opacity(0.14))
                    .border_1()
                    .border_color(t.warn.opacity(0.28))
                    .text_size(s(9.0))
                    .line_height(s(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.warn)
                    .whitespace_nowrap()
                    .child("缓存"),
            );
        }
        if loading {
            head = head.child(
                div()
                    .text_size(s(9.5))
                    .line_height(s(13.0))
                    .text_color(t.ink_dim)
                    .whitespace_nowrap()
                    .child("更新中…"),
            );
        }

        head = head.child(div().flex_1()).child(icon_btn_sized(
            id,
            "icons/refresh-cw.svg",
            22.0,
            11.5,
            false,
            ui_scale,
            t,
            on_refresh,
        ));

        let mut card = div()
            .flex()
            .flex_col()
            .px(s(13.0))
            .py(s(12.0))
            .rounded(s(14.0))
            .bg(t.card_bg)
            .border_1()
            .border_color(t.card_border)
            .child(head);

        match quota {
            None => {
                card = card.child(
                    div()
                        .text_size(s(11.0))
                        .text_color(t.ink_dim)
                        .child("正在调用 agy usage --json 读取额度…"),
                );
            }
            Some(ProviderQuota::NotConfigured { message, .. })
            | Some(ProviderQuota::ActionRequired { message, .. }) => {
                card = card.child(
                    div()
                        .text_size(s(11.0))
                        .text_color(t.warn)
                        .child(message.clone()),
                );
            }
            Some(ProviderQuota::Error { message, .. }) => {
                card = card.child(
                    div()
                        .text_size(s(11.0))
                        .text_color(t.crit)
                        .child(message.clone()),
                );
            }
            Some(ProviderQuota::Ok {
                windows,
                stale,
                ..
            }) => {
                let mut rows = div().flex().flex_col().gap(s(6.0));
                for w in windows {
                    rows = rows.child(render_window_row(w, mode, ui_scale, t));
                }
                card = card.child(rows);

                if let Some(st) = stale {
                    if !loading {
                        card = card.child(
                            div()
                                .mt(s(4.0))
                                .pt(s(4.0))
                                .border_t_1()
                                .border_color(t.rule)
                                .text_size(s(9.0))
                                .line_height(s(12.0))
                                .text_color(t.ink_dim)
                                .child(format!("{} · {}", st.source, st.reason)),
                        );
                    }
                }
            }
        }
        card
    }

    fn render_token_card(
        &self,
        ui_scale: f32,
        t: &IslandTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let s = |v: f32| px(v * ui_scale);
        let today = Local::now().date_naive();
        let account = self.config.token_account;
        let metric = self.config.token_metric;
        let stats = tokens::compute_stats(&self.token_history, account, metric, today);
        let has_data = stats.has_any_data;

        // 3×3 mini heatmap glyph matching spec `{l2,l4,l1, l1,l3,l0, l0,l1,l2}`.
        let glyph_colors = [
            t.heat_l2, t.heat_l4, t.heat_l1,
            t.heat_l1, t.heat_l3, t.heat_l0,
            t.heat_l0, t.heat_l1, t.heat_l2,
        ];
        let glyph = canvas(
            |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut gpui_kit::App| bounds,
            move |_bounds, bounds: Bounds<Pixels>, window: &mut Window, _cx: &mut gpui_kit::App| {
                let ox = bounds.origin.x.as_f32();
                let oy = bounds.origin.y.as_f32();
                let u = bounds.size.width.as_f32() / 11.0;
                for (idx, col) in glyph_colors.iter().enumerate() {
                    let gx = (idx % 3) as f32 * 4.0 * u;
                    let gy = (idx / 3) as f32 * 4.0 * u;
                    let b = Bounds::new(
                        point(px(ox + gx), px(oy + gy)),
                        gpui_kit::size(px(3.0 * u), px(3.0 * u)),
                    );
                    window.paint_quad(quad(
                        b,
                        Corners::all(px(0.8 * u)),
                        *col,
                        Edges::<Pixels>::default(),
                        transparent_black(),
                        BorderStyle::Solid,
                    ));
                }
            },
        )
        .w(s(11.0))
        .h(s(11.0))
        .flex_shrink_0();

        let acct_btn = |id: &'static str, target: TokenAccount| {
            let active = account == target;
            let mut el = div()
                .id(id)
                .px(s(5.5))
                .py(s(1.5))
                .rounded(s(5.5))
                .text_size(s(9.5))
                .line_height(s(12.0))
                .cursor_pointer()
                .whitespace_nowrap()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _, _, cx| {
                    if view.config.token_account != target {
                        view.config.token_account = target;
                        view.save_config();
                        cx.notify();
                    }
                }))
                .child(target.label_zh());
            if active {
                el = el
                    .bg(t.active_bg)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink);
            } else {
                el = el.text_color(t.ink_muted).hover(|st| st.text_color(t.ink));
            }
            el
        };

        let acct_seg = div()
            .flex()
            .items_center()
            .gap(s(1.5))
            .p(s(1.5))
            .rounded(s(7.0))
            .bg(t.surface_subtle)
            .border_1()
            .border_color(t.badge_border)
            .child(acct_btn("btn-tok-all", TokenAccount::All))
            .child(acct_btn("btn-tok-win", TokenAccount::Win))
            .child(acct_btn("btn-tok-wsl", TokenAccount::Wsl));

        let head = div()
            .flex()
            .items_center()
            .gap(s(6.0))
            .h(s(20.0))
            .mb(s(8.0))
            .child(glyph)
            .child(
                div()
                    .text_size(s(12.5))
                    .line_height(s(18.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.ink)
                    .whitespace_nowrap()
                    .child("Token 消耗"),
            )
            .child(div().flex_1())
            .child(acct_seg);

        // Month labels row (height 12px).
        let mut month_row = div()
            .relative()
            .w(s(217.0))
            .h(s(12.0))
            .flex_shrink_0();
        for (col, month) in &stats.months {
            month_row = month_row.child(
                div()
                    .absolute()
                    .left(s(17.0 + (*col as f32) * 17.0))
                    .top(px(0.0))
                    .text_size(s(9.0))
                    .line_height(s(12.0))
                    .text_color(t.ink_dim)
                    .whitespace_nowrap()
                    .child(format!("{month}月")),
            );
        }

        // Weekday labels on rows 0, 2, 4, 6.
        let mut heat_wrap = div()
            .id("token-heat-wrap")
            .relative()
            .w(s(217.0))
            .h(s(115.0))
            .flex_shrink_0();
        for (row, lbl) in [(0_usize, "一"), (2, "三"), (4, "五"), (6, "日")] {
            heat_wrap = heat_wrap.child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .top(s(row as f32 * 17.0))
                    .w(s(12.0))
                    .h(s(13.0))
                    .text_size(s(8.5))
                    .line_height(s(13.0))
                    .text_color(t.ink_dim)
                    .whitespace_nowrap()
                    .child(lbl),
            );
        }

        // Heatmap grid canvas (12 weeks × 7 days).
        let grid_colors: [[Option<(NaiveDate, Hsla)>; HEAT_DAYS]; HEAT_WEEKS] =
            std::array::from_fn(|col| {
                std::array::from_fn(|row| {
                    stats.grid[col][row]
                        .as_ref()
                        .map(|c| (c.date, t.heat_color(c.level)))
                })
            });
        let hover_day = self.hover_day;
        let ring_ink = t.ink;
        let loading_alpha = if !has_data && self.token_loading {
            0.6
        } else {
            1.0
        };
        let bounds_cell = self.heat_bounds.clone();
        let grid_canvas = canvas(
            move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut gpui_kit::App| {
                bounds_cell.set(Some(bounds));
                bounds
            },
            move |_bounds, bounds: Bounds<Pixels>, window: &mut Window, _cx: &mut gpui_kit::App| {
                let ox = bounds.origin.x.as_f32();
                let oy = bounds.origin.y.as_f32();
                let u = bounds.size.width.as_f32() / 217.0;
                for (col, col_arr) in grid_colors.iter().enumerate() {
                    for (row, cell) in col_arr.iter().enumerate() {
                        let Some((date, color)) = cell else {
                            continue;
                        };
                        let x = (17.0 + col as f32 * 17.0) * u;
                        let y = (row as f32 * 17.0) * u;
                        let cs = 13.0 * u;
                        let is_hovered = hover_day == Some(*date);
                        if is_hovered {
                            let outer = Bounds::new(
                                point(px(ox + x - u), px(oy + y - u)),
                                gpui_kit::size(px(15.0 * u), px(15.0 * u)),
                            );
                            window.paint_quad(quad(
                                outer,
                                Corners::all(px(4.2 * u)),
                                ring_ink,
                                Edges::<Pixels>::default(),
                                transparent_black(),
                                BorderStyle::Solid,
                            ));
                        }
                        let inner = Bounds::new(
                            point(px(ox + x), px(oy + y)),
                            gpui_kit::size(px(cs), px(cs)),
                        );
                        let fill = if loading_alpha < 0.999 {
                            color.opacity(loading_alpha)
                        } else {
                            *color
                        };
                        window.paint_quad(quad(
                            inner,
                            Corners::all(px(3.0 * u)),
                            fill,
                            Edges::<Pixels>::default(),
                            transparent_black(),
                            BorderStyle::Solid,
                        ));
                    }
                }
            },
        )
        .size_full();

        let heat_bounds_for_move = self.heat_bounds.clone();
        heat_wrap = heat_wrap
            .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                if !*hovered && view.hover_day.take().is_some() {
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(move |view, ev: &MouseMoveEvent, _, cx| {
                let Some(bounds) = heat_bounds_for_move.get() else {
                    return;
                };
                let w = bounds.size.width.as_f32();
                if w <= 1.0 {
                    return;
                }
                let u = w / 217.0;
                let lx = (ev.position.x.as_f32() - bounds.origin.x.as_f32()) / u;
                let ly = (ev.position.y.as_f32() - bounds.origin.y.as_f32()) / u;
                let gx = lx - 17.0;
                let next_day = if gx >= 0.0 && ly >= 0.0 {
                    let col = (gx / 17.0).floor() as i32;
                    let row = (ly / 17.0).floor() as i32;
                    let in_x = gx - col as f32 * 17.0;
                    let in_y = ly - row as f32 * 17.0;
                    if (0..HEAT_WEEKS as i32).contains(&col)
                        && (0..HEAT_DAYS as i32).contains(&row)
                        && in_x <= 15.0
                        && in_y <= 15.0
                    {
                        let start = tokens::window_start(Local::now().date_naive());
                        let d = start
                            + chrono::Duration::days((col as usize * HEAT_DAYS + row as usize) as i64);
                        if d <= Local::now().date_naive() {
                            Some(d)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if view.hover_day != next_day {
                    view.hover_day = next_day;
                    cx.notify();
                }
            }))
            .child(grid_canvas);

        // Legend row (height 12px, mt 5px).
        let mut swatches = div().flex().items_center().gap(s(4.0));
        for lvl in 0..=4_u8 {
            swatches = swatches.child(
                div()
                    .w(s(8.0))
                    .h(s(8.0))
                    .rounded(s(2.0))
                    .bg(t.heat_color(lvl)),
            );
        }
        let legend = div()
            .mt(s(5.0))
            .h(s(12.0))
            .flex()
            .items_center()
            .gap(s(4.0))
            .text_size(s(9.0))
            .line_height(s(12.0))
            .text_color(t.ink_dim)
            .whitespace_nowrap()
            .child("少")
            .child(swatches)
            .child(format!("多 · {} 天活跃", stats.active_days));

        let left_col = div()
            .w(s(217.0))
            .h(s(144.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .child(month_row)
            .child(heat_wrap)
            .child(legend);

        // Right stats column (width 145px, ml 12px).
        let today_str = if has_data {
            tokens::fmt_tok(stats.today_val)
        } else {
            "—".to_string()
        };
        let week_str = if has_data {
            tokens::fmt_tok(stats.week_val)
        } else {
            "—".to_string()
        };
        let total_str = if has_data {
            tokens::fmt_tok(stats.total_for(metric))
        } else {
            "—".to_string()
        };
        let val_color = if has_data { t.ink } else { t.ink_dim };
        let sub_str = if !has_data {
            if self.token_loading {
                "读取中…".to_string()
            } else {
                "尚未读取到 transcript".to_string()
            }
        } else {
            match metric {
                TokenMetric::Effective => format!("另含缓存 {}", tokens::fmt_tok(stats.total_cache_read)),
                TokenMetric::Cache => format!("其中有效 {}", tokens::fmt_tok(stats.total_effective)),
            }
        };

        let metric_btn = |id: &'static str, target: TokenMetric| {
            let active = metric == target;
            let mut el = div()
                .id(id)
                .px(s(5.0))
                .py(s(2.0))
                .rounded(s(5.0))
                .text_size(s(9.0))
                .line_height(s(12.0))
                .cursor_pointer()
                .whitespace_nowrap()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _, _, cx| {
                    if view.config.token_metric != target {
                        view.config.token_metric = target;
                        view.save_config();
                        cx.notify();
                    }
                }))
                .child(target.label_zh());
            if active {
                el = el
                    .bg(t.active_bg)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink);
            } else {
                el = el.text_color(t.ink_muted).hover(|st| st.text_color(t.ink));
            }
            el
        };

        let metric_row = div()
            .flex()
            .items_center()
            .gap(s(6.0))
            .child(
                div()
                    .text_size(s(9.0))
                    .line_height(s(12.0))
                    .text_color(t.ink_dim)
                    .whitespace_nowrap()
                    .child("口径"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(1.5))
                    .p(s(1.5))
                    .rounded(s(6.0))
                    .bg(t.surface_subtle)
                    .border_1()
                    .border_color(t.badge_border)
                    .child(metric_btn("btn-metric-eff", TokenMetric::Effective))
                    .child(metric_btn("btn-metric-cache", TokenMetric::Cache)),
            );

        let right_col = div()
            .flex_1()
            .ml(s(12.0))
            .h(s(144.0))
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(s(9.0))
                            .line_height(s(12.0))
                            .text_color(t.ink_dim)
                            .whitespace_nowrap()
                            .child("今日"),
                    )
                    .child(
                        div()
                            .font(t.mono.clone())
                            .text_size(s(16.0))
                            .line_height(s(21.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(val_color)
                            .whitespace_nowrap()
                            .child(today_str),
                    ),
            )
            .child(
                div()
                    .mt(s(5.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(s(9.0))
                            .line_height(s(12.0))
                            .text_color(t.ink_dim)
                            .whitespace_nowrap()
                            .child("近 7 天"),
                    )
                    .child(
                        div()
                            .font(t.mono.clone())
                            .text_size(s(13.0))
                            .line_height(s(18.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(val_color)
                            .whitespace_nowrap()
                            .child(week_str),
                    ),
            )
            .child(
                div()
                    .mt(s(5.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(s(9.0))
                            .line_height(s(12.0))
                            .text_color(t.ink_dim)
                            .whitespace_nowrap()
                            .child("累计"),
                    )
                    .child(
                        div()
                            .font(t.mono.clone())
                            .text_size(s(13.0))
                            .line_height(s(18.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(val_color)
                            .whitespace_nowrap()
                            .child(total_str),
                    )
                    .child(
                        div()
                            .mt(s(1.0))
                            .text_size(s(8.5))
                            .line_height(s(12.0))
                            .text_color(t.ink_dim)
                            .whitespace_nowrap()
                            .child(sub_str),
                    ),
            )
            .child(div().flex_1())
            .child(metric_row);

        let mut body = div()
            .relative()
            .w_full()
            .h(s(144.0))
            .flex()
            .items_start()
            .child(left_col)
            .child(right_col);

        if let Some(day) = hover_day {
            if let Some((col, row)) = find_cell_coords(&stats.grid, day) {
                let d = self
                    .token_history
                    .day_for(account, day)
                    .unwrap_or_default();
                let cell_x = 17.0 + col as f32 * 17.0;
                let cell_y = 12.0 + row as f32 * 17.0;
                let tip_left = (cell_x + 6.5 - 84.0).clamp(0.0, 49.0);
                let tip_h_est = 98.0;
                let tip_top = if row < 2 {
                    cell_y + 13.0 + 8.0
                } else {
                    cell_y - 6.0 - tip_h_est
                };

                let tooltip = div()
                    .absolute()
                    .left(s(tip_left))
                    .top(s(tip_top))
                    .w(s(168.0))
                    .px(s(10.0))
                    .py(s(8.0))
                    .rounded(s(9.0))
                    .bg(t.tooltip_bg)
                    .border_1()
                    .border_color(t.tooltip_border)
                    .shadow(vec![BoxShadow {
                        color: t.tooltip_shadow,
                        offset: point(px(0.0), s(12.0)),
                        blur_radius: s(30.0),
                        spread_radius: px(0.0),
                        inset: false,
                    }])
                    .occlude()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .mb(s(3.0))
                            .child(
                                div()
                                    .text_size(s(9.5))
                                    .line_height(s(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .whitespace_nowrap()
                                    .child(format!(
                                        "{} {}",
                                        day.format("%m-%d"),
                                        tokens::weekday_zh(day.weekday())
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(s(9.5))
                                    .line_height(s(13.0))
                                    .text_color(t.ink_muted)
                                    .whitespace_nowrap()
                                    .child(metric.label_zh()),
                            ),
                    )
                    .child(tooltip_kv(
                        "有效",
                        tokens::fmt_tok(d.effective()),
                        t.ink_muted,
                        t.ink,
                        ui_scale,
                        t,
                    ))
                    .child(
                        div()
                            .text_size(s(8.5))
                            .line_height(s(13.0))
                            .text_color(t.ink_dim)
                            .whitespace_nowrap()
                            .child(format!(
                                "输入 {} · 输出 {}",
                                tokens::fmt_commas(d.input),
                                tokens::fmt_commas(d.output)
                            )),
                    )
                    .child(tooltip_kv(
                        "缓存读取",
                        tokens::fmt_tok(d.cache_read),
                        t.ink_muted,
                        t.ink,
                        ui_scale,
                        t,
                    ))
                    .child(div().my(s(4.0)).h(px(1.0)).w_full().bg(t.rule))
                    .child(tooltip_kv(
                        "合计",
                        tokens::fmt_tok(d.with_cache()),
                        t.ink_secondary,
                        t.ink,
                        ui_scale,
                        t,
                    ));

                body = body.child(tooltip);
            }
        }

        div()
            .relative()
            .flex()
            .flex_col()
            .px(s(13.0))
            .py(s(11.0))
            .rounded(s(14.0))
            .bg(t.card_bg)
            .border_1()
            .border_color(t.card_border)
            .child(head)
            .child(body)
    }
}

impl Drop for IslandView {
    fn drop(&mut self) {
        if let Some(tex) = self.cover_dyn_tex.take() {
            tex.remove();
        }
    }
}

impl Render for IslandView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = IslandTheme::resolve(&self.config.theme, window.appearance());
        let now = Instant::now();
        let still_animating = self.advance_springs(now);
        let pill_resizing = self.advance_pill_size(now);
        let music_animating = self.advance_music_motion(now, &t);
        let music_playing_visible = self.music_active
            && self.media_snap.status == PlaybackStatus::Playing
            && (self.active_tab == IslandTab::Music || !self.target_expanded);
        let ui_scale = self.effective_ui_scale();
        self.sync_rotated_cover(window);
        self.sync_lyric_layouts(window, &t, now, ui_scale);
        let max_scale = self.effective_max_scale();
        let hwnd = dock::make_hwnd(self.hwnd_raw);
        let hwnd_dpi = dock::scale_factor_for(hwnd);
        let render_dpi = window.scale_factor();
        if (hwnd_dpi - self.last_dpi_scale).abs() > 0.001 {
            self.last_dpi_scale = hwnd_dpi;
            self.last_rgn = None;
        }
        let sub = self.current_subrect();
        let dpi_settled = (render_dpi - hwnd_dpi).abs() <= 0.001;
        self.sync_window_region_with_dpi(
            sub,
            render_dpi,
            !still_animating && !pill_resizing && !self.resizing && self.resize_canvas_scale.is_none(),
        );
        // Run native VSync request_animation_frame() during morph/resize/DPI settle,
        // lyric transitions, and active visible music playback for liquid-smooth motion
        // and full-refresh-rate continuous cover rotation.
        if still_animating || pill_resizing || !dpi_settled || music_animating || music_playing_visible {
            window.request_animation_frame();
        }

        let edge = self.effective_dock();
        let inner_w = sub.w.max(1.0);
        let inner_h = sub.h.max(1.0);
        let pill_w = self.pill_w_cur * ui_scale;
        let pill_h = self.pill_h_cur * ui_scale;
        let p = self.blend_progress();

        let anchor_pos = |cw: f32, ch: f32| -> (f32, f32) {
            match edge {
                DockEdge::Top | DockEdge::Free => ((inner_w - cw) * 0.5, 0.0),
                DockEdge::Bottom => ((inner_w - cw) * 0.5, inner_h - ch),
                DockEdge::Left => (0.0, (inner_h - ch) * 0.5),
                DockEdge::Right => (inner_w - cw, (inner_h - ch) * 0.5),
            }
        };

        let mut content = div().relative().size_full().overflow_hidden();

        if p < 0.38 {
            let pill_alpha = if p <= 0.001 {
                1.0
            } else {
                (1.0 - p / 0.38).clamp(0.0, 1.0)
            };
            let (ax, ay) = anchor_pos(pill_w, pill_h);
            let pill = if edge.is_vertical() {
                self.render_pill_vertical(&t, ui_scale, cx)
            } else {
                self.render_pill_horizontal(&t, ui_scale, cx)
            };
            content = content.child(
                div()
                    .absolute()
                    .left(px(ax))
                    .top(px(ay))
                    .w(px(pill_w))
                    .h(px(pill_h))
                    .opacity(pill_alpha)
                    .child(pill),
            );
        }

        if p > 0.20 {
            let exp_alpha = if p >= 0.999 {
                1.0
            } else {
                ((p - 0.20) / 0.80).clamp(0.0, 1.0)
            };
            let ew = dock::EXPANDED_W * ui_scale;
            let eh = dock::EXPANDED_H * ui_scale;
            let (ax, ay) = anchor_pos(ew, eh);
            content = content.child(
                div()
                    .absolute()
                    .left(px(ax))
                    .top(px(ay))
                    .w(px(ew))
                    .h(px(eh))
                    .opacity(exp_alpha)
                    .child(self.render_expanded(&t, ui_scale, max_scale, cx)),
            );
        }

        // Avoid the GDI SetWindowRgn + SDF border double-arc seam on dark collapsed pills.
        // Light mode keeps its subtle edge border; dark mode smoothly fades the hairline
        // in only as the panel expands away from the tight pill corner radius.
        let border_alpha = if t.is_dark { p.clamp(0.0, 1.0) } else { 1.0 };
        let mut shell = self
            .apply_dock_corners(
                div()
                    .absolute()
                    .left(px(sub.x))
                    .top(px(sub.y))
                    .w(px(sub.w))
                    .h(px(sub.h))
                    .overflow_hidden(),
                sub.radius,
            )
            .child(content);

        if border_alpha > 0.02 {
            let border_overlay = self
                .apply_dock_corners(
                    div()
                        .absolute()
                        .inset_0()
                        .border_color(t.island_border.opacity(border_alpha)),
                    sub.radius,
                )
                .map(|d| match edge {
                    DockEdge::Top => d.border_l_1().border_r_1().border_b_1(),
                    DockEdge::Bottom => d.border_l_1().border_r_1().border_t_1(),
                    DockEdge::Left => d.border_t_1().border_r_1().border_b_1(),
                    DockEdge::Right => d.border_t_1().border_l_1().border_b_1(),
                    DockEdge::Free => d.border_1(),
                });
            shell = shell.child(border_overlay);
        }

        // Fill the fixed-size HWND with solid `island_bg` behind `SetWindowRgn`
        // so Win11 never flashes a white or transparent fringe if region clipping
        // leads swapchain `Present()` by a millisecond during morphing.
        div()
            .id("island-root")
            .size_full()
            .relative()
            .bg(t.island_bg)
            .font_family(t.sans.clone())
            .on_scroll(cx.listener(|view, event: &gpui_kit::ScrollEvent, _, cx| {
                if !event.modifiers.control {
                    return;
                }
                let delta = match event.delta {
                    ScrollDelta::Lines(pt) => (pt.y / 3.0).clamp(-2.0, 2.0) * 0.03,
                    ScrollDelta::Pixels(pt) => (pt.y.as_f32() * 0.0015).clamp(-0.08, 0.08),
                    ScrollDelta::Pages(pt) => (pt.y * 0.08).clamp(-0.15, 0.15),
                };
                cx.stop_propagation();
                view.apply_stepless_zoom_delta(delta, cx);
            }))
            .on_pinch(cx.listener(|view, event: &gpui_kit::PinchEvent, _, cx| {
                cx.stop_propagation();
                view.apply_stepless_zoom_delta(event.delta.clamp(-0.15, 0.15), cx);
            }))
            .child(shell)
    }
}

fn build_account_ring(
    size: f32,
    quota: Option<&ProviderQuota>,
    mode: UsageDisplay,
    accent: Hsla,
    t: &IslandTheme,
) -> impl IntoElement {
    let error = matches!(
        quota,
        Some(
            ProviderQuota::Error { .. }
                | ProviderQuota::ActionRequired { .. }
                | ProviderQuota::NotConfigured { .. }
        )
    );
    let summary = antigravity_cli::pill_account_summary(quota, mode);
    let outer_fraction = summary
        .and_then(|s| s.five_hour)
        .map(|q| (q.displayed_pct / 100.0).clamp(0.0, 1.0) as f32);
    let inner_fraction = summary
        .and_then(|s| s.weekly)
        .map(|q| (q.displayed_pct / 100.0).clamp(0.0, 1.0) as f32);
    let outer_color = summary
        .and_then(|s| s.five_hour)
        .map(|q| t.tone_color(quota::quota_tone(q.used_pct)))
        .unwrap_or(t.ink_dim);
    let inner_color = summary
        .and_then(|s| s.weekly)
        .map(|q| t.weekly_ring_color(quota::quota_tone(q.used_pct), accent))
        .unwrap_or_else(|| accent.opacity(0.45));

    dual_quota_ring(DualRingSpec {
        size,
        outer_fraction,
        inner_fraction,
        outer_color,
        inner_color,
        outer_track: t.ring_track,
        inner_track: t.ring_track_inner,
        error,
        error_color: t.crit,
    })
}

fn render_window_row(w: &QuotaWindow, mode: UsageDisplay, ui_scale: f32, t: &IslandTheme) -> Div {
    let s = |v: f32| px(v * ui_scale);
    let tone = quota::quota_tone(w.percent);
    let tone_color = t.tone_color(tone);
    let disp_val = mode.displayed_percent(w.percent);

    let now_ts = quota::now();
    let pace_ratio = match (w.window_seconds, w.resets_at) {
        (Some(len), Some(end)) if len > 0 => {
            let elapsed = ((now_ts - (end - len)) as f64 / len as f64).clamp(0.0, 1.0);
            Some(elapsed as f32)
        }
        _ => None,
    };
    let ahead = pace_ratio.is_some_and(|p| w.percent > p as f64 * 100.0 + PACE_TOLERANCE);

    let (group_name, window_tag) = match w.label.split_once(" · ") {
        Some((g, tag)) => (g, tag),
        None => (w.label.as_str(), ""),
    };
    let weekly = w.window_seconds.is_some_and(|len| len >= 86_400)
        || window_tag.contains('周')
        || window_tag.to_ascii_lowercase().contains("week");

    let mut left_line = div()
        .flex()
        .items_center()
        .min_w_0()
        .child(
            div()
                .text_size(s(11.5))
                .line_height(s(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.ink_secondary)
                .whitespace_nowrap()
                .child(group_name.to_string()),
        );
    if !window_tag.is_empty() {
        left_line = left_line.child(
            div()
                .ml(s(5.0))
                .px(s(5.0))
                .py(s(0.5))
                .rounded(s(4.5))
                .bg(t.surface_subtle)
                .border_1()
                .border_color(t.badge_border)
                .text_size(s(9.0))
                .line_height(s(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink_muted)
                .whitespace_nowrap()
                .child(window_tag.to_string()),
        );
    }
    left_line = left_line.child(
        div()
            .ml(s(8.0))
            .text_size(s(9.5))
            .line_height(s(13.0))
            .text_color(t.ink_dim)
            .whitespace_nowrap()
            .child(format_reset_zh(w.resets_at, now_ts)),
    );
    if ahead {
        let warn_col = t.warn;
        let tri = canvas(
            |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut gpui_kit::App| bounds,
            move |_bounds, bounds: Bounds<Pixels>, window: &mut Window, _cx: &mut gpui_kit::App| {
                let ox = bounds.origin.x.as_f32();
                let oy = bounds.origin.y.as_f32();
                let w_ = bounds.size.width.as_f32();
                let h_ = bounds.size.height.as_f32();
                let mut pb = PathBuilder::fill();
                pb.move_to(point(px(ox + w_ * 0.5), px(oy)));
                pb.line_to(point(px(ox + w_), px(oy + h_)));
                pb.line_to(point(px(ox), px(oy + h_)));
                pb.close();
                if let Ok(path) = pb.build() {
                    window.paint_path(path, warn_col);
                }
            },
        )
        .w(s(5.6))
        .h(s(3.8))
        .flex_shrink_0();

        left_line = left_line.child(
            div()
                .ml(s(6.0))
                .px(s(5.5))
                .py(s(0.5))
                .rounded_full()
                .bg(t.warn.opacity(0.14))
                .border_1()
                .border_color(t.warn.opacity(0.30))
                .flex()
                .items_center()
                .gap(s(3.0))
                .whitespace_nowrap()
                .child(tri)
                .child(
                    div()
                        .text_size(s(9.0))
                        .line_height(s(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.warn)
                        .whitespace_nowrap()
                        .child("消耗偏快"),
                ),
        );
    }

    let line_a = div()
        .flex()
        .items_center()
        .justify_between()
        .h(s(20.0))
        .w_full()
        .child(left_line)
        .child(
            div()
                .flex()
                .items_baseline()
                .gap(s(1.5))
                .flex_shrink_0()
                .whitespace_nowrap()
                .child(
                    div()
                        .font(t.mono.clone())
                        .text_size(s(15.0))
                        .line_height(s(20.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(tone_color)
                        .child(format_pct(disp_val)),
                )
                .child(
                    div()
                        .text_size(s(10.0))
                        .line_height(s(13.0))
                        .text_color(t.ink_dim)
                        .child("%"),
                ),
        );

    let band = render_tick_band(TickBandSpec {
        used: w.percent.clamp(0.0, 100.0) as f32,
        elapsed: pace_ratio,
        remaining_mode: mode == UsageDisplay::Remaining,
        weekly,
        ui_scale,
        tone_color,
        warn: t.warn,
        pace_line: t.pace_line,
        pace_halo: t.pace_halo,
        tick_track: t.tick_track,
    });

    div()
        .flex()
        .flex_col()
        .gap(s(1.0))
        .child(line_a)
        .child(band)
}

#[derive(Clone, Copy)]
struct TickBandSpec {
    used: f32,
    elapsed: Option<f32>,
    remaining_mode: bool,
    weekly: bool,
    ui_scale: f32,
    tone_color: Hsla,
    warn: Hsla,
    pace_line: Hsla,
    pace_halo: Hsla,
    tick_track: Hsla,
}

fn render_tick_band(spec: TickBandSpec) -> impl IntoElement {
    let s = |v: f32| px(v * spec.ui_scale);
    canvas(
        |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut gpui_kit::App| bounds,
        move |_bounds, bounds: Bounds<Pixels>, window: &mut Window, _cx: &mut gpui_kit::App| {
            let w = bounds.size.width.as_f32();
            if w <= 1.0 {
                return;
            }
            let ox = bounds.origin.x.as_f32();
            let oy = bounds.origin.y.as_f32();
            let u = w / 374.0;
            let n: usize = if spec.weekly { 25 } else { 50 };
            let tw = if spec.weekly { 4.4 } else { 3.2 } * u;
            let pitch = w / n as f32;
            let base = 18.5 * u;
            let th_f = 14.0 * u;
            let th_u = 8.0 * u;

            let p = (if spec.remaining_mode {
                100.0 - spec.used
            } else {
                spec.used
            } / 100.0)
                .clamp(0.0, 1.0);
            let k = (p * n as f32 + 1e-6).floor();
            let frac = p * n as f32 - k;

            let mut rect = |x: f32, y: f32, rw: f32, rh: f32, r: f32, c: Hsla| {
                let b = Bounds::new(
                    point(px(ox + x), px(oy + y)),
                    gpui_kit::size(px(rw), px(rh)),
                );
                window.paint_quad(quad(
                    b,
                    Corners::all(px(r)),
                    c,
                    Edges::<Pixels>::default(),
                    transparent_black(),
                    BorderStyle::Solid,
                ));
            };

            for i in 0..n {
                let x = i as f32 * pitch + (pitch - tw) * 0.5;
                let fi = i as f32;
                if fi < k {
                    rect(x, base - th_f, tw, th_f, tw * 0.5, spec.tone_color);
                } else if (fi - k).abs() < 0.01 && frac > 0.06 {
                    rect(
                        x,
                        base - th_f,
                        tw,
                        th_f,
                        tw * 0.5,
                        spec.tone_color.opacity(0.38),
                    );
                } else {
                    rect(x, base - th_u, tw, th_u, tw * 0.5, spec.tick_track);
                }
            }

            if let Some(e) = spec.elapsed {
                let pd = if spec.remaining_mode { 1.0 - e } else { e };
                let min_x = 2.5 * u;
                let x = (pd * w).clamp(min_x, (w - min_x).max(min_x));
                let ahead = spec.used as f64 > e as f64 * 100.0 + PACE_TOLERANCE;
                rect(x - 2.25 * u, 0.5 * u, 4.5 * u, 19.0 * u, 2.25 * u, spec.pace_halo);
                rect(
                    x - 0.75 * u,
                    0.5 * u,
                    1.5 * u,
                    19.0 * u,
                    0.75 * u,
                    if ahead { spec.warn } else { spec.pace_line },
                );
                if ahead {
                    let mut pb = PathBuilder::fill();
                    pb.move_to(point(px(ox + x), px(oy + 5.4 * u)));
                    pb.line_to(point(px(ox + x - 3.4 * u), px(oy + 0.9 * u)));
                    pb.line_to(point(px(ox + x + 3.4 * u), px(oy + 0.9 * u)));
                    pb.close();
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, spec.warn);
                    }
                }
            }
        },
    )
    .w_full()
    .h(s(20.0))
    .flex_shrink_0()
}

fn find_cell_coords(
    grid: &[[Option<tokens::HeatCell>; HEAT_DAYS]; HEAT_WEEKS],
    target: NaiveDate,
) -> Option<(usize, usize)> {
    for (col, col_arr) in grid.iter().enumerate() {
        for (row, cell) in col_arr.iter().enumerate() {
            if let Some(c) = cell {
                if c.date == target {
                    return Some((col, row));
                }
            }
        }
    }
    None
}

fn tooltip_kv(
    label: &'static str,
    val: String,
    label_color: Hsla,
    val_color: Hsla,
    ui_scale: f32,
    t: &IslandTheme,
) -> Div {
    let s = |v: f32| px(v * ui_scale);
    div()
        .flex()
        .items_center()
        .justify_between()
        .whitespace_nowrap()
        .child(
            div()
                .text_size(s(9.5))
                .line_height(s(15.0))
                .text_color(label_color)
                .child(label),
        )
        .child(
            div()
                .font(t.mono.clone())
                .text_size(s(9.5))
                .line_height(s(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(val_color)
                .child(val),
        )
}

#[allow(clippy::too_many_arguments)]
fn pill_account_cell(
    short: &'static str,
    quota: Option<&ProviderQuota>,
    loading: bool,
    mode: UsageDisplay,
    accent: Hsla,
    ui_scale: f32,
    t: &IslandTheme,
) -> Div {
    let s = |v: f32| px(v * ui_scale);
    let summary = antigravity_cli::pill_account_summary(quota, mode);
    let is_error = matches!(
        quota,
        Some(
            ProviderQuota::Error { .. }
                | ProviderQuota::ActionRequired { .. }
                | ProviderQuota::NotConfigured { .. }
        )
    );

    let metrics = match summary {
        Some(sm) => {
            let (fh_txt, fh_col) = match sm.five_hour {
                Some(q) => (
                    format!("{}%", q.displayed_pct.round() as i32),
                    t.tone_color(quota::quota_tone(q.used_pct)),
                ),
                None => ("--".to_string(), t.ink_dim),
            };
            let (wk_txt, wk_col) = match sm.weekly {
                Some(q) => {
                    let tone = quota::quota_tone(q.used_pct);
                    let col = if tone == QuotaTone::Ok {
                        t.ink_secondary
                    } else {
                        t.tone_color(tone)
                    };
                    (format!("{}%", q.displayed_pct.round() as i32), col)
                }
                None => ("--".to_string(), t.ink_dim),
            };
            div()
                .flex()
                .items_baseline()
                .gap(s(3.0))
                .child(div().text_size(s(9.0)).text_color(t.ink_dim).child("5h"))
                .child(
                    div()
                        .font(t.mono.clone())
                        .text_size(s(11.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(fh_col)
                        .child(fh_txt),
                )
                .child(div().text_size(s(9.0)).text_color(t.ink_dim).child("·"))
                .child(div().text_size(s(9.0)).text_color(t.ink_dim).child("周"))
                .child(
                    div()
                        .font(t.mono.clone())
                        .text_size(s(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(wk_col)
                        .child(wk_txt),
                )
        }
        None if loading => div()
            .text_size(s(10.0))
            .text_color(t.ink_dim)
            .child("5h …"),
        None if is_error => div()
            .text_size(s(10.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.crit)
            .child("需登录"),
        None => div()
            .text_size(s(10.0))
            .text_color(t.ink_dim)
            .child("--"),
    };

    div()
        .flex()
        .items_center()
        .gap(s(7.0))
        .child(build_account_ring(24.0 * ui_scale, quota, mode, accent, t))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(s(1.5))
                .child(
                    div()
                        .text_size(s(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(s(12.0))
                        .text_color(t.ink)
                        .child(short),
                )
                .child(metrics),
        )
}

#[allow(clippy::too_many_arguments)]
fn vertical_account_block(
    short: &'static str,
    quota: Option<&ProviderQuota>,
    loading: bool,
    mode: UsageDisplay,
    accent: Hsla,
    ui_scale: f32,
    t: &IslandTheme,
) -> Div {
    let s = |v: f32| px(v * ui_scale);
    let summary = antigravity_cli::pill_account_summary(quota, mode);
    let (fh_txt, fh_col, wk_txt, wk_col) = match summary {
        Some(sm) => {
            let (ft, fc) = match sm.five_hour {
                Some(q) => (
                    format!("{}%", q.displayed_pct.round() as i32),
                    t.tone_color(quota::quota_tone(q.used_pct)),
                ),
                None => ("--".to_string(), t.ink_dim),
            };
            let (wt, wc) = match sm.weekly {
                Some(q) => {
                    let tone = quota::quota_tone(q.used_pct);
                    let col = if tone == QuotaTone::Ok {
                        t.ink_secondary
                    } else {
                        t.tone_color(tone)
                    };
                    (format!("{}%", q.displayed_pct.round() as i32), col)
                }
                None => ("--".to_string(), t.ink_dim),
            };
            (ft, fc, wt, wc)
        }
        None if loading => ("…".to_string(), t.ink_dim, "…".to_string(), t.ink_dim),
        None if quota.is_some() => ("!".to_string(), t.crit, "!".to_string(), t.crit),
        None => ("--".to_string(), t.ink_dim, "--".to_string(), t.ink_dim),
    };

    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(s(3.5))
        .w_full()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .gap(s(5.0))
                .child(build_account_ring(22.0 * ui_scale, quota, mode, accent, t))
                .child(
                    div()
                        .text_size(s(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.ink)
                        .child(short),
                ),
        )
        .child(
            div()
                .flex()
                .items_baseline()
                .gap(s(3.0))
                .child(div().text_size(s(9.0)).text_color(t.ink_dim).child("5h"))
                .child(
                    div()
                        .font(t.mono.clone())
                        .text_size(s(11.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(fh_col)
                        .child(fh_txt),
                ),
        )
        .child(
            div()
                .flex()
                .items_baseline()
                .gap(s(3.0))
                .child(div().text_size(s(9.0)).text_color(t.ink_dim).child("周"))
                .child(
                    div()
                        .font(t.mono.clone())
                        .text_size(s(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(wk_col)
                        .child(wk_txt),
                ),
        )
}

fn icon_btn(
    id: &'static str,
    icon_path: &'static str,
    active: bool,
    ui_scale: f32,
    t: &IslandTheme,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> Stateful<Div> {
    icon_btn_sized(id, icon_path, 24.0, 12.5, active, ui_scale, t, on_click)
}

#[allow(clippy::too_many_arguments)]
fn icon_btn_sized(
    id: &'static str,
    icon_path: &'static str,
    box_size: f32,
    svg_size: f32,
    active: bool,
    ui_scale: f32,
    t: &IslandTheme,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> Stateful<Div> {
    let s = |v: f32| px(v * ui_scale);
    div()
        .id(id)
        .w(s(box_size))
        .h(s(box_size))
        .rounded(s(6.5))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(if active { t.active_bg } else { transparent_black() })
        .hover(|st| st.bg(t.hover_bg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click)
        .child(
            svg()
                .path(icon_path)
                .size(s(svg_size))
                .text_color(if active { t.ink } else { t.ink_muted }),
        )
}

fn format_pct(val: f64) -> String {
    if (val > 0.0 && val < 1.0) || (val > 99.0 && val < 100.0) {
        format!("{val:.1}")
    } else {
        format!("{}", val.round() as i32)
    }
}

/// Visibility state transition for "show music only when playing" (with optional
/// pause grace period so the user can hit Resume before returning to AGY quota).
fn next_music_active(
    currently_active: bool,
    paused_since: Option<Instant>,
    has_session: bool,
    status: PlaybackStatus,
    pause_grace: Duration,
    now: Instant,
) -> (bool, Option<Instant>) {
    if !has_session {
        return (false, None);
    }
    match status {
        PlaybackStatus::Playing => (true, None),
        PlaybackStatus::Paused => {
            if !currently_active || pause_grace.is_zero() {
                (false, None)
            } else {
                let since = paused_since.unwrap_or(now);
                if now.saturating_duration_since(since) < pause_grace {
                    (true, Some(since))
                } else {
                    (false, None)
                }
            }
        }
        PlaybackStatus::Stopped => (false, None),
    }
}

fn lerp_hsla(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let k = t.clamp(0.0, 1.0);
    let ra: Rgba = a.into();
    let rb: Rgba = b.into();
    Rgba {
        r: ra.r + (rb.r - ra.r) * k,
        g: ra.g + (rb.g - ra.g) * k,
        b: ra.b + (rb.b - ra.b) * k,
        a: ra.a + (rb.a - ra.a) * k,
    }
    .into()
}

fn estimate_account_cell_width(
    quota: Option<&ProviderQuota>,
    loading: bool,
    mode: UsageDisplay,
) -> f32 {
    let summary = antigravity_cli::pill_account_summary(quota, mode);
    let is_error = matches!(
        quota,
        Some(
            ProviderQuota::Error { .. }
                | ProviderQuota::ActionRequired { .. }
                | ProviderQuota::NotConfigured { .. }
        )
    );
    let text_w = match summary {
        Some(sm) => {
            let fh_chars = match sm.five_hour {
                Some(q) => format!("{}%", q.displayed_pct.round() as i32).len(),
                None => 2,
            };
            let wk_chars = match sm.weekly {
                Some(q) => format!("{}%", q.displayed_pct.round() as i32).len(),
                None => 2,
            };
            // "5h" + gap + fh + gap + "·" + gap + "周" + gap + wk
            12.0 + 3.0 + fh_chars as f32 * 6.9 + 3.0 + 3.5 + 3.0 + 10.5 + 3.0 + wk_chars as f32 * 6.4
        }
        None if loading => 34.0,
        None if is_error => 36.0,
        None => 24.0,
    };
    24.0 + 7.0 + text_w
}

/// Renders a single lyric word/character span with lightweight pure glyph-shaped glow
/// (zero background fill, zero rounded box, zero rectangular box shadow).
/// Uses 1 text node when un-glowing, 3 nodes when glowing in the pill, and 5 in expanded card
/// so DirectWrite text-layout cost stays low even at 120–144 Hz.
#[allow(clippy::too_many_arguments)]
fn render_glyph_glow_token(
    text: String,
    font_sz: f32,
    lh: f32,
    weight: FontWeight,
    text_color: Hsla,
    accent: Hsla,
    glow_strength: f32,
    outer_halo: bool,
    lift_y: f32,
    ui_scale: f32,
    is_dark: bool,
) -> Div {
    let s = |v: f32| px(v * ui_scale);
    if glow_strength <= 0.04 {
        let mut plain = div()
            .flex_shrink_0()
            .text_size(s(font_sz))
            .line_height(s(lh))
            .font_weight(weight)
            .text_color(text_color)
            .whitespace_nowrap();
        if lift_y.abs() > 0.01 {
            plain = plain.relative().top(px(lift_y));
        }
        return plain.child(text);
    }

    let mut wrap = div()
        .relative()
        .flex_shrink_0()
        .text_size(s(font_sz))
        .line_height(s(lh))
        .font_weight(weight)
        .text_color(text_color);
    if lift_y.abs() > 0.01 {
        wrap = wrap.top(px(lift_y));
    }

    let inner_d = (if outer_halo { 0.90 } else { 0.72 }) * ui_scale;
    let inner_a = (if is_dark { 0.36 } else { 0.16 }) * glow_strength;
    let inner_col = accent.opacity(inner_a);
    for (dx, dy) in [(-inner_d, -inner_d), (inner_d, inner_d)] {
        wrap = wrap.child(
            div()
                .absolute()
                .left(px(dx))
                .top(px(dy))
                .text_color(inner_col)
                .whitespace_nowrap()
                .child(text.clone()),
        );
    }

    if outer_halo {
        let outer_d = 1.95 * ui_scale;
        let outer_a = (if is_dark { 0.18 } else { 0.07 }) * glow_strength;
        let outer_col = accent.opacity(outer_a);
        for (dx, dy) in [(-outer_d, 0.0), (outer_d, 0.0)] {
            wrap = wrap.child(
                div()
                    .absolute()
                    .left(px(dx))
                    .top(px(dy))
                    .text_color(outer_col)
                    .whitespace_nowrap()
                    .child(text.clone()),
            );
        }
    }

    wrap.child(
        div()
            .relative()
            .whitespace_nowrap()
            .text_color(text_color)
            .child(text),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_glowing_lyric_line(
    line_idx: usize,
    tokens: Vec<lyrics::GlowToken>,
    font_sz: f32,
    lh: f32,
    accent: Hsla,
    glow: bool,
    breathe: f32,
    focus_alpha: f32,
    ui_scale: f32,
    t: &IslandTheme,
) -> Stateful<Div> {
    let s = |v: f32| px(v * ui_scale);
    let dim_color = t.ink_muted.opacity(if t.is_dark { 0.36 } else { 0.42 });
    let sung_color = if t.is_dark {
        lerp_hsla(t.ink, accent, 0.14)
    } else {
        t.ink
    };
    let peak_color = if t.is_dark {
        lerp_hsla(
            Hsla {
                h: 0.0,
                s: 0.0,
                l: 1.0,
                a: 1.0,
            },
            accent,
            0.30,
        )
    } else {
        lerp_hsla(accent, t.ink, 0.22)
    };

    let mut row = div()
        .id(("lyric-line", line_idx))
        .relative()
        .w_full()
        .my(s(3.0))
        .px(s(12.0))
        .py(s(6.0))
        .opacity(focus_alpha)
        .flex()
        .flex_wrap()
        .items_center()
        .justify_center();

    // Keep stable per-token layout slots (zero dynamic merge/split) so characters
    // never jitter horizontally by 0.5–1.5px from kerning shifts as the light wave sweeps past.
    for tok in tokens {
        let base_color = lerp_hsla(dim_color, sung_color, tok.lit);
        let text_color = lerp_hsla(base_color, peak_color, tok.focus * 0.92);
        let lift_y = -2.2 * tok.focus * ui_scale;
        let glow_strength = if glow && tok.focus > 0.03 {
            tok.focus * (0.90 + 0.10 * breathe)
        } else {
            0.0
        };
        row = row.child(render_glyph_glow_token(
            tok.text,
            font_sz,
            lh,
            FontWeight::BOLD,
            text_color,
            accent,
            glow_strength,
            tok.focus > 0.25,
            lift_y,
            ui_scale,
            t.is_dark,
        ));
    }
    row
}

/// Paints a cached single-line `LineLayout` with pixel-smooth clipped karaoke sweep
/// and lightweight leading-edge glyph glow (1 canvas element, zero per-frame relayout).
#[allow(clippy::too_many_arguments)]
fn render_karaoke_line_canvas(
    layout: Arc<LineLayout>,
    byte_len: usize,
    sweep_x: f32,
    crest: f32,
    scroll_x: f32,
    centered: bool,
    line_h: f32,
    dim_color: Hsla,
    sung_color: Hsla,
    peak_color: Hsla,
    accent: Hsla,
    glow: bool,
    ui_scale: f32,
    is_dark: bool,
    vp_measure: Option<Rc<Cell<f32>>>,
) -> impl IntoElement {
    let run_len = byte_len.min(u32::MAX as usize) as u32;
    canvas(
        |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut gpui_kit::App| bounds,
        move |_bounds, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut gpui_kit::App| {
            if let Some(ref cell) = vp_measure {
                cell.set(bounds.size.width.as_f32());
            }
            if run_len == 0 || bounds.size.width <= px(1.0) || bounds.size.height <= px(1.0) {
                return;
            }
            let bl = bounds.origin.x.as_f32();
            let br = bl + bounds.size.width.as_f32();
            let bt = bounds.origin.y;
            let bh = bounds.size.height;
            let origin_x = if centered {
                bounds.origin.x + (bounds.size.width - layout.width) * 0.5
            } else {
                bounds.origin.x - px(scroll_x)
            };
            let ox = origin_x.as_f32();
            let origin_y = bounds.origin.y + (bounds.size.height - px(line_h)) * 0.5;
            let origin = point(origin_x, origin_y);
            let lh = px(line_h);

            let clip_x = |left: f32, right: f32| -> Option<Bounds<Pixels>> {
                let l = left.max(bl);
                let r = right.min(br);
                if r - l > 0.5 {
                    Some(Bounds::new(point(px(l), bt), gpui_kit::size(px(r - l), bh)))
                } else {
                    None
                }
            };

            let make_runs = |color: Hsla| -> [DecorationRun; 1] {
                [DecorationRun {
                    len: run_len,
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }]
            };

            // Pass 1: base unplayed text.
            let base_runs = make_runs(dim_color);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                let _ = layout.paint(origin, lh, TextAlign::Left, None, &base_runs, window, cx);
            });

            // Pass 2: soft leading-edge glyph glow crest.
            if glow && crest > 0.02 {
                if let Some(crest_bounds) = clip_x(
                    ox + sweep_x - 24.0 * ui_scale,
                    ox + sweep_x + 8.0 * ui_scale,
                ) {
                    let d = 0.75 * ui_scale;
                    let glow_alpha = (if is_dark { 0.34 } else { 0.16 }) * crest;
                    let glow_runs = make_runs(accent.opacity(glow_alpha));
                    window.with_content_mask(Some(ContentMask { bounds: crest_bounds }), |window| {
                        let _ = layout.paint(
                            point(origin.x - px(d), origin.y - px(d)),
                            lh,
                            TextAlign::Left,
                            None,
                            &glow_runs,
                            window,
                            cx,
                        );
                        let _ = layout.paint(
                            point(origin.x + px(d), origin.y + px(d)),
                            lh,
                            TextAlign::Left,
                            None,
                            &glow_runs,
                            window,
                            cx,
                        );
                    });
                }
            }

            // Pass 3: sung bright text up to exact pixel `sweep_x`.
            if let Some(sung_bounds) = clip_x(bl, ox + sweep_x) {
                let sung_runs = make_runs(sung_color);
                window.with_content_mask(Some(ContentMask { bounds: sung_bounds }), |window| {
                    let _ = layout.paint(origin, lh, TextAlign::Left, None, &sung_runs, window, cx);
                });
            }

            // Pass 4: luminous leading edge right behind the sweep cursor.
            if crest > 0.02 {
                if let Some(edge_bounds) = clip_x(ox + sweep_x - 16.0 * ui_scale, ox + sweep_x) {
                    let edge_col = lerp_hsla(sung_color, peak_color, crest * 0.92);
                    let edge_runs = make_runs(edge_col);
                    window.with_content_mask(Some(ContentMask { bounds: edge_bounds }), |window| {
                        let _ = layout.paint(origin, lh, TextAlign::Left, None, &edge_runs, window, cx);
                    });
                }
            }
        },
    )
    .size_full()
}

#[derive(Clone)]
enum CoverArt {
    Static(Arc<gpui_kit::Image>),
    Dynamic(DynamicTexture),
}

fn render_circular_cover_only(
    cover: Option<CoverArt>,
    cover_px: f32,
    icon_px: f32,
    is_playing: bool,
    pos_ms: u64,
    ui_scale: f32,
    t: &IslandTheme,
) -> Div {
    let s = |v: f32| px(v * ui_scale);
    let mut frame = div()
        .relative()
        .w(s(cover_px))
        .h(s(cover_px))
        .flex_shrink_0()
        .rounded_full()
        .bg(t.surface_subtle)
        .flex()
        .items_center()
        .justify_center();

    if let Some(art) = cover {
        // CRITICAL: GPUI `img()` uses its OWN `corner_radii` inside `paint_image()`;
        // parent `div().rounded_full().overflow_hidden()` does NOT clip images to circles.
        // `DynamicTexture` carries a pre-masked anti-aliased circular BGRA alpha channel.
        match art {
            CoverArt::Static(image) => {
                frame = frame.child(
                    img(image)
                        .w(s(cover_px))
                        .h(s(cover_px))
                        .rounded_full()
                        .object_fit(ObjectFit::Cover),
                );
            }
            CoverArt::Dynamic(tex) => {
                frame = frame.child(
                    canvas(
                        |bounds: Bounds<Pixels>, _w: &mut Window, _cx: &mut gpui_kit::App| bounds,
                        move |_b, bounds: Bounds<Pixels>, window: &mut Window, _cx: &mut gpui_kit::App| {
                            let _ = window.paint_dynamic_texture(bounds, tex);
                        },
                    )
                    .w(s(cover_px))
                    .h(s(cover_px))
                    .flex_shrink_0(),
                );
            }
        }
    } else {
        // Fallback disc SVG gently rotates (16s/turn) while playing.
        let angle = if is_playing {
            ((pos_ms % 16_000) as f32 / 16_000.0) * std::f32::consts::TAU
        } else {
            0.0
        };
        frame = frame.child(
            svg()
                .path("icons/disc-3.svg")
                .size(s(icon_px))
                .text_color(t.ink_dim)
                .with_transformation(Transformation::rotate(radians(angle))),
        );
    }

    // Draw the crisp circular border OVER the clipped image so corners stay razor-round.
    frame.child(
        div()
            .absolute()
            .inset_0()
            .rounded_full()
            .border_1()
            .border_color(if t.is_dark {
                Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 1.0,
                    a: 0.16,
                }
            } else {
                Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 0.04,
                    a: 0.12,
                }
            }),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_circular_cover_with_ring(
    cover: Option<CoverArt>,
    ring_px: f32,
    cover_px: f32,
    stroke_px: f32,
    icon_px: f32,
    progress: f32,
    accent: Hsla,
    is_playing: bool,
    glow: bool,
    show_aura_rings: bool,
    show_bead: bool,
    pos_ms: u64,
    ui_scale: f32,
    t: &IslandTheme,
) -> Div {
    let s = |v: f32| px(v * ui_scale);
    let breathe = if glow && is_playing {
        (pos_ms as f32 / 1000.0 * std::f32::consts::TAU / 3.8).sin() * 0.5 + 0.5
    } else {
        0.5
    };

    let mut inner = render_circular_cover_only(cover, cover_px, icon_px, is_playing, pos_ms, ui_scale, t);
    if glow && show_aura_rings {
        let mut shadows = vec![BoxShadow {
            color: accent.opacity(if t.is_dark { 0.28 } else { 0.18 }),
            offset: point(px(0.0), if t.is_dark { px(0.0) } else { s(2.0) }),
            blur_radius: s(if t.is_dark { 16.0 } else { 12.0 }),
            spread_radius: s(if t.is_dark { 2.0 } else { 0.0 }),
            inset: false,
        }];
        shadows.push(BoxShadow {
            color: accent.opacity(if t.is_dark { 0.15 } else { 0.09 }),
            offset: point(px(0.0), s(4.0)),
            blur_radius: s(if t.is_dark { 34.0 } else { 24.0 }),
            spread_radius: s(if t.is_dark { 4.0 } else { 0.0 }),
            inset: false,
        });
        if t.is_dark {
            shadows.push(BoxShadow {
                color: accent.opacity(0.07),
                offset: point(px(0.0), s(8.0)),
                blur_radius: s(54.0),
                spread_radius: s(2.0),
                inset: false,
            });
        }
        inner = inner.shadow(shadows);
    }

    let mut wrap = div()
        .relative()
        .w(s(ring_px))
        .h(s(ring_px))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center();

    if show_aura_rings && glow {
        let inner_ring_d = ring_px + 6.0;
        let outer_ring_d = ring_px + 16.0 * (1.0 + (breathe - 0.5) * 0.09);
        wrap = wrap
            .child(
                div()
                    .absolute()
                    .w(s(outer_ring_d))
                    .h(s(outer_ring_d))
                    .rounded_full()
                    .border_1()
                    .border_color(accent.opacity(if t.is_dark {
                        0.06 + breathe * 0.06
                    } else {
                        0.05 + breathe * 0.04
                    })),
            )
            .child(
                div()
                    .absolute()
                    .w(s(inner_ring_d))
                    .h(s(inner_ring_d))
                    .rounded_full()
                    .border_1()
                    .border_color(accent.opacity(if t.is_dark {
                        0.11 + breathe * 0.10
                    } else {
                        0.08 + breathe * 0.06
                    })),
            );
    }

    let ring = cover_progress_ring(CoverRingSpec {
        size: ring_px * ui_scale,
        stroke: stroke_px * ui_scale,
        progress,
        accent,
        track: if t.is_dark {
            Hsla {
                h: 0.0,
                s: 0.0,
                l: 1.0,
                a: 0.20,
            }
        } else {
            Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.04,
                a: 0.16,
            }
        },
        show_bead,
        is_dark: t.is_dark,
        show_glow: glow,
    });

    wrap.child(inner).child(div().absolute().inset_0().child(ring))
}

fn render_download_glyph(done: bool, size: f32, color: Hsla) -> gpui_kit::AnyElement {
    canvas(
        move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut gpui_kit::App| bounds,
        move |_bounds, bounds: Bounds<Pixels>, window: &mut Window, _cx: &mut gpui_kit::App| {
            let x = bounds.origin.x.as_f32();
            let y = bounds.origin.y.as_f32();
            let w = bounds.size.width.as_f32();
            let h = bounds.size.height.as_f32();
            let stroke = (w * 0.14).clamp(1.2, 2.2);
            let mut b = PathBuilder::stroke(px(stroke)).with_style(PathStyle::Stroke(StrokeOptions {
                line_width: stroke,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            }));
            if done {
                b.move_to(point(px(x + w * 0.20), px(y + h * 0.54)));
                b.line_to(point(px(x + w * 0.42), px(y + h * 0.76)));
                b.line_to(point(px(x + w * 0.82), px(y + h * 0.28)));
            } else {
                // Downward arrow + bottom tray
                b.move_to(point(px(x + w * 0.50), px(y + h * 0.16)));
                b.line_to(point(px(x + w * 0.50), px(y + h * 0.66)));
                b.move_to(point(px(x + w * 0.28), px(y + h * 0.46)));
                b.line_to(point(px(x + w * 0.50), px(y + h * 0.68)));
                b.line_to(point(px(x + w * 0.72), px(y + h * 0.46)));
                b.move_to(point(px(x + w * 0.20), px(y + h * 0.84)));
                b.line_to(point(px(x + w * 0.80), px(y + h * 0.84)));
            }
            if let Ok(path) = b.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(size))
    .flex_shrink_0()
    .into_any_element()
}

fn render_mini_eq(
    is_playing: bool,
    pos_ms: u64,
    max_h: f32,
    ui_scale: f32,
    active_color: Hsla,
    idle_color: Hsla,
) -> Div {
    let s = |v: f32| px(v * ui_scale);
    let phase = (pos_ms as f32 / 180.0) % std::f32::consts::TAU;
    let scale_h = max_h / 14.0;
    let heights = if is_playing {
        [
            (4.5 + 8.0 * phase.sin().abs()) * scale_h,
            (4.5 + 9.0 * (phase + 1.4).sin().abs()) * scale_h,
            (4.5 + 7.5 * (phase + 2.8).sin().abs()) * scale_h,
        ]
    } else {
        [3.0 * scale_h, 3.0 * scale_h, 3.0 * scale_h]
    };
    let color = if is_playing { active_color } else { idle_color };
    div()
        .flex()
        .items_end()
        .gap(s(1.6))
        .h(s(max_h))
        .flex_shrink_0()
        .child(div().w(s(2.0)).h(s(heights[0])).rounded_full().bg(color))
        .child(div().w(s(2.0)).h(s(heights[1])).rounded_full().bg(color))
        .child(div().w(s(2.0)).h(s(heights[2])).rounded_full().bg(color))
}

fn empty_lyrics_hint(
    icon_path: &'static str,
    text: &'static str,
    ui_scale: f32,
    t: &IslandTheme,
) -> Div {
    let s = |v: f32| px(v * ui_scale);
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(s(8.0))
        .child(svg().path(icon_path).size(s(22.0)).text_color(t.ink_dim))
        .child(
            div()
                .text_size(s(12.0))
                .text_color(t.ink_dim)
                .child(text),
        )
}

fn format_reset_zh(resets_at: Option<i64>, now_ts: i64) -> String {
    let Some(ts) = resets_at else {
        return "未启动计时（满额）".to_string();
    };
    let left = ts - now_ts;
    if left <= 0 {
        return "即将重置".to_string();
    }
    let clock = match Local.timestamp_opt(ts, 0).single() {
        Some(target) => {
            let today = Local::now().date_naive();
            if target.date_naive() == today {
                target.format("%H:%M").to_string()
            } else {
                target.format("%m-%d %H:%M").to_string()
            }
        }
        None => String::new(),
    };
    if clock.is_empty() {
        format!("{}后重置", duration_zh(left))
    } else {
        format!("{}后重置 ({clock})", duration_zh(left))
    }
}

fn duration_zh(seconds: i64) -> String {
    let s = seconds.max(0);
    let days = s / 86_400;
    let hours = (s % 86_400) / 3_600;
    let mins = (s % 3_600) / 60;
    let rem = s % 60;
    if days > 0 {
        format!("{days}天{hours}小时")
    } else if hours > 0 {
        format!("{hours}小时{mins}分")
    } else if mins > 0 {
        if s < 300 && rem > 0 {
            format!("{mins}分{rem}秒")
        } else {
            format!("{mins}分")
        }
    } else {
        format!("{rem}秒")
    }
}

#[allow(dead_code)]
fn _keep_tone(_: QuotaTone) {}

#[cfg(test)]
mod music_tests {
    use super::*;

    #[test]
    fn music_only_activates_on_playing_and_respects_pause_grace() {
        let t0 = Instant::now();
        let grace = Duration::from_secs(20);
        // Paused before ever playing -> stay hidden.
        assert_eq!(
            next_music_active(false, None, true, PlaybackStatus::Paused, grace, t0),
            (false, None)
        );
        // Playing -> activate immediately.
        assert_eq!(
            next_music_active(false, None, true, PlaybackStatus::Playing, grace, t0),
            (true, None)
        );
        // Pause during active run -> keep within grace.
        let (active, since) =
            next_music_active(true, None, true, PlaybackStatus::Paused, grace, t0);
        assert!(active);
        assert_eq!(since, Some(t0));
        // Still within grace after 10s.
        assert_eq!(
            next_music_active(
                true,
                since,
                true,
                PlaybackStatus::Paused,
                grace,
                t0 + Duration::from_secs(10)
            ),
            (true, Some(t0))
        );
        // Past grace -> hide back to AGY quota.
        assert_eq!(
            next_music_active(
                true,
                since,
                true,
                PlaybackStatus::Paused,
                grace,
                t0 + Duration::from_secs(21)
            ),
            (false, None)
        );
        // Stopped or no session -> immediately hide.
        assert_eq!(
            next_music_active(true, None, true, PlaybackStatus::Stopped, grace, t0),
            (false, None)
        );
        assert_eq!(
            next_music_active(true, None, false, PlaybackStatus::Playing, grace, t0),
            (false, None)
        );
    }
}
