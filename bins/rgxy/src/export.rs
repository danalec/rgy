// SPDX-License-Identifier: Apache-2.0

//! The bundle: the settings and the stars in one file, so a machine can be
//! moved or a setup shared.
//!
//! # Why a bundle and not the two files
//!
//! The launcher's preferences are two stores (`settings.tsv` with
//! `settings.json` over it, and `stars.tsv`), and a person moving to a new
//! machine would otherwise have to find both, in a cache directory, and
//! copy them one at a time. The bundle is **one** file that carries the two
//! of them, and it exists for the same reason a suitcase exists: the things
//! are the same on the other side, and the carrying is the part that is
//! easier wrong.
//!
//! # What it looks like
//!
//! Line-delimited text with a version header of its own, the shape every
//! store in this tree has — a person can read it and fix it by hand. The
//! file is a run of **sections**, each one opened by a line that starts
//! with `@@rgx `, and every section holds the text of the store it names,
//! whole, header and all:
//!
//! ```text
//! # rgy export v1
//! # one file with the settings and the stars; each section holds the store it names, whole
//! @@rgx settings
//! # rgy settings v1
//! # key<TAB>value; a key nobody knows is ignored, a value nobody can read keeps the default
//! overlay.width<TAB>600
//! ...
//! @@rgx stars
//! # rgy stars v1
//! # the path is escaped: \n, \r, \t and \\ are what a line cannot carry
//! C:/Users/dana/notes.txt
//! ```
//!
//! The sections are the stores' own texts and not a re-encoding of them,
//! for one reason: a store is already a format a person knows, with its
//! own version, and a bundle that flattened the two into one would be a
//! **third** format to keep in step with both. The section's opening line
//! is the only thing the bundle adds, and it cannot be mistaken for a line
//! of a store: no store this launcher writes has a line that begins with
//! `@@rgx `.
//!
//! The header carries a version of its own (`# rgy export v1`) so a field
//! a later version adds — a third section, a per-machine note — is added
//! behind a moving version number instead of being guessed at from the
//! sections that happen to be there.
//!
//! # What the settings section holds
//!
//! What the **panel sees**: the layered view — `settings.tsv` with the keys
//! `settings.json` sets laid over it (`settings_store::current`) — because
//! a setting held by the hand-edited file is a setting in effect, and a
//! bundle that left it behind would move a machine that looks different.
//!
//! # What an import does with both parts
//!
//! **It replaces them.** A bundle is the whole answer, not a patch: the
//! settings become the bundle's and a key the bundle does not carry becomes
//! the built-in default (the section is a whole `settings.tsv`, and that
//! is what a `settings.tsv` says about a key it does not name); the stars
//! become exactly the bundle's, and a bundle with no stars leaves none. An
//! import that **merged** would be an import that could never take a star
//! away or put a setting back, and the answer says so in words
//! (`settings_imported`).
//!
//! **All or nothing.** The whole of the bundle is parsed before anything is
//! written: a file that does not begin with the bundle's header, that has
//! been cut short, that has no section at all, or whose `settings` section
//! is not a settings file this launcher knows, arrives as an `Err` — and
//! nothing is written, so a bundle of somebody else's or half a download
//! leaves the machine exactly as it was. The stars section is allowed to be
//! missing or to hold no star (a machine with no stars is a normal
//! machine); an empty file is no stars whatever the header, the way
//! `stars::parse` reads a store that was never written to.
//!
//! # Where the panel's two rows put the bundle
//!
//! A keyboard-driven panel has no field to type a path into, so the path is
//! fixed and documented: [`bundle_path`] — `rgy-export.tsv` beside
//! `settings.tsv` in the daemon's cache directory, under `rgy`. The
//! export's answer names the full path so the user can find the file; the
//! import reads the same file, which is what makes "export here, import
//! there" two presses on two machines.

use std::path::{Path, PathBuf};

use rgy_launcher::Overrides;
use rgy_launcher::queries::Queries;
use rgy_launcher::settings::Settings;
use rgy_launcher::stars::Stars;
use rgy_launcher::usage::History;

use crate::settings_store;
use crate::stars;
use crate::{mru, queries, tabfilter_store};

/// The first line of a bundle, and its version.
///
/// The version is the bundle's own and not either store's: a section is a
/// store whole, with the store's header inside it, and the two version
/// numbers answer two different questions.
pub const HEADER: &str = "# rgy export v1";

/// The version that carries the usage history and the remembered queries
/// beside the settings and the stars (S6). A v1 bundle still reads: the
/// stores it does not carry are simply absent on the other side.
pub const HEADER_V2: &str = "# rgy export v2";

/// The version that also carries saved `.tabfilter` / `.tabpack` presets
/// and named tab profiles from `tabfilters/` (`@@rgx tabfilters`).
pub const HEADER_V3: &str = "# rgy export v3";

/// The line under the header, saying what the file is.
const HEADER_NOTE: &str =
    "# one file with the settings and the stars; each section holds the store it names, whole";

/// The prefix of a section's opening line: `@@rgx settings`, `@@rgx stars`.
const SECTION: &str = "@@rgx ";

/// The section that carries the settings.
const SETTINGS: &str = "settings";

/// The section that carries the stars.
const STARS: &str = "stars";

/// The section that carries the usage history (frecency), v2 (S6).
const USAGE: &str = "usage";

/// The section that carries the remembered queries, v2 (S6).
const QUERIES: &str = "queries";

/// The section that carries saved `.tabfilter` / `.tabpack` presets and profiles (v3).
const TABFILTERS: &str = "tabfilters";

/// Per-file header inside `@@rgx tabfilters` (`@@tabfilter <rel_path>`).
const TABFILTER_ITEM: &str = "@@tabfilter ";

/// One saved `.tabfilter` / `.tabpack` file carried inside a v3 [`Bundle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedTabFilter {
    /// Forward-slash relative path inside `tabfilters/` (e.g. `pdfs.tabfilter` or `profiles/work.tabpack`).
    pub rel_path: String,
    /// Raw UTF-8 preset file body.
    pub body: String,
}

/// The name of the bundle beside the settings file.
const BUNDLE_NAME: &str = "rgy-export.tsv";

/// A bundle that has been read whole and can be applied.
///
/// It is built only by [`parse`], and [`parse`] is the one place that says
/// no: holding one of these is holding an answer that may be written, which
/// is how "parse the whole thing first, then apply" is a fact about the
/// types and not a rule someone has to remember.
#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    /// The settings the bundle carries — the layered view, as the panel had it.
    pub settings: Settings,
    /// The starred paths the bundle carries, in the order they were starred.
    pub stars: Stars,
    /// The usage history (frecency) the bundle carries, v2 (S6). `None` for
    /// a v1 bundle, which did not carry it; an import leaves the machine's
    /// own history alone when it is absent.
    pub usage: Option<History>,
    /// The remembered queries the bundle carries, v2 (S6). `None` for a v1
    /// bundle or one with no queries section.
    pub queries: Option<Queries>,
    /// Saved `.tabfilter` / `.tabpack` presets and `profiles/*` carried by v3 bundles.
    pub tabfilters: Vec<ExportedTabFilter>,
    /// The file it was read from, spelled whole, for the answer.
    ///
    /// Empty from [`parse`], which is handed a text and no path; [`read`]
    /// is where it is filled, and a caller that built one by another route
    /// says its own name. The answer a row gives names it, because the
    /// panel has no field to type a path into and a file nobody can find is
    /// a file that was not imported.
    pub path: String,
}

/// The file the panel's two rows read and write, beside the settings file.
///
/// `None` when the machine has no cache directory — the same condition
/// that leaves the settings with no file, and for the same reason: there is
/// nowhere the product owns to put it.
pub fn bundle_path() -> Option<PathBuf> {
    let store = settings_store::store_path()?;
    Some(store.with_file_name(BUNDLE_NAME))
}

/// The text of a bundle over these settings and these stars.
///
/// The two stores are rendered by the stores themselves (`Settings::render`
/// and `stars::render`), so a store that grows a field is carried by the
/// bundle the day it is written and no second renderer can drift.
#[cfg_attr(not(test), allow(dead_code))]
pub fn render(settings: &Settings, stars: &Stars) -> String {
    render_full(settings, stars, None, None)
}

/// The bundle text over the settings, the stars, and — v2 — the usage
/// history and the remembered queries (S6). With neither extra store the
/// file is a v1 bundle; with either, a v2 bundle that carries them, so a
/// machine moves its frecency and its history too, not just its preferences.
pub fn render_full(
    settings: &Settings,
    stars: &Stars,
    usage: Option<&History>,
    queries: Option<&Queries>,
) -> String {
    render_full_with_tabfilters(settings, stars, usage, queries, &[])
}

/// The bundle text over settings, stars, optional usage/queries (v2),
/// and optional `.tabfilter` / `.tabpack` preset files (v3).
pub fn render_full_with_tabfilters(
    settings: &Settings,
    stars: &Stars,
    usage: Option<&History>,
    queries: Option<&Queries>,
    tabfilters: &[ExportedTabFilter],
) -> String {
    let mut sec = String::new();
    for item in tabfilters {
        if let Some(clean_rel) = sanitize_rel_tabfilter_path(&item.rel_path) {
            sec.push_str(TABFILTER_ITEM);
            sec.push_str(&clean_rel);
            sec.push('\n');
            sec.push_str(&item.body);
            if !item.body.is_empty() && !item.body.ends_with('\n') {
                sec.push('\n');
            }
        }
    }
    let mut out = String::new();
    let v3 = !sec.is_empty();
    let v2 = usage.is_some() || queries.is_some();
    out.push_str(if v3 {
        HEADER_V3
    } else if v2 {
        HEADER_V2
    } else {
        HEADER
    });
    out.push('\n');
    out.push_str(HEADER_NOTE);
    out.push('\n');
    push_section(&mut out, SETTINGS, &settings.render());
    push_section(&mut out, STARS, &stars::render(stars));
    if let Some(usage) = usage {
        push_section(&mut out, USAGE, &mru::render(usage));
    }
    if let Some(queries) = queries {
        push_section(&mut out, QUERIES, &queries::render(queries));
    }
    if v3 {
        push_section(&mut out, TABFILTERS, &sec);
    }
    out
}

fn sanitize_rel_tabfilter_path(rel: &str) -> Option<String> {
    let norm = rel.trim().replace('\\', "/");
    if norm.is_empty()
        || norm.starts_with('/')
        || norm.contains(':')
        || !rgy_launcher::has_tabfilter_or_pack_ext(&norm)
    {
        return None;
    }
    let parts: Vec<&str> = norm.split('/').collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return None;
    }
    Some(parts.join("/"))
}

fn parse_tabfilters_section(body: &str) -> Result<Vec<ExportedTabFilter>, String> {
    let mut items: Vec<ExportedTabFilter> = Vec::new();
    let mut current: Option<(String, String)> = None;
    for raw_line in body.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(rel_raw) = line.strip_prefix(TABFILTER_ITEM) {
            if let Some((rel, text)) = current.take() {
                rgy_launcher::parse_tabfilter_pack(&text)?;
                items.push(ExportedTabFilter {
                    rel_path: rel,
                    body: text,
                });
            }
            let rel = sanitize_rel_tabfilter_path(rel_raw)
                .ok_or_else(|| format!("unsafe tabfilter relative path in bundle: `{rel_raw}`"))?;
            current = Some((rel, String::new()));
            continue;
        }
        if let Some((_, text)) = current.as_mut() {
            text.push_str(line);
            text.push('\n');
        }
    }
    if let Some((rel, text)) = current.take() {
        rgy_launcher::parse_tabfilter_pack(&text)?;
        items.push(ExportedTabFilter {
            rel_path: rel,
            body: text,
        });
    }
    Ok(items)
}

fn collect_tabfilters_for_export() -> Vec<ExportedTabFilter> {
    let Some(root) = tabfilter_store::tabfilters_dir() else {
        return Vec::new();
    };
    let mut items = Vec::new();
    let mut push_from_dir = |dir: &Path, prefix: &str| {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file() && rgy_launcher::has_tabfilter_or_pack_ext(&p.to_string_lossy())
            })
            .collect();
        paths.sort();
        for p in paths {
            let Ok(meta) = std::fs::metadata(&p) else {
                continue;
            };
            if meta.len() as usize > rgy_launcher::tabfilter::MAX_FILE_BYTES {
                continue;
            }
            let Ok(body) = std::fs::read_to_string(&p) else {
                continue;
            };
            if rgy_launcher::parse_tabfilter_pack(&body).is_err()
                || body
                    .lines()
                    .any(|l| l.starts_with(SECTION) || l.starts_with(TABFILTER_ITEM))
            {
                continue;
            }
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                let rel_path = if prefix.is_empty() {
                    name.to_string()
                } else {
                    format!("{prefix}/{name}")
                };
                items.push(ExportedTabFilter { rel_path, body });
            }
        }
    };
    push_from_dir(&root, "");
    push_from_dir(&root.join("profiles"), "profiles");
    items
}

/// Open a section and hang its store's text under it.
///
/// A section always begins on its own line, and the store's text that does
/// not end in a newline gets one: a bundle whose last line runs into the
/// next section's opening line is a bundle a person reads wrong.
fn push_section(out: &mut String, name: &str, body: &str) {
    out.push_str(SECTION);
    out.push_str(name);
    out.push('\n');
    out.push_str(body);
    if !body.is_empty() && !body.ends_with('\n') {
        out.push('\n');
    }
}

/// Read a bundle, whole, and say whether it can be applied.
///
/// `Err` is a bundle that may not be written anywhere: the header is not
/// this version's, the text was cut short (it does not end with a newline
/// the bundle itself wrote), there is no section in it, or its settings
/// are not a settings file this launcher reads. Every one of those is
/// settled here, before the caller has written a byte.
pub fn parse(text: &str) -> Result<Bundle, String> {
    let Some(first) = text.lines().next() else {
        return Err(String::from("the file is empty: it is not a bundle"));
    };
    let first = first.trim_end_matches('\r');
    if first != HEADER && first != HEADER_V2 && first != HEADER_V3 {
        return Err(unknown_header(first));
    }
    // A bundle ends where the writer ended it. A file that does not end in
    // a newline was cut by a download or a copy, and the last line of it is
    // half a line — half a path is not a path, and half a settings file is
    // a settings file that reads as the defaults for every key it lost.
    if !text.ends_with('\n') {
        return Err(String::from(
            "the bundle is cut short: its last line is not whole",
        ));
    }
    let mut parts = std::collections::BTreeMap::new();
    let mut open: Option<(String, String)> = None;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let body = line.strip_prefix(SECTION);
        if let Some(name) = body {
            // A new section ends the one above it. A section is the trailing
            // part of the bundle, whatever its store's own header says —
            // every store begins with `#`, and none of them with `@@rgx `,
            // so a line that opens a section is a section and nothing else.
            if let Some((closed, closed_body)) = open.take() {
                parts.insert(closed, closed_body);
            }
            if !matches!(name, SETTINGS | STARS | USAGE | QUERIES | TABFILTERS) {
                return Err(format!(
                    "the bundle names a section this launcher does not know: {name}"
                ));
            }
            if parts.contains_key(name) {
                return Err(format!("the bundle names the {name} section twice"));
            }
            open = Some((name.to_string(), String::new()));
            continue;
        }
        if let Some((_, body)) = open.as_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    let Some((name, body)) = open else {
        return Err(String::from("the bundle has a header and no section"));
    };
    parts.insert(name, body);
    let Some(settings_text) = parts.remove(SETTINGS) else {
        return Err(String::from("the bundle has no settings section"));
    };
    // The settings are the one part a bundle cannot do without, and a
    // settings section that is not a settings file this launcher knows is
    // refused rather than read as the defaults: a file of defaults that
    // passes for the user's settings is the one failure worse than an
    // import that did nothing. The header is required explicitly: an empty
    // section parses to the defaults (S5), and defaults must not pass for
    // the user's settings here.
    if !settings_text.starts_with(rgy_launcher::settings::HEADER) {
        return Err(String::from(
            "the settings section is not a settings file this launcher knows",
        ));
    }
    let Some(settings) = Settings::parse(&settings_text) else {
        return Err(String::from(
            "the settings section is not a settings file this launcher knows",
        ));
    };
    let stars = match parts.remove(STARS) {
        Some(body) => stars::parse(&body).map_err(|err| err.to_string())?,
        // A bundle with no star section is a machine that starred nothing,
        // and an import replaces: no section leaves no star.
        None => Stars::new(),
    };
    // v2 (S6): the usage history and the remembered queries, when carried.
    // A v1 bundle has neither section and leaves the machine's own stores
    // alone on import; a malformed queries section refuses the whole bundle.
    let usage = parts.remove(USAGE).map(|body| mru::parse(&body));
    let queries = match parts.remove(QUERIES) {
        Some(body) => Some(queries::parse(&body).map_err(|err| err.to_string())?),
        None => None,
    };
    let tabfilters = match parts.remove(TABFILTERS) {
        Some(body) => parse_tabfilters_section(&body)?,
        None => Vec::new(),
    };
    Ok(Bundle {
        settings,
        stars,
        usage,
        queries,
        tabfilters,
        path: String::new(),
    })
}

/// The sentence for a header that is not the bundle's.
///
/// The line is shown when it is short enough to read and omitted when it
/// is not — a header is one line, and a file that begins with half a PDF
/// is not helped by half a PDF in the message.
fn unknown_header(first: &str) -> String {
    let shown: String = first.chars().take(60).collect();
    format!("the file is not a settings bundle: its first line is `{shown}`")
}

/// Write a bundle to `path`, creating the folder it sits in.
///
/// The write is whole or nothing, on the settings store's own rule: a
/// temporary file beside the target, then a rename over it, so a reader —
/// the import of another session, a person's editor — never meets half a
/// bundle.
pub fn write(path: &Path, settings: &Settings, stars: &Stars) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // v2 (S6): carry the usage history and the remembered queries beside the
    // settings and the stars. A store that cannot be read is simply not
    // carried — the bundle still moves the preferences.
    let usage = mru::store_path().and_then(|p| mru::load(&p).ok());
    let queries = queries::store_path().and_then(|p| queries::load(&p).ok());
    let tabfilters = collect_tabfilters_for_export();
    settings_store::write_atomic(
        path,
        &render_full_with_tabfilters(
            settings,
            stars,
            usage.as_ref(),
            queries.as_ref(),
            &tabfilters,
        ),
    )
}

/// Read a bundle from `path`.
pub fn read(path: &Path) -> Result<Bundle, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("the bundle could not be read: {err}"))?;
    let mut bundle = parse(&text)?;
    // The path travels with the bundle, so an answer can name the file it
    // read: the panel that shows the answer was never told the path.
    bundle.path = path.to_string_lossy().into_owned();
    Ok(bundle)
}

/// Apply a bundle: replace the settings and the stars of this machine.
///
/// The settings go through the store's own [`settings_store::save_layered`],
/// so a `settings.json` beside them keeps its keys — the held layer is a
/// separate file a person owns, and an import of `settings.tsv` has never
/// been a promise about it. The stars go through [`stars::save`], which
/// writes the caller's set and nothing else, which is what "replace" means.
///
/// The two writes are the answer: `Err` says which of them refused, and a
/// settings write that fails comes before the stars are touched, so a
/// machine whose settings file is held open by another process does not
/// end up with new stars and old settings. `Ok(caveat)` means both stores
/// **were written**; the caveat (possibly empty) names the `settings.json`
/// keys the held layer kept, so an import never claims "nothing was
/// written" over a replaced file (S3).
pub fn apply(
    bundle: &Bundle,
    settings_path: &Path,
    stars_path: &Path,
    held: &Overrides,
) -> Result<String, String> {
    let refused = settings_store::save_layered(settings_path, &bundle.settings, held)
        .map_err(|err| format!("the settings were not written: {err}"))?;
    stars::save(stars_path, &bundle.stars)
        .map_err(|err| format!("the stars were not written: {err}"))?;
    // v2 (S6): the usage history and the remembered queries, when carried,
    // beside the settings file — the machine's own stores. A v1 bundle
    // carries neither and leaves them alone.
    if let Some(usage) = &bundle.usage {
        mru::save(&settings_path.with_file_name("usage.tsv"), usage)
            .map_err(|err| format!("the usage history was not written: {err}"))?;
    }
    if let Some(queries) = &bundle.queries {
        queries::save(&settings_path.with_file_name("queries.tsv"), queries)
            .map_err(|err| format!("the queries were not written: {err}"))?;
    }
    if !bundle.tabfilters.is_empty()
        && let Some(cache_dir) = settings_path.parent()
    {
        let tf_root = cache_dir.join("tabfilters");
        for item in &bundle.tabfilters {
            let Some(clean_rel) = sanitize_rel_tabfilter_path(&item.rel_path) else {
                continue;
            };
            let dest = tf_root.join(&clean_rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| format!("the tabfilter directory was not created: {err}"))?;
            }
            settings_store::write_atomic(&dest, &item.body)
                .map_err(|err| format!("the tabfilter preset was not written: {err}"))?;
        }
    }
    if refused.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!(
            "settings.json still sets {} (restart rgxy to apply those)",
            refused.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgy_launcher::TapKey;
    use rgy_launcher::settings::Hotkey;

    /// A folder of this test's own, under the machine's temporary one.
    ///
    /// The real stores are never touched: every path here is a scratch
    /// folder, the way the settings store's own tests do it.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rgy-export-{}-{name}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Settings that are not the defaults, so a round trip proves something.
    fn mine() -> Settings {
        let mut settings = Settings::default();
        settings.overlay.width = 780;
        settings.overlay.palette.template = String::from("nord");
        settings.overlay.hotkey = Hotkey::DoubleTap {
            key: TapKey::Alt,
            window_ms: 300,
        };
        settings.tabs.set_len(3);
        settings
    }

    /// Stars that include the two paths a line cannot carry.
    fn starred() -> Stars {
        let mut stars = Stars::new();
        stars.add("C:/a/notes.txt");
        stars.add("C:/a/two\nlines.txt");
        stars.add("C:/a/a\tb.txt");
        stars
    }

    /// Export and import into a fresh store gives back the same settings
    /// and the same stars — the two awkward paths included.
    #[test]
    fn a_bundle_round_trips_through_a_fresh_store() {
        let source = scratch("round-trip-source");
        let fresh = scratch("round-trip-target");
        let (settings, stars) = (mine(), starred());
        let bundle = source.join("rgy-export.tsv");
        write(&bundle, &settings, &stars).expect("the bundle is written");

        let read = read(&bundle).expect("the bundle is read");
        assert_eq!(
            read.path,
            bundle.to_string_lossy(),
            "the path travelled with it"
        );
        apply(
            &read,
            &fresh.join("settings.tsv"),
            &fresh.join("stars.tsv"),
            &Overrides::default(),
        )
        .expect("the bundle is applied");

        // The fresh stores are the ones an import into another machine
        // would meet, and they hold exactly what came out of the bundle.
        let back = settings_store::load_layered(&fresh.join("settings.tsv"));
        assert_eq!(back.settings, settings, "the settings came back whole");
        let stars_back = stars::load(&fresh.join("stars.tsv")).expect("the stars are read");
        assert_eq!(stars_back.paths(), stars.paths(), "and so did the stars");
        // The two paths a line cannot carry are the two a sloppy escape
        // would lose; they are named here so the failure names them too.
        assert!(stars_back.contains("C:/a/two\nlines.txt"));
        assert!(stars_back.contains("C:/a/a\tb.txt"));
    }

    /// A held key travels in the bundle: the panel's view is what is carried.
    #[test]
    fn a_held_key_is_what_the_bundle_carries() {
        let dir = scratch("held");
        let path = dir.join("settings.tsv");
        let mut stored = Settings::default();
        stored.overlay.width = 700;
        settings_store::save(&path, &stored).expect("the stored file");
        std::fs::write(settings_store::json_path(&path), "{\"overlay.width\": 900}").unwrap();
        let loaded = settings_store::load_layered(&path);
        assert_eq!(loaded.settings.overlay.width, 900, "the file holds it");

        let text = render(&loaded.settings, &Stars::new());
        let read = parse(&text).expect("the bundle is read");
        assert_eq!(
            read.settings.overlay.width, 900,
            "the panel's view is what travelled, not the stored file's"
        );
    }

    /// A bundle cut short or headed by something else changes **nothing**:
    /// the settings file and the star file are the same bytes afterwards.
    #[test]
    fn a_bundle_that_does_not_parse_changes_nothing() {
        let dir = scratch("refuses");
        let settings_path = dir.join("settings.tsv");
        let stars_path = dir.join("stars.tsv");
        let before = mine();
        settings_store::save(&settings_path, &before).expect("the stored file");
        let stars_before = starred();
        stars::save(&stars_path, &stars_before).expect("the star store");
        let settings_bytes = std::fs::read(&settings_path).unwrap();
        let stars_bytes = std::fs::read(&stars_path).unwrap();

        let whole = render(&before, &stars_before);
        let cut = &whole[..whole.len() - 12];
        let cases = [
            cut.to_string(),
            String::from("someone else's file\n"),
            format!("# rgy export v99\n{SECTION}settings\n"),
            format!("{HEADER}\n{SECTION}settings\nnot a settings file at all\n{SECTION}stars\n"),
            format!("{HEADER}\n{SECTION}settings\n{SECTION}stars\n# rgy stars v1\n"),
            String::new(),
        ];
        for text in cases {
            assert!(parse(&text).is_err(), "it must be refused: {text:?}");
            // The refusal is the whole of what happens: nothing is written.
            assert_eq!(std::fs::read(&settings_path).unwrap(), settings_bytes);
            assert_eq!(std::fs::read(&stars_path).unwrap(), stars_bytes);
        }
        // And the real import path refuses the same way.
        let bundle = dir.join("rgy-export.tsv");
        std::fs::write(&bundle, cut).expect("the cut bundle");
        let err = read(&bundle).expect_err("a cut bundle is not a bundle");
        assert!(err.contains("cut short"), "{err}");
        assert_eq!(std::fs::read(&settings_path).unwrap(), settings_bytes);
        assert_eq!(std::fs::read(&stars_path).unwrap(), stars_bytes);
    }

    /// The exported text is the documented shape: its own header, a
    /// settings section holding `settings.tsv` whole, and a stars section
    /// holding `stars.tsv` whole.
    #[test]
    fn the_exported_text_is_the_documented_shape() {
        let text = render(&Settings::default(), &starred());
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "# rgy export v1");
        assert!(lines[1].starts_with("# one file with the settings and the stars"));
        let settings_at = lines
            .iter()
            .position(|line| *line == "@@rgx settings")
            .expect("the settings section");
        let stars_at = lines
            .iter()
            .position(|line| *line == "@@rgx stars")
            .expect("the stars section");
        assert!(settings_at < stars_at, "settings first, then the stars");
        assert_eq!(
            &lines[settings_at + 1..stars_at],
            Settings::default().render().lines().collect::<Vec<_>>(),
            "the settings section is the settings file whole"
        );
        assert_eq!(
            &lines[stars_at + 1..],
            stars::render(&starred()).lines().collect::<Vec<_>>(),
            "and the stars section is the star file whole"
        );
        assert!(
            text.ends_with('\n'),
            "a bundle ends where its writer ended it"
        );
    }

    /// An import of a bundle with no star section leaves an empty star set,
    /// not the one that was there: an import replaces.
    #[test]
    fn an_import_with_no_stars_empties_the_star_set() {
        let dir = scratch("no-stars");
        let stars_path = dir.join("stars.tsv");
        let settings_path = dir.join("settings.tsv");
        stars::save(&stars_path, &starred()).expect("the star store");

        let text = format!("{HEADER}\n{SECTION}settings\n{}", mine().render());
        let bundle = parse(&text).expect("a bundle with one section is a bundle");
        assert!(bundle.stars.is_empty(), "no section is no star");
        apply(&bundle, &settings_path, &stars_path, &Overrides::default()).expect("applied");
        let after = stars::load(&stars_path).expect("the store is read");
        assert!(
            after.is_empty(),
            "the old stars are gone: {:?}",
            after.paths()
        );

        // And a section that is present but empty is the same answer: an
        // empty star store is a store that was never written to.
        let text = format!(
            "{HEADER}\n{SECTION}settings\n{}{SECTION}stars\n",
            mine().render()
        );
        assert!(parse(&text).expect("read").stars.is_empty());
    }

    /// A settings key the bundle does not carry goes back to the default:
    /// the section is a whole `settings.tsv`, and that is what it says.
    #[test]
    fn an_import_restores_the_default_for_a_key_the_bundle_does_not_carry() {
        let dir = scratch("default-restored");
        let settings_path = dir.join("settings.tsv");
        let stars_path = dir.join("stars.tsv");
        let mut on_disk = Settings::default();
        on_disk.overlay.rows = 20;
        settings_store::save(&settings_path, &on_disk).expect("the stored file");

        // The bundle names every key, so a key it carries as the default's
        // number puts the default back over whatever the store held.
        let bundle = Bundle {
            settings: Settings::default(),
            stars: Stars::new(),
            usage: None,
            queries: None,
            tabfilters: Vec::new(),
            path: String::new(),
        };
        apply(&bundle, &settings_path, &stars_path, &Overrides::default()).expect("applied");
        let after = settings_store::load(&settings_path).expect("the store is read");
        assert_eq!(
            after.overlay.rows,
            Settings::default().overlay.rows,
            "the row count is the default again"
        );
    }

    /// A `settings.json` beside the store keeps its keys: the import writes
    /// through `save_layered`, and the held layer is a file of its own.
    #[test]
    fn an_import_respects_the_held_layer() {
        let dir = scratch("held-import");
        let settings_path = dir.join("settings.tsv");
        let stars_path = dir.join("stars.tsv");
        std::fs::write(
            settings_store::json_path(&settings_path),
            "{\"overlay.width\": 900}",
        )
        .unwrap();
        let held = settings_store::load_layered(&settings_path).held;
        assert!(!held.is_empty());

        let bundle = Bundle {
            settings: mine(),
            stars: Stars::new(),
            usage: None,
            queries: None,
            tabfilters: Vec::new(),
            path: String::new(),
        };
        // S3: the import succeeds (both stores written). The key was held at
        // load, so it is kept silently and the caveat is empty — not an Err
        // claiming nothing was written.
        let caveat = apply(&bundle, &settings_path, &stars_path, &held).expect("applied");
        assert!(caveat.is_empty(), "{caveat}");
        let stored = settings_store::load(&settings_path).expect("the store is read");
        assert_eq!(
            stored.overlay.width,
            Settings::default().overlay.width,
            "the stored value is not the held one baked in"
        );
        assert_eq!(
            settings_store::load_layered(&settings_path)
                .settings
                .overlay
                .width,
            900,
            "and the file still holds the width it holds"
        );
    }

    /// S3: a `settings.json` key gained **after** the panel loaded is kept
    /// in the file and named in the caveat — the import still succeeds and
    /// the stores are written, not an Err claiming nothing was written.
    #[test]
    fn an_import_with_a_late_json_key_writes_and_names_it() {
        let dir = scratch("late-json-import");
        let settings_path = dir.join("settings.tsv");
        let stars_path = dir.join("stars.tsv");
        settings_store::save(&settings_path, &Settings::default()).expect("the store");
        // The panel loads with no held keys...
        let held = settings_store::load_layered(&settings_path).held;
        assert!(held.is_empty());
        // ...and the file gains a key afterwards.
        std::fs::write(
            settings_store::json_path(&settings_path),
            "{\"overlay.width\": 900}",
        )
        .unwrap();

        let bundle = Bundle {
            settings: mine(),
            stars: Stars::new(),
            usage: None,
            queries: None,
            tabfilters: Vec::new(),
            path: String::new(),
        };
        let caveat = apply(&bundle, &settings_path, &stars_path, &held).expect("applied");
        assert!(caveat.contains("overlay.width"), "{caveat}");
        // The store WAS written: a key the JSON does not hold took the
        // bundle's value (nord), while the held key kept its stored one.
        let stored = settings_store::load(&settings_path).expect("the store is read");
        assert_eq!(
            stored.overlay.palette.template,
            mine().overlay.palette.template
        );
        assert_eq!(stored.overlay.width, Settings::default().overlay.width);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// S6: a v2 bundle carries the usage history and the remembered queries,
    /// and an import writes them beside the settings file.
    #[test]
    fn a_v2_bundle_carries_the_usage_and_the_queries() {
        let mut usage = History::new();
        usage.record("C:/notes.txt", 100);
        let queries = Queries::load(["report_2026"]);
        let text = render_full(&mine(), &Stars::new(), Some(&usage), Some(&queries));
        assert!(text.starts_with(HEADER_V2), "a v2 header");
        let bundle = parse(&text).expect("a v2 bundle");
        assert_eq!(bundle.usage.as_ref().map(|u| u.len()), Some(1));
        assert_eq!(bundle.queries.as_ref().map(|q| q.len()), Some(1));

        let dir = scratch("v2-import");
        let settings_path = dir.join("settings.tsv");
        let stars_path = dir.join("stars.tsv");
        apply(&bundle, &settings_path, &stars_path, &Overrides::default()).expect("applied");
        assert_eq!(
            mru::load(&dir.join("usage.tsv"))
                .expect("usage written")
                .len(),
            1
        );
        assert_eq!(
            queries::load(&dir.join("queries.tsv"))
                .expect("queries written")
                .len(),
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// S6: a v1 bundle still reads, and carries neither extra store — an
    /// import leaves the machine's own history and queries alone.
    #[test]
    fn a_v1_bundle_carries_neither_extra_store() {
        let text = render(&mine(), &Stars::new());
        assert!(text.starts_with(HEADER), "a v1 header");
        let bundle = parse(&text).expect("a v1 bundle");
        assert!(bundle.usage.is_none() && bundle.queries.is_none());
        assert!(bundle.tabfilters.is_empty());
    }

    #[test]
    fn a_v3_bundle_roundtrips_tabfilters_and_profiles_and_rejects_traversal() {
        let presets = vec![
            ExportedTabFilter {
                rel_path: String::from("pdfs.tabfilter"),
                body: String::from("# rgy tabfilter v1\nlabel\tPDFs\nfilters\text:pdf\n"),
            },
            ExportedTabFilter {
                rel_path: String::from("profiles/work.tabpack"),
                body: String::from(
                    "# rgy tabfilter v2\nprofile\tWork\n@@tab\nlabel\tCode\nfilters\text:rs\n",
                ),
            },
        ];
        let text = render_full_with_tabfilters(&mine(), &Stars::new(), None, None, &presets);
        assert!(text.starts_with(HEADER_V3), "a v3 header");
        let bundle = parse(&text).expect("v3 bundle parses");
        assert_eq!(bundle.tabfilters.len(), 2);

        let dir = scratch("v3-import");
        let settings_path = dir.join("settings.tsv");
        let stars_path = dir.join("stars.tsv");
        apply(&bundle, &settings_path, &stars_path, &Overrides::default()).expect("applied");
        assert!(dir.join("tabfilters/pdfs.tabfilter").is_file());
        assert!(dir.join("tabfilters/profiles/work.tabpack").is_file());

        let evil = format!(
            "{HEADER_V3}\n{SECTION}{SETTINGS}\n{s}{SECTION}{STARS}\n{st}{SECTION}{TABFILTERS}\n@@tabfilter ../escape.tabfilter\n# rgy tabfilter v1\nlabel\tx\n",
            s = mine().render(),
            st = stars::render(&Stars::new()),
        );
        assert!(parse(&evil).is_err(), "path traversal must be rejected");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
