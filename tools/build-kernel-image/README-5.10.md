# Building a supported 5.10 guest kernel for Firecracker

Firecracker 1.18.0's `docs/kernel-policy.md` lists **v5.10** as the supported guest
kernel. Our measurements ran on 4.14.174 (2021), which is far outside that window
and, on this host, **cannot bring up virtio DMA at all**:

```
virtio-mmio virtio-mmio.0: Failed to enable 64-bit or 32-bit DMA. Trying to continue...
```

The block device survives, so the guest boots and the workload runs, but the guest
transmits nothing: `tcpdump` on the bridge counts zero packets, guest `eth0`
counters stay at 9 rx / 6 tx after five TCP attempts, and `ip neigh` is empty.

## What works

```sh
curl -sLO https://cdn.kernel.org/pub/linux/kernel/v5.x/linux-5.10.240.tar.xz
tar xf linux-5.10.240.tar.xz && cd linux-5.10.240

# Use Firecracker's OWN CI config. Do NOT use x86_64_defconfig.
curl -sL -o .config \
  https://raw.githubusercontent.com/firecracker-microvm/firecracker/main/resources/guest_configs/microvm-kernel-ci-x86_64-5.10.config
make olddefconfig
make -j4 vmlinux        # no modules; Firecracker boots a bare vmlinux
```

Result: 38 MB `vmlinux`, builds in ~8 min on 4 cores, boots on Firecracker 1.18.0.

## Why not `x86_64_defconfig`

`defconfig` hangs. It assumes a reference timer Firecracker does not provide:

```
tsc: Unable to calibrate against PIT
tsc: No reference (HPET/PMTIMER) available
tsc: Marking TSC unstable due to could not calculate TSC khz
<no further output; guest never reaches init>
```

The official CI config carries the timer, APIC and virtio choices a microVM
actually needs. There is also a `microvm-kernel-ci-x86_64-5.10-no-acpi.config`
variant; we did not need it.

## What changes on 5.10 (measured)

| Property | 4.14.174 | 5.10.240 |
|---|---|---|
| virtio DMA | `Failed to enable 64-bit or 32-bit DMA` | registers cleanly |
| `/dev/hwrng` | absent | **present** |
| CRNG at boot | needs injected entropy | **`crng init done` at t=0** |
| `random.trust_cpu=on` | not available in 4.14 | honored |
| `entropy_avail` | — | 256 |
| ping gateway from guest | **100% loss** | **OK** |
| egress to `1.1.1.1:443` | fails | fails (host NAT, not guest) |

So the 4.14 networking failure was a **guest-kernel defect, not a platform
limitation**. That distinction matters for any claim about what a fork can reach.

## What does NOT change (important)

Routed delivery to a fork **still fails on 5.10**, with a fully working network
stack. Measured with the agent active so the fork has a distinct address:

```
fork ip=10.42.47.224   (agent readback: net_ip=ok)
routed ping #1: LOSS
routed ping #2: LOSS
routed udp: sent (sendto returns success)
guest rx_packets: 30 -> 30   (nothing arrived)
```

The "routed delivery fails on fork bridges" result is therefore about the
topology, not about the 4.14 virtio defect, and it survives the kernel upgrade.
The raw tap frame remains the working channel.

## Using it

```sh
pullrun-runtime ... --vm-kernel ~/.pullrun/kernels/vmlinux-fc510
```

Both kernels are installed side by side (`vmlinux-firecracker` = 4.14.174,
`vmlinux-fc510` = 5.10.240), so a campaign can be run against either.
