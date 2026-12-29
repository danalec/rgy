// SPDX-License-Identifier: AGPL-3.0-only

//! Wayland session detection and persistent native D-Bus `org.freedesktop.portal.GlobalShortcuts`
//! session manager (zero external `gdbus`/`glib2` dependency).

#[cfg(target_os = "linux")]
use std::sync::Mutex;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[cfg(target_os = "linux")]
use rgy_launcher_x11::portal::{
    PortalBind, PortalError, StopPipe, StopTrigger, connect_and_run_session,
};
#[cfg(target_os = "linux")]
use rgy_launcher_x11::portal_trigger::{qt_key_sequence, xdg_trigger};

#[cfg(target_os = "linux")]
static PORTAL_GENERATION: AtomicU64 = AtomicU64::new(0);
#[cfg(target_os = "linux")]
static PORTAL_MANAGED: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "linux")]
static PORTAL_TRIGGER: Mutex<Option<(u64, StopTrigger)>> = Mutex::new(None);
#[cfg(target_os = "linux")]
static PORTAL_TOGGLE: Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

/// Stop any active Wayland `GlobalShortcuts` portal session cleanly.
#[cfg(target_os = "linux")]
pub fn stop_global_shortcuts() {
    PORTAL_MANAGED.store(false, Ordering::Release);
    PORTAL_GENERATION.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut guard) = PORTAL_TRIGGER.lock()
        && let Some((_, trigger)) = guard.take()
    {
        trigger.signal();
    }
}

/// Whether this process currently manages its global hotkey via the Wayland `GlobalShortcuts` portal.
#[cfg(target_os = "linux")]
pub fn is_portal_managed() -> bool {
    PORTAL_MANAGED.load(Ordering::Acquire)
}

fn wayland_env(wayland_display: Option<&str>, xdg_session_type: Option<&str>) -> bool {
    if wayland_display.is_some_and(|v| !v.is_empty()) {
        return true;
    }
    xdg_session_type.is_some_and(|v| v.eq_ignore_ascii_case("wayland"))
}

/// Whether this process is running inside a Wayland graphical session.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn is_wayland_session() -> bool {
    wayland_env(
        std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum PortalFailure {
    NoPortal,
    BindRefused,
    PortalLost,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn failure_note(failure: PortalFailure, lang: rgy_launcher::text::Lang) -> &'static str {
    let text = rgy_launcher::text::Text::for_lang(lang);
    match failure {
        PortalFailure::NoPortal => text.wayland_no_portal,
        PortalFailure::BindRefused => text.wayland_bind_refused,
        PortalFailure::PortalLost => text.wayland_portal_lost,
    }
}

/// Actionable localized notice when `BindShortcuts` succeeds (`code == 0`) with an empty
/// `trigger_description` (for example on KDE Plasma when `Alt+Space` is already held by `KRunner`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn unbound_trigger_note(
    hotkey: rgy_launcher::settings::Hotkey,
    is_kde: bool,
    lang: rgy_launcher::text::Lang,
) -> String {
    let label = hotkey.display();
    match (is_kde, lang) {
        (true, rgy_launcher::text::Lang::Portuguese) => format!(
            "{label} já está em uso no KDE (ex.: KRunner); escolha outra tecla nas Configurações (Ctrl+,) ou execute `rgxy --register-shortcut alt+space`"
        ),
        (true, _) => format!(
            "{label} is already in use in KDE (e.g. KRunner); pick another key in Settings (Ctrl+,) or run `rgxy --register-shortcut alt+space`"
        ),
        (false, rgy_launcher::text::Lang::Portuguese) => format!(
            "{label} não foi vinculado pelo portal Wayland; defina o atalho nas configurações do sistema ou nas Configurações (Ctrl+,)"
        ),
        (false, _) => format!(
            "{label} was left unbound by the Wayland portal; set the shortcut in system keyboard settings or Settings (Ctrl+,)"
        ),
    }
}

/// Spawn the persistent native D-Bus `GlobalShortcuts` portal thread at startup.
#[cfg(target_os = "linux")]
pub fn spawn_global_shortcuts_if_available(
    on_toggle: impl Fn() + Send + Sync + 'static,
    hotkey: rgy_launcher::settings::Hotkey,
    desktop: crate::desktop_env::Desktop,
    notes: std::sync::mpsc::Sender<String>,
    lang: rgy_launcher::text::Lang,
) {
    let toggle_arc: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(on_toggle);
    if let Ok(mut slot) = PORTAL_TOGGLE.lock() {
        *slot = Some(std::sync::Arc::clone(&toggle_arc));
    }
    PORTAL_MANAGED.store(true, Ordering::Release);
    spawn_generation(toggle_arc, hotkey, desktop, false, notes, lang);
}

/// Rebind the Wayland `GlobalShortcuts` portal session after the user changes `settings.overlay.hotkey`
/// inside `rgxy` Settings (`rearm`).
#[cfg(target_os = "linux")]
pub fn rebind_global_shortcuts(
    hotkey: rgy_launcher::settings::Hotkey,
    desktop: crate::desktop_env::Desktop,
    notes: std::sync::mpsc::Sender<String>,
    lang: rgy_launcher::text::Lang,
) {
    let Some(toggle_arc) = PORTAL_TOGGLE.lock().ok().and_then(|g| g.clone()) else {
        return;
    };
    if matches!(hotkey, rgy_launcher::settings::Hotkey::DoubleTap { .. }) {
        let msg = match lang {
            rgy_launcher::text::Lang::Portuguese => {
                "Atalhos de duplo-toque exigem X11/Windows; escolha uma combinação (ex.: Ctrl+Space) no Wayland."
                    .to_string()
            }
            _ => {
                "Double-tap hotkeys require X11/Windows; pick a key chord (e.g. Ctrl+Space) on Wayland."
                    .to_string()
            }
        };
        let _ = notes.send(msg);
        return;
    }
    spawn_generation(toggle_arc, hotkey, desktop, true, notes, lang);
}

#[cfg(target_os = "linux")]
fn spawn_generation(
    on_toggle: std::sync::Arc<dyn Fn() + Send + Sync>,
    hotkey: rgy_launcher::settings::Hotkey,
    desktop: crate::desktop_env::Desktop,
    user_rebind: bool,
    notes: std::sync::mpsc::Sender<String>,
    lang: rgy_launcher::text::Lang,
) {
    let generation = PORTAL_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let Some(pipe) = StopPipe::new() else {
        return;
    };
    let (stop_read, stop_trigger) = pipe.split();
    if let Ok(mut guard) = PORTAL_TRIGGER.lock()
        && let Some((_, prev)) = guard.replace((generation, stop_trigger))
    {
        prev.signal();
    }

    let preferred = xdg_trigger(hotkey);
    let is_kde = desktop == crate::desktop_env::Desktop::Kde;
    let force_kde_qt_key = if user_rebind && is_kde {
        qt_key_sequence(hotkey).map(|(_, code)| code)
    } else {
        None
    };

    let _ = std::thread::Builder::new()
        .name("rgxy-wayland-portal".into())
        .spawn(move || {
            let is_current = || PORTAL_GENERATION.load(Ordering::Acquire) == generation;
            let say = |sentence: String| {
                if is_current() {
                    eprintln!("rgxy: {sentence}");
                    let _ = notes.send(sentence);
                }
            };

            let mut attempts = 0u32;
            loop {
                if !is_current() {
                    break;
                }
                attempts += 1;
                let mut announced = false;
                let res = connect_and_run_session(
                    stop_read.fd(),
                    preferred.as_deref(),
                    "Toggle rgy launcher",
                    force_kde_qt_key,
                    &mut |bind| {
                        announced = true;
                        match bind {
                            PortalBind::Bound(_) => {}
                            PortalBind::Unbound if preferred.is_some() => {
                                say(unbound_trigger_note(hotkey, is_kde, lang));
                            }
                            PortalBind::Unbound => {}
                        }
                    },
                    &mut || {
                        if is_current() {
                            on_toggle();
                        }
                    },
                );

                if !is_current() {
                    break;
                }
                match res {
                    Ok(()) => break,
                    Err(PortalError::NoBus | PortalError::NoPortal) => {
                        say(failure_note(PortalFailure::NoPortal, lang).to_string());
                        break;
                    }
                    Err(PortalError::BindRefused) => {
                        say(failure_note(PortalFailure::BindRefused, lang).to_string());
                        break;
                    }
                    Err(PortalError::Lost) => {
                        let _ = announced;
                        say(failure_note(PortalFailure::PortalLost, lang).to_string());
                        if attempts >= 3 || !is_current() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(500));
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_wayland_from_display_or_session_type() {
        assert!(wayland_env(Some("wayland-0"), None));
        assert!(wayland_env(None, Some("wayland")));
        assert!(wayland_env(Some(""), Some("Wayland")));
        assert!(!wayland_env(None, Some("x11")));
        assert!(!wayland_env(None, None));
    }

    #[test]
    fn every_portal_failure_names_the_way_out() {
        for failure in [
            PortalFailure::NoPortal,
            PortalFailure::BindRefused,
            PortalFailure::PortalLost,
        ] {
            for &lang in rgy_launcher::text::Lang::ALL {
                let note = failure_note(failure, lang);
                assert!(
                    note.contains("rgxy --toggle"),
                    "{failure:?} in {lang:?} must name the way out: {note}"
                );
            }
        }
        let en = rgy_launcher::text::Lang::English;
        assert_ne!(
            failure_note(PortalFailure::NoPortal, en),
            failure_note(PortalFailure::BindRefused, en)
        );
        assert_ne!(
            failure_note(PortalFailure::BindRefused, en),
            failure_note(PortalFailure::PortalLost, en)
        );
    }

    #[test]
    fn kde_unbound_conflict_note_names_krunner_and_register_shortcut_command() {
        let hk = rgy_launcher::settings::Hotkey::default();
        let pt = unbound_trigger_note(hk, true, rgy_launcher::text::Lang::Portuguese);
        assert!(pt.contains("Alt+Space"), "{pt}");
        assert!(pt.contains("KRunner"), "{pt}");
        assert!(pt.contains("rgxy --register-shortcut alt+space"), "{pt}");

        let en = unbound_trigger_note(hk, true, rgy_launcher::text::Lang::English);
        assert!(en.contains("Alt+Space"), "{en}");
        assert!(en.contains("KRunner"), "{en}");
        assert!(en.contains("rgxy --register-shortcut alt+space"), "{en}");

        let generic = unbound_trigger_note(hk, false, rgy_launcher::text::Lang::English);
        assert!(generic.contains("Alt+Space"), "{generic}");
        assert!(!generic.contains("KRunner"), "{generic}");
    }
}
