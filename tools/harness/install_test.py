"""Installation test with the scripted model (2026-10-02): an installed OctoAgent driven like a
person, one Office program at a time, when no real model service is reachable.

    python tools/harness/mock_model.py            # in another window
    "D:\\Program Files\\OctoAgent\\octoagent.exe" --data-dir <test dir> --show
    python tools/harness/install_test.py [word excel ppt]

For each program: click its tile (new document, panel docks), type one instruction, approve the
cards that come up, wait until the panel is idle, then check an independent object-model read-back
and the file on the Desktop, close the program and go on. The model always does the same
(`mock_model.py`): this checks OctoAgent's own path - panel, engine, approvals, Office driver,
Save As - not the quality of a model.
"""
from __future__ import annotations

import json
import os
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from fg_test import TILE, Panel, close_office, om_read, office_running, run_step  # noqa: E402
from oahx import Hx  # noqa: E402

DESKTOP = Path(os.environ.get("USERPROFILE", "~")) / "Desktop"
FILES = {"word": "OA-mock-Word.docx", "excel": "OA-mock-Excel.xlsx", "ppt": "OA-mock-PPT.pptx"}
LOG = HERE / "runs" / "mock_model.jsonl"


def tool_results_since(t0: float) -> list[str]:
    """Tool results the program sent back to the model after `t0`."""
    out = []
    if not LOG.exists():
        return out
    for line in LOG.read_text(encoding="utf-8").splitlines():
        row = json.loads(line)
        last = row.get("last") or {}
        if row["t"] >= t0 and last.get("role") == "tool":
            c = last.get("content")
            out.append(c if isinstance(c, str) else json.dumps(c, ensure_ascii=False))
    return out


def check(app: str, t0: float):
    def run(r: dict) -> str:
        f = DESKTOP / FILES[app]
        if not f.is_file():
            return f"{f} was not saved"
        failed = [x[:160] for x in tool_results_since(t0) if x.startswith(("ERROR", "FATAL"))]
        if failed:
            return f"a tool call failed: {failed}"
        if app == "word":
            texts = [p.get("text", "") for p in r.get("paragraphs") or []]
            heads = [p for p in r.get("paragraphs") or [] if p.get("outline", 10) < 10]
            if not any("第三季度工作总结" in t for t in texts):
                return "title missing"
            if len(heads) < 2:
                return f"expected 2 headings, got {len(heads)}"
        if app == "excel":
            cells = ((r.get("sheets") or [{}])[0]).get("cells") or []
            flat = [c for row in cells for c in row]
            if "月份" not in flat:
                return f"A1 missing: {cells[:2]}"
            # A formula cell reads back as "=SUM(B2:B4) → 405".
            if not any(c.replace(" ", "").upper().startswith("=SUM(B2:B4)") for c in flat):
                return f"no SUM formula: {cells}"
        if app == "ppt":
            if len(r.get("slides") or []) < 1:
                return "no slide"
        return ""
    return run


def main() -> int:
    apps = sys.argv[1:] or ["word", "excel", "ppt"]
    if office_running():
        raise SystemExit(f"close these first (one document at a time): {office_running()}")
    summary = []
    with Hx("install-test") as hx:
        panel = Panel(hx)
        for app in apps:
            (DESKTOP / FILES[app]).unlink(missing_ok=True)
            hx.frame(f"{app}-0-start")
            if not panel.click(TILE[app]):
                raise SystemExit(f"tile for {app} not found")
            deadline = time.time() + 90
            while time.time() < deadline and not om_read(app).get("ok"):
                time.sleep(3)
            time.sleep(6)  # the panel docks and attaches
            hx.frame(f"{app}-0-docked")
            t0 = time.time()
            r = run_step(panel, app, 1, f"[mock:{app}] 写一份第三季度总结并保存到桌面。", check(app, t0))
            print(f"[{app}] {'PASS' if r['ok'] else 'FAIL'} {r['secs']}s approvals={r['approvals']} "
                  f"dialogs={r.get('dialogs')} {r['problem']}", flush=True)
            closed = close_office(app)
            print(f"[{app} close] {closed}", flush=True)
            time.sleep(6)
            hx.frame(f"{app}-closed")
            summary.append({"app": app, **{k: r[k] for k in ("ok", "problem", "secs", "approvals")}})
        (hx.dir / "result.json").write_text(json.dumps(summary, ensure_ascii=False, indent=1), encoding="utf-8")
        print(f"run dir: {hx.dir}", flush=True)
    passed = sum(1 for s in summary if s["ok"])
    print(f"SUMMARY {passed}/{len(summary)} passed", flush=True)
    return 0 if passed == len(summary) else 1


if __name__ == "__main__":
    sys.exit(main())
