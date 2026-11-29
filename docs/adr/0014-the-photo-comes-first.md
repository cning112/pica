---
status: accepted
---

# Controls get out of the way of the photo

A permanent title bar, adjustment panel, shortcut strip and developer readouts covered the picture. The title bar and adjustment panel now appear when the pointer moves or an edit is made, and fade out after 2.5 seconds of stillness unless the pointer is on them. They stay while nothing is open, so the window can always be closed. Shortcuts move to a sheet opened with `?`; decode time and cache figures appear only with `PICA_DEBUG=1`. Esc backs out one step at a time (shortcut sheet, then full screen, then quit), and full screen also answers to Ctrl+Cmd+F, since macOS takes F11 for itself.

## Considered options

- **Shrink the photo to the space between the panels.** Nothing is ever covered, but the picture is permanently smaller and the decode size would depend on panel layout.
- **A key that hides everything.** Leaves the cluttered view as the default and has to be discovered.
- **Esc never quits.** Safer, but quitting with Esc is established behaviour here and in other viewers.

## Consequences

- Controls are not discoverable while the pointer is still, so the title bar carries a `?` button.
- The event loop wakes once to hide the controls.
