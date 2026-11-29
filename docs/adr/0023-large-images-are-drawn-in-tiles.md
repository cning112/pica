---
status: accepted
---

# Images larger than a GPU texture are drawn in tiles

A photo wider or taller than one texture can be (8192 pixels, as the device was requested) was shrunk before upload, so "actual pixels" showed less than the file holds. Such a photo is now split into tiles, each with a one-pixel border copied from its neighbours so that filtering leaves no seam, and each drawing only the pixels it owns. The device is also requested with the adapter's own texture limit, which keeps tiling rare. The self-test renders with tiny tiles and requires the result to match a single texture exactly.

## Considered options

- **Only raise the device limit.** One line, but a panorama can exceed 16384, and software renderers stop at 8192.
- **Upload just the visible region at full size.** Least memory, but every pan would wait for an upload.

## Consequences

- Decodes over 120 megapixels are still refused (ADR-0003), so the largest photos show at screen size only.
- A very large photo can use more than the texture budget while it is on screen.
