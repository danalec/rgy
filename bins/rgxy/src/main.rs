// SPDX-License-Identifier: AGPL-3.0-only

//! rgxy — launcher client for the rgy search daemon.

#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod cas_drafts;
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod cas_skins;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod cosmic_shortcut;
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod currencies;
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod custom_icons;
mod custom_themes;
mod daemon;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod desktop_env;
mod doctor;
mod editor;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod kde_shortcut;
mod os_theme;
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod plot_gpu;
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod system_fonts;
mod wayland;
// Elevation decision (`should_elevate`, Windows-only) and post-elevation note.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod escalate;
mod lang;
// Name-index metadata and deletion helpers for the settings panel.
mod index_info;
// In-process name search fallback when no daemon is reachable.
mod local;
// Usage history store; shares a lock with `queries`, so it compiles on all targets.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod mru;
// Query history store; compiled on all targets because `doctor` and `tui_actions` reference it.
#[cfg(windows)]
mod placement_store;
mod platform;
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod queries;
// Per-account Windows login entry, written only when the daemon service is installed.
#[cfg(windows)]
mod register_launcher;
mod retrieval;
mod rgx;
// Starred files store; compiled on all targets for tests.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod stars;
// Settings and stars bundle export/import.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod export;
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod tabfilter_store;
mod tools;
// Action runner backing the TUI (open, folder, clipboard, settings).
mod tui_actions;
mod usage;

#[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
mod gui;
// `>daemon` command: registers and starts the daemon without elevation.
#[cfg(any(
    windows,
    target_os = "linux",
    target_os = "freebsd",
    target_os = "macos"
))]
mod start_daemon;
// Read on every platform; write helpers are only called by the window panel.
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

/// A folder of a test's own, taken away when the test ends —
/// however it ends.
#[cfg(test)]
pub(crate) struct Temp(std::path::PathBuf);

#[cfg(test)]
impl std::ops::Deref for Temp {
    type Target = std::path::PathBuf;

    fn deref(&self) -> &std::path::PathBuf {
        &self.0
    }
}

#[cfg(test)]
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Parsed command-line options.
#[derive(Debug, Clone)]
pub struct Options {
    pub tui: bool,
    pub query: Option<String>,
    pub limit: usize,
    pub endpoint: Option<String>,
    pub hook: bool,
    pub show: bool,
    pub toggle: bool,
    pub pick: bool,
    pub fzf_binary: Option<String>,
    pub fzf_arg: Vec<String>,
    pub no_preview: bool,
    pub retrieval: bool,
    /// Startup probe: open the window, report startup cost, and exit (implies `--show`).
    pub smoke: bool,
    pub json: bool,
    pub searchctl: Option<String>,
    pub theme: Option<String>,
    pub import_tabs: Vec<String>,
    pub import_tab_dirs: Vec<String>,
    pub export_tab: Option<String>,
    pub export_all_tabs: bool,
    pub tab_profile: Option<String>,
    pub export_profile: Option<String>,
    pub project_tabs: bool,
    pub output: Option<String>,
    pub allow_duplicate: bool,
    pub replace_duplicate: bool,
    pub no_gui: bool,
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
            no_preview: false,
            retrieval: false,
            smoke: false,
            json: false,
            searchctl: None,
            theme: None,
            import_tabs: Vec::new(),
            import_tab_dirs: Vec::new(),
            export_tab: None,
            export_all_tabs: false,
            tab_profile: None,
            export_profile: None,
            project_tabs: false,
            output: None,
            allow_duplicate: false,
            replace_duplicate: false,
            no_gui: false,
        }
    }
}

fn usage(lang: Lang) -> String {
    usage::text(lang)
}

fn main() -> ExitCode {
    let lang = lang::from_env();

    let argv: Vec<String> = std::env::args().skip(1).collect();

    // Detach any auto-allocated console before writing to stdio (std caches handles once).
    #[cfg(windows)]
    if resident_launch(&argv, lang) {
        let _ = rgy_launcher_windows::put_the_console_away();
    }

    // Ensure UTF-8 console decoding for non-ASCII paths.
    rgy_engine::console::init();

    match run(&argv, lang) {
        Ok(code) => code,
        Err(reason) => {
            eprintln!("rgxy: {reason}");
            // Exit 2 for usage/runtime errors (1 is reserved for "no matches", matching rg).
            ExitCode::from(2)
        }
    }
}

/// Top-level command parsed from argv.
#[derive(Debug)]
enum Request {
    Help,
    Version,
    Doctor,
    CleanCache { dry_run: bool },
    RegisterFileAssoc,
    UnregisterFileAssoc,
    RegisterShortcut { combo: Option<String> },
    UnregisterShortcut,
    PreviewFile(String),
    Run(Box<Options>),
}

/// Parse top-level argv. An empty command line launches the resident window.
fn request(argv: &[String], lang: Lang) -> Result<Request, String> {
    // `--doctor` asks what this machine has. A caller that writes it beside another flag asks the same question, so the flag is read wherever it
    if argv.iter().any(|arg| arg == "--doctor") {
        return Ok(Request::Doctor);
    }
    match argv.first().map(String::as_str) {
        Some("-h") | Some("--help") | Some("help") => Ok(Request::Help),
        Some("-V") | Some("--version") => Ok(Request::Version),
        // Must not acquire the single-instance claim.
        Some("--doctor") => Ok(Request::Doctor),
        Some("--clean-cache") => match argv.get(1..) {
            Some([]) => Ok(Request::CleanCache { dry_run: false }),
            Some([flag]) if flag == "--dry-run" => Ok(Request::CleanCache { dry_run: true }),
            Some(rest) => Err(format!(
                "unexpected argument for --clean-cache: {} (only --dry-run is accepted)",
                rest.join(" ")
            )),
            None => Ok(Request::CleanCache { dry_run: false }),
        },
        Some("--register-file-assoc") => Ok(Request::RegisterFileAssoc),
        Some("--unregister-file-assoc") => Ok(Request::UnregisterFileAssoc),
        Some("--register-shortcut") => match argv.get(1..) {
            Some([]) => Ok(Request::RegisterShortcut { combo: None }),
            Some([combo]) if !combo.starts_with('-') => Ok(Request::RegisterShortcut {
                combo: Some(combo.clone()),
            }),
            Some(rest) => Err(format!(
                "unexpected argument for --register-shortcut: {} (usage: --register-shortcut [combo])",
                rest.join(" ")
            )),
            None => Ok(Request::RegisterShortcut { combo: None }),
        },
        Some(arg) if arg.starts_with("--register-shortcut=") => {
            let combo = &arg["--register-shortcut=".len()..];
            if combo.trim().is_empty() {
                Err(String::from("--register-shortcut needs a combo after `=`"))
            } else if argv.len() > 1 {
                Err(format!(
                    "unexpected argument for --register-shortcut: {}",
                    argv[1..].join(" ")
                ))
            } else {
                Ok(Request::RegisterShortcut {
                    combo: Some(combo.to_string()),
                })
            }
        }
        Some("--unregister-shortcut") => match argv.get(1..) {
            Some([]) => Ok(Request::UnregisterShortcut),
            Some(rest) => Err(format!(
                "unexpected argument for --unregister-shortcut: {}",
                rest.join(" ")
            )),
            None => Ok(Request::UnregisterShortcut),
        },
        Some("preview") => argv
            .get(1)
            .cloned()
            .map(Request::PreviewFile)
            .ok_or_else(|| String::from("preview needs a file path")),
        _ => Ok(Request::Run(Box::new(parse(argv, lang)?))),
    }
}

/// Launcher execution mode; only `Window` acquires the single-instance claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Face {
    Window,
    Terminal,
    Console,
}

/// Classify options into execution mode (`--query`, `--pick`, and headless tab ops take `Console`).
fn face_of(options: &Options) -> Face {
    if options.query.is_some()
        || options.pick
        || options.export_tab.is_some()
        || options.export_all_tabs
        || options.tab_profile.is_some()
        || options.export_profile.is_some()
        || options.project_tabs
        || ((!options.import_tabs.is_empty() || !options.import_tab_dirs.is_empty())
            && options.no_gui)
    {
        Face::Console
    } else if options.tui {
        Face::Terminal
    } else {
        Face::Window
    }
}

/// Only `Window` takes the single-instance claim (one hook, tray icon, and overlay per session).
fn claims_the_instance(face: Face) -> bool {
    matches!(face, Face::Window)
}

/// Map the platform claim result into [`Claim`]; generic over handle `H` for unit tests.
#[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
fn claim_outcome<H>(taken: Result<Option<H>, Option<String>>) -> Claim<H> {
    match taken {
        Ok(Some(handle)) => Claim::Ours(handle),
        Ok(None) => Claim::Taken,
        Err(reason) => Claim::Unknown(reason.unwrap_or_default()),
    }
}

/// Adapt the backend `Taken` enum into the form expected by [`claim_outcome`].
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

/// Outcome of acquiring the single-instance claim; `Ours` holds the handle alive.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
#[derive(Debug)]
enum Claim<T> {
    Ours(T),
    Taken,
    Unknown(String),
}

/// Message printed when exiting 0 because another window already holds the claim.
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

/// True when argv launches the resident window (used on Windows to detach the console).
#[cfg_attr(not(windows), allow(dead_code))]
fn resident_launch(argv: &[String], lang: Lang) -> bool {
    match request(argv, lang) {
        Ok(Request::Run(options)) => {
            options.query.is_none()
                && !options.tui
                && !options.pick
                && options.export_tab.is_none()
                && !options.export_all_tabs
                && options.tab_profile.is_none()
                && options.export_profile.is_none()
                && !options.project_tabs
                && !options.no_gui
        }
        _ => false,
    }
}

/// Run the command. `Err` is a sentence for stderr and exit code 2 (error);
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
        Request::CleanCache { dry_run } => {
            return clean_cache_cli(dry_run, lang);
        }
        Request::RegisterFileAssoc => {
            let exe =
                std::env::current_exe().map_err(|e| format!("cannot locate rgxy binary: {e}"))?;
            let msg = tabfilter_store::register_file_assoc(&exe)?;
            println!("{msg}");
            return Ok(ExitCode::SUCCESS);
        }
        Request::UnregisterFileAssoc => {
            let msg = tabfilter_store::unregister_file_assoc()?;
            println!("{msg}");
            return Ok(ExitCode::SUCCESS);
        }
        Request::RegisterShortcut { combo } => {
            let exe =
                std::env::current_exe().map_err(|e| format!("cannot locate rgxy binary: {e}"))?;
            let msg = register_desktop_shortcut(&exe, combo.as_deref())?;
            println!("{msg}");
            return Ok(ExitCode::SUCCESS);
        }
        Request::UnregisterShortcut => {
            let msg = unregister_desktop_shortcut()?;
            println!("{msg}");
            return Ok(ExitCode::SUCCESS);
        }
        Request::PreviewFile(path) => {
            let preview = rgy_search_ui::preview::of(&path, lang, 0);
            for line in &preview.lines {
                println!("{line}");
            }
            return Ok(ExitCode::SUCCESS);
        }
        Request::Run(options) => *options,
    };
    if let Some(tab_ref) = options.export_tab.as_deref() {
        return cli_export_tab(tab_ref, options.output.as_deref(), lang);
    }
    if options.export_all_tabs {
        return cli_export_all_tabs(options.output.as_deref(), None, lang);
    }
    if let Some(profile_name) = options.export_profile.as_deref() {
        return cli_export_all_tabs(options.output.as_deref(), Some(profile_name), lang);
    }
    if let Some(profile_name) = options.tab_profile.as_deref() {
        return cli_load_profile(profile_name, lang);
    }
    if options.project_tabs {
        return cli_import_project_tabs(&options, lang);
    }
    if options.no_gui && (!options.import_tabs.is_empty() || !options.import_tab_dirs.is_empty()) {
        let targets = collect_cli_import_targets(&options)?;
        return cli_import_tabs(&targets, &options, lang);
    }
    if options.pick && options.query.is_none() {
        return Err(Text::for_lang(lang).pick_needs_a_query.to_string());
    }
    if options.retrieval {
        if options.query.is_none() {
            return Err(retrieval::needs_a_query(lang));
        }
        if options.pick {
            // Retrieval output includes chunk context that a picker would discard.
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
        // Retrieval spawns `searchctl` directly and does not need the daemon.
        if options.retrieval {
            return retrieval_one_shot(query, options.limit, &options, lang);
        }
        let source = command_source(endpoint, rgx, lang).with_fallback(fallback);
        if options.pick {
            return pick(source, query, options.limit, &options, lang);
        }
        return one_shot(source, query, &options, lang);
    }
    if options.tui {
        // Bypasses `run_window` so `--tui` never takes the single-instance claim.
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

/// Dispatch `--register-shortcut` to KDE Plasma (`KGlobalAccel`) or COSMIC based on the active desktop.
fn register_desktop_shortcut(exe: &std::path::Path, combo: Option<&str>) -> Result<String, String> {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        match desktop_env::detect() {
            desktop_env::Desktop::Kde => return kde_shortcut::register(exe, combo),
            desktop_env::Desktop::Cosmic => return cosmic_shortcut::register(exe, combo),
            _ => {
                let cosmic_exists = cosmic_shortcut::custom_path()
                    .ok()
                    .and_then(|p| p.parent().map(std::path::Path::is_dir))
                    .unwrap_or(false);
                if kde_shortcut::kglobalshortcutsrc_exists() && !cosmic_exists {
                    return kde_shortcut::register(exe, combo);
                }
            }
        }
        cosmic_shortcut::register(exe, combo)
    }
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    {
        cosmic_shortcut::register(exe, combo)
    }
}

/// Dispatch `--unregister-shortcut` to KDE Plasma and/or COSMIC.
fn unregister_desktop_shortcut() -> Result<String, String> {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        let kde_has = kde_shortcut::is_registered();
        let cosmic_has = cosmic_shortcut::is_registered();
        if kde_has && cosmic_has {
            let a = kde_shortcut::unregister()?;
            let b = cosmic_shortcut::unregister()?;
            return Ok(format!("{a}; {b}"));
        }
        if kde_has || desktop_env::detect() == desktop_env::Desktop::Kde {
            return kde_shortcut::unregister();
        }
        if cosmic_has || desktop_env::detect() == desktop_env::Desktop::Cosmic {
            return cosmic_shortcut::unregister();
        }
        if kde_shortcut::kglobalshortcutsrc_exists() {
            return kde_shortcut::unregister();
        }
        cosmic_shortcut::unregister()
    }
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    {
        cosmic_shortcut::unregister()
    }
}

/// Use local fallback only when no explicit `--endpoint` was given.
fn fallback_for(options: &Options, root: Option<std::path::PathBuf>) -> local::Fallback {
    match (&options.endpoint, root) {
        (None, Some(root)) => local::Fallback::Local(root),
        _ => local::Fallback::Strict,
    }
}

/// Build a CLI source using the full client read timeout and skipping the count query.
fn command_source(endpoint: Endpoint, rgx: Option<String>, lang: Lang) -> DaemonSource {
    DaemonSource::with_window(endpoint, rgx, rgy_proto::client::read_timeout(), lang)
        .without_the_count()
}

/// Clamp `--limit` to `rgy_proto::MAX_LIMIT` so local and daemon routes match.
fn clamp_limit(limit: usize) -> usize {
    limit.min(rgy_proto::MAX_LIMIT)
}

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
            "--no-preview" => options.no_preview = true,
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
            "--import-tab" => {
                index += 1;
                let path = argv
                    .get(index)
                    .ok_or("--import-tab requires a .tabfilter/.tabpack path or rgxy:// URI")?
                    .clone();
                options.import_tabs.push(path);
                options.show = true;
            }
            "--import-tab-dir" => {
                index += 1;
                let dir = argv
                    .get(index)
                    .ok_or("--import-tab-dir requires a folder path")?
                    .clone();
                options.import_tab_dirs.push(dir);
                options.show = true;
            }
            "--export-tab" => {
                index += 1;
                let target = argv
                    .get(index)
                    .ok_or("--export-tab requires a tab index, label, or 'active'")?
                    .clone();
                options.export_tab = Some(target);
            }
            "--export-all-tabs" => options.export_all_tabs = true,
            "--tab-profile" => {
                index += 1;
                let name = argv
                    .get(index)
                    .ok_or("--tab-profile requires a profile name")?
                    .clone();
                options.tab_profile = Some(name);
            }
            "--export-profile" => {
                index += 1;
                let name = argv
                    .get(index)
                    .ok_or("--export-profile requires a profile name")?
                    .clone();
                options.export_profile = Some(name);
            }
            "--project-tabs" => options.project_tabs = true,
            "--output" | "-o" => {
                index += 1;
                let path = argv
                    .get(index)
                    .ok_or("--output requires a destination file path")?
                    .clone();
                options.output = Some(path);
            }
            "--allow-duplicate" => options.allow_duplicate = true,
            "--replace-duplicate" => options.replace_duplicate = true,
            "--no-gui" => options.no_gui = true,
            other
                if !other.starts_with('-')
                    && (rgy_launcher::has_tabfilter_or_pack_ext(other)
                        || rgy_launcher::is_rgxy_uri(other)
                        || other
                            .get(..7)
                            .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
                        || rgy_launcher::has_cas_theme_ext(other)
                        || rgy_launcher::has_cas_draft_ext(other)) =>
            {
                options.import_tabs.push(other.to_string());
                options.show = true;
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

/// Run `rgxy --clean-cache [--dry-run]` over the per-user cache directory only.
fn clean_cache_cli(dry_run: bool, lang: Lang) -> Result<ExitCode, String> {
    let Some(root) = local::default_root() else {
        let msg = match lang {
            Lang::Portuguese => "nenhuma pasta home encontrada; nada para limpar",
            _ => "no home folder found; nothing to clean",
        };
        println!("{msg}");
        return Ok(ExitCode::SUCCESS);
    };
    let active_local = rgy_name_core::persist::default_index_path(&root);
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("rgxy"));
    let report = index_info::clean_orphans_releasing(
        || {
            #[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
            {
                gui::stop_index_readers(&exe, lang).map(|_| ())
            }
            #[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
            {
                let _ = &exe;
                Ok(())
            }
        },
        &active_local,
        dry_run,
    )?;
    let size = rgy_launcher::settings::size_text(report.bytes);
    if report.indexes == 0 {
        let msg = match lang {
            Lang::Portuguese => "nenhum cache .idx órfão encontrado",
            _ => "no orphan .idx caches found",
        };
        println!("{msg}");
        return Ok(ExitCode::SUCCESS);
    }
    if dry_run {
        for path in &report.paths {
            println!("{}", path.display());
        }
        match lang {
            Lang::Portuguese => println!(
                "dry-run: removeria {} índice(s) órfão(s) ({} ficheiro(s), {size})",
                report.indexes, report.files
            ),
            _ => println!(
                "dry-run: would remove {} orphan index(es) ({} file(s), {size})",
                report.indexes, report.files
            ),
        }
    } else {
        match lang {
            Lang::Portuguese => println!(
                "removido(s) {} índice(s) órfão(s) ({} ficheiro(s), {size})",
                report.indexes, report.files
            ),
            _ => println!(
                "removed {} orphan index(es) ({} file(s), {size})",
                report.indexes, report.files
            ),
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Execute a single query; exit 0 on matches, 1 on empty, 2 on write failure.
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
        return Ok(ExitCode::from(write_failure(&err, lang)));
    }
    Ok(if answer.is_empty() {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

/// Execute a single query via `searchctl`, printing `path\tcontext` lines.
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

/// Resolve `binary` directly if it contains a path separator, otherwise search `PATH`.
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

/// Write one path per line, skipping paths with line breaks and reporting the drop count first.
fn write_paths(paths: &[String], out: &mut impl Write) -> std::io::Result<()> {
    let dropped = paths
        .iter()
        .filter(|path| !rgy_pick::carries_line(path.as_bytes()))
        .count();
    if dropped > 0 {
        eprintln!("rgxy: {}", rgy_pick::uncarryable_paths(dropped));
    }
    for path in paths {
        if !rgy_pick::carries_line(path.as_bytes()) {
            continue;
        }
        writeln!(out, "{path}")?;
    }
    out.flush()
}

/// Exit code when results could not be written to stdout.
const OUTPUT_NOT_DELIVERED: u8 = 2;

/// Report non-`BrokenPipe` write errors and return `OUTPUT_NOT_DELIVERED` (2).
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

/// Pipe NUL-separated results to an interactive picker while preserving rgy's ranking.
fn pick(
    mut source: DaemonSource,
    query: &str,
    limit: usize,
    options: &Options,
    lang: Lang,
) -> Result<ExitCode, String> {
    let text = Text::for_lang(lang);
    if !std::io::stdout().is_terminal() {
        return Err(text.a_picker_needs_a_terminal.to_string());
    }
    let answer = wait_for_daemon(&mut source, query, limit);
    for warning in source.status().borrow().warnings.clone() {
        eprintln!("rgxy: {warning}");
    }
    if answer.is_empty() {
        eprintln!("rgxy: {}", text.no_result);
        return Ok(ExitCode::from(1));
    }

    // Settings supply defaults; CLI flags append last to win.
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

    let mut out = std::io::stdout();
    if let Err(err) = print_selection(&chosen, &mut out) {
        return Ok(ExitCode::from(write_failure(&err, lang)));
    }
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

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

/// Build picker args in precedence order: fzf `--color` flags, settings args, then CLI args.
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
    // fzf gets a preview pane by default (A3/C6); `--no-preview` or a `--preview` of the user's own turns it off.
    if !options.no_preview
        && let Ok(exe) = std::env::current_exe()
    {
        let command = rgy_pick::preview_command(&exe, "preview");
        let combined: Vec<String> = args
            .iter()
            .cloned()
            .chain(options.fzf_arg.iter().cloned())
            .collect();
        let extra = rgy_pick::preview_args(options.fzf_binary.as_deref(), &combined, &command);
        args.extend(extra);
    }
    args.extend(options.fzf_arg.iter().cloned());
    args
}

/// Serialize paths as NUL-terminated bytes (Unix paths may contain tabs or newlines).
fn records(paths: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for path in paths {
        out.extend_from_slice(path.as_bytes());
        out.push(0);
    }
    out
}

/// Print picker selections one per line, skipping entries containing line breaks.
fn print_selection(chosen: &[Vec<u8>], out: &mut impl Write) -> std::io::Result<()> {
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

/// Bounded wait for a daemon still opening its IPC endpoint on startup.
const DAEMON_WAIT: Duration = Duration::from_secs(2);

/// Poll until the daemon connects, a local/rgx answer settles, or `DAEMON_WAIT` expires.
fn wait_for_daemon(source: &mut DaemonSource, query: &str, limit: usize) -> Answer {
    let deadline = Instant::now() + DAEMON_WAIT;
    let window = source.window();
    loop {
        // Cap each request's timeout to the remaining wait budget.
        let left = deadline.saturating_duration_since(Instant::now());
        source.set_window(left.min(window));
        let answer = source.search(query, limit);
        source.set_window(window);
        let (connected, local) = {
            let status = source.status();
            let status = status.borrow();
            (status.connected, status.local_answered())
        };
        // A settled local index (even empty) or non-empty rgx fallback ends the wait immediately.
        if connected || local || !answer.is_empty() || Instant::now() >= deadline {
            return answer;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Run the terminal interface; exits 0 silently when stdout is not a terminal.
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

/// Collect startup notices for stderr; returns empty when stdout is not a terminal.
fn notices(source: &mut DaemonSource, reason: Option<&str>, terminal: bool) -> Vec<String> {
    if !terminal {
        return Vec::new();
    }
    let mut notices = Vec::new();
    if let Some(reason) = reason {
        notices.push(reason.to_string());
    }
    notices.extend(source.ask_the_daemon());
    notices
}

/// Run the desktop window via [`platform::backend`] (falling back to TUI without a display).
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
        if !options.import_tabs.is_empty() || !options.import_tab_dirs.is_empty() {
            let targets = collect_cli_import_targets(options)?;
            return cli_import_tabs(&targets, options, lang);
        }
        return run_tui(
            DaemonSource::new(endpoint, rgx, lang).with_fallback(fallback),
            Some(Text::for_lang(lang).no_graphical_screen),
            options.theme.as_deref(),
            lang,
        );
    }
    // Claim single-instance ownership before building UI; a second start hands off and exits 0.
    let (claim, claim_note) = match claim_outcome(claim_answer(backend::Sole::take())) {
        Claim::Ours(sole) => (Some(sole), None),
        Claim::Taken => {
            let targets =
                collect_cli_import_targets(options).unwrap_or_else(|_| options.import_tabs.clone());
            let asked = if !targets.is_empty() {
                let mut ok = true;
                for raw in &targets {
                    let target = normalize_import_target(raw);
                    ok &= backend::sole::ask_the_running_one_to_open_tabfilter(&target);
                }
                ok
            } else if options.toggle {
                backend::sole::ask_the_running_one_to_toggle()
            } else {
                backend::sole::ask_the_running_one_to_show()
            };
            eprintln!("{}", second_window_sentence(lang, asked));
            // `--smoke` fails when another instance holds the claim so probes catch silent exits.
            if options.smoke {
                return Ok(ExitCode::from(1));
            }
            return Ok(ExitCode::SUCCESS);
        }
        Claim::Unknown(reason) => {
            // Run anyway if claim status fails; surface the reason in the UI note (Windows detaches stderr).
            (None, Some(reason))
        }
    };
    // Wayland portal hotkey registration happens in `gui::run` only when `owns_claim` is true.
    let owns_claim = claim.is_some();
    let _claim = claim;
    let mut notes: Vec<String> = claim_note.into_iter().collect();
    // Seed `settings.json` only after acquiring the single-instance claim.
    if let Some(path) = settings_store::store_path()
        && let Err(err) = settings_store::create_json(&path)
    {
        eprintln!("rgxy: settings.json was not created: {err}");
        notes.push(format!("settings.json was not created: {err}"));
    }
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
    let mut resolved_options = options.clone();
    if let Ok(targets) = collect_cli_import_targets(options)
        && !targets.is_empty()
    {
        resolved_options.import_tabs = targets
            .into_iter()
            .map(|raw| normalize_import_target(&raw))
            .collect();
        resolved_options.show = true;
    }
    gui::run(
        DaemonSource::new(endpoint, rgx, lang).with_fallback(fallback),
        &resolved_options,
        &settings,
        held,
        settings_note,
        owns_claim,
    )
    .map(|_| ExitCode::SUCCESS)
}

/// Fallback on platforms without a window backend (e.g., macOS): run the TUI.
#[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
fn run_window(
    endpoint: Endpoint,
    rgx: Option<String>,
    fallback: local::Fallback,
    options: &Options,
    lang: Lang,
) -> Result<ExitCode, String> {
    if !options.import_tabs.is_empty() || !options.import_tab_dirs.is_empty() {
        let targets = collect_cli_import_targets(options)?;
        return cli_import_tabs(&targets, options, lang);
    }
    run_tui(
        DaemonSource::new(endpoint, rgx, lang).with_fallback(fallback),
        Some(Text::for_lang(lang).no_window_backend),
        options.theme.as_deref(),
        lang,
    )
}

fn strip_file_url_prefix(raw: &str) -> Option<&str> {
    if raw
        .get(..16)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://localhost"))
        && raw
            .as_bytes()
            .get(16)
            .is_some_and(|&b| b == b'/' || b == b'\\')
    {
        return Some(&raw[16..]);
    }
    if raw
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
    {
        return Some(&raw[7..]);
    }
    None
}

/// Decode a `file://` URL or convert a relative path to an absolute UTF-8 string so IPC delivery to a resident instance with another working directory works.
fn normalize_import_target(raw: &str) -> String {
    if rgy_launcher::is_rgxy_uri(raw) {
        return raw.trim().to_string();
    }
    let cleaned = if let Some(rest) = strip_file_url_prefix(raw.trim()) {
        decode_file_url_path(rest)
    } else {
        raw.to_string()
    };
    absolutize_path(&cleaned)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_file_url_path(rest: &str) -> String {
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let mut decoded = String::from_utf8(out).unwrap_or_else(|_| rest.to_string());
    // Strip leading slash on Windows drive-letter URLs such as `file:///C:/Users/dan/a.tabfilter`.
    let db = decoded.as_bytes();
    if cfg!(windows)
        && db.len() >= 4
        && db[0] == b'/'
        && db[1].is_ascii_alphabetic()
        && db[2] == b':'
        && (db[3] == b'/' || db[3] == b'\\')
    {
        decoded.remove(0);
    }
    decoded
}

fn collect_cli_import_targets(options: &Options) -> Result<Vec<String>, String> {
    let mut out = options.import_tabs.clone();
    for dir in &options.import_tab_dirs {
        for p in tabfilter_store::collect_tabs_from_dir(std::path::Path::new(dir))? {
            out.push(p.to_string_lossy().into_owned());
        }
    }
    Ok(out)
}

fn absolutize_path(raw: &str) -> String {
    let p = std::path::Path::new(raw);
    if p.is_absolute() {
        return raw.to_string();
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(p).to_string_lossy().into_owned(),
        Err(_) => raw.to_string(),
    }
}

/// Export all tabs in the strip into a `.tabpack` file or a named profile.
fn cli_export_all_tabs(
    output: Option<&str>,
    profile_name: Option<&str>,
    lang: Lang,
) -> Result<ExitCode, String> {
    let loaded = settings_store::current();
    let active_lang = lang::resolve(&loaded.settings);
    let _ = lang;
    let tabs = loaded.settings.tabs.all();
    if let Some(name) = profile_name {
        if let Some(raw_out) = output {
            let dest =
                tabfilter_store::resolve_target_with_ext(raw_out, true, rgy_launcher::TABPACK_EXT)?;
            let written = tabfilter_store::export_all_tabs(&dest, tabs, Some(name))?;
            println!(
                "{}",
                rgy_launcher::text::tabprofile_saved_notice(
                    active_lang,
                    &written.display().to_string(),
                    tabs.len()
                )
            );
        } else {
            let (written, count) = tabfilter_store::save_profile(name, tabs)?;
            println!(
                "{}",
                rgy_launcher::text::tabprofile_saved_notice(
                    active_lang,
                    &format!("{name} ({})", written.display()),
                    count
                )
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    let dest = match output {
        Some(raw) => {
            tabfilter_store::resolve_target_with_ext(raw, true, rgy_launcher::TABPACK_EXT)?
        }
        None => {
            let dir = tabfilter_store::tabfilters_dir()
                .ok_or_else(|| String::from("no cache directory for tabfilters"))?;
            dir.join(format!("all-tabs.{}", rgy_launcher::TABPACK_EXT))
        }
    };
    let written = tabfilter_store::export_all_tabs(&dest, tabs, None)?;
    println!(
        "{}",
        rgy_launcher::text::tabpack_exported_notice(
            active_lang,
            tabs.len(),
            &written.display().to_string()
        )
    );
    Ok(ExitCode::SUCCESS)
}

/// Activate a saved named profile (`tabfilters/profiles/<slug>.tabpack`) in CLI mode.
fn cli_load_profile(name: &str, lang: Lang) -> Result<ExitCode, String> {
    let loaded = settings_store::current();
    let active_lang = lang::resolve(&loaded.settings);
    let _ = lang;
    let pack = tabfilter_store::load_profile(name, active_lang)?;
    let mut settings = loaded.settings;
    let held = loaded.held;
    let cap = rgy_launcher::tabs::Tabs::MAX;
    let mut applied: Vec<rgy_launcher::tabs::Tab> = Vec::new();
    for mut entry in pack.tabs.into_iter().take(cap) {
        tabfilter_store::prepare_entry_for_import(&mut entry, active_lang);
        for w in &entry.warnings {
            eprintln!("rgxy: warning: {w}");
        }
        applied.push(entry.tab);
    }
    if applied.is_empty() {
        return Err(format!("profile `{name}` contains no tabs"));
    }
    let count = applied.len();
    settings.tabs = rgy_launcher::tabs::Tabs::of(applied);
    if let Some(store) = settings_store::store_path() {
        let refused = settings_store::save_layered(&store, &settings, &held)
            .map_err(|e| format!("failed to save settings: {e}"))?;
        if !refused.is_empty() {
            eprintln!(
                "rgxy: warning: {} ({})",
                rgy_launcher::text::tabfilter_settings_json_override_warning(active_lang),
                refused.join(", ")
            );
        }
    }
    println!(
        "{}",
        rgy_launcher::text::tabprofile_loaded_notice(active_lang, name, count)
    );
    Ok(ExitCode::SUCCESS)
}

/// Discover and import `.rgy/tabs/*.tabfilter` presets for current workspace.
fn cli_import_project_tabs(options: &Options, lang: Lang) -> Result<ExitCode, String> {
    let loaded = settings_store::current();
    let active_lang = lang::resolve(&loaded.settings);
    let _ = lang;
    let mut seeds = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        seeds.push(cwd);
    }
    let found = tabfilter_store::discover_project_tabs(&seeds, active_lang);
    if found.is_empty() {
        return Err(rgy_launcher::text::project_tabs_empty_notice(active_lang).to_string());
    }
    let targets: Vec<String> = found
        .into_iter()
        .map(|item| item.path.to_string_lossy().into_owned())
        .collect();
    cli_import_tabs(&targets, options, lang)
}

/// Import one or more `.tabfilter` / `.tabpack` files or `rgxy://` URIs headlessly.
fn cli_import_tabs(targets: &[String], options: &Options, lang: Lang) -> Result<ExitCode, String> {
    if targets.is_empty() {
        return Err(String::from("no tabfilter inputs provided"));
    }
    let loaded = settings_store::current();
    let active_lang = lang::resolve(&loaded.settings);
    let _ = lang;
    let mut settings = loaded.settings;
    let held = loaded.held;

    let mut entries: Vec<(Option<std::path::PathBuf>, rgy_launcher::ParsedTabEntry)> = Vec::new();
    for raw in targets {
        let normalized = normalize_import_target(raw);
        if rgy_launcher::is_rgxy_uri(&normalized) {
            let mut entry = rgy_launcher::decode_uri(&normalized)?;
            tabfilter_store::prepare_entry_for_import(&mut entry, active_lang);
            entries.push((None, entry));
        } else {
            let path = std::path::PathBuf::from(&normalized);
            let pack = tabfilter_store::read_tabfilter_pack(&path, active_lang)?;
            for entry in pack.tabs {
                entries.push((Some(path.clone()), entry));
            }
        }
    }

    if held.keys().any(|k| k.starts_with("tab.") || k == "tabs") {
        eprintln!(
            "rgxy: warning: {}",
            rgy_launcher::text::tabfilter_settings_json_override_warning(active_lang)
        );
    }

    let entry_count = entries.len();
    let mut added = 0usize;
    let mut replaced = 0usize;
    let mut archived = 0usize;
    let mut capped = 0usize;

    for (src_path, entry) in entries {
        for w in &entry.warnings {
            eprintln!("rgxy: warning ({}): {w}", entry.tab.label);
        }
        let mut incoming = entry.tab;
        if let Some(dup) = rgy_launcher::find_duplicate(&settings.tabs, &incoming) {
            let alert =
                rgy_launcher::text::tabfilter_duplicate_alert(active_lang, &incoming.label, &dup);
            let diff = rgy_launcher::describe_conflict_diff(
                &settings.tabs.all()[dup.index],
                &incoming,
                active_lang,
            );
            eprintln!("rgxy: {alert} [{diff}]");
            let choice = if options.replace_duplicate {
                'r'
            } else if options.allow_duplicate {
                'd'
            } else if std::io::stdin().is_terminal() {
                eprint!("rgxy: [d]uplicate / [r]eplace / [c]ancel? ");
                let _ = std::io::stderr().flush();
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                match line.trim().to_ascii_lowercase().chars().next() {
                    Some('d' | 'a' | 'y' | 's') => 'd',
                    Some('r') => 'r',
                    _ => 'c',
                }
            } else {
                eprintln!(
                    "rgxy: pass --allow-duplicate or --replace-duplicate to proceed non-interactively"
                );
                continue;
            };
            match choice {
                'r' => {
                    if tabfilter_store::archive_entry(src_path.as_deref(), &incoming, &entry.meta)
                        .is_some()
                    {
                        archived += 1;
                    }
                    settings.tabs.update_at(dup.index, incoming.clone());
                    settings.tabs.select(dup.index);
                    replaced += 1;
                    println!(
                        "{}",
                        rgy_launcher::text::tabfilter_replaced_notice(
                            active_lang,
                            &incoming.label,
                            dup.index + 1
                        )
                    );
                    continue;
                }
                'd' => {
                    if settings.tabs.len() >= rgy_launcher::tabs::Tabs::MAX {
                        capped += 1;
                        continue;
                    }
                    incoming.label =
                        rgy_launcher::unique_duplicate_label(&settings.tabs, &incoming.label);
                    incoming.pinned = false;
                }
                _ => continue,
            }
        }
        if settings.tabs.len() >= rgy_launcher::tabs::Tabs::MAX {
            capped += 1;
            continue;
        }
        if tabfilter_store::archive_entry(src_path.as_deref(), &incoming, &entry.meta).is_some() {
            archived += 1;
        }
        settings.tabs.insert_after_active(incoming.clone());
        added += 1;
        println!(
            "{}",
            rgy_launcher::text::tabfilter_imported_notice(active_lang, &incoming.label)
        );
    }

    if let Some(store) = settings_store::store_path()
        && (added > 0 || replaced > 0)
    {
        let refused = settings_store::save_layered(&store, &settings, &held)
            .map_err(|e| format!("failed to save settings: {e}"))?;
        if !refused.is_empty() {
            eprintln!(
                "rgxy: warning: settings.json overrides {}",
                refused.join(", ")
            );
        }
    }
    if entry_count > 1 || capped > 0 {
        println!(
            "{}",
            rgy_launcher::text::tabpack_batch_done_notice(
                active_lang,
                added,
                replaced,
                archived,
                capped
            )
        );
    }
    Ok(if added == 0 && replaced == 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

/// Export a tab selected by 1-based index, `"active"`, or case-insensitive label.
fn cli_export_tab(tab_ref: &str, output: Option<&str>, lang: Lang) -> Result<ExitCode, String> {
    let loaded = settings_store::current();
    let active_lang = lang::resolve(&loaded.settings);
    let _ = lang;
    let tabs = &loaded.settings.tabs;
    let chosen = if tab_ref.eq_ignore_ascii_case("active") {
        Some(tabs.current())
    } else if let Ok(num) = tab_ref.trim().parse::<usize>()
        && num >= 1
    {
        tabs.get(num - 1)
    } else {
        let needle = tab_ref.trim().to_lowercase();
        tabs.all()
            .iter()
            .find(|t| t.label.trim().to_lowercase() == needle)
    };
    let Some(tab) = chosen else {
        return Err(format!("tab not found: `{tab_ref}`"));
    };
    let dest = match output {
        Some(raw) => tabfilter_store::resolve_target(raw, true)?,
        None => {
            let slug = rgy_launcher::slugify_tab_name(&tab.label);
            let dir = tabfilter_store::tabfilters_dir()
                .ok_or_else(|| String::from("no cache directory for tabfilters"))?;
            dir.join(format!("{slug}.{}", rgy_launcher::TABFILTER_EXT))
        }
    };
    let written = tabfilter_store::export_tab(&dest, tab)?;
    println!(
        "{}",
        rgy_launcher::text::tabfilter_exported_notice(active_lang, &written.display().to_string())
    );
    Ok(ExitCode::SUCCESS)
}

/// The user's home directory, for the header of the terminal interface.
fn home_dir() -> String {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default()
}

/// Write one JSON object per result line, omitting zero `line` and empty `context` fields.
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

/// Escape quotes, backslashes, and control characters for a JSON string value.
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

    #[test]
    fn a_limit_beyond_the_cap_is_the_cap() {
        let argv = vec!["--limit".to_string(), "200000".to_string()];
        let options = parse(&argv, Lang::English).expect("the options read");
        assert_eq!(options.limit, rgy_proto::MAX_LIMIT);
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
        assert_eq!(options.fzf_arg, vec!["--height", "--border"]);
    }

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
        let height = args.iter().position(|arg| arg == "--height");
        let first_height = height.expect("the file's flag is there");
        assert_eq!(args[first_height + 1], "80%");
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

    #[test]
    fn the_window_waits_the_launchers_window() {
        let source = DaemonSource::new(
            Endpoint::Socket(std::path::PathBuf::from("/tmp/rgy-rgxy-nope.sock")),
            None,
            Lang::English,
        );
        assert_eq!(source.window(), daemon::LAUNCHER_WINDOW);
    }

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
        assert!(text.contains("default: fzf or sk on the PATH"), "{text}");
        assert!(!text.contains("default: peco"), "{text}");
    }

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

    #[test]
    fn a_hostile_path_is_escaped() {
        assert_eq!(json_text("a\"b"), "a\\\"b");
        assert_eq!(json_text("a\\b"), "a\\\\b");
        assert_eq!(json_text("a\nb"), "a\\nb");
        assert_eq!(json_text("a\u{1}b"), "a\\u0001b");
    }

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

    /// Regression test: `--tui` and a second `--show` must not silently exit (2026-12-06).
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

    #[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
    #[test]
    fn a_taken_claim_is_the_second_window_and_a_free_one_is_held() {
        match claim_outcome(Ok(Some("the handle"))) {
            Claim::Ours(held) => assert_eq!(
                held, "the handle",
                "the claim outlives the decision, or the next start finds nothing"
            ),
            other => panic!("a free name is this launcher's, not {other:?}"),
        }

        assert!(
            matches!(claim_outcome::<&str>(Ok(None)), Claim::Taken),
            "a start beside the launcher is the second one"
        );

        match claim_outcome::<&str>(Err(Some("a broken mutex".to_string()))) {
            Claim::Unknown(reason) => assert_eq!(reason, "a broken mutex"),
            other => panic!("an unanswered claim is not {other:?}"),
        }
    }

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
        // Only the unreachable message names the hotkey/atalho.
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

    #[test]
    fn the_help_says_that_a_bare_rgxy_is_the_launcher() {
        let text = usage(Lang::English);
        assert!(text.contains("the resident launcher"), "{text}");
    }

    #[test]
    fn a_write_that_fails_is_not_a_success() {
        let paths = vec![
            "/a/one.txt".to_string(),
            "/a/two.txt".to_string(),
            "/a/three.txt".to_string(),
        ];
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

    #[test]
    fn a_choice_that_cannot_be_printed_is_not_a_success() {
        let chosen = vec![b"/a/one.txt".to_vec()];
        let mut out = Refusing::new(b"one.txt");
        assert!(
            print_selection(&chosen, &mut out).is_err(),
            "the write fails"
        );
    }

    /// Test writer that returns `BrokenPipe` when a write contains `needle`.
    struct Refusing {
        needle: &'static [u8],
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
        assert_eq!(fallback_for(&default, None), local::Fallback::Strict);
    }

    /// Temp home with one file and an unbound IPC endpoint.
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

    #[test]
    fn tabfilter_cli_positional_and_flags_parse_cleanly() {
        let positional = parse(
            &["work.tabfilter".to_string(), "pack.tabpack".to_string()],
            Lang::English,
        )
        .expect("positional .tabfilter/.tabpack parse");
        assert_eq!(
            positional.import_tabs,
            vec!["work.tabfilter".to_string(), "pack.tabpack".to_string()]
        );
        assert!(positional.show);
        assert!(resident_launch(
            &["work.tabfilter".to_string()],
            Lang::English
        ));

        let uri = parse(
            &["rgxy://tabfilter?v=1&label=PDFs&filters=ext%3Apdf".to_string()],
            Lang::English,
        )
        .expect("positional rgxy:// URI parses");
        assert_eq!(uri.import_tabs.len(), 1);
        assert!(uri.show);

        let explicit = parse(
            &[
                "--import-tab".to_string(),
                "/tmp/pdfs.tabfilter".to_string(),
                "--import-tab-dir".to_string(),
                "/tmp/presets".to_string(),
                "--allow-duplicate".to_string(),
                "--no-gui".to_string(),
            ],
            Lang::English,
        )
        .expect("--import-tab and --import-tab-dir parse");
        assert_eq!(
            explicit.import_tabs,
            vec!["/tmp/pdfs.tabfilter".to_string()]
        );
        assert_eq!(explicit.import_tab_dirs, vec!["/tmp/presets".to_string()]);
        assert!(explicit.allow_duplicate);
        assert!(explicit.no_gui);
        assert!(!resident_launch(
            &[
                "--import-tab".to_string(),
                "/tmp/pdfs.tabfilter".to_string(),
                "--no-gui".to_string(),
            ],
            Lang::English,
        ));

        let export_all = parse(&["--export-all-tabs".to_string()], Lang::English)
            .expect("--export-all-tabs parses");
        assert!(export_all.export_all_tabs);
        assert!(!resident_launch(
            &["--export-all-tabs".to_string()],
            Lang::English
        ));

        let profile = parse(
            &["--tab-profile".to_string(), "Work".to_string()],
            Lang::English,
        )
        .expect("--tab-profile parses");
        assert_eq!(profile.tab_profile.as_deref(), Some("Work"));
        assert!(!resident_launch(
            &["--tab-profile".to_string(), "Work".to_string()],
            Lang::English
        ));

        let project =
            parse(&["--project-tabs".to_string()], Lang::English).expect("--project-tabs parses");
        assert!(project.project_tabs);
        assert!(!resident_launch(
            &["--project-tabs".to_string()],
            Lang::English
        ));

        let export = parse(
            &[
                "--export-tab".to_string(),
                "active".to_string(),
                "-o".to_string(),
                "out.tabfilter".to_string(),
            ],
            Lang::English,
        )
        .expect("--export-tab parses");
        assert_eq!(export.export_tab.as_deref(), Some("active"));
        assert_eq!(export.output.as_deref(), Some("out.tabfilter"));
        assert!(!resident_launch(
            &["--export-tab".to_string(), "1".to_string()],
            Lang::English
        ));

        assert!(matches!(
            request(&["--register-file-assoc".to_string()], Lang::English),
            Ok(Request::RegisterFileAssoc)
        ));
        assert!(matches!(
            request(&["--unregister-file-assoc".to_string()], Lang::English),
            Ok(Request::UnregisterFileAssoc)
        ));
        assert!(matches!(
            request(&["--register-shortcut".to_string()], Lang::English),
            Ok(Request::RegisterShortcut { combo: None })
        ));
        match request(
            &[
                "--register-shortcut".to_string(),
                "super+shift+space".to_string(),
            ],
            Lang::English,
        ) {
            Ok(Request::RegisterShortcut { combo }) => {
                assert_eq!(combo.as_deref(), Some("super+shift+space"));
            }
            other => panic!("unexpected request: {other:?}"),
        }
        match request(
            &["--register-shortcut=ctrl+alt+t".to_string()],
            Lang::English,
        ) {
            Ok(Request::RegisterShortcut { combo }) => {
                assert_eq!(combo.as_deref(), Some("ctrl+alt+t"));
            }
            other => panic!("unexpected request: {other:?}"),
        }
        assert!(matches!(
            request(&["--unregister-shortcut".to_string()], Lang::English),
            Ok(Request::UnregisterShortcut)
        ));
        assert!(
            request(
                &[
                    "--register-shortcut".to_string(),
                    "a".to_string(),
                    "b".to_string()
                ],
                Lang::English
            )
            .is_err()
        );

        // `file://` URL decoding never panics on `%` followed by non-ASCII UTF-8 bytes.
        assert_eq!(
            decode_file_url_path("/tmp/a%ç.tabfilter"),
            "/tmp/a%ç.tabfilter"
        );
        assert_eq!(
            decode_file_url_path("/tmp/my%20tabs.tabfilter"),
            "/tmp/my tabs.tabfilter"
        );
    }
}
