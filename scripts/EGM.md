# scripts

## Overview
Release, vendoring, benchmark, contract-gate, smoke and deployment
automation for the
workspace: 41 source files (18 `.sh`, 13 `.ps1` and 10 `.py`). The scripts
publish to crates.io and Homebrew, build and pack the release archives (the
universal ones among them), sync and check
the vendored rgx trees, gate the name-search perf baseline, validate the EGM
contracts (`check-egm-contracts.py` and its twin wrappers), compare the
`.sh` / `.ps1` twin pairs, and put a fresh build over the installed binaries
(`replace-installed.sh`, proven against an install that is nobody's by
`test-replace-installed.sh`).
Each `.sh` here is documented as the twin of a `.ps1` beside it: the tree's
rule is that
the two produce the same text and the same exit code on the same input, and
`check-twins.sh` runs both and diffs the result. The shared helpers live in
the child `scripts/lib` and are sourced by nearly every script here. The
two deployment scripts have no twin: they drive `rgy-autostart`, which is
already the same program on every platform, and a second copy of the
procedure in another language is a second answer to the same question.

## Interface
- `[lib](./lib/EGM.md)` — the shared shell helper library (`rgy_read_options`, `rgy_sha256`, `rgy_release_version`) sourced by the scripts here.
- `[i18n](./i18n/EGM.md)` — 126-language registry, base string extractor, LZSS locale pack builder, and `rgy-core` `LangId` codegen pipeline.
- Release/publish switches, declared through `rgy_read_options`: `[build-release.sh:--skip-tests]`, `[build-release.sh:--version]`, `[build-release.sh:--variant]`; `[publish-release.sh:--dry-run]`, `[publish-release.sh:--variant]`, `[publish-release.sh:--with-github]`; `[publish-crates.sh:--dry-run]`; `[publish-homebrew.sh:--version]`; `[release-linux.sh:--host]`; `[fetch-ci-assets.sh:--dir]`.
- Vendoring tooling: `[sync-rgx-upstream.sh:--upstream]`, `[sync-rgx-upstream.sh:--prune]`, `[apply-vendored-edits.sh:--upstream]`, `[derive-vendored-patches.py:--upstream]`, `[derive-vendored-patches.py:--check]`, `[check-drift.sh:--upstream]`, `[check-vendoring.sh:rgy_read_options]`.
- Agent-search timings, rgy and rgx beside ripgrep and fd (not a gate): `[bench-agent-search.py:corpus]`, `[bench-agent-search.py:measure]`, `[bench-agent-search.py:render]`; `[bench-agent-search.py:SCENARIOS]`, `[bench-agent-search.py:--cold]`.
- Benchmark gates: `[bench-names.py:measure]`, `[bench-names.py:check]`, `[bench-names.py:render]`; `[bench-names.py:--cold]` (measure: a cold row per query beside the warm one); `[rgy-name-protocol.sh:--scales]`, `[rgy-name-protocol.sh:--rounds]`, `[rgy-name-protocol.sh:--queries]`; `[mem-peak.py:--hold-seconds]`; `[publish-plan.py:--registry]`, `[publish-plan.py:wait_for]`, `[publish-plan.py:publish_crate()]`, `[publish-plan.py:parse_retry_after()]`, `[publish-plan.py:classify_publish_failure()]`, `[publish-plan.py:--self-test]`; `[bump-version.py:--check]`.
- Helpers and checks: `[check-twins.sh:PROBE]`, `[check-twins.sh:normalize()]`, `[smoke-serve.sh:json_str()]`, `[gen_xz_fixtures.py:PLAIN]`, `[gen_xz_fixtures.py:CHECK]`, `[test-publish-release.sh:fail()]`.
- Multilingual fine-tuning and ONNX export helper: `[finetune_rgy_embedder.py:main()]`, `[finetune_rgy_embedder.py:run_finetune()]`, `[finetune_rgy_embedder.py:export_onnx()]`.
- Deterministic pure-Python Stage-2 multilingual LTR trainer and ONNX opset-13 exporter covering all 57 `LangId::ALL_NATURAL` languages: `[train_multilingual_ltr.py:main()]`, `[train_multilingual_ltr.py:serialize_onnx()]`, `[train_multilingual_ltr.py:extract_features()]`.
- The OFFLINE VERIFICATION: `[eval-offline.py:in_a_namespace_without_a_network()]`, `[eval-offline.py:main()]`. The design's Phase 5 acceptance is "a VM with `unshare -n` running `sync`/query/`--semantic` with zero network", and the script REFUSES to report a verdict when the namespace has an interface other than the loopback — a command that succeeds on a machine with a network proves nothing about a command that would reach out. The check is `/proc/net/dev`, which is the kernel's PER-NAMESPACE view: `/sys/class/net` is the host's and was measured reading `0x9` (UP) inside a namespace whose loopback was DOWN, and `/proc/<ppid>/ns/net` cannot be read at all from inside a `--map-root-user` namespace. Measured on the CachyOS box on 2026-11-11: `unshare -n --map-root-user python3 scripts/eval-offline.py` — the offline build, the sync, the lexical query and the semantic query all succeed, and the same script outside the namespace refuses.
- EGM contract gate: `[check-egm-contracts.py:validate()]`, `[check-egm-contracts.py:generated_problems()]`, `[check-egm-contracts.py:self_test()]`, with thin twins `[check-egm-contracts.sh]`, `[check-egm-contracts.ps1]`; driven by `[../.egmrc]`.
- The whole gate in one command: `[gate.sh:step()]` and its twin `[gate.ps1]` run `fmt`, the contract check, `clippy`, `build` and `test` — **build before test**, because the e2e suite refuses a binary older than the source it was built from and `cargo test --workspace` alone fails with a message about a stale binary that says nothing about the change. The suite runs with `--no-fail-fast`, so one failing test target does not hide the others behind it: `gate.sh` and `gate.ps1` pass it, and so do the release twins `build-release.sh` and `build-release.ps1`. Every step runs even when one is red (one command should tell everything it can), each prints its exit code, and the last two lines are `COUNT: passed=… failed=… ignored=… suites=…` and `gate=0|1`. It takes **no options**: a gate with a switch that skips a step is a gate that passes without having gated, and an argument is refused with the same words and the same exit 2 on both twins. The contract step is the **repository's** — it derives its table from `git ls-files` — so on a tree with no `.git` (a tarball unpacked on another machine) the step says `skipped: this tree has no .git` and counts 0 instead of failing on a copy.
- The universal packer, which has no twin (no `.py` here has one) and compiles nothing: `[pack-universal.py:--self-test]`, `[pack-universal.py:UNIVERSAL]`, `[pack-universal.py:pack()]`.
- Locally defined functions: `[check-drift.sh:upstream_blob()]`, `[check-drift.sh:patch_verdict()]`, `[check-vendoring.sh:find_files()]`, `[build-release.sh:asset_of()]`, `[publish-release.sh:json_escape()]`, `[sync-rgx-upstream.sh:apply_local_patch()]`, `[rgy-name-protocol.sh:get_verdict()]`.
- Deployment: `[replace-installed.sh:--to]`, `[replace-installed.sh:--from]`, `[replace-installed.sh:--backup]`, `[replace-installed.sh:--timeout]`, `[replace-installed.sh:--query]`, `[replace-installed.sh:--file]`, `[replace-installed.sh:--restore]`, `[replace-installed.sh:--dry-run]`, `[replace-installed.sh:rollback()]`. The proof of it: `[test-replace-installed.sh:fake_tool()]`, `[test-replace-installed.sh:fake_old_tool()]`, `[test-replace-installed.sh:make_tree()]`, `[test-replace-installed.sh:run()]`.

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
- Publishing handles crates.io HTTP 429 rate limits (burst of 30 updates /
  1 per minute refill; burst of 5 new crates / 1 per 10 minutes refill) and
  transient registry errors by parsing the retry window and retrying, while
  failing immediately on fatal errors — `[publish-plan.py:publish_crate()]`,
  `[publish-plan.py:parse_retry_after()]`, `[publish-plan.py:classify_publish_failure()]`.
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
- Every pin the installers carry is a pin the publishers write
  (`[publish-release.sh:pins]`, `publish-release.ps1`'s `$pins`): a row
  that is missing from a publisher's list is a digest that stays at the
  all-zero placeholder, and the publisher still answers 0. Measured on
  2026-12-26: the installers pinned eight archives and both publishers
  rewrote seven — the musl row (`expected_linux_x86_64_musl`) was in
  neither list — so a release would have shipped with the installer
  refusing its own musl archive by name. With the row in both lists the
  pin is written from `SHA256SUMS`, the publishers answer 0 on eight pins,
  and the installers are byte-identical after a run with the published
  sums. The two lists are twins too: a row goes in both or in neither.
- A deployment replaces what the install has and the build can supply, and
  nothing else: a build directory cannot litter an install, and a binary the
  install does not have is not invented for it. A name the install has and
  the build cannot supply is left alone and named in the plan. `rgy` is the
  one exception, and it is not an invention: the release stages it as a link
  to `searchctl`, so an install carries the bytes and a build directory has
  the link's target — the new `searchctl` is what an install's `rgy` is
  copied from, and without that rule an install ends with two versions of
  one program. `--file` has no such exception —
  `[replace-installed.sh:--file]`.
- A deployment does not compare CPU variants, because it cannot: `searchctl
  --cpu` answers for the machine (CPUID, through `rgy_discovery`'s
  `cpu::tier()`) and not for the binary, so every rgy binary on one machine
  prints the same word and the comparison would be a check that can never
  fail. What is checked is the thing that does go wrong — a build made for
  another CPU does not start — so the new `searchctl` has to answer `--cpu`
  before anything is touched, and the word is printed as information —
  `[replace-installed.sh:--dry-run]`.
- The stopping, the starting and the asking are `rgy-autostart`'s, and the
  tool that does them is the one in `--from`, never the installed one: an
  install made before `stop` existed has no such command, and the binaries a
  `--restore` puts back are the old ones, which have no `start --launcher`
  either. `--restore` starts the entries with `--from`'s tool when there is
  one — `[replace-installed.sh:--restore]`.
- A failure after the copy puts the backup back and starts the old binaries
  again; a daemon that is merely slow to answer is not a failure of the
  copy, so the new binaries stay and the backup is named —
  `[replace-installed.sh:rollback()]`.
- The question the deployment asks the daemon is asked in **English**
  (`RGY_LANG=en`), because the sentences the script reads are English ones
  and `rgxy` says them in the language the environment asks for: a machine
  whose locale is Portuguese answers in Portuguese, the sentences are not
  found, and a daemon that never opened its pipe is read as an answer —
  `[replace-installed.sh:--query]`.
- The statuses the tool answers with are told apart: `1` is "there is
  nothing registered under that name" and `3` is "the stop was refused", and
  the script copies nothing on either refusal — `[replace-installed.sh:rollback()]`.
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
- `publish-crates.sh` delegates each upload to `scripts/publish-plan.py --publish`,
  which runs `cargo publish -p <name> --locked` with retry handling and needs
  `CARGO_REGISTRY_TOKEN` — `[publish-plan.py:publish_crate()]`.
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
- `replace-installed.sh` asks `rgy-autostart` to stop the registered
  entries, waits until the binaries are free, writes a `.rgy-backup-<stamp>`
  directory (beside the install by default, or at `--backup`), copies the
  build over the install, compares the digest of every copy with the digest
  of the file it came from, starts the entries again and asks the daemon a
  question on the endpoint the tool's own `doctor` named. It never guesses
  where the binaries live: `--to` is required —
  `[replace-installed.sh:rollback()]`.
- `test-replace-installed.sh` writes a build directory and an install
  directory under a temporary directory, with stand-ins for the tool, the
  daemon client and the old tool, and touches no real install —
  `[test-replace-installed.sh:make_tree()]`.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
- The packer proves itself on archives it makes here, for both platforms and
  for every refusal: `python3 scripts/pack-universal.py --self-test` exits 0.
- The publish-plan rate-limit parser, failure classifier, sparse index URL
  mapping, retry flows, and ordering pass offline:
  `python3 scripts/publish-plan.py --self-test` exits 0.
- The deployment script is proven against an install that is nobody's, with
  a daemon that answers, one that never does, one that answers in another
  language, a stop that cannot free the binaries, a stop that is refused, a
  start that fails and a first copy that is refused:
  `bash scripts/test-replace-installed.sh` exits 0.
