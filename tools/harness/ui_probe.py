"""Probe the shell through the accessibility tree only (no real mouse / keyboard): fold and unfold
both rails, open pages, take a screenshot after each step. Safe while someone uses the machine.

Usage: python ui_probe.py <out-dir> [--width N] [label ...]   — each label is a button to press,
in order; `--width` first resizes the panel window (SetWindowPos, no input).
"""
from __future__ import annotations

import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from fg_test import Panel  # noqa: E402
from oahx import Hx  # noqa: E402

SHOT = HERE.parent / "dev" / "screenshot.ps1"


def shot(out: Path, name: str) -> None:
    subprocess.run(["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(SHOT), "-Out", str(out / name)],
                   capture_output=True, check=False)


def resize_panel(width: int) -> None:
    import ctypes
    import ctypes.wintypes as wt
    user32 = ctypes.WinDLL("user32")
    found = []

    @ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
    def each(h, _):
        t = ctypes.create_unicode_buffer(64)
        user32.GetWindowTextW(h, t, 64)
        if t.value == "OctoAgent" and user32.IsWindowVisible(h):
            found.append(h)
        return True

    user32.EnumWindows(each, 0)
    if not found:
        return
    r = wt.RECT()
    user32.GetWindowRect(found[0], ctypes.byref(r))
    # SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE
    user32.SetWindowPos(found[0], None, 0, 0, width, r.bottom - r.top, 0x0004 | 0x0010 | 0x0002)
    time.sleep(0.8)


def main() -> int:
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    args = sys.argv[2:]
    if len(args) >= 2 and args[0] == "--width":
        resize_panel(int(args[1]))
        args = args[2:]
    with Hx("ui-probe") as hx:
        panel = Panel(hx)
        labels = [e.get("label") for e in panel.elements() if e.get("role") == "Button"]
        print("buttons:", [l for l in labels if l][:60])
        shot(out, "step00.png")
        for i, label in enumerate(args, 1):
            # Exact label first (any role: tab cells are "Tab"), then the usual button lookup.
            els = panel.elements()
            exact = next((e for e in els if (e.get("label") or "") == label), None)
            if exact is not None:
                hx.click(panel.pid, panel.wid, exact)
                ok = True
            else:
                ok = panel.click(label)
            time.sleep(1.2)
            shot(out, f"step{i:02d}.png")
            print(f"{i}: {label} -> {'clicked' if ok else 'NOT FOUND'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
