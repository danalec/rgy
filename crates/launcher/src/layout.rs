// SPDX-License-Identifier: Apache-2.0

//! The window's geometry.
//!
//! The numbers are the ones the launcher was drawn with: a compact window
//! a little over five hundred units wide, a single input field, and a
//! list that is only as tall as the results need.
//!
//! The window is **not** a fixed size. It grows with the number of
//! results, because a window with three results and a window with twenty
//! rows are different objects: the first is a search box, the second is a
//! browser. The height is therefore a function of the row count, and the
//! row count is the model's — the platform crate asks for the geometry it
//! is about to draw.

/// The DPI of a screen that is not scaled.
///
/// The geometry of the launcher is in the units of a 96-DPI screen, and
/// this is that screen's own DPI: the scale of another screen is its
/// DPI over this one.
pub const BASE_DPI: u32 = 96;

/// The scale of a screen, in per cent.
///
/// The geometry is in the model's units and the window is in device
/// pixels, and the two are the same number only on a 96-DPI screen. The
/// scale is the ratio between the two, and it is kept in per cent
/// because the ratio is not always a whole number — a 144-DPI screen is
/// one and a half, and a scale that dropped the half would make the
/// window two thirds of the size it was drawn for.
pub const SCALE_PERCENT: u32 = 100;

/// The width of the side bar, in the model's units.
///
/// The actions of the selected result are a column on the **right** of the
/// window, and the column is this wide: enough for the longest label and
/// its key, and not more. The window is six hundred units wide and the
/// results need the rest — the side bar is inside the window, not beside
/// it, because a window that grows when the actions open is a window that
/// moves under the user's hands.
pub const SIDE_BAR_WIDTH: u32 = 190;

/// The gap between the results and the side bar, in the model's units.
///
/// The two are separate things and the gap says so: a column that touches
/// the names reads as part of them.
pub const SIDE_BAR_GAP: u32 = 12;

/// The height of one entry of the side bar, in the model's units.
pub const SIDE_BAR_ENTRY_HEIGHT: u32 = 30;

/// The height of one extra line in the expanded multiline input box, in the model's units.
pub const INPUT_LINE_HEIGHT: u32 = 22;

/// Maximum visible lines the GUI/TUI input box expands to before scrolling.
pub const MAX_INPUT_LINES: u32 = 6;

/// Number of visual lines an input query occupies (`1..=MAX_INPUT_LINES`).
pub fn input_lines_of(text: &str) -> u32 {
    (text.split('\n').count() as u32).clamp(1, MAX_INPUT_LINES)
}

/// The shortest an entry of the side bar may be, in the model's units.
///
/// An entry holds a line of text and the margin under it, and an entry
/// shorter than that would cut the label in half.
pub const SIDE_BAR_MINIMUM_ENTRY_HEIGHT: u32 = 24;

/// The width of the `+` that opens the dialog that creates a tab, in the
/// model's units.
///
/// It is a mark and not a button: one glyph, the room a label's padding
/// gives it. The strip is a row of words, and a wide button at its end
/// would be a second thing in the row.
pub const NEW_TAB_WIDTH: u32 = 18;

/// The gap between the `+` and the first tab, when the `+` is on the left.
///
/// It is the strip's own gap between two tabs: the `+` is a mark in the row
/// of words, and a mark that touched the first word would read as part of
/// it.
pub const NEW_TAB_GAP: u32 = 6;

/// Which end of the strip of tabs the `+` sits at.
///
/// The right end is where it has always been, and it is the default: a
/// setting that moved a mark nobody asked about would move it under its
/// users. The left end puts it before the first tab, which is where a user
/// who reads the strip from its start expects to find the thing that makes
/// another tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlusSide {
    /// The right end of the strip, after the last tab.
    #[default]
    Right,
    /// The left end of the strip, before the first tab.
    Left,
}

impl PlusSide {
    /// The word the file and the panel use.
    pub fn name(self) -> &'static str {
        match self {
            PlusSide::Right => "right",
            PlusSide::Left => "left",
        }
    }

    /// The side a word names, if it names one.
    pub fn named(word: &str) -> Option<PlusSide> {
        Some(match word {
            "right" => PlusSide::Right,
            "left" => PlusSide::Left,
            _ => return None,
        })
    }

    /// The two, in the order the panel offers them.
    pub const ALL: &'static [PlusSide] = &[PlusSide::Right, PlusSide::Left];
}

/// How wide the band at each vertical edge of the window is, in the model's
/// units, where a drag with `Ctrl+Alt` down resizes the width.
///
/// It is narrower than the padding, so the band never reaches the strip's
/// tabs or the `+`: a press on an edge is a resize and never a drag of a
/// tab, and a press on a tab is never a resize.
pub const RESIZE_EDGE: u32 = 10;

/// Which vertical edge of the window a drag of the width is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeEdge {
    /// The window's left edge: dragging it right makes the window narrower
    /// **and moves it**, so the right edge stays where it was.
    Left,
    /// The window's right edge: the left edge stays where it was.
    Right,
}

impl ResizeEdge {
    /// The width the window asks for when this edge is dragged by `dx`
    /// model units from a window `start` wide.
    ///
    /// The answer is not clamped to the range the panel offers: the settings
    /// clamp the width, and a geometry that clamped it too would be two
    /// answers to one question. It is never negative, because a width is not.
    pub fn width_from(self, start: u32, dx: i32) -> u32 {
        let start = start as i64;
        let width = match self {
            ResizeEdge::Right => start + dx as i64,
            ResizeEdge::Left => start - dx as i64,
        };
        width.max(0) as u32
    }
}

/// The inset above and below the settings panel's rows, in the model's units.
///
/// The picture draws the first row this far under the panel's top and
/// leaves the same room under the last one. It is the geometry's number as
/// well as the picture's: a window measured without it is a window whose
/// last row the picture has no room to draw, and the row the arrows can
/// still reach is a row the user cannot see.
pub const PANEL_INSET: u32 = 6;

/// The selected row's band, in the model's units: inset from the list's
/// edges and rounded, the same shape on both faces. A full-bleed square
/// on one face and an inset pill on the other are two products.
pub const SELECTION_INSET: u32 = 4;
pub const SELECTION_RADIUS: u32 = 8;

/// The scrollbar's thumb: its height and its offset within the track, in
/// the caller's units. `None` when the whole answer fits on the screen —
/// a bar over a list that fits is a bar that says nothing.
///
/// The thumb is the visible share of the track (at least twelve units so
/// it can be seen), and its place is the scrolled share of the room the
/// thumb does not take. One rule, both faces.
pub fn scrollbar_thumb(total: u32, visible: u32, top: u32, track_h: u32) -> Option<(u32, u32)> {
    if total <= visible || track_h == 0 {
        return None;
    }
    let thumb_h = (((visible as u64 * track_h as u64) / total as u64) as u32)
        .max(12)
        .min(track_h);
    let room = track_h.saturating_sub(thumb_h);
    let max_top = (total - visible).max(1);
    let thumb_y = ((top as u64 * room as u64) / max_top as u64) as u32;
    Some((thumb_h, thumb_y.min(room)))
}

/// One model unit, in the device pixels of a screen at this scale.
///
/// The scale is in per cent (see [`SCALE_PERCENT`]). The answer is a
/// whole number of device pixels — a pixel is the smallest thing the
/// platform draws — and it is the nearest one, so that a scale which is
/// not a whole number does not shrink the window a little every time.
pub fn device_pixels(units: u32, scale: u32) -> u32 {
    (units.saturating_mul(scale) + SCALE_PERCENT / 2) / SCALE_PERCENT
}

/// A number of device pixels, in the model's units.
///
/// The model's units are the units of a 96-DPI screen, and the screen
/// is not always that one: the pixels of a 192-DPI screen are two of
/// the model's for each one of theirs.
pub fn model_pixels(pixels: u32, scale: u32) -> u32 {
    let denom = scale.max(1);
    (pixels.saturating_mul(SCALE_PERCENT) + denom / 2) / denom
}

/// The launcher's geometry.
///
/// The numbers are in the **model's units** — the units of a 96-DPI
/// screen — and not in the device pixels of the screen the window is
/// drawn on: the window multiplies them by the screen's own scale (see
/// [`Layout::scaled`]), and the model never learns the scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// The window's width, in the model's units.
    pub width: u32,
    /// The height of the input field, in the model's units.
    ///
    /// The field holds the query **and the line under it**: the query is
    /// drawn fourteen units down and the line under it ends six units
    /// above the field's bottom. A field that holds only the query hides
    /// the line under the first row's band, and the line is what says
    /// which question the rows answer.
    pub input_height: u32,
    /// The height of one result row, in the model's units.
    pub row_height: u32,
    /// The padding around the content, in the model's units.
    pub padding: u32,
    /// The corner radius, in the model's units.
    pub radius: u32,
    /// The border's width, in the model's units.
    pub border: u32,
    /// How many rows the list shows.
    pub rows: u32,
    /// How many lines the preview panel shows.
    ///
    /// Zero when there is no preview. The panel is a layer **over** the
    /// results, so it only makes the window taller when it is taller than
    /// the list it covers — a preview over twenty results is not a taller
    /// window.
    ///
    /// The count is of **lines**: the panel's title is one of them, and
    /// the lines of the file under it are the rest.
    pub preview: u32,
    /// Where the preview panel's title starts, in the model's units.
    pub preview_title_top: u32,
    /// The height of the preview panel's header — its title and the gap
    /// under it — in the model's units.
    pub preview_header_height: u32,
    /// The height of one line of the preview, in the model's units.
    ///
    /// The panel's lines are eighteen units apart and not a row tall: a
    /// row is a result with an icon and a folder under it, and a panel
    /// measured in rows is a hundred units taller than its own text.
    pub preview_line_height: u32,
    /// The width of the side bar, in the model's units.
    ///
    /// Zero when the actions are not shown. The side bar is the column of
    /// actions on the right of the window, and the results are what is
    /// left of the window's width once it is there.
    pub side_bar: u32,
    /// The gap between the results and the side bar, in the model's units.
    ///
    /// A field and not a constant: the gap is part of the picture, and a
    /// picture is drawn at the screen's scale.
    pub side_bar_gap: u32,
    /// The height of the strip of tabs, in the model's units.
    ///
    /// Zero when the strip is not drawn: one tab is not a choice, so a
    /// launcher with a single tab looks exactly as it always did. The strip
    /// sits **above** the field, and everything under it moves down by its
    /// height.
    pub tabs: u32,
    /// Which end of the strip the `+` sits at.
    ///
    /// The side is the user's (see [`PlusSide`]) and the picture's: the
    /// geometry answers where the `+` is, so the drawing and the hit-test
    /// cannot disagree about it.
    pub plus: PlusSide,
    /// The width of the `+`, in the model's units.
    ///
    /// A field and not the constant, because [`Layout::scaled`] has to
    /// carry it to the glass: a `+` measured in model units on a screen
    /// that is not 96 DPI would be a `+` the picture draws wider than the
    /// place a press opens the dialog.
    pub new_tab_width: u32,
    /// Gap between the `+` button and the first tab, in the current units.
    pub new_tab_gap: u32,
    /// How wide the band at each vertical edge is where `Ctrl+Alt` resizes
    /// the width, in the model's units.
    ///
    /// A field for the reason [`Layout::new_tab_width`] is: the band is
    /// drawn and hit at the screen's scale.
    pub resize_edge: u32,
    /// How many rows the settings panel draws, in the model's units.
    ///
    /// Zero when no panel is open. The panel is a layer **over** the
    /// results, like the preview, so it only makes the window taller
    /// when it is taller than the list it covers — and a command line
    /// has no results at all, which is why the panel has to bring its
    /// own room.
    pub panel: u32,
}

impl Default for Layout {
    fn default() -> Layout {
        Layout {
            width: 600,
            input_height: 59,
            row_height: 34,
            padding: 14,
            radius: 12,
            border: 1,
            rows: 0,
            preview: 0,
            preview_title_top: 5,
            preview_header_height: 34,
            preview_line_height: 18,
            side_bar: 0,
            side_bar_gap: SIDE_BAR_GAP,
            tabs: 0,
            plus: PlusSide::Right,
            new_tab_width: NEW_TAB_WIDTH,
            new_tab_gap: NEW_TAB_GAP,
            resize_edge: RESIZE_EDGE,
            panel: 0,
        }
    }
}

impl Layout {
    /// The geometry with a given number of rows.
    pub fn with_rows(rows: u32) -> Layout {
        Layout {
            rows,
            ..Layout::default()
        }
    }

    /// The geometry with a width of the user's choosing.
    ///
    /// The width is the one dimension the user has an opinion about: the
    /// height is the rows', and the rows are the screen's. A wider window
    /// shows a longer name, and that is the whole of what widening does.
    pub fn with_width(mut self, width: u32) -> Layout {
        self.width = width;
        self
    }

    /// Input box height for `lines` visible lines (1 keeps the default `59`).
    pub fn input_height_for_lines(lines: u32) -> u32 {
        59 + (lines.clamp(1, MAX_INPUT_LINES) - 1) * INPUT_LINE_HEIGHT
    }

    /// Update the input box height for `lines` visible lines.
    pub fn with_input_lines(mut self, lines: u32) -> Layout {
        self.input_height = Self::input_height_for_lines(lines);
        self
    }

    /// The geometry at a screen's scale.
    ///
    /// The scale is in per cent (see [`SCALE_PERCENT`]). The pixel
    /// fields are multiplied by it and the counts are not: a row is a
    /// row, and half a row is not a thing.
    pub fn scaled(self, scale: u32) -> Layout {
        Layout {
            width: device_pixels(self.width, scale),
            input_height: device_pixels(self.input_height, scale),
            row_height: device_pixels(self.row_height, scale),
            padding: device_pixels(self.padding, scale),
            radius: device_pixels(self.radius, scale),
            border: device_pixels(self.border, scale),
            rows: self.rows,
            preview: self.preview,
            preview_title_top: device_pixels(self.preview_title_top, scale),
            preview_header_height: device_pixels(self.preview_header_height, scale),
            preview_line_height: device_pixels(self.preview_line_height, scale),
            side_bar: device_pixels(self.side_bar, scale),
            side_bar_gap: device_pixels(self.side_bar_gap, scale),
            tabs: device_pixels(self.tabs, scale),
            plus: self.plus,
            new_tab_width: device_pixels(self.new_tab_width, scale),
            new_tab_gap: device_pixels(self.new_tab_gap, scale),
            resize_edge: device_pixels(self.resize_edge, scale),
            panel: self.panel,
        }
    }

    /// The window's height, in the model's units.
    ///
    /// The padding counts once at the top and once at the bottom, and the
    /// border is inside them: a window's border is not extra space.
    ///
    /// The list is as tall as the taller of the two things that occupy it:
    /// the results and the preview panel — and the two are measured in
    /// their own units, because a row of results is a row tall and a
    /// line of the preview is eighteen units tall. A preview over a
    /// short list makes the window taller; a preview over a long one
    /// does not.
    pub fn height(&self) -> u32 {
        self.padding * 2 + self.tabs + self.input_height + self.list_height() + self.border * 2
    }

    /// The height the list has, in the model's units.
    ///
    /// The list is as tall as the taller of the results, the preview
    /// panel and the settings panel, and the column of actions lives in
    /// it: the column takes the room the results give up and the window
    /// does not grow.
    pub fn list_height(&self) -> u32 {
        (self.rows * self.row_height)
            .max(self.preview_height())
            .max(self.panel_height())
    }

    /// Number of CAS sheet rows that fit inside the pane body, in model units.
    ///
    /// Mirrors the Windows and X11 CAS renderers so keyboard scrolling and
    /// mouse-wheel clamping agree with the painted window (including the
    /// optional footer and plot area).
    pub fn calc_visible_rows(&self, has_footer: bool, has_plot: bool) -> usize {
        let footer_h = if has_footer {
            self.preview_line_height + 6
        } else {
            6
        };
        let total_body_h = self
            .list_height()
            .saturating_sub(self.preview_header_height.saturating_add(footer_h))
            .max(20);
        let plot_h = if has_plot && total_body_h >= 120 {
            (total_body_h * 45 / 100).clamp(64, 150)
        } else {
            0
        };
        let body_h = total_body_h.saturating_sub(plot_h).max(20);
        (body_h / self.preview_line_height.max(1)).max(1) as usize
    }

    /// The height the settings panel needs, in the model's units.
    ///
    /// The panel is a list of rows with an inset above and below them,
    /// and it is measured the way the picture draws it: one row per
    /// setting, the first one an inset under the panel's top, and the
    /// last one an inset above the panel's bottom. Zero when no panel is
    /// open, so a window with no panel is the results' size.
    pub fn panel_height(&self) -> u32 {
        if self.panel == 0 {
            return 0;
        }
        self.panel * self.row_height + PANEL_INSET * 2
    }

    /// How tall one entry of the column of actions is, in the model's
    /// units, when the column has room; `None` when it does not.
    ///
    /// The entries are as tall as they can be and no taller: the room they
    /// have is what the results gave up, and a short window shrinks them.
    /// The rule is here and not in the pictures because two things ask it
    /// — the picture that draws the column, and the model that says which
    /// entry a click landed on — and two answers to the same question
    /// would be a click that runs the action above the one it was on.
    pub fn entry_height(&self, entries: u32) -> Option<u32> {
        self.column_fits(entries).then(|| {
            (self.list_height() / entries)
                .clamp(SIDE_BAR_MINIMUM_ENTRY_HEIGHT, SIDE_BAR_ENTRY_HEIGHT)
        })
    }

    /// Whether the column of actions has room in this window.
    ///
    /// The column lives in the room the results give up, and its entries
    /// are as tall as they can be and no taller. A window with one result
    /// is shorter than a column of four entries, and a column that does
    /// not fit is not drawn half of itself.
    ///
    /// The rule is here and not in the two places that need it: the model
    /// and the picture have to agree about the column, and two answers to
    /// the same question are two answers.
    pub fn column_fits(&self, entries: u32) -> bool {
        if entries == 0 {
            return false;
        }
        self.list_height() >= entries * SIDE_BAR_MINIMUM_ENTRY_HEIGHT
    }

    /// The height the preview panel needs, in the model's units.
    ///
    /// The panel is a header and a stack of lines: the count of lines is
    /// a count of lines and not a count of rows, and a panel measured in
    /// rows is a hundred units taller than the text it shows.
    pub fn preview_height(&self) -> u32 {
        if self.preview == 0 {
            return 0;
        }
        // The title is one of the lines the count names.
        self.preview_header_height + (self.preview - 1) * self.preview_line_height
    }

    /// The top of the strip of tabs.
    ///
    /// The strip is the first thing in the window when it is drawn, so its
    /// top is the content's own top.
    pub fn tabs_top(&self) -> u32 {
        self.border + self.padding
    }

    /// The left edge of the `+` that opens the dialog that creates a tab.
    ///
    /// It sits at one **end** of the strip — the right one by default, the
    /// left one when the user says so — so its place does not depend on the
    /// labels: a `+` that moved with the tabs would be a `+` the user has to
    /// look for. Zero when there is no strip — one tab is not a choice, and
    /// the `+` is drawn only where the strip is.
    pub fn new_tab_left(&self) -> u32 {
        if self.tabs == 0 {
            return 0;
        }
        match self.plus {
            PlusSide::Right => {
                self.content_left() + self.content_width().saturating_sub(self.new_tab_width)
            }
            PlusSide::Left => self.content_left(),
        }
    }

    /// The right edge of the `+`, in the model's units.
    ///
    /// The box is [`Layout::new_tab_width`] wide whichever end it sits at:
    /// a box measured from the `+` to the content's far edge would be the
    /// whole strip when the `+` is on the left, and every press on a tab
    /// would open the dialog.
    pub fn new_tab_right(&self) -> u32 {
        if self.tabs == 0 {
            return 0;
        }
        self.new_tab_left() + self.new_tab_width
    }

    /// The vertical edge a point is on, when it is on one.
    ///
    /// The band is at the window's own edges and is [`Layout::resize_edge`]
    /// wide — narrower than the padding, so it never reaches the strip's
    /// tabs or the `+`. A press on an edge with `Ctrl+Alt` down is a resize
    /// of the width and never a drag of a tab.
    ///
    /// `None` when the point is inside the window, and everywhere when the
    /// window has no width yet. A point left of the window is the left edge
    /// and a point past it is the right one: the pointer is captured for the
    /// length of a drag, and a drag that leaves the window still answers.
    pub fn resize_edge_at(&self, x: i32) -> Option<ResizeEdge> {
        if self.width == 0 || self.resize_edge == 0 {
            return None;
        }
        let band = self.resize_edge as i32;
        let width = self.width as i32;
        if x < band {
            Some(ResizeEdge::Left)
        } else if x >= width - band {
            Some(ResizeEdge::Right)
        } else {
            None
        }
    }

    /// Where the first tab of the strip starts.
    ///
    /// The tabs start at the content's own left edge when the `+` is on the
    /// right — where it has always been — and after the `+` when it is on
    /// the left: a strip whose first word was drawn under the `+` would be a
    /// word the user cannot read and cannot pick.
    pub fn tabs_left(&self) -> u32 {
        match self.plus {
            PlusSide::Right => self.content_left(),
            PlusSide::Left => self.content_left() + self.new_tab_width + self.new_tab_gap,
        }
    }

    /// The top of the input field.
    pub fn input_top(&self) -> u32 {
        self.border + self.padding + self.tabs
    }

    /// The top of the result list.
    pub fn list_top(&self) -> u32 {
        self.input_top() + self.input_height
    }

    /// The top of one row, counted from the window's top.
    pub fn row_top(&self, index: u32) -> u32 {
        self.list_top() + index * self.row_height
    }

    /// The left edge of the content.
    pub fn content_left(&self) -> u32 {
        self.border + self.padding
    }

    /// The width the content has.
    pub fn content_width(&self) -> u32 {
        self.width.saturating_sub((self.border + self.padding) * 2)
    }

    /// The geometry with a side bar of this width.
    ///
    /// The width is the caller's: the model says whether the actions are
    /// shown, and the geometry says how much room they take.
    pub fn with_side_bar(mut self, width: u32) -> Layout {
        self.side_bar = width;
        self
    }

    /// The width of the side bar, in the model's units.
    ///
    /// Zero when the actions are not shown, and then the results have the
    /// whole of the content's width.
    pub fn side_bar_width(&self) -> u32 {
        self.side_bar
    }

    /// The width the results have, in the model's units.
    ///
    /// The list is the content's width less the side bar and the gap
    /// between them: the side bar is inside the window, so the results
    /// give up the room and the window does not grow.
    pub fn list_width(&self) -> u32 {
        if self.side_bar == 0 {
            // No column, no gap: the gap is between the names and the
            // column, and there is no column.
            return self.content_width();
        }
        self.content_width()
            .saturating_sub(self.side_bar)
            .saturating_sub(self.side_bar_gap)
    }

    /// The left edge of the side bar, in the model's units.
    ///
    /// The side bar ends at the window's own margin, so the column is
    /// flush with the right of the content and the gap is on its left.
    pub fn side_bar_left(&self) -> u32 {
        self.width
            .saturating_sub(self.border + self.padding + self.side_bar)
    }

    /// The right edge of the side bar, in the model's units.
    pub fn side_bar_right(&self) -> u32 {
        self.width.saturating_sub(self.border + self.padding)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The thumb is the visible share of the track, its place the scrolled
    /// share of the room left; a list that fits has no bar.
    #[test]
    fn the_scrollbar_thumb_is_the_visible_share() {
        assert_eq!(scrollbar_thumb(10, 10, 0, 100), None);
        assert_eq!(scrollbar_thumb(5, 10, 0, 100), None);
        let (h, y) = scrollbar_thumb(20, 10, 0, 100).expect("a bar");
        assert_eq!(h, 50);
        assert_eq!(y, 0);
        let (h, y) = scrollbar_thumb(20, 10, 10, 100).expect("a bar");
        assert_eq!(h, 50);
        assert_eq!(y, 50, "scrolled to the end: the thumb at the end");
        let (h, y) = scrollbar_thumb(1000, 10, 500, 100).expect("a bar");
        assert!(h >= 12, "the thumb is seen: {h}");
        assert!(y <= 100 - h, "the thumb stays in the track: {y}");
        assert_eq!(scrollbar_thumb(20, 10, 0, 0), None);
    }

    #[test]
    fn a_window_with_no_results_is_the_input_field_alone() {
        let l = Layout::with_rows(0);
        assert_eq!(l.height(), l.input_height + l.padding * 2 + l.border * 2);
    }

    /// The strip is above the field, and everything under it moves down by
    /// its height: the field, the list and the window.
    #[test]
    fn the_strip_is_above_the_field_and_everything_moves_down() {
        let mut l = Layout::with_rows(3);
        let without = l.height();
        let field = l.input_top();
        let list = l.list_top();
        l.tabs = 26;
        assert_eq!(l.height(), without + 26);
        assert_eq!(l.tabs_top(), l.border + l.padding);
        assert_eq!(l.input_top(), field + 26);
        assert_eq!(l.list_top(), list + 26);
        assert_eq!(l.row_top(0), l.list_top());
    }

    /// A window with no strip is the window there has always been.
    #[test]
    fn a_window_with_no_strip_does_not_move() {
        let l = Layout::with_rows(4);
        assert_eq!(l.tabs, 0);
        assert_eq!(l.input_top(), l.border + l.padding);
        assert_eq!(
            l.new_tab_left(),
            0,
            "no strip, no +: one tab is not a choice"
        );
    }

    /// The `+` is at the right end of the strip, whatever the labels are.
    #[test]
    fn the_plus_sits_at_the_right_end_of_the_strip() {
        let mut l = Layout::with_rows(0);
        l.tabs = 26;
        assert_eq!(
            l.new_tab_left() + NEW_TAB_WIDTH,
            l.content_left() + l.content_width(),
            "the + ends where the content ends"
        );
        assert!(l.new_tab_left() > l.content_left(), "and it is inside it");
    }

    /// The `+` moves to the left end when the user says so, and the tabs
    /// start after it: a first word drawn under the `+` would be a word
    /// nobody can read and nobody can pick.
    #[test]
    fn the_plus_sits_at_the_left_end_when_the_user_says_so() {
        let mut l = Layout::with_rows(0);
        l.tabs = 26;
        l.plus = PlusSide::Left;
        assert_eq!(
            l.new_tab_left(),
            l.content_left(),
            "the + starts where the content starts"
        );
        assert_eq!(
            l.new_tab_right() - l.new_tab_left(),
            NEW_TAB_WIDTH,
            "and it is as wide as the + is, not as wide as the strip"
        );
        assert!(
            l.tabs_left() >= l.new_tab_right() + NEW_TAB_GAP,
            "the first tab starts after the +, with the strip's own gap: {} against {}",
            l.tabs_left(),
            l.new_tab_right()
        );
    }

    /// The side is the only thing that moves: a window with the `+` on the
    /// left is the same window, the same height and the same strip.
    #[test]
    fn the_side_of_the_plus_moves_nothing_else() {
        let mut right = Layout::with_rows(3);
        right.tabs = 26;
        let mut left = right;
        left.plus = PlusSide::Left;
        assert_eq!(left.height(), right.height(), "the window is as tall");
        assert_eq!(
            left.tabs_top(),
            right.tabs_top(),
            "the strip is in the same place"
        );
        assert_eq!(left.input_top(), right.input_top(), "and so is the field");
        assert_ne!(
            left.new_tab_left(),
            right.new_tab_left(),
            "only the + moved"
        );
    }

    /// The box is as wide at a scaled screen as the picture is drawn: the
    /// glyph is drawn at the screen's scale, and a box measured in model
    /// units would be a box narrower than the `+` the user sees.
    #[test]
    fn the_plus_box_is_as_wide_at_a_scaled_screen_as_the_picture_is() {
        let mut l = Layout::with_rows(0);
        l.tabs = 26;
        for scale in [100u32, 150, 200] {
            let scaled = l.scaled(scale);
            assert_eq!(
                scaled.new_tab_right() - scaled.new_tab_left(),
                device_pixels(NEW_TAB_WIDTH, scale),
                "at {scale}% the box is the + at {scale}%"
            );
            assert_eq!(
                scaled.tabs_left(),
                match scaled.plus {
                    PlusSide::Right => scaled.content_left(),
                    PlusSide::Left =>
                        scaled.content_left()
                            + device_pixels(NEW_TAB_WIDTH, scale)
                            + device_pixels(NEW_TAB_GAP, scale),
                },
                "and the tabs start where the side says, at {scale}%"
            );
        }
    }

    /// A window with no strip has no `+` on either side.
    #[test]
    fn a_window_with_no_strip_has_no_plus_on_either_side() {
        for side in PlusSide::ALL {
            let mut l = Layout::with_rows(2);
            l.plus = *side;
            assert_eq!(l.new_tab_left(), 0, "no strip, no + ({})", side.name());
            assert_eq!(l.new_tab_right(), 0, "and no box to press");
        }
    }

    /// The words are the file's, and a word nobody knows names nothing.
    #[test]
    fn the_side_of_the_plus_is_named_by_the_file() {
        assert_eq!(
            PlusSide::default(),
            PlusSide::Right,
            "the right end is the default"
        );
        assert_eq!(PlusSide::named("left"), Some(PlusSide::Left));
        assert_eq!(PlusSide::named("right"), Some(PlusSide::Right));
        assert_eq!(PlusSide::named("middle"), None);
        for side in PlusSide::ALL {
            assert_eq!(PlusSide::named(side.name()), Some(*side));
        }
    }

    /// The band is at the window's own edges, and nowhere else: a point
    /// inside the window is on no edge, and a point that left the window
    /// during a drag is still on the edge it left from.
    #[test]
    fn the_resize_band_is_at_the_edges_and_nowhere_else() {
        let l = Layout::with_rows(3);
        let band = l.resize_edge as i32;
        assert_eq!(
            l.resize_edge_at(0),
            Some(ResizeEdge::Left),
            "the first pixel"
        );
        assert_eq!(
            l.resize_edge_at(band - 1),
            Some(ResizeEdge::Left),
            "the last pixel of the band"
        );
        assert_eq!(l.resize_edge_at(band), None, "the first pixel inside");
        let width = l.width as i32;
        assert_eq!(
            l.resize_edge_at(width - band),
            Some(ResizeEdge::Right),
            "the first pixel of the right band"
        );
        assert_eq!(
            l.resize_edge_at(width - 1),
            Some(ResizeEdge::Right),
            "the last pixel of the window"
        );
        assert_eq!(
            l.resize_edge_at(-5),
            Some(ResizeEdge::Left),
            "left of the window"
        );
        assert_eq!(
            l.resize_edge_at(width + 40),
            Some(ResizeEdge::Right),
            "past the window: the drag is still the right edge's"
        );
    }

    /// The band never reaches the strip: a press on an edge is a resize and
    /// never a drag of a tab, and a press on a tab is never a resize.
    #[test]
    fn the_resize_band_never_reaches_the_tabs() {
        let mut l = Layout::with_rows(0);
        l.tabs = 26;
        assert!(
            l.resize_edge < l.content_left(),
            "the band is narrower than the padding: {} against {}",
            l.resize_edge,
            l.content_left()
        );
        assert_eq!(
            l.resize_edge_at(l.tabs_left() as i32),
            None,
            "where the first tab starts is not an edge"
        );
    }

    /// The band is at the screen's scale, like everything else the picture
    /// draws and the mouse hits.
    #[test]
    fn the_resize_band_is_scaled_with_the_window() {
        let l = Layout::with_rows(0);
        for scale in [100u32, 150, 200] {
            let scaled = l.scaled(scale);
            assert_eq!(
                scaled.resize_edge,
                device_pixels(RESIZE_EDGE, scale),
                "at {scale}%"
            );
            assert_eq!(
                scaled.resize_edge_at(scaled.resize_edge as i32 - 1),
                Some(ResizeEdge::Left),
                "and the band is where it says, at {scale}%"
            );
        }
    }

    /// A window that has no width yet has no edges.
    #[test]
    fn a_window_with_no_width_has_no_edges() {
        let mut l = Layout::with_rows(0);
        l.width = 0;
        assert_eq!(l.resize_edge_at(0), None);
        assert_eq!(l.resize_edge_at(600), None);
    }

    /// Dragging the right edge right makes the window wider; dragging the
    /// left edge right makes it narrower, because the left edge follows the
    /// pointer and the right one stays. A width is never negative.
    #[test]
    fn an_edge_dragged_by_dx_asks_for_the_width_it_makes() {
        assert_eq!(ResizeEdge::Right.width_from(600, 40), 640, "the right edge");
        assert_eq!(ResizeEdge::Right.width_from(600, -40), 560);
        assert_eq!(ResizeEdge::Left.width_from(600, 40), 560, "the left edge");
        assert_eq!(ResizeEdge::Left.width_from(600, -40), 640);
        assert_eq!(
            ResizeEdge::Right.width_from(600, -5000),
            0,
            "never negative"
        );
        assert_eq!(ResizeEdge::Left.width_from(600, 5000), 0, "never negative");
    }

    #[test]
    fn the_window_grows_with_the_results() {
        let empty = Layout::with_rows(0);
        let ten = Layout::with_rows(10);
        assert_eq!(
            ten.height() - empty.height(),
            10 * empty.row_height,
            "ten rows are ten rows tall"
        );
    }

    #[test]
    fn the_list_starts_under_the_field() {
        let l = Layout::with_rows(3);
        assert_eq!(l.list_top(), l.input_top() + l.input_height);
        assert_eq!(l.row_top(0), l.list_top());
        assert_eq!(l.row_top(2), l.list_top() + 2 * l.row_height);
    }

    #[test]
    fn the_content_fits_inside_the_window() {
        let l = Layout::with_rows(5);
        assert!(l.content_width() > 0);
        assert!(l.content_width() < l.width);
    }

    #[test]
    fn a_preview_over_a_long_list_does_not_make_the_window_taller() {
        let mut l = Layout::with_rows(10);
        let before = l.height();
        l.preview = 4;
        assert_eq!(l.height(), before, "the panel is over the results");
    }

    #[test]
    fn a_preview_over_a_short_list_makes_the_window_taller() {
        let mut l = Layout::with_rows(1);
        let before = l.height();
        l.preview = 5;
        assert_eq!(l.height() - before, l.preview_height() - l.row_height);
    }

    /// The preview is measured in lines and not in rows.
    ///
    /// A panel of a title and thirteen lines is a header and thirteen
    /// lines of eighteen units each, and a window that asked for
    /// thirteen rows of thirty-four units was two hundred units taller
    /// than the text it was showing.
    #[test]
    fn a_preview_of_lines_is_not_a_preview_of_rows() {
        let mut l = Layout::with_rows(1);
        // A title and thirteen lines under it.
        l.preview = 14;
        let panel = 34 + 13 * 18;
        assert_eq!(
            l.height(),
            l.padding * 2 + l.input_height + panel + l.border * 2,
            "the panel is as tall as the text it shows"
        );
    }

    /// The panel's own height: a header and the lines under it.
    #[test]
    fn the_panel_is_a_header_and_its_lines() {
        let mut l = Layout::with_rows(3);
        assert_eq!(l.preview_height(), 0, "no panel, no height");
        l.preview = 1;
        assert_eq!(l.preview_height(), 34, "a panel with only a title");
        l.preview = 3;
        assert_eq!(l.preview_height(), 34 + 2 * 18);
    }

    /// The geometry at the scale of the screen it is drawn on.
    ///
    /// The window is in device pixels and the model is in the units of a
    /// 96-DPI screen, so the geometry is multiplied by the screen's own
    /// scale: a screen twice as big gets a window twice as big, and the
    /// rows are still rows.
    #[test]
    fn the_geometry_is_the_model_s_geometry_at_the_screen_s_scale() {
        let model = Layout::with_rows(4);
        let twice = model.scaled(SCALE_PERCENT * 2);
        assert_eq!(twice.width, model.width * 2);
        assert_eq!(twice.input_height, model.input_height * 2);
        assert_eq!(twice.row_height, model.row_height * 2);
        assert_eq!(twice.padding, model.padding * 2);
        assert_eq!(twice.radius, model.radius * 2);
        assert_eq!(twice.border, model.border * 2);
        assert_eq!(twice.rows, model.rows, "a row is a row");
        assert_eq!(twice.preview, model.preview, "and so is a count of lines");
        assert_eq!(twice.preview_title_top, model.preview_title_top * 2);
        assert_eq!(twice.preview_header_height, model.preview_header_height * 2);
        assert_eq!(twice.preview_line_height, model.preview_line_height * 2);
    }

    /// A screen that is not scaled is the screen the geometry was drawn
    /// for, and nothing changes there.
    #[test]
    fn an_unscaled_screen_changes_nothing() {
        let model = Layout::with_rows(4);
        assert_eq!(model.scaled(SCALE_PERCENT), model);
    }

    /// The scale of a screen is not always a whole number.
    ///
    /// A 144-DPI screen is one and a half, and a scale that dropped the
    /// half would make the window two thirds of the size it was drawn
    /// for — and the text one and a half times the size, which does not
    /// fit in it.
    #[test]
    fn a_screen_that_is_not_whole_is_scaled_all_the_same() {
        let model = Layout::with_rows(4);
        let one_and_a_half = model.scaled(SCALE_PERCENT + SCALE_PERCENT / 2);
        assert_eq!(one_and_a_half.width, model.width * 3 / 2);
        assert_eq!(one_and_a_half.row_height, model.row_height * 3 / 2);
        assert!(one_and_a_half.row_height > model.row_height);
    }

    /// The pixels of a screen are the model's units at its own scale.
    #[test]
    fn the_pixels_of_a_screen_are_the_model_s_units_at_its_scale() {
        assert_eq!(device_pixels(600, SCALE_PERCENT), 600);
        assert_eq!(device_pixels(600, SCALE_PERCENT * 2), 1200);
        assert_eq!(model_pixels(1200, SCALE_PERCENT * 2), 600);
        assert_eq!(model_pixels(600, SCALE_PERCENT * 2), 300);
    }

    /// Without the actions there is no side bar, and the results have the
    /// whole of the content.
    #[test]
    fn a_window_without_the_actions_has_no_side_bar() {
        let l = Layout::with_rows(4);
        assert_eq!(l.side_bar_width(), 0);
        assert_eq!(l.list_width(), l.content_width());
    }

    /// The side bar is inside the window: the results give up the room and
    /// the window does not grow.
    #[test]
    fn the_side_bar_is_inside_the_window() {
        let l = Layout::with_rows(4).with_side_bar(SIDE_BAR_WIDTH);
        assert_eq!(l.width, 600, "the window did not grow");
        assert_eq!(l.side_bar_width(), SIDE_BAR_WIDTH);
        assert_eq!(
            l.list_width(),
            l.content_width() - SIDE_BAR_WIDTH - SIDE_BAR_GAP,
            "the results gave up the room of the column"
        );
    }

    /// The column ends at the window's own margin, and the gap is on its
    /// left: a column that touches the names reads as part of them.
    #[test]
    fn the_column_is_flush_with_the_right_margin() {
        let l = Layout::with_rows(4).with_side_bar(SIDE_BAR_WIDTH);
        assert_eq!(l.side_bar_right(), l.width - l.border - l.padding);
        assert_eq!(
            l.side_bar_left() + SIDE_BAR_WIDTH,
            l.side_bar_right(),
            "the column is as wide as it says"
        );
        assert_eq!(
            l.side_bar_left(),
            l.content_left() + l.list_width() + l.side_bar_gap,
            "the gap is between the names and the column"
        );
    }

    /// A side bar wider than the window leaves the results nothing, and
    /// nothing is not a negative width.
    #[test]
    fn a_side_bar_wider_than_the_window_leaves_nothing() {
        let l = Layout::with_rows(4).with_side_bar(10_000);
        assert_eq!(l.list_width(), 0, "the names have nowhere to be");
        assert!(
            l.side_bar_left() <= l.side_bar_right(),
            "the column does not start after it ends"
        );
    }

    /// The column needs room for its shortest entries, and it takes it
    /// from the list.
    #[test]
    fn the_column_needs_room_for_its_shortest_entries() {
        let one = Layout::with_rows(1);
        assert!(
            !one.column_fits(4),
            "one result is not room for four entries"
        );
        let three = Layout::with_rows(3);
        assert!(three.column_fits(4), "three results are");
        assert!(three.column_fits(3), "and three entries are easier");
    }

    /// The entry's height is the list's room shared out, and never
    /// shorter than the shortest or taller than the tallest.
    #[test]
    fn an_entry_is_as_tall_as_the_room_allows_and_no_taller() {
        let short = Layout::with_rows(3);
        assert_eq!(
            short.entry_height(4),
            Some(3 * 34 / 4),
            "three rows shared by four"
        );
        assert_eq!(
            short.entry_height(3),
            Some(SIDE_BAR_ENTRY_HEIGHT),
            "and capped"
        );
        assert_eq!(short.entry_height(0), None);
        assert_eq!(
            Layout::with_rows(1).entry_height(4),
            None,
            "one row is no room"
        );
    }

    /// A column with no entries is not drawn at all.
    #[test]
    fn a_column_with_no_entries_is_not_drawn() {
        assert!(!Layout::with_rows(10).column_fits(0));
    }

    /// The column is scaled like the window.
    #[test]
    fn the_column_is_scaled_like_the_window() {
        let model = Layout::with_rows(4).with_side_bar(SIDE_BAR_WIDTH);
        let twice = model.scaled(SCALE_PERCENT * 2);
        assert_eq!(twice.side_bar, SIDE_BAR_WIDTH * 2);
        assert_eq!(twice.list_width(), model.list_width() * 2);
    }

    #[test]
    fn input_lines_expand_height_and_clamp_at_max() {
        assert_eq!(input_lines_of("alpha"), 1);
        assert_eq!(input_lines_of("alpha\nbeta"), 2);
        assert_eq!(input_lines_of("1\n2\n3\n4\n5\n6\n7\n8"), MAX_INPUT_LINES);

        let one = Layout::default();
        assert_eq!(one.with_input_lines(1).input_height, 59);
        assert_eq!(one.with_input_lines(2).input_height, 59 + INPUT_LINE_HEIGHT);
        assert_eq!(
            one.with_input_lines(MAX_INPUT_LINES + 4).input_height,
            59 + (MAX_INPUT_LINES - 1) * INPUT_LINE_HEIGHT
        );
    }

    #[test]
    fn calc_visible_rows_shrinks_for_footer_and_plot() {
        let layout = Layout::with_rows(8);
        let plain = layout.calc_visible_rows(false, false);
        let with_footer = layout.calc_visible_rows(true, false);
        let with_plot = layout.calc_visible_rows(false, true);
        let with_both = layout.calc_visible_rows(true, true);
        assert!(plain >= 1);
        assert!(with_footer < plain);
        assert!(with_plot < plain);
        assert!(with_both <= with_plot);
        assert!(with_both >= 1);
    }
}
