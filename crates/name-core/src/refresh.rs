// SPDX-License-Identifier: AGPL-3.0-only

//! Bring a saved index in line with the disk by listing only the folders that changed.
//!
//! Creating, removing or renaming an entry moves its folder's modification time, and the
//! index holds the time each folder had. Editing a file in place moves only the file's own
//! time, so the sizes and times of files are as old as their folder's last listing.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::HashMap as Map;

use rgy_discovery::walk::{self, Cancel, Cancelled, FLAG_MOUNT, KIND_DIR, Listing, NONE, RawEnt};

use crate::live::lstat;
use crate::name_index::Index;
use crate::rules::Rules;

/// The folders of `idx` to list again, each with the time it has on disk.
pub fn stale_folders(idx: &Index, root: &[u8]) -> Vec<(u32, u32)> {
    stale_folders_cancellable(idx, root, &Cancel::new()).unwrap_or_default()
}

/// Like [`stale_folders`], aborting promptly when `cancel` is tripped.
pub fn stale_folders_cancellable(idx: &Index, root: &[u8], cancel: &Cancel) -> Result<Vec<(u32, u32)>, Cancelled> {
    if cancel.is_cancelled() {
        return Err(Cancelled);
    }
    let mut out = moved_folders(idx, root, cancel)?;
    if cancel.is_cancelled() {
        return Err(Cancelled);
    }
    if root_changed(idx, root) {
        out.push((0, 0));
    }
    if cancel.is_cancelled() {
        return Err(Cancelled);
    }
    Ok(out)
}

/// Whether a tree that was walked with options has changed since. `rules` names the ignore files
/// those options read.
///
/// The index lacks what the options left out, so the root and the ignore files are held against
/// the time of the walk and not against the index. Uses a single parallel pass with atomic
/// early-exit and respects `cancel` so dirty trees and Ctrl-C stop immediately.
pub fn filtered_tree_changed(idx: &Index, root: &[u8], rules: &[&[u8]], cancel: &Cancel) -> Result<bool, Cancelled> {
    if cancel.is_cancelled() {
        return Err(Cancelled);
    }
    let synced = u64::from(idx.synced_at);
    let since = |path: &[u8]| followed_mtime(path).is_some_and(|t| t >= synced);
    if since(root) || (!walk::blocked(root) && rules.iter().any(|name| since(&join(root, name)))) {
        return Ok(true);
    }
    let subdirs = idx.d.saturating_sub(1);
    if subdirs == 0 {
        return Ok(false);
    }
    let found = AtomicBool::new(false);
    let check_rules = !rules.is_empty();
    let _ = rgy_par::map_collect_with(subdirs, 256, |i| {
        if found.load(Ordering::Relaxed) || cancel.is_cancelled() {
            return;
        }
        let dir = i as u32 + 1;
        let entry = idx.dir_entry()[dir as usize] as usize;
        let path = folder_path(idx, root, dir);
        if walk::blocked(&path) {
            return;
        }
        let moved = lstat(&path).filter(|a| a.kind & 3 == KIND_DIR).is_some_and(|a| a.mtime != idx.mtime()[entry]);
        if moved || (check_rules && rules.iter().any(|name| since(&join(&path, name)))) {
            found.store(true, Ordering::Relaxed);
        }
    });
    if cancel.is_cancelled() {
        return Err(Cancelled);
    }
    Ok(found.load(Ordering::Relaxed))
}

/// The time of what `path` leads to: the walk goes through a link in the root or an ignore file.
fn followed_mtime(path: &[u8]) -> Option<u64> {
    let at = std::fs::metadata(crate::content::path_of(path)?).ok()?.modified().ok()?;
    Some(at.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs())
}

/// The folders below the root whose time on disk is not the one in the index.
fn moved_folders(idx: &Index, root: &[u8], cancel: &Cancel) -> Result<Vec<(u32, u32)>, Cancelled> {
    let out: Vec<(u32, u32)> = rgy_par::map_collect_with(idx.d.saturating_sub(1), 256, |i| {
        if cancel.is_cancelled() {
            return None;
        }
        let dir = i as u32 + 1;
        let entry = idx.dir_entry()[dir as usize] as usize;
        let path = folder_path(idx, root, dir);
        if walk::blocked(&path) {
            return None;
        }
        // A folder that is gone moved its parent's time, so the parent is in the list.
        let now = lstat(&path).filter(|a| a.kind & 3 == KIND_DIR)?.mtime;
        (now != idx.mtime()[entry]).then_some((dir, now))
    })
    .into_iter()
    .flatten()
    .collect();
    if cancel.is_cancelled() { Err(Cancelled) } else { Ok(out) }
}

/// `idx` with the `stale` folders listed again, `began` being when the check started.
///
/// It keeps the age of the last full walk, because the sizes and times of most files do.
pub fn relist(idx: &Index, root: &[u8], stale: &[(u32, u32)], began: u32, rules: &Rules, cancel: &Cancel) -> Result<Index, Cancelled> {
    relist_with_threads(idx, root, stale, began, rules, 4, cancel)
}

/// Like [`relist`], using `threads` workers when scanning newly created subtrees.
pub fn relist_with_threads(
    idx: &Index,
    root: &[u8],
    stale: &[(u32, u32)],
    began: u32,
    rules: &Rules,
    threads: usize,
    cancel: &Cancel,
) -> Result<Index, Cancelled> {
    if cancel.is_cancelled() {
        return Err(Cancelled);
    }
    let fresh: Map<u32, Listing> = rgy_par::map_collect_with(stale.len(), 1, |i| {
        if cancel.is_cancelled() {
            return None;
        }
        let dir = stale[i].0;
        walk::list_one(&folder_path(idx, root, dir)).map(|l| (dir, l))
    })
    .into_iter()
    .flatten()
    .collect();
    if cancel.is_cancelled() {
        return Err(Cancelled);
    }

    let times: Map<u32, u32> = stale.iter().copied().filter(|(dir, _)| fresh.contains_key(dir)).collect();
    let mut out = Vec::with_capacity(idx.d);
    let mut next_id = idx.d as u32;
    let scan_threads = threads.max(1);
    for dir in 0..idx.d as u32 {
        if cancel.is_cancelled() {
            return Err(Cancelled);
        }
        let Some(new) = fresh.get(&dir) else {
            out.push(as_listing(idx, dir, &times));
            continue;
        };
        let known: Map<&[u8], u32> = idx.children(dir).filter_map(|e| Some((idx.name(e), idx.dir_of(e as u32)?))).collect();
        let mut ents = new.ents.clone();
        for ent in &mut ents {
            if ent.kind & 3 != KIND_DIR || ent.kind & FLAG_MOUNT != 0 {
                continue;
            }
            let name = &new.names[ent.name_off as usize..][..ent.name_len as usize];
            if let Some(&child) = known.get(name) {
                ent.child = child;
                ent.mtime = folder_time(idx, child, &times);
                continue;
            }
            let path = join(&folder_path(idx, root, dir), name);
            if walk::blocked(&path) {
                continue;
            }
            let sub = walk::scan_with(&path, scan_threads, cancel, &|_| {})?;
            if sub.is_empty() {
                ent.child = NONE;
                continue;
            }
            ent.child = next_id;
            let mut last = 0;
            for mut l in sub {
                last = last.max(l.id);
                l.id += next_id;
                for e in l.ents.iter_mut().filter(|e| e.child != NONE) {
                    e.child += next_id;
                }
                out.push(l);
            }
            next_id += last + 1;
        }
        out.push(Listing { id: dir, names: new.names.clone(), ents });
    }
    mark_unsettled(&mut out, began);
    // Folders nothing points at any more are left out by the build.
    let idx = Index::build_with_rules(out, idx.event_id, idx.synced_at, root, rules);
    if cancel.is_cancelled() { Err(Cancelled) } else { Ok(idx) }
}

/// Set back the time of each folder that changed at `began` or later. Another change in the same
/// second would leave its time as it is, so the next check has to list the folder again.
pub fn mark_unsettled(ls: &mut [Listing], began: u32) {
    for e in ls.iter_mut().flat_map(|l| l.ents.iter_mut()) {
        if e.kind & 3 == KIND_DIR && e.mtime >= began {
            e.mtime = e.mtime.saturating_sub(1);
        }
    }
}

/// The index holds no time for its root, so the root's names are compared instead.
fn root_changed(idx: &Index, root: &[u8]) -> bool {
    let Some(now) = walk::list_one(root) else {
        return false;
    };
    let mut names: Vec<(&[u8], u8)> = now.ents.iter().map(|e| (&now.names[e.name_off as usize..][..e.name_len as usize], e.kind & 3)).collect();
    names.sort_unstable();
    let mut held: Vec<(&[u8], u8)> = idx.children(0).map(|e| (idx.name(e), idx.kind()[e] & 3)).collect();
    held.sort_unstable();
    names != held
}

fn folder_time(idx: &Index, dir: u32, times: &Map<u32, u32>) -> u32 {
    times.get(&dir).copied().unwrap_or_else(|| idx.mtime()[idx.dir_entry()[dir as usize] as usize])
}

fn as_listing(idx: &Index, dir: u32, times: &Map<u32, u32>) -> Listing {
    let mut names = Vec::new();
    let ents = idx
        .children(dir)
        .map(|e| {
            let name = idx.name(e);
            let child = idx.dir_of(e as u32);
            let ent = RawEnt {
                name_off: names.len() as u32,
                name_len: name.len() as u16,
                kind: idx.kind()[e],
                size: idx.size_of(e),
                mtime: child.map_or(idx.mtime()[e], |c| folder_time(idx, c, times)),
                child: child.unwrap_or(NONE),
            };
            names.extend_from_slice(name);
            ent
        })
        .collect();
    Listing { id: dir, names, ents }
}

fn folder_path(idx: &Index, root: &[u8], dir: u32) -> Vec<u8> {
    let mut rel = Vec::new();
    idx.path(idx.dir_entry()[dir as usize] as usize, &mut rel);
    join(root, &rel)
}

/// `root` and a path below it, with one `/` between them.
fn join(root: &[u8], rel: &[u8]) -> Vec<u8> {
    let mut full: Vec<u8> = root.iter().map(|&b| if cfg!(windows) && b == b'\\' { b'/' } else { b }).collect();
    let rel = rel.strip_prefix(b"/").unwrap_or(rel);
    if !rel.is_empty() && !full.ends_with(b"/") {
        full.push(b'/');
    }
    full.extend_from_slice(rel);
    full
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::string::String;
    use std::path::{Path, PathBuf};

    fn now() -> u32 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as u32
    }

    fn built(root: &[u8]) -> Index {
        let at = now();
        let mut ls = walk::scan(root, 2);
        mark_unsettled(&mut ls, at);
        Index::build(ls, 0, at, root)
    }

    /// Every path with its kind. Sizes and times of files are not followed, by design.
    fn held(idx: &Index) -> Vec<(Vec<u8>, u8)> {
        let mut buf = Vec::new();
        let mut v: Vec<_> = (0..idx.n)
            .map(|i| {
                idx.path(i, &mut buf);
                (buf.clone(), idx.kind()[i])
            })
            .collect();
        v.sort();
        v
    }

    fn folders(root: &Path) -> Vec<PathBuf> {
        let mut all = alloc::vec![root.to_path_buf()];
        let mut at = 0;
        while at < all.len() {
            let here = std::fs::read_dir(&all[at]).unwrap();
            all.extend(here.map(|e| e.unwrap().path()).filter(|p| p.is_dir()));
            at += 1;
        }
        all
    }

    #[test]
    fn a_relisted_index_holds_what_a_new_walk_holds() {
        let dir = std::env::temp_dir().join(format!("rgy-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/b/c")).unwrap();
        let root = String::from(dir.to_str().unwrap()).replace('\\', "/").into_bytes();
        let mut seed = 7u64;
        let mut roll = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let mut idx = built(&root);
        for round in 0..60 {
            for step in 0..1 + roll(6) {
                let all = folders(&dir);
                let here = all[roll(all.len())].clone();
                let name = format!("n{round}-{step}");
                match roll(5) {
                    0 | 1 => std::fs::write(here.join(name), "x").unwrap(),
                    2 => {
                        std::fs::create_dir_all(here.join(&name).join("in/ner")).unwrap();
                        std::fs::write(here.join(name).join("in/ner/leaf"), "x").unwrap();
                    }
                    3 if here != dir => std::fs::remove_dir_all(here).unwrap(),
                    4 if here != dir => std::fs::rename(&here, dir.join(name)).unwrap(),
                    _ => {}
                }
            }
            let at = now();
            let stale = stale_folders(&idx, &root);
            idx = relist(&idx, &root, &stale, at, &Rules::defaults(), &Cancel::new()).unwrap();
            assert_eq!(held(&idx), held(&built(&root)), "round {round}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_settled_tree_has_nothing_to_list_again() {
        let dir = std::env::temp_dir().join(format!("rgy-settled-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/f"), "x").unwrap();
        let root = String::from(dir.to_str().unwrap()).replace('\\', "/").into_bytes();
        // The second the tree was made in is the one a change could hide in.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let first = built(&root);
        let settled = relist(&first, &root, &stale_folders(&first, &root), now(), &Rules::defaults(), &Cancel::new()).unwrap();
        assert!(stale_folders(&settled, &root).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_tripped_token_stops_the_refresh_and_staleness_checks() {
        let dir = std::env::temp_dir().join(format!("rgy-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let root = String::from(dir.to_str().unwrap()).replace('\\', "/").into_bytes();
        let idx = built(&root);
        std::fs::create_dir_all(dir.join("new/in")).unwrap();
        let stale = stale_folders(&idx, &root);
        let cancel = Cancel::new();
        cancel.trip();
        assert!(stale_folders_cancellable(&idx, &root, &cancel).is_err());
        assert!(filtered_tree_changed(&idx, &root, &[b".gitignore"], &cancel).is_err());
        assert!(relist(&idx, &root, &stale, now(), &Rules::defaults(), &cancel).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mark_unsettled_handles_zero_epoch_without_underflow() {
        let mut ls = alloc::vec![Listing {
            id: 0,
            names: b"sub".to_vec(),
            ents: alloc::vec![RawEnt { name_off: 0, name_len: 3, kind: KIND_DIR, size: 0, mtime: 0, child: NONE }],
        }];
        mark_unsettled(&mut ls, 0);
        assert_eq!(ls[0].ents[0].mtime, 0);
    }
}
