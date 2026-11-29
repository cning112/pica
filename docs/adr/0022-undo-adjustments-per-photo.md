---
status: accepted
---

# Undo steps through each photo's adjustments

Only "reset" took an adjustment back, and it took back all of them. The edit session now keeps an undo and a redo list for every photo edited since Pica started. A step is one thing a person did: a key press and its repeats, a button, or one drag of a slider. Undoing writes the sidecar like any other change. History is not saved: after quitting, the sidecar holds only the latest state.

## Considered options

- **Save history in the sidecar.** A format change for something rarely wanted a day later.
- **One history for the whole application.** Undo would silently change a photo that is no longer on screen.

## Consequences

- Undo covers adjustments only, not moving a file to the Trash.
