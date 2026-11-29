---
status: accepted
---

# Failed sidecar writes are reported, and the edits kept for the session

A sidecar write can fail on a read-only or removed volume, a full disk or a permissions problem, and logging alone would let someone believe their edits were saved. The writer keeps a failed edit stack as that image's pending value, so switching away and back still shows it, and passes the error to the edit session, which wakes the UI to display it. The next edit to the image writes again.

## Considered options

- **Fall back to a store in the application data directory.** Edits would survive a restart, but there would be two places an edit can live, with rules for which wins. Deferred until there is a library database.
- **Retry on a timer.** Most causes need the user to act, so retries mostly repeat the same error.

## Consequences

- Unsaved edits are lost when Pica quits; the on-screen message is the only warning.
