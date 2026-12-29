// SPDX-License-Identifier: AGPL-3.0-only

//! GDI overlay painter: text runs are measured and drawn per color.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use rgy_launcher::app::TAB_STRIP_HEIGHT;
use rgy_launcher::latency::Latency;
use rgy_launcher::layout::{
    PANEL_INSET, SCALE_PERCENT, SIDE_BAR_ENTRY_HEIGHT, SIDE_BAR_MINIMUM_ENTRY_HEIGHT,
    SIDE_BAR_WIDTH, device_pixels,
};
use rgy_launcher::results::IconKind;
use rgy_launcher::text::{Lang, Text};
use rgy_launcher::theme::Theme;
use rgy_launcher::{Layout, Mode, Preview, Row};

use crate::window::View;

use crate::win::*;

/// Paint palette in Win32 `0x00BBGGRR` format, converted from `Theme` via [`Colours::of`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colours {
    pub text: u32,
    pub dim: u32,
    pub match_: u32,
    pub selected: u32,
    pub hover: u32,
    pub accent: u32,
    pub latency: u32,
    pub backdrop: u32,
    pub border: u32,
    pub background_blue: u8,
    pub background_green: u8,
    pub background_red: u8,
}

impl Colours {
    /// Default warm palette; `dim` and `selected` were lifted to meet the contrast gate (2026-12-15).
    pub const WARM: Colours = Colours {
        text: 0x00F5_F2F0,
        dim: 0x00A7_9F9B,
        match_: 0x00FF_B478,
        selected: 0x003B_3533,
        hover: 0x0028_2322,
        accent: 0x00FF_965A,
        latency: 0x008B_D977,
        backdrop: 0x0018_1514,
        border: 0x0042_3C3A,
        background_blue: 0x18,
        background_green: 0x15,
        background_red: 0x14,
    };

    /// Convert a `Theme` to GDI `0x00BBGGRR` words and separate background channels.
    pub fn of(theme: &Theme) -> Colours {
        Colours {
            text: theme.text.bgr(),
            dim: theme.dim.bgr(),
            match_: theme.matched.bgr(),
            selected: theme.selected.bgr(),
            hover: theme.hover.bgr(),
            accent: theme.accent.bgr(),
            latency: theme.good.bgr(),
            backdrop: theme.background.bgr(),
            border: theme.border.bgr(),
            background_blue: theme.background.b,
            background_green: theme.background.g,
            background_red: theme.background.r,
        }
    }
}

const DT_LEFT: u32 = 0x0000_0000;
const DT_SINGLELINE: u32 = 0x0000_0020;
const DT_NOPREFIX: u32 = 0x0000_0800;
const DT_END_ELLIPSIS: u32 = 0x0000_8000;
/// Clip `ExtTextOutW` output to the given rectangle.
const ETO_CLIPPED: u32 = 0x0004;

const ICON_SIZE: i32 = 16;

/// Icon width plus gap (window-only, excluded from model layout).
const GUTTER: i32 = ICON_SIZE + 8;

/// Convert model units to device pixels at `scale` (percent).
fn px(scale: u32, units: i32) -> i32 {
    let scaled = device_pixels(units.unsigned_abs(), scale) as i32;
    if units < 0 { -scaled } else { scaled }
}

const ICON_CACHE_LIMIT: usize = 128;

const VARIABLE_FACE: &str = "Segoe UI Variable Text";
const FALLBACK_FACE: &str = "Segoe UI";

/// Persistent GDI fonts owned by the window (GDI refuses to delete a selected font).
pub struct Fonts {
    field: HFONT,
    row: HFONT,
    folder: HFONT,
    mark: core::cell::RefCell<Option<(u32, rgy_launcher::mark::Mark)>>,
    cas_font: core::cell::RefCell<Option<(String, i32, HFONT)>>,
}

impl Fonts {
    /// Create fonts scaled to `scale` percent (DPI-aware processes do not auto-scale `CreateFontW`).
    pub fn new(scale: u32) -> Fonts {
        let face = face();
        Fonts {
            field: font(font_height(17, scale), FW_SEMIBOLD, face),
            row: font(font_height(15, scale), FW_NORMAL, face),
            folder: font(font_height(13, scale), FW_NORMAL, face),
            mark: core::cell::RefCell::new(None),
            cas_font: core::cell::RefCell::new(None),
        }
    }

    fn cas_body_font(&self, family: Option<&str>, size_px: Option<u8>, scale: u32) -> HFONT {
        let clean_fam = family.map(str::trim).filter(|s| {
            !s.is_empty() && !s.eq_ignore_ascii_case("inherit") && !s.eq_ignore_ascii_case("auto")
        });
        if clean_fam.is_none() && size_px.is_none() {
            return self.row;
        }
        let target_face: &str = match clean_fam {
            Some(s) => s,
            None => face(),
        };
        let units = size_px.map(i32::from).unwrap_or(15);
        let height = font_height(units, scale);
        let mut cached = self.cas_font.borrow_mut();
        if let Some((ref f, h, handle)) = *cached
            && f == target_face
            && h == height
        {
            return handle;
        }
        if let Some((_, _, old)) = cached.take() {
            unsafe {
                DeleteObject(old);
            }
        }
        let created = font(height, FW_NORMAL, target_face);
        if created.is_null() {
            return self.row;
        }
        *cached = Some((String::from(target_face), height, created));
        created
    }

    fn star_mark(&self, side: u32) -> core::cell::Ref<'_, rgy_launcher::mark::Mark> {
        {
            let mut cached = self.mark.borrow_mut();
            if cached.as_ref().is_none_or(|(s, _)| *s != side) {
                *cached = Some((side, rgy_launcher::mark::Mark::new(side)));
            }
        }
        core::cell::Ref::map(self.mark.borrow(), |opt| &opt.as_ref().unwrap().1)
    }
}

impl Default for Fonts {
    fn default() -> Fonts {
        Fonts::new(SCALE_PERCENT)
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.field);
            DeleteObject(self.row);
            DeleteObject(self.folder);
            if let Some((_, _, cas)) = self.cas_font.borrow_mut().take() {
                DeleteObject(cas);
            }
        }
    }
}

fn font_height(units: i32, scale: u32) -> i32 {
    device_pixels(units.unsigned_abs(), scale) as i32
}

fn font(height: i32, weight: i32, face: &str) -> HFONT {
    let mut name: Vec<u16> = face.encode_utf16().collect();
    name.resize(32, 0);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            name.as_ptr(),
        )
    }
}

fn face_for(gave_the_variable_face: bool) -> &'static str {
    if gave_the_variable_face {
        VARIABLE_FACE
    } else {
        FALLBACK_FACE
    }
}

/// Probe `VARIABLE_FACE` via `GetTextFaceW`; fall back to `FALLBACK_FACE` if GDI substitutes another.
fn face() -> &'static str {
    match platform_face(VARIABLE_FACE) {
        Some(given) => face_for(given.eq_ignore_ascii_case(VARIABLE_FACE)),
        None => VARIABLE_FACE,
    }
}

fn platform_face(asked: &str) -> Option<String> {
    let probe = font(15, FW_NORMAL, asked);
    let given = face_of(probe);
    unsafe {
        DeleteObject(probe);
    }
    given
}

/// Query the realized typeface name selected into a screen DC via `GetTextFaceW`.
fn face_of(font: HFONT) -> Option<String> {
    unsafe {
        let hdc = GetDC(core::ptr::null_mut());
        if hdc.is_null() {
            return None;
        }
        let stock = select(hdc, font);
        let mut buf: [u16; 64] = [0; 64];
        let got = GetTextFaceW(hdc, buf.len() as i32, buf.as_mut_ptr());
        select(hdc, stock);
        ReleaseDC(core::ptr::null_mut(), hdc);
        if got == 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

/// Bounded cache of shell-owned `HICON` handles (destroyed on eviction and drop).
pub struct Icons {
    icons: BTreeMap<String, Option<HICON>>,
    order: VecDeque<String>,
    /// Per-kind fallback icons for files without a shell icon.
    kinds: BTreeMap<&'static str, Option<HICON>>,
    scaled_custom: BTreeMap<(u64, u32, Option<u32>), rgy_launcher::IconImage>,
}

impl Icons {
    pub fn new() -> Icons {
        Icons {
            icons: BTreeMap::new(),
            order: VecDeque::new(),
            kinds: BTreeMap::new(),
            scaled_custom: BTreeMap::new(),
        }
    }

    /// Return a cached scaled (and optionally monochrome-tinted) custom icon image.
    pub fn get_scaled_custom(
        &mut self,
        img: &rgy_launcher::IconImage,
        side: u32,
        tint: Option<rgy_launcher::Rgb>,
    ) -> &rgy_launcher::IconImage {
        let clamped = side.clamp(1, 64);
        let apply_tint = tint.filter(|_| img.is_monochrome());
        let tint_key = apply_tint.map(|c| ((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32);
        let key = (img.cache_hash(), clamped, tint_key);
        if self.scaled_custom.len() >= 128 && !self.scaled_custom.contains_key(&key) {
            self.scaled_custom.clear();
        }
        self.scaled_custom.entry(key).or_insert_with(|| {
            let scaled = img.scaled(clamped);
            match apply_tint {
                Some(rgb) => scaled.tinted(rgb),
                None => scaled,
            }
        })
    }

    /// Return the cached shell icon for `row`, falling back to its kind icon.
    pub fn get(&mut self, row: &Row) -> Option<HICON> {
        let kind = row.icon().kind;
        let source = icon_source_for(row);
        let key = source.key();
        if let Some(icon) = self.icons.get(key.as_str()).copied() {
            return match icon {
                Some(icon) => Some(icon),
                None => self.kind_icon(kind),
            };
        }
        let icon = shell_icon(&source);
        self.remember(key, icon);
        match icon {
            Some(icon) => Some(icon),
            None => self.kind_icon(kind),
        }
    }

    /// Insert an icon, evicting and destroying the oldest handle at `ICON_CACHE_LIMIT`.
    fn remember(&mut self, key: String, icon: Option<HICON>) {
        if self.order.len() >= ICON_CACHE_LIMIT
            && let Some(oldest) = self.order.pop_front()
            && let Some(Some(icon)) = self.icons.remove(&oldest)
        {
            unsafe {
                DestroyIcon(icon);
            }
        }
        self.order.push_back(key.clone());
        self.icons.insert(key, icon);
    }

    /// Fetch and cache the fallback icon for `kind` (`Folder` has none).
    fn kind_icon(&mut self, kind: IconKind) -> Option<HICON> {
        if kind == IconKind::Folder {
            return None;
        }
        let name = kind_name(kind);
        if let Some(icon) = self.kinds.get(name).copied() {
            return icon;
        }
        let icon = shell_icon(&IconSource {
            name: name.to_string(),
            attributes: FILE_ATTRIBUTE_NORMAL,
        });
        self.kinds.insert(name, icon);
        icon
    }
}

impl Default for Icons {
    fn default() -> Icons {
        Icons::new()
    }
}

impl Drop for Icons {
    fn drop(&mut self) {
        for icon in self.icons.values().flatten() {
            unsafe {
                DestroyIcon(*icon);
            }
        }
        for icon in self.kinds.values().flatten() {
            unsafe {
                DestroyIcon(*icon);
            }
        }
    }
}

struct IconSource {
    name: String,
    attributes: u32,
}

impl IconSource {
    /// The key the icon is kept under: lowercased extension (sharing one handler icon across `.rs`/`.pdf`/etc.), full lowercased name for
    fn key(&self) -> String {
        if self.attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            return FOLDER_NAME.to_string();
        }
        if let Some((stem, ext)) = self.name.rsplit_once('.')
            && !stem.is_empty()
            && !ext.is_empty()
        {
            let lower_ext = ext.to_ascii_lowercase();
            if matches!(
                lower_ext.as_str(),
                "exe" | "lnk" | "ico" | "cur" | "scr" | "url" | "msi" | "cpl"
            ) {
                return self.name.to_ascii_lowercase();
            }
            return alloc::format!(".{lower_ext}");
        }
        self.name.clone()
    }
}

/// Plain dummy name passed with `FILE_ATTRIBUTE_DIRECTORY` (drive roots return drive icons).
const FOLDER_NAME: &str = "folder";

fn icon_source_for(row: &Row) -> IconSource {
    if row.icon().kind == IconKind::Folder {
        return IconSource {
            name: FOLDER_NAME.to_string(),
            attributes: FILE_ATTRIBUTE_DIRECTORY,
        };
    }
    IconSource {
        name: row.name().to_string(),
        attributes: FILE_ATTRIBUTE_NORMAL,
    }
}

fn kind_name(kind: IconKind) -> &'static str {
    match kind {
        IconKind::Folder => FOLDER_NAME,
        IconKind::Document => "document.docx",
        IconKind::Image => "image.png",
        IconKind::Video => "video.mp4",
        IconKind::Audio => "audio.mp3",
        IconKind::Application => "application.exe",
        IconKind::File => "file",
    }
}

// Compile-time ABI check: `SHGetFileInfoW` writes the full `SHFILEINFOW` buffer.
const _: () = assert!(core::mem::size_of::<SHFILEINFOW>() == 696);
const _: () = assert!(core::mem::offset_of!(SHFILEINFOW, hIcon) == 0);
const _: () = assert!(core::mem::offset_of!(SHFILEINFOW, szDisplayName) == 16);
const _: () = assert!(core::mem::offset_of!(SHFILEINFOW, szTypeName) == 536);

/// Fetch the small shell icon via `SHGFI_USEFILEATTRIBUTES` without touching disk.
fn shell_icon(source: &IconSource) -> Option<HICON> {
    let wide: Vec<u16> = source
        .name
        .encode_utf16()
        .chain(core::iter::once(0))
        .collect();
    let mut info = SHFILEINFOW {
        hIcon: core::ptr::null_mut(),
        iIcon: 0,
        dwAttributes: 0,
        szDisplayName: [0; 260],
        szTypeName: [0; 80],
    };
    let got = unsafe {
        SHGetFileInfoW(
            wide.as_ptr(),
            source.attributes,
            &mut info,
            core::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
        )
    };
    if got == 0 || info.hIcon.is_null() {
        None
    } else {
        Some(info.hIcon)
    }
}

fn draw_icon(hdc: HDC, icon: HICON, x: i32, y: i32, size: i32) {
    unsafe {
        DrawIconEx(
            hdc,
            x,
            y,
            icon,
            size,
            size,
            0,
            core::ptr::null_mut(),
            DI_NORMAL,
        );
    }
}

fn split_active_for(view: &View, width: u32, column: bool) -> bool {
    view.preview_split
        && view.preview.is_some()
        && panel_of(view).is_none()
        && !view.rows.is_empty()
        && !column
        && width >= 560
}

fn calc_split_active_for(view: &View, width: u32, column: bool) -> bool {
    view.calc_pane.is_some()
        && panel_of(view).is_none()
        && !view.rows.is_empty()
        && !column
        && width >= 480
}

pub(crate) fn model_of(view: &View) -> Layout {
    // Use default width when unsized (first hidden frame or default tests).
    let width = if view.width == 0 {
        Layout::default().width
    } else {
        view.width
    };
    let column_base = Layout::with_rows(view.rows.len() as u32).with_width(width);
    let column = view.mode == Mode::Menu && column_base.column_fits(view.menu.len() as u32);
    let split = split_active_for(view, width, column);
    let calc_split = calc_split_active_for(view, width, column);
    let row_count = if split {
        (view.rows.len() as u32).max(8)
    } else if calc_split {
        (view.rows.len() as u32).max(6)
    } else if view.calc_banner.is_some() && view.rows.is_empty() && panel_of(view).is_none() {
        1u32
    } else {
        view.rows.len() as u32
    };
    let mut model = Layout::with_rows(row_count)
        .with_width(width)
        .with_input_lines(rgy_launcher::layout::input_lines_of(&view.query));
    if calc_split
        && let Some(pane) = &view.calc_pane
        && pane.plot.is_some()
    {
        let has_footer = !pane.footer.is_empty()
            || pane
                .signature_hint
                .as_deref()
                .is_some_and(|s| !s.is_empty());
        let footer_h = if has_footer {
            model.preview_line_height + 6
        } else {
            6
        };
        let base_body_h = (model.rows * model.row_height)
            .saturating_sub(model.preview_header_height.saturating_add(footer_h));
        model.plot_extra = rgy_launcher::layout::calc_plot_delta_height(
            base_body_h,
            true,
            pane.plot_expanded,
            pane.plot_height,
        )
        .max(0);
    } else if let Some(pane) = &view.calc_pane
        && panel_of(view).is_none()
        && !calc_split
    {
        let base = (pane.lines.len() as u32 + 2).clamp(6, 16);
        if pane.plot.is_some() {
            model.preview = base.max(11);
            let has_footer = !pane.footer.is_empty()
                || pane
                    .signature_hint
                    .as_deref()
                    .is_some_and(|s| !s.is_empty());
            let footer_h = if has_footer {
                model.preview_line_height + 6
            } else {
                6
            };
            let base_body_h = model
                .preview_height()
                .saturating_sub(model.preview_header_height.saturating_add(footer_h));
            model.plot_extra = rgy_launcher::layout::calc_plot_delta_height(
                base_body_h,
                true,
                pane.plot_expanded,
                pane.plot_height,
            );
        } else {
            model.preview = base;
        }
    } else if let Some(preview) = &view.preview
        && !split
        && !calc_split
    {
        model.preview = preview.line_count();
    }
    if let Some(rows) = panel_of(view) {
        let cap = view.panel_visible.max(20) as u32;
        model.panel = (rows.len() as u32).min(cap);
    }
    // Side bar only takes width while `Menu` is active, matching `App::layout`.
    if view.mode == Mode::Menu && model.column_fits(view.menu.len() as u32) {
        model = model.with_side_bar(SIDE_BAR_WIDTH);
    }
    // Match `App::strip_height`: single tab shows no strip.
    model.tabs = if view.tabs.len() >= 2 {
        TAB_STRIP_HEIGHT
    } else {
        0
    };
    model.plus = view.plus;
    model
}

/// Fixed-size inline UTF-8 font face buffer keeping [`Field`] `Copy` without heap allocation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FaceBuf {
    bytes: [u8; 64],
    len: u8,
}

impl Default for FaceBuf {
    fn default() -> Self {
        Self {
            bytes: [0u8; 64],
            len: 0,
        }
    }
}

impl core::fmt::Debug for FaceBuf {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("FaceBuf").field(&self.as_str()).finish()
    }
}

impl FaceBuf {
    fn set(&mut self, value: Option<&str>) {
        self.bytes = [0u8; 64];
        self.len = 0;
        let Some(s) = value else {
            return;
        };
        let n = s.len().min(self.bytes.len());
        let mut end = n;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        self.bytes[..end].copy_from_slice(&s.as_bytes()[..end]);
        self.len = end as u8;
    }

    fn as_str(&self) -> Option<&str> {
        if self.len == 0 {
            return None;
        }
        core::str::from_utf8(&self.bytes[..self.len as usize]).ok()
    }
}

/// Measured field and interactive control rects in client device pixels.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub text_left: i32,
    pub room: i32,
    pub top: i32,
    pub bottom: i32,
    pub base_left: i32,
    pub text_top: i32,
    pub line_height: i32,
    pub first_line: usize,
    pub caret_line: usize,
    /// Whether the painted frame used multiline layout.
    pub multiline: bool,
    pub(crate) settings_tabs: [Rect; 12],
    pub(crate) settings_tab_indices: [u8; 12],
    pub(crate) settings_tab_count: u8,
    pub(crate) settings_filter_rect: Option<Rect>,
    pub(crate) backdrop_banner_rect: Option<Rect>,
    pub(crate) hover_new_tab_rect: Option<Rect>,
    pub(crate) hover_settings_rect: Option<Rect>,
    pub(crate) hover_mode_rect: Option<Rect>,
    pub(crate) calc_results_rect: Option<Rect>,
    pub(crate) calc_load_rect: Option<Rect>,
    pub(crate) calc_save_rect: Option<Rect>,
    pub(crate) calc_text_left: i32,
    pub(crate) calc_text_top: i32,
    pub(crate) calc_line_height: i32,
    pub(crate) calc_scroll: usize,
    pub(crate) calc_plot_copy_rect: Option<Rect>,
    pub(crate) calc_plot_expand_rect: Option<Rect>,
    pub(crate) calc_plot_divider_y: Option<i32>,
    pub(crate) calc_plot_left: i32,
    pub(crate) calc_plot_width: i32,
    pub(crate) calc_plot_top: i32,
    pub(crate) calc_plot_bottom: i32,
    pub(crate) calc_plot_canvas_rect: Option<Rect>,
    pub(crate) calc_scrollbar_rect: Option<Rect>,
    pub(crate) calc_scrollbar_total: usize,
    pub(crate) calc_scrollbar_visible: usize,
    pub(crate) calc_font_family: FaceBuf,
    pub(crate) calc_font_size: Option<u8>,
    pub(crate) calc_scale: u32,
}

/// # Safety `hdc` must be a device context the thread may draw on.
#[allow(clippy::too_many_arguments)]
/// Transient pointer & resize state painted over the model's `View`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverlayState {
    /// Current pointer coordinates in client device pixels, when inside the window.
    pub hover_point: Option<(i32, i32)>,
    pub resize_edge: Option<rgy_launcher::layout::ResizeEdge>,
    pub resize_dragging: bool,
    pub ctrl_alt_held: bool,
}

/// Client-space rectangle for the transient `Ctrl+Alt` + hover `+` (new-tab) pill inside the right side of the search bar when the tab strip is hidden.
pub(crate) fn hover_new_tab_rect(
    view: &View,
    layout: &Layout,
    scale: u32,
    overlay: OverlayState,
) -> Option<Rect> {
    if !rgy_launcher::show_hover_new_tab(
        view.tabs.len(),
        view.mode,
        overlay.ctrl_alt_held,
        overlay.hover_point.is_some(),
    ) {
        return None;
    }
    let left = layout.content_left() as i32;
    let content = layout.content_width() as i32;
    let field_top = layout.input_top() as i32;
    let bw = px(scale, rgy_launcher::layout::NEW_TAB_WIDTH as i32);
    let bh = px(scale, 22);
    Some(Rect {
        left: left + content - bw,
        top: field_top + px(scale, 10),
        width: bw,
        height: bh,
    })
}

/// Paint the overlay into a GDI device context with no transient pointer overlay.
///
/// # Safety
/// `hdc` must be a valid GDI device context the calling thread may draw on.
#[allow(clippy::too_many_arguments)]
pub unsafe fn paint(
    hdc: HDC,
    view: &View,
    backdrop: bool,
    icons: &mut Icons,
    fonts: &Fonts,
    colours: &Colours,
    scale: u32,
    lang: Lang,
) -> (i32, i32, Field) {
    unsafe {
        paint_with_overlay(
            hdc,
            view,
            backdrop,
            icons,
            fonts,
            colours,
            scale,
            lang,
            OverlayState::default(),
        )
    }
}

/// Paint the overlay into a GDI device context with transient hover and edge-resize HUD feedback.
///
/// # Safety
/// `hdc` must be a valid GDI device context the calling thread may draw on.
#[allow(clippy::too_many_arguments)]
pub unsafe fn paint_with_overlay(
    hdc: HDC,
    view: &View,
    backdrop: bool,
    icons: &mut Icons,
    fonts: &Fonts,
    colours: &Colours,
    scale: u32,
    lang: Lang,
    overlay: OverlayState,
) -> (i32, i32, Field) {
    let model = model_of(view);
    let column = model.side_bar != 0;
    let width = device_pixels(model.width, scale) as i32;
    let height = device_pixels(model.height(), scale) as i32;
    let layout = model.scaled(scale);

    let mut field = Field::default();

    unsafe {
        SetBkMode(hdc, TRANSPARENT);
        // Save current font so ours can be restored and deleted safely.
        let stock = GetCurrentObject(hdc, OBJ_FONT);
        // Leave background transparent when a system backdrop is active.
        if !backdrop {
            fill(hdc, 0, 0, width, height, colours.backdrop);
        }

        frame(hdc, 0, 0, width, height, colours.border);

        let left = layout.content_left() as i32;
        let content = layout.content_width() as i32;
        let edge = if column {
            results_right(&layout)
        } else {
            width
        };

        let rounded = view.corners.is_rounded();
        let hover_colour = colours.hover;
        let pill_colour = blend_bgr(colours.backdrop, colours.selected, 70, 100);

        draw_tabs(
            hdc,
            fonts,
            colours,
            view,
            &layout,
            scale,
            overlay.hover_point,
            hover_colour,
        );

        let field_top = layout.input_top() as i32;
        let field_h = layout.input_height as i32;
        field.top = field_top;
        field.bottom = field_top + field_h;

        // Latency label on the query row (hidden in Average and Off modes).
        let latency_label = match view.latency_display {
            rgy_launcher::LatencyDisplay::Full
            | rgy_launcher::LatencyDisplay::Last
            | rgy_launcher::LatencyDisplay::Stats => view.latency.last_label(),
            rgy_launcher::LatencyDisplay::Average | rgy_launcher::LatencyDisplay::Off => None,
        };
        select(hdc, fonts.folder);
        let latency_w = match &latency_label {
            Some(label) => text_width(hdc, label),
            None => 0,
        };
        let badge_label = match (&view.mode_badge, view.marked_count) {
            (Some(b), n) if n > 0 => Some(alloc::format!("{b} · ●{n}")),
            (Some(b), _) => Some(b.clone()),
            (None, n) if n > 0 => Some(alloc::format!("●{n}")),
            (None, _) => None,
        };
        let badge_w = match &badge_label {
            Some(b) => text_width(hdc, b) + px(scale, 10),
            None => 0,
        };
        let hover_plus_rect = hover_new_tab_rect(view, &layout, scale, overlay);
        let quick_active = matches!(view.mode, Mode::Typing | Mode::Menu)
            && overlay.ctrl_alt_held
            && overlay.hover_point.is_some();
        let pill_gap = px(scale, 4);
        let quick_h = px(scale, 22);
        let quick_top = field_top + px(scale, 10);
        let mut cursor_right = left + content;
        if let Some(r) = hover_plus_rect {
            cursor_right = r.left - pill_gap;
        }
        let hover_settings_rect = if quick_active {
            let sw = px(scale, 30);
            let r = Rect {
                left: cursor_right - sw,
                top: quick_top,
                width: sw,
                height: quick_h,
            };
            cursor_right = r.left - pill_gap;
            Some(r)
        } else {
            None
        };
        let hover_mode_rect = if quick_active {
            let mw = px(scale, 22);
            let r = Rect {
                left: cursor_right - mw,
                top: quick_top,
                width: mw,
                height: quick_h,
            };
            cursor_right = r.left - pill_gap;
            Some(r)
        } else {
            None
        };
        let plus_reserved = (left + content) - cursor_right;
        let right_edge_base = left + content - plus_reserved;
        let base_right_reserved = plus_reserved
            + (if latency_w > 0 {
                latency_w + px(scale, 8)
            } else {
                0
            })
            + (if badge_w > 0 {
                badge_w + px(scale, 6)
            } else {
                0
            });
        let mut banner_draw: Option<(rgy_launcher::Rgb, &str, i32)> = None;
        let mut banner_reserved = 0;
        if panel_of(view).is_none()
            && let Some((rgb, msg)) = &view.backdrop_banner
            && !msg.is_empty()
        {
            let sw = px(scale, 8);
            let msg_w = text_width(hdc, msg).min(content / 3);
            let total_bw = sw + px(scale, 16) + msg_w;
            if content > base_right_reserved + total_bw + px(scale, 48) {
                banner_draw = Some((*rgb, msg.as_str(), total_bw));
                banner_reserved = total_bw + px(scale, 6);
            }
        }
        let right_reserved = base_right_reserved + banner_reserved;
        let query_room = content.saturating_sub(right_reserved);
        field.room = query_room;

        let draw_quick_pill = |rect: Rect, label: &str| -> bool {
            let hovered = overlay.hover_point.is_some_and(|(hx, hy)| {
                hx >= rect.left
                    && hx < rect.left + rect.width
                    && hy >= rect.top
                    && hy < rect.top + rect.height
            });
            let bg = if hovered {
                colours.selected
            } else {
                pill_colour
            };
            let border = if hovered {
                colours.accent
            } else {
                colours.border
            };
            if rounded {
                fill_round_rect(
                    hdc,
                    rect.left,
                    rect.top,
                    rect.width,
                    rect.height,
                    px(scale, 6),
                    bg,
                );
            } else {
                fill(hdc, rect.left, rect.top, rect.width, rect.height, bg);
                frame(hdc, rect.left, rect.top, rect.width, rect.height, border);
            }
            select(hdc, fonts.folder);
            let pw = text_width(hdc, label).min(rect.width);
            draw_run(
                hdc,
                label,
                rect.left + (rect.width - pw) / 2,
                rect.top + px(scale, 4),
                if hovered {
                    colours.accent
                } else {
                    colours.text
                },
                rect.width,
            );
            hovered
        };
        let mut hovered_tip: Option<&'static str> = None;
        if let Some(rect) = hover_plus_rect {
            if draw_quick_pill(rect, "+") {
                hovered_tip = Some(rgy_launcher::text::quick_pill_tooltip(0, lang));
            }
            field.hover_new_tab_rect = Some(rect);
        } else {
            field.hover_new_tab_rect = None;
        }
        if let Some(rect) = hover_settings_rect {
            if draw_quick_pill(rect, "SET") {
                hovered_tip = Some(rgy_launcher::text::quick_pill_tooltip(1, lang));
            }
            field.hover_settings_rect = Some(rect);
        } else {
            field.hover_settings_rect = None;
        }
        if let Some(rect) = hover_mode_rect {
            let mlabel = match view.mode_badge.as_deref() {
                Some("GREP") => "G",
                Some("SEM") => "S",
                Some("HYBRID") => "H",
                _ => "N",
            };
            if draw_quick_pill(rect, mlabel) {
                hovered_tip = Some(rgy_launcher::text::quick_pill_tooltip(2, lang));
            }
            field.hover_mode_rect = Some(rect);
        } else {
            field.hover_mode_rect = None;
        }
        if let Some(tip) = hovered_tip {
            select(hdc, fonts.folder);
            let pad_x = px(scale, 6);
            let tw = text_width(hdc, tip);
            let tip_w = (tw + pad_x * 2).min((cursor_right - left).max(px(scale, 40)));
            let tip_x = (cursor_right - tip_w).max(left + px(scale, 4));
            if rounded {
                fill_round_rect(
                    hdc,
                    tip_x,
                    quick_top,
                    tip_w,
                    quick_h,
                    px(scale, 6),
                    colours.selected,
                );
            } else {
                fill(hdc, tip_x, quick_top, tip_w, quick_h, colours.selected);
                frame(hdc, tip_x, quick_top, tip_w, quick_h, colours.accent);
            }
            draw_run(
                hdc,
                tip,
                tip_x + pad_x,
                quick_top + px(scale, 4),
                colours.accent,
                (tip_w - pad_x * 2).max(1),
            );
        }
        if let Some(label) = &latency_label {
            draw_run(
                hdc,
                label,
                right_edge_base - latency_w,
                field_top + px(scale, 14),
                colours.latency,
                latency_w,
            );
        }
        if let Some(badge) = &badge_label {
            let bx = right_edge_base
                - latency_w
                - if latency_w > 0 { px(scale, 8) } else { 0 }
                - badge_w;
            if rounded {
                fill_round_rect(
                    hdc,
                    bx,
                    field_top + px(scale, 12),
                    badge_w,
                    px(scale, 18),
                    px(scale, 6),
                    colours.selected,
                );
            } else {
                fill(
                    hdc,
                    bx,
                    field_top + px(scale, 12),
                    badge_w,
                    px(scale, 18),
                    colours.selected,
                );
                frame(
                    hdc,
                    bx,
                    field_top + px(scale, 12),
                    badge_w,
                    px(scale, 18),
                    colours.accent,
                );
            }
            draw_run(
                hdc,
                badge,
                bx + px(scale, 5),
                field_top + px(scale, 14),
                colours.accent,
                badge_w - px(scale, 10),
            );
        }
        if let Some((rgb, msg, total_bw)) = banner_draw {
            let right_edge = right_edge_base
                - latency_w
                - if latency_w > 0 { px(scale, 8) } else { 0 }
                - badge_w
                - if badge_w > 0 { px(scale, 6) } else { 0 };
            let bx = right_edge - total_bw;
            let by = field_top + px(scale, 11);
            let bh = px(scale, 20);
            let bg = blend_bgr(colours.selected, colours.backdrop, 75, 100);
            if rounded {
                fill_round_rect(hdc, bx, by, total_bw, bh, px(scale, 6), bg);
            } else {
                fill(hdc, bx, by, total_bw, bh, bg);
                frame(hdc, bx, by, total_bw, bh, colours.accent);
            }
            let sw = px(scale, 8);
            let sx = bx + px(scale, 5);
            let sy = by + (bh - sw) / 2;
            fill(hdc, sx, sy, sw, sw, rgb.bgr());
            frame(hdc, sx, sy, sw, sw, colours.border);
            draw_run(
                hdc,
                msg,
                sx + sw + px(scale, 5),
                by + px(scale, 3),
                colours.text,
                total_bw - sw - px(scale, 14),
            );
            field.backdrop_banner_rect = Some(Rect {
                left: bx,
                top: by,
                width: total_bw,
                height: bh,
            });
        }

        select(hdc, fonts.field);
        field.base_left = left;
        field.text_left = left;
        field.text_top = field_top + px(scale, 14);
        field.line_height = px(scale, rgy_launcher::layout::INPUT_LINE_HEIGHT as i32);
        let caret = |x: i32| {
            fill(
                hdc,
                x,
                field_top + px(scale, 12),
                px(scale, 2),
                px(scale, 21),
                colours.text,
            );
        };
        if view.mode == Mode::Settings && !view.settings_tabs.is_empty() {
            select(hdc, fonts.folder);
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
                .map(|s| text_width(hdc, s).min(content / 3) + px(scale, 14))
                .unwrap_or(0);
            let tabs_limit = left + content - filter_w - px(scale, 8);
            let mut tx = left;
            let ty = field_top + px(scale, 10);
            let th = px(scale, 22);
            let pad_x = px(scale, 8);
            let gap = px(scale, 4);
            let n_tabs = view.settings_tabs.len().min(field.settings_tabs.len());
            let mut label_w = [0i32; 12];
            let mut pill_w = [0i32; 12];
            for (i, label) in view.settings_tabs.iter().take(n_tabs).enumerate() {
                let lw = text_width(hdc, label);
                label_w[i] = lw;
                pill_w[i] = lw + pad_x * 2;
            }
            let active_tab = view.settings_tab.min(n_tabs.saturating_sub(1));
            let mut start_tab = 0usize;
            while start_tab < active_tab {
                let mut needed = 0i32;
                let mut j = start_tab;
                while j <= active_tab {
                    if j > start_tab {
                        needed += gap;
                    }
                    needed += pill_w[j];
                    j += 1;
                }
                if left + needed <= tabs_limit {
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
                let lw = label_w[idx];
                let pw = pill_w[idx];
                if (tx > left && tx + pw > tabs_limit)
                    || usize::from(count) >= field.settings_tabs.len()
                {
                    break;
                }
                let active = idx == view.settings_tab;
                let bg = if active {
                    blend_bgr(colours.accent, colours.backdrop, 28, 100)
                } else {
                    pill_colour
                };
                if rounded {
                    fill_round_rect(hdc, tx, ty, pw, th, px(scale, 5), bg);
                } else {
                    fill(hdc, tx, ty, pw, th, bg);
                }
                if active {
                    fill(
                        hdc,
                        tx + px(scale, 4),
                        ty + th - px(scale, 2),
                        (pw - px(scale, 8)).max(2),
                        px(scale, 2),
                        colours.accent,
                    );
                }
                draw_run(
                    hdc,
                    label,
                    tx + pad_x,
                    ty + px(scale, 4),
                    if active { colours.text } else { colours.dim },
                    lw,
                );
                field.settings_tabs[usize::from(count)] = Rect {
                    left: tx,
                    top: ty,
                    width: pw,
                    height: th,
                };
                field.settings_tab_indices[usize::from(count)] = idx as u8;
                count += 1;
                tx += pw + gap;
            }
            field.settings_tab_count = count;
            if let Some(fl) = filter_label {
                let fw = filter_w;
                let fx = left + content - fw;
                field.settings_filter_rect = Some(Rect {
                    left: fx,
                    top: ty,
                    width: fw,
                    height: th,
                });
                let bg = if view.settings_filtering {
                    colours.selected
                } else {
                    pill_colour
                };
                if rounded {
                    fill_round_rect(hdc, fx, ty, fw, th, px(scale, 5), bg);
                } else {
                    fill(hdc, fx, ty, fw, th, bg);
                }
                if view.settings_filtering {
                    fill(
                        hdc,
                        fx + px(scale, 4),
                        ty + th - px(scale, 2),
                        (fw - px(scale, 8)).max(2),
                        px(scale, 2),
                        colours.accent,
                    );
                }
                draw_run(
                    hdc,
                    &fl,
                    fx + px(scale, 7),
                    ty + px(scale, 4),
                    if view.settings_filtering {
                        colours.text
                    } else {
                        colours.dim
                    },
                    fw - px(scale, 14),
                );
            }
        } else if view.query.is_empty() {
            // Show caret on empty field so focus is visible; offset placeholder past it.
            if view.mode != Mode::NewTab {
                caret(left);
            }
            let w = draw_run(
                hdc,
                &view.placeholder,
                left + px(scale, 5),
                field_top + px(scale, 14),
                colours.dim,
                query_room.saturating_sub(px(scale, 5)),
            );
            let _ = w;
        } else if view.query.contains('\n') {
            let lines = rgy_launcher::query::split_lines(&view.query);
            let total_chars = view.query.chars().count();
            let (caret_line, caret_col) = rgy_launcher::query::caret_line_col(&lines, view.caret);
            let (first_line, vis_count) = rgy_launcher::query::visible_line_window(
                lines.len(),
                caret_line,
                rgy_launcher::layout::MAX_INPUT_LINES as usize,
            );
            field.multiline = true;
            field.first_line = first_line;
            field.caret_line = caret_line;
            let line_h = px(scale, rgy_launcher::layout::INPUT_LINE_HEIGHT as i32);
            let pad_x = px(scale, 8);
            for (vis_idx, line) in lines.iter().enumerate().skip(first_line).take(vis_count) {
                let text_y = field_top + px(scale, 14) + (vis_idx - first_line) as i32 * line_h;
                let line_w = text_width(hdc, line.text);
                let offset = if vis_idx == caret_line {
                    let before_w = text_width(hdc, split_at_caret(line.text, caret_col).0);
                    let off = field_offset(before_w, line_w, query_room, pad_x);
                    field.text_left = left - off;
                    off
                } else {
                    0
                };
                if let Some((start, end)) = view.selection {
                    let line_end_with_nl = line.end + usize::from(vis_idx + 1 < lines.len());
                    let s0 = start.max(line.start).min(line_end_with_nl);
                    let s1 = end.max(line.start).min(line_end_with_nl);
                    if s1 > s0 {
                        let c0 = s0.saturating_sub(line.start).min(line.text.chars().count());
                        let c1 = s1.saturating_sub(line.start).min(line.text.chars().count());
                        let from = left - offset + text_width(hdc, split_at_caret(line.text, c0).0);
                        let mut to =
                            left - offset + text_width(hdc, split_at_caret(line.text, c1).0);
                        if s1 > line.end {
                            to += px(scale, 6);
                        }
                        let right_edge = left + query_room.max(0);
                        let x = from.clamp(left, right_edge);
                        let right = to.clamp(left, right_edge);
                        if right > x {
                            fill(
                                hdc,
                                x,
                                text_y - px(scale, 2),
                                right - x,
                                px(scale, 22),
                                colours.selected,
                            );
                        }
                    }
                }
                let mut clip = RECT {
                    left,
                    top: text_y,
                    right: left + query_room.max(0),
                    bottom: text_y + px(scale, 20),
                };
                draw_clipped(
                    hdc,
                    line.text,
                    left - offset,
                    text_y,
                    colours.text,
                    &mut clip,
                );
                if vis_idx + 1 == lines.len()
                    && !view.ghost.is_empty()
                    && view.selection.is_none()
                    && view.caret == total_chars
                {
                    let ghost_x = left - offset + line_w;
                    if ghost_x < clip.right {
                        draw_clipped(hdc, &view.ghost, ghost_x, text_y, colours.dim, &mut clip);
                    }
                }
                if vis_idx == caret_line && view.mode != Mode::NewTab {
                    let before_w = text_width(hdc, split_at_caret(line.text, caret_col).0);
                    let caret_x = (left + before_w - offset).clamp(left, left + query_room.max(0));
                    fill(
                        hdc,
                        caret_x,
                        text_y - px(scale, 2),
                        px(scale, 2),
                        px(scale, 21),
                        colours.text,
                    );
                }
            }
        } else {
            // Single clipped run with horizontal scroll offset keeps both sides of the caret visible.
            let (before, _) = split_at_caret(&view.query, view.caret);
            let before_w = text_width(hdc, before);
            let offset = field_offset(
                before_w,
                text_width(hdc, &view.query),
                query_room,
                px(scale, 8),
            );
            field.text_left = left - offset;
            let text_y = field_top + px(scale, 14);
            // Selection highlight, scrolled and clipped to the field.
            if let Some((start, end)) = view.selection {
                let from = left - offset + text_width(hdc, split_at_caret(&view.query, start).0);
                let to = left - offset + text_width(hdc, split_at_caret(&view.query, end).0);
                let right_edge = left + query_room.max(0);
                let x = from.clamp(left, right_edge);
                let right = to.clamp(left, right_edge);
                if right > x {
                    fill(
                        hdc,
                        x,
                        text_y - px(scale, 2),
                        right - x,
                        px(scale, 22),
                        colours.selected,
                    );
                }
            }
            let mut clip = RECT {
                left,
                top: text_y,
                right: left + query_room.max(0),
                bottom: text_y + px(scale, 20),
            };
            draw_clipped(
                hdc,
                &view.query,
                left - offset,
                text_y,
                colours.text,
                &mut clip,
            );
            if !view.ghost.is_empty()
                && view.selection.is_none()
                && view.caret == view.query.chars().count()
            {
                let query_w = text_width(hdc, &view.query);
                let ghost_x = left - offset + query_w;
                if ghost_x < clip.right {
                    draw_clipped(hdc, &view.ghost, ghost_x, text_y, colours.dim, &mut clip);
                }
            }
            if view.mode != Mode::NewTab {
                caret((left + before_w - offset).clamp(left, left + query_room.max(0)));
            }
        }

        // Status line + timing figures according to `view.latency_display` and `view.spark_style`.
        let show_vector_bars = view.latency_display == rgy_launcher::LatencyDisplay::Full
            && view.spark_style == rgy_launcher::SparkStyle::Bars
            && !view.latency.spark.is_empty();
        let figures = match view.latency_display {
            rgy_launcher::LatencyDisplay::Off | rgy_launcher::LatencyDisplay::Last => String::new(),
            rgy_launcher::LatencyDisplay::Full if show_vector_bars => {
                view.latency.stats(lang.text()).unwrap_or_default()
            }
            rgy_launcher::LatencyDisplay::Full => latency_figures(&view.latency, lang.text()),
            mode => view
                .latency
                .format_for(mode, lang.text())
                .unwrap_or_default(),
        };
        select(hdc, fonts.folder);
        let figures_w = if figures.is_empty() {
            0
        } else {
            text_width(hdc, &figures)
        };
        let spark_levels = if show_vector_bars {
            view.latency.spark_levels()
        } else {
            Vec::new()
        };
        let bar_w = px(scale, 3).max(2);
        let bar_gap = px(scale, 2).max(1);
        let spark_w = if spark_levels.is_empty() {
            0
        } else {
            spark_levels.len() as i32 * (bar_w + bar_gap) - bar_gap
        };
        let spark_pad = if spark_w > 0 && figures_w > 0 {
            px(scale, 8)
        } else {
            0
        };
        let timing_total_w = spark_w + spark_pad + figures_w;
        let status_room = content.saturating_sub(if timing_total_w > 0 {
            timing_total_w + px(scale, 8)
        } else {
            0
        });
        let status_line_text = if view.mode == Mode::Settings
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
        let status_y = field_top + field_h - px(scale, STATUS_HEIGHT);
        if !status_line_text.is_empty() {
            draw_run(
                hdc,
                &status_line_text,
                left,
                status_y,
                colours.dim,
                status_room,
            );
        }
        if spark_w > 0 {
            let sx = left + content - timing_total_w;
            let bar_max_h = px(scale, 11).max(6);
            let bar_base_y = status_y + px(scale, 13);
            for (idx, level) in spark_levels.iter().copied().enumerate() {
                if level == 0 {
                    continue;
                }
                let bh = ((bar_max_h * i32::from(level)) / 8).max(px(scale, 2).max(1));
                let bx = sx + idx as i32 * (bar_w + bar_gap);
                let by = bar_base_y - bh;
                let col = if idx + 1 == spark_levels.len() {
                    colours.accent
                } else {
                    colours.latency
                };
                if rounded {
                    fill_round_rect(hdc, bx, by, bar_w, bh, px(scale, 1).max(1), col);
                } else {
                    fill(hdc, bx, by, bar_w, bh, col);
                }
            }
        }
        if !figures.is_empty() {
            draw_run(
                hdc,
                &figures,
                left + content - figures_w,
                status_y,
                colours.latency,
                figures_w,
            );
        }
        // Subtle 1px divider separating the search header from the list/panel below.
        if height > layout.list_top() as i32 {
            fill(
                hdc,
                px(scale, 8),
                layout.list_top() as i32 - 1,
                (edge - px(scale, 16)).max(0),
                1,
                blend_bgr(colours.backdrop, colours.border, 65, 100),
            );
        }

        let split_active = split_active_for(view, model.width, column);
        let calc_split = calc_split_active_for(view, model.width, column);
        let visible = view.rows.len();
        let names = if split_active || calc_split {
            (results_width(&layout) * 52) / 100
        } else {
            results_width(&layout)
        };
        let mark = fonts.star_mark(px(scale, STAR_WIDTH).max(0) as u32);
        if let Some((answer, hint)) = &view.calc_banner
            && view.calc_pane.is_none()
            && panel_of(view).is_none()
        {
            let top = layout.list_top() as i32;
            let row_h = layout.row_height as i32;
            let inset = px(scale, rgy_launcher::layout::SELECTION_INSET as i32);
            if rounded {
                fill_round_rect(
                    hdc,
                    inset,
                    top + px(scale, 2),
                    edge - inset * 2,
                    row_h - px(scale, 4),
                    px(scale, rgy_launcher::layout::SELECTION_RADIUS as i32),
                    colours.selected,
                );
                fill_round_rect(
                    hdc,
                    inset,
                    top + px(scale, 7),
                    px(scale, 3),
                    row_h - px(scale, 14),
                    px(scale, 2),
                    colours.accent,
                );
            } else {
                fill(hdc, 0, top, edge, row_h, colours.selected);
                fill(hdc, 0, top, px(scale, 3), row_h, colours.accent);
            }
            select(hdc, fonts.row);
            let banner = alloc::format!("= {answer}");
            let bw = text_width(hdc, &banner);
            draw_run(
                hdc,
                &banner,
                left,
                top + px(scale, 6),
                colours.latency,
                content,
            );
            if !hint.is_empty() && bw + px(scale, 16) < content {
                select(hdc, fonts.folder);
                draw_run(
                    hdc,
                    hint,
                    left + bw + px(scale, 12),
                    top + px(scale, 8),
                    colours.dim,
                    content - bw - px(scale, 12),
                );
            }
        }
        let hover_y = if view.hover_highlight && panel_of(view).is_none() {
            overlay
                .hover_point
                .and_then(|(hx, hy)| (hx < edge).then_some(hy))
        } else {
            None
        };
        for (i, row) in view.rows.iter().enumerate().take(visible) {
            let top = layout.row_top(i as u32) as i32;
            let row_h = layout.row_height as i32;
            let hovered =
                i != view.selected && hover_y.is_some_and(|hy| hy >= top && hy < top + row_h);
            // Background under row, used to anti-alias the star mark.
            let under = if i == view.selected {
                colours.selected
            } else if hovered {
                hover_colour
            } else {
                colours.backdrop
            };
            let band_w = if split_active || calc_split {
                left + names + px(scale, 4)
            } else {
                edge
            };
            let inset = px(scale, rgy_launcher::layout::SELECTION_INSET as i32);
            let sel_r = if rounded {
                px(scale, rgy_launcher::layout::SELECTION_RADIUS as i32)
            } else {
                0
            };
            let bar_w = if view.non_color_cues {
                px(scale, 4)
            } else {
                px(scale, 3)
            };
            if i == view.selected {
                if rounded {
                    fill_round_rect(
                        hdc,
                        inset,
                        top + px(scale, 1),
                        band_w - inset * 2,
                        row_h - px(scale, 2),
                        sel_r,
                        colours.selected,
                    );
                    fill_round_rect(
                        hdc,
                        inset,
                        top + px(scale, 7),
                        bar_w,
                        row_h - px(scale, 16),
                        px(scale, 2),
                        colours.accent,
                    );
                } else {
                    fill(hdc, 0, top, band_w, row_h, colours.selected);
                    fill(hdc, 0, top, bar_w, row_h, colours.accent);
                }
            } else if hovered {
                if rounded {
                    fill_round_rect(
                        hdc,
                        inset,
                        top + px(scale, 1),
                        band_w - inset * 2,
                        row_h - px(scale, 2),
                        sel_r,
                        hover_colour,
                    );
                } else {
                    fill(hdc, 0, top, band_w, row_h, hover_colour);
                }
            }
            if i != view.selected && row.marked {
                if rounded {
                    fill_round_rect(
                        hdc,
                        inset,
                        top + px(scale, 7),
                        px(scale, 3),
                        row_h - px(scale, 16),
                        px(scale, 2),
                        colours.latency,
                    );
                } else {
                    fill(hdc, 0, top, px(scale, 3), row_h, colours.latency);
                }
            }
            draw_row(
                hdc,
                fonts,
                colours,
                row,
                (i < 9).then_some(i as u32 + 1),
                left,
                top,
                row_h,
                names,
                under,
                &mark,
                icons,
                &view.icons,
                scale,
                view.non_color_cues,
            );
        }

        if panel_of(view).is_none() && (view.calc_pane.is_none() || calc_split) {
            let total = view.total_rows.max(view.rows.len()) as u32;
            let track_top = layout.list_top() as i32 + px(scale, 4);
            let track_h = (height - track_top - px(scale, 4)).max(px(scale, 8));
            if let Some((thumb_h, thumb_y)) = rgy_launcher::layout::scrollbar_thumb(
                total,
                layout.rows,
                view.top as u32,
                track_h as u32,
            ) {
                let track_x = edge - px(scale, 5);
                if rounded {
                    fill_round_rect(
                        hdc,
                        track_x,
                        track_top,
                        px(scale, 3),
                        track_h,
                        px(scale, 2),
                        colours.border,
                    );
                    fill_round_rect(
                        hdc,
                        track_x,
                        track_top + thumb_y as i32,
                        px(scale, 3),
                        thumb_h as i32,
                        px(scale, 2),
                        colours.dim,
                    );
                } else {
                    fill(
                        hdc,
                        track_x,
                        track_top,
                        px(scale, 3),
                        track_h,
                        colours.border,
                    );
                    fill(
                        hdc,
                        track_x,
                        track_top + thumb_y as i32,
                        px(scale, 3),
                        thumb_h as i32,
                        colours.dim,
                    );
                }
            }
        }

        if column {
            draw_column(hdc, fonts, colours, view, &layout, height, scale, lang);
        }

        // Render CAS pane side-by-side when rows exist so expressions never hide matching paths.
        if let Some(pane) = &view.calc_pane
            && panel_of(view).is_none()
            && view.mode != Mode::Menu
        {
            let top = layout.list_top() as i32;
            let (box_left, box_w) = if calc_split {
                let divider_x = left + names + px(scale, 6);
                (divider_x, (edge - divider_x).max(px(scale, 40)))
            } else {
                (0, edge)
            };
            draw_calc_pane(
                hdc,
                fonts,
                colours,
                pane,
                &view.query,
                view.caret,
                icons,
                &view.icons,
                &mut field,
                box_left,
                top,
                box_w,
                (layout.list_height() as i32).min(height - top),
                &layout,
                scale,
                lang,
                rounded,
                overlay,
            );
        } else if let Some(preview) = &view.preview {
            let top = layout.list_top() as i32;
            let (box_left, p_left, p_width) = if split_active {
                let divider_x = left + names + px(scale, 6);
                (divider_x, divider_x + px(scale, 8), width - divider_x)
            } else {
                (0, left, edge)
            };
            draw_preview(
                hdc,
                fonts,
                colours,
                preview,
                view.preview_query.as_deref(),
                box_left,
                p_left,
                top,
                p_width,
                height - top,
                &layout,
                &mark,
                scale,
                lang,
            );
        }

        if let Some((rows, selected)) = panel_of(view).map(|rows| (rows, selected_of(view))) {
            let top = layout.list_top() as i32;
            let empty_visuals: &[rgy_launcher::RowVisual] = &[];
            let visuals = if view.mode == Mode::Settings {
                view.settings_visuals.as_slice()
            } else {
                empty_visuals
            };
            draw_settings(
                hdc,
                fonts,
                colours,
                rows,
                &view.panel_swatches,
                visuals,
                selected,
                view.panel_top,
                left,
                top,
                edge,
                height - top,
                &layout,
                scale,
                rounded,
                if view.hover_highlight {
                    overlay.hover_point
                } else {
                    None
                },
                hover_colour,
                pill_colour,
            );
        }

        // Visual Ctrl+Alt resize edge glow + live pixel-width HUD pill.
        if view.resize_hud
            && let Some(active_edge) = overlay.resize_edge
        {
            draw_resize_hud(
                hdc,
                fonts,
                colours,
                width,
                height,
                view.width,
                active_edge,
                overlay.resize_dragging,
                rounded,
                scale,
            );
        }

        select(hdc, stock);
    };
    (width, height, field)
}

/// Paint a crisp 2px accent glow along the hovered/dragged vertical edge, plus a floating width HUD pill (`720 px`) while actively dragging.
#[allow(clippy::too_many_arguments)]
unsafe fn draw_resize_hud(
    hdc: HDC,
    fonts: &Fonts,
    colours: &Colours,
    width: i32,
    height: i32,
    model_width: u32,
    edge: rgy_launcher::layout::ResizeEdge,
    dragging: bool,
    rounded: bool,
    scale: u32,
) {
    let glow_w = px(scale, if dragging { 3 } else { 2 }).max(2);
    let gx = match edge {
        rgy_launcher::layout::ResizeEdge::Left => 0,
        rgy_launcher::layout::ResizeEdge::Right => (width - glow_w).max(0),
    };
    fill(hdc, gx, 0, glow_w, height, colours.accent);
    if !dragging {
        return;
    }
    let label = alloc::format!("{model_width} px");
    select(hdc, fonts.folder);
    let tw = text_width(hdc, &label);
    let pad_x = px(scale, 8);
    let pill_w = tw + pad_x * 2;
    let pill_h = px(scale, 20);
    let px_x = match edge {
        rgy_launcher::layout::ResizeEdge::Left => px(scale, 8),
        rgy_launcher::layout::ResizeEdge::Right => (width - pill_w - px(scale, 8)).max(0),
    };
    let px_y = ((height - pill_h) / 2).max(px(scale, 8));
    if rounded {
        fill_round_rect(
            hdc,
            px_x,
            px_y,
            pill_w,
            pill_h,
            px(scale, 6),
            colours.selected,
        );
    } else {
        fill(hdc, px_x, px_y, pill_w, pill_h, colours.selected);
        frame(hdc, px_x, px_y, pill_w, pill_h, colours.accent);
    }
    draw_run(
        hdc,
        &label,
        px_x + pad_x,
        px_y + px(scale, 3),
        colours.accent,
        tw,
    );
}

/// Linear channel blend between two Win32 `0x00BBGGRR` colours.
fn blend_bgr(a: u32, b: u32, num: u32, den: u32) -> u32 {
    let inv = den.saturating_sub(num);
    let ch = |shift: u32| -> u32 {
        let ca = (a >> shift) & 0xff;
        let cb = (b >> shift) & 0xff;
        ((ca * inv + cb * num + den / 2) / den).min(255)
    };
    ch(0) | (ch(8) << 8) | (ch(16) << 16)
}

/// Draw the drag grip bar above the field.
pub(crate) unsafe fn grip(hdc: HDC, picture: i32, scale: u32, colours: &Colours) {
    let bar = crate::placement::grip_bar(picture, scale);
    fill(
        hdc,
        bar.left,
        bar.top,
        bar.right - bar.left,
        bar.bottom - bar.top,
        colours.dim,
    );
}

/// Format sparkline + latency stats; empty when no samples exist.
fn latency_figures(latency: &Latency, text: &Text) -> String {
    if latency.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    if !latency.spark.is_empty() {
        out.push_str(&latency.spark);
        out.push_str("  ");
    }
    if let Some(stats) = latency.stats(text) {
        out.push_str(&stats);
    }
    out
}

/// Render the two-column RGXY Calculator sheet in the preview area with a selectable results box.
#[allow(clippy::too_many_arguments)]
fn draw_calc_pane(
    hdc: HDC,
    fonts: &Fonts,
    colours: &Colours,
    pane: &rgy_launcher::calc::CalcPaneView,
    query: &str,
    query_caret: usize,
    icon_cache: &mut Icons,
    resolved_icons: &rgy_launcher::ResolvedIcons,
    field: &mut Field,
    box_left: i32,
    top: i32,
    width: i32,
    height: i32,
    layout: &Layout,
    scale: u32,
    lang: Lang,
    rounded: bool,
    overlay: OverlayState,
) {
    if height <= 0 || width <= 0 {
        return;
    }
    let owned_cas = pane.theme.as_ref().map(Colours::of);
    let colours = owned_cas.as_ref().unwrap_or(colours);
    let skin_radius = pane
        .skin
        .as_ref()
        .and_then(|s| s.border_radius)
        .map(|r| px(scale, i32::from(r)));
    if let Some(r) = skin_radius
        && r > 0
    {
        fill_round_rect(hdc, box_left, top, width, height, r, colours.backdrop);
    } else {
        fill(hdc, box_left, top, width, height, colours.backdrop);
    }
    frame(hdc, box_left, top, width, height, colours.border);

    let pad_in = px(scale, 8);
    let header_h = layout.preview_header_height as i32;
    let footer_text = pane
        .signature_hint
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(pane.footer.as_str());
    let footer_h = if footer_text.is_empty() {
        px(scale, 6)
    } else {
        layout.preview_line_height as i32 + px(scale, 6)
    };
    let body_top = top + header_h;
    let total_body_h = (height - header_h - footer_h).max(px(scale, 20));
    let plot_h = px(
        scale,
        rgy_launcher::layout::calc_plot_height(
            rgy_launcher::layout::model_pixels(total_body_h.max(0) as u32, scale),
            pane.plot.is_some(),
            pane.plot_expanded,
            pane.plot_height,
        ) as i32,
    );
    let body_h = (total_body_h - plot_h).max(px(scale, 20));
    let divider_x = box_left + (width * 56) / 100;

    // Subtle skin paper pattern inside the sheet body (`grid` / `dots` / `ruled`).
    if let Some(skin) = &pane.skin {
        let pat_col = blend_bgr(colours.backdrop, colours.border, 38, 100);
        let step = px(scale, 18).max(12);
        match skin.background_pattern {
            rgy_launcher::BackgroundPattern::None => {}
            rgy_launcher::BackgroundPattern::Grid => {
                let mut gx = box_left + step;
                while gx < box_left + width - 1 {
                    fill(hdc, gx, body_top, 1, body_h, pat_col);
                    gx += step;
                }
                let mut gy = body_top + step;
                while gy < body_top + body_h - 1 {
                    fill(hdc, box_left + 1, gy, width - 2, 1, pat_col);
                    gy += step;
                }
            }
            rgy_launcher::BackgroundPattern::Dots => {
                let mut gy = body_top + step;
                while gy < body_top + body_h - 2 {
                    let mut gx = box_left + step;
                    while gx < box_left + width - 2 {
                        fill(hdc, gx, gy, 2, 2, pat_col);
                        gx += step;
                    }
                    gy += step;
                }
            }
            rgy_launcher::BackgroundPattern::Ruled => {
                let lh = layout.preview_line_height as i32;
                let mut gy = body_top + lh;
                while gy < body_top + body_h - 1 {
                    fill(hdc, box_left + 1, gy, width - 2, 1, pat_col);
                    gy += lh;
                }
            }
        }
    }

    // Top-right Load & Save icon buttons (adapt width when rendering text/glyph labels).
    let btn_h = (header_h - px(scale, 4)).max(px(scale, 18));
    let btn_w_for = |is_save: bool| -> i32 {
        let base = btn_h;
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
            select(hdc, fonts.folder);
            (text_width(hdc, txt) + px(scale, 10)).max(base)
        } else {
            base
        }
    };
    let load_w = btn_w_for(false);
    let save_w = btn_w_for(true);
    let btn_y = top + ((header_h - btn_h) / 2).max(1);
    let btn_gap = px(scale, 4).max(3);
    let save_x = box_left + width - pad_in - save_w;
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
    let show_icons = copy_x > box_left + pad_in + px(scale, 48);
    let mut hovered_icon: Option<u8> = None;
    if show_icons {
        let load_rect = Rect {
            left: load_x,
            top: btn_y,
            width: load_w,
            height: btn_h,
        };
        let save_rect = Rect {
            left: save_x,
            top: btn_y,
            width: save_w,
            height: btn_h,
        };
        let expand_rect = pane.plot.as_ref().map(|_| Rect {
            left: expand_x,
            top: btn_y,
            width: expand_w,
            height: btn_h,
        });
        let copy_rect = pane.plot.as_ref().map(|_| Rect {
            left: copy_x,
            top: btn_y,
            width: copy_w,
            height: btn_h,
        });
        let hit = |r: Rect| {
            overlay.hover_point.is_some_and(|(hx, hy)| {
                hx >= r.left && hx < r.left + r.width && hy >= r.top && hy < r.top + r.height
            })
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
        if let Some(cr) = copy_rect {
            let fg = if copy_hot {
                colours.accent
            } else {
                colours.dim
            };
            let bg = if copy_hot {
                colours.selected
            } else {
                colours.backdrop
            };
            if copy_hot {
                fill_round_rect(
                    hdc,
                    cr.left,
                    cr.top,
                    cr.width,
                    cr.height,
                    px(scale, 5).max(3),
                    bg,
                );
            }
            let side = px(scale, 15)
                .min(cr.width - px(scale, 6))
                .min(cr.height - px(scale, 6))
                .max(11);
            let ix = cr.left + (cr.width - side) / 2;
            let iy = cr.top + (cr.height - side) / 2;
            let ink = rgy_launcher::mark::cas_plot_copy_mask(side as u32);
            draw_star(
                hdc,
                Rect {
                    left: ix,
                    top: iy,
                    width: side,
                    height: side,
                },
                &ink,
                fg,
                bg,
            );
        }
        if let Some(er) = expand_rect {
            let fg = if expand_hot || pane.plot_expanded {
                colours.accent
            } else {
                colours.dim
            };
            let bg = if expand_hot {
                colours.selected
            } else {
                colours.backdrop
            };
            if expand_hot {
                fill_round_rect(
                    hdc,
                    er.left,
                    er.top,
                    er.width,
                    er.height,
                    px(scale, 5).max(3),
                    bg,
                );
            }
            let side = px(scale, 15)
                .min(er.width - px(scale, 6))
                .min(er.height - px(scale, 6))
                .max(11);
            let ix = er.left + (er.width - side) / 2;
            let iy = er.top + (er.height - side) / 2;
            let ink = rgy_launcher::mark::cas_plot_expand_mask(side as u32, pane.plot_expanded);
            draw_star(
                hdc,
                Rect {
                    left: ix,
                    top: iy,
                    width: side,
                    height: side,
                },
                &ink,
                fg,
                bg,
            );
        }
        draw_cas_icon_button(
            hdc,
            fonts,
            load_rect,
            colours,
            icon_cache,
            resolved_icons,
            scale,
            lang,
            false,
            load_hot,
        );
        draw_cas_icon_button(
            hdc,
            fonts,
            save_rect,
            colours,
            icon_cache,
            resolved_icons,
            scale,
            lang,
            true,
            save_hot,
        );
        field.calc_plot_copy_rect = copy_rect;
        field.calc_plot_expand_rect = expand_rect;
        field.calc_load_rect = Some(load_rect);
        field.calc_save_rect = Some(save_rect);
    } else {
        field.calc_plot_copy_rect = None;
        field.calc_plot_expand_rect = None;
        field.calc_load_rect = None;
        field.calc_save_rect = None;
    }

    let header_right = if show_icons {
        copy_x - px(scale, 8)
    } else {
        box_left + width - pad_in
    };
    let title_str = match pane.draft_name.as_deref() {
        Some(name) if !name.is_empty() => {
            if pane.draft_dirty {
                alloc::format!("{name} •")
            } else {
                String::from(name)
            }
        }
        _ if pane.draft_dirty => String::from("•"),
        _ => String::new(),
    };
    let tw = if title_str.is_empty() {
        0
    } else {
        select(hdc, fonts.row);
        draw_run(
            hdc,
            &title_str,
            box_left + pad_in,
            top + layout.preview_title_top as i32,
            colours.accent,
            (header_right - (box_left + pad_in)).max(1),
        )
    };
    select(hdc, fonts.folder);
    let (hint, hint_col) = match hovered_icon {
        Some(3) => (
            rgy_launcher::text::cas_plot_copy_tooltip(lang),
            colours.accent,
        ),
        Some(2) => (
            rgy_launcher::text::cas_plot_expand_tooltip(pane.plot_expanded, lang),
            colours.accent,
        ),
        Some(v) => (
            rgy_launcher::text::cas_icon_tooltip(v == 1, lang),
            colours.accent,
        ),
        None if pane.plot_focused => (
            rgy_launcher::text::calc_plot_focus_hint(lang),
            colours.accent,
        ),
        None => (
            rgy_launcher::text::calc_header_hint(lang, pane.results_focused),
            colours.dim,
        ),
    };
    let hx = if tw == 0 {
        box_left + pad_in
    } else {
        box_left + pad_in + tw + px(scale, 10)
    };
    let h_room = (header_right - hx).max(0);
    if h_room > 0 {
        draw_run(
            hdc,
            hint,
            hx,
            top + layout.preview_title_top as i32 + px(scale, 2),
            hint_col,
            h_room,
        );
    }
    fill(hdc, box_left, body_top - 1, width, 1, colours.border);

    let rx = divider_x;
    let rw = (box_left + width - divider_x).max(px(scale, 20));
    fill(hdc, rx, body_top, rw, body_h, colours.selected);
    let div_col = if pane.results_focused {
        colours.accent
    } else {
        colours.border
    };
    fill(hdc, divider_x, body_top, 1, body_h, div_col);
    if pane.results_focused {
        frame(hdc, rx, body_top, rw, body_h, colours.accent);
    }

    let cas_font_family = pane
        .skin
        .as_ref()
        .and_then(|s| s.font_family.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cas_font_size = pane.skin.as_ref().and_then(|s| s.font_size);
    let line_h = match cas_font_size {
        Some(sz) => (font_height(i32::from(sz), scale) + px(scale, 6)).max(px(scale, 16)),
        None => layout.preview_line_height as i32,
    };
    let visible_rows = (body_h / line_h.max(1)).max(1) as usize;
    let total_rows = pane.lines.len();
    let effective_scroll = pane.scroll.min(total_rows.saturating_sub(visible_rows));
    let has_scrollbar = total_rows > visible_rows;
    let bar_w = px(scale, 3).max(2);
    let bar_reserve = if has_scrollbar { px(scale, 7) } else { 0 };
    let results_text_left = rx + pad_in;
    let results_text_right = (rx + rw - pad_in - bar_reserve).max(results_text_left + 1);
    field.calc_results_rect = Some(Rect {
        left: rx,
        top: body_top,
        width: (rw - bar_reserve).max(1),
        height: body_h,
    });
    field.calc_text_left = results_text_left;
    field.calc_text_top = body_top + px(scale, 2);
    field.calc_line_height = line_h;
    field.calc_scroll = effective_scroll;
    field.calc_font_family.set(cas_font_family);
    field.calc_font_size = cas_font_size;
    field.calc_scale = scale;

    select(
        hdc,
        fonts.cas_body_font(cas_font_family, cas_font_size, scale),
    );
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

    let left_inner_left = box_left + pad_in;
    let left_inner_right = divider_x - pad_in;
    let max_left_w = (left_inner_right - left_inner_left).max(1);

    let mut y = body_top + px(scale, 2);
    for (offset, line) in pane.lines.iter().enumerate().skip(effective_scroll) {
        if y + line_h > body_top + body_h + px(scale, 2) {
            break;
        }
        if offset == pane.active_line && pane.lines.len() > 1 {
            let band_y = y - px(scale, 1);
            let left_band_w = (divider_x - box_left - 1).max(1);
            fill(
                hdc,
                box_left + 1,
                band_y,
                left_band_w,
                line_h,
                colours.selected,
            );
            let bar_w = px(scale, 2).max(2);
            fill(hdc, box_left + 1, band_y, bar_w, line_h, colours.accent);
            fill(hdc, rx + 1, band_y, bar_w, line_h, colours.accent);
        }
        let line_diag = pane.diagnostics.get(offset).and_then(|d| d.as_deref());
        if line_diag.is_some() {
            let err_bg = blend_bgr(colours.backdrop, 0x0044_44E0, 18, 100);
            let left_band_w = (divider_x - box_left - 1).max(1);
            fill(
                hdc,
                box_left + 1,
                y - px(scale, 1),
                left_band_w,
                line_h,
                err_bg,
            );
            fill(
                hdc,
                box_left + 1,
                y - px(scale, 1),
                px(scale, 2).max(2),
                line_h,
                0x0055_55E8,
            );
        }
        let mut total_w = 0i32;
        for (seg, _) in &line.spans {
            total_w += text_width(hdc, seg);
        }
        let mut ex = if total_w <= max_left_w {
            left_inner_right - total_w
        } else {
            left_inner_left
        };
        let span_bgr = |kind: rgy_launcher::CalcSpanKind| -> u32 {
            if let Some(syn) = pane.syntax {
                match kind {
                    rgy_launcher::CalcSpanKind::Number => syn.number.bgr(),
                    rgy_launcher::CalcSpanKind::Function => syn.command.bgr(),
                    rgy_launcher::CalcSpanKind::Operator => syn.operator.bgr(),
                    rgy_launcher::CalcSpanKind::Variable => syn.variable.bgr(),
                    rgy_launcher::CalcSpanKind::Unit => syn.unit.bgr(),
                    rgy_launcher::CalcSpanKind::Comment => syn.comment.bgr(),
                    rgy_launcher::CalcSpanKind::Plain => colours.text,
                }
            } else {
                match kind {
                    rgy_launcher::CalcSpanKind::Variable => colours.accent,
                    rgy_launcher::CalcSpanKind::Operator | rgy_launcher::CalcSpanKind::Function => {
                        colours.match_
                    }
                    rgy_launcher::CalcSpanKind::Unit => colours.latency,
                    rgy_launcher::CalcSpanKind::Comment => colours.dim,
                    rgy_launcher::CalcSpanKind::Number | rgy_launcher::CalcSpanKind::Plain => {
                        colours.text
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
                    let raw_w = text_width(hdc, &seg[bi..bi + ch.len_utf8()]);
                    if ch_pos == b_open || ch_pos == b_close {
                        let cw = raw_w.max(px(scale, 4));
                        let bg = blend_bgr(colours.backdrop, colours.accent, 28, 100);
                        let draw_w = cw.min((left_inner_right - bx).max(0));
                        if draw_w > 0 {
                            fill(hdc, bx, y + 1, draw_w, (line_h - 2).max(1), bg);
                            fill(
                                hdc,
                                bx,
                                y + line_h - px(scale, 2).max(2),
                                draw_w,
                                px(scale, 2).max(1),
                                colours.accent,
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
            let col = span_bgr(*kind);
            ex += draw_run(hdc, seg, ex, y, col, (left_inner_right - ex).max(1));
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
                let x0 = results_text_left + text_width(hdc, &rl.text[..b0]);
                let mut x1 = results_text_left + text_width(hdc, &rl.text[..b1]);
                if s1 > rl.end && x1 <= x0 + px(scale, 4) {
                    x1 = x0 + px(scale, 6);
                }
                let sx = x0.min(results_text_right);
                let sw = (x1.min(results_text_right) - sx).max(0);
                if sw > 0 {
                    has_row_sel = true;
                    fill(hdc, sx, y, sw, line_h, colours.accent);
                }
            }
            if !rl.text.is_empty() {
                if !has_row_sel && pane.syntax.is_some() {
                    let mut rx_cur = results_text_left;
                    for (seg, kind) in rgy_launcher::highlight_calc_result(rl.text) {
                        if rx_cur >= results_text_right {
                            break;
                        }
                        let col = span_bgr(kind);
                        rx_cur += draw_run(
                            hdc,
                            &seg,
                            rx_cur,
                            y,
                            col,
                            (results_text_right - rx_cur).max(1),
                        );
                    }
                } else {
                    draw_run(
                        hdc,
                        rl.text,
                        results_text_left,
                        y,
                        colours.text,
                        (results_text_right - results_text_left).max(1),
                    );
                }
            } else if let Some(diag) = line_diag {
                draw_run(
                    hdc,
                    diag,
                    results_text_left,
                    y,
                    0x0077_77F2,
                    (results_text_right - results_text_left).max(1),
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
                let cx =
                    (results_text_left + text_width(hdc, &rl.text[..cb])).min(results_text_right);
                fill(
                    hdc,
                    cx,
                    y + 1,
                    px(scale, 2).max(2),
                    line_h - 2,
                    colours.accent,
                );
            }
        }
        y += line_h;
    }

    if has_scrollbar {
        let track_top = body_top + px(scale, 4);
        let track_h = (body_h - px(scale, 8)).max(px(scale, 8));
        let track_x = (rx + rw - bar_w - px(scale, 3)).max(rx + 1);
        field.calc_scrollbar_rect = Some(Rect {
            left: (track_x - px(scale, 3)).max(rx),
            top: track_top,
            width: bar_w + px(scale, 6),
            height: track_h,
        });
        field.calc_scrollbar_total = total_rows;
        field.calc_scrollbar_visible = visible_rows;
        if let Some((thumb_h, thumb_y)) = rgy_launcher::layout::scrollbar_thumb(
            total_rows as u32,
            visible_rows as u32,
            effective_scroll as u32,
            track_h as u32,
        ) {
            let thumb_col = if pane.results_focused {
                colours.accent
            } else {
                colours.dim
            };
            if rounded {
                let rad = px(scale, 2);
                fill_round_rect(hdc, track_x, track_top, bar_w, track_h, rad, colours.border);
                fill_round_rect(
                    hdc,
                    track_x,
                    track_top + thumb_y as i32,
                    bar_w,
                    thumb_h as i32,
                    rad,
                    thumb_col,
                );
            } else {
                fill(hdc, track_x, track_top, bar_w, track_h, colours.border);
                fill(
                    hdc,
                    track_x,
                    track_top + thumb_y as i32,
                    bar_w,
                    thumb_h as i32,
                    thumb_col,
                );
            }
        }
    }

    if plot_h > 0
        && let Some(plot) = &pane.plot
    {
        let plot_top = body_top + body_h;
        let plot_bottom = plot_top + plot_h;
        let grip_h = px(scale, rgy_launcher::layout::PLOT_GRIP_HEIGHT as i32).max(8);
        let div_y = plot_bottom - grip_h / 2;
        field.calc_plot_top = plot_top;
        field.calc_plot_bottom = plot_bottom;
        field.calc_plot_divider_y = Some(div_y);
        field.calc_plot_left = box_left;
        field.calc_plot_width = width;
        fill(hdc, box_left, plot_top, width, 1, colours.border);
        let legend_h = if plot.kind != rgy_launcher::CalcPlotKind::Surface3D
            && !plot.series.is_empty()
            || pane.plot_backend.is_some()
        {
            px(scale, 15).max(14)
        } else {
            0
        };
        let tick_b = if plot.kind == rgy_launcher::CalcPlotKind::Surface3D {
            px(scale, 4)
        } else {
            px(scale, 15).max(13)
        };
        let tick_l = if plot.kind == rgy_launcher::CalcPlotKind::Surface3D {
            px(scale, 8)
        } else {
            px(scale, 36).max(28)
        };
        let px0 = box_left + pad_in + tick_l;
        let py0 = plot_top + px(scale, 4) + legend_h;
        let pw = (width - pad_in * 2 - tick_l - px(scale, 4)).max(24);
        let ph = (plot_h - px(scale, 6) - legend_h - tick_b - grip_h).max(20);
        field.calc_plot_canvas_rect = Some(Rect {
            left: px0,
            top: py0,
            width: pw,
            height: ph,
        });

        let grid_col = blend_bgr(colours.backdrop, colours.border, 55, 100);
        let bgr_to_rgb = |c: u32| ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF);
        let pal = rgy_launcher::PlotPalette {
            bg: bgr_to_rgb(colours.backdrop),
            grid: bgr_to_rgb(grid_col),
            axis: bgr_to_rgb(colours.dim),
            border: bgr_to_rgb(colours.border),
            dim: bgr_to_rgb(colours.dim),
            text: bgr_to_rgb(colours.text),
            series: [
                bgr_to_rgb(colours.accent),
                bgr_to_rgb(colours.latency),
                bgr_to_rgb(colours.match_),
                bgr_to_rgb(colours.text),
            ],
        };
        let series_cols = [
            colours.accent,
            colours.latency,
            colours.match_,
            colours.text,
        ];

        // The GPU's picture is placed only when it is the size of this canvas.
        let gpu_ref = pane
            .plot_gpu_frame
            .as_ref()
            .filter(|f| f.width == pw as u32 && f.height == ph as u32);
        let gpu_placed = gpu_ref.is_some();

        // Dedicated non-overlapping legend strip above the plot frame.
        if legend_h > 0 {
            select(hdc, fonts.folder);
            let ly = plot_top + px(scale, 3);
            let mut lx = box_left + pad_in;
            let right_lim = box_left + width
                - pad_in
                - if pane.plot_backend.is_some() {
                    px(scale, 38)
                } else {
                    0
                };
            if plot.kind == rgy_launcher::CalcPlotKind::Surface3D {
                if let Some(surf) = &plot.surface {
                    let lbl = alloc::format!("3D: {}", surf.label);
                    draw_run(hdc, &lbl, lx, ly, colours.accent, (right_lim - lx).max(1));
                }
            } else {
                for (si, series) in plot.series.iter().enumerate() {
                    let col = series_cols[si % series_cols.len()];
                    let chip = px(scale, 10).max(6);
                    let lw = text_width(hdc, &series.label);
                    let need = chip + px(scale, 4) + lw + px(scale, 10);
                    if lx + need > right_lim && si > 0 {
                        let more = alloc::format!("+{}", plot.series.len() - si);
                        draw_run(hdc, &more, lx, ly, colours.dim, (right_lim - lx).max(1));
                        break;
                    }
                    fill(hdc, lx, ly + px(scale, 6), chip, 2, col);
                    lx += chip + px(scale, 4);
                    draw_run(hdc, &series.label, lx, ly, col, (right_lim - lx).max(1));
                    lx += lw + px(scale, 10);
                }
            }
            if pane.plot_backend.is_some() {
                // The badge says what this frame shows: the GPU's picture only when the picture here is that one, and the software's otherwise.
                let said = if gpu_placed { "GPU" } else { "CPU" };
                let bw = text_width(hdc, said);
                let col = if gpu_placed {
                    colours.latency
                } else {
                    colours.dim
                };
                draw_run(hdc, said, box_left + width - pad_in - bw, ly, col, bw + 2);
            }
        }

        // Hover snap to closest 2D curve point.
        let snap = overlay.hover_point.and_then(|(hx, hy)| {
            if hx >= px0 && hx < px0 + pw && hy >= py0 && hy < py0 + ph {
                plot.snap_nearest(
                    pane.plot_view,
                    (hx - px0) as f64,
                    (hy - py0) as f64,
                    pw as f64,
                    ph as f64,
                    px(scale, 28) as f64,
                )
            } else {
                None
            }
        });

        let stroke_scale = (scale as f32 / 100.0).clamp(1.0, 2.5);
        let owned_canvas;
        let canvas = if let Some(gpu_canvas) = gpu_ref {
            gpu_canvas
        } else {
            owned_canvas = rgy_launcher::render_plot_canvas(
                plot,
                pane.plot_view,
                pal,
                pw as u32,
                ph as u32,
                stroke_scale,
                snap.as_ref(),
            );
            &owned_canvas
        };
        blit_plot_canvas(hdc, px0, py0, canvas);
        if pane.plot_focused {
            frame(hdc, px0, py0, pw, ph, colours.accent);
            if pw > 4 && ph > 4 {
                frame(hdc, px0 + 1, py0 + 1, pw - 2, ph - 2, colours.accent);
            }
        }

        select(hdc, fonts.folder);
        if plot.kind == rgy_launcher::CalcPlotKind::Surface3D {
            for (ax, ay, lbl) in
                rgy_launcher::project_3d_axis_labels(pane.plot_view, pw as f32, ph as f32)
            {
                let tx = (px0 + ax as i32 - 3).clamp(px0 + 2, px0 + pw - 10);
                let ty = (py0 + ay as i32 - 6).clamp(py0 + 1, py0 + ph - 14);
                draw_run(hdc, lbl, tx, ty, colours.dim, 16);
            }
        } else {
            let (x_min, x_max, y_min, y_max) = plot.view_bounds(pane.plot_view);
            if x_min < x_max && y_min < y_max {
                let mut last_x_end = i32::MIN;
                for (xv, lbl) in rgy_launcher::nice_ticks(x_min, x_max, 6, plot.prefer_pi_ticks) {
                    let tx_c = px0 + (((xv - x_min) / (x_max - x_min)) * (pw - 1) as f64) as i32;
                    let lw = text_width(hdc, &lbl);
                    let tx = (tx_c - lw / 2).clamp(px0, (px0 + pw - lw).max(px0));
                    if tx >= last_x_end + px(scale, 6) {
                        draw_run(hdc, &lbl, tx, py0 + ph + 1, colours.dim, lw + 2);
                        last_x_end = tx + lw;
                    }
                }
                let mut last_y_bot = i32::MIN;
                for (yv, lbl) in rgy_launcher::nice_ticks(y_min, y_max, 4, false)
                    .into_iter()
                    .rev()
                {
                    let ty_c = py0 + (((y_max - yv) / (y_max - y_min)) * (ph - 1) as f64) as i32;
                    let ty = (ty_c - px(scale, 6)).clamp(py0, (py0 + ph - px(scale, 13)).max(py0));
                    if ty >= last_y_bot + px(scale, 2) {
                        let lw = text_width(hdc, &lbl);
                        let tx = (px0 - lw - px(scale, 4)).max(box_left + 2);
                        draw_run(hdc, &lbl, tx, ty, colours.dim, tick_l);
                        last_y_bot = ty + px(scale, 12);
                    }
                }
            }
            if let Some((hx, hy)) = overlay.hover_point
                && hx >= px0
                && hx < px0 + pw
                && hy >= py0
                && hy < py0 + ph
            {
                let fx = (hx - px0) as f64 / (pw - 1).max(1) as f64;
                let fy = (hy - py0) as f64 / (ph - 1).max(1) as f64;
                let xv = x_min + fx * (x_max - x_min);
                let yv = y_max - fy * (y_max - y_min);
                fill(hdc, hx, py0, 1, ph, grid_col);
                let coord = if let Some(sn) = &snap {
                    if let Some(sl) = sn.slope {
                        alloc::format!("{}: ({:.3}, {:.3}) m={sl:.3}", sn.label, sn.x, sn.y)
                    } else {
                        alloc::format!("{}: ({:.3}, {:.3})", sn.label, sn.x, sn.y)
                    }
                } else {
                    alloc::format!("x={xv:.3}, y={yv:.3}")
                };
                draw_run(
                    hdc,
                    &coord,
                    px0 + px(scale, 4),
                    py0 + 2,
                    colours.text,
                    (pw - 8).max(1),
                );
            }
        }

        // Bottom resize grip bar below the plot (drag down to expand, drag up to shrink).
        let tol = px(scale, 5).max(5);
        let div_hot = overlay.hover_point.is_some_and(|(hx, hy)| {
            hx >= box_left && hx < box_left + width && (hy - div_y).abs() <= tol
        });
        let cx = box_left + width / 2;
        if div_hot {
            let strip_col = blend_bgr(colours.backdrop, colours.accent, 14, 100);
            fill(
                hdc,
                box_left + 1,
                plot_bottom - grip_h,
                (width - 2).max(1),
                grip_h,
                strip_col,
            );
            let gw = px(scale, 38).min((width - 16).max(12));
            let gh = px(scale, 2).max(2);
            fill(hdc, cx - gw / 2, div_y - gh, gw, gh, colours.accent);
            fill(hdc, cx - gw / 2, div_y + 1, gw, gh, colours.accent);
        } else {
            let gw = px(scale, 28).min((width - 16).max(10));
            fill(hdc, cx - gw / 2, div_y - 2, gw, 1, colours.dim);
            fill(hdc, cx - gw / 2, div_y + 1, gw, 1, colours.dim);
        }
    }

    if !footer_text.is_empty() {
        let foot_y = body_top + body_h + plot_h;
        fill(hdc, box_left, foot_y, width, 1, colours.border);
        select(hdc, fonts.folder);
        draw_run(
            hdc,
            footer_text,
            box_left + pad_in,
            foot_y + px(scale, 3),
            if pane.signature_hint.is_some() {
                colours.accent
            } else {
                colours.dim
            },
            (width - pad_in * 2).max(1),
        );
    }
}

/// Blit a cached scaled (and optionally tinted) `0xAARRGGBB` [`rgy_launcher::IconImage`] over background BGR `under`, using horizontal run-length fills.
fn blit_cached_icon(hdc: HDC, x: i32, y: i32, scaled: &rgy_launcher::IconImage, under: u32) {
    let side = scaled.width as i32;
    if side <= 0 {
        return;
    }
    for row in 0..side {
        let mut col = 0;
        while col < side {
            let argb = scaled.pixels[(row * side + col) as usize];
            let alpha = ((argb >> 24) & 0xff) as u8;
            if alpha == 0 {
                col += 1;
                continue;
            }
            let r = (argb >> 16) & 0xff;
            let g = (argb >> 8) & 0xff;
            let b = argb & 0xff;
            let bgr = (b << 16) | (g << 8) | r;
            let blended = over(bgr, under, alpha);
            let mut end = col + 1;
            while end < side && scaled.pixels[(row * side + end) as usize] == argb {
                end += 1;
            }
            fill(hdc, x + col, y + row, end - col, 1, blended);
            col = end;
        }
    }
}

/// Draw a built-in customizable vector or badge icon for a search result row.
#[allow(clippy::too_many_arguments)]
fn draw_custom_row_icon(
    hdc: HDC,
    fonts: &Fonts,
    x: i32,
    y: i32,
    size: i32,
    kind: IconKind,
    style: rgy_launcher::IconStyle,
    fg: u32,
    faint: u32,
    bg: u32,
    scale: u32,
) {
    let s = px(scale, 1).max(1);
    if style == rgy_launcher::IconStyle::Text {
        let badge = rgy_launcher::IconSlot::from_kind(kind).text_badge();
        fill(hdc, x, y + s, size, (size - 2 * s).max(8), faint);
        frame(hdc, x, y + s, size, (size - 2 * s).max(8), fg);
        select(hdc, fonts.folder);
        let tw = text_width(hdc, badge);
        let tx = x + ((size - tw) / 2).max(1);
        draw_run(hdc, badge, tx, y + s, fg, size);
        return;
    }
    let body = if matches!(
        style,
        rgy_launcher::IconStyle::Minimal | rgy_launcher::IconStyle::Mono
    ) {
        bg
    } else {
        faint
    };
    let draw_box = |bx: i32, by: i32, bw: i32, bh: i32| {
        if style == rgy_launcher::IconStyle::Rounded {
            fill_round_rect(hdc, bx, by, bw, bh, px(scale, 3).max(2), body);
        } else {
            fill(hdc, bx, by, bw, bh, body);
        }
        frame(hdc, bx, by, bw, bh, fg);
    };
    match kind {
        IconKind::Folder => {
            let tab_w = (size * 44 / 100).max(4 * s);
            let tab_h = (3 * s).min(size / 4).max(s);
            fill(hdc, x, y + s, tab_w, tab_h, fg);
            draw_box(x, y + s + tab_h, size, (size - 2 * s - tab_h).max(6 * s));
        }
        IconKind::Document => {
            let dw = (size * 72 / 100).max(8 * s);
            let dx = x + (size - dw) / 2;
            draw_box(dx, y + s, dw, (size - 2 * s).max(8 * s));
            for r in 0..3 {
                let ly = y + 5 * s + r * 3 * s;
                if ly + s < y + size - 2 * s {
                    fill(hdc, dx + 2 * s, ly, (dw - 4 * s).max(2 * s), s, fg);
                }
            }
        }
        IconKind::Image => {
            draw_box(x + s, y + 2 * s, size - 2 * s, size - 4 * s);
            fill(hdc, x + 4 * s, y + 5 * s, 2 * s, 2 * s, fg);
            fill(hdc, x + 3 * s, y + size - 5 * s, size - 6 * s, 2 * s, fg);
        }
        IconKind::Video => {
            draw_box(x + s, y + 3 * s, size - 2 * s, size - 6 * s);
            let cx = x + size / 2 - s;
            let cy = y + size / 2;
            fill(hdc, cx, cy - 2 * s, s, 5 * s, fg);
            fill(hdc, cx + s, cy - s, s, 3 * s, fg);
            fill(hdc, cx + 2 * s, cy, s, s, fg);
        }
        IconKind::Audio => {
            fill(hdc, x + 3 * s, y + size - 6 * s, 4 * s, 3 * s, fg);
            fill(hdc, x + 6 * s, y + 3 * s, s, size - 7 * s, fg);
            fill(hdc, x + 6 * s, y + 3 * s, 5 * s, 2 * s, fg);
        }
        IconKind::Application => {
            draw_box(x + s, y + 2 * s, size - 2 * s, size - 4 * s);
            fill(hdc, x + s, y + 2 * s, size - 2 * s, 3 * s, fg);
            fill(hdc, x + 4 * s, y + 8 * s, 2 * s, s, fg);
            fill(hdc, x + 7 * s, y + 8 * s, 4 * s, s, fg);
        }
        IconKind::File => {
            let dw = (size * 72 / 100).max(8 * s);
            let dx = x + (size - dw) / 2;
            draw_box(dx, y + s, dw, (size - 2 * s).max(8 * s));
            fill(hdc, dx + dw - 3 * s, y + s, 3 * s, 3 * s, fg);
        }
    }
}

/// Draw a customizable CAS header Load or Save button (custom image, custom glyph, or built-in style).
#[allow(clippy::too_many_arguments)]
fn draw_cas_icon_button(
    hdc: HDC,
    fonts: &Fonts,
    rect: Rect,
    colours: &Colours,
    icon_cache: &mut Icons,
    resolved_icons: &rgy_launcher::ResolvedIcons,
    scale: u32,
    lang: Lang,
    is_save: bool,
    hovered: bool,
) {
    let bg = if hovered {
        colours.selected
    } else {
        colours.backdrop
    };
    let tint_bgr = resolved_icons
        .color
        .map(rgy_launcher::Rgb::bgr)
        .unwrap_or(colours.dim);
    let fg = if hovered { colours.accent } else { tint_bgr };
    if hovered {
        fill_round_rect(
            hdc,
            rect.left,
            rect.top,
            rect.width,
            rect.height,
            px(scale, 5).max(3),
            bg,
        );
    }

    let slot = if is_save {
        rgy_launcher::IconSlot::CasSave
    } else {
        rgy_launcher::IconSlot::CasLoad
    };
    if let Some(spec) = resolved_icons.slot(slot) {
        match spec {
            rgy_launcher::CustomIconSpec::Image(img) => {
                let side = (rect.width - px(scale, 6))
                    .min(rect.height - px(scale, 6))
                    .max(10) as u32;
                let tint = if resolved_icons.tint_mono {
                    resolved_icons.color
                } else {
                    None
                };
                let scaled = icon_cache.get_scaled_custom(img, side, tint).clone();
                let ix = rect.left + (rect.width - side as i32) / 2;
                let iy = rect.top + (rect.height - side as i32) / 2;
                blit_cached_icon(hdc, ix, iy, &scaled, bg);
                return;
            }
            rgy_launcher::CustomIconSpec::Glyph(g) => {
                select(hdc, fonts.folder);
                let tw = text_width(hdc, g);
                let tx = rect.left + ((rect.width - tw) / 2).max(2);
                let ty = rect.top + ((rect.height - px(scale, 13)) / 2).max(1);
                draw_run(hdc, g, tx, ty, fg, rect.width - 4);
                return;
            }
        }
    }

    if matches!(
        resolved_icons.style,
        rgy_launcher::IconStyle::Text | rgy_launcher::IconStyle::Hidden
    ) {
        let label = rgy_launcher::text::cas_icon_text_label(is_save, lang);
        select(hdc, fonts.folder);
        let tw = text_width(hdc, label);
        let tx = rect.left + ((rect.width - tw) / 2).max(2);
        let ty = rect.top + ((rect.height - px(scale, 13)) / 2).max(1);
        draw_run(hdc, label, tx, ty, fg, rect.width - 4);
        return;
    }

    let side = px(scale, 16)
        .min(rect.width - px(scale, 6))
        .min(rect.height - px(scale, 6))
        .max(12);
    let ix = rect.left + (rect.width - side) / 2;
    let iy = rect.top + (rect.height - side) / 2;
    let ink = if matches!(
        resolved_icons.style,
        rgy_launcher::IconStyle::Minimal | rgy_launcher::IconStyle::Mono
    ) {
        rgy_launcher::mark::cas_arrow_mask(side as u32, is_save)
    } else if is_save {
        rgy_launcher::mark::cas_save_mask(side as u32)
    } else {
        rgy_launcher::mark::cas_load_mask(side as u32)
    };
    draw_star(
        hdc,
        Rect {
            left: ix,
            top: iy,
            width: side,
            height: side,
        },
        &ink,
        fg,
        bg,
    );
}

/// Map a pointer `(x, y)` (device pixels) inside `field.calc_results_rect` to a char index.
pub fn calc_index_at(
    hdc: HDC,
    fonts: &Fonts,
    results_text: &str,
    field: &Field,
    x: i32,
    y: i32,
) -> usize {
    let lines = rgy_launcher::query::split_lines(results_text);
    if lines.is_empty() {
        return 0;
    }
    let scale = if field.calc_scale == 0 {
        SCALE_PERCENT
    } else {
        field.calc_scale
    };
    let prev = select(
        hdc,
        fonts.cas_body_font(field.calc_font_family.as_str(), field.calc_font_size, scale),
    );
    let rel_y = (y - field.calc_text_top).max(0) / field.calc_line_height.max(1);
    let line_idx = (field.calc_scroll + rel_y as usize).min(lines.len() - 1);
    let line = &lines[line_idx];
    let idx = line.start + line_col_at(hdc, line.text, field.calc_text_left, x);
    select(hdc, prev.cast());
    idx
}

/// Map a pointer `(x, y)` (device pixels) on the CAS scrollbar track to a first-visible row index.
pub(crate) fn calc_scroll_top_at(
    field: &Field,
    x: i32,
    y: i32,
    require_inside: bool,
) -> Option<usize> {
    let rect = field.calc_scrollbar_rect?;
    if require_inside
        && (x < rect.left
            || x >= rect.left + rect.width
            || y < rect.top
            || y >= rect.top + rect.height)
    {
        return None;
    }
    let max_top = field
        .calc_scrollbar_total
        .saturating_sub(field.calc_scrollbar_visible);
    if max_top == 0 || rect.height <= 0 {
        return Some(0);
    }
    let rel = (y - rect.top).clamp(0, rect.height) as u64;
    let top = ((rel * max_top as u64) + (rect.height as u64 / 2)) / rect.height as u64;
    Some((top as usize).min(max_top))
}

/// Draw the file preview panel using `layout` metrics.
#[allow(clippy::too_many_arguments)]
fn draw_preview(
    hdc: HDC,
    fonts: &Fonts,
    colours: &Colours,
    preview: &Preview,
    preview_query: Option<&str>,
    box_left: i32,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    layout: &Layout,
    mark: &rgy_launcher::mark::Mark,
    scale: u32,
    lang: Lang,
) {
    if height <= 0 || width <= 0 {
        return;
    }
    fill(hdc, box_left, top, width, height, colours.backdrop);
    frame(hdc, box_left, top, width, height, colours.border);
    let inset = left - box_left;
    let star = star_rect_of(
        box_left,
        top,
        layout.preview_header_height as i32,
        width,
        scale,
    );
    let title_room = match star {
        Some(rect) => (rect.left - left).max(0),
        None => width.saturating_sub(inset),
    };
    select(hdc, fonts.row);
    let badge = preview.status_badge(lang);
    let header_title = alloc::format!("{}  {badge}", preview.title);
    draw_run(
        hdc,
        &header_title,
        left,
        top + layout.preview_title_top as i32,
        colours.text,
        title_room,
    );
    if let Some(rect) = star {
        let colour = if preview.starred {
            colours.accent
        } else {
            colours.dim
        };
        draw_star(
            hdc,
            rect,
            mark.ink(preview.starred),
            colour,
            colours.backdrop,
        );
    }
    select(hdc, fonts.folder);
    let line_height = layout.preview_line_height as i32;
    let mut y = top + layout.preview_header_height as i32;
    let body_room = width.saturating_sub(inset + px(scale, 8)).max(1);
    for detail in &preview.details {
        if y + line_height > top + height {
            break;
        }
        // Truncate at measured width instead of a fixed char cap.
        draw_run(hdc, detail, left, y, colours.dim, body_room);
        y += line_height;
    }
    let ext = preview.title.rsplit_once('.').map(|(_, e)| e);
    let has_above_sentinel = preview.start_line > 1;
    for (idx, line) in preview.lines.iter().enumerate().skip(preview.scroll) {
        if y + line_height > top + height {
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
            fill(
                hdc,
                box_left + px(scale, 2),
                y,
                width - px(scale, 4),
                line_height,
                colours.selected,
            );
        }
        let mut x = left;
        if let Some(n) = line_no {
            let num = alloc::format!("{n:>4}  ");
            let nw = draw_run(hdc, &num, x, y, colours.dim, body_room);
            x += nw;
        }
        let rem_init = (left + body_room - x).max(0);
        if rem_init > 0 {
            // Highlight the full line and clip during draw (avoids dropping late matches).
            for (seg, kind) in rgy_launcher::highlight::highlight_line(line, ext, preview_query) {
                let rem = (left + body_room - x).max(0);
                if rem <= 0 {
                    break;
                }
                let seg_colour = match kind {
                    rgy_launcher::TokenKind::Plain => {
                        if is_hl {
                            colours.text
                        } else {
                            colours.dim
                        }
                    }
                    rgy_launcher::TokenKind::Keyword => colours.accent,
                    rgy_launcher::TokenKind::StringLit => colours.latency,
                    rgy_launcher::TokenKind::Comment => colours.dim,
                    rgy_launcher::TokenKind::Number | rgy_launcher::TokenKind::Match => {
                        colours.match_
                    }
                };
                if kind == rgy_launcher::TokenKind::Match {
                    let mw = text_width(hdc, &seg).min(rem);
                    fill(hdc, x, y, mw, line_height, colours.selected);
                }
                x += draw_run(hdc, &seg, x, y, seg_colour, rem);
            }
        }
        y += line_height;
    }
}

/// Draw the settings, help, new-tab, context, or palette list panel.
#[allow(clippy::too_many_arguments)]
fn draw_settings(
    hdc: HDC,
    fonts: &Fonts,
    colours: &Colours,
    rows: &[(String, String)],
    swatches: &[Option<rgy_launcher::Rgb>],
    visuals: &[rgy_launcher::RowVisual],
    selected: usize,
    panel_top: usize,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    layout: &Layout,
    scale: u32,
    rounded: bool,
    hover_point: Option<(i32, i32)>,
    hover_colour: u32,
    pill_colour: u32,
) {
    if height <= 0 {
        return;
    }
    fill(hdc, 0, top, width, height, colours.backdrop);
    frame(hdc, 0, top, width, height, colours.border);
    let row = layout.row_height as i32;
    let inner = (width - px(scale, 12) * 2).max(0);
    let start = panel_top.min(rows.len());
    let inset = px(scale, rgy_launcher::layout::SELECTION_INSET as i32);
    for (i, (label, value)) in rows.iter().enumerate().skip(start) {
        let vis = i - start;
        let y = top + px(scale, PANEL_INSET as i32) + vis as i32 * row;
        if y + row > top + height {
            break;
        }
        let hovered = i != selected
            && hover_point.is_some_and(|(hx, hy)| hx < width && hy >= y && hy < y + row);
        if i == selected {
            if rounded {
                fill_round_rect(
                    hdc,
                    inset,
                    y + px(scale, 1),
                    width - inset * 2,
                    row - px(scale, 2),
                    px(scale, rgy_launcher::layout::SELECTION_RADIUS as i32),
                    colours.selected,
                );
                fill_round_rect(
                    hdc,
                    inset,
                    y + px(scale, 7),
                    px(scale, 3),
                    row - px(scale, 14),
                    px(scale, 2),
                    colours.accent,
                );
            } else {
                fill(hdc, 0, y, width, row, colours.selected);
                fill(hdc, 0, y, px(scale, 3), row, colours.accent);
            }
        } else if hovered {
            if rounded {
                fill_round_rect(
                    hdc,
                    inset,
                    y + px(scale, 1),
                    width - inset * 2,
                    row - px(scale, 2),
                    px(scale, rgy_launcher::layout::SELECTION_RADIUS as i32),
                    hover_colour,
                );
            } else {
                fill(hdc, 0, y, width, row, hover_colour);
            }
        }
        let visual = visuals.get(i).copied().unwrap_or_default();
        if visual.modified {
            let dot = px(scale, 4).max(3);
            let dx = left - px(scale, 7);
            let dy = y + (row - dot) / 2;
            if rounded {
                fill_round_rect(hdc, dx, dy, dot, dot, dot / 2, colours.accent);
            } else {
                fill(hdc, dx, dy, dot, dot, colours.accent);
            }
        }
        let visual_swatch = match visual.kind {
            rgy_launcher::RowKind::Swatch(c) => Some(c),
            _ => None,
        };
        let swatch = swatches.get(i).copied().flatten().or(visual_swatch);
        let swatch_size = px(scale, 10);
        let swatch_gap = if swatch.is_some() {
            swatch_size + px(scale, 6)
        } else {
            0
        };
        let widget_gap = match visual.kind {
            rgy_launcher::RowKind::Toggle(_) => px(scale, 32),
            rgy_launcher::RowKind::Slider { .. } => px(scale, 56),
            _ => 0,
        };
        let prev = select(hdc, fonts.folder);
        let row_font = select(hdc, fonts.row);
        let label_width = text_width(hdc, label).min(inner);
        select(hdc, row_font.cast());
        let pill_pad = if !value.is_empty() { px(scale, 6) } else { 0 };
        let value_width = text_width(hdc, value)
            .min(inner.saturating_sub(label_width + swatch_gap + widget_gap + pill_pad * 2));
        select(hdc, fonts.row);
        draw_run(
            hdc,
            label,
            left,
            y + px(scale, 6),
            if i == selected {
                colours.text
            } else {
                colours.dim
            },
            inner.saturating_sub(value_width + swatch_gap + widget_gap + pill_pad * 2),
        );
        let accessory_right = left + inner - value_width - pill_pad * 2;
        if let Some(rgb) = swatch {
            let sx = accessory_right - swatch_gap;
            let sy = y + (row - swatch_size) / 2;
            fill(hdc, sx, sy, swatch_size, swatch_size, rgb.bgr());
            frame(hdc, sx, sy, swatch_size, swatch_size, colours.border);
        }
        match visual.kind {
            rgy_launcher::RowKind::Toggle(on) => {
                let tw = px(scale, 24);
                let th = px(scale, 12);
                let tx = accessory_right - swatch_gap - widget_gap + px(scale, 2);
                let ty = y + (row - th) / 2;
                let track_bg = if on {
                    colours.accent
                } else {
                    blend_bgr(colours.border, colours.backdrop, 70, 100)
                };
                if rounded {
                    fill_round_rect(hdc, tx, ty, tw, th, th / 2, track_bg);
                } else {
                    fill(hdc, tx, ty, tw, th, track_bg);
                }
                let thumb = (th - px(scale, 4)).max(4);
                let thumb_x = if on {
                    tx + tw - thumb - px(scale, 2)
                } else {
                    tx + px(scale, 2)
                };
                let thumb_y = ty + (th - thumb) / 2;
                if rounded {
                    fill_round_rect(hdc, thumb_x, thumb_y, thumb, thumb, thumb / 2, colours.text);
                } else {
                    fill(hdc, thumb_x, thumb_y, thumb, thumb, colours.text);
                }
            }
            rgy_launcher::RowKind::Slider {
                permille,
                default_permille,
            } => {
                let sw = px(scale, 48);
                let sh = px(scale, 4).max(2);
                let sx = accessory_right - swatch_gap - widget_gap + px(scale, 2);
                let sy = y + (row - sh) / 2;
                fill(hdc, sx, sy, sw, sh, colours.border);
                let fw = ((sw * i32::from(permille.min(1000))) / 1000).clamp(0, sw);
                if fw > 0 {
                    fill(hdc, sx, sy, fw, sh, colours.accent);
                }
                let def_x =
                    sx + ((sw * i32::from(default_permille.min(1000))) / 1000).clamp(0, sw - 2);
                fill(
                    hdc,
                    def_x,
                    sy - px(scale, 2),
                    px(scale, 2).max(1),
                    sh + px(scale, 4),
                    colours.dim,
                );
            }
            _ => {}
        }
        if !value.is_empty() {
            let vx = left + inner - value_width - pill_pad;
            let pill_x = vx - pill_pad;
            let pill_w = value_width + pill_pad * 2;
            let pill_h = px(scale, 20);
            let pill_y = y + (row - pill_h) / 2;
            let is_shortcut_pill = value == "Ctrl+E";
            let bg = if i == selected {
                blend_bgr(colours.selected, colours.backdrop, 35, 100)
            } else {
                pill_colour
            };
            if rounded {
                fill_round_rect(hdc, pill_x, pill_y, pill_w, pill_h, px(scale, 5), bg);
            } else {
                fill(hdc, pill_x, pill_y, pill_w, pill_h, bg);
            }
            select(hdc, fonts.folder);
            draw_run(
                hdc,
                value,
                vx,
                y + px(scale, 7),
                if is_shortcut_pill {
                    colours.accent
                } else {
                    colours.text
                },
                value_width,
            );
        }
        select(hdc, prev.cast());
    }
}

/// Rows for the active modal panel, or `None` when showing results.
fn panel_of(view: &View) -> Option<&[(String, String)]> {
    match view.mode {
        Mode::Settings => Some(&view.settings),
        Mode::Help => Some(&view.help),
        Mode::NewTab => Some(&view.new_tab),
        Mode::Context => Some(&view.context),
        Mode::Palette => Some(&view.palette),
        _ => None,
    }
}

/// The row of the panel that is marked. The help marks none of its rows.
fn selected_of(view: &View) -> usize {
    match view.mode {
        Mode::Settings => view.settings_selected,
        Mode::NewTab => view.new_tab_selected,
        Mode::Context => view.context_selected,
        Mode::Palette => view.palette_selected,
        _ => usize::MAX,
    }
}

/// Draw one result row with icon, middle-elided highlighted name, context, and star mark.
#[allow(clippy::too_many_arguments)]
fn draw_row(
    hdc: HDC,
    fonts: &Fonts,
    colours: &Colours,
    row: &Row,
    slot: Option<u32>,
    left: i32,
    top: i32,
    row_h: i32,
    width: i32,
    under: u32,
    mark: &rgy_launcher::mark::Mark,
    icons: &mut Icons,
    resolved_icons: &rgy_launcher::ResolvedIcons,
    scale: u32,
    non_color_cues: bool,
) {
    let icon_size = px(scale, ICON_SIZE);
    let icon_y = top + px(scale, 5);
    let kind = row.icon().kind;
    let custom_spec = resolved_icons.for_row(kind, row.name());
    let hide_gutter =
        custom_spec.is_none() && resolved_icons.style == rgy_launcher::IconStyle::Hidden;
    if let Some(spec) = custom_spec {
        match spec {
            rgy_launcher::CustomIconSpec::Image(img) => {
                let tint = if resolved_icons.tint_mono {
                    resolved_icons.color
                } else {
                    None
                };
                let scaled = icons
                    .get_scaled_custom(img, icon_size.max(1) as u32, tint)
                    .clone();
                blit_cached_icon(hdc, left, icon_y, &scaled, under);
            }
            rgy_launcher::CustomIconSpec::Glyph(g) => {
                let fg = resolved_icons
                    .color
                    .map(rgy_launcher::Rgb::bgr)
                    .unwrap_or(colours.accent);
                select(hdc, fonts.folder);
                let tw = text_width(hdc, g);
                let tx = left + ((icon_size - tw) / 2).max(0);
                draw_run(
                    hdc,
                    g,
                    tx,
                    icon_y + px(scale, 1),
                    fg,
                    icon_size + px(scale, 6),
                );
            }
        }
    } else if !hide_gutter {
        if resolved_icons.style == rgy_launcher::IconStyle::System {
            if let Some(icon) = icons.get(row) {
                draw_icon(hdc, icon, left, icon_y, icon_size);
            }
        } else {
            let fg = resolved_icons
                .color
                .map(rgy_launcher::Rgb::bgr)
                .unwrap_or_else(|| {
                    if resolved_icons.style == rgy_launcher::IconStyle::Mono {
                        colours.text
                    } else {
                        match kind {
                            IconKind::Folder => colours.accent,
                            IconKind::Document => colours.text,
                            IconKind::Image => colours.match_,
                            IconKind::Video | IconKind::Audio => colours.latency,
                            IconKind::Application => colours.accent,
                            IconKind::File => colours.dim,
                        }
                    }
                });
            let faint = blend_bgr(under, fg, 26, 100);
            draw_custom_row_icon(
                hdc,
                fonts,
                left,
                icon_y,
                icon_size,
                kind,
                resolved_icons.style,
                fg,
                faint,
                under,
                scale,
            );
        }
    }
    let gutter = if hide_gutter { 0 } else { px(scale, GUTTER) };
    let text_left = left + gutter;
    let mut room = width.saturating_sub(gutter);
    let star_rect = star_rect_of(left, top, row_h, width, scale);
    let cloud_label = "[cloud]";
    let mut cloud_x: Option<i32> = None;
    let mut cloud_w: i32 = 0;
    let mut slot_badge: Option<(alloc::string::String, i32, i32)> = None;
    if let Some(rect) = star_rect {
        select(hdc, fonts.folder);
        let mut right_limit = rect.left;
        if let Some(n) = slot
            && rect.left - text_left > px(scale, 60)
        {
            let badge = alloc::format!("{n}");
            let bw = text_width(hdc, &badge);
            let bx = rect.left - bw - px(scale, 6);
            right_limit = bx;
            slot_badge = Some((badge, bx, bw));
        }
        room = room.min((right_limit - text_left - px(scale, 6)).max(0));
        if row.is_cloud {
            let cw = text_width(hdc, cloud_label);
            if right_limit - text_left > cw + px(scale, 28) {
                let cx = right_limit - cw - px(scale, 6);
                cloud_x = Some(cx);
                cloud_w = cw;
                room = room.min((cx - text_left - px(scale, 6)).max(0));
            }
        }
    }
    {
        select(hdc, fonts.row);
        let name = row.name();
        let cut = rgy_launcher::elide::cut(name, room, |text| text_width(hdc, text));
        let mut x = text_left;
        for (text, matched) in rgy_launcher::elide::runs(name, row.matched(), cut) {
            let left_room = room.saturating_sub((x - text_left).max(0));
            if left_room <= 0 {
                break;
            }
            let colour = if matched {
                colours.match_
            } else {
                colours.text
            };
            let run_w = draw_run(hdc, &text, x, top + px(scale, 5), colour, left_room);
            if matched && non_color_cues && run_w > 0 {
                fill(
                    hdc,
                    x,
                    top + px(scale, 20),
                    run_w,
                    px(scale, 2).max(1),
                    colours.match_,
                );
            }
            x += run_w;
            if x - text_left >= room {
                break;
            }
        }
        let context = row.context();
        if !context.is_empty() {
            select(hdc, fonts.folder);
            draw_run(
                hdc,
                context,
                text_left,
                top + row_h - px(scale, 17),
                colours.dim,
                room,
            );
        }
    }
    // Every row shows a star (accent when starred, dim outline otherwise) for click toggling.
    if let Some(rect) = star_rect {
        if let Some(cx) = cloud_x {
            select(hdc, fonts.folder);
            draw_run(
                hdc,
                cloud_label,
                cx,
                top + px(scale, 6),
                colours.dim,
                cloud_w + 2,
            );
        }
        if let Some((badge, bx, bw)) = slot_badge {
            select(hdc, fonts.folder);
            draw_run(hdc, &badge, bx, top + px(scale, 6), colours.dim, bw + 2);
        }
        let colour = if row.starred {
            colours.accent
        } else {
            colours.dim
        };
        draw_star(hdc, rect, mark.ink(row.starred), colour, under);
    }
}

/// Square star icon box side in model units (shared geometry with `rgy_launcher::mark`).
const STAR_WIDTH: i32 = 18;

/// Right inset of the star icon in model units.
const STAR_INSET: i32 = 6;

/// Star mark rect for a row in device pixels, or `None` when too narrow.
pub(crate) fn star_rect_of(
    left: i32,
    top: i32,
    row_h: i32,
    width: i32,
    scale: u32,
) -> Option<Rect> {
    let side = px(scale, STAR_WIDTH);
    let inset = px(scale, STAR_INSET);
    if side <= 0 || row_h < side {
        return None;
    }
    // Guard against placing the box left of content on narrow windows.
    let room = width.saturating_sub(inset).saturating_sub(side);
    if width < inset + side {
        return None;
    }
    Some(Rect {
        left: left + room,
        top: top + (row_h - side) / 2,
        width: side,
        height: side,
    })
}

/// Blit a top-down `0xAARRGGBB` [`rgy_launcher::PlotCanvas`] onto `hdc` in one GDI call.
fn blit_plot_canvas(hdc: HDC, x: i32, y: i32, canvas: &rgy_launcher::PlotCanvas) {
    if canvas.width == 0 || canvas.height == 0 || canvas.pixels.is_empty() {
        return;
    }
    let info = BitmapInfo {
        header: BitmapInfoHeader {
            size: core::mem::size_of::<BitmapInfoHeader>() as u32,
            width: canvas.width as i32,
            height: -(canvas.height as i32),
            planes: 1,
            bits: 32,
            compression: BI_RGB,
            image_size: 0,
            x_pixels_per_meter: 0,
            y_pixels_per_meter: 0,
            colors_used: 0,
            colors_important: 0,
        },
        colors: [0; 1],
    };
    unsafe {
        SetDIBitsToDevice(
            hdc,
            x,
            y,
            canvas.width,
            canvas.height,
            0,
            0,
            0,
            canvas.height,
            canvas.pixels.as_ptr().cast::<core::ffi::c_void>(),
            &info,
            DIB_RGB_COLORS,
        );
    }
}

/// Blit the alpha-coverage star mask over `under` (GDI lacks per-pixel alpha fill).
fn draw_star(hdc: HDC, rect: Rect, ink: &[u8], colour: u32, under: u32) {
    let side = rect.width.min(rect.height);
    if side <= 0 || ink.len() < (side * side) as usize {
        return;
    }
    for y in 0..side {
        let mut x = 0;
        while x < side {
            let coverage = ink[(y * side + x) as usize];
            if coverage == 0 {
                x += 1;
                continue;
            }
            // Batch horizontal runs of identical coverage into one FillRect.
            let mut end = x + 1;
            while end < side && ink[(y * side + end) as usize] == coverage {
                end += 1;
            }
            fill(
                hdc,
                rect.left + x,
                rect.top + y,
                end - x,
                1,
                over(colour, under, coverage),
            );
            x = end;
        }
    }
}

/// Alpha-blend `colour` over `under` with `coverage` in 0..=255 (exact at 255).
fn over(colour: u32, under: u32, coverage: u8) -> u32 {
    let mut laid = 0u32;
    for shift in [0u32, 8, 16] {
        let from = ((colour >> shift) & 0xFF) as i32;
        let onto = ((under >> shift) & 0xFF) as i32;
        let mixed = onto + (from - onto) * i32::from(coverage) / 255;
        laid |= (mixed.clamp(0, 255) as u32) << shift;
    }
    laid
}

/// Status line height in model units.
const STATUS_HEIGHT: i32 = 19;

const TAB_PADDING: i32 = 10;

/// Gap between tabs in model units (hit-test returns `None` in gaps).
const TAB_GAP: i32 = 6;

const TAB_UNDERLINE: i32 = 2;

const TAB_TEXT_TOP: i32 = 3;

/// Device-pixel rectangle.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rect {
    pub(crate) left: i32,
    pub(crate) top: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Column {
    rect: Rect,
    row: i32,
}

impl Column {
    /// Fit `entries` into `rect`, returning `None` if even `shortest` overflows.
    fn at(rect: Rect, entries: usize, row: i32, shortest: i32) -> Option<Column> {
        if entries == 0 {
            return None;
        }
        let row = (rect.height / entries as i32).clamp(shortest, row);
        if row * entries as i32 > rect.height {
            return None;
        }
        Some(Column { rect, row })
    }

    fn entry_top(&self, index: usize) -> i32 {
        self.rect.top + index as i32 * self.row
    }
}

fn column_rect(layout: &Layout, window_height: i32) -> Rect {
    Rect {
        left: layout.side_bar_left() as i32,
        top: layout.list_top() as i32,
        width: layout.side_bar_width() as i32,
        height: (window_height - layout.border as i32 - layout.padding as i32)
            .saturating_sub(layout.list_top() as i32),
    }
}

fn results_width(layout: &Layout) -> i32 {
    layout.list_width() as i32
}

fn results_right(layout: &Layout) -> i32 {
    layout.content_left() as i32 + results_width(layout)
}

/// Visible tab rects in device pixels (shared by draw and hit-test).
pub(crate) fn tab_rects(
    hdc: HDC,
    fonts: &Fonts,
    view: &View,
    layout: &Layout,
    scale: u32,
) -> Vec<Rect> {
    let mut out = Vec::new();
    if layout.tabs == 0 {
        return out;
    }
    let top = layout.tabs_top() as i32;
    let height = layout.tabs as i32;
    let pad = px(scale, TAB_PADDING);
    let gap = px(scale, TAB_GAP);
    let left = layout.tabs_left() as i32;
    let right = layout.content_left() as i32 + layout.content_width() as i32;
    let prev = select(hdc, fonts.row);
    let mut x = left;
    for label in &view.tabs {
        let width = text_width(hdc, label) + pad * 2;
        if x + width > right {
            break;
        }
        out.push(Rect {
            left: x,
            top,
            width,
            height,
        });
        x += width + gap;
    }
    select(hdc, prev.cast());
    out
}

/// `+` button rect in device pixels (shared by draw and hit-test), or `None` without a strip.
pub(crate) fn new_tab_rect(layout: &Layout) -> Option<Rect> {
    if layout.tabs == 0 {
        return None;
    }
    let left = layout.new_tab_left() as i32;
    // Bounded to `+`'s own width regardless of left/right placement.
    let right = layout.new_tab_right() as i32;
    Some(Rect {
        left,
        top: layout.tabs_top() as i32,
        width: (right - left).max(0),
        height: layout.tabs as i32,
    })
}

/// Draw the tab strip above the input field (underline marks active tab).
#[allow(clippy::too_many_arguments)]
fn draw_tabs(
    hdc: HDC,
    fonts: &Fonts,
    colours: &Colours,
    view: &View,
    layout: &Layout,
    scale: u32,
    hover_point: Option<(i32, i32)>,
    hover_colour: u32,
) {
    let rects = tab_rects(hdc, fonts, view, layout, scale);
    let pad = px(scale, TAB_PADDING);
    let underline = px(scale, TAB_UNDERLINE);
    let rounded = view.corners.is_rounded();
    for (i, rect) in rects.iter().enumerate() {
        let active = i == view.active_tab;
        let hovered = view.hover_highlight
            && !active
            && hover_point.is_some_and(|(hx, hy)| {
                hx >= rect.left
                    && hx < rect.left + rect.width
                    && hy >= rect.top
                    && hy < rect.top + rect.height
            });
        if hovered {
            if rounded {
                fill_round_rect(
                    hdc,
                    rect.left,
                    rect.top + px(scale, 2),
                    rect.width,
                    rect.height - px(scale, 4),
                    px(scale, 5),
                    hover_colour,
                );
            } else {
                fill(
                    hdc,
                    rect.left,
                    rect.top + px(scale, 2),
                    rect.width,
                    rect.height - px(scale, 4),
                    hover_colour,
                );
            }
        }
        let custom = view.tab_accents.get(i).copied().flatten().map(|c| c.bgr());
        select(hdc, fonts.row);
        draw_run(
            hdc,
            &view.tabs[i],
            rect.left + pad,
            rect.top + px(scale, TAB_TEXT_TOP),
            if active {
                custom.unwrap_or(colours.text)
            } else if hovered {
                colours.text
            } else {
                colours.dim
            },
            rect.width - pad * 2,
        );
        if active {
            fill(
                hdc,
                rect.left,
                rect.top + rect.height - underline,
                rect.width,
                underline,
                custom.unwrap_or(colours.accent),
            );
        } else if let Some(rgb) = custom {
            fill(
                hdc,
                rect.left + pad,
                rect.top + 1,
                rect.width - pad * 2,
                px(scale, 2),
                rgb,
            );
        }
    }
    draw_new_tab(hdc, fonts, colours, layout, scale);
}

/// Draw the dim `+` glyph at the configured end of the tab strip.
fn draw_new_tab(hdc: HDC, fonts: &Fonts, colours: &Colours, layout: &Layout, scale: u32) {
    let Some(rect) = new_tab_rect(layout) else {
        return;
    };
    select(hdc, fonts.row);
    let width = text_width(hdc, "+").min(rect.width);
    draw_run(
        hdc,
        "+",
        rect.left + (rect.width - width) / 2,
        rect.top + px(scale, TAB_TEXT_TOP),
        colours.dim,
        rect.width,
    );
}

/// Draw the actions side bar; selection band and accent hairline appear only in `Mode::Menu`.
#[allow(clippy::too_many_arguments)]
fn draw_column(
    hdc: HDC,
    fonts: &Fonts,
    colours: &Colours,
    view: &View,
    layout: &Layout,
    window_height: i32,
    scale: u32,
    lang: Lang,
) {
    let rect = column_rect(layout, window_height);
    let row = px(scale, SIDE_BAR_ENTRY_HEIGHT as i32);
    let Some(column) = Column::at(
        rect,
        view.menu.len(),
        row,
        px(scale, SIDE_BAR_MINIMUM_ENTRY_HEIGHT as i32),
    ) else {
        draw_too_short(hdc, fonts, colours, rect, scale, lang);
        return;
    };
    let live = view.mode == Mode::Menu;
    fill(
        hdc,
        rect.left,
        rect.top,
        px(scale, 1),
        rect.height,
        if live { colours.accent } else { colours.border },
    );
    let inner = (rect.width - px(scale, 12) * 2).max(0);
    for (i, action) in view.menu.iter().enumerate() {
        let y = column.entry_top(i);
        if live && i == view.menu_selected {
            fill(hdc, rect.left, y, rect.width, column.row, colours.selected);
            fill(hdc, rect.left, y, px(scale, 3), column.row, colours.accent);
        }
        // Measure shortcut first so the label yields space instead of overlapping.
        select(hdc, fonts.folder);
        let shortcut = action.shortcut();
        let shortcut_width = text_width(hdc, shortcut).min(inner);
        select(hdc, fonts.row);
        draw_run(
            hdc,
            action.label(lang),
            rect.left + px(scale, 12),
            y + px(scale, 6),
            colours.text,
            inner - shortcut_width,
        );
        select(hdc, fonts.folder);
        draw_run(
            hdc,
            shortcut,
            rect.left + rect.width - px(scale, 12) - shortcut_width,
            y + px(scale, 7),
            colours.dim,
            shortcut_width,
        );
    }
}

/// Draw the localized overflow message inside the side bar when too short.
fn draw_too_short(hdc: HDC, fonts: &Fonts, colours: &Colours, rect: Rect, scale: u32, lang: Lang) {
    select(hdc, fonts.folder);
    draw_run(
        hdc,
        Text::for_lang(lang).no_room_for_the_actions,
        rect.left + px(scale, 12),
        rect.top + px(scale, 4),
        colours.dim,
        rect.width.saturating_sub(px(scale, 24)),
    );
}

/// Horizontal scroll offset keeping the caret visible with `slack` pixels after it.
fn field_offset(before_w: i32, whole_w: i32, room: i32, slack: i32) -> i32 {
    let room = room.max(0);
    if room == 0 || whole_w <= room {
        return 0;
    }
    (before_w + slack - room).clamp(0, whole_w - room)
}

/// Encode UTF-8 text into a stack `[u16; 128]` buffer when it fits, falling back to `Vec<u16>`.
fn encode_utf16_buf<'a>(
    text: &str,
    stack: &'a mut [u16; 128],
    heap: &'a mut Vec<u16>,
) -> &'a [u16] {
    let mut n = 0usize;
    for unit in text.encode_utf16() {
        if n < stack.len() {
            stack[n] = unit;
            n += 1;
        } else {
            heap.clear();
            heap.reserve(text.len());
            heap.extend_from_slice(&stack[..n]);
            let rest_skip = n;
            heap.extend(text.encode_utf16().skip(rest_skip));
            return heap.as_slice();
        }
    }
    &stack[..n]
}

/// Draw a run of text that may start left of the field, cut at it.
fn draw_clipped(hdc: HDC, text: &str, x: i32, y: i32, colour: u32, clip: &mut RECT) {
    let mut stack = [0u16; 128];
    let mut heap = Vec::new();
    let run = encode_utf16_buf(text, &mut stack, &mut heap);
    if run.is_empty() {
        return;
    }
    unsafe {
        SetTextColor(hdc, colour);
        ExtTextOutW(
            hdc,
            x,
            y,
            ETO_CLIPPED,
            clip,
            run.as_ptr(),
            run.len() as u32,
            core::ptr::null(),
        );
    }
}

/// Character index at client `x` relative to `origin_x` (requires line font selected).
fn line_col_at(hdc: HDC, line: &str, origin_x: i32, x: i32) -> usize {
    let mut bounds: [usize; 128] = [0; 128];
    let mut heap_bounds: Vec<usize> = Vec::new();
    let mut count = 0usize;
    for (byte_at, _) in line.char_indices().skip(1) {
        if count < bounds.len() {
            bounds[count] = byte_at;
        } else {
            if heap_bounds.is_empty() {
                heap_bounds.extend_from_slice(&bounds);
            }
            heap_bounds.push(byte_at);
        }
        count += 1;
    }
    let len = count + if line.is_empty() { 0 } else { 1 };
    let ends: &[usize] = if len == 0 {
        &[]
    } else if !heap_bounds.is_empty() {
        heap_bounds.push(line.len());
        heap_bounds.as_slice()
    } else if count < bounds.len() {
        bounds[count] = line.len();
        &bounds[..len]
    } else {
        heap_bounds.extend_from_slice(&bounds);
        heap_bounds.push(line.len());
        heap_bounds.as_slice()
    };
    let mut low = 0usize;
    let mut high = ends.len();
    while low < high {
        let mid = low + (high - low) / 2;
        let width = text_width(hdc, &line[..ends[mid]]);
        if origin_x + width > x {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    low
}

/// The character index in `query` under `(x, y)` (in client device pixels).
pub fn index_at(hdc: HDC, fonts: &Fonts, query: &str, field: &Field, x: i32, y: i32) -> usize {
    let prev = select(hdc, fonts.field);
    let idx = if !field.multiline || !query.contains('\n') {
        line_col_at(hdc, query, field.text_left, x)
    } else {
        let lines = rgy_launcher::query::split_lines(query);
        if lines.is_empty() {
            0
        } else {
            let rel_y = (y - field.text_top).max(0) / field.line_height.max(1);
            let line_idx = (field.first_line + rel_y as usize).min(lines.len() - 1);
            let line = &lines[line_idx];
            let origin_x = if line_idx == field.caret_line {
                field.text_left
            } else {
                field.base_left
            };
            line.start + line_col_at(hdc, line.text, origin_x, x)
        }
    };
    select(hdc, prev.cast());
    idx
}

/// Vertical resize edge at client `x` (matches [`Layout::resize_edge_at`]).
pub fn resize_edge_at(view: &View, scale: u32, x: i32) -> Option<rgy_launcher::layout::ResizeEdge> {
    model_of(view).scaled(scale).resize_edge_at(x)
}

/// Tab index under client `(x, y)`, or `None` outside tabs.
pub fn tab_at(hdc: HDC, fonts: &Fonts, view: &View, scale: u32, x: i32, y: i32) -> Option<usize> {
    let layout = model_of(view).scaled(scale);
    tab_rects(hdc, fonts, view, &layout, scale)
        .iter()
        .position(|rect| {
            x >= rect.left
                && x < rect.left + rect.width
                && y >= rect.top
                && y < rect.top + rect.height
        })
}

/// Whether client `(x, y)` lies inside the tab-strip `+` button.
pub fn new_tab_at(_hdc: HDC, _fonts: &Fonts, view: &View, scale: u32, x: i32, y: i32) -> bool {
    let layout = model_of(view).scaled(scale);
    new_tab_rect(&layout).is_some_and(|rect| {
        x >= rect.left && x < rect.left + rect.width && y >= rect.top && y < rect.top + rect.height
    })
}

/// Whether client `(x, y)` lies inside the query input bar.
pub fn field_at(view: &View, field: &Field, scale: u32, x: i32, y: i32) -> bool {
    let layout = model_of(view).scaled(scale);
    let left = layout.content_left() as i32;
    let right = left + layout.content_width() as i32;
    x >= left && x < right && y >= field.top && y < field.bottom
}

/// Star mark rect for row `index` in device pixels.
pub(crate) fn star_rect(view: &View, index: usize, scale: u32) -> Option<Rect> {
    let base = model_of(view);
    let column = view.mode == Mode::Menu && base.column_fits(view.menu.len() as u32);
    let split = split_active_for(view, base.width, column);
    let layout = base.scaled(scale);
    let list_w = if split {
        (results_width(&layout) * 52) / 100
    } else {
        results_width(&layout)
    };
    star_rect_of(
        layout.content_left() as i32,
        layout.row_top(index as u32) as i32,
        layout.row_height as i32,
        list_w,
        scale,
    )
}

/// Row index whose visible star mark contains client `(x, y)`.
pub fn star_at(view: &View, scale: u32, x: i32, y: i32) -> Option<usize> {
    let base = model_of(view);
    let column = view.mode == Mode::Menu && base.column_fits(view.menu.len() as u32);
    let split = split_active_for(view, base.width, column);
    if view.rows.is_empty() || panel_of(view).is_some() || (view.preview.is_some() && !split) {
        return None;
    }
    (0..view.rows.len()).find(|index| {
        star_rect(view, *index, scale).is_some_and(|rect| {
            x >= rect.left
                && x < rect.left + rect.width
                && y >= rect.top
                && y < rect.top + rect.height
        })
    })
}

/// Split `query` at character index `caret`.
fn split_at_caret(query: &str, caret: usize) -> (&str, &str) {
    let at = query
        .char_indices()
        .nth(caret)
        .map(|(i, _)| i)
        .unwrap_or(query.len());
    (&query[..at], &query[at..])
}

/// Draw single-line text clipped with end ellipsis and return consumed width.
fn draw_run(hdc: HDC, text: &str, x: i32, y: i32, colour: u32, max_width: i32) -> i32 {
    let mut stack = [0u16; 128];
    let mut heap = Vec::new();
    let w = encode_utf16_buf(text, &mut stack, &mut heap);
    if w.is_empty() {
        return 0;
    }
    let size = text_extent(hdc, w);
    unsafe {
        SetTextColor(hdc, colour);
        let mut r = RECT {
            left: x,
            top: y,
            right: x + max_width.max(0),
            bottom: y + size.y,
        };
        DrawTextW(
            hdc,
            w.as_ptr(),
            w.len() as i32,
            &mut r,
            DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
    }
    if max_width > 0 {
        size.x.min(max_width)
    } else {
        size.x
    }
}

fn text_extent(hdc: HDC, text: &[u16]) -> POINT {
    let mut size = POINT { x: 0, y: 0 };
    unsafe {
        GetTextExtentPoint32W(hdc, text.as_ptr(), text.len() as i32, &mut size);
    }
    size
}

fn text_width(hdc: HDC, text: &str) -> i32 {
    let mut stack = [0u16; 128];
    let mut heap = Vec::new();
    let w = encode_utf16_buf(text, &mut stack, &mut heap);
    if w.is_empty() {
        return 0;
    }
    text_extent(hdc, w).x
}

/// Fill a rectangle using the stock `DC_BRUSH` instead of creating and deleting a kernel brush per rectangle.
fn fill(hdc: HDC, x: i32, y: i32, w: i32, h: i32, colour: u32) {
    unsafe {
        let brush = GetStockObject(DC_BRUSH);
        SetDCBrushColor(hdc, colour);
        let r = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        FillRect(hdc, &r, brush);
    }
}

/// Fill a rounded rectangle using `DC_BRUSH` and `NULL_PEN` (`RoundRect` takes diameter = `radius * 2`).
fn fill_round_rect(hdc: HDC, x: i32, y: i32, w: i32, h: i32, radius: i32, colour: u32) {
    if w <= 0 || h <= 0 {
        return;
    }
    unsafe {
        let brush = GetStockObject(DC_BRUSH);
        SetDCBrushColor(hdc, colour);
        let old_brush = SelectObject(hdc, brush);
        let pen = GetStockObject(NULL_PEN);
        let old_pen = SelectObject(hdc, pen);
        RoundRect(hdc, x, y, x + w, y + h, radius * 2, radius * 2);
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
    }
}

/// Draw a hairline around a rectangle using the stock `DC_BRUSH`.
fn frame(hdc: HDC, x: i32, y: i32, w: i32, h: i32, colour: u32) {
    unsafe {
        let brush = GetStockObject(DC_BRUSH);
        SetDCBrushColor(hdc, colour);
        let r = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        FrameRect(hdc, &r, brush);
    }
}

/// Select `font` into `hdc` and return the previous object to restore before deletion.
fn select(hdc: HDC, font: HFONT) -> HANDLE {
    unsafe { SelectObject(hdc, font.cast()) }
}

#[cfg(test)]
mod tests {
    use core::ffi::c_void;

    use alloc::format;
    use alloc::vec;

    /// Regression: single scrolled run keeps the tail visible when caret moves left.
    #[test]
    fn the_field_slides_to_keep_the_caret_in_the_room() {
        let room = 300;
        let slack = 8;
        assert_eq!(field_offset(0, 120, room, slack), 0);
        assert_eq!(field_offset(120, 120, room, slack), 0);
        assert_eq!(field_offset(0, 600, room, slack), 0);
        assert_eq!(field_offset(600, 600, room, slack), 300);
        assert_eq!(field_offset(200, 600, room, slack), 0);
        assert_eq!(field_offset(400, 600, room, slack), 108);
        assert_eq!(field_offset(10, 20, 0, slack), 0);
    }

    use rgy_launcher::Action;
    use rgy_launcher::elide::runs;
    use rgy_launcher::latency::LatencyMeter;

    use super::*;

    fn draw(view: &View) -> (Canvas, i32, i32) {
        draw_at(view, SCALE_PERCENT)
    }

    fn draw_at(view: &View, scale: u32) -> (Canvas, i32, i32) {
        let model = model_of(view);
        let width = device_pixels(model.width, scale) as i32;
        let height = device_pixels(model.height(), scale) as i32;
        let Some(canvas) = Canvas::new(width, height) else {
            panic!("the platform gave no surface to draw on");
        };
        let fonts = Fonts::new(scale);
        let mut icons = Icons::new();
        let painted = unsafe {
            paint(
                canvas.dc,
                view,
                false,
                &mut icons,
                &fonts,
                &Colours::WARM,
                scale,
                Lang::English,
            )
        };
        assert_eq!(
            (painted.0, painted.1),
            (width, height),
            "the picture is the surface"
        );
        (canvas, width, height)
    }

    /// Count columns and rows near `WARM.text` (tolerating ClearType blending).
    fn text_box(canvas: &Canvas, width: i32, height: i32) -> (i32, i32) {
        let (tr, tg, tb) = in_pixels(Colours::WARM.text);
        let near = |x: i32, y: i32| {
            let (r, g, b) = canvas.pixel(x, y);
            (r as i32 - tr as i32).abs() < 40
                && (g as i32 - tg as i32).abs() < 40
                && (b as i32 - tb as i32).abs() < 40
        };
        let mut columns = 0;
        let mut rows = 0;
        for x in 0..width {
            if (0..height).any(|y| near(x, y)) {
                columns += 1;
            }
        }
        for y in 0..height {
            if (0..width).any(|x| near(x, y)) {
                rows += 1;
            }
        }
        (columns, rows)
    }

    /// GDI snaps glyph advances to integer pixels per size, so width scales within 1 px/glyph (measured on "report": 29->44 Segoe UI Variable, 31->46 Win11 Segoe UI,
    #[test]
    fn the_picture_and_its_characters_grow_with_the_scale() {
        let view = View {
            width: 600,
            query: "report".to_string(),
            ..View::default()
        };
        let (small, small_width, small_height) = draw_at(&view, SCALE_PERCENT);
        let (big, big_width, big_height) = draw_at(&view, 150);
        assert!(
            (big_width - small_width * 3 / 2).abs() <= 1,
            "the surface is half again as wide: {big_width} against {small_width}"
        );
        assert!(
            (big_height - small_height * 3 / 2).abs() <= 1,
            "and half again as tall: {big_height} against {small_height}"
        );
        let (small_columns, small_rows) = text_box(&small, small_width, small_height);
        let (big_columns, big_rows) = text_box(&big, big_width, big_height);
        assert!(small_columns > 0 && small_rows > 0, "the query was drawn");
        let half_again = |measure: i32| (measure * 3 + 1) / 2;
        let glyphs = view.query.chars().count() as i32;
        assert!(
            (big_columns - half_again(small_columns)).abs() <= glyphs,
            "the characters are half again as wide, within a pixel a glyph: \
             {big_columns} against {small_columns}, {glyphs} glyphs ({:?})",
            view.query
        );
        assert!(
            (big_rows - half_again(small_rows)).abs() <= 2,
            "and half again as tall, within the two edges of a row of letters: \
             {big_rows} against {small_rows}"
        );
    }

    /// Coordinates of greenish pixels (hue check tolerates glyph blending).
    fn greens(canvas: &Canvas, width: i32, height: i32) -> Vec<(i32, i32)> {
        let mut out = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let (r, g, b) = canvas.pixel(x, y);
                if g as i32 - r as i32 > 30 && g as i32 - b as i32 > 30 {
                    out.push((x, y));
                }
            }
        }
        out
    }

    fn view_with_latency() -> View {
        let mut meter = LatencyMeter::new();
        meter.record(8_100);
        View {
            query: "rela".to_string(),
            latency: meter.view(24),
            ..View::default()
        }
    }

    fn count(canvas: &Canvas, width: i32, height: i32, colour: (u8, u8, u8)) -> usize {
        let mut found = 0;
        for y in 0..height {
            for x in 0..width {
                if canvas.pixel(x, y) == colour {
                    found += 1;
                }
            }
        }
        found
    }

    /// Regression: `model_of` must honor `view.width` so wide windows leave no unpainted bar.
    #[test]
    fn a_width_the_user_chose_reaches_the_picture() {
        let width = 760;
        let mut rows = Vec::new();
        for i in 0..6 {
            rows.push(Row::new(format!("file-{i}.txt"), 0));
        }
        let view = View {
            width,
            query: "rela".to_string(),
            rows,
            mode: Mode::Menu,
            menu: alloc::vec![
                Action::Open,
                Action::OpenFolder,
                Action::CopyPath,
                Action::Preview,
            ],
            ..View::default()
        };

        let model = model_of(&view);
        assert_eq!(model.width, width, "the model carries the view's width");
        assert!(
            model.side_bar != 0,
            "the actions column has room and is drawn"
        );
        assert_eq!(
            model.content_width(),
            width - (model.border + model.padding) * 2,
            "the content spans the wider window"
        );
        assert_eq!(
            model.side_bar_right(),
            width - (model.border + model.padding),
            "the column sits at the right of the wider window"
        );

        let surface = (
            device_pixels(model.width, SCALE_PERCENT) as i32,
            device_pixels(model.height(), SCALE_PERCENT) as i32,
        );
        let Some(canvas) = Canvas::new(surface.0, surface.1) else {
            panic!("the platform gave no surface to draw on");
        };
        let fonts = Fonts::new(SCALE_PERCENT);
        let mut icons = Icons::new();
        let painted = unsafe {
            paint(
                canvas.dc,
                &view,
                false,
                &mut icons,
                &fonts,
                &Colours::WARM,
                SCALE_PERCENT,
                Lang::English,
            )
        };
        assert_eq!(
            (painted.0, painted.1),
            surface,
            "the picture is as wide as the window"
        );

        assert_eq!(
            canvas.pixel(surface.0 - 16, 4),
            in_pixels(Colours::WARM.backdrop),
            "the right of the wider window is painted, not left bare"
        );
    }

    #[test]
    fn the_settings_panel_covers_the_rows_and_marks_its_own() {
        let mut view = view_with_menu(Mode::Typing);
        view.settings = vec![
            ("theme".to_string(), "warm".to_string()),
            ("width".to_string(), "600".to_string()),
        ];
        let (plain, width, height) = draw(&view);
        // BGR byte order for lifted WARM.selected (2026-12-15).
        let band = (0x3B, 0x35, 0x33);
        let with_rows = count(&plain, width, height, band);

        view.mode = Mode::Settings;
        view.settings_selected = 1;
        let (panelled, width, height) = draw(&view);
        let with_panel = count(&panelled, width, height, band);
        assert!(
            with_panel > 0 && with_rows > 0,
            "both typing and settings paint a selected row band: {with_panel} vs {with_rows}"
        );
        let model = Layout::with_rows(view.rows.len() as u32).scaled(SCALE_PERCENT);
        let row_h = model.row_height as i32;
        let y0 = model.list_top() as i32 + px(SCALE_PERCENT, PANEL_INSET as i32) + row_h / 2;
        let y1 = y0 + row_h;
        assert_ne!(
            panelled.pixel(width / 2, y0),
            band,
            "settings row 0 is unselected"
        );
        assert_eq!(
            panelled.pixel(width / 2, y1),
            band,
            "settings row 1 carries the selected band"
        );
        let bright = |canvas: &Canvas| -> usize {
            let mut found = 0;
            for y in 0..height {
                for x in 0..width {
                    let (r, g, b) = canvas.pixel(x, y);
                    if r > 200 && g > 200 && b > 200 {
                        found += 1;
                    }
                }
            }
            found
        };
        assert!(
            bright(&panelled) < bright(&plain),
            "the panel covers the names that were under it"
        );
    }

    /// Regression (2026-11-04): `>settings` has no rows, so `model_of` must reserve panel height.
    #[test]
    fn the_settings_panel_makes_its_own_room_in_a_picture_with_no_rows() {
        let view = View {
            query: ">settings".to_string(),
            mode: Mode::Settings,
            settings: (0..12)
                .map(|i| (alloc::format!("row{i}"), "value".to_string()))
                .collect(),
            settings_selected: 0,
            ..View::default()
        };
        let (canvas, width, height) = draw(&view);
        let one_row = Layout::default().row_height;
        let field = Layout::default().input_height + Layout::default().padding * 2;
        assert!(
            height >= (field + 12 * one_row) as i32,
            "the picture is {height} pixels tall for a twelve-row panel"
        );
        let band = (0x3B, 0x35, 0x33);
        assert!(
            count(&canvas, width, height, band) > 0,
            "the panel's selected row carries its band"
        );
    }

    /// Stale rows must not re-enable the side bar while `Mode::Settings` is active.
    #[test]
    fn the_settings_picture_is_not_squeezed_by_stale_results() {
        let mut view = View {
            query: ">settings".to_string(),
            mode: Mode::Settings,
            settings: (0..12)
                .map(|i| (alloc::format!("row{i}"), "value".to_string()))
                .collect(),
            menu: vec![
                Action::Open,
                Action::OpenFolder,
                Action::CopyPath,
                Action::Preview,
            ],
            ..View::default()
        };
        let without_rows = model_of(&view);
        view.rows = vec![
            Row::new("C:/a/one.txt".to_string(), 0),
            Row::new("C:/a/two.txt".to_string(), 1),
            Row::new("C:/a/three.txt".to_string(), 2),
            Row::new("C:/a/four.txt".to_string(), 3),
        ];
        let with_rows = model_of(&view);

        assert_eq!(
            without_rows.side_bar_width(),
            0,
            "the panel, not the actions, has the keyboard"
        );
        assert_eq!(
            with_rows.side_bar_width(),
            0,
            "stale results do not bring the actions column back"
        );
        assert_eq!(
            with_rows.list_width(),
            without_rows.list_width(),
            "the panel owns the whole content width either way"
        );
    }

    fn view_with_menu(mode: Mode) -> View {
        View {
            query: "toml".to_string(),
            rows: vec![
                Row::new("C:/a/Cargo.toml".to_string(), 0),
                Row::new("C:/a/Cargo.lock".to_string(), 1),
                Row::new("C:/a/crates.toml".to_string(), 2),
                Row::new("C:/a/pyproject.toml".to_string(), 3),
            ],
            menu: vec![
                Action::Open,
                Action::OpenFolder,
                Action::CopyPath,
                Action::Preview,
            ],
            menu_selected: 0,
            mode,
            ..View::default()
        }
    }

    fn column_geometry(view: &View, height: i32) -> (Rect, i32) {
        let model = Layout::with_rows(view.rows.len() as u32).with_side_bar(SIDE_BAR_WIDTH);
        let layout = model.scaled(SCALE_PERCENT);
        let rect = column_rect(&layout, height);
        let row = px(SCALE_PERCENT, SIDE_BAR_ENTRY_HEIGHT as i32);
        let column = Column::at(
            rect,
            view.menu.len(),
            row,
            px(SCALE_PERCENT, SIDE_BAR_MINIMUM_ENTRY_HEIGHT as i32),
        )
        .expect("the column is there");
        (rect, column.row)
    }

    #[test]
    fn the_warm_theme_is_the_palette_the_window_was_drawn_in() {
        let of = Colours::of(&Theme::WARM);
        assert_eq!(of.text, Colours::WARM.text, "text");
        assert_eq!(of.dim, Colours::WARM.dim, "dim");
        assert_eq!(of.match_, Colours::WARM.match_, "matched");
        assert_eq!(of.selected, Colours::WARM.selected, "selected");
        assert_eq!(of.accent, Colours::WARM.accent, "accent");
        assert_eq!(of.latency, Colours::WARM.latency, "latency");
        assert_eq!(of.backdrop, Colours::WARM.backdrop, "backdrop");
        assert_eq!(of.border, Colours::WARM.border, "border");
        assert_eq!(of.background_blue, Colours::WARM.background_blue, "blue");
        assert_eq!(of.background_green, Colours::WARM.background_green, "green");
        assert_eq!(of.background_red, Colours::WARM.background_red, "red");
    }

    #[test]
    fn the_menu_is_marked_only_while_it_has_the_keyboard() {
        let closed = view_with_menu(Mode::Typing);
        let (canvas, _width, height) = draw(&closed);
        let (rect, _row) = column_geometry(&closed, height);
        assert_ne!(
            canvas.pixel(rect.left + 1, rect.top + 2),
            in_pixels(Colours::WARM.accent),
            "the menu is closed and the action is still marked"
        );

        let open = view_with_menu(Mode::Menu);
        let (canvas, _width, height) = draw(&open);
        let (rect, _row) = column_geometry(&open, height);
        assert_eq!(
            canvas.pixel(rect.left + 1, rect.top + 2),
            in_pixels(Colours::WARM.accent),
            "the action the arrows would run is not marked"
        );
    }

    #[test]
    fn the_column_s_edge_is_the_accent_while_the_menu_has_the_keyboard() {
        let closed = view_with_menu(Mode::Typing);
        let (canvas, _width, height) = draw(&closed);
        let (rect, _row) = column_geometry(&closed, height);
        let place = canvas.pixel(rect.left, rect.top + 40);
        assert_ne!(
            place,
            in_pixels(Colours::WARM.accent),
            "the accent is on the column's place with the menu closed"
        );
        assert_ne!(
            place,
            in_pixels(Colours::WARM.border),
            "the column's hairline is drawn with the menu closed"
        );
        let model = model_of(&closed);
        assert_eq!(
            model.side_bar_width(),
            0,
            "and the geometry gives it no room"
        );

        let open = view_with_menu(Mode::Menu);
        let (canvas, _width, height) = draw(&open);
        let (rect, _row) = column_geometry(&open, height);
        assert_eq!(
            canvas.pixel(rect.left, rect.top + 40),
            in_pixels(Colours::WARM.accent),
            "the edge does not say that the menu has the keyboard"
        );
    }

    #[test]
    fn the_time_the_answers_take_is_in_the_picture() {
        let view = view_with_latency();
        let (canvas, width, height) = draw(&view);
        let greens = greens(&canvas, width, height);
        assert!(!greens.is_empty(), "the time is not in the picture");

        let model = Layout::with_rows(view.rows.len() as u32);
        let field_top = model.scaled(SCALE_PERCENT).input_top() as i32;
        let on_the_field: Vec<i32> = greens
            .iter()
            .filter(|(_, y)| *y >= field_top && *y < field_top + 36)
            .map(|(x, _)| *x)
            .collect();
        assert!(
            !on_the_field.is_empty(),
            "the number is not on the line of the query"
        );
        let leftmost = on_the_field.iter().min().copied().unwrap_or(0);
        assert!(
            leftmost > width / 2,
            "the number is not flush right: {leftmost} of {width}"
        );
    }

    #[test]
    fn a_window_without_an_answer_shows_no_time() {
        let view = View {
            query: "rela".to_string(),
            ..View::default()
        };
        let (canvas, width, height) = draw(&view);
        let greens = greens(&canvas, width, height);
        assert!(
            greens.is_empty(),
            "the picture has a figure it never took: {greens:?}"
        );
    }

    #[test]
    fn the_caret_is_drawn_over_an_empty_field() {
        let view = View {
            placeholder: "search…".to_string(),
            ..View::default()
        };
        assert!(view.query.is_empty(), "the field is empty");
        let (canvas, width, height) = draw(&view);
        let layout = model_of(&view).scaled(SCALE_PERCENT);
        let text = in_pixels(Colours::WARM.text);
        let columns: Vec<(i32, usize)> = (0..width)
            .map(|x| {
                (
                    x,
                    (0..height).filter(|&y| canvas.pixel(x, y) == text).count(),
                )
            })
            .filter(|(_, tall)| *tall > 0)
            .collect();
        let tall = device_pixels(21, SCALE_PERCENT) as usize;
        assert_eq!(
            columns,
            vec![
                (layout.content_left() as i32, tall),
                (layout.content_left() as i32 + 1, tall)
            ],
            "the caret, two pixels wide and as tall as the text, at the field's left edge where the first character goes — and nothing else on an empty field is in the text's colour"
        );
        let top = layout.input_top() as i32 + device_pixels(12, SCALE_PERCENT) as i32;
        for y in [top - 1, top + tall as i32] {
            assert_ne!(
                canvas.pixel(layout.content_left() as i32, y),
                text,
                "row {y}"
            );
        }
        assert_eq!(canvas.pixel(layout.content_left() as i32, top), text);
        let background = in_pixels(Colours::WARM.backdrop);
        let from = layout.content_left() as i32 + device_pixels(5, SCALE_PERCENT) as i32;
        let to = layout.content_left() as i32 + layout.content_width() as i32;
        let drawn = (from..to)
            .flat_map(|x| (top..top + tall as i32).map(move |y| (x, y)))
            .filter(|&(x, y)| canvas.pixel(x, y) != background)
            .count();
        assert!(
            drawn > 20,
            "the placeholder is drawn after the caret: {drawn} pixels that are not the background"
        );
    }

    #[test]
    fn the_line_under_the_field_is_above_the_first_row() {
        let view = View {
            query: "rela".to_string(),
            status: "6 resultados".to_string(),
            ..View::default()
        };
        let model = Layout::with_rows(view.rows.len() as u32);
        let layout = model.scaled(SCALE_PERCENT);
        let width = device_pixels(model.width, SCALE_PERCENT) as i32;
        let height = device_pixels(model.height(), SCALE_PERCENT) as i32;
        let Some(canvas) = Canvas::new(width, height) else {
            panic!("the platform gave no surface to draw on");
        };
        let fonts = Fonts::new(SCALE_PERCENT);
        let mut icons = Icons::new();
        let _ = unsafe {
            paint(
                canvas.dc,
                &view,
                false,
                &mut icons,
                &fonts,
                &Colours::WARM,
                SCALE_PERCENT,
                Lang::English,
            )
        };
        let mut lowest = 0;
        for y in 0..height - 2 {
            for x in 1..width - 1 {
                if canvas.pixel(x, y) != in_pixels(Colours::WARM.backdrop) {
                    lowest = y;
                }
            }
        }
        assert!(
            lowest < layout.list_top() as i32,
            "the line under the field is under the first row: {lowest}"
        );
    }

    /// Top-down 32-bit DIB off-screen test surface.
    struct Canvas {
        dc: HDC,
        bits: *mut u8,
        bitmap: HANDLE,
        previous: HANDLE,
        width: i32,
    }

    impl Canvas {
        fn new(width: i32, height: i32) -> Option<Canvas> {
            unsafe {
                let screen = GetDC(core::ptr::null_mut());
                if screen.is_null() {
                    return None;
                }
                let dc = CreateCompatibleDC(screen);
                ReleaseDC(core::ptr::null_mut(), screen);
                if dc.is_null() {
                    return None;
                }
                let info = BitmapInfo {
                    header: BitmapInfoHeader {
                        size: core::mem::size_of::<BitmapInfoHeader>() as u32,
                        width,
                        // Negative height creates a top-down DIB.
                        height: -height,
                        planes: 1,
                        bits: 32,
                        compression: BI_RGB,
                        image_size: 0,
                        x_pixels_per_meter: 0,
                        y_pixels_per_meter: 0,
                        colors_used: 0,
                        colors_important: 0,
                    },
                    colors: [0; 1],
                };
                let mut bits: *mut c_void = core::ptr::null_mut();
                let bitmap = CreateDIBSection(
                    dc,
                    &info,
                    DIB_RGB_COLORS,
                    &mut bits,
                    core::ptr::null_mut(),
                    0,
                );
                if bitmap.is_null() {
                    DeleteDC(dc);
                    return None;
                }
                let previous = SelectObject(dc, bitmap);
                Some(Canvas {
                    dc,
                    bits: bits.cast::<u8>(),
                    bitmap,
                    previous,
                    width,
                })
            }
        }

        fn pixel(&self, x: i32, y: i32) -> (u8, u8, u8) {
            let stride = (self.width * 4) as usize;
            let at = (y as usize) * stride + (x as usize) * 4;
            unsafe {
                let pixel = self.bits.add(at);
                (*pixel, *pixel.add(1), *pixel.add(2))
            }
        }
    }

    impl Drop for Canvas {
        fn drop(&mut self) {
            unsafe {
                // Deselect bitmap before DeleteObject (null handle will not deselect it).
                if !self.previous.is_null() {
                    SelectObject(self.dc, self.previous);
                }
                DeleteObject(self.bitmap);
                DeleteDC(self.dc);
            }
        }
    }

    /// Convert `0x00BBGGRR` to DIB memory order `(B, G, R)`.
    fn in_pixels(colour: u32) -> (u8, u8, u8) {
        ((colour >> 16) as u8, (colour >> 8) as u8, colour as u8)
    }

    #[test]
    fn a_name_with_no_match_is_one_run() {
        let r = runs("report.txt", &[], None);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, "report.txt");
        assert!(!r[0].1);
    }

    #[test]
    fn the_caret_cuts_between_characters() {
        let (before, after) = split_at_caret("faturação", 6);
        assert_eq!(before, "fatura");
        assert_eq!(after, "ção");
    }

    #[test]
    fn a_caret_past_the_end_is_the_end() {
        let (before, after) = split_at_caret("invoice", 99);
        assert_eq!(before, "invoice");
        assert_eq!(after, "");
    }

    #[test]
    fn a_match_splits_the_name_in_two() {
        let r = runs("report.txt", &[0, 1, 2], None);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].0, "rep");
        assert!(r[0].1);
        assert_eq!(r[1].0, "ort.txt");
        assert!(!r[1].1);
    }

    /// Match indices are char offsets, not UTF-8 byte offsets.
    #[test]
    fn a_match_after_an_accent_is_where_the_characters_are() {
        let r = runs("Relatório.txt", &[10, 11, 12], None);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].0, "Relatório.");
        assert!(!r[0].1);
        assert_eq!(r[1].0, "txt");
        assert!(r[1].1);
    }

    #[test]
    fn a_scattered_match_makes_many_runs() {
        let r = runs("abcdef", &[0, 2, 4], None);
        assert_eq!(r.len(), 6);
        assert!(r[0].1 && !r[1].1 && r[2].1 && !r[3].1 && r[4].1 && !r[5].1);
    }

    #[test]
    fn a_span_past_the_end_is_ignored() {
        let r = runs("abc", &[0, 99], None);
        assert_eq!(r.len(), 2);
        assert!(r[0].1);
    }

    fn same_from(column: i32, a: &Canvas, b: &Canvas, width: i32, height: i32) -> bool {
        (0..height).all(|y| (column..width).all(|x| a.pixel(x, y) == b.pixel(x, y)))
    }

    #[test]
    fn a_name_that_does_not_fit_keeps_its_end() {
        let name = "Minutes_of_the_board_meeting_of_the_first_quarter_of_the_fiscal_year_2024.xlsx";
        let view = |name: &str| View {
            rows: vec![Row::new(format!("C:/a/{name}"), 0)],
            selected: 0,
            width: 400,
            ..View::default()
        };
        let fonts = Fonts::new(SCALE_PERCENT);
        let measure = Canvas::new(8, 8).expect("a surface to measure with");
        select(measure.dc, fonts.row);
        let model = model_of(&view(name));
        let room = results_width(&model) - px(SCALE_PERCENT, GUTTER);
        assert!(
            text_width(measure.dc, name) > room,
            "the name does not fit in the narrowest window"
        );
        let cut = rgy_launcher::elide::cut(name, room, |text| text_width(measure.dc, text))
            .expect("it does not fit");
        let shown: String = runs(name, &[], Some(cut))
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        assert!(shown.ends_with(".xlsx"), "{shown}");
        assert!(shown.contains('…'), "{shown}");
        drop(measure);

        let (long, width, height) = draw(&view(name));
        let (cut, cut_width, cut_height) = draw(&view(&shown));
        assert_eq!((width, height), (cut_width, cut_height));
        let from = model.content_left() as i32 + px(SCALE_PERCENT, GUTTER);
        assert!(
            same_from(from, &long, &cut, width, height),
            "the long name is drawn as the name with its middle gone"
        );
        assert!(shown.chars().count() < name.chars().count() - 10, "{shown}");
    }

    #[test]
    fn the_icon_is_the_file_s_own_name() {
        let row = Row::new("C:\\Users\\dana\\report.pdf".to_string(), 0);
        let source = icon_source_for(&row);
        assert_eq!(source.name, "report.pdf");
        assert_eq!(source.attributes, FILE_ATTRIBUTE_NORMAL);
    }

    #[test]
    fn a_folder_asks_with_the_folder_s_own_name() {
        let row = Row::new("C:\\Users\\dana\\Docs".to_string(), 0).with_folder(true);
        let source = icon_source_for(&row);
        assert_eq!(source.name, FOLDER_NAME);
        assert_eq!(source.attributes, FILE_ATTRIBUTE_DIRECTORY);
    }

    #[test]
    fn two_files_with_the_same_extension_share_one_icon_and_extensionless_do_not() {
        let one = icon_source_for(&Row::new("C:/a/report.pdf".to_string(), 0));
        let other = icon_source_for(&Row::new("C:/b/contract.pdf".to_string(), 0));
        assert_eq!(one.key(), other.key());
        assert_eq!(one.key(), ".pdf");
        let exe_a = icon_source_for(&Row::new("C:/a/one.exe".to_string(), 0));
        let exe_b = icon_source_for(&Row::new("C:/b/two.exe".to_string(), 0));
        assert_ne!(exe_a.key(), exe_b.key());
        let readme = icon_source_for(&Row::new("C:/a/README".to_string(), 0));
        let makefile = icon_source_for(&Row::new("C:/b/Makefile".to_string(), 0));
        assert_ne!(readme.key(), makefile.key());
        let folder = icon_source_for(&Row::new("C:/a/Docs".to_string(), 0).with_folder(true));
        assert_ne!(one.key(), folder.key());
    }

    #[test]
    fn a_machine_without_the_variable_face_gets_the_fallback() {
        assert_eq!(face_for(false), FALLBACK_FACE);
        assert_eq!(face_for(true), VARIABLE_FACE);
        assert_ne!(face_for(false), VARIABLE_FACE);
    }

    #[test]
    fn the_face_the_window_ends_up_with_is_the_face_it_asked_for() {
        let asked = face();
        match platform_face(VARIABLE_FACE) {
            Some(given) => assert_eq!(asked, face_for(given.eq_ignore_ascii_case(VARIABLE_FACE))),
            None => assert_eq!(asked, VARIABLE_FACE),
        }
    }

    #[test]
    fn the_cache_does_not_grow_without_bound() {
        let mut icons = Icons::new();
        for i in 0..(ICON_CACHE_LIMIT + 10) {
            let row = Row::new(format!("C:/a/file{i}.txt"), 0);
            icons.get(&row);
        }
        assert!(
            icons.icons.len() <= ICON_CACHE_LIMIT,
            "the cache kept {} icons",
            icons.icons.len()
        );
    }

    #[test]
    fn the_fonts_are_the_size_of_the_screen() {
        assert_eq!(font_height(17, SCALE_PERCENT), 17);
        assert_eq!(font_height(15, SCALE_PERCENT), 15);
        assert_eq!(font_height(13, SCALE_PERCENT), 13);
        assert_eq!(font_height(17, SCALE_PERCENT * 2), 34);
        assert_eq!(font_height(15, SCALE_PERCENT * 2), 30);
        assert_eq!(font_height(13, SCALE_PERCENT * 2), 26);
    }

    #[test]
    fn the_drawing_is_at_the_screen_s_scale() {
        assert_eq!(px(SCALE_PERCENT, ICON_SIZE), 16);
        assert_eq!(px(SCALE_PERCENT * 2, ICON_SIZE), 32);
        assert_eq!(px(SCALE_PERCENT, GUTTER), 24);
        assert_eq!(px(SCALE_PERCENT * 2, GUTTER), 48);
    }

    #[test]
    fn the_help_is_drawn_with_the_settings_panel_s_brush() {
        let rows: Vec<(String, String)> = (0..6)
            .map(|i| (format!("key {i}"), format!("does {i}")))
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
        let (help, width, height) = draw(&help);
        let (settings, settings_width, settings_height) = draw(&settings);
        assert_eq!(
            (width, height),
            (settings_width, settings_height),
            "the same room"
        );
        let plain = View::default();
        let (plain, _) = (draw(&plain).0, ());
        let same = same_from(0, &help, &settings, width, height);
        assert!(same, "the help is the settings panel's picture");
        let differs =
            (0..height).any(|y| (0..width).any(|x| help.pixel(x, y) != plain.pixel(x, y)));
        assert!(differs, "and it is not a picture with no panel");
    }

    #[test]
    fn the_entry_s_height_is_the_layout_s_rule() {
        for rows in [0u32, 1, 2, 3, 4, 8, 12] {
            let layout = Layout::with_rows(rows).with_side_bar(SIDE_BAR_WIDTH);
            let height = device_pixels(layout.height(), SCALE_PERCENT);
            let rect = column_rect(&layout, height as i32);
            for entries in 0..=5usize {
                let drawn = Column::at(
                    rect,
                    entries,
                    px(SCALE_PERCENT, SIDE_BAR_ENTRY_HEIGHT as i32),
                    px(SCALE_PERCENT, SIDE_BAR_MINIMUM_ENTRY_HEIGHT as i32),
                )
                .map(|column| column.row);
                let said = layout
                    .entry_height(entries as u32)
                    .map(|units| px(SCALE_PERCENT, units as i32));
                assert_eq!(drawn, said, "{rows} rows, {entries} entries");
            }
        }
    }

    #[test]
    fn the_column_is_where_the_layout_says() {
        let model = Layout::with_rows(4).with_side_bar(SIDE_BAR_WIDTH);
        let layout = model.scaled(SCALE_PERCENT);
        let height = device_pixels(model.height(), SCALE_PERCENT) as i32;
        let rect = column_rect(&layout, height);
        assert_eq!(rect.left, layout.side_bar_left() as i32);
        assert_eq!(rect.width, layout.side_bar_width() as i32);
        assert_eq!(
            rect.left + rect.width,
            layout.side_bar_right() as i32,
            "the column is flush with the right margin"
        );
        assert_eq!(
            rect.top,
            layout.list_top() as i32,
            "the column starts at the top of the results"
        );
    }

    #[test]
    fn the_results_give_up_the_room_of_the_column() {
        let model = Layout::with_rows(4).with_side_bar(SIDE_BAR_WIDTH);
        let layout = model.scaled(SCALE_PERCENT);
        assert_eq!(
            results_width(&layout),
            layout.content_width() as i32 - SIDE_BAR_WIDTH as i32 - layout.side_bar_gap as i32,
            "the names have what is left of the content"
        );
        assert_eq!(
            results_right(&layout) + layout.side_bar_gap as i32,
            layout.side_bar_left() as i32,
            "the gap is between the names and the column"
        );
    }

    #[test]
    fn a_window_without_the_actions_has_the_whole_width() {
        let layout = Layout::with_rows(4).scaled(SCALE_PERCENT);
        assert_eq!(results_width(&layout), layout.content_width() as i32);
    }

    #[test]
    fn the_column_opens_with_its_first_entry() {
        let rect = Rect {
            left: 395,
            top: 61,
            width: 190,
            height: 120,
        };
        let column = Column::at(rect, 4, 30, 24).expect("the column fits");
        assert_eq!(column.entry_top(0), rect.top, "the first entry is the top");
        assert_eq!(column.entry_top(3), rect.top + 3 * 30);
        assert_eq!(column.row, 30, "the entries are as tall as they can be");
    }

    #[test]
    fn the_column_shrinks_to_fit_a_short_window() {
        let rect = Rect {
            left: 395,
            top: 61,
            width: 190,
            height: 110,
        };
        let column = Column::at(rect, 4, 30, 24).expect("the column still fits");
        assert_eq!(column.row, 27);
        assert!(
            column.entry_top(3) + column.row <= rect.top + rect.height,
            "the last entry ends inside the column"
        );
    }

    #[test]
    fn a_window_with_no_room_for_the_column_has_no_column() {
        let rect = Rect {
            left: 395,
            top: 61,
            width: 190,
            height: 80,
        };
        assert_eq!(Column::at(rect, 4, 30, 24), None);
    }

    #[test]
    fn the_column_is_drawn_where_the_layout_says() {
        let model = Layout::with_rows(4).with_side_bar(SIDE_BAR_WIDTH);
        let layout = model.scaled(SCALE_PERCENT);
        let width = device_pixels(model.width, SCALE_PERCENT) as i32;
        let height = device_pixels(model.height(), SCALE_PERCENT) as i32;
        let Some(canvas) = Canvas::new(width, height) else {
            panic!("the platform gave no surface to draw on");
        };
        let fonts = Fonts::new(SCALE_PERCENT);
        let view = View {
            menu: vec![
                Action::Open,
                Action::OpenFolder,
                Action::CopyPath,
                Action::Preview,
            ],
            menu_selected: 0,
            mode: Mode::Menu,
            ..View::default()
        };
        fill(canvas.dc, 0, 0, width, height, Colours::WARM.backdrop);
        draw_column(
            canvas.dc,
            &fonts,
            &Colours::WARM,
            &view,
            &layout,
            height,
            SCALE_PERCENT,
            Lang::English,
        );
        let edge = layout.side_bar_left() as i32;
        let top = (0..height)
            .find(|&y| canvas.pixel(edge, y) != in_pixels(Colours::WARM.backdrop))
            .expect("the column drew its edge");
        assert_eq!(
            top,
            layout.list_top() as i32,
            "the column opens with the list"
        );
        let x = layout.side_bar_left() as i32 + 10;
        assert_eq!(
            canvas.pixel(x, top),
            in_pixels(Colours::WARM.selected),
            "and the first entry is the selected one"
        );
        unsafe {
            // Restore stock font before `Fonts` drops (GDI refuses to delete a selected font).
            let stock = GetCurrentObject(canvas.dc, OBJ_FONT);
            SelectObject(canvas.dc, stock);
        }
    }

    #[test]
    fn the_preview_fits_in_the_window_the_layout_asked_for() {
        let mut model = Layout::with_rows(1);
        model.preview = 14;
        let window = model.height();
        let panel = window - model.list_top();
        assert_eq!(
            panel,
            model.preview_height() + model.padding + model.border,
            "the panel is the text and the window's own margin"
        );
        let last = model.preview_header_height + 12 * model.preview_line_height;
        assert!(
            last + model.preview_line_height <= panel,
            "the last line of the panel is inside it"
        );
    }

    #[test]
    fn the_preview_says_whether_its_file_is_starred() {
        let panel = |starred: bool| {
            let view = View {
                preview: Some(Preview {
                    title: "notes.txt".to_string(),
                    lines: vec!["zebra".to_string()],
                    starred,
                    ..Preview::default()
                }),
                ..View::default()
            };
            let model = model_of(&view);
            let layout = model.scaled(SCALE_PERCENT);
            let top = layout.list_top() as i32;
            let box_ = star_rect_of(
                0,
                top,
                layout.preview_header_height as i32,
                layout.width as i32,
                SCALE_PERCENT,
            )
            .expect("the panel has room for a mark");
            (view, box_)
        };

        let (starred, box_) = panel(true);
        let (canvas, _width, _height) = draw(&starred);
        let accent = in_pixels(Colours::WARM.accent);
        let dim = in_pixels(Colours::WARM.dim);
        let mut found = 0;
        for y in box_.top..box_.top + box_.height {
            for x in box_.left..box_.left + box_.width {
                if canvas.pixel(x, y) == accent {
                    found += 1;
                }
            }
        }
        assert!(found > 0, "the starred file carries the filled star");

        let (plain, box_) = panel(false);
        let (canvas, _width, _height) = draw(&plain);
        let mut accent_in_box = 0;
        let mut dim_in_box = 0;
        for y in box_.top..box_.top + box_.height {
            for x in box_.left..box_.left + box_.width {
                let pixel = canvas.pixel(x, y);
                if pixel == accent {
                    accent_in_box += 1;
                }
                if pixel == dim {
                    dim_in_box += 1;
                }
            }
        }
        assert_eq!(
            accent_in_box, 0,
            "the file that is not starred has no accent"
        );
        assert!(dim_in_box > 0, "and it carries the outline in the dim");
    }

    #[test]
    fn the_preview_draws_the_details_under_the_title() {
        let with = View {
            preview: Some(Preview {
                title: "notes.txt".to_string(),
                details: vec!["840 B · 2026-12-06 18:41 UTC · document".to_string()],
                ..Preview::default()
            }),
            ..View::default()
        };
        let without = View {
            preview: Some(Preview {
                title: "notes.txt".to_string(),
                ..Preview::default()
            }),
            ..View::default()
        };
        let model = model_of(&with);
        assert_eq!(
            model.height() - model_of(&without).height(),
            model.preview_line_height,
            "the details are one line of the panel"
        );

        let layout = model.scaled(SCALE_PERCENT);
        let (canvas, width, height) = draw(&with);
        let top = layout.list_top() as i32;
        let left = layout.content_left() as i32;
        let background = in_pixels(Colours::WARM.backdrop);
        let first = (top + layout.preview_header_height as i32).min(height);
        let last = (first + layout.preview_line_height as i32).min(height);
        let mut ink = 0;
        for y in first..last {
            for x in left..(width - left) {
                if canvas.pixel(x, y) != background {
                    ink += 1;
                }
            }
        }
        assert!(ink > 0, "the details are painted under the title");
    }

    #[test]
    fn the_key_normalizes_extension_case() {
        let one = icon_source_for(&Row::new("C:/a/Report.PDF".to_string(), 0));
        let other = icon_source_for(&Row::new("C:/b/report.pdf".to_string(), 0));
        assert_eq!(one.key(), ".pdf");
        assert_eq!(other.key(), ".pdf");
    }

    fn view_with_tabs(len: usize) -> View {
        View {
            tabs: (0..len).map(|i| format!("tab{i}")).collect(),
            ..View::default()
        }
    }

    fn strip_context() -> (Canvas, Fonts) {
        let canvas = Canvas::new(8, 8).expect("a surface to measure with");
        (canvas, Fonts::new(SCALE_PERCENT))
    }

    #[test]
    fn the_strip_is_drawn_with_two_tabs_and_not_with_one() {
        let accent = in_pixels(Colours::WARM.accent);
        let (one, one_width, one_height) = draw(&view_with_tabs(1));
        assert_eq!(
            count(&one, one_width, one_height, accent),
            0,
            "one tab is not a strip"
        );
        let (two, two_width, two_height) = draw(&view_with_tabs(2));
        assert!(
            count(&two, two_width, two_height, accent) > 0,
            "the active tab is not marked"
        );
    }

    #[test]
    fn a_window_with_one_tab_is_the_window_there_has_always_been() {
        assert_eq!(
            model_of(&view_with_tabs(1)),
            model_of(&View::default()),
            "a single tab moves nothing"
        );
        assert_eq!(model_of(&view_with_tabs(0)).tabs, 0);
    }

    #[test]
    fn the_strip_is_above_the_field_and_everything_moves_down() {
        let plain = model_of(&View::default());
        let strip = model_of(&view_with_tabs(2));
        assert_eq!(strip.tabs, TAB_STRIP_HEIGHT, "the strip is the geometry's");
        assert_eq!(
            strip.tabs_top(),
            strip.border + strip.padding,
            "the strip is the first thing in the window"
        );
        assert_eq!(strip.input_top(), plain.input_top() + TAB_STRIP_HEIGHT);
        assert_eq!(strip.list_top(), plain.list_top() + TAB_STRIP_HEIGHT);
        assert_eq!(strip.row_top(0), plain.row_top(0) + TAB_STRIP_HEIGHT);
        assert_eq!(strip.height(), plain.height() + TAB_STRIP_HEIGHT);
        assert_eq!(strip.tabs_top() + strip.tabs, strip.input_top());
    }

    #[test]
    fn tab_at_answers_the_tab_under_the_point_and_nothing_else() {
        let view = view_with_tabs(3);
        let (measure, fonts) = strip_context();
        let layout = model_of(&view).scaled(SCALE_PERCENT);
        let rects = tab_rects(measure.dc, &fonts, &view, &layout, SCALE_PERCENT);
        assert_eq!(rects.len(), 3, "three tabs are laid out");

        let at = |x: i32, y: i32| tab_at(measure.dc, &fonts, &view, SCALE_PERCENT, x, y);

        for (i, rect) in rects.iter().enumerate() {
            let (x, y) = (rect.left + rect.width / 2, rect.top + rect.height / 2);
            assert_eq!(at(x, y), Some(i), "the middle of tab {i}");
            assert_eq!(at(rect.left, y), Some(i), "the first pixel of tab {i}");
            assert_eq!(
                at(rect.left + rect.width - 1, y),
                Some(i),
                "the last pixel of tab {i}"
            );
        }

        let first = rects[0];
        let (x, y) = (first.left + 2, first.top + 2);
        assert_eq!(at(x, first.top - 1), None, "above the strip");
        assert_eq!(at(x, first.top + first.height), None, "below the strip");

        let gap = first.left + first.width;
        assert!(
            gap < rects[1].left,
            "there is a gap between the tabs: {gap} against {}",
            rects[1].left
        );
        assert_eq!(at(gap, y), None, "between two tabs");

        assert_eq!(at(first.left - 1, y), None, "left of the first tab");
        let last = rects[2];
        assert_eq!(at(last.left + last.width, y), None, "past the last tab");

        drop(measure);
    }

    #[test]
    fn a_window_with_one_tab_has_no_tab_to_press() {
        let view = view_with_tabs(1);
        let (measure, fonts) = strip_context();
        let layout = model_of(&view).scaled(SCALE_PERCENT);
        assert!(tab_rects(measure.dc, &fonts, &view, &layout, SCALE_PERCENT).is_empty());
        for x in 0..600 {
            for y in 0..120 {
                assert_eq!(
                    tab_at(measure.dc, &fonts, &view, SCALE_PERCENT, x, y),
                    None,
                    "({x}, {y})"
                );
            }
        }
        drop(measure);
    }

    #[test]
    fn the_plus_is_where_the_layout_says() {
        let view = view_with_tabs(3);
        let layout = model_of(&view).scaled(SCALE_PERCENT);
        let rect = new_tab_rect(&layout).expect("the strip is drawn, so the + is");
        assert_eq!(rect.left, layout.new_tab_left() as i32);
        assert_eq!(
            rect.left + rect.width,
            layout.content_left() as i32 + layout.content_width() as i32,
            "the + ends where the content ends"
        );
        assert_eq!(
            rect.top,
            layout.tabs_top() as i32,
            "it is in the strip's band"
        );
        assert_eq!(rect.height, layout.tabs as i32, "and as tall as the strip");
        assert!(
            rect.left > layout.content_left() as i32,
            "and it is inside the content"
        );
    }

    #[test]
    fn new_tab_at_answers_only_inside_the_plus() {
        let view = view_with_tabs(3);
        let (measure, fonts) = strip_context();
        let layout = model_of(&view).scaled(SCALE_PERCENT);
        let rects = tab_rects(measure.dc, &fonts, &view, &layout, SCALE_PERCENT);
        let plus = new_tab_rect(&layout).expect("the strip is drawn, so the + is");
        let at = |x: i32, y: i32| new_tab_at(measure.dc, &fonts, &view, SCALE_PERCENT, x, y);

        let y = plus.top + plus.height / 2;
        assert!(at(plus.left, y), "the first pixel of the +");
        assert!(at(plus.left + plus.width / 2, y), "the middle of the +");
        assert!(at(plus.left + plus.width - 1, y), "the last pixel of the +");
        assert!(at(plus.left + 1, plus.top), "the top of the +");
        assert!(
            at(plus.left + 1, plus.top + plus.height - 1),
            "the bottom of the +"
        );

        assert!(!at(plus.left - 1, y), "left of the +");
        assert!(!at(plus.left + plus.width, y), "right of the +");
        assert!(!at(plus.left + 1, plus.top - 1), "above the +");
        assert!(!at(plus.left + 1, plus.top + plus.height), "below the +");

        let last = rects[rects.len() - 1];
        assert!(
            last.left + last.width < plus.left,
            "the tabs end before the +: {} against {}",
            last.left + last.width,
            plus.left
        );
        let between = (last.left + last.width + plus.left) / 2;
        assert!(!at(between, y), "between the last tab and the +");

        for (i, rect) in rects.iter().enumerate() {
            assert_eq!(
                tab_at(measure.dc, &fonts, &view, SCALE_PERCENT, rect.left + 2, y),
                Some(i),
                "tab {i}"
            );
        }
        drop(measure);
    }

    #[test]
    fn a_window_with_one_tab_has_no_plus_to_press() {
        let view = view_with_tabs(1);
        let (measure, fonts) = strip_context();
        let layout = model_of(&view).scaled(SCALE_PERCENT);
        assert_eq!(new_tab_rect(&layout), None, "one tab is not a strip");
        for x in 0..600 {
            for y in 0..120 {
                assert!(
                    !new_tab_at(measure.dc, &fonts, &view, SCALE_PERCENT, x, y),
                    "({x}, {y})"
                );
            }
        }
        drop(measure);
    }

    #[test]
    fn the_plus_moves_to_the_left_end_and_the_tabs_start_after_it() {
        let view = View {
            plus: rgy_launcher::PlusSide::Left,
            ..view_with_tabs(3)
        };
        let (measure, fonts) = strip_context();
        let layout = model_of(&view).scaled(SCALE_PERCENT);
        let plus = new_tab_rect(&layout).expect("the strip is drawn, so the + is");
        assert_eq!(
            plus.left,
            layout.content_left() as i32,
            "the + starts where the content starts"
        );
        assert_eq!(
            plus.width, layout.new_tab_width as i32,
            "and it is as wide as the + is, not as wide as the strip"
        );
        let rects = tab_rects(measure.dc, &fonts, &view, &layout, SCALE_PERCENT);
        assert_eq!(rects.len(), 3, "every tab is still laid out");
        assert!(
            rects[0].left >= plus.left + plus.width,
            "the first tab starts after the +: {} against {}",
            rects[0].left,
            plus.left + plus.width
        );

        let y = plus.top + plus.height / 2;
        let on_plus = |x: i32| new_tab_at(measure.dc, &fonts, &view, SCALE_PERCENT, x, y);
        assert!(on_plus(plus.left), "the first pixel of the +");
        assert!(
            on_plus(plus.left + plus.width - 1),
            "the last pixel of the +"
        );
        assert!(
            !on_plus(plus.left + plus.width),
            "just right of the + is not the +"
        );
        assert!(
            !on_plus(plus.left - 1),
            "just left of the + is not the + either"
        );
        for (i, rect) in rects.iter().enumerate() {
            assert!(
                !on_plus(rect.left + 2),
                "tab {i} is not the +: a press on a tab must not open the dialog"
            );
            assert_eq!(
                tab_at(measure.dc, &fonts, &view, SCALE_PERCENT, rect.left + 2, y),
                Some(i),
                "and tab {i} is still tab {i}"
            );
        }
        let right = layout.content_left() as i32 + layout.content_width() as i32;
        for x in plus.left + plus.width..right {
            assert!(!on_plus(x), "({x}, {y}) is not the +");
        }
        drop(measure);
    }

    #[test]
    fn the_picture_draws_the_plus_where_the_geometry_puts_it() {
        let left = View {
            plus: rgy_launcher::PlusSide::Left,
            ..view_with_tabs(3)
        };
        let right = view_with_tabs(3);
        let (left_canvas, left_width, left_height) = draw(&left);
        let (right_canvas, right_width, right_height) = draw(&right);
        let background = in_pixels(Colours::WARM.backdrop);
        let inked = |canvas: &Canvas, x: i32, y: i32| canvas.pixel(x, y) != background;

        let layout = model_of(&left).scaled(SCALE_PERCENT);
        let plus = new_tab_rect(&layout).expect("the strip is drawn, so the + is");
        let (measure, fonts) = strip_context();
        let rects = tab_rects(measure.dc, &fonts, &left, &layout, SCALE_PERCENT);
        drop(measure);
        let first = rects[0];

        let mut in_box = 0;
        for y in plus.top..plus.top + plus.height {
            for x in plus.left..plus.left + plus.width {
                if inked(&left_canvas, x, y) {
                    in_box += 1;
                }
            }
        }
        assert!(in_box > 0, "the + is drawn inside its own box");

        let mut in_gap = 0;
        for y in plus.top..plus.top + plus.height {
            for x in plus.left + plus.width..first.left {
                if inked(&left_canvas, x, y) {
                    in_gap += 1;
                }
            }
        }
        assert_eq!(
            in_gap, 0,
            "the room between the + and the first tab is the strip's own"
        );

        let mut moved = 0;
        for y in 0..left_height.min(right_height) {
            for x in 0..left_width.min(right_width) {
                if left_canvas.pixel(x, y) != right_canvas.pixel(x, y) {
                    moved += 1;
                }
            }
        }
        assert!(moved > 0, "the side of the + reaches the picture");
    }

    #[test]
    fn the_plus_box_is_the_plus_s_width_at_the_screen_s_scale() {
        let view = view_with_tabs(2);
        for scale in [100u32, 150, 200] {
            let layout = model_of(&view).scaled(scale);
            let rect = new_tab_rect(&layout).expect("the strip is drawn, so the + is");
            assert_eq!(
                rect.width,
                device_pixels(rgy_launcher::layout::NEW_TAB_WIDTH, scale) as i32,
                "at {scale}% the box is the + at {scale}%"
            );
        }
    }

    #[test]
    fn the_resize_band_is_at_the_edges_and_never_reaches_the_strip() {
        use rgy_launcher::layout::ResizeEdge;
        let view = view_with_tabs(3);
        let layout = model_of(&view).scaled(SCALE_PERCENT);
        let width = layout.width as i32;
        let band = layout.resize_edge as i32;
        assert_eq!(
            resize_edge_at(&view, SCALE_PERCENT, 0),
            Some(ResizeEdge::Left),
            "the first pixel of the window"
        );
        assert_eq!(
            resize_edge_at(&view, SCALE_PERCENT, band - 1),
            Some(ResizeEdge::Left),
            "the last pixel of the band"
        );
        assert_eq!(
            resize_edge_at(&view, SCALE_PERCENT, band),
            None,
            "the first pixel inside"
        );
        assert_eq!(
            resize_edge_at(&view, SCALE_PERCENT, width - band),
            Some(ResizeEdge::Right)
        );
        assert_eq!(
            resize_edge_at(&view, SCALE_PERCENT, width - 1),
            Some(ResizeEdge::Right),
            "the last pixel of the window"
        );
        assert_eq!(resize_edge_at(&view, SCALE_PERCENT, width / 2), None);

        let (measure, fonts) = strip_context();
        let rects = tab_rects(measure.dc, &fonts, &view, &layout, SCALE_PERCENT);
        drop(measure);
        assert!(
            rects[0].left >= band,
            "the first tab is not on the band: {} against {band}",
            rects[0].left
        );
        let plus = new_tab_rect(&layout).expect("the strip is drawn, so the + is");
        assert!(
            plus.left >= band && plus.left + plus.width <= width - band,
            "and neither is the +"
        );
    }

    #[test]
    fn the_dialog_is_the_panel_s_rows_and_marks_its_own() {
        let rows: Vec<(String, String)> = vec![
            ("name".to_string(), "pdfs".to_string()),
            ("filters".to_string(), "ext:pdf".to_string()),
            ("ext:".to_string(), String::new()),
        ];
        let dialog = View {
            mode: Mode::NewTab,
            new_tab: rows.clone(),
            new_tab_selected: 1,
            ..View::default()
        };
        assert_eq!(
            panel_of(&dialog),
            Some(&rows[..]),
            "the dialog's rows are the panel's"
        );
        assert_eq!(selected_of(&dialog), 1, "the mark is the dialog's own");
        assert_eq!(
            model_of(&dialog).panel,
            rows.len() as u32,
            "the geometry makes the room for it"
        );

        let settings = View {
            mode: Mode::Settings,
            settings: rows,
            settings_selected: 1,
            ..View::default()
        };
        let (picture, width, height) = draw(&dialog);
        let (settings, settings_width, settings_height) = draw(&settings);
        assert_eq!(
            (width, height),
            (settings_width, settings_height),
            "the same room"
        );
        let panel_top = model_of(&dialog).list_top() as i32;
        assert!(
            (panel_top..height)
                .all(|y| (0..width).all(|x| picture.pixel(x, y) == settings.pixel(x, y))),
            "the dialog panel uses the settings panel's picture"
        );
        assert!(
            !same_from(0, &picture, &settings, width, height),
            "the main search bar hides its caret while NewTab is open"
        );
        let band = in_pixels(Colours::WARM.selected);
        let unmarked = View {
            new_tab_selected: usize::MAX,
            ..dialog.clone()
        };
        let (unmarked, unmarked_width, unmarked_height) = draw(&unmarked);
        assert!(
            count(&picture, width, height, band) > 0,
            "the marked row carries the band"
        );
        assert_eq!(
            count(&unmarked, unmarked_width, unmarked_height, band),
            0,
            "and nothing else in the window does"
        );
    }

    fn count_in(canvas: &Canvas, rect: Rect, colour: (u8, u8, u8)) -> usize {
        let mut found = 0;
        for y in rect.top..rect.top + rect.height {
            for x in rect.left..rect.left + rect.width {
                if canvas.pixel(x, y) == colour {
                    found += 1;
                }
            }
        }
        found
    }

    fn starred_view() -> View {
        View {
            rows: alloc::vec![
                Row::new("C:/a/one.txt".to_string(), 0).with_starred(true),
                Row::new("C:/a/two.txt".to_string(), 0),
            ],
            ..View::default()
        }
    }

    fn mark_of(view: &View, index: u32) -> Rect {
        let layout = model_of(view).scaled(SCALE_PERCENT);
        star_rect_of(
            layout.content_left() as i32,
            layout.row_top(index) as i32,
            layout.row_height as i32,
            results_width(&layout),
            SCALE_PERCENT,
        )
        .expect("the row has room for a mark")
    }

    #[test]
    fn the_star_mark_is_the_accent_on_a_starred_row_and_the_dim_on_the_rest() {
        let view = starred_view();
        let (canvas, _, _) = draw(&view);
        let accent = in_pixels(Colours::WARM.accent);
        let dim = in_pixels(Colours::WARM.dim);
        assert_ne!(accent, dim, "the two marks are two colours");

        let starred = mark_of(&view, 0);
        assert!(
            count_in(&canvas, starred, accent) > 0,
            "the starred row carries the filled star in the accent"
        );
        assert_eq!(
            count_in(&canvas, starred, dim),
            0,
            "and nothing of the dim is in its box"
        );

        let plain = mark_of(&view, 1);
        assert!(
            count_in(&canvas, plain, dim) > 0,
            "the row that is not starred carries the outline in the dim"
        );
        assert_eq!(
            count_in(&canvas, plain, accent),
            0,
            "and nothing of the accent is in its box"
        );
    }

    #[test]
    fn the_mark_answers_only_inside_its_own_rectangle() {
        let view = starred_view();
        let layout = model_of(&view).scaled(SCALE_PERCENT);
        let left = layout.content_left() as i32;
        let row_h = layout.row_height as i32;

        for index in 0..2u32 {
            let rect = mark_of(&view, index);
            for y in rect.top..rect.top + rect.height {
                for x in rect.left..rect.left + rect.width {
                    assert_eq!(
                        star_at(&view, SCALE_PERCENT, x, y),
                        Some(index as usize),
                        "({x}, {y}) is inside the mark of row {index}"
                    );
                }
            }
            let middle_y = rect.top + rect.height / 2;
            assert_eq!(
                star_at(&view, SCALE_PERCENT, rect.left - 1, middle_y),
                None,
                "one pixel left of the mark of row {index}"
            );
            assert_eq!(
                star_at(&view, SCALE_PERCENT, rect.left + rect.width, middle_y),
                None,
                "one pixel right of it, past the results' own edge"
            );
            assert_eq!(
                star_at(&view, SCALE_PERCENT, rect.left, rect.top - 1),
                None,
                "one pixel above it, in the row's own band"
            );
            assert_eq!(
                star_at(&view, SCALE_PERCENT, rect.left, rect.top + rect.height),
                None,
                "and one pixel below it"
            );
            let top = layout.row_top(index) as i32;
            assert_eq!(
                star_at(&view, SCALE_PERCENT, left + 2, top + row_h / 2),
                None,
                "the icon of row {index}"
            );
            assert_eq!(
                star_at(
                    &view,
                    SCALE_PERCENT,
                    left + px(SCALE_PERCENT, GUTTER) + 2,
                    top + 8
                ),
                None,
                "the name of row {index}"
            );
            assert_eq!(
                star_at(
                    &view,
                    SCALE_PERCENT,
                    left + px(SCALE_PERCENT, GUTTER) + 2,
                    top + row_h - px(SCALE_PERCENT, 17)
                ),
                None,
                "the folder line of row {index}"
            );
        }
        let first = mark_of(&view, 0);
        let gap = layout.row_top(1) as i32;
        assert!(
            gap >= first.top + first.height,
            "the first row's mark ends above the second row"
        );
        assert_eq!(
            star_at(&view, SCALE_PERCENT, first.left, gap),
            None,
            "the gap between two rows is nobody's"
        );

        let with_tabs = View {
            tabs: alloc::vec!["all".to_string(), "pdf".to_string()],
            ..starred_view()
        };
        let strip_layout = model_of(&with_tabs).scaled(SCALE_PERCENT);
        assert_eq!(
            star_at(
                &with_tabs,
                SCALE_PERCENT,
                first.left,
                strip_layout.tabs_top() as i32 + 2
            ),
            None,
            "the strip is not a mark"
        );

        let with_menu = View {
            mode: Mode::Menu,
            menu: alloc::vec![
                Action::Open,
                Action::OpenFolder,
                Action::CopyPath,
                Action::Preview
            ],
            rows: (0..6)
                .map(|i| Row::new(alloc::format!("C:/a/file-{i}.txt"), 0).with_starred(i == 0))
                .collect(),
            ..View::default()
        };
        let menu_layout = model_of(&with_menu).scaled(SCALE_PERCENT);
        assert!(menu_layout.side_bar != 0, "the column has room");
        let mark = mark_of(&with_menu, 0);
        assert!(
            mark.left + mark.width <= menu_layout.side_bar_left() as i32,
            "the mark is clear of the column"
        );
        assert_eq!(
            star_at(
                &with_menu,
                SCALE_PERCENT,
                menu_layout.side_bar_left() as i32 + 2,
                mark.top + 2
            ),
            None,
            "the column is not a mark"
        );
    }

    #[test]
    fn a_row_with_no_mark_drawn_has_no_mark_to_hit() {
        let empty = View::default();
        let layout = model_of(&empty).scaled(SCALE_PERCENT);
        let width = device_pixels(layout.width, SCALE_PERCENT) as i32;
        let height = device_pixels(layout.height(), SCALE_PERCENT) as i32;
        for y in 0..height {
            for x in 0..width {
                assert_eq!(
                    star_at(&empty, SCALE_PERCENT, x, y),
                    None,
                    "({x}, {y}) of a list with no rows"
                );
            }
        }
        let panel = View {
            mode: Mode::Settings,
            settings: alloc::vec![("theme".to_string(), "warm".to_string())],
            ..starred_view()
        };
        let mark = mark_of(&panel, 0);
        assert_eq!(
            star_at(&panel, SCALE_PERCENT, mark.left + 2, mark.top + 2),
            None,
            "the panel covers the rows"
        );
        let narrow = View {
            width: 40,
            ..starred_view()
        };
        let narrow_layout = model_of(&narrow).scaled(SCALE_PERCENT);
        let row_h = narrow_layout.row_height as i32;
        assert!(
            star_rect_of(
                narrow_layout.content_left() as i32,
                narrow_layout.row_top(0) as i32,
                row_h,
                results_width(&narrow_layout),
                SCALE_PERCENT,
            )
            .is_none(),
            "a 40-unit window has no room for a mark"
        );
        assert_eq!(
            star_at(
                &narrow,
                SCALE_PERCENT,
                20,
                narrow_layout.row_top(0) as i32 + 4
            ),
            None,
            "and nothing to press"
        );
    }

    #[test]
    fn windows_view_supports_split_calc_mode_badge_and_swatches() {
        let view = View {
            rows: alloc::vec![Row::new("C:/a/one.rs".to_string(), 10).with_marked(true)],
            preview_split: true,
            preview_query: Some("fn".to_string()),
            mode_badge: Some("GREP".to_string()),
            meta_line: Some("1.2 KiB · rs".to_string()),
            calc_banner: Some(("42".to_string(), "Enter copies".to_string())),
            panel_swatches: alloc::vec![Some(Theme::DRACULA.accent)],
            marked_count: 1,
            preview: Some(Preview {
                title: "one.rs".to_string(),
                lines: alloc::vec!["fn main() { 42 }".to_string()],
                start_line: 1,
                ..Preview::default()
            }),
            ..View::default()
        };
        let model = model_of(&view);
        assert_eq!(
            model.preview, 0,
            "split preview uses side pane instead of overlay height"
        );
        assert!(
            model.rows >= 8,
            "split preview reserves minimum row height: {}",
            model.rows
        );
        let mark = star_rect(&view, 0, SCALE_PERCENT).expect("split mode exposes row star");
        let list_w = (results_width(&model.scaled(SCALE_PERCENT)) * 52) / 100;
        assert!(
            mark.left + mark.width <= model.scaled(SCALE_PERCENT).content_left() as i32 + list_w,
            "split star must stay within list_w"
        );
        assert_eq!(
            star_at(&view, SCALE_PERCENT, mark.left + 2, mark.top + 2),
            Some(0)
        );
        let mut big_settings = vec![(String::from("k"), String::from("v")); 30];
        let mut panel_view = View {
            mode: Mode::Settings,
            ..View::default()
        };
        panel_view.settings.append(&mut big_settings);
        assert_eq!(model_of(&panel_view).panel, 20);

        let one_line = View {
            query: String::from("alpha"),
            ..View::default()
        };
        let two_lines = View {
            query: String::from("alpha\nbeta"),
            ..View::default()
        };
        let nine_lines = View {
            query: String::from("1\n2\n3\n4\n5\n6\n7\n8\n9"),
            ..View::default()
        };
        let m1 = model_of(&one_line);
        let m2 = model_of(&two_lines);
        let m9 = model_of(&nine_lines);
        assert_eq!(
            m2.input_height - m1.input_height,
            rgy_launcher::layout::INPUT_LINE_HEIGHT
        );
        assert_eq!(
            m2.height() - m1.height(),
            rgy_launcher::layout::INPUT_LINE_HEIGHT
        );
        assert_eq!(
            m9.input_height,
            rgy_launcher::layout::Layout::input_height_for_lines(
                rgy_launcher::layout::MAX_INPUT_LINES
            )
        );
    }

    #[test]
    fn hover_new_tab_rect_respects_tabs_mode_modifiers_and_hover() {
        let mut view = View {
            tabs: vec![String::from("All")],
            mode: Mode::Typing,
            ..View::default()
        };
        let layout = model_of(&view).scaled(SCALE_PERCENT);
        let active = OverlayState {
            hover_point: Some((120, 20)),
            resize_edge: None,
            resize_dragging: false,
            ctrl_alt_held: true,
        };
        let rect = hover_new_tab_rect(&view, &layout, SCALE_PERCENT, active)
            .expect("pill shown for 1 tab + Typing + Ctrl+Alt + hover");
        assert!(rect.left >= layout.resize_edge as i32);
        assert!(rect.left + rect.width <= (layout.width - layout.resize_edge) as i32);

        // Hidden without Ctrl+Alt, without hover, in Settings, or with 2+ tabs.
        assert!(
            hover_new_tab_rect(
                &view,
                &layout,
                SCALE_PERCENT,
                OverlayState {
                    ctrl_alt_held: false,
                    ..active
                }
            )
            .is_none()
        );
        assert!(
            hover_new_tab_rect(
                &view,
                &layout,
                SCALE_PERCENT,
                OverlayState {
                    hover_point: None,
                    ..active
                }
            )
            .is_none()
        );
        view.mode = Mode::Settings;
        assert!(hover_new_tab_rect(&view, &layout, SCALE_PERCENT, active).is_none());
        view.mode = Mode::Typing;
        view.tabs.push(String::from("Code"));
        assert!(hover_new_tab_rect(&view, &layout, SCALE_PERCENT, active).is_none());
    }

    /// A colour no palette of the theme has, so that finding it is finding the frame.
    const FRAME_COLOUR: u32 = 0xFF01_FE03;

    /// The frame's colour as the DIB keeps it: `(B, G, R)`.
    fn frame_in_dib() -> (u8, u8, u8) {
        (0x03, 0xFE, 0x01)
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
            width: 680,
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
                diagnostics: vec![],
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

    /// Paints the view the way the window does and hands back the surface with the canvas the picture says it painted.
    fn paint_plotted(view: &View) -> (Canvas, Option<Rect>) {
        let model = model_of(view);
        let width = device_pixels(model.width, SCALE_PERCENT) as i32;
        let height = device_pixels(model.height(), SCALE_PERCENT) as i32;
        let canvas = Canvas::new(width, height).expect("the platform gave a surface");
        let fonts = Fonts::new(SCALE_PERCENT);
        let mut icons = Icons::new();
        let (_, _, field) = unsafe {
            paint(
                canvas.dc,
                view,
                false,
                &mut icons,
                &fonts,
                &Colours::WARM,
                SCALE_PERCENT,
                Lang::English,
            )
        };
        (canvas, field.calc_plot_canvas_rect)
    }

    /// How many pixels of the canvas are the frame's colour, against the canvas's area.
    fn frame_share(canvas: &Canvas, rect: Rect) -> (usize, usize) {
        let mut found = 0;
        for y in rect.top..rect.top + rect.height {
            for x in rect.left..rect.left + rect.width {
                if canvas.pixel(x, y) == frame_in_dib() {
                    found += 1;
                }
            }
        }
        (found, (rect.width * rect.height) as usize)
    }

    fn is_the_frame(share: (usize, usize)) -> bool {
        share.0 * 10 >= share.1 * 9
    }

    fn is_not_the_frame(share: (usize, usize)) -> bool {
        share.0 * 10 <= share.1
    }

    #[test]
    fn a_gpu_frame_is_placed_only_in_the_size_of_the_canvas_the_picture_painted() {
        let sheet = rgy_launcher::evaluate_calc_sheet("plot(sin(x))").expect("sheet");
        assert!(sheet.plot.is_some(), "the sheet carries a plot");

        // Nothing was asked of the GPU yet: the software's picture, and the rectangle it was painted in -- which the picture reports, because only it knows it.
        let (canvas, rect) = paint_plotted(&plotted_view(&sheet, None, None));
        let rect = rect.expect("the picture says where its canvas is");
        assert!(rect.width >= 24 && rect.height >= 20, "{rect:?}");
        assert!(is_not_the_frame(frame_share(&canvas, rect)));
        drop(canvas);

        // A curve has its legend either way, so the badge moves nothing.
        let (canvas, with_badge) = paint_plotted(&plotted_view(&sheet, None, Some("CPU")));
        assert_eq!(with_badge, Some(rect));
        drop(canvas);

        // A frame the size of the canvas is the picture.
        let frame =
            rgy_launcher::PlotCanvas::new(rect.width as u32, rect.height as u32, FRAME_COLOUR);
        let (canvas, _) = paint_plotted(&plotted_view(&sheet, Some(frame), Some("GPU")));
        assert!(
            is_the_frame(frame_share(&canvas, rect)),
            "a frame the size of the canvas is placed"
        );
        drop(canvas);

        // One pixel off, in either direction on either axis: not placed, and the software's picture is there instead.
        for (width, height) in [
            (rect.width as u32 + 1, rect.height as u32),
            (rect.width as u32 - 1, rect.height as u32),
            (rect.width as u32, rect.height as u32 + 1),
            (rect.width as u32, rect.height as u32 - 1),
        ] {
            let frame = rgy_launcher::PlotCanvas::new(width, height, FRAME_COLOUR);
            let (canvas, _) = paint_plotted(&plotted_view(&sheet, Some(frame), Some("GPU")));
            assert!(
                is_not_the_frame(frame_share(&canvas, rect)),
                "a {width}x{height} frame is not the {rect:?} canvas and is not placed"
            );
        }

        // No plot, no canvas -- and the picture says that too.
        let mut unplotted = plotted_view(&sheet, None, None);
        unplotted.calc_pane.as_mut().expect("the pane").plot = None;
        let (_, rect) = paint_plotted(&unplotted);
        assert!(rect.is_none());
    }

    #[test]
    fn cas_header_copy_and_expand_icons_sit_left_of_load_when_plotted() {
        let sheet = rgy_launcher::evaluate_calc_sheet("plot(sin(x))").expect("sheet");
        let view = plotted_view(&sheet, None, None);
        let model = model_of(&view);
        let width = device_pixels(model.width, SCALE_PERCENT) as i32;
        let height = device_pixels(model.height(), SCALE_PERCENT) as i32;
        let canvas = Canvas::new(width, height).expect("surface");
        let fonts = Fonts::new(SCALE_PERCENT);
        let mut icons = Icons::new();
        let (_, _, field) = unsafe {
            paint(
                canvas.dc,
                &view,
                false,
                &mut icons,
                &fonts,
                &Colours::WARM,
                SCALE_PERCENT,
                Lang::English,
            )
        };
        let copy = field.calc_plot_copy_rect.expect("copy icon rect painted");
        let expand = field
            .calc_plot_expand_rect
            .expect("expand icon rect painted");
        let load = field.calc_load_rect.expect("load icon rect painted");
        assert!(
            copy.left < expand.left && expand.left < load.left,
            "copy sits left of expand, left of load: {copy:?} {expand:?} {load:?}"
        );
    }

    #[test]
    fn the_badge_s_legend_line_moves_the_canvas_and_the_picture_says_so() {
        let sheet = rgy_launcher::evaluate_calc_sheet("plot3d(sin(x)*cos(y))").expect("sheet");
        assert_eq!(
            sheet.plot.as_ref().expect("the sheet carries a plot").kind,
            rgy_launcher::CalcPlotKind::Surface3D
        );

        // A surface has no legend until a backend is named, and the legend's line is room the canvas gives up: the canvas the picture paints with the badge is
        let (_, bare) = paint_plotted(&plotted_view(&sheet, None, None));
        let bare = bare.expect("the picture says where its canvas is");
        let (_, with_badge) = paint_plotted(&plotted_view(&sheet, None, Some("GPU")));
        let with_badge = with_badge.expect("the picture says where its canvas is");
        assert_eq!(with_badge.width, bare.width);
        assert!(
            with_badge.height < bare.height,
            "the legend line is room the canvas gives up: {with_badge:?} against {bare:?}"
        );

        // So the frame asked for in the size the picture had before is refused ...
        let stale =
            rgy_launcher::PlotCanvas::new(bare.width as u32, bare.height as u32, FRAME_COLOUR);
        let (canvas, _) = paint_plotted(&plotted_view(&sheet, Some(stale), Some("GPU")));
        assert!(
            is_not_the_frame(frame_share(&canvas, with_badge)),
            "a frame of the canvas that was is not placed"
        );

        // ... and the one asked for in the size the picture then reported is the picture.
        let frame = rgy_launcher::PlotCanvas::new(
            with_badge.width as u32,
            with_badge.height as u32,
            FRAME_COLOUR,
        );
        let (canvas, _) = paint_plotted(&plotted_view(&sheet, Some(frame), Some("GPU")));
        assert!(is_the_frame(frame_share(&canvas, with_badge)));
    }
}
