---
status: accepted
---

# Speed up the pixel stages in Rust before adopting a C codec

On a 24 MP photo, the work after JPEG decoding was often larger than the decode itself: converting a Display P3 image to sRGB took 226 ms and rotating a portrait photo 104 ms at full size (152 ms for the decode; Apple M2 Max). RGB-to-RGBA expansion, EXIF orientation and ICC conversion therefore run in parallel on rayon's global pool, which `jpeg-decoder` already uses, with orientation also working in cache-sized tiles.

## Considered options

- **libjpeg-turbo.** The largest remaining gain (full decode about 148 → 82 ms, half 94 → 66 ms in an earlier benchmark), but everyone building from source would need a C toolchain, CMake and, on x86, NASM. Revisit if navigation targets are still missed.
- **Orientation and colour in the shader.** Removes the CPU cost entirely, but decoded frames would no longer be display-ready, which view geometry, crop, thumbnails and a future export all rely on.

## Consequences

- Concurrent decode jobs share one pool, so a stage is fastest when little else is decoding.
- Cancellation is still checked between chunks.
