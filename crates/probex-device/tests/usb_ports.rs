//! The serial port listing and the `/api/serial/ports` layer (port of
//! `tests/test_device_tree.py`, the listing half of `serial_engine.py` and the
//! `app-server.js` normalisation), pinned against goldens produced by the Python CLI
//! and the original JavaScript on the same fake machine.

mod usb_support;

mod ports {
    use std::collections::HashMap;

    use probex_device::ports::{
        alias_summary, enrich_serial_port, normalize_ports_payload, port_device_set, DeviceApi,
    };
    use probex_device::usb::device_types::{
        lookup_device_name, lookup_device_name_with, parse_external_map,
    };
    use probex_device::usb::serial_list::{
        self as sl, build_device_tree_groups, NoPnp, PnpLookup, PortEnv, SystemPort,
    };
    use serde_json::{json, Map, Value};

    use super::usb_support::{assert_json_eq, fixture};

    #[test]
    fn app_server_layer_matches_the_javascript() {
        let golden = fixture("app_server.golden.json");
        for (port, expected) in golden["ports"]
            .as_array()
            .unwrap()
            .iter()
            .zip(golden["enrich"].as_array().unwrap())
        {
            assert_json_eq(
                &enrich_serial_port(port),
                expected,
                &format!("enrichSerialPort({port})"),
            );
        }
        assert_json_eq(
            &normalize_ports_payload(&golden["ports"]),
            &golden["normalize_array"],
            "array payload",
        );
        let with_groups = json!({
            "ports": golden["ports"].as_array().unwrap()[..3],
            "groups": [
                {"name": "A", "extra": 1, "ports": [{"device": "/dev/ttyUSB1"}, {"device": "/dev/missing", "description": "AT"}]},
                {"name": "Empty", "ports": [{"device": ""}]},
                {"name": "NoPorts"},
            ],
            "devices_without_ports": [{"id": "3-4"}, {"id": ""}, {"label": "x"}],
        });
        assert_json_eq(
            &normalize_ports_payload(&with_groups),
            &golden["normalize_groups"],
            "grouped payload",
        );
        assert_json_eq(
            &normalize_ports_payload(&json!({})),
            &golden["normalize_empty"],
            "empty payload",
        );
        for (text, expected) in golden["alias_summary"].as_object().unwrap() {
            assert_eq!(
                json!(alias_summary(Some(&json!(text)))),
                *expected,
                "aliasSummary({text:?})"
            );
        }
        let set = json!({"ports": [{"device": "b"}, {"device": "a"}, {}], "devicesWithoutPorts": [{"id": "z"}, {"id": "y"}]});
        assert_eq!(json!(port_device_set(&set)), golden["port_device_set"]);
    }

    #[cfg(unix)]
    #[test]
    fn linux_listing_matches_the_python_cli_and_app_server() {
        use probex_device::ports::cli_ports_payload_with;
        use probex_device::usb::backends::linux_sysfs;
        use probex_device::usb::compositions::CompositionTable;

        use super::usb_support::materialize;

        let fs = materialize("ports_linux.spec.json");
        let golden = fixture("ports_linux.golden.json");
        let ports: Vec<SystemPort> = ["ttyUSB1", "ttyUSB2", "ttyUSB3", "ttyS0", "ttyACM7"]
            .iter()
            .map(|name| sl::linux_system_port(&fs.root, &fs.dev.join(name).to_string_lossy()))
            .collect();
        let as_json: Vec<Value> = ports
            .iter()
            .map(|port| {
                json!({
                    "device": port.device, "name": port.name, "description": port.description, "hwid": port.hwid,
                    "vid": port.vid, "pid": port.pid, "serial_number": port.serial_number, "location": port.location,
                    "manufacturer": port.manufacturer, "product": port.product, "interface": port.interface,
                })
            })
            .collect();
        assert_json_eq(
            &fs.scrub(&json!(as_json)),
            &golden["system_ports"],
            "pyserial SysFS fields",
        );

        let tree = linux_sysfs::collect_tree_with(&fs.root, false, Some(&CompositionTable::new()));
        let env = PortEnv {
            windows: false,
            sysfs_root: fs.root.clone(),
            dev_root: fs.dev.clone(),
            pnp: &NoPnp,
        };
        for (key, enrich) in [("enriched", true), ("fast", false)] {
            let cli = cli_ports_payload_with(&ports, enrich, Some(&tree), &env);
            assert_json_eq(
                &fs.scrub(&cli),
                &golden["cli"][key],
                &format!("probex list --json ({key})"),
            );
            let normalized = normalize_ports_payload(&cli);
            assert_json_eq(
                &fs.scrub(&normalized),
                &golden["normalized"][key],
                &format!("/api/serial/ports ({key})"),
            );
        }
    }

    // ── location parsing and names (test_device_tree.py) ─────────────────────

    #[test]
    fn usb_location_parsing() {
        for (location, expected) in [
            ("Port_#0001.Hub_#0003", Some("Hub_#3 > Port_#1")),
            ("Port_#0005.Hub_#0008", Some("Hub_#8 > Port_#5")),
            (
                "Port_#0002.Hub_#0002.Port_#0001.Hub_#0001",
                Some("Hub_#1 > Port_#1 > Hub_#2 > Port_#2"),
            ),
            ("", None),
            ("some-unknown-string", None),
            ("1-2.3:1.0", None),
        ] {
            assert_eq!(
                sl::parse_usb_location(location).as_deref(),
                expected,
                "{location}"
            );
        }
        for (location, expected) in [
            ("1-9.4.x.2", Some("1-9.4")),
            ("1-9.4.x.3", Some("1-9.4")),
            ("1-9.3.1:x.4", Some("1-9.3.1")),
            ("1-9.3.1", Some("1-9.3.1")),
            ("1-2.3:1.0", Some("1-2.3")),
            ("Port_#0001.Hub_#0003", None),
        ] {
            assert_eq!(
                sl::parse_usb_instance_location(location).as_deref(),
                expected,
                "{location}"
            );
        }
        for (info, expected) in [
            ("0000.0014.0000.009.004.000.000.000.000", Some("1-9.4")),
            ("0000.0014.0000.009.003.001.000.000.000", Some("1-9.3.1")),
            ("", None),
        ] {
            assert_eq!(
                sl::parse_windows_location_information(info).as_deref(),
                expected,
                "{info}"
            );
        }
    }

    #[test]
    fn device_names() {
        assert_eq!(
            lookup_device_name("0x2C7C", "0x0800"),
            "Quectel RM500Q-GL / BG95"
        );
        assert_eq!(
            lookup_device_name("0x2c7c", "0x0800"),
            "Quectel RM500Q-GL / BG95"
        );
        assert_eq!(
            lookup_device_name("0x2C7C", "0x6005"),
            "Quectel EC200A series (PID 6005)"
        );
        // The reference table's own value (its test expects a different, newer name).
        assert_eq!(
            lookup_device_name("0x2C7C", "0x600C"),
            "Quectel RG220AB-EU (PID 600C)"
        );
        assert_eq!(
            lookup_device_name("0x1A86", "0x7523"),
            "WCH CH340 UART Bridge"
        );
        assert_eq!(lookup_device_name("0xFFFF", "0x0000"), "");
        assert_eq!(lookup_device_name("", ""), "");
        let external =
            parse_external_map(r#"{"0x2C7C:0x0800": "My Custom BG95 Module", "": "x", "k": 1}"#);
        assert_eq!(external.len(), 1);
        assert_eq!(
            lookup_device_name_with("0x2C7C", "0x0800", &external),
            "My Custom BG95 Module"
        );
        assert_eq!(
            lookup_device_name_with("0x2C7C", "0x0125", &external),
            "Quectel EC20/EC25/EG25-G"
        );
    }

    // ── grouping (test_device_tree.py) ───────────────────────────────────────

    fn port(device: &str, tree_group: &str) -> Map<String, Value> {
        json!({"device": device, "tree_group": tree_group, "sort_key": device})
            .as_object()
            .unwrap()
            .clone()
    }

    fn group_names(groups: &[Value]) -> Vec<&str> {
        groups
            .iter()
            .map(|group| group["name"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn device_tree_groups() {
        assert!(build_device_tree_groups(&[]).is_empty());
        let groups = build_device_tree_groups(&[
            port("COM3", "Hub_#0001"),
            port("COM4", "Hub_#0002"),
            port("COM5", "Hub_#0001"),
        ]);
        assert_eq!(group_names(&groups), ["Hub_#0001", "Hub_#0002"]);
        assert_eq!(groups[0]["ports"].as_array().unwrap().len(), 2);
        assert_eq!(
            group_names(&build_device_tree_groups(&[
                port("COM3", ""),
                port("COM4", "")
            ])),
            ["Uncategorized"]
        );
        let sorted =
            build_device_tree_groups(&[port("COM83", "H"), port("COM3", "H"), port("COM10", "H")]);
        let devices: Vec<&str> = sorted[0]["ports"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["device"].as_str().unwrap())
            .collect();
        assert_eq!(devices, ["COM10", "COM3", "COM83"]);
    }

    /// The PnP database as `_load_windows_quectel_usb_devices` would have read it.
    struct FakePnp(Vec<HashMap<String, String>>);

    impl PnpLookup for FakePnp {
        fn quectel_usb_devices(&self) -> Vec<HashMap<String, String>> {
            self.0.clone()
        }
        fn live_descriptor_name(&self, _vid: &str, _pid: &str) -> String {
            String::new()
        }
    }

    fn record(name: &str, instance_id: &str) -> HashMap<String, String> {
        HashMap::from([
            ("name".to_string(), name.to_string()),
            ("instance_id".to_string(), instance_id.to_string()),
        ])
    }

    #[test]
    fn windows_module_name_prefers_a_specific_pnp_model() {
        let pnp = FakePnp(vec![
            record(
                "Quectel USB AT Port (COM83)",
                "USB\\VID_2C7C&PID_6005&MI_03\\7&AAAA&0&0003",
            ),
            record("EC200A-EUAB", "USB\\VID_2C7C&PID_6005&MI_05\\7&AAAA&0&0005"),
        ]);
        let env = PortEnv {
            windows: true,
            sysfs_root: "/sys".into(),
            dev_root: "/nonexistent-dev".into(),
            pnp: &pnp,
        };
        let name = sl::lookup_windows_usb_module_name(
            "1-9.4",
            "0x2C7C",
            "0x6005",
            "7&AAAA&0&0003",
            "",
            &env,
        );
        assert_eq!(name, "EC200A-EUAB");
        let linux = PortEnv {
            windows: false,
            ..env
        };
        assert_eq!(
            sl::lookup_windows_usb_module_name("1-9.4", "0x2C7C", "0x6005", "", "", &linux),
            "Quectel EC200A series (PID 6005)"
        );
    }

    fn fake_windows_port(device: &str, location: &str, pid: u16, description: &str) -> SystemPort {
        let mut port = SystemPort::new(device);
        port.description = description.into();
        port.hwid = format!("USB VID:PID=2C7C:{pid:04X} LOCATION={location}");
        port.manufacturer = Some("Quectel Incorporated".into());
        port.product = Some(String::new());
        port.serial_number = Some(String::new());
        port.vid = Some(0x2C7C);
        port.pid = Some(pid);
        port.location = Some(location.into());
        port
    }

    #[test]
    fn quectel_composite_ports_group_by_usb_module_instance() {
        let pnp = FakePnp(vec![
            record("EC200A-EUAB", "USB\\VID_2C7C&PID_6005&MI_05\\7&AAAA&0&0005"),
            record("RG255AA-CN", "USB\\VID_2C7C&PID_600C&MI_05\\7&BBBB&0&0005"),
        ]);
        let env = PortEnv {
            windows: true,
            sysfs_root: "/sys".into(),
            dev_root: "/nonexistent-dev".into(),
            pnp: &pnp,
        };
        let ports = [
            fake_windows_port("COM79", "1-9.4.x.4", 0x6005, "Quectel USB Modem Port #3"),
            fake_windows_port("COM82", "1-9.4.x.2", 0x6005, "Quectel USB DIAG Port"),
            fake_windows_port("COM83", "1-9.4.x.3", 0x6005, "Quectel USB AT Port"),
            fake_windows_port("COM130", "1-9.3.1:x.2", 0x600C, "Quectel USB DIAG Port"),
            fake_windows_port("COM131", "1-9.3.1:x.4", 0x600C, "Quectel USB Modem Port #8"),
            fake_windows_port("COM132", "1-9.3.1:x.3", 0x600C, "Quectel USB AT Port"),
        ];
        let listed = sl::list_available_ports(&ports, true, None, &env);
        let groups = build_device_tree_groups(&listed);
        assert_eq!(
            group_names(&groups),
            ["EC200A-EUAB @ USB 1-9.4", "RG255AA-CN @ USB 1-9.3.1"]
        );
        let devices = |index: usize| -> Vec<String> {
            groups[index]["ports"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["device"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(devices(0), ["COM79", "COM82", "COM83"]);
        assert_eq!(devices(1), ["COM130", "COM131", "COM132"]);
        assert!(listed
            .iter()
            .all(|port| port["tree_group"] != "Quectel Incorporated"));
        assert_eq!(listed[0]["sort_key"], "windows-com-00079");
    }

    #[test]
    fn identity_and_attachment_rules() {
        assert_eq!(sl::normalize_serial_port("com12", true), "\\\\.\\COM12");
        assert_eq!(sl::normalize_serial_port("com3", true), "COM3");
        assert_eq!(sl::normalize_serial_port("com3", false), "com3");
        assert_eq!(sl::serial_port_identity_key("\\\\.\\COM12", true), "COM12");
        assert_eq!(sl::serial_port_sort_key("\\\\.\\COM7"), "windows-com-00007");
        assert!(sl::looks_like_attached_serial_device("/dev/ttyUSB0"));
        assert!(sl::looks_like_attached_serial_device("/dev/serial/by-id/x"));
        assert!(!sl::looks_like_attached_serial_device("/dev/ttyS0"));
        assert!(
            !sl::has_meaningful_text("n/a") && !sl::has_meaningful_text("\u{FFFD}\u{FFFD}abcdef")
        );
        assert!(sl::has_meaningful_text("\u{FFFD}abcd1"));
        let mut platform = SystemPort::new("/dev/ttyS0");
        assert!(!sl::looks_like_attached_serial_port(&platform));
        platform.hwid = "PNP0501".into();
        assert!(sl::looks_like_attached_serial_port(&platform));
        assert_eq!(
            sl::specific_module_name_from_text("Quectel EC200A-CN (COM5)"),
            "EC200A-CN"
        );
        assert_eq!(
            sl::specific_module_name_from_text("Quectel USB AT Port"),
            ""
        );
        assert_eq!(
            sl::specific_module_name_from_text("@oem.inf;RG255AA USB Composite Device"),
            "RG255AA"
        );
    }

    #[test]
    fn generic_usb_serial_names_use_the_same_debug_role_as_the_tree() {
        for name in [
            "USB Serial",
            "USB Serial Port",
            "USB Serial Device",
            "Quectel USB Single Serial",
        ] {
            let enriched = enrich_serial_port(&json!({
                "device": "COM21",
                "friendly_name": name,
                "description": format!("{name} (COM21)"),
            }));
            assert_eq!(enriched["role"], "debug", "{name}");
            assert_eq!(enriched["roleLabel"], "DEBUG", "{name}");
        }

        let tree_role = enrich_serial_port(&json!({
            "device": "COM22",
            "role": "debug",
            "role_label": "调试串口",
            "role_confidence": "medium",
            "role_basis": ["Windows 设备友好名=\"USB Serial\""],
        }));
        assert_eq!(tree_role["role"], "debug");
        assert_eq!(tree_role["roleLabel"], "DEBUG");
        assert_eq!(tree_role["roleConfidence"], "medium");

        for name in ["USB-SERIAL CH343", "USB Serial Controller"] {
            let enriched = enrich_serial_port(&json!({
                "device": "COM23",
                "friendly_name": name,
                "description": name,
            }));
            assert_ne!(enriched["role"], "debug", "{name}");
        }
    }

    // ── route-level caching ──────────────────────────────────────────────────

    mod caching {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::Duration;

        use probex_device::ports::DeviceApi;
        use probex_device::usb::cache::TtlCache;
        use probex_domain::ProbeXError;
        use serde_json::{json, Value};

        fn listing(devices: &[&str]) -> Value {
            json!({
                "ports": devices.iter().map(|device| json!({"device": device})).collect::<Vec<_>>(),
                "groups": [],
                "devicesWithoutPorts": [],
            })
        }

        #[tokio::test]
        async fn concurrent_loads_share_one_scan() {
            let cache: TtlCache<u32> = TtlCache::new(Duration::from_secs(30));
            let runs = Arc::new(AtomicUsize::new(0));
            let load = |runs: Arc<AtomicUsize>| async move {
                runs.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(50)).await;
                Ok::<u32, ProbeXError>(7)
            };
            let (a, b, c) = tokio::join!(
                cache.get_or_load("k", false, || load(runs.clone())),
                cache.get_or_load("k", false, || load(runs.clone())),
                cache.get_or_load("k", true, || load(runs.clone())),
            );
            assert_eq!((a.unwrap(), b.unwrap(), c.unwrap()), (7, 7, 7));
            assert_eq!(runs.load(Ordering::SeqCst), 1);
            assert!(!cache.is_loading("k"));
            assert_eq!(
                cache
                    .get_or_load("k", false, || load(runs.clone()))
                    .await
                    .unwrap(),
                7
            );
            assert_eq!(
                runs.load(Ordering::SeqCst),
                1,
                "fresh entry served from cache"
            );
            cache
                .get_or_load("k", true, || load(runs.clone()))
                .await
                .unwrap();
            assert_eq!(runs.load(Ordering::SeqCst), 2, "force rescans");
        }

        #[tokio::test]
        async fn errors_are_returned_not_cached() {
            let cache: TtlCache<u32> = TtlCache::new(Duration::from_secs(30));
            let err = cache
                .get_or_load("k", false, || async { Err(ProbeXError::app("boom")) })
                .await;
            assert!(err.is_err());
            assert!(cache.entry("k").is_none());
            assert_eq!(
                cache
                    .get_or_load("k", false, || async { Ok(1) })
                    .await
                    .unwrap(),
                1
            );
        }

        #[tokio::test]
        async fn stale_entries_are_served_while_revalidating() {
            let cache: TtlCache<u32> = TtlCache::new(Duration::from_millis(10));
            cache.insert("k", 1);
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(cache.get_fresh("k").is_none());
            let served = cache
                .get_or_revalidate("k", false, || async { Ok(2) })
                .await
                .unwrap();
            assert_eq!(served, 1, "stale value served immediately");
            for _ in 0..100 {
                if cache.entry("k").map(|entry| entry.value) == Some(2) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(
                cache.entry("k").unwrap().value,
                2,
                "background refresh stored"
            );
        }

        #[tokio::test]
        async fn a_forced_scan_prunes_listings_that_disagree() {
            let api = DeviceApi::new();
            api.serial_ports_with(false, false, || async { Ok(listing(&["/dev/ttyUSB0"])) })
                .await
                .unwrap();
            let enriched = api
                .serial_ports_with(true, false, || async { Ok(listing(&["/dev/ttyUSB0"])) })
                .await
                .unwrap();
            assert_eq!(enriched["ports"][0]["device"], "/dev/ttyUSB0");
            // Served from cache: the scanner is not consulted.
            let cached = api
                .serial_ports_with(true, false, || async { Ok(listing(&["/dev/other"])) })
                .await
                .unwrap();
            assert_eq!(cached["ports"][0]["device"], "/dev/ttyUSB0");
            api.serial_ports_with(false, true, || async {
                Ok(listing(&["/dev/ttyUSB0", "/dev/ttyUSB1"]))
            })
            .await
            .unwrap();
            assert!(
                api.ports_cache()
                    .entry(DeviceApi::ports_cache_key(true))
                    .is_none(),
                "stale enriched listing dropped"
            );
            assert!(api
                .ports_cache()
                .entry(DeviceApi::ports_cache_key(false))
                .is_some());
        }

        #[tokio::test]
        async fn a_moved_signature_drops_both_caches() {
            let api = DeviceApi::new();
            api.ports_cache().insert("fast", json!({}));
            api.usb_tree_cache().insert("", json!({}));
            assert_eq!(
                api.usb_signature_with(Some("a".into())),
                json!({"signature": "a", "supported": true})
            );
            assert!(
                api.ports_cache().entry("fast").is_some(),
                "first signature only records"
            );
            api.usb_signature_with(Some("a".into()));
            assert!(api.usb_tree_cache().entry("").is_some());
            api.usb_signature_with(Some("b".into()));
            assert!(
                api.ports_cache().entry("fast").is_none()
                    && api.usb_tree_cache().entry("").is_none()
            );
            assert_eq!(
                api.usb_signature_with(None),
                json!({"signature": null, "supported": false})
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn hotplug_signature_lists_devices_with_devnum_and_usb_ttys() {
        use super::usb_support::scratch;

        let dir = scratch();
        let sys = dir.path().join("sys");
        let devices = sys.join("bus/usb/devices");
        for (name, devnum) in [
            ("usb1", Some("1")),
            ("1-2", Some("5\n")),
            ("1-2:1.0", None),
            ("1-3", None),
        ] {
            std::fs::create_dir_all(devices.join(name)).unwrap();
            if let Some(devnum) = devnum {
                std::fs::write(devices.join(name).join("devnum"), devnum).unwrap();
            }
        }
        let dev = dir.path().join("dev");
        std::fs::create_dir_all(&dev).unwrap();
        for name in ["ttyUSB0", "ttyACM1", "ttyGS0", "ttyS0", "ttyUSBx"] {
            std::fs::write(dev.join(name), "").unwrap();
        }
        let signature = probex_device::usb::signature_at(&sys, &dev).unwrap();
        assert_eq!(signature, "1-2#5,1-3#,ttyACM1,ttyGS0,ttyUSB0,usb1#1");
        assert!(probex_device::usb::signature_at(&dir.path().join("absent"), &dev).is_none());
        let _ = DeviceApi::new();
    }
}
