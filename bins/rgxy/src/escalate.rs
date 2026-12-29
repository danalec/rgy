// SPDX-License-Identifier: AGPL-3.0-only

//! Asking the platform for the rights the stop did not have.
//!
//! The panel's advanced row runs `rgy-autostart stop --all`, and that tool
//! asks the Windows service `rgy-searchd` to stop. A service is the one
//! thing the tool does not own: `sc stop` is refused to a user without
//! administrator rights, so the row could not free the very binaries it
//! exists to free.
//!
//! The rule here is **the normal path first**. A user who already has the
//! rights never sees a UAC prompt: the tool is run, and it is only when the
//! run is refused, on Windows, that the same tool with the same arguments is
//! asked for again as the administrator.
//!
//! Two things are decided by pure functions, because a decision that can
//! only be tested by stopping the user's daemon is a decision nobody tests:
//! [`should_elevate`] says whether a refused run is worth an elevation (the
//! platform's, and nothing about the tool's own answer beyond its exit), and
//! [`outcome`] says what the user is told once the elevated run has finished
//! — from what is actually free, and never from what the elevated child said.
//!
//! **The elevated child has no pipe of ours.** `Start-Process` hands its
//! standard streams to a new console, so nothing it printed comes back. What
//! comes back is the effect: the service's state, and whether a `searchd` of
//! this installation is still running. A stop whose child exited without a
//! word is a stop that has to be measured, and a measured stop is what the
//! note reports.

use std::path::Path;

use rgy_launcher::text::{Lang, Text};

/// Where a stop is asked.
///
/// The platform, and not `cfg!(windows)`, because the decision is a pure
/// function the tests call on every host: a test that had to be compiled on
/// Windows to check the Windows rule would be a rule nobody checks on Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Windows: the UAC prompt, `Start-Process -Verb RunAs`.
    Windows,
    /// Everything else: the user runs the command, or has the rights.
    Other,
}

impl Platform {
    /// The platform this build runs on.
    pub fn here() -> Platform {
        if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Other
        }
    }
}

/// Whether a run of the tool that did not do what was asked is worth
/// asking again as the administrator.
///
/// Windows only: `sudo`, `doas` and `pkexec` are not a prompt the user is
/// already looking at, and a launcher that asked for a password in a window
/// with no terminal would hang behind a question nobody can answer. And
/// **only a refusal**: a run that succeeded is a run, and a user with the
/// rights is never shown a prompt.
pub fn should_elevate(platform: Platform, succeeded: bool) -> bool {
    matches!(platform, Platform::Windows) && !succeeded
}

/// What was left after the elevated run had its chance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Freed {
    /// The service's state was read and it is not running. `None` is a
    /// service state that could not be read — that is not a proof of
    /// anything, so it is not a success either.
    pub service_said: Option<bool>,
    /// The `searchd` images of this installation that were still there when
    /// the wait ran out, by image name. Empty is every one of them gone.
    pub images: Vec<String>,
}

impl Freed {
    /// The answer for a machine this module knows nothing about, and for
    /// every host that is not Windows: there is no service to read and no
    /// measurement to make. It is what a build whose `measure` has no
    /// platform branch answers with, and the tests use it as the reading
    /// that claims nothing.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn unstoppable() -> Freed {
        Freed {
            service_said: None,
            images: Vec::new(),
        }
    }

    /// Whether the service is known to be stopped.
    pub fn service_free(&self) -> bool {
        self.service_said == Some(true)
    }

    /// Whether every `searchd` of this installation is gone.
    pub fn every_image_free(&self) -> bool {
        self.images.is_empty()
    }

    /// Whether the machine has nothing left to free.
    pub fn everything_free(&self) -> bool {
        self.service_free() && self.every_image_free()
    }
}

/// What the user is told after an elevated stop.
///
/// The whole sentence is about the **effect**, because the elevated child
/// has no pipe of ours: a note that repeated what the child printed would
/// be reporting a claim nobody read. Four things can be true, and each one
/// has its own sentence, so a stop that freed the service and left a daemon
/// behind does not read like a stop that freed everything.
///
/// `refused` says the elevation itself did not happen — the user dismissed
/// the prompt, or the platform refused to raise one. Then nothing was
/// measured that is worth claiming: the note says the elevation was refused
/// and names the command to run by hand.
pub fn outcome(freed: &Freed, refused: bool, lang: Lang) -> String {
    let words = Text::for_lang(lang);
    if refused {
        return format!(
            "{} {}",
            words.elevation_refused,
            manual_command_sentence(lang)
        );
    }
    match (freed.service_free(), freed.every_image_free()) {
        (true, true) => words.elevation_everything_free.to_string(),
        (false, false) => format!(
            "{} {}",
            words.elevation_neither_free,
            still_running(&freed.images, lang)
        ),
        (true, false) => format!(
            "{} {}",
            words.elevation_service_free_only,
            still_running(&freed.images, lang)
        ),
        (false, true) => format!(
            "{} {}",
            words.elevation_images_free_only, words.elevation_service_not_free
        ),
    }
}

/// The `searchd` images still there, in the user's words.
///
/// The image names are the platform's own spellings, and a note that named
/// none of them would leave the user with a stop that says "something" is
/// still running.
fn still_running(images: &[String], lang: Lang) -> String {
    let words = Text::for_lang(lang);
    if images.is_empty() {
        words.elevation_no_image_left.to_string()
    } else {
        format!("{} {}", words.elevation_still_running, images.join(", "))
    }
}

/// The sentence that names the command a person can run by hand.
///
/// It is the command the refusal has always named: the service is the one
/// step the tool cannot take, and `sc stop` as an administrator is the one
/// line that takes it. It is named in one place — when the elevation itself
/// did not happen ([`outcome`]) — and `sc` is a Windows program: on a host
/// with no elevator the answer is [`refused`], which never names it.
pub fn manual_command_sentence(lang: Lang) -> String {
    format!(
        "{} sc stop {}",
        Text::for_lang(lang).elevation_run_by_hand,
        SERVICE
    )
}

/// What a refused stop is told as on a host with no administrator to ask.
///
/// `rgy-autostart stop` is the user's own tool there, and what it said is
/// the whole answer. The launcher has words for one case only: a tool that
/// refused and said nothing at all, which would otherwise leave the line
/// under the field empty — a key that does nothing and says nothing.
///
/// Both faces used to append "as administrator, run: sc stop rgy-searchd"
/// to every refusal, and reached that branch only where there is no
/// administrator and no `sc`: the window elevates instead on Windows, and
/// the terminal wrapped the machine's own sentence in it. A test on each
/// held that as the rule until 2026-12-26.
pub fn refused(lang: Lang, said: &str) -> String {
    if said.is_empty() {
        Text::for_lang(lang).daemon_stop_refused.to_string()
    } else {
        said.to_string()
    }
}

/// The Windows service this installation's package registers.
pub const SERVICE: &str = "rgy-searchd";

/// The PowerShell that raises the prompt, and its arguments for `tool`.
///
/// `Start-Process -Verb RunAs` is the shell's own `ShellExecuteW` with the
/// `runas` verb; the launcher has no binding of its own and this crate
/// would not gain one for one call (the owner decides a dependency, not
/// this module). `-Wait` is what makes the elevated run finish before the
/// effect is measured, and `-WindowStyle Hidden` keeps the console the
/// child would flash off the screen.
///
/// `-ArgumentList` takes a PowerShell array `@('stop','--all')`: each element
/// is single-quoted, and any argument containing whitespace is double-quoted
/// inside so PowerShell's process launch preserves spaces as one argument. The
/// tool is a path with spaces in it often enough (`C:\Program Files\...`)
/// and `-FilePath` takes it as one value.
///
/// Only Windows builds call it: the elevation is the platform's `runas`
/// verb and no other host has one. The attribute is what keeps a Unix build
/// honest — `-D warnings` there would otherwise refuse the tree over a
/// function that is unreachable on that platform by design, and the tests
/// below still hold its shape on every host.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn elevated_args(tool: &Path, args: &[&str]) -> Vec<String> {
    let listed = args
        .iter()
        .map(|arg| {
            let inner = if arg.chars().any(char::is_whitespace) {
                format!("\"{}\"", arg.replace('"', "\\\""))
            } else {
                (*arg).to_string()
            };
            format!("'{}'", inner.replace('\'', "''"))
        })
        .collect::<Vec<_>>()
        .join(",");
    vec![
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-Command".to_string(),
        format!(
            "Start-Process -Verb RunAs -Wait -WindowStyle Hidden \
             -FilePath '{}' -ArgumentList @({listed})",
            tool.display().to_string().replace('\'', "''")
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The four combinations of what an elevated stop left behind, each
    /// with its own sentence: everything free, the service still up, an
    /// image still there, and both.
    #[test]
    fn the_note_says_what_is_free_and_what_is_not() {
        let words = Text::for_lang(Lang::English);
        // Everything free.
        let all = Freed {
            service_said: Some(true),
            images: Vec::new(),
        };
        assert!(all.everything_free());
        let note = outcome(&all, false, Lang::English);
        assert!(note.contains(words.elevation_everything_free), "{note}");
        assert!(
            !note.contains("still"),
            "nothing is claimed to remain: {note}"
        );

        // The service is still running.
        let service = Freed {
            service_said: Some(false),
            images: Vec::new(),
        };
        assert!(!service.everything_free());
        let note = outcome(&service, false, Lang::English);
        assert!(note.contains(words.elevation_service_not_free), "{note}");
        assert!(note.contains(words.elevation_images_free_only), "{note}");
        assert!(!note.contains(SERVICE), "the image list is empty: {note}");

        // A searchd is still there.
        let image = Freed {
            service_said: Some(true),
            images: vec!["searchd.exe".to_string()],
        };
        assert!(!image.everything_free());
        let note = outcome(&image, false, Lang::English);
        assert!(note.contains(words.elevation_service_free_only), "{note}");
        assert!(note.contains("searchd.exe"), "the image is named: {note}");
        assert!(!note.contains(words.elevation_service_not_free), "{note}");

        // Both.
        let both = Freed {
            service_said: Some(false),
            images: vec!["searchd.exe".to_string(), "avx2".to_string()],
        };
        let note = outcome(&both, false, Lang::English);
        assert!(note.contains(words.elevation_neither_free), "{note}");
        assert!(note.contains("searchd.exe, avx2"), "every image: {note}");

        // And the four notes are four different sentences.
        let notes = [
            outcome(&all, false, Lang::English),
            outcome(&service, false, Lang::English),
            outcome(&image, false, Lang::English),
            outcome(&both, false, Lang::English),
        ];
        for (i, one) in notes.iter().enumerate() {
            for other in &notes[i + 1..] {
                assert_ne!(one, other, "two outcomes read alike: {one}");
            }
        }
    }

    /// On a host with no elevator the tool's sentence is the whole answer:
    /// kept as it came, naming no Windows command, and never empty.
    #[test]
    fn a_refused_stop_on_a_host_with_no_elevator_is_what_the_tool_said() {
        let said = "stopped: nothing\n  there is no systemd user unit at /home/me/.config/systemd/user/rgy-searchd.service";
        assert_eq!(refused(Lang::English, said), said, "kept whole");
        assert_eq!(refused(Lang::Portuguese, "access denied"), "access denied");

        let english = refused(Lang::English, "");
        assert_eq!(
            english,
            Text::for_lang(Lang::English).daemon_stop_refused,
            "a tool that said nothing is answered in the user's words"
        );
        let portuguese = refused(Lang::Portuguese, "");
        assert_ne!(english, portuguese, "the words are the user's");
        for answer in [refused(Lang::English, said), english, portuguese] {
            assert!(!answer.contains("sc stop"), "{answer}");
            assert!(!answer.contains("administrator"), "{answer}");
            assert!(!answer.is_empty(), "never silent");
        }
    }

    /// An elevation that did not happen is said as such, with the command
    /// to run by hand — and never as a daemon that was stopped. That is the
    /// one place the Windows command is named.
    #[test]
    fn a_refused_elevation_names_the_command_and_claims_nothing() {
        let freed = Freed {
            service_said: Some(false),
            images: Vec::new(),
        };
        let note = outcome(&freed, true, Lang::English);
        let words = Text::for_lang(Lang::English);
        assert!(note.contains(words.elevation_refused), "{note}");
        assert!(note.contains("sc stop rgy-searchd"), "{note}");
        assert!(!note.contains(words.elevation_everything_free), "{note}");
        let portuguese = outcome(&freed, true, Lang::Portuguese);
        assert!(portuguese.contains("sc stop rgy-searchd"), "{portuguese}");
        assert_ne!(note, portuguese, "the words are the user's");
    }

    /// A service state that could not be read is not a service that is
    /// free: the note does not claim it stopped.
    #[test]
    fn a_service_that_could_not_be_read_is_not_free() {
        let freed = Freed {
            service_said: None,
            images: Vec::new(),
        };
        assert!(!freed.service_free());
        let note = outcome(&freed, false, Lang::English);
        assert!(
            note.contains(Text::for_lang(Lang::English).elevation_service_not_free),
            "{note}"
        );
    }

    /// A user with the rights never escalates: a run that succeeded is a
    /// run. And a refusal on Windows does.
    #[test]
    fn the_elevation_is_asked_for_a_refusal_on_windows_and_nowhere_else() {
        assert!(should_elevate(Platform::Windows, false), "a refusal");
        assert!(
            !should_elevate(Platform::Windows, true),
            "a user with the rights never sees a prompt"
        );
        assert!(
            !should_elevate(Platform::Other, false),
            "no prompt a window with no terminal can answer"
        );
        assert!(!should_elevate(Platform::Other, true));
    }

    /// The elevated run is the same tool with the same arguments, through
    /// the shell's own `runas` verb, and the tool's path is one value.
    #[test]
    fn the_elevated_run_is_the_same_tool_with_the_same_arguments() {
        let tool = Path::new(r"C:\Program Files\rgy\rgy-autostart.exe");
        let args = elevated_args(tool, &["stop", "--all"]);
        assert_eq!(args[0], "-NoProfile");
        assert!(args.contains(&"-Command".to_string()), "{args:?}");
        let script = args.last().expect("there is a script");
        assert!(script.contains("-Verb RunAs"), "{script}");
        assert!(script.contains("-Wait"), "{script}");
        assert!(
            script.contains(r"-FilePath 'C:\Program Files\rgy\rgy-autostart.exe'"),
            "{script}"
        );
        assert!(
            script.contains(r"-ArgumentList @('stop','--all')"),
            "the argument list must be a PowerShell array: {script}"
        );
    }

    /// The platform of the build is the one the decision is made on.
    #[test]
    fn the_platform_is_the_builds_own() {
        assert_eq!(
            Platform::here(),
            if cfg!(windows) {
                Platform::Windows
            } else {
                Platform::Other
            }
        );
    }
}
