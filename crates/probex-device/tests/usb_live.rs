//! Live dumps of this machine's payloads, for comparison with the Python CLI run on
//! the same machine. Ignored by default (the output depends on what is plugged in):
//!
//! ```text
//! PROBEX_LIVE_OUT=target/usb-live cargo test -p probex-device --test usb_live -- --ignored
//! ```

mod usb_live {
    use std::path::PathBuf;

    use probex_device::ports::{cli_ports_payload, list_ports_payload};
    use probex_device::usb::{hwinfo, tree_payload, HwinfoOutput};
    use serde_json::Value;

    fn out_dir() -> PathBuf {
        let dir = std::env::var("PROBEX_LIVE_OUT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("usb-live"));
        std::fs::create_dir_all(&dir).expect("live output dir");
        dir
    }

    fn dump(name: &str, value: &Value) {
        let text = serde_json::to_string_pretty(value).expect("json");
        std::fs::write(out_dir().join(name), text + "\n").expect("write");
    }

    #[test]
    #[ignore = "reads this machine's USB bus; run with --ignored to dump payloads"]
    fn dump_live_payloads() {
        let tree = tree_payload(None).expect("tree");
        dump("usb_tree.json", &tree);
        let mut full = probex_device::usb::collect_usb_tree(true, None).to_map(true);
        full.insert(
            "devices".into(),
            Value::Array(probex_device::usb::usb_device_summaries(
                &probex_device::usb::collect_usb_tree(true, None),
            )),
        );
        dump("usb_full.json", &Value::Object(full));
        for node in std::env::var("PROBEX_LIVE_NODES")
            .unwrap_or_default()
            .split(',')
            .filter(|id| !id.is_empty())
        {
            dump(
                &format!("usb_details_{}.json", node.replace([':', '/'], "_")),
                &tree_payload(Some(node)).expect("node"),
            );
        }
        dump(
            "list_enriched.json",
            &cli_ports_payload(true).expect("list"),
        );
        dump("list_fast.json", &cli_ports_payload(false).expect("list"));
        dump(
            "api_ports_enriched.json",
            &list_ports_payload(true).expect("ports"),
        );
        dump(
            "api_ports_fast.json",
            &list_ports_payload(false).expect("ports"),
        );
        if let HwinfoOutput::Json(value) = hwinfo("json").expect("hwinfo") {
            dump("hwinfo.json", &value);
        }
        dump(
            "signature.json",
            &serde_json::json!({ "signature": probex_device::usb::signature() }),
        );
    }
}
