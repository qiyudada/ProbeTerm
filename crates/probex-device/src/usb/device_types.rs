//! USB VID/PID -> friendly device name (port of `src/device_types.py`).
//!
//! Lookup priority: a user `serial-device-map.json` found by walking up from the
//! working directory, then the built-in table, then `""`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use super::pyutil::py_strip;

const QUECTEL_MODULES: &[(&str, &str)] = &[
    ("0x2C7C:0x0125", "Quectel EC20/EC25/EG25-G"),
    ("0x2C7C:0x0121", "Quectel EC21"),
    ("0x2C7C:0x0296", "Quectel BG96"),
    ("0x2C7C:0x0435", "Quectel EC25-AF"),
    ("0x2C7C:0x0512", "Quectel EG12/EP06"),
    ("0x2C7C:0x0620", "Quectel EG91"),
    ("0x2C7C:0x0700", "Quectel BG95-M3"),
    ("0x2C7C:0x0800", "Quectel RM500Q-GL / BG95"),
    ("0x2C7C:0x0801", "Quectel RM520N-GL"),
    ("0x2C7C:0x0900", "Quectel RM502Q-AE"),
    ("0x2C7C:0x6001", "Quectel EC200A"),
    ("0x2C7C:0x6004", "Quectel EG060W-EAAA"),
    ("0x2C7C:0x6005", "Quectel EC200A series (PID 6005)"),
    ("0x2C7C:0x600C", "Quectel RG220AB-EU (PID 600C)"),
    ("0x2C7C:0x0306", "Quectel EM06"),
    // Lower-case `b` as in the reference table: normalised keys never match it.
    ("0x2C7C:0x030b", "Quectel EM12"),
    ("0x2C7C:0x0316", "Quectel EM160R-GL"),
    ("0x2C7C:0x0802", "Quectel RM521F"),
    ("0x2C7C:0x9215", "Quectel EC20 (R2.1)"),
];

const USB_UART_BRIDGES: &[(&str, &str)] = &[
    ("0x10C4:0xEA60", "Silicon Labs CP210x UART Bridge"),
    ("0x10C4:0xEA70", "Silicon Labs CP2105 UART Bridge"),
    ("0x10C4:0xEA71", "Silicon Labs CP2108 UART Bridge"),
    ("0x0403:0x6001", "FTDI FT232 UART Bridge"),
    ("0x0403:0x6010", "FTDI FT2232 UART Bridge"),
    ("0x0403:0x6011", "FTDI FT4232 UART Bridge"),
    ("0x0403:0x6014", "FTDI FT232H UART Bridge"),
    ("0x1A86:0x7523", "WCH CH340 UART Bridge"),
    ("0x1A86:0x5523", "WCH CH341 UART Bridge"),
    ("0x1A86:0x55D3", "WCH CH343 UART Bridge"),
    ("0x067B:0x2303", "Prolific PL2303 UART Bridge"),
    ("0x067B:0x23A3", "Prolific PL2303TA UART Bridge"),
    ("0x067B:0x23C3", "Prolific PL2303RA UART Bridge"),
    ("0x2E8A:0x0005", "Raspberry Pi Pico UART Bridge"),
    ("0x2341:0x0043", "Arduino Uno (ATmega16U2)"),
    ("0x2341:0x0001", "Arduino Mega 2560"),
];

pub const DEVICE_MAP_FILE: &str = "serial-device-map.json";

static MODULE_NAME: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(?:Quectel\s+)?((?:EC|EG|EP|EM|RG|RM|BG|BC|AG|SG|FC|UC|MC|AF|LG|SC)[0-9A-Z-]{2,})\b").expect("regex")
});
static MODULE_CORE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(?:EC|EG|EP|EM|RG|RM|BG|BC|AG|SG|FC|UC|MC|AF|LG|SC)[0-9A-Z-]{2,}\b")
        .expect("regex")
});
static GENERIC_NAMES: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r"(?i)^USB Composite Device$",
        r"(?i)^Quectel USB (?:AT|DIAG|Modem) Port",
        r"(?i)^Remote NDIS",
        r"(?i)^Android ADB",
    ]
    .iter()
    .map(|pattern| Regex::new(pattern).expect("regex"))
    .collect()
});
static COMPOSITE_SUFFIX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\s+USB\s+Composite\s+Device$").expect("regex"));
static COM_NAME_SUFFIX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\s+\(COM\d+\)$").expect("regex"));
static EMPTY_PARENS: Lazy<Regex> = Lazy::new(|| Regex::new(r"[（(]\s*[）)]").expect("regex"));

fn clean_windows_usb_module_name(name: &str) -> String {
    let mut text = py_strip(name).to_string();
    if text.is_empty() {
        return String::new();
    }
    if text.contains(';') && text.starts_with('@') {
        text = py_strip(text.rsplit(';').next().unwrap_or("")).to_string();
    }
    text = py_strip(&COMPOSITE_SUFFIX.replace(&text, "")).to_string();
    py_strip(&COM_NAME_SUFFIX.replace(&text, "")).to_string()
}

fn looks_like_specific_module_name(name: &str) -> bool {
    let text = py_strip(name);
    if text.is_empty() || GENERIC_NAMES.iter().any(|pattern| pattern.is_match(text)) {
        return false;
    }
    MODULE_CORE.is_match(text)
}

/// Every concrete module name in `name`, in first-seen order, without duplicates.
///
/// Windows sometimes puts the same module name in every function's friendly name
/// while leaving the composite device itself generic. Keeping the full list here
/// lets both the USB tree and port listing use the same extraction rules.
pub fn module_names_from_text(name: &str) -> Vec<String> {
    let text = clean_windows_usb_module_name(name);
    if text.is_empty() {
        return Vec::new();
    }
    let mut names = Vec::new();
    for found in MODULE_NAME.captures_iter(&text) {
        let name = py_strip(&found[1]).to_string();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// A concrete module name (`EC200A-EUAB`) in a device name, or `""`.
pub fn specific_module_name_from_text(name: &str) -> String {
    let text = clean_windows_usb_module_name(name);
    if !looks_like_specific_module_name(&text) {
        return String::new();
    }
    module_names_from_text(&text)
        .into_iter()
        .next()
        .unwrap_or(text)
}

/// Remove a module name and the empty parentheses it leaves behind.
pub fn remove_module_name(name: &str, module: &str) -> String {
    if name.is_empty() || module.is_empty() {
        return name.to_string();
    }
    let without = name.replace(module, "");
    py_strip(&EMPTY_PARENS.replace_all(&without, "")).to_string()
}

fn builtin(key: &str) -> Option<&'static str> {
    QUECTEL_MODULES
        .iter()
        .chain(USB_UART_BRIDGES.iter())
        .find(|(candidate, _)| *candidate == key)
        .map(|(_, name)| *name)
}

/// Walk up (at most 10 levels) from `start` looking for `serial-device-map.json`.
fn find_map_file(start: &Path) -> Option<PathBuf> {
    let mut current = start.to_path_buf();
    for _ in 0..10 {
        let candidate = current.join(DEVICE_MAP_FILE);
        if candidate.is_file() {
            return Some(candidate);
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => break,
        }
    }
    None
}

/// Parse a user map; anything malformed yields an empty map.
pub fn parse_external_map(text: &str) -> HashMap<String, String> {
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(text) else {
        return HashMap::new();
    };
    data.iter()
        .filter_map(|(key, value)| {
            let value = value.as_str()?.trim();
            let key = key.trim();
            (!key.is_empty() && !value.is_empty()).then(|| (key.to_string(), value.to_string()))
        })
        .collect()
}

static EXTERNAL_MAP: Lazy<Mutex<Option<HashMap<String, String>>>> = Lazy::new(|| Mutex::new(None));

fn load_external_map() -> HashMap<String, String> {
    let mut guard = EXTERNAL_MAP
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .get_or_insert_with(|| {
            std::env::current_dir()
                .ok()
                .and_then(|cwd| find_map_file(&cwd))
                .and_then(|path| std::fs::read_to_string(path).ok())
                .map(|text| parse_external_map(&text))
                .unwrap_or_default()
        })
        .clone()
}

/// Clear the cached external mapping so it is re-read on next lookup.
pub fn reload_external_map() {
    *EXTERNAL_MAP
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

/// `0x` stays lower case, the hex digits go upper case.
fn norm(value: &str) -> String {
    let lowered = value.trim().to_lowercase();
    match lowered.strip_prefix("0x") {
        Some(rest) => format!("0x{}", rest.to_uppercase()),
        None => lowered.to_uppercase(),
    }
}

/// A friendly device name for a VID:PID pair (`"0x2c7c"`, `"0x6005"`), or `""`.
pub fn lookup_device_name(vid: &str, pid: &str) -> String {
    let key = format!("{}:{}", norm(vid), norm(pid));
    if let Some(external) = load_external_map()
        .get(&key)
        .filter(|name| !name.is_empty())
    {
        return external.clone();
    }
    builtin(&key).unwrap_or("").to_string()
}

/// As [`lookup_device_name`], with an explicit user map (tests).
pub fn lookup_device_name_with(vid: &str, pid: &str, external: &HashMap<String, String>) -> String {
    let key = format!("{}:{}", norm(vid), norm(pid));
    if let Some(name) = external.get(&key).filter(|name| !name.is_empty()) {
        return name.clone();
    }
    builtin(&key).unwrap_or("").to_string()
}
