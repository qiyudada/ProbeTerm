//! Enumerate the USB tree through the Windows PnP database (port of
//! `backends/windows_pnp.py`).
//!
//! Windows exposes no equivalent of the sysfs descriptor blob, so this backend reads
//! the PnP device tree instead -- natively, through SetupAPI/CfgMgr32, where the
//! Python original shelled out to PowerShell's `Get-PnpDevice`. The records carry the
//! instance id (`USB\VID_2C7C&PID_6005&MI_02\...`), the parent instance id (the real
//! topology), `LocationInfo` (`Port_#0002.Hub_#0004`), the COM port name, and the
//! hardware/compatible IDs where the USB class triple survives.
//!
//! Two honest limits are carried into the output: there are no descriptor bytes
//! (`detail_level` is always `topology`) and no empty ports.
//!
//! Everything downstream of the enumeration is pure and testable on any platform: a
//! record is a JSON object with the same keys the PowerShell query emitted.

use std::collections::HashMap;

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{Map, Value};

use crate::usb::compositions::{
    load_compositions, lookup_composition, CompositionTable, ModuleComposition,
};
use crate::usb::device_types::{module_names_from_text, remove_module_name};
use crate::usb::model::{self as m, UsbNode, UsbTree};
use crate::usb::pyutil::{py_str, py_strip, py_truthy};
use crate::usb::roles::{classify_interface, InterfaceFacts, InterfaceRole};

pub const PLATFORM: &str = "windows";
pub const SOURCE: &str = "pnp";

/// Shown whenever raw descriptors would have gone; the page renders it verbatim.
pub const DETAIL_NOTE: &str = "当前平台（Windows）不提供原始 USB 描述符字节流：描述符由系统 USB 栈消费后不再发布。本页的拓扑、硬件 ID、驱动与 COM 口来自系统 PnP 数据库，描述符字段表在此平台不可用。";

static VID: Lazy<Regex> = Lazy::new(|| Regex::new(r"VID_([0-9A-Fa-f]{4})").expect("regex"));
static PID: Lazy<Regex> = Lazy::new(|| Regex::new(r"PID_([0-9A-Fa-f]{4})").expect("regex"));
static MI: Lazy<Regex> = Lazy::new(|| Regex::new(r"MI_([0-9A-Fa-f]{2})").expect("regex"));
static CLASS: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)Class_([0-9A-F]{2})").expect("regex"));
static SUBCLASS: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)SubClass_([0-9A-F]{2})").expect("regex"));
static PROT: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)Prot_([0-9A-F]{2})").expect("regex"));
static LOCATION: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)Port_#(\d+)\.Hub_#(\d+)").expect("regex"));
static LOCATION_PATH_PORT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)#USB\((\d+)\)").expect("regex"));
static COM_SUFFIX: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\s*\(COM\d+\)\s*$").expect("regex"));
static COM_NAME: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^COM\d+$").expect("regex"));
static COM_IN_NAME: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\((COM\d+)\)").expect("regex"));
static MI_SUFFIX: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)&MI_[0-9A-F]{2}").expect("regex"));
static REV_SUFFIX: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)&REV_[0-9A-F]{4}").expect("regex"));
static DIGITS: Lazy<Regex> = Lazy::new(|| Regex::new(r"\d+").expect("regex"));
static COMPACT_USB_PATH: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^(?:usb)?\d+(?:[-.]\d+)*$").expect("regex"));

const HUB_CLASS: i64 = 0x09;
const ROOT_HUB_PREFIX: &str = "USB\\ROOT_HUB";
const HUB_SERVICES: [&str; 3] = ["usbhub", "usbhub3", "usbhub20"];
const HUB_IDS: [&str; 3] = ["USB20_HUB", "USB30_HUB", "ROOT_HUB"];

/// One PnP record, keyed like the PowerShell query: `instance_id`, `status`,
/// `service`, `friendly`, `bus_reported`, `device_desc`, `manufacturer`,
/// `port_name`, `driver_desc`, `location`, `address`, `bus_number`, `parent`,
/// `hardware_ids`, `compatible_ids`.
pub type PnpItem = Map<String, Value>;

/// One real hub port from the Windows USB hub IOCTL. `connected` distinguishes a
/// present device from the empty ports shown in a usbtree-style topology.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubPortFact {
    pub hub_id: String,
    pub number: i64,
    pub connected: bool,
    pub speed: String,
}

/// Build the tree from the PnP database. `include_descriptors` is accepted and
/// ignored -- the platform has none to give.
pub fn collect_tree(_include_descriptors: bool) -> UsbTree {
    let result = enumerate_usb_items();
    #[cfg(windows)]
    let hub_ports = result
        .as_ref()
        .ok()
        .map(|items| native::hub_port_facts(items))
        .unwrap_or_default();
    #[cfg(not(windows))]
    let tree = collect_tree_from(result);
    #[cfg(windows)]
    let mut tree = collect_tree_from(result);
    #[cfg(windows)]
    apply_hub_port_facts(&mut tree, &hub_ports);
    tree
}

/// The tree for an enumeration outcome; pure, so the degradation paths are testable.
pub fn collect_tree_from(result: Result<Vec<PnpItem>, String>) -> UsbTree {
    let mut tree = UsbTree::new(PLATFORM, SOURCE);
    tree.detail_level = m::DETAIL_TOPOLOGY.to_string();
    tree.detail_note = DETAIL_NOTE.to_string();

    let items = match result {
        Ok(items) => items,
        Err(error) => {
            tree.detail_note = format!("读取系统 PnP 设备树失败（{error}），只能给出空树。");
            tree.warnings.push(format!("SetupAPI 查询失败：{error}"));
            return tree;
        }
    };
    let items: Vec<PnpItem> = items
        .into_iter()
        .filter(|item| item.get("instance_id").is_some_and(py_truthy))
        .collect();
    if items.is_empty() {
        tree.detail_note = "系统 PnP 数据库中没有任何在线 USB 设备。".to_string();
        return tree;
    }

    tree.hosts = build_hosts(&items);
    if tree.hosts.is_empty() {
        tree.detail_note = "PnP 记录里没有可用的父子关系，无法还原出设备树结构。".to_string();
    }
    tree.warnings.extend(completeness_warnings(&items));
    tree
}

// ── parsing ──────────────────────────────────────────────────────────────────

/// Parse PowerShell-style JSON (a bare object, an array, or nothing) into records.
/// Anything unparseable yields an empty list, never a guess.
pub fn parse_pnp_items(payload: &str) -> Vec<PnpItem> {
    let text = py_strip(payload);
    if text.is_empty() {
        return Vec::new();
    }
    let data = match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(map)) => vec![Value::Object(map)],
        Ok(Value::Array(items)) => items,
        _ => return Vec::new(),
    };
    data.into_iter()
        .filter_map(|item| match item {
            Value::Object(map) if map.get("instance_id").is_some_and(py_truthy) => Some(map),
            _ => None,
        })
        .collect()
}

/// A string field, tolerating the array PowerShell sometimes hands back.
pub fn text(item: &PnpItem, key: &str) -> String {
    match item.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::Array(parts)) => {
            let joined = parts
                .iter()
                .filter(|part| py_truthy(part))
                .map(py_str)
                .collect::<Vec<_>>()
                .join(" ");
            py_strip(&joined).to_string()
        }
        Some(value) => py_strip(&py_str(value)).to_string(),
    }
}

fn raw_str(item: &PnpItem, key: &str) -> String {
    item.get(key).map(py_str).unwrap_or_default()
}

fn instance_id(item: &PnpItem) -> String {
    raw_str(item, "instance_id")
}

fn hex_of(pattern: &Regex, haystack: &str) -> Option<i64> {
    pattern
        .captures(haystack)
        .and_then(|found| i64::from_str_radix(&found[1], 16).ok())
}

fn ids_text(item: &PnpItem) -> String {
    format!(
        "{} {}",
        text(item, "hardware_ids"),
        text(item, "compatible_ids")
    )
}

/// The interface class triple from the hardware/compatible IDs. `Class_00` ("the
/// interfaces say") is a gap, reported as `""` rather than `00/00/00`.
pub fn class_triple(item: &PnpItem) -> String {
    let ids = ids_text(item);
    let class_code = hex_of(&CLASS, &ids);
    if class_code.unwrap_or(0) == 0 {
        return String::new();
    }
    [class_code, hex_of(&SUBCLASS, &ids), hex_of(&PROT, &ids)]
        .iter()
        .map(|value| {
            value
                .map(|value| format!("{value:02X}"))
                .unwrap_or_else(|| "??".to_string())
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn port_number(item: &PnpItem) -> Option<i64> {
    LOCATION
        .captures(&text(item, "location"))
        .and_then(|found| found[1].parse().ok())
}

/// Which interface of a composite device this node is, from its `MI_` suffix.
pub fn interface_number(item: &PnpItem) -> Option<i64> {
    hex_of(&MI, &instance_id(item))
}

pub fn is_hub(item: &PnpItem) -> bool {
    if is_host_controller(item) {
        return false;
    }
    if instance_id(item)
        .to_uppercase()
        .starts_with(ROOT_HUB_PREFIX)
    {
        return true;
    }
    // USBHUB3 hubs often publish only `USB\USB20_HUB`-style compatible ids, so the
    // hub driver and those ids count as much as `Class_09`.
    let service = text(item, "service").to_lowercase();
    if HUB_SERVICES.contains(&service.as_str()) {
        return true;
    }
    let ids = ids_text(item).to_uppercase();
    if HUB_IDS.iter().any(|marker| ids.contains(marker)) {
        return true;
    }
    hex_of(&CLASS, &ids) == Some(HUB_CLASS)
}

/// A synthetic record for the controller a root hub hangs off (not a USB device).
pub fn is_host_controller(item: &PnpItem) -> bool {
    item.get("host_controller").is_some_and(py_truthy)
}

/// The COM port this node owns, or `""`. The port-name property is authoritative;
/// the friendly name's `(COM5)` suffix is the fallback.
pub fn com_port(item: &PnpItem) -> String {
    let reported = text(item, "port_name").to_uppercase();
    if COM_NAME.is_match(&reported) {
        return reported;
    }
    COM_IN_NAME
        .captures(&text(item, "friendly"))
        .map(|found| found[1].to_uppercase())
        .unwrap_or_default()
}

/// The node's own name, without the COM suffix Windows appends to serial ports.
pub fn display_name(item: &PnpItem) -> String {
    for key in ["friendly", "bus_reported", "device_desc"] {
        let value = text(item, key);
        if !value.is_empty() {
            return py_strip(&COM_SUFFIX.replace(&value, "")).to_string();
        }
    }
    String::new()
}

/// The parent's instance id: from the OS when it says, from the id when it does not
/// (`...&MI_02\SERIAL` without the `MI_`/`REV_` parts).
pub fn parent_id(item: &PnpItem) -> String {
    let reported = text(item, "parent");
    if !reported.is_empty() {
        return reported;
    }
    let instance = instance_id(item);
    let Some(index) = instance.rfind('\\') else {
        return String::new();
    };
    let (head, tail) = (&instance[..index], &instance[index + 1..]);
    let stripped = MI_SUFFIX.replace_all(head, "");
    let stripped = REV_SUFFIX.replace_all(&stripped, "").into_owned();
    if stripped == head {
        return String::new();
    }
    format!("{stripped}\\{tail}")
}

// ── topology ─────────────────────────────────────────────────────────────────

/// Reconstruct the tree from parent instance ids and return its roots. A node whose
/// parent is not among the present USB devices becomes a root (the root hub, whose
/// parent is a PCI controller).
pub fn build_hosts(items: &[PnpItem]) -> Vec<UsbNode> {
    let table = load_compositions(None, None);
    build_hosts_with(items, &table)
}

pub fn build_hosts_with(items: &[PnpItem], compositions: &CompositionTable) -> Vec<UsbNode> {
    // Instance ids are case-insensitive, and Windows does not agree with itself on
    // the case: `SetupDiGetDeviceInstanceId` upper-cases the unique-id part while
    // `DEVPKEY_Device_Parent` keeps it as stored (`...\5&e8dd70a&0&9`). Matching
    // them verbatim orphaned every device and flattened the whole tree.
    let mut order: Vec<String> = Vec::new();
    let mut nodes: HashMap<String, UsbNode> = HashMap::new();
    let mut parents: HashMap<String, String> = HashMap::new();
    for item in items {
        let instance = instance_id(item).to_uppercase();
        if nodes.contains_key(&instance) {
            continue;
        }
        nodes.insert(instance.clone(), build_node(item, compositions));
        parents.insert(instance.clone(), parent_id(item).to_uppercase());
        order.push(instance);
    }

    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    let mut roots: Vec<String> = Vec::new();
    for instance in &order {
        let parent = &parents[instance];
        if nodes.contains_key(parent) && parent != instance {
            children
                .entry(parent.clone())
                .or_default()
                .push(instance.clone());
        } else {
            roots.push(instance.clone());
        }
    }

    fn assemble(
        instance: &str,
        nodes: &mut HashMap<String, UsbNode>,
        children: &HashMap<String, Vec<String>>,
    ) -> UsbNode {
        let mut node = nodes.remove(instance).unwrap_or_default();
        for child in children.get(instance).into_iter().flatten() {
            if nodes.contains_key(child) {
                let mut child = assemble(child, nodes, children);
                // A function the composite driver spawned without an `MI_` id
                // (`UsbNcm Host Device` under usbccgp) is one of the device's
                // interfaces, not another device on the bus.
                if node.kind == m::DEVICE && child.kind == m::DEVICE {
                    child.kind = m::INTERFACE.to_string();
                }
                node.children.push(child);
            }
        }
        // A composite device's functions are its interfaces; the device node itself
        // has none, and classifying it as "interface 0" only produced "unknown".
        if node.kind == m::DEVICE && node.children.iter().any(|c| c.kind == m::INTERFACE) {
            node.roles.clear();
        }
        lift_composite_module_names(&mut node);
        node
    }

    let mut hosts = Vec::new();
    for (root_index, root) in roots.into_iter().enumerate() {
        let mut node = assemble(&root, &mut nodes, &children);
        aggregate_tty(&mut node);
        assign_usb_paths(&mut node, None, root_index as i64 + 1);
        if node.kind == m::HOST {
            for child in &mut node.children {
                label_root_hub(child);
            }
        } else {
            label_root_hub(&mut node);
        }
        hosts.push(node);
    }
    hosts
}

/// Fill in the compact Windows display path (`1-9-3-2`) when LocationPaths did
/// not provide one. The tree already carries the parent chain and each device's
/// port number, so this is deterministic and testable off-Windows.
fn assign_usb_paths(node: &mut UsbNode, parent_path: Option<&str>, fallback_bus: i64) {
    if node.kind == m::HOST {
        for child in &mut node.children {
            assign_usb_paths(child, None, fallback_bus);
        }
        return;
    }

    let is_root_hub = node.kind == m::HUB && parent_path.is_none();
    if is_root_hub {
        node.usb_path = format!("usb{fallback_bus}");
    } else if node.kind == m::INTERFACE {
        if let Some(parent_path) = parent_path {
            node.usb_path = parent_path.to_string();
        }
    } else if let (Some(parent_path), Some(port)) = (parent_path, node.port_number) {
        node.usb_path = if let Some(bus) = parent_path.strip_prefix("usb") {
            format!("{bus}-{port}")
        } else {
            format!("{parent_path}-{port}")
        };
    }

    let child_parent = Some(node.usb_path.as_str());
    for child in &mut node.children {
        assign_usb_paths(child, child_parent, fallback_bus);
    }
}

fn location_ports(item: &PnpItem) -> Vec<i64> {
    let paths = text(item, "location_paths");
    let first = paths.split_whitespace().next().unwrap_or("");
    LOCATION_PATH_PORT
        .captures_iter(first)
        .filter_map(|found| found[1].parse().ok())
        .collect()
}

fn local_usb_path(item: &PnpItem, instance: &str) -> String {
    let bus = digits(&text(item, "bus_number")).unwrap_or(1);
    let ports = location_ports(item);
    if ports.is_empty() {
        if instance.to_uppercase().starts_with(ROOT_HUB_PREFIX) {
            return format!("usb{bus}");
        }
        return instance.to_string();
    }
    format!(
        "{bus}-{}",
        ports
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join("-")
    )
}

/// Insert explicit port nodes under every hub and decorate them with the real
/// connection state and link speed from the hub IOCTLs. Connected children move
/// under their physical port; empty ports remain visible with their compact path.
pub fn apply_hub_port_facts(tree: &mut UsbTree, facts: &[HubPortFact]) {
    for host in &mut tree.hosts {
        apply_hub_port_facts_to_node(host, facts);
    }
}

fn apply_hub_port_facts_to_node(node: &mut UsbNode, facts: &[HubPortFact]) {
    let mut hub_facts: Vec<&HubPortFact> = facts
        .iter()
        .filter(|fact| fact.hub_id.eq_ignore_ascii_case(&node.id))
        .collect();
    hub_facts.sort_by_key(|fact| fact.number);

    if node.kind == m::HUB && !hub_facts.is_empty() {
        let old_children = std::mem::take(&mut node.children);
        let mut matched: HashMap<i64, Vec<UsbNode>> = HashMap::new();
        let mut unmatched = Vec::new();
        for child in old_children {
            if let Some(port) = child
                .port_number
                .filter(|port| hub_facts.iter().any(|fact| fact.number == *port))
            {
                matched.entry(port).or_default().push(child);
            } else {
                unmatched.push(child);
            }
        }

        let mut ports = Vec::new();
        for fact in hub_facts {
            let path = if let Some(bus) = node.usb_path.strip_prefix("usb") {
                format!("{bus}-{}", fact.number)
            } else if COMPACT_USB_PATH.is_match(&node.usb_path) {
                format!("{}-{}", node.usb_path, fact.number)
            } else {
                String::new()
            };
            let mut port = UsbNode::new(
                format!("{}#port-{}", node.id, fact.number),
                m::PORT,
                format!("端口 {}", fact.number),
            );
            port.usb_path = path;
            port.port_number = Some(fact.number);
            port.speed = fact.speed.clone();
            port.state = if fact.connected || matched.contains_key(&fact.number) {
                "connected".to_string()
            } else {
                "empty".to_string()
            };
            port.children = matched.remove(&fact.number).unwrap_or_default();
            for child in &mut port.children {
                if child.speed.is_empty() {
                    child.speed = port.speed.clone();
                }
            }
            port.tty = union_tty(&port.children);
            ports.push(port);
        }
        node.children = ports;
        node.children.extend(unmatched);
    }

    for child in &mut node.children {
        apply_hub_port_facts_to_node(child, facts);
    }
}

fn union_tty(nodes: &[UsbNode]) -> Vec<String> {
    let mut ttys = Vec::new();
    for node in nodes {
        for tty in &node.tty {
            if !ttys.contains(tty) {
                ttys.push(tty.clone());
            }
        }
    }
    ttys
}

/// Windows often leaves the `usbccgp` container named "USB Composite Device"
/// while putting the actual module name in parentheses on every child function.
/// Move that name to the container so it is shown once, at the level a reader
/// treats as the physical module, and remove the repeated copies beneath it.
fn lift_composite_module_names(node: &mut UsbNode) {
    if node.kind != m::DEVICE || !node.children.iter().any(|child| child.kind == m::INTERFACE) {
        return;
    }

    let mut modules = Vec::new();
    for child in &node.children {
        collect_module_names(child, &mut modules);
    }
    if modules.is_empty() {
        return;
    }

    if node.label.to_lowercase().contains("usb composite device") {
        let mut parts = Vec::new();
        push_unique(&mut parts, &node.manufacturer);
        let mut brands = Vec::new();
        for child in &node.children {
            collect_known_brands(child, &mut brands);
        }
        for brand in brands {
            push_unique(&mut parts, &brand);
        }
        for module in &modules {
            push_unique(&mut parts, module);
        }
        push_unique(&mut parts, "USB Composite Device");
        node.label = parts.join(" ");
    } else {
        let missing: Vec<String> = modules
            .iter()
            .filter(|module| !node.label.contains(module.as_str()))
            .cloned()
            .collect();
        if !missing.is_empty() {
            node.label = format!("{}（{}）", node.label, missing.join(" / "));
        }
    }

    let product_names_module = modules
        .iter()
        .all(|module| node.product.contains(module.as_str()));
    if node.product.is_empty() || !product_names_module {
        node.product = modules.join(" / ");
    }

    for child in &mut node.children {
        strip_module_names(child, &modules);
    }
}

fn push_unique(parts: &mut Vec<String>, value: &str) {
    let value = py_strip(value);
    if !value.is_empty() && !parts.iter().any(|seen| seen.eq_ignore_ascii_case(value)) {
        parts.push(value.to_string());
    }
}

fn collect_known_brands(node: &UsbNode, out: &mut Vec<String>) {
    const BRANDS: [&str; 10] = [
        "Quectel",
        "Fibocom",
        "Thales",
        "Telit",
        "Sierra Wireless",
        "u-blox",
        "MeiG",
        "Huawei",
        "ZTE",
        "Anysmart",
    ];
    let text = format!("{} {} {}", node.label, node.product, node.manufacturer);
    for brand in BRANDS {
        if text.to_lowercase().contains(&brand.to_lowercase())
            && !out.iter().any(|seen| seen.eq_ignore_ascii_case(brand))
        {
            out.push(brand.to_string());
        }
    }
    for child in &node.children {
        collect_known_brands(child, out);
    }
}

fn collect_module_names(node: &UsbNode, out: &mut Vec<String>) {
    for text in [&node.label, &node.product] {
        for module in module_names_from_text(text) {
            if !out
                .iter()
                .any(|seen: &String| seen.eq_ignore_ascii_case(&module))
            {
                out.push(module);
            }
        }
    }
    for child in &node.children {
        collect_module_names(child, out);
    }
}

fn strip_module_names(node: &mut UsbNode, modules: &[String]) {
    for module in modules {
        node.label = remove_module_name(&node.label, module);
        node.product = remove_module_name(&node.product, module);
    }
    for child in &mut node.children {
        strip_module_names(child, modules);
    }
}

fn build_node(item: &PnpItem, compositions: &CompositionTable) -> UsbNode {
    let instance = instance_id(item);
    let number = interface_number(item);
    let hub = is_hub(item);
    let port = com_port(item);
    let triple = class_triple(item);
    let name = display_name(item);

    let (kind, label) = if is_host_controller(item) {
        let description = text(item, "device_desc");
        let label = if name.is_empty() {
            instance.clone()
        } else if description.is_empty()
            || name.to_lowercase().contains(&description.to_lowercase())
        {
            name.clone()
        } else {
            format!("{name} - {description}")
        };
        (m::HOST, label)
    } else if let Some(number) = number {
        let label = if name.is_empty() {
            format!("接口 {number}")
        } else {
            name.clone()
        };
        (m::INTERFACE, label)
    } else if hub {
        (m::HUB, hub_label(item, &name, &instance))
    } else {
        (m::DEVICE, device_label(item, &name, &instance))
    };

    let host = kind == m::HOST;
    let mut node = UsbNode::new(instance.clone(), kind, label);
    node.usb_path = local_usb_path(item, &instance);
    node.bus = digits(&text(item, "bus_number"));
    node.address = digits(&text(item, "address"));
    node.port_number = port_number(item);
    node.interface_number = number;
    node.state = text(item, "status").to_lowercase();
    node.vid = hex_of(&VID, &instance);
    node.pid = hex_of(&PID, &instance);
    node.class_triple = triple.clone();
    node.manufacturer = text(item, "manufacturer");
    node.product = if number.is_none() && !host {
        Some(text(item, "bus_reported"))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| name.clone())
    } else {
        name.clone()
    };
    node.driver = Some(text(item, "service"))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| text(item, "driver_desc"));
    node.tty = if port.is_empty() {
        Vec::new()
    } else {
        vec![port]
    };

    // A composite device's own node describes the device, not a function; a device
    // with no `MI_` children *is* its single interface and is classified as one.
    if !host && (number.is_some() || !hub) {
        let composition = composition(item, compositions);
        node.roles = vec![role_for(
            item,
            &triple,
            &name,
            number.unwrap_or(0),
            composition.as_ref(),
        )];
    }
    node
}

fn hub_label(item: &PnpItem, name: &str, instance: &str) -> String {
    if instance.to_uppercase().starts_with(ROOT_HUB_PREFIX) {
        return device_label(item, name, instance);
    }
    let reported = text(item, "bus_reported");
    let manufacturer = text(item, "manufacturer");
    if reported.is_empty()
        || manufacturer.is_empty()
        || reported
            .to_lowercase()
            .contains(&manufacturer.to_lowercase())
    {
        return device_label(item, name, instance);
    }
    format!("{manufacturer} {reported}")
}

/// A device's or hub's label: the Windows name, plus the product string the device
/// itself reported when Windows replaced it with a generic one ("USB Composite
/// Device" says nothing about which module it is).
fn device_label(item: &PnpItem, name: &str, instance: &str) -> String {
    if name.is_empty() {
        return instance.to_string();
    }
    let reported = text(item, "bus_reported");
    if reported.is_empty() || name.to_lowercase().contains(&reported.to_lowercase()) {
        return name.to_string();
    }
    format!("{name}（{reported}）")
}

fn role_for(
    item: &PnpItem,
    triple: &str,
    name: &str,
    number: i64,
    composition: Option<&ModuleComposition>,
) -> InterfaceRole {
    let (class_code, subclass, protocol) = split_triple(triple);
    let mut facts = InterfaceFacts::new(number)
        .class(class_code, subclass, protocol)
        .string(name)
        .driver(text(item, "service"));
    // A friendly name is composed by the driver or the system, not the device.
    facts.string_source = "Windows 设备友好名".to_string();
    facts.string_is_device_declared = false;
    classify_interface(&facts, composition)
}

fn split_triple(triple: &str) -> (i64, i64, i64) {
    let mut values: Vec<i64> = triple
        .split('/')
        .map(|part| crate::usb::pyutil::py_int(part, 16).unwrap_or(0))
        .collect();
    while values.len() < 3 {
        values.push(0);
    }
    (values[0], values[1], values[2])
}

fn composition(item: &PnpItem, compositions: &CompositionTable) -> Option<ModuleComposition> {
    let instance = instance_id(item);
    lookup_composition(
        hex_of(&VID, &instance)?,
        hex_of(&PID, &instance)?,
        Some(compositions),
    )
}

fn digits(value: &str) -> Option<i64> {
    DIGITS
        .find(value)
        .and_then(|found| found.as_str().parse().ok())
}

/// Union of the COM ports beneath a container, depth first.
fn aggregate_tty(node: &mut UsbNode) {
    for child in &mut node.children {
        aggregate_tty(child);
    }
    crate::usb::backends::linux_sysfs::aggregate_tty(node);
}

fn label_root_hub(root: &mut UsbNode) {
    if root.kind != m::HUB || root.children.is_empty() {
        return;
    }
    if !root.label.contains("根集线器") && !root.label.to_lowercase().contains("root hub") {
        root.label = format!("根集线器 {}", root.label);
    }
}

fn completeness_warnings(items: &[PnpItem]) -> Vec<String> {
    let mut warnings = Vec::new();
    let interfaces: Vec<&PnpItem> = items
        .iter()
        .filter(|item| interface_number(item).is_some())
        .collect();
    if !interfaces.is_empty() && !interfaces.iter().any(|item| !com_port(item).is_empty()) {
        warnings.push(
            "本次枚举到的接口都没有附带 COM 口名，串口相关的跳转可能因此不可用（驱动尚未加载或设备正被占用）。".to_string(),
        );
    }
    if !items.iter().any(is_hub) {
        warnings.push("PnP 记录里没有集线器，树结构可能不完整。".to_string());
    }
    warnings
}

/// The node owning a `COM5`-style port name, case-insensitive: the *most specific*
/// one, since containers carry the union of their descendants' ports.
pub fn find_node<'a>(hosts: &'a [UsbNode], device: &str) -> Option<&'a UsbNode> {
    let wanted = py_strip(device).to_uppercase();
    if wanted.is_empty() {
        return None;
    }
    let mut best: Option<&UsbNode> = None;
    let mut best_depth: i64 = -1;
    fn walk<'a>(node: &'a UsbNode, depth: i64, out: &mut Vec<(i64, &'a UsbNode)>) {
        out.push((depth, node));
        for child in &node.children {
            walk(child, depth + 1, out);
        }
    }
    for host in hosts {
        let mut all = Vec::new();
        walk(host, 0, &mut all);
        for (depth, node) in all {
            if depth > best_depth && node.tty.iter().any(|name| name.to_uppercase() == wanted) {
                best = Some(node);
                best_depth = depth;
            }
        }
    }
    best
}

// ── native enumeration ───────────────────────────────────────────────────────

/// Every present device under the `USB` enumerator, as PnP records.
#[cfg(windows)]
pub fn enumerate_usb_items() -> Result<Vec<PnpItem>, String> {
    native::enumerate("USB")
}

#[cfg(not(windows))]
pub fn enumerate_usb_items() -> Result<Vec<PnpItem>, String> {
    Err("当前平台不是 Windows，SetupAPI 不可用".to_string())
}

#[cfg(windows)]
pub(crate) mod native {
    //! SetupAPI / CfgMgr32 access. Every call is checked; a property that cannot be
    //! read is simply absent from the record, like `Get-PnpDeviceProperty` leaves it.

    use serde_json::{json, Value};
    use windows_sys::core::GUID;
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_DevNode_Status, CM_Get_Device_IDW, CM_Get_Device_Interface_ListW,
        CM_Get_Device_Interface_List_SizeW, CM_Get_Parent, SetupDiClassGuidsFromNameW,
        SetupDiCreateDeviceInfoList, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
        SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW, SetupDiGetDevicePropertyW,
        SetupDiGetDeviceRegistryPropertyW, SetupDiOpenDevRegKey, SetupDiOpenDeviceInfoW,
        CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CR_SUCCESS, DICS_FLAG_GLOBAL, DIGCF_ALLCLASSES,
        DIGCF_PRESENT, DIREG_DEV, DN_HAS_PROBLEM, HDEVINFO, SP_DEVINFO_DATA,
    };
    use windows_sys::Win32::Devices::Properties::{
        DEVPKEY_Device_Address, DEVPKEY_Device_BusNumber, DEVPKEY_Device_BusReportedDeviceDesc,
        DEVPKEY_Device_Class, DEVPKEY_Device_CompatibleIds, DEVPKEY_Device_DeviceDesc,
        DEVPKEY_Device_DriverDesc, DEVPKEY_Device_FriendlyName, DEVPKEY_Device_HardwareIds,
        DEVPKEY_Device_LocationInfo, DEVPKEY_Device_LocationPaths, DEVPKEY_Device_Manufacturer,
        DEVPKEY_Device_Parent, DEVPKEY_Device_Service, DEVPROPKEY, DEVPROPTYPE,
        DEVPROP_TYPE_STRING, DEVPROP_TYPE_STRING_LIST, DEVPROP_TYPE_UINT32,
    };
    use windows_sys::Win32::Devices::Usb::{
        DeviceConnected, UsbFullSpeed, UsbHighSpeed, UsbLowSpeed, UsbSuperSpeed,
        GUID_DEVINTERFACE_USB_HUB, IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX,
        IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX_V2, IOCTL_USB_GET_NODE_INFORMATION,
        USB_NODE_CONNECTION_INFORMATION_EX, USB_NODE_CONNECTION_INFORMATION_EX_V2,
        USB_NODE_INFORMATION,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegQueryValueExW, HKEY, KEY_READ};
    use windows_sys::Win32::System::IO::DeviceIoControl;

    use super::{HubPortFact, PnpItem};

    pub(crate) fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn from_wide(buffer: &[u16]) -> String {
        let end = buffer
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..end])
    }

    fn multi_sz(buffer: &[u16]) -> Vec<String> {
        buffer
            .split(|unit| *unit == 0)
            .filter(|part| !part.is_empty())
            .map(String::from_utf16_lossy)
            .collect()
    }

    /// An open device information set, destroyed on drop.
    pub(crate) struct DevInfoSet(pub(crate) HDEVINFO);

    impl Drop for DevInfoSet {
        fn drop(&mut self) {
            // SAFETY: the handle came from SetupDiGetClassDevsW and is destroyed once.
            unsafe { SetupDiDestroyDeviceInfoList(self.0) };
        }
    }

    impl DevInfoSet {
        pub(crate) fn open(
            class: Option<&GUID>,
            enumerator: Option<&str>,
            flags: u32,
        ) -> Result<Self, String> {
            let enumerator = enumerator.map(wide);
            // SAFETY: pointers are either null or point at live, NUL-terminated buffers.
            let handle = unsafe {
                SetupDiGetClassDevsW(
                    class.map_or(std::ptr::null(), |guid| guid as *const GUID),
                    enumerator
                        .as_ref()
                        .map_or(std::ptr::null(), |text| text.as_ptr()),
                    0,
                    flags,
                )
            };
            if handle == INVALID_HANDLE_VALUE as HDEVINFO {
                // SAFETY: trivially safe Win32 call.
                return Err(format!("SetupDiGetClassDevsW 失败（错误 {}）", unsafe {
                    GetLastError()
                }));
            }
            Ok(Self(handle))
        }

        pub(crate) fn devices(&self) -> Vec<SP_DEVINFO_DATA> {
            let mut out = Vec::new();
            let mut index = 0;
            loop {
                // SAFETY: SP_DEVINFO_DATA is plain data; cbSize is set as the API requires.
                let mut data: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
                data.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
                // SAFETY: `data` is a valid, correctly sized out-parameter.
                if unsafe { SetupDiEnumDeviceInfo(self.0, index, &mut data) } == 0 {
                    break;
                }
                out.push(data);
                index += 1;
            }
            out
        }

        pub(crate) fn instance_id(&self, data: &SP_DEVINFO_DATA) -> String {
            let mut buffer = vec![0u16; 512];
            let mut required = 0u32;
            // SAFETY: buffer length is passed in UTF-16 units as documented.
            let ok = unsafe {
                SetupDiGetDeviceInstanceIdW(
                    self.0,
                    data,
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    &mut required,
                )
            };
            if ok == 0 {
                return String::new();
            }
            from_wide(&buffer)
        }

        fn property_raw(
            &self,
            data: &SP_DEVINFO_DATA,
            key: &DEVPROPKEY,
        ) -> Option<(DEVPROPTYPE, Vec<u8>)> {
            let mut kind: DEVPROPTYPE = 0;
            let mut required = 0u32;
            // SAFETY: first call sizes the buffer; a null buffer with size 0 is allowed.
            unsafe {
                SetupDiGetDevicePropertyW(
                    self.0,
                    data,
                    key,
                    &mut kind,
                    std::ptr::null_mut(),
                    0,
                    &mut required,
                    0,
                )
            };
            if required == 0 {
                return None;
            }
            let mut buffer = vec![0u8; required as usize];
            // SAFETY: buffer is `required` bytes long.
            let ok = unsafe {
                SetupDiGetDevicePropertyW(
                    self.0,
                    data,
                    key,
                    &mut kind,
                    buffer.as_mut_ptr(),
                    required,
                    &mut required,
                    0,
                )
            };
            (ok != 0).then_some((kind, buffer))
        }

        /// A property as the PowerShell query stringified it.
        pub(crate) fn property(&self, data: &SP_DEVINFO_DATA, key: &DEVPROPKEY) -> Option<Value> {
            let (kind, bytes) = self.property_raw(data, key)?;
            let units: Vec<u16> = (0..bytes.len() / 2)
                .map(|index| u16::from_le_bytes([bytes[2 * index], bytes[2 * index + 1]]))
                .collect();
            match kind {
                DEVPROP_TYPE_STRING => Some(json!(from_wide(&units))),
                DEVPROP_TYPE_STRING_LIST => Some(json!(multi_sz(&units).join(" "))),
                DEVPROP_TYPE_UINT32 if bytes.len() >= 4 => Some(json!(u32::from_le_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3]
                ])
                .to_string())),
                _ => None,
            }
        }

        /// A `SPDRP_*` registry property (string or first string of a multi-string).
        pub(crate) fn registry_property(
            &self,
            data: &SP_DEVINFO_DATA,
            property: u32,
        ) -> Option<String> {
            let mut buffer = vec![0u16; 1024];
            let mut kind = 0u32;
            let mut required = 0u32;
            // SAFETY: buffer size is passed in bytes as documented.
            let ok = unsafe {
                SetupDiGetDeviceRegistryPropertyW(
                    self.0,
                    data,
                    property,
                    &mut kind,
                    buffer.as_mut_ptr() as *mut u8,
                    (buffer.len() * 2) as u32,
                    &mut required,
                )
            };
            (ok != 0).then(|| from_wide(&buffer))
        }

        /// The `PortName` value of the device's hardware registry key.
        pub(crate) fn port_name(&self, data: &SP_DEVINFO_DATA) -> String {
            // SAFETY: valid set/data; the key is closed below.
            let key: HKEY = unsafe {
                SetupDiOpenDevRegKey(self.0, data, DICS_FLAG_GLOBAL, 0, DIREG_DEV, KEY_READ)
            };
            if key == INVALID_HANDLE_VALUE as HKEY || key == 0 as HKEY {
                return String::new();
            }
            let name = wide("PortName");
            let mut buffer = vec![0u16; 256];
            let mut size = (buffer.len() * 2) as u32;
            // SAFETY: buffer size passed in bytes; key is valid until RegCloseKey.
            let status = unsafe {
                RegQueryValueExW(
                    key,
                    name.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    buffer.as_mut_ptr() as *mut u8,
                    &mut size,
                )
            };
            // SAFETY: key came from SetupDiOpenDevRegKey.
            unsafe { RegCloseKey(key) };
            if status != 0 {
                return String::new();
            }
            from_wide(&buffer)
        }
    }

    /// `Get-PnpDevice`'s `Status`: OK, Error or Unknown.
    fn status(dev_inst: u32) -> &'static str {
        let mut flags = 0u32;
        let mut problem = 0u32;
        // SAFETY: out-parameters are valid u32s.
        let result = unsafe { CM_Get_DevNode_Status(&mut flags, &mut problem, dev_inst, 0) };
        if result != CR_SUCCESS {
            "Unknown"
        } else if flags & DN_HAS_PROBLEM != 0 || problem != 0 {
            "Error"
        } else {
            "OK"
        }
    }

    /// The device instance id of a devnode's parent, if it has one.
    pub(crate) fn parent_of(dev_inst: u32) -> Option<(u32, String)> {
        let mut parent = 0u32;
        // SAFETY: out-parameter is a valid u32.
        if unsafe { CM_Get_Parent(&mut parent, dev_inst, 0) } != CR_SUCCESS {
            return None;
        }
        let mut buffer = vec![0u16; 512];
        // SAFETY: buffer length in UTF-16 units.
        if unsafe { CM_Get_Device_IDW(parent, buffer.as_mut_ptr(), buffer.len() as u32, 0) }
            != CR_SUCCESS
        {
            return None;
        }
        Some((parent, from_wide(&buffer)))
    }

    pub(crate) fn class_guids(name: &str) -> Vec<GUID> {
        let wide_name = wide(name);
        let mut guids = vec![
            GUID {
                data1: 0,
                data2: 0,
                data3: 0,
                data4: [0; 8]
            };
            8
        ];
        let mut required = 0u32;
        // SAFETY: the list has room for `guids.len()` GUIDs.
        let ok = unsafe {
            SetupDiClassGuidsFromNameW(
                wide_name.as_ptr(),
                guids.as_mut_ptr(),
                guids.len() as u32,
                &mut required,
            )
        };
        if ok == 0 {
            return Vec::new();
        }
        guids.truncate((required as usize).min(8));
        guids
    }

    struct HubHandle(HANDLE);

    impl Drop for HubHandle {
        fn drop(&mut self) {
            // SAFETY: the handle came from CreateFileW and is closed exactly once.
            unsafe { CloseHandle(self.0) };
        }
    }

    fn open_hub(instance_id: &str) -> Option<HubHandle> {
        let instance = wide(instance_id);
        let mut length = 0u32;
        // SAFETY: the GUID and NUL-terminated instance id are valid for the call.
        let result = unsafe {
            CM_Get_Device_Interface_List_SizeW(
                &mut length,
                &GUID_DEVINTERFACE_USB_HUB,
                instance.as_ptr(),
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if result != CR_SUCCESS || length == 0 {
            return None;
        }
        let mut interfaces = vec![0u16; length as usize];
        // SAFETY: the output buffer has `length` UTF-16 units as requested.
        let result = unsafe {
            CM_Get_Device_Interface_ListW(
                &GUID_DEVINTERFACE_USB_HUB,
                instance.as_ptr(),
                interfaces.as_mut_ptr(),
                length,
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if result != CR_SUCCESS || interfaces.first().copied().unwrap_or(0) == 0 {
            return None;
        }
        // SAFETY: the interface path points at the first NUL-terminated entry.
        let handle = unsafe {
            CreateFileW(
                interfaces.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                0,
            )
        };
        (handle != INVALID_HANDLE_VALUE && handle != 0).then_some(HubHandle(handle))
    }

    fn hub_port_count(hub: &HubHandle) -> Option<u32> {
        // SAFETY: USB_NODE_INFORMATION is plain data and is fully overwritten by
        // the IOCTL on success. The returned count is copied before the union is
        // accessed again.
        let mut info: USB_NODE_INFORMATION = unsafe { std::mem::zeroed() };
        let mut returned = 0u32;
        // SAFETY: input and output both point at a valid USB_NODE_INFORMATION.
        let ok = unsafe {
            DeviceIoControl(
                hub.0,
                IOCTL_USB_GET_NODE_INFORMATION,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of_val(&info) as u32,
                &mut info as *mut _ as *mut std::ffi::c_void,
                std::mem::size_of_val(&info) as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        // SAFETY: a successful GET_NODE_INFORMATION populated the HubInformation arm.
        let hub_info = unsafe { info.u.HubInformation };
        Some(hub_info.HubDescriptor.bNumberOfPorts as u32)
    }

    fn speed_mbps(speed: u8) -> String {
        let value = speed as i32;
        if value == UsbLowSpeed {
            "1.5"
        } else if value == UsbFullSpeed {
            "12"
        } else if value == UsbHighSpeed {
            "480"
        } else if value == UsbSuperSpeed {
            "5000"
        } else {
            ""
        }
        .to_string()
    }

    fn hub_default_speed(item: &PnpItem) -> String {
        let text = format!(
            "{} {} {}",
            super::text(item, "friendly"),
            super::text(item, "bus_reported"),
            super::text(item, "compatible_ids")
        )
        .to_lowercase();
        if text.contains("usb30") || text.contains("usb 3") || text.contains("usb3.") {
            "5000"
        } else {
            "480"
        }
        .to_string()
    }

    fn port_connection(hub: &HubHandle, number: u32, fallback_speed: &str) -> (bool, String) {
        // SAFETY: the IOCTL fills the structure for the requested port index.
        let mut info: USB_NODE_CONNECTION_INFORMATION_EX = unsafe { std::mem::zeroed() };
        info.ConnectionIndex = number;
        let mut returned = 0u32;
        // SAFETY: input and output both point at a valid connection structure.
        let ok = unsafe {
            DeviceIoControl(
                hub.0,
                IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of_val(&info) as u32,
                &mut info as *mut _ as *mut std::ffi::c_void,
                std::mem::size_of_val(&info) as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        // Copy packed fields out before deriving a value from them. An empty
        // root-hub port can make the EX query fail; V2 below may still report
        // which protocol families the port supports.
        let connected = ok != 0 && info.ConnectionStatus == DeviceConnected;
        let speed = if ok != 0 {
            speed_mbps(info.Speed)
        } else {
            String::new()
        };

        // V2 distinguishes SuperSpeed links and also exposes protocol support for
        // an empty port, which is what lets untouched root-hub ports keep their
        // SS/HS prefix in the tree.
        const USB110: u32 = 0x01;
        const USB200: u32 = 0x02;
        const USB300: u32 = 0x04;
        const OPERATING_SS_OR_HIGHER: u32 = 0x01;
        const OPERATING_SS_PLUS: u32 = 0x04;
        // SAFETY: the IOCTL fills the V2 structure on success.
        let mut v2: USB_NODE_CONNECTION_INFORMATION_EX_V2 = unsafe { std::mem::zeroed() };
        v2.ConnectionIndex = number;
        v2.Length = std::mem::size_of_val(&v2) as u32;
        v2.SupportedUsbProtocols.ul = USB110 | USB200 | USB300;
        let mut returned = 0u32;
        // SAFETY: input and output both point at a valid V2 structure.
        let ok = unsafe {
            DeviceIoControl(
                hub.0,
                IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX_V2,
                &v2 as *const _ as *const std::ffi::c_void,
                std::mem::size_of_val(&v2) as u32,
                &mut v2 as *mut _ as *mut std::ffi::c_void,
                std::mem::size_of_val(&v2) as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok != 0 {
            // SAFETY: both fields are plain u32 members of a populated packed struct/union.
            let protocols = unsafe { v2.SupportedUsbProtocols.ul };
            let flags = unsafe { v2.Flags.ul };
            if flags & OPERATING_SS_PLUS != 0 {
                return (connected, "10000".to_string());
            }
            if flags & OPERATING_SS_OR_HIGHER != 0 || speed == "5000" {
                return (connected, "5000".to_string());
            }
            if connected && !speed.is_empty() {
                return (connected, speed);
            }
            if protocols & USB300 != 0 {
                return (connected, "5000".to_string());
            }
            if protocols & USB200 != 0 {
                return (connected, "480".to_string());
            }
            if protocols & USB110 != 0 {
                return (connected, "12".to_string());
            }
        }
        (
            connected,
            if speed.is_empty() {
                fallback_speed.to_string()
            } else {
                speed
            },
        )
    }

    pub(crate) fn hub_port_facts(items: &[PnpItem]) -> Vec<HubPortFact> {
        let mut facts = Vec::new();
        for item in items {
            if !super::is_hub(item) {
                continue;
            }
            let hub_id = super::instance_id(item);
            let Some(handle) = open_hub(&hub_id) else {
                continue;
            };
            let Some(count) = hub_port_count(&handle) else {
                continue;
            };
            let fallback = hub_default_speed(item);
            for number in 1..=count {
                let (connected, speed) = port_connection(&handle, number, &fallback);
                facts.push(HubPortFact {
                    hub_id: hub_id.clone(),
                    number: number as i64,
                    connected,
                    speed,
                });
            }
        }
        facts
    }

    /// One record per present device under `enumerator`, keyed like the PowerShell
    /// query (plus `class` and `name`, which the module-name lookup reads).
    pub fn enumerate(enumerator: &str) -> Result<Vec<PnpItem>, String> {
        let set = DevInfoSet::open(None, Some(enumerator), DIGCF_ALLCLASSES | DIGCF_PRESENT)?;
        let mut items = Vec::new();
        for data in set.devices() {
            let instance = set.instance_id(&data);
            if instance.is_empty() {
                continue;
            }
            let mut item = PnpItem::new();
            item.insert("instance_id".into(), json!(instance));
            item.insert("status".into(), json!(status(data.DevInst)));
            let props: [(&str, &DEVPROPKEY); 13] = [
                ("service", &DEVPKEY_Device_Service),
                ("friendly", &DEVPKEY_Device_FriendlyName),
                ("bus_reported", &DEVPKEY_Device_BusReportedDeviceDesc),
                ("device_desc", &DEVPKEY_Device_DeviceDesc),
                ("manufacturer", &DEVPKEY_Device_Manufacturer),
                ("driver_desc", &DEVPKEY_Device_DriverDesc),
                ("location", &DEVPKEY_Device_LocationInfo),
                ("location_paths", &DEVPKEY_Device_LocationPaths),
                ("address", &DEVPKEY_Device_Address),
                ("bus_number", &DEVPKEY_Device_BusNumber),
                ("parent", &DEVPKEY_Device_Parent),
                ("hardware_ids", &DEVPKEY_Device_HardwareIds),
                ("compatible_ids", &DEVPKEY_Device_CompatibleIds),
            ];
            for (name, key) in props {
                if let Some(value) = set.property(&data, key) {
                    item.insert(name.into(), value);
                }
            }
            if let Some(value) = set.property(&data, &DEVPKEY_Device_Class) {
                item.insert("class".into(), value);
            }
            let port = set.port_name(&data);
            if !port.is_empty() {
                item.insert("port_name".into(), json!(port));
            }
            items.push(item);
        }
        items.extend(host_controllers(&items));
        Ok(items)
    }

    /// The controllers the root hubs hang off. They live under `PCI` (or `ACPI`),
    /// not the `USB` enumerator, so they are opened one by one by instance id.
    fn host_controllers(items: &[PnpItem]) -> Vec<PnpItem> {
        let known: std::collections::HashSet<String> = items
            .iter()
            .map(|item| super::instance_id(item).to_uppercase())
            .collect();
        let mut wanted: Vec<String> = Vec::new();
        for item in items {
            let parent = super::text(item, "parent");
            if !parent.is_empty()
                && !known.contains(&parent.to_uppercase())
                && !wanted.iter().any(|seen| seen.eq_ignore_ascii_case(&parent))
                && super::instance_id(item)
                    .to_uppercase()
                    .starts_with(super::ROOT_HUB_PREFIX)
            {
                wanted.push(parent);
            }
        }
        if wanted.is_empty() {
            return Vec::new();
        }
        // SAFETY: a null class GUID and null window are allowed.
        let handle = unsafe { SetupDiCreateDeviceInfoList(std::ptr::null(), 0) };
        if handle == INVALID_HANDLE_VALUE as HDEVINFO {
            return Vec::new();
        }
        let set = DevInfoSet(handle);
        let mut out = Vec::new();
        for instance in wanted {
            let id = wide(&instance);
            // SAFETY: SP_DEVINFO_DATA is plain data; cbSize is set as the API requires.
            let mut data: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
            data.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
            // SAFETY: `id` is NUL-terminated and `data` a valid out-parameter.
            if unsafe { SetupDiOpenDeviceInfoW(set.0, id.as_ptr(), 0, 0, &mut data) } == 0 {
                continue;
            }
            let mut item = PnpItem::new();
            item.insert("instance_id".into(), json!(instance));
            item.insert("host_controller".into(), json!(true));
            item.insert("status".into(), json!(status(data.DevInst)));
            let props: [(&str, &DEVPROPKEY); 4] = [
                ("service", &DEVPKEY_Device_Service),
                ("friendly", &DEVPKEY_Device_FriendlyName),
                ("device_desc", &DEVPKEY_Device_DeviceDesc),
                ("manufacturer", &DEVPKEY_Device_Manufacturer),
            ];
            for (name, key) in props {
                if let Some(value) = set.property(&data, key) {
                    item.insert(name.into(), value);
                }
            }
            out.push(item);
        }
        out
    }
}
