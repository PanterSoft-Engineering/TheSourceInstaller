# Zsh completion script for TSI
# Source this file or add to your fpath

_tsi_versions() {
    local file="$1/$2.json"
    [[ -n "$2" && -f "$file" ]] || return 0
    grep -o '"version"[[:space:]]*:[[:space:]]*"[^"]*"' "$file" 2>/dev/null | sed 's/.*"\([^"]*\)"$/\1/' | tr '\n' ' '
}

# `tsi list` prints for people, on stderr; only --json goes to stdout.
_tsi_installed() {
    tsi list --json 2>/dev/null | sed -n 's/^ *"name": *"\([^"]*\)".*/\1/p'
}

_tsi() {
    local context state line
    typeset -A opt_args

    _arguments -C \
        "1: :->command" \
        "*::arg:->args"

    case $state in
        command)
            local commands=(
                "install:Install a package"
                "lock:Write a lock file of installed packages"
                "uninstall:Remove an installed package"
                "remove:Remove an installed package"
                "rollback:Restore the previous version of a package"
                "upgrade:Upgrade installed packages"
                "list:List installed packages"
                "search:Search available packages"
                "info:Show package information"
                "env:Print variables for building against installed packages"
                "run:Run a command with the installed packages available"
                "update:Update package repository"
                "self-update:Update the TSI binary itself"
                "doctor:Check system health"
                "self-uninstall:Uninstall TSI itself, with every installed package"
                "bootstrap:Install or repair the TSI bootstrap toolchain"
                "ui:Launch the interactive terminal UI"
                "--help:Show help"
                "--version:Show version"
            )
            _describe 'command' commands
            ;;
        args)
            case ${words[1]} in
                install)
                    _arguments \
                        "--force[Force reinstall]" \
                        "--prefix[Installation prefix]:directory:_files -/" \
                        "--verbose[Show full build output]" \
                        "--locked[Install from a lock file]::lock file:_files" \
                        "--dry-run[Show what would be built]" \
                        "*:package:->packages"
                    ;;
                lock)
                    _arguments \
                        "--output[Lock file to write]:file:_files" \
                        "--prefix[Installation prefix]:directory:_files -/"
                    ;;
                uninstall|remove)
                    _arguments \
                        "--force[Remove even if other installed packages depend on it]" \
                        "--prefix[Installation prefix]:directory:_files -/" \
                        "*:package:->installed_packages"
                    ;;
                rollback)
                    _arguments \
                        "--prefix[Installation prefix]:directory:_files -/" \
                        "1:package:->installed_packages"
                    ;;
                upgrade)
                    _arguments \
                        "--prefix[Installation prefix]:directory:_files -/" \
                        "--verbose[Show full build output]" \
                        "*:package:->installed_packages"
                    ;;
                search)
                    _arguments \
                        "--json[Emit JSON (for scripts and CI)]" \
                        "--prefix[Installation prefix]:directory:_files -/" \
                        "1:query: "
                    ;;
                info)
                    _arguments \
                        "--json[Emit JSON (for scripts and CI)]" \
                        "--prefix[Installation prefix]:directory:_files -/" \
                        "*:package:->packages"
                    ;;
                env)
                    _arguments \
                        "--json[Emit JSON (for scripts and CI)]" \
                        "--prefix[Installation prefix]:directory:_files -/"
                    ;;
                run)
                    _arguments \
                        "--prefix[Installation prefix]:directory:_files -/" \
                        "*::command:_normal"
                    ;;
                update)
                    _arguments \
                        "--repo[Repository URL]:url:_urls" \
                        "--local[Local path]:directory:_files -/" \
                        "--prefix[Installation prefix]:directory:_files -/"
                    ;;
                self-update)
                    _arguments \
                        "--repo[Repository URL]:url:_urls" \
                        "--branch[Branch]" \
                        "--force[Update even if already up to date]" \
                        "--prefix[Installation prefix]:directory:_files -/"
                    ;;
                list)
                    _arguments \
                        "--json[Emit the installed set as JSON (for scripts and CI)]" \
                        "--prefix[Installation prefix]:directory:_files -/"
                    ;;
                bootstrap)
                    _arguments \
                        "--prefix[Installation prefix]:directory:_files -/" \
                        "--verbose[Show full build output]"
                    ;;
                doctor)
                    _arguments \
                        "--prefix[Installation prefix]:directory:_files -/" \
                        "--report[Write a support report file]::file:_files"
                    ;;
                ui)
                    _arguments \
                        "--prefix[Installation prefix]:directory:_files -/"
                    ;;
                self-uninstall)
                    _arguments \
                        "--prefix[Installation prefix to remove]:directory:_files -/" \
                        "--yes[Skip confirmation]"
                    ;;
                --help|--version|-h|-v)
                    _arguments
                    ;;
            esac
            ;;
    esac

    case $words[1] in
        install|info)
            if [[ $state == packages ]]; then
                local cur="${words[CURRENT]}"
                local repo_dir="${HOME}/.tsi/packages"
                if [[ $cur == *@ ]]; then
                    local pkg_name="${cur%@}"
                    if [[ -d "$repo_dir" && -n "$pkg_name" ]]; then
                        local versions=($(_tsi_versions "$repo_dir" "$pkg_name"))
                        if (( ${#versions[@]} > 0 )); then
                            local version_completions=()
                            for v in "${versions[@]}"; do
                                version_completions+=("${pkg_name}@${v}")
                            done
                            _describe 'version' version_completions
                        fi
                    fi
                elif [[ $cur == *@* ]]; then
                    local pkg_name="${cur%%@*}"
                    local version_part="${cur#*@}"
                    if [[ -d "$repo_dir" && -n "$pkg_name" ]]; then
                        local versions=($(_tsi_versions "$repo_dir" "$pkg_name"))
                        if (( ${#versions[@]} > 0 )); then
                            local version_completions=()
                            for v in "${versions[@]}"; do
                                [[ "$v" == "$version_part"* ]] && version_completions+=("${pkg_name}@${v}")
                            done
                            (( ${#version_completions[@]} > 0 )) && _describe 'version' version_completions
                        fi
                    fi
                else
                    if [[ -d "$repo_dir" ]]; then
                        local packages=($(ls -1 "$repo_dir"/*.json 2>/dev/null | xargs -n1 basename 2>/dev/null | sed 's/\.json$//' 2>/dev/null))
                        (( ${#packages[@]} > 0 )) && _describe 'package' packages
                    fi
                fi
            fi
            ;;
        uninstall|remove|upgrade|rollback)
            if [[ $state == installed_packages ]]; then
                local installed=($(_tsi_installed))
                (( ${#installed[@]} > 0 )) && _describe 'installed package' installed
            fi
            ;;
    esac
}

compdef _tsi tsi
