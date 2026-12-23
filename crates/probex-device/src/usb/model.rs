//! The device tree data model and its JSON projection (port of `src/usb/model.py`).
//!
//! One node type covers every level -- host controller, hub, port, device,
//! interface -- because the levels differ in which fields they fill, not in how
//! they behave. `UsbNode::to_json` is the single JSON contract that `probex usb
//! --json`, the MCP tool and `/api/usb/tree` all emit; keys are snake_case.

use serde_json::{json, Map, Value};

use super::descriptors::UsbDescriptor;
use super::roles::{confidence_label, InterfaceRole};

pub const HOST: &str = "host";
pub const HUB: &str = "hub";
pub const PORT: &str = "port";
pub const DEVICE: &str = "device";
pub const INTERFACE: &str = "interface";

pub const DETAIL_FULL: &str = "full";
pub const DETAIL_TOPOLOGY: &str = "topology";

/// One node of the USB tree. `id` is the handle every other surface uses: the sysfs
/// name on Linux (`3-4.2`, `3-4.2:1.2`, `3-3-port1`), the PnP instance ID on Windows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsbNode {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub usb_path: String,
    pub bus: Option<i64>,
    pub address: Option<i64>,
    /// The physical port this node sits on (its own number for a port node).
    pub port_number: Option<i64>,
    /// `bInterfaceNumber`, on interface nodes only.
    pub interface_number: Option<i64>,
    pub state: String,
    pub speed: String,
    pub vid: Option<i64>,
    pub pid: Option<i64>,
    pub class_triple: String,
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
    pub driver: String,
    /// tty devices reachable through this node; containers carry their children's union.
    pub tty: Vec<String>,
    /// Network interfaces this interface node registered.
    pub net: Vec<String>,
    pub roles: Vec<InterfaceRole>,
    /// Raw descriptors; empty when unavailable or not asked for (the reason is a note).
    pub descriptors: Vec<UsbDescriptor>,
    pub notes: Vec<String>,
    pub children: Vec<UsbNode>,
}

fn put_str(payload: &mut Map<String, Value>, key: &str, value: &str) {
    if !value.is_empty() {
        payload.insert(key.into(), json!(value));
    }
}

fn put_int(payload: &mut Map<String, Value>, key: &str, value: Option<i64>) {
    if let Some(value) = value {
        payload.insert(key.into(), json!(value));
    }
}

fn put_list(payload: &mut Map<String, Value>, key: &str, value: &[String]) {
    if !value.is_empty() {
        payload.insert(key.into(), json!(value));
    }
}

impl UsbNode {
    pub fn new(id: impl Into<String>, kind: &str, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: kind.to_string(),
            label: label.into(),
            ..Self::default()
        }
    }

    pub fn vid_pid(&self) -> String {
        match (self.vid, self.pid) {
            (Some(vid), Some(pid)) => format!("{vid:04x}:{pid:04x}"),
            _ => String::new(),
        }
    }

    /// Whether this node is itself a way in to a serial port. Hubs and ports carry
    /// their descendants' ttys for display but are not one specific port.
    pub fn is_serial(&self) -> bool {
        (self.kind == DEVICE || self.kind == INTERFACE) && !self.tty.is_empty()
    }

    /// This node and every descendant, depth first, in tree order.
    pub fn walk(&self) -> Vec<&UsbNode> {
        let mut out = vec![self];
        for child in &self.children {
            out.extend(child.walk());
        }
        out
    }

    pub fn to_json(&self, include_descriptors: bool) -> Value {
        Value::Object(self.to_map(include_descriptors))
    }

    pub fn to_map(&self, include_descriptors: bool) -> Map<String, Value> {
        let mut payload = Map::new();
        payload.insert("id".into(), json!(self.id));
        payload.insert("kind".into(), json!(self.kind));
        payload.insert("label".into(), json!(self.label));
        put_str(&mut payload, "usb_path", &self.usb_path);
        put_int(&mut payload, "bus", self.bus);
        put_int(&mut payload, "address", self.address);
        put_int(&mut payload, "port_number", self.port_number);
        put_int(&mut payload, "interface_number", self.interface_number);
        put_str(&mut payload, "state", &self.state);
        put_str(&mut payload, "speed", &self.speed);
        put_int(&mut payload, "vid", self.vid);
        put_int(&mut payload, "pid", self.pid);
        put_str(&mut payload, "vid_pid", &self.vid_pid());
        put_str(&mut payload, "class_triple", &self.class_triple);
        put_str(&mut payload, "manufacturer", &self.manufacturer);
        put_str(&mut payload, "product", &self.product);
        put_str(&mut payload, "serial", &self.serial);
        put_str(&mut payload, "driver", &self.driver);
        put_list(&mut payload, "tty", &self.tty);
        put_list(&mut payload, "net", &self.net);
        if !self.roles.is_empty() {
            payload.insert(
                "roles".into(),
                Value::Array(self.roles.iter().map(InterfaceRole::to_json).collect()),
            );
        }
        put_list(&mut payload, "notes", &self.notes);
        if include_descriptors && !self.descriptors.is_empty() {
            payload.insert(
                "descriptors".into(),
                Value::Array(
                    self.descriptors
                        .iter()
                        .map(UsbDescriptor::to_json)
                        .collect(),
                ),
            );
        }
        if !self.children.is_empty() {
            payload.insert(
                "children".into(),
                Value::Array(
                    self.children
                        .iter()
                        .map(|child| child.to_json(include_descriptors))
                        .collect(),
                ),
            );
        }
        payload
    }

    /// The CLI's indented text tree. Empty ports are hidden unless
    /// `show_empty_ports` (`--all-ports`).
    pub fn format_text(&self, indent: usize, show_empty_ports: bool) -> String {
        let marker = "  ".repeat(indent);
        let summary = self.summary();
        let mut lines = vec![if summary.is_empty() {
            format!("{marker}{}", self.label)
        } else {
            format!("{marker}{}  · {summary}", self.label)
        }];
        for role in &self.roles {
            let basis = if role.basis.is_empty() {
                "无".to_string()
            } else {
                role.basis.join("; ")
            };
            lines.push(format!("{marker}  依据: {basis}"));
            if !role.note.is_empty() {
                lines.push(format!("{marker}  ! {}", role.note));
            }
        }
        lines.extend(self.notes.iter().map(|note| format!("{marker}  ! {note}")));
        for child in &self.children {
            if show_empty_ports || child.kind != PORT || !child.children.is_empty() {
                lines.push(child.format_text(indent + 1, show_empty_ports));
            }
        }
        lines.join("\n")
    }

    fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.state.is_empty() && self.state != "configured" {
            parts.push(self.state.clone());
        }
        let vid_pid = self.vid_pid();
        if !vid_pid.is_empty() && (self.kind == DEVICE || self.kind == HUB) {
            parts.push(vid_pid);
        }
        if !self.class_triple.is_empty() {
            parts.push(self.class_triple.clone());
        }
        if !self.driver.is_empty() {
            parts.push(format!("driver={}", self.driver));
        }
        if !self.speed.is_empty() {
            parts.push(format!("{} Mbps", self.speed));
        }
        if !self.tty.is_empty() {
            parts.push(format!("tty={}", self.tty.join(",")));
        }
        if !self.net.is_empty() {
            parts.push(format!("net={}", self.net.join(",")));
        }
        parts.extend(
            self.roles
                .iter()
                .map(|role| format!("[{}·{}]", role.label, confidence_label(&role.confidence))),
        );
        parts.join(" · ")
    }
}

/// A whole machine's USB tree, plus how complete the picture is. `detail_level` is
/// the honesty switch the UI keys off; `detail_note` says why when it is not `full`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbTree {
    pub platform: String,
    pub source: String,
    pub hosts: Vec<UsbNode>,
    pub detail_level: String,
    pub detail_note: String,
    pub warnings: Vec<String>,
    /// Which configuration the descriptors describe, when that matters.
    pub configuration_note: String,
}

impl UsbTree {
    pub fn new(platform: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            platform: platform.into(),
            source: source.into(),
            hosts: Vec::new(),
            detail_level: DETAIL_FULL.to_string(),
            detail_note: String::new(),
            warnings: Vec::new(),
            configuration_note: String::new(),
        }
    }

    pub fn walk(&self) -> Vec<&UsbNode> {
        self.hosts.iter().flat_map(UsbNode::walk).collect()
    }

    pub fn find(&self, node_id: &str) -> Option<&UsbNode> {
        self.walk().into_iter().find(|node| node.id == node_id)
    }

    /// Every node that is a way in to a serial port.
    pub fn tty_nodes(&self) -> Vec<&UsbNode> {
        self.walk()
            .into_iter()
            .filter(|node| node.is_serial())
            .collect()
    }

    pub fn to_json(&self, include_descriptors: bool) -> Value {
        Value::Object(self.to_map(include_descriptors))
    }

    pub fn to_map(&self, include_descriptors: bool) -> Map<String, Value> {
        let mut payload = Map::new();
        payload.insert("platform".into(), json!(self.platform));
        payload.insert("source".into(), json!(self.source));
        payload.insert("detail_level".into(), json!(self.detail_level));
        payload.insert("detail_note".into(), json!(self.detail_note));
        payload.insert(
            "hosts".into(),
            Value::Array(
                self.hosts
                    .iter()
                    .map(|host| host.to_json(include_descriptors))
                    .collect(),
            ),
        );
        put_str(&mut payload, "configuration_note", &self.configuration_note);
        put_list(&mut payload, "warnings", &self.warnings);
        payload
    }

    /// The tree as indented text, with its limits stated under it.
    pub fn format_text(&self, show_empty_ports: bool) -> String {
        if self.hosts.is_empty() {
            if !self.detail_note.is_empty() {
                return self.detail_note.clone();
            }
            let mut parts = vec!["未发现 USB 设备。".to_string()];
            parts.extend(self.other_caveats());
            return parts.join("\n\n");
        }
        let body = self
            .hosts
            .iter()
            .map(|host| host.format_text(0, show_empty_ports))
            .collect::<Vec<_>>()
            .join("\n");
        let caveats = self.caveats();
        if caveats.is_empty() {
            body
        } else {
            format!("{body}\n\n{}", caveats.join("\n"))
        }
    }

    /// Everything that says this picture is incomplete, in display order.
    pub fn caveats(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.detail_note.is_empty() {
            lines.push(self.detail_note.clone());
        }
        lines.extend(self.other_caveats());
        lines
    }

    fn other_caveats(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.configuration_note.is_empty() {
            lines.push(self.configuration_note.clone());
        }
        lines.extend(
            self.warnings
                .iter()
                .map(|warning| format!("枚举警告：{warning}")),
        );
        lines
    }
}
