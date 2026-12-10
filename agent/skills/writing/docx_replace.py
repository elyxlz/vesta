#!/usr/bin/env python3
"""Safe find-and-replace inside a .docx without breaking layout.

Usage:
  uv run --with python-docx python3 docx_replace.py IN.docx OUT.docx edits.json [--straight-to-curly]

edits.json is a list of [old, new] pairs. Each `old` must match exactly once in the
document's paragraphs (body and tables); matching ignores straight/curly quote and
apostrophe differences, so a search for "it's" also finds the curly-apostrophe form.

Guarantees, checked before saving:
  - only runs whose text actually changes are rewritten (assigning run.text on a run
    that holds an image deletes the image);
  - the number of images (<w:drawing>) is identical before and after;
  - every edit matched exactly once; misses and multi-matches are reported and the
    file is NOT written.
Exit 0 = written, 1 = refused (nothing written).
"""

import json
import re
import sys
from pathlib import Path

import docx

RSQUO = "\u2019"
QUOTES = str.maketrans({RSQUO: "'", "\u2018": "'", "\u201c": '"', "\u201d": '"'})


def norm(s: str) -> str:
    return s.translate(QUOTES)


def paragraphs(d):
    yield from d.paragraphs
    for t in d.tables:
        for row in t.rows:
            for cell in row.cells:
                yield from cell.paragraphs


def drawings(d) -> int:
    return len(d.element.body.xpath(".//w:drawing"))


def replace_in(p, old: str, new: str) -> bool:
    text = p.text
    i = norm(text).find(norm(old))
    if i < 0:
        return False
    j = i + len(old)
    pos, first = 0, True
    for r in p.runs:
        rt = r.text
        a, b = pos, pos + len(rt)
        pos = b
        if b <= i or a >= j:
            continue
        s, e = max(i, a) - a, min(j, b) - a
        nt = rt[:s] + (new if first else "") + rt[e:]
        first = False
        if nt != rt:
            r.text = nt
    return True


def straight_to_curly(d) -> int:
    n = 0
    for p in paragraphs(d):
        for r in p.runs:
            t = r.text
            if "'" not in t:
                continue
            nt = re.sub(r"(?<=\w)'(?=\w)", RSQUO, t)
            nt = re.sub(r"(?<=s)'(?=\s|[.,;:)])", RSQUO, nt)
            if nt != t:
                n += t.count("'") - nt.count("'")
                r.text = nt
    return n


def main(argv):
    if len(argv) < 4:
        print(__doc__)
        return 1
    src, dst, edits_path = argv[1], argv[2], argv[3]
    d = docx.Document(src)
    before = drawings(d)
    edits = json.loads(Path(edits_path).read_text())
    problems = []
    for old, new in edits:
        hits = [p for p in paragraphs(d) if norm(old) in norm(p.text)]
        if len(hits) != 1:
            problems.append(f"{len(hits)} matches: {old[:60]!r}")
            continue
        replace_in(hits[0], old, new)
    if "--straight-to-curly" in argv:
        print(f"apostrophes curled: {straight_to_curly(d)}")
    after = drawings(d)
    if after != before:
        problems.append(f"images changed {before} -> {after}")
    if problems:
        print("REFUSED, nothing written:\n  " + "\n  ".join(problems))
        return 1
    d.save(dst)
    print(f"ok: {len(edits)} edits, images {before} -> {after}, saved {dst}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
