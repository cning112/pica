# Handoff — Pica

Read `ARCHITECTURE.md` first; it holds the product goals, invariants and the module map.
This file is the practical state-of-the-world for whoever continues the work.

## Where things stand

Pica is a usable viewer with basic non-destructive editing and export. Real windows have
been tried only on macOS (Apple Silicon). Design decisions are recorded in `docs/adr/`;
write the ADR before implementing a new one.

```bash
cargo run --release -p pica -- samples/gradient.jpg
```

Generate the sample photos first (they are gitignored):

```bash
cargo run -p pica-core --example make_samples
```

What works:

* borderless dark window, drag the top strip to move, `Close`/`Esc` to quit;
* recursive folder scan with natural sorting and a report of what was skipped, system open
  dialog, drag-and-drop, keyboard navigation;
* controls that hide when idle, a shortcut sheet, drawing only on change;
* decode failures shown on their own photo; refused writes over unreadable sidecars and
  inside photo libraries; a log file and panic report; a macOS app bundle;
* JPEG, PNG, GIF (first frame), WebP, BMP and TIFF, EXIF orientation, ICC → sRGB;
* three-tier decode queue with priority, cancellation, coalescing and panic containment;
* prefetch three ahead and one behind, started before the window exists;
* screen-size decodes sized for the viewport, crop and rotation; full size only on zoom;
* CPU 512 MB / 64-entry and GPU 256 MB / 5-entry LRUs;
* fit, cursor-anchored zoom, pan clamping, 1:1 zoom, double-click zoom;
* exposure, contrast, rotation (crop in the data model, shader and export);
* image-bound `EditSession` with debounced, atomic `.sidecar.json` persistence and
  visible save failures;
* export to a new JPEG/PNG with edits applied and EXIF carried over;
* headless GPU self-test: rotation and crop pixel-exact, export matching the shader.

## Continuous integration

`.github/workflows/ci.yml` (ADR-0002) runs on pull requests, pushes to `main`, weekly and
on manual dispatch: format, Clippy and tests on macOS, Linux and Windows; the GPU
self-test on macOS, and on Linux with Mesa's software Vulkan driver; a check with the
minimum Rust version; and `cargo audit`. No job opens a real window.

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
| `PICA_SMOKE_COMMANDS=next,export` | run commands in the window before the screenshot (names from `commands.rs`) |
| `PICA_SCREENSHOT=/tmp/ui.png` | after ~400 ms, save the composed frame; renders offscreen when the window is occluded |
| `RUST_LOG` | `tracing` filter |
| `PICA_LOG_DIR` | write the log file here instead of the platform's log folder |
| `PICA_DEBUG=1` | show decode time and cache figures in the title bar |
| `PICA_SMOKE_FAIL_START=1` | fail graphics setup, to check how that is reported |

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

* **Real windows on Windows and Linux.** CI runs the tests there but has never shown a
  window on either. Their borderless windows probably cannot be resized by the edges.
* **Signing and notarisation** need an Apple developer certificate.
* **"Open With" from Finder** needs an open-file event, which `winit` 0.30 does not provide.
* **Held-key speed for Display P3 photos** (typical of iPhones): a screen-size decode
  still takes longer than the 100 ms of lead. libjpeg-turbo is the candidate (ADR-0005
  records the trade-off).
* **Crop handles.** Data model, shader, sizing and export already support crop.
* **GPU robustness.** Device loss and out-of-memory are not handled; the device is
  created with default limits, so images wider than 8192 px are downscaled for upload.
* **Library** (Phase 3a, below), which also covers rescanning the open folder: new
  files, including exports, appear only after reopening it. The scan runs on the UI
  thread, bounded to 100,000 entries.
* **Memory.** Several very large non-JPEG files decode at full size concurrently, so
  peak memory can reach gigabytes.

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

## Future: macOS Photos as a read-only source (Phase 3b)

The recommended path is a **PhotoKit bridge**, not direct `Photos.sqlite` access. It gets
the standard Photos permission prompt, resolves iCloud "Optimize Mac Storage" assets via
`PHImageManager`, and survives schema changes. Direct SQLite access would require Full Disk
Access, breaks on schema revisions, and cannot fetch cloud-only originals.

When this is picked up:

* Introduce a `MediaSource` / `AssetLocation { FilePath, PhotoKit(uuid) }` seam so the
  decode queue and WGSL renderer stay unchanged.
* Never write sidecars inside `.photoslibrary`; use
  `~/Library/Application Support/Pica/sidecars/<asset_uuid>.sidecar.json`.
* Filter the query to image UTTIs and drop companion `.mov` rows for Live Photos; retain
  the media-group UUID for pairing.
* Show a cloud badge for assets with no local original; fetch on demand through PhotoKit.
* Keep it behind `#[cfg(target_os = "macos")]` and an optional feature so Windows/Linux
  and the current folder viewer build without Apple frameworks.

Do this after Phase 3a (filesystem index + gallery); the current `Gallery`/decoder API is
deliberately asset-oriented enough to extend later.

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

The selftest must report 0 maximum channel difference for rotation and crop, and the
screenshot must show the title bar, image, hint and adjustment panel without ghosting.
