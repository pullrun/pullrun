#!/usr/bin/env bash
# Run the cross-fork forgery demo inside a live fork and report the verdict.
#
# Wiring: the demo runs after the daemon's re-identification barrier. With
# RESEED_AT_BARRIER=1 the workload reseeds its userspace PRNG against
# /run/pullrun-identified, which is the contract the barrier exists to offer.
set -uo pipefail
PROBE="$1"
MODE="${2:-control}"
if [[ "$MODE" == "fixed" ]]; then export RESEED_AT_BARRIER=1; fi
b64=$(base64 -w0 "$PROBE")
echo "$b64" | base64 -d >/tmp/demo.py
# Wait for the barrier when the daemon is present, then run.
for _ in $(seq 1 60); do [ -f /run/pullrun-identified ] && break; sleep 0.2; done
ATTACK_OUT=/attack-result.txt python3 /tmp/demo.py
sync
