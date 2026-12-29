# ProbeTerm

简体中文 | [English](README.en.md)

<p align="center">
  <img src="app/desktop-tauri/src/assets/app-icon.png" width="96" alt="ProbeTerm 图标">
</p>

![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux-blue)
![Rust](https://img.shields.io/badge/Rust-stable-orange)
![Tauri](https://img.shields.io/badge/Tauri-2-24c8db)
![License](https://img.shields.io/badge/license-MIT-green)

[下载](../../releases) | [核心能力](#核心能力) | [使用指南](USAGE.md) | [快速开始](#快速开始) | [AI 与 Agent](#ai-与-agent) | [技术架构](#技术架构) | [从源码构建](#从源码构建) | [项目结构](#项目结构)

ProbeTerm 是面向模组、嵌入式设备和调试实验室的桌面串口工作台。它把多会话终端、无损采集、USB 设备识别、日志分析、本地 AI 知识库和 MCP Agent 接入集中在一个应用中，同时提供命令行与无界面服务。

桌面端采用 **Tauri 2 + Rust Core + 原生 WebView + xterm.js**。设备访问、会话管理、采集落盘、数据持久化和权限判断都在 Rust 中执行；运行时不需要 Python、Node.js 或 Electron。

## 核心能力

- **多协议终端**：同时管理串口、ADB Shell、SSH、SFTP、Telnet、FTP 和 RDP 会话；终端支持左右、上下和 2×2 网格分屏。
- **证据式采集**：原始字节独立落盘，生成 `raw.bin`、`lines.jsonl`、`meta.json` 和 SHA-256；界面繁忙只影响显示帧，不影响采集数据。
- **设备与日志**：枚举串口和 USB 设备树，识别接口、驱动与可能的设备角色；提供失败模式扫描、关键词监视、Observe 断言、上下文打包和报告导出。
- **本地 AI 与知识库**：Ask AI 使用 Ollama 或本机 llama.cpp / LM Studio，支持 GGUF 模型和 PDF、DOCX、Markdown、TXT、SVD、XML、RST、日志文本检索，回答附带来源文件和行号。
- **AI Agent 接入**：通过作用域令牌、有效期和人工确认控制外部 Agent；支持仅危险命令或每次写入两种审批策略；可从 Assistant 注册 Claude Code 和 Codex，并让附件按板卡范围查询历史。
- **应用内 Agent 标签页**：在本地 PTY 标签页中直接运行 Claude Code、Codex 或自定义 Agent CLI；从串口会话启动时自动注入仅授权该板卡的 MCP 附件，关闭标签页或 Agent 退出时自动撤销。
- **Work Memory**：按板卡保存设备输出、人工和 Agent 输入、连接、复位与故障事件；按天生成 grep 友好的 `.log`，本地 Agent 拿短指针直接 grep，远程 Agent 使用结构化搜索、上下文和按天工具。
- **远程与自动化**：提供 SSH 反向隧道、iPerf3、SMS PDU 编解码、FTP/SFTP 文件传输、X/Y/ZMODEM 串口文件发送，以及 `probeterm` CLI 和无界面 `serve` / `mcp` 模式。
- **桌面体验**：中英文界面即时切换，支持工作区恢复、浅色和深色主题，以及带签名校验的应用内更新。

## 快速开始

### 下载安装

从 [Releases](../../releases) 下载 Windows 10/11 x64 或 Linux x86_64 安装包。Windows 目标机需要 WebView2 Runtime；Linux 目标机需要 GTK 3、WebKitGTK 4.1 和图形会话。安装后的完整操作流程、界面截图和特殊功能说明见 [ProbeTerm 使用指南](USAGE.md)。

### 从源码运行

```bash
cargo run -p probex-desktop
```

启动后从首页新建串口或 SSH 会话。打开串口后默认将 `DTR/RTS` 置低，可在连接设置中修改。新建会话的 **ADB** 页会列出 `adb devices` 已识别的设备，可用于打开交互式 `adb shell`，系统需要安装 Android platform-tools。

### 命令行与无界面模式

```bash
cargo run -p probex-cli -- list --json       # 串口及 USB 角色
cargo run -p probex-cli -- usb --json        # USB 设备树
cargo run -p probex-cli -- send /dev/ttyUSB0 AT
cargo run -p probex-cli -- monitor /dev/ttyUSB0 -b 115200
cargo run -p probex-cli -- sms pdu decode <PDU> --json
cargo run -p probex-cli -- --help
```

Windows 上把 `/dev/ttyUSB0` 换成实际的 `COM` 端口，例如 `COM3`。构建后可执行文件位于 `target/debug/probeterm` 和 `target/debug/ProbeTerm`，发布构建位于 `target/release/`。

无界面模式：

```bash
probeterm serve    # 本地 API，默认仅监听 127.0.0.1，需要 API token
probeterm mcp      # stdio MCP 服务
probeterm version
```

`probex` 仍作为兼容命令行入口保留。

## AI 与 Agent

外部 Agent 授权、远程 SSH 隧道、Claude Code / Codex 注册和交接流程的图文步骤见 [使用指南 · 接入外部 Agent](USAGE.md#接入外部-agent)。

### 本地 AI 与知识库

桌面工作台右侧的 **ProbeTerm Assistant** 分为 `Ask AI / Agents / Knowledge / Memory` 四个视图。Ask AI 只调用本机模型，不调用外部 Agent。

1. 在 **设置 > AI 与 MCP > Local AI** 选择 Ollama，或选择 `llama.cpp / LM Studio` 的 OpenAI 兼容地址。
2. 使用 Ollama Pull，或在 GGUF 模型库中通过 URL 下载、导入本地 `.gguf` 文件。URL 下载支持可选的 SHA-256 校验。
3. 将数据手册、Pinmux 表、寄存器映射或 SDK 说明导入 **Knowledge**。支持 PDF、DOCX、Markdown、TXT、SVD、XML、RST 和日志文本；导入后在本地提取、分块和检索。
4. Ask AI 默认跟随当前终端，也可在顶部选择任意已连接的端口；提示词包含该会话的端口参数、最近日志和命中的知识片段。回答下方列出使用的来源文件和行号，并给出可在用户确认后发送到该端口的命令；可在对话框顶部关闭日志或知识上下文。

模型地址必须使用本机回环地址。终端内容和知识文档不会发送到所选本地模型运行时之外的服务。

### 外部 Agent 接入

外部 Agent 可以通过两种方式使用 ProbeTerm：

1. 在桌面工作台的 **ProbeTerm Assistant** 中授权。选择要开放的串口、读写权限、运行位置和有效期后，将生成的交接文本复制给 Agent。令牌仅对已勾选的串口有效，可续期或撤销；已授权 Agent 可通过 **Ports** 原地增删串口，token、MCP URL 和交接链接保持不变。
2. 使用 `probeterm mcp` 启动 stdio MCP 服务，由 Agent 持有独立进程和串口会话。

桌面工作台支持多串口授权，并可通过已有 SSH 会话为 Linux 上的 Agent 建立反向隧道。授权覆盖多个串口时，每次调用必须明确指定端口。危险命令会等待人工确认，超时则拒绝。**AI Trace** 记录 Agent 发送到端口的命令，模组回显仍在终端中查看。

常用工具包括 `serial_send`、`serial_capture`、`session_info`、`log_grep`、`skill_search` 和 `work_memory_info`。本地 Agent 从 `work_memory_info` 获取当天文件指针并直接 grep；远程 Agent 使用 `work_memory_search`、`work_memory_context` 和 `work_memory_day`。Agent 从桌面工作台接入时会复用已打开的会话，不会抢占界面的串口。

### 应用内 Agent 标签页

使用 **新建会话 > Agent**，可选择 Claude Code、Codex 或自定义命令，并绑定一个已连接的串口会话。ProbeTerm 会打开本地 PTY 标签页，创建只覆盖该板卡的临时 MCP 附件，并在标签页内显示审批提示。关闭标签页会停止 Agent 并撤销附件。

## 技术架构

```mermaid
flowchart LR
  UI["Tauri WebView UI<br/>React + xterm.js"] --> CORE["Rust Core"]
  CLI["probeterm CLI"] --> CORE
  AGENT["外部 Agent / MCP Client"] --> API["本地 API + 作用域令牌"]
  API --> CORE
  CORE --> DEVICE["串口 / USB / SSH / SFTP / ADB / 远程协议"]
  CORE --> STORE["Capture / Work Memory / 配置 / 审计"]
  CORE --> AI["本地 AI / 知识库 / llama.cpp"]
```

| 层 | 实现 |
|---|---|
| 桌面界面 | Tauri 2、系统原生 WebView、React、xterm.js |
| 核心服务 | Rust workspace，包含领域模型、设备协议、存储、分析、运行时、API 和 MCP |
| 终端与协议 | 串口、ADB、SSH/SFTP、Telnet、FTP、RDP、X/Y/ZMODEM |
| 本地 AI | Ollama、llama.cpp / LM Studio、本地文档提取与检索 |
| Agent 接入 | 本地 API、作用域令牌、stdio MCP、板卡级 Work Memory |
| 持久化 | 配置、最近会话、Capture、Work Memory 和审计日志 |

## 使用细节

<details>
<summary><strong>终端、连接与 Log Shield</strong></summary>

使用窗口顶部居中的**命令面板**搜索并运行操作，也可按 `Ctrl+P`（macOS 为 `Cmd+P`）。Linux 终端获得焦点时使用 `Ctrl+Shift+P`，避免向设备发送控制字节。

识别为 AT 的端口连接成功后会自动打开 AT 命令面板，可在设置中关闭自动打开。终端顶部的**时间戳**按钮可为之后收到的串口新行显示本地时间，默认关闭并记住选择；SSH/Telnet 显示、发送数据和原始采集文件不受影响。

调试串口同时输出内核日志时，**Log Shield** 默认开启。`vi`、`less` 等全屏程序进入备用屏幕后，带 Linux 内核时间戳、syslog 特征或无线驱动统计字段的日志会暂时从画面中隔离，避免覆盖编辑界面；退出全屏程序后，最近暂存的日志会补回终端。它只影响显示，正在进行的会话采集和原始数据仍保持完整。普通 shell 输出不会因为这个开关被隐藏；需要查看实时干扰时可直接关闭 Log Shield。

</details>

<details>
<summary><strong>无损采集与录制</strong></summary>

侧边栏 **会话控制** 会为每个已打开的会话列出独立的 **开始捕获**。仅打开会话不会自动创建捕获，选择 **开始捕获** 后才开始录制。捕获把此后收到的每个字节直接写入 `raw.bin`，同时生成可读的 `recording.log`，直到点击 **停止捕获**。它不读取终端缓冲区，因此终端清空、scrollback 裁剪或行号重排不会中断或截断录制。

卡片实时显示行数、字节数和时长。串口在录制中断开（例如模组重启）时，捕获会等待设备，同一端口重新连接后继续写入同一文件。**设置 > 捕获录制** 可配置单文件上限，默认 512 MB，范围 16 MB 至 4 GB；达到上限时会自动停止并封存文件，避免无人值守时无限增长。

文件位于运行产物目录的 `captures/recordings/`，每次录制使用一个 `<端口>-<时间>/` 目录，例如 `ttyUSB0-20261217-153000/`。目录内的 `raw.bin` 保存原始字节，可能包含 NUL、非 UTF-8 或 ANSI 控制序列；`recording.log` 是可直接阅读的文本副本，会清理控制序列、替换无法解码的字节并统一换行。停止时生成的 `meta.json` 记录起止时间、统计、停止原因和断开/重连时间点。无损捕获 bundle 的目录也使用相同的端口优先前缀。**打开日志**可打开录制目录，**打开捕获文件夹**可直接打开上一级 `captures/` 根目录。

</details>

<details>
<summary><strong>文件传输与串口 Editor</strong></summary>

**文件传输**可复用当前 SSH 会话，也可手动连接 FTP/SFTP 目标。编辑目标后会切换为手动连接，SSH 资源管理器仍跟随当前终端。可浏览、筛选远程文件；已知文件大小时显示实际字节进度。删除、检测到的覆盖以及无法确认的上传目标需要确认；目录列表可能过期，传输中断也可能留下不完整的目标文件，请在重试前检查。FTP 不加密。

**Editor** 支持通过串口 shell 编辑设备文件。先回到 shell 提示符并退出 `vi`，再输入绝对路径（例如 `/etc/config/wireless`）。ProbeTerm 使用随机标记和 SHA-256 读取文件并在本地编辑；保存前检查设备文件是否已变化，写入同目录临时文件并校验后再原子替换。串口命令、标记和上传内容不会显示到终端画面，正在进行的会话录制仍会保存期间收到的数据。单文件上限为 128 KiB，设备需要提供 `sha256sum` 和 BusyBox 兼容的 `base64 -d`。

SSH 资源管理器的拖放与 VS Code 一致：鼠标下的文件夹即目标（悬停在文件上时目标为其所在文件夹，空白处为当前浏览目录），整个目标文件夹区域高亮，悬停折叠的文件夹会自动展开，靠近边缘时自动滚动。从系统拖入的文件和文件夹会上传到该目标；树内拖动为移动，按住 Ctrl 为复制，不能把文件夹拖进其自身。拖出到桌面使用暂存副本，尚未暂存时会先准备，再拖一次即可。

</details>

<details>
<summary><strong>工作区恢复与 Agent 审批</strong></summary>

**场景恢复**保存终端目标、顺序、分屏、活动会话和日志尾部，串口持续输出会定期写入恢复快照。下次启动可选择询问、自动重连或关闭恢复，远程认证始终停在登录状态。恢复策略位于 **设置 > 连接 > 工作区恢复**。

外部 Agent 的审批策略支持仅危险命令或每次写入。人工输入、脚本、文件传输和 Agent 命令共用同一个会话写锁，避免字节交错；Agent 写操作记录到审计日志，敏感参数会脱敏。危险命令超时后拒绝执行。

</details>

## 从源码构建

ProbeTerm 采用源码优先的发布方式：仓库只提交源码、构建配置和静态前端资源，不提交 `target/`、安装包或本地编译出的可执行文件。预编译版本应作为 GitHub Releases 附件发布，并附带 SHA-256 校验值。安装包需要在目标操作系统上原生构建；Tauri 仍需要 Windows 和 Linux 各自的打包环境。

### 构建环境

| 目标 | 构建机需要 |
|---|---|
| 命令行、本地 API 和 MCP 服务 | Rust stable |
| 桌面应用、便携版和安装包 | Rust stable、Node.js LTS（含 npm）及对应平台的 Tauri 系统依赖 |

桌面程序运行时不需要 Rust 或 Node.js。Windows 目标机需要 WebView2 Runtime；Linux 目标机需要 GTK 3、WebKitGTK 4.1 和图形会话。

### 只构建命令行和无界面程序

这一方式不需要 Node.js，也不需要 Tauri 的桌面依赖：

```bash
cargo build --release -p probex-cli --locked
```

产物为 `target/release/probeterm`，Windows 上为 `target\release\probeterm.exe`。该程序支持 `list`、`usb`、`send`、`monitor`、`serve` 和 `mcp` 等无界面命令。桌面版 `ProbeTerm.exe` 已包含同一套无界面命令，Windows 上分发桌面版时不需要再附带独立的 `probeterm.exe`。

### Linux 桌面版

以下命令适用于 Ubuntu 22.04 和 24.04。先安装编译工具以及 WebKitGTK、GTK 等系统库：

```bash
sudo apt update
sudo apt install -y build-essential curl wget file libwebkit2gtk-4.1-dev \
  libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libssl-dev \
  libudev-dev libxdo-dev
```

从仓库根目录启动开发版：

```bash
cargo run -p probex-desktop
```

生成不带安装器的发布版可执行文件：

```bash
cd app/desktop-tauri
npm ci
npm run build:portable
```

产物为 `target/release/ProbeTerm`。如需 `.deb` 和 AppImage：

```bash
npm run build
```

安装包位于 `target/release/bundle/deb/` 和 `target/release/bundle/appimage/`。构建 AppImage 时，Tauri 的打包工具可能在首次构建时下载额外组件。无显示服务的机器可以完成编译，但无法运行桌面窗口；此类环境应使用 `ProbeTerm serve`、`ProbeTerm mcp` 或另构建 `probeterm` CLI。

其他 Linux 发行版请安装与之对应的 GTK 3、WebKitGTK 4.1、AppIndicator、librsvg、OpenSSL、udev 和 xdotool 开发包；包名可能不同。

### Windows 桌面版

推荐使用 64 位 Windows 10/11 和 MSVC 工具链：

1. 安装 [Rust stable](https://rustup.rs/)，并确认使用的是 MSVC 工具链：`rustup default stable-x86_64-pc-windows-msvc`。
2. 安装 Visual Studio 2022 Build Tools，勾选 **Desktop development with C++** 和 Windows 10/11 SDK。连接器、C++ 运行库和 SDK 都由这一工作负载提供。
3. 安装 Node.js LTS，然后在 PowerShell 中进入仓库根目录：

```powershell
cd app\desktop-tauri
npm ci
```

生成不带安装器的发布程序：

```powershell
npm run build:portable
```

主要产物为 `target\release\ProbeTerm.exe`。`ProbeTerm.exe` 不带参数时打开桌面工作台，带 CLI 子命令时执行无界面功能。`npm run build:portable` 会在产物目录写入 `ProbeTerm.portable` 标记，本地产物默认以便携模式运行；官方发布的便携 zip 也包含该标记文件。便携模式下，配置、WebView2 数据、日志、捕获和临时文件都写入 `<程序目录>/data`，删除整个解压目录即可清理。分发便携版时请保留构建目录中随程序生成的运行文件；如果同目录存在 `WebView2Loader.dll` 等依赖，也必须与 exe 一起打包。Windows 便携包只应包含 `ProbeTerm.exe`、`ProbeTerm.portable` 及其运行依赖，不要同时放入独立的 `probeterm.exe`：Windows 文件名不区分大小写，两者会冲突，解压时也会提示目标已包含同名文件。

如需 NSIS 安装包：

```powershell
npm run build
```

安装包位于 `target\release\bundle\nsis\`。安装包配置会在缺少 WebView2 Runtime 时使用 Bootstrapper 安装；目标机器仍需能够访问 Microsoft 的下载服务，或提前离线安装 WebView2 Evergreen Runtime。若 `link.exe` 找不到，重新打开 Visual Studio Developer PowerShell，或确认 Build Tools 的 C++ 工作负载和 Windows SDK 已安装。

安装版卸载时，勾选卸载页的“Delete app data”（删除应用数据）会同时删除 `%LOCALAPPDATA%\probeX`；不勾选则保留用户配置。卸载器不会删除项目目录或用户工作区中的 `.probeX/`、`output/`，避免误删项目资料。

### 发布前检查

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked

cd app/desktop-tauri
npm ci
npm test
```

分别检查 Linux 和 Windows 的发布产物，并在目标系统上实际启动桌面版。若发布二进制，请同时生成校验文件：

```bash
sha256sum target/release/ProbeTerm
```

PowerShell 可使用 `Get-FileHash target\release\ProbeTerm.exe -Algorithm SHA256`。

### 应用内更新签名

`tauri.conf.json` 内嵌了更新公钥，发布工作流必须通过 GitHub Secret `TAURI_SIGNING_PRIVATE_KEY` 提供匹配的私钥。首次配置可执行：

```bash
gh secret set TAURI_SIGNING_PRIVATE_KEY < ~/.tauri/probex-updater.key
```

私钥必须备份并严格保密；更换密钥会导致已发布版本无法验证新更新。推送 `v*` 标签会触发发布工作流，生成 NSIS 安装包、AppImage、`.deb`、对应 `.sig` 文件和 `latest.json`。请确认签名私钥和密码已配置后再创建标签。

## 数据目录

| 内容 | 默认位置 |
|---|---|
| 用户配置、最近会话、API token、MCP 授权、审计日志和 WebView2 数据 | Windows `%LOCALAPPDATA%\probeX`（含 `webview/`）；Linux `~/.probeX`（兼容保留） |
| 便携模式 | 可执行的 ProbeTerm 旁边存在可写文件 `ProbeTerm.portable` 时，上述数据、工作区输出和临时文件全部写入 `<程序目录>/data` |
| 工作区（快捷命令、知识库、工具清单） | 项目根 `.probeX/`，否则 `~/.probeX/`（兼容保留） |
| 运行产物（日志、capture、报告、备份） | 项目根 `output/`，否则 `~/.probeX/output/` |

可用以下环境变量覆盖默认路径：

- `PROBEX_DATA_DIR`：用户数据目录。
- `PROBEX_WORKSPACE_DIR`：工作区目录。
- `PROBEX_OUTPUT_DIR`：运行产物目录。

应用启动时和运行期间都会自动清理运行期数据：日志、会话输出、报告、capture 和录制默认保留 30 天，运行期产物总量超过 1 GB 时优先清理最旧的条目；配置备份只保留最近 10 份；临时暂存和未完成的模型下载超过 24 小时会被清理。WebView 缓存目录超过 256 MB 时会在下次启动、WebView 尚未运行前清理，同时保留 Local Storage 和工作区恢复状态。当前正在录制或捕获的内容不会被删除；导出文件、下载的模型、知识库和 Work Memory 不在自动清理范围内（Work Memory 自身有 90 天/5 GB 配额）。设置页的“数据目录”卡片会显示各类占用，并提供“立即清理”按钮。

内置知识库和工具清单会编译进程序；工作区中相同相对路径的文件优先。`output/`、`target/`、`node_modules/` 和缓存目录属于本地产物，不应提交到仓库。

## 安全设计

- 本地 API 默认只监听回环地址，除健康检查外都需要 token。
- 外部 Agent 使用绑定端口、可过期、可撤销的作用域 token；主 token 不能用于 Agent 链接。
- 危险命令由 Rust Core 拦截并等待人工确认，超时即拒绝。
- 人工输入、脚本、文件传输和 Agent 命令共用同一个会话写锁，避免字节交错。
- Agent 写操作记录到审计日志，敏感参数会脱敏。
- 每个串口的原始数据由独立采集线程保存，并生成可校验的 SHA-256。

## 项目结构

```text
crates/
  probex-domain      领域模型、错误码、事件和会话数据
  probex-device      串口、USB、SSH/SFTP/FTP/Telnet/RDP 和传输协议
  probex-storage     路径、配置、token、capture 和审计持久化
  probex-analysis    日志分析、失败模式、Observe、SMS 和知识库
  probex-iperf       iPerf3 参数、解析、分析和报告
  probex-runtime     会话、事件、写锁、审批和 Agent 授权
  probex-api         Tauri IPC 与本地 HTTP 共用的 API 和 WebSocket
  probex-mcp         MCP 工具与 stdio 服务
  probex-cli         `probeterm` 命令行及兼容的 `probex` 入口
app/desktop-tauri/   Tauri 外壳、HTML/CSS/JS 工作台和前端测试
assets/              编译进程序的知识库与工具清单
```

## 开发与测试

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked

cd app/desktop-tauri
npm ci
npm test
```

部分集成测试需要额外环境：串口测试优先使用 `socat` 虚拟串口，SFTP 测试需要本机 `sshd`，ZMODEM 测试需要 `lrzsz`。缺少这些工具时，相关测试会跳过或明确提示。

## 常见问题

**串口无法打开。** 确认端口没有被厂商工具、另一个终端或另一份 ProbeTerm 占用。Windows 可通过设备管理器查看实际 `COM` 号，Linux 可运行 `probeterm list --json`。

**打开串口后设备复位。** `DTR/RTS` 的变化可能触发部分开发板的自动复位或下载模式。可在连接设置中调整控制线，必要时使用已经进入目标模式的设备进行验证。

**Linux 启动后没有窗口。** 检查 WebKit/GTK 依赖、`DISPLAY` 或 `WAYLAND_DISPLAY`；在纯服务器环境使用命令行或 `probeterm serve`。

**外部 Agent 连接失败。** 确认授权未过期、令牌对应的端口仍在开放范围内；通过 SSH 反向隧道接入时，还要确认 SSH 连接保持活跃且 `sshd` 允许 TCP 转发。

**Windows 界面空白。** 安装或修复 Microsoft Edge WebView2 Evergreen Runtime，然后重新启动应用。

## 兼容性说明

`probex` 命令行入口、`PROBEX_*` 环境变量和 `~/.probeX` 目录保留为兼容路径，新的产品名称统一使用 ProbeTerm。已有配置和 Agent 配置不需要立即迁移。

## 字体与许可

桌面界面的中文字形使用小米 HyperOS 的 MiSans，在线时从官方 CDN 加载，离线时回退到系统中文字体；英文和数字使用随应用打包的 JetBrains Mono。应用设置中包含字体来源和许可信息：

- [MiSans 字体许可](https://hyperos.mi.com/font/zh/download)
- [JetBrains Mono OFL](https://github.com/JetBrains/JetBrainsMono/blob/master/OFL.txt)

项目源码采用 MIT License。
