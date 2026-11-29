---
status: proposed
---

# Production ready means the user journeys in the release checklist pass

Work organised around engineering items (decoding, speed, formats, CI) passed every check while `pica ~/Pictures` showed nothing. `docs/RELEASE.md` therefore lists what someone must be able to do, and a release needs every journey marked required for 1.0 to pass by being tried, not only by unit tests. The proposed scope for 1.0 is a dependable viewer for local folders, on macOS first.

## Considered options

- **All three platforms at 1.0.** Windows and Linux pass tests in CI, but no window has been opened on either and there is nowhere to try them by hand yet.
- **Apple Photos, HEIC and a thumbnail library in 1.0.** Each is large. Whether any is required depends on where the owner's photos are, so they stay undecided in the checklist.

## Consequences

- A change to a journey updates the checklist in the same commit.
- This record stays proposed until the scope is confirmed.
