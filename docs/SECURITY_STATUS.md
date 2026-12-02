# Security status

This page tracks what Pullrun actually implements, in the same spirit as
Agent Substrate's security overview. "Met" means verified in this
repository; "In Progress" means code exists but the end-to-end property
is not proven; "Future" means not implemented.

| Principle | Status | Evidence / gap |
|---|---|---|
| Confined OCI extraction | **Met** | fd-relative `RootDir`, absolute/`..` rejection, symlink re-rooting; regression tests |
| VM isolation (Firecracker) | **Met** | one kernel per VM; boot, command execution, exit codes verified on KVM |
| VM isolation (Apple Virtualization) | **Met** | per-workload APFS clone, separate VM; macOS verified |
| Container isolation | **Trusted tier only** | namespaces on the host kernel; do not run untrusted code in containers |
| Daemon transport | **UDS default; TCP opt-in** | `--socket host:port` serves plaintext TCP without peer-credential checks (SDK workaround); UDS remains recommended |
| Safe VM default | **Met** | `run --backend vm` starts isolated; `--net slirp`/`--trusted` opt in |
| Daemon panic surface | **Partial** | non-test `unwrap()` denied in store/runtime; refcount lock recovers poison; no full audit |
| Fuzzing | **Met (parser)** | `runtime/pullrun-oci/fuzz` RelPath target, **weekly** (Mondays 03:17 UTC, 120 s per run) not nightly; 23,728,225 runs in 121 s on Linux CI, no crash. One target only — not a whole-runtime fuzz campaign |
| Sandbox groups | **In Progress** | one VM, per-sandbox mount/net/UTS/IPC + tmpfs overlay; shared guest kernel |
| Immutable image bases | **Met** | one flattened base per digest; CoW clones; no hardlinks; GC |
| VM memory snapshot | **Met** (Linux) | state + memory + rootfs; restore verified (`tick 2 → 3`) |
| Snapshot fidelity | **Partial** | `MEMORY` and `ROOTFS` implemented; `VOLUMES` returns unsupported |
| Snapshot latency | **Met target** | capture 176–394 ms; normal restore 153 ms; fork restore 142–483 ms (512 MiB guest, current page-dedup runtime) |
| Actor templates / suspend/resume | **Met** (single-node) | golden memory snapshot; resume 99–110 ms; suspend writes a new snapshot |
| Request parking | **Partial** | per-actor mutex serializes resume/suspend; no HTTP ingress queue |
| Fail-closed egress | **Met** (opt-in, rootful containers + bridge VMs) | Requires `--egress-deny`; default networking is allow-all. Container nftables and per-VM bridge forward/input chains; denied flows are rate-limited into the kernel log. Rootless enforcement is blocked (`nsenter` EPERM); slirp prefers rejection |
| Credential injection | **Met host-side**; VM guest path fixed but not yet re-confirmed e2e | HTTPS MITM proxy injects headers from the secret store; verified `Authorization: Bearer …` end to end through a real TLS upstream. Four defects were found and fixed while wiring the guest path: the CONNECT reader over-read and swallowed the client ClientHello; the `--egress-credential` value was looked up as a secret *name* so inline values never resolved; the peer guard rejected the host's own bridge/public address; and stale per-VM nftables tables leaked and shadowed later VMs. Guest HTTPS still needs one clean-host confirmation, and the nft table leak needs its own fix |
| No ambient credentials | **Partial** | egress-credential workloads hold no secret; explicit `--secret` mounts still place secrets in the sandbox; snapshots contain guest memory |
| Snapshot encryption / integrity | **Partial** | AES-256-GCM at rest + SHA-256 per file; key sits in `<store>/snapshots.key` (0600), no KMS/HSM |
| Fork identity reseed | **Partial** | forks get a fresh tap/bridge and a virtio-rng device, and the guest init mixes device entropy into `/dev/urandom`; guest IP/MAC still come from the snapshot, and no VMGenID/VMClock userspace notification is wired yet |
| Workload identity | **Future** | no SPIFFE/JWT issuance |
| Egress audit events | **Partial** | Firecracker/rootful denials emit rate-limited kernel log lines (`pullrun-audit <id>`, SRC/DST/DPT); no structured event stream |
| Snapshot GC / size accounting | **Partial** | manual `snapshot rm`; no automatic retention |
| Incremental capture | **Partial** | diff snapshots exposed in the library (`create_diff_snapshot`) with `track_dirty_pages` enabled; upstream marks diff snapshots developer preview and they must be merged with a base before resume |
| Multi-tenancy | **Single-node only** | no cluster scheduler, quotas, or tenant isolation |
| Metrics | **Met (basic)** | Prometheus endpoint now includes snapshot/actor latency counters |

## Audit

Proposed third-party audit scope: [`docs/AUDIT_SCOPE.md`](AUDIT_SCOPE.md).
Open, scoped tasks: [`docs/GOOD_FIRST_ISSUES.md`](GOOD_FIRST_ISSUES.md).

## North-star metrics

`pullrun-runtime --metrics-addr` exposes:

| Metric | Type | Meaning |
|---|---|---|
| `pullrun_snapshot_capture_duration_seconds` | histogram | snapshot capture wall time |
| `pullrun_snapshot_restore_duration_seconds` | histogram | restore request → running workload |
| `pullrun_snapshots_created_total` | counter (`fidelity`) | snapshots captured |
| `pullrun_snapshots_restored_total` | counter | snapshot restores |
| `pullrun_actor_resume_duration_seconds` | histogram | actor resume latency |
| `pullrun_actors_resumed_total` | counter (`resumed`) | resume calls |
| `pullrun_actors_suspended_total` | counter | actor suspends |

Current measured targets:

| Metric | Target | Current |
|---|---|---|
| actor resume p95 | < 500 ms | 99–110 ms (single-node test) |
| snapshot restore | < 500 ms | 153 ms normal; 142–483 ms fork |
| snapshot capture | no target | 176–394 ms for 512 MiB |
| egress enforcement | opt-in `--egress-deny` | mechanism verified; rootless blocked |

## Claims we do **not** make

- "No escape": VMs are strongly isolated, but there is no formal
  guarantee; Firecracker snapshot files and host kernel bugs remain
  part of the attack surface.
- "Zero ambient credentials": secrets mounts and snapshots still carry
  credentials.
- "Millions of agents": single-node tested at tens of actors; no fleet
  scale evidence.
- "Network-isolated by default": the default remains allow-all unless
  `--egress-deny` is set.

## Guest HTTPS: what is proven (2026-12-02)

Verified on the Linux KVM host with the fixes below applied:

- guest boots, runs commands, advances its clock, writes files
- guest reaches the proxy at `10.42.0.1:3128` over TCP
- guest plain-HTTP through the proxy returns 405 (correct: CONNECT only)
- a raw `CONNECT httpbin.org:443` issued from the guest returns
  `HTTP/1.1 200 Connection Established`
- host-side, the same proxy completes a full TLS request through a real
  upstream and injects `Authorization: testsecret`
- guest `/dev/urandom` and `getrandom` do not block

### Root cause: the guest CRNG never seeds

A guest `curl https://…` receives `200 Connection Established`, then stops
before sending a TLS ClientHello. `--max-time` does not fire; only
SIGKILL ends it. `-k` behaves identically, so it is not certificate
validation, and a raw `CONNECT` over `nc` works.

The guest is blocking in `getrandom()`. Verified in the guest:

| Probe | Result |
|---|---|
| `timeout 4 dd if=/dev/random bs=1 count=1` | killed by SIGTERM (143) — blocked |
| `timeout 4 head -c 4 /dev/random` | killed by SIGTERM (143) — blocked |
| `dd if=/dev/urandom` | succeeds (urandom never blocks when unseeded) |
| guest boot log | `crng_init=0`, never reaches 1 |
| `/dev/hwrng` | absent |

`getrandom()` blocks until the CRNG is initialized, and that wait is not
interruptible by the workload's own timers. TLS setup is the first thing
that needs it, which is why the tunnel opens and then nothing happens.

The shipped guest kernel (`~/.pullrun/kernels/vmlinux-firecracker`) has
**no** `CONFIG_HW_RANDOM_VIRTIO` and **no** `CONFIG_RANDOM_TRUST_CPU`, so
neither the configured `entropy` device nor `random.trust_cpu=on` can
seed it. This is a kernel-configuration bug, not a proxy bug, and it
affects **every** VM workload that needs randomness (TLS, ssh, key
generation) — not just credential injection.

Required guest kernel options:

```
CONFIG_HW_RANDOM=y
CONFIG_HW_RANDOM_VIRTIO=y   # makes the `entropy` device produce /dev/hwrng
CONFIG_RANDOM_TRUST_CPU=y   # lets random.trust_cpu=on seed from RDRAND
```

`random.trust_cpu=on` is now passed on the guest command line. It is
inert on the current kernel and becomes effective once the kernel is
rebuilt with the options above.

## Guest HTTPS: fixed defects (2026-12-02)

- CONNECT reader over-read and swallowed the client's ClientHello
- `--egress-credential` value was resolved as a secret *name*, so inline
  values never worked
- the peer guard rejected the host's own bridge/public address
- `mkfs.ext4 --version` probe (no such long option in e2fsprogs; `-d`
  needs only >= 1.43, not 1.47) produced a false warning on every host
- the peer guard hit `/proc` on every accept; now cached

## Guest HTTPS: open findings (2026-12-02)

Four defects were found and fixed while wiring credential injection into
Firecracker guests (CONNECT over-read, inline credential resolution, peer
guard, stale nftables tables). One VM-guest confirmation is still
outstanding on the test host, and three further suspects were observed:

1. **`mkfs.ext4 -d` unsupported.** The host has e2fsprogs < 1.47, so the
   runtime logs `mkfs.ext4 version may not support -d flag` and falls back.
   When the fallback does not populate `/init`, the guest boots and then
   hangs with no console output at all — indistinguishable from a network
   stall unless the log is read.
2. **Per-VM nftables tables leak.** 36 `inet pullrun_vm_*` tables had
   accumulated from earlier runs. A stale table carrying a catch-all
   `drop` for an IP that a later VM reuses silently drops that guest's
   traffic. Tables need removal on workload stop.
3. **Host firewall interaction.** With `INPUT policy DROP` (UFW), the
   runtime's own `inet` table cannot admit proxy traffic on its own; a
   host-level accept for the bridge subnet to port 3128 is required.
   This should be installed by the runtime, not left to the operator.

None of the three are fixed yet. Until they are, do not describe guest
credential injection as working end to end.
