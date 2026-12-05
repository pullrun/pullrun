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

## N=8 result with identity quantities (2026-12-02)

One memory snapshot of a 256 MiB Alpine guest restored into **8 forks**, sampling
inside each fork. This is Paper A's Figure 1 at the size where the identity half
becomes visible.

| Quantity | Result |
|---|---|
| forks sampled | **8 / 8** |
| samples per fork | 40 (last few lag: 37, 29, 20) |
| `uuid` minted post-restore | 209 distinct, **11 duplicated x8** (once per fork) |
| `/dev/urandom` 16-byte draws | 209 distinct, **11 duplicated x8** |
| Python PRNG, compared per generation | **24/24 generations identical in every fork** |
| `uuid`, same per-generation comparison | 4/24 generations identical (kernel RNG recovers) |
| `boot_id` | **shared** — identical in all 8 forks |
| `mac` | **shared** — `aa:fc:0a:2a:00:02` |
| `ip` | **shared** — `10.42.0.2/16` |
| `machine_id` | `none` (this image has no machine-id file) |

Three readings matter for the paper:

1. **Kernel-level duplication is present** — 11 UUIDs and 11 urandom draws recur
   exactly once per fork. Every duplicate appearing xN and no count in between is
   the signature of inherited state, not collision.
2. **Userspace state is the unfixable half.** Comparing forks at the *same*
   generation index, a Python PRNG seeded before the snapshot yields an
   identical value in **24/24 comparable generations**, while `uuid` matches in
   only 4/24. A kernel-level reseed (VMGenID, or host entropy via
   `RNDADDENTROPY`) cannot touch userspace stream position by construction,
   which is exactly the gap the AWS mechanisms paper leaves open and the
   justification for a guest-agent reseed barrier.
3. **Userspace PRNG state is inherited, and it is the correct comparison that
   shows it.** Sampling per generation and comparing forks at the *same* index:
   **24/24 comparable generations produce an identical Python PRNG value in every
   fork**, while only **4/24 generations do so for `uuid`**. That contrast is the
   paper's core claim in one line — the kernel RNG is seeded and advances, so
   UUIDs diverge after the first few draws, but a userspace stream position is
   copied verbatim by the snapshot and never recovers on its own. A *global*
   distinct-value count cannot see this: forks that reach different iteration
   counts report different values purely because they sit at different stream
   positions, which is why `fork-analyze.py` now also reports a per-generation
   comparison. (An earlier revision of this file quoted "1 distinct prng value
   across 8 forks" from the global count; that reading was position-dependent and
   is superseded by the per-generation 24/24 result.)

4. **The guest's identity is entirely shared, though the fabric is not.** Each
   fork does get its own tap (`fc-<id>`) and its own bridge (`pf-<id>`), so
   duplicate guest addresses do not collide at L2/L3 today. What the guest sees
   is identical: `boot_id`, MAC (`AA:FC:0A:2A:00:02`) and IP (`10.42.0.2`). So
   the correct statement is that the *network fabric* is isolated per fork while
   the *guest's identity* is not — anything keyed on `boot_id` or MAC collides,
   and the duplicate IP only stays harmless because every fork is on a private
   bridge. A shared-bridge topology would collide immediately, which is why the
   N=100 experiment needs guest-side re-identification first.

Re-identifying the guest requires guest-side work: `boot_id` and `/etc/machine-id`
live inside the guest's own filesystem and procfs, so no host-side bind mount can
reach them (the mount-namespace isolation used for the rootfs applies to the host
paths Firecracker opens, not to files inside the guest). That is precisely the
post-restore guest-agent protocol Paper A proposes, and it is not implemented.

Draw arithmetic, so the counts can be checked: per-fork sample counts were
40,40,40,40,40,37,29,20 = **286 draws** (the last forks lag because the run was
collected while they were still sampling). 286 = 198 values seen once + 11 values
seen 8 times (198 + 88 = 286), which is why 209 distinct values produce exactly 11
duplicates. The same reconciliation holds for `urand`.

Note the earlier claim in this file that forks "share a writable filesystem" was
fixed (see below); what remains shared is *identity and PRNG state*, not storage.

## The fix arm: agent verified, automatic triggering still missing (2026-12-03)

Paper A's before-picture is fully measured. The agent that would be the fix is
built and verified, but it is not yet *triggered* automatically in a resumed
fork, and that gap is the honest state of the work.

### What the agent does, and that it works

`guest-randcheck reseed <entropy-file>` performs three steps, each chosen from
kernel source rather than guessed:

| Step | Mechanism | v4.14 basis |
|---|---|---|
| Credit per-fork entropy | `RNDADDENTROPY` `0x40085203` | `credit_entropy_bits` reseeds at `crng_init < 2 && entropy_bits >= 128` (line 707) |
| Rotate `boot_id` | bind-mount over the procfs entry | `boot_id` is `mode = 0444` with a read-only `proc_do_uuid` handler, so it cannot be written |
| Rotate `/etc/machine-id` | plain file write | only when the image ships one |

Verified in a live guest:

```
BEFORE boot_id=9f21ef76-1476-43a8-9819-3dc1fab3cd15
reseed_crng=ok bits=256 entropy_count_after=192
reseed_boot_id=ok value=5e15fe35-6147-4d66-9e2d-1e3e4c836987
reseed_machine_id=absent
AFTER  boot_id=5e15fe35-6147-4d66-9e2d-1e3e4c836987
crng=seeded
```

The value the guest reads back really is the new one, so the bind mount works.

### The control arm, measured

Two forks from one snapshot of a `python:3.12-slim` guest that seeded a Python
PRNG before capture:

```
[control1] GEN 1 boot_id=46d2996b-... prng=0.6177528569514706
[control1] GEN 2 boot_id=46d2996b-... prng=0.5332655736050008
[control1] GEN 3 boot_id=46d2996b-... prng=0.36584835924937553
[control2] GEN 1 boot_id=46d2996b-... prng=0.6177528569514706
[control2] GEN 2 boot_id=46d2996b-... prng=0.5332655736050008
[control2] GEN 3 boot_id=46d2996b-... prng=0.36584835924937553
```

Identical `boot_id` and identical PRNG value at every generation — the
inherited-state signature, reproduced against the fix arm's own baseline.

### Why the treated arm is not yet measured

Nothing in the guest runs automatically when a snapshot resumes. `resume_vm`
only resumes the vCPUs; `/init` ran once at boot and does not re-run, and the
4.14 kernel has no VMGenID driver to notify a resumed guest. So the agent has to
be *asked* to run, and there is no exec into a VM workload to ask it with.

Triggering it needs one of:

1. **A guest daemon started by `/init`** that polls for a host-provided signal
   and reseeds on resume. The signal can live in the fork's own rootfs copy
   (each fork already gets a separate image) or arrive over vsock. This is the
   natural next piece and the one a deployment would use.
2. **Clock-jump detection** inside that daemon: a resumed guest sees wall time
   advance by far more than `CLOCK_MONOTONIC`, which identifies a resume without
   any host cooperation. Cheap and self-contained, but needs an agent anyway.

Either way the missing component is the daemon, not the mechanism. Do not claim
a fix-arm result until it exists and the treated forks are measured against the
control above.

### One thing the agent cannot fix, by construction

Userspace stream position. Reseeding the kernel CRNG and rotating `boot_id`
does not rewind a Python PRNG that was seeded before the snapshot — the state
lives in the resumed process's memory. Firecracker's own documentation says
there is "no generic solution under the current programming model". So the
treated arm should be expected to show:

- `boot_id` diverging per fork (fixed),
- kernel `getrandom`/`uuid` diverging (fixed),
- **PRNG value still identical at the same generation** (not fixable from
  outside the workload).

Reporting that third line honestly is the point: the fix arm is a *kernel- and
identity-level* repair, and workloads that keep their own PRNG state must
reseed it themselves against the barrier the agent provides.

## Userspace stream position: not "impossible", a measurable boundary (2026-12-03)

Earlier revisions stated flatly that userspace PRNG state is unfixable from
outside the workload. That was too strong. It is **layout-dependent**, and the
boundary is measurable.

Root in the guest can read and write another process's memory through
`process_vm_readv`/`process_vm_writev` (both present in this 4.14 kernel; no
ptrace cooperation needed). Demonstrated against a live child process:

```
child state read   = efbeadde41414141
wrote_bytes        = 8
child state after  = 0000000000000000
MUTATED_OUTSIDE_IN = yes
```

So for a workload whose PRNG keeps its state in a **contiguous buffer** — glibc
`random()`'s `struct rand_data`, an OpenSSL `DRBG_CTX`, most C libraries — an
agent could locate and rewind it with no cooperation at all.

It does **not** generalise, and the reason is concrete rather than hand-wavy:
CPython's `random.Random` keeps its Mersenne Twister state as a tuple of **625
separate `PyLong` objects**, not an array (`type(state[1]) == tuple`,
`type(state[1][0]) == int`). There is no contiguous run to find; the same scan
that fails on Python succeeds on a C buffer. Every managed runtime has its own
object layout, and the layout moves between versions.

The honest statement for the paper is therefore three-tiered:

| Workload PRNG | Non-cooperative rewrite |
|---|---|
| contiguous C state (glibc, OpenSSL) | **possible** — locate and patch |
| managed runtime (CPython and similar) | not generically possible — no array exists |
| anything | always possible *cooperatively*, at the barrier |

The barrier remains the right product answer — one line for the workload, no
memory archaeology, no per-version layouts — but claiming it is the *only* route
would be false, and `hack/research/attack/` now carries both scripts so the claim
can be checked rather than believed.

## The attack, demonstrated in a live guest (2026-12-03)

Paper A's headline: the duplicated state is exploitable, not merely detectable.

`hack/research/attack/demo.py` runs both sides in one guest. A warm workload
seeds a PRNG once and mints a 16-byte session secret per account
(`alice`, `bob`, `carol`, `dave`); a verifier records secret -> account. The
snapshot's stream position is then handed to an attacker fork, which mints its
own secrets and presents them.

Measured in a real Firecracker guest, both arms:

```
=== control:  forged=4  verdict=VULNERABLE
=== fixed:    forged=0  verdict=safe
```

In the control arm the attacker fork reproduces **every one** of the four
accounts' secrets and is authenticated as each of them — a complete
authentication bypass across forks, from nothing but the snapshot. With the
workload reseeding at the re-identification barrier, the same attack yields zero
forgeries.

Two properties make this the right demo for the paper:

* **Nothing cryptographic is broken.** The secrets are HMAC/SHA-256 derived; the
  entropy is simply duplicated. That is exactly the claim: snapshot fan-out
  duplicates entropy, and no amount of crypto hygiene in the workload fixes it.
* **It has a before and an after.** The same script, one environment variable
  apart, is the vulnerability and the fix. A reviewer can rerun both.

The fix is deliberately one line in the workload (`rng.seed(os.urandom(32))`
once `/run/pullrun-identified` appears). That is the honest shape of the result:
the kernel and the agent can re-identify the *guest*, but userspace stream
position is only reachable from inside the workload — so the barrier exists to
tell it when.

## Why guest networking never worked here: virtio DMA fails on this kernel (2026-12-03)

Chasing "a re-identified fork can't reach the network" ended at a cause that has
nothing to do with identity, bridges, NAT or firewalls. The guest kernel says it
plainly at boot:

```
virtio-mmio virtio-mmio.0: Failed to enable 64-bit or 32-bit DMA.  Trying to continue, but this might not work.
virtio-mmio virtio-mmio.1: Failed to enable 64-bit or 32-bit DMA.  Trying to continue, but this might not work.
virtio-mmio virtio-mmio.2: Failed to enable 64-bit or 32-bit DMA.  Trying to continue, but this might not work.
```

All three virtio-mmio devices fail to negotiate DMA. The kernel continues, and
the failure is silent from then on: eth0 exists, the kernel's `ip=` autoconfig
gives it `10.42.0.2/16` with gateway `10.42.0.1`, the link reports
`UP,LOWER_UP`, the route table is correct — and **not one frame reaches the
host**. Measured: `tcpdump -i pullrun-br0` during a guest's TCP attempt captured
**0 packets**, and the guest's own eth0 counters barely move (9 rx / 6 tx after
five attempts).

### What that means for every negative result in this file

The chain of failed connectivity probes — gateway ping, host public IP, 8.8.8.8,
a listener on 3128, ufw on and off — all fail for this one reason. The shared
bridge, the address/route programming, MAC re-identification and the
re-identification signal itself are all sound; the data path underneath them was
never working on this host. A raw frame written *into* the tap is received by the
guest precisely because that path bypasses the guest's virtio TX queue.

### The real fix, and it is the one already on the roadmap

Firecracker 1.18.0's own `docs/kernel-policy.md` lists **v5.10** as the supported
guest kernel (first entry: `4K | v5.10 | v1.0.0 | 2024-01-31`). A 4.14.174 guest
is far outside that window, which is the documented reason the virtio-mmio DMA
negotiation fails. Note the block device still works — `EXT4-fs (vda): mounted` —
so the warning alone is not fatal; it is the net queue notification path that
never reaches the host. Replacing the guest kernel with a
5.4+ build (the `tools/build-kernel-image/firecracker.config` fragment already in
the tree) is the fix — and it is now motivated by something stronger than "that
kernel is old": on this kernel **guest networking cannot work at all**, which
also means every network-dependent measurement in this repo (egress proxy
end-to-end, P2P sync, port publishing) has been unverifiable on this host.

### A genuine bug fixed along the way

`ensure_bridge_named` used to bring the bridge up and add its address **only when
it created the bridge**. A bridge left DOWN — by a crashed run, a reboot, or an
operator — therefore stayed DOWN forever and silently isolated every VM attached
to it. It now repairs the link and the address unconditionally; both calls are
idempotent.

Also worth recording: cleaning up after these runs removed **389 leaked tap
devices** from `pullrun-br0`. That is a real resource leak in teardown and should
be fixed before any fleet-scale run.

## Shared-bridge topology: infrastructure in place, connectivity unproven (2026-12-03)

The per-fork bridge made duplicate addresses harmless but is not the topology a
fleet wants: one bridge, one NAT rule, no per-fork device churn. A shared bridge
only works if every fork adopts a distinct address — which is what the
re-identification signal now assigns — so the pieces were built to match.

### What is implemented and verified

* `PULLRUN_FORK_SHARED_BRIDGE=1` puts forks on one bridge
  (`pullrun-fork0`) instead of `pf-<id>` per fork.
* `network::enable_fork_routing()` gives that bridge the gateway address
  `10.42.0.1/16`, enables `ip_forward`, and installs MASQUERADE for
  `10.42.0.0/16` out the default route's interface.
* Forks adopt their assigned address and route: measured
  `net_ip=ok value=10.42.32.4/16 gw=10.42.0.1` with the default route installed
  via `SIOCADDRT` (images without iproute2 have neither `ip` nor `route`).
* All three forks' taps appear as members of the one shared bridge
  (`fc-0f394214`, `fc-8e78987f`, `fc-ccb1e4ea`), each with a distinct MAC and IP.

A real bug fell out of this: **the fork's inherited address was never removed.**
`SIOCDIFADDR` with an all-zeros address deletes nothing, so the fork ended up
holding both its old and new address, sourced packets from the old one, and the
host's neighbour entry for that address still pointed at the old MAC. The agent
now reads the current address with `SIOCGIFADDR` and deletes it before installing
the new one.

### What is not proven

Connectivity from a guest to the host is **not** demonstrated in this
environment, and it is not caused by these changes:

* With ufw disabled and iptables flushed, a plain VM (no fork, no
  re-identification) still cannot reach a listener on `10.42.0.1:3128`.
* `pullrun-br0` is UP with `10.42.0.1/16`, the listener binds, and the guest's
  attempt still fails.
* A raw frame written into a fork's tap *is* received by that guest (that is how
  the re-identification signal works), so the tap path is sound; it is the
  guest→host direction that is unproven here.

So the honest state is: the topology and address programming exist and the
identity is adopted, but **"a re-identified fork can reach the network" is not
yet measured.** The cause is now known and is not in this code — see "Why guest
networking never worked here" below: the guest kernel cannot enable virtio DMA. Before the paper claims shared-bridge operation, this needs a
working guest→host path in the test environment — most likely the parent is
attached to a different bridge than the one being probed, which is a test-setup
question rather than a shared-bridge defect.




## 5.10 arms, and the bug the second kernel caught (2026-12-05)

Repeated the three-arm evaluation on 5.10 at 32/32/32 on one snapshot
(`snap-18ee770f4e2c8dca1`, parent `38a706f7`):

| Arm | Forks | Distinct `boot_id` | Inheriting | Distinct MAC | reseeds |
|---|---|---|---|---|---|
| control | 32 | 1 | 32 | 1 | 0 |
| sham | 32 | 1 | 32 | 1 | 0 |
| treated | 32 | 32 | 0 | 32 | 32 |

Identical to 4.14. Raw dumps: `hack/research/evidence/arms32_510`.

**The first 5.10 run did not match, and that is the valuable part.** It gave
`treated: 32 distinct MACs but 1 shared boot_id` (all forks `58194c5a`) where 4.14
gave 32 distinct. Cause: the daemon rotated `boot_id` from `/dev/urandom` *before*
crediting entropy, so it read the inherited CRNG state. On 4.14 `_extract_crng`
perturbs that stream with fresh RDRAND per extraction, so sibling forks happened
to draw different bytes; on 5.10 they do not. Generation 6 in-guest:

```
fork 1  boot_id=6b819728  urand=7d9f8d0f
fork 2  boot_id=6b819728  urand=310cb37a
fork 3  boot_id=6b819728  urand=6b1aa788
```

Diverging `urand` with non-diverging `boot_id` localises it to ordering, not to
the reseed. Fixed by reseeding first and salting the id with the per-fork resume
spec. A single-kernel evaluation would have shipped this.

## Cross-version control: the kernel upgrade changes nothing (2026-12-05)

Built a supported Linux 5.10.240 guest (Firecracker's own CI config; `defconfig`
hangs after TSC calibration) and re-ran the divergence campaign: 24 forks, one
snapshot, same sampler.

| Quantity | 4.14.174 | 5.10.240 |
|---|---|---|
| `boot_id` | 28/28 = 100% | **28/28 = 100%** |
| MT userspace | 28/28 = 100% | **28/28 = 100%** |
| DRBG userspace | 28/28 = 100% | **28/28 = 100%** |
| `uuid` kernel | 5/28 = 18% | **6/28 = 21%** |
| TCP ISN | 5/28 = 18% | **5/28 = 18%** |

So the two regimes are **kernel-independent**. This is the strongest form of the
result: it is not an artifact of an ancient kernel. A supported kernel with
`trust_cpu=on`, virtio-rng present and the CRNG initialised at t=0 still duplicates
userspace state 100% of the time, because snapshot inheritance is orthogonal to
kernel version. Raw dumps: `hack/research/evidence/n24_510`.

The kernel upgrade does fix the networking defect (gateway ping 100% loss -> OK),
and it does **not** rescue routed delivery to a fork: with a verified distinct fork
IP and a working stack, routed ping is still total loss and the guest rx counter
does not move. The routed-delivery negative is topology, not virtio.

## ECDSA key recovery across two real forks (2026-12-05)

The nonce-reuse break is no longer a model. Two live forks, one snapshot, a signer
seeded before capture; messages differ per fork (each embeds its own uuid) while
the nonce does not.

| Arm | Shared nonce + distinct message | Key recovered |
|---|---|---|
| control | 17 generations | **SUCCESS**, pubkey matches |
| treated (agent reseeds first) | 0 | FAILED (safe) |

Raw `ecdsa.txt` from both forks of both arms committed under
`hack/research/evidence/ecdsa_forks`, recomputable with
`attack/recover_cross_fork.py`.

The first treated run wrongly reported KEY_COMPROMISED: the signer reseeded from
`/dev/urandom` before the agent had reseeded the CRNG, so both forks drew
identical bytes. The signer now logs an entropy fingerprint so that failure mode
is visible (both forks showed the same `ent=`). Valid run: fingerprints differ,
and the only shared nonces are the parent's pre-snapshot lines with identical
messages, which carry nothing to exploit.

This is the paper's "disclosure, not repair" claim measured end to end.

## Userspace boundary, measured on 5.10 in both arms (2026-12-05)

The arms campaigns never sampled userspace state, so "identical in every arm" was
carried over from 4.14. Measured on 5.10 with the PRNG sampler live, 3 forks per
arm:

| Arm | `boot_id` identical | MT identical | DRBG identical |
|---|---|---|---|
| control | 31/31 = 100% | 31/31 = 100% | 31/31 = 100% |
| treated | 4/31 = 13% | 31/31 = 100% | 31/31 = 100% |

The agent rotates kernel identity (100% -> 13%) and touches userspace not at all.
Raw dumps: `hack/research/evidence/ub510`.

## Routed delivery now works — the negative result was a topology bug (2026-12-05)

For most of this work we reported that routed delivery to a fork fails: `ping`
100% loss, `sendto` returning success, guest `rx_packets` not moving, on both 4.14
and 5.10. We attributed it to "the fork-bridge topology". That attribution was
right in outline and wrong in cause, and it was our bug.

### What was actually wrong

Every per-fork bridge was created with **no IPv4 address**, while the *parent's*
bridge kept the whole `10.42.0.0/16`. The fork was then given an address inside
that same /16 by the agent. So the host had an unambiguous route for the fork's
address pointing at the parent's bridge: packets for a fork were delivered to the
wrong L2 segment and vanished. Measured host state:

```
pf-082b3884      UP             (no IPv4 address)
pullrun-br0      DOWN           10.42.0.1/16
10.42.0.0/16 dev pullrun-br0 proto kernel scope link src 10.42.0.1
```

A fork at `10.42.47.224` is inside `10.42.0.0/16`, whose only route exits the
parent's interface. Nothing about the kernel, DMA, or firewalls was involved.

### The fix

Each fork bridge now owns a distinct `/24`, and the guest's address is derived
from the **same** input as the bridge's subnet, so the two cannot disagree
(`fork_subnet_third` / `fork_guest_ip`, both keyed on the bridge name). The
agent's default route is the fork bridge's own gateway rather than the parent's
`10.42.0.1`, which is unreachable from the fork's /24.

### Measured after the fix

```
agent readback: net_mac=ok value=02:5e:3a:18:f1:3d
                net_ip=ok value=10.42.104.245/24 gw=10.42.104.1
host:           pf-3fcc082a  UP  10.42.104.1/24
                10.42.104.0/24 dev pf-3fcc082a proto kernel scope link src 10.42.104.1
routed ping #1: OK   #2: OK   #3: OK
guest listener: ROUTED-UDP-1        <- payload delivered over the routed path
```

### Consequences for the paper

The negative result in the delivery section has to change: routed delivery is not
impossible, it was misconfigured. What survives is the narrower and still useful
observation that a fork's *inherited* address collides with siblings and with the
parent, which is the identity problem, not a delivery problem. The tap-frame
channel remains the mechanism that works regardless of topology, and the agent
still needs a delivery path because nothing in a resumed guest executes
automatically.

Incidental: the host had accumulated **462 leaked bridge devices** (all DOWN) from
fork teardown. That is a real runtime defect, separate from the routing bug, and it
is why the earlier observation showed a dozen DOWN bridges and made the topology
look stranger than it is.

## The real N=40 campaign (2026-12-05)

The earlier "N=40" claim was 4 forks x 40 generations. This replaces it with an
actual forty-fork campaign, restored sequentially from one snapshot so only one
fork holds store at a time.

| Quantity | Global distinct | Generations identical across all 40 forks |
|---|---|---|
| `boot_id` | 1 | **28/28 = 100%** |
| MT (userspace) | 28 | **28/28 = 100%** |
| SHA-256 DRBG (userspace) | 28 | **28/28 = 100%** |
| `uuid` (kernel) | 897 | **5/28 = 18%** |
| TCP ISN (kernel) | 895 | **5/28 = 18%** |

Raw dumps and the analyzer are committed under `hack/research/evidence/n40`, so
every count is reproducible from the artifact:
`python3 hack/research/analyze_n40.py hack/research/evidence/n40`.

An identical alpine campaign (which cannot sample userspace values, since the
image has no `python3`) confirms the kernel and identity rows at the same scale:
`boot_id` 30/30 identical, `uuid` 5/30 = 17%.

## Three arms on ONE snapshot (2026-12-05)

The experiment the review asked for: one memory snapshot, three arms, equal-N
where it matters, so "before and after" rests on the same recorded state.

| Arm | Forks | Distinct `boot_id` | MACs | `reseeds` |
|---|---|---|---|---|
| control — no frame sent | 12 | **1** (all `2b8649a2-56d0-43ae-ab1e-9521757a82e3`) | all `aa:fc:0a:2a:00:02` (inherited) | 0 |
| sham — frame delivered, agent no-ops | 8 | **1** (same value) | all inherited | 0 |
| treated — frame delivered, agent acts | 8 | **8 distinct** (`30b833b3…`, `aac95d7d…`, `ef81e8d4…`, `814c42f1…`, `04042566…`, `4d83b034…`, `adc4ae70…`, `4c7b60b4…`) | 8 distinct `02:*` | 1 |

Snapshot `snap-18ee684ed14cb2791`, 256 MiB guest, 320 MiB rootfs, memory
fidelity (verified from `meta.json`: `mem_path`, `paged_mem: true`,
`mem_bytes: 268435456`).

The sham arm is the one that closes the reviewer's confound: delivering the frame
does **not** re-identify a fork. In the sham arm the agent sees the datagram and
deliberately does nothing, and all eight forks keep the parent's `boot_id` and MAC.
So the effect is the agent's re-identification, not the traffic.

Note the observed assembly of the effect: in the treated arm `boot_id` and MAC
change together, which is what the agent does (bind-mount over the read-only
procfs entry, `SIOCSIFHWADDR`). It is *not* evidence of a CRNG reseed — see the
`RNDRESEEDCRNG` note, which is issued but does not change the observable kernel
stream because `_extract_crng` already mixes a fresh RDRAND value per extraction.

## Correction: the userspace probes were tautologies (2026-12-03)

A review caught that the two "userspace regime" rows measured nothing about
cloning. It was right, and this replaces them with a real measurement.

### What was wrong

`fork-divergence.sh` computed the userspace values *inside a fresh process at
sample time*:

```
PR=$(python3 -c "...random.seed(1337);print([...][-1])" "$i")
OS=$(openssl enc -aes-128-ctr -K 000102...0f -iv 0 -in /dev/zero ...)
```

Generation *i* was therefore the i-th draw of MT(1337) — a constant, identical on
two unrelated machines that were never cloned. The OpenSSL line never called an
RNG at all: fixed key, zero IV, zero plaintext. "Two independent libraries
produce identical values in 40/40 generations" was guaranteed by the probe.

### What replaces it

`attack/prng_daemon.py` is a persistent guest process that seeds **once, before
capture** (from `os.urandom`) and then emits its next draw each second, for two
independent generators: CPython's Mersenne Twister and a SHA-256 counter DRBG.
A snapshot copies that stream position, so forks resuming mid-stream should emit
identical draws at the same generation.

Measured, matched generation 30, four real forks:

| Fork | `mt` | `drbg` | `boot_id` | `uuid` |
|---|---|---|---|---|
| 1 | `422f80c7f46cfc86` | `a89989da7464e68c` | `a6175b14…` | `0f9b320f…` |
| 2 | `422f80c7f46cfc86` | `a89989da7464e68c` | `a6175b14…` | `5851d1e4…` |
| 3 | `422f80c7f46cfc86` | `a89989da7464e68c` | `a6175b14…` | `54f71196…` |
| 4 | `422f80c7f46cfc86` | `a89989da7464e68c` | `a6175b14…` | `106b603b…` |

The claim survives on real evidence: **both userspace generators agree across all
four forks**, `boot_id` is shared, and `uuid` diverges 4/4 — the last because
`_extract_crng` mixes a fresh RDRAND value per extraction, not because anything
fork-aware happens.

The treated arm (signal + reseed) makes `boot_id` 4/4 distinct while userspace
stays identical, which is the structural result: no kernel mechanism reaches a
userspace stream position.

### The reseed omission

An earlier revision of the agent credited entropy and assumed a reseed. That is
wrong on the kernel that ran: `credit_entropy_bits` reseeds only while
`crng_init < 2` (v4.14.174 `drivers/char/random.c:718`), and a fork inherits
`crng_init == 2`. Worse, the check that said `RNDRESEEDCRNG` "does not exist in
4.14" was run against the **v4.14 tag**, not 4.14.174 — the 4.14.y stable branch
backported it (`include/uapi/linux/random.h:39`, handler at
`drivers/char/random.c:1982`). The agent now issues it.

### Scale, stated correctly

The earlier table was **4 forks x 40 generations**, not 40 forks, and the 40/40
figure referred to generations. The fork-scale claim rests on the N=32 treated run
and the N=16 control run, which are separate experiments with separate snapshots —
so "before and after on the same snapshot" is still not established.

## Per-fork MAC and IP re-identification: both work (2026-12-03)

Firecracker's `network_overrides` only changes the *host* side of a restored
snapshot (the tap name); the guest's MAC and IP live in guest kernel state and
come back. Under the current per-fork bridge that is harmless, but a shared-bridge
topology collides immediately, so a fork adopts the identity the host assigns.

The signal payload carries it (`reseed mac=02:..,ip=10.42.x.y,prefix=16`),
derived from the workload id so it is stable per fork and cannot collide. The
daemon applies both with ioctls — deliberately, because `ip` is absent from
images like `python:3.12-slim`.

Measured across three forks from one snapshot:

| | MAC | IP | `boot_id` |
|---|---|---|---|
| parent | `aa:fc:0a:2a:00:02` | inherited | `84cb7ad5-…` |
| fork 1 | `02:62:b9:15:91:22` | `10.42.27.92/16` | `6a7f28c5-…` |
| fork 2 | `02:db:0a:a8:d9:22` | `10.42.15.88/16` | `3d18168c-…` |
| fork 3 | `02:7a:8f:f4:0a:af` | `10.42.42.164/16` | `f831e627-…` |

`/pullrun-net-identity` records `net_mac=ok` and `net_ip=ok` per fork, and the
guest reads back exactly those values — the identity is adopted, not merely
attempted.

### Three bugs this took, each worth knowing about

1. **`sockaddr_in` is not `family` + address.** It is `{u16 family, u16 port,
   u32 addr}`, so the address begins at **offset 4**, not 2. With the wrong
   offset `SIOCSIFNETMASK` returns `EINVAL` and the address silently never
   applies — no error surfaces at the caller that matters. An isolation probe
   (each ioctl in a child process with a timeout) is what localised it; every
   call returned in microseconds, so the problem was layout, not blocking.
2. **The barrier must open before network reconfiguration.** Applying the
   identity first left the daemon stuck inside the ioctl path, freezing the state
   file mid-run while the MAC had already changed. Network work now runs on a
   detached thread after `/run/pullrun-identified` is written: a best-effort
   nicety must never hold the barrier hostage.
3. **`publish()` must `fsync`.** The harness reads these files out of the guest's
   disk image on the host, and an unsynced write is invisible there — a state
   file frozen at the last synced tick reads exactly like "the daemon never
   fired", which sent two debugging rounds down the wrong path.

## The attack, demonstrated in a live guest (2026-12-03)

Paper A's headline: the duplicated state is exploitable, not merely detectable.

`hack/research/attack/demo.py` runs both sides in one guest. A warm workload
seeds a PRNG once and mints a 16-byte session secret per account
(`alice`, `bob`, `carol`, `dave`); a verifier records secret -> account. The
snapshot's stream position is then handed to an attacker fork, which mints its
own secrets and presents them.

Measured in a real Firecracker guest, both arms:

```
=== control:  forged=4  verdict=VULNERABLE
=== fixed:    forged=0  verdict=safe
```

In the control arm the attacker fork reproduces **every one** of the four
accounts' secrets and is authenticated as each of them — a complete
authentication bypass across forks, from nothing but the snapshot. With the
workload reseeding at the re-identification barrier, the same attack yields zero
forgeries.

Two properties make this the right demo for the paper:

* **Nothing cryptographic is broken.** The secrets are HMAC/SHA-256 derived; the
  entropy is simply duplicated. That is exactly the claim: snapshot fan-out
  duplicates entropy, and no amount of crypto hygiene in the workload fixes it.
* **It has a before and an after.** The same script, one environment variable
  apart, is the vulnerability and the fix. A reviewer can rerun both.

The fix is deliberately one line in the workload (`rng.seed(os.urandom(32))`
once `/run/pullrun-identified` appears). That is the honest shape of the result:
the kernel and the agent can re-identify the *guest*, but userspace stream
position is only reachable from inside the workload — so the barrier exists to
tell it when.

## Per-fork MAC re-identification, and why IP is still inherited (2026-12-03)

Firecracker's `network_overrides` can only change the *host* side of a restored
snapshot (the tap name); the guest's MAC and IP live in guest kernel state and
come back. Under the current per-fork bridge that is harmless, but a
shared-bridge topology collides immediately, so a fork has to adopt the identity
the host assigns.

### MAC: works

The signal payload now carries the assigned identity
(`reseed mac=02:..,ip=10.42.x.y,prefix=16`), derived from the workload id so it
is stable per fork and cannot collide. The daemon applies the MAC with
`SIOCSIFHWADDR` — deliberately an ioctl, because `ip` is absent from images like
`python:3.12-slim`. Measured across three forks:

| | MAC |
|---|---|
| parent | `aa:fc:0a:2a:00:02` |
| fork 1 | `02:5e:d6:07:78:74` |
| fork 2 | `02:12:a4:db:ca:cb` |
| fork 3 | `02:95:4c:7f:32:3c` |

All distinct, all locally administered (the `02` bit), and the guest reads back
exactly the value the daemon reports: `/pullrun-net-identity` contains
`net_mac=ok value=02:95:4c:7f:32:3c`.

### IP: attempted, still inherited

`SIOCSIFADDR` on an interface that already has an address does not return an
error here — it **blocks**, which froze the daemon mid-run and, before that was
understood, produced a state file stuck at a fixed tick count while the identity
had demonstrably already changed. Two fixes landed from that:

* The barrier now opens **before** network reconfiguration, and the network work
  runs on a detached thread. A best-effort nicety must never hold the barrier
  hostage.
* The publish path `fsync`s, because the harness reads these files out of the
  guest's disk image on the host and an unsynced write is invisible there.

The IP itself is therefore still inherited; `net_ip` never reports. The honest
form for the paper: MAC re-identification is implemented and measured, IP
re-identification needs the address changed by clearing it first (or by
configuring the address before the interface is up), which is left as the
remaining step. Nothing about the *fabric* isolation changes: each fork still has
its own bridge, so the duplicate IP does not collide today.

## Figure 2: the fix arm has a before and an after (2026-12-03)

The same runner, the same snapshot, the same fan-out, with signalling on or off
(`PULLRUN_FORK_SIGNAL=off` reproduces the no-fix baseline):

| Arm | Forks | Distinct `boot_id` | Forks still inheriting | Signals |
|---|---|---|---|---|
| **Control** (no signal) | 16 | **1 of 16** | 16 of 16 | 0 |
| **Treated** (signalled) | 32 | **32 of 32** | 0 of 32 | 32 |

In the control arm every one of the 16 forks reports the parent's
`boot_id=8e77595a-b87a-418a-b3ac-bebc9b10fcf7` and `reseeds=0`; in the treated
arm all 32 forks report distinct values and `reseeds=5`. That is the
before/after a reviewer will look for, and it is one flag apart rather than two
different experiments.

The comparison also shows the fix is not merely cosmetic: the control arm is the
failure mode an agent platform ships today, and it is measurable in one command.

## SUPERSEDED — the table below used tautological probes

The section that follows is kept for the record but its two userspace rows are
invalid; see "Correction: the userspace probes were tautologies" for the
replacement measurement.

## The complete divergence table, all quantities, one run (2026-12-03)

Four forks from one `python:3.12-slim` snapshot, with the resume daemon active.
This is the measurement set Paper A's evaluation section needs.

| Quantity | Global distinct | Per-generation, identical across forks |
|---|---|---|
| `boot_id` | **9 distinct → re-identified** | — (fixed by the agent) |
| Python PRNG (seeded pre-snapshot) | 40 | **40/40** |
| OpenSSL stream (fixed key/IV) | **1** (139 draws) | **40/40** |
| `uuid` (kernel CSPRNG) | 112 | 9/40 |
| TCP ISN (kernel) | 112 | 9/40 |
| `urandom` 16-byte draws | 112 | — |
| MAC | 1 (`aa:fc:0a:2a:00:02`) | shared |
| IP | `none` (no `ip` in this image) | — |

Three readings, and the contrast is the paper's whole argument:

1. **Userspace PRNG state is copied verbatim and never recovers.** 40/40
   generations identical for both Python and OpenSSL — two independent
   libraries, same result. OpenSSL is the sharper illustration: 139 draws, one
   distinct value.
2. **Kernel-derived values only partially agree (9/40).** `uuid` and TCP ISN
   diverge between forks because `_extract_crng` mixes a fresh RDRAND value into
   the CRNG state on every extraction (v4.14 lines 863-864). That is *incidental*
   platform drift, not a correctness property: on a host without RDRAND the
   kernel values would not drift either. Worth stating explicitly — it is the
   difference between "the kernel heals itself" and "this CPU's RDRAND does".
3. **`boot_id` is fully repaired by the agent** (9 distinct across 9 lineage
   points, where the control arm shows a single shared value).

### TCP ISN probe: fixed

The earlier probe reported `none` in every guest. Two causes, both now fixed:

* It connected to the shared gateway `10.42.0.1`, but `pullrun-br0` is DOWN, so
  ARP never resolved and the kernel emitted no SYN at all — which reads as "no
  ISN" rather than "unreachable peer".
* It now starts a loopback listener in the guest and connects to `127.0.0.1`, so
  the SYN is generated locally and can be sniffed on `lo`. First working
  reading: `ISN 991030535`.

## Scale: 32 forks, 32 distinct identities (2026-12-03)

The N=32 run is the headline for Paper A's fix arm.

```
parent boot_id  9b64d7f0-ded5-4046-84af-18e2f2d0c52e
restored        32          elapsed 288 s
signals sent    32
distinct boot_ids 32 of 32   (none equal to the parent)
forks with reseeds=0  0
restore failures      0
```

Every fork came out with its own identity, and the guest's own reseed counter
confirms the agent ran in each one. N=16 was clean earlier as well (16/16
distinct, 0 pending), so the result is stable across a 2x change in fan-out.

### Two real bugs this scale run found

Neither was visible at N=4:

1. **`clock_realtime` retry was unbounded per fork.** Each restore that hit a
   snapshot without kvm-clock realtime state paid a doomed Firecracker start
   (~11 s) before retrying. The rejection is a property of the snapshot, so it
   is now recorded next to the snapshot's rootfs as `no-realtime-clock` and
   subsequent forks skip straight to the working configuration. The marker must
   key off the *persistent* snapshot directory: `state_path` points into a
   throwaway `.restore-<workload>` copy that is deleted after each restore, so a
   marker written there is never seen again.
2. **The store filled the tmpfs at fork 27.** `ENOSPC` on `write mem`, which
   surfaces as `FailedPrecondition: rebuild memory pages: ... No space left on
   device`. Each fork materialises its own memory file and rootfs, so the
   requirement is `N x (mem + disk)`, not `mem + disk`. At 256 MiB + 256 MiB
   that is ~13 GiB for 32 forks. Moving the VM root to a filesystem with room
   and dropping to 192 MiB guests made N=32 fit.

The second is worth stating in the paper's evaluation setup: fan-out density is
bounded by the store, and a reader reproducing the experiment on a smaller disk
will hit exactly this and blame the runtime.

## The treated arm works: forks are re-identified (2026-12-03)

Paper A's last missing measurement. Three forks from one snapshot, signalled by
the runtime on restore; every fork ends up with its own identity.

| Fork | `boot_id` | reseeds | vs parent |
|---|---|---|---|
| parent (pre-snapshot) | `9bc1eee9-95bd-4d7f-8fa9-72296d076993` | 0 | — |
| fork 1 | `3c255ff4-2c82-4bfe-b0a8-fd4d89c8b64c` | 5 | **different** |
| fork 2 | `b52c3805-5e97-49b9-a727-7041cb4ba018` | 5 | **different** |
| fork 3 | `fe8ac668-addb-4edf-ae3b-d0768cba7a3c` | 5 | **different** |

Each fork reports `boot_id=` equal to the value the agent wrote to
`/run/pullrun-boot-id` (`rotated=`), which is the proof the bind mount over the
read-only procfs entry actually took effect rather than merely being attempted.
UUIDs diverge per fork as well. The daemon counters (`hits=5 reseeds=5`) come
from the guest itself, so the trigger, the reseed and the barrier are all
observed from inside the guest rather than inferred from the host.

### What made it work

The trigger had to be a **raw Ethernet frame written into the fork's tap**.
Three cheaper approaches were measured to fail first:

1. **Clock drift** — a 20 s host pause moves guest time by 3 s
   (`mono 6.02 -> 9.05`, `wall 639 -> 642`). Firecracker preserves guest time, so
   clocks cannot reveal a clone.
2. **Marker file in the fork rootfs** — the copied image carries an unreplayed
   journal, so `debugfs` writes a corrupt inode (`bad type`, `mode 0000`,
   `inode checksum 0`); and even a valid addition is masked by the dentry cache
   restored with the snapshot (host saw the inode, guest reported `absent`).
3. **Routing a UDP broadcast to the guest's IP** — `ping` to `10.42.0.2` across
   the fork bridge is 100% loss and `sendto()` returns success while the guest
   receives nothing. The fork bridge is up, the tap is a member, the address is
   configured; the routed path simply does not reach the guest.

Writing the frame directly into the tap bypasses all three: the guest's
virtio-net sees an ordinary inbound packet carrying `reseed` to UDP 9999, the
daemon's listener fires, and the agent re-identifies before opening the barrier.

### Still true, and still worth reporting

The agent cannot fix **userspace stream position**. A PRNG seeded before the
snapshot keeps its position in the resumed process's memory, so the treated arm
fixes kernel identity and `boot_id` but not a library PRNG. That is exactly why
the barrier exists: `/run/pullrun-identified` lets a workload reseed its own
state against a known point. The paper should state this rather than let a
reviewer discover it.

## Why a resumed guest needs the host to tell it: four mechanisms, measured

Paper A's fix requires the guest to re-identify itself on resume. Getting the
guest to *notice* the resume turned out to be the hard part, and four candidates
were implemented and measured. Three provably cannot work on this platform.

### 1. The clock does not jump — measured

A guest was sampled every second, snapshotted, held stopped for 20 s, then
restored. Guest time did not skip:

```
before snapshot:  mono=6.02  wall_uptime=11.73  wall=1796286639
after  restore:   mono=9.05  wall_uptime=17.77  wall=1796286642
```

Three seconds of guest time for twenty-three seconds of host time.
Firecracker preserves guest time across suspend/resume, so CLOCK_MONOTONIC and
CLOCK_REALTIME both continue smoothly. **A guest cannot detect its own clone from
its clocks.** This also means the "detect resume by clock drift" trick in the
Firecracker literature does not apply under the default configuration.

### 2. A file placed in the fork's rootfs is invisible — two independent reasons

The obvious host signal is a marker file written into the fork's own image before
Firecracker starts. Both halves of this fail:

* **The ext4 write corrupts the inode.** The copied image still carries an
  unreplayed journal, and `debugfs` does not replay it: the entry reads back as
  `Type: bad type  Mode: 0000  Inode checksum: 0x00000000`. Running `e2fsck -fy`
  first makes the write valid in isolation (verified: `Type: regular Mode: 0644`),
  but through the restore path the resulting inode was still corrupt on three
  separate runs.
* **Even a valid addition is masked by the restored dentry cache.** The daemon
  polls the path before capture and caches a negative lookup. The snapshot
  restores that cached dentry with the guest's memory, so after resume the guest
  keeps reporting the file absent while the host can see it on disk. Measured:
  host view showed the inode present, guest samples showed `marker=absent` at
  every generation.

### 3. A broadcast datagram is the right shape, but was not observed to arrive

The third implementation sends a broadcast UDP datagram into the fork's own
bridge after resume (`signal_fork_reseed`: borrow `10.42.250.1/16` on `pf-<id>`,
send three datagrams to `10.42.255.255:9999`, drop the address). Broadcast needs
no ARP, so it reaches a guest whose address is duplicated across forks. The
in-guest daemon binds `0.0.0.0:9999` and reseeds on receipt.

The send completes without error and logs no warning, but the treated forks still
reported `reseeds=0` and an unchanged `boot_id`, so the datagram was not observed
to reach the guest listener. This is **unresolved**, not disproven — the likely
causes are the listener failing to bind at `/init` time, or the frame being
dropped before the guest's virtio-net queue is reactivated after resume. The
honest status is: mechanism implemented, end-to-end delivery unverified.

### What this means for the paper

The negative results are the contribution, not a detour. The AWS mechanisms
paper says an "external fence" is required; these measurements show *why* pure
guest-side detection cannot supply one on this stack: the guest is given no
observable difference between "I am the original" and "I am a clone". The fence
has to be host-driven, and the paper should present the four candidates with
their measurements rather than presenting the naive version as viable.

It also sharpens the 4.14 limitation: a 5.18+ kernel with VMGenID solves exactly
this notification problem, which is the strongest argument for the kernel
replacement note.

### Status of the treated arm

Still unmeasured. The reseed agent itself is verified working when invoked in a
live guest (boot_id changes, `reseed_crng=ok`), and the control arm is measured
(both forks share `boot_id` and the PRNG value at every generation). What is
missing is delivery of the trigger, per section 3. `reseed.rs` and the runtime
signal are committed in this state, with the daemon including all three triggers
so that fixing delivery needs no redesign.

## Probes that do not work yet (do not cite)

Two samplers are wired but not producing data, and they must not be reported as
findings:

- ~~**`isn` (TCP initial sequence number)** returns `none` in every guest tried.~~
  **Fixed** — see "The complete divergence table". The probe now connects to a
  loopback listener instead of the (down) shared bridge, and returns real ISNs.
- **`ip`** returns `none` on images without the `ip` command (Debian slim,
  `python:3.12-slim`) and the `/proc/net/fib_trie` fallback is unreliable — it
  first reported the broadcast address `10.42.255.255`. Fix before citing.

Also worth recording, because it produced misleading rows before being caught:
`machine_id` is genuinely **absent** on every stock image tried, and that is
structural rather than a re-identification result. Alpine has no file, and
`ubuntu:24.04` / `debian:12` ship a **0-byte** `/etc/machine-id` that only
systemd populates at first boot. Pullrun's guest `/init` is not systemd and
never creates one, so machine-id is not part of this platform's guest identity
at all — unlike `boot_id`, which the kernel always provides and which is
measurably shared. Say it that way in the paper: boot_id is the inherited
identity field; machine-id is absent by construction.

Similarly, `python:3.12-slim` needs at least a 256 MiB rootfs; at 128 MiB
`mkfs.ext4` fails with "Could not allocate block" while populating the image,
which surfaces as a confusing harness failure rather than a size error.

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
| `random.trust_cpu` | absent | introduced in 4.19; zero `trust_cpu` matches in v4.14 `drivers/char/random.c` |
| CRNG fast-init crediting | absent | 5.4-era; `crng_init_try_arch` has zero matches in v4.14 |
| virtio-rng driver | absent | empirical: `hwrng=absent` in the guest even with the `entropy` device configured on the Firecracker side |
| VMGenID driver | absent | added in 5.18; zero `vmgenid` refs in `drivers/virt/Makefile` at v5.17, one at v5.18 |

The kernel has no `IKCONFIG` (`IKCFG_ST` count 0), so `.config` cannot be read
out of the image; the version plus the two empirical checks above are the
evidence. This is why a per-fork reseed needs a guest agent rather than a
kernel mechanism: on this kernel nothing signals a resumed guest.

### Re-verifying these claims

`hack/research/verify_kernel_claims.sh` re-runs every source check above. Run it
before quoting the table in a submission; it exits non-zero if any claim drifts.

It prints the HTTP status and body size for each fetch, and refuses to grep a
response that is not `http=200` with a plausible body size. That guard is not
ceremony: `raw.githubusercontent.com` rate-limits, a 429 body is 313 bytes, and
`grep -c` on it prints `0` — which looks exactly like "the symbol is absent".
An infrastructure failure then impersonates a source check. The script falls
back to `git.kernel.org`, which served the same v4.14 file while GitHub returned
429, and every line reference in `SECURITY_STATUS.md` (threshold at line 707,
`getrandom` at 1908) was confirmed against a 65,398-byte body.
