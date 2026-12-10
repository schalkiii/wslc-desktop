![icon](assets/icon@512.png)

# wslc-desktop

> 一个用于管理 **Microsoft WSL Containers**（`wslc.exe`）的原生桌面 GUI —— 纯 Rust 实现，单文件可执行，零运行时依赖。
>
> 📖 English version: [README.md](README.md)

`wslc` 是微软于 2026 Build 大会发布、2026-06-29 进入公开预览的容器方案，采用 Docker 兼容语法、底层基于 Moby，但**官方只提供 CLI，没有图形界面**。社区现有的 `lazywslc` / `lazywslcontainer` 也都是终端 TUI。`wslc-desktop` 填补这块空白：把容器、镜像、卷的日常管理搬进一个响应式的窗口应用，并提供实时的 CPU / 内存曲线。

<img src="assets/screenshot.png" width="900" alt="wslc-desktop 主界面" />

---

## ✨ 功能特性

| 分类 | 能力 |
| --- | --- |
| **容器** | 列表（含已停止、**实时的 CPU / 内存 / 网络 I/O / 块 I/O / PIDs 列**、**点击表头排序**）、启动 / 停止 / 重启 / 强杀、删除（可强制）、批量清理（prune）、端口一键在浏览器打开 |
| **镜像** | 列表、**各镜像的 `In Use` 状态列（点击跳转到使用该镜像的容器）**、**镜像 digest 悬浮查看**、**每行一键重新拉取该 tag**（`🔄`，把已有镜像更新到远端最新 digest；dangling 镜像禁用）、删除、清理（prune）、从仓库拉取（pull，含超时保护）；Pull 弹窗内置**国内镜像源一键套用**（1Panel / DaoCloud / 毫秒镜像 / 南京大学 / 轩辕镜像 / rat.dev / dockerpull），自动改写注册表前缀 |
| **更新中心** | 新增 **Updates** 页：扫描每个容器实际使用的镜像 ID 与本地 tag 当前指向，标出「可更新 / 已最新 / 镜像缺失」；支持逐容器 **Pull 检查**、**一键重建**（先自动备份 → 停止 → 删除 → 用新镜像重建 → 失败自动回滚到旧镜像 ID）、**Update all 批量重建**（逐个执行，失败即停，每个容器先写 auto 备份），重建前可改镜像 tag；**Backup all** 一次导出全部容器配置 |
| **备份与恢复** | 容器创建参数（镜像、端口、环境变量、挂载、网络、工作目录 / 用户 / 内存 / CPU / 入口点 / 命令 / 重启策略）导出为 JSON；支持**载入 Run 向导**逐项修改，或**一键恢复**（同名容器先替换）；备份默认存 `%APPDATA%\wslc-desktop\backups`，含环境变量，可能带密码 |
| **操作记录** | 新增 **Operations** 页：串行慢车道上的 pull / run / 生命周期动作 / 重建 / 恢复 / 备份都会留下「运行中 / 完成 / 失败 + 耗时 + 结果」记录，可清理已完成项 |
| **卷** | 列表、删除、创建（guest / vhd 驱动）、批量清理（prune） |
| **网络** | 列表、创建、删除、批量清理（prune）—— 两个 TUI 竞品均无此能力 |
| **容器创建向导（Run）** | image / name / 端口映射 / 环境变量 / 卷挂载 / 网络 / 工作目录 / 用户 / 主机名 / 内存 / CPU 数 / 入口点 / 命令 / **重启策略（no / always / unless-stopped / on-failure）** / 后台运行 / 自动删除 / 全端口发布；实时生成 `wslc run …` 预览并可复制；勾选**Save to Commands** 可同时把该命令存入命令库（按容器名命名，同名覆盖） |
| **详情面板** | 日志（**流式跟随 `-f`**、时间戳、重新加载、全量复制）、`inspect` 原始 JSON、选中容器的 CPU% / 内存曲线图、Exec 命令执行（运行中容器） |
| **常用命令库（Saved Commands）** | 保存并持久化任意 `wslc run …` 命令行，一键运行 / 复制 / 编辑（📝）/ 删除；**点击 Name / Description / Command 表头排序**；首次启动自动从 `wslc-menu.ps1` 导入 **27 个 homelab 容器**预设；支持「恢复预设」按需补齐（不覆盖你的自定义条目）；**本地预设覆盖**：在 exe 同目录或工作目录放置 `presets.local.json`（已 gitignore，不入库）即可按名称覆盖内置预设，适合保存含真实凭据的个人命令 |
| **实时监控** | 后台 5s 快照、10s 轮询 `wslc stats`，滚动保留采样点绘制趋势图；容器列表直接展示 CPU / Mem / Mem% / Net I/O / Block I/O / PIDs；**窗口隐藏时暂停轮询**（托盘驻留期间不再拉起 wslc 子进程），重新显示时立即刷新 |
| **操作不阻塞** | 长耗时调用（`pull` / `run` / 生命周期动作 / `logs` / `inspect` / `exec` / 创建）移交**串行慢车道**，与轮询线程分离——600 秒的镜像拉取不再冻结 5s 刷新，动作仍严格逐个执行 |
| **体验** | 暗色 / 亮色主题切换（持久化）、**全局 UI 缩放滑块**（顶栏 `× UI`，80%–250% 实时调节，同时缩放布局与字体，默认 110%）、按名称 / 镜像 / 驱动过滤、危险操作二次确认、操作结果 Toast、底部状态栏（计数 + 实时/暂停 + N 秒前刷新）、状态色标、**内置中文字体**（Noto Sans SC 子集，命令描述等中文正常显示，不再出现方框）、**图标 / 符号全内置**（窗口图标 + 动作按钮 / 排序指示符均随字体打包，任何主机都不会出现方框） |
| **开机自启与托盘** | **开机自启**（写入当前用户 `HKCU\…\Run` 键，无需管理员权限）、**静默自启**（登录后仅驻留托盘图标，无窗口闪现）、通知区托盘图标（左键显示窗口，右键菜单 显示 / 隐藏 / 退出，窗口隐藏时同样生效）、**关闭到托盘**（× 按钮隐藏窗口而不退出，后台轮询暂停直到再次显示）、**逐容器自启勾选**（容器表 `Login` 列，勾选任意容器会自动打开全局开机自启；应用登录启动时由后台线程逐个拉起）、**自启完成后退出**（全部自启容器进入运行状态后应用自动关闭，180 秒兜底超时） |

> 状态映射（与 `lazywslc`/`lazywslcontainer` 交叉核对并在本机 wslc 2.9.3.0 上验证）：`1=Created`、`2=Running`、`3=Exited`、`4=Paused`。wslc ≥3.x 的 `State` 改为字符串（`"exited"`）而非数字，两种编码均可解析。
> **已知边界**：wslc 当前不提供 `pause`/`rename`、CVE/SBOM 扫描、文件拖拽挂载、Compose —— 这些能力在本工具中不做假命令模拟。

---

## 🏗️ 架构

```text
┌─────────────────────────────────────────────┐
│                UI 层 (egui/eframe)            │
│  top_bar · sidebar · 资源表 · 详情面板 · 弹窗   │
└───────────────▲───────────────┬──────────────┘
                │ WorkerEvent    │ UiRequest
        (mpsc channel，非阻塞)   │
┌───────────────┴───────────────▼──────────────┐
│          轮询 worker 线程 (poller.rs)           │
│  5s 快照 + 10s stats（窗口隐藏时暂停）          │
│  + 控制请求 + 日志流转发                        │
└───────────────────────┬──────────────────────┘
                        │ 分发慢请求
┌───────────────────────▼──────────────────────┐
│      串行慢车道（单飞 + FIFO 队列）             │
│  pull / run / 动作 / logs / inspect / exec     │
└───────────────────────┬──────────────────────┘
                        │
┌───────────────────────▼──────────────────────┐
│      wslc 后端 (src/wslc/, 与框架无关)          │
│  client(std::process) · commands · types(serde)│
└───────────────────────┬──────────────────────┘
                        │  wslc.exe --format json
                        ▼
                  Microsoft WSL Containers
```

**关键设计：**

- **UI 永不阻塞**：所有 `wslc` 子进程调用都在后台线程执行，通过 `std::sync::mpsc` 与 UI 通信；不使用 tokio。
- **双车道调度**：轮询线程只处理控制请求与 5s 快照；慢请求进入单飞队列，600 秒的 pull 不会卡住刷新，动作仍严格串行。
- **托盘空闲即真正空闲**：窗口隐藏后不再拉起任何 wslc 子进程。
  托盘菜单事件由原生回调直接转发并立即恢复/隐藏窗口，
  不依赖隐藏窗口的 `update()` 循环；窗口重新显示时立即刷新。
  Windows 下隐藏走「`WS_EX_TOOLWINDOW` + 最小化」而不是 `SW_HIDE`：
  eframe/glow 的隐藏窗口会以约一个核心满载空转，最小化后回落到 <1%。
- **登录自启不依赖界面帧**：`--autostart` 的容器启动全部在后台慢车道执行，最多等 `wslc` 就绪 180 秒；静默启动不会因为窗口先隐藏而漏启动。
- **不闪控制台**：Windows 下对每个子进程设置 `CREATE_NO_WINDOW`（`0x08000000`）。
- **超时可控**：每条命令带超时（默认 20s），超时即 kill 并返回错误，避免卡死。
- **后端可复用**：`src/wslc/` 完全不依赖 egui，可被 TUI / CLI / 测试独立复用。

---

## 🧰 技术栈

| 组件 | 选型 | 说明 |
| --- | --- | --- |
| GUI 框架 | **egui / eframe 0.29** | 即时模式，适合实时表格与曲线；产物为单个自包含 `.exe`，无需 WebView2 / Node |
| 绘图 | egui_plot 0.29 | CPU / 内存趋势图 |
| 序列化 | serde / serde_json | 解析 `wslc --format json` |
| 错误处理 | anyhow | |
| 时间 | chrono | 相对时间显示 |

> 为何不用 Tauri：Tauri 需要 WebView2 运行时 + 前端工具链，
> 产物更重、依赖更多。且用户偏好「自包含、无外部依赖」，故选 egui。
> Tauri 作为未来重 UI 需求的备选。

---

## 📦 环境要求

- **Windows**，已安装并可用的 `wslc.exe`（本项目针对 **wslc 2.9.3.0** 与
  **3.0.1.0** 验证；两代 JSON 输出 —— 数组 + 数字字段 vs NDJSON + 字符串字段 ——
  均可透明解析）
- 构建需要 **Rust**（stable，`edition 2021`；开发时使用 rustc 1.95 / cargo 1.96）

验证 wslc 是否可用：

```powershell
wslc version
wslc list --all --format json
```

---

## 🚀 构建与运行

```bash
# 开发运行
cargo run

# 发布构建（strip + thin-LTO，产出精简单文件）
cargo build --release
# 产物：target/release/wslc-desktop.exe
```

> **启动参数**（登录自启写入 Run 键时使用，也可手动传入）：
> `--autostart` —— 启动时拉起点选自启的容器（并遵循「启动完成后退出」）；
> `--silent` —— 静默启动，仅托盘图标。两者均可省略，不带参数即普通交互模式。
>
> **国内网络提示**：官方 crates.io CDN 在部分网络下极慢。
> 仓库已内置 `.cargo/config.toml`，将源替换为 **rsproxy.cn** 镜像
> （sparse 索引 + crate 下载）。如你的环境能直连官方源，删除该文件即可。
>
> **发布构建（CI）**：推一个 `v*` 标签即触发
> `.github/workflows/release.yml`，在 `windows-latest` 上编译并用上游 crates.io
> 发布 `wslc-desktop.exe` 作为 Release 资产。

---

## 🗂️ 项目结构

```text
wslc-desktop/
├── Cargo.toml
├── build.rs                    # Windows 可执行文件图标嵌入（winresource）
├── .cargo/config.toml          # rsproxy 镜像 + 网络容错
├── .github/workflows/release.yml  # 标签触发：编译并发布 Release 资产
├── assets/                     # 应用图标 + 内置字体
│   ├── icon.ico                #   可执行文件图标（winresource 嵌入）
│   ├── icon_rgba.bin           #   运行时窗口图标（eframe 直接加载，无解码依赖）
│   ├── screenshot.png          #   本 README 使用的界面展示图
│   ├── fonts/NotoSansSC-Subset.otf  # 中文字体子集（GB2312，~1.8 MB）
│   ├── make_icon.py            #   图标生成脚本（Pillow）
│   └── make_font.py            #   字体子集化脚本（fontTools）
├── docs/
│   ├── 竞品拆解与技术方案.md      # 竞品分析 + 架构/技术选型设计文档
│   ├── 功能规划-容器更新与备份.md  # M5：更新中心 / 备份恢复 / 操作记录方案
│   └── 性能基线.md               # v0.4.4 实测 CPU / 启动 / 内存 / 清理数据
├── src/
│   ├── main.rs                 # eframe 入口 + 启动参数解析
│   ├── app.rs                  # 应用状态、事件循环、顶层布局
│   ├── autostart.rs            # HKCU Run 键开机自启 + --autostart/--silent 参数
│   ├── tray.rs                 # 通知区托盘图标 + 右键菜单
│   ├── poller.rs               # 轮询 worker + 串行慢车道 + 隐藏窗口降频
│   ├── wslc/                   # 与框架无关的 wslc 后端
│   │   ├── client.rs           #   子进程执行、超时、去版权头
│   │   ├── commands.rs         #   各 wslc 命令封装
│   │   ├── profile.rs          #   inspect → 配置快照 / 备份 JSON / 恢复
│   │   ├── types.rs            #   serde 数据模型 + 状态枚举 + 单位换算
│   │   └── mod.rs
│   └── ui/                     # egui 渲染（均为 WslcDesktopApp 的 impl）
│       ├── layout.rs           #   顶栏 / 侧边栏 / 资源表 / 常用命令库
│       ├── detail.rs           #   日志 / 统计 / inspect 详情面板
│       └── dialogs.rs          #   确认框 / run / 命令编辑 对话框 / Toast
└── wslc-menu.ps1               # 常用命令库预设来源：原有 PowerShell 菜单脚本
```

---

## 🆚 竞品对比

| 项目 | 语言 | 形态 | GUI | 实时监控 |
| --- | --- | --- | --- | --- |
| **wslc-desktop** | Rust | 原生窗口 | ✅ | ✅ CPU/内存曲线 |
| DockerCopilot | Go | Web（NAS Docker） | ✅ | ❌ |
| lazywslc | Rust | 终端 TUI | ❌ | 部分 |
| lazywslcontainer | Go (bubbletea) | 终端 TUI | ❌ | 部分 |
| Docker Desktop | 多语言 | Electron | ✅ | ✅（但不管 wslc） |

> DockerCopilot 管理的是 NAS 上的 Docker 容器（通过 `docker.sock`），不认 wslc；
> 本项目参考了它的「更新中心 / 配置备份 / 操作进度」三条产品线，
> 但实现必须落在 wslc 的 `inspect` + `run` 能力上。

详见 [`docs/竞品拆解与技术方案.md`](docs/竞品拆解与技术方案.md) 与 [`docs/功能规划-容器更新与备份.md`](docs/功能规划-容器更新与备份.md)。

---

## ✅ 已实现里程碑

- **M1（2026-07-15）**：
  - 容器 / 镜像 / 卷 / 网络的增删查改。
  - 生命周期操作：启动 / 停止 / 重启（模拟为停止+启动）/ 强杀 / 删除（可强制）。
  - 容器创建向导：image / 名称 / 端口 / 环境变量 / 卷挂载 / 网络 / 工作目录 /
    用户 / 主机名 / 内存 / CPU / 入口点 / 命令，并实时预览 `wslc run …`。
  - 实时 stats 曲线：后台 10s 轮询 `wslc stats`，滚动保留 CPU / 内存采样点。
  - 日志流式跟随（`-f`、时间戳、全量复制）+ 原始 `inspect` JSON。
  - 对运行中容器执行 Exec 命令。
  - 暗色主题（持久化）。
  - 端口一键在浏览器打开。
  - **常用命令库**：27 个 homelab 预设 + 持久化 + 一键运行 / 复制 / 编辑 / 删除。
  - 零 warning 编译（`cargo clippy --all-targets` 亦无告警）。
- **M2（2026-07-16）**：
  - 镜像 `In Use` 状态列（注册表 / 命名空间容错的匹配，点击跳转到使用该镜像的容器）。
  - Pull 弹窗国内镜像源一键套用。
  - 命令库描述等中文正常显示（内置 Noto Sans SC 子集，解决方框）。
  - 容器表 / 命令库表**点击表头排序**（再点切换升/降序）。
  - 窗口图标 + 动作按钮 + 排序箭头全部随字体打包，杜绝任何主机上的方框乱码。
  - 顶栏 `× UI` 滑块**全局 UI 缩放**（80%–250%，默认 110%），布局与字体同步缩放并持久化。
- **M3（2026-11-14）**：
  - **开机自启**：写入当前用户 Run 键（无需管理员权限）；支持**静默自启**——登录后仅驻留托盘，无窗口闪现。
  - 通知区托盘图标：左键显示窗口；右键菜单 显示 / 隐藏 / 退出，窗口隐藏时同样可用。
  - **关闭到托盘**：× 按钮隐藏窗口（后台轮询暂停，直到窗口再次显示），退出走托盘菜单。
  - **逐容器自启勾选**（容器表 `Login` 列）：应用开机自启时自动启动勾选的容器；勾选任意容器会自动打开全局开机自启。
  - **自启完成后退出**：全部自启容器进入运行状态后应用自动关闭（180 秒兜底超时）。
- **M4（2026-11-16）**：
  - **双车道 worker**：长耗时 wslc 调用移入串行慢车道，600 秒的 `pull` 不再冻结 5s 快照刷新。
  - **托盘空闲降频**：窗口隐藏期间不再产生 wslc 子进程；重新显示立即刷新。
- **M5（2026-12-07）**：
  - **容器更新中心**：`wslc inspect` 批量抓取容器真实镜像 ID，与本地 tag 对比；Pull 检查远端、逐容器重建、重建前自动备份、失败回滚。
  - **配置备份 / 恢复**：端口、环境变量、挂载、网络、资源限制、入口点 / 命令、重启策略全量 JSON；可载入向导或一键恢复。
  - **Operations 操作记录**：慢车道请求的运行中 / 完成 / 失败与耗时。
  - Run 向导支持 **`--restart`**（wslc ≥3.x）；镜像表展示 `Containers` 计数与 digest。
- **M5.2（2026-12-07）**：
  - **Update all 批量重建**：一次重建所有 `update available` 容器；
    逐个串行执行，每个先写 auto 备份，失败即停，Operations 显示
    `已完成/总数 + 当前容器`。
- **M5.3（2026-12-07）**：
  - **修复托盘菜单**：窗口隐藏后 `update()` 不再运行，显示 / 隐藏 / 退出改为原生菜单回调直接处理，退出另加 750ms 兜底。
  - **修复静默启动**：`--silent` 在首帧绘制后隐藏窗口，不再出现窗口或最小化残留。
  - **修复登录自启**：容器启动移到后台慢车道，最多等 wslc 就绪 180 秒；不再依赖首帧快照。
  - **自启设置立即落盘**：登录相关设置写入 `%APPDATA%\wslc-desktop\autostart.json`；勾选容器自动打开全局自启，旧版本已勾选名单自动迁移。
- **M5.4（2026-12-10）**：
  - **托盘隐藏不再满载空转**：`SW_HIDE` 会让 eframe/glow 以约一个核心持续重绘；
    改为 `WS_EX_TOOLWINDOW` + 最小化，托盘驻留 CPU 从 ~92% 降到 <0.3%，任务栏也不留图标。
  - **托盘退出更快**：Quit 兜底从 2s 缩短到 750ms；实测真实菜单点击约 0.4s 结束进程。
  - **不再残留日志流**：每个 `wslc logs -f` 单独放进 kill-on-close 的 Job Object，
    `LogStream` 在 Drop 时也会 kill；Job 不覆盖 GUI 进程和前台 `wslc run`，
    所以强制结束 GUI 只会清理日志子进程，容器继续运行。
  - **轮询降频**：快照 2s → 5s，`wslc stats` 2s → 10s；`wslc stats` 单次约 2 秒，
    原先会占满轮询线程，现在列表和 stats 分开计时。
  - **构建目录外迁**：本机 `CARGO_TARGET_DIR=Z:\rust_target`，不再往 C 盘写 target。
- **M5.5（2026-12-11）**：
  - **退出清理不碰容器**：kill-on-close 的 Job Object 只包每个 `wslc logs -f` 流，
    GUI 和前台 `wslc run` 都在 Job 外；托盘 Quit / 强杀不会停容器。实测强杀后
    `wslc` 子进程 0，7 个容器仍全部 `running`。
  - **最小化暂停轮询**：手动最小化后不再启动快照 / stats 子进程（20 秒 0 个
    `wslc`、0.000 秒 CPU），恢复窗口立即刷新。

---

## 🛣️ 路线图

- 不拉取即检查远端 digest（registry v2 API，支持镜像站 token），减少「检查更新」的流量。
- 定时检查（每天 / 启动后），侧边栏角标提醒；不做自动重建。
- 镜像清理建议：按「无容器引用 + 旧 digest」列出可安全删除的镜像，而不是只 prune dangling。
- 容器克隆（新名字 + 同配置）——wslc 无 rename，克隆可绕开「重建必须同名」的限制。
- 日志正则搜索 / 高亮（前端文本匹配，wslc 无流过滤）。
- 命令库分组 / 标签 / 导入导出（当前为平铺列表）。
- MSI 打包（cargo-wix，参考 lazywslc `wix/`）。
- i18n（中 / 英界面）。
- 自动更新检查（比对 GitHub Release）。
- 端口 / 卷 / 网络的可视化编辑深化。

---

## 📄 许可

MIT
