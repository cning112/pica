---
status: accepted
---

# PNG, GIF, WebP, BMP and TIFF decode through the `image` crate

These formats are decoded by one `FormatDecoder` in `pica-core` built on the pure-Rust `image` crate. None offers JPEG's scaled decode, so a screen-size request decodes every pixel and then averages blocks down by 2, 4 or 8, the same sizes a JPEG decode would produce. They report no quick preview: the viewer shows the screen-size result directly, so each file is decoded once. Alpha is kept in the decoded frame, and the shader draws transparent areas over a checkerboard.

## Considered options

- **libvips or ImageMagick.** Faster and broader, but C libraries to install on every platform.
- **Platform decoders (ImageIO, WIC).** Would add HEIC on some systems, with a separate implementation and behaviour per platform.
- **Flattening transparency while decoding.** Simpler to draw, but loses alpha before any future export.

## Consequences

- The 120-megapixel limit applies to the stored image, since it is always decoded whole.
- A decode in progress cannot be cancelled; the result is discarded.
- Animated files show their first frame.
- HEIC, AVIF and camera RAW remain unsupported.
