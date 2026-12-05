# Equal-N three-arm experiment — one snapshot, 32/32/32

One memory snapshot (`snap-18ee6ec5b7c5c5971`) restored sequentially into three
arms of **32 forks each**. Sequential restores keep only one fork alive at a
time, so the campaign needs one fork's storage rather than 96.

Parent `boot_id`: `ac450f63-db3a-4b96-9458-0da7b735d832`.

## Result

Reproduce with
`python3 hack/research/analyze_arms.py ac450f63-db3a-4b96-9458-0da7b735d832 hack/research/evidence`:

| Arm | Forks | Distinct `boot_id` | Inheriting parent | Distinct MAC | reseeds > 0 |
|---|---|---|---|---|---|
| control — no frame sent | 32 | **1** | **32** | 1 | 0 |
| sham — frame delivered, agent inert | 32 | **1** | **32** | 1 | 0 |
| treated — frame delivered, agent acts | 32 | **32** | **0** | **32** | **32** |

Control and sham are *identical*: delivering the signal changes nothing while the
agent is inert. Only the acting agent produces divergent identity. That is the
experiment that separates "the fork received traffic" from "the fork was
re-identified".

## Files

`<arm>/fork-N.txt` — that fork's final sampler line:
`GEN i boot_id=.. mac=.. reseeds=..`. Raw, unmodified.
