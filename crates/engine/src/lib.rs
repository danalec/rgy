// SPDX-License-Identifier: AGPL-3.0-only

//! Orchestration: index lifecycle, sync, pools, keep-warm.
//!
//! The crate is `no_std` with the `std` feature off: what is left is the
//! decisions -- when the warm window opens, which policy the environment
//! asks for, how a console is written -- over bytes the caller owns. The
//! `std` feature adds the effects: the spinner thread, the clock, the
//! environment, the console handles and the pack store.
//!
//! The keep-warm spinner: a parked thread spins from
//! `WARM_FROM` to `WARM_UNTIL` at user-interactive priority so the first
//! query after idle still answers at typing latency; the search itself
//! sets the window and the spin is cancelled when it closes.

#![no_std]

extern crate alloc;
/// The threads, the clock, the environment and the filesystem -- only with
/// the `std` feature, and only for the parts that need them.
#[cfg(feature = "std")]
extern crate std;

/// The warm window: when the index is kept warm, and for how long.
///
/// The arithmetic is here and it is `no_std`; the thread that waits on it
/// is not (see [`keep_warm`]).
pub mod warm;

/// Console output encoding: the Windows code page.
///
/// One place for every binary to put the console into UTF-8, and
/// for the streams to fall back to `WriteConsoleW` when the console
/// refuses. See the module docs for what it does and does not change.
pub mod console;

/// Which view of an adapter-claimed file a search reads.
///
/// rgy answers to `RGY_ADAPTER_VIEW` and falls back to rgx's own
/// `RGX_ADAPTER_VIEW`, so a shell configured for rgx is configured for
/// rgy too, and a shell that wants them to differ has a name of its own.
/// See the module docs for why the namespace is rgy's to begin with.
pub mod adapter_view;

/// The paths the user typed, and the home directory a `~` names.
///
/// A `~` at the front of a path is the home, on every platform and in every
/// shell — the shell expands it on a POSIX one and does not on Windows, and
/// the tree expands it itself so the two agree. See the module docs for why
/// the disagreement it ended was silent, and therefore the worst kind.
pub mod paths;

/// TV pack store glue (the daemon corpus store).
#[cfg(feature = "std")]
pub mod tv;

#[cfg(feature = "std")]
pub use warm::{keep_warm, warm_stop};

/// A counted thing, in the number's own number.
///
/// One is "1 entry" and more are "3 entries": the words are the caller's
/// — the programs that write to a terminal own their prose — and the rule
/// is here, so the CLI and the daemon say it the same way.
///
/// The launcher's own vocabulary has the same rule in its own model
/// (`rgy_launcher::counted`), because the model is `no_std` and has no
/// dependencies on purpose, and this crate is not in its graph.
pub fn counted(count: usize, one: &'static str, many: &'static str) -> alloc::string::String {
    let word = if count == 1 { one } else { many };
    word.replace("{}", &alloc::format!("{count}"))
}

#[cfg(test)]
mod tests {
    use super::counted;

    /// A counted thing is said in the number's own number.
    ///
    /// One is "1 entry" and more are "3 entries" — and the number is
    /// written raw, because the CLI's numbers are ripgrep's (ripgrep
    /// writes "1 matches" too, measured against `rg --stats`).
    #[test]
    fn a_count_is_spelled_in_its_own_number() {
        assert_eq!(counted(1, "{} entry", "{} entries"), "1 entry");
        assert_eq!(counted(3, "{} entry", "{} entries"), "3 entries");
        assert_eq!(counted(1_234, "{} entry", "{} entries"), "1234 entries");
    }
}
