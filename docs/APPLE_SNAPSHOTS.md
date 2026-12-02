# Apple Virtualization snapshots — feasibility

Status: **not implemented**. This note records what the platform offers so
the decision is explicit rather than "we couldn't tell".

## The API exists

Apple ships VM state save/restore in the Virtualization framework:

| API | Availability |
|---|---|
| `VZVirtualMachine.saveMachineStateTo(url:completionHandler:)` | **macOS 14.0+** |
| `VZVirtualMachine.restoreMachineStateFrom(url:completionHandler:)` | **macOS 14.0+** |
| `VZVirtualMachine.isSupported` (class property) | macOS 14.0+ |

So "Apple has no snapshot API" would be wrong. Parity is an engineering
choice, not a platform wall — and Pullrun should check
`VZVirtualMachine.isSupported` at runtime before claiming support on a
given host, because availability can differ from the OS version alone.

## Why it is still unimplemented here

1. **Device coverage is the real question.** A restore only works if every
   configured device can be serialised and resumed. Pullrun's Apple backend
   attaches VirtioFS (the `pullrun-rootfs` tag), vsock for the guest agent,
   and a NAT network device. Any one of those failing to round-trip turns
   save/restore into a crash or a silently broken VM.
2. **VirtioFS is a host-side share.** Even when the VM state restores, the
   share is re-established by the host; the guest's view of it needs to be
   validated after resume, not assumed.
3. **Per-workload rootfs is an APFS reflink clone.** A snapshot has to
   capture the clone plus the VM state coherently, or a fork can resume
   against a rootfs that has moved on.
4. **No fork primitive.** Save/restore is single-state; forking multiple
   VMs from one saved state needs copies of the state plus distinct
   rootfs clones and distinct network identities. That work is identical
   to the Firecracker fork work (IP/MAC/entropy), so it should not be
   built twice.
5. **No Linux CI.** Apple VZ is macOS-only, so there is no way to gate it
   in the Linux CI that runs the rest of the suite. It would need a
   self-hosted macOS runner to be a real gate.

## What a first spike should prove

Ordered, each step independently useful:

1. Boot an Apple VM with only rootfs + console. `saveMachineStateTo` →
   stop → `restoreMachineStateFrom` → the guest continues. Proves the base
   path with no VirtioFS/vsock/network.
2. Add vsock. Restore, then confirm a new guest connection is accepted and
   the guest agent answers.
3. Add VirtioFS. Restore, then confirm the guest can read and write the
   share and that writes land in the per-workload clone.
4. Add networking. Restore, then confirm the guest keeps a working egress
   path and that a *fork* would need a distinct tap/bridge — mirroring the
   Firecracker fork rules.
5. Only then decide whether to expose `snapshot create --backend apple`.

## Non-goals for the first iteration

- Forking an Apple VM.
- Cross-host portability of snapshot files.
- Snapshot dedup for Apple rootfs images (APFS clones already share
  blocks; a separate page store buys little).

## Positioning until this lands

Say "Firecracker snapshots" — never "VM snapshots" — and link
[MATRIX.md](MATRIX.md) when the backend matters. The matrix is the honest
answer today.
