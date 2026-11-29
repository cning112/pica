//! The photo library may only be asked for by Pica.app. A test process must be
//! told so, not ended by macOS, and must never raise a permission prompt.

#![cfg(target_os = "macos")]

use pica_apple::PhotoKitLibrary;
use pica_core::PhotoLibrary;

#[test]
fn outside_the_app_the_library_explains_itself() {
    let error = PhotoKitLibrary.list().unwrap_err();
    assert!(error.to_string().contains("Pica.app"), "{error}");
}
