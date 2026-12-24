// SPDX-License-Identifier: AGPL-3.0-only

//! FreeType glyph rasterizer loaded at runtime via `dlopen("libfreetype.so.6")` (no link-time dep).

use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_long, c_short, c_uint, c_ulong, c_ushort, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI8, Ordering};

use crate::x::{dlopen, dlsym, getenv, strlen};

/// Primary UI font size in pixels (fits 34 px rows with breathing room).
pub const SIZE: u32 = 13;

/// Secondary line font size in pixels.
pub const SMALL_SIZE: u32 = 11;

/// Regular font search paths in deterministic priority order (DejaVu, Liberation, Noto).
pub fn candidate_paths() -> &'static [&'static str] {
    &[
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/local/share/fonts/dejavu/DejaVuSans.ttf",
        "/usr/local/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    ]
}

/// Script fallback font paths probed lazily when `FT_Get_Char_Index == 0` for non-ASCII chars.
pub fn fallback_candidate_paths() -> &'static [&'static str] {
    &[
        // Pan-Unicode / CJK
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/local/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc",
        // Indic & South Asian
        "/usr/share/fonts/noto/NotoSansDevanagari-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansDevanagari-Regular.ttf",
        "/usr/share/fonts/google-noto/NotoSansDevanagari-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansBengali-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansBengali-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansGurmukhi-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansGurmukhi-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansGujarati-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansGujarati-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansOriya-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansOriya-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansTamil-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansTamil-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansTelugu-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansTelugu-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansKannada-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansKannada-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansMalayalam-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansMalayalam-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansSinhala-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansSinhala-Regular.ttf",
        // Southeast Asian
        "/usr/share/fonts/noto/NotoSansThai-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansThai-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansLao-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansLao-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansKhmer-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansKhmer-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansMyanmar-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansMyanmar-Regular.ttf",
        // Arabic, Hebrew, Ethiopic, Georgian, Armenian
        "/usr/share/fonts/noto/NotoSansArabic-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansHebrew-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansHebrew-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansEthiopic-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansEthiopic-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansGeorgian-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansGeorgian-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansArmenian-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansArmenian-Regular.ttf",
        // Broad fallbacks
        "/usr/share/fonts/gnu-free/FreeSans.ttf",
        "/usr/share/fonts/truetype/freefont/FreeSans.ttf",
        "/usr/share/fonts/unifont/unifont.ttf",
        "/usr/share/fonts/truetype/unifont/unifont.ttf",
    ]
}

/// Bold font search paths (callers fall back to regular fonts if none exist).
pub fn bold_candidate_paths() -> &'static [&'static str] {
    &[
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/dejavu/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
        "/usr/local/share/fonts/dejavu/DejaVuSans-Bold.ttf",
        "/usr/local/share/fonts/TTF/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
        "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
    ]
}

const RGY_FONT: &[u8] = b"RGY_FONT\0";
const RGY_FONT_PATH: &[u8] = b"RGY_FONT_PATH\0";

/// Returns the first non-empty UTF-8 value from `RGY_FONT` or `RGY_FONT_PATH`.
pub fn font_from_env() -> Option<String> {
    for name in [RGY_FONT, RGY_FONT_PATH] {
        // SAFETY: `name` is a NUL-terminated literal, and `getenv` only reads the environment; the bytes are copied out before this returns.
        let raw = unsafe { getenv(name.as_ptr().cast()) };
        if raw.is_null() {
            continue;
        }
        // SAFETY: `getenv` returns a NUL-terminated string owned by libc, and `strlen` says where it ends.
        let len = unsafe { strlen(raw) };
        if len == 0 {
            continue;
        }
        // SAFETY: the pointer and the length name the same string, which lives in libc's environment for as long as nothing rewrites it.
        let bytes = unsafe { core::slice::from_raw_parts(raw.cast::<u8>(), len) };
        if let Ok(text) = core::str::from_utf8(bytes) {
            return Some(String::from(text));
        }
    }
    None
}

struct CachedGlyph {
    coverage: Vec<u8>,
    width: u32,
    height: u32,
    pitch: u32,
    left: i32,
    top: i32,
    advance: i32,
}

/// Owned FreeType library, primary face, lazy script fallbacks, and glyph caches (`!Send`, `!Sync`).
pub struct Font {
    library: *mut c_void,
    face: *mut c_void,
    /// Lazily opened fallback faces sharing `library` for non-ASCII scripts.
    fallbacks: Vec<*mut c_void>,
    fallbacks_loaded: bool,
    size: u32,
    ascii: alloc::boxed::Box<[Option<Option<CachedGlyph>>; 128]>,
    cache: alloc::collections::BTreeMap<char, Option<CachedGlyph>>,
}

/// Rasterised 8-bit coverage bitmap (row-major, stride `pitch`) and whole-pixel bearings/advance.
pub struct Glyph<'a> {
    pub coverage: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub left: i32,
    pub top: i32,
    pub advance: i32,
}

/// Load a bold face from [`bold_candidate_paths`], falling back to [`Font::load`] (`RGY_FONT` applies only on fallback).
pub fn load_bold() -> Option<Font> {
    for path in bold_candidate_paths() {
        if let Some(font) = Font::from_path(path) {
            return Some(font);
        }
    }
    Font::load()
}

impl Font {
    /// Load the first available face at [`SIZE`] (`RGY_FONT`/`RGY_FONT_PATH` first).
    pub fn load() -> Option<Font> {
        Font::load_at(SIZE)
    }

    pub fn load_bold() -> Option<Font> {
        crate::font::load_bold()
    }

    /// Load the small face at [`SMALL_SIZE`].
    pub fn load_small() -> Option<Font> {
        Font::load_small_at(SMALL_SIZE)
    }

    /// Load the first available face at `size` pixels (`RGY_FONT`/`RGY_FONT_PATH` first).
    pub fn load_at(size: u32) -> Option<Font> {
        if size == 0 {
            return None;
        }
        if let Some(font) = font_from_env().and_then(|path| Font::from_path_size(&path, size)) {
            return Some(font);
        }
        for path in candidate_paths() {
            if let Some(font) = Font::from_path_size(path, size) {
                return Some(font);
            }
        }
        None
    }

    /// Load a bold face at `size` pixels, falling back to [`Font::load_at`].
    pub fn load_bold_at(size: u32) -> Option<Font> {
        if size == 0 {
            return None;
        }
        for path in bold_candidate_paths() {
            if let Some(font) = Font::from_path_size(path, size) {
                return Some(font);
            }
        }
        Font::load_at(size)
    }

    /// Load a named font family at `size` pixels if a matching system file exists.
    pub fn load_named_at(family: Option<&str>, size: u32) -> Option<Font> {
        if size == 0 {
            return None;
        }
        let mut norm = alloc::string::String::new();
        if let Some(raw) = family {
            for ch in raw.chars() {
                if ch.is_ascii_alphanumeric() {
                    norm.push(ch.to_ascii_lowercase());
                }
            }
        }
        let paths: &[&str] = match norm.as_str() {
            "jetbrainsmono" => &[
                "/usr/share/fonts/TTF/JetBrainsMono-Regular.ttf",
                "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
                "/usr/local/share/fonts/jetbrains-mono/JetBrainsMono-Regular.ttf",
            ],
            "firacode" => &[
                "/usr/share/fonts/TTF/FiraCode-Regular.ttf",
                "/usr/share/fonts/truetype/firacode/FiraCode-Regular.ttf",
                "/usr/local/share/fonts/firacode/FiraCode-Regular.ttf",
            ],
            "cascadiamono" | "cascadiacode" => &[
                "/usr/share/fonts/TTF/CascadiaMono.ttf",
                "/usr/share/fonts/truetype/cascadia-code/CascadiaMono.ttf",
            ],
            "sourcecodepro" => &[
                "/usr/share/fonts/adobe-source-code-pro/SourceCodePro-Regular.otf",
                "/usr/share/fonts/TTF/SourceCodePro-Regular.ttf",
                "/usr/share/fonts/truetype/source-code-pro/SourceCodePro-Regular.ttf",
            ],
            "dejavusansmono" => &[
                "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
                "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
                "/usr/share/fonts/dejavu/DejaVuSansMono.ttf",
                "/usr/local/share/fonts/dejavu/DejaVuSansMono.ttf",
            ],
            "liberationmono" | "couriernew" | "consolas" => &[
                "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
                "/usr/share/fonts/liberation/LiberationMono-Regular.ttf",
                "/usr/share/fonts/TTF/LiberationMono-Regular.ttf",
            ],
            "notosansmono" => &[
                "/usr/share/fonts/noto/NotoSansMono-Regular.ttf",
                "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf",
            ],
            "hack" => &[
                "/usr/share/fonts/TTF/Hack-Regular.ttf",
                "/usr/share/fonts/truetype/hack/Hack-Regular.ttf",
            ],
            "iosevka" => &[
                "/usr/share/fonts/TTF/Iosevka-Regular.ttf",
                "/usr/share/fonts/truetype/iosevka/Iosevka-Regular.ttf",
            ],
            "ubuntumono" => &[
                "/usr/share/fonts/truetype/ubuntu/UbuntuMono-R.ttf",
                "/usr/share/fonts/TTF/UbuntuMono-R.ttf",
            ],
            _ => return Font::load_at(size),
        };
        for path in paths {
            if let Some(font) = Font::from_path_size(path, size) {
                return Some(font);
            }
        }
        Font::load_at(size)
    }

    /// Load the small face at `size` pixels (regular first, then bold).
    pub fn load_small_at(size: u32) -> Option<Font> {
        Font::load_at(size).or_else(|| Font::load_bold_at(size))
    }

    /// Open `path` at [`SIZE`], returning `None` if unavailable or struct guards fail.
    pub fn from_path(path: &str) -> Option<Font> {
        Font::from_path_size(path, SIZE)
    }

    /// Open `path` at `size` pixels and validate face/glyph-slot ABI offsets via probe load.
    pub fn from_path_size(path: &str, size: u32) -> Option<Font> {
        if size == 0 {
            return None;
        }
        let file = c_path(path)?;

        let mut library: *mut c_void = ptr::null_mut();
        // SAFETY: `library` is a local out-parameter, which is what FT_Init_FreeType takes.
        let error = unsafe { FT_Init_FreeType(&mut library) };
        if error != 0 || library.is_null() {
            return None;
        }

        let mut face: *mut c_void = ptr::null_mut();
        // SAFETY: the library is live, `file` is a NUL-terminated path that outlives the call, and `face` is the out-parameter FT_New_Face fills.
        let error = unsafe { FT_New_Face(library, file.as_ptr().cast(), 0, &mut face) };
        if error != 0 || face.is_null() {
            // SAFETY: the library is live, and no face came out of it to give back.
            unsafe {
                FT_Done_FreeType(library);
            }
            return None;
        }

        // SAFETY: `face` is a live face, which is what the guard reads.
        if !unsafe { face_is_a_font(face) } {
            // SAFETY: both handles are live and are given back here, once.
            unsafe {
                FT_Done_Face(face);
                FT_Done_FreeType(library);
            }
            return None;
        }

        // Prefer Unicode charmap; failure is non-fatal (single-charmap faces may already default to it).
        let _ = unsafe { FT_Select_Charmap(face, UNICODE) };

        // SAFETY: `face` is live and has no pixel size yet.
        let error = unsafe { FT_Set_Pixel_Sizes(face, 0, size) };
        if error != 0 {
            // SAFETY: both handles are live and are given back here, once.
            unsafe {
                FT_Done_Face(face);
                FT_Done_FreeType(library);
            }
            return None;
        }

        // SAFETY: the face is live, its charmap is chosen and its pixel size is set, which is what the probe needs.
        if !unsafe { glyph_slot_is_a_font(face) } {
            // SAFETY: both handles are live and are given back here, once.
            unsafe {
                FT_Done_Face(face);
                FT_Done_FreeType(library);
            }
            return None;
        }

        Some(Font {
            library,
            face,
            fallbacks: Vec::new(),
            fallbacks_loaded: false,
            size,
            ascii: alloc::boxed::Box::new([const { None }; 128]),
            cache: alloc::collections::BTreeMap::new(),
        })
    }

    pub fn size(&self) -> u32 {
        self.size
    }

    /// Rasterise (and cache) `ch`. Spaces return `Some` with empty coverage and real `advance`.
    pub fn glyph(&mut self, ch: char) -> Option<Glyph<'_>> {
        let idx = ch as usize;
        if idx < 128 {
            if self.ascii[idx].is_none() {
                self.ascii[idx] = Some(self.load_glyph_uncached(ch));
            }
            return self.ascii[idx]
                .as_ref()
                .and_then(|opt| opt.as_ref())
                .map(|c| Glyph {
                    coverage: &c.coverage,
                    width: c.width,
                    height: c.height,
                    pitch: c.pitch,
                    left: c.left,
                    top: c.top,
                    advance: c.advance,
                });
        }
        if !self.cache.contains_key(&ch) {
            if self.cache.len() >= 4096 {
                self.cache.clear();
            }
            let loaded = self.load_glyph_uncached(ch);
            self.cache.insert(ch, loaded);
        }
        self.cache
            .get(&ch)
            .and_then(|opt| opt.as_ref())
            .map(|c| Glyph {
                coverage: &c.coverage,
                width: c.width,
                height: c.height,
                pitch: c.pitch,
                left: c.left,
                top: c.top,
                advance: c.advance,
            })
    }

    fn ensure_fallbacks(&mut self) {
        if self.fallbacks_loaded {
            return;
        }
        self.fallbacks_loaded = true;
        for path in fallback_candidate_paths() {
            let Some(file) = c_path(path) else {
                continue;
            };
            let mut fb: *mut c_void = ptr::null_mut();
            // SAFETY: `self.library` is live and `file` is NUL-terminated.
            let err = unsafe { FT_New_Face(self.library, file.as_ptr().cast(), 0, &mut fb) };
            if err != 0 || fb.is_null() {
                continue;
            }
            // SAFETY: `fb` is a live face owned here until pushed or freed.
            if !unsafe { face_is_a_font(fb) } {
                unsafe {
                    FT_Done_Face(fb);
                }
                continue;
            }
            // SAFETY: `fb` is live.
            let _ = unsafe { FT_Select_Charmap(fb, UNICODE) };
            // SAFETY: `fb` is live and `self.size > 0`.
            if unsafe { FT_Set_Pixel_Sizes(fb, 0, self.size) } != 0 {
                unsafe {
                    FT_Done_Face(fb);
                }
                continue;
            }
            self.fallbacks.push(fb);
        }
    }

    fn face_for_char(&mut self, ch: char) -> *mut c_void {
        if ch.is_ascii() {
            return self.face;
        }
        // SAFETY: `self.face` is live.
        if unsafe { FT_Get_Char_Index(self.face, ch as c_ulong) } != 0 {
            return self.face;
        }
        self.ensure_fallbacks();
        for &fb in &self.fallbacks {
            // SAFETY: every fallback face in `self.fallbacks` is live.
            if unsafe { FT_Get_Char_Index(fb, ch as c_ulong) } != 0 {
                return fb;
            }
        }
        self.face
    }

    fn load_glyph_uncached(&mut self, ch: char) -> Option<CachedGlyph> {
        let active_face = self.face_for_char(ch);
        // SAFETY: `active_face` is live (`self.face` or a validated fallback), and `ch as c_ulong` is the character's Unicode code point.
        let error = unsafe { FT_Load_Char(active_face, ch as c_ulong, FT_LOAD_RENDER) };
        if error != 0 {
            return None;
        }
        // SAFETY: `active_face` is live and the load above just filled its slot.
        let slot = unsafe { slot_fields(active_face) }?;
        // `slot_fields` bounds both numbers, so the product cannot wrap.
        let len = (slot.rows as usize).saturating_mul(slot.stride as usize);
        let coverage: Vec<u8> = if len == 0 {
            Vec::new()
        } else {
            // SAFETY: the slot's bitmap owns `len` bytes and FreeType keeps it alive until the next FT_Load_Char on this face.
            unsafe { core::slice::from_raw_parts(slot.buffer.cast::<u8>(), len) }.to_vec()
        };
        Some(CachedGlyph {
            coverage,
            width: slot.width,
            height: slot.rows,
            pitch: slot.stride,
            left: slot.left,
            top: slot.top,
            advance: slot.advance,
        })
    }

    /// Total pen advance of `s` in whole pixels (missing glyphs use `size / 2`).
    pub fn measure(&mut self, s: &str) -> i32 {
        let mut total: i32 = 0;
        for ch in s.chars() {
            total = total.saturating_add(self.advance_of(ch));
        }
        total
    }

    /// Pen advance of `ch` in whole pixels (`size / 2` if missing).
    pub fn advance_of(&mut self, ch: char) -> i32 {
        let mut advance = (self.size / 2) as i32;
        if let Some(glyph) = self.glyph(ch) {
            advance = glyph.advance;
        }
        advance
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        // SAFETY: both handles belong to this font, are live, and are given back exactly once, because `Drop` runs once.
        unsafe {
            for fb in self.fallbacks.drain(..) {
                if !fb.is_null() {
                    FT_Done_Face(fb);
                }
            }
            if !self.face.is_null() {
                FT_Done_Face(self.face);
            }
            if !self.library.is_null() {
                FT_Done_FreeType(self.library);
            }
        }
    }
}

/// Returns a NUL-terminated copy of `path`, rejecting interior NULs so libc cannot truncate it.
fn c_path(path: &str) -> Option<Vec<u8>> {
    if path.as_bytes().contains(&0) {
        return None;
    }
    let mut bytes = Vec::with_capacity(path.len() + 1);
    bytes.extend_from_slice(path.as_bytes());
    bytes.push(0);
    Some(bytes)
}

// Runtime-resolved FreeType symbols (avoids requiring the `libfreetype.so` dev symlink on CI/cross builds).

const FREETYPE: &[u8] = b"libfreetype.so.6\0";
/// `RTLD_LAZY` (`RTLD_LOCAL` is 0 on Linux).
const RTLD_LAZY: c_int = 1;
const FT_COUNT: usize = 8;
/// Nonzero `FT_Error` returned when the library or symbol is absent.
const ABSENT: c_int = 1;

#[rustfmt::skip]
const FT_SYMBOLS: [&[u8]; FT_COUNT] = [
    b"FT_Init_FreeType\0", // 0
    b"FT_New_Face\0", // 1
    b"FT_Set_Pixel_Sizes\0", // 2
    b"FT_Load_Char\0", // 3
    b"FT_Select_Charmap\0", // 4
    b"FT_Done_Face\0", // 5
    b"FT_Done_FreeType\0", // 6
    b"FT_Get_Char_Index\0", // 7
];

const FT: usize = FT_SYMBOLS.len();
const _: () = assert!(FT_SYMBOLS.len() == FT_COUNT);

// `STATE` gates single-writer init of `FT_PTRS` (`0 -> 2 -> 1/-1`) for `no_std`.
static mut FT_PTRS: [*mut c_void; FT] = [ptr::null_mut(); FT];
/// Load state: 0 = not tried, 2 = loading, 1 = ready, -1 = failed.
static STATE: AtomicI8 = AtomicI8::new(0);

fn ensure_loaded() {
    let state = STATE.load(Ordering::Acquire);
    if state == 1 || state == -1 {
        return;
    }
    if STATE
        .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        while STATE.load(Ordering::Acquire) == 2 {
            core::hint::spin_loop();
        }
        return;
    }
    let ok = unsafe { load_all() };
    STATE.store(if ok { 1 } else { -1 }, Ordering::Release);
}

/// `dlopen` the runtime soname and resolve every symbol into `FT_PTRS`.
unsafe fn load_all() -> bool {
    // SAFETY: `FREETYPE` and every `FT_SYMBOLS` entry are NUL-terminated C strings, and `handle` is a live library handle for the whole loop.
    unsafe {
        let handle = dlopen(FREETYPE.as_ptr().cast(), RTLD_LAZY);
        if handle.is_null() {
            return false;
        }
        for (i, name) in FT_SYMBOLS.iter().enumerate() {
            FT_PTRS[i] = dlsym(handle, name.as_ptr().cast());
            if FT_PTRS[i].is_null() {
                // Intentionally keep the handle loaded so callers never jump into unloaded code.
                return false;
            }
        }
    }
    // Deliberately never `dlclose`; pointers stay valid for the process lifetime.
    true
}

fn sym(i: usize) -> *mut c_void {
    ensure_loaded();
    if STATE.load(Ordering::Acquire) != 1 {
        return ptr::null_mut();
    }
    // SAFETY: `STATE == 1` means every `FT_PTRS` slot was filled by `load_all`.
    unsafe { FT_PTRS[i] }
}

const _: () = assert!(core::mem::size_of::<*mut c_void>() == core::mem::size_of::<usize>());

macro_rules! ftfn {
    ($idx:expr, $name:ident ( $($a:ident : $t:ty),* )) => {
        #[allow(non_snake_case, clippy::too_many_arguments)]
        #[doc = concat!(
            "The FreeType `", stringify!($name), "` call, resolved at runtime.\n\n",
            "# Safety\n\n",
            "The arguments must satisfy FreeType's own contract for `",
            stringify!($name),
            "`, and every pointer argument must name a live object; call it ",
            "on the thread that owns the face. Returns a nonzero `FT_Error` ",
            "when no FreeType library is present, so a caller that tests for ",
            "zero falls back to the built-in bitmap font.",
        )]
        unsafe fn $name($($a: $t),*) -> c_int {
            const _: () = assert!(($idx as usize) < FT);
            let p = sym($idx);
            if p.is_null() {
                return ABSENT;
            }
            // SAFETY: `p` came from `dlsym` for exactly this symbol, and the function-pointer type below was declared by hand against FreeType's header; a data and a
            unsafe {
                let f: unsafe extern "C" fn($($t),*) -> c_int =
                    core::mem::transmute::<*mut c_void, unsafe extern "C" fn($($t),*) -> c_int>(p);
                f($($a),*)
            }
        }
    };
}

// Signatures match FreeType's C ABI; `#[rustfmt::skip]` keeps calls on one line across rustfmt versions.
#[rustfmt::skip]
ftfn!(0, FT_Init_FreeType(library: *mut *mut c_void));
#[rustfmt::skip]
ftfn!(1, FT_New_Face(library: *mut c_void, path: *const c_char, face_index: c_long, face: *mut *mut c_void));
#[rustfmt::skip]
ftfn!(2, FT_Set_Pixel_Sizes(face: *mut c_void, pixel_width: c_uint, pixel_height: c_uint));
#[rustfmt::skip]
ftfn!(3, FT_Load_Char(face: *mut c_void, char_code: c_ulong, load_flags: c_int));
#[rustfmt::skip]
ftfn!(4, FT_Select_Charmap(face: *mut c_void, encoding: c_ulong));
#[rustfmt::skip]
ftfn!(5, FT_Done_Face(face: *mut c_void));
#[rustfmt::skip]
ftfn!(6, FT_Done_FreeType(library: *mut c_void));

/// The FreeType `FT_Get_Char_Index` call, resolved at runtime (`0` means missing glyph).
#[allow(non_snake_case)]
unsafe fn FT_Get_Char_Index(face: *mut c_void, charcode: c_ulong) -> c_uint {
    let p = sym(7);
    if p.is_null() {
        return 0;
    }
    // SAFETY: `p` came from `dlsym` for `FT_Get_Char_Index`, matching FreeType's C signature.
    unsafe {
        let f: unsafe extern "C" fn(*mut c_void, c_ulong) -> c_uint = core::mem::transmute::<
            *mut c_void,
            unsafe extern "C" fn(*mut c_void, c_ulong) -> c_uint,
        >(p);
        f(face, charcode)
    }
}

// --- the ABI, by offset ------------------------------------------------------

/// LP64 byte offsets into `FT_FaceRec` and `FT_GlyphSlotRec`.
mod rec {
    pub(super) const NUM_FACES: usize = 0;
    pub(super) const NUM_GLYPHS: usize = 32;
    pub(super) const FAMILY_NAME: usize = 40;
    pub(super) const UNITS_PER_EM: usize = 136;
    pub(super) const ASCENDER: usize = 138;
    pub(super) const DESCENDER: usize = 140;
    pub(super) const GLYPH_SLOT: usize = 152;

    pub(super) const ADVANCE_X: usize = 128; // 26.6 fixed point
    pub(super) const ROWS: usize = 152;
    pub(super) const WIDTH: usize = 156;
    pub(super) const PITCH: usize = 160; // negative for bottom-up
    pub(super) const BUFFER: usize = 168;
    pub(super) const BITMAP_LEFT: usize = 192;
    pub(super) const BITMAP_TOP: usize = 196;
}

/// `FT_LOAD_RENDER` (rasterise 8-bit gray bitmap alongside metrics).
const FT_LOAD_RENDER: c_int = 4;

/// `FT_ENCODING_UNICODE` (`'unic'`).
const UNICODE: c_ulong = 0x756e_6963;

/// Sanity bounds against reading misaligned pointers as glyph dimensions or stride.
const MAX_SIDE: u32 = 96;
const MAX_STRIDE: u32 = 512;

struct Slot {
    rows: u32,
    width: u32,
    stride: u32,
    buffer: *mut c_void,
    left: i32,
    top: i32,
    advance: i32,
}

/// Read and sanity-check `face->glyph` fields.
unsafe fn slot_fields(face: *const c_void) -> Option<Slot> {
    // SAFETY: the face is live, and the caller has just filled its slot.
    let slot = unsafe { read_at::<*mut c_void>(face, rec::GLYPH_SLOT) };
    if slot.is_null() {
        return None;
    }
    // SAFETY: `slot` is the face's own live glyph slot.
    let rows = unsafe { read_at::<c_uint>(slot, rec::ROWS) };
    // SAFETY: as above.
    let width = unsafe { read_at::<c_uint>(slot, rec::WIDTH) };
    // SAFETY: as above.
    let pitch = unsafe { read_at::<c_int>(slot, rec::PITCH) };

    if rows > MAX_SIDE || width > MAX_SIDE {
        return None;
    }
    let stride = pitch.unsigned_abs();
    if stride > MAX_STRIDE {
        return None;
    }
    if width > 0 && stride < width {
        return None;
    }

    // SAFETY: `slot` is live, and the three fields below are its own.
    let buffer = unsafe { read_at::<*mut c_void>(slot, rec::BUFFER) };
    // SAFETY: as above.
    let left = unsafe { read_at::<c_int>(slot, rec::BITMAP_LEFT) };
    // SAFETY: as above.
    let top = unsafe { read_at::<c_int>(slot, rec::BITMAP_TOP) };
    // SAFETY: as above.
    let advance = unsafe { read_at::<c_long>(slot, rec::ADVANCE_X) };

    if rows > 0 && buffer.is_null() {
        return None;
    }
    if left.unsigned_abs() > MAX_SIDE || top.unsigned_abs() > MAX_SIDE {
        return None;
    }

    Some(Slot {
        rows,
        width,
        stride,
        buffer,
        left,
        top,
        advance: pixels(advance),
    })
}

/// Sanity-check `FT_FaceRec` fields to catch LP64 offset drift at load time.
unsafe fn face_is_a_font(face: *const c_void) -> bool {
    // SAFETY: the caller guarantees a live FT_FaceRec, so every offset below names a field of it.
    unsafe {
        let num_faces = read_at::<c_long>(face, rec::NUM_FACES);
        let num_glyphs = read_at::<c_long>(face, rec::NUM_GLYPHS);
        let family = read_at::<*mut c_void>(face, rec::FAMILY_NAME);
        let units_per_em = read_at::<c_ushort>(face, rec::UNITS_PER_EM);
        let ascender = read_at::<c_short>(face, rec::ASCENDER);
        let descender = read_at::<c_short>(face, rec::DESCENDER);
        let slot = read_at::<*mut c_void>(face, rec::GLYPH_SLOT);
        num_faces >= 1
            && num_glyphs > 0
            && (16..=8192).contains(&units_per_em)
            && ascender > 0
            && descender < 0
            && !family.is_null()
            && !slot.is_null()
    }
}

/// Probe-load `'A'` through [`slot_fields`] to verify glyph-slot ABI offsets at load time.
unsafe fn glyph_slot_is_a_font(face: *mut c_void) -> bool {
    // SAFETY: the face is live, and `A` is a code point FreeType can map.
    let error = unsafe { FT_Load_Char(face, b'A' as c_ulong, FT_LOAD_RENDER) };
    if error != 0 {
        return false;
    }
    // SAFETY: the load above filled the face's slot.
    let slot = unsafe { slot_fields(face) };
    slot.is_some_and(|slot| slot.width > 0 && slot.rows > 0 && slot.advance > 0)
}

/// Convert 26.6 fixed-point `FT_Pos` to rounded whole pixels.
fn pixels(fixed: c_long) -> i32 {
    ((fixed + 32) >> 6) as i32
}

/// Unaligned read of a `T` field at `base + offset`.
unsafe fn read_at<T: Copy>(base: *const c_void, offset: usize) -> T {
    // SAFETY: the caller guarantees the field lies inside the object; the read is unaligned, so only the extent of the object matters.
    unsafe { ptr::read_unaligned(base.cast::<u8>().add(offset).cast::<T>()) }
}

// --- tests -------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_candidate_list_starts_with_dejavu() {
        let first = candidate_paths()[0];
        assert!(first.contains("DejaVuSans"), "{first}");
        assert!(bold_candidate_paths()[0].contains("DejaVuSans-Bold"));
    }

    #[test]
    fn every_candidate_is_an_absolute_ttf_path() {
        for path in candidate_paths().iter().chain(bold_candidate_paths()) {
            assert!(path.starts_with('/'), "{path} is not absolute");
            assert!(path.contains('/'), "{path} has no separator");
            assert!(path.ends_with(".ttf"), "{path} is not a TrueType file");
        }
    }

    #[test]
    fn the_search_lists_linux_and_freebsd_locations() {
        let paths = candidate_paths();
        assert!(paths.iter().any(|p| p.starts_with("/usr/share/fonts/")));
        assert!(
            paths
                .iter()
                .any(|p| p.starts_with("/usr/local/share/fonts/"))
        );
        let bold = bold_candidate_paths();
        assert!(bold.iter().any(|p| p.starts_with("/usr/share/fonts/")));
        assert!(
            bold.iter()
                .any(|p| p.starts_with("/usr/local/share/fonts/"))
        );
    }

    #[test]
    fn the_offsets_are_ordered_like_the_structs() {
        let face = [
            rec::NUM_FACES,
            rec::NUM_GLYPHS,
            rec::FAMILY_NAME,
            rec::UNITS_PER_EM,
            rec::ASCENDER,
            rec::DESCENDER,
            rec::GLYPH_SLOT,
        ];
        for pair in face.windows(2) {
            assert!(pair[0] < pair[1], "the face offsets must climb");
        }
        let slot = [
            rec::ADVANCE_X,
            rec::ROWS,
            rec::WIDTH,
            rec::PITCH,
            rec::BUFFER,
            rec::BITMAP_LEFT,
            rec::BITMAP_TOP,
        ];
        for pair in slot.windows(2) {
            assert!(pair[0] < pair[1], "the slot offsets must climb");
        }
        let rows = rec::ROWS;
        assert_eq!(rows % 8, 0, "the bitmap must be pointer-aligned");
    }

    #[test]
    fn a_path_is_a_c_string_or_nothing() {
        let good = c_path("/usr/share/fonts/TTF/DejaVuSans.ttf");
        assert_eq!(good.as_deref().and_then(|b| b.last().copied()), Some(0));
        assert!(c_path("bad\0path.ttf").is_none());
    }

    #[test]
    fn the_ft_symbols_are_nul_terminated_and_distinct() {
        assert_eq!(FT_SYMBOLS.len(), FT_COUNT);
        for name in FT_SYMBOLS {
            assert_eq!(name.last(), Some(&0), "a symbol name needs its NUL");
        }
        for (i, name) in FT_SYMBOLS.iter().enumerate() {
            for other in FT_SYMBOLS.iter().skip(i + 1) {
                assert_ne!(name, other, "duplicate symbol at {i}");
            }
        }
    }
}
