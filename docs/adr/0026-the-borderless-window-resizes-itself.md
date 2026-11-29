---
status: accepted
---

# The borderless window handles its own edges

Pica draws no system title bar or frame (§5.6 of the architecture), so on Windows and Linux there is nothing to take hold of to resize it. A press within a few pixels of an edge now starts a system resize with `winit`'s `drag_resize_window`, with the matching cursor shown while the pointer is there, and a double-click on the title strip maximises or restores. macOS already resizes borderless windows at their edges and reports the request as unsupported, which is ignored.

## Considered options

- **Use system decorations on Windows and Linux.** Reliable, but a second look to design and test, and two title bars' worth of height.
- **A resize grip in one corner.** Easier to find nothing else by, and unlike any other window.

## Consequences

- No snap-layout menu on the maximise button on Windows, because there is no such button.
- Windows remains untried by hand.
