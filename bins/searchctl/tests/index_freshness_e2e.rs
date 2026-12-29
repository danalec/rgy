// SPDX-License-Identifier: AGPL-3.0-only

//! A saved index answers for the tree as it is now, without the caller managing its age.

use std::path::PathBuf;
use std::process::{Command, Output};

struct Tree(PathBuf);

impl Tree {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rgy-fresh-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tree/sub/deep")).unwrap();
        let t = Tree(dir);
        t.file("one.txt", "alpha\n");
        t.file("sub/two.txt", "alpha\n");
        t
    }

    fn at(&self, name: &str) -> PathBuf {
        self.0.join("tree").join(name)
    }

    fn file(&self, name: &str, body: &str) {
        std::fs::write(self.at(name), body).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        let root = self.0.join("tree");
        self.command()
            .arg("--root")
            .arg(root)
            .args(args)
            .output()
            .unwrap()
    }

    /// The same search from inside the tree, with the default `--root .`.
    fn run_here(&self, args: &[&str]) -> Output {
        self.command()
            .current_dir(self.0.join("tree"))
            .args(args)
            .output()
            .unwrap()
    }

    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_searchctl"));
        c.env("RGY_INDEX_DIR", self.0.join("cache"));
        c
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The listed paths, sorted, with one kind of slash.
fn paths(o: &Output) -> Vec<String> {
    let text = String::from_utf8_lossy(&o.stdout).replace('\\', "/");
    let mut v: Vec<String> = text.lines().map(str::to_string).collect();
    v.sort();
    v
}

fn names(o: &Output) -> Vec<String> {
    let mut v: Vec<String> = paths(o)
        .iter()
        .map(|p| p.rsplit('/').next().unwrap().to_string())
        .collect();
    v.sort();
    v
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn a_file_created_after_the_index_is_found() {
    let t = Tree::new("create");
    assert_eq!(names(&t.run(&["ext:txt"])), ["one.txt", "two.txt"]);
    t.file("three.txt", "beta\n");
    t.file("sub/deep/four.txt", "beta\n");
    assert_eq!(
        names(&t.run(&["ext:txt"])),
        ["four.txt", "one.txt", "three.txt", "two.txt"]
    );
    assert_eq!(paths(&t.run(&["grep:beta"])).len(), 2);
}

#[test]
fn a_deleted_or_renamed_file_is_not_listed() {
    let t = Tree::new("delete");
    t.run(&["ext:txt"]);
    std::fs::remove_file(t.at("one.txt")).unwrap();
    std::fs::rename(t.at("sub/two.txt"), t.at("sub/moved.txt")).unwrap();
    assert_eq!(names(&t.run(&["ext:txt"])), ["moved.txt"]);
}

#[test]
fn a_new_folder_is_searched_to_the_bottom() {
    let t = Tree::new("folder");
    t.run(&["ext:txt"]);
    std::fs::create_dir_all(t.at("new/a/b")).unwrap();
    t.file("new/a/b/bottom.txt", "beta\n");
    assert!(names(&t.run(&["ext:txt"])).contains(&"bottom.txt".to_string()));
    std::fs::remove_dir_all(t.at("new")).unwrap();
    assert_eq!(names(&t.run(&["ext:txt"])), ["one.txt", "two.txt"]);
}

#[test]
fn a_size_filter_sees_a_file_that_grew_in_place() {
    let t = Tree::new("grow");
    assert!(names(&t.run(&["size:+10k"])).is_empty());
    t.file("one.txt", &"x".repeat(20_000));
    assert_eq!(names(&t.run(&["size:+10k type:file"])), ["one.txt"]);
}

#[test]
fn gitignore_does_not_answer_from_an_index_built_without_it() {
    let t = Tree::new("ignore");
    std::fs::create_dir_all(t.at(".git")).unwrap();
    t.file(".gitignore", "sub/\n");
    assert_eq!(names(&t.run(&["ext:txt"])), ["one.txt", "two.txt"]);
    assert_eq!(names(&t.run(&["--gitignore", "ext:txt"])), ["one.txt"]);
    t.file("sub/late.txt", "");
    assert_eq!(names(&t.run(&["--gitignore", "ext:txt"])), ["one.txt"]);
    assert_eq!(
        names(&t.run(&["ext:txt"])),
        ["late.txt", "one.txt", "two.txt"]
    );
}

#[test]
fn a_refreshed_index_prints_the_paths_a_rebuilt_one_prints() {
    let t = Tree::new("same");
    t.run(&["ext:txt"]);
    t.run_here(&["ext:txt"]);
    t.file("three.txt", "beta\n");
    std::fs::create_dir_all(t.at("new/a")).unwrap();
    t.file("new/a/four.txt", "beta\n");
    std::fs::remove_file(t.at("one.txt")).unwrap();
    for query in ["ext:txt", "grep:beta", "type:dir", "a"] {
        let (far, here) = (t.run(&[query]), t.run_here(&[query]));
        assert_eq!(paths(&far), paths(&t.run(&["--reindex", query])), "{query}");
        assert_eq!(
            paths(&here),
            paths(&t.run_here(&["--reindex", query])),
            "{query}"
        );
        // The rebuild above leaves nothing to refresh, so age the index again.
        t.file(&format!("again-{}.txt", query.len()), "beta\n");
    }
}

#[test]
fn a_small_change_does_not_rebuild_the_index() {
    let t = Tree::new("reuse");
    t.run(&["ext:txt"]);
    t.file("three.txt", "");
    let o = t.run(&["--explain", "ext:txt"]);
    assert!(err(&o).contains("reusing index"), "{}", err(&o));
    assert!(err(&o).contains("plan: refreshed"), "{}", err(&o));
    assert!(!err(&o).contains("rebuilding"), "{}", err(&o));
    assert!(!err(&o).contains("could not save"), "{}", err(&o));
    assert_eq!(names(&o).len(), 3);
}

#[test]
fn a_refresh_does_not_make_old_file_sizes_look_new() {
    let t = Tree::new("age");
    t.run(&["ext:txt"]);
    t.file("sub/two.txt", &"x".repeat(20_000));
    std::thread::sleep(std::time::Duration::from_millis(3200));
    t.file("three.txt", "");
    assert_eq!(names(&t.run(&["ext:txt"])).len(), 3);
    let big = t.run(&["--max-age", "2s", "size:+10k type:file"]);
    assert_eq!(names(&big), ["two.txt"]);
}

#[test]
fn an_edited_ignore_file_that_hides_itself_is_noticed() {
    let t = Tree::new("hidden-rules");
    t.file("sub/.rgyignore", ".rgyignore\ntwo.txt\n");
    settle();
    assert_eq!(names(&t.run(&["--rgyignore", "ext:txt"])), ["one.txt"]);
    settle();
    t.file("sub/.rgyignore", ".rgyignore\n");
    assert_eq!(
        names(&t.run(&["--rgyignore", "ext:txt"])),
        ["one.txt", "two.txt"]
    );
}

#[test]
fn an_ignored_entry_in_the_root_does_not_stop_reuse() {
    let t = Tree::new("ignored-root");
    std::fs::create_dir_all(t.at("target")).unwrap();
    t.file("target/out.txt", "");
    t.file(".gitignore", "target/\n");
    settle();
    t.run(&["--gitignore", "ext:txt"]);
    let o = t.run(&["--gitignore", "ext:txt"]);
    assert!(err(&o).contains("reusing index"), "{}", err(&o));
    t.file("late.txt", "");
    assert_eq!(
        names(&t.run(&["--gitignore", "ext:txt"])),
        ["late.txt", "one.txt", "two.txt"]
    );
}

#[test]
fn only_an_order_by_time_needs_new_file_times() {
    let t = Tree::new("sort");
    t.run(&["ext:txt"]);
    for (order, reused) in [
        ("name", true),
        ("index", true),
        ("none", true),
        ("mtime", false),
    ] {
        let o = t.run(&[&format!("ext:txt sort:{order}")]);
        assert_eq!(
            err(&o).contains("reusing index"),
            reused,
            "{order}: {}",
            err(&o)
        );
    }
}

#[test]
fn a_root_behind_a_link_is_followed() {
    let t = Tree::new("link");
    let link = t.0.join("link");
    link_dir(&t.0.join("tree"), &link);
    let run = || {
        let mut c = t.command();
        c.arg("--root").arg(&link).args(["--gitignore", "ext:txt"]);
        c.output().unwrap()
    };
    settle();
    assert_eq!(names(&run()), ["one.txt", "two.txt"]);
    settle();
    t.file("three.txt", "");
    assert_eq!(names(&run()), ["one.txt", "three.txt", "two.txt"]);
    remove_link(&link);
}

#[test]
fn exclude_flag_order_reuses_the_same_canonical_index() {
    let t = Tree::new("exclude-order");
    t.file("skip.log", "x");
    settle();
    t.run(&["--exclude", "*.log", "--exclude", "sub/", "ext:txt"]);
    let o = t.run(&["--exclude", "sub/", "--exclude", "*.log", "ext:txt"]);
    assert!(
        err(&o).contains("reusing index"),
        "reordered --exclude must reuse same index; stderr={}",
        err(&o)
    );
    assert_eq!(names(&o), ["one.txt"]);
}

#[cfg(unix)]
fn link_dir(to: &std::path::Path, link: &std::path::Path) {
    std::os::unix::fs::symlink(to, link).unwrap();
}

#[cfg(unix)]
fn remove_link(link: &std::path::Path) {
    std::fs::remove_file(link).unwrap();
}

/// A junction, which unlike a symbolic link needs no privilege.
#[cfg(windows)]
fn link_dir(to: &std::path::Path, link: &std::path::Path) {
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(to)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

#[cfg(windows)]
fn remove_link(link: &std::path::Path) {
    std::fs::remove_dir(link).unwrap();
}

/// Past the second in which a change cannot be told from the walk.
fn settle() {
    std::thread::sleep(std::time::Duration::from_millis(1100));
}
