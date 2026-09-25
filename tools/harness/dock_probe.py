"""Measure docking / dragging behaviour on the real desktop with a disposable Notepad target.

    python tools/harness/dock_probe.py

Needs OctoAgent running with its panel shown (`octoagent.exe --show`). Uses real pointer input
(foreground drags) for a few seconds. Prints every measured rectangle and a PASS/FAIL per check.
"""
from __future__ import annotations

import json
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from oahx import Hx, foreground  # noqa: E402


def rect(hx: Hx, pid: int, wid: int) -> dict:
    for w in hx.windows(pid):
        if w.get("window_id") == wid:
            b = w["bounds"]
            return {"x": round(b["x"]), "y": round(b["y"]), "w": round(b["width"]), "h": round(b["height"]), "z": w.get("z_index")}
    return {}


def drag(hx: Hx, pid: int, wid: int, fx: int, fy: int, tx: int, ty: int, ms: int = 900) -> dict:
    return hx.call("drag", pid=pid, window_id=wid, from_x=fx, from_y=fy, to_x=tx, to_y=ty,
                   duration_ms=ms, steps=30, delivery_mode="foreground")


def main() -> int:
    results = []

    def check(name: str, ok: bool, detail) -> None:
        results.append((name, ok))
        print(f"{'PASS' if ok else 'FAIL'}  {name}: {detail}", flush=True)

    word = "--word" in sys.argv
    if word:
        # A fresh, empty Word window of its own (/w = blank document, no start screen; /q = no splash).
        exe = next((str(p) for p in Path(r"C:\Program Files\Microsoft Office\root").glob("Office*/WINWORD.EXE")), "winword.exe")
        note = subprocess.Popen([exe, "/w", "/q"])
        time.sleep(8)
    else:
        note = subprocess.Popen(["notepad.exe"])
        time.sleep(1.5)
    with Hx("dock-probe") as hx:
        pw = [w for w in hx.windows() if w.get("title") == "OctoAgent"]
        if not pw:
            print("OctoAgent panel not found (start it with --show)")
            note.kill()
            return 2
        ppid, pwid = pw[0]["pid"], pw[0]["window_id"]
        if word:
            # Click-to-run Word re-launches itself: find the new "... - Word" window by title.
            nw = [w for w in hx.windows() if (w.get("title") or "").endswith(" - Word")]
        else:
            nw = [w for w in hx.windows(note.pid) if w.get("title")]
        if not nw:
            print("target window not found")
            note.kill()
            return 2
        npid, nwid = nw[0]["pid"], nw[0]["window_id"]
        import ctypes
        ctypes.windll.user32.ShowWindow(nwid, 9)  # SW_RESTORE: a maximized window ignores a new frame
        time.sleep(0.8)
        hx.call("set_window_frame", pid=npid, window_id=nwid, x=150, y=120, width=700, height=620)
        hx.call("set_window_frame", pid=ppid, window_id=pwid, x=1300, y=150, width=400, height=700)
        time.sleep(0.8)
        p0, n0 = rect(hx, ppid, pwid), rect(hx, npid, nwid)
        print("start panel", p0, "notepad", n0)
        hx.frame("0-start")

        # A. Floating drag: title bar strip (~y=15, x=150 window-local) moved by (-100, +60).
        drag(hx, ppid, pwid, 150, 15, 50, 75)
        time.sleep(0.8)
        p1 = rect(hx, ppid, pwid)
        check("A floating drag moves exactly by the offset, size unchanged",
              abs(p1["x"] - (p0["x"] - 100)) <= 3 and abs(p1["y"] - (p0["y"] + 60)) <= 3 and p1["w"] == p0["w"] and p1["h"] == p0["h"],
              {"before": p0, "after": p1})
        hx.frame("1-floating-drag")

        # B. Drop the panel 10 px right of Notepad's right edge -> dock right, full height, both in front.
        n = rect(hx, npid, nwid)
        p = rect(hx, ppid, pwid)
        dx = (n["x"] + n["w"] + 10) - p["x"]
        dy = (n["y"] + 40) - p["y"]
        drag(hx, ppid, pwid, 150, 15, 150 + dx, 15 + dy, ms=1200)
        time.sleep(1.2)
        p2, n2 = rect(hx, ppid, pwid), rect(hx, npid, nwid)
        docked = abs(p2["x"] - (n2["x"] + n2["w"])) <= 3 and abs(p2["y"] - n2["y"]) <= 3 and abs(p2["h"] - n2["h"]) <= 3
        check("B drop beside Notepad docks flush and equal height", docked, {"panel": p2, "notepad": n2})
        fg_title = foreground()[1]
        zs = sorted((w.get("z_index") or -1, w.get("title")) for w in hx.windows() if w.get("is_on_screen"))[-3:]
        target_title = n2 and next((w.get("title") for w in hx.windows(npid) if w.get("window_id") == nwid), "") or ""
        check("B after docking the pair is in front", fg_title in ("OctoAgent", target_title) and bool(target_title),
              {"foreground": fg_title, "top3": zs})
        hx.frame("2-docked")

        # C. Drag Notepad's title bar by (+150, +80): the panel must follow.
        # Word's title bar is crowded (autosave, name, search, account): its empty strip sits at ~44%.
        grab_x, grab_y = (int(n2["w"] * 0.44), 22) if word else (200, 12)
        drag(hx, npid, nwid, grab_x, grab_y, grab_x + 150, grab_y + 80, ms=1200)
        time.sleep(1.0)
        p3, n3 = rect(hx, ppid, pwid), rect(hx, npid, nwid)
        follows = abs(p3["x"] - (n3["x"] + n3["w"])) <= 3 and abs(p3["y"] - n3["y"]) <= 3
        follows = follows and (n3["x"], n3["y"]) != (n2["x"], n2["y"])  # the target must really have moved
        check("C dragging the document window takes the panel along", follows,
              {"notepad_moved_by": (n3["x"] - n2["x"], n3["y"] - n2["y"]), "panel": p3, "notepad": n3})
        hx.frame("3-target-dragged")

        # D. Drag the docked panel by (-120, -40): Notepad must move with it, both stay flush.
        drag(hx, ppid, pwid, 150, 15, 30, -25 + 15 + 15, ms=1200)
        time.sleep(1.0)
        p4, n4 = rect(hx, ppid, pwid), rect(hx, npid, nwid)
        pair = abs(p4["x"] - (n4["x"] + n4["w"])) <= 3 and abs(p4["y"] - n4["y"]) <= 3 and (n4["x"], n4["y"]) != (n3["x"], n3["y"])
        check("D dragging the docked panel moves the pair as one", pair, {"panel": p4, "notepad": n4})
        hx.frame("4-pair-dragged")

        # E. Close the docked window: the panel must survive and stop being docked.
        subprocess.run(["taskkill", "/PID", str(npid), "/F"], capture_output=True)
        note.kill()
        time.sleep(2.0)
        alive = [w for w in hx.windows() if w.get("title") == "OctoAgent"]
        check("E closing the docked window leaves OctoAgent running", bool(alive), {"panel_windows": len(alive)})
        print("frames:", hx.dir)
    if note.poll() is None:
        note.kill()
    passed = sum(1 for _, ok in results if ok)
    print(f"SUMMARY {passed}/{len(results)}")
    (HERE / "runs" / "dock_probe_last.json").write_text(json.dumps(results, ensure_ascii=False), encoding="utf-8")
    return 0 if passed == len(results) else 1


if __name__ == "__main__":
    sys.exit(main())
