"""Cua Driver Windows spike over MCP stdio (one session, so snapshot tokens stay valid).

Checks, against apps on this machine, whether cua-driver can read UI trees and act on windows
*in the background* — without taking the foreground from the user — and how long each call takes.
Prints a JSON report at the end.
"""
from __future__ import annotations

import ctypes
import json
import os
import subprocess
import sys
import time

DRIVER = r"D:\cc-workspace\octoagent\research\build\cua-target\release\cua-driver.exe"
user32 = ctypes.windll.user32


def fg() -> str:
    h = user32.GetForegroundWindow()
    buf = ctypes.create_unicode_buffer(256)
    user32.GetWindowTextW(h, buf, 256)
    return f"{h} '{buf.value}'"


class Mcp:
    def __init__(self) -> None:
        env = dict(os.environ, CUA_DRIVER_RS_TELEMETRY_ENABLED="0", CUA_TELEMETRY_ENABLED="0")
        self.p = subprocess.Popen([DRIVER, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL, env=env, text=True, encoding="utf-8", bufsize=1)
        self.n = 0
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": {"name": "octoagent-spike", "version": "0"}})
        self.notify("notifications/initialized")

    def notify(self, method: str) -> None:
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": method}) + "\n")
        self.p.stdin.flush()

    def rpc(self, method: str, params: dict) -> dict:
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}) + "\n")
        self.p.stdin.flush()
        while True:
            line = self.p.stdout.readline()
            if not line:
                raise RuntimeError("driver closed stdout")
            msg = json.loads(line)
            if msg.get("id") == self.n:
                return msg

    def call(self, tool: str, args: dict) -> tuple[float, dict]:
        t = time.perf_counter()
        r = self.rpc("tools/call", {"name": tool, "arguments": args})
        ms = (time.perf_counter() - t) * 1000
        res = r.get("result", r.get("error", {}))
        return ms, res

    def close(self) -> None:
        self.p.stdin.close()
        self.p.wait(timeout=10)


def text_of(res: dict) -> str:
    parts = res.get("content") or []
    return "\n".join(p.get("text", "") for p in parts if isinstance(p, dict))


def structured(res: dict) -> dict:
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    try:
        return json.loads(text_of(res))
    except Exception:  # noqa: BLE001
        return {}


def main() -> int:
    report: dict = {"fg_before": fg(), "steps": []}
    m = Mcp()

    def step(name: str, tool: str, args: dict) -> dict:
        ms, res = m.call(tool, args)
        sc = structured(res)
        entry = {"step": name, "ms": round(ms), "fg_after": fg(), "is_error": bool(res.get("isError")),
                 "summary": (sc.get("summary") or text_of(res))[:300]}
        report["steps"].append(entry)
        print(json.dumps(entry, ensure_ascii=False), flush=True)
        return sc

    # 1. Notepad (classic Win32 on Win10 LTSC)
    sc = step("launch notepad", "launch_app", {"path": r"C:\Windows\System32\notepad.exe"})
    pid, wid = sc.get("pid"), (sc.get("windows") or [{}])[0].get("window_id")
    time.sleep(0.8)
    st = step("tree notepad", "get_window_state", {"pid": pid, "window_id": wid})
    edit = next((e for e in st.get("elements", []) if e.get("role") == "Edit"), {})
    report["notepad_elements"] = st.get("element_count")
    step("set_value notepad (UIA)", "set_value",
         {"pid": pid, "window_id": wid, "element_token": edit.get("element_token"), "value": "Set via UIA 中文测试 ✓"})
    st2 = step("re-read notepad", "get_window_state", {"pid": pid, "window_id": wid})
    report["notepad_set_value_landed"] = "Set via UIA" in json.dumps(st2, ensure_ascii=False)
    step("type_text notepad (background, element)", "type_text",
         {"pid": pid, "window_id": wid, "element_token": st2.get("elements", [{}])[0].get("element_token"),
          "text": " +typed"})
    st3 = step("re-read notepad 2", "get_window_state", {"pid": pid, "window_id": wid})
    report["notepad_type_landed"] = "+typed" in json.dumps(st3, ensure_ascii=False)
    # click the "帮助(H)" menu in the background (UIA expand / invoke path)
    menu = next((e for e in st3.get("elements", []) if "帮助" in (e.get("label") or "")), {})
    if menu:
        step("expand menu (background)", "click", {"pid": pid, "window_id": wid, "element_token": menu.get("element_token")})
        time.sleep(0.3)
        step("escape", "press_key", {"pid": pid, "window_id": wid, "key": "escape"})
    subprocess.run(["taskkill", "/F", "/PID", str(pid)], capture_output=True)

    # 2. Word (the app OctoAgent cares most about) — read its UI tree only
    sc = step("launch word", "launch_app", {"path": r"C:\Program Files\Microsoft Office\root\Office16\WINWORD.EXE",
                                            "additional_arguments": ["/q", "/n"]})
    wpid, wwid = sc.get("pid"), (sc.get("windows") or [{}])[0].get("window_id")
    time.sleep(4)
    if not wwid:
        lw = step("list word windows", "list_windows", {"pid": wpid})
        wins = lw.get("windows") or []
        wwid = wins[0].get("window_id") if wins else None
    if wwid:
        stw = step("tree word (max 400)", "get_window_state", {"pid": wpid, "window_id": wwid, "max_elements": 400})
        report["word_elements"] = stw.get("element_count")
        report["word_has_ribbon"] = "功能区" in json.dumps(stw, ensure_ascii=False) or "Ribbon" in json.dumps(stw)
    subprocess.run(["taskkill", "/F", "/PID", str(wpid)], capture_output=True)

    report["fg_after"] = fg()
    report["foreground_never_changed"] = all(s["fg_after"] == report["fg_before"] for s in report["steps"])
    m.close()
    print("REPORT " + json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
