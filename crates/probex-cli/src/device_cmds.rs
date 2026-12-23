//! `list`/`ports`, `usb`, `hwinfo`, `doctor`, `tools`.

use probex_device::usb::descriptors::UsbDescriptor;
use probex_device::usb::model::{UsbNode, UsbTree};
use probex_device::usb::roles::confidence_label;
use probex_device::usb::{self, collect_usb_tree, usb_device_summaries, HwinfoOutput};
use serde_json::Value;

use crate::args::{DoctorArgs, HwinfoArgs, ListArgs, ToolsArgs, UsbArgs};
use crate::output::{cell, render_table, write_json, CliError, CmdResult, Io};

// ── list ─────────────────────────────────────────────────────────────────────

pub fn list(args: ListArgs, io: &mut Io<'_>) -> CmdResult {
    let payload = probex_device::ports::cli_ports_payload(!args.no_enrich)?;
    print_ports(&payload, &args, io)?;
    Ok(0)
}

fn print_ports(payload: &Value, args: &ListArgs, io: &mut Io<'_>) -> std::io::Result<()> {
    let empty = Vec::new();
    let ports = payload
        .get("ports")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let groups = payload
        .get("groups")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let portless = payload
        .get("devices_without_ports")
        .and_then(Value::as_array)
        .unwrap_or(&empty);

    if args.json {
        // `--json` alone is the bare port array; `--device-tree` adds the grouping.
        return if args.device_tree {
            write_json(io, payload)
        } else {
            write_json(io, &Value::Array(ports.clone()))
        };
    }

    if ports.is_empty() {
        writeln!(io.out, "No serial ports found.")?;
        return print_portless(portless, io);
    }

    if args.device_tree {
        for group in groups {
            let name = cell(group.get("name"));
            let rows: Vec<Vec<String>> = group
                .get("ports")
                .and_then(Value::as_array)
                .unwrap_or(&empty)
                .iter()
                .map(|item| {
                    vec![
                        cell(item.get("device")),
                        cell(item.get("friendly_name")),
                        role_cell(item),
                        cell(item.get("description")),
                        vid_pid(item),
                        cell(item.get("location_path")),
                    ]
                })
                .collect();
            write!(
                io.out,
                "{}",
                render_table(
                    &format!("Serial Ports - {name}"),
                    &[
                        "Device",
                        "Name",
                        "Role",
                        "Description",
                        "VID:PID",
                        "Location"
                    ],
                    &rows
                )
            )?;
            writeln!(io.out)?;
        }
        return print_portless(portless, io);
    }

    let rows: Vec<Vec<String>> = ports
        .iter()
        .map(|item| {
            vec![
                cell(item.get("device")),
                cell(item.get("friendly_name")),
                role_cell(item),
                cell(item.get("description")),
                vid_pid(item),
                cell(item.get("manufacturer")),
                cell(item.get("product")),
                cell(item.get("serial_number")),
                cell(item.get("hwid")),
            ]
        })
        .collect();
    write!(
        io.out,
        "{}",
        render_table(
            "Available Serial Ports",
            &[
                "Device",
                "Name",
                "Role",
                "Description",
                "VID:PID",
                "Manufacturer",
                "Product",
                "Serial",
                "HWID"
            ],
            &rows
        )
    )
}

fn vid_pid(item: &Value) -> String {
    [cell(item.get("vid")), cell(item.get("pid"))]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(":")
}

/// The role label, with its confidence spelled out only when it is not `high`.
fn role_cell(port: &Value) -> String {
    let label = cell(port.get("role_label"));
    if label.is_empty() {
        return label;
    }
    let confidence = cell(port.get("role_confidence"));
    if confidence.is_empty() || confidence == "high" {
        label
    } else {
        format!("{label}·{}", confidence_label(&confidence))
    }
}

fn print_portless(devices: &[Value], io: &mut Io<'_>) -> std::io::Result<()> {
    for entry in devices {
        let net = entry
            .get("net")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|v| cell(Some(v)))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let label = entry.get("label").or_else(|| entry.get("id"));
        let usb_path = entry.get("usb_path").or_else(|| entry.get("id"));
        let net_part = if net.is_empty() {
            String::new()
        } else {
            format!(" net={net}")
        };
        writeln!(
            io.out,
            "! {} ({} @ USB {}){net_part}: 无串口",
            cell(label),
            cell(entry.get("vid_pid")),
            cell(usb_path)
        )?;
        let hint = cell(entry.get("hint"));
        if !hint.is_empty() {
            writeln!(io.out, "  {hint}")?;
        }
    }
    Ok(())
}

// ── usb ──────────────────────────────────────────────────────────────────────

pub fn usb(args: UsbArgs, io: &mut Io<'_>) -> CmdResult {
    let tree = collect_usb_tree(!args.no_descriptors, None);
    usb_from_tree(&tree, &args, io)
}

pub(crate) fn usb_from_tree(tree: &UsbTree, args: &UsbArgs, io: &mut Io<'_>) -> CmdResult {
    if let Some(details) = args
        .details
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
    {
        let Some(node) = tree.find(details) else {
            let seen: Vec<&str> = tree
                .walk()
                .into_iter()
                .map(|node| node.id.as_str())
                .collect();
            let mut message = format!("未找到节点 {details}");
            if !seen.is_empty() {
                message.push_str(&format!("\n可用的节点 id：{}", seen.join(", ")));
            }
            return Err(CliError::failed(message));
        };
        if args.json {
            write_json(io, &node.to_json(true))?;
        } else {
            print_usb_node(node, tree, io)?;
        }
        return Ok(0);
    }
    if args.json {
        let mut payload = tree.to_map(!args.no_descriptors);
        payload.insert("devices".into(), Value::Array(usb_device_summaries(tree)));
        write_json(io, &Value::Object(payload))?;
        return Ok(0);
    }
    writeln!(io.out, "{}", tree.format_text(args.all_ports))?;
    Ok(0)
}

fn print_usb_node(node: &UsbNode, tree: &UsbTree, io: &mut Io<'_>) -> std::io::Result<()> {
    writeln!(io.out, "{}  {}", node.label, node.id)?;
    let int = |value: Option<i64>| value.map(|v| v.to_string()).unwrap_or_default();
    let hex4 = |value: Option<i64>| value.map(|v| format!("{v:04x}")).unwrap_or_default();
    let facts: Vec<(&str, String)> = vec![
        ("kind", node.kind.clone()),
        ("usb_path", node.usb_path.clone()),
        ("bus", int(node.bus)),
        ("address", int(node.address)),
        ("port_number", int(node.port_number)),
        ("interface_number", int(node.interface_number)),
        ("state", node.state.clone()),
        ("speed", node.speed.clone()),
        ("vendor", hex4(node.vid)),
        ("product_id", hex4(node.pid)),
        ("class", node.class_triple.clone()),
        ("manufacturer", node.manufacturer.clone()),
        ("product", node.product.clone()),
        ("serial", node.serial.clone()),
        ("driver", node.driver.clone()),
        ("tty", node.tty.join(", ")),
    ];
    let width = facts.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    for (name, value) in facts.iter().filter(|(_, value)| !value.is_empty()) {
        writeln!(io.out, "{name:<width$}  {value}")?;
    }
    for role in &node.roles {
        writeln!(io.out, "\n角色：{}  {}", role.label, role.confidence)?;
        for line in &role.basis {
            writeln!(io.out, "  依据: {line}")?;
        }
        if !role.note.is_empty() {
            writeln!(io.out, "  ! {}", role.note)?;
        }
    }
    for note in &node.notes {
        writeln!(io.out, "! {note}")?;
    }
    let caveats = tree.caveats();
    if !caveats.is_empty() {
        writeln!(io.out)?;
        for line in caveats {
            writeln!(io.out, "{line}")?;
        }
    }
    if node.descriptors.is_empty() {
        return Ok(());
    }
    writeln!(io.out)?;
    for descriptor in &node.descriptors {
        print_descriptor(descriptor, 0, io)?;
    }
    Ok(())
}

fn print_descriptor(
    descriptor: &UsbDescriptor,
    indent: usize,
    io: &mut Io<'_>,
) -> std::io::Result<()> {
    let pad = "  ".repeat(indent);
    let mut title = format!("{pad}{} ({} 字节)", descriptor.type_name, descriptor.length);
    if !descriptor.note.is_empty() {
        title.push_str("  !");
    }
    let rows: Vec<Vec<String>> = descriptor
        .fields
        .iter()
        .map(|field| {
            let label = if field.note.is_empty() {
                field.name.clone()
            } else {
                format!("{}  {}", field.name, field.note)
            };
            vec![label, field.value.clone(), field.hex.clone()]
        })
        .collect();
    write!(
        io.out,
        "{}",
        render_table(&title, &["字段", "值", "原始"], &rows)
    )?;
    if !descriptor.note.is_empty() {
        writeln!(io.out, "{pad}! {}", descriptor.note)?;
    }
    for child in &descriptor.children {
        print_descriptor(child, indent + 1, io)?;
    }
    Ok(())
}

// ── hwinfo ───────────────────────────────────────────────────────────────────

pub fn hwinfo(args: HwinfoArgs, io: &mut Io<'_>) -> CmdResult {
    let format = match args.format.as_str() {
        "json" | "markdown" => args.format.as_str(),
        _ => "text",
    };
    match usb::hwinfo(format)? {
        HwinfoOutput::Json(value) => write_json(io, &value)?,
        HwinfoOutput::Text(text) => writeln!(io.out, "{text}")?,
    }
    Ok(0)
}

// ── doctor ───────────────────────────────────────────────────────────────────

pub fn doctor(args: DoctorArgs, io: &mut Io<'_>) -> CmdResult {
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".into());
    writeln!(io.out, "Current user: {user}")?;
    writeln!(io.out, "Groups: {}", current_group_names().join(", "))?;
    let Some(port) = args.port else {
        writeln!(
            io.out,
            "\nNo port specified. Use `probeterm doctor /dev/ttyUSB0` for details."
        )?;
        return Ok(0);
    };
    writeln!(io.out, "{}", port_permission_report(&port, &user))?;
    Ok(0)
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn current_group_names() -> Vec<String> {
    if cfg!(windows) {
        return Vec::new();
    }
    command_output("id", &["-Gn"])
        .map(|text| text.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default()
}

fn permission_fix_hint(port: &str, owner_group: &str, user: &str) -> String {
    if cfg!(windows) {
        return "\nOn Windows, close other programs using the port (or check Device Manager), then retry.".into();
    }
    format!(
        "\nSuggested fix on Linux:\n  sudo usermod -aG {owner_group} {user}\nThen log out and log back in, or reboot. For a temporary shell-only refresh:\n  newgrp {owner_group}\nThen retry:\n  probeterm monitor {port} --baud 115200"
    )
}

#[cfg(unix)]
fn port_permission_report(port: &str, user: &str) -> String {
    use std::os::unix::fs::MetadataExt;
    let path = std::path::Path::new(port);
    let Ok(meta) = std::fs::metadata(path) else {
        return format!("Port does not exist: {port}");
    };
    let gid = meta.gid();
    let owner_group = group_name(gid).unwrap_or_else(|| gid.to_string());
    let mode = meta.mode() & 0o777;
    let uid: Option<u32> = command_output("id", &["-u"]).and_then(|text| text.parse().ok());
    let gids: Vec<u32> = command_output("id", &["-G"])
        .map(|text| {
            text.split_whitespace()
                .filter_map(|g| g.parse().ok())
                .collect()
        })
        .unwrap_or_default();
    let (read_bit, write_bit) = if uid == Some(0) {
        (0o444, 0o222)
    } else if uid == Some(meta.uid()) {
        (0o400, 0o200)
    } else if gids.contains(&gid) {
        (0o040, 0o020)
    } else {
        (0o004, 0o002)
    };
    let can_read = mode & read_bit != 0;
    let can_write = mode & write_bit != 0;
    let py_bool = |b: bool| if b { "True" } else { "False" };
    let status = if can_read && can_write {
        "OK"
    } else {
        "Permission problem"
    };
    format!(
        "\nPort: {port}\nOwner group: {owner_group}\nMode: 0o{mode:o}\nReadable/Writable by current user: {}/{}\nStatus: {status}\n{}",
        py_bool(can_read),
        py_bool(can_write),
        permission_fix_hint(port, &owner_group, user)
    )
}

#[cfg(unix)]
fn group_name(gid: u32) -> Option<String> {
    let text = std::fs::read_to_string("/etc/group").ok()?;
    text.lines().find_map(|line| {
        let mut parts = line.split(':');
        let name = parts.next()?;
        let _password = parts.next()?;
        let id: u32 = parts.next()?.parse().ok()?;
        (id == gid).then(|| name.to_string())
    })
}

#[cfg(not(unix))]
fn port_permission_report(port: &str, user: &str) -> String {
    format!(
        "\nPort: {port}\nPermission checks are not available on this platform.\n{}",
        permission_fix_hint(port, "unknown", user)
    )
}

// ── tools ────────────────────────────────────────────────────────────────────

pub fn tools(args: ToolsArgs, io: &mut Io<'_>) -> CmdResult {
    use probex_device::protocols::tools as t;
    let workspace = t::default_workspace_dir();
    let workspace = workspace.as_deref();
    let status = t::tools_status(workspace);
    if args.json {
        write_json(io, &status)?;
        return Ok(0);
    }
    let empty = Vec::new();
    let items = status
        .get("tools")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    if items.is_empty() {
        writeln!(io.out, "No tool manifests found.")?;
    } else {
        let rows: Vec<Vec<String>> = items
            .iter()
            .map(|item| {
                let provides = item
                    .get("provides")
                    .and_then(Value::as_array)
                    .map(|p| {
                        p.iter()
                            .map(|v| cell(Some(v)))
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                let state = if item
                    .get("available")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    format!("ok {}", cell(item.get("executable")))
                } else {
                    format!("missing {}", cell(item.get("missing_reason")))
                };
                let feature = cell(item.get("feature"));
                let used_by = if feature.is_empty() {
                    cell(item.get("description"))
                } else {
                    feature
                };
                vec![cell(item.get("name")), provides, state, used_by]
            })
            .collect();
        write!(
            io.out,
            "{}",
            render_table(
                "External tools",
                &["Tool", "Provides", "Status", "Used by"],
                &rows
            )
        )?;
        let missing: Vec<&Value> = items
            .iter()
            .filter(|item| {
                !item
                    .get("available")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
            .collect();
        if !missing.is_empty() {
            writeln!(io.out, "\nTo install the missing ones:")?;
            for item in missing {
                let hint = cell(item.get("install_hint"));
                if !hint.is_empty() {
                    writeln!(io.out, "  {}: {hint}", cell(item.get("name")))?;
                }
            }
        }
        writeln!(
            io.out,
            "\nOverride any entry by creating a manifest of the same name in the workspace tools/ directory."
        )?;
    }
    for path in status
        .get("skipped_manifests")
        .and_then(Value::as_array)
        .unwrap_or(&empty)
    {
        writeln!(io.out, "Skipped (not valid TOML): {}", cell(Some(path)))?;
    }
    writeln!(io.out, "\nManifest search path:")?;
    for (index, root) in status
        .get("roots")
        .and_then(Value::as_array)
        .unwrap_or(&empty)
        .iter()
        .enumerate()
    {
        let root = cell(Some(root));
        let absent = if std::path::Path::new(&root).is_dir() {
            ""
        } else {
            " (absent)"
        };
        writeln!(io.out, "  {}. {root}{absent}", index + 1)?;
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run_list(payload: &Value, json: bool, device_tree: bool) -> String {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let args = ListArgs {
            json,
            device_tree,
            no_enrich: true,
        };
        print_ports(payload, &args, &mut Io::new(&mut out, &mut err)).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn sample() -> Value {
        json!({
            "ports": [{"device": "/dev/ttyUSB0", "description": "Quectel", "hwid": "USB VID:PID=2c7c:0125",
                       "vid": "2c7c", "pid": "0125", "role_label": "AT", "role_confidence": "medium",
                       "tree_group": "EC25"}],
            "groups": [{"name": "EC25", "ports": [{"device": "/dev/ttyUSB0", "vid": "2c7c", "pid": "0125"}]}],
            "devices_without_ports": [{"id": "1-2", "label": "Modem", "vid_pid": "2c7c:0800", "net": ["wwan0"]}],
        })
    }

    #[test]
    fn list_json_is_the_bare_port_array() {
        let parsed: Value = serde_json::from_str(&run_list(&sample(), true, false)).unwrap();
        assert!(parsed.is_array());
        assert_eq!(parsed[0]["device"], "/dev/ttyUSB0");
    }

    #[test]
    fn list_json_device_tree_keeps_the_three_keys() {
        let parsed: Value = serde_json::from_str(&run_list(&sample(), true, true)).unwrap();
        let keys: Vec<&String> = parsed.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["ports", "groups", "devices_without_ports"]);
    }

    #[test]
    fn list_text_shows_role_confidence_and_portless_devices() {
        let text = run_list(&sample(), false, true);
        assert!(text.contains("Serial Ports - EC25"), "{text}");
        assert!(text.contains("2c7c:0125"));
        assert!(
            text.contains("! Modem (2c7c:0800 @ USB 1-2) net=wwan0: 无串口"),
            "{text}"
        );
        let flat = run_list(&sample(), false, false);
        assert!(flat.contains("AT·"), "{flat}");
    }

    #[test]
    fn usb_unknown_node_is_exit_1_with_the_available_ids() {
        let mut tree = UsbTree::new("linux", "test");
        tree.hosts.push(UsbNode::new("usb1", "host", "Host"));
        let args = UsbArgs {
            json: false,
            all_ports: false,
            details: Some("9-9".into()),
            no_descriptors: true,
        };
        let mut out = Vec::new();
        let mut err = Vec::new();
        let error = usb_from_tree(&tree, &args, &mut Io::new(&mut out, &mut err)).unwrap_err();
        assert_eq!(error.code, 1);
        assert!(error.message.contains("未找到节点 9-9"));
        assert!(error.message.contains("usb1"));
    }

    #[test]
    fn usb_json_adds_device_summaries() {
        let mut tree = UsbTree::new("linux", "test");
        tree.hosts.push(UsbNode::new("usb1", "host", "Host"));
        let args = UsbArgs {
            json: true,
            all_ports: false,
            details: None,
            no_descriptors: true,
        };
        let mut out = Vec::new();
        let mut err = Vec::new();
        usb_from_tree(&tree, &args, &mut Io::new(&mut out, &mut err)).unwrap();
        let parsed: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["platform"], "linux");
        assert!(parsed["devices"].is_array());
        assert_eq!(parsed["hosts"][0]["id"], "usb1");
    }
}
