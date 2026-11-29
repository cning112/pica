---
status: accepted
---

# Decodes share a budget of pixels

Formats that cannot shrink while decoding need the whole picture in memory, and up to six workers could each hold one: stepping through 100-megapixel PNGs peaked near 3.8 GB. Every decode of a file now first reserves its stored pixel count from a shared budget of 160 million, waiting while others hold it. One photo larger than the budget is let through alone. Waiting follows arrival order, so a large photo cannot be overtaken for ever, and a cancelled decode leaves the queue.

## Considered options

- **Fewer workers.** Slows ordinary photos, of which six fit in the budget, to protect against rare large ones.
- **Stop prefetching large files.** Needs their size before they are queued, and one export plus one view would still overlap.
- **A budget in bytes.** More exact, but each decoder would have to predict its own overhead.

## Consequences

- Neighbours of a very large photo are prepared one at a time.
- The caches (512 MB decoded, 256 MB textures) are separate from this.
