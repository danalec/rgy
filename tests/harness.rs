// SPDX-License-Identifier: AGPL-3.0-only

//! Shared e2e helpers: locate built workspace bins and manage temp fixtures.

// Both harnesses include this module; each uses a subset.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Locates a workspace binary by walking up from `current_exe()` (handles `deps/` and `build/.../out/`).
pub fn bin(name: &str) -> PathBuf {
    let key = format!("CARGO_BIN_EXE_{name}");
    if let Some(p) = std::env::var_os(&key) {
        return PathBuf::from(p);
    }
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let mut dir = std::env::current_exe().expect("current_exe");
    dir.pop();
    loop {
        let exe = dir.join(&file);
        if exe.is_file() {
            assert_up_to_date(name, &exe);
            return exe;
        }
        if !dir.pop() {
            panic!(
                "the harness cannot find {name}: no ancestor of the test executable holds {file}. \
                 Build the workspace first (cargo build --workspace)."
            );
        }
    }
}

/// Panics if `exe` is older than its own sources or dep-info inputs (falls back to `crates/`).
fn assert_up_to_date(name: &str, exe: &Path) {
    let built = match exe.metadata().and_then(|m| m.modified()) {
        Ok(t) => t,
        Err(_) => return, // no binary yet: let the spawn fail loudly instead
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let src = root.join("bins").join(name);
    let mut newest = newest_source(&src.join("src"));
    match dep_info_sources(exe) {
        Some(sources) => {
            for path in sources {
                let meta = match path.metadata() {
                    Ok(meta) => meta,
                    Err(_) => continue,
                };
                let modified = match meta.modified() {
                    Ok(modified) => modified,
                    Err(_) => continue,
                };
                if newest.as_ref().map(|n| modified > n.0).unwrap_or(true) {
                    newest = Some((modified, path));
                }
            }
        }
        // Fallback without dep-info: compare against the whole `crates/` tree.
        None => {
            if let Some(crates) = newest_source(&root.join("crates"))
                && newest.as_ref().map(|n| crates.0 > n.0).unwrap_or(true)
            {
                newest = Some(crates);
            }
        }
    }
    if let Some((newest, path)) = newest {
        let rel = path.strip_prefix(&root).unwrap_or(&path);
        assert!(
            built >= newest,
            "{name} at {} is older than the sources it is built from (the newest is {} at {:?}). \
             The e2e harness resolves bins by path, so `cargo test -p rgy-e2e-tests` \
             does not rebuild them - build first (`cargo build --workspace`), or \
             this run would test stale code. (`cargo test --workspace` alone is \
             not a build-first: on a clean tree the e2e tests race the rest of \
             the workspace and spawn nothing.)",
            exe.display(),
            rel.display(),
            newest
        );
    }
}

/// Reads input source paths from cargo's sibling `.d` dep-info file (rejoining escaped spaces).
fn dep_info_sources(exe: &Path) -> Option<Vec<PathBuf>> {
    let stem = exe.file_stem()?.to_str()?;
    let text = std::fs::read_to_string(exe.with_file_name(format!("{stem}.d"))).ok()?;
    // Split at first ": " (not a Windows drive colon).
    let (_, inputs) = text.split_once(": ")?;
    let mut out = Vec::new();
    let mut buffer = String::new();
    for fragment in inputs.split_whitespace() {
        if buffer.is_empty() {
            buffer.push_str(fragment);
            continue;
        }
        let joined = format!("{buffer} {fragment}");
        if Path::new(&joined).exists() {
            buffer = joined;
            continue;
        }
        if Path::new(&buffer).exists() {
            out.push(PathBuf::from(&buffer));
        }
        buffer.clear();
        buffer.push_str(fragment);
    }
    if !buffer.is_empty() && Path::new(&buffer).exists() {
        out.push(PathBuf::from(&buffer));
    }
    Some(out)
}

/// Returns the newest source `(mtime, path)` under `dir`, skipping `EGM.md`.
fn newest_source(dir: &Path) -> Option<(std::time::SystemTime, PathBuf)> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            if let Some(inner) = newest_source(&entry.path())
                && newest.as_ref().map(|n| inner.0 > n.0).unwrap_or(true)
            {
                newest = Some(inner);
            }
            continue;
        }
        // Skip `EGM.md` contracts; cargo never rebuilds for them.
        if entry.file_name() == "EGM.md" {
            continue;
        }
        if let Ok(modified) = meta.modified()
            && newest.as_ref().map(|n| modified > n.0).unwrap_or(true)
        {
            newest = Some((modified, entry.path()));
        }
    }
    newest
}

/// Temp directory removed on drop (best-effort).
pub struct TempDir {
    path: PathBuf,
}

/// Uses `/tmp` on unix so socket paths stay under macOS's 104-byte `sun_path` limit.
fn short_base() -> PathBuf {
    if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    }
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = short_base().join(format!("rgy-e2e-{tag}-{}", unique()));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<std::ffi::OsStr> for TempDir {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.path.as_os_str()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Unique temp fixture root, taken away when the test is done with it.
pub fn fixture_dir(tag: &str) -> TempDir {
    TempDir::new(tag)
}

/// A small tree with a known name and a known content string.
pub fn text_tree(root: &Path) {
    std::fs::write(root.join("hello.txt"), "hello needle world\nsecond line\n").unwrap();
    std::fs::write(root.join("notes.md"), "draft with zebra marker\n").unwrap();
    // same stem, different extension — for ext: narrowing
    std::fs::write(root.join("alpha.md"), "markdown alpha body\n").unwrap();
    std::fs::write(root.join("alpha.txt"), "plain alpha body\n").unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    let needle = 1;\n}\n",
    )
    .unwrap();
    std::fs::write(root.join("src/util.rs"), "pub fn helper() {}\n").unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/readme.txt"), "see the zebra in docs\n").unwrap();
}

/// Fresh `RGY_INDEX_DIR` so tests never touch the user's real index cache.
fn index_cache_dir() -> TempDir {
    TempDir::new("cache")
}

/// Run a bin capturing (exit code, stdout, stderr).
pub fn run(exe: &Path, args: &[&str]) -> (i32, String, String) {
    let cache = index_cache_dir();
    let out = Command::new(exe)
        .args(args)
        .env("RGY_INDEX_DIR", &cache)
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", exe.display()));
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Like [`run`], reusing a caller-supplied `RGY_INDEX_DIR`.
pub fn run_in_cache(exe: &Path, args: &[&str], cache: &Path) -> (i32, String, String) {
    run_in_cache_with(exe, args, cache, &[])
}

/// Like [`run_in_cache`], with extra environment variables.
pub fn run_in_cache_with(
    exe: &Path,
    args: &[&str],
    cache: &Path,
    env: &[(&str, &str)],
) -> (i32, String, String) {
    std::fs::create_dir_all(cache).unwrap();
    let mut command = Command::new(exe);
    command.args(args).env("RGY_INDEX_DIR", cache);
    for (name, value) in env {
        command.env(name, value);
    }
    let out = command
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", exe.display()));
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Running daemon handle killed on drop (avoids orphaned `searchd` locking binaries).
pub struct Daemon {
    pub child: std::process::Child,
    _cache: TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Daemon bound to a test-only endpoint with the client env vars to reach it.
pub struct Registered {
    pub daemon: Daemon,
    pub env: Vec<(&'static str, String)>,
    _cache: Option<TempDir>,
}

/// A daemon over `root`, on the registered endpoint.
#[cfg(windows)]
pub fn registered(root: &Path) -> Registered {
    let user = format!("rgy-e2e-{}", unique());
    let pipe = format!("rgy-searchd-{user}");
    let args = [
        "--root".to_string(),
        root.to_str().unwrap().to_string(),
        "--listen".to_string(),
        format!("pipe:{pipe}"),
    ];
    let borrowed: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let endpoint = rgy_proto::endpoint::Endpoint::Pipe(pipe);
    let daemon = spawn_pipe(&bin("searchd"), &borrowed);
    wait_for_the_index(&endpoint);
    Registered {
        daemon,
        env: vec![("USERNAME", user)],
        _cache: None,
    }
}

/// A daemon over `root`, on the registered endpoint.
#[cfg(unix)]
pub fn registered(root: &Path) -> Registered {
    let cache = TempDir::new("registered");
    std::fs::create_dir_all(cache.join("rgy")).unwrap();
    let socket = cache.join("rgy").join("searchd.sock");
    let args = [
        "--root".to_string(),
        root.to_str().unwrap().to_string(),
        "--listen".to_string(),
        format!("uds:{}", socket.display()),
    ];
    let borrowed: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let endpoint = rgy_proto::endpoint::Endpoint::Socket(socket);
    let daemon = spawn_uds(&bin("searchd"), &borrowed);
    wait_for_the_index(&endpoint);
    Registered {
        daemon,
        env: vec![(
            "XDG_CACHE_HOME",
            cache.path().to_string_lossy().into_owned(),
        )],
        _cache: Some(cache),
    }
}

/// Polls daemon status until `docs > 0` (index builds asynchronously after bind).
fn wait_for_the_index(endpoint: &rgy_proto::endpoint::Endpoint) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        if let Ok(mut client) = rgy_proto::Client::connect(endpoint)
            && let Ok(status) = client.status_within(std::time::Duration::from_millis(500))
            && status.docs > 0
        {
            return;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "the daemon at {} did not hold an index after 30s",
                endpoint.describe()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// The environment of an endpoint nobody listens on.
pub fn absent() -> Vec<(&'static str, String)> {
    #[cfg(windows)]
    {
        vec![("USERNAME", format!("rgy-e2e-none-{}", unique()))]
    }
    #[cfg(unix)]
    {
        let cache = short_base().join(format!("rgy-e2e-none-{}", unique()));
        vec![("XDG_CACHE_HOME", cache.to_string_lossy().into_owned())]
    }
}

/// Process-unique token for isolating test daemons.
pub fn unique() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Spawns `searchd` on a named pipe and leaves it running.
#[cfg(windows)]
pub fn spawn_pipe(exe: &Path, args: &[&str]) -> Daemon {
    let cache = index_cache_dir();
    let child = Command::new(exe)
        .args(args)
        .env("RGY_INDEX_DIR", &cache)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", exe.display()));
    Daemon {
        child,
        _cache: cache,
    }
}

/// Spawns `searchd` on a unix socket and leaves it running.
#[cfg(unix)]
pub fn spawn_uds(exe: &Path, args: &[&str]) -> Daemon {
    let cache = index_cache_dir();
    let child = Command::new(exe)
        .args(args)
        .env("RGY_INDEX_DIR", &cache)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", exe.display()));
    Daemon {
        child,
        _cache: cache,
    }
}

/// Persistent named-pipe client handle.
#[cfg(windows)]
pub struct PipeClient(std::fs::File);

#[cfg(windows)]
impl PipeClient {
    /// Connects to `\\.\pipe\{pipe}`, retrying briefly on ERROR_PIPE_BUSY (231) / not found (2).
    pub fn connect(pipe: &str) -> std::io::Result<Self> {
        let path = format!(r"\\.\pipe\{pipe}");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
            {
                Ok(f) => return Ok(Self(f)),
                Err(e) if e.raw_os_error() == Some(231) || e.raw_os_error() == Some(2) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(e);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Send one request and collect lines up to the `done` terminator.
    pub fn request(&mut self, request: &str) -> std::io::Result<Vec<String>> {
        use std::io::{BufRead, BufReader, Write};
        self.0.write_all(format!("{request}\n").as_bytes())?;
        self.0.flush()?;
        let mut r = BufReader::new(&self.0);
        let mut out = Vec::new();
        loop {
            let mut line = String::new();
            if r.read_line(&mut line)? == 0 {
                break;
            }
            let line = line.trim().to_string();
            if line.is_empty() {
                continue;
            }
            let done = line.contains("\"op\":\"done\"");
            out.push(line);
            if done {
                break;
            }
        }
        Ok(out)
    }
}

/// A cache directory a test can reuse across spawns.
pub fn shared_cache_dir(tag: &str) -> TempDir {
    TempDir::new(&format!("shared-{tag}"))
}

/// Run a bin with a stdin payload, then close stdin (EOF) and collect output.
pub fn run_stdin(exe: &Path, args: &[&str], input: &str) -> (i32, String, String) {
    use std::io::Write;
    let cache = index_cache_dir();
    let mut child = Command::new(exe)
        .args(args)
        .env("RGY_INDEX_DIR", &cache)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", exe.display()));
    {
        let mut stdin = child.stdin.take().expect("stdin");
        stdin.write_all(input.as_bytes()).expect("write stdin");
    }
    let out = child.wait_with_output().expect("wait");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dep_info_names_the_sources_the_binary_was_built_from() {
        let dir = TempDir::new("dep-info");
        let one = dir.path().join("one.rs");
        let two = dir.path().join("two.rs");
        std::fs::write(&one, "fn one() {}").expect("write one");
        std::fs::write(&two, "fn two() {}").expect("write two");

        let exe = dir.path().join("fake.exe");
        std::fs::write(&exe, b"").expect("write exe");
        std::fs::write(
            dir.path().join("fake.d"),
            format!("{}: {} {}\n", exe.display(), one.display(), two.display()),
        )
        .expect("write dep-info");

        let sources = dep_info_sources(&exe).expect("the dep-info is read");
        assert!(
            sources.contains(&one) && sources.contains(&two),
            "the two sources are named: {sources:?}"
        );
        assert_eq!(sources.len(), 2, "and nothing else is: {sources:?}");
    }

    #[test]
    fn a_source_with_a_space_in_its_path_is_put_back_together() {
        let dir = TempDir::new("dep-info-space");
        let spaced = dir.path().join("a file.rs");
        std::fs::write(&spaced, "fn spaced() {}").expect("write the source");

        let exe = dir.path().join("fake.exe");
        std::fs::write(&exe, b"").expect("write exe");
        std::fs::write(
            dir.path().join("fake.d"),
            format!("{}: {}\n", exe.display(), spaced.display()),
        )
        .expect("write dep-info");

        let sources = dep_info_sources(&exe).expect("the dep-info is read");
        assert!(
            sources.contains(&spaced),
            "the path with the space in it is one path again: {sources:?}"
        );
    }

    #[test]
    fn a_binary_without_a_dep_info_has_no_record() {
        let dir = TempDir::new("dep-info-missing");
        let exe = dir.path().join("fake.exe");
        std::fs::write(&exe, b"").expect("write exe");
        assert!(
            dep_info_sources(&exe).is_none(),
            "there is no dep-info, so there is no record"
        );
    }

    #[test]
    fn a_test_makes_no_folder_of_its_own_under_the_temp_dir() {
        // A folder a test makes by hand is swept by a line the test has to
        // reach. Measured on the CachyOS box on 2026-12-26: the suite's run
        // that failed at the build-first guard left `rgy-service-log-<pid>`
        // in `/tmp`, because the daemon's log test made its folder by name
        // and swept it at its end. A folder of `fixture_dir` is taken away
        // when the test unwinds. This file is where the helper lives, so it
        // is the one file the reading leaves out.
        let tests = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut by_hand = Vec::new();
        for entry in std::fs::read_dir(tests).expect("the tests folder is there") {
            let path = entry.expect("an entry").path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "harness.rs" || path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("a test file is text");
            for (n, line) in text.lines().enumerate() {
                if line.contains("temp_dir()") || line.contains("remove_dir_all(") {
                    by_hand.push(format!("{}:{}: {}", name, n + 1, line.trim()));
                }
            }
        }
        assert!(
            by_hand.is_empty(),
            "a test makes no folder of its own under the temp dir; it takes one from \
             `fixture_dir`, which removes it on drop: {}",
            by_hand.join(" | ")
        );
    }
}
