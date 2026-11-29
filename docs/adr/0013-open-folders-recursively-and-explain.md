---
status: accepted
---

# Opening a folder includes its subfolders, and says what it left out

Pictures folders keep photos in subfolders, so listing only direct files showed nothing. Opening a folder now gathers photos from the whole tree, ordered folder by folder; opening a single photo still browses just its own folder. The walk skips hidden entries, symlinked folders and photo library packages, stops after 8 levels or 100,000 entries, and reports what it skipped (HEIC, AVIF and RAW files, libraries, unreadable folders) so that an empty or partial result explains itself. Folders and photos can also be chosen with the system dialog, through the `rfd` crate.

## Considered options

- **Recurse only when a folder has no direct photos.** One stray image at the top would hide everything beneath it.
- **A folder tree or thumbnail grid.** The better way to browse a library, but it needs the index that is not built yet.
- **A hand-written dialog.** Native panels carry the permissions, places and keyboard behaviour people expect; writing one means platform code or a poor copy.

## Consequences

- The scan runs on the UI thread; the entry limit bounds the pause at roughly a second.
- A very large tree is only partly listed, and Pica says so.
