// SPDX-License-Identifier: AGPL-3.0-only

//! The store: the crate that writes what the others define.
//!
//! Everything here touches the filesystem, and it does so in the order the
//! design's §6.5 gives, because that order is the whole of the crash
//! safety:
//!
//! 1. write the new segments, `fsync` each one;
//! 2. write the generation manifest to a temporary file, `fsync` it;
//! 3. `rename` it into place, `fsync` the directory;
//! 4. publish the generation pointer, `fsync` it;
//! 5. collect the generations nobody points at.
//!
//! A crash before step 4 leaves the previous generation live. A crash during
//! step 4 leaves one of the two pointer slots valid. Nothing is ever
//! published twice, and nothing is ever published half-written.

use alloc::vec::Vec;

use rgy_core::format::{SegmentKind, SegmentRef};
use rgy_proto::endpoint::STORE_POINTER_FILE;

use crate::manifest::{GenerationPointer, Manifest};
use crate::segment::SegmentBuilder;

/// How many generations are kept.
pub const GENERATIONS_KEPT: u64 = 3;

/// The store's layout under its root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub root: std::path::PathBuf,
}

impl Layout {
    /// The layout under a root directory.
    pub fn new(root: &std::path::Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }

    /// The generation pointer file. Its name is the protocol's, because
    /// `rgy-autostart` asks whether the store was built by looking for it.
    pub fn pointer(&self) -> std::path::PathBuf {
        self.root.join(STORE_POINTER_FILE)
    }

    /// The directory of the generation manifests.
    pub fn generations(&self) -> std::path::PathBuf {
        self.root.join("gen")
    }

    /// The manifest of one generation.
    pub fn manifest(&self, generation: u64) -> std::path::PathBuf {
        self.generations()
            .join(format!("{generation:020}.manifest"))
    }

    /// The directory of the segments.
    pub fn segments(&self) -> std::path::PathBuf {
        self.root.join("seg")
    }

    /// The file of one segment.
    pub fn segment(&self, generation: u64, kind: SegmentKind, seq: u16) -> std::path::PathBuf {
        self.segments()
            .join(format!("{generation:020}-{kind:?}-{seq}.rgyseg"))
    }

    /// The write-ahead log.
    pub fn wal(&self) -> std::path::PathBuf {
        self.root.join("index.wal")
    }
}

/// The store.
///
/// The key is OPTIONAL and it is what decides whether the segments are
/// sealed: a store with a key writes sealed segments and a store without
/// one writes plain ones. There is no "encrypted" mode that is only
/// sometimes on — the key IS the mode.
#[derive(Debug, Clone)]
pub struct Store {
    layout: Layout,
    key: Option<[u8; 32]>,
}

impl Store {
    /// A store over a root directory. The directory is created if it is not
    /// there.
    pub fn open(root: &std::path::Path) -> std::io::Result<Self> {
        Self::open_with_key(root, None)
    }

    /// A store over a root directory, with a key.
    ///
    /// With a key the segments are sealed at rest; without one they are
    /// plain. A store that finds a sealed segment and has no key refuses
    /// it rather than reading ciphertext as text.
    pub fn open_with_key(root: &std::path::Path, key: Option<[u8; 32]>) -> std::io::Result<Self> {
        let layout = Layout::new(root);
        std::fs::create_dir_all(&layout.root)?;
        std::fs::create_dir_all(layout.generations())?;
        std::fs::create_dir_all(layout.segments())?;
        Ok(Self { layout, key })
    }

    /// Whether this store seals what it writes.
    pub fn is_sealed(&self) -> bool {
        self.key.is_some()
    }

    /// The store's layout.
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// The current generation, if there is one.
    pub fn current_generation(&self) -> Option<u64> {
        let bytes = std::fs::read(self.layout.pointer()).ok()?;
        GenerationPointer::decode(&bytes).map(|p| p.generation)
    }

    /// The manifest of the current generation.
    pub fn current_manifest(&self) -> Option<Manifest> {
        let generation = self.current_generation()?;
        let bytes = std::fs::read(self.layout.manifest(generation)).ok()?;
        Manifest::decode(&bytes)
    }

    /// Write a segment and return its record count.
    ///
    /// With a key the payload is sealed, the header says so, and the
    /// checksum is of the sealed bytes.
    pub fn write_segment(
        &self,
        generation: u64,
        kind: SegmentKind,
        seq: u16,
        builder: &SegmentBuilder,
    ) -> std::io::Result<SegmentRef> {
        let path = self.layout.segment(generation, kind, seq);
        let bytes = match &self.key {
            Some(key) => {
                let plain = builder.clone().finish();
                // The plaintext is the payload of the built segment; the
                // header is rebuilt around the sealed bytes.
                let payload = &plain[crate::segment::SEGMENT_HEADER_LEN..];
                crate::segment::seal_segment(
                    key,
                    generation,
                    kind,
                    seq,
                    0,
                    builder.record_count(),
                    payload,
                )
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?
            }
            None => builder.clone().finish(),
        };
        write_atomic(&path, &bytes)?;
        Ok(SegmentRef {
            kind,
            seq,
            crc32: rgy_core::format::crc32(&bytes),
            generation,
            offset: 0,
            length: bytes.len() as u64,
            record_count: builder.record_count(),
        })
    }

    /// Consume a segment builder and write it atomically without cloning its payload.
    pub fn write_segment_owned(
        &self,
        generation: u64,
        kind: SegmentKind,
        seq: u16,
        builder: SegmentBuilder,
    ) -> std::io::Result<SegmentRef> {
        let path = self.layout.segment(generation, kind, seq);
        let record_count = builder.record_count();
        match &self.key {
            Some(key) => {
                let sealed = crate::segment::seal_segment(
                    key,
                    generation,
                    kind,
                    seq,
                    0,
                    record_count,
                    builder.payload_bytes(),
                )
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
                drop(builder);
                write_atomic(&path, &sealed)?;
                Ok(SegmentRef {
                    kind,
                    seq,
                    crc32: rgy_core::format::crc32(&sealed),
                    generation,
                    offset: 0,
                    length: sealed.len() as u64,
                    record_count,
                })
            }
            None => {
                let (header, payload) = builder.finish_parts();
                write_atomic_parts(&path, &header, &payload)?;
                let length = (header.len() + payload.len()) as u64;
                let crc32 = rgy_core::format::crc32_pair(&header, &payload);
                Ok(SegmentRef {
                    kind,
                    seq,
                    crc32,
                    generation,
                    offset: 0,
                    length,
                    record_count,
                })
            }
        }
    }

    /// Read a segment's payload, opening it when it is sealed.
    ///
    /// A sealed segment read without a key is REFUSED: a reader that read
    /// ciphertext as text would answer with noise, and noise that looks
    /// like an answer is worse than an error.
    pub fn read_segment_payload(
        &self,
        generation: u64,
        kind: SegmentKind,
        seq: u16,
    ) -> std::io::Result<Vec<u8>> {
        let path = self.layout.segment(generation, kind, seq);
        let bytes = std::fs::read(&path)?;
        crate::segment::SegmentInfo::into_payload_from_vec(bytes, self.key.as_ref(), seq)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))
    }

    /// Publish a generation.
    ///
    /// The manifest is written first and the pointer second: the pointer is
    /// what makes the generation live, and it is only written once
    /// everything it names is durable.
    pub fn publish(&self, manifest: &Manifest) -> std::io::Result<u64> {
        let generation = manifest.head.generation;
        let manifest_path = self.layout.manifest(generation);
        let bytes = manifest.encode();
        write_atomic(&manifest_path, &bytes)?;

        // The pointer: the new generation goes in the slot the old one was
        // not in, so a torn write leaves the old one readable.
        let previous = self.current_generation().unwrap_or(0);
        let slot = if previous.is_multiple_of(2) { 1 } else { 0 };
        let pointer = GenerationPointer { generation, slot };
        let pointer_path = self.layout.pointer();
        write_atomic(&pointer_path, &pointer.encode())?;

        self.collect(generation);
        Ok(generation)
    }

    /// Remove the generations nobody points at.
    ///
    /// The current generation and the two before it are kept: a reader that
    /// opened an older generation must still find it.
    pub fn collect(&self, current: u64) {
        let dir = self.layout.generations();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        let mut kept_manifests = Vec::new();
        let mut parse_failed = false;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some(number) = name.strip_suffix(".manifest") else {
                continue;
            };
            let Ok(generation) = number.parse::<u64>() else {
                continue;
            };
            if generation + GENERATIONS_KEPT <= current {
                let _ = std::fs::remove_file(entry.path());
            } else {
                kept_manifests.push(entry.path());
            }
        }
        if kept_manifests.is_empty() {
            return;
        }
        let mut live_refs: std::collections::HashSet<(u64, u8, u16)> =
            std::collections::HashSet::new();
        for mpath in kept_manifests {
            let Ok(bytes) = std::fs::read(&mpath) else {
                parse_failed = true;
                break;
            };
            let Some(manifest) = Manifest::decode(&bytes) else {
                parse_failed = true;
                break;
            };
            for r in &manifest.segments {
                live_refs.insert((r.generation, r.kind as u8, r.seq));
            }
        }
        if parse_failed {
            return;
        }
        let seg_dir = self.layout.segments();
        let Ok(seg_entries) = std::fs::read_dir(&seg_dir) else {
            return;
        };
        for entry in seg_entries.flatten() {
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            if let Some((seg_gen, kind_u8, seq)) = parse_segment_filename(&name_s)
                && seg_gen + GENERATIONS_KEPT <= current
                && !live_refs.contains(&(seg_gen, kind_u8, seq))
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

fn parse_segment_filename(name: &str) -> Option<(u64, u8, u16)> {
    let stem = name.strip_suffix(".rgyseg")?;
    let (gen_s, rest) = stem.split_once('-')?;
    let (kind_s, seq_s) = rest.split_once('-')?;
    let generation = gen_s.parse::<u64>().ok()?;
    let seq = seq_s.parse::<u16>().ok()?;
    let kind_u8 = match kind_s {
        "Document" => SegmentKind::Document as u8,
        "Lexical" => SegmentKind::Lexical as u8,
        "Chunk" => SegmentKind::Chunk as u8,
        "Vector" => SegmentKind::Vector as u8,
        "Entity" => SegmentKind::Entity as u8,
        "NGram" => SegmentKind::NGram as u8,
        "Wal" => SegmentKind::Wal as u8,
        _ => return None,
    };
    Some((generation, kind_u8, seq))
}

static TMP_NONCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Write a file so that a reader never sees half of it.
///
/// The bytes go to a temporary name, they are flushed to the disk, and the
/// name is then replaced. A crash leaves the temporary file behind, which
/// nobody points at, rather than a truncated target.
fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_parts(path, bytes, &[])
}

fn write_atomic_parts(path: &std::path::Path, head: &[u8], tail: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    std::fs::create_dir_all(dir)?;
    let seq = TMP_NONCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id(),
        seq,
    ));
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        if !head.is_empty() {
            f.write_all(head)?;
        }
        if !tail.is_empty() {
            f.write_all(tail)?;
        }
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    // The directory entry must be durable too, or the rename itself can be
    // lost by a power cut.
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// The segments of a manifest, in the order they are listed.
pub fn segment_paths(layout: &Layout, manifest: &Manifest) -> Vec<std::path::PathBuf> {
    manifest
        .segments
        .iter()
        .map(|s| layout.segment(s.generation, s.kind, s.seq))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::segment::CHUNK_RECORD_LEN;

    fn temp_root(name: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("rgy-store-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn a_store_publishes_a_generation() {
        let root = temp_root("publish");
        let store = Store::open(&root).unwrap();
        assert_eq!(store.current_generation(), None);

        let mut manifest = Manifest::new(Manifest::head_for(1, 1));
        let mut builder = SegmentBuilder::new(SegmentKind::Chunk, 1);
        builder.push_record(&[0u8; CHUNK_RECORD_LEN]).unwrap();
        store
            .write_segment(1, SegmentKind::Chunk, 0, &builder)
            .unwrap();
        manifest.push(rgy_core::format::SegmentRef {
            kind: SegmentKind::Chunk,
            seq: 0,
            crc32: 0,
            generation: 1,
            offset: 0,
            length: (64 + CHUNK_RECORD_LEN) as u64,
            record_count: 1,
        });
        store.publish(&manifest).unwrap();

        assert_eq!(store.current_generation(), Some(1));
        let back = store.current_manifest().unwrap();
        assert_eq!(back.segments.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_second_generation_replaces_the_pointer_and_keeps_the_old_one() {
        let root = temp_root("two");
        let store = Store::open(&root).unwrap();
        for generation in 1..=3u64 {
            let mut manifest = Manifest::new(Manifest::head_for(generation, 0));
            manifest.head.wal_seq = generation;
            store.publish(&manifest).unwrap();
        }
        assert_eq!(store.current_generation(), Some(3));
        // The older manifests are still on disk.
        assert!(
            root.join("gen")
                .join(format!("{:020}.manifest", 1))
                .exists()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_old_generations_are_collected() {
        let root = temp_root("collect");
        let store = Store::open(&root).unwrap();
        for generation in 1..=8u64 {
            let manifest = Manifest::new(Manifest::head_for(generation, 0));
            store.publish(&manifest).unwrap();
        }
        assert_eq!(store.current_generation(), Some(8));
        // Only the current and the two before it survive.
        assert!(
            !root
                .join("gen")
                .join(format!("{:020}.manifest", 1))
                .exists()
        );
        assert!(
            root.join("gen")
                .join(format!("{:020}.manifest", 8))
                .exists()
        );
        assert!(
            root.join("gen")
                .join(format!("{:020}.manifest", 7))
                .exists()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_layout_names_the_files() {
        let layout = Layout::new(std::path::Path::new("/tmp/x"));
        assert!(layout.pointer().ends_with("GENERATION"));
        assert!(
            layout
                .manifest(7)
                .ends_with("00000000000000000007.manifest")
        );
        assert!(layout.wal().ends_with("index.wal"));
    }

    #[test]
    fn collect_prunes_unreferenced_expired_segments_and_keeps_live_ones() {
        let root = temp_root("collect_segs");
        let store = Store::open(&root).unwrap();

        // Generation 1 writes a segment only referenced by gen 1 (expired by gen 4).
        let mut stale_builder = SegmentBuilder::new(SegmentKind::Chunk, 1);
        stale_builder.push_record(&[1u8; CHUNK_RECORD_LEN]).unwrap();
        let stale_ref = store
            .write_segment(1, SegmentKind::Chunk, 0, &stale_builder)
            .unwrap();
        let mut m1 = Manifest::new(Manifest::head_for(1, 1));
        m1.push(stale_ref);
        store.publish(&m1).unwrap();

        // Generation 1 also writes a shared segment referenced by generation 2 (which stays live at gen 4).
        let mut shared_builder = SegmentBuilder::new(SegmentKind::Document, 1);
        shared_builder
            .push_record(&[2u8; CHUNK_RECORD_LEN])
            .unwrap();
        let shared_ref = store
            .write_segment(1, SegmentKind::Document, 1, &shared_builder)
            .unwrap();

        for generation in 2..=4u64 {
            let mut m = Manifest::new(Manifest::head_for(generation, u64::from(generation == 2)));
            if generation == 2 {
                m.push(shared_ref);
            }
            store.publish(&m).unwrap();
        }

        // Gen 1 Chunk seq 0 is expired and unreferenced -> deleted.
        assert!(!store.layout.segment(1, SegmentKind::Chunk, 0).exists());
        // Gen 1 Document seq 1 is expired by gen number, but still referenced by kept gen 2 -> preserved.
        assert!(store.layout.segment(1, SegmentKind::Document, 1).exists());

        let _ = std::fs::remove_dir_all(&root);
    }
}
