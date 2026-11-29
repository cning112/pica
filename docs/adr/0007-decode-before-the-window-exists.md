---
status: accepted
---

# The first decode starts before the window exists

Measured on an M2 Max, creating the window takes about 225 ms of launch and GPU setup about 8 ms, yet the first decode (about 100 ms) waited for both. The decode service now starts and the first prefetch plan is submitted before the window is created, for the size the window is expected to have: its default logical size at the primary monitor's scale factor. Results queue as events and are uploaded once the renderer exists, when the plan is rebuilt for the real surface.

## Considered options

- **Start once the window exists.** No guess, but the decode then overlaps only the few milliseconds of GPU setup. This was chosen first and dropped after measuring.
- **Initialise the GPU or window on another thread.** Window and surface creation must stay on the main thread on macOS.

## Consequences

- A wrong guess (the window opens on a monitor with a different scale) costs one extra decode if the real size needs more pixels, and nothing if it needs fewer.
- Prefetch planning must not depend on the window or GPU objects.
