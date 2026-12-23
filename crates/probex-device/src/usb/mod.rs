//! USB device tree: topology, descriptors and evidence-backed port roles (port of
//! the Python `src/usb` package, plus `hwinfo` and `device_types`).
//!
//! The kernel (or the PnP database) already knows which hub port a device sits on,
//! the descriptor bytes it reported, which driver bound each interface and the
//! interface string the device supplied. This module reads that picture instead of
//! guessing it from device names.
//!
//! * [`descriptors`] -- pure parsing of a raw descriptor blob.
//! * [`model`] -- the tree types and their JSON projection.
//! * [`roles`] -- interface -> functional role, with the evidence behind it.
//! * [`compositions`] -- per-VID:PID layouts, used only when descriptors cannot decide.
//! * [`backends`] -- sysfs (Linux) and PnP/SetupAPI (Windows) enumeration.
//! * [`tree`] -- platform dispatch, tty -> node mapping, per-device summaries.
//! * [`serial_list`] -- the serial port listing enriched with USB placement.
//! * [`hwinfo`], [`device_types`], [`cache`] -- environment snapshot, VID:PID names,
//!   and the TTL cache the API layer uses.
//!
//! The API-shaped entry points are [`tree_payload`], [`signature`] and [`hwinfo`].

// `ProbeXError` is the one error type every boundary shares; its size is a given.
#![allow(clippy::result_large_err)]

pub mod backends;
pub mod cache;
pub mod compositions;
pub mod descriptors;
pub mod device_types;
pub mod hwinfo;
pub mod model;
pub(crate) mod pyutil;
pub mod roles;
pub mod serial_list;
pub mod tree;

use std::path::Path;

use probex_domain::{ProbeXError, Result};
use serde_json::{json, Value};

pub use cache::TtlCache;
pub use hwinfo::HwinfoOutput;
pub use model::{UsbNode, UsbTree};
pub use tree::{collect_usb_tree, devices_without_serial, port_usb_info, usb_device_summaries};

/// `GET /api/usb/tree` (and `?node=<id>`): with no node, the whole tree without
/// descriptors plus the per-device `devices` summaries (`probex usb --json
/// --no-descriptors`); with a node, that node alone with its descriptors (`probex usb
/// --json --details <id>`).
pub fn tree_payload(details_node: Option<&str>) -> Result<Value> {
    let node = details_node.map(str::trim).filter(|node| !node.is_empty());
    let tree = collect_usb_tree(node.is_some(), None);
    tree_payload_from(&tree, node)
}

/// [`tree_payload`] over an already-built tree (tests, other backends).
pub fn tree_payload_from(tree: &UsbTree, details_node: Option<&str>) -> Result<Value> {
    match details_node.map(str::trim).filter(|node| !node.is_empty()) {
        Some(node_id) => match tree.find(node_id) {
            Some(node) => Ok(node.to_json(true)),
            None => {
                let available: Vec<&str> = tree
                    .walk()
                    .into_iter()
                    .map(|node| node.id.as_str())
                    .collect();
                let mut message = format!("未找到节点 {node_id}");
                if !available.is_empty() {
                    message.push_str(&format!("\n可用的节点 id：{}", available.join(", ")));
                }
                Err(ProbeXError::not_found(message)
                    .with_details(json!({ "node": node_id, "available": available })))
            }
        },
        None => {
            let mut payload = tree.to_map(false);
            payload.insert("devices".into(), Value::Array(usb_device_summaries(tree)));
            Ok(Value::Object(payload))
        }
    }
}

/// `GET /api/usb/signature`'s fingerprint: USB device entries (with their devnum, so
/// a re-plug into the same socket still moves it) and USB tty nodes. `None` where
/// there is no cheap source (anything but Linux) or sysfs cannot be read.
pub fn signature() -> Option<String> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    signature_at(Path::new("/sys"), Path::new("/dev"))
}

/// [`signature`] against explicit roots.
pub fn signature_at(sys_root: &Path, dev_root: &Path) -> Option<String> {
    let base = sys_root.join("bus").join("usb").join("devices");
    let mut parts: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(&base).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(':') {
            continue;
        }
        let devnum = std::fs::read_to_string(base.join(&name).join("devnum"))
            .map(|text| text.trim().to_string())
            .unwrap_or_default();
        parts.push(format!("{name}#{devnum}"));
    }
    let tty = regex::Regex::new(r"^tty(USB|ACM|GS)\d+$").expect("regex");
    for entry in std::fs::read_dir(dev_root).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if tty.is_match(&name) {
            parts.push(name);
        }
    }
    parts.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    Some(parts.join(","))
}

/// `GET /api/hwinfo?format=json|markdown|text` (`probex hwinfo --format ...`).
pub fn hwinfo(format: &str) -> Result<HwinfoOutput> {
    Ok(hwinfo::hwinfo_payload(format))
}

/// `json.dumps(value, indent=2, ensure_ascii=False)`.
pub(crate) fn json_dumps_indent2(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}
