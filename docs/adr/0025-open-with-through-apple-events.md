---
status: accepted
---

# Finder opens files in Pica through the open-documents Apple event

Double-clicking cannot choose Pica without it, and `winit` 0.30 delivers no open-file event (it owns the application delegate). `pica-apple` registers its own handler for the open-documents Apple event while the application is about to finish launching, which is when AppKit lets a handler replace its own. Paths arrive in the app as ordinary open requests; of several, the first is opened, in its folder. `Pica.app` declares the image types it reads, and folders, as an alternative viewer, so it never takes over a default. This supersedes the "no document types" part of ADR-0016.

## Considered options

- **Add `application:openURLs:` to `winit`'s delegate class at run time.** Depends on a private class name and on when AppKit asks what the delegate can do.
- **Wait for `winit` 0.31.** It stops owning the delegate, but is not released.

## Consequences

- The handler can be removed once `winit` lets the application provide the delegate.
- macOS chooses which apps to offer in "Open With" from the installed bundle, so the app needs to be in a place Launch Services indexes, such as Applications.
