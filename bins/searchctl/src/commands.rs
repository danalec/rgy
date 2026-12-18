// SPDX-License-Identifier: Apache-2.0

//! The subcommands: `sync`, `status` and `open`.
//!
//! These are the retrieval platform's own commands, and they answer from
//! the **new** index — the chunk store, the lexical segments and the
//! generation manifest — rather than from the name engine's blob. The two
//! coexist: the name blob is still the exact path's fast answer, and the
//! generation manifest is what says how fresh the semantic side is.
//!
//! `status` is the honest one. It reports what the index actually holds and
//! says plainly when the semantic side is stale, because a semantic answer
//! served from a stale index is worse than no semantic answer.

use rgy_core::traits::Embedder;
use std::io::Write;
use std::path::PathBuf;

use rgy_cli::StatusReport;

/// Where the new index lives.
///
/// The same vocabulary as the name engine's cache: `RGY_INDEX_DIR` moves the
/// base, and the `rgy` subdirectory holds the index under it.
pub fn index_root(opts: &rgy_cli::Opts) -> PathBuf {
    let base = match std::env::var_os("RGY_INDEX_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => default_cache_dir().join("rgy"),
    };
    match &opts.index {
        Some(path) => PathBuf::from(path),
        None => base,
    }
}

/// The machine's cache directory, in the order the tree already uses.
fn default_cache_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join("Library").join("Caches");
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
            return PathBuf::from(xdg);
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(".cache");
        }
    }
    std::env::temp_dir()
}

/// How many dead vectors the graph gathers up before it is rebuilt.
///
/// Below this the tombstones cost less than the rebuild, and a rebuild is
/// not free: it walks the whole graph.
pub const COMPACT_MINIMUM: u64 = 64;

/// The segment sequence numbers of the document kind.
///
/// The manifest names a segment by its kind and its sequence number, and
/// the kind alone does not say what a segment HOLDS: three different things
/// are stored under `Document`, and each reader must ask for the one it
/// wants. The numbers are the convention, and they are fixed:
///
/// * `0` — the chunk store's text: the chunks' bodies, back to back;
/// * `1` — the file records: the identity and the path of every file;
/// * `2` — the file states: what the index holds about each file, so the
///   next run can decide without reading the files again.
pub const TEXT_SEQ: u16 = 0;
pub const FILES_SEQ: u16 = 1;
pub const STATES_SEQ: u16 = 2;

const DEFAULT_SHARD_MAX_FILES: usize = 100_000;
const DEFAULT_SHARD_MAX_CHUNKS: usize = 150_000;
const DEFAULT_SHARD_MAX_TEXT_BYTES: usize = 128 * 1024 * 1024;
const SHARD_SEQ_STRIDE: u16 = 3;

#[inline]
pub const fn text_seq_for(shard_idx: u16) -> u16 {
    shard_idx.saturating_mul(SHARD_SEQ_STRIDE)
}

#[inline]
pub const fn files_seq_for(shard_idx: u16) -> u16 {
    shard_idx.saturating_mul(SHARD_SEQ_STRIDE).saturating_add(1)
}

#[inline]
pub const fn states_seq_for(shard_idx: u16) -> u16 {
    shard_idx.saturating_mul(SHARD_SEQ_STRIDE).saturating_add(2)
}

#[inline]
pub const fn is_files_seq(seq: u16) -> bool {
    seq % SHARD_SEQ_STRIDE == 1
}

#[inline]
pub const fn is_states_seq(seq: u16) -> bool {
    seq % SHARD_SEQ_STRIDE == 2
}

fn shard_limits() -> (usize, usize, usize) {
    let max_files = std::env::var("RGY_SHARD_FILES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_SHARD_MAX_FILES);
    let max_chunks = std::env::var("RGY_SHARD_CHUNKS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_SHARD_MAX_CHUNKS);
    let max_text = std::env::var("RGY_SHARD_TEXT_BYTES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_SHARD_MAX_TEXT_BYTES);
    (max_files, max_chunks, max_text)
}

/// Build or refresh the index.
///
/// The index the retrieval platform reads is built from the change source
/// and the coordinator, and published as a generation. This command runs the
/// one-shot path: the polling source over the root, the coordinator's
/// decisions, and a generation written at the end.
///
/// The order is the design's §6.5: the segments are written and flushed
/// first, then the manifest, and only then the generation pointer — so a
/// crash leaves the previous generation live rather than a half-written one.
pub fn run_sync(opts: &rgy_cli::Opts) -> Result<(), String> {
    run_sync_with(opts, None)
}

/// The sync, with documents adopted from a peer.
///
/// The adopted documents are indexed by the LOCAL pipeline: the peer's
/// lexical index is a merge and the peer's ANN segment is a graph, and
/// merging a merge is not a thing. So the peer's TEXT comes over and this
/// machine chunks, indexes and embeds it itself.
pub fn run_sync_with(
    opts: &rgy_cli::Opts,
    adopt: Option<(&str, &[rgy_core::bundle::Document])>,
) -> Result<(), String> {
    run_sync_inner(opts, adopt, true, false)
}

fn normalize_path(path: &std::path::Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };
    std::fs::canonicalize(&abs).unwrap_or(abs)
}

fn is_under_root(root: &std::path::Path, path: &str) -> bool {
    let root_norm = normalize_path(root);
    let path_norm = normalize_path(std::path::Path::new(path));
    if cfg!(windows) {
        let r: Vec<String> = root_norm
            .components()
            .map(|c| rgy_index::kept::fold(&c.as_os_str().to_string_lossy()))
            .collect();
        let p: Vec<String> = path_norm
            .components()
            .map(|c| rgy_index::kept::fold(&c.as_os_str().to_string_lossy()))
            .collect();
        p.len() >= r.len() && p[..r.len()] == r[..]
    } else {
        path_norm.starts_with(&root_norm)
    }
}

fn ensure_starred_indexed(opts: &rgy_cli::Opts) {
    let kept = seen_stars(opts);
    let index_root = index_root(opts);
    let previous_kept = rgy_index::kept::load_kept(&index_root).unwrap_or_default();
    if kept.is_empty() && previous_kept.is_empty() {
        return;
    }
    if let Err(e) = run_sync_inner(opts, None, false, true) {
        rgy_engine::errln!("starred sync skipped: {e}");
    }
}

fn is_filesystem_root(path: &std::path::Path) -> bool {
    let s = path.as_os_str().to_string_lossy();
    let t = s.trim_end_matches(['/', '\\']);
    t.is_empty()
        || (t.len() == 2 && t.as_bytes()[0].is_ascii_alphabetic() && t.as_bytes()[1] == b':')
}

fn run_sync_inner(
    opts: &rgy_cli::Opts,
    adopt: Option<(&str, &[rgy_core::bundle::Document])>,
    walk_root: bool,
    quiet: bool,
) -> Result<(), String> {
    let root = std::path::PathBuf::from(&opts.root);
    let index_root = index_root(opts);
    let store = rgy_store::store::Store::open_with_key(&index_root, index_key(opts)?)
        .map_err(|e| format!("cannot open the index at {}: {e}", index_root.display()))?;

    let fs = rgy_platform::adapters::fs::SystemFs;
    // The extractor that reads the formats the adapters claim: a PDF's
    // text layer and an archive's member are indexed like any other file's
    // words.
    let extractor = rgy_adapters::FormatExtractor::new();
    let hasher = rgy_core::traits::Fnv128Hasher;

    // The dense arm's embedder. It is the INSTALLED model when there is
    // one, and the BUILT-IN one otherwise: no download, no licence and no
    // model file unless the reader asked for them. The status says which
    // one is in use, so a reader knows whether the dense arm is a
    // distributional signal or a neural one.
    let embedder = the_embedder(opts);

    let exclude_profile = opts
        .exclude_profile
        .as_deref()
        .and_then(rgy_discovery::ignore::ExclusionProfile::parse)
        .unwrap_or_default();
    let root_scan = is_filesystem_root(&root);
    let mut change = rgy_platform::adapters::watch::PollingSource::new(&root)
        .with_walk_options(rgy_discovery::ignore::WalkOptions {
            gitignore: opts.gitignore,
            rgyignore: opts.rgyignore,
            no_symlinks: opts.no_symlinks,
            skip_remote_fs: opts.skip_remote_fs,
            profile: exclude_profile,
            excludes: opts
                .excludes
                .iter()
                .map(|s| s.as_bytes().to_vec())
                .collect(),
        })
        .with_skip_os_dirs(root_scan)
        .with_excluded_path(&index_root);
    let sync_tv_dir = if walk_root {
        opts.tv_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| std::path::PathBuf::from(rgy_engine::paths::expand_home(raw)))
    } else {
        None
    };
    if let Some(ref tv_path) = sync_tv_dir {
        change = change.with_excluded_path(tv_path);
    }
    if root_scan {
        change = change
            .with_skip_binary_exts(true)
            .with_max_file_bytes(rgy_index::coordinator::MAX_FILE_BYTES);
    }
    let mut indexer = rgy_index::coordinator::Coordinator::new(&fs, &extractor, &hasher);
    indexer.embedder = Some(embedder.as_ref());
    indexer.compact_mode = rgy_core::compact::CompactMode::Light;
    indexer.embed_max_tokens = Some(embedder.max_tokens());

    // The state the previous run left. This is what makes the index
    // INCREMENTAL: without it every run starts from nothing and re-reads
    // every file, which is the whole cost the decision key exists to avoid.
    //
    // **Except when the vectors cannot be used.** The vectors in the index
    // were made by SOME model, and a vector from one model and a query's
    // vector from another live in different spaces: scoring them against
    // each other is meaningless, and it produces confident garbage. So
    // when the model changed, nothing from the old model's space survives
    // -- the index is rebuilt from the files, and every file is
    // re-embedded. The same holds when the STORED vectors are not in the
    // model's space: `model.id` is a soft witness (a file that can
    // disagree with the data), and the dimension of the stored index is
    // the hard fact.
    let (mut states, mut records) = previous_state(&store);
    let model_changed = index_model_id(opts).as_deref() != Some(embedder.model_id());

    // The vectors the previous generation stored, read unconditionally:
    // they are only bytes, and the file is read anyway. The stored index
    // is then opened and asked how many dimensions it holds -- a malformed
    // segment yields 0, which means "unknown" and is not a reason to
    // discard.
    let previous = store.current_manifest();
    let mut prev_lexical_seqs: Vec<u16> = previous
        .as_ref()
        .map(|m| {
            m.segments_of(rgy_core::format::SegmentKind::Lexical)
                .map(|r| r.seq)
                .collect()
        })
        .unwrap_or_default();
    prev_lexical_seqs.sort_unstable();
    let first_vec_seq = prev_lexical_seqs.first().copied().unwrap_or(0);
    let old_vectors = previous
        .as_ref()
        .map(|m| {
            segment_payload(
                &store,
                m,
                rgy_core::format::SegmentKind::Vector,
                first_vec_seq,
            )
        })
        .unwrap_or_default();
    let stored_dim = if old_vectors.is_empty() {
        0
    } else if old_vectors.starts_with(b"RGBQ") {
        // RGBQ header: magic[0..4], version[4..8], dim[8..12]
        if old_vectors.len() >= 20
            && u32::from_le_bytes([
                old_vectors[4],
                old_vectors[5],
                old_vectors[6],
                old_vectors[7],
            ]) == 1
        {
            u32::from_le_bytes([
                old_vectors[8],
                old_vectors[9],
                old_vectors[10],
                old_vectors[11],
            ]) as usize
        } else {
            rgy_ann::binary::BinaryIndex::from_bytes(
                &old_vectors,
                rgy_ann::quant::distance::SimdCaps::NONE,
            )
            .map(|index| index.dim())
            .unwrap_or(0)
        }
    } else if old_vectors.len() >= 96
        && old_vectors.starts_with(b"RGYHNSW1")
        && u32::from_le_bytes([
            old_vectors[8],
            old_vectors[9],
            old_vectors[10],
            old_vectors[11],
        ]) == 1
    {
        // RGYHNSW1 header: magic[0..8], version[8..12], dim[12..16]
        u32::from_le_bytes([
            old_vectors[12],
            old_vectors[13],
            old_vectors[14],
            old_vectors[15],
        ]) as usize
    } else {
        rgy_ann::hnsw::Hnsw::from_bytes(&old_vectors)
            .map(|index| index.dim())
            .unwrap_or(0)
    };
    let dimension_changed = stored_dim != 0 && stored_dim != embedder.dimensions();
    let wants_binary_env = std::env::var("RGY_ANN_INDEX")
        .map(|v| v.eq_ignore_ascii_case("binary"))
        .unwrap_or(false);
    let use_binary = wants_binary_env || old_vectors.starts_with(b"RGBQ") || root_scan;
    let format_changed = !old_vectors.is_empty() && use_binary && !old_vectors.starts_with(b"RGBQ");

    // The old vectors can be carried into the new index only when the
    // model that made them is the model in use AND the stored vectors
    // really are in that model's space.
    let vectors_usable = !model_changed && !dimension_changed && !format_changed;
    if !vectors_usable {
        if !walk_root && previous.is_some() {
            return Ok(());
        }
        if !quiet {
            if model_changed {
                rgy_engine::outln!(
                    "the model changed ({} -> {}); the index is being rebuilt",
                    index_model_id(opts).unwrap_or_else(|| String::from("none")),
                    embedder.model_id()
                );
            }
            if dimension_changed {
                rgy_engine::outln!(
                    "the vectors in the index are {} dimensions and the model makes {}; the index is being rebuilt",
                    stored_dim,
                    embedder.dimensions()
                );
            }
            if format_changed {
                rgy_engine::outln!(
                    "the vector index format upgraded to binary quantization; the index is being rebuilt"
                );
            }
        }
    }

    let caps = crate::session::host_caps();
    let prev_sharded = vectors_usable && prev_lexical_seqs.len() > 1;
    let prev_seqs: Vec<u16> = if vectors_usable {
        prev_lexical_seqs
    } else {
        Vec::new()
    };
    let old_vectors = if vectors_usable && !prev_sharded {
        old_vectors
    } else {
        Vec::new()
    };
    let mut streaming_bin: Option<rgy_ann::binary::BinaryIndex> = if use_binary {
        let bin = rgy_ann::binary::BinaryIndex::with_rescore(embedder.dimensions(), caps)
            .map_err(|e| format!("cannot build the binary index: {e}"))?;
        Some(bin)
    } else {
        None
    };

    let (shard_max_files, shard_max_chunks, shard_max_text_bytes) = shard_limits();
    let generation = store.current_generation().unwrap_or(0) + 1;
    let mut next_shard_seq: u16 = prev_seqs.iter().copied().max().map_or(0, |s| s + 1);
    let mut flushed_refs: Vec<rgy_core::format::SegmentRef> = Vec::new();
    let mut flushed_files = 0u64;
    let mut flushed_chunks = 0u64;
    let mut flushed_embedded = 0u64;
    let mut lang_counts: std::collections::BTreeMap<u16, u64> = std::collections::BTreeMap::new();
    let mut reindexed_file_ids: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let mut metadata_updates: std::collections::HashMap<
        u64,
        (Vec<u8>, rgy_index::coordinator::IndexedFile),
    > = std::collections::HashMap::new();
    let mut explicit_deleted: Vec<u64> = Vec::new();
    let mut flushed_shards_count = 0usize;

    let indexed_from_state =
        |st: &rgy_core::format::FileState| rgy_index::coordinator::IndexedFile {
            decision: rgy_core::ingest::DecisionKey {
                content_hash: rgy_core::traits::ContentHash(st.content_hash),
                metadata_signature: st.metadata_signature,
                extractor_version: st.extractor_version,
                rules_hash: st.rules_hash,
            },
            metadata_signature: st.metadata_signature,
            chunk_count: st.chunk_count,
        };
    let previous_indexed: std::collections::HashMap<u64, rgy_index::coordinator::IndexedFile> =
        if vectors_usable {
            let mut map = std::collections::HashMap::with_capacity(states.len());
            if prev_sharded {
                for st in std::mem::take(&mut states) {
                    map.insert(st.file_id, indexed_from_state(&st));
                }
            } else {
                for st in &states {
                    map.insert(st.file_id, indexed_from_state(st));
                }
            }
            map
        } else {
            states.clear();
            records.clear();
            std::collections::HashMap::new()
        };

    // The documents a peer sent: they are indexed here, with everything
    // else, and they take part in the merge like any other new document.
    if let Some((peer, documents)) = adopt {
        for document in documents {
            reindexed_file_ids.insert(document.file_id);
            indexer
                .adopt(document.file_id, &document.path, &document.text, peer)
                .map_err(|e| format!("cannot adopt a document from {peer}: {e}"))?;
        }
    }

    let kept = seen_stars(opts);
    let mut report = rgy_index::report::SyncReport::default();
    if walk_root {
        let mut remaining_known: std::collections::HashMap<Vec<u8>, u64> = if !records.is_empty() {
            if prev_sharded {
                let mut map = std::collections::HashMap::with_capacity(records.len());
                for r in std::mem::take(&mut records) {
                    map.insert(r.path, r.file_id);
                }
                map
            } else {
                let mut map = std::collections::HashMap::with_capacity(records.len());
                for r in &records {
                    map.insert(r.path.clone(), r.file_id);
                }
                map
            }
        } else {
            std::collections::HashMap::new()
        };
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 24);
        let embedder_ref: &(dyn Embedder + Send + Sync) = embedder.as_ref();
        let cfg = indexer.config;
        let compact_mode = indexer.compact_mode;
        let embed_max_tokens = indexer.embed_max_tokens;
        let enable_stemming = indexer.enable_stemming;
        let extractor_version = indexer.extractor_version;
        let rules_hash = indexer.rules_hash;
        let fs_ref = &fs;
        let ext_ref = &extractor;
        let hash_ref = &hasher;
        let previous_indexed_ref = &previous_indexed;
        let started = std::time::Instant::now();
        let mut scanned = 0u64;
        let mut extracted_files = 0u64;
        let mut unchanged_files = 0u64;
        let mut total_chunks = 0u64;
        let mut last_logged = 0u64;
        let mut dropped_rescore = false;
        let mut batch_err: Option<String> = None;

        change
            .walk_paths_batched(4_096, |batch| {
                if batch_err.is_some() {
                    return;
                }
                for path in &batch {
                    remaining_known.remove(path.as_slice());
                }
                scanned += batch.len() as u64;
                let use_batched_embed =
                    embedder_ref.model_id() != rgy_embed::embedder::hashing::HASHING_MODEL_ID;
                let chunk_sz = batch.len().div_ceil(workers).max(1);
                let parts: Vec<Vec<rgy_index::coordinator::PrepareOutcome>> =
                    std::thread::scope(|s| {
                        let mut handles = Vec::new();
                        for slice in batch.chunks(chunk_sz) {
                            handles.push(s.spawn(move || {
                                let settings = rgy_index::coordinator::PrepareSettings {
                                    config: cfg,
                                    compact_mode,
                                    embed_max_tokens,
                                    enable_stemming,
                                    extractor_version,
                                    rules_hash,
                                    embedder: if use_batched_embed {
                                        None
                                    } else {
                                        Some(embedder_ref as &dyn Embedder)
                                    },
                                };
                                let mut arena = vec![0u8; 1 << 20];
                                let mut local = Vec::with_capacity(slice.len());
                                for path in slice {
                                    let Ok(meta) = rgy_platform::adapters::fs::stat_of(path) else {
                                        local.push(rgy_index::coordinator::PrepareOutcome::Failed);
                                        continue;
                                    };
                                    let file_id =
                                        rgy_platform::adapters::ids::file_id_of(&meta, path);
                                    let prev = previous_indexed_ref.get(&file_id);
                                    local.push(rgy_index::coordinator::prepare_file(
                                        fs_ref,
                                        ext_ref,
                                        hash_ref,
                                        &settings,
                                        &mut arena,
                                        rgy_index::coordinator::PrepareInput {
                                            file_id,
                                            path: path.clone(),
                                            previous: prev,
                                            pre_stat: Some(meta),
                                        },
                                    ));
                                }
                                local
                            }));
                        }
                        handles
                            .into_iter()
                            .map(|h| h.join().unwrap_or_default())
                            .collect()
                    });
                let mut batch_extracted = Vec::new();
                for part in parts {
                    for outcome in part {
                        match outcome {
                            rgy_index::coordinator::PrepareOutcome::Unchanged => {
                                unchanged_files += 1;
                                report.stat += 1;
                                report.unchanged += 1;
                            }
                            rgy_index::coordinator::PrepareOutcome::MetadataOnly {
                                file_id,
                                path,
                                indexed,
                            } => {
                                unchanged_files += 1;
                                report.stat += 1;
                                report.hashed += 1;
                                report.unchanged += 1;
                                metadata_updates.insert(file_id, (path, indexed));
                            }
                            rgy_index::coordinator::PrepareOutcome::Extracted(prepared) => {
                                batch_extracted.push(prepared);
                            }
                            rgy_index::coordinator::PrepareOutcome::Failed => {
                                report.failed += 1;
                            }
                        }
                    }
                }
                if use_batched_embed && !batch_extracted.is_empty() {
                    let mut items = Vec::new();
                    let mut queued_hashes: std::collections::HashSet<[u8; 32]> =
                        std::collections::HashSet::new();
                    for (f_idx, prepared) in batch_extracted.iter_mut().enumerate() {
                        for (c_idx, chunk) in prepared.chunks.iter_mut().enumerate() {
                            if chunk.vector.is_some() {
                                continue;
                            }
                            if let Some(cached) = indexer.vector_cache.get(&chunk.text_hash) {
                                chunk.vector = Some(cached.clone());
                                continue;
                            }
                            if queued_hashes.insert(chunk.text_hash) {
                                let key = ((f_idx as u64) << 32) | (c_idx as u64);
                                items.push((
                                    key,
                                    chunk.text_hash,
                                    rgy_core::lang::LangId::from_u16(chunk.lang),
                                    chunk.body.clone(),
                                ));
                            }
                        }
                    }
                    if !items.is_empty() {
                        let computed = rgy_index::coordinator::embed_passages_pooled(
                            embedder_ref,
                            compact_mode,
                            embed_max_tokens,
                            items,
                        );
                        let mut batch_computed: std::collections::HashMap<[u8; 32], Vec<f32>> =
                            std::collections::HashMap::with_capacity(computed.len());
                        for (_, hash, vec) in computed {
                            if indexer.max_vector_cache > 0
                                && indexer.vector_cache.len() < indexer.max_vector_cache
                            {
                                indexer.vector_cache.insert(hash, vec.clone());
                            }
                            batch_computed.insert(hash, vec);
                        }
                        for prepared in &mut batch_extracted {
                            for chunk in &mut prepared.chunks {
                                if chunk.vector.is_none()
                                    && let Some(vec) = batch_computed.get(&chunk.text_hash)
                                {
                                    chunk.vector = Some(vec.clone());
                                }
                            }
                        }
                    }
                }
                for prepared in batch_extracted {
                    extracted_files += 1;
                    reindexed_file_ids.insert(prepared.file_id);
                    let count = if let Some(bin) = streaming_bin.as_mut() {
                        let mut sink_err: Option<String> = None;
                        let n = indexer.commit_prepared(
                            prepared,
                            Some(&mut |cid, vec| {
                                if sink_err.is_some() {
                                    return;
                                }
                                insert_binary_vec(
                                    bin,
                                    cid,
                                    vec,
                                    &mut dropped_rescore,
                                    &mut sink_err,
                                );
                            }),
                        );
                        if let Some(err) = sink_err {
                            batch_err = Some(err);
                        }
                        n
                    } else {
                        indexer.commit_prepared(prepared, None)
                    };
                    total_chunks += u64::from(count);
                    report.stat += 1;
                    report.hashed += 1;
                    report.extracted += 1;
                    report.chunks += count;
                    report.embed_intents += count;
                    let should_flush = indexer.paths.len() >= shard_max_files
                        || indexer.chunks.len() >= shard_max_chunks
                        || indexer.text.len() >= shard_max_text_bytes;
                    if should_flush && batch_err.is_none() {
                        match next_shard_seq.checked_add(1) {
                            None => {
                                batch_err = Some(String::from("shard sequence overflow"));
                            }
                            Some(next_seq) => {
                                let seq = next_shard_seq;
                                next_shard_seq = next_seq;
                                let flush_res = flush_active_shard(
                                    &store,
                                    generation,
                                    seq,
                                    &mut indexer,
                                    streaming_bin.as_mut(),
                                    embedder_ref,
                                    caps,
                                    &mut lang_counts,
                                );
                                match flush_res {
                                    Ok((refs, f_cnt, c_cnt, e_cnt)) => {
                                        flushed_refs.extend(refs);
                                        flushed_files += f_cnt;
                                        flushed_chunks += c_cnt;
                                        flushed_embedded += e_cnt;
                                        flushed_shards_count += 1;
                                        indexer.clear_shard();
                                        if let Some(bin) = streaming_bin.as_mut() {
                                            match rgy_ann::binary::BinaryIndex::with_rescore(
                                                embedder_ref.dimensions(),
                                                caps,
                                            ) {
                                                Ok(fresh) => {
                                                    *bin = fresh;
                                                    dropped_rescore = false;
                                                }
                                                Err(e) => {
                                                    batch_err = Some(format!(
                                                        "cannot reset binary shard index: {e}"
                                                    ));
                                                }
                                            }
                                        }
                                        if !quiet {
                                            rgy_engine::errln!(
                                                "sync: flushed shard {} ({} files, {} chunks, {} total files)",
                                                seq,
                                                f_cnt,
                                                c_cnt,
                                                flushed_files
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        batch_err = Some(e);
                                    }
                                }
                            }
                        }
                    }
                }
                let done = extracted_files + unchanged_files;
                let step_log = if done < 20_000 { 2_000 } else { 10_000 };
                if !quiet && done >= last_logged + step_log {
                    last_logged = done;
                    let secs = started.elapsed().as_secs_f64().max(0.001);
                    let rate = done as f64 / secs;
                    rgy_engine::errln!(
                        "sync: {} files processed ({} scanned, {} extracted, {} chunks, {:.1}s, {:.0} files/s)",
                        done,
                        scanned,
                        extracted_files,
                        total_chunks,
                        secs,
                        rate
                    );
                }
            })
            .map_err(|e| format!("cannot read the changes: {e}"))?;
        report.events += scanned as u32;
        if let Some(err) = batch_err {
            return Err(err);
        }
        if !quiet && scanned >= 1_000 {
            let secs = started.elapsed().as_secs_f64().max(0.001);
            rgy_engine::errln!(
                "sync: {} files scanned under {} ({} extracted, {} unchanged, {} chunks, {:.1}s, model {})",
                scanned,
                root.display(),
                extracted_files,
                unchanged_files,
                total_chunks,
                secs,
                embedder.model_id()
            );
        }
        if !remaining_known.is_empty() {
            let known: Vec<(u64, Vec<u8>)> = remaining_known
                .into_iter()
                .map(|(path, file_id)| (file_id, path))
                .collect();
            for (file_id, path) in rgy_index::kept::not_vanished(&known, &kept) {
                explicit_deleted.push(file_id);
                indexer.enqueue(rgy_core::traits::ChangeEvent {
                    kind: rgy_core::traits::ChangeKind::Deleted,
                    path: rgy_core::traits::PathBytes(path),
                    old_path: None,
                    file_id: Some(file_id),
                    seq: 0,
                    observed_ns: 0,
                });
            }
        }
    }

    // The files the user STARRED, which the walk under the root cannot
    // reach.
    //
    // A star is the launcher's bookmark and it may name a file anywhere on
    // the machine, so a starred path outside `root` is a file this walk
    // never meets. The index holds it anyway: it is enqueued with the same
    // change event a create would be, the coordinator hashes it, extracts
    // it, chunks it and embeds it, and the chunks are merged into the
    // published generation like any other file's.
    //
    // The set is the LAUNCHER's store (`stars.tsv`, read by `crate::stars`),
    // and its previous contents are the sidecar the last run wrote
    // (`rgy_index::kept`): that sidecar is what makes the work happen ONCE —
    // a path the index already holds is not enqueued again, so the second
    // run neither re-hashes nor re-embeds it.
    //
    // The three decisions this block makes are pure functions in
    // `rgy_index::kept`, each tested there without a coordinator, a
    // filesystem or a store:
    //   * `to_index`     — what to enqueue (not already held, and stat-able);
    //   * `not_vanished` — what the vanish answer must not delete;
    //   * `to_delete`    — what a star that went away takes with it.
    // `seen_stars` was loaded before the root walk so vanished checks could preserve stars.
    let previous_kept = rgy_index::kept::load_kept(&index_root).unwrap_or_else(|e| {
        // A sidecar that cannot be read is no kept paths, and the sync
        // still runs: a cache file is not a reason to stop indexing. The
        // line says so, because the next run will index the stars again.
        rgy_engine::errln!(
            "the starred paths the last run kept cannot be read ({}): {e}",
            rgy_index::kept::kept_path_in(&index_root).display()
        );
        Vec::new()
    });
    let held_for_index: &[(String, u64)] = if vectors_usable { &previous_kept } else { &[] };
    let to_index = rgy_index::kept::to_index(&kept, held_for_index, |path| {
        // The identity the change source would give the path: the platform
        // reads the file's metadata once, and a path the platform refuses
        // is not a file this run can index.
        let meta = rgy_platform::adapters::fs::stat_of(path.as_bytes()).ok()?;
        Some(rgy_platform::adapters::ids::file_id_of(
            &meta,
            path.as_bytes(),
        ))
    });
    // The paths this run puts in the index, for the sidecar the next run
    // reads: the ones whose indexing succeeded, plus the ones the last run
    // kept and the index still holds.
    let mut kept_now: rgy_index::kept::Kept = if vectors_usable {
        previous_kept.clone()
    } else {
        Vec::new()
    };
    let mut attempted_kept: Vec<(String, u64)> = Vec::new();
    let mut queued_any = !to_index.is_empty();
    for (path, file_id) in &to_index {
        indexer.enqueue(rgy_core::traits::ChangeEvent {
            kind: rgy_core::traits::ChangeKind::Created,
            path: rgy_core::traits::PathBytes(path.as_bytes().to_vec()),
            old_path: None,
            file_id: Some(*file_id),
            seq: 0,
            observed_ns: 0,
        });
        attempted_kept.push((path.clone(), *file_id));
    }

    // Re-check held starred files (especially outside root, or during
    // on-demand sync before retrieval) so edits to starred files update the
    // index even when PollingSource never visits them.
    if vectors_usable {
        let folded_kept: Vec<String> = kept.iter().map(|p| rgy_index::kept::fold(p)).collect();
        for (had, old_id) in &previous_kept {
            if !folded_kept.iter().any(|k| k == &rgy_index::kept::fold(had)) {
                continue;
            }
            if walk_root && is_under_root(&root, had) {
                continue;
            }
            let Ok(meta) = rgy_platform::adapters::fs::stat_of(had.as_bytes()) else {
                continue;
            };
            let new_id = rgy_platform::adapters::ids::file_id_of(&meta, had.as_bytes());
            let sig = rgy_core::hash::metadata_signature(
                meta.size,
                meta.mtime_ns,
                meta.ctime_ns,
                meta.mode,
                meta.volume_id,
                meta.file_number,
            );
            if new_id != *old_id {
                if previous_indexed.contains_key(old_id) {
                    explicit_deleted.push(*old_id);
                    indexer.enqueue(rgy_core::traits::ChangeEvent {
                        kind: rgy_core::traits::ChangeKind::Deleted,
                        path: rgy_core::traits::PathBytes(had.as_bytes().to_vec()),
                        old_path: None,
                        file_id: Some(*old_id),
                        seq: 0,
                        observed_ns: 0,
                    });
                }
                let folded = rgy_index::kept::fold(had);
                kept_now.retain(|(p, _)| rgy_index::kept::fold(p) != folded);
                indexer.enqueue(rgy_core::traits::ChangeEvent {
                    kind: rgy_core::traits::ChangeKind::Created,
                    path: rgy_core::traits::PathBytes(had.as_bytes().to_vec()),
                    old_path: None,
                    file_id: Some(new_id),
                    seq: 0,
                    observed_ns: 0,
                });
                attempted_kept.push((had.clone(), new_id));
                queued_any = true;
            } else if previous_indexed
                .get(old_id)
                .map(|file| file.metadata_signature)
                != Some(sig)
            {
                indexer.enqueue(rgy_core::traits::ChangeEvent {
                    kind: rgy_core::traits::ChangeKind::Modified,
                    path: rgy_core::traits::PathBytes(had.as_bytes().to_vec()),
                    old_path: None,
                    file_id: Some(*old_id),
                    seq: 0,
                    observed_ns: 0,
                });
                attempted_kept.push((had.clone(), *old_id));
                queued_any = true;
            }
        }
    }

    // The files that are GONE.
    //
    // The change source's history is a process's memory: it starts empty
    // on every run, so between two runs it never notices that a file
    // vanished. The INDEX knows -- it holds the path of every file it
    // indexed -- so those paths are handed over, and the files the tree
    // no longer holds are named as deletions.
    //
    // Without this the index keeps the terms, the chunks, the entities
    // and the vectors of a file that is gone, and it answers with it: a
    // reader who opens the result finds nothing there, and the tool said
    // the file was there.
    //
    // The KEPT paths are subtracted from the answer, and not from `known`:
    // the walk never reaches outside the root, so every starred path would
    // otherwise be named gone on the very next sync and its chunks dropped
    // -- the feature would undo itself. `known` stays the index's own
    // records, so a file under the root that is both indexed and gone is
    // still deleted.
    // Starred files outside `root` were handled above; deletions from `walk_root` were already enqueued.
    // A star the user took away takes its records with it when it lives
    // outside the root (or no longer exists on disk). A live file inside
    // the root belongs to the root walk and stays indexed even after the
    // star is removed.
    let mut kept_removed = false;
    for (path, file_id) in rgy_index::kept::to_delete(&previous_kept, &kept) {
        let folded_path = rgy_index::kept::fold(&path);
        kept_now.retain(|(had, id)| rgy_index::kept::fold(had) != folded_path || *id != file_id);
        kept_removed = true;
        let live_in_root = is_under_root(&root, &path)
            && rgy_platform::adapters::fs::stat_of(path.as_bytes()).is_ok();
        if !live_in_root {
            explicit_deleted.push(file_id);
            indexer.enqueue(rgy_core::traits::ChangeEvent {
                kind: rgy_core::traits::ChangeKind::Deleted,
                path: rgy_core::traits::PathBytes(path.into_bytes()),
                old_path: None,
                file_id: Some(file_id),
                seq: 0,
                observed_ns: 0,
            });
            queued_any = true;
        }
    }
    if !walk_root && !queued_any {
        if kept_removed && previous.is_some() {
            let mut sidecar = kept_now;
            sidecar.sort_by(|a, b| a.0.cmp(&b.0));
            let _ = rgy_index::kept::save_kept(&index_root, &sidecar);
        }
        return Ok(());
    }
    let mut last_logged = report.extracted + report.unchanged;
    while let Some(step) = indexer
        .step()
        .map_err(|e| format!("the indexer failed: {e}"))?
    {
        report.absorb(step);
        let done = report.extracted + report.unchanged;
        if !quiet && done >= last_logged + 2_000 {
            last_logged = done;
            rgy_engine::errln!(
                "sync: {} files processed ({} extracted, {} chunks)",
                done,
                report.extracted,
                report.chunks
            );
        }
    }
    for &id in indexer.indexed.keys() {
        reindexed_file_ids.insert(id);
    }
    for (path, file_id) in attempted_kept {
        if indexer.indexed.contains_key(&file_id) {
            let folded = rgy_index::kept::fold(&path);
            kept_now.retain(|(had, _)| rgy_index::kept::fold(had) != folded);
            kept_now.push((path, file_id));
        }
    }
    drop(previous_indexed);

    // Publish: either multi-shard (when mid-walk flushes occurred or the
    // previous generation was already sharded) or single-shard merge.
    let sharded_output = prev_sharded || flushed_shards_count > 0;
    let (published_files, published_chunks, published_embedded, manifest_refs) = if sharded_output {
        if !indexer.paths.is_empty() || !indexer.chunks.is_empty() || !indexer.entities.is_empty() {
            let seq = next_shard_seq;
            next_shard_seq = next_shard_seq
                .checked_add(1)
                .ok_or_else(|| String::from("shard sequence overflow"))?;
            let (refs, f_cnt, c_cnt, e_cnt) = flush_active_shard(
                &store,
                generation,
                seq,
                &mut indexer,
                streaming_bin.as_mut(),
                embedder.as_ref(),
                caps,
                &mut lang_counts,
            )?;
            flushed_refs.extend(refs);
            flushed_files += f_cnt;
            flushed_chunks += c_cnt;
            flushed_embedded += e_cnt;
            indexer.clear_shard();
        }
        let _ = next_shard_seq;
        drop(streaming_bin);
        drop(records);
        drop(states);

        let mut superseded_set = reindexed_file_ids;
        superseded_set.extend(indexer.deleted_files());
        superseded_set.extend(explicit_deleted);

        if let Some(prev_manifest) = previous.as_ref().filter(|_| vectors_usable) {
            carry_or_prune_previous_shards(
                &store,
                prev_manifest,
                &prev_seqs,
                generation,
                &superseded_set,
                &metadata_updates,
                caps,
                &mut lang_counts,
                &mut flushed_refs,
                &mut flushed_files,
                &mut flushed_chunks,
                &mut flushed_embedded,
            )?;
        }
        let _ = old_vectors;
        (
            flushed_files,
            flushed_chunks,
            flushed_embedded,
            flushed_refs,
        )
    } else {
        let _ = (
            flushed_refs,
            flushed_files,
            flushed_chunks,
            flushed_embedded,
            flushed_shards_count,
            next_shard_seq,
        );
        if let Some(bin) = streaming_bin.as_mut() {
            let mut dropped_rescore = bin.len() >= 2_000_000;
            let mut sink_err: Option<String> = None;
            for (chunk_id, vector) in indexer.vectors.drain(..) {
                insert_binary_vec(bin, chunk_id, &vector, &mut dropped_rescore, &mut sink_err);
            }
            if let Some(err) = sink_err {
                return Err(err);
            }
        }

        let new_lexical = indexer.lexical_payload();
        let new_text = std::mem::take(&mut indexer.text);
        let new_chunks = std::mem::take(&mut indexer.chunks);

        let old_lexical = previous
            .as_ref()
            .filter(|_| vectors_usable)
            .map(|m| segment_payload(&store, m, rgy_core::format::SegmentKind::Lexical, 0))
            .unwrap_or_default();
        let old_text = previous
            .as_ref()
            .filter(|_| vectors_usable)
            .map(|m| segment_payload(&store, m, rgy_core::format::SegmentKind::Document, TEXT_SEQ))
            .unwrap_or_default();
        let old_chunks = previous
            .as_ref()
            .filter(|_| vectors_usable)
            .map(|m| segment_payload(&store, m, rgy_core::format::SegmentKind::Chunk, 0))
            .unwrap_or_default();

        let mut superseded_set = reindexed_file_ids;
        superseded_set.extend(files_of(&new_lexical));
        superseded_set.extend(indexer.deleted_files());
        superseded_set.extend(explicit_deleted);
        let superseded: Vec<u64> = superseded_set.iter().copied().collect();

        let lexical = if old_lexical.is_empty() {
            new_lexical
        } else {
            let Ok(old_segment) = rgy_core::lexical::LexicalSegment::new(&old_lexical) else {
                return Err(String::from(
                    "the published lexical segment is not readable; the index must be rebuilt",
                ));
            };
            let Ok(new_segment) = rgy_core::lexical::LexicalSegment::new(&new_lexical) else {
                return Err(String::from("the new lexical segment is not readable"));
            };
            rgy_core::lexical::merge_segments(&old_segment, &new_segment, &superseded)
        };
        drop(old_lexical);

        let lexical_ref = store
            .write_segment_owned(
                generation,
                rgy_core::format::SegmentKind::Lexical,
                0,
                rgy_store::segment::SegmentBuilder::from_vec(
                    rgy_core::format::SegmentKind::Lexical,
                    generation,
                    lexical,
                    0,
                ),
            )
            .map_err(|e| format!("cannot write the lexical segment: {e}"))?;

        let mut chunks: Vec<rgy_core::format::ChunkRecord128> =
            Vec::with_capacity(old_chunks.as_chunks::<128>().0.len() + new_chunks.len());
        let mut superseded_old_chunk_ids: Vec<u64> = Vec::new();
        let mut old_record_count = 0usize;
        for record in old_chunks.as_chunks::<128>().0 {
            if record.len() != 128 {
                continue;
            }
            let Some(decoded) = rgy_core::format::ChunkRecord128::decode(record) else {
                continue;
            };
            old_record_count += 1;
            if superseded_set.contains(&decoded.file_id) {
                superseded_old_chunk_ids.push(decoded.chunk_id);
                continue;
            }
            chunks.push(decoded);
        }
        let everything_superseded =
            old_record_count > 0 && superseded_old_chunk_ids.len() == old_record_count;
        drop(old_chunks);

        let compacted_old_text = if superseded_old_chunk_ids.is_empty() {
            old_text
        } else {
            let mut next_text = Vec::new();
            let mut remapped: std::collections::HashMap<(u64, u32), u64> =
                std::collections::HashMap::new();
            for c in &mut chunks {
                let key = (c.text_offset, c.text_len);
                if let Some(&new_off) = remapped.get(&key) {
                    c.text_offset = new_off;
                    continue;
                }
                let start = c.text_offset as usize;
                let end = start.saturating_add(c.text_len as usize);
                if end <= old_text.len() {
                    let new_off = next_text.len() as u64;
                    next_text.extend_from_slice(&old_text[start..end]);
                    remapped.insert(key, new_off);
                    c.text_offset = new_off;
                }
            }
            next_text
        };
        let text_shift = compacted_old_text.len() as u64;
        for record in new_chunks {
            chunks.push(rgy_core::format::ChunkRecord128 {
                text_offset: record.text_offset + text_shift,
                ..record
            });
        }

        for c in &chunks {
            *lang_counts.entry(c.lang).or_insert(0) += 1;
        }

        let live_ids: Option<std::collections::BTreeSet<u64>> = if streaming_bin.is_none() {
            Some(chunks.iter().map(|record| record.chunk_id).collect())
        } else {
            None
        };

        let chunk_ref = {
            let mut chunk_bytes =
                Vec::with_capacity(chunks.len() * rgy_core::format::ChunkRecord128::LEN);
            for record in &chunks {
                chunk_bytes.extend_from_slice(&record.encode());
            }
            let chunk_count = chunks.len() as u64;
            drop(chunks);
            store
                .write_segment_owned(
                    generation,
                    rgy_core::format::SegmentKind::Chunk,
                    0,
                    rgy_store::segment::SegmentBuilder::from_vec(
                        rgy_core::format::SegmentKind::Chunk,
                        generation,
                        chunk_bytes,
                        chunk_count,
                    ),
                )
                .map_err(|e| format!("cannot write the chunk segment: {e}"))?
        };

        let text_ref = {
            let mut combined_text = compacted_old_text;
            if combined_text.is_empty() {
                combined_text = new_text;
            } else {
                combined_text.extend_from_slice(&new_text);
                drop(new_text);
            }
            store
                .write_segment_owned(
                    generation,
                    rgy_core::format::SegmentKind::Document,
                    TEXT_SEQ,
                    rgy_store::segment::SegmentBuilder::from_vec(
                        rgy_core::format::SegmentKind::Document,
                        generation,
                        combined_text,
                        0,
                    ),
                )
                .map_err(|e| format!("cannot write the text segment: {e}"))?
        };

        let (vector_bytes, embedded_live) = if let Some(new_bin) = streaming_bin.take() {
            let bin = if old_vectors.is_empty()
                || everything_superseded
                || !old_vectors.starts_with(b"RGBQ")
            {
                new_bin
            } else {
                let mut old_bin = rgy_ann::binary::BinaryIndex::from_bytes(&old_vectors, caps)
                    .map_err(|e| format!("the saved binary vector index is not readable: {e}"))?;
                for cid in &superseded_old_chunk_ids {
                    let _ = old_bin.delete(*cid);
                }
                old_bin
                    .append(&new_bin)
                    .map_err(|e| format!("cannot merge binary vector index: {e}"))?;
                if old_bin.len() >= 2_000_000 {
                    old_bin.drop_rescore_codes();
                }
                old_bin
            };
            let live = bin.len() as u64;
            (bin.to_bytes(), live)
        } else {
            let config = rgy_core::traits::AnnConfig {
                dim: embedder.dimensions() as u16,
                ..rgy_core::traits::AnnConfig::default()
            };
            let mut ann = if old_vectors.is_empty()
                || everything_superseded
                || old_vectors.starts_with(b"RGBQ")
            {
                rgy_ann::hnsw::Hnsw::new(config)
                    .map_err(|e| format!("cannot build the index: {e}"))?
            } else {
                rgy_ann::hnsw::Hnsw::from_bytes(&old_vectors)
                    .map_err(|e| format!("the saved vector index is not readable: {e}"))?
            };
            ann.set_caps(caps);
            for cid in &superseded_old_chunk_ids {
                let _ = ann.delete(*cid);
            }
            for (chunk_id, vector) in &indexer.vectors {
                ann.insert(*chunk_id, vector)
                    .map_err(|e| format!("cannot index a vector: {e}"))?;
            }

            let live_set = live_ids.as_ref().expect("live_ids computed for HNSW");
            let dead = ann.node_count() as u64 - ann.live_len();
            if dead >= COMPACT_MINIMUM && dead * 10 >= ann.node_count() as u64 {
                ann.compact(&|id| live_set.contains(&id))
                    .map_err(|e| format!("cannot compact the vector index: {e}"))?;
            }
            let live = ann.live_len();
            (ann.to_bytes(), live)
        };
        drop(old_vectors);
        let vector_ref = store
            .write_segment_owned(
                generation,
                rgy_core::format::SegmentKind::Vector,
                0,
                rgy_store::segment::SegmentBuilder::from_vec(
                    rgy_core::format::SegmentKind::Vector,
                    generation,
                    vector_bytes,
                    embedded_live,
                ),
            )
            .map_err(|e| format!("cannot write the vector segment: {e}"))?;

        let mut knowledge: Vec<rgy_core::format::FileKnowledge> = Vec::new();
        for file_id in indexer
            .definitions
            .keys()
            .chain(indexer.imports.keys())
            .copied()
            .collect::<std::collections::BTreeSet<u64>>()
        {
            knowledge.push(rgy_core::format::FileKnowledge {
                file_id,
                defines: indexer
                    .definitions
                    .get(&file_id)
                    .cloned()
                    .unwrap_or_default(),
                imports: indexer.imports.get(&file_id).cloned().unwrap_or_default(),
            });
        }

        let previous_entities = previous
            .as_ref()
            .filter(|_| vectors_usable)
            .map(|m| segment_payload(&store, m, rgy_core::format::SegmentKind::Entity, 0))
            .unwrap_or_default();
        let (old_records, old_values, old_knowledge) =
            rgy_core::format::decode_entity_segment(&previous_entities)
                .unwrap_or_else(|| (Vec::new(), Vec::new(), Vec::new()));
        drop(previous_entities);

        let mut ent_records = Vec::new();
        let any_ent_superseded = old_records
            .iter()
            .any(|r| superseded_set.contains(&r.file_id));
        let mut values = if !any_ent_superseded {
            for record in &old_records {
                ent_records.push(*record);
            }
            old_values
        } else {
            let mut compacted = Vec::new();
            let mut remapped: std::collections::HashMap<(u32, u16), u32> =
                std::collections::HashMap::new();
            for record in &old_records {
                if superseded_set.contains(&record.file_id) {
                    continue;
                }
                let key = (record.value_offset, record.value_len);
                let new_off = if let Some(&off) = remapped.get(&key) {
                    off
                } else {
                    let start = record.value_offset as usize;
                    let end = start.saturating_add(record.value_len as usize);
                    if end <= old_values.len() {
                        let off = compacted.len() as u32;
                        compacted.extend_from_slice(&old_values[start..end]);
                        remapped.insert(key, off);
                        off
                    } else {
                        record.value_offset
                    }
                };
                ent_records.push(rgy_core::format::EntityRecord {
                    value_offset: new_off,
                    ..*record
                });
            }
            compacted
        };
        let value_shift = values.len() as u32;
        let mut seen_knowledge: std::collections::HashSet<u64> =
            knowledge.iter().map(|f| f.file_id).collect();
        for file in old_knowledge {
            if superseded_set.contains(&file.file_id) {
                continue;
            }
            if seen_knowledge.insert(file.file_id) {
                knowledge.push(file);
            }
        }
        for record in &indexer.entities {
            ent_records.push(rgy_core::format::EntityRecord {
                value_offset: record.value_offset + value_shift,
                ..*record
            });
        }
        values.extend_from_slice(&indexer.entity_values);

        let entity_ref = {
            let entity_bytes =
                rgy_core::format::encode_entity_segment(&ent_records, &values, &knowledge);
            drop(ent_records);
            drop(values);
            drop(knowledge);
            store
                .write_segment_owned(
                    generation,
                    rgy_core::format::SegmentKind::Entity,
                    0,
                    rgy_store::segment::SegmentBuilder::from_vec(
                        rgy_core::format::SegmentKind::Entity,
                        generation,
                        entity_bytes,
                        0,
                    ),
                )
                .map_err(|e| format!("cannot write the entity segment: {e}"))?
        };

        let mut merged_records = indexer.file_records();
        let mut merged_states = indexer.file_states();
        let mut seen_files: std::collections::HashSet<u64> =
            merged_records.iter().map(|r| r.file_id).collect();
        for (fid, (path, indexed_meta)) in &metadata_updates {
            if superseded_set.contains(fid) || !seen_files.insert(*fid) {
                continue;
            }
            merged_records.push(rgy_core::format::FileRecord {
                file_id: *fid,
                path: path.clone(),
            });
            merged_states.push(rgy_core::format::FileState {
                file_id: *fid,
                content_hash: indexed_meta.decision.content_hash.0,
                metadata_signature: indexed_meta.metadata_signature,
                extractor_version: indexed_meta.decision.extractor_version,
                rules_hash: indexed_meta.decision.rules_hash,
                chunk_count: indexed_meta.chunk_count,
            });
        }
        for rec in records {
            if superseded_set.contains(&rec.file_id) || !seen_files.insert(rec.file_id) {
                continue;
            }
            merged_records.push(rec);
        }
        let mut seen_states: std::collections::HashSet<u64> =
            merged_states.iter().map(|s| s.file_id).collect();
        for st in states {
            if superseded_set.contains(&st.file_id) || !seen_states.insert(st.file_id) {
                continue;
            }
            merged_states.push(st);
        }

        let total_files = merged_records.len() as u64;
        let file_ref = store
            .write_segment_owned(
                generation,
                rgy_core::format::SegmentKind::Document,
                FILES_SEQ,
                rgy_store::segment::SegmentBuilder::from_vec(
                    rgy_core::format::SegmentKind::Document,
                    generation,
                    rgy_core::format::encode_file_records(&merged_records),
                    total_files,
                ),
            )
            .map_err(|e| format!("cannot write the file records: {e}"))?;

        let state_ref = store
            .write_segment_owned(
                generation,
                rgy_core::format::SegmentKind::Document,
                STATES_SEQ,
                rgy_store::segment::SegmentBuilder::from_vec(
                    rgy_core::format::SegmentKind::Document,
                    generation,
                    rgy_core::format::encode_file_states(&merged_states),
                    total_files,
                ),
            )
            .map_err(|e| format!("cannot write the file states: {e}"))?;

        let chunk_count = chunk_ref.record_count;
        (
            total_files,
            chunk_count,
            embedded_live,
            vec![
                chunk_ref,
                text_ref,
                lexical_ref,
                vector_ref,
                entity_ref,
                file_ref,
                state_ref,
            ],
        )
    };

    let mut manifest = rgy_store::manifest::Manifest::new(rgy_store::manifest::Manifest::head_for(
        generation,
        manifest_refs.len() as u64,
    ));
    manifest.head.eligible_chunks = published_chunks;
    manifest.head.embedded_chunks = published_embedded;
    manifest.head.last_full_scan = if walk_root {
        crate::now_secs()
    } else {
        previous.as_ref().map_or(0, |m| m.head.last_full_scan)
    };
    for reference in manifest_refs {
        manifest.push(reference);
    }
    store
        .publish(&manifest)
        .map_err(|e| format!("cannot publish the generation: {e}"))?;

    let model_id = embedder.model_id().to_string();
    let _ = std::fs::write(index_root.join("model.id"), &model_id);
    let lang_profile = rgy_core::lang::LangProfile::from_pairs(
        lang_counts
            .into_iter()
            .map(|(k, v)| (rgy_core::lang::LangId::from_u16(k), v)),
    );
    let _ = std::fs::write(
        index_root.join("lang_profile.tsv"),
        lang_profile.encode_tsv(),
    );

    // The kept paths, for the next run: the stars this run holds that the
    // index holds too — the ones it just enqueued, and the ones the last
    // run kept. Written AFTER the publish, so a crash between the two
    // leaves a list that under-claims rather than over-claims: a star the
    // list is missing is simply enqueued again next run.
    //
    // The list is what makes "indexed once" true: the next run sees every
    // kept path here and enqueues nothing for it.
    //
    // A star the index does NOT hold — the file was renamed since the last
    // run, or it could not be read — is written only when the last run's
    // sidecar still names it. A path in the sidecar is the claim "the
    // index has this file", and a path nothing claims is re-indexed next
    // run instead of being skipped.
    let mut sidecar = rgy_index::kept::kept_paths(&kept)
        .into_iter()
        .filter_map(|path| {
            let folded = rgy_index::kept::fold(&path);
            kept_now
                .iter()
                .find(|(had, _)| rgy_index::kept::fold(had) == folded)
                .map(|(_, id)| (path, *id))
        })
        .collect::<Vec<(String, u64)>>();
    sidecar.sort_by(|a, b| a.0.cmp(&b.0));
    if let Err(e) = rgy_index::kept::save_kept(&index_root, &sidecar) {
        // A sidecar that cannot be written costs the next run the work of
        // indexing the stars again -- and nothing else. The index itself
        // is published and correct.
        rgy_engine::errln!(
            "the kept paths cannot be written ({}): {e}; the next sync indexes the stars again",
            rgy_index::kept::kept_path_in(&index_root).display()
        );
    }

    if let Some(ref tv_path) = sync_tv_dir {
        let profile = opts
            .exclude_profile
            .as_deref()
            .and_then(rgy_discovery::ignore::ExclusionProfile::parse)
            .unwrap_or(rgy_discovery::ignore::ExclusionProfile::Dev);
        let mut tv_globs = profile.tv_exclude_globs();
        for pat in &opts.excludes {
            let trimmed = pat.trim();
            if !trimmed.is_empty() {
                if trimmed.starts_with('!') {
                    tv_globs.push(trimmed.to_string());
                } else {
                    tv_globs.push(format!("!{trimmed}"));
                }
            }
        }
        let tv_cfg = rgx_core::tv_runtime::BuildConfig {
            gitignore: opts.gitignore,
            follow_symlinks: !opts.no_symlinks,
            globs: tv_globs,
            ..rgx_core::tv_runtime::BuildConfig::default()
        };
        if tv_path.join("manifest.tvm").is_file() {
            rgx_core::tv_runtime::update_store(&root, tv_path, &tv_cfg).map_err(|e| {
                format!("cannot update TV pack store at {}: {e}", tv_path.display())
            })?;
            if let Ok(Some(cstats)) = rgx_core::tv_runtime::compact_store_if_worth_it(tv_path)
                && !quiet
            {
                rgy_engine::errln!(
                    "sync: compacted TV store at {} ({} packs removed, reclaimed {} bytes)",
                    tv_path.display(),
                    cstats.packs_removed,
                    cstats.reclaimed()
                );
            }
        } else {
            std::fs::create_dir_all(tv_path)
                .map_err(|e| format!("cannot create TV store dir {}: {e}", tv_path.display()))?;
            rgx_core::tv_runtime::build_store(&root, tv_path, &tv_cfg)
                .map_err(|e| format!("cannot build TV pack store at {}: {e}", tv_path.display()))?;
        }
    }

    if !quiet {
        if opts.json {
            rgy_engine::outln!(
                "{}",
                rgy_cli::to_json_string(&rgy_proto::Json::Obj(vec![
                    ("schema".into(), rgy_proto::Json::Str("rgy.sync.v1".into())),
                    ("generation".into(), rgy_proto::Json::Num(generation as f64)),
                    ("files".into(), rgy_proto::Json::Num(published_files as f64)),
                    (
                        "chunks".into(),
                        rgy_proto::Json::Num(published_chunks as f64)
                    ),
                    ("events".into(), rgy_proto::Json::Num(report.events as f64)),
                    // How many files were EXTRACTED. The design's criterion is
                    // "1-file change in a 250 k-file corpus ⇒ ≤ 1 extract
                    // (instrumented counter, no whole-volume reindex)", and a
                    // counter nobody can read is a criterion nobody can check.
                    (
                        "extracted".into(),
                        rgy_proto::Json::Num(report.extracted as f64)
                    ),
                ]))
            );
        } else {
            rgy_engine::outln!(
                "indexed {} files ({} unchanged) into {} chunks ({} extracted), generation {generation}",
                published_files,
                report.unchanged,
                published_chunks,
                report.extracted,
            );
        }
    }
    Ok(())
}

/// Write all 7 segment files for the currently buffered shard in `indexer` and return its references + counts.
#[allow(clippy::too_many_arguments)]
fn flush_active_shard<E: core::fmt::Display + 'static, X: core::fmt::Display + 'static>(
    store: &rgy_store::store::Store,
    generation: u64,
    shard_seq: u16,
    indexer: &mut rgy_index::coordinator::Coordinator<'_, E, X>,
    bin_opt: Option<&mut rgy_ann::binary::BinaryIndex>,
    embedder: &dyn Embedder,
    caps: rgy_ann::quant::distance::SimdCaps,
    lang_counts: &mut std::collections::BTreeMap<u16, u64>,
) -> Result<(Vec<rgy_core::format::SegmentRef>, u64, u64, u64), String> {
    use rgy_core::format::SegmentKind;
    use rgy_store::segment::SegmentBuilder;

    let lexical = indexer.lexical_payload();
    let lexical_ref = store
        .write_segment_owned(
            generation,
            SegmentKind::Lexical,
            shard_seq,
            SegmentBuilder::from_vec(SegmentKind::Lexical, generation, lexical, 0),
        )
        .map_err(|e| format!("cannot write lexical shard {shard_seq}: {e}"))?;

    let shard_chunks = std::mem::take(&mut indexer.chunks);
    let chunk_count = shard_chunks.len() as u64;
    let mut chunk_bytes =
        Vec::with_capacity(shard_chunks.len() * rgy_core::format::ChunkRecord128::LEN);
    for record in &shard_chunks {
        *lang_counts.entry(record.lang).or_insert(0) += 1;
        chunk_bytes.extend_from_slice(&record.encode());
    }
    drop(shard_chunks);
    let chunk_ref = store
        .write_segment_owned(
            generation,
            SegmentKind::Chunk,
            shard_seq,
            SegmentBuilder::from_vec(SegmentKind::Chunk, generation, chunk_bytes, chunk_count),
        )
        .map_err(|e| format!("cannot write chunk shard {shard_seq}: {e}"))?;

    let text_bytes = std::mem::take(&mut indexer.text);
    let text_ref = store
        .write_segment_owned(
            generation,
            SegmentKind::Document,
            text_seq_for(shard_seq),
            SegmentBuilder::from_vec(SegmentKind::Document, generation, text_bytes, 0),
        )
        .map_err(|e| format!("cannot write text shard {shard_seq}: {e}"))?;

    let (vector_bytes, embedded_live) = if let Some(bin) = bin_opt {
        let mut dropped_rescore = bin.len() >= 2_000_000;
        let mut sink_err: Option<String> = None;
        for (cid, vec) in indexer.vectors.drain(..) {
            insert_binary_vec(bin, cid, &vec, &mut dropped_rescore, &mut sink_err);
        }
        if let Some(err) = sink_err {
            return Err(err);
        }
        let live = bin.len() as u64;
        (bin.to_bytes(), live)
    } else {
        let config = rgy_core::traits::AnnConfig {
            dim: embedder.dimensions() as u16,
            ..rgy_core::traits::AnnConfig::default()
        };
        let mut ann = rgy_ann::hnsw::Hnsw::new(config)
            .map_err(|e| format!("cannot build vector shard {shard_seq}: {e}"))?;
        ann.set_caps(caps);
        for (chunk_id, vector) in indexer.vectors.drain(..) {
            ann.insert(chunk_id, &vector)
                .map_err(|e| format!("cannot index vector in shard {shard_seq}: {e}"))?;
        }
        let live = ann.live_len();
        (ann.to_bytes(), live)
    };
    let vector_ref = store
        .write_segment_owned(
            generation,
            SegmentKind::Vector,
            shard_seq,
            SegmentBuilder::from_vec(SegmentKind::Vector, generation, vector_bytes, embedded_live),
        )
        .map_err(|e| format!("cannot write vector shard {shard_seq}: {e}"))?;

    let mut knowledge: Vec<rgy_core::format::FileKnowledge> = Vec::new();
    for file_id in indexer
        .definitions
        .keys()
        .chain(indexer.imports.keys())
        .copied()
        .collect::<std::collections::BTreeSet<u64>>()
    {
        knowledge.push(rgy_core::format::FileKnowledge {
            file_id,
            defines: indexer
                .definitions
                .get(&file_id)
                .cloned()
                .unwrap_or_default(),
            imports: indexer.imports.get(&file_id).cloned().unwrap_or_default(),
        });
    }
    let entity_bytes = rgy_core::format::encode_entity_segment(
        &indexer.entities,
        &indexer.entity_values,
        &knowledge,
    );
    drop(knowledge);
    let entity_ref = store
        .write_segment_owned(
            generation,
            SegmentKind::Entity,
            shard_seq,
            SegmentBuilder::from_vec(SegmentKind::Entity, generation, entity_bytes, 0),
        )
        .map_err(|e| format!("cannot write entity shard {shard_seq}: {e}"))?;

    let records = indexer.file_records();
    let file_count = records.len() as u64;
    let file_ref = store
        .write_segment_owned(
            generation,
            SegmentKind::Document,
            files_seq_for(shard_seq),
            SegmentBuilder::from_vec(
                SegmentKind::Document,
                generation,
                rgy_core::format::encode_file_records(&records),
                file_count,
            ),
        )
        .map_err(|e| format!("cannot write file shard {shard_seq}: {e}"))?;

    let states = indexer.file_states();
    let state_ref = store
        .write_segment_owned(
            generation,
            SegmentKind::Document,
            states_seq_for(shard_seq),
            SegmentBuilder::from_vec(
                SegmentKind::Document,
                generation,
                rgy_core::format::encode_file_states(&states),
                file_count,
            ),
        )
        .map_err(|e| format!("cannot write state shard {shard_seq}: {e}"))?;

    Ok((
        vec![
            chunk_ref,
            text_ref,
            lexical_ref,
            vector_ref,
            entity_ref,
            file_ref,
            state_ref,
        ],
        file_count,
        chunk_count,
        embedded_live,
    ))
}

fn find_shard_ref(
    manifest: &rgy_store::manifest::Manifest,
    kind: rgy_core::format::SegmentKind,
    seq: u16,
) -> Option<rgy_core::format::SegmentRef> {
    manifest.segments_of(kind).find(|r| r.seq == seq).copied()
}

type ShardLangKey = (u64, u16, u32);
type ShardLangEntry = (u64, Vec<(u16, u64)>);

fn load_shard_lang_cache(
    root: &std::path::Path,
) -> std::collections::HashMap<ShardLangKey, ShardLangEntry> {
    let mut map = std::collections::HashMap::new();
    let Ok(raw) = std::fs::read_to_string(root.join("shard_lang_counts.tsv")) else {
        return map;
    };
    for line in raw.lines() {
        let mut parts = line.split('\t');
        let (Some(gen_s), Some(seq_s), Some(crc_s), Some(cnt_s)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Ok(generation), Ok(seq), Ok(crc), Ok(cnt)) = (
            gen_s.parse::<u64>(),
            seq_s.parse::<u16>(),
            crc_s.parse::<u32>(),
            cnt_s.parse::<u64>(),
        ) else {
            continue;
        };
        let mut langs = Vec::new();
        if let Some(pairs) = parts.next() {
            for kv in pairs.split(',') {
                if let Some((l_s, c_s)) = kv.split_once(':')
                    && let (Ok(l), Ok(c)) = (l_s.parse::<u16>(), c_s.parse::<u64>())
                {
                    langs.push((l, c));
                }
            }
        }
        map.insert((generation, seq, crc), (cnt, langs));
    }
    map
}

fn save_shard_lang_cache(
    root: &std::path::Path,
    cache: &std::collections::HashMap<ShardLangKey, ShardLangEntry>,
) {
    let mut out = String::new();
    let mut entries: Vec<(&ShardLangKey, &ShardLangEntry)> = cache.iter().collect();
    entries.sort_by_key(|(k, _)| *k);
    for ((generation, seq, crc), (cnt, langs)) in entries {
        use std::fmt::Write as _;
        let _ = write!(out, "{generation}\t{seq}\t{crc}\t{cnt}\t");
        for (i, (l, c)) in langs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{l}:{c}");
        }
        out.push('\n');
    }
    let tmp = root.join("shard_lang_counts.tsv.tmp");
    if std::fs::write(&tmp, out).is_ok() {
        let _ = std::fs::rename(&tmp, root.join("shard_lang_counts.tsv"));
    }
}

/// Carry untouched previous shards by reference, or prune/compact modified shards one at a time.
#[allow(clippy::too_many_arguments)]
fn carry_or_prune_previous_shards(
    store: &rgy_store::store::Store,
    prev: &rgy_store::manifest::Manifest,
    prev_seqs: &[u16],
    generation: u64,
    superseded_set: &std::collections::HashSet<u64>,
    metadata_updates: &std::collections::HashMap<
        u64,
        (Vec<u8>, rgy_index::coordinator::IndexedFile),
    >,
    caps: rgy_ann::quant::distance::SimdCaps,
    lang_counts: &mut std::collections::BTreeMap<u16, u64>,
    out_refs: &mut Vec<rgy_core::format::SegmentRef>,
    out_files: &mut u64,
    out_chunks: &mut u64,
    out_embedded: &mut u64,
) -> Result<(), String> {
    use rgy_core::format::SegmentKind;
    use rgy_store::segment::SegmentBuilder;

    let mut shard_lang_cache = load_shard_lang_cache(&store.layout().root);
    let mut shard_lang_dirty = false;

    let mut read_or_cached_shard_langs = |chunk_ref: rgy_core::format::SegmentRef,
                                          seq: u16,
                                          counts: &mut std::collections::BTreeMap<u16, u64>|
     -> Result<u64, String> {
        let key = (chunk_ref.generation, chunk_ref.seq, chunk_ref.crc32);
        if let Some((cnt, langs)) = shard_lang_cache.get(&key) {
            for &(l, c) in langs {
                *counts.entry(l).or_insert(0) += c;
            }
            return Ok(*cnt);
        }
        let chunk_bytes = store
            .read_segment_payload(chunk_ref.generation, chunk_ref.kind, chunk_ref.seq)
            .map_err(|e| format!("cannot read chunk shard {seq}: {e}"))?;
        let mut chunk_count = 0u64;
        let mut local: std::collections::BTreeMap<u16, u64> = std::collections::BTreeMap::new();
        for record in chunk_bytes.as_chunks::<128>().0 {
            if let Some(decoded) = rgy_core::format::ChunkRecord128::decode(record) {
                *local.entry(decoded.lang).or_insert(0) += 1;
                chunk_count += 1;
            }
        }
        for (l, c) in &local {
            *counts.entry(*l).or_insert(0) += *c;
        }
        shard_lang_cache.insert(key, (chunk_count, local.into_iter().collect()));
        shard_lang_dirty = true;
        Ok(chunk_count)
    };

    for &seq in prev_seqs {
        let Some(old_file_ref) = find_shard_ref(prev, SegmentKind::Document, files_seq_for(seq))
        else {
            continue;
        };
        let Some(old_chunk_ref) = find_shard_ref(prev, SegmentKind::Chunk, seq) else {
            continue;
        };
        let Some(old_lex_ref) = find_shard_ref(prev, SegmentKind::Lexical, seq) else {
            continue;
        };
        let Some(old_text_ref) = find_shard_ref(prev, SegmentKind::Document, text_seq_for(seq))
        else {
            continue;
        };
        let Some(old_vec_ref) = find_shard_ref(prev, SegmentKind::Vector, seq) else {
            continue;
        };
        let Some(old_ent_ref) = find_shard_ref(prev, SegmentKind::Entity, seq) else {
            continue;
        };
        let Some(old_state_ref) = find_shard_ref(prev, SegmentKind::Document, states_seq_for(seq))
        else {
            continue;
        };

        let file_bytes = store
            .read_segment_payload(old_file_ref.generation, old_file_ref.kind, old_file_ref.seq)
            .map_err(|e| format!("cannot read file shard {seq}: {e}"))?;
        let old_file_records = rgy_core::format::decode_file_records(&file_bytes)
            .ok_or_else(|| format!("malformed file records in shard {seq}"))?;
        drop(file_bytes);

        let any_superseded = old_file_records
            .iter()
            .any(|r| superseded_set.contains(&r.file_id));
        let any_meta = old_file_records
            .iter()
            .any(|r| metadata_updates.contains_key(&r.file_id));

        if !any_superseded && !any_meta {
            let chunk_count = read_or_cached_shard_langs(old_chunk_ref, seq, lang_counts)?;

            let embedded_count = if chunk_count == 0 {
                0
            } else if old_vec_ref.record_count > 0 {
                old_vec_ref.record_count
            } else {
                let vec_bytes = store
                    .read_segment_payload(old_vec_ref.generation, old_vec_ref.kind, old_vec_ref.seq)
                    .map_err(|e| format!("cannot read vector shard {seq}: {e}"))?;
                if vec_bytes.starts_with(b"RGBQ") {
                    rgy_ann::binary::BinaryIndex::from_bytes(&vec_bytes, caps)
                        .map(|b| b.len() as u64)
                        .unwrap_or(0)
                } else {
                    rgy_ann::hnsw::Hnsw::from_bytes(&vec_bytes)
                        .map(|h| h.live_len())
                        .unwrap_or(0)
                }
            };

            *out_files += old_file_records.len() as u64;
            *out_chunks += chunk_count;
            *out_embedded += embedded_count;
            out_refs.push(old_chunk_ref);
            out_refs.push(old_text_ref);
            out_refs.push(old_lex_ref);
            out_refs.push(old_vec_ref);
            out_refs.push(old_ent_ref);
            out_refs.push(old_file_ref);
            out_refs.push(old_state_ref);
            continue;
        }

        if !any_superseded && any_meta {
            let chunk_count = read_or_cached_shard_langs(old_chunk_ref, seq, lang_counts)?;

            let mut updated_records = old_file_records;
            for rec in &mut updated_records {
                if let Some((path, _)) = metadata_updates.get(&rec.file_id) {
                    rec.path = path.clone();
                }
            }
            let state_bytes = store
                .read_segment_payload(
                    old_state_ref.generation,
                    old_state_ref.kind,
                    old_state_ref.seq,
                )
                .map_err(|e| format!("cannot read state shard {seq}: {e}"))?;
            let mut updated_states = rgy_core::format::decode_file_states(&state_bytes)
                .ok_or_else(|| format!("malformed file states in shard {seq}"))?;
            drop(state_bytes);
            for st in &mut updated_states {
                if let Some((_, indexed_meta)) = metadata_updates.get(&st.file_id) {
                    st.metadata_signature = indexed_meta.metadata_signature;
                    st.content_hash = indexed_meta.decision.content_hash.0;
                    st.extractor_version = indexed_meta.decision.extractor_version;
                    st.rules_hash = indexed_meta.decision.rules_hash;
                    st.chunk_count = indexed_meta.chunk_count;
                }
            }

            let file_count = updated_records.len() as u64;
            let new_file_ref = store
                .write_segment_owned(
                    generation,
                    SegmentKind::Document,
                    files_seq_for(seq),
                    SegmentBuilder::from_vec(
                        SegmentKind::Document,
                        generation,
                        rgy_core::format::encode_file_records(&updated_records),
                        file_count,
                    ),
                )
                .map_err(|e| format!("cannot rewrite file shard {seq}: {e}"))?;
            let new_state_ref = store
                .write_segment_owned(
                    generation,
                    SegmentKind::Document,
                    states_seq_for(seq),
                    SegmentBuilder::from_vec(
                        SegmentKind::Document,
                        generation,
                        rgy_core::format::encode_file_states(&updated_states),
                        file_count,
                    ),
                )
                .map_err(|e| format!("cannot rewrite state shard {seq}: {e}"))?;

            let embedded_count = if chunk_count == 0 {
                0
            } else if old_vec_ref.record_count > 0 {
                old_vec_ref.record_count
            } else {
                let vec_bytes = store
                    .read_segment_payload(old_vec_ref.generation, old_vec_ref.kind, old_vec_ref.seq)
                    .map_err(|e| format!("cannot read vector shard {seq}: {e}"))?;
                if vec_bytes.starts_with(b"RGBQ") {
                    rgy_ann::binary::BinaryIndex::from_bytes(&vec_bytes, caps)
                        .map(|b| b.len() as u64)
                        .unwrap_or(0)
                } else {
                    rgy_ann::hnsw::Hnsw::from_bytes(&vec_bytes)
                        .map(|h| h.live_len())
                        .unwrap_or(0)
                }
            };

            *out_files += file_count;
            *out_chunks += chunk_count;
            *out_embedded += embedded_count;
            out_refs.push(old_chunk_ref);
            out_refs.push(old_text_ref);
            out_refs.push(old_lex_ref);
            out_refs.push(old_vec_ref);
            out_refs.push(old_ent_ref);
            out_refs.push(new_file_ref);
            out_refs.push(new_state_ref);
            continue;
        }

        // At least one file in this shard was superseded or deleted.
        let mut remaining_records = Vec::with_capacity(old_file_records.len());
        let mut shard_superseded = Vec::new();
        for mut rec in old_file_records {
            if superseded_set.contains(&rec.file_id) {
                shard_superseded.push(rec.file_id);
                continue;
            }
            if let Some((path, _)) = metadata_updates.get(&rec.file_id) {
                rec.path = path.clone();
            }
            remaining_records.push(rec);
        }
        if remaining_records.is_empty() {
            continue;
        }
        shard_superseded.sort_unstable();
        shard_superseded.dedup();
        let file_count = remaining_records.len() as u64;

        let new_file_ref = store
            .write_segment_owned(
                generation,
                SegmentKind::Document,
                files_seq_for(seq),
                SegmentBuilder::from_vec(
                    SegmentKind::Document,
                    generation,
                    rgy_core::format::encode_file_records(&remaining_records),
                    file_count,
                ),
            )
            .map_err(|e| format!("cannot write pruned file shard {seq}: {e}"))?;
        drop(remaining_records);

        let state_bytes = store
            .read_segment_payload(
                old_state_ref.generation,
                old_state_ref.kind,
                old_state_ref.seq,
            )
            .map_err(|e| format!("cannot read state shard {seq}: {e}"))?;
        let old_states = rgy_core::format::decode_file_states(&state_bytes)
            .ok_or_else(|| format!("malformed file states in shard {seq}"))?;
        drop(state_bytes);
        let mut remaining_states = Vec::with_capacity(old_states.len());
        for mut st in old_states {
            if superseded_set.contains(&st.file_id) {
                continue;
            }
            if let Some((_, indexed_meta)) = metadata_updates.get(&st.file_id) {
                st.metadata_signature = indexed_meta.metadata_signature;
                st.content_hash = indexed_meta.decision.content_hash.0;
                st.extractor_version = indexed_meta.decision.extractor_version;
                st.rules_hash = indexed_meta.decision.rules_hash;
                st.chunk_count = indexed_meta.chunk_count;
            }
            remaining_states.push(st);
        }
        let new_state_ref = store
            .write_segment_owned(
                generation,
                SegmentKind::Document,
                states_seq_for(seq),
                SegmentBuilder::from_vec(
                    SegmentKind::Document,
                    generation,
                    rgy_core::format::encode_file_states(&remaining_states),
                    file_count,
                ),
            )
            .map_err(|e| format!("cannot write pruned state shard {seq}: {e}"))?;
        drop(remaining_states);

        let old_lex_bytes = store
            .read_segment_payload(old_lex_ref.generation, old_lex_ref.kind, old_lex_ref.seq)
            .map_err(|e| format!("cannot read lexical shard {seq}: {e}"))?;
        let Ok(old_lex) = rgy_core::lexical::LexicalSegment::new(&old_lex_bytes) else {
            return Err(format!("lexical shard {seq} is not readable"));
        };
        let empty_lex_bytes =
            rgy_core::lexical::LexicalBuilder::new(rgy_core::bm25::Bm25::DEFAULT).finish();
        let Ok(empty_lex) = rgy_core::lexical::LexicalSegment::new(&empty_lex_bytes) else {
            return Err(String::from("empty lexical build failed"));
        };
        let pruned_lex = rgy_core::lexical::merge_segments(&old_lex, &empty_lex, &shard_superseded);
        drop(old_lex_bytes);
        let new_lex_ref = store
            .write_segment_owned(
                generation,
                SegmentKind::Lexical,
                seq,
                SegmentBuilder::from_vec(SegmentKind::Lexical, generation, pruned_lex, 0),
            )
            .map_err(|e| format!("cannot write pruned lexical shard {seq}: {e}"))?;

        let old_chunk_bytes = store
            .read_segment_payload(
                old_chunk_ref.generation,
                old_chunk_ref.kind,
                old_chunk_ref.seq,
            )
            .map_err(|e| format!("cannot read chunk shard {seq}: {e}"))?;
        let old_text_bytes = store
            .read_segment_payload(old_text_ref.generation, old_text_ref.kind, old_text_ref.seq)
            .map_err(|e| format!("cannot read text shard {seq}: {e}"))?;
        let mut kept_chunks = Vec::with_capacity(old_chunk_bytes.as_chunks::<128>().0.len());
        let mut compacted_text = Vec::with_capacity(old_text_bytes.len());
        let mut dead_chunk_ids = Vec::new();
        for raw in old_chunk_bytes.as_chunks::<128>().0 {
            let Some(decoded) = rgy_core::format::ChunkRecord128::decode(raw) else {
                continue;
            };
            if superseded_set.contains(&decoded.file_id) {
                dead_chunk_ids.push(decoded.chunk_id);
                continue;
            }
            *lang_counts.entry(decoded.lang).or_insert(0) += 1;
            let start = decoded.text_offset as usize;
            let len = decoded.text_len as usize;
            let new_off = compacted_text.len() as u64;
            let actual_len =
                if let Some(slice) = old_text_bytes.get(start..start.saturating_add(len)) {
                    compacted_text.extend_from_slice(slice);
                    slice.len() as u32
                } else {
                    0
                };
            kept_chunks.push(rgy_core::format::ChunkRecord128 {
                text_offset: new_off,
                text_len: actual_len,
                ..decoded
            });
        }
        drop(old_chunk_bytes);
        drop(old_text_bytes);

        let live_set: std::collections::BTreeSet<u64> =
            kept_chunks.iter().map(|c| c.chunk_id).collect();
        let chunk_count = kept_chunks.len() as u64;
        let mut chunk_bytes =
            Vec::with_capacity(kept_chunks.len() * rgy_core::format::ChunkRecord128::LEN);
        for rec in &kept_chunks {
            chunk_bytes.extend_from_slice(&rec.encode());
        }
        drop(kept_chunks);
        let new_chunk_ref = store
            .write_segment_owned(
                generation,
                SegmentKind::Chunk,
                seq,
                SegmentBuilder::from_vec(SegmentKind::Chunk, generation, chunk_bytes, chunk_count),
            )
            .map_err(|e| format!("cannot write pruned chunk shard {seq}: {e}"))?;
        let new_text_ref = store
            .write_segment_owned(
                generation,
                SegmentKind::Document,
                text_seq_for(seq),
                SegmentBuilder::from_vec(SegmentKind::Document, generation, compacted_text, 0),
            )
            .map_err(|e| format!("cannot write pruned text shard {seq}: {e}"))?;

        let old_vec_bytes = store
            .read_segment_payload(old_vec_ref.generation, old_vec_ref.kind, old_vec_ref.seq)
            .map_err(|e| format!("cannot read vector shard {seq}: {e}"))?;
        let (pruned_vec_bytes, embedded_live) = if old_vec_bytes.starts_with(b"RGBQ") {
            let mut bin = rgy_ann::binary::BinaryIndex::from_bytes(&old_vec_bytes, caps)
                .map_err(|e| format!("vector shard {seq} is not readable: {e}"))?;
            for cid in &dead_chunk_ids {
                let _ = bin.delete(*cid);
            }
            let live = bin.len() as u64;
            (bin.to_bytes(), live)
        } else {
            let mut ann = rgy_ann::hnsw::Hnsw::from_bytes(&old_vec_bytes)
                .map_err(|e| format!("hnsw vector shard {seq} is not readable: {e}"))?;
            ann.set_caps(caps);
            for cid in &dead_chunk_ids {
                let _ = ann.delete(*cid);
            }
            let dead = ann.node_count() as u64 - ann.live_len();
            if dead >= COMPACT_MINIMUM && dead * 10 >= ann.node_count() as u64 {
                ann.compact(&|id| live_set.contains(&id))
                    .map_err(|e| format!("cannot compact vector shard {seq}: {e}"))?;
            }
            let live = ann.live_len();
            (ann.to_bytes(), live)
        };
        drop(old_vec_bytes);
        let new_vec_ref = store
            .write_segment_owned(
                generation,
                SegmentKind::Vector,
                seq,
                SegmentBuilder::from_vec(
                    SegmentKind::Vector,
                    generation,
                    pruned_vec_bytes,
                    embedded_live,
                ),
            )
            .map_err(|e| format!("cannot write pruned vector shard {seq}: {e}"))?;

        let old_ent_bytes = store
            .read_segment_payload(old_ent_ref.generation, old_ent_ref.kind, old_ent_ref.seq)
            .map_err(|e| format!("cannot read entity shard {seq}: {e}"))?;
        let (old_ent_records, old_ent_values, old_ent_knowledge) =
            rgy_core::format::decode_entity_segment(&old_ent_bytes)
                .unwrap_or_else(|| (Vec::new(), Vec::new(), Vec::new()));
        drop(old_ent_bytes);
        let old_ent_len = old_ent_records.len();
        let mut kept_ent_records: Vec<_> = old_ent_records
            .into_iter()
            .filter(|r| !superseded_set.contains(&r.file_id))
            .collect();
        let kept_ent_values = if kept_ent_records.len() == old_ent_len {
            old_ent_values
        } else {
            let mut compacted = Vec::new();
            let mut remapped: std::collections::HashMap<(u32, u16), u32> =
                std::collections::HashMap::new();
            for rec in &mut kept_ent_records {
                let key = (rec.value_offset, rec.value_len);
                let new_off = if let Some(&off) = remapped.get(&key) {
                    off
                } else {
                    let start = rec.value_offset as usize;
                    let end = start.saturating_add(rec.value_len as usize);
                    if end <= old_ent_values.len() {
                        let off = compacted.len() as u32;
                        compacted.extend_from_slice(&old_ent_values[start..end]);
                        remapped.insert(key, off);
                        off
                    } else {
                        rec.value_offset
                    }
                };
                rec.value_offset = new_off;
            }
            compacted
        };
        let kept_ent_knowledge: Vec<_> = old_ent_knowledge
            .into_iter()
            .filter(|k| !superseded_set.contains(&k.file_id))
            .collect();
        let new_ent_bytes = rgy_core::format::encode_entity_segment(
            &kept_ent_records,
            &kept_ent_values,
            &kept_ent_knowledge,
        );
        drop(kept_ent_records);
        drop(kept_ent_values);
        drop(kept_ent_knowledge);
        let new_ent_ref = store
            .write_segment_owned(
                generation,
                SegmentKind::Entity,
                seq,
                SegmentBuilder::from_vec(SegmentKind::Entity, generation, new_ent_bytes, 0),
            )
            .map_err(|e| format!("cannot write pruned entity shard {seq}: {e}"))?;

        *out_files += file_count;
        *out_chunks += chunk_count;
        *out_embedded += embedded_live;
        out_refs.push(new_chunk_ref);
        out_refs.push(new_text_ref);
        out_refs.push(new_lex_ref);
        out_refs.push(new_vec_ref);
        out_refs.push(new_ent_ref);
        out_refs.push(new_file_ref);
        out_refs.push(new_state_ref);
    }

    if shard_lang_dirty {
        save_shard_lang_cache(&store.layout().root, &shard_lang_cache);
    }

    Ok(())
}

/// The starred paths this sync must also hold in the index.
///
/// The store is the launcher's (`crate::stars`): `RGY_STARS_FILE` names one
/// outright, which is how a test drives the whole sync without a launcher,
/// and the launcher's own path is read otherwise. A store that cannot be
/// read is no stars with a line on stderr — the index still builds, and the
/// reader is told why the stars are missing from it.
fn seen_stars(opts: &rgy_cli::Opts) -> Vec<String> {
    let _ = opts;
    if let Some(file) = std::env::var_os("RGY_STARS_FILE") {
        let path = std::path::PathBuf::from(file);
        return match crate::stars::load(&path) {
            Ok(stars) => rgy_index::kept::kept_paths(&stars),
            Err(e) => {
                rgy_engine::errln!("the starred paths cannot be read ({}): {e}", path.display());
                Vec::new()
            }
        };
    }
    let Some(path) = crate::stars::store_path() else {
        return Vec::new();
    };
    match crate::stars::load(&path) {
        Ok(stars) => rgy_index::kept::kept_paths(&stars),
        Err(e) => {
            rgy_engine::errln!("the starred paths cannot be read ({}): {e}", path.display());
            Vec::new()
        }
    }
}

/// The state the previous generation left.
///
/// A missing or unreadable generation is not an error: it is an index that
/// has not been built yet, and the run that follows builds it.
fn previous_state(
    store: &rgy_store::store::Store,
) -> (
    Vec<rgy_core::format::FileState>,
    Vec<rgy_core::format::FileRecord>,
) {
    let Some(manifest) = store.current_manifest() else {
        return (Vec::new(), Vec::new());
    };
    let mut states = Vec::new();
    let mut records = Vec::new();
    for reference in manifest.segments_of(rgy_core::format::SegmentKind::Document) {
        if !is_files_seq(reference.seq) && !is_states_seq(reference.seq) {
            continue;
        }
        let Ok(body) =
            store.read_segment_payload(reference.generation, reference.kind, reference.seq)
        else {
            continue;
        };
        if is_files_seq(reference.seq) {
            if let Some(found) = rgy_core::format::decode_file_records(&body) {
                records.extend(found);
            }
        } else if is_states_seq(reference.seq)
            && let Some(found) = rgy_core::format::decode_file_states(&body)
        {
            states.extend(found);
        }
    }
    (states, records)
}

/// A segment's payload, read from the generation the manifest names.
///
/// The store opens the payload when it is sealed, and refuses it when the
/// store has no key: a reader that read ciphertext as text would answer
/// with noise.
pub fn segment_payload(
    store: &rgy_store::store::Store,
    manifest: &rgy_store::manifest::Manifest,
    kind: rgy_core::format::SegmentKind,
    seq: u16,
) -> Vec<u8> {
    for reference in manifest.segments_of(kind) {
        if reference.seq != seq {
            continue;
        }
        return store
            .read_segment_payload(reference.generation, reference.kind, reference.seq)
            .unwrap_or_default();
    }
    Vec::new()
}

/// The files a segment's documents belong to.
fn files_of(lexical: &[u8]) -> Vec<u64> {
    let mut out = Vec::new();
    let Ok(segment) = rgy_core::lexical::LexicalSegment::new(lexical) else {
        return out;
    };
    for slot in 0..segment.doc_count() {
        if let Some(doc) = segment.doc(slot) {
            out.push(doc.file_id);
        }
    }
    out
}

/// Ask the registered RETRIEVAL daemon who it is.
///
/// The design's daemon is the one that holds the retrieval index open and
/// the change source's handles, so the status asks THAT daemon and not the
/// name engine's: a status that asked the wrong daemon would report a
/// daemon that is not the one whose index it is talking about.
///
/// The window is SHORT: the status is a thing a reader waits for, and a
/// daemon that is not there (or one that takes the connection and then
/// says nothing) must not hold the line. A daemon that does not answer
/// in the window is "not running", which is what it is as far as this
/// reader is concerned.
pub(crate) fn ask_the_daemon() -> Option<rgy_cli::DaemonState> {
    const WINDOW: std::time::Duration = std::time::Duration::from_millis(400);
    let endpoint = rgy_proto::endpoint::Endpoint::registered_retrieval()?;
    let mut client = rgy_proto::Client::connect(&endpoint).ok()?;
    let status = client.status_within(WINDOW).ok()?;
    Some(rgy_cli::DaemonState {
        pid: status.pid,
        uptime_s: status.uptime_s,
        docs: status.docs,
    })
}

/// Build an offline `StatusReport` without probing stdout or daemon sockets.
pub(crate) fn status_report(opts: &rgy_cli::Opts) -> Result<StatusReport, String> {
    let root = index_root(opts);
    let indexed = index_model_id(opts);
    let model = indexed.clone().unwrap_or_else(|| the_model_id(opts));
    let installed_list = read_models(opts);
    let installed_entry = indexed
        .as_deref()
        .and_then(|id| installed_list.list().iter().find(|m| m.id == id));
    let dim = installed_entry.map(|m| m.dim).unwrap_or(0);
    let mut report = read_status(&root, index_key(opts)?, model);
    report.model_dim = dim;
    let profile = read_lang_profile_at(&root);
    report.majority_lang = profile.majority().map(|l| l.code().to_string());
    report.languages = profile
        .counts
        .iter()
        .map(|&(l, _)| (l.code().to_string(), profile.share_permille(l)))
        .collect();
    if let Some(maj) = profile.majority()
        && let Some(spec) = installed_entry
            .and_then(resolve_installed_spec)
            .or_else(|| rgy_embed::registry::find(&report.model))
        && !spec.supports_language(maj.code())
    {
        report.model_warning = Some(format!(
            "corpus majority language is '{}' but model '{}' does not cover it; consider `rgy model install intfloat/multilingual-e5-small --allow-network --yes`",
            maj.code(),
            report.model
        ));
    }
    Ok(report)
}

/// Report the index's freshness and coverage.
pub fn run_status(opts: &rgy_cli::Opts) -> Result<(), String> {
    let mut report = status_report(opts)?;
    report.daemon = ask_the_daemon();
    if opts.json {
        rgy_engine::outln!(
            "{}",
            rgy_cli::to_json_string(&rgy_cli::render_status_json(&report))
        );
    } else {
        rgy_engine::outln!("{}", rgy_cli::render_status(&report));
    }
    Ok(())
}

/// Read the index's state from the store.
fn read_status(root: &std::path::Path, key: Option<[u8; 32]>, model: String) -> StatusReport {
    let mut report = StatusReport::default();
    let store = match rgy_store::store::Store::open_with_key(root, key) {
        Ok(s) => s,
        Err(e) => {
            // A store that cannot be opened is a store that does not exist
            // yet, and that is a fact worth reporting rather than an error.
            report.semantic_stale = true;
            report.lexical_fresh = false;
            report.model = model.clone();
            let _ = e;
            return report;
        }
    };
    let Some(generation) = store.current_generation() else {
        report.semantic_stale = true;
        report.model = model.clone();
        return report;
    };
    report.generation = generation;
    let Some(manifest) = store.current_manifest() else {
        report.semantic_stale = true;
        report.model = model.clone();
        return report;
    };
    report.embedded_chunks = manifest.head.embedded_chunks;
    // The CHUNKS the index holds, and the FILES it holds: two different
    // numbers, because a file can be several chunks.
    //
    // The file count is the file records, counted. It is the number a
    // reader -- and the evaluation harness -- needs to see the index's
    // SHAPE with: an index that holds the same corpus three times has
    // three times the file records, and its lexical statistics (the
    // document frequency, the average document length) are computed over
    // all of them, so the ranking it gives is not the ranking of the
    // corpus.
    report.chunks = manifest.head.eligible_chunks;
    let mut files = 0u64;
    for file_ref in manifest.segments_of(rgy_core::format::SegmentKind::Document) {
        if !is_files_seq(file_ref.seq) {
            continue;
        }
        if file_ref.record_count > 0 {
            files += file_ref.record_count;
        } else if let Ok(body) =
            store.read_segment_payload(file_ref.generation, file_ref.kind, file_ref.seq)
            && let Some(records) = rgy_core::format::decode_file_records(&body)
        {
            files += records.len() as u64;
        }
    }
    report.files_total = files;
    report.files_indexed = files;
    report.coverage_permille = manifest.head.coverage_permille();
    report.last_full_scan = manifest.head.last_full_scan;
    // The semantic side is stale when the index has chunks it could not
    // embed, or when it has no coverage at all.
    report.semantic_stale = report.embedded_chunks < manifest.head.eligible_chunks;
    report.lexical_fresh = true;
    report.model = model.clone();
    // The encryption is reported PLAINLY: a reader who is told the index
    // is encrypted and finds it is not has been told a lie by the tool
    // itself.
    report.encrypted = key.is_some();
    report.encryption_iterations = rgy_platform::adapters::keys::KeyStore::new(root)
        .iterations()
        .unwrap_or(0);
    report
}

/// Answer retrieval requests from stdin, one line each.
///
/// The RESIDENT shape: the index, the model and the graph are opened ONCE,
/// and every question after that is answered from what is already in
/// memory. The command line pays its start-up -- the store, the lexical
/// segment, the model's ninety megabytes and the graph's load -- on every
/// invocation; this pays it once, and that difference is the whole point
/// of a daemon.
///
/// The request is the protocol's own (`{"op":"retrieve","q":…,"mode":…}`)
/// and the answer is the `rgy.result.v1` document, the same one the
/// command line's `--json` writes: one document, one schema, one decoder.
///
/// A request that names a mode this server does not answer in is
/// REFUSED, not answered with this server's mode: a mode the caller
/// believes it asked for and did not get is worse than a refusal.
pub fn run_serve(opts: &rgy_cli::Opts) -> Result<(), String> {
    // The daemon's diagnostics go to a file, and the console goes back.
    //
    // Both are the `searchd` rule, applied to the daemon that answers on
    // a socket: a program the task scheduler starts in the user's own
    // session is given a console, and the console is a WINDOW — a
    // terminal appears at every logon and stays there for as long as the
    // program runs. The reader did not ask for a terminal. And a
    // diagnostic written to a handle that is not there is a diagnostic
    // that is LOST, and a lost diagnostic is how a daemon dies quietly.
    //
    // The standard streams are the PROTOCOL when the daemon answers on
    // them, and a console given back would take the protocol with it:
    // so the console is only given away on the socket front — and BEFORE
    // deciding where diagnostics go, so a process that just gave its
    // console back redirects stderr to its log file rather than NUL.
    let on_a_socket = opts.listen.is_some();
    let console = on_a_socket.then(rgy_engine::console::put_the_console_away);
    send_diagnostics_to_a_file(opts.log.as_deref());
    if let Some(outcome) = console {
        log_console_outcome(outcome);
    }

    let session = crate::session::RetrievalSession::open(opts)?;
    let mode = session.mode();
    let mode_name = mode.wire_name();

    // The daemon's shape: it answers on a SOCKET, and the standard
    // streams are the fallback for the caller that starts the process and
    // talks to it over the pipes it gave it.
    //
    // The framing is the same either way -- one JSON request per line, one
    // JSON answer per line -- so the socket is not a second protocol but
    // the first one over another transport.
    match &opts.listen {
        Some(spec) => serve_over_the_socket(&session, mode_name, spec),
        None => {
            let stdin = std::io::stdin();
            let mut out = std::io::stdout();
            let mut input = stdin.lock();
            answer_lines(&session, mode_name, &mut input, &mut out)
        }
    }
}

/// Where the daemon's diagnostics go.
///
/// A named file is the reader's own instruction, and it is obeyed on
/// every platform. Without one, the question is whether the standard
/// error has a READER at all: a console is a reader, a pipe is a reader,
/// and a daemon the task scheduler started as a GUI application on
/// Windows has NEITHER.
///
/// The other platforms need nothing of their own: systemd keeps the
/// journal and launchd keeps the log, and the daemon's output goes where
/// the platform's own tools read it.
fn send_diagnostics_to_a_file(log: Option<&str>) {
    #[cfg(windows)]
    if log.is_none() && rgy_engine::console::stderr_has_a_reader() {
        return;
    }
    #[cfg(not(windows))]
    if log.is_none() {
        // Everywhere else the journal reads the diagnostics, and a file
        // would take them from the place the platform's own tools read.
        return;
    }
    let path = match log {
        Some(path) => std::path::PathBuf::from(path),
        None => match rgy_proto::endpoint::cache_dir() {
            Some(cache) => cache.join("searchctl-serve.log"),
            None => return,
        },
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = rgy_engine::console::set_diagnostics_file(&path) {
        // There is nowhere to write the diagnostics, and saying so on the
        // diagnostics channel would be circular.
        rgy_engine::errln!(
            "searchctl: cannot write the diagnostics to {}: {e}",
            path.display()
        );
    }
}

/// Record what happened to the console once diagnostics have a destination.
///
/// The answer says what happened, and the reason is the platform's own
/// number read where the call is. A console that is not the program's own
/// is not a failure — the guard did its job — and the answer says so by
/// being the absence of one.
fn log_console_outcome(outcome: Result<rgy_engine::console::ConsoleOutcome, String>) {
    match outcome {
        Ok(rgy_engine::console::ConsoleOutcome::Gone) => {
            rgy_engine::errln!("searchctl: the console was given back")
        }
        Ok(rgy_engine::console::ConsoleOutcome::NotOurs) => {
            rgy_engine::errln!("searchctl: the console belongs to somebody else and stayed")
        }
        Ok(rgy_engine::console::ConsoleOutcome::None) => {
            rgy_engine::errln!("searchctl: there was no console to give back")
        }
        Err(why) => rgy_engine::errln!("searchctl: the console stayed: {why}"),
    }
}

/// Answer the requests on a socket, for as long as the process runs.
///
/// The endpoint is the daemon's own spelling: `uds:<path>` on unix and
/// `pipe:<name>` on Windows. The binding is the platform's and it lives
/// in the seam (`rgy_platform::adapters::listener`), so the name daemon
/// and the retrieval daemon share one implementation instead of each
/// carrying a copy of the same platform call.
fn serve_over_the_socket(
    session: &crate::session::RetrievalSession,
    mode_name: &str,
    spec: &str,
) -> Result<(), String> {
    let endpoint = if spec == "registered" {
        // The endpoint the tree's own clients look for: the retrieval
        // daemon's registered place, which moves with `RGY_INDEX_DIR` and
        // is the one the status asks.
        rgy_proto::endpoint::Endpoint::registered_retrieval()
            .ok_or_else(|| String::from("this machine has no place to put the daemon's endpoint"))?
    } else {
        rgy_proto::endpoint::Endpoint::parse(spec).ok_or_else(|| {
            format!(
                "{spec} is not an endpoint this daemon answers on \
                 (uds:<path>, pipe:<name> or registered)"
            )
        })?
    };
    match endpoint {
        rgy_proto::endpoint::Endpoint::Socket(path) => {
            #[cfg(unix)]
            {
                // The path the caller asked for is not always a path the
                // platform can carry: `sun_path` is 104 bytes on macOS and
                // 108 on Linux. The rule that shortens it lives in
                // `rgy_proto::endpoint`, because the client shortens the
                // same path the same way -- and a daemon that bound one
                // path and a client that looked for another is a client
                // that waits for a socket that is not there.
                let path = rgy_proto::endpoint::socket_path(&path).map_err(|e| format!("{e}"))?;
                // The socket's directory has to be there before the bind: a
                // bind on a missing directory is a daemon that exits and is
                // restarted for ever, and the reader sees a daemon that is
                // never there.
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        format!(
                            "cannot create the socket's directory {}: {e}",
                            parent.display()
                        )
                    })?;
                }
                let listener = rgy_platform::adapters::listener::bind_socket(&path)
                    .map_err(|e| format!("cannot bind the socket {}: {e}", path.display()))?;
                rgy_engine::errln!("searchctl: serving the retrieval on {}", spec);
                for connection in listener.incoming() {
                    let connection = match connection {
                        Ok(connection) => connection,
                        Err(e) => {
                            rgy_engine::errln!("searchctl: a client could not be accepted: {e}");
                            continue;
                        }
                    };
                    let mut reader = match connection.try_clone() {
                        Ok(cloned) => std::io::BufReader::new(cloned),
                        Err(e) => {
                            rgy_engine::errln!("searchctl: the connection could not be read: {e}");
                            continue;
                        }
                    };
                    let mut writer = connection;
                    if let Err(e) = answer_lines(session, mode_name, &mut reader, &mut writer) {
                        rgy_engine::errln!("searchctl: client session ended: {e}");
                    }
                }
                Ok(())
            }
            #[cfg(not(unix))]
            {
                let _ = path;
                Err(String::from(
                    "a unix socket is unix-only; use pipe:<name> on this platform",
                ))
            }
        }
        rgy_proto::endpoint::Endpoint::Pipe(name) => {
            #[cfg(windows)]
            {
                rgy_engine::errln!("searchctl: serving the retrieval on {}", spec);
                loop {
                    let connection = match rgy_platform::adapters::listener::accept_pipe(&name) {
                        Ok(connection) => connection,
                        Err(e) => {
                            rgy_engine::errln!(
                                "searchctl: cannot take a client on the pipe {name}: {e}"
                            );
                            continue;
                        }
                    };
                    let mut reader = match connection.try_clone() {
                        Ok(cloned) => std::io::BufReader::new(cloned),
                        Err(e) => {
                            rgy_engine::errln!("searchctl: the connection could not be read: {e}");
                            continue;
                        }
                    };
                    let mut writer = connection;
                    if let Err(e) = answer_lines(session, mode_name, &mut reader, &mut writer) {
                        rgy_engine::errln!("searchctl: client session ended: {e}");
                    }
                }
            }
            #[cfg(not(windows))]
            {
                let _ = name;
                Err(String::from(
                    "a named pipe is windows-only; use uds:<path> on this platform",
                ))
            }
        }
        rgy_proto::endpoint::Endpoint::Stdio => Err(String::from(
            "the standard streams are the endpoint when no --listen is given",
        )),
    }
}

/// Answer the requests that arrive on a reader, one per line.
///
/// The answer is flushed per request: a reader that waits for it must
/// not wait for the buffer.
fn answer_lines(
    session: &crate::session::RetrievalSession,
    mode_name: &str,
    mut input: impl std::io::BufRead,
    mut out: impl Write,
) -> Result<(), String> {
    let mut buffer = String::new();
    loop {
        buffer.clear();
        let read = match input.read_line(&mut buffer) {
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                break;
            }
            Err(e) => return Err(format!("the request could not be read: {e}")),
        };
        if read == 0 {
            // The client closed its side: the conversation is over.
            break;
        }
        let trimmed = buffer.trim();
        if trimmed.is_empty() {
            continue;
        }
        let answer = match rgy_proto::Request::from_json(trimmed) {
            Some(rgy_proto::Request::Retrieve {
                q,
                mode: asked,
                limit,
            }) => {
                if asked != mode_name {
                    // The refusal names the mode this server answers in, so
                    // the caller can ask again with the right one.
                    rgy_proto::Response::Error {
                        message: format!(
                            "this server answers in {mode_name} mode; the request asked for {asked}"
                        ),
                    }
                    .to_json()
                } else {
                    match session.answer(&q, limit) {
                        Ok(rendered) => {
                            rgy_cli::to_json_string(&rgy_cli::render_result_json(&rendered, limit))
                        }
                        Err(e) => rgy_proto::Response::Error { message: e }.to_json(),
                    }
                }
            }
            Some(rgy_proto::Request::Status) => {
                // The daemon says who it is: the count of what it holds,
                // its process id and its age. The position and the feed
                // are the name engine's fields and this server does not
                // answer them: it says "none", which is the truth about a
                // server that follows no tree.
                rgy_proto::Response::Status {
                    docs: session.chunk_count(),
                    event_id: 0,
                    catch_up: rgy_proto::CatchUp::Relisted,
                    tv: false,
                    feed: rgy_proto::Feed::None,
                    pid: Some(std::process::id()),
                    uptime_s: Some(session.uptime_s()),
                }
                .to_json()
            }
            Some(other) => rgy_proto::Response::Error {
                message: format!(
                    "this server answers retrieval requests; {:?} is not one",
                    other
                ),
            }
            .to_json(),
            None => rgy_proto::Response::Error {
                message: "the request line is not a request this server reads".to_string(),
            }
            .to_json(),
        };
        let _ = out.write_all(answer.as_bytes());
        let _ = out.write_all(b"\n");
        let _ = out.flush();
    }
    Ok(())
}

/// Open the result with the given id.
///
/// The result set is the last one the search path produced; it is kept
/// locally so `open` never re-runs the query — the query text is sensitive
/// and a second hundred milliseconds is waste.
pub fn run_open(id: u64, opts: &rgy_cli::Opts) -> Result<(), String> {
    let path = last_result_path(opts);
    let bytes = std::fs::read(&path).map_err(|e| {
        format!("no result set to open ({e}); run a search first, or use `searchctl --pick`")
    })?;
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        // The line is `id\tpath\tbyte_offset`.
        let mut parts = line.split('\t');
        let (Some(this), Some(target)) = (parts.next(), parts.next()) else {
            continue;
        };
        if this.parse::<u64>().ok() != Some(id) {
            continue;
        }
        let offset: u64 = parts.next().and_then(|o| o.parse().ok()).unwrap_or(0);
        // The chunk's place is said before the file opens: the opener takes
        // a path, not a byte, so the reader is told where to look.
        if offset > 0 {
            rgy_engine::outln!("{target}: byte {offset}");
        }
        return open_path(target, offset);
    }
    Err(format!("no result {id} in the last result set"))
}

/// Where the last result set is kept.
///
/// It lives beside the index, so `open` reads the set the same index
/// produced and not a set from somewhere else on the machine.
fn last_result_path(opts: &rgy_cli::Opts) -> PathBuf {
    index_root(opts).join("last-results.tsv")
}

/// Write the result set, so `open` can find what the search found.
///
/// The set is written AFTER the answer is rendered, and it is written in
/// the same order the reader saw: the ids are the ones the reader was
/// shown, so `rgy open 3` opens the third thing on the screen.
fn write_result_set(root: &std::path::Path, rendered: &[rgy_cli::RenderedHit]) {
    let mut text = String::new();
    for hit in rendered {
        text.push_str(&format!(
            "{}\t{}\t{}\n",
            hit.id,
            String::from_utf8_lossy(&hit.path),
            hit.start_byte
        ));
    }
    let path = root.join("last-results.tsv");
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, text);
}

/// Answer a structured query from the knowledge index.
///
/// The three predicates are the design's cap, and each is a question the
/// entity records answer directly:
///
/// * `defines:<symbol>` — the files that DEFINE the symbol;
/// * `references:<symbol>` — the files that MENTION it;
/// * `imports:<module>` — the files that IMPORT the module.
///
/// The distinction between "defines" and "references" is the whole point
/// of the knowledge index: a word that appears in a file and a symbol that
/// file DEFINES are different facts, and only the second one makes the
/// file the owner of the symbol.
pub fn run_structured(query: &str, opts: &rgy_cli::Opts) -> Result<(), String> {
    let root = index_root(opts);
    let store = rgy_store::store::Store::open_with_key(&root, index_key(opts)?)
        .map_err(|e| format!("cannot open the index at {}: {e}", root.display()))?;
    let Some(manifest) = store.current_manifest() else {
        return Err(String::from("no index; run `rgy sync` first"));
    };

    let (predicate, value) = query.split_once(':').ok_or_else(|| {
        String::from(
            "a structured query is `defines:<symbol>`, `references:<symbol>` or `imports:<module>`",
        )
    })?;
    let predicate = predicate.trim().to_ascii_lowercase();
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("the {predicate} predicate needs a value"));
    }
    if !matches!(predicate.as_str(), "defines" | "references" | "imports") {
        return Err(format!(
            "{predicate} is not a predicate; the three are defines, references and imports"
        ));
    }

    // The file records across all shards, so an answer can name any file.
    let mut files: Vec<rgy_core::format::FileRecord> = Vec::new();
    for reference in manifest.segments_of(rgy_core::format::SegmentKind::Document) {
        if !is_files_seq(reference.seq) {
            continue;
        }
        if let Ok(body) =
            store.read_segment_payload(reference.generation, reference.kind, reference.seq)
            && let Some(found) = rgy_core::format::decode_file_records(&body)
        {
            files.extend(found);
        }
    }

    // The folded value the query asks about: a symbol is folded, and a
    // path is not.
    let folded = rgy_core::entity::fold_symbol(value.as_bytes());

    // The files that answer, and why, aggregated across all entity shards.
    let mut answers: Vec<(u64, &str)> = Vec::new();
    let mut any_entity_seg = false;
    for reference in manifest.segments_of(rgy_core::format::SegmentKind::Entity) {
        let Ok(entity_bytes) =
            store.read_segment_payload(reference.generation, reference.kind, reference.seq)
        else {
            continue;
        };
        let Some((records, values, knowledge)) =
            rgy_core::format::decode_entity_segment(&entity_bytes)
        else {
            continue;
        };
        any_entity_seg = true;
        match predicate.as_str() {
            "defines" => {
                for file in &knowledge {
                    if file.defines.contains(&folded) {
                        answers.push((file.file_id, "defines"));
                    }
                }
            }
            "imports" => {
                for file in &knowledge {
                    if file.imports.contains(&folded) {
                        answers.push((file.file_id, "imports"));
                    }
                }
            }
            _ => {
                for record in &records {
                    if record.kind != rgy_core::format::EntityKind::Symbol.code() {
                        continue;
                    }
                    let Some(entity_value) = rgy_core::format::entity_value_at(
                        &values,
                        record.value_offset,
                        record.value_len,
                    ) else {
                        continue;
                    };
                    if entity_value == folded.as_slice() {
                        answers.push((record.file_id, "references"));
                    }
                }
            }
        }
    }
    if !any_entity_seg {
        return Err(String::from("the entity segment is not readable"));
    }

    // The file names, in the PATH's order.
    //
    // Not the file id's order: the file's identity is the volume and the
    // file's own number, and the file's own number is an inode on one
    // host and something else on another. Two hosts would then order the
    // same answer differently for no reason a reader could see. The path
    // is the same on both.
    answers.sort_by_key(|(file_id, _)| {
        files
            .iter()
            .find(|f| f.file_id == *file_id)
            .map(|f| f.path.clone())
            .unwrap_or_default()
    });
    answers.dedup_by_key(|(file_id, _)| *file_id);
    let rendered: Vec<rgy_cli::RenderedHit> = answers
        .iter()
        .enumerate()
        .map(|(i, (file_id, why))| rgy_cli::RenderedHit {
            id: i as u64 + 1,
            path: files
                .iter()
                .find(|f| f.file_id == *file_id)
                .map(|f| f.path.clone())
                .unwrap_or_default(),
            ordinal: 0,
            start_byte: 0,
            end_byte: 0,
            score_q16: 0,
            lexical_q16: 0,
            dense_q16: 0,
            exact_q16: 0,
            rerank_q16: 0,
            lang_boost_q16: 0,
            lang: String::new(),
            section: String::from(*why),
            stale: false,
        })
        .collect();

    write_result_set(&root, &rendered);
    if opts.json {
        rgy_engine::outln!(
            "{}",
            rgy_cli::to_json_string(&rgy_cli::render_result_json(&rendered, opts.limit))
        );
    } else {
        rgy_engine::outln!("{}", rgy_cli::render_result(&rendered, opts.limit));
    }
    Ok(())
}

/// The embedder in use: the installed model, or the built-in one.
///
/// The built-in embedder is random indexing: it puts texts that use the
/// same words near each other, and it cannot tell that "car" and
/// "automobile" mean the same thing. The installed model can. So the
/// model is used when there is one — and when there is not, the built-in
/// one answers rather than the arm going quiet, because a reader who
/// asked a question deserves an answer.
///
/// A model that is installed but cannot be loaded is NOT silently
/// replaced: the arm falls back to the built-in one and the status says
/// so, because a dense arm that quietly changes its meaning is worse than
/// one that is absent.
fn insert_binary_vec(
    bin: &mut rgy_ann::binary::BinaryIndex,
    chunk_id: u64,
    vec: &[f32],
    dropped_rescore: &mut bool,
    err: &mut Option<String>,
) {
    if err.is_some() {
        return;
    }
    match bin.insert(chunk_id, vec) {
        Ok(()) => {}
        Err(rgy_ann::AnnError::DuplicateId) => {
            let _ = bin.delete(chunk_id);
            if let Err(e) = bin.insert(chunk_id, vec) {
                *err = Some(format!("cannot index a binary vector: {e}"));
                return;
            }
        }
        Err(e) => {
            *err = Some(format!("cannot index a binary vector: {e}"));
            return;
        }
    }
    if !*dropped_rescore && bin.len() >= 2_000_000 {
        bin.drop_rescore_codes();
        *dropped_rescore = true;
    }
}

fn the_embedder(opts: &rgy_cli::Opts) -> Box<dyn Embedder + Send + Sync> {
    match the_installed_model(opts) {
        Some(model) => Box::new(model),
        None => Box::new(rgy_embed::embedder::HashingEmbedder::standard()),
    }
}

/// The installed model, when there is one and it loads.
///
/// A model that is installed but cannot be loaded is NOT silently
/// replaced: the arm falls back to the built-in one and the status says
/// so, because a dense arm that quietly changes its meaning is worse than
/// one that is absent.
/// Path to the persisted corpus language profile.
pub fn lang_profile_path(root: &std::path::Path) -> std::path::PathBuf {
    root.join("lang_profile.tsv")
}

/// Read the persisted language profile for an index root.
pub fn read_lang_profile_at(root: &std::path::Path) -> rgy_core::lang::LangProfile {
    match std::fs::read_to_string(lang_profile_path(root)) {
        Ok(text) => rgy_core::lang::LangProfile::decode_tsv(&text),
        Err(_) => rgy_core::lang::LangProfile::default(),
    }
}

/// Read the persisted language profile for the options' index root.
pub fn read_lang_profile(opts: &rgy_cli::Opts) -> rgy_core::lang::LangProfile {
    read_lang_profile_at(&index_root(opts))
}

fn corpus_needs_multilingual(opts: &rgy_cli::Opts) -> bool {
    let profile = read_lang_profile(opts);
    match profile.majority() {
        Some(maj) if maj != rgy_core::lang::LangId::En => true,
        Some(_) => profile.counts.len() > 1,
        None => false,
    }
}

fn local_spec_path(directory: &std::path::Path) -> PathBuf {
    directory.join("spec.json")
}

fn tokenizer_kind_name(kind: rgy_embed::registry::TokenizerKind) -> &'static str {
    match kind {
        rgy_embed::registry::TokenizerKind::SentencePieceUnigram => "unigram",
        rgy_embed::registry::TokenizerKind::WordPieceUncased => "wordpiece_uncased",
        rgy_embed::registry::TokenizerKind::WordPieceCased => "wordpiece_cased",
    }
}

fn parse_tokenizer_kind(raw: &str) -> Option<rgy_embed::registry::TokenizerKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "unigram" | "sentencepiece" => {
            Some(rgy_embed::registry::TokenizerKind::SentencePieceUnigram)
        }
        "wordpiece" | "wordpiece_uncased" => {
            Some(rgy_embed::registry::TokenizerKind::WordPieceUncased)
        }
        "wordpiece_cased" => Some(rgy_embed::registry::TokenizerKind::WordPieceCased),
        _ => None,
    }
}

fn pooling_kind_name(pooling: rgy_embed::registry::PoolingKind) -> &'static str {
    match pooling {
        rgy_embed::registry::PoolingKind::Mean => "mean",
        rgy_embed::registry::PoolingKind::Cls => "cls",
    }
}

fn parse_pooling_kind(raw: &str) -> Option<rgy_embed::registry::PoolingKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mean" => Some(rgy_embed::registry::PoolingKind::Mean),
        "cls" => Some(rgy_embed::registry::PoolingKind::Cls),
        _ => None,
    }
}

fn model_kind_name(kind: rgy_embed::registry::ModelKind) -> &'static str {
    match kind {
        rgy_embed::registry::ModelKind::Embedder => "embedder",
        rgy_embed::registry::ModelKind::Reranker => "reranker",
    }
}

fn parse_model_kind(raw: &str) -> Option<rgy_embed::registry::ModelKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "embedder" => Some(rgy_embed::registry::ModelKind::Embedder),
        "reranker" => Some(rgy_embed::registry::ModelKind::Reranker),
        _ => None,
    }
}

fn quantisation_name(q: rgy_embed::model::Quantisation) -> &'static str {
    match q {
        rgy_embed::model::Quantisation::Fp32 => "fp32",
        rgy_embed::model::Quantisation::Fp16 => "fp16",
        rgy_embed::model::Quantisation::Int8 => "int8",
    }
}

fn parse_quantisation(raw: &str) -> rgy_embed::model::Quantisation {
    match raw.trim().to_ascii_lowercase().as_str() {
        "fp16" => rgy_embed::model::Quantisation::Fp16,
        "int8" => rgy_embed::model::Quantisation::Int8,
        _ => rgy_embed::model::Quantisation::Fp32,
    }
}

pub(crate) fn write_local_spec(
    directory: &std::path::Path,
    spec: &rgy_embed::registry::ModelSpec,
) -> Result<(), String> {
    use rgy_proto::Json;
    let obj = Json::Obj(vec![
        (
            String::from("schema"),
            Json::Str(String::from("rgy.model.v1")),
        ),
        (String::from("id"), Json::Str(spec.card.id.clone())),
        (String::from("dim"), Json::Num(f64::from(spec.card.dim))),
        (String::from("sha256"), Json::Str(spec.card.sha256.clone())),
        (
            String::from("byte_size"),
            Json::Num(spec.card.byte_size as f64),
        ),
        (
            String::from("max_tokens"),
            Json::Num(f64::from(spec.card.max_tokens)),
        ),
        (
            String::from("tokenizer_version"),
            Json::Num(f64::from(spec.card.tokenizer_version)),
        ),
        (
            String::from("quantisation"),
            Json::Str(String::from(quantisation_name(spec.card.quantisation))),
        ),
        (
            String::from("kind"),
            Json::Str(String::from(model_kind_name(spec.kind))),
        ),
        (
            String::from("weights_name"),
            Json::Str(spec.weights_name.clone()),
        ),
        (
            String::from("vocab_name"),
            Json::Str(spec.vocab_name.clone()),
        ),
        (
            String::from("vocab_sha256"),
            Json::Str(spec.vocab_sha256.clone()),
        ),
        (
            String::from("vocab_bytes"),
            Json::Num(spec.vocab_bytes as f64),
        ),
        (
            String::from("tokenizer_kind"),
            Json::Str(String::from(tokenizer_kind_name(spec.tokenizer_kind))),
        ),
        (
            String::from("pooling"),
            Json::Str(String::from(pooling_kind_name(spec.pooling))),
        ),
        (String::from("pad_id"), Json::Num(f64::from(spec.pad_id))),
        (
            String::from("query_prefix"),
            Json::Str(spec.query_prefix.clone()),
        ),
        (
            String::from("passage_prefix"),
            Json::Str(spec.passage_prefix.clone()),
        ),
        (
            String::from("languages"),
            Json::Arr(spec.languages.iter().cloned().map(Json::Str).collect()),
        ),
        (
            String::from("matryoshka_dims"),
            Json::Arr(
                spec.matryoshka_dims
                    .iter()
                    .map(|&d| Json::Num(f64::from(d)))
                    .collect(),
            ),
        ),
        (
            String::from("supports_late_chunking"),
            Json::Bool(spec.supports_late_chunking),
        ),
        (String::from("summary"), Json::Str(spec.summary.clone())),
        (String::from("source"), Json::Str(spec.source.clone())),
        (
            String::from("vocab_source"),
            Json::Str(spec.vocab_source.clone()),
        ),
    ]);
    let text = rgy_cli::to_json_string(&obj);
    std::fs::write(local_spec_path(directory), format!("{text}\n"))
        .map_err(|e| format!("cannot write spec.json: {e}"))
}

pub(crate) fn read_local_spec(
    directory: &std::path::Path,
) -> Option<rgy_embed::registry::ModelSpec> {
    let text = std::fs::read_to_string(local_spec_path(directory)).ok()?;
    let json = rgy_proto::read_json(&text)?;
    let id = json.get("id")?.as_str()?.to_string();
    let dim = json.get("dim")?.as_num()? as u16;
    let sha256 = json.get("sha256")?.as_str()?.to_string();
    let mut card = rgy_embed::model::Card::new(&id, dim, &sha256);
    if let Some(bytes) = json.get("byte_size").and_then(|v| v.as_num()) {
        card.byte_size = bytes.max(0.0) as u64;
    }
    if let Some(max_tok) = json.get("max_tokens").and_then(|v| v.as_num()) {
        card.max_tokens = (max_tok.max(8.0)) as u32;
    }
    if let Some(ver) = json.get("tokenizer_version").and_then(|v| v.as_num()) {
        card.tokenizer_version = ver.max(0.0) as u16;
    }
    if let Some(q) = json.get("quantisation").and_then(|v| v.as_str()) {
        card.quantisation = parse_quantisation(q);
    }
    let kind = json
        .get("kind")
        .and_then(|v| v.as_str())
        .and_then(parse_model_kind)
        .unwrap_or(rgy_embed::registry::ModelKind::Embedder);
    let weights_name = json
        .get("weights_name")
        .and_then(|v| v.as_str())
        .unwrap_or("model.onnx")
        .to_string();
    let vocab_name = json
        .get("vocab_name")
        .and_then(|v| v.as_str())
        .unwrap_or("tokenizer.json")
        .to_string();
    let tokenizer_kind = json
        .get("tokenizer_kind")
        .and_then(|v| v.as_str())
        .and_then(parse_tokenizer_kind)
        .unwrap_or(rgy_embed::registry::TokenizerKind::SentencePieceUnigram);
    let pooling = json
        .get("pooling")
        .and_then(|v| v.as_str())
        .and_then(parse_pooling_kind)
        .unwrap_or(rgy_embed::registry::PoolingKind::Mean);
    let pad_id = json
        .get("pad_id")
        .and_then(|v| v.as_num())
        .map(|n| n.max(0.0) as u32)
        .unwrap_or(0);
    let query_prefix = json
        .get("query_prefix")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let passage_prefix = json
        .get("passage_prefix")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let languages = json
        .get("languages")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec![String::from("*")]);
    let matryoshka_dims = json
        .get("matryoshka_dims")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_num().map(|n| n.max(0.0) as u16))
                .filter(|&d| d > 0)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let supports_late_chunking = json
        .get("supports_late_chunking")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let vocab_sha256 = json
        .get("vocab_sha256")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let vocab_bytes = json
        .get("vocab_bytes")
        .and_then(|v| v.as_num())
        .map(|n| n.max(0.0) as u64)
        .unwrap_or(0);
    let summary = json
        .get("summary")
        .and_then(|v| v.as_str())
        .unwrap_or("local custom ONNX model")
        .to_string();
    let source = json
        .get("source")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let vocab_source = json
        .get("vocab_source")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    Some(rgy_embed::registry::ModelSpec {
        card,
        kind,
        vocab_sha256,
        vocab_bytes,
        weights_name,
        vocab_name,
        source,
        vocab_source,
        summary,
        tokenizer_kind,
        pooling,
        pad_id,
        query_prefix,
        passage_prefix,
        languages,
        matryoshka_dims,
        supports_late_chunking,
    })
}

pub(crate) fn resolve_installed_spec(
    installed: &rgy_cli::Installed,
) -> Option<rgy_embed::registry::ModelSpec> {
    read_local_spec(std::path::Path::new(&installed.path))
        .or_else(|| rgy_embed::registry::find(&installed.id))
}

pub(crate) fn pick_installed_spec<'a>(
    models: &'a rgy_cli::Models,
    opts: &rgy_cli::Opts,
    kind: rgy_embed::registry::ModelKind,
) -> Option<(&'a rgy_cli::Installed, rgy_embed::registry::ModelSpec)> {
    // Search in reverse installation order so the most recently installed model wins.
    let candidates: Vec<_> = models
        .list()
        .iter()
        .rev()
        .filter_map(|installed| {
            let spec = resolve_installed_spec(installed)?;
            (spec.kind == kind).then_some((installed, spec))
        })
        .collect();

    if kind == rgy_embed::registry::ModelKind::Embedder
        && let Some(requested) = opts.model.as_deref()
    {
        let alias_id = rgy_embed::registry::find(requested).map(|w| w.card.id);
        return candidates.into_iter().find(|(inst, spec)| {
            inst.id == requested
                || spec.card.id == requested
                || alias_id.as_deref() == Some(spec.card.id.as_str())
        });
    }

    let profile = read_lang_profile(opts);
    let prefer_multilingual = profile.majority().is_none() || corpus_needs_multilingual(opts);
    if prefer_multilingual {
        candidates
            .iter()
            .find(|(_, spec)| spec.is_multilingual())
            .cloned()
            .or_else(|| candidates.into_iter().next())
    } else {
        candidates.into_iter().next()
    }
}

fn the_installed_model(
    opts: &rgy_cli::Opts,
) -> Option<rgy_embed::embedder::local::LocalEmbedder<rgy_embed::onnx::native::NativeOnnxBackend>> {
    let models = read_models(opts);
    let (installed, spec) =
        pick_installed_spec(&models, opts, rgy_embed::registry::ModelKind::Embedder)?;

    let directory = std::path::PathBuf::from(&installed.path);
    let weights = directory.join(&spec.weights_name);
    let vocab = directory.join(&spec.vocab_name);
    let vocab_text = std::fs::read_to_string(&vocab).ok()?;
    let backend =
        rgy_embed::onnx::native::NativeOnnxBackend::load_with_spec(&weights, &vocab_text, &spec)
            .ok()?;
    Some(rgy_embed::embedder::local::LocalEmbedder::with_prefixes(
        backend,
        spec.card,
        spec.query_prefix,
        spec.passage_prefix,
    ))
}

/// The model the index's vectors were made with.
///
/// The index records it, because a vector from one model and a vector
/// from another live in different spaces: scoring them against each
/// other is mathematically meaningless, and it produces confident
/// garbage. So a model that changed DEGRADES the search to the lexical
/// arm rather than mixing the two.
fn index_model_id(opts: &rgy_cli::Opts) -> Option<String> {
    std::fs::read_to_string(index_root(opts).join("model.id"))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// The embedder the search may use, given what the index was built with.
///
/// The answer is `None` when the index's model and the installed model
/// are not the same one: the dense arm is then OFF, and the lexical arm
/// answers alone.
pub fn the_search_embedder(opts: &rgy_cli::Opts) -> Option<Box<dyn Embedder>> {
    let embedder = the_embedder(opts);
    let indexed = index_model_id(opts);
    match indexed {
        Some(indexed) if indexed != embedder.model_id() => None,
        _ => Some(embedder),
    }
}

/// The reranker's backend and specification: the installed cross-encoder, when there is one.
pub fn the_reranker(
    opts: &rgy_cli::Opts,
) -> Option<(
    rgy_embed::onnx::native::NativeCrossEncoder,
    rgy_embed::registry::ModelSpec,
)> {
    let models = read_models(opts);
    let (installed, spec) =
        pick_installed_spec(&models, opts, rgy_embed::registry::ModelKind::Reranker)?;
    let directory = std::path::PathBuf::from(&installed.path);
    let weights = directory.join(&spec.weights_name);
    let vocab = directory.join(&spec.vocab_name);
    let vocab_text = std::fs::read_to_string(&vocab).ok()?;
    let backend =
        rgy_embed::onnx::native::NativeCrossEncoder::load_with_spec(&weights, &vocab_text, &spec)
            .ok()?;
    Some((backend, spec))
}

/// The installed model's id, or the built-in one's.
fn the_model_id(opts: &rgy_cli::Opts) -> String {
    the_embedder(opts).model_id().to_string()
}

/// The installed models.
pub fn models_path(opts: &rgy_cli::Opts) -> PathBuf {
    index_root(opts).join("models.txt")
}

/// Read the installed models.
pub fn read_models(opts: &rgy_cli::Opts) -> rgy_cli::Models {
    match std::fs::read_to_string(models_path(opts)) {
        Ok(text) => rgy_cli::Models::from_text(&text),
        Err(_) => rgy_cli::Models::default(),
    }
}

/// Write the installed models.
fn write_models(opts: &rgy_cli::Opts, models: &rgy_cli::Models) -> Result<(), String> {
    let path = models_path(opts);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&path, models.to_text()).map_err(|e| format!("cannot write the model list: {e}"))
}

/// List the installed models.
pub fn run_model_list(opts: &rgy_cli::Opts) -> Result<(), String> {
    let models = read_models(opts);
    let mut out = std::io::stdout();
    for model in models.list() {
        let _ = writeln!(
            out,
            "{}\t{} dims\t{}\t{}",
            model.id, model.dim, model.digest, model.path
        );
    }
    if models.list().is_empty() {
        let _ = writeln!(
            out,
            "no model is installed; the built-in embedder is in use"
        );
    }
    let _ = out.flush();
    Ok(())
}

pub(crate) fn resolve_local_vocab_path(
    weights_src: &std::path::Path,
    vocab_opt: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(v) = vocab_opt {
        let p = PathBuf::from(v);
        if !p.is_file() {
            return Err(format!(
                "the vocabulary file does not exist: {}",
                p.display()
            ));
        }
        return Ok(p);
    }
    if let Some(parent) = weights_src.parent() {
        for candidate in ["tokenizer.json", "vocab.txt"] {
            let p = parent.join(candidate);
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    Err(String::from(
        "could not find `tokenizer.json` or `vocab.txt` beside the weights; pass `--vocab <path>`",
    ))
}

pub(crate) fn build_local_model_spec(
    id: &str,
    weights_src: &std::path::Path,
    vocab_src: &std::path::Path,
    opts: &rgy_cli::Opts,
) -> Result<rgy_embed::registry::ModelSpec, String> {
    let weight_bytes =
        std::fs::read(weights_src).map_err(|e| format!("cannot read the weights: {e}"))?;
    let weight_digest = rgy_cli::models::hex(&rgy_core::sha256::sha256(&weight_bytes));
    if let Some(expected) = opts.digest.as_deref()
        && !weight_digest.eq_ignore_ascii_case(expected.trim())
    {
        return Err(format!(
            "the weights hash to {weight_digest}; --digest requires {expected}"
        ));
    }

    let vocab_bytes =
        std::fs::read(vocab_src).map_err(|e| format!("cannot read the vocabulary: {e}"))?;
    let vocab_digest = rgy_cli::models::hex(&rgy_core::sha256::sha256(&vocab_bytes));

    let base_spec = match opts.base_model.as_deref() {
        Some(base_id) => Some(rgy_embed::registry::find(base_id).ok_or_else(|| {
            format!("unknown `--base` model `{base_id}`; `rgy model` lists cataloged ids")
        })?),
        None => None,
    };

    let inferred_tok = if vocab_src
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("txt"))
    {
        rgy_embed::registry::TokenizerKind::WordPieceUncased
    } else {
        rgy_embed::registry::TokenizerKind::SentencePieceUnigram
    };

    let kind = match opts.model_kind.as_deref() {
        Some(raw) => parse_model_kind(raw)
            .ok_or_else(|| format!("unsupported `--kind` `{raw}`; expected embedder|reranker"))?,
        None => base_spec
            .as_ref()
            .map(|b| b.kind)
            .unwrap_or(rgy_embed::registry::ModelKind::Embedder),
    };

    let mut dim = if opts.dim > 0 {
        opts.dim
    } else {
        base_spec.as_ref().map(|b| b.card.dim).unwrap_or(0)
    };
    if kind == rgy_embed::registry::ModelKind::Reranker {
        dim = 1;
    } else if dim == 0 {
        return Err(String::from(
            "missing embedding dimension for local model; pass `--dim <n>` or `--base <registry-id>`",
        ));
    }

    let tokenizer_kind = match opts.tokenizer_kind.as_deref() {
        Some(raw) => parse_tokenizer_kind(raw).ok_or_else(|| {
            format!("unsupported `--tokenizer` `{raw}`; expected unigram|wordpiece")
        })?,
        None => base_spec
            .as_ref()
            .map(|b| b.tokenizer_kind)
            .unwrap_or(inferred_tok),
    };

    let pooling = match opts.pooling.as_deref() {
        Some(raw) => parse_pooling_kind(raw)
            .ok_or_else(|| format!("unsupported `--pooling` `{raw}`; expected mean|cls"))?,
        None => base_spec
            .as_ref()
            .map(|b| b.pooling)
            .unwrap_or(rgy_embed::registry::PoolingKind::Mean),
    };

    let pad_id = opts
        .pad_id
        .or_else(|| base_spec.as_ref().map(|b| b.pad_id))
        .unwrap_or(0);
    let max_tokens = opts
        .max_tokens
        .or_else(|| base_spec.as_ref().map(|b| b.card.max_tokens))
        .unwrap_or(512);
    let query_prefix = opts
        .query_prefix
        .clone()
        .or_else(|| base_spec.as_ref().map(|b| b.query_prefix.clone()))
        .unwrap_or_default();
    let passage_prefix = opts
        .passage_prefix
        .clone()
        .or_else(|| base_spec.as_ref().map(|b| b.passage_prefix.clone()))
        .unwrap_or_default();
    let languages = opts
        .languages
        .as_deref()
        .map(|csv| {
            csv.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty())
        .or_else(|| base_spec.as_ref().map(|b| b.languages.clone()))
        .unwrap_or_else(|| vec![String::from("*")]);

    let mut card = rgy_embed::model::Card::new(id, dim, &weight_digest);
    card.byte_size = weight_bytes.len() as u64;
    card.max_tokens = max_tokens;
    card.tokenizer_version = base_spec
        .as_ref()
        .map(|b| b.card.tokenizer_version)
        .unwrap_or(1);

    let weights_name = weights_src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| String::from("model.onnx"));
    let vocab_name = vocab_src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| String::from("tokenizer.json"));

    Ok(rgy_embed::registry::ModelSpec {
        card,
        kind,
        vocab_sha256: vocab_digest,
        vocab_bytes: vocab_bytes.len() as u64,
        weights_name,
        vocab_name,
        source: format!("local:{}", weights_src.display()),
        vocab_source: format!("local:{}", vocab_src.display()),
        summary: match base_spec.as_ref() {
            Some(b) => format!("local custom model (base {})", b.card.id),
            None => String::from("local custom ONNX model"),
        },
        tokenizer_kind,
        pooling,
        pad_id,
        query_prefix,
        passage_prefix,
        languages,
        matryoshka_dims: base_spec
            .as_ref()
            .map(|b| b.matryoshka_dims.clone())
            .unwrap_or_default(),
        supports_late_chunking: base_spec
            .as_ref()
            .map(|b| b.supports_late_chunking)
            .unwrap_or(false),
    })
}

fn run_model_install_local(
    id: &str,
    grant: bool,
    weights_file: &str,
    opts: &rgy_cli::Opts,
) -> Result<(), String> {
    let weights_src = PathBuf::from(weights_file);
    if !weights_src.is_file() {
        return Err(format!(
            "the weights file does not exist: {}",
            weights_src.display()
        ));
    }
    let vocab_src = resolve_local_vocab_path(&weights_src, opts.vocab.as_deref())?;
    let spec = build_local_model_spec(id, &weights_src, &vocab_src, opts)?;
    let scope = rgy_cli::Scope {
        id: spec.card.id.clone(),
        digest: spec.card.sha256.clone(),
        bytes: spec.card.byte_size,
        source: spec.source.clone(),
    };
    if !grant {
        rgy_engine::outln!("{}", scope.describe());
        rgy_engine::outln!("not installed: pass --yes to consent to this model and this digest");
        return Ok(());
    }

    // Validate the ONNX weights and tokenizer cleanly BEFORE registering in models.txt.
    let vocab_text =
        std::fs::read_to_string(&vocab_src).map_err(|e| format!("cannot read vocabulary: {e}"))?;
    match spec.kind {
        rgy_embed::registry::ModelKind::Embedder => {
            rgy_embed::onnx::native::NativeOnnxBackend::load_with_spec(
                &weights_src,
                &vocab_text,
                &spec,
            )
            .map_err(|e| format!("cannot load local ONNX embedder: {e}"))?;
        }
        rgy_embed::registry::ModelKind::Reranker => {
            rgy_embed::onnx::native::NativeCrossEncoder::load_with_spec(
                &weights_src,
                &vocab_text,
                &spec,
            )
            .map_err(|e| format!("cannot load local ONNX reranker: {e}"))?;
        }
    }

    let directory = model_directory(opts, &spec.card.id);
    std::fs::create_dir_all(&directory)
        .map_err(|e| format!("cannot create the model's directory: {e}"))?;
    let dst_weights = directory.join(&spec.weights_name);
    let dst_vocab = directory.join(&spec.vocab_name);
    if weights_src != dst_weights {
        std::fs::copy(&weights_src, &dst_weights)
            .map_err(|e| format!("cannot copy weights: {e}"))?;
    }
    if vocab_src != dst_vocab {
        std::fs::copy(&vocab_src, &dst_vocab)
            .map_err(|e| format!("cannot copy vocabulary: {e}"))?;
    }
    write_local_spec(&directory, &spec)?;

    let mut models = read_models(opts);
    models.install(rgy_cli::Installed {
        id: spec.card.id.clone(),
        dim: spec.card.dim,
        digest: spec.card.sha256.clone(),
        path: directory.display().to_string(),
    });
    write_models(opts, &models)?;
    rgy_engine::outln!("installed {}", spec.card.id);
    rgy_engine::outln!("the model is at {}", directory.display());
    rgy_engine::outln!("run `rgy sync` to rebuild semantic vectors with this model");
    Ok(())
}

/// Install a model, with an explicit consent.
///
/// The consent is for a SPECIFIC model: the id, its pinned digest, its
/// size and where the bytes come from are printed, and the install is
/// refused unless the bytes hash to that digest. A consent for one digest
/// is not a consent for another.
///
/// If `--file <model.onnx>` is provided, installs from local weights + tokenizer
/// without requiring `--allow-network`, writing `spec.json` beside the weights.
///
/// Otherwise, downloads a cataloged model with `--allow-network --yes`.
pub fn run_model_install(
    id: &str,
    grant: bool,
    allow_network: bool,
    opts: &rgy_cli::Opts,
) -> Result<(), String> {
    if let Some(weights_file) = opts.file.as_deref() {
        return run_model_install_local(id, grant, weights_file, opts);
    }
    let spec = rgy_embed::registry::find(id).ok_or_else(|| {
        format!("no model named {id} is known to this build; `rgy model` lists them (or pass `--file <model.onnx>` for a local model)")
    })?;
    let scope = rgy_cli::Scope {
        id: spec.card.id.clone(),
        digest: spec.card.sha256.clone(),
        bytes: spec.card.byte_size,
        source: spec.source.clone(),
    };
    if !grant {
        // The refusal is the CONSENT: it says what would happen.
        rgy_engine::outln!("{}", scope.describe());
        rgy_engine::outln!("not installed: pass --yes to consent to this model and this digest");
        return Ok(());
    }
    if !allow_network {
        return Err(String::from(
            "the model is downloaded, and the download needs --allow-network",
        ));
    }

    // The model's directory in the cache: the weights and the vocabulary
    // beside each other, because a model is the pair.
    let directory = model_directory(opts, &spec.card.id);
    std::fs::create_dir_all(&directory)
        .map_err(|e| format!("cannot create the model's directory: {e}"))?;
    let weights = directory.join(&spec.weights_name);
    let vocab = directory.join(&spec.vocab_name);

    // The bytes are verified BEFORE they are used, and a byte that does
    // not hash to the pinned digest is a byte the install refuses.
    let downloaded = rgy_cli::download::fetch(&spec.source, &weights)
        .map_err(|e| format!("the weights could not be downloaded: {e}"))?;
    if downloaded != spec.card.byte_size {
        let _ = std::fs::remove_file(&weights);
        return Err(format!(
            "the weights are {downloaded} bytes; the pinned size is {}",
            spec.card.byte_size
        ));
    }
    let weight_bytes =
        std::fs::read(&weights).map_err(|e| format!("cannot read the weights back: {e}"))?;
    let weight_digest = rgy_cli::models::hex(&rgy_core::sha256::sha256(&weight_bytes));
    if !weight_digest.eq_ignore_ascii_case(&spec.card.sha256) {
        let _ = std::fs::remove_file(&weights);
        return Err(format!(
            "the weights hash to {weight_digest}; the pinned digest is {}",
            spec.card.sha256
        ));
    }

    let _ = rgy_cli::download::fetch(&spec.vocab_source, &vocab)
        .map_err(|e| format!("the vocabulary could not be downloaded: {e}"))?;
    let vocab_bytes =
        std::fs::read(&vocab).map_err(|e| format!("cannot read the vocabulary back: {e}"))?;
    let vocab_digest = rgy_cli::models::hex(&rgy_core::sha256::sha256(&vocab_bytes));
    if !vocab_digest.eq_ignore_ascii_case(&spec.vocab_sha256) {
        let _ = std::fs::remove_file(&vocab);
        let _ = std::fs::remove_file(&weights);
        return Err(format!(
            "the vocabulary hashes to {vocab_digest}; the pinned digest is {}",
            spec.vocab_sha256
        ));
    }

    let mut models = read_models(opts);
    models.install(rgy_cli::Installed {
        id: spec.card.id.clone(),
        dim: spec.card.dim,
        digest: spec.card.sha256.clone(),
        path: directory.display().to_string(),
    });
    write_models(opts, &models)?;
    rgy_engine::outln!("installed {}", spec.card.id);
    rgy_engine::outln!("the model is at {}", directory.display());
    Ok(())
}

/// Where a model lives in the cache.
fn model_directory(opts: &rgy_cli::Opts, id: &str) -> PathBuf {
    let raw = id.rsplit(['/', '\\']).next().unwrap_or(id);
    let safe: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let short = if safe.is_empty() { "model" } else { &safe };
    index_root(opts).join("models").join(short)
}

/// Remove an installed model.
pub fn run_model_remove(id: &str, opts: &rgy_cli::Opts) -> Result<(), String> {
    let mut models = read_models(opts);
    if !models.remove(id) {
        return Err(format!("no model named {id}"));
    }
    write_models(opts, &models)?;
    rgy_engine::outln!("removed {id}");
    Ok(())
}

/// The exchange's shared secret.
///
/// It is the passphrase that seals the bundle, and it is the SAME
/// passphrase on both machines. It comes from the environment and it is
/// never written down: the bundle carries the salt, and the key is
/// derived from the passphrase with the salt.
fn exchange_secret() -> Result<String, String> {
    std::env::var("RGY_SYNC_SECRET")
        .map_err(|_| String::from("the exchange needs a shared secret; set RGY_SYNC_SECRET"))
}

/// The index's namespace: a random id that keeps the peers' files apart.
///
/// It is written once and kept: the file ids are mapped through it, and
/// a namespace that changed would make the same peer a different peer.
fn namespace(opts: &rgy_cli::Opts) -> Result<u64, String> {
    let path = index_root(opts).join("namespace.bin");
    if let Ok(bytes) = std::fs::read(&path)
        && bytes.len() >= 8
    {
        let mut id = [0u8; 8];
        id.copy_from_slice(&bytes[..8]);
        return Ok(u64::from_le_bytes(id));
    }
    let mut random = [0u8; 8];
    if !rgy_platform::adapters::ids::random_bytes(&mut random) {
        return Err(String::from(
            "the system's entropy source did not answer, so the namespace cannot be made",
        ));
    }
    let id = u64::from_le_bytes(random);
    let _ = std::fs::create_dir_all(index_root(opts));
    std::fs::write(&path, random).map_err(|e| format!("cannot write the namespace: {e}"))?;
    Ok(id)
}

/// The name this machine answers to.
///
/// It is the peer's name in the paths of the documents it sends, so the
/// reader can see where a result came from.
fn peer_name(opts: &rgy_cli::Opts) -> String {
    if let Some(name) = &opts.peer {
        return name.clone();
    }
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| String::from("peer"))
}

/// Export the index's documents into an exchange bundle.
///
/// The consent is asked for BEFORE anything is written, and it says what
/// would be written: the peer, the number of documents, the bytes and
/// where they would go. A reader who is not told what leaves the machine
/// cannot consent to it.
pub fn run_sync_export(
    out: &std::path::Path,
    grant: bool,
    opts: &rgy_cli::Opts,
) -> Result<(), String> {
    let index_root = index_root(opts);
    let store = rgy_store::store::Store::open_with_key(&index_root, index_key(opts)?)
        .map_err(|e| format!("cannot open the index at {}: {e}", index_root.display()))?;
    let Some(manifest) = store.current_manifest() else {
        return Err(String::from(
            "there is no index to exchange; run `rgy sync` first",
        ));
    };
    let peer = peer_name(opts);
    let secret = exchange_secret()?;

    // The salt: a fresh one for this bundle, so two bundles with the same
    // passphrase have different keys.
    let mut random = [0u8; 16];
    if !rgy_platform::adapters::ids::random_bytes(&mut random) {
        return Err(String::from(
            "the system's entropy source did not answer, so the salt cannot be made",
        ));
    }
    let salt = rgy_core::bundle::Bundle::fresh_salt(&random);

    // The scope: what would leave this machine.
    let documents = rgy_store::bundle::export_documents(
        &store,
        &manifest,
        namespace(opts)?,
        &peer,
        &salt,
        secret.as_bytes(),
    )
    .map_err(|e| format!("cannot gather the documents: {e}"))?;
    if !grant {
        rgy_engine::outln!("the exchange bundle would hold");
        rgy_engine::outln!("  peer:  {peer}");
        rgy_engine::outln!("  bytes: {}", documents.len());
        rgy_engine::outln!("  to:    {}", out.display());
        rgy_engine::outln!("not written: pass --allow-share to consent to this");
        return Ok(());
    }
    if let Some(parent) = out.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(out, &documents).map_err(|e| format!("cannot write the bundle: {e}"))?;
    rgy_engine::outln!("wrote {} bytes to {}", documents.len(), out.display());
    Ok(())
}

/// Import a peer's documents into the index.
///
/// The bundle is verified before anything is read out of it, and the
/// consent is asked for before anything is indexed.
pub fn run_sync_import(
    from: &std::path::Path,
    grant: bool,
    opts: &rgy_cli::Opts,
) -> Result<(), String> {
    let bytes = std::fs::read(from).map_err(|e| format!("cannot read the bundle: {e}"))?;
    let secret = exchange_secret()?;
    let (peer, documents) = rgy_store::bundle::import_documents(&bytes, secret.as_bytes())
        .map_err(|e| format!("the bundle is not readable: {e}"))?;
    if !grant {
        rgy_engine::outln!("the bundle from {peer} would add");
        rgy_engine::outln!("  documents: {}", documents.len());
        rgy_engine::outln!("  to:        {}", index_root(opts).display());
        rgy_engine::outln!("not imported: pass --allow-share to consent to this");
        return Ok(());
    }
    run_sync_with(opts, Some((&peer, &documents)))?;
    rgy_engine::outln!("imported {} documents from {peer}", documents.len());
    Ok(())
}

/// Serve this index's documents to a peer.
///
/// The consent is asked for BEFORE the socket is opened, and it says what
/// would happen: the address, and that the documents leave this machine.
/// The documents themselves are SEALED before they go — the peer receives a
/// blob it can only open with the shared secret, and the plaintext never
/// leaves this machine.
pub fn run_sync_serve(opts: &rgy_cli::Opts) -> Result<(), String> {
    let address = opts
        .address
        .clone()
        .unwrap_or_else(rgy_platform::adapters::socket::default_address);
    let index_root = index_root(opts);
    let peer = peer_name(opts);
    if !opts.allow_network {
        rgy_engine::outln!("this would serve the index's documents");
        rgy_engine::outln!("  peer:     {peer}");
        rgy_engine::outln!("  address:  {address}");
        rgy_engine::outln!("  documents leave this machine, sealed with the shared secret");
        rgy_engine::outln!("not serving: pass --allow-network to consent to this");
        return Ok(());
    }
    let store = rgy_store::store::Store::open_with_key(&index_root, index_key(opts)?)
        .map_err(|e| format!("cannot open the index at {}: {e}", index_root.display()))?;
    let secret = exchange_secret()?;
    let space = namespace(opts)?;
    rgy_platform::adapters::socket::serve_bundles(&address, || {
        // The bundle is built again for each peer: a snapshot that goes
        // stale quietly is worse than no service. And each bundle gets a
        // fresh random salt so served bundles never share a derived key.
        let mut salt = [0u8; 16];
        if !rgy_platform::adapters::ids::random_bytes(&mut salt) {
            return Err(std::io::Error::other(
                "the system's entropy source did not answer, so the salt cannot be made",
            ));
        }
        let Some(manifest) = store.current_manifest() else {
            return Err(std::io::Error::other("there is no index to serve"));
        };
        let bundle = rgy_store::bundle::export_documents(
            &store,
            &manifest,
            space,
            &peer,
            &rgy_core::bundle::Bundle::fresh_salt(&salt),
            secret.as_bytes(),
        )
        .map_err(|e| std::io::Error::other(format!("cannot gather the documents: {e}")))?;
        Ok(bundle)
    })
    .map_err(|e| format!("cannot serve on {address}: {e}"))
}

/// Fetch a peer's documents and index them.
///
/// The consent is asked for BEFORE the socket is opened ✓ — a search query
/// never implies a network call ✓ — and the bundle that arrives is opened
/// with the shared secret, so a peer without it gets nothing.
pub fn run_sync_pull(opts: &rgy_cli::Opts) -> Result<(), String> {
    let address = opts
        .address
        .clone()
        .unwrap_or_else(rgy_platform::adapters::socket::default_address);
    if !opts.allow_network {
        rgy_engine::outln!("this would fetch a peer's documents");
        rgy_engine::outln!("  address:  {address}");
        rgy_engine::outln!("  documents from another machine would be indexed here");
        rgy_engine::outln!("not fetching: pass --allow-network to consent to this");
        return Ok(());
    }
    let secret = exchange_secret()?;
    let bytes = rgy_platform::adapters::socket::fetch_bundle(&address)
        .map_err(|e| format!("cannot fetch from {address}: {e}"))?;
    let (peer, documents) = rgy_store::bundle::import_documents(&bytes, secret.as_bytes())
        .map_err(|e| format!("the bundle is not readable: {e}"))?;
    run_sync_with(opts, Some((&peer, &documents)))?;
    rgy_engine::outln!("imported {} documents from {peer}", documents.len());
    Ok(())
}

/// The saved searches, and the local history.
///
/// Both live in the index directory, as plain text, and both are local.
/// The history is opt-in: `--history` turns it on for one run, and it is
/// off until the reader asks.
pub fn saved_path(opts: &rgy_cli::Opts) -> PathBuf {
    index_root(opts).join("saved-searches.txt")
}

/// Read the saved searches and the history.
pub fn read_saved(opts: &rgy_cli::Opts) -> rgy_cli::Saved {
    let path = saved_path(opts);
    match std::fs::read_to_string(&path) {
        Ok(text) => rgy_cli::Saved::from_text(&text),
        Err(_) => rgy_cli::Saved::new(Vec::new()),
    }
}

/// Write the saved searches and the history.
fn write_saved(opts: &rgy_cli::Opts, saved: &rgy_cli::Saved) -> Result<(), String> {
    let path = saved_path(opts);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&path, saved.to_text())
        .map_err(|e| format!("cannot write the saved searches: {e}"))
}

/// The list of saved searches, and of the remembered queries.
pub fn run_saved(opts: &rgy_cli::Opts) -> Result<(), String> {
    let saved = read_saved(opts);
    let mut out = std::io::stdout();
    for entry in saved.saved() {
        let _ = writeln!(out, "{}\t{}", entry.name, entry.query);
    }
    for entry in saved.history() {
        let _ = writeln!(out, "\t{}", entry.query);
    }
    let _ = out.flush();
    Ok(())
}

/// Remove a saved search.
pub fn remove_saved(name: &str, opts: &rgy_cli::Opts) -> Result<(), String> {
    let mut saved = read_saved(opts);
    let before = saved.saved().len();
    saved.remove(name);
    if saved.saved().len() == before {
        return Err(format!("no saved search named {name}"));
    }
    write_saved(opts, &saved)?;
    rgy_engine::outln!("removed {name}");
    Ok(())
}

/// The remembered queries, most recent first.
///
/// The history is opt-in: it is off until the reader asks for it with
/// `--history`, because a tool that remembers every query by default keeps
/// a record of what its user was looking for, and that record should be a
/// decision rather than a default.
pub fn run_history(limit: usize, clear: bool, opts: &rgy_cli::Opts) -> Result<(), String> {
    let mut saved = read_saved(opts);
    if clear {
        saved.clear_history();
        write_saved(opts, &saved)?;
        rgy_engine::outln!("the history is cleared");
        return Ok(());
    }
    let mut out = std::io::stdout();
    for entry in saved.history().into_iter().rev().take(limit) {
        let _ = writeln!(out, "{}", entry.query);
    }
    let _ = out.flush();
    Ok(())
}

/// Save a query under a name.
pub fn run_save(name: &str, query: &str, opts: &rgy_cli::Opts) -> Result<(), String> {
    if !rgy_cli::saved::name_is_usable(name) {
        return Err(String::from(
            "a saved search's name may not be empty or hold a tab",
        ));
    }
    let mut saved = read_saved(opts);
    let when = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    saved.save(name, query, when);
    write_saved(opts, &saved)?;
    rgy_engine::outln!("saved {name}");
    Ok(())
}

/// Remember a query in the local history, when the reader asked for it.
pub fn remember(query: &str, opts: &rgy_cli::Opts) {
    if !opts.history || query.is_empty() {
        return;
    }
    let mut saved = read_saved(opts);
    let when = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    saved.remember(query, when, rgy_cli::HISTORY_KEPT);
    let _ = write_saved(opts, &saved);
}

/// The query saved under a name.
pub fn saved_query(name: &str, opts: &rgy_cli::Opts) -> Option<String> {
    read_saved(opts).query_of(name).map(String::from)
}

/// The index's key: report it, or create it.
///
/// The key material is the operating system's protected key when the
/// machine has a keyring, and a salt and an iteration count when it does
/// not — and the passphrase is never written down either way: it comes
/// from the environment, it is used, and it is gone.
pub fn run_key(init: bool, opts: &rgy_cli::Opts) -> Result<(), String> {
    let root = index_root(opts);
    let keys = rgy_platform::adapters::keys::KeyStore::new(&root);
    if init {
        if keys.exists() {
            return Err(String::from(
                "the index already has key material; remove it to start again",
            ));
        }
        if rgy_platform::adapters::keyring::has_a_keyring() {
            keys.create_with_a_keyring()
                .map_err(|e| format!("cannot create the key material: {e}"))?;
            rgy_engine::outln!(
                "created the key material: the key is held by {}",
                rgy_platform::adapters::keyring::keyring_name()
            );
            rgy_engine::outln!(
                "the index opens with this account; there is no passphrase to remember"
            );
            return Ok(());
        }
        keys.create_with_a_passphrase()
            .map_err(|e| format!("cannot create the key material: {e}"))?;
        rgy_engine::outln!(
            "created the key material: {} iterations, PBKDF2-HMAC-SHA256",
            keys.iterations().unwrap_or(0)
        );
        rgy_engine::outln!("set RGY_INDEX_PASSPHRASE to the passphrase that opens it");
        return Ok(());
    }
    if !keys.exists() {
        rgy_engine::outln!("the index is not sealed: it has no key material");
        return Ok(());
    }
    match keys.strategy() {
        Ok(rgy_platform::adapters::keys::Strategy::Keyring) => {
            rgy_engine::outln!(
                "the index is sealed: the key is held by {}",
                rgy_platform::adapters::keyring::keyring_name()
            );
        }
        _ => {
            rgy_engine::outln!(
                "the index is sealed: PBKDF2-HMAC-SHA256, {} iterations",
                keys.iterations().unwrap_or(0)
            );
        }
    }
    Ok(())
}

/// The key the index is opened with, if it has one.
///
/// An index with key material that cannot be opened is REFUSED: opening it
/// without the key would read ciphertext as text.
pub fn index_key(opts: &rgy_cli::Opts) -> Result<Option<[u8; 32]>, String> {
    let root = index_root(opts);
    let keys = rgy_platform::adapters::keys::KeyStore::new(&root);
    if !keys.exists() {
        return Ok(None);
    }
    // The passphrase is only asked for when the key actually comes from
    // one: the keyring route needs the login, not a secret.
    let passphrase = match keys.strategy() {
        Ok(rgy_platform::adapters::keys::Strategy::Keyring) => None,
        _ => Some(std::env::var("RGY_INDEX_PASSPHRASE").map_err(|_| {
            String::from("the index is sealed; set RGY_INDEX_PASSPHRASE to open it")
        })?),
    };
    let key = keys
        .key(passphrase.as_ref().map(|p| p.as_bytes()))
        .map_err(|e| format!("cannot open the index's key: {e}"))?;
    Ok(Some(key))
}

/// Answer a query from the retrieval index.
///
/// This is the **lexical** arm of the new stack: the query's terms are
/// folded, the lexical segment is asked for them, and the hits are scored
/// with BM25 and rendered. It runs beside the name engine's search, not
/// instead of it — the name engine answers "which file is called X" and
/// this answers "which text says X".
pub fn run_retrieval(query: &str, opts: &rgy_cli::Opts) -> Result<(), String> {
    ensure_starred_indexed(opts);
    // The session holds the index, the model and the graph; the question is
    // answered from what is already in memory. The one-shot path and the
    // resident daemon use the SAME session, so there is one implementation
    // of the retrieval and not a fast one and a slow one that disagree.
    let session = crate::session::RetrievalSession::open(opts)?;
    let rendered = session.answer(query, opts.limit)?;

    // The result set is written so `rgy open <id>` can find what the
    // search found, and it is written in the order the reader saw.
    write_result_set(&index_root(opts), &rendered);

    if opts.json {
        rgy_engine::outln!(
            "{}",
            rgy_cli::to_json_string(&rgy_cli::render_result_json(&rendered, opts.limit))
        );
    } else if opts.count {
        rgy_engine::outln!("{}", rendered.len());
    } else {
        rgy_engine::outln!("{}", rgy_cli::render_result(&rendered, opts.limit));
    }
    // The rg convention the whole tool follows: 0 for a match, 1 for no
    // match, 2 for an error. A script that reads the status must be able
    // to tell "nothing matched" from "the command failed".
    if rendered.is_empty() {
        std::process::exit(1);
    }
    Ok(())
}

fn open_path(target: &str, offset: u64) -> Result<(), String> {
    let _ = offset;
    #[cfg(target_os = "windows")]
    let result = {
        use std::os::windows::process::CommandExt;
        if target.contains('"') || target.contains('\0') {
            return Err(format!("cannot open {target}: invalid path character"));
        }
        let spelled = target.replace('/', "\\");
        std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{spelled}\""))
            .spawn()
            .map(|_| ())
    };
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open")
        .arg(target)
        .spawn()
        .map(|_| ());
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = std::process::Command::new("xdg-open")
        .arg(target)
        .spawn()
        .map(|_| ());
    result.map_err(|e| format!("cannot open {target}: {e}"))
}
