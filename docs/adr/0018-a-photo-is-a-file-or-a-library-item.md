---
status: accepted
---

# A photo is a file or a library item

Everything identified a photo by its path, which a picture in a system library does not have. `pica-core` now has a `Photo` that is either a file or a library item (an identifier and a name), and a `PhotoLibrary` trait beside `FormatDecoder`. The decode queue takes a `Photo`. A library item's edits are saved in Pica's own data folder under its identifier, and its exports go to a "Pica Exports" folder in Pictures, so the sidecar and export code keep working on paths and nothing is written into the library.

## Considered options

- **Pretend paths such as `/photos/<id>`.** No type changes, but any file operation that forgot the pretence would fail oddly or write somewhere real.
- **Copy library photos into a temporary folder and view that.** Needs the whole library on disk twice, and downloads everything kept in iCloud.

## Consequences

- A second library (another platform's) is another implementation of the trait.
- A folder-backed implementation lets the whole journey be tested without a real library.
