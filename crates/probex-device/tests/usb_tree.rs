//! Platform dispatch and the tty -> node mapping (port of `tests/test_usb_tree.py`),
//! pinned against the Python goldens.

mod usb_support;

mod usb_tree {
    use std::path::Path;

    use probex_device::usb::model as m;
    use probex_device::usb::tree::{collect_usb_tree_for, format_tree_text};

    #[test]
    fn an_unimplemented_platform_says_so_rather_than_looking_empty() {
        let tree = collect_usb_tree_for("darwin", true, None);
        assert_eq!(tree.platform, "darwin");
        assert!(tree.hosts.is_empty());
        assert!(tree.detail_note.contains("darwin") && tree.detail_note.contains("sysfs"));
    }

    #[test]
    fn linux_dispatch_reports_a_missing_sysfs() {
        let tree = collect_usb_tree_for("linux", true, Some(Path::new("/definitely/absent/root")));
        assert_eq!(
            (tree.platform.as_str(), tree.source.as_str()),
            ("linux", "sysfs")
        );
        assert!(format_tree_text(&tree, false).contains("未找到"));
    }

    #[cfg(not(windows))]
    #[test]
    fn windows_dispatch_off_windows_degrades_with_a_reason() {
        let tree = collect_usb_tree_for("windows", true, None);
        assert_eq!(tree.platform, "windows");
        assert_eq!(tree.detail_level, m::DETAIL_TOPOLOGY);
        assert!(tree.hosts.is_empty());
        assert!(!tree.warnings.is_empty());
    }

    #[cfg(unix)]
    mod with_fake_sysfs {
        use probex_device::usb::backends::linux_sysfs as ls;
        use probex_device::usb::compositions::CompositionTable;
        use probex_device::usb::tree::{port_usb_info, usb_device_summaries};
        use serde_json::{json, Value};

        use crate::usb_support::{assert_json_eq, fixture, materialize};

        #[test]
        fn tree_and_port_mapping_match_python() {
            let fs = materialize("sysfs_tree.spec.json");
            let golden = fixture("sysfs_tree.golden.json");
            let tree = ls::collect_tree_with(&fs.root, false, Some(&CompositionTable::new()));
            let mut payload = tree.to_map(false);
            payload.insert("devices".into(), Value::Array(usb_device_summaries(&tree)));
            let outputs = json!({
                "full": tree.to_json(true),
                "payload": Value::Object(payload),
                "text": tree.format_text(false),
                "text_all_ports": tree.format_text(true),
            });
            assert_json_eq(&fs.scrub(&outputs), &golden["tree"], "sysfs_tree");
            for (query, expected) in golden["port_usb_info"].as_object().unwrap() {
                let actual = port_usb_info(query, &tree, &fs.root)
                    .map(Value::Object)
                    .unwrap_or(Value::Null);
                assert_json_eq(
                    &fs.scrub(&actual),
                    expected,
                    &format!("port_usb_info({query:?})"),
                );
            }
        }

        #[test]
        fn both_link_shapes_and_both_spellings_map() {
            let fs = materialize("sysfs_tree.spec.json");
            let tree = ls::collect_tree_with(&fs.root, false, Some(&CompositionTable::new()));
            let child = port_usb_info("ttyUSB1", &tree, &fs.root).unwrap();
            assert_eq!(child["node_id"], "1-2:1.0");
            assert_eq!(child["vid"], 0x2C7C);
            assert_eq!(child["port_number"], 1);
            assert!(child.get("sibling_ports").is_some());
            assert_eq!(
                port_usb_info("ttyACM7", &tree, &fs.root).unwrap()["node_id"],
                "1-2:1.0"
            );
            assert_eq!(
                port_usb_info("/dev/ttyUSB2", &tree, &fs.root).unwrap()["role"],
                "unknown"
            );
            assert!(port_usb_info("ttyS0", &tree, &fs.root).is_none());
            assert!(port_usb_info("ttyUSB9", &tree, &fs.root).is_none());
            assert!(port_usb_info("  ", &tree, &fs.root).is_none());
            assert!(child.values().all(|value| !matches!(value, Value::Null)
                && value.as_str() != Some("")
                && !value.as_array().is_some_and(Vec::is_empty)));
        }
    }
}
