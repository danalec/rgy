// SPDX-License-Identifier: AGPL-3.0-only

//! What the doctor says about the daemon.
//!
//! "Registered" and "running" are two different questions, and the entry
//! answers only the first. The daemon answers the second, and the doctor
//! said "unknown" on a machine where a daemon was plainly up -- a word
//! that tells a user nothing about the thing they are trying to fix.
//!
//! The report is the doctor's answer on a platform that HAS a login item,
//! and the refusal is what it says on a platform that has none. They are
//! the two halves of what the doctor says, and both are pinned here.
//!
//! FreeBSD used to be the platform with none, and the refusal was pinned on
//! it. An rc.d service was written for it, and a doctor that went on
//! refusing would send somebody with a real problem away with "not
//! implemented"; so FreeBSD gets the report like the others, and the refusal
//! belongs to a platform nobody has written a form for.

#[path = "harness.rs"]
mod harness;

use std::process::Command;

use harness::bin;

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
use harness::{fixture_dir, registered, text_tree, unique};
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
use std::time::{Duration, Instant};

/// The doctor asks the daemon, and the daemon answers.
///
/// The entry says nothing about a daemon that was started by hand, and
/// the doctor had no way to say anything at all about it.
///
/// A report is a report about a login item, so this is the arm of the
/// file that has one -- Windows, Linux and macOS.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[test]
fn the_doctor_says_when_the_daemon_is_up() {
    let dir = fixture_dir("doctor-up");
    text_tree(&dir);
    let daemon = registered(&dir);

    let out = ask_doctor(&daemon.env, "yes");
    assert!(
        out.contains("running:    yes"),
        "the daemon is up and the doctor says so: {out}"
    );
}

/// The doctor says "no" when there is no daemon -- and not "unknown".
///
/// "No" is a thing the user can act on: the daemon is not running.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[test]
fn the_doctor_says_when_the_daemon_is_not_up() {
    let out = ask_doctor(&harness::absent(), "no");
    assert!(
        out.contains("running:    no"),
        "there is no daemon and the doctor says so: {out}"
    );
}

/// Where there is no login mechanism at all, the doctor refuses, and says
/// why.
///
/// This is a platform nobody has written a form for — FreeBSD used to be
/// the case and has an rc.d service now, see
/// [`the_doctor_answers_on_freebsd`]. There is no login item to register,
/// so there is nothing for the doctor to report on. A report that said
/// "registered: no" and "running: no" about a mechanism the machine does
/// not have would be a user reading two facts that are not facts at all.
/// The refusal is the answer, and it goes where a refusal goes: the error
/// stream.
#[cfg(not(any(
    target_os = "windows",
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd"
)))]
#[test]
fn the_doctor_refuses_where_there_is_no_login_item() {
    let mut command = Command::new(bin("rgy-autostart"));
    command.arg("doctor").stdin(std::process::Stdio::null());
    let out = command
        .output()
        .unwrap_or_else(|e| panic!("run the doctor: {e}"));

    assert_eq!(
        out.status.code(),
        Some(1),
        "a doctor with nothing to report has to fail, not answer"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("not implemented on this operating system"),
        "the refusal has to say why: {stderr}"
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).is_empty(),
        "a doctor that cannot answer must not print a report: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// FreeBSD has a mechanism, and the doctor answers there: a report on the
/// standard output, with the status that says it answered.
///
/// The negative control of the refusal above. FreeBSD used to be the
/// platform with no login item, and the refusal was pinned on it; the rc.d
/// service changed that, and a doctor that kept refusing — while `status`
/// and `install` had learned the platform — would send a user away from a
/// mechanism the machine does have.
#[cfg(target_os = "freebsd")]
#[test]
fn the_doctor_answers_on_freebsd() {
    let mut command = Command::new(bin("rgy-autostart"));
    command.arg("doctor").stdin(std::process::Stdio::null());
    let out = command
        .output()
        .unwrap_or_else(|e| panic!("run the doctor: {e}"));

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("not implemented on this operating system"),
        "FreeBSD has an rc.d service, and the doctor knows it: {stderr}"
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "a doctor that answered does not fail: {stderr}"
    );
    // The report is a report on a machine where nothing was installed too:
    // the two lines a user reads first are there, in the words the other
    // platforms use.
    let stdout = String::from_utf8_lossy(&out.stdout);
    for line in ["registered:", "running:"] {
        assert!(stdout.contains(line), "the report needs `{line}`: {stdout}");
    }
}

/// A stop asked about an entry that is not there stops nothing, and says
/// so with the status a script reads.
///
/// The name is one no install writes, so this never touches the machine's
/// own entries: a stop with no `--name` would end the daemon and the
/// launcher of whoever runs the suite.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[test]
fn a_stop_of_an_entry_that_is_not_there_does_nothing_and_says_so() {
    let name = format!("rgy-autostart-absent-{}", std::process::id());
    let mut command = Command::new(bin("rgy-autostart"));
    command
        .arg("stop")
        .arg("--name")
        .arg(&name)
        .stdin(std::process::Stdio::null());
    let out = command
        .output()
        .unwrap_or_else(|e| panic!("run the stop: {e}"));

    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        text.contains("stopped: nothing"),
        "the report says there was nothing to stop: {text}"
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "nothing was registered, so nothing was done: {text}"
    );
}

/// A restart that restarted nothing says so, and does not say it worked.
///
/// The status is the stop's own — `1`, "there is no entry under that
/// name" — because a restart that answers `0` for a machine with nothing
/// registered is a restart that restarted nothing and says it did.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[test]
fn a_restart_of_an_entry_that_is_not_there_restarts_nothing_and_says_so() {
    let name = format!("rgy-autostart-absent-{}", std::process::id());
    let mut command = Command::new(bin("rgy-autostart"));
    command
        .arg("restart")
        .arg("--name")
        .arg(&name)
        .stdin(std::process::Stdio::null());
    let out = command
        .output()
        .unwrap_or_else(|e| panic!("run the restart: {e}"));

    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        text.contains("nothing was registered, so nothing was restarted"),
        "the restart says it restarted nothing: {text}"
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "nothing was registered, so nothing was restarted: {text}"
    );
}

/// The doctor, asked, with the environment the test says.
///
/// The daemon opens its endpoint when it starts, and a daemon that is a
/// second into its startup is not serving yet: the test asks again, the
/// way a person does.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
fn ask_doctor(env: &[(&str, String)], want: &str) -> String {
    let path = bin("rgy-autostart");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let mut command = Command::new(&path);
        command.arg("doctor").stdin(std::process::Stdio::null());
        for (key, value) in env {
            command.env(key, value);
        }
        let out = command
            .output()
            .unwrap_or_else(|e| panic!("run the doctor: {e}"));
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        if text.contains(&format!("running:    {want}")) || Instant::now() >= deadline {
            return text;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The entry an install registered under a name the user picked is the
/// entry the uninstall, the stop, the status and the doctor find.
///
/// Nothing on disk used to remember the name. The uninstall looked for
/// the platform's default names, found neither, printed "removed:
/// nothing" and exited 0 — while the entry the install had registered
/// was still registered, and started the daemon at every login. The
/// stop, the status and the doctor could not see it either.
///
/// So the install writes the names down, and the commands that come
/// after read them back.
///
/// The entry is the test's own: a name nobody else has, a cache
/// directory of the test's own (where the record lives), a config
/// directory of the test's own (where the entry itself lives), and a
/// binary that is a file nothing runs.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[test]
fn the_entry_an_install_registered_is_the_entry_the_uninstall_finds() {
    let name = format!("rgy-autostart-test-{}", unique());
    let fixture = fixture_dir("autostart-record");
    let cache = fixture.path().join("cache");
    let config = fixture.path().join("config");
    std::fs::create_dir_all(&cache).expect("the cache directory");
    std::fs::create_dir_all(&config).expect("the config directory");
    // A file that is there and that nothing runs: the entry is
    // registered, and the file is free to be replaced.
    let binary = fixture.path().join("not-a-daemon");
    std::fs::write(&binary, b"nothing runs this").expect("the file is there");
    let binary = binary.to_string_lossy().into_owned();

    // The record lives in the cache directory, and the entry lives in
    // the config directory (the home directory on macOS): both are the
    // test's own, so the machine running the suite keeps the entries it
    // had.
    let home = fixture.path().to_string_lossy().into_owned();
    let cache = cache.to_string_lossy().into_owned();
    let config = config.to_string_lossy().into_owned();
    let env: Vec<(&'static str, String)> = vec![
        ("XDG_CACHE_HOME", cache.clone()),
        ("LOCALAPPDATA", cache),
        ("XDG_CONFIG_HOME", config),
        ("HOME", home.clone()),
        ("USERPROFILE", home),
    ];

    // The entry goes away when the test ends, however the test ends.
    let _entry = Registered {
        env: env.clone(),
        name: name.clone(),
    };

    // The install registers the entry under the name the user gave.
    // The status is the platform's own: 0 when the entry was armed, and
    // 2 when it was written and the platform could not arm it (a box
    // with no user bus, no permission to write the task).
    let (code, stdout, stderr) = tool(&env, &["install", "--name", &name, "--binary", &binary]);
    assert!(
        code == 0 || code == 2,
        "the install registered the entry or said it could not arm it: {stdout}{stderr}"
    );

    // The start names the entry the install registered, and not the
    // platform's default: a name the user picked is only findable through
    // the record. Only asked when the install armed the entry — on a box
    // that could not arm it there is nothing to start.
    if code == 0 {
        let (_, stdout, stderr) = tool(&env, &["start"]);
        let said = format!("{stdout}{stderr}");
        assert!(
            said.contains(&name),
            "the start has to name the entry the install registered: {said}"
        );
    }

    // The stop finds the entry the install registered: it says its name.
    let (_, stdout, stderr) = tool(&env, &["stop"]);
    let said = format!("{stdout}{stderr}");
    assert!(
        said.contains(&name),
        "the stop has to find the entry the install registered: {said}"
    );

    // The uninstall takes that entry out — and that entry alone.
    let (_, stdout, stderr) = tool(&env, &["uninstall"]);
    let said = format!("{stdout}{stderr}");
    assert!(
        said.contains(&name),
        "the uninstall has to take the entry the install registered: {said}"
    );
    assert!(
        !said.contains("rgy-searchd") && !said.contains("rgy-rgxy"),
        "the uninstall must not go after the default names: {said}"
    );

    // And the entry is gone: the tool itself says so.
    let (_, stdout, _) = tool(&env, &["status", "--name", &name]);
    assert!(
        stdout.contains("not registered"),
        "the entry the install registered is gone: {stdout}"
    );
}

/// An entry the test registered, taken out when the test ends.
///
/// A test that panics between the install and the uninstall would leave
/// the entry behind — and an entry left behind starts the daemon at
/// every login.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
struct Registered {
    /// The environment the entry was registered in.
    env: Vec<(&'static str, String)>,
    /// The name of the entry.
    name: String,
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
impl Drop for Registered {
    fn drop(&mut self) {
        // The name is given, so this takes the test's own entry out and
        // nothing else — whatever the state of the machine is.
        let _ = tool(&self.env, &["uninstall", "--name", &self.name]);
    }
}

/// Run the tool with the environment the test says.
///
/// The exit code, what it printed and what it said on the error stream:
/// the three answers a caller of a command has to look at.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
fn tool(env: &[(&'static str, String)], args: &[&str]) -> (i32, String, String) {
    let mut command = Command::new(bin("rgy-autostart"));
    command.args(args).stdin(std::process::Stdio::null());
    for (key, value) in env {
        command.env(key, value);
    }
    let out = command
        .output()
        .unwrap_or_else(|e| panic!("run {args:?}: {e}"));
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}
