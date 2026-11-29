//! What this platform adds to Pica.

use pica_core::DecoderRegistry;

/// Every format Pica can show here.
pub fn decoders() -> DecoderRegistry {
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut registry = DecoderRegistry::new_default();
    // HEIC comes from the system decoder (ADR-0017).
    #[cfg(target_os = "macos")]
    registry.register(Box::new(pica_apple::ImageIoFormat));
    registry
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn heic_is_viewable_on_macos_only() {
        let supported = decoders().supports(Path::new("a.HEIC"));
        assert_eq!(supported, cfg!(target_os = "macos"));
    }
}
