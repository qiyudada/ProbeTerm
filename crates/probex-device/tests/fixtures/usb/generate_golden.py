"""Regenerate the golden fixtures for the Rust USB/ports port from the Python original.

Run from anywhere; it needs a checkout of the Python implementation (default
``/tmp/probex-main``, override with ``PROBEX_PY_ROOT``), pyserial, and ``node`` for
the ``app-server.js`` normalisation layer::

    python3 crates/probex-device/tests/fixtures/usb/generate_golden.py

Every fake sysfs tree is built with the *Python tests' own builders*, then dumped as
a declarative spec (``*.spec.json``) that the Rust tests materialise again. Outputs
replace the temporary root with ``<ROOT>`` so both sides compare equal.
"""

from __future__ import annotations

import functools
import json
import os
import re
import subprocess
import sys
import tempfile
import types
from pathlib import Path

PY_ROOT = Path(os.environ.get("PROBEX_PY_ROOT", "/tmp/probex-main")).resolve()
OUT = Path(__file__).resolve().parent
#: Scratch space for the fake trees: inside the repository's (git-ignored) target dir.
SCRATCH = Path(os.environ.get("PROBEX_SCRATCH", OUT.parents[4] / "target" / "usb-golden-scratch"))
SCRATCH.mkdir(parents=True, exist_ok=True)
sys.path[:0] = [str(PY_ROOT), str(PY_ROOT / "tests")]
os.chdir(PY_ROOT)

from src.usb import compositions as c  # noqa: E402
from src.usb import descriptors as d  # noqa: E402
from src.usb import model as m  # noqa: E402
from src.usb import roles as r  # noqa: E402
from src.usb import tree as t  # noqa: E402
from src.usb.backends import linux_sysfs as ls  # noqa: E402
from src.usb.backends import windows_pnp as wp  # noqa: E402

# Never let a workspace composition file leak into the goldens.
c.resolve_corpus_file = lambda *_a, **_k: None

import test_usb_cli as tc  # noqa: E402
import test_usb_descriptors as td  # noqa: E402
import test_usb_model as tm  # noqa: E402
import test_usb_sysfs_backend as sb  # noqa: E402
import test_usb_tree as tt  # noqa: E402
import test_usb_windows_backend as tw  # noqa: E402


def write(name: str, payload: object) -> None:
    (OUT / name).write_text(json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def scrub(value: object, root: Path) -> object:
    text = json.dumps(value, ensure_ascii=False)
    for prefix in sorted({str(root), str(root.resolve())}, key=len, reverse=True):
        text = text.replace(json.dumps(prefix)[1:-1], "<ROOT>")
        # `sort_key` lower-cases the whole device path.
        text = text.replace(json.dumps(prefix.lower())[1:-1], "<root>")
    return json.loads(text)


def dump_tree(root: Path) -> list[dict[str, str]]:
    """Every dir, file and symlink under ``root``, parents first."""

    entries: list[dict[str, str]] = []
    for current, dirs, files in os.walk(root):
        dirs.sort()
        here = Path(current)
        for name in sorted(dirs + files):
            path = here / name
            rel = str(path.relative_to(root))
            if path.is_symlink():
                target = os.readlink(path)
                if os.path.isabs(target):
                    entries.append({"type": "symlink", "path": rel, "root_target": str(Path(target).relative_to(root))})
                else:
                    entries.append({"type": "symlink", "path": rel, "target": target})
            elif path.is_dir():
                entries.append({"type": "dir", "path": rel})
            else:
                entries.append({"type": "file", "path": rel, "hex": path.read_bytes().hex()})
    return entries


def tree_outputs(tree: m.UsbTree) -> dict[str, object]:
    payload = tree.to_dict(include_descriptors=False)
    payload["devices"] = t.usb_device_summaries(tree)
    return {
        "full": tree.to_dict(include_descriptors=True),
        "payload": payload,
        "text": t.format_tree_text(tree),
        "text_all_ports": t.format_tree_text(tree, show_empty_ports=True),
    }


# ── sysfs scenarios ──────────────────────────────────────────────────────────


def sysfs_scenario(name: str, build) -> None:
    with tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
        tmp_path = Path(tmp)
        root = build(tmp_path)
        spec = {"root": str(root.relative_to(tmp_path)), "entries": dump_tree(tmp_path)}
        golden = {
            "with_descriptors": tree_outputs(ls.collect_tree(sysfs_root=root)),
            "without_descriptors": tree_outputs(ls.collect_tree(sysfs_root=root, include_descriptors=False)),
        }
        write(f"{name}.spec.json", spec)
        write(f"{name}.golden.json", scrub(golden, tmp_path))


def backend_pci(tmp_path: Path) -> Path:
    root = sb.build_fake_sysfs(tmp_path)
    devices = sb.devices_of(root)
    pci = tmp_path / "sys" / "devices" / "pci0000:00" / "0000:00:14.0"
    pci.mkdir(parents=True)
    os.symlink("../../../bus/pci", pci / "subsystem")
    (pci / "vendor").write_text("0x8086", encoding="utf-8")
    (pci / "device").write_text("0x9ded", encoding="utf-8")
    os.symlink("../../../bus/pci/drivers/xhci_hcd", pci / "driver")
    os.rename(devices / "usb1", pci / "usb1")
    os.symlink(pci / "usb1", devices / "usb1")
    return root


def backend_degraded(tmp_path: Path) -> Path:
    root = sb.build_fake_sysfs(tmp_path)
    (sb.devices_of(root) / "1-2" / "descriptors").unlink()
    (sb.devices_of(root) / "usb1" / "descriptors").unlink()
    return root


def backend_multi(tmp_path: Path) -> Path:
    root = sb.build_fake_sysfs(tmp_path)
    devices = sb.devices_of(root)
    (devices / "1-2" / "bNumConfigurations").write_text("3", encoding="utf-8")
    iface = devices / "1-2" / "1-2:1.0"
    os.rmdir(iface / "ttyUSB1")
    (iface / "tty" / "ttyACM0").mkdir(parents=True)
    (iface / "net" / "wwan0").mkdir(parents=True)
    (devices / "1-2" / "descriptors").write_bytes(b"")
    for name in ("usb2", "usb10"):
        (devices / name).mkdir()
        (devices / name / "busnum").write_text(name.removeprefix("usb"), encoding="utf-8")
    (devices / "usb11").mkdir()
    # A port whose device link points at nothing that exists.
    broken = devices / "usb1" / "1-0:1.0" / "usb1-port3"
    broken.mkdir()
    os.symlink("../../../1-9", broken / "device")
    return root


def backend_unbound(tmp_path: Path) -> Path:
    root = sb.build_fake_sysfs(tmp_path)
    iface_dir = sb.devices_of(root) / "1-2" / "1-2:1.0"
    os.unlink(iface_dir / "driver")
    os.rmdir(iface_dir / "ttyUSB1")
    return root


def tree_fixture(tmp_path: Path) -> Path:
    root = tt.build_fake_sysfs(tmp_path / "sys")
    iface = root / "bus" / "usb" / "devices" / "1-2" / "1-2:1.0"
    tt.link_tty(root, "ttyUSB1", iface / "ttyUSB1")
    second = tt.add_interface(root, 1, "ttyUSB2")
    tt.link_tty(root, "ttyUSB2", second / "ttyUSB2")
    third = tt.add_interface(root, 3, "ttyUSB3", name="Quectel AT Port")
    tt.link_tty(root, "ttyUSB3", third / "ttyUSB3")
    tt.link_tty(root, "ttyACM7", iface)
    platform_device = root / "devices" / "platform" / "serial8250" / "tty" / "ttyS0"
    platform_device.mkdir(parents=True)
    tt.link_tty(root, "ttyS0", platform_device)
    return root


PORT_QUERIES = ["ttyUSB1", "/dev/ttyUSB2", "ttyUSB3", "ttyACM7", "ttyS0", "ttyUSB9", "", "   "]


def sysfs_tree_scenario() -> None:
    with tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
        tmp_path = Path(tmp)
        root = tree_fixture(tmp_path)
        tree = ls.collect_tree(sysfs_root=root, include_descriptors=False)
        golden = {
            "tree": tree_outputs(tree),
            "port_usb_info": {query: t.port_usb_info(query, tree=tree, sysfs_root=root) for query in PORT_QUERIES},
        }
        write("sysfs_tree.spec.json", {"root": str(root.relative_to(tmp_path)), "entries": dump_tree(tmp_path)})
        write("sysfs_tree.golden.json", scrub(golden, tmp_path))


# ── the serial port listing over the same tree ───────────────────────────────


def ports_scenario() -> None:
    import serial.tools.list_ports_linux as lpl

    from src import cli
    from src import serial_engine as se

    with tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
        tmp_path = Path(tmp)
        root = tree_fixture(tmp_path)
        dev = tmp_path / "dev"
        dev.mkdir()
        for name in ("ttyUSB1", "ttyUSB2", "ttyUSB3", "ttyS0", "ttyS1", "ttyACM7"):
            (dev / name).write_text("", encoding="utf-8")
        (dev / "serial" / "by-id").mkdir(parents=True)
        os.symlink("../../ttyUSB1", dev / "serial" / "by-id" / "usb-Quectel_EC200A-CNAA_ABC123-if00-port0")
        (dev / "serial" / "by-path").mkdir(parents=True)
        os.symlink("../../ttyUSB2", dev / "serial" / "by-path" / "pci-0000:00:14.0-usb-0:2:1.1-port0")

        # pyserial's SysFS hard-codes /sys/class/tty; remap just that prefix.
        real_os = os

        def remap(path: str) -> str:
            return str(root) + "/" + path[len("/sys/"):] if str(path).startswith("/sys/") else path

        shim_path = types.SimpleNamespace(**{k: getattr(real_os.path, k) for k in dir(real_os.path) if not k.startswith("__")})
        shim_path.exists = lambda p: real_os.path.exists(remap(p))
        shim_path.realpath = lambda p: real_os.path.realpath(remap(p))
        shim = types.SimpleNamespace(**{k: getattr(real_os, k) for k in dir(real_os) if not k.startswith("__")})
        shim.path = shim_path
        lpl.os = shim
        try:
            names = ("ttyUSB1", "ttyUSB2", "ttyUSB3", "ttyS0", "ttyACM7")
            system_ports = [lpl.SysFS(str(dev / name)) for name in names]
        finally:
            lpl.os = real_os

        def iter_known(base_dir: str | None = None):
            for prefix in ["ttyUSB", "ttyACM", "ttyS", "ttyAMA", "rfcomm", "ttyGS"]:
                for index in range(0, 64):
                    path = f"{dev}/{prefix}{index}"
                    if os.path.exists(path):
                        yield path
            for pattern in ("ttyUSB*", "ttyACM*", "ttyS*", "ttyAMA*", "rfcomm*", "ttyGS*"):
                for entry in os.listdir(dev):
                    if re.fullmatch(pattern.replace("*", "[0-9]+"), entry) is None:
                        continue
                    path = os.path.join(dev, entry)
                    if os.path.exists(path):
                        yield path
            for sub in ("by-id", "by-path"):
                for entry in os.listdir(dev / "serial" / sub):
                    path = os.path.join(dev / "serial" / sub, entry)
                    if os.path.exists(path):
                        yield path

        se.list_ports.comports = lambda: system_ports
        se._iter_known_serial_device_paths = iter_known
        se.port_usb_info = functools.partial(t.port_usb_info, sysfs_root=root)
        se.platform.system = lambda: "Linux"

        tree = ls.collect_tree(sysfs_root=root, include_descriptors=False)
        payloads = {}
        for enrich in (True, False):
            ports = se.SerialEngine.list_available_ports(enrich=enrich, usb_tree=tree)
            payloads["enriched" if enrich else "fast"] = {
                "ports": ports,
                "groups": cli._build_device_tree_groups(ports),
                "devices_without_ports": t.devices_without_serial(tree),
            }
        fields = ["device", "name", "description", "hwid", "vid", "pid", "serial_number", "location",
                  "manufacturer", "product", "interface"]
        golden = {
            "system_ports": [{key: getattr(port, key) for key in fields} for port in system_ports],
            "cli": payloads,
            "normalized": {key: run_js("normalizePortsPayload", value) for key, value in payloads.items()},
        }
        spec = {"root": str(root.relative_to(tmp_path)), "dev": "dev", "entries": dump_tree(tmp_path)}
        write("ports_linux.spec.json", spec)
        write("ports_linux.golden.json", scrub(golden, tmp_path))


# ── app-server.js ────────────────────────────────────────────────────────────

APP_SERVER = PY_ROOT / "app" / "desktop" / "app-server.js"


def js_source() -> str:
    text = APP_SERVER.read_text(encoding="utf-8")
    return text[text.index("function portDeviceSet(payload)") : text.index("function trimSessionError(")]


def run_js(function: str, *args: object) -> object:
    script = (
        "const path = require('path'); const fs = require('fs');\n"
        + js_source()
        + "\nconst args = JSON.parse(fs.readFileSync(0, 'utf8'));\n"
        + f"process.stdout.write(JSON.stringify({function}(...args)));\n"
    )
    result = subprocess.run(["node", "-e", script], input=json.dumps(list(args)), capture_output=True,
                            text=True, check=True)
    return json.loads(result.stdout) if result.stdout else None


def js_scenario() -> None:
    ports = [
        {"device": "/dev/ttyUSB1", "role": "diag", "role_label": "诊断口（DM）", "role_confidence": "high",
         "role_basis": ["接口号 0"], "friendly_name": "EC200A-CNAA", "aliases": "/dev/serial/by-id/usb-Q-if00|/dev/x"},
        {"device": "  /dev/ttyUSB2 ", "role": "unknown", "role_confidence": "low", "product": "EC200A-CNAA"},
        {"device": "/dev/ttyUSB3", "role": "storage", "description": "Quectel AT Port"},
        {"device": "/dev/ttyUSB4", "role": "Weird-Kind", "role_confidence": "medium", "role_basis": "not a list"},
        {"device": "/dev/ttyUSB5", "description": "Linux console", "aliases": "/dev/serial/by-path/pci-0:1|"},
        {"device": "/dev/ttyUSB6", "hwid": "USB VID:PID=1234:5678 qdloader"},
        {"device": "/dev/ttyUSB7", "friendly_name": "GNSS receiver", "manufacturer": "Acme", "location_path": "1-2",
         "serial_number": "S1", "driver": "option"},
        {"device": "/dev/ttyUSB8", "description": "data port"},
        {"device": "/dev/ttyUSB9", "friendly_name": "  ", "product": "", "description": "", "aliases": ""},
        {"device": "/dev/ttyUSB10", "description": "BAT PORT"},
        {"device": "/dev/ttyUSB11", "description": "Quectel USB AT Port 中文"},
        {"device": ""},
        {"device": None},
        {"device": 0},
        {"device": "/dev/ttyACM0", "role": "cdc-acm", "tree_group": "G1"},
        {"device": "/dev/ttyACM1", "role": "nmea", "tree_group": "  "},
        {"device": "COM5", "role": "at", "role_basis": ["a", "b"], "role_confidence": None},
    ]
    payload_with_groups = {
        "ports": ports[:3],
        "groups": [
            {"name": "A", "extra": 1, "ports": [{"device": "/dev/ttyUSB1"}, {"device": "/dev/missing", "description": "AT"}]},
            {"name": "Empty", "ports": [{"device": ""}]},
            {"name": "NoPorts"},
        ],
        "devices_without_ports": [{"id": "3-4"}, {"id": ""}, {"label": "x"}],
    }
    golden = {
        "ports": ports,
        "enrich": [run_js("enrichSerialPort", port) for port in ports],
        "normalize_array": run_js("normalizePortsPayload", ports),
        "normalize_groups": run_js("normalizePortsPayload", payload_with_groups),
        "normalize_empty": run_js("normalizePortsPayload", {}),
        "alias_summary": {
            text: run_js("aliasSummary", text)
            for text in ["", "/dev/a/b|/dev/serial/by-id/x-y", " /dev/c/ | ", "|", "plain", "/dev/serial/by-path/p|/x/y"]
        },
        "port_device_set": run_js(
            "portDeviceSet",
            {"ports": [{"device": "b"}, {"device": "a"}, {}], "devicesWithoutPorts": [{"id": "z"}, {"id": "y"}]},
        ),
    }
    write("app_server.golden.json", golden)


# ── windows ──────────────────────────────────────────────────────────────────


def windows_scenario() -> None:
    def win_tree(items: list[dict]) -> m.UsbTree:
        tree = m.UsbTree(platform="windows", source="pnp", hosts=wp.build_hosts(items),
                         detail_level=m.DETAIL_TOPOLOGY, detail_note=wp.DETAIL_NOTE)
        tree.warnings.extend(wp._completeness_warnings(items))
        return tree

    single = {
        "instance_id": "USB\\VID_1A86&PID_55D4\\SERIAL",
        "friendly": "USB-SERIAL CH343 (COM7)",
        "port_name": "COM7",
        "service": "CH343SER",
        "compatible_ids": "USB\\Class_FF&SubClass_00&Prot_00",
    }
    hub = {
        "instance_id": "USB\\VID_05E3&PID_0610\\5&1",
        "friendly": "Generic USB Hub",
        "parent": "USB\\ROOT_HUB30\\4&2f0b0a3&0&0",
        "compatible_ids": ["USB\\Class_09&SubClass_00&Prot_02", "USB\\Class_09&SubClass_00", ""],
        "location": "Port_#0003.Hub_#0001",
        "address": 3,
        "status": "Error",
    }
    module = {"instance_id": "USB\\VID_2C7C&PID_0900\\X", "bus_reported": "RG620UA-EU", "parent": hub["instance_id"]}
    unbound = {
        "instance_id": "USB\\VID_2C7C&PID_0900&MI_04\\6&9&0&0004",
        "parent": "USB\\VID_2C7C&PID_0900\\X",
        "device_desc": "RG620",
        "compatible_ids": "USB\\Class_FF&SubClass_FF&Prot_30",
    }
    detached = {"instance_id": "USB\\VID_2C7C&PID_6005&REV_0318&MI_04\\SERIAL", "friendly": "Quectel USB DIAG Port (COM9)"}
    scenarios = {
        "ec200a": tw.EC200A,
        "composite": tt.COMPOSITE,
        "single": [single],
        "mixed": tw.EC200A + [hub, module, unbound],
        "orphan": [dict(tw.EC200A[3], parent="USB\\VID_DEAD&PID_BEEF\\GONE", instance_id="USB\\ORPHAN\\1")],
        "detached": [detached, {"instance_id": "USB\\VID_2C7C&PID_6005\\SERIAL", "friendly": "EC200A"}],
        "duplicate": [tw.EC200A[0], tw.EC200A[0]],
    }
    golden: dict[str, object] = {"items": scenarios, "trees": {}}
    for name, items in scenarios.items():
        tree = win_tree(items)
        out = tree_outputs(tree)
        out["port_usb_info"] = {q: t.port_usb_info(q, tree=tree) for q in ["COM5", "com5", "COM6", "COM7", "COM9", ""]}
        out["find_node"] = {
            q: (lambda n: n.id if n else None)(wp.find_node(tree.hosts, q)) for q in ["COM5", "com6", "COM7", "COM9", ""]
        }
        golden["trees"][name] = out
    golden["parse"] = {
        text: wp.parse_pnp_items(text)
        for text in [
            '{"instance_id": "USB\\\\VID_1234&PID_5678\\\\A"}',
            "",
            "   \n",
            "Get-PnpDevice : 拒绝访问",
            "[1, 2, 3]",
            '{"no_instance_id": true}',
            '[{"instance_id": "USB\\\\X", "hardware_ids": ["USB\\\\Class_FF&SubClass_00&Prot_00", ""]}, {"instance_id": ""}]',
        ]
    }
    write("windows_pnp.golden.json", golden)


# ── descriptors, roles, model ────────────────────────────────────────────────

EXTRA_BLOBS = {
    "unknown": "04 7e aa bb",
    "truncated": "12 01 00 02",
    "malformed": "00 01 00 00",
    "ends_early": "12 01 00 02 ef 02 01 40 7c 2c 05 60 18 03 02 03 04 01 09 02 09",
    "string_langids": "04 03 09 04",
    "string_text": "0c 03 45 00 43 00 32 00 30 00 30 00",
    "string_short": "02 03",
    "string_odd": "05 03 41 00 42",
    "string_three": "03 03 41",
    "bos": "05 0f 16 00 02 07 10 02 06 00 00 00 0a 10 03 00 0e 00 01 0a ff 07",
    "container_id": "14 10 04 00 01 02 03 04 05 06 07 08 09 0a 0b 0c 0d 0e 0f 10 11",
    "container_id_real": "14 10 03 00 01 02 03 04 05 06 07 08 09 0a 0b 0c 0d 0e 0f 10",
    "container_id_short": "08 10 03 00 01 02 03 04",
    "cap_platform": "06 10 05 aa bb cc",
    "cap_tiny": "02 10",
    "hub": "09 29 04 e0 00 32 64 00 ff",
    "hub_short": "07 29 04 01 00 32 64",
    "ss_hub": "0c 2a 04 09 00 32 64 00 00 00 00 00",
    "hid": "09 21 11 01 00 01 22 3f 00",
    "hid_truncated_list": "09 21 11 01 00 03 22 3f 00",
    "ss_companion": "06 30 0f 1f 00 04",
    "iso_endpoint": "07 05 03 0d 00 04 04",
    "interrupt_out": "07 05 04 03 40 00 01",
    "cdc_ethernet": "0d 24 0f 04 00 00 00 00 ea 05 00 00 00",
    "cdc_ncm": "06 24 1a 00 01 00",
    "cdc_unknown_short": "03 24 99",
    "cdc_call_mgmt_none": "05 24 01 03 01",
    "cdc_acm_caps": "04 24 02 0e",
    "cs_endpoint": "03 25 01",
    "cs_endpoint_none": "03 25 00",
    "iad_rndis": "08 0b 00 02 e0 01 03 07",
    "config_self_powered": "09 02 09 00 01 01 00 c0 fa",
    "config_bus_powered": "09 02 09 00 01 01 00 80 32",
    "qualifier": "0a 06 00 02 00 00 00 40 01 00",
    "two_configs": "09 02 12 00 01 01 00 80 32 09 04 00 00 00 ff 00 00 00 12 01 00 02 00 00 00 40 00 00 00 00 00 00 00 00 00 01 09 02 09 00 00 02 00 80 32",
    "loose_before_config": "07 05 81 02 00 02 00 09 04 00 00 01 ff 00 00 00",
    "bad_bcd": "12 01 a0 0b 00 00 00 08 00 00 00 00 00 00 00 00 00 01",
    "truncated_config": "09 02 20 00 02",
    "single_byte": "05",
}


def descriptor_scenario() -> None:
    blobs = {"ec200a": td.EC200A_HEX, "ch343": td.CH343_HEX, "cli_blob": tc.BLOB.hex(" "), "sysfs": sb.BLOB_HEX}
    blobs.update(EXTRA_BLOBS)
    golden: dict[str, object] = {"blobs": {}}
    for name, text in blobs.items():
        raw = bytes.fromhex(text)
        parsed = d.parse_descriptors(raw)
        golden["blobs"][name] = {
            "hex": raw.hex(),
            "parsed": [item.to_dict() for item in parsed],
            "text": [item.format_text() for item in parsed],
        }
    golden["class_triple_labels"] = {
        f"{a:02x}/{b:02x}/{p:02x}": d.class_triple_label(a, b, p)
        for a, b, p in [(0x42, 0, 0), (0xFF, 0, 0), (0xE0, 1, 1), (0xE0, 2, 1), (0xE0, 1, 3), (0xE0, 5, 1),
                        (0x02, 2, 1), (0x00, 0, 0), (0xE0, 3, 0)]
    }
    write("descriptors.golden.json", golden)


EC200A_TABLE = c.ModuleComposition(
    vid_pid="2c7c:6005",
    name="Quectel EC200A",
    interfaces={
        3: c.InterfaceComposition(role=r.DIAG, label="诊断口（DM）", note="手册第 3 章"),
        2: c.InterfaceComposition(role=r.NMEA, label="定位口"),
        5: c.InterfaceComposition(role="weird", label=""),
        6: c.InterfaceComposition(role="at", label=""),
    },
    source="用户提供的模块手册 2026-09",
)


def role_vectors() -> list[tuple[dict, bool]]:
    vectors: list[tuple[dict, bool]] = []
    strings = ["Marvell DIAG", "DM Port", "AT Port", "NMEA", "GNSS Receiver", "Modem", "ADB Interface", "Bluetooth",
               "Audio", "Mass Storage", "HID Keyboard", "RNDIS Ethernet Data", "CDC ACM Data", "Vendor Thing 9000",
               "DATA", "ADM", "at commands", "Remote NDIS", "Quectel Video", "Printer", "  ", "LAN", "BT",
               "ÄT diag", "诊断 DIAG 口"]
    for text in strings:
        vectors.append(({"interface_number": 1, "class_code": 0xFF, "interface_string": text, "driver": "option"}, False))
    for triple in [(0x09, 0, 0), (0x02, 2, 1), (0x02, 1, 0), (0x02, 6, 0), (0x0A, 0, 0), (0x08, 6, 0x50),
                   (0x03, 1, 1), (0x01, 1, 0), (0x07, 1, 2), (0x0E, 1, 0), (0xE0, 1, 1), (0xE0, 1, 3), (0xFF, 0, 0),
                   (0x00, 0, 0), (0xDC, 1, 1)]:
        vectors.append(({"interface_number": 0, "class_code": triple[0], "subclass": triple[1],
                         "protocol": triple[2]}, False))
    for driver in ["ftdi_sio", "cp210x", "ch341", "CH343SER", "cdc_acm", "usbser", "option", "qcserial", "sierra",
                   "rndis_host", "Rndis", "usbhid", " ", "usb-storage"]:
        vectors.append(({"interface_number": 0, "class_code": 0xFF, "driver": driver}, False))
    for number in [2, 3, 4, 5, 6]:
        vectors.append(({"interface_number": number, "class_code": 0xFF, "driver": "option"}, True))
        vectors.append(({"interface_number": number, "class_code": 0xFF, "interface_string": "Marvell DIAG",
                         "driver": "option"}, True))
    vectors.append(({"interface_number": 0, "class_code": 0x08, "subclass": 6, "protocol": 0x50,
                     "interface_string": "RNDIS Ethernet Data"}, False))
    vectors.append(({"interface_number": 2, "class_code": 0xFF, "interface_string": "Quectel USB AT Port",
                     "driver": "option", "string_source": "Windows 设备友好名",
                     "string_is_device_declared": False}, False))
    vectors.append(({"interface_number": 0, "class_code": 0x02, "subclass": 2, "protocol": 1,
                     "interface_string": "Modem", "driver": "cdc_acm"}, False))
    return vectors


def roles_scenario() -> None:
    out = []
    for kwargs, with_table in role_vectors():
        role = r.classify_interface(r.InterfaceFacts(**kwargs), composition=EC200A_TABLE if with_table else None)
        out.append({"facts": kwargs, "composition": with_table, "role": role.to_dict()})
    golden = {
        "composition": {
            "vid_pid": EC200A_TABLE.vid_pid,
            "name": EC200A_TABLE.name,
            "source": EC200A_TABLE.source,
            "interfaces": {str(k): [v.role, v.label, v.note] for k, v in EC200A_TABLE.interfaces.items()},
        },
        "vectors": out,
    }
    write("roles.golden.json", golden)


def model_scenario() -> None:
    model_tree = tm.sample_tree()
    model_tree.configuration_note = "配置说明"
    model_tree.warnings = ["警告一"]
    cases = {
        "network_only": tt._module(
            "3-4.2",
            tt._iface("3-4.2", 0, "02/0D/00", "cdc_ncm", net=["enx5ae7c54b08a5"]),
            tt._iface("3-4.2", 1, "0A/00/01", "cdc_ncm"),
        ),
        "unbound": tt._module("3-4.2", tt._iface("3-4.2", 2, "FF/00/00"), tt._iface("3-4.2", 3, "FF/00/00")),
        "hid": tt._module("3-1", tt._iface("3-1", 0, "03/01/02", "usbhid"), product="Mouse"),
        "serial": tt._module(
            "3-4.1",
            tt._iface("3-4.1", 0, "E0/01/03", "rndis_host", net=["usb0"]),
            tt._iface("3-4.1", 2, "FF/00/00", "option", tty=["ttyUSB1"]),
            product="EC200A-CNAA",
        ),
        "no_interfaces": tt._module("3-9", product=""),
        "unbound_unnumbered": tt._module("3-5", m.UsbNode(id="3-5:1.0", kind=m.INTERFACE, label="x")),
    }
    golden = {
        "model": tree_outputs(model_tree),
        "model_caveats": model_tree.caveats(),
        "cli_full": tree_outputs(tc.sample_tree()),
        "cli_topology": tree_outputs(tc.sample_tree(detail_level=m.DETAIL_TOPOLOGY)),
        "empty": m.UsbTree(platform="linux", source="sysfs").format_text(),
        "empty_with_caveats": m.UsbTree(platform="linux", source="sysfs", warnings=["w"],
                                        configuration_note="c").format_text(),
        "summary_inputs": {name: tree.to_dict() for name, tree in cases.items()},
        "summaries": {name: t.usb_device_summaries(tree) for name, tree in cases.items()},
    }
    windows_unbound = tt._module("3-4.2", tt._iface("3-4.2", 2, "FF/00/00"))
    windows_unbound.platform = "windows"
    golden["summary_inputs"]["windows_unbound"] = windows_unbound.to_dict()
    golden["summaries"]["windows_unbound"] = t.usb_device_summaries(windows_unbound)
    write("model.golden.json", golden)


def hwinfo_scenario() -> None:
    from src import hwinfo as hw

    full = hw.HwinfoReport(
        uname="Linux box 6.8.0 x86_64", os_release="Ubuntu 22.04.4 LTS 22.04", hostname="box",
        cpu_model="Intel(R) Core(TM) i7 (8 cores)", memory_total="16318196 kB",
        tty_devices=["crw-rw---- 1 root dialout 188, 0 /dev/ttyUSB0", "--- by-id ---", "lrwxrwxrwx x -> ../../ttyUSB0"],
        usb_serial=["Bus 003 Device 006: ID 1a86:7523 QinHeng Electronics CH340 serial converter"],
        pci_serial=["00:16.3 Serial controller: Intel KT"], kernel_modules=["ch341 24576 1", "usbserial 69632 3 ch341"],
        dmesg_serial="[1.0] usb 3-3.1: ch341-uart converter now attached to ttyUSB0", disk_usage="Filesystem Size\n/dev/sda 100G",
        dmidecode_system="System Information", collected_at="2026-12-04T16:20:29+0800",
        errors=["dmidecode requires root privileges — skipped"],
    )
    empty = hw.HwinfoReport()
    reports = {"full": full, "empty": empty}
    golden: dict[str, object] = {"reports": {}, "parsers": {}}
    for name, report in reports.items():
        golden["reports"][name] = {
            "fields": {key: getattr(report, key) for key in report.__dataclass_fields__},
            "json": hw.format_hwinfo(report, "json"),
            "markdown": hw.format_hwinfo(report, "markdown"),
            "text": hw.format_hwinfo(report, "text"),
        }

    def collect(collector, field, **patches):
        report = hw.HwinfoReport()
        saved = {key: getattr(hw, key) for key in patches}
        try:
            for key, value in patches.items():
                setattr(hw, key, value)
            collector(report)
        finally:
            for key, value in saved.items():
                setattr(hw, key, value)
        return getattr(report, field)

    os_release = [
        'NAME="Ubuntu"\nVERSION_ID="22.04"\nPRETTY_NAME="Ubuntu 22.04.4 LTS"\nID=ubuntu',
        'PRETTY_NAME="Debian GNU/Linux 12 (bookworm)"\nVERSION_ID="12"',
        "ID=alpine\nNAME=Alpine",
        "",
    ]
    cpuinfo = [
        "processor\t: 0\nmodel name\t: Intel(R) Xeon(R)\nprocessor\t: 1\nmodel name\t: Intel(R) Xeon(R)",
        "processor\t: 0\nHardware\t: BCM2835",
        "",
    ]
    lsusb = [
        "Bus 001 Device 001: ID 1d6b:0002 Linux Foundation 2.0 root hub\nBus 003 Device 006: ID 1a86:7523 QinHeng CH341 serial",
        "\n".join(f"Bus 001 Device {i:03d}: ID 1d6b:0002 hub" for i in range(40)),
    ]
    golden["parsers"]["os_release"] = [
        [text, collect(hw._collect_os_release, "os_release", _read_file=lambda _p, t=text: t)] for text in os_release
    ]
    golden["parsers"]["cpuinfo"] = [
        [text, collect(hw._collect_cpu, "cpu_model", _read_file=lambda _p, t=text: t)] for text in cpuinfo
    ]
    golden["parsers"]["lsusb"] = [
        [text, collect(hw._collect_usb_serial, "usb_serial", _run=lambda _c, t=text: (t.strip(), "", 0))] for text in lsusb
    ]
    write("hwinfo.golden.json", golden)


def main() -> None:
    sysfs_scenario("sysfs_backend", sb.build_fake_sysfs)
    sysfs_scenario("sysfs_backend_pci", backend_pci)
    sysfs_scenario("sysfs_backend_degraded", backend_degraded)
    sysfs_scenario("sysfs_backend_multi", backend_multi)
    sysfs_scenario("sysfs_backend_unbound", backend_unbound)
    sysfs_tree_scenario()
    ports_scenario()
    js_scenario()
    windows_scenario()
    descriptor_scenario()
    roles_scenario()
    model_scenario()
    hwinfo_scenario()


if __name__ == "__main__":
    main()
