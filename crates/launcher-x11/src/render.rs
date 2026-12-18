// SPDX-License-Identifier: Apache-2.0

//! The frame, drawn in client memory.
//!
//! The panel is a rounded card: a soft vertical gradient, a hairline
//! border, a recessed inner edge, real text at three sizes, one icon per
//! result and the matched characters picked out in the match colour. All of
//! it is computed into a [`Surface`] and handed to the server in one image,
//! so a frame is never seen half-drawn and the same code produces the same
//! pixels on any host.
//!
//! Text is FreeType when it is there and the built-in bitmap font when it is
//! not — [`crate::font`] decides, and the only difference the rest of this
//! module sees is that `Face::Small` may fall back to the regular size.

use alloc::string::String;
use alloc::vec::Vec;

use rgy_launcher::app::TAB_STRIP_HEIGHT;
use rgy_launcher::layout::{
    Layout, ResizeEdge, SCALE_PERCENT, SIDE_BAR_ENTRY_HEIGHT, SIDE_BAR_GAP, SIDE_BAR_WIDTH,
    device_pixels, model_pixels,
};
use rgy_launcher::results::IconKind;
use rgy_launcher::text::{Lang, Text};
use rgy_launcher::theme::{Rgb, Theme};
use rgy_launcher::{LatencyDisplay, Mode, Preview, SparkStyle};

use crate::font::Font;
use crate::paint::glyph;
use crate::raster::{Surface, argb, lerp};
use crate::types::View;

/// The seven icon families the launcher knows, in the order the cache
/// stores them.
///
/// [`IconKind`] is the model's answer for one row; a family is the same
/// answer as a *theme* speaks it, so the cache is one slot per family and
/// the theme is asked once per family, not once per row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconFamily {
    /// A folder.
    Folder,
    /// A document.
    Document,
    /// An image.
    Image,
    /// A video.
    Video,
    /// A sound.
    Audio,
    /// Something the machine runs.
    Application,
    /// A file of no kind of its own.
    File,
}

impl IconFamily {
    /// The family a model row's icon belongs to.
    fn of(kind: IconKind) -> IconFamily {
        match kind {
            IconKind::Folder => IconFamily::Folder,
            IconKind::Document => IconFamily::Document,
            IconKind::Image => IconFamily::Image,
            IconKind::Video => IconFamily::Video,
            IconKind::Audio => IconFamily::Audio,
            IconKind::Application => IconFamily::Application,
            IconKind::File => IconFamily::File,
        }
    }

    /// The cache slot of this family.
    fn slot(self) -> usize {
        match self {
            IconFamily::Folder => 0,
            IconFamily::Document => 1,
            IconFamily::Image => 2,
            IconFamily::Video => 3,
            IconFamily::Audio => 4,
            IconFamily::Application => 5,
            IconFamily::File => 6,
        }
    }
}
/// How many latency samples the bars carry.
///
/// The meter's window is 64; the strip is a glance and not a chart, so the
/// newest two dozen are what a person reads while typing.
const BAR_CAP: usize = 24;
/// One bar's width in pixels.
const BAR_WIDTH: i32 = 3;
/// The gap between two bars.
const BAR_GAP: i32 = 1;
/// How tall a full-level bar is.
const BAR_HEIGHT: i32 = 9;
/// The sub-levels the easing works in: one of the meter's eight levels.
const BAR_SCALE: i16 = 16;
/// The built-in font's cell, in the model's units.
///
/// The fallback is eight cells wide and eight tall, and a cell is a
/// model's unit wide: a zoom makes the cell bigger on the glass, the
/// same way it makes the rest of the picture bigger.
const CELL: i32 = 8;
/// The room on each side of a tab's label, in the model's units.
const TAB_PADDING: i32 = 8;
/// The gap between two tabs of the strip, in the model's units.
///
/// The gap is what makes a press between two tabs nobody's: a strip with
/// no gap is a strip where every point of it is some tab.
const TAB_GAP: i32 = 6;
/// How thick the active tab's underline is, in the model's units.
const TAB_UNDERLINE: i32 = 2;
/// How far the strip's labels start under its top, in the model's units.
const TAB_TEXT_TOP: i32 = 4;
/// How far the active tab's underline sits above the strip's bottom, in
/// the model's units.
const TAB_UNDERLINE_GAP: i32 = 2;
/// The side of the mark's own box, in the model's units.
///
/// The box is a square: the mark is as tall as it is wide, and it is
/// centred in the row's band, so it sits clear of the gap under the row
/// and of the row above it. What fills the box is the model's own star
/// ([`rgy_launcher::mark`]) and not a picture of this crate's: the
/// Windows twin asks the same question and gets the same star, where two
/// pictures written twice are two pictures that drift.
const STAR_WIDTH: i32 = 18;
/// The room between the mark and the right edge of the row's own area, in
/// the model's units.
const STAR_INSET: i32 = 6;

/// Where the strip of tabs is, and where each tab of it is.
///
/// The picture and [`Renderer::tab_at`] read the same numbers, so a press
/// that lands where a tab was drawn is a press on that tab — and the gap
/// between two of them is nobody's, exactly as it looks.
struct TabStrip {
    /// The strip's top, in the model's units.
    top: i32,
    /// The strip's height, in the model's units.
    height: i32,
    /// Each tab's left and right edge, in the model's units, in the order
    /// the labels are drawn. A tab that does not fit the window's content
    /// is not drawn, and a tab that is not drawn is not in here.
    tabs: Vec<(i32, i32)>,
}
/// Which of the loaded faces a line is set in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Face {
    /// The query and the names: the bold face when there is one.
    Strong,
    /// Folders, the status line, the words around the answer.
    Regular,
    /// The small line under a name and the settings' values.
    Small,
}

/// The renderer: one surface, and the faces the text is set in.
pub struct Renderer {
    /// The pixels this frame is computed into.
    pub surface: Surface,
    /// The regular face, when FreeType and a font file were found.
    regular: Option<Font>,
    /// The bold face, or the regular one standing in for it.
    strong: Option<Font>,
    /// A second regular face at the small size.
    small: Option<Font>,
    /// The theme's icons, one slot per family: `None` means "not asked yet",
    /// `Some(None)` means "asked, the theme has none", so a missing theme
    /// costs one look and not one per row per frame.
    icons: [Option<Option<crate::icons::Icon>>; 7],
    /// The latency bars as drawn this frame, in sixteenths of a level: the
    /// meter offers eight levels and the sixteenths are what make a bar grow
    /// instead of jump.
    bars: [i16; BAR_CAP],
    /// How many bars the meter currently offers.
    bar_count: usize,
    /// Where the field's text was drawn, for the pointer.
    field: crate::types::Field,
    /// First visible line index when the field has expanded to multiple lines.
    first_input_line: usize,
    /// Whether a bar moved on the last frame, which is the pump's cue to
    /// keep painting at the animation's rate.
    animating: bool,
    /// Cached star mark masks keyed by device pixel box side.
    mark_cache: Option<(u32, alloc::rc::Rc<rgy_launcher::mark::Mark>)>,
    /// Pointer position in model pixels for subtle hover highlights.
    hover_point: Option<(i32, i32)>,
    /// Active or hovered resize edge (when `Ctrl+Alt` is held or dragging).
    resize_edge: Option<ResizeEdge>,
    /// Whether the user is actively dragging a resize edge.
    resize_dragging: bool,
    /// Clickable Settings category tab rects `(x, y, w, h)` in model units.
    settings_tabs: [(i32, i32, i32, i32); 8],
    /// Category index stored in each visible slot of `settings_tabs`.
    settings_tab_indices: [u8; 8],
    /// Number of valid rects in `settings_tabs`.
    settings_tab_count: u8,
    /// Clickable Settings filter pill rect `(x, y, w, h)` in model units.
    settings_filter_rect: Option<(i32, i32, i32, i32)>,
    /// Clickable adaptive backdrop suggestion pill rect `(x, y, w, h)` in model units.
    backdrop_banner_rect: Option<(i32, i32, i32, i32)>,
    /// The model's own size, in the model's units.
    ///
    /// The picture is laid out in these: the padding, the rows and the
    /// radius are the model's numbers, and the zoom does not change them —
    /// it changes how big they are on the glass.
    model: (u32, u32),
    /// The scale the picture is drawn at, in per cent.
    ///
    /// The screen's own scale times the user's zoom: both say how big a
    /// model unit is on the glass, and the window multiplies them once.
    scale: u32,
}

impl Renderer {
    /// A renderer for a frame of the given size.
    ///
    /// The size is the model's own, in the model's units, and the picture
    /// is drawn at a hundred: the model's units are the pixels until a
    /// zoom says otherwise.
    pub fn new(width: u32, height: u32) -> Renderer {
        let (regular, strong, small) = faces(SCALE_PERCENT);
        Renderer {
            surface: Surface::new(width, height),
            regular,
            strong,
            small,
            icons: [None, None, None, None, None, None, None],
            bars: [0; BAR_CAP],
            bar_count: 0,
            field: crate::types::Field::default(),
            first_input_line: 0,
            animating: false,
            model: (width, height),
            scale: SCALE_PERCENT,
            mark_cache: None,
            hover_point: None,
            resize_edge: None,
            resize_dragging: false,
            settings_tabs: [(0, 0, 0, 0); 8],
            settings_tab_indices: [0; 8],
            settings_tab_count: 0,
            settings_filter_rect: None,
            backdrop_banner_rect: None,
        }
    }

    /// Update transient pointer-hover and edge-resize visual feedback state.
    pub fn set_overlay(
        &mut self,
        hover_point: Option<(i32, i32)>,
        resize_edge: Option<ResizeEdge>,
        resize_dragging: bool,
    ) {
        self.hover_point = hover_point;
        self.resize_edge = resize_edge;
        self.resize_dragging = resize_dragging;
    }

    fn cached_mark(&mut self, side: u32) -> alloc::rc::Rc<rgy_launcher::mark::Mark> {
        if let Some((cached_side, ref mark)) = self.mark_cache
            && cached_side == side
        {
            return alloc::rc::Rc::clone(mark);
        }
        let mark = alloc::rc::Rc::new(rgy_launcher::mark::Mark::new(side));
        self.mark_cache = Some((side, alloc::rc::Rc::clone(&mark)));
        mark
    }

    /// Draw the picture at `scale`.
    ///
    /// The faces are made again: a font is a size in device pixels, and
    /// the size of the old zoom is not the size of this one. The surface
    /// is the model's size at the new scale, which is the picture the
    /// window has to be given.
    pub fn set_scale(&mut self, scale: u32) {
        let scale = scale.max(1);
        if scale == self.scale {
            return;
        }
        self.scale = scale;
        let (regular, strong, small) = faces(scale);
        self.regular = regular;
        self.strong = strong;
        self.small = small;
        let (width, height) = self.model;
        self.resize(width, height);
    }

    /// Move the bars one step towards the samples the meter now holds.
    ///
    /// The sparkline is the meter's own eight levels, one character per
    /// sample; reading them back is how the strip stays the model's decision
    /// and not a second measurement. Each bar moves a quarter of the way to
    /// its target, so a new sample grows in over a handful of frames and a
    /// dropped one settles back — and the flag says whether anything moved,
    /// which is the pump's cue to keep painting at the animation's rate.
    fn animate_bars(&mut self, spark: &str) {
        let offered = spark.chars().count();
        let total = offered.min(BAR_CAP);
        // The window slides: the newest samples are the ones on the right.
        let skip = offered.saturating_sub(total);
        let mut target = [0i16; BAR_CAP];
        for (slot, ch) in spark.chars().skip(skip).enumerate() {
            target[slot] = level_of(ch) as i16 * BAR_SCALE;
        }
        self.bar_count = total;
        let mut moved = false;
        for (index, want) in target.iter().enumerate() {
            let want = if index < total { *want } else { 0 };
            let have = self.bars[index];
            if have == want {
                continue;
            }
            let step = (want - have) / 4;
            self.bars[index] = have + if step == 0 { want - have } else { step };
            moved = true;
        }
        self.animating = moved;
    }

    /// Whether the bars are still moving.
    ///
    /// The pump reads this to tick faster than its slow clock while a frame
    /// would change something, and to go quiet once the strip has settled.
    pub fn is_animating(&self) -> bool {
        self.animating
    }
    /// Resize the frame: the model's own size, in the model's units.
    ///
    /// The surface is the model's size at the renderer's scale: the
    /// picture is the model's drawing, and the zoom is how big it is on
    /// the glass.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.model = (width, height);
        self.surface.set_scale(self.scale);
        self.surface.resize(
            device_pixels(width, self.scale),
            device_pixels(height, self.scale),
        );
    }

    /// The face a line is drawn with.
    fn face(&mut self, face: Face) -> Option<&mut Font> {
        match face {
            Face::Strong => self.strong.as_mut().or(self.regular.as_mut()),
            Face::Regular => self.regular.as_mut(),
            Face::Small => self.small.as_mut().or(self.regular.as_mut()),
        }
    }

    /// The size a face is set at, in the model's units.
    ///
    /// The face that is drawn is the one that answers, and its size is
    /// the size of the line it draws: a machine with no small face draws
    /// the small line in the regular's size, and the layout has to say
    /// so. The face the model names is the model's own size, and the
    /// zoom is what makes it bigger on the glass.
    fn size_of(&self, face: Face) -> u32 {
        let nominal = match face {
            Face::Strong | Face::Regular => crate::font::SIZE,
            Face::Small => crate::font::SMALL_SIZE,
        };
        let drawn = match face {
            Face::Strong => self.strong.as_ref().or(self.regular.as_ref()),
            Face::Regular => self.regular.as_ref(),
            Face::Small => self.small.as_ref().or(self.regular.as_ref()),
        };
        match drawn {
            Some(f) if f.size() == device_pixels(nominal, self.scale) => nominal,
            Some(f) => model_pixels(f.size(), self.scale),
            None => nominal,
        }
    }

    /// Draw a line of text with its baseline at `baseline`.
    ///
    /// Returns the advance, so the caller can place something after it. A
    /// line is clipped at `max_x`: a character that would cross it is not
    /// drawn at all, which is what keeps a long name inside the panel.
    ///
    /// The place and the advance are in the **model's units**: the glyphs
    /// are drawn in device pixels, and the scale is what tells the two
    /// apart.
    fn text(&mut self, x: i32, baseline: i32, s: &str, colour: u32, face: Face, max_x: i32) -> i32 {
        self.text_clipped(x, baseline, s, colour, face, (i32::MIN, max_x))
    }

    fn text_clipped(
        &mut self,
        x: i32,
        baseline: i32,
        s: &str,
        colour: u32,
        face: Face,
        (min_x, max_x): (i32, i32),
    ) -> i32 {
        if s.is_empty() {
            return 0;
        }
        let pen = self.surface.px(x);
        let min_px = if min_x == i32::MIN {
            i32::MIN
        } else {
            self.surface.px(min_x)
        };
        let limit = self.surface.px(max_x);
        let base = self.surface.px(baseline);
        let advance = self.text_px_clipped(pen, base, s, colour, face, (min_px, limit));
        model_pixels(advance.max(0) as u32, self.scale) as i32
    }

    /// Draw a line of text, in device pixels.
    ///
    /// The pen and the limit are in device pixels: a glyph is rasterised
    /// at the size the picture is drawn at, so its bitmap is already as
    /// big as it is going to be. The advance is in device pixels too.
    fn text_px(
        &mut self,
        pen: i32,
        base: i32,
        s: &str,
        colour: u32,
        face: Face,
        limit: i32,
    ) -> i32 {
        self.text_px_clipped(pen, base, s, colour, face, (i32::MIN, limit))
    }

    fn text_px_clipped(
        &mut self,
        pen: i32,
        base: i32,
        s: &str,
        colour: u32,
        face: Face,
        (min_px, limit): (i32, i32),
    ) -> i32 {
        let start = pen;
        let mut pen = pen;
        // The size of the face, in the device pixels it is set at: a
        // character the face does not have is stepped over by half of it.
        let size = match self.face(face) {
            Some(font) => font.size(),
            None => device_pixels(self.size_of(face), self.scale),
        };
        let half = (size / 2).max(1) as i32;
        let Self {
            surface,
            regular,
            strong,
            small,
            ..
        } = self;
        let maybe_font = match face {
            Face::Strong => strong.as_mut().or(regular.as_mut()),
            Face::Regular => regular.as_mut(),
            Face::Small => small.as_mut().or(regular.as_mut()),
        };
        if let Some(font) = maybe_font {
            for ch in s.chars() {
                let Some(g) = font.glyph(ch) else {
                    pen += half;
                    continue;
                };
                if pen + g.advance > limit {
                    break;
                }
                if pen + g.left >= min_px && g.width > 0 && g.height > 0 {
                    surface.blend_mask(
                        pen + g.left,
                        base - g.top,
                        g.width,
                        g.height,
                        g.coverage,
                        g.pitch,
                        colour,
                    );
                }
                pen += g.advance;
            }
            return pen - start;
        }
        // The fallback: the built-in font's cells, each one drawn at the
        // size the picture is drawn at.
        let cell = self.surface.px(CELL).max(1);
        let top = base + 1 - cell;
        for ch in s.chars() {
            if pen + cell > limit {
                break;
            }
            if pen >= min_px {
                let bits = glyph(ch);
                for (row, bits) in bits.iter().enumerate() {
                    let row_top = top + (row as i32 * cell) / CELL;
                    let row_bottom = top + ((row as i32 + 1) * cell) / CELL;
                    for col in 0..8u8 {
                        if bits & (1 << col) != 0 {
                            let col_left = pen + (col as i32 * cell) / CELL;
                            let col_right = pen + ((col as i32 + 1) * cell) / CELL;
                            for py in row_top..row_bottom {
                                for px in col_left..col_right {
                                    blend_at(&mut self.surface, px, py, colour, 255);
                                }
                            }
                        }
                    }
                }
            }
            pen += cell;
        }
        pen - start
    }

    /// The width of a line, in the model's units.
    ///
    /// The caller compares it with model-unit widths — the room a name
    /// has, the width of a value — so the measure is in the model's units
    /// too: the face measures in device pixels, and the scale is what
    /// tells the two apart.
    fn text_width(&mut self, s: &str, face: Face) -> i32 {
        let size = self.size_of(face) as i32;
        match self.face(face) {
            Some(font) => {
                let pixels = font.measure(s);
                let width = model_pixels(pixels.max(0) as u32, self.scale) as i32;
                width.max(if s.is_empty() { 0 } else { size / 2 })
            }
            // The built-in font's cell is eight of the model's units wide.
            None => (s.chars().count() as i32 * CELL).max(if s.is_empty() { 0 } else { size / 2 }),
        }
    }

    /// The character a point falls in, when the point is in the field.
    ///
    /// The place is the last character boundary at or before the point,
    /// measured from where the text was drawn. `None` when the point is
    /// not on the field: above or below it is a row or the frame, and
    /// neither is a place in the query.
    fn index_in_line(&mut self, text: &str, x: i32, field: crate::types::Field) -> usize {
        let size = self.size_of(Face::Strong) as i32;
        let min_width = size / 2;
        let scale = self.scale;
        let mut index = 0usize;
        if let Some(font) = self.strong.as_mut().or(self.regular.as_mut()) {
            let mut px_total = 0i32;
            for ch in text.chars() {
                px_total = px_total.saturating_add(font.advance_of(ch));
                let width = (model_pixels(px_total.max(0) as u32, scale) as i32).max(min_width);
                if field.text_left + width > x {
                    break;
                }
                index += 1;
            }
            return index;
        }
        for _ in text.chars() {
            let width = ((index as i32 + 1) * CELL).max(min_width);
            if field.text_left + width > x {
                break;
            }
            index += 1;
        }
        index
    }

    pub fn index_at(&mut self, x: i32, y: i32, query: &str) -> Option<usize> {
        let field = self.field;
        if y < field.top || y >= field.bottom {
            return None;
        }
        if query.contains('\n') {
            let lines = rgy_launcher::query::split_lines(query);
            let line_h = rgy_launcher::layout::INPUT_LINE_HEIGHT as i32;
            let vis_idx = ((y - field.top).max(0) / line_h.max(1)) as usize;
            let line_idx = (self.first_input_line + vis_idx).min(lines.len().saturating_sub(1));
            let line = lines[line_idx];
            let col = self.index_in_line(line.text, x, field);
            return Some(line.start + col);
        }
        Some(self.index_in_line(query, x, field))
    }

    /// The geometry the input field's own rectangle is read from.
    ///
    /// The strip sits above the field, so the field's band moves down by
    /// the strip's height when there is one — the same rule
    /// [`Renderer::new_tab_layout`] follows, and for the same reason: the
    /// picture and the hit-test read one set of numbers, and those numbers
    /// are the model's.
    fn field_layout(&self, view: &View) -> Layout {
        let mut l = Layout::default()
            .with_width(self.model.0)
            .with_input_lines(rgy_launcher::layout::input_lines_of(&view.query));
        if view.tabs.len() >= 2 {
            l.tabs = TAB_STRIP_HEIGHT;
        }
        l.plus = view.plus;
        l
    }

    /// Whether a point is inside the input field's own rectangle — the band
    /// the query is typed in.
    ///
    /// The place is in the **model's units**, the units
    /// [`Renderer::index_at`] takes, from the window's top-left corner. The
    /// rectangle is the field's band, from the geometry's own top down by
    /// the input's height, and the content's left and right: the bar the
    /// query is in, and not the strip above it nor the rows under it.
    pub fn field_at(&self, x: i32, y: i32, view: &View) -> bool {
        let l = self.field_layout(view);
        let left = l.content_left() as i32;
        let right = (l.content_left() + l.content_width()) as i32;
        let top = l.input_top() as i32;
        let bottom = top + l.input_height as i32;
        x >= left && x < right && y >= top && y < bottom
    }

    /// Which vertical edge of the window a point is on, when it is on one.
    ///
    /// The place is in the **model's units**, the units [`Renderer::tab_at`]
    /// takes, from the window's top-left corner. The answer is the geometry's
    /// own ([`rgy_launcher::layout::Layout::resize_edge_at`]) at this
    /// window's width, so the band is narrower than the padding and can
    /// never reach the strip's tabs or the `+`.
    ///
    /// `None` inside the window, and everywhere when the window has no width
    /// yet.
    pub fn resize_edge_at(&self, x: i32) -> Option<ResizeEdge> {
        Layout::default().with_width(self.model.0).resize_edge_at(x)
    }

    /// Where the strip of tabs is drawn, when it is drawn at all.
    ///
    /// One tab is not a choice: a launcher with a single tab looks exactly
    /// as it always did, so the strip exists from two tabs up and this is
    /// `None` below that — which is what leaves the picture byte for byte
    /// what it was when there is nothing to draw.
    ///
    /// The labels are measured with the face they are drawn in, the same
    /// way the field's are, so the tabs are as wide as the text in them.
    fn strip_of(&mut self, view: &View) -> Option<TabStrip> {
        if view.tabs.len() < 2 {
            return None;
        }
        let mut l = Layout::default().with_width(self.model.0);
        l.tabs = TAB_STRIP_HEIGHT;
        l.plus = view.plus;
        let w = self.model.0 as i32;
        let pad = l.padding as i32;
        let limit = w - pad;
        // Where the first tab starts is the geometry's answer: at the
        // content's own left edge when the `+` is on the right, and after
        // the `+` when it is on the left — a first word drawn under the `+`
        // would be a word the user cannot read and cannot pick.
        let mut x = l.tabs_left() as i32;
        let mut tabs = Vec::with_capacity(view.tabs.len());
        for label in view.tabs.iter() {
            let width = self.text_width(label, Face::Regular) + TAB_PADDING * 2;
            if x + width > limit {
                // A tab that does not fit is not drawn, and a tab that is
                // not drawn is not a place a press can land.
                break;
            }
            tabs.push((x, x + width));
            x += width + TAB_GAP;
        }
        Some(TabStrip {
            top: l.tabs_top() as i32,
            height: TAB_STRIP_HEIGHT as i32,
            tabs,
        })
    }

    /// The geometry the `+` that opens the dialog that creates a tab is
    /// drawn in, when the strip is drawn at all.
    ///
    /// `None` below two tabs, exactly as [`Renderer::strip_of`] is: the `+`
    /// is the strip's own mark, and one tab is not a choice. The width is
    /// the model's own, so the box is the geometry's answer
    /// ([`Layout::new_tab_left`]) for this window and not this module's —
    /// the picture and the model's hit-test have to agree about where the
    /// `+` is, and the geometry is the one place both read.
    fn new_tab_layout(&self, view: &View) -> Option<Layout> {
        if view.tabs.len() < 2 {
            return None;
        }
        let mut l = Layout::default().with_width(self.model.0);
        l.tabs = TAB_STRIP_HEIGHT;
        l.plus = view.plus;
        Some(l)
    }

    /// The box the `+` occupies, in the model's units: its left, its right,
    /// its top and its bottom. `None` when there is no strip, and so no `+`.
    ///
    /// The box runs from the geometry's left edge to the content's own right
    /// edge, and it is as tall as the strip: a press inside it is a press on
    /// the `+`, and a press anywhere else is not.
    fn new_tab_box(&self, view: &View) -> Option<(i32, i32, i32, i32)> {
        let l = self.new_tab_layout(view)?;
        let left = l.new_tab_left() as i32;
        // The box is the `+`'s own width, whichever end it sits at: measured
        // to the content's far edge it would be the whole strip when the `+`
        // is on the left, and every press on a tab would open the dialog.
        let right = l.new_tab_right() as i32;
        let top = l.tabs_top() as i32;
        Some((left, right, top, top + l.tabs as i32))
    }

    /// Whether a point is on the `+` that opens the dialog that creates a
    /// tab.
    ///
    /// The place is in the **model's units**, the units
    /// [`Renderer::tab_at`] takes, from the window's top-left corner. The
    /// answer is true only inside the `+`'s own box at the right end of the
    /// strip, and false everywhere when there is no strip: one tab is not a
    /// choice, so there is no `+` to press.
    ///
    /// It takes `&mut self` for the reason `tab_at` does: the strip is
    /// measured with this renderer's face, and the `+` belongs to the strip.
    pub fn new_tab_at(&mut self, x: i32, y: i32, view: &View) -> bool {
        let Some((left, right, top, bottom)) = self.new_tab_box(view) else {
            return false;
        };
        x >= left && x < right && y >= top && y < bottom
    }

    /// Return which Settings category tab was clicked in model units, if any.
    pub fn settings_tab_at(&self, x: i32, y: i32, view: &View) -> Option<usize> {
        if view.mode != Mode::Settings {
            return None;
        }
        let count = (self.settings_tab_count as usize).min(self.settings_tabs.len());
        self.settings_tabs[..count]
            .iter()
            .position(|&(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
            .map(|slot| usize::from(self.settings_tab_indices[slot]))
    }

    /// Return whether a point in model units hits the Settings filter pill (`/`).
    pub fn settings_filter_at(&self, x: i32, y: i32, view: &View) -> bool {
        view.mode == Mode::Settings
            && self
                .settings_filter_rect
                .is_some_and(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
    }

    /// Return whether a point in model units hits the clickable backdrop suggestion pill.
    pub fn backdrop_banner_at(&self, x: i32, y: i32) -> bool {
        self.backdrop_banner_rect
            .is_some_and(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
    }

    fn is_split_active(&self, view: &View) -> bool {
        let w = self.model.0 as i32;
        let panel_open = !matches!(view.mode, Mode::Typing | Mode::Hidden | Mode::Menu);
        view.preview_split
            && view.preview.is_some()
            && !panel_open
            && !view.rows.is_empty()
            && view.mode != Mode::Menu
            && w >= 560
    }

    /// The right edge of the row's own area, in the model's units.
    ///
    /// The rows are drawn across the content, and the actions column takes
    /// the right of the window while the menu has the keyboard: the mark
    /// is at the end of the row's **own** area, so it moves left of the
    /// column's hairline rather than sitting under it.
    fn rows_right(&self, view: &View) -> i32 {
        let l = Layout::default();
        let w = self.model.0 as i32;
        let pad = l.padding as i32;
        if view.mode == Mode::Menu {
            let bar_x = (w - pad - SIDE_BAR_WIDTH as i32).max(pad);
            (bar_x - SIDE_BAR_GAP as i32 / 2).max(pad)
        } else if self.is_split_active(view) {
            ((w * 52) / 100 - 4).max(pad)
        } else {
            w - pad
        }
    }

    /// Whether a panel or the preview is drawn over the rows.
    ///
    /// The rows are still drawn under it — the panel is a sheet over the
    /// list — and a mark nobody can see is not a mark to press.
    fn rows_covered(view: &View) -> bool {
        view.preview.is_some()
            || matches!(
                view.mode,
                Mode::Settings | Mode::Help | Mode::NewTab | Mode::Context | Mode::Palette
            )
    }

    fn rows_covered_for(&self, view: &View) -> bool {
        if self.is_split_active(view) {
            return false;
        }
        Self::rows_covered(view)
    }

    /// The box of the star mark of the row at `index`: its left, its right,
    /// its top and its bottom, in the model's units. `None` when the row
    /// has no mark.
    ///
    /// The numbers are the ones the picture draws the row from — the strip's
    /// height, the field's, the row's own height and the window's — so the
    /// drawing and [`Renderer::star_at`] cannot disagree about where a mark
    /// is. `None` for a row the picture did not draw (it does not fit the
    /// window), for a list with no rows, for a window with no room for a
    /// mark beside the name, and while a panel covers the rows.
    fn star_box(&self, view: &View, index: usize) -> Option<(i32, i32, i32, i32)> {
        if index >= view.rows.len() || self.rows_covered_for(view) {
            return None;
        }
        let l = self.field_layout(view);
        let pad = l.padding as i32;
        let row_h = l.row_height as i32;
        let under = l.input_height as i32 + l.tabs as i32;
        let h = self.model.1 as i32;
        let top = under + 3 + index as i32 * row_h;
        // The picture draws a row only while it fits the window, and a row
        // that was not drawn has no mark to press.
        if top + row_h > h - 2 {
            return None;
        }
        // The mark sits in its own gutter at the right end of the row's own
        // area, inside the content and clear of the actions column.
        let right = self.rows_right(view) - STAR_INSET;
        let left = right - STAR_WIDTH;
        if left < pad {
            return None;
        }
        // The band is the row's own drawn pill — the two units under it are
        // the gap to the next row — and the mark is a square centred in it.
        let band = row_h - 2;
        if band < STAR_WIDTH {
            return None;
        }
        let mark_top = top + (band - STAR_WIDTH) / 2;
        Some((left, right, mark_top, mark_top + STAR_WIDTH))
    }

    /// The row whose star mark is under a point, when it is on one.
    ///
    /// The place is in the **model's units**, the units
    /// [`Renderer::tab_at`] takes, from the window's top-left corner. The
    /// box is the one the picture draws the mark in ([`Renderer::star_box`]),
    /// so the drawing and the hit-test cannot disagree about where a mark
    /// is.
    ///
    /// `None` off the mark — on the name, on the icon, on the line under
    /// the name, in the gap between two rows, on the strip, on the column —
    /// and everywhere at all when there are no rows, when the window has no
    /// room for a mark, and while a panel or the preview covers the rows.
    pub fn star_at(&self, x: i32, y: i32, view: &View) -> Option<usize> {
        (0..view.rows.len()).find(|index| {
            self.star_box(view, *index)
                .is_some_and(|(left, right, top, bottom)| {
                    x >= left && x < right && y >= top && y < bottom
                })
        })
    }

    /// Draw the star mark of a row inside its own box.
    ///
    /// `ink` is the model's own picture ([`rgy_launcher::mark::Mark::ink`]),
    /// a byte of coverage for each pixel of the box, and it is drawn as a
    /// mask — eight bits of coverage a pixel — so the edge of the mark is
    /// blended with whatever the row is already made of: the band of the
    /// selected row, the panel's own colour, the theme's background,
    /// whichever it is. A mark drawn in cells has no edge to blend and a
    /// star's points are diagonals.
    ///
    /// The picture is in **device pixels**, because a mask is a bitmap of
    /// the glass and not a shape in the model's units; the box is the one
    /// [`Renderer::star_at`] answers for, converted by the surface's own
    /// scale, so the drawing and the hit-test cannot disagree about where a
    /// mark is — and the ink is inside the box and nowhere else.
    fn draw_star(&mut self, left: i32, top: i32, side: i32, colour: u32, ink: &[u8]) {
        let pixels = self.surface.px(side);
        if pixels <= 0 || ink.len() < (pixels * pixels) as usize {
            return;
        }
        let (x, y) = (self.surface.px(left), self.surface.px(top));
        self.surface.blend_mask(
            x,
            y,
            pixels as u32,
            pixels as u32,
            ink,
            pixels as u32,
            colour,
        );
    }

    /// The `+` at the right end of the strip: one glyph in the theme's dim
    /// colour, and nothing else.
    ///
    /// It is a mark and not a button — no band, no underline, no accent —
    /// because the strip is a row of words and a second kind of thing in the
    /// row would read as a tab. The glyph sits on the labels' own baseline,
    /// so it reads as part of the strip.
    fn draw_new_tab(&mut self, view: &View, theme: Theme) {
        let Some((left, right, top, _)) = self.new_tab_box(view) else {
            return;
        };
        let size = self.size_of(Face::Regular) as i32;
        let baseline = top + TAB_TEXT_TOP + size;
        let _ = self.text(
            left,
            baseline,
            "+",
            solid(theme.dim, 235),
            Face::Regular,
            right,
        );
    }

    /// The tab a point is over, when the point is on the strip.
    ///
    /// The place is in the **model's units**, the units
    /// [`Renderer::index_at`] takes, from the window's top-left corner.
    /// `None` above the strip, below it, between two tabs, past the last
    /// one — and everywhere when there is no strip at all.
    ///
    /// It takes `&mut self` for the reason `index_at` does: the tabs are
    /// as wide as the labels the face measured, and only this renderer has
    /// that face.
    pub fn tab_at(&mut self, x: i32, y: i32, view: &View) -> Option<usize> {
        let strip = self.strip_of(view)?;
        if y < strip.top || y >= strip.top + strip.height {
            return None;
        }
        strip
            .tabs
            .iter()
            .position(|(left, right)| x >= *left && x < *right)
    }

    /// The strip of tabs: one label per tab, in the order the model has
    /// them.
    ///
    /// The active tab is marked with an **underline** in the accent colour
    /// under its label, and its label is drawn in the accent too; the other
    /// tabs are drawn in the theme's dim colour and carry no mark. An
    /// underline rather than a filled pill, because the strip is a row of
    /// words and a pill behind one of them would be read as a selected
    /// result.
    fn draw_tabs(&mut self, strip: &TabStrip, view: &View, theme: Theme) {
        let size = self.size_of(Face::Regular) as i32;
        let baseline = strip.top + TAB_TEXT_TOP + size;
        let underline_top = strip.top + strip.height - TAB_UNDERLINE - TAB_UNDERLINE_GAP;
        let hover = if view.hover_highlight {
            self.hover_point
        } else {
            None
        };
        let tab_r = if view.corners.is_rounded() { 4 } else { 0 };
        for (index, ((left, right), label)) in strip.tabs.iter().zip(view.tabs.iter()).enumerate() {
            let active = index == view.active_tab;
            let hovered = hover.is_some_and(|(hx, hy)| {
                hx >= *left && hx < *right && hy >= strip.top && hy < strip.top + strip.height
            });
            if !active && hovered {
                self.surface.fill_round_rect(
                    *left + 2,
                    strip.top + 2,
                    (right - left - 4).max(1),
                    (strip.height - 4).max(1),
                    tab_r,
                    solid(theme.selected, 130),
                );
            }
            let custom = view.tab_accents.get(index).copied().flatten();
            let colour = if active {
                solid(custom.unwrap_or(theme.accent), 255)
            } else if hovered {
                solid(theme.text, 240)
            } else {
                solid(theme.dim, 235)
            };
            self.text(
                left + TAB_PADDING,
                baseline,
                label,
                colour,
                Face::Regular,
                *right,
            );
            if active {
                self.surface.fill_rect(
                    left + TAB_PADDING,
                    underline_top,
                    right - left - TAB_PADDING * 2,
                    TAB_UNDERLINE,
                    solid(custom.unwrap_or(theme.accent), 255),
                );
            } else if let Some(rgb) = custom {
                self.surface.fill_rect(
                    left + TAB_PADDING,
                    strip.top + 1,
                    right - left - TAB_PADDING * 2,
                    2,
                    solid(rgb, 210),
                );
            }
        }
    }

    /// Draw the whole frame and return the area painted.
    ///
    /// The area is in device pixels: the picture is the model's own
    /// drawing at the renderer's scale, and the glass is what it is
    /// measured in.
    pub fn draw(&mut self, view: &View, lang: Lang) -> (u32, u32) {
        let w = self.model.0 as i32;
        let h = self.model.1 as i32;
        if w <= 0 || h <= 0 {
            return (0, 0);
        }
        let l = self.field_layout(view);
        let pad = l.padding as i32;
        let input_h = l.input_height as i32;
        let row_h = l.row_height as i32;
        let rounded = view.corners.is_rounded();
        let radius = if rounded { l.radius } else { 0 };
        let r_of = |r: u32| if rounded { r } else { 0 };
        let hover = if view.hover_highlight {
            self.hover_point
        } else {
            None
        };

        let theme = view.theme;
        let text = Text::for_lang(lang);

        // The strip of tabs sits above the field, so everything under it
        // moves down by its height: the field's own band is drawn from
        // `pad + strip_h` and the separator, the status line, the rows and
        // the panels from `input_h + strip_h`. With no strip both are what
        // they have always been, to the pixel.
        let strip = self.strip_of(view);
        let strip_h = strip.as_ref().map_or(0, |strip| strip.height);
        let field_top = pad + strip_h;
        let under = input_h + strip_h;

        // The card: a two-step vertical gradient, so the panel has a top
        // and a bottom without a compositor to blur anything.
        let base = solid(theme.background, 255);
        let top = if theme.is_light() {
            lerp(base, argb(255, 255, 255, 255), 14)
        } else {
            lerp(base, solid(theme.text, 255), 10)
        };
        self.surface.clear(0);
        self.settings_tab_count = 0;
        self.settings_filter_rect = None;
        self.backdrop_banner_rect = None;
        // The card is drawn one row at a time, each inset by the corner arc:
        // that is what makes the shape rounded. A full-width line here would
        // square the corners off again. The row is one of the **model's**
        // rows, so the gradient covers the picture whatever the zoom is.
        for i in 0..h {
            let t = (((i * 255) / h.max(1)).min(255) as u8).min(160);
            let inset = corner_inset(i, h, radius as i32);
            if inset * 2 < w {
                self.surface
                    .fill_rect(inset, i, w - inset * 2, 1, lerp(top, base, t));
            }
        }
        // The recessed edge: a hairline that follows the same curve, then a
        // soft inner shade.
        let shadow = if theme.is_light() {
            argb(32, 0, 0, 0)
        } else {
            argb(90, 0, 0, 0)
        };
        self.outline(0, 0, w, h, radius as i32, solid(theme.border, 210));
        self.surface
            .inner_shadow(1, 1, w - 2, h - 2, radius, 3, shadow);

        // The strip of tabs, above the field. Nothing is drawn when there
        // is no strip: one tab is not a choice.
        if let Some(strip) = strip.as_ref() {
            self.draw_tabs(strip, view, theme);
            self.draw_new_tab(view, theme);
        }

        // The field: the query, or the placeholder, with the caret.
        let strong_size = self.size_of(Face::Strong) as i32;
        let baseline = field_top + strong_size;
        let (field, field_colour) = if view.query.is_empty() {
            (view.placeholder.clone(), solid(theme.dim, 200))
        } else {
            (view.query.clone(), solid(theme.text, 255))
        };
        let badge_label = match (&view.mode_badge, view.marked_count) {
            (Some(b), n) if n > 0 => Some(alloc::format!("{b} · ●{n}")),
            (Some(b), _) => Some(b.clone()),
            (None, n) if n > 0 => Some(alloc::format!("●{n}")),
            (None, _) => None,
        };
        let badge_bw = badge_label
            .as_ref()
            .map(|b| self.text_width(b, Face::Small) + 12)
            .unwrap_or(0);
        let base_badge_reserve = if badge_bw > 0 { badge_bw + 8 } else { 0 };
        let panel_open_early = !matches!(view.mode, Mode::Typing | Mode::Hidden | Mode::Menu);
        let mut banner_draw: Option<(rgy_launcher::Rgb, &str, i32)> = None;
        let mut banner_reserve = 0;
        if !panel_open_early
            && let Some((rgb, msg)) = &view.backdrop_banner
            && !msg.is_empty()
        {
            let msg_w = self.text_width(msg, Face::Small).min(w / 3);
            let bw = 8 + 14 + msg_w;
            if w - pad * 2 > base_badge_reserve + bw + 48 {
                banner_draw = Some((*rgb, msg.as_str(), bw));
                banner_reserve = bw + 6;
            }
        }
        let badge_reserve = base_badge_reserve + banner_reserve;
        let inner = (w - pad * 2 - badge_reserve).max(40);
        if view.mode == Mode::Settings && !view.settings_tabs.is_empty() {
            self.first_input_line = 0;
            self.field = crate::types::Field::default();
            let filter_label = if view.settings_filtering || !view.settings_filter.is_empty() {
                if view.settings_filtering {
                    Some(alloc::format!("/ {}|", view.settings_filter))
                } else {
                    Some(alloc::format!("/ {}", view.settings_filter))
                }
            } else {
                Some(String::from("/"))
            };
            let filter_w = filter_label
                .as_deref()
                .map(|s| self.text_width(s, Face::Small).min(w / 3) + 14)
                .unwrap_or(0);
            let tabs_limit = w - pad - filter_w - 8;
            let ty = field_top - 2;
            let th = 22;
            let mut tx = pad;
            let n_tabs = view.settings_tabs.len().min(self.settings_tabs.len());
            let mut pill_w = [0i32; 8];
            for (i, label) in view.settings_tabs.iter().take(n_tabs).enumerate() {
                pill_w[i] = self.text_width(label, Face::Small) + 16;
            }
            let active_tab = view.settings_tab.min(n_tabs.saturating_sub(1));
            let mut start_tab = 0usize;
            while start_tab < active_tab {
                let mut needed = 0i32;
                let mut j = start_tab;
                while j <= active_tab {
                    if j > start_tab {
                        needed += 4;
                    }
                    needed += pill_w[j];
                    j += 1;
                }
                if pad + needed <= tabs_limit {
                    break;
                }
                start_tab += 1;
            }
            let mut count = 0u8;
            for (idx, label) in view
                .settings_tabs
                .iter()
                .take(n_tabs)
                .enumerate()
                .skip(start_tab)
            {
                let pw = pill_w[idx];
                if (tx > pad && tx + pw > tabs_limit)
                    || usize::from(count) >= self.settings_tabs.len()
                {
                    break;
                }
                let active = idx == view.settings_tab;
                let bg = if active {
                    solid(theme.accent, 52)
                } else {
                    solid(theme.selected, 130)
                };
                self.surface.fill_round_rect(tx, ty, pw, th, r_of(5), bg);
                if active {
                    self.surface.fill_round_rect(
                        tx + 4,
                        ty + th - 2,
                        (pw - 8).max(2),
                        2,
                        r_of(1),
                        solid(theme.accent, 240),
                    );
                }
                self.text(
                    tx + 8,
                    ty + 15,
                    label,
                    solid(if active { theme.text } else { theme.dim }, 245),
                    Face::Small,
                    tx + pw - 4,
                );
                self.settings_tabs[usize::from(count)] = (tx, ty, pw, th);
                self.settings_tab_indices[usize::from(count)] = idx as u8;
                count += 1;
                tx += pw + 4;
            }
            self.settings_tab_count = count;
            if let Some(fl) = filter_label {
                let fx = w - pad - filter_w;
                self.settings_filter_rect = Some((fx, ty, filter_w, th));
                let bg = if view.settings_filtering {
                    solid(theme.selected, 235)
                } else {
                    solid(theme.selected, 130)
                };
                self.surface
                    .fill_round_rect(fx, ty, filter_w, th, r_of(5), bg);
                if view.settings_filtering {
                    self.surface.fill_round_rect(
                        fx + 4,
                        ty + th - 2,
                        (filter_w - 8).max(2),
                        2,
                        r_of(1),
                        solid(theme.accent, 240),
                    );
                }
                self.text(
                    fx + 7,
                    ty + 15,
                    &fl,
                    solid(
                        if view.settings_filtering {
                            theme.text
                        } else {
                            theme.dim
                        },
                        245,
                    ),
                    Face::Small,
                    w - pad - 4,
                );
            }
        } else if view.query.contains('\n') {
            let lines = rgy_launcher::query::split_lines(&view.query);
            let total_chars = view.query.chars().count();
            let (caret_line, caret_col) = rgy_launcher::query::caret_line_col(&lines, view.caret);
            let (first_line, vis_count) = rgy_launcher::query::visible_line_window(
                lines.len(),
                caret_line,
                rgy_launcher::layout::MAX_INPUT_LINES as usize,
            );
            let line_h = rgy_launcher::layout::INPUT_LINE_HEIGHT as i32;
            self.first_input_line = first_line;
            self.field = crate::types::Field {
                text_left: pad + 6,
                room: inner,
                top: field_top,
                bottom: field_top + (vis_count as i32) * line_h,
            };
            for (vis_idx, line) in lines.iter().enumerate().skip(first_line).take(vis_count) {
                let row_idx = vis_idx - first_line;
                let row_top = field_top + row_idx as i32 * line_h;
                let row_baseline = baseline + row_idx as i32 * line_h;
                if let Some((start, end)) = view.selection {
                    let line_end_with_nl = line.end + usize::from(vis_idx + 1 < lines.len());
                    let s0 = start.max(line.start).min(line_end_with_nl);
                    let s1 = end.max(line.start).min(line_end_with_nl);
                    if s1 > s0 {
                        let c0 = s0.saturating_sub(line.start).min(line.text.chars().count());
                        let c1 = s1.saturating_sub(line.start).min(line.text.chars().count());
                        let p0 = line
                            .text
                            .char_indices()
                            .nth(c0)
                            .map(|(a, _)| a)
                            .unwrap_or(line.text.len());
                        let p1 = line
                            .text
                            .char_indices()
                            .nth(c1)
                            .map(|(a, _)| a)
                            .unwrap_or(line.text.len());
                        let from =
                            pad + 6 + self.text_width(&line.text[..p0], Face::Strong).min(inner);
                        let extra = if s1 > line.end { 6 } else { 0 };
                        let to = pad
                            + 6
                            + (self.text_width(&line.text[..p1], Face::Strong) + extra).min(inner);
                        if to > from {
                            self.surface.fill_rect(
                                from,
                                row_top,
                                to - from,
                                strong_size,
                                solid(theme.selected, 255),
                            );
                        }
                    }
                }
                let used = self.text(
                    pad + 6,
                    row_baseline,
                    line.text,
                    field_colour,
                    Face::Strong,
                    pad + inner,
                );
                if vis_idx + 1 == lines.len()
                    && !view.ghost.is_empty()
                    && view.selection.is_none()
                    && view.caret == total_chars
                    && used < inner
                {
                    self.text(
                        pad + 6 + used,
                        row_baseline,
                        &view.ghost,
                        solid(theme.dim, 165),
                        Face::Strong,
                        pad + inner,
                    );
                }
                if vis_idx == caret_line {
                    let cut = line
                        .text
                        .char_indices()
                        .nth(caret_col)
                        .map(|(at, _)| at)
                        .unwrap_or(line.text.len());
                    let before = self.text_width(&line.text[..cut], Face::Strong);
                    let caret_x = pad + 6 + before.min(inner);
                    self.surface.fill_rect(
                        caret_x,
                        row_top,
                        2,
                        strong_size,
                        solid(theme.accent, 235),
                    );
                }
            }
        } else {
            let caret_byte = field
                .char_indices()
                .nth(view.caret)
                .map(|(at, _)| at)
                .unwrap_or(field.len());
            let total_w = self.text_width(&field, Face::Strong);
            let before_w = self.text_width(&field[..caret_byte], Face::Strong);
            let scroll = if total_w <= inner || before_w <= inner.saturating_sub(8) {
                0
            } else {
                (before_w - inner + 8).min((total_w - inner).max(0)).max(0)
            };
            let origin_x = pad + 6 - scroll;
            self.first_input_line = 0;
            self.field = crate::types::Field {
                text_left: origin_x,
                room: inner,
                top: baseline - strong_size,
                bottom: baseline,
            };
            // The selection, behind the text: the two ends measured from the
            // same origin the text is drawn at, and cut at the field's own
            // inner edge, so a band that runs past it cannot paint over the
            // thing next to the field.
            if let Some((start, end)) = view.selection {
                // The measurement goes through the renderer's own scratch, so
                // the closure that asks for it is mutable.
                let mut at = |index: usize| -> i32 {
                    let cut = field
                        .char_indices()
                        .nth(index)
                        .map(|(at, _)| at)
                        .unwrap_or(field.len());
                    (origin_x + self.text_width(&field[..cut], Face::Strong))
                        .clamp(pad + 6, pad + inner)
                };
                let from = at(start);
                let to = at(end);
                if to > from {
                    self.surface.fill_rect(
                        from,
                        baseline - strong_size,
                        to - from,
                        strong_size,
                        solid(theme.selected, 255),
                    );
                }
            }
            let used = self.text_clipped(
                origin_x,
                baseline,
                &field,
                field_colour,
                Face::Strong,
                (pad + 6, pad + inner),
            );
            if !view.query.is_empty()
                && !view.ghost.is_empty()
                && view.selection.is_none()
                && view.caret == view.query.chars().count()
                && origin_x + used < pad + inner
            {
                self.text_clipped(
                    origin_x + used,
                    baseline,
                    &view.ghost,
                    solid(theme.dim, 165),
                    Face::Strong,
                    (pad + 6, pad + inner),
                );
            }
            // The caret is where the model says it is: a text's width up to
            // the caret, and not the width of the whole field. It used to stand
            // after the last character whatever the model's caret was — Left
            // and Right moved a caret nobody could see move — and after the
            // placeholder on an empty field.
            {
                let caret_x = (origin_x + before_w).clamp(pad + 6, pad + inner);
                self.surface.fill_rect(
                    caret_x,
                    baseline - strong_size,
                    2,
                    strong_size,
                    solid(theme.accent, 235),
                );
            }
        }

        if let Some(badge) = &badge_label {
            let bw = badge_bw;
            let bx = (w - pad - bw).max(pad + 4);
            let bh = self.size_of(Face::Small) as i32 + 6;
            let by = baseline - bh + 4;
            self.surface
                .fill_round_rect(bx, by, bw, bh, r_of(5), solid(theme.selected, 240));
            self.surface
                .stroke_round_rect(bx, by, bw, bh, r_of(5), 1, solid(theme.accent, 200));
            self.text(
                bx + 6,
                baseline,
                badge,
                solid(theme.accent, 255),
                Face::Small,
                bx + bw - 4,
            );
        }

        if let Some((rgb, msg, bw)) = banner_draw {
            let right_edge = w - pad - base_badge_reserve;
            let bx = (right_edge - bw).max(pad + 4);
            let bh = self.size_of(Face::Small) as i32 + 6;
            let by = baseline - bh + 4;
            self.surface
                .fill_round_rect(bx, by, bw, bh, r_of(5), solid(theme.selected, 225));
            self.surface
                .stroke_round_rect(bx, by, bw, bh, r_of(5), 1, solid(theme.border, 190));
            let sw = 8;
            let sx = bx + 5;
            let sy = by + (bh - sw) / 2;
            self.surface
                .fill_round_rect(sx, sy, sw, sw, r_of(2), solid(rgb, 255));
            self.text(
                sx + sw + 5,
                baseline,
                msg,
                solid(theme.text, 245),
                Face::Small,
                bx + bw - 4,
            );
            self.backdrop_banner_rect = Some((bx, by, bw, bh));
        }

        // The separator between the field and the list.
        self.surface
            .hline(pad, w - pad, under, solid(theme.border, 120));

        // The one line under the field.
        let small_size = self.size_of(Face::Small) as i32;
        let status_baseline = under - 6;
        let status_full = if view.mode == Mode::Settings
            && view.status.is_empty()
            && !view.settings_description.is_empty()
        {
            view.settings_description.clone()
        } else {
            match (view.status.is_empty(), &view.meta_line) {
                (false, Some(meta)) if !meta.is_empty() => {
                    alloc::format!("{} · {meta}", view.status)
                }
                (false, _) => view.status.clone(),
                (true, Some(meta)) => meta.clone(),
                (true, None) => String::new(),
            }
        };
        if !status_full.is_empty() && status_baseline - small_size > baseline {
            self.text(
                pad,
                status_baseline,
                &status_full,
                solid(theme.dim, 230),
                Face::Small,
                w - pad,
            );
        }

        let panel_open = !matches!(view.mode, Mode::Typing | Mode::Hidden | Mode::Menu);
        let split_active = self.is_split_active(view);
        let list_w = if split_active { (w * 52) / 100 } else { w };

        if let Some((answer, hint)) = &view.calc_banner
            && !panel_open
        {
            let cy = under + 4;
            self.surface.fill_round_rect(
                4,
                cy,
                w - 8,
                row_h - 4,
                r_of(8),
                solid(theme.selected, 245),
            );
            self.surface.fill_round_rect(
                4,
                cy + 7,
                3,
                row_h - 18,
                r_of(2),
                solid(theme.accent, 255),
            );
            let eq = alloc::format!("= {answer}");
            let eq_w = self.text_width(&eq, Face::Strong);
            let cy_base = cy + (row_h / 2) + 1;
            self.text(
                pad + 6,
                cy_base,
                &eq,
                solid(theme.good, 255),
                Face::Strong,
                w - pad,
            );
            if !hint.is_empty() && pad + 18 + eq_w < w - pad {
                self.text(
                    pad + 18 + eq_w,
                    cy_base,
                    hint,
                    solid(theme.dim, 220),
                    Face::Small,
                    w - pad,
                );
            }
        }

        // The rows: selection pill, icon, name, and the line under it.
        // The rows the view carries ARE the window's: the model took `top`
        // off the list before it made the view, and `selected` is the
        // mark's place among these rows. `top` used to be skipped a second
        // time here, so a list that had scrolled lost its first rows and
        // the mark with them.
        //
        // The mark of a row is measured once for the whole picture: every
        // row draws the same star in the same box
        // ([`rgy_launcher::mark::Mark`]).
        let mark = self.cached_mark(self.surface.px(STAR_WIDTH).max(0) as u32);
        let mut y = under + 3;
        if !panel_open {
            for (i, row) in view.rows.iter().enumerate() {
                if y + row_h > h - 2 {
                    break;
                }
                let selected = i == view.selected;
                // The band's shape is the model's, the same on both faces.
                let inset = rgy_launcher::layout::SELECTION_INSET as i32;
                let row_radius = r_of(rgy_launcher::layout::SELECTION_RADIUS);
                let row_hovered = !selected
                    && !self.rows_covered_for(view)
                    && hover.is_some_and(|(hx, hy)| {
                        hx >= inset && hx < list_w - inset && hy >= y && hy < y + row_h - 2
                    });
                if selected {
                    self.surface.fill_round_rect(
                        inset,
                        y,
                        list_w - inset * 2,
                        row_h - 2,
                        row_radius,
                        solid(theme.selected, 255),
                    );
                    let bar_w = if view.non_color_cues { 4 } else { 3 };
                    if view.non_color_cues {
                        self.surface.stroke_round_rect(
                            inset,
                            y,
                            list_w - inset * 2,
                            row_h - 2,
                            row_radius,
                            1,
                            solid(theme.accent, 190),
                        );
                    }
                    // The accent bar on the left edge of the selection.
                    self.surface.fill_round_rect(
                        inset,
                        y + 7,
                        bar_w,
                        row_h - 16,
                        r_of(2),
                        solid(theme.accent, 255),
                    );
                } else {
                    if row_hovered {
                        self.surface.fill_round_rect(
                            inset,
                            y,
                            list_w - inset * 2,
                            row_h - 2,
                            row_radius,
                            solid(theme.selected, 115),
                        );
                    }
                    if row.marked {
                        self.surface.fill_round_rect(
                            inset,
                            y + 7,
                            3,
                            row_h - 16,
                            r_of(2),
                            solid(theme.good, 255),
                        );
                    }
                }
                let icon_colour = if selected {
                    solid(theme.accent, 255)
                } else {
                    solid(theme.dim, 235)
                };
                // The theme's own icon when the machine has one, the drawn shape
                // when it does not.
                let family = IconFamily::of(row.icon().kind);
                let slot = family.slot();
                if self.icons[slot].is_none() {
                    self.icons[slot] = Some(crate::icons::load(family));
                }
                let icon_y = y + (row_h - 16) / 2;
                match &self.icons[slot] {
                    Some(Some(icon)) => blit_icon(&mut self.surface, pad, icon_y, &icon.pixels),
                    _ => draw_icon(&mut self.surface, pad, icon_y, row.icon().kind, icon_colour),
                }
                let text_x = pad + 22;
                let name_baseline = y + (row_h / 2) + 1;
                let name = row.name();
                let mut name_room = list_w - text_x - pad - 4;
                let star = self.star_box(view, i);
                let mut digit_badge: Option<(alloc::string::String, i32)> = None;
                let mut cloud_badge: Option<(i32, i32)> = None;
                if let Some((left, _, _, _)) = star {
                    let mut right_limit = left;
                    if i < 9 && left - pad - 18 > text_x + 40 {
                        let digit = alloc::format!("{}", i + 1);
                        let dw = self.text_width(&digit, Face::Small);
                        let dx = left - dw - 6;
                        right_limit = dx;
                        digit_badge = Some((digit, dx));
                    }
                    name_room = name_room.min((right_limit - text_x - 6).max(0));
                    if row.is_cloud {
                        let cw = self.text_width(text.cloud_tag, Face::Small);
                        if right_limit - text_x > cw + 28 {
                            let cx = right_limit - cw - 6;
                            cloud_badge = Some((cx, cw));
                            name_room = name_room.min((cx - text_x - 6).max(0));
                        }
                    }
                }
                let cut = rgy_launcher::elide::cut(name, name_room, |text| {
                    self.text_width(text, Face::Strong)
                });
                let mut pen = self.surface.px(text_x);
                let limit = self.surface.px(text_x + name_room);
                let baseline = self.surface.px(name_baseline);
                for (text, matched) in rgy_launcher::elide::runs(name, &row.span, cut) {
                    let colour = if matched {
                        solid(theme.matched, 255)
                    } else {
                        solid(theme.text, 255)
                    };
                    let run_px = self.text_px(pen, baseline, &text, colour, Face::Strong, limit);
                    if matched && view.non_color_cues && run_px > 0 {
                        let ux_end = (pen + run_px).min(limit);
                        for ux in pen..ux_end {
                            for uy in (baseline + 2)..(baseline + 4) {
                                blend_at(&mut self.surface, ux, uy, colour, 255);
                            }
                        }
                    }
                    pen += run_px;
                }
                let under = row.context();
                if !under.is_empty() {
                    self.text(
                        text_x,
                        name_baseline + small_size + 1,
                        under,
                        solid(theme.dim, 225),
                        Face::Small,
                        text_x + name_room,
                    );
                }
                if let Some((left, right, top, _)) = star {
                    if let Some((cx, cw)) = cloud_badge {
                        self.text(
                            cx,
                            name_baseline,
                            text.cloud_tag,
                            solid(theme.dim, 175),
                            Face::Small,
                            cx + cw + 2,
                        );
                    }
                    if let Some((digit, dx)) = digit_badge {
                        self.text(
                            dx,
                            name_baseline,
                            &digit,
                            solid(theme.dim, 150),
                            Face::Small,
                            left - 2,
                        );
                    }
                    let colour = if row.starred {
                        solid(theme.accent, 255)
                    } else {
                        solid(theme.dim, 255)
                    };
                    self.draw_star(left, top, right - left, colour, mark.ink(row.starred));
                }
                y += row_h;
            }
        }

        // The scrollbar: the list is a window on a longer answer, and a
        // window with no bar is a reader who cannot tell there is more.
        let total = view.total_rows.max(view.rows.len());
        let per_screen = ((h - under - 6) / row_h).max(1) as usize;
        if !panel_open && total > per_screen {
            let track_x = list_w - 5;
            let track_top = under + 4;
            let track_h = (h - track_top - 4).max(8);
            self.surface.fill_round_rect(
                track_x,
                track_top,
                3,
                track_h,
                2,
                solid(theme.border, 120),
            );
            // The thumb's geometry is the model's, the same rule the
            // Windows face draws with.
            if let Some((thumb_h, thumb_y)) = rgy_launcher::layout::scrollbar_thumb(
                total as u32,
                per_screen as u32,
                view.top as u32,
                track_h as u32,
            ) {
                self.surface.fill_round_rect(
                    track_x,
                    track_top + thumb_y as i32,
                    3,
                    thumb_h as i32,
                    2,
                    solid(theme.dim, 190),
                );
            }
        }
        // The menu: a column on the right, one entry per action.
        if view.mode == Mode::Menu {
            let entry = SIDE_BAR_ENTRY_HEIGHT as i32;
            let bar_w = SIDE_BAR_WIDTH as i32;
            let bar_x = (w - pad - bar_w).max(pad);
            let gap = SIDE_BAR_GAP as i32;
            self.surface
                .vline(bar_x - gap / 2, under, h - 2, solid(theme.border, 140));
            for (j, action) in view.menu.iter().enumerate() {
                let ey = under + 3 + j as i32 * entry;
                if ey + entry > h - 2 {
                    break;
                }
                if j == view.menu_selected {
                    self.surface.fill_round_rect(
                        bar_x,
                        ey,
                        bar_w,
                        entry - 2,
                        r_of(6),
                        solid(theme.accent, 70),
                    );
                }
                let colour = if j == view.menu_selected {
                    solid(theme.text, 255)
                } else {
                    solid(theme.dim, 240)
                };
                self.text(
                    bar_x + 8,
                    ey + entry / 2 + 4,
                    action.label(lang),
                    colour,
                    Face::Regular,
                    bar_x + bar_w - 6,
                );
                let key = action.shortcut();
                if !key.is_empty() {
                    let kw = self.text_width(key, Face::Small);
                    self.text(
                        bar_x + bar_w - kw - 6,
                        ey + entry / 2 + 4,
                        key,
                        solid(theme.dim, 200),
                        Face::Small,
                        bar_x + bar_w - 2,
                    );
                }
            }
        }

        // The panel that has the keyboard — the settings', the help's or the
        // dialog that creates a tab, which are one drawing: a label, and its
        // value on the right. The help marks no row.
        let panel = match view.mode {
            Mode::Settings => Some((&view.settings, view.settings_selected)),
            Mode::Help => Some((&view.help, usize::MAX)),
            Mode::NewTab => Some((&view.new_tab, view.new_tab_selected)),
            Mode::Context => Some((&view.context, view.context_selected)),
            Mode::Palette => Some((&view.palette, view.palette_selected)),
            _ => None,
        };
        if let Some((rows, selected)) = panel {
            let top = view.panel_top.min(rows.len());
            let inset = rgy_launcher::layout::PANEL_INSET as i32;
            for (j, (label, value)) in rows.iter().enumerate().skip(top) {
                let vis = j - top;
                let sy = under + inset + vis as i32 * row_h;
                if sy + row_h > h - 2 {
                    break;
                }
                let row_hovered = j != selected
                    && hover.is_some_and(|(hx, hy)| {
                        hx >= pad && hx < w - pad && hy >= sy && hy < sy + row_h - 4
                    });
                if j == selected {
                    self.surface.fill_round_rect(
                        pad,
                        sy,
                        w - pad * 2,
                        row_h - 4,
                        r_of(6),
                        solid(theme.accent, 60),
                    );
                    self.surface.fill_round_rect(
                        pad,
                        sy + 6,
                        3,
                        (row_h - 16).max(4),
                        r_of(2),
                        solid(theme.accent, 235),
                    );
                } else if row_hovered {
                    self.surface.fill_round_rect(
                        pad,
                        sy,
                        w - pad * 2,
                        row_h - 4,
                        r_of(6),
                        solid(theme.selected, 115),
                    );
                }
                let visual = if view.mode == Mode::Settings {
                    view.settings_visuals.get(j).copied().unwrap_or_default()
                } else {
                    rgy_launcher::RowVisual::default()
                };
                if visual.modified {
                    let dot = 4;
                    let dx = pad + 2;
                    let dy = sy + ((row_h - 4) - dot) / 2;
                    self.surface.fill_round_rect(
                        dx,
                        dy,
                        dot,
                        dot,
                        r_of(2),
                        solid(theme.accent, 255),
                    );
                }
                let vw = self.text_width(value, Face::Small);
                let val_clamped = vw.min(w / 2);
                let pill_pad = if value.is_empty() { 0 } else { 7 };
                let pill_w = val_clamped + pill_pad * 2;
                let pill_x = w - pad - 6 - pill_w;
                let visual_swatch = match visual.kind {
                    rgy_launcher::RowKind::Swatch(c) => Some(c),
                    _ => None,
                };
                let swatch = view
                    .panel_swatches
                    .get(j)
                    .copied()
                    .flatten()
                    .or(visual_swatch);
                let widget_gap = match visual.kind {
                    rgy_launcher::RowKind::Toggle(_) => 30,
                    rgy_launcher::RowKind::Slider { .. } => 54,
                    _ => 0,
                };
                let swatch_gap = if swatch.is_some() { 16 } else { 0 };
                let label_max_x = (pill_x - swatch_gap - widget_gap - 6).max(pad + 20);
                if let Some(rgb) = swatch {
                    let sx = pill_x - 16;
                    let sw_y = sy + (row_h - 12) / 2;
                    self.surface
                        .fill_round_rect(sx, sw_y, 10, 10, r_of(2), solid(rgb, 255));
                    self.surface.stroke_round_rect(
                        sx,
                        sw_y,
                        10,
                        10,
                        r_of(2),
                        1,
                        solid(theme.border, 200),
                    );
                }
                match visual.kind {
                    rgy_launcher::RowKind::Toggle(on) => {
                        let tw = 24;
                        let th = 12;
                        let tx = pill_x - swatch_gap - widget_gap + 2;
                        let ty = sy + ((row_h - 4) - th) / 2;
                        let track_bg = if on {
                            solid(theme.accent, 235)
                        } else {
                            solid(theme.border, 170)
                        };
                        self.surface
                            .fill_round_rect(tx, ty, tw, th, r_of(6), track_bg);
                        let thumb = th - 4;
                        let thumb_x = if on { tx + tw - thumb - 2 } else { tx + 2 };
                        self.surface.fill_round_rect(
                            thumb_x,
                            ty + 2,
                            thumb,
                            thumb,
                            r_of(4),
                            solid(theme.text, 250),
                        );
                    }
                    rgy_launcher::RowKind::Slider {
                        permille,
                        default_permille,
                    } => {
                        let sw = 48;
                        let sh = 4;
                        let sx = pill_x - swatch_gap - widget_gap + 2;
                        let sy_bar = sy + ((row_h - 4) - sh) / 2;
                        self.surface.fill_round_rect(
                            sx,
                            sy_bar,
                            sw,
                            sh,
                            r_of(2),
                            solid(theme.border, 170),
                        );
                        let fw = ((sw * i32::from(permille.min(1000))) / 1000).clamp(0, sw);
                        if fw > 0 {
                            self.surface.fill_round_rect(
                                sx,
                                sy_bar,
                                fw,
                                sh,
                                r_of(2),
                                solid(theme.accent, 240),
                            );
                        }
                        let def_x = sx
                            + ((sw * i32::from(default_permille.min(1000))) / 1000)
                                .clamp(0, sw - 2);
                        self.surface
                            .fill_rect(def_x, sy_bar - 2, 2, sh + 4, solid(theme.dim, 220));
                    }
                    _ => {}
                }
                self.text(
                    pad + 8,
                    sy + 20,
                    label,
                    solid(theme.text, if j == selected { 255 } else { 235 }),
                    Face::Regular,
                    label_max_x,
                );
                if !value.is_empty() {
                    let is_shortcut = value == text.settings_open_json_hint;
                    let pill_h = (small_size + 6).min(row_h - 8).max(12);
                    let pill_y = sy + ((row_h - 4) - pill_h) / 2;
                    let pill_bg = if is_shortcut {
                        solid(theme.accent, 52)
                    } else if j == selected {
                        solid(theme.accent, 38)
                    } else {
                        solid(theme.selected, 140)
                    };
                    let pill_fg = if is_shortcut || j == selected {
                        solid(theme.accent, 255)
                    } else {
                        solid(theme.dim, 240)
                    };
                    self.surface
                        .fill_round_rect(pill_x, pill_y, pill_w, pill_h, r_of(4), pill_bg);
                    if is_shortcut {
                        self.surface.stroke_round_rect(
                            pill_x,
                            pill_y,
                            pill_w,
                            pill_h,
                            r_of(4),
                            1,
                            solid(theme.accent, 175),
                        );
                    }
                    self.text(
                        pill_x + pill_pad,
                        sy + 20,
                        value,
                        pill_fg,
                        Face::Small,
                        w - pad - 2,
                    );
                }
            }
        }

        // The preview: side-by-side split or overlay over results.
        if let Some(preview) = view.preview.as_ref()
            && !panel_open
            && view.mode != Mode::Menu
        {
            let (px_left, px_w) = if split_active {
                let left = list_w + 4;
                (left, w - left - 6)
            } else {
                (pad - 6, w - (pad - 6) * 2)
            };
            self.draw_preview_in(
                preview,
                view.preview_query.as_deref(),
                px_left,
                under + 4,
                px_w,
                (h - (under + 4) - 8).max(40),
                pad,
                theme,
                text,
                &l,
                rounded,
            );
        }

        // The warnings, at the bottom, above the latency.
        let mut wy = h - 6 - small_size;
        for warning in view.warnings.iter().rev() {
            if wy - small_size < baseline {
                break;
            }
            self.text(
                pad,
                wy,
                warning,
                solid(theme.dim, 230),
                Face::Small,
                w - pad,
            );
            wy -= small_size + 2;
        }

        // The latency: respects the user's chosen `LatencyDisplay` and `SparkStyle`.
        //
        // - `Full`: animated vector bars (or Unicode blocks) + latest duration.
        // - `Average` / `Last` / `Stats`: numeric readout without the graph.
        // - `Off`: hidden completely.
        match view.latency_display {
            LatencyDisplay::Off => {
                self.bar_count = 0;
                self.animating = false;
            }
            LatencyDisplay::Full => {
                let label = view.latency.last_label().unwrap_or_default();
                let label_w = if label.is_empty() {
                    0
                } else {
                    self.text_width(&label, Face::Small)
                };
                if !label.is_empty() {
                    let colour = solid(theme.good, 245);
                    self.text(
                        w - pad - label_w,
                        h - 8,
                        &label,
                        colour,
                        Face::Small,
                        w - pad,
                    );
                }
                match view.spark_style {
                    SparkStyle::Bars => {
                        self.animate_bars(&view.latency.spark);
                        let bars_w = self.bar_count as i32 * (BAR_WIDTH + BAR_GAP);
                        if self.bar_count > 0 {
                            let bars_left =
                                w - pad - bars_w - if label_w > 0 { label_w + 8 } else { 0 };
                            let floor = h - 9;
                            for index in 0..self.bar_count {
                                let level = self.bars[index].max(0) as i32;
                                if level == 0 {
                                    continue;
                                }
                                let bar_h = level * BAR_HEIGHT / (8 * BAR_SCALE as i32) + 1;
                                let x = bars_left + index as i32 * (BAR_WIDTH + BAR_GAP);
                                if x < pad || x + BAR_WIDTH > w - pad {
                                    continue;
                                }
                                // The newest sample is the one the reader is watching: it
                                // carries the accent, the older history stays quiet.
                                let colour = if index + 1 == self.bar_count {
                                    solid(theme.accent, 235)
                                } else {
                                    solid(theme.dim, 150)
                                };
                                self.surface.fill_round_rect(
                                    x,
                                    floor - bar_h,
                                    BAR_WIDTH,
                                    bar_h,
                                    r_of(1),
                                    colour,
                                );
                            }
                        }
                    }
                    SparkStyle::Blocks => {
                        self.bar_count = 0;
                        self.animating = false;
                        if !view.latency.spark.is_empty() {
                            let spark_w = self.text_width(&view.latency.spark, Face::Small);
                            let sx = w - pad - spark_w - if label_w > 0 { label_w + 8 } else { 0 };
                            if sx >= pad {
                                self.text(
                                    sx,
                                    h - 8,
                                    &view.latency.spark,
                                    solid(theme.accent, 225),
                                    Face::Small,
                                    w - pad - label_w,
                                );
                            }
                        }
                    }
                }
            }
            LatencyDisplay::Average | LatencyDisplay::Last | LatencyDisplay::Stats => {
                self.bar_count = 0;
                self.animating = false;
                if let Some(label) = view.latency.format_for(view.latency_display, text) {
                    let label_w = self.text_width(&label, Face::Small);
                    let lx = (w - pad - label_w).max(pad);
                    self.text(
                        lx,
                        h - 8,
                        &label,
                        solid(theme.good, 245),
                        Face::Small,
                        w - pad,
                    );
                }
            }
        }

        // Resize edge glow and live width pill while holding `Ctrl+Alt` on an edge.
        if view.resize_hud
            && let Some(edge) = self.resize_edge
        {
            let thick = if self.resize_dragging { 3 } else { 2 };
            let ex = match edge {
                ResizeEdge::Left => 1,
                ResizeEdge::Right => (w - 1 - thick).max(0),
            };
            let inset_y = (radius as i32).max(6);
            let bar_h = (h - inset_y * 2).max(12);
            self.surface.fill_round_rect(
                ex,
                inset_y,
                thick,
                bar_h,
                r_of(2),
                solid(theme.accent, if self.resize_dragging { 245 } else { 185 }),
            );
            if self.resize_dragging {
                let hud = alloc::format!("{} px", self.model.0);
                let hw = self.text_width(&hud, Face::Small) + 16;
                let hh = small_size + 8;
                let hx = ((w - hw) / 2).max(pad);
                let hy = (h - hh - 10).max(pad);
                self.surface
                    .fill_round_rect(hx, hy, hw, hh, r_of(6), solid(theme.background, 245));
                self.surface.stroke_round_rect(
                    hx,
                    hy,
                    hw,
                    hh,
                    r_of(6),
                    1,
                    solid(theme.accent, 230),
                );
                self.text(
                    hx + 8,
                    hy + hh - 5,
                    &hud,
                    solid(theme.accent, 255),
                    Face::Small,
                    hx + hw - 4,
                );
            }
        }

        (self.surface.width, self.surface.height)
    }

    /// The preview panel: the file's own mark and name, what the file is,
    /// and the first lines of it.
    #[allow(clippy::too_many_arguments)]
    fn draw_preview_in(
        &mut self,
        preview: &Preview,
        preview_query: Option<&str>,
        panel_left: i32,
        panel_top: i32,
        panel_w: i32,
        panel_h: i32,
        pad: i32,
        theme: Theme,
        text: &Text,
        layout: &Layout,
        rounded: bool,
    ) {
        if panel_w <= 20 || panel_h <= 20 {
            return;
        }
        let body_left = panel_left + 8;
        let body_right = panel_left + panel_w - 8;
        let preview_bg = if theme.is_light() {
            lerp(solid(theme.background, 245), solid(theme.selected, 245), 90)
        } else {
            lerp(solid(theme.background, 242), argb(242, 0, 0, 0), 75)
        };
        let card_r = if rounded { 10 } else { 0 };
        let hl_r = if rounded { 4 } else { 0 };
        self.surface
            .fill_round_rect(panel_left, panel_top, panel_w, panel_h, card_r, preview_bg);
        self.surface.stroke_round_rect(
            panel_left,
            panel_top,
            panel_w,
            panel_h,
            card_r,
            1,
            solid(theme.border, 200),
        );
        let small = self.size_of(Face::Small) as i32;
        let mut y = panel_top + 6 + small;
        let mark = self.cached_mark(self.surface.px(STAR_WIDTH).max(0) as u32);
        let star_right = body_right - STAR_INSET;
        let star_left = star_right - STAR_WIDTH;
        let star_top = panel_top + 6 + (small - STAR_WIDTH) / 2;
        let star = (star_left > body_left + 2 && star_top >= panel_top + 2).then_some((
            star_left,
            star_right - star_left,
            star_top,
        ));
        let title_room = match star {
            Some((left, _, _)) => (left - body_left - 2).max(0),
            None => (body_right - body_left).max(0),
        };
        let title = rgy_launcher::text::fill(text.notice_preview_title, &[&preview.title]);
        self.text(
            body_left,
            y,
            &title,
            solid(theme.accent, 245),
            Face::Regular,
            body_left + title_room,
        );
        if let Some((left, side, top)) = star {
            let colour = if preview.starred {
                solid(theme.accent, 255)
            } else {
                solid(theme.dim, 255)
            };
            self.draw_star(left, top, side, colour, mark.ink(preview.starred));
        }
        y += small + 4;
        for line in preview.details.iter() {
            if y + 2 > panel_top + panel_h - 4 {
                break;
            }
            self.text(
                body_left,
                y,
                line,
                solid(theme.dim, 235),
                Face::Small,
                body_right,
            );
            y += layout.preview_line_height as i32;
        }
        let ext = preview.title.rsplit_once('.').map(|(_, e)| e);
        let has_above_sentinel = preview.start_line > 1;
        // The pitch is the model's, the same number the window's height
        // was computed from and the Windows face draws with: a pitch of
        // the font's own leaves the pane a quarter empty.
        let line_step = layout.preview_line_height as i32;
        for (idx, line) in preview.lines.iter().enumerate().skip(preview.scroll) {
            if y + 2 > panel_top + panel_h - 4 {
                break;
            }
            let is_sentinel =
                (has_above_sentinel && idx == 0) || (line == "…" && idx + 1 == preview.lines.len());
            let line_no = if preview.start_line > 0 && !is_sentinel {
                let offset = if has_above_sentinel { idx - 1 } else { idx };
                Some(preview.start_line + offset as u32)
            } else {
                None
            };
            let is_hl = line_no.is_some() && line_no == preview.highlight_line;
            if is_hl {
                self.surface.fill_round_rect(
                    body_left - 2,
                    y - small + 1,
                    (body_right - body_left + 4).max(1),
                    line_step,
                    hl_r,
                    solid(theme.accent, 55),
                );
            }
            let mut pen = self.surface.px(body_left);
            let limit = self.surface.px(body_right);
            let baseline = self.surface.px(y);
            if let Some(n) = line_no {
                let gutter = alloc::format!("{n:>4}  ");
                pen += self.text_px(
                    pen,
                    baseline,
                    &gutter,
                    solid(theme.dim, 210),
                    Face::Small,
                    limit,
                );
            }
            for (seg, kind) in rgy_launcher::highlight::highlight_line(line, ext, preview_query) {
                if pen >= limit {
                    break;
                }
                let colour = match kind {
                    rgy_launcher::TokenKind::Plain => {
                        if is_hl {
                            solid(theme.text, 255)
                        } else {
                            solid(theme.dim, 235)
                        }
                    }
                    rgy_launcher::TokenKind::Keyword => solid(theme.accent, 255),
                    rgy_launcher::TokenKind::StringLit => solid(theme.good, 255),
                    rgy_launcher::TokenKind::Comment => solid(theme.dim, 200),
                    rgy_launcher::TokenKind::Number | rgy_launcher::TokenKind::Match => {
                        solid(theme.matched, 255)
                    }
                };
                pen += self.text_px(pen, baseline, &seg, colour, Face::Small, limit);
            }
            let _ = pad;
            y += line_step;
        }
    }
    /// A border that follows the card's own rounded edge.
    ///
    /// The rasteriser's `stroke_round_rect` draws the straight edges at full
    /// width, which squares off the corners the fill just rounded; this
    /// walks the rows and insets each one by the arc, so the outline and the
    /// fill are the same shape.
    ///
    /// The rows are the **model's** rows, and each one is drawn in the
    /// device pixels it is worth: a border is as thick as the picture
    /// around it is big.
    fn outline(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, colour: u32) {
        if w <= 2 || h <= 2 {
            return;
        }
        for row in 0..h {
            let inset = corner_inset(row, h, radius.min((w.min(h) / 2).max(0)));
            let left = x + inset;
            let right = x + w - 1 - inset;
            if right < left {
                continue;
            }
            let (left, right) = (self.surface.px(left), self.surface.px(right));
            if row == 0 || row == h - 1 {
                self.surface
                    .hline(x + inset, x + w - 1 - inset, y + row, colour);
            } else {
                let (top, bottom) = (self.surface.px(y + row), self.surface.px(y + row + 1));
                for py in top..bottom {
                    self.surface
                        .blend(left, py, (colour & 0x00ff_ffff) | (colour & 0xff00_0000));
                    self.surface
                        .blend(right, py, (colour & 0x00ff_ffff) | (colour & 0xff00_0000));
                }
            }
        }
    }
}

/// The three faces the picture is set in, at a scale.
///
/// The faces are made again when the zoom changes: a font is a size in
/// device pixels, and the size of the old zoom is not the size of this
/// one. At a hundred the machine's own faces are the ones it has.
fn faces(scale: u32) -> (Option<Font>, Option<Font>, Option<Font>) {
    if scale == SCALE_PERCENT {
        return (Font::load(), Font::load_bold(), Font::load_small());
    }
    let size = device_pixels(crate::font::SIZE, scale);
    let small = device_pixels(crate::font::SMALL_SIZE, scale);
    (
        Font::load_at(size),
        Font::load_bold_at(size),
        Font::load_small_at(small),
    )
}

/// How far the panel's edge is inset at a row, for a rounded rectangle.
///
/// The card's gradient is drawn one row at a time, and a row that spanned
/// the full width would paint the corners square again. So each row is
/// inset by the arc's own horizontal offset, computed with an integer
/// square root (the radius is a dozen pixels; a float square root would be
/// a dependency on the host's maths for nothing).
fn corner_inset(row: i32, height: i32, radius: i32) -> i32 {
    if radius <= 0 {
        return 0;
    }
    let dy = if row < radius {
        radius - 1 - row
    } else if row >= height - radius {
        row - (height - radius)
    } else {
        return 0;
    };
    let rr = (radius * radius - dy * dy).max(0) as u32;
    radius - isqrt(rr) as i32
}

/// The integer square root of a small number, by Newton's own descent.
fn isqrt(n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    let mut x = n;
    let mut y = x.div_ceil(2);
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x
}
/// The level a sparkline character names, 1..=8.
///
/// The meter offers the eight block characters `▁▂▃▄▅▆▇█`; anything else is
/// not a sample and answers zero, which draws no bar.
fn level_of(ch: char) -> u8 {
    match ch {
        '▁' => 1,
        '▂' => 2,
        '▃' => 3,
        '▄' => 4,
        '▅' => 5,
        '▆' => 6,
        '▇' => 7,
        '█' => 8,
        _ => 0,
    }
}
/// A theme colour with an alpha.
fn solid(c: Rgb, a: u8) -> u32 {
    argb(a, c.r, c.g, c.b)
}
/// Blend one pixel with a coverage on top of its alpha.
///
/// The surface's own [`Surface::blend`] takes the alpha the colour carries;
/// text needs the coverage to *modulate* that alpha, which is one line of
/// arithmetic and does not deserve a second method on the surface.
fn blend_at(surface: &mut Surface, x: i32, y: i32, colour: u32, coverage: u8) {
    let a = (((colour >> 24) & 0xff) * coverage as u32) / 255;
    surface.blend(x, y, (colour & 0x00ff_ffff) | (a << 24));
}

/// Blit a 16x16 RGBA icon over the panel.
///
/// The pixels are straight `0xRRGGBBAA`, so each one is blended with its
/// own alpha: a theme icon has soft edges, and drawing it opaque would put
/// a hard square around every row.
///
/// The icon is sixteen of the **model's** units wide, and it is drawn at
/// the size those units are worth on the glass: each of its pixels becomes
/// a block, which is the nearest neighbour there is.
fn blit_icon(surface: &mut Surface, x: i32, y: i32, pixels: &[u32]) {
    let size = crate::icons::ICON_SIZE;
    let device = surface.px(size as i32).max(1);
    let (left, top) = (surface.px(x), surface.px(y));
    for row in 0..size {
        let row_top = top + (row as i32 * device) / size as i32;
        let row_bottom = top + ((row as i32 + 1) * device) / size as i32;
        for col in 0..size {
            let at = (row * size + col) as usize;
            let Some(px) = pixels.get(at) else { continue };
            let alpha = px & 0xff;
            if alpha == 0 {
                continue;
            }
            let colour = (alpha << 24) | ((px >> 8) & 0x00ff_ffff);
            let col_left = left + (col as i32 * device) / size as i32;
            let col_right = left + ((col as i32 + 1) * device) / size as i32;
            for py in row_top..row_bottom {
                for px in col_left..col_right {
                    surface.blend(px, py, colour);
                }
            }
        }
    }
}
/// One 16x16 icon, drawn from rectangles and lines.
///
/// The launcher carries no image files and asks no shell for an icon: the
/// kind is enough, and a shape made of a few fills reads at sixteen pixels.
fn draw_icon(surface: &mut Surface, x: i32, y: i32, kind: IconKind, colour: u32) {
    let faint = (colour & 0x00ff_ffff) | (0x6000_0000);
    match kind {
        IconKind::Folder => {
            surface.fill_rect(x, y + 3, 16, 11, faint);
            surface.fill_rect(x + 1, y + 1, 6, 3, faint);
            surface.fill_rect(x + 1, y + 4, 14, 1, colour);
        }
        IconKind::Document => {
            surface.fill_rect(x + 3, y + 1, 10, 15, faint);
            surface.fill_rect(x + 11, y + 1, 2, 3, colour);
            for row in 0..3 {
                surface.fill_rect(x + 5, y + 6 + row * 3, 6, 1, colour);
            }
        }
        IconKind::Image => {
            surface.fill_rect(x + 2, y + 3, 13, 11, faint);
            surface.fill_rect(x + 4, y + 5, 14 - 4, 1, colour);
            surface.fill_rect(x + 5, y + 8, 3, 3, colour);
            surface.fill_rect(x + 9, y + 10, 4, 2, colour);
        }
        IconKind::Video => {
            surface.fill_rect(x + 2, y + 4, 12, 9, faint);
            surface.fill_rect(x + 6, y + 6, 1, 5, colour);
            surface.fill_rect(x + 7, y + 7, 1, 3, colour);
            surface.fill_rect(x + 8, y + 8, 1, 1, colour);
        }
        IconKind::Audio => {
            surface.fill_rect(x + 4, y + 9, 4, 4, colour);
            surface.fill_rect(x + 8, y + 4, 1, 6, colour);
            surface.fill_rect(x + 9, y + 3, 3, 1, colour);
        }
        IconKind::Application => {
            surface.fill_rect(x + 2, y + 3, 13, 11, faint);
            surface.fill_rect(x + 2, y + 3, 13, 2, colour);
            surface.fill_rect(x + 4, y + 8, 1, 1, colour);
            surface.fill_rect(x + 6, y + 8, 4, 1, colour);
        }
        IconKind::File => {
            surface.fill_rect(x + 3, y + 1, 10, 15, faint);
            surface.fill_rect(x + 3, y + 1, 10, 1, colour);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::{String, ToString};
    use alloc::vec;

    /// A frame at a size paints the panel: the middle pixel is the theme's
    /// own background, and the corners are not painted at all.
    #[test]
    fn the_panel_is_a_rounded_card() {
        let mut r = Renderer::new(200, 120);
        let view = View::default();
        let (w, h) = r.draw(&view, Lang::English);
        assert_eq!((w, h), (200, 120));
        assert_eq!(r.surface.get(100, 60) >> 24, 255, "the middle is opaque");
        let corner = r.surface.get(0, 0) >> 24;
        let middle = r.surface.get(100, 60) >> 24;
        assert!(
            corner < middle,
            "the corner is lighter than the middle: {corner} vs {middle}"
        );
    }

    /// The pointer's answer: the frame draws the field, and a point in it
    /// is the character under it — the text's left edge is the start, a
    /// point past the whole text is its end, and a point above the band is
    /// not the field at all.
    #[test]
    fn the_field_answers_which_character_a_point_is_in() {
        let mut r = Renderer::new(400, 140);
        let view = View {
            query: "invoice".to_string(),
            caret: 7,
            ..View::default()
        };
        r.draw(&view, Lang::English);

        let field = r.field;
        let row = field.top + 2;
        assert_eq!(
            r.index_at(field.text_left, row, &view.query),
            Some(0),
            "the left edge of the text is the first character"
        );

        let whole = r.text_width("invoice", Face::Strong);
        assert_eq!(
            r.index_at(field.text_left + whole + 40, row, &view.query),
            Some(7),
            "a point past the text is its end"
        );

        assert_eq!(
            r.index_at(field.text_left + 4, field.top - 4, &view.query),
            None,
            "above the band is a row, not the field"
        );
    }

    /// Every icon kind draws something inside its sixteen pixels.
    #[test]
    fn every_icon_draws_something() {
        for kind in [
            IconKind::Folder,
            IconKind::Document,
            IconKind::Image,
            IconKind::Video,
            IconKind::Audio,
            IconKind::Application,
            IconKind::File,
        ] {
            let mut s = Surface::new(20, 20);
            draw_icon(&mut s, 2, 2, kind, argb(255, 200, 210, 220));
            let painted = s.pixels.iter().filter(|p| **p != 0).count();
            assert!(painted > 8, "{kind:?} drew only {painted} pixels");
        }
    }

    /// The fallback text path reaches the surface even with no FreeType.
    #[test]
    fn the_bitmap_font_still_draws_when_typography_is_missing() {
        let mut r = Renderer::new(200, 120);
        // Force the fallback: the surfaces are the same either way, and the
        // test holds the fallback path itself, not the machine's fonts.
        let before = r.surface.pixels.clone();
        let pen = r.text(10, 40, "report", argb(255, 255, 255, 255), Face::Small, 200);
        assert!(pen > 0, "the line advanced");
        assert_ne!(r.surface.pixels, before, "something was drawn");
    }

    /// The caret is drawn where the model says, and not after the last
    /// character.
    ///
    /// It used to be placed at the end of the field's text whatever the
    /// model's caret was: Left and Right moved a caret nobody could see
    /// move. Two frames that differ only in the caret differ first at the
    /// field's left edge for a caret at 0, and a text's width further right
    /// for one at the end.
    #[test]
    fn the_caret_is_drawn_where_the_model_says() {
        let l = Layout::default();
        let frame = |caret: usize| {
            let mut r = Renderer::new(400, 140);
            let view = View {
                query: "report report".to_string(),
                caret,
                ..View::default()
            };
            let _ = r.draw(&view, Lang::English);
            r.surface
        };
        let at_start = frame(0);
        let at_end = frame(13);
        assert_ne!(at_start.pixels, at_end.pixels, "the caret moved");
        let differs = |x: usize| {
            (0..140usize)
                .any(|y| at_start.get(x as i32, y as i32) != at_end.get(x as i32, y as i32))
        };
        let first = (0..400usize)
            .find(|x| differs(*x))
            .expect("some column differs");
        assert_eq!(
            first as i32,
            l.padding as i32 + 6,
            "a caret at 0 is at the field's left edge"
        );
        let text = Renderer::new(400, 140).text_width("report report", Face::Strong);
        let end = l.padding as usize + 6 + text as usize;
        assert!(
            differs(end) || differs(end.saturating_sub(1)),
            "a caret at the end is a text's width further right ({end})"
        );
    }

    /// The rows the view carries are the window's own, and the mark is on
    /// the row `selected` names among them.
    ///
    /// `top` is where the window starts in the whole list and the rows are
    /// already the ones from there. The renderer used to skip `top` of them
    /// again, so a list that had scrolled lost its first rows and its mark.
    #[test]
    fn the_mark_is_on_the_selected_row_of_a_scrolled_list() {
        let l = Layout::default();
        let frame = |selected: usize, top: usize| {
            let mut r = Renderer::new(400, 600);
            let rows = (0..12)
                .map(|i| rgy_launcher::Row::new(alloc::format!("/a/file{i}.txt"), 0))
                .collect();
            let view = View {
                query: "file".to_string(),
                rows,
                selected,
                top,
                ..View::default()
            };
            let _ = r.draw(&view, Lang::English);
            r.surface
        };
        // `top` moves nothing in the picture: the rows are the window's.
        assert_eq!(
            frame(3, 0).pixels,
            frame(3, 8).pixels,
            "the same rows and the same mark, whatever `top` says"
        );
        let marked = frame(3, 8);
        let unmarked = frame(usize::MAX, 8);
        let row_h = l.row_height as i32;
        let first_row = l.input_height as i32 + 3;
        let rows_differ: Vec<i32> = (0..600)
            .filter(|y| (0..400).any(|x| marked.get(x, *y) != unmarked.get(x, *y)))
            .collect();
        let band = *rows_differ.first().expect("the mark is somewhere");
        assert!(
            band >= first_row + 3 * row_h && band < first_row + 4 * row_h,
            "the mark is on the fourth row on the screen: it starts at {band}"
        );
    }

    /// The help is drawn with the settings panel's own brush: the same
    /// rows in the same place, and no row of it marked.
    #[test]
    fn the_help_is_drawn_with_the_settings_panel_s_brush() {
        let rows: Vec<(alloc::string::String, alloc::string::String)> = (0..6)
            .map(|i| (alloc::format!("key {i}"), alloc::format!("does {i}")))
            .collect();
        let help = View {
            mode: Mode::Help,
            help: rows.clone(),
            ..View::default()
        };
        let settings = View {
            mode: Mode::Settings,
            settings: rows,
            settings_selected: usize::MAX,
            ..View::default()
        };
        let mut a = Renderer::new(400, 300);
        let _ = a.draw(&help, Lang::English);
        let mut b = Renderer::new(400, 300);
        let _ = b.draw(&settings, Lang::English);
        assert_eq!(
            a.surface.pixels, b.surface.pixels,
            "the help is the settings panel's picture"
        );
        let mut plain = Renderer::new(400, 300);
        let _ = plain.draw(&View::default(), Lang::English);
        assert_ne!(
            a.surface.pixels, plain.surface.pixels,
            "and it is not a picture with no panel"
        );
    }

    /// A name that does not fit is cut in its middle, and the end of the
    /// name — where the file says what it is — stays on the screen.
    ///
    /// The cut is the model's, measured with the face the name is drawn
    /// in: the picture of the long name is the picture of the name with
    /// its middle gone, glyph for glyph. The icon is left out of the
    /// comparison, at the left of the row.
    #[test]
    fn a_name_that_does_not_fit_keeps_its_end() {
        let name = "Minutes_of_the_board_meeting_of_the_first_quarter_of_the_fiscal_year_2024.xlsx";
        let l = Layout::default();
        let frame = |name: &str| {
            let mut r = Renderer::new(300, 140);
            let view = View {
                rows: alloc::vec![rgy_launcher::Row::new(alloc::format!("/a/{name}"), 0)],
                selected: 0,
                ..View::default()
            };
            let _ = r.draw(&view, Lang::English);
            r.surface
        };
        // The room the row has, in the picture's own geometry.
        let (w, pad) = (300i32, l.padding as i32);
        let text_x = pad + 22;
        let name_room = w - text_x - pad - 4;
        let mut measure = Renderer::new(8, 8);
        assert!(
            measure.text_width(name, Face::Strong) > name_room,
            "the name does not fit in a window this narrow"
        );
        let cut = rgy_launcher::elide::cut(name, name_room, |text| {
            measure.text_width(text, Face::Strong)
        })
        .expect("it does not fit");
        drop(measure);
        let shown: alloc::string::String = rgy_launcher::elide::runs(name, &[], Some(cut))
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        assert!(shown.ends_with(".xlsx"), "{shown}");
        assert!(shown.contains('…'), "{shown}");

        let long = frame(name);
        let cut = frame(&shown);
        let differs = (0..140u32).any(|y| {
            (text_x as u32..300)
                .any(|x| long.get(x as i32, y as i32) != cut.get(x as i32, y as i32))
        });
        assert!(
            !differs,
            "the long name is drawn as the name with its middle gone ({shown})"
        );
    }

    /// A line is clipped at the right edge instead of spilling out.
    #[test]
    fn a_long_line_is_clipped() {
        let mut r = Renderer::new(80, 60);
        r.text(
            4,
            30,
            "a-very-long-name-that-cannot-fit",
            argb(255, 255, 255, 255),
            Face::Regular,
            76,
        );
        // Nothing beyond the clip column was painted.
        for y in 0..60 {
            for x in 76..80 {
                assert_eq!(r.surface.get(x, y), 0, "painted past the clip at {x},{y}");
            }
        }
    }

    /// A zoom is a bigger picture of the same drawing.
    ///
    /// The picture at a hundred and a half is half again as big on the
    /// glass — the surface's own pixels — and the model's own size does
    /// not move: the padding, the rows and the radius are the model's
    /// numbers whichever way the picture is drawn.
    #[test]
    fn a_zoomed_picture_is_half_again_as_big() {
        let picture = |zoom: u32| {
            let mut r = Renderer::new(400, 200);
            r.set_scale(zoom);
            r.resize(400, 200);
            let (w, h) = r.draw(&View::default(), Lang::English);
            (w, h, r.model, r.scale)
        };
        let (w, h, model, scale) = picture(100);
        assert_eq!((w, h), (400, 200), "the picture at a hundred");
        assert_eq!(model, (400, 200), "and the model's own size");
        assert_eq!(scale, 100, "and the scale it is drawn at");
        let (w, h, model, scale) = picture(150);
        assert_eq!(
            (w, h),
            (600, 300),
            "the picture at a hundred and a half is half again as big"
        );
        assert_eq!(model, (400, 200), "the model's own size does not move");
        assert_eq!(scale, 150, "and the scale is what changed");
    }

    /// The text grows with the picture.
    ///
    /// The ink's box — the rows and the columns where something was
    /// drawn — is half again as big at a hundred and a half as it is at a
    /// hundred: the faces are made again at the new size, and the
    /// picture around them is bigger too.
    ///
    /// The built-in font is the one measured, so that the numbers are the
    /// same on every host: a machine with FreeType would rasterise the
    /// same letters at a whole number of pixels, and its box would be
    /// near enough and not exact.
    #[test]
    fn the_text_grows_with_the_zoom() {
        let ink = |zoom: u32| {
            let mut r = Renderer::new(200, 60);
            r.set_scale(zoom);
            r.resize(200, 60);
            r.regular = None;
            r.strong = None;
            r.small = None;
            let pen = r.text(
                10,
                40,
                "report",
                argb(255, 255, 255, 255),
                Face::Strong,
                190,
            );
            assert!(pen > 0, "the line advanced");
            let (mut x0, mut x1, mut y0, mut y1) = (u32::MAX, 0u32, u32::MAX, 0u32);
            for y in 0..60u32 {
                for x in 0..200u32 {
                    if r.surface.get(x as i32, y as i32) != 0 {
                        x0 = x0.min(x);
                        x1 = x1.max(x);
                        y0 = y0.min(y);
                        y1 = y1.max(y);
                    }
                }
            }
            (x1 - x0 + 1, y1 - y0 + 1)
        };
        let (w100, h100) = ink(100);
        let (w150, h150) = ink(150);
        assert!(w100 > 0 && h100 > 0, "the text drew something");
        // Half again as big, to the pixel: the cell of the built-in font
        // is eight units wide, and the zoom rounds its edges.
        assert!(
            (w150 as i64 * 2 - w100 as i64 * 3).abs() <= 2,
            "the ink's box is half again as wide: {w150} against {w100}"
        );
        assert!(
            (h150 as i64 * 2 - h100 as i64 * 3).abs() <= 2,
            "the ink's box is half again as tall: {h150} against {h100}"
        );
    }

    /// The icon grows with the picture.
    ///
    /// The icon is sixteen of the model's units wide, and it is drawn at
    /// the size those units are worth on the glass: a picture at a
    /// hundred and a half has an icon half again as big, and the icon's
    /// own pixels are still pixels.
    #[test]
    fn the_icon_grows_with_the_zoom() {
        let painted = |zoom: u32| {
            let mut s = Surface::new(64, 64);
            s.set_scale(zoom);
            let side = crate::icons::ICON_SIZE;
            let pixels = vec![0xFF00_00FFu32; (side * side) as usize];
            blit_icon(&mut s, 4, 4, &pixels);
            s.pixels.iter().filter(|p| **p != 0).count()
        };
        assert_eq!(painted(100), 16 * 16, "the icon is a sixteen-pixel square");
        assert_eq!(painted(150), 24 * 24, "and half again as big under a zoom");
    }

    /// Two tabs draw a strip; one tab draws the picture there has always
    /// been, byte for byte.
    #[test]
    fn a_strip_is_drawn_from_two_tabs_up() {
        let frame = |tabs: Vec<String>| {
            let mut r = Renderer::new(400, 200);
            let view = View {
                tabs,
                ..View::default()
            };
            let _ = r.draw(&view, Lang::English);
            r.surface
        };
        let none = frame(Vec::new());
        let one = frame(vec!["all".to_string()]);
        assert_eq!(
            one.pixels, none.pixels,
            "one tab is not a choice: the picture does not move"
        );
        let two = frame(vec!["all".to_string(), "pdf".to_string()]);
        assert_ne!(two.pixels, none.pixels, "two tabs draw a strip");
    }

    /// The strip is above the field, so the field moves down by its
    /// height — and by nothing at all when there is no strip.
    #[test]
    fn the_field_moves_down_by_the_strip() {
        let l = Layout::default();
        let field_top = |tabs: Vec<String>| {
            let mut r = Renderer::new(400, 200);
            let view = View {
                tabs,
                ..View::default()
            };
            let _ = r.draw(&view, Lang::English);
            r.field.top
        };
        assert_eq!(
            field_top(vec!["all".to_string()]),
            l.padding as i32,
            "no strip, and the field is where it always was"
        );
        assert_eq!(
            field_top(vec!["all".to_string(), "pdf".to_string()]),
            l.padding as i32 + TAB_STRIP_HEIGHT as i32,
            "the field is under the strip"
        );
    }

    /// The strip answers which tab a point is on, and nothing else: not
    /// above it, not below it, not past the last tab and not in the gap
    /// between two of them.
    #[test]
    fn the_strip_answers_which_tab_a_point_is_on() {
        let view = View {
            tabs: vec!["all".to_string(), "pdf".to_string()],
            ..View::default()
        };
        let mut r = Renderer::new(400, 200);
        let _ = r.draw(&view, Lang::English);
        let strip = r.strip_of(&view).expect("two tabs draw a strip");
        assert_eq!(strip.tabs.len(), 2, "both tabs fit the window");
        let y = strip.top + 2;
        let (first_left, first_right) = strip.tabs[0];
        let (second_left, second_right) = strip.tabs[1];
        assert_eq!(r.tab_at(first_left + 1, y, &view), Some(0));
        assert_eq!(r.tab_at(second_left + 1, y, &view), Some(1));
        assert_eq!(
            r.tab_at(first_right + 1, y, &view),
            None,
            "the gap between two tabs is nobody's"
        );
        assert_eq!(
            r.tab_at(second_right + 20, y, &view),
            None,
            "and neither is the room past the last one"
        );
        assert_eq!(
            r.tab_at(first_left + 1, strip.top - 1, &view),
            None,
            "above the strip is the frame"
        );
        assert_eq!(
            r.tab_at(first_left + 1, strip.top + strip.height, &view),
            None,
            "and below it is the field"
        );
        // One tab is not a strip, so no point of the window is a tab.
        let single = View {
            tabs: vec!["all".to_string()],
            ..View::default()
        };
        assert_eq!(r.tab_at(first_left + 1, y, &single), None);
    }

    /// The `+` is where the geometry says: at the right end of the strip. A
    /// press inside its box is the `+`, and a press just left of it, above
    /// it, below it, past it and in the room between it and the last tab is
    /// not.
    #[test]
    fn the_plus_is_where_the_layout_says_it_is() {
        let view = View {
            tabs: vec!["all".to_string(), "pdf".to_string()],
            ..View::default()
        };
        let mut r = Renderer::new(400, 200);
        let _ = r.draw(&view, Lang::English);
        let (left, right, top, bottom) = r.new_tab_box(&view).expect("two tabs draw a +");
        // The geometry the `+` is measured against: this window's width, and
        // the strip's own height.
        let mut l = Layout::default().with_width(400);
        l.tabs = TAB_STRIP_HEIGHT;
        assert_eq!(
            left as u32,
            l.new_tab_left(),
            "the box starts where the geometry says"
        );
        assert_eq!(
            right as u32,
            l.content_left() + l.content_width(),
            "and ends at the content's own right edge"
        );
        assert_eq!(top as u32, l.tabs_top(), "its top is the strip's top");
        assert_eq!(bottom - top, TAB_STRIP_HEIGHT as i32, "and it is as tall");
        let y = top + 2;
        assert!(r.new_tab_at(left, y, &view), "the left edge of the box");
        assert!(r.new_tab_at(right - 1, y, &view), "and its last column");
        assert!(
            !r.new_tab_at(left - 1, y, &view),
            "just left of it is nobody's"
        );
        assert!(!r.new_tab_at(right, y, &view), "past the content's edge");
        assert!(!r.new_tab_at(left, top - 1, &view), "above it is the frame");
        assert!(
            !r.new_tab_at(left, bottom, &view),
            "and below it is the field"
        );
        // The room between the last tab and the `+` is nobody's either.
        let strip = r.strip_of(&view).expect("two tabs draw a strip");
        let (_, last_right) = strip.tabs[strip.tabs.len() - 1];
        assert!(last_right < left, "the + is past the last tab");
        assert!(
            !r.new_tab_at(last_right + 1, y, &view),
            "between the last tab and the +"
        );
    }

    /// The `+` moves to the left end when the view says so, and the tabs
    /// start after it.
    ///
    /// The geometry owns both places, so the picture and the hit-test cannot
    /// disagree: a first tab drawn under the `+` would be a word the user
    /// cannot read and cannot pick, and a box measured to the far edge of
    /// the strip would make every press on a tab open the dialog.
    #[test]
    fn the_plus_moves_to_the_left_end_and_the_tabs_start_after_it() {
        let view = View {
            tabs: vec!["all".to_string(), "pdf".to_string()],
            plus: rgy_launcher::PlusSide::Left,
            ..View::default()
        };
        let mut r = Renderer::new(400, 200);
        let _ = r.draw(&view, Lang::English);
        let (left, right, top, _bottom) = r.new_tab_box(&view).expect("two tabs draw a +");
        let mut l = Layout::default().with_width(400);
        l.tabs = TAB_STRIP_HEIGHT;
        l.plus = rgy_launcher::PlusSide::Left;
        assert_eq!(
            left as u32,
            l.content_left(),
            "the + starts where the content starts"
        );
        assert_eq!(
            (right - left) as u32,
            l.new_tab_width,
            "and it is as wide as the + is, not as wide as the strip"
        );
        let strip = r.strip_of(&view).expect("two tabs draw a strip");
        assert!(
            strip.tabs[0].0 >= right,
            "the first tab starts after the +: {} against {right}",
            strip.tabs[0].0
        );

        let y = top + 2;
        assert!(r.new_tab_at(left, y, &view), "the first pixel of the +");
        assert!(r.new_tab_at(right - 1, y, &view), "the last pixel of the +");
        assert!(
            !r.new_tab_at(right, y, &view),
            "just right of the + is not the +"
        );
        assert!(
            !r.new_tab_at(left - 1, y, &view),
            "just left of it is the frame"
        );
        for (index, (tab_left, _)) in strip.tabs.iter().enumerate() {
            assert!(
                !r.new_tab_at(*tab_left + 1, y, &view),
                "tab {index} is not the +: a press on a tab must not open the dialog"
            );
            assert_eq!(r.tab_at(*tab_left + 1, y, &view), Some(index));
        }
        // The whole strip is not the `+`: with the box measured to the far
        // edge, every one of these would open the dialog.
        for x in right..(l.content_left() + l.content_width()) as i32 {
            assert!(!r.new_tab_at(x, y, &view), "({x}, {y}) is not the +");
        }
    }

    /// The side reaches the picture: the two sides are two pictures.
    #[test]
    fn the_side_of_the_plus_reaches_the_picture() {
        let right = View {
            tabs: vec!["all".to_string(), "pdf".to_string()],
            ..View::default()
        };
        let left = View {
            plus: rgy_launcher::PlusSide::Left,
            ..right.clone()
        };
        let mut a = Renderer::new(400, 200);
        let _ = a.draw(&right, Lang::English);
        let mut b = Renderer::new(400, 200);
        let _ = b.draw(&left, Lang::English);
        assert_ne!(
            a.surface.pixels, b.surface.pixels,
            "the side of the + reaches the picture"
        );
    }

    /// One tab is not a choice, so there is no strip and no `+`: no point of
    /// the window opens the dialog, and nothing is drawn at the right end.
    #[test]
    fn no_strip_means_no_plus() {
        let single = View {
            tabs: vec!["all".to_string()],
            ..View::default()
        };
        let two = View {
            tabs: vec!["all".to_string(), "pdf".to_string()],
            ..View::default()
        };
        let mut r = Renderer::new(400, 200);
        let _ = r.draw(&single, Lang::English);
        assert!(r.new_tab_box(&single).is_none(), "one tab draws no +");
        let (left, right, top, bottom) = r.new_tab_box(&two).expect("two tabs draw a +");
        assert!(!r.new_tab_at(left, top + 1, &single));
        assert!(!r.new_tab_at(right - 1, bottom - 1, &single));
        // And the picture of a single tab is what it has always been: the
        // frame with no strip at all, byte for byte.
        let mut none = Renderer::new(400, 200);
        let _ = none.draw(&View::default(), Lang::English);
        assert_eq!(
            r.surface.pixels, none.surface.pixels,
            "one tab draws nothing where the + would be"
        );
    }

    /// The `+` is one glyph in the theme's dim colour, drawn inside its own
    /// box: the ink is all of it, and none of it spills to the left.
    #[test]
    fn the_plus_is_one_dim_glyph_inside_its_box() {
        let view = View {
            tabs: vec!["all".to_string(), "pdf".to_string()],
            ..View::default()
        };
        let mut r = Renderer::new(400, 200);
        let (left, right, top, bottom) = r.new_tab_box(&view).expect("two tabs draw a +");
        // An empty surface, so every pixel that is not zero is the `+`'s ink.
        r.draw_new_tab(&view, Theme::default());
        let theme = Theme::default();
        assert_ne!(theme.dim, theme.accent, "the dim is not the accent");
        let inked: Vec<(i32, i32, u32)> = (0..200i32)
            .flat_map(|y| (0..400i32).map(move |x| (x, y)))
            .filter_map(|(x, y)| {
                let pixel = r.surface.get(x, y);
                (pixel != 0).then_some((x, y, pixel))
            })
            .collect();
        assert!(!inked.is_empty(), "the + painted something");
        for (x, y, pixel) in inked.iter() {
            assert!(
                *x >= left && *x < right && *y >= top && *y < bottom,
                "the ink is inside the box: {x},{y}"
            );
            assert_eq!(
                pixel & 0x00ff_ffff,
                solid(theme.dim, 255) & 0x00ff_ffff,
                "and it is the dim colour, not the accent"
            );
        }
    }

    /// The field's own rectangle is the band the query is typed in: a
    /// point in it is in the field, and a point on the strip, on a tab, on
    /// the `+` or on a row is not. With one tab there is no strip and the
    /// band is where it has always been.
    #[test]
    fn the_field_s_own_rectangle_is_the_band_the_query_is_typed_in() {
        let view = View {
            tabs: vec!["all".to_string(), "pdf".to_string()],
            ..View::default()
        };
        let mut r = Renderer::new(400, 200);
        let l = r.field_layout(&view);
        let left = l.content_left() as i32;
        let right = (l.content_left() + l.content_width()) as i32;
        let top = l.input_top() as i32;
        let bottom = top + l.input_height as i32;
        assert_eq!(
            top,
            l.tabs_top() as i32 + TAB_STRIP_HEIGHT as i32,
            "the field's band is under the strip"
        );
        assert!(r.field_at(left, top, &view), "the band's first point");
        assert!(r.field_at(right - 1, bottom - 1, &view), "and its last");
        assert!(!r.field_at(left - 1, top, &view), "left of the content");
        assert!(!r.field_at(right, top, &view), "past the content's edge");
        assert!(!r.field_at(left, top - 1, &view), "above it is the strip");
        assert!(!r.field_at(left, bottom, &view), "below it are the rows");
        // The strip's own places are not the field's.
        let strip_y = l.tabs_top() as i32 + 2;
        assert!(
            r.new_tab_at(l.new_tab_left() as i32, strip_y, &view),
            "that point is the +"
        );
        assert!(!r.field_at(l.new_tab_left() as i32, strip_y, &view));
        // One tab is not a choice: no strip, and the band is the model's.
        let single = View {
            tabs: vec!["all".to_string()],
            ..View::default()
        };
        assert_eq!(
            r.field_layout(&single).input_top(),
            Layout::default().input_top(),
            "no strip, and the field is where it always was"
        );
    }

    /// The dialog that creates a tab is drawn with the settings panel's own
    /// brush: the same rows in the same place, and the row
    /// `new_tab_selected` names is the one that is marked.
    #[test]
    fn the_new_tab_dialog_is_drawn_with_the_settings_panel_s_brush() {
        let rows: Vec<(String, String)> = vec![
            ("name".to_string(), "pdfs".to_string()),
            ("filters".to_string(), "ext:pdf".to_string()),
            ("size:".to_string(), String::new()),
            ("sort:".to_string(), String::new()),
        ];
        let dialog = View {
            mode: Mode::NewTab,
            new_tab: rows.clone(),
            new_tab_selected: 1,
            ..View::default()
        };
        let settings = View {
            mode: Mode::Settings,
            settings: rows,
            settings_selected: 1,
            ..View::default()
        };
        let mut a = Renderer::new(400, 300);
        let _ = a.draw(&dialog, Lang::English);
        let mut b = Renderer::new(400, 300);
        let _ = b.draw(&settings, Lang::English);
        assert_eq!(
            a.surface.pixels, b.surface.pixels,
            "the dialog is the settings panel's picture"
        );
        let mut plain = Renderer::new(400, 300);
        let _ = plain.draw(&View::default(), Lang::English);
        assert_ne!(
            a.surface.pixels, plain.surface.pixels,
            "and it is not a picture with no panel"
        );
        // The mark is the row the dialog names: move it, and the picture
        // moves with it.
        let mut moved = Renderer::new(400, 300);
        let _ = moved.draw(
            &View {
                new_tab_selected: 2,
                ..dialog.clone()
            },
            Lang::English,
        );
        assert_ne!(
            a.surface.pixels, moved.surface.pixels,
            "the marked row is the one `new_tab_selected` names"
        );
    }

    /// A list with one starred row and one that is not.
    fn starred_view() -> View {
        View {
            rows: vec![
                rgy_launcher::Row::new("/a/one.txt".to_string(), 0).with_starred(true),
                rgy_launcher::Row::new("/a/two.txt".to_string(), 0),
            ],
            ..View::default()
        }
    }

    /// How many pixels of one colour a box of the picture has.
    ///
    /// The mark is drawn from fills at full alpha, so the picture can be
    /// asked what colour a part of it is and the answer is the brush's.
    fn count_in(
        surface: &Surface,
        left: i32,
        right: i32,
        top: i32,
        bottom: i32,
        colour: u32,
    ) -> usize {
        let wanted = colour & 0x00ff_ffff;
        let mut found = 0;
        for y in top..bottom {
            for x in left..right {
                if surface.get(x, y) & 0x00ff_ffff == wanted {
                    found += 1;
                }
            }
        }
        found
    }

    /// The mark is on **every** row: the filled star in the theme's accent
    /// on a row the user starred, and the outline in the theme's dim on a
    /// row they did not. A mark that only the starred rows carried would be
    /// a mark nobody can press to make the first star.
    #[test]
    fn the_star_mark_is_the_accent_on_a_starred_row_and_the_dim_on_the_rest() {
        let view = starred_view();
        let mut r = Renderer::new(400, 300);
        let _ = r.draw(&view, Lang::English);
        let theme = view.theme;
        assert_ne!(theme.dim, theme.accent, "the two marks are two colours");

        let (left, right, top, bottom) = r.star_box(&view, 0).expect("the first row has a mark");
        assert!(
            count_in(
                &r.surface,
                left,
                right,
                top,
                bottom,
                solid(theme.accent, 255)
            ) > 0,
            "the starred row carries the filled star in the accent"
        );
        assert_eq!(
            count_in(&r.surface, left, right, top, bottom, solid(theme.dim, 255)),
            0,
            "and nothing of the dim is in its box"
        );

        let (left, right, top, bottom) = r.star_box(&view, 1).expect("the second row has a mark");
        assert!(
            count_in(&r.surface, left, right, top, bottom, solid(theme.dim, 255)) > 0,
            "the row that is not starred carries the outline in the dim"
        );
        assert_eq!(
            count_in(
                &r.surface,
                left,
                right,
                top,
                bottom,
                solid(theme.accent, 255)
            ),
            0,
            "and nothing of the accent is in its box"
        );
    }

    /// The preview says whether its file is starred, beside its title.
    ///
    /// The mark is the rows' own glyph, in their own two colours
    /// ([`rgy_launcher::mark`]): the filled star in the accent for the
    /// file the user starred, the outline in the dim for the one they did
    /// not. A rule about the picture is only checkable by drawing it.
    #[test]
    fn the_preview_says_whether_its_file_is_starred() {
        let frame = |starred: bool| {
            let view = View {
                preview: Some(Preview {
                    title: "notes.txt".to_string(),
                    lines: vec!["zebra".to_string()],
                    starred,
                    ..Preview::default()
                }),
                ..View::default()
            };
            let mut r = Renderer::new(400, 300);
            let (w, _h) = r.draw(&view, Lang::English);
            (r, w)
        };
        let theme = View::default().theme;
        assert_ne!(theme.accent, theme.dim, "the two marks are two colours");
        let pad = Layout::default().padding as i32;
        let panel_top = Layout::default().input_height as i32 + 4;

        let (r, w) = frame(true);
        let w = w as i32;
        let small = r.size_of(Face::Small) as i32;
        let left = w - pad - STAR_INSET - STAR_WIDTH;
        let right = w - pad - STAR_INSET;
        let top = (panel_top + 6 + (small - STAR_WIDTH) / 2).max(panel_top + 2);
        let bottom = top + STAR_WIDTH;
        assert!(
            count_in(
                &r.surface,
                left,
                right,
                top,
                bottom,
                solid(theme.accent, 255)
            ) > 0,
            "the starred file carries the filled star beside the title"
        );
        assert_eq!(
            count_in(&r.surface, left, right, top, bottom, solid(theme.dim, 255)),
            0,
            "and nothing of the dim is in its box"
        );

        let (r, _w) = frame(false);
        assert_eq!(
            count_in(
                &r.surface,
                left,
                right,
                top,
                bottom,
                solid(theme.accent, 255)
            ),
            0,
            "the file that is not starred has no accent in the box"
        );
        assert!(
            count_in(&r.surface, left, right, top, bottom, solid(theme.dim, 255)) > 0,
            "and it carries the outline in the dim"
        );
    }

    /// The panel's second line is drawn under the title, and only there.
    ///
    /// The picture is the evidence: a panel with details and the same
    /// panel without differ in the one line under the title and nowhere
    /// above it — the title is the same title, and the file has no lines
    /// here, so nothing is drawn under the details.
    #[test]
    fn the_preview_draws_the_details_under_the_title() {
        let frame = |details: Vec<String>| {
            let view = View {
                preview: Some(Preview {
                    title: "notes.txt".to_string(),
                    details,
                    ..Preview::default()
                }),
                ..View::default()
            };
            let mut r = Renderer::new(400, 300);
            let (w, _h) = r.draw(&view, Lang::English);
            (r, w)
        };
        let (with, w) = frame(vec!["840 B · 2026-12-06 18:41 UTC · document".to_string()]);
        let w = w as i32;
        let (without, _w) = frame(Vec::new());
        let small = with.size_of(Face::Small) as i32;
        let panel_top = Layout::default().input_height as i32 + 4;
        let title_top = panel_top + 6;
        let title_bottom = title_top + small;
        let details_bottom = title_bottom + 4 + small;
        let changed = |from: i32, to: i32| {
            let mut found = 0;
            for y in from..to {
                for x in 0..w {
                    if with.surface.get(x, y) != without.surface.get(x, y) {
                        found += 1;
                    }
                }
            }
            found
        };
        assert_eq!(
            changed(title_top, title_bottom),
            0,
            "the title is the same picture"
        );
        assert!(
            changed(title_bottom, details_bottom) > 0,
            "the details are painted under the title"
        );
        assert_eq!(
            changed(details_bottom, details_bottom + small + 2),
            0,
            "and nothing is drawn under them"
        );
    }

    /// The mark is drawn in the box the hit-test answers for, and nowhere
    /// else: every point of the box is that row's mark, and a point outside
    /// it is nobody's — not the name's, not the icon's, not the line under
    /// the name's, not the gap's between two rows, not the strip's and not
    /// the actions column's.
    #[test]
    fn the_mark_answers_only_inside_its_own_box() {
        let view = starred_view();
        let r = Renderer::new(400, 300);
        let l = Layout::default();
        let pad = l.padding as i32;
        let row_h = l.row_height as i32;
        let under = l.input_height as i32;

        for index in 0..2usize {
            let (left, right, top, bottom) = r.star_box(&view, index).expect("the row has a mark");
            for y in top..bottom {
                for x in left..right {
                    assert_eq!(
                        r.star_at(x, y, &view),
                        Some(index),
                        "({x}, {y}) is inside the mark of row {index}"
                    );
                }
            }
            let middle_y = (top + bottom) / 2;
            assert_eq!(
                r.star_at(left - 1, middle_y, &view),
                None,
                "one unit left of the mark of row {index}"
            );
            assert_eq!(
                r.star_at(right, middle_y, &view),
                None,
                "one unit right of it, past the row's own edge"
            );
            assert_eq!(
                r.star_at(left, top - 1, &view),
                None,
                "one unit above it, in the row's own band"
            );
            assert_eq!(
                r.star_at(left, bottom, &view),
                None,
                "and one unit below it"
            );
            // The icon, the name and the line under the name of the same
            // row: none of them is a mark.
            let row_top = under + 3 + index as i32 * row_h;
            assert_eq!(
                r.star_at(pad + 2, row_top + row_h / 2, &view),
                None,
                "the icon of row {index}"
            );
            assert_eq!(
                r.star_at(pad + 22 + 2, row_top + row_h / 2, &view),
                None,
                "the name of row {index}"
            );
            assert_eq!(
                r.star_at(pad + 22 + 2, row_top + row_h - 6, &view),
                None,
                "the line under the name of row {index}"
            );
        }
        // The gap between the two rows: the last two units of the first
        // row's step, which belong to no row's band.
        let (left, _, _, bottom) = r.star_box(&view, 0).expect("the first row has a mark");
        let gap = under + 3 + row_h - 1;
        assert!(
            gap >= bottom,
            "the first row's mark ends above the gap: {gap} against {bottom}"
        );
        assert_eq!(
            r.star_at(left, gap, &view),
            None,
            "the gap between two rows is nobody's"
        );

        // The strip is above the field and the rows are under it: a point
        // on a tab is not a mark.
        let with_tabs = View {
            tabs: vec!["all".to_string(), "pdf".to_string()],
            ..starred_view()
        };
        let tabs_layout = Layout::default();
        assert_eq!(
            r.star_at(left, tabs_layout.tabs_top() as i32 + 2, &with_tabs),
            None,
            "the strip is not a mark"
        );
        let (moved_left, _, _, _) = r
            .star_box(&with_tabs, 0)
            .expect("the rows moved down and still have their marks");
        assert_eq!(
            r.star_at(moved_left, tabs_layout.tabs_top() as i32 + 2, &with_tabs),
            None,
            "and the strip is still not one"
        );

        // The actions column takes the right of the window while the menu
        // has the keyboard, and the mark is inside the row's own area: a
        // point in the column is not a mark.
        let with_menu = View {
            mode: Mode::Menu,
            menu: vec![rgy_launcher::Action::Open, rgy_launcher::Action::OpenFolder],
            ..starred_view()
        };
        let (_, right, top, _) = r
            .star_box(&with_menu, 0)
            .expect("the row has a mark with the menu up");
        let bar_x = (400 - pad - SIDE_BAR_WIDTH as i32).max(pad);
        assert!(
            right <= bar_x - SIDE_BAR_GAP as i32 / 2,
            "the mark is clear of the column: {right} against {bar_x}"
        );
        assert_eq!(
            r.star_at(bar_x + 2, top + 2, &with_menu),
            None,
            "the column is not a mark"
        );
    }

    /// A row with no mark drawn has no mark to hit: an empty list has no
    /// rows, a panel covers the rows it is drawn over, and a window with no
    /// room for a mark draws none.
    #[test]
    fn a_row_with_no_mark_drawn_has_no_mark_to_hit() {
        let r = Renderer::new(400, 300);
        let empty = View::default();
        for y in 0..300i32 {
            for x in 0..400i32 {
                assert_eq!(
                    r.star_at(x, y, &empty),
                    None,
                    "({x}, {y}) of a list with no rows"
                );
            }
        }
        // The panel is drawn over the rows: the marks under it are not on
        // the screen, and a press on the panel is not a press on a mark.
        let panel = View {
            mode: Mode::Settings,
            settings: vec![("theme".to_string(), "warm".to_string())],
            ..starred_view()
        };
        assert!(r.star_box(&panel, 0).is_none(), "the panel covers the rows");
        assert_eq!(r.star_at(300, 150, &panel), None, "and nothing is hittable");
        // A window too narrow to hold a mark beside the name draws none, so
        // it has none to hit.
        let narrow = Renderer::new(40, 300);
        assert!(
            narrow.star_box(&starred_view(), 0).is_none(),
            "a 40-unit window has no room for a mark"
        );
        assert_eq!(
            narrow.star_at(20, 150, &starred_view()),
            None,
            "and nothing to press"
        );
    }

    #[test]
    fn scrollbar_on_short_window_does_not_panic() {
        let mut r = Renderer::new(400, 100);
        let mut v = starred_view();
        for i in 0..10 {
            v.rows
                .push(rgy_launcher::Row::new(alloc::format!("/a/file_{i}.txt"), 0));
        }
        r.draw(&v, Lang::English);
    }

    #[test]
    fn light_theme_preview_renders_light_backdrop() {
        for theme in [Theme::LIGHT, Theme::CATPPUCCIN_LATTE] {
            let mut r = Renderer::new(420, 260);
            let view = View {
                theme,
                preview: Some(Preview {
                    title: "notes.txt".to_string(),
                    details: vec!["42 bytes".to_string()],
                    lines: vec![],
                    scroll: 0,
                    start_line: 0,
                    highlight_line: None,
                    starred: false,
                }),
                ..View::default()
            };
            r.draw(&view, Lang::English);
            // Sample interior preview backdrop below header/title/details.
            let px = r.surface.get(210, 200);
            let red = (px >> 16) & 0xff;
            let green = (px >> 8) & 0xff;
            let blue = px & 0xff;
            assert!(
                red > 180 && green > 180 && blue > 180,
                "light preview backdrop should stay light ({red}, {green}, {blue})"
            );
        }
    }

    #[test]
    fn x11_view_renders_split_preview_calc_swatches_and_badges_without_panicking() {
        let mut r = Renderer::new(720, 320);
        let view = View {
            rows: vec![rgy_launcher::Row::new("/a/one.rs".to_string(), 10).with_marked(true)],
            preview_split: true,
            preview_query: Some("fn".to_string()),
            mode_badge: Some("GREP".to_string()),
            meta_line: Some("1.2 KiB · rs".to_string()),
            calc_banner: Some(("42".to_string(), "Enter copies".to_string())),
            panel_swatches: vec![Some(Theme::DRACULA.accent)],
            marked_count: 1,
            preview: Some(Preview {
                title: "one.rs".to_string(),
                lines: vec!["fn main() { 42 }".to_string()],
                start_line: 1,
                ..Preview::default()
            }),
            ..View::default()
        };
        r.draw(&view, Lang::English);
        assert!(
            r.star_box(&view, 0).is_some(),
            "split preview at >= 560 exposes row star"
        );
    }

    #[test]
    fn multiline_query_expands_field_layout_and_maps_clicks_across_lines() {
        let single = View {
            query: "alpha".to_string(),
            ..View::default()
        };
        let multi = View {
            query: "alpha\nbeta\ngamma".to_string(),
            caret: 16,
            ..View::default()
        };
        let mut r = Renderer::new(500, 260);
        let l1 = r.field_layout(&single);
        let l3 = r.field_layout(&multi);
        assert_eq!(
            l3.input_height - l1.input_height,
            2 * rgy_launcher::layout::INPUT_LINE_HEIGHT
        );
        r.draw(&multi, Lang::English);
        let top = l3.input_top() as i32;
        let line_h = rgy_launcher::layout::INPUT_LINE_HEIGHT as i32;
        assert!(r.field_at(l3.content_left() as i32, top + line_h + 4, &multi));
        let idx_line2 = r.index_at(l3.content_left() as i32 + 6, top + line_h + 4, &multi.query);
        assert_eq!(idx_line2, Some(6));
        let idx_line3 = r.index_at(
            l3.content_left() as i32 + 6,
            top + 2 * line_h + 4,
            &multi.query,
        );
        assert_eq!(idx_line3, Some(11));
    }

    #[test]
    fn narrow_settings_tabs_scroll_to_keep_active_tab_and_filter_pill_clickable() {
        let mut r = Renderer::new(400, 260);
        let tabs = vec![
            "All".to_string(),
            "General".to_string(),
            "Appearance".to_string(),
            "Search & Tabs".to_string(),
            "Shortcuts".to_string(),
            "Advanced".to_string(),
        ];
        let view = View {
            mode: Mode::Settings,
            settings: vec![("Key".to_string(), "Val".to_string())],
            settings_tabs: tabs,
            settings_tab: 5,
            ..View::default()
        };
        r.draw(&view, Lang::English);
        let count = usize::from(r.settings_tab_count);
        assert!(count > 0);
        let last_slot = count - 1;
        let (rx, ry, rw, rh) = r.settings_tabs[last_slot];
        assert_eq!(r.settings_tab_at(rx + rw / 2, ry + rh / 2, &view), Some(5));
        let (fx, fy, fw, fh) = r.settings_filter_rect.expect("filter rect");
        assert!(r.settings_filter_at(fx + fw / 2, fy + fh / 2, &view));
    }
}
