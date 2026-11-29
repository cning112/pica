---
status: accepted
---

# Production ready means the user journeys in the release checklist pass

Work organised around engineering items (decoding, speed, formats, CI) passed every check while `pica ~/Pictures` showed nothing. `docs/RELEASE.md` therefore lists what someone must be able to do, and a release needs every journey marked required for 1.0 to pass by being tried, not only by unit tests. 1.0 is a dependable photo viewer, on macOS first, for local folders and for the Apple Photos library, including HEIC: a Mac's pictures are often only there. This scope was confirmed on 2026-11-29.

## Considered options

- **Local folders only.** Smaller, but it shows nothing to someone whose pictures are in Apple Photos.
- **All three platforms at 1.0.** Windows and Linux pass tests in CI, but there is nowhere to try Windows by hand.

## Consequences

- A change to a journey updates the checklist in the same commit.
- Signing and notarisation are not part of 1.0: there is no Apple developer certificate.
- Photo information, thumbnails and crop handles are features still undecided for 1.0.
