---
status: accepted
---

# A lost GPU device is rebuilt

A graphics driver can reset, and a GPU can be removed. `wgpu` then reports the device as lost, and anything uploaded to it is gone; Pica did not listen, and its default handler ends the process on later errors. Pica now treats loss as expected: it discards everything made from the device, including the surface and the interface renderer, creates it again, and uploads from the decoded images it still holds. Edits and the place in the folder are untouched. Other graphics errors are logged and shown, not fatal. After repeated failures to rebuild, Pica reports why and closes.

## Considered options

- **Restart the process.** Simple and thorough, but loses the zoom, history and caches, and could loop.
- **Close with a message.** Honest, but a driver update should not close a viewer.

## Consequences

- Each device has a generation number, so a late report from a replaced one is ignored.
- A smoke command destroys the device, which is how this is tested; a real driver reset has not been tried.
