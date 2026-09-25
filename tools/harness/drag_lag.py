"""Measure how far a window trails the pointer during a real title-bar drag.

    python tools/harness/drag_lag.py [title]      # default title: OctoAgent

A normal window keeps a constant offset to the cursor while dragged (lag ~0-1 frame). Prints the
distribution of |offset - initial offset| sampled every ~1 ms during a 1.5 s foreground drag.
"""
from __future__ import annotations

import ctypes
import statistics
import sys
import threading
import time
from ctypes import wintypes
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from oahx import Hx  # noqa: E402

user32 = ctypes.windll.user32


def sample(hwnd: int, stop: threading.Event, out: list) -> None:
    pt, rc = wintypes.POINT(), wintypes.RECT()
    while not stop.is_set():
        user32.GetCursorPos(ctypes.byref(pt))
        user32.GetWindowRect(hwnd, ctypes.byref(rc))
        out.append((time.perf_counter(), pt.x, pt.y, rc.left, rc.top))
        time.sleep(0.001)


def main() -> int:
    title = sys.argv[1] if len(sys.argv) > 1 else "OctoAgent"
    with Hx("drag-lag") as hx:
        w = next((w for w in hx.windows() if w.get("title") == title), None)
        if not w:
            print(f"window {title!r} not found")
            return 2
        hwnd = w["window_id"]
        hx.call("set_window_frame", pid=w["pid"], window_id=hwnd, x=1100, y=150, width=400, height=700)
        time.sleep(0.5)
        out: list = []
        stop = threading.Event()
        th = threading.Thread(target=sample, args=(hwnd, stop, out), daemon=True)
        th.start()
        hx.call("drag", pid=w["pid"], window_id=hwnd, from_x=150, from_y=15, to_x=-450, to_y=215,
                duration_ms=1500, steps=90, delivery_mode="foreground")
        time.sleep(0.4)
        stop.set()
        th.join()
    # Only samples while the button was down and the pointer was moving.
    moving = [s for s in out if s[1:3] != out[0][1:3]]
    if len(moving) < 20:
        print("drag not observed", len(out))
        return 2
    base = (moving[0][3] - moving[0][1], moving[0][4] - moving[0][2])
    dev = [abs((x - cx) - base[0]) + abs((y - cy) - base[1]) for _, cx, cy, x, y in moving]
    dev.sort()
    p = lambda q: dev[min(len(dev) - 1, int(len(dev) * q))]  # noqa: E731
    print(f"samples={len(dev)} lag px: median={statistics.median(dev):.0f} p90={p(0.9)} p99={p(0.99)} max={dev[-1]}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
