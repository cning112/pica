# Pica

A fast, colour-managed desktop photo viewer for local folders — a clean-room take on the
workflow of Picasa. Rust + `winit` + `wgpu` + `egui`, no import step, no rewriting of your
originals.

![Pica showing a colour-wheel test image](docs/screenshot.png)

## What it does today

* **Instant folder browsing.** Open an image or a directory; arrow through it at speed.
  Previews and screen-fit frames for the current image ±2 are decoded and uploaded before
  you get there; full resolution is only fetched when you zoom past fit.
* **Fast JPEG pipeline.** EXIF thumbnails for the first frame, DCT shrink-on-load for the
  screen-fit image, full resolution on zoom. Cancellation tokens and request coalescing
  keep rapid navigation responsive.
* **Correct geometry.** EXIF orientation 1–8, fit/1:1/cursor-anchored zoom, drag-pan.
  Rotation is handled in the shader, so it is instant.
* **Resize-aware quality.** Screen-fit copies record their decoded size; enlarging the
  window re-plans and upgrades the texture instead of stretching an old low-resolution
  copy.
* **Colour management.** Embedded ICC profiles (e.g. Display P3) are converted to sRGB
  with `qcms`; adjustments run in linear light.
* **Non-destructive edits.** Exposure, contrast and rotation are stored in a sibling
  `photo.jpg.sidecar.json`. Edits are bound to the image they were made on, so rapid
  stepping cannot cross-write sidecars. Writes are debounced (300 ms), fsynced and
  atomically renamed. Your JPEG is never modified.
* **Bounded memory.** Decoded frames: 512 MB LRU. GPU textures: 5 / 256 MB. A 120 MP guard
  protects against absurd decodes.

Phase 1 (viewer) and most of Phase 2 (editing) are implemented. The indexed library,
thumbnail grid, HEIC/RAW support and export baker are planned — see
[ARCHITECTURE.md](ARCHITECTURE.md) and [HANDOFF.md](HANDOFF.md).

## Build and run

Requires a Rust toolchain (stable, 1.87+) and a GPU with Metal, Vulkan or DX12.

```bash
# Generate the demo photos (optional)
cargo run -p pica-core --example make_samples

# Run
cargo run --release -p pica -- samples/gradient.jpg
cargo run --release -p pica -- samples/          # open the first image in a folder
cargo run --release -p pica                      # empty window; drop a file or folder
```

Drag a file **or folder** onto the window to open it.

## Keys & mouse

| Input | Action |
|---|---|
| `←` / `→`, `Backspace` / `Space` | previous / next image |
| `Home` / `End` | first / last image |
| scroll wheel, pinch | zoom at the pointer |
| drag | pan |
| double-click | toggle 2.5× / fit |
| `F` | fit to window |
| `1` | actual pixels (1:1) |
| `R` / `Shift+R` | rotate right / left |
| `[` / `]` | exposure −/+ (0.1 EV) |
| `,` / `.` | contrast −/+ |
| `0` | reset all adjustments |
| `F11` | fullscreen |
| `Cmd+Q`, `Cmd+W`, `Esc` | quit |
| `Cmd+M` | minimise |
| drag the top strip | move the borderless window |

Exposure, contrast and rotation controls also live in the bottom-right panel.

## Verify

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
cargo run -p pica -- --selftest samples/gradient.jpg --out /tmp/pica-selftest.png
```

The selftest drives the real GPU shader headlessly and asserts that exposure brightens the
frame and that rotation/crop match the CPU coordinate maps exactly. There is also an
occlusion-tolerant screenshot mode used for UI checks:

```bash
PICA_SMOKE_MS=3000 PICA_SCREENSHOT=/tmp/pica-ui.png cargo run -p pica -- samples/gradient.jpg
```

## Layout

```
crates/pica-core   decoding, EXIF/ICC, caches, priority queue, sidecars
crates/pica        winit app, wgpu renderer, egui HUD, gallery navigation
```

`pica-core` has no GPU or window dependency, so most behaviour is unit-testable.

## Limitations

JPEG only for now (PNG/WebP/HEIC/RAW are behind the `FormatDecoder` trait); no indexed
library or thumbnail grid yet; crop is supported by the data model and shader but has no
drag handles; no export action yet; Display P3 *input* is converted to sRGB but P3 *output*
is not implemented.

## License

MIT — see [LICENSE](LICENSE).
