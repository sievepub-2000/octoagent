#!/usr/bin/env python3
"""Extract translatable strings (ADR-0001) into `i18n/octoagent.pot` and report what
`crates/oa-i18n/locales/<locale>.po` is still missing.

    uv run --python 3.11 tools/i18n/extract.py [--check zh-CN]

Sources:
  * `.slint`: I18n.tr("…"), I18n.trc("ctx", "…"), I18n.trf("…", …), I18n.trf2("…", …),
    I18n.trn("singular", "plural", …)
  * Rust: `tr("…")` / `trc("ctx", "…")` / `trn("…", "…", …)` calls and the label/description/
    caption literals of the settings table (`apps/octoagent/src/bridge/settings.rs`).
"""
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
POT = ROOT / "i18n" / "octoagent.pot"
LOCALES = ROOT / "crates" / "oa-i18n" / "locales"
SCAN_DIRS = [ROOT / "crates", ROOT / "apps"]
SKIP_DIRS = {"target", ".tools", "runs", "node_modules"}

STR = r'"((?:[^"\\]|\\.)*)"'
PATTERNS = [
    (re.compile(r"I18n\.trc\(\s*" + STR + r"\s*,\s*" + STR), ("ctx", "id")),
    (re.compile(r"I18n\.trn\(\s*" + STR + r"\s*,\s*" + STR), ("id", "plural")),
    (re.compile(r"I18n\.tr[f2]*\(\s*" + STR), ("id",)),
    (re.compile(r"\.trc\(\s*" + STR + r"\s*,\s*" + STR), ("ctx", "id")),
    (re.compile(r"\.trn\(\s*" + STR + r"\s*,\s*" + STR), ("id", "plural")),
    (re.compile(r"\.tr\(\s*" + STR), ("id",)),
    (re.compile(r"\btr\(\s*" + STR), ("id",)),
]
# Settings table rows: row!("key", "group", "label", "description", …) and choice labels.
ROW = re.compile(r"row!\(\s*" + STR + r"\s*,\s*" + STR + r"\s*,\s*" + STR + r"\s*,\s*" + STR)
PAIR = re.compile(r"\(\s*" + STR + r"\s*,\s*" + STR + r"\s*\)")
GROUP = re.compile(r"GroupSpec\s*\{\s*id:\s*" + STR + r"\s*,\s*title:\s*" + STR)
KIND_BUTTON = re.compile(r"Kind::Button\(\s*" + STR + r"\s*\)")


def unescape(s: str) -> str:
    return s.replace('\\"', '"').replace("\\n", "\n").replace("\\\\", "\\")


def files() -> list[Path]:
    out: list[Path] = []
    for base in SCAN_DIRS:
        for p in base.rglob("*"):
            if p.is_file() and p.suffix in {".slint", ".rs"} and not any(part in SKIP_DIRS for part in p.parts):
                out.append(p)
    return sorted(out)


def extract() -> dict[tuple[str | None, str], dict]:
    """(msgctxt, msgid) -> {plural, refs}."""
    found: dict[tuple[str | None, str], dict] = {}

    def add(ctx: str | None, msgid: str, plural: str | None, ref: str) -> None:
        if not msgid.strip():
            return
        entry = found.setdefault((ctx, msgid), {"plural": plural, "refs": []})
        if plural and not entry["plural"]:
            entry["plural"] = plural
        if ref not in entry["refs"]:
            entry["refs"].append(ref)

    for path in files():
        text = path.read_text(encoding="utf-8", errors="replace")
        rel = path.relative_to(ROOT).as_posix()
        for i, line in enumerate(text.splitlines(), 1):
            ref = f"{rel}:{i}"
            for rx, fields in PATTERNS:
                for m in rx.finditer(line):
                    groups = [unescape(g) for g in m.groups()]
                    values = dict(zip(fields, groups))
                    add(values.get("ctx"), values.get("id", ""), values.get("plural"), ref)
        if path.name == "settings.rs":
            for m in ROW.finditer(text):
                line = text[: m.start()].count("\n") + 1
                _, _, label, desc = (unescape(g) for g in m.groups())
                add(None, label, None, f"{rel}:{line}")
                if desc:
                    add(None, desc, None, f"{rel}:{line}")
            for m in GROUP.finditer(text):
                line = text[: m.start()].count("\n") + 1
                add(None, unescape(m.group(2)), None, f"{rel}:{line}")
            for m in KIND_BUTTON.finditer(text):
                line = text[: m.start()].count("\n") + 1
                add(None, unescape(m.group(1)), None, f"{rel}:{line}")
            # Choice option labels: ("serialized", "Label")
            for m in PAIR.finditer(text):
                line = text[: m.start()].count("\n") + 1
                add(None, unescape(m.group(2)), None, f"{rel}:{line}")
    return found


def po_escape(s: str) -> str:
    return s.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n")


def write_pot(found: dict[tuple[str | None, str], dict]) -> None:
    POT.parent.mkdir(parents=True, exist_ok=True)
    out = [
        'msgid ""',
        'msgstr ""',
        '"Project-Id-Version: OctoAgent 1.0\\n"',
        '"MIME-Version: 1.0\\n"',
        '"Content-Type: text/plain; charset=UTF-8\\n"',
        '"Content-Transfer-Encoding: 8bit\\n"',
        '"Plural-Forms: nplurals=2; plural=(n != 1);\\n"',
        "",
    ]
    for (ctx, msgid), info in sorted(found.items(), key=lambda kv: (kv[0][1].lower(), kv[0][0] or "")):
        out.append("#: " + " ".join(info["refs"][:6]))
        if ctx:
            out.append(f'msgctxt "{po_escape(ctx)}"')
        out.append(f'msgid "{po_escape(msgid)}"')
        if info["plural"]:
            out.append(f'msgid_plural "{po_escape(info["plural"])}"')
            out.append('msgstr[0] ""')
            out.append('msgstr[1] ""')
        else:
            out.append('msgstr ""')
        out.append("")
    POT.write_text("\n".join(out), encoding="utf-8", newline="\n")


def existing(locale: str) -> set[tuple[str | None, str]]:
    path = LOCALES / f"{locale}.po"
    if not path.exists():
        return set()
    keys: set[tuple[str | None, str]] = set()
    ctx: str | None = None
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line.startswith("msgctxt "):
            ctx = unescape(line[8:].strip().strip('"'))
        elif line.startswith("msgid "):
            msgid = unescape(line[6:].strip().strip('"'))
            keys.add((ctx, msgid))
            ctx = None
    return keys


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--check", default="zh-CN", help="locale to report missing entries for")
    args = ap.parse_args()

    found = extract()
    write_pot(found)
    have = existing(args.check)
    missing = [k for k in found if k not in have]
    print(f"{len(found)} msgids -> {POT.relative_to(ROOT)}")
    print(f"{args.check}: {len(found) - len(missing)} translated, {len(missing)} missing")
    for ctx, msgid in sorted(missing, key=lambda k: k[1].lower()):
        print(f"  MISSING {'[' + ctx + '] ' if ctx else ''}{msgid}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
