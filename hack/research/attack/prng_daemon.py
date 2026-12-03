"""Persistent userspace PRNG sampler, seeded ONCE before the snapshot.

The point of this file is that it must NOT re-seed per sample. A probe that seeds
with a constant inside a fresh process at sample time measures its own constant
(that was a real bug in an earlier revision of the harness). Here the generator is
seeded from the kernel CSPRNG once, at guest start - before capture - and then
emits the *next* draw each tick. A snapshot copies that stream position, so forks
resuming mid-stream are expected to emit identical draws at the same generation;
anything else means the state was not inherited.

Two independent generators are run so the claim does not rest on one library:
  mt   - CPython's random.Random (Mersenne Twister)
  drbg - a SHA-256 counter DRBG built on hashlib (no third-party deps)
"""
import hashlib
import os
import random
import sys
import time

OUT = os.environ.get("PRNG_OUT", "/prng.txt")


def main():
    # Seeded ONCE, here, before the snapshot. Never re-seeded.
    mt = random.Random()
    mt.seed(os.urandom(32))
    drbg_key = os.urandom(32)
    drbg_counter = 0

    gen = 0
    # Announce readiness after the first draw so the sampler never races the
    # seed. Without this the parent's early generations read "none" and the
    # matched-generation comparison silently loses its pre-snapshot half.
    while True:
        gen += 1
        mt_draw = mt.getrandbits(64)
        block = hashlib.sha256(drbg_key + drbg_counter.to_bytes(8, "big")).digest()
        drbg_counter += 1
        with open(OUT, "a") as f:
            f.write(f"PGEN {gen} mt={mt_draw:016x} drbg={block.hex()[:16]}\n")
            f.flush()
            os.fsync(f.fileno())
        if gen == 1:
            with open(OUT + ".ready", "w") as f:
                f.write("1\n")
        time.sleep(1)


if __name__ == "__main__":
    main()
