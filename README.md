# Antigravity 灵动岛用量监控（`agy-island`）

基于 **GPUI Kit (`gpui-kit 0.13.0`)** 原生 GPU 渲染的桌面灵动岛与系统托盘工具，无 WebView2、无黑窗闪烁，实时并行监控本机 **Windows CLI** 与 **WSL CLI** 两个 Google Antigravity 账号的 5 小时及周限额，并内置 12 周 Token 消耗热力图。

## 界面预览

### 额度监控（深色 / 浅色）
![深色展开态](./assets/preview-dark.png)
![浅色展开态](./assets/preview-light.png)

### 音乐歌词联动（深色展开态）
![音乐联动展开态](./assets/preview-music.png)

### 收起态胶囊一览（最新规范）
![收起态胶囊一览](./assets/preview-pills.png)

### aria2c 下载进度独立模式
![aria2c 下载进度独立模式](./assets/preview-downloads.png)

### 组件状态对照
![组件状态对照](./assets/components-states.png)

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
- **竖线刻度额度条 + 双层配额圆环**：`5h` 窗口 50 根细刻度（2%/根）、`周限` 25 根粗刻度（4%/根），内置节奏标记线与「消耗偏快」预警；胶囊及卡片头部均使用双层圆环同步呈现 5h / 周限额。
- **Token 消耗热力图**：增量扫描 Win / WSL 本地 `transcript.jsonl`（按文件 `(len, mtime)` 缓存、`step_index` 去重），展示 12 周 × 7 天热力网格、今日 / 近 7 天 / 累计三层计数，支持「汇总 / Win / WSL」与「有效 / 含缓存」口径切换及悬停明细 Tooltip。
- **防误触交互 & 144 Hz 弹簧动画**：悬停 `140 ms` 自动展开详情卡、移出 `320 ms` 自动收起，支持无极缩放（Ctrl+滚轮 / 双指 / 底栏滑杆 / 角落拖拽）与跨屏多 DPI 自动适配；全屏应用自动隐藏。
- **双账号并行官方采集**：后台线程池并行执行 `agy usage --json`（`CREATE_NO_WINDOW` + 独立 stdout/stderr 读取防死锁 + 硬超时回收），不读取/落盘任何 OAuth Token，执行后不残留 `agy server`。
- **自动代理透传**：按 `config.json` `proxy_url` → 进程环境变量 → `HKCU\Environment\HTTPS_PROXY` 顺序自动注入 Windows 与 WSL 环境。
- **音乐联动灵动岛（Windows SMTC + 逐字发光歌词）**：
  - 后台 WinRT MTA 线程直连系统媒体会话（Apple Music / 网易云 / QQ 音乐 / Spotify / 浏览器等），自动按封面主色提取克制配色（抑紫防刺眼）；
  - 优先拉取网易云 **`yrc` 真逐字时间轴**，无 `yrc` 时自动退回按字加权时间分布并本地缓存；
  - **纯字形发光（无底框）** + VSync `request_animation_frame()` 按需驱动 + 单调时钟平滑（仅真实 seek 或漂移 `>= 750ms` 时重锚定），暂停/切回用量页即降为 `0 Hz`；
  - 正圆专辑封面 + 外圈彗星进度环，**收起态胶囊预生成 `96 帧 × 64px` 抗锯齿圆形旋转图实现黑胶慢转**（`18s/圈`，暂停定格），纯净无渐变底、无播放/下一首按钮冗余；展开卡片保留完整上一首 / 播放暂停 / 下一首控制与可拖拽进度条。
- **aria2c 下载进度独立模式**：
  - 直连本地 `aria2c` JSON-RPC 2.0（`tellActive` / `tellWaiting` / `tellStopped`，绕过代理，离线静默退避），支持 `config.json` 配置 `aria2_rpc_url` / `aria2_rpc_secret` / `aria2_conf_path`，未填写时仅在内存只读探测 `~/.aria2/aria2.conf`；
  - 有任务自动切出独立胶囊，展示**进度条、百分比与实时速率**；任务完成后亮起翡翠绿**「下载完成」**并停留 `6s`（可配置）自动切回；启动时建立历史任务基线不误报旧任务。
- **自适应胶囊宽度与无缝圆角**：按实际内容动态计算横向胶囊宽度（常规额度约 `274px`），并对齐 Win32 `CreateRoundRectRgn` 与 GPUI 绘制边界，消除圆角双层弧线接缝。
- **系统托盘联动**：动态 32×32 状态色环图标（最低剩余 ≥20% 绿 / 10–20% 琥珀 / <10% 红 / 灰离线）+ 双账号 Tooltip（≤120 字符）；右键支持显示/隐藏、展开/收起、立即刷新、切换贴合位置、锁定位置、悬停展开、全屏自动隐藏、音乐灵动岛开关、下载进度灵动岛开关、剩余/已用 % 切换、开机自启（`AgyIsland`）、打开配置文件与退出。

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
  "music_enabled": true,
  "music_lyrics_enabled": true,
  "music_glow_enabled": true,
  "music_pause_hide_secs": 20,
  "aria2_enabled": true,
  "aria2_rpc_url": "http://127.0.0.1:6800/jsonrpc",
  "aria2_rpc_secret": null,
  "aria2_conf_path": null,
  "aria2_done_hide_secs": 6,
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
