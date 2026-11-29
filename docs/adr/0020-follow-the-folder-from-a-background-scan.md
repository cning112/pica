---
status: accepted
---

# Scan folders in the background and follow their changes

Folders were read once, on the window's thread: new files, Pica's own exports included, appeared only after reopening, and a large or slow folder froze the window. Scans now run on their own thread. The open folder is watched with `notify` and rescanned shortly after a change that could affect its photos, and also when the window regains focus, because network volumes report no events. A rescan keeps the current photo on screen; a file whose size or modification time changed gets a new identifier, which discards everything cached for it. Opening a single file shows it at once, before its folder has been listed.

## Considered options

- **Poll on a timer.** No dependency, but walking a large tree every few seconds undoes the idle behaviour of ADR-0014.
- **Rescan on focus only.** Misses exports and downloads that arrive while Pica is in front.
- **A SQLite index (the library plan).** Worth it for thumbnails and search, neither of which exists yet.

## Consequences

- Watching a tree on Linux can run out of inotify watches; Pica then logs it and relies on focus.
- Changes inside the Apple Photos library appear after reopening it.
