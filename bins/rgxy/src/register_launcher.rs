// SPDX-License-Identifier: AGPL-3.0-only

//! The launcher's own login entry, for an account that has none.
//!
//! The package writes the launcher's entry as the account that installed
//! it: `rgy-autostart install --launcher-only`, from a deferred action
//! that impersonates that account. Every **other** account of the machine
//! gets the Start Menu shortcut, which is advertised and therefore placed
//! for all of them, and nothing else — the launcher does not start at
//! their login, and nothing tells them it could.
//!
//! So the launcher writes its own entry the first time it runs in an
//! account that has none. It asks nobody and elevates nothing: the rule
//! the tool states — *the user runs this command, and that is the
//! consent* — is this one too, and the entry goes into the user's own
//! session (a Task Scheduler task at `LIMITED` rights; the other platforms'
//! entries are the daemon's, and the launcher has none of its own there).
//!
//! **When it does nothing.** Three answers, and only one of them writes:
//!
//!   * the account already has an entry — nothing to do, and asking the
//!     platform is what makes that true rather than the record, which can
//!     name an entry somebody removed by hand;
//!   * there is no daemon for the entry to reach — the machine has no
//!     `rgy-searchd` service, which is the only daemon that runs without
//!     an entry of its own. A files-only install said it wanted no login
//!     entry, and this does not put one back: the promise is
//!     `packaging/msi/README.md`'s, and it holds here too;
//!   * the tool that writes the entry is not beside the launcher — a
//!     launcher copied somewhere alone has nothing to ask.
//!
//! The entry is an identity on the user's machine, and its name is the
//! tool's own ([`rgy_autostart::launcher_entry_name`]): a second spelling
//! here would be a second entry, starting the launcher twice.

use std::path::Path;

use rgy_launcher::text::{Lang, Text};

/// The arguments the tool is asked for. One word more than `install` is
/// the difference between arming a daemon and arming the launcher: the
/// service is already the daemon, and a second one registered on the same
/// name would find the first and leave.
pub const ARGS: &[&str] = &["install", "--launcher-only"];

/// The machine's key for this product, where the package writes what it
/// installed.
pub const MACHINE_KEY: &str = r"HKLM\Software\danalec\rgy";

/// What this account has, and what the machine has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    /// The account already has a launcher entry.
    pub registered: bool,
    /// The machine has the `rgy-searchd` service.
    pub service: bool,
    /// The tool that writes the entry is beside the launcher.
    pub tool: bool,
}

/// What to do about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Nothing: this account needs no entry written.
    Nothing,
    /// Write the entry.
    Register,
}

/// The decision, as a function of what is there.
///
/// Pure, so the three reasons are provable without a machine that has
/// them: an entry already there is not rewritten, a machine with no
/// daemon gets no entry, and an entry with no tool to write it is not
/// attempted.
pub fn decide(facts: Facts) -> Step {
    if facts.registered || !facts.service || !facts.tool {
        Step::Nothing
    } else {
        Step::Register
    }
}

/// The entry exists for this account, on the platform this was built for.
///
/// The platform's own answer and not the record's: a record can name an
/// entry somebody removed by hand, and a launcher that trusted it would
/// never put one back.
///
/// The three platform modules are portable — they shell out to the
/// platform's own tool and answer "not there" everywhere else — so this is
/// one function and a match, and a platform nobody has a mechanism for
/// answers `false` rather than failing to compile.
fn is_registered() -> bool {
    let platform = rgy_autostart::detect_platform();
    let name = rgy_autostart::launcher_entry_name(None, platform);
    match platform {
        rgy_autostart::Platform::Windows => {
            rgy_autostart::windows::status(&name, &name).registered()
        }
        rgy_autostart::Platform::Linux | rgy_autostart::Platform::FreeBsd => {
            // The launcher has no login entry on Linux or FreeBSD — it is
            // the terminal interface, and a login entry with no terminal
            // starts nothing — so the answer is the platform's, and not a
            // file that is looked for and never found.
            false
        }
        rgy_autostart::Platform::MacOs => rgy_autostart::home_dir()
            .is_some_and(|home| rgy_autostart::macos::status(&home, &name).file),
        rgy_autostart::Platform::Unsupported => false,
    }
}

/// Whether the machine has the daemon a login entry would reach.
///
/// Only Windows has a service, and only a service is a daemon that runs
/// with nobody's login entry: on the other platforms the installer
/// registers the launcher and the daemon together, so an account there
/// either has both or has run nothing that would want one.
pub(crate) fn has_service() -> bool {
    if rgy_autostart::detect_platform() != rgy_autostart::Platform::Windows {
        return false;
    }
    match rgy_autostart::windows::machine_value(MACHINE_KEY, "ServiceInstalled") {
        // `REG_SZ` "1", or a `REG_DWORD` that is not zero.
        Some(value) => {
            let value = value.trim();
            !(value.is_empty() || value == "0" || value.eq_ignore_ascii_case("0x0"))
        }
        None => false,
    }
}

/// Write the account's entry if it is missing, and say nothing unless the
/// attempt failed.
///
/// A failure is a sentence the caller puts under the field, in the
/// language the launcher speaks: an entry that could not be written is
/// something the user has to be told, and a silent one is a launcher that
/// does not start at the next login for no stated reason.
pub fn ensure(program: &Path, lang: Lang) -> Option<String> {
    let tool = crate::start_daemon::tool_beside(program);
    ensure_asked(is_registered, has_service, tool.as_deref(), lang)
}

/// The question, asked in the order that ends it soonest.
///
/// An entry already there ends the question: the other facts cannot
/// change a decision that is already `Nothing`, and asking them is a
/// second registry round-trip every logon for an answer nobody uses
/// (measured on 2026-12-15). The facts arrive as closures so a test can
/// prove the second is never asked when the first ends it — the platform
/// answer as a free parameter, the house's seam.
pub fn ensure_asked(
    registered: impl FnOnce() -> bool,
    service: impl FnOnce() -> bool,
    tool: Option<&Path>,
    lang: Lang,
) -> Option<String> {
    if registered() {
        return None;
    }
    let facts = Facts {
        registered: false,
        service: service(),
        tool: tool.is_some(),
    };
    act(decide(facts), tool, lang)
}

/// The decision, carried out.
///
/// Split from [`ensure`] so both halves are provable: the decision has no
/// machine in it, and this has no facts in it.
pub fn act(step: Step, tool: Option<&Path>, lang: Lang) -> Option<String> {
    let words = Text::for_lang(lang);
    let Some(tool) = tool else {
        // `decide` already refuses this case; a call that arrives here
        // anyway must not panic on a launcher's hot path.
        return None;
    };
    if step == Step::Nothing {
        return None;
    }
    match crate::start_daemon::run(tool, ARGS) {
        Ok(output) if crate::start_daemon::ran(&output.status) => None,
        Ok(output) => Some(
            words
                .launcher_entry_refused
                .replace("{}", &crate::start_daemon::said(&output)),
        ),
        Err(reason) => Some(words.launcher_entry_refused.replace("{}", &reason)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The decision is the three facts, and nothing else.
    #[test]
    fn the_decision_is_the_three_facts() {
        let cases = [
            (
                Facts {
                    registered: false,
                    service: true,
                    tool: true,
                },
                Step::Register,
            ),
            (
                Facts {
                    registered: true,
                    service: true,
                    tool: true,
                },
                Step::Nothing,
            ),
            (
                Facts {
                    registered: false,
                    service: false,
                    tool: true,
                },
                Step::Nothing,
            ),
            (
                Facts {
                    registered: false,
                    service: true,
                    tool: false,
                },
                Step::Nothing,
            ),
            (
                Facts {
                    registered: true,
                    service: false,
                    tool: false,
                },
                Step::Nothing,
            ),
        ];
        for (facts, expected) in cases {
            assert_eq!(decide(facts), expected, "{facts:?}");
        }
    }

    /// A files-only install promised no login entry, and this puts none
    /// back: with no service there is nothing for the entry to reach.
    #[test]
    fn a_machine_with_no_service_gets_no_entry() {
        assert_eq!(
            decide(Facts {
                registered: false,
                service: false,
                tool: true
            }),
            Step::Nothing
        );
    }

    /// An entry that is already there is not rewritten: the platform is
    /// asked, and its answer ends the question.
    #[test]
    fn an_entry_that_is_there_is_not_rewritten() {
        assert_eq!(
            decide(Facts {
                registered: true,
                service: true,
                tool: true
            }),
            Step::Nothing
        );
    }

    /// The tool is asked for `install --launcher-only`, and for nothing
    /// else: `install` alone would arm a daemon the service already is.
    #[test]
    fn the_tool_is_asked_for_the_launcher_alone() {
        assert_eq!(ARGS, &["install", "--launcher-only"]);
    }

    /// An entry already there ends the question: the service is never
    /// asked, because its answer cannot change a decision that is already
    /// `Nothing`. A second registry round-trip every logon for an answer
    /// nobody uses is the defect this pins.
    #[test]
    fn an_entry_that_is_there_asks_nothing_further() {
        let out = ensure_asked(
            || true,
            || panic!("the service must not be asked when the entry is there"),
            None,
            Lang::English,
        );
        assert_eq!(out, None);
    }

    /// A missing entry asks the service: the short-circuit ends the
    /// question only when the answer is already decided.
    #[test]
    fn a_missing_entry_asks_the_service() {
        let asked = std::cell::Cell::new(false);
        let out = ensure_asked(
            || false,
            || {
                asked.set(true);
                false
            },
            None,
            Lang::English,
        );
        assert_eq!(out, None, "no service: nothing to register");
        assert!(asked.get(), "the service was asked");
    }

    /// With nothing to do, nothing is started — even when a tool is there.
    #[test]
    fn nothing_to_do_starts_nothing() {
        assert_eq!(act(Step::Nothing, None, Lang::English), None);
        let missing = std::path::PathBuf::from("a-tool-that-is-not-there");
        assert_eq!(act(Step::Nothing, Some(&missing), Lang::English), None);
    }

    /// A failure is a sentence, in the language the launcher speaks, and
    /// it carries what went wrong.
    ///
    /// The program here is a file that is not a program: the platform
    /// refuses it, which is the `Err` half of the run. The other half — a
    /// program that runs and exits non-zero — is
    /// [`crate::start_daemon`]'s, where `ran` and `said` are tested.
    #[test]
    fn a_refusal_is_a_sentence_in_the_launcher_s_language() {
        let dir =
            std::env::temp_dir().join(format!("rgy-rgxy-register-launcher-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a temporary directory");
        let tool = dir.join(if cfg!(windows) {
            "rgy-autostart.exe"
        } else {
            "rgy-autostart"
        });
        std::fs::write(&tool, b"not a program").expect("the file is there");

        let english = act(Step::Register, Some(&tool), Lang::English)
            .expect("a file that is not a program is a failure");
        assert!(
            english.contains("login entry"),
            "the sentence names the entry: {english}"
        );
        assert!(
            !english.contains("{}"),
            "the reason is filled in: {english}"
        );

        let portuguese =
            act(Step::Register, Some(&tool), Lang::Portuguese).expect("the same failure");
        assert!(
            portuguese.contains("login"),
            "the sentence is in Portuguese: {portuguese}"
        );
        assert_ne!(english, portuguese, "the two languages differ");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
