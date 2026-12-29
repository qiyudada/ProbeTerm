# ProbeTerm

[简体中文](README.md) | English

<p align="center">
  <img src="app/desktop-tauri/src/assets/app-icon.png" width="96" alt="ProbeTerm icon">
</p>

![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux-blue)
![Rust](https://img.shields.io/badge/Rust-stable-orange)
![Tauri](https://img.shields.io/badge/Tauri-2-24c8db)
![License](https://img.shields.io/badge/license-MIT-green)

[Download](../../releases) | [Capabilities](#capabilities) | [User Guide](USAGE.en.md) | [Quick Start](#quick-start) | [AI and Agents](#ai-and-agents) | [Architecture](#architecture) | [Build from Source](#build-from-source) | [Project Layout](#project-layout)

ProbeTerm is a desktop serial workbench for modules, embedded devices and debugging labs. It combines multi-session terminals, lossless capture, USB device discovery, log analysis, a local AI knowledge base and MCP agent access in one application, with matching command-line and headless modes.

The desktop app uses **Tauri 2 + Rust Core + native WebView + xterm.js**. Device access, session management, capture, persistence and authorization run in Rust. Python, Node.js and Electron are not required at runtime.

## Capabilities

- **Multi-protocol workbench**: serial, ADB shell, SSH, SFTP, Telnet, FTP and RDP sessions in one window, with side-by-side, stacked and 2x2 grid terminal splits.
- **Evidence-oriented capture**: raw bytes are written independently with `raw.bin`, `lines.jsonl`, `meta.json` and SHA-256. A busy UI may drop display frames without losing captured data.
- **Devices and logs**: enumerate serial ports and the USB device tree, inspect interfaces, drivers and likely device roles, scan failure patterns, track keywords, run Observe assertions, pack context and export reports.
- **Local AI and knowledge**: Ask AI uses Ollama or a local llama.cpp / LM Studio endpoint, supports GGUF models and retrieves cited context from PDF, DOCX, Markdown, TXT, SVD, XML, RST and log files.
- **AI agent access**: scoped tokens, expiry and human approval for external agents, with dangerous-only or every-write approval policies. Register Claude Code and Codex from the Assistant and let attachments query history only for their authorized boards.
- **In-app agent tabs**: run Claude Code, Codex or a custom agent CLI in a local PTY tab. Launching from a serial board injects an MCP attachment scoped only to that board; closing the tab or exiting the agent revokes it.
- **Work Memory**: per-board device output, human and agent input, connection, reset and failure events. Day files are grep-friendly `.log` text; local agents get a short pointer and grep them, while remote agents use structured search, context and day tools.
- **Remote and automation**: SSH reverse tunnels, iPerf3, SMS PDU encoding and decoding, FTP/SFTP transfer, X/Y/ZMODEM serial file sending, plus the `probeterm` CLI and headless `serve` / `mcp` modes.
- **Desktop experience**: English and Simplified Chinese UI, workspace recovery, light and dark themes, and signed in-app updates.

## Quick Start

### Download

Download the Windows 10/11 x64 or Linux x86_64 installer from [Releases](../../releases). Windows targets need WebView2 Runtime. Linux targets need GTK 3, WebKitGTK 4.1 and a graphical session. After installation, see the [ProbeTerm User Guide](USAGE.en.md) for complete workflows, screenshots and feature walkthroughs.

### Run from source

```bash
cargo run -p probex-desktop
```

Create a serial or SSH session from the home screen. ProbeTerm drives `DTR/RTS` low after opening a serial port by default; this can be changed in the connection settings. The **ADB** tab in New Session lists devices reported by `adb devices` and can open an interactive `adb shell`; Android platform-tools must be installed.

### Command line and headless modes

```bash
cargo run -p probex-cli -- list --json       # serial ports and USB roles
cargo run -p probex-cli -- usb --json        # USB device tree
cargo run -p probex-cli -- send /dev/ttyUSB0 AT
cargo run -p probex-cli -- monitor /dev/ttyUSB0 -b 115200
cargo run -p probex-cli -- sms pdu decode <PDU> --json
cargo run -p probex-cli -- --help
```

On Windows, replace `/dev/ttyUSB0` with the actual port, for example `COM3`. Debug builds place the executables at `target/debug/probeterm` and `target/debug/ProbeTerm`; release builds place them under `target/release/`.

Headless modes:

```bash
probeterm serve    # local API on 127.0.0.1 by default; API token required
probeterm mcp      # stdio MCP server
probeterm version
```

`probex` remains available as a compatibility CLI entry point.

## AI and Agents

For illustrated steps covering external-agent authorization, remote SSH tunnels, Claude Code / Codex registration and hand-over, see [Connect an External Agent](USAGE.en.md#connect-an-external-agent) in the user guide.

### Local AI and knowledge

The desktop **ProbeTerm Assistant** has four views: `Ask AI / Agents / Knowledge / Memory`. Ask AI uses a local model and does not invoke an external agent.

1. In **Settings > AI & MCP > Local AI**, select Ollama or a loopback OpenAI-compatible `llama.cpp / LM Studio` endpoint.
2. Pull an Ollama model, or download from a URL or import a local `.gguf` file in the GGUF library. URL downloads support an optional SHA-256 checksum.
3. Import datasheets, pinmux tables, register maps or SDK notes into **Knowledge**. PDF, DOCX, Markdown, TXT, SVD, XML, RST and log files are extracted, chunked and searched locally.
4. Ask AI follows the active terminal by default, or you can target any connected port from the top selector. The prompt includes that session's port parameters, recent log and matching knowledge excerpts. Answers cite the source file and line and can offer commands that are sent to the selected port only after you confirm them. Log and knowledge context can be disabled independently above the composer.

Model endpoints are restricted to loopback HTTP. Terminal content and knowledge documents are not sent to services beyond the selected local model runtime.

### External agent access

External agents can use ProbeTerm in two ways:

1. Authorize them in the desktop **ProbeTerm Assistant**. Select the serial ports, read/write access, runtime location and expiry, then copy the generated hand-over text to the agent. The token is scoped to the selected ports and can be renewed or revoked. Use **Ports** on a live authorization to add or remove ports in place; the token, MCP URL and hand-over link stay unchanged.
2. Run `probeterm mcp` as a standalone stdio MCP server. The agent owns the process and its serial connections independently of the desktop UI.

The desktop panel supports multiple ports and can create a reverse tunnel over an existing SSH session to an agent on a Linux host. When more than one port is shared, every call must name a port. Dangerous commands wait for human confirmation and are rejected on timeout. **AI Trace** records only the commands an agent sends to a port; device replies stay in the terminal.

Common tools include `serial_send`, `serial_capture`, `session_info`, `log_grep`, `skill_search` and `work_memory_info`. Local agents use `work_memory_info` for the day-file pointer and grep it directly; remote agents use `work_memory_search`, `work_memory_context` and `work_memory_day`. Desktop-attached agents reuse open sessions and do not take the port away from the terminal.

### In-app agent tabs

Use **New Session > Agent** to choose Claude Code, Codex or a custom command and bind it to a connected serial session. ProbeTerm opens a local PTY tab, creates a temporary MCP attachment scoped only to that board, and shows approval prompts in the tab. Closing the tab stops the agent and revokes the attachment.

## Architecture

```mermaid
flowchart LR
  UI["Tauri WebView UI<br/>React + xterm.js"] --> CORE["Rust Core"]
  CLI["probeterm CLI"] --> CORE
  AGENT["External agent / MCP client"] --> API["Local API + scoped tokens"]
  API --> CORE
  CORE --> DEVICE["Serial / USB / SSH / SFTP / ADB / remote protocols"]
  CORE --> STORE["Capture / Work Memory / profile / audit"]
  CORE --> AI["Local AI / knowledge / llama.cpp"]
```

| Layer | Implementation |
|---|---|
| Desktop UI | Tauri 2, native WebView, React and xterm.js |
| Core services | Rust workspace with domain, device protocols, storage, analysis, runtime, API and MCP |
| Terminals and protocols | Serial, ADB, SSH/SFTP, Telnet, FTP, RDP and X/Y/ZMODEM |
| Local AI | Ollama, llama.cpp / LM Studio, local document extraction and retrieval |
| Agent access | Local API, scoped tokens, stdio MCP and per-board Work Memory |
| Persistence | Profiles, recent sessions, captures, Work Memory and audit logs |

## Usage Details

<details>
<summary><strong>Terminals, connections and Log Shield</strong></summary>

Use the **Command Palette** at the top center to search and run actions, or press `Ctrl+P` (`Cmd+P` on macOS). In a focused Linux terminal, use `Ctrl+Shift+P` to avoid sending a control byte to the device.

Ports identified as AT open the AT command panel on connection; automatic opening can be disabled in Settings. The terminal's **Timestamp** button adds local receive times to new serial lines. It is off by default and remembers your choice; SSH/Telnet output, transmitted data and active session recordings are unaffected.

When a debug UART also carries kernel logs, **Log Shield** is on by default. While a full-screen program such as `vi` or `less` owns the alternate screen, lines with Linux kernel timestamps, syslog markers or wireless-driver telemetry fields are held out of the display so they cannot paint over the editor. The most recent held lines are replayed when the program exits. The shield affects display only; an active session recording and the raw data remain complete. Ordinary shell output is left untouched, and clicking Log Shield turns the behavior off when live interference needs to be seen.

</details>

<details>
<summary><strong>Lossless capture and recording</strong></summary>

**Session Controls** lists every open session with its own **Start Capture**. Opening a session does not create a capture by itself; recording starts only after you choose **Start Capture**. A capture writes each received byte directly to `raw.bin` until **Stop Capture**. It does not read the terminal buffer, so clearing the terminal, trimming scrollback or renumbering lines cannot interrupt or truncate it.

The card shows live line, byte and duration counts. If a serial port drops while recording, for example when a module reboots, the capture waits and resumes into the same file when that port reconnects. **Settings > Capture Recording** sets the per-file ceiling, 512 MB by default and 16 MB to 4 GB; reaching it stops and seals the file automatically so unattended recordings cannot grow without bound.

Files are written under `captures/recordings/` in the output directory, with one `<port>-<timestamp>/` directory per recording, for example `ttyUSB0-20261217-153000/`. Its `raw.bin` holds the exact bytes, which may include NULs, non-UTF-8 data or ANSI controls; `recording.log` is a readable copy with those controls removed, undecodable bytes replaced and newlines normalized. `meta.json` records start and stop times, totals, the stop reason and every disconnect and reconnect. Lossless capture bundle directories use the same port-first prefix. **Open Log** opens that folder, and **Open Captures Folder** opens the parent `captures/` root.

</details>

<details>
<summary><strong>File transfer and serial Editor</strong></summary>

**File Transfer** can reuse the selected SSH session or connect to a manual FTP/SFTP target. Editing the target switches to a manual connection; the SSH Explorer continues to follow the selected terminal. Browse and filter remote files, and watch byte progress when the transfer size is known. Deletion, detected overwrites and unverified upload destinations require confirmation. Listings can become stale, and an interrupted transfer can leave an incomplete destination; check it before retrying. FTP is unencrypted.

**Editor** can edit device files through a serial shell. Return to the shell prompt and exit `vi`, then enter an absolute path such as `/etc/config/wireless`. ProbeTerm reads the file with random framing and SHA-256, edits it locally, checks for device-side changes, writes a verified temporary file in the same directory and atomically replaces the target. Serial commands, markers and upload data stay out of the terminal display, while an active session recording keeps receiving data. The limit is 128 KiB; the device must provide `sha256sum` and BusyBox-compatible `base64 -d`.

SSH Explorer drag and drop works like VS Code: the folder under the pointer is the target (a file row means its folder, blank space means the browsed folder), the whole target region is highlighted, hovering a collapsed folder expands it, and the tree auto-scrolls near its edges. Files and folders dragged in from the OS upload to that target; drags inside the tree move, Ctrl copies, and a folder cannot be dropped into itself. Dragging out to the desktop uses staged copies; if they are not ready yet they are prepared and the next drag out carries them.

</details>

<details>
<summary><strong>Workspace recovery and agent approval</strong></summary>

**Workspace recovery** saves terminal targets, order, split panes, the active session and log tails. Streaming serial output is saved periodically so the latest context survives a close. Startup can ask, reconnect automatically or disable recovery; remote authentication is never fabricated. The policy lives under **Settings > Connection > Workspace Recovery**.

External agent approval supports dangerous-only or every-write policies. Human input, scripts, file transfers and agent commands share one per-session write lock, preventing interleaved bytes. Agent writes are recorded in the audit log with sensitive parameters redacted. Dangerous commands are rejected after the approval timeout.

</details>

## Build from Source

ProbeTerm is source-first. The repository contains source code, build configuration and static frontend assets, but not `target/`, installers or locally built executables. Prebuilt binaries should be published as GitHub Release assets together with SHA-256 checksums. Installers must be built natively on their target operating system; Tauri still requires separate Windows and Linux packaging environments.

### Build requirements

| Target | Required on the build machine |
|---|---|
| CLI, local API and MCP server | Stable Rust |
| Desktop app, portable build and installers | Stable Rust, Node.js LTS with npm, and the platform-specific Tauri system dependencies |

Rust and Node.js are not required on the target machine after building. Windows targets need WebView2 Runtime. Linux targets need GTK 3, WebKitGTK 4.1 and a graphical session.

### CLI and headless build only

This path does not require Node.js or the desktop Tauri dependencies:

```bash
cargo build --release -p probex-cli --locked
```

The executable is written to `target/release/probeterm`, or `target\release\probeterm.exe` on Windows. It provides the headless `list`, `usb`, `send`, `monitor`, `serve` and `mcp` commands. The desktop `ProbeTerm.exe` contains the same headless commands, so Windows desktop packages do not need to include the standalone `probeterm.exe`.

### Linux desktop app

The following packages apply to Ubuntu 22.04 and 24.04. Install the compiler, WebKitGTK, GTK and other system libraries first:

```bash
sudo apt update
sudo apt install -y build-essential curl wget file libwebkit2gtk-4.1-dev \
  libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libssl-dev \
  libudev-dev libxdo-dev
```

Run the development build from the repository root:

```bash
cargo run -p probex-desktop
```

Create a release executable without an installer:

```bash
cd app/desktop-tauri
npm ci
npm run build:portable
```

The executable is `target/release/ProbeTerm`. To build a Debian package and an AppImage:

```bash
npm run build
```

Bundles are written under `target/release/bundle/deb/` and `target/release/bundle/appimage/`. Tauri's AppImage tooling may download extra components on the first build. A headless host can compile the app but cannot open the desktop window; use `ProbeTerm serve`, `ProbeTerm mcp` or build the standalone `probeterm` CLI there.

On other Linux distributions, install the matching development packages for GTK 3, WebKitGTK 4.1, AppIndicator, librsvg, OpenSSL, udev and xdotool. Package names vary by distribution.

### Windows desktop app

Use 64-bit Windows 10/11 with the MSVC toolchain:

1. Install [Rust stable](https://rustup.rs/) and select the MSVC host: `rustup default stable-x86_64-pc-windows-msvc`.
2. Install Visual Studio 2022 Build Tools with **Desktop development with C++** and the Windows 10/11 SDK. This workload supplies the linker, C++ runtime and SDK.
3. Install Node.js LTS, then run the following from the repository root in PowerShell:

```powershell
cd app\desktop-tauri
npm ci
```

Build the release executable without an installer:

```powershell
npm run build:portable
```

The main artifact is `target\release\ProbeTerm.exe`. Run it without arguments to open the desktop workbench, or with a CLI subcommand for headless operation. `npm run build:portable` writes a `ProbeTerm.portable` marker beside the artifact so a local build runs in portable mode; the published portable zip includes the same marker. In portable mode, profiles, WebView2 data, logs, captures and temporary files stay under `<app dir>/data`; deleting the whole extracted folder removes them. When distributing the portable build, keep any runtime files generated next to it; if `WebView2Loader.dll` or a similar dependency is present, package it with the executable. The Windows portable package should contain only `ProbeTerm.exe`, `ProbeTerm.portable` and its runtime dependencies. Do not add the standalone `probeterm.exe` alongside it: Windows filenames are case-insensitive, so the two names collide and extraction reports that the file already exists.

Build the NSIS installer with:

```powershell
npm run build
```

The installer is written under `target\release\bundle\nsis\`. The bundle configuration uses a WebView2 bootstrapper when the runtime is absent, so the target machine needs access to Microsoft's download service unless the Evergreen Runtime is installed offline in advance. If `link.exe` cannot be found, reopen Visual Studio Developer PowerShell or verify that the C++ workload and Windows SDK are installed.

During uninstall, ticking **Delete app data** also removes `%LOCALAPPDATA%\probeX`; leaving it unticked preserves user configuration. The uninstaller does not remove project or user-workspace `.probeX/` and `output/` folders, so project material is not deleted by accident.

### Release checks

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked

cd app/desktop-tauri
npm ci
npm test
```

Check both Linux and Windows artifacts and launch the desktop app on each target system before publishing. Generate checksums for any distributed binaries:

```bash
sha256sum target/release/ProbeTerm
```

On PowerShell, use `Get-FileHash target\release\ProbeTerm.exe -Algorithm SHA256`.

### In-app update signing

The updater public key is embedded in `tauri.conf.json`, so release builds must receive the matching private key through the GitHub Secret `TAURI_SIGNING_PRIVATE_KEY`:

```bash
gh secret set TAURI_SIGNING_PRIVATE_KEY < ~/.tauri/probex-updater.key
```

Back up the private key and keep it secret. Replacing it prevents already-published versions from verifying future updates. Pushing a `v*` tag triggers the release workflow, which publishes the NSIS installer, AppImage, `.deb`, their `.sig` files and `latest.json`. Confirm that the signing key and password are configured before creating the tag.

## Data Locations

| Content | Default location |
|---|---|
| Profile, recent sessions, API token, MCP grants, audit log and WebView2 data | `%LOCALAPPDATA%\probeX` on Windows (including `webview/`); `~/.probeX` on Linux (compatibility path) |
| Portable mode | A writable `ProbeTerm.portable` next to the executable stores all app data, workspace output and temporary files in `<app dir>/data` |
| Workspace (quick commands, knowledge, tool manifests) | Project `.probeX/`, otherwise `~/.probeX/` (compatibility path) |
| Output (logs, captures, reports, backups) | Project `output/`, otherwise `~/.probeX/output/` |

The following environment variables override the defaults:

- `PROBEX_DATA_DIR`: user data.
- `PROBEX_WORKSPACE_DIR`: workspace files.
- `PROBEX_OUTPUT_DIR`: output artifacts.

Housekeeping runs at startup and while the app stays open: logs, session output, reports, captures and recordings are retained for 30 days, and the oldest entries are removed once runtime artifacts exceed 1 GB. Configuration backups keep the newest 10 files, while temporary staging and abandoned model downloads are removed after 24 hours. When WebView's cache exceeds 256 MB, cache folders are trimmed on the next startup before the WebView opens, while Local Storage and the workspace-recovery snapshot are preserved. Active captures and recordings are never deleted. Explicit exports, downloaded models, knowledge files and Work Memory are outside this cleanup path (Work Memory keeps its own 90-day / 5 GB quota). The Data Directory card in Settings shows the breakdown and provides a **Clean Up Now** action.

Built-in knowledge and tool manifests are compiled into the application; files with the same relative path in the workspace take precedence. `output/`, `target/`, `node_modules/` and cache directories are local artifacts and must not be committed.

## Security

- The local API listens on loopback by default and requires a token, except for health checks.
- External agents receive expiring, revocable tokens scoped to selected ports; the master token cannot be used in agent links.
- The Rust core intercepts dangerous commands and waits for approval; timeout rejects them.
- Human input, scripts, file transfers and agent commands share one per-session write lock.
- Agent writes are recorded in the audit log with sensitive parameters redacted.
- Raw serial bytes are written by a dedicated capture thread and verified with SHA-256.

## Project Layout

```text
crates/
  probex-domain      domain models, errors, events and session data
  probex-device      serial, USB, SSH/SFTP/FTP/Telnet/RDP and transfer protocols
  probex-storage     paths, profiles, tokens, captures and audit persistence
  probex-analysis    log analysis, failure patterns, Observe, SMS and knowledge
  probex-iperf       iPerf3 arguments, parsing, analysis and reports
  probex-runtime     sessions, events, write locks, approvals and agent grants
  probex-api         shared Tauri IPC/local HTTP API and WebSocket
  probex-mcp         MCP tools and the stdio server
  probex-cli         `probeterm` CLI and compatibility `probex` entry point
app/desktop-tauri/   Tauri shell, HTML/CSS/JS workbench and frontend tests
assets/              knowledge and tool manifests compiled into the application
```

## Development and Testing

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked

cd app/desktop-tauri
npm ci
npm test
```

Some integration tests have optional prerequisites: serial tests prefer `socat` virtual ports, SFTP tests need a local `sshd`, and ZMODEM tests need `lrzsz`. When a prerequisite is absent, the relevant test is skipped or explains the missing prerequisite.

## Troubleshooting

**The serial port cannot be opened.** Make sure no vendor tool, terminal or second ProbeTerm instance owns it. Use Device Manager for the actual `COM` port on Windows, or `probeterm list --json` on Linux.

**Opening a port resets the device.** Changes on `DTR/RTS` can reset a board or enter download mode. Adjust the control lines in the connection settings and test against a device already in the intended mode.

**The Linux app opens no window.** Check WebKit/GTK dependencies and `DISPLAY` or `WAYLAND_DISPLAY`; use the CLI or `probeterm serve` on headless hosts.

**An external agent cannot connect.** Check the grant expiry and the port scope. For a reverse SSH tunnel, also make sure the SSH session is active and the server allows TCP forwarding.

**The Windows window is blank.** Install or repair Microsoft Edge WebView2 Evergreen Runtime, then restart ProbeTerm.

## Compatibility

The `probex` CLI entry point, `PROBEX_*` environment variables and `~/.probeX` directories remain available as compatibility paths. The product name is ProbeTerm; existing configuration and agent configurations do not need to be migrated immediately.

## Fonts and Licenses

Chinese glyphs use MiSans from Xiaomi HyperOS, loaded from Xiaomi's CDN when online and falling back to system CJK fonts offline. English letters and numbers use the bundled JetBrains Mono. The app settings list both sources and licenses:

- [MiSans font license](https://hyperos.mi.com/font/zh/download)
- [JetBrains Mono OFL](https://github.com/JetBrains/JetBrainsMono/blob/master/OFL.txt)

The source code is licensed under MIT.
