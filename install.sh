#!/usr/bin/env bash
# install.sh -- install rgy on Linux, macOS and FreeBSD.
#
# The unix counterpart of install.ps1.
#
#   curl -fsSL https://raw.githubusercontent.com/danalec/rgy/main/install.sh | bash
#   bash install.sh --install-dir /usr/local/bin
#   bash install.sh --version rgy-v0.9.4
#   bash install.sh --activate
#   bash install.sh --build avx2
#   bash install.sh --no-path
#   bash install.sh --uninstall
#
# Downloads the rgy release tarball, verifies its SHA256, atomically installs
# the four binaries (searchctl, searchd, rgy-autostart, rgxy) plus the `rgy`
# alias into the install directory, updates the user's PATH (bash, zsh, fish,
# POSIX profile), installs desktop/icon/MIME integration for `rgxy` on Linux
# and FreeBSD, and registers the daemon (and optional GUI launcher) to start
# at login. On Linux x86_64, glibc vs musl is auto-detected; Wayland sessions
# (including COSMIC) run `rgxy` natively without XWayland.
#
# The daemon's entry is the form THIS MACHINE'S service manager reads, and
# the tool detects it rather than being told: a systemd user unit, an OpenRC
# or SysV script in /etc/init.d, a runit service in /etc/sv, or -- where the
# manager has no user mode and this script was not run as root -- the desktop
# session's own entry. One installer, every distro, and the tool prints which
# form it wrote and why. A machine whose service is root's says so, with the
# one command that would install it (`sudo rgy-autostart install`).
#
# --activate is the post-install option: it registers the daemon and starts
# it now (Windows: the Windows twin runs the logon task with `schtasks
# /Run`), and downloads nothing. A package manager (Scoop, AUR, an
# extracted archive, crates.io) puts the binaries on the PATH but never
# runs this installer, so the daemon is neither registered nor running
# after those installs -- this switch is the one command that turns it on.
# It is the same action the end of a normal install takes, so an install
# that was made with --no-autostart, or an `rgy-autostart uninstall`, is
# put back with the same words and the same result. It is re-runnable: the
# registration is idempotent.
#
# On Linux and FreeBSD, a normal install and --activate also register
# Alt+Space as the COSMIC global shortcut for `rgxy --toggle` when COSMIC is
# installed or running. The registration goes through
# `rgxy --register-shortcut alt+space`, which adds the one entry to COSMIC's
# user shortcuts map and leaves every other shortcut as it was. A combo
# already taken by another action is reported and left alone. --no-shortcut
# leaves the compositor's shortcuts untouched.
#
# --uninstall takes out exactly what install put in: the login entries,
# the COSMIC shortcut entry, the copied files and the PATH block. It
# removes no directory it did not create, and no file install did not put
# there. The same URL installs and uninstalls, so there is no second script
# to keep in step with this one.
#
# --build picks the build that is put in place -- auto, portable, avx2 or
# znver4 -- and the default is auto. The x86_64 Linux archive carries all
# three: the portable build at its root, which every x86_64 CPU runs, and the
# two tuned ones under avx2/ and znver4/, which do not start on a CPU without
# their instructions. Nobody can be asked which one theirs is, so auto asks
# the portable binary -- `searchctl --cpu` is one word, and it is the build
# this machine runs -- and installs that one. A machine that runs neither of
# the tuned builds, an archive that does not carry them (every archive but
# the x86_64 one), or a binary that does not answer the question gets the
# portable build, and the install says which build it put in place and why.
#
# The digest is PINNED HERE, exactly as install.ps1 pins the Windows zip.
# That is the whole point of a pin: the installer carries the digest of the
# artifact it is allowed to install, so a tampered or substituted download
# is refused before anything is unpacked.
#
# The pins are release data, and the release owns them: scripts/publish-release.sh
# rewrites them from the artifacts it has just built, and refuses to finish
# if the rewrite did not move. A hand-maintained table is a table that is
# wrong on the day after the release.
#
# There is one pin per platform and architecture, because they decide the
# archive: an aarch64 machine does not run the x86_64 binary without an
# emulator, and an installer that hands it one installs something that will
# not start.
#
# The pins below are the real digests of the archives this release
# carries: each was built and smoked on the runner that has its platform,
# and `scripts/publish-release.sh` rewrote these lines from the combined
# SHA256SUMS the CI run produced. The installer still refuses a zero
# placeholder by name before it downloads anything, so a future release
# whose archives are not built yet cannot hand out something it cannot
# vouch for. A digest left over from an earlier tag would refuse every
# download of the new one.
#
# The options, the digest and the refusal are the tree's own
# (scripts/lib/options.sh and scripts/lib/digest.sh), so that this script
# and its .ps1 twin answer the same question the same way. The helpers
# live in the tree, and the installer is also run from a URL -- piped
# straight into a shell, where there is no tree to read them from -- so
# they are used when they are there, and the same behaviour is spelled out
# here when they are not.
set -u

# The tag of the release that ships the binary archives: the crates carry
# three numbers (0.1.10) and the release carries a fourth (0.1.10.5), which
# is the fix count of the line. An installer that names another tag downloads
# another release's archives and refuses them on the digest pinned below.
version="rgy-v0.9.4"
install_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
base_url="https://github.com/danalec/rgy/releases/download"
skip_checksum=0
no_autostart=0
no_launcher=0
no_shortcut=0
no_path=0
# The document rule's state, assigned where the rule is used: the record
# file, and whether the folder already holds rgy's programs (an
# installation). Initialized here because `set -u` refuses an unset one.
doc_record=""
doc_installation=0
activate=0
uninstall=0
dry_run=0
yes=0
# Daemon mode: "" (default/interactive), "live", "on-demand" (0 MB at boot), or "cli" (zero daemon).
mode=""
# The COSMIC shortcut registered on a COSMIC session: the launcher's own
# Alt+Space toggle, bound through COSMIC's user shortcuts map.
shortcut_combo="alt+space"
# The build that is put in place: the one this machine runs (auto), or one
# named by the caller.
build="auto"

# The digests of the archives this installer is allowed to install.
#
# The digest is uppercase hex, and it is rewritten in place by
# scripts/publish-release.sh -- so the shape of these lines is part of the
# contract, not a formatting choice.
expected_linux_x86_64="2BE4005745A2926F14D65CB86283A3605E3FC9C5748CC306C161A3D58A1BE9F1"
expected_linux_x86_64_musl="2F802151B6D2F9A81FF40C271A5A4787F65D9C45B4B3A2FDE4DBC101CA8116C2"
expected_linux_aarch64="95D9F6516FF0D76F35DC01456CD223EB7B4A69F7B754333C772025DA8B8E2C36"
expected_macos_x86_64="1D32E75C4F0A447A9AC1A1CED843A00AA5C56C1A44916F2BC1228C0FAB0A1718"
expected_macos_aarch64="933712D0874A0ECF8CC7DAB0B69A80A3317962E216B68921A2E9BFCA786A81CD"
expected_freebsd_x86_64="D3FD45C825290A3A78F3A486C73845AFEFED8F9781AC9A6B9ACB94AEC2EBD51F"

# The pin of an archive nobody has published yet.
placeholder="0000000000000000000000000000000000000000000000000000000000000000"

# The tree this installer was run from, when it was run from a checkout.
#
# The path is only a hint. Piped into a shell there is no checkout, and
# `dirname` of the shell's own name is the directory the shell was started
# in -- which is a checkout only by accident.
here=$(cd "$(dirname "$0")" 2> /dev/null && pwd 2> /dev/null) || here=""

# The options, read by the helper the two twins share.
#
# The vocabulary is the tree's: the long spelling and the PowerShell one
# are the same option, and an option neither of them knows is refused with
# the tree's words and the tree's exit code.
#
# The fallback is the helper's own loop with the table lookup spelled out,
# for the run that has no tree to read the helper from. It refuses the same
# way, and it takes the same tables.
if [ -n "$here" ] && [ -f "$here/scripts/lib/options.sh" ]; then
    . "$here/scripts/lib/options.sh"
else
    rgy_read_options() {
        local _switches="$1" _values="$2" _positionals="$3"
        shift 3
        local _arg _name _value _has_value _key _var _entry
        while [ $# -gt 0 ]; do
            _arg="$1"
            shift
            _name="$_arg"
            _value=""
            _has_value=0
            case "$_name" in
                *:*)
                    # The value is the tail of the argument as it was
                    # written, read before the name loses the tail itself:
                    # the helper reads it from the whole token, and a value
                    # taken from the truncated name would be the name
                    # (`--version:x` would set version to `--version`).
                    _value="${_arg#*:}"
                    _name="${_name%%:*}"
                    _has_value=1
                    ;;
            esac
            # The name with the dashes and the case off.
            _key=$(printf '%s' "$_name" | tr 'A-Z' 'a-z')
            _key="${_key//-/}"
            _key="${_key//_/}"
            _var=""
            for _entry in $_switches; do
                [ "${_entry%%=*}" = "$_key" ] && _var="${_entry#*=}"
            done
            if [ -n "$_var" ]; then
                if [ "$_has_value" -eq 1 ]; then
                    echo "unknown option: $_arg" >&2
                    exit 2
                fi
                eval "$_var=1"
                continue
            fi
            _var=""
            for _entry in $_values; do
                [ "${_entry%%=*}" = "$_key" ] && _var="${_entry#*=}"
            done
            if [ -n "$_var" ]; then
                if [ "$_has_value" -eq 0 ]; then
                    if [ $# -lt 1 ]; then
                        echo "option $_arg needs a value" >&2
                        exit 2
                    fi
                    _value="$1"
                    shift
                fi
                eval "$_var=\$_value"
                continue
            fi
            # Not an option, and not a name this script knows. The
            # installers take no positional argument, so every one of them
            # is a name the script does not know.
            echo "unknown option: $_arg" >&2
            exit 2
        done
    }
fi

# The digest of the archive, asked of the tree's helper.
#
# The installer runs on the user's machine, and the user's machine is not
# necessarily the one the release was built on: Linux has `sha256sum` and
# macOS has `shasum -a 256` and no `sha256sum` at all. A script that calls
# the tool of one platform gets an empty digest on the other one and
# refuses a perfect archive with a message that says the digest does not
# match. The helper asks the machine what it has.
if [ -n "$here" ] && [ -f "$here/scripts/lib/digest.sh" ]; then
    . "$here/scripts/lib/digest.sh"
else
    rgy_sha256() {
        if command -v sha256sum > /dev/null 2>&1; then
            sha256sum "$1" | cut -d' ' -f1
        elif command -v sha256 > /dev/null 2>&1; then
            # FreeBSD's base tool: -q prints the hex and nothing else. The
            # helper in scripts/lib/digest.sh asks for it the same way, so the
            # URL-piped run and the checkout run answer alike on FreeBSD.
            sha256 -q "$1" | cut -d' ' -f1
        elif command -v shasum > /dev/null 2>&1; then
            shasum -a 256 "$1" | cut -d' ' -f1
        else
            echo "no sha256 tool on this machine: neither sha256sum, sha256 nor shasum" >&2
            return 1
        fi
    }
fi

rgy_read_options "skipchecksum=skip_checksum noautostart=no_autostart nolauncher=no_launcher noshortcut=no_shortcut nopath=no_path activate=activate uninstall=uninstall dryrun=dry_run yes=yes" \
                 "installdir=install_dir baseurl=base_url version=version build=build mode=mode" "" "$@"

# Refused before anything is touched: every path below starts from the
# install directory, and an empty one names no folder at all.
if [ -z "$install_dir" ]; then
    echo "--install-dir is empty: name the folder rgy goes into, or comes out of" >&2
    exit 2
fi

# A build that does not exist is refused before anything else, with the
# parser's exit code: it is an option value the script does not know. The
# value is folded to lower case first, the way the .ps1 twin folds it, so
# that `--build AVX2` is the same build as `--build avx2` on both.
build=$(printf '%s' "$build" | tr 'A-Z' 'a-z')
case "$build" in
    auto|portable|avx2|znver4) ;;
    *)
        echo "unknown build: $build (auto, portable, avx2 or znver4)" >&2
        exit 2
        ;;
esac

mode=$(printf '%s' "$mode" | tr 'A-Z' 'a-z')
case "$mode" in
    ""|live|on-demand|cli) ;;
    *)
        echo "unknown mode: $mode (live, on-demand or cli)" >&2
        exit 2
        ;;
esac
if [ "$mode" = "cli" ]; then
    no_autostart=1
fi

# Whether the document at <rel> -- a path relative to the install
# directory, `README.md` or `docs/<rel>` -- is rgy's. It is rgy's when the
# previous record names it, or when there is no record and the folder was
# already an installation: a folder that holds rgy's programs got its
# documents from an install older than the record, and those must upgrade
# silently. Measured on 2026-12-26, on both hosts: an install into a
# folder that held the user's own README.md, LICENSE and COPYING
# overwrote all three without a word. The state is `doc_record` and
# `doc_installation`, assigned before anything is copied or taken out;
# install and uninstall share this one rule.
rgy_doc_is_ours() {
    local rel="$1"
    if [ -f "$doc_record" ]; then
        grep -F -x -q -e "$rel" "$doc_record" && return 0
        return 1
    fi
    [ "$doc_installation" -eq 1 ]
}

# Take out the file a record line names, when it is there as a file or a
# link, and answer 1; answer 0 when it is not there, or when the line is
# not the install's: a path that is absolute or climbs with `..` is never
# followed, because the record is a file the user can edit. Used by the
# uninstall and by the install's upgrade step, so the rule is written
# once.
rgy_remove_doc_file() {
    local dir="$1" rel="$2"
    case "$rel" in
        "") echo 0; return 0 ;;
        /*) echo 0; return 0 ;;
    esac
    case "/$rel/" in
        */../*) echo 0; return 0 ;;
    esac
    if [ -f "$dir/$rel" ] || [ -L "$dir/$rel" ]; then
        rm -f "$dir/$rel" && echo 1 || echo 0
    else
        echo 0
    fi
}

# Try the folders a set of record lines sat in, deepest first, each only
# once it is empty, and `docs` itself last. Only the folders under `docs`
# are tried -- a root document sat in the install directory, which is
# never removed -- and a line that is absolute or climbs with `..` is
# skipped, as in `rgy_remove_doc_file`. Lines come in on stdin; used by
# the uninstall and by the install's upgrade step, so the rule is written
# once.
rgy_remove_doc_folders() {
    local dir="$1"
    while IFS= read -r rel; do
        [ -n "$rel" ] || continue
        case "$rel" in
            /*) continue ;;
        esac
        case "/$rel/" in
            */../*) continue ;;
        esac
        case "$rel" in
            docs/*) ;;
            *) continue ;;
        esac
        folder=$(dirname "$rel")
        while [ "$folder" != "docs" ] && [ "$folder" != "." ]; do
            printf '%s\n' "$folder"
            folder=$(dirname "$folder")
        done
    done |
        awk '!seen[$0]++' |
        awk 'NF { print length($0), $0 }' |
        sort -rn |
        cut -d' ' -f2- |
        while IFS= read -r folder; do
            rmdir "$dir/$folder" 2>/dev/null || true
        done
    rmdir "$dir/docs" 2>/dev/null || true
}

# --uninstall takes out exactly what install put in.
#
# The install is four things: the login entries, the binaries and documents
# copied into the install directory, the alias, and the two-line PATH block
# appended to the profile. The uninstall reverses those four and nothing
# else: it never removes the install directory itself, because on unix that
# directory is shared with everything else the user put in ~/.local/bin.
#
# The autostart tool removes both entries in one call -- the daemon's and
# the launcher's -- and says so in its own words. A missing tool is not an
# error: an install with --no-autostart wrote no entries to remove.
#
# A folder that holds none of rgy's programs is not an installation, and
# nothing in it is the installer's. Measured on 2026-12-26: asked to
# uninstall from a folder that never held rgy, the uninstall took its `docs`
# folder whole -- the user's own, subfolders and all -- swept the desktop
# entry out of the data home with it, said "Uninstalled rgy" and exited 0.
# The home directory is an installation like any other when it holds the
# programs, and its own files stay because of the record -- which names
# the root documents too, not only the docs tree; an empty --install-dir
# is refused before anything is touched. An install older than the record
# has no record: its root documents go by the names the old installers
# copied, and its docs folder is left alone and said so.
rgy_uninstall() {
    dir="$1"
    doc_record="$dir/.rgy-installed-docs"

    # The same installation note the install takes, through the same rule:
    # a folder that holds none of rgy's programs is not an installation.
    doc_installation=0
    for f in searchctl searchd rgy-autostart rgxy rgy; do
        if [ -e "$dir/$f" ] || [ -L "$dir/$f" ]; then
            doc_installation=1
        fi
    done
    if [ "$doc_installation" -eq 0 ]; then
        echo "No rgy in $dir, so nothing was removed." >&2
        return 1
    fi

    if [ -x "$dir/rgy-autostart" ]; then
        "$dir/rgy-autostart" uninstall
        code=$?
        if [ "$code" -eq 0 ]; then
            echo "The login entries were removed."
        else
            echo "The login entries could not be removed (see above)." >&2
        fi
    else
        echo "No rgy-autostart in $dir; no login entries to remove."
    fi

    rgy_unregister_shortcut "$dir" || true
    rgy_unregister_desktop "$dir" || true

    removed=0
    for f in searchctl searchd rgy-autostart rgxy rgy; do
        if [ -e "$dir/$f" ] || [ -L "$dir/$f" ]; then
            rm -f "$dir/$f" && removed=$((removed + 1))
        fi
    done

    if [ -f "$doc_record" ]; then
        # The documents go by the record: each line that is a file or a
        # link comes out, then the folders of the `docs/...` lines,
        # deepest first and only when empty, then `docs` itself, then the
        # record file.
        ndocs=0
        while IFS= read -r rel; do
            [ -n "$rel" ] || continue
            n=$(rgy_remove_doc_file "$dir" "$rel")
            ndocs=$((ndocs + n))
        done < "$doc_record"
        rgy_remove_doc_folders "$dir" < "$doc_record"
        rm -f "$doc_record"
        echo "Removed $ndocs documents from $dir."
        # What the record does not name stays, and is said: measured on
        # 2026-12-26, on both hosts -- after an upgrade from an
        # installation older than the record, the uninstall left
        # docs/release-0.9.0.md and docs/tui.md behind and said only how
        # many documents it removed. The no-record case below keeps its
        # own sentence on stderr. The noun follows the count -- measured
        # on 2026-12-26: with one user file under docs both twins printed
        # "1 files".
        if [ -d "$dir/docs" ]; then
            left=$(find "$dir/docs" -type f | wc -l | tr -d ' ')
            word=files
            if [ "$left" -eq 1 ]; then
                word=file
            fi
            echo "The folder $dir/docs still holds $left $word this install has no" \
                "record of; they were left alone."
        fi
    else
        # No record: an install older than the record. The root documents
        # go by name -- only the names installers before the record
        # copied, never PRIVACY.md -- each taken only when the shared rule
        # says it is rgy's (no record, and the folder is an installation,
        # or the uninstall would have refused above), and the docs folder
        # is left alone and said so.
        for f in README.md MANUAL.md FORMATS.md COPYING NOTICE LICENSE LICENSE-COMMERCIAL; do
            if rgy_doc_is_ours "$f"; then
                if [ -e "$dir/$f" ] || [ -L "$dir/$f" ]; then
                    rm -f "$dir/$f" && removed=$((removed + 1))
                fi
            fi
        done
        if [ -d "$dir/docs" ]; then
            echo "The folder $dir/docs was left alone: this install has no record" \
                "of what was put in it." >&2
        fi
    fi
    echo "Removed $removed rgy files from $dir."

    # The exact lines install appended, and only those. A profile that
    # carries a different line mentioning rgy is a profile the user wrote,
    # and taking it out would remove a PATH they still need.
    if [ "$no_path" -eq 1 ]; then
        echo "The PATH was left alone (--no-path)."
    else
        case "${SHELL:-}" in
            */fish|*/fish-*)
                profile="${XDG_CONFIG_HOME:-$HOME/.config}/fish/config.fish"
                if [ -f "$profile" ] && grep -F -x -q -e "fish_add_path \"$dir\"" "$profile"; then
                    tmp_profile=$(mktemp)
                    grep -F -x -v -e '# rgy' -e "fish_add_path \"$dir\"" \
                        "$profile" > "$tmp_profile" || true
                    cat "$tmp_profile" > "$profile"
                    rm -f "$tmp_profile"
                    echo "Removed the rgy PATH block from $profile."
                else
                    echo "No rgy PATH block in $profile."
                fi
                ;;
            *)
                case "${SHELL:-}" in
                    */zsh|*/zsh-*|*/zsh[0-9]*) profile="$HOME/.zshrc" ;;
                    */bash|*/bash-*)           profile="$HOME/.bashrc" ;;
                    *)                         profile="$HOME/.profile" ;;
                esac
                if [ -f "$profile" ] && grep -F -x -q -e "export PATH=\"$dir:\$PATH\"" \
                    "$profile"; then
                    tmp_profile=$(mktemp)
                    grep -F -x -v -e '# rgy' -e "export PATH=\"$dir:\$PATH\"" \
                        "$profile" > "$tmp_profile" || true
                    cat "$tmp_profile" > "$profile"
                    rm -f "$tmp_profile"
                    echo "Removed the rgy PATH block from $profile."
                else
                    echo "No rgy PATH block in $profile."
                fi
                ;;
        esac
    fi
    echo "Uninstalled rgy from $dir."
}

# True on musl-based Linux systems (e.g. Alpine, Void musl, Chimera) where glibc binaries cannot load.
rgy_is_musl() {
    local ldd_out f
    if command -v ldd > /dev/null 2>&1; then
        ldd_out=$(ldd --version 2>&1 || true)
        if printf '%s' "$ldd_out" | grep -qi 'musl'; then
            return 0
        fi
        if printf '%s' "$ldd_out" | grep -qiE 'glibc|gnu libc|free software foundation'; then
            return 1
        fi
    fi
    if command -v getconf > /dev/null 2>&1 && getconf GNU_LIBC_VERSION > /dev/null 2>&1; then
        return 1
    fi
    for f in /lib/ld-musl-*.so* /usr/lib/ld-musl-*.so*; do
        [ -e "$f" ] && return 0
    done
    for f in /lib64/ld-linux-*.so* /usr/lib64/ld-linux-*.so* /lib/ld-linux-*.so* \
             /usr/lib/ld-linux-*.so* /lib/*-linux-gnu/libc.so.6 /usr/lib/*-linux-gnu/libc.so.6; do
        [ -e "$f" ] && return 1
    done
    return 0
}

rgy_xdg_data_home() {
    case "${XDG_DATA_HOME:-}" in
        /*) printf '%s' "$XDG_DATA_HOME" ;;
        *)  printf '%s' "$HOME/.local/share" ;;
    esac
}

rgy_xdg_config_home() {
    case "${XDG_CONFIG_HOME:-}" in
        /*) printf '%s' "$XDG_CONFIG_HOME" ;;
        *)  printf '%s' "$HOME/.config" ;;
    esac
}

# Install desktop entry, icon, MIME association, man pages, and shell completions on Linux/FreeBSD.
rgy_register_desktop() {
    local stage_dir="$1"
    local dir="$2"
    case "$(uname -s)" in
        Linux|FreeBSD) ;;
        *) return 0 ;;
    esac
    local data_home cfg_home assoc_done=0 escaped_exe
    data_home=$(rgy_xdg_data_home)
    cfg_home=$(rgy_xdg_config_home)
    if [ -x "$dir/rgxy" ]; then
        if "$dir/rgxy" --register-file-assoc > /dev/null 2>&1; then
            echo "Registered rgxy desktop entry, icon, and MIME associations."
            assoc_done=1
        fi
    fi
    if [ "$assoc_done" -eq 0 ] && [ -f "$stage_dir/packaging/linux/rgxy.desktop" ]; then
        mkdir -p "$data_home/applications" "$data_home/mime/packages" \
                 "$data_home/icons/hicolor/256x256/apps" \
                 "$data_home/icons/hicolor/scalable/mimetypes"
        escaped_exe=$(printf '%s' "$dir/rgxy" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/\$/\\$/g' -e 's/`/\\`/g')
        awk -v exec_line="Exec=\"$escaped_exe\" --show %U" '
            /^Exec=rgxy --show %U$/ { print exec_line; next }
            { print }
        ' "$stage_dir/packaging/linux/rgxy.desktop" > "$data_home/applications/rgxy.desktop"
        cp "$stage_dir/packaging/linux/rgxy.png" "$data_home/icons/hicolor/256x256/apps/rgxy.png"
        cp "$stage_dir/packaging/linux/rgy-tabfilter.xml" "$data_home/mime/packages/rgy-tabfilter.xml"
        cp "$stage_dir/packaging/linux/rgy-tabfilter.svg" "$data_home/icons/hicolor/scalable/mimetypes/application-x-rgy-tabfilter.svg"
        command -v update-mime-database > /dev/null 2>&1 && update-mime-database "$data_home/mime" > /dev/null 2>&1 || true
        command -v gtk-update-icon-cache > /dev/null 2>&1 && gtk-update-icon-cache "$data_home/icons/hicolor" > /dev/null 2>&1 || true
        command -v update-desktop-database > /dev/null 2>&1 && update-desktop-database "$data_home/applications" > /dev/null 2>&1 || true
        echo "Installed rgxy desktop entry, icon, and MIME definitions in $data_home."
    fi
    if [ -d "$stage_dir/packaging/linux/man" ]; then
        mkdir -p "$data_home/man/man1"
        cp "$stage_dir/packaging/linux/man/"*.1 "$data_home/man/man1/" 2>/dev/null || true
    fi
    if [ -d "$stage_dir/packaging/linux/completions" ]; then
        mkdir -p "$data_home/bash-completion/completions" "$data_home/zsh/site-functions" "$cfg_home/fish/completions"
        cp "$stage_dir/packaging/linux/completions/rgy.bash" "$data_home/bash-completion/completions/rgy" 2>/dev/null || true
        cp "$stage_dir/packaging/linux/completions/_rgy" "$data_home/zsh/site-functions/_rgy" 2>/dev/null || true
        cp "$stage_dir/packaging/linux/completions/rgy.fish" "$cfg_home/fish/completions/rgy.fish" 2>/dev/null || true
    fi
    return 0
}

# Remove desktop entry, icon, MIME association, man pages, and completions installed for `rgxy`.
rgy_unregister_desktop() {
    local dir="$1"
    case "$(uname -s)" in
        Linux|FreeBSD) ;;
        *) return 0 ;;
    esac
    local data_home cfg_home
    data_home=$(rgy_xdg_data_home)
    cfg_home=$(rgy_xdg_config_home)
    if [ -x "$dir/rgxy" ]; then
        "$dir/rgxy" --unregister-file-assoc > /dev/null 2>&1 || true
    fi
    rm -f "$data_home/applications/rgxy.desktop" \
          "$data_home/mime/packages/rgy-tabfilter.xml" \
          "$data_home/icons/hicolor/256x256/apps/rgxy.png" \
          "$data_home/icons/hicolor/scalable/mimetypes/application-x-rgy-tabfilter.svg" \
          "$data_home/man/man1/rgy.1" \
          "$data_home/man/man1/searchd.1" \
          "$data_home/man/man1/rgxy.1" \
          "$data_home/man/man1/rgy-autostart.1" \
          "$data_home/bash-completion/completions/rgy" \
          "$data_home/zsh/site-functions/_rgy" \
          "$cfg_home/fish/completions/rgy.fish"
    command -v update-mime-database > /dev/null 2>&1 && update-mime-database "$data_home/mime" > /dev/null 2>&1 || true
    command -v update-desktop-database > /dev/null 2>&1 && update-desktop-database "$data_home/applications" > /dev/null 2>&1 || true
    return 0
}

# Print a concise note when optional runtime libraries/tools for `rgxy` are missing.
rgy_report_optional_deps() {
    case "$(uname -s)" in
        Linux|FreeBSD) ;;
        *) return 0 ;;
    esac
    local missing=""
    local has_lib
    has_lib() {
        local soname="$1"
        if command -v ldconfig > /dev/null 2>&1 && ldconfig -p 2>/dev/null | grep -qF "$soname"; then
            return 0
        fi
        for d in /usr/lib /usr/lib64 /lib /lib64 /usr/lib/x86_64-linux-gnu /usr/lib/aarch64-linux-gnu /usr/local/lib; do
            if [ -e "$d/$soname" ]; then
                return 0
            fi
        done
        return 1
    }
    has_lib "libfreetype.so.6" || missing="$missing freetype2(crisp fonts)"
    if [ -n "${WAYLAND_DISPLAY:-}" ]; then
        has_lib "libxkbcommon.so.0" || missing="$missing libxkbcommon(Wayland keyboard)"
        command -v wl-copy > /dev/null 2>&1 && command -v wl-paste > /dev/null 2>&1 || missing="$missing wl-clipboard(Wayland clipboard)"
    fi
    command -v zenity > /dev/null 2>&1 || command -v kdialog > /dev/null 2>&1 || missing="$missing zenity/kdialog(CAS file dialogs)"
    command -v xdg-open > /dev/null 2>&1 || missing="$missing xdg-utils(open/reveal)"
    if [ -n "$missing" ]; then
        echo "Optional runtime extras not detected:$missing"
        echo "Run 'rgxy --doctor' anytime to inspect stores, daemon, and Wayland status."
    fi
}

# Register and arm the daemon on an install that is already in place.
#
# This is the post-install activation and the last step of a normal install,
# and it is ONE function so the two answer the same question the same way:
# no download, no PATH edit, no copy -- just `rgy-autostart install`. The
# tool is looked for next to where the install put it first, and on the PATH
# second, because a package manager put the binaries on the PATH and not in
# $install_dir, and that install still has a daemon to activate.
#
# On Linux and macOS `rgy-autostart install` both writes the login entry
# and starts the daemon at once -- with the machine's own word:
# `systemctl --user enable --now` on systemd, `rc-update add` and
# `rc-service start` on OpenRC, the runlevel link and `sv up` on runit, the
# init script and `update-rc.d` on SysV, `launchctl bootstrap` on macOS -- so
# "activate" is a real start here, not an entry that waits for the next
# login. The Windows twin cannot say that: a Task Scheduler ONLOGON task only
# runs at the next logon, so install.ps1 runs the task with `schtasks /Run`
# after registering it. (FreeBSD has one: an rc.d service in
# /usr/local/etc/rc.d, run under daemon(8) as the account it serves -- or the
# desktop session's entry when this script was not run with root's rights.)
# On a machine where the manager's form needs root and this script has none,
# the entry is the desktop session's and the tool prints the command that
# would install the service. It is idempotent: a second call leaves one entry
# and starts nothing twice. Running this command IS the consent -- no prompt,
# no elevation.
#
# The launcher on this machine: next to where the install put it first, and
# on the PATH second, because a package manager put the binaries on the PATH
# and not in $install_dir.
rgy_find_launcher() {
    if [ -x "$install_dir/rgxy" ]; then
        printf '%s' "$install_dir/rgxy"
    elif command -v rgxy > /dev/null 2>&1; then
        command -v rgxy
    fi
}

# Whether this machine is a COSMIC desktop: the session names COSMIC, or
# COSMIC's shortcut map is installed. The environment check catches a
# terminal inside the session; the directory checks catch an installer run
# from a TTY or over SSH, where XDG_CURRENT_DESKTOP is not set.
rgy_is_cosmic() {
    local desktop data_dirs data_dir old_ifs
    desktop=$(printf '%s' "${XDG_CURRENT_DESKTOP:-}" | tr 'A-Z' 'a-z')
    case "$desktop" in
        *cosmic*) return 0 ;;
    esac
    if [ -d "$HOME/.config/cosmic/com.system76.CosmicSettings.Shortcuts" ]; then
        return 0
    fi
    data_dirs="${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
    old_ifs="$IFS"
    IFS=:
    for data_dir in $data_dirs; do
        if [ -n "$data_dir" ] &&
            [ -d "$data_dir/cosmic/com.system76.CosmicSettings.Shortcuts" ]; then
            IFS="$old_ifs"
            return 0
        fi
    done
    IFS="$old_ifs"
    return 1
}

# Whether this machine is a KDE Plasma desktop: the session names KDE/Plasma,
# kwin is running, or ~/.config/kglobalshortcutsrc exists (when COSMIC is not active).
rgy_is_kde() {
    local desktop
    desktop=$(printf '%s' "${XDG_CURRENT_DESKTOP:-}:${DESKTOP_SESSION:-}" | tr 'A-Z' 'a-z')
    case "$desktop" in
        *kde*|*plasma*) return 0 ;;
        *cosmic*|*gnome*|*hyprland*|*sway*|*niri*|*xfce*|*cinnamon*|*mate*|*lxqt*) return 1 ;;
    esac
    [ -n "${KDE_FULL_SESSION:-}" ] && return 0
    if command -v pgrep > /dev/null 2>&1; then
        if pgrep -x kwin_wayland > /dev/null 2>&1 || pgrep -x kwin_x11 > /dev/null 2>&1; then
            return 0
        fi
    fi
    if ! rgy_is_cosmic && [ -f "$(rgy_xdg_config_home)/kglobalshortcutsrc" ]; then
        return 0
    fi
    return 1
}

# Register the global shortcut for `rgxy --toggle` when this machine runs
# COSMIC or KDE Plasma. Uses `rgxy --register-shortcut`, which owns the
# COSMIC RON / KDE kglobalshortcutsrc + KGlobalAccel D-Bus updates.
rgy_register_shortcut() {
    local launcher target_name
    if [ "$no_shortcut" -eq 1 ]; then
        return 0
    fi
    case "$(uname -s)" in
        Linux|FreeBSD) ;;
        *) return 0 ;;
    esac
    if rgy_is_cosmic; then
        target_name="COSMIC"
    elif rgy_is_kde; then
        target_name="KDE Plasma"
    else
        return 0
    fi
    launcher=$(rgy_find_launcher)
    if [ -z "$launcher" ]; then
        echo "rgxy was not found: the $target_name shortcut $shortcut_combo was not registered." >&2
        return 1
    fi
    if "$launcher" --register-shortcut "$shortcut_combo"; then
        echo "The $target_name shortcut $shortcut_combo toggles rgxy. To take it out: rgxy --unregister-shortcut"
        return 0
    fi
    echo "The $target_name shortcut $shortcut_combo was not registered. To register it: rgxy --register-shortcut $shortcut_combo" >&2
    return 1
}

# Remove the rgxy COSMIC or KDE Plasma shortcut entry, when there is one to remove.
rgy_unregister_shortcut() {
    local dir launcher
    dir="$1"
    case "$(uname -s)" in
        Linux|FreeBSD) ;;
        *) return 0 ;;
    esac
    if ! rgy_is_cosmic && ! rgy_is_kde &&
        [ ! -f "$(rgy_xdg_data_home)/applications/rgxy-toggle.desktop" ]; then
        return 0
    fi
    if [ -x "$dir/rgxy" ]; then
        launcher="$dir/rgxy"
    else
        launcher=$(rgy_find_launcher)
    fi
    if [ -z "$launcher" ]; then
        return 0
    fi
    "$launcher" --unregister-shortcut > /dev/null 2>&1 || return 0
}

# The launcher is asked for only when it is actually on the machine, and the
# autostart tool decides whether the platform has that entry (Windows only).
# A failure here is never a reason to fail a normal install: by the time the
# install reaches this function, the binaries, the alias and the PATH are all
# in place. --activate, which does nothing else, propagates the code instead.
rgy_register_daemon() {
    local tool launcher args
    tool=""
    if [ -x "$install_dir/rgy-autostart" ]; then
        tool="$install_dir/rgy-autostart"
    elif command -v rgy-autostart > /dev/null 2>&1; then
        tool=$(command -v rgy-autostart)
    fi
    if [ -z "$tool" ]; then
        echo "rgy-autostart was not found: install rgy first, then --activate it." >&2
        return 1
    fi

    launcher=$(rgy_find_launcher)
    args="install"
    if [ "$mode" = "on-demand" ]; then
        args="$args --on-demand"
    fi
    if [ "$no_launcher" -eq 0 ] && [ -n "$launcher" ]; then
        args="$args --launcher"
    fi

    "$tool" $args
    code=$?
    if [ "$code" -eq 0 ]; then
        if [ "$mode" = "on-demand" ]; then
            echo "The search cache activates on demand (0 MB RAM at boot; hibernates when idle). To remove: rgy-autostart uninstall"
        else
            echo "The search cache starts at login (user-only, offline, no root). To remove: rgy-autostart uninstall"
        fi
    elif [ "$code" -eq 2 ]; then
        echo "The entries were written but the platform could not arm them (see above)." >&2
    else
        echo "The daemon was not registered. To register it: rgy-autostart install" >&2
    fi
    return "$code"
}

if [ "$uninstall" -eq 1 ]; then
    rgy_uninstall "$install_dir"
    exit $?
fi

# --activate is a post-install action, so it never reaches the download. It
# works on an install made by a package manager, by an extracted archive, by
# crates.io, or by this installer with --no-autostart: the binaries are on
# the PATH already, and the only thing left to do is turn the daemon on.
if [ "$activate" -eq 1 ]; then
    if [ "$no_autostart" -eq 1 ]; then
        echo "--activate cannot be combined with --no-autostart or --mode cli" >&2
        exit 2
    fi
    echo "Activating the rgy daemon on the install that is already here ..."
    rgy_register_daemon
    code=$?
    rgy_register_shortcut || true
    exit "$code"
fi

# The platform and the architecture decide the archive. The x86_64 Linux
# archive carries all three builds -- the portable one at its root, the AVX2
# and the Zen 4 ones under avx2/ and znver4/ -- and which of them is put in
# place is decided once the archive is unpacked, below. Every other archive
# carries one build, the portable one.
os="$(uname -s)"
arch="$(uname -m)"
# The name the refusal uses. The architecture alone is not enough: an
# x86_64 Mac and an x86_64 Linux machine are the same architecture and
# different platforms, and a sentence that says "there is no published
# rgy release for x86_64 yet" is false on the Linux one -- that release
# exists. The sentence names the platform and the architecture.
case "$os" in
    Linux)
        os_name="Linux"
        case "$arch" in
            x86_64|amd64)
                if rgy_is_musl; then
                    asset="$version-x86_64-linux-musl.tar.gz"
                    expected="$expected_linux_x86_64_musl"
                else
                    asset="$version-x86_64-linux.tar.gz"
                    expected="$expected_linux_x86_64"
                fi
                ;;
            aarch64|arm64)
                asset="$version-aarch64-linux.tar.gz"
                expected="$expected_linux_aarch64"
                ;;
            *)
                echo "there is no rgy release for this architecture: $arch" >&2
                exit 1
                ;;
        esac
        ;;
    Darwin)
        os_name="macOS"
        case "$arch" in
            x86_64)
                asset="$version-x86_64-apple-darwin.tar.gz"
                expected="$expected_macos_x86_64"
                ;;
            arm64|aarch64)
                asset="$version-aarch64-apple-darwin.tar.gz"
                expected="$expected_macos_aarch64"
                ;;
            *)
                echo "there is no rgy release for this architecture: $arch" >&2
                exit 1
                ;;
        esac
        ;;
    FreeBSD)
        os_name="FreeBSD"
        case "$arch" in
            x86_64|amd64)
                asset="$version-x86_64-freebsd.tar.gz"
                expected="$expected_freebsd_x86_64"
                ;;
            *)
                echo "there is no rgy release for this architecture: $arch" >&2
                exit 1
                ;;
        esac
        ;;
    *)
        echo "there is no rgy release for this operating system: $os" >&2
        exit 1
        ;;
esac
url="$base_url/$version/$asset"

rgy_explain_daemon() {
    cat <<'EOF'
About rgy & searchd:
  - rgy (CLI) and rgxy work without any background daemon or systemd.
  - searchd is NOT part of systemd: it is an optional, user-only, offline
    filename cache (~20-30 MB RAM, no root, no network) so rgxy answers in
    < 2 ms instead of re-walking disk.
  - Switch modes anytime: --mode on-demand (0 MB idle) | --mode live | --mode cli
EOF
}

if [ "$dry_run" -eq 1 ]; then
    effective_mode="$mode"
    if [ "$no_autostart" -eq 1 ]; then
        effective_mode="cli (no background service)"
    elif [ -z "$effective_mode" ]; then
        effective_mode="live (or pass --mode on-demand for 0 MB at boot, --mode cli for zero daemon)"
    fi
    echo "rgy install --dry-run (nothing downloaded or modified):"
    echo "  platform:    $os_name $arch ($asset)"
    echo "  url:         $url"
    echo "  sha256 pin:  $expected"
    echo "  install dir: $install_dir"
    echo "  build tier:  $build"
    echo "  daemon mode: $effective_mode"
    echo "  uninstall:   install.sh --uninstall --install-dir \"$install_dir\""
    rgy_explain_daemon
    exit 0
fi

# Direct interactive TTY selector (skipped in pipes, CI, or when flags are given).
if [ -t 0 ] && [ -t 1 ] && [ "$yes" -eq 0 ] && [ "$no_autostart" -eq 0 ] && [ -z "$mode" ]; then
    rgy_explain_daemon
    echo ""
    echo "Choose how to run the optional search cache (searchd):"
    echo "  [1] On-demand   — 0 MB RAM at boot; wakes on first query & hibernates when idle"
    echo "  [2] Instant     — lightweight user cache at login (< 2 ms) [default]"
    echo "  [3] CLI only    — zero background processes or login entries"
    printf "Selection [1/2/3, Enter=2]: "
    read -r choice || choice=""
    case "$choice" in
        1) mode="on-demand" ;;
        3) mode="cli"; no_autostart=1 ;;
        *) mode="live" ;;
    esac
else
    rgy_explain_daemon
fi

# The pin is the digest of the archive this release carries, and the check
# below refuses a download that does not match it: an installer that hands
# out an archive it cannot vouch for is worse than one that says there is
# none.
#
# A platform whose archive this release does not carry would hold the
# placeholder digest, and that is refused by name, before anything is
# downloaded. The sentence names the platform and the architecture, because
# the architecture alone is a lie on some of them: there is no published
# rgy release for x86_64 macOS, and there is a published one for x86_64
# Linux, and a sentence that said only "x86_64" would be wrong on one of
# the two.
#
# A caller that asked for no digest check is asking for exactly that, and
# the flag is theirs to use.
if [ "$skip_checksum" -eq 0 ] && [ "$expected" = "$placeholder" ]; then
    echo "there is no published rgy release for $os_name $arch yet" >&2
    echo " expected $asset" >&2
    exit 1
fi

command -v curl > /dev/null 2>&1 || { echo "curl not found" >&2; exit 1; }
command -v tar > /dev/null 2>&1 || { echo "tar not found" >&2; exit 1; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

echo "Downloading $url ..."
# The transport's own complaint is not printed: the sentences below are
# the ones the .ps1 twin prints, and the URL is on the line above. A pair
# of twins that answer the same question in two different words is a pair
# nobody can compare.
#
# A transfer that is cut off is tried again, up to 4 attempts in all --
# measured on 2026-12-26 against a local server that resets large
# transfers at random: curl received a truncated body in 2 of 4 downloads
# of the 74 MB archive, and the installer failed at once. An answer from
# the server that the archive is not there -- curl's status 22, an HTTP
# error -- is NOT retried: retrying a 404 would only delay the same
# refusal.
attempt=1
while :; do
    curl -fsL -o "$tmp/$asset" "$url"
    status=$?
    if [ "$status" -eq 0 ]; then
        break
    fi
    if [ "$status" -eq 22 ]; then
        echo "the download failed" >&2
        exit 1
    fi
    if [ "$attempt" -ge 4 ]; then
        echo "the download failed" >&2
        exit 1
    fi
    rm -f "$tmp/$asset"
    attempt=$((attempt + 1))
    echo "The download was cut off; trying again ($attempt of 4)." >&2
    sleep 1
done

if [ "$skip_checksum" -eq 0 ]; then
    actual=$(rgy_sha256 "$tmp/$asset") || {
        echo "the SHA256 of $asset could not be computed on this machine" >&2
        exit 1
    }
    # The pin is uppercase hex and the helper answers in lowercase.
    actual=$(printf '%s' "$actual" | tr 'a-f' 'A-F')
    if [ "$actual" != "$expected" ]; then
        echo "SHA256 mismatch for $asset" >&2
        echo " expected $expected" >&2
        echo " got      $actual" >&2
        exit 1
    fi
    echo "SHA256 verified."
else
    echo "SHA256 verification skipped."
fi
stage="$tmp/stage"
mkdir -p "$stage"
tar -xzf "$tmp/$asset" -C "$stage"
# The root of the archive, and the directory the binaries are in.
#
# The two are not always the same: the tarball holds the binaries at its
# root, and a build that put them in a subdirectory would otherwise
# install nothing and say nothing. The root is kept because it is where
# the archive keeps the documents, and it is the root the .ps1 twin
# searches.
stage_root="$stage"
for exe in searchctl searchd rgy-autostart rgxy; do
    if [ ! -f "$stage/$exe" ]; then
        found=$(find "$stage" -name "$exe" -type f | head -1)
        [ -n "$found" ] || { echo "no $exe in $asset" >&2; exit 1; }
        stage=$(dirname "$found")
        break
    fi
done

# The build that is put in place.
#
# The archive's root holds the portable build, which every CPU of its
# architecture runs, and an x86_64 archive holds the two tuned ones under
# their names as well. Nobody can be asked which one their CPU is, so the
# portable binary is asked: `searchctl --cpu` prints one word, and it is the
# build this machine runs. The word is followed only when the archive carries
# the build it names; otherwise -- a machine that runs the portable build, an
# archive with one build, a binary that does not answer -- the portable build
# goes in, and the line printed says which build that is and why.
#
# The .ps1 twin decides the same way and prints the same line: the portable
# binary it asks is the same one, built for the same platform, and the rule
# is the binary's and not the script's.
tier="portable"
why=""
if [ "$build" = "auto" ]; then
    word=$("$stage/searchctl" --cpu 2> /dev/null | tr -d '[:space:]')
    case "$word" in
        avx2|znver4)
            if [ -f "$stage/$word/searchctl" ]; then
                tier="$word"
                why="this machine runs it (searchctl --cpu says so)."
            else
                why="the archive carries only the portable build."
            fi
            ;;
        portable)
            why="this machine runs it (searchctl --cpu says so)."
            ;;
        *)
            why="searchctl --cpu did not answer."
            ;;
    esac
else
    tier="$build"
    if [ "$tier" != "portable" ] && [ ! -f "$stage/$tier/searchctl" ]; then
        echo "the archive carries no $tier build" >&2
        exit 1
    fi
    why="as asked."
fi
if [ "$tier" = "portable" ]; then
    bins="$stage"
else
    bins="$stage/$tier"
fi
echo "The $tier build is installed: $why"

# The document rule's state, noted before anything is copied into the
# folder -- before the binaries too: a folder that already holds rgy's
# programs is an installation, and its documents came from an install
# older than the record, so they must upgrade silently. Noted after the
# binaries, every first install would look like an upgrade and a user's
# own document would be overwritten as if it were rgy's.
doc_record="$install_dir/.rgy-installed-docs"
doc_installation=0
for f in searchctl searchd rgy-autostart rgxy rgy; do
    if [ -e "$install_dir/$f" ] || [ -L "$install_dir/$f" ]; then
        doc_installation=1
    fi
done

mkdir -p "$install_dir"
# Atomic replace avoids ETXTBSY ("Text file busy") when upgrading a running searchd or rgxy.
for exe in searchctl searchd rgy-autostart rgxy; do
    [ -f "$bins/$exe" ] || { echo "no $exe in $asset" >&2; exit 1; }
    tmp_exe="$install_dir/.$exe.new.$$"
    cp "$bins/$exe" "$tmp_exe"
    chmod +x "$tmp_exe"
    mv -f "$tmp_exe" "$install_dir/$exe"
done
# The documents are looked for the way the .ps1 twin looks for them: at the
# root of the archive first, and in the tree when the release packed them
# in a subdirectory. An archive that carries the documents in a
# subdirectory installs them too -- a README that never arrived is a README
# the reader does not have.
#
# What becomes of each one: a target that is already there and is not
# rgy's is left alone and said -- measured on 2026-12-26, on both hosts: an
# install into a folder that held the user's own README.md, LICENSE and
# COPYING overwrote all three without a word. Everything copied goes on
# the new record, which names the root documents as `README.md` and the
# docs tree as `docs/<rel>`, both relative to the install directory.
new_record_file="$tmp/new-record"
left_alone_file="$tmp/left-alone"
: > "$new_record_file"
: > "$left_alone_file"

for doc in README.md MANUAL.md FORMATS.md COPYING NOTICE LICENSE LICENSE-COMMERCIAL PRIVACY.md; do
    src=""
    if [ -f "$stage_root/$doc" ]; then
        src="$stage_root/$doc"
    else
        src=$(find "$stage_root" -name "$doc" -type f | head -1)
    fi
    [ -n "$src" ] || continue
    if [ -e "$install_dir/$doc" ] || [ -L "$install_dir/$doc" ]; then
        if rgy_doc_is_ours "$doc"; then
            cp "$src" "$install_dir/$doc"
            printf '%s\n' "$doc" >> "$new_record_file"
        else
            printf '%s\n' "$doc" >> "$left_alone_file"
        fi
        continue
    fi
    cp "$src" "$install_dir/$doc"
    printf '%s\n' "$doc" >> "$new_record_file"
done

# The picture the README shows travels with it.
#
# The README points at it by a relative path, so an install that leaves it
# behind has a README with a hole in it -- and a README that shows nothing
# is a README that says less than the window does. The path inside the
# install is the one the README uses, so the link works where the README
# is. The tree is copied file by file, so a target that is not rgy's can
# be left alone, and the parent folder is made as needed.
if [ -d "$stage_root/docs" ]; then
    (cd "$stage_root/docs" && find . -type f | sed 's|^\./||') > "$tmp/docs-files"
    while IFS= read -r rel; do
        [ -n "$rel" ] || continue
        target="$install_dir/docs/$rel"
        if [ -e "$target" ] || [ -L "$target" ]; then
            if rgy_doc_is_ours "docs/$rel"; then
                mkdir -p "$(dirname "$target")"
                cp "$stage_root/docs/$rel" "$target"
                printf '%s\n' "docs/$rel" >> "$new_record_file"
            else
                printf '%s\n' "docs/$rel" >> "$left_alone_file"
            fi
            continue
        fi
        mkdir -p "$(dirname "$target")"
        cp "$stage_root/docs/$rel" "$target"
        printf '%s\n' "docs/$rel" >> "$new_record_file"
    done < "$tmp/docs-files"
fi

# What the previous install put in and this release does not carry is
# taken out, with the folders of the dropped `docs/...` paths -- measured
# on 2026-12-26, on both hosts: an upgrade to a release that carried two
# documents fewer left the two old documents installed, and the uninstall
# then left them behind with the docs folder, so a folder that started
# empty did not return to empty.
took_out=0
dropped_file="$tmp/dropped"
: > "$dropped_file"
if [ -f "$doc_record" ]; then
    while IFS= read -r rel; do
        [ -n "$rel" ] || continue
        if grep -F -x -q -e "$rel" "$new_record_file"; then
            continue
        fi
        printf '%s\n' "$rel" >> "$dropped_file"
        n=$(rgy_remove_doc_file "$install_dir" "$rel")
        took_out=$((took_out + n))
    done < "$doc_record"
fi
if [ -s "$dropped_file" ]; then
    rgy_remove_doc_folders "$install_dir" < "$dropped_file"
fi
if [ "$took_out" -ne 0 ]; then
    # The noun follows the count, as in the uninstall's still-holds
    # sentence -- measured on 2026-12-26 with the round-trip driver's fake
    # release: one dropped document printed "Took out 1 documents" on both
    # hosts.
    word=documents
    if [ "$took_out" -eq 1 ]; then
        word=document
    fi
    echo "Took out $took_out $word the previous install put in and this" \
        "release does not carry."
fi

# The record is written by every install -- one path per line, relative to
# the install directory, in ordinal order with LF line endings -- and
# removed when this one put in no document at all.
if [ -s "$new_record_file" ]; then
    LC_ALL=C sort "$new_record_file" > "$doc_record"
else
    rm -f "$doc_record"
fi

if [ -s "$left_alone_file" ]; then
    names=$(LC_ALL=C sort "$left_alone_file" | awk '{ if (NR > 1) printf ", "; printf "%s", $0 }')
    echo "Left alone, because they were there before rgy and are not rgy's: $names." \
        "rgy's documents of those names are not installed."
fi

# user PATH (idempotent prepend)
#
# The PATH of a shell is set by a file it reads at startup, and which file
# that is depends on the shell: zsh reads .zshrc, bash reads .bashrc, and
# a shell with none of them falls back to .profile.
#
# The file is chosen by the shell that is running, and not by the first
# of them that happens to exist: a bash user with a leftover .zshrc got
# the entry in a file bash never reads, and the installer claimed the
# PATH was set for a shell that did not have it.
case "${SHELL:-}" in
    */fish|*/fish-*)
        profile="${XDG_CONFIG_HOME:-$HOME/.config}/fish/config.fish"
        is_fish=1
        ;;
    */zsh|*/zsh-*|*/zsh[0-9]*)
        profile="$HOME/.zshrc"
        is_fish=0
        ;;
    */bash|*/bash-*)
        profile="$HOME/.bashrc"
        is_fish=0
        ;;
    *)
        # A shell the tree does not know, or none at all: the file every
        # POSIX shell reads.
        profile="$HOME/.profile"
        is_fish=0
        ;;
esac

# The PATH entries the profile holds, one per line.
profile_path_entries() {
    [ -f "$profile" ] || return 0
    if [ "$is_fish" -eq 1 ]; then
        sed 's/#.*//' "$profile" 2>/dev/null |
            grep -oE 'fish_add_path[[:space:]]+.*' |
            sed -e 's/^fish_add_path[[:space:]]*//' -e 's/^-[a-zA-Z]*[[:space:]]*//' |
            tr -d "\"'" |
            tr ' ' '\n' |
            sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//'
    else
        sed 's/#.*//' "$profile" 2>/dev/null |
            grep -oE '(^|[^A-Za-z0-9_])PATH[[:space:]]*=.*' |
            cut -d '=' -f 2- |
            tr -d "\"'" |
            tr ':' '\n' |
            sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//'
    fi
}

# Whether the install directory is one of the entries the profile holds.
#
# The entries are compared one by one, and exactly: the directory is on
# the PATH when one of them IS the directory, and not when one of them
# starts with it. A substring check of the file answers a different
# question -- a profile that carries $HOME/.local/bin2 makes a check of
# $HOME/.local/bin succeed, and the installer would then claim the
# directory is on the PATH when it is not. The .ps1 twin splits the user
# PATH on ';' and asks whether the entry is in it, and this is the same
# question in the unix spelling.
#
# The directory is looked for in the spellings a user might have written
# it: the expanded path, and the $HOME form of the same directory. A
# check that knows only the first one appends a second line on every
# run, and a PATH with the same directory in it twice is a PATH nobody
# reads.
already_on_path() {
    local entry
    while IFS= read -r entry; do
        [ -n "$entry" ] || continue
        if [ "$entry" = "$install_dir" ]; then
            return 0
        fi
        case "$install_dir" in
            "$HOME"/*)
                if [ "$entry" = "\$HOME/${install_dir#"$HOME"/}" ]; then
                    return 0
                fi
                ;;
        esac
    done < <(profile_path_entries)
    return 1
}

if [ "$no_path" -eq 1 ]; then
    echo "The PATH was left alone (--no-path)."
elif ! already_on_path; then
    if [ "$is_fish" -eq 1 ]; then
        mkdir -p "$(dirname "$profile")"
        printf '\n# rgy\nfish_add_path "%s"\n' "$install_dir" >> "$profile"
    else
        printf '\n# rgy\nexport PATH="%s:$PATH"\n' "$install_dir" >> "$profile"
    fi
    echo "Added $install_dir to the PATH in $profile (open a new terminal to pick it up)."
else
    echo "$install_dir is already on the PATH."
fi

# The command the project is named after.
#
# The alias travels with the release: it is a link in the archive, and it
# is copied as a link. A copy of the binary would be a second binary to
# keep in step with the first.
#
# The alias is optional. The four binaries above are the product, and an
# archive that does not carry the alias still installs them: an installer
# that aborts over a second name leaves a half-installed tree behind, and
# the .ps1 twin does not abort either. It says the same thing this one
# says, and the install goes on.
#
# The alias is looked for where the archive keeps it: beside the binaries
# that were just installed first -- a tuned build's alias is a link to that
# build's searchctl -- then at the root, then anywhere in the tree when the
# release packed it in a subdirectory, the way the .ps1 twin looks.
alias_src=""
if [ -e "$bins/rgy" ] || [ -L "$bins/rgy" ]; then
    alias_src="$bins/rgy"
elif [ -e "$stage/rgy" ] || [ -L "$stage/rgy" ]; then
    alias_src="$stage/rgy"
else
    alias_src=$(find "$stage" -name rgy \( -type f -o -type l \) | head -1)
fi
if [ -n "$alias_src" ]; then
    tmp_alias="$install_dir/.rgy.new.$$"
    cp -P "$alias_src" "$tmp_alias"
    mv -f "$tmp_alias" "$install_dir/rgy"
    echo "Added the rgy command: it runs searchctl."
else
    echo "the archive carries no rgy command: the install continues without it." >&2
fi

rgy_register_desktop "$stage_root" "$install_dir" || true

# The daemon at login.
if [ "$no_autostart" -eq 0 ]; then
    rgy_register_daemon
fi

# Detect the active Linux/FreeBSD desktop environment or window manager.
# Matches bins/rgxy/src/desktop_env.rs: sockets first, then XDG/SESSION env,
# then COSMIC dirs, then running compositor/WM process names.
rgy_detect_desktop() {
    [ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] && { echo hyprland; return 0; }
    [ -n "${SWAYSOCK:-}" ] && { echo sway; return 0; }
    [ -n "${NIRI_SOCKET:-}" ] && { echo niri; return 0; }
    [ -n "${LABWC_PID:-}" ] && { echo labwc; return 0; }
    [ -n "${WAYFIRE_SOCKET:-}" ] && { echo wayfire; return 0; }
    [ -n "${I3SOCK:-}" ] && { echo i3; return 0; }
    [ -n "${BSPWM_SOCKET:-}" ] && { echo bspwm; return 0; }
    case "${WAYLAND_DISPLAY:-}" in
        gamescope-*) echo gamescope; return 0 ;;
    esac

    local raw token old_ifs has_unmatched=0
    for raw in "${XDG_CURRENT_DESKTOP:-}" "${DESKTOP_SESSION:-}"; do
        old_ifs="$IFS"
        IFS=:
        for token in $raw; do
            IFS="$old_ifs"
            token=$(printf '%s' "$token" | tr 'A-Z' 'a-z')
            case "$token" in
                *cosmic*)        echo cosmic; return 0 ;;
                *hyprland*)      echo hyprland; return 0 ;;
                *sway*)          echo sway; return 0 ;;
                *niri*)          echo niri; return 0 ;;
                *river*)         echo river; return 0 ;;
                *labwc*)         echo labwc; return 0 ;;
                *wayfire*)       echo wayfire; return 0 ;;
                *mangowc*|mango) echo mangowc; return 0 ;;
                dwl)             echo dwl; return 0 ;;
                *gamescope*)     echo gamescope; return 0 ;;
                *kde*|*plasma*)  echo kde; return 0 ;;
                *cinnamon*)      echo cinnamon; return 0 ;;
                *gnome*)         echo gnome; return 0 ;;
                *xfce*)          echo xfce; return 0 ;;
                *mate*)          echo mate; return 0 ;;
                *lxqt*)          echo lxqt; return 0 ;;
                *budgie*)        echo budgie; return 0 ;;
                *pantheon*|*elementary*) echo pantheon; return 0 ;;
                *deepin*|dde)    echo deepin; return 0 ;;
                *enlightenment*) echo enlightenment; return 0 ;;
                i3|i3-*)         echo i3; return 0 ;;
                *bspwm*)         echo bspwm; return 0 ;;
                *awesome*)       echo awesome; return 0 ;;
                *openbox*)       echo openbox; return 0 ;;
                *qtile*)         echo qtile; return 0 ;;
                *fluxbox*)       echo fluxbox; return 0 ;;
                *xmonad*)        echo xmonad; return 0 ;;
                dwm)             echo dwm; return 0 ;;
                ""|wayland|x11|xorg|default|generic|none) ;;
                *)               has_unmatched=1 ;;
            esac
            IFS=:
        done
        IFS="$old_ifs"
    done

    [ -n "${KDE_FULL_SESSION:-}" ] && { echo kde; return 0; }
    if [ "$has_unmatched" -eq 1 ]; then
        echo unknown
        return 0
    fi
    if command -v pgrep > /dev/null 2>&1; then
        for entry in \
            cosmic-comp:cosmic Hyprland:hyprland hyprland:hyprland sway:sway \
            niri:niri river:river labwc:labwc wayfire:wayfire \
            mango:mangowc mangowc:mangowc dwl:dwl \
            kwin_wayland:kde kwin_x11:kde gnome-shell:gnome \
            xfwm4:xfce cinnamon:cinnamon marco:mate \
            i3:i3 bspwm:bspwm sxhkd:bspwm awesome:awesome \
            openbox:openbox qtile:qtile fluxbox:fluxbox xmonad:xmonad dwm:dwm; do
            proc="${entry%%:*}"
            de="${entry#*:}"
            if pgrep -x "$proc" > /dev/null 2>&1; then
                echo "$de"
                return 0
            fi
        done
    fi
    if rgy_is_cosmic; then
        echo cosmic
        return 0
    fi
    echo unknown
}

rgy_shortcut_hint() {
    case "$1" in
        cosmic)        echo "rgxy --register-shortcut alt+space" ;;
        hyprland)      echo "~/.config/hypr/hyprland.conf: bind = ALT, space, exec, rgxy --toggle" ;;
        sway)          echo "~/.config/sway/config: bindsym Mod1+space exec rgxy --toggle" ;;
        niri)          echo "~/.config/niri/config.kdl (binds {}): Alt+Space { spawn \"rgxy\" \"--toggle\"; }" ;;
        river)         echo "~/.config/river/init: riverctl map normal Alt Space spawn 'rgxy --toggle'" ;;
        labwc)         echo "~/.config/labwc/rc.xml: <keybind key=\"A-space\"><action name=\"Execute\" command=\"rgxy --toggle\"/></keybind>" ;;
        wayfire)       echo "~/.config/wayfire.ini ([command]): binding_rgxy = <alt> <space> / command_rgxy = rgxy --toggle" ;;
        dwl|mangowc)   echo "bind 'rgxy --toggle' in your compositor config (no GlobalShortcuts portal)" ;;
        gamescope)     echo "bind 'rgxy --toggle' in your host compositor config (gamescope has no GlobalShortcuts portal)" ;;
        kde)           echo "rgxy --register-shortcut alt+space (or System Settings -> Shortcuts)" ;;
        gnome)         echo "Settings -> Keyboard -> Custom Shortcuts: 'rgxy --toggle' (portal: xdg-desktop-portal-gnome on GNOME 48+)" ;;
        xfce)          echo "xfconf-query -c xfce4-keyboard-shortcuts -p '/commands/custom/<Alt>space' -n -t string -s 'rgxy --toggle'" ;;
        cinnamon)      echo "System Settings -> Keyboard -> Custom Shortcuts: 'rgxy --toggle'" ;;
        mate)          echo "Control Center -> Keyboard Shortcuts -> Add: 'rgxy --toggle'" ;;
        lxqt)          echo "Preferences -> Shortcut Keys -> Add: 'rgxy --toggle'" ;;
        budgie)        echo "Budgie Settings -> Keyboard -> Custom Shortcuts: 'rgxy --toggle'" ;;
        pantheon)      echo "System Settings -> Keyboard -> Shortcuts -> Custom: 'rgxy --toggle'" ;;
        deepin)        echo "Control Center -> Keyboard -> Custom Shortcut: 'rgxy --toggle'" ;;
        enlightenment) echo "Settings -> Input -> Key Bindings -> Add: 'rgxy --toggle'" ;;
        i3)            echo "~/.config/i3/config: bindsym Mod1+space exec --no-startup-id rgxy --toggle" ;;
        bspwm)         echo "~/.config/sxhkd/sxhkdrc: alt + space -> rgxy --toggle" ;;
        awesome)       echo "~/.config/awesome/rc.lua: awful.key({\"Mod1\"}, \"space\", function() awful.spawn(\"rgxy --toggle\") end)" ;;
        openbox)       echo "~/.config/openbox/rc.xml: <keybind key=\"A-space\"><action name=\"Execute\"><command>rgxy --toggle</command></action></keybind>" ;;
        qtile)         echo "~/.config/qtile/config.py: Key([\"mod1\"], \"space\", lazy.spawn(\"rgxy --toggle\"))" ;;
        fluxbox)       echo "~/.fluxbox/keys: Mod1 space :Exec rgxy --toggle" ;;
        xmonad)        echo "~/.config/xmonad/xmonad.hs: ((mod1Mask, xK_space), spawn \"rgxy --toggle\")" ;;
        dwm)           echo "config.h: bind 'rgxy --toggle' with spawn()" ;;
        *)             echo "bind 'rgxy --toggle' in your compositor or WM keyboard settings" ;;
    esac
}

# Report global shortcut setup for the detected DE/WM (Wayland portal, COSMIC map,
# compositor bind, or X11 passive grab fallback).
rgy_report_wayland_shortcuts() {
    case "$(uname -s)" in
        Linux|FreeBSD) ;;
        *) return 0 ;;
    esac
    local de hint sess portal_pkg
    de=$(rgy_detect_desktop)
    hint=$(rgy_shortcut_hint "$de")
    sess=$(printf '%s' "${XDG_SESSION_TYPE:-}" | tr 'A-Z' 'a-z')
    case "$de" in
        cosmic)
            echo "Shortcuts (COSMIC, Wayland): COSMIC has no GlobalShortcuts portal; rgxy uses its COSMIC shortcut entry (portal monitor skipped to prevent double-toggle)."
            return 0
            ;;
        kde)
            if [ -f "$(rgy_xdg_data_home)/applications/rgxy-toggle.desktop" ]; then
                echo "Shortcuts (KDE Plasma): registered native KGlobalAccel shortcut ($shortcut_combo -> rgxy --toggle)."
                return 0
            fi
            ;;
        sway|niri|river|labwc|wayfire|dwl|mangowc|gamescope)
            echo "Shortcuts ($de, Wayland): no GlobalShortcuts portal on $de — $hint"
            return 0
            ;;
    esac
    if [ "$de" != "hyprland" ] && [ -z "${WAYLAND_DISPLAY:-}" ] && [ "$sess" != "wayland" ]; then
        echo "Shortcuts ($de, X11): rgxy uses passive X11 grab (Alt+Space). If your WM already owns Alt+Space: $hint"
        return 0
    fi
    portal_pkg=""
    case "$de" in
        kde)      portal_pkg=" + xdg-desktop-portal-kde" ;;
        gnome)    portal_pkg=" + xdg-desktop-portal-gnome" ;;
        hyprland) portal_pkg=" + xdg-desktop-portal-hyprland" ;;
    esac
    if ! command -v gdbus > /dev/null 2>&1; then
        echo "Shortcuts ($de, Wayland): rgxy speaks the GlobalShortcuts portal natively over D-Bus (ensure xdg-desktop-portal${portal_pkg} is installed). Fallback: $hint"
        return 0
    fi
    local probe=""
    if command -v timeout > /dev/null 2>&1; then
        probe=$(timeout 2 gdbus introspect --session \
            --dest org.freedesktop.portal.Desktop \
            --object-path /org/freedesktop/portal/desktop 2>/dev/null || true)
    else
        probe=$(gdbus introspect --session \
            --dest org.freedesktop.portal.Desktop \
            --object-path /org/freedesktop/portal/desktop 2>/dev/null || true)
    fi
    if printf '%s' "$probe" | grep -q 'org\.freedesktop\.portal\.GlobalShortcuts'; then
        echo "Shortcuts ($de, Wayland): GlobalShortcuts portal ready (native D-Bus); rgxy registers 'toggle' on launch."
        echo "  Fallback: $hint"
    else
        echo "Shortcuts ($de, Wayland): no GlobalShortcuts portal detected (install xdg-desktop-portal${portal_pkg}) — $hint"
    fi
}

# The COSMIC global shortcut. Like the daemon, this is a convenience that
# says what happened and never turns a complete install into a failure.
rgy_register_shortcut || true

rgy_report_wayland_shortcuts
rgy_report_optional_deps

if command -v pgrep > /dev/null 2>&1; then
    cur_uid=$(id -u 2>/dev/null || echo "")
    if [ -n "$cur_uid" ]; then
        pgrep -u "$cur_uid" -x searchd > /dev/null 2>&1 &&
            echo "Note: searchd is already running; restart it (e.g. 'rgy-autostart restart') to use the new binary."
        pgrep -u "$cur_uid" -x rgxy > /dev/null 2>&1 &&
            echo "Note: rgxy is already running; restart it (e.g. 'pkill -u $cur_uid -x rgxy && rgxy &') to use the new binary."
    fi
fi

echo "Installed: rgy (searchctl), searchd, rgy-autostart and rgxy in $install_dir"
if [ "$no_autostart" -eq 1 ]; then
    echo "CLI-only mode: no background daemon or login entry was registered. Try: rgy --root ~ \"readme\""
fi
