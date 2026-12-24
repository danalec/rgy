# Bash completion for rgy, searchctl, rgxy, and rgy-autostart
_rgy_complete() {
    local cur="${COMP_WORDS[COMP_CWORD]}"
    if [[ "$cur" == -* ]]; then
        COMPREPLY=($(compgen -W "--root --index --reindex --max-age --count --json --limit --semantic --rerank --mcp --cpu --help --version" -- "$cur"))
    fi
}
_rgxy_complete() {
    local cur="${COMP_WORDS[COMP_CWORD]}"
    if [[ "$cur" == -* ]]; then
        COMPREPLY=($(compgen -W "--tui --show --toggle --doctor --query --limit --endpoint --theme --no-hook --register-shortcut --unregister-shortcut --register-file-assoc --unregister-file-assoc --clean-cache --help --version" -- "$cur"))
    fi
}
_rgy_autostart_complete() {
    local cur="${COMP_WORDS[COMP_CWORD]}"
    if [[ "$COMP_CWORD" -eq 1 ]]; then
        COMPREPLY=($(compgen -W "install start stop restart status doctor uninstall --help --version" -- "$cur"))
    elif [[ "$cur" == -* ]]; then
        COMPREPLY=($(compgen -W "--on-demand --idle-timeout --launcher --launcher-only --all --root --exclude-profile --exclude --gitignore --rgyignore --no-symlinks --skip-remote-fs --config --name --binary --args" -- "$cur"))
    fi
}
complete -F _rgy_complete rgy searchctl
complete -F _rgxy_complete rgxy
complete -F _rgy_autostart_complete rgy-autostart
