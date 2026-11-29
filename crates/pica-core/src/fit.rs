//! How many pixels a decode must deliver.
//!
//! The decoder (which knows an image's dimensions once it has read the header)
//! and the prefetch planner (which knows what is already cached) must agree on
//! this, so the arithmetic lives here and nowhere else. See
//! `docs/adr/0001-decoder-sizes-screen-fit-decodes.md`.

use crate::sidecar::EditStack;

/// Fit-sized decodes may be a little smaller than the displayed rectangle. DCT
/// scale factors are coarse (1, 1/2, 1/4, 1/8); aiming at the exact fit size
/// often forces the next full decode for little visible gain. 0.8 allows up to a
/// 1.25× GPU upscale, which keeps a 3000 px half-decode for a 3600 px fit.
pub const FIT_TARGET_FRACTION: f32 = 0.8;

/// What a fit view needs from an image: the physical viewport and the part of
/// the edit stack that changes how large the source pixels appear in it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FitSpec {
    viewport_width: u32,
    viewport_height: u32,
    /// Fraction of the image's width and height that survives the crop.
    crop_width: f32,
    crop_height: f32,
    /// Odd quarter turns swap the displayed axes.
    swaps_axes: bool,
}

impl FitSpec {
    pub fn new(viewport_width: u32, viewport_height: u32, edits: &EditStack) -> Self {
        Self {
            viewport_width: viewport_width.max(1),
            viewport_height: viewport_height.max(1),
            crop_width: edits.crop.width.clamp(1e-3, 1.0),
            crop_height: edits.crop.height.clamp(1e-3, 1.0),
            swaps_axes: edits.normalized_rotation() % 2 == 1,
        }
    }

    /// Long edge a decode of the *whole* `width` × `height` image (after EXIF
    /// orientation) must reach so that its visible part is sharp enough.
    ///
    /// Never larger than the image itself.
    pub fn long_edge_for(&self, width: u32, height: u32) -> u32 {
        let width = width.max(1);
        let height = height.max(1);
        let long = width.max(height);

        let mut shown_width = width as f32 * self.crop_width;
        let mut shown_height = height as f32 * self.crop_height;
        if self.swaps_axes {
            std::mem::swap(&mut shown_width, &mut shown_height);
        }
        let fit = (self.viewport_width as f32 / shown_width)
            .min(self.viewport_height as f32 / shown_height);
        let scale = (fit * FIT_TARGET_FRACTION).min(1.0);

        ((long as f32 * scale).round() as u32).clamp(1, long)
    }

    /// Whether a decode made for `self` is at least as large as one made for
    /// `other`, whatever the image.
    fn satisfies(&self, other: &Self) -> bool {
        self.crop_width == other.crop_width
            && self.crop_height == other.crop_height
            && self.swaps_axes == other.swaps_axes
            && self.viewport_width >= other.viewport_width
            && self.viewport_height >= other.viewport_height
    }
}

/// The size a decode request asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DecodeTarget {
    /// Every pixel.
    Full,
    /// At least this long edge (previews, thumbnails).
    LongEdge(u32),
    /// Enough for a fit view.
    Fit(FitSpec),
}

impl DecodeTarget {
    /// Long edge a decode of a `width` × `height` image (after EXIF
    /// orientation) must reach. Never larger than the image itself.
    pub fn long_edge_for(&self, width: u32, height: u32) -> u32 {
        let long = width.max(height).max(1);
        match self {
            Self::Full => long,
            Self::LongEdge(edge) => (*edge).clamp(1, long),
            Self::Fit(spec) => spec.long_edge_for(width, height),
        }
    }

    /// Whether the result of a request for `self` also answers a request for
    /// `other`, so the second one need not restart any work.
    pub fn satisfies(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Full, _) => true,
            (Self::LongEdge(mine), Self::LongEdge(theirs)) => mine >= theirs,
            (Self::Fit(mine), Self::Fit(theirs)) => mine.satisfies(theirs),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidecar::CropRect;

    fn spec(width: u32, height: u32) -> FitSpec {
        FitSpec::new(width, height, &EditStack::default())
    }

    fn rotated(width: u32, height: u32, quarters: i32) -> FitSpec {
        let edits = EditStack {
            rotation_quarters: quarters,
            ..Default::default()
        };
        FitSpec::new(width, height, &edits)
    }

    fn cropped(width: u32, height: u32, fraction: f32) -> FitSpec {
        let edits = EditStack {
            crop: CropRect {
                x: 0.1,
                y: 0.1,
                width: fraction,
                height: fraction,
            },
            ..Default::default()
        };
        FitSpec::new(width, height, &edits)
    }

    #[test]
    fn target_follows_the_displayed_image_not_the_viewport() {
        // 6000×4000 in 3800×2400 is shown 3600 px wide.
        assert_eq!(spec(3800, 2400).long_edge_for(6000, 4000), 2880);
        assert_eq!(spec(2560, 1720).long_edge_for(6000, 4000), 2048);
        // Portrait is height-limited.
        assert_eq!(spec(3800, 2400).long_edge_for(4000, 6000), 1920);
        // Panoramas still report the long edge.
        assert_eq!(spec(3800, 2400).long_edge_for(12000, 3000), 3040);
    }

    #[test]
    fn rotating_a_portrait_to_landscape_needs_more_pixels() {
        let upright = rotated(2560, 1720, 0).long_edge_for(4000, 6000);
        let turned = rotated(2560, 1720, 1).long_edge_for(4000, 6000);
        assert_eq!(upright, 1376);
        assert_eq!(turned, 2048);
    }

    #[test]
    fn cropping_needs_proportionally_more_source_pixels() {
        let full = spec(2560, 1720).long_edge_for(6000, 4000);
        assert_eq!(cropped(2560, 1720, 0.5).long_edge_for(6000, 4000), 2 * full);
        // A quarter crop cannot ask for more than the image holds.
        assert_eq!(cropped(2560, 1720, 0.25).long_edge_for(6000, 4000), 6000);
    }

    #[test]
    fn small_images_are_decoded_whole() {
        assert_eq!(spec(2560, 1720).long_edge_for(640, 480), 640);
    }

    #[test]
    fn degenerate_input_stays_in_range() {
        assert_eq!(spec(0, 0).long_edge_for(0, 0), 1);
    }

    #[test]
    fn a_larger_viewport_satisfies_a_smaller_one() {
        let large = DecodeTarget::Fit(spec(3800, 2400));
        let small = DecodeTarget::Fit(spec(1200, 840));
        assert!(large.satisfies(&small));
        assert!(!small.satisfies(&large));
        assert!(large.satisfies(&large));
    }

    #[test]
    fn a_wider_but_shorter_viewport_satisfies_neither_way() {
        let wide = DecodeTarget::Fit(spec(3000, 1000));
        let tall = DecodeTarget::Fit(spec(1000, 3000));
        assert!(!wide.satisfies(&tall));
        assert!(!tall.satisfies(&wide));
    }

    #[test]
    fn changed_geometry_is_not_satisfied_by_the_old_request() {
        let before = DecodeTarget::Fit(rotated(2560, 1720, 0));
        let turned = DecodeTarget::Fit(rotated(2560, 1720, 1));
        let crop = DecodeTarget::Fit(cropped(2560, 1720, 0.5));
        assert!(!before.satisfies(&turned));
        assert!(!before.satisfies(&crop));
        // A half turn shows the same number of pixels.
        assert!(before.satisfies(&DecodeTarget::Fit(rotated(2560, 1720, 2))));
    }

    #[test]
    fn exposure_and_contrast_do_not_change_the_target() {
        let edits = EditStack {
            exposure_ev: 1.5,
            contrast: 1.4,
            ..Default::default()
        };
        assert_eq!(FitSpec::new(2560, 1720, &edits), spec(2560, 1720));
    }

    #[test]
    fn full_satisfies_everything_and_only_full_satisfies_full() {
        let fit = DecodeTarget::Fit(spec(2560, 1720));
        assert!(DecodeTarget::Full.satisfies(&fit));
        assert!(!fit.satisfies(&DecodeTarget::Full));
        assert!(DecodeTarget::LongEdge(640).satisfies(&DecodeTarget::LongEdge(320)));
        assert!(!DecodeTarget::LongEdge(320).satisfies(&fit));
    }
}
