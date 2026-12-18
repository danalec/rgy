// SPDX-License-Identifier: Apache-2.0

//! The painting: GDI, by hand.
//!
//! The launcher draws a field, a list, and nothing else. The list is a name
//! in a bright colour with the matched characters picked out in a warmer
//! one, and the folder under it in a dimmer colour and a smaller size —
//! the name is what the user is looking for and the folder is the context
//! that says whether they found it.
//!
//! The text is drawn in runs: a run of matched characters, a run of
//! unmatched ones, and so on. GDI draws one colour at a time, so a name
//! with a match in the middle of it is drawn in pieces, each measured
//! before it is placed.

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

/// The colours one paint is painted in.
///
/// GDI's colours are `0x00BBGGRR`, so the bytes are in the order the
/// platform wants and not the order a person reads. They were constants
/// of the paint once, and a constant is a colour a theme cannot reach:
/// the colours are the paint's parameters now, handed down by the window
/// that holds the theme, and [`Colours::of`] is where a theme becomes
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colours {
    /// The query, and a name: what the user is looking for.
    pub text: u32,
    /// The context: the folder, the placeholder, the line under the
    /// field.
    pub dim: u32,
    /// The matched characters: what the query earned.
    pub match_: u32,
    /// The selected row's background.
    pub selected: u32,
    /// The machine's own mark: the bar on the left of the selected row,
    /// and the column's hairline while the menu has the keyboard.
    pub accent: u32,
    /// The time the answers take: the number and the chart.
    pub latency: u32,
    /// The window's own background, when there is no backdrop.
    pub backdrop: u32,
    /// The border: a hairline, a little lighter than the background.
    pub border: u32,
    /// The background's blue, on its own.
    ///
    /// The window that paints its own alpha has to know which pixels are
    /// the panel's own colour and which are the drawing on it, and it
    /// reads the bitmap — where the colours are separate channels and
    /// not one word of the platform's own order.
    pub background_blue: u8,
    /// The background's green, on its own, for the alpha composition.
    pub background_green: u8,
    /// The background's red, on its own, for the alpha composition.
    pub background_red: u8,
}

impl Colours {
    /// The window's own palette, the one it was drawn in before themes
    /// existed: warm near-whites on a warm near-black, the blue of the
    /// matches and the green of the meter — the terminal's own green, so
    /// the two faces say the same thing in the same colour.
    ///
    /// The tests that pin today's rendering draw with these, and the
    /// theme's first duty is to reproduce them: a theme that changed the
    /// colours nobody asked about is a theme that redraws the launcher
    /// under its users. `dim` and `selected` were lifted to the contrast
    /// gate on 2026-12-15 — the dim words are read on the band too, and
    /// the band is a surface the eye must find.
    pub const WARM: Colours = Colours {
        text: 0x00F5_F2F0,
        dim: 0x00A7_9F9B,
        match_: 0x00FF_B478,
        selected: 0x003B_3533,
        accent: 0x00FF_965A,
        latency: 0x008B_D977,
        backdrop: 0x0018_1514,
        border: 0x0042_3C3A,
        background_blue: 0x18,
        background_green: 0x15,
        background_red: 0x14,
    };

    /// The colours of a theme, in the order the platform takes them.
    ///
    /// Each role becomes the one word GDI wants (`0x00BBGGRR`, by
    /// `Rgb::bgr`), and the background's channels go on their own as
    /// well: the composition that works out the panel's alpha compares
    /// the channels one by one, and a word of the platform's order is a
    /// word it would have to take apart again.
    pub fn of(theme: &Theme) -> Colours {
        Colours {
            text: theme.text.bgr(),
            dim: theme.dim.bgr(),
            match_: theme.matched.bgr(),
            selected: theme.selected.bgr(),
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
/// The text is cut at the rectangle it is given: `ExtTextOutW`'s own word.
const ETO_CLIPPED: u32 = 0x0004;

/// The icon's size, in pixels: the shell's small icon.
const ICON_SIZE: i32 = 16;

/// The space the icon takes at the left of a row, the gap included.
///
/// The gutter belongs to the window and not to the model's geometry: the
/// icon is the window's own decoration, and the model's layout is the
/// same with an icon as without one.
const GUTTER: i32 = ICON_SIZE + 8;

/// One model unit, in the device pixels of this screen.
///
/// The drawing is in the model's units and the window is in device
/// pixels, and the two are the same number only on a 96-DPI screen.
fn px(scale: u32, units: i32) -> i32 {
    let scaled = device_pixels(units.unsigned_abs(), scale) as i32;
    if units < 0 { -scaled } else { scaled }
}

/// How many icons the cache keeps.
///
/// The shell is asked about a name, and the names a search walks through
/// are many: a hundred and twenty is more than a window shows at once,
/// so the icon the user is looking at is never one that went away.
const ICON_CACHE_LIMIT: usize = 128;

/// The face Win11 has: the variable one.
const VARIABLE_FACE: &str = "Segoe UI Variable Text";
/// The face every Windows has.
const FALLBACK_FACE: &str = "Segoe UI";

/// The fonts the launcher draws with.
///
/// The fonts belong to the window and not to the paint: GDI refuses to
/// delete a font that is selected into a context, so a font made per
/// paint and deleted at the end of it is a font that is never deleted —
/// three handles per paint, on a launcher that paints on every
/// keystroke.
///
/// The face is the platform's answer and not a constant: the variable
/// face is Win11's own, "Segoe UI" is the one every Windows has, and a
/// machine without the variable face draws with the other one. The
/// folder is a size smaller, and in the dimmer colour.
pub struct Fonts {
    field: HFONT,
    row: HFONT,
    folder: HFONT,
    mark: core::cell::RefCell<Option<(u32, rgy_launcher::mark::Mark)>>,
}

impl Fonts {
    /// The window's fonts, made once.
    ///
    /// The scale is in per cent (see [`SCALE_PERCENT`]): the heights are
    /// the model's, at the screen's own scale. An aware process does not
    /// scale fonts for you — `CreateFontW(17)` is seventeen device pixels
    /// whatever the monitor's DPI — so a font that was not scaled would
    /// be half the size on a screen twice as big.
    pub fn new(scale: u32) -> Fonts {
        let face = face();
        Fonts {
            field: font(font_height(17, scale), FW_SEMIBOLD, face),
            row: font(font_height(15, scale), FW_NORMAL, face),
            folder: font(font_height(13, scale), FW_NORMAL, face),
            mark: core::cell::RefCell::new(None),
        }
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
    /// The fonts of a screen that is not scaled.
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
        }
    }
}

/// The height of a font, in device pixels.
///
/// The font is a size in device pixels, and the size the window was
/// drawn with is the size of a 96-DPI screen: an aware process does not
/// scale fonts for you, so the height has to be scaled here.
fn font_height(units: i32, scale: u32) -> i32 {
    device_pixels(units.unsigned_abs(), scale) as i32
}

/// One font, at a size and a weight.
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

/// The face to ask for, given what the platform gave.
///
/// The variable face is Win11's own and the fallback is the one every
/// Windows has. A face the machine does not have comes back as another
/// one, and this is where the window picks the face it wants instead of
/// the one it got.
fn face_for(gave_the_variable_face: bool) -> &'static str {
    if gave_the_variable_face {
        VARIABLE_FACE
    } else {
        FALLBACK_FACE
    }
}

/// The face the window draws with.
///
/// The platform is asked once, when the window is made: the font is made
/// for the variable face, and `GetTextFaceW` answers with the face GDI
/// really gave. A machine without the variable face gives another one,
/// and the window takes the fallback — a window that asked for a face it
/// does not have would draw in a face nobody chose.
///
/// A platform that cannot be asked keeps the face the window wants: a
/// window that gave up its own face because it could not ask a question
/// would draw in a face nobody chose either.
fn face() -> &'static str {
    match platform_face(VARIABLE_FACE) {
        Some(given) => face_for(given.eq_ignore_ascii_case(VARIABLE_FACE)),
        None => VARIABLE_FACE,
    }
}

/// The face GDI gives for a face asked for.
///
/// The question is asked with a font made for the face and a context that
/// has it selected, and a face the machine does not have comes back as
/// another one. The font is made and given back — the window's own fonts
/// are made after this one, with the face this one reported.
fn platform_face(asked: &str) -> Option<String> {
    let probe = font(15, FW_NORMAL, asked);
    let given = face_of(probe);
    unsafe {
        DeleteObject(probe);
    }
    given
}

/// The face of a font, as the context that has it selected says it.
///
/// `GetTextFaceW` answers with the face that is really there: a font
/// asked for by a name the machine does not have is given another one,
/// and this is the only way to know which. The context is the screen's
/// own — the window has none of its own until it paints — and the font
/// that was there goes back in before the context is given back.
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

/// The icons, one per name, resolved once.
///
/// The shell answers with a copy of the icon and the copy is the
/// caller's to destroy, so they are kept here and given back when the
/// window goes away.
///
/// The cache is keyed by the name the shell was asked about, because
/// that is what the question was about — and it is bounded, because the
/// names a search walks through are many.
pub struct Icons {
    /// The icons, by the name they were asked for.
    ///
    /// A name the shell has no icon for is kept as a "none": the answer
    /// is the answer, and asking again would be asking the same
    /// question twice.
    icons: BTreeMap<String, Option<HICON>>,
    /// The names in the order they were asked for, so the oldest can go.
    order: VecDeque<String>,
    /// The icon of each kind, for the files the shell has none for.
    ///
    /// The kinds are few and the files are many: the icon of a kind is
    /// asked once and given to every file of that kind.
    kinds: BTreeMap<&'static str, Option<HICON>>,
}

impl Icons {
    /// An empty cache: no icon has been asked for yet.
    pub fn new() -> Icons {
        Icons {
            icons: BTreeMap::new(),
            order: VecDeque::new(),
            kinds: BTreeMap::new(),
        }
    }

    /// The icon of a row, asked of the shell the first time and kept
    /// after that.
    ///
    /// The shell is asked about the **file**: its own name, with its own
    /// extension, is what the shell looks up in the machine's own list of
    /// handlers — and a PDF with the reader's icon is the difference
    /// between a launcher that knows the machine and one that does not.
    pub fn get(&mut self, row: &Row) -> Option<HICON> {
        let kind = row.icon().kind;
        let source = icon_source_for(row);
        let key = source.key();
        if let Some(icon) = self.icons.get(key.as_str()).copied() {
            // The name was asked before: the shell answered with the
            // file's own icon, or with none at all.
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

    /// Keep the answer, and make room for it.
    ///
    /// The cache holds the names the window drew, and a search walks
    /// through many of them: the limit is more than a window shows at
    /// once, so the icon the user is looking at is never one that went
    /// away. The icon that goes is given back — the shell's copy is the
    /// caller's to destroy.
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

    /// The icon of a kind, for a file the shell has none for.
    ///
    /// The kinds are few and the files are many, so the icon of a kind
    /// is asked once and given to every file of that kind. A folder has
    /// no fallback: a folder with a file's icon is the wrong picture of
    /// the thing.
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

/// What the shell is asked about: a name, and the attributes it is said
/// to have.
struct IconSource {
    /// The name the shell is asked about.
    name: String,
    /// The attributes the shell is told about.
    attributes: u32,
}

impl IconSource {
    /// The key the icon is kept under: lowercased extension (sharing one
    /// handler icon across `.rs`/`.pdf`/etc.), full lowercased name for
    /// per-file icon extensions (`.exe`/`.lnk`/`.ico`/etc.), exact filename
    /// for extensionless files, and [`FOLDER_NAME`] for directories.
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

/// The name a folder is asked about.
///
/// A folder is asked about by a plain name and said to be a folder: the
/// shell only answers with the folder's icon when the file is said to be
/// a folder, and a drive's root is answered with the drive's icon
/// whatever the attributes say — so the folder's spelling is a plain
/// name and not `C:\`.
const FOLDER_NAME: &str = "folder";

/// The name the shell is asked about, for a row.
///
/// A file is asked about by its **own name**: the shell looks the
/// extension up in the machine's own list of handlers, and the name with
/// the right extension is what gets the icon the user expects — a PDF
/// with the reader's icon and not with Word's.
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

/// The spelling the shell is asked about when it has no icon for the
/// file's own name.
///
/// It is the kind's own name: the shell knows the type of a file even
/// when it does not know the file.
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

/// The shell writes the whole of `SHFILEINFOW`, so its layout is fixed
/// at COMPILE TIME.
///
/// A struct the platform writes is the platform's struct, whole: a
/// truncated one is a buffer the platform writes past, and the size
/// handed to `SHGetFileInfoW` has to be the platform's own. A runtime
/// assertion protects one host, and only while the tests happen to run;
/// these fail the build on every host the crate is compiled for. The
/// notification-area structs are asserted beside their definitions in
/// `win.rs`; this one is asserted beside the call that fills it in.
const _: () = assert!(core::mem::size_of::<SHFILEINFOW>() == 696);
const _: () = assert!(core::mem::offset_of!(SHFILEINFOW, hIcon) == 0);
const _: () = assert!(core::mem::offset_of!(SHFILEINFOW, szDisplayName) == 16);
const _: () = assert!(core::mem::offset_of!(SHFILEINFOW, szTypeName) == 536);

/// The shell's icon for a name.
///
/// The path is a spelling and not a file: `SHGFI_USEFILEATTRIBUTES` makes
/// the shell answer from the spelling and the attributes alone, so
/// nothing here touches the disk.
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

/// Draw an icon, at the size of the screen.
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

/// The geometry of a picture, measured from the view it draws.
///
/// One place answers "how big is this picture", for the picture and for
/// the surface it is drawn on: the two disagreed once — the settings
/// panel was a list of its own, and a picture measured only from the rows
/// gave the panel no area, so the window grew and the panel was drawn
/// nowhere while the arrows adjusted it.
///
/// The host sizes the window with the model's own [`Layout`], and the
/// numbers here are the same ones: a preview is as tall as its lines, a
/// settings panel is as tall as its rows, and the column of actions is
/// inside the room the results leave.
fn split_active_for(view: &View, width: u32, column: bool) -> bool {
    view.preview_split
        && view.preview.is_some()
        && panel_of(view).is_none()
        && !view.rows.is_empty()
        && !column
        && width >= 560
}

pub(crate) fn model_of(view: &View) -> Layout {
    // The view carries the width the host sized the window with, and the
    // picture is measured from it: the old code started from the
    // geometry's default (600 units) and never applied it, so a window
    // the host made wider or narrower was drawn 600 units wide — the
    // query, the row bands and the actions column all positioned for a
    // width that was not on the screen, and the unpainted strip turned
    // into a solid bar once the compositor gave it full alpha.
    //
    // A view that has not been sized yet (the window's first, hidden
    // frame and a test's default) keeps the geometry's own width, so the
    // picture is never drawn zero units wide.
    let width = if view.width == 0 {
        Layout::default().width
    } else {
        view.width
    };
    let column_base = Layout::with_rows(view.rows.len() as u32).with_width(width);
    let column = view.mode == Mode::Menu && column_base.column_fits(view.menu.len() as u32);
    let split = split_active_for(view, width, column);
    let row_count =
        if view.calc_banner.is_some() && view.rows.is_empty() && panel_of(view).is_none() {
            1u32
        } else if split {
            (view.rows.len() as u32).max(8)
        } else {
            view.rows.len() as u32
        };
    let mut model = Layout::with_rows(row_count)
        .with_width(width)
        .with_input_lines(rgy_launcher::layout::input_lines_of(&view.query));
    // The preview panel is a layer over the results, and it is as tall as
    // it needs to be: the host sized the window with the same geometry,
    // and the two have to agree or the panel would be cut off.
    if let Some(preview) = &view.preview
        && !split
    {
        model.preview = preview.line_count();
    }
    // The settings panel is a list of its own, and it brings its own
    // room: a command line has no results, and a picture measured from
    // the rows would have no area to draw the panel in.
    if let Some(rows) = panel_of(view) {
        let cap = view.panel_visible.max(20) as u32;
        model.panel = (rows.len() as u32).min(cap);
    }
    // The actions are a column on the right of the window, and they take
    // the room only while the menu has the keyboard: the results give up
    // the room of the column and the window does not grow — a window that
    // grows when the actions open is a window that moves under the user's
    // hands. While the user types, the names have the whole width; the
    // legend that used to stand there from the first result on was a list
    // the arrows did not move.
    //
    // The room is the geometry's rule and not the picture's: the model
    // asked the same question when it sized the window (`App::layout`),
    // and the two have to answer it the same way or the column is drawn
    // over the names.
    if view.mode == Mode::Menu && model.column_fits(view.menu.len() as u32) {
        model = model.with_side_bar(SIDE_BAR_WIDTH);
    }
    // The strip of tabs is **above** the field, and everything under it
    // moves down by its height: the field, the line under it, the rows
    // and the panels, because they are all placed by the layout's own
    // numbers. One tab is not a choice, so a view with a single tab — or
    // with none — has no strip and is the window there has always been.
    //
    // The height is the geometry's own (`App::strip_height`), so the
    // picture and the window the host sized from `App::layout` agree: a
    // strip the picture drew taller than the geometry asked for would be
    // a strip drawn over the field.
    model.tabs = if view.tabs.len() >= 2 {
        TAB_STRIP_HEIGHT
    } else {
        0
    };
    // Which end of the strip the `+` sits at is the view's, so the picture
    // and the hit-test read one answer: a window that drew the `+` on the
    // left and answered a press on the right would open a dialog the user
    // never asked for.
    model.plus = view.plus;
    model
}

/// Draw the window.
///
/// The device context is a raw pointer: the caller has to have one, and
/// the function that owns the window is the only caller there is.
///
/// The scale is the screen's own, in per cent (see [`SCALE_PERCENT`]):
/// the picture is drawn in device pixels, and every number of the
/// drawing is a model unit at that scale.
///
/// The language is the one the window is speaking: the menu's labels
/// and the column's own sentence come from the vocabulary, and a window
/// that drew the labels in another language would be a window the user
/// reads in two languages at once.
///
/// Where the field's text is on the glass, for the mouse.
///
/// The text scrolls under the caret, so the place it starts is not the
/// field's left edge: it is that edge minus the scroll, and a click to
/// the left of it is the start of the text.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    /// The x where the query's first visible character starts.
    pub text_left: i32,
    /// The width the field's text has, in device pixels.
    pub room: i32,
    /// The top of the field's band.
    pub top: i32,
    /// Its bottom.
    pub bottom: i32,
    /// Unscrolled left edge of the text area (for non-caret lines in multiline mode).
    pub base_left: i32,
    /// Top y of the first visible line in device pixels.
    pub text_top: i32,
    /// Line height in device pixels.
    pub line_height: i32,
    /// Index of the first visible line when multiline is active.
    pub first_line: usize,
    /// Index of the caret's line when multiline is active.
    pub caret_line: usize,
    /// Whether the painted frame used multiline layout.
    pub multiline: bool,
    /// Clickable Settings category tab pill rects painted in `Mode::Settings`.
    pub(crate) settings_tabs: [Rect; 8],
    /// Category indices corresponding to each valid slot in `settings_tabs`.
    pub(crate) settings_tab_indices: [u8; 8],
    /// Number of valid entries in `settings_tabs`.
    pub(crate) settings_tab_count: u8,
    /// Clickable Settings filter pill rect painted in `Mode::Settings`.
    pub(crate) settings_filter_rect: Option<Rect>,
    /// Clickable adaptive-backdrop suggestion pill rect painted in header.
    pub(crate) backdrop_banner_rect: Option<Rect>,
}

/// The colours are the paint's parameters and not the paint's own: the
/// window holds the theme and hands its colours down, so a window whose
/// theme changed draws the same picture in another palette and nothing
/// else of the drawing moves.
///
/// The picture is a context, a view, a few numbers, a palette and a
/// language, and a struct would be a struct that only this function and
/// its caller ever see.
///
/// The answer is the picture's size in device pixels: the caller asks
/// whether it covers the surface it is presented on. It is a returned
/// value and not stored state — a field written every frame and read
/// nowhere only looks like somebody used it.
///
/// # Safety
///
/// `hdc` must be a device context the thread may draw on.
#[allow(clippy::too_many_arguments)]
/// Transient pointer & resize state painted over the model's `View`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverlayState {
    /// Current pointer coordinates in client device pixels, when inside the window.
    pub hover_point: Option<(i32, i32)>,
    /// Vertical resize edge currently hovered (with `Ctrl+Alt`) or actively dragged.
    pub resize_edge: Option<rgy_launcher::layout::ResizeEdge>,
    /// True while a `Ctrl+Alt` edge resize drag is actively running.
    pub resize_dragging: bool,
}

/// Paint the overlay into a GDI device context with no transient pointer overlay.
///
/// # Safety
///
/// `hdc` must be a valid Win32 device context handle belonging to the caller's
/// current paint or off-screen DIB surface.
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

/// Paint the overlay into a GDI device context with transient hover and
/// edge-resize HUD feedback.
///
/// # Safety
///
/// `hdc` must be a valid Win32 device context handle belonging to the caller's
/// current paint or off-screen DIB surface.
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
    // The picture is the window's own size: `model_of` measured it from
    // the view's width — the same number the host sized the window from —
    // so at this screen's scale the two are the same number of pixels and
    // the picture fills the window. A picture that did not fill it would
    // leave a strip the compositor turns into a solid bar.
    let width = device_pixels(model.width, scale) as i32;
    let height = device_pixels(model.height(), scale) as i32;
    // The geometry inside the picture: every number of it is a model
    // unit, and every one of them is at this screen's scale.
    let layout = model.scaled(scale);

    // The field's place on the glass, filled by the drawing below and
    // handed to the caller: the mouse cannot work out which character a
    // point is over without the font the painter had.
    let mut field = Field::default();

    unsafe {
        SetBkMode(hdc, TRANSPARENT);
        // The font the context had goes back when the paint is done: a
        // font that is still selected cannot be deleted, and the
        // window's fonts are deleted when the window dies.
        let stock = GetCurrentObject(hdc, OBJ_FONT);
        // The background: the system's backdrop is behind this window, and
        // painting over it would throw the blur away. Without a backdrop
        // there is nothing behind it, and the window paints its own
        // near-black.
        if !backdrop {
            fill(hdc, 0, 0, width, height, colours.backdrop);
        }

        // The border: a hairline around the whole window.
        frame(hdc, 0, 0, width, height, colours.border);

        let left = layout.content_left() as i32;
        let content = layout.content_width() as i32;
        // The edge of the results' own area: the window's own edge, and
        // the names' edge when the column took the right of the window.
        let edge = if column {
            results_right(&layout)
        } else {
            width
        };

        let rounded = view.corners.is_rounded();
        let hover_colour = blend_bgr(colours.backdrop, colours.selected, 45, 100);
        let pill_colour = blend_bgr(colours.backdrop, colours.selected, 70, 100);

        // The strip of tabs, above the field. The field and everything
        // under it already sit lower by the strip's height: they are
        // placed by the layout's own numbers, and the layout carries the
        // strip.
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

        // The field.
        let field_top = layout.input_top() as i32;
        let field_h = layout.input_height as i32;
        field.top = field_top;
        field.bottom = field_top + field_h;

        // The time the last answer took, flush right of the query.
        // Shown in Full, Last, and Stats modes; omitted in Average (shown
        // together with the mean on the status line) and Off (hidden).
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
        let base_right_reserved = (if latency_w > 0 {
            latency_w + px(scale, 8)
        } else {
            0
        }) + (if badge_w > 0 {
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

        // The number, before the query: the query is cut to the room that
        // is left, so the two cannot reach each other.
        if let Some(label) = &latency_label {
            draw_run(
                hdc,
                label,
                left + content - latency_w,
                field_top + px(scale, 14),
                colours.latency,
                latency_w,
            );
        }
        if let Some(badge) = &badge_label {
            let bx =
                left + content - latency_w - if latency_w > 0 { px(scale, 8) } else { 0 } - badge_w;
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
            let right_edge = left + content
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
        // Where the query's text starts on the glass, for the mouse:
        // the field's own left edge until the scroll moves it.
        field.base_left = left;
        field.text_left = left;
        field.text_top = field_top + px(scale, 14);
        field.line_height = px(scale, rgy_launcher::layout::INPUT_LINE_HEIGHT as i32);
        // The caret: two pixels, and as tall as the text is and not as
        // tall as the field — the field holds the line under the query
        // too, and a caret as tall as the field is a caret that reaches
        // past the text.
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
            let mut label_w = [0i32; 8];
            let mut pill_w = [0i32; 8];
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
            // The caret is drawn over an empty field too. The field has
            // the keyboard whenever the window is up, and a text field
            // that has the keyboard shows where the next character goes:
            // the picture used to hold the placeholder and nothing else,
            // which is what a field looks like when it is NOT focused —
            // the launcher opened, and nothing on it said it was ready to
            // be typed into. The caret stands where the first character
            // will go, and the placeholder gives up the room of it, so that
            // the first key typed moves the caret forward instead of
            // dragging it back from the end of the placeholder.
            caret(left);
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
                if vis_idx == caret_line {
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
            // The caret goes where the model says it is, and not after the
            // last character: the model moves it with the arrow keys, and
            // a paste lands where it is -- so a caret that is always at
            // the end puts the blinking line away from the text that
            // just arrived.
            //
            // The field **scrolls** under the caret. It used to be drawn
            // in two runs -- the text before the caret, and the text after
            // it, starting at `left + width(before) + 5` -- and a query
            // wider than the field put that second start past the field's
            // right edge: everything after the caret was painted where
            // nothing can be seen, and the head, drawn with an ellipsis,
            // made it read as if the arrow had deleted it. One run, one
            // offset, and a clip at the field instead.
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
            // The selection, behind the text: the two edges are the
            // widths of the text before each end, slid by the same
            // offset as the text and cut at the field, so a band that
            // scrolled out of the field cannot paint over its neighbour.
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
            // The caret, where the model says: the width of everything
            // before it, slid by the same offset, and never past the field.
            caret((left + before_w - offset).clamp(left, left + query_room.max(0)));
        }

        // The status line, under the field, and the figures of the meter
        // on its right.
        //
        // The line is the field's own: it ends six units above the
        // field's bottom, and the rows start where the field ends. A
        // line that reaches into the rows is a line the first row's
        // band paints over.
        //
        // The figures share that line because the window has one line
        // under the field, and a window that grew a second one for the
        // meter would be a window that moves under the user's hands.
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

        // The rows.
        let split_active = split_active_for(view, model.width, column);
        let visible = view.rows.len();
        // The names have the width the results have: the column took the
        // right of the window, and the results gave up the room of it.
        let names = if split_active {
            (results_width(&layout) * 52) / 100
        } else {
            results_width(&layout)
        };
        // The mark of a row, measured once for the whole picture: every row
        // draws the same star in the same box, and the mask is the model's
        // own ([`rgy_launcher::mark`]).
        let mark = fonts.star_mark(px(scale, STAR_WIDTH).max(0) as u32);
        if let Some((answer, hint)) = &view.calc_banner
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
            // The colour the row was itself painted on: the mark's edge is
            // blended with it, and the selected row carries its own band.
            let under = if i == view.selected {
                colours.selected
            } else if hovered {
                hover_colour
            } else {
                colours.backdrop
            };
            let band_w = if split_active {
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
                fill_round_rect(
                    hdc,
                    inset,
                    top + px(scale, 7),
                    px(scale, 3),
                    row_h - px(scale, 16),
                    px(scale, 2),
                    colours.latency,
                );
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
                scale,
                view.non_color_cues,
            );
        }

        // The scrollbar: the list is a window on a longer answer, and a
        // window with no bar is a reader who cannot tell there is more.
        // The thumb's geometry is the model's, the same rule the X11
        // face draws with.
        if panel_of(view).is_none() {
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
            }
        }

        // The actions, in the column on the right of the window.
        if column {
            draw_column(hdc, fonts, colours, view, &layout, height, scale, lang);
        }

        // The preview panel: side-by-side split or overlay over results.
        if let Some(preview) = &view.preview {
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
            );
        }

        // The settings panel, over everything the rows were, like the
        // preview: the window does not grow for a panel the user reads
        // for a moment and closes.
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

        // The context is left as it was found.
        select(hdc, stock);
    };
    (width, height, field)
}

/// Paint a crisp 2px accent glow along the hovered/dragged vertical edge,
/// plus a floating width HUD pill (`720 px`) while actively dragging.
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

/// The mark the window is dragged by: a short bar in the theme's dim
/// colour, in the padding above the field. The window draws it over the
/// picture, which is the picture's own width wide.
///
/// # Safety
///
/// `hdc` must be a device context the thread may draw on.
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

/// The figures of the meter, as the window draws them: the chart of the
/// last few dozen answers, and the percentiles beside it.
///
/// The order is the terminal's: the chart first and the numbers after,
/// because the chart says whether a scan got slower and the numbers say
/// by how much.
///
/// An empty meter gives an empty string: a window that draws a chart of
/// nothing is a window that reports a measurement it never took.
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

/// The preview panel: the file's own mark and name, what the file is, and
/// the lines under it.
///
/// The panel is the window's own background with a hairline around it, so
/// it reads as a sheet of paper on top of the list rather than as a
/// different window.
///
/// The geometry is the layout's own: the title, the header under it and
/// the spacing of the lines are the numbers the window's height was
/// computed from, and a painter with numbers of its own is a painter
/// that draws a panel the window did not ask for.
///
/// The scale is one of the numbers it is given, and a struct would be a
/// struct that only this function and its caller ever see. The colours
/// are the paint's, handed down from the window that holds the theme.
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
    draw_run(
        hdc,
        &preview.title,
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
        // The drawer cuts at the measured room with an ellipsis: a
        // character-count cap before it hid matches past column 90 with
        // no mark at all.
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
            // The whole line is highlighted; the room below cuts what does
            // not fit. A 120-character cap before the highlighter dropped
            // matches past it with no ellipsis and no mark.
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

/// The settings panel: a list of rows, a label and a value on each.
///
/// The picture is the menu's and the preview's, together: the panel
/// covers the results the way the preview does, and the selected row is
/// marked the way the menu marks its own — the band, and the accent bar
/// at its left edge, only while the panel has the keyboard. The label
/// has what is left of the width once the value is measured: a value
/// that did not fit would be cut and not drawn over.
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

/// The rows of the panel that has the keyboard: the settings', the help's
/// or the dialog that creates a tab. `None` when none of them is open.
///
/// The panels are one drawing — a label and a value on a row, over the
/// results, with the room the geometry made for them — because they are
/// one thing to the eye: a list the user reads for a moment and closes.
/// The help has no selected row: nothing in it is stepped.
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

/// One row: the icon, the name with its match picked out, and the folder
/// under it.
///
/// The width the row has is the width the results have: the column took
/// the right of the window, and a name that does not fit is cut at the
/// edge of the results and not drawn over the column.
///
/// A name that does not fit is cut in its **middle** — the start, an
/// ellipsis, and the end kept whole — because the end of a name is where
/// the file says what it is. Which characters go is the model's
/// (`rgy_launcher::elide`), measured with the font the name is drawn in:
/// the picture draws the answer and decides nothing. It used to cut every
/// run at its end, and twelve rows of `Relatório_de_contas_do_pri…` were
/// twelve rows a user had to open to tell apart.
///
/// The geometry is four numbers and three words, and a struct would be a
/// struct that only this function and its caller ever see. The colours
/// are the paint's, handed down from the window that holds the theme.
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
    scale: u32,
    non_color_cues: bool,
) {
    // The icon, in the gutter at the left of row: what the row is,
    // asked of the shell and kept for the next row of the same type.
    if let Some(icon) = icons.get(row) {
        draw_icon(hdc, icon, left, top + px(scale, 5), px(scale, ICON_SIZE));
    }
    // The text, after the gutter.
    let gutter = px(scale, GUTTER);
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
        // The cut is measured with the font the name is drawn in, which
        // is the one in the context now.
        let cut = rgy_launcher::elide::cut(name, room, |text| text_width(hdc, text));
        let mut x = text_left;
        for (text, matched) in rgy_launcher::elide::runs(name, row.matched(), cut) {
            // The run is cut at the room that is left: a run that does
            // not fit ends at the edge of the results.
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
        // The second line: the folder in the name layer, the matched line
        // in the content layer.
        let context = row.context();
        if !context.is_empty() {
            select(hdc, fonts.folder);
            // The drawer cuts at the measured room with an ellipsis: a
            // 90-character cap before it hid the end of a long folder
            // with no mark, in a window that had the room for it.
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
    // The star mark, in its own gutter at the right end of the row's own
    // area. It is drawn after the name and the folder, and it takes no
    // room from either: the name is cut where it has always been cut, and
    // the mark is a mark on the row rather than a part of its text.
    //
    // Every row carries it — the filled star in the accent for a row the
    // user starred, the outline in the dim for a row they did not — so a
    // row that is not starred is still a row with a mark to press.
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

/// The side of the mark's own box, in the model's units.
///
/// The box is a square: the mark is as tall as it is wide, and it is
/// centred in the row's band, so it sits clear of the gap under the
/// row and of the row above it. What fills the box is the model's own
/// star ([`rgy_launcher::mark`]) and not a picture of this crate's: the
/// X11 twin asks the same question and gets the same star, where two
/// pictures written twice are two pictures that drift.
const STAR_WIDTH: i32 = 18;

/// The room between the mark and the right edge of the results, in the
/// model's units.
const STAR_INSET: i32 = 6;

/// The rectangle of the star mark of the row drawn at `top`, in device
/// pixels, when the row has room for one.
///
/// The numbers are the ones the row itself is drawn from — the results'
/// own left edge and width, the row's top and its height — so the
/// drawing and [`star_at`] cannot disagree about where the mark is. The
/// mark is at the **right end of the row's own area**: the results'
/// width already gave up the room of the actions column, so a mark at
/// the end of it is clear of the column while the menu has the keyboard.
///
/// `None` when the results are too narrow to hold a mark beside the name:
/// a row with no room for a mark has no mark to draw and none to press.
///
/// It is the crate's own, like [`Rect`]: the window's tests ask where a
/// mark is, and nothing outside this crate draws with it.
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
    // The room is measured, not subtracted blindly: a window narrower than
    // the mark would otherwise put the box to the **left** of the content,
    // outside the row it belongs to.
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

/// Draw the star mark of a row inside its own rectangle, over the colour
/// the row was drawn on.
///
/// `ink` is the model's own picture ([`rgy_launcher::mark::Mark::ink`]),
/// a byte of coverage for each pixel of the box, so the two windows of the
/// launcher draw the same star and neither of them decides what it looks
/// like. Every pixel of it is a fill of that pixel, so the ink is inside
/// the rectangle and nowhere else: the rectangle [`star_at`] answers for
/// is the rectangle that was painted.
///
/// The edge of the mark is the ink blended with what is under it, which
/// is why `under` is an argument: the window paints rectangles and GDI
/// will not blend one, so the blend is done here, in whole numbers. A
/// row's own band is the theme's selection while it is the selected row
/// and the window's background otherwise — and the background is what it
/// is even where the system's backdrop shows through, because a mark's
/// fringe that leans to the theme's own black is a fringe nobody sees on
/// a dark backdrop.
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
            // Neighbouring pixels of the same ink are one fill: the body
            // of the star is a run, and a run is one brush instead of one
            // brush a pixel.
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

/// `colour` laid over `under` through `coverage` of 255.
///
/// The whole of the anti-aliasing is here: a pixel the star covers
/// completely is the theme's colour **exactly** — the multiplication and
/// the division of a whole coverage give back the difference they took —
/// so the body of the mark is not a rounding of the colour, and a pixel
/// the star touches at all is a step of the way there.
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

/// The height of the line under the field, in the model's units.
///
/// The line is drawn with the small face -- thirteen units of it -- and
/// six units of room under it before the field ends.
const STATUS_HEIGHT: i32 = 19;

/// The room on each side of a tab's label, in the model's units.
const TAB_PADDING: i32 = 10;

/// The gap between two tabs of the strip, in the model's units.
///
/// The gap is what the hit-test answers `None` for: a press between two
/// tabs is a press on nothing, and a strip with no gap is a strip where a
/// press cannot tell a tab from its neighbour.
const TAB_GAP: i32 = 6;

/// The underline under the active tab, in the model's units.
const TAB_UNDERLINE: i32 = 2;

/// How far down the strip a label starts, in the model's units.
const TAB_TEXT_TOP: i32 = 3;

/// A rectangle of the picture, in device pixels.
///
/// The drawing is a picture in pixels, and a rectangle is the piece of it
/// that one thing is drawn on. It is the crate's own and not the world's:
/// the window's tests ask where a tab is, and nothing outside this crate
/// draws with it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rect {
    /// The rectangle's left edge.
    pub(crate) left: i32,
    /// The rectangle's top edge.
    pub(crate) top: i32,
    /// The rectangle's width.
    pub(crate) width: i32,
    /// The rectangle's height.
    pub(crate) height: i32,
}

/// The column of actions: where it is and how tall its entries are.
///
/// The column is inside the window: the results gave up the room of it,
/// and the window did not grow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Column {
    /// The column's own rectangle.
    rect: Rect,
    /// The height of one entry, in device pixels.
    row: i32,
}

impl Column {
    /// The column in this room, with entries of this height.
    ///
    /// The entries are as tall as they can be and no taller: the room
    /// they have is what the results gave up, and a short window shrinks
    /// them. Only a window that cannot hold even the shortest entry has
    /// no column to draw — and the window says so rather than drawing
    /// half of the column.
    fn at(rect: Rect, entries: usize, row: i32, shortest: i32) -> Option<Column> {
        if entries == 0 {
            return None;
        }
        let row = (rect.height / entries as i32).clamp(shortest, row);
        if row * entries as i32 > rect.height {
            // The window has no room for the column.
            return None;
        }
        Some(Column { rect, row })
    }

    /// The top of one entry, in device pixels.
    fn entry_top(&self, index: usize) -> i32 {
        self.rect.top + index as i32 * self.row
    }
}

/// The rectangle of the column, in device pixels.
///
/// The column starts at the top of the results and ends with the
/// content: the window's own margin is not the column's, and the column
/// is flush with the right of the content.
fn column_rect(layout: &Layout, window_height: i32) -> Rect {
    Rect {
        left: layout.side_bar_left() as i32,
        top: layout.list_top() as i32,
        width: layout.side_bar_width() as i32,
        height: (window_height - layout.border as i32 - layout.padding as i32)
            .saturating_sub(layout.list_top() as i32),
    }
}

/// The width the names have, in device pixels.
///
/// The results give up the room of the column: the window does not grow,
/// so the names are what is left of the content.
fn results_width(layout: &Layout) -> i32 {
    layout.list_width() as i32
}

/// The right edge of the results, in device pixels.
///
/// The results end where the column's gap begins: a column that touches
/// the names reads as part of them.
fn results_right(layout: &Layout) -> i32 {
    layout.content_left() as i32 + results_width(layout)
}

/// The rectangles of the strip's tabs, in device pixels, in order.
///
/// The strip is measured from the layout the picture is drawn with, so
/// the drawing and the hit-test cannot disagree about where a tab is: one
/// of them placing a tab somewhere else would be a click that switches
/// the tab above the one it was on. Empty when there is no strip.
///
/// A tab that does not fit in the content is left out, here and in the
/// drawing alike: a tab the user cannot read is a tab they cannot pick,
/// and a half-drawn tab is worse than none.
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
    // Where the first tab starts is the geometry's answer: at the content's
    // left edge when the `+` is on the right, and after the `+` when it is
    // on the left — a first word drawn under the `+` would be a word the
    // user cannot read and cannot pick.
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

/// The rectangle of the `+` that opens the dialog that creates a tab, in
/// device pixels.
///
/// The `+` sits at the **right** end of the strip, so its place is the
/// geometry's and not the labels': a `+` that moved with the tabs would be
/// a `+` the user has to look for. It is drawn only where the strip is
/// drawn, so a window with no strip has no `+` to draw and none to press.
///
/// The rectangle is measured from the layout the picture is drawn with, as
/// the tabs' own rectangles are, so the drawing and the hit-test cannot
/// disagree about where the `+` is.
pub(crate) fn new_tab_rect(layout: &Layout) -> Option<Rect> {
    if layout.tabs == 0 {
        return None;
    }
    let left = layout.new_tab_left() as i32;
    // The box is the `+`'s own width, whichever end it sits at: measured to
    // the content's far edge it would be the whole strip when the `+` is on
    // the left, and every press on a tab would open the dialog.
    let right = layout.new_tab_right() as i32;
    Some(Rect {
        left,
        top: layout.tabs_top() as i32,
        width: (right - left).max(0),
        height: layout.tabs as i32,
    })
}

/// The strip of tabs, above the field.
///
/// The active tab is the one in the text's own colour with the accent
/// under it, and the others are dim. The mark is an **underline** and not
/// a filled pill: the strip is a line of words, and a band behind one of
/// them would read as a selected row — which is what the list under it
/// already uses the band for. The underline is the accent, the colour the
/// picture uses for what the keyboard is on.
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

/// The `+` at the right end of the strip: one glyph, in the dim colour.
///
/// It is a mark and not a button: no band, no underline, no accent. The
/// strip is a row of words, the band is what the list under it uses for a
/// selected row, and the accent is what the keyboard is on — and the `+`
/// is neither a tab nor the keyboard's. It is the way to make another tab,
/// and it is discreet because it is not what the user came to the strip
/// for.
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

/// The column of actions, on the right of the window.
///
/// The column is the actions of the selected result, and it is where the
/// results gave up the room: the window does not grow, so the names have
/// less of it.
///
/// The column is the window's own colour — the panel's alpha is worked
/// out from that colour, and a shade of its own would make the column
/// opaque where the rest of the window is not — and the hairline on its
/// left edge is what says that it is a separate thing.
///
/// The column is always drawn, and it is the **menu** only while it has
/// the keyboard. A mark that is there whether the menu has the keyboard or
/// not is a mark that means nothing: the user pressed `Ctrl+K`, the
/// keyboard moved to the column, and the picture said the same thing it
/// said before. So the mark on the selected entry is there while the menu
/// has the keyboard and not one moment before, and the hairline on the
/// column's left edge is the accent — the colour that says what the
/// keyboard is on — for as long as the menu holds it.
///
/// The labels are the vocabulary's, in the language the window speaks: a
/// menu that says "Open" to a user who reads "Abrir" is a menu the user
/// has to guess.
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
        // The window has no room for the column: the column says so
        // instead of the window saying it over its own results.
        draw_too_short(hdc, fonts, colours, rect, scale, lang);
        return;
    };
    // Whether the menu has the keyboard: it is the difference between a
    // column that is a legend of the keys and a column the user is in.
    let live = view.mode == Mode::Menu;
    // The separator: a hairline on the column's left edge, the window's
    // own border on the left of the names.
    fill(
        hdc,
        rect.left,
        rect.top,
        px(scale, 1),
        rect.height,
        if live { colours.accent } else { colours.border },
    );
    // The room inside the column, once its own margins are taken.
    let inner = (rect.width - px(scale, 12) * 2).max(0);
    for (i, action) in view.menu.iter().enumerate() {
        let y = column.entry_top(i);
        if live && i == view.menu_selected {
            // The selected entry is marked the way the selected row is
            // marked: the band, and the bar on its left. It is marked only
            // while the menu has the keyboard — the mark says which action
            // the arrows would run, and the arrows only run an action
            // while the menu has them.
            fill(hdc, rect.left, y, rect.width, column.row, colours.selected);
            fill(hdc, rect.left, y, px(scale, 3), column.row, colours.accent);
        }
        // The shortcut is measured first: the label has what is left of
        // the column's width, and a label that does not fit is cut and
        // not drawn over the shortcut.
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

/// What the column says when the window is too short for it.
///
/// The column is the actions of the selected result, and the window it
/// is in can be shorter than the list: the screen is not tall enough for
/// the column, and the column says so, in the language the window
/// speaks, because the model cannot know how tall the window ended up.
///
/// The sentence is the vocabulary's: the column is the window's own
/// drawing, and the words it draws are the words the user reads. It is
/// inside the column and not over the window: the results are the
/// window's own business, and a window that says "too short" over its
/// own results has thrown them away.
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

/// How far the field's text is slid to the left, so the caret stays in
/// the room.
///
/// `before_w` is the width of everything left of the caret, `whole_w` the
/// width of the whole query and `room` the field's own width. A query that
/// fits is not slid at all; one that does not is slid just far enough that
/// the caret keeps `slack` pixels of room after it, and never so far that
/// the query starts before the field does.
fn field_offset(before_w: i32, whole_w: i32, room: i32, slack: i32) -> i32 {
    let room = room.max(0);
    // Nothing to show is nothing to slide: a field with no room has no
    // window to move, and `whole_w - room` would slide it past its end.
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

/// The character a point falls in, in the field's text.
///
/// The place is the last character boundary at or before the point, so a
/// click just after a letter is after that letter and a click past the
/// end is the end. Measured from the field's own origin — the scroll is
/// already subtracted from it — and with the field's font selected.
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

/// The vertical edge of the window a point is on, when it is on one.
///
/// The units are the client's device pixels at the scale the picture is
/// drawn at, the ones [`tab_at`] takes. The band is the geometry's
/// ([`Layout::resize_edge_at`]), so the cursor the window shows and the drag
/// it starts cannot disagree about where an edge is. `None` inside the
/// window, and everywhere when there is no width yet.
pub fn resize_edge_at(view: &View, scale: u32, x: i32) -> Option<rgy_launcher::layout::ResizeEdge> {
    model_of(view).scaled(scale).resize_edge_at(x)
}

/// The tab of the strip under a point of the window, when it is on one.
///
/// The units are the ones [`index_at`] takes: the client's device pixels,
/// at the scale the picture is drawn at, with the window's own fonts to
/// measure the labels with. The answer is the tab's place in `view.tabs`,
/// counted from the strip's left.
///
/// `None` above the strip, below it, between two tabs and past the last
/// one: a press that is on nothing is on nothing, and a hit-test that
/// guessed would switch a tab the user never pressed.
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

/// Whether a point of the window is on the `+` that opens the dialog that
/// creates a tab.
///
/// The units are the ones [`index_at`] takes: the client's device pixels,
/// at the scale the picture is drawn at. The box is the geometry's own
/// ([`new_tab_rect`]), so the drawing and the hit-test cannot disagree
/// about where the `+` is. False above it, below it, left of it, and
/// everywhere at all when there is no strip: a press that is on nothing
/// is on nothing, and a hit-test that guessed would open a dialog the
/// user never asked for.
///
/// The context and the fonts are the ones [`tab_at`] takes, so the two
/// hit-tests are asked the same way; the `+` is a fixed box of the
/// geometry's and measures nothing of its own.
pub fn new_tab_at(_hdc: HDC, _fonts: &Fonts, view: &View, scale: u32, x: i32, y: i32) -> bool {
    let layout = model_of(view).scaled(scale);
    new_tab_rect(&layout).is_some_and(|rect| {
        x >= rect.left && x < rect.left + rect.width && y >= rect.top && y < rect.top + rect.height
    })
}

/// Whether a point of the window is inside the input field's own
/// rectangle — the bar the query is typed in.
///
/// The units are the ones [`index_at`] takes: the client's device pixels,
/// at the scale the picture is drawn at. The band is the one the last
/// frame measured ([`Field`]) and the horizontal extent is the geometry's
/// own content, so the hit-test and the drawing cannot disagree about
/// where the field is. False above it, below it, to the left of it and to
/// the right of it: a point that is not on the field is on the strip, on
/// a tab, on the `+`, on a row or on the column, and none of those is the
/// field.
pub fn field_at(view: &View, field: &Field, scale: u32, x: i32, y: i32) -> bool {
    let layout = model_of(view).scaled(scale);
    let left = layout.content_left() as i32;
    let right = left + layout.content_width() as i32;
    x >= left && x < right && y >= field.top && y < field.bottom
}

/// The rectangle of the star mark of the row at `index` of this view, in
/// device pixels, when the row has one.
///
/// The geometry is the one the picture is drawn from ([`model_of`]), so
/// the window's tests and the drawing ask one question and get one answer.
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

/// The row whose star mark is under a point of the window, when it is on
/// one.
///
/// The units are the ones [`index_at`] takes: the client's device pixels,
/// at the scale the picture is drawn at. The rectangle is the one the
/// picture draws the mark in ([`star_rect_of`], from the results' own
/// left edge and width and the row's own top and height), so the drawing
/// and the hit-test cannot disagree about where a mark is.
///
/// `None` off the mark — on the name, on the icon, on the folder line,
/// in the gap between two rows, on the strip, on the column and outside
/// the window — and everywhere at all when there are no rows, when the
/// results are too narrow to hold a mark, and when a panel or the
/// preview covers the rows: a press on a mark nobody can see would
/// toggle a star the user did not point at.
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

/// The query, cut at the caret.
///
/// The caret is counted in characters and the cut is a byte offset, so
/// the cut has to land on a character boundary: half of an accent is not
/// a place a caret can be.
fn split_at_caret(query: &str, caret: usize) -> (&str, &str) {
    let at = query
        .char_indices()
        .nth(caret)
        .map(|(i, _)| i)
        .unwrap_or(query.len());
    (&query[..at], &query[at..])
}

/// Draw a run of text, and say how wide it was.
///
/// The text is cut at the width it is given: a run that does not fit is
/// cut with an ellipsis, and not drawn over the thing next to it.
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
            // The width the run has: a run that does not fit in it is
            // cut, and the cut belongs to the run.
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

/// The size of a run of text, in device pixels.
fn text_extent(hdc: HDC, text: &[u16]) -> POINT {
    let mut size = POINT { x: 0, y: 0 };
    unsafe {
        GetTextExtentPoint32W(hdc, text.as_ptr(), text.len() as i32, &mut size);
    }
    size
}

/// The width of a run of text, in device pixels.
///
/// The width is asked before the text is drawn: the shortcut of an entry
/// sits on the right of the column, and the label has what is left of
/// the column's width.
fn text_width(hdc: HDC, text: &str) -> i32 {
    let mut stack = [0u16; 128];
    let mut heap = Vec::new();
    let w = encode_utf16_buf(text, &mut stack, &mut heap);
    if w.is_empty() {
        return 0;
    }
    text_extent(hdc, w).x
}

/// Fill a rectangle using the stock `DC_BRUSH` instead of creating and
/// deleting a kernel brush per rectangle.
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

/// Fill a rectangle with rounded corners, the stock `DC_BRUSH` and the
/// null pen: the outline is the fill's own. The radius is the model's;
/// the platform's arc is twice it.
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

/// Put a font in the context, and say what was there.
///
/// The old object is the caller's to keep: a font that is still selected
/// cannot be deleted, and the window's fonts are deleted when the window
/// dies.
fn select(hdc: HDC, font: HFONT) -> HANDLE {
    unsafe { SelectObject(hdc, font.cast()) }
}

#[cfg(test)]
mod tests {
    use core::ffi::c_void;

    use alloc::format;
    use alloc::vec;

    /// The field slides so the caret stays in it, and never past its ends.
    ///
    /// The bug this rules out: with the text drawn in two runs, a query
    /// wider than the field put everything after the caret past the field's
    /// right edge, and the arrow keys made characters look deleted.
    #[test]
    fn the_field_slides_to_keep_the_caret_in_the_room() {
        let room = 300;
        let slack = 8;
        // It fits: nothing is slid, however the caret moves.
        assert_eq!(field_offset(0, 120, room, slack), 0);
        assert_eq!(field_offset(120, 120, room, slack), 0);
        // Too wide, caret at the start: the head is what is shown.
        assert_eq!(field_offset(0, 600, room, slack), 0);
        // Caret at the end: the tail is what is shown, and the slide stops
        // at the last screenful.
        assert_eq!(field_offset(600, 600, room, slack), 300);
        // Caret in the middle: the slide keeps `slack` pixels after it.
        assert_eq!(field_offset(200, 600, room, slack), 0);
        assert_eq!(field_offset(400, 600, room, slack), 108);
        // And a field with no room at all is no room, not a negative one.
        assert_eq!(field_offset(10, 20, 0, slack), 0);
    }

    use rgy_launcher::Action;
    use rgy_launcher::elide::runs;
    use rgy_launcher::latency::LatencyMeter;

    use super::*;

    /// Draw a view and hand back the surface it was drawn on.
    ///
    /// The picture is of the window the view describes: the same geometry
    /// the window's procedure would have used — and the geometry is the
    /// paint's own (`model_of`), so a test cannot size the surface with a
    /// rule the picture does not follow.
    fn draw(view: &View) -> (Canvas, i32, i32) {
        draw_at(view, SCALE_PERCENT)
    }

    /// Draw a view at a scale, and hand back the surface it was drawn on.
    ///
    /// The scale is the one the window draws at: the screen's own scale
    /// times the user's zoom, and the picture is the model's drawing at
    /// that scale.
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

    /// The box of the picture's **text**: the columns and the rows where
    /// the query's own colour is.
    ///
    /// The query is drawn in the theme's text colour and nothing else in
    /// the window is, and the edges of a glyph are blended with what is
    /// under it — so the test asks for the colour and lets the blended
    /// edges go.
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

    /// The picture grows with the scale, and the characters with it.
    ///
    /// The zoom is the user's half of the scale: a window at a hundred
    /// and a half is drawn at a hundred and a half — the surface, the
    /// geometry and the letters in it, together. A picture that grew and
    /// kept its characters the same size would be a window with more room
    /// and the same letters in it.
    ///
    /// The characters are held to the scale within A PIXEL A GLYPH, and
    /// not within a percentage. GDI rounds every glyph's advance to whole
    /// pixels at each size on its own and snaps a stem to the pixel grid,
    /// so a word's width at one size is not its width at another times the
    /// ratio of the sizes — it is the font's. MEASURED on "report", at the
    /// seventeen pixels of the hundred and the twenty-six of the hundred
    /// and a half: 29 against 44 columns in Segoe UI Variable Text, 31
    /// against 46 in Windows 11's Segoe UI, and 34 against 55 in Server
    /// 2022's — the last is four pixels over an exact half again, on six
    /// glyphs, and no percentage holds all three. The bound still has
    /// teeth: a font that was not scaled at all is seventeen columns away,
    /// and a scale of a hundred and a quarter or of a hundred and
    /// three-quarters is eight or nine.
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

    /// The green pixels of the picture: the meter is green and nothing
    /// else in the window is.
    ///
    /// The test asks for the hue and not for the exact colour: GDI blends
    /// the edges of a glyph with what is under it, so the green of a
    /// letter is never exactly the green of the brush.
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

    /// A view with one answer's worth of time in it.
    fn view_with_latency() -> View {
        let mut meter = LatencyMeter::new();
        meter.record(8_100);
        View {
            query: "rela".to_string(),
            latency: meter.view(24),
            ..View::default()
        }
    }

    /// How many pixels of one exact colour the picture has.
    ///
    /// A fill is exact — GDI blends the glyphs, but a rectangle of one
    /// colour is that colour everywhere it was not drawn over — and the
    /// panel's own marks are fills.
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

    /// A width the user chose reaches the picture, and not just the window.
    ///
    /// The host sizes the window from `App::layout().width`, and the view
    /// carries that width. `model_of` used to start from the geometry's
    /// default (600 units) and never applied it: a 760-unit window was
    /// drawn 600 units wide, the query, row bands and actions column all
    /// positioned for 600, and the unpainted right strip turned into a
    /// solid black bar in `Layer::compose`.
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
            // The menu has the keyboard, and four actions fit: that is
            // when the column takes its room, so its position is a fact
            // about the width and not only about the rows.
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
        // The column and the content are positioned for the wider window,
        // not for the default 600: their right edge moved with the width.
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

        // The window's own device size, at this screen's scale.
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

        // The strip a 600-unit picture would have left is painted: an
        // unpainted pixel is (0, 0, 0), and the compositor gives it full
        // alpha — a solid black bar at the right of the window.
        assert_eq!(
            canvas.pixel(surface.0 - 16, 4),
            in_pixels(Colours::WARM.backdrop),
            "the right of the wider window is painted, not left bare"
        );
    }

    /// The settings panel covers the rows and marks its selected row.
    ///
    /// The panel is over the results, like the preview: the names that
    /// were under it are not on the screen, and the row the arrows are
    /// on carries the band. Both are the picture's own facts, and the
    /// picture is the only place they can be checked.
    #[test]
    fn the_settings_panel_covers_the_rows_and_marks_its_own() {
        let mut view = view_with_menu(Mode::Typing);
        view.settings = vec![
            ("theme".to_string(), "warm".to_string()),
            ("width".to_string(), "600".to_string()),
        ];
        let (plain, width, height) = draw(&view);
        // The selected band of a result row, without the panel. The
        // canvas answers in the order the platform stores a colour:
        // blue first. The lifted WARM.selected (2026-12-15).
        let band = (0x3B, 0x35, 0x33);
        let with_rows = count(&plain, width, height, band);

        view.mode = Mode::Settings;
        view.settings_selected = 1;
        let (panelled, width, height) = draw(&view);
        // The panel's own selected row carries the band too — the same
        // mark the menu makes — and the names under the panel are gone:
        // the picture with the panel has strictly more of the band (the
        // panel's row) and the rows' own glyphs are covered by it.
        let with_panel = count(&panelled, width, height, band);
        assert!(
            with_panel > with_rows,
            "the panel's selected row carries the band: {with_panel} over {with_rows}"
        );
        // The names were bright text on a dark panel; under the settings
        // panel the list area is the panel's own near-black, and the
        // only bright things left are the panel's own words.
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

    /// The settings panel makes its own room in a picture with no rows.
    ///
    /// The live defect this pins, measured on 2026-11-04: `>settings` is a
    /// command and a command has no results, so the picture's geometry
    /// gave the panel a list area of zero — the window grew to the
    /// panel's height and the panel was drawn nowhere, while the arrows
    /// adjusted settings the user could not see. The panel is a list of
    /// its own, like the preview, and the picture says so.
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
        // The window is the field, the line under it, and twelve rows of
        // the panel: the row worth of room is what the panel brings.
        let one_row = Layout::default().row_height;
        let field = Layout::default().input_height + Layout::default().padding * 2;
        assert!(
            height >= (field + 12 * one_row) as i32,
            "the picture is {height} pixels tall for a twelve-row panel"
        );
        // And the panel's selected row is really on it: the band the menu
        // uses, in the panel's own area (the lifted WARM.selected).
        let band = (0x3B, 0x35, 0x33);
        assert!(
            count(&canvas, width, height, band) > 0,
            "the panel's selected row carries its band"
        );
    }

    /// The settings picture is the same width with and without stale
    /// results.
    ///
    /// The actions column used to be added in `Mode::Settings`, and with
    /// four results left over from the last answer it took the side
    /// bar's width away from the settings panel. The picture gates the
    /// column on the modes where the actions are reachable, exactly as
    /// `App::layout` does, so the panel owns the whole content width
    /// either way.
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

    /// A view with a column of actions, in the mode it was given.
    ///
    /// The column is the same in both modes: the actions of the selected
    /// result, and the key that does each one. What changes is whether the
    /// keyboard is on it.
    ///
    /// The rows are four because the column needs the room: a window with
    /// one result is shorter than four actions, and a column that does not
    /// fit is not drawn at all.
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

    /// Where the column is, and how tall its entries are.
    ///
    /// The geometry is the one the picture used: the side bar is in it,
    /// because the column's own edge is where the side bar's left edge
    /// is, and a column measured without it would be somewhere else.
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

    /// The warm theme is the palette the window was drawn in.
    ///
    /// `Colours::of` maps the theme's roles onto the paint's fields one
    /// for one, and the theme's first duty is to answer the constants it
    /// replaced: a theme that moved a colour nobody asked about is a
    /// theme that redraws the launcher under its users. The fields are
    /// compared one by one so a failure says which role moved.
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

    /// The menu says that it has the keyboard.
    ///
    /// The column of actions used to be drawn whether the menu was open or
    /// not — a legend of the actions of the selected result and the key
    /// that does each one — and a mark that was there either way said
    /// nothing: the user pressed `Ctrl+K`, the keyboard moved to the
    /// column, and the picture said the same thing it said before. Then
    /// the mark was made to appear only while the menu had the keyboard;
    /// now the whole column is, and the names have the room until then.
    ///
    /// So nothing of the accent is on the column's place while the menu is
    /// closed, and the selected action is marked while the menu has the
    /// keyboard; the test draws the picture and looks for the mark: a rule
    /// about the picture is only checkable by drawing it.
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

    /// The column is on the screen while the menu has the keyboard, and
    /// its edge is the accent.
    ///
    /// The hairline is what says that the column is a separate thing, and
    /// it is the accent — the colour that says what the keyboard is on —
    /// for as long as the menu holds it. While the menu is closed there is
    /// no column and no hairline: the place where it would be is the
    /// results', and no pixel there is the border's hairline or the
    /// accent. The picture says where the keyboard is before the user
    /// presses a key and finds out.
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

    /// The window shows the time the answers take.
    ///
    /// The number is green and flush right of the query: the terminal puts
    /// the same figure in the same place and in the same colour, and a
    /// figure that is in another place in one of the two faces is a
    /// figure the user has to look for twice.
    ///
    /// The test draws the picture and looks for the green: a rule about
    /// the picture is only checkable by drawing it.
    #[test]
    fn the_time_the_answers_take_is_in_the_picture() {
        let view = view_with_latency();
        let (canvas, width, height) = draw(&view);
        let greens = greens(&canvas, width, height);
        assert!(!greens.is_empty(), "the time is not in the picture");

        // The number is on the field's own line, and it is at the right
        // of it: the field's line ends before the row's band starts.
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

    /// A window with no answer has no time to show.
    ///
    /// A picture that says "0 ms" before the first answer is a picture
    /// that reports a measurement it never took.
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

    /// The caret is drawn over an empty field too.
    ///
    /// The field has the keyboard whenever the window is up, and a text
    /// field that has the keyboard shows where the next character goes.
    /// The picture used to hold the placeholder and nothing else, which is
    /// what a field looks like when it is NOT focused: the launcher opened,
    /// and nothing on it said it was ready to be typed into.
    ///
    /// The picture is the evidence, the way it is for everything the window
    /// draws: a capture of this host's screen does not carry the window, so
    /// the picture is drawn onto a surface and counted.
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
        // Every column that holds the text's colour, and how much of it.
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
        // The caret's own rows: the two columns hold it and nothing above or below it.
        let top = layout.input_top() as i32 + device_pixels(12, SCALE_PERCENT) as i32;
        for y in [top - 1, top + tall as i32] {
            assert_ne!(
                canvas.pixel(layout.content_left() as i32, y),
                text,
                "row {y}"
            );
        }
        assert_eq!(canvas.pixel(layout.content_left() as i32, top), text);
        // The placeholder is still there, past the caret. Its glyphs are
        // anti-aliased, so no one pixel of them is exactly its colour: what
        // is looked for is anything on the caret's rows, to the right of
        // the caret, that is not the background.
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

    /// The line under the field is the field's own.
    ///
    /// The line says which question the rows answer, and the first row's
    /// band is painted over the bottom of the window: a line that the
    /// band hides is a line the user cannot read.
    #[test]
    fn the_line_under_the_field_is_above_the_first_row() {
        let view = View {
            query: "rela".to_string(),
            status: "6 resultados".to_string(),
            ..View::default()
        };
        // The picture is of the window the view describes: the same
        // geometry the window's procedure would have used.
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
        // The lowest thing on the picture is the line under the field,
        // and it is above the rows: the first row's band is painted over
        // the bottom of the window, and a line under the band is a line
        // nobody reads. The border is the window's own and is not a row.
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

    /// A surface to draw into, and the pixels that were drawn on it.
    ///
    /// The menu is a drawing, and the drawing is what the user sees: a
    /// test that only counts rows would not see the band of nothing the
    /// menu used to open with.
    struct Canvas {
        dc: HDC,
        bits: *mut u8,
        bitmap: HANDLE,
        /// The bitmap the context held before this one: a bitmap that is
        /// selected cannot be deleted, and a null handle does not
        /// deselect it.
        previous: HANDLE,
        width: i32,
    }

    impl Canvas {
        /// A surface of this size, in device pixels.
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
                        // The height is negative so that the first row of
                        // the bitmap is the top of the surface.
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

        /// The colour of a pixel, in the order the platform stores it.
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
                // The bitmap that is selected cannot be deleted: the
                // context goes back to the bitmap it held before it, and
                // a null handle does not deselect it.
                if !self.previous.is_null() {
                    SelectObject(self.dc, self.previous);
                }
                DeleteObject(self.bitmap);
                DeleteDC(self.dc);
            }
        }
    }

    /// A GDI colour in the order the platform stores the pixels in.
    ///
    /// GDI's colours are `0x00BBGGRR` and a 32-bit bitmap is `BGRA`, so
    /// the blue byte is the high one and the red byte is the low one.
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

    /// The cut is on a character boundary.
    ///
    /// The caret is counted in characters and the text is cut in bytes,
    /// and half of an accent is not a place a caret can be.
    #[test]
    fn the_caret_cuts_between_characters() {
        let (before, after) = split_at_caret("faturação", 6);
        assert_eq!(before, "fatura");
        assert_eq!(after, "ção");
    }

    /// A caret past the end is the end.
    #[test]
    fn a_caret_past_the_end_is_the_end() {
        let (before, after) = split_at_caret("invoice", 99);
        assert_eq!(before, "invoice");
        assert_eq!(after, "");
    }

    #[test]
    fn a_match_splits_the_name_in_two() {
        // "rep" of "report.txt" is the first three characters.
        let r = runs("report.txt", &[0, 1, 2], None);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].0, "rep");
        assert!(r[0].1);
        assert_eq!(r[1].0, "ort.txt");
        assert!(!r[1].1);
    }

    /// The span counts characters, and an accent is two bytes wide.
    ///
    /// "Relatório.txt" is thirteen characters and fourteen bytes, so
    /// the "txt" is at the characters 10, 11 and 12 — and at the bytes
    /// 11, 12 and 13. The span the engine sends is the first one, and a
    /// painter that counts bytes picks out ".tx" instead.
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
        // The span comes from the engine and the name comes from the
        // path; a mismatch between them must not panic.
        let r = runs("abc", &[0, 99], None);
        assert_eq!(r.len(), 2);
        assert!(r[0].1);
    }

    /// Whether two pictures are the same from a column to their right
    /// edge.
    fn same_from(column: i32, a: &Canvas, b: &Canvas, width: i32, height: i32) -> bool {
        (0..height).all(|y| (column..width).all(|x| a.pixel(x, y) == b.pixel(x, y)))
    }

    /// A name that does not fit is cut in its middle, and the end of the
    /// name — where the file says what it is — stays on the screen.
    ///
    /// The cut is the model's, measured with the font the name is drawn
    /// in: the picture of the long name is the picture of the name with
    /// its middle gone, glyph for glyph. The icon is left out of the
    /// comparison: it is the shell's answer about a path, and the two
    /// paths are not the same.
    #[test]
    fn a_name_that_does_not_fit_keeps_its_end() {
        let name = "Minutes_of_the_board_meeting_of_the_first_quarter_of_the_fiscal_year_2024.xlsx";
        let view = |name: &str| View {
            rows: vec![Row::new(format!("C:/a/{name}"), 0)],
            selected: 0,
            width: 400,
            ..View::default()
        };
        // What the model says to draw, measured with the picture's own
        // font: a context with the row's face selected, and the room the
        // row has.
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
        // And the cut is in the middle and not at the end, which is where
        // the picture used to cut: the start is shorter than the name by
        // more than the ellipsis.
        assert!(shown.chars().count() < name.chars().count() - 10, "{shown}");
    }

    #[test]
    fn the_icon_is_the_file_s_own_name() {
        // The shell is asked about the file itself: a PDF asks with a
        // PDF's name, and not with a document's.
        let row = Row::new("C:\\Users\\dana\\report.pdf".to_string(), 0);
        let source = icon_source_for(&row);
        assert_eq!(source.name, "report.pdf");
        assert_eq!(source.attributes, FILE_ATTRIBUTE_NORMAL);
    }

    #[test]
    fn a_folder_asks_with_the_folder_s_own_name() {
        // A folder is a folder: the row says so, and the shell is asked
        // with the attributes that say it too.
        let row = Row::new("C:\\Users\\dana\\Docs".to_string(), 0).with_folder(true);
        let source = icon_source_for(&row);
        assert_eq!(source.name, FOLDER_NAME);
        assert_eq!(source.attributes, FILE_ATTRIBUTE_DIRECTORY);
    }

    /// The cache is keyed by the name the shell was asked about.
    ///
    /// The question is about the file's own name, so the answer is kept
    /// under that name: two PDFs are two questions, and two files with
    /// no extension at all are two questions as well. A cache keyed by
    /// the extension gave every extension-less file the icon of the first
    /// one that was asked about.
    #[test]
    fn two_files_with_the_same_extension_share_one_icon_and_extensionless_do_not() {
        let one = icon_source_for(&Row::new("C:/a/report.pdf".to_string(), 0));
        let other = icon_source_for(&Row::new("C:/b/contract.pdf".to_string(), 0));
        assert_eq!(one.key(), other.key());
        assert_eq!(one.key(), ".pdf");
        // Per-file icon extensions keep distinct keys.
        let exe_a = icon_source_for(&Row::new("C:/a/one.exe".to_string(), 0));
        let exe_b = icon_source_for(&Row::new("C:/b/two.exe".to_string(), 0));
        assert_ne!(exe_a.key(), exe_b.key());
        // Files with no extension keep distinct keys.
        let readme = icon_source_for(&Row::new("C:/a/README".to_string(), 0));
        let makefile = icon_source_for(&Row::new("C:/b/Makefile".to_string(), 0));
        assert_ne!(readme.key(), makefile.key());
        // And a folder is not a file.
        let folder = icon_source_for(&Row::new("C:/a/Docs".to_string(), 0).with_folder(true));
        assert_ne!(one.key(), folder.key());
    }

    /// The window falls back to the face every Windows has.
    ///
    /// The platform cannot be asked about a machine that is not this one,
    /// so the decision is proved where it is made: the face the window
    /// asks for is the face the platform gave, and a machine without the
    /// variable face asks for the fallback.
    #[test]
    fn a_machine_without_the_variable_face_gets_the_fallback() {
        assert_eq!(face_for(false), FALLBACK_FACE);
        assert_eq!(face_for(true), VARIABLE_FACE);
        assert_ne!(face_for(false), VARIABLE_FACE);
    }

    /// The face the window ends up with is the face it asked for.
    ///
    /// The platform cannot be asked in a test — GDI has no fonts to give
    /// where the suite runs — so what is proved here is the decision:
    /// the window asks for the variable face where the platform has it,
    /// for the fallback where it does not, and for nothing else. Where
    /// the platform does answer, the answer is the face the window
    /// asks for.
    #[test]
    fn the_face_the_window_ends_up_with_is_the_face_it_asked_for() {
        let asked = face();
        match platform_face(VARIABLE_FACE) {
            // The platform answered: the face the window asks for is the
            // face the platform gave.
            Some(given) => assert_eq!(asked, face_for(given.eq_ignore_ascii_case(VARIABLE_FACE))),
            // The platform cannot be asked: the window keeps the face it
            // wants, and says which one that is.
            None => assert_eq!(asked, VARIABLE_FACE),
        }
    }

    /// The cache does not grow without bound.
    ///
    /// The shell is asked about a name, and the names a search walks
    /// through are many: the cache keeps a bounded number of them, and
    /// the ones that go are given back.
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

    /// The fonts are the size of the screen they are drawn on.
    ///
    /// An aware process does not scale fonts for you: `CreateFontW(17)`
    /// is seventeen device pixels whatever the monitor's DPI, so a font
    /// that was not scaled would be half the size on a screen twice as
    /// big.
    #[test]
    fn the_fonts_are_the_size_of_the_screen() {
        assert_eq!(font_height(17, SCALE_PERCENT), 17);
        assert_eq!(font_height(15, SCALE_PERCENT), 15);
        assert_eq!(font_height(13, SCALE_PERCENT), 13);
        assert_eq!(font_height(17, SCALE_PERCENT * 2), 34);
        assert_eq!(font_height(15, SCALE_PERCENT * 2), 30);
        assert_eq!(font_height(13, SCALE_PERCENT * 2), 26);
    }

    /// The drawing's own numbers are at the screen's scale too.
    ///
    /// The icon and the gutter are the window's own decoration, and they
    /// are model units like everything else.
    #[test]
    fn the_drawing_is_at_the_screen_s_scale() {
        assert_eq!(px(SCALE_PERCENT, ICON_SIZE), 16);
        assert_eq!(px(SCALE_PERCENT * 2, ICON_SIZE), 32);
        assert_eq!(px(SCALE_PERCENT, GUTTER), 24);
        assert_eq!(px(SCALE_PERCENT * 2, GUTTER), 48);
    }

    /// The help is drawn with the settings panel's own brush: the same
    /// rows in the same place, and no row of it marked.
    ///
    /// A user who has forgotten a key presses F1 and reads; a help panel
    /// that was drawn somewhere else, or smaller, would be a second
    /// panel to keep true.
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

    /// The entry's height is the layout's own rule.
    ///
    /// The model says which action a click landed on with
    /// `Layout::entry_height`, and the picture draws the entries with
    /// `Column::at`: the two are one rule or a click runs the action
    /// above the one it was on.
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

    /// The column is where the layout says it is.
    ///
    /// The column is inside the window: it starts at the top of the
    /// results and ends with the content, and the window's own margin is
    /// not the column's.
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

    /// The results give up the room of the column.
    ///
    /// The window does not grow: the names are what is left of the
    /// content, and the gap is between the names and the column.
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

    /// Without the actions there is no column, and the results have the
    /// whole of the content.
    #[test]
    fn a_window_without_the_actions_has_the_whole_width() {
        let layout = Layout::with_rows(4).scaled(SCALE_PERCENT);
        assert_eq!(results_width(&layout), layout.content_width() as i32);
    }

    /// The column opens with its first entry.
    ///
    /// The entries are stacked from the top of the results, and the first
    /// one is at the top: an entry that starts lower has a band of
    /// nothing above it, and it reads as a fault in the drawing.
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

    /// A window with one result is shorter than a column of four entries,
    /// and the entries shrink to fit it.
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

    /// A window with no room for the column has no column: the window
    /// says so instead of drawing half of the column.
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

    /// The column is drawn where the layout says it is.
    ///
    /// The picture is what the user sees: a column that is drawn over
    /// the names, or one that starts lower than the results, is a
    /// picture the layout does not describe.
    ///
    /// The column is drawn with the menu open, because the mark of the
    /// selected entry is what says where the column's first entry is:
    /// without the menu the column is a legend, and a legend's first
    /// letter is a letter and not the top of an entry.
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
        // The surface is the window's own colour, so the column's edge
        // is the first thing on it that is not.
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
        // The separator is on the column's own edge, and it opens where
        // the list opens.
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
            // The font that is still selected cannot be deleted: the
            // stock one goes back in before the window's fonts go.
            let stock = GetCurrentObject(canvas.dc, OBJ_FONT);
            SelectObject(canvas.dc, stock);
        }
    }

    /// The preview's lines fit in the panel the window asked for.
    ///
    /// The painter and the layout have to agree: a panel shorter than
    /// its own text cuts the last line off, and a panel taller is a
    /// hundred units of nothing under the text.
    #[test]
    fn the_preview_fits_in_the_window_the_layout_asked_for() {
        let mut model = Layout::with_rows(1);
        // A title and thirteen lines under it.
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

    /// The preview says whether its file is starred, beside its title.
    ///
    /// The mark is the results list's own glyph, in the list's own two
    /// colours ([`rgy_launcher::mark`]): the filled star in the accent for
    /// the file the user starred, the outline in the dim for the one they
    /// did not. A rule about the picture is only checkable by drawing it.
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

    /// The panel's second line is drawn, and the panel grows for it.
    ///
    /// The file's own facts are one dim line under the title: the picture
    /// has ink in the first line under the title where it had none, and
    /// the panel is exactly one line of its own geometry taller than the
    /// same panel with no details.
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
        // The first line under the title, where the details are drawn.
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

    /// A view with a strip of this many tabs and nothing else in it.
    fn view_with_tabs(len: usize) -> View {
        View {
            tabs: (0..len).map(|i| format!("tab{i}")).collect(),
            ..View::default()
        }
    }

    /// A context to measure the strip with, and the fonts it is drawn in.
    fn strip_context() -> (Canvas, Fonts) {
        let canvas = Canvas::new(8, 8).expect("a surface to measure with");
        (canvas, Fonts::new(SCALE_PERCENT))
    }

    /// The strip is drawn when there are two tabs and not when there is
    /// one: one tab is not a choice, and a launcher with a single tab looks
    /// exactly as it always did.
    ///
    /// The picture is the evidence: the active tab carries the accent
    /// underline, and nothing else in a window with no rows is the accent.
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

    /// A window with one tab is the window there has always been: no
    /// strip, and nothing moved down by one.
    #[test]
    fn a_window_with_one_tab_is_the_window_there_has_always_been() {
        assert_eq!(
            model_of(&view_with_tabs(1)),
            model_of(&View::default()),
            "a single tab moves nothing"
        );
        assert_eq!(model_of(&view_with_tabs(0)).tabs, 0);
    }

    /// The strip is above the field, and everything under it moves down by
    /// its height: the field, the line under it, the rows and the window.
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
        // And the strip ends where the field starts: a press on the strip
        // is never a press on the field.
        assert_eq!(strip.tabs_top() + strip.tabs, strip.input_top());
    }

    /// The tab under a point, and `None` where there is no tab.
    ///
    /// The strip is a row of tabs with a gap between them, and a press that
    /// is not on a tab is on nothing: above the strip, below it, between
    /// two tabs, and past the last one.
    #[test]
    fn tab_at_answers_the_tab_under_the_point_and_nothing_else() {
        let view = view_with_tabs(3);
        let (measure, fonts) = strip_context();
        let layout = model_of(&view).scaled(SCALE_PERCENT);
        let rects = tab_rects(measure.dc, &fonts, &view, &layout, SCALE_PERCENT);
        assert_eq!(rects.len(), 3, "three tabs are laid out");

        let at = |x: i32, y: i32| tab_at(measure.dc, &fonts, &view, SCALE_PERCENT, x, y);

        // The middle of each tab is that tab, and the last pixel of it is
        // still that tab.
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

        // Above the strip and below it: nothing.
        let first = rects[0];
        let (x, y) = (first.left + 2, first.top + 2);
        assert_eq!(at(x, first.top - 1), None, "above the strip");
        assert_eq!(at(x, first.top + first.height), None, "below the strip");

        // Between two tabs: nothing. The pixel after a tab's own right
        // edge is in the gap, and the gap is not a tab.
        let gap = first.left + first.width;
        assert!(
            gap < rects[1].left,
            "there is a gap between the tabs: {gap} against {}",
            rects[1].left
        );
        assert_eq!(at(gap, y), None, "between two tabs");

        // Left of the first tab, and past the last one: nothing.
        assert_eq!(at(first.left - 1, y), None, "left of the first tab");
        let last = rects[2];
        assert_eq!(at(last.left + last.width, y), None, "past the last tab");

        drop(measure);
    }

    /// A window with one tab has no strip, so nothing in it is a tab.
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

    /// The `+` is where the layout says it is: at the right end of the
    /// strip, in the strip's own band.
    ///
    /// The geometry owns the box and the picture draws what the geometry
    /// measured: a `+` placed by the labels would be a `+` that moves when
    /// a tab is renamed, and a `+` measured twice — once to draw and once
    /// to hit — is two answers to one question.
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

    /// The `+` is hit only inside its own box, and nowhere else.
    ///
    /// The strip is a row of words with a gap between them and the `+` at
    /// the end of it: a press just left of it, above it, below it or in the
    /// room between it and the last tab is on nothing, and a hit-test that
    /// guessed would open a dialog the user never asked for.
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

        // Between the last tab and the `+`: the tabs end before it does.
        let last = rects[rects.len() - 1];
        assert!(
            last.left + last.width < plus.left,
            "the tabs end before the +: {} against {}",
            last.left + last.width,
            plus.left
        );
        let between = (last.left + last.width + plus.left) / 2;
        assert!(!at(between, y), "between the last tab and the +");

        // And the tabs are still the tabs'.
        for (i, rect) in rects.iter().enumerate() {
            assert_eq!(
                tab_at(measure.dc, &fonts, &view, SCALE_PERCENT, rect.left + 2, y),
                Some(i),
                "tab {i}"
            );
        }
        drop(measure);
    }

    /// A window with one tab has no strip, so it has no `+` to draw and
    /// nothing in it opens the dialog.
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

    /// The `+` moves to the left end when the view says so, and the tabs
    /// start after it.
    ///
    /// The geometry owns both places, so the drawing and the hit-test cannot
    /// disagree: a first tab drawn under the `+` would be a word the user
    /// cannot read and cannot pick, and a box measured to the far edge of
    /// the strip would make every press on a tab open the dialog.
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
        // The whole strip is not the `+`: with the box measured to the far
        // edge, every one of these would open the dialog.
        let right = layout.content_left() as i32 + layout.content_width() as i32;
        for x in plus.left + plus.width..right {
            assert!(!on_plus(x), "({x}, {y}) is not the +");
        }
        drop(measure);
    }

    /// The picture follows the side: the `+` is drawn inside the box the
    /// geometry gave it, and the room between it and the first tab is the
    /// strip's own background.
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

        // And the two sides are two pictures: the strip really moved.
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

    /// The box is the `+`'s own width at the screen's scale: the glyph is
    /// drawn at that scale, and a box measured in model units would be
    /// narrower than the `+` the user sees — a press on the `+`'s right half
    /// would open nothing.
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

    /// The band is at the window's own edges, and it never reaches the strip:
    /// a press on an edge is a resize and never a drag of a tab, and a press
    /// on a tab or on the `+` is never a resize.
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

    /// The dialog that creates a tab is the panel: its rows are the
    /// panel's rows and the row it marks is `new_tab_selected`.
    ///
    /// The dialog is a list like the settings and the help — a label and a
    /// value on a row, over the results — so it is the same drawing and not
    /// a third panel to keep true: the picture of the dialog is the
    /// picture of the settings panel with the same rows.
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
        assert!(
            same_from(0, &picture, &settings, width, height),
            "the dialog is the settings panel's picture"
        );
        // And the marked row is the picture's own fact: the band is there
        // with the mark and nowhere with none.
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

    /// How many pixels of one exact colour a rectangle of the picture has.
    ///
    /// The mark is drawn from fills, and a fill is exact: the picture can
    /// be asked what colour a part of it is, and the answer is the brush's.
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

    /// A list with one starred row and one that is not.
    fn starred_view() -> View {
        View {
            rows: alloc::vec![
                Row::new("C:/a/one.txt".to_string(), 0).with_starred(true),
                Row::new("C:/a/two.txt".to_string(), 0),
            ],
            ..View::default()
        }
    }

    /// The rectangle of the mark of the row at `index`, in device pixels.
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

    /// The mark is on **every** row: the filled star in the theme's accent
    /// on a row the user starred, and the outline in the theme's dim on a
    /// row they did not. A mark that only the starred rows carried would be
    /// a mark nobody can press to make the first star.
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

    /// The mark is drawn in the box the hit-test answers for, and nowhere
    /// else: every pixel of the rectangle is that row's mark, and a pixel
    /// outside it is nobody's — not the name's, not the icon's, not the
    /// folder line's, not the gap's between two rows, not the strip's and
    /// not the actions column's.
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
            // The icon, the name and the folder line of the same row.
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
        // The gap between the two rows: the top of the second row's band is
        // below the first row's mark and above the second's.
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

        // The strip is above the field and the rows are under it: a point
        // on a tab is not a mark.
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

        // The actions column takes the right of the window while the menu
        // has the keyboard, and the mark is inside the results' width: a
        // point in the column is not a mark. Six rows and four actions are
        // what the column needs to have room for itself.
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

    /// A row with no mark drawn has no mark to hit: an empty list has no
    /// rows, and a panel or the preview covers the rows it is drawn over.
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
        // The panel is drawn over the rows: the marks under it are not on
        // the screen, and a press on the panel is not a press on a mark.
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
        // And a window too narrow to hold a mark beside the name draws
        // none, so it has none to hit.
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
}
