"""OctoAgent test harness: computer operation (Cua Driver over MCP) + vision (screen frames).

Used by the lead to test OctoAgent the way a person would: watch the screen, click, type, read
UI trees, and keep a frame-by-frame visual record of what happened.

    from oahx import Hx
    with Hx() as hx:
        w = hx.launch(r"C:\\Windows\\System32\\notepad.exe")
        tree = hx.tree(w["pid"], w["window_id"])
        hx.frame("after-launch")               # one screenshot -> runs/<ts>/NNN-after-launch.png
        with hx.recording(fps=2):              # continuous frames while the block runs
            ...

CLI smoke test:  python tools/harness/oahx.py selftest
"""
from __future__ import annotations

import contextlib
import ctypes
import datetime as dt
import json
import os
import subprocess
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
DRIVER = HERE / "bin" / "cua-driver.exe"
SHOT = ROOT / "tools" / "dev" / "screenshot.ps1"
RUNS = HERE / "runs"


def foreground() -> tuple[int, str]:
    user32 = ctypes.windll.user32
    h = user32.GetForegroundWindow()
    buf = ctypes.create_unicode_buffer(256)
    user32.GetWindowTextW(h, buf, 256)
    return h, buf.value


class Hx:
    """One harness session: a Cua Driver MCP process + a run folder for frames and a log."""

    def __init__(self, name: str = "run") -> None:
        stamp = dt.datetime.now().strftime("%Y%m%d-%H%M%S")
        self.dir = RUNS / f"{stamp}-{name}"
        self.dir.mkdir(parents=True, exist_ok=True)
        self.n_frame = 0
        self.log = (self.dir / "log.jsonl").open("a", encoding="utf-8")
        env = dict(os.environ, CUA_DRIVER_RS_TELEMETRY_ENABLED="0", CUA_TELEMETRY_ENABLED="0")
        self.p = subprocess.Popen([str(DRIVER), "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL, env=env, text=True, encoding="utf-8", bufsize=1)
        self._id = 0
        self._lock = threading.Lock()
        self._rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                 "clientInfo": {"name": "octoagent-harness", "version": "1"}})
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        self.p.stdin.flush()

    # ---- plumbing -------------------------------------------------------------------------
    def __enter__(self) -> "Hx":
        return self

    def __exit__(self, *exc) -> None:
        self.close()

    def close(self) -> None:
        with contextlib.suppress(Exception):
            self.p.stdin.close()
            self.p.wait(timeout=10)
        self.log.close()

    def _rpc(self, method: str, params: dict) -> dict:
        with self._lock:
            self._id += 1
            self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self._id, "method": method, "params": params}) + "\n")
            self.p.stdin.flush()
            while True:
                line = self.p.stdout.readline()
                if not line:
                    raise RuntimeError("cua-driver closed its output")
                msg = json.loads(line)
                if msg.get("id") == self._id:
                    return msg

    def call(self, tool: str, **args) -> dict:
        t = time.perf_counter()
        r = self._rpc("tools/call", {"name": tool, "arguments": args})
        res = r.get("result", r.get("error", {}))
        sc = res.get("structuredContent")
        if not isinstance(sc, dict):
            text = "\n".join(c.get("text", "") for c in res.get("content") or [] if isinstance(c, dict))
            try:
                sc = json.loads(text)
            except Exception:  # noqa: BLE001 - plain-text result
                sc = {"text": text}
        sc["_error"] = bool(res.get("isError"))
        self._note("call", tool=tool, ms=round((time.perf_counter() - t) * 1000), error=sc["_error"],
                   summary=str(sc.get("summary", sc.get("text", "")))[:200])
        return sc

    def _note(self, kind: str, **fields) -> None:
        fields.update(kind=kind, t=dt.datetime.now().isoformat(timespec="milliseconds"), fg=foreground()[1])
        self.log.write(json.dumps(fields, ensure_ascii=False) + "\n")
        self.log.flush()

    # ---- computer operation ---------------------------------------------------------------
    def launch(self, path: str, *args: str) -> dict:
        r = self.call("launch_app", path=path, additional_arguments=list(args))
        win = (r.get("windows") or [{}])[0]
        return {"pid": r.get("pid"), "window_id": win.get("window_id"), "title": win.get("title")}

    def windows(self, pid: int | None = None) -> list[dict]:
        r = self.call("list_windows", **({"pid": pid} if pid else {}))
        return r.get("windows") or []

    def tree(self, pid: int, window_id: int, max_elements: int = 400) -> dict:
        return self.call("get_window_state", pid=pid, window_id=window_id, max_elements=max_elements)

    def find(self, tree: dict, **match) -> dict | None:
        """First element whose fields contain all given values (substring match on strings)."""
        for e in tree.get("elements", []):
            if all(str(v) in str(e.get(k, "")) for k, v in match.items()):
                return e
        return None

    def click(self, pid: int, window_id: int, element: dict, foreground: bool = False) -> dict:
        args = {"pid": pid, "window_id": window_id, "element_token": element["element_token"]}
        if foreground:
            args["delivery_mode"] = "foreground"
        return self.call("click", **args)

    def key(self, pid: int, window_id: int, key: str) -> dict:
        return self.call("press_key", pid=pid, window_id=window_id, key=key)

    # ---- vision -----------------------------------------------------------------------------
    def frame(self, label: str = "") -> Path:
        """Capture the whole screen now; returns the PNG path (view it with the Read tool)."""
        self.n_frame += 1
        out = self.dir / f"{self.n_frame:03d}-{label or 'frame'}.png"
        subprocess.run(["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(SHOT), "-Out", str(out)],
                       capture_output=True, check=False)
        self._note("frame", path=str(out), label=label)
        return out

    @contextlib.contextmanager
    def recording(self, fps: float = 2.0, label: str = "rec"):
        """Frames at `fps` until the block exits (the 'real-time vision' stream of a test step)."""
        stop = threading.Event()

        def loop() -> None:
            while not stop.is_set():
                self.frame(label)
                stop.wait(1.0 / fps)

        th = threading.Thread(target=loop, daemon=True)
        th.start()
        try:
            yield self
        finally:
            stop.set()
            th.join(timeout=10)


def selftest() -> int:
    fg0 = foreground()
    with Hx("selftest") as hx:
        w = hx.launch(r"C:\Windows\System32\notepad.exe")
        time.sleep(0.8)
        t = hx.tree(w["pid"], w["window_id"])
        edit = hx.find(t, role="Edit")
        menu = hx.find(t, label="帮助")
        shot = hx.frame("notepad-launched")
        with hx.recording(fps=2, label="menu"):
            if menu:
                hx.click(w["pid"], w["window_id"], menu)
            time.sleep(1.2)
            hx.key(w["pid"], w["window_id"], "escape")
        subprocess.run(["taskkill", "/F", "/PID", str(w["pid"])], capture_output=True)
        report = {
            "run_dir": str(hx.dir),
            "elements": t.get("element_count"),
            "edit_found": bool(edit),
            "menu_found": bool(menu),
            "frames": hx.n_frame,
            "first_frame": str(shot),
            "foreground_unchanged": foreground()[0] == fg0[0],
        }
    print(json.dumps(report, ensure_ascii=False, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(selftest() if sys.argv[1:] == ["selftest"] else 0)
