// SPDX-License-Identifier: AGPL-3.0-only

//! Security 3-Lite controls for `rgy --mcp`, adapted from `ahk-mcp`'s
//! security-3-lite architecture:
//!
//! 1. **Elastic Memory Policy** (`MemoryPolicy`): host-aware `"auto"` cap
//!    (`70%` available, reserving `4 GiB` OS headroom when `>= 8 GiB`, clamped
//!    between `min(2 GiB, total/2)` and `80%` total) plus explicit `%`, fixed
//!    byte suffix, or `"unlimited"` overrides.
//! 2. **Strict Path Confinement**: canonical root jail (`allowed_roots`)
//!    rejecting NUL bytes, Windows device prefixes/reserved names, traversal
//!    (`..`), and symlinks escaping the confined root.
//! 3. **Sensitive File Denylist & Output Secret Redaction**: blocks `.env`,
//!    `.ssh`, private keys, credentials files by default (while allowing
//!    `.env.example`/`.sample`/`.template`/`.dist`) and redacts leaked
//!    tokens/keys/assignments from tool outputs before leaving the process.
//! 4. **Environment Sanitization & Runtime Policy Lock (`--mcp-lock-config`)**:
//!    strips secret environment variables from any subprocess env view and
//!    blocks runtime weakening of security policy when locked.
//! 5. **Bounded JSON-RPC Framing (`read_line_bounded`) & Audit Trail**:
//!    prevents unbounded OOM reads on stdin (`16 MiB` default cap, minimum
//!    `64 KiB`) and optionally logs redacted security events as JSONL.

use std::fs::OpenOptions;
use std::io::{BufRead, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use rgx_core::regex::ByteRegex;
use rgx_core::tanukijson::write_escaped;
use std::fmt::Write as _;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;

pub const DEFAULT_MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
pub const MIN_FRAME_BYTES: usize = 64 * 1024;
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

pub const DEFAULT_TIMEOUT_MS: u64 = 5_000;
pub const MIN_TIMEOUT_MS: u64 = 100;
pub const MAX_TIMEOUT_MS: u64 = 60_000;

pub const DEFAULT_MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
pub const DEFAULT_MAX_FILES_SCANNED: usize = 25_000;

const MIN_MEMORY_FLOOR_BYTES: u64 = 64 * MIB;
const AUTO_HEADROOM_BYTES: u64 = 4 * GIB;
const AUTO_MIN_FLOOR_BYTES: u64 = 2 * GIB;

/// Parse and canonicalize an elastic memory limit spec:
/// `"auto"`, `"<N>%"` (`1..=95`), `"<N>[B|K|KB|M|MB|G|GB]"` (min `64 MiB`),
/// or `"unlimited" | "none" | "off" | "0"`.
pub fn parse_memory_limit_spec(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(String::from("memory limit cannot be empty"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "auto") {
        return Ok(String::from("auto"));
    }
    if matches!(lower.as_str(), "unlimited" | "none" | "off" | "0") {
        return Ok(String::from("unlimited"));
    }
    if let Some(pct_str) = lower.strip_suffix('%') {
        let pct = pct_str
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("invalid percentage memory limit: {raw}"))?;
        if !(1..=95).contains(&pct) {
            return Err(format!(
                "percentage memory limit must be between 1% and 95%, got {pct}%"
            ));
        }
        return Ok(format!("{pct}%"));
    }
    let bytes = parse_byte_spec(&lower)
        .ok_or_else(|| format!("invalid memory limit specification: {raw}"))?;
    let clamped = bytes.max(MIN_MEMORY_FLOOR_BYTES);
    // Keep clean canonical formatting.
    if clamped.is_multiple_of(GIB) {
        Ok(format!("{}g", clamped / GIB))
    } else if clamped.is_multiple_of(MIB) {
        Ok(format!("{}m", clamped / MIB))
    } else {
        Ok(format!("{clamped}b"))
    }
}

fn parse_byte_spec(lower: &str) -> Option<u64> {
    let (digits, mult) = if let Some(v) = lower.strip_suffix("gb") {
        (v, GIB)
    } else if let Some(v) = lower.strip_suffix('g') {
        (v, GIB)
    } else if let Some(v) = lower.strip_suffix("mb") {
        (v, MIB)
    } else if let Some(v) = lower.strip_suffix('m') {
        (v, MIB)
    } else if let Some(v) = lower.strip_suffix("kb") {
        (v, KIB)
    } else if let Some(v) = lower.strip_suffix('k') {
        (v, KIB)
    } else if let Some(v) = lower.strip_suffix('b') {
        (v, 1)
    } else {
        (lower, 1)
    };
    let n = digits.trim().parse::<u64>().ok()?;
    n.checked_mul(mult)
}

/// Read host physical RAM `(available_bytes, total_bytes)`.
pub fn host_ram_bytes() -> (u64, u64) {
    #[cfg(target_os = "linux")]
    {
        if let Ok(info) = std::fs::read_to_string("/proc/meminfo") {
            let mut total_kb: Option<u64> = None;
            let mut avail_kb: Option<u64> = None;
            for line in info.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    total_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok());
                } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                    avail_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok());
                }
            }
            if let Some(total_kb) = total_kb {
                let total = total_kb.saturating_mul(KIB);
                let avail = avail_kb
                    .map(|k| k.saturating_mul(KIB))
                    .unwrap_or(total / 2)
                    .min(total);
                if total > 0 {
                    return (avail, total);
                }
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        #[repr(C)]
        struct MemoryStatusEx {
            dw_length: u32,
            dw_memory_load: u32,
            ull_total_phys: u64,
            ull_avail_phys: u64,
            ull_total_page_file: u64,
            ull_avail_page_file: u64,
            ull_total_virtual: u64,
            ull_avail_virtual: u64,
            ull_avail_ext_virtual: u64,
        }
        unsafe extern "system" {
            fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
        }
        let mut st = MemoryStatusEx {
            dw_length: core::mem::size_of::<MemoryStatusEx>() as u32,
            dw_memory_load: 0,
            ull_total_phys: 0,
            ull_avail_phys: 0,
            ull_total_page_file: 0,
            ull_avail_page_file: 0,
            ull_total_virtual: 0,
            ull_avail_virtual: 0,
            ull_avail_ext_virtual: 0,
        };
        if unsafe { GlobalMemoryStatusEx(&mut st) } != 0 && st.ull_total_phys > 0 {
            return (st.ull_avail_phys.min(st.ull_total_phys), st.ull_total_phys);
        }
    }
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    {
        use core::ffi::{c_char, c_int, c_void};
        unsafe extern "C" {
            fn sysctlbyname(
                name: *const c_char,
                oldp: *mut c_void,
                oldlenp: *mut usize,
                newp: *const c_void,
                newlen: usize,
            ) -> c_int;
        }
        unsafe fn sysctl_u64(name: &[u8]) -> Option<u64> {
            let mut val: u64 = 0;
            let mut len = core::mem::size_of::<u64>();
            if unsafe {
                sysctlbyname(
                    name.as_ptr() as *const c_char,
                    (&mut val as *mut u64).cast::<c_void>(),
                    &mut len,
                    core::ptr::null(),
                    0,
                )
            } == 0
                && len == core::mem::size_of::<u64>()
            {
                Some(val)
            } else {
                None
            }
        }
        unsafe fn sysctl_u32(name: &[u8]) -> Option<u32> {
            let mut val: u32 = 0;
            let mut len = core::mem::size_of::<u32>();
            if unsafe {
                sysctlbyname(
                    name.as_ptr() as *const c_char,
                    (&mut val as *mut u32).cast::<c_void>(),
                    &mut len,
                    core::ptr::null(),
                    0,
                )
            } == 0
                && len == core::mem::size_of::<u32>()
            {
                Some(val)
            } else {
                None
            }
        }

        #[cfg(target_os = "macos")]
        let total_opt = unsafe { sysctl_u64(b"hw.memsize\0") };
        #[cfg(target_os = "freebsd")]
        let total_opt = unsafe { sysctl_u64(b"hw.physmem\0") };

        if let Some(total) = total_opt
            && total > 0
        {
            let page_size = unsafe { sysctl_u32(b"hw.pagesize\0") }
                .map(u64::from)
                .unwrap_or(4096);
            #[cfg(target_os = "macos")]
            let free_pages = unsafe { sysctl_u32(b"vm.page_free_count\0") }.map(u64::from);
            #[cfg(target_os = "freebsd")]
            let free_pages = unsafe { sysctl_u32(b"vm.stats.vm.v_free_count\0") }.map(|free| {
                u64::from(free)
                    + u64::from(
                        unsafe { sysctl_u32(b"vm.stats.vm.v_inactive_count\0") }.unwrap_or(0),
                    )
            });
            let avail = free_pages
                .map(|p| p.saturating_mul(page_size).clamp(total / 8, total))
                .unwrap_or(total / 2);
            return (avail, total);
        }
    }
    (4 * GIB, 8 * GIB)
}

/// Resolve canonical memory limit spec into byte budget (`0` = unlimited).
pub fn resolve_elastic_memory_limit_bytes(spec: &str, avail: u64, total: u64) -> u64 {
    let lower = spec.trim().to_ascii_lowercase();
    if lower == "unlimited" {
        return 0;
    }
    if lower == "auto" {
        let mut limit = (avail.saturating_mul(70)) / 100;
        if total >= 8 * GIB && avail > AUTO_HEADROOM_BYTES {
            limit = limit.min(avail - AUTO_HEADROOM_BYTES);
        }
        let floor = AUTO_MIN_FLOOR_BYTES
            .min(total / 2)
            .max(MIN_MEMORY_FLOOR_BYTES);
        let ceiling = (total.saturating_mul(80)) / 100;
        return limit.max(floor).min(ceiling.max(floor));
    }
    if let Some(pct_str) = lower.strip_suffix('%')
        && let Ok(pct) = pct_str.trim().parse::<u64>()
    {
        return ((total.saturating_mul(pct)) / 100).max(MIN_MEMORY_FLOOR_BYTES);
    }
    parse_byte_spec(&lower)
        .unwrap_or(AUTO_MIN_FLOOR_BYTES)
        .max(MIN_MEMORY_FLOOR_BYTES)
}

fn parse_env_bool(name: &str) -> Option<bool> {
    let val = std::env::var(name).ok()?;
    let lower = val.trim().to_ascii_lowercase();
    match lower.as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Effective Security 3-Lite configuration for `rgy --mcp`.
#[derive(Debug, Clone)]
pub struct SecurityPolicy {
    pub allowed_roots: Vec<PathBuf>,
    allowed_roots_folded: Vec<Vec<String>>,
    lexical_roots: Vec<PathBuf>,
    lexical_roots_folded: Vec<Vec<String>>,
    pub lock_config: bool,
    pub adapters_enabled: bool,
    pub redact_secrets: bool,
    pub allow_sensitive_files: bool,
    pub sanitize_env: bool,
    pub max_frame_bytes: usize,
    pub timeout_ms: u64,
    pub max_file_bytes: u64,
    pub max_files_scanned: usize,
    pub memory_limit_spec: String,
    pub resolved_memory_limit_bytes: u64,
    pub total_host_ram_bytes: u64,
    pub avail_host_ram_bytes: u64,
    pub audit_log_path: Option<PathBuf>,
}

impl SecurityPolicy {
    /// Build policy from parsed CLI options plus `RGY_MCP_*` environment overrides.
    /// CLI flags always take priority over environment variables.
    pub fn from_opts(opts: &rgy_cli::Opts) -> Result<Self, String> {
        let mut raw_roots = Vec::new();
        let primary_raw = rgy_engine::paths::expand_home(&opts.root);
        raw_roots.push(PathBuf::from(primary_raw));

        if let Ok(extra_env_roots) = std::env::var("RGY_MCP_ROOT") {
            for part in std::env::split_paths(&extra_env_roots) {
                if !part.as_os_str().is_empty() {
                    raw_roots.push(part);
                }
            }
        }
        for r in &opts.mcp_allow_roots {
            let expanded = rgy_engine::paths::expand_home(r);
            raw_roots.push(PathBuf::from(expanded));
        }

        let mut allowed_roots: Vec<PathBuf> = Vec::with_capacity(raw_roots.len());
        let mut lexical_roots: Vec<PathBuf> = Vec::with_capacity(raw_roots.len());
        for root in raw_roots {
            let abs = if root.is_absolute() {
                root
            } else {
                std::env::current_dir()
                    .map_err(|e| format!("cannot determine cwd: {e}"))?
                    .join(root)
            };
            let norm_abs = normalize_lexical(&abs);
            let canon = std::fs::canonicalize(&abs).map_err(|e| {
                format!(
                    "confined root '{}' cannot be canonicalized: {e}",
                    abs.display()
                )
            })?;
            if !allowed_roots
                .iter()
                .any(|existing| same_path(existing, &canon))
            {
                allowed_roots.push(canon.clone());
            }
            if !lexical_roots
                .iter()
                .any(|existing| same_path(existing, &norm_abs))
            {
                lexical_roots.push(norm_abs);
            }
            if !lexical_roots
                .iter()
                .any(|existing| same_path(existing, &canon))
            {
                lexical_roots.push(canon);
            }
        }
        if allowed_roots.is_empty() {
            return Err(String::from("at least one confined MCP root is required"));
        }

        let lock_config =
            opts.mcp_lock_config || parse_env_bool("RGY_MCP_LOCK_CONFIG").unwrap_or(false);

        let adapters_env_disabled = std::env::var("RGY_ADAPTERS").ok().is_some_and(|v| {
            let t = v.trim();
            ["off", "0", "false", "no", "disabled", "none"]
                .iter()
                .any(|off| t.eq_ignore_ascii_case(off))
        });
        let mcp_no_adapters_env = parse_env_bool("RGY_MCP_NO_ADAPTERS").unwrap_or(false);
        let adapters_enabled =
            !opts.mcp_no_adapters && !mcp_no_adapters_env && !adapters_env_disabled;

        let redact_secrets = opts
            .mcp_redact_secrets
            .or_else(|| parse_env_bool("RGY_MCP_REDACT_SECRETS"))
            .unwrap_or(true);

        let allow_sensitive_files = opts.mcp_allow_sensitive_files
            || parse_env_bool("RGY_MCP_ALLOW_SENSITIVE_FILES").unwrap_or(false);

        let sanitize_env = parse_env_bool("RGY_MCP_SANITIZE_ENV").unwrap_or(true);

        let env_frame = std::env::var("RGY_MCP_MAX_FRAME_BYTES")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok());
        let max_frame_bytes = opts
            .mcp_max_frame_bytes
            .or(env_frame)
            .unwrap_or(DEFAULT_MAX_FRAME_BYTES)
            .clamp(MIN_FRAME_BYTES, MAX_FRAME_BYTES);

        let env_timeout = std::env::var("RGY_MCP_TIMEOUT_MS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok());
        let timeout_ms = opts
            .mcp_timeout_ms
            .or(env_timeout)
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);

        let raw_mem = opts
            .mcp_mem_limit
            .clone()
            .or_else(|| std::env::var("RGY_MCP_MEM_LIMIT").ok())
            .unwrap_or_else(|| String::from("auto"));
        let memory_limit_spec = parse_memory_limit_spec(&raw_mem)?;
        let (avail_host_ram_bytes, total_host_ram_bytes) = host_ram_bytes();
        let resolved_memory_limit_bytes = resolve_elastic_memory_limit_bytes(
            &memory_limit_spec,
            avail_host_ram_bytes,
            total_host_ram_bytes,
        );

        let audit_log_path = opts
            .mcp_audit_log
            .clone()
            .or_else(|| std::env::var("RGY_MCP_AUDIT_LOG").ok())
            .filter(|s| !s.trim().is_empty())
            .map(|p| PathBuf::from(rgy_engine::paths::expand_home(&p)));

        let allowed_roots_folded = if cfg!(windows) {
            allowed_roots.iter().map(|r| fold_components(r)).collect()
        } else {
            Vec::new()
        };
        let lexical_roots_folded = if cfg!(windows) {
            let mut folded: Vec<Vec<String>> = Vec::new();
            for r in allowed_roots.iter().chain(lexical_roots.iter()) {
                let comp = fold_components_strip_verbatim(r);
                if !folded.contains(&comp) {
                    folded.push(comp);
                }
            }
            folded
        } else {
            Vec::new()
        };

        Ok(Self {
            allowed_roots,
            allowed_roots_folded,
            lexical_roots,
            lexical_roots_folded,
            lock_config,
            adapters_enabled,
            redact_secrets,
            allow_sensitive_files,
            sanitize_env,
            max_frame_bytes,
            timeout_ms,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_files_scanned: DEFAULT_MAX_FILES_SCANNED,
            memory_limit_spec,
            resolved_memory_limit_bytes,
            total_host_ram_bytes,
            avail_host_ram_bytes,
            audit_log_path,
        })
    }

    /// Resolve a user/LLM-supplied path inside the immutable root jail.
    ///
    /// Rejects NUL bytes, Windows device namespaces/reserved names, traversal
    /// escaping root, missing targets, and symlinks pointing outside roots.
    pub fn resolve_confined_path(&self, raw: Option<&str>) -> Result<PathBuf, String> {
        let Some(root0) = self.allowed_roots.first() else {
            return Err(String::from("security: no confined root configured"));
        };
        let raw_trimmed = raw.map(str::trim).unwrap_or("");
        if raw_trimmed.is_empty() || raw_trimmed == "." {
            return Ok(root0.clone());
        }
        if raw_trimmed.contains('\0') {
            return Err(String::from("security: path contains NUL byte"));
        }
        if is_windows_device_or_reserved(raw_trimmed) {
            return Err(String::from(
                "security: device path or reserved name rejected",
            ));
        }
        let expanded = rgy_engine::paths::expand_home(raw_trimmed);
        let p = Path::new(&expanded);
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(String::from(
                "security: parent directory traversal rejected",
            ));
        }
        if p.is_absolute() {
            let lexical_ok = self.is_lexical_under_roots(p);
            let canonical = match std::fs::canonicalize(p) {
                Ok(c) => c,
                Err(e) if !lexical_ok => {
                    let _ = e;
                    return Err(String::from("security: path escapes confined root"));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(format!("path does not exist: '{raw_trimmed}'"));
                }
                Err(e) => {
                    return Err(format!("cannot access path '{raw_trimmed}': {e}"));
                }
            };
            if !self.is_canonical_under_roots(&canonical) {
                return Err(String::from("security: path escapes confined root"));
            }
            return Ok(canonical);
        }

        // Relative path: try primary root first, then fall back to a unique match across additional roots.
        let primary_candidate = root0.join(p);
        if let Ok(canonical) = std::fs::canonicalize(&primary_candidate) {
            if !self.is_canonical_under_roots(&canonical) {
                return Err(String::from("security: path escapes confined root"));
            }
            return Ok(canonical);
        }
        if std::fs::symlink_metadata(&primary_candidate).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(String::from("security: path escapes confined root"));
        }

        let mut extra_hits: Vec<PathBuf> = Vec::new();
        for extra_root in self.allowed_roots.iter().skip(1) {
            let cand = extra_root.join(p);
            if let Ok(canonical) = std::fs::canonicalize(&cand)
                && self.is_canonical_under_roots(&canonical)
                && !extra_hits.iter().any(|h| same_path(h, &canonical))
            {
                extra_hits.push(canonical);
            }
        }
        if extra_hits.len() == 1 {
            return Ok(extra_hits.into_iter().next().unwrap());
        }
        if extra_hits.len() > 1 {
            return Err(format!(
                "ambiguous relative path '{raw_trimmed}' matches multiple confined roots; pass an absolute path"
            ));
        }

        Err(format!(
            "path does not exist: '{raw_trimmed}' (resolved relative to confined root '{}'; pass an absolute path under allowed roots)",
            root0.display()
        ))
    }

    /// Resolve a user/LLM-supplied path inside the immutable root jail,
    /// allowing the leaf directory (or nested new directories) to not exist yet.
    pub fn resolve_confined_path_allow_new(&self, raw: Option<&str>) -> Result<PathBuf, String> {
        let Some(root0) = self.allowed_roots.first() else {
            return Err(String::from("security: no confined root configured"));
        };
        let raw_trimmed = raw.map(str::trim).unwrap_or("");
        if raw_trimmed.is_empty() || raw_trimmed == "." {
            return Ok(root0.clone());
        }
        if raw_trimmed.contains('\0') {
            return Err(String::from("security: path contains NUL byte"));
        }
        if is_windows_device_or_reserved(raw_trimmed) {
            return Err(String::from(
                "security: device path or reserved name rejected",
            ));
        }
        let expanded = rgy_engine::paths::expand_home(raw_trimmed);
        let p = Path::new(&expanded);
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(String::from(
                "security: parent directory traversal rejected",
            ));
        }
        let candidate = if p.is_absolute() {
            p.to_path_buf()
        } else {
            root0.join(p)
        };
        if let Ok(canonical) = std::fs::canonicalize(&candidate) {
            if !self.is_canonical_under_roots(&canonical) {
                return Err(String::from("security: path escapes confined root"));
            }
            return Ok(canonical);
        }

        let mut cur = candidate;
        let mut tail = Vec::new();
        while let Some(last) = cur.components().next_back() {
            if let Ok(meta) = std::fs::symlink_metadata(&cur)
                && meta.file_type().is_symlink()
            {
                return Err(String::from("security: dangling symlink rejected"));
            }
            match last {
                Component::Normal(seg) => {
                    tail.push(seg.to_os_string());
                    cur.pop();
                }
                Component::CurDir => {
                    cur.pop();
                }
                _ => {
                    return Err(String::from(
                        "security: path escapes confined root or does not exist",
                    ));
                }
            }
            if cur.as_os_str().is_empty() {
                break;
            }
            if let Ok(canon_anc) = std::fs::canonicalize(&cur) {
                if !self.is_canonical_under_roots(&canon_anc) {
                    return Err(String::from("security: path escapes confined root"));
                }
                let mut out = canon_anc;
                for seg in tail.into_iter().rev() {
                    out.push(seg);
                }
                return Ok(out);
            }
        }
        Err(String::from(
            "security: path escapes confined root or does not exist",
        ))
    }

    /// True if `path` is lexically prefixed by any configured root (or its
    /// un-canonicalized alias, e.g. `/var/folders` on macOS or 8.3 short paths on Windows).
    pub fn is_lexical_under_roots(&self, path: &Path) -> bool {
        let norm = normalize_lexical(path);
        if cfg!(windows) {
            let cand_comps = fold_components_strip_verbatim(&norm);
            self.lexical_roots_folded.iter().any(|root_comps| {
                cand_comps.len() >= root_comps.len()
                    && cand_comps
                        .iter()
                        .zip(root_comps.iter())
                        .all(|(a, b)| a == b)
            })
        } else {
            self.allowed_roots
                .iter()
                .chain(self.lexical_roots.iter())
                .any(|root| norm.starts_with(root))
        }
    }

    /// True if `canon` (already canonicalized) sits under any configured root.
    pub fn is_canonical_under_roots(&self, canon: &Path) -> bool {
        if cfg!(windows) {
            self.allowed_roots_folded
                .iter()
                .any(|rf| path_starts_with_folded(canon, rf))
        } else {
            self.allowed_roots
                .iter()
                .any(|root| canon.starts_with(root))
        }
    }

    /// True if `path` matches the sensitive credential/key denylist and
    /// `allow_sensitive_files` is false. Checks the lexical path first and
    /// resolves symlink targets via `canonicalize` only when `symlink_metadata`
    /// reports a symlink, so normal non-symlink files pay no extra syscall.
    pub fn is_sensitive_path(&self, path: &Path) -> bool {
        if self.allow_sensitive_files {
            return false;
        }
        if is_sensitive_path_default(path) {
            return true;
        }
        if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
            return std::fs::canonicalize(path)
                .ok()
                .is_some_and(|c| is_sensitive_path_default(&c));
        }
        false
    }

    /// Single-`canonicalize` predicate checking both root confinement and
    /// sensitive-file policy against `path` and its canonical target.
    pub fn is_confined_and_safe(&self, path: &Path) -> bool {
        if !self.allow_sensitive_files && is_sensitive_path_default(path) {
            return false;
        }
        let Ok(canon) = std::fs::canonicalize(path) else {
            return false;
        };
        self.is_canonical_under_roots(&canon)
            && (self.allow_sensitive_files || !is_sensitive_path_default(&canon))
    }

    /// Redact leaked credentials/secrets from tool output text.
    pub fn redact_text(&self, input: &str) -> (String, usize) {
        let (cow, count) = self.redact_text_cow(input);
        (cow.into_owned(), count)
    }

    /// Borrow-preserving secret redaction returning [`std::borrow::Cow::Borrowed`] when nothing matched.
    pub fn redact_text_cow<'a>(&self, input: &'a str) -> (std::borrow::Cow<'a, str>, usize) {
        if !self.redact_secrets || input.is_empty() {
            return (std::borrow::Cow::Borrowed(input), 0);
        }
        redact_secrets_str(input)
    }
}

fn is_windows_device_or_reserved(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with(r"\\.\")
        || lower.starts_with(r"\\?\")
        || lower.starts_with("//./")
        || lower.starts_with("//?/")
    {
        return true;
    }
    for comp in raw.split(['/', '\\']) {
        if comp.is_empty() {
            continue;
        }
        let base = comp.split(':').next().unwrap_or("");
        let stem = base.split('.').next().unwrap_or("").trim_end_matches(' ');
        let up = stem.to_ascii_uppercase();
        if matches!(
            up.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        ) {
            return true;
        }
    }
    false
}

fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        fold_components(a) == fold_components(b)
    } else {
        a == b
    }
}

fn path_starts_with_folded(candidate: &Path, root_folded: &[String]) -> bool {
    let mut it = candidate.components();
    for rf in root_folded {
        let Some(comp) = it.next() else {
            return false;
        };
        if !comp.as_os_str().to_string_lossy().eq_ignore_ascii_case(rf) {
            return false;
        }
    }
    true
}

fn fold_components(path: &Path) -> Vec<String> {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect()
}

fn strip_verbatim_first(comps: &[String]) -> Vec<String> {
    let mut out = comps.to_vec();
    if let Some(first) = out.first_mut()
        && let Some(stripped) = first.strip_prefix(r"\\?\")
    {
        *first = stripped.to_string();
    }
    out
}

fn fold_components_strip_verbatim(path: &Path) -> Vec<String> {
    let raw = fold_components(path);
    strip_verbatim_first(&raw)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Default credential/secret path classifier.
pub fn is_sensitive_path_default(path: &Path) -> bool {
    for comp in path.components() {
        if let Component::Normal(os) = comp {
            let name = os.to_string_lossy().to_ascii_lowercase();
            if matches!(name.as_str(), ".ssh" | ".gnupg" | ".aws" | ".kube") {
                return true;
            }
        }
    }
    let Some(file_os) = path.file_name() else {
        return false;
    };
    let name = file_os.to_string_lossy().to_ascii_lowercase();
    if name == ".env" || name.starts_with(".env.") {
        if matches!(
            name.as_str(),
            ".env.example" | ".env.sample" | ".env.template" | ".env.dist"
        ) {
            return false;
        }
        return true;
    }
    if matches!(
        name.as_str(),
        "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
            | "authorized_keys"
            | "credentials"
            | "credentials.json"
            | "secrets.json"
            | "secrets.yaml"
            | "secrets.yml"
            | ".netrc"
            | ".npmrc"
            | ".pypirc"
            | ".git-credentials"
            | ".htpasswd"
            | "shadow"
            | "master.key"
            | "token"
            | "serve.token"
    ) {
        return true;
    }
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_low = ext.to_ascii_lowercase();
        if matches!(
            ext_low.as_str(),
            "pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "kdbx" | "ovpn"
        ) {
            return true;
        }
    }
    false
}

/// Mirrors `ahk-mcp`'s `is_sensitive_env_name` predicate.
pub fn is_sensitive_env_name(name: &str) -> bool {
    let up = name.trim().to_ascii_uppercase();
    if matches!(
        up.as_str(),
        "GOOGLE_API_KEY"
            | "GITHUB_TOKEN"
            | "GH_TOKEN"
            | "NPM_TOKEN"
            | "AHK_MCP_TOKEN"
            | "RGY_MCP_TOKEN"
    ) {
        return true;
    }
    if up.starts_with("OPENAI_")
        || up.starts_with("ANTHROPIC_")
        || up.starts_with("GEMINI_")
        || up.starts_with("AWS_")
        || up.starts_with("AZURE_")
        || up.starts_with("GHYDRA_")
    {
        return true;
    }
    up.ends_with("_TOKEN")
        || up.ends_with("_SECRET")
        || up.ends_with("_API_KEY")
        || up.ends_with("_ACCESS_KEY")
        || up.ends_with("_PRIVATE_KEY")
        || up.ends_with("_PASSWORD")
        || up.ends_with("_PASSWD")
}

/// Build a sanitized copy of the process environment (stripping secret variables).
pub fn sanitized_env_pairs(sanitize: bool) -> Vec<(String, String)> {
    std::env::vars()
        .filter(|(k, _)| !sanitize || !is_sensitive_env_name(k))
        .collect()
}

struct RedactMatchers {
    priv_key_line: ByteRegex,
    token_prefix: ByteRegex,
    assignment: ByteRegex,
}

fn redact_matchers() -> &'static RedactMatchers {
    static MATCHERS: OnceLock<RedactMatchers> = OnceLock::new();
    MATCHERS.get_or_init(|| RedactMatchers {
        priv_key_line: ByteRegex::new_multiline(
            b"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\\s\\S]*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)",
            false,
            false,
        )
        .expect("priv_key_line regex compiles"),
        token_prefix: ByteRegex::new_multiline(
            b"(?:sk-proj-[A-Za-z0-9_-]{20,}|sk-[A-Za-z0-9_-]{20,}|ghp_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|glpat-[A-Za-z0-9_-]{20,}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{35}|xox[baprs]-[A-Za-z0-9-]{10,}|Bearer [A-Za-z0-9._~+/=-]{20,})",
            false,
            false,
        )
        .expect("token_prefix regex compiles"),
        assignment: ByteRegex::new_multiline(
            b"[A-Za-z0-9_]*(?:API_KEY|SECRET|TOKEN|PASSWORD|PASSWD|PRIVATE_KEY|ACCESS_KEY)[ \\t]*[:=][ \\t]*(?:\\\\\"[^\\r\\n\"]{8,}\\\\\"|\"[^\\r\\n\"]{8,}\"|'[^\\r\\n']{8,}'|[^ \\t\\r\\n\"'`\\\\,;}\\]]{8,})",
            true,
            false,
        )
        .expect("assignment regex compiles"),
    })
}

/// Redact secrets using `rgx_core::regex::ByteRegex` (zero external deps).
pub fn redact_secrets_str(input: &str) -> (std::borrow::Cow<'_, str>, usize) {
    use std::borrow::Cow;
    let m = redact_matchers();
    let (s1, c1) = replace_regex_all(input, &m.priv_key_line, "[REDACTED:private_key]");
    let (s2, c2) = replace_regex_all(s1.as_ref(), &m.token_prefix, "[REDACTED:secret]");
    let (s3, c3) = redact_assignments(s2.as_ref(), &m.assignment);
    let total = c1 + c2 + c3;
    if total == 0 {
        return (Cow::Borrowed(input), 0);
    }
    let owned = match s3 {
        Cow::Owned(s) => s,
        Cow::Borrowed(s) => {
            if s.as_ptr() == input.as_ptr() && s.len() == input.len() {
                return (Cow::Borrowed(input), 0);
            }
            s.to_owned()
        }
    };
    (Cow::Owned(owned), total)
}

fn replace_regex_all<'a>(
    input: &'a str,
    re: &ByteRegex,
    replacement: &str,
) -> (std::borrow::Cow<'a, str>, usize) {
    let bytes = input.as_bytes();
    let mut at = 0usize;
    let mut count = 0usize;
    let mut out: Option<String> = None;
    while at < bytes.len() {
        let Some(hit) = re.search(bytes, at) else {
            break;
        };
        if hit.start == hit.end {
            at += 1;
            continue;
        }
        let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
        buf.push_str(&input[at..hit.start]);
        buf.push_str(replacement);
        count += 1;
        at = hit.end;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[at..]);
            (std::borrow::Cow::Owned(buf), count)
        }
        None => (std::borrow::Cow::Borrowed(input), 0),
    }
}

fn redact_assignments<'a>(input: &'a str, re: &ByteRegex) -> (std::borrow::Cow<'a, str>, usize) {
    let bytes = input.as_bytes();
    let mut at = 0usize;
    let mut count = 0usize;
    let mut out: Option<String> = None;
    while at < bytes.len() {
        let Some(hit) = re.search(bytes, at) else {
            break;
        };
        if hit.start == hit.end {
            at += 1;
            continue;
        }
        let matched = &input[hit.start..hit.end];
        if matched.contains("[REDACTED:") {
            if let Some(ref mut buf) = out {
                buf.push_str(&input[at..hit.end]);
            }
            at = hit.end;
            continue;
        }
        if let Some(sep_pos) = matched.find(['=', ':']) {
            let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
            buf.push_str(&input[at..hit.start]);
            buf.push_str(&matched[..=sep_pos]);
            let after = &matched[sep_pos + 1..];
            let ws_len = after.len() - after.trim_start().len();
            let val = &after[ws_len..];
            buf.push_str(&after[..ws_len]);
            if val.starts_with("\\\"") && val.ends_with("\\\"") && val.len() >= 4 {
                buf.push_str("\\\"[REDACTED:secret]\\\"");
            } else if val.starts_with('"') && val.ends_with('"') && val.len() >= 2 {
                buf.push_str("\"[REDACTED:secret]\"");
            } else if val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2 {
                buf.push_str("'[REDACTED:secret]'");
            } else {
                buf.push_str("[REDACTED:secret]");
            }
            count += 1;
        } else if let Some(ref mut buf) = out {
            buf.push_str(&input[at..hit.end]);
        }
        at = hit.end;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[at..]);
            (std::borrow::Cow::Owned(buf), count)
        }
        None => (std::borrow::Cow::Borrowed(input), 0),
    }
}

/// Result of reading one newline-delimited JSON-RPC frame under `max_bytes`.
#[derive(Debug, PartialEq, Eq)]
pub enum BoundedLine {
    Eof,
    Line(String),
    TooLarge { limit: usize },
}

/// Read a single `\n`-terminated line up to `max_bytes`. If exceeded, drain
/// to the next `\n` (or EOF) without allocating beyond `max_bytes + 1` and
/// return `BoundedLine::TooLarge`.
pub fn read_line_bounded(
    reader: &mut impl BufRead,
    max_bytes: usize,
) -> std::io::Result<BoundedLine> {
    let mut buf: Vec<u8> = Vec::new();
    let mut exceeded = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            if exceeded {
                return Ok(BoundedLine::TooLarge { limit: max_bytes });
            }
            if buf.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            let text = String::from_utf8_lossy(&buf)
                .trim_end_matches(['\r', '\n'])
                .to_string();
            return Ok(BoundedLine::Line(text));
        }

        if let Some(nl_pos) = rgx_core::memchr::memchr(b'\n', available) {
            if !exceeded {
                if buf.len() + nl_pos > max_bytes {
                    exceeded = true;
                } else {
                    buf.extend_from_slice(&available[..nl_pos]);
                }
            }
            reader.consume(nl_pos + 1);
            if exceeded {
                return Ok(BoundedLine::TooLarge { limit: max_bytes });
            }
            let text = String::from_utf8_lossy(&buf)
                .trim_end_matches(['\r', '\n'])
                .to_string();
            return Ok(BoundedLine::Line(text));
        } else {
            let chunk_len = available.len();
            if !exceeded {
                if buf.len() + chunk_len > max_bytes {
                    exceeded = true;
                    buf.clear();
                } else {
                    buf.extend_from_slice(available);
                }
            }
            reader.consume(chunk_len);
        }
    }
}

/// Append-only structured JSONL audit log for MCP requests.
pub struct AuditLog {
    file: Option<Mutex<std::fs::File>>,
}

impl AuditLog {
    pub fn open(path: Option<&Path>) -> Result<Self, String> {
        let Some(path) = path else {
            return Ok(Self { file: None });
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create audit log dir {}: {e}", parent.display()))?;
        }
        let f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| format!("cannot open audit log {}: {e}", path.display()))?;
        Ok(Self {
            file: Some(Mutex::new(f)),
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.file.is_some()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        method: &str,
        tool: Option<&str>,
        ok: bool,
        denied: bool,
        elapsed_ms: u64,
        bytes_out: usize,
        redacted: usize,
    ) {
        let Some(mu) = &self.file else {
            return;
        };
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let mut line = String::with_capacity(160);
        let _ = write!(line, "{{\"ts_ms\":{ts_ms},\"method\":\"");
        let _ = write_escaped(&mut line, method);
        line.push_str("\",\"tool\":");
        if let Some(t) = tool {
            line.push('"');
            let _ = write_escaped(&mut line, t);
            line.push('"');
        } else {
            line.push_str("null");
        }
        let _ = writeln!(
            line,
            ",\"ok\":{ok},\"denied\":{denied},\"elapsed_ms\":{elapsed_ms},\"bytes_out\":{bytes_out},\"redacted\":{redacted}}}"
        );
        if let Ok(mut f) = mu.lock() {
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_limit_spec_parses_and_resolves() {
        assert_eq!(parse_memory_limit_spec("auto").unwrap(), "auto");
        assert_eq!(parse_memory_limit_spec("50%").unwrap(), "50%");
        assert_eq!(parse_memory_limit_spec("4G").unwrap(), "4g");
        assert_eq!(parse_memory_limit_spec("512MB").unwrap(), "512m");
        assert_eq!(parse_memory_limit_spec("16M").unwrap(), "64m");
        assert_eq!(parse_memory_limit_spec("unlimited").unwrap(), "unlimited");
        assert!(parse_memory_limit_spec("99%").is_err());
        assert!(parse_memory_limit_spec("0%").is_err());
        assert!(parse_memory_limit_spec("nonsense").is_err());

        // Auto on a 16 GiB host with 10 GiB available -> min(7 GiB, 6 GiB) = 6 GiB.
        assert_eq!(
            resolve_elastic_memory_limit_bytes("auto", 10 * GIB, 16 * GIB),
            6 * GIB
        );
        assert_eq!(
            resolve_elastic_memory_limit_bytes("50%", 10 * GIB, 16 * GIB),
            8 * GIB
        );
        assert_eq!(
            resolve_elastic_memory_limit_bytes("4g", 10 * GIB, 16 * GIB),
            4 * GIB
        );
        assert_eq!(
            resolve_elastic_memory_limit_bytes("unlimited", 10 * GIB, 16 * GIB),
            0
        );
    }

    #[test]
    fn sensitive_paths_and_env_names_are_caught() {
        assert!(is_sensitive_path_default(Path::new("/app/.env")));
        assert!(is_sensitive_path_default(Path::new("/app/.env.production")));
        assert!(!is_sensitive_path_default(Path::new("/app/.env.example")));
        assert!(!is_sensitive_path_default(Path::new("/app/.env.template")));
        assert!(is_sensitive_path_default(Path::new("/home/u/.ssh/id_rsa")));
        assert!(is_sensitive_path_default(Path::new("/app/cert.pem")));
        assert!(!is_sensitive_path_default(Path::new("/app/src/main.rs")));

        assert!(is_sensitive_env_name("OPENAI_API_KEY"));
        assert!(is_sensitive_env_name("MY_SERVICE_TOKEN"));
        assert!(is_sensitive_env_name("DB_PASSWORD"));
        assert!(!is_sensitive_env_name("PATH"));
        assert!(!is_sensitive_env_name("RGY_NUM_THREADS"));
    }

    #[test]
    fn secret_redaction_masks_tokens_and_assignments() {
        let sample = "OPENAI_API_KEY=sk-test1234567890abcdefghij123456\n\
                      ghp_abcdefghijklmnopqrstuvwxyz123456\n\
                      MY_CUSTOM_SECRET = super_secret_value_12345\n\
                      normal_code = 42\n";
        let (out, count) = redact_secrets_str(sample);
        assert!(count >= 3, "count={count}, out={out}");
        assert!(!out.contains("sk-test1234567890abcdefghij123456"));
        assert!(!out.contains("ghp_abcdefghijklmnopqrstuvwxyz123456"));
        assert!(!out.contains("super_secret_value_12345"));
        assert!(out.contains("normal_code = 42"));
        assert!(out.contains("[REDACTED:secret]"));

        // Zero-secret input returns Cow::Borrowed without allocating.
        let clean = "plain safe log output without credentials";
        let (borrowed, zero) = redact_secrets_str(clean);
        assert_eq!(zero, 0);
        assert!(matches!(borrowed, std::borrow::Cow::Borrowed(_)));

        // JSON strings must keep balanced quotes after assignment redaction.
        let json_plain = r#"{"text":"DB_PASSWORD=supersecret123"}"#;
        let (safe_plain, c_plain) = redact_secrets_str(json_plain);
        assert_eq!(c_plain, 1);
        assert_eq!(safe_plain, r#"{"text":"DB_PASSWORD=[REDACTED:secret]"}"#);

        let json_escaped = r#"{"text":"API_KEY=\"mysecret12345\""}"#;
        let (safe_esc, c_esc) = redact_secrets_str(json_escaped);
        assert_eq!(c_esc, 1);
        assert_eq!(safe_esc, r#"{"text":"API_KEY=\"[REDACTED:secret]\""}"#);
    }

    #[test]
    fn bounded_line_reader_rejects_oversized_and_continues() {
        let data = b"hello\n0123456789abcdef\nworld\n";
        let mut cursor = std::io::Cursor::new(&data[..]);
        assert_eq!(
            read_line_bounded(&mut cursor, 10).unwrap(),
            BoundedLine::Line(String::from("hello"))
        );
        assert_eq!(
            read_line_bounded(&mut cursor, 10).unwrap(),
            BoundedLine::TooLarge { limit: 10 }
        );
        assert_eq!(
            read_line_bounded(&mut cursor, 10).unwrap(),
            BoundedLine::Line(String::from("world"))
        );
        assert_eq!(
            read_line_bounded(&mut cursor, 10).unwrap(),
            BoundedLine::Eof
        );
    }

    #[test]
    fn path_confinement_blocks_traversal_and_outside_paths() {
        let base = std::env::temp_dir().join(format!("rgy-mcp-sec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        let outside = base.join("outside.txt");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("ok.txt"), "ok").unwrap();
        std::fs::write(&outside, "secret").unwrap();

        let opts = rgy_cli::Opts {
            root: root.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let pol = SecurityPolicy::from_opts(&opts).unwrap();
        assert!(pol.resolve_confined_path(Some("ok.txt")).is_ok());
        assert!(pol.resolve_confined_path(Some("../outside.txt")).is_err());
        assert!(
            pol.resolve_confined_path(Some(&outside.to_string_lossy()))
                .is_err()
        );
        assert!(pol.resolve_confined_path(Some("nul\0byte")).is_err());
        assert!(pol.resolve_confined_path(Some("CON")).is_err());
        assert!(
            pol.resolve_confined_path_allow_new(Some("COM1:ads.txt"))
                .is_err()
        );
        assert!(
            pol.resolve_confined_path_allow_new(Some("LPT1 .txt"))
                .is_err()
        );
        assert!(
            pol.resolve_confined_path_allow_new(Some("new-store/sub"))
                .is_ok()
        );
        assert!(
            pol.resolve_confined_path_allow_new(Some("../outside-new"))
                .is_err()
        );
        assert!(
            pol.resolve_confined_path_allow_new(Some("sub/../outside-new"))
                .is_err()
        );

        #[cfg(unix)]
        {
            let dangling_link = root.join("dangling_out");
            std::os::unix::fs::symlink(outside.with_extension("new"), &dangling_link).unwrap();
            assert!(
                pol.resolve_confined_path_allow_new(Some("dangling_out/file.txt"))
                    .is_err()
            );
            assert!(
                pol.resolve_confined_path_allow_new(Some("dangling_out"))
                    .is_err()
            );
        }

        std::fs::write(root.join(".env"), "API_KEY=secret").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join(".env"), root.join("ok_alias.txt")).unwrap();
        #[cfg(windows)]
        let _ = std::os::windows::fs::symlink_file(root.join(".env"), root.join("ok_alias.txt"));
        if root.join("ok_alias.txt").exists() {
            assert!(pol.is_sensitive_path(&root.join("ok_alias.txt")));
            assert!(!pol.is_confined_and_safe(&root.join("ok_alias.txt")));
        }

        // Missing file inside root reports "path does not exist:", not a security escape error.
        let missing_in_root = root.join("does_not_exist.rs");
        let err_missing = pol
            .resolve_confined_path(Some(&missing_in_root.to_string_lossy()))
            .unwrap_err();
        assert!(
            err_missing.starts_with("path does not exist:"),
            "expected 'path does not exist:', got: {err_missing}"
        );

        // Non-existent outside path is rejected lexically as escaping confined root.
        let outside_missing = base.join("never_created_outside.txt");
        let err_out = pol
            .resolve_confined_path(Some(&outside_missing.to_string_lossy()))
            .unwrap_err();
        assert_eq!(err_out, "security: path escapes confined root");

        // Relative path falls back to secondary allowed roots when unambiguous.
        let root2 = base.join("root2");
        std::fs::create_dir_all(root2.join("sub")).unwrap();
        std::fs::write(root2.join("sub/only_root2.rs"), "fn f() {}").unwrap();
        std::fs::write(root2.join("shared.txt"), "r2").unwrap();
        std::fs::write(root.join("shared.txt"), "r1").unwrap();
        let multi_opts = rgy_cli::Opts {
            root: root.to_string_lossy().into_owned(),
            mcp_allow_roots: vec![root2.to_string_lossy().into_owned()],
            ..Default::default()
        };
        let multi_pol = SecurityPolicy::from_opts(&multi_opts).unwrap();
        let resolved2 = multi_pol
            .resolve_confined_path(Some("sub/only_root2.rs"))
            .unwrap();
        assert_eq!(
            resolved2,
            std::fs::canonicalize(root2.join("sub/only_root2.rs")).unwrap()
        );
        // Primary root still wins when file exists in primary root.
        assert_eq!(
            multi_pol.resolve_confined_path(Some("shared.txt")).unwrap(),
            std::fs::canonicalize(root.join("shared.txt")).unwrap()
        );
        // Relative ambiguity across secondary roots when absent from primary root.
        let root3 = base.join("root3");
        std::fs::create_dir_all(&root3).unwrap();
        std::fs::write(root2.join("both.txt"), "2").unwrap();
        std::fs::write(root3.join("both.txt"), "3").unwrap();
        let three_opts = rgy_cli::Opts {
            root: root.to_string_lossy().into_owned(),
            mcp_allow_roots: vec![
                root2.to_string_lossy().into_owned(),
                root3.to_string_lossy().into_owned(),
            ],
            ..Default::default()
        };
        let three_pol = SecurityPolicy::from_opts(&three_opts).unwrap();
        let ambig_err = three_pol
            .resolve_confined_path(Some("both.txt"))
            .unwrap_err();
        assert!(ambig_err.contains("ambiguous relative path"), "{ambig_err}");

        #[cfg(unix)]
        {
            let alias_root = base.join("alias_root");
            std::os::unix::fs::symlink(&root, &alias_root).unwrap();
            let alias_opts = rgy_cli::Opts {
                root: alias_root.to_string_lossy().into_owned(),
                ..Default::default()
            };
            let alias_pol = SecurityPolicy::from_opts(&alias_opts).unwrap();
            assert_eq!(
                alias_pol
                    .resolve_confined_path(Some(&alias_root.join("ok.txt").to_string_lossy()))
                    .unwrap(),
                std::fs::canonicalize(root.join("ok.txt")).unwrap()
            );
            let err_alias_missing = alias_pol
                .resolve_confined_path(Some(&alias_root.join("missing.rs").to_string_lossy()))
                .unwrap_err();
            assert!(
                err_alias_missing.starts_with("path does not exist:"),
                "unexpected error for missing path via symlink root: {err_alias_missing}"
            );
            assert!(
                alias_pol
                    .resolve_confined_path_allow_new(Some(
                        &alias_root.join("new_store/sub").to_string_lossy()
                    ))
                    .is_ok()
            );
            assert_eq!(
                alias_pol
                    .resolve_confined_path(Some(&outside.to_string_lossy()))
                    .unwrap_err(),
                "security: path escapes confined root"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }
}
