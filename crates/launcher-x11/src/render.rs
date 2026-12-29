// SPDX-License-Identifier: AGPL-3.0-only

//! Software frame renderer writing into a client-side [`Surface`] before uploading once per frame.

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

/// Icon theme cache families corresponding 1:1 with [`IconKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconFamily {
    Folder,
    Document,
    Image,
    Video,
    Audio,
    Application,
    File,
}

impl IconFamily {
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
/// Samples shown in the latency strip (subset of the meter's 64-sample window).
const BAR_CAP: usize = 24;
const BAR_WIDTH: i32 = 3;
const BAR_GAP: i32 = 1;
const BAR_HEIGHT: i32 = 9;
/// Sub-steps per meter level (1..=8) for bar easing.
const BAR_SCALE: i16 = 16;
/// Built-in bitmap font cell size in model units.
const CELL: i32 = 8;
const TAB_PADDING: i32 = 8;
/// Gap between tabs in model units (dead zone between hit rects).
const TAB_GAP: i32 = 6;
const TAB_UNDERLINE: i32 = 2;
const TAB_TEXT_TOP: i32 = 4;
const TAB_UNDERLINE_GAP: i32 = 2;
/// Square star-mark box side in model units (uses [`rgy_launcher::mark`]).
const STAR_WIDTH: i32 = 18;
const STAR_INSET: i32 = 6;

/// Shared tab-strip geometry used by both drawing and [`Renderer::tab_at`].
struct TabStrip {
    top: i32,
    height: i32,
    /// `(left, right)` bounds in model units for visible tabs only.
    tabs: Vec<(i32, i32)>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Face {
    Strong,
    Regular,
    Small,
}

type ScaledCustomEntry = ((u64, u32, Option<u32>), rgy_launcher::IconImage);

/// Renders frames into a client-side surface using FreeType or bitmap fallback fonts.
pub struct Renderer {
    pub surface: Surface,
    regular: Option<Font>,
    strong: Option<Font>,
    small: Option<Font>,
    icons: [Option<Option<crate::icons::Icon>>; 7],
    scaled_custom_icons: Vec<ScaledCustomEntry>,
    bars: [i16; BAR_CAP],
    bar_count: usize,
    /// Last drawn input-field rect in model units for pointer hit-testing.
    field: crate::types::Field,
    first_input_line: usize,
    animating: bool,
    mark_cache: Option<(u32, alloc::rc::Rc<rgy_launcher::mark::Mark>)>,
    /// Pointer position in model units for hover highlights.
    hover_point: Option<(i32, i32)>,
    resize_edge: Option<ResizeEdge>,
    resize_dragging: bool,
    settings_tabs: [(i32, i32, i32, i32); 12],
    settings_tab_indices: [u8; 12],
    settings_tab_count: u8,
    settings_filter_rect: Option<(i32, i32, i32, i32)>,
    backdrop_banner_rect: Option<(i32, i32, i32, i32)>,
    ctrl_alt_held: bool,
    hover_new_tab_rect: Option<(i32, i32, i32, i32)>,
    hover_settings_rect: Option<(i32, i32, i32, i32)>,
    hover_mode_rect: Option<(i32, i32, i32, i32)>,
    calc_results_rect: Option<(i32, i32, i32, i32)>,
    calc_load_rect: Option<(i32, i32, i32, i32)>,
    calc_save_rect: Option<(i32, i32, i32, i32)>,
    calc_plot_copy_rect: Option<(i32, i32, i32, i32)>,
    calc_plot_expand_rect: Option<(i32, i32, i32, i32)>,
    calc_plot_divider_y: Option<i32>,
    calc_plot_left: i32,
    calc_plot_width: i32,
    calc_plot_top: i32,
    calc_plot_bottom: i32,
    calc_plot_canvas_rect: Option<(i32, i32, i32, i32)>,
    calc_plot_size: Option<rgy_launcher::layout::PlotCanvasSize>,
    calc_text_left: i32,
    calc_text_top: i32,
    calc_line_height: i32,
    calc_scroll: usize,
    calc_scrollbar_rect: Option<(i32, i32, i32, i32)>,
    calc_scrollbar_total: usize,
    calc_scrollbar_visible: usize,
    cas_font_key: Option<(Option<String>, u32)>,
    cas_font: Option<Font>,
    model: (u32, u32),
    scale: u32,
}

impl Renderer {
    /// Creates a renderer sized in model units at `SCALE_PERCENT` (100%).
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
            settings_tabs: [(0, 0, 0, 0); 12],
            settings_tab_indices: [0; 12],
            settings_tab_count: 0,
            settings_filter_rect: None,
            backdrop_banner_rect: None,
            ctrl_alt_held: false,
            hover_new_tab_rect: None,
            hover_settings_rect: None,
            hover_mode_rect: None,
            calc_results_rect: None,
            calc_load_rect: None,
            calc_save_rect: None,
            calc_plot_copy_rect: None,
            calc_plot_expand_rect: None,
            calc_plot_divider_y: None,
            calc_plot_left: 0,
            calc_plot_width: 0,
            calc_plot_top: 0,
            calc_plot_bottom: 0,
            calc_plot_canvas_rect: None,
            calc_plot_size: None,
            calc_text_left: 0,
            calc_text_top: 0,
            calc_line_height: 18,
            calc_scroll: 0,
            calc_scrollbar_rect: None,
            calc_scrollbar_total: 0,
            calc_scrollbar_visible: 0,
            cas_font_key: None,
            cas_font: None,
            scaled_custom_icons: Vec::new(),
        }
    }

    fn blit_cached_custom(
        &mut self,
        x: i32,
        y: i32,
        model_size: u32,
        img: &rgy_launcher::IconImage,
        tint: Option<rgy_launcher::Rgb>,
    ) {
        let device = (self.surface.px(model_size as i32).max(1) as u32).clamp(1, 64);
        let apply_tint = tint.filter(|_| img.is_monochrome());
        let tint_key = apply_tint.map(|c| ((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32);
        let key = (img.cache_hash(), device, tint_key);
        let pos = self.scaled_custom_icons.iter().position(|(k, _)| *k == key);
        let idx = match pos {
            Some(i) => i,
            None => {
                if self.scaled_custom_icons.len() >= 128 {
                    self.scaled_custom_icons.remove(0);
                }
                let scaled = img.scaled(device);
                let final_img = match apply_tint {
                    Some(rgb) => scaled.tinted(rgb),
                    None => scaled,
                };
                self.scaled_custom_icons.push((key, final_img));
                self.scaled_custom_icons.len() - 1
            }
        };
        let side = self.scaled_custom_icons[idx].1.width as i32;
        let (left, top) = (self.surface.px(x), self.surface.px(y));
        for row in 0..side {
            for col in 0..side {
                let colour = self.scaled_custom_icons[idx].1.pixels[(row * side + col) as usize];
                if colour >> 24 == 0 {
                    continue;
                }
                self.surface.blend(left + col, top + row, colour);
            }
        }
    }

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

    pub fn set_ctrl_alt(&mut self, held: bool) {
        self.ctrl_alt_held = held;
    }

    pub fn hover_new_tab_at(&self, x: i32, y: i32) -> bool {
        self.hover_new_tab_rect
            .is_some_and(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
    }

    pub fn hover_settings_at(&self, x: i32, y: i32) -> bool {
        self.hover_settings_rect
            .is_some_and(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
    }

    pub fn hover_mode_at(&self, x: i32, y: i32) -> bool {
        self.hover_mode_rect
            .is_some_and(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
    }

    pub fn calc_results_at(&self, x: i32, y: i32) -> bool {
        self.calc_results_rect
            .is_some_and(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
    }

    pub fn calc_load_at(&self, x: i32, y: i32) -> bool {
        self.calc_load_rect
            .is_some_and(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
    }

    pub fn calc_save_at(&self, x: i32, y: i32) -> bool {
        self.calc_save_rect
            .is_some_and(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
    }

    pub fn calc_plot_copy_at(&self, x: i32, y: i32) -> bool {
        self.calc_plot_copy_rect
            .is_some_and(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
    }

    pub fn calc_plot_expand_at(&self, x: i32, y: i32) -> bool {
        self.calc_plot_expand_rect
            .is_some_and(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
    }

    pub fn calc_plot_divider_at(&self, x: i32, y: i32) -> bool {
        self.calc_plot_divider_y.is_some_and(|div_y| {
            x >= self.calc_plot_left
                && x < self.calc_plot_left + self.calc_plot_width
                && (y - div_y).abs() <= 5
        })
    }

    pub fn calc_plot_canvas_rect(&self) -> Option<(i32, i32, i32, i32)> {
        self.calc_plot_canvas_rect
    }

    /// The plot's canvas as the last paint sized it: device pixels and the scale, or `None` when the last frame had no plot.
    pub fn calc_plot_size(&self) -> Option<rgy_launcher::layout::PlotCanvasSize> {
        self.calc_plot_size
    }

    pub fn calc_plot_current_height(&self) -> Option<u16> {
        self.calc_plot_divider_y?;
        if self.calc_plot_bottom <= self.calc_plot_top {
            return None;
        }
        let h = (self.calc_plot_bottom - self.calc_plot_top) as u32;
        Some(h.clamp(
            rgy_launcher::layout::PLOT_MIN_HEIGHT,
            rgy_launcher::layout::PLOT_MAX_HEIGHT,
        ) as u16)
    }

    /// Maps a pointer position on the CAS scrollbar track to the first visible row index.
    pub fn calc_scroll_top_at(&self, x: i32, y: i32, require_inside: bool) -> Option<usize> {
        let (rx, ry, rw, rh) = self.calc_scrollbar_rect?;
        if require_inside && (x < rx || x >= rx + rw || y < ry || y >= ry + rh) {
            return None;
        }
        let max_top = self
            .calc_scrollbar_total
            .saturating_sub(self.calc_scrollbar_visible);
        if max_top == 0 || rh <= 0 {
            return Some(0);
        }
        let rel = (y - ry).clamp(0, rh) as u64;
        let top = ((rel * max_top as u64) + (rh as u64 / 2)) / rh as u64;
        Some((top as usize).min(max_top))
    }

    pub fn calc_index_at(&mut self, x: i32, y: i32, results_text: &str) -> Option<usize> {
        let (rx, ry, rw, rh) = self.calc_results_rect?;
        if x < rx || x >= rx + rw || y < ry || y >= ry + rh {
            return None;
        }
        Some(self.calc_index_clamped(x, y, results_text))
    }

    /// Clamped char index in `results_text` for drag selection.
    pub fn calc_index_clamped(&mut self, x: i32, y: i32, results_text: &str) -> usize {
        let lines = rgy_launcher::query::split_lines(results_text);
        if lines.is_empty() {
            return 0;
        }
        let saved_regular = self.cas_font.take().map(|cas| self.regular.replace(cas));
        let line_h = self.calc_line_height.max(1);
        let vis_idx = ((y - self.calc_text_top).max(0) / line_h) as usize;
        let line_idx = (self.calc_scroll + vis_idx).min(lines.len().saturating_sub(1));
        let line = lines[line_idx];
        let mut col = 0usize;
        let mut total_w = 0i32;
        for ch in line.text.chars() {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            let cw = self.text_width(s, Face::Regular);
            if self.calc_text_left + total_w + cw / 2 > x {
                break;
            }
            total_w += cw;
            col += 1;
        }
        if let Some(orig) = saved_regular {
            self.cas_font = self.regular.take();
            self.regular = orig;
        }
        line.start + col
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

    /// Rebuilds font faces and resizes the surface for `scale` percent.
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

    /// Eases bars one quarter-step toward the meter's eight-level sparkline samples.
    fn animate_bars(&mut self, spark: &str) {
        let offered = spark.chars().count();
        let total = offered.min(BAR_CAP);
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

    /// True while bars are still easing so the event pump keeps ticking faster.
    pub fn is_animating(&self) -> bool {
        self.animating
    }
    /// Resizes the logical frame (model units) and backing surface (device pixels).
    pub fn resize(&mut self, width: u32, height: u32) {
        self.model = (width, height);
        self.surface.set_scale(self.scale);
        self.surface.resize(
            device_pixels(width, self.scale),
            device_pixels(height, self.scale),
        );
    }

    fn face(&mut self, face: Face) -> Option<&mut Font> {
        match face {
            Face::Strong => self.strong.as_mut().or(self.regular.as_mut()),
            Face::Regular => self.regular.as_mut(),
            Face::Small => self.small.as_mut().or(self.regular.as_mut()),
        }
    }

    /// Active face size in model units, accounting for fallback to regular.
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

    /// Draws text at `baseline` (model units), clipped at `max_x`; returns model-unit advance.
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

    /// Draws text in device pixels, clipped at `limit`; returns device-pixel advance.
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
        // Step over missing glyphs by half the face size.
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
        // Built-in 8x8 bitmap fallback scaled to device pixels.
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

    /// Measures string width in model units.
    fn text_width(&mut self, s: &str, face: Face) -> i32 {
        let size = self.size_of(face) as i32;
        match self.face(face) {
            Some(font) => {
                let pixels = font.measure(s);
                let width = model_pixels(pixels.max(0) as u32, self.scale) as i32;
                width.max(if s.is_empty() { 0 } else { size / 2 })
            }
            None => (s.chars().count() as i32 * CELL).max(if s.is_empty() { 0 } else { size / 2 }),
        }
    }

    /// Returns the char index at `x` within a single rendered line.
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

    /// Shared layout geometry for drawing and hit-testing the input field.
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

    /// True if `(x, y)` (model units) lies inside the input field band.
    pub fn field_at(&self, x: i32, y: i32, view: &View) -> bool {
        let l = self.field_layout(view);
        let left = l.content_left() as i32;
        let right = (l.content_left() + l.content_width()) as i32;
        let top = l.input_top() as i32;
        let bottom = top + l.input_height as i32;
        x >= left && x < right && y >= top && y < bottom
    }

    /// Returns the vertical resize edge at `x` (model units), if any.
    pub fn resize_edge_at(&self, x: i32) -> Option<ResizeEdge> {
        Layout::default().with_width(self.model.0).resize_edge_at(x)
    }

    /// Tab-strip geometry for 2+ tabs (`None` for a single tab so layout is unchanged).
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
        // Starts after `+` when `plus` is on the left, otherwise at `content_left`.
        let mut x = l.tabs_left() as i32;
        let mut tabs = Vec::with_capacity(view.tabs.len());
        for label in view.tabs.iter() {
            let width = self.text_width(label, Face::Regular) + TAB_PADDING * 2;
            if x + width > limit {
                // Omit tabs that overflow; omitted tabs are not clickable.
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

    /// Layout for the `+` new-tab button when 2+ tabs are present.
    fn new_tab_layout(&self, view: &View) -> Option<Layout> {
        if view.tabs.len() < 2 {
            return None;
        }
        let mut l = Layout::default().with_width(self.model.0);
        l.tabs = TAB_STRIP_HEIGHT;
        l.plus = view.plus;
        Some(l)
    }

    /// `(left, right, top, bottom)` bounds of the `+` button in model units.
    fn new_tab_box(&self, view: &View) -> Option<(i32, i32, i32, i32)> {
        let l = self.new_tab_layout(view)?;
        let left = l.new_tab_left() as i32;
        // Use `new_tab_right()` rather than content right edge so left-side `+` stays bounded.
        let right = l.new_tab_right() as i32;
        let top = l.tabs_top() as i32;
        Some((left, right, top, top + l.tabs as i32))
    }

    /// True if `(x, y)` (model units) hits the `+` button.
    pub fn new_tab_at(&mut self, x: i32, y: i32, view: &View) -> bool {
        let Some((left, right, top, bottom)) = self.new_tab_box(view) else {
            return false;
        };
        x >= left && x < right && y >= top && y < bottom
    }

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

    pub fn settings_filter_at(&self, x: i32, y: i32, view: &View) -> bool {
        view.mode == Mode::Settings
            && self
                .settings_filter_rect
                .is_some_and(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
    }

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

    fn is_calc_split_active(&self, view: &View) -> bool {
        let w = self.model.0 as i32;
        let panel_open = !matches!(view.mode, Mode::Typing | Mode::Hidden | Mode::Menu);
        view.calc_pane.is_some()
            && !panel_open
            && !view.rows.is_empty()
            && view.mode != Mode::Menu
            && w >= 480
    }

    /// Right edge of the row area in model units (clears the menu sidebar or split pane).
    fn rows_right(&self, view: &View) -> i32 {
        let l = Layout::default();
        let w = self.model.0 as i32;
        let pad = l.padding as i32;
        if view.mode == Mode::Menu {
            let bar_x = (w - pad - SIDE_BAR_WIDTH as i32).max(pad);
            (bar_x - SIDE_BAR_GAP as i32 / 2).max(pad)
        } else if self.is_split_active(view) || self.is_calc_split_active(view) {
            ((w * 52) / 100 - 4).max(pad)
        } else {
            w - pad
        }
    }

    /// True when a preview, CAS pane, or modal panel covers the result rows.
    fn rows_covered(view: &View) -> bool {
        view.preview.is_some()
            || view.calc_pane.is_some()
            || matches!(
                view.mode,
                Mode::Settings | Mode::Help | Mode::NewTab | Mode::Context | Mode::Palette
            )
    }

    fn rows_covered_for(&self, view: &View) -> bool {
        if self.is_split_active(view) || self.is_calc_split_active(view) {
            return false;
        }
        Self::rows_covered(view)
    }

    /// `(left, right, top, bottom)` bounds of row `index`'s star mark in model units, if visible.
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
        if top + row_h > h - 2 {
            return None;
        }
        let right = self.rows_right(view) - STAR_INSET;
        let left = right - STAR_WIDTH;
        if left < pad {
            return None;
        }
        // Center the square mark inside the row pill (excluding the 2-unit gap).
        let band = row_h - 2;
        if band < STAR_WIDTH {
            return None;
        }
        let mark_top = top + (band - STAR_WIDTH) / 2;
        Some((left, right, mark_top, mark_top + STAR_WIDTH))
    }

    /// Returns the row index whose visible star mark contains `(x, y)` (model units).
    pub fn star_at(&self, x: i32, y: i32, view: &View) -> Option<usize> {
        (0..view.rows.len()).find(|index| {
            self.star_box(view, *index)
                .is_some_and(|(left, right, top, bottom)| {
                    x >= left && x < right && y >= top && y < bottom
                })
        })
    }

    /// Blends the model's 8-bit coverage star mask into `(left, top, side)` (model units).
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

    /// Returns the tab index at `(x, y)` (model units), if any.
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

    /// Draws the tab strip with an accent underline under the active tab.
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

    /// Draws the full frame and returns the painted size in device pixels.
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

        // Tab strip shifts the field and everything below it down by `strip_h`.
        let strip = self.strip_of(view);
        let strip_h = strip.as_ref().map_or(0, |strip| strip.height);
        let field_top = pad + strip_h;
        let under = input_h + strip_h;

        // Two-step vertical gradient card (no compositor blur needed).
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
        self.hover_new_tab_rect = None;
        self.hover_settings_rect = None;
        self.hover_mode_rect = None;
        self.calc_results_rect = None;
        self.calc_load_rect = None;
        self.calc_save_rect = None;
        self.calc_plot_copy_rect = None;
        self.calc_plot_expand_rect = None;
        self.calc_plot_divider_y = None;
        self.calc_plot_top = 0;
        self.calc_plot_bottom = 0;
        self.calc_plot_canvas_rect = None;
        self.calc_plot_size = None;
        self.calc_scrollbar_rect = None;
        self.calc_scrollbar_total = 0;
        self.calc_scrollbar_visible = 0;
        // Fill row by row inset by corner arc to preserve rounded corners.
        for i in 0..h {
            let t = (((i * 255) / h.max(1)).min(255) as u8).min(160);
            let inset = corner_inset(i, h, radius as i32);
            if inset * 2 < w {
                self.surface
                    .fill_rect(inset, i, w - inset * 2, 1, lerp(top, base, t));
            }
        }
        let shadow = if theme.is_light() {
            argb(32, 0, 0, 0)
        } else {
            argb(90, 0, 0, 0)
        };
        self.outline(0, 0, w, h, radius as i32, solid(theme.border, 210));
        self.surface
            .inner_shadow(1, 1, w - 2, h - 2, radius, 3, shadow);

        // The drag grip: a small bar in the top padding; a press on its band moves the window and its drop persists the anchor (I10).
        let (gx, gy, gw, gh) = crate::geometry::grip_bar(w);
        self.surface
            .fill_round_rect(gx, gy, gw, gh, r_of(1), solid(theme.dim, 200));

        if let Some(strip) = strip.as_ref() {
            self.draw_tabs(strip, view, theme);
            self.draw_new_tab(view, theme);
        }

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
        let show_hover_plus = rgy_launcher::show_hover_new_tab(
            view.tabs.len(),
            view.mode,
            self.ctrl_alt_held,
            self.hover_point.is_some(),
        );
        let quick_active = matches!(view.mode, Mode::Typing | Mode::Menu)
            && self.ctrl_alt_held
            && self.hover_point.is_some();
        let plus_bw = rgy_launcher::layout::NEW_TAB_WIDTH as i32;
        let set_bw = 30i32;
        let mode_bw = 22i32;
        let pill_gap = 4i32;
        let plus_reserve = (if show_hover_plus {
            plus_bw + pill_gap
        } else {
            0
        }) + (if quick_active {
            set_bw + pill_gap + mode_bw + pill_gap
        } else {
            0
        });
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
            if w - pad * 2 > plus_reserve + base_badge_reserve + bw + 48 {
                banner_draw = Some((*rgb, msg.as_str(), bw));
                banner_reserve = bw + 6;
            }
        }
        let badge_reserve = plus_reserve + base_badge_reserve + banner_reserve;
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
            let mut pill_w = [0i32; 12];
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
                if vis_idx == caret_line && view.mode != Mode::NewTab {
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
            // Selection background clipped to the field bounds.
            if let Some((start, end)) = view.selection {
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
            // Position caret from `view.caret`, not end of string.
            if view.mode != Mode::NewTab {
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

        if show_hover_plus || quick_active {
            let bh = (self.size_of(Face::Small) as i32 + 6).max(20);
            let by = baseline - bh + 4;
            let mut right_cursor = w - pad;
            let mut hovered_tip: Option<&'static str> = None;
            let (plus_r, set_r, mode_r) = {
                let mut draw_pill =
                    |pw: i32, label: &str, face: Face| -> ((i32, i32, i32, i32), bool) {
                        let bx = (right_cursor - pw).max(pad + 4);
                        right_cursor = bx - pill_gap;
                        let hovered = self.hover_point.is_some_and(|(hx, hy)| {
                            hx >= bx && hx < bx + pw && hy >= by && hy < by + bh
                        });
                        let bg = if hovered {
                            solid(theme.selected, 240)
                        } else {
                            solid(theme.selected, 175)
                        };
                        let stroke = if hovered {
                            solid(theme.accent, 230)
                        } else {
                            solid(theme.border, 195)
                        };
                        self.surface.fill_round_rect(bx, by, pw, bh, r_of(5), bg);
                        self.surface
                            .stroke_round_rect(bx, by, pw, bh, r_of(5), 1, stroke);
                        let tw = self.text_width(label, face);
                        let fsize = self.size_of(face) as i32;
                        let tx = bx + (pw - tw) / 2;
                        let ty = by + (bh + fsize) / 2 - 2;
                        self.text(
                            tx,
                            ty,
                            label,
                            solid(if hovered { theme.accent } else { theme.text }, 255),
                            face,
                            bx + pw - 2,
                        );
                        ((bx, by, pw, bh), hovered)
                    };
                let p = if show_hover_plus {
                    let (r, hov) = draw_pill(plus_bw, "+", Face::Regular);
                    if hov {
                        hovered_tip = Some(rgy_launcher::text::quick_pill_tooltip(0, lang));
                    }
                    Some(r)
                } else {
                    None
                };
                let s = if quick_active {
                    let (r, hov) = draw_pill(set_bw, "SET", Face::Small);
                    if hov {
                        hovered_tip = Some(rgy_launcher::text::quick_pill_tooltip(1, lang));
                    }
                    Some(r)
                } else {
                    None
                };
                let m = if quick_active {
                    let mlabel = match view.mode_badge.as_deref() {
                        Some("GREP") => "G",
                        Some("SEM") => "S",
                        Some("HYBRID") => "H",
                        _ => "N",
                    };
                    let (r, hov) = draw_pill(mode_bw, mlabel, Face::Small);
                    if hov {
                        hovered_tip = Some(rgy_launcher::text::quick_pill_tooltip(2, lang));
                    }
                    Some(r)
                } else {
                    None
                };
                (p, s, m)
            };
            if let Some(tip) = hovered_tip {
                let tw = self.text_width(tip, Face::Small);
                let tip_w = (tw + 12).min((right_cursor - pad).max(40));
                let tip_x = (right_cursor - tip_w).max(pad + 4);
                let fsize = self.size_of(Face::Small) as i32;
                let ty = by + (bh + fsize) / 2 - 2;
                self.surface.fill_round_rect(
                    tip_x,
                    by,
                    tip_w,
                    bh,
                    r_of(5),
                    solid(theme.selected, 245),
                );
                self.surface.stroke_round_rect(
                    tip_x,
                    by,
                    tip_w,
                    bh,
                    r_of(5),
                    1,
                    solid(theme.accent, 230),
                );
                self.text(
                    tip_x + 6,
                    ty,
                    tip,
                    solid(theme.accent, 255),
                    Face::Small,
                    tip_x + tip_w - 4,
                );
            }
            self.hover_new_tab_rect = plus_r;
            self.hover_settings_rect = set_r;
            self.hover_mode_rect = mode_r;
        }

        if let Some(badge) = &badge_label {
            let bw = badge_bw;
            let bx = (w - pad - plus_reserve - bw).max(pad + 4);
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
            let right_edge = w - pad - plus_reserve - base_badge_reserve;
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

        self.surface
            .hline(pad, w - pad, under, solid(theme.border, 120));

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
        let calc_split = self.is_calc_split_active(view);
        let list_w = if split_active || calc_split {
            (w * 52) / 100
        } else {
            w
        };

        if let Some((answer, hint)) = &view.calc_banner
            && view.calc_pane.is_none()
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

        // `view.rows` is already windowed from `view.top`; `view.selected` indexes it directly.
        let mark = self.cached_mark(self.surface.px(STAR_WIDTH).max(0) as u32);
        let mut y = under + 3;
        if !panel_open {
            for (i, row) in view.rows.iter().enumerate() {
                if y + row_h > h - 2 {
                    break;
                }
                let selected = i == view.selected;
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
                            solid(theme.hover, 255),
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
                let icon_colour = if let Some(c) = view.icons.color {
                    solid(c, 255)
                } else if selected {
                    solid(theme.accent, 255)
                } else {
                    solid(theme.dim, 235)
                };
                let kind = row.icon().kind;
                let custom_spec = view.icons.for_row(kind, row.name());
                let hide_gutter =
                    custom_spec.is_none() && view.icons.style == rgy_launcher::IconStyle::Hidden;
                let icon_y = y + (row_h - 16) / 2;
                if let Some(spec) = custom_spec {
                    match spec {
                        rgy_launcher::CustomIconSpec::Image(img) => {
                            let tint = if view.icons.tint_mono {
                                view.icons.color
                            } else {
                                None
                            };
                            self.blit_cached_custom(pad, icon_y, 16, img, tint);
                        }
                        rgy_launcher::CustomIconSpec::Glyph(g) => {
                            let gw = self.text_width(g, Face::Small);
                            let gx = pad + ((16 - gw) / 2).max(0);
                            self.text(
                                gx,
                                y + (row_h / 2) + 1,
                                g,
                                icon_colour,
                                Face::Small,
                                pad + 20,
                            );
                        }
                    }
                } else if !hide_gutter {
                    match view.icons.style {
                        rgy_launcher::IconStyle::System => {
                            let family = IconFamily::of(kind);
                            let slot = family.slot();
                            if self.icons[slot].is_none() {
                                self.icons[slot] = Some(crate::icons::load(family));
                            }
                            match &self.icons[slot] {
                                Some(Some(icon)) => {
                                    blit_icon(&mut self.surface, pad, icon_y, &icon.pixels);
                                }
                                _ => draw_icon(&mut self.surface, pad, icon_y, kind, icon_colour),
                            }
                        }
                        rgy_launcher::IconStyle::Text => {
                            let badge = rgy_launcher::IconSlot::from_kind(kind).text_badge();
                            self.surface.fill_round_rect(
                                pad,
                                icon_y + 1,
                                18,
                                14,
                                r_of(3),
                                (icon_colour & 0x00ff_ffff) | 0x3500_0000,
                            );
                            let bw = self.text_width(badge, Face::Small);
                            let bx = pad + ((18 - bw) / 2).max(1);
                            self.text(bx, icon_y + 12, badge, icon_colour, Face::Small, pad + 18);
                        }
                        style => {
                            let tinted = if view.icons.color.is_some()
                                || style == rgy_launcher::IconStyle::Mono
                            {
                                icon_colour
                            } else {
                                match kind {
                                    IconKind::Folder => solid(theme.accent, 255),
                                    IconKind::Image => solid(theme.matched, 255),
                                    IconKind::Video | IconKind::Audio => solid(theme.good, 255),
                                    IconKind::Application => solid(theme.accent, 235),
                                    IconKind::Document => solid(theme.text, 230),
                                    IconKind::File => solid(theme.dim, 230),
                                }
                            };
                            draw_styled_icon(&mut self.surface, pad, icon_y, kind, style, tinted);
                        }
                    }
                }
                let text_x = if hide_gutter { pad } else { pad + 22 };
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

        let total = view.total_rows.max(view.rows.len());
        let per_screen = ((h - under - 6) / row_h).max(1) as usize;
        if !panel_open && total > per_screen && (view.calc_pane.is_none() || calc_split) {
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

        // Shared renderer for modal list panels (Help highlights no row).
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

        if let Some(pane) = view.calc_pane.as_ref()
            && !panel_open
            && view.mode != Mode::Menu
        {
            let (px_left, px_w) = if calc_split {
                let left = list_w + 4;
                (left, (w - left - 6).max(40))
            } else {
                (pad - 6, w - (pad - 6) * 2)
            };
            self.draw_calc_pane_in(
                pane,
                &view.query,
                view.caret,
                &view.icons,
                px_left,
                under + 4,
                px_w,
                (h - (under + 4) - 8).max(48),
                theme,
                rounded,
                lang,
            );
        } else if let Some(preview) = view.preview.as_ref()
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
                lang,
            );
        }

        // Warnings sit at the bottom unless the CAS pane occupies it.
        let calc_owns_bottom = view.calc_pane.is_some() && !panel_open && view.mode != Mode::Menu;
        if !calc_owns_bottom {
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
        }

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
                                // Highlight newest sample with accent; keep history dimmed.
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

    #[allow(clippy::too_many_arguments)]
    fn draw_cas_icon_button(
        &mut self,
        (bx, by, bw, bh): (i32, i32, i32, i32),
        theme: Theme,
        resolved_icons: &rgy_launcher::ResolvedIcons,
        rounded: bool,
        lang: Lang,
        is_save: bool,
        hovered: bool,
    ) {
        let r = if rounded || resolved_icons.style == rgy_launcher::IconStyle::Rounded {
            5
        } else {
            2
        };
        let fg = if hovered {
            solid(theme.accent, 255)
        } else if let Some(c) = resolved_icons.color {
            solid(c, 235)
        } else {
            solid(theme.dim, 235)
        };
        if hovered {
            self.surface
                .fill_round_rect(bx, by, bw, bh, r, solid(theme.selected, 240));
        }

        let slot = if is_save {
            rgy_launcher::IconSlot::CasSave
        } else {
            rgy_launcher::IconSlot::CasLoad
        };
        if let Some(spec) = resolved_icons.slot(slot) {
            match spec {
                rgy_launcher::CustomIconSpec::Image(img) => {
                    let side = (bw - 6).min(bh - 6).max(10);
                    let ix = bx + (bw - side) / 2;
                    let iy = by + (bh - side) / 2;
                    let tint = if resolved_icons.tint_mono {
                        resolved_icons.color
                    } else {
                        None
                    };
                    self.blit_cached_custom(ix, iy, side as u32, img, tint);
                    return;
                }
                rgy_launcher::CustomIconSpec::Glyph(g) => {
                    let gw = self.text_width(g, Face::Small);
                    let gx = bx + ((bw - gw) / 2).max(2);
                    let gy = by + (bh + self.size_of(Face::Small) as i32) / 2 - 2;
                    self.text(gx, gy, g, fg, Face::Small, bx + bw - 2);
                    return;
                }
            }
        }
        if matches!(
            resolved_icons.style,
            rgy_launcher::IconStyle::Text | rgy_launcher::IconStyle::Hidden
        ) {
            let label = rgy_launcher::text::cas_icon_text_label(is_save, lang);
            let lw = self.text_width(label, Face::Small);
            let lx = bx + ((bw - lw) / 2).max(2);
            let ly = by + (bh + self.size_of(Face::Small) as i32) / 2 - 2;
            self.text(lx, ly, label, fg, Face::Small, bx + bw - 2);
            return;
        }

        let side = 16.min(bw - 6).min(bh - 6).max(12);
        let side_px = self.surface.px(side).max(12) as u32;
        let ix = self.surface.px(bx + (bw - side) / 2);
        let iy = self.surface.px(by + (bh - side) / 2);
        let ink = if matches!(
            resolved_icons.style,
            rgy_launcher::IconStyle::Minimal | rgy_launcher::IconStyle::Mono
        ) {
            rgy_launcher::mark::cas_arrow_mask(side_px, is_save)
        } else if is_save {
            rgy_launcher::mark::cas_save_mask(side_px)
        } else {
            rgy_launcher::mark::cas_load_mask(side_px)
        };
        self.surface
            .blend_mask(ix, iy, side_px, side_px, &ink, side_px, fg);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_calc_pane_in(
        &mut self,
        pane: &rgy_launcher::calc::CalcPaneView,
        query: &str,
        query_caret: usize,
        resolved_icons: &rgy_launcher::ResolvedIcons,
        panel_left: i32,
        panel_top: i32,
        panel_w: i32,
        panel_h: i32,
        theme: Theme,
        rounded: bool,
        lang: Lang,
    ) {
        if panel_w <= 60 || panel_h <= 40 {
            return;
        }
        let theme = pane.theme.unwrap_or(theme);
        let card_r = pane
            .skin
            .as_ref()
            .and_then(|s| s.border_radius)
            .map(u32::from)
            .unwrap_or(if rounded { 10 } else { 0 });
        let bg_alpha = pane.skin.as_ref().and_then(|s| s.opacity).unwrap_or(245);
        let pane_bg = if theme.is_light() {
            lerp(
                solid(theme.background, bg_alpha),
                solid(theme.selected, bg_alpha),
                60,
            )
        } else {
            lerp(
                solid(theme.background, bg_alpha),
                argb(bg_alpha, 0, 0, 0),
                65,
            )
        };
        let results_bg = if theme.is_light() {
            lerp(solid(theme.background, 250), solid(theme.accent, 250), 18)
        } else {
            lerp(solid(theme.background, 248), solid(theme.text, 248), 26)
        };
        self.surface
            .fill_round_rect(panel_left, panel_top, panel_w, panel_h, card_r, pane_bg);
        self.surface.stroke_round_rect(
            panel_left,
            panel_top,
            panel_w,
            panel_h,
            card_r,
            1,
            solid(theme.border, 210),
        );

        let small = self.size_of(Face::Small) as i32;
        let reg = self.size_of(Face::Regular) as i32;
        let header_h = small + 10;
        let footer_text = pane
            .signature_hint
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(pane.footer.as_str());
        let footer_h = if footer_text.is_empty() {
            6
        } else {
            small + 10
        };
        let body_top = panel_top + header_h;
        let total_body_h = (panel_h - header_h - footer_h).max(20);
        let plot_h = rgy_launcher::layout::calc_plot_height(
            total_body_h.max(0) as u32,
            pane.plot.is_some(),
            pane.plot_expanded,
            pane.plot_height,
        ) as i32;
        let body_h = (total_body_h - plot_h).max(20);
        let divider_x = panel_left + (panel_w * 56) / 100;
        let pad_in = 8;

        if let Some(skin) = &pane.skin {
            let pat_col = lerp(pane_bg, solid(theme.border, 200), 90);
            let step = 18;
            match skin.background_pattern {
                rgy_launcher::BackgroundPattern::None => {}
                rgy_launcher::BackgroundPattern::Grid => {
                    let mut gx = panel_left + step;
                    while gx < panel_left + panel_w - 1 {
                        self.surface.fill_rect(gx, body_top, 1, body_h, pat_col);
                        gx += step;
                    }
                    let mut gy = body_top + step;
                    while gy < body_top + body_h - 1 {
                        self.surface
                            .fill_rect(panel_left + 1, gy, panel_w - 2, 1, pat_col);
                        gy += step;
                    }
                }
                rgy_launcher::BackgroundPattern::Dots => {
                    let mut gy = body_top + step;
                    while gy < body_top + body_h - 2 {
                        let mut gx = panel_left + step;
                        while gx < panel_left + panel_w - 2 {
                            self.surface.fill_rect(gx, gy, 2, 2, pat_col);
                            gx += step;
                        }
                        gy += step;
                    }
                }
                rgy_launcher::BackgroundPattern::Ruled => {
                    let lh = (reg + 7).max(16);
                    let mut gy = body_top + lh;
                    while gy < body_top + body_h - 1 {
                        self.surface
                            .fill_rect(panel_left + 1, gy, panel_w - 2, 1, pat_col);
                        gy += lh;
                    }
                }
            }
        }

        let btn_h = (header_h - 4).max(18);
        let mut btn_w_for = |is_save: bool| -> i32 {
            let slot = if is_save {
                rgy_launcher::IconSlot::CasSave
            } else {
                rgy_launcher::IconSlot::CasLoad
            };
            let label = match resolved_icons.slot(slot) {
                Some(rgy_launcher::CustomIconSpec::Glyph(g)) => Some(g.as_str()),
                Some(rgy_launcher::CustomIconSpec::Image(_)) => None,
                None if matches!(
                    resolved_icons.style,
                    rgy_launcher::IconStyle::Text | rgy_launcher::IconStyle::Hidden
                ) =>
                {
                    Some(rgy_launcher::text::cas_icon_text_label(is_save, lang))
                }
                None => None,
            };
            if let Some(txt) = label {
                (self.text_width(txt, Face::Small) + 10).max(btn_h)
            } else {
                btn_h
            }
        };
        let load_w = btn_w_for(false);
        let save_w = btn_w_for(true);
        let btn_y = panel_top + ((header_h - btn_h) / 2).max(1);
        let btn_gap = 4;
        let save_x = panel_left + panel_w - pad_in - save_w;
        let load_x = save_x - btn_gap - load_w;
        let expand_w = if pane.plot.is_some() { btn_h } else { 0 };
        let expand_x = if pane.plot.is_some() {
            load_x - btn_gap - expand_w
        } else {
            load_x
        };
        let copy_w = if pane.plot.is_some() { btn_h } else { 0 };
        let copy_x = if pane.plot.is_some() {
            expand_x - btn_gap - copy_w
        } else {
            expand_x
        };
        let show_icons = copy_x > panel_left + pad_in + 48;
        let mut hovered_icon: Option<u8> = None;
        if show_icons {
            let load_rect = (load_x, btn_y, load_w, btn_h);
            let save_rect = (save_x, btn_y, save_w, btn_h);
            let expand_rect = pane
                .plot
                .as_ref()
                .map(|_| (expand_x, btn_y, expand_w, btn_h));
            let copy_rect = pane.plot.as_ref().map(|_| (copy_x, btn_y, copy_w, btn_h));
            let hit = |(rx, ry, rw, rh): (i32, i32, i32, i32)| {
                self.hover_point
                    .is_some_and(|(hx, hy)| hx >= rx && hx < rx + rw && hy >= ry && hy < ry + rh)
            };
            let load_hot = hit(load_rect);
            let save_hot = hit(save_rect);
            let expand_hot = expand_rect.is_some_and(hit);
            let copy_hot = copy_rect.is_some_and(hit);
            if copy_hot {
                hovered_icon = Some(3);
            } else if expand_hot {
                hovered_icon = Some(2);
            } else if load_hot {
                hovered_icon = Some(0);
            } else if save_hot {
                hovered_icon = Some(1);
            }
            if let Some((cx, cy, cw, ch)) = copy_rect {
                if copy_hot {
                    self.surface.fill_round_rect(
                        cx,
                        cy,
                        cw,
                        ch,
                        if rounded { 5 } else { 2 },
                        solid(theme.selected, 240),
                    );
                }
                let side = 15.min(cw - 6).min(ch - 6).max(11);
                let side_px = self.surface.px(side).max(11) as u32;
                let ix = self.surface.px(cx + (cw - side) / 2);
                let iy = self.surface.px(cy + (ch - side) / 2);
                let ink = rgy_launcher::mark::cas_plot_copy_mask(side_px);
                let fg = if copy_hot {
                    solid(theme.accent, 255)
                } else {
                    solid(theme.dim, 235)
                };
                self.surface
                    .blend_mask(ix, iy, side_px, side_px, &ink, side_px, fg);
            }
            if let Some((ex, ey, ew, eh)) = expand_rect {
                if expand_hot {
                    self.surface.fill_round_rect(
                        ex,
                        ey,
                        ew,
                        eh,
                        if rounded { 5 } else { 2 },
                        solid(theme.selected, 240),
                    );
                }
                let side = 15.min(ew - 6).min(eh - 6).max(11);
                let side_px = self.surface.px(side).max(11) as u32;
                let ix = self.surface.px(ex + (ew - side) / 2);
                let iy = self.surface.px(ey + (eh - side) / 2);
                let ink = rgy_launcher::mark::cas_plot_expand_mask(side_px, pane.plot_expanded);
                let fg = if expand_hot || pane.plot_expanded {
                    solid(theme.accent, 255)
                } else {
                    solid(theme.dim, 235)
                };
                self.surface
                    .blend_mask(ix, iy, side_px, side_px, &ink, side_px, fg);
            }
            self.draw_cas_icon_button(
                load_rect,
                theme,
                resolved_icons,
                rounded,
                lang,
                false,
                load_hot,
            );
            self.draw_cas_icon_button(
                save_rect,
                theme,
                resolved_icons,
                rounded,
                lang,
                true,
                save_hot,
            );
            self.calc_plot_copy_rect = copy_rect;
            self.calc_plot_expand_rect = expand_rect;
            self.calc_load_rect = Some(load_rect);
            self.calc_save_rect = Some(save_rect);
        }

        let header_right = if show_icons {
            copy_x - 8
        } else {
            panel_left + panel_w - pad_in
        };
        let hy = panel_top + 4 + small;
        let title_str = match pane.draft_name.as_deref() {
            Some(name) if !name.is_empty() => {
                if pane.draft_dirty {
                    alloc::format!("{name} •")
                } else {
                    alloc::string::ToString::to_string(name)
                }
            }
            _ if pane.draft_dirty => String::from("•"),
            _ => String::new(),
        };
        let title_w = if title_str.is_empty() {
            0
        } else {
            self.text(
                panel_left + pad_in,
                hy,
                &title_str,
                solid(theme.accent, 255),
                Face::Strong,
                header_right,
            );
            self.text_width(&title_str, Face::Strong)
        };
        let (hint, hint_col) = match hovered_icon {
            Some(3) => (
                rgy_launcher::text::cas_plot_copy_tooltip(lang),
                solid(theme.accent, 255),
            ),
            Some(2) => (
                rgy_launcher::text::cas_plot_expand_tooltip(pane.plot_expanded, lang),
                solid(theme.accent, 255),
            ),
            Some(v) => (
                rgy_launcher::text::cas_icon_tooltip(v == 1, lang),
                solid(theme.accent, 255),
            ),
            None if pane.plot_focused => (
                rgy_launcher::text::calc_plot_focus_hint(lang),
                solid(theme.accent, 255),
            ),
            None => (
                rgy_launcher::text::calc_header_hint(lang, pane.results_focused),
                solid(theme.dim, 225),
            ),
        };
        let hx = if title_w == 0 {
            panel_left + pad_in
        } else {
            panel_left + pad_in + title_w + 10
        };
        if hx < header_right {
            self.text(hx, hy, hint, hint_col, Face::Small, header_right);
        }
        self.surface.fill_rect(
            panel_left + 1,
            body_top - 1,
            panel_w - 2,
            1,
            solid(theme.border, 170),
        );

        let rx = divider_x;
        let rw = (panel_left + panel_w - divider_x - 1).max(20);
        self.surface.fill_rect(rx, body_top, rw, body_h, results_bg);
        let div_col = if pane.results_focused {
            solid(theme.accent, 240)
        } else {
            solid(theme.border, 210)
        };
        self.surface
            .fill_rect(divider_x, body_top, 1, body_h, div_col);
        if pane.results_focused {
            self.surface.stroke_round_rect(
                rx,
                body_top,
                rw,
                body_h,
                0,
                1,
                solid(theme.accent, 220),
            );
        }

        let cas_font_fam = pane
            .skin
            .as_ref()
            .and_then(|s| s.font_family.as_deref())
            .map(str::trim)
            .filter(|s| {
                !s.is_empty()
                    && !s.eq_ignore_ascii_case("inherit")
                    && !s.eq_ignore_ascii_case("auto")
            });
        let cas_font_sz = pane.skin.as_ref().and_then(|s| s.font_size);
        let custom_cas = cas_font_fam.is_some() || cas_font_sz.is_some();
        let cas_px = cas_font_sz
            .map(|sz| ((u32::from(sz) * self.scale) / SCALE_PERCENT).max(8))
            .unwrap_or(self.size_of(Face::Regular));
        if custom_cas {
            let key = (cas_font_fam.map(String::from), cas_px);
            if self.cas_font_key.as_ref() != Some(&key) {
                self.cas_font = Font::load_named_at(cas_font_fam, cas_px);
                self.cas_font_key = Some(key);
            }
        } else {
            self.cas_font = None;
            self.cas_font_key = None;
        }
        let saved_regular = self.cas_font.take().map(|cas| self.regular.replace(cas));
        let reg = self.size_of(Face::Regular) as i32;
        let line_h = (reg + 6).max(18);
        let visible_rows = (body_h / line_h).max(1) as usize;
        let total_rows = pane.lines.len();
        let effective_scroll = pane.scroll.min(total_rows.saturating_sub(visible_rows));
        let has_scrollbar = total_rows > visible_rows;
        let bar_reserve = if has_scrollbar { 7 } else { 0 };
        let results_text_left = rx + pad_in;
        let results_text_right = (rx + rw - pad_in - bar_reserve).max(results_text_left + 8);
        self.calc_results_rect = Some((rx, body_top, (rw - bar_reserve).max(1), body_h));
        self.calc_text_left = results_text_left;
        self.calc_text_top = body_top + 2;
        self.calc_line_height = line_h;
        self.calc_scroll = effective_scroll;

        let res_lines = rgy_launcher::query::split_lines(pane.results_box.text());
        let sel = pane.results_box.selection();
        let caret = pane.results_box.caret();
        let trimmed_start = query.trim_start();
        let (body_skip, body_query) = if trimmed_start.starts_with('=') {
            let skip = query.chars().count() - trimmed_start.chars().count() + 1;
            let byte = query
                .char_indices()
                .nth(skip)
                .map(|(i, _)| i)
                .unwrap_or(query.len());
            (skip, &query[byte..])
        } else {
            (0, query)
        };
        let body_lines = rgy_launcher::query::split_lines(body_query);
        let bracket_pair = if !pane.results_focused && query_caret >= body_skip {
            rgy_launcher::matching_bracket(body_query, query_caret - body_skip)
        } else {
            None
        };

        let mut ry = body_top + 2;
        let left_inner_right = divider_x - pad_in;
        let left_inner_left = panel_left + pad_in;
        let max_left_w = (left_inner_right - left_inner_left).max(10);

        for (offset, line) in pane.lines.iter().enumerate().skip(effective_scroll) {
            if ry + line_h > body_top + body_h + 2 {
                break;
            }
            if offset == pane.active_line && pane.lines.len() > 1 {
                let left_hi = lerp(pane_bg, solid(theme.accent, 245), 24);
                let right_hi = lerp(results_bg, solid(theme.accent, 245), 24);
                let left_w = (divider_x - panel_left - 1).max(1);
                self.surface
                    .fill_rect(panel_left + 1, ry, left_w, line_h, left_hi);
                self.surface
                    .fill_rect(rx + 1, ry, (rw - 1).max(1), line_h, right_hi);
                self.surface
                    .fill_rect(panel_left + 1, ry, 2, line_h, solid(theme.accent, 230));
                self.surface
                    .fill_rect(rx + 1, ry, 2, line_h, solid(theme.accent, 230));
            }
            let line_diag = pane.diagnostics.get(offset).and_then(|d| d.as_deref());
            if line_diag.is_some() {
                let err_bg = lerp(pane_bg, argb(255, 224, 68, 68), 44);
                let left_w = (divider_x - panel_left - 1).max(1);
                self.surface
                    .fill_rect(panel_left + 1, ry, left_w, line_h, err_bg);
                self.surface
                    .fill_rect(panel_left + 1, ry, 2, line_h, argb(255, 232, 85, 85));
            }
            let base_y = ry + reg + 1;
            // Right-align expressions when they fit.
            let mut total_w = 0i32;
            for (seg, _) in &line.spans {
                total_w += self.text_width(seg, Face::Regular);
            }
            let mut ex = if total_w <= max_left_w {
                left_inner_right - total_w
            } else {
                left_inner_left
            };
            let span_argb = |kind: rgy_launcher::CalcSpanKind| -> u32 {
                if let Some(syn) = pane.syntax {
                    let alpha = if kind == rgy_launcher::CalcSpanKind::Comment {
                        220
                    } else {
                        255
                    };
                    solid(syn.color_for(kind, theme.text), alpha)
                } else {
                    match kind {
                        rgy_launcher::CalcSpanKind::Variable => solid(theme.accent, 255),
                        rgy_launcher::CalcSpanKind::Operator
                        | rgy_launcher::CalcSpanKind::Function => solid(theme.matched, 255),
                        rgy_launcher::CalcSpanKind::Unit => solid(theme.good, 255),
                        rgy_launcher::CalcSpanKind::Comment => solid(theme.dim, 220),
                        rgy_launcher::CalcSpanKind::Number | rgy_launcher::CalcSpanKind::Plain => {
                            solid(theme.text, 245)
                        }
                    }
                }
            };
            if let (Some((b_open, b_close)), Some(bl)) = (bracket_pair, body_lines.get(offset)) {
                let mut ch_pos = bl.start;
                let mut bx = ex;
                for (seg, _) in &line.spans {
                    if bx >= left_inner_right {
                        break;
                    }
                    for (bi, ch) in seg.char_indices() {
                        let raw_w = self.text_width(&seg[bi..bi + ch.len_utf8()], Face::Regular);
                        if ch_pos == b_open || ch_pos == b_close {
                            let draw_w = raw_w.max(4).min((left_inner_right - bx).max(0));
                            if draw_w > 0 {
                                let bg = lerp(pane_bg, solid(theme.accent, 255), 72);
                                self.surface
                                    .fill_rect(bx, ry + 1, draw_w, (line_h - 2).max(1), bg);
                                self.surface.fill_rect(
                                    bx,
                                    ry + line_h - 2,
                                    draw_w,
                                    2,
                                    solid(theme.accent, 255),
                                );
                            }
                        }
                        bx += raw_w;
                        ch_pos += 1;
                    }
                }
            }
            for (seg, kind) in &line.spans {
                if ex >= left_inner_right {
                    break;
                }
                let col = span_argb(*kind);
                self.text(ex, base_y, seg, col, Face::Regular, left_inner_right);
                ex += self.text_width(seg, Face::Regular);
            }

            if let Some(rl) = res_lines.get(offset) {
                let mut has_row_sel = false;
                if let Some((s0, s1)) = sel
                    && s1 > rl.start
                    && s0 <= rl.end
                {
                    let len = rl.end.saturating_sub(rl.start);
                    let c0 = s0.saturating_sub(rl.start).min(len);
                    let c1 = s1.saturating_sub(rl.start).min(len);
                    let b0 = rl
                        .text
                        .char_indices()
                        .nth(c0)
                        .map(|(i, _)| i)
                        .unwrap_or(rl.text.len());
                    let b1 = rl
                        .text
                        .char_indices()
                        .nth(c1)
                        .map(|(i, _)| i)
                        .unwrap_or(rl.text.len());
                    let x0 = results_text_left + self.text_width(&rl.text[..b0], Face::Regular);
                    let mut x1 = results_text_left + self.text_width(&rl.text[..b1], Face::Regular);
                    if s1 > rl.end && x1 <= x0 + 4 {
                        x1 = x0 + 6;
                    }
                    let sx = x0.min(results_text_right);
                    let sw = (x1.min(results_text_right) - sx).max(0);
                    if sw > 0 {
                        has_row_sel = true;
                        self.surface.fill_rect(
                            sx,
                            ry + 1,
                            sw,
                            line_h - 2,
                            solid(theme.selected, 235),
                        );
                    }
                }
                if !rl.text.is_empty() {
                    if !has_row_sel && pane.syntax.is_some() {
                        let mut rx_cur = results_text_left;
                        for (seg, kind) in rgy_launcher::highlight_calc_result(rl.text) {
                            if rx_cur >= results_text_right {
                                break;
                            }
                            let col = span_argb(kind);
                            self.text(rx_cur, base_y, &seg, col, Face::Regular, results_text_right);
                            rx_cur += self.text_width(&seg, Face::Regular);
                        }
                    } else {
                        self.text(
                            results_text_left,
                            base_y,
                            rl.text,
                            solid(theme.text, 255),
                            Face::Regular,
                            results_text_right,
                        );
                    }
                } else if let Some(diag) = line_diag {
                    self.text(
                        results_text_left,
                        base_y,
                        diag,
                        argb(255, 242, 119, 119),
                        Face::Small,
                        results_text_right,
                    );
                }
                if pane.results_focused && caret >= rl.start && caret <= rl.end {
                    let col = caret - rl.start;
                    let cb = rl
                        .text
                        .char_indices()
                        .nth(col)
                        .map(|(i, _)| i)
                        .unwrap_or(rl.text.len());
                    let cx = (results_text_left + self.text_width(&rl.text[..cb], Face::Regular))
                        .min(results_text_right);
                    self.surface
                        .fill_rect(cx, ry + 2, 2, line_h - 4, solid(theme.accent, 255));
                }
            }
            ry += line_h;
        }

        if let Some(orig) = saved_regular {
            self.cas_font = self.regular.take();
            self.regular = orig;
        }

        if has_scrollbar {
            let track_top = body_top + 4;
            let track_h = (body_h - 8).max(8);
            let track_x = (rx + rw - 6).max(rx + 1);
            self.calc_scrollbar_rect = Some(((track_x - 3).max(rx), track_top, 9, track_h));
            self.calc_scrollbar_total = total_rows;
            self.calc_scrollbar_visible = visible_rows;
            if let Some((thumb_h, thumb_y)) = rgy_launcher::layout::scrollbar_thumb(
                total_rows as u32,
                visible_rows as u32,
                effective_scroll as u32,
                track_h as u32,
            ) {
                let thumb_col = if pane.results_focused {
                    solid(theme.accent, 210)
                } else {
                    solid(theme.dim, 190)
                };
                let bar_rad = if rounded { 2 } else { 0 };
                self.surface.fill_round_rect(
                    track_x,
                    track_top,
                    3,
                    track_h,
                    bar_rad,
                    solid(theme.border, 120),
                );
                self.surface.fill_round_rect(
                    track_x,
                    track_top + thumb_y as i32,
                    3,
                    thumb_h as i32,
                    bar_rad,
                    thumb_col,
                );
            }
        }

        if plot_h > 0
            && let Some(plot) = &pane.plot
        {
            let plot_top = body_top + body_h;
            let plot_bottom = plot_top + plot_h;
            let grip_h = rgy_launcher::layout::PLOT_GRIP_HEIGHT as i32;
            let div_y = plot_bottom - grip_h / 2;
            self.calc_plot_top = plot_top;
            self.calc_plot_bottom = plot_bottom;
            self.calc_plot_divider_y = Some(div_y);
            self.calc_plot_left = panel_left;
            self.calc_plot_width = panel_w;
            self.surface.fill_rect(
                panel_left + 1,
                plot_top,
                panel_w - 2,
                1,
                solid(theme.border, 150),
            );
            let legend_h = if plot.kind != rgy_launcher::CalcPlotKind::Surface3D
                && !plot.series.is_empty()
                || pane.plot_backend.is_some()
            {
                15
            } else {
                0
            };
            let tick_b = if plot.kind == rgy_launcher::CalcPlotKind::Surface3D {
                4
            } else {
                14
            };
            let tick_l = if plot.kind == rgy_launcher::CalcPlotKind::Surface3D {
                8
            } else {
                36
            };
            let px0 = panel_left + pad_in + tick_l;
            let py0 = plot_top + 4 + legend_h;
            let pw = (panel_w - pad_in * 2 - tick_l - 4).max(24);
            let ph = (plot_h - 6 - legend_h - tick_b - grip_h).max(20);
            self.calc_plot_canvas_rect = Some((px0, py0, pw, ph));
            let dev_x = self.surface.px(px0);
            let dev_y = self.surface.px(py0);
            let dev_w = self.surface.px(pw).max(4) as u32;
            let dev_h = self.surface.px(ph).max(4) as u32;
            self.calc_plot_size = Some(rgy_launcher::layout::PlotCanvasSize {
                width: dev_w,
                height: dev_h,
                scale: self.surface.scale,
            });
            // The GPU's picture is placed only when it is the size of this canvas.
            let gpu_placed = pane
                .plot_gpu_frame
                .as_ref()
                .is_some_and(|frame| frame.width == dev_w && frame.height == dev_h);

            let grid_col = lerp(pane_bg, solid(theme.border, 220), 90);
            let series_cols = [
                solid(theme.accent, 255),
                solid(theme.good, 255),
                solid(theme.matched, 255),
                solid(theme.text, 240),
            ];
            let rgb_of =
                |c: rgy_launcher::Rgb| ((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32;
            let grid_rgb =
                ((grid_col >> 16) & 0xFF) << 16 | ((grid_col >> 8) & 0xFF) << 8 | (grid_col & 0xFF);
            let pal = rgy_launcher::PlotPalette {
                bg: pane_bg & 0x00FF_FFFF,
                grid: grid_rgb,
                axis: rgb_of(theme.dim),
                border: rgb_of(theme.border),
                dim: rgb_of(theme.dim),
                text: rgb_of(theme.text),
                series: [
                    rgb_of(theme.accent),
                    rgb_of(theme.good),
                    rgb_of(theme.matched),
                    rgb_of(theme.text),
                ],
            };

            // Dedicated non-overlapping legend strip above the plot frame.
            if legend_h > 0 {
                let ly = plot_top + small + 3;
                let mut lx = panel_left + pad_in;
                let right_lim = panel_left + panel_w
                    - pad_in
                    - if pane.plot_backend.is_some() { 38 } else { 0 };
                if plot.kind == rgy_launcher::CalcPlotKind::Surface3D {
                    if let Some(surf) = &plot.surface {
                        let lbl = alloc::format!("3D: {}", surf.label);
                        self.text(
                            lx,
                            ly,
                            &lbl,
                            solid(theme.accent, 255),
                            Face::Small,
                            right_lim.max(lx + 1),
                        );
                    }
                } else {
                    for (si, series) in plot.series.iter().enumerate() {
                        let col = series_cols[si % series_cols.len()];
                        let lw = self.text_width(&series.label, Face::Small);
                        let need = 10 + 4 + lw + 10;
                        if lx + need > right_lim && si > 0 {
                            let more = alloc::format!("+{}", plot.series.len() - si);
                            self.text(
                                lx,
                                ly,
                                &more,
                                solid(theme.dim, 220),
                                Face::Small,
                                right_lim.max(lx + 1),
                            );
                            break;
                        }
                        self.surface.fill_rect(lx, plot_top + 9, 10, 2, col);
                        lx += 14;
                        self.text(
                            lx,
                            ly,
                            &series.label,
                            col,
                            Face::Small,
                            right_lim.max(lx + 1),
                        );
                        lx += lw + 10;
                    }
                }
                if pane.plot_backend.is_some() {
                    // The badge says what this frame shows: the GPU's picture only when the picture here is that one, and the software's otherwise.
                    let said = if gpu_placed { "GPU" } else { "CPU" };
                    let bw = self.text_width(said, Face::Small);
                    let col = if gpu_placed {
                        solid(theme.good, 255)
                    } else {
                        solid(theme.dim, 230)
                    };
                    self.text(
                        panel_left + panel_w - pad_in - bw,
                        ly,
                        said,
                        col,
                        Face::Small,
                        panel_left + panel_w - 2,
                    );
                }
            }

            let snap = self.hover_point.and_then(|(hx, hy)| {
                if hx >= px0 && hx < px0 + pw && hy >= py0 && hy < py0 + ph {
                    plot.snap_nearest(
                        pane.plot_view,
                        (hx - px0) as f64,
                        (hy - py0) as f64,
                        pw as f64,
                        ph as f64,
                        28.0,
                    )
                } else {
                    None
                }
            });

            let stroke_scale = (self.surface.scale as f32 / 100.0).clamp(1.0, 2.5);
            let gpu_ref = pane
                .plot_gpu_frame
                .as_ref()
                .filter(|f| f.width == dev_w && f.height == dev_h);
            let owned_canvas;
            let canvas = if let Some(gpu_canvas) = gpu_ref {
                gpu_canvas
            } else {
                owned_canvas = rgy_launcher::render_plot_canvas(
                    plot,
                    pane.plot_view,
                    pal,
                    dev_w,
                    dev_h,
                    stroke_scale,
                    snap.as_ref(),
                );
                &owned_canvas
            };
            // Copy ARGB `PlotCanvas` directly into `self.surface.pixels`.
            let sw = self.surface.width as usize;
            let sh = self.surface.height as usize;
            for cy in 0..canvas.height as usize {
                let dy = dev_y + cy as i32;
                if dy < 0 || dy as usize >= sh {
                    continue;
                }
                for cx in 0..canvas.width as usize {
                    let dx = dev_x + cx as i32;
                    if dx < 0 || dx as usize >= sw {
                        continue;
                    }
                    self.surface.pixels[dy as usize * sw + dx as usize] =
                        canvas.pixels[cy * canvas.width as usize + cx];
                }
            }
            if pane.plot_focused {
                self.surface
                    .stroke_round_rect(px0, py0, pw, ph, 0, 2, solid(theme.accent, 235));
            }

            if plot.kind == rgy_launcher::CalcPlotKind::Surface3D {
                for (ax, ay, lbl) in
                    rgy_launcher::project_3d_axis_labels(pane.plot_view, pw as f32, ph as f32)
                {
                    let tx = (px0 + ax as i32 - 3).clamp(px0 + 2, px0 + pw - 10);
                    let ty = (py0 + ay as i32 + small / 2).clamp(py0 + small, py0 + ph - 2);
                    self.text(tx, ty, lbl, solid(theme.dim, 220), Face::Small, tx + 16);
                }
            } else {
                let (x_min, x_max, y_min, y_max) = plot.view_bounds(pane.plot_view);
                if x_min < x_max && y_min < y_max {
                    let mut last_x_end = i32::MIN;
                    for (xv, lbl) in rgy_launcher::nice_ticks(x_min, x_max, 6, plot.prefer_pi_ticks)
                    {
                        let tx_c =
                            px0 + (((xv - x_min) / (x_max - x_min)) * (pw - 1) as f64) as i32;
                        let lw = self.text_width(&lbl, Face::Small);
                        let tx = (tx_c - lw / 2).clamp(px0, (px0 + pw - lw).max(px0));
                        if tx >= last_x_end + 6 {
                            self.text(
                                tx,
                                py0 + ph + small + 1,
                                &lbl,
                                solid(theme.dim, 215),
                                Face::Small,
                                tx + lw + 2,
                            );
                            last_x_end = tx + lw;
                        }
                    }
                    let mut last_y_bot = i32::MIN;
                    for (yv, lbl) in rgy_launcher::nice_ticks(y_min, y_max, 4, false)
                        .into_iter()
                        .rev()
                    {
                        let ty_c =
                            py0 + (((y_max - yv) / (y_max - y_min)) * (ph - 1) as f64) as i32;
                        let ty = (ty_c + small / 2 - 2)
                            .clamp(py0 + small, (py0 + ph - 2).max(py0 + small));
                        if ty >= last_y_bot + small {
                            let lw = self.text_width(&lbl, Face::Small);
                            let tx = (px0 - lw - 4).max(panel_left + 2);
                            self.text(tx, ty, &lbl, solid(theme.dim, 215), Face::Small, px0 - 2);
                            last_y_bot = ty;
                        }
                    }
                }
                if let Some((hx, hy)) = self.hover_point
                    && hx >= px0
                    && hx < px0 + pw
                    && hy >= py0
                    && hy < py0 + ph
                {
                    let fx = (hx - px0) as f64 / (pw - 1).max(1) as f64;
                    let fy = (hy - py0) as f64 / (ph - 1).max(1) as f64;
                    let xv = x_min + fx * (x_max - x_min);
                    let yv = y_max - fy * (y_max - y_min);
                    self.surface.fill_rect(hx, py0, 1, ph, grid_col);
                    let coord = if let Some(sn) = &snap {
                        if let Some(sl) = sn.slope {
                            alloc::format!("{}: ({:.3}, {:.3}) m={sl:.3}", sn.label, sn.x, sn.y)
                        } else {
                            alloc::format!("{}: ({:.3}, {:.3})", sn.label, sn.x, sn.y)
                        }
                    } else {
                        alloc::format!("x={xv:.3}, y={yv:.3}")
                    };
                    self.text(
                        px0 + 4,
                        py0 + small + 2,
                        &coord,
                        solid(theme.text, 255),
                        Face::Small,
                        px0 + pw - 4,
                    );
                }
            }

            // Bottom resize grip bar below the plot (drag down to expand, drag up to shrink).
            let div_hot = self
                .hover_point
                .is_some_and(|(hx, hy)| self.calc_plot_divider_at(hx, hy));
            let grip_top = plot_bottom - grip_h;
            let cx = panel_left + panel_w / 2;
            if div_hot {
                self.surface.fill_rect(
                    panel_left + 1,
                    grip_top,
                    panel_w - 2,
                    grip_h,
                    solid(theme.accent, 34),
                );
                let gw = 38.min((panel_w - 16).max(12));
                self.surface.fill_round_rect(
                    cx - gw / 2,
                    div_y - 2,
                    gw,
                    2,
                    1,
                    solid(theme.accent, 245),
                );
                self.surface.fill_round_rect(
                    cx - gw / 2,
                    div_y + 1,
                    gw,
                    2,
                    1,
                    solid(theme.accent, 245),
                );
            } else {
                let gw = 28.min((panel_w - 16).max(10));
                self.surface
                    .fill_rect(cx - gw / 2, div_y - 2, gw, 1, solid(theme.dim, 175));
                self.surface
                    .fill_rect(cx - gw / 2, div_y + 1, gw, 1, solid(theme.dim, 175));
            }
        }

        if !footer_text.is_empty() {
            let fy = panel_top + panel_h - 6;
            self.surface.fill_rect(
                panel_left + 1,
                body_top + body_h + plot_h,
                panel_w - 2,
                1,
                solid(theme.border, 140),
            );
            self.text(
                panel_left + pad_in,
                fy,
                footer_text,
                if pane.signature_hint.is_some() {
                    solid(theme.accent, 255)
                } else {
                    solid(theme.dim, 235)
                },
                Face::Small,
                panel_left + panel_w - pad_in,
            );
        }
    }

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
        lang: Lang,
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
        let badge = preview.status_badge(lang);
        let title = alloc::format!(
            "{}  {badge}",
            rgy_launcher::text::fill(text.notice_preview_title, &[&preview.title])
        );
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
        // Use model `preview_line_height` to match window height and Windows renderer.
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
    /// Draws a rounded border row-by-row matching `corner_inset` (unlike `stroke_round_rect`).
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

/// Loads the three FreeType faces scaled for `scale` percent.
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

/// Horizontal corner arc inset for `row` using integer sqrt.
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
/// Maps sparkline block characters `▁`..`█` to levels `1..=8` (else `0`).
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
fn solid(c: Rgb, a: u8) -> u32 {
    argb(a, c.r, c.g, c.b)
}
/// Blends a pixel with `coverage` modulating the colour's alpha.
fn blend_at(surface: &mut Surface, x: i32, y: i32, colour: u32, coverage: u8) {
    let a = (((colour >> 24) & 0xff) * coverage as u32) / 255;
    surface.blend(x, y, (colour & 0x00ff_ffff) | (a << 24));
}

/// Scales and alpha-blends a square ARGB icon at `model_size` using nearest neighbor.
#[allow(dead_code)]
fn blit_argb_icon(
    surface: &mut Surface,
    x: i32,
    y: i32,
    model_size: u32,
    img: &rgy_launcher::IconImage,
) {
    let device = surface.px(model_size as i32).max(1) as u32;
    let scaled = img.scaled(device.min(64));
    let side = scaled.width as i32;
    let (left, top) = (surface.px(x), surface.px(y));
    for row in 0..side {
        for col in 0..side {
            let colour = scaled.pixels[(row * side + col) as usize];
            if colour >> 24 == 0 {
                continue;
            }
            surface.blend(left + col, top + row, colour);
        }
    }
}

fn draw_styled_icon(
    surface: &mut Surface,
    x: i32,
    y: i32,
    kind: IconKind,
    style: rgy_launcher::IconStyle,
    colour: u32,
) {
    match style {
        rgy_launcher::IconStyle::Minimal | rgy_launcher::IconStyle::Mono => match kind {
            IconKind::Folder => {
                surface.fill_rect(x, y + 2, 6, 2, colour);
                surface.stroke_round_rect(x, y + 4, 15, 10, 0, 1, colour);
            }
            IconKind::Document | IconKind::File => {
                surface.stroke_round_rect(x + 3, y + 1, 10, 14, 0, 1, colour);
                if kind == IconKind::Document {
                    surface.fill_rect(x + 5, y + 5, 6, 1, colour);
                    surface.fill_rect(x + 5, y + 8, 6, 1, colour);
                    surface.fill_rect(x + 5, y + 11, 4, 1, colour);
                }
            }
            IconKind::Image => {
                surface.stroke_round_rect(x + 2, y + 3, 12, 10, 0, 1, colour);
                surface.fill_rect(x + 5, y + 6, 2, 2, colour);
                surface.fill_rect(x + 4, y + 10, 8, 1, colour);
            }
            IconKind::Video => {
                surface.stroke_round_rect(x + 2, y + 3, 12, 10, 0, 1, colour);
                surface.fill_rect(x + 7, y + 6, 1, 4, colour);
                surface.fill_rect(x + 8, y + 7, 1, 2, colour);
            }
            IconKind::Audio => {
                surface.fill_rect(x + 4, y + 10, 3, 3, colour);
                surface.fill_rect(x + 7, y + 3, 1, 8, colour);
                surface.fill_rect(x + 7, y + 3, 4, 1, colour);
            }
            IconKind::Application => {
                surface.stroke_round_rect(x + 2, y + 3, 12, 10, 0, 1, colour);
                surface.fill_rect(x + 2, y + 5, 12, 1, colour);
                surface.fill_rect(x + 5, y + 8, 2, 1, colour);
                surface.fill_rect(x + 8, y + 8, 3, 1, colour);
            }
        },
        rgy_launcher::IconStyle::Rounded => {
            let faint = (colour & 0x00ff_ffff) | 0x4500_0000;
            surface.fill_round_rect(x + 1, y + 2, 14, 12, 3, faint);
            surface.stroke_round_rect(x + 1, y + 2, 14, 12, 3, 1, colour);
            match kind {
                IconKind::Folder => surface.fill_rect(x + 2, y + 1, 5, 2, colour),
                IconKind::Document => {
                    surface.fill_rect(x + 4, y + 6, 8, 1, colour);
                    surface.fill_rect(x + 4, y + 9, 6, 1, colour);
                }
                IconKind::Image => surface.fill_rect(x + 5, y + 6, 3, 3, colour),
                IconKind::Video => {
                    surface.fill_rect(x + 6, y + 6, 1, 4, colour);
                    surface.fill_rect(x + 7, y + 7, 1, 2, colour);
                }
                IconKind::Audio => surface.fill_rect(x + 6, y + 5, 3, 6, colour),
                IconKind::Application => surface.fill_rect(x + 3, y + 5, 10, 1, colour),
                IconKind::File => surface.fill_rect(x + 5, y + 7, 6, 1, colour),
            }
        }
        _ => draw_icon(surface, x, y, kind, colour),
    }
}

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
/// Draws a 16x16 fallback vector icon for `kind`.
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

    #[test]
    fn the_bitmap_font_still_draws_when_typography_is_missing() {
        let mut r = Renderer::new(200, 120);
        let before = r.surface.pixels.clone();
        let pen = r.text(10, 40, "report", argb(255, 255, 255, 255), Face::Small, 200);
        assert!(pen > 0, "the line advanced");
        assert_ne!(r.surface.pixels, before, "something was drawn");
    }

    /// Regression: caret follows `view.caret` instead of always sitting at end of text.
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

    /// Regression: `view.rows` is already windowed, so `view.top` must not shift rows again.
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
        for y in 0..60 {
            for x in 76..80 {
                assert_eq!(r.surface.get(x, y), 0, "painted past the clip at {x},{y}");
            }
        }
    }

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

    /// Uses the built-in bitmap font for host-independent ink-box measurements.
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
        // Allow <= 2px rounding difference on 8-unit bitmap cells at 150%.
        assert!(
            (w150 as i64 * 2 - w100 as i64 * 3).abs() <= 2,
            "the ink's box is half again as wide: {w150} against {w100}"
        );
        assert!(
            (h150 as i64 * 2 - h100 as i64 * 3).abs() <= 2,
            "the ink's box is half again as tall: {h150} against {h100}"
        );
    }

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
        let single = View {
            tabs: vec!["all".to_string()],
            ..View::default()
        };
        assert_eq!(r.tab_at(first_left + 1, y, &single), None);
    }

    #[test]
    fn the_plus_is_where_the_layout_says_it_is() {
        let view = View {
            tabs: vec!["all".to_string(), "pdf".to_string()],
            ..View::default()
        };
        let mut r = Renderer::new(400, 200);
        let _ = r.draw(&view, Lang::English);
        let (left, right, top, bottom) = r.new_tab_box(&view).expect("two tabs draw a +");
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
        let strip = r.strip_of(&view).expect("two tabs draw a strip");
        let (_, last_right) = strip.tabs[strip.tabs.len() - 1];
        assert!(last_right < left, "the + is past the last tab");
        assert!(
            !r.new_tab_at(last_right + 1, y, &view),
            "between the last tab and the +"
        );
    }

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
        for x in right..(l.content_left() + l.content_width()) as i32 {
            assert!(!r.new_tab_at(x, y, &view), "({x}, {y}) is not the +");
        }
    }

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
        let mut none = Renderer::new(400, 200);
        let _ = none.draw(&View::default(), Lang::English);
        assert_eq!(
            r.surface.pixels, none.surface.pixels,
            "one tab draws nothing where the + would be"
        );
    }

    #[test]
    fn the_plus_is_one_dim_glyph_inside_its_box() {
        let view = View {
            tabs: vec!["all".to_string(), "pdf".to_string()],
            ..View::default()
        };
        let mut r = Renderer::new(400, 200);
        let (left, right, top, bottom) = r.new_tab_box(&view).expect("two tabs draw a +");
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
        let strip_y = l.tabs_top() as i32 + 2;
        assert!(
            r.new_tab_at(l.new_tab_left() as i32, strip_y, &view),
            "that point is the +"
        );
        assert!(!r.field_at(l.new_tab_left() as i32, strip_y, &view));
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
        let panel_start = (rgy_launcher::layout::Layout::default().list_top() as usize) * 400;
        assert_eq!(
            &a.surface.pixels[panel_start..],
            &b.surface.pixels[panel_start..],
            "the dialog panel uses the settings panel's picture"
        );
        assert_ne!(
            &a.surface.pixels[..panel_start],
            &b.surface.pixels[..panel_start],
            "the main search bar hides its caret while NewTab is open"
        );
        let mut plain = Renderer::new(400, 300);
        let _ = plain.draw(&View::default(), Lang::English);
        assert_ne!(
            a.surface.pixels, plain.surface.pixels,
            "and it is not a picture with no panel"
        );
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

    fn starred_view() -> View {
        View {
            rows: vec![
                rgy_launcher::Row::new("/a/one.txt".to_string(), 0).with_starred(true),
                rgy_launcher::Row::new("/a/two.txt".to_string(), 0),
            ],
            ..View::default()
        }
    }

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
        let panel = View {
            mode: Mode::Settings,
            settings: vec![("theme".to_string(), "warm".to_string())],
            ..starred_view()
        };
        assert!(r.star_box(&panel, 0).is_none(), "the panel covers the rows");
        assert_eq!(r.star_at(300, 150, &panel), None, "and nothing is hittable");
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
                    ..Preview::default()
                }),
                ..View::default()
            };
            r.draw(&view, Lang::English);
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

    #[test]
    fn sharp_corners_paint_opaque_origin_while_rounded_leaves_it_transparent() {
        let mut r_sharp = Renderer::new(400, 120);
        let sharp_view = View {
            corners: rgy_launcher::CornerStyle::Sharp,
            ..View::default()
        };
        r_sharp.draw(&sharp_view, Lang::English);
        assert_eq!(
            (r_sharp.surface.get(0, 0) >> 24) & 0xFF,
            255,
            "sharp corners must paint an opaque pixel at (0, 0)"
        );

        let mut r_round = Renderer::new(400, 120);
        let round_view = View {
            corners: rgy_launcher::CornerStyle::Rounded,
            ..View::default()
        };
        r_round.draw(&round_view, Lang::English);
        assert_eq!(
            (r_round.surface.get(0, 0) >> 24) & 0xFF,
            0,
            "rounded corners must leave (0, 0) transparent"
        );
    }

    #[test]
    fn hover_new_tab_pill_draws_and_hits_only_with_single_tab_ctrl_alt_and_hover() {
        let mut r = Renderer::new(480, 120);
        let mut view = View {
            tabs: vec![String::from("All")],
            mode: Mode::Typing,
            ..View::default()
        };

        // Visible when 1 tab + Typing + Ctrl+Alt + hover.
        r.set_overlay(Some((100, 20)), None, false);
        r.set_ctrl_alt(true);
        r.draw(&view, Lang::English);
        let (rx, ry, rw, rh) = r.hover_new_tab_rect.expect("hover + pill rect");
        assert!(r.hover_new_tab_at(rx + rw / 2, ry + rh / 2));
        assert!(!r.hover_new_tab_at(rx - 4, ry + rh / 2));

        // Hidden without Ctrl+Alt.
        r.set_ctrl_alt(false);
        r.draw(&view, Lang::English);
        assert!(r.hover_new_tab_rect.is_none());
        assert!(!r.hover_new_tab_at(rx + rw / 2, ry + rh / 2));

        // Hidden without hover.
        r.set_ctrl_alt(true);
        r.set_overlay(None, None, false);
        r.draw(&view, Lang::English);
        assert!(r.hover_new_tab_rect.is_none());

        // Hidden in Settings.
        r.set_overlay(Some((100, 20)), None, false);
        view.mode = Mode::Settings;
        r.draw(&view, Lang::English);
        assert!(r.hover_new_tab_rect.is_none());

        // Hidden when 2+ tabs exist (tab strip already visible).
        view.mode = Mode::Typing;
        view.tabs.push(String::from("Code"));
        r.draw(&view, Lang::English);
        assert!(r.hover_new_tab_rect.is_none());
    }

    #[test]
    fn rgxy_calculator_pane_renders_and_maps_result_clicks() {
        let mut r = Renderer::new(680, 260);
        let sheet = rgy_launcher::evaluate_calc_sheet("1 + 1\nans * 3").expect("sheet");
        let mut results_box = rgy_launcher::Query::of(&sheet.results_text);
        results_box.select_all();
        let view = View {
            query: "1 + 1\nans * 3".to_string(),
            calc_pane: Some(rgy_launcher::CalcPaneView {
                lines: sheet.lines,
                results_box,
                results_focused: true,
                scroll: 0,
                active_line: 0,
                footer: sheet.summary,
                theme: Some(rgy_launcher::Theme::OPAL),
                syntax: Some(rgy_launcher::CasSyntax::Dracula.colors(rgy_launcher::Theme::OPAL)),
                draft_name: Some("test.txt".to_string()),
                draft_dirty: false,
                diagnostics: Vec::new(),
                signature_hint: None,
                plot: None,
                plot_expanded: false,
                plot_height: 0,
                plot_view: rgy_launcher::PlotViewState::default(),
                plot_gpu_frame: None,
                plot_backend: None,
                plot_focused: false,
                skin: None,
            }),
            ..View::default()
        };
        r.draw(&view, Lang::English);
        let (rx, ry, rw, rh) = r.calc_results_rect.expect("results rect painted");
        assert!(r.calc_results_at(rx + 4, ry + 4));
        assert!(!r.calc_results_at(rx - 10, ry + 4));
        let (lx, ly, lw, lh) = r.calc_load_rect.expect("load icon rect painted");
        let (sx, sy, sw, sh) = r.calc_save_rect.expect("save icon rect painted");
        assert!(r.calc_load_at(lx + lw / 2, ly + lh / 2));
        assert!(!r.calc_load_at(sx + sw / 2, sy + sh / 2));
        assert!(r.calc_save_at(sx + sw / 2, sy + sh / 2));
        assert!(sx > lx, "save icon sits to the right of load icon");
        let idx_line0 = r
            .calc_index_at(rx + 10, ry + 4, &sheet.results_text)
            .expect("line 0 hit");
        let idx_line1 = r
            .calc_index_at(rx + 10, ry + 4 + r.calc_line_height, &sheet.results_text)
            .expect("line 1 hit");
        assert!(idx_line1 > idx_line0, "{idx_line0} vs {idx_line1}");
        let _ = (rw, rh);
    }

    #[test]
    fn rgxy_calculator_splits_right_when_matching_rows_exist() {
        let mut r = Renderer::new(680, 260);
        let sheet = rgy_launcher::evaluate_calc_sheet("25+37").expect("sheet");
        let view = View {
            query: "25+37".to_string(),
            rows: vec![rgy_launcher::Row::new(
                "C:/tmp/BellSoft/LibericaJRE/25/Full/25+37".to_string(),
                0,
            )],
            calc_pane: Some(rgy_launcher::CalcPaneView {
                lines: sheet.lines,
                results_box: rgy_launcher::Query::of(&sheet.results_text),
                results_focused: false,
                scroll: 0,
                active_line: 0,
                footer: sheet.summary,
                theme: None,
                syntax: None,
                draft_name: None,
                draft_dirty: false,
                diagnostics: Vec::new(),
                signature_hint: None,
                plot: None,
                plot_expanded: false,
                plot_height: 0,
                plot_view: rgy_launcher::PlotViewState::default(),
                plot_gpu_frame: None,
                plot_backend: None,
                plot_focused: false,
                skin: None,
            }),
            ..View::default()
        };
        r.draw(&view, Lang::English);
        let (rx, _, _, _) = r.calc_results_rect.expect("split calc painted");
        assert!(
            rx >= (680 * 52) / 100,
            "expected calculator results box in right half, got x={rx}"
        );
    }

    /// The calculator's view with the plot its sheet carries, as the GUI builds it:
    fn plotted_view(
        sheet: &rgy_launcher::CalcSheet,
        frame: Option<rgy_launcher::PlotCanvas>,
        backend: Option<&'static str>,
    ) -> View {
        let mut results_box = rgy_launcher::Query::of(&sheet.results_text);
        results_box.select_all();
        View {
            query: "plot(sin(x))".to_string(),
            calc_pane: Some(rgy_launcher::CalcPaneView {
                lines: sheet.lines.clone(),
                results_box,
                results_focused: true,
                scroll: 0,
                active_line: 0,
                footer: sheet.summary.clone(),
                theme: Some(rgy_launcher::Theme::OPAL),
                syntax: None,
                draft_name: None,
                draft_dirty: false,
                diagnostics: Vec::new(),
                signature_hint: None,
                plot: sheet.plot.clone(),
                plot_expanded: false,
                plot_height: 0,
                plot_view: rgy_launcher::PlotViewState::default(),
                plot_gpu_frame: frame,
                plot_backend: backend,
                plot_focused: false,
                skin: None,
            }),
            ..View::default()
        }
    }

    /// A colour no palette of the theme has, so that finding it is finding the frame.
    const FRAME_COLOUR: u32 = 0xFF01_FE03;

    /// How many pixels of the canvas are the frame's colour, against the canvas's area.
    fn frame_share(r: &Renderer) -> (usize, usize) {
        let size = r
            .calc_plot_size()
            .expect("the picture says the size of its canvas");
        let (x, y, _, _) = r.calc_plot_canvas_rect().expect("the canvas has a place");
        let (left, top) = (r.surface.px(x), r.surface.px(y));
        let mut found = 0;
        for dy in 0..size.height as i32 {
            for dx in 0..size.width as i32 {
                if r.surface.get(left + dx, top + dy) == FRAME_COLOUR {
                    found += 1;
                }
            }
        }
        (found, (size.width * size.height) as usize)
    }

    fn is_the_frame(share: (usize, usize)) -> bool {
        share.0 * 10 >= share.1 * 9
    }

    fn is_not_the_frame(share: (usize, usize)) -> bool {
        share.0 * 10 <= share.1
    }

    #[test]
    fn a_gpu_frame_is_placed_only_in_the_size_of_the_canvas_the_picture_painted() {
        let mut r = Renderer::new(680, 460);
        let sheet = rgy_launcher::evaluate_calc_sheet("plot(sin(x))").expect("sheet");
        assert!(sheet.plot.is_some(), "the sheet carries a plot");

        // Nothing was asked of the GPU yet: the software's picture, and the size it was painted at -- the surface's own pixels, at the surface's own scale.
        r.draw(&plotted_view(&sheet, None, None), Lang::English);
        let (cx, cy, cw, ch) = r.calc_plot_copy_rect.expect("copy icon rect painted");
        let (ex, ey, ew, eh) = r.calc_plot_expand_rect.expect("expand icon rect painted");
        let (lx, _, _, _) = r.calc_load_rect.expect("load icon rect painted");
        assert!(r.calc_plot_copy_at(cx + cw / 2, cy + ch / 2));
        assert!(r.calc_plot_expand_at(ex + ew / 2, ey + eh / 2));
        assert!(cx < ex && ex < lx, "copy sits left of expand, left of load");
        let canvas = r
            .calc_plot_size()
            .expect("the picture says the size of its canvas");
        assert!(canvas.width >= 24 && canvas.height >= 20, "{canvas:?}");
        assert_eq!(canvas.scale, r.surface.scale);
        assert!(is_not_the_frame(frame_share(&r)));

        // A curve has its legend either way, so the badge moves nothing.
        r.draw(&plotted_view(&sheet, None, Some("CPU")), Lang::English);
        assert_eq!(r.calc_plot_size(), Some(canvas));

        // A frame the size of the canvas is the picture.
        let frame = rgy_launcher::PlotCanvas::new(canvas.width, canvas.height, FRAME_COLOUR);
        r.draw(
            &plotted_view(&sheet, Some(frame), Some("GPU")),
            Lang::English,
        );
        assert!(
            is_the_frame(frame_share(&r)),
            "a frame the size of the canvas is placed"
        );

        // One pixel off, in either direction on either axis: not placed, and the software's picture is there instead.
        for (width, height) in [
            (canvas.width + 1, canvas.height),
            (canvas.width - 1, canvas.height),
            (canvas.width, canvas.height + 1),
            (canvas.width, canvas.height - 1),
        ] {
            let frame = rgy_launcher::PlotCanvas::new(width, height, FRAME_COLOUR);
            r.draw(
                &plotted_view(&sheet, Some(frame), Some("GPU")),
                Lang::English,
            );
            assert!(
                is_not_the_frame(frame_share(&r)),
                "a {width}x{height} frame is not the {canvas:?} canvas and is not placed"
            );
        }

        // No plot, no canvas -- and the picture says that too.
        let mut unplotted = plotted_view(&sheet, None, None);
        unplotted.calc_pane.as_mut().expect("the pane").plot = None;
        r.draw(&unplotted, Lang::English);
        assert_eq!(r.calc_plot_size(), None);
        assert!(r.calc_plot_canvas_rect().is_none());
    }

    #[test]
    fn the_badge_s_legend_line_moves_the_canvas_and_the_picture_says_so() {
        let mut r = Renderer::new(680, 460);
        let sheet = rgy_launcher::evaluate_calc_sheet("plot3d(sin(x)*cos(y))").expect("sheet");
        assert_eq!(
            sheet.plot.as_ref().expect("the sheet carries a plot").kind,
            rgy_launcher::CalcPlotKind::Surface3D
        );

        // A surface has no legend until a backend is named, and the legend's line is room the canvas gives up: the canvas the picture paints with the badge is
        r.draw(&plotted_view(&sheet, None, None), Lang::English);
        let bare = r
            .calc_plot_size()
            .expect("the picture says the size of its canvas");
        r.draw(&plotted_view(&sheet, None, Some("GPU")), Lang::English);
        let with_badge = r
            .calc_plot_size()
            .expect("the picture says the size of its canvas");
        assert_eq!(with_badge.width, bare.width);
        assert!(
            with_badge.height < bare.height,
            "the legend line is room the canvas gives up: {with_badge:?} against {bare:?}"
        );

        // So the frame asked for in the size the picture had before is refused ...
        let stale = rgy_launcher::PlotCanvas::new(bare.width, bare.height, FRAME_COLOUR);
        r.draw(
            &plotted_view(&sheet, Some(stale), Some("GPU")),
            Lang::English,
        );
        assert!(
            is_not_the_frame(frame_share(&r)),
            "a frame of the canvas that was is not placed"
        );

        // ... and the one asked for in the size the picture then reported is the picture.
        let frame =
            rgy_launcher::PlotCanvas::new(with_badge.width, with_badge.height, FRAME_COLOUR);
        r.draw(
            &plotted_view(&sheet, Some(frame), Some("GPU")),
            Lang::English,
        );
        assert!(is_the_frame(frame_share(&r)));
    }

    #[test]
    fn cas_plot_resize_grip_sits_below_canvas_and_reports_full_plot_height() {
        let mut r = Renderer::new(680, 420);
        let sheet = rgy_launcher::evaluate_calc_sheet("plot(sin(x))").expect("sheet");
        r.draw(&plotted_view(&sheet, None, None), Lang::English);

        let (cx, cy, cw, ch) = r.calc_plot_canvas_rect().expect("plot canvas rect");
        let plot_h = r.calc_plot_current_height().expect("current plot height");
        assert!(
            u32::from(plot_h) >= rgy_launcher::layout::PLOT_MIN_HEIGHT,
            "plot_h={plot_h}"
        );

        let mid_x = cx + cw / 2;
        // Top of the plot and inside the canvas must NOT trigger the resize divider.
        assert!(!r.calc_plot_divider_at(mid_x, cy - 8));
        assert!(!r.calc_plot_divider_at(mid_x, cy + ch / 2));

        // The bottom grip bar lies strictly below `cy + ch` and hits cleanly.
        let mut hit_y = None;
        for y in (cy + ch)..(cy + ch + 40) {
            if r.calc_plot_divider_at(mid_x, y) {
                hit_y = Some(y);
                break;
            }
        }
        let grip_y = hit_y.expect("bottom resize grip bar must be hit-testable below plot canvas");
        assert!(
            grip_y >= cy + ch,
            "grip_y={grip_y} must sit below canvas bottom {}",
            cy + ch
        );
    }
}
