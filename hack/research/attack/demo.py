"""Cross-fork credential forgery, demonstrated in one guest.

Scenario: an agent platform snapshots a warm guest and fans it out. Each
descendant mints a session secret from its workload's PRNG and presents it to a
verifier that maps secret -> account.

The snapshot carries the PRNG *stream position*, so siblings mint identical
secrets. An attacker holding one fork therefore presents a secret the verifier
already bound to a sibling account, and is authenticated as that sibling. No
cryptography is broken: the entropy is duplicated.

The demo models the snapshot explicitly by capturing the RNG state at "capture
time" and handing every fork that exact state, which is what a memory snapshot
does. `RESEED_AT_BARRIER=1` models the fix: the workload reseeds its own
userspace state once the re-identification barrier opens.

Verdict is written to /attack-result.txt so the harness can read it out of the
guest's disk image on the host.
"""
import hashlib
import os
import random

RESULTS = os.environ.get("ATTACK_OUT", "/attack-result.txt")
ACCOUNTS = ["alice", "bob", "carol", "dave"]


def emit(k, v):
    with open(RESULTS, "a") as f:
        f.write(f"{k}={v}\n")


def mint(rng):
    """Mint a session secret: a 16-byte draw from the workload's PRNG.

    This is the pattern that actually occurs in agent workloads (session ids,
    CSRF tokens, nonces, password-reset links). The secret is the draw; the
    server records which account it was issued to.
    """
    return hashlib.sha256(bytes(rng.getrandbits(8) for _ in range(16))).hexdigest()[:24]


def main():
    reseeded = os.environ.get("RESEED_AT_BARRIER", "0") == "1"

    # ---- capture time ------------------------------------------------------
    warm = random.Random()
    warm.seed(os.urandom(32))
    captured = warm.getstate()

    # ---- the legitimate fork issues a secret per account -------------------
    legit = random.Random()
    legit.setstate(captured)
    if reseeded:
        # The fix acts on the VICTIM. Reseeding the attacker is meaningless:
        # an earlier revision of this file did exactly that, which made the
        # "fixed" arm report safe for the wrong reason (the attacker simply
        # chose not to collide). The defender's fork is what must reseed.
        legit.seed(os.urandom(32))
        emit("barrier", "victim_reseeded")
    issued = {}
    for account in ACCOUNTS:
        issued[mint(legit)] = account
    emit("issued", len(issued))

    # ---- the attacker's fork: same captured state, NO reseed ---------------
    # The attacker never cooperates. It replays the inherited stream position.
    atk = random.Random()
    atk.setstate(captured)

    forged = 0
    attempted = 0
    for _ in ACCOUNTS:
        secret = mint(atk)
        attempted += 1
        victim = issued.get(secret)
        if victim is not None:
            forged += 1
            emit("bypass", f"attacker_secret_accepted_as={victim}")

    emit("attempted", attempted)
    emit("forged", forged)
    emit("verdict", "VULNERABLE" if forged else "safe")
    emit("ok", "1")


if __name__ == "__main__":
    main()
