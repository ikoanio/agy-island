use crate::{
    antigravity_cli::{self, IconTone},
    config::{AppConfig, DockEdge},
    quota::{ProviderQuota, UsageDisplay},
    startup,
};
use tray_icon::{
    menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu},
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};

pub enum TrayAction {
    ToggleVisible,
    ToggleExpand,
    RefreshNow,
    SetDock(DockEdge),
    ToggleLocked,
    ToggleHoverExpand,
    ToggleHideFullscreen,
    ToggleMusic,
    ToggleAria2,
    ToggleUsageDisplay,
    ResetScale,
    ToggleAutostart,
    OpenConfig,
    Quit,
}

pub struct AppTray {
    tray: TrayIcon,
    locked_item: CheckMenuItem,
    hover_item: CheckMenuItem,
    fullscreen_item: CheckMenuItem,
    music_item: CheckMenuItem,
    aria2_item: CheckMenuItem,
    display_item: MenuItem,
    scale_item: MenuItem,
    autostart_item: CheckMenuItem,
    last_tone: IconTone,
}

impl AppTray {
    pub fn build(cfg: &AppConfig) -> Result<Self, String> {
        let toggle_vis = MenuItem::with_id("toggle-vis", "显示 / 隐藏灵动岛", true, None);
        let toggle_exp = MenuItem::with_id("toggle-exp", "展开 / 收起详情", true, None);
        let refresh = MenuItem::with_id("refresh", "立即刷新", true, None);

        let dock_top = MenuItem::with_id("dock-top", "顶部居中（灵动岛）", true, None);
        let dock_right = MenuItem::with_id("dock-right", "右侧贴边", true, None);
        let dock_left = MenuItem::with_id("dock-left", "左侧贴边", true, None);
        let dock_bottom = MenuItem::with_id("dock-bottom", "底部（任务栏上方）", true, None);
        let dock_menu = Submenu::with_items(
            "贴合位置",
            true,
            &[&dock_top, &dock_right, &dock_left, &dock_bottom],
        )
        .map_err(|e| format!("创建贴边子菜单失败：{e}"))?;

        let locked_item = CheckMenuItem::with_id("locked", "锁定位置", true, cfg.locked, None);
        let hover_item =
            CheckMenuItem::with_id("hover", "悬停自动展开", true, cfg.hover_expand, None);
        let fullscreen_item = CheckMenuItem::with_id(
            "fullscreen",
            "全屏时自动隐藏",
            true,
            cfg.hide_on_fullscreen,
            None,
        );
        let music_item = CheckMenuItem::with_id(
            "music",
            "音乐灵动岛（播放时显示）",
            true,
            cfg.music_enabled,
            None,
        );
        let aria2_item = CheckMenuItem::with_id(
            "aria2",
            "下载进度灵动岛（aria2c）",
            true,
            cfg.aria2_enabled,
            None,
        );
        let display_item = MenuItem::with_id(
            "display",
            display_label(cfg.usage_display),
            true,
            None,
        );
        let scale_item = MenuItem::with_id("reset-scale", scale_label(cfg.ui_scale), true, None);
        let autostart_item =
            CheckMenuItem::with_id("autostart", "开机自启", true, startup::enabled(), None);
        let open_cfg = MenuItem::with_id("open-cfg", "打开配置文件", true, None);
        let quit = MenuItem::with_id("quit", "退出", true, None);

        let menu = Menu::with_items(&[
            &toggle_vis,
            &toggle_exp,
            &refresh,
            &PredefinedMenuItem::separator(),
            &dock_menu,
            &locked_item,
            &hover_item,
            &fullscreen_item,
            &music_item,
            &aria2_item,
            &PredefinedMenuItem::separator(),
            &display_item,
            &scale_item,
            &autostart_item,
            &open_cfg,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .map_err(|e| format!("创建托盘菜单失败：{e}"))?;

        let rgba = antigravity_cli::render_tray_icon_rgba(IconTone::Offline);
        let icon = Icon::from_rgba(rgba, 32, 32).map_err(|e| format!("创建托盘图标失败：{e}"))?;

        let tray = TrayIconBuilder::new()
            .with_id("agy-island-tray")
            .with_icon(icon)
            .with_tooltip("Antigravity 剩余额度\nWin: 读取中…\nWSL: 读取中…")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .map_err(|e| format!("构建托盘图标失败：{e}"))?;

        Ok(Self {
            tray,
            locked_item,
            hover_item,
            fullscreen_item,
            music_item,
            aria2_item,
            display_item,
            scale_item,
            autostart_item,
            last_tone: IconTone::Offline,
        })
    }

    pub fn update_status(
        &mut self,
        win: Option<&ProviderQuota>,
        wsl: Option<&ProviderQuota>,
        cfg: &AppConfig,
    ) {
        let tip = antigravity_cli::format_tooltip(win, wsl, cfg.usage_display);
        let _ = self.tray.set_tooltip(Some(tip));

        let tone = antigravity_cli::compute_icon_tone(win, wsl);
        if tone != self.last_tone {
            let rgba = antigravity_cli::render_tray_icon_rgba(tone);
            if let Ok(icon) = Icon::from_rgba(rgba, 32, 32) {
                let _ = self.tray.set_icon(Some(icon));
                self.last_tone = tone;
            }
        }
        self.sync_checks(cfg);
    }

    pub fn sync_checks(&self, cfg: &AppConfig) {
        self.locked_item.set_checked(cfg.locked);
        self.hover_item.set_checked(cfg.hover_expand);
        self.fullscreen_item.set_checked(cfg.hide_on_fullscreen);
        self.music_item.set_checked(cfg.music_enabled);
        self.aria2_item.set_checked(cfg.aria2_enabled);
        self.display_item.set_text(display_label(cfg.usage_display));
        self.scale_item.set_text(scale_label(cfg.ui_scale));
        self.autostart_item.set_checked(startup::enabled());
    }

    pub fn poll_actions() -> Vec<TrayAction> {
        let mut actions = Vec::new();
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                actions.push(TrayAction::ToggleVisible);
            }
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            match event.id.0.as_str() {
                "toggle-vis" => actions.push(TrayAction::ToggleVisible),
                "toggle-exp" => actions.push(TrayAction::ToggleExpand),
                "refresh" => actions.push(TrayAction::RefreshNow),
                "dock-top" => actions.push(TrayAction::SetDock(DockEdge::Top)),
                "dock-right" => actions.push(TrayAction::SetDock(DockEdge::Right)),
                "dock-left" => actions.push(TrayAction::SetDock(DockEdge::Left)),
                "dock-bottom" => actions.push(TrayAction::SetDock(DockEdge::Bottom)),
                "locked" => actions.push(TrayAction::ToggleLocked),
                "hover" => actions.push(TrayAction::ToggleHoverExpand),
                "fullscreen" => actions.push(TrayAction::ToggleHideFullscreen),
                "music" => actions.push(TrayAction::ToggleMusic),
                "aria2" => actions.push(TrayAction::ToggleAria2),
                "display" => actions.push(TrayAction::ToggleUsageDisplay),
                "reset-scale" => actions.push(TrayAction::ResetScale),
                "autostart" => actions.push(TrayAction::ToggleAutostart),
                "open-cfg" => actions.push(TrayAction::OpenConfig),
                "quit" => actions.push(TrayAction::Quit),
                _ => {}
            }
        }
        actions
    }
}

fn display_label(mode: UsageDisplay) -> &'static str {
    match mode {
        UsageDisplay::Remaining => "切换为：已用 %",
        UsageDisplay::Used => "切换为：剩余 %",
    }
}

fn scale_label(ui_scale: f32) -> String {
    format!("窗口大小：{}%（重置 100%）", (ui_scale * 100.0).round() as i32)
}
