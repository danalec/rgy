// SPDX-License-Identifier: Apache-2.0

//! Plain-text CAS draft storage and native OS Save/Open file dialogs.
//!
//! Calculations are saved as clean UTF-8 plain text (`.txt` / `.cas`) with one
//! expression/statement per line — directly editable in any text editor and
//! reloadable back into the CAS pane via the header Load/Save icons or
//! `/cas-load` and `/cas-save`.

use std::fs;
use std::path::{Path, PathBuf};

/// Hard safety cap on loaded plain-text CAS files (256 KiB).
const MAX_DRAFT_BYTES: u64 = 256 * 1024;

/// Default folder for saved CAS drafts beside `settings.tsv`.
pub fn drafts_dir(settings_path: Option<&Path>) -> Option<PathBuf> {
    let dir = settings_path?.parent()?.join("cas-drafts");
    Some(dir)
}

/// Sanitize a bare draft name (no directory separators) into a safe filename.
fn sanitize_draft_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.' | ' ') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches([' ', '.']);
    if trimmed.is_empty() {
        String::from("draft")
    } else {
        trimmed.to_string()
    }
}

/// Resolve a user-supplied name or path for `/cas-save` or `/cas-load`.
///
/// - Paths containing `/`, `\`, or a Windows drive `:` are used directly (when
///   `for_save` is true and no extension is given, `.txt` is appended).
/// - Bare names (e.g. `budget` or `integrals.txt`) resolve inside `<cache>/cas-drafts/`.
pub fn resolve_draft_target(
    settings_path: Option<&Path>,
    raw: &str,
    for_save: bool,
) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    let has_sep = trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains(':');
    let mut path = if has_sep {
        PathBuf::from(trimmed)
    } else {
        let dir = drafts_dir(settings_path)?;
        let safe = sanitize_draft_name(trimmed);
        dir.join(safe)
    };
    if for_save && path.extension().is_none() {
        path.set_extension("txt");
    } else if !for_save && !path.exists() && path.extension().is_none() {
        let with_txt = path.with_extension("txt");
        if with_txt.exists() {
            path = with_txt;
        }
    }
    Some(path)
}

/// Write `text` as pure UTF-8 plain text (LF line endings), creating parent dirs as needed.
pub fn save_plain_text(path: &Path, text: &str) -> Result<PathBuf, String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    fs::write(path, normalized.as_bytes()).map_err(|e| e.to_string())?;
    Ok(path.to_path_buf())
}

/// Read a plain-text calculation file (UTF-8, <= 256 KiB), stripping any UTF-8 BOM
/// and normalizing line endings to `\n`.
pub fn load_plain_text(path: &Path) -> Result<String, String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("path is not a regular file".to_string());
    }
    if meta.len() > MAX_DRAFT_BYTES {
        return Err(format!("file exceeds {} KiB limit", MAX_DRAFT_BYTES / 1024));
    }
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    if bytes.contains(&0) {
        return Err("binary file is not plain text".to_string());
    }
    let raw = String::from_utf8(bytes).map_err(|_| "file is not valid UTF-8 text".to_string())?;
    let stripped = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let normalized = stripped
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim_end_matches('\n')
        .to_string();
    Ok(normalized)
}

/// List saved drafts inside `<cache>/cas-drafts/` sorted most-recently-modified first.
pub fn list_drafts(settings_path: Option<&Path>) -> Vec<(String, PathBuf)> {
    let Some(dir) = drafts_dir(settings_path) else {
        return Vec::new();
    };
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut items: Vec<(std::time::SystemTime, String, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        if !matches!(ext.as_deref(), Some("txt" | "cas" | "rgy")) {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if name.is_empty() || name.starts_with('.') {
            continue;
        }
        let mtime = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .unwrap_or(std::time::UNIX_EPOCH);
        items.push((mtime, name, path));
    }
    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    items.into_iter().map(|(_, n, p)| (n, p)).collect()
}

/// Extract display filename from a draft path.
pub fn display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| path.display().to_string())
}

// ---------------------------------------------------------------------------
// Native OS Save / Open Plain-Text File Dialogs (zero external crates)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod native {
    use std::ffi::c_void;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    const OFN_OVERWRITEPROMPT: u32 = 0x0000_0002;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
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
    ) -> Option<PathBuf> {
        if let Some(dir) = initial_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        let filter: Vec<u16> = "Plain Text (*.txt;*.cas)\0*.txt;*.cas\0All Files (*.*)\0*.*\0\0"
            .encode_utf16()
            .collect();
        let def_ext = to_wide_z("txt");
        let title_w = to_wide_z(title);
        let init_dir_w = initial_dir.map(path_to_wide_z);

        let mut file_buf = vec![0u16; 4096];
        if let Some(name) = default_name {
            for (dst, src) in file_buf.iter_mut().zip(name.encode_utf16()) {
                *dst = src;
            }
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
            flags: if is_save {
                OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT
            } else {
                OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST
            },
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
            return None;
        }
        let len = file_buf.iter().position(|&c| c == 0).unwrap_or(0);
        if len == 0 {
            return None;
        }
        Some(PathBuf::from(std::ffi::OsString::from_wide(
            &file_buf[..len],
        )))
    }
}

#[cfg(not(windows))]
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
    ) -> Option<PathBuf> {
        if let Some(dir) = initial_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        let start = match (initial_dir, default_name) {
            (Some(dir), Some(name)) => Some(dir.join(name)),
            (Some(dir), None) => Some(dir.to_path_buf()),
            _ => None,
        };
        // Try zenity first, then kdialog.
        let mut zen = Command::new("zenity");
        zen.arg("--file-selection").arg(format!("--title={title}"));
        if is_save {
            zen.arg("--save").arg("--confirm-overwrite");
        }
        if let Some(ref s) = start {
            zen.arg(format!("--filename={}", s.display()));
        }
        zen.arg("--file-filter=Plain Text (*.txt *.cas) | *.txt *.cas")
            .arg("--file-filter=All Files (*) | *");
        match zen.output() {
            Ok(out) => {
                if !out.status.success() {
                    return None;
                }
                let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return (!chosen.is_empty()).then(|| PathBuf::from(chosen));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        let mut kd = Command::new("kdialog");
        kd.arg(if is_save {
            "--getsavefilename"
        } else {
            "--getopenfilename"
        });
        kd.arg(
            start
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| ".".to_string()),
        );
        kd.arg("*.txt *.cas | Plain Text");
        kd.arg("--title").arg(title);
        if let Ok(out) = kd.output()
            && out.status.success()
        {
            let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !chosen.is_empty() {
                return Some(PathBuf::from(chosen));
            }
        }
        None
    }
}

/// Open the native OS Save File dialog (pre-pointed at `cas-drafts/`).
pub fn pick_save_path(
    hwnd: *mut core::ffi::c_void,
    initial_dir: Option<&Path>,
    default_name: &str,
    title: &str,
) -> Option<PathBuf> {
    native::pick_dialog(hwnd, initial_dir, Some(default_name), title, true)
}

/// Open the native OS Open File dialog (pre-pointed at `cas-drafts/`).
pub fn pick_open_path(
    hwnd: *mut core::ffi::c_void,
    initial_dir: Option<&Path>,
    title: &str,
) -> Option<PathBuf> {
    native::pick_dialog(hwnd, initial_dir, None, title, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_draft_roundtrip_normalizes_line_endings_and_lists_drafts() {
        let tmp = std::env::temp_dir().join(format!("rgy-cas-drafts-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let settings_path = tmp.join("settings.tsv");

        let target =
            resolve_draft_target(Some(&settings_path), "physics", true).expect("draft target");
        assert!(
            target.ends_with("cas-drafts/physics.txt")
                || target.ends_with("cas-drafts\\physics.txt")
        );

        save_plain_text(&target, "\u{feff}g = 9.81\r\nh = 10\r\nsqrt(2*g*h)\r\n")
            .expect("save plain text");
        let loaded = load_plain_text(&target).expect("load plain text");
        assert_eq!(loaded, "g = 9.81\nh = 10\nsqrt(2*g*h)");

        // Reload by bare name without extension works automatically.
        let found = resolve_draft_target(Some(&settings_path), "physics", false)
            .expect("resolve bare name");
        assert_eq!(found, target);

        let listed = list_drafts(Some(&settings_path));
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0, "physics.txt");

        // Binary files with NUL bytes are cleanly rejected.
        let bin_path = tmp.join("cas-drafts").join("bad.txt");
        fs::write(&bin_path, b"hello\0world").unwrap();
        assert!(load_plain_text(&bin_path).is_err());

        let _ = fs::remove_dir_all(&tmp);
    }
}
