---
status: accepted
---

# Export bakes edits on the CPU into a new file

Export decodes the photo at full size, applies crop, rotation, exposure and contrast in `pica-core`, and writes a new file next to the original, never replacing an existing one. Exposure and contrast are per-channel functions of the stored value, so a 256-entry table reproduces the shader's linear-light maths exactly; the GPU self-test compares the two. JPEG sources export as JPEG (quality 92) and keep their EXIF data, with orientation, pixel dimensions and colour space corrected. Data that would show the unedited picture is blanked: the embedded thumbnail always, and the maker note, which can hold a preview, when the export is cropped. Other formats export as PNG, which keeps transparency.

## Considered options

- **Render on the GPU and read back.** Shares the shader, but needs tiling for images beyond the texture limit and cannot be tested without a GPU.
- **Rewrite the original in place.** Breaks the promise that originals are never modified.

## Consequences

- Any new adjustment must be written twice, in the shader and in the exporter, and covered by the self-test.
- Exports are converted to sRGB; wide-gamut colour from the source is not preserved.
- Metadata outside EXIF (XMP, IPTC) is not carried over.
