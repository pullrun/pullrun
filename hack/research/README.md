# Research harnesses

Tools used for the Paper A experiments (fork safety in snapshot-cloned
microVMs). They are deliberately separate from `hack/bench.sh` so the release
gates do not depend on a KVM host or a guest kernel.

## `fork-divergence.sh`

Restores one memory snapshot into N forks and reports whether the values a
program treats as unique actually diverge.

Sampling happens **inside** each fork, not via `pullrun exec`: a resumed VM
resumes mid-execution and the runtime does not offer exec into VM workloads.
The parent workload runs a bounded loop appending
`GEN <n> crng=… uuid=… urand=…` to `/samples.txt` and syncing each line, then
idles; after forking, each fork continues from that exact point.

### Running it

Needs root (tap/bridge/NAT need `CAP_NET_ADMIN`), Linux + `/dev/kvm`,
Firecracker, and the static probe from `tools/guest-randcheck`.

```sh
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
PULLRUN_BIN=./pullrun PULLRUN_RUNTIME=./pullrun-runtime \
GUEST_PROBE=./guest-randcheck \
FIRECRACKER=/path/to/firecracker VM_KERNEL=/path/to/vmlinux \
SOCK=/tmp/fd.sock STORE=/tmp/fd/store VM_ROOT=/tmp/fd/vms OUTDIR=/tmp/fd/out \
  bash hack/research/fork-divergence.sh alpine:3.18 4
```

`VM_MEM_MIB` / `VM_SIZE_MB` keep each fork small when the host is tight on
disk; a 512 MiB guest needs ~800 MiB per fork.

### `fork-analyze.py`

Reads `OUTDIR/fork-*.txt` and reports duplicated `uuid` / `urand` values across
forks. Unit tests: `python3 hack/research/test_fork_analyze.py`, which covers
the expected failure signature (forks minting identical values) and the
empty-fork case.

## Known blocker: forks share one writable rootfs

`snapshot restore --fork` currently points every fork at the **parent's**
`drive_path`. Two consequences, both confirmed on the test host:

1. `copy_image_file(rootfs_path, drive_path)` copies the file onto itself, so a
   fork never gets a fresh image.
2. Firecracker records the block-device path **inside the snapshot state**.
   `SnapshotLoadParams` (upstream swagger) offers `network_overrides` but no
   drive override, so a fork cannot be pointed at a differently named rootfs.
   Passing one fails with
   `Error restoring MMIO devices: Block: Virtio backend error: Error
   manipulating the backing file: No such file or directory <parent>.ext4`.

So forks are isolated in memory and network, but **share a writable
filesystem**. That is a real fork-safety gap and must be fixed before any
density claim, or any claim that forks are independent. The likely fix is to
give each fork its own VM directory and launch Firecracker with that directory
as cwd so a relative drive path resolves per fork; that needs design, not a
one-line change.

Until then the harness reports `forks with samples: 0 / N` honestly rather than
inventing per-fork data.
