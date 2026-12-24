// SPDX-License-Identifier: AGPL-3.0-only

//! Global double-tap modifier hotkey via `WH_KEYBOARD_LL` (`RegisterHotKey` requires a chord).

use alloc::format;
use alloc::string::String;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use rgy_launcher::DoubleCtrl;
use rgy_launcher::settings::TapKey;

use crate::win::*;

/// The window the hook posts to. Zero until the hook is installed.
static WINDOW: AtomicIsize = AtomicIsize::new(0);

/// Generic, left, and right VK codes for the watched modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Watched {
    generic: u32,
    left: u32,
    right: u32,
}

impl Watched {
    fn of(key: TapKey) -> Watched {
        match key {
            TapKey::Ctrl => Watched {
                generic: VK_CONTROL,
                left: VK_LCONTROL,
                right: VK_RCONTROL,
            },
            TapKey::Alt => Watched {
                generic: VK_MENU,
                left: VK_LMENU,
                right: VK_RMENU,
            },
            TapKey::Shift => Watched {
                generic: VK_SHIFT,
                left: VK_LSHIFT,
                right: VK_RSHIFT,
            },
        }
    }
}

/// Active watched modifier keys (defaults to Control when uninstalled).
static WATCHED: Spin<Watched> = Spin::new(Watched {
    generic: VK_CONTROL,
    left: VK_LCONTROL,
    right: VK_RCONTROL,
});

/// Per-keycode down bitmask so held key-repeat events do not count as new presses.
static CONTROL_DOWN: Spin<ModifierKeys> = Spin::new(ModifierKeys::new());

static PRESSES: Spin<Option<DoubleCtrl>> = Spin::new(None);

/// Minimal `no_std` spinlock; `WH_KEYBOARD_LL` runs on the installing thread's message loop without blocking, so calls never contend in practice.
struct Spin<T> {
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

struct Guard<'a, T> {
    spin: &'a Spin<T>,
}

impl<T> Spin<T> {
    const fn new(value: T) -> Spin<T> {
        Spin {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    fn lock(&self) -> Guard<'_, T> {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Guard { spin: self }
    }
}

impl<T> Guard<'_, T> {
    fn get(&mut self) -> &mut T {
        // SAFETY: the lock is held, and the lock is held by one thread at a time.
        unsafe { &mut *self.spin.value.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        self.spin.locked.store(false, Ordering::Release);
    }
}

// SAFETY: the lock is what makes the value reachable from more than one thread, and it is taken before the value is touched.
unsafe impl<T: Send> Sync for Spin<T> {}

/// Bitmask of held generic/left/right modifier keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ModifierKeys {
    down: u8,
}

impl ModifierKeys {
    const GENERIC: u8 = 1 << 0;
    const LEFT: u8 = 1 << 1;
    const RIGHT: u8 = 1 << 2;

    const fn new() -> ModifierKeys {
        ModifierKeys { down: 0 }
    }

    /// Record a watched key-down; returns true only if no watched key was already down.
    fn press(&mut self, vk_code: u32, watched: Watched) -> bool {
        let Some(bit) = watched_bit(vk_code, watched) else {
            return false;
        };
        let is_press = self.down == 0;
        self.down |= bit;
        is_press
    }

    fn release(&mut self, vk_code: u32, watched: Watched) {
        if let Some(bit) = watched_bit(vk_code, watched) {
            self.down &= !bit;
        }
    }
}

pub struct Hook {
    handle: HHOOK,
}

impl Hook {
    /// Install `WH_KEYBOARD_LL` on the calling message-loop thread for `hwnd`.
    pub fn install(hwnd: HWND, key: TapKey, window_ms: u32) -> Result<Hook, String> {
        WINDOW.store(hwnd as isize, Ordering::SeqCst);
        *WATCHED.lock().get() = Watched::of(key);
        *PRESSES.lock().get() = Some(DoubleCtrl::with_window(window_ms as u64));
        // Reset held-key mask when switching modifiers; otherwise keys from the previous set would stay stuck set forever because the new set never clears them.
        *CONTROL_DOWN.lock().get() = ModifierKeys::new();
        unsafe {
            let handle = SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(hook_proc),
                GetModuleHandleW(core::ptr::null()),
                0,
            );
            if handle.is_null() {
                let code = GetLastError();
                return Err(format!("the keyboard hook could not be installed ({code})"));
            }
            Ok(Hook { handle })
        }
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        unsafe {
            UnhookWindowsHookEx(self.handle);
        }
        WINDOW.store(0, Ordering::SeqCst);
    }
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION && lparam != 0 {
        let ks = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let down = wparam as u32 == WM_KEYDOWN || wparam as u32 == WM_SYSKEYDOWN;
        let up = wparam as u32 == WM_KEYUP || wparam as u32 == WM_SYSKEYUP;
        // Snapshot watched set under lock so key matching stays consistent if settings change.
        let watched = *WATCHED.lock().get();
        if is_watched(ks.vkCode, watched) {
            if down {
                let is_press = {
                    let mut guard = CONTROL_DOWN.lock();
                    guard.get().press(ks.vkCode, watched)
                };
                if is_press {
                    let now = unsafe { GetTickCount64() };
                    let fired = {
                        let mut guard = PRESSES.lock();
                        let machine = guard.get().get_or_insert_with(DoubleCtrl::new);
                        machine.press(now)
                    };
                    if fired {
                        let hwnd = WINDOW.load(Ordering::SeqCst) as HWND;
                        if !hwnd.is_null() {
                            unsafe {
                                PostMessageW(hwnd, crate::window::WM_TOGGLE, 0, 0);
                            }
                        }
                    }
                }
            } else if up {
                let mut guard = CONTROL_DOWN.lock();
                guard.get().release(ks.vkCode, watched);
            }
        } else if down {
            let mut guard = PRESSES.lock();
            if let Some(machine) = guard.get().as_mut() {
                machine.interrupt();
            }
        }
    }
    unsafe { CallNextHookEx(core::ptr::null_mut(), code, wparam, lparam) }
}

fn watched_bit(vk_code: u32, watched: Watched) -> Option<u8> {
    if vk_code == watched.generic {
        Some(ModifierKeys::GENERIC)
    } else if vk_code == watched.left {
        Some(ModifierKeys::LEFT)
    } else if vk_code == watched.right {
        Some(ModifierKeys::RIGHT)
    } else {
        None
    }
}

fn is_watched(vk_code: u32, watched: Watched) -> bool {
    watched_bit(vk_code, watched).is_some()
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    #[test]
    fn the_hook_is_not_installed_by_the_tests() {
        // Tests never install the system-wide hook.
        assert_eq!(WINDOW.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_hook_hears_every_watched_key() {
        let ctrl = Watched::of(TapKey::Ctrl);
        assert!(is_watched(VK_CONTROL, ctrl));
        assert!(is_watched(VK_LCONTROL, ctrl));
        assert!(is_watched(VK_RCONTROL, ctrl));
        assert!(!is_watched(VK_ESCAPE, ctrl), "a key that is not watched");
        let alt = Watched::of(TapKey::Alt);
        assert!(is_watched(VK_MENU, alt));
        assert!(is_watched(VK_LMENU, alt));
        assert!(is_watched(VK_RMENU, alt));
        assert!(!is_watched(VK_CONTROL, alt), "Control is not Alt");
        let shift = Watched::of(TapKey::Shift);
        assert!(is_watched(VK_SHIFT, shift));
        assert!(is_watched(VK_LSHIFT, shift));
        assert!(is_watched(VK_RSHIFT, shift));
        assert!(!is_watched(VK_MENU, shift), "Alt is not Shift");
    }

    #[test]
    fn a_key_that_goes_down_is_a_press() {
        let mut keys = ModifierKeys::new();
        assert!(
            keys.press(VK_LCONTROL, Watched::of(TapKey::Ctrl)),
            "the key went down"
        );
    }

    #[test]
    fn a_key_that_is_held_down_is_not_pressed_again() {
        let mut keys = ModifierKeys::new();
        let watched = Watched::of(TapKey::Ctrl);
        keys.press(VK_LCONTROL, watched);
        assert!(
            !keys.press(VK_LCONTROL, watched),
            "the repeat is not a press"
        );
    }

    #[test]
    fn a_key_that_comes_up_can_be_pressed_again() {
        let mut keys = ModifierKeys::new();
        let watched = Watched::of(TapKey::Ctrl);
        keys.press(VK_LCONTROL, watched);
        keys.release(VK_LCONTROL, watched);
        assert!(keys.press(VK_LCONTROL, watched), "the key went down again");
    }

    #[test]
    fn the_release_of_one_control_does_not_release_the_other() {
        let mut keys = ModifierKeys::new();
        let watched = Watched::of(TapKey::Ctrl);
        keys.press(VK_LCONTROL, watched);
        keys.press(VK_RCONTROL, watched);
        keys.release(VK_RCONTROL, watched);
        assert!(
            !keys.press(VK_LCONTROL, watched),
            "the left Control is still down: this is a repeat"
        );
    }

    #[test]
    fn one_control_press_does_not_open_the_window() {
        let (presses, fired) = run(&[(VK_LCONTROL, true), (VK_LCONTROL, false)]);
        assert_eq!(presses, [VK_LCONTROL], "one press is half a gesture");
        assert!(!fired, "one Control does not open the window");
    }

    #[test]
    fn two_control_presses_open_the_window() {
        let (presses, fired) = run(&[
            (VK_LCONTROL, true),
            (VK_LCONTROL, false),
            (VK_LCONTROL, true),
            (VK_LCONTROL, false),
        ]);
        assert_eq!(presses, [VK_LCONTROL, VK_LCONTROL]);
        assert!(fired, "two Control presses are the gesture");
    }

    #[test]
    fn a_held_control_does_not_open_the_window() {
        let (presses, fired) = run(&[
            (VK_LCONTROL, true),
            (VK_LCONTROL, true),
            (VK_LCONTROL, true),
            (VK_LCONTROL, false),
        ]);
        assert_eq!(presses, [VK_LCONTROL], "a held Control is one press");
        assert!(!fired, "a held Control does not open the window");
    }

    #[test]
    fn holding_one_control_and_tapping_the_other_is_one_press() {
        let (presses, fired) = run(&[
            (VK_LCONTROL, true),
            (VK_RCONTROL, true),
            (VK_RCONTROL, false),
            (VK_LCONTROL, false),
        ]);
        assert_eq!(presses, [VK_LCONTROL], "one press is half a gesture");
        assert!(!fired, "a held Control does not open the window");
    }

    #[test]
    fn the_repeat_of_a_control_that_is_still_down_is_not_a_press() {
        // Regression: releasing right Ctrl while left Ctrl is held must not treat repeats as presses.
        let (presses, _) = run(&[
            (VK_LCONTROL, true),
            (VK_RCONTROL, true),
            (VK_RCONTROL, false),
            (VK_LCONTROL, true),
            (VK_LCONTROL, false),
        ]);
        assert_eq!(
            presses,
            [VK_LCONTROL],
            "the repeat of the left Control is not a press"
        );
    }

    #[test]
    fn a_tap_of_each_control_is_the_gesture() {
        let (presses, fired) = run(&[
            (VK_LCONTROL, true),
            (VK_LCONTROL, false),
            (VK_RCONTROL, true),
            (VK_RCONTROL, false),
        ]);
        assert_eq!(presses, [VK_LCONTROL, VK_RCONTROL]);
        assert!(fired, "the gesture is two Control presses");
    }

    #[test]
    fn holding_both_controls_does_not_open_the_window() {
        let (presses, fired) = run(&[
            (VK_LCONTROL, true),
            (VK_RCONTROL, true),
            (VK_LCONTROL, true),
            (VK_RCONTROL, true),
        ]);
        assert_eq!(presses, [VK_LCONTROL], "holding both is one press");
        assert!(!fired, "holding both Controls does not open the window");
    }

    #[test]
    fn a_control_that_goes_down_while_another_is_held_is_not_a_press() {
        let mut keys = ModifierKeys::new();
        let watched = Watched::of(TapKey::Ctrl);
        assert!(keys.press(VK_LCONTROL, watched), "the first key went down");
        assert!(
            !keys.press(VK_RCONTROL, watched),
            "a key was already down: this is not a press"
        );
    }

    #[test]
    fn the_gesture_works_the_same_over_alt_and_over_shift() {
        let alt = Watched::of(TapKey::Alt);
        let (presses, fired) = run_watched(
            &[
                (VK_LMENU, true),
                (VK_LMENU, false),
                (VK_RMENU, true),
                (VK_RMENU, false),
            ],
            alt,
        );
        assert_eq!(presses, [VK_LMENU, VK_RMENU]);
        assert!(fired, "two Alt presses are the gesture");

        let shift = Watched::of(TapKey::Shift);
        let (presses, fired) = run_watched(
            &[
                (VK_SHIFT, true),
                (VK_SHIFT, false),
                (VK_SHIFT, true),
                (VK_SHIFT, false),
            ],
            shift,
        );
        assert_eq!(presses, [VK_SHIFT, VK_SHIFT]);
        assert!(fired, "two Shift presses are the gesture");

        let (_, fired) = run_watched(
            &[
                (VK_LMENU, true),
                (VK_LMENU, false),
                (VK_CONTROL, true),
                (VK_CONTROL, false),
            ],
            alt,
        );
        assert!(!fired, "a Control is not an Alt");
    }

    /// Simulate `(vk_code, is_down)` events at 1 ms steps for Ctrl.
    fn run(events: &[(u32, bool)]) -> (Vec<u32>, bool) {
        run_watched(events, Watched::of(TapKey::Ctrl))
    }

    fn run_watched(events: &[(u32, bool)], watched: Watched) -> (Vec<u32>, bool) {
        let mut keys = ModifierKeys::new();
        let mut machine = DoubleCtrl::new();
        let mut fired = false;
        let mut presses = Vec::new();
        for (index, (vk_code, down)) in events.iter().enumerate() {
            let now = index as u64;
            if is_watched(*vk_code, watched) {
                if *down {
                    if keys.press(*vk_code, watched) {
                        presses.push(*vk_code);
                        fired |= machine.press(now);
                    }
                } else {
                    keys.release(*vk_code, watched);
                }
            } else if *down {
                machine.interrupt();
            }
        }
        (presses, fired)
    }
}
