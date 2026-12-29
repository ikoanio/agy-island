//! Edge-docking geometry (pure, unit-tested) and Win32 HWND helpers for the
//! transparent Dynamic Island window. All Win32 coordinates are physical pixels.

use crate::config::{DockEdge, UI_SCALE_MAX, UI_SCALE_MIN};
use std::mem::size_of;
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::{
        Dwm::{
            DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMWA_BORDER_COLOR,
            DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
        },
        Gdi::{
            CreateRoundRectRgn, GetMonitorInfoW, MonitorFromWindow, SetWindowRgn, MONITORINFO,
            MONITOR_DEFAULTTONEAREST,
        },
    },
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON},
        WindowsAndMessaging::{
            GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindow,
            GetWindowLongW, GetWindowRect, SetWindowLongW, SetWindowPos, ShowWindow,
            WindowFromPoint, GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GW_HWNDPREV, HWND_TOPMOST,
            SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SW_HIDE,
            SW_SHOWNOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
        },
    },
};

/// Logical content dimensions (excluding transparent shadow padding).
pub const PILL_H_W: f32 = 296.0;
pub const PILL_H_MUSIC_W: f32 = 328.0;
pub const PILL_H_DOWNLOAD_W: f32 = 316.0;
pub const PILL_H_H: f32 = 44.0;
pub const PILL_V_W: f32 = 88.0;
pub const PILL_V_H: f32 = 160.0;
pub const PILL_V_QUOTA_MUSIC_H: f32 = 188.0;
pub const PILL_V_MUSIC_H: f32 = 156.0;
pub const PILL_V_DOWNLOAD_H: f32 = 156.0;
pub const EXPANDED_W: f32 = 428.0;
pub const EXPANDED_H: f32 = 700.0;

/// Distance from screen edge to snap on drag release (px, logical).
pub const SNAP_THRESHOLD_LOGICAL: f32 = 30.0;
const FULLSCREEN_TOLERANCE: i32 = 2;
const MAX_Z_ORDER_STEPS: usize = 4_096;
const DWMWA_COLOR_NONE_VAL: u32 = 0xFFFF_FFFE;

/// Physical `CreateRoundRectRgn` parameters `(x1, y1, x2, y2, ellipse)` for
/// region deduplication.
pub type RgnParams = (i32, i32, i32, i32, i32);

/// Window-relative logical rectangle of the visible morphed Dynamic Island
/// inside the fixed-size `(EXPANDED_W, EXPANDED_H)` HWND.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub radius: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WinRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WinRect {
    pub fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    pub fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }

    pub fn center_x(self) -> i32 {
        self.left.saturating_add(self.width() / 2)
    }

    pub fn center_y(self) -> i32 {
        self.top.saturating_add(self.height() / 2)
    }

    pub fn covers(self, other: Self, tolerance: i32) -> bool {
        self.left <= other.left.saturating_add(tolerance)
            && self.top <= other.top.saturating_add(tolerance)
            && self.right >= other.right.saturating_sub(tolerance)
            && self.bottom >= other.bottom.saturating_sub(tolerance)
    }
}

impl From<RECT> for WinRect {
    fn from(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

fn sanitize_dpi(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.2 {
        scale
    } else {
        1.0
    }
}

pub fn sanitize_ui_scale(ui_scale: f32) -> f32 {
    if ui_scale.is_finite() {
        ui_scale.clamp(UI_SCALE_MIN, UI_SCALE_MAX)
    } else {
        1.0
    }
}

/// Maximum effective UI scale that keeps the expanded island inside the
/// monitor's logical work area (never exceeding `UI_SCALE_MAX`).
pub fn max_scale_for_work(work: WinRect, dpi_scale: f32) -> f32 {
    let s = sanitize_dpi(dpi_scale);
    let fit_w = (work.width().max(1) as f32 / s - 16.0) / EXPANDED_W;
    let fit_h = (work.height().max(1) as f32 / s - 12.0) / EXPANDED_H;
    fit_w.min(fit_h).clamp(UI_SCALE_MIN, UI_SCALE_MAX)
}

/// Pill logical `(width, height, corner_radius)` for a given dock edge and UI scale.
pub fn pill_logical_size(edge: DockEdge, ui_scale: f32) -> (f32, f32, f32) {
    let us = sanitize_ui_scale(ui_scale);
    if edge.is_vertical() {
        (PILL_V_W * us, PILL_V_H * us, 18.0 * us)
    } else {
        (PILL_H_W * us, PILL_H_H * us, 20.0 * us)
    }
}

/// Compute the anchored window-relative logical sub-rect using explicit
/// base (`ui_scale = 1.0`) pill dimensions so pill width/height can adapt
/// cleanly to active content (Quota vs Music vs Quota+Music).
#[allow(clippy::too_many_arguments)]
pub fn morph_subrect_with_pill(
    edge: DockEdge,
    pill_base_w: f32,
    pill_base_h: f32,
    pill_base_r: f32,
    p_w: f32,
    p_h: f32,
    ui_scale: f32,
    canvas_scale: f32,
) -> SubRect {
    let pw = p_w.clamp(0.0, 1.0);
    let ph = p_h.clamp(0.0, 1.0);
    let us = sanitize_ui_scale(ui_scale);
    let cs = sanitize_ui_scale(canvas_scale).max(us);
    let canvas_w = EXPANDED_W * cs;
    let canvas_h = EXPANDED_H * cs;
    let exp_w = EXPANDED_W * us;
    let exp_h = EXPANDED_H * us;
    let pill_w = pill_base_w.clamp(48.0, EXPANDED_W) * us;
    let pill_h = pill_base_h.clamp(28.0, EXPANDED_H) * us;
    let pill_r = pill_base_r.clamp(0.0, pill_base_w.min(pill_base_h) * 0.5) * us;
    let w = pill_w + (exp_w - pill_w) * pw;
    let h = pill_h + (exp_h - pill_h) * ph;
    let radius = pill_r + (20.0 * us - pill_r) * pw.max(ph);

    let (x, y) = match edge {
        DockEdge::Top | DockEdge::Free => ((canvas_w - w) * 0.5, 0.0),
        DockEdge::Bottom => ((canvas_w - w) * 0.5, canvas_h - h),
        DockEdge::Left => (0.0, (canvas_h - h) * 0.5),
        DockEdge::Right => (canvas_w - w, (canvas_h - h) * 0.5),
    };

    SubRect { x, y, w, h, radius }
}

/// Compute the anchored window-relative logical sub-rect for the current
/// horizontal (`p_w`) and vertical (`p_h`) morph progress in `[0.0, 1.0]`.
/// `canvas_scale` may exceed `ui_scale` temporarily during live stepless resize
/// so the HWND size stays constant until the gesture finishes.
#[cfg(test)]
pub fn morph_subrect(
    edge: DockEdge,
    p_w: f32,
    p_h: f32,
    ui_scale: f32,
    canvas_scale: f32,
) -> SubRect {
    let (pill_w, pill_h, pill_r) = pill_logical_size(edge, 1.0);
    morph_subrect_with_pill(edge, pill_w, pill_h, pill_r, p_w, p_h, ui_scale, canvas_scale)
}

/// Fixed logical window size `(EXPANDED_W * canvas_scale, EXPANDED_H * canvas_scale)`.
/// Keeping the HWND at a constant size avoids `WM_SIZE` and DirectComposition
/// `DXGI_SCALING_STRETCH` artifacts during expand/collapse morphing.
pub fn window_logical_size(_edge: DockEdge, canvas_scale: f32) -> (f32, f32) {
    let cs = sanitize_ui_scale(canvas_scale);
    (EXPANDED_W * cs, EXPANDED_H * cs)
}

/// Convert a window-relative logical `SubRect` into physical screen coordinates.
pub fn visible_screen_rect(hwnd_rect: WinRect, sub: SubRect, scale: f32) -> WinRect {
    let s = sanitize_dpi(scale);
    let left = hwnd_rect.left + (sub.x * s).round() as i32;
    let top = hwnd_rect.top + (sub.y * s).round() as i32;
    let right = hwnd_rect.left + ((sub.x + sub.w) * s).round() as i32;
    let bottom = hwnd_rect.top + ((sub.y + sub.h) * s).round() as i32;
    WinRect {
        left,
        top,
        right,
        bottom,
    }
}

/// Compute anchored physical window rectangle for the fixed-size HWND.
pub fn compute_window_rect(
    monitor: WinRect,
    work: WinRect,
    edge: DockEdge,
    ratio: f32,
    free_pos: Option<(i32, i32)>,
    canvas_scale: f32,
    dpi_scale: f32,
) -> WinRect {
    let s = sanitize_dpi(dpi_scale);
    let (lw, lh) = window_logical_size(edge, canvas_scale);
    let w = (lw * s).round() as i32;
    let h = (lh * s).round() as i32;
    let r = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.5
    };

    let (left, top) = match edge {
        DockEdge::Top => {
            let avail_x = (work.width() - w).max(0);
            let x = work.left + (avail_x as f32 * r).round() as i32;
            (x, monitor.top)
        }
        DockEdge::Bottom => {
            let avail_x = (work.width() - w).max(0);
            let x = work.left + (avail_x as f32 * r).round() as i32;
            (x, (work.bottom - h).max(monitor.top))
        }
        DockEdge::Left => {
            let avail_y = (work.height() - h).max(0);
            let y = work.top + (avail_y as f32 * r).round() as i32;
            (monitor.left, y)
        }
        DockEdge::Right => {
            let avail_y = (work.height() - h).max(0);
            let y = work.top + (avail_y as f32 * r).round() as i32;
            ((monitor.right - w).max(monitor.left), y)
        }
        DockEdge::Free => {
            let (fx, fy) = free_pos.unwrap_or((
                work.left + (work.width() - w) / 2,
                work.top + (work.height() - h) / 2,
            ));
            let x = fx.clamp(work.left, (work.right - w).max(work.left));
            let y = fy.clamp(work.top, (work.bottom - h).max(work.top));
            (x, y)
        }
    };

    WinRect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// Compute the physical HWND rectangle for a live-resize canvas of `canvas_scale`
/// while keeping the visible island (`vis_start`) anchored in place (`±1px`).
pub fn live_resize_window_rect(
    vis_start: WinRect,
    monitor: WinRect,
    work: WinRect,
    edge: DockEdge,
    canvas_scale: f32,
    dpi_scale: f32,
) -> WinRect {
    let s = sanitize_dpi(dpi_scale);
    let (lw, lh) = window_logical_size(edge, canvas_scale);
    let w = (lw * s).round() as i32;
    let h = (lh * s).round() as i32;
    let (left, top) = match edge {
        DockEdge::Top => (vis_start.center_x() - w / 2, monitor.top),
        DockEdge::Bottom => (vis_start.center_x() - w / 2, work.bottom - h),
        DockEdge::Left => (monitor.left, vis_start.center_y() - h / 2),
        DockEdge::Right => (monitor.right - w, vis_start.center_y() - h / 2),
        DockEdge::Free => (vis_start.center_x() - w / 2, vis_start.top),
    };
    WinRect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// Project a physical corner-drag delta onto the anchored island diagonal so
/// dragging the resize grip scales smoothly 1:1 with cursor movement.
pub fn compute_corner_drag_scale(
    start_scale: f32,
    dx_phys: f32,
    dy_phys: f32,
    edge: DockEdge,
    dpi_scale: f32,
    min_scale: f32,
    max_scale: f32,
) -> f32 {
    let dpi = sanitize_dpi(dpi_scale);
    let (x_mult, y_mult) = match edge {
        DockEdge::Top | DockEdge::Free => (2.0_f32, 1.0_f32),
        DockEdge::Left => (1.0_f32, 2.0_f32),
        DockEdge::Right => (-1.0_f32, 2.0_f32),
        DockEdge::Bottom => (-2.0_f32, -1.0_f32),
    };
    let w = EXPANDED_W * dpi;
    let h = EXPANDED_H * dpi;
    let denom = w * w + h * h;
    let delta_s = if denom > 0.0 {
        (w * x_mult * dx_phys + h * y_mult * dy_phys) / denom
    } else {
        0.0
    };
    let hi = max_scale.max(min_scale);
    (start_scale + delta_s).clamp(min_scale, hi)
}

/// Detect magnetic edge snap after the user finishes dragging the visible
/// island (`vis_win` in physical screen coordinates).
/// Returns `(dock_edge, edge_ratio, free_pos)` where `free_pos` is the desired
/// fixed-size HWND top-left.
pub fn detect_snap(
    vis_win: WinRect,
    monitor: WinRect,
    work: WinRect,
    ui_scale: f32,
    dpi_scale: f32,
) -> (DockEdge, f32, Option<(i32, i32)>) {
    let s = sanitize_dpi(dpi_scale);
    let us = sanitize_ui_scale(ui_scale);
    let threshold = (SNAP_THRESHOLD_LOGICAL * s.max(0.5)).round() as i32;
    let d_top = (vis_win.top - monitor.top).abs();
    let d_bottom = (work.bottom - vis_win.bottom).abs();
    let d_left = (vis_win.left - monitor.left).abs();
    let d_right = (monitor.right - vis_win.right).abs();

    let candidates = [
        (d_top, DockEdge::Top),
        (d_right, DockEdge::Right),
        (d_left, DockEdge::Left),
        (d_bottom, DockEdge::Bottom),
    ];
    let (best_dist, best_edge) = candidates
        .into_iter()
        .min_by_key(|(d, _)| *d)
        .unwrap_or((i32::MAX, DockEdge::Top));

    let full_w = (EXPANDED_W * us * s).round() as i32;
    let full_h = (EXPANDED_H * us * s).round() as i32;

    if best_dist <= threshold {
        let ratio = match best_edge {
            DockEdge::Top | DockEdge::Bottom => {
                let avail = (work.width() - full_w).max(1) as f32;
                ((vis_win.center_x() - work.left - full_w / 2) as f32 / avail).clamp(0.0, 1.0)
            }
            DockEdge::Left | DockEdge::Right => {
                let avail = (work.height() - full_h).max(1) as f32;
                ((vis_win.center_y() - work.top - full_h / 2) as f32 / avail).clamp(0.0, 1.0)
            }
            DockEdge::Free => 0.5,
        };
        (best_edge, ratio, None)
    } else {
        let hwnd_left = vis_win.center_x() - full_w / 2;
        let hwnd_top = vis_win.top;
        (DockEdge::Free, 0.5, Some((hwnd_left, hwnd_top)))
    }
}

pub fn make_hwnd(raw: isize) -> HWND {
    HWND(raw as *mut core::ffi::c_void)
}

/// Remove Win11 invisible resize borders (0x0 style acts like WS_OVERLAPPED),
/// system border color, corner rounding, and non-client shadow frame so only our
/// GPU-drawn anti-aliased rounded island silhouette appears.
pub fn configure_island_hwnd(hwnd: HWND) {
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let visible_bit = style & WS_VISIBLE.0;
        let desired_style = WS_POPUP.0 | visible_bit;
        if desired_style != style {
            let _ = SetWindowLongW(hwnd, GWL_STYLE, desired_style as i32);
        }

        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let desired_ex = ex | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0;
        if desired_ex != ex {
            let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, desired_ex as i32);
        }

        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );

        let no_border = DWMWA_COLOR_NONE_VAL;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &no_border as *const _ as *const _,
            size_of::<u32>() as u32,
        );

        let no_round = DWMWCP_DONOTROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &no_round as *const _ as *const _,
            size_of::<u32>() as u32,
        );

        let no_nc = DWMNCRP_DISABLED.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            &no_nc as *const _ as *const _,
            size_of::<u32>() as u32,
        );
    }
    clear_win32_accent_backdrop(hwnd);
}

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut core::ffi::c_void,
    cb_data: usize,
}

/// Clear the legacy `SetWindowCompositionAttribute(ACCENT_ENABLE_TRANSPARENTGRADIENT)`
/// backdrop that `gpui-pre-windows` applies for `WindowBackgroundAppearance::Transparent`,
/// which paints a solid light/white slab under DirectComposition on Windows 11.
/// Keeping GPUI's internal appearance as `Transparent` ensures D3D11 still clears to
/// `[0.0; 4]` premultiplied alpha while removing the opaque Win32 accent slab.
fn clear_win32_accent_backdrop(hwnd: HWND) {
    use windows::{
        core::PCSTR,
        Win32::{
            Foundation::BOOL,
            System::LibraryLoader::{GetModuleHandleA, GetProcAddress},
        },
    };

    unsafe {
        type SetWindowCompositionAttributeFn =
            unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> BOOL;
        let Ok(user32) = GetModuleHandleA(PCSTR::from_raw(c"user32.dll".as_ptr().cast())) else {
            return;
        };
        let Some(proc) = GetProcAddress(
            user32,
            PCSTR::from_raw(c"SetWindowCompositionAttribute".as_ptr().cast()),
        ) else {
            return;
        };
        let set_attr: SetWindowCompositionAttributeFn = std::mem::transmute(proc);
        let mut accent = AccentPolicy {
            accent_state: 0, // ACCENT_DISABLED
            accent_flags: 0,
            gradient_color: 0,
            animation_id: 0,
        };
        let mut data = WindowCompositionAttribData {
            attrib: 0x13, // WCA_ACCENT_POLICY
            pv_data: (&mut accent as *mut AccentPolicy).cast(),
            cb_data: size_of::<AccentPolicy>(),
        };
        let _ = set_attr(hwnd, &mut data);
    }
}

pub fn scale_factor_for(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

pub fn monitor_bounds(hwnd: HWND) -> Option<(WinRect, WinRect)> {
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.is_invalid() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        Some((info.rcMonitor.into(), info.rcWork.into()))
    }
}

pub fn window_rect(hwnd: HWND) -> Option<WinRect> {
    unsafe {
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        Some(r.into())
    }
}

/// Compute physical `CreateRoundRectRgn` parameters for a window-relative
/// logical `SubRect`, pushing the docked side outward by `rad` so the HWND
/// edge clips off rounding on the docked edge while keeping outer corners round.
pub fn compute_rgn_params(sub: SubRect, edge: DockEdge, scale: f32) -> RgnParams {
    let s = if scale.is_finite() && scale > 0.2 {
        scale
    } else {
        1.0
    };
    let l = (sub.x * s).round() as i32;
    let t = (sub.y * s).round() as i32;
    let r_px = ((sub.x + sub.w) * s).round() as i32;
    let b_px = ((sub.y + sub.h) * s).round() as i32;
    let rad = (sub.radius * s).round() as i32;
    let ellipse = rad * 2;
    // GDI CreateRoundRectRgn uses exclusive right/bottom coordinates [x1, x2) x [y1, y2),
    // so (l, t, r_px, b_px) matches subrect pixels without a 1px overhang arc seam.
    match edge {
        DockEdge::Top => (l, t - rad, r_px, b_px, ellipse),
        DockEdge::Bottom => (l, t, r_px, b_px + rad, ellipse),
        DockEdge::Left => (l - rad, t, r_px, b_px, ellipse),
        DockEdge::Right => (l, t, r_px + rad, b_px, ellipse),
        DockEdge::Free => (l, t, r_px, b_px, ellipse),
    }
}

pub fn apply_rgn_params(hwnd: HWND, (x1, y1, x2, y2, ellipse): RgnParams, redraw: bool) {
    unsafe {
        let rgn = CreateRoundRectRgn(x1, y1, x2, y2, ellipse, ellipse);
        if !rgn.is_invalid() {
            // SetWindowRgn takes ownership of the region handle on success.
            let _ = SetWindowRgn(hwnd, rgn, redraw);
        }
    }
}

/// True when the physical cursor is currently directly over `hwnd` (not
/// occluded by another window and inside its active `SetWindowRgn`).
pub fn is_cursor_hitting_hwnd(hwnd: HWND) -> bool {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return false;
        }
        let hit = WindowFromPoint(pt);
        if hit.is_invalid() {
            return false;
        }
        hit == hwnd || GetAncestor(hit, GA_ROOT) == hwnd
    }
}

/// Check whether the physical mouse cursor is currently inside the visible
/// morphed island sub-rect (plus `pad_logical` tolerance).
pub fn is_cursor_inside_subrect(hwnd: HWND, sub: SubRect, scale: f32, pad_logical: f32) -> bool {
    let (Some((cx, cy)), Some(hwnd_rect)) = (cursor_pos(), window_rect(hwnd)) else {
        return false;
    };
    let vis = visible_screen_rect(hwnd_rect, sub, scale);
    let pad = (pad_logical * scale.max(0.5)).round() as i32;
    cx >= vis.left - pad && cx <= vis.right + pad && cy >= vis.top - pad && cy <= vis.bottom + pad
}

pub fn apply_rect(hwnd: HWND, rect: WinRect) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            rect.left,
            rect.top,
            rect.width().max(1),
            rect.height().max(1),
            SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

pub fn move_only(hwnd: HWND, x: i32, y: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

pub fn set_visible(hwnd: HWND, visible: bool) {
    unsafe {
        let _ = ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
    }
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    unsafe {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt).ok()?;
        Some((pt.x, pt.y))
    }
}

pub fn left_button_down() -> bool {
    unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) < 0 }
}

fn class_name(hwnd: HWND) -> Option<String> {
    let mut buf = [0_u16; 96];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    (len > 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

fn window_is_above(upper: HWND, lower: HWND) -> bool {
    let mut cur = unsafe { GetWindow(lower, GW_HWNDPREV) }.unwrap_or(HWND::default());
    for _ in 0..MAX_Z_ORDER_STEPS {
        if cur.is_invalid() {
            return false;
        }
        if cur == upper {
            return true;
        }
        cur = unsafe { GetWindow(cur, GW_HWNDPREV) }.unwrap_or(HWND::default());
    }
    false
}

pub fn is_foreground_fullscreen(own_hwnd: HWND) -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() || fg == own_hwnd {
        return false;
    }
    if let Some(cls) = class_name(fg) {
        if matches!(
            cls.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) {
            return false;
        }
    }
    let (Some(fg_rect), Some((monitor, _))) = (window_rect(fg), monitor_bounds(fg)) else {
        return false;
    };
    let (Some((own_mon, _)),) = (monitor_bounds(own_hwnd),) else {
        return false;
    };
    if monitor != own_mon {
        return false;
    }
    if !fg_rect.covers(monitor, FULLSCREEN_TOLERANCE) {
        return false;
    }
    // Verify it is actually above the taskbar (maximized windows stay behind Shell_TrayWnd).
    let taskbar = unsafe {
        windows::Win32::UI::WindowsAndMessaging::FindWindowW(
            windows::core::w!("Shell_TrayWnd"),
            windows::core::PCWSTR::null(),
        )
        .ok()
    };
    match taskbar {
        Some(tb) if !tb.is_invalid() => window_is_above(fg, tb),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> WinRect {
        WinRect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn top_dock_anchors_top_and_stays_inside_monitor() {
        let mon = rect(0, 0, 1920, 1080);
        let work = rect(0, 0, 1920, 1032);
        let win = compute_window_rect(mon, work, DockEdge::Top, 0.5, None, 1.0, 1.0);
        let pill_vis =
            visible_screen_rect(win, morph_subrect(DockEdge::Top, 0.0, 0.0, 1.0, 1.0), 1.0);
        let exp_vis =
            visible_screen_rect(win, morph_subrect(DockEdge::Top, 1.0, 1.0, 1.0, 1.0), 1.0);
        assert_eq!(pill_vis.top, 0);
        assert_eq!(exp_vis.top, 0);
        assert!((pill_vis.center_x() - exp_vis.center_x()).abs() <= 1);
        assert!(exp_vis.right <= mon.right && exp_vis.bottom <= work.bottom);
    }

    #[test]
    fn right_and_left_dock_grow_inward_without_overflow() {
        let mon = rect(0, 0, 1920, 1080);
        let work = rect(0, 0, 1920, 1032);
        let r_scale = max_scale_for_work(work, 1.5).min(1.0);
        let r_win = compute_window_rect(mon, work, DockEdge::Right, 0.4, None, r_scale, 1.5);
        let r_pill = visible_screen_rect(
            r_win,
            morph_subrect(DockEdge::Right, 0.0, 0.0, r_scale, r_scale),
            1.5,
        );
        let r_exp = visible_screen_rect(
            r_win,
            morph_subrect(DockEdge::Right, 1.0, 1.0, r_scale, r_scale),
            1.5,
        );
        assert_eq!(r_pill.right, mon.right);
        assert_eq!(r_exp.right, mon.right);
        assert!(r_exp.left >= work.left && r_exp.top >= work.top && r_exp.bottom <= work.bottom);

        let l_win = compute_window_rect(mon, work, DockEdge::Left, 0.5, None, 1.0, 1.0);
        let l_pill =
            visible_screen_rect(l_win, morph_subrect(DockEdge::Left, 0.0, 0.0, 1.0, 1.0), 1.0);
        let l_exp =
            visible_screen_rect(l_win, morph_subrect(DockEdge::Left, 1.0, 1.0, 1.0, 1.0), 1.0);
        assert_eq!(l_pill.left, mon.left);
        assert_eq!(l_exp.left, mon.left);
        assert!(l_exp.right <= work.right);
    }

    #[test]
    fn bottom_dock_stays_above_taskbar() {
        let mon = rect(0, 0, 1920, 1080);
        let work = rect(0, 0, 1920, 1032);
        let b_win = compute_window_rect(mon, work, DockEdge::Bottom, 0.5, None, 1.0, 1.0);
        let b_pill =
            visible_screen_rect(b_win, morph_subrect(DockEdge::Bottom, 0.0, 0.0, 1.0, 1.0), 1.0);
        let b_exp =
            visible_screen_rect(b_win, morph_subrect(DockEdge::Bottom, 1.0, 1.0, 1.0, 1.0), 1.0);
        assert_eq!(b_pill.bottom, work.bottom);
        assert_eq!(b_exp.bottom, work.bottom);
        assert!(b_exp.top >= mon.top);
    }

    #[test]
    fn morph_subrect_anchors_and_bounds_for_all_edges() {
        for edge in [
            DockEdge::Top,
            DockEdge::Bottom,
            DockEdge::Left,
            DockEdge::Right,
            DockEdge::Free,
        ] {
            let (pw, ph, pr) = pill_logical_size(edge, 1.0);
            let s0 = morph_subrect(edge, 0.0, 0.0, 1.0, 1.0);
            assert!((s0.w - pw).abs() < 1e-4 && (s0.h - ph).abs() < 1e-4);
            assert!((s0.radius - pr).abs() < 1e-4);

            let sm = morph_subrect(edge, 0.5, 0.5, 1.0, 1.0);
            assert!(sm.x >= -1e-4 && sm.y >= -1e-4);
            assert!(sm.x + sm.w <= EXPANDED_W + 1e-4 && sm.y + sm.h <= EXPANDED_H + 1e-4);

            let s1 = morph_subrect(edge, 1.0, 1.0, 1.0, 1.0);
            assert!(s1.x.abs() < 1e-4 && s1.y.abs() < 1e-4);
            assert!((s1.w - EXPANDED_W).abs() < 1e-4 && (s1.h - EXPANDED_H).abs() < 1e-4);
            assert!((s1.radius - 20.0).abs() < 1e-4);

            match edge {
                DockEdge::Top | DockEdge::Free => {
                    assert!(s0.y.abs() < 1e-4 && sm.y.abs() < 1e-4);
                }
                DockEdge::Bottom => {
                    assert!((s0.y + s0.h - EXPANDED_H).abs() < 1e-4);
                    assert!((sm.y + sm.h - EXPANDED_H).abs() < 1e-4);
                }
                DockEdge::Left => {
                    assert!(s0.x.abs() < 1e-4 && sm.x.abs() < 1e-4);
                }
                DockEdge::Right => {
                    assert!((s0.x + s0.w - EXPANDED_W).abs() < 1e-4);
                    assert!((sm.x + sm.w - EXPANDED_W).abs() < 1e-4);
                }
            }
        }
    }

    #[test]
    fn compute_rgn_params_clips_docked_edges_flush() {
        let scale = 2.0;
        let full_w = (EXPANDED_W * scale).round() as i32;
        let full_h = (EXPANDED_H * scale).round() as i32;

        let (_, y1_top, _, _, e_top) = compute_rgn_params(
            morph_subrect(DockEdge::Top, 0.0, 0.0, 1.0, 1.0),
            DockEdge::Top,
            scale,
        );
        assert!(y1_top < 0 && e_top > 0);

        let (_, _, _, y2_bot, _) = compute_rgn_params(
            morph_subrect(DockEdge::Bottom, 0.0, 0.0, 1.0, 1.0),
            DockEdge::Bottom,
            scale,
        );
        assert!(y2_bot > full_h);

        let (x1_left, _, _, _, _) = compute_rgn_params(
            morph_subrect(DockEdge::Left, 0.0, 0.0, 1.0, 1.0),
            DockEdge::Left,
            scale,
        );
        assert!(x1_left < 0);

        let (_, _, x2_right, _, _) = compute_rgn_params(
            morph_subrect(DockEdge::Right, 0.0, 0.0, 1.0, 1.0),
            DockEdge::Right,
            scale,
        );
        assert!(x2_right > full_w);

        let (x1_f, y1_f, x2_f, y2_f, _) = compute_rgn_params(
            morph_subrect(DockEdge::Free, 0.0, 0.0, 1.0, 1.0),
            DockEdge::Free,
            scale,
        );
        assert!(x1_f >= 0 && y1_f >= 0 && x2_f <= full_w + 1 && y2_f <= full_h + 1);
    }

    #[test]
    fn detect_snap_round_trip_preserves_visible_pill_center() {
        let mon = rect(0, 0, 1920, 1080);
        let work = rect(0, 0, 1920, 1032);
        let scale = 1.0;

        for ui_scale in [0.75_f32, 1.0, 1.15] {
            let (pw, ph, _) = pill_logical_size(DockEdge::Top, ui_scale);
            let near_top = rect(800, 10, 800 + pw.round() as i32, 10 + ph.round() as i32);
            let (edge, ratio, free) = detect_snap(near_top, mon, work, ui_scale, scale);
            assert_eq!(edge, DockEdge::Top);
            assert!(free.is_none());
            let snapped_hwnd = compute_window_rect(mon, work, edge, ratio, free, ui_scale, scale);
            let snapped_vis = visible_screen_rect(
                snapped_hwnd,
                morph_subrect(edge, 0.0, 0.0, ui_scale, ui_scale),
                scale,
            );
            assert!((snapped_vis.center_x() - near_top.center_x()).abs() <= 1);

            let (vw, vh, _) = pill_logical_size(DockEdge::Right, ui_scale);
            let near_right = rect(
                1920 - vw.round() as i32 - 5,
                400,
                1920 - 5,
                400 + vh.round() as i32,
            );
            let (edge_r, ratio_r, free_r) = detect_snap(near_right, mon, work, ui_scale, scale);
            assert_eq!(edge_r, DockEdge::Right);
            let snapped_r =
                compute_window_rect(mon, work, edge_r, ratio_r, free_r, ui_scale, scale);
            let vis_r = visible_screen_rect(
                snapped_r,
                morph_subrect(edge_r, 0.0, 0.0, ui_scale, ui_scale),
                scale,
            );
            assert!((vis_r.center_y() - near_right.center_y()).abs() <= 1);

            let middle = rect(700, 200, 700 + pw.round() as i32, 200 + ph.round() as i32);
            let (edge_f, ratio_f, free_f) = detect_snap(middle, mon, work, ui_scale, scale);
            assert_eq!(edge_f, DockEdge::Free);
            let snapped_f =
                compute_window_rect(mon, work, edge_f, ratio_f, free_f, ui_scale, scale);
            let vis_f = visible_screen_rect(
                snapped_f,
                morph_subrect(edge_f, 0.0, 0.0, ui_scale, ui_scale),
                scale,
            );
            assert!((vis_f.center_x() - middle.center_x()).abs() <= 1);
            assert!((vis_f.top - middle.top).abs() <= 1);
        }
    }

    #[test]
    fn max_scale_for_work_respects_display_height() {
        let work_200 = rect(96, 0, 2560, 1600);
        let max_200 = max_scale_for_work(work_200, 2.0);
        assert!((max_200 - 1.1257).abs() < 0.01);

        let work_1080 = rect(0, 0, 1920, 1032);
        let max_1080 = max_scale_for_work(work_1080, 1.0);
        assert!((max_1080 - (1032.0 - 12.0) / EXPANDED_H).abs() < 0.01);
    }

    #[test]
    fn live_resize_window_rect_preserves_visible_anchor_across_edges() {
        let mon = rect(0, 0, 2560, 1600);
        let work = rect(96, 0, 2560, 1600);
        let dpi = 2.0;
        let canvas_s = 1.12;

        for edge in [
            DockEdge::Top,
            DockEdge::Bottom,
            DockEdge::Left,
            DockEdge::Right,
            DockEdge::Free,
        ] {
            for ui_s in [0.75_f32, 1.0, 1.10] {
                let rest_hwnd = compute_window_rect(
                    mon,
                    work,
                    edge,
                    0.45,
                    Some((700, 120)),
                    ui_s,
                    dpi,
                );
                let vis_start = visible_screen_rect(
                    rest_hwnd,
                    morph_subrect(edge, 1.0, 1.0, ui_s, ui_s),
                    dpi,
                );
                let live_hwnd =
                    live_resize_window_rect(vis_start, mon, work, edge, canvas_s, dpi);
                let vis_live = visible_screen_rect(
                    live_hwnd,
                    morph_subrect(edge, 1.0, 1.0, ui_s, canvas_s),
                    dpi,
                );
                assert!((vis_live.left - vis_start.left).abs() <= 1);
                assert!((vis_live.top - vis_start.top).abs() <= 1);
                assert!((vis_live.right - vis_start.right).abs() <= 1);
                assert!((vis_live.bottom - vis_start.bottom).abs() <= 1);
            }
        }
    }

    #[test]
    fn corner_drag_scale_tracks_diagonal_and_clamps() {
        let dpi = 2.0;
        let w = EXPANDED_W * dpi;
        let h = EXPANDED_H * dpi;
        let ds = 0.12_f32;

        // Top / Free: bottom-right moves (+ds * w/2, +ds * h)
        for edge in [DockEdge::Top, DockEdge::Free] {
            let s = compute_corner_drag_scale(1.0, ds * w * 0.5, ds * h, edge, dpi, 0.65, 1.20);
            assert!((s - (1.0 + ds)).abs() < 1e-4);
        }
        // Left: bottom-right moves (+ds * w, +ds * h/2)
        let s_left =
            compute_corner_drag_scale(1.0, ds * w, ds * h * 0.5, DockEdge::Left, dpi, 0.65, 1.20);
        assert!((s_left - (1.0 + ds)).abs() < 1e-4);
        // Right: bottom-left moves (-ds * w, +ds * h/2)
        let s_right = compute_corner_drag_scale(
            1.0,
            -ds * w,
            ds * h * 0.5,
            DockEdge::Right,
            dpi,
            0.65,
            1.20,
        );
        assert!((s_right - (1.0 + ds)).abs() < 1e-4);
        // Bottom: top-left moves (-ds * w/2, -ds * h)
        let s_bot = compute_corner_drag_scale(
            1.0,
            -ds * w * 0.5,
            -ds * h,
            DockEdge::Bottom,
            dpi,
            0.65,
            1.20,
        );
        assert!((s_bot - (1.0 + ds)).abs() < 1e-4);

        // Clamp bounds
        assert!(
            (compute_corner_drag_scale(1.0, -5000.0, -5000.0, DockEdge::Top, dpi, 0.65, 1.20)
                - 0.65)
                .abs()
                < 1e-6
        );
        assert!(
            (compute_corner_drag_scale(1.0, 5000.0, 5000.0, DockEdge::Top, dpi, 0.65, 1.20) - 1.20)
                .abs()
                < 1e-6
        );
    }
}
