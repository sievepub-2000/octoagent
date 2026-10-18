"""Make a WeKnora source tree load the gojieba dictionaries from next to the program (2026-10-18).

    python tools/weknora/patch_jieba.py <WeKnora source tree>

`gojieba.NewJieba()` without paths uses a folder computed from where gojieba's source file was
when the program was built (the Go module cache of the build machine). The packaged
WeKnora-lite.exe therefore panicked at start on any other computer, or once that cache was
deleted ("Dictionary file does not exist: D:/cc-workspace/.../gojieba@v1.4.7/deps/cppjieba/dict
/jieba.dict.utf8"). Every such call is changed to take the five paths from
`<exe folder>\\dict\\jieba` (or `JIEBA_DICT_DIR`), and `setup.py install --jieba-dict` copies
gojieba's `deps/cppjieba/dict` there. Running it again changes nothing.
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

HELPER = "oa_jieba_paths.go"
CALL = re.compile(r"gojieba\.NewJieba\(\s*\)")


def helper(package: str) -> str:
    return f'''// Code added by OctoAgent (tools/weknora/patch_jieba.py): gojieba's dictionaries are read
// from next to the program, not from the build machine's module cache.

package {package}

import (
\t"os"
\t"path/filepath"
)

func oaJiebaPaths() []string {{
\tdir := os.Getenv("JIEBA_DICT_DIR")
\tif dir == "" {{
\t\tif exe, err := os.Executable(); err == nil {{
\t\t\tdir = filepath.Join(filepath.Dir(exe), "dict", "jieba")
\t\t}}
\t}}
\treturn []string{{
\t\tfilepath.Join(dir, "jieba.dict.utf8"),
\t\tfilepath.Join(dir, "hmm_model.utf8"),
\t\tfilepath.Join(dir, "user.dict.utf8"),
\t\tfilepath.Join(dir, "idf.utf8"),
\t\tfilepath.Join(dir, "stop_words.utf8"),
\t}}
}}
'''


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__)
        return 2
    root = Path(sys.argv[1])
    changed = 0
    for f in root.rglob("*.go"):
        if "vendor" in f.parts or f.name == HELPER:
            continue
        text = f.read_text(encoding="utf-8")
        if not CALL.search(text):
            continue
        m = re.search(r"(?m)^package\s+(\w+)", text)
        if not m:
            continue
        f.write_text(CALL.sub("gojieba.NewJieba(oaJiebaPaths()...)", text), encoding="utf-8", newline="\n")
        (f.parent / HELPER).write_text(helper(m.group(1)), encoding="utf-8", newline="\n")
        print("patched:", f.relative_to(root))
        changed += 1
    already = any(root.rglob(HELPER))
    if not changed and not already:
        print("no gojieba.NewJieba() call found", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
