//! Serial port listing with USB placement (port of `SerialEngine.list_available_ports`
//! and its helpers in `src/serial_engine.py`, plus the pyserial `comports()` fields
//! they consume).
//!
//! Base enumeration comes from the `serialport` crate. The pyserial-specific fields
//! the listing is built from (`description`, `hwid` with `LOCATION=`, `interface`)
//! are then read the way pyserial reads them: from sysfs on Linux (injectable root)
//! and from SetupAPI/CfgMgr32 on Windows. Each entry is a JSON object with exactly the
//! keys `probex list --json` emitted.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Map, Value};

use super::backends::linux_sysfs::{file_name, realpath};
use super::device_types::lookup_device_name;
pub use super::device_types::specific_module_name_from_text;
use super::model::UsbTree;
use super::tree::port_usb_info;

/// One port as pyserial's `ListPortInfo` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemPort {
    pub device: String,
    pub name: String,
    pub description: String,
    pub hwid: String,
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    pub serial_number: Option<String>,
    pub location: Option<String>,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub interface: Option<String>,
}

impl SystemPort {
    pub fn new(device: impl Into<String>) -> Self {
        let device = device.into();
        let name = device.rsplit(['/', '\\']).next().unwrap_or("").to_string();
        Self {
            device,
            name,
            description: "n/a".to_string(),
            hwid: "n/a".to_string(),
            vid: None,
            pid: None,
            serial_number: None,
            location: None,
            manufacturer: None,
            product: None,
            interface: None,
        }
    }

    pub fn usb_description(&self) -> String {
        match (&self.interface, &self.product) {
            (Some(interface), product) => {
                format!("{} - {interface}", product.as_deref().unwrap_or("None"))
            }
            (None, Some(product)) => product.clone(),
            (None, None) => self.name.clone(),
        }
    }

    pub fn usb_info(&self) -> String {
        format!(
            "USB VID:PID={:04X}:{:04X}{}{}",
            self.vid.unwrap_or(0),
            self.pid.unwrap_or(0),
            self.serial_number
                .as_ref()
                .map(|serial| format!(" SER={serial}"))
                .unwrap_or_default(),
            self.location
                .as_ref()
                .map(|location| format!(" LOCATION={location}"))
                .unwrap_or_default(),
        )
    }

    pub fn apply_usb_info(&mut self) {
        self.description = self.usb_description();
        self.hwid = self.usb_info();
    }
}

// ── pyserial-equivalent enumeration ──────────────────────────────────────────

fn read_line(dir: &Path, name: &str) -> Option<String> {
    let text = std::fs::read(dir.join(name)).ok()?;
    let text = String::from_utf8_lossy(&text);
    Some(super::pyutil::py_strip(text.lines().next().unwrap_or("")).to_string())
}

/// pyserial's Linux `SysFS(device)`, against an injectable sysfs root.
pub fn linux_system_port(sysfs_root: &Path, device: &str) -> SystemPort {
    let mut port = SystemPort::new(device);
    let tty_device = sysfs_root
        .join("class")
        .join("tty")
        .join(&port.name)
        .join("device");
    let (device_path, subsystem) = if tty_device.exists() {
        let device_path = realpath(&tty_device);
        let subsystem = file_name(&realpath(&device_path.join("subsystem")));
        (Some(device_path), subsystem)
    } else {
        (None, String::new())
    };

    let interface_path = match (subsystem.as_str(), &device_path) {
        ("usb-serial", Some(path)) => path.parent().map(Path::to_path_buf),
        ("usb", Some(path)) => Some(path.clone()),
        _ => None,
    };
    if let Some(interface_path) = &interface_path {
        let device_dir = interface_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let num_if = read_line(&device_dir, "bNumInterfaces")
            .and_then(|text| text.trim().parse::<i64>().ok())
            .unwrap_or(1);
        port.vid =
            read_line(&device_dir, "idVendor").and_then(|text| u16::from_str_radix(&text, 16).ok());
        port.pid = read_line(&device_dir, "idProduct")
            .and_then(|text| u16::from_str_radix(&text, 16).ok());
        port.serial_number = read_line(&device_dir, "serial");
        port.location = Some(if num_if > 1 {
            file_name(interface_path)
        } else {
            file_name(&device_dir)
        });
        port.manufacturer = read_line(&device_dir, "manufacturer");
        port.product = read_line(&device_dir, "product");
        port.interface = read_line(interface_path, "interface");
    }

    match (subsystem.as_str(), &device_path) {
        ("usb" | "usb-serial", _) => port.apply_usb_info(),
        ("pnp", Some(path)) => {
            port.description = port.name.clone();
            port.hwid = read_line(path, "id").unwrap_or_default();
        }
        ("amba", Some(path)) => {
            port.description = port.name.clone();
            port.hwid = file_name(path);
        }
        _ => {}
    }
    port
}

/// The ports on this machine, in pyserial's shape. Base list from `serialport`.
pub fn system_ports() -> Result<Vec<SystemPort>, String> {
    #[cfg(target_os = "linux")]
    {
        // serialport's sysfs scan panics when /sys/class/tty is absent (containers).
        if !Path::new("/sys/class/tty").is_dir() {
            return Ok(Vec::new());
        }
    }
    let base = serialport::available_ports().map_err(|err| err.to_string())?;

    #[cfg(target_os = "linux")]
    {
        Ok(base
            .into_iter()
            .map(|info| linux_system_port(Path::new("/sys"), &info.port_name))
            .collect())
    }
    #[cfg(windows)]
    {
        let detailed: HashMap<String, SystemPort> = windows_ports::comports()
            .into_iter()
            .map(|port| (port.device.to_uppercase(), port))
            .collect();
        Ok(base
            .into_iter()
            .map(|info| {
                detailed
                    .get(&info.port_name.to_uppercase())
                    .cloned()
                    .unwrap_or_else(|| from_serialport(&info))
            })
            .collect())
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        Ok(base.iter().map(from_serialport).collect())
    }
}

/// A port described only by what the `serialport` crate knows.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn from_serialport(info: &serialport::SerialPortInfo) -> SystemPort {
    let mut port = SystemPort::new(info.port_name.clone());
    if let serialport::SerialPortType::UsbPort(usb) = &info.port_type {
        port.vid = Some(usb.vid);
        port.pid = Some(usb.pid);
        port.serial_number = usb.serial_number.clone();
        port.manufacturer = usb.manufacturer.clone();
        port.product = usb.product.clone();
        port.apply_usb_info();
    }
    port
}

#[cfg(windows)]
pub(crate) mod windows_ports {
    //! pyserial's `list_ports_windows.iterate_comports`, natively.

    use once_cell::sync::Lazy;
    use regex::Regex;
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_PRESENT, SPDRP_FRIENDLYNAME, SPDRP_HARDWAREID, SPDRP_LOCATION_PATHS, SPDRP_MFG,
    };

    use super::SystemPort;
    use crate::usb::backends::windows_pnp::native::{class_guids, parent_of, DevInfoSet};

    static USB_ID: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)VID_([0-9a-f]{4})(&PID_([0-9a-f]{4}))?(&MI_(\d{2}))?(\\(.*))?")
            .expect("regex")
    });
    static FTDI_ID: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)VID_([0-9a-f]{4})\+PID_([0-9a-f]{4})(\+(\w+))?").expect("regex")
    });
    static LOCATION_PART: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"USBROOT\((\w+)\)|#USB\((\w+)\)").expect("regex"));
    static WORD_ONLY: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\w+$").expect("regex"));

    const MAX_DEPTH: u32 = 5;

    fn parent_serial_number(
        child: u32,
        child_vid: u16,
        child_pid: u16,
        depth: u32,
        last: Option<String>,
    ) -> String {
        let fallback = || last.clone().unwrap_or_default();
        if depth > MAX_DEPTH {
            return fallback();
        }
        let Some((parent, parent_id)) = parent_of(child) else {
            return fallback();
        };
        let Some(found) = USB_ID.captures(&parent_id) else {
            return fallback();
        };
        let vid = found
            .get(1)
            .and_then(|m| u16::from_str_radix(m.as_str(), 16).ok());
        let pid = found
            .get(3)
            .and_then(|m| u16::from_str_radix(m.as_str(), 16).ok());
        let found_serial = found
            .get(7)
            .map(|m| m.as_str().to_string())
            .filter(|s| !s.is_empty());
        let serial = found_serial
            .clone()
            .filter(|serial| WORD_ONLY.is_match(serial));
        let (Some(vid), Some(pid)) = (vid.filter(|v| *v != 0), pid.filter(|p| *p != 0)) else {
            return parent_serial_number(parent, child_vid, child_pid, depth + 1, found_serial);
        };
        if vid != child_vid || pid != child_pid {
            return fallback();
        }
        match serial {
            Some(serial) => serial,
            None => parent_serial_number(parent, child_vid, child_pid, depth + 1, found_serial),
        }
    }

    pub(crate) fn comports() -> Vec<SystemPort> {
        let mut guids = class_guids("Ports");
        guids.extend(class_guids("Modem"));
        let mut ports = Vec::new();
        for guid in guids {
            let Ok(set) = DevInfoSet::open(Some(&guid), None, DIGCF_PRESENT) else {
                continue;
            };
            for data in set.devices() {
                let port_name = set.port_name(&data);
                if port_name.starts_with("LPT") {
                    continue;
                }
                let mut hardware_id = set.instance_id(&data);
                if hardware_id.is_empty() {
                    hardware_id = set
                        .registry_property(&data, SPDRP_HARDWAREID)
                        .unwrap_or_default();
                }
                let mut info = SystemPort::new(port_name);
                if hardware_id.starts_with("USB") {
                    let mut interface_number: Option<u32> = None;
                    if let Some(found) = USB_ID.captures(&hardware_id) {
                        info.vid = u16::from_str_radix(&found[1], 16).ok();
                        info.pid = found
                            .get(3)
                            .and_then(|m| u16::from_str_radix(m.as_str(), 16).ok());
                        interface_number = found.get(5).and_then(|m| m.as_str().parse().ok());
                        info.serial_number = match found.get(7).map(|m| m.as_str()) {
                            Some(serial) if WORD_ONLY.is_match(serial) => Some(serial.to_string()),
                            _ => Some(parent_serial_number(
                                data.DevInst,
                                info.vid.unwrap_or(0),
                                info.pid.unwrap_or(0),
                                0,
                                None,
                            )),
                        };
                    }
                    if let Some(paths) = set.registry_property(&data, SPDRP_LOCATION_PATHS) {
                        let mut location: Vec<String> = Vec::new();
                        for found in LOCATION_PART.captures_iter(&paths) {
                            if let Some(root) = found.get(1) {
                                let number = root.as_str().parse::<i64>().unwrap_or(0);
                                location.push(format!("{}", number + 1));
                            } else if let Some(port) = found.get(2) {
                                location.push(if location.len() > 1 {
                                    ".".into()
                                } else {
                                    "-".into()
                                });
                                location.push(port.as_str().to_string());
                            }
                        }
                        if let Some(number) = interface_number {
                            location.push(format!(":x.{number}"));
                        }
                        if !location.is_empty() {
                            info.location = Some(location.concat());
                        }
                    }
                    info.hwid = info.usb_info();
                } else if hardware_id.starts_with("FTDIBUS") {
                    if let Some(found) = FTDI_ID.captures(&hardware_id) {
                        info.vid = u16::from_str_radix(&found[1], 16).ok();
                        info.pid = u16::from_str_radix(&found[2], 16).ok();
                        info.serial_number = found.get(4).map(|m| m.as_str().to_string());
                    }
                    info.hwid = info.usb_info();
                } else {
                    info.hwid = hardware_id;
                }
                if let Some(friendly) = set.registry_property(&data, SPDRP_FRIENDLYNAME) {
                    info.description = friendly;
                }
                if let Some(manufacturer) = set.registry_property(&data, SPDRP_MFG) {
                    info.manufacturer = Some(manufacturer);
                }
                ports.push(info);
            }
        }
        ports
    }
}

// ── the PnP lookups the module-name enrichment needs ─────────────────────────

/// What the Windows module-name enrichment reads from the PnP database.
pub trait PnpLookup {
    /// Present Quectel (`USB\VID_2C7C*`) device nodes with `name`, `instance_id`,
    /// `class`, `friendly_name`, `bus_reported`, `device_desc`, `manufacturer`.
    fn quectel_usb_devices(&self) -> Vec<HashMap<String, String>>;
    /// The first module name in a present device's bus-reported description.
    fn live_descriptor_name(&self, vid_norm: &str, pid_norm: &str) -> String;
}

/// No PnP database: every lookup comes back empty.
pub struct NoPnp;

impl PnpLookup for NoPnp {
    fn quectel_usb_devices(&self) -> Vec<HashMap<String, String>> {
        Vec::new()
    }
    fn live_descriptor_name(&self, _vid_norm: &str, _pid_norm: &str) -> String {
        String::new()
    }
}

/// The live PnP database (SetupAPI), enumerated at most once per listing.
pub struct NativePnp {
    items: once_cell::sync::OnceCell<Vec<super::backends::windows_pnp::PnpItem>>,
}

impl NativePnp {
    pub fn new() -> Self {
        Self {
            items: once_cell::sync::OnceCell::new(),
        }
    }

    fn items(&self) -> &[super::backends::windows_pnp::PnpItem] {
        self.items
            .get_or_init(|| super::backends::windows_pnp::enumerate_usb_items().unwrap_or_default())
    }
}

impl Default for NativePnp {
    fn default() -> Self {
        Self::new()
    }
}

impl PnpLookup for NativePnp {
    fn quectel_usb_devices(&self) -> Vec<HashMap<String, String>> {
        use super::backends::windows_pnp::text;
        self.items()
            .iter()
            .filter(|item| {
                text(item, "instance_id")
                    .to_uppercase()
                    .starts_with("USB\\VID_2C7C")
            })
            .map(|item| {
                let mut record = HashMap::new();
                record.insert("name".to_string(), text(item, "friendly"));
                record.insert("instance_id".to_string(), text(item, "instance_id"));
                record.insert("class".to_string(), text(item, "class"));
                record.insert("friendly_name".to_string(), text(item, "friendly"));
                record.insert("bus_reported".to_string(), text(item, "bus_reported"));
                record.insert("device_desc".to_string(), text(item, "device_desc"));
                record.insert("manufacturer".to_string(), text(item, "manufacturer"));
                record
            })
            .collect()
    }

    fn live_descriptor_name(&self, vid_norm: &str, pid_norm: &str) -> String {
        use super::backends::windows_pnp::text;
        if vid_norm != QUECTEL_USB_VID || pid_norm.is_empty() {
            return String::new();
        }
        let prefix = format!("USB\\VID_{vid_norm}&PID_{pid_norm}");
        let first = self
            .items()
            .iter()
            .filter(|item| {
                text(item, "instance_id")
                    .to_uppercase()
                    .starts_with(&prefix)
            })
            .map(|item| text(item, "bus_reported"))
            .find(|name| !name.is_empty())
            .unwrap_or_default();
        first
            .lines()
            .map(specific_module_name_from_text)
            .find(|name| !name.is_empty())
            .unwrap_or_default()
    }
}

/// The platform facts a listing depends on, injectable for tests.
pub struct PortEnv<'a> {
    pub windows: bool,
    pub sysfs_root: PathBuf,
    pub dev_root: PathBuf,
    pub pnp: &'a dyn PnpLookup,
}

impl<'a> PortEnv<'a> {
    /// This machine: `/sys`, `/dev`, and the live PnP database on Windows.
    pub fn system(pnp: &'a dyn PnpLookup) -> Self {
        Self {
            windows: cfg!(windows),
            sysfs_root: PathBuf::from("/sys"),
            dev_root: PathBuf::from("/dev"),
            pnp,
        }
    }
}

// ── the listing ──────────────────────────────────────────────────────────────

/// List serial ports, each placed on the USB tree when `tree` is given.
pub fn list_available_ports(
    ports: &[SystemPort],
    enrich: bool,
    tree: Option<&UsbTree>,
    env: &PortEnv,
) -> Vec<Map<String, Value>> {
    let mut order: Vec<String> = Vec::new();
    let mut by_identity: HashMap<String, Map<String, Value>> = HashMap::new();
    let mut absorb = |info: Map<String, Value>, identity: String| match by_identity.get(&identity) {
        Some(existing) => {
            let merged = merge_port_info(existing, &info, env.windows);
            by_identity.insert(identity, merged);
        }
        None => {
            order.push(identity.clone());
            by_identity.insert(identity, info);
        }
    };

    for port in ports {
        if port.device.is_empty() || !looks_like_attached_serial_port(port) {
            continue;
        }
        let info = port_info(port, enrich, tree, env);
        absorb(info, serial_port_identity_key(&port.device, env.windows));
    }

    for device in iter_known_serial_device_paths(&env.dev_root) {
        if !Path::new(&device).exists() || !looks_like_attached_serial_device(&device) {
            continue;
        }
        let info = fallback_port_info(&device, tree, env);
        absorb(info, serial_port_identity_key(&device, env.windows));
    }

    let mut ports: Vec<Map<String, Value>> = order
        .into_iter()
        .filter_map(|key| by_identity.remove(&key))
        .collect();
    ports.sort_by_cached_key(|item| {
        item.get("sort_key")
            .or_else(|| item.get("device"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    });
    ports
}

fn get_str<'v>(map: &'v Map<String, Value>, key: &str) -> &'v str {
    map.get(key).and_then(Value::as_str).unwrap_or("")
}

/// One port's listing entry.
pub fn port_info(
    port: &SystemPort,
    enrich: bool,
    tree: Option<&UsbTree>,
    env: &PortEnv,
) -> Map<String, Value> {
    let device = port.device.clone();
    let description = clean_port_metadata_text(&port.description);
    let hwid = port.hwid.clone();
    let manufacturer = clean_port_metadata_text(port.manufacturer.as_deref().unwrap_or(""));
    let product = clean_port_metadata_text(port.product.as_deref().unwrap_or(""));
    let serial_number = clean_port_metadata_text(port.serial_number.as_deref().unwrap_or(""));
    let vid = port
        .vid
        .map(|vid| format!("0x{vid:04x}"))
        .unwrap_or_default();
    let pid = port
        .pid
        .map(|pid| format!("0x{pid:04x}"))
        .unwrap_or_default();
    let location = port
        .location
        .clone()
        .filter(|location| !location.is_empty())
        .unwrap_or_else(|| extract_hwid_location(&hwid));
    let usb_instance =
        parse_usb_instance_location(&location).or_else(|| parse_windows_location_information(""));
    let location_path = usb_instance
        .clone()
        .or_else(|| parse_usb_location(&location))
        .unwrap_or_default();
    let placement = tree.and_then(|tree| port_usb_info(&device, tree, &env.sysfs_root));
    let tree_name = tree_module_name(placement.as_ref());
    let descriptor_name = Some(specific_module_name_from_text(&product))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| specific_module_name_from_text(&description));
    let usb_module_name = match &usb_instance {
        Some(instance) if enrich && descriptor_name.is_empty() && tree_name.is_empty() => {
            lookup_windows_usb_module_name(instance, &vid, &pid, &serial_number, &hwid, env)
        }
        _ => String::new(),
    };
    let friendly_name = [&descriptor_name, &tree_name, &usb_module_name]
        .into_iter()
        .find(|name| !name.is_empty())
        .cloned()
        .unwrap_or_else(|| lookup_device_name(&vid, &pid));
    let first = |options: &[&String]| {
        options
            .iter()
            .find(|value| !value.is_empty())
            .map(|value| (*value).clone())
    };
    let tree_group = match &usb_instance {
        Some(instance) => {
            let group = first(&[&friendly_name, &product, &manufacturer])
                .unwrap_or_else(|| "USB serial device".to_string());
            format!("{group} @ USB {instance}")
        }
        None => {
            first(&[&location_path, &friendly_name, &manufacturer, &product]).unwrap_or_default()
        }
    };

    let mut info = Map::new();
    for (key, value) in [
        ("device", device.clone()),
        ("description", description),
        ("hwid", hwid),
        ("manufacturer", manufacturer),
        ("product", product),
        ("serial_number", serial_number),
        ("vid", vid),
        ("pid", pid),
        ("location_path", location_path),
        ("tree_group", tree_group),
        ("friendly_name", friendly_name),
        ("aliases", String::new()),
        ("sort_key", serial_port_sort_key(&device)),
    ] {
        info.insert(key.into(), json!(value));
    }
    apply_usb_placement(&mut info, placement.as_ref());
    info
}

const ROLE_KEYS: [&str; 5] = [
    "role",
    "role_label",
    "role_confidence",
    "role_basis",
    "sibling_ports",
];

/// Merge the tree's view of a port into its listing entry: role keys on the port
/// itself, the rest nested under `usb` with `vid`/`pid` re-spelled `0x2c7c`.
fn apply_usb_placement(info: &mut Map<String, Value>, placement: Option<&Map<String, Value>>) {
    let Some(placement) = placement.filter(|placement| !placement.is_empty()) else {
        return;
    };
    for (key, value) in placement {
        if ROLE_KEYS.contains(&key.as_str()) {
            info.insert(key.clone(), value.clone());
        }
    }
    let mut nested: Map<String, Value> = placement
        .iter()
        .filter(|(key, _)| {
            !ROLE_KEYS.contains(&key.as_str()) && key.as_str() != "vid" && key.as_str() != "pid"
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    for key in ["vid", "pid"] {
        if let Some(value) = placement.get(key).and_then(Value::as_i64) {
            nested.insert(key.into(), json!(format!("0x{value:04x}")));
        }
    }
    info.insert("usb".into(), Value::Object(nested));
}

/// A concrete module name from the tree, behind the same specificity filter.
fn tree_module_name(placement: Option<&Map<String, Value>>) -> String {
    let Some(placement) = placement.filter(|placement| !placement.is_empty()) else {
        return String::new();
    };
    for key in ["product", "manufacturer", "label"] {
        let name = specific_module_name_from_text(get_str(placement, key));
        if !name.is_empty() {
            return name;
        }
    }
    String::new()
}

/// A port found by scanning `/dev` rather than through enumeration.
pub fn fallback_port_info(
    device: &str,
    tree: Option<&UsbTree>,
    env: &PortEnv,
) -> Map<String, Value> {
    let real_device = resolve_serial_device_path(device, env.windows);
    let aliases = if real_device != device {
        device.to_string()
    } else {
        String::new()
    };
    let placement = tree.and_then(|tree| port_usb_info(&real_device, tree, &env.sysfs_root));
    let mut info = Map::new();
    for (key, value) in [
        ("device", real_device.clone()),
        ("description", String::new()),
        ("hwid", String::new()),
        ("manufacturer", String::new()),
        ("product", String::new()),
        ("serial_number", String::new()),
        ("vid", String::new()),
        ("pid", String::new()),
        ("location_path", String::new()),
        ("tree_group", String::new()),
        ("friendly_name", String::new()),
        ("aliases", aliases),
        ("sort_key", serial_port_sort_key(&real_device)),
    ] {
        info.insert(key.into(), json!(value));
    }
    apply_usb_placement(&mut info, placement.as_ref());
    if let Some(placement) = placement.filter(|placement| !placement.is_empty()) {
        let friendly = Some(tree_module_name(Some(&placement)))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| get_str(&placement, "product").to_string());
        let hex = |key: &str| {
            placement
                .get(key)
                .and_then(Value::as_i64)
                .map(|v| format!("0x{v:04x}"))
                .unwrap_or_default()
        };
        info.insert("friendly_name".into(), json!(friendly));
        info.insert(
            "location_path".into(),
            json!(get_str(&placement, "usb_path")),
        );
        info.insert("vid".into(), json!(hex("vid")));
        info.insert("pid".into(), json!(hex("pid")));
        info.insert("serial_number".into(), json!(get_str(&placement, "serial")));
        info.insert(
            "manufacturer".into(),
            json!(get_str(&placement, "manufacturer")),
        );
    }
    info
}

static COM_FULL: Lazy<Regex> = Lazy::new(|| Regex::new(r"^COM[0-9]+$").expect("regex"));
static COM_FULL_CI: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^COM[0-9]+$").expect("regex"));

fn strip_win_prefix(text: &str) -> &str {
    text.strip_prefix("\\\\.\\").unwrap_or(text)
}

pub fn serial_port_identity_key(device: &str, windows: bool) -> String {
    let resolved = resolve_serial_device_path(device, windows);
    let upper = super::pyutil::py_strip(&resolved).to_uppercase();
    let normalized = strip_win_prefix(&upper);
    if COM_FULL.is_match(normalized) {
        normalized.to_string()
    } else {
        resolved
    }
}

fn resolve_serial_device_path(device: &str, windows: bool) -> String {
    let text = super::pyutil::py_strip(device);
    if text.is_empty() {
        return String::new();
    }
    if windows {
        return normalize_serial_port(text, true);
    }
    realpath(Path::new(text)).to_string_lossy().into_owned()
}

/// Merge a second sighting of the same port: fill what is still empty, union the
/// aliases, keep the preferred device spelling.
pub fn merge_port_info(
    existing: &Map<String, Value>,
    incoming: &Map<String, Value>,
    windows: bool,
) -> Map<String, Value> {
    let mut merged = existing.clone();
    merged.insert(
        "device".into(),
        json!(preferred_serial_device(
            get_str(existing, "device"),
            get_str(incoming, "device"),
            windows
        )),
    );
    for (key, value) in incoming {
        if key == "aliases" || key == "device" {
            continue;
        }
        if value.is_object() || value.is_array() {
            let present = merged.get(key).is_some_and(super::pyutil::py_truthy);
            if super::pyutil::py_truthy(value) && !present {
                merged.insert(key.clone(), value.clone());
            }
            continue;
        }
        let text = match value {
            Value::String(text) => text.clone(),
            Value::Null | Value::Bool(false) => String::new(),
            other => super::pyutil::py_str(other),
        };
        let current_meaningful = merged
            .get(key)
            .map(|current| has_meaningful_text(&value_text(current)))
            .unwrap_or(false);
        if !current_meaningful && has_meaningful_text(&text) {
            merged.insert(key.clone(), json!(text));
        }
    }

    let mut aliases: Vec<String> = Vec::new();
    let device = get_str(&merged, "device").to_string();
    for candidate in [
        get_str(existing, "device"),
        get_str(existing, "aliases"),
        get_str(incoming, "device"),
        get_str(incoming, "aliases"),
    ] {
        for part in candidate.split('|') {
            let alias = super::pyutil::py_strip(part);
            if alias.is_empty() || alias == device || aliases.iter().any(|seen| seen == alias) {
                continue;
            }
            aliases.push(alias.to_string());
        }
    }
    merged.insert("aliases".into(), json!(aliases.join("|")));
    merged.insert("sort_key".into(), json!(serial_port_sort_key(&device)));
    merged
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => super::pyutil::py_str(other),
    }
}

fn preferred_serial_device(current: &str, candidate: &str, windows: bool) -> String {
    let current = super::pyutil::py_strip(current);
    let candidate = super::pyutil::py_strip(candidate);
    if current.is_empty() {
        return candidate.to_string();
    }
    if candidate.is_empty() || windows {
        return current.to_string();
    }
    let current_is_alias = current.contains("/dev/serial/");
    let candidate_is_alias = candidate.contains("/dev/serial/");
    if current_is_alias && !candidate_is_alias {
        return candidate.to_string();
    }
    if candidate_is_alias && !current_is_alias {
        return current.to_string();
    }
    if current.chars().count() <= candidate.chars().count() {
        current.to_string()
    } else {
        candidate.to_string()
    }
}

static HWID_LOCATION: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|\s)LOCATION=([^\s]+)").expect("regex"));
static PORT_HUB_PAIRS: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)Port_#0*([0-9]+)\.Hub_#0*([0-9]+)").expect("regex"));
static INSTANCE_X_SUFFIX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)[:.]x\.[0-9]+$").expect("regex"));
static INSTANCE_IF_SUFFIX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r":[0-9]+(?:\.[0-9]+)*$").expect("regex"));
static INSTANCE_PATH: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[0-9]+-[0-9]+(?:\.[0-9]+)*$").expect("regex"));
static NUMBERS: Lazy<Regex> = Lazy::new(|| Regex::new(r"\d+").expect("regex"));

pub fn extract_hwid_location(hwid: &str) -> String {
    HWID_LOCATION
        .captures(hwid)
        .map(|found| found[1].to_string())
        .unwrap_or_default()
}

/// Windows `Port_#/Hub_#` chains as a readable path (`Hub_#3 > Port_#1`).
pub fn parse_usb_location(location: &str) -> Option<String> {
    if location.is_empty() || !location.contains("Port_#") || !location.contains("Hub_#") {
        return None;
    }
    let pairs: Vec<(String, String)> = PORT_HUB_PAIRS
        .captures_iter(location)
        .map(|found| (found[1].to_string(), found[2].to_string()))
        .collect();
    if pairs.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for (port, hub) in pairs.iter().rev() {
        parts.push(format!("Hub_#{}", hub.parse::<u64>().unwrap_or(0)));
        parts.push(format!("Port_#{}", port.parse::<u64>().unwrap_or(0)));
    }
    Some(parts.join(" > "))
}

/// The stable module instance path (`1-9.4`) from a Linux-style topology string.
pub fn parse_usb_instance_location(location: &str) -> Option<String> {
    let value = super::pyutil::py_strip(location);
    if value.is_empty() || value.contains("Port_#") || value.contains("Hub_#") {
        return None;
    }
    let value = INSTANCE_X_SUFFIX.replace(value, "");
    let value = INSTANCE_IF_SUFFIX.replace(&value, "");
    INSTANCE_PATH.is_match(&value).then(|| value.into_owned())
}

/// Windows `LocationInformation` (`0000.0014.0000.009.004...`) as `1-9.4`.
pub fn parse_windows_location_information(location_info: &str) -> Option<String> {
    if location_info.is_empty() {
        return None;
    }
    let numbers: Vec<u64> = NUMBERS
        .find_iter(location_info)
        .filter_map(|found| found.as_str().parse().ok())
        .collect();
    let mut ports: Vec<u64> = numbers.into_iter().skip(3).collect();
    while ports.last() == Some(&0) {
        ports.pop();
    }
    if ports.is_empty() {
        return None;
    }
    Some(format!(
        "1-{}",
        ports
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(".")
    ))
}

pub const QUECTEL_USB_VID: &str = "2C7C";

static INSTANCE_TOKEN: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:SER=)?([0-9A-F]+&[0-9A-F]+&[0-9A-F]+(?:&[0-9A-F]+)?)").expect("regex")
});
static TOKEN_TAIL: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)&[0-9A-F]{1,4}$").expect("regex"));

fn hex_digits(value: &str) -> String {
    let mut text = super::pyutil::py_strip(value).to_uppercase();
    if let Some(rest) = text.strip_prefix("0X") {
        text = rest.to_string();
    }
    let digits: String = text.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    let padded = format!("{digits:0>4}");
    padded[padded.len() - 4..].to_string()
}

fn windows_usb_instance_tokens(serial_number: &str, hwid: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    for raw in [serial_number, hwid] {
        for found in INSTANCE_TOKEN.captures_iter(raw) {
            let token = found[1].to_uppercase();
            if !token.is_empty() && !tokens.contains(&token) {
                tokens.push(token.clone());
            }
            let parent = TOKEN_TAIL.replace(&token, "").into_owned();
            if !parent.is_empty() && !tokens.contains(&parent) {
                tokens.push(parent);
            }
        }
    }
    tokens
}

fn windows_usb_device_names(item: &HashMap<String, String>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for key in [
        "bus_reported",
        "friendly_name",
        "name",
        "device_desc",
        "manufacturer",
    ] {
        let name =
            super::pyutil::py_strip(item.get(key).map(String::as_str).unwrap_or("")).to_string();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Best-effort module name for a USB composite device instance.
pub fn lookup_windows_usb_module_name(
    _usb_path: &str,
    vid: &str,
    pid: &str,
    serial_number: &str,
    hwid: &str,
    env: &PortEnv,
) -> String {
    if !env.windows {
        return lookup_device_name(vid, pid);
    }
    let vid_norm = hex_digits(vid);
    let pid_norm = hex_digits(pid);
    if vid_norm.is_empty() || pid_norm.is_empty() {
        return String::new();
    }
    // The PnP disambiguation only resolves Quectel names; skip it for anyone else.
    if vid_norm != QUECTEL_USB_VID {
        return lookup_device_name(vid, pid);
    }

    let serial_tokens = windows_usb_instance_tokens(serial_number, hwid);
    let mut same_pid: Vec<String> = Vec::new();
    let mut exact: Vec<String> = Vec::new();
    for item in env.pnp.quectel_usb_devices() {
        let instance_id = item
            .get("instance_id")
            .map(|id| id.to_uppercase())
            .unwrap_or_default();
        if !instance_id.contains(&format!("VID_{vid_norm}"))
            || !instance_id.contains(&format!("PID_{pid_norm}"))
        {
            continue;
        }
        let names = windows_usb_device_names(&item);
        if names.is_empty() {
            continue;
        }
        let tail = instance_id.rsplit('\\').next().unwrap_or("");
        let exact_instance = !serial_tokens.is_empty()
            && serial_tokens
                .iter()
                .any(|token| tail.contains(token.as_str()));
        for name in names {
            same_pid.push(name.clone());
            if exact_instance {
                exact.push(name);
            }
        }
    }
    for candidate in exact.iter().chain(same_pid.iter()) {
        let specific = specific_module_name_from_text(candidate);
        if !specific.is_empty() {
            return specific;
        }
    }
    let live = env.pnp.live_descriptor_name(&vid_norm, &pid_norm);
    if !live.is_empty() {
        return live;
    }
    lookup_device_name(vid, pid)
}

/// Every serial device node worth checking under `dev_root`, in the reference
/// order (duplicates included: they merge into one entry).
pub fn iter_known_serial_device_paths(dev_root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let prefixes = ["ttyUSB", "ttyACM", "ttyS", "ttyAMA", "rfcomm", "ttyGS"];
    for prefix in prefixes {
        for index in 0..64 {
            let path = dev_root.join(format!("{prefix}{index}"));
            if path.exists() {
                out.push(path.to_string_lossy().into_owned());
            }
        }
    }
    let listing: Vec<String> = match std::fs::read_dir(dev_root) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    };
    for prefix in prefixes {
        for entry in &listing {
            let Some(rest) = entry.strip_prefix(prefix) else {
                continue;
            };
            if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let path = dev_root.join(entry);
            if path.exists() {
                out.push(path.to_string_lossy().into_owned());
            }
        }
    }
    for sub in ["by-id", "by-path"] {
        let base = dev_root.join("serial").join(sub);
        if !base.is_dir() {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&base) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.exists() {
                    out.push(path.to_string_lossy().into_owned());
                }
            }
        }
    }
    out
}

pub fn looks_like_attached_serial_device(device: &str) -> bool {
    if device.is_empty() {
        return false;
    }
    let upper = super::pyutil::py_strip(device).to_uppercase();
    if COM_FULL.is_match(strip_win_prefix(&upper)) {
        return true;
    }
    let base_name = device
        .rsplit(['/', std::path::MAIN_SEPARATOR])
        .next()
        .unwrap_or("");
    if ["ttyUSB", "ttyACM", "ttyAMA", "ttyGS", "rfcomm"]
        .iter()
        .any(|prefix| base_name.starts_with(prefix))
    {
        return true;
    }
    if base_name.starts_with("ttyS") {
        return false;
    }
    device.contains("/serial/by-id/") || device.contains("/serial/by-path/")
}

/// A pyserial-friendly port path: `COM10` and above need the `\\.\` prefix.
pub fn normalize_serial_port(port: &str, windows: bool) -> String {
    if !windows {
        return port.to_string();
    }
    let normalized = super::pyutil::py_strip(port);
    if normalized.starts_with("\\\\.\\") {
        return normalized.to_string();
    }
    if COM_FULL_CI.is_match(normalized) {
        let number: u64 = normalized[3..].parse().unwrap_or(0);
        if number >= 10 {
            return format!("\\\\.\\{}", normalized.to_uppercase());
        }
        return normalized.to_uppercase();
    }
    port.to_string()
}

pub fn serial_port_sort_key(device: &str) -> String {
    let upper = super::pyutil::py_strip(device).to_uppercase();
    let normalized = strip_win_prefix(&upper);
    if COM_FULL.is_match(normalized) {
        let number: u64 = normalized[3..].parse().unwrap_or(0);
        return format!("windows-com-{number:05}");
    }
    normalized.to_lowercase()
}

pub fn looks_like_attached_serial_port(port: &SystemPort) -> bool {
    if port.device.is_empty() {
        return false;
    }
    if looks_like_attached_serial_device(&port.device) {
        return true;
    }
    let mut fields: Vec<String> = vec![
        port.description.clone(),
        port.hwid.clone(),
        port.manufacturer.clone().unwrap_or_default(),
        port.product.clone().unwrap_or_default(),
        port.serial_number.clone().unwrap_or_default(),
    ];
    fields.extend(port.vid.map(|vid| vid.to_string()));
    fields.extend(port.pid.map(|pid| pid.to_string()));
    fields.iter().any(|value| has_meaningful_text(value))
}

pub fn has_meaningful_text(value: &str) -> bool {
    let text = super::pyutil::py_strip(value);
    if text.is_empty() || looks_like_replacement_garbage(text) {
        return false;
    }
    !matches!(
        text.to_lowercase().as_str(),
        "n/a" | "na" | "none" | "null" | "unknown" | "<unknown>" | "-" | "--"
    )
}

fn clean_port_metadata_text(value: &str) -> String {
    let text = super::pyutil::py_strip(value);
    if has_meaningful_text(text) {
        text.to_string()
    } else {
        String::new()
    }
}

fn looks_like_replacement_garbage(text: &str) -> bool {
    match text.matches('\u{FFFD}').count() {
        0 => false,
        1 => super::pyutil::py_strip(text).chars().count() <= 4,
        _ => true,
    }
}

/// The CLI's `--device-tree` grouping: by `tree_group` (or "Uncategorized"), names
/// sorted, ports sorted by `sort_key`.
pub fn build_device_tree_groups(ports: &[Map<String, Value>]) -> Vec<Value> {
    let mut grouped: std::collections::BTreeMap<String, Vec<Map<String, Value>>> =
        std::collections::BTreeMap::new();
    for port in ports {
        let name = Some(get_str(port, "tree_group"))
            .filter(|name| !name.is_empty())
            .unwrap_or("Uncategorized");
        grouped
            .entry(name.to_string())
            .or_default()
            .push(port.clone());
    }
    grouped
        .into_iter()
        .map(|(name, mut group_ports)| {
            group_ports.sort_by_cached_key(|item| {
                item.get("sort_key")
                    .or_else(|| item.get("device"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            });
            json!({ "name": name, "ports": group_ports })
        })
        .collect()
}
