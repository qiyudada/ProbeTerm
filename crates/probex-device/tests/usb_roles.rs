//! Role identification and the composition table (port of `tests/test_usb_roles.py`
//! and `tests/test_usb_compositions.py`), pinned against the Python goldens.

mod usb_support;

mod usb_roles {
    use std::collections::BTreeMap;

    use probex_device::usb::compositions::{InterfaceComposition, ModuleComposition};
    use probex_device::usb::roles::{self as r, classify_interface, InterfaceFacts};
    use serde_json::Value;

    use super::usb_support::{assert_json_eq, fixture};

    fn golden_table(golden: &Value) -> ModuleComposition {
        let spec = &golden["composition"];
        let interfaces: BTreeMap<i64, InterfaceComposition> = spec["interfaces"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(number, entry)| {
                let entry: Vec<&str> = entry
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect();
                (
                    number.parse().unwrap(),
                    InterfaceComposition::new(entry[0], entry[1], entry[2]),
                )
            })
            .collect();
        ModuleComposition {
            vid_pid: spec["vid_pid"].as_str().unwrap().into(),
            name: spec["name"].as_str().unwrap().into(),
            interfaces,
            source: spec["source"].as_str().unwrap().into(),
        }
    }

    fn facts_from(value: &Value) -> InterfaceFacts {
        let int = |key: &str| value.get(key).and_then(Value::as_i64).unwrap_or(0);
        let mut facts = InterfaceFacts::new(int("interface_number"))
            .class(int("class_code"), int("subclass"), int("protocol"))
            .string(
                value
                    .get("interface_string")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            )
            .driver(value.get("driver").and_then(Value::as_str).unwrap_or(""));
        if let Some(source) = value.get("string_source").and_then(Value::as_str) {
            facts.string_source = source.into();
        }
        if let Some(declared) = value
            .get("string_is_device_declared")
            .and_then(Value::as_bool)
        {
            facts.string_is_device_declared = declared;
        }
        facts
    }

    #[test]
    fn every_golden_vector_classifies_like_python() {
        let golden = fixture("roles.golden.json");
        let table = golden_table(&golden);
        let vectors = golden["vectors"].as_array().unwrap();
        assert!(vectors.len() > 60);
        for vector in vectors {
            let composition = vector["composition"].as_bool().unwrap().then_some(&table);
            let role = classify_interface(&facts_from(&vector["facts"]), composition);
            assert_json_eq(
                &role.to_json(),
                &vector["role"],
                &format!("facts {}", vector["facts"]),
            );
        }
    }

    fn ec200a(number: i64, string: &str) -> InterfaceFacts {
        InterfaceFacts::new(number)
            .class(0xFF, 0, 0)
            .string(string)
            .driver("option")
    }

    #[test]
    fn the_device_string_decides_and_is_reported_verbatim() {
        let role = classify_interface(&ec200a(2, "Marvell DIAG"), None);
        assert_eq!(role.kind, r::DIAG);
        assert_eq!(role.confidence, r::HIGH);
        assert!(role.format_basis().contains("iInterface=\"Marvell DIAG\""));
        assert_eq!(role.note, "");
        assert_eq!(
            classify_interface(&ec200a(1, "CDC ACM Data"), None).kind,
            r::DATA
        );
    }

    #[test]
    fn unknown_stays_unknown_with_its_basis() {
        let role = classify_interface(
            &InterfaceFacts::new(3).class(0xFF, 0, 0).driver("option"),
            None,
        );
        assert_eq!(role.kind, r::UNKNOWN);
        assert_eq!(role.label, r::VENDOR_SERIAL_LABEL);
        assert_eq!(role.confidence, r::LOW);

        let bare = classify_interface(&InterfaceFacts::new(5).class(0xFF, 0, 0), None);
        assert_eq!(bare.label, r::role_label(r::UNKNOWN));
        assert!(bare.basis.iter().any(|line| line.contains("FF/00/00")));
        assert!(bare.basis.iter().any(|line| line.contains("未绑定驱动")));
        assert!(!bare.basis.is_empty());
    }

    #[test]
    fn the_composition_only_decides_when_nothing_else_does() {
        let table = ModuleComposition {
            vid_pid: "2c7c:6005".into(),
            name: "Quectel EC200A".into(),
            interfaces: BTreeMap::from([
                (
                    3,
                    InterfaceComposition::new(r::DIAG, "诊断口（DM）", "手册第 3 章"),
                ),
                (2, InterfaceComposition::new(r::NMEA, "定位口", "")),
            ]),
            source: "用户提供的模块手册 2026-09".into(),
        };
        let role = classify_interface(&ec200a(3, ""), Some(&table));
        assert_eq!(
            (role.kind.as_str(), role.confidence.as_str()),
            (r::DIAG, r::MEDIUM)
        );
        assert!(role.format_basis().contains("用户提供的模块手册 2026-09"));
        let device_wins = classify_interface(&ec200a(2, "Marvell DIAG"), Some(&table));
        assert_eq!(device_wins.kind, r::DIAG);
        assert_eq!(
            classify_interface(&ec200a(4, ""), Some(&table)).kind,
            r::UNKNOWN
        );
    }

    #[test]
    fn generic_usb_serial_names_are_debug_ports() {
        for name in [
            "USB Serial",
            "USB Serial Port",
            "USB Serial Device",
            "Quectel USB Single Serial",
        ] {
            let role = classify_interface(
                &InterfaceFacts::new(2)
                    .class(0x02, 0x02, 0x01)
                    .string(name)
                    .driver("usbser"),
                None,
            );
            assert_eq!(role.kind, r::DEBUG, "{name}");
            assert_eq!(role.label, r::role_label(r::DEBUG), "{name}");
            assert!(role.format_basis().contains(name), "{name}");
        }

        let windows = InterfaceFacts::new(2)
            .class(0x02, 0x02, 0x01)
            .string("USB Single Serial")
            .driver("usbser");
        let mut windows = windows;
        windows.string_source = "Windows 设备友好名".into();
        windows.string_is_device_declared = false;
        let role = classify_interface(&windows, None);
        assert_eq!(
            (role.kind.as_str(), role.confidence.as_str()),
            (r::DEBUG, r::MEDIUM)
        );
        assert!(role.format_basis().contains("协议不足以单独判定 AT 命令"));
    }

    #[test]
    fn serial_bridge_names_are_not_debug_ports() {
        for name in ["USB-SERIAL CH343", "USB Serial Controller"] {
            let role =
                classify_interface(&InterfaceFacts::new(0).class(0xFF, 0, 0).string(name), None);
            assert_ne!(role.kind, r::DEBUG, "{name}");
        }
    }

    #[test]
    fn cdc_control_class_alone_is_not_an_at_port() {
        let mut facts = InterfaceFacts::new(0)
            .class(0x02, 0x02, 0x01)
            .string("USB-Enhanced-SERIAL CH9102（USB Single Serial）")
            .driver("CH343SER_A64");
        facts.string_source = "Windows 设备友好名".into();
        facts.string_is_device_declared = false;
        let role = classify_interface(&facts, None);
        assert_eq!(role.kind, r::UNKNOWN);
        assert_eq!(role.label, r::role_label(r::UNKNOWN));
        assert_eq!(role.confidence, r::LOW);
        assert!(role.format_basis().contains("协议不足以单独判定 AT 命令"));
    }

    #[test]
    fn conflicts_are_reported_not_resolved() {
        let role = classify_interface(&ec200a(4, "CDC ACM Data"), None);
        assert!(role.note.contains("证据不一致"));
        let storage = InterfaceFacts::new(0)
            .class(0x08, 0x06, 0x50)
            .string("RNDIS Ethernet Data");
        assert!(classify_interface(&storage, None)
            .note
            .contains("证据不一致"));
    }

    #[test]
    fn every_kind_and_string_rule_has_a_label() {
        for kind in [
            r::AT,
            r::DEBUG,
            r::DIAG,
            r::NMEA,
            r::MODEM,
            r::DATA,
            r::ETHERNET,
            r::BRIDGE,
            r::CDC_ACM,
            r::ADB,
            r::UNKNOWN,
        ] {
            assert!(!r::role_label(kind).is_empty());
        }
        for (kind, label) in r::string_rule_kinds() {
            assert!(!r::role_label(kind).is_empty() || !label.is_empty());
        }
        assert_eq!(r::confidence_label("medium"), "中");
        assert_eq!(r::confidence_label("odd"), "odd");
    }

    #[test]
    fn role_identification_never_opens_a_port() {
        let source = include_str!("../src/usb/roles.rs");
        for forbidden in ["serialport::", "open_native", "SerialPort"] {
            assert!(!source.contains(forbidden), "{forbidden}");
        }
    }
}

mod usb_compositions {
    use probex_device::usb::compositions as c;
    use serde_json::json;

    use super::usb_support::scratch;

    fn write_table(dir: &std::path::Path, payload: &serde_json::Value) -> std::path::PathBuf {
        let path = dir.join("usb-compositions.json");
        std::fs::write(&path, payload.to_string()).unwrap();
        path
    }

    #[test]
    fn the_shipped_table_is_empty_and_lookup_misses_cleanly() {
        assert!(c::builtin_compositions().is_empty());
        assert!(c::lookup_composition(0x1234, 0x5678, Some(&c::CompositionTable::new())).is_none());
        assert_eq!(c::format_vid_pid(0x2C7C, 0x6005), "2c7c:6005");
        assert_eq!(c::format_vid_pid(1, 2), "0001:0002");
    }

    #[test]
    fn documented_and_shorthand_shapes() {
        let dir = scratch();
        let path = write_table(
            dir.path(),
            &json!({"2c7c:6005": {"name": "Quectel EC200A", "source": "模块手册 3.2 节", "interfaces": {
                "3": {"role": "diag", "label": "诊断口（DM）", "note": "ttyUSB2"}, "4": {"role": "at", "label": "AT 命令口"}}}}),
        );
        let table = c::load_compositions(None, Some(&path));
        let module = &table["2c7c:6005"];
        assert_eq!(module.source, "模块手册 3.2 节");
        assert_eq!(
            module.interfaces[&3],
            c::InterfaceComposition::new("diag", "诊断口（DM）", "ttyUSB2")
        );

        let path = write_table(
            dir.path(),
            &json!({"2c7c:6005": {"0": {"role": "data"}, "3": {"role": "diag"}}}),
        );
        let module = &c::load_compositions(None, Some(&path))["2c7c:6005"];
        assert_eq!(module.interfaces[&3].label, "diag");
        assert_eq!(module.name, "2c7c:6005");

        let path = write_table(
            dir.path(),
            &json!({"modules": {"2c7c:6005": {"3": {"role": "diag"}}}}),
        );
        assert!(c::load_compositions(None, Some(&path)).contains_key("2c7c:6005"));
    }

    #[test]
    fn the_workspace_file_overrides_builtin_entries_key_by_key() {
        let dir = scratch();
        let builtin = json!({
            "2c7c:6005": {"name": "builtin name", "3": {"role": "diag"}},
            "1a86:55d4": {"name": "kept", "0": {"role": "at"}},
        });
        let path = write_table(
            dir.path(),
            &json!({"2c7c:6005": {"name": "user name", "3": {"role": "at"}}}),
        );
        let table = c::load_compositions(builtin.as_object(), Some(&path));
        assert_eq!(table["2c7c:6005"].name, "user name");
        assert_eq!(table["2c7c:6005"].interfaces[&3].role, "at");
        assert_eq!(table["1a86:55d4"].name, "kept");
    }

    #[test]
    fn spellings_and_garbage() {
        let dir = scratch();
        let path = write_table(
            dir.path(),
            &json!({"0x2C7C:0x6005": {"3": {"role": "diag"}}, "1A86-55D4": {"0": {"role": "at"}}}),
        );
        let table = c::load_compositions(None, Some(&path));
        assert!(table.contains_key("2c7c:6005") && table.contains_key("1a86:55d4"));

        let broken = dir.path().join("broken.json");
        std::fs::write(&broken, "{ this is not json").unwrap();
        assert!(c::load_compositions(None, Some(&broken)).is_empty());
        let path = write_table(dir.path(), &json!([{"2c7c:6005": {}}]));
        assert!(c::load_compositions(None, Some(&path)).is_empty());
        let path = write_table(
            dir.path(),
            &json!({"2c7c:6005": {"name": "no interfaces"}, "1a86:55d4": {"0": {"label": "no role"}},
                    "067b:23a3": "not an object", "nonsense-key": {"0": {"role": "at"}}}),
        );
        assert!(c::load_compositions(None, Some(&path)).is_empty());
        assert!(c::load_compositions(None, Some(&dir.path().join("nope.json"))).is_empty());
    }
}
