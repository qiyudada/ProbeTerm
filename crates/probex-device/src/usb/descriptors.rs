//! USB descriptor parsing (port of `src/usb/descriptors.py`).
//!
//! Pure functions over the raw descriptor bytes the kernel caches at
//! `/sys/bus/usb/devices/<dev>/descriptors`. No IO and no platform branches.
//!
//! Output is an *ordered field list* per descriptor rather than a fixed struct per
//! type, so any consumer renders any descriptor -- including an unknown one -- from
//! `fields` alone. An unrecognised type degrades to its header fields plus a note.

use serde_json::{json, Map, Value};

// ── descriptor types ─────────────────────────────────────────────────────────

pub const DEVICE: u8 = 0x01;
pub const CONFIG: u8 = 0x02;
pub const STRING: u8 = 0x03;
pub const INTERFACE: u8 = 0x04;
pub const ENDPOINT: u8 = 0x05;
pub const DEVICE_QUALIFIER: u8 = 0x06;
pub const OTHER_SPEED_CONFIG: u8 = 0x07;
pub const INTERFACE_POWER: u8 = 0x08;
pub const OTG: u8 = 0x09;
pub const DEBUG: u8 = 0x0A;
pub const INTERFACE_ASSOCIATION: u8 = 0x0B;
pub const BOS: u8 = 0x0F;
pub const DEVICE_CAPABILITY: u8 = 0x10;
pub const HID: u8 = 0x21;
pub const HID_REPORT: u8 = 0x22;
pub const HID_PHYSICAL: u8 = 0x23;
pub const CS_INTERFACE: u8 = 0x24;
pub const CS_ENDPOINT: u8 = 0x25;
pub const HUB: u8 = 0x29;
pub const SS_HUB: u8 = 0x2A;
pub const SS_ENDPOINT_COMPANION: u8 = 0x30;
pub const SSP_CAPABILITY: u8 = 0x31;

/// Name of a descriptor type, or `None` when it is not one we know.
pub fn type_name(type_code: u8) -> Option<&'static str> {
    Some(match type_code {
        DEVICE => "DEVICE",
        CONFIG => "CONFIGURATION",
        STRING => "STRING",
        INTERFACE => "INTERFACE",
        ENDPOINT => "ENDPOINT",
        DEVICE_QUALIFIER => "DEVICE_QUALIFIER",
        OTHER_SPEED_CONFIG => "OTHER_SPEED_CONFIGURATION",
        INTERFACE_POWER => "INTERFACE_POWER",
        OTG => "OTG",
        DEBUG => "DEBUG",
        INTERFACE_ASSOCIATION => "INTERFACE_ASSOCIATION",
        BOS => "BOS",
        DEVICE_CAPABILITY => "DEVICE_CAPABILITY",
        HID => "HID",
        HID_REPORT => "HID_REPORT",
        HID_PHYSICAL => "HID_PHYSICAL",
        CS_INTERFACE => "CLASS_SPECIFIC_INTERFACE",
        CS_ENDPOINT => "CLASS_SPECIFIC_ENDPOINT",
        HUB => "HUB",
        SS_HUB => "SUPERSPEED_HUB",
        SS_ENDPOINT_COMPANION => "SS_ENDPOINT_COMPANION",
        SSP_CAPABILITY => "SSP_CAPABILITY",
        _ => return None,
    })
}

// ── class codes ──────────────────────────────────────────────────────────────

/// Human name for a USB class code, or `""` when it is not one we know.
pub fn usb_class_name(class_code: u64) -> &'static str {
    match class_code {
        0x00 => "Device (class defined per interface)",
        0x01 => "Audio",
        0x02 => "Communications (CDC)",
        0x03 => "Human Interface Device",
        0x05 => "Physical",
        0x06 => "Still Imaging",
        0x07 => "Printer",
        0x08 => "Mass Storage",
        0x09 => "Hub",
        0x0A => "CDC Data",
        0x0B => "Smart Card",
        0x0D => "Content Security",
        0x0E => "Video",
        0x0F => "Personal Healthcare",
        0x10 => "Audio/Video",
        0x11 => "Billboard",
        0x12 => "USB Type-C Bridge",
        0xDC => "Diagnostic",
        0xE0 => "Wireless Controller",
        0xEF => "Miscellaneous",
        0xFE => "Application Specific",
        0xFF => "Vendor Specific",
        _ => "",
    }
}

pub fn usb_subclass_name(class_code: u64, subclass: u64) -> &'static str {
    if class_code == 0xE0 {
        return match subclass {
            0x01 => "Radio Frequency",
            0x02 => "Bluetooth",
            0x03 => "Ultra Wideband",
            0x04 => "Remote NDIS",
            _ => "",
        };
    }
    ""
}

pub fn usb_protocol_name(class_code: u64, subclass: u64, protocol: u64) -> &'static str {
    if class_code == 0xE0 && subclass == 0x01 {
        return match protocol {
            0x01 => "Bluetooth",
            0x02 => "UWB Radio Control",
            0x03 => "Remote NDIS",
            _ => "",
        };
    }
    if class_code == 0xE0 && subclass == 0x02 && protocol == 0x01 {
        return "Bluetooth";
    }
    ""
}

/// Render `class/subclass/protocol` as `name (0xFF/0x00/0x00)`-style text.
pub fn class_triple_label(class_code: u64, subclass: u64, protocol: u64) -> String {
    let triple = format!("0x{class_code:02X}/0x{subclass:02X}/0x{protocol:02X}");
    let name = usb_class_name(class_code);
    if name.is_empty() {
        return triple;
    }
    let mut detail = usb_subclass_name(class_code, subclass);
    if detail.is_empty() {
        detail = usb_protocol_name(class_code, subclass, protocol);
    }
    if detail.is_empty() {
        format!("{name} ({triple})")
    } else {
        format!("{name} - {detail} ({triple})")
    }
}

pub fn transfer_type(bm_attributes: u64) -> &'static str {
    match bm_attributes & 0x03 {
        0x00 => "Control",
        0x01 => "Isochronous",
        0x02 => "Bulk",
        _ => "Interrupt",
    }
}

pub fn is_hub_class(class_code: u64) -> bool {
    class_code == 0x09
}

// ── data model ───────────────────────────────────────────────────────────────

/// One decoded field, positioned so a UI can line it up with the raw bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescriptorField {
    pub name: String,
    pub value: String,
    pub hex: String,
    /// Signed because a degenerate capability descriptor reports `len - 3` bytes of
    /// payload, which the reference implementation lets go negative.
    pub size: i64,
    pub offset: i64,
    pub note: String,
}

impl DescriptorField {
    fn new(
        name: impl Into<String>,
        value: impl Into<String>,
        hex: impl Into<String>,
        size: i64,
        offset: i64,
        note: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            hex: hex.into(),
            size,
            offset,
            note: note.into(),
        }
    }
}

/// A parsed descriptor, optionally owning the descriptors nested inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbDescriptor {
    pub type_code: u8,
    pub type_name: String,
    pub offset: usize,
    pub length: usize,
    pub raw_hex: String,
    pub fields: Vec<DescriptorField>,
    pub children: Vec<UsbDescriptor>,
    pub note: String,
}

impl UsbDescriptor {
    pub fn is_container(&self) -> bool {
        !self.children.is_empty()
    }

    pub fn field(&self, name: &str) -> Option<&DescriptorField> {
        self.fields.iter().find(|item| item.name == name)
    }

    pub fn to_json(&self) -> Value {
        let mut payload = Map::new();
        payload.insert("type_code".into(), json!(self.type_code));
        payload.insert("type_name".into(), json!(self.type_name));
        payload.insert("offset".into(), json!(self.offset));
        payload.insert("length".into(), json!(self.length));
        payload.insert("raw_hex".into(), json!(self.raw_hex));
        let fields: Vec<Value> = self
            .fields
            .iter()
            .map(|item| {
                json!({
                    "name": item.name,
                    "value": item.value,
                    "hex": item.hex,
                    "size": item.size,
                    "offset": item.offset,
                    "note": item.note,
                })
            })
            .collect();
        payload.insert("fields".into(), Value::Array(fields));
        if !self.note.is_empty() {
            payload.insert("note".into(), json!(self.note));
        }
        if !self.children.is_empty() {
            payload.insert(
                "children".into(),
                Value::Array(self.children.iter().map(UsbDescriptor::to_json).collect()),
            );
        }
        Value::Object(payload)
    }

    pub fn format_text(&self, indent: usize) -> String {
        let pad = "  ".repeat(indent);
        let mut lines = vec![format!(
            "{pad}{} (bLength={}, offset={})",
            self.type_name, self.length, self.offset
        )];
        for item in &self.fields {
            let suffix = if item.note.is_empty() {
                String::new()
            } else {
                format!("  [{}]", item.note)
            };
            let value = if !item.hex.is_empty() && item.hex != item.value {
                format!("{} ({})", item.value, item.hex)
            } else {
                item.value.clone()
            };
            lines.push(format!(
                "{pad}  {} {value}{suffix}",
                pad_right(&item.name, 24)
            ));
        }
        if !self.note.is_empty() {
            lines.push(format!("{pad}  note: {}", self.note));
        }
        for child in &self.children {
            lines.push(child.format_text(indent + 1));
        }
        lines.join("\n")
    }
}

/// Python's `f"{text:<width}"`: pad to `width` characters, never truncate.
fn pad_right(text: &str, width: usize) -> String {
    let count = text.chars().count();
    if count >= width {
        text.to_string()
    } else {
        format!("{text}{}", " ".repeat(width - count))
    }
}

/// `bytes.hex(" ").upper()`.
pub fn hex_spaced(raw: &[u8]) -> String {
    raw.iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

// ── field builders ───────────────────────────────────────────────────────────

/// Little-endian unsigned integer, zero-padded when the blob is truncated.
fn u(raw: &[u8], start: usize, size: usize) -> u64 {
    let mut value = 0u64;
    for index in 0..size {
        let byte = raw.get(start + index).copied().unwrap_or(0) as u64;
        value |= byte << (8 * index);
    }
    value
}

fn hexv(value: u64, size: usize) -> String {
    format!("0x{value:0width$X}", width = size * 2)
}

fn byte_field(name: &str, raw: &[u8], offset: usize, note: &str) -> DescriptorField {
    let value = u(raw, offset, 1);
    DescriptorField::new(
        name,
        value.to_string(),
        hexv(value, 1),
        1,
        offset as i64,
        note,
    )
}

fn word_field(name: &str, raw: &[u8], offset: usize, note: &str) -> DescriptorField {
    let value = u(raw, offset, 2);
    DescriptorField::new(
        name,
        value.to_string(),
        hexv(value, 2),
        2,
        offset as i64,
        note,
    )
}

fn class_field(name: &str, raw: &[u8], offset: usize, class_code: u64) -> DescriptorField {
    let value = u(raw, offset, 1);
    DescriptorField::new(
        name,
        value.to_string(),
        hexv(value, 1),
        1,
        offset as i64,
        usb_subclass_name(class_code, value),
    )
}

/// A two-byte BCD version: the hex digits *are* the decimal digits, so this formats
/// rather than converts.
fn bcd_field(name: &str, raw: &[u8], offset: usize) -> DescriptorField {
    let value = u(raw, offset, 2);
    let digits = format!("{value:04X}");
    let major = digits[..2].trim_start_matches('0');
    let display = format!(
        "{}.{}",
        if major.is_empty() { "0" } else { major },
        &digits[2..]
    );
    DescriptorField::new(
        name,
        display.clone(),
        hexv(value, 2),
        2,
        offset as i64,
        format!("BCD {display}"),
    )
}

fn header_fields(raw: &[u8]) -> Vec<DescriptorField> {
    let type_code = u(raw, 1, 1);
    vec![
        byte_field("bLength", raw, 0, ""),
        DescriptorField::new(
            "bDescriptorType",
            type_code.to_string(),
            hexv(type_code, 1),
            1,
            1,
            type_name(type_code as u8).unwrap_or("Unknown"),
        ),
    ]
}

// ── per-type decoders ────────────────────────────────────────────────────────

fn device_fields(raw: &[u8]) -> Vec<DescriptorField> {
    let device_class = u(raw, 4, 1);
    let mut fields = header_fields(raw);
    fields.extend([
        bcd_field("bcdUSB", raw, 2),
        DescriptorField::new(
            "bDeviceClass",
            device_class.to_string(),
            hexv(device_class, 1),
            1,
            4,
            usb_class_name(device_class),
        ),
        class_field("bDeviceSubClass", raw, 5, device_class),
        byte_field("bDeviceProtocol", raw, 6, ""),
        byte_field("bMaxPacketSize0", raw, 7, "bytes"),
        word_field("idVendor", raw, 8, "Vendor ID"),
        word_field("idProduct", raw, 10, "Product ID"),
        bcd_field("bcdDevice", raw, 12),
        byte_field("iManufacturer", raw, 14, "string descriptor index"),
        byte_field("iProduct", raw, 15, "string descriptor index"),
        byte_field("iSerialNumber", raw, 16, "string descriptor index"),
        byte_field("bNumConfigurations", raw, 17, ""),
    ]);
    fields
}

fn config_fields(raw: &[u8]) -> Vec<DescriptorField> {
    let attributes = u(raw, 7, 1);
    let mut traits: Vec<&str> = Vec::new();
    if attributes & 0x40 != 0 {
        traits.push("self-powered");
    }
    if attributes & 0x20 != 0 {
        traits.push("remote wakeup");
    }
    if traits.is_empty() {
        traits.push("bus-powered, no remote wakeup");
    }
    let power = u(raw, 8, 1);
    let mut fields = header_fields(raw);
    fields.extend([
        word_field("wTotalLength", raw, 2, "bytes including nested descriptors"),
        byte_field("bNumInterfaces", raw, 4, ""),
        byte_field("bConfigurationValue", raw, 5, ""),
        byte_field("iConfiguration", raw, 6, "string descriptor index"),
        DescriptorField::new(
            "bmAttributes",
            attributes.to_string(),
            hexv(attributes, 1),
            1,
            7,
            traits.join(", "),
        ),
        DescriptorField::new(
            "bMaxPower",
            (power * 2).to_string(),
            hexv(power, 1),
            1,
            8,
            format!("{power} x 2mA = {}mA", power * 2),
        ),
    ]);
    fields
}

fn interface_fields(raw: &[u8]) -> Vec<DescriptorField> {
    let class_code = u(raw, 5, 1);
    let mut fields = header_fields(raw);
    fields.extend([
        byte_field("bInterfaceNumber", raw, 2, ""),
        byte_field("bAlternateSetting", raw, 3, ""),
        byte_field("bNumEndpoints", raw, 4, ""),
        DescriptorField::new(
            "bInterfaceClass",
            class_code.to_string(),
            hexv(class_code, 1),
            1,
            5,
            usb_class_name(class_code),
        ),
        class_field("bInterfaceSubClass", raw, 6, class_code),
        byte_field("bInterfaceProtocol", raw, 7, ""),
        byte_field("iInterface", raw, 8, "string descriptor index"),
    ]);
    fields
}

fn endpoint_fields(raw: &[u8]) -> Vec<DescriptorField> {
    let address = u(raw, 2, 1);
    let attributes = u(raw, 3, 1);
    let max_packet = u(raw, 4, 2);
    let direction = if address & 0x80 != 0 {
        "IN (device to host)"
    } else {
        "OUT (host to device)"
    };
    let kind = transfer_type(attributes);
    let mut notes = vec![format!("{direction}, endpoint {}", address & 0x0F)];
    if kind == "Isochronous" {
        notes.push(
            match (attributes >> 2) & 0x03 {
                0 => "None",
                1 => "Asynchronous",
                2 => "Adaptive",
                _ => "Synchronous",
            }
            .to_string(),
        );
        notes.push(
            match (attributes >> 4) & 0x03 {
                0 => "Data endpoint",
                1 => "Feedback endpoint",
                2 => "Implicit feedback data endpoint",
                _ => "Reserved",
            }
            .to_string(),
        );
    }
    let interval_note = if kind == "Isochronous" || kind == "Interrupt" {
        "frames at full speed, 2^(n-1) microframes at high speed"
    } else {
        "not used for this transfer type"
    };
    let mut fields = header_fields(raw);
    fields.extend([
        DescriptorField::new(
            "bEndpointAddress",
            hexv(address, 1),
            hexv(address, 1),
            1,
            2,
            notes.join(", "),
        ),
        DescriptorField::new(
            "bmAttributes",
            hexv(attributes, 1),
            hexv(attributes, 1),
            1,
            3,
            kind,
        ),
        DescriptorField::new(
            "wMaxPacketSize",
            (max_packet & 0x07FF).to_string(),
            hexv(max_packet, 2),
            2,
            4,
            format!("{} bytes", max_packet & 0x07FF),
        ),
        byte_field("bInterval", raw, 6, interval_note),
    ]);
    fields
}

fn interface_association_fields(raw: &[u8]) -> Vec<DescriptorField> {
    let class_code = u(raw, 4, 1);
    let mut fields = header_fields(raw);
    fields.extend([
        byte_field("bFirstInterface", raw, 2, ""),
        byte_field("bInterfaceCount", raw, 3, ""),
        DescriptorField::new(
            "bFunctionClass",
            class_code.to_string(),
            hexv(class_code, 1),
            1,
            4,
            usb_class_name(class_code),
        ),
        class_field("bFunctionSubClass", raw, 5, class_code),
        byte_field("bFunctionProtocol", raw, 6, ""),
        byte_field("iFunction", raw, 7, "string descriptor index"),
    ]);
    fields
}

fn bos_fields(raw: &[u8]) -> Vec<DescriptorField> {
    let mut fields = header_fields(raw);
    fields.extend([
        word_field("wTotalLength", raw, 2, ""),
        byte_field("bNumDeviceCaps", raw, 4, ""),
    ]);
    fields
}

fn device_capability_name(cap_type: u64) -> &'static str {
    match cap_type {
        0x01 => "USB 2.0 Extension",
        0x02 => "SuperSpeed Device Capability",
        0x03 => "Container ID",
        0x04 => "Platform Capability",
        0x05 => "Power Delivery Capability",
        0x06 => "Battery Info Capability",
        0x0A => "SuperSpeedPlus Device Capability",
        _ => "Unknown",
    }
}

fn device_capability_fields(raw: &[u8]) -> Vec<DescriptorField> {
    let cap_type = u(raw, 2, 1);
    let mut fields = header_fields(raw);
    fields.push(DescriptorField::new(
        "bDevCapabilityType",
        cap_type.to_string(),
        hexv(cap_type, 1),
        1,
        2,
        device_capability_name(cap_type),
    ));
    match cap_type {
        0x01 => {
            let attributes = u(raw, 3, 4);
            let note = if attributes & 0x02 != 0 {
                "LPM supported"
            } else {
                "LPM not supported"
            };
            fields.push(DescriptorField::new(
                "bmAttributes",
                hexv(attributes, 4),
                hexv(attributes, 4),
                4,
                3,
                note,
            ));
        }
        0x02 => {
            let speed = u(raw, 3, 4);
            let speeds = decode_ss_speeds(speed);
            let note = if speeds.is_empty() {
                "no speeds advertised".to_string()
            } else {
                speeds.join(", ")
            };
            fields.extend([
                DescriptorField::new("bmAttributes", hexv(speed, 4), hexv(speed, 4), 4, 3, note),
                byte_field("bFunctionalitySupport", raw, 7, ""),
                byte_field("bU1DevExitLat", raw, 8, "microseconds"),
                word_field("wU2DevExitLat", raw, 9, "microseconds"),
            ]);
        }
        0x03 => {
            let slice = slice_from(raw, 3, 19);
            fields.push(DescriptorField::new(
                "ContainerID",
                uuid(slice),
                "",
                16,
                3,
                "",
            ));
        }
        _ => {
            fields.push(DescriptorField::new(
                "bData",
                hex_spaced(slice_from(raw, 3, raw.len())),
                "",
                raw.len() as i64 - 3,
                3,
                "",
            ));
        }
    }
    fields
}

fn slice_from(raw: &[u8], start: usize, end: usize) -> &[u8] {
    let end = end.min(raw.len());
    if start >= end {
        &[]
    } else {
        &raw[start..end]
    }
}

fn decode_ss_speeds(mask: u64) -> Vec<&'static str> {
    let names = [
        "SuperSpeed (5 Gbps)",
        "SuperSpeedPlus (10 Gbps)",
        "SuperSpeedPlus (20 Gbps)",
    ];
    names
        .iter()
        .enumerate()
        .filter(|(bit, _)| mask & (1 << bit) != 0)
        .map(|(_, name)| *name)
        .collect()
}

fn uuid(raw: &[u8]) -> String {
    let text: String = raw.iter().map(|byte| format!("{byte:02x}")).collect();
    if raw.len() < 16 {
        return text.to_uppercase();
    }
    format!(
        "{}-{}-{}-{}-{}",
        &text[0..8],
        &text[8..12],
        &text[12..16],
        &text[16..20],
        &text[20..32]
    )
    .to_uppercase()
}

fn ss_endpoint_companion_fields(raw: &[u8]) -> Vec<DescriptorField> {
    let attributes = u(raw, 3, 1);
    let mut fields = header_fields(raw);
    fields.extend([
        byte_field("bMaxBurst", raw, 2, ""),
        DescriptorField::new(
            "bmAttributes",
            hexv(attributes, 1),
            hexv(attributes, 1),
            1,
            3,
            if attributes & 0x1F != 0 {
                "max streams"
            } else {
                "no streams"
            },
        ),
        word_field("wBytesPerInterval", raw, 4, ""),
    ]);
    fields
}

fn hub_fields(raw: &[u8]) -> Vec<DescriptorField> {
    let ports = u(raw, 2, 1);
    let characteristics = u(raw, 3, 2);
    let power_on = u(raw, 5, 1);
    let current = u(raw, 6, 1);
    let switching = match characteristics & 0x03 {
        0x00 => "Ganged power switching",
        0x01 => "Individual port power switching",
        _ => "",
    };
    let mut fields = header_fields(raw);
    fields.extend([
        DescriptorField::new("bNbrPorts", ports.to_string(), hexv(ports, 1), 1, 2, ""),
        DescriptorField::new(
            "wHubCharacteristics",
            hexv(characteristics, 2),
            hexv(characteristics, 2),
            2,
            3,
            switching,
        ),
        DescriptorField::new(
            "bPwrOn2PwrGood",
            (power_on * 2).to_string(),
            hexv(power_on, 1),
            1,
            5,
            format!("{power_on} x 2ms"),
        ),
        DescriptorField::new(
            "bHubContrCurrent",
            current.to_string(),
            hexv(current, 1),
            1,
            6,
            "mA",
        ),
    ]);
    if raw.len() >= 9 {
        fields.push(DescriptorField::new(
            "DeviceRemovable",
            hexv(u(raw, 7, 1), 1),
            "",
            1,
            7,
            "",
        ));
    }
    if raw.len() >= 10 {
        fields.push(DescriptorField::new(
            "PortPwrCtrlMask",
            hexv(u(raw, 8, 1), 1),
            "",
            1,
            8,
            "",
        ));
    }
    fields
}

fn hid_fields(raw: &[u8]) -> Vec<DescriptorField> {
    let mut fields = header_fields(raw);
    fields.push(bcd_field("bcdHID", raw, 2));
    fields.extend([
        byte_field("bCountryCode", raw, 4, ""),
        byte_field("bNumDescriptors", raw, 5, ""),
    ]);
    let count = u(raw, 5, 1) as usize;
    for index in 0..count {
        let base = 6 + index * 3;
        if base + 3 > raw.len() {
            break;
        }
        let report_type = u(raw, base, 1);
        let length = u(raw, base + 1, 2);
        fields.push(DescriptorField::new(
            format!("bDescriptorType[{index}]"),
            report_type.to_string(),
            hexv(report_type, 1),
            1,
            base as i64,
            type_name(report_type as u8).unwrap_or("Unknown"),
        ));
        fields.push(DescriptorField::new(
            format!("wDescriptorLength[{index}]"),
            length.to_string(),
            hexv(length, 2),
            2,
            base as i64 + 1,
            "bytes",
        ));
    }
    fields
}

fn cdc_subtype_name(subtype: u64) -> &'static str {
    match subtype {
        0x00 => "Header Functional Descriptor",
        0x01 => "Call Management Functional Descriptor",
        0x02 => "Abstract Control Management Functional Descriptor",
        0x03 => "Direct Line Management Functional Descriptor",
        0x04 => "Telephone Ringer Functional Descriptor",
        0x05 => "Telephone Call and Line State Reporting Capabilities",
        0x06 => "Union Functional Descriptor",
        0x07 => "Country Selection Functional Descriptor",
        0x08 => "Telephone Operational Modes Functional Descriptor",
        0x09 => "USB Terminal",
        0x0A => "Network Channel Terminal",
        0x0B => "Protocol Unit",
        0x0C => "Extension Unit",
        0x0D => "Multi-Channel Management Functional Descriptor",
        0x0E => "CAPI Control Management Functional Descriptor",
        0x0F => "Ethernet Networking Functional Descriptor",
        0x10 => "ATM Networking Functional Descriptor",
        0x11 => "Wireless Handset Control Model Functional Descriptor",
        0x12 => "Mobile Direct Line Model Functional Descriptor",
        0x13 => "MDLM Detail Functional Descriptor",
        0x14 => "Device Management Model Functional Descriptor",
        0x15 => "OBEX Functional Descriptor",
        0x16 => "Command Set Functional Descriptor",
        0x17 => "Command Set Detail Functional Descriptor",
        0x18 => "Telephone Control Model Functional Descriptor",
        0x19 => "OBEX Service Identifier Functional Descriptor",
        0x1A => "NCM Functional Descriptor",
        _ => "Unknown",
    }
}

fn cdc_fields(raw: &[u8], endpoint: bool) -> Vec<DescriptorField> {
    let mut fields = header_fields(raw);
    if endpoint {
        let attributes = u(raw, 2, 1);
        let note = if attributes != 0 {
            "connection handover"
        } else {
            "none"
        };
        fields.push(DescriptorField::new(
            "bmAttributes",
            hexv(attributes, 1),
            hexv(attributes, 1),
            1,
            2,
            note,
        ));
        return fields;
    }

    let subtype = u(raw, 2, 1);
    fields.push(DescriptorField::new(
        "bDescriptorSubtype",
        subtype.to_string(),
        hexv(subtype, 1),
        1,
        2,
        cdc_subtype_name(subtype),
    ));
    match subtype {
        0x00 => fields.push(bcd_field("bcdCDC", raw, 3)),
        0x01 => {
            let capabilities = u(raw, 3, 1);
            let mut traits = Vec::new();
            if capabilities & 0x01 != 0 {
                traits.push("handles call management");
            }
            if capabilities & 0x02 != 0 {
                traits.push("call management over data class interface");
            }
            let note = if traits.is_empty() {
                "no call management".to_string()
            } else {
                traits.join(", ")
            };
            fields.extend([
                DescriptorField::new(
                    "bmCapabilities",
                    hexv(capabilities, 1),
                    hexv(capabilities, 1),
                    1,
                    3,
                    note,
                ),
                byte_field("bDataInterface", raw, 4, "data class interface number"),
            ]);
        }
        0x02 => {
            let capabilities = u(raw, 3, 1);
            let mut traits = Vec::new();
            if capabilities & 0x02 != 0 {
                traits.push("line coding/control");
            }
            if capabilities & 0x04 != 0 {
                traits.push("send break");
            }
            if capabilities & 0x08 != 0 {
                traits.push("network connection notification");
            }
            let note = if traits.is_empty() {
                "none".to_string()
            } else {
                traits.join(", ")
            };
            fields.push(DescriptorField::new(
                "bmCapabilities",
                hexv(capabilities, 1),
                hexv(capabilities, 1),
                1,
                3,
                note,
            ));
        }
        0x06 => {
            fields.push(byte_field(
                "bControlInterface",
                raw,
                3,
                "control interface number",
            ));
            for (index, number) in slice_from(raw, 4, raw.len()).iter().enumerate() {
                let number = *number as u64;
                fields.push(DescriptorField::new(
                    format!("bSubordinateInterface[{index}]"),
                    number.to_string(),
                    hexv(number, 1),
                    1,
                    4 + index as i64,
                    format!("interface {number}"),
                ));
            }
        }
        0x0F => {
            fields.extend([
                byte_field("iMACAddress", raw, 3, "string descriptor index"),
                DescriptorField::new("bmEthernetStatistics", hexv(u(raw, 4, 4), 4), "", 4, 4, ""),
                word_field("wMaxSegmentSize", raw, 8, ""),
                word_field("wNumberMCFilters", raw, 10, ""),
                byte_field("bNumberPowerFilters", raw, 12, ""),
            ]);
        }
        _ => {
            if raw.len() > 3 {
                fields.push(DescriptorField::new(
                    "bData",
                    hex_spaced(&raw[3..]),
                    "",
                    raw.len() as i64 - 3,
                    3,
                    "",
                ));
            }
        }
    }
    fields
}

fn langid_name(lang: u64) -> &'static str {
    match lang {
        0x0409 => "English (United States)",
        0x0804 => "Chinese (Simplified)",
        0x0404 => "Chinese (Traditional)",
        0x0407 => "German",
        0x040C => "French",
        0x0411 => "Japanese",
        0x0412 => "Korean",
        _ => "unknown language",
    }
}

fn string_fields(raw: &[u8]) -> Vec<DescriptorField> {
    let mut fields = header_fields(raw);
    if raw.len() < 3 {
        return fields;
    }
    if u(raw, 0, 1) >= 4 {
        let lang = u(raw, 2, 2);
        fields.push(DescriptorField::new(
            "wLANGID[0]",
            hexv(lang, 2),
            hexv(lang, 2),
            2,
            2,
            langid_name(lang),
        ));
        let payload = slice_from(raw, 4, raw.len());
        fields.push(DescriptorField::new(
            "bString",
            decode_utf16(payload),
            "",
            payload.len() as i64,
            4,
            "",
        ));
    } else {
        let payload = &raw[2..];
        fields.push(DescriptorField::new(
            "bString",
            decode_utf16(payload),
            "",
            payload.len() as i64,
            2,
            "",
        ));
    }
    fields
}

/// `payload.decode("utf-16-le", errors="replace").strip("\x00")`.
fn decode_utf16(payload: &[u8]) -> String {
    let units = (0..payload.len() / 2)
        .map(|index| u16::from_le_bytes([payload[2 * index], payload[2 * index + 1]]));
    let mut text: String = char::decode_utf16(units)
        .map(|item| item.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    if payload.len() % 2 == 1 {
        text.push(char::REPLACEMENT_CHARACTER);
    }
    text.trim_matches('\0').to_string()
}

fn decode_fields(type_code: u8, raw: &[u8]) -> Option<Vec<DescriptorField>> {
    Some(match type_code {
        DEVICE => device_fields(raw),
        CONFIG => config_fields(raw),
        STRING => string_fields(raw),
        INTERFACE => interface_fields(raw),
        ENDPOINT => endpoint_fields(raw),
        INTERFACE_ASSOCIATION => interface_association_fields(raw),
        BOS => bos_fields(raw),
        DEVICE_CAPABILITY => device_capability_fields(raw),
        SS_ENDPOINT_COMPANION => ss_endpoint_companion_fields(raw),
        HUB | SS_HUB => hub_fields(raw),
        HID => hid_fields(raw),
        CS_INTERFACE => cdc_fields(raw, false),
        CS_ENDPOINT => cdc_fields(raw, true),
        _ => return None,
    })
}

// ── parsing ──────────────────────────────────────────────────────────────────

fn decode_one(blob: &[u8], offset: usize) -> UsbDescriptor {
    let length = blob[offset] as usize;
    let type_code = blob[offset + 1];
    let raw = slice_from(blob, offset, offset + length);
    let mut descriptor = UsbDescriptor {
        type_code,
        type_name: type_name(type_code)
            .map(str::to_string)
            .unwrap_or_else(|| format!("UNKNOWN (0x{type_code:02X})")),
        offset,
        length,
        raw_hex: hex_spaced(raw),
        fields: Vec::new(),
        children: Vec::new(),
        note: String::new(),
    };
    match decode_fields(type_code, raw) {
        Some(fields) => descriptor.fields = fields,
        None => {
            descriptor.fields = header_fields(raw);
            descriptor.note =
                format!("Descriptor type 0x{type_code:02X} is not decoded; raw bytes shown.");
        }
    }
    descriptor
}

/// A descriptor whose declared length runs past the end of the blob: fields whose
/// bytes all survived are kept, the rest are dropped and named in the note.
fn truncated_descriptor(
    partial: &[u8],
    offset: usize,
    declared: usize,
    available: usize,
) -> UsbDescriptor {
    let mut descriptor = decode_one(partial, 0);
    let fits = |item: &DescriptorField| item.offset + item.size <= available as i64;
    let dropped: Vec<String> = descriptor
        .fields
        .iter()
        .filter(|item| !fits(item))
        .map(|item| item.name.clone())
        .collect();
    descriptor.offset = offset;
    descriptor.length = declared;
    descriptor.raw_hex = hex_spaced(partial);
    descriptor.fields.retain(fits);
    let mut note =
        format!("Declared length {declared} exceeds the {available} bytes left in the blob.");
    if !dropped.is_empty() {
        note.push_str(&format!(
            " Fields not decoded, bytes missing: {}.",
            dropped.join(", ")
        ));
    }
    descriptor.note = note;
    descriptor
}

/// Parse a raw descriptor blob into a nested tree. Anything malformed ends the walk
/// rather than failing: a partial tree plus a note beats no tree.
pub fn parse_descriptors(blob: &[u8]) -> Vec<UsbDescriptor> {
    if blob.is_empty() {
        return Vec::new();
    }
    let mut flat = Vec::new();
    let mut offset = 0usize;
    while offset + 2 <= blob.len() {
        let length = blob[offset] as usize;
        if length < 2 {
            flat.push(UsbDescriptor {
                type_code: blob[offset + 1],
                type_name: "MALFORMED".to_string(),
                offset,
                length,
                raw_hex: hex_spaced(&blob[offset..]),
                fields: header_fields(&blob[offset..offset + 2]),
                children: Vec::new(),
                note: format!(
                    "bLength={length} is too small to contain a descriptor; stopped here."
                ),
            });
            break;
        }
        if offset + length > blob.len() {
            flat.push(truncated_descriptor(
                &blob[offset..],
                offset,
                length,
                blob.len() - offset,
            ));
            break;
        }
        flat.push(decode_one(blob, offset));
        offset += length;
    }
    nest(flat)
}

fn nest(flat: Vec<UsbDescriptor>) -> Vec<UsbDescriptor> {
    let mut top = Vec::new();
    let mut iter = flat.into_iter().peekable();
    while let Some(mut descriptor) = iter.next() {
        if descriptor.type_code == CONFIG {
            let mut following = Vec::new();
            while let Some(next) = iter.peek() {
                if next.type_code == DEVICE || next.type_code == CONFIG {
                    break;
                }
                following.push(iter.next().expect("peeked"));
            }
            descriptor.children = nest_interfaces(following);
        }
        top.push(descriptor);
    }
    top
}

fn nest_interfaces(flat: Vec<UsbDescriptor>) -> Vec<UsbDescriptor> {
    let mut out = Vec::new();
    let mut iter = flat.into_iter().peekable();
    while let Some(mut descriptor) = iter.next() {
        if descriptor.type_code == INTERFACE {
            let mut children = Vec::new();
            while let Some(next) = iter.peek() {
                if next.type_code == INTERFACE {
                    break;
                }
                children.push(iter.next().expect("peeked"));
            }
            descriptor.children = children;
        }
        out.push(descriptor);
    }
    out
}

/// Every descriptor in the tree, containers first, in blob order.
pub fn flatten(descriptors: &[UsbDescriptor]) -> Vec<&UsbDescriptor> {
    let mut out = Vec::new();
    for descriptor in descriptors {
        out.push(descriptor);
        out.extend(flatten(&descriptor.children));
    }
    out
}

pub fn find_descriptors(descriptors: &[UsbDescriptor], type_code: u8) -> Vec<&UsbDescriptor> {
    flatten(descriptors)
        .into_iter()
        .filter(|item| item.type_code == type_code)
        .collect()
}

/// The interface descriptors in a parsed blob, configuration wrapper or not.
pub fn interface_descriptors(descriptors: &[UsbDescriptor]) -> Vec<&UsbDescriptor> {
    find_descriptors(descriptors, INTERFACE)
}

pub fn endpoint_descriptors(interface: &UsbDescriptor) -> Vec<&UsbDescriptor> {
    interface
        .children
        .iter()
        .filter(|child| child.type_code == ENDPOINT)
        .collect()
}
