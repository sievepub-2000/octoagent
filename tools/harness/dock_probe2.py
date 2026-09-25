"""Real-world docking scenarios beyond the ideal case (maximized Word, minimize, screen edges).

    python tools/harness/dock_probe2.py

Needs OctoAgent running with its panel shown. Opens its own blank Word document and closes it at
the end (never touches other documents). Uses real pointer input for a while.
"""
from __future__ import annotations

import ctypes
import statistics
import subprocess
import sys
import threading
import time
from ctypes import wintypes
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from dock_probe import drag, rect  # noqa: E402
from oahx import Hx  # noqa: E402

u = ctypes.windll.user32
SW_RESTORE, SW_MAXIMIZE, SW_MINIMIZE = 9, 3, 6
results: list = []


def check(name: str, ok: bool, detail) -> None:
    results.append((name, ok))
    print(f"{'PASS' if ok else 'FAIL'}  {name}: {detail}", flush=True)


def is_zoomed(h: int) -> bool:
    return bool(u.IsZoomed(h))


def work_area() -> tuple[int, int, int, int]:
    r = wintypes.RECT()
    u.SystemParametersInfoW(0x30, 0, ctypes.byref(r), 0)  # SPI_GETWORKAREA
    return r.left, r.top, r.right, r.bottom


def real_drag(hwnd: int, fx: int, fy: int, tx: int, ty: int, ms: int = 1200, steps: int = 60) -> None:
    """A physical-mouse drag (cursor + button events), window-local coordinates. Unlike the Cua
    driver it does not hand the foreground back to the previous window afterwards."""
    r = wintypes.RECT(); u.GetWindowRect(hwnd, ctypes.byref(r))
    sx, sy, ex, ey = r.left + fx, r.top + fy, r.left + tx, r.top + ty
    u.SetCursorPos(sx, sy); time.sleep(0.15)
    u.mouse_event(0x0002, 0, 0, 0, 0)  # LEFTDOWN
    time.sleep(0.12)
    for i in range(1, steps + 1):
        u.SetCursorPos(sx + (ex - sx) * i // steps, sy + (ey - sy) * i // steps)
        time.sleep(ms / 1000 / steps)
    time.sleep(0.1)
    u.mouse_event(0x0004, 0, 0, 0, 0)  # LEFTUP


def z_order() -> list[int]:
    """Top-level windows from front to back (GW_HWNDNEXT walk from the top)."""
    out, h = [], u.GetTopWindow(None)
    while h and len(out) < 5000:
        out.append(h)
        h = u.GetWindow(h, 2)  # GW_HWNDNEXT
    return out


def state(hx, ppid, pwid):
    for w in hx.windows(ppid):
        if w.get("window_id") == pwid:
            return w
    return {}


def main() -> int:
    exe = next((str(p) for p in Path(r"C:\Program Files\Microsoft Office\root").glob("Office*/WINWORD.EXE")), "winword.exe")
    before = {w for w in subprocess.run(["powershell", "-NoProfile", "-c", "(Get-Process WINWORD -EA SilentlyContinue).Id"], capture_output=True, text=True).stdout.split()}
    subprocess.Popen([exe, "/w", "/q"])
    time.sleep(8)
    with Hx("dock-probe2") as hx:
        pw = [w for w in hx.windows() if w.get("title") == "OctoAgent"][0]
        ppid, pwid = pw["pid"], pw["window_id"]
        ww = [w for w in hx.windows() if (w.get("title") or "").endswith(" - Word") and str(w["pid"]) not in before]
        if not ww:
            print("new Word window not found")
            return 2
        wpid, wwid = ww[0]["pid"], ww[0]["window_id"]
        L, T, R, B = work_area()

        # --- dock to a normal Word window first (known-good path)
        u.ShowWindow(wwid, SW_RESTORE); time.sleep(0.6)
        hx.call("set_window_frame", pid=wpid, window_id=wwid, x=150, y=120, width=800, height=640)
        hx.call("set_window_frame", pid=ppid, window_id=pwid, x=1300, y=150, width=400, height=700)
        time.sleep(0.6)
        n, p = rect(hx, wpid, wwid), rect(hx, ppid, pwid)
        drag(hx, ppid, pwid, 150, 15, 150 + (n["x"] + n["w"] + 10) - p["x"], 15 + (n["y"] + 40) - p["y"], ms=1100)
        time.sleep(1.0)
        n, p = rect(hx, wpid, wwid), rect(hx, ppid, pwid)
        check("setup docked to normal Word", abs(p["x"] - (n["x"] + n["w"])) <= 3, {"panel": p, "word": n})

        # --- F: visual coupling while the pair is dragged by the panel
        out, stop = [], threading.Event()

        def samp():
            a, b = wintypes.RECT(), wintypes.RECT()
            while not stop.is_set():
                u.GetWindowRect(wwid, ctypes.byref(a)); u.GetWindowRect(pwid, ctypes.byref(b))
                out.append((a.left, a.top, b.left, b.top)); time.sleep(0.001)
        th = threading.Thread(target=samp, daemon=True); th.start()
        drag(hx, ppid, pwid, 150, 15, 150 - 300, 15 + 60, ms=1500)
        time.sleep(0.5); stop.set(); th.join()
        base = (out[0][0] - out[0][2], out[0][1] - out[0][3])
        dev = sorted(abs((a - c) - base[0]) + abs((b - d) - base[1]) for a, b, c, d in out)
        check("F pair drag keeps Word glued to the panel (p90 <= 12 px)", dev[int(len(dev) * 0.9)] <= 12,
              {"median": statistics.median(dev), "p90": dev[int(len(dev) * 0.9)], "max": dev[-1]})

        # --- H: minimize / restore
        u.ShowWindow(wwid, SW_MINIMIZE); time.sleep(1.2)
        hidden = not state(hx, ppid, pwid).get("is_on_screen", True) or not u.IsWindowVisible(pwid)
        check("H panel hides with the minimized document", hidden, {"visible": bool(u.IsWindowVisible(pwid))})
        u.ShowWindow(wwid, SW_RESTORE); time.sleep(1.5)
        n, p = rect(hx, wpid, wwid), rect(hx, ppid, pwid)
        check("H panel returns flush after restore", bool(u.IsWindowVisible(pwid)) and abs(p["x"] - (n["x"] + n["w"])) <= 3,
              {"panel": p, "word": n})

        # --- J setup: maximize the docked Word -> panel should overlay inside its right edge
        u.ShowWindow(wwid, SW_MAXIMIZE); time.sleep(1.5)
        p = rect(hx, ppid, pwid)
        check("I1 docked panel stays with Word when it is maximized (inside, right edge)",
              bool(u.IsWindowVisible(pwid)) and abs((p["x"] + p["w"]) - R) <= 10, {"panel": p, "work_right": R})

        # --- J: drag the panel while docked to a maximized Word
        p0 = rect(hx, ppid, pwid)
        real_drag(pwid, 150, 15, 150 - 500, 15 + 80)
        time.sleep(1.0)
        p1 = rect(hx, ppid, pwid)
        check("J maximized Word is never moved by a panel drag", is_zoomed(wwid), {"word_zoomed": is_zoomed(wwid)})
        check("J the panel really moved (it can leave a maximized window)", abs(p1["x"] - (p0["x"] - 500)) <= 10,
              {"before": p0, "after": p1})
        order = z_order()
        pz = order.index(pwid) if pwid in order else 10**6
        wz = order.index(wwid) if wwid in order else 10**6
        check("J the detached panel stays in front of Word", pz < wz, {"panel_rank": pz, "word_rank": wz, "foreground": u.GetForegroundWindow() == pwid})
        check("J the detached panel gets its floating height back", p1["h"] == 700 or rect(hx, ppid, pwid)["h"] == 700,
              {"panel": rect(hx, ppid, pwid)})

        # --- G: floating panel dragged to the top edge must not be maximized by Aero Snap
        hx.call("set_window_frame", pid=ppid, window_id=pwid, x=700, y=200, width=400, height=700)
        time.sleep(0.5)
        drag(hx, ppid, pwid, 150, 15, 150, 15 - 205, ms=1200)
        time.sleep(1.0)
        p = rect(hx, ppid, pwid)
        check("G dragging to the top edge keeps the panel's size (no Aero Snap maximize)",
              p["w"] == 400 and not is_zoomed(pwid), {"panel": p, "zoomed": is_zoomed(pwid)})
        # and the side edge (half-screen snap)
        drag(hx, ppid, pwid, 150, 15, 150 - 800, 15 + 300, ms=1200)
        time.sleep(1.0)
        p = rect(hx, ppid, pwid)
        check("G dragging to the left screen edge keeps the panel's size (no half-screen snap)",
              p["w"] == 400 and p["h"] == 700, {"panel": p})
        # back beside the maximized Word for the edge-drop test
        hx.call("set_window_frame", pid=ppid, window_id=pwid, x=900, y=150, width=400, height=700)
        time.sleep(0.5)
        # --- I: snap to a maximized Word by dropping the panel against the screen's right edge
        p = rect(hx, ppid, pwid)
        real_drag(pwid, 150, 15, 150 + (R - 5 - (p["x"] + p["w"])), 15 + 30)
        time.sleep(1.2)
        p = rect(hx, ppid, pwid)
        check("I drop at the right edge of a maximized Word docks there", abs((p["x"] + p["w"]) - R) <= 10 and abs(p["y"] - T) <= 12,
              {"panel": p, "work": (L, T, R, B)})

        hx.frame("end")
        print("frames:", hx.dir)

    # Close only the Word we started (blank document, nothing to save).
    subprocess.run(["taskkill", "/PID", str(wpid), "/F"], capture_output=True)
    passed = sum(1 for _, ok in results if ok)
    print(f"SUMMARY {passed}/{len(results)}")
    return 0 if passed == len(results) else 1


def run() -> int:
    """`main`, but the Word it started is closed whatever happens (a crash left blank documents)."""
    before = set(subprocess.run(["powershell", "-NoProfile", "-c", "(Get-Process WINWORD -EA SilentlyContinue).Id"],
                                capture_output=True, text=True).stdout.split())
    try:
        return main()
    finally:
        after = set(subprocess.run(["powershell", "-NoProfile", "-c", "(Get-Process WINWORD -EA SilentlyContinue).Id"],
                                   capture_output=True, text=True).stdout.split())
        for pid in after - before:
            subprocess.run(["taskkill", "/PID", pid, "/F"], capture_output=True)


if __name__ == "__main__":
    sys.exit(run())
