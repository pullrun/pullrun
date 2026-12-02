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

### Cleanup (do this first and after every run)

Firecracker processes are named **`firecracker-v1.18.0-x86_64`**, not
`firecracker`, so `pkill -x firecracker` silently matches nothing. Each leaked
VM holds its guest memory, so a handful of them fill the disk and the next run
fails with `No space left on device` — which looks like a storage bug in
Pullrun and is not one. This cost 8 GB on the test host.

```sh
sudo pkill -f 'firecracker-v'          # the name actually used
# or, if PIDs were recorded:
for p in $(pgrep -f 'firecracker-v'); do sudo kill -9 "$p"; done
```

Verify with `pgrep -c -f 'firecracker-v'` (expect 0) and `df -h` before
concluding a run failed for a storage reason.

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

## First result (2026-12-02)

One memory snapshot of a 256 MiB Alpine guest, restored into 4 forks:

| Measure | Value |
|---|---|
| forks restored | 4 / 4 |
| restore latency | 178, 182, 186 ms (+1) |
| samples per fork | 30 (one lagging at 21) |
| distinct `uuid` values | 77 |
| `uuid` values duplicated across forks | **11, each exactly ×4** |
| distinct `/dev/urandom` 16-byte draws | 77 |
| `urandom` draws duplicated across forks | **11, each exactly ×4** |

The duplicate counts matching exactly (every duplicate appearing once per fork)
is the expected signature: the forks resume at the same execution point and mint
identical "unique" identifiers. That is Figure 1 for Paper A.

The rootfs images confirm isolation: the parent placeholder is 0 bytes and each
fork owns a separate 128 MiB image.

## Fixed on the way: forks shared one writable rootfs

`snapshot restore --fork` used to point every fork at the parent's `drive_path`.
Two problems compounded:

1. `copy_image_file(rootfs_path, drive_path)` copied the file onto itself, so no
   fork ever got a fresh image.
2. Firecracker records the block-device path **inside the snapshot state**.
   `SnapshotLoadParams` (upstream swagger) has `network_overrides` and
   `vsock_override` but **no drive override**, so a fork cannot simply be handed
   a differently named image — it fails with `Error restoring MMIO devices:
   Block: Virtio backend error: Error manipulating the backing file: No such
   file or directory <recorded>.ext4`.

The fix gives each fork its own image and makes the recorded path resolve to it
inside a **private mount namespace**:

- `RestorePaths` carries both `drive` (the fork's own image) and
  `recorded_drive` (the path baked into the snapshot).
- The VM layer spawns each fork under
  `unshare --mount --propagation private` with a generated launch script that
  does `mount --bind <fork image> <recorded path>` and then `exec`s Firecracker.
- Capture deletes the parent's image, so a zero-length placeholder is created at
  the recorded path to satisfy the bind target. No process reads it: inside each
  namespace it is replaced by that fork's own image, so the shared placeholder is
  inert.

A raw `mount(2)` in `pre_exec` returned `EINVAL` on this host; the `unshare`
shell form is what is verified to work, which is why the generated script exists.

Note this is isolation of the *writable image*, not yet of guest identity:
forks still share `boot_id`, MAC and IP, and inherit the parent's CRNG state.

## Guest kernel capabilities: bounded, not inferred

Earlier revisions of this file guessed at the guest kernel's capabilities. They
are now bounded by the identified version, so nothing here is speculation:

| Capability | Status on the 4.14.174 guest | Basis |
|---|---|---|
| `random.trust_cpu` | absent | introduced in 4.19; `drivers/char/random.c` has zero `trust_cpu` matches at v4.14 and v4.18 |
| CRNG fast-init crediting | absent | 5.4-era; `crng_init_try_arch_early` has zero matches in v4.14 |
| virtio-rng driver | absent | empirically confirmed: `hwrng=absent` in the guest even with the `entropy` device configured on the Firecracker side |
| VMGenID driver | absent | added in 5.18 (ACPI) / 6.10 (DeviceTree), so structurally impossible on 4.14 |

The kernel has no `IKCONFIG` (`IKCFG_ST` count 0), so `.config` cannot be read
out of the image; the version plus the two empirical checks above are the
evidence. This is why a per-fork reseed needs a guest agent rather than a
kernel mechanism: on this kernel nothing signals a resumed guest.
