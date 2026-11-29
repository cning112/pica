---
status: accepted
---

# Exported copies keep captions, keywords and ratings

An export carried EXIF and silently dropped XMP and IPTC, where captions, keywords, ratings and credits live. From a JPEG source (a file, or a library picture stored as JPEG) the XMP packet and the IPTC record are now copied. Anything that shows the picture as it was before editing is removed, as ADR-0009 removes the EXIF thumbnail: XMP thumbnails, the extended XMP that holds phones' depth and alternative images, and every Photoshop resource other than IPTC. XMP orientation is set to upright, since the pixels already are.

## Considered options

- **Copy the segments byte for byte.** Keeps old thumbnails, so a cropped-out part would travel with the copy.
- **A full XMP library.** Correct for any packet, but a large dependency for removing four things.

## Consequences

- XMP is edited as text; a packet that cannot be read as UTF-8 is left out.
- HEIC sources still contribute EXIF only.
