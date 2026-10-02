"""A scripted OpenAI-compatible model for installation tests without a real model service.

    python tools/harness/mock_model.py [port]        # default 18080

It answers /v1/models and /v1/chat/completions (streaming or not). An instruction containing
`[mock:word]`, `[mock:excel]` or `[mock:ppt]` gets a fixed plan, one step per request:
write content with document.edit, save it to the Desktop with document.save, then a final
answer. Anything else gets a plain text answer. Every request is appended to
runs/mock_model.jsonl, so a test can see what the program sent (tools offered, results).

This checks OctoAgent's own path - panel, engine, approvals, Office driver, saving - with a
model that always does the same; it says nothing about the quality of a real model.
"""
from __future__ import annotations

import json
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

LOG = Path(__file__).resolve().parent / "runs" / "mock_model.jsonl"

PLANS = {
    "word": [
        ("document.edit", {"label": "写入季度总结", "ops": [{
            "op": "write_text", "target": {"target": "document"}, "at": "end",
            "text": "# 第三季度工作总结\n本季度完成了安装布局、新引擎和驻守程序三项工作。\n## 下一步\n完成真机验收并发布 0.1.9。",
        }]}),
        ("document.save", {"where": "as", "path": "OA-mock-Word.docx"}),
    ],
    "excel": [
        ("document.edit", {"label": "写入销售表", "ops": [{
            "op": "write_range", "sheet": None, "top_left": "A1",
            "values": [["月份", "销售额"], ["7月", 120], ["8月", 135], ["9月", 150]],
        }, {
            "op": "set_formula", "sheet": None, "address": "B5", "formula": "=SUM(B2:B4)", "fill_to": None,
        }]}),
        ("document.save", {"where": "as", "path": "OA-mock-Excel.xlsx"}),
    ],
    "ppt": [
        ("document.edit", {"label": "添加幻灯片", "ops": [{
            "op": "add_slide", "after": None, "layout": "text", "title": "第三季度回顾",
            "body": ["安装布局", "新引擎", "驻守程序"], "notes": None,
        }]}),
        ("document.save", {"where": "as", "path": "OA-mock-PPT.pptx"}),
    ],
}


def text_of(content) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return " ".join(p.get("text", "") for p in content if isinstance(p, dict))
    return ""


def decide(messages: list[dict]) -> tuple[str | None, dict | None, str]:
    """(tool, args, text) for the next turn."""
    last_user = max((i for i, m in enumerate(messages) if m.get("role") == "user"), default=-1)
    instruction = text_of(messages[last_user].get("content")) if last_user >= 0 else ""
    done = sum(1 for m in messages[last_user + 1:] if m.get("role") == "tool")
    for app, plan in PLANS.items():
        if f"[mock:{app}]" in instruction:
            if done < len(plan):
                tool, args = plan[done]
                return tool, args, ""
            results = [text_of(m.get("content"))[:200] for m in messages[last_user + 1:] if m.get("role") == "tool"]
            return None, None, f"已完成（模拟模型）：{app} 文档已写入并保存到桌面。工具结果：{results}"
    return None, None, "你好，我是测试用的模拟模型。"


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):  # quiet
        pass

    def _json(self, code: int, obj) -> None:
        body = json.dumps(obj, ensure_ascii=False).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path.rstrip("/").endswith("/models"):
            self._json(200, {"object": "list", "data": [{"id": "mock-office", "object": "model"}]})
        else:
            self._json(404, {"error": "not found"})

    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        req = json.loads(self.rfile.read(n) or b"{}")
        messages = req.get("messages", [])
        tool, args, text = decide(messages)
        LOG.parent.mkdir(exist_ok=True)
        with LOG.open("a", encoding="utf-8") as f:
            f.write(json.dumps({
                "t": time.time(),
                "tools": [t.get("function", {}).get("name") for t in req.get("tools", [])],
                "last": messages[-1] if messages else None,
                "answer": {"tool": tool, "args": args, "text": text},
            }, ensure_ascii=False) + "\n")
        call_id = f"call_{int(time.time() * 1000)}"
        if not req.get("stream"):
            msg = {"role": "assistant", "content": text or None}
            if tool:
                msg["tool_calls"] = [{"id": call_id, "type": "function",
                                      "function": {"name": tool, "arguments": json.dumps(args, ensure_ascii=False)}}]
            self._json(200, {"id": call_id, "object": "chat.completion", "model": "mock-office",
                             "choices": [{"index": 0, "message": msg,
                                          "finish_reason": "tool_calls" if tool else "stop"}],
                             "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}})
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "close")
        self.end_headers()

        def chunk(delta: dict, finish=None) -> None:
            data = {"id": call_id, "object": "chat.completion.chunk", "model": "mock-office",
                    "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
            self.wfile.write(f"data: {json.dumps(data, ensure_ascii=False)}\n\n".encode("utf-8"))
            self.wfile.flush()

        chunk({"role": "assistant", "content": ""})
        if tool:
            chunk({"tool_calls": [{"index": 0, "id": call_id, "type": "function",
                                   "function": {"name": tool, "arguments": ""}}]})
            arg_text = json.dumps(args, ensure_ascii=False)
            for i in range(0, len(arg_text), 40):
                chunk({"tool_calls": [{"index": 0, "function": {"arguments": arg_text[i:i + 40]}}]})
            chunk({}, "tool_calls")
        else:
            for i in range(0, len(text), 8):
                chunk({"content": text[i:i + 8]})
            chunk({}, "stop")
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()
        self.close_connection = True


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 18080
    print(f"mock model on http://127.0.0.1:{port}/v1", flush=True)
    ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
