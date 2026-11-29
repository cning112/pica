//! A photo library behind the same decode queue and export as files.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use pica_core::export::export_from_library;
use pica_core::library::Original;
use pica_core::metadata::build_tiff;
use pica_core::{
    DecodeLevel, DecodeService, DecodeTarget, DecodeTask, DecodedFrame, DecoderRegistry, EditStack,
    LibraryItem, PhotoLibrary, Result,
};

/// One 4×2 picture called whatever it is asked for.
struct OnePicture;

fn picture() -> DecodedFrame {
    DecodedFrame {
        width: 4,
        height: 2,
        pixels_rgba8: [200, 100, 50, 255].repeat(8),
        is_preview: false,
        orientation: 1,
        icc_applied: false,
        source_width: 4,
        source_height: 2,
    }
}

impl PhotoLibrary for OnePicture {
    fn list(&self) -> Result<Vec<LibraryItem>> {
        Ok(vec![item()])
    }

    fn preview(&self, _: &LibraryItem, _: &AtomicBool) -> Result<Option<DecodedFrame>> {
        Ok(None)
    }

    fn scaled(&self, _: &LibraryItem, _: DecodeTarget, _: &AtomicBool) -> Result<DecodedFrame> {
        Ok(picture())
    }

    fn original(&self, _: &LibraryItem, _: &AtomicBool) -> Result<Original> {
        Ok(Original {
            frame: picture(),
            exif: Some(build_tiff(1, None)),
            description: Vec::new(),
            file_stem: "2024/05: beach".to_string(),
        })
    }
}

fn item() -> LibraryItem {
    LibraryItem {
        id: "A/L0/001".to_string(),
        name: "beach".to_string(),
    }
}

fn registry() -> DecoderRegistry {
    let mut registry = DecoderRegistry::new_default();
    registry.set_library(Arc::new(OnePicture));
    registry
}

#[test]
fn the_decode_queue_serves_library_items() {
    let service = DecodeService::new(Arc::new(registry()), Some(1), Arc::new(|| {}));
    service.submit(DecodeTask::new(
        1,
        item(),
        DecodeLevel::FullRes,
        DecodeTarget::Full,
    ));
    let event = service.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(event.result.unwrap().width, 4);
}

#[test]
fn without_a_library_an_item_is_an_error() {
    let error = DecoderRegistry::new_default()
        .decode_full(&item().into(), &false.into())
        .unwrap_err();
    assert!(error.to_string().contains("beach"), "{error}");
}

#[test]
fn a_library_export_goes_to_the_given_folder_under_a_safe_name() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Pica Exports");
    let edits = EditStack {
        rotation_quarters: 1,
        ..Default::default()
    };

    let out = export_from_library(&registry(), &item(), &edits, &folder, &false.into()).unwrap();

    assert_eq!(out, folder.join("2024-05- beach-edited.jpg"));
    assert_eq!(image::open(&out).unwrap().to_rgb8().dimensions(), (2, 4));
}

#[test]
fn a_library_export_never_goes_into_a_photo_library() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Mine.photoslibrary/exports");
    let result = export_from_library(
        &registry(),
        &item(),
        &EditStack::default(),
        &folder,
        &false.into(),
    );
    assert!(result.is_err());
    assert!(!dir.path().join("Mine.photoslibrary").exists());
}
