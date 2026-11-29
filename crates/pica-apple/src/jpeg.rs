//! Screen-size JPEG through ImageIO, which is markedly faster than
//! `jpeg-decoder` (ADR-0027).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::AtomicBool;

use pica_core::formats::{FormatDecoder, JpegFormat, Probe};
use pica_core::{DecodeTarget, DecodedFrame, Result};

use crate::ImageIoFormat;

/// How far from the end the end-of-image marker is looked for.
const TAIL: u64 = 64 * 1024;

/// JPEG as `pica-core` decodes it, except for screen-size pictures.
pub struct SystemJpegFormat;

/// Whether the file has an end-of-image marker near its end. ImageIO draws a
/// truncated file in part without complaint, so such files are left to the
/// decoder that reports them.
fn ends_properly(path: &Path) -> bool {
    let tail = || -> std::io::Result<Vec<u8>> {
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(TAIL)))?;
        let mut bytes = Vec::new();
        file.take(TAIL).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    tail().is_ok_and(|bytes| bytes.windows(2).rev().any(|pair| pair == [0xFF, 0xD9]))
}

impl FormatDecoder for SystemJpegFormat {
    fn name(&self) -> &'static str {
        JpegFormat.name()
    }

    fn supports(&self, ext: &str) -> bool {
        JpegFormat.supports(ext)
    }

    fn probe(&self, path: &Path) -> Result<Probe> {
        JpegFormat.probe(path)
    }

    fn decode_fast_preview(
        &self,
        path: &Path,
        cancel: &AtomicBool,
    ) -> Result<Option<DecodedFrame>> {
        JpegFormat.decode_fast_preview(path, cancel)
    }

    fn decode_scaled(
        &self,
        path: &Path,
        target: DecodeTarget,
        cancel: &AtomicBool,
    ) -> Result<DecodedFrame> {
        if matches!(target, DecodeTarget::Fit(_)) && ends_properly(path) {
            match ImageIoFormat.decode_scaled(path, target, cancel) {
                Ok(frame) => return Ok(frame),
                Err(error) if error.is_cancelled() => return Err(error),
                // The other decoder may manage, and explains better if not.
                Err(error) => tracing::debug!(%error, "ImageIO could not decode a JPEG"),
            }
        }
        JpegFormat.decode_scaled(path, target, cancel)
    }

    fn decode_full(&self, path: &Path, cancel: &AtomicBool) -> Result<DecodedFrame> {
        JpegFormat.decode_full(path, cancel)
    }
}
