// SPDX-License-Identifier: AGPL-3.0-only

//! `rgxy --doctor`: read-only health table for launcher stores, index, daemon, and themes.

use std::path::{Path, PathBuf};

use rgy_proto::endpoint::Endpoint;

use crate::{local, mru, queries, settings_store, stars};

const STORE_COLUMN: usize = 9;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Missing,
    Reads(String),
    Note(String),
    Unreadable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub store: &'static str,
    pub path: Option<PathBuf>,
    pub verdict: Verdict,
}

/// Checks existence via `metadata` before calling `read`, because store loaders absorb `NotFound`.
pub fn verdict_of<T>(
    path: Option<&Path>,
    read: impl Fn(&Path) -> Result<T, std::io::Error>,
    fact: impl Fn(&T) -> String,
) -> (Option<PathBuf>, Verdict) {
    let Some(path) = path else {
        return (None, Verdict::Unreadable("no cache directory".to_string()));
    };
    let place = Some(path.to_path_buf());
    match std::fs::metadata(path) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return (place, Verdict::Missing);
        }
        Err(err) => return (place, Verdict::Unreadable(err.to_string())),
    }
    match read(path) {
        Ok(value) => (place, Verdict::Reads(fact(&value))),
        Err(err) => (place, Verdict::Unreadable(err.to_string())),
    }
}

/// Formats findings as aligned columns.
pub fn lines(findings: &[Finding]) -> Vec<String> {
    let store = findings
        .iter()
        .map(|finding| finding.store.len())
        .max()
        .unwrap_or(0)
        .max(STORE_COLUMN);
    let place = findings
        .iter()
        .map(|finding| match &finding.path {
            Some(path) => path.display().to_string().len(),
            None => 0,
        })
        .max()
        .unwrap_or(0);
    findings
        .iter()
        .map(|finding| {
            let where_ = match &finding.path {
                Some(path) => path.display().to_string(),
                None => String::new(),
            };
            let verdict = match &finding.verdict {
                Verdict::Missing => "missing".to_string(),
                Verdict::Reads(fact) => format!("reads ({fact})"),
                Verdict::Note(note) => note.clone(),
                Verdict::Unreadable(reason) => format!("unreadable: {reason}"),
            };
            format!("{:<store$}  {:<place$}  {verdict}", finding.store, where_)
        })
        .collect()
}

/// Counts `Verdict::Unreadable` findings.
pub fn faults(findings: &[Finding]) -> usize {
    findings
        .iter()
        .filter(|finding| matches!(finding.verdict, Verdict::Unreadable(_)))
        .count()
}

pub fn findings() -> Vec<Finding> {
    let mut out = Vec::new();

    let (path, verdict) = verdict_of(
        settings_store::store_path().as_deref(),
        settings_store::load,
        |_| "settings".to_string(),
    );
    // Surface unknown keys in hand-edited settings.tsv.
    let verdict = match (&path, verdict) {
        (Some(p), Verdict::Reads(fact)) => {
            let problems = std::fs::read_to_string(p)
                .ok()
                .map(|text| rgy_launcher::Settings::parse_with_problems(&text).1)
                .unwrap_or_default();
            if problems.is_empty() {
                Verdict::Reads(fact)
            } else {
                Verdict::Reads(format!("{fact}; {}", problems.join("; ")))
            }
        }
        (_, verdict) => verdict,
    };
    out.push(Finding {
        store: "settings",
        path,
        verdict,
    });

    // Read-only check for refused settings.json overrides.
    {
        let json = settings_store::store_path().map(|p| settings_store::json_path(&p));
        let problems = match &json {
            Some(p) => crate::settings_json::read(p).problems,
            None => Vec::new(),
        };
        let verdict = if problems.is_empty() {
            Verdict::Note("no refusals".to_string())
        } else {
            Verdict::Note(problems.join("; "))
        };
        out.push(Finding {
            store: "json",
            path: json,
            verdict,
        });
    }

    let (path, verdict) = verdict_of(stars::store_path().as_deref(), stars::load, |stars| {
        format!("{} starred", stars.len())
    });
    out.push(Finding {
        store: "stars",
        path,
        verdict,
    });

    let (path, verdict) = verdict_of(queries::store_path().as_deref(), queries::load, |queries| {
        format!("{} queries", queries.len())
    });
    out.push(Finding {
        store: "queries",
        path,
        verdict,
    });

    let (path, verdict) = verdict_of(mru::store_path().as_deref(), mru::load, |history| {
        format!("{} recent", history.len())
    });
    out.push(Finding {
        store: "mru",
        path,
        verdict,
    });

    // Check index blob at `local::default_root()` (same lookup as fallback).
    let (index, orphan_finding) = match local::default_root() {
        Some(root) => {
            let local_blob = rgy_name_core::persist::default_index_path(&root);
            let (blob, origin) = crate::index_info::readable_blob_with_origin(&local_blob);
            let verdict = match rgy_name_core::persist::measure(&blob) {
                Some((_, entries, bytes, _)) => {
                    let origin = origin.label(rgy_launcher::text::Lang::English);
                    Verdict::Reads(format!("{entries} entries, {bytes} bytes [{origin}]"))
                }
                None if blob.exists() => {
                    Verdict::Unreadable("not this program's index".to_string())
                }
                None => Verdict::Missing,
            };
            let (orphan_count, orphan_bytes) = crate::index_info::orphan_caches(&local_blob);
            let orphan_note = if orphan_count > 0 {
                Some(Finding {
                    store: "index-cache",
                    path: local_blob.parent().map(std::path::Path::to_path_buf),
                    verdict: Verdict::Note(format!(
                        "{orphan_count} other .idx ({})",
                        rgy_launcher::settings::size_text(orphan_bytes)
                    )),
                })
            } else {
                None
            };
            (
                Finding {
                    store: "index",
                    path: Some(blob),
                    verdict,
                },
                orphan_note,
            )
        }
        None => (
            Finding {
                store: "index",
                path: None,
                verdict: Verdict::Note("no home folder: nothing to index".to_string()),
            },
            None,
        ),
    };
    out.push(index);
    if let Some(orphan) = orphan_finding {
        out.push(orphan);
    }

    // The programs this launcher runs by name.
    for binary in PATH_BINARIES {
        out.push(Finding {
            store: binary,
            path: None,
            verdict: match on_path(binary) {
                Some(found) => Verdict::Note(found.display().to_string()),
                None => Verdict::Note("not on PATH".to_string()),
            },
        });
    }

    // Endpoint implements `Debug` (not `Display`) with the registered name.
    let daemon = match Endpoint::registered() {
        Some(endpoint) => Verdict::Note(format!("{endpoint:?}")),
        None => Verdict::Note("not registered".to_string()),
    };
    out.push(Finding {
        store: "daemon",
        path: None,
        verdict: daemon,
    });

    // Report custom themes refused by the theme gate (read-only).
    {
        let (custom, problems) = crate::custom_themes::load_all_with_problems();
        let mut notes: Vec<String> = vec![format!("{} custom themes", custom.len())];
        notes.extend(problems.iter().cloned());
        out.push(Finding {
            store: "theme",
            path: crate::custom_themes::themes_dir(),
            verdict: Verdict::Note(notes.join("; ")),
        });
    }

    // Report Wayland session, shortcut mechanism, and clipboard helper status as a note.
    #[cfg(target_os = "linux")]
    {
        let desktop = crate::desktop_env::detect();
        let wayland = crate::wayland::is_wayland_session();
        let kde_bound =
            desktop == crate::desktop_env::Desktop::Kde && crate::kde_shortcut::is_registered();
        let cosmic_bound = desktop == crate::desktop_env::Desktop::Cosmic
            && crate::cosmic_shortcut::is_registered();
        let mode = if cosmic_bound || desktop == crate::desktop_env::Desktop::Cosmic {
            "COSMIC config"
        } else if kde_bound {
            "KDE kglobalaccel"
        } else if !wayland && !desktop.is_wayland_only() {
            "X11"
        } else if desktop.supports_global_shortcuts_portal() {
            "portal"
        } else {
            "manual bind"
        };
        let portal_pkg = if (wayland || desktop.is_wayland_only()) && mode == "portal" {
            desktop
                .portal_package_hint()
                .map(|pkg| format!(" [portal pkg: {pkg}]"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        out.push(Finding {
            store: "desktop",
            path: None,
            verdict: Verdict::Note(format!(
                "{} ({mode}): {}{portal_pkg}",
                desktop.name(),
                desktop.shortcut_hint()
            )),
        });
        out.push(Finding {
            store: "wayland",
            path: None,
            verdict: Verdict::Note(wayland_note_for_session(
                wayland,
                dbus_session_available() || gdbus_on_path(),
                cosmic_bound,
                kde_bound,
                desktop.supports_global_shortcuts_portal(),
                on_path("wl-copy").is_some() && on_path("wl-paste").is_some(),
            )),
        });
        if let Ok(raw) = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches")
            && let Ok(max_w) = raw.trim().parse::<usize>()
        {
            let budget = (max_w / 4).clamp(1_024, 65_536);
            let note = if max_w < 32_768 {
                format!(
                    "max_user_watches={max_w} (searchd cap {budget}; low limit — consider raising fs.inotify.max_user_watches)"
                )
            } else {
                format!(
                    "max_user_watches={max_w} (searchd courtesy cap {budget}, heavy dirs pruned)"
                )
            };
            out.push(Finding {
                store: "inotify",
                path: None,
                verdict: Verdict::Note(note),
            });
        }
    }

    out
}

/// Formats the Linux hotkey note (portable for testing).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn wayland_note(wayland: bool, gdbus: bool) -> String {
    match (wayland, gdbus) {
        // Only gdbus presence is checked here; bind outcome is reported in the UI.
        (true, true) => "yes; gdbus present — the GlobalShortcuts portal is attempted at launch; its bind outcome is on the field line".to_string(),
        (true, false) => "yes; gdbus absent: bind `rgxy --toggle` in the compositor".to_string(),
        (false, _) => "no; the X11 grab holds the hotkey".to_string(),
    }
}

#[allow(dead_code)]
pub fn wayland_note_full(wayland: bool, gdbus: bool, cosmic_bound: bool, wl_clip: bool) -> String {
    wayland_note_with_portal(wayland, gdbus, cosmic_bound, true, wl_clip)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn wayland_note_with_portal(
    wayland: bool,
    gdbus: bool,
    cosmic_bound: bool,
    portal_supported: bool,
    wl_clip: bool,
) -> String {
    wayland_note_for_session(
        wayland,
        gdbus,
        cosmic_bound,
        false,
        portal_supported,
        wl_clip,
    )
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn wayland_note_for_session(
    wayland: bool,
    portal_bus: bool,
    cosmic_bound: bool,
    kde_bound: bool,
    portal_supported: bool,
    wl_clip: bool,
) -> String {
    if !wayland {
        if kde_bound {
            return String::from("no; KDE shortcut bound (`rgxy --toggle` via kglobalaccel)");
        }
        return wayland_note(false, portal_bus);
    }
    let hotkey = if cosmic_bound {
        "COSMIC shortcut bound (`rgxy --toggle`)"
    } else if kde_bound {
        "KDE shortcut bound (`rgxy --toggle` via kglobalaccel)"
    } else if !portal_supported {
        "manual bind: bind `rgxy --toggle` in your compositor config (no GlobalShortcuts portal)"
    } else if portal_bus {
        "D-Bus session present — GlobalShortcuts portal attempted at launch"
    } else {
        "D-Bus session absent: bind `rgxy --toggle` in the compositor"
    };
    let clip = if wl_clip {
        "wl-copy/wl-paste present"
    } else {
        "wl-copy/wl-paste absent (plot image copy needs wl-copy)"
    };
    format!("yes; {hotkey}; {clip}")
}

#[cfg(target_os = "linux")]
fn dbus_session_available() -> bool {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .is_some_and(|dir| std::path::Path::new(&dir).join("bus").exists())
}

#[cfg(target_os = "linux")]
fn gdbus_on_path() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join("gdbus").is_file())
}

/// The programs this launcher may run by name.
const PATH_BINARIES: [&str; 4] = ["searchctl", "rgx", "fzf", "sk"];

/// Where `name` would be found on PATH, or `None` when it is not there.
fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let extensions: &[&str] = if cfg!(windows) {
        &["exe", "cmd", "bat"]
    } else {
        &[]
    };
    std::env::split_paths(&path).find_map(|dir| {
        let direct = dir.join(name);
        if direct.is_file() {
            return Some(direct);
        }
        extensions
            .iter()
            .map(|extension| dir.join(format!("{name}.{extension}")))
            .find(|candidate| candidate.is_file())
    })
}

/// Prints the report; returns exit code 1 iff any finding is unreadable.
pub fn run() -> std::process::ExitCode {
    let findings = findings();
    for line in lines(&findings) {
        println!("{line}");
    }
    if faults(&findings) == 0 {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rgxy-doctor-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the scratch directory");
        dir
    }

    #[test]
    fn the_wayland_note_names_the_mechanism_and_the_way_out() {
        let with = wayland_note(true, true);
        assert!(with.contains("portal"), "{with}");
        let without = wayland_note(true, false);
        assert!(without.contains("rgxy --toggle"), "{without}");
        let x11 = wayland_note(false, false);
        assert!(x11.contains("X11"), "{x11}");
        assert_eq!(
            wayland_note(false, true),
            x11,
            "gdbus is nothing without a session"
        );
    }

    #[test]
    fn a_store_that_is_not_there_is_missing_and_not_a_fault() {
        let dir = scratch("missing");
        let (path, verdict) = verdict_of(Some(&dir.join("nothing.tsv")), stars::load, |_| {
            String::from("unused")
        });
        assert_eq!(path, Some(dir.join("nothing.tsv")), "the place is named");
        assert_eq!(verdict, Verdict::Missing);
        assert_eq!(
            faults(&[Finding {
                store: "stars",
                path,
                verdict,
            }]),
            0,
            "missing is not a fault"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_store_that_reads_says_what_it_holds() {
        let dir = scratch("reads");
        let path = dir.join("stars.tsv");
        let mut written = rgy_launcher::Stars::new();
        assert!(written.add("/a/notes.txt"), "the star is added");
        std::fs::write(&path, stars::render(&written)).expect("the store");
        let (_, verdict) = verdict_of(Some(&path), stars::load, |stars| {
            format!("{} starred", stars.len())
        });
        assert_eq!(verdict, Verdict::Reads("1 starred".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reader_that_absorbs_a_missing_file_does_not_hide_it() {
        let dir = scratch("absorbs");
        let path = dir.join("stars.tsv");
        assert!(
            stars::load(&path).is_ok(),
            "the store absorbs the missing file, which is why the report asks the disk"
        );
        let (_, verdict) = verdict_of(Some(&path), stars::load, |stars| {
            format!("{} starred", stars.len())
        });
        assert_eq!(verdict, Verdict::Missing);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_store_that_cannot_be_read_is_a_fault_and_says_why() {
        let dir = scratch("unreadable");
        // Directory in place of a file cannot be read.
        let path = dir.join("stars.tsv");
        std::fs::create_dir_all(&path).expect("a directory in the file's place");
        let (_, verdict) = verdict_of(Some(&path), stars::load, |_| String::from("unused"));
        match &verdict {
            Verdict::Unreadable(reason) => {
                assert!(!reason.is_empty(), "the reason is a sentence: {reason:?}");
            }
            other => panic!("a directory read as a file is unreadable, not {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_store_with_no_place_at_all_is_a_fault() {
        let (path, verdict) = verdict_of::<()>(None, |_| Ok(()), |_| String::new());
        assert_eq!(path, None, "there is no place to name");
        assert_eq!(
            verdict,
            Verdict::Unreadable("no cache directory".to_string())
        );
    }

    #[test]
    fn the_report_lines_up_and_names_every_store() {
        let findings = vec![
            Finding {
                store: "settings",
                path: Some(PathBuf::from("/cache/rgy/settings.tsv")),
                verdict: Verdict::Reads("settings".to_string()),
            },
            Finding {
                store: "stars",
                path: Some(PathBuf::from("/cache/rgy/stars.tsv")),
                verdict: Verdict::Missing,
            },
            Finding {
                store: "daemon",
                path: None,
                verdict: Verdict::Note("not registered".to_string()),
            },
        ];
        let lines = lines(&findings);
        assert_eq!(lines.len(), 3, "one line a store");
        for (line, finding) in lines.iter().zip(&findings) {
            assert!(
                line.starts_with(finding.store),
                "the line names its store: {line:?}"
            );
        }
        assert!(lines[0].ends_with("reads (settings)"), "{:?}", lines[0]);
        assert!(lines[1].ends_with("missing"), "{:?}", lines[1]);
        assert!(lines[2].ends_with("not registered"), "{:?}", lines[2]);
        let at: Vec<usize> = lines
            .iter()
            .filter_map(|line| line.find("/cache/"))
            .collect();
        assert_eq!(at.len(), 2, "two of the three lines carry a path");
        assert_eq!(at[0], at[1], "the paths are one column");
    }

    #[test]
    fn wayland_note_reports_no_portal_compositors_without_claiming_portal() {
        let note = wayland_note_with_portal(true, true, false, false, true);
        assert!(note.contains("no GlobalShortcuts portal"), "{note}");
        assert!(!note.contains("attempted at launch"), "{note}");
        assert!(note.contains("wl-copy/wl-paste present"), "{note}");

        let gnome = wayland_note_with_portal(true, true, false, true, true);
        assert!(
            gnome.contains("GlobalShortcuts portal attempted at launch"),
            "{gnome}"
        );
        assert!(!gnome.contains("COSMIC shortcut bound"), "{gnome}");
    }
}
