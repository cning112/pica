---
status: accepted
---

# A failing decode costs one image, not the viewer

Photo folders contain truncated, corrupt and absurdly large files. Each decode job runs inside `catch_unwind`, so a decoder panic becomes an ordinary error for that file and the worker carries on; without this the worker thread dies and the file's queue slot is never released. Allocation failures cannot be caught, so size is refused up front: no stored image above 250 megapixels (progressive JPEG needs coefficient buffers for the whole image even when scaled) and no decoded frame above 120 megapixels.

## Considered options

- **A separate decoder process.** Also survives crashes and memory exhaustion, but needs frames of hundreds of megabytes shipped between processes. Worth revisiting if a decoder with unsafe or C code is added.
- **Respawning dead workers.** Restores throughput but leaves the failed request wedged and reports nothing.

## Consequences

- Release builds must keep `panic = "unwind"`.
- Decoders must not share locks or other state that a panic could leave poisoned.
- Images between the two limits can be viewed at screen size but not zoomed to 1:1.
