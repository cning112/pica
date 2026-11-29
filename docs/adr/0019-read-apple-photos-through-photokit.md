---
status: accepted
---

# Read Apple Photos through PhotoKit, never write to it

Pica reads the system photo library with PhotoKit: all pictures, oldest first, opening on the newest. It shows each as Photos shows it, with edits made there applied. Screen-size pictures are requested at that size, so a copy already on disk is used when it is large enough; full size is requested only for 1:1 and export, downloading from iCloud if needed. Pica asks for access the first time the library is opened, and only when running as `Pica.app`, which carries the usage description macOS requires.

## Considered options

- **Read `Photos.sqlite` and the originals directly.** Needs Full Disk Access, depends on an undocumented schema that changes between macOS releases, and cannot fetch pictures kept only in iCloud.
- **Ask people to export from Photos.** No code, but it is the workaround this replaces.

## Consequences

- Run from a terminal or `cargo run`, Pica explains that the library needs the app: macOS ends a process that asks without the description.
- The app is signed ad hoc, so macOS may ask again after an update.
- Albums, favourites and videos are not shown.
- Only the system photo library can be opened; PhotoKit offers no other.
