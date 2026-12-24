// SPDX-License-Identifier: AGPL-3.0-only

//! Pipe rgy search results to an external picker (`fzf`/`sk` by default).

#![no_std]

extern crate alloc;
#[cfg(any(test, feature = "std"))]
#[macro_use]
extern crate std;

#[cfg(feature = "std")]
use alloc::boxed::Box;
use alloc::string::String;
#[cfg(feature = "std")]
use alloc::string::ToString;
use alloc::vec::Vec;

/// The error the picker reports: a sentence a person reads.
pub type Error = String;

/// The result of an operation that can fail with a sentence.
pub type Result<T> = core::result::Result<T, Error>;

/// Pickers supporting `--read0` / `--print0` for NUL-separated records.
pub const NUL_CAPABLE: &[&str] = &["fzf", "sk"];

/// Default picker names searched on `PATH` (first match wins).
pub const CANDIDATES: &[&str] = NUL_CAPABLE;

/// Unix `ETXTBSY` errno (26 on Linux, macOS, and BSDs).
#[cfg(feature = "std")]
#[cfg(unix)]
const ETXTBSY: i32 = 26;

/// How the picker reads its list and writes its selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Separator {
    Line,
    Nul,
}

impl Separator {
    /// Flags enabling this separator on compatible pickers.
    pub fn args(&self) -> &'static [&'static str] {
        match self {
            Separator::Line => &[],
            Separator::Nul => &["--read0", "--print0"],
        }
    }

    /// The byte that separates the records.
    pub fn byte(&self) -> u8 {
        match self {
            Separator::Line => b'\n',
            Separator::Nul => 0,
        }
    }

    /// Split what the picker wrote into records.
    pub fn split<'a>(&self, bytes: &'a [u8]) -> Vec<&'a [u8]> {
        let mut out = Vec::new();
        match self {
            Separator::Line => {
                for part in bytes.split(|b| *b == b'\n') {
                    if !part.is_empty() {
                        out.push(part);
                    }
                }
            }
            Separator::Nul => {
                for part in bytes.split(|b| *b == 0) {
                    if !part.is_empty() {
                        out.push(part);
                    }
                }
            }
        }
        out
    }
}

/// Resolve the separator `binary` supports; non-[`NUL_CAPABLE`] pickers fall back to [`Separator::Line`].
pub fn separator_for(binary: &str, requested: Separator) -> Separator {
    match requested {
        Separator::Line => Separator::Line,
        Separator::Nul => {
            let stem = stem(binary);
            if NUL_CAPABLE
                .iter()
                .any(|name| stem.eq_ignore_ascii_case(name))
            {
                Separator::Nul
            } else {
                Separator::Line
            }
        }
    }
}

/// The name of the picker, without the directory and without the extension.
fn stem(binary: &str) -> &str {
    let name = binary.rsplit(['/', '\\']).next().unwrap_or(binary);
    match name.rfind('.') {
        Some(dot) if dot > 0 => &name[..dot],
        _ => name,
    }
}

/// Whether the picker keeps the order it was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// Preserve input order via `--no-sort` when the picker supports it.
    Keep,
    Sort,
}

/// Pickers that accept `--no-sort`.
pub const ORDER_AWARE: &[&str] = &["fzf", "sk"];

/// Picker invocation options.
pub struct Request<'a> {
    pub args: &'a [String],
    pub binary: Option<&'a str>,
    pub separator: Separator,
    /// Whether the picker keeps the order it was given.
    pub order: Order,
}

impl<'a> Request<'a> {
    /// A request with the line separator and no picker named.
    pub fn new(args: &'a [String]) -> Request<'a> {
        Request {
            args,
            binary: None,
            separator: Separator::Line,
            order: Order::Sort,
        }
    }
}

/// The search to offer, run on its own thread so its bytes reach the picker as they are produced rather than after the whole walk finishes.
#[cfg(feature = "std")]
pub type Search =
    Box<dyn FnOnce(&mut (dyn std::io::Write + Send + 'static)) -> Result<bool> + Send + 'static>;

/// Map picker exit code to contract status (`0` selected, `1` empty/dismissed via 0/1/130, else `Err`).
pub fn status(code: i32, no_selection: bool) -> Result<i32> {
    match (code, no_selection) {
        (0, false) => Ok(0),
        (0 | 1 | 130, _) => Ok(1),
        c => Err(alloc::format!("the picker exited with {}", c.0)),
    }
}

/// The picker that will run, and the separator it will speak.
#[cfg(feature = "std")]
struct Plan {
    // Kept as `PathBuf` so non-UTF-8 Unix `PATH` entries reach `Command::new` intact.
    binary: std::path::PathBuf,
    separator: Separator,
}

/// Lossy path string used only for ASCII picker-name matching (`fzf`, `sk`).
#[cfg(feature = "std")]
fn picker_name(binary: &std::path::Path) -> String {
    binary.to_string_lossy().into_owned()
}

/// Resolve the picker binary and its input separator.
#[cfg(feature = "std")]
fn plan(req: &Request<'_>) -> Result<Plan> {
    let binary = match req.binary {
        Some(p) => std::path::PathBuf::from(p),
        None => locate().ok_or_else(|| {
            alloc::format!(
                "the picker needs one of {} on PATH (install one, or point --fzf-binary at another picker)",
                CANDIDATES.join(", ")
            )
        })?,
    };
    Ok(Plan {
        separator: separator_for(&picker_name(&binary), req.separator),
        binary,
    })
}

/// Run `search` piped into the picker and return `(exit_status, selected_records)`.
#[cfg(feature = "std")]
pub fn pick_records(search: Search, req: &Request<'_>) -> Result<(i32, Vec<Vec<u8>>)> {
    let plan = plan(req)?;
    run(search, req, &plan)
}

/// Spawn the picker, retrying briefly on `ETXTBSY` (e.g. script/binary still being written).
#[cfg(feature = "std")]
#[cfg(unix)]
fn spawn(command: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(e) if e.raw_os_error() == Some(ETXTBSY) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Spawn the picker (Windows has no `ETXTBSY`).
#[cfg(feature = "std")]
#[cfg(not(unix))]
fn spawn(command: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    command.spawn()
}

/// Read picker stdout to EOF, surfacing I/O errors instead of mapping them to exit 1.
#[cfg(feature = "std")]
fn read_selection<R: std::io::Read>(reader: &mut R, out: &mut Vec<u8>) -> Result<()> {
    reader
        .read_to_end(out)
        .map(|_| ())
        .map_err(|e| alloc::format!("the picker's selection could not be read: {e}"))
}

/// Runs the picker and reads back what it chose.
#[cfg(feature = "std")]
fn run(search: Search, req: &Request<'_>, plan: &Plan) -> Result<(i32, Vec<Vec<u8>>)> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;

    let mut command = Command::new(&plan.binary);
    command
        .args(plan.separator.args())
        .args(order_args(req.order, &picker_name(&plan.binary)))
        .args(req.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Inherit stderr so picker errors aren't swallowed.
        .stderr(Stdio::inherit());
    let mut child = spawn(&mut command)
        .map_err(|e| alloc::format!("the picker cannot run {}: {e}", plan.binary.display()))?;

    let stdin = child.stdin.take().expect("stdin was piped");
    let (tx, rx) = mpsc::channel();
    let requested = req.separator;
    let separator = plan.separator;
    let writer = std::thread::spawn(move || {
        let mut out = Reflow::new(stdin, requested, separator);
        let result = search(&mut out);
        let finished = if result.is_ok() { out.finish() } else { Ok(()) };
        let dropped = out.dropped();
        drop(out);
        let _ = tx.send((result, finished, dropped));
    });

    let mut selected: Vec<u8> = Vec::new();
    // Defer read error until child and writer thread are reaped.
    let mut read_error: Option<Error> = None;
    if let Some(mut stdout) = child.stdout.take()
        && let Err(err) = read_selection(&mut stdout, &mut selected)
    {
        read_error = Some(err);
    }
    let code = wait(&mut child);
    let (searched, finished, dropped) = rx.recv().unwrap_or((Ok(false), Ok(()), 0));
    let joined = writer.join();
    // Surface search panics as errors (exit 2) rather than empty matches (exit 1).
    if let Err(payload) = joined {
        return Err(alloc::format!(
            "the search panicked: {}",
            panic_message(payload)
        ));
    }

    searched?;
    finished.map_err(|e| alloc::format!("the picker stopped reading the list: {e}"))?;
    if let Some(err) = read_error {
        return Err(err);
    }
    if dropped > 0 {
        let _ = writeln!(std::io::stderr(), "{}", uncarryable(dropped, separator));
    }
    let records: Vec<Vec<u8>> = separator
        .split(&selected)
        .into_iter()
        .map(|r| r.to_vec())
        .collect();
    Ok((status(code, records.is_empty())?, records))
}

/// Translates records from `from` to `to` separator, dropping any record containing `to`'s delimiter (or `\r` for line mode) even when `from == to`.
#[cfg(feature = "std")]
struct Reflow<W> {
    inner: W,
    from: Separator,
    to: Separator,
    record: Vec<u8>,
    /// Whether the record being read already holds the byte the picker separates on.
    poisoned: bool,
    dropped: usize,
}

#[cfg(feature = "std")]
impl<W: std::io::Write> Reflow<W> {
    fn new(inner: W, from: Separator, to: Separator) -> Reflow<W> {
        Reflow {
            inner,
            from,
            to,
            record: Vec::new(),
            poisoned: false,
            dropped: 0,
        }
    }

    /// The record ends here: it is offered whole, or not at all.
    fn end_record(&mut self) -> std::io::Result<()> {
        if self.poisoned || !self.carryable() {
            self.dropped += 1;
        } else {
            self.inner.write_all(&self.record)?;
            self.inner.write_all(&[self.to.byte()])?;
        }
        self.record.clear();
        self.poisoned = false;
        Ok(())
    }

    /// Flush the trailing unterminated record, if carryable.
    fn finish(&mut self) -> std::io::Result<()> {
        if self.poisoned || !self.carryable() {
            self.dropped += 1;
        } else if !self.record.is_empty() {
            self.inner.write_all(&self.record)?;
        }
        self.record.clear();
        self.poisoned = false;
        Ok(())
    }

    fn carryable(&self) -> bool {
        carryable_in(self.to, &self.record)
    }

    /// How many records the picker could not be handed.
    fn dropped(&self) -> usize {
        self.dropped
    }
}

#[cfg(feature = "std")]
impl<W: std::io::Write> std::io::Write for Reflow<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // Also validates records when `from == to`.
        let from = self.from.byte();
        let to = self.to.byte();
        for &byte in buf {
            if byte == from {
                self.end_record()?;
            } else if byte == to {
                self.poisoned = true;
                self.record.clear();
            } else if !self.poisoned {
                self.record.push(byte);
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Extract the message from a thread panic payload.
#[cfg(feature = "std")]
fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    match payload.downcast::<String>() {
        Ok(text) => *text,
        Err(payload) => match payload.downcast::<&str>() {
            Ok(text) => (*text).to_string(),
            Err(_) => "the reason was not a string".to_string(),
        },
    }
}

/// Format a stderr warning for records dropped because they contain the separator.
#[cfg(feature = "std")]
fn uncarryable(dropped: usize, to: Separator) -> String {
    let (byte, reads) = match to {
        Separator::Line => ("a newline", "one record per line"),
        Separator::Nul => ("a NUL byte", "one record per NUL byte"),
    };
    if dropped == 1 {
        alloc::format!(
            "1 record was not offered to the picker: it carries {byte}, and the picker reads {reads}"
        )
    } else {
        alloc::format!(
            "{dropped} records were not offered to the picker: they carry {byte}, and the picker reads {reads}"
        )
    }
}

/// True if `record` contains no `\n` or `\r` (line readers strip trailing `\r`).
pub fn carries_line(record: &[u8]) -> bool {
    !record.contains(&b'\n') && !record.contains(&b'\r')
}

/// True if `record` can be represented whole with `separator` (`no_std`).
pub fn carryable_in(separator: Separator, record: &[u8]) -> bool {
    match separator {
        Separator::Line => carries_line(record),
        Separator::Nul => !record.contains(&0),
    }
}

/// Format a warning for paths dropped from line-delimited output.
pub fn uncarryable_paths(dropped: usize) -> alloc::string::String {
    if dropped == 1 {
        alloc::string::String::from(
            "1 path was left out: it carries a line break, and the output is one path per line",
        )
    } else {
        alloc::format!(
            "{dropped} paths were left out: they carry a line break, and the output is one path per line"
        )
    }
}

/// Run `search` piped into the picker and print selections in `req.separator`.
#[cfg(feature = "std")]
pub fn pick(search: Search, req: &Request<'_>) -> Result<i32> {
    let plan = plan(req)?;
    let (code, records) = run(search, req, &plan)?;
    if code == 0 && !records.is_empty() {
        let mut out = std::io::stdout();
        print_selection(&records, req, &mut out)
            .map_err(|e| alloc::format!("the selection could not be printed: {e}"))?;
    }
    Ok(code)
}

/// Write selected records in `req.separator`, dropping and warning on uncarryable ones.
#[cfg(feature = "std")]
fn print_selection<W: std::io::Write>(
    records: &[Vec<u8>],
    req: &Request<'_>,
    out: &mut W,
) -> std::io::Result<()> {
    let mut dropped = 0;
    for record in records {
        if !carryable_in(req.separator, record) {
            dropped += 1;
            continue;
        }
        out.write_all(record)?;
        out.write_all(&[req.separator.byte()])?;
    }
    out.flush()?;
    if dropped > 0 {
        eprintln!("{}", uncarryable(dropped, req.separator));
    }
    Ok(())
}

/// The flags that carry the order, when the picker understands them.
#[cfg(feature = "std")]
fn order_args(order: Order, binary: &str) -> &'static [&'static str] {
    match order {
        Order::Sort => &[],
        Order::Keep => {
            let stem = stem(binary);
            if ORDER_AWARE
                .iter()
                .any(|name| stem.eq_ignore_ascii_case(name))
            {
                &["--no-sort"]
            } else {
                &[]
            }
        }
    }
}

/// Reaps the picker. A child that died from a signal has no exit code of its own; it is reported as 1, which reads as "nothing was selected".
#[cfg(feature = "std")]
fn wait(child: &mut std::process::Child) -> i32 {
    match child.wait() {
        Ok(s) => s.code().unwrap_or(1),
        Err(_) => 1,
    }
}

/// The picker on `PATH`, memoised per process.
#[cfg(feature = "std")]
fn locate() -> Option<std::path::PathBuf> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static FOUND: OnceLock<Mutex<HashMap<String, Option<std::path::PathBuf>>>> = OnceLock::new();
    let mut memo = FOUND
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap();
    for name in CANDIDATES {
        let hit = memo
            .entry((*name).to_string())
            .or_insert_with(|| scan(name));
        if let Some(path) = hit.as_ref() {
            return Some(path.clone());
        }
    }
    None
}

/// Whether the resolved picker is fzf.
#[cfg(feature = "std")]
pub fn is_fzf(binary: Option<&str>) -> bool {
    match binary {
        Some(named) => stem(named).eq_ignore_ascii_case("fzf"),
        None => locate()
            .map(|found| stem(&picker_name(&found)).eq_ignore_ascii_case("fzf"))
            .unwrap_or(false),
    }
}

/// Whether the resolved picker accepts `fzf`'s `--color` flag syntax.
#[cfg(feature = "std")]
pub fn takes_colour_flags(binary: Option<&str>) -> bool {
    is_fzf(binary)
}

/// The preview command fzf runs for the selected line: `<program> <verb> {}`.
#[cfg(feature = "std")]
pub fn preview_command(program: &std::path::Path, verb: &str) -> String {
    let exe = program.to_string_lossy();
    #[cfg(windows)]
    let quoted = alloc::format!("\"{exe}\"");
    #[cfg(not(windows))]
    let quoted = alloc::format!("'{}'", exe.replace('\'', "'\\''"));
    alloc::format!("{quoted} {verb} {{}}")
}

/// Default `--preview` / `--preview-window` for fzf when the user gave none.
#[cfg(feature = "std")]
pub fn preview_args(binary: Option<&str>, args: &[String], command: &str) -> Vec<String> {
    if !is_fzf(binary) {
        return Vec::new();
    }
    let has = |flag: &str| {
        args.iter()
            .any(|a| a == flag || a.starts_with(&alloc::format!("{flag}=")))
    };
    if has("--preview") {
        return Vec::new();
    }
    let mut out = alloc::vec![String::from("--preview"), String::from(command),];
    if !has("--preview-window") {
        out.push(String::from("--preview-window"));
        out.push(String::from("right:60%:wrap"));
    }
    out
}

/// True if `path` is an executable regular file (checks mode bits on Unix).
#[cfg(feature = "std")]
fn executable(path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Find `binary` in `dir`, preferring `.exe`/`.bat`/`.cmd` before bare names on Windows.
#[cfg(feature = "std")]
fn candidate_in(dir: &std::path::Path, binary: &str) -> Option<std::path::PathBuf> {
    let bare = dir.join(binary);
    #[cfg(windows)]
    {
        for ext in ["exe", "bat", "cmd"] {
            let named = bare.with_extension(ext);
            if executable(&named) {
                return Some(named);
            }
        }
    }
    if executable(&bare) { Some(bare) } else { None }
}

/// Look for one picker on `PATH`.
#[cfg(feature = "std")]
fn scan(binary: &str) -> Option<std::path::PathBuf> {
    if binary.contains('/') || binary.contains('\\') {
        let named = std::path::PathBuf::from(binary);
        return executable(&named).then_some(named);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| candidate_in(&dir, binary))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "std")]
    use std::io::Write;

    #[test]
    fn a_selection_is_zero_and_a_dismissal_is_one() {
        assert_eq!(status(0, false).unwrap(), 0);
        assert_eq!(status(0, true).unwrap(), 1);
        // The picker's own "no match" and "user pressed ESC" statuses.
        assert_eq!(status(1, true).unwrap(), 1);
        assert_eq!(status(130, true).unwrap(), 1);
        // Anything else is a broken picker, not a search with no matches.
        assert!(status(2, true).is_err());
        assert!(status(127, true).is_err());
    }

    #[test]
    fn the_default_search_looks_for_the_pickers_that_read_nul() {
        assert_eq!(CANDIDATES, NUL_CAPABLE);
        assert!(CANDIDATES.contains(&"fzf"));
        assert!(CANDIDATES.contains(&"sk"));
        assert!(!CANDIDATES.contains(&"peco"));
        assert!(!CANDIDATES.contains(&"fz"));
    }

    #[test]
    fn the_separator_follows_the_picker() {
        // fzf and sk read a NUL-separated list, wherever they are.
        assert_eq!(separator_for("fzf", Separator::Nul), Separator::Nul);
        assert_eq!(separator_for("sk", Separator::Nul), Separator::Nul);
        assert_eq!(
            separator_for("/usr/bin/fzf", Separator::Nul),
            Separator::Nul
        );
        assert_eq!(
            separator_for("C:/bin/sk.exe", Separator::Nul),
            Separator::Nul
        );
        // A picker that does not know `--read0` gets the lines.
        assert_eq!(separator_for("peco", Separator::Nul), Separator::Line);
        assert_eq!(
            separator_for("/usr/local/bin/fz", Separator::Nul),
            Separator::Line
        );
        // A picker rgy does not know by name gets the lines too: every picker reads lines, and only fzf and sk are known to read NUL.
        assert_eq!(
            separator_for("/opt/my-picker", Separator::Nul),
            Separator::Line
        );
        // A line list is a line list, whoever reads it.
        assert_eq!(separator_for("fzf", Separator::Line), Separator::Line);
        assert_eq!(separator_for("peco", Separator::Line), Separator::Line);
    }

    #[test]
    fn a_nul_record_keeps_a_path_that_has_a_tab_in_it() {
        let raw = b"src/a\tb.txt\0src/c.txt\0";
        let records = Separator::Nul.split(raw);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0], b"src/a\tb.txt");
        assert_eq!(records[1], b"src/c.txt");
    }

    #[test]
    fn a_line_record_splits_on_the_newline() {
        let raw = b"src/a.txt\nsrc/b.txt\n";
        let records = Separator::Line.split(raw);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0], b"src/a.txt");
    }

    #[test]
    fn an_empty_selection_is_no_records() {
        assert!(Separator::Nul.split(b"").is_empty());
        assert!(Separator::Nul.split(b"\0\0").is_empty());
    }

    #[cfg(feature = "std")]
    #[test]
    fn an_absent_name_is_not_located() {
        assert!(scan("rgy-no-such-picker").is_none());
        assert!(scan("rgy-no-such-picker/sub").is_none());
    }

    #[cfg(feature = "std")]
    #[test]
    fn only_a_picker_that_knows_the_flag_is_told_to_keep_the_order() {
        assert_eq!(order_args(Order::Keep, "/usr/bin/fzf"), &["--no-sort"]);
        assert_eq!(order_args(Order::Keep, "C:/bin/sk.exe"), &["--no-sort"]);
        assert!(order_args(Order::Keep, "/usr/bin/peco").is_empty());
        assert!(order_args(Order::Sort, "/usr/bin/fzf").is_empty());
    }

    #[cfg(feature = "std")]
    #[test]
    fn only_fzf_is_asked_about_the_colours() {
        assert!(takes_colour_flags(Some("/usr/bin/fzf")));
        assert!(takes_colour_flags(Some("C:/bin/fzf.exe")));
        assert!(!takes_colour_flags(Some("/usr/bin/sk")));
        assert!(!takes_colour_flags(Some("C:/bin/peco.exe")));
        assert!(!takes_colour_flags(Some("fzf-like")));
    }

    #[cfg(feature = "std")]
    #[test]
    fn fzf_gets_a_preview_pane_unless_the_user_said_otherwise() {
        let none: Vec<String> = Vec::new();
        let args = preview_args(Some("fzf"), &none, "rgy preview {}");
        assert_eq!(
            args,
            [
                "--preview".to_string(),
                "rgy preview {}".to_string(),
                "--preview-window".to_string(),
                "right:60%:wrap".to_string()
            ]
        );
        // Another picker is left alone: the flag is fzf's.
        assert!(preview_args(Some("sk"), &none, "rgy preview {}").is_empty());
        assert!(preview_args(Some("peco"), &none, "rgy preview {}").is_empty());
        // A preview of the user's own wins (and is also the opt-out).
        let own = vec![String::from("--preview=bat {}")];
        assert!(preview_args(Some("fzf"), &own, "rgy preview {}").is_empty());
        let own = vec![String::from("--preview"), String::from("cat {}")];
        assert!(preview_args(Some("fzf"), &own, "rgy preview {}").is_empty());
        // The window is only added when the user did not set one.
        let window = vec![String::from("--preview-window=down:40%")];
        let args = preview_args(Some("fzf"), &window, "rgy preview {}");
        assert_eq!(
            args,
            ["--preview".to_string(), "rgy preview {}".to_string()]
        );
    }

    #[cfg(feature = "std")]
    #[test]
    fn the_preview_command_carries_the_program_and_the_verb() {
        let command = preview_command(std::path::Path::new("/opt/rgy/rgy"), "preview");
        #[cfg(not(windows))]
        assert!(command.starts_with('\''), "{command}");
        #[cfg(windows)]
        assert!(command.starts_with('"'), "{command}");
        assert!(command.ends_with(" preview {}"), "{command}");
        assert!(command.contains("/opt/rgy/rgy"), "{command}");
    }

    #[cfg(feature = "std")]
    #[test]
    fn a_picker_that_reads_lines_gets_the_lines() {
        // The records go in the separator the caller wrote them in, and come out in the one the picker reads.
        let mut buf: Vec<u8> = Vec::new();
        {
            let mut out = Reflow::new(&mut buf, Separator::Nul, Separator::Line);
            std::io::Write::write_all(&mut out, b"src/a.txt\0src/b.txt\0").unwrap();
        }
        assert_eq!(buf, b"src/a.txt\nsrc/b.txt\n");
    }

    #[cfg(feature = "std")]
    #[test]
    fn a_record_the_picker_cannot_carry_is_not_offered_at_all() {
        // A path with a newline in it cannot be handed to a picker that reads lines, and half of it is a path that does not exist.
        let mut buf: Vec<u8> = Vec::new();
        {
            let mut out = Reflow::new(&mut buf, Separator::Nul, Separator::Line);
            out.write_all(b"src/a.txt\0src/has\nnewline.txt\0src/c.txt\0")
                .unwrap();
        }
        // What the picker reads is two whole records: the one that cannot be carried is not there, and it is not there in halves either.
        assert_eq!(buf, b"src/a.txt\nsrc/c.txt\n");
    }

    #[test]
    fn a_record_that_carries_a_line_break_is_not_one_line() {
        assert!(carries_line(b"src/a.txt"), "a plain path is one line");
        assert!(carries_line(b"src/a b.txt"), "a space is not a break");
        assert!(!carries_line(b"src/has\nnewline.txt"), "the newline");
        assert!(!carries_line(b"src/has\rreturn.txt"), "the carriage return");
        // And the warning says what is missing and why.
        let warning = uncarryable_paths(2);
        assert!(warning.contains("2 paths"), "{warning}");
        assert!(warning.contains("line break"), "{warning}");
        assert!(warning.contains("one path per line"), "{warning}");
    }

    #[cfg(feature = "std")]
    #[test]
    fn the_records_the_picker_cannot_carry_are_counted_and_named() {
        let mut buf: Vec<u8> = Vec::new();
        let dropped = {
            let mut out = Reflow::new(&mut buf, Separator::Nul, Separator::Line);
            out.write_all(b"src/a.txt\0src/has\nnewline.txt\0").unwrap();
            out.finish().unwrap();
            out.dropped()
        };
        assert_eq!(dropped, 1, "the record that cannot be carried is counted");
        // The user has to be told what is missing, and why.
        let warning = uncarryable(dropped, Separator::Line);
        assert!(warning.contains("1 record"), "{warning}");
        assert!(warning.contains("a newline"), "{warning}");
        assert!(warning.contains("one record per line"), "{warning}");
    }

    #[cfg(feature = "std")]
    #[test]
    fn a_record_the_line_picker_cannot_carry_is_not_offered_at_all() {
        let mut buf: Vec<u8> = Vec::new();
        let dropped = {
            let mut out = Reflow::new(&mut buf, Separator::Line, Separator::Line);
            out.write_all(b"src/a.txt\nsrc/has\rreturn.txt\nsrc/c.txt\n")
                .unwrap();
            out.finish().unwrap();
            out.dropped()
        };
        assert_eq!(dropped, 1, "the record the picker cannot carry is counted");
        assert_eq!(
            buf, b"src/a.txt\nsrc/c.txt\n",
            "and it is not offered, not even in halves"
        );
    }

    #[cfg(feature = "std")]
    #[test]
    fn the_selection_is_printed_in_the_separator_the_caller_asked_for() {
        let args: Vec<String> = Vec::new();
        let req = Request {
            args: &args,
            binary: None,
            separator: Separator::Nul,
            order: Order::Sort,
        };
        let records = vec![b"src/a.txt".to_vec()];
        let mut buf: Vec<u8> = Vec::new();
        print_selection(&records, &req, &mut buf).unwrap();
        assert_eq!(buf, b"src/a.txt\0", "the caller asked for NUL");
    }

    #[cfg(feature = "std")]
    #[test]
    fn a_selection_printed_as_lines_leaves_the_broken_records_out() {
        let args: Vec<String> = Vec::new();
        let mut req = Request::new(&args);
        req.separator = Separator::Line;
        let mut out = Vec::new();
        print_selection(
            &[b"a.txt".to_vec(), b"b\nc.txt".to_vec(), b"d.txt".to_vec()],
            &req,
            &mut out,
        )
        .expect("the selection is printed");
        let text = String::from_utf8(out).expect("the output is text");
        assert_eq!(
            text.lines().count(),
            2,
            "one line for each record that fits: {text:?}"
        );
        assert!(text.contains("a.txt"), "{text:?}");
        assert!(text.contains("d.txt"), "{text:?}");
    }

    #[cfg(feature = "std")]
    #[test]
    fn a_selection_printed_as_nul_leaves_the_broken_records_out() {
        let args: Vec<String> = Vec::new();
        let mut req = Request::new(&args);
        req.separator = Separator::Nul;
        let mut out = Vec::new();
        print_selection(
            &[b"a.txt".to_vec(), b"b\0c.txt".to_vec(), b"d.txt".to_vec()],
            &req,
            &mut out,
        )
        .expect("the selection is printed");
        let text = String::from_utf8(out).expect("the output is text");
        assert_eq!(
            text.split('\0').filter(|r| !r.is_empty()).count(),
            2,
            "one record for each record that fits: {text:?}"
        );
        assert!(text.contains("a.txt"), "{text:?}");
        assert!(text.contains("d.txt"), "{text:?}");
        assert!(!text.contains("b"), "{text:?}");
    }

    #[cfg(feature = "std")]
    #[test]
    fn the_warning_names_the_separator_the_caller_asked_for() {
        let nul = uncarryable(1, Separator::Nul);
        assert!(nul.contains("NUL byte"), "{nul}");
        assert!(nul.contains("one record per NUL byte"), "{nul}");
        assert!(!nul.contains("line break"), "{nul}");

        let line = uncarryable(2, Separator::Line);
        assert!(line.contains("a newline"), "{line}");
        assert!(line.contains("one record per line"), "{line}");
        assert!(!line.contains("NUL byte"), "{line}");
    }

    #[cfg(feature = "std")]
    #[cfg(any(windows, unix))]
    struct Fake {
        binary: String,
        stdin_dump: std::path::PathBuf,
        args_dump: std::path::PathBuf,
    }

    #[cfg(feature = "std")]
    #[cfg(any(windows, unix))]
    impl Fake {
        /// Writes the script into `dir`, and says how to run it.
        fn new(dir: &std::path::Path) -> Fake {
            std::fs::create_dir_all(dir).expect("the test directory");
            let stdin_dump = dir.join("stdin.txt");
            let args_dump = dir.join("args.txt");
            let script = dir.join(if cfg!(windows) {
                "picker.cmd"
            } else {
                "picker.sh"
            });
            let body = if cfg!(windows) {
                // `%1` is the status, `%2` the file that gets the stdin, `%3` the file that gets the arguments.
                r#"@echo off
>"%~3" echo %*
more > "%~2"
echo PICKED
exit /b %1
"#
                .replace('\n', "\r\n")
            } else {
                r#"#!/bin/sh
echo "$*" > "$3"
cat > "$2"
echo PICKED
exit "$1"
"#
                .to_string()
            };
            std::fs::write(&script, body).expect("the script");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = std::fs::metadata(&script)
                    .expect("the script")
                    .permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(&script, perms).expect("the script runs");
            }
            Fake {
                binary: script.to_string_lossy().into_owned(),
                stdin_dump,
                args_dump,
            }
        }

        /// The arguments the script takes: the status it exits with, the file that gets its stdin, the file that gets its arguments, and
        fn args(&self, status: i32, extra: &[String]) -> Vec<String> {
            let mut args = vec![
                status.to_string(),
                self.stdin_dump.to_string_lossy().into_owned(),
                self.args_dump.to_string_lossy().into_owned(),
            ];
            args.extend_from_slice(extra);
            args
        }

        /// The lines the script read.
        fn lines(&self) -> Vec<String> {
            let dump = std::fs::read_to_string(&self.stdin_dump).expect("the dump");
            dump.lines()
                .map(|line| line.trim_end_matches('\r').to_string())
                .filter(|line| !line.is_empty())
                .collect()
        }
    }

    #[cfg(feature = "std")]
    #[cfg(any(windows, unix))]
    #[test]
    fn the_picker_is_spawned_with_the_records_and_the_arguments() {
        let dir = std::env::temp_dir().join(format!("rgy-pick-spawn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let fake = Fake::new(&dir);
        let args = fake.args(0, &["--fzf-arg-value".to_string()]);
        let req = Request {
            args: &args,
            binary: Some(&fake.binary),
            separator: Separator::Nul,
            order: Order::Sort,
        };
        // The records the caller offers: one of them carries a newline, and a picker that reads lines cannot be handed one whole.
        let records = b"src/a.txt\0src/has\nnewline.txt\0src/c.txt\0";
        let search: Search = Box::new(
            move |out: &mut (dyn std::io::Write + Send + 'static)| -> Result<bool> {
                out.write_all(records)
                    .map_err(|e| alloc::format!("the records did not reach the picker: {e}"))?;
                Ok(true)
            },
        );
        let (code, chosen) = pick_records(search, &req).expect("the picker runs");
        assert_eq!(code, 0, "a picker that chose something exits 0");
        assert!(
            chosen.iter().any(|record| record.starts_with(b"PICKED")),
            "the selection must come back; got {chosen:?}"
        );
        // The arguments the caller asked for reached the child.
        let got = std::fs::read_to_string(&fake.args_dump).expect("the dump");
        assert!(
            got.contains("--fzf-arg-value"),
            "the arguments must reach the child; got {got:?}"
        );
        // The records reached the child whole: the record with a newline in it is not offered, and it is not offered in halves either.
        assert_eq!(
            fake.lines(),
            ["src/a.txt".to_string(), "src/c.txt".to_string()],
            "the child must not receive a split record"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "std")]
    #[cfg(unix)]
    #[test]
    fn the_picker_runs_when_the_platform_was_holding_it() {
        let dir = std::env::temp_dir().join(format!("rgy-pick-busy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the test directory");
        let script = dir.join("picker.sh");
        std::fs::write(&script, "#!/bin/sh\necho PICKED\nexit 0\n").expect("the script");
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(&script).expect("the script");
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).expect("the script runs");
        }
        // The file is held open for writing, the way a process that is still writing it holds it: the platform refuses to execute it
        let held = std::fs::OpenOptions::new()
            .write(true)
            .open(&script)
            .expect("the hold");
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(held);
        });
        let binary = script.to_string_lossy().into_owned();
        let req = Request {
            args: &[],
            binary: Some(&binary),
            separator: Separator::Nul,
            order: Order::Sort,
        };
        let search: Search = Box::new(
            |_out: &mut (dyn std::io::Write + Send + 'static)| -> Result<bool> { Ok(true) },
        );
        let (code, chosen) = pick_records(search, &req).expect("the picker runs");
        release.join().expect("the hold is released");
        assert_eq!(code, 0, "a picker that chose something exits 0");
        assert!(
            chosen.iter().any(|record| record.starts_with(b"PICKED")),
            "the selection must come back; got {chosen:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "std")]
    #[cfg(any(windows, unix))]
    #[test]
    fn the_exit_status_of_the_picker_is_mapped() {
        let dir = std::env::temp_dir().join(format!("rgy-pick-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let fake = Fake::new(&dir);
        // The crate's own table: a choice is 0, no choice is 1, and a picker that exits with anything else is broken — which the caller
        for (status, expected) in [(0, 0), (1, 1), (130, 1)] {
            let args = fake.args(status, &[]);
            let req = Request {
                args: &args,
                binary: Some(&fake.binary),
                separator: Separator::Nul,
                order: Order::Sort,
            };
            let search: Search = Box::new(
                |_out: &mut (dyn std::io::Write + Send + 'static)| -> Result<bool> { Ok(true) },
            );
            let (code, _) = pick_records(search, &req).expect("the picker runs");
            assert_eq!(code, expected, "the picker exited with {status}");
        }
        // A picker that exits with 2 is not a search with no matches.
        let args = fake.args(2, &[]);
        let req = Request {
            args: &args,
            binary: Some(&fake.binary),
            separator: Separator::Nul,
            order: Order::Sort,
        };
        let search: Search = Box::new(
            |_out: &mut (dyn std::io::Write + Send + 'static)| -> Result<bool> { Ok(true) },
        );
        let reason = pick_records(search, &req).expect_err("a broken picker is an error");
        assert!(reason.contains("exited with 2"), "{reason}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "std")]
    #[cfg(any(windows, unix))]
    #[test]
    fn a_picker_that_cannot_run_is_an_error_and_not_a_crash() {
        let dir = std::env::temp_dir().join(format!("rgy-pick-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the test directory");
        let missing = dir.join("no-such-picker");
        let missing = missing.to_string_lossy().into_owned();
        let req = Request {
            args: &[],
            binary: Some(&missing),
            separator: Separator::Nul,
            order: Order::Sort,
        };
        let search: Search = Box::new(
            |_out: &mut (dyn std::io::Write + Send + 'static)| -> Result<bool> { Ok(true) },
        );
        // The caller answers this error with 2: a picker that could not be run is not a search with no matches.
        let reason = pick_records(search, &req).expect_err("a picker that cannot run is an error");
        assert!(reason.contains("cannot run"), "{reason}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "std")]
    #[cfg(any(windows, unix))]
    #[test]
    fn a_search_that_panics_is_an_error_and_not_an_empty_answer() {
        let dir = std::env::temp_dir().join(format!("rgy-pick-panic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let fake = Fake::new(&dir);
        let args = fake.args(0, &[]);
        let req = Request {
            args: &args,
            binary: Some(&fake.binary),
            separator: Separator::Nul,
            order: Order::Sort,
        };
        let search: Search = Box::new(
            |_out: &mut (dyn std::io::Write + Send + 'static)| -> Result<bool> {
                panic!("the search fell over");
            },
        );
        let reason = pick_records(search, &req).expect_err("a panic is an error");
        assert!(reason.contains("panicked"), "{reason}");
        assert!(reason.contains("the search fell over"), "{reason}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Child entry point invoked by `the_selection_comes_back_in_the_separator_the_caller_asked_for`.
    #[cfg(feature = "std")]
    #[cfg(any(windows, unix))]
    #[ignore]
    #[test]
    fn prints_the_selection_for_the_parent() {
        if std::env::var_os("RGY_PICK_TEST_CHILD").is_none() {
            // The ordinary run: only the parent sets the variable.
            return;
        }
        let dir =
            std::env::var_os("RGY_PICK_TEST_DIR").expect("the parent says where the picker is");
        let dir = std::path::PathBuf::from(dir);
        let fake = Fake::new(&dir);
        let args = fake.args(0, &[]);
        let req = Request {
            args: &args,
            binary: Some(&fake.binary),
            separator: Separator::Nul,
            order: Order::Sort,
        };
        let records = b"src/a.txt\0";
        let search: Search = Box::new(
            move |out: &mut (dyn std::io::Write + Send + 'static)| -> Result<bool> {
                out.write_all(records)
                    .map_err(|e| alloc::format!("the records did not reach the picker: {e}"))?;
                Ok(true)
            },
        );
        assert_eq!(pick(search, &req).expect("the picker runs"), 0);
    }

    #[cfg(feature = "std")]
    #[cfg(any(windows, unix))]
    #[test]
    fn the_selection_comes_back_in_the_separator_the_caller_asked_for() {
        let dir = std::env::temp_dir().join(format!("rgy-pick-selection-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let exe = std::env::current_exe().expect("the test binary");
        let child = std::process::Command::new(exe)
            .args([
                "--ignored",
                "--exact",
                "tests::prints_the_selection_for_the_parent",
            ])
            .env("RGY_PICK_TEST_CHILD", "1")
            .env("RGY_PICK_TEST_DIR", &dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("the test binary runs");
        let out = child.wait_with_output().expect("the child finishes");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "the child must succeed; stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        // The picker reads lines; the caller asked for NUL.
        assert!(
            stdout.contains("PICKED"),
            "the selection must be printed; got {stdout:?}"
        );
        assert!(
            stdout.contains('\0'),
            "the selection must be printed in the separator the caller asked for; got {stdout:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file without an execute bit is not a picker on unix.
    #[cfg(feature = "std")]
    #[cfg(unix)]
    #[test]
    fn a_file_without_an_execute_bit_is_not_a_picker() {
        let dir = std::env::temp_dir().join(format!("rgy-pick-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the test folder");
        let plain = dir.join("fzf");
        std::fs::write(&plain, b"not executable").expect("the file");
        assert!(!executable(&plain));
        assert!(
            candidate_in(&dir, "fzf").is_none(),
            "a non-executable fzf must not shadow a working sk later on PATH"
        );
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&plain).expect("the file").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&plain, perms).expect("the file runs");
        }
        assert!(executable(&plain));
        assert_eq!(candidate_in(&dir, "fzf"), Some(plain));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Linux only: macOS/FreeBSD reject raw 0xff bytes in paths with EILSEQ.
    #[cfg(feature = "std")]
    #[cfg(target_os = "linux")]
    #[test]
    fn a_path_that_is_not_utf8_keeps_its_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let dir = std::env::temp_dir().join(format!("rgy-pick-nonutf8-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the test folder");
        let odd = dir.join(std::ffi::OsStr::from_bytes(b"bin\xff"));
        std::fs::create_dir_all(&odd).expect("the odd folder");
        let picker = odd.join("fzf");
        std::fs::write(&picker, b"#!/bin/sh\n").expect("the picker file");
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&picker).expect("the file").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&picker, perms).expect("the file runs");
        }
        assert!(
            picker.to_str().is_none(),
            "the test path really is not UTF-8"
        );
        let found = candidate_in(&odd, "fzf").expect("the picker is found");
        assert_eq!(found, picker, "the path's bytes must survive the lookup");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows asks for `fzf.exe` before an extension-less `fzf` file.
    #[cfg(feature = "std")]
    #[cfg(windows)]
    #[test]
    fn the_windows_executable_extension_wins_over_a_bare_file() {
        let dir = std::env::temp_dir().join(format!("rgy-pick-ext-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the test folder");
        std::fs::write(dir.join("fzf"), b"not runnable").expect("the bare file");
        std::fs::write(dir.join("fzf.exe"), b"MZ").expect("the executable");
        let found = candidate_in(&dir, "fzf").expect("a picker is found");
        assert_eq!(found.extension().and_then(|e| e.to_str()), Some("exe"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A real read error is an error, not "no matches"; EOF is not one.
    #[cfg(feature = "std")]
    #[test]
    fn a_broken_selection_read_is_an_error_not_no_matches() {
        struct Broken;
        impl std::io::Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("the pipe broke"))
            }
        }
        let mut out = Vec::new();
        let err = read_selection(&mut Broken, &mut out).expect_err("a broken read is an error");
        assert!(err.contains("could not be read"), "{err}");
        assert!(err.contains("the pipe broke"), "{err}");

        let mut empty = std::io::Cursor::new(Vec::<u8>::new());
        let mut out = Vec::new();
        read_selection(&mut empty, &mut out).expect("EOF is not an error");
        assert!(out.is_empty());
    }
}
