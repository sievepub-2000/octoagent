#!/usr/bin/env python3
"""Run task cards one after another (one "lane"); two lanes run in parallel against the 2-seat vLLM.

    uv run --python 3.11 tools/subagent/oa_lane.py tasks/a.md tasks/b.md ...

A failed card does not stop the lane; the summary at the end lists every result.
"""
from __future__ import annotations

import json
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent


def main() -> int:
    results = []
    for card in sys.argv[1:]:
        t = time.time()
        print(f"=== START {card}", flush=True)
        p = subprocess.run([sys.executable, str(HERE / "oa_sub.py"), "--task", card], cwd=HERE.parents[1])
        results.append({"card": card, "exit": p.returncode, "minutes": round((time.time() - t) / 60, 1)})
        print(f"=== END {card} exit={p.returncode} ({results[-1]['minutes']} min)", flush=True)
    print("LANE-SUMMARY " + json.dumps(results, ensure_ascii=False), flush=True)
    return 0 if all(r["exit"] == 0 for r in results) else 1


if __name__ == "__main__":
    sys.exit(main())
