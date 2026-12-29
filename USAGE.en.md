# ProbeTerm User Guide

[English](USAGE.en.md) | [简体中文](USAGE.md) | [Back to Main README](README.en.md) | [Download](../../releases)

![ProbeTerm workbench with external agent authorization](docs/images/usage/overview-and-agent-access.png)

This guide is for readers who have installed ProbeTerm and want to use it for serial debugging, log analysis and agent-assisted workflows. It follows the main operations in order and explains external-agent authorization, in-app agent tabs, local AI, Work Memory, workspace recovery, storage cleanup and in-app updates.

Screenshots use the English interface. The same controls appear in Simplified Chinese when the UI language is switched.

## Contents

- [Before You Start](#before-you-start)
- [Workbench Overview](#workbench-overview)
- [Open a Terminal Session](#open-a-terminal-session)
- [Connect an External Agent](#connect-an-external-agent)
- [Use an In-App Agent Tab](#use-an-in-app-agent-tab)
- [Use Ask AI, Knowledge and Work Memory](#use-ask-ai-knowledge-and-work-memory)
- [Common Serial Debugging Features](#common-serial-debugging-features)
- [Workspace Recovery and Storage Cleanup](#workspace-recovery-and-storage-cleanup)
- [Check For and Install Updates](#check-for-and-install-updates)
- [Troubleshooting](#troubleshooting)

## Before You Start

- Windows 10/11 x64 needs Microsoft Edge WebView2 Evergreen Runtime. Linux needs GTK 3, WebKitGTK 4.1 and a graphical session.
- Serial devices need the correct driver and access permissions. On Linux, add the user to the `dialout` group and sign in again before opening a port.
- ADB sessions need Android platform-tools. Remote features such as iPerf3, SSH and FTP/SFTP use the tools installed on this machine.
- In-app agent tabs need Claude Code, Codex or the selected custom agent command available on the local `PATH`.
- Ask AI needs Ollama running locally, or a local OpenAI-compatible `llama.cpp / LM Studio` endpoint. Model endpoints must use a loopback address.

## Workbench Overview

The main window has four areas:

1. **Activity rail and sidebar**: switch among Home, Sessions, Terminal, Explorer, Analysis, Editor, Tools and Settings. The sidebar opens Explorer, Session Controls, Quick Commands, Log Monitor and Auto Reply.
2. **Center workspace**: terminals, log analysis, file transfer, SMS PDU tools, iPerf3, USB Device Tree and the RDP canvas appear here.
3. **Bottom analysis panel**: Problems, Markers, Filter, Events and AI Trace. Narrow windows fold secondary status first while keeping the tabs and panel controls available.
4. **Right ProbeTerm Assistant**: `Ask AI`, `Agents`, `Knowledge` and `Memory`. Open it from `View > Toggle AI Panel` or the panel button in the toolbar.

The command box at the top center opens the command palette with `Ctrl+P`. In a focused Linux terminal, use `Ctrl+Shift+P` so the shortcut does not send a control byte to the device.

## Open a Terminal Session

Select **New Session** on Home, or choose `File > New Session…`.

### Serial

1. Select `Serial` and wait for the port list to refresh.
2. Choose the port, baud rate, data bits, parity, stop bits and line ending. CRLF is selected by default.
3. Enable RTS/CTS or XON/XOFF where the device requires flow control.
4. Click **Connect**.

By default, ProbeTerm drives `DTR/RTS` low after opening a serial port. If that resets the target or enters a download mode, adjust the defaults under `Settings > Connection`. If a Linux serial port is missing, check the driver and `dialout` permission, or run `probeterm list --json` to verify what the system sees.

### ADB, SSH, Telnet and Local Shell

- `ADB`: lists devices reported by `adb devices`, accepts an optional startup command and PTY allocation, and opens an interactive `adb shell` by default.
- `SSH`: accepts the host, port and authentication method, including a password prompt, key file or SSH Agent. You can open the file tree after connecting.
- `Telnet`: accepts the host, port and prompt strings for login, password and command prompt. This is useful for serial servers and older device consoles.
- `Local`: opens a local bash, zsh, sh, cmd, PowerShell, pwsh or WSL tab. Local shells do not create Work Memory boards or serial capture bundles.

### RDP

Choose `File > New RDP Session…`, then select `RDP`:

![New RDP session](docs/images/usage/new-rdp-session.png)

- By default, ProbeTerm paints the remote desktop in an in-app tab with keyboard, mouse, wheel and resize input.
- Selecting **Use external client** launches the native client resolved from the tool manifests, such as `mstsc`, `xfreerdp` or `remmina`. Passwords are not included in the preview command.
- RDP passwords are not saved. Recent entries keep the target, port and username, and reopen the form for the password.
- If a connection fails, check the address, port, credentials, network/VPN and server authentication policy. External-client failures also depend on the client being installed.

## Connect an External Agent

ProbeTerm lets tool-capable agents, including Claude Code, Codex, Gemini CLI and other MCP clients, operate serial sessions already open in the desktop app. The agent does not open the device directly. It reaches ProbeTerm through a short-lived, port-scoped authorization.

### Three Ways to Connect an Agent

| Mode | Use it when | Session and permission model |
|---|---|---|
| Desktop `Agents` authorization | The agent runs on this computer, or reaches a remote Linux host through an SSH reverse tunnel | Reuses open desktop serial sessions; authority is limited by port, access mode and expiry |
| In-app `Agent` tab | You want Claude Code, Codex or a custom agent CLI to run inside ProbeTerm | ProbeTerm injects a temporary MCP attachment scoped to the selected board and revokes it when the tab closes |
| `probeterm mcp` | The agent manages a standalone stdio MCP process and does not need the desktop workbench | The agent owns the process and opens its own serial connections |

### Authorize an Agent on This Computer

1. Open and connect at least one serial session and keep it in the `connected` state.
2. Open ProbeTerm Assistant and switch to **Agents**.
3. Expand **Authorise an external agent**. The right side of the screenshot above shows this form.
4. Tick the serial ports to share. When several ports are selected, add a **Note for the agent**, such as `image A` or `kernel console`. The agent must name the port or session on every call.
5. Configure access:
   - **Access**: `Read-only` can observe and read logs only. `Read + write` can also send commands.
   - **Write approval**: `Dangerous` asks for confirmation only for dangerous commands. `Every write` asks for every write.
   - Keep **Allow this agent to search this board's Work Memory** enabled if the agent should query board history.
6. Set **Agent runs on**, the display name and **Expires after (min)**:
   - Choose `This computer` for a local agent.
   - Choose `Linux server (SSH reverse tunnel)` for an agent on another Linux host and configure the tunnel as described below.
7. Click **Authorise**. Write access asks for confirmation first. ProbeTerm then creates the authorization and copies the short hand-over text to the clipboard.
8. Paste the hand-over text into the agent. Its short setup URL lets the agent read the scoped guide and connect. The URL contains a live token for this authorization: do not put it in a repository, issue tracker or public chat.
9. Optional shortcut: after authorization, use **Connect Claude Code**, **Connect Codex** or the HTTP MCP URL shown in **Agent setup**. The direct registration buttons ask you to confirm the fixed command before changing the client configuration.

### Connect an Agent on a Remote Linux Host

ProbeTerm listens on loopback only. A remote host reaches it through an SSH reverse tunnel. The recommended flow starts with a connected SSH session:

1. Connect to the Linux host from ProbeTerm using the `SSH` session type.
2. Under **Agent runs on**, select `Linux server (SSH reverse tunnel)`.
3. Choose the connected SSH session in **Via SSH session (one-click tunnel)**.
4. Leave **Linux port (loopback)** blank to use the same service port as the local app, or provide a free loopback port on the Linux host.
5. Click **Authorise**. ProbeTerm opens the reverse tunnel over the SSH session and checks `127.0.0.1:<port>/api/health` from the Linux side.
6. Keep that SSH session connected. Closing the SSH session revokes the remote authorization that depends on its tunnel.

If there is no connected SSH session or automatic forwarding is unavailable:

1. Leave the mode at `Manual (run ssh -R ...)`. Fill in **SSH host alias**, or use **Connect to a Linux server…** first.
2. After authorization, run the generated `ssh -R` command. The Linux server must allow TCP forwarding (`AllowTcpForwarding` in `sshd`).
3. Send the hand-over text to the remote agent. Its `127.0.0.1:<Linux port>` requests are forwarded back to ProbeTerm on this machine.

### Register Claude Code, Codex or Another MCP Client

After authorization, **Agent setup** shows the hand-over text and optional registration steps:

- **Connect Claude Code** / **Connect Codex**: confirms and runs the fixed registration command. Restart the client if it does not discover the `probeterm` tools immediately.
- Other MCP clients: add an HTTP MCP server named `probeterm` using the scoped URL, in the form `http://127.0.0.1:<port>/mcp/<token>`. Keep user-level configuration out of project repositories.
- Agents with shell access can also receive the hand-over text directly and follow its guide URL.

`probeterm mcp` is a separate standalone option. `Settings > AI & MCP > MCP Server` shows the resolved command and a configuration snippet. Standalone MCP opens its own serial connections and does not reuse sessions already open in the desktop UI.

### Manage Authorised Agents

Each row in **Authorised agents** shows the port scope, calls, remaining lifetime and tunnel state:

- **Ports**: add or remove ports in place. The token, MCP URL and external link stay the same, and the refreshed hand-over lists the new ports.
- Access selector: switch between read-only and read + write without replacing the token.
- **Setup**: show and copy the current hand-over text again.
- **Extend**: renew for the configured number of minutes from now. The agent keeps its link and needs no new hand-over.
- **Revoke** / **Revoke all**: invalidate access immediately. Work Memory history remains available.

### Approval and Security Behavior

- Every write sent by an external agent appears in the terminal and **AI Trace**, and is recorded in the redacted audit log at `audit/audit.jsonl`.
- A dangerous command pauses for confirmation. The card shows the agent, target port, risk category and exact command. Only **Allow** sends it. **Deny**, closing the card or a timeout rejects it.
- A different agent cannot approve the request. A revoked or expired token stops working immediately.
- External agents never receive the main API token. Their token is limited to the selected ports, access mode and expiry.
- A multi-port authorization requires the agent to name the port or session on every call, preventing commands from drifting to another board.
- Once connected, the agent can use serial send and capture, session-tail reads, log search, knowledge search and Work Memory tools. Writes share the per-session write lock with human input, scripts and file transfers, preventing interleaved bytes.

## Use an In-App Agent Tab

An in-app agent tab runs Claude Code, Codex or a custom CLI directly inside ProbeTerm while limiting it to one connected board.

1. Connect the target serial session.
2. Click **Launch AI Agent** in the terminal header, or choose `File > New Session…` and select the `Agent` tab.
3. Choose **Agent**: `Claude Code`, `Codex` or `Custom command`.
4. Choose **Target board**. Only connected serial sessions are listed.
5. Set **Access**, **Approval**, **Expires (min)** and an optional **Working Directory**. A custom agent also needs its command and arguments.
6. Click **Launch Agent**.

ProbeTerm opens a local PTY tab, runs the selected agent and injects a temporary MCP attachment scoped only to the target board. Approval prompts appear inside the tab. Closing the tab, the agent exiting, or closing ProbeTerm revokes the attachment.

## Use Ask AI, Knowledge and Work Memory

### Configure Local AI

1. Open `Settings > AI & MCP > Local AI`.
2. Choose **Runtime**:
   - `Ollama` uses `http://127.0.0.1:11434` by default.
   - `llama.cpp / LM Studio` accepts an OpenAI-compatible local address, for example `http://127.0.0.1:8080`.
3. Click **Refresh models**. Ollama can pull models directly. The GGUF library can download from a URL or import a local `.gguf` file; URL downloads accept an optional SHA-256 checksum.
4. Choose the default model and adjust the context length if needed.

Model endpoints are restricted to loopback addresses. Terminal content and knowledge documents stay within the selected local model runtime. Ask AI uses that local model and does not invoke external agents from `Agents`.

### Use Ask AI

1. Open **Ask AI** in Assistant.
2. Choose **Target port**. `Follow active terminal` tracks the active terminal; you can also pin a question to another connected port.
3. Leave or clear **Recent log** and **Knowledge** for the context to include.
4. Type a question and press `Ctrl+Enter`.

Answers cite local source files and line numbers and can propose commands. A suggested command is sent to the selected port only after confirmation; dangerous commands require a second confirmation. If a multi-line send is interrupted, the remaining lines can be resumed without duplicating completed lines.

### Manage Knowledge

In Assistant's **Knowledge** view:

- **Import documents…** adds PDF, DOCX, Markdown, TXT, SVD, XML, RST and log text.
- Search by register name, signal name, AT command or failure keyword. Matching excerpts show their source and line number.
- **Open folder** opens the knowledge directory, and **Refresh** reloads the document list.

Knowledge documents and downloaded GGUF models are user data. They are excluded from automatic runtime cleanup and must be removed manually.

### Use Work Memory

Work Memory keeps a normalised per-board timeline of device output, human input, agent input, connections, resets and failures. It is separate from lossless capture: pausing Work Memory does not stop session capture.

Events are stored as structured JSONL together with compact, grep-friendly daily `.log` files; older days are compressed to `.log.gz`. A local agent receives a short pointer (at most 400 characters) to the current day file and uses `grep` / `zgrep` directly instead of loading the whole history into context. Remote agents cannot read local files, so they keep the structured `work_memory_search`, `work_memory_context` and `work_memory_day` tools. Passwords, hidden input and common tokens are redacted before writing, and files and archives keep private permissions.

![Work Memory](docs/images/usage/work-memory.png)

In Assistant's **Memory** view you can:

- Choose a board, search by keyword, and filter by source, date and event type.
- Read events in context and generate the compact per-day `.log` view.
- Use **Pause / Resume** without stopping capture.
- Use **Rename / Identity…** to change the display name or board identity.
- **Export** JSON Lines or **Open folder** to inspect the stored data.
- Use **Clear…** to remove the selected board's Work Memory events. Raw captures and audit logs remain.

Work Memory has its own retention policy: 90 days, a 1 GiB default per board and a 5 GiB global budget. When the quota is exceeded, the oldest complete day bundles are removed. It is not part of the 30-day runtime-artifact cleanup.

## Common Serial Debugging Features

### Multiple Sessions and Split Views

Serial, ADB, SSH, Telnet, RDP and local sessions open as tabs. Terminals support side-by-side, stacked and 2x2 grid splits with up to four visible panes. When more sessions are open, the header folds the rest into the `All sessions` entry.

### Lossless Capture

1. Open **Session Controls** in the sidebar.
2. Click **Start Capture** on the target session.
3. Click **Stop Capture** when the debug run finishes.

Capture writes received bytes directly to disk and does not read the terminal scrollback. A capture directory normally contains:

- `raw.bin`: exact received bytes, including NULs, non-UTF-8 data and ANSI controls.
- `recording.log`: readable copy with terminal controls removed and newlines normalised.
- `meta.json`: start and stop times, totals, stop reason and reconnect entries.

If the serial port drops while recording, ProbeTerm waits for the device to return and resumes the same capture. `Settings > Capture Recording` sets the per-file ceiling, 512 MB by default and 16 MB to 4 GB.

### Problems, Log Monitor, AI Trace and Log Shield

- **Problems** scans for built-in failure patterns and keeps context.
- **Log Monitor** watches custom keywords or regular expressions, places markers in the terminal rail and can write reports.
- **Filter** supports include terms, exclusions, phrases, AND terms and regular expressions.
- **AI Trace** records commands written by external agents to a port. Device replies stay in the terminal, and every write is also recorded in the redacted `audit/audit.jsonl` log.
- **Log Shield** holds back lines carrying kernel timestamps, syslog markers or wireless-driver fields while a full-screen program such as `vi` or `less` owns the alternate screen, then replays recent lines after exit. The raw capture and recordings are not changed.

### Auto Reply

`Settings > Terminal > Auto Reply` configures prompt patterns and reply rules. A rule can present choices, send a reply automatically or keep an animated inline hint in the terminal. Use Up/Down to choose and Enter to send. Turning the rule off stops matching it. The reply itself is not added to the terminal transcript.

## Workspace Recovery and Storage Cleanup

### Workspace Recovery

Choose a startup policy under `Settings > Connection > Workspace Recovery`:

- `Ask next time` asks on startup.
- `Reconnect automatically` reopens the saved terminal targets.
- `Do not restore` disables recovery.

Recovery stores terminal targets, order, split panes, the active session and recent log tails. Passwords are never saved; SSH and Telnet sessions pause at authentication. A continuously streaming serial port refreshes its recovery snapshot periodically.

### Data Directory and Automatic Cleanup

`Settings > Advanced > Data Directory` shows the configured data and output directories, usage by category and these actions:

- **Open Data Directory**, **Open Exports** and **Open Captures**.
- **Refresh Usage** to update the breakdown.
- **Clean Up Now** to run the cleanup policy immediately.

Default policy:

- Logs, session output, reports, captures and recordings are kept for 30 days.
- Once runtime artifacts exceed 1 GB, the oldest entries are removed first.
- The newest 10 configuration backups are kept.
- Temporary staging files and unfinished model downloads are removed after 24 hours.
- When the WebView cache exceeds 256 MB, cache folders are trimmed before WebView starts on the next launch. Local Storage and the recovery snapshot are preserved.
- Active captures and recordings are protected. Explicit exports, downloaded models, knowledge files and Work Memory are outside automatic cleanup.

When `ProbeTerm.portable` is present beside a Windows portable executable, profiles, WebView data, logs, captures and temporary files go under `<app dir>/data`. Delete the extracted directory to remove the portable app and its data. On Linux, `PROBEX_DATA_DIR`, `PROBEX_WORKSPACE_DIR` and `PROBEX_OUTPUT_DIR` override the default paths.

## Check For and Install Updates

![About ProbeTerm and update check](docs/images/usage/about-update.png)

1. Choose `Help > Check for Updates…`.
2. ProbeTerm reads the signed updater manifest `latest.json` from GitHub Releases. When no newer version exists, About reports that the current version is up to date, for example `ProbeTerm v1.0.1 is up to date.`
3. When a newer release exists, About and the startup update notice show its version, release notes and **Update now**.
4. Confirm **Update now**. ProbeTerm shows download progress, verifies the package signature, launches the installer and restarts the application.

Updater packages are Tauri-signed and the signature is bound to the release version. If the network is unavailable or the manifest cannot be read, the check may fail or fall back to a GitHub release-page notice. The release page still allows a manual download. Running sessions and recordings stop while the application closes to install an update.

## Troubleshooting

**No serial ports are listed.** Check the driver, permissions and whether another program owns the port. On Linux, verify that the user is in `dialout` and sign in again. Run `probeterm list --json` to see the system port list.

**An external agent cannot connect.** Confirm that the authorization has not expired, the target serial session is still connected and the agent can reach the loopback address in the hand-over text. For a remote Linux agent, keep the SSH session open and check that `sshd` allows TCP forwarding.

**An agent command was not sent.** Check the terminal and **AI Trace** for the approval card. Dangerous commands require human approval; denial, timeout, revocation or a disconnected session prevents the write.

**Ask AI says no model is available.** Open `Settings > AI & MCP > Local AI`, confirm that Ollama or llama.cpp / LM Studio is running on a loopback address, pull or import at least one model and refresh the model list.

**RDP fails.** Check the host, port, credentials, network and authentication method. If the external client fails, install or update `mstsc`, `xfreerdp` or `remmina`, or clear **Use external client** to use the embedded canvas.

**An in-app agent does not start.** Confirm that Claude Code, Codex or the custom command is executable on the local machine and that `New Session > Agent` selects the correct command and target board. A custom command is not expanded by a shell; provide the command and arguments separately.

**An application update fails.** Check access to GitHub Releases and confirm that system time and TLS certificates are valid. On an offline machine, download the matching installer from Releases manually.

## Related Documentation

- [Main README](README.en.md): capabilities, architecture, source builds and data locations.
- [中文使用指南](USAGE.md): the Chinese version of this guide.
- [Releases](../../releases): installers, portable build, signed manifest and checksum files.
