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
# Identity quantities are either fixed for the guest's life (boot_id,
# machine_id) or fixed per network interface (mac, ip). Anything that repeats
# across forks here is inherited state a program would treat as unique.
FIELD_RES = {
    "boot_id": re.compile(r"boot_id=(\S+)"),
    "machine_id": re.compile(r"machine_id=(\S+)"),
    "mac": re.compile(r"mac=(\S+)"),
    "ip": re.compile(r"ip=(\S+)"),
    "prng": re.compile(r"prng=(\S+)"),
    "isn": re.compile(r"isn=(\S+)"),
    "openssl": re.compile(r"openssl=(\S+)"),
}

# Keys where a duplicate across forks is the expected failure signature.
KEYS = ("uuid", "urand", "isn", "boot_id", "machine_id", "mac", "ip", "prng", "openssl")


def analyze(outdir: str, requested: int) -> dict:
    """Return per-key counters plus how many forks produced samples."""
    per: dict[str, collections.Counter] = {k: collections.Counter() for k in KEYS}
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
        for key, pattern in FIELD_RES.items():
            for value in pattern.findall(text):
                per[key][value] += 1
    return {"per": per, "with_data": with_data, "requested": requested}


def report(result: dict) -> int:
    """Print the report. Returns the number of duplicated values found."""
    per = result["per"]
    print(f"forks with samples: {result['with_data']} / {result['requested']}")
    duplicates = 0
    for key in KEYS:
        counter = per[key]
        if not counter:
            print(f"  {key:11s} no samples")
            continue
        dups = {v: n for v, n in counter.items() if n > 1}
        duplicates += len(dups)
        if key in ("boot_id", "machine_id", "mac", "ip"):
            # These are constant for a guest, so distinct==1 means inherited.
            verdict = (
                f"SHARED across forks ({next(iter(counter))})"
                if len(counter) == 1
                else f"{len(counter)} distinct -> re-identified"
            )
            print(f"  {key:11s} {verdict}")
            continue
        print(f"  {key:11s} {len(counter)} distinct, {len(dups)} duplicated across forks")
        for value, count in list(dups.items())[:3]:
            print(f"    DUPLICATE x{count}: {value[:40]}")
    return duplicates


GEN_RE = re.compile(r"^GEN (\d+) ")


def analyze_by_generation(outdir: str) -> dict:
    """Compare sampled values at the SAME generation index across forks.

    This is the correct comparison for userspace PRNG state. A global distinct
    count conflates two different things: a fork that reached generation 5 and
    one that reached generation 12 will report different PRNG values purely
    because they are at different stream positions, which says nothing about
    whether the state was inherited. Indexing by generation removes that, so
    "same value at the same index in every fork" is the inherited-state signal.
    """
    per_gen: dict[str, dict[int, collections.Counter]] = {
        "prng": collections.defaultdict(collections.Counter),
        "openssl": collections.defaultdict(collections.Counter),
        "isn": collections.defaultdict(collections.Counter),
        "uuid": collections.defaultdict(collections.Counter),
    }
    for path in sorted(glob.glob(os.path.join(outdir, "fork-*.txt"))):
        for line in open(path, encoding="utf-8", errors="replace"):
            m = GEN_RE.match(line)
            if not m:
                continue
            gen = int(m.group(1))
            for key, pattern in (("prng", re.compile(r"prng=(\S+)")),
                                 ("openssl", re.compile(r"openssl=(\S+)")),
                                 ("isn", re.compile(r"isn=(\S+)")),
                                 ("uuid", re.compile(r"uuid=(\S+)"))):
                found = pattern.search(line)
                if found:
                    per_gen[key][gen][found.group(1)] += 1
    return per_gen


def report_by_generation(per_gen: dict) -> None:
    for key in ("prng", "openssl", "isn", "uuid"):
        gens = per_gen.get(key) or {}
        shared = sum(1 for c in gens.values() if len(c) == 1 and sum(c.values()) > 1)
        total = sum(1 for c in gens.values() if sum(c.values()) > 1)
        if total == 0:
            print(f"  by-generation {key}: no comparable generations")
            continue
        print(
            f"  by-generation {key}: {shared}/{total} generations identical "
            f"across forks (inherited state)"
        )


def main(argv: list[str]) -> int:
    if len(argv) < 3:
        print("usage: fork-analyze.py <outdir> <requested-forks>", file=sys.stderr)
        return 2
    result = analyze(argv[1], int(argv[2]))
    report(result)
    report_by_generation(analyze_by_generation(argv[1]))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
