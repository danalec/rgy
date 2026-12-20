// SPDX-License-Identifier: Apache-2.0

//! Host I/O, local preset library, native file dialogs, and per-user OS file
//! association helpers for `.tabfilter` files.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use rgy_launcher::newtab::SavedPreset;
use rgy_launcher::tabfilter::{
    KnownDirs, MAX_FILE_BYTES, ParsedTabEntry, ParsedTabFilter, ParsedTabPack, TABFILTER_EXT,
    TABPACK_EXT, TabMeta, expand_portable_filters, has_tabfilter_ext, has_tabfilter_or_pack_ext,
    make_filters_portable, parse_many_with_fallback_label, render_tabs_pack, render_with_meta,
    slugify_tab_name,
};
use rgy_launcher::tabs::Tab;
use rgy_launcher::text::{self, Lang};

use crate::settings_store;

/// Saved library preset item for `/import-tab`, `Ctrl+N`, and `/tab-profile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedPresetItem {
    /// Tab configuration (with portable variables expanded for the local machine).
    pub tab: Tab,
    /// Optional metadata (`description`, `author`, `tags`).
    pub meta: TabMeta,
    /// Path on disk inside `tabfilters/`.
    pub path: PathBuf,
    /// Number of tabs inside this file (`1` for `.tabfilter`, `>=1` for `.tabpack`).
    pub entry_count: usize,
    /// Optional profile name if `.tabpack` defines one.
    pub profile_name: Option<String>,
}

/// Named tab profile saved under `tabfilters/profiles/<slug>.tabpack`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabProfileItem {
    /// Display name of the profile.
    pub name: String,
    /// Number of tabs contained in this profile.
    pub count: usize,
    /// Short preview of tab labels (`All · PDFs · Code`).
    pub preview: String,
    /// Backing `.tabpack` path inside `tabfilters/profiles/`.
    pub path: PathBuf,
}

/// Project-scoped preset discovered under `<root>/.rgy/tabs/*.tabfilter|*.tabpack`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTabItem {
    /// Parsed primary tab (or first tab for packs), expanded for this machine.
    pub tab: Tab,
    /// Optional metadata from the file.
    pub meta: TabMeta,
    /// Number of tabs contained in this preset file (`>1` for `.tabpack` packs).
    pub entry_count: usize,
    /// Short workspace label (the project folder name).
    pub project_name: String,
    /// Backing file path on disk.
    pub path: PathBuf,
}

/// Directory storing local copies of exported/imported `.tabfilter` presets.
///
/// Override via `RGY_TABFILTERS_DIR`; otherwise `<cache_dir>/rgy/tabfilters`
/// right beside `settings.tsv`.
pub fn tabfilters_dir() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("RGY_TABFILTERS_DIR")
        && !custom.trim().is_empty()
    {
        return Some(PathBuf::from(custom));
    }
    let settings = settings_store::store_path()?;
    Some(settings.parent()?.join("tabfilters"))
}

/// Subdirectory storing named multi-tab workstation profiles (`*.tabpack`).
pub fn profiles_dir() -> Option<PathBuf> {
    Some(tabfilters_dir()?.join("profiles"))
}

/// Resolve standard user folders (`$HOME`, `$DOCUMENTS`, `$DOWNLOADS`, `$DESKTOP`)
/// for portable `in:` / `dir:` path substitution across machines.
pub fn known_dirs() -> KnownDirs {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let xdg_dirs = parse_xdg_user_dirs(home.as_deref());
    let env_dir = |var: &str, xdg_key: &str, fallback_sub: &str| -> Option<String> {
        if let Ok(v) = std::env::var(var)
            && !v.trim().is_empty()
        {
            return Some(v);
        }
        if let Some(v) = xdg_dirs.get(xdg_key) {
            return Some(v.clone());
        }
        home.as_ref().map(|h| {
            PathBuf::from(h)
                .join(fallback_sub)
                .to_string_lossy()
                .into_owned()
        })
    };

    KnownDirs {
        documents: env_dir("XDG_DOCUMENTS_DIR", "XDG_DOCUMENTS_DIR", "Documents"),
        downloads: env_dir("XDG_DOWNLOAD_DIR", "XDG_DOWNLOAD_DIR", "Downloads"),
        desktop: env_dir("XDG_DESKTOP_DIR", "XDG_DESKTOP_DIR", "Desktop"),
        home,
    }
}

fn parse_xdg_user_dirs(home: Option<&str>) -> std::collections::BTreeMap<String, String> {
    let mut map = std::collections::BTreeMap::new();
    let cfg_path = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| PathBuf::from(h).join(".config")))
        .map(|p| p.join("user-dirs.dirs"));
    let Some(path) = cfg_path else {
        return map;
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return map;
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, raw_val)) = trimmed.split_once('=') else {
            continue;
        };
        let mut val = raw_val.trim().trim_matches('"').to_string();
        if let Some(h) = home {
            if let Some(rest) = val.strip_prefix("$HOME/") {
                val = PathBuf::from(h).join(rest).to_string_lossy().into_owned();
            } else if val == "$HOME" {
                val = h.to_string();
            }
        }
        if !val.is_empty() && !val.starts_with('$') {
            map.insert(key.trim().to_string(), val);
        }
    }
    map
}

/// Resolve a user-typed name or path to a `.tabfilter` or `.tabpack` target path.
pub fn resolve_target(raw: &str, for_export: bool) -> Result<PathBuf, String> {
    resolve_target_with_ext(raw, for_export, TABFILTER_EXT)
}

/// Resolve a user-typed name or path using `default_ext` when omitted.
pub fn resolve_target_with_ext(
    raw: &str,
    for_export: bool,
    default_ext: &str,
) -> Result<PathBuf, String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err(String::from("empty tabfilter path"));
    }
    let has_sep = trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains(':');
    let mut path = if has_sep {
        PathBuf::from(trimmed)
    } else {
        let dir =
            tabfilters_dir().ok_or_else(|| String::from("no cache directory for tabfilters"))?;
        let candidate = PathBuf::from(trimmed);
        if candidate.extension().is_some() {
            dir.join(candidate)
        } else {
            dir.join(format!("{}.{default_ext}", slugify_tab_name(trimmed)))
        }
    };
    let has_default_ext = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        e.eq_ignore_ascii_case(TABFILTER_EXT) || e.eq_ignore_ascii_case(TABPACK_EXT)
    });
    if for_export && !has_default_ext {
        let mut s = path.into_os_string();
        s.push(format!(".{default_ext}"));
        path = PathBuf::from(s);
    } else if !for_export && !path.exists() && !has_default_ext {
        for ext in [default_ext, TABFILTER_EXT, TABPACK_EXT] {
            let mut s = path.clone().into_os_string();
            s.push(format!(".{ext}"));
            let with_ext = PathBuf::from(s);
            if with_ext.exists() {
                path = with_ext;
                break;
            }
        }
    }
    Ok(path)
}

fn portable_tab_copy(tab: &Tab, dirs: &KnownDirs) -> Tab {
    let mut out = tab.clone();
    out.filters = make_filters_portable(&tab.filters, dirs);
    out
}

/// Expand `$DOCUMENTS` / `$DOWNLOADS` / `$DESKTOP` / `$HOME`, check folder existence,
/// and attach non-blocking filter syntax warnings onto `entry`.
pub fn prepare_entry_for_import(entry: &mut ParsedTabEntry, lang: Lang) {
    let dirs = known_dirs();
    let expanded = expand_portable_filters(&entry.tab.filters, &dirs);
    entry.tab.filters = expanded.filters;
    for var in expanded.unresolved_vars {
        entry
            .warnings
            .push(text::tabfilter_missing_dir_warning(lang, &var));
    }
    for dir in expanded.dirs {
        if !Path::new(&dir).exists() {
            entry
                .warnings
                .push(text::tabfilter_missing_dir_warning(lang, &dir));
        }
    }
    if let Some(syntax_warn) = rgy_launcher::filter_warning_text(&entry.tab.filters, lang)
        && !entry.warnings.iter().any(|w| w == &syntax_warn)
    {
        entry.warnings.push(syntax_warn);
    }
}

/// Export `tab` (with optional metadata and portable user folders) atomically as `.tabfilter`.
pub fn export_tab_entry(dest: &Path, tab: &Tab, meta: &TabMeta) -> Result<PathBuf, String> {
    let mut target = dest.to_path_buf();
    if target.extension().is_none() {
        target.set_extension(TABFILTER_EXT);
    }
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("cannot create directory: {e}"))?;
    }
    let portable = portable_tab_copy(tab, &known_dirs());
    let body = render_with_meta(&portable, meta);
    settings_store::write_atomic(&target, &body).map_err(|e| format!("write failed: {e}"))?;
    Ok(target)
}

/// Export `tab` to `dest` atomically, appending `.tabfilter` if `dest` has no extension.
pub fn export_tab(dest: &Path, tab: &Tab) -> Result<PathBuf, String> {
    export_tab_entry(dest, tab, &TabMeta::default())
}

/// Export multiple tabs atomically as a v2 `.tabpack` bundle with portable user paths.
pub fn export_all_tabs(
    dest: &Path,
    tabs: &[Tab],
    profile_name: Option<&str>,
) -> Result<PathBuf, String> {
    if tabs.is_empty() {
        return Err(String::from("no tabs to export"));
    }
    let mut target = dest.to_path_buf();
    if target.extension().is_none() {
        target.set_extension(TABPACK_EXT);
    }
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("cannot create directory: {e}"))?;
    }
    let dirs = known_dirs();
    let portable_tabs: Vec<Tab> = tabs.iter().map(|t| portable_tab_copy(t, &dirs)).collect();
    let body = render_tabs_pack(&portable_tabs, profile_name);
    settings_store::write_atomic(&target, &body).map_err(|e| format!("write failed: {e}"))?;
    Ok(target)
}

/// Read and parse a single-tab or multi-tab `.tabfilter`/`.tabpack` file from disk,
/// enforcing [`MAX_FILE_BYTES`] and expanding portable path variables.
pub fn read_tabfilter_pack(path: &Path, lang: Lang) -> Result<ParsedTabPack, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("cannot read file: {e}"))?;
    if !meta.is_file() {
        return Err(String::from("target path is not a regular file"));
    }
    if meta.len() > MAX_FILE_BYTES as u64 {
        return Err(format!("file exceeds {} KiB limit", MAX_FILE_BYTES / 1024));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("read failed: {e}"))?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Tab");
    let mut pack = parse_many_with_fallback_label(&text, stem)?;
    for entry in &mut pack.tabs {
        prepare_entry_for_import(entry, lang);
    }
    Ok(pack)
}

/// Read and parse a single-tab `.tabfilter` file from disk, enforcing [`MAX_FILE_BYTES`].
pub fn read_tabfilter(path: &Path) -> Result<ParsedTabFilter, String> {
    let mut pack = read_tabfilter_pack(path, Lang::English)?;
    if pack.tabs.len() > 1 {
        return Err(String::from(
            "file contains multiple tabs (.tabpack); use multi-tab import",
        ));
    }
    let mut entry = pack.tabs.remove(0);
    let mut warnings = pack.warnings;
    warnings.append(&mut entry.warnings);
    Ok(ParsedTabFilter {
        tab: entry.tab,
        meta: entry.meta,
        warnings,
    })
}

/// Save a sanitized copy of an imported preset into [`tabfilters_dir`] so it stays
/// reusable in `Ctrl+N` and `/import-tab` even if the external file moves or is deleted.
pub fn archive_entry(src: Option<&Path>, tab: &Tab, meta: &TabMeta) -> Option<PathBuf> {
    let dir = tabfilters_dir()?;
    let slug = slugify_tab_name(&tab.label);
    let dest = dir.join(format!("{slug}.{TABFILTER_EXT}"));
    if let Some(s) = src
        && dest == s
    {
        return Some(dest);
    }
    let _ = std::fs::create_dir_all(&dir);
    let portable = portable_tab_copy(tab, &known_dirs());
    let body = render_with_meta(&portable, meta);
    settings_store::write_atomic(&dest, &body).ok()?;
    Some(dest)
}

/// Delete a preset file inside [`tabfilters_dir`], refusing paths outside the library folder.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn delete_saved(path: &Path) -> Result<(), String> {
    let dir = tabfilters_dir().ok_or_else(|| String::from("no cache directory for tabfilters"))?;
    let canon_dir =
        std::fs::canonicalize(&dir).map_err(|e| format!("cannot access library directory: {e}"))?;
    let canon_file =
        std::fs::canonicalize(path).map_err(|e| format!("cannot access preset file: {e}"))?;
    if !canon_file.starts_with(&canon_dir) || !canon_file.is_file() {
        return Err(String::from(
            "refusing to delete file outside tabfilters library",
        ));
    }
    std::fs::remove_file(&canon_file).map_err(|e| format!("delete failed: {e}"))
}

/// List valid `.tabfilter` and `.tabpack` library entries in [`tabfilters_dir`], sorted by label.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn list_saved_items(lang: Lang) -> Vec<SavedPresetItem> {
    let Some(dir) = tabfilters_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let path_str = path.to_string_lossy();
        if !has_tabfilter_or_pack_ext(&path_str) {
            continue;
        }
        if let Ok(mut pack) = read_tabfilter_pack(&path, lang)
            && !pack.tabs.is_empty()
        {
            let count = pack.tabs.len();
            let first = pack.tabs.remove(0);
            let mut tab = first.tab;
            if let Some(pname) = &pack.profile_name
                && count > 1
            {
                tab.label = pname.clone();
            }
            out.push(SavedPresetItem {
                tab,
                meta: first.meta,
                path,
                entry_count: count,
                profile_name: pack.profile_name,
            });
        }
    }
    out.sort_by_key(|item| item.tab.label.to_lowercase());
    out
}

/// List single-tab presets from [`tabfilters_dir`] formatted for [`rgy_launcher::NewTab`] suggestions.
pub fn list_saved_for_newtab() -> Vec<SavedPreset> {
    let Some(dir) = tabfilters_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let path_str = path.to_string_lossy();
        if !has_tabfilter_ext(&path_str) {
            continue;
        }
        if let Ok(parsed) = read_tabfilter(&path) {
            out.push(SavedPreset {
                tab: parsed.tab,
                description: parsed.meta.description,
            });
        }
    }
    out.sort_by_key(|p| p.tab.label.to_lowercase());
    out
}

/// Legacy tuple helper returning `(label, filters, path)` from [`tabfilters_dir`].
#[allow(dead_code)]
pub fn list_saved() -> Vec<(String, String, PathBuf)> {
    list_saved_items(Lang::English)
        .into_iter()
        .map(|item| (item.tab.label, item.tab.filters, item.path))
        .collect()
}

/// Collect all `.tabfilter` and `.tabpack` files directly inside `dir`, sorted by name.
pub fn collect_tabs_from_dir(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("cannot read directory `{}`: {e}", dir.display()))?;
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && has_tabfilter_or_pack_ext(&p.to_string_lossy()))
        .collect();
    files.sort();
    Ok(files)
}

/// Save `tabs` as a named profile under `tabfilters/profiles/<slug>.tabpack`.
pub fn save_profile(name: &str, tabs: &[Tab]) -> Result<(PathBuf, usize), String> {
    let clean = name.trim();
    if clean.is_empty() {
        return Err(String::from("empty profile name"));
    }
    if tabs.is_empty() {
        return Err(String::from("no tabs to save"));
    }
    let dir = profiles_dir().ok_or_else(|| String::from("no cache directory for tabfilters"))?;
    let dest = dir.join(format!("{}.{TABPACK_EXT}", slugify_tab_name(clean)));
    let written = export_all_tabs(&dest, tabs, Some(clean))?;
    Ok((written, tabs.len()))
}

/// List saved tab profiles from `tabfilters/profiles/`, sorted alphabetically.
pub fn list_profiles(lang: Lang) -> Vec<TabProfileItem> {
    let Some(dir) = profiles_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || !has_tabfilter_or_pack_ext(&path.to_string_lossy()) {
            continue;
        }
        if let Ok(pack) = read_tabfilter_pack(&path, lang)
            && !pack.tabs.is_empty()
        {
            let name = pack.profile_name.unwrap_or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Profile")
                    .to_string()
            });
            let preview: String = pack
                .tabs
                .iter()
                .take(4)
                .map(|e| e.tab.label.as_str())
                .collect::<Vec<_>>()
                .join(" · ");
            out.push(TabProfileItem {
                name,
                count: pack.tabs.len(),
                preview,
                path,
            });
        }
    }
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

/// Load a named profile either by path inside `profiles/` or matching profile name / slug.
pub fn load_profile(name_or_path: &str, lang: Lang) -> Result<ParsedTabPack, String> {
    let candidate = Path::new(name_or_path);
    if candidate.is_file() {
        return read_tabfilter_pack(candidate, lang);
    }
    let needle = name_or_path.trim();
    if needle.is_empty() {
        return Err(String::from("empty profile name"));
    }
    let slug = slugify_tab_name(needle);
    for profile in list_profiles(lang) {
        if profile.name.eq_ignore_ascii_case(needle)
            || slugify_tab_name(&profile.name) == slug
            || profile
                .path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(needle) || s == slug)
        {
            return read_tabfilter_pack(&profile.path, lang);
        }
    }
    Err(format!("profile not found: `{name_or_path}`"))
}

/// Discover per-repository / folder `.rgy/tabs/*.tabfilter` & `.tabpack` presets across
/// `candidate_dirs` and their ancestors, deduplicated by canonical path.
pub fn discover_project_tabs(candidate_dirs: &[PathBuf], lang: Lang) -> Vec<ProjectTabItem> {
    let mut visited_tabs_dirs = std::collections::BTreeSet::new();
    let mut items = Vec::new();
    for seed in candidate_dirs {
        let start = if seed.is_file() {
            seed.parent().unwrap_or(seed)
        } else {
            seed.as_path()
        };
        for ancestor in start.ancestors().take(8) {
            let tabs_dir = ancestor.join(".rgy").join("tabs");
            if !tabs_dir.is_dir() {
                continue;
            }
            let key = std::fs::canonicalize(&tabs_dir).unwrap_or_else(|_| tabs_dir.clone());
            if !visited_tabs_dirs.insert(key) {
                continue;
            }
            let project_name = ancestor
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("workspace")
                .to_string();
            if let Ok(files) = collect_tabs_from_dir(&tabs_dir) {
                for file in files {
                    if let Ok(mut pack) = read_tabfilter_pack(&file, lang)
                        && !pack.tabs.is_empty()
                    {
                        let count = pack.tabs.len();
                        let first = pack.tabs.remove(0);
                        items.push(ProjectTabItem {
                            tab: first.tab,
                            meta: first.meta,
                            entry_count: count,
                            project_name: project_name.clone(),
                            path: file,
                        });
                    }
                }
            }
        }
    }
    items.sort_by(|a, b| {
        a.project_name
            .to_lowercase()
            .cmp(&b.project_name.to_lowercase())
            .then_with(|| a.tab.label.to_lowercase().cmp(&b.tab.label.to_lowercase()))
    });
    items
}

/// Export `tab` into `<project_root>/.rgy/tabs/<slug>.tabfilter`.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn export_project_tab(project_root: &Path, tab: &Tab) -> Result<PathBuf, String> {
    let dir = project_root.join(".rgy").join("tabs");
    let slug = slugify_tab_name(&tab.label);
    export_tab(&dir.join(format!("{slug}.{TABFILTER_EXT}")), tab)
}

/// Open a native Save File dialog filtered to `*.tabfilter`.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn pick_export_path(
    hwnd: *mut c_void,
    initial_dir: Option<&Path>,
    default_name: Option<&str>,
    title: &str,
) -> Option<PathBuf> {
    native::pick_dialog(hwnd, initial_dir, default_name, title, true, false)
}

/// Open a native Save File dialog filtered to `*.tabpack` for multi-tab packs.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn pick_export_pack_path(
    hwnd: *mut c_void,
    initial_dir: Option<&Path>,
    default_name: Option<&str>,
    title: &str,
) -> Option<PathBuf> {
    native::pick_dialog(hwnd, initial_dir, default_name, title, true, true)
}

/// Open a native Open File dialog allowing multi-select of `.tabfilter`/`.tabpack` files.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn pick_import_paths(
    hwnd: *mut c_void,
    initial_dir: Option<&Path>,
    title: &str,
) -> Vec<PathBuf> {
    native::pick_dialog_many(hwnd, initial_dir, title)
}

/// Register per-user OS file association for `.tabfilter` pointing to this `rgxy` binary.
pub fn register_file_assoc(exe: &Path) -> Result<String, String> {
    assoc::register(exe)
}

/// Remove per-user OS file association for `.tabfilter`.
pub fn unregister_file_assoc() -> Result<String, String> {
    assoc::unregister()
}

#[cfg(windows)]
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod native {
    use std::ffi::c_void;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    const OFN_OVERWRITEPROMPT: u32 = 0x0000_0002;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
    const OFN_ALLOWMULTISELECT: u32 = 0x0000_0200;
    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
    const OFN_EXPLORER: u32 = 0x0008_0000;

    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: *mut c_void,
        h_instance: *mut c_void,
        lpstr_filter: *const u16,
        lpstr_custom_filter: *mut u16,
        n_max_cust_filter: u32,
        n_filter_index: u32,
        lpstr_file: *mut u16,
        n_max_file: u32,
        lpstr_file_title: *mut u16,
        n_max_file_title: u32,
        lpstr_initial_dir: *const u16,
        lpstr_title: *const u16,
        flags: u32,
        n_file_offset: u16,
        n_file_extension: u16,
        lpstr_def_ext: *const u16,
        l_cust_data: isize,
        lpfn_hook: *const c_void,
        lp_template_name: *const u16,
        pv_reserved: *mut c_void,
        dw_reserved: u32,
        flags_ex: u32,
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetOpenFileNameW(lpofn: *mut OpenFileNameW) -> i32;
        fn GetSaveFileNameW(lpofn: *mut OpenFileNameW) -> i32;
    }

    fn to_wide_z(s: &str) -> Vec<u16> {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        v
    }

    fn path_to_wide_z(p: &Path) -> Vec<u16> {
        let mut v: Vec<u16> = p.as_os_str().encode_wide().collect();
        v.push(0);
        v
    }

    pub fn pick_dialog(
        hwnd: *mut c_void,
        initial_dir: Option<&Path>,
        default_name: Option<&str>,
        title: &str,
        is_save: bool,
        is_pack: bool,
    ) -> Option<PathBuf> {
        let mut paths = pick_dialog_inner(
            hwnd,
            initial_dir,
            default_name,
            title,
            is_save,
            is_pack,
            false,
        );
        paths.drain(..).next()
    }

    pub fn pick_dialog_many(
        hwnd: *mut c_void,
        initial_dir: Option<&Path>,
        title: &str,
    ) -> Vec<PathBuf> {
        pick_dialog_inner(hwnd, initial_dir, None, title, false, false, true)
    }

    fn pick_dialog_inner(
        hwnd: *mut c_void,
        initial_dir: Option<&Path>,
        default_name: Option<&str>,
        title: &str,
        is_save: bool,
        is_pack: bool,
        multi: bool,
    ) -> Vec<PathBuf> {
        if let Some(dir) = initial_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        let filter_str = if is_save && is_pack {
            "rgy Tab Preset Pack (*.tabpack)\0*.tabpack\0All Files (*.*)\0*.*\0\0"
        } else if is_save {
            "rgy Tab Filter (*.tabfilter)\0*.tabfilter\0All Files (*.*)\0*.*\0\0"
        } else {
            "rgy Tab Presets (*.tabfilter;*.tabpack)\0*.tabfilter;*.tabpack\0All Files (*.*)\0*.*\0\0"
        };
        let filter: Vec<u16> = filter_str.encode_utf16().collect();
        let def_ext = to_wide_z(if is_save && is_pack {
            "tabpack"
        } else {
            "tabfilter"
        });
        let title_w = to_wide_z(title);
        let init_dir_w = initial_dir.map(path_to_wide_z);

        let mut file_buf = vec![0u16; if multi { 32768 } else { 4096 }];
        if let Some(name) = default_name {
            let cap = file_buf.len() - 1;
            for (dst, src) in file_buf[..cap].iter_mut().zip(name.encode_utf16()) {
                *dst = src;
            }
        }

        let mut flags = if is_save {
            OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT
        } else {
            OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST
        };
        if multi && !is_save {
            flags |= OFN_ALLOWMULTISELECT;
        }

        let mut ofn = OpenFileNameW {
            l_struct_size: core::mem::size_of::<OpenFileNameW>() as u32,
            hwnd_owner: hwnd,
            h_instance: core::ptr::null_mut(),
            lpstr_filter: filter.as_ptr(),
            lpstr_custom_filter: core::ptr::null_mut(),
            n_max_cust_filter: 0,
            n_filter_index: 1,
            lpstr_file: file_buf.as_mut_ptr(),
            n_max_file: file_buf.len() as u32,
            lpstr_file_title: core::ptr::null_mut(),
            n_max_file_title: 0,
            lpstr_initial_dir: init_dir_w
                .as_ref()
                .map_or(core::ptr::null(), |v| v.as_ptr()),
            lpstr_title: title_w.as_ptr(),
            flags,
            n_file_offset: 0,
            n_file_extension: 0,
            lpstr_def_ext: def_ext.as_ptr(),
            l_cust_data: 0,
            lpfn_hook: core::ptr::null(),
            lp_template_name: core::ptr::null(),
            pv_reserved: core::ptr::null_mut(),
            dw_reserved: 0,
            flags_ex: 0,
        };

        // SAFETY: `ofn` points to valid NUL-terminated UTF-16 buffers that outlive the call.
        let ok = unsafe {
            if is_save {
                GetSaveFileNameW(&mut ofn)
            } else {
                GetOpenFileNameW(&mut ofn)
            }
        };
        if ok == 0 {
            return Vec::new();
        }
        let first_end = file_buf.iter().position(|&c| c == 0).unwrap_or(0);
        if first_end == 0 {
            return Vec::new();
        }
        if !multi || file_buf.get(first_end + 1).copied().unwrap_or(0) == 0 {
            return vec![PathBuf::from(std::ffi::OsString::from_wide(
                &file_buf[..first_end],
            ))];
        }
        let dir = PathBuf::from(std::ffi::OsString::from_wide(&file_buf[..first_end]));
        let mut out = Vec::new();
        let mut pos = first_end + 1;
        while pos < file_buf.len() {
            let next_len = file_buf[pos..].iter().position(|&c| c == 0).unwrap_or(0);
            if next_len == 0 {
                break;
            }
            let name = std::ffi::OsString::from_wide(&file_buf[pos..pos + next_len]);
            out.push(dir.join(name));
            pos += next_len + 1;
        }
        out
    }
}

#[cfg(not(windows))]
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
mod native {
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub fn pick_dialog(
        _hwnd: *mut c_void,
        initial_dir: Option<&Path>,
        default_name: Option<&str>,
        title: &str,
        is_save: bool,
        is_pack: bool,
    ) -> Option<PathBuf> {
        let mut paths =
            pick_dialog_inner(initial_dir, default_name, title, is_save, is_pack, false);
        paths.drain(..).next()
    }

    pub fn pick_dialog_many(
        _hwnd: *mut c_void,
        initial_dir: Option<&Path>,
        title: &str,
    ) -> Vec<PathBuf> {
        pick_dialog_inner(initial_dir, None, title, false, false, true)
    }

    fn pick_dialog_inner(
        initial_dir: Option<&Path>,
        default_name: Option<&str>,
        title: &str,
        is_save: bool,
        is_pack: bool,
        multi: bool,
    ) -> Vec<PathBuf> {
        if let Some(dir) = initial_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        let start = match (initial_dir, default_name) {
            (Some(dir), Some(name)) => Some(dir.join(name)),
            (Some(dir), None) => Some(dir.to_path_buf()),
            (None, Some(name)) => Some(PathBuf::from(name)),
            (None, None) => None,
        };

        let mut zenity = Command::new("zenity");
        zenity
            .arg("--file-selection")
            .arg(format!("--title={title}"));
        if is_save && is_pack {
            zenity.arg("--file-filter=rgy Tab Preset Pack (*.tabpack) | *.tabpack");
        } else if is_save {
            zenity.arg("--file-filter=rgy Tab Filter (*.tabfilter) | *.tabfilter");
        } else {
            zenity.arg(
                "--file-filter=rgy Tab Presets (*.tabfilter *.tabpack) | *.tabfilter *.tabpack",
            );
        }
        zenity.arg("--file-filter=All files | *");
        if is_save {
            zenity.arg("--save").arg("--confirm-overwrite");
        } else if multi {
            zenity.arg("--multiple").arg("--separator=\n");
        }
        if let Some(s) = &start {
            zenity.arg(format!("--filename={}", s.display()));
        }
        match zenity.output() {
            Ok(out) => {
                if !out.status.success() {
                    return Vec::new();
                }
                return String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect();
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Vec::new(),
        }

        let mut kdialog = Command::new("kdialog");
        kdialog.arg("--title").arg(title);
        if is_save {
            kdialog.arg("--getsavefilename");
        } else {
            kdialog.arg("--getopenfilename");
            if multi {
                kdialog.arg("--multiple").arg("--separate-output");
            }
        }
        kdialog.arg(
            start
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| String::from(".")),
        );
        kdialog.arg(if is_save && is_pack {
            "*.tabpack|rgy Tab Preset Pack"
        } else if is_save {
            "*.tabfilter|rgy Tab Filter"
        } else {
            "*.tabfilter *.tabpack|rgy Tab Presets"
        });
        if let Ok(out) = kdialog.output()
            && out.status.success()
        {
            return String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect();
        }
        Vec::new()
    }
}

#[cfg(windows)]
mod assoc {
    use std::ffi::c_void;
    use std::path::Path;
    use std::process::Command;

    const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
    const SHCNF_IDLIST: u32 = 0x0000;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHChangeNotify(
            wEventId: i32,
            uFlags: u32,
            dwItem1: *const c_void,
            dwItem2: *const c_void,
        );
    }

    fn reg_add(key: &str, name: Option<&str>, value: &str) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut cmd = Command::new("reg");
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.arg("add").arg(key);
        match name {
            Some(n) => {
                cmd.arg("/v").arg(n);
            }
            None => {
                cmd.arg("/ve");
            }
        }
        cmd.arg("/t").arg("REG_SZ").arg("/d").arg(value).arg("/f");
        let out = cmd
            .output()
            .map_err(|e| format!("failed to run reg.exe: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "reg add {key} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(())
    }

    pub fn command_for(exe: &Path) -> String {
        if let Some(dir) = exe.parent() {
            let launch = dir.join("rgy-launch.exe");
            if launch.is_file() {
                return format!(
                    "\"{}\" --detach rgxy.exe --import-tab \"%1\"",
                    launch.display()
                );
            }
        }
        format!("\"{}\" --import-tab \"%1\"", exe.display())
    }

    // Mirrored inside bins/rgxy/assets so `cargo package` tarballs include it.
    const TABFILTER_ICO: &[u8] = include_bytes!("../assets/tabfilter.ico");

    pub fn register(exe: &Path) -> Result<String, String> {
        let cmd = command_for(exe);
        let mut icon = format!("\"{}\",0", exe.display());
        if let Some(base) = super::tabfilters_dir().and_then(|d| d.parent().map(Path::to_path_buf))
        {
            let _ = std::fs::create_dir_all(&base);
            let ico_path = base.join("tabfilter.ico");
            if std::fs::write(&ico_path, TABFILTER_ICO).is_ok() {
                icon = ico_path.display().to_string();
            }
        }
        reg_add(r"HKCU\Software\Classes\.tabfilter", None, "rgy.tabfilter")?;
        reg_add(
            r"HKCU\Software\Classes\.tabfilter",
            Some("Content Type"),
            "application/x-rgy-tabfilter",
        )?;
        reg_add(
            r"HKCU\Software\Classes\.tabfilter",
            Some("PerceivedType"),
            "text",
        )?;
        reg_add(
            r"HKCU\Software\Classes\rgy.tabfilter",
            None,
            "rgy Tab Filter",
        )?;
        reg_add(
            r"HKCU\Software\Classes\rgy.tabfilter\DefaultIcon",
            None,
            &icon,
        )?;
        reg_add(
            r"HKCU\Software\Classes\rgy.tabfilter\shell\open\command",
            None,
            &cmd,
        )?;
        reg_add(r"HKCU\Software\Classes\.tabpack", None, "rgy.tabpack")?;
        reg_add(
            r"HKCU\Software\Classes\.tabpack",
            Some("Content Type"),
            "application/x-rgy-tabpack",
        )?;
        reg_add(
            r"HKCU\Software\Classes\.tabpack",
            Some("PerceivedType"),
            "text",
        )?;
        reg_add(
            r"HKCU\Software\Classes\rgy.tabpack",
            None,
            "rgy Tab Preset Pack",
        )?;
        reg_add(
            r"HKCU\Software\Classes\rgy.tabpack\DefaultIcon",
            None,
            &icon,
        )?;
        reg_add(
            r"HKCU\Software\Classes\rgy.tabpack\shell\open\command",
            None,
            &cmd,
        )?;
        reg_add(
            r"HKCU\Software\Classes\rgxy",
            None,
            "URL:rgy Tab Filter Protocol",
        )?;
        reg_add(r"HKCU\Software\Classes\rgxy", Some("URL Protocol"), "")?;
        reg_add(r"HKCU\Software\Classes\rgxy\DefaultIcon", None, &icon)?;
        reg_add(r"HKCU\Software\Classes\rgxy\shell\open\command", None, &cmd)?;
        // SAFETY: notifies Explorer to refresh icon & association caches.
        unsafe {
            SHChangeNotify(
                SHCNE_ASSOCCHANGED,
                SHCNF_IDLIST,
                core::ptr::null(),
                core::ptr::null(),
            );
        }
        Ok(format!(
            "registered .tabfilter, .tabpack & rgxy:// in HKCU -> {cmd}"
        ))
    }

    pub fn unregister() -> Result<String, String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        for key in [
            r"HKCU\Software\Classes\.tabfilter",
            r"HKCU\Software\Classes\rgy.tabfilter",
            r"HKCU\Software\Classes\.tabpack",
            r"HKCU\Software\Classes\rgy.tabpack",
            r"HKCU\Software\Classes\rgxy",
        ] {
            let _ = Command::new("reg")
                .creation_flags(CREATE_NO_WINDOW)
                .args(["delete", key, "/f"])
                .output();
        }
        // SAFETY: notifies Explorer to refresh icon & association caches.
        unsafe {
            SHChangeNotify(
                SHCNE_ASSOCCHANGED,
                SHCNF_IDLIST,
                core::ptr::null(),
                core::ptr::null(),
            );
        }
        Ok(String::from(
            "removed .tabfilter, .tabpack & rgxy:// associations from HKCU",
        ))
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
mod assoc {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    // Mirrored inside bins/rgxy/assets so `cargo package` tarballs include it.
    const TABFILTER_SVG: &str = include_str!("../assets/rgy-tabfilter.svg");

    const MIME_XML: &str = r##"<?xml version="1.0" encoding="UTF-8"?>
<mime-info xmlns="http://www.freedesktop.org/standards/shared-mime-info">
  <mime-type type="application/x-rgy-tabfilter">
    <comment>rgy Tab Filter Preset</comment>
    <icon name="application-x-rgy-tabfilter"/>
    <generic-icon name="text-x-generic"/>
    <sub-class-of type="text/plain"/>
    <magic priority="60">
      <match type="string" offset="0" value="# rgy tabfilter v"/>
    </magic>
    <glob pattern="*.tabfilter"/>
  </mime-type>
  <mime-type type="application/x-rgy-tabpack">
    <comment>rgy Tab Preset Pack</comment>
    <icon name="application-x-rgy-tabfilter"/>
    <generic-icon name="text-x-generic"/>
    <sub-class-of type="text/plain"/>
    <magic priority="65">
      <match type="string" offset="0" value="# rgy tabfilter v2"/>
    </magic>
    <glob pattern="*.tabpack"/>
  </mime-type>
</mime-info>
"##;

    fn data_home() -> Result<PathBuf, String> {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
            && !xdg.trim().is_empty()
        {
            return Ok(PathBuf::from(xdg));
        }
        let home = std::env::var("HOME")
            .map_err(|_| String::from("HOME is not set; cannot locate ~/.local/share"))?;
        Ok(PathBuf::from(home).join(".local").join("share"))
    }

    pub fn register(exe: &Path) -> Result<String, String> {
        let base = data_home()?;
        let mime_dir = base.join("mime").join("packages");
        let apps_dir = base.join("applications");
        let icons_dir = base
            .join("icons")
            .join("hicolor")
            .join("scalable")
            .join("mimetypes");
        std::fs::create_dir_all(&mime_dir)
            .map_err(|e| format!("cannot create mime packages dir: {e}"))?;
        std::fs::create_dir_all(&apps_dir)
            .map_err(|e| format!("cannot create applications dir: {e}"))?;
        let _ = std::fs::create_dir_all(&icons_dir);

        let mime_file = mime_dir.join("rgy-tabfilter.xml");
        std::fs::write(&mime_file, MIME_XML)
            .map_err(|e| format!("cannot write MIME definition: {e}"))?;

        let icon_file = icons_dir.join("application-x-rgy-tabfilter.svg");
        let _ = std::fs::write(&icon_file, TABFILTER_SVG);

        let desktop = format!(
            "[Desktop Entry]\nType=Application\nName=rgxy\nComment=Fast file & content search launcher\nExec=\"{}\" --import-tab %U\nTerminal=false\nCategories=Utility;\nMimeType=application/x-rgy-tabfilter;application/x-rgy-tabpack;x-scheme-handler/rgxy;\n",
            exe.display()
        );
        let desktop_file = apps_dir.join("rgxy.desktop");
        std::fs::write(&desktop_file, desktop)
            .map_err(|e| format!("cannot write desktop entry: {e}"))?;

        let _ = Command::new("update-mime-database")
            .arg(base.join("mime"))
            .output();
        let _ = Command::new("gtk-update-icon-cache")
            .arg(base.join("icons").join("hicolor"))
            .output();
        let _ = Command::new("update-desktop-database")
            .arg(&apps_dir)
            .output();
        for mime in [
            "application/x-rgy-tabfilter",
            "application/x-rgy-tabpack",
            "x-scheme-handler/rgxy",
        ] {
            let _ = Command::new("xdg-mime")
                .args(["default", "rgxy.desktop", mime])
                .output();
        }

        Ok(format!(
            "registered .tabfilter, .tabpack & rgxy:// MIME/desktop entry ({})",
            desktop_file.display()
        ))
    }

    pub fn unregister() -> Result<String, String> {
        let base = data_home()?;
        let mime_file = base.join("mime").join("packages").join("rgy-tabfilter.xml");
        let desktop_file = base.join("applications").join("rgxy.desktop");
        let icon_file = base
            .join("icons")
            .join("hicolor")
            .join("scalable")
            .join("mimetypes")
            .join("application-x-rgy-tabfilter.svg");
        let _ = std::fs::remove_file(&mime_file);
        let _ = std::fs::remove_file(&desktop_file);
        let _ = std::fs::remove_file(&icon_file);
        let _ = Command::new("update-mime-database")
            .arg(base.join("mime"))
            .output();
        let _ = Command::new("update-desktop-database")
            .arg(base.join("applications"))
            .output();
        Ok(String::from(
            "removed .tabfilter, .tabpack, icon and rgxy.desktop user entries",
        ))
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
mod assoc {
    use std::path::Path;

    pub fn register(_exe: &Path) -> Result<String, String> {
        Err(String::from(
            "automatic .tabfilter association is supported on Windows, Linux, and FreeBSD",
        ))
    }

    pub fn unregister() -> Result<String, String> {
        Err(String::from(
            "automatic .tabfilter association is supported on Windows, Linux, and FreeBSD",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgy_launcher::layer::SearchMode;
    use rgy_launcher::order::Sort;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rgy-tabfilter-store-{}-{name}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn export_and_read_roundtrip_tabfilter_file() {
        let dir = scratch("roundtrip");
        let tab = Tab::with("PDFs", "ext:pdf mtime:<7d")
            .with_sort(Some(Sort::Modified))
            .with_mode(Some(SearchMode::Content));

        // Missing extension automatically appends `.tabfilter`.
        let written = export_tab(&dir.join("pdfs"), &tab).expect("export");
        assert_eq!(
            written.extension().and_then(|e| e.to_str()),
            Some("tabfilter")
        );

        let parsed = read_tabfilter(&written).expect("read back");
        assert_eq!(parsed.tab, tab);
        assert!(parsed.warnings.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_oversized_or_invalid_tabfilter_file() {
        let dir = scratch("reject");
        let bad = dir.join("bad.tabfilter");
        std::fs::write(&bad, "not a tabfilter\n").unwrap();
        assert!(read_tabfilter(&bad).is_err());

        let huge = dir.join("huge.tabfilter");
        std::fs::write(&huge, vec![b'a'; MAX_FILE_BYTES + 16]).unwrap();
        let err = read_tabfilter(&huge).expect_err("oversized must fail");
        assert!(err.contains("KiB"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pack_export_and_project_tabs_discovery_roundtrip() {
        let dir = scratch("pack-project");
        let t1 = Tab::with("Code", "ext:rs");
        let t2 = Tab::with("Docs", "ext:pdf mtime:<7d");
        let pack_path = export_all_tabs(&dir.join("work"), &[t1.clone(), t2.clone()], Some("Work"))
            .expect("export pack");
        assert_eq!(
            pack_path.extension().and_then(|e| e.to_str()),
            Some("tabpack")
        );
        let parsed = read_tabfilter_pack(&pack_path, Lang::English).expect("read pack");
        assert_eq!(parsed.profile_name.as_deref(), Some("Work"));
        assert_eq!(parsed.tabs.len(), 2);
        assert_eq!(parsed.tabs[0].tab, t1);
        assert_eq!(parsed.tabs[1].tab, t2);

        let proj_root = dir.join("myrepo");
        std::fs::create_dir_all(proj_root.join("src")).unwrap();
        let exported = export_project_tab(&proj_root, &t1).expect("project export");
        assert!(exported.exists());
        let found = discover_project_tabs(&[proj_root.join("src")], Lang::English);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].project_name, "myrepo");
        assert_eq!(found[0].tab, t1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
