#!/usr/bin/env bash
# Re-verify the kernel-source claims behind the guest-capability table.
#
# Every check records the HTTP status and body size BEFORE grepping. This is not
# ceremony: a rate-limited response is a short error body, and `grep -c` on it
# cheerfully prints 0, which looks exactly like "the symbol is absent". That is
# an infrastructure failure impersonating a source check. A result only counts
# when the fetch is 200 and the body is plausibly sized.
#
# Mirrors are tried in order because raw.githubusercontent.com rate-limits
# aggressively; git.kernel.org served the same file while GitHub returned 429.
set -uo pipefail
FAIL=0

fetch() {  # $1=url $2=out $3=min-bytes ; echoes "http=<code> bytes=<n>"
  local url="$1" out="$2" min="$3" code size attempt
  # Retry transient rate limits with backoff. Without this a 429 shows up as a
  # red check, which is correct but noisy: the gate must refuse the response, not
  # fail the run, when the limit is momentary.
  for attempt in 1 2 3; do
    code=$(curl -sL --max-time 45 -w "%{http_code}" -o "$out" "$url")
    size=$(wc -c < "$out" 2>/dev/null || echo 0)
    echo "http=$code bytes=$size${attempt:+ (attempt $attempt)}"
    if [[ "$code" == "200" && "$size" -ge "$min" ]]; then
      return 0
    fi
    [[ "$code" == "429" ]] || break
    sleep $((attempt * 5))
  done
  echo "  INVALID response (need http=200 and >=$min bytes) — not evidence" >&2
  return 1
}

check() {  # $1=label $2=file $3=pattern $4=expected-count [$5=grep flags]
  local got flags="${5:-}"
  if [[ -n "$flags" ]]; then got=$(grep -c $flags -- "$3" "$2"); else got=$(grep -c -- "$3" "$2"); fi
  if [[ "$got" == "$4" ]]; then
    printf '  OK   %-46s %s matches (want %s)\n' "$1" "$got" "$4"
  else
    printf '  FAIL %-46s %s matches (want %s)\n' "$1" "$got" "$4"; FAIL=1
  fi
}

echo "== v4.14 drivers/char/random.c"
R=/tmp/verify-rand-v414.c
if fetch "https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git/plain/drivers/char/random.c?h=v4.14" "$R" 50000; then
  check "crng_init_try_arch absent (5.4-era)"      "$R" crng_init_try_arch 0
  check "trust_cpu absent (introduced 4.19)"       "$R" trust_cpu 0
  check "RNDADDENTROPY present"                    "$R" RNDADDENTROPY 1
  check "reseed threshold crng_init<2 && >=128"    "$R" "crng_init < 2 && entropy_bits >= 128" 1
  check "getrandom syscall present"                "$R" "SYSCALL_DEFINE3(getrandom" 1
else FAIL=1; fi

echo "== drivers/virt/Makefile: VMGenID lands in 5.18"
for v in v5.17 v5.18; do
  M=/tmp/verify-mk-$v
  if fetch "https://raw.githubusercontent.com/torvalds/linux/$v/drivers/virt/Makefile" "$M" 100; then
    want=0; [[ "$v" == "v5.18" ]] && want=1
    check "$v vmgenid refs" "$M" vmgenid "$want" "-i"
  else FAIL=1; fi
done

echo
if [[ $FAIL -eq 0 ]]; then echo "ALL CLAIMS VERIFIED against real source"; else echo "SOME CHECKS FAILED OR WERE UNVERIFIABLE"; fi
exit $FAIL
