// SPDX-License-Identifier: AGPL-3.0-only

//! System-tray icon: StatusNotifierItem (Wayland) and XEmbed (X11) with popup menu.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
use core::sync::atomic::{AtomicU64, Ordering};

use rgy_launcher::text::Text;

use crate::hotkey::Spin;
use crate::types::Event;
use crate::{mark, runtime, sni, x};

static TRAY_WINDOW: AtomicU64 = AtomicU64::new(0);
static TRAY_MENU: AtomicU64 = AtomicU64::new(0);
static MENU_LABELS: Spin<[&'static str; 4]> = Spin::new(["rgy", "Search", "Settings", "Quit"]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Search,
    Settings,
    Quit,
}

/// Map a tray menu command to its launcher event (click always shows, never toggles).
pub fn menu_event(command: Command) -> Event {
    match command {
        Command::Search => Event::Show,
        Command::Settings => Event::Settings,
        Command::Quit => Event::Quit,
    }
}

/// Clamped 30px menu row index for pointer `y` (0 = title, 1..=3 = commands).
fn row_of(y: i32) -> usize {
    let row = (y - 1) / 30;
    if row < 0 {
        0
    } else if row > 3 {
        3
    } else {
        row as usize
    }
}

fn command_of_row(row: usize) -> Option<Command> {
    match row {
        0 => None,
        1 => Some(Command::Search),
        2 => Some(Command::Settings),
        _ => Some(Command::Quit),
    }
}

enum Backend {
    /// Freedesktop StatusNotifierItem + DBusMenu over the session bus (Wayland/COSMIC/KDE).
    Sni(Box<sni::SniTray>),
    /// Classic XEmbed tray window docked into `_NET_SYSTEM_TRAY_S<screen>`.
    Xembed {
        icon: u64,
        display: *mut c_void,
        menu: u64,
    },
}

/// The icon the launcher leaves in the system tray (SNI over D-Bus or XEmbed).
pub struct Tray {
    backend: Backend,
    /// The tip the shell shows when the pointer rests on the icon.
    tip: String,
}

fn is_wayland() -> bool {
    let env_non_empty = |name: &core::ffi::CStr| unsafe {
        let ptr = x::getenv(name.as_ptr());
        !ptr.is_null() && x::strlen(ptr) > 0
    };
    if env_non_empty(c"WAYLAND_DISPLAY") {
        return true;
    }
    unsafe {
        let ptr = x::getenv(c"XDG_SESSION_TYPE".as_ptr());
        if ptr.is_null() {
            return false;
        }
        let len = x::strlen(ptr);
        let bytes = core::slice::from_raw_parts(ptr.cast::<u8>(), len);
        bytes.eq_ignore_ascii_case(b"wayland")
    }
}

impl Tray {
    /// Register a tray icon, preferring StatusNotifierItem on Wayland and
    /// XEmbed on X11, falling back to the other when the preferred host is
    /// absent.
    pub fn new(text: &Text) -> Result<Tray, String> {
        if is_wayland() {
            match sni::SniTray::new(text) {
                Ok(sni_tray) => {
                    return Ok(Tray {
                        backend: Backend::Sni(Box::new(sni_tray)),
                        tip: text.tray_tip.to_string(),
                    });
                }
                Err(sni_err) => {
                    return Self::new_xembed(text).map_err(|_| sni_err);
                }
            }
        }
        match Self::new_xembed(text) {
            Ok(tray) => Ok(tray),
            Err(x_err) => sni::SniTray::new(text)
                .map(|sni_tray| Tray {
                    backend: Backend::Sni(Box::new(sni_tray)),
                    tip: text.tray_tip.to_string(),
                })
                .map_err(|_| x_err),
        }
    }

    fn new_xembed(text: &Text) -> Result<Tray, String> {
        let display = runtime::display();
        if display.is_null() {
            return Err("the X display is not open".to_string());
        }
        let root = runtime::root();

        let screen = unsafe { x::XDefaultScreen(display) };
        let selection_name = format!("_NET_SYSTEM_TRAY_S{screen}\0");
        let tray_selection = intern(display, selection_name.as_bytes());
        let owner = unsafe { x::XGetSelectionOwner(display, tray_selection) };
        if owner == 0 {
            return Err("the system tray has no owner".to_string());
        }

        let opcode = intern(display, b"_NET_SYSTEM_TRAY_OPCODE\0");
        let xembed_info = intern(display, b"_XEMBED_INFO\0");

        let icon = unsafe { x::XCreateSimpleWindow(display, root, 0, 0, 24, 24, 0, 0, 0) };
        if icon == 0 {
            return Err("the tray icon window could not be made".to_string());
        }

        let info: [c_long; 2] = [0, 1 << 0];
        unsafe {
            x::XChangeProperty(
                display,
                icon,
                xembed_info,
                xembed_info,
                32,
                x::PropModeReplace,
                info.as_ptr().cast::<u8>(),
                2,
            );
            x::XSelectInput(
                display,
                icon,
                x::ButtonPressMask | x::ExposureMask | x::StructureNotifyMask,
            );
        }

        let data: [c_long; 5] = [x::CurrentTime as c_long, 0, icon as c_long, 0, 0];
        let mut ev = x::XEvent::default();
        x::set_client_message(&mut ev, owner, opcode, 32, &data);
        unsafe {
            x::XSendEvent(display, owner, 0, 0, &mut ev);
            x::XFlush(display);
        }

        TRAY_WINDOW.store(icon, Ordering::Release);
        draw_icon(display, icon);
        write_tip(display, icon, text.tray_tip);
        *MENU_LABELS.lock().get() = [
            text.tray_title,
            text.tray_search,
            text.tray_settings,
            text.tray_quit,
        ];

        Ok(Tray {
            backend: Backend::Xembed {
                icon,
                display,
                menu: 0,
            },
            tip: text.tray_tip.to_string(),
        })
    }

    /// Socket descriptor to poll for StatusNotifierItem D-Bus messages, or `-1`.
    pub fn fd(&self) -> c_int {
        match &self.backend {
            Backend::Sni(sni_tray) => sni_tray.fd(),
            Backend::Xembed { .. } => -1,
        }
    }

    /// Drain incoming tray events when the polled descriptor is ready.
    pub fn read_events(&mut self) -> Vec<Event> {
        match &mut self.backend {
            Backend::Sni(sni_tray) => sni_tray.read_events(),
            Backend::Xembed { .. } => Vec::new(),
        }
    }

    /// Change the tip the shell shows when the pointer rests on the icon.
    #[allow(dead_code)]
    pub fn set_tip(&mut self, tip: &str) {
        self.tip = tip.to_string();
        match &mut self.backend {
            Backend::Sni(sni_tray) => sni_tray.set_tip(tip),
            Backend::Xembed { display, icon, .. } => write_tip(*display, *icon, &self.tip),
        }
    }

    /// Update tooltip and menu labels when the launcher language changes.
    pub fn set_text(&mut self, text: &Text) {
        self.tip = text.tray_tip.to_string();
        match &mut self.backend {
            Backend::Sni(sni_tray) => sni_tray.set_text(text),
            Backend::Xembed { display, icon, .. } => {
                *MENU_LABELS.lock().get() = [
                    text.tray_title,
                    text.tray_search,
                    text.tray_settings,
                    text.tray_quit,
                ];
                write_tip(*display, *icon, &self.tip);
            }
        }
    }

    /// The XEmbed icon's XID, or `0` when using StatusNotifierItem.
    #[allow(dead_code)]
    pub fn window(&self) -> u64 {
        match self.backend {
            Backend::Sni(_) => 0,
            Backend::Xembed { icon, .. } => icon,
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if let Backend::Xembed {
            icon,
            display,
            menu,
        } = self.backend
        {
            let open = TRAY_MENU.swap(0, Ordering::AcqRel);
            let menu = if menu != 0 { menu } else { open };
            if !display.is_null() {
                unsafe {
                    if menu != 0 {
                        x::XDestroyWindow(display, menu);
                    }
                    if icon != 0 {
                        x::XDestroyWindow(display, icon);
                    }
                    x::XFlush(display);
                }
            }
            TRAY_WINDOW.store(0, Ordering::Release);
        }
    }
}

/// Dispatch XEmbed tray icon button clicks (left = Show, right = popup menu).
pub(crate) fn on_event(ev: &x::XEvent) -> Option<Event> {
    if x::ev_type(ev) != x::ButtonPress {
        return None;
    }
    if x::ev_window(ev) != TRAY_WINDOW.load(Ordering::Acquire) {
        return None;
    }
    match x::ev_button(ev) {
        1 => Some(Event::Show),
        3 => open_menu().map(menu_event),
        _ => None,
    }
}

/// Open the override-redirect popup menu at the pointer with a bounded event loop.
fn open_menu() -> Option<Command> {
    let display = runtime::display();
    if display.is_null() {
        return None;
    }
    let root = runtime::root();

    // Where the pointer is, so the menu opens under it.
    let mut root_ret: x::Window = 0;
    let mut child: x::Window = 0;
    let mut root_x: c_int = 0;
    let mut root_y: c_int = 0;
    let mut win_x: c_int = 0;
    let mut win_y: c_int = 0;
    let mut mask: c_uint = 0;
    let asked = unsafe {
        x::XQueryPointer(
            display,
            root,
            &mut root_ret,
            &mut child,
            &mut root_x,
            &mut root_y,
            &mut win_x,
            &mut win_y,
            &mut mask,
        )
    };
    let width: c_uint = 220;
    let height: c_uint = 120;
    let (screen_w, screen_h) = unsafe {
        let s = x::XDefaultScreen(display);
        (x::XDisplayWidth(display, s), x::XDisplayHeight(display, s))
    };
    let (px, py) = if asked != 0 {
        (
            root_x.clamp(0, (screen_w - width as c_int).max(0)),
            root_y.clamp(0, (screen_h - height as c_int).max(0)),
        )
    } else {
        (0, 0)
    };
    let mut attrs = x::XSetWindowAttributes {
        background_pixel: 0x20_20_20,
        override_redirect: 1,
        event_mask: x::ButtonPressMask | x::KeyPressMask | x::ExposureMask,
        ..x::XSetWindowAttributes::default()
    };
    let menu = unsafe {
        x::XCreateWindow(
            display,
            root,
            px,
            py,
            width,
            height,
            0,
            x::CopyFromParent,
            x::InputOutput,
            core::ptr::null_mut(),
            x::CWBackPixel | x::CWOverrideRedirect | x::CWEventMask,
            &mut attrs,
        )
    };
    if menu == 0 {
        return None;
    }
    TRAY_MENU.store(menu, Ordering::Release);

    unsafe {
        x::XSelectInput(
            display,
            menu,
            x::ButtonPressMask | x::KeyPressMask | x::ExposureMask,
        );
        x::XMapRaised(display, menu);
        x::XGrabPointer(
            display,
            menu,
            0,
            x::ButtonPressMask as c_uint,
            x::GrabModeAsync,
            x::GrabModeAsync,
            x::None,
            x::None,
            x::CurrentTime,
        );
        x::XFlush(display);
    }

    let draw_menu = || {
        let gc = unsafe { x::XCreateGC(display, menu, 0, core::ptr::null_mut()) };
        if !gc.is_null() {
            let labels = *MENU_LABELS.lock().get();
            // The mark's accent, in the red-first order Xlib's pixel wants.
            let (r, g, b) = mark::ACCENT;
            let rgb = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
            let accent = rgb as c_ulong;
            unsafe {
                for row in 0..4i32 {
                    x::XSetForeground(display, gc, 0x30_30_30);
                    x::XFillRectangle(display, menu, gc, 0, row * 30, width, 30);
                }
                x::XSetForeground(display, gc, accent);
                x::XFillRectangle(display, menu, gc, 0, 0, 3, height);
                for (index, label) in labels.iter().copied().enumerate() {
                    let colour = if index == 0 { 0x0080_8080 } else { 0x00ff_ffff };
                    crate::paint::text(
                        display,
                        menu,
                        gc,
                        12,
                        index as i32 * 30 + 20,
                        label,
                        colour,
                        1,
                    );
                }
                x::XFreeGC(display, gc);
                x::XFlush(display);
            }
        }
    };
    draw_menu();

    let mut chosen = None;
    for _ in 0..50 {
        let mut next = x::XEvent::default();
        unsafe {
            x::XNextEvent(display, &mut next);
        }
        match x::ev_type(&next) {
            x::Expose => {
                if x::ev_window(&next) == menu {
                    draw_menu();
                }
            }
            x::ButtonPress => {
                if x::ev_window(&next) == menu {
                    chosen = command_of_row(row_of(x::ev_y(&next)));
                }
                break;
            }
            x::KeyPress => {
                if x::ev_window(&next) != crate::runtime::window() {
                    unsafe {
                        x::XAllowEvents(display, x::ReplayKeyboard, x::ev_time(&next));
                        x::XFlush(display);
                    }
                }
                break;
            }
            _ => {}
        }
    }

    unsafe {
        x::XUngrabPointer(display, x::CurrentTime);
        x::XDestroyWindow(display, menu);
        x::XFlush(display);
    }
    TRAY_MENU.store(0, Ordering::Release);
    chosen
}

/// Paint the BGRA magnifier into the 24x24 XEmbed tray window.
fn draw_icon(display: *mut c_void, icon: u64) {
    let pixels = mark::magnifier(24);
    let gc = unsafe { x::XCreateGC(display, icon, 0, core::ptr::null_mut()) };
    if gc.is_null() {
        return;
    }
    unsafe {
        for row in 0..pixels.size {
            for column in 0..pixels.size {
                let at = (row as usize * pixels.size as usize + column as usize) * 4;
                if pixels.colour[at + 3] == 0 {
                    continue;
                }
                let b = pixels.colour[at] as c_ulong;
                let g = pixels.colour[at + 1] as c_ulong;
                let r = pixels.colour[at + 2] as c_ulong;
                x::XSetForeground(display, gc, (r << 16) | (g << 8) | b);
                x::XFillRectangle(display, icon, gc, column, row, 1, 1);
            }
        }
        x::XFreeGC(display, gc);
    }
}

/// Set the tray icon tooltip via `_NET_WM_NAME`.
fn write_tip(display: *mut c_void, icon: u64, tip: &str) {
    if display.is_null() || icon == 0 {
        return;
    }
    let net_wm_name = intern(display, b"_NET_WM_NAME\0");
    let utf8 = intern(display, b"UTF8_STRING\0");
    unsafe {
        x::XChangeProperty(
            display,
            icon,
            net_wm_name,
            utf8,
            8,
            x::PropModeReplace,
            tip.as_ptr(),
            tip.len() as c_int,
        );
        x::XFlush(display);
    }
}

fn intern(display: *mut c_void, name: &[u8]) -> x::Atom {
    unsafe { x::XInternAtom(display, name.as_ptr().cast::<c_char>(), 0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_event_maps_all_three_commands() {
        assert_eq!(menu_event(Command::Search), Event::Show);
        assert_eq!(menu_event(Command::Settings), Event::Settings);
        assert_eq!(menu_event(Command::Quit), Event::Quit);
        assert_ne!(menu_event(Command::Search), Event::Toggle);
    }

    #[test]
    fn row_of_selects_and_clamps() {
        assert_eq!(row_of(1), 0);
        assert_eq!(row_of(30), 0);
        assert_eq!(row_of(31), 1);
        assert_eq!(row_of(60), 1);
        assert_eq!(row_of(61), 2);
        assert_eq!(row_of(90), 2);
        assert_eq!(row_of(91), 3);
        assert_eq!(row_of(120), 3);
        assert_eq!(row_of(1000), 3);
        assert_eq!(row_of(0), 0);
        assert_eq!(row_of(-500), 0);
    }

    #[test]
    fn the_title_is_not_a_command() {
        assert_eq!(command_of_row(0), None);
        assert_eq!(command_of_row(1), Some(Command::Search));
        assert_eq!(command_of_row(2), Some(Command::Settings));
        assert_eq!(command_of_row(3), Some(Command::Quit));
        assert_eq!(command_of_row(1000), Some(Command::Quit));
    }
}
