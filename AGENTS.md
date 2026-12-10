# AGENTS.md — wslc-desktop

Windows 桌面 GUI（Rust + egui/eframe），管理 Microsoft WSL Containers（`wslc.exe`）；单 exe、零运行时依赖。

## 怎么跑

- 开发：`cargo run`　·　Release：`cargo build --release` → `target/release/wslc-desktop.exe`（本机 `CARGO_TARGET_DIR=Z:\rust_target`，实际输出在 `Z:\rust_target\release`）
- 门禁：`cargo test`（78 例）+ `cargo clippy --all-targets`（零警告）+ `cargo fmt --check`
- UI 改动必须看真实窗口验证；`--silent` 启动只驻留托盘（窗口隐藏）。
- **不要**用 `exe --version` 查版本：程序没有 CLI 版本参数，会启动 GUI 阻塞命令行；用 `git describe --tags`。
- 发布：推 `v*` 标签即触发 `.github/workflows/release.yml`（windows-latest）发布 exe 资产。

## 技术栈

Rust 2021 · eframe/egui 0.29（glow + persistence）· egui_plot · serde/serde_json · anyhow · chrono · tray-icon 0.24（Windows 托盘，`default-features=false`）· winreg 0.55（HKCU Run 键）。crates 源走 rsproxy 镜像（`.cargo/config.toml`；CI 里会临时移除）。

## 目录与约定

- `src/wslc/`：GUI 无关后端——`client.rs` 进程执行（超时 + `CREATE_NO_WINDOW`）、`commands.rs` 封装、`types.rs` serde 双 schema（wslc 2.x 数组 / 3.x NDJSON）。
- `src/poller.rs`：**轮询线程**（5s 快照 + 10s stats + 控制请求 + 日志流）与**串行慢车道**（单飞 FIFO：pull / run / 动作 / logs / inspect / exec）分离；`SetPollingContext` 只携带窗口可见性，隐藏时暂停轮询。**UI 线程绝不阻塞**，一切 wslc 调用走后台线程。
- `wslc stats` 单次约 2 秒（wall），不能跟 5 秒快照同频；`STATS_INTERVAL` 必须明显大于 `POLL_INTERVAL`，否则轮询线程会被 stats 占满。
- `src/app.rs` / `src/ui/`：状态与渲染（`layout.rs` 表格、`detail.rs` 详情、`dialogs.rs` 弹窗）。
- `src/autostart.rs`：HKCU Run 键 + `--autostart` / `--silent` 解析；`src/tray.rs`：托盘图标（256→32 盒式降采样）。
- 字体/图标全内置（`assets/`）：中文走 Noto Sans SC 子集；新增 UI 符号前确认字形在子集里（有单测护栏）。
- 预设命令一律占位化入库；真实凭据只进 gitignored `presets.local.json`。
- 文档同步：功能变更同 commit 更新 README（中英）、`CHANGELOG.md`、`docs/测试计划.md`；性能相关改动同时更新 `docs/性能基线.md`。

## 关键不变量（都是踩过的坑）

- wslc 的 `container/image/volume/network prune` **没有 `--force`**，传了报「无法识别当前命令的参数名称」。
- UI 缩放必须在 `update()` 首帧应用 `set_pixels_per_point`；在 `new()` 里调用会与未知的原生缩放相乘（150% 屏启动放大到 2.25×）。
- **Windows 上禁止用 `ShowWindow(SW_HIDE)` 或 `ViewportCommand::Visible(false)` 隐藏主窗口**：eframe 0.29 的 glow 后端在窗口隐藏后会以约 92% 单核持续重绘（实测 20 秒烧 18.4 秒 CPU）。隐藏 = `WS_EX_TOOLWINDOW` + `SW_MINIMIZE`（`src/tray.rs::set_tool_window`），显示 = 清掉 toolwindow + `SW_RESTORE`；托盘驻留实测 <0.3%。
- 关闭拦截 = `close_requested()` + `CancelClose` + 原生最小化，真正退出前先置 `quitting` 标志（否则被「关闭到托盘」吞掉）。
- eframe 0.29 glow 后端在首帧绘制后会强制 `set_visible(true)`，`with_visible(false)` 无效。`--silent` 必须在第 2 帧再执行原生隐藏（本实现 `silent_launch_pending` + `frames_seen >= 2`），否则窗口会露出来。
- **窗口隐藏后不保证再收到 `update()`，`request_repaint()` 也不保证唤醒**：托盘菜单必须用原生回调直接恢复/隐藏/关闭窗口，退出留 `process::exit` 兜底；`update()` 里的命令队列只同步可见性和提示，不承担动作。
- **登录自启不能依赖 UI 快照**：`--autostart` 的启动请求直接在慢车道执行，等 `wslc list` 成功最多 180 秒；否则静默窗口先隐藏，首帧快照永远到不了，容器不会启动。
- 登录相关设置（开关、静默、勾选名单）必须立即写入 `%APPDATA%\wslc-desktop\autostart.json`；eframe 的 30 秒 autosave 不能作为重启前唯一持久化路径。勾选容器时要同时打开全局 Run 键。
- 登录自启完全由慢车道请求推进，不得依赖 UI 快照或 `autostart_active` 轮询豁免；隐藏窗口一律停轮询，否则又会回到「静默启动把自启卡死」的老路。
- 验证「隐藏时无 wslc 调用」要按 **PID 变化**统计：本机有常驻 `wslc.exe`（与 GUI 无关），按"进程是否存在"计数恒为真，会误判。
- **Job Object 只许包 `wslc logs -f`，绝不许包 GUI 进程或前台 `wslc run`**：前台 `wslc run` 可能持有容器生命周期，杀掉它会把用户要后台常驻的容器一起停掉。实现是每个 `LogStream` 一个独立 `KILL_ON_JOB_CLOSE` Job（`client.rs::KillJob`），再配 `LogStream::Drop` kill + wait。实测强杀 GUI 后 `wslc` 子进程 0，7 个容器仍全部 `running`。
- **手动最小化也要暂停轮询**：`poll_visible = window_visible && !minimized && !silent_launch_pending`，每帧在 `app.rs::sync_poll_visibility` 同步给 worker；实测最小化 20 秒零 `wslc` 子进程、0.000 s CPU，恢复时立即快照。
- 改窗口行为后可用无头方式验证：`taskkill.exe /PID <pid>`（不带 `/F`，即 WM_CLOSE）后进程仍存活 ⇒ 关闭到托盘生效。
- Git Bash 调 `taskkill.exe`/`reg.exe` 必须加 `MSYS2_ARG_CONV_EXCL='*'`，否则 `/PID`、`/F` 会被转成路径。
- `wslc inspect` 的空集合可能是 `null`（Mounts / Ports / Env / Cmd / HostConfig）；解析必须按「缺省」处理，不能直接反序列化成 `Vec`/`BTreeMap`。
- 配置快照按**容器名**索引，不能按列表 ID：`wslc list` 给短 ID，`inspect` 给完整 ID，按 ID 会全部对不上。
- 更新/恢复是「备份 → stop → remove → run」；先写 `%APPDATA%\wslc-desktop\backups` 的 `auto-*` 备份，run 失败必须用旧 image_id 回滚。wslc 没有 rename，不要假装能原地换镜像。
- 批量更新在**一个**慢车道请求内串行执行，每个容器单独备份；首个失败即停，不要把批次 label 当成单个容器名去删 profile。

## 当前状态与下一步

- v0.3.3（2026-11-17）：M1–M4 已实现（CRUD/生命周期/向导/日志/统计/命令库/缩放/开机自启 + 托盘 + 逐容器自启 + 自启后退出 + 双车道 worker + 托盘空闲降频 + 镜像行内重拉 + Run 向导保存到命令库）。
- v0.4.0（2026-12-07）：M5 更新中心 / 备份恢复 / Operations。
- v0.4.1（2026-12-07）：M5.2 Update all 批量重建。
- v0.4.2（2026-12-07）：M5.3 修复托盘显示/隐藏/退出、静默启动、登录自启（慢车道）、自启设置立即落盘。
- v0.4.3（2026-12-10）：M5.4 托盘隐藏改 toolwindow + 最小化（隐藏 CPU 92% → <0.3%）、Quit 兜底 750ms、快照 5s / stats 10s、target 迁到 `Z:\rust_target`。
- v0.4.4（2026-12-11）：M5.5 日志流 Job 收窄到 `wslc logs -f`（退出不再可能停容器）、手动最小化暂停轮询（20s 零子进程）、78 例门禁。
- 下一步与路线图以 README「Roadmap」为准；不要在此文件维护第二份路线图。
