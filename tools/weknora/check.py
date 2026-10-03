"""Check the WeKnora service OctoAgent uses: import documents, then search (2026-10-03).

    python tools/weknora/check.py --octoagent "D:\\Program Files\\OctoAgent" <file> ... [--query Q --expect NAME] ...

Uploads every file to the knowledge base made by setup.py, waits until each is parsed and
indexed, then runs each --query through WeKnora's hybrid search (keywords + vectors) and says
whether the first hit comes from the document named by the matching --expect. Prints parse
times, chunk counts and hits; exits 1 when an import fails or a query misses.
"""
from __future__ import annotations

import argparse
import json
import mimetypes
import secrets
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

WEKNORA = "http://127.0.0.1:8080"
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def call(method, path, body=None, token=None, raw=None, ctype="application/json"):
    data = raw if raw is not None else (None if body is None else json.dumps(body).encode())
    req = urllib.request.Request(WEKNORA + path, data=data, method=method)
    req.add_header("Content-Type", ctype)
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    try:
        with opener.open(req, timeout=300) as r:
            return r.status, json.loads(r.read() or b"{}")
    except urllib.error.HTTPError as e:
        try:
            return e.code, json.loads(e.read() or b"{}")
        except Exception:
            return e.code, {}


def upload(kb: str, path: Path, token: str):
    boundary = "----oa" + secrets.token_hex(8)
    ctype = mimetypes.guess_type(path.name)[0] or "application/octet-stream"
    body = (
        f"--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{path.name}\"\r\n"
        f"Content-Type: {ctype}\r\n\r\n"
    ).encode() + path.read_bytes() + f"\r\n--{boundary}--\r\n".encode()
    return call("POST", f"/api/v1/knowledge-bases/{kb}/knowledge/file", raw=body, token=token,
                ctype=f"multipart/form-data; boundary={boundary}")


def items(kb: str, token: str):
    _, r = call("GET", f"/api/v1/knowledge-bases/{kb}/knowledge?page=1&page_size=100", token=token)
    d = r.get("data") or []
    return d if isinstance(d, list) else d.get("items", [])


def main() -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--octoagent", required=True)
    p.add_argument("files", nargs="*")
    p.add_argument("--query", action="append", default=[])
    p.add_argument("--expect", action="append", default=[])
    a = p.parse_args()
    state = json.loads((Path(a.octoagent) / "extensions/services/weknora/data/octoagent.json").read_text(encoding="utf-8"))
    acc, kb = state["account"], state["kb"]
    _, r = call("POST", "/api/v1/auth/login", {"email": acc["email"], "password": acc["password"]})
    token = r["token"]
    ok = True
    present = {i.get("file_name") or i.get("title"): i for i in items(kb, token)}
    for f in map(Path, a.files):
        if f.name in present:
            if present[f.name].get("parse_status") != "failed":
                print(f"= {f.name}: already imported ({present[f.name].get('parse_status')})")
                continue
            call("DELETE", f"/api/v1/knowledge/{present[f.name]['id']}", token=token)
            time.sleep(1)
        t0 = time.time()
        st, r = upload(kb, f, token)
        kid = (r.get("data") or {}).get("id")
        if not kid:
            print(f"✗ {f.name}: upload {st} {r.get('message') or r}")
            ok = False
            continue
        while time.time() - t0 < 600:
            cur = next((i for i in items(kb, token) if i.get("id") == kid), {})
            status = cur.get("parse_status")
            if status in ("completed", "failed"):
                break
            time.sleep(2)
        print(f"{'✓' if status == 'completed' else '✗'} {f.name}: {status} in {time.time() - t0:.1f}s"
              + (f" — {cur.get('error_message')}" if status == "failed" else ""))
        ok &= status == "completed"
    names = {i.get("id"): (i.get("file_name") or i.get("title") or "") for i in items(kb, token)}
    for i, q in enumerate(a.query):
        want = a.expect[i] if i < len(a.expect) else ""
        t0 = time.time()
        st, r = call("POST", f"/api/v1/knowledge-bases/{kb}/hybrid-search",
                     {"query_text": q, "match_count": 3}, token)
        hits = r.get("data") or []
        ms = (time.time() - t0) * 1000
        first = names.get(hits[0].get("knowledge_id"), hits[0].get("knowledge_title", "")) if hits else ""
        hit = bool(hits) and want and want in first
        ok &= bool(hit) or not want
        snippet = (hits[0].get("content", "") if hits else "").replace("\n", " ")[:70]
        print(f"{'✓' if hit else ('·' if not want else '✗')} 「{q}」 → {first or '无结果'} ({ms:.0f} ms) {snippet}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
