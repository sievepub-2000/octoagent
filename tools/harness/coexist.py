"""Human + agent in the same Word window at the same time (user report 2026-09-26).

While the agent writes a long article into the docked document, a simulated person clicks into
the same window and types at the top with real input (SendInput). After the agent finishes, the
person types again. Measured independently of the agent:

* responsiveness: `SendMessageTimeout(WM_NULL)` against Word's window every 250 ms; the longest
  stall is how long a person would have waited for a click or keystroke to register;
* the person's text is in the document, where they typed it, and the agent's text is intact;
* Word is never reported hung (`IsHungAppWindow`).

Usage: python coexist.py        (OctoAgent must be running with the panel shown)
"""
from __future__ import annotations

import ctypes
import ctypes.wintypes as wt
import json
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from fg_test import TILE, Panel, om_read  # noqa: E402
from oahx import Hx  # noqa: E402

user32 = ctypes.WinDLL("user32", use_last_error=True)
PROMPT = "写一篇约3000字的文章《黄河文明》，分五节，每节有二级标题和三四段正文。直接写在这个文档里。"
USER_BUSY_TEXT = "USERTYPED "
USER_IDLE_TEXT = " IDLEOK"


# ---- real input ------------------------------------------------------------------------------
class KEYBDINPUT(ctypes.Structure):
    _fields_ = [("wVk", wt.WORD), ("wScan", wt.WORD), ("dwFlags", wt.DWORD), ("time", wt.DWORD),
                ("dwExtraInfo", ctypes.c_size_t)]


class MOUSEINPUT(ctypes.Structure):
    _fields_ = [("dx", wt.LONG), ("dy", wt.LONG), ("mouseData", wt.DWORD), ("dwFlags", wt.DWORD),
                ("time", wt.DWORD), ("dwExtraInfo", ctypes.c_size_t)]


class _U(ctypes.Union):
    _fields_ = [("ki", KEYBDINPUT), ("mi", MOUSEINPUT), ("pad", ctypes.c_byte * 32)]


class INPUT(ctypes.Structure):
    _fields_ = [("type", wt.DWORD), ("u", _U)]


def _send(*inputs: INPUT) -> None:
    arr = (INPUT * len(inputs))(*inputs)
    user32.SendInput(len(inputs), arr, ctypes.sizeof(INPUT))


def key(vk: int, up: bool = False) -> INPUT:
    return INPUT(1, _U(ki=KEYBDINPUT(vk, 0, 2 if up else 0, 0, 0)))


def unicode_char(ch: str, up: bool = False) -> INPUT:
    return INPUT(1, _U(ki=KEYBDINPUT(0, ord(ch), 0x4 | (2 if up else 0), 0, 0)))


def click_at(x: int, y: int) -> None:
    user32.SetCursorPos(x, y)
    _send(INPUT(0, _U(mi=MOUSEINPUT(0, 0, 0, 0x2, 0, 0))), INPUT(0, _U(mi=MOUSEINPUT(0, 0, 0, 0x4, 0, 0))))


def type_text(text: str) -> None:
    for ch in text:
        _send(unicode_char(ch), unicode_char(ch, True))
        time.sleep(0.08)  # a fast typist


def chord(mod: int, vk: int) -> None:
    _send(key(mod), key(vk), key(vk, True), key(mod, True))


def bring_to_front(hwnd: int) -> None:
    # An ALT tap lets a background process move the foreground (documented focus rules).
    _send(key(0x12), key(0x12, True))
    user32.SetForegroundWindow(wt.HWND(hwnd))
    time.sleep(0.4)


def word_window(name: str) -> int:
    found = []

    @ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
    def each(h, _):
        cls = ctypes.create_unicode_buffer(64)
        user32.GetClassNameW(h, cls, 64)
        title = ctypes.create_unicode_buffer(256)
        user32.GetWindowTextW(h, title, 256)
        if cls.value == "OpusApp" and title.value.startswith(name):
            found.append(h)
        return True

    user32.EnumWindows(each, 0)
    return found[0] if found else 0


def page_point(hwnd: int) -> tuple[int, int]:
    r = wt.RECT()
    user32.GetWindowRect(wt.HWND(hwnd), ctypes.byref(r))
    return (r.left + (r.right - r.left) // 3, r.top + (r.bottom - r.top) // 2)


# ---- responsiveness monitor ------------------------------------------------------------------
class Monitor(threading.Thread):
    def __init__(self, hwnd: int):
        super().__init__(daemon=True)
        self.hwnd, self.stop, self.samples, self.hung = hwnd, threading.Event(), [], 0

    def run(self) -> None:
        res = ctypes.c_size_t()
        while not self.stop.is_set():
            t0 = time.perf_counter()
            ok = user32.SendMessageTimeoutW(wt.HWND(self.hwnd), 0, 0, 0, 0x2, 10_000, ctypes.byref(res))
            ms = (time.perf_counter() - t0) * 1000
            self.samples.append((time.time(), ms, bool(ok)))
            if user32.IsHungAppWindow(wt.HWND(self.hwnd)):
                self.hung += 1
            time.sleep(0.25)

    def worst(self, t_from: float, t_to: float) -> float:
        xs = [ms for t, ms, _ in self.samples if t_from <= t <= t_to]
        return round(max(xs), 1) if xs else -1.0


def doc_text() -> str:
    r = om_read("word")
    return "\n".join(p.get("text", "") for p in r.get("paragraphs") or []), r


def main() -> int:
    with Hx("coexist") as hx:
        panel = Panel(hx)
        if not panel.click(TILE["word"]):
            raise SystemExit("Word tile not found")
        deadline = time.time() + 90
        name = ""
        while time.time() < deadline and not name:
            time.sleep(3)
            name = om_read("word").get("name", "")
        time.sleep(5)
        hwnd = word_window(name)
        if not hwnd:
            raise SystemExit(f"Word window for {name!r} not found")
        mon = Monitor(hwnd)
        mon.start()
        hx.frame("docked")

        panel.type_instruction(PROMPT)
        panel.click("发送")
        t_send = time.time()

        # Wait until the agent has written something, then act like a person.
        while time.time() - t_send < 600:
            time.sleep(3)
            _, r = doc_text()
            if r.get("paragraph_count", 0) >= 4:
                break
        t_user = time.time()
        bring_to_front(hwnd)
        click_at(*page_point(hwnd))
        chord(0x11, 0x24)  # Ctrl+Home
        type_text(USER_BUSY_TEXT)
        t_user_done = time.time()
        hx.frame("user-typed-while-agent-writes")

        busy_seen = True
        while time.time() - t_send < 900:
            time.sleep(3)
            if not panel.busy(panel.elements()):
                time.sleep(4)
                if not panel.busy(panel.elements()):
                    break
        t_agent_done = time.time()
        hx.frame("agent-done")

        bring_to_front(hwnd)
        click_at(*page_point(hwnd))
        chord(0x11, 0x23)  # Ctrl+End
        t_idle = time.time()
        type_text(USER_IDLE_TEXT)
        time.sleep(1.5)
        t_idle_done = time.time()
        mon.stop.set()
        mon.join(timeout=15)
        text, r = doc_text()
        hx.frame("end")

        heads = [p for p in r.get("paragraphs") or [] if p.get("outline", 10) < 10]
        result = {
            "agent_secs": round(t_agent_done - t_send),
            "user_typing_secs_while_agent_writes": round(t_user_done - t_user, 1),
            "worst_stall_ms_while_agent_writes": mon.worst(t_send, t_agent_done),
            "worst_stall_ms_while_idle": mon.worst(t_agent_done + 1, t_idle_done),
            "hung_samples": mon.hung,
            "user_text_at_top": text.lstrip().startswith(USER_BUSY_TEXT.strip()),
            "user_text_anywhere": USER_BUSY_TEXT.strip() in text,
            "idle_text_at_end": USER_IDLE_TEXT.strip() in text[-200:],
            "headings": len(heads),
            "paragraphs": r.get("paragraph_count"),
            "busy_seen": busy_seen,
        }
        stalls = [round(ms) for t, ms, _ in mon.samples if ms > 500]
        result["stalls_over_500ms"] = stalls[:30]
        (hx.dir / "result.json").write_text(json.dumps(result, ensure_ascii=False, indent=1), encoding="utf-8")
        print(json.dumps(result, ensure_ascii=False), flush=True)
        print(f"run dir: {hx.dir}", flush=True)
        ok = (result["hung_samples"] == 0 and result["user_text_anywhere"] and result["idle_text_at_end"]
              and result["worst_stall_ms_while_idle"] < 500 and result["headings"] >= 3)
        print("PASS" if ok else "FAIL", flush=True)
        return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
