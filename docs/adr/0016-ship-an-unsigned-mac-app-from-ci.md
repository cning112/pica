---
status: accepted
---

# CI builds a macOS app bundle, unsigned until there is a certificate

Using Pica required a Rust toolchain. `scripts/bundle-macos.sh` assembles `Pica.app` from a release build, signed ad hoc so it runs, and CI attaches it, zipped, to every run on macOS. The bundle declares no document types: `winit` 0.30 delivers no open-file event, so "Open With" would start Pica with nothing in it. Nothing is published as a release automatically.

## Considered options

- **A packaging tool such as `cargo-bundle`.** Another dependency to track for a directory and one property list.
- **Wait for a Developer ID certificate.** Signing and notarisation need it, but the app is useful to try before then.
- **Handle "Open With" with our own Objective-C delegate.** Needs `unsafe` code in a crate that forbids it, and risks breaking `winit`'s delegate.

## Consequences

- macOS blocks a downloaded copy until its owner allows it in System Settings.
- The app has the generic icon until one is designed.
