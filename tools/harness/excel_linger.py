"""Does Excel go away after the user closes it? (2026-10-02 install test finding)

    python tools/harness/excel_linger.py [edit]

With the OctoAgent panel shown: click the Excel tile (new workbook, panel docks), optionally let
the scripted model edit it (`edit`, needs mock_model.py), close Excel like a person through the
object model, then report how long EXCEL.EXE stays.
"""
from __future__ import annotations

import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from fg_test import TILE, Panel, close_office, om_read, run_step  # noqa: E402
from oahx import Hx  # noqa: E402


def excel_alive() -> bool:
    out = subprocess.run(["tasklist", "/fo", "csv", "/nh", "/fi", "imagename eq EXCEL.EXE"],
                         capture_output=True, text=True, errors="replace").stdout
    return "excel.exe" in out.lower()


def main() -> int:
    edit = "edit" in sys.argv[1:]
    with Hx("excel-linger") as hx:
        panel = Panel(hx)
        if not panel.click(TILE["excel"]):
            raise SystemExit("tile not found")
        deadline = time.time() + 90
        while time.time() < deadline and not om_read("excel").get("ok"):
            time.sleep(3)
        time.sleep(6)
        if edit:
            r = run_step(panel, "excel", 1, "[mock:excel] 写表", lambda _r: "")
            print("edit step:", r["ok"], r["secs"], "s", flush=True)
        print("close:", close_office("excel"), flush=True)
        t0 = time.time()
        while excel_alive() and time.time() - t0 < 120:
            time.sleep(2)
        alive = excel_alive()
        print(f"EXCEL.EXE {'still there' if alive else 'gone'} after {round(time.time() - t0)} s", flush=True)
        return 1 if alive else 0


if __name__ == "__main__":
    sys.exit(main())
