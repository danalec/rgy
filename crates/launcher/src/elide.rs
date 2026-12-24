// SPDX-License-Identifier: AGPL-3.0-only

//! A name that does not fit, cut in the middle.
//!
//! A row shows a file's name, and the end of a name is where the file
//! says what it is: `.xlsx`, `.tar.gz`, `_v2`. A name cut at its **end** —
//! which is what a text drawing does by default — loses exactly that, and
//! twelve rows of `Relatório_de_contas_do_pri…` are twelve rows a user has
//! to open to tell apart. So a name that does not fit is cut in its
//! **middle**: the start, an ellipsis, and the end kept whole.
//!
//! Which characters go is decided here and measured by the caller. The
//! model has no font, so the caller is asked how wide a piece of text is
//! and this module says which pieces to draw; the two pictures (Windows
//! and X11) draw the answer and never decide it again. A cut decided in
//! each picture would be a cut the two could disagree about.
//!
//! The room is always enough or the answer says so: when the end of the
//! name is too long to keep — or there is no end worth keeping — the name
//! is cut the ordinary way, at its end, with the ellipsis after it.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// What stands where the middle of a name went.
pub const ELLIPSIS: &str = "…";

/// The longest end of a name that is kept whole, in characters.
///
/// An end of sixteen characters is the longest that leaves a start worth
/// reading in the width a row has; a longer one is a tail and not an
/// extension, and a name with a tail is cut like any other.
pub const MAX_END: usize = 16;

/// The longest segment before the extension that is read as part of it.
///
/// `archive.tar.gz` is an archive, and what says so is `.tar.gz` and not
/// `.gz`; the segment before the last dot is taken into the end when it is
/// this short (`tar`, `d`), and not when it is a word.
pub const MAX_INNER: usize = 3;

/// How much of a name to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cut {
    /// How many characters to draw from the start.
    pub head: usize,
    /// How many characters to draw from the end.
    pub end: usize,
}

/// The end of a name worth keeping whole: its extension, and the short
/// segment before it when the name has two.
///
/// In characters, the dot included. Zero when the name has no end to
/// keep: a dot at the very start (`.bashrc`) is the whole name and not an
/// extension, and an end longer than [`MAX_END`] is a tail.
pub fn end_of(name: &str) -> usize {
    let Some(dot) = name.rfind('.') else {
        return 0;
    };
    let end_chars = name[dot..].chars().count();
    if dot == 0 || end_chars > MAX_END {
        return 0;
    }
    // The segment before the extension: from the dot before it, or from
    // the start of the name. A name that is all segment (`ab.txt`) has
    // one extension and none before it.
    let before = name[..dot].rfind('.');
    let inner = match before {
        Some(at) if at > 0 => name[at + 1..dot].chars().count(),
        _ => name[..dot].chars().count(),
    };
    let from = if inner > 0 && inner <= MAX_INNER {
        before.unwrap_or(0)
    } else {
        dot
    };
    // A dot at the very start is not a segment's own: `.tar.gz` is a
    // name with a dot at its start and one extension, and it keeps the
    // `.gz`.
    let from = if from == 0 { dot } else { from };
    name[from..].chars().count()
}

/// Which characters of `name` to draw so that it fits in `room`.
///
/// `width` says how wide a piece of text is, in whatever unit `room` is
/// in. `None` when the whole name fits: there is nothing to cut.
///
/// The measurer may need to be asked in a state of its own (a renderer
/// is asked through its fonts), so it is `FnMut`: it is asked in order
/// and never kept.
///
/// The answer is the longest start that leaves room for the ellipsis and
/// for the end ([`end_of`]), and when the end does not fit — or there is
/// none — the longest start that leaves room for the ellipsis alone. The
/// start is found by halving, which needs the width of a start to grow
/// with its length: a font's does, within the kerning of one pair.
pub fn cut(name: &str, room: i32, mut width: impl FnMut(&str) -> i32) -> Option<Cut> {
    if width(name) <= room {
        return None;
    }
    let head_room = room - width(ELLIPSIS);
    let end = end_of(name);
    let end_piece = end_at(name, end);
    let with_end = head_room - width(end_piece);
    if end > 0
        && with_end >= 0
        && let Some(head) = longest_head(name, name.len() - end_piece.len(), with_end, &mut width)
    {
        return Some(Cut { head, end });
    }
    let head = longest_head(name, name.len(), head_room, &mut width).unwrap_or(0);
    Some(Cut { head, end: 0 })
}

/// The last `end` characters of the name.
fn end_at(name: &str, end: usize) -> &str {
    if end == 0 {
        return "";
    }
    let at = name
        .char_indices()
        .rev()
        .nth(end - 1)
        .map(|(at, _)| at)
        .unwrap_or(0);
    &name[at..]
}

/// The longest start of the name — in characters — that ends within
/// `limit` bytes and is not wider than `room`.
///
/// `limit` is a character boundary (the name's end, or where the kept end
/// begins). `None` when the room is less than nothing.
fn longest_head(
    name: &str,
    limit: usize,
    room: i32,
    width: &mut impl FnMut(&str) -> i32,
) -> Option<usize> {
    if room < 0 {
        return None;
    }
    // Every character boundary up to the limit, the limit's own included.
    let mut bounds: Vec<usize> = name
        .char_indices()
        .map(|(at, _)| at)
        .take_while(|&at| at <= limit)
        .collect();
    if bounds.last() != Some(&limit) {
        bounds.push(limit);
    }
    // The last boundary whose start fits. The first is the empty start,
    // which always fits, so the answer exists.
    let mut low = 0;
    let mut high = bounds.len() - 1;
    while low < high {
        let mid = (low + high).div_ceil(2);
        if width(&name[..bounds[mid]]) <= room {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    Some(low)
}

/// The name in runs of matched and unmatched characters, with the cut in
/// its middle.
///
/// The matched characters are a list of character offsets in the name —
/// the first character is 0 — and a fuzzy match's characters are not next
/// to each other, so the runs are what the eye reads as "the part that
/// matched". The offsets count characters and not bytes: an accent is two
/// bytes wide, and a mask of bytes picks out the wrong letters of every
/// name that has one in front of the match.
///
/// A cut name keeps the marks of the characters it still shows, and the
/// ellipsis is never matched: it stands for characters that are gone, and
/// a mark on it would be a mark on nothing.
pub fn runs(name: &str, matched: &[u32], cut: Option<Cut>) -> Vec<(String, bool)> {
    let chars: Vec<char> = name.chars().collect();
    let mut mask = vec![false; chars.len()];
    for &p in matched {
        if let Some(i) = usize::try_from(p).ok()
            && i < mask.len()
        {
            mask[i] = true;
        }
    }
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut push = |ch: char, matched: bool| match out.last_mut() {
        Some(last) if last.1 == matched => last.0.push(ch),
        _ => out.push((String::from(ch), matched)),
    };
    let (head, end) = match cut {
        None => (chars.len(), 0),
        Some(cut) => (cut.head, cut.end),
    };
    for (i, &ch) in chars.iter().enumerate().take(head) {
        push(ch, mask[i]);
    }
    if cut.is_some() {
        // The start may reach the end: a name whose middle went whole.
        if head + end < chars.len() {
            push(ELLIPSIS.chars().next().unwrap_or('…'), false);
        }
        for (i, &ch) in chars
            .iter()
            .enumerate()
            .skip(chars.len().saturating_sub(end))
        {
            push(ch, mask[i]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    /// A width where every character is ten wide and the ellipsis twenty.
    fn width(text: &str) -> i32 {
        text.chars().map(|ch| if ch == '…' { 20 } else { 10 }).sum()
    }

    /// The name as a cut says to draw it.
    fn shown(name: &str, cut: Option<Cut>) -> String {
        runs(name, &[], cut)
            .into_iter()
            .map(|(text, _)| text)
            .collect()
    }

    /// The runs as a test spells them.
    fn spelled(name: &str, matched: &[u32], cut: Option<Cut>) -> Vec<(String, bool)> {
        runs(name, matched, cut)
    }

    #[test]
    fn a_name_that_fits_is_not_cut() {
        assert_eq!(cut("notes.txt", 90, width), None);
        assert_eq!(cut("notes.txt", 100, width), None, "exactly its width");
    }

    /// A name that does not fit is cut in its middle, the end whole, and
    /// it fills the room.
    #[test]
    fn a_name_that_does_not_fit_keeps_its_end() {
        // Forty-six characters; the room takes eleven: the start, the
        // ellipsis, and `.xlsx`.
        let name = "First_quarter_accounts_report_of_the_year.xlsx";
        assert_eq!(name.chars().count(), 46);
        let cut = cut(name, 120, width).expect("it does not fit");
        assert_eq!(shown(name, Some(cut)), "First….xlsx");
        assert_eq!(width(&shown(name, Some(cut))), 120, "and it fills the room");
    }

    /// Two extensions are one end: `archive.tar.gz` keeps `.tar.gz`.
    #[test]
    fn a_double_extension_is_kept_whole() {
        assert_eq!(end_of("archive.tar.gz"), 7);
        assert_eq!(end_of("index.d.ts"), 5);
        assert_eq!(
            end_of("app.spec.tsx"),
            4,
            "a word before the extension is not part of it"
        );
        // One extension is the end on its own: a word before it is not.
        assert_eq!(end_of("report.final.xlsx"), 5);
        // And a long one is a tail.
        assert_eq!(end_of("a.very_long_extension_name"), 0);
    }

    /// A name with no end to keep is cut at its end, the ordinary way.
    #[test]
    fn a_name_with_no_extension_is_cut_at_its_end() {
        for (name, shown_as) in [
            ("Makefile", "Mak…"),
            (".bashrc", ".ba…"),
            ("a.very_long_extension_name", "a.v…"),
        ] {
            assert_eq!(end_of(name), 0, "{name}");
            let cut = cut(name, 50, width).expect("it does not fit");
            assert_eq!(cut.end, 0, "{name}");
            assert_eq!(shown(name, Some(cut)), shown_as, "{name}");
        }
    }

    /// When the end does not fit, the name is cut at its end.
    #[test]
    fn an_end_that_does_not_fit_is_not_kept() {
        let name = "First_quarter_accounts_report_of_the_year.xlsx";
        // Room for the ellipsis and three characters: `.xlsx` is five.
        let cut = cut(name, 50, width).expect("it does not fit");
        assert_eq!(cut.end, 0);
        assert_eq!(shown(name, Some(cut)), "Fir…");
    }

    /// A room smaller than the ellipsis shows the ellipsis and nothing.
    #[test]
    fn a_room_with_nothing_in_it_shows_the_ellipsis() {
        let cut = cut("notes.txt", 5, width).expect("it does not fit");
        assert_eq!(shown("notes.txt", Some(cut)), "…");
    }

    /// The cut lands on a character and never inside one.
    #[test]
    fn the_cut_lands_on_a_character() {
        // The accent is two bytes: a cut counted in bytes could split it.
        // The room takes ten characters before the ellipsis, and the
        // sixth of them is the accent.
        let name = "Relatório_de_contas_do_primeiro_trimestre.xlsx";
        let cut = cut(name, 170, width).expect("it does not fit");
        assert_eq!(cut.head, 10);
        assert_eq!(shown(name, Some(cut)), "Relatório_….xlsx");
    }

    /// The marks stay on the characters that are still drawn, and the
    /// ellipsis carries none.
    #[test]
    fn the_marks_follow_the_characters_that_are_left() {
        // "accounts" (14..22) is in the middle that goes; "xlsx" (42..46)
        // is in the end that stays.
        let name = "First_quarter_accounts_report_of_the_year.xlsx";
        let matched: Vec<u32> = (14..22).chain(42..46).collect();
        let cut = cut(name, 120, width).expect("it does not fit");
        // A run is a colour and not a piece: the start, the ellipsis and
        // the unmatched dot are one run, drawn in the text's colour.
        assert_eq!(
            spelled(name, &matched, Some(cut)),
            [("First….".to_string(), false), ("xlsx".to_string(), true)]
        );
        // A name that fits keeps every mark where it was.
        assert_eq!(
            spelled("notes.txt", &[0, 1], None),
            [("no".to_string(), true), ("tes.txt".to_string(), false)]
        );
    }

    /// A matched character next to the cut is its own run: the ellipsis
    /// is not matched, and a matched run never merges into it.
    #[test]
    fn a_mark_next_to_the_cut_does_not_merge_with_the_ellipsis() {
        let name = "abcdefghijklmnop.xlsx";
        let matched: Vec<u32> = (0..7).chain(17..21).collect();
        let cut = cut(name, 120, width).expect("it does not fit");
        assert_eq!(
            spelled(name, &matched, Some(cut)),
            [
                ("abcde".to_string(), true),
                ("….".to_string(), false),
                ("xlsx".to_string(), true),
            ]
        );
    }

    /// The end alone, when the room has nothing for a start.
    #[test]
    fn the_end_alone_is_shown_when_the_start_has_no_room() {
        let name = "First_quarter_accounts_report_of_the_year.xlsx";
        // The ellipsis and the `.xlsx`, and not one character more.
        let cut = cut(name, 70, width).expect("it does not fit");
        assert_eq!(cut.head, 0);
        assert_eq!(shown(name, Some(cut)), "….xlsx");
    }

    /// The ellipsis is one character.
    #[test]
    fn the_ellipsis_is_one_character() {
        assert_eq!(ELLIPSIS.chars().count(), 1);
        assert_eq!(end_of("a.txt"), 4);
        assert_eq!(end_of("a"), 0);
    }

    /// Regression test: fitting-prefix binary search must not index out of bounds
    /// when every character boundary fits inside `room`.
    #[test]
    fn fit_head_does_not_panic_when_limit_fits_exactly() {
        let mut w = |s: &str| (s.chars().count() as i32) * 10;
        assert_eq!(longest_head("abcdef", 4, 1000, &mut w), Some(4));
        assert_eq!(longest_head("a", 0, 1000, &mut w), Some(0));
    }
}
