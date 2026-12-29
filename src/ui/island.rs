use crate::{
    antigravity_cli::{self, WIN_PROVIDER_ID, WSL_PROVIDER_ID},
    config::{self, AppConfig, DockEdge, TokenAccount, TokenMetric},
    dock,
    quota::{self, ProviderQuota, QuotaTone, QuotaWindow, UsageDisplay},
    startup,
    tokens::{self, TokenHistory, TokenScanner, HEAT_DAYS, HEAT_WEEKS},
    tray::{AppTray, TrayAction},
    ui::{
        ring::{dual_quota_ring, DualRingSpec},
        theme::IslandTheme,
    },
};
use chrono::{Datelike, Local, NaiveDate, TimeZone};
use gpui_kit::{
    canvas, div, point, prelude::*, px, quad, svg, transparent_black, BorderStyle, Bounds,
    BoxShadow, Context, Corners, CursorStyle, Div, Edges, FontWeight, Hsla, InteractiveElement,
    LineCap, LineJoin, MouseButton, MouseMoveEvent, PathBuilder, PathStyle, Pixels, Render,
    ScrollDelta, SpringConfig, SpringState, Stateful, StrokeOptions, Window,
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

// Critically-damped native physics springs (ζ ≈ 1.0): zero overshoot past the
// clipped HWND edge, with velocity-preserving mid-flight interruption.
const SPRING_LEAD_EXPAND: SpringConfig = SpringConfig::new(520.0, 45.6, 1.0);
const SPRING_FOLLOW_EXPAND: SpringConfig = SpringConfig::new(360.0, 38.0, 1.0);
const SPRING_LEAD_COLLAPSE: SpringConfig = SpringConfig::new(620.0, 49.8, 1.0);
const SPRING_FOLLOW_COLLAPSE: SpringConfig = SpringConfig::new(500.0, 44.7, 1.0);
const SPRING_EPSILON: f32 = 0.0015;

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
            hwnd_raw,
            tray,
        };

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

    fn current_subrect(&self) -> dock::SubRect {
        dock::morph_subrect(
            self.effective_dock(),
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
        cx.spawn(async move |this, cx| {
            let mut tick: u32 = 0;
            loop {
                cx.background_executor().timer(HOVER_POLL_INTERVAL).await;
                tick = tick.wrapping_add(1);
                let alive = this.update(cx, |view, cx| {
                    view.poll_hover_state(cx);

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

        div()
            .id("island-pill-h")
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .gap(s(14.0))
            .px(s(14.0))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.begin_drag_or_click(true, cx)),
            )
            .child(win_cell)
            .child(div().w(px(1.0)).h(s(22.0)).bg(t.rule))
            .child(wsl_cell)
    }

    fn render_pill_vertical(
        &self,
        t: &IslandTheme,
        ui_scale: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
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

        div()
            .id("island-pill-v")
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(s(10.0))
            .py(s(12.0))
            .px(s(8.0))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.begin_drag_or_click(true, cx)),
            )
            .child(win_block)
            .child(div().w(s(48.0)).h(px(1.0)).bg(t.rule))
            .child(wsl_block)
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
                    .child(
                        div()
                            .text_size(s(13.0))
                            .line_height(s(18.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.ink)
                            .child("Antigravity"),
                    )
                    .child(
                        div()
                            .text_size(s(9.5))
                            .line_height(s(13.0))
                            .text_color(t.ink_dim)
                            .child(format!("{updated_str} · {next_str}")),
                    ),
            )
            .child(segmented_mode)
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
            .child(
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
                    .child(token_card),
            )
            .child(footer)
            .child(corner_grip)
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

impl Render for IslandView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = IslandTheme::resolve(&self.config.theme, window.appearance());
        let still_animating = self.advance_springs(Instant::now());
        let ui_scale = self.effective_ui_scale();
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
            !still_animating && !self.resizing && self.resize_canvas_scale.is_none(),
        );
        if still_animating || !dpi_settled {
            window.request_animation_frame();
        }

        let edge = self.effective_dock();
        let (bx, by) = match edge {
            DockEdge::Top | DockEdge::Bottom => (2.0_f32, 1.0_f32),
            DockEdge::Left | DockEdge::Right => (1.0_f32, 2.0_f32),
            DockEdge::Free => (2.0_f32, 2.0_f32),
        };
        let inner_w = (sub.w - bx).max(1.0);
        let inner_h = (sub.h - by).max(1.0);
        let (pill_w, pill_h, _) = dock::pill_logical_size(edge, ui_scale);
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
            let cw = pill_w - bx;
            let ch = pill_h - by;
            let (ax, ay) = anchor_pos(cw, ch);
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
                    .w(px(cw))
                    .h(px(ch))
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
            let ew = dock::EXPANDED_W * ui_scale - bx;
            let eh = dock::EXPANDED_H * ui_scale - by;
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

        let shell = self
            .apply_dock_corners(
                div()
                    .absolute()
                    .left(px(sub.x))
                    .top(px(sub.y))
                    .w(px(sub.w))
                    .h(px(sub.h))
                    .overflow_hidden()
                    .border_color(t.island_border),
                sub.radius,
            )
            .map(|d| match edge {
                DockEdge::Top => d.border_l_1().border_r_1().border_b_1(),
                DockEdge::Bottom => d.border_l_1().border_r_1().border_t_1(),
                DockEdge::Left => d.border_t_1().border_r_1().border_b_1(),
                DockEdge::Right => d.border_t_1().border_l_1().border_b_1(),
                DockEdge::Free => d.border_1(),
            })
            .child(content);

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
                .gap(s(3.5))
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
        .gap(s(8.0))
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
