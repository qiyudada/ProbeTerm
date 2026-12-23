//! ProbeTerm CLI. Also the headless face of the desktop executable: the Tauri
//! binary hands its argv here when the first argument is a known subcommand.
//!
//! The command surface is rewritten by use case rather than mirrored from the
//! Typer app, but every command, flag, `--json` shape and exit code that the
//! VS Code extension and scripts depend on is kept.
//!
//! Exit codes: `0` success, `1` the operation failed, `2` usage error (bad
//! flags, unknown protocol, ...). Remote commands exit with the remote exit code.

// `ProbeXError` is the crate-wide error contract (owned by probex-domain).
#![allow(clippy::result_large_err)]

mod analysis_cmds;
mod app_cmds;
mod args;
mod device_cmds;
mod output;
mod remote_cmds;
mod serial_cmds;
mod signals;

use std::io::Write;

use clap::Parser;

pub use output::Io;

/// Subcommands that make the desktop executable run headless.
pub const SUBCOMMANDS: &[&str] = &[
    "mcp",
    "serve",
    "version",
    "--version",
    "-V",
    "help",
    "--help",
    "-h",
    "list",
    "ports",
    "usb",
    "hwinfo",
    "doctor",
    "tools",
    "monitor",
    "bridge",
    "send",
    "send-file",
    "transfer-file",
    "capture",
    "track",
    "observe",
    "scan",
    "pack-context",
    "export-to-ai",
    "skill-search",
    "sms",
    "tool",
    "settings",
    "settings-get",
    "settings-set",
    "settings-init",
];

/// True when argv (including argv[0]) asks for a CLI mode rather than the GUI.
pub fn is_cli_invocation(args: &[String]) -> bool {
    args.get(1)
        .is_some_and(|first| SUBCOMMANDS.contains(&first.as_str()))
}

/// On Windows the GUI-subsystem executable has no console; attach to the
/// parent's so `ProbeTerm.exe version` prints in a terminal. Pipes (MCP stdio)
/// are inherited handles and work regardless.
#[cfg(windows)]
pub fn attach_parent_console() {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
    };
    // SAFETY: plain Win32 calls without pointers; a failure leaves the process
    // as it was (no console), which is the GUI-subsystem default.
    unsafe {
        let handle: HANDLE = GetStdHandle(STD_OUTPUT_HANDLE);
        // Inherited pipes or files (MCP stdio, redirection) are already usable
        // and must not be replaced by the parent's console.
        if handle == 0 || handle == INVALID_HANDLE_VALUE {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// Run a CLI invocation; returns the process exit code.
pub fn run(args: Vec<String>) -> i32 {
    // Unlocked handles (each write locks briefly). Holding the locks for the
    // whole run would block every other thread that prints -- or exits, which
    // flushes stdout -- for as long as a command like `mcp` sits on stdin.
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    let code = run_with(args, &mut Io::new(&mut out, &mut err));
    let _ = out.flush();
    let _ = err.flush();
    code
}

/// [`run`] with explicit output sinks (tests, embedders). Interactive commands
/// (`monitor`, `bridge`) still read the process stdin.
pub fn run_with(args: Vec<String>, io: &mut Io<'_>) -> i32 {
    if matches!(args.get(1).map(String::as_str), Some("--version" | "-V")) {
        return app_cmds::version(io);
    }
    let cli = match args::Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(error) => {
            let code = error.exit_code();
            let text = error.render().ansi().to_string();
            if code == 0 {
                let _ = write!(io.out, "{text}");
            } else {
                let _ = write!(io.err, "{text}");
            }
            return code;
        }
    };
    let code = dispatch(cli.command, io);
    let _ = io.out.flush();
    let _ = io.err.flush();
    code
}

fn dispatch(command: args::Command, io: &mut Io<'_>) -> i32 {
    use args::Command as C;
    let result = match command {
        C::Version => Ok(app_cmds::version(io)),
        C::Mcp(a) => app_cmds::mcp(a, io),
        C::Serve(a) => app_cmds::serve(a, io),
        C::List(a) => device_cmds::list(a, io),
        C::Usb(a) => device_cmds::usb(a, io),
        C::Hwinfo(a) => device_cmds::hwinfo(a, io),
        C::Doctor(a) => device_cmds::doctor(a, io),
        C::Tools(a) => device_cmds::tools(a, io),
        C::Send(a) => serial_cmds::send(a, io),
        C::SendFile(a) => serial_cmds::send_file(a, io),
        C::TransferFile(a) => serial_cmds::transfer_file(a, io),
        C::Capture(a) => serial_cmds::capture(a, io),
        C::Bridge(a) => serial_cmds::bridge(a, io),
        C::Monitor(a) => serial_cmds::monitor(a, io),
        C::Track(a) => serial_cmds::track(a, io),
        C::Observe(a) => serial_cmds::observe(a, io),
        C::Scan(a) => analysis_cmds::scan(a, io),
        C::PackContext(a) => analysis_cmds::pack_context(a, io),
        C::ExportToAi(a) => analysis_cmds::export_to_ai(a, io),
        C::SkillSearch(a) => analysis_cmds::skill_search(a, io),
        C::Sms(a) => analysis_cmds::sms(a, io),
        C::Tool(a) => remote_cmds::tool(a, io),
        C::Settings(a) => app_cmds::settings(a, io),
        C::SettingsGet(a) => app_cmds::settings_get(a, io),
        C::SettingsSet(a) => app_cmds::settings_set(a, io),
        C::SettingsInit(a) => app_cmds::settings_init(a, io),
    };
    match result {
        Ok(code) => code,
        Err(error) => {
            let _ = writeln!(io.err, "{}", error.message);
            error.code
        }
    }
}
