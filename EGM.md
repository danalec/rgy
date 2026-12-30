# rgy Blueprint

## System Overview

`rgy` is a virtual Rust workspace (`[Cargo.toml:workspace]`, `resolver = "3"`)
that answers "which file?" over a whole filesystem and "what is inside it?" in
the same query. `[Cargo.toml:workspace.members]` lists 42 members: 36 library
crates under `crates/`, five shipped binaries under `bins/` and the `tests`
e2e harness crate. The root manifest's own comment states the architecture as
"One workspace, thin bins, one protocol", adds that `crates/rgx-*` are
"transported verbatim from ../rgx" and that `name-core` and
`discovery-windows` hold the zen-rs code with the RE-audit fixes.

The root manifest is virtual and declares no package of its own: the edition
and the licence are each crate's, in its own manifest.
`[Cargo.toml:profile.release]` sets `opt-level = 3`, `lto = "fat"`,
`codegen-units = 1`, `strip = true`.

This bootstrap writes `EGM.md` contracts, not `README.md`: the repository's
human-maintained `README.md` (the map), `MANUAL.md` and `FORMATS.md` are left
untouched. The contracts in trees this repository owns are tracked (86 of
them, as the checker counts on 2026-12-26), so a
fresh CI checkout holds the same inputs as a working tree; `.gitignore`
ignores only the out-of-scope copies inside the vendored upstream trees
(`crates/rgx-*/**/EGM.md` and `crates/rar-codec/**/EGM.md`). The
`benchmark/`, `docs/` and `tests/` trees were pruned from the bootstrap
because they hold no source files by the skill's extension list or are
test-only; `bins/` and `crates/` are the two blueprint subtrees.

## Local Interface & Invariants

The root holds two in-scope source files by the skill's extension list:
`install.sh`, the unix installer, and `install.ps1`, its PowerShell twin
(`pgo.sh` / `pgo.ps1` are gitignored scratch). Verified symbols and flags:

- `[install.sh:version]` = `rgy-v0.9.3`, the release tag the installer fetches by default (the twin's `$Version` is the same); `[install.sh:install_dir]` = `${XDG_BIN_HOME:-$HOME/.local/bin}`; `[install.sh:base_url]` = the GitHub releases download URL.
- `[install.sh:expected_linux_x86_64]`, `[install.sh:expected_linux_x86_64_musl]`, `[install.sh:expected_linux_aarch64]`, `[install.sh:expected_macos_x86_64]`, `[install.sh:expected_macos_aarch64]`, `[install.sh:expected_freebsd_x86_64]` — one pinned uppercase-hex SHA256 digest per archive the unix installer can fetch; the Windows twin pins its two archives in a table of its own. The pin carries the digest of the archive this release ships, of the archive built and smoked on the runner that has that platform, and the publishers rewrite them all from the combined SHA256SUMS of the CI release run; before the release is cut the pin holds the all-zero placeholder, and the installer refuses that one by name, before anything is downloaded.
- `[install.sh:placeholder]` — the all-zero digest standing for "an archive nobody has published yet".
- `[install.sh:rgy_read_options]` — the fallback option parser used when the installer is piped into a shell with no tree to read `scripts/lib/options.sh` from; it refuses an unknown option with `unknown option:` and exit 2.
- `[install.sh:profile_path_entries]`, `[install.sh:already_on_path]` — PATH helpers.
- `[install.sh:skip_checksum]`, `[install.sh:no_autostart]`, `[install.sh:no_launcher]`, `[install.sh:no_shortcut]`, `[install.sh:no_path]`, `[install.sh:activate]`, `[install.sh:uninstall]` — option flags; `activate` is the post-install switch that registers and arms the daemon on an install that is already in place (no download), `uninstall` is the switch that reverses the install, and `no_path` leaves the PATH alone on both and says so.
- `[install.sh:build]` = `auto` — `--build` (`-Build` in the twin): `auto`, `portable`, `avx2` or `znver4`, folded to lower case; another name is refused with `unknown build:` and exit 2 before anything is downloaded. `[install.sh:tier]` is the build that is put in place and `[install.sh:bins]` the folder it is copied from: the archive's root for `portable`, `avx2/` or `znver4/` under it otherwise.
- `[install.sh:rgy_register_daemon]` — the one function both `--activate` and the end of a normal install call: it resolves `rgy-autostart` next to the install dir first and on the PATH second (a package manager put the binaries on the PATH, not in `install_dir`), runs `rgy-autostart install` with `--launcher` when `rgxy` is present, and prints the same result for both callers. A normal install ignores its exit code; `--activate` propagates it.
- `[install.sh:doc_record]`, `[install.sh:doc_installation]` — the document rule's state: the install's record (`.rgy-installed-docs`, one path per line relative to the install dir — the root documents and the `docs/` tree) and whether the folder already held rgy's programs.
- `[install.sh:rgy_doc_is_ours]` — the one question of that rule: a target is rgy's when its path is in the previous record, or when there is no record and the folder was an installation.
- `[install.sh:rgy_remove_doc_file]`, `[install.sh:rgy_remove_doc_folders]` — take out a recorded file (never a path that is absolute or climbs with `..`), and the folders under `docs/` deepest first, each only when empty; the uninstall and the upgrade share them.
- `[install.sh:rgy_uninstall]` — the uninstall: `rgy-autostart uninstall` takes out the login entries, the programs and the alias go by name, the documents go by the record (and, for an install older than the record, the root documents by name), the PATH block is filtered out of the profile unless `--no-path`, and the install directory itself is never removed. A `docs/` folder that still holds files says so.
- `[install.sh:attempt]` — the download's attempt, of four: a transfer that is cut off is taken again.
- `[install.sh:tmp]` = `mktemp -d`; `[install.sh:stage]`, `[install.sh:stage_root]` — the unpack staging directory.
- `[Cargo.toml:workspace.members]`, `[Cargo.toml:profile.release]`.

Local invariants read from the file:

- `[install.sh:expected_linux_x86_64]` — the digest is pinned inside the installer itself, "so a tampered or substituted download is refused before anything is unpacked"; the publishers rewrite the pins from the artifacts they have just built.
- `[install.sh:placeholder]` — "A platform whose archive this release does not carry would hold the placeholder digest, and that is refused by name, before anything is downloaded".
- `[install.sh:rgy_read_options]` — the option vocabulary, digest helper and refusal behaviour are shared with `install.ps1` through `scripts/lib/options.sh` and `scripts/lib/digest.sh`, so the two twins answer the same question the same way.
- `[install.sh:rgy_uninstall]` — "--uninstall takes out exactly what install put in"; the same URL installs and uninstalls, so there is no second script to keep in step with this one. A folder that holds none of rgy's programs is not an installation, and the uninstall refuses it with `No rgy in <dir>, so nothing was removed.` before anything is touched — measured on 2026-12-26: asked to uninstall from a folder that never held rgy, it took the user's `docs/` whole and said "Uninstalled".
- `[install.sh:rgy_doc_is_ours]` — **the install owns the documents its record names, and nothing else.** A file that was in the folder before rgy was is not overwritten: the install says so once, and rgy's document of that name is not installed. A folder that already holds rgy's programs is an installation, and its documents came from an install older than the record, so they upgrade silently. What a previous install put in and this release does not carry is taken out, and the uninstall takes out what the record names. Measured with the real 0.9.0 archive, on Linux and on Windows, on 2026-12-26: before, an uninstall of a folder holding the user's own documents took `docs/` whole (0 of 2 left; 2 of 2 after), an install into a folder holding the user's `README.md`, `LICENSE` and `COPYING` overwrote all three without a word (none after, and one sentence says so), and an upgrade to a release with two documents fewer left the two installed and the uninstall left them behind (taken out, and said).
- `[install.sh:doc_record]` — the record is one file on both hosts: one path per line, in ordinal order, with LF and no BOM. Measured the same day: the two installers, run against the same archive on the two hosts, wrote the same bytes.
- `[install.sh:attempt]` — a transfer that is cut off is taken again, up to four attempts; an answer that the archive is not there is not. Measured on the Windows host against a loopback server that reset large transfers at random: 2 of 6 downloads of the 74 MB archive died at once; with the rule, 8 of 8 installs finished and the one that was cut off was taken again.
- `[install.sh:rgy_register_daemon]` — "--activate is a post-install action, so it never reaches the download"; the daemon registration is one function shared by the post-install switch and a normal install, so an install made with `--no-autostart`, a package-manager install, or an `rgy-autostart uninstall` is put back with the same words and the same result.
- `[install.sh:tier]` — under `auto` the installer asks the archive's own portable binary, `searchctl --cpu`, and follows its one word only when the archive carries the build it names; a machine that runs the portable build, an archive with one build, or a binary that does not answer all get the portable build. The rule is the binary's, not the script's, so the two twins cannot disagree about it. One line says what was put in place and why — `The <build> build is installed: …` — and the twins print the same words. A build asked for by name that the archive does not carry is refused with `the archive carries no <build> build` and exit 1.

## Subdirectories & System Boundaries

- [bins](./bins/EGM.md) — five shipped thin binaries: `rgxy`, `search-ui`, `searchctl`, `searchd`, `zen-rs` (`[Cargo.toml:workspace.members]`).
- [crates](./crates/EGM.md) — 36 library crates: twenty-four owned (`rgy-*` / `rgy_*`, edition 2024) and twelve vendored upstream trees (`rgy-vendored-*` / `rgx_*`, edition 2024).
- [eval](./eval/EGM.md) — the evaluation corpus, the query sets, and the harness that measures them.
- [Formula](./Formula/EGM.md) — the Homebrew formula `rgy-search.rb`.
- [packaging](./packaging/EGM.md) — the per-machine Windows Installer packages (`msi/`, one per platform) that carry the search service, the scripts that build them, and `cputier/`, the custom action by which the x86_64 one installs the build the machine runs. It owed no contract until 2026-11-28: `.ps1` and `.wxs` were not in the checker's `source_extensions`.
- [scripts](./scripts/EGM.md) — release, publish, sync, vendoring, twin-check and perf-gate shell/Python tooling, plus [lib](./scripts/lib/EGM.md) helpers.
- [tools](./tools/EGM.md) — Python probe, calibration and smoke helpers.

Contracts were written for 95 directories discovered by breadth-first scan and
pruned bottom-up; hidden/system directories (`.git`, `.release-tree`, `target`,
`.worktrees`, `.github`, …) and test-only/fixture directories (`tests/`,
`testdata/`, `fixtures/`) were excluded and carry no links here.

## Global Invariants

- `[Cargo.toml:workspace.members]` — the 42 listed paths are the complete workspace membership; the workspace root is virtual and declares no package of its own (root manifest comment), which is why the `tests` harness is its own member crate.
- `[crates/proto/Cargo.toml:license]` — every crate of this repository declares `AGPL-3.0-only` in its own manifest (the Commercial licence is a contract with the author, `LICENSE-COMMERCIAL`, and `COPYING` says how the two meet). `flake.nix` says the same (`licenses.agpl3Only`): it packaged the tree as `asl20` until 2026-12-26, and it installs `PRIVACY.md` with the other documents. `.nix` is not in the checker's `source_extensions`, so the flake has no tag here; the sentence is checked by reading.
- `[crates/rgx-core/Cargo.toml:include]` — vendored manifests carry the negation `"!/src/**/EGM.md"` with a comment calling EGM.md "the working documents of the review loop ... gitignored ... not source"; contracts inside `src/` are expected and excluded from published crates.
- `[crates/par/Cargo.toml:package.description]` — `rgy-par` declares no dependencies on purpose (manifest comment) and gates threads behind `[crates/par/Cargo.toml:features.std]`.
- `[crates/discovery/src/dir.rs:Win32FindDataW]` — the Windows directory struct is fixed at compile time (`size_of::<Win32FindDataW>() == 592`), with `c_alternate_file_name: [u16; 14]`; a platform-written struct is written whole.

## Global Side Effects

- `[install.sh:base_url]` — downloads a release tarball over HTTPS (a transfer that is cut off is taken again, up to four attempts), verifies its SHA256, unpacks four binaries and their documents into `[install.sh:install_dir]` (a document that is not rgy's is left alone and said), prepends that directory to PATH unless `--no-path`, and registers the daemon to start at login unless `--no-autostart` or `--mode cli`; `[install.sh:tmp]` allocates a temporary staging directory with `mktemp -d`. Between the unpacking and the copying it starts one process of its own: the archive's `searchctl` with `--cpu`, whose stdout is the build this machine runs.
- `[crates/rgx-adapters-docs/Cargo.toml:package.description]` — shells out to external programs (`soffice`, `tesseract`) on the host.
- `[crates/discovery-windows/src/win.rs:CreateFileW]` — the Windows backend declares its Win32 calls by hand in `unsafe extern "system"` rather than linking the `windows` crate; the module and its manifest carry no such dependency.
- `[Cargo.toml:profile.release]` — `lto = "fat"` and `codegen-units = 1` shape the release build; a PGO build adds a trained profile on top (root manifest comment).
- Per-crate filesystem, platform-call and process side effects are rolled up in each crate's own `EGM.md`.

## System Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
