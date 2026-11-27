//! Pure view geometry: fit, cursor-anchored zoom, pan clamping, and the
//! rotation/crop-aware display dimensions shared by the GPU shader and input.

use egui::{Pos2, Rect, Vec2};
use pica_core::EditStack;

/// Minimum zoom relative to "fit".
pub const MIN_ZOOM: f32 = 0.05;
/// Maximum zoom relative to "fit" (further bounded by full-resolution pixels).
pub const MAX_ZOOM: f32 = 64.0;

#[derive(Debug, Clone)]
pub struct ViewState {
    /// Multiplier over the fit-to-viewport scale. 1.0 = fit.
    pub zoom: f32,
    /// Offset of the image centre from the viewport centre, in physical pixels.
    pub pan: Vec2,
    drag_anchor: Option<Pos2>,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: Vec2::ZERO,
            drag_anchor: None,
        }
    }
}

/// Physical-pixel scale that makes `display` fit inside `viewport`.
pub fn fit_scale(viewport: Vec2, display: Vec2) -> f32 {
    if display.x <= 0.0 || display.y <= 0.0 {
        return 1.0;
    }
    (viewport.x / display.x)
        .min(viewport.y / display.y)
        .max(f32::MIN_POSITIVE)
}

/// Size-based variant used by the renderer, which keeps only dimensions.
pub fn display_dimensions_size(width: u32, height: u32, edits: &EditStack) -> Vec2 {
    let crop = edits.crop;
    let width = width as f32 * crop.width.max(1e-4);
    let height = height as f32 * crop.height.max(1e-4);
    if edits.normalized_rotation() % 2 == 1 {
        Vec2::new(height, width)
    } else {
        Vec2::new(width, height)
    }
}

impl ViewState {
    pub fn reset(&mut self) {
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
        self.drag_anchor = None;
    }

    pub fn is_zoomed(&self) -> bool {
        (self.zoom - 1.0).abs() > 1e-3
    }

    /// Rectangle (physical pixels) where the image is drawn.
    pub fn image_rect(&self, viewport: Rect, display: Vec2) -> Rect {
        let scale = fit_scale(viewport.size(), display) * self.zoom;
        Rect::from_center_size(viewport.center() + self.pan, display * scale)
    }

    /// Zoom by `factor` while keeping the image point under `cursor` fixed.
    ///
    /// This is the invariant from the handoff:
    /// `origin_new = cursor - (cursor - origin_old) * (scale_new / scale_old)`.
    pub fn zoom_at(&mut self, viewport: Rect, display: Vec2, cursor: Pos2, factor: f32) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let new_zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if (new_zoom - self.zoom).abs() < 1e-5 {
            return false;
        }
        let old_rect = self.image_rect(viewport, display);
        let ratio = new_zoom / self.zoom;
        let new_origin = cursor - (cursor - old_rect.min) * ratio;
        let new_size = old_rect.size() * ratio;
        let new_center = new_origin + new_size * 0.5;

        self.zoom = new_zoom;
        self.pan = new_center - viewport.center();
        self.clamp_pan(viewport, display);
        true
    }

    /// Zoom around the viewport centre (keyboard +/-).
    pub fn zoom_center(&mut self, viewport: Rect, display: Vec2, factor: f32) -> bool {
        self.zoom_at(viewport, display, viewport.center(), factor)
    }

    /// Makes one image pixel map to one physical screen pixel.
    pub fn zoom_actual_pixels(&mut self, viewport: Rect, display: Vec2) {
        let fit = fit_scale(viewport.size(), display);
        self.zoom = (1.0 / fit).clamp(MIN_ZOOM, MAX_ZOOM);
        self.pan = Vec2::ZERO;
        self.clamp_pan(viewport, display);
    }

    /// Keeps the image anchored when the window resizes.
    pub fn clamp_pan(&mut self, viewport: Rect, display: Vec2) {
        let scale = fit_scale(viewport.size(), display) * self.zoom;
        let size = display * scale;
        let max_x = ((size.x - viewport.width()) * 0.5).max(0.0);
        let max_y = ((size.y - viewport.height()) * 0.5).max(0.0);
        self.pan.x = self.pan.x.clamp(-max_x, max_x);
        self.pan.y = self.pan.y.clamp(-max_y, max_y);
    }

    pub fn begin_drag(&mut self, position: Pos2) {
        self.drag_anchor = Some(position);
    }

    pub fn is_dragging(&self) -> bool {
        self.drag_anchor.is_some()
    }

    pub fn drag_to(&mut self, position: Pos2) -> Vec2 {
        let Some(anchor) = self.drag_anchor else {
            return Vec2::ZERO;
        };
        let delta = position - anchor;
        self.drag_anchor = Some(position);
        delta
    }

    pub fn end_drag(&mut self) {
        self.drag_anchor = None;
    }

    pub fn pan_by(&mut self, viewport: Rect, display: Vec2, delta: Vec2) {
        self.pan += delta;
        self.clamp_pan(viewport, display);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pica_core::CropRect;

    fn viewport() -> Rect {
        Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 800.0))
    }

    #[test]
    fn fit_keeps_aspect_and_centres() {
        let view = ViewState::default();
        let rect = view.image_rect(viewport(), Vec2::new(2000.0, 1000.0));
        assert_eq!(rect.size(), Vec2::new(1000.0, 500.0));
        assert_eq!(rect.center(), viewport().center());
        assert!((rect.min.x - 0.0).abs() < 1e-3);
        assert!((rect.min.y - 150.0).abs() < 1e-3);
    }

    #[test]
    fn zoom_is_anchored_under_the_cursor() {
        let mut view = ViewState::default();
        let vp = viewport();
        let display = Vec2::new(2000.0, 1000.0);
        let cursor = Pos2::new(750.0, 400.0);

        let before = view.image_rect(vp, display);
        let uv_before = (
            (cursor.x - before.min.x) / before.width(),
            (cursor.y - before.min.y) / before.height(),
        );

        assert!(view.zoom_at(vp, display, cursor, 2.0));

        let after = view.image_rect(vp, display);
        let uv_after = (
            (cursor.x - after.min.x) / after.width(),
            (cursor.y - after.min.y) / after.height(),
        );

        assert!(
            (uv_before.0 - uv_after.0).abs() < 1e-4,
            "{uv_before:?} vs {uv_after:?}"
        );
        assert!(
            (uv_before.1 - uv_after.1).abs() < 1e-4,
            "{uv_before:?} vs {uv_after:?}"
        );
    }

    #[test]
    fn zoom_in_and_out_round_trips_near_centre() {
        let mut view = ViewState::default();
        let vp = viewport();
        let display = Vec2::new(1200.0, 900.0);
        view.zoom_at(vp, display, vp.center(), 2.0);
        view.zoom_at(vp, display, vp.center(), 0.5);
        assert!((view.zoom - 1.0).abs() < 1e-5);
    }

    #[test]
    fn zoom_respects_limits() {
        let mut view = ViewState::default();
        for _ in 0..100 {
            view.zoom_center(viewport(), Vec2::new(100.0, 100.0), 2.0);
        }
        assert!(view.zoom <= MAX_ZOOM + 1e-3);
        for _ in 0..200 {
            view.zoom_center(viewport(), Vec2::new(100.0, 100.0), 0.5);
        }
        assert!(view.zoom >= MIN_ZOOM - 1e-3);
    }

    #[test]
    fn pan_is_clamped_to_image_bounds() {
        let mut view = ViewState::default();
        let vp = viewport();
        let display = Vec2::new(2000.0, 1000.0);
        view.zoom = 2.0;
        view.pan_by(vp, display, Vec2::new(10_000.0, 10_000.0));
        let rect = view.image_rect(vp, display);
        // With zoom 2 the image is 2000x1000 in a 1000x800 viewport: at most
        // 500 px of horizontal overshoot on each side.
        assert!(rect.min.x <= 0.0 + 1e-3);
        assert!(rect.max.x >= vp.max.x - 1e-3);
        assert!((view.pan.x - 500.0).abs() < 1e-3);
        assert!((view.pan.y - 100.0).abs() < 1e-3);
    }

    #[test]
    fn fit_image_cannot_be_panned() {
        let mut view = ViewState::default();
        let vp = viewport();
        let display = Vec2::new(2000.0, 1000.0);
        view.pan_by(vp, display, Vec2::new(300.0, 300.0));
        assert_eq!(view.pan, Vec2::ZERO);
    }

    #[test]
    fn actual_pixel_zoom_maps_one_to_one() {
        let mut view = ViewState::default();
        let vp = viewport();
        let display = Vec2::new(500.0, 250.0);
        view.zoom_actual_pixels(vp, display);
        let rect = view.image_rect(vp, display);
        assert!((rect.width() - 500.0).abs() < 1e-3);
        assert!((rect.height() - 250.0).abs() < 1e-3);
    }

    #[test]
    fn display_dimensions_swap_on_quarter_turns() {
        let mut edits = EditStack::default();
        assert_eq!(
            display_dimensions_size(4000, 3000, &edits),
            Vec2::new(4000.0, 3000.0)
        );

        edits.rotation_quarters = 1;
        assert_eq!(
            display_dimensions_size(4000, 3000, &edits),
            Vec2::new(3000.0, 4000.0)
        );

        edits.crop = CropRect {
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 0.25,
        };
        // Crop is applied before rotation: 2000 x 750 becomes 750 x 2000.
        assert_eq!(
            display_dimensions_size(4000, 3000, &edits),
            Vec2::new(750.0, 2000.0)
        );
    }

    #[test]
    fn drag_delta_tracks_pointer() {
        let mut view = ViewState::default();
        view.begin_drag(Pos2::new(10.0, 10.0));
        let d1 = view.drag_to(Pos2::new(30.0, 40.0));
        assert_eq!(d1, Vec2::new(20.0, 30.0));
        let d2 = view.drag_to(Pos2::new(35.0, 45.0));
        assert_eq!(d2, Vec2::new(5.0, 5.0));
        view.end_drag();
        assert_eq!(view.drag_to(Pos2::new(100.0, 100.0)), Vec2::ZERO);
    }
}
