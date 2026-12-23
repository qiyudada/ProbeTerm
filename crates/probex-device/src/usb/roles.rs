//! Interface -> functional role, with the evidence that produced the label (port of
//! `src/usb/roles.py`).
//!
//! Every verdict carries its `basis` -- the observations a reader can check -- and a
//! `confidence`. Conflicting observations are all reported rather than reduced to
//! whichever one won. Evidence is ranked strongest first: the interface string
//! descriptor, the class triple, the bound driver, and last a per-module composition
//! table. With none of them the label says "unknown" and still lists what was seen.
//!
//! **This module never opens a serial port and never sends a probe.** Writing `AT`
//! to a port to see if it answers would be more certain and is exactly what must not
//! happen: opening a port can raise DTR and reset the module being diagnosed.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Map, Value};

use super::compositions::ModuleComposition;

// ── role kinds ───────────────────────────────────────────────────────────────

pub const AT: &str = "at";
pub const DEBUG: &str = "debug";
pub const DIAG: &str = "diag";
pub const NMEA: &str = "nmea";
pub const MODEM: &str = "modem";
pub const DATA: &str = "data";
pub const ETHERNET: &str = "ethernet";
pub const BRIDGE: &str = "bridge";
pub const CDC_ACM: &str = "cdc-acm";
pub const ADB: &str = "adb";
pub const BLUETOOTH: &str = "bluetooth";
pub const AUDIO: &str = "audio";
pub const STORAGE: &str = "storage";
pub const HID: &str = "hid";
pub const HUB: &str = "hub";
pub const VIDEO: &str = "video";
pub const PRINTER: &str = "printer";
pub const UNKNOWN: &str = "unknown";

pub const HIGH: &str = "high";
pub const MEDIUM: &str = "medium";
pub const LOW: &str = "low";

/// Label for "the driver proves this is a serial port, nothing says what for".
pub const VENDOR_SERIAL_LABEL: &str = "厂商自定义串口（功能未知）";

/// Roles that mean "a serial port someone could open".
pub const SERIAL_ROLES: [&str; 7] = [AT, DEBUG, DIAG, NMEA, MODEM, BRIDGE, CDC_ACM];

fn known_role_label(kind: &str) -> Option<&'static str> {
    Some(match kind {
        AT => "AT 命令口",
        DEBUG => "调试串口",
        DIAG => "诊断口（DM）",
        NMEA => "定位口（NMEA/GNSS）",
        MODEM => "拨号口（PPP/Modem）",
        DATA => "数据通道",
        ETHERNET => "网口",
        BRIDGE => "USB-UART 桥（通用串口）",
        CDC_ACM => "CDC-ACM 串口",
        ADB => "ADB 口",
        BLUETOOTH => "蓝牙口",
        AUDIO => "音频口",
        STORAGE => "存储",
        HID => "HID 设备",
        HUB => "集线器",
        VIDEO => "视频口",
        PRINTER => "打印机",
        UNKNOWN => "功能未知",
        _ => return None,
    })
}

pub fn role_label(kind: &str) -> &'static str {
    known_role_label(kind).unwrap_or("功能未知")
}

/// Single-character confidence for the text tree; unknown values pass through.
pub fn confidence_label(confidence: &str) -> String {
    match confidence {
        HIGH => "高".to_string(),
        MEDIUM => "中".to_string(),
        LOW => "低".to_string(),
        other => other.to_string(),
    }
}

// ── facts in, role out ───────────────────────────────────────────────────────

/// Everything observed about one interface, before any judgement is made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceFacts {
    pub interface_number: i64,
    pub class_code: i64,
    pub subclass: i64,
    pub protocol: i64,
    /// The function name observed for this interface, verbatim.
    pub interface_string: String,
    pub driver: String,
    /// What `interface_string` came from, named in the basis.
    pub string_source: String,
    /// Whether the device itself declared the string (vs. a driver/OS name).
    pub string_is_device_declared: bool,
}

impl InterfaceFacts {
    pub fn new(interface_number: i64) -> Self {
        Self {
            interface_number,
            class_code: 0,
            subclass: 0,
            protocol: 0,
            interface_string: String::new(),
            driver: String::new(),
            string_source: "iInterface".to_string(),
            string_is_device_declared: true,
        }
    }

    pub fn class(mut self, class_code: i64, subclass: i64, protocol: i64) -> Self {
        self.class_code = class_code;
        self.subclass = subclass;
        self.protocol = protocol;
        self
    }

    pub fn string(mut self, interface_string: impl Into<String>) -> Self {
        self.interface_string = interface_string.into();
        self
    }

    pub fn driver(mut self, driver: impl Into<String>) -> Self {
        self.driver = driver.into();
        self
    }

    pub fn class_triple(&self) -> String {
        format!(
            "{:02X}/{:02X}/{:02X}",
            self.class_code, self.subclass, self.protocol
        )
    }
}

/// A functional label plus the evidence that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceRole {
    pub kind: String,
    pub label: String,
    pub confidence: String,
    /// One line per observation, never trimmed to the winning evidence.
    pub basis: Vec<String>,
    pub note: String,
}

impl InterfaceRole {
    pub fn to_json(&self) -> Value {
        let mut payload = Map::new();
        payload.insert("kind".into(), json!(self.kind));
        payload.insert("label".into(), json!(self.label));
        payload.insert("confidence".into(), json!(self.confidence));
        payload.insert("basis".into(), json!(self.basis));
        if !self.note.is_empty() {
            payload.insert("note".into(), json!(self.note));
        }
        Value::Object(payload)
    }

    pub fn format_basis(&self) -> String {
        self.basis.join("; ")
    }
}

// ── evidence extraction ──────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Evidence {
    /// `None` when the observation constrains but does not determine.
    kind: Option<String>,
    confidence: &'static str,
    text: String,
    label: String,
    /// Whether this names a *standard* USB function, which a vendor class contradicts.
    standard_claim: bool,
}

struct StringRule {
    pattern: Regex,
    kind: &'static str,
    label: &'static str,
    standard_claim: bool,
}

/// Generic Windows names used for a module's debug UART. They are intentionally
/// anchored: unlike a bridge or controller name, the whole function name is just
/// "USB Serial" (optionally "USB Single Serial", "USB Serial Port", and a COM
/// suffix). Matching the bare words anywhere would also catch names such as
/// "USB-SERIAL CH343" and "USB Serial Controller", which are USB-UART bridges.
static DEBUG_SERIAL_NAME: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:^|\s)usb\s+(?:single\s+)?serial(?:\s+(?:port|device))?(?:\s*\(com\d+\))?\s*$",
    )
    .expect("valid debug serial name pattern")
});

/// Whether `name` is the generic Windows function name for a debug UART.
pub fn is_debug_serial_name(name: &str) -> bool {
    DEBUG_SERIAL_NAME.is_match(super::pyutil::py_strip(name))
}

/// Matched against the upper-cased iInterface string, first hit wins. Word
/// boundaries matter: `AT` sits inside `DATA`, `DM` inside `ADM`.
static STRING_RULES: Lazy<Vec<StringRule>> = Lazy::new(|| {
    let rule = |pattern: &str, kind, label, standard_claim| StringRule {
        pattern: Regex::new(pattern).expect("valid role pattern"),
        kind,
        label,
        standard_claim,
    };
    vec![
        rule(
            r"\bDIAG\b|\bDIAGNOSTIC\b|\bDM\b",
            DIAG,
            "诊断口（DM）",
            false,
        ),
        rule(
            r"\bNMEA\b|\bGNSS\b|\bGPS\b",
            NMEA,
            "定位口（NMEA/GNSS）",
            false,
        ),
        rule(
            r"\bAT\b|\bAT COMMAND\w*\b|\bAT PORT\b",
            AT,
            "AT 命令口",
            false,
        ),
        rule(
            r"\bMODEM\b|\bPPP\b|\bDUN\b",
            MODEM,
            "拨号口（PPP/Modem）",
            false,
        ),
        rule(r"\bADB\b", ADB, "ADB 口", false),
        rule(r"\bBLUETOOTH\b|\bBT\b", BLUETOOTH, "蓝牙口", false),
        rule(
            r"\bAUDIO\b|\bVOICE\b|\bPCM\b|\bHEADSET\b",
            AUDIO,
            "音频口",
            false,
        ),
        rule(r"\bSTORAGE\b|\bMASS\b|\bSCSI\b", STORAGE, "存储", true),
        rule(r"\bVIDEO\b|\bCAMERA\b", VIDEO, "视频口", true),
        rule(r"\bPRINTER\b", PRINTER, "打印机", true),
        rule(r"\bHID\b|\bKEYBOARD\b|\bMOUSE\b", HID, "HID 设备", true),
        rule(
            r"\bCDC ACM\b|\bACM DATA\b|\bCDC DATA\b",
            DATA,
            "CDC-ACM 数据通道",
            true,
        ),
        rule(
            r"\bRNDIS\b|\bNDIS\b|\bECM\b|\bNCM\b|USBNCM|\bMBIM\b|\bQMI\b|\bETHERNET\b|\bNETWORK\b|\bLAN\b",
            DATA,
            "数据通道",
            true,
        ),
        rule(r"\bDATA\b", DATA, "数据通道", false),
    ]
});

fn from_interface_string(facts: &InterfaceFacts) -> Option<Evidence> {
    let text = super::pyutil::py_strip(&facts.interface_string);
    if text.is_empty() {
        return None;
    }
    let upper = text.to_uppercase();
    let origin = if facts.string_is_device_declared {
        "设备自述的接口功能"
    } else {
        "由驱动或操作系统命名"
    };
    let confidence = if facts.string_is_device_declared {
        HIGH
    } else {
        MEDIUM
    };

    if is_debug_serial_name(text) {
        return Some(Evidence {
            kind: Some(DEBUG.to_string()),
            confidence,
            text: format!("{}=\"{text}\"（{origin}）", facts.string_source),
            label: role_label(DEBUG).to_string(),
            standard_claim: false,
        });
    }

    for rule in STRING_RULES.iter() {
        if rule.pattern.is_match(&upper) {
            return Some(Evidence {
                kind: Some(rule.kind.to_string()),
                confidence,
                text: format!("{}=\"{text}\"（{origin}）", facts.string_source),
                label: rule.label.to_string(),
                standard_claim: rule.standard_claim,
            });
        }
    }
    Some(Evidence {
        kind: None,
        confidence: LOW,
        text: format!(
            "{}=\"{text}\"（{origin}，未匹配到已知功能关键词）",
            facts.string_source
        ),
        label: String::new(),
        standard_claim: false,
    })
}

/// `((class, subclass, protocol), kind, description)`; `None` is a wildcard.
type ClassRule = ((i64, Option<i64>, Option<i64>), &'static str, &'static str);

/// Class triples that determine a role on their own.
const CLASS_RULES: [ClassRule; 9] = [
    ((0x09, None, None), HUB, "USB 集线器"),
    ((0x02, None, None), CDC_ACM, "CDC 通信接口"),
    ((0x0A, None, None), DATA, "CDC 数据接口"),
    ((0x08, None, None), STORAGE, "大容量存储"),
    ((0x03, None, None), HID, "人机接口设备"),
    ((0x01, None, None), AUDIO, "音频"),
    ((0x0E, None, None), VIDEO, "视频"),
    ((0x07, None, None), PRINTER, "打印机"),
    (
        (0xE0, Some(0x01), Some(0x01)),
        BLUETOOTH,
        "无线控制器，蓝牙",
    ),
];

fn from_class_triple(facts: &InterfaceFacts) -> Option<Evidence> {
    // These are common CDC-ACM control triples, but the class/protocol do not
    // prove that the port accepts AT commands. USB-UART bridges and vendor
    // drivers reuse the same triple, so keep the evidence without turning it
    // into a role. An explicit AT interface name still wins above this.
    if (facts.class_code == 0x02 && facts.subclass == 0x02 && facts.protocol == 0x01)
        || (facts.class_code == 0x02 && facts.subclass == 0x01 && facts.protocol == 0x00)
    {
        return Some(Evidence {
            kind: None,
            confidence: LOW,
            text: format!(
                "接口类别 {}（CDC-ACM 控制口；协议不足以单独判定 AT 命令，只确认是通信接口）",
                facts.class_triple()
            ),
            label: String::new(),
            standard_claim: false,
        });
    }
    for ((class_code, subclass, protocol), kind, description) in CLASS_RULES {
        if facts.class_code != class_code
            || subclass.is_some_and(|value| facts.subclass != value)
            || protocol.is_some_and(|value| facts.protocol != value)
        {
            continue;
        }
        return Some(Evidence {
            kind: Some(kind.to_string()),
            confidence: HIGH,
            text: format!("接口类别 {}（{description}）", facts.class_triple()),
            label: role_label(kind).to_string(),
            standard_claim: false,
        });
    }
    if facts.class_code == 0xFF {
        return Some(Evidence {
            kind: None,
            confidence: LOW,
            text: format!(
                "接口类别 {}（厂商自定义，未声明功能）",
                facts.class_triple()
            ),
            label: String::new(),
            standard_claim: false,
        });
    }
    None
}

/// Drivers that only ever bind a USB-to-UART bridge chip (Linux module names, then
/// the Windows service names for the same chips).
const BRIDGE_DRIVERS: &[&str] = &[
    "ftdi_sio",
    "cp210x",
    "ch341",
    "ch341-uart",
    "pl2303",
    "ti_usb_3410_5052",
    "mos7720",
    "mos7840",
    "digi_acceleport",
    "io_ti",
    "f81232",
    "spcp8x5",
    "ark3116",
    "belkin_sa",
    "keyspan",
    "keyspan_pda",
    "oti6858",
    "safe_serial",
    "whiteheat",
    "cypress_m8",
    "mct_u232",
    "navman",
    "kl5kusb105",
    "symbolserial",
    "visor",
    "ch343ser",
    "ch341ser",
    "ch34xser",
    "ftdibus",
    "ftdiport",
    "ftser2k",
    "ftd2xx",
    "silabser",
    "ser2pl",
    "ser2plm",
    "prolific",
];

/// Vendor-specific cellular module serial drivers: "a serial port", nothing more.
const VENDOR_SERIAL_DRIVERS: &[&str] = &["option", "qcserial", "usbserial", "sierra", "garmin_gps"];

const NETWORK_DRIVERS: &[&str] = &[
    "rndis_host",
    "cdc_ether",
    "qmi_wwan",
    "cdc_mbim",
    "cdc_ncm",
    "huawei_cdc_ncm",
    "cdc_subset",
    "ax88179_178a",
    "asix",
    "smsc75xx",
    "smsc95xx",
    "r8152",
    "rndis_wlan",
    "rndis",
    "usb8023",
    "usb8023x",
    "ncm",
    "huawei_enumerator",
    "usbncm",
    "wdi_ncm",
];

fn from_driver(facts: &InterfaceFacts) -> Option<Evidence> {
    // Lower-cased: Windows service names are not (`Rndis`), the tables are.
    let driver = super::pyutil::py_strip(&facts.driver).to_lowercase();
    if driver.is_empty() {
        return None;
    }
    let evidence = |kind: Option<&str>, confidence, text: String, label: &str| Evidence {
        kind: kind.map(str::to_string),
        confidence,
        text,
        label: label.to_string(),
        standard_claim: false,
    };
    let driver = driver.as_str();
    Some(if BRIDGE_DRIVERS.contains(&driver) {
        evidence(
            Some(BRIDGE),
            HIGH,
            format!("驱动 {driver}（USB-UART 桥芯片专用驱动，接口即通用串口）"),
            role_label(BRIDGE),
        )
    } else if driver == "cdc_acm" || driver == "usbser" {
        evidence(
            Some(CDC_ACM),
            HIGH,
            format!("驱动 {driver}（CDC-ACM 类驱动，通用串口）"),
            role_label(CDC_ACM),
        )
    } else if VENDOR_SERIAL_DRIVERS.contains(&driver) {
        evidence(
            None,
            LOW,
            format!("驱动 {driver}（厂商自定义串口驱动：确认是串口，但驱动未声明其功能）"),
            VENDOR_SERIAL_LABEL,
        )
    } else if NETWORK_DRIVERS.contains(&driver) {
        evidence(
            Some(ETHERNET),
            HIGH,
            format!("驱动 {driver}（网卡驱动）"),
            role_label(ETHERNET),
        )
    } else {
        evidence(None, LOW, format!("驱动 {driver}"), "")
    })
}

fn from_composition(
    facts: &InterfaceFacts,
    composition: Option<&ModuleComposition>,
) -> Option<Evidence> {
    let composition = composition?;
    let entry = composition.interfaces.get(&facts.interface_number)?;
    let kind = if known_role_label(&entry.role).is_some() {
        entry.role.as_str()
    } else {
        UNKNOWN
    };
    let label = if entry.label.is_empty() {
        role_label(kind).to_string()
    } else {
        entry.label.clone()
    };
    let source = if composition.source.is_empty() {
        String::new()
    } else {
        format!("，来源：{}", composition.source)
    };
    let mut text = format!(
        "接口组成表：{} 的接口 {} 记为 {label}（非描述符直接可得{source}）",
        composition.name, facts.interface_number
    );
    if !entry.note.is_empty() {
        text.push_str(&format!("；{}", entry.note));
    }
    Some(Evidence {
        kind: Some(kind.to_string()),
        confidence: MEDIUM,
        text,
        label,
        standard_claim: false,
    })
}

// ── the judgement ────────────────────────────────────────────────────────────

/// Label one interface, carrying every observation into the result. `composition`
/// only decides when the device and its descriptors leave the function open.
pub fn classify_interface(
    facts: &InterfaceFacts,
    composition: Option<&ModuleComposition>,
) -> InterfaceRole {
    let candidates = [
        from_interface_string(facts),
        from_class_triple(facts),
        from_driver(facts),
        from_composition(facts, composition),
    ];
    let evidence: Vec<&Evidence> = candidates.iter().flatten().collect();
    let winner = evidence.iter().find(|item| item.kind.is_some());

    let Some(winner) = winner else {
        return InterfaceRole {
            kind: UNKNOWN.to_string(),
            label: undetermined_label(facts).to_string(),
            confidence: LOW.to_string(),
            basis: basis_lines(facts, &evidence),
            note: "没有任何一方声明该接口的功能；以上为全部已观测到的证据。".to_string(),
        };
    };
    let kind = winner.kind.clone().unwrap_or_default();
    let determined = kind != UNKNOWN;
    InterfaceRole {
        label: if winner.label.is_empty() {
            role_label(&kind).to_string()
        } else {
            winner.label.clone()
        },
        // An "unknown" verdict stays low no matter how certain the evidence behind it.
        confidence: if determined { winner.confidence } else { LOW }.to_string(),
        basis: basis_lines(facts, &evidence),
        note: conflict_note(facts, &candidates, determined),
        kind,
    }
}

fn undetermined_label(facts: &InterfaceFacts) -> &'static str {
    let driver = super::pyutil::py_strip(&facts.driver).to_lowercase();
    if VENDOR_SERIAL_DRIVERS.contains(&driver.as_str()) {
        VENDOR_SERIAL_LABEL
    } else {
        role_label(UNKNOWN)
    }
}

fn basis_lines(facts: &InterfaceFacts, evidence: &[&Evidence]) -> Vec<String> {
    let mut lines = vec![format!("接口号 {}", facts.interface_number)];
    if facts.driver.is_empty() {
        lines.push("未绑定驱动（接口无驱动，因此也不会出现串口设备节点）".to_string());
    }
    lines.extend(evidence.iter().map(|item| item.text.clone()));
    lines
}

/// Say so when the device's own words disagree with its descriptors.
fn conflict_note(
    facts: &InterfaceFacts,
    candidates: &[Option<Evidence>; 4],
    determined: bool,
) -> String {
    let (string_evidence, class_evidence) = (&candidates[0], &candidates[1]);
    let mut notes: Vec<String> = Vec::new();

    match (string_evidence, class_evidence) {
        (Some(string), Some(class))
            if string.kind.is_some() && class.kind.is_some() && string.kind != class.kind =>
        {
            notes.push(format!(
                "证据不一致：接口字符串描述符指向「{}」，接口类别指向「{}」，两者都如实列出，未替用户取舍。",
                string.label, class.label
            ));
        }
        (Some(string), _) if string.standard_claim && facts.class_code == 0xFF => {
            notes.push(format!(
                "证据不一致：接口字符串描述符自称「{}」，那是标准 USB 功能，但接口类别是厂商自定义（{}），描述符本身并未承认该功能。",
                string.label,
                facts.class_triple()
            ));
        }
        _ => {}
    }

    if !determined
        && facts.class_code == 0xFF
        && super::pyutil::py_strip(&facts.interface_string).is_empty()
    {
        notes.push("该接口既无 iInterface 字符串、类别也是厂商自定义，只能靠组成表或实测判断，本条标签的把握有限。".to_string());
    }
    notes.join(" ")
}

/// The string-rule table as `(kind, label)` pairs, for tests and docs.
pub fn string_rule_kinds() -> Vec<(&'static str, &'static str)> {
    STRING_RULES
        .iter()
        .map(|rule| (rule.kind, rule.label))
        .collect()
}
