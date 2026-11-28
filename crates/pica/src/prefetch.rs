//! Pure prefetch policy: what to decode next, for which image, at what quality.
//!
//! The app owns the caches and the decode service; this module only answers the
//! scheduling question. That makes the policy testable without a window, GPU or
//! filesystem.
//!
//! Rules (fixes from the performance review):
//! * level 0 (preview) and level 1 (screen-fit) for the current image;
//! * preview **and** screen-fit for both neighbours on each side, so a step can
//!   hit an already-decoded, already-uploaded screen-fit texture;
//! * full resolution only when the current image is zoomed past fit;
//! * never request work that a cached frame or texture already covers.

use pica_core::DecodeLevel;

/// How many neighbours on each side are kept warm.
pub const WINDOW_RADIUS: usize = 2;
/// Screen-fit is prefetched for the whole window. Two steps of lead time is
/// what makes a 30 Hz hold land on already-sharp images; one step is too short
/// for a 24 MP screen-fit decode. Outside the window, jobs are cancelled.
pub const SCREENFIT_RADIUS: usize = WINDOW_RADIUS;
/// Preview decode size for neighbours (physical pixels on the long edge).
pub const PREVIEW_DIM: u32 = 320;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrefetchJob {
    pub file_id: u64,
    pub level: DecodeLevel,
    pub target_max_dim: Option<u32>,
}

#[derive(Debug, Clone, Copy)]
pub struct PrefetchInput<'a> {
    pub current: u64,
    /// Current window, including the current id (any order).
    pub window: &'a [u64],
    /// True when the view is zoomed beyond fit; full resolution is only useful
    /// then.
    pub zoomed: bool,
    /// Long edge of the physical viewport.
    pub screen_max: u32,
    pub preview_dim: u32,
}

/// Plans the decode jobs for a navigation step or zoom change.
///
/// `frame_level` and `texture_level` return the best cached level for an image
/// (or `None`). The better of the two suppresses work that is already covered.
pub fn plan(
    input: &PrefetchInput<'_>,
    frame_level: impl Fn(u64) -> Option<DecodeLevel>,
    texture_level: impl Fn(u64) -> Option<DecodeLevel>,
) -> Vec<PrefetchJob> {
    let effective = |id: u64| best_level(frame_level(id), texture_level(id));
    let screen_max = input.screen_max.max(1);
    let preview_dim = input.preview_dim.max(1);
    let mut jobs = Vec::new();

    let current = effective(input.current);
    if needs(current, DecodeLevel::Preview) {
        jobs.push(PrefetchJob {
            file_id: input.current,
            level: DecodeLevel::Preview,
            target_max_dim: Some(preview_dim),
        });
    }
    if needs(current, DecodeLevel::ScreenFit) {
        jobs.push(PrefetchJob {
            file_id: input.current,
            level: DecodeLevel::ScreenFit,
            target_max_dim: Some(screen_max),
        });
    }
    if input.zoomed && needs(current, DecodeLevel::FullRes) {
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
        if id.abs_diff(input.current) <= SCREENFIT_RADIUS as u64
            && needs(effective(*id), DecodeLevel::ScreenFit)
        {
            jobs.push(PrefetchJob {
                file_id: *id,
                level: DecodeLevel::ScreenFit,
                target_max_dim: Some(screen_max),
            });
        }
    }
    for id in &neighbours {
        if needs(effective(*id), DecodeLevel::Preview) {
            jobs.push(PrefetchJob {
                file_id: *id,
                level: DecodeLevel::Preview,
                target_max_dim: Some(preview_dim),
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

fn best_level(a: Option<DecodeLevel>, b: Option<DecodeLevel>) -> Option<DecodeLevel> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn needs(have: Option<DecodeLevel>, required: DecodeLevel) -> bool {
    have.is_none_or(|level| level < required)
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
            screen_max: 2560,
            preview_dim: PREVIEW_DIM,
        }
    }

    fn count(jobs: &[PrefetchJob], level: DecodeLevel) -> usize {
        jobs.iter().filter(|job| job.level == level).count()
    }

    #[test]
    fn fit_plan_warms_current_and_neighbours_at_screen_size() {
        let jobs = plan(&input(false), |_| None, |_| None);
        assert_eq!(count(&jobs, DecodeLevel::ScreenFit), 5);
        assert_eq!(count(&jobs, DecodeLevel::Preview), 5);
        assert_eq!(count(&jobs, DecodeLevel::FullRes), 0);
        assert!(jobs.iter().all(|job| job.target_max_dim.is_some()));
    }

    #[test]
    fn full_resolution_is_only_requested_for_a_zoomed_current_image() {
        let jobs = plan(&input(true), |_| None, |_| None);
        let full: Vec<_> = jobs
            .iter()
            .filter(|job| job.level == DecodeLevel::FullRes)
            .collect();
        assert_eq!(full.len(), 1);
        assert_eq!(full[0].file_id, 2);
        assert_eq!(full[0].target_max_dim, None);
    }

    #[test]
    fn cached_textures_and_frames_suppress_work() {
        let mut frames = HashMap::new();
        frames.insert(2u64, DecodeLevel::FullRes);
        let mut textures = HashMap::new();
        textures.insert(1u64, DecodeLevel::ScreenFit);
        textures.insert(3u64, DecodeLevel::Preview);

        let jobs = plan(
            &input(false),
            |id| frames.get(&id).copied(),
            |id| textures.get(&id).copied(),
        );

        assert!(
            jobs.iter().all(|job| job.file_id != 2),
            "full-res current needs no more work"
        );
        assert!(
            jobs.iter().all(|job| job.file_id != 1),
            "screen-fit neighbour needs no more work"
        );
        // Neighbour 3 only has a preview, so screen-fit is still requested, but
        // not another preview.
        assert!(jobs
            .iter()
            .any(|job| job.file_id == 3 && job.level == DecodeLevel::ScreenFit));
        assert!(!jobs
            .iter()
            .any(|job| job.file_id == 3 && job.level == DecodeLevel::Preview));
        // Other neighbours still get both levels.
        assert!(jobs
            .iter()
            .any(|job| job.file_id == 0 && job.level == DecodeLevel::ScreenFit));
        assert!(jobs
            .iter()
            .any(|job| job.file_id == 0 && job.level == DecodeLevel::Preview));
        assert!(jobs
            .iter()
            .any(|job| job.file_id == 4 && job.level == DecodeLevel::Preview));
    }

    #[test]
    fn a_better_frame_suppresses_a_lower_texture() {
        let mut frames = HashMap::new();
        frames.insert(2u64, DecodeLevel::ScreenFit);
        let mut textures = HashMap::new();
        textures.insert(2u64, DecodeLevel::Preview);

        let jobs = plan(
            &input(false),
            |id| frames.get(&id).copied(),
            |id| textures.get(&id).copied(),
        );
        assert!(
            jobs.iter().all(|job| job.file_id != 2),
            "preview texture + screen-fit frame already covers the current image"
        );
    }

    #[test]
    fn current_screen_fit_is_planned_before_neighbour_screen_fits() {
        let jobs = plan(&input(false), |_| None, |_| None);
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
    fn full_res_is_needed_only_when_zoomed_and_not_already_cached() {
        assert!(!needs_full_res(1.0, None));
        assert!(!needs_full_res(0.5, None));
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
                screen_max: 2560,
                preview_dim: PREVIEW_DIM,
            },
            |_| None,
            |_| None,
        );
        assert_eq!(count(&jobs, DecodeLevel::Preview), 1);
        assert_eq!(count(&jobs, DecodeLevel::ScreenFit), 1);
    }
}
