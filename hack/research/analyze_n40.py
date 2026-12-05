"""Analyze the N=40 sequential campaign: per-generation agreement + global distinct."""
import collections, glob, os, re, sys

D = sys.argv[1] if len(sys.argv) > 1 else "/mnt/pullrun-test/seq/dumps"
files = sorted(glob.glob(os.path.join(D, "fork-*.txt")))
print(f"dumps: {len(files)}")

GEN = re.compile(r"^GEN (\d+) ")
FIELDS = {
    "mt": re.compile(r"mt=([0-9a-f]+)"),
    "drbg": re.compile(r"drbg=([0-9a-f]+)"),
    "boot_id": re.compile(r"boot_id=([0-9a-f-]+)"),
    "uuid": re.compile(r"uuid=([0-9a-f-]+)"),
    "isn": re.compile(r"isn=(\S+)"),
}

glob_count = {k: collections.Counter() for k in FIELDS}
per_gen = {k: collections.defaultdict(list) for k in FIELDS}

for f in files:
    for line in open(f, errors="replace"):
        m = GEN.match(line)
        if not m:
            continue
        g = int(m.group(1))
        for k, pat in FIELDS.items():
            v = pat.search(line)
            if not v:
                continue
            val = v.group(1)
            if val in ("none", "unknown"):
                continue
            glob_count[k][val] += 1
            per_gen[k][g].append(val)

print(f"\n{'quantity':10s} {'global distinct':>15s} {'gens comparable':>16s} {'gens identical':>15s}")
for k in ("boot_id", "mt", "drbg", "uuid", "isn"):
    gd = len(glob_count[k])
    comparable = [g for g, v in per_gen[k].items() if len(v) > 1]
    identical = [g for g in comparable if len(set(per_gen[k][g])) == 1]
    print(f"{k:10s} {gd:15d} {len(comparable):16d} {len(identical):15d}")

print("\nper-generation identity fraction:")
for k in ("boot_id", "mt", "drbg", "uuid", "isn"):
    comparable = [g for g, v in per_gen[k].items() if len(v) > 1]
    identical = [g for g in comparable if len(set(per_gen[k][g])) == 1]
    if comparable:
        print(f"  {k:8s} {len(identical)}/{len(comparable)} = {100*len(identical)/len(comparable):.0f}%")
