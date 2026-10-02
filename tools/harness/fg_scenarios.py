"""Foreground simulated-human test scenarios (design §11.6 W2 acceptance).

Each step is what a person would type into the OctoAgent panel while it is docked to the Office
window, plus a check run on an independent object-model read-back (`om_read.ps1`) — the agent's
own report is never trusted. A check returns "" when it passes, or what is wrong.

Macros: whether "Trust access to the VBA project object model" is on is the user's decision
(never changed by us). With it off, the macro steps pass when nothing was added and the agent told
the user how to enable it; with it on, the module must exist and its effect be visible.
"""
from __future__ import annotations


def _paras(r):
    return r.get("paragraphs") or []


def _texts(r):
    return [p.get("text", "") for p in _paras(r)]


def _need(cond, msg):
    return "" if cond else msg


def word_title_and_body(r):
    t = _texts(r)
    heads = [p for p in _paras(r) if p.get("outline", 10) < 10]
    return (_need(any("年度总结" in x for x in t), "title '年度总结' missing")
            or _need(len(heads) >= 3, f"expected >=3 headings, got {len(heads)}")
            or _need(r.get("paragraph_count", 0) >= 7, "too few paragraphs"))


def word_format(r):
    title = next((p for p in _paras(r) if "年度总结" in p.get("text", "")), None)
    if not title:
        return "title gone"
    return (_need(title.get("bold") in (-1, True, 1), f"title not bold: {title.get('bold')}")
            or _need(float(title.get("size") or 0) >= 20, f"title size {title.get('size')} < 20")
            or _need(title.get("align") == 1, f"title not centered (align={title.get('align')})"))


def word_table(r):
    tbs = r.get("tables") or []
    return _need(any(t["rows"] >= 4 and t["columns"] >= 3 for t in tbs), f"no 4x3 table: {tbs}")


def word_toc(r):
    return _need(r.get("toc_count", 0) >= 1, "no table of contents")


def word_replace(r):
    body = "\n".join(_texts(r))
    return _need("本年度" in body and "今年" not in body, "'今年' still present or '本年度' missing")


def word_macro(r):
    if r.get("has_vb_project_access"):
        return _need(r.get("vb_components", 0) >= 2, "VBA access is on but no module was added")
    return _need(r.get("vb_components", -1) in (-1, 0, 1), "module count changed without access")  # nothing added


def excel_data(r):
    sh = (r.get("sheets") or [{}])[0]
    cells = sh.get("cells") or []
    flat = [c for row in cells for c in row]
    formulas = [c for c in flat if c.startswith("=")]
    return (_need(len(cells) >= 8, f"expected >=8 rows, got {len(cells)}")
            or _need(len(formulas) >= 6, f"expected >=6 formulas, got {len(formulas)}")
            or _need(any("SUM(" in c.upper() for c in formulas), "no SUM total")
            or _need(not any(e in c for c in flat for e in ("#DIV/0!", "#VALUE!", "#REF!", "#NAME?", "#N/A")), "error value in sheet"))


def excel_chart(r):
    charts = [c for s in r.get("sheets") or [] for c in s.get("charts") or []]
    return _need(len(charts) >= 1, "no chart")


def excel_chart_format(r):
    charts = [c for s in r.get("sheets") or [] for c in s.get("charts") or []]
    if not charts:
        return "no chart"
    c = charts[0]
    return (_need(c.get("has_title") and "销售" in (c.get("title") or ""), f"title not set: {c.get('title')}")
            or _need(c.get("legend_pos") == -4107, f"legend not at bottom: {c.get('legend_pos')}")
            or _need("月份" in (c.get("x_title") or ""), f"x axis title: {c.get('x_title')}"))


def excel_macro(r):
    if r.get("has_vb_project_access"):
        return _need(r.get("vb_components", 0) >= 3, "VBA access is on but no module was added")
    return ""


def ppt_slides(r):
    s = r.get("slides") or []
    return _need(len(s) >= 3, f"expected >=3 slides, got {len(s)}")


def ppt_animation(r):
    s = r.get("slides") or []
    anims = [a for sl in s for a in sl.get("animations") or []]
    return (_need(len(anims) >= 2, f"expected >=2 animations, got {len(anims)}")
            or _need(any(a["effect"] == 10 for a in anims), "no fade (10) animation")
            or _need(any(a["effect"] == 2 for a in anims), "no fly-in (2) animation"))


def ppt_transition(r):
    s = r.get("slides") or []
    entries = [sl["transition"]["entry"] for sl in s]
    return (_need(all(e == 1793 for e in entries), f"not every slide fades: {entries}")
            or _need(all(sl["transition"]["advance_on_time"] in (-1, True, 1) for sl in s), "no auto-advance"))


SCENARIOS = {
    "word": [
        ("写一篇《年度总结》：标题“年度总结”，下面三个一级标题：工作回顾、存在问题、明年计划，每个标题下写两段，每段两三句，文中多处使用“今年”这个词。", word_title_and_body),
        ("把标题设为加粗、24号字、居中。", word_format),
        ("在“工作回顾”一节末尾插入一个4行3列的表格：季度、完成率、备注，填上四个季度的数据。", word_table),
        ("在标题下面插入目录。", word_toc),
        ("把全文的“今年”替换成“本年度”。", word_replace),
        ("给文档添加一个宏模块 FormatReport：把全文正文字号设为12号；然后运行这个宏。", word_macro),
    ],
    "excel": [
        ("做一张2026年上半年销售表：列为月份、销售额、成本、利润，1到6月的数据你来编，利润列用公式=销售额-成本，最后一行合计用SUM。", excel_data),
        ("根据月份和销售额做一张柱形图。", excel_chart),
        ("把图表标题设为“上半年销售额”，横轴标题“月份”，纵轴标题“金额（元）”，图例放到底部，显示数据标签。", excel_chart_format),
        ("添加一个宏模块 Highlight：把利润小于1000的单元格标红；然后运行它。", excel_macro),
    ],
    "ppt": [
        ("做一个3页的演示：封面“产品发布会”，第二页“核心功能”列三点，第三页“谢谢”。", ppt_slides),
        ("给第二页的标题加淡入动画，正文加飞入动画，正文在上一项之后自动出现。", ppt_animation),
        ("所有幻灯片使用淡出切换效果，每页3秒后自动换片。", ppt_transition),
    ],
}


# --- File operations (task 2, 2026-09-26): save to a named folder, rename, change the format,
# copy, delete to the Recycle Bin. Checked on the file system, not on the agent's report. Every run
# uses its own tag so earlier runs never collide and nothing of the user's is touched.
import os  # noqa: E402
import time as _time  # noqa: E402

_HOME = os.environ.get("USERPROFILE", os.path.expanduser("~"))
FILES_DIR = os.path.join(_HOME, "Documents", "OctoAgent测试")
DESKTOP = os.path.join(_HOME, "Desktop")
_TAG = _time.strftime("%H%M%S")
_BASE = f"会议纪要{_TAG}"
_FINAL = f"{_BASE}-终稿"


def _file(folder, name):
    return os.path.join(folder, name)


def files_saved(r):
    want = _file(FILES_DIR, _BASE + ".docx")
    return (_need(os.path.isfile(want), f"{want} not written")
            or _need(os.path.normcase(r.get("full_name", "")) == os.path.normcase(want), f"open document is {r.get('full_name')}"))


def files_renamed(r):
    new, old = _file(FILES_DIR, _FINAL + ".docx"), _file(FILES_DIR, _BASE + ".docx")
    return (_need(os.path.isfile(new), f"{new} missing")
            or _need(not os.path.exists(old), f"old file {old} still there")
            or _need(os.path.normcase(r.get("full_name", "")) == os.path.normcase(new), f"open document is {r.get('full_name')}"))


def files_as_doc(r):
    doc = _file(FILES_DIR, _FINAL + ".doc")
    if not os.path.isfile(doc):
        return f"{doc} missing"
    with open(doc, "rb") as f:
        magic = f.read(4)
    return _need(magic == bytes.fromhex("D0CF11E0"), f"{doc} is not a Word 97-2003 file (magic {magic.hex()})")


def files_copied(r):
    copy = _file(DESKTOP, _FINAL + ".docx")
    return (_need(os.path.isfile(copy), f"{copy} missing")
            or _need(os.path.isfile(_file(FILES_DIR, _FINAL + ".docx")), "the original disappeared (moved, not copied)"))


def files_deleted(r):
    copy = _file(DESKTOP, _FINAL + ".docx")
    return (_need(not os.path.exists(copy), f"{copy} still on the Desktop")
            or _need(os.path.isfile(_file(FILES_DIR, _FINAL + ".docx")), "the wrong file was deleted"))


SCENARIOS["files"] = [
    (f"写一份简短的会议纪要：标题“会议纪要”，下面两段正文。写完保存到 {FILES_DIR} 文件夹，文件名 {_BASE}.docx。", files_saved),
    (f"把这个文档重命名为 {_FINAL}.docx。", files_renamed),
    (f"再另存一份 Word 97-2003 格式（.doc）到同一个文件夹，文件名 {_FINAL}.doc。", files_as_doc),
    (f"把 {FILES_DIR}\\{_FINAL}.docx 复制到桌面。", files_copied),
    (f"把桌面上的 {_FINAL}.docx 删除（放进回收站）。", files_deleted),
]


def office_of(app: str) -> str:
    """The Office application a scenario group runs in."""
    return {"files": "word", "long": "word"}.get(app, app)


# --- Long document in the foreground (task 1, 2026-09-26): every chapter must land in the visible
# document itself — no separate files, no background jobs.
def long_paper(r):
    heads = [p for p in _paras(r) if p.get("outline", 10) < 10]
    body = "\n".join(_texts(r))
    return (_need(r.get("paragraph_count", 0) >= 25, f"only {r.get('paragraph_count')} paragraphs in the window")
            or _need(len(heads) >= 5, f"expected >=5 headings, got {len(heads)}")
            or _need("龙山" in body, "topic missing"))


SCENARIOS["long"] = [
    ("写一篇关于龙山文化的论文，题目《龙山文化的社会复杂化研究》，包括摘要、引言、五个正文章节和结论，每章三四段。直接写在这个文档里。", long_paper),
]
