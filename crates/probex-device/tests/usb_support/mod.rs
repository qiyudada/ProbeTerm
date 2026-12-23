//! Shared helpers for the USB/ports integration tests: golden fixtures, fake sysfs
//! trees materialised from the specs `generate_golden.py` dumped, and JSON diffs.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use probex_device::usb::model::UsbNode;
use probex_device::usb::roles::InterfaceRole;
use serde_json::Value;

pub fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("usb")
}

pub fn fixture(name: &str) -> Value {
    let path = fixtures_dir().join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|err| panic!("parse {}: {err}", path.display()))
}

/// A scratch directory inside Cargo's per-target temp dir (never the system tmp).
pub fn scratch() -> tempfile::TempDir {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&base).expect("create target tmp dir");
    tempfile::Builder::new()
        .prefix("usb-")
        .tempdir_in(base)
        .expect("scratch dir")
}

/// A fake filesystem built from a `*.spec.json`. `root` is the sysfs root.
pub struct FakeFs {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub dev: PathBuf,
}

impl FakeFs {
    pub fn base(&self) -> &Path {
        self.dir.path()
    }

    /// Replace this tree's location with `<ROOT>` (and `<root>` lower-cased), as the
    /// goldens do.
    pub fn scrub(&self, value: &Value) -> Value {
        let mut text = value.to_string();
        let mut prefixes = vec![self.base().to_string_lossy().into_owned()];
        if let Ok(real) = self.base().canonicalize() {
            prefixes.push(real.to_string_lossy().into_owned());
        }
        prefixes.sort_by_key(|prefix| std::cmp::Reverse(prefix.len()));
        prefixes.dedup();
        for prefix in prefixes {
            let escaped = Value::String(prefix.clone()).to_string();
            text = text.replace(&escaped[1..escaped.len() - 1], "<ROOT>");
            let lower = Value::String(prefix.to_lowercase()).to_string();
            text = text.replace(&lower[1..lower.len() - 1], "<root>");
        }
        serde_json::from_str(&text).expect("scrubbed json")
    }
}

#[cfg(unix)]
pub fn materialize(spec_name: &str) -> FakeFs {
    let spec = fixture(spec_name);
    let dir = scratch();
    let base = dir.path().to_path_buf();
    for entry in spec["entries"].as_array().expect("entries") {
        let path = base.join(entry["path"].as_str().expect("path"));
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent dir");
        }
        match entry["type"].as_str().expect("type") {
            "dir" => std::fs::create_dir_all(&path).expect("dir"),
            "file" => {
                std::fs::write(&path, hex(entry["hex"].as_str().expect("hex"))).expect("file")
            }
            "symlink" => {
                let target = match entry.get("root_target").and_then(Value::as_str) {
                    Some(relative) => base.join(relative),
                    None => PathBuf::from(entry["target"].as_str().expect("target")),
                };
                std::os::unix::fs::symlink(target, &path).expect("symlink");
            }
            other => panic!("unknown entry type {other}"),
        }
    }
    let root = base.join(spec["root"].as_str().expect("root"));
    let dev = base.join(spec.get("dev").and_then(Value::as_str).unwrap_or("dev"));
    FakeFs { dir, root, dev }
}

pub fn hex(text: &str) -> Vec<u8> {
    let clean: String = text.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    (0..clean.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).expect("hex"))
        .collect()
}

/// The first place two JSON values differ, as a path.
pub fn first_difference(actual: &Value, expected: &Value, path: &str) -> Option<String> {
    match (actual, expected) {
        (Value::Object(a), Value::Object(e)) => {
            let a_keys: Vec<&String> = a.keys().collect();
            let e_keys: Vec<&String> = e.keys().collect();
            if a_keys != e_keys {
                return Some(format!(
                    "{path}: keys differ\n  actual:   {a_keys:?}\n  expected: {e_keys:?}"
                ));
            }
            a.iter()
                .find_map(|(key, value)| first_difference(value, &e[key], &format!("{path}.{key}")))
        }
        (Value::Array(a), Value::Array(e)) => {
            if a.len() != e.len() {
                return Some(format!(
                    "{path}: length {} != {}\n  actual:   {actual}\n  expected: {expected}",
                    a.len(),
                    e.len()
                ));
            }
            a.iter()
                .zip(e)
                .enumerate()
                .find_map(|(index, (a, e))| first_difference(a, e, &format!("{path}[{index}]")))
        }
        _ if actual == expected => None,
        _ => Some(format!(
            "{path}:\n  actual:   {actual}\n  expected: {expected}"
        )),
    }
}

/// Deep equality including object key order (the JSON contract is ordered).
#[track_caller]
pub fn assert_json_eq(actual: &Value, expected: &Value, context: &str) {
    if let Some(diff) = first_difference(actual, expected, "$") {
        panic!("{context}: JSON differs at {diff}");
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Rebuild a node from its `to_dict()` JSON (descriptors are not needed here).
pub fn node_from_json(value: &Value) -> UsbNode {
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let int = |key: &str| value.get(key).and_then(Value::as_i64);
    let mut node = UsbNode::new(text("id"), &text("kind"), text("label"));
    node.usb_path = text("usb_path");
    node.bus = int("bus");
    node.address = int("address");
    node.port_number = int("port_number");
    node.interface_number = int("interface_number");
    node.state = text("state");
    node.speed = text("speed");
    node.vid = int("vid");
    node.pid = int("pid");
    node.class_triple = text("class_triple");
    node.manufacturer = text("manufacturer");
    node.product = text("product");
    node.serial = text("serial");
    node.driver = text("driver");
    node.tty = strings(value.get("tty"));
    node.net = strings(value.get("net"));
    node.notes = strings(value.get("notes"));
    node.roles = value
        .get("roles")
        .and_then(Value::as_array)
        .map(|roles| {
            roles
                .iter()
                .map(|role| InterfaceRole {
                    kind: role["kind"].as_str().unwrap_or("").to_string(),
                    label: role["label"].as_str().unwrap_or("").to_string(),
                    confidence: role["confidence"].as_str().unwrap_or("").to_string(),
                    basis: strings(role.get("basis")),
                    note: role
                        .get("note")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    node.children = value
        .get("children")
        .and_then(Value::as_array)
        .map(|children| children.iter().map(node_from_json).collect())
        .unwrap_or_default();
    node
}

/// Find a node's JSON by id inside a `to_dict()` payload.
pub fn find_json<'a>(value: &'a Value, id: &str) -> Option<&'a Value> {
    if value.get("id").and_then(Value::as_str) == Some(id) {
        return Some(value);
    }
    for key in ["hosts", "children"] {
        if let Some(items) = value.get(key).and_then(Value::as_array) {
            if let Some(found) = items.iter().find_map(|item| find_json(item, id)) {
                return Some(found);
            }
        }
    }
    None
}
