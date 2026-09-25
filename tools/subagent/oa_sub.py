#!/usr/bin/env python3
"""OctoAgent coding sub-agent runner.

The lead (Claude) writes a task card; this runner lets the coding sub-agent
(qwen3.8-flash-next on the LAN vLLM) implement it through a small, sandboxed
tool set, runs the configured checks after every write, and records a full
transcript for review. Standard library only.

    uv run --python 3.11 tools/subagent/oa_sub.py --task TASK.md --root DIR \
        --allow "src/**" --check "cargo check --message-format short"
"""
from __future__ import annotations

import argparse
import datetime as dt
import fnmatch
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

API = os.environ.get("OA_SUB_API", "http://192.168.10.2:8080/v1")
MODEL = os.environ.get("OA_SUB_MODEL", "qwen3.8-flash-next")
API_KEY = os.environ.get("OA_SUB_KEY", "")
# omlx (4号机) mixes chain-of-thought into `content` unless thinking is switched off per request.
NO_THINK = os.environ.get("OA_SUB_NO_THINK", "") == "1"
OUTPUT_TAIL = 7000          # chars of check output returned to the model
CONTEXT_BUDGET = 140_000    # chars (~40k tokens) kept before old tool output / written code is elided
CONTEXT_TARGET = 0.6        # elide down to this share of the budget, so the cached prefix stays stable for many turns

SYSTEM_PROMPT = """你是 OctoAgent 项目的编码子代理。主导者（架构师）给你一张任务卡，你只负责按任务卡把代码写出来，并让检查命令全部通过。

工作方式：
- 只能通过工具操作：read_file / list_dir / search 读代码；write_file 写整文件（新建文件时用）；edit_file 用"精确查找/替换"修改已有文件（修编译错误、改测试时**必须优先用 edit_file**，不要为了改几行重写整个文件）；run_check 运行任务卡规定的检查，done 提交。
- 不要写草稿文件（如 _snippet.txt）；只写任务卡要求的文件。
- 先读任务卡列出的文件和接口，再动手；写完立刻 run_check，按编译错误逐条修复，直到全部通过再调用 done。
- 不确定某个库的 API 时，用 search 在给出的依赖源码目录里查真实签名，禁止凭记忆臆造。
- 只能写任务卡允许的路径；不得新增依赖、不得修改 Cargo.toml（除非任务卡明确允许）。

编码规则（违反即返工）：
- Rust 2024 edition；禁止 `static mut`；全局状态用 `std::sync::OnceLock` / `Mutex` / `thread_local!`。
- `unsafe` 只允许出现在任务卡指定的平台模块里，每个 unsafe 块上方写 `// SAFETY:` 说明为什么安全。
- 非测试代码禁止 `unwrap()`；错误用 `anyhow::Result` 向上传播，启动阶段不可恢复的错误用带原因的 `expect("...")`。
- 日志用 `tracing::{info,warn,error,debug}`，不要用 println!。
- 代码注释与文档注释用英文；界面文字按任务卡给的中文。
- 保持 `cargo clippy -- -D warnings` 零告警。

done 的 summary 用中文写：做了什么、每个文件的职责、已知限制。"""

TOOLS = [
    {"type": "function", "function": {"name": "read_file", "description": "Read a UTF-8 text file (project root or an allowed read-only dependency dir).",
        "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "start_line": {"type": "integer"}, "max_lines": {"type": "integer"}}, "required": ["path"]}}},
    {"type": "function", "function": {"name": "list_dir", "description": "List a directory (project root or allowed read-only dirs).",
        "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}}},
    {"type": "function", "function": {"name": "search", "description": "Regex search in files under a directory; returns up to 60 matching lines with file:line.",
        "parameters": {"type": "object", "properties": {"pattern": {"type": "string"}, "path": {"type": "string"}, "glob": {"type": "string", "description": "e.g. *.rs"}}, "required": ["pattern", "path"]}}},
    {"type": "function", "function": {"name": "write_file", "description": "Write the COMPLETE content of a file inside the allowed paths (creates dirs).",
        "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "content": {"type": "string"}}, "required": ["path", "content"]}}},
    {"type": "function", "function": {"name": "edit_file", "description": "Patch an existing file: list of exact search/replace pairs applied in order; each `old` must occur exactly once. Prefer this over write_file for fixes.",
        "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "edits": {"type": "array", "items": {"type": "object", "properties": {"old": {"type": "string"}, "new": {"type": "string"}}, "required": ["old", "new"]}}}, "required": ["path", "edits"]}}},
    {"type": "function", "function": {"name": "run_check", "description": "Run the task's check commands (e.g. cargo check / clippy) and return the result.",
        "parameters": {"type": "object", "properties": {}}}},
    {"type": "function", "function": {"name": "done", "description": "Finish the task. Only call after run_check passes.",
        "parameters": {"type": "object", "properties": {"summary": {"type": "string"}}, "required": ["summary"]}}},
]


def line_ending(path: Path) -> str:
    """The line ending an existing file already uses (the repo mixes both per file), LF for new files."""
    try:
        return "\r\n" if b"\r\n" in path.read_bytes()[:65536] else "\n"
    except OSError:
        return "\n"


class Sandbox:
    def __init__(self, root: Path, allow: list[str], read_only: list[Path], checks: list[str]):
        self.root = root.resolve()
        self.allow = allow
        self.read_only = [p.resolve() for p in read_only]
        self.checks = checks
        self.written: dict[str, int] = {}

    def _resolve(self, path: str, *, writing: bool) -> Path:
        p = Path(path)
        full = (p if p.is_absolute() else self.root / p).resolve()
        if full == self.root or self.root in full.parents:
            if writing:
                rel = full.relative_to(self.root).as_posix()
                if not any(fnmatch.fnmatch(rel, g) for g in self.allow):
                    raise PermissionError(f"write not allowed: {rel}; allowed: {self.allow}")
            return full
        if not writing and any(full == r or r in full.parents for r in self.read_only):
            return full
        raise PermissionError(f"path outside sandbox: {path}")

    def read_file(self, path: str, start_line: int = 1, max_lines: int = 400) -> str:
        lines = self._resolve(path, writing=False).read_text(encoding="utf-8", errors="replace").splitlines()
        start = max(1, start_line)
        chunk = lines[start - 1:start - 1 + max(1, min(max_lines, 1200))]
        body = "\n".join(f"{start + i:5}| {l}" for i, l in enumerate(chunk))
        return f"{path} (lines {start}-{start + len(chunk) - 1} of {len(lines)})\n{body}"

    def list_dir(self, path: str) -> str:
        d = self._resolve(path, writing=False)
        return "\n".join(sorted((e.name + ("/" if e.is_dir() else "")) for e in d.iterdir()))

    def search(self, pattern: str, path: str, glob: str = "*") -> str:
        rx = re.compile(pattern)
        base = self._resolve(path, writing=False)
        hits: list[str] = []
        for f in base.rglob(glob):
            if not f.is_file() or "target" in f.parts:
                continue
            try:
                for n, line in enumerate(f.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
                    if rx.search(line):
                        hits.append(f"{f}:{n}: {line.strip()[:220]}")
                        if len(hits) >= 60:
                            return "\n".join(hits) + "\n[truncated at 60 hits]"
            except OSError:
                continue
        return "\n".join(hits) or "no matches"

    def write_file(self, path: str, content: str) -> str:
        full = self._resolve(path, writing=True)
        full.parent.mkdir(parents=True, exist_ok=True)
        full.write_text(content, encoding="utf-8", newline=line_ending(full))
        rel = full.relative_to(self.root).as_posix()
        self.written[rel] = content.count("\n") + 1
        return f"wrote {rel} ({self.written[rel]} lines)"

    def edit_file(self, path: str, edits: list) -> str:
        """Apply exact search/replace edits in order; every `old` must match exactly once."""
        full = self._resolve(path, writing=True)
        text = full.read_text(encoding="utf-8")
        if isinstance(edits, str):              # some models send the array JSON-encoded
            edits = json.loads(edits)
        for i, e in enumerate(edits, 1):
            old, new = e.get("old", ""), e.get("new", "")
            n = text.count(old) if old else 0
            if n != 1:
                raise ValueError(f"edit {i}: `old` matched {n} times (must be exactly 1); include more surrounding lines, "
                                 "copy text exactly from read_file output without the line-number prefix")
            text = text.replace(old, new, 1)
        full.write_text(text, encoding="utf-8", newline=line_ending(full))
        rel = full.relative_to(self.root).as_posix()
        self.written[rel] = text.count("\n") + 1
        return f"edited {rel}: {len(edits)} edit(s), now {self.written[rel]} lines"

    def run_check(self) -> tuple[bool, str]:
        out = []
        ok = True
        for cmd in self.checks:
            t = time.time()
            p = subprocess.run(cmd, shell=True, cwd=self.root, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=1800)
            text = (p.stdout + p.stderr).strip()
            # keep diagnostics, drop the "Compiling foo" noise
            text = "\n".join(l for l in text.splitlines() if not re.match(r"\s*(Compiling|Checking|Downloaded|Downloading|Locking|Blocking)\b", l))
            ok = ok and p.returncode == 0
            out.append(f"$ {cmd}\nexit={p.returncode} ({time.time() - t:.0f}s)\n{text[-OUTPUT_TAIL:]}")
            if p.returncode != 0:
                break
        return ok, "\n\n".join(out)


def _stream_once(req: urllib.request.Request, opener: urllib.request.OpenerDirector) -> dict:
    """One streaming request, reassembled into the non-streaming response shape.

    Streaming keeps bytes flowing during multi-minute generations; a silent
    non-streaming socket gets reset by middleboxes (seen: WinError 10054).
    """
    content: list[str] = []
    calls: dict[int, dict] = {}
    finish, usage = None, {}
    with opener.open(req, timeout=300) as r:          # timeout applies per read, not to the whole stream
        for raw in r:
            line = raw.decode("utf-8", errors="replace").strip()
            if not line.startswith("data:"):
                continue
            data = line[5:].strip()
            if data == "[DONE]":
                break
            ev = json.loads(data)
            if ev.get("usage"):
                usage = ev["usage"]
            for ch in ev.get("choices") or []:
                d = ch.get("delta") or {}
                if d.get("content"):
                    content.append(d["content"])
                for tc in d.get("tool_calls") or []:
                    slot = calls.setdefault(tc.get("index", 0), {"id": "", "type": "function", "function": {"name": "", "arguments": ""}})
                    if tc.get("id"):
                        slot["id"] = tc["id"]
                    fn = tc.get("function") or {}
                    if fn.get("name"):
                        slot["function"]["name"] += fn["name"]
                    if fn.get("arguments"):
                        slot["function"]["arguments"] += fn["arguments"]
                if ch.get("finish_reason"):
                    finish = ch["finish_reason"]
    if finish is None:
        # The server/connection dropped mid-stream: partial tool arguments would poison the history.
        raise ConnectionError("stream ended without finish_reason")
    msg: dict = {"role": "assistant", "content": "".join(content)}
    if calls:
        msg["tool_calls"] = [calls[i] for i in sorted(calls)]
        for i, c in enumerate(msg["tool_calls"]):
            c["id"] = c["id"] or f"call_{int(time.time() * 1000)}_{i}"
    return {"choices": [{"message": msg, "finish_reason": finish}], "usage": usage}


def chat(messages: list[dict], max_tokens: int) -> dict:
    body = json.dumps({"model": MODEL, "messages": messages, "tools": TOOLS, "tool_choice": "auto",
                       "temperature": 0.2, "max_tokens": max_tokens, "stream": True,
                       "stream_options": {"include_usage": True},
                       **({"chat_template_kwargs": {"enable_thinking": False}} if NO_THINK else {})},
                      ensure_ascii=False).encode("utf-8")
    headers = {"Content-Type": "application/json; charset=utf-8"}
    if API_KEY:
        headers["Authorization"] = f"Bearer {API_KEY}"
    req = urllib.request.Request(f"{API}/chat/completions", data=body, headers=headers)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))  # LAN endpoint: never via proxy
    delays = [5, 15, 30, 60, 120, 180]
    for attempt in range(len(delays) + 1):
        try:
            return _stream_once(req, opener)
        except urllib.error.HTTPError as e:
            if e.code == 400:       # request itself is bad (context too long / malformed history): caller must repair it
                raise
            if attempt == len(delays):
                raise
            print(f"[retry {attempt + 1}] HTTP {e.code}", flush=True)
            time.sleep(delays[attempt])
        except Exception as e:  # noqa: BLE001 - transient network/server errors are retried
            if attempt == len(delays):
                raise
            print(f"[retry {attempt + 1}] {type(e).__name__}: {e}", flush=True)
            time.sleep(delays[attempt])
    raise RuntimeError("unreachable")


def repair_history(messages: list[dict]) -> None:
    """Make every assistant tool call's arguments valid JSON (vLLM rejects the request otherwise)."""
    for m in messages:
        for c in m.get("tool_calls") or []:
            try:
                json.loads(c["function"].get("arguments") or "{}")
            except json.JSONDecodeError:
                c["function"]["arguments"] = "{}"


def elide_old_tool_output(messages: list[dict], budget: int = CONTEXT_BUDGET) -> None:
    """Keep the conversation under `budget` chars.

    Every request re-sends the whole history, so on a local model each turn costs time roughly in
    proportion to it (w1-D2, 2026-09-25: ~95k tokens per turn, ~25 s each, 49 min for 120 turns).
    Old tool results and the code of old write_file/edit_file calls are what grows; the files
    themselves are on disk and can be read again. Once over budget we cut well below it (to
    CONTEXT_TARGET), so the prefix the server caches changes rarely instead of every turn.
    """
    size = sum(len(json.dumps(m, ensure_ascii=False)) for m in messages)
    if size <= budget:
        return
    target = int(budget * CONTEXT_TARGET)
    for m in messages[2:-6]:
        if size <= target:
            return
        if m.get("role") == "tool" and len(m.get("content", "")) > 400:
            size -= len(m["content"]) - 60
            m["content"] = m["content"][:200] + "\n[... elided to save context; read the file again if needed ...]"
        for c in m.get("tool_calls") or []:
            args = c["function"].get("arguments") or ""
            if len(args) > 600 and c["function"].get("name") in ("write_file", "edit_file"):
                try:
                    path = json.loads(args).get("path", "?")
                except json.JSONDecodeError:
                    path = "?"
                short = json.dumps({"path": path, "_elided": f"{len(args)} chars of code, now on disk"}, ensure_ascii=False)
                size -= len(args) - len(short)
                c["function"]["arguments"] = short


PRELOAD_FULL_LINES = 250    # files up to this size are preloaded whole; larger ones as an outline


def preload_text(text: str) -> str:
    """A context file for the first message, which is never elided: whole when small, otherwise
    its header plus an outline of every item with its line number (w2-A, 2026-09-25: five whole
    1.7k-line files made every one of 160 turns cost ~97k tokens)."""
    lines = text.splitlines()
    if len(lines) <= PRELOAD_FULL_LINES:
        return text
    item = re.compile(r"^\s*(pub(\([^)]*\))?\s+)?(async\s+)?(fn|struct|enum|trait|impl|mod|const|type|macro_rules!)\b")
    head = "\n".join(lines[:40])
    outline = "\n".join(f"{i + 1:>5}| {l.rstrip()}" for i, l in enumerate(lines) if item.match(l))
    return (f"{head}\n...\n[outline of all {len(lines)} lines - use read_file with start_line for the parts you need]\n"
            f"{outline}")


def front_matter(text: str) -> tuple[dict, str]:
    """Parse a minimal YAML front matter block (scalars and `- item` lists) at the top of a task card."""
    if not text.startswith("---"):
        return {}, text
    end = text.find("\n---", 3)
    if end < 0:
        return {}, text
    meta: dict = {}
    key = None
    for line in text[3:end].splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if line.startswith((" ", "\t")) and line.strip().startswith("- ") and key:
            meta.setdefault(key, []).append(line.strip()[2:].strip().strip('"'))
        elif ":" in line:
            key, _, val = line.partition(":")
            key, val = key.strip(), val.strip().strip('"')
            meta[key] = val if val else []
    return meta, text[end + 4:].lstrip("\n")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--task", required=True)
    ap.add_argument("--root")
    ap.add_argument("--allow", action="append", default=[])
    ap.add_argument("--read-only", action="append", default=[])
    ap.add_argument("--context", action="append", default=[], help="files preloaded into the first message")
    ap.add_argument("--check", action="append", default=[])
    ap.add_argument("--max-iters", type=int, default=24)
    ap.add_argument("--max-tokens", type=int, default=16000)
    args = ap.parse_args()

    # Task-card front matter supplies defaults for anything not given on the command line.
    meta, card_body = front_matter(Path(args.task).read_text(encoding="utf-8"))
    args.root = args.root or meta.get("root") or "."
    args.allow = args.allow or meta.get("allow", [])
    args.check = args.check or meta.get("check", [])
    args.context = args.context or meta.get("context", [])
    registry = Path(__file__).resolve().parents[2] / ".tools" / "cargo" / "registry" / "src" / "index.crates.io-1949cf8c6b5b557f"
    args.read_only = args.read_only or [str(registry / p) for p in meta.get("read_only", [])]
    if meta.get("max_iters"):
        args.max_iters = int(meta["max_iters"])

    root = Path(args.root)
    sb = Sandbox(root, args.allow, [Path(p) for p in args.read_only], args.check)
    task_path = Path(args.task)
    run_dir = task_path.parent.parent / "runs" / f"{task_path.stem}-{dt.datetime.now():%Y%m%d-%H%M%S}"
    run_dir.mkdir(parents=True, exist_ok=True)
    log = (run_dir / "transcript.jsonl").open("w", encoding="utf-8")

    preload = []
    for c in args.context:
        try:
            preload.append(f"=== {c} ===\n" + preload_text((root / c).read_text(encoding="utf-8")))
        except OSError as e:
            preload.append(f"=== {c} === (unreadable: {e})")
    user = (card_body
            + f"\n\n## 运行环境\n- 项目根：{sb.root}\n- 可写路径：{args.allow}\n- 只读依赖源码目录：{[str(p) for p in sb.read_only]}\n- 检查命令：{args.check}\n"
            + ("\n## 预读文件\n" + "\n\n".join(preload) if preload else ""))
    messages: list[dict] = [{"role": "system", "content": SYSTEM_PROMPT}, {"role": "user", "content": user}]

    usage = {"prompt": 0, "completion": 0}
    summary, t0 = None, time.time()
    research_streak = 0     # consecutive read-only tool calls without any write; guards against endless API hunting
    for it in range(1, args.max_iters + 1):
        elide_old_tool_output(messages)
        repair_history(messages)
        resp = None
        for shrink in (1, 2, 4):
            try:
                resp = chat(messages, args.max_tokens)
                break
            except urllib.error.HTTPError as e:
                print(f"[400] {e.read()[:300]!r}; shrinking context 1/{shrink * 2}", flush=True)
                elide_old_tool_output(messages, CONTEXT_BUDGET // (shrink * 2))
                repair_history(messages)
        if resp is None:
            print("giving up after repeated HTTP 400", flush=True)
            break
        u = resp.get("usage") or {}
        usage["prompt"] += u.get("prompt_tokens", 0)
        usage["completion"] += u.get("completion_tokens", 0)
        msg = resp["choices"][0]["message"]
        calls = msg.get("tool_calls") or []
        messages.append({"role": "assistant", "content": msg.get("content") or "", **({"tool_calls": calls} if calls else {})})
        log.write(json.dumps({"iter": it, "assistant": msg, "usage": u}, ensure_ascii=False) + "\n")
        log.flush()
        print(f"[iter {it}] finish={resp['choices'][0].get('finish_reason')} tools={[c['function']['name'] for c in calls]} "
              f"tok={u.get('completion_tokens')} elapsed={time.time() - t0:.0f}s", flush=True)
        if not calls:
            messages.append({"role": "user", "content": "请通过工具继续：写代码用 write_file，完成后 run_check，全部通过再调用 done。"})
            continue
        for c in calls:
            name = c["function"]["name"]
            try:
                a = json.loads(c["function"].get("arguments") or "{}")
            except json.JSONDecodeError as e:
                c["function"]["arguments"] = "{}"   # keep the history valid for the next request
                result = f"ERROR: arguments are not valid JSON ({e}); resend the call"
            else:
                try:
                    if name == "run_check":
                        ok, text = sb.run_check()
                        result = ("PASS\n" if ok else "FAIL\n") + text
                    elif name == "done":
                        ok, text = sb.run_check()
                        if ok:
                            summary = a.get("summary", "")
                            result = "accepted"
                        else:
                            result = "REJECTED: checks still fail, fix them before done\n" + text
                    else:
                        result = getattr(sb, name)(**a)
                except Exception as e:  # noqa: BLE001 - tool errors go back to the model
                    result = f"ERROR: {type(e).__name__}: {e}"
            print(f"    - {name}: {result.splitlines()[0][:160] if result else ''}", flush=True)
            messages.append({"role": "tool", "tool_call_id": c["id"], "content": result})
            log.write(json.dumps({"iter": it, "tool": name, "result": result[:4000]}, ensure_ascii=False) + "\n")
            research_streak = research_streak + 1 if name in ("search", "read_file", "list_dir") else 0
        if summary is not None:
            break
        if research_streak >= 20:
            research_streak = 0
            messages.append({"role": "user", "content": "你已经连续查阅 20 次还没有写代码。任务卡已给出需要的 API 事实，请现在用 write_file 写出完整文件，再 run_check，让编译器告诉你哪里不对。"})

    report = {"task": str(task_path), "iterations": it, "accepted": summary is not None, "summary": summary,
              "written": sb.written, "usage": usage, "minutes": round((time.time() - t0) / 60, 1)}
    (run_dir / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0 if summary is not None else 2


if __name__ == "__main__":
    sys.exit(main())
