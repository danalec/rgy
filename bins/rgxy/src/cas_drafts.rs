// SPDX-License-Identifier: AGPL-3.0-only

//! Plain-text CAS draft storage and native OS Save/Open file dialogs.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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

/// Monotonic counter so two saves in a row never share a temporary name.
static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Sibling temporary path for an atomic save of `path` (pid + counter make it unique).
fn temp_sibling_of(path: &Path) -> PathBuf {
    let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "draft".to_string());
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    // A leading dot keeps a stray temporary file out of `list_drafts`.
    dir.join(format!(".{name}.tmp-{}-{}", std::process::id(), seq))
}

/// Where a save of `path` lands: `path` itself, unless its last component is a symbolic link -- then the file the link points at.
fn save_target(path: &Path) -> PathBuf {
    let is_link = fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false);
    if !is_link {
        return path.to_path_buf();
    }
    match fs::read_link(path) {
        Ok(target) if target.is_absolute() => target,
        // A relative link is relative to the folder the link is in.
        Ok(target) => path.parent().unwrap_or(Path::new("")).join(target),
        Err(_) => path.to_path_buf(),
    }
}

/// How many times a save asks again for a file a reader is passing through, and how long it waits between asks.
const RENAME_ATTEMPTS: u32 = 8;
const RENAME_PAUSE: std::time::Duration = std::time::Duration::from_millis(25);

/// True of the errors Windows answers when the target is open in a handle that does not share deletion: a reader, usually gone in a moment.
fn is_held(error: &std::io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

/// Renames `tmp` over `target`, asking up to `attempts` more times, `pause` apart, while a reader holds the target.
fn replace_file(
    tmp: &Path,
    target: &Path,
    attempts: u32,
    pause: std::time::Duration,
) -> std::io::Result<()> {
    let mut waited = 0u32;
    loop {
        match fs::rename(tmp, target) {
            Err(e) if is_held(&e) && waited < attempts => {
                std::thread::sleep(pause);
                waited += 1;
            }
            outcome => return outcome,
        }
    }
}

/// Write `text` as pure UTF-8 plain text (LF line endings), creating parent dirs as needed.
pub fn save_plain_text(path: &Path, text: &str) -> Result<PathBuf, String> {
    let target = save_target(path);
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let tmp = temp_sibling_of(&target);
    if let Err(e) = fs::write(&tmp, normalized.as_bytes()) {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    if let Err(e) = replace_file(&tmp, &target, RENAME_ATTEMPTS, RENAME_PAUSE) {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(path.to_path_buf())
}

/// Read a plain-text calculation file (UTF-8, <= 256 KiB), stripping any UTF-8 BOM and normalizing line endings to `\n`.
pub fn load_plain_text(path: &Path) -> Result<String, String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("path is not a regular file".to_string());
    }
    if meta.len() > MAX_DRAFT_BYTES {
        return Err(format!("file exceeds {} KiB limit", MAX_DRAFT_BYTES / 1024));
    }
    // Read at most the limit plus one byte from one open: a file that grew since the metadata call is refused here instead of read whole.
    use std::io::Read;
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(MAX_DRAFT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_DRAFT_BYTES {
        return Err(format!("file exceeds {} KiB limit", MAX_DRAFT_BYTES / 1024));
    }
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

    pub fn pick_plot_dialog(
        hwnd: *mut c_void,
        initial_dir: Option<&Path>,
        default_name: &str,
        title: &str,
    ) -> Option<PathBuf> {
        let filter: Vec<u16> =
            "SVG Vector (*.svg)\0*.svg\0PNG Image (*.png)\0*.png\0All Files (*.*)\0*.*\0\0"
                .encode_utf16()
                .collect();
        let def_ext = to_wide_z("svg");
        let title_w = to_wide_z(title);
        let init_dir_w = initial_dir.map(path_to_wide_z);
        let mut file_buf = vec![0u16; 4096];
        for (dst, src) in file_buf.iter_mut().zip(default_name.encode_utf16()) {
            *dst = src;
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
            flags: OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT,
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
        let ok = unsafe { GetSaveFileNameW(&mut ofn) };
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

    pub fn pick_plot_dialog(
        _hwnd: *mut c_void,
        initial_dir: Option<&Path>,
        default_name: &str,
        title: &str,
    ) -> Option<PathBuf> {
        let mut cmd = Command::new("zenity");
        cmd.arg("--file-selection")
            .arg("--save")
            .arg("--confirm-overwrite")
            .arg("--title")
            .arg(title)
            .arg("--file-filter=SVG / PNG | *.svg *.png")
            .arg("--file-filter=All files | *");
        if let Some(dir) = initial_dir {
            cmd.arg(format!("--filename={}", dir.join(default_name).display()));
        } else {
            cmd.arg(format!("--filename={default_name}"));
        }
        if let Ok(out) = cmd.output()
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

/// Open the native Save File dialog filtered to `*.svg` and `*.png` for CAS plot export.
pub fn pick_plot_save_path(
    hwnd: *mut core::ffi::c_void,
    initial_dir: Option<&Path>,
    default_name: &str,
    title: &str,
) -> Option<PathBuf> {
    native::pick_plot_dialog(hwnd, initial_dir, default_name, title)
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

/// Copy a rendered plot image directly to the OS clipboard without saving a file.
#[cfg(windows)]
pub fn copy_image_to_clipboard(png: &[u8], dib: &[u8]) -> Result<(), String> {
    use std::ffi::{c_char, c_void};

    const CF_DIB: u32 = 8;
    const GMEM_MOVEABLE: u32 = 0x0002;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn CloseClipboard() -> i32;
        fn SetClipboardData(format: u32, mem: *mut c_void) -> *mut c_void;
        fn RegisterClipboardFormatA(name: *const c_char) -> u32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(mem: *mut c_void) -> i32;
        fn GlobalFree(mem: *mut c_void) -> *mut c_void;
    }

    unsafe fn set_bytes(format: u32, bytes: &[u8]) -> Result<(), String> {
        unsafe {
            let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if handle.is_null() {
                return Err(String::from("clipboard allocation failed"));
            }
            let dst = GlobalLock(handle);
            if dst.is_null() {
                GlobalFree(handle);
                return Err(String::from("clipboard lock failed"));
            }
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), bytes.len());
            GlobalUnlock(handle);
            // The clipboard owns `handle` once `SetClipboardData` returns non-null.
            if SetClipboardData(format, handle).is_null() {
                GlobalFree(handle);
                return Err(String::from("clipboard image write failed"));
            }
            Ok(())
        }
    }

    unsafe {
        if OpenClipboard(core::ptr::null_mut()) == 0 {
            return Err(String::from("clipboard is busy"));
        }
        let res = (|| {
            if EmptyClipboard() == 0 {
                return Err(String::from("clipboard could not be emptied"));
            }
            if !dib.is_empty() {
                set_bytes(CF_DIB, dib)?;
            }
            if !png.is_empty() {
                let png_fmt = RegisterClipboardFormatA(c"PNG".as_ptr());
                if png_fmt != 0 {
                    let _ = set_bytes(png_fmt, png);
                }
            }
            Ok(())
        })();
        CloseClipboard();
        res
    }
}

/// Copy PNG bytes directly to the Linux/FreeBSD clipboard via `wl-copy` or `xclip`.
#[cfg(not(windows))]
pub fn copy_image_to_clipboard(png: &[u8], _dib: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let prefer_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    let tools: [(&str, &[&str]); 2] = if prefer_wayland {
        [
            ("wl-copy", &["--type", "image/png"]),
            ("xclip", &["-selection", "clipboard", "-t", "image/png"]),
        ]
    } else {
        [
            ("xclip", &["-selection", "clipboard", "-t", "image/png"]),
            ("wl-copy", &["--type", "image/png"]),
        ]
    };

    let mut last_err = String::from("no image clipboard tool found (install xclip or wl-copy)");
    for (bin, args) in tools {
        let mut child = match Command::new(bin)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                last_err = format!("{bin}: {e}");
                continue;
            }
        };
        if let Some(mut stdin) = child.stdin.take()
            && let Err(e) = stdin.write_all(png)
        {
            last_err = format!("{bin}: {e}");
            let _ = child.wait();
            continue;
        }
        // The helpers normally fork into the background and exit at once; a wedged one must not hold the caller forever.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if status.success() {
                        return Ok(());
                    }
                    last_err = format!("{bin} exited with {status}");
                    break;
                }
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    last_err = format!("{bin} did not take the image (no exit within 5s)");
                    break;
                }
                Err(e) => {
                    last_err = format!("{bin}: {e}");
                    break;
                }
            }
        }
    }
    Err(last_err)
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

    #[test]
    fn saving_over_an_existing_draft_replaces_it_whole_and_leaves_no_temporary_file_behind() {
        let dir = std::env::temp_dir().join(format!("rgy-cas-save-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("draft.txt");

        save_plain_text(&target, "old = 1\n").unwrap();
        assert_eq!(load_plain_text(&target).unwrap(), "old = 1");

        save_plain_text(&target, "new = 2\nmore = 3\n").unwrap();
        assert_eq!(load_plain_text(&target).unwrap(), "new = 2\nmore = 3");

        // The directory holds the draft and nothing else.
        let names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["draft.txt".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_parent_that_cannot_exist_returns_an_error_and_writes_nothing() {
        let dir = std::env::temp_dir().join(format!("rgy-cas-save-err-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // A regular file standing where a directory would have to be.
        let blocker = dir.join("blocker");
        fs::write(&blocker, b"x").unwrap();
        let target = blocker.join("child").join("draft.txt");

        assert!(save_plain_text(&target, "x = 1\n").is_err());
        assert!(!target.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_over_the_size_limit_is_refused_without_being_read_whole() {
        let dir = std::env::temp_dir().join(format!("rgy-cas-load-big-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let big = dir.join("big.txt");
        fs::write(&big, vec![b'a'; MAX_DRAFT_BYTES as usize + 1]).unwrap();

        let err = load_plain_text(&big).unwrap_err();
        assert_eq!(
            err,
            format!("file exceeds {} KiB limit", MAX_DRAFT_BYTES / 1024)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A draft of the user's that a dotfiles manager or a synced folder links into the drafts list is saved where it lives: the link is not replaced by a file.
    #[cfg(unix)]
    #[test]
    fn a_draft_reached_through_a_symbolic_link_is_saved_where_it_lives() {
        let dir = std::env::temp_dir().join(format!("rgy-cas-save-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let real_dir = dir.join("real");
        fs::create_dir_all(&real_dir).unwrap();
        let real = real_dir.join("draft.txt");
        save_plain_text(&real, "old = 1\n").unwrap();

        // An absolute link.
        let link = dir.join("linked.txt");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(save_plain_text(&link, "new = 2\n").unwrap(), link);
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link is a link still"
        );
        assert_eq!(fs::read_to_string(&real).unwrap(), "new = 2\n");

        // A relative one, as the manager would leave it.
        let relative = dir.join("relative.txt");
        std::os::unix::fs::symlink("real/draft.txt", &relative).unwrap();
        save_plain_text(&relative, "third = 3\n").unwrap();
        assert!(
            fs::symlink_metadata(&relative)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&real).unwrap(), "third = 3\n");

        // Nothing was left beside the draft or beside the links.
        assert_eq!(names_in(&real_dir), vec!["draft.txt".to_string()]);
        assert_eq!(
            names_in(&dir),
            vec![
                "linked.txt".to_string(),
                "real".to_string(),
                "relative.txt".to_string()
            ]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    fn draft_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rgy-cas-save-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A reader with the draft open, sharing reading only: the file cannot be replaced while the handle is open.
    #[cfg(windows)]
    struct Reader {
        held: std::sync::mpsc::Receiver<()>,
        release: Option<std::sync::mpsc::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    #[cfg(windows)]
    impl Reader {
        fn open(target: &Path) -> Reader {
            use std::os::windows::fs::OpenOptionsExt;

            const FILE_SHARE_READ: u32 = 0x0000_0001;
            let target = target.to_path_buf();
            let (release, released) = std::sync::mpsc::channel::<()>();
            let (said, held) = std::sync::mpsc::channel();
            let thread = std::thread::spawn(move || {
                let file = fs::OpenOptions::new()
                    .read(true)
                    .share_mode(FILE_SHARE_READ)
                    .open(target)
                    .expect("the reader opens the draft");
                said.send(()).expect("the reader says it holds the draft");
                // The caller lets go by dropping the other end of this channel.
                let _ = released.recv();
                drop(file);
            });
            Reader {
                held,
                release: Some(release),
                thread: Some(thread),
            }
        }

        fn wait_until_held(&self) {
            self.held.recv().expect("the reader is holding the draft");
        }

        /// Closes the reader and waits until its handle is gone.
        fn let_go(mut self) {
            drop(self.release.take());
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    /// A reader that is passing through the file -- a preview, a search, the indexer -- must not fail a save: the save asks again until the reader is gone.
    #[cfg(windows)]
    #[test]
    fn a_save_waits_for_a_reader_to_let_go_of_the_file() {
        use std::time::Duration;

        let dir = draft_dir("held");
        let target = dir.join("draft.txt");
        save_plain_text(&target, "old = 1\n").unwrap();

        let reader = Reader::open(&target);
        reader.wait_until_held();

        let tmp = temp_sibling_of(&target);
        fs::write(&tmp, "new = 2\n").unwrap();
        assert!(
            replace_file(&tmp, &target, 2, Duration::from_millis(10)).is_err(),
            "two more asks do not outwait a reader that is still there"
        );
        assert!(
            fs::read_to_string(&target).unwrap() == "old = 1\n" && tmp.exists(),
            "and nothing moved: the draft is the old one and the new one is still beside it"
        );

        reader.let_go();
        replace_file(&tmp, &target, 600, Duration::from_millis(10))
            .expect("the reader is gone, and the file is replaced");
        assert_eq!(fs::read_to_string(&target).unwrap(), "new = 2\n");
        assert_eq!(
            names_in(&dir),
            vec!["draft.txt".to_string()],
            "no temporary file is left"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// A reader that keeps the file makes the save fail, and the draft on the disk is the one that was there, whole.
    #[cfg(windows)]
    #[test]
    fn a_save_of_a_draft_a_reader_keeps_fails_and_leaves_the_draft_as_it_was() {
        let dir = draft_dir("kept");
        let target = dir.join("draft.txt");
        save_plain_text(&target, "old = 1\n").unwrap();

        let reader = Reader::open(&target);
        reader.wait_until_held();

        let err = save_plain_text(&target, "new = 2\n").unwrap_err();
        assert!(!err.is_empty(), "the save says why it did not happen");
        assert_eq!(fs::read_to_string(&target).unwrap(), "old = 1\n");
        assert_eq!(
            names_in(&dir),
            vec!["draft.txt".to_string()],
            "the temporary file went with the failure"
        );

        reader.let_go();
        let _ = fs::remove_dir_all(&dir);
    }
}
