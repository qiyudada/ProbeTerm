//! Tool schemas, identical to `TOOL_DEFINITIONS` / `tool_definitions()` in
//! `mcp_server.py` (agents and prompts depend on the names and fields).

use probex_analysis::purity::{DEFAULT_CONTEXT_LINES, DEFAULT_LEVEL, DEFAULT_MAX_EVENTS, LEVELS};
use serde_json::{json, Value};

use crate::routing::SessionRouting;

/// Every tool name, in definition order.
pub const TOOL_NAMES: [&str; 22] = [
    "serial_list_ports",
    "usb_device_tree",
    "serial_send",
    "serial_capture",
    "session_info",
    "serial_read",
    "log_digest",
    "log_slice",
    "log_grep",
    "observe_run",
    "ssh_exec",
    "scan_log",
    "skill_search",
    "serial_reset",
    "terminal_act",
    "serial_send_file",
    "session_screen",
    "session_list",
    "work_memory_info",
    "work_memory_search",
    "work_memory_context",
    "work_memory_day",
];

/// Tools whose `port` argument selects only among sessions already open in ProbeTerm.
const ROUTED_PORT_OPTIONAL: [&str; 5] = [
    "serial_send",
    "serial_capture",
    "serial_reset",
    "terminal_act",
    "session_screen",
];
/// Tools that make no sense while the desktop app owns the ports.
const ROUTED_HIDDEN: [&str; 2] = ["serial_list_ports", "usb_device_tree"];
/// Tools that only make sense against a live ProbeTerm session.
pub const ROUTED_ONLY: [&str; 11] = [
    "session_info",
    "serial_read",
    "serial_reset",
    "terminal_act",
    "serial_send_file",
    "session_screen",
    "session_list",
    "work_memory_info",
    "work_memory_search",
    "work_memory_context",
    "work_memory_day",
];

fn focus_schema(description: Option<&str>) -> Value {
    let mut schema = json!({"type": "array"});
    if let Some(description) = description {
        schema["description"] = json!(description);
    }
    schema["items"] = json!({
        "type": "object",
        "properties": {
            "name": {"type": "string"},
            "pattern": {"type": "string"},
            "is_regex": {"type": "boolean", "default": false},
            "severity": {"type": "string"},
        },
        "required": ["name", "pattern"],
    });
    schema
}

/// `TOOL_DEFINITIONS`: the standalone schemas, routed-only tools included.
pub fn base_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "serial_list_ports",
            "description": "List serial ports available on this machine. Use this to discover the module's debug UART before sending AT commands.",
            "inputSchema": {"type": "object", "properties": {}},
        }),
        json!({
            "name": "usb_device_tree",
            "description": "The machine's USB topology: host controllers, hubs, ports, devices and interfaces, with each serial interface's role (AT port, diag port, data channel...) and the evidence behind that label. Use it to decide which tty to talk to before sending anything. Read-only: it never opens a port or probes the device. A role carries role_confidence (high/medium/low) and role_basis (the reasons) -- quote the basis when you tell the user what a port is, and do not treat a low confidence label as an established fact. Without 'node' it returns the whole tree (descriptors omitted unless 'descriptors' is true); with 'node' it returns that one node including its descriptor field tables. Ports with a tty are the jump-off points.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "node": {
                        "type": "string",
                        "description": "A node id from an earlier call: 3-4.2 for a device, 3-4.2:1.2 for one of its interfaces, usb1-port1 for a port. Omit for the whole tree.",
                    },
                    "descriptors": {
                        "type": "boolean",
                        "default": false,
                        "description": "Include the parsed descriptor field tables for every node. Large; leave false and use 'node' to inspect one node instead.",
                    },
                },
            },
        }),
        json!({
            "name": "serial_send",
            "description": "Open a serial port, send one line (e.g. an AT command), optionally wait and return the response, then close the port. DTR/RTS are held low by default to avoid resetting the module.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "port": {"type": "string", "description": "Serial port, e.g. COM3 or /dev/ttyUSB0"},
                    "text": {"type": "string", "description": "Text/AT command to send"},
                    "baudrate": {"type": "integer", "default": 115200},
                    "line_ending": {
                        "type": "string",
                        "enum": ["none", "cr", "lf", "crlf"],
                        "default": "crlf",
                    },
                    "read_response": {"type": "boolean", "default": true},
                    "response_timeout": {"type": "number", "default": 2.0},
                    "hex": {"type": "boolean", "default": false},
                },
                "required": ["port", "text"],
            },
        }),
        json!({
            "name": "serial_capture",
            "description": "Record the module's serial output for a bounded window and return a purified digest plus a capture_id. This is the primary way to get log evidence. Repeated lines are folded (text kept, count recorded), time gaps are marked inline, and the result carries provenance including raw_sha256 and trust_warnings -- read those before concluding anything from the log. Pass duration_s, until_pattern or max_bytes; without one of them the call is refused.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "port": {"type": "string", "description": "Serial port, e.g. /dev/ttyUSB0"},
                    "baudrate": {"type": "integer", "default": 115200},
                    "duration_s": {"type": "number", "description": "Record for this many seconds"},
                    "until_pattern": {
                        "type": "string",
                        "description": "Stop as soon as a line matches this (e.g. 'login:')",
                    },
                    "until_is_regex": {"type": "boolean", "default": false},
                    "until_timeout_s": {
                        "type": "number",
                        "description": "Give up waiting for until_pattern after this long (default 30s)",
                    },
                    "max_bytes": {"type": "integer", "description": "Stop after this many bytes"},
                    "level": {
                        "type": "string",
                        "enum": LEVELS,
                        "default": DEFAULT_LEVEL,
                        "description": "L1 full, L2 folded (default), L3 event windows, L4 events only",
                    },
                    "focus": focus_schema(Some("Extra patterns to treat as events")),
                    "dtr": {"type": "boolean", "default": false},
                    "rts": {"type": "boolean", "default": false},
                },
                "required": ["port"],
            },
        }),
        json!({
            "name": "session_info",
            "description": "Describe the current or explicitly named live ProbeTerm session: port, baud rate, framing, connection state, when it started, and how many log bytes have been collected. Call this first to orient yourself; it is read-only and never touches the port. Only available when the server was started with --session-endpoint.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "port": {
                        "type": "string",
                        "description": "Optional. Omit for ProbeTerm's currently selected session; name another already-open port to select it.",
                    },
                },
            },
        }),
        json!({
            "name": "serial_read",
            "description": "Read the tail of the log ProbeTerm has already collected for this session. Unlike serial_capture this waits for nothing and consumes nothing -- it is how you catch up on output that arrived before you attached, or re-read a reply without sending the command again. 'truncated' says whether earlier bytes were left out. Only available when the server was started with --session-endpoint.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "port": {
                        "type": "string",
                        "description": "Optional. Omit for the currently selected session; name another already-open ProbeTerm port to select it.",
                    },
                    "tail_bytes": {
                        "type": "integer",
                        "default": 16384,
                        "description": "How many trailing bytes to return (256..1048576)",
                    },
                    "tail_lines": {
                        "type": "integer",
                        "default": 0,
                        "description": "Return only the last N lines (1..5000); 0 means no line limit",
                    },
                },
            },
        }),
        json!({
            "name": "log_digest",
            "description": "Summarise an existing capture without re-reading the port. Accepts a capture_id from serial_capture or observe_run, or a plain log file path (which is imported and content-addressed, so importing the same file twice is free). Levels are nested: L1 everything, L2 folded, L3 event windows, L4 events only. Start at L4 and step down only if the events are not enough.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "capture": {"type": "string", "description": "Capture id or log file path"},
                    "level": {"type": "string", "enum": LEVELS, "default": DEFAULT_LEVEL},
                    "focus": focus_schema(None),
                    "since_line": {"type": "integer"},
                    "until_line": {"type": "integer"},
                    "context_lines": {"type": "integer", "default": DEFAULT_CONTEXT_LINES},
                    "max_events": {"type": "integer", "default": DEFAULT_MAX_EVENTS},
                },
                "required": ["capture"],
            },
        }),
        json!({
            "name": "log_slice",
            "description": "Return the exact lines around a pattern match or line number. Use this instead of pulling a whole capture into context once a digest has told you roughly where to look. Use the line numbers reported by log_digest or log_grep as the anchor.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "capture": {"type": "string"},
                    "pattern": {"type": "string"},
                    "is_regex": {"type": "boolean", "default": false},
                    "line_no": {"type": "integer"},
                    "context": {"type": "integer", "default": 5, "description": "Lines either side"},
                    "max_windows": {"type": "integer", "default": 10},
                },
                "required": ["capture"],
            },
        }),
        json!({
            "name": "log_grep",
            "description": "Find matching lines in a capture and return them with line numbers only, no surrounding body. Cheapest way to count and locate occurrences.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "capture": {"type": "string"},
                    "pattern": {"type": "string"},
                    "is_regex": {"type": "boolean", "default": false},
                    "max_hits": {"type": "integer", "default": 100},
                },
                "required": ["capture", "pattern"],
            },
        }),
        json!({
            "name": "observe_run",
            "description": "Run an assertion pass against live serial output and return a PASS/FAIL verdict with evidence. This is the objective oracle for the debugging loop: after applying a fix, re-run the same spec to check the fix actually landed. The spec follows the observe.yaml schema and can be passed inline via 'spec' or as a file via 'config_path'. Needs a bounded window (duration_s or capture_duration).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "config_path": {"type": "string", "description": "Path to an observe.yaml"},
                    "spec": {
                        "type": "object",
                        "description": "Inline observe spec: session, port, baudrate, capture_duration, watch[], expect[], absence[], verify_script",
                    },
                    "port": {"type": "string", "description": "Override the spec's port"},
                    "baudrate": {"type": "integer"},
                    "duration_s": {"type": "number", "description": "Override the capture window"},
                    "dtr": {"type": "boolean", "default": false},
                    "rts": {"type": "boolean", "default": false},
                },
            },
        }),
        json!({
            "name": "ssh_exec",
            "description": "Run a one-shot command on a remote Linux host (e.g. the SDK build server) over SSH and return stdout/stderr/exit code.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "host": {"type": "string", "description": "SSH server hostname or IP"},
                    "command": {"type": "string", "description": "Remote command to execute"},
                    "user": {"type": "string", "description": "SSH username"},
                    "password": {"type": "string", "description": "SSH password"},
                    "port": {"type": "integer", "default": 22},
                    "key_file": {"type": "string", "description": "Private key path"},
                    "timeout": {"type": "number", "default": 10.0},
                },
                "required": ["host", "command"],
            },
        }),
        json!({
            "name": "scan_log",
            "description": "Scan a serial log file for built-in failure patterns (kernel panic, OOM, modem crash, network registration failure, AT timeout, etc.).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "log_file": {"type": "string", "description": "Path to the serial log file"},
                },
                "required": ["log_file"],
            },
        }),
        json!({
            "name": "skill_search",
            "description": "Search the local knowledge corpus (SDK API docs, FAQ, AT error codes and command presets) for relevant Markdown docs. Defaults to the workspace knowledge/ and commands/ directories. Returns matching docs with title, path and snippet.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Keyword to search"},
                    "root": {"type": "string", "description": "Search only this directory instead of the workspace corpus"},
                    "limit": {"type": "integer", "default": 10},
                },
                "required": ["query"],
            },
        }),
        json!({
            "name": "serial_reset",
            "description": "Reset the authorised device through a serial control line or BREAK. DTR/RTS pulse is released automatically; the action still follows the desktop app's audit and scope checks.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "port": {"type": "string", "description": "Authorised port; required when several ports are attached"},
                    "method": {"type": "string", "enum": ["dtr", "rts", "break"], "default": "dtr"},
                    "release_ms": {"type": "integer", "default": 100, "description": "Pulse duration, 20..5000 ms"},
                },
            },
        }),
        json!({
            "name": "terminal_act",
            "description": "Send ordered terminal actions such as text, Enter, Escape, Ctrl+C and arrow keys, then optionally wait for output. Use this for U-Boot menus, login prompts and full-screen programs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "port": {"type": "string", "description": "Authorised port; required when several ports are attached"},
                    "actions": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 64,
                        "items": {
                            "oneOf": [
                                {"type": "object", "properties": {"type": {"const": "text"}, "text": {"type": "string"}}, "required": ["type", "text"]},
                                {"type": "object", "properties": {"type": {"const": "key"}, "key": {"type": "string"}}, "required": ["type", "key"]},
                                {"type": "object", "properties": {"type": {"const": "wait_for"}, "pattern": {"type": "string"}, "timeout_ms": {"type": "integer"}}, "required": ["type", "pattern"]},
                                {"type": "object", "properties": {"type": {"const": "wait_idle"}, "idle_ms": {"type": "integer"}, "timeout_ms": {"type": "integer"}}, "required": ["type"]}
                            ]
                        }
                    },
                    "response_timeout_ms": {"type": "integer", "default": 5000},
                },
                "required": ["actions"],
            },
        }),
        json!({
            "name": "serial_send_file",
            "description": "Send a local file to the authorised serial session with RAW, XMODEM, YMODEM or ZMODEM. The desktop app must be able to read local_path, and the file size is bounded before transfer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "port": {"type": "string", "description": "Authorised port; required when several ports are attached"},
                    "local_path": {"type": "string", "description": "Absolute local file path visible to the desktop app"},
                    "protocol": {"type": "string", "enum": ["raw", "xmodem", "ymodem", "zmodem"], "default": "xmodem"},
                    "max_bytes": {"type": "integer", "default": 16777216, "description": "Refuse files larger than this, up to 64 MiB"},
                    "timeout_s": {"type": "number", "default": 120},
                },
                "required": ["local_path"],
            },
        }),
        json!({
            "name": "session_screen",
            "description": "Read the terminal screen currently rendered by the desktop app, including alternate-screen applications. This is a view for orientation; use captures for evidence.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "port": {"type": "string", "description": "Authorised port; required when several ports are attached"}
                },
            },
        }),
        json!({
            "name": "session_list",
            "description": "List only the sessions in this attachment's scope, with port, type, state and note. Other sessions and USB topology are never exposed.",
            "inputSchema": {"type": "object", "properties": {}},
        }),
        json!({
            "name": "work_memory_info",
            "description": "Describe the authorised board's Work Memory: identity, available dates, event counts, recent resets/crashes, the latest event, and for local attachments a short pointer to todayFile. Local agents should grep todayFile and never read the whole file; call this only when they need the current path or counts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": {"type": "string", "description": "Required only when the attachment covers several boards"},
                },
            },
        }),
        json!({
            "name": "work_memory_search",
            "description": "Search normalised Work Memory by keyword or regular expression, with optional source/kind/date filters. Returns short before/after context and event ids; use work_memory_context for more.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": {"type": "string", "description": "Required only when the attachment covers several boards"},
                    "query": {"type": "string"},
                    "is_regex": {"type": "boolean", "default": false},
                    "case_sensitive": {"type": "boolean", "default": false},
                    "source": {"type": "string", "enum": ["device", "human", "agent", "app", "capture"]},
                    "kind": {"type": "string", "enum": ["output", "input", "connect", "disconnect", "reconnect", "reset", "failure", "capture_start", "capture_stop", "gap"]},
                    "from": {"type": "string", "description": "First local date, YYYY-MM-DD"},
                    "to": {"type": "string", "description": "Last local date, YYYY-MM-DD"},
                    "limit": {"type": "integer", "default": 50},
                    "context": {"type": "integer", "default": 3},
                },
                "required": ["query"],
            },
        }),
        json!({
            "name": "work_memory_context",
            "description": "Return the events around a Work Memory event id. Use the id returned by work_memory_search or work_memory_info.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "event_id": {"type": "string"},
                    "before": {"type": "integer", "default": 5},
                    "after": {"type": "integer", "default": 5},
                },
                "required": ["event_id"],
            },
        }),
        json!({
            "name": "work_memory_day",
            "description": "Return one local calendar day of Work Memory as compact, grep-friendly text lines ([dev], [you], [agent:...], [event:...]). For local agents, prefer grepping the todayFile path returned by work_memory_info; use this tool for remote sessions or older days.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": {"type": "string", "description": "Required only when the attachment covers several boards"},
                    "date": {"type": "string", "description": "Local date YYYY-MM-DD; defaults to today"},
                    "limit": {"type": "integer", "default": 2000, "description": "Maximum most-recent lines (0 for all, capped at 5000)"},
                },
            },
        }),
    ]
}

fn name_of(tool: &Value) -> &str {
    tool.get("name").and_then(Value::as_str).unwrap_or("")
}

/// `tool_definitions()`: the schemas for the active mode.
///
/// Under routing the port is not the caller's to pick, so the schema stops
/// saying it is; the argument is kept (it still has to match) but optional,
/// and the descriptions name the open ProbeTerm ports.
pub fn tool_definitions(routing: Option<&SessionRouting>) -> Vec<Value> {
    let Some(routing) = routing else {
        return base_definitions()
            .into_iter()
            .filter(|tool| !ROUTED_ONLY.contains(&name_of(tool)))
            .collect();
    };
    let target_ports: Vec<String> = routing
        .all_targets()
        .into_iter()
        .filter(|target| !target.port.is_empty())
        .map(|target| target.describe())
        .collect();
    let port_required = routing.requires_port();
    let current_port = routing.default_target().port;
    let current_session = if current_port.is_empty() {
        "the currently selected session".to_string()
    } else {
        format!("the currently selected session ({current_port})")
    };
    let available_ports = if target_ports.is_empty() {
        "the selected session".to_string()
    } else {
        target_ports.join(", ")
    };

    let mut definitions = Vec::new();
    for tool in base_definitions() {
        let name = name_of(&tool).to_string();
        if ROUTED_HIDDEN.contains(&name.as_str()) {
            continue;
        }
        if ROUTED_ONLY.contains(&name.as_str()) {
            let mut routed = tool.clone();
            if name.starts_with("work_memory_") {
                // Work Memory is scoped by board id, not by the selected serial
                // port. Keeping the schema free of `port` avoids asking an agent
                // for a meaningless argument when several ports are authorised.
                if !routing.memory_access || routing.memory_board_ids.is_empty() {
                    continue;
                }
                // Local agents can grep the day file and need only the small
                // pointer tool. Remote agents cannot read this machine's
                // files, so they keep the structured search/context/day tools.
                if routing.memory_file_access && name != "work_memory_info" {
                    continue;
                }
                let mode = if routing.memory_file_access {
                    "Local file access: use work_memory_info once for the current todayFile, then grep it and never read the whole file."
                } else {
                    "Remote access: use the structured Work Memory tools."
                };
                routed["description"] = json!(format!(
                    "{} {} Work Memory boards available to this attachment: {}.",
                    tool["description"].as_str().unwrap_or(""),
                    mode,
                    routing.memory_board_ids.join(", ")
                ));
                definitions.push(routed);
                continue;
            }
            routed["description"] = json!(if port_required {
                format!(
                    "{} Open ProbeTerm ports available to this attachment: {available_ports}. Several ports are authorised, so name the target port in every call.",
                    tool["description"].as_str().unwrap_or("")
                )
            } else {
                format!(
                    "{} Open ProbeTerm ports available to this attachment: {available_ports}. Omit port to use {current_session}; name another listed port to select that session.",
                    tool["description"].as_str().unwrap_or("")
                )
            });
            if port_required {
                routed["inputSchema"]["properties"]["port"]["description"] = json!(if name
                    == "session_info"
                {
                    format!("One of {available_ports}. Omit to list the authorised ports and their notes.")
                } else {
                    format!("Required: one of {available_ports}.")
                });
                if name != "session_info" {
                    routed["inputSchema"]["required"] = json!(["port"]);
                }
            }
            definitions.push(routed);
            continue;
        }
        if !ROUTED_PORT_OPTIONAL.contains(&name.as_str()) {
            definitions.push(tool);
            continue;
        }
        let mut routed = tool;
        {
            let schema = &mut routed["inputSchema"];
            let required: Vec<Value> = schema["required"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|key| key != "port")
                .collect();
            schema["required"] = Value::Array(required);
            schema["properties"]["baudrate"] = json!({
                "type": "integer",
                "description": "Optional exact baud-rate assertion; omit to use ProbeTerm's existing session settings.",
            });
        }
        let selection = if port_required {
            "Several ports are authorised: always name the target port, and ask the user when unsure which one is meant.".to_string()
        } else {
            format!("Omit port to use {current_session}; specify another listed port to select it.")
        };
        routed["description"] = json!(if name == "serial_send" {
            format!(
                "Send a command through a ProbeTerm session already open on one of these ports: {available_ports}. {selection} This does not open or close ports. Call session_info first."
            )
        } else {
            format!(
                "Capture output from a ProbeTerm session already open on one of these ports: {available_ports}. {selection} This does not open the port. Call session_info first."
            )
        });
        routed["inputSchema"]["properties"]["port"] = json!({
            "type": "string",
            "description": if port_required {
                format!("Required target port, one of the already-open ProbeTerm ports: {available_ports}. Other ports are refused.")
            } else {
                format!(
                    "Optional target port. Omit to use {current_session}; otherwise choose one of the already-open ProbeTerm ports: {available_ports}. Other ports are refused."
                )
            },
        });
        if port_required {
            if let Some(required) = routed["inputSchema"]["required"].as_array_mut() {
                required.insert(0, json!("port"));
            }
        }
        definitions.push(routed);
    }
    definitions
}
