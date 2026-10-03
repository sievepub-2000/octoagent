"""Ask the OctoAgent panel questions that need the knowledge bases, like a person would (2026-10-03).

    python tools/harness/kb_chat_test.py ["D:\\Program Files\\OctoAgent"]

Prerequisite: OctoAgent running with its panel shown (`octoagent.exe --show`) and its model
reachable; WeKnora provisioned (tools/weknora/setup.py) with the test documents imported
(tools/weknora/check.py). Each question is typed and sent; the run passes when the agent called
a tool of the expected source (the operation log) and the answer, read from the panel, has the
expected words (read from the conversation store). Results go to runs/<ts>-kbchat/result.json.
"""
from __future__ import annotations

import json
import sqlite3
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from fg_test import APPROVE, Panel  # noqa: E402
from oahx import Hx  # noqa: E402

# (question, source expected in a tool call of the operation log, words expected in the answer).
# WeKnora is an MCP server: its tools run through `mcp.call` with `"server": "weknora"`.
CASES = [
    ("请用 WeKnora 知识库查一下：电脑睡眠之后，驻守程序会出现什么问题？是怎么修复的？", "weknora", ["睡眠"]),
    ("查一下 WeKnora 知识库：没有向量模型的时候能导入文档吗？", "weknora", ["向量"]),
]
TIMEOUT = 600


def ops_since(install: Path, t0: float) -> list[dict]:
    out = []
    for f in sorted((install / "logs").glob("operations.*.jsonl"))[-2:]:
        for line in f.read_text(encoding="utf-8", errors="replace").splitlines():
            try:
                r = json.loads(line)
            except json.JSONDecodeError:
                continue
            ts = time.mktime(time.strptime(r["timestamp"][:19], "%Y-%m-%dT%H:%M:%S")) - time.timezone
            if ts >= t0 - 2 and r.get("tool"):
                out.append(r)
    return out


def answer_since(install: Path, t0: float) -> str:
    """The agent's last answer after `t0`, from the conversation store (read-only).
    The panel's text is not in the accessibility tree."""
    db = sqlite3.connect(f"file:{install / 'data' / 'octoagent.db'}?mode=ro", uri=True)
    try:
        row = db.execute("SELECT content FROM messages WHERE role = 'assistant' AND created_at >= ? "
                         "ORDER BY created_at DESC, seq DESC LIMIT 1", (int(t0),)).fetchone()
    finally:
        db.close()
    return row[0] if row else ""


def ask(panel: Panel, install: Path, question: str) -> tuple[bool, int, str]:
    t0 = time.time()
    panel.type_instruction(question)
    if not panel.click("发送"):
        return False, 0, "send button not found"
    seen_busy, idle = False, 0
    while time.time() - t0 < TIMEOUT:
        time.sleep(2)
        els = panel.elements()
        for e in els:
            if e.get("role") == "Button" and (e.get("label") or "") in APPROVE:
                panel.hx.click(panel.pid, panel.wid, e)
                break
        if panel.busy(els):
            seen_busy, idle = True, 0
        else:
            idle += 1
        if (seen_busy and idle >= 2) or (not seen_busy and idle >= 8):
            break
    time.sleep(2)
    return True, round(time.time() - t0), answer_since(install, t0)


def main() -> int:
    install = Path(sys.argv[1] if len(sys.argv) > 1 else r"D:\Program Files\OctoAgent")
    results, ok_all = [], True
    with Hx("kbchat") as hx:
        panel = Panel(hx)
        for q, source, words in CASES:
            t0 = time.time()
            sent, secs, answer = ask(panel, install, q)
            hx.frame("answered")
            ops = ops_since(install, t0)
            tools = [r["tool"] for r in ops]
            used = any(source in (r["tool"] + r.get("args", "")).lower() for r in ops)
            missing = [w for w in words if w not in answer]
            ok = sent and used and not missing
            ok_all &= ok
            results.append({"question": q, "ok": ok, "secs": secs, "tools": tools, "missing": missing,
                            "answer": answer[-1500:]})
            print(f"{'PASS' if ok else 'FAIL'} {secs}s tools={tools} missing={missing}\n  {answer[-300:]!r}", flush=True)
        (hx.dir / "result.json").write_text(json.dumps(results, ensure_ascii=False, indent=1), encoding="utf-8")
    return 0 if ok_all else 1


if __name__ == "__main__":
    sys.exit(main())
