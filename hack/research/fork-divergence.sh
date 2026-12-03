#!/usr/bin/env bash
# fork-divergence.sh — Paper A, experiment 1.
#
# Restore ONE memory snapshot into N independent forks and measure whether the
# values a program treats as unique actually diverge. This is the measurement
# the AWS "Restoring Uniqueness in MicroVM Snapshots" paper motivated but never
# ran at fork scale.
#
# Sampling happens INSIDE each fork, not via `pullrun exec`: a resumed VM
# resumes mid-execution and the runtime does not offer exec into VM workloads.
# The parent workload therefore runs a loop that on every iteration appends a
# fresh sample to /samples.txt and flushes it; after forking, each fork keeps
# appending on its own per-fork rootfs copy, which is then read from the host
# with debugfs.
#
# Per sample: getrandom() blocked-ness, a fresh UUID, 16 bytes of /dev/urandom,
# and the loop counter (proves the fork resumed at a specific execution point).
#
# Prerequisites: Linux + /dev/kvm, Firecracker, runtime >= 259fe38, the static
# probe from tools/guest-randcheck, and e2fsprogs (debugfs).
set -euo pipefail

IMAGE="${1:-alpine:3.18}"
N="${2:-8}"
PULLRUN_BIN="${PULLRUN_BIN:-pullrun}"
PULLRUN_RUNTIME="${PULLRUN_RUNTIME:?set PULLRUN_RUNTIME}"
GUEST_PROBE="${GUEST_PROBE:?set GUEST_PROBE to the static guest-randcheck}"
SOCK="${SOCK:?set SOCK}"
STORE="${STORE:?set STORE}"
VM_ROOT="${VM_ROOT:?set VM_ROOT}"
OUTDIR="${OUTDIR:?set OUTDIR}"
DEBUGFS="${DEBUGFS:-debugfs}"

mkdir -p "$OUTDIR"

# e2fsprogs lives in /usr/sbin, which a stripped PATH loses; the runtime needs
# mkfs.ext4 to materialize the guest rootfs, and the harness needs debugfs.
export PATH="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:${PATH}"
for tool in mkfs.ext4 debugfs nft; do
  command -v "$tool" >/dev/null 2>&1 || echo "warn: $tool not on PATH" >&2
done
# VM networking (tap/bridge/NAT) needs CAP_NET_ADMIN.
if [[ ${EUID:-$(id -u)} -ne 0 ]]; then
  echo "error: run as root — VM setup needs CAP_NET_ADMIN (tap, bridge, NAT)" >&2
  exit 1
fi

cli() { "$PULLRUN_BIN" --direct=false --socket "$SOCK" "$@"; }

# The VM backend needs the Firecracker binary and the guest kernel. Pass them as
# explicit variables rather than a free-form flag string: a shell-quoted string
# does not survive every launcher (sudo/env/systemd-run) intact, and a silently
# dropped --vm-kernel surfaces much later as "backend=vm requires kernel_image".
FIRECRACKER="${FIRECRACKER:?set FIRECRACKER to the firecracker binary}"
VM_KERNEL="${VM_KERNEL:?set VM_KERNEL to the guest vmlinux}"
[[ -x "$FIRECRACKER" ]] || { echo "error: FIRECRACKER not executable: $FIRECRACKER" >&2; exit 1; }
[[ -f "$VM_KERNEL" ]] || { echo "error: VM_KERNEL not a file: $VM_KERNEL" >&2; exit 1; }

PULLRUN_GUEST_SEEDER="$GUEST_PROBE" PULLRUN_GUEST_PROBE="$GUEST_PROBE" \
  "$PULLRUN_RUNTIME" daemon --socket "$SOCK" \
  --store-root "$STORE" --vm-root "$VM_ROOT" \
  --vm-firecracker "$FIRECRACKER" --vm-kernel "$VM_KERNEL" \
  --vm-mem-mib "${VM_MEM_MIB:-256}" --vm-size-mb "${VM_SIZE_MB:-128}" \
  >"$OUTDIR/daemon.log" 2>&1 &
DAEMON_PID=$!
trap 'kill "$DAEMON_PID" 2>/dev/null || true' EXIT
for _ in $(seq 1 150); do [[ -S "$SOCK" ]] && break; sleep 0.1; done
[[ -S "$SOCK" ]] || { echo "runtime did not start" >&2; tail -5 "$OUTDIR/daemon.log"; exit 1; }

cli pull "$IMAGE" >/dev/null 2>&1 || true

# The workload samples before and after the snapshot point, so each fork's file
# shows which generations it inherited and which it minted itself.
# The parent writes a bounded number of samples, then idles so the VM stays up
# and can be snapshotted. The script is embedded as base64 rather than written
# as a shell string: nesting quotes through `--cmd` is error-prone, and a
# mangled script fails as an opaque RPC error.
# TCP ISN probe: needs AF_PACKET (root in the guest) and is expected to fail
# gracefully, so a missing capability never breaks the sampler.
ISN_PROBE=$(cat <<'ISN_EOF' | base64 -w0
import socket, struct, threading, time

# Capture the TCP initial sequence number the guest generates for its own SYN.
#
# The SYN must be emitted from this guest, so the probe connects to a loopback
# listener it starts itself. Connecting to the gateway instead does not work:
# the shared bridge is DOWN, ARP never resolves, and the kernel sends no SYN at
# all, which reads as "no ISN" rather than "unreachable peer".
def isn():
    srv = socket.socket()
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    try:
        srv.bind(("127.0.0.1", 0))
    except Exception:
        return "none"
    srv.listen(4)
    port = srv.getsockname()[1]

    def accept():
        try:
            srv.settimeout(2)
            c, _ = srv.accept()
            c.close()
        except Exception:
            pass

    threading.Thread(target=accept, daemon=True).start()
    try:
        raw = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(0x0800))
        raw.bind(("lo", 0))
        raw.settimeout(0.3)
    except Exception:
        return "none"
    conn = socket.socket()
    conn.setblocking(False)
    try:
        conn.connect(("127.0.0.1", port))
    except Exception:
        pass
    try:
        sport = conn.getsockname()[1]
    except Exception:
        return "none"
    end = time.time() + 1.2
    while time.time() < end:
        try:
            pkt, _ = raw.recvfrom(65535)
        except Exception:
            continue
        ip = pkt[14:]
        if len(ip) < 20 or ip[9] != 6:
            continue
        tcp = ip[((ip[0] & 0x0F) * 4):]
        if len(tcp) < 20 or struct.unpack("!H", tcp[0:2])[0] != sport:
            continue
        if tcp[13] & 0x02:
            return str(struct.unpack("!I", tcp[4:8])[0])
    return "none"

print(isn())
ISN_EOF
)

SAMPLER=$(cat <<'SAMPLER_EOF' | base64 -w0
i=0
: >/samples.txt
while [ $i -lt 40 ]; do
  i=$((i+1))
  BID=$(cat /proc/sys/kernel/random/boot_id 2>/dev/null || echo none)
  MID=$(cat /etc/machine-id 2>/dev/null || cat /var/lib/dbus/machine-id 2>/dev/null || echo none)
  MAC=$(cat /sys/class/net/eth0/address 2>/dev/null || echo none)
  # IPv4 from procfs when `ip` is absent. fib_trie lists local(/32 host) and
  # broadcast entries together, so take the first address that is not a
  # broadcast for 10.42.0.0/16 by skipping anything ending .255.
  IP=$(ip -4 -o addr show eth0 2>/dev/null | awk '{print $4}' | head -1)
  if [ -z "$IP" ]; then
    IP=$(awk '/^\|-- /{print $2}' /proc/net/fib_trie 2>/dev/null \
          | grep -E '^10\.42\.' | grep -v '\.255$' | head -1)
  fi
  [ -z "$IP" ] && IP=none
  CR=$(/guest-randcheck 2>/dev/null | grep '^crng=' | cut -d= -f2)
  ISN=$(python3 /tmp/isn.py 2>/dev/null || echo none)
  UR=$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
  # Userspace PRNG values come from a daemon that seeded ONCE before the
  # snapshot and emits its next draw each second (attack/prng_daemon.py). The
  # previous version re-seeded with a constant inside a fresh `python3 -c` at
  # sample time, which made every generation a deterministic function of the
  # generation index: a tautology that measured the probe, not inheritance.
  PG=$(grep -m1 "^PGEN $i " /prng.txt 2>/dev/null || true)
  PR=$(printf '%s' "$PG" | sed -n 's/.*mt=\([0-9a-f]*\).*/\1/p')
  OS=$(printf '%s' "$PG" | sed -n 's/.*drbg=\([0-9a-f]*\).*/\1/p')
  echo "GEN $i crng=${CR:-unknown} uuid=$(cat /proc/sys/kernel/random/uuid) urand=$UR boot_id=$BID machine_id=$MID mac=$MAC ip=$IP prng=$PR openssl=$OS isn=${ISN:-none}" >>/samples.txt
  sync
  sleep 1
done
echo "GEN done" >>/samples.txt
sync
while true; do sleep 3600; done
SAMPLER_EOF
)

# Persistent, pre-snapshot PRNG sampler. Started here so its seeded state is
# itself part of the snapshot.
PRNG_DAEMON=$(base64 -w0 < "$(dirname "$0")/attack/prng_daemon.py" 2>/dev/null || echo "")

# `pullrun run` streams the workload's I/O and does not return while the guest
# runs, so start it in the background; the guest keeps sampling on its own.
cli run "$IMAGE" --backend vm --net bridge --name fdiv-parent \
  --cmd /bin/sh --cmd -c \
  --cmd "echo $SAMPLER | base64 -d >/tmp/s.sh; echo $ISN_PROBE | base64 -d >/tmp/isn.py; echo $PRNG_DAEMON | base64 -d >/tmp/prng.py; python3 /tmp/prng.py & sh /tmp/s.sh" \
  >"$OUTDIR/parent.log" 2>&1 &
RUN_PID=$!
for _ in $(seq 1 120); do
  grep -q "^Started" "$OUTDIR/parent.log" 2>/dev/null && break
  sleep 0.5
done
sleep 10
kill "$RUN_PID" 2>/dev/null || true
wait "$RUN_PID" 2>/dev/null || true
sleep 1

SNAP_OUT=$(cli snapshot create fdiv-parent 2>&1)
printf '%s\n' "$SNAP_OUT" >"$OUTDIR/snapshot.log"
SNAP=$(printf '%s\n' "$SNAP_OUT" | grep -oE 'snap-[0-9a-f]+' | head -1)
[[ -n "${SNAP:-}" ]] || { echo "could not parse snapshot id" >&2; cat "$OUTDIR/snapshot.log"; exit 1; }
echo "snapshot: $SNAP"

# Fork N times; each keeps running the loop on its own rootfs copy.
: >"$OUTDIR/forks.tsv"
for i in $(seq 1 "$N"); do
  f="$OUTDIR/fork-$(printf %02d "$i").log"
  out=$(cli snapshot restore "$SNAP" --fork 2>&1) || true
  printf '%s\n' "$out" >"$f"
  id=$(printf '%s\n' "$out" | grep -oE 'as workload [A-Za-z0-9_-]+' | awk '{print $3}' | head -1)
  printf '%s\t%s\n' "$(printf %02d "$i")" "${id:-}" >>"$OUTDIR/forks.tsv"
done
echo "forks restored (see $OUTDIR/forks.tsv); letting them run"
sleep 10

# Read samples from each fork's own rootfs image, located by workload id.
while IFS=$'\t' read -r tag id; do
  [[ -n "${id:-}" ]] || continue
  dest="$OUTDIR/fork-$tag.txt"
  : >"$dest"
  img=""
  for cand in "$VM_ROOT/$id.rootfs.ext4" "$VM_ROOT/$id.ext4"; do
    [[ -f "$cand" ]] && img="$cand" && break
  done
  if [[ -z "$img" ]]; then
    img=$(ls "$VM_ROOT/$id"/*.ext4 2>/dev/null | head -1 || true)
  fi
  if [[ -n "$img" && -f "$img" ]]; then
    $DEBUGFS -R "cat /samples.txt" "$img" 2>/dev/null >>"$dest" || true
  fi
done <"$OUTDIR/forks.tsv"

python3 "${ANALYZER:-$(dirname "$0")/fork-analyze.py}" "$OUTDIR" "$N"
echo "results: $OUTDIR"
