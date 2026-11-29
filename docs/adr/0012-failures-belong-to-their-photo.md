---
status: accepted
---

# A decode failure belongs to its photo

Decoding runs ahead of the viewer, so reporting each failure as it arrived put a neighbour's error over a good photo, and moving to the broken file showed "Loading…" while it was decoded and failed again. Failures are now recorded against the file and shown, as a persistent message naming the file and the reason, only while that photo is on screen. A file recorded as failed is not requested again until its folder is reloaded. A failed preview is ignored, since the screen-size decode that follows decides; a failed full-size decode leaves the screen-size image up and says it cannot be shown at 1:1.

## Consequences

- A file fixed on disk shows its old failure until the folder is rescanned.
