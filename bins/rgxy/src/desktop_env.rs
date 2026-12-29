// SPDX-License-Identifier: AGPL-3.0-only

//! Linux/FreeBSD desktop environment and window manager detection for global shortcut guidance.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Desktop {
    Cosmic,
    Hyprland,
    Sway,
    Niri,
    River,
    Labwc,
    Wayfire,
    Dwl,
    MangoWc,
    Gamescope,
    Kde,
    Gnome,
    Xfce,
    Cinnamon,
    Mate,
    Lxqt,
    Budgie,
    Pantheon,
    Deepin,
    Enlightenment,
    I3,
    Bspwm,
    Awesome,
    Openbox,
    Qtile,
    Fluxbox,
    Xmonad,
    Dwm,
    Unknown,
}

/// Environment and runtime probes used by [`detect_from`].
#[derive(Debug, Default)]
pub struct EnvFacts<'a> {
    pub xdg_current_desktop: Option<&'a str>,
    pub desktop_session: Option<&'a str>,
    pub wayland_display: Option<&'a str>,
    pub hyprland_sig: Option<&'a str>,
    pub swaysock: Option<&'a str>,
    pub niri_socket: Option<&'a str>,
    pub labwc_pid: Option<&'a str>,
    pub wayfire_socket: Option<&'a str>,
    pub kde_full_session: Option<&'a str>,
    pub i3sock: Option<&'a str>,
    pub bspwm_socket: Option<&'a str>,
    pub cosmic_dir_exists: bool,
    pub running: &'a [&'a str],
}

fn present(opt: Option<&str>) -> bool {
    opt.is_some_and(|v| !v.trim().is_empty())
}

fn match_token(token: &str) -> Option<Desktop> {
    let t = token.trim().to_ascii_lowercase();
    if t.is_empty() {
        return None;
    }
    if t.contains("cosmic") {
        return Some(Desktop::Cosmic);
    }
    if t.contains("hyprland") {
        return Some(Desktop::Hyprland);
    }
    if t.contains("sway") {
        return Some(Desktop::Sway);
    }
    if t.contains("niri") {
        return Some(Desktop::Niri);
    }
    if t.contains("river") {
        return Some(Desktop::River);
    }
    if t.contains("labwc") {
        return Some(Desktop::Labwc);
    }
    if t.contains("wayfire") {
        return Some(Desktop::Wayfire);
    }
    if t.contains("mangowc") || t == "mango" {
        return Some(Desktop::MangoWc);
    }
    if t == "dwl" {
        return Some(Desktop::Dwl);
    }
    if t.contains("gamescope") {
        return Some(Desktop::Gamescope);
    }
    if t.contains("kde") || t.contains("plasma") {
        return Some(Desktop::Kde);
    }
    if t.contains("cinnamon") {
        return Some(Desktop::Cinnamon);
    }
    if t.contains("gnome") {
        return Some(Desktop::Gnome);
    }
    if t.contains("xfce") {
        return Some(Desktop::Xfce);
    }
    if t.contains("mate") {
        return Some(Desktop::Mate);
    }
    if t.contains("lxqt") {
        return Some(Desktop::Lxqt);
    }
    if t.contains("budgie") {
        return Some(Desktop::Budgie);
    }
    if t.contains("pantheon") || t.contains("elementary") {
        return Some(Desktop::Pantheon);
    }
    if t.contains("deepin") || t == "dde" {
        return Some(Desktop::Deepin);
    }
    if t.contains("enlightenment") {
        return Some(Desktop::Enlightenment);
    }
    if t == "i3" || t.starts_with("i3-") {
        return Some(Desktop::I3);
    }
    if t.contains("bspwm") {
        return Some(Desktop::Bspwm);
    }
    if t.contains("awesome") {
        return Some(Desktop::Awesome);
    }
    if t.contains("openbox") {
        return Some(Desktop::Openbox);
    }
    if t.contains("qtile") {
        return Some(Desktop::Qtile);
    }
    if t.contains("fluxbox") {
        return Some(Desktop::Fluxbox);
    }
    if t.contains("xmonad") {
        return Some(Desktop::Xmonad);
    }
    if t == "dwm" {
        return Some(Desktop::Dwm);
    }
    None
}

fn has_specific_unmatched_token(raw: Option<&str>) -> bool {
    let Some(raw) = raw else {
        return false;
    };
    raw.split(':').any(|part| {
        let t = part.trim().to_ascii_lowercase();
        !t.is_empty()
            && !matches!(
                t.as_str(),
                "wayland" | "x11" | "xorg" | "default" | "generic" | "none"
            )
    })
}

/// Pure DE/WM detector: explicit compositor sockets win, then desktop env vars,
/// then running compositor/WM process names, then COSMIC config/data dirs.
/// When `XDG_CURRENT_DESKTOP` or `DESKTOP_SESSION` explicitly names an unlisted
/// compositor (such as `wlroots`, `cage`, or `weston`), avoid falling through to
/// unrelated background processes in `/proc`.
pub fn detect_from(facts: &EnvFacts<'_>) -> Desktop {
    if present(facts.hyprland_sig) {
        return Desktop::Hyprland;
    }
    if present(facts.swaysock) {
        return Desktop::Sway;
    }
    if present(facts.niri_socket) {
        return Desktop::Niri;
    }
    if present(facts.labwc_pid) {
        return Desktop::Labwc;
    }
    if present(facts.wayfire_socket) {
        return Desktop::Wayfire;
    }
    if present(facts.i3sock) {
        return Desktop::I3;
    }
    if present(facts.bspwm_socket) {
        return Desktop::Bspwm;
    }
    if facts
        .wayland_display
        .is_some_and(|d| d.trim().starts_with("gamescope-"))
    {
        return Desktop::Gamescope;
    }
    if let Some(raw) = facts.xdg_current_desktop {
        for part in raw.split(':') {
            if let Some(de) = match_token(part) {
                return de;
            }
        }
    }
    if let Some(raw) = facts.desktop_session {
        for part in raw.split(':') {
            if let Some(de) = match_token(part) {
                return de;
            }
        }
    }
    if present(facts.kde_full_session) {
        return Desktop::Kde;
    }
    if has_specific_unmatched_token(facts.xdg_current_desktop)
        || has_specific_unmatched_token(facts.desktop_session)
    {
        return Desktop::Unknown;
    }
    for proc_name in facts.running {
        match *proc_name {
            "cosmic-comp" => return Desktop::Cosmic,
            "Hyprland" | "hyprland" => return Desktop::Hyprland,
            "sway" => return Desktop::Sway,
            "niri" => return Desktop::Niri,
            "river" => return Desktop::River,
            "labwc" => return Desktop::Labwc,
            "wayfire" => return Desktop::Wayfire,
            "mango" | "mangowc" => return Desktop::MangoWc,
            "dwl" => return Desktop::Dwl,
            "kwin_wayland" | "kwin_x11" => return Desktop::Kde,
            "gnome-shell" => return Desktop::Gnome,
            "xfwm4" => return Desktop::Xfce,
            "cinnamon" => return Desktop::Cinnamon,
            "marco" => return Desktop::Mate,
            "i3" => return Desktop::I3,
            "bspwm" | "sxhkd" => return Desktop::Bspwm,
            "awesome" => return Desktop::Awesome,
            "openbox" => return Desktop::Openbox,
            "qtile" => return Desktop::Qtile,
            "fluxbox" => return Desktop::Fluxbox,
            "xmonad" => return Desktop::Xmonad,
            "dwm" => return Desktop::Dwm,
            _ => {}
        }
    }
    if facts.cosmic_dir_exists {
        return Desktop::Cosmic;
    }
    Desktop::Unknown
}

#[cfg(target_os = "linux")]
fn running_procs() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) {
            let trimmed = comm.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

#[cfg(not(target_os = "linux"))]
fn running_procs() -> Vec<String> {
    Vec::new()
}

/// Detect the active Linux/FreeBSD desktop environment or window manager without spawning subprocesses.
#[cfg_attr(not(any(target_os = "linux", target_os = "freebsd")), allow(dead_code))]
pub fn detect() -> Desktop {
    let xdg = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let sess = std::env::var("DESKTOP_SESSION").ok();
    let wl = std::env::var("WAYLAND_DISPLAY").ok();
    let hypr = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok();
    let sway = std::env::var("SWAYSOCK").ok();
    let niri = std::env::var("NIRI_SOCKET").ok();
    let labwc = std::env::var("LABWC_PID").ok();
    let wf = std::env::var("WAYFIRE_SOCKET").ok();
    let kde = std::env::var("KDE_FULL_SESSION").ok();
    let i3 = std::env::var("I3SOCK").ok();
    let bspwm = std::env::var("BSPWM_SOCKET").ok();
    let cosmic_dir = crate::cosmic_shortcut::is_registered()
        || std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .is_some_and(|h| {
                h.join(".config/cosmic/com.system76.CosmicSettings.Shortcuts")
                    .is_dir()
            })
        || {
            let data_dirs = std::env::var("XDG_DATA_DIRS")
                .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
            data_dirs.split(':').any(|d| {
                !d.is_empty()
                    && std::path::Path::new(d)
                        .join("cosmic/com.system76.CosmicSettings.Shortcuts")
                        .is_dir()
            })
        };
    let procs = running_procs();
    let proc_refs: Vec<&str> = procs.iter().map(String::as_str).collect();
    detect_from(&EnvFacts {
        xdg_current_desktop: xdg.as_deref(),
        desktop_session: sess.as_deref(),
        wayland_display: wl.as_deref(),
        hyprland_sig: hypr.as_deref(),
        swaysock: sway.as_deref(),
        niri_socket: niri.as_deref(),
        labwc_pid: labwc.as_deref(),
        wayfire_socket: wf.as_deref(),
        kde_full_session: kde.as_deref(),
        i3sock: i3.as_deref(),
        bspwm_socket: bspwm.as_deref(),
        cosmic_dir_exists: cosmic_dir,
        running: &proc_refs,
    })
}

impl Desktop {
    #[cfg_attr(not(any(target_os = "linux", target_os = "freebsd")), allow(dead_code))]
    pub const fn name(self) -> &'static str {
        match self {
            Desktop::Cosmic => "COSMIC",
            Desktop::Hyprland => "Hyprland",
            Desktop::Sway => "Sway",
            Desktop::Niri => "Niri",
            Desktop::River => "River",
            Desktop::Labwc => "Labwc",
            Desktop::Wayfire => "Wayfire",
            Desktop::Dwl => "dwl",
            Desktop::MangoWc => "MangoWC",
            Desktop::Gamescope => "gamescope",
            Desktop::Kde => "KDE Plasma",
            Desktop::Gnome => "GNOME",
            Desktop::Xfce => "XFCE",
            Desktop::Cinnamon => "Cinnamon",
            Desktop::Mate => "MATE",
            Desktop::Lxqt => "LXQt",
            Desktop::Budgie => "Budgie",
            Desktop::Pantheon => "Pantheon",
            Desktop::Deepin => "Deepin",
            Desktop::Enlightenment => "Enlightenment",
            Desktop::I3 => "i3",
            Desktop::Bspwm => "bspwm/sxhkd",
            Desktop::Awesome => "AwesomeWM",
            Desktop::Openbox => "Openbox",
            Desktop::Qtile => "Qtile",
            Desktop::Fluxbox => "Fluxbox",
            Desktop::Xmonad => "XMonad",
            Desktop::Dwm => "dwm",
            Desktop::Unknown => "unknown",
        }
    }

    /// Whether this compositor only runs on Wayland (never X11), even if `WAYLAND_DISPLAY` is unset (e.g. over SSH).
    #[cfg_attr(not(any(target_os = "linux", target_os = "freebsd")), allow(dead_code))]
    pub const fn is_wayland_only(self) -> bool {
        matches!(
            self,
            Desktop::Cosmic
                | Desktop::Hyprland
                | Desktop::Sway
                | Desktop::Niri
                | Desktop::River
                | Desktop::Labwc
                | Desktop::Wayfire
                | Desktop::Dwl
                | Desktop::MangoWc
                | Desktop::Gamescope
        )
    }

    /// Whether this DE/WM typically provides an `org.freedesktop.portal.GlobalShortcuts` backend on Wayland.
    #[cfg_attr(not(any(target_os = "linux", target_os = "freebsd")), allow(dead_code))]
    pub const fn supports_global_shortcuts_portal(self) -> bool {
        matches!(
            self,
            Desktop::Kde
                | Desktop::Gnome
                | Desktop::Hyprland
                | Desktop::Budgie
                | Desktop::Enlightenment
                | Desktop::Unknown
        )
    }

    /// Optional Arch/distro portal backend package hint for Wayland GlobalShortcuts.
    #[cfg_attr(not(any(target_os = "linux", target_os = "freebsd")), allow(dead_code))]
    pub const fn portal_package_hint(self) -> Option<&'static str> {
        match self {
            Desktop::Kde => Some("xdg-desktop-portal-kde"),
            Desktop::Gnome => Some("xdg-desktop-portal-gnome"),
            Desktop::Hyprland => Some("xdg-desktop-portal-hyprland"),
            _ => None,
        }
    }

    /// Concise, exact configuration snippet or command to bind `rgxy --toggle`.
    #[cfg_attr(not(any(target_os = "linux", target_os = "freebsd")), allow(dead_code))]
    pub const fn shortcut_hint(self) -> &'static str {
        match self {
            Desktop::Cosmic => "rgxy --register-shortcut alt+space",
            Desktop::Hyprland => {
                "~/.config/hypr/hyprland.conf: bind = ALT, space, exec, rgxy --toggle"
            }
            Desktop::Sway => "~/.config/sway/config: bindsym Mod1+space exec rgxy --toggle",
            Desktop::Niri => {
                "~/.config/niri/config.kdl (binds {}): Alt+Space { spawn \"rgxy\" \"--toggle\"; }"
            }
            Desktop::River => {
                "~/.config/river/init: riverctl map normal Alt Space spawn 'rgxy --toggle'"
            }
            Desktop::Labwc => {
                "~/.config/labwc/rc.xml: <keybind key=\"A-space\"><action name=\"Execute\" command=\"rgxy --toggle\"/></keybind>"
            }
            Desktop::Wayfire => {
                "~/.config/wayfire.ini ([command]): binding_rgxy = <alt> <space> / command_rgxy = rgxy --toggle"
            }
            Desktop::Dwl | Desktop::MangoWc => {
                "bind `rgxy --toggle` in your compositor config (no GlobalShortcuts portal)"
            }
            Desktop::Gamescope => {
                "bind `rgxy --toggle` in your host compositor config (gamescope has no GlobalShortcuts portal)"
            }
            Desktop::Kde => {
                "rgxy --register-shortcut alt+space (or System Settings -> Shortcuts / xdg-desktop-portal-kde)"
            }
            Desktop::Gnome => {
                "Settings -> Keyboard -> Custom Shortcuts: `rgxy --toggle` (or xdg-desktop-portal-gnome on GNOME 48+)"
            }
            Desktop::Xfce => {
                "xfconf-query -c xfce4-keyboard-shortcuts -p '/commands/custom/<Alt>space' -n -t string -s 'rgxy --toggle'"
            }
            Desktop::Cinnamon => "System Settings -> Keyboard -> Custom Shortcuts: `rgxy --toggle`",
            Desktop::Mate => "Control Center -> Keyboard Shortcuts -> Add: `rgxy --toggle`",
            Desktop::Lxqt => "Preferences -> Shortcut Keys -> Add: `rgxy --toggle`",
            Desktop::Budgie => "Budgie Settings -> Keyboard -> Custom Shortcuts: `rgxy --toggle`",
            Desktop::Pantheon => {
                "System Settings -> Keyboard -> Shortcuts -> Custom: `rgxy --toggle`"
            }
            Desktop::Deepin => "Control Center -> Keyboard -> Custom Shortcut: `rgxy --toggle`",
            Desktop::Enlightenment => "Settings -> Input -> Key Bindings -> Add: `rgxy --toggle`",
            Desktop::I3 => {
                "~/.config/i3/config: bindsym Mod1+space exec --no-startup-id rgxy --toggle"
            }
            Desktop::Bspwm => "~/.config/sxhkd/sxhkdrc: alt + space -> rgxy --toggle",
            Desktop::Awesome => {
                "~/.config/awesome/rc.lua: awful.key({\"Mod1\"}, \"space\", function() awful.spawn(\"rgxy --toggle\") end)"
            }
            Desktop::Openbox => {
                "~/.config/openbox/rc.xml: <keybind key=\"A-space\"><action name=\"Execute\"><command>rgxy --toggle</command></action></keybind>"
            }
            Desktop::Qtile => {
                "~/.config/qtile/config.py: Key([\"mod1\"], \"space\", lazy.spawn(\"rgxy --toggle\"))"
            }
            Desktop::Fluxbox => "~/.fluxbox/keys: Mod1 space :Exec rgxy --toggle",
            Desktop::Xmonad => {
                "~/.config/xmonad/xmonad.hs: ((mod1Mask, xK_space), spawn \"rgxy --toggle\")"
            }
            Desktop::Dwm => "config.h: bind `rgxy --toggle` with spawn()",
            Desktop::Unknown => "bind `rgxy --toggle` in your compositor or WM keyboard settings",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compositor_sockets_take_precedence() {
        assert_eq!(
            detect_from(&EnvFacts {
                hyprland_sig: Some("abc"),
                xdg_current_desktop: Some("GNOME"),
                ..Default::default()
            }),
            Desktop::Hyprland
        );
        assert_eq!(
            detect_from(&EnvFacts {
                swaysock: Some("/run/user/1000/sway-ipc.sock"),
                ..Default::default()
            }),
            Desktop::Sway
        );
        assert_eq!(
            detect_from(&EnvFacts {
                niri_socket: Some("/run/user/1000/niri.sock"),
                ..Default::default()
            }),
            Desktop::Niri
        );
        assert_eq!(
            detect_from(&EnvFacts {
                labwc_pid: Some("1234"),
                ..Default::default()
            }),
            Desktop::Labwc
        );
        assert_eq!(
            detect_from(&EnvFacts {
                i3sock: Some("/tmp/i3.sock"),
                ..Default::default()
            }),
            Desktop::I3
        );
        assert_eq!(
            detect_from(&EnvFacts {
                bspwm_socket: Some("/tmp/bspwm.sock"),
                ..Default::default()
            }),
            Desktop::Bspwm
        );
    }

    #[test]
    fn desktop_tokens_and_fallbacks_resolve_cleanly() {
        let cases = [
            ("ubuntu:GNOME", Desktop::Gnome),
            ("pop:COSMIC", Desktop::Cosmic),
            ("X-Cinnamon", Desktop::Cinnamon),
            ("KDE", Desktop::Kde),
            ("XFCE", Desktop::Xfce),
            ("MATE", Desktop::Mate),
            ("LXQt", Desktop::Lxqt),
            ("Budgie:GNOME", Desktop::Budgie),
            ("river", Desktop::River),
            ("wayfire", Desktop::Wayfire),
            ("MangoWC", Desktop::MangoWc),
            ("Awesome", Desktop::Awesome),
            ("openbox", Desktop::Openbox),
            ("qtile", Desktop::Qtile),
        ];
        for (raw, want) in cases {
            assert_eq!(
                detect_from(&EnvFacts {
                    xdg_current_desktop: Some(raw),
                    ..Default::default()
                }),
                want,
                "{raw}"
            );
        }
        assert_eq!(
            detect_from(&EnvFacts {
                kde_full_session: Some("true"),
                ..Default::default()
            }),
            Desktop::Kde
        );
        assert_eq!(
            detect_from(&EnvFacts {
                cosmic_dir_exists: true,
                ..Default::default()
            }),
            Desktop::Cosmic
        );
        assert_eq!(
            detect_from(&EnvFacts {
                cosmic_dir_exists: true,
                running: &["systemd", "niri"],
                ..Default::default()
            }),
            Desktop::Niri
        );
        assert_eq!(detect_from(&EnvFacts::default()), Desktop::Unknown);
    }

    #[test]
    fn portal_support_and_hints_are_populated() {
        assert!(Desktop::Kde.supports_global_shortcuts_portal());
        assert!(Desktop::Gnome.supports_global_shortcuts_portal());
        assert!(Desktop::Hyprland.supports_global_shortcuts_portal());
        assert!(!Desktop::Cosmic.supports_global_shortcuts_portal());
        assert!(!Desktop::Sway.supports_global_shortcuts_portal());
        assert!(!Desktop::Niri.supports_global_shortcuts_portal());
        assert!(!Desktop::Gamescope.supports_global_shortcuts_portal());
        assert!(Desktop::Gamescope.is_wayland_only());
        for de in [
            Desktop::Cosmic,
            Desktop::Hyprland,
            Desktop::Sway,
            Desktop::Niri,
            Desktop::River,
            Desktop::Labwc,
            Desktop::Wayfire,
            Desktop::Gamescope,
            Desktop::Kde,
            Desktop::Gnome,
            Desktop::Xfce,
            Desktop::Cinnamon,
            Desktop::Mate,
            Desktop::Lxqt,
            Desktop::I3,
            Desktop::Bspwm,
            Desktop::Awesome,
            Desktop::Openbox,
            Desktop::Qtile,
        ] {
            assert!(
                de.shortcut_hint().contains("rgxy"),
                "{de:?} hint missing rgxy"
            );
        }
    }

    #[test]
    fn gamescope_and_unlisted_desktops_do_not_fall_back_to_host_procs() {
        assert_eq!(
            detect_from(&EnvFacts {
                wayland_display: Some("gamescope-0"),
                running: &["cosmic-comp"],
                cosmic_dir_exists: true,
                ..Default::default()
            }),
            Desktop::Gamescope
        );
        assert_eq!(
            detect_from(&EnvFacts {
                xdg_current_desktop: Some("gamescope"),
                running: &["cosmic-comp"],
                ..Default::default()
            }),
            Desktop::Gamescope
        );
        assert_eq!(
            detect_from(&EnvFacts {
                xdg_current_desktop: Some("wlroots"),
                running: &["cosmic-comp"],
                cosmic_dir_exists: true,
                ..Default::default()
            }),
            Desktop::Unknown
        );
        assert_eq!(
            detect_from(&EnvFacts {
                desktop_session: Some("cage"),
                running: &["cosmic-comp"],
                cosmic_dir_exists: true,
                ..Default::default()
            }),
            Desktop::Unknown
        );
        // Generic session tokens and unset env (e.g. SSH) still probe running compositors.
        assert_eq!(
            detect_from(&EnvFacts {
                xdg_current_desktop: Some("wayland"),
                running: &["cosmic-comp"],
                ..Default::default()
            }),
            Desktop::Cosmic
        );
        assert_eq!(
            detect_from(&EnvFacts {
                running: &["cosmic-comp"],
                ..Default::default()
            }),
            Desktop::Cosmic
        );
    }
}
