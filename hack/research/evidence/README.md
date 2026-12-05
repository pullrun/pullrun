# N=40 divergence campaign — raw dumps

40 forks restored sequentially from **one** memory snapshot of a
`python:3.12-slim` guest (512 MiB RAM, 512 MiB rootfs), sampled inside each fork.
Sequential restore keeps only one fork alive at a time, so the campaign needs one
fork's worth of store rather than N — the same measurement without the disk wall
that blocked the earlier attempt.

## Result

Reproduce with `python3 hack/research/analyze_n40.py hack/research/evidence/n40`:

| Quantity | Global distinct | Generations comparable | Identical across all 40 forks |
|---|---|---|---|
| `boot_id` | **1** | 28 | **28/28 = 100%** |
| MT (userspace) | 28 | 28 | **28/28 = 100%** |
| SHA-256 DRBG (userspace) | 28 | 28 | **28/28 = 100%** |
| `uuid` (kernel) | 897 | 28 | **5/28 = 18%** |
| TCP ISN (kernel) | 895 | 28 | **5/28 = 18%** |

Two independent userspace generators are identical in every comparable generation
across all forty forks; kernel-minted values agree in under a fifth of them.

## Second campaign (alpine, no Python)

An earlier identical campaign on `alpine:3.18` could not sample the userspace
values (`python3` is absent from the image), but confirms the kernel and identity
rows at the same scale: `boot_id` **30/30 generations identical**, `uuid`
**5/30 = 17%**.

## Why "generations comparable" is 28 and not 45

Each fork's sampler runs a fixed wall-clock budget, so forks reach slightly
different final generation numbers. The per-generation comparison uses only the
generations present in more than one fork — 28 of them — which is the correct
basis. A global distinct count over a variable number of draws per fork is not
comparable and is reported only for reconciliation.

## Files

`fork-N.txt` is one fork's raw sampler output: one `GEN i mt=.. drbg=.. boot_id=..
uuid=.. isn=..` line per second. Nothing is post-processed; the analyzer reads
these files directly.
