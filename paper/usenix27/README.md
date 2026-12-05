# USENIX Security '27 submission

`paper.tex` → **6 pages** body text (limit 13), official 2027 template, 11
references all resolved, zero overfull boxes.

## Every number traces to committed evidence

| Paper claim | Evidence |
|---|---|
| 40 forks, `boot_id` 28/28 identical | `hack/research/evidence/n40/` (40 raw dumps) |
| Userspace MT + DRBG 28/28 identical | same |
| `uuid` 5/28, ISN 5/28 (18%) | same |
| alpine: `boot_id` 30/30, `uuid` 5/30 | second campaign, recorded in `hack/research/README.md` |
| Arms 32/32/32 → 1 / 1 / 32 distinct | `hack/research/evidence/arms32/` (96 raw dumps) |
| ECDSA key recovery | `hack/research/attack/ecdsa_nonce.py` |
| 5.10 cross-version divergence (24 forks) | `hack/research/evidence/n24_510/` |
| 5.10 arms 32/32/32 (same as 4.14) | `hack/research/evidence/arms32_510/` |

Recompute any figure yourself:

```sh
python3 hack/research/analyze_n40.py  hack/research/evidence/n40
python3 hack/research/analyze_arms.py ac450f63-db3a-4b96-9458-0da7b735d832 hack/research/evidence arms32
python3 hack/research/analyze_arms.py 38a706f7-6033-45b3-a0a7-7489e13e855b hack/research/evidence arms32_510
```

## Build

```sh
tectonic -X compile --keep-intermediates paper.tex   # or pdflatex + bibtex
```

Note: `--keep-intermediates` matters. Without it Tectonic treats an unchanged
`.bbl` as a skipped intermediate and can leave the bibliography unbuilt; the
`.bbl` is generated correctly either way once BibTeX has run once.

Two `.sty` stubs (`microtype`, `breakurl`) are XeTeX/Tectonic build
workarounds, not content — `microtype`'s kerning/spacing features and
`breakurl`'s pdfTeX primitive are unavailable outside pdfTeX. With `pdflatex`,
delete both.

## What changed from the previous draft

The previous draft claimed an N=40 campaign that did not exist (it was 4 forks ×
40 generations), arms on one snapshot that were actually two snapshots, and a
forgery demo described as running in live forks. All three are now true or
explicitly labelled:

- **N=40 is real**: forty forks, one snapshot, sequential restore, raw dumps committed.
- **Arms are real and equal-N**: 32/32/32 on one snapshot, plus a *sham* arm that
  was not in the earlier draft at all.
- **The ECDSA break is new** and is the paper's security result: key recovery from
  two signatures, no guest access, prevented by the barrier.
- The userspace probe is the corrected pre-snapshot one, not the tautology.
- Limitations state plainly that the ECDSA demo models rather than forks live.

## Known weaknesses (stated in the paper, not hidden)

- One host class, one hypervisor version, single snapshot per campaign.
- No networked result validated end to end. Routed delivery to a fork fails on
  **both** 4.14 and 5.10, so the tap frame remains the only channel exercised;
  egress and peer-to-peer are unmeasured.
- The 5.10 divergence campaign is 24 forks (the 4.14 one is 40); the three-arm
  evaluation is repeated on 5.10 at 32/32/32 and matches.
- No TLS session tickets; TCP ISN is kernel-derived, not captured from real
  handshakes.

## Still required before 26 Jan 2027

- [ ] HotCRP title/abstract registration one week prior
- [ ] AI-tool-use statement in the HotCRP form
- [ ] Anonymous artifact link (repo is public and not anonymised)
