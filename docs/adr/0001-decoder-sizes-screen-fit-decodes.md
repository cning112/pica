---
status: accepted
---

# The decoder sizes screen-fit decodes from a fit specification

A screen-fit decode needs the image's dimensions and its view geometry (crop and rotation) to pick a DCT scale. Computing that size in the app made the decode wait for the preview to reveal the dimensions, applied a cropped size to the whole image, and went stale after an edit. A screen-fit request therefore carries a **fit specification** (physical viewport, crop, rotation) instead of a pixel size: the decoder reads the header and derives the required long edge with one pure function in `pica-core`, and the prefetch planner uses the same function to decide whether a cached copy still covers the specification. Any change to the viewport or the view geometry re-plans; exposure and contrast do not.

## Considered options

- **A header-probe job before planning.** Keeps requests as a single number, but adds a round trip per image and a second cache of dimensions.
- **Reading headers on the UI thread.** Simple, but stalls input on slow or networked volumes.
- **Correcting the app-side size for crop and rotation.** Still waits for the preview.

## Consequences

- Preview and screen-fit decodes run in parallel, including for images never seen before.
- A neighbour's geometry comes from its sidecar (a queued write wins over disk), read during planning on the UI thread. The edit session already does this read for the current image.
- Two requests are interchangeable only when the geometry matches and the viewport is no smaller. Otherwise the newer replaces the older even if both would select the same DCT scale, so a resize can waste one decode.
- The required size stays 0.8 × the displayed long edge, allowing up to a 1.25× GPU upscale in exchange for a cheaper DCT step.
