# VM memory snapshots

Pullrun can capture a running Firecracker VM (guest memory + device
state + rootfs) and restore it into a fresh workload. This is the
foundation for suspend/resume actors: idle agents can be snapshotted,
their compute released, and resumed later from memory.

## Re-measured with real session state (2026-12-02)

The interpreter-state measurement below was superseded by one with genuine
live agent state: a 512 MiB `python:3.12-slim` guest holding 4,000 loaded
documents and a 20,000-entry session cache (verified in-guest: `LIVE_OK 4000
20000`).

| Measurement | VM A | VM B (independent, same image + workload) |
|---|---|---|
| Unique pages, first snapshot | **999** | **757 new** |
| Page payload at 64 KiB/page | 62.4 MiB | — |
| Capture | 232 ms | 246 ms |
| **Sharing** | — | **90.8%** of pages already present |

Store after both VMs: **1,756 pages**. Byte basis, stated once so the digits
reconcile: page payload is `pages x 64 KiB`, giving **62.4 MiB** for 999 pages
and **109.7 MiB** for 1,756. `du -sb` reports **62.5** and **109.8 MiB**, i.e.
65,572 B/page, because each page is a separate file and carries ~36 B of
filesystem overhead. Both are correct on their own basis; earlier revisions
mixed the two and produced an off-by-one-digit discrepancy. Cite the 64 KiB
payload figures for density, and `du` only for disk consumption.

The 90.8% is a **cross-VM** number: two VMs that never shared state, which is
the claim Paper B needs. It is lower than the 93.9% interpreter-state figure and
lower again than Alpine's 97.6% re-snapshot, which is the expected direction —
more distinct live data means less sharing. Report 90.8% with the workload
description attached.

Still not measured: N-way fan-out (N=100) and the cross-host case. Those need
the P2P path and the network-identity work respectively.

## Earlier: interpreter-state measurement (2026-12-02)

The earlier page-dedup figures used an Alpine tick loop. Re-measured on
`python:3.12-slim` with a workload that seeds 5,000 `os.urandom` values into a
JSON file and then idles, 512 MiB guest, Linux KVM x86_64:

| Measurement | Alpine tick loop | `python:3.12-slim` |
|---|---|---|
| Unique pages, first snapshot | 441 | **744** (46.5 MiB of page payload) |
| Capture time | 176–394 ms | 233–235 ms |
| Second snapshot, same VM | 194 new (97.6% shared) | n/a — capture leaves the VM not running |
| Second snapshot, **independent VM, same image** | — | **501 new → 93.9% of pages already present** |

The independent-VM figure is the more useful Paper B number: 93.9% sharing
between two VMs that never shared state, which is the cross-VM dedup claim and
is stronger evidence than re-snapshotting one VM. Total store after both VMs:
**1,245 pages**.

Byte basis, stated explicitly, because it is easy to mix two different
measures: page payload is `pages × 64 KiB`, so 744 pages = **46.5 MiB** and
1,245 pages = **77.8 MiB**, which is the arithmetic the Alpine row
(441 pages = 27.6 MiB) already uses. `du -sh` on the same store reports
50 MB and 83 MB, because each 64 KiB page is a separate file and the
filesystem rounds every one up to its block size — that is on-disk footprint,
not payload. Cite the payload figures (46.5 / 77.8 MiB) for density claims and
`du` only when the question is actual disk consumption.

Caveat for citation: the payload is 5,000 random hex strings (~360 KiB of
live data), so the sharing reflects shared runtime and interpreter state, not
large in-memory datasets. Re-measure with a workload that holds real session
state before publishing a density claim.

## Usage

```bash
# Start a VM workload (it must stay running).
pullrun run alpine:3.18 --backend vm --net bridge \
  --cmd /bin/sh --cmd -c --cmd 'while true; do date; sleep 1; done'

# MEMORY fidelity (default): guest RAM + disk; stops the source VM.
pullrun snapshot create <workload-id>
# ROOTFS fidelity: disk only; source keeps running, restore cold-boots.
pullrun snapshot create <workload-id> --fidelity rootfs

# Inspect / remove / GC.
pullrun snapshot ls
pullrun snapshot rm <snapshot-id>
pullrun snapshot gc --keep 1

# Resume once, or fork into an isolated network namespace.
pullrun snapshot restore <snapshot-id>
pullrun snapshot restore --fork <snapshot-id>
```

Snapshots live under `<store>/snapshots/<snapshot-id>/`:

| file | contents |
|---|---|
| `state` | Firecracker VM state (devices, vCPUs), AES-256-GCM; MEMORY only |
| `mem` | `PRPAGE1` index of 64 KiB page hashes; page blobs live once under `<store>/snapshot-pages/<sha256>` (AES-GCM) |
| `rootfs.ext4` | disk image at snapshot time, AES-256-GCM |
| `meta.json` | workload id, drive path, sizes, timestamp, parent, hashes, network intent |

Fidelity levels:

| fidelity | capture | source VM | restore |
|---|---|---|---|
| `memory` | RAM + disk + device state | stopped (single-resume) | snapshot load, resumes in-memory process |
| `rootfs` | disk only | keeps running | cold boot from the recorded kernel |
| `volumes` | not implemented yet | — | — |

## Verified behaviour

On the Linux KVM host (Firecracker 1.18.0, x86_64, 512 MiB guest):

- A guest running an in-memory counter was snapshotted at `tick 2`
  (memory file 256 MiB in the test; 512 MiB for a 512 MiB VM), the
  original VMM killed, and the snapshot restored into a new process.
  The restored guest continued at `tick 3`.
- Through the runtime, `snapshot create` produced encrypted `state`,
  a paged `mem` index, and `rootfs.ext4`; `snapshot restore` registered a
  new running workload. With page dedup, a 512 MiB guest memory snapshot
  stores 441 unique pages (27.6 MiB).
- With `--fidelity rootfs`, capture took **20 ms** (disk copy), the
  source VM stayed running, and `snapshot restore` cold-booted a new VM
  in **199 ms** whose guest restarted the counter from `tick 1`.

## Latency

`hack/snapshot-bench.sh` captures one snapshot, then restores it N times
and reports the executor-side wall times (`snapshot_ms` / `restore_ms`).

Linux KVM host, Firecracker 1.18.0, 512 MiB guest (release runtime;
page-dedup + encryption enabled):

| metric | measured |
|---|---|
| snapshot capture | 176–394 ms |
| normal restore | **153 ms** |
| fork restore (9 concurrent) | **142–483 ms** |
| page sharing, second snapshot | **97.6%** (8192 logical, 194 new) |
| stored memory, 512 MiB guest | **441 unique pages / 27.6 MiB** |

The page store collapses zero and duplicate 64 KiB pages; the same
snapshot can be forked repeatedly. Earlier figures (3.8 s capture,
63–119 ms restore) predate encryption and page dedup.

## Limitations

- **Firecracker / Linux only.** Apple Virtualization and containers are
  not supported by this API yet.
- **Network re-attach works for bridged and slirp restores.** The TAP is
  recreated before `load_snapshot`; inbound proxy rules are not
  re-registered yet.
- **Forked guests keep part of their identity.** Each fork gets its own
  isolated L2 bridge/TAP, and the guest now attaches a `virtio-rng` device
  that `init` mixes into `/dev/urandom` before running the workload. What is
  still inherited from the snapshot: **guest IP**, **MAC**, and any userspace
  PRNG state. The guest clock is rebased on restore when the snapshot carries
  a kvm-clock realtime clock (`clock_realtime`), and falls back to the
  snapshot's clock otherwise.
- **VMGenID is the upstream mechanism and is not wired up here.** Firecracker
  always updates the VMGenID generation counter on resume and Linux 5.18+
  reseeds the kernel CSPRNG from it, but that only covers the kernel pool:
  upstream states that unique identifiers, cached randomness and tokens are
  still replicated across clones. The `vmlinux-firecracker` guest has no
  `vmgenid` driver compiled in, so the reseed path we rely on today is the
  `virtio-rng` mix in `init`. Userspace notification via VMClock
  (`vm_generation_counter`) needs Linux 7.0-class kernels and is not used.
- **Diff snapshots exist but are developer preview.** `create_diff_snapshot`
  writes only pages dirtied since the last snapshot, using KVM dirty-page
  logging (`track_dirty_pages`). A diff is **not** directly resumable: it must
  be merged with its base using `firecracker-snapshot-editor merge` first.
  Full snapshots remain the default for restore paths.
- **Fork requires Firecracker ≥1.18** for snapshot `network_overrides`.
  Snapshot state also remains bound to the Firecracker format version.
- **Encrypted, but the key is local.** AES-256-GCM with
  `<store>/snapshots.key` (0600); a stolen disk includes the key.
  External KMS/HSM is not implemented.
- **Dedup is storage-level.** Pages are content-addressed and shared, but
  there is no capture-time delta or parent-diff snapshot API.
- **VOLUMES fidelity is not implemented.** `commit` remains
  filesystem-only.
- **ROOTFS restore is a cold boot.** It does not preserve processes or
  memory; guest startup scripts run again.
## Next

- Guest identity re-seeding on fork (IP/MAC/entropy/clock).
- Capture-time delta snapshots.
- VOLUMES fidelity and Apple VM snapshots.
- Actor templates built on golden snapshots.
