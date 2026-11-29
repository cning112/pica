//! Resizing a window that has no frame (ADR-0026).

use winit::window::{CursorIcon, ResizeDirection};

/// How close to an edge, in logical pixels, a press resizes.
pub const MARGIN: f32 = 6.0;

/// The edge or corner under `position` in a window of `size`.
pub fn at(position: (f32, f32), size: (f32, f32), margin: f32) -> Option<ResizeDirection> {
    use ResizeDirection::*;
    let side = |at: f32, length: f32, reach: f32| {
        if at < reach {
            -1
        } else if at >= length - reach {
            1
        } else {
            0
        }
    };
    let near = (
        side(position.0, size.0, margin),
        side(position.1, size.1, margin),
    );
    if near == (0, 0) {
        return None;
    }
    // Along an edge, the ends reach further to make corners easy to hit.
    let corner = (
        side(position.0, size.0, margin * 3.0),
        side(position.1, size.1, margin * 3.0),
    );
    Some(match corner {
        (-1, -1) => NorthWest,
        (1, -1) => NorthEast,
        (-1, 1) => SouthWest,
        (1, 1) => SouthEast,
        _ => match near {
            (-1, _) => West,
            (1, _) => East,
            (_, -1) => North,
            _ => South,
        },
    })
}

pub fn cursor(direction: ResizeDirection) -> CursorIcon {
    CursorIcon::from(direction)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ResizeDirection::*;

    #[test]
    fn edges_and_corners_are_found_and_the_middle_is_not() {
        let find = |x, y| at((x, y), (800.0, 600.0), 6.0);
        assert_eq!(find(400.0, 300.0), None);
        assert_eq!(find(7.0, 300.0), None);
        assert_eq!(find(2.0, 300.0), Some(West));
        assert_eq!(find(799.0, 300.0), Some(East));
        assert_eq!(find(400.0, 1.0), Some(North));
        assert_eq!(find(400.0, 599.0), Some(South));
        assert_eq!(find(2.0, 2.0), Some(NorthWest));
        assert_eq!(find(798.0, 598.0), Some(SouthEast));
        // Near the end of an edge counts as the corner.
        assert_eq!(find(2.0, 590.0), Some(SouthWest));
        assert_eq!(find(790.0, 2.0), Some(NorthEast));
    }
}
