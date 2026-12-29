# ProbeTerm 使用指南

[简体中文](USAGE.md) | [English](USAGE.en.md) | [返回主 README](README.md) | [下载发布版](../../releases)

![ProbeTerm 工作台与外部 Agent 授权界面](docs/images/usage/overview-and-agent-access.png)

本指南面向已经完成安装、希望把 ProbeTerm 用于实际串口调试、日志分析和 Agent 协作的读者。它按操作顺序说明常用入口，并重点解释外部 Agent 授权、应用内 Agent 标签页、本地 AI、Work Memory、工作区恢复、数据清理和应用内更新。

截图来自英文界面；切换到简体中文后，相同位置的控件会显示对应中文标签。

## 目录

- [开始前准备](#开始前准备)
- [界面总览](#界面总览)
- [打开终端会话](#打开终端会话)
- [接入外部 Agent](#接入外部-agent)
- [使用应用内 Agent 标签页](#使用应用内-agent-标签页)
- [使用 Ask AI、Knowledge 和 Work Memory](#使用-ask-aiknowledge-和-work-memory)
- [串口调试常用能力](#串口调试常用能力)
- [工作区恢复与数据清理](#工作区恢复与数据清理)
- [检查并安装应用更新](#检查并安装应用更新)
- [常见问题](#常见问题)

## 开始前准备

- Windows 10/11 x64 需要 Microsoft Edge WebView2 Evergreen Runtime；Linux 需要 GTK 3、WebKitGTK 4.1 和图形会话。
- 串口设备需要系统驱动和访问权限。Linux 用户通常要加入 `dialout` 组，重新登录后再打开端口。
- ADB 会话需要安装 Android platform-tools；iPerf3、SSH、FTP/SFTP 等远程功能会根据本机已安装的工具执行。
- 应用内 Agent 标签页需要把 Claude Code、Codex 或自定义 Agent 命令安装在本机 `PATH` 中。
- Ask AI 需要本机运行 Ollama，或提供兼容 OpenAI API 的本机 `llama.cpp / LM Studio` 服务。模型地址必须使用本机回环地址。

## 界面总览

ProbeTerm 主窗口分为四个区域：

1. **左侧活动栏和侧边栏**：切换 Home、Sessions、Terminal、Explorer、Analysis、Editor、Tools 和 Settings；侧边栏可展开 Explorer、Session Controls、Quick Commands、Log Monitor 和 Auto Reply。
2. **中央工作区**：终端、日志分析、文件传输、SMS PDU、iPerf3、USB Device Tree、RDP 画布等都在这里显示。
3. **底部分析面板**：提供 Problems、Markers、Filter、Events 和 AI Trace。窗口较窄时，次要状态会收起，标签和面板控制仍然保留。
4. **右侧 ProbeTerm Assistant**：包含 `Ask AI`、`Agents`、`Knowledge` 和 `Memory` 四个视图。可从 `View > Toggle AI Panel` 或顶部工具栏的面板按钮打开。

窗口顶部中央是命令面板，可按 `Ctrl+P` 搜索并执行界面操作；Linux 终端获得焦点时使用 `Ctrl+Shift+P`，避免把控制字节发送给设备。

## 打开终端会话

在首页点击 **New Session**，或选择 `File > New Session…`。

### 串口

1. 选择 `Serial`，等待端口列表刷新。
2. 选择端口、波特率、数据位、校验位、停止位和行结束符。默认行结束符为 CRLF。
3. 如需流控，勾选 RTS/CTS 或 XON/XOFF。
4. 点击 **Connect**。

串口打开后默认将 `DTR/RTS` 置低；如果目标板会因此复位或进入下载模式，请在 `Settings > Connection` 中调整默认控制线状态。Linux 下端口不可见时，先检查驱动和 `dialout` 权限，也可在命令行运行 `probeterm list --json`。

### ADB、SSH、Telnet 和本地 Shell

- `ADB`：列出 `adb devices` 识别的设备，可指定启动命令和是否分配 PTY；为空时打开交互式 `adb shell`。
- `SSH`：填写主机、端口和认证方式，可使用密码提示、密钥文件或 SSH Agent。需要复用文件树时，可在连接后打开 Explorer。
- `Telnet`：填写主机、端口、登录提示符、密码提示符和命令提示符，适合串口服务器或老式设备控制台。
- `Local`：在本机打开 bash、zsh、sh、cmd、PowerShell、pwsh 或 WSL 标签页。本地 Shell 不创建 Work Memory 板卡，也不会自动录制串口捕获。

### RDP

在 `File > New RDP Session…` 中选择 `RDP`：

![新建 RDP 会话](docs/images/usage/new-rdp-session.png)

- 默认模式直接在 ProbeTerm 标签页中显示远程桌面画布，支持键盘、鼠标、滚轮和窗口缩放。
- 勾选 **Use external client** 后，改为调用系统原生 RDP 客户端。ProbeTerm 会按工具清单解析 `mstsc`、`xfreerdp` 或 `remmina`，密码不会出现在预览命令中。
- RDP 密码不会保存。最近会话只保留目标地址、端口和用户名，下次打开时重新填写密码。
- 连接失败时先确认网络、VPN、端口、账号密码和服务器允许的认证方式；外部客户端失败时还要检查对应客户端是否已安装。

## 接入外部 Agent

ProbeTerm 允许工具型外部 Agent（例如 Claude Code、Codex、Gemini CLI 或其他支持 MCP 的客户端）接管已经由桌面应用打开的串口会话。Agent 不需要直接访问串口设备，而是通过一个短时、按端口限定的授权访问本地 API/MCP。

### 三种接入方式

| 方式 | 适用场景 | 会话和权限 |
|---|---|---|
| 桌面 `Agents` 授权 | Agent 与 ProbeTerm 在同一台机器，或通过 SSH 反向隧道接入远程 Linux 主机 | 复用桌面已打开的串口会话；按端口、读写权限和有效期授权 |
| 应用内 `Agent` 标签页 | 希望在 ProbeTerm 中直接运行 Claude Code、Codex 或自定义 Agent CLI | ProbeTerm 自动创建只绑定目标板卡的临时 MCP 附件，关闭标签页即撤销 |
| `probeterm mcp` | Agent 自己管理 stdio MCP 进程，不依赖桌面工作台 | Agent 独立持有进程和串口会话，不共享桌面已打开会话 |

### 在本机授权外部 Agent

1. 先打开并连接至少一个串口会话，保持会话处于 `connected` 状态。
2. 打开 ProbeTerm Assistant，切换到 **Agents**。
3. 展开 **Authorise an external agent**。上图右侧显示的就是这个表单。
4. 勾选要共享的串口。连接了多个串口时，可在 **Note for the agent** 中填写用途备注，例如 `image A` 或 `kernel console`。Agent 的每次调用都需要明确指定端口/会话。
5. 设置权限：
   - **Access**：`Read-only` 只允许观察和读取日志；`Read + write` 允许发送命令。
   - **Write approval**：`Dangerous` 只在危险命令到达时人工确认；`Every write` 要求每次写入都确认。
   - 需要读取该板卡历史时，保留 **Allow this agent to search this board's Work Memory**。
6. 设置 **Agent runs on**、名称和有效期：
   - 本机 Agent 选择 `This computer`。
   - 远程 Linux Agent 选择 `Linux server (SSH reverse tunnel)`，并按下节填写隧道参数。
7. 点击 **Authorise**。读写授权会先弹出确认，确认后 ProbeTerm 会生成授权并自动把简短交接文本复制到剪贴板。
8. 把交接文本粘贴给 Agent。文本中的短链接会让 Agent 读取使用说明，并按说明调用 ProbeTerm。链接内含本会话的有效令牌，请勿写入仓库、工单或公开聊天。

### 接入远程 Linux Agent

ProbeTerm 只监听本机回环地址，远程主机需要 SSH 反向隧道访问它。推荐先在 ProbeTerm 中通过 `SSH` 打开到 Linux 主机的会话，然后：

1. 在 `Agent runs on` 选择 `Linux server (SSH reverse tunnel)`。
2. 在 **Via SSH session (one-click tunnel)** 选择已连接的 SSH 会话。
3. **Linux port (loopback)** 留空时使用与本地相同的服务端口，也可填写远程 Linux 上的可用回环端口。
4. 点击 **Authorise**。ProbeTerm 会在该 SSH 会话上建立反向隧道，并从 Linux 侧检查 `127.0.0.1:<port>/api/health`。
5. 保持这条 SSH 会话连接。关闭 SSH 会话会撤销依赖它的远程授权。

如果当前没有可用的 SSH 会话，可选择手动隧道模式：

1. 在 `Linux server (SSH reverse tunnel)` 下保留 `Manual (run ssh -R ...)`，填写 **SSH host alias**，或点击 **Connect to a Linux server…** 先建立 SSH 会话。
2. 完成授权后，按 **Agent setup** 给出的 `ssh -R` 命令建立隧道。远程服务器需要允许 TCP 转发（`sshd` 的 `AllowTcpForwarding` 不能禁用）。
3. 隧道建立后，把交接文本发送给远程 Agent。Agent 访问的 `127.0.0.1:<Linux port>` 会被转发回运行 ProbeTerm 的机器。

### 注册 Claude Code、Codex 或其他 MCP 客户端

授权完成后，**Agent setup** 区域会给出交接文本和可选注册方式：

- **Connect Claude Code** / **Connect Codex**：点击后确认固定注册命令，ProbeTerm 会把当前授权的 MCP 地址写入对应客户端配置。客户端可能要求重启后才能看到 `probeterm` 工具。
- 其他 MCP 客户端：使用 setup 中给出的 HTTP MCP 地址（形如 `http://127.0.0.1:<port>/mcp/<token>`），添加一个用户级 HTTP MCP 服务，名称为 `probeterm`。不要把该地址写入项目仓库配置。
- 也可以直接把交接文本发给支持 shell 的 Agent，让它先读取说明链接再自行连接。

`probeterm mcp` 是另一种不依赖桌面的方式。在 `Settings > AI & MCP > MCP Server` 可以查看解析后的命令和 MCP 配置片段。它适合 Agent 自己管理 stdio 进程、希望直接打开串口的场景；桌面已经打开的会话不会被它复用。

### 管理已授权 Agent

**Authorised agents** 列表会显示每个授权的端口范围、权限、调用次数、剩余时间和隧道状态：

- **Ports**：原地增加或删除允许的端口；令牌、MCP 地址和交接链接保持不变，刷新后的交接文本会列出新端口。
- Access 下拉框：在不更换令牌的情况下切换只读或读写。
- **Setup**：重新显示并复制当前交接文本。
- **Extend**：按表单中的有效期从当前时间续期，令牌和链接不变。
- **Revoke**：立即撤销该 Agent 的访问。**Revoke all** 会撤销全部外部授权，但不会删除 Work Memory 历史。

### 审批和安全行为

- 外部 Agent 的所有写入都会显示在终端和 **AI Trace** 中，并记录到脱敏后的 `audit/audit.jsonl`。
- 危险命令会暂停并显示确认卡片，卡片上列出 Agent、目标端口、风险分类和具体命令。选择 `Allow` 才会发送；选择 `Deny`、关闭卡片或等待超时都会拒绝执行。
- 一个 Agent 不能代替另一个 Agent 确认审批；重新授权或撤销后，旧令牌立即失效。
- 主 API 令牌不会交给外部 Agent。授权令牌只对勾选的端口和操作类型有效，并受有效期约束。
- 多个端口共用一个授权时，每次调用都必须明确指定端口，避免 Agent 误操作另一块板卡。
- 接入后，Agent 可以使用串口发送与捕获、读取会话尾部、日志检索、知识检索和 Work Memory 查询等工具；写操作与人工输入、脚本和文件传输共用会话写锁，避免字节交错。

## 使用应用内 Agent 标签页

应用内 Agent 标签页适合直接在 ProbeTerm 中运行 Claude Code、Codex 或自定义 CLI，同时让它只看到一个目标板卡。

1. 先连接目标串口会话。
2. 点击终端顶部的 **Launch AI Agent** 按钮，或选择 `File > New Session…` 后切换到 `Agent` 标签。
3. 选择 **Agent**：`Claude Code`、`Codex` 或 `Custom command`。
4. 选择 **Target board**。列表只包含已连接的串口会话。
5. 设置 **Access**、**Approval**、**Expires (min)** 和可选的 **Working Directory**。自定义命令还需填写命令和参数。
6. 点击 **Launch Agent**。

ProbeTerm 会打开一个本地 PTY 标签页，启动所选 Agent，并为它注入只覆盖目标板卡的临时 MCP 附件。审批提示会直接出现在标签页中。关闭标签页、Agent 退出或应用关闭时，临时附件会自动撤销。

## 使用 Ask AI、Knowledge 和 Work Memory

### 配置本地 AI

1. 打开 `Settings > AI & MCP > Local AI`。
2. 选择 **Runtime**：
   - `Ollama`：默认地址 `http://127.0.0.1:11434`。
   - `llama.cpp / LM Studio`：填写 OpenAI 兼容的本机地址，例如 `http://127.0.0.1:8080`。
3. 点击 **Refresh models**。Ollama 可直接拉取模型；GGUF 模型库支持通过 URL 下载或导入本地 `.gguf` 文件，URL 下载可填写 SHA-256 校验值。
4. 选择默认模型，并按需要调整上下文长度。

模型地址只接受本机回环地址。终端内容和知识文档不会发送到所选本地模型运行时之外的服务。Ask AI 使用本地模型，不会调用 Agents 中的外部 Agent。

### 使用 Ask AI

1. 打开 Assistant 的 **Ask AI**。
2. 在顶部选择 **Target port**。选择 `Follow active terminal` 时跟随当前活动终端，也可以固定到另一个已连接端口。
3. 勾选或取消 **Recent log** 和 **Knowledge**。关闭后，相应上下文不会进入提示词。
4. 在输入框提问，按 `Ctrl+Enter` 发送。
5. 回答中会列出使用的本地来源文件和行号，并可给出建议命令。命令按钮只有在你确认后才会发送到所选端口；危险命令还会再次确认。多行命令拼接或发送中断时，可以继续发送剩余行。

### 管理 Knowledge

在 Assistant 的 **Knowledge** 视图中：

- 点击 **Import documents…** 导入 PDF、DOCX、Markdown、TXT、SVD、XML、RST 或日志文本。
- 导入后可在搜索框输入寄存器名、信号名、AT 命令或错误关键词，本地检索并查看匹配行号。
- **Open folder** 打开知识库目录；**Refresh** 重新加载文档列表。

Knowledge 文档和下载的 GGUF 模型属于用户数据，不参与运行期自动清理，需要手动删除。

### 使用 Work Memory

Work Memory 按板卡保存归一化时间线，包括设备输出、人工输入、Agent 输入、连接、复位和故障事件。它与无损捕获分开：暂停 Work Memory 不会停止终端捕获。

事件以结构化 JSONL 保存，同时按天生成紧凑、grep 友好的 `.log` 文件；更早的日期会压缩成 `.log.gz`。本地 Agent 会收到不超过 400 字符的当天文件指针，直接用 `grep` / `zgrep` 查询，不需要把整份历史放进上下文；远程 Agent 无法读取本机文件，因此继续使用 `work_memory_search`、`work_memory_context` 和 `work_memory_day` 等结构化工具。密码、隐藏输入和常见令牌会在写入前脱敏，文件和归档保持私有权限。

![Work Memory 界面](docs/images/usage/work-memory.png)

在 Assistant 的 **Memory** 视图中可以：

- 选择板卡，按关键词搜索，并过滤来源、日期和事件类型。
- 查看上下文，切换按天生成的紧凑 `.log` 文本。
- **Pause / Resume** 暂停或恢复记录（不停止捕获）。
- **Rename / Identity…** 修改显示名称和板卡身份。
- **Export** 导出 JSON Lines，**Open folder** 打开存储目录。
- **Clear…** 清除该板卡的 Work Memory 事件；原始捕获和审计日志不会被删除。

Work Memory 使用独立的保留策略，默认保留 90 天，单板默认 1 GiB、全局 5 GiB；超出配额时按完整日期包删除最旧记录。它不参与运行期日志的 30 天自动清理。

## 串口调试常用能力

### 多会话和分屏

新建的串口、ADB、SSH、Telnet、RDP 和本地会话会成为标签页。终端支持左右分屏、上下分屏和 2×2 网格，最多可同时显示 4 个窗格。会话较多时，标题栏会把其余会话折叠到 `All sessions` 入口。

### 无损捕获

1. 打开侧边栏的 **Session Controls**。
2. 在目标会话卡片中点击 **Start Capture**。
3. 调试完成后点击 **Stop Capture**。

捕获会直接写盘，不依赖终端滚动缓冲区。目录内通常包含：

- `raw.bin`：收到的原始字节，可能包含 NUL、非 UTF-8 数据和 ANSI 控制序列。
- `recording.log`：清理控制序列后的可读文本副本。
- `meta.json`：起止时间、统计、停止原因和重连记录。

串口在录制中断开时，ProbeTerm 会等待设备重新出现，并继续写入同一文件。`Settings > Capture Recording` 可设置单文件上限，默认 512 MB，范围 16 MB 到 4 GB。

### Problems、Log Monitor、AI Trace 和 Log Shield

- **Problems**：按内置失败模式扫描日志，并保留上下文。
- **Log Monitor**：监视自定义关键词或正则表达式，在终端右侧标记命中位置，并可生成报告。
- **Filter**：对终端输出做包含、排除、短语、AND 和正则过滤。
- **AI Trace**：记录外部 Agent 发送到串口的命令；设备回显留在终端中，所有写入还会记录到脱敏的 `audit/audit.jsonl`。
- **Log Shield**：检测到 `vi`、`less` 等全屏程序进入备用屏幕时，暂时隔离带内核时间戳、syslog 或无线驱动字段的日志行，退出全屏后再补回。它只影响显示，不影响采集和录制。

### Auto Reply

`Settings > Terminal > Auto Reply` 可以配置提示符匹配规则和回复选项。规则可以只提供选择、自动发送，或保留为终端内动画提示。使用方向键选择，用 `Enter` 发送；关闭规则后不再触发。Auto Reply 的回复不会写入终端记录。

## 工作区恢复与数据清理

### 工作区恢复

在 `Settings > Connection > Workspace Recovery` 选择启动策略：

- `Ask next time`：启动时询问。
- `Reconnect automatically`：自动重连上次打开的终端目标。
- `Do not restore`：关闭恢复。

恢复会保存终端目标、顺序、分屏、活动会话和最近日志尾部。密码不会保存；SSH、Telnet 等远程会话会停在认证阶段，不会伪造登录。持续输出的串口会定期刷新恢复快照。

### 数据目录和自动清理

`Settings > Advanced > Data Directory` 显示当前数据目录、运行产物目录和各分类占用，并提供：

- **Open Data Directory** / **Open Exports** / **Open Captures**。
- **Refresh Usage**：刷新空间统计。
- **Clean Up Now**：立即执行清理策略。

默认策略：

- 日志、会话输出、报告、capture 和录制保留 30 天。
- 运行期产物总量超过 1 GB 时，优先清理最旧的条目。
- 配置备份只保留最近 10 份。
- 临时暂存和未完成的模型下载超过 24 小时会被清理。
- WebView 缓存超过 256 MB 时，在下次启动、WebView 尚未运行前清理，并保留 Local Storage 和恢复快照。
- 正在录制或正在捕获的内容不会被删除。导出的文件、下载的模型、知识库和 Work Memory 不在自动清理范围内。

Windows 便携版目录中存在 `ProbeTerm.portable` 时，配置、WebView 数据、日志、捕获和临时文件都放在 `<程序目录>/data`。删除整个解压目录即可清理便携版数据。Linux 上可使用 `PROBEX_DATA_DIR`、`PROBEX_WORKSPACE_DIR` 和 `PROBEX_OUTPUT_DIR` 覆盖默认路径。

## 检查并安装应用更新

![关于 ProbeTerm 与检查更新](docs/images/usage/about-update.png)

1. 选择 `Help > Check for Updates…`。
2. ProbeTerm 从 GitHub Releases 读取签名更新清单 `latest.json`。当前版本为最新版时会显示当前版本已是最新（例如 `ProbeTerm v1.0.2 is up to date.`）。
3. 有新版本时，About 页面和启动后的更新提示卡片会显示版本、发布说明和 **Update now**。
4. 点击 **Update now** 并确认。应用会显示下载进度，验证安装包签名，然后启动安装并重启。

更新包使用 Tauri 签名校验，且签名绑定版本号。网络不可用或清单暂时缺失时，检查更新可能提示失败，或退回到 GitHub Release 页面通知；此时可打开发布页手动下载安装包。关闭窗口前，正在运行的会话和录制会停止，建议先完成当前调试任务。

## 常见问题

**串口列表为空。** 检查驱动、权限和端口占用；Linux 下确认用户属于 `dialout`，必要时重新登录。也可以运行 `probeterm list --json` 验证系统看到的端口。

**外部 Agent 无法连接。** 先确认授权未过期、对应会话仍然连接、Agent 能访问交接文本中的回环地址。远程 Linux Agent 还要确认 SSH 会话保持在连接状态，并检查 `sshd` 是否允许 TCP 转发。

**Agent 命令没有发出。** 查看终端或 **AI Trace** 中的审批卡片。危险命令需要人工批准；拒绝、超时、撤销授权或会话断开都会让命令不发送。

**Ask AI 提示没有可用模型。** 打开 `Settings > AI & MCP > Local AI`，确认 Ollama 或 llama.cpp / LM Studio 正在运行、地址是本机回环地址、已拉取或导入至少一个模型，然后刷新模型列表。

**RDP 无法连接。** 检查主机、端口、凭据、网络和认证方式。若外层客户端失败，安装或更新 `mstsc`、`xfreerdp` 或 `remmina`，或取消 **Use external client** 使用内嵌画布。

**应用内 Agent 没有启动。** 确认 Claude Code、Codex 或自定义命令在系统中可执行，并在 `New Session > Agent` 中选择正确的命令和目标板卡。自定义命令不会经过 shell 展开，参数需分别填写。

**应用更新失败。** 检查能否访问 GitHub Releases，并确认系统时间和 TLS 证书有效。离线环境请从 Releases 手动下载对应平台安装包。

## 相关文档

- [主 README](README.md)：项目能力、架构、从源码构建和数据路径。
- [English User Guide](USAGE.en.md): the English version of this guide.
- [Releases](../../releases)：安装包、便携版、签名清单和校验文件。
