"""Regenerate python_capture/: a capture bundle written by the Python CaptureStore.

    PYTHONDONTWRITEBYTECODE=1 python3 gen_python_capture.py /path/to/probex-main
"""

import json
import shutil
import sys
from datetime import datetime, timedelta
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, sys.argv[1] if len(sys.argv) > 1 else "/tmp/probex-main")

from src.capture_store import CaptureStore, RawLine, decode_raw  # noqa: E402
from src.provenance import CaptureSource  # noqa: E402

here = Path(__file__).resolve().parent / "python_capture"
shutil.rmtree(here, ignore_errors=True)
raw = b"boot ok\r\nAT+CSQ\n+CSQ: 23,99\n\nOK\n"
start = datetime(2026, 1, 2, 3, 4, 5)
lines = [
    RawLine(line_no=l.line_no, text=l.text, raw_bytes=l.raw_bytes, timestamp=start + timedelta(milliseconds=250 * i))
    for i, l in enumerate(decode_raw(raw))
]
capture = CaptureStore(here).create_from_lines(
    lines,
    raw=raw,
    source=CaptureSource(kind="live", port="/dev/ttyUSB0", baudrate=115200, session_id="s-42", holder="agent"),
    started_at=start,
    ended_at=start + timedelta(seconds=2),
    stopped_by="duration",
    capture_id="20260102-030405-abcdef",
)
meta_path = capture.directory / "meta.json"
meta = json.loads(meta_path.read_text(encoding="utf-8"))
meta["raw_path"] = f"/tmp/probex-capture/{capture.capture_id}/raw.bin"
meta_path.write_text(json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8")
(here / "capture_id.txt").write_text(capture.capture_id + "\n", encoding="utf-8")
print(capture.directory)
