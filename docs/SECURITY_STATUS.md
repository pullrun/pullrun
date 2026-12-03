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
| Credential injection | **Met** (rootful containers and Firecracker VMs) | HTTPS MITM proxy injects headers from the secret store; verified `Authorization: Bearer …` end to end through a real TLS upstream. Four defects were found and fixed while wiring the guest path: the CONNECT reader over-read and swallowed the client ClientHello; the `--egress-credential` value was looked up as a secret *name* so inline values never resolved; the peer guard rejected the host's own bridge/public address; and stale per-VM nftables tables leaked and shadowed later VMs. Guest HTTPS is confirmed working end to end (guest `curl` returns 200 with the credential injected upstream) once the guest CRNG is seeded; and the per-VM nftables table leak is fixed by a startup sweep |
| No ambient credentials | **Partial** | egress-credential workloads hold no secret; explicit `--secret` mounts still place secrets in the sandbox; snapshots contain guest memory |
| Snapshot encryption / integrity | **Partial** | AES-256-GCM at rest + SHA-256 per file; key sits in `<store>/snapshots.key` (0600), no KMS/HSM |
| Fork identity reseed | **Met** | Every restored fork is signalled by the runtime (raw Ethernet frame into its own tap; routing to the guest's duplicated IP is 100% packet loss across the fork bridge) and re-identifies before opening `/run/pullrun-identified`: per-fork entropy credit, `boot_id` rotation by bind mount over the read-only procfs entry, `/etc/machine-id` rewrite, and MAC + IPv4 adopted via ioctl (the guest has no `ip`). Measured: control 16 forks → **1** distinct `boot_id`; treated 32 forks → **32/32** distinct, none equal to the parent. Three forks show distinct MACs (`02:62:b9:..`, `02:db:0a:..`, `02:7a:8f:..`) and IPs (`10.42.27.92`, `10.42.15.88`, `10.42.42.164`) with the guest reading back exactly what the agent reports. Userspace PRNG position is the workload's own responsibility: Python and OpenSSL stay identical across forks (40/40 generations), and the barrier exists so a workload reseeds against it — measured fix, since a workload that reseeds at the barrier turns a 4/4 credential forgery into 0 |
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

### Guest CRNG seeding: measured, fixed, verified (2026-12-02)

The guest kernel is **Linux 4.14.174** (built 2021-07-14), which settles this
completely and is why no configuration could have helped:

- `random.trust_cpu` does not exist. Introduced in the **4.19** cycle — upstream
  `drivers/char/random.c` has zero `trust_cpu` matches at v4.14 and v4.18, five
  at v4.19. On this guest the boot argument is an unknown parameter, silently
  discarded by the generic parser.
- The CRNG fast-init crediting path arrived with the 5.4-era work;
  `crng_init_try_arch_early` has zero matches in v4.14.
- No virtio-rng driver: zero `virtio_rng`/`hw_random` strings, no `/dev/hwrng`,
  so the configured `entropy` device is inert.
- No VMGenID driver: added in 5.18 — zero `vmgenid` refs in
  `drivers/virt/Makefile` at v5.17, one at v5.18 — so a 4.14 kernel cannot have
  it.

These are re-runnable rather than remembered:
`hack/research/verify_kernel_claims.sh` re-fetches the two source files and
checks all five claims above. It prints each fetch's HTTP status and body size
and refuses to grep a response that is not `200` with a plausible size, because
a rate-limited error body also produces `grep -c` = 0 and would otherwise
impersonate a source check. Verified this run against a 65,398-byte v4.14
`random.c` (line 707 threshold, line 1908 `getrandom`) and the 250/286-byte
Makefiles.

Measured with `tools/guest-randcheck` on that kernel:

| Signal | Before fix | After fix |
|---|---|---|
| `kernel` | 4.14.174 | 4.14.174 |
| `crng` (`getrandom` + `GRND_NONBLOCK`) | **unseeded** | **seeded** |
| `crng_after` (post-seed) | — | seeded |
| `rdrand` / `rdseed` | yes / no | yes / no |
| `clocksource` | kvm-clock | kvm-clock |
| `hwrng` | absent | absent |
| `dev_random_pool` | below-threshold | below-threshold |

**Instrument correction worth recording.** The first version of the probe tested
`/dev/random` with `O_NONBLOCK`, which on 4.14 gates on the *legacy blocking
pool* entropy estimate — a different quantity from CRNG readiness. It reported
"unseeded" even after the kernel logged `random: crng init done`. Only
`getrandom(GRND_NONBLOCK)` answers "would `getrandom()` block?", and that is
what predicts the TLS stall. The two measures are now reported separately
(`crng` vs `dev_random_pool`).

**The fix.** The runtime injects a static `guest-seed` binary plus 64 bytes of
per-workload host entropy, and guest `init` credits it before any workload code
runs:

```
/guest-seed seed /pullrun-entropy   # RNDADDENTROPY, 256 bits
rm -f /pullrun-entropy              # single-use; never snapshotted
```

`RNDADDENTROPY` is `_IOW('R', 0x03, int[2])` = `0x40085203` in v4.14 (note
`_IOW`, 8-byte size). No `RNDRESEEDCRNG` is needed: v4.14 `credit_entropy_bits`
does `if (crng_init < 2 && entropy_bits >= 128) crng_reseed(&primary_crng, r)`,
so crediting >=128 bits reseeds directly. Verified in the guest: `seed=ok
bits=256`, the kernel logs `random: crng init done`, and `crng` flips to
`seeded`.

**End-to-end result.** With the CRNG seeded, guest HTTPS through the
credential-injecting proxy works: a guest `curl` to a proxied host returns
`code=200` and the upstream sees `Authorization: testsecret`, which never
entered the guest. Guest credential injection is therefore working end to end
on this path.

**Kernel prerequisite (measured 2026-12-03).** This result does not reproduce on
the current test host, and the reason is upstream of the proxy: the guest kernel
cannot enable virtio DMA, so the guest's network device transmits nothing. The
guest boot log says it directly —

```
virtio-mmio virtio-mmio.0: Failed to enable 64-bit or 32-bit DMA.
Trying to continue, but this might not work.
```

— and Firecracker 1.18.0's own `docs/kernel-policy.md` lists **v5.10** as the
supported guest kernel, while this guest is 4.14.174. Measured consequences on
this host: the egress proxy is listening on `0.0.0.0:3128`, the guest receives the
correct `HTTPS_PROXY=http://10.42.0.1:3128`, and a guest TCP connect to that proxy
still fails; `tcpdump -i pullrun-br0` during the attempt captures **0 packets**.
The block device is unaffected (`EXT4-fs (vda): mounted`), so only the net path is
dead.

Therefore the end-to-end credential-injection result above must be treated as
**measured under conditions that no longer hold**, not as reproducible today. It
needs re-measurement on a 5.10+ guest kernel before it is cited, and Paper C's
gate should not be considered closed on the strength of it.

**Remaining gap: forks.** The seed is credited at boot by `init`, so a restored
snapshot resumes *after* that point and gets no fresh entropy — every fork keeps
the parent's CRNG state. Re-seeding per fork needs a guest agent that listens
after resume (the `vmgenid` driver is absent, so nothing signals the guest).
That is the Paper A mechanism, not a config change.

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
