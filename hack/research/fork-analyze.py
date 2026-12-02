#!/usr/bin/env python3
"""Analyze fork-divergence output: do post-restore samples repeat across forks?

Any value that appears in more than one fork is the failure signature Paper A
looks for: a program treating it as unique would be wrong.
"""
from __future__ import annotations

import collections
import glob
import os
import re
import sys

UUID_RE = re.compile(r"uuid=([0-9a-fA-F-]{36})")
URAND_RE = re.compile(r"urand=([0-9a-fA-F]{32})")


def analyze(outdir: str, requested: int) -> dict:
    """Return per-key counters plus how many forks produced samples."""
    per: dict[str, collections.Counter] = {
        "uuid": collections.Counter(),
        "urand": collections.Counter(),
    }
    with_data = 0
    for path in sorted(glob.glob(os.path.join(outdir, "fork-*.txt"))):
        text = open(path, encoding="utf-8", errors="replace").read()
        if not text.strip():
            continue
        with_data += 1
        for value in UUID_RE.findall(text):
            per["uuid"][value] += 1
        for value in URAND_RE.findall(text):
            per["urand"][value] += 1
    return {"per": per, "with_data": with_data, "requested": requested}


def report(result: dict) -> int:
    """Print the report. Returns the number of duplicated values found."""
    per = result["per"]
    print(f"forks with samples: {result['with_data']} / {result['requested']}")
    duplicates = 0
    for key in ("uuid", "urand"):
        counter = per[key]
        if not counter:
            print(f"  {key}: no samples")
            continue
        dups = {v: n for v, n in counter.items() if n > 1}
        duplicates += len(dups)
        print(f"  {key}: {len(counter)} distinct, {len(dups)} duplicated across forks")
        for value, count in list(dups.items())[:3]:
            print(f"    DUPLICATE x{count}: {value}")
    return duplicates


def main(argv: list[str]) -> int:
    if len(argv) < 3:
        print("usage: fork-analyze.py <outdir> <requested-forks>", file=sys.stderr)
        return 2
    report(analyze(argv[1], int(argv[2])))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
