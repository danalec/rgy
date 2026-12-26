// SPDX-License-Identifier: AGPL-3.0-only

//! Windows NTFS MFT/USN indexer persisting the `FSIDX015` name index blob.

// Volume I/O is Windows-only; persistence and its tests build on every platform.
#[cfg(windows)]
use rgy_discovery_windows::{indexer, ntfs, seam, volume};
#[cfg(windows)]
use rgy_name_core::live::Live;
#[cfg(windows)]
use rgy_name_core::name_index::Index;
#[cfg(windows)]
use rgy_name_core::name_query::{Alternatives, Searcher, merge_hits};
#[cfg(windows)]
use rgy_name_core::persist;
#[cfg(windows)]
use rgy_search_ui as ui;

// Use mimalloc to match searchctl/searchd.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(windows)]
use indexer::Indexer;
#[cfg(windows)]
use volume::Volume;

/// Seconds since the epoch -- the index's timestamp base, same as searchd.
#[cfg(windows)]
fn now_secs() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

/// The display path for one hit: the root plus the index-relative path, the same composition `searchd` puts on the wire.
#[cfg(windows)]
fn full_path(root: &str, rel: &str) -> String {
    format!("{root}{}", rel.trim_start_matches(['/', '\\']))
}

/// The home directory `name_query` resolves `~` against.
#[cfg(windows)]
fn query_home() -> String {
    std::env::var("USERPROFILE").unwrap_or_default()
}

/// Sorted display paths matching `query_str`, deduped across `|` alternatives.
#[cfg(windows)]
fn search_paths(live: &Live, root: &str, query_str: &str) -> Result<Vec<String>, String> {
    let home = query_home();
    let alts = Alternatives::parse(query_str, &home)?;
    for w in &alts.warnings {
        eprintln!("warning: {w}");
    }

    let searcher = Searcher { live };
    let mut all = Vec::new();
    for alt in &alts.alts {
        all.extend(searcher.search(alt));
    }
    // `merge_hits` handles overlay entries sharing the `u32::MAX` sentinel `Hit::idx`.
    let hits = merge_hits(all, usize::MAX);

    let mut out = Vec::new();
    let mut buf = Vec::new();
    for h in &hits {
        let full = match &h.over {
            // Overlay hits carry their own path; `h.idx` is `u32::MAX` and cannot index `base`.
            Some(path) => {
                rgy_engine::console::spell(path).replace('/', std::path::MAIN_SEPARATOR_STR)
            }
            None => {
                live.base.path(h.idx as usize, &mut buf);
                let rel = rgy_engine::console::spell(&buf);
                buf.clear();
                full_path(root, &rel)
            }
        };
        out.push(full);
    }
    out.sort_unstable();
    Ok(out)
}

#[cfg(windows)]
fn build_index(volume: &Volume) -> Result<(Index, indexer::IndexStats), String> {
    let streamed = std::env::var_os("ERS_USE_RECORDS").is_none();
    let indexer = Indexer::with_records(volume, streamed);
    let mut last = std::time::Instant::now();
    let (rows, stats) = indexer
        .scan_rows(&mut |done, total, _limit| {
            if last.elapsed().as_secs() >= 2 {
                last = std::time::Instant::now();
                eprint!("\rrecords {done} / {total}");
                let _ = std::io::Write::flush(&mut std::io::stderr());
            }
        })
        .map_err(|e| format!("failed to scan {}: {e:?}", volume.root))?;
    eprintln!();
    let listings = indexer::listings_from_rows(&rows, ntfs::ROOT_FRN);
    Ok((Index::build(listings, 0, now_secs(), b""), stats))
}

/// Open a saved index blob (using its sidecar root) or scan a volume path.
#[cfg(windows)]
fn load_or_build(source: &str) -> Result<(Index, String), String> {
    if std::path::Path::new(source).is_file() {
        persist::load_saved(std::path::Path::new(source)).map_err(|e| format!("{source}: {e}"))
    } else {
        let volume = Volume::open(source).map_err(|e| e.to_string())?;
        let (idx, _) = build_index(&volume)?;
        Ok((idx, volume.root.clone()))
    }
}

/// Print usage (stdout for exit 0, stderr for exit 2) and exit.
fn usage(code: i32) -> ! {
    if code == 0 {
        println!("{}", usage_text());
    } else {
        eprintln!("{}", usage_text());
    }
    std::process::exit(code);
}

fn usage_text() -> String {
    format!(
        "zen-rs <command> [args]\n\n\
         commands:\n  \
           index <volume|file>      inspect volume or saved index statistics\n  \
           index-all               index every fixed NTFS volume\n  \
           volumes                 list the fixed NTFS volumes index-all covers\n  \
           save <volume> <file>     scan volume and save the name index\n  \
           load <file>              load a saved name index and print statistics\n  \
           ui <volume|file>         interactive search UI (enter opens the result)\n  \
           list <volume|file>       list indexed paths\n  \
           search <volume|file> <q> search paths using query filters\n  \
           search-all <q>           search every fixed NTFS volume\n  \
           tail <volume>            walk the MFT, then apply pending USN journal records\n  \
           record <volume> <frn>    hexdump and parse a single raw MFT record\n\n\
         options:\n  \
           -h, --help              this text\n  \
           -V, --version           the version\n\n\
         volume examples: C:\\  D:  \\\\?\\E:\\\n\
         query examples:  \"ext:rs dir:src main\"  \"size:>100mb !draft\"  \"*.rs | *.ts\"\n\n\
         in the ui, Esc or ctrl-c quits, enter prints the selected path,\n\
         ctrl-u clears the query, ctrl-w deletes the previous word\n{note}",
        note = if cfg!(windows) {
            ""
        } else {
            "\nthe indexer is Windows-only: on the other platforms searchctl is the search.\n"
        },
    )
}

fn version() -> ! {
    println!("zen-rs {}", env!("CARGO_PKG_VERSION"));
    std::process::exit(0);
}

#[cfg(not(windows))]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("-h") | Some("--help") | Some("help") => usage(0),
        Some("-V") | Some("--version") => version(),
        _ => {
            eprintln!(
                "zen-rs: the NTFS MFT/USN indexer is Windows-only; use searchctl on this platform"
            );
            std::process::exit(2);
        }
    }
}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage(2);
    }
    match args[0].as_str() {
        "-h" | "--help" | "help" => usage(0),
        "-V" | "--version" => version(),
        _ => {}
    }

    let result = match args[0].as_str() {
        "index" if args.len() == 2 => cmd_index(&args[1]),
        "index-all" if args.len() == 1 => cmd_index_all(),
        "volumes" if args.len() == 1 => cmd_volumes(),
        "search-all" if args.len() == 2 => cmd_search_all(&args[1]),
        "save" if args.len() == 3 => cmd_save(&args[1], &args[2]),
        "load" if args.len() == 2 => cmd_index(&args[1]),
        "ui" if args.len() == 2 => cmd_ui(&args[1]),
        "record" if args.len() == 3 => cmd_record(&args[1], args[2].parse().unwrap_or(5)),
        "list" if args.len() == 2 => cmd_list(&args[1], None),
        "search" if args.len() == 3 => cmd_search(&args[1], &args[2]),
        "tail" if args.len() == 2 => cmd_tail(&args[1]),
        _ => usage(2),
    };

    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

/// Hexdump one raw MFT record and its parsed attributes.
#[cfg(windows)]
fn cmd_record(volume_path: &str, frn: u64) -> Result<(), String> {
    let volume = Volume::open(volume_path).map_err(|e| e.to_string())?;
    let Some(rec) = volume.read_file_record(frn).map_err(|e| e.to_string())? else {
        eprintln!("record {frn}: not in use");
        return Ok(());
    };

    println!(
        "record {frn}: {}",
        rgy_engine::counted(rec.len(), "{} byte", "{} bytes")
    );
    for (i, chunk) in rec.chunks(16).enumerate().take(24) {
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
        let ascii: String = chunk
            .iter()
            .map(|b| {
                if (0x20..0x7f).contains(b) {
                    *b as char
                } else {
                    '.'
                }
            })
            .collect();
        println!("{:04x}  {:<47}  {}", i * 16, hex.join(" "), ascii);
    }

    let hdr = ntfs::parse_file_record(&rec);
    if let Some(h) = hdr {
        println!(
            "\nattrs_offset=0x{:x} bytes_in_use={} flags=0x{:x} in_use={} is_dir={}",
            h.attrs_offset,
            h.bytes_in_use,
            h.flags,
            h.flags & ntfs::MFT_RECORD_IN_USE != 0,
            h.flags & ntfs::MFT_RECORD_IS_DIRECTORY != 0
        );
    }

    let names = ntfs::parse_file_names(&rec, frn);
    println!("\nparsed {} $FILE_NAME value(s):", names.len());
    for n in &names {
        println!(
            "  name={:?} namespace={} parent=0x{:x} size={}",
            n.name, n.namespace, n.parent_frn, n.file_size
        );
    }
    Ok(())
}

/// Scan a volume and save its name index, with the root stamp beside it.
#[cfg(windows)]
fn cmd_save(volume_path: &str, file: &str) -> Result<(), String> {
    let volume = Volume::open(volume_path).map_err(|e| e.to_string())?;
    let (mut idx, _stats) = build_index(&volume)?;
    let saved = persist::save(
        &mut idx,
        std::path::Path::new(&volume.root),
        std::path::Path::new(file),
    )
    .map_err(|e| format!("failed to save {file}: {e}"))?;
    println!(
        "saved {} ({}) for root {}",
        saved.index.display(),
        rgy_engine::counted(idx.n, "{} entry", "{} entries"),
        volume.root
    );
    Ok(())
}

/// Statistics for a volume scan or a saved index.
#[cfg(windows)]
fn cmd_index(target: &str) -> Result<(), String> {
    if std::path::Path::new(target).is_file() {
        let (idx, root) = load_or_build(target)?;
        println!("root            : {root}");
        println!("index           : {target}");
        println!("entries         : {}", idx.n);
        println!("directories     : {}", idx.d);
        println!("names           : {}", idx.u);
        println!("index bytes     : {}", idx.bytes());
        return Ok(());
    }
    let volume = Volume::open(target).map_err(|e| e.to_string())?;
    let (idx, stats) = build_index(&volume)?;
    println!("root            : {}", volume.root);
    println!("records read    : {}", stats.records_read);
    println!("records in use  : {}", stats.records_in_use);
    println!("$FILE_NAME vals : {}", stats.names_seen);
    println!("files           : {}", stats.files);
    println!("directories     : {}", stats.directories);
    println!("reparse points  : {}", stats.reparse_points);
    println!("read errors     : {}", stats.read_errors);
    println!("entries         : {}", idx.n);
    println!("names           : {}", idx.u);
    Ok(())
}

/// Scan every fixed NTFS volume -- one name index per volume, the blob's single root being the volume root.
#[cfg(windows)]
fn cmd_index_all() -> Result<(), String> {
    let roots = volume::list_fixed_ntfs_roots();
    if roots.is_empty() {
        return Err("no fixed NTFS volume found".into());
    }
    for root in roots {
        let volume = Volume::open(&root).map_err(|e| e.to_string())?;
        let (idx, stats) = build_index(&volume)?;
        println!("\n{root}");
        println!("  records read    : {}", stats.records_read);
        println!("  records in use  : {}", stats.records_in_use);
        println!("  $FILE_NAME vals : {}", stats.names_seen);
        println!("  files           : {}", stats.files);
        println!("  directories     : {}", stats.directories);
        println!("  reparse points  : {}", stats.reparse_points);
        println!("  read errors     : {}", stats.read_errors);
        println!("  entries         : {}", idx.n);
        println!("  names           : {}", idx.u);
    }
    Ok(())
}

/// List the fixed NTFS volumes a multi-volume scan would cover.
#[cfg(windows)]
fn cmd_volumes() -> Result<(), String> {
    let roots = volume::list_fixed_ntfs_roots();
    if roots.is_empty() {
        println!("no fixed NTFS volume found");
        return Ok(());
    }
    for (ordinal, root) in roots.iter().enumerate() {
        match Volume::open(root) {
            Ok(v) => {
                let raw = v.volume_data;
                println!(
                    "[{ordinal}] {}  serial=0x{:08X}  record_size={}  records={}",
                    v.root, v.serial, v.record_size, v.record_count
                );
                if let Some(d) = raw {
                    println!(
                        "      raw: rec_size={} cluster={} cpf={:x} mft_valid={}",
                        d.bytes_per_file_record_segment,
                        d.bytes_per_cluster(),
                        d.clusters_per_file_record_segment,
                        d.mft_valid_data_length
                    );
                }
            }
            Err(e) => println!("[{ordinal}] {root}  (unavailable: {e})"),
        }
    }
    Ok(())
}

/// Interactive full-screen search over a volume or a saved index.
#[cfg(windows)]
fn cmd_ui(source: &str) -> Result<(), String> {
    let (idx, root) = load_or_build(source)?;
    let indexed = idx.n;
    ui::run(Live::with_root(idx, root.as_bytes()), root, indexed)
}

#[cfg(windows)]
fn cmd_search(source: &str, query_str: &str) -> Result<(), String> {
    let (idx, root) = load_or_build(source)?;
    let start = std::time::Instant::now();
    let matches = search_paths(&Live::with_root(idx, root.as_bytes()), &root, query_str)?;
    let elapsed = start.elapsed();

    let mut dropped = 0usize;
    for path in &matches {
        if rgy_pick::carries_line(path.as_bytes()) {
            println!("{path}");
        } else {
            dropped += 1;
        }
    }
    if dropped > 0 {
        eprintln!("{}", rgy_pick::uncarryable_paths(dropped));
    }
    eprintln!("\n{} path(s) matched in {:.2?}", matches.len(), elapsed);
    Ok(())
}

#[cfg(windows)]
fn cmd_search_all(query_str: &str) -> Result<(), String> {
    let roots = volume::list_fixed_ntfs_roots();
    if roots.is_empty() {
        return Err("no fixed NTFS volume found".into());
    }
    for root in roots {
        eprintln!("\n# {root}");
        let (idx, r) = load_or_build(&root)?;
        let mut dropped = 0usize;
        for path in search_paths(&Live::with_root(idx, r.as_bytes()), &r, query_str)? {
            if rgy_pick::carries_line(path.as_bytes()) {
                println!("{path}");
            } else {
                dropped += 1;
            }
        }
        if dropped > 0 {
            eprintln!("{}", rgy_pick::uncarryable_paths(dropped));
        }
    }
    Ok(())
}

#[cfg(windows)]
fn cmd_list(source: &str, filter: Option<&str>) -> Result<(), String> {
    let (idx, root) = load_or_build(source)?;

    let needle = filter.map(|f| f.to_lowercase());
    // Every entry, so a hard link is listed under both names.
    let mut rows: Vec<String> = Vec::with_capacity(idx.n.saturating_sub(1));
    let mut buf = Vec::new();
    for i in 1..idx.n {
        idx.path(i, &mut buf);
        rows.push(full_path(&root, &rgy_engine::console::spell(&buf)));
        buf.clear();
    }
    rows.sort_unstable();

    let mut shown = 0usize;
    let mut dropped = 0usize;
    for path in rows {
        if needle
            .as_ref()
            .is_some_and(|n| !path.to_lowercase().contains(n))
        {
            continue;
        }
        if rgy_pick::carries_line(path.as_bytes()) {
            println!("{path}");
            shown += 1;
        } else {
            dropped += 1;
        }
    }
    if dropped > 0 {
        eprintln!("{}", rgy_pick::uncarryable_paths(dropped));
    }
    eprintln!("\n{} path(s) shown", shown);
    Ok(())
}

/// Walk the MFT, then feed pending USN journal records to the live index -- the same feed `searchd` holds open, run to its end here as a demo.
#[cfg(windows)]
fn cmd_tail(volume_path: &str) -> Result<(), String> {
    use rgy_discovery::Watch;

    let volume = Volume::open(volume_path).map_err(|e| e.to_string())?;
    let (idx, _stats) = build_index(&volume)?;
    let before = idx.n;
    let mut live = Live::with_root(idx, volume_path.as_bytes());
    let mut watch = seam::UsnWatch::new(Indexer::new(&volume));

    let mut rounds = 0u32;
    let mut total = 0usize;
    while rounds < 10 {
        rounds += 1;
        match watch.next_batch()? {
            rgy_discovery::ChangeBatch::Events(events) => {
                let n = events.len();
                if n == 0 {
                    break;
                }
                live.apply_events(&events);
                total += n;
                eprintln!("round {rounds}: applied {n} change(s)");
            }
            rgy_discovery::ChangeBatch::Rescan => {
                eprintln!("round {rounds}: history lost at the root - a full rescan is due");
                break;
            }
        }
    }

    println!("entries before tail : {before}");
    println!("changes applied     : {total}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use rgy_discovery::walk::{KIND_DIR, KIND_FILE, Listing, NONE, RawEnt};
    use rgy_name_core::name_index::Index;
    use rgy_name_core::persist;

    /// A folder of the test's own, taken away when the test ends —
    /// however it ends. Windows only, like the one test that uses it,
    /// so the other platforms do not compile a guard nobody constructs.
    #[cfg(windows)]
    struct Temp(std::path::PathBuf);

    #[cfg(windows)]
    impl std::ops::Deref for Temp {
        type Target = std::path::PathBuf;

        fn deref(&self) -> &std::path::PathBuf {
            &self.0
        }
    }

    #[cfg(windows)]
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// root (listing 0) has "projects" (dir, listing 1) with "notes.txt".
    fn sample_index() -> Index {
        let mut root_names = Vec::new();
        let off = root_names.len() as u32;
        root_names.extend_from_slice(b"projects");
        let root = Listing {
            id: 0,
            names: root_names,
            ents: vec![RawEnt {
                name_off: off,
                name_len: 8,
                kind: KIND_DIR,
                size: 0,
                mtime: 1,
                child: 1,
            }],
        };
        let mut dir_names = Vec::new();
        let off = dir_names.len() as u32;
        dir_names.extend_from_slice(b"notes.txt");
        let dir = Listing {
            id: 1,
            names: dir_names,
            ents: vec![RawEnt {
                name_off: off,
                name_len: 9,
                kind: KIND_FILE,
                size: 17,
                mtime: 2,
                child: NONE,
            }],
        };
        Index::build(vec![root, dir], 0, 0, b"")
    }

    fn temp_path(label: &str) -> String {
        let p = std::env::temp_dir().join(format!(
            "zen-rs-{label}-{}-{:?}.idx",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&p);
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn a_saved_index_round_trips_with_its_root() {
        let dir = std::env::temp_dir().join(format!("zen-rs-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("root dir");
        let root = std::fs::canonicalize(&dir).expect("canonical root");

        let path = temp_path("roundtrip");
        let mut idx = sample_index();
        persist::save(&mut idx, &root, std::path::Path::new(&path)).expect("save");

        assert!(std::path::Path::new(&path).exists(), "target must exist");
        assert!(
            !std::path::Path::new(&path).with_extension("tmp").exists(),
            "no temp file may survive a successful write"
        );

        let (loaded, saved_root) =
            persist::load_saved(std::path::Path::new(&path)).expect("read back");
        assert_eq!(saved_root, root.to_string_lossy().into_owned());
        assert_eq!(loaded.n, idx.n);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{path}.meta"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_truncated_index_fails_to_load() {
        let path = temp_path("truncated");
        let mut idx = sample_index();
        persist::save(
            &mut idx,
            std::env::temp_dir().as_path(),
            std::path::Path::new(&path),
        )
        .expect("save");

        let full = std::fs::read(&path).expect("read bytes");
        std::fs::write(&path, &full[..full.len() / 2]).expect("truncate");

        assert!(
            persist::load_saved(std::path::Path::new(&path)).is_err(),
            "a truncated blob must not load"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{path}.meta"));
    }

    #[test]
    fn a_failed_save_leaves_no_partial_target() {
        // Use `Path::join`, not `\` strings, so Unix does not treat the path as a root filename.
        let dir = std::env::temp_dir().join(format!("zen-rs-not-a-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::write(&dir, b"file, not a directory").expect("make the blocker");
        let path = dir.join("out.idx");

        let mut idx = sample_index();
        let err = persist::save(&mut idx, std::path::Path::new("C:\\"), &path)
            .expect_err("saving under a plain file must fail");
        assert!(!path.exists(), "no target may appear on failure");
        assert!(!err.to_string().is_empty());

        let _ = std::fs::remove_file(&dir);
    }

    /// Regression: overlay hits sharing `u32::MAX` must not collapse or index `base`.
    #[cfg(windows)]
    #[test]
    fn every_live_change_is_answered() {
        use rgy_discovery::{PortableSource, Source};
        use rgy_name_core::live::Live;

        let dir = std::env::temp_dir().join(format!(
            "zen-rs-live-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("the root dir");
        let dir = Temp(dir);
        std::fs::write(dir.join("hello.txt"), b"hello\n").expect("the first file");
        let root_bytes = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root_bytes.clone(), 2);
        let mut live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root_bytes,
        );

        std::fs::write(dir.join("late-one.txt"), b"one\n").expect("the first arrival");
        std::fs::write(dir.join("late-two.txt"), b"two\n").expect("the second arrival");
        live.apply_events(&[rgy_discovery::UsnRecord {
            file_reference: 0,
            parent_reference: 0,
            usn: 0,
            reason: 0,
            file_attributes: rgy_discovery::FILE_ATTRIBUTE_DIRECTORY,
            name: rgy_engine::console::spell(&root_bytes),
        }]);

        let root = format!("{}\\", dir.to_string_lossy());
        let paths = super::search_paths(&live, &root, "late").expect("the search");
        assert!(
            paths.iter().any(|p| p.ends_with("late-one.txt")),
            "the first new file must be answered; paths={paths:?}"
        );
        assert!(
            paths.iter().any(|p| p.ends_with("late-two.txt")),
            "the second new file must be answered too, not collapsed into the first; paths={paths:?}"
        );
    }
}
