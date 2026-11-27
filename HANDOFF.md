# Handoff — Pica

Read `ARCHITECTURE.md` first; it holds the product goals, invariants and the module map.
This file is the practical state-of-the-world for whoever continues the work.

## Where things stand

Phase 1 is complete and verified. Phase 2 is largely complete. The app is runnable and
usable today:

```bash
cargo run --release -p pica -- samples/gradient.jpg
```

Generate the sample photos first (they are gitignored):

```bash
cargo run -p pica-core --example make_samples
```

What works:

* borderless dark window, drag the top strip to move, `Close`/`Esc` to quit;
* folder scan with natural sorting, keyboard navigation, drag-and-drop of a file/folder;
* three-tier decode queue with priority and cancellation;
* EXIF orientation, EXIF thumbnails, DCT shrink-on-load;
* ICC → sRGB (qcms), verified against a real Display P3 profile;
* CPU 512 MB / 64-entry and GPU 256 MB / 5-entry LRUs;
* fit, cursor-anchored zoom, pan clamping, 1:1 zoom, double-click zoom;
* exposure, contrast, rotation and crop uniforms in the shader;
* egui overlay with exposure/contrast/rotation controls and HUD;
* image-bound `EditSession` with debounced, atomic `.sidecar.json` persistence;
* headless GPU selftest with pixel-exact rotation/crop assertions.

Not built yet: crop drag handles, export baker, SQLite index, filesystem watcher,
virtual thumbnail grid, thumbnail pack store, HEIC/RAW decoders, Display P3 output.
`rusqlite`/`notify` are already in `Cargo.toml`, unused.

## Recently fixed (architecture review)

* **Edits could be written to the next image.** `EditSession` now captures the image path
  when opened and performs its own flush-on-switch; `app.rs` no longer reads
  `gallery.current()` at save time. Covered by the edit-session tests.
* **`pica a.jpg` failed.** `Gallery::load_from` now calls `std::path::absolute` before
  splitting the parent, so a bare relative filename resolves against the current
  directory while symlinks still stay in their own directory.

## Commands

```bash
cargo test --workspace                 # 69 tests, no GPU required
cargo clippy --workspace --all-targets # clean
cargo run -p pica -- --selftest samples/gradient.jpg --out /tmp/pica.png
RUST_LOG=info cargo run -p pica -- samples/gradient.jpg
```

Useful development hooks:

| Env var | Effect |
|---|---|
| `PICA_SMOKE_MS=2500` | exit the real window after N ms (CI/agent smoke test) |
| `PICA_SCREENSHOT=/tmp/ui.png` | after ~400 ms, save the composed frame; renders offscreen when the window is occluded |
| `RUST_LOG` | `tracing` filter |

If `~/.cargo` is not writable (sandboxed agent), build with
`CARGO_HOME="$PWD/.cargo-home"` — that directory is gitignored.

## Do not break these

1. **Decode cancellation.** Every task needs a token; `cancel_except` must run on every
   navigation step. Never block the UI thread on a decode.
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

## Next milestone: Phase 3a (index + virtual gallery)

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

Phase 3b after that: `image`-crate decoders for PNG/WebP/TIFF, `libheif-rs` for HEIC/AVIF,
`rawloader` for RAW embedded previews. Add them through `DecoderRegistry::register`
without touching the app.

## Other valuable follow-ups

* **Presenter for "show the current image"** (review candidate 2): move the ±2 prefetch,
  frame/texture cache policy and display-level selection behind one interface. Do this
  after the edit session; it is the next largest untested seam.
* Crop drag handles (the shader and sidecar already support normalized crop).
* Export baker: render the edit stack on the GPU into an offscreen texture and encode
  PNG/JPEG; keep originals untouched.
* Display-P3 output: request a wide-gamut swapchain colour space and emit P3 primaries;
  keep the linear working space.
* Per-directory gallery cache so switching folders is instant after the first scan.
* A `pica --probe` CLI for metadata debugging (useful when adding formats).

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
