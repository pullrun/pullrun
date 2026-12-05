"""ECDSA signer that duplicates its nonce across snapshot forks.

This is the real-fork counterpart of `ecdsa_nonce.py`, which modelled the
snapshot with getstate/setstate in one process. Here the generator is seeded
ONCE, before capture, and the snapshot copies that stream position into every
fork. Each fork then resumes mid-stream and draws the *same* nonce for its own
message, so the two signatures share `r` and the signing key falls out
algebraically from the two public signatures alone.

Cooperative-fix arm: when the resume agent re-identifies this fork it writes
`/run/pullrun-identified`. A workload that watches for that file and reseeds its
own generator stops emitting shared nonces. That is the "barrier is disclosure,
not repair" claim, executed rather than asserted.
"""
import hashlib
import os
import random
import time

# --- secp256k1 ------------------------------------------------------------
P = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F
N = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141
A = 0
G = (
    0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798,
    0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8,
)

OUT = os.environ.get("ECDSA_OUT", "/ecdsa.txt")
BARRIER = "/run/pullrun-identified"


def inv(a, m):
    return pow(a, -1, m)


def p_add(p1, p2):
    if p1 is None:
        return p2
    if p2 is None:
        return p1
    x1, y1 = p1
    x2, y2 = p2
    if x1 == x2 and (y1 + y2) % P == 0:
        return None
    if p1 == p2:
        lam = (3 * x1 * x1 + A) * inv(2 * y1, P) % P
    else:
        lam = (y2 - y1) * inv(x2 - x1, P) % P
    x3 = (lam * lam - x1 - x2) % P
    return (x3, (lam * (x1 - x3) - y1) % P)


def p_mul(k, point):
    r = None
    add = point
    while k:
        if k & 1:
            r = p_add(r, add)
        add = p_add(add, add)
        k >>= 1
    return r


def digest(msg):
    return int.from_bytes(hashlib.sha256(msg).digest(), "big") % N


def sign(d, z, k):
    R = p_mul(k, G)
    r = R[0] % N
    s = inv(k, N) * (z + r * d) % N
    return r, s


def main():
    # Seeded ONCE, before the snapshot. Never re-seeded unless the barrier fires.
    prng = random.Random()
    prng.seed(os.urandom(32))
    d = prng.randrange(1, N)
    Q = p_mul(d, G)

    with open(OUT, "w") as f:
        f.write(f"# pubkey_x={Q[0]:064x} pubkey_y={Q[1]:064x}\n")
        f.flush()
        os.fsync(f.fileno())

    reseeded = False
    gen = 0
    while True:
        gen += 1
        # Cooperative fix: the agent opened the barrier, so this workload knows it
        # was cloned and re-derives its own stream.
        if not reseeded and os.path.exists(BARRIER):
            ent = os.urandom(32)
            prng.seed(ent)
            reseeded = True
            with open(OUT, "a") as f:
                # Log the entropy fingerprint so a run can be audited: if two
                # forks reseeded from identical bytes, the fix is not in effect
                # no matter that the barrier fired.
                f.write(
                    f"# reseeded_at_gen={gen} ent={hashlib.sha256(ent).hexdigest()[:16]}\n"
                )
                f.flush()
                os.fsync(f.fileno())

        k = prng.randrange(1, N)
        try:
            with open("/proc/sys/kernel/random/uuid") as u:
                uniq = u.read().strip().replace("-", "")
        except OSError:
            uniq = "0" * 32
        # Messages differ between forks because each fork's uuid differs, while the
        # nonce does not: that is exactly the condition the attack needs.
        msg = f"req-{gen}-{uniq}".encode()
        z = digest(msg)
        r, s = sign(d, z, k)
        with open(OUT, "a") as f:
            f.write(f"GEN {gen} r={r:064x} s={s:064x} msg={msg.hex()}\n")
            f.flush()
            os.fsync(f.fileno())
        time.sleep(1)


if __name__ == "__main__":
    main()
