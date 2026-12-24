// SPDX-License-Identifier: AGPL-3.0-only
//
//! Validates `.winget/danalec.rgy-search*.yaml` internal consistency and MSI filenames

use std::path::{Path, PathBuf};

/// Workspace root (one level above the `tests/` crate).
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

fn field(text: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}: ");
    text.lines().map(str::trim).find_map(|line| {
        line.strip_prefix(prefix.as_str())
            .map(|rest| rest.trim().to_string())
    })
}

/// Split installer manifest into `(arch, section_lines)` slices so lookups stay scoped.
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

    let tag = format!("rgy-v{version}");
    // MSIs omit the `v` prefix used by release archive assets.
    let msi_of = [("x64", "x86_64"), ("arm64", "aarch64")];

    let entries = installer_entries(&installer);
    assert_eq!(
        entries
            .iter()
            .map(|(arch, _)| arch.as_str())
            .collect::<Vec<_>>(),
        msi_of.iter().map(|(arch, _)| *arch).collect::<Vec<_>>(),
        "one installer entry for x86_64 and one for arm64, in that order"
    );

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

        let url = field(lines, "InstallerUrl").unwrap_or_else(|| panic!("{arch} names no URL"));
        assert!(
            url.ends_with(&format!("releases/download/{tag}/{msi}")),
            "{arch} downloads {url}, which is not the MSI {msi} of {tag}"
        );
        let sha =
            field(lines, "InstallerSha256").unwrap_or_else(|| panic!("{arch} pins no digest"));
        assert!(
            sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit()),
            "{arch}'s InstallerSha256 is not a SHA-256 in winget's shape: {sha}"
        );
        shas.push(sha);
    }
    // Distinct digests required: winget validator rejects duplicate InstallerSha256 values.
    assert_ne!(shas[0], shas[1], "the x64 and arm64 entries pin one digest");

    // Keep manifest MSI names aligned with packaging/msi/build-msi.ps1.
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
