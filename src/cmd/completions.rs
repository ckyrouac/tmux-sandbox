//! Shell completion support for tmux-sandbox.
//!
//! Usage:
//!   tmux-sandbox completions bash   – print a bash completion script
//!   tmux-sandbox completions zsh    – print a zsh  completion script
//!   tmux-sandbox completions fish   – print a fish completion script

use anyhow::bail;

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

pub fn cmd_completions(args: &[String]) -> anyhow::Result<()> {
    let shell = args.first().map(|s| s.as_str()).unwrap_or("");
    match shell {
        "bash" => print!("{}", BASH_SCRIPT),
        "zsh"  => print!("{}", ZSH_SCRIPT),
        "fish" => print!("{}", FISH_SCRIPT),
        _ => bail!(
            "usage: tmux-sandbox completions <shell>\n\
             Supported shells: bash, zsh, fish"
        ),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Internal helper: print sandbox names for dynamic completion callbacks.
// Called as: tmux-sandbox --complete-sandboxes
// ---------------------------------------------------------------------------
pub fn print_sandbox_names() {
    let names = crate::sandbox::metadata::list_sandbox_names();
    for name in names {
        println!("{}", name);
    }
}

// ---------------------------------------------------------------------------
// Bash
// ---------------------------------------------------------------------------
const BASH_SCRIPT: &str = r#"
# tmux-sandbox bash completion
# Source this file or add the following to your ~/.bashrc:
#   eval "$(tmux-sandbox completions bash)"

_tmux_sandbox_complete() {
    local cur prev words cword
    _init_completion || return

    local name_commands="add pull delete save recreate"

    # Complete sandbox names after a name-taking subcommand
    if [[ ${cword} -eq 2 ]] && echo " ${name_commands} " | grep -q " ${words[1]} "; then
        local sandboxes
        sandboxes=$(tmux-sandbox --complete-sandboxes 2>/dev/null)
        COMPREPLY=($(compgen -W "${sandboxes}" -- "${cur}"))
        return
    fi

    # First word: complete subcommands
    if [[ ${cword} -eq 1 ]]; then
        COMPREPLY=($(compgen -W "add pull delete save saveall recreate list completions" -- "${cur}"))
        return
    fi

    # 'delete' flag
    if [[ ${words[1]} == "delete" && ${cword} -ge 2 ]]; then
        COMPREPLY=($(compgen -W "--purge" -- "${cur}"))
        return
    fi
}

complete -F _tmux_sandbox_complete tmux-sandbox
"#;

// ---------------------------------------------------------------------------
// Zsh
// ---------------------------------------------------------------------------
const ZSH_SCRIPT: &str = r#"
#compdef tmux-sandbox
# tmux-sandbox zsh completion
# Add the following to your ~/.zshrc:
#   eval "$(tmux-sandbox completions zsh)"

_tmux_sandbox() {
    local -a subcommands
    subcommands=(
        'add:Add project(s) to an existing sandbox'
        'pull:Download, review and pull changes'
        'delete:Tear down sandbox and tmux session'
        'save:Save Claude session state from a running sandbox'
        'saveall:Save Claude session state for all running sandboxes'
        'recreate:Delete and recreate, preserving Claude session'
        'list:List existing sandboxes'
        'completions:Print shell completion script'
    )

    local -a name_commands
    name_commands=(add pull delete save recreate)

    local -a sandbox_names
    sandbox_names=(${(f)"$(tmux-sandbox --complete-sandboxes 2>/dev/null)"})

    local state
    _arguments -C \
        '1:subcommand:->subcommand' \
        '*::args:->args' \
        && return 0

    case $state in
        subcommand)
            _describe 'subcommand' subcommands
            ;;
        args)
            case $words[1] in
                add|pull|save|recreate)
                    _arguments '1:sandbox name:(${sandbox_names[@]})'
                    ;;
                delete)
                    _arguments \
                        '1:sandbox name:(${sandbox_names[@]})' \
                        '--purge[Delete sandbox and purge saved session state]'
                    ;;
                completions)
                    _arguments '1:shell:(bash zsh fish)'
                    ;;
            esac
            ;;
    esac
}

_tmux_sandbox "$@"
"#;

// ---------------------------------------------------------------------------
// Fish
// ---------------------------------------------------------------------------
const FISH_SCRIPT: &str = r#"
# tmux-sandbox fish completion
# Add the following to your ~/.config/fish/config.fish:
#   tmux-sandbox completions fish | source

# Helper: emit sandbox names
function __fish_tmux_sandbox_names
    tmux-sandbox --complete-sandboxes 2>/dev/null
end

# Subcommands that take a sandbox name as their first argument
set -l name_cmds add pull delete save recreate

# Disable file completion globally for tmux-sandbox
complete -c tmux-sandbox -f

# Top-level subcommands
complete -c tmux-sandbox -n '__fish_use_subcommand' -a add        -d 'Add project(s) to an existing sandbox'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a pull       -d 'Download, review and pull changes'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a delete     -d 'Tear down sandbox and tmux session'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a save       -d 'Save Claude session state from a running sandbox'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a saveall    -d 'Save Claude session state for all running sandboxes'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a recreate   -d 'Delete and recreate, preserving Claude session'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a list       -d 'List existing sandboxes'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a completions -d 'Print shell completion script'

# Sandbox-name completions for name-taking subcommands
for cmd in $name_cmds
    complete -c tmux-sandbox \
        -n "__fish_seen_subcommand_from $cmd" \
        -a '(__fish_tmux_sandbox_names)'
end

# delete --purge flag
complete -c tmux-sandbox -n '__fish_seen_subcommand_from delete' \
    -l purge -d 'Delete sandbox and purge saved session state'

# completions shell argument
complete -c tmux-sandbox -n '__fish_seen_subcommand_from completions' \
    -a 'bash zsh fish'
"#;
