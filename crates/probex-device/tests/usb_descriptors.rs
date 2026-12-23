//! Descriptor parsing, pinned against the Python goldens and the real captured blobs
//! (port of `tests/test_usb_descriptors.py`).

mod usb_support;

mod usb_descriptors {
    use probex_device::usb::descriptors::{self as d, UsbDescriptor};
    use serde_json::Value;

    use super::usb_support::{assert_json_eq, fixture, hex};

    const EC200A_HEX: &str = "
        12 01 00 02 ef 02 01 40 7c 2c 05 60 18 03 02 03 04 01
        09 02 90 00 05 01 00 e0 01
        08 0b 00 02 e0 01 03 07
        09 04 00 00 01 e0 01 03 05
        05 24 00 10 01
        05 24 01 00 01
        04 24 02 00
        05 24 06 00 01
        07 05 82 03 08 00 09
        09 04 01 00 02 0a 00 00 06
        07 05 81 02 00 02 00
        07 05 01 02 00 02 00
        09 04 02 00 02 ff 00 00 08
        07 05 83 02 00 02 00
        07 05 02 02 00 02 00
        09 04 03 00 02 ff 00 00 00
        07 05 84 02 00 02 00
        07 05 03 02 00 02 00
        09 04 04 00 02 ff 00 00 0b
        07 05 85 02 00 02 00
        07 05 04 02 00 02 00";

    const CH343_HEX: &str = "
        12 01 10 01 02 00 00 08 86 1a d4 55 44 04 00 02 03 01
        09 02 43 00 02 01 00 a0 44
        09 04 00 00 01 02 02 01 00
        05 24 00 10 01
        05 24 01 00 01
        04 24 02 02
        05 24 06 00 01
        07 05 83 03 10 00 01
        09 04 01 00 02 0a 00 00 00
        07 05 02 02 20 00 00
        07 05 82 02 40 00 00";

    fn field<'a>(descriptor: &'a UsbDescriptor, name: &str) -> &'a d::DescriptorField {
        descriptor
            .field(name)
            .unwrap_or_else(|| panic!("{} has no field {name}", descriptor.type_name))
    }

    fn names(descriptor: &UsbDescriptor) -> Vec<&str> {
        descriptor
            .fields
            .iter()
            .map(|item| item.name.as_str())
            .collect()
    }

    fn interfaces(config: &UsbDescriptor) -> Vec<&UsbDescriptor> {
        config
            .children
            .iter()
            .filter(|child| child.type_code == d::INTERFACE)
            .collect()
    }

    #[test]
    fn every_golden_blob_parses_and_renders_like_python() {
        let golden = fixture("descriptors.golden.json");
        let blobs = golden["blobs"].as_object().expect("blobs");
        assert!(blobs.len() > 40);
        for (name, case) in blobs {
            let parsed = d::parse_descriptors(&hex(case["hex"].as_str().unwrap()));
            let json = Value::Array(parsed.iter().map(UsbDescriptor::to_json).collect());
            assert_json_eq(&json, &case["parsed"], &format!("blob {name}"));
            let text: Vec<String> = parsed.iter().map(|item| item.format_text(0)).collect();
            assert_eq!(
                serde_json::to_value(&text).unwrap(),
                case["text"],
                "text of blob {name}"
            );
        }
    }

    #[test]
    fn class_triple_labels_match_python() {
        let golden = fixture("descriptors.golden.json");
        for (key, expected) in golden["class_triple_labels"].as_object().unwrap() {
            let parts: Vec<u64> = key
                .split('/')
                .map(|part| u64::from_str_radix(part, 16).unwrap())
                .collect();
            assert_eq!(
                d::class_triple_label(parts[0], parts[1], parts[2]),
                expected.as_str().unwrap(),
                "{key}"
            );
        }
    }

    #[test]
    fn ec200a_parses_its_whole_blob_without_leftover_bytes() {
        let tree = d::parse_descriptors(&hex(EC200A_HEX));
        let flat = d::flatten(&tree);
        assert_eq!(flat.len(), 21);
        assert_eq!(flat.iter().map(|item| item.length).sum::<usize>(), 162);
        let offsets: Vec<usize> = flat.iter().map(|item| item.offset).collect();
        let mut sorted = offsets.clone();
        sorted.sort();
        assert_eq!(offsets, sorted);
    }

    #[test]
    fn ec200a_device_and_configuration() {
        let tree = d::parse_descriptors(&hex(EC200A_HEX));
        let device = &tree[0];
        assert_eq!(device.type_name, "DEVICE");
        assert_eq!(field(device, "idVendor").value, 0x2C7C.to_string());
        assert_eq!(field(device, "bcdUSB").value, "2.00");
        assert_eq!(field(device, "bcdDevice").value, "3.18");
        assert!(field(device, "bDeviceClass").note.contains("Miscellaneous"));

        let config = &tree[1];
        assert_eq!(field(config, "wTotalLength").value, "144");
        assert_eq!(field(config, "bMaxPower").value, "2");
        let kinds: Vec<u8> = config
            .children
            .iter()
            .map(|child| child.type_code)
            .collect();
        assert_eq!(
            kinds,
            [
                d::INTERFACE_ASSOCIATION,
                d::INTERFACE,
                d::INTERFACE,
                d::INTERFACE,
                d::INTERFACE,
                d::INTERFACE
            ]
        );
        let endpoint_counts: Vec<usize> = interfaces(config)
            .iter()
            .map(|i| d::endpoint_descriptors(i).len())
            .collect();
        assert_eq!(endpoint_counts, [1, 2, 2, 2, 2]);
        let strings: Vec<&str> = interfaces(config)
            .iter()
            .map(|i| field(i, "iInterface").value.as_str())
            .collect();
        assert_eq!(strings, ["5", "6", "8", "0", "11"]);
        let endpoint = d::endpoint_descriptors(interfaces(config)[0])[0];
        assert_eq!(field(endpoint, "bEndpointAddress").value, "0x82");
        assert_eq!(field(endpoint, "bmAttributes").note, "Interrupt");
    }

    #[test]
    fn ch343_cdc_functional_descriptors_dispatch_on_subtype() {
        let tree = d::parse_descriptors(&hex(CH343_HEX));
        assert_eq!(field(&tree[0], "bcdUSB").value, "1.10");
        let config = &tree[1];
        assert_eq!(field(config, "bmAttributes").value, "160");
        assert!(field(config, "bmAttributes").note.contains("remote wakeup"));
        assert!(!field(config, "bmAttributes").note.contains("self-powered"));
        let functional: Vec<&UsbDescriptor> = config.children[0]
            .children
            .iter()
            .filter(|c| c.type_code == d::CS_INTERFACE)
            .collect();
        assert_eq!(functional.len(), 4);
        assert_eq!(
            names(functional[1]),
            [
                "bLength",
                "bDescriptorType",
                "bDescriptorSubtype",
                "bmCapabilities",
                "bDataInterface"
            ]
        );
        assert_eq!(
            names(functional[3]),
            [
                "bLength",
                "bDescriptorType",
                "bDescriptorSubtype",
                "bControlInterface",
                "bSubordinateInterface[0]"
            ]
        );
        assert!(field(functional[2], "bmCapabilities")
            .note
            .contains("line coding/control"));
        let data = &config.children[1];
        let addresses: Vec<&str> = d::endpoint_descriptors(data)
            .iter()
            .map(|e| field(e, "bEndpointAddress").value.as_str())
            .collect();
        assert_eq!(addresses, ["0x02", "0x82"]);
    }

    #[test]
    fn malformed_input_degrades_instead_of_failing() {
        assert!(d::parse_descriptors(&[]).is_empty());

        let unknown = d::parse_descriptors(&[4, 0x7E, 0xAA, 0xBB]);
        assert_eq!(unknown[0].type_name, "UNKNOWN (0x7E)");
        assert_eq!(unknown[0].raw_hex, "04 7E AA BB");
        assert!(unknown[0].note.contains("0x7E"));

        let truncated = d::parse_descriptors(&[18, 0x01, 0x00, 0x02]);
        assert!(truncated[0].note.contains("exceeds"));
        assert_eq!(field(&truncated[0], "bcdUSB").value, "2.00");

        let malformed = d::parse_descriptors(&[0, 0x01, 0x00, 0x00]);
        assert_eq!(malformed[0].type_name, "MALFORMED");
        assert!(malformed[0].note.contains("bLength=0"));
    }

    #[test]
    fn offsets_and_hex_point_at_the_bytes_they_decoded() {
        let raw = hex(CH343_HEX);
        for item in d::flatten(&d::parse_descriptors(&raw)) {
            assert_eq!(
                d::hex_spaced(&raw[item.offset..item.offset + item.length]),
                item.raw_hex
            );
            assert_eq!(&names(item)[..2], ["bLength", "bDescriptorType"]);
        }
        let device = &d::parse_descriptors(&raw)[0];
        for item in &device.fields {
            if item.size > 0 && !item.hex.is_empty() {
                let start = item.offset as usize;
                let bytes = &raw[start..start + item.size as usize];
                let expected = bytes
                    .iter()
                    .rev()
                    .fold(0u64, |acc, b| (acc << 8) | *b as u64);
                assert_eq!(
                    u64::from_str_radix(&item.hex[2..], 16).unwrap(),
                    expected,
                    "{}",
                    item.name
                );
            }
        }
    }

    #[test]
    fn find_descriptors_reaches_nested_levels() {
        let tree = d::parse_descriptors(&hex(EC200A_HEX));
        assert_eq!(d::find_descriptors(&tree, d::ENDPOINT).len(), 9);
        assert_eq!(d::interface_descriptors(&tree).len(), 5);
        assert!(d::find_descriptors(&tree, d::STRING).is_empty());
        assert_eq!(d::usb_class_name(0x42), "");
        assert_eq!(
            d::class_triple_label(0xFF, 0, 0),
            "Vendor Specific (0xFF/0x00/0x00)"
        );
    }
}
