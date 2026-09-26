"""Probe the shell through the accessibility tree only (no real mouse / keyboard): fold and unfold
both rails, open pages, take a screenshot after each step. Safe while someone uses the machine.

Usage: python ui_probe.py <out-dir> [label ...]   — each label is a button to press, in order.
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


def main() -> int:
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    with Hx("ui-probe") as hx:
        panel = Panel(hx)
        labels = [e.get("label") for e in panel.elements() if e.get("role") == "Button"]
        print("buttons:", [l for l in labels if l][:60])
        for i, label in enumerate(sys.argv[2:], 1):
            ok = panel.click(label)
            time.sleep(1.2)
            shot(out, f"step{i:02d}.png")
            print(f"{i}: {label} -> {'clicked' if ok else 'NOT FOUND'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
