#!/usr/bin/env python3
"""Regenerate the bundled model catalog snapshot from models.dev.

    python tools/catalog/refresh.py            # downloads https://models.dev/api.json
    python tools/catalog/refresh.py api.json   # uses a local copy

Writes crates/oa-llm/catalog/snapshot.json: only the providers OctoAgent ships as presets and only
the fields `oa_llm::catalog` reads. The app refreshes the full list online at runtime (on by
default); this snapshot is what works offline and on first start.
"""
from __future__ import annotations

import json
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "crates" / "oa-llm" / "catalog" / "snapshot.json"

# Presets, in the order the settings page lists them.
PROVIDERS = [
    # China
    "deepseek", "alibaba-cn", "moonshotai-cn", "zhipuai", "volcengine", "minimax-cn",
    "tencent-tokenhub", "siliconflow-cn", "stepfun", "xiaomi", "modelscope", "longcat", "bailing",
    # International, closed and open
    "openai", "anthropic", "google", "xai", "mistral", "cohere", "perplexity",
    "groq", "deepinfra", "togetherai", "fireworks-ai", "cerebras", "openrouter",
    # Local runtimes
    "lmstudio",
]

MODEL_KEYS = ["id", "name", "family", "attachment", "reasoning", "reasoning_options", "tool_call",
              "structured_output", "temperature", "interleaved", "modalities", "limit", "cost",
              "release_date", "open_weights"]
PROVIDER_KEYS = ["id", "name", "npm", "api", "env", "doc"]
# Aggregators list hundreds of models; the online refresh / `GET /models` supplies the rest.
MAX_MODELS = {"openrouter": 60, "deepinfra": 40, "togetherai": 40, "siliconflow-cn": 60}


def main() -> int:
    if len(sys.argv) > 1:
        data = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
    else:
        opener = urllib.request.build_opener(urllib.request.ProxyHandler())
        with opener.open("https://models.dev/api.json", timeout=180) as r:
            data = json.loads(r.read().decode("utf-8"))

    out = {}
    for pid in PROVIDERS:
        p = data.get(pid)
        if p is None:
            print(f"warning: provider {pid} not in models.dev", file=sys.stderr)
            continue
        models = sorted(p.get("models", {}).values(), key=lambda m: m.get("release_date") or "", reverse=True)
        models = models[: MAX_MODELS.get(pid, len(models))]
        entry = {k: p[k] for k in PROVIDER_KEYS if k in p}
        entry["models"] = {m["id"]: {k: m[k] for k in MODEL_KEYS if k in m} for m in models}
        out[pid] = entry

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(out, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
    n = sum(len(p["models"]) for p in out.values())
    print(f"wrote {OUT.relative_to(ROOT)}: {len(out)} providers, {n} models, {OUT.stat().st_size // 1024} KiB")
    return 0


if __name__ == "__main__":
    sys.exit(main())
