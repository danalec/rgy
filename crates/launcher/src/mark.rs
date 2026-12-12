// SPDX-License-Identifier: Apache-2.0

//! The star that marks a row, as ink.
//!
//! A starred row carries a star and every other row carries the same
//! star's outline. Both faces say it: the window draws it in pixels, and
//! the terminal puts a `*` in the row's own cells, so that a person who
//! moved from one to the other reads the same mark.
//!
//! The picture is here, in the model, and not in either platform crate,
//! because a picture written twice is a picture that drifts. The two
//! windows each carried a nine-by-nine table of `#` blocks, and a mark of
//! blocks is not a star: a star's points are diagonals, and a diagonal
//! drawn in blocks is a staircase. It was nine cells across and drawn at
//! eighteen pixels, so the staircase was two pixels a step and every row
//! of the list had one. This is the star itself — the five points and the
//! five valleys between them, measured from its own corners — and every
//! pixel of the mark is as much ink as the shape covers of it, so the
//! points are smooth and the outline is a line a pixel and a half wide
//! rather than a border of cells.
//!
//! It is not a glyph of the row's face, and that is the other half of the
//! same decision: the X11 twin falls back to a font that holds nothing
//! but ASCII, and a face without U+2605 draws a box or nothing at all —
//! and a mark that only some machines can show is not a mark.
//!
//! The module is arithmetic over a box, and it is `no_std`: the crate
//! goes into the bare-metal gate, so nothing here divides by a float or
//! asks for a square root. The corners are whole thousandths of the
//! mark's side and the distance to a line is compared squared, which is
//! also what makes the picture the same one on a machine with no maths
//! library at all.

use alloc::vec::Vec;

/// The star's ten corners, in thousandths of the mark's own box: the five
/// points and the five valleys between them, in the order they are
/// joined, beginning at the point that looks up.
///
/// They are the corners of a **regular** star — ten points of one circle,
/// every other one pushed out to `sin 18 / sin 54` of the radius — written
/// out rather than computed, because a table of ten pairs is the picture
/// and a rotation at drawing time is a picture that rounds differently on
/// every machine. The box they are written in is square, and the shape
/// fills it from twenty-four to nine hundred and seventy-six thousandths
/// across, so the mark sits inside its own rectangle and nowhere else.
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
///
/// Four is seventeen levels of ink, which is more than an eye can tell
/// apart at eighteen pixels and little enough that the mask is drawn
/// afresh on every frame without being felt.
const SAMPLES: i64 = 4;

/// The ink of the mark, `side` by `side` pixels, row by row.
///
/// Each byte is how much of that pixel the shape covers, from 0 for none
/// to 255 for all of it, so a caller draws the mark by blending one
/// colour through these: the accent on a starred row and the dim on the
/// rest. A caller that wants a hard picture can take the bytes at 255 and
/// throw the rest away, but the edge is the point of them.
///
/// `starred` chooses the star or its outline. The mark is square and the
/// bytes are in the row's own order, so the pixel at `(x, y)` is
/// `mask[y * side + x]`.
///
/// A mark with no room is no ink: `side` of zero is an empty mask rather
/// than a panic, because a window narrower than its own content asks for
/// one.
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
///
/// The star is the same picture on every row of a list — the same box, the
/// same corners, the same ink — so it is measured once and the rows move
/// it. Asking for the mask again on each row is the same arithmetic a
/// dozen times a frame for an answer that cannot differ, and a window that
/// redraws on every key is where that arithmetic is felt.
#[derive(Debug, Clone)]
pub struct Mark {
    /// The side of the box both masks are of, in device pixels.
    side: u32,
    /// The ink of a starred row's mark.
    on: Vec<u8>,
    /// The ink of the mark of a row the user did not star.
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
    ///
    /// It is exactly [`mask`] of this box, asked once: the picture of a
    /// starred row and the picture of a row that is not.
    #[must_use]
    pub fn ink(&self, starred: bool) -> &[u8] {
        if starred { &self.on } else { &self.off }
    }
}

/// Where one sample of one pixel lies in the box, in thousandths.///
/// The pixel's own span is cut into [`SAMPLES`] equal pieces and the
/// sample is the middle of its piece, so the measure is the pixel's area
/// and not its corner: a shape that ends halfway across a pixel is half
/// ink, which is the whole of what anti-aliasing is.
fn sample(pixel: i64, step: i64, side: i64) -> i64 {
    // `2 * pixel * SAMPLES + 2 * step + 1` is the middle of the piece in
    // halves, and the denominator is the box in halves, so the division
    // is the position and not an index.
    (2 * pixel * SAMPLES + 2 * step + 1) * BOX / (2 * side * SAMPLES)
}

/// The star's ten edges, each as the pair of corners it joins.
///
/// The last of them closes the shape — the tenth corner back to the
/// first — which is why this is written out and not a `windows(2)` over
/// the table: a star whose outline stopped short of closing would be a
/// mark with a gap in it.
fn edges() -> impl Iterator<Item = ((i64, i64), (i64, i64))> {
    STAR.iter()
        .enumerate()
        .map(|(corner, start)| (*start, STAR[(corner + 1) % STAR.len()]))
}

/// Whether a point of the box is inside the star: the even-odd rule over
/// the ten corners, with the crossing compared by multiplication.
///
/// The comparison is cross-multiplied because a division would round, and
/// a shape that rounds is a shape that differs between two machines. The
/// products are thousandths by thousandths, which is a million, and an
/// `i64` holds nine million million of those.
fn inside(x: i64, y: i64) -> bool {
    let mut inside = false;
    for ((xi, yi), (xj, yj)) in edges() {
        // The edge is a crossing of this row only when its ends are on
        // either side of it, and the comparison is the half-open one so
        // that a point on a corner is counted once.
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

/// The half of the line the outline is drawn with, in thousandths: a hair
/// over fifty-six of them, which is a line of a pixel at eighteen pixels —
/// the width a star's own edge has when the star is that small — and never
/// thinner than half a pixel, because a line thinner than that is one a
/// person cannot see.
///
/// It is deliberately **thinner than the filled star is heavy**: an
/// eighteen-pixel star is a thin shape with a long edge, so a line drawn
/// fat enough to be bright would ink more of the box than the star it is
/// the edge of, and the empty mark would read as the heavier one of the
/// two.
fn half_line(side: i64) -> i64 {
    (500 / side).max(35)
}

/// Whether a point of the box is within `half` of one of the star's
/// edges: the distance to the nearest point of each segment, compared
/// squared, so that no root is asked for.
///
/// The distance to a **segment** and not to its line is what makes the
/// points of the star sharp: the end of an edge is its own limit, and a
/// line extended past it would draw a stroke where the star has none.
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
            // The perpendicular distance squared is `cross^2 / length`,
            // and the comparison is cross-multiplied for the reason
            // [`inside`] gives.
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

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    /// The side of the mark the windows draw at a hundred per cent, in
    /// device pixels — the one the picture is looked at.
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

    /// The star is a star: the middle of the mark is solid ink and the
    /// four corners of the box are clear, which is what tells a picture of
    /// five points from a picture of a square.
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

    /// The outline is the same star with a hole in it: the middle is
    /// clear, the box is not empty, and the whole picture weighs less than
    /// the filled star it is the edge of.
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

    /// The edge of the mark is ink of its own, and that is the defect this
    /// picture answers: a mark drawn in cells has nothing between full ink
    /// and none, so its diagonals are staircases. Every point of a star is
    /// a diagonal, so a star drawn that way is a staircase all over.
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

    /// The mark is straight: the ink of its left half is the ink of its
    /// right half, to within the rounding of one sample. A star that leans
    /// is a star drawn from numbers that do not agree with themselves.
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

    /// The picture is the shape and not the size: a mark drawn at twice
    /// the pixels is the same star with twice the edge, so the share of
    /// the box it inks barely moves.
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
}
