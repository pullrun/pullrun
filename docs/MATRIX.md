# Backend × feature matrix

One table for what each execution backend actually supports today. If a
cell says "no", it is not implemented — it is not "in progress" unless a
status column says so.

Status legend: **yes** = implemented and exercised by a test or manual
run recorded in this repo · **opt-in** = implemented but off by default ·
**partial** = some subcases work · **no** = not implemented.

## Execution and isolation

| Capability | Container (runc) | Firecracker VM | Apple VZ | Sandbox group |
|---|---|---|---|---|
| Runs any OCI image | yes | yes | yes | yes |
| Separate kernel | no — shared host kernel | yes | yes | no — shared guest kernel |
| Untrusted-workload tier | no — **trusted tier only** | yes | yes | no |
| macOS host | n/a | no | yes | yes |
| Linux host | yes | yes | no | no |
| Windows host | WSL2 containers | WSL2 + KVM | no | no |

## Networking

| Capability | Container | Firecracker VM | Apple VZ | Sandbox group |
|---|---|---|---|---|
| Default network posture | allow-all | allow-all | allow-all | isolated from host |
| Fail-closed egress (`--egress-deny`) | yes (rootful) | yes (bridge) | **no** | **no** |
| Fail-closed egress (slirp) | n/a | **rejected** | n/a | n/a |
| Fail-closed egress (rootless) | **blocked** (`nsenter` EPERM) | n/a | n/a | n/a |
| Egress kernel-log audit | yes (rootful) | yes (bridge) | no | no |
| Structured egress events | no | no | no | no |
| Credential proxy, host-side header injection | yes | proxy env + CA verified; **guest HTTPS still stalls** | no | no |

## Snapshots and state

| Capability | Container | Firecracker VM | Apple VZ | Sandbox group |
|---|---|---|---|---|
| Filesystem commit | yes | yes (rootfs) | yes | n/a (discarded) |
| Memory snapshot | no | yes | **no** | no |
| Restore | n/a | yes (~150 ms single) | no | n/a |
| Fork / branch | no | yes (142–483 ms, 9-way) | no | no |
| Page dedup (64 KiB) | n/a | yes (97.6% on 2nd snapshot) | n/a | shared guest page cache |
| Snapshot encryption | n/a | yes (AES-256-GCM, local key) | n/a | n/a |
| Integrity verify | n/a | yes (SHA-256) | n/a | n/a |
| Diff / incremental snapshot | n/a | library API only, developer preview | no | n/a |
| Guest clock rebase on restore | n/a | yes (`clock_realtime`, best effort) | no | n/a |
| Guest entropy on fork | n/a | partial (virtio-rng + init mix; no VMGenID) | no | n/a |
| Guest IP/MAC rebase on fork | n/a | **no** | no | n/a |
| Snapshot GC | n/a | yes (pages + snapshots) | n/a | n/a |

## Interfaces

| Interface | Container | Firecracker VM | Apple VZ | Sandbox group |
|---|---|---|---|---|
| CLI | yes | yes | yes | yes |
| gRPC | yes | yes | yes | yes |
| MCP (2026-07-28, stateless HTTP) | yes | yes | yes | yes |
| CRI (`pullrun-container`) | yes | n/a | n/a | n/a |
| CRI (`pullrun-vm`) | n/a | yes | yes (macOS node only) | n/a |
| Python SDK | yes | yes | yes | yes |
| TypeScript SDK | yes | yes | yes | yes |

## Security features

| Capability | Container | Firecracker VM | Apple VZ | Sandbox group |
|---|---|---|---|---|
| ed25519 image signatures | yes | yes | yes | yes |
| SBOM / CVSS policy gate | yes | yes | yes | yes |
| seccomp profiles | yes | n/a (kernel boundary) | n/a | n/a |
| Encrypted secrets (AES-256-GCM) | yes | yes | yes | yes |
| Explicit secret mounts | yes | yes | yes | yes |
| "No secret in sandbox" guarantee | only for proxy-injected credentials | same, and guest HTTPS is still open | n/a | n/a |

## Reading this table

- **The VM row is the safety claim.** Containers are a trusted tier; the
  README and website must not imply otherwise.
- **Egress is opt-in everywhere.** Nothing here is network-isolated by
  default except group sandboxes, which are isolated by construction.
- **Apple VZ has no snapshot support at all today**, so it cannot be
  described as having "snapshot parity" in any form.
- **Fork is Firecracker-only** and still carries the identity caveats in
  [SNAPSHOTS.md](SNAPSHOTS.md).
