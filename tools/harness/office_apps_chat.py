"""Ask the panel for Visio and Publisher work like a person would (2026-10-04).

    python tools/harness/office_apps_chat.py ["D:\\Program Files\\OctoAgent"]

Prerequisite: OctoAgent running with its panel shown and its model reachable; Visio and Publisher
installed. Each request is typed and sent, approval cards are accepted as the user would, and the
run passes when the agent used the expected tools (operation log) and the file it was asked for
exists. The programs it opened are left open, as they would be for a person. Results go to
runs/<ts>-officeapps/result.json.
"""
from __future__ import annotations

import json
import os
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import kb_chat_test  # noqa: E402
from kb_chat_test import ask, ops_since  # noqa: E402

# A diagram or a publication takes the local model several minutes, longer than a lookup.
kb_chat_test.TIMEOUT = 1500
from fg_test import Panel  # noqa: E402
from oahx import Hx  # noqa: E402

STAMP = time.strftime("%m%d-%H%M%S")
DESKTOP = Path(os.environ.get("USERPROFILE", "~")) / "Desktop"
CASES = [
    (
        f"用 Visio 新建一张图，画报销审批流程：提交申请 → 部门经理审核 → 财务复核 → 出纳付款 → 完成；"
        f"部门经理审核不通过时退回提交申请。画好后保存到桌面，文件名“OctoAgent测试-报销流程-{STAMP}”。",
        ["visio.draw_diagram", "visio.save"],
        DESKTOP / f"OctoAgent测试-报销流程-{STAMP}.vsdx",
    ),
    (
        f"用 Publisher 新建一份促销传单：大标题“秋季促销”，加粗、红色、居中，字号 40；下面一行“全场八折，10 月 1 日至 10 月 7 日”。"
        f"做好后导出 PDF 到桌面，文件名“OctoAgent测试-传单-{STAMP}”。",
        ["publisher.new", "publisher.export"],
        DESKTOP / f"OctoAgent测试-传单-{STAMP}.pdf",
    ),
]


def main() -> int:
    install = Path(sys.argv[1] if len(sys.argv) > 1 else r"D:\Program Files\OctoAgent")
    results, ok_all = [], True
    with Hx("officeapps") as hx:
        panel = Panel(hx)
        if not panel.click("新建对话"):
            print("note: no new-conversation button; continuing in the current one")
        time.sleep(1)
        for prompt, tools, path in CASES:
            t0 = time.time()
            sent, secs, answer = ask(panel, install, prompt)
            used = [r["tool"] for r in ops_since(install, t0)]
            missing = [t for t in tools if t not in used]
            done = path.is_file()
            ok = sent and not missing and done
            ok_all &= ok
            results.append({"prompt": prompt, "ok": ok, "secs": secs, "tools": used, "missing_tools": missing,
                            "file": str(path), "file_exists": done, "answer": answer[-800:]})
            print(f"{'PASS' if ok else 'FAIL'} {secs}s file={done} missing={missing}\n  tools={used}\n  {answer[-200:]!r}", flush=True)
        (hx.dir / "result.json").write_text(json.dumps(results, ensure_ascii=False, indent=1), encoding="utf-8")
    return 0 if ok_all else 1


if __name__ == "__main__":
    sys.exit(main())
