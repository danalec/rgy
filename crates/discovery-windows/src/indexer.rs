// SPDX-License-Identifier: AGPL-3.0-only

//! MFT walk and USN tailing: the two ways this indexer learns about files.

use alloc::vec;
use alloc::vec::Vec;

use crate::ntfs;
use crate::ntfs::ROOT_FRN;
use crate::volume::{Volume, VolumeError};

/// Upper bound on `$MFT` records read (guards against corrupt volumes).
const MAX_RECORDS: u64 = 16_000_000;

/// Skip the torn tail of a record overlapping `gap_end`; returns `(skip, next_offset)`.
fn resume_after_gap(gap_end: u64, rec_size: u64) -> (u64, u64) {
    let skip = (rec_size - gap_end % rec_size) % rec_size;
    (skip, gap_end + skip)
}

/// Indexed directory entry prior to grouping into DFS [`Listing`]s.
#[derive(Clone, Debug)]
pub struct NameRow {
    /// Raw FRN (no volume ordinal) of the record owning this name — the directory linkage when `is_dir`.
    pub frn: u64,
    pub parent_frn: u64,
    pub name: Vec<u8>,
    pub is_dir: bool,
    /// True link reparse point (junction / symlink / mount): a `link` kind in the name index, whatever the record's dir bit says.
    pub link: bool,
    /// Cloud Files / Virtual Files placeholder (`IO_REPARSE_TAG_CLOUD*`): keeps its file or directory kind and carries `FLAG_CLOUD`.
    pub cloud: bool,
    pub size: u64,
    pub mtime: u32,
}

/// Excludes DOS-only 8.3 names and internal NTFS folders (parent 0..15 except root 5).
fn name_is_indexable(e: &ntfs::FileNameEntry) -> bool {
    if e.namespace == ntfs::NAMESPACE_DOS {
        return false;
    }
    let parent = ntfs::frn_number(e.parent_frn);
    !(parent < 0x10 && parent != ROOT_FRN)
}

/// Group [`NameRow`]s into DFS [`rgy_discovery::walk::Listing`]s (listing 0 = `root_frn`).
pub fn listings_from_rows(rows: &[NameRow], root_frn: u64) -> Vec<rgy_discovery::walk::Listing> {
    use alloc::collections::BTreeSet;
    use rgy_discovery::walk::{FLAG_CLOUD, KIND_DIR, KIND_FILE, KIND_LINK, Listing, NONE, RawEnt};

    let mut order: Vec<u32> = (0..rows.len() as u32).collect();
    order.sort_by_key(|&i| rows[i as usize].parent_frn);

    // Prevent cycles and deduplicate extension-record emissions.
    let mut visited_dirs: BTreeSet<u64> = BTreeSet::new();
    visited_dirs.insert(root_frn);

    let mut out: Vec<Listing> = Vec::new();
    let mut next_id = 1u32;
    // (parent_frn, slot in `out` to patch with this listing's id)
    let mut stack: Vec<(u64, Option<(usize, usize)>)> = vec![(root_frn, None)];
    while let Some((parent, fix)) = stack.pop() {
        let indices = rows_of(&order, rows, parent);
        if indices.is_empty() {
            continue;
        }
        let id = if fix.is_none() { 0 } else { next_id };
        if fix.is_some() {
            next_id += 1;
        }
        if let Some((li, ei)) = fix {
            out[li].ents[ei].child = id;
        }
        let mut names = Vec::new();
        let mut ents = Vec::new();
        let mut kids = Vec::new();
        let mut seen_in_dir: BTreeSet<(u64, &[u8])> = BTreeSet::new();
        for &ri in indices {
            let r = &rows[ri as usize];
            // Never follow self-parented root `.` or already-visited directory FRNs.
            if r.frn == parent && r.is_dir {
                continue;
            }
            if !seen_in_dir.insert((r.frn, r.name.as_slice())) {
                continue;
            }
            let name_off = names.len() as u32;
            names.extend_from_slice(&r.name);
            let base_kind = if r.link {
                KIND_LINK
            } else if r.is_dir {
                KIND_DIR
            } else {
                KIND_FILE
            };
            let kind = base_kind | if r.cloud { FLAG_CLOUD } else { 0 };
            let ei = ents.len();
            ents.push(RawEnt {
                name_off,
                name_len: r.name.len() as u16,
                kind,
                size: r.size,
                mtime: r.mtime,
                child: NONE,
            });
            if r.is_dir && !r.link && visited_dirs.insert(r.frn) {
                kids.push((r.frn, ei));
            }
        }
        let li = out.len();
        out.push(Listing { id, names, ents });
        // Reverse push: pop order gives the first dirent first (stack).
        for (child_frn, ei) in kids.into_iter().rev() {
            stack.push((child_frn, Some((li, ei))));
        }
    }
    out
}

fn rows_of<'a>(order: &'a [u32], rows: &[NameRow], parent: u64) -> &'a [u32] {
    let start = order.partition_point(|&i| rows[i as usize].parent_frn < parent);
    let end = order.partition_point(|&i| rows[i as usize].parent_frn <= parent);
    &order[start..end]
}

#[derive(Debug, Default, Clone, Copy)]
pub struct IndexStats {
    pub records_read: u64,
    pub records_in_use: u64,
    pub names_seen: u64,
    pub files: u64,
    pub directories: u64,
    pub read_errors: u64,
    pub reparse_points: u64,
}

pub struct Indexer<'a> {
    volume: &'a Volume,
    streamed: bool,
}

impl<'a> Indexer<'a> {
    /// Create an indexer using extent streaming with record-by-record fallback.
    pub fn new(volume: &'a Volume) -> Self {
        Indexer {
            volume,
            streamed: true,
        }
    }

    /// Explicitly choose extent streaming (`true`) or `FSCTL_GET_NTFS_FILE_RECORD` (`false`).
    pub fn with_records(volume: &'a Volume, streamed: bool) -> Self {
        Indexer { volume, streamed }
    }

    pub fn volume(&self) -> &'a Volume {
        self.volume
    }

    /// Walk the MFT via extent streaming, falling back to `FSCTL_GET_NTFS_FILE_RECORD`.
    pub fn scan_rows(
        &self,
        progress: &mut dyn FnMut(u64, u64, u64),
    ) -> Result<(Vec<NameRow>, IndexStats), VolumeError> {
        let mut stats = IndexStats::default();
        let limit = self.volume.record_count.clamp(1, MAX_RECORDS);
        let mut rows = Vec::with_capacity((limit as usize).min(65_536));

        let streamed = self.streamed
            && match self.volume.read_mft_data_runs() {
                Ok(runs) => self
                    .scan_via_runs(&runs, limit, &mut stats, progress, &mut rows)
                    .is_ok(),
                Err(_) => false,
            };
        if !streamed {
            stats = IndexStats::default();
            rows.clear();
            self.scan_via_records(limit, &mut stats, progress, &mut rows)?;
        }
        Ok((rows, stats))
    }

    /// Stream `$MFT` through cluster runs. FRNs come from `stream_offset / record_size` (not physical extent order) so sparse holes and split run lists keep real
    fn scan_via_runs(
        &self,
        runs: &[ntfs::MftRun],
        limit: u64,
        stats: &mut IndexStats,
        progress: &mut dyn FnMut(u64, u64, u64),
        rows: &mut Vec<NameRow>,
    ) -> Result<(), VolumeError> {
        let rec_size = self.volume.record_size as u64;
        // Use the volume's true cluster size (512/1 KiB volumes must not be floored at 4 KiB).
        let cluster_size = self.volume.bytes_per_cluster as u64;

        // Chunk size must be a multiple of `rec_size` to avoid stride drift.
        let unit = cluster_size.max(rec_size);
        let unit = unit.div_ceil(rec_size) * rec_size;
        let mut chunk_size = unit;
        while chunk_size < (1 << 20) {
            chunk_size += unit;
        }

        let rec_len = rec_size as usize;
        let mut buf = vec![0u8; chunk_size as usize];
        // Partial record carried across a chunk/extent boundary.
        let mut carry: Vec<u8> = Vec::with_capacity(rec_len);
        let mut record_stream_start = 0u64;
        // Remaining bytes of a record torn by a gap.
        let mut skip_bytes = 0u64;

        let stream_end = limit * rec_size;
        let mut seen_file = false;

        for run in runs {
            if record_stream_start >= stream_end && carry.is_empty() && skip_bytes == 0 {
                break;
            }
            let run_bytes = run.clusters * cluster_size;
            let logical = run.start_vcn * cluster_size;

            if run.start_lcn.is_none() {
                // Sparse hole: advances stream offset without backing clusters.
                carry.clear();
                let (skip, next) = resume_after_gap(logical + run_bytes, rec_size);
                skip_bytes = skip;
                record_stream_start = next;
                continue;
            }

            // Unlisted gap: discard torn record and realign to next boundary.
            let expected = if !carry.is_empty() {
                record_stream_start + carry.len() as u64
            } else if skip_bytes > 0 {
                record_stream_start - skip_bytes
            } else {
                record_stream_start
            };
            if logical != expected {
                carry.clear();
                let (skip, next) = resume_after_gap(logical, rec_size);
                skip_bytes = skip;
                record_stream_start = next;
            } else if carry.is_empty() && skip_bytes == 0 {
                let (skip, next) = resume_after_gap(logical, rec_size);
                skip_bytes = skip;
                record_stream_start = next;
            }

            let mut offset = run.start_lcn.unwrap_or(0) as u64 * cluster_size;
            let mut remaining = run_bytes;

            while remaining > 0 {
                let to_read = chunk_size.min(remaining) as usize;
                let n = self.volume.read_at(offset, &mut buf[..to_read])?;
                if n == 0 {
                    break;
                }

                let mut off = 0usize;
                while off < n {
                    if skip_bytes > 0 {
                        let take = (skip_bytes as usize).min(n - off);
                        skip_bytes -= take as u64;
                        off += take;
                        continue;
                    }
                    if carry.is_empty() && n - off >= rec_len {
                        let frn = record_stream_start / rec_size;
                        record_stream_start += rec_size;
                        if frn >= limit {
                            return Ok(());
                        }
                        if frn.is_multiple_of(10_000) {
                            progress(frn, rows.len() as u64, limit);
                        }
                        stats.records_read += 1;
                        let rec = &mut buf[off..off + rec_len];
                        off += rec_len;
                        if rec.len() >= 4 && &rec[0..4] == b"FILE" {
                            seen_file = true;
                            if ntfs::apply_fixups(rec) {
                                self.ingest_record(rec, frn, stats, rows);
                            }
                        }
                        continue;
                    }
                    let need = rec_len - carry.len();
                    let take = need.min(n - off);
                    carry.extend_from_slice(&buf[off..off + take]);
                    off += take;

                    if carry.len() < rec_len {
                        break;
                    }

                    let frn = record_stream_start / rec_size;
                    record_stream_start += rec_size;
                    if frn >= limit {
                        carry.clear();
                        return Ok(());
                    }
                    if frn.is_multiple_of(10_000) {
                        progress(frn, rows.len() as u64, limit);
                    }
                    stats.records_read += 1;

                    if carry.len() >= 4 && &carry[0..4] == b"FILE" {
                        seen_file = true;
                        // MFT fixups always use 512-byte stride; skip on USN mismatch (FUN_1400d0820).
                        if ntfs::apply_fixups(&mut carry) {
                            self.ingest_record(&carry, frn, stats, rows);
                        }
                    }
                    carry.clear();
                }

                offset += n as u64;
                remaining -= n as u64;
            }
        }

        // Trigger record-by-record fallback if streaming saw no FILE records.
        if !seen_file {
            return Err(VolumeError::IoControl {
                op: "scan_via_runs",
                code: 0,
            });
        }

        Ok(())
    }

    /// Fallback path: walk records one by one via FSCTL_GET_NTFS_FILE_RECORD.
    fn scan_via_records(
        &self,
        limit: u64,
        stats: &mut IndexStats,
        progress: &mut dyn FnMut(u64, u64, u64),
        rows: &mut Vec<NameRow>,
    ) -> Result<(), VolumeError> {
        let mut frn: u64 = 0;

        // Scan to `limit`: free slots return `Ok(None)`, and stopping on hole runs previously truncated E:\ at 101,947 of 1,008,640 (3,582 orphan edges).
        while frn < limit {
            if frn.is_multiple_of(10_000) {
                progress(frn, rows.len() as u64, limit);
            }
            stats.records_read += 1;

            // Count unreadable live records instead of aborting the scan.
            match self.volume.read_file_record(frn) {
                Ok(Some(record)) => self.ingest_record(&record, frn, stats, rows),
                Ok(None) => {}
                Err(_) => stats.read_errors += 1,
            }
            frn += 1;
        }

        Ok(())
    }

    /// Ingest an MFT record and its `$ATTRIBUTE_LIST` sibling names (keeps aliases/hard links).
    fn ingest_record(
        &self,
        record: &[u8],
        frn: u64,
        stats: &mut IndexStats,
        rows: &mut Vec<NameRow>,
    ) {
        let Some(hdr) = ntfs::parse_file_record(record) else {
            return;
        };
        if hdr.flags & ntfs::MFT_RECORD_IN_USE == 0 {
            return;
        }
        // Skip internal NTFS metadata records (0..15, including ROOT_FRN 5 `.`).
        let frn_num = ntfs::frn_number(frn);
        if frn_num < 0x10 {
            return;
        }
        stats.records_in_use += 1;
        let scanned = ntfs::scan_record(record, &hdr, true);
        let mtime = scanned.mtime.unwrap_or(0);
        let is_dir = hdr.flags & ntfs::MFT_RECORD_IS_DIRECTORY != 0;

        // Extension record: attach its names to `base_frn` (offset 0x20).
        let base_raw = ntfs::frn_number(hdr.base_frn);
        if base_raw != 0 && base_raw != ntfs::frn_number(frn) {
            for n in scanned.names {
                if !name_is_indexable(&n) {
                    continue;
                }
                stats.names_seen += 1;
                let link = n.is_link_reparse_point();
                let cloud = n.is_cloud_placeholder();
                rows.push(NameRow {
                    frn: base_raw,
                    parent_frn: ntfs::frn_number(n.parent_frn),
                    name: n.name.into_bytes(),
                    is_dir,
                    link,
                    cloud,
                    size: n.file_size,
                    mtime,
                });
            }
            return;
        }

        let mut names = scanned.names;
        let mut names_seen = scanned.total_names;
        if hdr.bytes_allocated as usize > record.len() || scanned.attr_list.is_some() {
            let overflow = self.overflow_names(scanned.attr_list, frn, stats);
            names_seen += overflow.len() as u64;
            names.extend(overflow);
        }
        stats.names_seen += names_seen;

        // Drop DOS-only/internal names after counting `names_seen` so they can't win `best_name`.
        names.retain(name_is_indexable);
        if names.is_empty() {
            return;
        }

        if is_dir {
            stats.directories += 1;
        } else {
            stats.files += 1;
        }

        let Some(best) = ntfs::best_name(&names) else {
            return;
        };
        if best.is_link_reparse_point() {
            stats.reparse_points += 1;
        }

        rows.push(NameRow {
            frn,
            parent_frn: ntfs::frn_number(best.parent_frn),
            name: best.name.clone().into_bytes(),
            is_dir,
            link: best.is_link_reparse_point(),
            cloud: best.is_cloud_placeholder(),
            size: best.file_size,
            mtime,
        });

        for n in &names {
            if n.name == best.name && n.parent_frn == best.parent_frn {
                continue;
            }
            rows.push(NameRow {
                frn,
                parent_frn: ntfs::frn_number(n.parent_frn),
                name: n.name.clone().into_bytes(),
                is_dir,
                link: n.is_link_reparse_point(),
                cloud: n.is_cloud_placeholder(),
                size: n.file_size,
                mtime,
            });
        }
    }

    /// Read `$FILE_NAME` entries from sibling records listed in `$ATTRIBUTE_LIST`.
    fn overflow_names(
        &self,
        attr_list: Option<&[u8]>,
        frn: u64,
        stats: &mut IndexStats,
    ) -> Vec<ntfs::FileNameEntry> {
        let Some(list) = attr_list else {
            return Vec::new();
        };

        let mut out = Vec::new();
        let mut seen_targets: Vec<u64> = Vec::new();
        for entry in ntfs::parse_attr_list(list) {
            // Nonzero VCN marks a data run, not a name.
            if entry.attr_type != ntfs::ATTR_FILE_NAME || entry.start_vcn != 0 {
                continue;
            }
            let target = ntfs::frn_number(entry.mft_reference);
            if target == frn || seen_targets.contains(&target) {
                continue;
            }
            seen_targets.push(target);

            let sibling = match self.volume.read_file_record(target) {
                Ok(Some(s)) => s,
                Ok(None) => {
                    stats.read_errors += 1;
                    continue;
                }
                Err(_) => {
                    stats.read_errors += 1;
                    continue;
                }
            };
            out.extend(ntfs::parse_file_names(&sibling, target));
        }
        out
    }

    /// Read pending USN records without applying them (`UsnWatch` feed).
    pub fn read_usn_batch(
        &self,
        start_usn: &mut i64,
        known_journal_id: &mut u64,
        max_records: usize,
    ) -> Result<(Vec<ntfs::UsnRecord>, bool), VolumeError> {
        let journal = self.volume.query_usn_journal()?;
        let mut journal_id_changed = false;
        let mut wrapped = false;

        if *known_journal_id != 0 && *known_journal_id != journal.usn_journal_id {
            journal_id_changed = true;
            *start_usn = journal.first_usn;
        }
        *known_journal_id = journal.usn_journal_id;
        if !journal.covers(*start_usn) {
            if *start_usn < journal.lowest_valid_usn && *start_usn != ntfs::FIRST_AVAILABLE_USN {
                // History recycled before resume point -> rescan.
                wrapped = true;
            }
            *start_usn = journal.lowest_valid_usn;
        }
        if journal_id_changed {
            wrapped = true;
        }

        let request = ntfs::ReadUsnJournalData {
            start_usn: *start_usn,
            reason_mask: u32::MAX,
            return_only_on_close: 0,
            timeout: 0,
            bytes_to_wait_for: 0,
            usn_journal_id: journal.usn_journal_id,
            min_major_version: 2,
            max_major_version: 3,
        };
        let (mut records, mut next_start) = self.volume.read_usn(&request)?;
        if records.len() > max_records {
            let last_kept_usn = records[max_records - 1].usn as i64;
            next_start = last_kept_usn.saturating_add(1);
            records.truncate(max_records);
        }
        if records
            .iter()
            .any(|r| r.reason & ntfs::USN_REASON_JOURNAL_DELETE != 0)
        {
            wrapped = true;
        }
        *start_usn = next_start;
        Ok((records, wrapped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_stats_default_is_zeroed() {
        let s = IndexStats::default();
        assert_eq!(s.records_read, 0);
        assert_eq!(s.files, 0);
    }

    #[test]
    #[allow(clippy::assertions_on_constants)]
    fn max_records_bound_is_sane() {
        assert!(MAX_RECORDS > 1_000_000);
    }

    #[test]
    fn resume_after_gap_on_a_record_boundary_skips_nothing() {
        assert_eq!(resume_after_gap(2048, 1024), (0, 2048));
    }

    #[test]
    fn resume_after_gap_discards_the_torn_record_tail() {
        assert_eq!(resume_after_gap(2148, 1024), (924, 3072));
    }

    use crate::ntfs::testutil::build_record;

    fn ingest_rows(records: &[(u64, Vec<u8>)]) -> (Vec<NameRow>, IndexStats) {
        let volume = crate::volume::Volume::dummy_for_tests();
        let indexer = Indexer::new(&volume);
        let mut stats = IndexStats::default();
        let mut rows = Vec::new();
        for (frn, rec) in records {
            indexer.ingest_record(rec, *frn, &mut stats, &mut rows);
        }
        (rows, stats)
    }

    #[test]
    fn ingest_indexes_the_base_record() {
        let rec = build_record(0, ROOT_FRN, ntfs::NAMESPACE_WIN32, "hello.txt");
        let (rows, stats) = ingest_rows(&[(42, rec)]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].frn, 42);
        assert_eq!(rows[0].parent_frn, ROOT_FRN);
        assert_eq!(rows[0].name, b"hello.txt");
        assert_eq!(stats.files, 1);
        assert_eq!(stats.records_in_use, 1);
    }

    #[test]
    fn extension_record_names_attach_to_the_base_frn() {
        let base = build_record(0, ROOT_FRN, ntfs::NAMESPACE_WIN32, "long-name.dat");
        let ext = build_record(42, ROOT_FRN, ntfs::NAMESPACE_WIN32, "other-link.dat");
        let (rows, stats) = ingest_rows(&[(42, base), (77, ext)]);
        assert!(
            rows.iter().all(|r| r.frn == 42),
            "phantom extension entry: {rows:?}"
        );
        assert_eq!(
            rows.len(),
            2,
            "the extension name is a second name of the base"
        );
        let mut names: Vec<_> = rows.iter().map(|r| r.name.clone()).collect();
        names.sort();
        assert_eq!(names[0], b"long-name.dat".to_vec());
        assert_eq!(names[1], b"other-link.dat".to_vec());
        assert_eq!(stats.files, 1, "the extension is not a second file");
    }

    #[test]
    fn dos_and_internal_names_are_dropped() {
        let rec = build_record(0, ROOT_FRN, ntfs::NAMESPACE_DOS, "HELLO~1.TXT");
        let (rows, stats) = ingest_rows(&[(42, rec)]);
        assert!(rows.is_empty());
        assert_eq!(stats.files, 0);
        assert_eq!(stats.records_in_use, 1);
        assert_eq!(stats.names_seen, 1);

        // FRN 8 ($Extend) is an internal NTFS folder.
        let rec = build_record(0, 8, ntfs::NAMESPACE_WIN32, "ObjId");
        let (rows, _) = ingest_rows(&[(42, rec)]);
        assert!(rows.is_empty());
    }

    #[test]
    fn win32_and_dos_name_is_kept() {
        let rec = build_record(0, ROOT_FRN, ntfs::NAMESPACE_WIN32_AND_DOS, "readme.txt");
        let (rows, _) = ingest_rows(&[(42, rec)]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, b"readme.txt");
    }
}

#[cfg(test)]
mod listings_tests {
    use super::*;
    use rgy_discovery::walk::{KIND_DIR, KIND_FILE, NONE};

    #[test]
    fn rows_become_dfs_listings_with_child_links() {
        // root(5) has "a" (dir, frn 10) and "b.txt" (file, frn 11);
        let rows = vec![
            NameRow {
                frn: 10,
                parent_frn: 5,
                name: b"a".to_vec(),
                is_dir: true,
                link: false,
                cloud: false,
                size: 0,
                mtime: 1,
            },
            NameRow {
                frn: 11,
                parent_frn: 5,
                name: b"b.txt".to_vec(),
                is_dir: false,
                link: false,
                cloud: false,
                size: 7,
                mtime: 2,
            },
            NameRow {
                frn: 12,
                parent_frn: 10,
                name: b"c.txt".to_vec(),
                is_dir: false,
                link: false,
                cloud: false,
                size: 9,
                mtime: 3,
            },
        ];
        let ls = listings_from_rows(&rows, 5);
        assert_eq!(ls.len(), 2);
        assert_eq!(ls[0].id, 0);
        assert_eq!(ls[0].ents.len(), 2);
        let dir_ent = ls[0].ents.iter().find(|e| e.kind & 3 == KIND_DIR).unwrap();
        assert_eq!(dir_ent.child, 1);
        let file_ent = ls[0].ents.iter().find(|e| e.kind & 3 == KIND_FILE).unwrap();
        assert_eq!(file_ent.child, NONE);
        assert_eq!(file_ent.size, 7);
        assert_eq!(file_ent.mtime, 2);
        assert_eq!(ls[1].id, 1);
        assert_eq!(ls[1].ents.len(), 1);
        assert_eq!(
            &ls[1].names[ls[1].ents[0].name_off as usize..][..5],
            b"c.txt"
        );
        assert_eq!(ls[1].ents[0].child, NONE);
    }

    #[test]
    fn reparse_rows_are_link_kind_and_do_not_get_child_listings() {
        let rows = vec![
            NameRow {
                frn: 10,
                parent_frn: 5,
                name: b"j".to_vec(),
                is_dir: true,
                link: true,
                cloud: false,
                size: 0,
                mtime: 0,
            },
            NameRow {
                frn: 12,
                parent_frn: 10,
                name: b"inside".to_vec(),
                is_dir: false,
                link: false,
                cloud: false,
                size: 1,
                mtime: 0,
            },
        ];
        let ls = listings_from_rows(&rows, 5);
        assert_eq!(ls.len(), 1, "the junction gets no child listing");
        assert_eq!(ls[0].ents[0].kind, rgy_discovery::walk::KIND_LINK);
        assert_eq!(ls[0].ents[0].child, NONE);
    }

    #[test]
    fn cloud_placeholder_rows_keep_real_kind_and_descend() {
        let rows = vec![
            NameRow {
                frn: 10,
                parent_frn: 5,
                name: b"Nextcloud".to_vec(),
                is_dir: true,
                link: false,
                cloud: true,
                size: 0,
                mtime: 0,
            },
            NameRow {
                frn: 12,
                parent_frn: 10,
                name: b"doc.pdf".to_vec(),
                is_dir: false,
                link: false,
                cloud: true,
                size: 42,
                mtime: 0,
            },
        ];
        let ls = listings_from_rows(&rows, 5);
        assert_eq!(ls.len(), 2, "cloud dir descends into child listing");
        assert_eq!(
            ls[0].ents[0].kind,
            rgy_discovery::walk::KIND_DIR | rgy_discovery::walk::FLAG_CLOUD
        );
        assert_ne!(ls[0].ents[0].child, NONE);
        assert_eq!(
            ls[1].ents[0].kind,
            rgy_discovery::walk::KIND_FILE | rgy_discovery::walk::FLAG_CLOUD
        );
    }

    #[test]
    fn root_self_loop_and_duplicate_rows_do_not_loop_or_duplicate() {
        let rows = vec![
            NameRow {
                frn: 5,
                parent_frn: 5,
                name: b".".to_vec(),
                is_dir: true,
                link: false,
                cloud: false,
                size: 0,
                mtime: 0,
            },
            NameRow {
                frn: 42,
                parent_frn: 5,
                name: b"dup.txt".to_vec(),
                is_dir: false,
                link: false,
                cloud: false,
                size: 12,
                mtime: 1,
            },
            NameRow {
                frn: 42,
                parent_frn: 5,
                name: b"dup.txt".to_vec(),
                is_dir: false,
                link: false,
                cloud: false,
                size: 12,
                mtime: 1,
            },
        ];
        let ls = listings_from_rows(&rows, 5);
        assert_eq!(ls.len(), 1);
        assert_eq!(ls[0].ents.len(), 1);
    }
}
