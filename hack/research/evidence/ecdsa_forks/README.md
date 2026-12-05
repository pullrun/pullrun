# ECDSA nonce reuse across two REAL forks

The modelled link is gone. This runs the attack against live Firecracker forks
rather than modelling the snapshot with `getstate`/`setstate` in one process.

A signer seeds a PRNG **once, before capture**, and thereafter signs one message
per second, drawing its ECDSA nonce from that generator. Each message embeds the
fork's own `/proc/sys/kernel/random/uuid`, so the two forks sign *different*
messages. The snapshot copies the stream position, so they sign those different
messages with the **same** nonce. Two signatures with equal `r` and distinct `r`-independent
`z` leak the key:

```
k = (z1 - z2) / (s1 - s2) mod n
d = (s1*k - z1) / r mod n
```

## Result (Linux 5.10.240 guest, 2 live forks per arm)

| Arm | Shared nonce + distinct message | Key recovered |
|---|---|---|
| control — no signal | **17 generations** | **SUCCESS**, matches pubkey |
| treated — agent reseeds first | **0** | FAILED (safe) |

Reproduce from the committed raw files:

```sh
python3 hack/research/attack/recover_cross_fork.py \
  hack/research/evidence/ecdsa_forks/fork-1.txt \
  hack/research/evidence/ecdsa_forks/fork-2.txt          # control -> KEY_COMPROMISED

python3 hack/research/attack/recover_cross_fork.py \
  hack/research/evidence/ecdsa_forks/treated/fork-1.txt \
  hack/research/evidence/ecdsa_forks/treated/fork-2.txt  # treated -> safe
```

Control recovered `d = 3afb7ee4800a42f9e5df6b6bd9be0a09002aaf010ab9df4664dedeb8ece25f07`
and it reproduces the signing key's public point.

## A race that had to be eliminated before the result was trustworthy

The first treated run reported **KEY_COMPROMISED**, which was wrong. Both forks
reseeded at generation 11 — but the signer reseeded from `/dev/urandom` a few
seconds after restore, *before* the agent had reseeded the guest CRNG, so both
forks drew **identical bytes** and went on sharing nonces. The barrier had fired;
the CSPRNG underneath it was still duplicated.

The run is now auditable: the signer logs a fingerprint of the entropy it
reseeded from, so a doomed run is visible rather than silently flattering:

```
treated, doomed : both forks # reseeded_at_gen=11 ent=<same>
treated, valid  : fork1 ent=aaaad96047238024  fork2 ent=5a6e39ad8b60c7f6
```

In the valid run the only shared nonces are generations 1–10, which are the
parent's pre-snapshot lines present in both images — identical `r`, `s` **and**
message, so they are not exploitable (nothing to subtract). Zero duplicates after
the reseed.

This matters for the paper's argument: the barrier is *disclosure*, not repair.
A workload that reseeds from a CSPRNG which was itself inherited gains nothing —
the fix depends on the kernel-side reseed actually landing first. Once it does,
the attack fails outright.
