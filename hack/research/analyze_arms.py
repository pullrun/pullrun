import glob, os, re, sys
PARENT = sys.argv[1]
BASE = sys.argv[2] if len(sys.argv) > 2 else "/mnt/pullrun-test"
print(f"parent boot_id: {PARENT}\n")
print(f"{'arm':8s} {'forks':>6s} {'distinct boot_id':>17s} {'inheriting':>11s} {'distinct MAC':>13s} {'reseeds>0':>10s}")
for arm in ("control", "sham", "treated"):
    # Accept both layouts: host run dir (a32-<arm>/dumps) and repo (arms32/<arm>).
    for cand in (f"{BASE}/a32-{arm}/dumps", f"{BASE}/arms32/{arm}"):
        if os.path.isdir(cand):
            d = cand
            break
    files = sorted(glob.glob(os.path.join(d, "fork-*.txt")))
    bids, macs, res, got = set(), set(), 0, 0
    inherit = 0
    for f in files:
        t = open(f, errors="replace").read()
        b = re.search(r"boot_id=([0-9a-f-]+)", t)
        m = re.search(r"mac=([0-9a-f:]+)", t)
        r = re.search(r"reseeds=(\d+)", t)
        if not b: continue
        got += 1
        bids.add(b.group(1))
        if b.group(1) == PARENT: inherit += 1
        if m: macs.add(m.group(1))
        if r and int(r.group(1)) > 0: res += 1
    print(f"{arm:8s} {got:6d} {len(bids):17d} {inherit:11d} {len(macs):13d} {res:10d}")
