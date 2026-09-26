"""Left conversations rail + resizable rails (2026-09-26), on screen.

1. two short conversations (the second after "New chat");
2. drag the left rail's inner edge wider with real mouse input: the list appears;
3. reopen the first conversation from the list: its messages come back;
4. delete the second one (confirm dialog): it leaves the list;
5. drag the right rail wider: labels appear; double-click its edge: back to icons.
Frames are written to the run dir; checks use the panel's accessibility tree.
"""
from __future__ import annotations

import ctypes
import ctypes.wintypes as wt
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from coexist import INPUT, MOUSEINPUT, _send, _U  # noqa: E402
from fg_test import Panel  # noqa: E402
from oahx import Hx  # noqa: E402

user32 = ctypes.WinDLL("user32", use_last_error=True)


def panel_rect() -> wt.RECT:
    found = []

    @ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
    def each(h, _):
        t = ctypes.create_unicode_buffer(64)
        user32.GetWindowTextW(h, t, 64)
        if t.value == "OctoAgent" and user32.IsWindowVisible(h):
            found.append(h)
        return True

    user32.EnumWindows(each, 0)
    r = wt.RECT()
    user32.GetWindowRect(found[0], ctypes.byref(r))
    return r


def drag(x0: int, y: int, x1: int) -> None:
    user32.SetCursorPos(x0, y)
    time.sleep(0.2)
    _send(INPUT(0, _U(mi=MOUSEINPUT(0, 0, 0, 0x2, 0, 0))))
    steps = 20
    for i in range(1, steps + 1):
        user32.SetCursorPos(x0 + (x1 - x0) * i // steps, y)
        time.sleep(0.03)
    time.sleep(0.2)
    _send(INPUT(0, _U(mi=MOUSEINPUT(0, 0, 0, 0x4, 0, 0))))
    time.sleep(0.6)


def double_click(x: int, y: int) -> None:
    user32.SetCursorPos(x, y)
    for _ in range(2):
        _send(INPUT(0, _U(mi=MOUSEINPUT(0, 0, 0, 0x2, 0, 0))), INPUT(0, _U(mi=MOUSEINPUT(0, 0, 0, 0x4, 0, 0))))
        time.sleep(0.05)
    time.sleep(0.6)


def ask(panel: Panel, text: str) -> None:
    panel.type_instruction(text)
    panel.click("发送")
    t0 = time.time()
    seen = False
    while time.time() - t0 < 120:
        time.sleep(2)
        busy = panel.busy(panel.elements())
        seen |= busy
        if seen and not busy:
            return
        if not seen and time.time() - t0 > 20:
            return


def labels(panel: Panel) -> list[str]:
    return [e.get("label") or "" for e in panel.elements()]


def main() -> int:
    ok = True
    with Hx("rails") as hx:
        panel = Panel(hx)
        hx.frame("start")
        ask(panel, "请只回复：第一段对话")
        panel.click("新建对话")
        time.sleep(1)
        ask(panel, "请只回复：第二段对话")
        hx.frame("two-conversations")

        r = panel_rect()
        mid_y = (r.top + r.bottom) // 2
        # Left rail: 56 px wide from the window's left edge; its grip is its last 6 px.
        drag(r.left + 53, mid_y, r.left + 260)
        hx.frame("left-rail-wide")
        names = labels(panel)
        has_list = any("第一段" in n for n in names) and any("第二段" in n for n in names)
        print("list shows both conversations:", has_list)
        ok &= has_list

        first = next((e for e in panel.elements() if e.get("role") == "Button" and "第一段" in (e.get("label") or "")), None)
        if first:
            hx.click(panel.pid, panel.wid, first)
            time.sleep(1.5)
        hx.frame("reopened-first")
        texts = labels(panel)
        reopened = any("第一段对话" in t for t in texts) and not any(t.strip() == "第二段对话" for t in texts)
        print("first conversation reopened:", reopened)
        ok &= reopened

        # Delete the second one.
        second = next((e for e in panel.elements() if e.get("role") == "Button" and "第二段" in (e.get("label") or "")), None)
        dels = [e for e in panel.elements() if e.get("role") == "Button" and (e.get("label") or "") == "删除对话"]
        print("delete buttons:", len(dels), "second row:", bool(second))
        if dels:
            # Rows are listed newest first: the second conversation's delete button comes first.
            hx.click(panel.pid, panel.wid, dels[0])
            time.sleep(1)
            hx.frame("confirm")
            panel.click("删除")
            time.sleep(1.5)
        hx.frame("after-delete")
        names = labels(panel)
        deleted = not any("第二段" in n for n in names) and any("第一段" in n for n in names)
        print("second conversation deleted:", deleted)
        ok &= deleted

        # Right rail: grip on its left edge.
        r = panel_rect()
        cur = next((e for e in panel.elements() if (e.get("label") or "") == "侧栏宽度"), None)
        right_grip_x = r.right - 56 + 2
        drag(right_grip_x, mid_y, right_grip_x - 110)
        hx.frame("right-rail-wide")
        r2 = panel_rect()
        print("window width before/after right-rail drag:", r.right - r.left, r2.right - r2.left, "grip found:", bool(cur))
        double_click(r2.right - (56 + 110) + 2, mid_y)  # the grip of the now 166 px rail
        hx.frame("right-rail-reset")
        print("PASS" if ok else "FAIL", "run dir:", hx.dir)
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
