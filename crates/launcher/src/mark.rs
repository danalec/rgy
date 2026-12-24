// SPDX-License-Identifier: AGPL-3.0-only

//! The star that marks a row, as ink.

use alloc::vec::Vec;

/// The star's ten corners, in thousandths of the mark's own box: the five points and the five valleys between them, in the order they are
const STAR: [(i64, i64); 10] = [
    (500, 48),
    (612, 393),
    (976, 393),
    (682, 607),
    (794, 952),
    (500, 739),
    (206, 952),
    (318, 607),
    (24, 393),
    (388, 393),
];

/// The side of the box the corners are written in, in thousandths.
const BOX: i64 = 1000;

/// How many times a pixel is measured along each axis.
const SAMPLES: i64 = 4;

/// The ink of the mark, `side` by `side` pixels, row by row.
#[must_use]
pub fn mask(side: u32, starred: bool) -> Vec<u8> {
    let side = i64::from(side);
    if side <= 0 {
        return Vec::new();
    }
    let line = half_line(side);
    let samples = SAMPLES * SAMPLES;
    let mut mask = Vec::with_capacity((side * side) as usize);
    for y in 0..side {
        for x in 0..side {
            let mut ink = 0i64;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let (px, py) = (sample(x, sx, side), sample(y, sy, side));
                    let hit = if starred {
                        inside(px, py)
                    } else {
                        near_edge(px, py, line)
                    };
                    if hit {
                        ink += 1;
                    }
                }
            }
            mask.push((ink * 255 / samples) as u8);
        }
    }
    mask
}

/// A mark measured once, for a picture that draws it on every row.
#[derive(Debug, Clone)]
pub struct Mark {
    side: u32,
    on: Vec<u8>,
    off: Vec<u8>,
}

impl Mark {
    /// The two marks of a box `side` device pixels across.
    #[must_use]
    pub fn new(side: u32) -> Mark {
        Mark {
            side,
            on: mask(side, true),
            off: mask(side, false),
        }
    }

    /// The side of the box, in device pixels.
    #[must_use]
    pub fn side(&self) -> u32 {
        self.side
    }

    /// The ink of the mark of a row, row by row, `0..=255`.
    #[must_use]
    pub fn ink(&self, starred: bool) -> &[u8] {
        if starred { &self.on } else { &self.off }
    }
}

/// Where one sample of one pixel lies in the box, in thousandths./// The pixel's own span is cut into [`SAMPLES`] equal pieces and the
fn sample(pixel: i64, step: i64, side: i64) -> i64 {
    // `2 * pixel * SAMPLES + 2 * step + 1` is the middle of the piece in halves, and the denominator is the box in halves, so the division
    (2 * pixel * SAMPLES + 2 * step + 1) * BOX / (2 * side * SAMPLES)
}

/// The star's ten edges, each as the pair of corners it joins.
fn edges() -> impl Iterator<Item = ((i64, i64), (i64, i64))> {
    STAR.iter()
        .enumerate()
        .map(|(corner, start)| (*start, STAR[(corner + 1) % STAR.len()]))
}

/// Whether a point of the box is inside the star: the even-odd rule over the ten corners, with the crossing compared by multiplication.
fn inside(x: i64, y: i64) -> bool {
    let mut inside = false;
    for ((xi, yi), (xj, yj)) in edges() {
        // The edge is a crossing of this row only when its ends are on either side of it, and the comparison is the half-open one so
        if (yi > y) != (yj > y) {
            let down = yj - yi;
            let offset = (x - xi) * down;
            let crossing = (y - yi) * (xj - xi);
            if if down > 0 {
                offset < crossing
            } else {
                offset > crossing
            } {
                inside = !inside;
            }
        }
    }
    inside
}

/// The half of the line the outline is drawn with, in thousandths: a hair over fifty-six of them, which is a line of a pixel at eighteen pixels —
fn half_line(side: i64) -> i64 {
    (500 / side).max(35)
}

/// Whether a point of the box is within `half` of one of the star's edges: the distance to the nearest point of each segment, compared
fn near_edge(x: i64, y: i64, half: i64) -> bool {
    let limit = half * half;
    for ((ax, ay), (bx, by)) in edges() {
        let (dx, dy) = (bx - ax, by - ay);
        let (mx, my) = (x - ax, y - ay);
        let length = dx * dx + dy * dy;
        let along = mx * dx + my * dy;
        let near = if along <= 0 {
            mx * mx + my * my
        } else if along >= length {
            let (nx, ny) = (x - bx, y - by);
            nx * nx + ny * ny
        } else {
            // The perpendicular distance squared is `cross^2 / length`, and the comparison is cross-multiplied for the reason [`inside`] gives.
            let cross = mx * dy - my * dx;
            if cross * cross <= limit * length {
                return true;
            }
            continue;
        };
        if near <= limit {
            return true;
        }
    }
    false
}

/// Check whether `(x, y)` lies within `half` of any segment in `segs`.
type Seg = ((i64, i64), (i64, i64));

fn near_segments(x: i64, y: i64, segs: &[Seg], half: i64) -> bool {
    let limit = half * half;
    for &((ax, ay), (bx, by)) in segs {
        let (dx, dy) = (bx - ax, by - ay);
        let (mx, my) = (x - ax, y - ay);
        let length = dx * dx + dy * dy;
        let along = mx * dx + my * dy;
        let near = if along <= 0 {
            mx * mx + my * my
        } else if along >= length {
            let (nx, ny) = (x - bx, y - by);
            nx * nx + ny * ny
        } else {
            let cross = mx * dy - my * dx;
            if cross * cross <= limit * length {
                return true;
            }
            continue;
        };
        if near <= limit {
            return true;
        }
    }
    false
}

/// Supersampled alpha-coverage mask over a list of `0..=1000` line segments.
fn stroke_mask(side: u32, segs: &[Seg]) -> Vec<u8> {
    let side = i64::from(side);
    if side <= 0 {
        return Vec::new();
    }
    let line = half_line(side);
    let samples = SAMPLES * SAMPLES;
    let mut out = Vec::with_capacity((side * side) as usize);
    for y in 0..side {
        for x in 0..side {
            let mut ink = 0i64;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    if near_segments(sample(x, sx, side), sample(y, sy, side), segs, line) {
                        ink += 1;
                    }
                }
            }
            out.push((ink * 255 / samples) as u8);
        }
    }
    out
}

const FOLDER_SEGS: &[Seg] = &[
    ((100, 220), (390, 220)),
    ((390, 220), (460, 310)),
    ((460, 310), (870, 310)),
    ((870, 310), (870, 440)),
    ((100, 220), (100, 810)),
    ((100, 810), (860, 810)),
    ((100, 810), (210, 455)),
    ((210, 455), (910, 455)),
    ((910, 455), (860, 810)),
];

const FLOPPY_SEGS: &[Seg] = &[
    ((130, 130), (720, 130)),
    ((720, 130), (870, 280)),
    ((870, 280), (870, 870)),
    ((870, 870), (130, 870)),
    ((130, 870), (130, 130)),
    ((300, 130), (300, 370)),
    ((300, 370), (650, 370)),
    ((650, 370), (650, 130)),
    ((555, 195), (555, 300)),
    ((260, 870), (260, 560)),
    ((260, 560), (740, 560)),
    ((740, 560), (740, 870)),
];

const TRAY_DOWN_SEGS: &[Seg] = &[
    ((140, 660), (140, 840)),
    ((140, 840), (860, 840)),
    ((860, 840), (860, 660)),
    ((500, 160), (500, 650)),
    ((300, 470), (500, 660)),
    ((500, 660), (700, 470)),
];

const TRAY_UP_SEGS: &[Seg] = &[
    ((140, 660), (140, 840)),
    ((140, 840), (860, 840)),
    ((860, 840), (860, 660)),
    ((500, 160), (500, 650)),
    ((300, 340), (500, 150)),
    ((500, 150), (700, 340)),
];

/// Anti-aliased outline mask for the CAS Load (open folder) icon, matching the star's stroke weight.
#[must_use]
pub fn cas_load_mask(side: u32) -> Vec<u8> {
    stroke_mask(side, FOLDER_SEGS)
}

/// Anti-aliased outline mask for the CAS Save (floppy disk) icon, matching the star's stroke weight.
#[must_use]
pub fn cas_save_mask(side: u32) -> Vec<u8> {
    stroke_mask(side, FLOPPY_SEGS)
}

const EXPAND_OUT_SEGS: &[Seg] = &[
    // Top-right outward arrow
    ((560, 440), (840, 160)),
    ((620, 160), (840, 160)),
    ((840, 160), (840, 380)),
    // Bottom-left outward arrow
    ((440, 560), (160, 840)),
    ((160, 620), (160, 840)),
    ((160, 840), (380, 840)),
];

const EXPAND_IN_SEGS: &[Seg] = &[
    // Top-right inward arrow
    ((840, 160), (560, 440)),
    ((560, 220), (560, 440)),
    ((560, 440), (780, 440)),
    // Bottom-left inward arrow
    ((160, 840), (440, 560)),
    ((220, 560), (440, 560)),
    ((440, 560), (440, 780)),
];

const COPY_SEGS: &[Seg] = &[
    ((250, 660), (160, 660)),
    ((160, 660), (160, 160)),
    ((160, 160), (660, 160)),
    ((660, 160), (660, 250)),
    ((340, 340), (840, 340)),
    ((840, 340), (840, 840)),
    ((840, 840), (340, 840)),
    ((340, 840), (340, 340)),
];

/// Anti-aliased outline mask for the CAS plot expand/collapse button.
#[must_use]
pub fn cas_plot_expand_mask(side: u32, expanded: bool) -> Vec<u8> {
    stroke_mask(
        side,
        if expanded {
            EXPAND_IN_SEGS
        } else {
            EXPAND_OUT_SEGS
        },
    )
}

/// Anti-aliased outline mask for the CAS plot copy button.
#[must_use]
pub fn cas_plot_copy_mask(side: u32) -> Vec<u8> {
    stroke_mask(side, COPY_SEGS)
}

/// Anti-aliased outline mask for the minimal tray-arrow Load/Save icons.
#[must_use]
pub fn cas_arrow_mask(side: u32, is_save: bool) -> Vec<u8> {
    stroke_mask(
        side,
        if is_save {
            TRAY_DOWN_SEGS
        } else {
            TRAY_UP_SEGS
        },
    )
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    /// The side of the mark the windows draw at a hundred per cent, in device pixels — the one the picture is looked at.
    const SIDE: u32 = 18;

    /// The mask of a mark, as a picture: one line of numbers a row.
    fn rows(mask: &[u8], side: u32) -> Vec<Vec<u8>> {
        let side = side as usize;
        assert_eq!(mask.len(), side * side, "the mask is the box, all of it");
        mask.chunks(side).map(<[u8]>::to_vec).collect()
    }

    /// The ink of a mask: what a picture is worth, in bytes of coverage.
    fn weight(mask: &[u8]) -> u32 {
        mask.iter().map(|ink| u32::from(*ink)).sum()
    }

    #[test]
    fn the_mark_holds_the_two_pictures_of_its_own_box() {
        for side in [0u32, 9, 18, 36] {
            let mark = Mark::new(side);
            assert_eq!(mark.side(), side, "the mark knows its own box");
            assert_eq!(mark.ink(true), mask(side, true), "the starred picture");
            assert_eq!(mark.ink(false), mask(side, false), "and the empty one");
        }
    }

    #[test]
    fn the_mask_is_square_and_has_a_byte_for_every_pixel() {
        for side in 1..=40u32 {
            let picture = mask(side, true);
            assert_eq!(
                picture.len(),
                (side * side) as usize,
                "a mark {side} pixels across is {side} rows of {side} bytes"
            );
            assert!(
                mask(side, false).len() == picture.len(),
                "and the outline is measured in the same box"
            );
        }
        assert!(mask(0, true).is_empty(), "a mark with no room is no ink");
        assert!(mask(0, false).is_empty(), "nor is its outline");
    }

    /// The star is a star: the middle of the mark is solid ink and the four corners of the box are clear, which is what tells a picture of
    #[test]
    fn the_filled_star_is_solid_at_its_middle_and_clear_in_its_corners() {
        let rows = rows(&mask(SIDE, true), SIDE);
        let last = rows.len() - 1;
        assert_eq!(
            rows[SIDE as usize / 2][SIDE as usize / 2],
            255,
            "the middle is all ink"
        );
        for (corner, ink) in [
            ("top left", rows[0][0]),
            ("top right", rows[0][last]),
            ("bottom left", rows[last][0]),
            ("bottom right", rows[last][last]),
        ] {
            assert_eq!(ink, 0, "the {corner} corner of the box is clear");
        }
    }

    /// The outline is the same star with a hole in it: the middle is clear, the box is not empty, and the whole picture weighs less than
    #[test]
    fn the_outline_is_the_same_star_with_a_hole_in_it() {
        let filled = mask(SIDE, true);
        let outline = mask(SIDE, false);
        let rows = rows(&outline, SIDE);
        let last = rows.len() - 1;
        assert_eq!(
            rows[SIDE as usize / 2][SIDE as usize / 2],
            0,
            "the middle of an unstarred row's mark is empty"
        );
        assert_eq!(rows[0][0], 0, "and its corner of the box is clear");
        assert_eq!(rows[0][last], 0, "and the other corner");
        assert!(
            weight(&outline) > 0,
            "a mark that draws nothing is not a mark"
        );
        assert!(
            weight(&outline) < weight(&filled),
            "the outline is the edge of the star and not the star: {} of {}",
            weight(&outline),
            weight(&filled)
        );
    }

    /// The edge of the mark is ink of its own, and that is the defect this picture answers: a mark drawn in cells has nothing between full ink
    #[test]
    fn the_edge_of_the_mark_is_blended_and_not_a_stair() {
        for starred in [true, false] {
            let picture = mask(SIDE, starred);
            let blended = picture
                .iter()
                .filter(|ink| **ink > 0 && **ink < 255)
                .count();
            assert!(
                blended > SIDE as usize,
                "a mark of {SIDE} pixels has an edge of blended ink: {blended} pixels of it"
            );
            let full = picture.iter().filter(|ink| **ink == 255).count();
            assert!(full > 0, "and ink that is its colour all through");
        }
    }

    /// The mark is straight: the ink of its left half is the ink of its right half, to within the rounding of one sample.
    #[test]
    fn the_mark_is_straight_down_its_own_middle() {
        let side = SIDE as usize;
        for starred in [true, false] {
            let picture = mask(SIDE, starred);
            let mut left = 0u32;
            let mut right = 0u32;
            for (i, ink) in picture.iter().enumerate() {
                if i % side < side / 2 {
                    left += u32::from(*ink);
                } else {
                    right += u32::from(*ink);
                }
            }
            let (low, high) = (left.min(right), left.max(right));
            assert!(
                high - low <= high / 20,
                "the two halves of the mark are the same mark: {left} and {right}"
            );
        }
    }

    /// The picture is the shape and not the size: a mark drawn at twice the pixels is the same star with twice the edge, so the share of
    #[test]
    fn the_mark_keeps_its_shape_when_it_is_drawn_bigger() {
        let share = |side: u32, starred: bool| {
            let picture = mask(side, starred);
            f64::from(weight(&picture)) / f64::from(side * side) / 255.0
        };
        for starred in [true, false] {
            let small = share(SIDE, starred);
            let large = share(SIDE * 4, starred);
            assert!(
                large > small - 0.02 && large < small + 0.02,
                "the mark at {SIDE} pixels inks {small:.3} of its box and at {} it inks {large:.3}",
                SIDE * 4
            );
        }
    }

    #[test]
    fn cas_header_icon_masks_are_square_and_anti_aliased() {
        for side in [0u32, 16] {
            for m in [
                cas_load_mask(side),
                cas_save_mask(side),
                cas_arrow_mask(side, false),
                cas_arrow_mask(side, true),
                cas_plot_expand_mask(side, false),
                cas_plot_expand_mask(side, true),
                cas_plot_copy_mask(side),
            ] {
                assert_eq!(m.len(), (side * side) as usize);
                if side > 0 {
                    assert!(m.iter().any(|&v| v > 0));
                    assert!(m.contains(&0));
                    assert!(m.iter().any(|&v| v > 0 && v < 255));
                }
            }
        }
    }
}
