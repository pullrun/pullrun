"""ECDSA nonce reuse across forks: private-key recovery from public outputs.

The reset-randomness literature (Ristenpart & Yilek, NDSS 2010) names repeated
signing nonces as a key-disclosure channel. This file demonstrates it end to end
with pure big-integer arithmetic, no third-party libraries, so it runs unmodified
in the guest.

The scenario mirrors the paper's threat model exactly: a warm workload seeds a
PRNG before the snapshot, then signs requests. Two forks resume from the same
stream position, so both draw the SAME nonce k for DIFFERENT messages. From the
two signatures alone -- no guest access, no memory read -- the private key falls
out algebraically:

    k = (z1 - z2) / (s1 - s2)   mod n
    d = (s1 * k - z1) / r       mod n

`--reseed` models the fix: the fork reseeds its own stream at the barrier, the
nonces differ, and recovery fails.
"""
import hashlib
import os
import sys

# --- secp256k1 parameters -------------------------------------------------
P = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F
N = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141
A = 0
B = 7
GX = 0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798
GY = 0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8
G = (GX, GY)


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
    y3 = (lam * (x1 - x3) - y1) % P
    return (x3, y3)


def p_mul(k, point):
    result = None
    addend = point
    while k:
        if k & 1:
            result = p_add(result, addend)
        addend = p_add(addend, addend)
        k >>= 1
    return result


def digest(msg: bytes) -> int:
    return int.from_bytes(hashlib.sha256(msg).digest(), "big") % N


def sign(d, z, k):
    """ECDSA sign with an explicit nonce, so duplication can be modelled."""
    R = p_mul(k, G)
    r = R[0] % N
    s = inv(k, N) * (z + r * d) % N
    return r, s


def recover(z1, r1, s1, z2, r2, s2):
    """Recover the private key from two signatures sharing a nonce."""
    if r1 != r2:
        return None
    k = (z1 - z2) * inv(s1 - s2, N) % N
    d = (s1 * k - z1) * inv(r1, N) % N
    return d


def main():
    reseed = "--reseed" in sys.argv

    # A warm workload: one key, one PRNG seeded before the snapshot.
    import random
    prng = random.Random()
    prng.seed(os.urandom(32))
    d = prng.randrange(1, N)
    Q = p_mul(d, G)

    # The snapshot is taken here: this is the stream position every fork inherits.
    captured = prng.getstate()

    m1, m2 = b"transfer:100:to=alice", b"transfer:900:to=mallory"

    # Fork A: resumes the captured position and signs message 1.
    fork_a = random.Random()
    fork_a.setstate(captured)
    k_a = fork_a.randrange(1, N)

    # Fork B: resumes the SAME captured position and signs message 2.
    fork_b = random.Random()
    fork_b.setstate(captured)
    if reseed:
        # The fix: this fork reseeds its own stream at the barrier, so it does
        # not reuse the inherited position.
        fork_b.seed(os.urandom(32))
    k_b = fork_b.randrange(1, N)

    z1, z2 = digest(m1), digest(m2)
    r1, s1 = sign(d, z1, k_a)
    r2, s2 = sign(d, z2, k_b)

    print(f"reseed={int(reseed)}")
    print(f"pubkey_x={Q[0]:064x}")
    print(f"nonces_identical={int(k_a == k_b)}")
    print(f"r1_matches_r2={int(r1 == r2)}")

    rec = recover(z1, r1, s1, z2, r2, s2) if r1 == r2 else None
    if rec is not None and rec == d:
        print("recovered_key=SUCCESS")
        print(f"privkey_matches={int(rec == d)}")
        print("verdict=KEY_COMPROMISED")
    else:
        print("recovered_key=FAILED")
        print("verdict=safe")


if __name__ == "__main__":
    main()
