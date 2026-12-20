// SPDX-License-Identifier: Apache-2.0
//
//! The winget manifests against the release they name.
//!
//! The three manifests are release data: the package version, the URL of
//! the installer winget downloads, the page the release notes point at
//! all name one release. The publisher rewrites the version, the URL, the
//! digest and the date with a `-replace` that matches a line beginning with
//! a key, so a field that is a list item — or a second file that no
//! replace touched — is the shape of a silent half-rewrite: the manifest
//! keeps the number of the release before and installs nothing, saying
//! nothing about why.
//!
//! What winget installs are the MSIs: the per-machine packages that carry
//! the search service, one per architecture. They are extra assets outside
//! the `rgy-v<version>-*` set — their names carry no `v` — built by
//! `packaging/msi/build-msi.ps1` from the Windows archive of their platform.
//! The zip stays in the release for the one-line installer and for Scoop,
//! and nothing in the manifest names its files any more. The installer
//! manifest has one entry per architecture, and the publisher rewrites each
//! entry from its own MSI: the same file-wide `-replace` the other manifests
//! take would write the first entry's URL and digest into the second's.
//!
//! The check is internal on purpose, the way the paired upstream's is. The
//! manifests name the release they install, and that release is the one the
//! last publish made. Comparing them with `Cargo.toml` would fail the gate
//! of the release that is about to fix them: the crates are 0.1.10 (three
//! numbers, the registry takes three) while the release and its binary
//! assets carry four. So the test holds the manifests to one another, to
//! their own tag, and to the name of the file the MSI build writes.

use std::path::{Path, PathBuf};

/// The workspace root. The e2e harness is its own crate in `tests/`, so the
/// `.winget/` directory is one level up, not beside this file's manifest.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the e2e harness sits in a workspace subdirectory")
        .to_path_buf()
}

fn text_of(relative: &str) -> String {
    let path = workspace_root().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{relative} is there: {e}"))
}

/// The value of a `key: value` line.
fn field(text: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}: ");
    text.lines().map(str::trim).find_map(|line| {
        line.strip_prefix(prefix.as_str())
            .map(|rest| rest.trim().to_string())
    })
}

/// The installer manifest's entries: the architecture each `- Architecture:`
/// line names, and that entry's own lines — from there to the next entry's
/// `Architecture:` line, so a field is looked for where it belongs. A
/// digest read from the whole file would be the first entry's, twice.
fn installer_entries(installer: &str) -> Vec<(String, String)> {
    let mut entries: Vec<(String, String)> = Vec::new();
    for line in installer.lines() {
        if let Some(arch) = line.trim().strip_prefix("- Architecture: ") {
            entries.push((arch.trim().to_string(), String::new()));
        }
        if let Some((_, lines)) = entries.last_mut() {
            lines.push_str(line);
            lines.push('\n');
        }
    }
    entries
}

#[test]
fn the_manifests_name_one_release_and_its_installer() {
    let version_manifest = text_of(".winget/danalec.rgy-search.yaml");
    let installer = text_of(".winget/danalec.rgy-search.installer.yaml");
    let locale = text_of(".winget/danalec.rgy-search.locale.en-US.yaml");

    let version = field(&version_manifest, "PackageVersion").expect("a version");
    assert_eq!(
        field(&installer, "PackageVersion").as_deref(),
        Some(version.as_str()),
        "the installer names another version than the version manifest: {version}"
    );
    assert_eq!(
        field(&locale, "PackageVersion").as_deref(),
        Some(version.as_str()),
        "the locale names another version than the version manifest: {version}"
    );

    // rgy tags its releases `rgy-v<version>`.
    let tag = format!("rgy-v{version}");
    // The MSIs are the extra assets whose names carry no `v`: they are
    // outside the archives' set, where the digest and sidecar machinery of
    // the fourteen would otherwise take them for one of them. One per
    // architecture, each built by the MSI build for its own platform.
    let msi_of = [("x64", "x86_64"), ("arm64", "aarch64")];

    // The installer manifest's entries, each the lines from its
    // `Architecture:` to the next one's.
    let entries = installer_entries(&installer);
    assert_eq!(
        entries
            .iter()
            .map(|(arch, _)| arch.as_str())
            .collect::<Vec<_>>(),
        msi_of.iter().map(|(arch, _)| *arch).collect::<Vec<_>>(),
        "one installer entry for x86_64 and one for arm64, in that order"
    );

    // What winget is told about the package is what the package is: a
    // WiX-built Windows Installer package, for the machine, asking for
    // elevation once, whose upgrade is its own (Windows Installer finds
    // the previous package by the UpgradeCode).
    for (key, want) in [
        ("InstallerType", "wix"),
        ("Scope", "machine"),
        ("ElevationRequirement", "elevationRequired"),
        ("UpgradeBehavior", "install"),
    ] {
        assert_eq!(
            field(&installer, key).as_deref(),
            Some(want),
            "{key} in the installer manifest"
        );
    }

    let mut shas = Vec::new();
    for (arch, arch_name) in msi_of {
        let msi = format!("rgy-{version}-{arch_name}.msi");
        let (_, lines) = entries
            .iter()
            .find(|(entry_arch, _)| entry_arch == arch)
            .unwrap_or_else(|| panic!("no {arch} entry"));

        // The installer the entry downloads is the MSI of the release the
        // version names, for its own platform...
        let url = field(lines, "InstallerUrl").unwrap_or_else(|| panic!("{arch} names no URL"));
        assert!(
            url.ends_with(&format!("releases/download/{tag}/{msi}")),
            "{arch} downloads {url}, which is not the MSI {msi} of {tag}"
        );
        // ...and a digest is pinned, in the shape winget reads. The
        // publisher writes the real one, from that platform's MSI, into
        // that platform's entry: the two entries' digests are two files'.
        let sha =
            field(lines, "InstallerSha256").unwrap_or_else(|| panic!("{arch} pins no digest"));
        assert!(
            sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit()),
            "{arch}'s InstallerSha256 is not a SHA-256 in winget's shape: {sha}"
        );
        shas.push(sha);
    }
    // The two never share a digest, placeholder or real. winget's validator
    // warns when two installers do, and answers a warning with a code the
    // publisher refuses (measured 2026-11-28): two equal placeholders would
    // be a publish that stops before its tag.
    assert_ne!(shas[0], shas[1], "the x64 and arm64 entries pin one digest");

    // It is the file the MSI build writes, by the same name, for each
    // platform: the build's `$Version` is what the manifest's version is,
    // and its `$archName` is what the manifest's `x86_64` and `aarch64`
    // are.
    let build = text_of("packaging/msi/build-msi.ps1");
    for literal in [
        "\".dist\\rgy-$Version-$archName.msi\"",
        "{ 'aarch64' } else { 'x86_64' }",
    ] {
        assert!(
            build.contains(literal),
            "the MSI build does not carry {literal}: the manifest would name a file nobody builds"
        );
    }

    // The zip is no longer what winget installs: the manifest names none
    // of its files.
    assert!(
        !installer.contains("NestedInstallerFiles") && !installer.contains("InstallationMetadata"),
        "the installer manifest still describes the portable zip"
    );

    let notes = field(&locale, "ReleaseNotesUrl").expect("the locale names the release notes");
    assert!(
        notes.ends_with(&format!("releases/tag/{tag}")),
        "the locale names the release notes at {notes}, which is not the release {tag}"
    );
}
