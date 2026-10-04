"""Append translations to the built-in language files (zh-CN, ja-JP, ko-KR).

    python tools/i18n_add.py entries.json

`entries.json` is a list of {"en": msgid, "zh": …, "ja": …, "ko": …}. Entries whose msgid is
already in a file are left as they are there; new ones are appended at the end. The files stay
UTF-8 with LF line ends.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

LOCALES = Path(__file__).resolve().parent.parent / "crates" / "oa-i18n" / "locales"


def quote(s: str) -> str:
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n") + '"'


def main() -> int:
    entries = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
    for locale, key in (("zh-CN", "zh"), ("ja-JP", "ja"), ("ko-KR", "ko")):
        path = LOCALES / f"{locale}.po"
        text = path.read_text(encoding="utf-8")
        added = 0
        for e in entries:
            msgid = f"msgid {quote(e['en'])}\n"
            if msgid in text:
                continue
            text = text.rstrip("\n") + f"\n\n{msgid}msgstr {quote(e[key])}\n"
            added += 1
        path.write_text(text, encoding="utf-8", newline="\n")
        print(f"{locale}: {added} added")
    return 0


if __name__ == "__main__":
    sys.exit(main())
