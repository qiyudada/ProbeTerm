//! The Windows PnP backend against synthetic records (port of
//! `tests/test_usb_windows_backend.py` and the Windows half of `test_usb_tree.py`),
//! pinned against the Python goldens. Pure, so it runs on every platform.

mod usb_support;

mod usb_windows_backend {
    use probex_device::ports::enrich_serial_port;
    use probex_device::usb::backends::windows_pnp::{self as wp, HubPortFact, PnpItem};
    use probex_device::usb::compositions::CompositionTable;
    use probex_device::usb::model::{self as m, UsbTree};
    use probex_device::usb::tree::{port_usb_info, usb_device_summaries};
    use serde_json::{json, Value};

    use super::usb_support::{assert_json_eq, find_json, fixture};

    fn items(value: &Value) -> Vec<PnpItem> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_object().unwrap().clone())
            .collect()
    }

    fn win_tree(items: &[PnpItem]) -> UsbTree {
        let mut tree = wp::collect_tree_from(Ok(items.to_vec()));
        // Same composition table as the goldens: none.
        tree.hosts = wp::build_hosts_with(items, &CompositionTable::new());
        tree
    }

    fn ec200a() -> Vec<PnpItem> {
        items(&fixture("windows_pnp.golden.json")["items"]["ec200a"])
    }

    #[test]
    fn every_scenario_matches_python() {
        let golden = fixture("windows_pnp.golden.json");
        for (name, scenario) in golden["items"].as_object().unwrap() {
            let tree = win_tree(&items(scenario));
            let expected = &golden["trees"][name];
            let mut payload = tree.to_map(false);
            payload.insert("devices".into(), Value::Array(usb_device_summaries(&tree)));
            let outputs = json!({
                "full": tree.to_json(true),
                "payload": Value::Object(payload),
                "text": tree.format_text(false),
                "text_all_ports": tree.format_text(true),
            });
            let mut trimmed = expected.as_object().unwrap().clone();
            trimmed.remove("port_usb_info");
            trimmed.remove("find_node");
            assert_json_eq(&outputs, &Value::Object(trimmed), name);
            for (query, wanted) in expected["port_usb_info"].as_object().unwrap() {
                let actual = port_usb_info(query, &tree, std::path::Path::new("/sys"));
                assert_json_eq(
                    &actual.map(Value::Object).unwrap_or(Value::Null),
                    wanted,
                    &format!("{name} {query}"),
                );
            }
            for (query, wanted) in expected["find_node"].as_object().unwrap() {
                let actual = wp::find_node(&tree.hosts, query)
                    .map(|node| json!(node.id))
                    .unwrap_or(Value::Null);
                assert_eq!(&actual, wanted, "{name} find_node({query})");
            }
            for node in tree.walk() {
                assert_json_eq(
                    &node.to_json(true),
                    find_json(&expected["full"], &node.id).unwrap(),
                    &node.id,
                );
            }
        }
    }

    #[test]
    fn parsing_matches_python() {
        let golden = fixture("windows_pnp.golden.json");
        for (text, expected) in golden["parse"].as_object().unwrap() {
            let parsed: Vec<Value> = wp::parse_pnp_items(text)
                .into_iter()
                .map(Value::Object)
                .collect();
            assert_json_eq(&json!(parsed), expected, text);
        }
    }

    fn item(value: Value) -> PnpItem {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn identifier_fields() {
        let ec = ec200a();
        assert_eq!(wp::class_triple(&ec[3]), "FF/00/00");
        assert_eq!(
            wp::class_triple(&item(
                json!({"compatible_ids": "USB\\Class_00&SubClass_00&Prot_00"})
            )),
            ""
        );
        assert_eq!(
            wp::class_triple(&item(json!({"compatible_ids": "USB\\Class_FF"}))),
            "FF/??/??"
        );
        assert_eq!(wp::interface_number(&ec[3]), Some(2));
        assert_eq!(wp::interface_number(&ec[1]), None);
        assert_eq!(wp::com_port(&ec[3]), "COM5");
        assert_eq!(
            wp::com_port(&item(
                json!({"friendly": "Prolific USB-to-Serial Comm Port (com3)"})
            )),
            "COM3"
        );
        assert_eq!(wp::com_port(&ec[1]), "");
        assert_eq!(wp::display_name(&ec[3]), "Quectel USB AT Port");
        assert!(wp::is_hub(&ec[0]));
        assert!(wp::is_hub(&item(
            json!({"compatible_ids": "USB\\Class_09&SubClass_00&Prot_01"})
        )));
        assert!(!wp::is_hub(&ec[1]) && !wp::is_hub(&ec[3]));
    }

    #[test]
    fn parentage() {
        let ec = ec200a();
        assert_eq!(
            wp::parent_id(&ec[3]),
            "USB\\VID_2C7C&PID_6005\\0123456789ABCDEF"
        );
        let detached =
            item(json!({"instance_id": "USB\\VID_2C7C&PID_6005&MI_02\\6&1b2c3d4&0&0002"}));
        assert_eq!(
            wp::parent_id(&detached),
            "USB\\VID_2C7C&PID_6005\\6&1b2c3d4&0&0002"
        );
        let with_rev =
            item(json!({"instance_id": "USB\\VID_2C7C&PID_6005&REV_0318&MI_04\\SERIAL"}));
        assert_eq!(wp::parent_id(&with_rev), "USB\\VID_2C7C&PID_6005\\SERIAL");
        assert_eq!(
            wp::parent_id(&item(
                json!({"instance_id": "USB\\ROOT_HUB30\\4&2f0b0a3&0&0"})
            )),
            ""
        );
    }

    #[test]
    fn topology_and_roles() {
        let hosts = wp::build_hosts_with(&ec200a(), &CompositionTable::new());
        assert_eq!(hosts.len(), 1);
        let hub = &hosts[0];
        assert_eq!(hub.label, "USB Root Hub (USB 3.0)");
        assert_eq!(hub.tty, ["COM5", "COM6"]);
        assert!(!hub.is_serial());
        let composite = &hub.children[0];
        let numbers: Vec<Option<i64>> = composite
            .children
            .iter()
            .map(|c| c.interface_number)
            .collect();
        assert_eq!(numbers, [Some(0), Some(2), Some(3)]);
        let ports: Vec<Option<i64>> = composite.children.iter().map(|c| c.port_number).collect();
        assert_eq!(ports, [Some(4); 3]);
        let at = &composite.children[1];
        assert_eq!(at.label, "Quectel USB AT Port");
        assert_eq!(
            (at.roles[0].kind.as_str(), at.roles[0].confidence.as_str()),
            ("at", "medium")
        );
        assert!(at.roles[0]
            .basis
            .iter()
            .any(|line| line.contains("Windows 设备友好名")));
        assert!(at.roles[0]
            .basis
            .iter()
            .any(|line| line.contains("由驱动或操作系统命名")));
        assert!(hosts
            .iter()
            .flat_map(|host| host.walk())
            .all(|node| node.descriptors.is_empty()));
        assert_eq!(wp::find_node(&hosts, "COM5").unwrap().kind, m::INTERFACE);
    }

    /// The shape a real Windows machine reports: parent ids in a different case
    /// from instance ids, a USBHUB3 hub without `Class_09`, a controller above the
    /// root hub and a composite function without an `MI_` suffix.
    #[test]
    fn real_machine_shape_nests_into_a_tree() {
        let records = items(&json!([
            {"instance_id": "PCI\\VEN_8086&DEV_51ED\\3&11583659&0&A0", "host_controller": true,
             "friendly": "Intel(R) USB 3.20 可扩展主机控制器",
             "device_desc": "符合 USB xHCI 的主机控制器"},
            {"instance_id": "USB\\ROOT_HUB30\\4&2F0B0A3&0&0", "friendly": "USB 根集线器(USB 3.0)",
             "service": "USBHUB3", "parent": "PCI\\VEN_8086&DEV_51ED\\3&11583659&0&a0"},
            {"instance_id": "USB\\VID_05E3&PID_0610\\5&E8DD70A&0&9", "bus_reported": "USB2.1 Hub",
             "manufacturer": "GenesysLogic", "service": "USBHUB3",
             "compatible_ids": "USB\\USB20_HUB",
             "parent": "USB\\ROOT_HUB30\\4&2f0b0a3&0&0"},
            {"instance_id": "USB\\VID_1A86&PID_55D3\\6&EFA308C&0&2", "port_name": "COM230",
             "friendly": "USB-Enhanced-SERIAL CH343 (COM230)", "service": "CH343SER_A64",
             "manufacturer": "wsh.cn",
             "compatible_ids": "USB\\Class_02&SubClass_02&Prot_01",
             "parent": "USB\\VID_05E3&PID_0610\\5&e8dd70a&0&9"},
            {"instance_id": "USB\\VID_2C7C&PID_0900\\8&85043896&0&1",
             "friendly": "USB Composite Device", "bus_reported": "RG620UA-EU", "service": "usbccgp",
             "parent": "USB\\VID_05E3&PID_0610\\5&e8dd70a&0&9"},
            {"instance_id": "USB\\VID_2C7C&SUBCLASS_0D&PROT_00\\9&14E3A127&0&0000",
             "friendly": "UsbNcm Host Device #14", "service": "UsbNcm",
             "parent": "USB\\VID_2C7C&PID_0900\\8&85043896&0&1"},
        ]));
        let tree = win_tree(&records);
        assert_eq!(tree.hosts.len(), 1);
        let host = &tree.hosts[0];
        assert_eq!(host.kind, m::HOST);
        assert_eq!(
            host.label,
            "Intel(R) USB 3.20 可扩展主机控制器 - 符合 USB xHCI 的主机控制器"
        );
        assert!(host.roles.is_empty());
        let root = &host.children[0];
        assert_eq!(
            (root.kind.as_str(), root.label.as_str()),
            (m::HUB, "USB 根集线器(USB 3.0)")
        );
        let hub = &root.children[0];
        assert_eq!(hub.kind, m::HUB);
        assert_eq!(hub.label, "GenesysLogic USB2.1 Hub");
        assert!(hub.roles.is_empty());
        assert_eq!(hub.children.len(), 2);
        assert_eq!(hub.children[0].tty, ["COM230"]);
        let adapter = &hub.children[0];
        assert_eq!(adapter.roles[0].kind, "unknown");
        assert_eq!(adapter.roles[0].label, "功能未知");
        assert_eq!(adapter.roles[0].confidence, "low");
        assert!(adapter.roles[0]
            .format_basis()
            .contains("协议不足以单独判定 AT 命令"));
        let mut listed =
            port_usb_info("COM230", &tree, std::path::Path::new("/sys")).expect("COM230 placement");
        listed.insert("device".into(), json!("COM230"));
        let normalized = enrich_serial_port(&Value::Object(listed));
        assert_eq!(normalized["role"], "serial");
        assert_eq!(normalized["roleLabel"], "UNKNOWN");
        assert_eq!(normalized["roleConfidence"], "low");
        let composite = &hub.children[1];
        assert_eq!(composite.label, "USB Composite Device（RG620UA-EU）");
        assert_eq!(composite.product, "RG620UA-EU");
        assert!(composite.roles.is_empty());
        assert_eq!(composite.children[0].kind, m::INTERFACE);
        assert_eq!(composite.children[0].roles[0].kind, "data");

        let devices = usb_device_summaries(&tree);
        let ids: Vec<&str> = devices.iter().map(|d| d["id"].as_str().unwrap()).collect();
        assert_eq!(
            ids,
            [
                "USB\\VID_1A86&PID_55D3\\6&EFA308C&0&2",
                "USB\\VID_2C7C&PID_0900\\8&85043896&0&1"
            ]
        );
        assert_eq!(devices[1]["status"], "no-serial");
        assert!(devices[1]["hint"].as_str().unwrap().contains("网络接口"));
        assert!(!tree.warnings.iter().any(|w| w.contains("没有集线器")));
    }

    #[test]
    fn composite_module_name_moves_from_functions_to_the_container() {
        let records = items(&json!([
            {"instance_id": "USB\\ROOT_HUB30\\4&2F0B0A3&0&0",
             "friendly": "USB Root Hub (USB 3.0)", "service": "USBHUB3"},
            {"instance_id": "USB\\VID_2C7C&PID_0900\\8&85043896&0&1",
             "friendly": "USB Composite Device", "service": "usbccgp", "manufacturer": "Anysmart",
             "parent": "USB\\ROOT_HUB30\\4&2f0b0a3&0&0"},
            {"instance_id": "USB\\VID_2C7C&PID_0900&MI_00\\8&85043896&0&0", "port_name": "COM41",
             "friendly": "Quectel USB DIAG Port（RG258UB-GL）", "service": "sprdvcom",
             "compatible_ids": "USB\\Class_FF&SubClass_00&Prot_00",
             "parent": "USB\\VID_2C7C&PID_0900\\8&85043896&0&1"},
            {"instance_id": "USB\\VID_2C7C&PID_0900&MI_02\\8&85043896&0&2", "port_name": "COM40",
             "friendly": "Quectel USB AT Port（RG258UB-GL）", "service": "sprdvcom",
             "compatible_ids": "USB\\Class_FF&SubClass_00&Prot_00",
             "parent": "USB\\VID_2C7C&PID_0900\\8&85043896&0&1"}
        ]));
        let tree = win_tree(&records);
        let composite = &tree.hosts[0].children[0];
        assert_eq!(
            composite.label,
            "Anysmart Quectel RG258UB-GL USB Composite Device"
        );
        assert_eq!(composite.product, "RG258UB-GL");
        for child in &composite.children {
            assert!(!child.label.contains("RG258UB-GL"), "{}", child.label);
            assert!(!child.product.contains("RG258UB-GL"), "{}", child.product);
        }

        let devices = usb_device_summaries(&tree);
        assert_eq!(devices[0]["label"], "RG258UB-GL");
        for iface in devices[0]["interfaces"].as_array().unwrap() {
            assert!(!iface["name"].as_str().unwrap_or("").contains("RG258UB-GL"));
        }
    }

    #[test]
    fn hub_ports_get_compact_paths_and_empty_rows() {
        let records = items(&json!([
            {"instance_id": "USB\\ROOT_HUB30\\4&2F0B0A3&0&0",
             "friendly": "USB Root Hub (USB 3.0)", "service": "USBHUB3", "bus_number": "0"},
            {"instance_id": "USB\\VID_1A86&PID_55D4\\SERIAL", "port_name": "COM229",
             "friendly": "USB-Enhanced-SERIAL CH9102", "service": "CH343SER_A64",
             "bus_number": "0", "location": "Port_#0001.Hub_#0001",
             "location_paths": "PCIROOT(0)#PCI(0100)#USBROOT(0)#USB(1)",
             "parent": "USB\\ROOT_HUB30\\4&2f0b0a3&0&0"}
        ]));
        let mut tree = win_tree(&records);
        let root_id = tree.hosts[0].id.clone();
        wp::apply_hub_port_facts(
            &mut tree,
            &[
                HubPortFact {
                    hub_id: root_id.clone(),
                    number: 1,
                    connected: true,
                    speed: "480".into(),
                },
                HubPortFact {
                    hub_id: root_id,
                    number: 2,
                    connected: false,
                    speed: "5000".into(),
                },
            ],
        );

        let root = &tree.hosts[0];
        assert_eq!(root.usb_path, "usb1");
        assert_eq!(root.children.len(), 2);
        assert_eq!(root.children[0].kind, m::PORT);
        assert_eq!(root.children[0].usb_path, "1-1");
        assert_eq!(root.children[0].speed, "480");
        assert_eq!(
            root.children[0].children[0].label,
            "USB-Enhanced-SERIAL CH9102"
        );
        assert_eq!(root.children[1].usb_path, "1-2");
        assert_eq!(root.children[1].state, "empty");
        assert_eq!(root.children[1].speed, "5000");
        assert!(root.children[1].children.is_empty());
    }

    #[test]
    fn enumeration_failures_degrade_with_a_reason() {
        let failed = wp::collect_tree_from(Err("拒绝访问".into()));
        assert_eq!(failed.detail_level, m::DETAIL_TOPOLOGY);
        assert!(failed.hosts.is_empty() && !failed.warnings.is_empty());
        assert!(failed.detail_note.contains("拒绝访问"));
        let empty = wp::collect_tree_from(Ok(Vec::new()));
        assert!(empty.detail_note.contains("没有任何在线 USB 设备"));
        assert!(wp::DETAIL_NOTE.contains("描述符") && wp::DETAIL_NOTE.contains("不可用"));
    }
}
