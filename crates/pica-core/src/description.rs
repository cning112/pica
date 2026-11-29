//! Captions, keywords and the like (XMP and IPTC), carried into exported JPEGs
//! without anything that shows the picture before it was edited (ADR-0029).

use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::Path;

use crate::error::{PicaError, Result};
use crate::metadata::for_each_jpeg_segment;

const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const PHOTOSHOP: &[u8] = b"Photoshop 3.0\0";
/// The IPTC record among Photoshop's image resources.
const IPTC: u16 = 0x0404;
/// The most a segment can hold after its length field.
const MAX_PAYLOAD: usize = 65_533;

/// The segments to put into an export of the JPEG at `path`, ready to write.
/// A file that is not a JPEG has none.
pub fn from_jpeg_file(path: &Path) -> Result<Vec<Vec<u8>>> {
    let file = File::open(path).map_err(|e| PicaError::io(path, e))?;
    collect(&mut BufReader::new(file)).map_err(|e| PicaError::io(path, e))
}

/// [`from_jpeg_file`] for a picture held in memory.
pub fn from_jpeg_bytes(bytes: &[u8]) -> Vec<Vec<u8>> {
    collect(&mut Cursor::new(bytes)).unwrap_or_default()
}

fn collect(reader: &mut (impl std::io::Read + std::io::Seek)) -> std::io::Result<Vec<Vec<u8>>> {
    let mut xmp = None;
    // Photoshop data too large for one segment continues in the next.
    let mut resources = Vec::new();
    for_each_jpeg_segment(reader, &[0xE1, 0xED], |marker, payload| {
        if marker == 0xE1 {
            if let Some(packet) = payload.strip_prefix(XMP) {
                xmp = xmp.take().or_else(|| clean_xmp(packet));
            }
        } else if let Some(part) = payload.strip_prefix(PHOTOSHOP) {
            resources.extend_from_slice(part);
        }
        true
    })?;

    let mut segments = Vec::new();
    if let Some(packet) = xmp {
        segments.extend(segment(0xE1, &[XMP, packet.as_bytes()]));
    }
    if let Some(record) = iptc_resource(&resources) {
        segments.extend(segment(0xED, &[PHOTOSHOP, &record]));
    }
    Ok(segments)
}

/// A whole segment, or nothing if the parts do not fit in one.
fn segment(marker: u8, parts: &[&[u8]]) -> Option<Vec<u8>> {
    let length: usize = parts.iter().map(|part| part.len()).sum();
    if length > MAX_PAYLOAD {
        return None;
    }
    let mut out = vec![0xFF, marker];
    out.extend_from_slice(&u16::try_from(length + 2).ok()?.to_be_bytes());
    parts.iter().for_each(|part| out.extend_from_slice(part));
    Some(out)
}

/// The IPTC resource alone, in the layout it was found in.
fn iptc_resource(mut resources: &[u8]) -> Option<Vec<u8>> {
    while resources.len() >= 12 && resources.starts_with(b"8BIM") {
        let id = u16::from_be_bytes([resources[4], resources[5]]);
        // A length-prefixed name, padded so that both together are even.
        let name = (usize::from(resources[6]) + 1).next_multiple_of(2);
        let size_at = 6 + name;
        let size = resources.get(size_at..size_at + 4)?;
        let size = u32::from_be_bytes(size.try_into().ok()?) as usize;
        let end = (size_at + 4).checked_add(size)?;
        if end > resources.len() {
            return None;
        }
        let padded = end.next_multiple_of(2);
        if id == IPTC {
            let mut record = resources[..end].to_vec();
            record.resize(padded, 0);
            return Some(record);
        }
        resources = resources.get(padded..)?;
    }
    None
}

/// The packet upright and without pictures of its own.
fn clean_xmp(packet: &[u8]) -> Option<String> {
    let mut text = std::str::from_utf8(packet).ok()?.to_string();
    for name in ["xmp:Thumbnails", "xap:Thumbnails"] {
        remove_elements(&mut text, name)?;
    }
    // It points at extended XMP, which is not copied.
    remove_elements(&mut text, "xmpNote:HasExtendedXMP")?;
    remove_attribute(&mut text, "xmpNote:HasExtendedXMP");
    for quote in ['"', '\''] {
        for turned in 2..=8 {
            text = text.replace(
                &format!("tiff:Orientation={quote}{turned}{quote}"),
                &format!("tiff:Orientation={quote}1{quote}"),
            );
        }
    }
    for turned in 2..=8 {
        text = text.replace(
            &format!("<tiff:Orientation>{turned}</tiff:Orientation>"),
            "<tiff:Orientation>1</tiff:Orientation>",
        );
    }
    Some(text)
}

/// Removes every `<name …>…</name>` and `<name …/>`. `None` if one is not
/// closed, in which case nothing can be promised about the packet.
fn remove_elements(text: &mut String, name: &str) -> Option<()> {
    let open = format!("<{name}");
    while let Some(start) = text.find(&open) {
        let tag_end = start + text[start..].find('>')? + 1;
        let end = if text[..tag_end].ends_with("/>") {
            tag_end
        } else {
            let close = format!("</{name}>");
            tag_end + text[tag_end..].find(&close)? + close.len()
        };
        text.replace_range(start..end, "");
    }
    Some(())
}

fn remove_attribute(text: &mut String, name: &str) {
    for quote in ['"', '\''] {
        let open = format!("{name}={quote}");
        while let Some(start) = text.find(&open) {
            let value = start + open.len();
            let Some(length) = text[value..].find(quote) else {
                return;
            };
            text.replace_range(start..value + length + 1, "");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resource(id: u16, data: &[u8]) -> Vec<u8> {
        let mut out = b"8BIM".to_vec();
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn jpeg(segments: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        segments.iter().for_each(|s| out.extend_from_slice(s));
        out.extend_from_slice(&[0xFF, 0xDA, 0, 2, 0xFF, 0xD9]);
        out
    }

    #[test]
    fn captions_survive_and_old_pictures_do_not() {
        let xmp = concat!(
            r#"<rdf:Description tiff:Orientation="6" xmpNote:HasExtendedXMP="ABC">"#,
            "<dc:description>Sea wall</dc:description>",
            "<xmp:Thumbnails><rdf:li>/9j/OLDPICTURE</rdf:li></xmp:Thumbnails>",
            "</rdf:Description>",
        );
        let mut photoshop = resource(0x040C, b"OLDTHUMBNAIL");
        photoshop.extend(resource(IPTC, b"\x1c\x02\x19\x00\x05harbo"));
        let source = jpeg(&[
            segment(0xE1, &[XMP, xmp.as_bytes()]).unwrap(),
            segment(0xE1, &[b"http://ns.adobe.com/xmp/extension/\0", b"DEPTH"]).unwrap(),
            segment(0xED, &[PHOTOSHOP, &photoshop]).unwrap(),
        ]);

        let kept = from_jpeg_bytes(&source).concat();
        let has = |needle: &[u8]| kept.windows(needle.len()).any(|w| w == needle);

        assert!(has(b"Sea wall"));
        assert!(has(b"harbo"));
        assert!(has(br#"tiff:Orientation="1""#));
        for gone in [
            &b"OLDPICTURE"[..],
            b"OLDTHUMBNAIL",
            b"DEPTH",
            b"HasExtendedXMP",
        ] {
            assert!(!has(gone), "{}", String::from_utf8_lossy(gone));
        }
    }

    #[test]
    fn what_cannot_be_cleaned_is_left_out() {
        let unclosed = b"<xmp:Thumbnails><rdf:li>/9j/OLDPICTURE";
        let source = jpeg(&[segment(0xE1, &[XMP, unclosed]).unwrap()]);
        assert!(from_jpeg_bytes(&source).is_empty());
    }

    #[test]
    fn other_files_have_nothing_to_keep() {
        assert!(from_jpeg_bytes(b"\x89PNG\r\n").is_empty());
        assert!(from_jpeg_bytes(&jpeg(&[])).is_empty());
    }
}
