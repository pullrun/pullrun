# 5.10.240 campaign — cross-version control

24 forks restored sequentially from one snapshot of a `python:3.12-slim` guest
(512 MiB RAM, 512 MiB rootfs) running **Linux 5.10.240** — a kernel inside
Firecracker 1.18.0's supported range — instead of the 4.14.174 used everywhere
else in this work.

## Why this exists

The 4.14 guest cannot bring up virtio DMA on this host, which invited the
obvious reviewer question: *is the whole measurement an artifact of an ancient,
unsupported kernel?* This campaign answers it.

Reproduce: `python3 hack/research/analyze_n40.py hack/research/evidence/n24_510`

| Quantity | 4.14.174 (40 forks) | 5.10.240 (24 forks) |
|---|---|---|
| `boot_id` | 28/28 = 100% | **28/28 = 100%** |
| MT (userspace) | 28/28 = 100% | **28/28 = 100%** |
| SHA-256 DRBG (userspace) | 28/28 = 100% | **28/28 = 100%** |
| `uuid` (kernel) | 5/28 = 18% | **6/28 = 21%** |
| TCP ISN (kernel) | 5/28 = 18% | **5/28 = 18%** |

## What this means

**Upgrading the kernel does not fix fork duplication.** On a supported kernel,
with `random.trust_cpu=on` honoured, virtio-rng present, and the CRNG initialised
at t=0, the userspace regime is still 100% duplicated and the kernel regime still
agrees about a fifth of the time.

That is the point: snapshot inheritance is orthogonal to kernel version. The
snapshot copies the CRNG state and every process's userspace stream position; a
newer kernel neither knows it was cloned nor reseeds on that basis. The 4.14
results were not an artifact — they generalise.

This also independently confirms the mechanism claim in the paper: the partial
kernel divergence is `RDRAND` stirred in per extraction, which exists on both
kernels, so the rate is stable across them (18% vs 21%, 5/28 vs 6/28).

## Incidental benefit

5.10 fixes the virtio DMA defect, so the guest can now transmit (`ping` gateway
succeeds; 4.14 gave 100% loss). It does **not** rescue routed delivery to a fork:
with the agent active and a verified distinct fork IP (`10.42.47.224`), routed
ping is still total loss and the guest `rx_packets` counter does not move. The
routed-delivery negative result is about the fork-bridge topology, not the 4.14
virtio bug, and survives the upgrade.
