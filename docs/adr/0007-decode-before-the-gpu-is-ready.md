---
status: accepted
---

# The first decode starts before the GPU is ready

Creating the GPU adapter, device and pipelines is the slowest part of launch and needs nothing from the image, yet the first decode waited for it. As soon as the window exists, the decode service starts and the first prefetch plan is submitted using the window's physical size; results queue as events and are uploaded once the renderer exists.

## Considered options

- **Decode before creating the window.** Starts a little earlier but has to guess the viewport size and display scale.
- **Initialise the GPU on another thread.** Overlaps the same work with more moving parts, and surface creation must stay on the main thread on macOS.

## Consequences

- Prefetch planning must not depend on GPU objects; it takes the viewport size from the window until the surface exists.
