// SPDX-License-Identifier: AGPL-3.0-only

//! Ctrl-C as a cooperative stop, without a signal-handling dependency.
//!
//! The workspace takes no dependency on `ctrlc`/`signal-hook`: the same
//! pattern `name-core`'s Darwin/unix bits use in `content.rs` — declare the
//! two `extern` declarations the platform needs, and nothing else. That keeps
//! the portable backend's dependency list at `rgy-par` alone.
//!
//! What Ctrl-C means here is narrow on purpose. A scan that is cut short is a
//! tree missing whole subtrees, so it must never look like a smaller tree:
//! the walk returns [`walk::Cancelled`] and the caller writes no index. A
//! Ctrl-C landing before [`cancel_on_interrupt`] reaches the platform's
//! default handler and kills the process — the pre-existing behaviour. Not a
//! hang, and not a partial index.
//!
//! The handler is the scan's and not the process's. It is the process's for
//! as long as it is installed, so the caller that is done with its scan
//! calls [`restore`], and a Ctrl-C outside a scan keeps its usual meaning.

use alloc::format;
use alloc::string::String;
use core::sync::atomic::AtomicBool;

use crate::walk::{Cancel, Progress};

/// The flag Ctrl-C writes to. One per process: handlers are process-global,
/// so there is no point letting each caller have its own.
static TRIPPED: AtomicBool = AtomicBool::new(false);

/// Whether the handler is in place. One per process, for the same reason.
static ARMED: AtomicBool = AtomicBool::new(false);

/// The token Ctrl-C trips.
///
/// A Ctrl-C landing before the handler is in place still reaches the
/// platform's default handler and kills the process.
pub fn cancel_on_interrupt() -> Cancel {
    install();
    Cancel::on_global(&TRIPPED)
}

/// Put the platform's own answer to Ctrl-C back.
///
/// [`cancel_on_interrupt`] installs a handler, and a handler does not go
/// away when the scan that asked for it ends. MEASURED on the CachyOS box
/// on 2026-12-26: a `searchd` that had scanned its tree went on serving
/// with the handler still installed, and a Ctrl-C at it set a flag nobody
/// read — the daemon stayed up, where a `SIGTERM` ended it with 143. The
/// module's own doc had promised the opposite. So this is called when
/// the scan is over, on every way out of it, and a later scan asks again.
pub fn restore() {
    put_back();
}

/// Whether the handler is in place: for the scan that follows, and for
/// the test that asks whether a [`restore`] was kept.
pub fn armed() -> bool {
    ARMED.load(core::sync::atomic::Ordering::Acquire)
}

/// Install a Ctrl-C handler that trips [`cancel_on_interrupt`] and returns,
/// letting the walk notice at its next poll.
///
/// Nothing happens on platforms with neither `signal(2)` nor
/// `SetConsoleCtrlHandler`: the token is returned untripped, so a scan there
/// behaves exactly as it did before this existed.
#[cfg(unix)]
fn install() {
    unsafe extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    const SIGINT: i32 = 2;

    // Async-signal-safe: one relaxed store on a static, no lock, no lazy
    // init, nothing to re-enter.
    extern "C" fn on_sigint(_sig: i32) {
        TRIPPED.store(true, core::sync::atomic::Ordering::Relaxed);
    }

    // A swap, not a once: the handler goes back up after a [`restore`],
    // and the scan that asks next has to be answered.
    if ARMED.swap(true, core::sync::atomic::Ordering::AcqRel) {
        return;
    }
    // Nothing tripped this flag while no handler was in place — a Ctrl-C
    // then killed the process — so the scan starts with it clear.
    TRIPPED.store(false, core::sync::atomic::Ordering::Relaxed);
    // SAFETY: `signal` takes the number of a function; the cast through a
    // pointer keeps a function-to-integer cast (`function_casts_as_integer`,
    // on its way to being an error) out of the tree.
    unsafe {
        signal(SIGINT, on_sigint as *const () as usize);
    }
}

#[cfg(unix)]
fn put_back() {
    unsafe extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    const SIGINT: i32 = 2;
    const SIG_DFL: usize = 0;

    if !ARMED.swap(false, core::sync::atomic::Ordering::AcqRel) {
        return;
    }
    // SAFETY: `SIG_DFL` is the platform's own disposition, on Linux, on
    // the BSDs and on Darwin; `signal` is safe to call from anywhere.
    unsafe {
        signal(SIGINT, SIG_DFL);
    }
}

/// The console's handler. Defined once: Windows takes a handler away by
/// the address it was given, and two definitions are two addresses.
#[cfg(windows)]
unsafe extern "system" fn on_console(u32_event: u32) -> i32 {
    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;
    // Returning nonzero claims the event: the process survives Ctrl-C and
    // the walk stops at its next poll instead. Async-signal-safe in the
    // same sense as the unix handler.
    match u32_event {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => {
            TRIPPED.store(true, core::sync::atomic::Ordering::Relaxed);
            1
        }
        _ => 0,
    }
}

#[cfg(windows)]
fn install() {
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(
            routine: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }

    if ARMED.swap(true, core::sync::atomic::Ordering::AcqRel) {
        return;
    }
    TRIPPED.store(false, core::sync::atomic::Ordering::Relaxed);
    // SAFETY: the routine is the one above, and the call adds it once.
    unsafe {
        SetConsoleCtrlHandler(Some(on_console), 1);
    }
}

#[cfg(windows)]
fn put_back() {
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(
            routine: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }

    if !ARMED.swap(false, core::sync::atomic::Ordering::AcqRel) {
        return;
    }
    // SAFETY: the routine is the one that was added — the same item, at
    // the same address — and `add` is 0, the documented way to remove it.
    unsafe {
        SetConsoleCtrlHandler(Some(on_console), 0);
    }
}

#[cfg(not(any(unix, windows)))]
fn install() {}

#[cfg(not(any(unix, windows)))]
fn put_back() {}

/// Format a progress line: what the walk has covered so far.
///
/// A count is said in its own number — one directory is "1 dir" — because
/// the line names what the walk has done and "1 dirs" says it wrong. The
/// rule is the engine's (`rgy_engine::counted`) and it cannot be reached
/// from here: this crate is beneath the engine, and the engine depends on
/// it. So the rule is written once more, small, where it is needed — the
/// alternative is a line that says a number and means another.
pub fn line(p: Progress) -> String {
    format!(
        "{}, {}",
        counted(p.dirs, "{} dir", "{} dirs"),
        counted(p.entries, "{} entry", "{} entries")
    )
}

/// A counted thing, in the number's own number.
fn counted(count: u64, one: &'static str, many: &'static str) -> String {
    let word = if count == 1 { one } else { many };
    word.replace("{}", &format!("{count}"))
}

#[cfg(all(test, feature = "std"))]
mod tests {
    extern crate std;

    use super::*;

    /// A count on the progress line is said in its own number.
    ///
    /// The line names what the walk has done, and one directory is one
    /// directory: "1 dirs" is a line that says something else.
    #[test]
    fn the_progress_line_counts_in_its_own_number() {
        let one = Progress {
            dirs: 1,
            entries: 1,
        };
        assert_eq!(line(one), "1 dir, 1 entry");
        let many = Progress {
            dirs: 3,
            entries: 40,
        };
        assert_eq!(line(many), "3 dirs, 40 entries");
    }

    /// Two tokens are equal only when a trip on one is a trip on the other —
    /// which is the property that lets a test assert the handler and the walk
    /// are pointing at the same flag.
    #[test]
    fn tokens_compare_by_the_flag_they_share() {
        let a = Cancel::new();
        let b = a.clone();
        assert_eq!(a, b, "a clone must share its flag");
        a.trip();
        assert!(b.is_cancelled(), "a trip on one clone tripped the other");

        let other = Cancel::new();
        assert_ne!(a, other, "separate tokens must not compare equal");
        assert!(
            !other.is_cancelled(),
            "a new scan must not inherit a cancel"
        );
    }

    /// Every caller gets the same global flag, so whichever token a scan
    /// holds is the one Ctrl-C sets — and the handler is the scan's: what
    /// a scan arms, a restore takes away, and the next scan arms again.
    ///
    /// The one test that touches the handler, so that it is the only one
    /// to see it change under it; the platform's own answer is measured
    /// with the daemon itself, not from inside a test process.
    #[test]
    fn every_call_hands_out_the_same_interrupt_flag() {
        assert_eq!(cancel_on_interrupt(), cancel_on_interrupt());
        assert!(armed(), "a scan that asks has the handler");
        restore();
        assert!(!armed(), "and a scan that is done gives it back");
        restore();
        assert!(!armed(), "giving it back twice is giving it back once");
        let _ = cancel_on_interrupt();
        assert!(armed(), "the next scan that asks has it again");
        restore();
    }
}
