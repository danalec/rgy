// SPDX-License-Identifier: AGPL-3.0-only

//! Windows `rgy_discovery::Source`/`Watch` backends (`MftSource` and `UsnWatch`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use rgy_discovery::walk::Listing;
use rgy_discovery::{ChangeBatch, Source, Watch};

use crate::indexer::{Indexer, listings_from_rows};
use crate::paths::Paths;

/// `Source`: the NTFS MFT walk as DFS [`Listing`]s for `rgy_name_core::name_index::Index::build`.
pub struct MftSource<'a> {
    pub indexer: Indexer<'a>,
    pub root_frn: u64,
}

impl MftSource<'_> {
    pub fn new<'a>(indexer: Indexer<'a>) -> MftSource<'a> {
        MftSource {
            indexer,
            root_frn: crate::ntfs::ROOT_FRN,
        }
    }
}

impl Source for MftSource<'_> {
    fn enumerate(&self) -> Result<Vec<Listing>, String> {
        let mut progress = |_a: u64, _b: u64, _c: u64| {};
        let (rows, _stats) = self
            .indexer
            .scan_rows(&mut progress)
            .map_err(|e| format!("MFT scan failed: {e:?}"))?;
        Ok(listings_from_rows(&rows, self.root_frn))
    }
}

/// `Watch` backed by the USN journal tail; reports [`ChangeBatch::Rescan`] on wrap/recreate.
pub struct UsnWatch<'a> {
    pub indexer: Indexer<'a>,
    pub start_usn: i64,
    pub journal_id: u64,
    pub max_records: usize,
    paths: Paths<'a>,
    rescan_reason: Option<String>,
}

impl<'a> UsnWatch<'a> {
    pub fn new(indexer: Indexer<'a>) -> UsnWatch<'a> {
        let paths = Paths::new(indexer.volume());
        UsnWatch {
            indexer,
            start_usn: crate::ntfs::FIRST_AVAILABLE_USN,
            journal_id: 0,
            max_records: 4096,
            paths,
            rescan_reason: None,
        }
    }
}

impl Watch for UsnWatch<'_> {
    fn next_batch(&mut self) -> Result<ChangeBatch, String> {
        let (records, wrapped) = self
            .indexer
            .read_usn_batch(&mut self.start_usn, &mut self.journal_id, self.max_records)
            .map_err(|e| format!("USN read failed: {e:?}"))?;
        if wrapped {
            self.paths.clear_cache();
            self.rescan_reason = Some(String::from("USN journal wrapped or recreated"));
            return Ok(ChangeBatch::Rescan);
        }
        // Invalidate cached directory paths whenever a folder is renamed or deleted so child events under the renamed folder resolve to its new path.
        let dir_moved = records.iter().any(|r| {
            (r.file_attributes & rgy_discovery::FILE_ATTRIBUTE_DIRECTORY) != 0
                && (r.reason
                    & (rgy_discovery::USN_REASON_RENAME_NEW_NAME
                        | rgy_discovery::USN_REASON_RENAME_OLD_NAME
                        | rgy_discovery::USN_REASON_FILE_DELETE))
                    != 0
        });
        if dir_moved {
            self.paths.clear_cache();
        }
        // Unresolvable paths keep their bare name so the change is ignored rather than misapplied.
        let records = records
            .into_iter()
            .map(|mut r| {
                if let Some(path) = self.paths.of_record(&r) {
                    r.name = path;
                }
                r.file_attributes &= !rgy_discovery::FILE_ATTRIBUTE_DIRECTORY;
                r
            })
            .collect();
        Ok(ChangeBatch::Events(records))
    }

    /// USN watermark read so far for resuming the journal.
    fn position(&self) -> Option<u64> {
        Some(self.start_usn.max(0) as u64)
    }

    fn take_rescan_reason(&mut self) -> Option<String> {
        self.rescan_reason.take()
    }
}
