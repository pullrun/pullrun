# Userspace boundary, measured on 5.10 in BOTH arms

The arms campaigns sampled only `boot_id`, MAC and the reseed counter, so the
paper's claim that userspace stream position stays identical "in every arm" was
carried over from the 4.14 run. This measures it on 5.10 with the PRNG sampler
running, in both arms.

3 forks per arm, one snapshot each, `python:3.12-slim` guest on Linux 5.10.240.

Reproduce: `python3 hack/research/analyze_n40.py hack/research/evidence/ub510/<arm>`

| Arm | `boot_id` identical | MT identical | DRBG identical |
|---|---|---|---|
| control (no frame) | **31/31 = 100%** | **31/31 = 100%** | **31/31 = 100%** |
| treated (agent acts) | **4/31 = 13%** | **31/31 = 100%** | **31/31 = 100%** |

## What this establishes

The agent does exactly what the paper says it does, and nothing more. In the
treated arm `boot_id` stops being shared (100% -> 13%; the 13% are generations
sampled before the agent fired), while **both** userspace generators remain
identical in every comparable generation in **both** arms.

That is the boundary claim measured rather than asserted: kernel-minted identity
is repairable from outside the workload, and userspace stream position is not
reachable by that repair at all. It reproduces on 5.10 as it did on 4.14.

`uuid` and `isn` are zero here because the sampler in this run emitted only
`boot_id`/`reseeds` alongside the PRNG draws; the kernel-quantity measurement is
in `n24_510`.

## A note on the 13%

The treated figure is not "the agent sometimes fails". Generations are sampled
once per second from process start, and the resume signal arrives a few seconds
after restore, so the early generations are necessarily pre-reseed and still show
the inherited id. The control arm, which never receives a signal, stays at 100%.
