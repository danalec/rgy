// SPDX-License-Identifier: AGPL-3.0-only

//! Export/import bundle (`rgy-export.tsv`): line-delimited `@@rgx <section>`

use std::path::{Path, PathBuf};

use rgy_launcher::Overrides;
use rgy_launcher::queries::Queries;
use rgy_launcher::settings::Settings;
use rgy_launcher::stars::Stars;
use rgy_launcher::usage::History;

use crate::settings_store;
use crate::stars;
use crate::{mru, queries, tabfilter_store};

pub const HEADER: &str = "# rgy export v1";
/// v2 adds `usage` and `queries` sections (v1 bundles remain readable).
pub const HEADER_V2: &str = "# rgy export v2";
/// v3 adds `tabfilters/` presets and profiles (`@@rgx tabfilters`).
pub const HEADER_V3: &str = "# rgy export v3";

const HEADER_NOTE: &str =
    "# one file with the settings and the stars; each section holds the store it names, whole";
const SECTION: &str = "@@rgx ";
const SETTINGS: &str = "settings";
const STARS: &str = "stars";
const USAGE: &str = "usage";
const QUERIES: &str = "queries";
const TABFILTERS: &str = "tabfilters";
const TABFILTER_ITEM: &str = "@@tabfilter ";

/// One saved `.tabfilter` / `.tabpack` file carried inside a v3 [`Bundle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedTabFilter {
    pub rel_path: String,
    pub body: String,
}

const BUNDLE_NAME: &str = "rgy-export.tsv";

/// Fully validated bundle produced only by [`parse`].
#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    pub settings: Settings,
    pub stars: Stars,
    pub usage: Option<History>,
    pub queries: Option<Queries>,
    pub tabfilters: Vec<ExportedTabFilter>,
    pub path: String,
}

/// Default bundle path (`rgy-export.tsv` beside `settings.tsv`), or `None` if no cache dir.
pub fn bundle_path() -> Option<PathBuf> {
    let store = settings_store::store_path()?;
    Some(store.with_file_name(BUNDLE_NAME))
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn render(settings: &Settings, stars: &Stars) -> String {
    render_full(settings, stars, None, None)
}

/// Renders v1 if `usage` and `queries` are both `None`, else v2.
pub fn render_full(
    settings: &Settings,
    stars: &Stars,
    usage: Option<&History>,
    queries: Option<&Queries>,
) -> String {
    render_full_with_tabfilters(settings, stars, usage, queries, &[])
}

/// The bundle text over settings, stars, optional usage/queries (v2), and optional `.tabfilter` / `.tabpack` preset files (v3).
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

fn push_section(out: &mut String, name: &str, body: &str) {
    out.push_str(SECTION);
    out.push_str(name);
    out.push('\n');
    out.push_str(body);
    if !body.is_empty() && !body.ends_with('\n') {
        out.push('\n');
    }
}

/// Validate and parse a complete bundle before any store is written.
pub fn parse(text: &str) -> Result<Bundle, String> {
    let Some(first) = text.lines().next() else {
        return Err(String::from("the file is empty: it is not a bundle"));
    };
    let first = first.trim_end_matches('\r');
    if first != HEADER && first != HEADER_V2 && first != HEADER_V3 {
        return Err(unknown_header(first));
    }
    // Require trailing newline to reject truncated downloads.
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
    // Require explicit header because `Settings::parse("")` returns defaults.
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
        None => Stars::new(),
    };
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

fn unknown_header(first: &str) -> String {
    let shown: String = first.chars().take(60).collect();
    format!("the file is not a settings bundle: its first line is `{shown}`")
}

/// Atomically write a bundle to `path`, including readable v2/v3 stores when present.
pub fn write(path: &Path, settings: &Settings, stars: &Stars) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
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

pub fn read(path: &Path) -> Result<Bundle, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("the bundle could not be read: {err}"))?;
    let mut bundle = parse(&text)?;
    bundle.path = path.to_string_lossy().into_owned();
    Ok(bundle)
}

/// Replace local stores from `bundle`, preserving `settings.json` keys via `save_layered`.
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

    fn starred() -> Stars {
        let mut stars = Stars::new();
        stars.add("C:/a/notes.txt");
        stars.add("C:/a/two\nlines.txt");
        stars.add("C:/a/a\tb.txt");
        stars
    }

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

        let back = settings_store::load_layered(&fresh.join("settings.tsv"));
        assert_eq!(back.settings, settings, "the settings came back whole");
        let stars_back = stars::load(&fresh.join("stars.tsv")).expect("the stars are read");
        assert_eq!(stars_back.paths(), stars.paths(), "and so did the stars");
        assert!(stars_back.contains("C:/a/two\nlines.txt"));
        assert!(stars_back.contains("C:/a/a\tb.txt"));
    }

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
            assert_eq!(std::fs::read(&settings_path).unwrap(), settings_bytes);
            assert_eq!(std::fs::read(&stars_path).unwrap(), stars_bytes);
        }
        let bundle = dir.join("rgy-export.tsv");
        std::fs::write(&bundle, cut).expect("the cut bundle");
        let err = read(&bundle).expect_err("a cut bundle is not a bundle");
        assert!(err.contains("cut short"), "{err}");
        assert_eq!(std::fs::read(&settings_path).unwrap(), settings_bytes);
        assert_eq!(std::fs::read(&stars_path).unwrap(), stars_bytes);
    }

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

        let text = format!(
            "{HEADER}\n{SECTION}settings\n{}{SECTION}stars\n",
            mine().render()
        );
        assert!(parse(&text).expect("read").stars.is_empty());
    }

    #[test]
    fn an_import_restores_the_default_for_a_key_the_bundle_does_not_carry() {
        let dir = scratch("default-restored");
        let settings_path = dir.join("settings.tsv");
        let stars_path = dir.join("stars.tsv");
        let mut on_disk = Settings::default();
        on_disk.overlay.rows = 20;
        settings_store::save(&settings_path, &on_disk).expect("the stored file");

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

    #[test]
    fn an_import_with_a_late_json_key_writes_and_names_it() {
        let dir = scratch("late-json-import");
        let settings_path = dir.join("settings.tsv");
        let stars_path = dir.join("stars.tsv");
        settings_store::save(&settings_path, &Settings::default()).expect("the store");
        let held = settings_store::load_layered(&settings_path).held;
        assert!(held.is_empty());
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
        let stored = settings_store::load(&settings_path).expect("the store is read");
        assert_eq!(
            stored.overlay.palette.template,
            mine().overlay.palette.template
        );
        assert_eq!(stored.overlay.width, Settings::default().overlay.width);
        let _ = std::fs::remove_dir_all(&dir);
    }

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
