//! Serial port enumeration and enrichment: what the desktop app served at
//! `GET /api/serial/ports`.
//!
//! Two layers, as in the original:
//!
//! 1. [`cli_ports_payload`] -- what `probex list --json --device-tree [--no-enrich]`
//!    printed: `{ports, groups, devices_without_ports}`, built from the system port
//!    list placed on the USB tree ([`crate::usb::serial_list`]).
//! 2. [`normalize_ports_payload`] and friends -- what `app-server.js` did to that
//!    before answering: badge roles (`role`, `roleLabel`, `roleConfidence`,
//!    `roleBasis`), `displayName`, `details`, the `devicesWithoutPorts` rename and
//!    the `enriched` flag. [`list_ports_payload`] is the two together.
//!
//! [`DeviceApi`] adds the route-level behaviour: the 30 s ports cache with
//! stale-while-revalidate and in-flight de-duplication, the forced-rescan pruning, the
//! 15 s USB tree cache, and the hot-plug signature that invalidates both.

// `ProbeXError` is the one error type every boundary shares; its size is a given.
#![allow(clippy::result_large_err)]

use std::sync::Mutex;
use std::time::Duration;

use once_cell::sync::Lazy;
use probex_domain::{ErrorCode, ProbeXError, Result};
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::usb::cache::TtlCache;
use crate::usb::model::UsbTree;
use crate::usb::roles::is_debug_serial_name;
use crate::usb::serial_list::{self, NativePnp, PortEnv, SystemPort};
use crate::usb::tree::{collect_usb_tree, devices_without_serial};
use crate::usb::HwinfoOutput;

/// `PORT_TREE_CACHE_TTL_MS`.
pub const PORT_TREE_CACHE_TTL: Duration = Duration::from_secs(30);
/// `USB_TREE_CACHE_TTL_MS`.
pub const USB_TREE_CACHE_TTL: Duration = Duration::from_secs(15);

// ── layer 1: the CLI payload ─────────────────────────────────────────────────

/// `probex list --json --device-tree` (`enrich = false` adds `--no-enrich`).
pub fn cli_ports_payload(enrich: bool) -> Result<Value> {
    let tree = collect_usb_tree(false, None);
    let ports = serial_list::system_ports()
        .map_err(|message| ProbeXError::new(ErrorCode::DeviceError, message))?;
    let pnp = NativePnp::new();
    Ok(cli_ports_payload_with(
        &ports,
        enrich,
        Some(&tree),
        &PortEnv::system(&pnp),
    ))
}

/// [`cli_ports_payload`] over explicit inputs (tests, fixtures).
pub fn cli_ports_payload_with(
    ports: &[SystemPort],
    enrich: bool,
    tree: Option<&UsbTree>,
    env: &PortEnv,
) -> Value {
    let listed = serial_list::list_available_ports(ports, enrich, tree, env);
    let groups = serial_list::build_device_tree_groups(&listed);
    let portless = tree.map(devices_without_serial).unwrap_or_default();
    json!({
        "ports": listed,
        "groups": groups,
        "devices_without_ports": portless,
    })
}

/// `GET /api/serial/ports?enrich=0|1` without the cache: the normalised payload
/// plus `enriched`.
pub fn list_ports_payload(enrich: bool) -> Result<Value> {
    let raw = cli_ports_payload(enrich)?;
    Ok(with_enriched(normalize_ports_payload(&raw), enrich))
}

fn with_enriched(mut payload: Value, enrich: bool) -> Value {
    if let Value::Object(map) = &mut payload {
        map.insert("enriched".into(), json!(enrich));
    }
    payload
}

// ── layer 2: app-server.js ───────────────────────────────────────────────────

/// JavaScript `String(value || '')`.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
        Some(Value::Bool(true)) => "true".to_string(),
        Some(Value::Number(number)) => {
            let float = number.as_f64().unwrap_or(0.0);
            if float == 0.0 || float.is_nan() {
                String::new()
            } else if let Some(int) = number.as_i64() {
                int.to_string()
            } else {
                number.to_string()
            }
        }
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                Value::Bool(false) => "false".to_string(),
                Value::Number(_) if item.as_f64() == Some(0.0) => "0".to_string(),
                other => js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

/// JavaScript `String.prototype.trim`.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
}

fn js_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(number)) => number
            .as_f64()
            .is_some_and(|float| float != 0.0 && !float.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// `normalizePortsPayload`: enrich every port, keep the CLI's groups (re-pointing their
/// ports at the enriched entries) or build fallback groups, and rename
/// `devices_without_ports` to `devicesWithoutPorts`.
pub fn normalize_ports_payload(payload: &Value) -> Value {
    let raw_ports = match payload {
        Value::Array(items) => items.clone(),
        Value::Object(map) => map
            .get("ports")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let ports = enrich_serial_ports(&raw_ports);
    let mut by_device: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for port in &ports {
        by_device.insert(js_string(port.get("device")), port.clone());
    }
    let raw_groups = payload
        .get("groups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let groups: Vec<Value> = if raw_groups.is_empty() {
        build_fallback_port_groups(&ports)
    } else {
        raw_groups
            .iter()
            .filter_map(|group| {
                let mut out = group.as_object().cloned().unwrap_or_default();
                let group_ports: Vec<Value> = group
                    .get("ports")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .map(|port| {
                                by_device
                                    .get(&js_string(port.get("device")))
                                    .cloned()
                                    .unwrap_or_else(|| enrich_serial_port(port))
                            })
                            .filter(|port| js_truthy(port.get("device")))
                            .collect()
                    })
                    .unwrap_or_default();
                if group_ports.is_empty() {
                    return None;
                }
                out.insert("ports".into(), Value::Array(group_ports));
                Some(Value::Object(out))
            })
            .collect()
    };
    let devices_without_ports: Vec<Value> = payload
        .get("devices_without_ports")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|entry| js_truthy(entry.get("id")))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    json!({
        "ports": ports,
        "groups": groups,
        "devicesWithoutPorts": devices_without_ports,
    })
}

/// `enrichSerialPorts`: enrich each, drop entries without a device.
pub fn enrich_serial_ports(ports: &[Value]) -> Vec<Value> {
    ports
        .iter()
        .map(enrich_serial_port)
        .filter(|port| js_truthy(port.get("device")))
        .collect()
}

/// How the USB role kinds land in the picker's badge vocabulary.
fn serial_role_tag(kind: &str) -> Option<(&'static str, &'static str)> {
    Some(match kind {
        "at" => ("at", "AT"),
        "debug" => ("debug", "DEBUG"),
        "diag" => ("diag", "DIAG"),
        "modem" => ("modem", "MODEM"),
        "nmea" => ("modem", "NMEA"),
        "bridge" => ("serial", "SERIAL"),
        "cdc-acm" => ("serial", "SERIAL"),
        "unknown" => ("serial", "UNKNOWN"),
        "data" => ("data", "DATA"),
        _ => return None,
    })
}

/// Kinds that answer a different question than "which port do I type AT into".
const NON_SERIAL_ROLE_KINDS: [&str; 5] = ["hub", "storage", "hid", "video", "printer"];

/// `enrichSerialPort`: badge role (the USB tree's answer when it has one, never a
/// guess over it), `displayName` and `details`.
pub fn enrich_serial_port(port: &Value) -> Value {
    let mut item: Map<String, Value> = port.as_object().cloned().unwrap_or_default();
    let device = js_trim(&js_string(item.get("device"))).to_string();
    item.insert("device".into(), json!(device));
    if device.is_empty() {
        return Value::Object(item);
    }

    let kind = js_string(item.get("role")).to_lowercase();
    if !kind.is_empty() && !NON_SERIAL_ROLE_KINDS.contains(&kind.as_str()) {
        let (tag, label) = match serial_role_tag(&kind) {
            Some((tag, label)) => (tag.to_string(), label.to_string()),
            None => ("serial".to_string(), kind.to_uppercase()),
        };
        item.insert("role".into(), json!(tag));
        item.insert("roleLabel".into(), json!(label));
        item.insert(
            "roleConfidence".into(),
            json!(js_string(item.get("role_confidence"))),
        );
        let basis = match item.get("role_basis") {
            Some(Value::Array(items)) => Value::Array(items.clone()),
            _ => Value::Array(Vec::new()),
        };
        item.insert("roleBasis".into(), basis);
    } else {
        let role = detect_serial_port_role(&item);
        item.insert("role".into(), json!(role));
        item.insert("roleLabel".into(), json!(serial_port_role_label(role)));
    }
    let display_name = build_serial_port_display_name(&item);
    item.insert("displayName".into(), json!(display_name));
    let details = build_serial_port_details(&item);
    item.insert("details".into(), json!(details));
    Value::Object(item)
}

static ROLE_AT: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:(?-u:\b)at(?-u:\b)|at\s*port|usb\s*at|serial-at|application\s*interface)")
        .expect("regex")
});
static ROLE_DEBUG: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:debug|dbg|console|uart|shell|diagnostic console|linux)").expect("regex")
});
static ROLE_DIAG: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:diag|diagnostic|dm port|qdl|qdloader|edl|download)").expect("regex")
});
static ROLE_MODEM: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?:modem|nmea|gps|gnss|wwan)").expect("regex"));

/// The fallback: a guess from name and hwid text only, used when the USB tree had
/// no answer for this port.
pub fn detect_serial_port_role(port: &Map<String, Value>) -> &'static str {
    if [
        "friendly_name",
        "description",
        "name",
        "interface",
        "product",
    ]
    .iter()
    .any(|key| is_debug_serial_name(&js_string(port.get(*key))))
    {
        return "debug";
    }
    let text = serial_port_search_text(port);
    if ROLE_AT.is_match(&text) {
        "at"
    } else if ROLE_DEBUG.is_match(&text) {
        "debug"
    } else if ROLE_DIAG.is_match(&text) {
        "diag"
    } else if ROLE_MODEM.is_match(&text) {
        "modem"
    } else {
        "serial"
    }
}

fn serial_port_search_text(port: &Map<String, Value>) -> String {
    [
        "device",
        "friendly_name",
        "description",
        "name",
        "interface",
        "subsystem",
        "driver",
        "manufacturer",
        "product",
        "hwid",
        "aliases",
    ]
    .iter()
    .map(|key| js_string(port.get(*key)))
    .collect::<Vec<_>>()
    .join(" ")
}

/// `serialPortRoleLabel`.
pub fn serial_port_role_label(role: &str) -> &'static str {
    match role {
        "at" => "AT",
        "debug" => "DEBUG",
        "diag" => "DIAG",
        "modem" => "MODEM",
        _ => "SERIAL",
    }
}

/// `buildSerialPortDisplayName`: friendly name, product, description, alias, device.
pub fn build_serial_port_display_name(port: &Map<String, Value>) -> String {
    let alias = alias_summary(port.get("aliases"));
    [
        js_string(port.get("friendly_name")),
        js_string(port.get("product")),
        js_string(port.get("description")),
        alias,
    ]
    .iter()
    .map(|value| js_trim(value).to_string())
    .find(|value| !value.is_empty())
    .unwrap_or_else(|| js_string(port.get("device")))
}

/// `buildSerialPortDetails`: the distinct non-empty facts, joined with ` · `.
pub fn build_serial_port_details(port: &Map<String, Value>) -> String {
    let mut details: Vec<String> = Vec::new();
    let values = [
        js_string(port.get("interface")),
        js_string(port.get("subsystem")),
        js_string(port.get("driver")),
        js_string(port.get("manufacturer")),
        js_string(port.get("location_path")),
        js_string(port.get("serial_number")),
        alias_summary(port.get("aliases")),
    ];
    for value in values {
        let text = js_trim(&value).to_string();
        if !text.is_empty() && !details.contains(&text) {
            details.push(text);
        }
    }
    details.join(" · ")
}

/// Node's `path.basename` for this platform (trailing separators ignored).
fn path_basename(text: &str) -> String {
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let trimmed = text.trim_end_matches(separators);
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed.rsplit(separators).next().unwrap_or("").to_string()
}

/// `aliasSummary`: the `/dev/serial/by-id/` alias if there is one, else the first,
/// as a basename.
pub fn alias_summary(aliases: Option<&Value>) -> String {
    let text = js_string(aliases);
    let parts: Vec<&str> = text
        .split('|')
        .map(js_trim)
        .filter(|part| !part.is_empty())
        .collect();
    if let Some(by_id) = parts
        .iter()
        .find(|part| part.contains("/dev/serial/by-id/"))
    {
        return path_basename(by_id);
    }
    parts
        .first()
        .map(|part| path_basename(part))
        .unwrap_or_default()
}

/// `buildFallbackPortGroups`: by `tree_group`, else `displayName`, else "Serial Ports".
pub fn build_fallback_port_groups(ports: &[Value]) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut grouped: std::collections::HashMap<String, Vec<Value>> =
        std::collections::HashMap::new();
    for port in ports {
        let raw = if js_truthy(port.get("tree_group")) {
            js_string(port.get("tree_group"))
        } else if js_truthy(port.get("displayName")) {
            js_string(port.get("displayName"))
        } else {
            "Serial Ports".to_string()
        };
        let name = Some(js_trim(&raw).to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Serial Ports".into());
        if !grouped.contains_key(&name) {
            order.push(name.clone());
        }
        grouped.entry(name).or_default().push(port.clone());
    }
    order
        .into_iter()
        .map(|name| json!({ "name": name, "ports": grouped.remove(&name).unwrap_or_default() }))
        .collect()
}

/// `portDeviceSet`: the identity of a listing, used to prune stale cache entries.
pub fn port_device_set(payload: &Value) -> String {
    let utf16_sorted = |mut items: Vec<String>| {
        items.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        items.join(",")
    };
    let devices: Vec<String> = payload
        .get("ports")
        .and_then(Value::as_array)
        .map(|ports| {
            ports
                .iter()
                .map(|port| js_string(port.get("device")))
                .collect()
        })
        .unwrap_or_default();
    let portless: Vec<String> = payload
        .get("devicesWithoutPorts")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .map(|entry| match entry.get("id") {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(text)) => text.clone(),
                    Some(other) => other.to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    format!("{}|{}", utf16_sorted(devices), utf16_sorted(portless))
}

/// `usbHotplugSignature` (`null` off Linux).
pub fn usb_hotplug_signature() -> Option<String> {
    crate::usb::signature()
}

// ── route-level behaviour ────────────────────────────────────────────────────

fn join_error(err: tokio::task::JoinError) -> ProbeXError {
    ProbeXError::app(format!("device scan task failed: {err}"))
}

/// The device endpoints with app-server's caching: `GET /api/serial/ports`,
/// `GET /api/usb/tree`, `GET /api/usb/signature` and `GET /api/hwinfo`. Scans run on
/// the blocking pool; methods must be called inside a Tokio runtime.
pub struct DeviceApi {
    ports: TtlCache<Value>,
    usb_tree: TtlCache<Value>,
    signature: Mutex<Option<String>>,
}

impl Default for DeviceApi {
    fn default() -> Self {
        Self::new()
    }
}

impl DeviceApi {
    pub fn new() -> Self {
        Self::with_ttls(PORT_TREE_CACHE_TTL, USB_TREE_CACHE_TTL)
    }

    pub fn with_ttls(ports_ttl: Duration, usb_tree_ttl: Duration) -> Self {
        Self {
            ports: TtlCache::new(ports_ttl),
            usb_tree: TtlCache::new(usb_tree_ttl),
            signature: Mutex::new(None),
        }
    }

    /// The cache key app-server used, minus its repo/resources prefix.
    pub fn ports_cache_key(enrich: bool) -> &'static str {
        if enrich {
            "enriched"
        } else {
            "fast"
        }
    }

    pub fn ports_cache(&self) -> &TtlCache<Value> {
        &self.ports
    }

    pub fn usb_tree_cache(&self) -> &TtlCache<Value> {
        &self.usb_tree
    }

    /// `GET /api/serial/ports?enrich=0|1&force=0|1`.
    pub async fn serial_ports(&self, enrich: bool, force: bool) -> Result<Value> {
        self.serial_ports_with(enrich, force, move || async move {
            tokio::task::spawn_blocking(move || list_ports_payload(enrich))
                .await
                .map_err(join_error)?
        })
        .await
    }

    /// [`serial_ports`](Self::serial_ports) with an injectable scanner (tests).
    pub async fn serial_ports_with<F, Fut>(
        &self,
        enrich: bool,
        force: bool,
        scan: F,
    ) -> Result<Value>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Value>> + Send + 'static,
    {
        let key = Self::ports_cache_key(enrich);
        let payload = self.ports.get_or_revalidate(key, force, scan).await?;
        if force {
            // A forced scan that sees a different set of ports makes every other
            // cached listing stale; left alone, the next pass would repaint the old list.
            let devices = port_device_set(&payload);
            self.ports
                .retain(|_, cached| port_device_set(cached) == devices);
        }
        Ok(payload)
    }

    /// `GET /api/usb/tree[?node=<id>][&force=1]`.
    pub async fn usb_tree(&self, node: Option<&str>, force: bool) -> Result<Value> {
        let node = node.map(str::trim).unwrap_or("").to_string();
        let key = node.clone();
        self.usb_tree
            .get_or_load(&key, force, move || async move {
                tokio::task::spawn_blocking(move || crate::usb::tree_payload(Some(&node)))
                    .await
                    .map_err(join_error)?
            })
            .await
    }

    /// `GET /api/usb/signature`: `{signature, supported}`; a moved signature drops
    /// both caches.
    pub fn usb_signature(&self) -> Value {
        self.usb_signature_with(usb_hotplug_signature())
    }

    /// [`usb_signature`](Self::usb_signature) for a given fingerprint (tests).
    pub fn usb_signature_with(&self, signature: Option<String>) -> Value {
        let mut last = self
            .signature
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(current) = &signature {
            if last.as_ref().is_some_and(|previous| previous != current) {
                self.ports.clear();
                self.usb_tree.clear();
            }
            *last = Some(current.clone());
        }
        json!({ "signature": signature, "supported": signature.is_some() })
    }

    /// `GET /api/hwinfo?format=...`.
    pub async fn hwinfo(&self, format: &str) -> Result<HwinfoOutput> {
        let format = format.to_string();
        tokio::task::spawn_blocking(move || crate::usb::hwinfo(&format))
            .await
            .map_err(join_error)?
    }
}
