"""Foreground simulated-human test: drive the OctoAgent panel like a person, verify in Office.

    python tools/harness/fg_test.py word            # one app
    python tools/harness/fg_test.py word 1-2        # steps 1..2 only
    python tools/harness/fg_test.py all

Prerequisite: OctoAgent running with its panel shown (`octoagent.exe --show`), foreground mode.
For each app: click the app tile (new document + dock), then for each scenario step type the
instruction, press send, approve cards the agent raises (as the user would), wait until the agent
is idle, and check an independent object-model read-back (`om_read.ps1`). Frames are captured
at every step; results go to runs/<ts>-fg-<app>/result.json.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from fg_scenarios import SCENARIOS, office_of  # noqa: E402
from oahx import Hx  # noqa: E402

TILE = {"word": "Word：新建或打开文档", "excel": "Excel：新建或打开文档", "ppt": "PPT：新建或打开文档"}
APPROVE = ("允许一次", "允许", "Allow once")
STEP_TIMEOUT = 900


def om_read(app: str) -> dict:
    out = HERE / "runs" / f"om_read_{app}.json"
    out.unlink(missing_ok=True)
    p = subprocess.run(["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(HERE / "om_read.ps1"),
                        "-App", app, "-OutFile", str(out)], capture_output=True, timeout=180)
    try:
        return json.loads(out.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return {"ok": False, "error": (p.stdout + p.stderr).decode("utf-8", errors="replace")[-600:]}


OFFICE_EXE = {"word": "WINWORD.EXE", "excel": "EXCEL.EXE", "ppt": "POWERPNT.EXE"}


def office_dialogs(app: str) -> list[tuple[int, str]]:
    """Visible dialog boxes (#32770) of the Office program under test."""
    import ctypes
    from ctypes import wintypes
    u, k = ctypes.windll.user32, ctypes.windll.kernel32
    exe = OFFICE_EXE[app].lower()
    found: list[tuple[int, str]] = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def each(h, _):
        if not u.IsWindowVisible(h):
            return True
        cls = ctypes.create_unicode_buffer(16)
        u.GetClassNameW(h, cls, 16)
        if cls.value != "#32770":
            return True
        pid = wintypes.DWORD()
        u.GetWindowThreadProcessId(h, ctypes.byref(pid))
        hp = k.OpenProcess(0x1000, False, pid.value)  # PROCESS_QUERY_LIMITED_INFORMATION
        if hp:
            buf = ctypes.create_unicode_buffer(512)
            n = wintypes.DWORD(512)
            if k.QueryFullProcessImageNameW(hp, 0, buf, ctypes.byref(n)) and buf.value.lower().endswith(exe):
                t = ctypes.create_unicode_buffer(256)
                u.GetWindowTextW(h, t, 256)
                found.append((h, t.value))
            k.CloseHandle(hp)
        return True

    u.EnumWindows(each, 0)
    return found


def answer_dialog(hwnd: int) -> None:
    """Press the dialog's default button, as a person pressing Enter would (WM_COMMAND IDOK)."""
    import ctypes
    ctypes.windll.user32.PostMessageW(hwnd, 0x0111, 1, 0)


class Panel:
    def __init__(self, hx: Hx):
        self.hx = hx
        wins = [w for w in hx.windows() if w.get("title") == "OctoAgent"]
        if not wins:
            raise SystemExit("OctoAgent panel not found: start it with `octoagent.exe --show`")
        self.pid, self.wid = wins[0]["pid"], wins[0]["window_id"]

    def elements(self) -> list[dict]:
        return self.hx.tree(self.pid, self.wid, max_elements=400).get("elements", [])

    def find(self, label: str, role: str = "Button") -> dict | None:
        return next((e for e in self.elements() if e.get("role") == role and label in (e.get("label") or "")), None)

    def click(self, label: str) -> bool:
        e = self.find(label)
        if not e:
            return False
        self.hx.click(self.pid, self.wid, e)
        return True

    def type_instruction(self, text: str) -> None:
        els = self.elements()
        edit = next((e for e in els if e.get("role") == "Edit" and "输入指令" in (e.get("label") or "")), None)
        inner = next((e for e in els if e.get("role") == "Edit" and not e.get("label")), None)
        target = inner or edit
        if target is None:
            raise RuntimeError("composer not found")
        r = self.hx.call("set_value", pid=self.pid, window_id=self.wid, element_token=target["element_token"], value=text)
        if r.get("_error"):
            self.hx.click(self.pid, self.wid, target)
            self.hx.call("type_text", pid=self.pid, window_id=self.wid, element_token=target["element_token"], text=text)

    def busy(self, els: list[dict]) -> bool:
        return any(e.get("role") == "Button" and (e.get("label") or "") in ("停止", "Stop") for e in els)


def run_step(panel: Panel, app: str, n: int, prompt: str, check) -> dict:
    hx = panel.hx
    t0 = time.time()
    panel.type_instruction(prompt)
    hx.frame(f"{app}-{n}-typed")
    if not panel.click("发送"):
        return {"step": n, "prompt": prompt, "ok": False, "problem": "send button not found", "secs": 0,
                "approvals": 0, "dialogs": [], "state": {}}
    approvals, seen_busy, idle_polls, dialogs = [], False, 0, []
    while time.time() - t0 < STEP_TIMEOUT:
        time.sleep(2)
        els = panel.elements()
        for e in els:
            if e.get("role") == "Button" and any(a == (e.get("label") or "") for a in APPROVE):
                hx.click(panel.pid, panel.wid, e)
                approvals.append(time.time() - t0)
                hx.frame(f"{app}-{n}-approved")
                break
        for h, title in office_dialogs(office_of(app)):
            # A person would read it and press OK; record that it happened.
            dialogs.append(title)
            hx.frame(f"{app}-{n}-dialog")
            answer_dialog(h)
            time.sleep(1)
        if panel.busy(els):
            seen_busy, idle_polls = True, 0
            if int(time.time() - t0) % 6 < 2:
                hx.frame(f"{app}-{n}-working")
        else:
            idle_polls += 1
        if (seen_busy and idle_polls >= 2) or (not seen_busy and idle_polls >= 8):
            break
    secs = round(time.time() - t0)
    hx.frame(f"{app}-{n}-done")
    state = om_read(office_of(app))
    problem = check(state) if state.get("ok") else f"read-back failed: {state.get('error')}"
    return {"step": n, "prompt": prompt, "ok": not problem, "problem": problem, "secs": secs,
            "approvals": len(approvals), "saw_running": seen_busy, "dialogs": dialogs, "state": state}


def office_running() -> list[str]:
    """Office programs with a process right now (Word, Excel, PowerPoint)."""
    out = subprocess.run(["tasklist", "/fo", "csv", "/nh"], capture_output=True, text=True, errors="replace").stdout
    return sorted({exe for exe in OFFICE_EXE.values() if f'"{exe.lower()}"' in out.lower()})


def close_office(app: str) -> dict:
    """Close the program like a person would after saving: every document, then the program."""
    p = subprocess.run(["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(HERE / "office_close.ps1"),
                        "-App", app, "-Discard"], capture_output=True, timeout=120)
    try:
        return json.loads(p.stdout.decode("utf-8", errors="replace").strip().splitlines()[-1])
    except (IndexError, json.JSONDecodeError):
        return {"closed": False, "error": (p.stdout + p.stderr).decode("utf-8", errors="replace")[-400:]}


def save_step(app: str) -> tuple[str, object]:
    """Last step of every app: the agent saves the document to the Desktop under a test name."""
    name = f"OctoAgent测试-{app}-{time.strftime('%m%d-%H%M%S')}"
    ext = {"word": "docx", "excel": "xlsx", "ppt": "pptx"}[office_of(app)]
    path = Path(os.environ.get("USERPROFILE", "~")) / "Desktop" / f"{name}.{ext}"

    def check(_state):
        return "" if path.is_file() else f"{path} was not saved"
    return f"把这个文件保存到桌面，文件名为“{name}”。", check


def main() -> int:
    args = sys.argv[1:] or ["word"]
    apps = list(SCENARIOS) if args[0] == "all" else [args[0]]
    lo, hi = 1, 99
    if len(args) > 1:
        lo, hi = (int(x) for x in args[1].split("-")) if "-" in args[1] else (int(args[1]), int(args[1]))
    summary = []
    for app in apps:
        # One document at a time: with several Office programs open the panel (and the person
        # watching) cannot tell which document an instruction is for.
        busy = office_running()
        if lo == 1 and busy:
            raise SystemExit(f"close these first (one document at a time): {busy}")
        with Hx(f"fg-{app}") as hx:
            panel = Panel(hx)
            hx.frame(f"{app}-0-start")
            if lo == 1:
                if not panel.click(TILE[office_of(app)]):
                    raise SystemExit(f"tile for {app} not found")
                deadline = time.time() + 90
                while time.time() < deadline and not om_read(office_of(app)).get("ok"):
                    time.sleep(3)
                time.sleep(5)  # let the panel dock and attach
                hx.frame(f"{app}-0-docked")
            results = []
            for n, (prompt, check) in enumerate(SCENARIOS[app], 1):
                if not lo <= n <= hi:
                    continue
                r = run_step(panel, app, n, prompt, check)
                results.append(r)
                print(f"[{app} {n}] {'PASS' if r['ok'] else 'FAIL'} {r['secs']}s approvals={r['approvals']} dialogs={r.get('dialogs')} {r['problem']}", flush=True)
            if hi >= len(SCENARIOS[app]):
                prompt, check = save_step(app)
                r = run_step(panel, app, len(SCENARIOS[app]) + 1, prompt, check)
                results.append(r)
                print(f"[{app} save] {'PASS' if r['ok'] else 'FAIL'} {r['secs']}s {r['problem']}", flush=True)
                closed = close_office(office_of(app))
                print(f"[{app} close] {closed}", flush=True)
                time.sleep(5)  # the panel notices the closed window and undocks
                hx.frame(f"{app}-closed")
            (hx.dir / "result.json").write_text(json.dumps(results, ensure_ascii=False, indent=1), encoding="utf-8")
            summary += [(app, r["step"], r["ok"], r["problem"]) for r in results]
            print(f"run dir: {hx.dir}", flush=True)
    passed = sum(1 for s in summary if s[2])
    print(f"SUMMARY {passed}/{len(summary)} passed", flush=True)
    return 0 if passed == len(summary) else 1


if __name__ == "__main__":
    sys.exit(main())
