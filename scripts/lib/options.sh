#!/usr/bin/env bash
# Shared option parser for scripts/*.sh (twin of scripts/lib/options.ps1).
# Rejects unknown options (exit 2) so typos like --dry-run cannot run for real.
#
#   --dry-run / -DryRun       switch (case/dash-insensitive)
#   --version X / -Version:X  value (next arg or after ':')
#   --queries X               repeatable when target variable ends with []
#
# Sets matched variables in the caller's scope via eval:
#   rgy_read_options "dryrun=dry_run" "version=version" "" "$@"

# rgy_help_requested "$@" -- true if -h, --help, or -Help appears anywhere.
rgy_help_requested() {
    local _arg _key
    for _arg in "$@"; do
        _key=$(printf '%s' "$_arg" | tr 'A-Z' 'a-z')
        _key="${_key//-/}"
        _key="${_key//_/}"
        case "$_key" in
            h|help) return 0 ;;
        esac
    done
    return 1
}

# rgy_option_lookup <table> <key> -- print mapped variable name or return 1.
rgy_option_lookup() {
    local _entry _canonical
    for _entry in $1; do
        _canonical="${_entry%%=*}"
        if [ "$_canonical" = "$2" ]; then
            printf '%s' "${_entry#*=}"
            return 0
        fi
    done
    return 1
}

# rgy_option_nth <table> <index> -- print index'th slot variable name or return 1.
rgy_option_nth() {
    local _entry _index=0
    for _entry in $1; do
        if [ "$_index" -eq "$2" ]; then
            printf '%s' "${_entry#*=}"
            return 0
        fi
        _index=$((_index + 1))
    done
    return 1
}

# rgy_read_options <switches> <values> <positionals> "$@"
# Tables are space-separated "canonical=variable" entries.
# Switches are set to 1 (callers test `[ "$flag" -eq 1 ]`).
rgy_read_options() {
    local _switches="$1"
    local _values="$2"
    local _positionals="$3"
    shift 3
    local _written _name _value _have _key _var _slot=0
    while [ $# -gt 0 ]; do
        _written="$1"
        _name="$_written"
        _value=""
        _have=0
        # -Name:value carries the value with it.
        case "$_written" in
            *:*)
                _name="${_written%%:*}"
                _value="${_written#*:}"
                _have=1
                ;;
        esac
        # Strip dashes/underscores via expansion (tr -d '-_' treats '-' as a flag).
        _key=$(printf '%s' "$_name" | tr 'A-Z' 'a-z')
        _key="${_key//-/}"
        _key="${_key//_/}"
        if _var=$(rgy_option_lookup "$_switches" "$_key"); then
            if [ "$_have" -eq 1 ]; then
                # Switches reject inline values (e.g. -DryRun:$false).
                echo "unknown option: $_written" >&2
                exit 2
            fi
            eval "$_var=1"
            shift
        elif _var=$(rgy_option_lookup "$_values" "$_key"); then
            if [ "$_have" -eq 0 ]; then
                if [ $# -lt 2 ]; then
                    echo "option $_written needs a value" >&2
                    exit 2
                fi
                _value="$2"
                shift
            fi
            # Collect repeated occurrences when target ends with [].
            case "$_var" in
                *'[]')
                    _var="${_var%'[]'}"
                    eval "$_var+=(\"\$_value\")"
                    ;;
                *)
                    eval "$_var=\$_value"
                    ;;
            esac
            shift
        else
            # Keep raw token for positionals so Windows paths with ':' stay intact.
            case "$_written" in
                -*) _var="" ;;
                # Guard against set -e when no positional slot exists.
                *) _var=$(rgy_option_nth "$_positionals" "$_slot") || _var="" ;;
            esac
            if [ -z "$_var" ]; then
                echo "unknown option: $_written" >&2
                exit 2
            fi
            eval "$_var=\$_written"
            _slot=$((_slot + 1))
            shift
        fi
    done
}
