# USENIX Security '27 submission

`paper.tex` compiles against the **official** template
(`usenixsecurity2027_latex_templates.zip` from the CFP page), to **5 pages** of
body text — inside the 13-page limit.

## Build

```sh
tectonic -X compile paper.tex     # or: pdflatex + bibtex, three passes
```

Two stubs are present and are **build-environment workarounds, not content**:

* `microtype.sty` — the official `usenix.sty` loads
  `\usepackage[kerning,spacing]{microtype}`, whose kerning/spacing features
  require pdfTeX. Tectonic runs XeTeX, so the package is stubbed to accept the
  options and do nothing. With a pdfTeX toolchain (`pdflatex`) delete both stubs
  and the template behaves as intended.
* `breakurl.sty` — `breakurl` hooks a pdfTeX primitive (`\pdfpageattr` via
  `headerps@out`) that XeTeX does not provide. It only affects line breaking of
  long URLs in the bibliography.

Neither affects any measurement, the layout of the body, or any claim.

## What the paper claims, and on what basis

Every number in `paper.tex` traces to a committed measurement in
`hack/research/README.md`:

| Paper element | Source |
|---|---|
| Table 1 (12/8/8 forks, 1/1/8 distinct `boot_id`) | three-arm run on one snapshot, `snap-18ee684ed14cb2791` |
| Table 2 (matched generation 30, both generators identical) | released probe `attack/prng_daemon.py` |
| Clock result (3 s for a 20 s pause) | guest `CLOCK_MONOTONIC`/`CLOCK_REALTIME` trace |
| Dentry-cache result | host saw the inode, guest reported `absent` at every generation |
| Reseed correction | v4.14.174 `random.c` credit gate + `RNDRESEEDCRNG` handler |
| Forgery 4→0 | `demo.py`, victim reseeded |

## Known weaknesses, stated in the paper rather than hidden

* Fork-scale identity is N=12/8/8, not hundreds; a null of "1 distinct in 12"
  bounds the failure rate only loosely.
* The forgery demonstration is a model in one process, not two real forks.
* One host, one guest kernel; that kernel cannot bring up virtio DMA, so no
  packet-level result is confirmed end to end.
* TLS session tickets and TCP initial sequence numbers are not measured.

## Submission checklist (from the CFP)

- [x] USENIX LaTeX template, letter, two-column, 10pt
- [x] 5 pages body text (limit 13)
- [x] Anonymous (no authors/affiliations)
- [x] Open Science Appendix
- [x] Ethics section
- [ ] HotCRP abstract + title registration one week before the deadline
- [ ] AI-tool-use statement in the HotCRP form
