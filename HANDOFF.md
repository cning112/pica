# Handoff — Pica

Read `ARCHITECTURE.md` first; it holds the product goals, invariants and the module map.
This file is the practical state-of-the-world for whoever continues the work.

## Where things stand

Pica is a usable viewer with basic non-destructive editing and export. Real windows have
been tried on macOS (Apple Silicon) and, by script, on Linux under X11. [`docs/RELEASE.md`](docs/RELEASE.md)
says what has been tried. Design decisions are recorded in `docs/adr/`;
write the ADR before implementing a new one.

```bash
cargo run --release -p pica -- samples/gradient.jpg
```

Generate the sample photos first (they are gitignored):

```bash
cargo run -p pica-core --example make_samples
```

What works:

* borderless dark window: drag the top strip to move, double-click it to maximise, resize
  at the edges, `Close`/`Esc` to quit;
* recursive background folder scan, kept up to date as files change, with natural sorting
  and a report of what was skipped; system open dialog, drag-and-drop, keyboard
  navigation;
* controls that hide when idle, a shortcut sheet, drawing only on change;
* decode failures shown on their own photo; refused writes over unreadable sidecars and
  inside photo libraries; a log file and panic report; a universal macOS app bundle and a
  draft release from a version tag; "Open With" from Finder;
* Apple Photos, read only; moving files to the Trash and showing them in the file manager;
* rebuilding graphics after a lost device, and tiles for images larger than a texture;
* JPEG, PNG, GIF (first frame), WebP, BMP, TIFF and, on macOS, HEIC; EXIF orientation,
  ICC → sRGB;
* three-tier decode queue with priority, cancellation, coalescing and panic containment;
* prefetch three ahead and one behind, started before the window exists;
* screen-size decodes sized for the viewport, crop and rotation; full size only on zoom;
* CPU 512 MB / 64-entry and GPU 256 MB / 5-entry LRUs, and a limit on the pixels decoding
  at once;
* fit, cursor-anchored zoom, pan clamping, 1:1 zoom, double-click zoom;
* exposure, contrast, rotation (crop in the data model, shader and export), undo and redo;
* image-bound `EditSession` with debounced, atomic `.sidecar.json` persistence and
  visible save failures;
* export to a new JPEG/PNG with edits applied, EXIF, XMP and IPTC carried over;
* headless GPU self-test: rotation and crop pixel-exact, export matching the shader.

## Continuous integration

`.github/workflows/ci.yml` (ADR-0002) runs on pull requests, pushes to `main`, weekly and
on manual dispatch: format, Clippy and tests on macOS, Linux and Windows; the GPU
self-test on macOS, and on Linux with Mesa's software Vulkan driver; a real X11 window on
Linux (`scripts/test-linux-window.sh`: resize, maximise, move, step, quit); a macOS app
bundle; a check with the minimum Rust version; and `cargo audit`. No job opens a window on
macOS or Windows.

## Measured performance

Apple M2 Max, 24 MP photos, default window, loaded machine; time until the sharp texture
is ready (excludes presentation, because the screen was locked for part of the work).
"Before" is commit `b836e41`.

| | before | now |
|---|---|---|
| Launch, camera JPEG | 155 ms | 128 ms |
| Launch, no embedded thumbnail | 238 ms | 129 ms |
| Launch, progressive | 575 ms | 305 ms |
| Launch, Display P3 | 208 ms | 136 ms |
| Held key at 30 steps/s, sharp in time (camera) | 0 of 22 | 18 of 22 |
| Held key, portrait | 10–15 of 22 | 20 of 22 |
| Held key, Display P3 | 0 of 22 | 0–1 of 22 |

With the screen unlocked, launch to sharp for the camera JPEG went from about 367 ms to
261 ms when decoding moved ahead of window creation. Picasa was not benchmarked.

Later, in a release build on the same machine, an automatic key repeat of 30 steps/s over
24 files, three runs each, counting steps already showing a screen-size picture when the
next step came:

| | `jpeg-decoder` | ImageIO (ADR-0027) |
|---|---|---|
| camera JPEG | 12–14 of 22 | 22 of 22 |
| Display P3 | 3–10 of 22 | 22 of 22 |

## Commands

```bash
cargo test --workspace                 # no GPU required
cargo clippy --workspace --all-targets # clean
cargo run -p pica -- --selftest samples/gradient.jpg --out /tmp/pica.png
RUST_LOG=info cargo run -p pica -- samples/gradient.jpg
```

Useful development hooks:

| Env var | Effect |
|---|---|
| `PICA_SMOKE_MS=2500` | exit the real window after N ms (CI/agent smoke test) |
| `PICA_SMOKE_COMMANDS=next,export` | run commands in the window before the screenshot (names from `commands.rs`; `lose-graphics` destroys the GPU device, `fill-graphics` acts out of memory) |
| `PICA_SCREENSHOT=/tmp/ui.png` | after ~400 ms, save the composed frame; renders offscreen when the window is occluded |
| `RUST_LOG` | `tracing` filter |
| `PICA_LOG_DIR` | write the log file here instead of the platform's log folder |
| `PICA_DEBUG=1` | show decode time and cache figures in the title bar |
| `PICA_SMOKE_FAIL_START=1` | fail graphics setup, to check how that is reported |
| `PICA_FAKE_LIBRARY=/dir` | use a folder as the photo library |
| `PICA_DATA_DIR`, `PICA_EXPORT_DIR` | move library edits and library exports |

If `~/.cargo` is not writable (sandboxed agent), build with
`CARGO_HOME="$PWD/.cargo-home"` — that directory is gitignored.

## Do not break these

1. **Decode cancellation.** Every task needs a token; `cancel_except` must run on every
   navigation step. Never block the UI thread on a decode. A request stays active until
   its result is collected.
2. **Logical dimensions.** View geometry and the zoom readout use
   `DecodedFrame::logical_dimensions()`, not the texture/preview size. `jpeg-decoder`'s
   `info()` returns the **scaled** size after `scale()`; capture the original dimensions
   before scaling (see `decode_file`).
3. **Memory budgets.** CPU cache is byte-weighted; GPU cache is entry+byte weighted.
   The current image is protected from texture eviction. Do not add an unbounded cache.
4. **Image-bound edit sessions.** `EditSession` owns the edit's target path, the 300 ms
   debounce and flush-on-switch. Never persist by reading `gallery.current()` at save
   time. Sidecar protocol: temp → `sync_all` → `rename`; fsync on the writer thread.
5. **Colour path.** sRGB textures → linear math → explicit encode for the linear
   swapchain. If you change the surface format, update `ImageRenderer::encode_output`.
6. **Clean-room.** No reverse-engineered Picasa assets, binaries or formats.
7. **Shader and export agree.** Every adjustment exists in `image.wgsl` and in
   `export.rs`; the self-test compares them. Fit sizing lives only in `fit.rs`.

## Version-specific landmines (already handled — keep them handled)

* **wgpu 30** presentation is explicit: `queue.submit(...)` then `queue.present(surface_frame)`.
  Dropping an unpresented `SurfaceTexture` discards it (and can panic in debug).
* **wgpu 30** `InstanceDescriptor` has no `Default`; use
  `InstanceDescriptor::new_without_display_handle()`.
* **egui 0.37** `Area` performs a sizing pass on its first frame (`Shape::Noop`) and fades
  in over ~0.2 s by default. Pica calls `.fade_in(false)` and forces three frames. A new
  overlay that appears only after interaction still needs its sizing pass.
* **egui 0.37** `ctx.run` is now `run_pass`/`run_ui`; `ctx.screen_rect()` is
  `ctx.viewport_rect()`; styles are per-theme (`ctx.all_styles_mut`).
* **egui-wgpu 0.37** wants a non-sRGB swapchain (`Bgra8Unorm`/`Rgba8Unorm`) and writes
  gamma-space UI. The image shader compensates by encoding sRGB itself.
* **TexturesDelta panics on drop** if deltas were not applied; always call
  `textures_delta.clear()` after applying/freeing.
* **jpeg-decoder EXIF** is only exposed after `decode()`; Pica scans APP1 itself so
  orientation and the thumbnail are available *before* decoding.
* **EXIF inline values:** a SHORT stored in the value field is the value, not an offset.
  The TIFF walker reads `entry_offset + 8`.

## Open work towards production

[`docs/RELEASE.md`](docs/RELEASE.md) is the list: user journeys, which are proposed as
required for 1.0, and whether each has been tried. Update it in the same change as the
journey it describes. Notes for what is left:

* **A real window on Windows.** CI runs the tests there but nothing has shown a window.
* **Signing and notarisation** need an Apple developer certificate.
* **Held-key speed on Linux and Windows** is unmeasured and still uses `jpeg-decoder`;
  libjpeg-turbo is the candidate (ADR-0005 records the trade-off).
* **Crop handles.** Data model, shader, sizing and export already support crop.
* **Library** (Phase 3a, below).

## Library milestone: Phase 3a (index + virtual gallery)

Suggested order, each step independently testable:

1. **Schema + writer thread** in `pica-core/src/index.rs`:
   `directories(id, path, last_scan_ns)`, `files(id, dir_id, name, path, size, mtime_ns,
   orientation, width, height, format, deleted)`, `thumbnails(file_id, pack_id, offset,
   length, width, height, mtime_ns, deleted)`; WAL, `synchronous=NORMAL`; all mutations
   through one `mpsc` writer.
2. **Scan → upsert** with a `(path, size, mtime_ns)` change test. Keep the current
   `Gallery` as the in-memory projection; load it from SQLite when available.
3. **notify watcher + throttled sweep** (e.g. every 30 s, only for the active directory)
   to repair dropped events.
4. **Virtualized grid** in egui: only visible rows are laid out/painted; scroll with the
   existing keyboard/mouse handling; double-click or Enter opens the viewer.
5. **Thumbnail generation** off the UI thread: decode level-0, downscale to 256 px,
   encode WebP, append to pack; store offsets transactionally.
6. **Pack store** (`thumbs.rs`): 128 MB append-only blocks; compaction when dead bytes
   exceed 30%; update offsets in one transaction before unlinking a block.

HEIC/AVIF (`libheif-rs`) and RAW embedded previews register through
`DecoderRegistry::register` without touching the app.

## Apple Photos

Built on PhotoKit ([ADR-0019](docs/adr/0019-read-apple-photos-through-photokit.md)) in
`pica-apple/src/photos.rs`. Only a person can grant access, so nothing automated reaches
past the permission check: `PICA_FAKE_LIBRARY=<folder>` stands a folder in for the library
and exercises everything above `PhotoLibrary`. Possible follow-ups: albums, Live Photo
pairing, a badge for pictures still in iCloud, and reloading when the library changes.

## Other follow-ups

* **Presenter for "show the current image"** (architecture review): the prefetch *policy*
  lives in `prefetch.rs`, but cache policy and display-level selection still live in
  `app.rs`.
* Display-P3 output: request a wide-gamut swapchain colour space and emit P3 primaries;
  keep the linear working space.
* A `pica --probe` CLI for metadata debugging.

## Verification before you hand back

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets
cargo test --workspace
cargo run -p pica -- --selftest samples/gradient.jpg --out /tmp/pica-selftest.png
PICA_SMOKE_MS=2500 PICA_SCREENSHOT=/tmp/pica-ui.png cargo run -p pica -- samples/gradient.jpg
```

The selftest must report 0 maximum channel difference for rotation and crop (and at most 2
for the tiled rendering), and the
screenshot must show the title bar, image, hint and adjustment panel without ghosting.
