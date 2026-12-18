#!/usr/bin/env bash
# test-replace-installed.sh -- what scripts/replace-installed.sh does when it
# is asked to do it, against an install that is not anybody's.
#
#   bash scripts/test-replace-installed.sh
#
# The script under test stops a service, replaces the binaries it is
# registered with, and starts it again. Nothing here touches a real
# install: the daemon is a shell script that answers the way a daemon does,
# the binaries are files with a word in them, and `rgy-autostart` is a
# stand-in that records what it was asked and answers what the case needs.
#
# The stand-in is what makes the cases possible. `stop` may refuse, `start`
# may fail, and the daemon may never answer -- the three things that decide
# whether an install is left whole -- and a real service cannot be asked to
# do any of them on purpose.
#
# What is NOT covered, and why: a copy refused because a running image
# holds the file. That is the failure the script exists for, and it is the
# one case a fake cannot produce -- on Linux a non-root user cannot make a
# `cp` into an existing file fail, because `cp -f` unlinks and retries. The
# rollback it would take is the same function the start-failure case
# exercises, and that case is here.
#
# Every case asserts on bytes left in the install and on what the tool was
# asked, never on the wording of the log alone.

set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
script="$here/replace-installed.sh"
[ -f "$script" ] || { printf 'test-replace-installed: no %s\n' "$script" >&2; exit 1; }

work=$(mktemp -d)
cleanup() { rm -rf "$work" 2>/dev/null || true; }
trap cleanup EXIT

checks=0
ok() {
    checks=$((checks + 1))
    printf 'ok: %s\n' "$*"
}
fail() {
    printf 'test-replace-installed: %s\n' "$*" >&2
    exit 1
}

# --- the stand-ins ----------------------------------------------------------

# The tool of the build: the new one, which knows `start --launcher`.
fake_tool() {
    cat > "$1" <<'FAKE'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "${FAKE_TOOL_LOG:-/dev/null}"
case "${1:-}" in
    doctor)
        printf 'platform:   test\n'
        printf 'listens:    pipe:test\n'
        exit 0
        ;;
    stop) exit "${FAKE_STOP:-0}" ;;
    start)
        if [ "${2:-}" = "--launcher" ]; then
            exit "${FAKE_LAUNCHER_START:-0}"
        fi
        exit "${FAKE_START:-0}"
        ;;
esac
exit 0
FAKE
    chmod +x "$1"
}

# The tool of an install made before `start --launcher` existed: it refuses
# the option, the way an old binary refuses a command it does not have.
fake_old_tool() {
    {
        printf '#!/usr/bin/env bash\n'
        printf 'printf "%%s\\n" "$*" >> %s\n' "'$2'"
        printf 'if [ "${1:-}" = "start" ] && [ "${2:-}" = "--launcher" ]; then\n'
        printf '    printf "rgy-autostart: unknown option: --launcher\\n" >&2\n'
        printf '    exit 2\n'
        printf 'fi\n'
        printf 'exit 0\n'
    } > "$1"
    chmod +x "$1"
}

fake_searchctl() {
    cat > "$1" <<'FAKE'
#!/usr/bin/env bash
if [ "${1:-}" = "--cpu" ]; then
    [ -n "${FAKE_CPU_FAIL:-}" ] && exit 1
    printf '%s\n' "${FAKE_CPU:-znver4}"
    exit 0
fi
exit 0
FAKE
    chmod +x "$1"
}

# The daemon client that answers, and records the endpoint it was given.
#
# The failure is said in the language the environment asks for, the way
# `rgxy` says it: `RGY_LANG` first, then `LC_ALL`, then `LANG`, and an
# empty one says nothing. The script under test asks the question in
# English, so the English sentence is the one it has to recognise.
fake_rgxy() {
    cat > "$1" <<'FAKE'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "${FAKE_RGXY_LOG:-/dev/null}"
if [ -n "${FAKE_RGXY_FAIL:-}" ]; then
    lang="${RGY_LANG:-}"
    [ -n "$lang" ] || lang="${LC_ALL:-}"
    [ -n "$lang" ] || lang="${LANG:-en}"
    case "$lang" in
        pt*)
            printf 'rgxy: a busca de nomes falhou: o daemon não respondeu a tempo, e a conexão não pode ser usada de novo\n' >&2
            ;;
        *)
            printf 'rgxy: the name search failed: the daemon did not answer in time, and the connection cannot be used again\n' >&2
            ;;
    esac
    exit 1
fi
printf 'C:\\a\\tree\\Cargo.toml\n'
printf 'rgxy: the answer stops at the limit\n'
exit 0
FAKE
    chmod +x "$1"
}

# The client of the OLD install: it never answers, so a run that asks it
# and succeeds was asking the new one.
fake_old_rgxy() {
    cat > "$1" <<'FAKE'
#!/usr/bin/env bash
printf 'rgxy: the name search failed: the daemon did not answer in time, and the connection cannot be used again\n' >&2
exit 1
FAKE
    chmod +x "$1"
}

# A case's tree: a build directory and an install directory.
#   $1 the case's name
#   $2 "no-searchd" to leave searchd out of the build
make_tree() {
    case_dir="$work/$1"
    mkdir -p "$case_dir/build" "$case_dir/install"
    fake_tool "$case_dir/build/rgy-autostart"
    fake_searchctl "$case_dir/build/searchctl"
    fake_rgxy "$case_dir/build/rgxy"
    if [ "${2:-}" != "no-searchd" ]; then
        printf 'new searchd\n' > "$case_dir/build/searchd"
    fi
    printf 'old searchd\n' > "$case_dir/install/searchd"
    fake_old_rgxy "$case_dir/install/rgxy"
    printf 'old searchctl\n' > "$case_dir/install/searchctl"
    printf 'old rgy\n' > "$case_dir/install/rgy"
    fake_old_tool "$case_dir/install/rgy-autostart" "$case_dir/old-tool.log"
    FAKE_TOOL_LOG="$case_dir/tool.log"
    FAKE_RGXY_LOG="$case_dir/rgxy.log"
    export FAKE_TOOL_LOG FAKE_RGXY_LOG
}

run() {
    out=$(bash "$script" "$@" 2>&1)
    status=$?
}

same() { cmp -s "$1" "$2"; }

# --- 1. the whole thing, and the alias -------------------------------------
#
# The build has no `rgy`: the release stages it as a link to `searchctl`, and
# an install carries the bytes. The install's `rgy` has to become the new
# `searchctl`, or the install is left with two versions of one program.

make_tree happy
run --to "$case_dir/install" --from "$case_dir/build"
[ "$status" -eq 0 ] || fail "the happy path exited $status: $out"
same "$case_dir/build/searchd" "$case_dir/install/searchd" ||
    fail "searchd was not replaced"
same "$case_dir/build/searchctl" "$case_dir/install/rgy" ||
    fail "the install's rgy is not the new searchctl: the alias was not applied"
same "$case_dir/build/rgxy" "$case_dir/install/rgxy" ||
    fail "rgxy was not replaced"
backup=$(find "$case_dir/install" -maxdepth 1 -name '.rgy-backup-*' | head -1)
[ -n "$backup" ] || fail "no backup directory was made"
grep -q 'old searchd' "$backup/searchd" ||
    fail "the backup does not hold the old searchd"
grep -q 'old rgy' "$backup/rgy" ||
    fail "the backup does not hold the old rgy"
grep -q '^stop$' "$case_dir/tool.log" ||
    fail "the tool was not asked to stop"
grep -q '^start$' "$case_dir/tool.log" ||
    fail "the tool was not asked to start the daemon"
grep -q '^start --launcher$' "$case_dir/tool.log" ||
    fail "the tool was not asked to start the launcher"
grep -q -- '--endpoint pipe:test' "$case_dir/rgxy.log" ||
    fail "the daemon was not asked on the endpoint the doctor named: $(cat "$case_dir/rgxy.log")"
printf '%s\n' "$out" | grep -q 'from searchctl' ||
    fail "the plan does not say that rgy comes from searchctl"
ok "the binaries are replaced, the alias is applied, and the daemon answered"

# --- 2. a name the build does not have -------------------------------------

make_tree left no-searchd
run --to "$case_dir/install" --from "$case_dir/build"
[ "$status" -eq 0 ] || fail "the left-alone run exited $status: $out"
grep -q 'old searchd' "$case_dir/install/searchd" ||
    fail "searchd was touched although the build has none"
printf '%s\n' "$out" | grep -q 'left:     searchd' ||
    fail "the plan does not say that searchd was left alone: $out"
ok "a name the build does not have is left alone and said so"

# --- 3. the daemon's entry does not start: rollback -------------------------
#
# The old binaries have to be back, and the entries started again. This is
# the half-done install the script exists to prevent.

make_tree rollback
FAKE_START=2 run --to "$case_dir/install" --from "$case_dir/build"
unset FAKE_START
[ "$status" -eq 1 ] || fail "the rollback run exited $status: $out"
grep -q 'old searchd' "$case_dir/install/searchd" ||
    fail "the rollback did not put the old searchd back"
grep -q 'old rgy' "$case_dir/install/rgy" ||
    fail "the rollback did not put the old rgy back"
printf '%s\n' "$out" | grep -q 'rolling back' ||
    fail "the rollback was not reported: $out"
grep -q '^start --launcher$' "$case_dir/tool.log" ||
    fail "the rollback did not start the launcher again"
ok "a start that fails rolls the old binaries back and starts them"

# --- 4. the daemon never answers -------------------------------------------
#
# The copy is not the failure here, so the new binaries stay and the backup
# is named. A daemon that is merely slow is not a broken install.

make_tree silent
FAKE_RGXY_FAIL=1 run --to "$case_dir/install" --from "$case_dir/build" --timeout 1
unset FAKE_RGXY_FAIL
[ "$status" -eq 1 ] || fail "the silent run exited $status: $out"
same "$case_dir/build/searchd" "$case_dir/install/searchd" ||
    fail "the new binaries were rolled back although only the answer was missing"
printf '%s\n' "$out" | grep -q 'did not answer' ||
    fail "the run did not say that the daemon did not answer: $out"
printf '%s\n' "$out" | grep -q -- '--restore' ||
    fail "the run did not say how to put the old binaries back: $out"
ok "a daemon that does not answer leaves the new binaries and names the backup"

# --- 4b. the daemon answers in Portuguese ----------------------------------
#
# The sentence the script reads is an English one, and `rgxy` says it in
# the language the environment asks for. A machine whose locale is
# Portuguese answers in Portuguese, the sentence is not found, and a
# daemon that never opened its pipe is read as an answer. So the question
# is asked in English, and the sentences the script matches are the ones
# it gets.
#
# The environment here is a Portuguese one: `RGY_LANG` and `LC_ALL` say
# nothing, and `LANG` says Portuguese.

make_tree portuguese
FAKE_RGXY_FAIL=1 RGY_LANG= LC_ALL= LANG=pt_BR.UTF-8 run --to "$case_dir/install" --from "$case_dir/build" --timeout 1
unset FAKE_RGXY_FAIL
[ "$status" -eq 1 ] || fail "the Portuguese run exited $status: $out"
printf '%s\n' "$out" | grep -q 'did not answer' ||
    fail "the run did not say that the daemon did not answer: $out"
ok "a daemon that speaks Portuguese is not taken for an answer"

# --- 4c. the stop is refused ------------------------------------------------
#
# A refused stop is not a stop that found nothing: the first is a refusal
# and the second is a fact about the machine. The tool answers the two
# with statuses of their own, and the script reads the refusal as the
# refusal it is -- and copies nothing.

make_tree refused
FAKE_STOP=3 run --to "$case_dir/install" --from "$case_dir/build"
unset FAKE_STOP
[ "$status" -eq 1 ] || fail "the refused run exited $status: $out"
grep -q 'old searchd' "$case_dir/install/searchd" ||
    fail "the install was touched although the stop was refused"
if find "$case_dir/install" -maxdepth 1 -name '.rgy-backup-*' | grep -q .; then
    fail "a backup was made although nothing was copied"
fi
printf '%s\n' "$out" | grep -q 'the stop was refused' ||
    fail "the run did not say that the stop was refused: $out"
ok "a refused stop copies nothing"

# --- 5. --restore starts the entries with the NEW tool ----------------------
#
# The binaries just put back are the old ones, and an old rgy-autostart has
# no `start --launcher`. Asking the installed tool leaves the launcher
# stopped and says nothing about it, so the tool of --from is the one that
# is asked, and the old tool's log has to stay free of the option.

make_tree restore
run --to "$case_dir/install" --from "$case_dir/build"
[ "$status" -eq 0 ] || fail "the run before the restore exited $status: $out"
backup=$(find "$case_dir/install" -maxdepth 1 -name '.rgy-backup-*' | head -1)
[ -n "$backup" ] || fail "no backup directory was made"
: > "$case_dir/tool.log"
: > "$case_dir/old-tool.log"
run --restore "$backup" --to "$case_dir/install" --from "$case_dir/build"
[ "$status" -eq 0 ] || fail "the restore exited $status: $out"
grep -q 'old searchd' "$case_dir/install/searchd" ||
    fail "the restore did not put the old searchd back"
grep -q '^start --launcher$' "$case_dir/tool.log" ||
    fail "the restore did not start the launcher with the tool of --from: $(cat "$case_dir/tool.log")"
if grep -q -- '--launcher' "$case_dir/old-tool.log"; then
    fail "the restore asked the OLD tool for start --launcher: $(cat "$case_dir/old-tool.log")"
fi
ok "the restore starts the entries with the new tool, not with the old binaries"

# --- 6. the new build does not start on this machine ------------------------

make_tree noboot
FAKE_CPU_FAIL=1 run --to "$case_dir/install" --from "$case_dir/build"
unset FAKE_CPU_FAIL
[ "$status" -eq 1 ] || fail "the unbootable run exited $status: $out"
grep -q 'old searchd' "$case_dir/install/searchd" ||
    fail "the install was touched although the new build does not start"
if find "$case_dir/install" -maxdepth 1 -name '.rgy-backup-*' | grep -q .; then
    fail "a backup was made although nothing was copied"
fi
ok "a build that does not start here is refused before anything is touched"

# --- 7. something still holds a registered binary ---------------------------

make_tree held
FAKE_STOP=2 run --to "$case_dir/install" --from "$case_dir/build"
unset FAKE_STOP
[ "$status" -eq 1 ] || fail "the held run exited $status: $out"
grep -q 'old searchd' "$case_dir/install/searchd" ||
    fail "the install was touched although the stop refused"
if find "$case_dir/install" -maxdepth 1 -name '.rgy-backup-*' | grep -q .; then
    fail "a backup was made although nothing was copied"
fi
ok "a stop that cannot free the binaries copies nothing"

# --- 8. the first copy is refused: a rollback with nothing to put back ------
#
# `copied` is empty here, which is the state a rollback can be in: the first
# file was the one refused, so nothing was overwritten and nothing has to be
# restored. What has to happen is the other half -- the entries are started
# again -- and that is what an empty array expanded the wrong way would
# prevent on an old bash. A file copied onto itself is refused by cp on
# every platform and for root as well, so this needs no permission trick.

make_tree firstfail
rm -f "$case_dir/install/searchd"
ln "$case_dir/build/searchd" "$case_dir/install/searchd"
run --to "$case_dir/install" --from "$case_dir/build"
[ "$status" -eq 1 ] || fail "the refused-first-copy run exited $status: $out"
printf '%s\n' "$out" | grep -q 'rolling back' ||
    fail "the refused first copy did not roll back: $out"
grep -q '^start$' "$case_dir/tool.log" ||
    fail "the rollback did not start the daemon again: $(cat "$case_dir/tool.log")"
grep -q '^start --launcher$' "$case_dir/tool.log" ||
    fail "the rollback did not start the launcher again: $(cat "$case_dir/tool.log")"
ok "a refused first copy rolls back, and the entries are started again"

# --- 9. the arrays that can be empty are expanded the way an old bash needs -
#
# `left` is empty whenever the build supplies everything, and `copied` is
# empty when the first copy is the one refused. Under bash 3.2 -- the
# /bin/bash of macOS, a platform this script names -- `"${arr[@]}"` on an
# empty array with `set -u` is a fatal unbound variable, and a rollback that
# died there would leave the install half done with no entry started.
#
# The behaviour cannot be observed on any bash this tree can run: bash 4.4
# and later accept the bare form, and `BASH_COMPAT=3.2` does not bring the
# old error back (measured). So the rule is held on the text, in the form
# the tree already uses in `check-vendoring.sh`.

for arr in left copied; do
    grep -qF "\${$arr[@]+\"\${$arr[@]}\"}" "$script" ||
        fail "the $arr array is not expanded with the \${arr[@]+\"\${arr[@]}\"} guard"
    if grep -qF "in \"\${$arr[@]}\"" "$script"; then
        fail "the $arr array is expanded bare: an empty one is fatal under bash 3.2 and set -u"
    fi
done
ok "the arrays that can be empty carry the guard an old bash needs"

# --- 10. the refusals -------------------------------------------------------

run --dry-run
[ "$status" -eq 1 ] || fail "a run with no --to exited $status, not 1"
printf '%s\n' "$out" | grep -q 'never guesses' ||
    fail "a run with no --to did not say why: $out"
run --to "$case_dir/install" --from "$case_dir/build" --no-such-option
[ "$status" -eq 2 ] || fail "an unknown option exited $status, not 2"
run --to "$case_dir/nothing-here" --from "$case_dir/build"
[ "$status" -eq 1 ] || fail "a --to that is not a directory exited $status, not 1"
ok "the refusals are refusals, and they touch nothing"

printf 'test-replace-installed: ok (%d checks)\n' "$checks"
exit 0
