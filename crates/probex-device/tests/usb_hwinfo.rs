//! The hardware snapshot's parsers and formatters (port of `src/hwinfo.py`), pinned
//! against the Python formatter output for the same reports.

mod usb_support;

mod usb_hwinfo {
    use probex_device::usb::hwinfo::{
        filter_usb_serial, format_hwinfo, hwinfo_payload_for, parse_cpuinfo, parse_os_release,
        HwinfoOutput, HwinfoReport,
    };
    use serde_json::Value;

    use super::usb_support::fixture;

    fn strings(value: &Value) -> Vec<String> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_str().unwrap().to_string())
            .collect()
    }

    fn report(fields: &Value) -> HwinfoReport {
        let text = |key: &str| fields[key].as_str().unwrap().to_string();
        HwinfoReport {
            uname: text("uname"),
            os_release: text("os_release"),
            hostname: text("hostname"),
            cpu_model: text("cpu_model"),
            memory_total: text("memory_total"),
            tty_devices: strings(&fields["tty_devices"]),
            usb_serial: strings(&fields["usb_serial"]),
            pci_serial: strings(&fields["pci_serial"]),
            kernel_modules: strings(&fields["kernel_modules"]),
            dmesg_serial: text("dmesg_serial"),
            disk_usage: text("disk_usage"),
            dmidecode_system: text("dmidecode_system"),
            collected_at: text("collected_at"),
            errors: strings(&fields["errors"]),
        }
    }

    #[test]
    fn formats_match_python() {
        let golden = fixture("hwinfo.golden.json");
        for (name, case) in golden["reports"].as_object().unwrap() {
            let report = report(&case["fields"]);
            for format in ["json", "markdown", "text"] {
                assert_eq!(
                    format_hwinfo(&report, format),
                    case[format].as_str().unwrap(),
                    "{name} {format}"
                );
            }
            let parsed: Value = serde_json::from_str(case["json"].as_str().unwrap()).unwrap();
            assert_eq!(
                hwinfo_payload_for(&report, "json"),
                HwinfoOutput::Json(parsed)
            );
            let markdown = format!("{}\n", case["markdown"].as_str().unwrap());
            assert_eq!(
                hwinfo_payload_for(&report, "markdown"),
                HwinfoOutput::Text(markdown)
            );
            let text = format!("{}\n", case["text"].as_str().unwrap());
            assert_eq!(
                hwinfo_payload_for(&report, "anything-else"),
                HwinfoOutput::Text(text)
            );
        }
    }

    #[test]
    fn parsers_match_python() {
        let golden = fixture("hwinfo.golden.json");
        for pair in golden["parsers"]["os_release"].as_array().unwrap() {
            assert_eq!(
                parse_os_release(pair[0].as_str().unwrap()),
                pair[1].as_str().unwrap()
            );
        }
        for pair in golden["parsers"]["cpuinfo"].as_array().unwrap() {
            assert_eq!(
                parse_cpuinfo(pair[0].as_str().unwrap()),
                pair[1].as_str().unwrap()
            );
        }
        for pair in golden["parsers"]["lsusb"].as_array().unwrap() {
            assert_eq!(
                filter_usb_serial(pair[0].as_str().unwrap()),
                strings(&pair[1])
            );
        }
    }
}
