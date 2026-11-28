//! Pure prefetch policy: what to decode next, for which image, at what quality.
//!
//! The app owns the caches and the decode service; this module only answers the
//! scheduling question. That makes the policy testable without a window, GPU or
//! filesystem.
//!
//! Rules (from the performance review):
//! * level 0 (preview) and level 1 (screen-fit) for the current image;
//! * preview **and** screen-fit for every neighbour in the ±2 window, so a step
//!   can hit an already-decoded, already-uploaded sharp texture;
//! * full resolution only when the current image is zoomed past fit;
//! * screen-fit decodes are sized to the *fitted image*, not the viewport, and a
//!   cached copy is re-decoded when a resize makes it too small;
//! * never request work that a cached frame or texture already covers.

use pica_core::DecodeLevel;

/// How many neighbours on each side are kept warm.
pub const WINDOW_RADIUS: usize = 2;
/// Screen-fit is warmed for the whole window.
pub const SCREENFIT_RADIUS: usize = WINDOW_RADIUS;
/// Preview decode size for neighbours (physical pixels on the long edge).
pub const PREVIEW_DIM: u32 = 320;

/// Fit-sized decodes may be a little smaller than the displayed rectangle. DCT
/// scale factors are coarse (1, 1/2, 1/4, 1/8); aiming at the exact fit size
/// often forces the next full decode for no visible gain. 0.8 allows up to a
/// 1.25× GPU upscale, which keeps a 3000 px half-decode for a 3600 px fit.
pub const FIT_TARGET_FRACTION: f32 = 0.8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrefetchJob {
    pub file_id: u64,
    pub level: DecodeLevel,
    pub target_max_dim: Option<u32>,
}

/// What a cached frame/texture actually holds. The level alone is not enough:
/// a screen-fit copy decoded for a 600 px window is not a screen-fit copy for a
/// 3800 px window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachedCopy {
    pub level: DecodeLevel,
    /// Long edge of the decoded/texture pixels (post-orientation).
    pub long_edge: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct PrefetchInput<'a> {
    pub current: u64,
    /// Current window, including the current id (any order).
    pub window: &'a [u64],
    /// True when the view is zoomed beyond fit; full resolution is only useful
    /// then.
    pub zoomed: bool,
    pub preview_dim: u32,
}

/// Plans the decode jobs for a navigation step, resize or zoom change.
///
/// * `screen_target(id)` returns the long edge a screen-fit decode should reach
///   for that image in the current viewport (see [`fitted_screen_target`]), or
///   `None` until the image dimensions are known. Unknown dimensions defer the
///   screen-fit request until its preview has arrived, avoiding a full decode
///   sized to the whole viewport.
/// * `frame_copy(id)` / `texture_copy(id)` report the cached quality.
pub fn plan(
    input: &PrefetchInput<'_>,
    screen_target: impl Fn(u64) -> Option<u32>,
    frame_copy: impl Fn(u64) -> Option<CachedCopy>,
    texture_copy: impl Fn(u64) -> Option<CachedCopy>,
) -> Vec<PrefetchJob> {
    let copy = |id: u64| best_copy(frame_copy(id), texture_copy(id));
    let required = |id: u64| screen_target(id).map(|target| target.max(1));
    let preview_dim = input.preview_dim.max(1);
    let mut jobs = Vec::new();

    let current = copy(input.current);
    let current_target = required(input.current);

    if current.is_none() {
        jobs.push(PrefetchJob {
            file_id: input.current,
            level: DecodeLevel::Preview,
            target_max_dim: Some(preview_dim),
        });
    }
    if let Some(target) = current_target {
        if !covers(current, target) {
            jobs.push(PrefetchJob {
                file_id: input.current,
                level: DecodeLevel::ScreenFit,
                target_max_dim: Some(target),
            });
        }
    }
    if input.zoomed && current.map(|copy| copy.level) != Some(DecodeLevel::FullRes) {
        jobs.push(PrefetchJob {
            file_id: input.current,
            level: DecodeLevel::FullRes,
            target_max_dim: None,
        });
    }

    let mut neighbours: Vec<u64> = input
        .window
        .iter()
        .copied()
        .filter(|id| *id != input.current)
        .collect();
    // Nearest neighbours first, then stable by id for deterministic tests.
    neighbours.sort_by_key(|id| (id.abs_diff(input.current), *id));

    // Screen-fit first: when the user steps, this is the texture that makes the
    // new image sharp immediately. Previews are cheap and have higher queue
    // priority anyway.
    for id in &neighbours {
        if id.abs_diff(input.current) > SCREENFIT_RADIUS as u64 {
            continue;
        }
        if let Some(target) = required(*id) {
            if !covers(copy(*id), target) {
                jobs.push(PrefetchJob {
                    file_id: *id,
                    level: DecodeLevel::ScreenFit,
                    target_max_dim: Some(target),
                });
            }
        }
    }
    for id in &neighbours {
        if copy(*id).is_none() {
            jobs.push(PrefetchJob {
                file_id: *id,
                level: DecodeLevel::Preview,
                target_max_dim: Some(preview_dim),
            });
        }
    }

    jobs
}

/// Long edge to request for a screen-fit decode of `image` in `viewport`.
///
/// `screen_max` caps the request at the physical viewport's long edge. The
/// result is never larger than the displayed image; it may be up to 25% smaller
/// so that a coarse DCT step can be used instead of a full decode.
/// Quantizes a desired screen-fit size to the actual decoded long edge that the
/// JPEG DCT scale factors can produce (1/8, 1/4, 1/2, 1).
///
/// This makes two different viewport sizes that select the same DCT factor
/// produce the same request target. Without it, re-planning after a preview or
/// resize would cancel and restart a decode that would have produced the same
/// pixels.
pub fn quantize_screen_target(image_long: u32, desired: u32) -> u32 {
    let image_long = image_long.max(1);
    let desired = desired.max(1);
    for denominator in [8u32, 4, 2, 1] {
        let edge = image_long.div_ceil(denominator);
        if edge >= desired {
            return edge;
        }
    }
    image_long
}

pub fn fitted_screen_target(
    viewport_w: f32,
    viewport_h: f32,
    image_w: u32,
    image_h: u32,
    screen_max: u32,
) -> u32 {
    let screen_max = screen_max.max(1);
    if image_w == 0 || image_h == 0 || viewport_w <= 0.0 || viewport_h <= 0.0 {
        return screen_max;
    }
    let scale = (viewport_w / image_w as f32).min(viewport_h / image_h as f32);
    let displayed_long = image_w.max(image_h) as f32 * scale;
    ((displayed_long * FIT_TARGET_FRACTION).round() as u32).clamp(1, screen_max)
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

/// A cached copy covers a screen-fit target when it is full resolution, or when
/// it is at least screen-fit quality and large enough for this viewport.
fn covers(copy: Option<CachedCopy>, target: u32) -> bool {
    copy.is_some_and(|copy| {
        copy.level == DecodeLevel::FullRes
            || (copy.level >= DecodeLevel::ScreenFit && copy.long_edge >= target)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    static WINDOW: [u64; 5] = [0, 1, 2, 3, 4];

    fn input(zoomed: bool) -> PrefetchInput<'static> {
        PrefetchInput {
            current: 2,
            window: &WINDOW,
            zoomed,
            preview_dim: PREVIEW_DIM,
        }
    }

    fn count(jobs: &[PrefetchJob], level: DecodeLevel) -> usize {
        jobs.iter().filter(|job| job.level == level).count()
    }

    fn no_copy(_: u64) -> Option<CachedCopy> {
        None
    }

    fn plan_default(zoomed: bool) -> Vec<PrefetchJob> {
        plan(&input(zoomed), |_| Some(2560), no_copy, no_copy)
    }

    #[test]
    fn fit_plan_warms_current_and_neighbours_at_screen_size() {
        let jobs = plan_default(false);
        assert_eq!(count(&jobs, DecodeLevel::ScreenFit), 5);
        assert_eq!(count(&jobs, DecodeLevel::Preview), 5);
        assert_eq!(count(&jobs, DecodeLevel::FullRes), 0);
        assert!(jobs.iter().all(|job| job.target_max_dim.is_some()));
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
        assert_eq!(full[0].target_max_dim, None);
    }

    #[test]
    fn cached_screen_fit_copy_that_is_too_small_is_redecoded() {
        let mut frames = HashMap::new();
        frames.insert(
            2u64,
            CachedCopy {
                level: DecodeLevel::ScreenFit,
                long_edge: 1500,
            },
        );
        let jobs = plan(
            &input(false),
            |_| Some(2880),
            |id| frames.get(&id).copied(),
            no_copy,
        );
        let current_fit: Vec<_> = jobs
            .iter()
            .filter(|job| job.file_id == 2 && job.level == DecodeLevel::ScreenFit)
            .collect();
        assert_eq!(current_fit.len(), 1);
        assert_eq!(current_fit[0].target_max_dim, Some(2880));
        // A preview is not needed: the (small) screen-fit copy is still better.
        assert!(!jobs
            .iter()
            .any(|job| job.file_id == 2 && job.level == DecodeLevel::Preview));
    }

    #[test]
    fn cached_screen_fit_copy_that_is_large_enough_suppresses_work() {
        let mut frames = HashMap::new();
        frames.insert(
            2u64,
            CachedCopy {
                level: DecodeLevel::ScreenFit,
                long_edge: 3000,
            },
        );
        let jobs = plan(
            &input(false),
            |_| Some(2880),
            |id| frames.get(&id).copied(),
            no_copy,
        );
        assert!(jobs.iter().all(|job| job.file_id != 2));
    }

    #[test]
    fn a_large_texture_covers_even_when_the_frame_is_smaller() {
        let mut frames = HashMap::new();
        frames.insert(
            2u64,
            CachedCopy {
                level: DecodeLevel::ScreenFit,
                long_edge: 1500,
            },
        );
        let mut textures = HashMap::new();
        textures.insert(
            2u64,
            CachedCopy {
                level: DecodeLevel::ScreenFit,
                long_edge: 3000,
            },
        );
        let jobs = plan(
            &input(false),
            |_| Some(2880),
            |id| frames.get(&id).copied(),
            |id| textures.get(&id).copied(),
        );
        assert!(jobs.iter().all(|job| job.file_id != 2));
    }

    #[test]
    fn a_full_res_copy_covers_screen_fit_and_zoom() {
        let mut frames = HashMap::new();
        frames.insert(
            2u64,
            CachedCopy {
                level: DecodeLevel::FullRes,
                long_edge: 6000,
            },
        );
        let jobs = plan(
            &input(true),
            |_| Some(3456),
            |id| frames.get(&id).copied(),
            no_copy,
        );
        assert!(jobs.iter().all(|job| job.file_id != 2));
    }

    #[test]
    fn preview_only_neighbour_gets_screen_fit() {
        let mut frames = HashMap::new();
        frames.insert(
            1u64,
            CachedCopy {
                level: DecodeLevel::Preview,
                long_edge: 320,
            },
        );
        let jobs = plan(
            &input(false),
            |_| Some(2560),
            |id| frames.get(&id).copied(),
            no_copy,
        );
        assert!(jobs
            .iter()
            .any(|job| job.file_id == 1 && job.level == DecodeLevel::ScreenFit));
        assert!(!jobs
            .iter()
            .any(|job| job.file_id == 1 && job.level == DecodeLevel::Preview));
    }

    #[test]
    fn per_image_fit_targets_are_used() {
        let jobs = plan(
            &input(false),
            |id| Some(if id == 1 { 1111 } else { 2222 }),
            no_copy,
            no_copy,
        );
        let current = jobs
            .iter()
            .find(|job| job.file_id == 2 && job.level == DecodeLevel::ScreenFit)
            .unwrap();
        assert_eq!(current.target_max_dim, Some(2222));
        let neighbour = jobs
            .iter()
            .find(|job| job.file_id == 1 && job.level == DecodeLevel::ScreenFit)
            .unwrap();
        assert_eq!(neighbour.target_max_dim, Some(1111));
    }

    #[test]
    fn current_screen_fit_is_planned_before_neighbour_screen_fits() {
        let jobs = plan_default(false);
        let current = jobs
            .iter()
            .position(|job| job.file_id == 2 && job.level == DecodeLevel::ScreenFit)
            .expect("current screen fit");
        let nearest = jobs
            .iter()
            .position(|job| job.file_id == 1 && job.level == DecodeLevel::ScreenFit)
            .expect("nearest screen fit");
        let farthest = jobs
            .iter()
            .position(|job| job.file_id == 0 && job.level == DecodeLevel::ScreenFit)
            .expect("farthest screen fit");
        assert!(current < nearest);
        assert!(nearest < farthest);
    }

    #[test]
    fn same_level_but_larger_copy_is_an_upgrade() {
        let current = CachedCopy {
            level: DecodeLevel::ScreenFit,
            long_edge: 1500,
        };
        let resized = CachedCopy {
            level: DecodeLevel::ScreenFit,
            long_edge: 3000,
        };
        assert!(is_better(Some(current), resized));
        assert!(!is_better(Some(resized), current));
        assert!(is_better(None, current));
        assert!(is_better(
            Some(current),
            CachedCopy {
                level: DecodeLevel::FullRes,
                long_edge: 6000,
            }
        ));
    }

    #[test]
    fn full_res_is_needed_only_when_zoomed_and_not_already_cached() {
        assert!(!needs_full_res(1.0, None));
        assert!(!needs_full_res(0.5, None));
        assert!(needs_full_res(1.2, None));
        assert!(needs_full_res(1.2, Some(DecodeLevel::ScreenFit)));
        assert!(!needs_full_res(1.2, Some(DecodeLevel::FullRes)));
    }

    #[test]
    fn fitted_target_tracks_the_displayed_image_not_the_viewport() {
        // 6000×4000 in 3800×2400: displayed 3600×2400, so aim at 2880 (half).
        assert_eq!(fitted_screen_target(3800.0, 2400.0, 6000, 4000, 3800), 2880);
        // Same photo in the default 2560-wide window: aim at 2048 (half).
        assert_eq!(fitted_screen_target(2560.0, 1720.0, 6000, 4000, 2560), 2048);
        // Portrait: height-limited fit.
        assert_eq!(fitted_screen_target(3800.0, 2400.0, 4000, 6000, 3800), 1920);
        // Panorama: still targets the long edge, not the short one.
        assert_eq!(
            fitted_screen_target(3800.0, 2400.0, 12000, 3000, 3800),
            3040
        );
        // A tiny window should not request less than 1 px.
        assert_eq!(fitted_screen_target(10.0, 10.0, 0, 0, 2560), 2560);
    }

    #[test]
    fn unknown_dimensions_defer_screen_fit_until_preview() {
        let jobs = plan(&input(false), |_| None, no_copy, no_copy);
        assert_eq!(count(&jobs, DecodeLevel::ScreenFit), 0);
        assert_eq!(count(&jobs, DecodeLevel::Preview), 5);
    }

    #[test]
    fn dct_scale_quantization_prevents_needless_retargets() {
        // Both a 2048 and a 2560 request on a 6000 px image choose 1/2.
        assert_eq!(quantize_screen_target(6000, 2048), 3000);
        assert_eq!(quantize_screen_target(6000, 2560), 3000);
        assert_eq!(quantize_screen_target(6000, 2880), 3000);
        // Above 3000 the half decode is too small.
        assert_eq!(quantize_screen_target(6000, 3456), 6000);
        // Small windows choose a cheap DCT factor.
        assert_eq!(quantize_screen_target(6000, 480), 750);
        assert_eq!(quantize_screen_target(3000, 2400), 3000);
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
            |_| Some(2560),
            no_copy,
            no_copy,
        );
        assert_eq!(count(&jobs, DecodeLevel::Preview), 1);
        assert_eq!(count(&jobs, DecodeLevel::ScreenFit), 1);
    }
}
