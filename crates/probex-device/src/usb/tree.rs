//! The public surface of the USB device tree (port of `src/usb/tree.py`).
//!
//! * [`collect_usb_tree`] builds the whole tree with the platform backend.
//! * [`port_usb_info`] maps **one** serial device back to the node that owns it,
//!   against an already-built tree.
//! * [`usb_device_summaries`] / [`devices_without_serial`] are the per-device view.
//!
//! On Linux `/sys/class/tty/<tty>/device` resolves either to the interface directory
//! itself (CDC-ACM) or to a `ttyUSB1` child of it (USB-serial); both are handled, and
//! a platform port (`ttyS0`) correctly has no USB node. On Windows the port name is
//! carried on the PnP node, and the most specific match wins.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{json, Map, Value};

use super::backends::linux_sysfs::{self, file_name, realpath, INTERFACE_NAME};
use super::backends::windows_pnp;
use super::model::{self as m, UsbNode, UsbTree};
use super::pyutil::py_strip;

pub const PLATFORM_LINUX: &str = "linux";
pub const PLATFORM_WINDOWS: &str = "windows";

/// `platform.system().lower()` for this build.
pub fn current_platform() -> &'static str {
    if cfg!(windows) {
        PLATFORM_WINDOWS
    } else if cfg!(target_os = "linux") {
        PLATFORM_LINUX
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    }
}

/// Build the USB tree for this machine. `sysfs_root` only affects the Linux backend.
pub fn collect_usb_tree(include_descriptors: bool, sysfs_root: Option<&Path>) -> UsbTree {
    collect_usb_tree_for(current_platform(), include_descriptors, sysfs_root)
}

/// Platform dispatch with the platform named explicitly (testable). An unimplemented
/// platform returns an empty tree that says so.
pub fn collect_usb_tree_for(
    system: &str,
    include_descriptors: bool,
    sysfs_root: Option<&Path>,
) -> UsbTree {
    match system {
        PLATFORM_WINDOWS => windows_pnp::collect_tree(include_descriptors),
        PLATFORM_LINUX => {
            linux_sysfs::collect_tree(sysfs_root.unwrap_or(Path::new("/sys")), include_descriptors)
        }
        other => {
            let mut tree = UsbTree::new(other, "");
            tree.detail_level = m::DETAIL_TOPOLOGY.to_string();
            tree.detail_note = format!(
                "当前平台（{other}）还没有 USB 设备树后端：目前实现了 Linux（sysfs）与 Windows（PnP）。此处只能给出空树。"
            );
            tree
        }
    }
}

/// Where `device` (`ttyUSB1`, `/dev/ttyUSB1`, `ttyACM0`, `COM5`) sits, as the flat
/// payload merged into a port listing. `None` means "not on the USB bus".
pub fn port_usb_info(
    device: &str,
    tree: &UsbTree,
    sysfs_root: &Path,
) -> Option<Map<String, Value>> {
    let trimmed = py_strip(device);
    let name = trimmed
        .rsplit(['/', std::path::MAIN_SEPARATOR])
        .next()
        .unwrap_or("");
    if name.is_empty() {
        return None;
    }
    let node = if tree.platform == PLATFORM_WINDOWS {
        windows_pnp::find_node(&tree.hosts, name)
    } else {
        let node_id = linux_interface_id(name, sysfs_root);
        if node_id.is_empty() {
            None
        } else {
            tree.find(&node_id)
        }
    }?;
    Some(describe(tree, name, node))
}

/// The interface node id owning a tty, from the symlink in `/sys/class/tty`.
fn linux_interface_id(device: &str, sysfs_root: &Path) -> String {
    let link = sysfs_root
        .join("class")
        .join("tty")
        .join(device)
        .join("device");
    let real = realpath(&link);
    for candidate in [Some(real.as_path()), real.parent()].into_iter().flatten() {
        let name = file_name(candidate);
        if INTERFACE_NAME.is_match(&name) {
            return name;
        }
    }
    String::new()
}

fn insert_if(payload: &mut Map<String, Value>, key: &str, value: Value) {
    let empty = match &value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => false,
    };
    if !empty {
        payload.insert(key.into(), value);
    }
}

fn describe(tree: &UsbTree, device: &str, node: &UsbNode) -> Map<String, Value> {
    let device_node = device_node(tree, node).unwrap_or(node);
    let mut payload = Map::new();
    insert_if(&mut payload, "node_id", json!(node.id));
    insert_if(&mut payload, "kind", json!(node.kind));
    insert_if(&mut payload, "label", json!(node.label));
    insert_if(&mut payload, "usb_path", json!(device_node.usb_path));
    insert_if(&mut payload, "bus", json!(device_node.bus));
    insert_if(&mut payload, "address", json!(device_node.address));
    insert_if(&mut payload, "port_number", json!(device_node.port_number));
    insert_if(
        &mut payload,
        "interface_number",
        json!(node.interface_number),
    );
    insert_if(&mut payload, "vid", json!(device_node.vid));
    insert_if(&mut payload, "pid", json!(device_node.pid));
    insert_if(&mut payload, "vid_pid", json!(device_node.vid_pid()));
    insert_if(
        &mut payload,
        "manufacturer",
        json!(device_node.manufacturer),
    );
    insert_if(&mut payload, "product", json!(device_node.product));
    insert_if(&mut payload, "serial", json!(device_node.serial));
    insert_if(&mut payload, "driver", json!(node.driver));
    insert_if(&mut payload, "detail_level", json!(tree.detail_level));
    if !std::ptr::eq(device_node, node) {
        insert_if(&mut payload, "device_node_id", json!(device_node.id));
    }
    if let Some(role) = node.roles.first() {
        insert_if(&mut payload, "role", json!(role.kind));
        insert_if(&mut payload, "role_label", json!(role.label));
        insert_if(&mut payload, "role_confidence", json!(role.confidence));
        insert_if(&mut payload, "role_basis", json!(role.basis));
    }
    insert_if(
        &mut payload,
        "sibling_ports",
        Value::Array(sibling_ports(tree, node, device)),
    );
    payload
}

/// The other serial ports on the same device, each with what is known about it.
fn sibling_ports(tree: &UsbTree, node: &UsbNode, device: &str) -> Vec<Value> {
    let Some(device_node) = device_node(tree, node) else {
        return Vec::new();
    };
    let mut siblings = Vec::new();
    for child in &device_node.children {
        for other in &child.tty {
            if other.to_uppercase() == device.to_uppercase() {
                continue;
            }
            let mut entry = Map::new();
            entry.insert("device".into(), json!(other));
            if let Some(number) = child.interface_number {
                entry.insert("interface_number".into(), json!(number.to_string()));
            }
            if let Some(role) = child.roles.first() {
                entry.insert("role".into(), json!(role.kind));
                entry.insert("role_label".into(), json!(role.label));
                entry.insert("role_confidence".into(), json!(role.confidence));
            }
            siblings.push(Value::Object(entry));
        }
    }
    siblings
}

/// The device an interface belongs to, or the node itself when it is one.
fn device_node<'a>(tree: &'a UsbTree, node: &'a UsbNode) -> Option<&'a UsbNode> {
    if node.kind == m::DEVICE {
        return Some(node);
    }
    tree.walk()
        .into_iter()
        .find(|candidate| candidate.children.iter().any(|child| child.id == node.id))
}

/// The CLI's indented text tree, including the note about what is missing.
pub fn format_tree_text(tree: &UsbTree, show_empty_ports: bool) -> String {
    tree.format_text(show_empty_ports)
}

/// Interface classes that are never a module's way in: audio, HID, printer, mass
/// storage, hub, smart card, video.
const NON_MODULE_CLASSES: [i64; 7] = [0x01, 0x03, 0x07, 0x08, 0x09, 0x0B, 0x0E];

/// Kernel drivers that turn an interface into a network device rather than a tty.
const NETWORK_DRIVERS: [&str; 14] = [
    "cdc_ncm",
    "cdc_mbim",
    "cdc_ether",
    "rndis_host",
    "qmi_wwan",
    "cdc_eem",
    "usbnet",
    "ipheth",
    "r8152",
    "ax88179_178a",
    "netusb",
    "rndis",
    "wdi_ncm",
    "usbncm",
];

pub const STATUS_SERIAL: &str = "serial";
pub const STATUS_NO_SERIAL: &str = "no-serial";
pub const STATUS_OTHER: &str = "other";

/// One entry per physical USB device (hubs excluded), in bus order.
pub fn usb_device_summaries(tree: &UsbTree) -> Vec<Value> {
    fn walk(
        tree: &UsbTree,
        node: &UsbNode,
        parent: Option<&UsbNode>,
        trail: &[String],
        out: &mut Vec<Value>,
    ) {
        if node.kind == m::DEVICE {
            out.push(summarise_device(tree, node, trail));
        }
        let label = trail_label(node, parent);
        let mut next = trail.to_vec();
        if !label.is_empty() {
            next.push(label);
        }
        for child in &node.children {
            walk(tree, child, Some(node), &next, out);
        }
    }
    let mut summaries = Vec::new();
    for host in &tree.hosts {
        walk(tree, host, None, &[], &mut summaries);
    }
    summaries
}

fn trail_label(node: &UsbNode, parent: Option<&UsbNode>) -> String {
    if node.kind == m::HOST {
        return node.label.clone();
    }
    if node.kind == m::HUB && !matches!(parent, Some(parent) if parent.kind == m::HOST) {
        return if node.product.is_empty() {
            node.label.clone()
        } else {
            node.product.clone()
        };
    }
    if node.kind == m::PORT {
        return node
            .port_number
            .map(|number| format!("端口 {number}"))
            .unwrap_or_else(|| node.label.clone());
    }
    String::new()
}

/// Insert unless `""`/`None` (empty lists are kept, as the reference does).
fn insert_present(payload: &mut Map<String, Value>, key: &str, value: Value) {
    match &value {
        Value::Null => {}
        Value::String(text) if text.is_empty() => {}
        _ => {
            payload.insert(key.into(), value);
        }
    }
}

fn summarise_device(tree: &UsbTree, node: &UsbNode, trail: &[String]) -> Value {
    let interfaces: Vec<&UsbNode> = node
        .children
        .iter()
        .filter(|child| child.kind == m::INTERFACE)
        .collect();
    let mut net: Vec<String> = Vec::new();
    for iface in &interfaces {
        for name in &iface.net {
            if !net.contains(name) {
                net.push(name.clone());
            }
        }
    }
    let (status, hint) = device_status(tree, node, &interfaces, &net);
    let mut entry = Map::new();
    insert_present(&mut entry, "id", json!(node.id));
    insert_present(
        &mut entry,
        "label",
        json!(if node.product.is_empty() {
            &node.label
        } else {
            &node.product
        }),
    );
    insert_present(&mut entry, "usb_path", json!(node.usb_path));
    insert_present(&mut entry, "bus", json!(node.bus));
    insert_present(&mut entry, "address", json!(node.address));
    insert_present(&mut entry, "port_number", json!(node.port_number));
    insert_present(&mut entry, "speed", json!(node.speed));
    insert_present(&mut entry, "vid_pid", json!(node.vid_pid()));
    insert_present(&mut entry, "manufacturer", json!(node.manufacturer));
    insert_present(&mut entry, "product", json!(node.product));
    insert_present(&mut entry, "serial", json!(node.serial));
    insert_present(&mut entry, "location", json!(trail.join(" › ")));
    insert_present(&mut entry, "tty", json!(node.tty));
    insert_present(&mut entry, "net", json!(net));
    insert_present(&mut entry, "status", json!(status));
    insert_present(&mut entry, "hint", json!(hint));
    insert_present(
        &mut entry,
        "interfaces",
        Value::Array(
            interfaces
                .iter()
                .map(|iface| summarise_interface(iface))
                .collect(),
        ),
    );
    Value::Object(entry)
}

fn summarise_interface(iface: &UsbNode) -> Value {
    let mut entry = Map::new();
    insert_present(&mut entry, "id", json!(iface.id));
    insert_present(&mut entry, "number", json!(iface.interface_number));
    insert_present(&mut entry, "name", json!(iface.product));
    insert_present(&mut entry, "class_triple", json!(iface.class_triple));
    insert_present(&mut entry, "driver", json!(iface.driver));
    insert_present(&mut entry, "tty", json!(iface.tty));
    insert_present(&mut entry, "net", json!(iface.net));
    if let Some(role) = iface.roles.first() {
        insert_present(&mut entry, "role", json!(role.kind));
        insert_present(&mut entry, "role_label", json!(role.label));
        insert_present(&mut entry, "role_confidence", json!(role.confidence));
    }
    Value::Object(entry)
}

fn class_code(triple: &str) -> Option<i64> {
    let head = triple.split('/').next().unwrap_or("");
    super::pyutil::py_int(head, 16)
}

fn device_status(
    tree: &UsbTree,
    node: &UsbNode,
    interfaces: &[&UsbNode],
    net: &[String],
) -> (&'static str, String) {
    if !node.tty.is_empty() {
        return (STATUS_SERIAL, String::new());
    }

    let mut classes: BTreeSet<i64> = interfaces
        .iter()
        .filter_map(|iface| class_code(&iface.class_triple))
        .collect();
    if classes.is_empty() {
        if let Some(own) = class_code(&node.class_triple) {
            classes.insert(own);
        }
    }
    if !classes.is_empty() && classes.iter().all(|code| NON_MODULE_CLASSES.contains(code)) {
        return (STATUS_OTHER, String::new());
    }

    let unbound: Vec<&&UsbNode> = interfaces
        .iter()
        .filter(|iface| iface.driver.is_empty())
        .collect();
    let networked: Vec<&&UsbNode> = interfaces
        .iter()
        .filter(|iface| {
            !iface.net.is_empty() || NETWORK_DRIVERS.contains(&iface.driver.to_lowercase().as_str())
        })
        .collect();
    if !unbound.is_empty() {
        let numbers = unbound
            .iter()
            .filter_map(|iface| iface.interface_number)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let lead = if numbers.is_empty() {
            "有接口未绑定驱动".to_string()
        } else {
            format!("{} 个接口（If {numbers}）未绑定驱动", unbound.len())
        };
        if tree.platform == PLATFORM_WINDOWS {
            return (
                STATUS_NO_SERIAL,
                format!("{lead}，系统没有为它创建 COM 口。请安装模块厂商的 USB 串口驱动。"),
            );
        }
        let vid_pid = node.vid_pid();
        let vid_pid = if vid_pid.is_empty() {
            "<vid> <pid>".to_string()
        } else {
            vid_pid.replace(':', " ")
        };
        return (
            STATUS_NO_SERIAL,
            format!(
                "{lead}，内核没有为它创建 tty。通常是 option 驱动尚未收录该 PID，可临时执行：sudo modprobe option && echo {vid_pid} | sudo tee /sys/bus/usb-serial/drivers/option1/new_id"
            ),
        );
    }
    if !networked.is_empty() && networked.len() == interfaces.len() {
        let drivers: BTreeSet<&str> = networked
            .iter()
            .map(|iface| iface.driver.as_str())
            .filter(|driver| !driver.is_empty())
            .collect();
        let what = if drivers.is_empty() {
            "网卡".to_string()
        } else {
            drivers.into_iter().collect::<Vec<_>>().join("/")
        };
        let netdev = if net.is_empty() {
            String::new()
        } else {
            format!("（网卡 {}）", net.join(", "))
        };
        return (
            STATUS_NO_SERIAL,
            format!(
                "当前 USB 组合只暴露网络接口 {what}{netdev}，没有任何串口（AT/DIAG/NMEA/Modem 等）。需要把模块切换到包含串口的 USB 模式/组合，重新枚举后才会出现串口。"
            ),
        );
    }
    (STATUS_NO_SERIAL, "该设备当前没有暴露串口接口。".to_string())
}

/// The modules that are on the bus but offer no serial port, with the reason.
pub fn devices_without_serial(tree: &UsbTree) -> Vec<Value> {
    usb_device_summaries(tree)
        .into_iter()
        .filter(|entry| entry.get("status") == Some(&json!(STATUS_NO_SERIAL)))
        .collect()
}
