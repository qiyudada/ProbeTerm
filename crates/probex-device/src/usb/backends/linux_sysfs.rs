//! Enumerate the USB tree by reading sysfs (port of `backends/linux_sysfs.py`).
//!
//! `/sys/bus/usb/devices` already holds the whole picture, so this backend reads
//! rather than probes: no ioctl, no root, no `lsusb`. Two traps it is written around:
//! sysfs mixes number bases (descriptor-derived attributes print as hex, kernel
//! counters as decimal), and an empty port has no `device` entry at all, so the
//! symlink is checked rather than resolved. Every read is guarded: a failure costs a
//! field and a warning, never the walk.
//!
//! The sysfs root is injectable so tests can build a fake tree.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use once_cell::sync::Lazy;
use regex::Regex;

use crate::usb::compositions::{lookup_composition, CompositionTable, ModuleComposition};
use crate::usb::descriptors::{self as d, UsbDescriptor};
use crate::usb::model::{self as m, UsbNode, UsbTree};
use crate::usb::pyutil::{py_int, py_strip, strerror};
use crate::usb::roles::{classify_interface, InterfaceFacts};

pub const PLATFORM: &str = "linux";
pub const SOURCE: &str = "sysfs";

static ROOT_HUB_NAME: Lazy<Regex> = Lazy::new(|| Regex::new(r"^usb\d+$").expect("regex"));
/// `3-4:1.0` -- an interface directory. Child devices never contain a colon.
pub(crate) static INTERFACE_NAME: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^.+:\d+\.\d+$").expect("regex"));
/// `3-4-port2` -- a port belonging to hub `3-4`.
static PORT_NAME: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(?P<hub>.+)-port(?P<number>\d+)$").expect("regex"));
static DIGIT_RUNS: Lazy<Regex> = Lazy::new(|| Regex::new(r"\d+").expect("regex"));

pub fn devices_dir(sysfs_root: &Path) -> PathBuf {
    sysfs_root.join("bus").join("usb").join("devices")
}

/// Build the USB tree under `sysfs_root` (normally `/sys`).
pub fn collect_tree(sysfs_root: &Path, include_descriptors: bool) -> UsbTree {
    collect_tree_with(sysfs_root, include_descriptors, None)
}

/// As [`collect_tree`], with an explicit composition table (tests); `None` loads the
/// workspace table on demand, once per `VID:PID`.
pub fn collect_tree_with(
    sysfs_root: &Path,
    include_descriptors: bool,
    compositions: Option<&CompositionTable>,
) -> UsbTree {
    let devices_dir = devices_dir(sysfs_root);
    let mut tree = UsbTree::new(PLATFORM, SOURCE);

    if !devices_dir.is_dir() {
        tree.detail_level = m::DETAIL_TOPOLOGY.to_string();
        tree.detail_note = format!(
            "未找到 {}，本机没有可读的 sysfs USB 总线信息，只能给出空树。",
            devices_dir.display()
        );
        return tree;
    }

    let mut walker = Walker {
        devices_dir: devices_dir.clone(),
        include_descriptors,
        tree: &mut tree,
        compositions: HashMap::new(),
        table: compositions,
    };
    let mut hosts = Vec::new();
    for entry in sorted_entries(&devices_dir) {
        let name = file_name(&entry);
        if !ROOT_HUB_NAME.is_match(&name) || !entry.is_dir() {
            continue;
        }
        if let Some(host) = walker.build_host(&entry) {
            hosts.push(host);
        }
    }
    tree.hosts = hosts;

    if tree.hosts.is_empty() {
        tree.detail_level = m::DETAIL_TOPOLOGY.to_string();
        tree.detail_note = format!("{} 下没有找到任何根集线器。", devices_dir.display());
    }
    tree
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum KeyPart {
    Text(String),
    Number(u128),
}

/// Ordering key that sorts `usb2` before `usb10`, and `3-4.2` before `3-4.10`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NaturalKey(Vec<KeyPart>);

pub fn natural_key(name: &str) -> NaturalKey {
    let mut parts = Vec::new();
    let mut last = 0;
    for found in DIGIT_RUNS.find_iter(name) {
        parts.push(KeyPart::Text(name[last..found.start()].to_string()));
        parts.push(match found.as_str().parse::<u128>() {
            Ok(number) => KeyPart::Number(number),
            Err(_) => KeyPart::Text(found.as_str().to_string()),
        });
        last = found.end();
    }
    parts.push(KeyPart::Text(name[last..].to_string()));
    NaturalKey(parts)
}

pub(crate) fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(iter) => iter.flatten().map(|entry| entry.path()).collect(),
        Err(_) => Vec::new(),
    };
    entries.sort_by_cached_key(|path| natural_key(&file_name(path)));
    entries
}

// ── reading helpers ──────────────────────────────────────────────────────────

pub(crate) fn read_text(path: &Path) -> String {
    match fs::read(path) {
        Ok(bytes) => py_strip(&String::from_utf8_lossy(&bytes)).to_string(),
        Err(_) => String::new(),
    }
}

/// A descriptor-derived attribute; sysfs prints these zero-padded in hex.
pub(crate) fn read_hex(path: &Path) -> Option<i64> {
    py_int(&read_text(path), 16)
}

/// A kernel counter; sysfs prints these in decimal.
pub(crate) fn read_dec(path: &Path) -> Option<i64> {
    py_int(&read_text(path), 10)
}

/// Basename of a symlink's target, or `""` when there is no symlink.
pub(crate) fn link_name(path: &Path) -> String {
    match fs::read_link(path) {
        Ok(target) => file_name(&target),
        Err(_) => String::new(),
    }
}

/// `os.path.realpath`: resolve what can be resolved, keep the rest as written.
pub(crate) fn realpath(path: &Path) -> PathBuf {
    if let Ok(resolved) = path.canonicalize() {
        return resolved;
    }
    if let Ok(target) = fs::read_link(path) {
        let base = path.parent().map(Path::to_path_buf).unwrap_or_default();
        return lexical_normalize(&realpath(&base).join(target));
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => realpath(parent).join(name),
        _ => lexical_normalize(path),
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn subsystem_of(path: &Path) -> String {
    link_name(&path.join("subsystem"))
}

struct Walker<'a> {
    devices_dir: PathBuf,
    include_descriptors: bool,
    tree: &'a mut UsbTree,
    compositions: HashMap<String, Option<ModuleComposition>>,
    table: Option<&'a CompositionTable>,
}

impl Walker<'_> {
    fn build_host(&mut self, device_dir: &Path) -> Option<UsbNode> {
        let name = file_name(device_dir);
        let Some(bus) = read_dec(&device_dir.join("busnum")) else {
            self.warn(format!("{name}: 读不到 busnum，跳过该根集线器。"));
            return None;
        };
        let hub = self.build_device(device_dir, m::HUB, true, None);

        // Namespaced: the root hub already owns the plain `usb3` id.
        let mut host = UsbNode::new(
            format!("host:{}", hub.id),
            m::HOST,
            format!("主机控制器 {name}"),
        );
        host.usb_path = hub.usb_path.clone();
        host.bus = Some(bus);
        host.speed = hub.speed.clone();
        host.children = vec![hub];

        match pci_ancestor(device_dir) {
            PciAncestor::Found {
                slot,
                vendor,
                device,
                driver,
            } if !slot.is_empty() => {
                let mut described = vec![format!("PCI 位置 {slot}")];
                if !vendor.is_empty() {
                    described.push(format!("厂商 {vendor}"));
                }
                if !device.is_empty() {
                    described.push(format!("设备 {device}"));
                }
                if !driver.is_empty() {
                    described.push(format!("驱动 {driver}"));
                }
                host.notes.push(described.join("，"));
            }
            PciAncestor::Missing => {
                host.notes.push(
                    "未能找到该主机控制器对应的 PCI 设备，主机控制器信息不完整。".to_string(),
                );
            }
            _ => {}
        }
        Some(host)
    }

    fn build_device(
        &mut self,
        device_dir: &Path,
        kind: &str,
        is_root_hub: bool,
        port_number: Option<i64>,
    ) -> UsbNode {
        let name = file_name(device_dir);
        let product = read_text(&device_dir.join("product"));
        let manufacturer = read_text(&device_dir.join("manufacturer"));
        let vid = read_hex(&device_dir.join("idVendor"));
        let pid = read_hex(&device_dir.join("idProduct"));

        let label = if is_root_hub {
            format!("根集线器 {name}")
        } else if !product.is_empty() {
            product.clone()
        } else if !manufacturer.is_empty() {
            manufacturer.clone()
        } else {
            name.clone()
        };

        let mut node = UsbNode::new(name.clone(), kind, label);
        node.usb_path = name.clone();
        node.bus = read_dec(&device_dir.join("busnum"));
        node.address = read_dec(&device_dir.join("devnum"));
        node.port_number = port_number;
        node.speed = read_text(&device_dir.join("speed"));
        node.vid = vid;
        node.pid = pid;
        node.class_triple = device_triple(device_dir);
        node.manufacturer = manufacturer;
        node.product = product;
        node.serial = read_text(&device_dir.join("serial"));

        if let Some(max_child) = read_dec(&device_dir.join("maxchild")).filter(|count| *count != 0)
        {
            node.notes.push(format!(
                "端口数 {max_child} 取自 sysfs maxchild 属性；hub 类描述符（0x29）不在 sysfs 缓存的描述符字节流里。"
            ));
        }

        if let Some(configurations) =
            read_dec(&device_dir.join("bNumConfigurations")).filter(|count| *count > 1)
        {
            let note = format!(
                "设备 {name} 报告 {configurations} 个配置，sysfs 只缓存当前生效配置的描述符，因此描述符部分仅代表该配置。"
            );
            node.notes.push(note.clone());
            if self.tree.configuration_note.is_empty() {
                self.tree.configuration_note = note;
            }
        }

        if self.include_descriptors {
            node.descriptors = self.read_descriptors(device_dir, &name);
        }

        let composition = self.composition(vid, pid);
        for iface_dir in self.interface_dirs(device_dir, &name) {
            if let Some(interface) =
                self.build_interface(&iface_dir, &node, &name, composition.as_ref())
            {
                node.children.push(interface);
            }
        }

        aggregate_tty(&mut node);
        node
    }

    fn interface_dirs(&mut self, device_dir: &Path, name: &str) -> Vec<PathBuf> {
        let entries = match fs::read_dir(device_dir) {
            Ok(iter) => iter.flatten().map(|entry| entry.path()).collect::<Vec<_>>(),
            Err(err) => {
                self.warn(format!("{name}: 无法列出接口目录（{}）。", strerror(&err)));
                return Vec::new();
            }
        };
        let mut dirs: Vec<PathBuf> = entries
            .into_iter()
            .filter(|entry| INTERFACE_NAME.is_match(&file_name(entry)) && entry.is_dir())
            .collect();
        dirs.sort_by_cached_key(|path| natural_key(&file_name(path)));
        dirs
    }

    fn build_interface(
        &mut self,
        iface_dir: &Path,
        device: &UsbNode,
        hub_name: &str,
        composition: Option<&ModuleComposition>,
    ) -> Option<UsbNode> {
        let name = file_name(iface_dir);
        let Some(number) = read_hex(&iface_dir.join("bInterfaceNumber")) else {
            self.warn(format!("{name}: 读不到 bInterfaceNumber，跳过该接口。"));
            return None;
        };

        let class_code = read_hex(&iface_dir.join("bInterfaceClass"));
        let subclass = read_hex(&iface_dir.join("bInterfaceSubClass"));
        let protocol = read_hex(&iface_dir.join("bInterfaceProtocol"));
        // The attribute is `interface`, not `iInterface`.
        let interface_string = read_text(&iface_dir.join("interface"));
        let driver = link_name(&iface_dir.join("driver"));

        let label = if interface_string.is_empty() {
            format!("接口 {number}")
        } else {
            format!("接口 {number}（{interface_string}）")
        };
        let mut node = UsbNode::new(name, m::INTERFACE, label);
        node.usb_path = device.usb_path.clone();
        node.bus = device.bus;
        node.interface_number = Some(number);
        node.vid = device.vid;
        node.pid = device.pid;
        node.class_triple = triple(class_code, subclass, protocol);
        node.driver = driver.clone();
        node.product = interface_string.clone();
        node.tty = tty_names(iface_dir);
        node.net = net_names(iface_dir);
        if node.driver.is_empty() && node.tty.is_empty() {
            node.notes.push(
                "该接口未绑定任何驱动，因此没有可用的串口设备节点。这通常说明设备未被驱动支持，而不是识别失败。".to_string(),
            );
        }

        let facts = InterfaceFacts::new(number)
            .class(
                class_code.unwrap_or(0),
                subclass.unwrap_or(0),
                protocol.unwrap_or(0),
            )
            .string(interface_string)
            .driver(driver);
        node.roles = vec![classify_interface(&facts, composition)];

        if self.include_descriptors {
            node.descriptors = interface_descriptor_slice(&device.descriptors, number);
        }

        node.children = self.build_ports(iface_dir, hub_name, &node);
        Some(node)
    }

    /// One node per physical port of the hub this interface belongs to, empty ports
    /// included.
    fn build_ports(&mut self, iface_dir: &Path, hub_name: &str, parent: &UsbNode) -> Vec<UsbNode> {
        let mut entries = match fs::read_dir(iface_dir) {
            Ok(iter) => iter.flatten().map(|entry| entry.path()).collect::<Vec<_>>(),
            Err(err) => {
                self.warn(format!(
                    "{}: 无法列出端口目录（{}）。",
                    file_name(iface_dir),
                    strerror(&err)
                ));
                return Vec::new();
            }
        };
        entries.sort_by_cached_key(|path| natural_key(&file_name(path)));

        let mut ports = Vec::new();
        for entry in entries {
            let entry_name = file_name(&entry);
            let Some(found) = PORT_NAME.captures(&entry_name) else {
                continue;
            };
            if &found["hub"] != hub_name || !entry.is_dir() {
                continue;
            }
            let Ok(number) = found["number"].parse::<i64>() else {
                continue;
            };
            let mut node = UsbNode::new(entry_name.clone(), m::PORT, format!("端口 {number}"));
            node.usb_path = parent.usb_path.clone();
            node.bus = parent.bus;
            node.port_number = Some(number);
            node.state = read_text(&entry.join("state"));

            let child_name = port_child(&entry);
            if !child_name.is_empty() {
                let child_dir = self.devices_dir.join(&child_name);
                if child_dir.is_dir() {
                    let kind = if is_hub(&child_dir) {
                        m::HUB
                    } else {
                        m::DEVICE
                    };
                    let child = self.build_device(&child_dir, kind, false, Some(number));
                    node.children.push(child);
                } else {
                    self.warn(format!(
                        "{entry_name}: 端口指向的设备 {child_name} 在 {} 中不存在。",
                        self.devices_dir.display()
                    ));
                }
            }

            aggregate_tty(&mut node);
            ports.push(node);
        }
        ports
    }

    fn read_descriptors(&mut self, device_dir: &Path, name: &str) -> Vec<UsbDescriptor> {
        let blob_path = device_dir.join("descriptors");
        let blob = match fs::read(&blob_path) {
            Ok(blob) => blob,
            Err(err) => {
                self.degrade(&blob_path, &err);
                return Vec::new();
            }
        };
        if blob.is_empty() {
            self.warn(format!("{name}: 描述符文件为空。"));
            return Vec::new();
        }
        d::parse_descriptors(&blob)
    }

    fn composition(&mut self, vid: Option<i64>, pid: Option<i64>) -> Option<ModuleComposition> {
        let (vid, pid) = (vid?, pid?);
        let key = format!("{vid:04x}:{pid:04x}");
        let table = self.table;
        self.compositions
            .entry(key)
            .or_insert_with(|| lookup_composition(vid, pid, table))
            .clone()
    }

    /// Record that the platform cannot supply descriptors, with the reason.
    fn degrade(&mut self, blob_path: &Path, err: &std::io::Error) {
        let reason = strerror(err);
        self.tree.detail_level = m::DETAIL_TOPOLOGY.to_string();
        self.tree.detail_note = format!(
            "读不到 {}（{reason}），当前仅有拓扑信息，没有原始描述符。",
            blob_path.display()
        );
        let parent = blob_path.parent().map(file_name).unwrap_or_default();
        self.warn(format!("{parent}: 描述符不可读（{reason}）。"));
    }

    fn warn(&mut self, message: String) {
        if !self.tree.warnings.contains(&message) {
            self.tree.warnings.push(message);
        }
    }
}

// ── small readers ────────────────────────────────────────────────────────────

fn triple(class_code: Option<i64>, subclass: Option<i64>, protocol: Option<i64>) -> String {
    if class_code.is_none() && subclass.is_none() && protocol.is_none() {
        return String::new();
    }
    [class_code, subclass, protocol]
        .iter()
        .map(|value| {
            value
                .map(|value| format!("{value:02X}"))
                .unwrap_or_else(|| "??".to_string())
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn device_triple(device_dir: &Path) -> String {
    triple(
        read_hex(&device_dir.join("bDeviceClass")),
        read_hex(&device_dir.join("bDeviceSubClass")),
        read_hex(&device_dir.join("bDeviceProtocol")),
    )
}

fn is_hub(device_dir: &Path) -> bool {
    read_hex(&device_dir.join("bDeviceClass")) == Some(0x09)
}

/// The tty device nodes this interface exposes. USB-serial names the entry after
/// the device (`ttyUSB0`); CDC-ACM nests it inside an entry literally named `tty`.
fn tty_names(iface_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(iface_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = file_name(&path);
        if !name.starts_with("tty") {
            continue;
        }
        if name == "tty" {
            names.extend(tty_names(&path));
        } else if path.is_dir() || path.is_symlink() {
            names.push(name);
        }
    }
    names.sort();
    names.dedup();
    names
}

/// The network interfaces this interface registered (`<iface>/net/<name>`).
fn net_names(iface_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(iface_dir.join("net")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The device attached to a port, from its `device` symlink, or `""` when empty.
fn port_child(port_dir: &Path) -> String {
    let link = port_dir.join("device");
    match fs::symlink_metadata(&link) {
        Ok(meta) if meta.file_type().is_symlink() => file_name(&realpath(&link)),
        _ => String::new(),
    }
}

/// The descriptor subtree for one interface, taken from the device's blob.
fn interface_descriptor_slice(
    device_descriptors: &[UsbDescriptor],
    number: i64,
) -> Vec<UsbDescriptor> {
    d::interface_descriptors(device_descriptors)
        .into_iter()
        .find(|candidate| {
            candidate
                .field("bInterfaceNumber")
                .and_then(|item| item.value.parse::<i64>().ok())
                == Some(number)
        })
        .map(|candidate| vec![candidate.clone()])
        .unwrap_or_default()
}

/// Give a container the union of the ttys beneath it (display only).
pub(crate) fn aggregate_tty(node: &mut UsbNode) {
    if node.kind == m::INTERFACE {
        return;
    }
    let mut collected = node.tty.clone();
    for child in &node.children {
        for tty in &child.tty {
            if !collected.contains(tty) {
                collected.push(tty.clone());
            }
        }
    }
    node.tty = collected;
}

enum PciAncestor {
    Found {
        slot: String,
        vendor: String,
        device: String,
        driver: String,
    },
    Missing,
    Unresolvable,
}

/// The PCI function a host controller hangs off, for labelling.
fn pci_ancestor(device_dir: &Path) -> PciAncestor {
    let Ok(resolved) = device_dir.canonicalize() else {
        return PciAncestor::Unresolvable;
    };
    for parent in resolved.ancestors().skip(1) {
        if subsystem_of(parent) != "pci" {
            continue;
        }
        return PciAncestor::Found {
            slot: file_name(parent),
            vendor: read_text(&parent.join("vendor")),
            device: read_text(&parent.join("device")),
            driver: link_name(&parent.join("driver")),
        };
    }
    PciAncestor::Missing
}
