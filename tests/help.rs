// SPDX-License-Identifier: AGPL-3.0-only

//! What every shipped binary says when it is asked what it is.
//!
//! The product ships five binaries, and a user asking a program what it
//! is gets one answer. The help is that answer: it goes to stdout, and
//! the exit status says the question was answered. A program that
//! answers on stderr shows the reader's pipe nothing, and a program that
//! answers with the status of an error is a program a script cannot ask.
//!
//! Measured on 2026-10-30, before the fix: `searchctl --help` and
//! `searchd --help` wrote to stderr, `zen-rs --help` exited 2, and
//! `searchctl --version` and `searchd --version` answered "unknown
//! option".

#[path = "harness.rs"]
mod harness;

use std::process::Command;

use harness::bin;

/// The binaries the product ships.
const BINS: &[&str] = &["searchctl", "searchd", "rgxy", "rgy-autostart", "zen-rs"];

/// The help is an answer, and an answer goes to stdout with a status that
/// says the question was answered.
#[test]
fn every_binary_answers_the_help_on_stdout_with_a_zero_status() {
    for name in BINS {
        let path = bin(name);
        let out = Command::new(&path)
            .arg("--help")
            .output()
            .unwrap_or_else(|e| panic!("run {} --help: {e}", path.display()));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{name} --help exits 0; stderr={stderr}"
        );
        assert!(
            stdout.starts_with(name),
            "{name} --help names itself: {stdout}"
        );
        assert!(
            stderr.trim().is_empty(),
            "{name} --help says nothing on stderr: {stderr}"
        );
    }
}

/// The version is an answer too, and every binary knows its own.
#[test]
fn every_binary_answers_the_version_on_stdout_with_a_zero_status() {
    for name in BINS {
        let path = bin(name);
        let out = Command::new(&path)
            .arg("--version")
            .output()
            .unwrap_or_else(|e| panic!("run {} --version: {e}", path.display()));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{name} --version exits 0; stderr={stderr}"
        );
        assert!(
            stderr.trim().is_empty(),
            "{name} --version says nothing on stderr: {stderr}"
        );

        let first = stdout.lines().next().unwrap_or_default();
        let mut parts = first.split_whitespace();
        assert_eq!(
            parts.next(),
            Some(*name),
            "{name} --version names itself: {first}"
        );
        let version = parts.next().unwrap_or_default();
        assert!(
            !version.is_empty() && version.chars().all(|c| c.is_ascii_digit() || c == '.'),
            "{name} --version is a version: {first}"
        );
    }
}

/// The help says the cap the code applies.
///
/// The limit is capped at the protocol's cap, and a help that does not say
/// so is a help that promises more than the tool gives: a reader who asks
/// for a million hits is answered with a hundred thousand and no word.
/// The number is written the way the manual writes it — one number, one way
/// of writing it.
#[test]
fn the_help_says_the_cap_the_limit_has() {
    let searchctl = bin("searchctl");
    let out = Command::new(&searchctl)
        .arg("--help")
        .output()
        .unwrap_or_else(|e| panic!("run {} --help: {e}", searchctl.display()));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("capped at 100 000"),
        "searchctl --help says the cap: {stdout}"
    );

    // The launcher answers in the language the environment asks for, and
    // both say the cap.
    let rgxy = bin("rgxy");
    for (lang, said) in [("en", "capped at 100 000"), ("pt", "no máximo 100 000")] {
        let out = Command::new(&rgxy)
            .arg("--help")
            .env("RGY_LANG", lang)
            .output()
            .unwrap_or_else(|e| panic!("run {} --help: {e}", rgxy.display()));
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains(said),
            "rgxy --help ({lang}) says the cap: {stdout}"
        );
    }
}

/// `searchctl --cpu` names the build this machine runs, as one word, and the
/// word is one an installer knows: the portable build answers for the
/// machine, and a word nobody knows is a tuned build nobody puts in place.
///
/// The answer is checked against the standard library's, which reads the
/// same CPU by another road: where every instruction of the x86-64-v3
/// level is seen, the build is not the portable one, and where AVX2 is
/// not seen, it is.
#[test]
fn searchctl_names_the_build_this_machine_runs() {
    let path = bin("searchctl");
    let out = Command::new(&path)
        .arg("--cpu")
        .output()
        .unwrap_or_else(|e| panic!("run {} --cpu: {e}", path.display()));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert!(
        stderr.trim().is_empty(),
        "searchctl --cpu says nothing on stderr: {stderr}"
    );
    let mut words = stdout.split_whitespace();
    let word = words.next().unwrap_or_default();
    assert!(words.next().is_none(), "one word, on stdout: {stdout}");
    assert!(
        ["portable", "avx2", "znver4"].contains(&word),
        "a build the installers know: {stdout}"
    );

    #[cfg(target_arch = "x86_64")]
    {
        let v3 = std::is_x86_feature_detected!("avx2")
            && std::is_x86_feature_detected!("avx")
            && std::is_x86_feature_detected!("fma")
            && std::is_x86_feature_detected!("bmi1")
            && std::is_x86_feature_detected!("bmi2")
            && std::is_x86_feature_detected!("lzcnt")
            && std::is_x86_feature_detected!("movbe")
            && std::is_x86_feature_detected!("f16c")
            && std::is_x86_feature_detected!("ssse3")
            && std::is_x86_feature_detected!("sse4.1")
            && std::is_x86_feature_detected!("sse4.2");
        if v3 {
            assert_ne!(word, "portable", "the standard library sees the v3 set");
        } else {
            assert_eq!(
                word, "portable",
                "the standard library does not see the v3 set"
            );
        }
    }
}
