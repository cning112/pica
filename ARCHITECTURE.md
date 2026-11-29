# Pica Architecture

**Status:** the viewer (Phase 1) and non-destructive editing with export (Phase 2) are
implemented, except crop handles. The library phases (3a/3b) are designed but not built,
apart from the additional raster formats. Decisions are recorded in
[`docs/adr/`](docs/adr).

Pica is a clean-room desktop photo manager inspired by the workflow of Google Picasa.
It contains no code or assets from proprietary binaries; all behaviour is implemented
from public formats (JPEG/EXIF/ICC) and documented APIs.

---

## 1. Goals

| Goal | Target | How Pica gets there |
|---|---|---|
| Instant opening | < 10 ms perceived | level-0 EXIF preview + DCT-scaled decode + neighbour prefetch |
| Instant stepping | 0 ms perceived | neighbours precached and pre-uploaded, mostly ahead |
| Non-destructive edits | never rewrite originals | per-image `.sidecar.json`, GPU-only adjustments |
| Crash-safe persistence | no truncated sidecars | temp file → `sync_all` → atomic `rename` |
| Direct filesystem library | no import step | scan folders, `notify` + reconciliation (Phase 3) |
| Colour accuracy | EXIF + ICC correct | orientation normalization + qcms ICC→sRGB, linear-light shaders |
| Bounded memory | no OOM on huge libraries | byte-budgeted CPU LRU, count/byte-budgeted GPU LRU |

---

## 2. Stack

| Layer | Choice |
|---|---|
| Language | Rust 2021, stable toolchain pinned via `rust-toolchain.toml` |
| Window/event loop | `winit` 0.30 |
| GPU | `wgpu` 30, WGSL |
| Overlay UI | `egui` 0.37 + `egui-wgpu` + `egui-winit` |
| JPEG | `jpeg-decoder` 0.3 (DCT shrink-on-load: 1/8, 1/4, 1/2, 1) |
| HEIC and screen-size JPEG (macOS) | ImageIO through `objc2` bindings, in `pica-apple` ([ADR-0027](docs/adr/0027-macos-decodes-jpeg-for-the-screen-with-imageio.md)) |
| Other raster formats | `image` 0.25, averaged down ([ADR-0008](docs/adr/0008-raster-formats-through-the-image-crate.md)) |
| EXIF | `kamadak-exif` + a small TIFF walker for IFD1 thumbnails |
| Colour | `qcms` 0.3 |
| Sidecars | `serde` + `serde_json` |
| Phase 3 index (planned) | `rusqlite` (WAL), `notify` |

`wgpu`/`winit`/`egui` were pinned to a mutually compatible set (`wgpu 30`, `winit 0.30.13`,
`egui-wgpu 0.37` depends on both). Do not bump one without checking the others.

---

## 3. Workspace layout

```
crates/
  pica-core/                 UI-free, testable core
    src/error.rs             typed errors + cancellation helper
    src/fit.rs               decode targets: how many pixels a view needs
    src/image_buf.rs         RGBA8 buffer, EXIF orientation 1..8, resampling
    src/metadata.rs          APP1 scan, TIFF IFD walker, EXIF thumbnails
    src/color.rs             ICC → sRGB transform (qcms), chunked cancellation
    src/formats/mod.rs       FormatDecoder trait, registry, DecodedFrame
    src/formats/jpeg.rs      DCT-scaled/full/preview JPEG decode
    src/formats/raster.rs    PNG, GIF, WebP, BMP, TIFF via `image`
    src/photo.rs             a photo: a file or a library item
    src/library.rs           PhotoLibrary trait
    src/budget.rs            pixels that may be decoding at once
    src/cache.rs             byte-budgeted LRU
    src/decode.rs            priority queue, worker pool, cancellation tokens
    src/sidecar.rs           EditStack schema, atomic persistence, writer thread
    src/edit_session.rs      binds edits to their image; debounce + flush policy
    src/export.rs            bakes edits into a new JPEG/PNG file
    src/description.rs       XMP and IPTC carried into exports
    src/protect.rs           where writing is refused
  pica-apple/                macOS frameworks behind safe interfaces
    src/imageio.rs           HEIC through ImageIO
    src/jpeg.rs              screen-size JPEG through ImageIO
    src/bitmap.rs            CGImage → sRGB RGBA8
    src/photos.rs            the system photo library through PhotoKit
    src/open_events.rs       files opened from Finder
  pica/                      desktop binary
    src/main.rs              CLI
    src/app.rs               winit application, input, decode orchestration, egui HUD
    src/gpu.rs               surface/device, image pipeline, texture cache
    src/shaders/image.wgsl   linear-light image shader
    src/view.rs              fit / cursor-anchored zoom / pan clamp
    src/gallery.rs           open photos, cursor, natural sort
    src/scan.rs              recursive folder walk and what it skipped
    src/watch.rs             change events for the open folder
    src/folders.rs           which folder is shown and which is on its way
    src/files.rs             system trash and file manager
    src/edges.rs             resizing the frameless window
    src/failures.rs          which photos failed to decode
    src/platform.rs          what each platform adds; where data lives
    src/folder_library.rs    a folder posing as a library, for tests
    src/chrome.rs            when overlay controls are visible
    src/commands.rs          commands and their key bindings
    src/diagnostics.rs       log file and panic report
    src/prefetch.rs          pure prefetch policy (what/which/quality)
    src/exports.rs           background export threads
    src/selftest.rs          headless GPU verification
```

The split is deliberate: `pica-core` never links a GPU or window system, so decoding,
colour, caching, sidecars and (soon) indexing can be tested headlessly.

---

## 4. Data flow

The window draws only when something changes: input, a decode result, a timer (hiding
controls, expiring a message, saving edits) or a repaint egui asked for.

```mermaid
flowchart LR
    FS[(Filesystem)] -->|background scan| G[Gallery]
    FS -->|change events| G
    G -->|navigate| P[Prefetch window<br/>3 ahead, 1 behind]
    P -->|DecodeTask + AtomicBool| Q[Priority heap]
    Q --> W[Decode workers<br/>2–6 threads]
    W -->|DecodedFrame| C[CPU LRU<br/>512 MB]
    C -->|upload Rgba8UnormSrgb| T[GPU texture LRU<br/>5 / 256 MB]
    T -->|textureSample| S[WGSL linear pipeline]
    E[EditSession<br/>path + edits + debounce] -->|uniforms| S
    S -->|clear + draw| O[Swapchain<br/>Bgra8Unorm + explicit sRGB]
    E -->|300 ms debounce / flush on switch| SW[Sidecar writer thread]
    SW -->|tmp → fsync → rename| FS
```

At launch the decode service starts and the first plan is submitted before the window is
created, for its expected size
([ADR-0007](docs/adr/0007-decode-before-the-window-exists.md)).

A navigation step performs, in order:

1. cancel every decode whose file is outside the new window;
2. flush any dirty sidecar for the old image;
3. load the new image's sidecar (defaults if absent);
4. display the best already-uploaded texture (Full > ScreenFit > Preview) if present;
5. otherwise upload the best cached CPU frame;
6. submit missing previews for the window, then ScreenFit and FullRes for the current
   image.

Decode completions arrive through an `EventLoopProxy` user event, so the UI thread never
blocks and the window only wakes when there is something to show.

---

## 5. Invariants and how they are enforced

### 5.1 Cancellable, priority-ordered decode pipeline

Three tiers (`DecodeLevel`):

| Level | Priority | Source | Purpose |
|---|---|---|---|
| `Preview` | `FastPreview` (2) | EXIF thumbnail, else 1/4 DCT or 320 px fallback | level 0, immediate display |
| `ScreenFit` | `ScreenFit` (1) | DCT-scaled to the fit specification | crisp fit view |
| `FullRes` | `BackgroundPrefetch` (0) | full decode | requested only when zoomed past fit |

* `DecodeService` owns a `BinaryHeap` ordered by priority then submission order, plus a
  worker pool (available parallelism clamped to 2–6).
* Every `DecodeTask` carries `Arc<AtomicBool>`; `cancel_except(&window_ids)` flips every
  token outside the new window.
* A submission that a request for the same `(file, level)` already **satisfies** (queued,
  running, or finished but not yet collected) is coalesced: the work is not restarted. Anything else (a larger window, a
  rotation or crop) replaces and cancels the old request. This is what lets the
  prefetcher re-plan on every step without throwing away a 100 ms screen-fit decode.
* Workers check the token before decoding, after decoding, and between row chunks of the
  ICC transform. Results from a flipped token are dropped, never delivered to the UI.
* **Prefetch policy** (`prefetch.rs`, pure and unit-tested): preview and screen-fit for
  the current image, three ahead in the direction of travel and one behind
  ([ADR-0006](docs/adr/0006-prefetch-ahead-of-the-direction-of-travel.md)), submitted in
  that order; full resolution only when `zoom > fit`.
* **Cached quality is size-aware**, not just level-aware. Every frame/texture records its
  decoded long edge. A screen-fit copy decoded for a 600 px window is *not* accepted for a
  3800 px window: the planner requests a larger copy, and a same-level-but-larger result
  replaces the texture (`is_better`).
* **Screen-fit sizing happens in the decoder**
  ([ADR-0001](docs/adr/0001-decoder-sizes-screen-fit-decodes.md)). A request carries a
  `FitSpec` (viewport, crop, rotation). The decoder reads the header and calls
  `FitSpec::long_edge_for` (0.8 × the displayed size, in whole-image pixels), then picks
  the smallest DCT scale (1/8, 1/4, 1/2, 1) that reaches it. The planner calls the same
  function to decide whether a cached copy still covers the view. No decode waits for
  another to learn an image's dimensions.
* **Re-planning.** A navigation step, a settled resize (150 ms; a larger cached frame is
  shown immediately) and an edit that changes crop or rotation all re-run the planner.
* At fit, the display level is therefore `SCREEN`, not `FULL`. Full resolution is a zoom
  action, not a per-step cost.
* **Known boundary:** `jpeg-decoder` does not expose an abort hook inside entropy decode.
  A full-resolution decode that has already started will run to completion on its worker;
  its result is discarded. All queued work is skipped. Scaled decodes are short enough
  that this is not felt during navigation; future codecs (libjpeg-turbo with a progress
  monitor, libheif) can abort mid-stream behind the same `FormatDecoder` trait.

Memory caps:

| Cache | Budget | Enforcement |
|---|---|---|
| CPU decoded frames | 512 MB, 64 entries | `ByteLru` evicts by measured buffer bytes |
| GPU textures | 256 MB, 5 entries | `TextureCache` refreshes the current image then evicts LRU |
| Single frame guard | 120 MP decoded, 250 MP stored | `jpeg.rs` refuses larger ([ADR-0003](docs/adr/0003-contain-decoder-failures-per-image.md)) |
| Decoding at once | 160 MP stored | `budget.rs`; a larger photo decodes alone ([ADR-0028](docs/adr/0028-limit-the-pixels-being-decoded-at-once.md)) |

The current image is protected from texture eviction unless it is the only entry left.
The five-entry GPU budget deliberately matches the five screen-fit textures of the
prefetch window, so a step lands on an already-uploaded sharp texture.

### 5.2 Colour-managed GPU pipeline

1. **Header scan** (`metadata.rs`): read APP1, parse TIFF IFD0 for orientation and IFD1
   for the embedded thumbnail. Thumbnails are used only when their orientation agrees
   with IFD0 — otherwise the decoder falls back to a scaled decode.
2. **Decode** (`jpeg.rs`): `jpeg-decoder` performs DCT shrink-on-load; output is converted
   to tightly packed RGBA8 (RGB24, L8, L16 and CMYK32 handled).
3. **Orientation**: `ImageBuf::oriented(1..8)` (parallel, tiled —
   [ADR-0005](docs/adr/0005-parallel-pixel-stages-before-a-c-codec.md)) maps every destination pixel to its source
   pixel, swapping dimensions for 5–8.
4. **ICC → sRGB**: `qcms` transforms embedded profiles to sRGB on the CPU, in row chunks
   that observe cancellation. Missing/malformed profiles are treated as sRGB; sRGB
   profiles are skipped to avoid needless matrix round-trips.
5. **Upload**: `Rgba8UnormSrgb` textures, so hardware converts sRGB texels to linear on
   sample. An image larger than one texture is split into tiles with a one-pixel border
   ([ADR-0023](docs/adr/0023-large-images-are-drawn-in-tiles.md)).
6. **Shader** (`image.wgsl`), all in linear light:
   `UV rotate/crop → C·2^EV → contrast around 18% grey → sRGB encode`.
7. **Output**: the swapchain is a linear `Bgra8Unorm` surface (egui's preferred format);
   the image shader therefore encodes sRGB explicitly. When a target is already
   `*Srgb` (headless selftest), the shader skips encoding and the hardware does it.

Display-P3 **input** is correctly converted to sRGB. P3/HDR **output** (wide-gamut
swapchain + colour-space negotiation) is future work; macOS colour-manages the sRGB
surface today.

### 5.3 Non-destructive sidecars

`photo.jpg` ↔ `photo.jpg.sidecar.json`:

```json
{
  "version": 1,
  "rotation_quarters": 1,
  "crop": { "x": 0.0, "y": 0.0, "width": 1.0, "height": 1.0 },
  "exposure_ev": 0.25,
  "contrast": 1.1,
  "updated_unix_ms": 1790000000000
}
```

* An `EditSession` is bound to one image path when it is opened. The edit stack can no
  longer be routed by reading a gallery cursor later: moving to the next image flushes
  the *previous* session's path first. This is the structural fix for edits being saved
  into the next image's sidecar.
* The session owns the 300 ms debounce, the flush-on-switch rule and shutdown. UI code
  only reports "edited"; it does not decide where or when to write.
* Write protocol: unique hidden temp file → `write_all` → `flush` → `sync_all` →
  `rename(target)` → best-effort parent-directory fsync. Temp files are removed on error.
* Writes run on one dedicated thread (`SidecarWriter`), keeping `fsync` off the render
  thread. Navigation, focus loss and quit flush immediately.
* `SidecarWriter` keeps an in-memory overlay of queued writes. Reopening an image before
  its `fsync` completes reads the queued stack, not a stale sidecar.
* A failed write is shown to the user and the edit stack is kept for the session
  ([ADR-0004](docs/adr/0004-report-failed-sidecar-writes.md)).
* A save is refused over a sidecar that is damaged or from a newer schema version, and
  inside photo library packages
  ([ADR-0011](docs/adr/0011-never-overwrite-what-pica-cannot-read.md)).
* Originals are never modified. Unknown JSON fields are ignored by serde; values are
  clamped on load and before every save.

### 5.4 Single-writer SQLite + hybrid sync (Phase 3a — not yet built)

The design is fixed: one process, one writer thread, `mpsc` mutations,
`journal_mode=WAL`, `synchronous=NORMAL`; `notify` events for latency plus a throttled
`(mtime_ns, size)` sweep for dropped events. The current gallery is an in-memory list so
Phase 1 has no database dependency; `rusqlite` and `notify` will be added with the
index.

### 5.5 Chunked thumbnail store (Phase 3b — not yet built)

Planned 128 MB append-only `thumb_block_XXXX.bin` packs of 256 px WebP thumbnails,
with `(file_id, block_id, offset, length, width, height, mtime_ns, is_deleted)` rows in
SQLite and background compaction when a block exceeds 30% dead bytes.

### 5.6 Windowing pragmatism

Borderless (`decorations: false`) dark window with an in-app title bar. Drag the top
46 px strip to move the window; `Close` / `Cmd+Q` quit; `Esc` steps back and then quits;
`F11` or `Ctrl+Cmd+F` toggles fullscreen;
`Cmd+M` minimises. Edges resize and a double-click on the strip maximises
([ADR-0026](docs/adr/0026-the-borderless-window-resizes-itself.md)). No per-pixel transparent overlay or click-through hit-testing.

---

## 6. View geometry

* `fit_scale = min(viewport / displayed_image)`.
* `zoom` is a multiplier over fit; display rect is centred at `viewport_center + pan`.
* Cursor-anchored zoom implements the handoff formula directly:

  ```
  new_origin = cursor − (cursor − old_origin) × (new_scale / old_scale)
  ```

  then pan is clamped so the image cannot be dragged away when it is larger than the
  viewport, and is centred when smaller.
* View geometry always uses the **logical, full-resolution, orientation-corrected image
  dimensions** (`DecodedFrame::logical_dimensions`), never the preview texture size — this
  keeps the zoom readout honest and makes a preview occupy exactly the same rect as the
  eventual full-res frame.
* Crop is applied before rotation: odd quarter turns swap the cropped width/height.
* Unit tests cover fit, anchor invariance, limits, clamping, actual-pixel zoom, crop and
  rotation-aware dimensions.

---

## 7. Threading model

| Thread | Responsibility |
|---|---|
| winit/main | input, egui, GPU submit/present, cache bookkeeping |
| `pica-scan` (per scan) | folder walk |
| `pica-library` | listing the photo library |
| watcher (`notify`) | filesystem events for the open folder |
| `pica-decode-N` (2–6) | header parse, decode, orientation, ICC, result send |
| `pica-sidecar-writer` | atomic JSON writes and fsync |
| `pica-export` (per export) | full decode, bake, encode, write |
| Phase 3 indexer/watcher | SQLite writer, filesystem sweep |

No shared mutable pixel buffers cross threads; decoded frames are moved by value and then
shared as `Arc<DecodedFrame>` through the CPU cache.

---

## 8. Testing and verification

* `cargo test --workspace`: orientation matrices, TIFF/thumbnail parsing,
  DCT scaling, EXIF orientation end-to-end, ICC (Display P3 → sRGB with a real system
  profile), cancellation, priority ordering, LRU accounting, sidecar crash-safety,
  view maths, egui sizing behaviour, gallery sorting, bare-filename resolution,
  edit-session isolation/debounce, prefetch policy, fit targets, size-aware quality
  upgrades, and decode-request coalescing.
* `pica --selftest photo.jpg` — creates a Metal/Vulkan/DX12 device, decodes, renders
  through the real shader, and asserts:
  * output is not black;
  * +1.5 EV increases mean luma;
  * 90° rotation matches the CPU coordinate map **pixel-exactly** (max diff 0);
  * a 50% crop rendered at half size matches the source quadrant **pixel-exactly**.
  It writes a PNG for inspection.
* `PICA_SCREENSHOT=/path.png PICA_SMOKE_MS=3000 pica photo.jpg` — real window/event-loop
  smoke test; captures the composed frame (offscreen if the window is occluded).
* Measured on an M2 Max in a debug build: 2400×1600 JPEG preview ≈ 9 ms, full-res ≈ 31 ms.
  Release builds are faster.
* Measured launch and held-key numbers are in [`HANDOFF.md`](HANDOFF.md).

---

## 9. Deliberate decisions / limitations

* **One path per launch / drag-and-drop.** Folders are scanned in the background with a
  bounded walk ([ADR-0013](docs/adr/0013-open-folders-recursively-and-explain.md)) and
  watched for changes
  ([ADR-0020](docs/adr/0020-follow-the-folder-from-a-background-scan.md)).
* **A lost GPU device is rebuilt** from the frames in memory
  ([ADR-0024](docs/adr/0024-rebuild-graphics-after-a-lost-device.md)).
* **No database in Phase 1.** A directory scan is fast enough for MVP and makes the
  viewer usable immediately; Phase 3a introduces the index without changing the UI API.
* **Crop rect is in the sidecar and shader but has no drag handles.** Exposure, contrast
  and rotation are fully wired.
* **Export** writes a new file with edits baked in on the CPU
  ([ADR-0009](docs/adr/0009-export-bakes-edits-on-the-cpu.md)); it converts to sRGB and
  carries EXIF, plus XMP and IPTC from JPEG sources
  ([ADR-0029](docs/adr/0029-exports-keep-captions-and-keywords.md)).
* **Display P3 output** is future work; P3 input is converted to sRGB.
* **Thumbnail compression** for the Phase 3 pack store is not yet implemented; current
  previews are decoded on demand rather than stored.
* **HEIC on macOS only**, through ImageIO
  ([ADR-0017](docs/adr/0017-apple-frameworks-in-their-own-crate.md)). No AVIF or RAW; the
  `FormatDecoder` registry is where they would be added.
* **Full resolution is a zoom action.** Pica does not decode every step at full size; the
  fit view uses the DCT-scaled screen-fit frame. This is intentional after the perf pass.
* **Remaining perf work:** held-key stepping on Linux and Windows; a thumbnail cache.

---

## 10. Roadmap status

| Phase | Item | Status |
|---|---|---|
| 1 | Borderless winit + wgpu window | done |
| 1 | JPEG DCT scaled decode, EXIF orientation, ICC | done |
| 1 | Cancellable priority prefetch, CPU/GPU LRU | done |
| 1 | Keyboard nav, cursor-anchored zoom/pan | done |
| 2 | WGSL exposure/contrast/rotation/crop | done |
| 2 | egui adjustment UI | done (crop handles pending) |
| 2 | Debounced atomic sidecars | done |
| 2 | Background export | done |
| 3a | SQLite index + single writer | not started |
| 3a | notify + reconciliation sweep | not started |
| 3a | Virtualized thumbnail grid | not started |
| 3b | 128 MB WebP thumbnail packs + compaction | not started |
| 3b | PNG/GIF/WebP/BMP/TIFF decoding | done |
| 3b | HEIC decoding (macOS) | done |
| 3b | AVIF/RAW decoders | not started |
| 3b | macOS Photos (PhotoKit, read-only source) | done, not yet tried against a real library |
| – | Display P3 output | not started |
