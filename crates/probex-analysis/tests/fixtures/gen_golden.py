"""Regenerate golden fixtures from the Python reference implementation.

Usage: PYTHONDONTWRITEBYTECODE=1 python3 gen_golden.py /path/to/probex-main
Writes golden_python.json next to this file.
"""
import json
import sys
import tempfile
from dataclasses import asdict
from datetime import datetime, timedelta
from pathlib import Path

ROOT = Path(sys.argv[1])
sys.path.insert(0, str(ROOT))

from src import purity  # noqa: E402
from src.capture_store import RawLine, decode_raw  # noqa: E402
from src.provenance import CaptureSource, Provenance  # noqa: E402
from src.sms_pdu_codec import decode_pdu, encode_pdu  # noqa: E402
from src.cli import _parse_optional_int  # noqa: E402
from src.observe_config import parse_observe_config, dry_run_summary  # noqa: E402
from src.observe import ObserveEngine, format_report_markdown  # noqa: E402
from src.models import LogRecord, SessionMetadata, TrackedEvent, TrackingReport  # noqa: E402
from src.log_tracker import LogTracker  # noqa: E402
from src.tracking_report import TrackingReportFormatter  # noqa: E402
from src.context_packer import ContextPacker  # noqa: E402
from src.ai_export import build_ai_prompt_from_log  # noqa: E402
from src.quick_commands import load_quick_commands  # noqa: E402
from src.skill_kb import SkillKnowledgeBase  # noqa: E402

HERE = Path(__file__).resolve().parent
out: dict = {}

# --- SMS -------------------------------------------------------------------
encode_cases = [
    ["8613800138000", "Hello", "", None],
    ["+8613800138000", "Hello World!", "+8613012345000", None],
    ["8613800138000", "你好", "", None],
    ["8613800138000", "Hello", "", "0x08"],
    ["8613800138000", "{hello}[]~^\\|€", "", None],
    ["8613800138000", "A" * 160, "", None],
    ["8613800138000", "B" * 300, "", None],
    ["8613800138000", "中\x00test", "", None],
    ["8613800138000", "😀 emoji", "", None],
    ["8613800138000", "中文", "", "0"],
    ["8613800138000", "abc", "", "08"],
    ["8613800138000", "abc", "", "-1"],
    ["8613800138000", "abc", "", "4"],
    ["abc", "abc", "", None],
    ["8613800138000", "abc", "smsc", None],
    ["123", "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞÆæßÉ !\"#¤%&'()*+,-./:;<=>?¡ÄÖÑÜ§¿äöñüà", "", None],
]
enc = []
for da, text, smsc, dcs in encode_cases:
    try:
        result = encode_pdu(da=da, text=text, smsc=smsc, dcs=_parse_optional_int(dcs))
        enc.append({"input": [da, text, smsc, dcs], "ok": asdict(result)})
    except ValueError as exc:
        enc.append({"input": [da, text, smsc, dcs], "error": str(exc)})
out["sms_encode"] = enc

S = "0D91683110325400F0"
O = "0D91683108108300F0"
T = "26071014300040"
decode_cases = [
    S + "00" + O + "0000" + T + "05C8329BFD06",
    "+CMGL: 1,1,,26\r\n" + S + "00" + O + "0000" + T + "05C8329BFD06",
    "+CMGR: 1,,26\n" + S + "00" + O + "0000" + T + "05C8329BFD06",
    "+CMGL: 1,1,," + S + "00" + O + "0000" + T + "05C8329BFD06",
    S + "00" + O + "0008" + T + "044F60597D",
    S + "00" + O + "0008" + T + "054F60597D00",
    S + "00" + O + "0018" + T + "02D83D",
    S + "00" + O + "0004" + T + "03010203",
    S + "00" + O + "0010" + T + "05C8329BFD06",
    S + "00" + O + "00F0" + T + "05C8329BFD06",
    S + "00" + O + "0033" + T + "05C8329BFD06",
    S + "40" + O + "0000" + T + "0A0500030102016834",
    "00" + "00" + "0B813118018300F0" + "0000" + T + "05C8329BFD06",
    "00" + "00" + "00" + "0000" + T + "00",
    S + "00" + O + "0000" + "26131014300040" + "00",
    S + "00" + O + "0000" + "26023014300040" + "00",
    S + "00" + O + "0000" + "26071025300040" + "00",
    S + "00" + O + "0000" + "260710143000FF" + "00",
    S + "00" + O + "0000" + "26071014300060" + "00",
    "079",
    "ZZZZ",
    "",
    "0011000D91683108108300F00000",
    S,
    S + "00" + O + "00",
    "0791683110325400F0" + "02" + "00",
    S + "00" + O + "0000" + T + "07" + "1B141B28",
]
dec = []
for pdu in decode_cases:
    try:
        result = decode_pdu(pdu)
        payload = asdict(result)
        payload["scts"] = result.scts.isoformat()
        dec.append({"input": pdu, "ok": payload})
    except ValueError as exc:
        dec.append({"input": pdu, "error": str(exc)})
    except Exception as exc:  # traceback upstream
        dec.append({"input": pdu, "error": f"{type(exc).__name__}: {exc}"})
out["sms_decode"] = dec

# --- purity ----------------------------------------------------------------
render_cases = [
    "[10:00:10.000] modem boot\n",
    "[   12.345678] usb 1-1: new high-speed USB device\n",
    "".join(f"[10:00:10.{t:03d}] link down\n" for t in range(0, 50, 10)),
    "".join(f"[10:00:10.{t:03d}] retry n={t}\n" for t in range(0, 60, 10)),
    "[10:00:00.000] a\n\xff\n[10:00:09.000] b\n",
    "[2026-09-20 10:00:00] boot\n[2026-09-20T10:00:05.5] up\n[2026-13-20 10:00:06] bad\nplain\nplain\nplain\n[10:00:05.000] up\n[10:00:01.000] reset\n",
    "\x1b[31mERROR\x1b[0m\x07 done\n\x1b]0;title\x07x\n\x1b(Bq\n",
    "[10:00:00] a\n[10:00:00] a\n[10:00:00] a\n[10:00:30] a\n[10:00:30] a\n[10:00:30] a\n",
]
renders = []
for raw in render_cases:
    raw_b = raw.encode("utf-8", errors="surrogateescape") if "\xff" not in raw else raw.encode("latin-1")
    norm = purity.normalize(decode_raw(raw_b))
    runs = purity.fold_runs(norm.lines)
    renders.append({
        "raw_hex": raw_b.hex(),
        "body": purity.render_body(runs),
        "decode": norm.decode.to_dict(),
        "gaps": [g.to_dict() for g in norm.gaps],
        "timeline": norm.timeline,
    })
out["purity_render"] = renders

entries = [("[10:00:00.000] modem boot", 0.0)]
entries += [("[10:00:01.000] +CREG: 2", 1.0 + i * 0.1) for i in range(40)]
entries.append(("[10:00:20.000] kernel panic - not syncing", 20.0))
entries += [("[10:00:21.000] link down", 21.0 + i * 0.1) for i in range(40)]
raw_text = "\n".join(t for t, _ in entries) + "\n"
base = datetime(2026, 9, 20, 10, 0, 0)

from src.capture_store import CaptureStore  # noqa: E402

digests = {}
with tempfile.TemporaryDirectory(dir=HERE) as tmp:
    store = CaptureStore(root=Path(tmp) / "captures")
    for level, kwargs in [
        ("L1", {}), ("L2", {}), ("L3", {}), ("L4", {}),
        ("L3", {"focus": [{"name": "creg", "pattern": r"\+CREG:\s*\d", "is_regex": True}], "max_events": 5}),
        ("L2", {"since_line": 40, "until_line": 45}),
        ("L3", {"context_lines": 2, "focus": ["link down"]}),
    ]:
        cap = store.create(
            raw=raw_text.encode(),
            lines=[RawLine(line_no=i, text=t, timestamp=base + timedelta(seconds=o)) for i, (t, o) in enumerate(entries, 1)],
            source=CaptureSource(kind="live", port="/dev/ttyUSB0", baudrate=115200),
            started_at=base, ended_at=base + timedelta(seconds=25), stopped_by="duration",
            capture_id="cap-fixed",
        )
        cap.provenance.raw_path = "/fixed/raw.bin"
        d = purity.build_digest(cap, level=level, **kwargs)
        key = level + ("" if not kwargs else "-" + "-".join(sorted(kwargs)))
        digests[key] = {"kwargs": kwargs, "level": level, "dict": d.to_dict(), "markdown": d.to_markdown()}
out["purity_digest"] = {"entries": entries, "digests": digests}

# --- observe ---------------------------------------------------------------
yaml_text = """session: golden
port: /dev/ttyUSB0
baudrate: 921600
capture_duration: 0
watch:
  - name: errors
    pattern: "ERROR"
    context_lines: 2
    group: err
  - name: cme
    pattern: '\\+CME ERROR: \\d+'
    is_regex: true
    context_lines: 1
    group: err
    severity: critical
  - name: boot
    pattern: boot
    context_lines: 0
expect:
  - pattern: "init_done"
    hint: "should init"
  - pattern: "never_there"
    is_regex: true
    hint: "missing"
absence:
  - pattern: "TIMEOUT"
    hint: "no timeout"
"""
log_lines = [
    "boot start", "INFO a", "ERROR one", "+CME ERROR: 50", "INFO b", "TIMEOUT x",
    "init_done", "TIMEOUT y", "ERROR two", "INFO c", "TIMEOUT z", "TIMEOUT w", "boot again",
]
with tempfile.TemporaryDirectory(dir=HERE) as tmp:
    yp = Path(tmp) / "observe.yaml"
    yp.write_text(yaml_text, encoding="utf-8")
    cfg = parse_observe_config(yp)
    cfg.config_dir = Path("/fixed/dir")
    summary = dry_run_summary(cfg)
    engine = ObserveEngine(cfg)
    engine.start()
    for i, line in enumerate(log_lines):
        engine.on_line(LogRecord(timestamp=datetime(2026, 7, 16, 10, 0, 0) + timedelta(milliseconds=1500 * i), text=line))
    engine.stop()
    engine._start_time = None
    report = engine.generate_report()
    out["observe"] = {
        "yaml": yaml_text,
        "lines": log_lines,
        "summary": summary,
        "markdown": format_report_markdown(report),
    }

# --- tracker ---------------------------------------------------------------
tracker = LogTracker("err", window_size=2, max_events=3, metadata=SessionMetadata(module="RG255AA", port="COM3", baudrate=115200))
tracker._session_start = datetime(2026, 7, 15, 14, 0, 0)
tlines = ["ok", "ERR | `pipe`", "x", "err 2", "y", "z", "  Err three with a very long text " + "q" * 90 + "  ", "w", "err4", "err5"]
for i, line in enumerate(tlines):
    tracker.on_line(LogRecord(timestamp=datetime(2026, 7, 15, 14, 0, 0) + timedelta(seconds=7 * i), text=line))
rep = tracker.generate_report()
rep.session_end = datetime(2026, 7, 15, 15, 2, 3)
out["tracker"] = {"lines": tlines, "markdown": TrackingReportFormatter.to_markdown(rep)}

# --- context + export -------------------------------------------------------
with tempfile.TemporaryDirectory(dir=HERE) as tmp:
    log = Path(tmp) / "serial.log"
    log_text = "[10:00:00] boot\r\nwatchdog reset\rAT timeout\n+CREG: 0,2\nplain\n" + "\n".join(f"line {i}" for i in range(60)) + "\nKernel panic - not syncing\n"
    log.write_bytes(log_text.encode())
    packer = ContextPacker(window_radius=3)
    pkg = packer.build_from_log(log, metadata=SessionMetadata(module="RG255AA", sdk_version="v2.1", port="COM3", baudrate=115200, started_at=datetime(2026, 1, 2, 3, 4, 5), extra={"protocol": "serial"}))
    ctx_md = packer.to_markdown(pkg).replace(str(log), "<LOG>")
    prompt = build_ai_prompt_from_log(log, metadata=SessionMetadata(module="RG255AA", port="COM3", baudrate=115200), workspace_paths=[Path("/ws/sdk")], max_log_chars=120)
    out["context"] = {"log_text": log_text, "markdown": ctx_md}
    out["export"] = {
        "log_text": log_text,
        "prompt": prompt.prompt.replace(str(log), "<LOG>"),
        "truncated": prompt.truncated,
        "line_count": prompt.line_count,
        "events": len(prompt.events),
    }

# --- quick commands / skill kb ---------------------------------------------
repo = HERE.parents[3]
out["quick_commands_default"] = load_quick_commands(repo / ".probeX/commands/quick-at.md")
kb = SkillKnowledgeBase([repo / "assets/knowledge"])
out["skill_kb"] = {
    q: [{"rel": str(r.path.relative_to(repo / "assets/knowledge")), "title": r.title, "score": r.score, "snippet": r.snippet} for r in kb.search(q)]
    for q in ["error", "AT CME", "data", "uart"]
}

(HERE / "golden_python.json").write_text(json.dumps(out, ensure_ascii=False, indent=1), encoding="utf-8")
print("ok")
