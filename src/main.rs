#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod antigravity_cli;
mod aria2;
mod config;
mod dock;
mod lyrics;
mod media;
mod quota;
mod startup;
mod tokens;
mod tray;
mod ui;

use config::DockEdge;
use gpui_kit::{
    px, size, App, AppContext as _, Bounds, Point, WindowBackgroundAppearance, WindowBounds,
    WindowKind, WindowOptions,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use ui::island::{IslandView, LaunchOptions};
use windows::{
    core::w,
    Win32::{
        Foundation::{GetLastError, ERROR_ALREADY_EXISTS},
        System::Threading::CreateMutexW,
    },
};

fn acquire_single_instance() -> bool {
    unsafe {
        match CreateMutexW(None, true, w!("Local\\AgyIsland")) {
            Ok(_h) => GetLastError() != ERROR_ALREADY_EXISTS,
            Err(_) => false,
        }
    }
}

fn parse_launch_options() -> LaunchOptions {
    let args: Vec<String> = std::env::args().collect();
    let start_expanded = args.iter().any(|a| a == "--start-expanded");
    let mut dock_override = None;
    let mut scale_override = None;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--dock" {
            if let Some(val) = args.get(i + 1) {
                dock_override = DockEdge::parse_cli(val);
                i += 1;
            }
        } else if args[i] == "--scale" {
            if let Some(val) = args.get(i + 1) {
                if let Ok(parsed) = val.parse::<f32>() {
                    if parsed.is_finite() {
                        scale_override =
                            Some(parsed.clamp(config::UI_SCALE_MIN, config::UI_SCALE_MAX));
                    }
                }
                i += 1;
            }
        }
        i += 1;
    }
    LaunchOptions {
        start_expanded,
        dock_override,
        scale_override,
    }
}

fn main() {
    if !acquire_single_instance() {
        return;
    }
    let _ = startup::refresh_enabled_path();
    let opts = parse_launch_options();
    let cfg = config::load();
    let initial_edge = opts.dock_override.unwrap_or(cfg.dock_edge);
    let initial_scale = opts
        .scale_override
        .unwrap_or(cfg.ui_scale)
        .clamp(config::UI_SCALE_MIN, config::UI_SCALE_MAX);
    let (init_w, init_h) = dock::window_logical_size(initial_edge, initial_scale);

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            let tray = tray::AppTray::build(&cfg).ok();

            let window_opts = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Point::new(px(0.0), px(0.0)),
                    size(px(init_w), px(init_h)),
                ))),
                titlebar: None,
                focus: false,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                inactive_frame_interval: None,
                low_power_frame_interval: None,
                thermal_frame_interval: None,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            };

            gpui_kit::open_window(window_opts, cx, move |window, cx| {
                let hwnd_raw = match HasWindowHandle::window_handle(window) {
                    Ok(handle) => match handle.as_raw() {
                        RawWindowHandle::Win32(w) => w.hwnd.get(),
                        _ => 0,
                    },
                    Err(_) => 0,
                };
                window.set_background_appearance(WindowBackgroundAppearance::Transparent);
                if hwnd_raw != 0 {
                    let hwnd = dock::make_hwnd(hwnd_raw);
                    dock::configure_island_hwnd(hwnd);
                }
                // Mount IslandView directly (never wrap in `Root`, which paints an opaque background).
                cx.new(|cx| IslandView::new(hwnd_raw, cfg.clone(), opts, tray, cx))
            })
            .detach();
        });
}
