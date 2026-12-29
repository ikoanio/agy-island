# Antigravity 灵动岛用量监控（`agy-island`）

基于 **GPUI Kit (`gpui-kit 0.13.0`)** 原生 GPU 渲染的桌面灵动岛与系统托盘工具，无 WebView2、无黑窗闪烁，实时并行监控本机 **Windows CLI** 与 **WSL CLI** 两个 Google Antigravity 账号的 5 小时及周限额。

## 产物路径

```text
.\target\release\agy-island.exe
```

## 核心特性

- **原生 GPUI Kit 渲染 + Win32 精确圆角裁剪**：`WS_POPUP` + `SetWindowRgn` 精确贴边圆角轮廓，在 Windows 11 下零白底、零隐形边框偏移、无多余透明点击遮挡。
- **四边磁性吸附与向内展开**：
  - 默认贴合**屏幕顶部居中**（经典灵动岛形态）；
  - 按住胶囊或展开态顶栏拖动靠近屏幕边缘（顶 / 右 / 左 / 底，30 px 逻辑阈值）自动吸附并记住位置，也可拖至任意位置自由悬浮；
  - 左右贴边自动切换为**竖向贴边胶囊**，底边自动贴合任务栏上方（`rcWork.bottom`），展开时始终向屏幕内侧生长不越界。
- **防误触交互**：悬停 `180 ms` 自动展开详情卡，移出 `450 ms` 自动收起；单击胶囊可立即展开/收起，点击图钉按钮锁定常开；全屏应用（视频/游戏/PPT）自动隐藏。
- **双账号并行官方采集**：后台线程池并行执行 `agy usage --json`（`CREATE_NO_WINDOW` + 独立 stdout/stderr 读取防死锁 + 硬超时回收），不读取/落盘任何 OAuth Token，执行后不残留 `agy server`。
- **自动代理透传**：按 `config.json` `proxy_url` → 进程环境变量 → `HKCU\Environment\HTTPS_PROXY` 顺序自动注入 Windows 与 WSL 环境。
- **系统托盘联动**：动态 32×32 状态色环图标（最低剩余 ≥20% 绿 / 10–20% 琥珀 / <10% 红 / 灰离线）+ 双账号 Tooltip（≤120 字符）；右键支持显示/隐藏、展开/收起、立即刷新、切换贴合位置、锁定位置、悬停展开、全屏自动隐藏、剩余/已用 % 切换、开机自启（`AgyIsland`）、打开配置文件与退出。

## 命令行参数

- 无参数启动：按 `config.json` 保存的贴靠位置以收缩胶囊启动并常驻托盘
- `--start-expanded`：启动时直接展开详情岛并固定
- `--dock top|right|left|bottom|free`：本次运行临时指定贴靠边缘（不覆盖已保存位置）
- `--hidden`：开机自启参数（静默启动至胶囊与托盘）

## 配置文件与缓存

- 配置文件：`%APPDATA%\agy-island\config.json`（首次启动自动创建，右键托盘「打开配置文件」编辑）
- 缓存快照：`%LOCALAPPDATA%\agy-island\cache\{agy_win,agy_wsl}.json`（24 小时内断网/超时自动降级展示并标注「缓存」）

```json
{
  "poll_interval_secs": 180,
  "proxy_url": null,
  "timeout_secs": 20,
  "win_agy_path": null,
  "wsl_agy_path": "agy",
  "wsl_distro": null,
  "win_label": "Windows CLI",
  "wsl_label": "WSL CLI",
  "usage_display": "remaining",
  "dock_edge": "top",
  "edge_ratio": 0.5,
  "locked": false,
  "hover_expand": true,
  "hide_on_fullscreen": true,
  "theme": "dark"
}
```

## 构建与测试

```powershell
cd agy-island
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```
