---
status: accepted
---

# Removing a photo means moving it to the system trash

Pica can move the current file to the system trash and show it in the file manager. The photo's sidecar goes with it, after any pending edit has been written, so restoring both restores the work. Nothing is ever deleted outright, so there is no confirmation. Library pictures and anything inside a photo library package are refused: only their owning application may remove them. The `trash` crate does the move; on macOS it uses `NSFileManager`, which needs no permission to control Finder.

## Considered options

- **Delete with a confirmation dialog.** One mistaken Return loses the file.
- **Ask Finder to trash it (AppleScript).** Gives Finder's "Put Back", but raises an automation permission prompt.

## Consequences

- macOS offers no "Put Back" for these items; they are dragged out of the Trash.
- Volumes without a trash report an error and the file stays.
