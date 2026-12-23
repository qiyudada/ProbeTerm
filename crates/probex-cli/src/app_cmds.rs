//! `version`, `mcp`, `serve`, `settings`.

use std::path::Path;

use probex_storage::settings::{
    find_env_path, parse_env_value, setting_meta, AppSettings, SETTING_META,
};

use crate::args::{
    McpArgs, ServeArgs, SettingsAction, SettingsArgs, SettingsGetArgs, SettingsInitArgs,
    SettingsSetArgs,
};
use crate::output::{render_table, CliError, CmdResult, Io};

pub fn version(io: &mut Io<'_>) -> i32 {
    let _ = writeln!(io.out, "ProbeTerm {}", probex_domain::APP_VERSION);
    0
}

// ── mcp ──────────────────────────────────────────────────────────────────────

/// `probeterm mcp [flags]`: the MCP server owns its flags; stdout is the protocol.
pub fn mcp(args: McpArgs, io: &mut Io<'_>) -> CmdResult {
    let parsed = probex_mcp::McpArgs::parse(&args.rest)
        .map_err(|e| CliError::usage(format!("probeterm mcp: error: {e}")))?;
    io.out.flush()?;
    Ok(probex_mcp::run_stdio(parsed))
}

// ── serve ────────────────────────────────────────────────────────────────────

/// Headless local API: boot the app state, bind loopback, serve until Ctrl+C.
pub fn serve(args: ServeArgs, io: &mut Io<'_>) -> CmdResult {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| CliError::failed(format!("Cannot start the async runtime: {e}")))?;
    runtime.block_on(async {
        let state = probex_api::app::boot(probex_api::app::BootOptions::headless())?;
        let listener = match args.port {
            // An explicit --port is a promise to the caller: no silent fallback.
            Some(port) => tokio::net::TcpListener::bind(("127.0.0.1", port))
                .await
                .map_err(|e| CliError::failed(format!("Cannot listen on 127.0.0.1:{port}: {e}")))?,
            None => {
                let preferred = probex_api::preferred_port();
                probex_api::bind(preferred)
                    .await
                    .map_err(|e| CliError::failed(format!("Cannot listen on 127.0.0.1:{preferred}: {e}")))?
            }
        };
        let port = listener.local_addr()?.port();
        let token_file = state.ctx.user_data_dir.join(probex_storage::token::API_TOKEN_FILE);
        writeln!(io.out, "ProbeTerm API listening on http://127.0.0.1:{port}")?;
        writeln!(io.out, "API token file: {}", token_file.display())?;
        writeln!(io.out, "Send the token as the x-probex-token header. Press Ctrl+C to stop.")?;
        io.out.flush()?;

        let service = state.service.clone();
        let served = tokio::select! {
            result = probex_api::serve(listener, state) => result.map_err(|e| CliError::failed(format!("API server failed: {e}"))),
            _ = tokio::signal::ctrl_c() => Ok(()),
        };
        service.shutdown();
        writeln!(io.out, "ProbeTerm API stopped.")?;
        served.map(|_| 0)
    })
}

// ── settings ─────────────────────────────────────────────────────────────────

fn load_settings(env_file: Option<&Path>) -> Result<AppSettings, CliError> {
    AppSettings::load(env_file).map_err(CliError::from)
}

pub fn settings(args: SettingsArgs, io: &mut Io<'_>) -> CmdResult {
    let env_file = args.env_file.clone();
    match args.action {
        Some(SettingsAction::Get(mut a)) => {
            a.env_file = a.env_file.or(env_file);
            settings_get(a, io)
        }
        Some(SettingsAction::Set(mut a)) => {
            a.env_file = a.env_file.or(env_file);
            settings_set(a, io)
        }
        Some(SettingsAction::Init(mut a)) => {
            a.env_file = a.env_file.or(env_file);
            settings_init(a, io)
        }
        None => settings_show(env_file.as_deref(), io),
    }
}

fn settings_show(env_file: Option<&Path>, io: &mut Io<'_>) -> CmdResult {
    let settings = load_settings(env_file)?;
    writeln!(io.out, "Settings file: {}", settings.env_path.display())?;
    if !settings.env_path.exists() {
        writeln!(
            io.out,
            "File does not exist yet. Use 'probeterm settings init' to create it."
        )?;
    }
    writeln!(io.out)?;
    let values = settings.all()?;
    let rows: Vec<Vec<String>> = SETTING_META
        .iter()
        .zip(values)
        .map(|(meta, (_, current))| {
            let default = (meta.default)();
            vec![
                meta.key.to_string(),
                default.kind().name().to_string(),
                current.to_string(),
                default.to_string(),
                meta.description.to_string(),
            ]
        })
        .collect();
    write!(
        io.out,
        "{}",
        render_table(
            "ProbeTerm Settings",
            &["Key", "Type", "Current Value", "Default", "Description"],
            &rows
        )
    )?;
    Ok(0)
}

fn unknown_key(key: &str) -> CliError {
    CliError::failed(format!(
        "Unknown setting key: {key}\nUse `probeterm settings` to see all available keys."
    ))
}

pub fn settings_get(args: SettingsGetArgs, io: &mut Io<'_>) -> CmdResult {
    let settings = load_settings(args.env_file.as_deref())?;
    let meta = setting_meta(&args.key).ok_or_else(|| unknown_key(&args.key))?;
    let default = (meta.default)();
    let value = settings.get(meta.key, default.kind())?;
    writeln!(io.out, "Key:           {}", meta.key)?;
    writeln!(io.out, "Type:          {}", default.kind().name())?;
    writeln!(io.out, "Current value: {value}")?;
    writeln!(io.out, "Default:       {default}")?;
    writeln!(io.out, "Description:   {}", meta.description)?;
    writeln!(io.out, "From file:     {}", settings.env_path.display())?;
    Ok(0)
}

pub fn settings_set(args: SettingsSetArgs, io: &mut Io<'_>) -> CmdResult {
    let Some((key, raw)) = args.kv.split_once('=') else {
        return Err(CliError::failed(
            "Invalid format. Use KEY=VALUE, e.g. SERIAL_DEFAULT_BAUDRATE=921600",
        ));
    };
    let (key, raw) = (key.trim(), raw.trim());
    let meta = setting_meta(key).ok_or_else(|| unknown_key(key))?;
    let mut settings = load_settings(args.env_file.as_deref())?;
    let kind = (meta.default)().kind();
    let parsed = parse_env_value(raw, kind).map_err(|e| {
        CliError::failed(format!(
            "Invalid value for {key} ({}): {}",
            kind.name(),
            e.message
        ))
    })?;
    let old = settings.get(key, kind)?;
    settings.set(key, parsed.clone())?;
    writeln!(io.out, "Set {key} = {parsed}")?;
    writeln!(
        io.out,
        "  Old: {old}  |  Type: {}  |  Description: {}",
        kind.name(),
        meta.description
    )?;
    writeln!(io.out, "  File: {}", settings.env_path.display())?;
    if key.starts_with("SERIAL_DEFAULT_") {
        writeln!(
            io.out,
            "  Hint: Serial commands will use this new default unless overridden by CLI flags."
        )?;
    }
    Ok(0)
}

pub fn settings_init(args: SettingsInitArgs, io: &mut Io<'_>) -> CmdResult {
    let path = find_env_path(args.env_file.as_deref())?;
    if path.exists() && !args.force {
        writeln!(
            io.out,
            "{} already exists. Use --force to overwrite.",
            path.display()
        )?;
        return Ok(0);
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let mut lines = vec![
        "# ProbeTerm - Settings".to_string(),
        format!("# Generated by ProbeTerm v{}", probex_domain::APP_VERSION),
        format!("# {}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S")),
        "#".into(),
        "# Uncomment and modify any line to override the default value.".into(),
        "# Run 'probeterm settings' to see current values.".into(),
        String::new(),
    ];
    for meta in SETTING_META {
        let default = (meta.default)();
        lines.push(format!("# {}", meta.description));
        lines.push(format!(
            "# Type: {}  |  Default: {default}",
            default.kind().name()
        ));
        lines.push(format!("# {}=", meta.key));
        lines.push(String::new());
    }
    std::fs::write(&path, lines.join("\n"))?;
    writeln!(io.out, "Created {}", path.display())?;
    writeln!(
        io.out,
        "\nEdit the file, then run `probeterm settings` to see your changes."
    )?;
    writeln!(
        io.out,
        "Use `probeterm settings set KEY=VALUE` to change values from the CLI."
    )?;
    Ok(0)
}
