# scripts

## Overview
Release, vendoring, benchmark, contract-gate and smoke automation for the
workspace: 35 source files (15 `.sh`, 12 `.ps1` and 8 `.py`). The scripts
publish to crates.io and Homebrew, build and pack the release archives (the
universal ones among them), sync and check
the vendored rgx trees, gate the name-search perf baseline, validate the EGM
contracts (`check-egm-contracts.py` and its twin wrappers), and compare the
`.sh` / `.ps1` twin pairs.
Each `.sh` here is documented as the twin of a `.ps1` beside it: the tree's
rule is that
the two produce the same text and the same exit code on the same input, and
`check-twins.sh` runs both and diffs the result. The shared helpers live in
the child `scripts/lib` and are sourced by nearly every script here.

## Interface
- `[lib](./lib/EGM.md)` — the shared shell helper library (`rgy_read_options`, `rgy_sha256`, `rgy_release_version`) sourced by the scripts here.
- Release/publish switches, declared through `rgy_read_options`: `[build-release.sh:--skip-tests]`, `[build-release.sh:--version]`, `[build-release.sh:--variant]`; `[publish-release.sh:--dry-run]`, `[publish-release.sh:--variant]`; `[publish-crates.sh:--dry-run]`; `[publish-homebrew.sh:--version]`; `[release-linux.sh:--host]`; `[fetch-ci-assets.sh:--dir]`.
- Vendoring tooling: `[sync-rgx-upstream.sh:--upstream]`, `[sync-rgx-upstream.sh:--prune]`, `[apply-vendored-edits.sh:--upstream]`, `[derive-vendored-patches.py:--upstream]`, `[derive-vendored-patches.py:--check]`, `[check-drift.sh:--upstream]`, `[check-vendoring.sh:rgy_read_options]`.
- Benchmark gates: `[bench-names.py:measure]`, `[bench-names.py:check]`, `[bench-names.py:render]`; `[bench-names.py:--cold]` (measure: a cold row per query beside the warm one); `[rgy-name-protocol.sh:--scales]`, `[rgy-name-protocol.sh:--rounds]`, `[rgy-name-protocol.sh:--queries]`; `[mem-peak.py:--hold-seconds]`; `[publish-plan.py:--registry]`, `[publish-plan.py:wait_for]`; `[bump-version.py:--check]`.
- Helpers and checks: `[check-twins.sh:PROBE]`, `[check-twins.sh:normalize()]`, `[smoke-serve.sh:json_str()]`, `[gen_xz_fixtures.py:PLAIN]`, `[gen_xz_fixtures.py:CHECK]`, `[test-publish-release.sh:fail()]`.
- EGM contract gate: `[check-egm-contracts.py:validate()]`, `[check-egm-contracts.py:generated_problems()]`, `[check-egm-contracts.py:self_test()]`, with thin twins `[check-egm-contracts.sh]`, `[check-egm-contracts.ps1]`; driven by `[../.egmrc]`.
- The universal packer, which has no twin (no `.py` here has one) and compiles nothing: `[pack-universal.py:--self-test]`, `[pack-universal.py:UNIVERSAL]`, `[pack-universal.py:pack()]`.
- Locally defined functions: `[check-drift.sh:upstream_blob()]`, `[check-drift.sh:patch_verdict()]`, `[check-vendoring.sh:find_files()]`, `[build-release.sh:asset_of()]`, `[publish-release.sh:json_escape()]`, `[sync-rgx-upstream.sh:apply_local_patch()]`, `[rgy-name-protocol.sh:get_verdict()]`.

## Invariants
- The tree's twin rule: every `.ps1` has a `.sh` beside it and the two are
  twins — the same text and the same exit code; `check-twins.sh` runs both with
  an option no script knows and diffs the normalized output —
  `[check-twins.sh:PROBE]`, `[check-twins.sh:normalize()]`.
- An option no script knows must be refused with `exit 2` before the script
  touches anything — `[check-twins.sh:PROBE]`.
- `--dry-run` prints the plan and publishes nothing —
  `[publish-crates.sh:--dry-run]`.
- The perf gate is `THRESHOLD_PCT = 20.0` (a >20% regression fails),
  `THREADS = 4`, and `MIN_GATE_US = 10.0` below which a row is not gated; the
  statistic is the best of `--runs` and exit code `2` means undecidable noise —
  `[bench-names.py:THRESHOLD_PCT]`, `[bench-names.py:THREADS]`, `[bench-names.py:MIN_GATE_US]`.
- The gate rules on two kinds of row, `[bench-names.py:QUERY]` and `[bench-names.py:COLD]`: a warm question (the answer cache answers) and a cold one (`name_bench --cold` forgets the cache before every timed round — what the first question of a session pays). A row is matched by corpus, kind and query, and the cold rows are a run of their own, measured where the baseline has them (`check`) and written beside the warm rows (`measure --cold`). The cold rows exist for the 200k corpus on both hosts; on the Linux VM most of their noise floors are wider than the threshold, which the gate reports as undecidable rather than deciding.
- The publish order is a dependency order computed from `cargo metadata`,
  with the launcher faces (`FACES = ("rgxy",)`) last and a crate that can
  never be published refused — `[publish-plan.py:FACES]`, `[publish-plan.py:workspace_packages()]`.
- Unless `--skip-tests`, the build fails on any clippy warning
  (`-D warnings`) and any failing test, and every cargo call carries
  `--locked` — `[build-release.sh:--skip-tests]`.
- The drift gate compares upstream's blob at the pin with the repository's
  index; a patch that no longer applies is a failure —
  `[check-drift.sh:upstream_blob()]`, `[check-drift.sh:patch_verdict()]`.
- The sync copies byte-for-byte from the upstream commit and removes the
  `EXCLUDE` paths; it does not merge — `[sync-rgx-upstream.sh:is_excluded()]`.
  An `EXCLUDE` entry has one of two shapes: with a `/` it is a path prefix,
  without one it is a file NAME matched at any depth inside the vendored
  crates. The name rule is how upstream's `EGM.md` contracts stay out — rgy
  has its own EGM system and `.gitignore` keeps those contracts untracked, so
  the copy, the drift gate and the vendoring gate all read the same decision
  from the manifest's `# exclude:` lines. A name rule's scope is the vendored
  trees only: the repository's own root `EGM.md` is not the copy's business —
  `[check-vendoring.sh:find_files()]`, `[check-drift.sh:tree_problems()]`.
- The vendoring walk does not descend into a nested checkout: a directory
  with a `.git` of its own — a clone's directory or a linked worktree's file
  — is another tree, and reading its manifests against this tree's rules
  reports violations this tree does not have. The markers are found once at
  the top level, because `find_files` runs in a subshell and a cache set
  inside it would not survive the call —
  `[check-vendoring.sh:find_files()]`, `[check-vendoring.ps1:Get-RgyTreeFiles]`.
- The publish `variant` is one of `portable|avx2|znver4|avx512` —
  `[publish-release.sh:--variant]`.
- The winget installer manifest has one entry per architecture, and the
  publisher rewrites the two together or not at all, each from that
  platform's MSI: a line is the entry's whose `Architecture:` line
  precedes it, and a `-replace` over the whole file would write the first
  entry's URL and digest into the second's — `publish-release.ps1:Set-InstallerYaml()`.
- An archive that ships carries the builds whole. Its root is the portable
  archive's own members, byte for byte; `avx2/` and `znver4/` hold the tuned
  archives' five binaries and none of their documents; its sidecar is the
  portable archive's. The script compiles nothing: every member is a byte of
  one of the three archives the matrix rows built, and the archive is read
  back and compared member by member before the script says it was written.
  A tuned archive is refused unless it is the build its name says, for the
  platform that was asked for, and of one release —
  `[pack-universal.py:UNIVERSAL]`, `[pack-universal.py:pack()]`.

## Side Effects
- `release-linux.sh` pushes the ref to forgejo, runs `ssh`/`scp` against
  `RGY_RELEASE_HOST`, falls back to `git archive | scp`, and writes `.dist/` —
  `[release-linux.sh:RGY_RELEASE_HOST]`.
- `publish-homebrew.sh` checks the artifact with `curl`, clones the personal
  tap `danalec/homebrew-rgy`, commits and pushes the formula straight to its
  `main` branch — `[publish-homebrew.sh:TAP_REPO]`. It deliberately does NOT
  clone `Homebrew/homebrew-core` or open a pull request: that repository is
  Homebrew's own source code, and the rgy formula belongs to a tap the rgy
  project owns.
- `publish-crates.sh` runs `cargo publish -p <name> --locked` and needs
  `CARGO_REGISTRY_TOKEN` — `[publish-crates.sh:cargo publish]`.
- `publish-release.sh` reads forgejo credentials via `git credential fill`,
  uploads release assets and drives GitHub through `gh` —
  `[publish-release.sh:fetch_credentials()]`.
- `fetch-ci-assets.sh` calls `gh run view` / `gh run download` and rewrites
  `.dist/` — `[fetch-ci-assets.sh:gh run download]`.
- `build-release.sh` runs `cargo build`/`clippy`/`test` and writes the
  archives and `SHA256SUMS` into `.dist/` — `[build-release.sh:asset_of()]`, `[build-release.sh:smoke()]`.
- `sync-rgx-upstream.sh` and `apply-vendored-edits.sh` rewrite files under
  `crates/` and run `git apply` in a scratch tree —
  `[sync-rgx-upstream.sh:apply_local_patch()]`.
- `derive-vendored-patches.py` writes `.patch` files under its `PATCH_DIR` and
  `bump-version.py` rewrites `Cargo.toml` manifests —
  `[derive-vendored-patches.py:PATCH_DIR]`, `[bump-version.py:rewrite()]`.
- `gen_xz_fixtures.py` writes `.xz` fixture streams —
  `[gen_xz_fixtures.py:out.write_bytes()]`.
- `pack-universal.py` writes `rgy-v<V>-<asset>` into `--out` (`.dist` by
  default) and its sidecar under `documents/` there, replacing an archive of
  that name — `[pack-universal.py:write_zip()]`, `[pack-universal.py:write_tar()]`.
- `bench-names.py` runs the name bench and writes `BASELINE_CSV` /
  `BASELINE_MD` — `[bench-names.py:BASELINE_CSV]`, `[bench-names.py:write_csv()]`.
- `mem-peak.py` spawns a child, reads `/proc/<pid>/status` on Linux and calls
  `GetProcessMemoryInfo` on Windows — `[mem-peak.py:peak_rss_bytes()]`.
- `check-twins.sh` runs each pair under `bash` and `pwsh` —
  `[check-twins.sh:PWSH]`.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
- The packer proves itself on archives it makes here, for both platforms and
  for every refusal: `python3 scripts/pack-universal.py --self-test` exits 0.
