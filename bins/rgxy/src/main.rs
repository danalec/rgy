// SPDX-License-Identifier: Apache-2.0

//! rgxy — the launcher that sits on top of the rgy search daemon.
//!
//! It is a **client**. The index lives in the daemon, the daemon keeps it
//! warm, and a keystroke is a question sent down a pipe. That is the
//! whole reason the window is there in a few milliseconds: it is not
//! building an index, it is asking one that is already built.
//!
//! # What it is
//!
//! | | |
//! |---|---|
//! | window | a floating overlay, over whatever is on screen |
//! | hotkey | Control twice — a low-level hook, because Control alone is not a hotkey the platform will register |
//! | keys | everything: arrows, Enter, Control+Enter, Escape, and the actions |
//! | filters | `file:` `folder:` `doc:` `pic:` `video:` `audio:` |
//! | commands | `>open` `>folder` `>copy` `>preview` `>menu` |
//! | content | `grep:` — the second layer, over the files the first layer chose |
//!
//! # Where it runs
//!
//! The window needs a desktop. A machine without one gets the terminal
//! interface instead, over the same source: the same query box, the same
//! list, the same answers — in a terminal.

mod custom_themes;
mod daemon;
mod doctor;
mod editor;
mod os_theme;
mod wayland;
// Asking the platform for the rights a stop was refused: the decision is
// Windows-only and it is the pure function `should_elevate`, and the note
// after an elevated run is measured rather than read from a child that has
// no pipe of the launcher's.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod escalate;
// The language the launcher speaks: read once, at start-up, and handed
// down to everything that has a word to say.
mod lang;
// The panel's two advanced rows about the name index: what it is (its root,
// its entries, its size and the age of its build) and how to delete it. The
// blob and its sidecars live in the cache directory, and nothing here leaves
// it. The renderer itself is the model's, so the two faces agree.
mod index_info;
// The names, searched in this process when there is no daemon at all.
mod local;
// The memory of what the user used. The window records a use; the
// terminal's query store is kept beside it, and reads and writes it
// through the same lock. On a host with neither window the module is
// compiled — and tested — with the query store's two functions calling
// into it and the rest of it waiting for a window that is not there.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod mru;
// The queries the user used, kept in the file beside the usage history
// and recalled into the field with Ctrl+Up. The window records them and
// the terminal walks them: the list and the walk are the model's, and
// the file is this binary's — and the terminal is the launcher on the
// hosts that have no window at all, so the store is read and written
// everywhere.
//
// It is compiled everywhere for that reason, and only allowed to be dead
// where nothing asks for it: `doctor` and `tui_actions` name `crate::queries`
// on every target, and a module that is configured out from under them is a
// binary that does not build — which is what macOS found.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod queries;
// The places the window was dragged to. Only the Windows window drags.
#[cfg(windows)]
mod placement_store;
// The name the window driver knows the platform by.
mod platform;
// The launcher's own login entry, for an account that has none: the
// package writes it for the account that installed, and every other
// account of the machine gets the shortcut and nothing else. Written only
// when the machine has the service the entry would reach, so a files-only
// install keeps its promise of no login entry.
// The launcher's own login entry, in an account that has none. Windows
// only, and the dependency says so: `rgy-autostart` is a `cfg(windows)`
// crate of this binary, and the feature has nothing to do elsewhere — a
// machine with no service always decides "nothing".
#[cfg(windows)]
mod register_launcher;
mod retrieval;
mod rgx;
// The files the user starred. The window toggles a star and writes the
// file; the set itself — what a star does to the order — is the model's.
// On a host with neither window the module is compiled — and tested — and
// nothing asks it for a file, exactly as the usage history's is.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod stars;
// The bundle: the settings and the stars in one file, so a machine can be
// moved or a setup shared. The panel's two advanced rows write it and read
// it back, and a read replaces both parts.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod export;
mod tools;
// The machine behind the terminal interface's actions: the same open,
// open-folder, clipboard and settings the window uses, reached through
// the platform backend where there is one.
mod tui_actions;
// The help text, in the language the launcher is speaking.
mod usage;

#[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
mod gui;
// `>daemon`: the daemon registered at login and started now, with no
// administrator, by the tool the release ships beside this program.
#[cfg(any(
    windows,
    target_os = "linux",
    target_os = "freebsd",
    target_os = "macos"
))]
mod start_daemon;
// The settings file: the one place the launcher's preferences live,
// written by the panel and edited by hand.
//
// The file is read on every platform — the terminal interface and the
// picker take their colours and their arguments from it — and only the
// panel writes it, and the panel is a window. So on the platforms without
// one the writer and the helpers it needs are compiled and never called,
// and the lint that says so is silenced the way the tree says it: with the
// reason next to it.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod settings_json;
mod settings_store;

use std::io::{IsTerminal, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use rgy_launcher::text::{Lang, Text};
use rgy_launcher::{Answer, Source};
use rgy_proto::endpoint::Endpoint;

use daemon::DaemonSource;

/// What the command line said.
#[derive(Debug, Clone)]
pub struct Options {
    /// Run the terminal interface instead of the window.
    pub tui: bool,
    /// One search, printed, and out.
    pub query: Option<String>,
    /// How many results to ask for.
    pub limit: usize,
    /// Where the daemon listens.
    pub endpoint: Option<String>,
    /// Whether the global hotkey is installed.
    pub hook: bool,
    /// Whether the window opens by itself.
    pub show: bool,
    /// Toggle an already running launcher open/closed (or start opened).
    pub toggle: bool,
    /// Hand the results to a picker and print what the user chose.
    pub pick: bool,
    /// The picker to run.
    pub fzf_binary: Option<String>,
    /// One argument for the picker, repeatable.
    pub fzf_arg: Vec<String>,
    /// Answer from the retrieval index instead of the daemon.
    ///
    /// The retrieval path is the NEW stack -- chunks, BM25 over a lexical
    /// segment, and the generation manifest -- and it is a different
    /// question from the one the daemon answers. The flag picks which.
    pub retrieval: bool,
    /// Whether this start is the startup probe: open the window, say what
    /// it cost, and leave.
    ///
    /// The probe is the answer to "does the window still come up?" that a
    /// script cannot give on every platform: on Windows it would have to
    /// find a window of the launcher's own class, and on a bare X server
    /// it would need a tool that is not installed. Here it is the
    /// launcher's own moment — the `show()` that puts the window on the
    /// screen — measured with one clock and reported in one line, and the
    /// two faces cannot disagree because there is one implementation.
    ///
    /// It implies `--show`: a probe that measured a window that never went
    /// up would be measuring nothing. A probe that finds **another**
    /// launcher holding the session fails, because that is the defect it
    /// exists to catch: a start that leaves in silence while the user
    /// waits for a window.
    pub smoke: bool,
    /// Whether a one-shot prints JSON instead of the bare paths.
    ///
    /// The command line is a tool, and a tool that answers one path a line
    /// is easy to read and hard to script: a path with a newline in it is
    /// left out, a span has nowhere to go, and the line a content match
    /// came from is lost. This is one object a line, with the fields the
    /// answer already carries.
    pub json: bool,
    /// The `searchctl` binary the retrieval arm spawns.
    pub searchctl: Option<String>,
    /// Transient theme override for this session (`--theme <name>`).
    pub theme: Option<String>,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            tui: false,
            query: None,
            limit: 50,
            endpoint: None,
            hook: true,
            show: false,
            toggle: false,
            pick: false,
            fzf_binary: None,
            fzf_arg: Vec::new(),
            retrieval: false,
            smoke: false,
            json: false,
            searchctl: None,
            theme: None,
        }
    }
}

/// The usage text.
///
/// The text is in the language the launcher is speaking: the help is the
/// program's own description of itself, and the user reads it in the
/// language the user reads.
fn usage(lang: Lang) -> String {
    usage::text(lang)
}

fn main() -> ExitCode {
    // The language is read once, here: the launcher speaks one language
    // for the whole of its life, and a launcher that changed its language
    // in the middle of a sentence would say two things at once.
    let lang = lang::from_env();

    let argv: Vec<String> = std::env::args().skip(1).collect();

    // A resident launch gives the console it was started with back,
    // before anything has been said on the streams: the library reads
    // each standard handle once, and a write to a handle whose console
    // has been given back is a panic. The launcher's face is the
    // notification area, and the console under it would be a window the
    // user has to close by hand. The guard is the call's own: a console
    // somebody else's — a terminal's — stays where it is.
    #[cfg(windows)]
    if resident_launch(&argv, lang) {
        // The answer is nobody's to read: the console is either gone or
        // shared with a terminal, and the streams are about to point at
        // the null device. The reason was read where the call was, and
        // there is nobody here to hear what it said.
        let _ = rgy_launcher_windows::put_the_console_away();
    }

    // The console decides how the bytes are decoded, and a path with an
    // accent has to reach the screen as itself.
    rgy_engine::console::init();

    match run(&argv, lang) {
        Ok(code) => code,
        Err(reason) => {
            eprintln!("rgxy: {reason}");
            // 2 is error, the rg-compatible code: 1 is "no matches", and
            // a usage error is not an answer to a question.
            ExitCode::from(2)
        }
    }
}

/// What the command line asked for.
#[derive(Debug)]
enum Request {
    /// The text of the help.
    Help,
    /// The version.
    Version,
    /// Where the launcher's stores live, and whether they read.
    Doctor,
    /// The launcher, with the options the command line gave.
    Run(Options),
}

/// Read the command line.
///
/// An **empty** command line is the launcher: the resident window with
/// the hotkey, hidden until the hotkey says otherwise. The usage text
/// is what `--help` asks for — the manual, the README and the login
/// entry all say that a bare `rgxy` is the launcher, and a program that
/// answers a question nobody asked is a program that says what it is
/// not.
fn request(argv: &[String], lang: Lang) -> Result<Request, String> {
    match argv.first().map(String::as_str) {
        Some("-h") | Some("--help") | Some("help") => Ok(Request::Help),
        Some("-V") | Some("--version") => Ok(Request::Version),
        // The doctor answers a question and leaves: it is not the launcher,
        // and it must not take the session's single-instance claim.
        Some("--doctor") => Ok(Request::Doctor),
        _ => Ok(Request::Run(parse(argv, lang)?)),
    }
}

/// Which face the command line asked for.
///
/// The launcher has two faces, and they differ in more than what they
/// draw: the window is **one per session** — it holds a global keyboard
/// hook, an icon in the notification area and a topmost window — while
/// the terminal is the console's own and is as many as the user starts.
/// The single-instance claim belongs to the window (see
/// [`claims_the_instance`]), so the face is decided once, here, and read
/// by everything that needs to know.
///
/// `None` is the one-shot and the picker: they print and leave, and a
/// process that prints a list is not the session's launcher either.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Face {
    /// The floating window, and the notification area behind it.
    Window,
    /// The terminal interface, `--tui`.
    Terminal,
    /// A query or a picker: a process that answers on the console.
    Console,
}

/// The face a set of options asks for.
///
/// A question — `--query` — is the command line's, and so is the picker:
/// they answer and leave, and neither holds anything the window holds.
/// `--tui` is the terminal, even if it were given a query (the terminal
/// ignores it). Everything left is the window.
fn face_of(options: &Options) -> Face {
    if options.query.is_some() || options.pick {
        Face::Console
    } else if options.tui {
        Face::Terminal
    } else {
        Face::Window
    }
}

/// Whether this face takes the single-instance claim.
///
/// The claim answers one question — is there already a launcher of this
/// session? — and the launcher it protects is the **window**: one hook,
/// one icon, one topmost window, one clock. The terminal is not that
/// launcher. It takes the console it was started in and draws there, so
/// two `rgxy --tui` sessions are two terminals the user opened and two
/// sessions they can use at once, and a terminal session must start over
/// a resident window rather than be told it already exists. A
/// `--tui` refused because a window is running would be a terminal the
/// user asked for and did not get — measured on 2026-12-06: the claim
/// was taken before the face was chosen, so it was.
fn claims_the_instance(face: Face) -> bool {
    matches!(face, Face::Window)
}

/// What a start does with the platform's claim.
///
/// The claim is a platform call — a Win32 mutex, an X11 socket — and the
/// three answers are the three things a start does: take the window, ask
/// the one that is there and leave, or run with the reason on the line.
/// The decision lives here rather than in [`run_window`] because the
/// suite has to say what happens for each answer without taking a name
/// this machine's launcher may hold: the handle arrives as a free
/// parameter, so a test hands it a stand-in and the product hands it the
/// `Sole` that is the claim.
#[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
fn claim_outcome<H>(taken: Result<Option<H>, Option<String>>) -> Claim<H> {
    match taken {
        Ok(Some(handle)) => Claim::Ours(handle),
        Ok(None) => Claim::Taken,
        Err(reason) => Claim::Unknown(reason.unwrap_or_default()),
    }
}

/// The platform's answer in the shape [`claim_outcome`] decides.
///
/// The two backends export the same `Taken<…>`, and this is the one place
/// its three variants become the three arms above. Windows and the X11
/// hosts differ in what the claim *is* — a mutex handle, a bound socket —
/// and not in what a start does about it.
#[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
fn claim_answer(
    taken: crate::platform::backend::Taken,
) -> Result<Option<crate::platform::backend::Sole>, Option<String>> {
    match taken {
        crate::platform::backend::Taken::First(sole) => Ok(Some(sole)),
        crate::platform::backend::Taken::Other => Ok(None),
        crate::platform::backend::Taken::Unknown(reason) => Err(Some(reason)),
    }
}

/// What the window's claim answered, in the terms the start acts on.
///
/// Three outcomes, and the start does a different thing for each: take
/// the window, ask the one that is there to come to the front and leave
/// (saying so), or run anyway with the platform's reason on the line
/// under the field. The first carries the handle, because the handle
/// **is** the claim and it has to outlive the decision: a value dropped
/// here would give the name back before the window was built, and the
/// next start would find nothing.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
#[derive(Debug)]
enum Claim<T> {
    /// This process is the session's launcher, and holds the claim.
    Ours(T),
    /// Another launcher holds it: this process is the second one.
    Taken,
    /// The platform would not say, with the reason to say. The window
    /// runs anyway: refusing to start because the question could not be
    /// asked would make a broken mutex the only thing that can stop it.
    Unknown(String),
}

/// What a start says when it finds the claim taken, and where it went.
///
/// The second start used to leave in silence — measured on 2026-12-06, a
/// second `rgxy --show` exited 0 at once with no window and no line, and
/// the start looked like a launcher that had frozen. It says one
/// sentence instead, and it still leaves with 0: a login entry that fails
/// on every login is a login entry the user learns to ignore, and this is
/// not a failure — a launcher that was already there is the answer.
///
/// `asked` is what the backend answered: true when the launcher that is
/// there was found and asked to come to the front, false when it was not
/// found (it holds the claim but its window is not up yet, or it is
/// wedged). The two are different facts, so they are two sentences.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
fn second_window_sentence(lang: Lang, asked: bool) -> &'static str {
    let text = Text::for_lang(lang);
    if asked {
        text.window_already_running
    } else {
        text.window_already_running_unreachable
    }
}

/// Whether the command line asks for the resident launcher.
///
/// The resident launch is the one whose face is the window and the
/// notification area — not the text modes, which answer on the console
/// they were given and keep it. A command line that does not read at
/// all is not a resident launch either: a refusal has to be said on the
/// console it refused on.
///
/// The question is portable and the answer is Windows-only: the call
/// that puts the console away is a Windows thing, and the function is
/// called from there. The test is portable and runs everywhere, so the
/// lint is silenced with the reason next to it.
#[cfg_attr(not(windows), allow(dead_code))]
fn resident_launch(argv: &[String], lang: Lang) -> bool {
    match request(argv, lang) {
        Ok(Request::Run(options)) => options.query.is_none() && !options.tui && !options.pick,
        _ => false,
    }
}

/// Run the command. `Err` is a sentence for stderr and exit code 2 (error);
/// "no matches" is `Ok(1)`, the rg-compatible answer, not an error.
fn run(argv: &[String], lang: Lang) -> Result<ExitCode, String> {
    let options = match request(argv, lang)? {
        Request::Help => {
            println!("{}", usage(lang));
            return Ok(ExitCode::SUCCESS);
        }
        Request::Version => {
            println!("rgxy {}", env!("CARGO_PKG_VERSION"));
            return Ok(ExitCode::SUCCESS);
        }
        Request::Doctor => {
            return Ok(doctor::run());
        }
        Request::Run(options) => options,
    };
    if options.pick && options.query.is_none() {
        // A picker filters the results of a search: without a question
        // there is no list to filter.
        return Err(Text::for_lang(lang).pick_needs_a_query.to_string());
    }
    if options.retrieval {
        // The retrieval arm's own refusals, in the launcher's words.
        if options.query.is_none() {
            return Err(retrieval::needs_a_query(lang));
        }
        if options.pick {
            // A picker filters a list the arm prints; the retrieval arm
            // prints the chunk with its path, and the picker would throw
            // that away.
            return Err(retrieval::no_pick(lang));
        }
    }
    let endpoint = match &options.endpoint {
        Some(text) => endpoint_of(text, lang)?,
        None => Endpoint::registered()
            .ok_or_else(|| Text::for_lang(lang).daemon_address_unknown.to_string())?,
    };
    let rgx = tools::rgx();
    let fallback = fallback_for(&options, local::default_root());

    if let Some(query) = &options.query {
        // The retrieval arm answers from the NEW index and does not need
        // the daemon at all: it spawns `searchctl`, which reads the
        // published generation.
        if options.retrieval {
            return retrieval_one_shot(query, options.limit, &options, lang);
        }
        // The command line waits as long as the client always did.
        let source = command_source(endpoint, rgx, lang).with_fallback(fallback);
        if options.pick {
            return pick(source, query, options.limit, &options, lang);
        }
        return one_shot(source, query, &options, lang);
    }
    if options.tui {
        // The terminal is never the single-instance claim's ([`face_of`]
        // and [`claims_the_instance`]): it takes the console it was given,
        // and the claim is taken inside [`run_window`], which this branch
        // does not reach. So a `--tui` starts beside a resident window,
        // and two `--tui` sessions both run.
        return run_tui(
            DaemonSource::new(endpoint, rgx, lang).with_fallback(fallback),
            None,
            options.theme.as_deref(),
            lang,
        );
    }
    debug_assert!(claims_the_instance(face_of(&options)));
    run_window(endpoint, rgx, fallback, &options, lang)
}

/// What the name layer does when the daemon is not there.
///
/// An explicit `--endpoint` is strict: the user named a daemon, and an
/// answer from the home folder under that name would be the wrong tree
/// said silently. Otherwise the names fall back to `root`, when there is one.
fn fallback_for(options: &Options, root: Option<std::path::PathBuf>) -> local::Fallback {
    match (&options.endpoint, root) {
        (None, Some(root)) => local::Fallback::Local(root),
        _ => local::Fallback::Strict,
    }
}

/// The source for the command line.
///
/// The window is the launcher's and the command line is the client's:
/// a search box that stops answering the keyboard is broken, while a
/// command line waiting for a cold daemon may wait as long as the
/// client always did.
///
/// The count is not asked, and the source says so. The count is the
/// header's fact — the window's line under the field, the terminal's
/// footer — and neither the one-shot nor the picker prints a header:
/// they print paths, and a picker prints one path. Asking for the count
/// is not free either: the count has a window of a quarter of a second,
/// and a count that answers after it leaves the connection spent, so the
/// question the user asked is refused with "the daemon did not answer in
/// time, and the connection cannot be used again". A one-shot has no
/// second question to recover with, and the picker has one question only
/// — so a count that answers late costs the picker its only question,
/// and the user is told there are no results.
fn command_source(endpoint: Endpoint, rgx: Option<String>, lang: Lang) -> DaemonSource {
    DaemonSource::with_window(endpoint, rgx, rgy_proto::client::read_timeout(), lang)
        .without_the_count()
}

/// The limit the launcher honours, on every route.
///
/// The limit is the caller's, but it is the same limit on both routes: the
/// daemon's reader clamps the request to the protocol's cap, and a local
/// route that honoured a bigger one would answer a question the daemon
/// answers differently — the same flag, the same tool, two answers. The
/// cap is the protocol's, so the two routes cannot drift apart again.
fn clamp_limit(limit: usize) -> usize {
    limit.min(rgy_proto::MAX_LIMIT)
}

/// Read the options.
fn parse(argv: &[String], lang: Lang) -> Result<Options, String> {
    let text = Text::for_lang(lang);
    let mut options = Options::default();
    let mut index = 0;
    while index < argv.len() {
        match argv[index].as_str() {
            "--tui" => options.tui = true,
            "--no-hook" => options.hook = false,
            "--show" => options.show = true,
            "--toggle" => {
                options.toggle = true;
                options.show = true;
            }
            "--pick" => options.pick = true,
            "--fzf-binary" => {
                index += 1;
                options.fzf_binary =
                    Some(argv.get(index).ok_or(text.fzf_binary_needs_a_path)?.clone());
            }
            "--fzf-arg" => {
                index += 1;
                options.fzf_arg.push(
                    argv.get(index)
                        .ok_or(text.fzf_arg_needs_an_argument)?
                        .clone(),
                );
            }
            "--theme" => {
                index += 1;
                let name = argv.get(index).ok_or(text.theme_needs_a_name)?;
                let custom = custom_themes::load_all();
                let known = rgy_launcher::Theme::is_auto(name)
                    || rgy_launcher::Theme::named(name).is_some()
                    || custom.iter().any(|(n, _)| n == name);
                if !known {
                    let reason = text.theme_unknown.replace("{name}", name);
                    return Err(format!(
                        "{reason} (auto, {})",
                        rgy_launcher::Theme::names().join(", ")
                    ));
                }
                options.theme = Some(name.clone());
            }
            "--query" => {
                index += 1;
                options.query = Some(argv.get(index).ok_or(text.query_needs_text)?.clone());
            }
            "--limit" => {
                index += 1;
                let value = argv.get(index).ok_or(text.limit_needs_a_number)?;
                options.limit = clamp_limit(
                    value
                        .parse::<usize>()
                        .map_err(|_| text.limit_is_not_a_number.replace("{value}", value))?,
                );
            }
            "--retrieval" => options.retrieval = true,
            "--smoke" => options.smoke = true,
            "--json" => options.json = true,
            "--searchctl" => {
                index += 1;
                options.searchctl = Some(
                    argv.get(index)
                        .ok_or(text.endpoint_needs_an_address)?
                        .clone(),
                );
            }
            "--endpoint" => {
                index += 1;
                options.endpoint = Some(
                    argv.get(index)
                        .ok_or(text.endpoint_needs_an_address)?
                        .clone(),
                );
            }
            other => {
                let reason = text.unknown_option.replace("{other}", other);
                return Err(format!("{reason}\n\n{}", usage(lang)));
            }
        }
        index += 1;
    }
    Ok(options)
}

/// The endpoint the command line named.
fn endpoint_of(text: &str, lang: Lang) -> Result<Endpoint, String> {
    if let Some(path) = text.strip_prefix("uds:") {
        return Ok(Endpoint::Socket(std::path::PathBuf::from(path)));
    }
    if let Some(name) = text.strip_prefix("pipe:") {
        return Ok(Endpoint::Pipe(name.to_string()));
    }
    if text == "stdio" {
        return Ok(Endpoint::Stdio);
    }
    Err(Text::for_lang(lang)
        .unknown_endpoint
        .replace("{text}", text))
}

/// One search, printed, and out.
///
/// The exit status is the search-shaped one: 0 for a match, 1 for none.
/// The *reason* a search has no answer goes to stderr, because "no
/// results" and "the daemon is not there" are different answers, and an
/// exit status that cannot tell them apart makes the second one look like
/// the first.
fn one_shot(
    mut source: DaemonSource,
    query: &str,
    options: &Options,
    lang: Lang,
) -> Result<ExitCode, String> {
    let answer = wait_for_daemon(&mut source, query, options.limit);
    let mut out = std::io::stdout();
    let written = if options.json {
        write_json(&answer, &mut out)
    } else {
        write_paths(&answer.paths, &mut out)
    };
    for warning in source.status().borrow().warnings.clone() {
        eprintln!("rgxy: {warning}");
    }
    if let Err(err) = written {
        // The paths did not reach the caller: the status says the
        // output did not arrive, and it does not say success for
        // output that never arrived.
        return Ok(ExitCode::from(write_failure(&err, lang)));
    }
    Ok(if answer.is_empty() {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

/// The retrieval arm, one search, printed, and out.
///
/// The answer comes from `searchctl --lexical`, which reads the published
/// generation of the retrieval index. The paths are printed one per line —
/// the same line format the name arm uses — and the CHUNK is printed after
/// the path, so a reader can see which part of the file answered.
fn retrieval_one_shot(
    query: &str,
    limit: usize,
    options: &Options,
    lang: Lang,
) -> Result<ExitCode, String> {
    let binary = options
        .searchctl
        .clone()
        .unwrap_or_else(|| "searchctl".to_string());
    // A binary that is not there is not a search that found nothing: it is
    // an arm with nothing to run, and the two must not look alike.
    if !std::path::Path::new(&binary).exists() && which(&binary).is_none() {
        return Err(retrieval::no_binary(lang));
    }
    let source = retrieval::RetrievalSource::new(binary, lang);
    let (mode, pattern) = match rgy_launcher::layer::content_mode(query) {
        Some((rgy_launcher::layer::ContentMode::Semantic, _)) => (
            retrieval::RetrievalMode::Semantic,
            rgy_launcher::layer::engine_pattern(query),
        ),
        Some((rgy_launcher::layer::ContentMode::Hybrid, _)) => (
            retrieval::RetrievalMode::Hybrid,
            rgy_launcher::layer::engine_pattern(query),
        ),
        Some((rgy_launcher::layer::ContentMode::Lexical, _)) => (
            retrieval::RetrievalMode::Lexical,
            rgy_launcher::layer::engine_pattern(query),
        ),
        _ => (retrieval::RetrievalMode::Lexical, query),
    };
    let answer = source.search_with_lang_order(pattern, limit, mode, None)?;
    let mut out = std::io::stdout();
    for (index, path) in answer.paths.iter().enumerate() {
        // The context is the chunk's place in the file: it is what says
        // WHICH part of the file answered, and a path alone would not.
        let context = answer.contexts.get(index).map(String::as_str).unwrap_or("");
        let line = if context.is_empty() {
            path.to_string()
        } else {
            format!("{path}\t{context}")
        };
        if let Err(err) = writeln!(out, "{line}") {
            return Err(format!("rgxy: cannot write the results: {err}"));
        }
    }
    if let Err(err) = out.flush() {
        return Ok(ExitCode::from(write_failure(&err, lang)));
    }
    Ok(if answer.is_empty() {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

/// Whether a binary is on the PATH.
///
/// The retrieval arm spawns `searchctl`, which is usually beside the
/// launcher and sometimes only on the PATH. A name with no path is looked
/// up; a name with a path is taken as it is.
fn which(binary: &str) -> Option<std::path::PathBuf> {
    if binary.contains(std::path::MAIN_SEPARATOR) || binary.contains('/') {
        let path = std::path::PathBuf::from(binary);
        return path.exists().then_some(path);
    }
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var).find_map(|dir| {
        let candidate = dir.join(binary);
        candidate.exists().then_some(candidate)
    })
}

/// The paths, one per line.
///
/// The line is one path, and a path that carries a line break cannot be
/// one line: it is left out, and the launcher says on stderr how many
/// were left out. Half of a path is a path that does not exist, and a
/// reader that cannot tell the halves apart opens nothing.
///
/// The write that fails is the failure: a path that did not reach the
/// caller is a path the caller does not have, and a program that says
/// it printed them anyway is a program that lies. The loop stops at
/// the first failure — the reader is gone, and the rest of the paths
/// would go into the same gone.
fn write_paths(paths: &[String], out: &mut impl Write) -> std::io::Result<()> {
    // The line format: one path per line, and the paths that cannot be
    // one line are left out. The count is said before the first write,
    // so a reader that goes away in the middle does not take the
    // sentence with it.
    let dropped = paths
        .iter()
        .filter(|path| !rgy_pick::carries_line(path.as_bytes()))
        .count();
    if dropped > 0 {
        // A path that is missing from the list is a path the user has to
        // be told about.
        eprintln!("rgxy: {}", rgy_pick::uncarryable_paths(dropped));
    }
    for path in paths {
        if !rgy_pick::carries_line(path.as_bytes()) {
            // The path cannot be one line, and half of it is a path that
            // does not exist.
            continue;
        }
        writeln!(out, "{path}")?;
    }
    out.flush()
}

/// The exit status of an output that never arrived.
///
/// The launcher has three answers: 0 is a search with matches, 1 is a
/// search without them, and this is the third — the search had its
/// answer and the answer did not reach the caller.
const OUTPUT_NOT_DELIVERED: u8 = 2;

/// The exit status of a write that did not go through.
///
/// A **broken pipe** is the reader going away on purpose
/// (`rgxy --query invoice | head -3`), and it is not a sentence on
/// stderr: there is nobody there to read it. It is not success
/// either: a status of 0 would say the paths were printed, and they
/// were not — so the status is the third one, the one that says the
/// output did not arrive.
///
/// Any other failure is the machine's own, and the user hears about
/// it: a write that fails for a reason nobody knows about is a
/// failure nobody can do anything about.
fn write_failure(err: &std::io::Error, lang: Lang) -> u8 {
    if err.kind() != std::io::ErrorKind::BrokenPipe {
        eprintln!(
            "rgxy: {}",
            Text::for_lang(lang)
                .the_write_failed
                .replace("{err}", &err.to_string())
        );
    }
    OUTPUT_NOT_DELIVERED
}

/// The results, through a picker.
///
/// The picker is the user's own — `fzf`, `sk`, `peco` or `fz` — and so
/// are its arguments: each `--fzf-arg` is one argument of the picker,
/// and nothing the user wrote is re-split by a shell.
///
/// The records are the paths, separated by NUL: a path may carry a tab
/// or a newline on unix, and a separator a path can carry is a separator
/// that breaks. The order is rgy's — the picker narrows the list, it
/// does not re-score it, because the ranking is the product.
///
/// The separator follows the picker: `fzf` and `sk` read a NUL-separated
/// list, and a picker that does not know `--read0` — `peco`, `fz` — gets
/// the list one path per line. The picker crate does the translating, so
/// the records here are written once, in NUL.
///
/// The exit status is the picker's own, mapped the way `searchctl` maps
/// it: 0 for a choice, 1 for no choice (the user dismissed the picker,
/// or there was nothing to choose), and 2 for a picker that could not
/// run — which is not a search with no matches, and says so. The choice
/// that does not reach stdout is 2 as well: the output did not arrive,
/// and that is not a choice either.
fn pick(
    mut source: DaemonSource,
    query: &str,
    limit: usize,
    options: &Options,
    lang: Lang,
) -> Result<ExitCode, String> {
    let text = Text::for_lang(lang);
    if !std::io::stdout().is_terminal() {
        // A picker is interactive: without a terminal there is nothing
        // for the user to choose with, and pretending otherwise would
        // print a path nobody chose.
        return Err(text.a_picker_needs_a_terminal.to_string());
    }
    let answer = wait_for_daemon(&mut source, query, limit);
    for warning in source.status().borrow().warnings.clone() {
        eprintln!("rgxy: {warning}");
    }
    if answer.is_empty() {
        // There is nothing to pick, and the picker is not asked.
        eprintln!("rgxy: {}", text.no_result);
        return Ok(ExitCode::from(1));
    }

    // The picker's colours and its free arguments are the settings
    // file's, and the command line is the last word: a file that says
    // `--height 80%` and a caller that says `--height 40%` gets the
    // caller's, because the command line is the one the user typed. A
    // file that cannot be read is the defaults — the picker still runs,
    // in the colours the faces were drawn in before settings existed.
    let loaded = settings_store::current();
    for problem in &loaded.problems {
        eprintln!("rgxy: {problem}");
    }
    let settings = loaded.settings;
    let args = picker_args(&settings, options);
    let req = rgy_pick::Request {
        args: &args,
        binary: options.fzf_binary.as_deref(),
        separator: rgy_pick::Separator::Nul,
        order: rgy_pick::Order::Keep,
    };
    let buffer = records(&answer.paths);
    let search = Box::new(
        move |out: &mut (dyn Write + Send + 'static)| -> Result<bool, String> {
            out.write_all(&buffer).map_err(|e| {
                text.the_results_did_not_arrive
                    .replace("{e}", &e.to_string())
            })?;
            Ok(!buffer.is_empty())
        },
    );
    let (code, chosen) = match rgy_pick::pick_records(search, &req) {
        Ok(picked) => picked,
        Err(reason) => {
            eprintln!("rgxy: {reason}");
            return Ok(ExitCode::from(2));
        }
    };

    // The choice, one path per line: the same contract as `--query`, so
    // a script can read either.
    let mut out = std::io::stdout();
    if let Err(err) = print_selection(&chosen, &mut out) {
        // The choice did not reach the caller: the status says the
        // output did not arrive, and it does not say success for
        // output that never arrived.
        return Ok(ExitCode::from(write_failure(&err, lang)));
    }
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

/// The arguments the picker is invoked with, in the order they win.
///
/// The theme's colours first — and only when the picker is `fzf`,
/// because `--color` is its own vocabulary and a flag a picker does not
/// understand is a picker that refuses to run — then the settings
/// file's free arguments, then the command line's. The last word is the
/// one the user typed, and the picker reads a repeated flag the way
/// every program does: the last one.
/// Resolves a palette template (`"auto"`, custom JSON, or built-in) plus per-role overrides.
pub(crate) fn resolve_palette(
    palette: &rgy_launcher::theme::Palette,
    settings: &rgy_launcher::settings::Settings,
    custom: &[(String, rgy_launcher::Theme)],
    fallback: rgy_launcher::Theme,
) -> rgy_launcher::Theme {
    let custom_refs: Vec<(&str, rgy_launcher::Theme)> =
        custom.iter().map(|(n, t)| (n.as_str(), *t)).collect();
    if rgy_launcher::Theme::is_auto(&palette.template) {
        let picked = if os_theme::system_is_light() {
            settings.theme_light.as_str()
        } else {
            settings.theme_dark.as_str()
        };
        return rgy_launcher::theme::Palette {
            template: picked.to_string(),
            overrides: palette.overrides.clone(),
        }
        .theme_with_custom(fallback, &custom_refs);
    }
    palette.theme_with_custom(fallback, &custom_refs)
}

fn picker_args(settings: &rgy_launcher::settings::Settings, options: &Options) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    if rgy_pick::takes_colour_flags(options.fzf_binary.as_deref()) {
        let custom = custom_themes::load_all();
        let theme = if let Some(name) = options.theme.as_deref() {
            resolve_palette(
                &rgy_launcher::Palette::on(name),
                settings,
                &custom,
                rgy_launcher::Theme::WARM,
            )
        } else {
            resolve_palette(
                &settings.fzf.palette,
                settings,
                &custom,
                rgy_launcher::Theme::WARM,
            )
        };
        args.extend(rgy_launcher::settings::fzf_colour_args(&theme));
    }
    args.extend(settings.fzf.args.iter().cloned());
    args.extend(options.fzf_arg.iter().cloned());
    args
}

/// The records rgy writes: the paths, separated by NUL.
///
/// A path may carry a tab or a newline on unix, and a separator a path
/// can carry is a separator that breaks: the NUL byte cannot appear in
/// a path anywhere. A picker that cannot read a NUL-separated list gets
/// them one path per line, and the picker crate does the translating.
fn records(paths: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for path in paths {
        out.extend_from_slice(path.as_bytes());
        out.push(0);
    }
    out
}

/// Print what the picker chose, one path per line.
///
/// The line format is the one of `--query`: a script that reads either
/// reads them the same way.
///
/// The write that fails is the failure: the choice the user made did
/// not reach the caller, and a status of 0 would say it did.
fn print_selection(chosen: &[Vec<u8>], out: &mut impl Write) -> std::io::Result<()> {
    // The same line format as `--query`: the choice is one path per
    // line, and a choice that cannot be one line is left out.
    let dropped = chosen
        .iter()
        .filter(|record| !rgy_pick::carries_line(record))
        .count();
    if dropped > 0 {
        eprintln!("rgxy: {}", rgy_pick::uncarryable_paths(dropped));
    }
    for record in chosen {
        if !rgy_pick::carries_line(record) {
            continue;
        }
        out.write_all(record)?;
        out.write_all(b"\n")?;
    }
    out.flush()
}

/// How long a one-shot query waits for a daemon that is still starting.
///
/// The daemon opens its pipe only when the index is ready, so a daemon
/// that is a second into its startup has nothing to answer on yet. The
/// window can wait — the next keystroke is a new question — but a one-shot
/// query has exactly one chance, so it waits here.
const DAEMON_WAIT: Duration = Duration::from_secs(2);

/// Ask, and wait a while for a daemon that is not there yet.
///
/// The wait is bounded and the reason is still said out loud at the end:
/// a launcher that waited forever for a daemon that is never coming would
/// be a launcher that hangs.
fn wait_for_daemon(source: &mut DaemonSource, query: &str, limit: usize) -> Answer {
    let deadline = Instant::now() + DAEMON_WAIT;
    let window = source.window();
    loop {
        // The wait is bounded by the deadline AND by the searches it
        // starts: a search that begins with a second left and takes two
        // answers after the wait is over. So the daemon gets what is left
        // of the wait, and never more.
        let left = deadline.saturating_duration_since(Instant::now());
        source.set_window(left.min(window));
        let answer = source.search(query, limit);
        source.set_window(window);
        let (connected, local) = {
            let status = source.status();
            let status = status.borrow();
            (status.connected, status.local_answered())
        };
        // An answer is an answer, whatever produced it: the `rgx` fallback
        // answers the content layer with the daemon away, and a settled
        // local index answers the names — an empty answer included, which
        // is "no match" and not "not ready" and ends the wait at once.
        if connected || local || !answer.is_empty() || Instant::now() >= deadline {
            return answer;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The terminal interface, over the same source.
///
/// A launcher with no terminal has nowhere to draw: a login entry on a
/// machine with no session, a pipe, a service. There is nothing to say
/// and nowhere to say it, so it says nothing — and it says it by leaving,
/// not by failing, because a login entry that fails on every login is a
/// login entry the user learns to ignore.
///
/// The reason, when there is one, is the reason the window was not
/// chosen: the terminal is the fallback, and the fallback says what it
/// is standing in for.
fn run_tui(
    mut source: DaemonSource,
    reason: Option<&str>,
    theme_override: Option<&str>,
    lang: Lang,
) -> Result<ExitCode, String> {
    let terminal = std::io::stdout().is_terminal();
    for notice in notices(&mut source, reason, terminal) {
        eprintln!("rgxy: {notice}");
    }
    if !terminal {
        return Ok(ExitCode::SUCCESS);
    }
    let root = home_dir();
    // The terminal is the launcher's other face: it says the same words in
    // the same language, and a launcher that speaks two languages at once
    // is one the user has to read twice. Its colours are the settings
    // file's — a theme chosen for the terminal in the settings is the
    // one it comes up in — and a file that cannot be read is the palette
    // the interface was drawn in before settings existed.
    let loaded = settings_store::current();
    for problem in &loaded.problems {
        eprintln!("rgxy: {problem}");
    }
    let custom = custom_themes::load_all();
    let theme = if let Some(name) = theme_override {
        resolve_palette(
            &rgy_launcher::Palette::on(name),
            &loaded.settings,
            &custom,
            rgy_launcher::Theme::MIDNIGHT,
        )
    } else {
        resolve_palette(
            &loaded.settings.tui,
            &loaded.settings,
            &custom,
            rgy_launcher::Theme::MIDNIGHT,
        )
    };
    // The terminal gets the same machine the window has: opening a result,
    // opening its folder, the clipboard and the settings file are carried
    // out, not just described. Without this the terminal is a launcher that
    // names its options and then declines them.
    let active_lang = lang::resolve(&loaded.settings);
    let runner = tui_actions::TuiActions::new(active_lang);
    rgy_search_ui::run_with_source_lang_theme_and_runner(
        Box::new(source),
        root,
        lang,
        theme,
        Box::new(runner),
    )
    .map(|_| ExitCode::SUCCESS)
}

/// The sentences the terminal prints before the interface takes the screen.
///
/// The terminal interface is the same interface over the same source,
/// and it must not be the one that keeps quiet: the sentence the window
/// shows under the field is the sentence the terminal prints — where the
/// daemon is not there, and what the daemon said about itself when it
/// is there but slow.
///
/// A launcher with no terminal has nowhere to draw: a login entry on a
/// machine with no session, a pipe, a service. There is nothing to say
/// and nowhere to say it, so it says nothing — and it says it by
/// leaving, not by failing, because a login entry that fails on every
/// login is a login entry the user learns to ignore.
fn notices(source: &mut DaemonSource, reason: Option<&str>, terminal: bool) -> Vec<String> {
    if !terminal {
        return Vec::new();
    }
    let mut notices = Vec::new();
    if let Some(reason) = reason {
        notices.push(reason.to_string());
    }
    // The daemon is asked who it is: the answer says whether there is a
    // pack store, and the interface shows it.
    notices.extend(source.ask_the_daemon());
    notices
}

/// The window, where there is a desktop to put it on.
///
/// One body for Windows and Linux: the two backends export the same
/// interface, and the name they are reached by is
/// [`platform::backend`]. The single-instance claim, the settings read
/// and the window driver are the same on both — only the crate that owns
/// the window differs.
#[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
fn run_window(
    endpoint: Endpoint,
    rgx: Option<String>,
    fallback: local::Fallback,
    options: &Options,
    lang: Lang,
) -> Result<ExitCode, String> {
    use crate::platform::backend;

    if !backend::session_available() {
        // No desktop: the terminal is the fallback, and it says so.
        return run_tui(
            DaemonSource::new(endpoint, rgx, lang).with_fallback(fallback),
            Some(Text::for_lang(lang).no_graphical_screen),
            options.theme.as_deref(),
            lang,
        );
    }
    // One launcher per session. The resident launcher holds a global
    // keyboard hook (or an X11 passive grab), an icon in the notification
    // area (or an XEmbed tray icon) and a topmost window, and a second
    // `rgxy` is a second one of each. The claim is taken **before**
    // anything is built and **only here**, because this is the only face
    // that holds those things ([`claims_the_instance`]): the terminal
    // interface is reached without passing through this function at all
    // ([`run`]), so `--tui` starts beside a window and `--tui` beside
    // `--tui` runs too.
    //
    // A start that finds the claim taken asks the launcher that is there
    // to show itself, says which of the two it found, and leaves with 0.
    let (claim, claim_note) = match claim_outcome(claim_answer(backend::Sole::take())) {
        Claim::Ours(sole) => (Some(sole), None),
        Claim::Taken => {
            // The window belongs to the launcher that is running, and the
            // start that arrives while it is still being built waits for
            // it: the claim is taken before the window exists.
            let asked = if options.toggle {
                backend::sole::ask_the_running_one_to_toggle()
            } else {
                backend::sole::ask_the_running_one_to_show()
            };
            // One line, on stderr, and then a success: a launcher that is
            // there is a launcher to *show*, not a failure to report.
            eprintln!("{}", second_window_sentence(lang, asked));
            // The probe is the exception, and it is the whole reason the
            // probe exists: a start that leaves in silence because another
            // launcher holds the claim is a user waiting for a window that
            // will not come, and a probe that called that a success would
            // pass on the defect it was written for.
            if options.smoke {
                return Ok(ExitCode::from(1));
            }
            return Ok(ExitCode::SUCCESS);
        }
        Claim::Unknown(reason) => {
            // The platform would not say whether another launcher is
            // there. The launcher runs anyway, and the reason goes to the
            // line under the field, where the launcher says what is true
            // of the machine it is on. On Windows it does not go to
            // stderr: a resident launch gave its console back.
            (None, Some(reason))
        }
    };
    // The Wayland portal hotkey is registered inside `gui::run`, where
    // the notes channel lives: a portal that is not there is said on the
    // line under the field, not swallowed. Only the claim's holder
    // registers it.
    let owns_claim = claim.is_some();
    let _claim = claim;
    let mut notes: Vec<String> = claim_note.into_iter().collect();
    // The desktop launcher is the one that makes the first
    // `settings.json`, and only after it holds the session's claim.
    if let Some(path) = settings_store::store_path()
        && let Err(err) = settings_store::create_json(&path)
    {
        eprintln!("rgxy: settings.json was not created: {err}");
        notes.push(format!("settings.json was not created: {err}"));
    }
    // The settings are the files', read once, here: a file that cannot be
    // read is left out, with a sentence on the line under the field.
    let loaded = settings_store::current();
    if let Some(err) = &loaded.error {
        notes.push(
            Text::for_lang(lang)
                .settings_not_read
                .replace("{err}", &err.to_string()),
        );
    }
    // All of them go to stderr; the line under the field has room for one.
    for problem in &loaded.problems {
        eprintln!("rgxy: {problem}");
    }
    if let Some(first) = loaded.problems.first() {
        notes.push(match loaded.problems.len() - 1 {
            0 => first.clone(),
            more => format!("{first} (+{more})"),
        });
    }
    let settings_note = (!notes.is_empty()).then(|| notes.join("; "));
    let mut settings = loaded.settings.clone();
    let mut held = loaded.held;
    if let Some(theme_name) = options.theme.as_deref() {
        settings.overlay.palette = rgy_launcher::Palette::on(theme_name);
        held.set("overlay.theme", theme_name);
    }
    let lang = lang::resolve(&settings);
    // The launcher's own window: the window lives on the thread that
    // draws it, and it cannot wait the client's thirty seconds.
    gui::run(
        DaemonSource::new(endpoint, rgx, lang).with_fallback(fallback),
        options,
        &settings,
        held,
        settings_note,
        owns_claim,
    )
    .map(|_| ExitCode::SUCCESS)
}

/// The window, where there is a desktop to put it on.
///
/// The floating window is a Windows, a Linux and a FreeBSD thing: the
/// last two share the X11 backend. Only macOS (and a host with no known
/// backend) takes the terminal interface here, and it is the same
/// interface over the same source. The double-Control hotkey is a
/// low-level keyboard hook on Windows and an X11 passive grab on Linux
/// and FreeBSD; neither exists here.
#[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
fn run_window(
    endpoint: Endpoint,
    rgx: Option<String>,
    fallback: local::Fallback,
    options: &Options,
    lang: Lang,
) -> Result<ExitCode, String> {
    run_tui(
        DaemonSource::new(endpoint, rgx, lang).with_fallback(fallback),
        Some(Text::for_lang(lang).no_window_backend),
        options.theme.as_deref(),
        lang,
    )
}

/// The user's home directory, for the header of the terminal interface.
fn home_dir() -> String {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default()
}

/// One result a line, as JSON, with the fields the answer carries.
///
/// The command line is a tool, and a path a line is a format a person
/// reads and a script parses badly: a path with a newline in it is left
/// out of the plain form, a span has nowhere to go, and the line a
/// content match came from is lost. `--json` writes one object a line —
/// the same shape as `--pick`'s records and the same reason: a stream
/// that can be read as it arrives.
///
/// Empty fields are **left out** rather than written as `null`: a name
/// result has no line and a name layer has no context, and a reader that
/// has to tell "absent" from "empty" is a reader doing work the writer
/// could have done.
fn write_json(answer: &rgy_launcher::Answer, out: &mut impl Write) -> std::io::Result<()> {
    for i in 0..answer.len() {
        write!(out, "{{\"path\":\"{}\"", json_text(&answer.paths[i]))?;
        let spans: Vec<String> = answer.span(i).iter().map(u32::to_string).collect();
        write!(out, ",\"span\":[{}]", spans.join(","))?;
        if answer.line(i) > 0 {
            write!(out, ",\"line\":{}", answer.line(i))?;
        }
        if !answer.context(i).is_empty() {
            write!(out, ",\"context\":\"{}\"", json_text(answer.context(i)))?;
        }
        writeln!(out, "}}")?;
    }
    Ok(())
}

/// The inside of a JSON string: the two escapes RFC 8259 is about, and
/// the control characters by number.
fn json_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_endpoints_are_the_daemons_own_spelling() {
        assert!(matches!(
            endpoint_of("stdio", Lang::English),
            Ok(Endpoint::Stdio)
        ));
        assert!(matches!(
            endpoint_of("pipe:abc", Lang::English),
            Ok(Endpoint::Pipe(_))
        ));
        assert!(matches!(
            endpoint_of("uds:/tmp/x.sock", Lang::English),
            Ok(Endpoint::Socket(_))
        ));
        assert!(endpoint_of("http://x", Lang::English).is_err());
    }

    #[test]
    fn the_options_are_read_the_way_they_are_written() {
        let argv: Vec<String> = ["--tui", "--limit", "10", "--query", "invoice", "--no-hook"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let options = parse(&argv, Lang::English).expect("the options read");
        assert!(options.tui);
        assert!(!options.hook);
        assert_eq!(options.limit, 10);
        assert_eq!(options.query.as_deref(), Some("invoice"));
    }

    #[test]
    fn an_unknown_option_is_refused() {
        let argv = vec!["--nope".to_string()];
        assert!(parse(&argv, Lang::English).is_err());
    }

    #[test]
    fn a_limit_that_is_not_a_number_is_refused() {
        let argv = vec!["--limit".to_string(), "many".to_string()];
        assert!(parse(&argv, Lang::English).is_err());
    }

    /// The limit is capped where the protocol caps it.
    ///
    /// The daemon's reader clamps the request to the protocol's cap, so a
    /// launcher that asked for more and got the local route's answer would
    /// answer a question the daemon answers differently — the same flag,
    /// the same tool, two answers.
    #[test]
    fn a_limit_beyond_the_cap_is_the_cap() {
        let argv = vec!["--limit".to_string(), "200000".to_string()];
        let options = parse(&argv, Lang::English).expect("the options read");
        assert_eq!(options.limit, rgy_proto::MAX_LIMIT);
        // And a limit inside the cap is the caller's.
        let argv = vec!["--limit".to_string(), "10".to_string()];
        let options = parse(&argv, Lang::English).expect("the options read");
        assert_eq!(options.limit, 10);
    }

    #[test]
    fn the_picker_flags_are_read_the_way_they_are_written() {
        let argv: Vec<String> = [
            "--pick",
            "--fzf-binary",
            "C:/bin/fzf.exe",
            "--fzf-arg",
            "--height",
            "--fzf-arg",
            "--border",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let options = parse(&argv, Lang::English).expect("the options read");
        assert!(options.pick);
        assert_eq!(options.fzf_binary.as_deref(), Some("C:/bin/fzf.exe"));
        // Each `--fzf-arg` is one argument of the picker, and the order
        // is the order they were written in.
        assert_eq!(options.fzf_arg, vec!["--height", "--border"]);
    }

    /// The picker's arguments come in the order they win: the theme's
    /// colours, the file's, the command line's last.
    ///
    /// A repeated flag is read the way every program reads it — the
    /// last one — and the command line is the one the user typed, so it
    /// has the last word over the settings file.
    #[test]
    fn the_picker_s_arguments_come_in_the_order_they_win() {
        let settings = rgy_launcher::settings::Settings {
            fzf: rgy_launcher::settings::Fzf {
                args: vec!["--height".to_string(), "80%".to_string()],
                ..rgy_launcher::settings::Fzf::default()
            },
            ..rgy_launcher::settings::Settings::default()
        };
        let options = Options {
            fzf_binary: Some("C:/bin/fzf.exe".to_string()),
            fzf_arg: vec!["--height".to_string(), "40%".to_string()],
            ..Options::default()
        };
        let args = picker_args(&settings, &options);
        assert!(
            args.first()
                .is_some_and(|first| first.starts_with("--color")),
            "the theme's colours are first: {args:?}"
        );
        assert_eq!(
            args.iter().filter(|arg| arg.starts_with("--color")).count(),
            1,
            "one colour flag: {args:?}"
        );
        // ...then the file's free arguments...
        let height = args.iter().position(|arg| arg == "--height");
        let first_height = height.expect("the file's flag is there");
        assert_eq!(args[first_height + 1], "80%");
        // ...and the command line's last, which wins the repeated flag:
        // the second `--height` is the one the picker reads.
        assert_eq!(args[args.len() - 2], "--height", "{args:?}");
        assert_eq!(args.last(), Some(&"40%".to_string()), "{args:?}");
        assert_eq!(
            args.iter().filter(|arg| *arg == "--height").count(),
            2,
            "both flags are handed over: {args:?}"
        );
    }

    #[test]
    fn a_picker_without_a_search_is_refused() {
        let argv = vec!["--pick".to_string()];
        let reason = run(&argv, Lang::English).expect_err("a picker has nothing to filter");
        assert!(reason.contains("--query"), "{reason}");
    }

    #[test]
    fn the_help_names_the_picker_flags() {
        let text = usage(Lang::English);
        for needle in ["--pick", "--fzf-binary", "--fzf-arg"] {
            assert!(text.contains(needle), "the help needs `{needle}`: {text}");
        }
    }

    /// The command line waits as long as the client always did.
    ///
    /// The two-second window belongs to the window: a search box that
    /// stops answering the keyboard is broken, while a command line
    /// waiting for a cold daemon may wait as long as the client always
    /// did.
    #[test]
    fn the_command_line_waits_as_long_as_the_client() {
        let source = command_source(
            Endpoint::Socket(std::path::PathBuf::from("/tmp/rgy-rgxy-nope.sock")),
            None,
            Lang::English,
        );
        assert_eq!(source.window(), rgy_proto::client::read_timeout());
        assert!(
            source.window() > daemon::LAUNCHER_WINDOW,
            "the command line waits longer than the window"
        );
    }

    /// The command line asks no count, and the picker with it.
    ///
    /// The count is the header's fact, and the command line prints no
    /// header: the one-shot prints paths and the picker prints one path.
    /// Asking for the count is not free either — the count has a window of
    /// a quarter of a second, and a count that answers after it leaves the
    /// connection spent, so the picker's only question is refused and the
    /// user is told there are no results.
    #[test]
    fn the_command_line_asks_no_count() {
        let source = command_source(
            Endpoint::Socket(std::path::PathBuf::from("/tmp/rgy-rgxy-nope.sock")),
            None,
            Lang::English,
        );
        assert!(
            !source.asks_the_count(),
            "the command line asks the daemon no count: it prints no header"
        );
        // The window and the terminal are search boxes, and they show the
        // count: they are the ones that ask for it.
        let window = DaemonSource::new(
            Endpoint::Socket(std::path::PathBuf::from("/tmp/rgy-rgxy-nope.sock")),
            None,
            Lang::English,
        );
        assert!(
            window.asks_the_count(),
            "the window asks the count it shows"
        );
    }

    /// The window waits the launcher's window.
    ///
    /// The window and the terminal interface are search boxes: they live
    /// on the thread that draws them, and they cannot wait the client's
    /// thirty seconds.
    #[test]
    fn the_window_waits_the_launchers_window() {
        let source = DaemonSource::new(
            Endpoint::Socket(std::path::PathBuf::from("/tmp/rgy-rgxy-nope.sock")),
            None,
            Lang::English,
        );
        assert_eq!(source.window(), daemon::LAUNCHER_WINDOW);
    }

    /// The terminal says the same sentence the window says.
    ///
    /// The terminal interface is the same interface over the same
    /// source, and it must not be the one that keeps quiet: the
    /// sentence the window shows under the field is the sentence the
    /// terminal prints.
    #[test]
    fn the_terminal_says_the_same_sentence_the_window_says() {
        let mut source = DaemonSource::new(
            Endpoint::Socket(std::path::PathBuf::from("/tmp/rgy-rgxy-nope.sock")),
            None,
            Lang::English,
        );
        let notices = notices(&mut source, None, true);
        assert_eq!(notices.len(), 1, "the daemon is not there: {notices:?}");
        assert_eq!(notices[0], source.no_daemon_message());
        assert!(notices[0].contains("no daemon"), "{:?}", notices[0]);
    }

    /// A launcher with no terminal says nothing.
    ///
    /// A login entry on a machine with no session must not fail and must
    /// not print: there is nowhere to say it.
    #[test]
    fn a_launcher_with_no_terminal_says_nothing() {
        let mut source = DaemonSource::new(
            Endpoint::Socket(std::path::PathBuf::from("/tmp/rgy-rgxy-nope.sock")),
            None,
            Lang::English,
        );
        let notices = notices(
            &mut source,
            Some(Text::for_lang(Lang::English).no_graphical_screen),
            false,
        );
        assert!(
            notices.is_empty(),
            "there is nowhere to say it: {notices:?}"
        );
    }

    #[test]
    fn the_help_offers_only_the_pickers_that_can_read_the_list() {
        let text = usage(Lang::English);
        // The default is the picker that reads the NUL-separated list:
        // `peco` and `fz` do not, and offering them is offering a picker
        // that never sees the results.
        assert!(text.contains("default: fzf or sk on the PATH"), "{text}");
        assert!(!text.contains("default: peco"), "{text}");
    }

    /// A bare `rgxy` is the launcher.
    ///
    /// The manual, the README and the login entry all say that a bare
    /// `rgxy` is the resident launcher, and the program used to print
    /// its usage and leave: the help for a question nobody asked, and
    /// an exit status of 0 for a launcher that never started.
    #[test]
    fn an_empty_command_line_is_the_launcher() {
        let Request::Run(options) = request(&[], Lang::English).expect("the command line reads")
        else {
            panic!("an empty command line is the launcher, not the help");
        };
        assert!(options.hook, "the hotkey is installed");
        assert!(!options.show, "the window waits for the hotkey");
        assert!(!options.smoke, "and it is not a probe either");
        assert!(!options.tui, "the window is the launcher");
        assert!(options.query.is_none(), "no question was asked");
    }

    /// The JSON form is one object a line, with the fields the answer
    /// carries and no empty ones: a name result has no line and a name
    /// layer has no context, and a reader that has to tell "absent" from
    /// "empty" is a reader doing work the writer could have done.
    #[test]
    fn the_json_form_is_one_object_a_line() {
        let mut answer = Answer::empty();
        answer.paths = vec!["C:/a/notes.txt".to_string(), "C:/b/two.txt".to_string()];
        answer.spans = vec![vec![0u32, 1], Vec::new()];
        answer.contexts = vec![String::new(), "12: the line".to_string()];
        answer.lines = vec![0u32, 12];
        answer.folders = vec![false, false];
        let mut out = Vec::new();
        write_json(&answer, &mut out).expect("the writer writes");
        let text = String::from_utf8(out).expect("the stream is text");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "one object a line: {text}");
        assert_eq!(
            lines[0], r#"{"path":"C:/a/notes.txt","span":[0,1]}"#,
            "the name result has no line and no context"
        );
        assert!(
            lines[1].contains(r#","line":12"#),
            "the line travels: {}",
            lines[1]
        );
        assert!(
            lines[1].contains(r#","context":"12: the line""#),
            "and so does the context: {}",
            lines[1]
        );
    }

    /// A quote, a backslash and a control character are escaped: a path is
    /// the machine's own text, and one that broke the stream would break
    /// every record after it.
    #[test]
    fn a_hostile_path_is_escaped() {
        assert_eq!(json_text("a\"b"), "a\\\"b");
        assert_eq!(json_text("a\\b"), "a\\\\b");
        assert_eq!(json_text("a\nb"), "a\\nb");
        assert_eq!(json_text("a\u{1}b"), "a\\u0001b");
    }

    /// The JSON flag is a one-shot's, and it changes nothing about the rest.
    #[test]
    fn the_json_flag_is_read_from_the_command_line() {
        let Request::Run(options) =
            request(&["--json".to_string()], Lang::English).expect("the command line reads")
        else {
            panic!("a flag is a run, not the help");
        };
        assert!(options.json, "the JSON form is asked for");
        assert!(options.query.is_none(), "and nothing is searched for");
    }

    /// The probe is a start of its own, and it is not the launcher: it opens
    /// the window, says what it cost and leaves, and it does so on the
    /// command line alone — `--smoke` implies the window, because a probe
    /// that measured a window that never went up would be measuring
    /// nothing.
    #[test]
    fn the_probe_asks_for_the_window_and_is_not_the_launcher() {
        let Request::Run(options) =
            request(&["--smoke".to_string()], Lang::English).expect("the command line reads")
        else {
            panic!("the probe is a run, not the help");
        };
        assert!(options.smoke, "the probe is on");
        assert!(!options.show, "and it is not --show: it brings its own");
        assert!(!options.tui, "it is the window's probe, not the terminal's");
    }

    /// Only a resident launch puts the console away.
    ///
    /// The one-shot, the picker and the terminal interface answer on the
    /// console they were given, and the help is the console's own
    /// question: only the resident launcher — no query, no terminal
    /// interface, no picker — has the notification area for a face.
    #[test]
    fn only_a_resident_launch_puts_the_console_away() {
        let resident = |argv: &[&str]| {
            let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
            resident_launch(&argv, Lang::English)
        };
        assert!(resident(&[]), "a bare rgxy is the resident launcher");
        assert!(
            resident(&["--no-hook"]),
            "the options of the window are the launcher's"
        );
        assert!(
            resident(&["--show"]),
            "the window that opens by itself is the launcher's"
        );
        assert!(
            !resident(&["--query", "invoice"]),
            "the one-shot answers on the console"
        );
        assert!(
            !resident(&["--tui"]),
            "the terminal interface is the console's"
        );
        assert!(
            !resident(&["--pick", "--query", "invoice"]),
            "the picker answers on the console"
        );
        assert!(
            !resident(&["--help"]),
            "the help is the console's own question"
        );
        assert!(
            !resident(&["--nope"]),
            "a refusal is said on the console it refused on"
        );
    }

    /// The face is the command line's, and the terminal is the terminal.
    ///
    /// The window is what is left when nothing asked for a question or a
    /// picker: a bare `rgxy`, `--show`, `--no-hook`. `--tui` is the
    /// terminal wherever it appears in the command line, and a question
    /// or a picker is the console's — they print and leave.
    #[test]
    fn the_face_is_the_command_lines_own() {
        let face = |argv: &[&str]| {
            let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
            face_of(&parse(&argv, Lang::English).expect("the command line reads"))
        };
        assert_eq!(face(&[]), Face::Window, "a bare rgxy is the window");
        assert_eq!(face(&["--show"]), Face::Window, "the window that opens");
        assert_eq!(
            face(&["--no-hook"]),
            Face::Window,
            "--no-hook is the window's"
        );
        assert_eq!(
            face(&["--tui"]),
            Face::Terminal,
            "the terminal interface is the terminal"
        );
        assert_eq!(
            face(&["--query", "invoice"]),
            Face::Console,
            "a question is the console's"
        );
        assert_eq!(
            face(&["--pick", "--query", "invoice"]),
            Face::Console,
            "the picker is the console's"
        );
        assert_eq!(
            face(&["--tui", "--query", "invoice"]),
            Face::Console,
            "a question answers on the console even with --tui"
        );
    }

    /// The single-instance claim is the window's, and the terminal never
    /// takes it.
    ///
    /// Measured on 2026-12-06: a second `rgxy --show` exited 0 at once
    /// with no window and no line, and a `--tui` beside a resident window
    /// was refused the same way. The window holds a hook, an icon and a
    /// topmost window — one of each per session. The terminal holds the
    /// console it was started in, so two of them are two sessions the
    /// user opened, and a terminal must start over a window.
    #[test]
    fn only_the_window_claims_the_instance() {
        assert!(claims_the_instance(Face::Window), "the window is one");
        assert!(
            !claims_the_instance(Face::Terminal),
            "the terminal is as many as the user starts"
        );
        assert!(
            !claims_the_instance(Face::Console),
            "a process that prints and leaves is not the launcher"
        );
    }

    /// The decision and the resident-launch question agree about the
    /// window.
    ///
    /// The claim is taken only in [`run_window`], which is reached only
    /// for [`Face::Window`], and a resident launch — the one that gives
    /// its console back — is exactly that face. A command line that gave
    /// its console back and then declined to take the claim would leave
    /// an invisible second process.
    #[test]
    fn the_console_is_given_back_exactly_where_the_claim_is_taken() {
        for argv in [
            vec![],
            vec!["--show"],
            vec!["--no-hook"],
            vec!["--tui"],
            vec!["--query", "invoice"],
            vec!["--pick", "--query", "invoice"],
        ] {
            let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
            let options = parse(&argv, Lang::English).expect("the command line reads");
            assert_eq!(
                resident_launch(&argv, Lang::English),
                claims_the_instance(face_of(&options)),
                "`{argv:?}`: the console and the claim are the same face"
            );
        }
    }

    /// The three answers of the platform's claim, decided without a
    /// session.
    ///
    /// The claim is a platform call — a Win32 mutex, an X11 socket — and
    /// the suite must be able to say what the start does for each answer
    /// without taking a name this machine's launcher may hold.
    /// [`claim_outcome`] is the decision, and it carries the handle in
    /// `Ours`: a handle dropped inside it would give the name back before
    /// the window was built, and the next start would find nothing. The
    /// handle here is a stand-in, because the real one is the platform's
    /// and taking one would be taking the product's name.
    #[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
    #[test]
    fn a_taken_claim_is_the_second_window_and_a_free_one_is_held() {
        // The first start: the handle comes back with the decision, so it
        // can be held for as long as the window lives.
        match claim_outcome(Ok(Some("the handle"))) {
            Claim::Ours(held) => assert_eq!(
                held, "the handle",
                "the claim outlives the decision, or the next start finds nothing"
            ),
            other => panic!("a free name is this launcher's, not {other:?}"),
        }

        // The one that is already running: not ours, and nothing carried.
        assert!(
            matches!(claim_outcome::<&str>(Ok(None)), Claim::Taken),
            "a start beside the launcher is the second one"
        );

        // The platform would not answer: the window runs with the reason.
        match claim_outcome::<&str>(Err(Some("a broken mutex".to_string()))) {
            Claim::Unknown(reason) => assert_eq!(reason, "a broken mutex"),
            other => panic!("an unanswered claim is not {other:?}"),
        }
    }

    /// The second window says why it is leaving, in both languages, and
    /// the two answers are two sentences.
    ///
    /// The silent refusal was the bug: a start that exited 0 with no
    /// window and no line reads as a launcher that froze. It still exits
    /// 0 — a login entry that fails on every login is a login entry the
    /// user learns to ignore — and it says which of the two facts it
    /// found: asked to the front, or not there to ask.
    #[test]
    fn the_second_window_says_so() {
        for lang in Lang::ALL {
            let asked = second_window_sentence(*lang, true);
            let unreachable = second_window_sentence(*lang, false);
            assert!(asked.starts_with("rgxy"), "the line is the tool's: {asked}");
            assert!(
                unreachable.starts_with("rgxy"),
                "the line is the tool's: {unreachable}"
            );
            assert_ne!(asked, unreachable, "the two facts are two sentences");
        }
        // Only the unreachable one names the way to the window (hotkey / atalho):
        // check exact wording on English and Portuguese.
        for lang in [Lang::English, Lang::Portuguese] {
            let asked = second_window_sentence(lang, true);
            let unreachable = second_window_sentence(lang, false);
            assert!(
                asked.starts_with("rgxy: "),
                "the line is the tool's: {asked}"
            );
            assert!(
                unreachable.starts_with("rgxy: "),
                "the line is the tool's: {unreachable}"
            );
            assert!(
                unreachable.contains("hotkey") || unreachable.contains("atalho"),
                "it names the way to the window: {unreachable}"
            );
            assert!(
                !asked.contains("hotkey") && !asked.contains("atalho"),
                "the one that came forward does not: {asked}"
            );
        }
        // The words the two sentences come from are the table's, in both
        // languages: a language without them would print an English line.
        let english = Text::for_lang(Lang::English);
        let portuguese = Text::for_lang(Lang::Portuguese);
        assert_eq!(
            second_window_sentence(Lang::English, true),
            english.window_already_running
        );
        assert_eq!(
            second_window_sentence(Lang::Portuguese, false),
            portuguese.window_already_running_unreachable
        );
        assert_ne!(
            english.window_already_running,
            portuguese.window_already_running
        );
    }

    /// The usage text is what the help asks for.
    ///
    /// The help belongs to `--help`: a program that prints it when
    /// nobody asked is a program that answers a question nobody made.
    #[test]
    fn the_help_is_only_what_the_help_asks_for() {
        for flag in ["--help", "-h", "help"] {
            let argv = vec![flag.to_string()];
            assert!(
                matches!(
                    request(&argv, Lang::English).expect("the command line reads"),
                    Request::Help
                ),
                "`{flag}` asks for the help"
            );
        }
        let argv = vec!["-V".to_string()];
        assert!(
            matches!(
                request(&argv, Lang::English).expect("the command line reads"),
                Request::Version
            ),
            "`-V` asks for the version"
        );
    }

    /// The help says what a bare `rgxy` does.
    ///
    /// The usage text is the program's own description of itself, and a
    /// line that does not say that the launcher is the launcher is a
    /// line that leaves the reader guessing.
    #[test]
    fn the_help_says_that_a_bare_rgxy_is_the_launcher() {
        let text = usage(Lang::English);
        assert!(text.contains("the resident launcher"), "{text}");
    }

    /// A write that fails is a failure.
    ///
    /// The paths that did not reach the caller are not a search with no
    /// results: the loop stops at the first failure, and the status
    /// says the output did not arrive.
    #[test]
    fn a_write_that_fails_is_not_a_success() {
        let paths = vec![
            "/a/one.txt".to_string(),
            "/a/two.txt".to_string(),
            "/a/three.txt".to_string(),
        ];
        // The writer takes the first path and refuses the second: the
        // reader went away in the middle of the list.
        let mut out = Refusing::new(b"two.txt");
        assert!(write_paths(&paths, &mut out).is_err(), "the write fails");
        let taken = String::from_utf8_lossy(&out.taken).into_owned();
        assert!(taken.contains("one.txt"), "the first path went: {taken}");
        assert!(
            !taken.contains("two.txt"),
            "the refused path did not go: {taken}"
        );
        assert!(
            !taken.contains("three.txt"),
            "the loop stopped at the first failure: {taken}"
        );
    }

    /// The broken pipe is silent, and it is not a success.
    ///
    /// `rgxy --query invoice | head -3` is the reader going away on
    /// purpose: there is nobody to read a sentence about it, and the
    /// status must not say that the paths were printed.
    #[test]
    fn a_broken_pipe_is_silent_and_not_a_success() {
        let err = std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the reader went away");
        assert_eq!(write_failure(&err, Lang::English), OUTPUT_NOT_DELIVERED);
        assert_ne!(
            write_failure(&err, Lang::English),
            0,
            "success is for output that arrived"
        );
    }

    /// The choice the user made has to reach the caller too.
    #[test]
    fn a_choice_that_cannot_be_printed_is_not_a_success() {
        let chosen = vec![b"/a/one.txt".to_vec()];
        let mut out = Refusing::new(b"one.txt");
        assert!(
            print_selection(&chosen, &mut out).is_err(),
            "the write fails"
        );
    }

    /// A writer that takes what it can and refuses the write that
    /// carries the needle.
    ///
    /// The broken pipe of a reader that went away: the writes before
    /// the needle go through, the one that carries it is refused, and
    /// the bytes that went through are what the caller would have
    /// read.
    struct Refusing {
        /// The bytes that make the write fail.
        needle: &'static [u8],
        /// The bytes that went through.
        taken: Vec<u8>,
    }

    impl Refusing {
        fn new(needle: &'static [u8]) -> Refusing {
            Refusing {
                needle,
                taken: Vec::new(),
            }
        }
    }

    impl Write for Refusing {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if buf
                .windows(self.needle.len())
                .any(|window| window == self.needle)
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "the reader went away",
                ));
            }
            self.taken.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A path that carries a line break is not carried.
    ///
    /// The line is one path, and a path with a newline in it would be
    /// two: half of a path is a path that does not exist, and a reader
    /// that cannot tell the halves apart opens nothing.
    #[test]
    fn a_path_that_carries_a_line_break_is_not_carried() {
        let paths = vec![
            "/home/dana/march\nnotes.txt".to_string(),
            "/home/dana/final\raso.txt".to_string(),
            "/home/dana/other.txt".to_string(),
        ];
        let mut out = Vec::new();
        write_paths(&paths, &mut out).expect("the write");
        let text = String::from_utf8(out).expect("the output is text");
        assert_eq!(
            text.lines().count(),
            1,
            "the paths that carry a line break are not lines: {text:?}"
        );
        assert!(
            text.contains("other.txt"),
            "the other path is there: {text:?}"
        );
    }

    /// A path with a percent sign is the path.
    ///
    /// The line format does not rewrite a path: a `%` is a `%`, and the
    /// path the reader gets is the path the daemon found.
    #[test]
    fn a_path_with_a_percent_sign_is_the_path() {
        let paths = vec!["/home/dana/100%done.txt".to_string()];
        let mut out = Vec::new();
        write_paths(&paths, &mut out).expect("the write");
        let text = String::from_utf8(out).expect("the output is text");
        assert_eq!(
            text.trim_end(),
            "/home/dana/100%done.txt",
            "the path is the path: {text:?}"
        );
    }

    /// A Windows path is not rewritten.
    ///
    /// The separator of a Windows path is a backslash, and a path that is
    /// rewritten is a path that does not exist.
    #[test]
    fn a_windows_path_is_not_rewritten() {
        let paths = vec![r"C:\Users\dana\notes.txt".to_string()];
        let mut out = Vec::new();
        write_paths(&paths, &mut out).expect("the write");
        let text = String::from_utf8(out).expect("the output is text");
        assert_eq!(
            text.trim_end(),
            r"C:\Users\dana\notes.txt",
            "the path is the path: {text:?}"
        );
    }

    /// An explicit `--endpoint` is strict; the default falls back to a home.
    #[test]
    fn only_the_default_endpoint_may_fall_back() {
        let home = Some(std::path::PathBuf::from("home"));
        let default = Options::default();
        assert_eq!(
            fallback_for(&default, home.clone()),
            local::Fallback::Local(std::path::PathBuf::from("home"))
        );
        let named = Options {
            endpoint: Some("stdio".to_string()),
            ..Options::default()
        };
        assert_eq!(fallback_for(&named, home), local::Fallback::Strict);
        // No scope to search is no fallback.
        assert_eq!(fallback_for(&default, None), local::Fallback::Strict);
    }

    /// A home with one file in it, and an endpoint nobody listens on.
    fn a_home_and_no_daemon(tag: &str) -> (std::path::PathBuf, Endpoint) {
        let base = std::env::temp_dir().join(format!("rgxy-main-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        std::fs::create_dir_all(&home).expect("the folder is made");
        std::fs::write(home.join("invoice-march.txt"), b"x").expect("a file");
        #[cfg(windows)]
        let endpoint = Endpoint::Pipe(format!("rgy-rgxy-main-{tag}-{}", std::process::id()));
        #[cfg(not(windows))]
        let endpoint = Endpoint::Socket(base.join("none.sock"));
        (home, endpoint)
    }

    /// A local answer ends the wait at once, an empty one included.
    ///
    /// The wait is for a daemon that is still starting. A settled local
    /// index is the answer, and "no match" is not "not ready": waiting out
    /// the two seconds for it delays the exit status for nothing.
    #[test]
    fn a_local_answer_ends_the_wait_at_once() {
        let (home, endpoint) = a_home_and_no_daemon("wait");
        for (query, found) in [("invoice", true), ("zzzqqqxxx", false)] {
            let mut source = DaemonSource::new(endpoint.clone(), None, Lang::English)
                .with_fallback(local::Fallback::Local(home.clone()));
            let started = Instant::now();
            let answer = wait_for_daemon(&mut source, query, 10);
            assert_eq!(!answer.is_empty(), found, "{query}: {:?}", answer.paths);
            assert!(
                started.elapsed() < DAEMON_WAIT,
                "{query}: the wait ran out: {:?}",
                started.elapsed()
            );
            assert!(source.status().borrow().local_answered());
        }
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    /// A strict source still waits for a daemon that is not there.
    #[test]
    fn a_strict_source_still_waits_out_the_daemon() {
        let (home, endpoint) = a_home_and_no_daemon("strict");
        let mut source = DaemonSource::new(endpoint, None, Lang::English);
        let started = Instant::now();
        let answer = wait_for_daemon(&mut source, "invoice", 10);
        assert!(answer.is_empty());
        assert!(started.elapsed() >= DAEMON_WAIT, "{:?}", started.elapsed());
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    /// The help says what the fallback is, and what it is not.
    #[test]
    fn the_help_describes_the_local_fallback() {
        let text = usage(Lang::English);
        assert!(text.contains("local index of your home folder"), "{text}");
        assert!(text.contains("never falls back"), "{text}");
        let text = usage(Lang::Portuguese);
        assert!(text.contains("índice local"), "{text}");
    }

    #[test]
    fn theme_cli_flag_accepts_known_themes_and_rejects_unknown() {
        let ok = parse(
            &[
                "--tui".to_string(),
                "--theme".to_string(),
                "nord".to_string(),
            ],
            Lang::English,
        )
        .expect("known theme parses");
        assert_eq!(ok.theme.as_deref(), Some("nord"));

        let eva = parse(
            &[
                "--tui".to_string(),
                "--theme".to_string(),
                "evangelion".to_string(),
            ],
            Lang::English,
        )
        .expect("evangelion theme parses");
        assert_eq!(eva.theme.as_deref(), Some("evangelion"));

        let err = parse(
            &["--theme".to_string(), "nonexistent-theme".to_string()],
            Lang::English,
        )
        .expect_err("unknown theme rejected");
        assert!(err.contains("nonexistent-theme"), "{err}");

        let missing = parse(&["--theme".to_string()], Lang::English)
            .expect_err("missing theme name rejected");
        assert!(missing.contains("--theme"), "{missing}");
    }

    #[test]
    fn toggle_cli_flag_sets_toggle_and_show() {
        let parsed = parse(&["--toggle".to_string()], Lang::English).expect("--toggle parses");
        assert!(parsed.toggle);
        assert!(parsed.show);
    }
}
