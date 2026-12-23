//! The tree model, its JSON contract and text rendering, plus the per-device
//! summaries (port of `tests/test_usb_model.py`, `tests/test_usb_cli.py` and the
//! summary half of `tests/test_usb_tree.py`), pinned against the Python goldens.

mod usb_support;

mod usb_model {
    use probex_device::usb::descriptors::parse_descriptors;
    use probex_device::usb::model::{self as m, UsbNode, UsbTree};
    use probex_device::usb::roles::{self as r, InterfaceRole};
    use probex_device::usb::tree::{devices_without_serial, usb_device_summaries, STATUS_OTHER};
    use probex_device::usb::tree_payload_from;
    use serde_json::{json, Value};

    use super::usb_support::{assert_json_eq, find_json, fixture, hex, node_from_json};

    fn outputs(tree: &UsbTree) -> Value {
        let mut payload = tree.to_map(false);
        payload.insert("devices".into(), Value::Array(usb_device_summaries(tree)));
        json!({
            "full": tree.to_json(true),
            "payload": Value::Object(payload),
            "text": tree.format_text(false),
            "text_all_ports": tree.format_text(true),
        })
    }

    /// `test_usb_model.sample_tree`.
    fn model_sample() -> UsbTree {
        let role = InterfaceRole {
            kind: r::DIAG.into(),
            label: r::role_label(r::DIAG).into(),
            confidence: r::HIGH.into(),
            basis: vec!["接口号 2".into(), "iInterface".into()],
            note: String::new(),
        };
        let mut iface = UsbNode::new("3-4.2:1.2", m::INTERFACE, "接口 2");
        iface.usb_path = "3-4.2".into();
        iface.class_triple = "FF/00/00".into();
        iface.driver = "option".into();
        iface.tty = vec!["ttyUSB1".into()];
        iface.roles = vec![role];
        let mut device = UsbNode::new("3-4.2", m::DEVICE, "Quectel EC200A");
        device.usb_path = "3-4.2".into();
        device.bus = Some(3);
        device.address = Some(5);
        device.vid = Some(0x2C7C);
        device.pid = Some(0x6005);
        device.speed = "480".into();
        device.product = "Quectel EC200A".into();
        device.tty = vec!["ttyUSB1".into()];
        device.children = vec![iface];
        let mut occupied = UsbNode::new("3-4-port2", m::PORT, "端口 2");
        occupied.port_number = Some(2);
        occupied.state = "configured".into();
        occupied.children = vec![device];
        let mut empty = UsbNode::new("3-4-port1", m::PORT, "端口 1");
        empty.port_number = Some(1);
        empty.state = "not attached".into();
        let mut hub = UsbNode::new("3-4", m::HUB, "VMware USB Hub");
        hub.usb_path = "3-4".into();
        hub.class_triple = "09/00/01".into();
        hub.tty = vec!["ttyUSB1".into()];
        hub.children = vec![empty, occupied];
        let mut host = UsbNode::new("usb3", m::HOST, "主机控制器 usb3");
        host.bus = Some(3);
        host.speed = "480".into();
        host.children = vec![hub];
        let mut tree = UsbTree::new("linux", "sysfs");
        tree.hosts = vec![host];
        tree
    }

    /// `test_usb_cli.sample_tree`.
    fn cli_sample(detail_level: &str) -> UsbTree {
        let role = InterfaceRole {
            kind: r::DIAG.into(),
            label: "诊断口（DM）".into(),
            confidence: "high".into(),
            basis: vec![
                "接口号 2".into(),
                "iInterface=\"Marvell DIAG\"（设备自述的接口功能）".into(),
            ],
            note: "示例提示".into(),
        };
        let mut iface = UsbNode::new("1-2:1.2", m::INTERFACE, "接口 2（Marvell DIAG）");
        iface.usb_path = "1-2".into();
        iface.interface_number = Some(2);
        iface.class_triple = "FF/00/00".into();
        iface.driver = "option".into();
        iface.tty = vec!["ttyUSB1".into()];
        iface.roles = vec![role];
        iface.descriptors =
            parse_descriptors(&hex("09 04 00 00 01 ff 00 00 00 07 05 81 02 00 02 00"));
        let mut device = UsbNode::new("1-2", m::DEVICE, "EC200A-CNAA");
        device.usb_path = "1-2".into();
        device.bus = Some(1);
        device.address = Some(5);
        device.port_number = Some(2);
        device.vid = Some(0x2C7C);
        device.pid = Some(0x6005);
        device.manufacturer = "Quectel".into();
        device.product = "EC200A-CNAA".into();
        device.serial = "ABC123".into();
        device.tty = vec!["ttyUSB1".into()];
        device.notes = vec!["设备 1-2 报告 3 个配置，此处仅显示当前配置。".into()];
        device.children = vec![iface];
        let mut empty = UsbNode::new("usb1-port1", m::PORT, "端口 1");
        empty.port_number = Some(1);
        empty.state = "not attached".into();
        let mut occupied = UsbNode::new("usb1-port2", m::PORT, "端口 2");
        occupied.port_number = Some(2);
        occupied.state = "configured".into();
        occupied.tty = vec!["ttyUSB1".into()];
        occupied.children = vec![device];
        let mut hub = UsbNode::new("usb1", m::HUB, "根集线器 usb1");
        hub.vid = Some(0x1D6B);
        hub.pid = Some(0x0002);
        hub.class_triple = "09/00/00".into();
        hub.tty = vec!["ttyUSB1".into()];
        hub.children = vec![empty, occupied];
        let mut host = UsbNode::new("host:usb1", m::HOST, "主机控制器 usb1");
        host.bus = Some(1);
        host.children = vec![hub];
        let mut tree = UsbTree::new("linux", "sysfs");
        tree.hosts = vec![host];
        tree.detail_level = detail_level.into();
        tree.detail_note = "读不到描述符，当前仅有拓扑信息。".into();
        tree
    }

    #[test]
    fn sample_trees_render_like_python() {
        let golden = fixture("model.golden.json");
        let mut model = model_sample();
        model.configuration_note = "配置说明".into();
        model.warnings = vec!["警告一".into()];
        assert_json_eq(&outputs(&model), &golden["model"], "model sample");
        assert_eq!(json!(model.caveats()), golden["model_caveats"]);
        assert_json_eq(
            &outputs(&cli_sample(m::DETAIL_FULL)),
            &golden["cli_full"],
            "cli sample",
        );
        assert_json_eq(
            &outputs(&cli_sample(m::DETAIL_TOPOLOGY)),
            &golden["cli_topology"],
            "cli topology",
        );
        assert_eq!(
            json!(UsbTree::new("linux", "sysfs").format_text(false)),
            golden["empty"]
        );
        let mut caveats = UsbTree::new("linux", "sysfs");
        caveats.warnings = vec!["w".into()];
        caveats.configuration_note = "c".into();
        assert_eq!(
            json!(caveats.format_text(false)),
            golden["empty_with_caveats"]
        );
    }

    #[test]
    fn device_summaries_match_python() {
        let golden = fixture("model.golden.json");
        for (name, input) in golden["summary_inputs"].as_object().unwrap() {
            let mut tree = UsbTree::new(
                input["platform"].as_str().unwrap(),
                input["source"].as_str().unwrap(),
            );
            tree.hosts = input["hosts"]
                .as_array()
                .unwrap()
                .iter()
                .map(node_from_json)
                .collect();
            assert_json_eq(
                &json!(usb_device_summaries(&tree)),
                &golden["summaries"][name],
                name,
            );
        }
    }

    #[test]
    fn walk_find_and_jump_off_points() {
        let tree = model_sample();
        let ids: Vec<&str> = tree.walk().iter().map(|node| node.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "usb3",
                "3-4",
                "3-4-port1",
                "3-4-port2",
                "3-4.2",
                "3-4.2:1.2"
            ]
        );
        assert_eq!(tree.find("3-4.2:1.2").unwrap().driver, "option");
        assert!(tree.find("nope").is_none());
        let serial: Vec<&str> = tree
            .tty_nodes()
            .iter()
            .map(|node| node.id.as_str())
            .collect();
        assert_eq!(serial, ["3-4.2", "3-4.2:1.2"]);
        assert!(!tree.find("3-4").unwrap().is_serial());
        assert_eq!(tree.find("3-4").unwrap().vid_pid(), "");
        let port = tree.find("3-4-port1").unwrap().to_json(true);
        assert_eq!(port["state"], "not attached");
        assert!(port.get("vid").is_none() && port.get("tty").is_none());
        assert!(tree.to_json(true).get("warnings").is_none());
    }

    #[test]
    fn descriptors_can_be_left_out_without_reshaping() {
        let mut node = UsbNode::new("3-3.1", m::DEVICE, "CH343");
        node.descriptors = parse_descriptors(&[4, 0x7E, 0xAA, 0xBB]);
        assert!(node.to_json(true).get("descriptors").is_some());
        assert!(node.to_json(false).get("descriptors").is_none());
    }

    #[test]
    fn details_payload_is_the_node_alone_with_descriptors() {
        let tree = cli_sample(m::DETAIL_FULL);
        let golden = fixture("model.golden.json");
        let node = tree_payload_from(&tree, Some("1-2:1.2")).unwrap();
        assert_json_eq(
            &node,
            find_json(&golden["cli_full"]["full"], "1-2:1.2").unwrap(),
            "details 1-2:1.2",
        );
        assert!(node["descriptors"].is_array());
        let device = tree_payload_from(&tree, Some(" 1-2 ")).unwrap();
        assert_eq!(device["product"], "EC200A-CNAA");
        assert!(device.get("hosts").is_none());
    }

    #[test]
    fn an_unknown_node_is_not_found_and_lists_the_real_ids() {
        let err = tree_payload_from(&cli_sample(m::DETAIL_FULL), Some("nope")).unwrap_err();
        assert_eq!(err.code, probex_domain::ErrorCode::NotFound);
        assert!(err.message.contains("未找到节点 nope"));
        assert!(err.message.contains("host:usb1") && err.message.contains("1-2:1.2"));
        assert_eq!(err.details.unwrap()["available"][0], "host:usb1");
    }

    #[test]
    fn the_whole_tree_payload_drops_descriptors_but_keeps_roles() {
        let payload = tree_payload_from(&cli_sample(m::DETAIL_FULL), None).unwrap();
        assert_eq!(payload["detail_level"], "full");
        let iface =
            &payload["hosts"][0]["children"][0]["children"][1]["children"][0]["children"][0];
        assert_eq!(iface["id"], "1-2:1.2");
        assert!(iface.get("descriptors").is_none());
        assert_eq!(iface["roles"][0]["kind"], r::DIAG);
        assert!(payload["devices"].is_array());
        let hub = &payload["hosts"][0]["children"][0];
        assert!(hub.get("driver").is_none() && hub.get("roles").is_none());
    }

    #[test]
    fn text_tree_hides_empty_ports_and_shows_evidence() {
        let text = cli_sample(m::DETAIL_TOPOLOGY).format_text(false);
        assert!(text.contains("主机控制器 usb1") && text.contains("根集线器 usb1"));
        assert!(text.contains("端口 2") && !text.contains("端口 1"));
        assert!(text.contains("iInterface=") && text.contains("读不到描述符"));
        assert!(cli_sample(m::DETAIL_FULL)
            .format_text(true)
            .contains("not attached"));
    }

    #[test]
    fn hid_only_devices_are_not_portless_modules() {
        let golden = fixture("model.golden.json");
        let input = &golden["summary_inputs"]["hid"];
        let mut tree = UsbTree::new("linux", "sysfs");
        tree.hosts = input["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .map(node_from_json)
            .collect();
        assert!(devices_without_serial(&tree).is_empty());
        assert_eq!(usb_device_summaries(&tree)[0]["status"], STATUS_OTHER);
    }
}
