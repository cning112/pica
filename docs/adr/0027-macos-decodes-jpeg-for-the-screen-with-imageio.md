---
status: accepted
---

# macOS decodes screen-size JPEG with ImageIO

Stepping with a held key showed Display P3 photos (what iPhones save as JPEG) sharp in almost none of its steps: a screen-size decode took longer than the lead the prefetcher has. On macOS that decode now goes through ImageIO, which on a 24-megapixel P3 file took 78 ms against 118 ms, with the colour conversion included, and returns a picture exactly screen-sized, so the upload is smaller too. Previews and full-size decodes, which export uses, still go through `jpeg-decoder`. A file without an end marker near its end is also left to `jpeg-decoder`, because ImageIO draws a truncated file in part without saying so. This settles, for macOS, the codec question ADR-0005 left open.

## Considered options

- **libjpeg-turbo.** Fast everywhere, but a C library to build on three platforms.
- **Convert colour on the GPU.** The conversion is only about 9 ms of the time; the decode is the rest.
- **ImageIO for every decode.** Export and 1:1 would then differ between platforms for little gain, since neither is on the stepping path.

## Consequences

- The two decoders differ by at most a few levels in nearly all pixels, which zooming can reveal in principle.
- Files with much data after the picture, such as motion photos, take the slower path.
- Linux and Windows are unchanged.
