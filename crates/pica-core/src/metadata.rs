//! Minimal, allocation-conscious JPEG metadata access.
//!
//! Three things are needed *before* (or alongside) decoding:
//!  * EXIF orientation, so pixels can be normalized immediately;
//!  * the embedded EXIF thumbnail, used for the level-0 preview;
//!  * the embedded ICC profile, used for colour management.
//!
//! JPEG stores EXIF in an APP1 segment and ICC in APP2 segments. `jpeg-decoder`
//! already reassembles ICC chunks for us; the EXIF segment is scanned directly
//! here so orientation and the thumbnail are available before the main decode
//! starts (which is what makes the level-0 preview possible at all).

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use crate::error::{PicaError, Result};

/// Orientation plus the (optional) embedded thumbnail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExifInfo {
    /// EXIF orientation of the primary image; 1 (normal) when absent/invalid.
    pub orientation: u16,
    pub thumbnail: Option<ExifThumbnail>,
}

impl Default for ExifInfo {
    fn default() -> Self {
        Self {
            orientation: 1,
            thumbnail: None,
        }
    }
}

/// JPEG bytes of the EXIF thumbnail plus the orientation it was stored with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExifThumbnail {
    pub jpeg: Vec<u8>,
    /// Orientation declared in IFD1 (or inherited from IFD0).
    pub orientation: u16,
}

/// The TIFF-structured EXIF block of a file, whether it is a JPEG or a
/// container such as HEIC. Missing or malformed EXIF yields `Ok(None)`.
pub fn read_exif_payload(path: &Path) -> Result<Option<Vec<u8>>> {
    if let Some(payload) = read_jpeg_exif_payload(path)? {
        return Ok(Some(payload));
    }
    let file = File::open(path).map_err(|e| PicaError::io(path, e))?;
    Ok(exif_in_container(&mut BufReader::new(file)))
}

/// The EXIF block of an image held in memory.
pub fn exif_payload_from_bytes(bytes: &[u8]) -> Option<Vec<u8>> {
    exif_in_container(&mut std::io::Cursor::new(bytes))
}

fn exif_in_container(reader: &mut (impl std::io::BufRead + std::io::Seek)) -> Option<Vec<u8>> {
    let found = exif::Reader::new().read_from_container(reader);
    found.ok().map(|found| found.buf().to_vec())
}

/// Scans a JPEG file's header segments and returns the TIFF/EXIF payload.
///
/// Only the header is read (the scan stops at SOS), so this is cheap even for
/// large images. Missing or malformed EXIF yields `Ok(None)`; an I/O failure is
/// reported so the caller can distinguish "no metadata" from "unreadable file".
fn read_jpeg_exif_payload(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = File::open(path).map_err(|e| PicaError::io(path, e))?;
    let mut found = None;
    for_each_jpeg_segment(&mut BufReader::new(file), &[0xE1], |_, payload| {
        // XMP and other APP1 payloads are passed over.
        found = payload.strip_prefix(b"Exif\0\0").map(<[u8]>::to_vec);
        found.is_none()
    })
    .map_err(|e| PicaError::io(path, e))?;
    Ok(found)
}

/// Calls `visit` with each header segment whose marker is in `wanted`, until it
/// returns false or the picture data begins. Anything that is not a well formed
/// JPEG simply ends the walk.
pub(crate) fn for_each_jpeg_segment(
    reader: &mut (impl Read + Seek),
    wanted: &[u8],
    mut visit: impl FnMut(u8, &[u8]) -> bool,
) -> std::io::Result<()> {
    let mut magic = [0u8; 2];
    if reader.read_exact(&mut magic).is_err() || magic != [0xFF, 0xD8] {
        return Ok(());
    }

    loop {
        let mut byte = [0u8; 1];
        if reader.read_exact(&mut byte).is_err() {
            return Ok(());
        }
        if byte[0] != 0xFF {
            // Not where a marker should start; resynchronise on the next 0xFF.
            continue;
        }

        // Skip fill bytes (`0xFF 0xFF ...`) and find the actual marker code.
        let marker = loop {
            if reader.read_exact(&mut byte).is_err() {
                return Ok(());
            }
            if byte[0] != 0xFF {
                break byte[0];
            }
        };

        // Standalone markers carry no length field.
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            // End of image / start of scan: the header is over.
            return Ok(());
        }

        let mut len_bytes = [0u8; 2];
        if reader.read_exact(&mut len_bytes).is_err() {
            return Ok(());
        }
        let len = u16::from_be_bytes(len_bytes);
        if len < 2 {
            return Ok(());
        }
        let payload_len = usize::from(len - 2);

        if wanted.contains(&marker) {
            let mut payload = vec![0u8; payload_len];
            if reader.read_exact(&mut payload).is_err() || !visit(marker, &payload) {
                return Ok(());
            }
        } else {
            reader.seek(SeekFrom::Current(payload_len as i64))?;
        }
    }
}

/// Parses orientation and the embedded thumbnail out of a TIFF/EXIF block.
///
/// Orientation is read through `kamadak-exif` (well-tested against real camera
/// files); the IFD1 thumbnail offsets are read by the small TIFF walker below
/// because `kamadak-exif` intentionally does not expose raw thumbnail bytes.
pub fn parse_exif(tiff: &[u8]) -> ExifInfo {
    let manual_orientation = Tiff::new(tiff)
        .and_then(|t| t.primary_orientation())
        .unwrap_or(1);
    let orientation = read_orientation_kamadak(tiff).unwrap_or(manual_orientation);
    let orientation = normalize_orientation(orientation);

    let thumbnail = Tiff::new(tiff).and_then(|t| t.thumbnail(orientation));
    ExifInfo {
        orientation,
        thumbnail,
    }
}

/// Convenience: scan + parse in one call.
pub fn read_exif(path: &Path) -> Result<ExifInfo> {
    match read_jpeg_exif_payload(path)? {
        Some(tiff) => Ok(parse_exif(&tiff)),
        None => Ok(ExifInfo::default()),
    }
}

fn normalize_orientation(value: u32) -> u16 {
    if (1..=8).contains(&value) {
        value as u16
    } else {
        1
    }
}

fn read_orientation_kamadak(tiff: &[u8]) -> Option<u32> {
    let mut reader = exif::Reader::new();
    reader.continue_on_error(true);
    let exif = reader.read_raw(tiff.to_vec()).ok()?;
    let field = exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?;
    field.value.get_uint(0)
}

/// A tiny bounds-checked TIFF reader. Only what EXIF IFD0/IFD1 need.
struct Tiff<'a> {
    data: &'a [u8],
    le: bool,
}

#[derive(Debug, Clone, Copy)]
struct IfdEntry {
    tag: u16,
    /// Offset of the 12-byte entry itself, used to read inline values.
    entry_offset: usize,
}

struct Ifd {
    entries: Vec<IfdEntry>,
    next_offset: u32,
}

impl<'a> Tiff<'a> {
    fn new(data: &'a [u8]) -> Option<Self> {
        if data.len() < 8 {
            return None;
        }
        let le = match &data[0..2] {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let tiff = Self { data, le };
        // The magic 42 at offset 2 is what distinguishes TIFF from other payloads.
        if tiff.u16(2)? != 42 {
            return None;
        }
        Some(tiff)
    }

    fn u16(&self, offset: usize) -> Option<u16> {
        let bytes = self.data.get(offset..offset + 2)?;
        Some(if self.le {
            u16::from_le_bytes([bytes[0], bytes[1]])
        } else {
            u16::from_be_bytes([bytes[0], bytes[1]])
        })
    }

    fn u32(&self, offset: usize) -> Option<u32> {
        let bytes = self.data.get(offset..offset + 4)?;
        Some(if self.le {
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        } else {
            u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        })
    }

    fn ifd(&self, offset: u32) -> Option<Ifd> {
        let offset = usize::try_from(offset).ok()?;
        let count = usize::from(self.u16(offset)?);
        // Guard against a corrupt count causing a huge allocation.
        if count > 4096 {
            return None;
        }
        let entries_start = offset.checked_add(2)?;
        let entries_end = entries_start.checked_add(count.checked_mul(12)?)?;
        if entries_end > self.data.len() {
            return None;
        }

        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let base = entries_start + i * 12;
            entries.push(IfdEntry {
                tag: self.u16(base)?,
                entry_offset: base,
            });
        }
        let next_offset = self.u32(entries_end).unwrap_or(0);
        Some(Ifd {
            entries,
            next_offset,
        })
    }

    fn primary_orientation(&self) -> Option<u32> {
        let ifd0_offset = self.u32(4)?;
        let ifd0 = self.ifd(ifd0_offset)?;
        let entry = ifd0.entries.iter().find(|e| e.tag == 0x0112)?;
        Some(u32::from(self.u16(entry.entry_offset + 8)?))
    }

    /// Reads the value field of an entry that is known to hold a LONG.
    fn entry_long(&self, entry: &IfdEntry) -> Option<u32> {
        self.u32(entry.entry_offset + 8)
    }

    fn thumbnail(&self, primary_orientation: u16) -> Option<ExifThumbnail> {
        let ifd0_offset = self.u32(4)?;
        let ifd0 = self.ifd(ifd0_offset)?;
        if ifd0.next_offset == 0 {
            return None;
        }
        let ifd1 = self.ifd(ifd0.next_offset)?;

        let thumb_orientation = ifd1
            .entries
            .iter()
            .find(|e| e.tag == 0x0112)
            .and_then(|e| self.u16(e.entry_offset + 8))
            .map(|v| normalize_orientation(u32::from(v)))
            .unwrap_or(primary_orientation);

        // The invariant from the handoff: only trust the thumbnail when its
        // orientation agrees with the primary image. Otherwise it would appear
        // rotated relative to the decoded main image.
        if thumb_orientation != primary_orientation {
            return None;
        }

        let offset = ifd1
            .entries
            .iter()
            .find(|e| e.tag == 0x0201)
            .and_then(|e| self.entry_long(e))?;
        let length = ifd1
            .entries
            .iter()
            .find(|e| e.tag == 0x0202)
            .and_then(|e| self.entry_long(e))?;

        let start = usize::try_from(offset).ok()?;
        let length = usize::try_from(length).ok()?;
        let end = start.checked_add(length)?;
        if length == 0 || end > self.data.len() {
            return None;
        }
        let jpeg = &self.data[start..end];
        if !jpeg.starts_with(&[0xFF, 0xD8]) {
            return None;
        }

        Some(ExifThumbnail {
            jpeg: jpeg.to_vec(),
            orientation: thumb_orientation,
        })
    }
}

const TAG_ORIENTATION: u16 = 0x0112;
const TAG_THUMBNAIL_OFFSET: u16 = 0x0201;
const TAG_THUMBNAIL_LENGTH: u16 = 0x0202;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_MAKER_NOTE: u16 = 0x927C;
const TAG_COLOUR_SPACE: u16 = 0xA001;
const TAG_PIXEL_X: u16 = 0xA002;
const TAG_PIXEL_Y: u16 = 0xA003;

/// Adapts a photo's EXIF block to an exported copy of `size` upright sRGB
/// pixels. Entries keep their offsets, so values are patched in place; data
/// that would show the unedited picture is zeroed: the thumbnail always, and
/// the maker note too when `cropped`.
///
/// `None` if the block cannot be parsed, in which case it should be dropped.
pub fn exif_for_export(tiff: &[u8], size: (u32, u32), cropped: bool) -> Option<Vec<u8>> {
    let reader = Tiff::new(tiff)?;
    let ifd0_offset = reader.u32(4)?;
    let ifd0 = reader.ifd(ifd0_offset)?;
    let mut out = tiff.to_vec();
    let le = reader.le;

    let zero = |out: &mut [u8], start: usize, length: usize| {
        if let Some(bytes) = start
            .checked_add(length)
            .and_then(|end| out.get_mut(start..end))
        {
            bytes.fill(0);
        }
    };
    // Writes a SHORT or LONG that is stored inside its 12-byte entry.
    let set = |out: &mut [u8], entry: &IfdEntry, value: u32| {
        let at = entry.entry_offset + 8;
        let short = reader.u16(entry.entry_offset + 2) == Some(3);
        let bytes = match (short, le) {
            (true, true) => {
                let [a, b] = (value.min(u32::from(u16::MAX)) as u16).to_le_bytes();
                [a, b, 0, 0]
            }
            (true, false) => {
                let [a, b] = (value.min(u32::from(u16::MAX)) as u16).to_be_bytes();
                [a, b, 0, 0]
            }
            (false, true) => value.to_le_bytes(),
            (false, false) => value.to_be_bytes(),
        };
        if let Some(slot) = out.get_mut(at..at + 4) {
            slot.copy_from_slice(&bytes);
        }
    };

    for entry in &ifd0.entries {
        if entry.tag == TAG_ORIENTATION {
            set(&mut out, entry, 1);
        }
    }

    if let Some(exif) = ifd0
        .entries
        .iter()
        .find(|e| e.tag == TAG_EXIF_IFD)
        .and_then(|e| reader.entry_long(e))
        .and_then(|offset| reader.ifd(offset))
    {
        for entry in &exif.entries {
            match entry.tag {
                TAG_COLOUR_SPACE => set(&mut out, entry, 1),
                TAG_PIXEL_X => set(&mut out, entry, size.0),
                TAG_PIXEL_Y => set(&mut out, entry, size.1),
                TAG_MAKER_NOTE if cropped => {
                    // An UNDEFINED array: count bytes at the stored offset.
                    let length = reader.u32(entry.entry_offset + 4)? as usize;
                    if length > 4 {
                        zero(&mut out, reader.entry_long(entry)? as usize, length);
                    }
                }
                _ => {}
            }
        }
    }

    if ifd0.next_offset != 0 {
        if let Some(ifd1) = reader.ifd(ifd0.next_offset) {
            let value = |tag| {
                ifd1.entries
                    .iter()
                    .find(|e| e.tag == tag)
                    .and_then(|e| reader.entry_long(e))
            };
            if let (Some(start), Some(length)) =
                (value(TAG_THUMBNAIL_OFFSET), value(TAG_THUMBNAIL_LENGTH))
            {
                zero(&mut out, start as usize, length as usize);
            }
        }
        // Unlink the thumbnail directory.
        let next = ifd0_offset as usize + 2 + ifd0.entries.len() * 12;
        zero(&mut out, next, 4);
    }
    Some(out)
}

/// Builds a minimal little-endian TIFF/EXIF block. Test utility, also useful
/// for generating fixtures in integration tests.
#[doc(hidden)]
pub fn build_tiff(orientation: u16, thumbnail: Option<&[u8]>) -> Vec<u8> {
    // Layout: header (8) | IFD0 (2 + 12 + 4) | IFD1 (2 + 3*12 + 4) | thumb
    let mut out = Vec::new();
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes()); // IFD0 at 8

    // IFD0: one Orientation SHORT entry.
    let ifd0_offset = 8usize;
    let ifd1_offset = ifd0_offset + 2 + 12 + 4;
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation
    out.extend_from_slice(&3u16.to_le_bytes()); // SHORT
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&u32::from(orientation).to_le_bytes()); // inline value
    out.extend_from_slice(&(ifd1_offset as u32).to_le_bytes()); // next IFD

    // IFD1: Orientation, JPEGInterchangeFormat, JPEGInterchangeFormatLength.
    let thumb_offset = ifd1_offset + 2 + 3 * 12 + 4;
    let thumb_len = thumbnail.map(|t| t.len()).unwrap_or(0) as u32;
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&0x0112u16.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&u32::from(orientation).to_le_bytes());
    out.extend_from_slice(&0x0201u16.to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes()); // LONG
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(thumb_offset as u32).to_le_bytes());
    out.extend_from_slice(&0x0202u16.to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&thumb_len.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // no next IFD
    if let Some(thumb) = thumbnail {
        out.extend_from_slice(thumb);
    }
    out
}

/// Wraps a TIFF/EXIF payload in a JPEG APP1 segment (`Exif\0\0` prefix) so it
/// can be spliced into a JPEG immediately after the SOI marker.
#[doc(hidden)]
pub fn build_app1_segment(tiff: &[u8]) -> Vec<u8> {
    let payload_len = 2 + 6 + tiff.len(); // length field + "Exif\0\0" + TIFF
    let mut out = Vec::with_capacity(payload_len + 2);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&(payload_len as u16).to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(tiff);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Big-endian block: IFD0 → Exif IFD holding colour space, width and a
    /// 16-byte maker note.
    fn tiff_with_exif_ifd() -> Vec<u8> {
        fn entry(out: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: [u8; 4]) {
            out.extend_from_slice(&tag.to_be_bytes());
            out.extend_from_slice(&kind.to_be_bytes());
            out.extend_from_slice(&count.to_be_bytes());
            out.extend_from_slice(&value);
        }
        let mut out = b"MM\0\x2a\0\0\0\x08".to_vec();
        out.extend_from_slice(&1u16.to_be_bytes()); // IFD0 at 8
        entry(&mut out, TAG_EXIF_IFD, 4, 1, 26u32.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(out.len(), 26);
        out.extend_from_slice(&3u16.to_be_bytes()); // Exif IFD
        entry(&mut out, TAG_COLOUR_SPACE, 3, 1, [0xFF, 0xFF, 0, 0]);
        entry(&mut out, TAG_PIXEL_X, 4, 1, 6000u32.to_be_bytes());
        entry(&mut out, TAG_MAKER_NOTE, 7, 16, 68u32.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(out.len(), 68);
        out.extend_from_slice(b"PREVIEW-OF-PHOTO");
        out
    }

    #[test]
    fn export_corrects_the_exif_directory() {
        let source = tiff_with_exif_ifd();
        let out = exif_for_export(&source, (300, 200), false).unwrap();
        assert_eq!(out.len(), source.len());
        // Colour space became sRGB, the width matches the export.
        assert_eq!(&out[36..40], &[0, 1, 0, 0]);
        assert_eq!(&out[48..52], &300u32.to_be_bytes());
        // An uncropped export keeps the maker note.
        assert_eq!(&out[68..], b"PREVIEW-OF-PHOTO");
    }

    #[test]
    fn cropped_export_blanks_the_maker_note() {
        let out = exif_for_export(&tiff_with_exif_ifd(), (300, 200), true).unwrap();
        assert_eq!(&out[68..], &[0u8; 16]);
    }

    #[test]
    fn export_survives_truncated_exif() {
        let whole = tiff_with_exif_ifd();
        for length in 0..whole.len() {
            let _ = exif_for_export(&whole[..length], (1, 1), true);
        }
    }

    #[test]
    fn parses_orientation_big_and_little_endian() {
        let tiff = build_tiff(6, None);
        assert_eq!(parse_exif(&tiff).orientation, 6);

        // Hand-build a big-endian variant of the same IFD0-only block.
        let mut be = Vec::new();
        be.extend_from_slice(b"MM");
        be.extend_from_slice(&42u16.to_be_bytes());
        be.extend_from_slice(&8u32.to_be_bytes());
        be.extend_from_slice(&1u16.to_be_bytes());
        be.extend_from_slice(&0x0112u16.to_be_bytes());
        be.extend_from_slice(&3u16.to_be_bytes());
        be.extend_from_slice(&1u32.to_be_bytes());
        be.extend_from_slice(&3u16.to_be_bytes());
        be.extend_from_slice(&0u16.to_be_bytes());
        be.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(parse_exif(&be).orientation, 3);
    }

    #[test]
    fn invalid_orientation_falls_back_to_one() {
        let tiff = build_tiff(99, None);
        assert_eq!(parse_exif(&tiff).orientation, 1);
    }

    #[test]
    fn extracts_thumbnail_when_orientation_matches() {
        let fake_jpeg = [0xFF, 0xD8, 0xFF, 0xD9];
        let tiff = build_tiff(6, Some(&fake_jpeg));
        let info = parse_exif(&tiff);
        let thumb = info.thumbnail.expect("thumbnail should be extracted");
        assert_eq!(thumb.jpeg, fake_jpeg);
        assert_eq!(thumb.orientation, 6);
    }

    #[test]
    fn rejects_non_tiff_payloads() {
        assert_eq!(parse_exif(b"not a tiff block").orientation, 1);
        assert_eq!(parse_exif(&[]).orientation, 1);
    }

    #[test]
    fn rejects_out_of_bounds_thumbnail_offsets() {
        let fake_jpeg = [0xFF, 0xD8, 0xFF, 0xD9];
        let mut tiff = build_tiff(1, Some(&fake_jpeg));
        // IFD0 is 18 bytes (header 8 + IFD 18), IFD1 starts at 26; its second
        // entry (JPEGInterchangeFormat) starts at 40 and its value field at 48.
        tiff[48..52].copy_from_slice(&0xFFFF_FF00u32.to_le_bytes());
        assert!(parse_exif(&tiff).thumbnail.is_none());
    }
}
