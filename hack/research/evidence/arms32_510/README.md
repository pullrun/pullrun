# Equal-N three-arm experiment on 5.10.240 — 32/32/32

The 5.10 counterpart of `arms32/`: one memory snapshot
(`snap-18ee770f4e2c8dca1`), three arms of 32 sequential forks, parent
`38a706f7-6033-45b3-a0a7-7489e13e855b`.

Reproduce:
`python3 hack/research/analyze_arms.py 38a706f7-6033-45b3-a0a7-7489e13e855b hack/research/evidence arms32_510`

| Arm | Forks | Distinct `boot_id` | Inheriting | Distinct MAC | reseeds > 0 |
|---|---|---|---|---|---|
| control — no frame | 32 | **1** | **32** | 1 | 0 |
| sham — frame, agent inert | 32 | **1** | **32** | 1 | 0 |
| treated — frame, agent acts | 32 | **32** | **0** | **32** | **32** |

Identical to the 4.14 result. The fix evaluation therefore does not depend on the
kernel, matching the divergence measurement.

## This campaign found a real bug

The first 5.10 run gave `treated: 32 distinct MACs but 1 shared boot_id` — every
fork minted `58194c5a` — while the same configuration on 4.14 gave 32 distinct.
That divergence between kernels is what exposed the defect: the daemon rotated
`boot_id` from `/dev/urandom` **before** crediting entropy, so it read the CRNG
state the fork had inherited. On 4.14 `_extract_crng` XORs a fresh RDRAND value
per extraction, which perturbed the inherited stream enough that forks happened to
mint different ids; on 5.10 they did not. In-guest evidence, generation 6:

```
fork 1  boot_id=6b819728  urand=7d9f8d0f
fork 2  boot_id=6b819728  urand=310cb37a
fork 3  boot_id=6b819728  urand=6b1aa788
```

The post-reseed `urand` draws diverged correctly while `boot_id` did not, which
localised the ordering as the cause rather than the reseed.

Fixed by reseeding before minting identity and salting the id with the per-fork
resume spec, so uniqueness does not depend on the CRNG having been perturbed.
This table is the post-fix run.
