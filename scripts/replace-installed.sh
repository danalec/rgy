#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# replace-installed.sh -- put a fresh build over the installed binaries,
# and put the resident ones back.
#
# The daemon and the launcher are resident: on Windows they are two Task
# Scheduler tasks, on Linux a systemd user unit, on macOS a launchd agent.
# Their images are open while they run, and a copy over a running binary
# is refused by the platform. So the order is: stop, wait until the files
# are free, back the old ones up, copy, start, and ask the daemon a
# question.
#
# The stopping and the starting are `rgy-autostart`'s -- `stop`, `start`
# and `start --launcher`. This script does not know how a login entry is
# registered: the tool does, and a second answer to that question here
# would be an answer that can disagree with it.
#
# The tool that stops is the NEW one in `--from`, never the installed
# one: an install made before `stop` existed has no such command.
#
# What is replaced is what is in BOTH directories, with one exception, the
# `rgy` alias below. Nothing is added and nothing is removed, so a build
# directory cannot litter an install, and a binary the install does not
# have is not invented for it. A name the install has and the build cannot
# supply is left alone and said so in the plan. The five names the
# installer copies are the default; `--file` names others, and `--file` has
# no exception: it names a file of the build, and a file the build does not
# have is a refusal.
#
# `rgy` is not a build of its own: the release stages it as a link to
# `searchctl` (`build-release.sh`), and an install carries the bytes. So
# when the install has `rgy` and the build has only `searchctl`, the new
# `searchctl` is what `rgy` is copied from. Without that rule an install
# would be left with a new `searchctl` beside an old `rgy` -- the same
# program, two versions, and nothing said about it.
#
# The CPU is NOT compared, because it cannot be. `searchctl --cpu` answers
# for the MACHINE (it reads CPUID), not for the binary: every rgy binary
# on one machine prints the same word, so comparing the two would be a
# check that can never fail. What is checked instead is the thing that
# actually goes wrong: a build made for another CPU does not start here,
# so the new `searchctl` must answer `--cpu` before anything is touched.
# `--cpu`'s word is printed in the plan as information.
#
# A failure after the copy puts the backup back and starts the old
# binaries again. A machine left with half an install and no daemon is
# worse than one that was never touched. A daemon that is merely slow to
# answer is NOT a failure of the copy, so the timeout says what was
# measured and leaves the new binaries in place; `--restore` puts the old
# ones back. `--restore` starts the entries with the tool from `--from`
# when there is one, and with the installed tool otherwise: the binaries
# just put back are the OLD ones, and an old `rgy-autostart` has no
# `start --launcher`.
#
# Usage:
#   bash scripts/replace-installed.sh --to <install dir> [--from <dir>]
#        [--backup <dir>] [--timeout <seconds>] [--query <text>]
#        [--file <name>]... [--dry-run]
#   bash scripts/replace-installed.sh --restore <backup dir> --to <install dir>
#        [--from <dir>]
#
# Exit codes:
#   0  the binaries are replaced, the entries are started, and the daemon
#      answered
#   1  something failed; nothing was left half-done
#   2  the arguments are wrong

set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo_root="$(cd "$here/.." && pwd)"

. "$here/lib/options.sh"
. "$here/lib/digest.sh"

to_dir=""
from_dir="$repo_root/target/release"
backup_dir=""
timeout_s=900
query="Cargo.toml"
restore_dir=""
dry_run=0
file_list=()

if rgy_help_requested "$@"; then
    # The header is everything above `set -uo pipefail`; reading it by
    # shape and not by line number means a paragraph added to it cannot
    # leave the help printing half a sentence.
    awk '/^set -uo pipefail$/ { exit } NR > 1 { print }' "$0"
    exit 0
fi

rgy_read_options "dryrun=dry_run" \
                 "to=to_dir from=from_dir backup=backup_dir timeout=timeout_s query=query restore=restore_dir file=file_list[]" \
                 "" "$@"

say() { printf '%s\n' "$*"; }
fail() {
    printf 'replace-installed: %s\n' "$*" >&2
    exit 1
}

# --- the restore: the other half of a rollback ------------------------------

if [ -n "$restore_dir" ]; then
    [ -n "$to_dir" ] || fail "--restore needs --to as well: the backup is put back where it came from"
    [ -d "$restore_dir" ] || fail "there is no backup directory at $restore_dir"
    [ -d "$to_dir" ] || fail "there is no directory at $to_dir"
    restored=0
    for path in "$restore_dir"/*; do
        [ -f "$path" ] || continue
        name=$(basename "$path")
        cp -f "$path" "$to_dir/$name" || fail "cannot put $name back"
        say "restored: $name"
        restored=$((restored + 1))
    done
    [ "$restored" -gt 0 ] || fail "there is nothing in $restore_dir to put back"
    # The entries are started with the NEW tool when --from has one. The
    # binaries just put back are the old ones, and an old rgy-autostart
    # does not know `start --launcher`: asking it leaves the launcher
    # stopped and says nothing about it.
    starter=""
    for candidate in "$from_dir/rgy-autostart.exe" "$from_dir/rgy-autostart" \
                     "$to_dir/rgy-autostart.exe" "$to_dir/rgy-autostart"; do
        if [ -f "$candidate" ]; then
            starter="$candidate"
            break
        fi
    done
    [ -n "$starter" ] || fail "there is no rgy-autostart in $from_dir or in $to_dir: the entries cannot be started"
    say "starting what is registered, with $starter"
    "$starter" start || say "  the daemon's entry did not start"
    "$starter" start --launcher || say "  the launcher's entry did not start"
    say "the old binaries are back"
    exit 0
fi

# --- what is where ----------------------------------------------------------

[ -n "$to_dir" ] || fail "--to <install dir> is required: this script never guesses where the binaries live"
[ -d "$to_dir" ] || fail "there is no directory at $to_dir"
[ -d "$from_dir" ] || fail "there is no directory at $from_dir"

exe=""
if [ -f "$from_dir/rgy-autostart.exe" ]; then
    exe=".exe"
fi
tool="$from_dir/rgy-autostart$exe"
[ -f "$tool" ] || fail "there is no rgy-autostart in $from_dir: the stop and the start are the tool's, and an install cannot be replaced without it"

files=()    # the name in the install
sources=()  # the file in the build it is copied from
left=()     # a name the install has and the build cannot supply

if [ ${#file_list[@]} -eq 0 ]; then
    for base in searchd rgxy searchctl rgy rgy-autostart; do
        name=""
        for candidate in "$base$exe" "$base"; do
            if [ -f "$to_dir/$candidate" ]; then
                name="$candidate"
                break
            fi
        done
        [ -n "$name" ] || continue
        if [ -f "$from_dir/$name" ]; then
            files+=("$name")
            sources+=("$name")
            continue
        fi
        # `rgy` is the release's link to `searchctl`: a build directory has
        # the link's target and not the link, while an install carries the
        # bytes. Copying the new searchctl over rgy is what staging does.
        if [ "$base" = "rgy" ]; then
            alias_source=""
            for candidate in "searchctl$exe" "searchctl"; do
                if [ -f "$from_dir/$candidate" ]; then
                    alias_source="$candidate"
                    break
                fi
            done
            if [ -n "$alias_source" ]; then
                files+=("$name")
                sources+=("$alias_source")
                continue
            fi
        fi
        left+=("$name")
    done
else
    for name in "${file_list[@]}"; do
        [ -f "$from_dir/$name" ] || fail "there is no $name in $from_dir"
        [ -f "$to_dir/$name" ] || fail "there is no $name in $to_dir: this script replaces, it does not add"
        files+=("$name")
        sources+=("$name")
    done
fi
[ ${#files[@]} -gt 0 ] || fail "nothing in $from_dir is also in $to_dir: there is nothing to replace"

# --- does the new build start here, and what does the daemon answer on -----

# `--cpu` answers for the MACHINE and not for the binary, so the two sides
# of a copy can never disagree about it and comparing them would be a check
# that cannot fail. What can go wrong is a build made for another CPU: it
# does not start. So the new searchctl has to answer before anything is
# touched, and its word is printed as what it is -- information.
cpu_word=""
if [ -f "$from_dir/searchctl$exe" ]; then
    cpu_word=$("$from_dir/searchctl$exe" --cpu 2>/dev/null | tr -d '\r')
    [ -n "$cpu_word" ] || fail "the new searchctl does not answer --cpu: it does not start on this machine, so nothing was touched"
fi

# The endpoint is read from the tool's own report: the registered command
# line names it, and the tool is what knows how to read a registration.
endpoint=$("$tool" doctor 2>/dev/null | awk '/^listens:/ { print $2; exit }' | tr -d '\r')
case "$endpoint" in
    ""|unknown)
        fail "the registered entry names no transport, so a daemon that answers cannot be told from one that does not; nothing was touched"
        ;;
esac

stamp=$(date +%Y%m%d-%H%M%S)
[ -n "$backup_dir" ] || backup_dir="$to_dir/.rgy-backup-$stamp"

# --- the plan ---------------------------------------------------------------

say "plan:"
say "  from:     $from_dir"
say "  to:       $to_dir"
say "  endpoint: $endpoint"
say "  cpu:      this machine runs ${cpu_word:-unknown} (searchctl --cpu answers for the machine, not for the build)"
say "  backup:   $backup_dir"
for i in "${!files[@]}"; do
    name="${files[$i]}"
    source_name="${sources[$i]}"
    if [ "$source_name" = "$name" ]; then
        say "  replace:  $name  $(rgy_sha256 "$to_dir/$name") -> $(rgy_sha256 "$from_dir/$source_name")"
    else
        say "  replace:  $name  $(rgy_sha256 "$to_dir/$name") -> $(rgy_sha256 "$from_dir/$source_name")  (from $source_name: $name is its install-side name)"
    fi
done
for name in ${left[@]+"${left[@]}"}; do
    say "  left:     $name  (the install has it and the build does not; it is not touched)"
done

if [ "$dry_run" -eq 1 ]; then
    say "dry run: nothing was touched"
    exit 0
fi

# --- stop -------------------------------------------------------------------

say ""
say "stopping what is registered"
stop_out=$("$tool" stop 2>&1)
stop_status=$?
printf '%s\n' "$stop_out"
case "$stop_status" in
    0) say "the entries are stopped and their binaries are free" ;;
    1) say "nothing is registered under those names; if something still holds the files, the copy says so" ;;
    2) fail "something still holds a registered binary: nothing was copied" ;;
    3) fail "the stop was refused: the entries are still there, and nothing was copied" ;;
    *) fail "rgy-autostart stop failed with status $stop_status: nothing was copied" ;;
esac

# --- back up, copy, verify --------------------------------------------------

copied=()

rollback() {
    say ""
    say "rolling back: $1"
    # `copied` is empty when the FIRST copy was the one refused, and an
    # empty array expanded bare is a fatal unbound variable under bash 3.2
    # with `set -u` -- the /bin/bash of macOS. A rollback that died there
    # would leave the install half done and no entry started, which is the
    # one thing this function exists to prevent.
    for name in ${copied[@]+"${copied[@]}"}; do
        if cp -f "$backup_dir/$name" "$to_dir/$name" 2>/dev/null; then
            say "  put back: $name"
        else
            say "  COULD NOT put back: $name"
        fi
    done
    "$tool" start >/dev/null 2>&1 || say "  the daemon's entry did not start"
    "$tool" start --launcher >/dev/null 2>&1 || say "  the launcher's entry did not start"
    say "the old binaries are back; the backup is at $backup_dir"
    exit 1
}

mkdir -p "$backup_dir" || fail "cannot create $backup_dir: nothing was copied"
for name in "${files[@]}"; do
    cp -p "$to_dir/$name" "$backup_dir/$name" || fail "cannot back up $name: nothing was copied"
done
say ""
say "backup: $backup_dir"

for i in "${!files[@]}"; do
    name="${files[$i]}"
    source_name="${sources[$i]}"
    if ! cp -f "$from_dir/$source_name" "$to_dir/$name"; then
        rollback "the copy of $name was refused (something holds the file)"
    fi
    copied+=("$name")
    want=$(rgy_sha256 "$from_dir/$source_name") || rollback "cannot read the digest of the new $source_name"
    got=$(rgy_sha256 "$to_dir/$name") || rollback "cannot read the digest of the copied $name"
    if [ "$want" != "$got" ]; then
        rollback "$name does not have the digest of the build it was copied from ($want vs $got)"
    fi
    say "replaced: $name  $got"
done

# --- start ------------------------------------------------------------------

say ""
say "starting what was stopped"
"$tool" start
daemon_start=$?
"$tool" start --launcher
launcher_start=$?
[ "$daemon_start" -eq 0 ] || [ "$daemon_start" -eq 1 ] || rollback "the daemon's entry did not start (status $daemon_start)"
[ "$launcher_start" -eq 0 ] || [ "$launcher_start" -eq 1 ] || rollback "the launcher's entry did not start (status $launcher_start)"

# --- ask the daemon ---------------------------------------------------------

say ""
say "asking the daemon on $endpoint (up to ${timeout_s}s)"
deadline=$(( $(date +%s) + timeout_s ))
answered=0
last_out=""
while [ "$(date +%s)" -lt "$deadline" ]; do
    # The question is asked in English. The sentences this script reads
    # are English ones -- "the name search failed", "no connection to the
    # daemon" -- and `rgxy` says them in the language the environment asks
    # for (`RGY_LANG`, then `LC_ALL`, then `LANG`). A machine whose locale
    # is Portuguese answers in Portuguese, the sentences here are not
    # found, and a daemon that never opened its pipe is read as an answer.
    # So the language is named, and the sentences the script matches are
    # the ones it gets.
    last_out=$(RGY_LANG=en "$to_dir/rgxy$exe" --query "$query" --limit 1 --endpoint "$endpoint" 2>&1)
    status=$?
    # An answer is an answer, whatever it says: a match is status 0 and no
    # match is status 1, and both mean the daemon is there and talking. A
    # failure says so in words, and that is the case this waits out.
    if [ "$status" -eq 0 ] || [ "$status" -eq 1 ]; then
        case "$last_out" in
            *"the name search failed"*|*"no connection to the daemon"*) ;;
            *)
                answered=1
                break
                ;;
        esac
    fi
    sleep 5
done

if [ "$answered" -ne 1 ]; then
    say "the binaries are replaced and the entries are started, but the daemon did not answer in ${timeout_s}s"
    say "  the last thing rgxy said: $last_out"
    say "  the backup is at $backup_dir"
    say "  to put the old binaries back:"
    say "    bash scripts/replace-installed.sh --restore $backup_dir --to $to_dir"
    exit 1
fi

say ""
say "done: ${#files[@]} binaries replaced, the entries are started, and the daemon answered"
say "backup: $backup_dir"
exit 0
