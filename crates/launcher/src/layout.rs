// SPDX-License-Identifier: AGPL-3.0-only

//! The window's geometry.

/// The DPI of a screen that is not scaled.
pub const BASE_DPI: u32 = 96;

/// The scale of a screen, in per cent.
pub const SCALE_PERCENT: u32 = 100;

/// The width of the side bar, in the model's units.
pub const SIDE_BAR_WIDTH: u32 = 190;

/// The gap between the results and the side bar, in the model's units.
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
pub const SIDE_BAR_MINIMUM_ENTRY_HEIGHT: u32 = 24;

/// The width of the `+` that opens the dialog that creates a tab, in the model's units.
pub const NEW_TAB_WIDTH: u32 = 18;

/// The gap between the `+` and the first tab, when the `+` is on the left.
pub const NEW_TAB_GAP: u32 = 6;

/// Which end of the strip of tabs the `+` sits at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlusSide {
    #[default]
    Right,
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

/// How wide the band at each vertical edge of the window is, in the model's units, where a drag with `Ctrl+Alt` down resizes the width.
pub const RESIZE_EDGE: u32 = 10;

/// Which vertical edge of the window a drag of the width is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeEdge {
    /// The window's left edge: dragging it right makes the window narrower **and moves it**, so the right edge stays where it was.
    Left,
    Right,
}

impl ResizeEdge {
    /// The width the window asks for when this edge is dragged by `dx` model units from a window `start` wide.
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
pub const PANEL_INSET: u32 = 6;

/// The selected row's band, in the model's units: inset from the list's edges and rounded, the same shape on both faces.
pub const SELECTION_INSET: u32 = 4;
pub const SELECTION_RADIUS: u32 = 8;

/// The scrollbar's thumb: its height and its offset within the track, in the caller's units.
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
pub fn device_pixels(units: u32, scale: u32) -> u32 {
    (units.saturating_mul(scale) + SCALE_PERCENT / 2) / SCALE_PERCENT
}

/// A number of device pixels, in the model's units.
pub fn model_pixels(pixels: u32, scale: u32) -> u32 {
    let denom = scale.max(1);
    (pixels.saturating_mul(SCALE_PERCENT) + denom / 2) / denom
}

/// The launcher's geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub width: u32,
    /// The height of the input field, in the model's units.
    pub input_height: u32,
    pub row_height: u32,
    pub padding: u32,
    pub radius: u32,
    pub border: u32,
    pub rows: u32,
    /// How many lines the preview panel shows.
    pub preview: u32,
    pub preview_title_top: u32,
    /// The height of the preview panel's header — its title and the gap under it — in the model's units.
    pub preview_header_height: u32,
    /// The height of one line of the preview, in the model's units.
    pub preview_line_height: u32,
    /// The width of the side bar, in the model's units.
    pub side_bar: u32,
    /// The gap between the results and the side bar, in the model's units.
    pub side_bar_gap: u32,
    /// The height of the strip of tabs, in the model's units.
    pub tabs: u32,
    /// Which end of the strip the `+` sits at.
    pub plus: PlusSide,
    /// The width of the `+`, in the model's units.
    pub new_tab_width: u32,
    pub new_tab_gap: u32,
    /// How wide the band at each vertical edge is where `Ctrl+Alt` resizes the width, in the model's units.
    pub resize_edge: u32,
    /// How many rows the settings panel draws, in the model's units.
    pub panel: u32,
    /// Signed pixel delta applied to the CAS pane height when the bottom plot bar is dragged or expanded.
    pub plot_extra: i32,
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
            plot_extra: 0,
        }
    }
}

/// Minimum, default-max, expanded, and absolute-max CAS plot heights in logical units.
pub const PLOT_MIN_HEIGHT: u32 = 64;
pub const PLOT_DEFAULT_MAX_HEIGHT: u32 = 150;
pub const PLOT_EXPANDED_HEIGHT: u32 = 320;
pub const PLOT_MAX_HEIGHT: u32 = 480;
/// Logical height of the bottom resize grip strip beneath the CAS plot.
pub const PLOT_GRIP_HEIGHT: u32 = 10;
const PLOT_MIN_BODY_HEIGHT: u32 = 54;

/// The plot's canvas as the picture last painted it: its size in device pixels and the scale, in per cent, it was drawn at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlotCanvasSize {
    pub width: u32,
    pub height: u32,
    pub scale: u32,
}

impl PlotCanvasSize {
    /// The line-weight factor the picture draws the plot with at this scale.
    pub fn stroke_scale(&self) -> f32 {
        (self.scale as f32 / 100.0).clamp(1.0, 2.5)
    }
}

/// Signed height delta (logical units) relative to the default plot height inside `base_body_h`.
///
/// Adding this delta directly to [`Layout::plot_extra`] keeps the CAS sheet body height above
/// the plot completely stationary while the bottom resize bar moves 1:1 with the pointer.
pub fn calc_plot_delta_height(
    base_body_h: u32,
    has_plot: bool,
    expanded: bool,
    custom_h: u16,
) -> i32 {
    if !has_plot || base_body_h < 120 {
        return 0;
    }
    let baseline = calc_plot_height(base_body_h, true, false, 0) as i32;
    let target = if custom_h > 0 {
        u32::from(custom_h).clamp(PLOT_MIN_HEIGHT, PLOT_MAX_HEIGHT) as i32
    } else if expanded {
        PLOT_EXPANDED_HEIGHT as i32
    } else {
        baseline
    };
    target - baseline
}

/// Extra pane height requested by an expanded or dragged CAS plot.
pub fn calc_plot_extra_height(has_plot: bool, expanded: bool, custom_h: u16) -> u32 {
    if !has_plot {
        return 0;
    }
    if custom_h > 0 {
        let target = u32::from(custom_h).clamp(PLOT_MIN_HEIGHT, PLOT_MAX_HEIGHT);
        target.saturating_sub(130)
    } else if expanded {
        PLOT_EXPANDED_HEIGHT.saturating_sub(130)
    } else {
        0
    }
}

/// Plot region height (logical units) inside `total_body_h`.
pub fn calc_plot_height(total_body_h: u32, has_plot: bool, expanded: bool, custom_h: u16) -> u32 {
    if !has_plot || total_body_h < 120 {
        return 0;
    }
    let max_fit = total_body_h
        .saturating_sub(PLOT_MIN_BODY_HEIGHT)
        .max(PLOT_MIN_HEIGHT);
    if custom_h > 0 {
        let target = u32::from(custom_h).clamp(PLOT_MIN_HEIGHT, PLOT_MAX_HEIGHT);
        target.min(max_fit)
    } else if expanded {
        PLOT_EXPANDED_HEIGHT.min(max_fit)
    } else {
        (total_body_h * 45 / 100).clamp(PLOT_MIN_HEIGHT, PLOT_DEFAULT_MAX_HEIGHT)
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
            plot_extra: if self.plot_extra >= 0 {
                device_pixels(self.plot_extra as u32, scale) as i32
            } else {
                -(device_pixels(self.plot_extra.unsigned_abs(), scale) as i32)
            },
        }
    }

    /// The window's height, in the model's units.
    pub fn height(&self) -> u32 {
        self.padding * 2 + self.tabs + self.input_height + self.list_height() + self.border * 2
    }

    /// The height the list has, in the model's units.
    pub fn list_height(&self) -> u32 {
        let rows_h = self.rows * self.row_height;
        let base = rows_h.max(self.preview_height());
        base.saturating_add_signed(self.plot_extra)
            .max(rows_h)
            .max(self.panel_height())
    }

    /// Number of CAS sheet rows that fit inside the pane body, in model units.
    pub fn calc_visible_rows(&self, has_footer: bool, has_plot: bool) -> usize {
        self.calc_visible_rows_with(has_footer, has_plot, false, 0)
    }

    /// Variant of [`Self::calc_visible_rows`] accounting for plot expansion / dragged height.
    pub fn calc_visible_rows_with(
        &self,
        has_footer: bool,
        has_plot: bool,
        plot_expanded: bool,
        plot_height: u16,
    ) -> usize {
        let footer_h = if has_footer {
            self.preview_line_height + 6
        } else {
            6
        };
        let total_body_h = self
            .list_height()
            .saturating_sub(self.preview_header_height.saturating_add(footer_h))
            .max(20);
        let plot_h = calc_plot_height(total_body_h, has_plot, plot_expanded, plot_height);
        let body_h = total_body_h.saturating_sub(plot_h).max(20);
        (body_h / self.preview_line_height.max(1)).max(1) as usize
    }

    /// The height the settings panel needs, in the model's units.
    pub fn panel_height(&self) -> u32 {
        if self.panel == 0 {
            return 0;
        }
        self.panel * self.row_height + PANEL_INSET * 2
    }

    /// How tall one entry of the column of actions is, in the model's units, when the column has room; `None` when it does not.
    pub fn entry_height(&self, entries: u32) -> Option<u32> {
        self.column_fits(entries).then(|| {
            (self.list_height() / entries)
                .clamp(SIDE_BAR_MINIMUM_ENTRY_HEIGHT, SIDE_BAR_ENTRY_HEIGHT)
        })
    }

    /// Whether the column of actions has room in this window.
    pub fn column_fits(&self, entries: u32) -> bool {
        if entries == 0 {
            return false;
        }
        self.list_height() >= entries * SIDE_BAR_MINIMUM_ENTRY_HEIGHT
    }

    /// The height the preview panel needs, in the model's units.
    pub fn preview_height(&self) -> u32 {
        if self.preview == 0 {
            return 0;
        }
        // The title is one of the lines the count names.
        self.preview_header_height + (self.preview - 1) * self.preview_line_height
    }

    /// The top of the strip of tabs.
    pub fn tabs_top(&self) -> u32 {
        self.border + self.padding
    }

    /// The left edge of the `+` that opens the dialog that creates a tab.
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
    pub fn new_tab_right(&self) -> u32 {
        if self.tabs == 0 {
            return 0;
        }
        self.new_tab_left() + self.new_tab_width
    }

    /// The vertical edge a point is on, when it is on one.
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
    pub fn with_side_bar(mut self, width: u32) -> Layout {
        self.side_bar = width;
        self
    }

    /// The width of the side bar, in the model's units.
    pub fn side_bar_width(&self) -> u32 {
        self.side_bar
    }

    /// The width the results have, in the model's units.
    pub fn list_width(&self) -> u32 {
        if self.side_bar == 0 {
            // No column, no gap: the gap is between the names and the column, and there is no column.
            return self.content_width();
        }
        self.content_width()
            .saturating_sub(self.side_bar)
            .saturating_sub(self.side_bar_gap)
    }

    /// The left edge of the side bar, in the model's units.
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

    /// The thumb is the visible share of the track, its place the scrolled share of the room left; a list that fits has no bar.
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

    /// The canvas says the scale it was painted at, and the line weight the picture draws with is read off that scale -- the picture's own rule, so a frame made
    #[test]
    fn the_canvas_s_line_weight_is_its_own_scale() {
        let canvas = |scale| PlotCanvasSize {
            width: 10,
            height: 10,
            scale,
        };
        assert_eq!(canvas(100).stroke_scale(), 1.0);
        assert_eq!(canvas(150).stroke_scale(), 1.5);
        assert_eq!(canvas(200).stroke_scale(), 2.0);
        assert_eq!(
            canvas(250).stroke_scale(),
            2.5,
            "the picture's lines stop getting heavier"
        );
        assert_eq!(canvas(300).stroke_scale(), 2.5);
        assert_eq!(
            canvas(80).stroke_scale(),
            1.0,
            "and never thinner than one pixel"
        );
    }

    /// The strip is above the field, and everything under it moves down by its height: the field, the list and the window.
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

    /// The `+` moves to the left end when the user says so, and the tabs start after it: a first word drawn under the `+` would be a word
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

    /// The side is the only thing that moves: a window with the `+` on the left is the same window, the same height and the same strip.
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

    /// The box is as wide at a scaled screen as the picture is drawn: the glyph is drawn at the screen's scale, and a box measured in model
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

    /// The band is at the window's own edges, and nowhere else: a point inside the window is on no edge, and a point that left the window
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

    /// The band never reaches the strip: a press on an edge is a resize and never a drag of a tab, and a press on a tab is never a resize.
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

    /// The band is at the screen's scale, like everything else the picture draws and the mouse hits.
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

    /// Dragging the right edge right makes the window wider; dragging the left edge right makes it narrower, because the left edge follows the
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

    /// A screen that is not scaled is the screen the geometry was drawn for, and nothing changes there.
    #[test]
    fn an_unscaled_screen_changes_nothing() {
        let model = Layout::with_rows(4);
        assert_eq!(model.scaled(SCALE_PERCENT), model);
    }

    /// The scale of a screen is not always a whole number.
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

    /// Without the actions there is no side bar, and the results have the whole of the content.
    #[test]
    fn a_window_without_the_actions_has_no_side_bar() {
        let l = Layout::with_rows(4);
        assert_eq!(l.side_bar_width(), 0);
        assert_eq!(l.list_width(), l.content_width());
    }

    /// The side bar is inside the window: the results give up the room and the window does not grow.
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

    /// The column ends at the window's own margin, and the gap is on its left: a column that touches the names reads as part of them.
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

    /// A side bar wider than the window leaves the results nothing, and nothing is not a negative width.
    #[test]
    fn a_side_bar_wider_than_the_window_leaves_nothing() {
        let l = Layout::with_rows(4).with_side_bar(10_000);
        assert_eq!(l.list_width(), 0, "the names have nowhere to be");
        assert!(
            l.side_bar_left() <= l.side_bar_right(),
            "the column does not start after it ends"
        );
    }

    /// The column needs room for its shortest entries, and it takes it from the list.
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

    /// The entry's height is the list's room shared out, and never shorter than the shortest or taller than the tallest.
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

    #[test]
    fn calc_plot_height_supports_expand_and_custom_drag_clamping() {
        assert_eq!(calc_plot_height(200, false, false, 0), 0);
        assert_eq!(calc_plot_height(119, true, true, 300), 0);
        assert_eq!(calc_plot_extra_height(false, true, 300), 0);
        assert_eq!(calc_plot_extra_height(true, false, 0), 0);

        let default_h = calc_plot_height(260, true, false, 0);
        assert_eq!(default_h, 117);

        let extra_exp = calc_plot_extra_height(true, true, 0);
        assert_eq!(extra_exp, PLOT_EXPANDED_HEIGHT - 130);
        let expanded_h = calc_plot_height(260 + extra_exp, true, true, 0);
        assert_eq!(expanded_h, PLOT_EXPANDED_HEIGHT);

        let clamped_low = calc_plot_height(300, true, false, 20);
        assert_eq!(clamped_low, PLOT_MIN_HEIGHT);
        let clamped_high = calc_plot_height(600, true, false, 999);
        assert_eq!(clamped_high, PLOT_MAX_HEIGHT);
    }

    #[test]
    fn calc_plot_delta_height_keeps_sheet_body_stationary_across_bottom_bar_drags() {
        let base_layout = Layout {
            preview: 11,
            ..Layout::default()
        };
        let footer_h = base_layout.preview_line_height + 6;
        let base_body_h = base_layout
            .preview_height()
            .saturating_sub(base_layout.preview_header_height + footer_h);
        let baseline_plot = calc_plot_height(base_body_h, true, false, 0);
        let baseline_sheet_body = base_body_h - baseline_plot;

        for custom_h in [
            PLOT_MIN_HEIGHT as u16,
            90,
            140,
            220,
            360,
            PLOT_MAX_HEIGHT as u16,
        ] {
            let mut l = base_layout;
            l.plot_extra = calc_plot_delta_height(base_body_h, true, false, custom_h);
            let total_body_h = l
                .list_height()
                .saturating_sub(l.preview_header_height + footer_h);
            let actual_plot = calc_plot_height(total_body_h, true, false, custom_h);
            assert_eq!(actual_plot, u32::from(custom_h));
            assert_eq!(
                total_body_h - actual_plot,
                baseline_sheet_body,
                "sheet text body above plot must not bounce when dragging bottom bar to {custom_h}"
            );
        }
    }
}
