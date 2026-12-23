//! The sysfs backend against fake trees (port of `tests/test_usb_sysfs_backend.py`),
//! with every scenario pinned to the Python goldens built from the same trees.
#![cfg(unix)]

mod usb_support;

mod usb_sysfs_backend {
    use std::path::Path;

    use probex_device::usb::backends::linux_sysfs::{self as ls, natural_key};
    use probex_device::usb::compositions::CompositionTable;
    use probex_device::usb::model::{self as m, UsbTree};
    use probex_device::usb::tree::usb_device_summaries;
    use serde_json::{json, Value};

    use super::usb_support::{assert_json_eq, find_json, fixture, materialize, FakeFs};

    fn collect(root: &Path, include_descriptors: bool) -> UsbTree {
        ls::collect_tree_with(root, include_descriptors, Some(&CompositionTable::new()))
    }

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

    fn check_scenario(name: &str) -> FakeFs {
        let fs = materialize(&format!("{name}.spec.json"));
        let golden = fixture(&format!("{name}.golden.json"));
        for (key, include) in [("with_descriptors", true), ("without_descriptors", false)] {
            let tree = collect(&fs.root, include);
            let actual = fs.scrub(&outputs(&tree));
            assert_json_eq(&actual, &golden[key], &format!("{name}/{key}"));
            for node in tree.walk() {
                let details = fs.scrub(&node.to_json(true));
                assert_json_eq(
                    &details,
                    find_json(&golden[key]["full"], &node.id).unwrap(),
                    &node.id,
                );
            }
        }
        fs
    }

    #[test]
    fn basic_tree_matches_python() {
        check_scenario("sysfs_backend");
    }

    #[test]
    fn pci_parent_matches_python() {
        let fs = check_scenario("sysfs_backend_pci");
        let tree = collect(&fs.root, true);
        let notes = &tree.hosts[0].notes;
        assert!(notes.iter().any(|note| note.contains("0000:00:14.0")
            && note.contains("0x8086")
            && note.contains("xhci_hcd")));
    }

    #[test]
    fn unreadable_blobs_degrade_like_python() {
        let fs = check_scenario("sysfs_backend_degraded");
        let tree = collect(&fs.root, true);
        assert_eq!(tree.detail_level, m::DETAIL_TOPOLOGY);
        assert!(tree.detail_note.contains("descriptors"));
        assert!(!tree.warnings.is_empty());
        assert_eq!(tree.find("1-2:1.0").unwrap().roles[0].kind, "diag");
        assert!(tree.find("usb1-port1").is_some());
    }

    #[test]
    fn multi_config_acm_net_and_broken_links_match_python() {
        let fs = check_scenario("sysfs_backend_multi");
        let tree = collect(&fs.root, true);
        assert!(tree.configuration_note.contains("3 个配置"));
        assert_eq!(tree.find("1-2:1.0").unwrap().tty, ["ttyACM0"]);
        assert_eq!(tree.find("1-2:1.0").unwrap().net, ["wwan0"]);
        let buses: Vec<Option<i64>> = tree.hosts.iter().map(|host| host.bus).collect();
        assert_eq!(buses, [Some(1), Some(2), Some(10)]);
        assert!(tree
            .warnings
            .iter()
            .any(|w| w.contains("usb11") && w.contains("busnum")));
        assert!(tree.warnings.iter().any(|w| w.contains("1-9")));
    }

    #[test]
    fn unbound_interface_matches_python() {
        let fs = check_scenario("sysfs_backend_unbound");
        let iface = collect(&fs.root, true).find("1-2:1.0").cloned().unwrap();
        assert_eq!(iface.driver, "");
        assert!(iface.tty.is_empty());
        assert!(iface
            .notes
            .iter()
            .any(|note| note.contains("未绑定任何驱动")));
    }

    #[test]
    fn topology_facts() {
        let fs = materialize("sysfs_backend.spec.json");
        let tree = collect(&fs.root, true);
        let ids: Vec<&str> = tree.walk().iter().map(|node| node.id.as_str()).collect();
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(ids.len(), unique.len());
        assert_eq!(tree.hosts[0].children[0].id, "usb1");
        let ports: Vec<&str> = tree
            .find("1-0:1.0")
            .unwrap()
            .children
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ports, ["usb1-port1", "usb1-port2"]);
        let device = tree.find("1-2").unwrap();
        assert_eq!(
            (
                device.label.as_str(),
                device.vid_pid().as_str(),
                device.address
            ),
            ("EC200A-CNAA", "2c7c:6005", Some(5))
        );
        assert_eq!(device.class_triple, "FF/00/00");
        assert!(tree
            .find("usb1")
            .unwrap()
            .notes
            .iter()
            .any(|note| note.contains("maxchild")));
        let descriptor_names: Vec<&str> = device
            .descriptors
            .iter()
            .map(|d| d.type_name.as_str())
            .collect();
        assert_eq!(descriptor_names, ["DEVICE", "CONFIGURATION"]);
        let iface = tree.find("1-2:1.0").unwrap();
        assert_eq!(iface.descriptors[0].children[0].type_name, "ENDPOINT");
        assert!(tree.hosts[0].notes.iter().any(|note| note.contains("PCI")));
        let serial: Vec<&str> = tree
            .tty_nodes()
            .iter()
            .map(|node| node.id.as_str())
            .collect();
        assert_eq!(serial, ["1-2", "1-2:1.0"]);
        assert!(!tree.find("usb1-port2").unwrap().is_serial());

        let topology_only = collect(&fs.root, false);
        assert_eq!(topology_only.detail_level, m::DETAIL_FULL);
        assert!(topology_only.find("1-2").unwrap().descriptors.is_empty());
    }

    #[test]
    fn no_sysfs_yields_an_empty_tree_that_says_why() {
        let fs = materialize("sysfs_backend.spec.json");
        let tree = collect(&fs.base().join("nothing-here"), true);
        assert!(tree.hosts.is_empty());
        assert_eq!(tree.detail_level, m::DETAIL_TOPOLOGY);
        assert!(tree.detail_note.contains("未找到"));
    }

    #[test]
    fn natural_ordering() {
        let mut names = vec!["usb10", "usb2"];
        names.sort_by_key(|name| natural_key(name));
        assert_eq!(names, ["usb2", "usb10"]);
        let mut names = vec!["3-4.10", "3-4.2"];
        names.sort_by_key(|name| natural_key(name));
        assert_eq!(names, ["3-4.2", "3-4.10"]);
    }
}
