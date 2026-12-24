// SPDX-License-Identifier: AGPL-3.0-only

//! Runtime-loaded `libxkbcommon.so.0` wrapper for Wayland keymap translation.
//!
//! Loaded dynamically via `dlopen` (matching [`crate::font`]) so there is zero
//! link-time dependency. Translates evdev scancodes (`keycode + 8` per XKB)
//! into X11 keysyms and UTF-8 text fed directly into [`crate::decode::key_of`].

use alloc::string::String;
use core::ffi::{c_char, c_int, c_uint, c_void};

use crate::keys;
use crate::x::{dlclose, dlopen, dlsym, getenv};

const RTLD_LAZY: c_int = 1;
const XKB_KEYMAP_FORMAT_TEXT_V1: c_int = 1;

#[cfg(test)]
const XKB_COMPOSE_NOTHING: c_int = 0;
const XKB_COMPOSE_COMPOSING: c_int = 1;
const XKB_COMPOSE_COMPOSED: c_int = 2;
const XKB_COMPOSE_CANCELLED: c_int = 3;

type ContextNewFn = unsafe extern "C" fn(c_int) -> *mut c_void;
type ContextUnrefFn = unsafe extern "C" fn(*mut c_void);
type KeymapFromStringFn =
    unsafe extern "C" fn(*mut c_void, *const c_char, c_int, c_int) -> *mut c_void;
type KeymapUnrefFn = unsafe extern "C" fn(*mut c_void);
type StateNewFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type StateUnrefFn = unsafe extern "C" fn(*mut c_void);
type StateUpdateMaskFn = unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32, u32, u32) -> c_int;
type StateKeyGetOneSymFn = unsafe extern "C" fn(*mut c_void, u32) -> u32;
type StateKeyGetUtf8Fn = unsafe extern "C" fn(*mut c_void, u32, *mut c_char, usize) -> c_int;
type StateModNameIsActiveFn = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int;

type ComposeTableNewFn = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> *mut c_void;
type ComposeTableUnrefFn = unsafe extern "C" fn(*mut c_void);
type ComposeStateNewFn = unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void;
type ComposeStateUnrefFn = unsafe extern "C" fn(*mut c_void);
type ComposeStateFeedFn = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
type ComposeStateGetStatusFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type ComposeStateGetOneSymFn = unsafe extern "C" fn(*mut c_void) -> u32;
type ComposeStateGetUtf8Fn = unsafe extern "C" fn(*mut c_void, *mut c_char, usize) -> c_int;
type ComposeStateResetFn = unsafe extern "C" fn(*mut c_void);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComposeAction {
    PassThrough,
    Swallow,
    EmitComposed,
    ResetAndSwallow,
}

fn compose_action(status: c_int) -> ComposeAction {
    match status {
        XKB_COMPOSE_COMPOSING => ComposeAction::Swallow,
        XKB_COMPOSE_COMPOSED => ComposeAction::EmitComposed,
        XKB_COMPOSE_CANCELLED => ComposeAction::ResetAndSwallow,
        _ => ComposeAction::PassThrough,
    }
}

struct Compose {
    table: *mut c_void,
    state: *mut c_void,
    table_unref: ComposeTableUnrefFn,
    state_unref: ComposeStateUnrefFn,
    feed: ComposeStateFeedFn,
    status: ComposeStateGetStatusFn,
    get_sym: ComposeStateGetOneSymFn,
    get_utf8: ComposeStateGetUtf8Fn,
    reset: ComposeStateResetFn,
}

impl Compose {
    unsafe fn load(lib: *mut c_void, ctx: *mut c_void) -> Option<Self> {
        macro_rules! opt_sym {
            ($name:literal, $ty:ty) => {{
                let p = unsafe { dlsym(lib, $name.as_ptr()) };
                if p.is_null() {
                    return None;
                }
                unsafe { core::mem::transmute::<*mut c_void, $ty>(p) }
            }};
        }
        let table_new = opt_sym!(c"xkb_compose_table_new_from_locale", ComposeTableNewFn);
        let table_unref = opt_sym!(c"xkb_compose_table_unref", ComposeTableUnrefFn);
        let state_new = opt_sym!(c"xkb_compose_state_new", ComposeStateNewFn);
        let state_unref = opt_sym!(c"xkb_compose_state_unref", ComposeStateUnrefFn);
        let feed = opt_sym!(c"xkb_compose_state_feed", ComposeStateFeedFn);
        let status = opt_sym!(c"xkb_compose_state_get_status", ComposeStateGetStatusFn);
        let get_sym = opt_sym!(c"xkb_compose_state_get_one_sym", ComposeStateGetOneSymFn);
        let get_utf8 = opt_sym!(c"xkb_compose_state_get_utf8", ComposeStateGetUtf8Fn);
        let reset = opt_sym!(c"xkb_compose_state_reset", ComposeStateResetFn);

        let env_locale = |var: &core::ffi::CStr| -> *const c_char {
            let p = unsafe { getenv(var.as_ptr()) };
            if !p.is_null() && unsafe { *p } != 0 {
                p.cast_const()
            } else {
                core::ptr::null()
            }
        };
        let candidates = [
            env_locale(c"LC_ALL"),
            env_locale(c"LC_CTYPE"),
            env_locale(c"LANG"),
            c"en_US.UTF-8".as_ptr(),
            c"C.UTF-8".as_ptr(),
            c"C".as_ptr(),
        ];
        let mut table = core::ptr::null_mut();
        for loc in candidates {
            if loc.is_null() {
                continue;
            }
            table = unsafe { table_new(ctx, loc, 0) };
            if !table.is_null() {
                break;
            }
        }
        if table.is_null() {
            return None;
        }
        let state = unsafe { state_new(table, 0) };
        if state.is_null() {
            unsafe { table_unref(table) };
            return None;
        }
        Some(Self {
            table,
            state,
            table_unref,
            state_unref,
            feed,
            status,
            get_sym,
            get_utf8,
            reset,
        })
    }
}

impl Drop for Compose {
    fn drop(&mut self) {
        unsafe {
            (self.state_unref)(self.state);
            (self.table_unref)(self.table);
        }
    }
}

const XKB_STATE_MODS_EFFECTIVE: c_int = 8;

pub struct Xkb {
    lib: *mut c_void,
    ctx: *mut c_void,
    keymap: *mut c_void,
    state: *mut c_void,
    compose: Option<Compose>,
    ctx_unref: ContextUnrefFn,
    keymap_from_str: KeymapFromStringFn,
    keymap_unref: KeymapUnrefFn,
    state_new: StateNewFn,
    state_unref: StateUnrefFn,
    state_update_mask: StateUpdateMaskFn,
    state_get_sym: StateKeyGetOneSymFn,
    state_get_utf8: StateKeyGetUtf8Fn,
    state_mod_active: StateModNameIsActiveFn,
}

impl Xkb {
    pub fn load() -> Option<Xkb> {
        unsafe {
            let lib = dlopen(c"libxkbcommon.so.0".as_ptr(), RTLD_LAZY);
            if lib.is_null() {
                return None;
            }
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let p = dlsym(lib, $name.as_ptr());
                    if p.is_null() {
                        dlclose(lib);
                        return None;
                    }
                    core::mem::transmute::<*mut c_void, $ty>(p)
                }};
            }
            let ctx_new = sym!(c"xkb_context_new", ContextNewFn);
            let ctx_unref = sym!(c"xkb_context_unref", ContextUnrefFn);
            let keymap_from_str = sym!(c"xkb_keymap_new_from_string", KeymapFromStringFn);
            let keymap_unref = sym!(c"xkb_keymap_unref", KeymapUnrefFn);
            let state_new = sym!(c"xkb_state_new", StateNewFn);
            let state_unref = sym!(c"xkb_state_unref", StateUnrefFn);
            let state_update_mask = sym!(c"xkb_state_update_mask", StateUpdateMaskFn);
            let state_get_sym = sym!(c"xkb_state_key_get_one_sym", StateKeyGetOneSymFn);
            let state_get_utf8 = sym!(c"xkb_state_key_get_utf8", StateKeyGetUtf8Fn);
            let state_mod_active = sym!(c"xkb_state_mod_name_is_active", StateModNameIsActiveFn);
            let ctx = ctx_new(0);
            if ctx.is_null() {
                dlclose(lib);
                return None;
            }
            let compose = Compose::load(lib, ctx);
            Some(Xkb {
                lib,
                ctx,
                keymap: core::ptr::null_mut(),
                state: core::ptr::null_mut(),
                compose,
                ctx_unref,
                keymap_from_str,
                keymap_unref,
                state_new,
                state_unref,
                state_update_mask,
                state_get_sym,
                state_get_utf8,
                state_mod_active,
            })
        }
    }

    pub fn set_keymap_nul(&mut self, data: *const c_char) {
        unsafe {
            let map = (self.keymap_from_str)(self.ctx, data, XKB_KEYMAP_FORMAT_TEXT_V1, 0);
            if map.is_null() {
                return;
            }
            let st = (self.state_new)(map);
            if st.is_null() {
                (self.keymap_unref)(map);
                return;
            }
            if !self.state.is_null() {
                (self.state_unref)(self.state);
            }
            if !self.keymap.is_null() {
                (self.keymap_unref)(self.keymap);
            }
            self.keymap = map;
            self.state = st;
        }
    }

    pub fn update_modifiers(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        if self.state.is_null() {
            return;
        }
        unsafe {
            let _ = (self.state_update_mask)(self.state, depressed, latched, locked, 0, 0, group);
        }
    }

    pub fn reset_compose(&mut self) {
        if let Some(c) = self.compose.as_ref() {
            unsafe { (c.reset)(c.state) };
        }
    }

    /// Translate an evdev keycode (Wayland sends raw evdev; XKB adds 8).
    /// Feeds dead keys through `xkb_compose` so layouts like `br(abnt2)` and
    /// `us(alt-intl)` compose accented characters (`ã`, `é`, `ç`).
    /// Returns `(keysym, x11_modifier_mask, utf8)`.
    pub fn translate(&mut self, evdev_key: u32) -> Option<(u64, c_uint, String)> {
        if self.state.is_null() {
            return None;
        }
        let xkb_code = evdev_key.saturating_add(8);
        unsafe {
            let sym = (self.state_get_sym)(self.state, xkb_code);
            let mut mask: c_uint = 0;
            if (self.state_mod_active)(self.state, c"Shift".as_ptr(), XKB_STATE_MODS_EFFECTIVE) > 0
            {
                mask |= keys::ShiftMask;
            }
            if (self.state_mod_active)(self.state, c"Control".as_ptr(), XKB_STATE_MODS_EFFECTIVE)
                > 0
            {
                mask |= keys::ControlMask;
            }
            if (self.state_mod_active)(self.state, c"Mod1".as_ptr(), XKB_STATE_MODS_EFFECTIVE) > 0 {
                mask |= keys::Mod1Mask;
            }
            if (self.state_mod_active)(self.state, c"Mod4".as_ptr(), XKB_STATE_MODS_EFFECTIVE) > 0 {
                mask |= keys::Mod4Mask;
            }
            let shortcut_mods = (mask & (keys::ControlMask | keys::Mod1Mask | keys::Mod4Mask)) != 0;
            if shortcut_mods {
                if let Some(c) = self.compose.as_ref() {
                    (c.reset)(c.state);
                }
            } else if let Some(c) = self.compose.as_ref() {
                let _ = (c.feed)(c.state, sym);
                match compose_action((c.status)(c.state)) {
                    ComposeAction::Swallow => return None,
                    ComposeAction::ResetAndSwallow => {
                        (c.reset)(c.state);
                        return None;
                    }
                    ComposeAction::EmitComposed => {
                        let composed_sym = (c.get_sym)(c.state);
                        let mut cbuf = [0u8; 32];
                        let cn =
                            (c.get_utf8)(c.state, cbuf.as_mut_ptr().cast::<c_char>(), cbuf.len());
                        (c.reset)(c.state);
                        let text = if cn > 0 {
                            let len = (cn as usize).min(cbuf.len() - 1);
                            String::from_utf8_lossy(&cbuf[..len]).into_owned()
                        } else {
                            String::new()
                        };
                        let out_sym = if composed_sym != 0 { composed_sym } else { sym };
                        return Some((u64::from(out_sym), mask, text));
                    }
                    ComposeAction::PassThrough => {}
                }
            }
            let mut buf = [0u8; 32];
            let n = (self.state_get_utf8)(
                self.state,
                xkb_code,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len(),
            );
            let text = if n > 0 {
                let len = (n as usize).min(buf.len() - 1);
                String::from_utf8_lossy(&buf[..len]).into_owned()
            } else {
                String::new()
            };
            Some((u64::from(sym), mask, text))
        }
    }

    pub fn current_mask(&self) -> c_uint {
        if self.state.is_null() {
            return 0;
        }
        unsafe {
            let mut mask: c_uint = 0;
            if (self.state_mod_active)(self.state, c"Shift".as_ptr(), XKB_STATE_MODS_EFFECTIVE) > 0
            {
                mask |= keys::ShiftMask;
            }
            if (self.state_mod_active)(self.state, c"Control".as_ptr(), XKB_STATE_MODS_EFFECTIVE)
                > 0
            {
                mask |= keys::ControlMask;
            }
            if (self.state_mod_active)(self.state, c"Mod1".as_ptr(), XKB_STATE_MODS_EFFECTIVE) > 0 {
                mask |= keys::Mod1Mask;
            }
            if (self.state_mod_active)(self.state, c"Mod4".as_ptr(), XKB_STATE_MODS_EFFECTIVE) > 0 {
                mask |= keys::Mod4Mask;
            }
            mask
        }
    }
}

impl Drop for Xkb {
    fn drop(&mut self) {
        // Drop compose state/table before unreffing context and closing libxkbcommon.
        self.compose = None;
        unsafe {
            if !self.state.is_null() {
                (self.state_unref)(self.state);
            }
            if !self.keymap.is_null() {
                (self.keymap_unref)(self.keymap);
            }
            if !self.ctx.is_null() {
                (self.ctx_unref)(self.ctx);
            }
            if !self.lib.is_null() {
                dlclose(self.lib);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_status_maps_to_expected_actions() {
        assert_eq!(
            compose_action(XKB_COMPOSE_NOTHING),
            ComposeAction::PassThrough
        );
        assert_eq!(
            compose_action(XKB_COMPOSE_COMPOSING),
            ComposeAction::Swallow
        );
        assert_eq!(
            compose_action(XKB_COMPOSE_COMPOSED),
            ComposeAction::EmitComposed
        );
        assert_eq!(
            compose_action(XKB_COMPOSE_CANCELLED),
            ComposeAction::ResetAndSwallow
        );
    }

    #[test]
    fn xkb_load_and_reset_compose_smoke() {
        if let Some(mut xkb) = Xkb::load() {
            xkb.reset_compose();
            assert_eq!(xkb.current_mask(), 0);
        }
    }
}
