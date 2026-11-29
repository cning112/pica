//! ADR-0011: Pica refuses to write where it could destroy something.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use pica_core::export::export;
use pica_core::sidecar::{save_atomic, sidecar_path};
use pica_core::{DecoderRegistry, EditStack, PicaError};

fn edited() -> EditStack {
    EditStack {
        exposure_ev: 1.0,
        ..Default::default()
    }
}

fn photo_in(dir: &Path) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join("photo.png");
    image::RgbImage::from_pixel(4, 4, image::Rgb([90, 90, 90]))
        .save(&path)
        .unwrap();
    path
}

fn entries(dir: &Path) -> usize {
    fs::read_dir(dir).unwrap().count()
}

#[track_caller]
fn assert_refused<T: std::fmt::Debug>(result: pica_core::Result<T>) {
    match result {
        Err(PicaError::Refused { .. }) => {}
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn keeps_a_sidecar_it_cannot_parse() {
    let dir = tempfile::tempdir().unwrap();
    let photo = photo_in(dir.path());
    let damaged = br#"{ "exposure_ev": 0.5, "#;
    fs::write(sidecar_path(&photo), damaged).unwrap();

    assert_refused(save_atomic(&photo, &edited()));

    assert_eq!(fs::read(sidecar_path(&photo)).unwrap(), damaged);
    assert_eq!(entries(dir.path()), 2, "no temporary file left behind");
}

#[test]
fn keeps_a_sidecar_from_a_newer_version() {
    let dir = tempfile::tempdir().unwrap();
    let photo = photo_in(dir.path());
    let newer = br#"{ "version": 2, "exposure_ev": 0.5, "curves": [1] }"#;
    fs::write(sidecar_path(&photo), newer).unwrap();

    assert_refused(save_atomic(&photo, &edited()));

    assert_eq!(fs::read(sidecar_path(&photo)).unwrap(), newer);
}

#[test]
fn replaces_a_sidecar_it_understands() {
    let dir = tempfile::tempdir().unwrap();
    let photo = photo_in(dir.path());
    save_atomic(&photo, &edited()).unwrap();
    save_atomic(&photo, &EditStack::default()).unwrap();
}

#[test]
fn writes_nothing_inside_a_photo_library() {
    let dir = tempfile::tempdir().unwrap();
    for package in ["Photos Library.photoslibrary", "Catalog.LRDATA"] {
        let inside = dir.path().join(package).join("originals").join("0");
        let photo = photo_in(&inside);

        assert_refused(save_atomic(&photo, &edited()));
        let registry = DecoderRegistry::new_default();
        assert_refused(export(
            &registry,
            &photo,
            &edited(),
            &AtomicBool::new(false),
        ));

        assert_eq!(entries(&inside), 1, "only the original in {package}");
    }
}

#[cfg(unix)]
#[test]
fn sees_through_a_symlink_into_a_photo_library() {
    let dir = tempfile::tempdir().unwrap();
    let inside = dir.path().join("Old.aplibrary").join("masters");
    photo_in(&inside);
    let link = dir.path().join("shortcut");
    std::os::unix::fs::symlink(&inside, &link).unwrap();

    assert_refused(save_atomic(&link.join("photo.png"), &edited()));

    assert_eq!(entries(&inside), 1);
}
