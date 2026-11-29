//! Pure prefetch policy: what to decode next, for which image, at what quality.
//!
//! The app owns the caches and the decode service; this module only answers the
//! scheduling question. That makes the policy testable without a window, GPU or
//! filesystem.
//!
//! Rules (from the performance review):
//! * level 0 (preview) and level 1 (screen-fit) for the current image;
//! * preview **and** screen-fit for every neighbour in the window — mostly ahead
//!   in the direction of travel — so a step can hit an already-uploaded sharp
//!   texture;
//! * full resolution only when the current image is zoomed past fit;
//! * a screen-fit request carries a [`FitSpec`]; a cached copy is re-decoded
//!   when a resize, rotation or crop makes it too small for that spec;
//! * never request work that a cached frame or texture already covers.

use pica_core::{DecodeLevel, DecodeTarget, FitSpec};

/// Images kept warm ahead of the current one, in the direction of travel.
pub const AHEAD: u64 = 3;
/// Images kept warm behind it.
pub const BEHIND: u64 = 1;
/// Preview decode size for neighbours (physical pixels on the long edge).
pub const PREVIEW_DIM: u32 = 320;

/// The direction of the last move through the gallery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Heading {
    #[default]
    Forward,
    Backward,
}

/// The images worth preparing, most urgent first: the current one, then those
/// ahead in the direction of travel, then those behind (ADR-0006). `len` is the
/// gallery size.
pub fn window(current: u64, len: u64, heading: Heading) -> Vec<u64> {
    if current >= len {
        return Vec::new();
    }
    let away = |distance: u64, toward: Heading| match toward {
        Heading::Forward => current.checked_add(distance).filter(|id| *id < len),
        Heading::Backward => current.checked_sub(distance),
    };
    let behind = match heading {
        Heading::Forward => Heading::Backward,
        Heading::Backward => Heading::Forward,
    };
    std::iter::once(current)
        .chain((1..=AHEAD).filter_map(|distance| away(distance, heading)))
        .chain((1..=BEHIND).filter_map(|distance| away(distance, behind)))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrefetchJob {
    pub file_id: u64,
    pub level: DecodeLevel,
    pub target: DecodeTarget,
}

/// What a cached frame/texture actually holds. The level alone is not enough:
/// a screen-fit copy decoded for a 600 px window is not a screen-fit copy for a
/// 3800 px window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachedCopy {
    pub level: DecodeLevel,
    /// Long edge of the decoded/texture pixels (post-orientation).
    pub long_edge: u32,
    /// Dimensions of the full image the copy was made from (post-orientation).
    pub source: (u32, u32),
}

#[derive(Debug, Clone, Copy)]
pub struct PrefetchInput<'a> {
    pub current: u64,
    /// The [`window`], most urgent first, including the current id.
    pub window: &'a [u64],
    /// True when the view is zoomed beyond fit; full resolution is only useful
    /// then.
    pub zoomed: bool,
    pub preview_dim: u32,
}

/// Plans the decode jobs for a navigation step, resize, edit or zoom change.
///
/// * `fit(id)` is what the fit view needs from that image: the viewport plus the
///   image's own crop and rotation. It does not require knowing the image's
///   dimensions, so screen-fit work starts immediately.
/// * `frame_copy(id)` / `texture_copy(id)` report the cached quality.
pub fn plan(
    input: &PrefetchInput<'_>,
    fit: impl Fn(u64) -> FitSpec,
    frame_copy: impl Fn(u64) -> Option<CachedCopy>,
    texture_copy: impl Fn(u64) -> Option<CachedCopy>,
) -> Vec<PrefetchJob> {
    let copy = |id: u64| best_copy(frame_copy(id), texture_copy(id));
    let preview = DecodeTarget::LongEdge(input.preview_dim.max(1));
    // `Some` when the image needs a (larger) screen-fit decode.
    let screen_fit = |id: u64| {
        let fit = fit(id);
        (!covers(copy(id), &fit)).then_some(PrefetchJob {
            file_id: id,
            level: DecodeLevel::ScreenFit,
            target: DecodeTarget::Fit(fit),
        })
    };
    let mut jobs = Vec::new();

    let current = copy(input.current);
    if current.is_none() {
        jobs.push(PrefetchJob {
            file_id: input.current,
            level: DecodeLevel::Preview,
            target: preview,
        });
    }
    jobs.extend(screen_fit(input.current));
    if input.zoomed && current.map(|copy| copy.level) != Some(DecodeLevel::FullRes) {
        jobs.push(PrefetchJob {
            file_id: input.current,
            level: DecodeLevel::FullRes,
            target: DecodeTarget::Full,
        });
    }

    let neighbours: Vec<u64> = input
        .window
        .iter()
        .copied()
        .filter(|id| *id != input.current)
        .collect();

    // Screen-fit first: when the user steps, this is the texture that makes the
    // new image sharp immediately. Previews are cheap and have higher queue
    // priority anyway.
    jobs.extend(neighbours.iter().filter_map(|id| screen_fit(*id)));
    for id in &neighbours {
        if copy(*id).is_none() {
            jobs.push(PrefetchJob {
                file_id: *id,
                level: DecodeLevel::Preview,
                target: preview,
            });
        }
    }

    jobs
}

/// Whether a zoom state needs a full-resolution decode, given what is already
/// cached. At fit, screen-fit is sufficient; beyond fit, full resolution is
/// worth the (non-abortable) decode.
pub fn needs_full_res(zoom: f32, effective: Option<DecodeLevel>) -> bool {
    zoom > 1.001 && effective != Some(DecodeLevel::FullRes)
}

/// Should `candidate` replace what is currently displayed/uploaded?
///
/// Same-level copies are compared by decoded size: this is what makes a resize
/// upgrade a 1500 px "screen-fit" texture to a 3000 px one.
pub fn is_better(existing: Option<CachedCopy>, candidate: CachedCopy) -> bool {
    match existing {
        None => true,
        Some(existing) => {
            candidate.level > existing.level
                || (candidate.level == existing.level && candidate.long_edge > existing.long_edge)
        }
    }
}

fn best_copy(a: Option<CachedCopy>, b: Option<CachedCopy>) -> Option<CachedCopy> {
    match (a, b) {
        (Some(a), Some(b)) => {
            if (a.level, a.long_edge) >= (b.level, b.long_edge) {
                Some(a)
            } else {
                Some(b)
            }
        }
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// A cached copy covers a fit view when it is full resolution, or when it is at
/// least screen-fit quality and large enough.
fn covers(copy: Option<CachedCopy>, fit: &FitSpec) -> bool {
    copy.is_some_and(|copy| {
        let (width, height) = copy.source;
        copy.level == DecodeLevel::FullRes
            || (copy.level >= DecodeLevel::ScreenFit
                && copy.long_edge >= fit.long_edge_for(width, height))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pica_core::{CropRect, EditStack};
    use std::collections::HashMap;

    static WINDOW: [u64; 5] = [2, 3, 4, 5, 1];

    fn input(zoomed: bool) -> PrefetchInput<'static> {
        PrefetchInput {
            current: 2,
            window: &WINDOW,
            zoomed,
            preview_dim: PREVIEW_DIM,
        }
    }

    /// A 2560×1720 viewport asks 2048 px of a 6000×4000 photo.
    fn fit_with(edits: EditStack) -> FitSpec {
        FitSpec::new(2560, 1720, &edits)
    }

    fn unedited(_: u64) -> FitSpec {
        fit_with(EditStack::default())
    }

    fn copy(level: DecodeLevel, long_edge: u32) -> CachedCopy {
        CachedCopy {
            level,
            long_edge,
            source: (6000, 4000),
        }
    }

    fn no_copy(_: u64) -> Option<CachedCopy> {
        None
    }

    fn only(id: u64, cached: CachedCopy) -> impl Fn(u64) -> Option<CachedCopy> {
        let map = HashMap::from([(id, cached)]);
        move |id| map.get(&id).copied()
    }

    fn plan_default(zoomed: bool) -> Vec<PrefetchJob> {
        plan(&input(zoomed), unedited, no_copy, no_copy)
    }

    fn count(jobs: &[PrefetchJob], level: DecodeLevel) -> usize {
        jobs.iter().filter(|job| job.level == level).count()
    }

    fn requests(jobs: &[PrefetchJob], id: u64, level: DecodeLevel) -> bool {
        jobs.iter()
            .any(|job| job.file_id == id && job.level == level)
    }

    #[test]
    fn unseen_images_get_preview_and_screen_fit_together() {
        let jobs = plan_default(false);
        assert_eq!(count(&jobs, DecodeLevel::ScreenFit), 5);
        assert_eq!(count(&jobs, DecodeLevel::Preview), 5);
        assert_eq!(count(&jobs, DecodeLevel::FullRes), 0);
    }

    #[test]
    fn full_resolution_is_only_requested_for_a_zoomed_current_image() {
        let jobs = plan_default(true);
        let full: Vec<_> = jobs
            .iter()
            .filter(|job| job.level == DecodeLevel::FullRes)
            .collect();
        assert_eq!(full.len(), 1);
        assert_eq!(full[0].file_id, 2);
        assert_eq!(full[0].target, DecodeTarget::Full);
    }

    #[test]
    fn cached_screen_fit_copy_that_is_too_small_is_redecoded() {
        let cached = only(2, copy(DecodeLevel::ScreenFit, 1500));
        let jobs = plan(&input(false), unedited, cached, no_copy);
        assert!(requests(&jobs, 2, DecodeLevel::ScreenFit));
        // The small screen-fit copy is still better than a preview.
        assert!(!requests(&jobs, 2, DecodeLevel::Preview));
    }

    #[test]
    fn cached_screen_fit_copy_that_is_large_enough_suppresses_work() {
        let cached = only(2, copy(DecodeLevel::ScreenFit, 3000));
        let jobs = plan(&input(false), unedited, cached, no_copy);
        assert!(jobs.iter().all(|job| job.file_id != 2));
    }

    #[test]
    fn rotating_a_portrait_to_landscape_redecodes_it() {
        let portrait = CachedCopy {
            level: DecodeLevel::ScreenFit,
            long_edge: 1500,
            source: (4000, 6000),
        };
        let upright = plan(&input(false), unedited, only(2, portrait), no_copy);
        assert!(!requests(&upright, 2, DecodeLevel::ScreenFit));

        let turned = |_| {
            fit_with(EditStack {
                rotation_quarters: 1,
                ..Default::default()
            })
        };
        let jobs = plan(&input(false), turned, only(2, portrait), no_copy);
        assert!(requests(&jobs, 2, DecodeLevel::ScreenFit));
    }

    #[test]
    fn cropping_redecodes_a_copy_that_only_suited_the_whole_image() {
        let cropped = |_| {
            fit_with(EditStack {
                crop: CropRect {
                    x: 0.25,
                    y: 0.25,
                    width: 0.5,
                    height: 0.5,
                },
                ..Default::default()
            })
        };
        let cached = only(2, copy(DecodeLevel::ScreenFit, 3000));
        let jobs = plan(&input(false), cropped, cached, no_copy);
        assert!(requests(&jobs, 2, DecodeLevel::ScreenFit));
    }

    #[test]
    fn each_image_is_sized_with_its_own_edits() {
        let fit = |id: u64| {
            fit_with(EditStack {
                rotation_quarters: i32::from(id == 1),
                ..Default::default()
            })
        };
        let jobs = plan(&input(false), fit, no_copy, no_copy);
        for id in [1, 2] {
            let job = jobs
                .iter()
                .find(|job| job.file_id == id && job.level == DecodeLevel::ScreenFit)
                .unwrap();
            assert_eq!(job.target, DecodeTarget::Fit(fit(id)));
        }
    }

    #[test]
    fn a_large_texture_covers_even_when_the_frame_is_smaller() {
        let frames = only(2, copy(DecodeLevel::ScreenFit, 1500));
        let textures = only(2, copy(DecodeLevel::ScreenFit, 3000));
        let jobs = plan(&input(false), unedited, frames, textures);
        assert!(jobs.iter().all(|job| job.file_id != 2));
    }

    #[test]
    fn a_full_res_copy_covers_screen_fit_and_zoom() {
        let cached = only(2, copy(DecodeLevel::FullRes, 6000));
        let jobs = plan(&input(true), unedited, cached, no_copy);
        assert!(jobs.iter().all(|job| job.file_id != 2));
    }

    #[test]
    fn preview_only_neighbour_gets_screen_fit() {
        let cached = only(1, copy(DecodeLevel::Preview, 320));
        let jobs = plan(&input(false), unedited, cached, no_copy);
        assert!(requests(&jobs, 1, DecodeLevel::ScreenFit));
        assert!(!requests(&jobs, 1, DecodeLevel::Preview));
    }

    #[test]
    fn screen_fits_are_planned_in_window_order() {
        let order: Vec<u64> = plan_default(false)
            .iter()
            .filter(|job| job.level == DecodeLevel::ScreenFit)
            .map(|job| job.file_id)
            .collect();
        assert_eq!(order, WINDOW);
    }

    #[test]
    fn window_looks_mostly_ahead_in_the_direction_of_travel() {
        assert_eq!(window(10, 100, Heading::Forward), [10, 11, 12, 13, 9]);
        assert_eq!(window(10, 100, Heading::Backward), [10, 9, 8, 7, 11]);
    }

    #[test]
    fn window_clips_at_both_ends() {
        assert_eq!(window(0, 100, Heading::Forward), [0, 1, 2, 3]);
        assert_eq!(window(99, 100, Heading::Forward), [99, 98]);
        assert_eq!(window(1, 100, Heading::Backward), [1, 0, 2]);
        assert_eq!(window(0, 1, Heading::Forward), [0]);
        assert!(window(0, 0, Heading::Forward).is_empty());
    }

    #[test]
    fn same_level_but_larger_copy_is_an_upgrade() {
        let current = copy(DecodeLevel::ScreenFit, 1500);
        let resized = copy(DecodeLevel::ScreenFit, 3000);
        assert!(is_better(Some(current), resized));
        assert!(!is_better(Some(resized), current));
        assert!(is_better(None, current));
        assert!(is_better(Some(current), copy(DecodeLevel::FullRes, 6000)));
    }

    #[test]
    fn full_res_is_needed_only_when_zoomed_and_not_already_cached() {
        assert!(!needs_full_res(1.0, None));
        assert!(!needs_full_res(1.0005, None));
        assert!(needs_full_res(1.2, None));
        assert!(needs_full_res(1.2, Some(DecodeLevel::ScreenFit)));
        assert!(!needs_full_res(1.2, Some(DecodeLevel::FullRes)));
    }

    #[test]
    fn single_image_has_no_neighbour_jobs() {
        let window = [7u64];
        let jobs = plan(
            &PrefetchInput {
                current: 7,
                window: &window,
                zoomed: false,
                preview_dim: PREVIEW_DIM,
            },
            unedited,
            no_copy,
            no_copy,
        );
        assert_eq!(count(&jobs, DecodeLevel::Preview), 1);
        assert_eq!(count(&jobs, DecodeLevel::ScreenFit), 1);
        assert_eq!(jobs.len(), 2);
    }
}
