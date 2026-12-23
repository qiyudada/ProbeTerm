//! CLI settings backed by a `.env` file, ported from `src/settings.py`.
//!
//! Unknown keys and comments in the file survive a write; values are parsed
//! on read with Python's rules (`true/1/yes/on`, quotes stripped).

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use once_cell::sync::Lazy;
use probex_domain::{ErrorCode, ProbeXError, Result};
use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingType {
    Str,
    Int,
    Float,
    Bool,
}

impl SettingType {
    pub fn name(self) -> &'static str {
        match self {
            Self::Str => "str",
            Self::Int => "int",
            Self::Float => "float",
            Self::Bool => "bool",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SettingValue {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl SettingValue {
    pub fn kind(&self) -> SettingType {
        match self {
            Self::Str(_) => SettingType::Str,
            Self::Int(_) => SettingType::Int,
            Self::Float(_) => SettingType::Float,
            Self::Bool(_) => SettingType::Bool,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Str(s) => serde_json::json!(s),
            Self::Int(i) => serde_json::json!(i),
            Self::Float(f) => serde_json::json!(f),
            Self::Bool(b) => serde_json::json!(b),
        }
    }
}

/// `_format_env_value`: Python `str()` of the value, booleans lower-case.
impl fmt::Display for SettingValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Str(s) => f.write_str(s),
            Self::Int(i) => write!(f, "{i}"),
            Self::Float(x) => f.write_str(&py_float_repr(*x)),
            Self::Bool(b) => f.write_str(if *b { "true" } else { "false" }),
        }
    }
}

/// Python `repr(float)`.
pub fn py_float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.into();
    }
    let exp_form = format!("{:e}", x.abs());
    let (mantissa, exp) = exp_form.split_once('e').unwrap_or((&exp_form, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let sign = if x.is_sign_negative() { "-" } else { "" };
    if (-4..16).contains(&exp) {
        let plain = format!("{}", x.abs());
        let plain = if plain.contains('.') {
            plain
        } else {
            format!("{plain}.0")
        };
        format!("{sign}{plain}")
    } else {
        let e_sign = if exp < 0 { "-" } else { "+" };
        format!("{sign}{mantissa}e{e_sign}{:02}", exp.abs())
    }
}

pub struct SettingMeta {
    pub key: &'static str,
    pub default: fn() -> SettingValue,
    pub description: &'static str,
}

macro_rules! meta {
    ($key:literal, $default:expr, $desc:literal) => {
        SettingMeta {
            key: $key,
            default: || $default,
            description: $desc,
        }
    };
}

use SettingValue::{Bool as B, Float as F, Int as I};

fn s(v: &str) -> SettingValue {
    SettingValue::Str(v.to_string())
}

/// `SETTING_META`, in declaration order.
pub static SETTING_META: &[SettingMeta] = &[
    meta!(
        "SERIAL_DEFAULT_PORT",
        s(""),
        "Default serial port (e.g. COM3 or /dev/ttyUSB0)"
    ),
    meta!("SERIAL_DEFAULT_BAUDRATE", I(115200), "Default baud rate"),
    meta!(
        "SERIAL_DEFAULT_BYTESIZE",
        I(8),
        "Default data bits (5/6/7/8)"
    ),
    meta!(
        "SERIAL_DEFAULT_PARITY",
        s("N"),
        "Default parity (N/E/O/M/S)"
    ),
    meta!(
        "SERIAL_DEFAULT_STOPBITS",
        F(1.0),
        "Default stop bits (1/1.5/2)"
    ),
    meta!(
        "SERIAL_DEFAULT_TIMEOUT",
        F(0.2),
        "Default read timeout in seconds"
    ),
    meta!(
        "SERIAL_DEFAULT_LINE_ENDING",
        s("crlf"),
        "Default line ending (none/cr/lf/crlf)"
    ),
    meta!(
        "SERIAL_DEFAULT_XONXOFF",
        B(false),
        "Enable software flow control by default"
    ),
    meta!(
        "SERIAL_DEFAULT_RTSCTS",
        B(false),
        "Enable RTS/CTS flow control by default"
    ),
    meta!(
        "SERIAL_DEFAULT_DSRDTR",
        B(false),
        "Enable DSR/DTR flow control by default"
    ),
    meta!(
        "SERIAL_DEFAULT_DTR",
        B(false),
        "Default DTR line state after open"
    ),
    meta!(
        "SERIAL_DEFAULT_RTS",
        B(false),
        "Default RTS line state after open"
    ),
    meta!(
        "LOG_DIR",
        s(""),
        "Default log directory (empty = output/logs in the project workspace)"
    ),
    meta!(
        "LOG_MAX_BYTES",
        I(0),
        "Rotate log after N bytes (0 = no rotation)"
    ),
    meta!(
        "LOG_ENABLED",
        B(true),
        "Enable/disable session log file generation"
    ),
    meta!(
        "DISPLAY_TIMESTAMP",
        B(false),
        "Show timestamps in terminal RX output"
    ),
    meta!("SHOW_TX", B(false), "Print [TX] records after sending"),
    meta!(
        "COLOR_COMMANDS",
        B(true),
        "Highlight common Linux commands in RX output"
    ),
    meta!(
        "LOCAL_ECHO",
        B(true),
        "Show typed/sent TX text in monitor terminal"
    ),
    meta!(
        "RAW_INPUT",
        B(false),
        "Send every key immediately instead of waiting for Enter"
    ),
    meta!(
        "AI_API_KEY",
        s(""),
        "AI service API key for AI-powered features"
    ),
];

/// `.env` keys that map to `SerialConfig` fields.
pub const SERIAL_CONFIG_KEYS: &[(&str, &str)] = &[
    ("SERIAL_DEFAULT_PORT", "port"),
    ("SERIAL_DEFAULT_BAUDRATE", "baudrate"),
    ("SERIAL_DEFAULT_BYTESIZE", "bytesize"),
    ("SERIAL_DEFAULT_PARITY", "parity"),
    ("SERIAL_DEFAULT_STOPBITS", "stopbits"),
    ("SERIAL_DEFAULT_TIMEOUT", "timeout"),
    ("SERIAL_DEFAULT_XONXOFF", "xonxoff"),
    ("SERIAL_DEFAULT_RTSCTS", "rtscts"),
    ("SERIAL_DEFAULT_DSRDTR", "dsrdtr"),
    ("SERIAL_DEFAULT_DTR", "dtr"),
    ("SERIAL_DEFAULT_RTS", "rts"),
];

pub fn setting_meta(key: &str) -> Option<&'static SettingMeta> {
    SETTING_META.iter().find(|m| m.key == key)
}

fn unknown_key(key: &str) -> ProbeXError {
    ProbeXError::new(ErrorCode::NotFound, format!("Unknown setting key: {key}"))
}

static ENV_LINE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s*(?P<key>[A-Z][A-Z0-9_]+)\s*=\s*(?P<value>.*?)\s*$").unwrap());

/// Python `str.splitlines()`.
fn py_splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let is_break = matches!(
            c,
            '\n' | '\r'
                | '\u{b}'
                | '\u{c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if is_break {
            lines.push(&text[start..i]);
            let mut end = i + c.len_utf8();
            if c == '\r' {
                if let Some(&(_, '\n')) = chars.peek() {
                    chars.next();
                    end += 1;
                }
            }
            start = end;
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// `_parse_env_value`.
pub fn parse_env_value(text: &str, target: SettingType) -> Result<SettingValue> {
    let text = text.trim().trim_matches(['"', '\'']);
    let bad = |what: &str| {
        ProbeXError::new(
            ErrorCode::BadConfig,
            format!("Cannot parse {what} from '{text}'"),
        )
    };
    match target {
        SettingType::Bool => match text.to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(B(true)),
            "0" | "false" | "no" | "off" => Ok(B(false)),
            _ => Err(bad("boolean")),
        },
        SettingType::Int => text
            .trim()
            .replace('_', "")
            .parse::<i64>()
            .map(I)
            .map_err(|_| bad("int")),
        SettingType::Float => {
            let t = text.trim().to_lowercase();
            match t.as_str() {
                "inf" | "+inf" | "infinity" | "+infinity" => Ok(F(f64::INFINITY)),
                "-inf" | "-infinity" => Ok(F(f64::NEG_INFINITY)),
                "nan" | "+nan" | "-nan" => Ok(F(f64::NAN)),
                _ => t
                    .replace('_', "")
                    .parse::<f64>()
                    .map(F)
                    .map_err(|_| bad("float")),
            }
        }
        SettingType::Str => Ok(SettingValue::Str(text.to_string())),
    }
}

/// `_format_env_value`.
pub fn format_env_value(value: &SettingValue) -> String {
    value.to_string()
}

/// `load_env_file`: key -> raw value; missing file is empty.
pub fn load_env_file(path: &Path) -> Result<HashMap<String, String>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(e) => return Err(e.into()),
    };
    Ok(py_splitlines(&text)
        .into_iter()
        .filter_map(|line| {
            ENV_LINE
                .captures(line)
                .map(|c| (c["key"].to_string(), c["value"].trim().to_string()))
        })
        .collect())
}

/// `write_env_file`: update or append `overrides`, keeping everything else.
pub fn write_env_file(path: &Path, overrides: &[(&str, SettingValue)]) -> Result<()> {
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let lookup = |key: &str| {
        overrides
            .iter()
            .rev()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v)
    };
    let mut written: Vec<&str> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    for line in py_splitlines(&existing) {
        match ENV_LINE.captures(line).and_then(|c| {
            let key = c.name("key")?.as_str();
            overrides.iter().find(|(k, _)| *k == key).map(|(k, _)| *k)
        }) {
            Some(key) => {
                lines.push(format!(
                    "{key}={}",
                    lookup(key).map(format_env_value).unwrap_or_default()
                ));
                written.push(key);
            }
            None => lines.push(line.to_string()),
        }
    }
    for (key, _) in overrides {
        if !written.contains(key) {
            lines.push(format!(
                "{key}={}",
                lookup(key).map(format_env_value).unwrap_or_default()
            ));
            written.push(key);
        }
    }
    std::fs::write(path, format!("{}\n", lines.join("\n")))?;
    Ok(())
}

/// Settings backed by a `.env` file.
#[derive(Debug, Clone)]
pub struct AppSettings {
    pub env_path: PathBuf,
    raw: HashMap<String, String>,
}

impl AppSettings {
    /// Load from `env_path`, else the nearest `.env` above the cwd, else `<cwd>/.env`.
    pub fn load(env_path: Option<&Path>) -> Result<Self> {
        let resolved = match env_path {
            Some(p) => p.to_path_buf(),
            None => {
                let cwd = std::env::current_dir()?;
                discover_env(&cwd).unwrap_or_else(|| cwd.join(".env"))
            }
        };
        let raw = load_env_file(&resolved)?;
        Ok(Self {
            env_path: resolved,
            raw,
        })
    }

    /// Typed value, falling back to the built-in default.
    pub fn get(&self, key: &str, target: SettingType) -> Result<SettingValue> {
        let meta = setting_meta(key).ok_or_else(|| unknown_key(key))?;
        let default = (meta.default)();
        if default.kind() != target {
            return Err(ProbeXError::bad_request(format!(
                "Type mismatch for {key}: expected {}, got {}",
                default.kind().name(),
                target.name()
            )));
        }
        match self.raw.get(key) {
            None => Ok(default),
            Some(raw) => parse_env_value(raw, target),
        }
    }

    pub fn get_str(&self, key: &str) -> Result<String> {
        match self.get(key, SettingType::Str)? {
            SettingValue::Str(s) => Ok(s),
            _ => unreachable!(),
        }
    }

    pub fn get_int(&self, key: &str) -> Result<i64> {
        match self.get(key, SettingType::Int)? {
            I(i) => Ok(i),
            _ => unreachable!(),
        }
    }

    pub fn get_float(&self, key: &str) -> Result<f64> {
        match self.get(key, SettingType::Float)? {
            F(f) => Ok(f),
            _ => unreachable!(),
        }
    }

    pub fn get_bool(&self, key: &str) -> Result<bool> {
        match self.get(key, SettingType::Bool)? {
            B(b) => Ok(b),
            _ => unreachable!(),
        }
    }

    /// Serial defaults keyed by `SerialConfig` field; an empty port is omitted.
    pub fn to_serial_config_kwargs(&self) -> Result<serde_json::Map<String, serde_json::Value>> {
        let mut out = serde_json::Map::new();
        for (env_key, field) in SERIAL_CONFIG_KEYS {
            let kind = (setting_meta(env_key)
                .ok_or_else(|| unknown_key(env_key))?
                .default)()
            .kind();
            let value = self.get(env_key, kind)?;
            if *field == "port" && value == SettingValue::Str(String::new()) {
                continue;
            }
            out.insert((*field).into(), value.to_json());
        }
        Ok(out)
    }

    fn validate(key: &str, value: &SettingValue) -> Result<()> {
        let meta = setting_meta(key).ok_or_else(|| unknown_key(key))?;
        let expected = (meta.default)().kind();
        if value.kind() != expected {
            return Err(ProbeXError::bad_request(format!(
                "Invalid type for {key}: expected {}, got {}",
                expected.name(),
                value.kind().name()
            )));
        }
        Ok(())
    }

    /// Update one key in memory and in the file.
    pub fn set(&mut self, key: &str, value: SettingValue) -> Result<()> {
        Self::validate(key, &value)?;
        self.raw.insert(key.to_string(), format_env_value(&value));
        write_env_file(&self.env_path, &[(key, value)])
    }

    /// Update several keys at once (all validated before anything is written).
    pub fn set_many(&mut self, pairs: &[(&str, SettingValue)]) -> Result<()> {
        for (key, value) in pairs {
            Self::validate(key, value)?;
        }
        for (key, value) in pairs {
            self.raw.insert((*key).to_string(), format_env_value(value));
        }
        write_env_file(&self.env_path, pairs)
    }

    /// Every setting, typed, in declaration order.
    pub fn all(&self) -> Result<Vec<(&'static str, SettingValue)>> {
        SETTING_META
            .iter()
            .map(|m| Ok((m.key, self.get(m.key, (m.default)().kind())?)))
            .collect()
    }

    pub fn describe(&self, key: &str) -> Result<&'static str> {
        setting_meta(key)
            .map(|m| m.description)
            .ok_or_else(|| unknown_key(key))
    }
}

/// Walk up from `start` looking for `.env` (Python's quirky depth limit kept).
pub fn discover_env(start: &Path) -> Option<PathBuf> {
    let cwd = std::fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    for parent in cwd.ancestors() {
        let candidate = parent.join(".env");
        if candidate.exists() {
            return Some(candidate);
        }
        if parent.ancestors().count() - 1 > 5 {
            break;
        }
    }
    None
}

/// `find_env_path`: a directory hint means `<dir>/.env`; a file hint is used
/// as-is; no hint searches upward from the cwd.
pub fn find_env_path(hint: Option<&Path>) -> Result<PathBuf> {
    if let Some(hint) = hint {
        if hint.is_dir() {
            return Ok(hint.join(".env"));
        }
        return Ok(hint.to_path_buf());
    }
    let cwd = std::env::current_dir()?;
    Ok(discover_env(&cwd).unwrap_or_else(|| cwd.join(".env")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_dir;
    use std::fs;

    fn env_file(content: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = test_dir();
        let path = dir.path().join(".env");
        fs::write(&path, content).unwrap();
        (dir, path)
    }

    fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn load_env_file_cases() {
        let dir = test_dir();
        assert!(load_env_file(&dir.path().join(".env")).unwrap().is_empty());
        let (_d, p) = env_file("SERIAL_DEFAULT_BAUDRATE=921600\nLOG_DIR=custom_logs\n");
        assert_eq!(
            load_env_file(&p).unwrap(),
            map(&[
                ("SERIAL_DEFAULT_BAUDRATE", "921600"),
                ("LOG_DIR", "custom_logs")
            ])
        );
        let (_d, p) = env_file(
            "# This is a comment\n\nSERIAL_DEFAULT_BAUDRATE=115200\n# Another comment\n\n",
        );
        assert_eq!(
            load_env_file(&p).unwrap(),
            map(&[("SERIAL_DEFAULT_BAUDRATE", "115200")])
        );
        let (_d, p) = env_file("  SERIAL_DEFAULT_PORT = COM10  \n");
        assert_eq!(
            load_env_file(&p).unwrap(),
            map(&[("SERIAL_DEFAULT_PORT", "COM10")])
        );
        let (_d, p) = env_file("SERIAL_DEFAULT_PORT=\"COM3\"\n");
        assert_eq!(
            load_env_file(&p).unwrap(),
            map(&[("SERIAL_DEFAULT_PORT", "\"COM3\"")])
        );
    }

    #[test]
    fn write_env_file_cases() {
        let dir = test_dir();
        let p = dir.path().join(".env");
        write_env_file(
            &p,
            &[("SERIAL_DEFAULT_BAUDRATE", I(921600)), ("SHOW_TX", B(true))],
        )
        .unwrap();
        let content = fs::read_to_string(&p).unwrap();
        assert!(content.contains("SERIAL_DEFAULT_BAUDRATE=921600"));
        assert!(content.contains("SHOW_TX=true"));

        let (_d, p) = env_file("SERIAL_DEFAULT_BAUDRATE=115200\nLOG_DIR=logs\n# keep\n");
        write_env_file(&p, &[("SERIAL_DEFAULT_BAUDRATE", I(921600))]).unwrap();
        assert_eq!(
            fs::read_to_string(&p).unwrap(),
            "SERIAL_DEFAULT_BAUDRATE=921600\nLOG_DIR=logs\n# keep\n"
        );

        let (_d, p) = env_file("SERIAL_DEFAULT_BAUDRATE=115200\n");
        write_env_file(&p, &[("SHOW_TX", B(true))]).unwrap();
        assert_eq!(
            fs::read_to_string(&p).unwrap(),
            "SERIAL_DEFAULT_BAUDRATE=115200\nSHOW_TX=true\n"
        );
    }

    #[test]
    fn parse_and_format_values() {
        for v in ["true", "True", "TRUE", "1", "yes", "Yes", "on"] {
            assert_eq!(parse_env_value(v, SettingType::Bool).unwrap(), B(true));
        }
        for v in ["false", "False", "FALSE", "0", "no", "off"] {
            assert_eq!(parse_env_value(v, SettingType::Bool).unwrap(), B(false));
        }
        assert!(parse_env_value("maybe", SettingType::Bool).is_err());
        assert_eq!(
            parse_env_value("115200", SettingType::Int).unwrap(),
            I(115200)
        );
        assert_eq!(parse_env_value("0", SettingType::Int).unwrap(), I(0));
        assert_eq!(parse_env_value("1.5", SettingType::Float).unwrap(), F(1.5));
        assert_eq!(parse_env_value("0.2", SettingType::Float).unwrap(), F(0.2));
        assert_eq!(
            parse_env_value("COM3", SettingType::Str).unwrap(),
            s("COM3")
        );
        assert_eq!(
            parse_env_value("/dev/ttyUSB0", SettingType::Str).unwrap(),
            s("/dev/ttyUSB0")
        );
        assert_eq!(
            parse_env_value("\"COM3\"", SettingType::Str).unwrap(),
            s("COM3")
        );
        assert_eq!(
            parse_env_value("'COM3'", SettingType::Str).unwrap(),
            s("COM3")
        );
        assert_eq!(format_env_value(&B(true)), "true");
        assert_eq!(format_env_value(&B(false)), "false");
        assert_eq!(format_env_value(&I(115200)), "115200");
        assert_eq!(format_env_value(&F(1.5)), "1.5");
        assert_eq!(format_env_value(&F(1.0)), "1.0");
        assert_eq!(format_env_value(&F(1e16)), "1e+16");
        assert_eq!(format_env_value(&F(0.0001)), "0.0001");
        assert_eq!(format_env_value(&F(0.00001)), "1e-05");
    }

    #[test]
    fn app_settings_get_and_defaults() {
        let dir = test_dir();
        let settings = AppSettings::load(Some(&dir.path().join(".env"))).unwrap();
        assert_eq!(settings.get_int("SERIAL_DEFAULT_BAUDRATE").unwrap(), 115200);
        assert!(!settings.get_bool("SHOW_TX").unwrap());
        assert!(settings.get_bool("LOG_ENABLED").unwrap());
        assert_eq!(
            settings
                .get("UNKNOWN_KEY", SettingType::Str)
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
        assert_eq!(
            settings
                .get("SERIAL_DEFAULT_BAUDRATE", SettingType::Str)
                .unwrap_err()
                .code,
            ErrorCode::BadRequest
        );
        assert!(!settings
            .describe("SERIAL_DEFAULT_BAUDRATE")
            .unwrap()
            .is_empty());

        let (_d, p) = env_file("SERIAL_DEFAULT_BAUDRATE=921600\nSERIAL_DEFAULT_TIMEOUT=0.5\nSHOW_TX=true\nLOG_ENABLED=false\n");
        let settings = AppSettings::load(Some(&p)).unwrap();
        assert_eq!(settings.get_int("SERIAL_DEFAULT_BAUDRATE").unwrap(), 921600);
        assert_eq!(settings.get_float("SERIAL_DEFAULT_TIMEOUT").unwrap(), 0.5);
        assert!(settings.get_bool("SHOW_TX").unwrap());
        assert!(!settings.get_bool("LOG_ENABLED").unwrap());
        assert_eq!(settings.get_str("SERIAL_DEFAULT_PORT").unwrap(), "");

        let all = settings.all().unwrap();
        assert_eq!(all.len(), SETTING_META.len());
        let get = |k: &str| all.iter().find(|(key, _)| *key == k).unwrap().1.clone();
        assert_eq!(get("SERIAL_DEFAULT_BAUDRATE"), I(921600));
        assert_eq!(get("COLOR_COMMANDS"), B(true));
        assert_eq!(get("LOG_DIR"), s(""));
    }

    #[test]
    fn app_settings_set_persists_and_validates() {
        let dir = test_dir();
        let env = dir.path().join(".env");
        let mut settings = AppSettings::load(Some(&env)).unwrap();
        settings.set("SERIAL_DEFAULT_BAUDRATE", I(921600)).unwrap();
        assert_eq!(settings.get_int("SERIAL_DEFAULT_BAUDRATE").unwrap(), 921600);
        assert!(fs::read_to_string(&env)
            .unwrap()
            .contains("SERIAL_DEFAULT_BAUDRATE=921600"));
        settings.set("LOG_ENABLED", B(false)).unwrap();
        assert!(fs::read_to_string(&env)
            .unwrap()
            .contains("LOG_ENABLED=false"));
        assert!(settings.set("UNKNOWN_KEY", s("v")).is_err());
        assert!(settings
            .set("SERIAL_DEFAULT_BAUDRATE", s("not_an_int"))
            .is_err());

        settings
            .set_many(&[("SERIAL_DEFAULT_BAUDRATE", I(9600)), ("SHOW_TX", B(true))])
            .unwrap();
        assert_eq!(settings.get_int("SERIAL_DEFAULT_BAUDRATE").unwrap(), 9600);
        assert!(settings.get_bool("SHOW_TX").unwrap());
        let reloaded = AppSettings::load(Some(&env)).unwrap();
        assert_eq!(reloaded.get_int("SERIAL_DEFAULT_BAUDRATE").unwrap(), 9600);
    }

    #[test]
    fn serial_config_kwargs() {
        let (_d, p) = env_file(
            "SERIAL_DEFAULT_PORT=COM3\nSERIAL_DEFAULT_BAUDRATE=921600\nSERIAL_DEFAULT_DTR=true\n",
        );
        let kwargs = AppSettings::load(Some(&p))
            .unwrap()
            .to_serial_config_kwargs()
            .unwrap();
        assert_eq!(kwargs["port"], "COM3");
        assert_eq!(kwargs["baudrate"], 921600);
        assert_eq!(kwargs["dtr"], true);
        assert!(kwargs.contains_key("stopbits"));
        assert!(kwargs.contains_key("rtscts"));

        let dir = test_dir();
        let kwargs = AppSettings::load(Some(&dir.path().join(".env")))
            .unwrap()
            .to_serial_config_kwargs()
            .unwrap();
        assert!(!kwargs.contains_key("port"));
    }

    #[test]
    fn find_env_path_cases() {
        let dir = test_dir();
        assert_eq!(
            find_env_path(Some(&dir.path().join(".env"))).unwrap(),
            dir.path().join(".env")
        );
        assert_eq!(
            find_env_path(Some(dir.path())).unwrap(),
            dir.path().join(".env")
        );
        let nested = dir.path().join("a");
        fs::create_dir_all(&nested).unwrap();
        // Deep paths only check themselves (Python's depth quirk).
        assert_eq!(discover_env(&nested), None);
    }

    #[test]
    fn setting_meta_is_complete() {
        for key in [
            "SERIAL_DEFAULT_BAUDRATE",
            "SERIAL_DEFAULT_PORT",
            "LOG_DIR",
            "LOG_ENABLED",
            "SHOW_TX",
            "COLOR_COMMANDS",
            "LOCAL_ECHO",
            "RAW_INPUT",
        ] {
            assert!(setting_meta(key).is_some(), "{key}");
        }
        for meta in SETTING_META {
            assert!(!meta.description.is_empty());
        }
    }
}
