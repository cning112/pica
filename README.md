# Pica

[![CI](https://github.com/cning112/pica/actions/workflows/ci.yml/badge.svg)](https://github.com/cning112/pica/actions/workflows/ci.yml)

A fast, colour-managed desktop photo viewer for local folders and Apple Photos, written
in Rust.

Pica is a clean-room take on the workflow of Google's Picasa: point it at your photos and
step through them immediately. There is no import step, and your originals are
never rewritten. It contains no code or assets from Picasa.

![Pica showing a test image](docs/screenshot.png)

> **Status: early development, not yet production ready.** The window has been tried on
> macOS (Apple silicon) and, automatically, on Linux under X11, not on Windows. Apple Photos
> has not been tried against a real library, and there are no published downloads.
> [The release checklist](docs/RELEASE.md) shows what works and what is untried.

## Features

* **Opens whole folders.** Subfolders are included, new and removed files show up as they
  happen, and Pica says what it had to skip (AVIF, RAW, photo libraries, and HEIC outside
  macOS).
* **The photo comes first.** Controls appear when the pointer moves and then get out of the
  way. Press `?` for the shortcuts.
* **Fast browsing.** The current photo, three ahead and one behind are decoded and uploaded
  ahead of time. An embedded thumbnail appears first, then a version sized for the window;
  full resolution is decoded only when you zoom in.
* **Common formats.** JPEG, PNG, GIF (first frame), WebP, BMP and TIFF, plus HEIC on
  macOS, with transparency shown over a checkerboard.
* **Correct colour and geometry.** Embedded ICC profiles (such as Display P3) are converted
  to sRGB, adjustments run in linear light, and all eight EXIF orientations are honoured.
* **Non-destructive edits.** Exposure, contrast and rotation are saved next to the photo in
  `photo.jpg.sidecar.json`, written atomically, with undo and redo. Your photo is never
  modified.
* **Export.** `Cmd`/`Ctrl` + `E` writes `photo-edited.jpg` (JPEG and HEIC sources) or
  `.png` beside the original with the edits applied, keeping EXIF data for the former, and
  captions and keywords from JPEG sources. Nothing is overwritten.
* **Robust against bad files.** A corrupt file says why on its own page without stopping
  the viewer. Decodes over 120 megapixels and files over 250 megapixels are refused.
* **Careful with your files.** Pica won't overwrite a sidecar it can't read, and writes
  nothing inside an Apple Photos, Aperture or Lightroom library.
* **Capped caches.** Decoded images are cached up to 512 MB and GPU textures up to 256 MB.

## Install

You need [Rust](https://rustup.rs) 1.95 or newer and a GPU that supports Metal,
Vulkan or DirectX 12.

On macOS, build an app you can double-click:

```bash
git clone https://github.com/cning112/pica
cd pica
./scripts/bundle-macos.sh      # target/Pica.app
```

Move `Pica.app` to Applications and Finder offers it under **Open With** for pictures and
folders.

Releases and CI runs carry a bundle for both Apple silicon and Intel. It is not signed with
a Developer ID, so macOS blocks a downloaded copy until you allow it in System Settings →
Privacy & Security. To make a release, push a tag matching the version, such as `v0.1.0`;
a draft appears for you to check and publish.

Anywhere, install the command:

```bash
cargo install --locked --git https://github.com/cning112/pica pica
pica path/to/photo-or-folder
```

Without a path, `pica` opens a window with buttons to choose a folder or photo; you can also
drop one onto it.

## Apple Photos

On macOS, choose **Open Apple Photos** (or press `Cmd` + `L`) in `Pica.app`. The first time,
macOS asks whether Pica may read your photos. All pictures are shown, oldest first, opening
on the newest, as they look in Photos. Pictures kept only in iCloud are downloaded as you
reach them.

Pica never changes the library. Your adjustments are saved in
`~/Library/Application Support/Pica`, and exports go to `Pictures/Pica Exports`.

This works only from the app (build it as above), not from the `pica` command. Albums and
videos are not shown, and only the system photo library can be opened.

## Keys and mouse

| Input | Action |
|---|---|
| `←` / `→`, `Backspace` / `Space` | previous / next photo |
| `Home` / `End` | first / last photo |
| scroll wheel, pinch, `+` / `-` | zoom |
| drag | pan |
| double-click | toggle 2.5× / fit |
| `F` | fit to window |
| `1` | actual pixels (1:1) |
| `R` / `Shift+R` | rotate right / left |
| `[` / `]` | exposure −/+ (0.1 EV) |
| `,` / `.` | contrast −/+ |
| `0` | reset all adjustments |
| `Cmd`/`Ctrl` + `Z` | undo (add `Shift` to redo) |
| `Cmd`/`Ctrl` + `O` | open a folder (add `Shift` for a single photo) |
| `Cmd` + `L` | open Apple Photos (macOS) |
| `Cmd`/`Ctrl` + `E` | export an edited copy |
| `Cmd`/`Ctrl` + `R` | show the photo in Finder or the file manager |
| `Cmd` + `Delete` (macOS), `Delete` | move the photo and its adjustments to the Trash |
| `Ctrl` + `Cmd` + `F`, `F11` | full screen |
| `?` | show the shortcuts |
| `Esc` | close the shortcuts, leave full screen, then quit |
| `Cmd`/`Ctrl` + `Q` or `W` | quit |
| `Cmd`/`Ctrl` + `M` | minimise |
| drag the top strip, double-click it | move the window, maximise or restore it |
| drag an edge or corner | resize the window |

Exposure, contrast and rotation controls are also in the bottom-right panel.

If something goes wrong, the log is in `~/Library/Logs/Pica` (macOS),
`%LOCALAPPDATA%\Pica\logs` (Windows) or `~/.local/state/pica` (Linux). It stays on your
computer.

## Not there yet

Photo information, a thumbnail grid and library, crop handles (the data model, renderer and
export already support crop), AVIF and camera RAW, animated GIF, Apple Photos albums and
videos, wide-gamut output, and signed or published releases.
[HANDOFF.md](HANDOFF.md) tracks the plan.

## Development

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                      # no GPU or display needed
```

Two further checks need a GPU:

```bash
cargo run -p pica-core --example make_samples                 # writes samples/
cargo run -p pica -- --selftest samples/gradient.jpg          # renders headlessly
PICA_SMOKE_MS=3000 PICA_SCREENSHOT=ui.png \
  cargo run -p pica -- samples/gradient.jpg                   # real window, then exits
```

The self-test drives the real shader and asserts that exposure brightens the frame, that
rotation and crop match a CPU reference pixel for pixel, and that exported pixels match
what the shader draws.

| Path | Contents |
|---|---|
| `crates/pica-core` | decoding, EXIF/ICC, caches, decode queue, edit sidecars (no GPU or window dependency) |
| `crates/pica-apple` | the macOS frameworks, behind safe interfaces; the only crate with `unsafe` code |
| `crates/pica` | window, renderer, overlay UI, navigation, prefetch policy |
| [`ARCHITECTURE.md`](ARCHITECTURE.md) | goals, invariants and module map |
| [`docs/adr/`](docs/adr) | design decisions and their reasons |

## License

MIT. See [LICENSE](LICENSE).
