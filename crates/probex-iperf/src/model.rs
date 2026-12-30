//! Port of `iperf-model.js`: argv, JSON normalization, text parsing,
//! diagnostics and the Markdown report. Every function mirrors its JS
//! namesake, including the loose coercions, so the payloads and the report
//! text stay identical to what app-server.js produced.

use std::path::{Component, Path, PathBuf};

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::js::{self, get, is_object_like, num, num_or0, to_number, truthy, truthy_num};

pub const IPERF_DOWNLOAD_URL: &str = "https://iperf.fr/iperf-download.php";

// ── argv ──────────────────────────────────────────────────────────────

fn is_bool(value: Option<&Value>, expected: bool) -> bool {
    matches!(value, Some(Value::Bool(b)) if *b == expected)
}

fn is_str(value: Option<&Value>, expected: &str) -> bool {
    matches!(value, Some(Value::String(s)) if s == expected)
}

fn is_blank(value: Option<&Value>) -> bool {
    matches!(value, None | Some(Value::Null)) || is_str(value, "")
}

fn lower_mode(body: &Value) -> String {
    js::string_or(get(Some(body), "mode"), "client").to_lowercase()
}

/// `iperfArgs(body)`; the error string is the JS `Error.message`.
pub fn iperf_args(body: &Value) -> Result<Vec<String>, String> {
    let b = Some(body);
    let mode = lower_mode(body);
    let mut args: Vec<String> = Vec::new();
    if mode == "server" {
        args.push("-s".into());
        if !is_bool(get(b, "oneOff"), false) {
            args.push("-1".into());
        }
    } else {
        args.push("-c".into());
        args.push(required_string(get(b, "host"), "host")?);
    }
    if is_bool(get(b, "jsonStream"), true) {
        args.push("--json-stream".into());
    } else {
        args.push("-J".into());
    }
    if is_bool(get(b, "forceflush"), true) {
        args.push("--forceflush".into());
    }
    add_integer_option(&mut args, "-p", get(b, "port"), 1.0, 65535.0)?;
    add_number_option(&mut args, "-i", get(b, "interval"), 0.0, 3600.0)?;
    if mode != "server" {
        add_number_option(&mut args, "-t", get(b, "duration"), 1.0, 86400.0)?;
        add_number_option(&mut args, "-O", get(b, "omit"), 0.0, 3600.0)?;
        add_integer_option(&mut args, "-P", get(b, "parallel"), 1.0, 256.0)?;
        add_size_option(&mut args, "-b", get(b, "bitrate"))?;
        add_dscp_option(&mut args, get(b, "dscp"))?;
        add_size_option(&mut args, "-l", get(b, "length"))?;
        add_size_option(&mut args, "-w", get(b, "window"))?;
        add_integer_option(
            &mut args,
            "--connect-timeout",
            get(b, "connectTimeoutMs"),
            1.0,
            600000.0,
        )?;
        if is_str(get(b, "protocol"), "udp") {
            args.push("-u".into());
        }
        if is_str(get(b, "protocol"), "sctp") {
            args.push("--sctp".into());
        }
        if is_bool(get(b, "bidir"), true) {
            args.push("--bidir".into());
        } else if is_bool(get(b, "reverse"), true) {
            args.push("-R".into());
        }
        if is_bool(get(b, "zerocopy"), true) {
            args.push("-Z".into());
        }
        if is_bool(get(b, "noDelay"), true) {
            args.push("-N".into());
        }
        if is_bool(get(b, "getServerOutput"), true) {
            args.push("--get-server-output".into());
        }
    }
    add_safe_text_option(&mut args, "-B", get(b, "bind"))?;
    add_safe_text_option(&mut args, "-T", get(b, "title"))?;
    add_safe_text_option(&mut args, "--extra-data", get(b, "extraData"))?;
    args.extend(extra_arg_tokens(get(b, "extraArgs"))?);
    Ok(args)
}

fn bound(x: f64) -> String {
    js::num_to_string(x)
}

fn add_integer_option(
    args: &mut Vec<String>,
    flag: &str,
    value: Option<&Value>,
    min: f64,
    max: f64,
) -> Result<(), String> {
    if is_blank(value) {
        return Ok(());
    }
    let number = to_number(value);
    if !number.is_finite() || number.trunc() != number || number < min || number > max {
        return Err(format!(
            "{flag} must be an integer in [{}, {}]",
            bound(min),
            bound(max)
        ));
    }
    args.push(flag.into());
    args.push(js::num_to_string(number));
    Ok(())
}

fn add_number_option(
    args: &mut Vec<String>,
    flag: &str,
    value: Option<&Value>,
    min: f64,
    max: f64,
) -> Result<(), String> {
    if is_blank(value) {
        return Ok(());
    }
    let number = to_number(value);
    if !number.is_finite() || number < min || number > max {
        return Err(format!(
            "{flag} must be a number in [{}, {}]",
            bound(min),
            bound(max)
        ));
    }
    args.push(flag.into());
    args.push(js::num_to_string(number));
    Ok(())
}

static SIZE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[0-9]+(?:\.[0-9]+)?[kKmMgGtT]?$").unwrap());
static CONTROL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[\x00-\x1f]").unwrap());

fn add_size_option(
    args: &mut Vec<String>,
    flag: &str,
    value: Option<&Value>,
) -> Result<(), String> {
    if is_blank(value) {
        return Ok(());
    }
    let text = js::trim(&js::to_js_string(value));
    if !SIZE_RE.is_match(&text) {
        return Err(format!(
            "{flag} must be a number with optional K/M/G/T suffix"
        ));
    }
    args.push(flag.into());
    args.push(text);
    Ok(())
}

fn add_safe_text_option(
    args: &mut Vec<String>,
    flag: &str,
    value: Option<&Value>,
) -> Result<(), String> {
    if is_blank(value) {
        return Ok(());
    }
    let text = js::trim(&js::to_js_string(value));
    if js::utf16_len(&text) > 256 || CONTROL_RE.is_match(&text) {
        return Err(format!("{flag} contains unsupported characters"));
    }
    args.push(flag.into());
    args.push(text);
    Ok(())
}

fn add_dscp_option(args: &mut Vec<String>, value: Option<&Value>) -> Result<(), String> {
    if is_blank(value) {
        return Ok(());
    }
    let text = js::trim(&js::to_js_string(value));
    let all_digits = !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
    let hex = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"));
    let octal = hex.is_none()
        && text.len() > 1
        && text.starts_with('0')
        && text.chars().all(|c| ('0'..='7').contains(&c));
    let numeric_form = all_digits || hex.is_some() || octal;
    if numeric_form {
        let parsed = if let Some(hex) = hex {
            u8::from_str_radix(hex, 16).ok()
        } else if octal {
            u8::from_str_radix(&text[1..], 8).ok()
        } else {
            text.parse::<u8>().ok()
        };
        if !matches!(parsed, Some(number) if number <= 63) {
            return Err("--dscp must be 0-63 or a DSCP name".into());
        }
    } else {
        let valid_name = text.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && text.chars().all(|c| c.is_ascii_alphanumeric());
        if !valid_name || text.len() > 16 {
            return Err("--dscp must be 0-63 or a DSCP name".into());
        }
    }
    args.push("--dscp".into());
    args.push(text);
    Ok(())
}

/// Splits a user-supplied extra-arguments line without involving a shell.
/// Quotes group spaces; backslash escapes the next character.
fn extra_arg_tokens(value: Option<&Value>) -> Result<Vec<String>, String> {
    if is_blank(value) {
        return Ok(Vec::new());
    }
    let text = js::trim(&js::to_js_string(value));
    if js::utf16_len(&text) > 1024 || CONTROL_RE.is_match(&text) {
        return Err("extraArgs contains unsupported characters or is too long".into());
    }
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut started = false;
    for ch in text.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            started = true;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            started = true;
            continue;
        }
        if let Some(active_quote) = quote {
            if ch == active_quote {
                quote = None;
            } else {
                current.push(ch);
            }
            started = true;
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            started = true;
            continue;
        }
        if ch.is_whitespace() {
            if started {
                tokens.push(std::mem::take(&mut current));
                started = false;
            }
            continue;
        }
        current.push(ch);
        started = true;
    }
    if escaped || quote.is_some() {
        return Err("extraArgs has an unterminated quote or escape".into());
    }
    if started {
        tokens.push(current);
    }
    if tokens.len() > 32 {
        return Err("extraArgs is limited to 32 arguments".into());
    }
    Ok(tokens)
}

fn required_string(value: Option<&Value>, name: &str) -> Result<String, String> {
    let text = match value {
        None | Some(Value::Null) => String::new(),
        other => js::trim(&js::to_js_string(other)),
    };
    if text.is_empty() {
        return Err(format!("{name} is required"));
    }
    Ok(text)
}

/// `iperfTimeoutMs(body)`. NaN when the body's duration/omit are not numbers,
/// as in JS; callers decide how to treat that.
pub fn iperf_timeout_ms(body: &Value) -> f64 {
    let b = Some(body);
    let duration = to_number(js::or(get(b, "duration"), Some(&json!(10))));
    let omit = num_or0(get(b, "omit"));
    let seconds = duration + omit + 20.0;
    js::min(900000.0, js::max(15000.0, (seconds * 1000.0).ceil()))
}

/// `iperfStreamTimeoutMs(body)`.
pub fn iperf_stream_timeout_ms(body: &Value) -> f64 {
    if lower_mode(body) == "server" {
        let wait = to_number(get(Some(body), "waitTimeoutMs"));
        let wait = if truthy_num(wait) { wait } else { 900000.0 };
        return js::min(1800000.0, js::max(120000.0, wait));
    }
    iperf_timeout_ms(body) + 10000.0
}

static SHELL_SAFE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[A-Za-z0-9_./:=+@%-]+$").unwrap());

pub fn shell_arg(value: &str) -> String {
    if SHELL_SAFE.is_match(value) {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// `buildCommandText(executable, args)`.
pub fn build_command_text<S: AsRef<str>>(executable: &str, args: &[S]) -> String {
    std::iter::once(executable)
        .chain(args.iter().map(AsRef::as_ref))
        .map(shell_arg)
        .collect::<Vec<_>>()
        .join(" ")
}

// ── version / capability probing ─────────────────────────────────────

const CAPABILITY_FLAGS: [(&str, &str); 12] = [
    ("jsonStream", "--json-stream"),
    ("forceflush", "--forceflush"),
    ("bidir", "--bidir"),
    ("reverse", "-R"),
    ("udp", "-u"),
    ("sctp", "--sctp"),
    ("zerocopy", "-Z"),
    ("getServerOutput", "--get-server-output"),
    ("oneOff", "--one-off"),
    ("connectTimeout", "--connect-timeout"),
    ("omit", "-O"),
    ("bind", "-B"),
];

static JSON_FLAG: Lazy<Regex> = Lazy::new(|| Regex::new(r"-J\b|--json\b").unwrap());

/// `iperfCapabilitiesFromHelp(helpText)`.
pub fn iperf_capabilities_from_help(help: &str) -> Value {
    let mut caps = Map::new();
    caps.insert("json".into(), Value::Bool(JSON_FLAG.is_match(help)));
    for (name, flag) in CAPABILITY_FLAGS {
        caps.insert(name.into(), Value::Bool(help.contains(flag)));
    }
    Value::Object(caps)
}

/// Capabilities that are fixed by the iperf3 release rather than by a build
/// option. `--forceflush` arrived in 3.7 and line-delimited `--json-stream` in
/// 3.17; for a newer release those two are enough to start a stream without a
/// second blocking `--help` probe. Older or unparseable versions return `None`
/// so the caller keeps using the authoritative help text.
pub fn iperf_capabilities_from_version(text: &str) -> Option<Value> {
    let info = iperf_version_info(text);
    let major = info.get("major").and_then(Value::as_f64).unwrap_or(0.0);
    let minor = info.get("minor").and_then(Value::as_f64).unwrap_or(0.0);
    if major < 3.0 || (major == 3.0 && minor < 17.0) {
        return None;
    }
    let mut caps = Map::new();
    caps.insert("json".into(), Value::Bool(true));
    for (name, _) in CAPABILITY_FLAGS {
        // SCTP is a build-time option even in a new release. Everything else
        // used by this page is part of the normal iperf3 3.17+ CLI.
        caps.insert(name.into(), Value::Bool(name != "sctp"));
    }
    Some(Value::Object(caps))
}

static VERSION_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"([0-9]+)\.([0-9]+)(?:\.([0-9]+))?").unwrap());

fn first_line(text: &str) -> String {
    let line = text.split('\n').next().unwrap_or("");
    js::trim(line.strip_suffix('\r').unwrap_or(line))
}

/// `iperfVersionInfo(versionText)`.
pub fn iperf_version_info(text: &str) -> Value {
    let Some(caps) = VERSION_RE.captures(text) else {
        return json!({ "text": first_line(text), "major": 0, "minor": 0, "patch": 0, "recommended": false });
    };
    let part = |i: usize| {
        caps.get(i)
            .map_or(0.0, |m| js::string_to_number(m.as_str()))
    };
    let (major, minor, patch) = (part(1), part(2), part(3));
    json!({
        "text": first_line(text),
        "major": num(major),
        "minor": num(minor),
        "patch": num(patch),
        "recommended": major > 3.0 || (major == 3.0 && minor >= 7.0),
    })
}

// ── install guidance ─────────────────────────────────────────────────

/// The Node `process.platform` name of the running OS.
pub fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
}

/// `iperfInstallPlan({ platform, hasCommand })`.
pub fn iperf_install_plan(platform: &str, has_command: impl Fn(&str) -> bool) -> Value {
    let mut commands: Vec<Value> = Vec::new();
    let cmd = |label: &str, command: &str, note: &str| json!({ "label": label, "command": command, "note": note });
    let mut firewall_note = String::new();
    if platform == "win32" {
        firewall_note = "The first run of an iperf3 server usually triggers a Windows Firewall prompt. Allow it on the private network or the peer cannot connect.".into();
        if has_command("winget") {
            commands.push(cmd(
                "winget",
                "winget install --id ar51an.iPerf3 -e --source winget",
                "Windows 10 1809+ / 11",
            ));
        }
        if has_command("choco") {
            commands.push(cmd("Chocolatey", "choco install iperf3 -y", ""));
        }
        commands.push(cmd(
            "Manual",
            "",
            &format!(
                "Download the Windows zip from {IPERF_DOWNLOAD_URL}, then put the folder holding iperf3.exe (and cygwin1.dll) on PATH, or set PROBEX_IPERF3 to iperf3.exe and restart ProbeTerm."
            ),
        ));
    } else if platform == "darwin" {
        commands.push(cmd("Homebrew", "brew install iperf3", ""));
        commands.push(cmd(
            "Manual",
            "",
            &format!("Or build from source: {IPERF_DOWNLOAD_URL}"),
        ));
    } else {
        let managers = [
            (
                "apt-get",
                "Debian / Ubuntu",
                "sudo apt update && sudo apt install -y iperf3",
            ),
            ("dnf", "RHEL / Fedora", "sudo dnf install -y iperf3"),
            ("pacman", "Arch", "sudo pacman -S --noconfirm iperf3"),
            ("zypper", "openSUSE", "sudo zypper install -y iperf3"),
        ];
        for (binary, label, command) in managers {
            if has_command(binary) {
                commands.push(cmd(label, command, ""));
            }
        }
        if commands.is_empty() {
            commands.push(cmd(
                "Manual",
                "",
                &format!("Install your distribution's iperf3 package, or build from {IPERF_DOWNLOAD_URL}."),
            ));
        }
    }
    json!({
        "platform": platform,
        "downloadUrl": IPERF_DOWNLOAD_URL,
        "note": "ProbeTerm does not install software on its own. Run one command in a terminal, then Recheck.",
        "firewallNote": firewall_note,
        "commands": commands,
    })
}

/// `iperfPeerCommand(body, { localAddress })`.
pub fn iperf_peer_command(body: &Value, local_address: &str) -> String {
    let b = Some(body);
    let mode = lower_mode(body);
    let port = to_number(get(b, "port"));
    let port = if truthy_num(port) { port } else { 5201.0 };
    let protocol = js::string_or(get(b, "protocol"), "tcp").to_lowercase();
    let direction = js::string_or(get(b, "direction"), "forward").to_lowercase();
    if mode == "server" {
        let local = if local_address.is_empty() {
            "<this-machine-ip>"
        } else {
            local_address
        };
        let mut args: Vec<String> = vec![
            "-c".into(),
            local.into(),
            "-p".into(),
            js::num_to_string(port),
        ];
        let duration = to_number(get(b, "duration"));
        if duration.is_finite() && duration > 0.0 {
            args.push("-t".into());
            args.push(js::num_to_string(js::round(duration)));
        }
        let parallel = to_number(get(b, "parallel"));
        if parallel.is_finite() && parallel > 1.0 {
            args.push("-P".into());
            args.push(js::num_to_string(js::round(parallel)));
        }
        if protocol == "udp" {
            args.push("-u".into());
            let bitrate = js::trim(&js::string_or(get(b, "bitrate"), ""));
            if !bitrate.is_empty() {
                args.push("-b".into());
                args.push(bitrate);
            }
        } else if protocol == "sctp" {
            args.push("--sctp".into());
        }
        if direction == "reverse" {
            args.push("-R".into());
        }
        if direction == "bidir" {
            args.push("--bidir".into());
        }
        return build_command_text("iperf3", &args);
    }
    let mut args: Vec<String> = vec!["-s".into(), "-p".into(), js::num_to_string(port)];
    if protocol == "sctp" {
        args.push("--sctp".into());
    }
    let bind = js::trim(&js::string_or(get(b, "bind"), ""));
    if !bind.is_empty() {
        args.push("-B".into());
        args.push(bind);
    }
    build_command_text("iperf3", &args)
}

// ── JSON normalization ───────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub name: String,
    pub sender: bool,
    pub receiver: bool,
    pub seconds: f64,
    pub bytes: f64,
    pub bits_per_second: f64,
    pub retransmits: f64,
    pub jitter_ms: f64,
    pub lost_packets: f64,
    pub packets: f64,
    pub lost_percent: f64,
    pub omitted: bool,
}

impl Summary {
    fn empty() -> Self {
        Self {
            name: "none".into(),
            ..Self::default()
        }
    }

    fn to_map(&self) -> Map<String, Value> {
        let value = json!({
            "name": self.name,
            "sender": self.sender,
            "receiver": self.receiver,
            "seconds": num(self.seconds),
            "bytes": num(self.bytes),
            "bitsPerSecond": num(self.bits_per_second),
            "retransmits": num(self.retransmits),
            "jitterMs": num(self.jitter_ms),
            "lostPackets": num(self.lost_packets),
            "packets": num(self.packets),
            "lostPercent": num(self.lost_percent),
            "omitted": self.omitted,
        });
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.to_map())
    }
}

/// `analysis.primary`: a summary plus the direction it belongs to. The empty
/// analysis has no `direction` key at all.
#[derive(Debug, Clone, PartialEq)]
pub struct Primary {
    pub summary: Summary,
    pub direction: Option<String>,
}

impl Primary {
    pub fn to_value(&self) -> Value {
        let mut map = self.summary.to_map();
        if let Some(direction) = &self.direction {
            map.insert("direction".into(), Value::String(direction.clone()));
        }
        Value::Object(map)
    }
}

/// `summaryView(...)`: one flow named by where its bytes go.
#[derive(Debug, Clone, PartialEq)]
pub struct Flow {
    pub name: String,
    pub direction: String,
    pub bytes: f64,
    pub bits_per_second: f64,
    pub seconds: f64,
    pub retransmits: f64,
    pub lost_packets: f64,
    pub packets: f64,
    pub lost_percent: f64,
    pub jitter_ms: f64,
    pub sender_measured: bool,
    pub receiver_measured: bool,
    pub combined: bool,
}

impl Flow {
    fn view(summary: &Summary, direction: &str) -> Self {
        Self {
            name: summary.name.clone(),
            direction: direction.into(),
            bytes: summary.bytes,
            bits_per_second: summary.bits_per_second,
            seconds: summary.seconds,
            retransmits: summary.retransmits,
            lost_packets: summary.lost_packets,
            packets: summary.packets,
            lost_percent: summary.lost_percent,
            jitter_ms: summary.jitter_ms,
            sender_measured: summary.sender,
            receiver_measured: summary.receiver,
            combined: false,
        }
    }

    pub fn to_value(&self) -> Value {
        let mut value = json!({
            "name": self.name,
            "direction": self.direction,
            "bytes": num(self.bytes),
            "bitsPerSecond": num(self.bits_per_second),
            "seconds": num(self.seconds),
            "retransmits": num(self.retransmits),
            "lostPackets": num(self.lost_packets),
            "packets": num(self.packets),
            "lostPercent": num(self.lost_percent),
            "jitterMs": num(self.jitter_ms),
            "senderMeasured": self.sender_measured,
            "receiverMeasured": self.receiver_measured,
        });
        if self.combined {
            value["combined"] = Value::Bool(true);
        }
        value
    }

    fn to_summary(&self) -> Summary {
        Summary {
            name: if self.name.is_empty() {
                "flow".into()
            } else {
                self.name.clone()
            },
            seconds: self.seconds,
            bytes: self.bytes,
            bits_per_second: self.bits_per_second,
            retransmits: self.retransmits,
            jitter_ms: self.jitter_ms,
            lost_packets: self.lost_packets,
            packets: self.packets,
            lost_percent: self.lost_percent,
            ..Summary::empty()
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Directions {
    pub client_to_server: Option<Flow>,
    pub server_to_client: Option<Flow>,
}

impl Directions {
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        if let Some(flow) = &self.client_to_server {
            map.insert("clientToServer".into(), flow.to_value());
        }
        if let Some(flow) = &self.server_to_client {
            map.insert("serverToClient".into(), flow.to_value());
        }
        Value::Object(map)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct IntervalStream {
    pub sender: bool,
    pub receiver: bool,
    pub omitted: bool,
    pub bytes: f64,
    pub bits_per_second: f64,
    pub retransmits: f64,
    pub jitter_ms: f64,
    pub lost_packets: f64,
    pub packets: f64,
}

/// `normalizeIperfInterval(...)` output.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Interval {
    pub start: f64,
    pub end: f64,
    pub seconds: f64,
    pub bytes: f64,
    pub bits_per_second: f64,
    pub retransmits: f64,
    pub jitter_ms: f64,
    pub lost_packets: f64,
    pub packets: f64,
    pub lost_percent: f64,
    pub omitted: bool,
    pub sender: bool,
    pub receiver: bool,
    pub streams: Vec<IntervalStream>,
}

impl Interval {
    pub fn to_value(&self) -> Value {
        let streams: Vec<Value> = self
            .streams
            .iter()
            .map(|s| {
                json!({
                    "sender": s.sender,
                    "receiver": s.receiver,
                    "omitted": s.omitted,
                    "bytes": num(s.bytes),
                    "bitsPerSecond": num(s.bits_per_second),
                    "retransmits": num(s.retransmits),
                    "jitterMs": num(s.jitter_ms),
                    "lostPackets": num(s.lost_packets),
                    "packets": num(s.packets),
                })
            })
            .collect();
        json!({
            "start": num(self.start),
            "end": num(self.end),
            "seconds": num(self.seconds),
            "bytes": num(self.bytes),
            "bitsPerSecond": num(self.bits_per_second),
            "retransmits": num(self.retransmits),
            "jitterMs": num(self.jitter_ms),
            "lostPackets": num(self.lost_packets),
            "packets": num(self.packets),
            "lostPercent": num(self.lost_percent),
            "omitted": self.omitted,
            "sender": self.sender,
            "receiver": self.receiver,
            "streams": streams,
        })
    }

    fn series_input(&self) -> SeriesInput {
        SeriesInput {
            omitted: self.omitted,
            streams: self
                .streams
                .iter()
                .map(|s| (s.omitted, s.sender, s.bits_per_second))
                .collect(),
            start: self.start,
            end: self.end,
            bits_per_second: self.bits_per_second,
            retransmits: self.retransmits,
            lost_packets: self.lost_packets,
            packets: self.packets,
            lost_percent: self.lost_percent,
            jitter_ms: self.jitter_ms,
        }
    }
}

/// `Number(a || b || 0)`.
fn num2(a: Option<&Value>, b: Option<&Value>) -> f64 {
    num_or0(js::or(a, b))
}

/// `normalizeIperfInterval(interval)`.
pub fn normalize_iperf_interval(interval: &Value) -> Option<Interval> {
    let iv = Some(interval);
    if !truthy(iv) {
        return None;
    }
    let picked;
    let sum = if truthy(get(iv, "sum")) {
        get(iv, "sum")?
    } else {
        picked = pick_stream_sum(get(iv, "streams"))?;
        &picked
    };
    let s = Some(sum);
    let streams = match get(iv, "streams") {
        Some(Value::Array(items)) => items
            .iter()
            .filter(|item| item.is_object() || item.is_array())
            .map(|item| {
                let st = Some(item);
                IntervalStream {
                    sender: is_bool(get(st, "sender"), true),
                    receiver: is_bool(get(st, "receiver"), true),
                    omitted: is_bool(get(st, "omitted"), true),
                    bytes: num_or0(get(st, "bytes")),
                    bits_per_second: num2(get(st, "bits_per_second"), get(st, "bitsPerSecond")),
                    retransmits: num_or0(get(st, "retransmits")),
                    jitter_ms: num2(get(st, "jitter_ms"), get(st, "jitterMs")),
                    lost_packets: num2(get(st, "lost_packets"), get(st, "lostPackets")),
                    packets: num_or0(get(st, "packets")),
                }
            })
            .collect(),
        _ => Vec::new(),
    };
    Some(Interval {
        start: num_or0(get(s, "start")),
        end: num_or0(get(s, "end")),
        seconds: num_or0(get(s, "seconds")),
        bytes: num_or0(get(s, "bytes")),
        bits_per_second: num2(get(s, "bits_per_second"), get(s, "bitsPerSecond")),
        retransmits: num_or0(get(s, "retransmits")),
        jitter_ms: num2(get(s, "jitter_ms"), get(s, "jitterMs")),
        lost_packets: num2(get(s, "lost_packets"), get(s, "lostPackets")),
        packets: num_or0(get(s, "packets")),
        lost_percent: num2(get(s, "lost_percent"), get(s, "lostPercent")),
        omitted: is_bool(get(s, "omitted"), true),
        sender: is_bool(get(s, "sender"), true),
        receiver: is_bool(get(s, "receiver"), true),
        streams,
    })
}

fn pick_stream_sum(streams: Option<&Value>) -> Option<Value> {
    let items = match streams {
        Some(Value::Array(items)) if !items.is_empty() => items,
        _ => return None,
    };
    let mut start = f64::INFINITY;
    let (mut end, mut seconds, mut bytes, mut bps) = (0.0, 0.0, 0.0, 0.0);
    let (mut retransmits, mut jitter, mut lost, mut packets) = (0.0, 0.0, 0.0, 0.0);
    for stream in items {
        let st = Some(stream);
        if !is_object_like(st) || truthy(get(st, "omitted")) {
            return None;
        }
        start = js::min(start, num_or0(get(st, "start")));
        end = js::max(end, num_or0(get(st, "end")));
        seconds = js::max(seconds, num_or0(get(st, "seconds")));
        bytes += num_or0(get(st, "bytes"));
        bps += num_or0(get(st, "bits_per_second"));
        retransmits += num_or0(get(st, "retransmits"));
        jitter = js::max(jitter, num_or0(get(st, "jitter_ms")));
        lost += num_or0(get(st, "lost_packets"));
        packets += num_or0(get(st, "packets"));
    }
    if !start.is_finite() {
        start = 0.0;
    }
    // Carried as JSON so the same reader handles both; NaN becomes null, which
    // reads back as 0 exactly like `Number(NaN || 0)`.
    Some(json!({
        "start": num(start), "end": num(end), "seconds": num(seconds), "bytes": num(bytes),
        "bits_per_second": num(bps), "retransmits": num(retransmits), "jitter_ms": num(jitter),
        "lost_packets": num(lost), "packets": num(packets),
    }))
}

fn extract_iperf_summary(end: Option<&Value>) -> Vec<Summary> {
    [
        "sum",
        "sum_sent",
        "sum_received",
        "sum_bidir_reverse",
        "sum_bidir_forward",
    ]
    .iter()
    .filter_map(|name| {
        let value = get(end, name);
        if !truthy(value) || !is_object_like(value) {
            return None;
        }
        Some(Summary {
            name: (*name).into(),
            sender: is_bool(get(value, "sender"), true),
            receiver: is_bool(get(value, "receiver"), true),
            seconds: num_or0(get(value, "seconds")),
            bytes: num_or0(get(value, "bytes")),
            bits_per_second: num2(get(value, "bits_per_second"), get(value, "bitsPerSecond")),
            retransmits: num_or0(get(value, "retransmits")),
            jitter_ms: num2(get(value, "jitter_ms"), get(value, "jitterMs")),
            lost_packets: num2(get(value, "lost_packets"), get(value, "lostPackets")),
            packets: num_or0(get(value, "packets")),
            lost_percent: num2(get(value, "lost_percent"), get(value, "lostPercent")),
            omitted: is_bool(get(value, "omitted"), true),
        })
    })
    .collect()
}

fn summarize_directions(summaries: &[Summary], reverse: bool, bidirectional: bool) -> Directions {
    let by_name = |name: &str| summaries.iter().rev().find(|s| s.name == name);
    let mut flows = Directions::default();
    if bidirectional {
        let forward = by_name("sum_bidir_forward");
        let backward = by_name("sum_bidir_reverse");
        if let Some(f) = forward {
            flows.client_to_server = Some(Flow::view(f, "clientToServer"));
        }
        if let Some(b) = backward {
            flows.server_to_client = Some(Flow::view(b, "serverToClient"));
        }
        if forward.is_none() && backward.is_none() {
            if let Some(total) = by_name("sum") {
                let mut flow = Flow::view(total, "bidirectional");
                flow.combined = true;
                flows.client_to_server = Some(flow);
            }
        }
        return flows;
    }
    let receiver = by_name("sum_received");
    let sender = by_name("sum_sent");
    let Some(merged) = receiver.or(sender).or_else(|| by_name("sum")) else {
        return flows;
    };
    let retransmits = match (receiver, sender) {
        (Some(_), Some(s)) => s.retransmits,
        _ => merged.retransmits,
    };
    let combined = Summary {
        retransmits: if truthy_num(retransmits) {
            retransmits
        } else {
            0.0
        },
        sender: sender.map_or(merged.sender, |s| s.sender),
        receiver: merged.receiver || receiver.is_some(),
        ..merged.clone()
    };
    let flow = Flow::view(
        &combined,
        if reverse {
            "serverToClient"
        } else {
            "clientToServer"
        },
    );
    if reverse {
        flows.server_to_client = Some(flow);
    } else {
        flows.client_to_server = Some(flow);
    }
    flows
}

fn choose_primary_flow(directions: &Directions, bidirectional: bool) -> Primary {
    let forward = directions.client_to_server.as_ref();
    let backward = directions.server_to_client.as_ref();
    if bidirectional {
        if let (Some(f), Some(b)) = (forward, backward) {
            if !f.combined {
                let packets = f.packets + b.packets;
                let lost = f.lost_packets + b.lost_packets;
                let summary = Summary {
                    name: "bidirectional".into(),
                    seconds: js::max(f.seconds, b.seconds),
                    bytes: f.bytes + b.bytes,
                    bits_per_second: f.bits_per_second + b.bits_per_second,
                    retransmits: f.retransmits + b.retransmits,
                    jitter_ms: js::max(f.jitter_ms, b.jitter_ms),
                    lost_packets: lost,
                    packets,
                    lost_percent: if truthy_num(packets) {
                        (100.0 * lost) / packets
                    } else {
                        0.0
                    },
                    ..Summary::empty()
                };
                return Primary {
                    summary,
                    direction: Some("bidirectional".into()),
                };
            }
        }
        if let Some(flow) = forward.or(backward) {
            return Primary {
                summary: flow.to_summary(),
                direction: Some("bidirectional".into()),
            };
        }
        return Primary {
            summary: Summary::empty(),
            direction: Some("unknown".into()),
        };
    }
    match forward.or(backward) {
        Some(flow) => Primary {
            summary: flow.to_summary(),
            direction: Some(flow.direction.clone()),
        },
        None => Primary {
            summary: Summary::empty(),
            direction: Some("unknown".into()),
        },
    }
}

fn infer_iperf_protocol(summaries: &[Summary], intervals: &[Interval]) -> String {
    let or0 = |x: f64| if truthy_num(x) { x } else { 0.0 };
    let packets = summaries.iter().fold(0.0, |acc, s| acc + or0(s.packets))
        + intervals.iter().fold(0.0, |acc, i| acc + or0(i.packets));
    let jitter = summaries.iter().fold(0.0, |acc, s| acc + or0(s.jitter_ms));
    if packets > 0.0 || jitter > 0.0 {
        "UDP"
    } else {
        "TCP"
    }
    .into()
}

/// The input of `buildSeries`: a normalized interval or a text-table row.
#[derive(Debug, Clone, Default)]
pub struct SeriesInput {
    pub omitted: bool,
    /// `(omitted, sender, bitsPerSecond)` per stream row.
    pub streams: Vec<(bool, bool, f64)>,
    pub start: f64,
    pub end: f64,
    pub bits_per_second: f64,
    pub retransmits: f64,
    pub lost_packets: f64,
    pub packets: f64,
    pub lost_percent: f64,
    pub jitter_ms: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SeriesPoint {
    pub start: f64,
    pub end: f64,
    pub client_to_server: f64,
    pub server_to_client: f64,
    pub retransmits: f64,
    pub lost_packets: f64,
    pub packets: f64,
    pub lost_percent: f64,
    pub jitter_ms: f64,
    pub combined: bool,
}

impl SeriesPoint {
    pub fn to_value(&self) -> Value {
        json!({
            "start": num(self.start),
            "end": num(self.end),
            "clientToServer": num(self.client_to_server),
            "serverToClient": num(self.server_to_client),
            "retransmits": num(self.retransmits),
            "lostPackets": num(self.lost_packets),
            "packets": num(self.packets),
            "lostPercent": num(self.lost_percent),
            "jitterMs": num(self.jitter_ms),
            "combined": self.combined,
        })
    }
}

/// `buildSeries(intervals, { reverse, bidirectional })`.
pub fn build_series(items: &[SeriesInput], reverse: bool, bidirectional: bool) -> Vec<SeriesPoint> {
    items
        .iter()
        .filter(|item| !item.omitted)
        .map(|item| {
            let streams: Vec<_> = item.streams.iter().filter(|s| !s.0).collect();
            let mut point = SeriesPoint {
                start: item.start,
                end: item.end,
                retransmits: item.retransmits,
                lost_packets: item.lost_packets,
                packets: item.packets,
                lost_percent: item.lost_percent,
                jitter_ms: item.jitter_ms,
                ..SeriesPoint::default()
            };
            if bidirectional && !streams.is_empty() {
                for (_, sender, bps) in streams {
                    if *sender {
                        point.client_to_server += bps;
                    } else {
                        point.server_to_client += bps;
                    }
                }
                return point;
            }
            if !streams.is_empty() {
                let total = streams.iter().fold(0.0, |acc, s| acc + s.2);
                if reverse {
                    point.server_to_client = total;
                } else {
                    point.client_to_server = total;
                }
                return point;
            }
            if bidirectional {
                point.client_to_server = item.bits_per_second;
                point.combined = true;
                return point;
            }
            if reverse {
                point.server_to_client = item.bits_per_second;
            } else {
                point.client_to_server = item.bits_per_second;
            }
            point
        })
        .collect()
}

/// `intervalSeries(interval, options)` for a normalized interval.
pub fn interval_series(
    interval: &Interval,
    reverse: bool,
    bidirectional: bool,
) -> Option<SeriesPoint> {
    build_series(&[interval.series_input()], reverse, bidirectional)
        .into_iter()
        .next()
}

/// `intervalSeries(row, options)` for a live text-table row.
pub fn text_row_series(row: &TextRow, reverse: bool, bidirectional: bool) -> Option<SeriesPoint> {
    build_series(&[row.series_input()], reverse, bidirectional)
        .into_iter()
        .next()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cpu {
    pub local_total: Option<f64>,
    pub local_user: Option<f64>,
    pub local_system: Option<f64>,
    pub remote_total: Option<f64>,
    pub remote_user: Option<f64>,
    pub remote_system: Option<f64>,
}

impl Cpu {
    pub fn to_value(&self) -> Value {
        let v = |x: Option<f64>| x.map_or(Value::Null, num);
        json!({
            "localTotal": v(self.local_total),
            "localUser": v(self.local_user),
            "localSystem": v(self.local_system),
            "remoteTotal": v(self.remote_total),
            "remoteUser": v(self.remote_user),
            "remoteSystem": v(self.remote_system),
        })
    }
}

fn normalize_cpu(cpu: Option<&Value>) -> Option<Cpu> {
    if !truthy(cpu) || !is_object_like(cpu) {
        return None;
    }
    let pick = |key: &str| {
        let x = to_number(get(cpu, key));
        x.is_finite().then_some(x)
    };
    let result = Cpu {
        local_total: pick("host_total"),
        local_user: pick("host_user"),
        local_system: pick("host_system"),
        remote_total: pick("remote_total"),
        remote_user: pick("remote_user"),
        remote_system: pick("remote_system"),
    };
    let any = [
        result.local_total,
        result.local_user,
        result.local_system,
        result.remote_total,
        result.remote_user,
        result.remote_system,
    ]
    .iter()
    .any(Option::is_some);
    any.then_some(result)
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct IntervalStats {
    pub min: f64,
    pub max: f64,
    pub avg: f64,
    pub count: usize,
}

fn summarize_series(values: &[f64]) -> IntervalStats {
    if values.is_empty() {
        return IntervalStats::default();
    }
    let sum = values.iter().fold(0.0, |acc, v| acc + v);
    IntervalStats {
        min: values.iter().copied().fold(f64::INFINITY, js::min),
        max: values.iter().copied().fold(f64::NEG_INFINITY, js::max),
        avg: sum / values.len() as f64,
        count: values.len(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub level: &'static str,
    pub text: String,
}

/// `analyzeIperfJson` options.
#[derive(Debug, Clone, Default)]
pub struct AnalyzeOptions {
    /// Raw `options.role` (only `"server"` is special; the empty analysis
    /// echoes it back verbatim when truthy).
    pub role: Option<Value>,
    pub reverse: bool,
    pub bidirectional: bool,
}

impl AnalyzeOptions {
    /// `{ role: body.role, reverse: body.reverse === true, bidirectional: ... }`.
    pub fn new(role: Option<&Value>, reverse: bool, bidirectional: bool) -> Self {
        Self {
            role: role.cloned(),
            reverse,
            bidirectional,
        }
    }
}

/// The analysis object `analyzeIperfJson` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct Analysis {
    pub version: String,
    pub system_info: String,
    pub timestamp: Value,
    pub protocol: String,
    pub remote_host: String,
    pub port: f64,
    pub duration_seconds: f64,
    pub role: Value,
    pub reverse: bool,
    pub bidirectional: bool,
    pub parallel: f64,
    pub primary: Primary,
    pub directions: Directions,
    pub summaries: Vec<Summary>,
    pub intervals: Vec<Interval>,
    pub series: Vec<SeriesPoint>,
    pub interval_stats: IntervalStats,
    pub cpu: Option<Cpu>,
    pub findings: Vec<Finding>,
    pub server_output_text: String,
    pub error: String,
}

impl Analysis {
    fn empty(role: Value, error: &str) -> Self {
        Self {
            version: String::new(),
            system_info: String::new(),
            timestamp: json!({}),
            protocol: String::new(),
            remote_host: String::new(),
            port: 0.0,
            duration_seconds: 0.0,
            role,
            reverse: false,
            bidirectional: false,
            parallel: 1.0,
            primary: Primary {
                summary: Summary::empty(),
                direction: None,
            },
            directions: Directions::default(),
            summaries: Vec::new(),
            intervals: Vec::new(),
            series: Vec::new(),
            interval_stats: IntervalStats::default(),
            cpu: None,
            findings: Vec::new(),
            server_output_text: String::new(),
            error: error.into(),
        }
    }

    fn is_server(&self) -> bool {
        is_str(Some(&self.role), "server")
    }

    pub fn to_value(&self) -> Value {
        json!({
            "version": self.version,
            "systemInfo": self.system_info,
            "timestamp": self.timestamp,
            "protocol": self.protocol,
            "remoteHost": self.remote_host,
            "port": num(self.port),
            "durationSeconds": num(self.duration_seconds),
            "role": self.role,
            "reverse": self.reverse,
            "bidirectional": self.bidirectional,
            "parallel": num(self.parallel),
            "primary": self.primary.to_value(),
            "directions": self.directions.to_value(),
            "summaries": self.summaries.iter().map(Summary::to_value).collect::<Vec<_>>(),
            "intervals": self.intervals.iter().map(Interval::to_value).collect::<Vec<_>>(),
            "series": self.series.iter().map(SeriesPoint::to_value).collect::<Vec<_>>(),
            "intervalStats": {
                "min": num(self.interval_stats.min),
                "max": num(self.interval_stats.max),
                "avg": num(self.interval_stats.avg),
                "count": self.interval_stats.count,
            },
            "cpu": self.cpu.as_ref().map_or(Value::Null, Cpu::to_value),
            "findings": self.findings.iter().map(|f| json!({ "level": f.level, "text": f.text })).collect::<Vec<_>>(),
            "serverOutputText": self.server_output_text,
            "error": self.error,
        })
    }
}

fn truthy_flag(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Bool(true)))
        || matches!(value, Some(Value::Number(n)) if n.as_f64() == Some(1.0))
}

/// `analyzeIperfJson(raw, options)`.
pub fn analyze_iperf_json(raw: &Value, options: &AnalyzeOptions) -> Analysis {
    let r = Some(raw);
    if !truthy(r) || !is_object_like(r) {
        let role = if truthy(options.role.as_ref()) {
            options.role.clone().unwrap_or(Value::Null)
        } else {
            json!("client")
        };
        return Analysis::empty(role, "iperf3 returned an empty document.");
    }
    let role = if is_str(options.role.as_ref(), "server") {
        "server"
    } else {
        "client"
    };
    let intervals: Vec<Interval> = match get(r, "intervals") {
        Some(Value::Array(items)) => items.iter().filter_map(normalize_iperf_interval).collect(),
        _ => Vec::new(),
    };
    let obj_or_none = |value: Option<&Value>| {
        if truthy(value) && is_object_like(value) {
            value.cloned()
        } else {
            None
        }
    };
    let end = obj_or_none(get(r, "end"));
    let start = obj_or_none(get(r, "start"));
    let test_start = get(start.as_ref(), "test_start").filter(|v| truthy(Some(*v)));
    let summaries = extract_iperf_summary(end.as_ref());
    let reverse = truthy_flag(get(test_start, "reverse")) || options.reverse;
    let bidirectional = truthy_flag(get(test_start, "bidir")) || options.bidirectional;
    let directions = summarize_directions(&summaries, reverse, bidirectional);
    let primary = choose_primary_flow(&directions, bidirectional);
    let protocol = js::string_or(get(test_start, "protocol"), "").to_uppercase();
    let protocol = if protocol.is_empty() {
        infer_iperf_protocol(&summaries, &intervals)
    } else {
        protocol
    };
    let inputs: Vec<SeriesInput> = intervals.iter().map(Interval::series_input).collect();
    let series = build_series(&inputs, reverse, bidirectional);
    let main_values: Vec<f64> = series
        .iter()
        .map(|p| {
            if p.combined {
                p.client_to_server
            } else {
                p.client_to_server + p.server_to_client
            }
        })
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    let or_zero = |x: f64| if truthy_num(x) { x } else { 0.0 };
    let port = to_number(js::or(
        js::or(get(test_start, "server_port"), get(test_start, "port")),
        Some(&json!(0)),
    ));
    let primary_seconds = num(primary.summary.seconds);
    let duration = to_number(js::or(
        js::or(get(test_start, "duration"), Some(&primary_seconds)),
        Some(&json!(0)),
    ));
    let parallel = to_number(js::or(get(test_start, "num_streams"), Some(&json!(1))));
    let timestamp = get(start.as_ref(), "timestamp")
        .filter(|v| truthy(Some(*v)))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let cpu_source = js::or(
        get(end.as_ref(), "cpu_utilization_percent"),
        get(start.as_ref(), "cpu_utilization_percent"),
    );
    let error = get(r, "error");
    let mut analysis = Analysis {
        version: js::string_or(get(start.as_ref(), "version"), ""),
        system_info: js::string_or(get(start.as_ref(), "system_info"), ""),
        timestamp,
        protocol,
        remote_host: js::string_or(get(test_start, "remote_host"), ""),
        port: or_zero(port),
        duration_seconds: or_zero(duration),
        role: json!(role),
        reverse,
        bidirectional,
        parallel: if truthy_num(parallel) { parallel } else { 1.0 },
        primary,
        directions,
        summaries,
        intervals,
        series,
        interval_stats: summarize_series(&main_values),
        cpu: normalize_cpu(cpu_source),
        findings: Vec::new(),
        server_output_text: js::string_or(get(r, "server_output_text"), ""),
        error: if truthy(error) {
            js::to_js_string(error)
        } else {
            String::new()
        },
    };
    analysis.findings = iperf_findings(&analysis);
    analysis
}

fn iperf_findings(analysis: &Analysis) -> Vec<Finding> {
    let mut findings = Vec::new();
    let primary = &analysis.primary.summary;
    let stats = &analysis.interval_stats;
    let is_udp = analysis.protocol == "UDP";
    let mut push = |level: &'static str, text: String| findings.push(Finding { level, text });
    if !analysis.error.is_empty() {
        push("error", analysis.error.clone());
    }
    let n = js::num_to_string;
    if is_udp && primary.packets > 0.0 {
        if primary.lost_percent > 5.0 {
            push(
                "error",
                format!(
                    "UDP packet loss is {} ({}/{} packets), above the 5% failure threshold.",
                    format_percent(primary.lost_percent),
                    n(primary.lost_packets),
                    n(primary.packets)
                ),
            );
        } else if primary.lost_percent > 1.0 {
            push(
                "warning",
                format!(
                    "UDP packet loss is {} ({}/{} packets), above the 1% warning threshold.",
                    format_percent(primary.lost_percent),
                    n(primary.lost_packets),
                    n(primary.packets)
                ),
            );
        } else {
            push(
                "ok",
                format!(
                    "UDP loss is {}, within the 1% threshold.",
                    format_percent(primary.lost_percent)
                ),
            );
        }
        if primary.jitter_ms > 30.0 {
            push(
                "warning",
                format!(
                    "Jitter is {}, above the 30 ms threshold.",
                    format_ms(primary.jitter_ms)
                ),
            );
        }
    }
    if !is_udp && primary.retransmits > 0.0 {
        push("warning", format!("TCP retransmits observed: {}. Check congestion, errors, window sizing, or path quality.", n(primary.retransmits)));
    }
    if stats.count >= 3 && stats.avg > 0.0 && stats.min > 0.0 && stats.min < stats.avg * 0.7 {
        push("warning", format!("Throughput dipped to {} ({} of the {} average). Inspect the per-interval chart for when it happened.", format_bits(stats.min), format_percent((stats.min / stats.avg) * 100.0), format_bits(stats.avg)));
    }
    if let (true, Some(sent), Some(received)) = (
        analysis.bidirectional,
        analysis.directions.client_to_server.as_ref(),
        analysis.directions.server_to_client.as_ref(),
    ) {
        if sent.bits_per_second > 0.0 && received.bits_per_second > 0.0 {
            let ratio = js::min(sent.bits_per_second, received.bits_per_second)
                / js::max(sent.bits_per_second, received.bits_per_second);
            push(
                if ratio < 0.5 { "warning" } else { "ok" },
                format!("Bidirectional asymmetry: client → server {}, server → client {} ({} of the faster direction).", format_bits(sent.bits_per_second), format_bits(received.bits_per_second), format_percent(ratio * 100.0)),
            );
        }
    }
    if let Some(local) = analysis.cpu.and_then(|c| c.local_total) {
        if local >= 85.0 {
            push("warning", format!("The local iperf3 process used {} CPU. At this level the tool itself may be the bottleneck; retest with fewer parallel streams.", format_percent(local)));
        }
    }
    if findings.is_empty() {
        findings.push(Finding {
            level: "ok",
            text: "No loss, retransmit or stability anomaly found in the iperf3 summary.".into(),
        });
    }
    findings
}

// ── JSON stream assembler ────────────────────────────────────────────

/// `createJsonStreamAssembler()`.
#[derive(Debug, Clone, Default)]
pub struct JsonStreamAssembler {
    start: Option<Value>,
    intervals: Vec<Value>,
    end: Option<Value>,
}

impl JsonStreamAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `"start"`, `"interval"`, `"end"` or `""` (ignored).
    pub fn push(&mut self, event: &str, payload: &Value) -> &'static str {
        let p = Some(payload);
        let data_field = get(p, "data");
        let data =
            if truthy(p) && is_object_like(p) && truthy(data_field) && is_object_like(data_field) {
                data_field
            } else {
                p
            };
        let or_empty = |v: Option<&Value>| {
            if truthy(v) {
                v.cloned().unwrap_or(Value::Null)
            } else {
                json!({})
            }
        };
        match event {
            "start" => {
                self.start = Some(or_empty(data));
                "start"
            }
            "interval" => {
                if truthy(data) && truthy(js::or(get(data, "sum"), get(data, "streams"))) {
                    self.intervals.push(data.cloned().unwrap_or(Value::Null));
                    "interval"
                } else {
                    ""
                }
            }
            "end" => {
                self.end = Some(or_empty(data));
                "end"
            }
            _ => "",
        }
    }

    pub fn document(&self) -> Option<Value> {
        if self.start.is_none() && self.end.is_none() && self.intervals.is_empty() {
            return None;
        }
        Some(json!({
            "start": self.start.clone().unwrap_or_else(|| json!({})),
            "intervals": self.intervals,
            "end": self.end.clone().unwrap_or_else(|| json!({})),
        }))
    }

    pub fn last_interval(&self) -> Option<&Value> {
        self.intervals.last()
    }
}

// ── text output ──────────────────────────────────────────────────────

static TEXT_ROW: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^\[\s*(SUM|[0-9]+)\](?:\[([A-Za-z-]+)\])?\s+([0-9.]+)-([0-9.]+)\s+sec\s+([0-9.,]+)\s+([KMG]?Bytes)\s+([0-9.,]+)\s+([KMG]?bits/(?:sec|s))([^\n\r\u{2028}\u{2029}]*)$",
    )
    .unwrap()
});
static SENDER_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\bsender\b").unwrap());
static RECEIVER_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\breceiver\b").unwrap());
static MS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\bms\b").unwrap());
static PCT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\([0-9.]+%\)").unwrap());
static JITTER_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"([0-9.]+)\s*ms").unwrap());
static LOSS_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"([0-9]+)/([0-9]+)\s*\(([0-9.]+)%\)").unwrap());
static RETRANS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s+([0-9]+)\b").unwrap());
static SECTION_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^-+\s*-+\s*-+").unwrap());
static SERVER_REPORT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)server report").unwrap());
static CONNECTING_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)connecting to host\s+([^\s,]+),\s*port\s+([0-9]+)").unwrap());
static CONNECTED_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)local\s+[^\s]+\s+port\s+[0-9]+\s+connected\s+to\s+([^\s,]+),\s*port\s+([0-9]+)",
    )
    .unwrap()
});

fn text_unit(text: &str, bytes: bool) -> f64 {
    match text.trim().to_uppercase().chars().next() {
        Some('K') => {
            if bytes {
                1024.0
            } else {
                1e3
            }
        }
        Some('M') => {
            if bytes {
                1024.0 * 1024.0
            } else {
                1e6
            }
        }
        Some('G') => {
            if bytes {
                1024.0 * 1024.0 * 1024.0
            } else {
                1e9
            }
        }
        _ => 1.0,
    }
}

/// One parsed iperf3 text-table row (`parseIperfTextRow`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextRow {
    pub sum: bool,
    pub role: String,
    pub sender: bool,
    pub receiver: bool,
    pub start: f64,
    pub end: f64,
    pub seconds: f64,
    pub bytes: f64,
    pub bits_per_second: f64,
    pub retransmits: f64,
    pub jitter_ms: f64,
    pub lost_packets: f64,
    pub packets: f64,
    pub lost_percent: f64,
}

impl TextRow {
    pub fn to_value(&self) -> Value {
        json!({
            "sum": self.sum,
            "role": self.role,
            "sender": self.sender,
            "receiver": self.receiver,
            "start": num(self.start),
            "end": num(self.end),
            "seconds": num(self.seconds),
            "bytes": num(self.bytes),
            "bitsPerSecond": num(self.bits_per_second),
            "retransmits": num(self.retransmits),
            "jitterMs": num(self.jitter_ms),
            "lostPackets": num(self.lost_packets),
            "packets": num(self.packets),
            "lostPercent": num(self.lost_percent),
        })
    }

    fn series_input(&self) -> SeriesInput {
        SeriesInput {
            omitted: false,
            streams: Vec::new(),
            start: self.start,
            end: self.end,
            bits_per_second: self.bits_per_second,
            retransmits: self.retransmits,
            lost_packets: self.lost_packets,
            packets: self.packets,
            lost_percent: self.lost_percent,
            jitter_ms: self.jitter_ms,
        }
    }
}

/// `parseIperfTextRow(line)`.
pub fn parse_iperf_text_row(line: &str) -> Option<TextRow> {
    let trimmed = js::trim(line);
    let m = TEXT_ROW.captures(&trimmed)?;
    let rest = m.get(9).map_or("", |x| x.as_str());
    let g = |i: usize| m.get(i).map_or("", |x| x.as_str());
    let start = js::string_to_number(g(3));
    let end = js::string_to_number(g(4));
    let mut row = TextRow {
        sum: g(1).to_uppercase() == "SUM",
        role: g(2).to_uppercase(),
        sender: SENDER_RE.is_match(rest),
        receiver: RECEIVER_RE.is_match(rest),
        start,
        end,
        seconds: end - start,
        bytes: js::round(js::string_to_number(&g(5).replace(',', "")) * text_unit(g(6), true)),
        bits_per_second: js::string_to_number(&g(7).replace(',', "")) * text_unit(g(8), false),
        ..TextRow::default()
    };
    if MS_RE.is_match(rest) || PCT_RE.is_match(rest) {
        if let Some(j) = JITTER_RE.captures(rest) {
            row.jitter_ms = js::string_to_number(&j[1]);
        }
        if let Some(l) = LOSS_RE.captures(rest) {
            row.lost_packets = js::string_to_number(&l[1]);
            row.packets = js::string_to_number(&l[2]);
            row.lost_percent = js::string_to_number(&l[3]);
        }
    } else if let Some(r) = RETRANS_RE.captures(rest) {
        row.retransmits = js::string_to_number(&r[1]);
    }
    Some(row)
}

#[derive(Default, Clone, Copy)]
struct TextTotal {
    bytes: f64,
    bits_per_second: f64,
    seconds: f64,
    retransmits: f64,
    jitter_ms: f64,
    lost_packets: f64,
    packets: f64,
}

fn add_text_rows(rows: &[&TextRow]) -> TextTotal {
    let mut total = TextTotal::default();
    for row in rows {
        total.bytes += row.bytes;
        total.bits_per_second += row.bits_per_second;
        total.retransmits += row.retransmits;
        total.lost_packets += row.lost_packets;
        total.packets += row.packets;
        total.seconds = js::max(total.seconds, row.seconds);
        total.jitter_ms = js::max(total.jitter_ms, row.jitter_ms);
    }
    total
}

fn refs(rows: &[TextRow]) -> Vec<&TextRow> {
    rows.iter().collect()
}

fn pick_text_rows<'a>(rows: &[&'a TextRow]) -> Vec<&'a TextRow> {
    let sums: Vec<&TextRow> = rows.iter().copied().filter(|r| r.sum).collect();
    if sums.is_empty() {
        rows.to_vec()
    } else {
        sums
    }
}

/// `{seconds, bytes, bits_per_second, retransmits?, jitter_ms?, lost_packets?,
/// packets?, lost_percent?}` with `undefined` fields left out.
fn text_total_to_wire(total: &TextTotal, start_end: Option<(f64, f64)>) -> Value {
    let mut map = Map::new();
    if let Some((start, end)) = start_end {
        map.insert("start".into(), num(start));
        map.insert("end".into(), num(end));
    }
    map.insert("seconds".into(), num(total.seconds));
    map.insert("bytes".into(), num(total.bytes));
    map.insert("bits_per_second".into(), num(total.bits_per_second));
    if truthy_num(total.retransmits) {
        map.insert("retransmits".into(), num(total.retransmits));
    }
    if truthy_num(total.jitter_ms) {
        map.insert("jitter_ms".into(), num(total.jitter_ms));
    }
    if truthy_num(total.packets) {
        map.insert("lost_packets".into(), num(total.lost_packets));
        map.insert("packets".into(), num(total.packets));
        map.insert(
            "lost_percent".into(),
            num((100.0 * total.lost_packets) / total.packets),
        );
    }
    Value::Object(map)
}

/// `parseIperf3TextOutput(text, options)` result.
#[derive(Debug, Clone, PartialEq)]
pub struct TextParse {
    pub document: Option<Value>,
    pub stream_count: f64,
    pub protocol: String,
    pub remote_host: String,
}

impl TextParse {
    pub fn to_value(&self) -> Value {
        json!({
            "document": self.document,
            "streamCount": num(self.stream_count),
            "protocol": self.protocol,
            "remoteHost": self.remote_host,
        })
    }
}

/// `parseIperf3TextOutput(text, { direction, version })`.
pub fn parse_iperf3_text_output(
    text: &str,
    direction: Option<&Value>,
    version: Option<&Value>,
) -> TextParse {
    let direction_text = js::string_or(direction, "");
    let direction = match direction_text.as_str() {
        "reverse" | "bidir" => direction_text.as_str(),
        _ => "forward",
    };
    let mut interval_rows: Vec<TextRow> = Vec::new();
    let (mut f_sender, mut f_receiver, mut f_tx, mut f_rx, mut f_plain) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut protocol = "TCP".to_string();
    let mut remote_host = String::new();
    let mut section_finals = false;
    if let Some(c) = CONNECTING_RE
        .captures(text)
        .or_else(|| CONNECTED_RE.captures(text))
    {
        remote_host = c[1].to_string();
    }
    for raw in text.split('\n') {
        let line = js::trim(raw.strip_suffix('\r').unwrap_or(raw));
        if line.is_empty() {
            continue;
        }
        if SECTION_RE.is_match(&line) || SERVER_REPORT_RE.is_match(&line) {
            section_finals = true;
            continue;
        }
        let Some(row) = parse_iperf_text_row(&line) else {
            continue;
        };
        if truthy_num(row.jitter_ms) || truthy_num(row.packets) {
            protocol = "UDP".into();
        }
        if section_finals || row.sender || row.receiver {
            if row.role.starts_with("RX") {
                f_rx.push(row);
            } else if row.role.starts_with("TX") {
                f_tx.push(row);
            } else if row.sender {
                f_sender.push(row);
            } else if row.receiver {
                f_receiver.push(row);
            } else {
                f_plain.push(row);
            }
            continue;
        }
        interval_rows.push(row);
    }
    let key = |row: &TextRow| {
        format!(
            "{}-{}",
            js::num_to_string(row.start),
            js::num_to_string(row.end)
        )
    };
    let mut grouped: Vec<(String, Vec<&TextRow>)> = Vec::new();
    for row in &interval_rows {
        let k = key(row);
        match grouped.iter_mut().find(|(gk, _)| *gk == k) {
            Some((_, rows)) => rows.push(row),
            None => grouped.push((k, vec![row])),
        }
    }
    let non_sum = interval_rows.iter().filter(|r| !r.sum).count() as f64;
    let ratio = js::round(non_sum / js::max(1.0, grouped.len() as f64));
    let stream_count = js::max(1.0, if truthy_num(ratio) { ratio } else { 1.0 });

    let mut intervals: Vec<(f64, Value)> = Vec::new();
    for (_, group) in &grouped {
        let chosen = pick_text_rows(group);
        let total = add_text_rows(&chosen);
        let first = chosen[0];
        let streams: Vec<Value> = if direction == "bidir" {
            chosen
                .iter()
                .map(|row| {
                    let rx = row.role.starts_with("RX");
                    json!({ "sender": !rx, "receiver": rx, "omitted": false, "bitsPerSecond": num(row.bits_per_second), "bytes": num(row.bytes) })
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut sum = text_total_to_wire(&total, Some((first.start, first.end)));
        sum["seconds"] = num(first.seconds);
        intervals.push((first.start, json!({ "sum": sum, "streams": streams })));
    }
    intervals.sort_by(|a, b| {
        let d = a.0 - b.0;
        if d < 0.0 {
            std::cmp::Ordering::Less
        } else if d > 0.0 {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    let last_end = intervals.last().map(|(_, v)| v["sum"]["end"].clone());
    let intervals: Vec<Value> = intervals.into_iter().map(|(_, v)| v).collect();

    let mut end = Map::new();
    if direction == "bidir" {
        let forward = add_text_rows(&pick_text_rows(&refs(&f_tx)));
        let backward = add_text_rows(&pick_text_rows(&refs(&f_rx)));
        if truthy_num(forward.bytes) {
            end.insert(
                "sum_bidir_forward".into(),
                text_total_to_wire(&forward, None),
            );
        }
        if truthy_num(backward.bytes) {
            end.insert(
                "sum_bidir_reverse".into(),
                text_total_to_wire(&backward, None),
            );
        }
        if !truthy_num(forward.bytes) && !truthy_num(backward.bytes) {
            let all: Vec<&TextRow> = f_sender.iter().chain(&f_receiver).chain(&f_plain).collect();
            let fallback = add_text_rows(&pick_text_rows(&all));
            if truthy_num(fallback.bytes) {
                end.insert("sum".into(), text_total_to_wire(&fallback, None));
            }
        }
    } else {
        let receiver = add_text_rows(&pick_text_rows(&refs(&f_receiver)));
        let sender = add_text_rows(&pick_text_rows(&refs(&f_sender)));
        let total = if truthy_num(receiver.bytes) {
            receiver
        } else {
            sender
        };
        if truthy_num(total.bytes) {
            end.insert("sum".into(), text_total_to_wire(&total, None));
        }
    }
    if intervals.is_empty() && end.is_empty() {
        return TextParse {
            document: None,
            stream_count: 1.0,
            protocol,
            remote_host,
        };
    }
    let mut test_start = Map::new();
    test_start.insert("protocol".into(), json!(protocol));
    test_start.insert("remote_host".into(), json!(remote_host));
    test_start.insert("num_streams".into(), num(stream_count));
    test_start.insert("duration".into(), last_end.unwrap_or_else(|| json!(0)));
    if direction == "reverse" {
        test_start.insert("reverse".into(), json!(1));
    }
    if direction == "bidir" {
        test_start.insert("bidir".into(), json!(1));
    }
    let version = if truthy(version) {
        version.cloned().unwrap_or(Value::Null)
    } else {
        json!("")
    };
    let document = json!({
        "start": { "version": version, "test_start": Value::Object(test_start) },
        "intervals": intervals,
        "end": Value::Object(end),
    });
    TextParse {
        document: Some(document),
        stream_count,
        protocol,
        remote_host,
    }
}

// ── Markdown report ──────────────────────────────────────────────────

fn direction_sentence(analysis: &Analysis) -> &'static str {
    if analysis.bidirectional {
        "Bidirectional (client ↔ server)"
    } else if analysis.reverse {
        "Reverse (server → client)"
    } else {
        "Forward (client → server)"
    }
}

fn endpoint_text(label: Option<&Value>, address: Option<&Value>, role: &str) -> String {
    let mut parts = Vec::new();
    if truthy(label) {
        parts.push(js::to_js_string(label));
    }
    if truthy(address) {
        parts.push(js::to_js_string(address));
    }
    parts.push(
        if role == "server" {
            "iperf3 server"
        } else {
            "iperf3 client"
        }
        .to_string(),
    );
    parts.join(" · ")
}

/// `buildIperfReport({ analysis, raw, metadata })` with the current time.
pub fn build_iperf_report(analysis: &Analysis, raw: &Value, metadata: &Value) -> String {
    let generated = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    build_iperf_report_at(analysis, raw, metadata, &generated)
}

/// `buildIperfReport` with an explicit `Generated:` timestamp (for tests).
pub fn build_iperf_report_at(
    analysis: &Analysis,
    raw: &Value,
    metadata: &Value,
    generated: &str,
) -> String {
    let md = Some(metadata);
    let mut lines: Vec<String> = Vec::new();
    let raw_title = get(get(get(Some(raw), "start"), "test_start"), "title");
    let title = js::trim(&js::string_or(
        js::or(get(md, "title"), raw_title),
        "iperf3 Report",
    ));
    let title = if title.is_empty() {
        "iperf3 Report".to_string()
    } else {
        title
    };
    let path = get(md, "path");
    let data_path = if truthy(path) && is_object_like(path) {
        path
    } else {
        None
    };
    lines.push(format!("# {title}"));
    lines.push(String::new());
    lines.push(format!("Generated: {generated}"));
    let time = get(Some(&analysis.timestamp), "time");
    if truthy(time) {
        lines.push(format!("Test time: {}", js::to_js_string(time)));
    }
    if !analysis.version.is_empty() {
        lines.push(format!("iperf3: {}", analysis.version));
    }
    lines.push(String::new());

    let server = analysis.is_server();
    if let Some(dp) = data_path {
        let d = Some(dp);
        lines.push("## Data path".into());
        lines.push(String::new());
        if truthy(get(d, "localLabel")) || truthy(get(d, "localAddress")) {
            lines.push(format!(
                "- Local endpoint: {}",
                endpoint_text(
                    get(d, "localLabel"),
                    get(d, "localAddress"),
                    if server { "server" } else { "client" }
                )
            ));
        }
        lines.push(format!(
            "- Link: {}",
            js::string_or(get(d, "link"), "not described")
        ));
        if truthy(get(d, "remoteLabel")) || truthy(get(d, "remoteAddress")) {
            lines.push(format!(
                "- Remote endpoint: {}",
                endpoint_text(
                    get(d, "remoteLabel"),
                    get(d, "remoteAddress"),
                    if server { "client" } else { "server" }
                )
            ));
        }
        if truthy(get(d, "directionText")) {
            lines.push(format!(
                "- Measured direction: {}",
                js::to_js_string(get(d, "directionText"))
            ));
        }
        lines.push(String::new());
    }

    let n = js::num_to_string;
    let primary = &analysis.primary.summary;
    lines.push("## Summary".into());
    lines.push(String::new());
    lines.push(format!(
        "- Protocol: {}",
        if analysis.protocol.is_empty() {
            "Unknown"
        } else {
            &analysis.protocol
        }
    ));
    if !analysis.remote_host.is_empty() {
        let port = if truthy_num(analysis.port) {
            format!(":{}", n(analysis.port))
        } else {
            String::new()
        };
        lines.push(format!("- Remote: {}{port}", analysis.remote_host));
    }
    lines.push(format!(
        "- iperf3 role: {}",
        if server {
            "this machine was the server"
        } else {
            "this machine was the client"
        }
    ));
    lines.push(format!("- Direction: {}", direction_sentence(analysis)));
    lines.push(format!("- Parallel streams: {}", n(analysis.parallel)));
    let duration = if truthy_num(analysis.duration_seconds) {
        analysis.duration_seconds
    } else {
        primary.seconds
    };
    lines.push(format!("- Duration: {}", format_seconds(duration)));
    lines.push(format!("- Transfer: {}", format_bytes(primary.bytes)));
    lines.push(format!(
        "- Bitrate: {}",
        format_bits(primary.bits_per_second)
    ));
    let forward = analysis.directions.client_to_server.as_ref();
    let backward = analysis.directions.server_to_client.as_ref();
    if let Some(f) = forward.filter(|f| !f.combined) {
        lines.push(format!(
            "- Client → server: {} ({})",
            format_bits(f.bits_per_second),
            format_bytes(f.bytes)
        ));
    }
    if let Some(b) = backward {
        lines.push(format!(
            "- Server → client: {} ({})",
            format_bits(b.bits_per_second),
            format_bytes(b.bytes)
        ));
    }
    if forward.is_some_and(|f| f.combined) {
        lines.push("- Both directions: combined aggregate; iperf3 did not report a split.".into());
    }
    if truthy_num(primary.retransmits) {
        lines.push(format!("- Retransmits: {}", n(primary.retransmits)));
    }
    if truthy_num(primary.packets) {
        lines.push(format!(
            "- Packets: {}, lost {} ({})",
            n(primary.packets),
            n(primary.lost_packets),
            format_percent(primary.lost_percent)
        ));
    }
    if truthy_num(primary.jitter_ms) {
        lines.push(format!("- Jitter: {}", format_ms(primary.jitter_ms)));
    }
    let stats = &analysis.interval_stats;
    if stats.count > 0 {
        lines.push(format!(
            "- Interval throughput: min {}, avg {}, max {}",
            format_bits(stats.min),
            format_bits(stats.avg),
            format_bits(stats.max)
        ));
    }
    if let Some(cpu) = &analysis.cpu {
        let mut bits = Vec::new();
        if let Some(local) = cpu.local_total {
            bits.push(format!("local {}%", n(local)));
        }
        if let Some(remote) = cpu.remote_total {
            bits.push(format!("remote {}%", n(remote)));
        }
        if !bits.is_empty() {
            lines.push(format!("- iperf3 CPU: {}", bits.join(", ")));
        }
    }
    lines.push(String::new());

    lines.push("## Findings".into());
    lines.push(String::new());
    for finding in &analysis.findings {
        let label = if finding.level != "ok" {
            format!(" ({})", finding.level)
        } else {
            String::new()
        };
        lines.push(format!("- {}{label}", finding.text));
    }
    lines.push(String::new());

    let command = get(md, "command");
    if truthy(command) {
        lines.push("## Command".into());
        lines.push(String::new());
        lines.push("```".into());
        lines.push(js::to_js_string(command));
        lines.push("```".into());
        lines.push(String::new());
    }

    if !analysis.intervals.is_empty() {
        lines.push("## Per-interval Throughput".into());
        lines.push(String::new());
        lines.push("| Interval | Transfer | Bitrate | Retrans | Loss | Jitter |".into());
        lines.push("| --- | ---: | ---: | ---: | ---: | ---: |".into());
        for item in analysis.intervals.iter().take(120) {
            let retrans = if truthy_num(item.retransmits) {
                n(item.retransmits)
            } else {
                "0".into()
            };
            let loss = if truthy_num(item.packets) {
                format!(
                    "{}/{} ({})",
                    n(item.lost_packets),
                    n(item.packets),
                    format_percent(item.lost_percent)
                )
            } else {
                "—".into()
            };
            let jitter = if truthy_num(item.jitter_ms) {
                format_ms(item.jitter_ms)
            } else {
                "—".into()
            };
            lines.push(format!(
                "| {}-{} | {} | {} | {retrans} | {loss} | {jitter} |",
                format_seconds(item.start),
                format_seconds(item.end),
                format_bytes(item.bytes),
                format_bits(item.bits_per_second)
            ));
        }
        if analysis.intervals.len() > 120 {
            lines.push(format!(
                "\n_Only first 120 intervals shown ({} total)._",
                analysis.intervals.len()
            ));
        }
        lines.push(String::new());
    }
    if !analysis.server_output_text.is_empty() {
        lines.push("## Server Output".into());
        lines.push(String::new());
        lines.push("```".into());
        lines.push(js::trim(&analysis.server_output_text));
        lines.push("```".into());
        lines.push(String::new());
    }
    if !analysis.error.is_empty() {
        lines.push("## iperf Error".into());
        lines.push(String::new());
        lines.push(analysis.error.clone());
        lines.push(String::new());
    }
    format!("{}\n", lines.join("\n"))
}

/// `path.resolve(p)`: absolute and lexically normalized.
pub fn resolve_path(p: &Path) -> PathBuf {
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn resolve_iperf_export_dir(user_data_path: &Path, output_dir: Option<&Value>) -> PathBuf {
    let text = js::trim(&js::string_or(output_dir, ""));
    if text.is_empty() {
        user_data_path.join("exports")
    } else {
        resolve_path(Path::new(&text))
    }
}

/// `formatFileTimestamp(new Date())` (local time).
pub fn format_file_timestamp(now: chrono::DateTime<chrono::Local>) -> String {
    now.format("%Y%m%d-%H%M%S").to_string()
}

/// `writeIperfReport(report, body, userDataPath)` → `{ outputPath, bytes }`.
pub fn write_iperf_report(
    report: &str,
    body: &Value,
    user_data_path: &Path,
) -> std::io::Result<Value> {
    let b = Some(body);
    let output_path = if truthy(get(b, "outputPath")) {
        resolve_path(Path::new(&js::to_js_string(get(b, "outputPath"))))
    } else {
        resolve_iperf_export_dir(user_data_path, get(b, "outputDir")).join(format!(
            "iperf3-report-{}.md",
            format_file_timestamp(chrono::Local::now())
        ))
    };
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&output_path, report)?;
    Ok(json!({ "outputPath": output_path.to_string_lossy(), "bytes": report.len() }))
}

// ── formatting ───────────────────────────────────────────────────────

fn format_scaled(value: f64, base: f64, units: &[&str]) -> String {
    let number = if truthy_num(value) { value } else { 0.0 };
    let mut scaled = number;
    let mut unit = 0;
    while scaled.abs() >= base && unit < units.len() - 1 {
        scaled /= base;
        unit += 1;
    }
    let digits = if scaled >= 100.0 {
        0
    } else if scaled >= 10.0 {
        1
    } else {
        2
    };
    format!("{} {}", js::to_fixed(scaled, digits), units[unit])
}

pub fn format_bits(value: f64) -> String {
    format_scaled(value, 1000.0, &["bps", "Kbps", "Mbps", "Gbps", "Tbps"])
}

pub fn format_bytes(value: f64) -> String {
    format_scaled(value, 1024.0, &["B", "KiB", "MiB", "GiB", "TiB"])
}

fn fixed_1_or_2(value: f64) -> String {
    let number = if truthy_num(value) { value } else { 0.0 };
    js::to_fixed(number, if number >= 10.0 { 1 } else { 2 })
}

pub fn format_percent(value: f64) -> String {
    format!("{}%", fixed_1_or_2(value))
}

pub fn format_seconds(value: f64) -> String {
    format!("{}s", fixed_1_or_2(value))
}

pub fn format_ms(value: f64) -> String {
    format!("{} ms", fixed_1_or_2(value))
}
