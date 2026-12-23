//! ProbeTerm MCP server: serial, SSH and log tools for AI agents over the Model
//! Context Protocol (stdio transport, newline-delimited JSON-RPC 2.0).
//!
//! Pure-Rust port of `src/mcp_server.py`. Tool names, input schemas,
//! descriptions and result texts are kept identical, because agents and
//! prompts depend on them.
//!
//! Two modes:
//!
//! * **standalone** (no `--session-endpoint`): tools open serial ports
//!   themselves ([`serial::SystemSerial`]), list ports and the USB tree, run
//!   SSH commands, and read/write capture bundles in the capture store.
//! * **routed** (`--session-endpoint` + `--session-id`): the serial tools are
//!   proxied to the ProbeTerm desktop app's `agent-exec` / `agent-capture` /
//!   `agent-session` endpoints for sessions the app already holds, so every
//!   command is visible to the human watching the terminal. See [`routing`].
//!
//! Two rules run through every tool: a capture is evidence (it lands on disk
//! first and every result carries its provenance), and failure never
//! masquerades as emptiness.

pub mod args;
pub mod pyargs;
pub mod routing;
pub mod serial;
pub mod server;
pub mod tools;
pub mod verify;
pub mod watchdog;

pub use args::McpArgs;
pub use pyargs::ToolError;
pub use routing::{SessionRouting, SessionTarget};
pub use server::{run_loop, McpServer};

/// Blocking entry point for `probeterm mcp`: serve stdin/stdout until EOF.
/// Returns the process exit code (2 for bad arguments, like argparse).
pub fn run_stdio(args: McpArgs) -> i32 {
    if args.help {
        print!("{}", args::USAGE);
        return 0;
    }
    let routing = match args.session_routing() {
        Ok(routing) => routing,
        Err(message) => {
            eprintln!("probeterm mcp: error: {message}");
            return 2;
        }
    };
    let server = match McpServer::new(routing) {
        Ok(server) => server,
        Err(message) => {
            eprintln!("probeterm mcp: error: {message}");
            return 1;
        }
    };
    // A routed bridge is worthless once the app that issued its token is gone.
    if let Some(routing) = server.routing() {
        watchdog::spawn_exit_when_app_gone(&routing.endpoint);
    }
    let stdin = std::io::stdin();
    // Not `stdout.lock()`: the lock would be held across the blocking read, and
    // `process::exit` (the watchdog's way out) flushes stdout under that lock,
    // so the exit would wait for stdin to close -- which a client never does.
    let stdout = std::io::stdout();
    match run_loop(stdin.lock(), stdout, &server) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("probeterm mcp: {err}");
            1
        }
    }
}
