---
status: accepted
---

# Apple frameworks live in `pica-apple`, and macOS decodes HEIC

HEIC, the Apple Photos library and "Open With" all need macOS frameworks, and calling them takes `unsafe` code. A new crate, `pica-apple`, holds every such call behind a safe interface; `pica-core` and `pica` keep forbidding `unsafe`. HEIC and HEIF are decoded by ImageIO, registered as one more `FormatDecoder` on macOS. Elsewhere those files are reported as skipped, as before.

## Considered options

- **`libheif`.** Works on every platform, but adds a C library to build and bundle, and HEVC decoding carries patent licensing questions that the system decoder does not put on Pica.
- **Convert with `sips` and show the copy.** Writes temporary files and is far too slow to step through.
- **A pure Rust HEVC decoder.** None is mature enough.

## Consequences

- ImageIO applies orientation and converts colour to sRGB, so its frames arrive display-ready.
- Its calls cannot be interrupted; a cancelled decode is discarded when it returns.
- RAW and AVIF could be registered the same way once there are files to test them with.
