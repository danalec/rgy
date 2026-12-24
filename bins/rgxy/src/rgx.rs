// SPDX-License-Identifier: AGPL-3.0-only

//! Direct `rgx --json` content-search fallback when the daemon is unavailable.

use std::collections::VecDeque;
use std::io::BufRead;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Condvar, Mutex, Once};
use std::time::{Duration, Instant};

use rgy_launcher::layer::{ContentMode, content_mode, engine_pattern};
use rgy_launcher::text::{Lang, Text};
use rgy_proto::GrepFile;

/// A job for one of the launcher's bounded worker pools.
type Job = Box<dyn FnOnce() + Send + 'static>;

/// A job in a pool's queue, and what to tell its owner if it is never run.
struct Queued {
    run: Job,
    /// Run when the job goes unrun -- the queue made room for newer jobs, or the worker died running it.
    unrun: Option<Box<dyn FnOnce() + Send>>,
}

/// Fixed-size worker pool with a bounded queue, initialized once lazily.
pub(crate) struct BoundedPool {
    jobs: Mutex<VecDeque<Queued>>,
    ready: Condvar,
    start: Once,
    /// Live worker count (never exceeds `cap`).
    workers: AtomicUsize,
    busy: AtomicUsize,
    cap: usize,
    queue_cap: usize,
}

impl BoundedPool {
    pub(crate) const fn new(cap: usize, queue_cap: usize) -> BoundedPool {
        BoundedPool {
            jobs: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
            start: Once::new(),
            workers: AtomicUsize::new(0),
            busy: AtomicUsize::new(0),
            cap,
            queue_cap,
        }
    }

    /// Number of started worker threads.
    pub(crate) fn worker_count(&self) -> usize {
        self.workers.load(Ordering::Acquire)
    }

    /// Queue `job` for the next free worker.
    pub(crate) fn submit(&'static self, job: Job) {
        self.submit_or(job, None);
    }

    /// Queue `job` for the next free worker, and run `unrun` if the pool drops it unrun or the worker dies running it.
    pub(crate) fn submit_or(&'static self, job: Job, unrun: Option<Box<dyn FnOnce() + Send>>) {
        self.ensure_workers();
        let unrun = {
            let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            let stale = if jobs.len() >= self.queue_cap {
                // Make room for the newest: the stalest job goes.
                jobs.pop_front()
            } else {
                None
            };
            jobs.push_back(Queued { run: job, unrun });
            self.ready.notify_one();
            stale.and_then(|stale| stale.unrun)
        };
        // The owner is told outside the lock: what it does is its own business.
        if let Some(unrun) = unrun {
            unrun();
        }
    }

    /// Waits until every job queued so far has run, or `limit` passes.
    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "freebsd")),
        allow(dead_code)
    )]
    pub(crate) fn wait_idle(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if jobs.is_empty() && self.busy.load(Ordering::Acquire) == 0 {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let (waited, _) = self
                .ready
                .wait_timeout(jobs, left)
                .unwrap_or_else(|e| e.into_inner());
            jobs = waited;
        }
    }

    /// Start the workers once, and only once.
    fn ensure_workers(&'static self) {
        if self.worker_count() >= self.cap {
            return;
        }
        self.start.call_once(|| {
            for _ in 0..self.cap {
                match std::thread::Builder::new()
                    .name("rgxy-worker".to_string())
                    .spawn(move || self.work())
                {
                    Ok(_) => {
                        self.workers.fetch_add(1, Ordering::Release);
                    }
                    // Do not panic if spawning fails; existing workers continue serving.
                    Err(_) => break,
                }
            }
        });
    }

    /// One worker, for the life of the process.
    fn work(&'static self) {
        loop {
            let queued = {
                let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(queued) = jobs.pop_front() {
                        // Counted before the lock is let go, so nobody sees the pool idle while this job is in hand.
                        self.busy.fetch_add(1, Ordering::AcqRel);
                        break queued;
                    }
                    jobs = self.ready.wait(jobs).unwrap_or_else(|e| e.into_inner());
                }
            };
            let Queued { run, unrun } = queued;
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
            self.busy.fetch_sub(1, Ordering::AcqRel);
            self.ready.notify_all();
            if outcome.is_err()
                && let Some(unrun) = unrun
            {
                // The panic was said on the way out; its owner is told too.
                unrun();
            }
        }
    }
}

/// Stat workers capped so stalled network-share stats cannot block every query or leak threads.
const STAT_WORKERS: usize = 8;
/// How many stat jobs may wait for a worker.
const STAT_QUEUE: usize = 64;
/// The pool that stats the scope of a content search.
static STATS: BoundedPool = BoundedPool::new(STAT_WORKERS, STAT_QUEUE);

/// How many workers keep the `rgx` child's output drained.
const READER_WORKERS: usize = 4;
/// How many reader jobs may wait for a worker.
const READER_QUEUE: usize = 32;
/// The pool that reads the `rgx` child's JSON stream.
pub(crate) static READERS: BoundedPool = BoundedPool::new(READER_WORKERS, READER_QUEUE);

/// Append starred paths not already in `scope`, preserving the engine's order.
pub(crate) fn scope_with_stars(scope: &[String], stars: &[String]) -> Vec<String> {
    let mut out: Vec<String> = scope.to_vec();
    for path in stars {
        if !out.contains(path) {
            out.push(path.clone());
        }
    }
    out
}

/// Run `rgx --json` over `paths` within the caller's `window`. Empty scope returns `Ok(vec![])`.
pub fn grep(
    binary: &str,
    query: &str,
    paths: &[String],
    window: Duration,
    lang: Lang,
) -> Result<Vec<GrepFile>, String> {
    // Single deadline shared across scope stats, process execution, and output reading.
    let deadline = Instant::now() + window;
    let scope = only_files(paths, deadline, lang)?;
    if Instant::now() >= deadline {
        // Distinguish expired deadline from an empty scope so callers don't report 0 matches.
        return Err(rgy_launcher::text::fill(
            Text::for_lang(lang).scope_late,
            &[&said(window)],
        ));
    }
    if scope.is_empty() {
        return Ok(Vec::new());
    }
    let (mode, pattern) = split_pattern(query);
    let (fixed, ml, dot_all, extra_arg): (bool, bool, bool, Option<(&str, &str)>) = match mode {
        ContentMode::Literal => (true, false, false, None),
        ContentMode::Regex => (false, false, false, None),
        ContentMode::Multiline => (false, true, false, None),
        ContentMode::DotAll => (false, true, true, None),
        ContentMode::JsonPath => match pattern.split_once(char::is_whitespace) {
            Some((expr, needle)) if !needle.trim().is_empty() => {
                (true, false, false, Some(("--json-path", expr)))
            }
            _ => (true, false, false, Some(("--json-path", pattern))),
        },
        ContentMode::Fact => match pattern.split_once(" -- ") {
            Some((flt, _)) => (true, false, false, Some(("--filter", flt.trim()))),
            None => (true, false, false, Some(("--filter", pattern.trim()))),
        },
        ContentMode::Fuzzy => {
            return Err(Text::for_lang(lang).rgx_no_symbols.to_string());
        }
        // Byte grep cannot answer symbol/semantic/hybrid/lexical queries.
        ContentMode::Symbol
        | ContentMode::Semantic
        | ContentMode::Hybrid
        | ContentMode::Lexical => {
            return Err(Text::for_lang(lang).rgx_no_symbols.to_string());
        }
    };
    let effective_pattern = match (
        mode,
        pattern.split_once(char::is_whitespace),
        pattern.split_once(" -- "),
    ) {
        (ContentMode::JsonPath, Some((_, needle)), _) if !needle.trim().is_empty() => needle.trim(),
        (ContentMode::JsonPath, _, _) => "",
        (ContentMode::Fact, _, Some((_, inner))) => inner.trim(),
        (ContentMode::Fact, _, None) => "",
        _ => pattern,
    };
    let multiline = ml || effective_pattern.contains('\n');

    let mut command = Command::new(binary);
    if let Some((flag, val)) = extra_arg {
        command.arg(flag).arg(val);
    }
    if fixed {
        command.arg("--fixed-strings");
    }
    if multiline {
        command.arg("-U");
    }
    if dot_all {
        command.arg("--multiline-dotall");
    }
    let pattern = effective_pattern;
    if case_insensitive(mode, pattern) {
        command.arg("-i");
    }
    command.arg("--json");
    command.arg("--");
    command.arg(pattern);
    for path in &scope {
        command.arg(path);
    }
    command.stdout(Stdio::piped());
    // Avoid deadlocking on an undrained stderr pipe.
    command.stderr(Stdio::null());
    // The launcher has no console: a console binary started from it without CREATE_NO_WINDOW opens a visible terminal window on Windows.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command.spawn().map_err(|e| {
        Text::for_lang(lang)
            .rgx_not_runnable
            .replace("{e}", &e.to_string())
    })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Text::for_lang(lang).rgx_no_output.to_string())?;

    // Drain stdout on the bounded reader pool so the caller can enforce `deadline`.
    let (tx, rx) = mpsc::channel();
    READERS.submit(Box::new(move || {
        // Lossily decode UTF-8 so a single non-UTF-8 line does not truncate later matches.
        let files = read_matches(
            std::io::BufReader::new(stdout)
                .split(b'\n')
                .map_while(Result::ok)
                .map(|line| String::from_utf8_lossy(&line).into_owned()),
        );
        let _ = tx.send(files);
    }));

    let left = deadline.saturating_duration_since(Instant::now());
    let files = match within(&rx, left, lang) {
        Ok(files) => files,
        Err(reason) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(reason);
        }
    };

    // `rg`/`rgx` exits 1 when nothing matched; treat that as `Ok`, not an error.
    let status = child.wait().map_err(|e| {
        rgy_launcher::text::fill(Text::for_lang(lang).rgx_ended_badly, &[&e.to_string()])
    })?;
    if !status.success() && status.code() != Some(1) {
        return Err(Text::for_lang(lang)
            .rgx_failed
            .replace("{status}", &status.to_string()));
    }
    Ok(files)
}

/// Wait for the reader pool result within the remaining `window`.
fn within(
    rx: &mpsc::Receiver<Vec<GrepFile>>,
    window: Duration,
    lang: Lang,
) -> Result<Vec<GrepFile>, String> {
    match rx.recv_timeout(window) {
        Ok(files) => Ok(files),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(rgy_launcher::text::fill(
            Text::for_lang(lang).rgx_no_answer,
            &[&said(window)],
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(Text::for_lang(lang).rgx_ended_silent.to_string())
        }
    }
}

/// The window, in a sentence.
fn said(window: Duration) -> String {
    if window.as_secs() == 0 {
        format!("{} ms", window.as_millis())
    } else {
        format!("{} s", window.as_secs())
    }
}

/// Filter `paths` to existing regular files (dropping directories to avoid tree walks).
fn only_files(paths: &[String], deadline: Instant, lang: Lang) -> Result<Vec<String>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let started = Instant::now();
    // Fail before queuing if already past deadline to avoid racing a 0-length recv into an empty scope.
    if started >= deadline {
        return Err(rgy_launcher::text::fill(
            Text::for_lang(lang).scope_not_ready_in,
            &[&said(deadline.saturating_duration_since(started))],
        ));
    }
    let (tx, rx) = mpsc::channel();
    let scope: Vec<String> = paths.to_vec();
    STATS.submit(Box::new(move || {
        let _ = tx.send(stat_files(&scope, deadline));
    }));
    let left = deadline.saturating_duration_since(Instant::now());
    match rx.recv_timeout(left) {
        Ok(scope) => Ok(scope),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(rgy_launcher::text::fill(
            Text::for_lang(lang).scope_not_ready_in,
            &[&said(deadline.saturating_duration_since(started))],
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(Text::for_lang(lang).scope_not_ready.to_string())
        }
    }
}

/// Keep only existing regular files, checking `deadline` before each uninterruptible `metadata` call.
fn stat_files(paths: &[String], deadline: Instant) -> Vec<String> {
    let mut scope = Vec::new();
    for path in paths {
        if Instant::now() >= deadline {
            break;
        }
        if std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
            scope.push(path.clone());
        }
    }
    scope
}

/// Split `query` into its `ContentMode` and engine pattern via `rgy_launcher::layer`;
pub fn split_pattern(query: &str) -> (ContentMode, &str) {
    match content_mode(query) {
        Some((mode, _)) => (mode, engine_pattern(query)),
        None => (ContentMode::Literal, query.trim()),
    }
}

/// Mirror daemon smart-case: fold patterns with no uppercase letters, except `ContentMode::Symbol`.
fn case_insensitive(mode: ContentMode, pattern: &str) -> bool {
    mode != ContentMode::Symbol && !pattern.chars().any(|c| c.is_uppercase())
}

/// Parse `match` records from `rgx --json` lines (ignoring `begin`, `end`, and `summary`).
fn read_matches(lines: impl Iterator<Item = String>) -> Vec<GrepFile> {
    let mut files: Vec<GrepFile> = Vec::new();
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(value) = rgy_proto::read_json(line) else {
            continue;
        };
        let Some(kind) = value.get("type").and_then(|t| t.as_str()) else {
            continue;
        };
        if kind != "match" {
            continue;
        }
        let Some(data) = value.get("data") else {
            continue;
        };
        let Some(path) = data
            .get("path")
            .and_then(|p| p.get("text"))
            .and_then(|t| t.as_str())
        else {
            continue;
        };
        let number = data
            .get("line_number")
            .and_then(|n| n.as_num())
            .unwrap_or(0.0) as usize;
        let text = data
            .get("lines")
            .and_then(|l| l.get("text"))
            .and_then(|t| t.as_str())
            .unwrap_or("");
        let text = text.strip_suffix('\n').unwrap_or(text);
        let text = text.strip_suffix('\r').unwrap_or(text);

        match files.iter_mut().find(|f| f.path == path) {
            Some(file) => file.lines.push((number, text.to_string())),
            None => files.push(GrepFile {
                path: path.to_string(),
                lines: vec![(number, text.to_string())],
            }),
        }
    }
    files
}

#[cfg(test)]
mod tests {

    /// Temporary directory removed automatically on drop.
    struct TempTree(std::path::PathBuf);

    impl TempTree {
        fn new(tag: &str) -> TempTree {
            let dir = std::env::temp_dir().join(format!(
                "{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            TempTree(dir)
        }
    }

    impl std::ops::Deref for TempTree {
        type Target = std::path::Path;

        fn deref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    use super::*;

    /// One record, the way rgx writes it.
    const SAMPLE: &[&str] = &[
        r#"{"type":"begin","data":{"path":{"text":"/a/notes.txt"}}}"#,
        r#"{"type":"match","adapter":"raw","data":{"path":{"text":"/a/notes.txt"},"lines":{"text":"the invoice total\n"},"line_number":42,"absolute_offset":100,"submatches":[{"match":{"text":"invoice"},"start":4,"end":11}]}}"#,
        r#"{"type":"match","adapter":"raw","data":{"path":{"text":"/a/notes.txt"},"lines":{"text":"another invoice\n"},"line_number":43,"absolute_offset":120,"submatches":[]}}"#,
        r#"{"type":"end","data":{"path":{"text":"/a/notes.txt"},"binary_offset":0,"stats":{"matched_lines":2}}}"#,
        r#"{"type":"summary","data":{"elapsed_total":{"human":"1 ms","nanos":1,"secs":0}}}"#,
    ];

    #[test]
    fn the_matches_are_read_out_of_the_stream() {
        let files = read_matches(SAMPLE.iter().map(|s| s.to_string()));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "/a/notes.txt");
        assert_eq!(files[0].lines.len(), 2);
        assert_eq!(files[0].lines[0], (42, "the invoice total".to_string()));
        assert_eq!(files[0].lines[1], (43, "another invoice".to_string()));
    }

    #[test]
    fn the_scope_carries_the_starred_paths() {
        let scope = ["a".to_string(), "b".to_string()];
        let stars = ["b".to_string(), "z".to_string()];
        assert_eq!(
            scope_with_stars(&scope, &stars),
            ["a", "b", "z"],
            "the engine's order first, the starred file that was missing after it"
        );
        assert_eq!(scope_with_stars(&scope, &[]), ["a", "b"]);
        assert_eq!(scope_with_stars(&[], &stars), ["b", "z"]);
    }

    #[test]
    fn a_line_that_is_not_json_is_skipped() {
        let mixed = [
            "not json at all",
            r#"{"type":"match","data":{"path":{"text":"/a/x.txt"},"lines":{"text":"y\n"},"line_number":1}}"#,
            "",
        ];
        let files = read_matches(mixed.iter().map(|s| s.to_string()));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "/a/x.txt");
    }

    #[test]
    fn the_pattern_is_a_literal_unless_it_asks_for_the_engine() {
        assert_eq!(split_pattern("invoice"), (ContentMode::Literal, "invoice"));
        assert_eq!(
            split_pattern("grep:invoice"),
            (ContentMode::Literal, "invoice")
        );
        assert_eq!(
            split_pattern("content:invoice"),
            (ContentMode::Literal, "invoice")
        );
        assert_eq!(split_pattern("regex:^inv"), (ContentMode::Regex, "^inv"));
    }

    #[test]
    fn the_prefix_is_read_the_way_a_person_types_it() {
        assert_eq!(
            split_pattern("Grep:Invoice"),
            (ContentMode::Literal, "Invoice")
        );
        assert_eq!(split_pattern("REGEX:^inv"), (ContentMode::Regex, "^inv"));
    }

    #[test]
    fn a_symbol_is_a_mode_of_its_own() {
        assert_eq!(split_pattern("sym:total"), (ContentMode::Symbol, "total"));
    }

    #[test]
    fn the_fallback_refuses_a_symbol() {
        let dir = std::env::temp_dir().join(format!("rgy-rgxy-sym-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        std::fs::write(&file, "zebra\n").unwrap();
        let scope = vec![file.to_string_lossy().into_owned()];

        let answer = grep(
            "rgx",
            "sym:total",
            &scope,
            Duration::from_secs(5),
            Lang::English,
        );
        assert!(answer.is_err(), "a symbol is not a byte grep: {answer:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_scope_is_an_empty_answer() {
        let answer = grep("rgx", "invoice", &[], Duration::from_secs(5), Lang::English);
        assert!(answer.expect("the answer").is_empty());
    }

    #[test]
    fn a_folder_in_the_scope_is_not_read() {
        let dir = std::env::temp_dir().join(format!("rgy-rgxy-scope-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        std::fs::write(&file, "zebra\n").unwrap();
        let scope = vec![
            dir.to_string_lossy().into_owned(),
            file.to_string_lossy().into_owned(),
        ];
        let kept = only_files(
            &scope,
            Instant::now() + Duration::from_secs(5),
            Lang::English,
        )
        .expect("the scope resolves");
        assert_eq!(kept.len(), 1, "only the file is kept: {kept:?}");
        assert!(kept[0].ends_with("notes.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Expired deadlines skip stats and return a scope error without waiting.
    #[test]
    fn the_scope_stats_stop_at_the_deadline() {
        let dir = std::env::temp_dir().join(format!("rgy-rgxy-deadline-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        std::fs::write(&file, "zebra\n").unwrap();
        let scope = vec![file.to_string_lossy().into_owned()];

        let gone = Instant::now() - Duration::from_millis(1);
        let kept = stat_files(&scope, gone);
        assert!(
            kept.is_empty(),
            "the stats do not start after the deadline: {kept:?}"
        );

        let err = only_files(&scope, gone, Lang::English).expect_err("the window is gone");
        assert!(err.contains("scope"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_fallback_gives_up_when_the_window_is_gone() {
        let dir = std::env::temp_dir().join(format!("rgy-rgxy-nowindow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        std::fs::write(&file, "zebra\n").unwrap();
        let scope = vec![file.to_string_lossy().into_owned()];

        let err = grep("rgx", "grep:zebra", &scope, Duration::ZERO, Lang::English)
            .expect_err("there was no time to answer");
        assert!(err.contains("scope"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// End-to-end check when `rgx` is installed on this machine.
    #[test]
    fn the_fallback_answers_when_the_machine_has_the_binary() {
        let Some(binary) = crate::tools::rgx() else {
            eprintln!("the rgx binary is not installed here; the fallback is not exercised");
            return;
        };
        let dir = TempTree::new("rgy-rgxy-rgx");
        let file = dir.join("notes.txt");
        std::fs::write(&file, "draft with zebra marker\n").unwrap();
        let scope = vec![file.to_string_lossy().into_owned()];

        let files = grep(
            &binary,
            "grep:zebra",
            &scope,
            Duration::from_secs(5),
            Lang::English,
        )
        .expect("the fallback answers");
        assert_eq!(files.len(), 1, "the fallback found the file");
        assert_eq!(files[0].lines.len(), 1);
        assert!(
            files[0].lines[0].1.contains("zebra"),
            "the line that matched is in the answer: {:?}",
            files[0].lines
        );
    }

    #[test]
    fn the_fallback_gives_up_in_the_window_it_is_given() {
        // Keep `_tx` alive so `within` times out instead of seeing `Disconnected`.
        let (_tx, rx) = mpsc::channel();
        let started = std::time::Instant::now();
        let err = within(&rx, Duration::from_millis(200), Lang::English)
            .expect_err("no answer is coming");
        assert!(err.contains("did not answer"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the fallback waited for its window, not for a private one"
        );
    }

    #[test]
    fn nothing_to_match_is_not_a_failure() {
        // `rg` exits 1 when nothing matched, and that is an answer.
        let Some(binary) = crate::tools::rgx() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("rgy-rgxy-nomatch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        std::fs::write(&file, "draft with zebra marker\n").unwrap();
        let scope = vec![file.to_string_lossy().into_owned()];

        let files = grep(
            &binary,
            "grep:quimera",
            &scope,
            Duration::from_secs(5),
            Lang::English,
        )
        .expect("no match is not a failure");
        assert!(
            files.is_empty(),
            "nothing matched, and the launcher says so"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_case_is_the_engines_rule() {
        assert!(case_insensitive(ContentMode::Literal, "total"));
        assert!(!case_insensitive(ContentMode::Literal, "Total"));
        assert!(case_insensitive(ContentMode::Regex, "^inv"));
        assert!(!case_insensitive(ContentMode::Regex, "^Inv"));
        assert!(case_insensitive(ContentMode::Literal, r"total\d"));
        assert!(!case_insensitive(ContentMode::Literal, r"Total\d"));
        assert!(!case_insensitive(ContentMode::Symbol, "total"));
    }

    #[test]
    fn the_fallback_folds_the_case_the_way_the_daemon_does() {
        let Some(binary) = crate::tools::rgx() else {
            eprintln!("the rgx binary is not installed here; the fallback is not exercised");
            return;
        };
        let dir = std::env::temp_dir().join(format!("rgy-rgxy-case-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        std::fs::write(&file, "draft with Zebra marker\n").unwrap();
        let scope = vec![file.to_string_lossy().into_owned()];

        let folded = grep(
            &binary,
            "grep:zebra",
            &scope,
            Duration::from_secs(5),
            Lang::English,
        )
        .expect("the fallback answers");
        assert_eq!(folded.len(), 1, "the pattern has no uppercase, so it folds");

        let exact = grep(
            &binary,
            "grep:ZEBRA",
            &scope,
            Duration::from_secs(5),
            Lang::English,
        )
        .expect("the fallback answers");
        assert!(
            exact.is_empty(),
            "the pattern has an uppercase, so the match is exact: {exact:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Concurrent and repeated scope stats never grow `STATS` beyond `STAT_WORKERS`.
    #[test]
    fn many_overlapping_scopes_do_not_grow_the_worker_count() {
        let dir = TempTree::new("rgy-rgxy-bound");
        let file = dir.join("notes.txt");
        std::fs::write(&file, "zebra\n").unwrap();
        let scope: Vec<String> = vec![file.to_string_lossy().into_owned()];

        let callers: Vec<_> = (0..32)
            .map(|_| {
                let scope = scope.clone();
                std::thread::spawn(move || {
                    only_files(
                        &scope,
                        Instant::now() + Duration::from_secs(5),
                        Lang::English,
                    )
                })
            })
            .collect();
        for caller in callers {
            let kept = caller
                .join()
                .expect("the caller did not panic")
                .expect("a healthy scope is resolved");
            assert_eq!(kept.len(), 1, "the file is in the scope: {kept:?}");
        }

        for _ in 0..256 {
            let kept = only_files(
                &scope,
                Instant::now() + Duration::from_secs(5),
                Lang::English,
            )
            .expect("a healthy scope is resolved");
            assert_eq!(kept.len(), 1, "the file is in the scope: {kept:?}");
        }

        let workers = STATS.workers.load(Ordering::Acquire);
        assert_eq!(
            workers, STAT_WORKERS,
            "the pool started exactly its bound of workers"
        );
        assert!(
            workers <= STAT_WORKERS,
            "no query grows the thread count beyond the bound: {workers}"
        );
    }

    #[test]
    fn a_job_the_queue_makes_room_for_tells_its_owner() {
        static POOL: BoundedPool = BoundedPool::new(1, 2);
        let (release, released) = mpsc::channel::<()>();
        let (took, taken) = mpsc::channel::<()>();
        let (said, heard) = mpsc::channel::<&'static str>();
        let run = |name: &'static str| {
            let said = said.clone();
            Box::new(move || {
                let _ = said.send(name);
            }) as Job
        };
        let tell = |what: &'static str| {
            let said = said.clone();
            Some(Box::new(move || {
                let _ = said.send(what);
            }) as Box<dyn FnOnce() + Send>)
        };

        // The one worker is held, two jobs fill the queue, and a third makes room.
        // The worker is waited for until it holds the job: queued behind it is not
        // queued in its place.
        POOL.submit(Box::new(move || {
            let _ = took.send(());
            let _ = released.recv();
        }));
        taken
            .recv_timeout(Duration::from_secs(5))
            .expect("the worker took the job that holds it");
        POOL.submit_or(run("first"), tell("first went unrun"));
        POOL.submit_or(run("second"), tell("second went unrun"));
        assert!(
            heard.try_recv().is_err(),
            "nothing has run or gone while the worker is held"
        );
        assert!(
            !POOL.wait_idle(Duration::from_millis(20)),
            "and the pool is not idle"
        );
        POOL.submit_or(run("third"), tell("third went unrun"));
        assert_eq!(
            heard.recv_timeout(Duration::from_secs(5)),
            Ok("first went unrun"),
            "the queue made room, and the job it dropped said so"
        );

        // Let the worker go: the rest run, in order, and nothing else goes unrun.
        let _ = release.send(());
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)), Ok("second"));
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)), Ok("third"));
        assert!(POOL.wait_idle(Duration::from_secs(5)), "the pool is idle");
        assert!(heard.try_recv().is_err(), "and nothing else went unrun");
    }

    #[test]
    fn a_job_that_panics_does_not_take_the_worker_with_it() {
        static POOL: BoundedPool = BoundedPool::new(1, 4);
        let (said, heard) = mpsc::channel::<&'static str>();
        let told = {
            let said = said.clone();
            Some(Box::new(move || {
                let _ = said.send("the panicking job went unrun");
            }) as Box<dyn FnOnce() + Send>)
        };
        let next = {
            let said = said.clone();
            Box::new(move || {
                let _ = said.send("the next job ran");
            }) as Job
        };

        POOL.submit_or(Box::new(|| panic!("a job with a bug in it")), told);
        POOL.submit(next);
        assert_eq!(
            heard.recv_timeout(Duration::from_secs(5)),
            Ok("the panicking job went unrun"),
            "its owner is told the job did not finish"
        );
        assert_eq!(
            heard.recv_timeout(Duration::from_secs(5)),
            Ok("the next job ran"),
            "the worker outlived the panic"
        );
        assert_eq!(POOL.worker_count(), 1, "and it is the same worker");
    }
}
