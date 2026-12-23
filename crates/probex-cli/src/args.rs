//! The command tree (clap derive). Names and flags follow the Typer CLI that
//! the VS Code extension and scripts call.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "probeterm",
    about = "ProbeTerm: serial collector and context packer.",
    disable_version_flag = true,
    arg_required_else_help = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Show version and exit.
    Version,
    /// Serve the ProbeTerm tools over MCP on stdio (for Claude Code, Copilot, ...).
    Mcp(McpArgs),
    /// Run the local ProbeTerm API headless (no window).
    Serve(ServeArgs),
    /// List available serial ports.
    #[command(visible_alias = "ports")]
    List(ListArgs),
    /// Show the USB device tree, with each interface's role and the evidence behind it.
    Usb(UsbArgs),
    /// Collect hardware/environment info for AI debugging context.
    Hwinfo(HwinfoArgs),
    /// Diagnose local serial-port permissions.
    Doctor(DoctorArgs),
    /// Show the external programs features delegate to, and whether they are installed.
    Tools(ToolsArgs),
    /// Send one line to a serial port.
    Send(SendArgs),
    /// Send commands from a text file.
    SendFile(SendFileArgs),
    /// Transfer a local file over serial as raw bytes or modem protocol packets.
    TransferFile(TransferFileArgs),
    /// Capture serial output without interactive input.
    Capture(CaptureArgs),
    /// Bridge raw serial bytes to stdin/stdout for a dedicated terminal frontend.
    Bridge(BridgeArgs),
    /// Open an interactive serial terminal and save all received logs.
    Monitor(MonitorArgs),
    /// Track a keyword/pattern on a serial port and generate a context report.
    Track(TrackArgs),
    /// Observe serial logs according to an observe.yaml config.
    Observe(ObserveArgs),
    /// Scan a log file with built-in failure patterns.
    Scan(ScanArgs),
    /// Build a Markdown context package from a log file.
    PackContext(ContextArgs),
    /// Build an AI-chat-ready Markdown prompt from a serial log.
    ExportToAi(ContextArgs),
    /// Search the local Markdown knowledge corpus without using tokens.
    SkillSearch(SkillSearchArgs),
    /// SMS utilities.
    Sms(SmsArgs),
    /// Remote protocol tools: SSH, Telnet, RDP, FTP, SFTP.
    Tool(ToolArgs),
    /// View and manage tool settings stored in a .env file.
    Settings(SettingsArgs),
    /// Show the current value of a single setting.
    #[command(hide = true)]
    SettingsGet(SettingsGetArgs),
    /// Set a setting value and persist to .env.
    #[command(hide = true)]
    SettingsSet(SettingsSetArgs),
    /// Create a .env file with all default settings as a starting point.
    #[command(hide = true)]
    SettingsInit(SettingsInitArgs),
}

// ── app ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Args)]
#[command(disable_help_flag = true)]
pub struct McpArgs {
    /// Flags for the MCP server (`--session-endpoint`, `--session-id`, ...).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub rest: Vec<String>,
}

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Loopback port (default: PROBEX_APP_PORT or 38471; falls back to a free port).
    #[arg(long)]
    pub port: Option<u16>,
}

#[derive(Debug, Args)]
pub struct SettingsArgs {
    /// Path to .env file (default: auto-discover).
    #[arg(long = "env-file", short = 'e', global = true)]
    pub env_file: Option<PathBuf>,
    #[command(subcommand)]
    pub action: Option<SettingsAction>,
}

#[derive(Debug, Subcommand)]
pub enum SettingsAction {
    /// Show the current value of a single setting.
    Get(SettingsGetArgs),
    /// Set a setting value (KEY=VALUE) and persist to .env.
    Set(SettingsSetArgs),
    /// Create a .env file with all default settings as a starting point.
    Init(SettingsInitArgs),
}

#[derive(Debug, Args)]
pub struct SettingsGetArgs {
    /// Setting key, e.g. SERIAL_DEFAULT_BAUDRATE.
    pub key: String,
    #[arg(long = "env-file", short = 'e')]
    pub env_file: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct SettingsSetArgs {
    /// KEY=VALUE pair, e.g. SERIAL_DEFAULT_BAUDRATE=921600.
    pub kv: String,
    #[arg(long = "env-file", short = 'e')]
    pub env_file: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct SettingsInitArgs {
    #[arg(long = "env-file", short = 'e')]
    pub env_file: Option<PathBuf>,
    /// Overwrite existing .env file.
    #[arg(long, short = 'f')]
    pub force: bool,
}

// ── devices ──────────────────────────────────────────────────────────────────

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Output machine-readable JSON.
    #[arg(long)]
    pub json: bool,
    /// Group serial ports by USB device tree/module instance.
    #[arg(long = "device-tree")]
    pub device_tree: bool,
    /// Skip slow module-name enrichment (fast listing).
    #[arg(long = "no-enrich")]
    pub no_enrich: bool,
}

#[derive(Debug, Args)]
pub struct UsbArgs {
    /// Output the tree as JSON.
    #[arg(long)]
    pub json: bool,
    /// Show ports with nothing attached.
    #[arg(long = "all-ports")]
    pub all_ports: bool,
    /// Show one node in full, by its id (see the tree output).
    #[arg(long)]
    pub details: Option<String>,
    /// Skip descriptor parsing (faster, no field tables).
    #[arg(long = "no-descriptors")]
    pub no_descriptors: bool,
}

#[derive(Debug, Args)]
pub struct HwinfoArgs {
    /// Output format: text, markdown, or json.
    #[arg(long, short = 'f', default_value = "text")]
    pub format: String,
}

#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Optional serial port to diagnose.
    pub port: Option<String>,
}

#[derive(Debug, Args)]
pub struct ToolsArgs {
    /// Output machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

// ── serial ───────────────────────────────────────────────────────────────────

/// Port framing and modem lines, shared by every serial command. Unset values
/// fall back to the `.env` settings, then to 115200 8N1 with DTR/RTS low.
#[derive(Debug, Clone, Default, Args)]
pub struct SerialArgs {
    /// Baud rate.
    #[arg(long = "baud", short = 'b')]
    pub baudrate: Option<u32>,
    /// Data bits: 5, 6, 7, 8.
    #[arg(long)]
    pub bytesize: Option<u8>,
    /// Parity: N, E, O, M, S.
    #[arg(long)]
    pub parity: Option<String>,
    /// Stop bits: 1, 1.5, 2.
    #[arg(long)]
    pub stopbits: Option<f32>,
    /// Read timeout in seconds (accepted for compatibility).
    #[arg(long)]
    pub timeout: Option<f64>,
    /// Enable software flow control.
    #[arg(long, overrides_with = "no_xonxoff")]
    pub xonxoff: bool,
    #[arg(long = "no-xonxoff", hide = true)]
    pub no_xonxoff: bool,
    /// Enable RTS/CTS hardware flow control.
    #[arg(long, overrides_with = "no_rtscts")]
    pub rtscts: bool,
    #[arg(long = "no-rtscts", hide = true)]
    pub no_rtscts: bool,
    /// Enable DSR/DTR hardware flow control.
    #[arg(long, overrides_with = "no_dsrdtr")]
    pub dsrdtr: bool,
    #[arg(long = "no-dsrdtr", hide = true)]
    pub no_dsrdtr: bool,
    /// Set DTR line after open (--dtr / --no-dtr).
    #[arg(long, overrides_with = "no_dtr")]
    pub dtr: bool,
    #[arg(long = "no-dtr", hide = true)]
    pub no_dtr: bool,
    /// Set RTS line after open (--rts / --no-rts).
    #[arg(long, overrides_with = "no_rts")]
    pub rts: bool,
    #[arg(long = "no-rts", hide = true)]
    pub no_rts: bool,
}

pub fn tri(on: bool, off: bool) -> Option<bool> {
    if on {
        Some(true)
    } else if off {
        Some(false)
    } else {
        None
    }
}

#[derive(Debug, Args)]
pub struct SendArgs {
    /// Serial port, e.g. /dev/ttyUSB0 or COM3.
    pub port: String,
    /// Text/AT command to send.
    pub text: String,
    #[command(flatten)]
    pub serial: SerialArgs,
    /// Line ending: none, cr, lf, crlf.
    #[arg(long = "line-ending")]
    pub line_ending: Option<String>,
    /// Treat text as hex bytes.
    #[arg(long = "hex")]
    pub hex: bool,
}

#[derive(Debug, Args)]
pub struct SendFileArgs {
    /// Serial port, e.g. /dev/ttyUSB0 or COM3.
    pub port: String,
    /// Text file; one command per line.
    pub command_file: PathBuf,
    #[command(flatten)]
    pub serial: SerialArgs,
    /// Delay between commands in seconds.
    #[arg(long, default_value_t = 0.2)]
    pub delay: f64,
    /// Line ending: none, cr, lf, crlf.
    #[arg(long = "line-ending")]
    pub line_ending: Option<String>,
    /// Skip empty lines and # comments (default).
    #[arg(long = "skip-comments", overrides_with = "no_skip_comments")]
    pub skip_comments: bool,
    #[arg(long = "no-skip-comments")]
    pub no_skip_comments: bool,
}

#[derive(Debug, Args)]
pub struct TransferFileArgs {
    /// Serial port, e.g. /dev/ttyUSB0 or COM3.
    pub port: String,
    /// Local file to transfer over serial.
    pub local_file: PathBuf,
    #[command(flatten)]
    pub serial: SerialArgs,
    /// Transfer protocol: raw, xmodem, ymodem, zmodem.
    #[arg(long, short = 'p', default_value = "raw")]
    pub protocol: String,
    /// Raw transfer chunk size in bytes.
    #[arg(long = "chunk-size", default_value_t = 1024)]
    pub chunk_size: usize,
    /// Raw transfer delay between chunks in seconds.
    #[arg(long = "inter-chunk-delay", default_value_t = 0.0)]
    pub inter_chunk_delay: f64,
    /// X/YMODEM packet size: 128 or 1024.
    #[arg(long = "packet-size", default_value_t = 1024)]
    pub packet_size: usize,
    /// X/Y/ZMODEM handshake timeout in seconds.
    #[arg(long = "handshake-timeout", default_value_t = 60.0)]
    pub handshake_timeout: f64,
    /// X/YMODEM packet retry limit.
    #[arg(long = "retry-limit", default_value_t = 10)]
    pub retry_limit: u32,
    /// Clear pending RX before starting transfer (default; --keep-input to keep it).
    #[arg(long = "reset-input", overrides_with = "keep_input")]
    pub reset_input: bool,
    #[arg(long = "keep-input")]
    pub keep_input: bool,
    /// Accepted for compatibility with the VS Code extension's shared serial flags.
    #[arg(long = "line-ending", hide = true)]
    pub line_ending: Option<String>,
}

#[derive(Debug, Args)]
pub struct CaptureArgs {
    /// Serial port, e.g. /dev/ttyUSB0 or COM3.
    pub port: String,
    #[command(flatten)]
    pub serial: SerialArgs,
    /// Capture duration in seconds.
    #[arg(long)]
    pub duration: Option<f64>,
    /// Stop after N received lines.
    #[arg(long)]
    pub lines: Option<usize>,
    /// Output log file path.
    #[arg(long, short = 'o')]
    pub output: Option<PathBuf>,
    /// Display received bytes as hex.
    #[arg(long = "hex")]
    pub hex: bool,
    /// Enable/disable capture log file generation (--log / --no-log).
    #[arg(long = "log", overrides_with = "no_log")]
    pub log: bool,
    #[arg(long = "no-log")]
    pub no_log: bool,
}

#[derive(Debug, Args)]
pub struct BridgeArgs {
    /// Serial port, e.g. /dev/ttyUSB0 or COM3.
    pub port: String,
    #[command(flatten)]
    pub serial: SerialArgs,
}

#[derive(Debug, Args)]
pub struct MonitorArgs {
    /// Serial port, e.g. /dev/ttyUSB0 or COM3.
    pub port: String,
    #[command(flatten)]
    pub serial: SerialArgs,
    /// Directory for session logs (default: output/logs in the workspace).
    #[arg(long = "log-dir")]
    pub log_dir: Option<PathBuf>,
    /// Rotate log after N bytes; 0 disables rotation.
    #[arg(long = "log-max-bytes")]
    pub log_max_bytes: Option<u64>,
    /// Line ending for typed lines: none, cr, lf, crlf.
    #[arg(long = "line-ending")]
    pub line_ending: Option<String>,
    /// Do not prepend timestamps to saved logs.
    #[arg(long = "no-timestamp")]
    pub no_timestamp: bool,
    /// Show timestamps in terminal RX output (--rx-timestamp / --no-rx-timestamp).
    #[arg(long = "rx-timestamp", overrides_with = "no_rx_timestamp")]
    pub rx_timestamp: bool,
    #[arg(long = "no-rx-timestamp")]
    pub no_rx_timestamp: bool,
    /// Display received bytes as hex.
    #[arg(long = "hex")]
    pub hex: bool,
    /// Show typed/sent TX text in the terminal (--local-echo / --no-local-echo).
    #[arg(long = "local-echo", overrides_with = "no_local_echo")]
    pub local_echo: bool,
    #[arg(long = "no-local-echo")]
    pub no_local_echo: bool,
    /// Enable/disable the session log file (--log / --no-log).
    #[arg(long = "log", overrides_with = "no_log")]
    pub log: bool,
    #[arg(long = "no-log")]
    pub no_log: bool,
}

#[derive(Debug, Args)]
pub struct TrackArgs {
    /// Serial port, e.g. /dev/ttyUSB0 or COM3.
    pub port: String,
    /// Keyword or regex pattern to track.
    #[arg(long, short = 'k')]
    pub keyword: String,
    /// Context window lines around each match.
    #[arg(long, short = 'w', default_value_t = 50)]
    pub window: usize,
    /// Treat keyword as a regex pattern.
    #[arg(long)]
    pub regex: bool,
    /// Report output path.
    #[arg(long, short = 'o')]
    pub output: Option<PathBuf>,
    /// Maximum tracked events before eviction.
    #[arg(long = "max-events", default_value_t = 5000)]
    pub max_events: usize,
    /// Module model, e.g. RG255AA.
    #[arg(long, short = 'm')]
    pub module: Option<String>,
    #[command(flatten)]
    pub serial: SerialArgs,
}

#[derive(Debug, Args)]
pub struct ObserveArgs {
    /// Path to observe.yaml.
    #[arg(long, short = 'c')]
    pub config: PathBuf,
    /// Override serial port from config.
    #[arg(long = "port", short = 'p')]
    pub port: Option<String>,
    /// Override baudrate from config.
    #[arg(long = "baud", short = 'b')]
    pub baud: Option<i64>,
    /// Report output path.
    #[arg(long, short = 'o', visible_alias = "report")]
    pub output: Option<PathBuf>,
    /// Validate config and exit without connecting.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Re-run the observe engine (and verify script) against an existing log file.
    #[arg(long = "verify-only", short = 'i', visible_alias = "input")]
    pub verify_only: Option<PathBuf>,
}

// ── analysis ─────────────────────────────────────────────────────────────────

#[derive(Debug, Args)]
pub struct ScanArgs {
    /// Serial log file to scan.
    pub log_file: PathBuf,
    /// Output machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ContextArgs {
    /// Serial log file.
    pub log_file: PathBuf,
    /// Markdown output path.
    #[arg(long, short = 'o')]
    pub output: Option<PathBuf>,
    /// Module model, e.g. RG255AA.
    #[arg(long)]
    pub module: Option<String>,
    /// SDK version.
    #[arg(long = "sdk-version")]
    pub sdk_version: Option<String>,
    /// Firmware version.
    #[arg(long)]
    pub firmware: Option<String>,
    /// Serial port used during capture.
    #[arg(long)]
    pub port: Option<String>,
    /// Baud rate used during capture.
    #[arg(long)]
    pub baudrate: Option<i64>,
}

#[derive(Debug, Args)]
pub struct SkillSearchArgs {
    /// Keyword to search in the local knowledge corpus.
    pub query: String,
    /// Search only this directory instead of the workspace corpus.
    #[arg(long)]
    pub root: Option<PathBuf>,
    /// Maximum results.
    #[arg(long, default_value_t = 10)]
    pub limit: usize,
    /// Output machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct SmsArgs {
    #[command(subcommand)]
    pub command: SmsCommand,
}

#[derive(Debug, Subcommand)]
pub enum SmsCommand {
    /// SMS PDU encode/decode utilities.
    Pdu(SmsPduArgs),
}

#[derive(Debug, Args)]
pub struct SmsPduArgs {
    #[command(subcommand)]
    pub command: PduCommand,
}

#[derive(Debug, Subcommand)]
pub enum PduCommand {
    /// Encode an SMS-SUBMIT PDU for AT+CMGS.
    Encode(PduEncodeArgs),
    /// Decode an SMS-DELIVER PDU from AT+CMGL/AT+CMGR output.
    Decode(PduDecodeArgs),
}

#[derive(Debug, Args)]
pub struct PduEncodeArgs {
    /// Destination phone number.
    pub da: String,
    /// SMS text content.
    pub text: String,
    /// Optional SMSC phone number.
    #[arg(long, default_value = "")]
    pub smsc: String,
    /// DCS value, e.g. 0x00 or 0x08.
    #[arg(long)]
    pub dcs: Option<String>,
    /// Output metadata as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct PduDecodeArgs {
    /// PDU hex string, or stdin when omitted.
    pub pdu_hex: Option<String>,
    /// Output structured JSON (default).
    #[arg(long, overrides_with = "text")]
    pub json: bool,
    /// Output a table instead of JSON.
    #[arg(long)]
    pub text: bool,
}

// ── remote tools ─────────────────────────────────────────────────────────────

#[derive(Debug, Args)]
pub struct ToolArgs {
    #[command(subcommand)]
    pub command: ToolCommand,
}

#[derive(Debug, Subcommand)]
pub enum ToolCommand {
    /// Run a one-shot SSH command and save the transcript.
    Ssh(SshArgs),
    /// Run a one-shot Telnet command and save the transcript.
    Telnet(TelnetArgs),
    /// Launch a native RDP client command for the target host.
    Rdp(RdpArgs),
    /// FTP file operations.
    Ftp(FtpArgs),
    /// SFTP file operations.
    Sftp(SftpArgs),
}

#[derive(Debug, Clone, Args)]
pub struct RemoteLogArgs {
    /// Directory for protocol logs (default: output/logs in the workspace).
    #[arg(long = "log-dir")]
    pub log_dir: Option<PathBuf>,
    /// Enable/disable command log file (--log / --no-log).
    #[arg(long = "log", overrides_with = "no_log")]
    pub log: bool,
    #[arg(long = "no-log")]
    pub no_log: bool,
}

#[derive(Debug, Args)]
pub struct SshArgs {
    /// SSH server hostname or IP.
    pub host: String,
    /// Remote command to execute.
    #[arg(long, short = 'c')]
    pub command: String,
    /// SSH username.
    #[arg(long, short = 'u')]
    pub user: Option<String>,
    /// SSH password.
    #[arg(long)]
    pub password: Option<String>,
    /// SSH port.
    #[arg(long, default_value_t = 22)]
    pub port: u16,
    /// Connection timeout in seconds.
    #[arg(long, default_value_t = 10.0)]
    pub timeout: f64,
    /// Private key path.
    #[arg(long = "key-file")]
    pub key_file: Option<PathBuf>,
    /// Enforce known-host verification.
    #[arg(
        long = "strict-host-key-checking",
        overrides_with = "no_strict_host_key_checking"
    )]
    pub strict_host_key_checking: bool,
    #[arg(long = "no-strict-host-key-checking")]
    pub no_strict_host_key_checking: bool,
    /// Request a PTY before running the command.
    #[arg(long = "get-pty", overrides_with = "no_get_pty")]
    pub get_pty: bool,
    #[arg(long = "no-get-pty")]
    pub no_get_pty: bool,
    #[command(flatten)]
    pub log: RemoteLogArgs,
}

#[derive(Debug, Args)]
pub struct TelnetArgs {
    /// Telnet server hostname or IP.
    pub host: String,
    /// Remote command to execute.
    #[arg(long, short = 'c')]
    pub command: String,
    /// Telnet username.
    #[arg(long, short = 'u')]
    pub user: Option<String>,
    /// Telnet password.
    #[arg(long)]
    pub password: Option<String>,
    /// Telnet port.
    #[arg(long, default_value_t = 23)]
    pub port: u16,
    /// Connection/read timeout in seconds.
    #[arg(long, default_value_t = 10.0)]
    pub timeout: f64,
    /// Shell prompt used to know when command output ends.
    #[arg(long, default_value = "# ")]
    pub prompt: String,
    /// Login prompt text.
    #[arg(long = "login-prompt", default_value = "login: ")]
    pub login_prompt: String,
    /// Password prompt text.
    #[arg(long = "password-prompt", default_value = "Password: ")]
    pub password_prompt: String,
    /// Text encoding for remote output (only utf-8 is supported).
    #[arg(long, default_value = "utf-8")]
    pub encoding: String,
    #[command(flatten)]
    pub log: RemoteLogArgs,
}

#[derive(Debug, Args)]
pub struct RdpArgs {
    /// RDP server hostname or IP.
    pub host: String,
    /// RDP username.
    #[arg(long, short = 'u')]
    pub user: Option<String>,
    /// RDP password (xfreerdp only).
    #[arg(long)]
    pub password: Option<String>,
    /// RDP port.
    #[arg(long, default_value_t = 3389)]
    pub port: u16,
    /// Launch in fullscreen mode (--fullscreen / --windowed).
    #[arg(long, overrides_with = "windowed")]
    pub fullscreen: bool,
    #[arg(long)]
    pub windowed: bool,
    /// Only print the underlying native client command.
    #[arg(long = "print-command")]
    pub print_command: bool,
}

/// Connection flags shared by the FTP subcommands.
#[derive(Debug, Clone, Args)]
pub struct FtpConn {
    /// FTP username.
    #[arg(long, short = 'u')]
    pub user: Option<String>,
    /// FTP password.
    #[arg(long)]
    pub password: Option<String>,
    /// FTP port.
    #[arg(long, default_value_t = 21)]
    pub port: u16,
    /// Connection timeout in seconds.
    #[arg(long, default_value_t = 10.0)]
    pub timeout: f64,
    /// Use passive FTP mode (default; --active for active mode).
    #[arg(long, overrides_with = "active")]
    pub passive: bool,
    #[arg(long)]
    pub active: bool,
}

#[derive(Debug, Args)]
pub struct FtpArgs {
    #[command(subcommand)]
    pub command: FtpCommand,
}

#[derive(Debug, Subcommand)]
pub enum FtpCommand {
    /// List a remote FTP directory.
    Ls {
        host: String,
        #[command(flatten)]
        conn: FtpConn,
        /// Remote directory path.
        #[arg(long = "path", default_value = ".")]
        path: String,
        /// Print machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Upload a local file via FTP.
    Upload {
        host: String,
        local_path: PathBuf,
        remote_path: String,
        #[command(flatten)]
        conn: FtpConn,
    },
    /// Download a remote file via FTP.
    Download {
        host: String,
        remote_path: String,
        local_path: PathBuf,
        #[command(flatten)]
        conn: FtpConn,
    },
    /// Delete a remote file via FTP.
    Delete {
        host: String,
        remote_path: String,
        #[command(flatten)]
        conn: FtpConn,
    },
}

/// Connection flags shared by the SFTP subcommands.
#[derive(Debug, Clone, Args)]
pub struct SftpConn {
    /// SFTP username.
    #[arg(long, short = 'u')]
    pub user: Option<String>,
    /// SFTP password.
    #[arg(long)]
    pub password: Option<String>,
    /// SFTP port.
    #[arg(long, default_value_t = 22)]
    pub port: u16,
    /// Connection timeout in seconds.
    #[arg(long, default_value_t = 10.0)]
    pub timeout: f64,
    /// Private key path.
    #[arg(long = "key-file")]
    pub key_file: Option<PathBuf>,
    /// OpenSSH control socket path (accepted for compatibility; the in-process client ignores it).
    #[arg(long = "control-path")]
    pub control_path: Option<PathBuf>,
    /// Enforce known-host verification.
    #[arg(
        long = "strict-host-key-checking",
        overrides_with = "no_strict_host_key_checking"
    )]
    pub strict_host_key_checking: bool,
    #[arg(long = "no-strict-host-key-checking")]
    pub no_strict_host_key_checking: bool,
    /// Print machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct SftpArgs {
    #[command(subcommand)]
    pub command: SftpCommand,
}

#[derive(Debug, Subcommand)]
pub enum SftpCommand {
    /// List a remote SFTP directory.
    Ls {
        host: String,
        #[command(flatten)]
        conn: SftpConn,
        /// Remote directory path.
        #[arg(long = "path", default_value = ".")]
        path: String,
    },
    /// Upload a local file (or directory with -r) via SFTP.
    Upload {
        host: String,
        local_path: PathBuf,
        remote_path: String,
        #[command(flatten)]
        conn: SftpConn,
        /// Upload a directory's contents into REMOTE_PATH.
        #[arg(long, short = 'r')]
        recursive: bool,
    },
    /// Download a remote file (or directory with -r) via SFTP.
    Download {
        host: String,
        remote_path: String,
        local_path: PathBuf,
        #[command(flatten)]
        conn: SftpConn,
        /// Download a directory's contents into LOCAL_PATH.
        #[arg(long, short = 'r')]
        recursive: bool,
    },
    /// Delete a remote file via SFTP.
    Delete {
        host: String,
        remote_path: String,
        #[command(flatten)]
        conn: SftpConn,
        /// Delete a directory and everything in it.
        #[arg(long, short = 'r')]
        recursive: bool,
    },
    /// Create a remote directory via SFTP.
    Mkdir {
        host: String,
        remote_path: String,
        #[command(flatten)]
        conn: SftpConn,
        /// Create missing parents and keep existing directories.
        #[arg(long, short = 'p')]
        parents: bool,
    },
    /// Rename a remote entry via SFTP (same directory, same filesystem).
    Rename {
        host: String,
        remote_path: String,
        new_path: String,
        #[command(flatten)]
        conn: SftpConn,
    },
    /// Move a remote entry, including across filesystems.
    Move {
        host: String,
        remote_path: String,
        new_path: String,
        #[command(flatten)]
        conn: SftpConn,
        /// Move a directory, not just a file.
        #[arg(long, short = 'r')]
        recursive: bool,
    },
    /// Copy a remote entry to another remote path.
    Copy {
        host: String,
        remote_path: String,
        new_path: String,
        #[command(flatten)]
        conn: SftpConn,
        /// Copy a directory, not just a file.
        #[arg(long, short = 'r')]
        recursive: bool,
    },
    /// Read a remote file's contents via SFTP.
    Cat {
        host: String,
        remote_path: String,
        #[command(flatten)]
        conn: SftpConn,
    },
    /// Write text content to a remote file via SFTP.
    Write {
        host: String,
        remote_path: String,
        #[command(flatten)]
        conn: SftpConn,
        /// Content to write (overrides stdin).
        #[arg(long)]
        content: Option<String>,
    },
}
