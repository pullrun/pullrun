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

### Guest CRNG seeding: measured (2026-12-02)

Measured in a live guest with `tools/guest-randcheck`, a non-blocking probe
(opens `/dev/random` with `O_NONBLOCK`, the portable equivalent of
`getrandom(GRND_NONBLOCK)`), so nothing can hang:

| Signal | Value | Reading |
|---|---|---|
| `kernel` | **4.14.174** | pre-5.4 guest kernel |
| `crng` | unseeded | `EAGAIN`, not a blocked read |
| `entropy_avail` | 0 | no entropy credited |
| `rdrand` | yes | guest CPU exposes a hardware RNG |
| `rdseed` | no | — |
| `clocksource` | kvm-clock | a usable cycle counter exists |
| `hwrng` | absent | no virtio-rng device/driver |
| `trust_cpu_arg` | present | `random.trust_cpu=on` was on the cmdline |

The guest kernel is **Linux 4.14.174**, and that is the whole explanation.
This kernel also lacks a virtio-rng driver, hence no `/dev/hwrng`.

The gate is the kernel version, not a config option and not the parser.
`random.trust_cpu` was introduced in the 4.19 cycle (verified against
upstream source: `drivers/char/random.c` has zero `trust_cpu` matches at
v4.14 and v4.18, five at v4.19). This guest is 4.14.174, so the boot
argument is not parsed at all — it is an unknown parameter, silently
discarded by the generic parser. The CPU-RNG crediting that would mark the
CRNG ready at boot arrived with the 5.4-era fast-init work
(`crng_init_try_arch_early` has zero matches in v4.14), so no 4.14 kernel can
self-seed from RDRAND however it is configured.

Facts verified against v4.14 `drivers/char/random.c`: `getrandom(2)` blocks in
`wait_for_random_bytes()` until the CRNG is ready (line 1908), which is exactly
what the probe observed; `/dev/urandom` does **not** block when unready — it
warns `uninitialized urandom read` and serves output (line 1775), so workloads
reading `/dev/urandom` proceed while `getrandom()` workloads stall; and
`RNDADDENTROPY` exists (line 1856), so host-seeded entropy through the guest
agent is valid on this kernel.

Two earlier wordings of this file were wrong in opposite directions, and both
were wrong the same way — each stated a kernel-internals mechanism without
pinning the kernel version: "accepted but ignored because it was not built in"
(impossible from 4.19 onward, and meaningless on 4.14 where the parameter does
not exist) and "every kernel parses the argument" (true only from 4.19 onward).
The `kernel=` probe line is what settled it. A mechanism claim about a kernel
is only checkable once the kernel version is on record — the same lesson as the
`/proc` bug from the same week.

Practical consequences:

- Shipping a 4.14 guest means **any** VM workload needing randomness can block:
  TLS, ssh, key generation. This is a kernel-version defect, not a feature flag.
- The fix is either a newer guest kernel (5.4+ with `CONFIG_HW_RANDOM_VIRTIO`
  and `CONFIG_RANDOM_TRUST_CPU`) or host-seeded entropy via the guest agent
  using `RNDADDENTROPY`, which works on 4.14.
- Paper A wording must say "4.14.174 guest kernel, predating CRNG fast-init",
  not "argument ignored".

### Earlier unproven hypothesis (superseded)

A guest `curl https://…` gets `200 Connection Established`, then stops
before sending a TLS ClientHello. `--max-time` cannot interrupt it and
`-k` behaves the same, so it is not certificate validation. A raw
`CONNECT` over `nc` gets the 200 correctly, and the host-side proxy
completes a full TLS request with injected headers, so the proxy is not
at fault.

Observed in the guest, and the limits of that evidence:

| Probe | Result | Caveat |
|---|---|---|
| `dd if=/dev/random bs=1 count=1` | needed SIGTERM | only proves it was unseeded *at that moment* |
| `dd if=/dev/urandom` | ok | urandom never blocks when unseeded, so this proves nothing |
| early boot log | `crng_init=0` | normal at boot; **not** evidence it never seeds |
| `/dev/hwrng` | absent | the kernel may ship the driver as an unloaded module |
| 60s wait, then retry | **inconclusive** — workload never ran | see below |

So "the CRNG never seeds" is **not established**. Since Linux 5.4 a
blocked reader makes the kernel try to credit entropy from timer jitter,
so a *permanent* block would imply something else (no usable cycle
counter, or no RDRAND/RDSEED in the guest CPU). The host is not a nested
VM (`systemd-detect-virt` reports `none`) and the host CPU advertises
`rdrand`, but the guest's view was not captured.

**A diagnostic probe must not be added here.** Two attempts to print an
unseeded-CRNG warning from guest `init` both hung boot: the first used
`timeout`, which Alpine-based images do not ship; the second backgrounded
the read, which still did not let the workload run. Both were reverted.
A safe check would be `getrandom(GRND_NONBLOCK)`, which returns `EAGAIN`
instead of blocking, and needs a binary rather than a shell fragment.

### Config claims that were wrong

`random.trust_cpu=on` **does** take effect without `CONFIG_RANDOM_TRUST_CPU`:
that option only sets the default value, and the `early_param` handler
runs regardless. An earlier note claiming it was inert because the config
option was missing was incorrect.

Kernel string counts were also reported against two different images:
`vmlinux-3.31.0` (local Apple/Asahi aarch64) contains `virtio_rng`/`hwrng`
strings, while `vmlinux-firecracker` (x86-64) contains none. Those are
different kernels and were compared loosely. Absence of strings does not
prove absence of the driver either, since it may be a module.

`tools/build-kernel-image/firecracker.config` is **untested**; it is a
starting point, not a validated config. Prefer Firecracker's published
guest configs under `resources/guest_configs`.

### Credential injection status

```None of the three are fixed yet. Until they are, do not describe guest
credential injection as working end to end.
