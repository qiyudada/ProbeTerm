//! `probeterm mcp` command-line flags (the Python `build_arg_parser`).

use crate::routing::{parse_session_targets, SessionRouting, SessionTarget};

pub const USAGE: &str =
    "usage: probeterm mcp [-h] [--session-endpoint SESSION_ENDPOINT] [--session-id SESSION_ID]
                  [--agent-id AGENT_ID] [--session-port SESSION_PORT]
                  [--session-baud SESSION_BAUD] [--session-targets SESSION_TARGETS]
                  [--memory-boards JSON] [--memory-file-access] [--timeout TIMEOUT]
                  [--token-env TOKEN_ENV]

Serve the ProbeTerm tools over MCP on stdio. With no options the tools open serial
ports themselves; with --session-endpoint they drive serial sessions the ProbeTerm
desktop app already holds, so the app can show every command.

options:
  -h, --help            show this help message and exit
  --session-endpoint SESSION_ENDPOINT
                        Base URL of the ProbeTerm desktop app, e.g. http://127.0.0.1:38471
                        (env PROBEX_SESSION_ENDPOINT)
  --session-id SESSION_ID
                        Session id to drive. Required together with --session-endpoint.
                        (env PROBEX_SESSION_ID)
  --agent-id AGENT_ID   (env PROBEX_AGENT_ID)
  --session-port SESSION_PORT
                        The port this session holds; requests naming another are refused.
                        (env PROBEX_SESSION_PORT)
  --session-baud SESSION_BAUD
                        The session's baud rate; requests naming another are refused.
                        (env PROBEX_SESSION_BAUD)
  --session-targets SESSION_TARGETS
                        JSON list of additional already-open ProbeTerm sessions this
                        attachment may select. (env PROBEX_SESSION_TARGETS)
  --memory-boards JSON  JSON list of Work Memory board ids this attachment may query.
                        (env PROBEX_MEMORY_BOARDS)
  --memory-file-access  The agent runs on this host and can grep Work Memory day files.
                        Keeps only work_memory_info in the MCP tool list.
                        (env PROBEX_MEMORY_FILE_ACCESS)
  --timeout TIMEOUT     Seconds to wait for the desktop app before giving up (default 300).
                        (env PROBEX_SESSION_TIMEOUT)
  --token-env TOKEN_ENV
                        Environment variable holding the API token (default
                        PROBEX_SESSION_TOKEN). The token is never accepted on argv.
";

/// Parsed `probeterm mcp` arguments. Defaults come from the `PROBEX_SESSION_*`
/// environment variables, exactly as in Python; the token is only ever read
/// from the environment (argv is world-readable via `ps`).
#[derive(Clone, PartialEq)]
pub struct McpArgs {
    pub help: bool,
    pub session_endpoint: String,
    pub session_id: String,
    pub agent_id: String,
    pub session_port: String,
    pub session_baud: String,
    pub session_targets: String,
    pub memory_boards: String,
    pub memory_file_access: bool,
    pub timeout_s: f64,
    pub token_env: String,
    /// The value of `token_env` at parse time.
    pub token: String,
}

impl std::fmt::Debug for McpArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpArgs")
            .field("help", &self.help)
            .field("session_endpoint", &self.session_endpoint)
            .field("session_id", &self.session_id)
            .field("agent_id", &self.agent_id)
            .field("session_port", &self.session_port)
            .field("session_baud", &self.session_baud)
            .field("session_targets", &self.session_targets)
            .field("memory_boards", &self.memory_boards)
            .field("memory_file_access", &self.memory_file_access)
            .field("timeout_s", &self.timeout_s)
            .field("token_env", &self.token_env)
            .field(
                "token",
                &if self.token.is_empty() {
                    ""
                } else {
                    "<redacted>"
                },
            )
            .finish()
    }
}

impl McpArgs {
    /// Parse the arguments that follow the `mcp` subcommand, with defaults
    /// from the process environment. Invalid routing combinations are
    /// rejected here, so the error can be printed before stdio is touched.
    pub fn parse(args: &[String]) -> Result<McpArgs, String> {
        Self::parse_with_env(args, |key| std::env::var(key).ok())
    }

    /// [`McpArgs::parse`] with an explicit environment lookup.
    pub fn parse_with_env(
        args: &[String],
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<McpArgs, String> {
        let env_or = |key: &str| env(key).unwrap_or_default();
        let mut parsed = McpArgs {
            help: false,
            session_endpoint: env_or("PROBEX_SESSION_ENDPOINT"),
            session_id: env_or("PROBEX_SESSION_ID"),
            agent_id: env_or("PROBEX_AGENT_ID"),
            session_port: env_or("PROBEX_SESSION_PORT"),
            session_baud: env_or("PROBEX_SESSION_BAUD"),
            session_targets: env_or("PROBEX_SESSION_TARGETS"),
            memory_boards: env_or("PROBEX_MEMORY_BOARDS"),
            memory_file_access: env("PROBEX_MEMORY_FILE_ACCESS")
                .is_some_and(|value| truthy_env(&value)),
            timeout_s: 300.0,
            token_env: "PROBEX_SESSION_TOKEN".into(),
            token: String::new(),
        };
        let mut timeout_text = env("PROBEX_SESSION_TIMEOUT");

        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            index += 1;
            if arg == "-h" || arg == "--help" {
                parsed.help = true;
                continue;
            }
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) if arg.starts_with("--") => (flag, Some(value.to_string())),
                _ => (arg.as_str(), None),
            };
            if flag == "--memory-file-access" {
                parsed.memory_file_access = match inline.as_deref() {
                    Some(value) => parse_bool(value)?,
                    None => true,
                };
                continue;
            }
            let known = [
                "--session-endpoint",
                "--session-id",
                "--agent-id",
                "--session-port",
                "--session-baud",
                "--session-targets",
                "--memory-boards",
                "--timeout",
                "--token-env",
            ];
            if !known.contains(&flag) {
                return Err(format!("unrecognized arguments: {arg}"));
            }
            let value = match inline {
                Some(value) => value,
                None => {
                    let Some(value) = args.get(index) else {
                        return Err(format!("argument {flag}: expected one argument"));
                    };
                    index += 1;
                    value.clone()
                }
            };
            match flag {
                "--session-endpoint" => parsed.session_endpoint = value,
                "--session-id" => parsed.session_id = value,
                "--agent-id" => parsed.agent_id = value,
                "--session-port" => parsed.session_port = value,
                "--session-baud" => parsed.session_baud = value,
                "--session-targets" => parsed.session_targets = value,
                "--memory-boards" => parsed.memory_boards = value,
                "--timeout" => timeout_text = Some(value),
                _ => parsed.token_env = value,
            }
        }

        if let Some(text) = timeout_text {
            parsed.timeout_s = text
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())
                .ok_or_else(|| format!("argument --timeout: invalid float value: '{text}'"))?;
        }
        parsed.token = env(&parsed.token_env).unwrap_or_default();
        if !parsed.help {
            parsed.session_routing()?;
        }
        Ok(parsed)
    }

    /// The routing these flags describe: `None` when no endpoint was given.
    pub fn session_routing(&self) -> Result<Option<SessionRouting>, String> {
        if self.session_endpoint.is_empty() {
            if !self.session_id.is_empty()
                || !self.agent_id.is_empty()
                || !self.session_targets.is_empty()
                || !self.memory_boards.is_empty()
                || self.memory_file_access
            {
                return Err(
                    "--session-id/--agent-id/--session-targets are only meaningful with --session-endpoint"
                        .into(),
                );
            }
            return Ok(None);
        }
        if self.session_id.is_empty() {
            return Err("--session-endpoint requires --session-id".into());
        }
        let mut targets = parse_session_targets(&self.session_targets)?;
        let baud_text = self.session_baud.trim();
        let baudrate = if baud_text.is_empty() {
            None
        } else {
            Some(baud_text.parse::<i64>().map_err(|_| {
                format!(
                    "invalid literal for int() with base 10: '{}'",
                    self.session_baud
                )
            })?)
        };
        let default_target =
            SessionTarget::new(self.session_id.clone(), self.session_port.clone(), baudrate);
        if !targets.is_empty()
            && !targets
                .iter()
                .any(|target| target.session_id == default_target.session_id)
        {
            return Err("--session-targets must include --session-id".into());
        }
        if targets.is_empty() {
            targets.push(default_target.clone());
        }
        Ok(Some(SessionRouting {
            endpoint: self.session_endpoint.clone(),
            session_id: self.session_id.clone(),
            token: self.token.clone(),
            agent_id: self.agent_id.clone(),
            port: default_target.port,
            baudrate: default_target.baudrate,
            timeout_s: self.timeout_s,
            targets,
            memory_access: !self.memory_boards.trim().is_empty(),
            memory_board_ids: parse_memory_boards(&self.memory_boards)?,
            memory_file_access: self.memory_file_access,
        }))
    }
}

fn truthy_env(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn parse_bool(value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(format!("invalid boolean value: '{value}'")),
    }
}

fn parse_memory_boards(value: &str) -> Result<Vec<String>, String> {
    let text = value.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let parsed: serde_json::Value = serde_json::from_str(text)
        .map_err(|_| "--memory-boards must be a JSON list of board ids".to_string())?;
    let serde_json::Value::Array(items) = parsed else {
        return Err("--memory-boards must be a JSON list of board ids".into());
    };
    let mut ids = Vec::new();
    for item in items {
        let Some(id) = item.as_str().map(str::trim).filter(|id| !id.is_empty()) else {
            return Err("--memory-boards entries must be non-empty strings".into());
        };
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            return Err(format!("invalid Work Memory board id: {id}"));
        }
        if !ids.iter().any(|known: &String| known == id) {
            ids.push(id.to_string());
        }
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn no_endpoint_leaves_routing_off() {
        let args = McpArgs::parse_with_env(&[], no_env).unwrap();
        assert_eq!(args.session_routing().unwrap(), None);
    }

    #[test]
    fn routing_requires_a_session_id() {
        let err = McpArgs::parse_with_env(
            &argv(&["--session-endpoint", "http://127.0.0.1:38471"]),
            no_env,
        )
        .unwrap_err();
        assert!(err.contains("requires --session-id"));
    }

    #[test]
    fn session_flags_without_an_endpoint_are_refused() {
        let err = McpArgs::parse_with_env(&argv(&["--session-id", "s"]), no_env).unwrap_err();
        assert!(err.contains("only meaningful with --session-endpoint"));
    }

    #[test]
    fn the_token_comes_from_the_environment_only() {
        let env = |key: &str| (key == "PROBEX_SESSION_TOKEN").then(|| "tok_from_env".to_string());
        let args = McpArgs::parse_with_env(
            &argv(&[
                "--session-endpoint",
                "http://127.0.0.1:38471",
                "--session-id=sess_abc",
                "--session-port",
                "/dev/ttyUSB0",
                "--session-baud",
                "921600",
            ]),
            env,
        )
        .unwrap();
        let routing = args.session_routing().unwrap().unwrap();
        assert_eq!(routing.token, "tok_from_env");
        assert_eq!(routing.baudrate, Some(921600));
        assert_eq!(
            routing.targets,
            vec![SessionTarget::new("sess_abc", "/dev/ttyUSB0", Some(921600))]
        );
        assert!(!format!("{args:?}").contains("tok_from_env"));
        assert!(McpArgs::parse_with_env(&argv(&["--token", "x"]), no_env).is_err());
    }

    #[test]
    fn targets_come_from_the_environment_and_must_include_the_session() {
        let targets = r#"[{"session_id":"sess_a","port":"COM3","baudrate":115200},{"session_id":"sess_b","port":"COM4","baudrate":null}]"#;
        let env = |key: &str| match key {
            "PROBEX_SESSION_TARGETS" => Some(targets.to_string()),
            "PROBEX_SESSION_ENDPOINT" => Some("http://127.0.0.1:1".to_string()),
            _ => None,
        };
        let args =
            McpArgs::parse_with_env(&argv(&["--session-id", "sess_b", "--timeout", "5"]), env)
                .unwrap();
        let routing = args.session_routing().unwrap().unwrap();
        assert_eq!(routing.targets.len(), 2);
        assert_eq!(routing.default_target().port, "COM4");
        assert_eq!(routing.timeout_s, 5.0);

        let err = McpArgs::parse_with_env(&argv(&["--session-id", "sess_x"]), env).unwrap_err();
        assert!(err.contains("must include --session-id"));
    }

    #[test]
    fn memory_file_access_keeps_local_grep_mode_explicit() {
        let args = McpArgs::parse_with_env(
            &argv(&[
                "--session-endpoint",
                "http://127.0.0.1:1",
                "--session-id",
                "sess_a",
                "--memory-boards",
                "[\"bench_a\"]",
                "--memory-file-access",
            ]),
            no_env,
        )
        .unwrap();
        let routing = args.session_routing().unwrap().unwrap();
        assert!(routing.memory_access);
        assert!(routing.memory_file_access);
        assert_eq!(routing.memory_board_ids, vec!["bench_a"]);

        let env = |key: &str| match key {
            "PROBEX_SESSION_ENDPOINT" => Some("http://127.0.0.1:1".into()),
            "PROBEX_SESSION_ID" => Some("sess_a".into()),
            "PROBEX_MEMORY_BOARDS" => Some("[\"bench_a\"]".into()),
            "PROBEX_MEMORY_FILE_ACCESS" => Some("1".into()),
            _ => None,
        };
        let routing = McpArgs::parse_with_env(&[], env)
            .unwrap()
            .session_routing()
            .unwrap()
            .unwrap();
        assert!(routing.memory_file_access);
        assert!(McpArgs::parse_with_env(&argv(&["--memory-file-access"]), no_env).is_err());
    }
}
