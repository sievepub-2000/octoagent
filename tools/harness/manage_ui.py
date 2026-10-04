"""Walk through Manage like a person (2026-10-04): open it from the bottom bar, open every entry of
its home and come back, and check what each shows.

    python tools/harness/manage_ui.py

Prerequisite: OctoAgent running with its panel shown (`octoagent.exe --show`). The panel is pinned
on top for the walk (and unpinned after) so the frames show it. Only buttons and text fields are in
the panel's accessibility tree, so pages are recognised by their buttons; the frames
(runs/<ts>-manage/*.png, captured with PowerShell) show the rest. Result: result.json there.
"""
from __future__ import annotations

import ctypes
import json
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from fg_test import Panel  # noqa: E402
from oahx import Hx  # noqa: E402

BACK = "返回管理"
# Home entry -> a button only that entry's page has ("" = none; the frame shows it).
ENTRIES = [
    ("附件", "添加文件"),
    ("模板", "从文档提取"),
    ("技能", "导入技能"),
    ("插件", "导入插件"),
    ("MCP 服务器", "安装服务器"),
    ("命令行工具", "安装工具"),
    ("Office 程序", ""),
    ("规则", "安装规则"),
    ("后台服务", "重新检查"),
]

SHOT = r"""
param([string]$Out, [int]$X, [int]$Y, [int]$W, [int]$H)
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$bmp = New-Object System.Drawing.Bitmap $W, $H
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($X, $Y, 0, 0, $bmp.Size)
$bmp.Save($Out)
"""


class Walk:
    def __init__(self, hx: Hx, panel: Panel):
        self.hx, self.panel = hx, panel
        self.n = 0
        script = hx.dir / "shot.ps1"
        script.write_text(SHOT, encoding="utf-8")
        self.script = script

    def labels(self) -> list[str]:
        return [e.get("label") or "" for e in self.panel.elements() if e.get("role") == "Button"]

    def button(self, label: str, exact: bool = True) -> dict | None:
        for e in self.panel.elements():
            text = e.get("label") or ""
            if e.get("role") == "Button" and (text == label if exact else label in text):
                return e
        return None

    def press(self, label: str, exact: bool = True) -> bool:
        e = self.button(label, exact)
        if e is None:
            return False
        self.hx.click(self.panel.pid, self.panel.wid, e)
        time.sleep(0.8)
        return True

    def bounds(self) -> tuple[int, int, int, int]:
        """The panel's content in screen pixels, from the extent of its buttons."""
        frames = [e["frame"] for e in self.panel.elements() if e.get("frame")]
        x0 = min(f["x"] for f in frames) - 16
        y0 = min(f["y"] for f in frames) - 16
        x1 = max(f["x"] + f["w"] for f in frames) + 16
        y1 = max(f["y"] + f["h"] for f in frames) + 16
        return x0, y0, x1 - x0, y1 - y0

    def shot(self, name: str) -> None:
        self.n += 1
        x, y, w, h = self.bounds()
        out = self.hx.dir / f"{self.n:02d}-{name}.png"
        subprocess.run(
            ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(self.script),
             "-Out", str(out), "-X", str(x), "-Y", str(y), "-W", str(w), "-H", str(h)],
            capture_output=True, timeout=60)

    def wheel(self, down: bool) -> None:
        """Turn the mouse wheel over the middle of the content (for lists longer than the panel)."""
        bar = self.button("管理")
        if bar is None:
            return
        f = bar["frame"]
        u = ctypes.windll.user32
        u.SetCursorPos(f["x"] + f["w"] // 2, f["y"] - 200)
        for _ in range(6):
            u.mouse_event(0x0800, 0, 0, -120 if down else 120, 0)
            time.sleep(0.05)
        time.sleep(0.4)

    def find_entry(self, title: str) -> bool:
        if self.button(title):
            return True
        self.wheel(down=True)
        return self.button(title) is not None


def panel_hwnd(pid: int) -> int:
    """The panel's top-level window (its title is "OctoAgent")."""
    from ctypes import wintypes
    u = ctypes.windll.user32
    found: list[int] = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def each(h, _):
        owner = wintypes.DWORD()
        u.GetWindowThreadProcessId(h, ctypes.byref(owner))
        title = ctypes.create_unicode_buffer(64)
        u.GetWindowTextW(h, title, 64)
        if owner.value == pid and title.value == "OctoAgent" and u.IsWindowVisible(h):
            found.append(h)
        return True

    u.EnumWindows(each, 0)
    return found[0] if found else 0


def resize(hwnd: int, height: int | None) -> tuple[int, int, int, int] | None:
    """Make the panel `height` px tall (None: leave it); returns its rectangle before."""
    from ctypes import wintypes
    rect = wintypes.RECT()
    if not hwnd or not ctypes.windll.user32.GetWindowRect(hwnd, ctypes.byref(rect)):
        return None
    before = (rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top)
    if height is not None:
        # SWP_NOZORDER | SWP_NOACTIVATE
        ctypes.windll.user32.SetWindowPos(hwnd, 0, rect.left, 0, before[2], height, 0x0004 | 0x0010)
        time.sleep(1.0)
    return before


def main() -> int:
    results: dict[str, object] = {}
    ok = True
    with Hx("manage") as hx:
        panel = Panel(hx)
        walk = Walk(hx, panel)
        pinned = walk.press("浮动置顶")
        # Tall enough for the whole home: entries scrolled out of view are not in the
        # accessibility tree, and a locked screen takes no mouse wheel.
        hwnd = panel_hwnd(panel.pid)
        screen_h = ctypes.windll.user32.GetSystemMetrics(1)
        before = resize(hwnd, screen_h - 40)
        try:
            while walk.press(BACK):
                pass
            if not walk.press("管理"):
                print("FAIL: no Manage button")
                return 1
            if walk.button(BACK):  # it was open already and the click closed it: open again
                walk.press("管理")
            walk.shot("home")
            results["home_entries_visible"] = [t for t, _ in ENTRIES if walk.button(t)]
            walk.wheel(down=True)
            walk.shot("home-scrolled")
            walk.wheel(down=False)
            for title, expect in ENTRIES:
                if not walk.find_entry(title):
                    results[title] = "entry not found"
                    ok = False
                    continue
                walk.press(title)
                if title == "后台服务":
                    time.sleep(3)
                walk.shot(f"entry-{title}")
                inside = walk.button(BACK) is not None
                shows = not expect or walk.button(expect, exact=False) is not None
                back = walk.press(BACK)
                home = walk.button(BACK) is None and walk.button("附件") is not None
                if not home:
                    walk.wheel(down=False)
                    home = walk.button(BACK) is None and walk.button("附件") is not None
                results[title] = {"opened": inside, "shows": shows, "back_to_home": back and home}
                ok &= inside and shows and back and home
            # Knowledge base and memory are pages of their own: back returns to Manage, not chat.
            for title in ["知识库", "长期记忆"]:
                walk.wheel(down=False)
                entry = next(
                    (e for e in panel.elements()
                     if e.get("role") == "Button" and e.get("label") == title and e["frame"]["x"] < 600),
                    None,
                )
                if entry is None:
                    results[title] = "entry not found"
                    ok = False
                    continue
                hx.click(panel.pid, panel.wid, entry)
                time.sleep(1.0)
                walk.shot(f"page-{title}")
                back = walk.press(BACK)
                returned = walk.button("附件") is not None and walk.button(BACK) is None
                results[title] = {"back_to_manage": back and returned}
                ok &= back and returned
            results["rail_without_skills_and_templates"] = not any("技能与模板" in x for x in walk.labels())
            ok &= results["rail_without_skills_and_templates"]
            walk.press("返回对话")
        finally:
            if before:
                ctypes.windll.user32.SetWindowPos(hwnd, 0, before[0], before[1], before[2], before[3], 0x0004 | 0x0010)
            if pinned:
                walk.press("浮动置顶")
        (hx.dir / "result.json").write_text(json.dumps(results, ensure_ascii=False, indent=1), encoding="utf-8")
        print(hx.dir)
    print(json.dumps(results, ensure_ascii=False, indent=1))
    print("PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
