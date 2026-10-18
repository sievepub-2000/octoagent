"""Install WeKnora Lite and a local embedding model as OctoAgent background services, and connect
OctoAgent to them (2026-10-03).

    python tools/weknora/setup.py install  --octoagent "D:\\Program Files\\OctoAgent" \\
        --weknora-exe <WeKnora-lite.exe> --weknora-src <WeKnora source tree> \\
        --jieba-dict <gojieba deps/cppjieba/dict> \\
        --llama-dir <llama.cpp build> --model <bge-m3-Q4_K_M.gguf> --gateway <octoagent-embed.exe>
    python tools/weknora/setup.py provision --octoagent "D:\\Program Files\\OctoAgent"

`install` copies the programs into extensions\\services\\{embedding,weknora} with a service.toml
each; the resident guard starts them (restart OctoAgent, or its guard, afterwards).
`provision` (once both answer) creates the local WeKnora account, registers the embedding model,
creates the knowledge base and an MCP endpoint, and writes OctoAgent's side:
extensions\\mcp\\weknora\\server.json and the `local-embed` model profile used by OctoAgent's own
knowledge base (kb.embedding_profile). Both steps can be run again; what exists is kept.

Secrets (WeKnora's AES / JWT keys, the local account, the endpoint token) are generated here and
written only to files under the install folder; nothing is printed.
"""
from __future__ import annotations

import argparse
import json
import re
import secrets
import shutil
import sys
import time
import tomllib
import urllib.error
import urllib.request
from pathlib import Path

EMBED_PORT = 8090
WEKNORA_PORT = 8080
EMBED_URL = f"http://127.0.0.1:{EMBED_PORT}/v1"
WEKNORA = f"http://127.0.0.1:{WEKNORA_PORT}"
MODEL_ALIAS = "bge-m3"
DIMENSION = 1024
KB_NAME = "OctoAgent 知识库"
PDF_RULE = {"file_types": ["pdf"], "engine": "anydoc"}

opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8", newline="\n")


def copy_tree(src: Path, dst: Path, keep=lambda f: True) -> None:
    for f in src.rglob("*"):
        if f.is_file() and keep(f):
            t = dst / f.relative_to(src)
            t.parent.mkdir(parents=True, exist_ok=True)
            if not t.exists() or t.stat().st_size != f.stat().st_size:
                shutil.copy2(f, t)


def install(a) -> None:
    root = Path(a.octoagent) / "extensions" / "services"
    # -- the embedding model (llama.cpp server, OpenAI-compatible /v1/embeddings) --
    emb = root / "embedding"
    # Only the server and the libraries it loads; the release also carries some twenty tools
    # (bench, quantize, cli …) the service never runs.
    def server_part(f: Path) -> bool:
        n = f.name.lower()
        if n.endswith(".exe"):
            return n in ("llama-server.exe", "octoagent-embed.exe")
        if n.endswith("-impl.dll"):
            return n == "llama-server-impl.dll"
        return n.endswith(".dll") or n.startswith("license")
    copy_tree(Path(a.llama_dir), emb, server_part)
    for f in list(emb.iterdir()):
        if f.is_file() and not server_part(f) and f.name != "service.toml":
            f.unlink()
    model = emb / "models" / Path(a.model).name
    # One model only: an older one (bge-m3 Q8) is removed, not kept.
    for old in (emb / "models").glob("*.gguf") if (emb / "models").is_dir() else []:
        if old.name != model.name:
            old.unlink()
    if not model.exists():
        model.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(a.model, model)
    # The embedding gateway (octoagent-embed, 2026-10-17) answers at EMBED_URL: the cloud's
    # bge-m3 first, llama-server on port 8091 (started by it) when the cloud fails. The packaged
    # service.toml comes from `cargo xtask dist`; this one is the same.
    if a.gateway:
        shutil.copy2(a.gateway, emb / "octoagent-embed.exe")
    write(emb / "service.toml", f'''# Embeddings for OctoAgent's knowledge base and WeKnora (OpenAI-compatible): the cloud's
# bge-m3 first, this computer's (llama.cpp, started when needed) when the cloud fails.
name = "embedding"
description = "bge-m3 embeddings at {EMBED_URL} (cloud first, this computer as fallback)"
command = "octoagent-embed.exe"
health = "http://127.0.0.1:{EMBED_PORT}/health"
''')
    # -- WeKnora Lite --
    wk = root / "weknora"
    wk.mkdir(parents=True, exist_ok=True)
    exe = wk / "WeKnora-lite.exe"
    # Running services keep their program locked: copy only a changed one.
    if not exe.exists() or exe.stat().st_size != Path(a.weknora_exe).stat().st_size:
        shutil.copy2(a.weknora_exe, exe)
    src = Path(a.weknora_src)
    copy_tree(src / "migrations", wk / "migrations")
    # gojieba's dictionaries, read from next to the program (tools/weknora/patch_jieba.py).
    dic = Path(a.jieba_dict)
    if not (dic / "jieba.dict.utf8").is_file():
        sys.exit(f"--jieba-dict: no jieba.dict.utf8 in {dic} (gojieba's deps/cppjieba/dict)")
    copy_tree(dic, wk / "dict" / "jieba")
    if not (wk / "config" / "config.yaml").exists():
        copy_tree(src / "config", wk / "config")
    cfg = wk / "config" / "config.yaml"
    text = cfg.read_text(encoding="utf-8")
    # Only this computer may reach it.
    cfg.write_text(re.sub(r'(?m)^  host: "0\.0\.0\.0"', '  host: "127.0.0.1"', text), encoding="utf-8", newline="\n")
    (wk / "data" / "files").mkdir(parents=True, exist_ok=True)
    env = wk / ".env.lite"
    if not env.exists():
        lines = [l for l in (src / ".env.lite.example").read_text(encoding="utf-8").splitlines()
                 if l.strip() and not l.lstrip().startswith("#")]
        values = {
            "GIN_MODE": "release", "LOG_LEVEL": "info",
            "SYSTEM_AES_KEY": secrets.token_hex(16), "JWT_SECRET": secrets.token_hex(32),
            "OLLAMA_BASE_URL": "http://127.0.0.1:11434",
        }
        out = []
        for l in lines:
            k = l.split("=", 1)[0].strip()
            out.append(f"{k}={values[k]}" if k in values else l)
        write(env, "\n".join(out) + "\n")
    write(wk / "service.toml", f'''# WeKnora Lite (Tencent, MIT): knowledge base with document parsing, keyword + vector search
# and an MCP server (Streamable HTTP) that OctoAgent uses. Only reachable from this computer.
name = "weknora"
description = "WeKnora knowledge base at {WEKNORA} (MCP: /mcp/<endpoint>)"
command = "WeKnora-lite.exe"
env_file = ".env.lite"
health = "{WEKNORA}/health"
after = ["embedding"]
# Started when OctoAgent first uses it, stopped after 20 minutes without use.
on_demand = true
idle_stop_min = 20

[env]
NO_PROXY = "127.0.0.1,localhost"
# WeKnora refuses model addresses on this computer unless listed: the local embedding service.
SSRF_WHITELIST_EXTRA = "127.0.0.1"
''')
    print("installed:", emb, wk)


def call(method: str, path: str, body=None, token: str | None = None):
    req = urllib.request.Request(WEKNORA + path, data=None if body is None else json.dumps(body).encode(), method=method)
    req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    try:
        with opener.open(req, timeout=120) as r:
            return r.status, json.loads(r.read() or b"{}")
    except urllib.error.HTTPError as e:
        try:
            return e.code, json.loads(e.read() or b"{}")
        except Exception:
            return e.code, {}


def wait_for(url: str, seconds: int) -> bool:
    t = time.time()
    while time.time() - t < seconds:
        try:
            with opener.open(url, timeout=5):
                return True
        except urllib.error.HTTPError:
            return True
        except Exception:
            time.sleep(3)
    return False


def provision(a) -> None:
    oa = Path(a.octoagent)
    wk = oa / "extensions" / "services" / "weknora"
    state_file = wk / "data" / "octoagent.json"
    state = json.loads(state_file.read_text()) if state_file.exists() else {}
    for name, url in [("embedding", f"http://127.0.0.1:{EMBED_PORT}/health"), ("weknora", f"{WEKNORA}/health")]:
        if not wait_for(url, 300):
            sys.exit(f"{name} does not answer at {url}: is OctoAgent's guard running?")
    if "account" not in state:
        acc = {"username": "octoagent", "email": "octoagent@localhost.test", "password": secrets.token_urlsafe(18)}
        st, r = call("POST", "/api/v1/auth/register", acc)
        if st not in (200, 201):
            sys.exit(f"register: {st} {r.get('message') or r}")
        state["account"] = acc
        state_file.write_text(json.dumps(state, ensure_ascii=False), encoding="utf-8")
    acc = state["account"]
    st, r = call("POST", "/api/v1/auth/login", {"email": acc["email"], "password": acc["password"]})
    token = r.get("token") or (r.get("data") or {}).get("token")
    if not token:
        sys.exit(f"login: {st} {r.get('message')}")
    if "model" not in state:
        st, r = call("POST", "/api/v1/models", {
            "name": MODEL_ALIAS, "display_name": "bge-m3（本机）", "type": "Embedding", "source": "remote",
            "description": "OctoAgent local embedding service",
            "parameters": {"base_url": EMBED_URL, "api_key": "local", "provider": "generic",
                           "embedding_parameters": {"dimension": DIMENSION}},
        }, token)
        model_id = (r.get("data") or {}).get("id")
        if not model_id:
            sys.exit(f"model: {st} {r.get('message') or r}")
        state["model"] = model_id
        state_file.write_text(json.dumps(state, ensure_ascii=False), encoding="utf-8")
    if "kb" not in state:
        st, r = call("POST", "/api/v1/knowledge-bases", {
            "name": KB_NAME, "description": "OctoAgent 的增强知识库（WeKnora）",
            "embedding_model_id": state["model"],
            "indexing_strategy": {"vector_enabled": True, "keyword_enabled": True, "wiki_enabled": False, "graph_enabled": False},
        }, token)
        kb_id = (r.get("data") or {}).get("id")
        if not kb_id:
            sys.exit(f"knowledge base: {st} {r.get('message') or r}")
        state["kb"] = kb_id
        state_file.write_text(json.dumps(state, ensure_ascii=False), encoding="utf-8")
    # WeKnora sends PDF to its Python DocReader, which is not installed here: read PDFs (text, not
    # scans) with the anydoc converter linked into WeKnora-lite.exe, like the office formats.
    st, r = call("GET", f"/api/v1/knowledge-bases/{state['kb']}", token=token)
    kb = r.get("data") or {}
    chunking = kb.get("chunking_config") or {}
    if PDF_RULE not in (chunking.get("parser_engine_rules") or []):
        chunking["parser_engine_rules"] = [x for x in chunking.get("parser_engine_rules") or []
                                           if "pdf" not in x.get("file_types", [])] + [PDF_RULE]
        st, r = call("PUT", f"/api/v1/knowledge-bases/{state['kb']}", {
            "name": kb["name"], "description": kb.get("description", ""),
            "config": {"chunking_config": chunking, "image_processing_config": kb.get("image_processing_config") or {}},
        }, token)
        if st != 200:
            sys.exit(f"knowledge base parser rules: {st} {r.get('message') or r}")
    if "endpoint" not in state:
        st, r = call("POST", "/api/v1/mcp-endpoints", {
            "name": "octoagent", "description": "OctoAgent", "knowledge_base_ids": [state["kb"]]}, token)
        d = r.get("data") or {}
        if not (d.get("id") and d.get("token")):
            sys.exit(f"MCP endpoint: {st} {r.get('message') or list(d)}")
        state["endpoint"] = {"id": d["id"], "token": d["token"]}
        state_file.write_text(json.dumps(state, ensure_ascii=False), encoding="utf-8")
    # -- OctoAgent: WeKnora as an MCP server --
    ep = state["endpoint"]
    write(oa / "extensions" / "mcp" / "weknora" / "server.json", json.dumps({
        "name": "weknora", "type": "http", "url": f"{WEKNORA}/mcp/{ep['id']}",
        "headers": {"Authorization": f"Bearer {ep['token']}"},
    }, ensure_ascii=False, indent=2) + "\n")
    # -- OctoAgent: the embedding model for its own knowledge base --
    providers = oa / "config" / "providers.toml"
    ptext = providers.read_text(encoding="utf-8")
    if 'id = "local-embed"' not in ptext:
        ptext = ptext.rstrip("\n") + f'''

[[llm.profiles]]
id = "local-embed"
name = "本机向量模型 · bge-m3"
provider = "open_ai_compatible"
base_url = "{EMBED_URL}"
model = "{MODEL_ALIAS}"
context_tokens = 8192
max_output_tokens = 1
temperature = 0.0
supports_tools = false
supports_vision = false
timeout_s = 60
preset = ""
thinking = "off"
'''
        tomllib.loads(ptext)
        write(providers, ptext)
    plugins = oa / "config" / "plugins.toml"
    gtext = plugins.read_text(encoding="utf-8") if plugins.exists() else ""
    if re.search(r'(?m)^embedding_profile\s*=', gtext):
        gtext = re.sub(r'(?m)^embedding_profile\s*=.*$', 'embedding_profile = "local-embed"', gtext)
    elif re.search(r'(?m)^\[kb\]\s*$', gtext):
        gtext = re.sub(r'(?m)^\[kb\]\s*$', '[kb]\nembedding_profile = "local-embed"', gtext, count=1)
    else:
        gtext = gtext.rstrip("\n") + '\n\n[kb]\nembedding_profile = "local-embed"\n'
    tomllib.loads(gtext)
    write(plugins, gtext)
    print("provisioned: knowledge base, MCP endpoint, OctoAgent server.json and kb.embedding_profile")


def main() -> None:
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest="cmd", required=True)
    i = sub.add_parser("install")
    i.add_argument("--octoagent", required=True)
    i.add_argument("--weknora-exe", required=True)
    i.add_argument("--weknora-src", required=True)
    i.add_argument("--jieba-dict", required=True,
                   help="gojieba's deps/cppjieba/dict (in `go env GOMODCACHE`)")
    i.add_argument("--llama-dir", required=True)
    i.add_argument("--gateway", help="octoagent-embed.exe (target\\release)")
    i.add_argument("--model", required=True)
    v = sub.add_parser("provision")
    v.add_argument("--octoagent", required=True)
    a = p.parse_args()
    install(a) if a.cmd == "install" else provision(a)


if __name__ == "__main__":
    main()
