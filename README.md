# Pica

[![CI](https://github.com/cning112/pica/actions/workflows/ci.yml/badge.svg)](https://github.com/cning112/pica/actions/workflows/ci.yml)

A fast, colour-managed desktop photo viewer for local folders, written in Rust.

Pica is a clean-room take on the workflow of Google's Picasa: point it at a folder and
step through your photos immediately. There is no import step, and your originals are
never rewritten. It contains no code or assets from Picasa.

![Pica showing a test image](docs/screenshot.png)

> **Status: early development.** The viewer and basic adjustments work. It has been
> developed and tested on macOS (Apple Silicon); there are no prebuilt downloads yet.

## Features

* **Fast folder browsing.** The current photo and two on each side are decoded and uploaded
  ahead of time. An embedded thumbnail appears first, then a version sized for the window;
  full resolution is decoded only when you zoom in.
* **Common formats.** JPEG, PNG, GIF (first frame), WebP, BMP and TIFF, with transparency
  shown over a checkerboard. JPEG is the fastest, since it can be decoded at reduced size.
* **Correct colour and geometry.** Embedded ICC profiles (such as Display P3) are converted
  to sRGB, adjustments run in linear light, and all eight EXIF orientations are honoured.
* **Non-destructive edits.** Exposure, contrast and rotation are saved next to the photo in
  `photo.jpg.sidecar.json`, written atomically. Your photo is never modified.
* **Export.** `Cmd`/`Ctrl` + `E` writes `photo-edited.jpg` (or `.png`) beside the original
  with the edits applied, keeping EXIF data for JPEGs. Nothing is overwritten.
* **Robust against bad files.** A corrupt file shows an error without stopping the viewer.
  Decodes over 120 megapixels and files over 250 megapixels are refused.
* **Capped caches.** Decoded images are cached up to 512 MB and GPU textures up to 256 MB.

## Install

You need [Rust](https://rustup.rs) 1.95 or newer and a GPU that supports Metal,
Vulkan or DirectX 12.

```bash
cargo install --locked --git https://github.com/cning112/pica pica
pica ~/Pictures
```

Or run it from a clone:

```bash
git clone https://github.com/cning112/pica
cd pica
cargo run --release -p pica -- path/to/photo-or-folder
```

Starting `pica` without a path opens an empty window; drag a file or folder onto it.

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
| `Cmd`/`Ctrl` + `E` | export an edited copy |
| `F11` | fullscreen |
| `Esc`, `Cmd`/`Ctrl` + `Q` or `W` | quit |
| `Cmd`/`Ctrl` + `M` | minimise |
| drag the top strip | move the borderless window |

Exposure, contrast and rotation controls are also in the bottom-right panel.

## Not there yet

HEIC, AVIF and camera RAW, a thumbnail grid and library, crop handles (the
data model, renderer and export already support crop), wide-gamut output,
and packaged releases. [HANDOFF.md](HANDOFF.md) tracks the plan.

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
| `crates/pica` | window, renderer, overlay UI, navigation, prefetch policy |
| [`ARCHITECTURE.md`](ARCHITECTURE.md) | goals, invariants and module map |
| [`docs/adr/`](docs/adr) | design decisions and their reasons |

## License

MIT. See [LICENSE](LICENSE).
