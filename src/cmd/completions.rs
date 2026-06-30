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

/// Print names that have saved session state (for `purge` completion).
/// Includes both live sandboxes and already-deleted ones.
pub fn print_purgeable_names() {
    let names = crate::sandbox::metadata::list_session_state_names();
    for name in names {
        println!("{}", name);
    }
}

/// Print project names for a given sandbox (for `pull --project` completion).
/// Called as: tmux-sandbox --complete-projects <sandbox-name>
pub fn print_project_names(sandbox_name: &str) {
    if sandbox_name.is_empty() {
        return;
    }
    let projects = crate::sandbox::metadata::read_projects(sandbox_name);
    for project in projects {
        println!("{}", project);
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

    # Complete purgeable names after 'purge'
    if [[ ${cword} -eq 2 && ${words[1]} == "purge" ]]; then
        local purgeable
        purgeable=$(tmux-sandbox --complete-purgeable 2>/dev/null)
        COMPREPLY=($(compgen -W "${purgeable}" -- "${cur}"))
        return
    fi

    # First word: complete subcommands
    if [[ ${cword} -eq 1 ]]; then
        COMPREPLY=($(compgen -W "add pull delete purge save saveall recreate list completions" -- "${cur}"))
        return
    fi

    # 'pull' flags after sandbox name
    if [[ ${words[1]} == "pull" && ${cword} -ge 3 ]]; then
        # After --project, complete project names from that sandbox
        if [[ ${prev} == "--project" ]]; then
            local projects
            projects=$(tmux-sandbox --complete-projects "${words[2]}" 2>/dev/null)
            COMPREPLY=($(compgen -W "${projects}" -- "${cur}"))
            return
        fi
        COMPREPLY=($(compgen -W "--project" -- "${cur}"))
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
# tmux-sandbox zsh completion
# Add the following to your ~/.zshrc:
#   eval "$(tmux-sandbox completions zsh)"

_tmux_sandbox() {
    local -a subcommands sandbox_names purgeable_names

    subcommands=(
        'add:Add project(s) to an existing sandbox'
        'pull:Download, review and pull changes'
        'delete:Tear down sandbox and tmux session'
        'purge:Purge saved session state for a deleted sandbox'
        'save:Save agent session state from a running sandbox'
        'saveall:Save agent session state for all running sandboxes'
        'recreate:Delete and recreate, preserving agent session'
        'list:List existing sandboxes'
        'completions:Print shell completion script'
    )

    # Word 2 is the subcommand
    if (( CURRENT == 2 )); then
        _describe 'subcommand' subcommands
        return
    fi

    # Words 3+ are subcommand arguments; fetch sandbox names lazily
    local subcmd=$words[2]
    sandbox_names=(${(f)"$(tmux-sandbox --complete-sandboxes 2>/dev/null)"})
    purgeable_names=(${(f)"$(tmux-sandbox --complete-purgeable 2>/dev/null)"})

    case $subcmd in
        add|save|recreate)
            (( CURRENT == 3 )) && compadd -a sandbox_names
            ;;
        pull)
            if (( CURRENT == 3 )); then
                compadd -a sandbox_names
            elif [[ $words[CURRENT-1] == "--project" ]]; then
                local -a project_names
                project_names=(${(f)"$(tmux-sandbox --complete-projects $words[3] 2>/dev/null)"})
                compadd -a project_names
            else
                compadd -- --project
            fi
            ;;
        delete)
            case $CURRENT in
                3) compadd -a sandbox_names ;;
                *) compadd -- --purge ;;
            esac
            ;;
        purge)
            (( CURRENT == 3 )) && compadd -a purgeable_names
            ;;
        completions)
            (( CURRENT == 3 )) && compadd bash zsh fish
            ;;
    esac
}

# Register the completion function (works with both eval and fpath)
compdef _tmux_sandbox tmux-sandbox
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

# Helper: emit names with saved session state (for purge)
function __fish_tmux_sandbox_purgeable
    tmux-sandbox --complete-purgeable 2>/dev/null
end

# Helper: emit project names for the sandbox given as the third token on the line
function __fish_tmux_sandbox_projects
    set -l tokens (commandline -opc)
    # tokens[1]=tmux-sandbox tokens[2]=pull tokens[3]=<sandbox-name>
    if set -q tokens[3]
        tmux-sandbox --complete-projects $tokens[3] 2>/dev/null
    end
end

# Subcommands that take a sandbox name as their first argument
set -l name_cmds add pull delete save recreate

# Disable file completion globally for tmux-sandbox
complete -c tmux-sandbox -f

# Top-level subcommands
complete -c tmux-sandbox -n '__fish_use_subcommand' -a add         -d 'Add project(s) to an existing sandbox'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a pull        -d 'Download, review and pull changes'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a delete      -d 'Tear down sandbox and tmux session'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a purge       -d 'Purge saved session state for a deleted sandbox'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a save        -d 'Save agent session state from a running sandbox'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a saveall     -d 'Save agent session state for all running sandboxes'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a recreate    -d 'Delete and recreate, preserving agent session'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a list        -d 'List existing sandboxes'
complete -c tmux-sandbox -n '__fish_use_subcommand' -a completions -d 'Print shell completion script'

# Sandbox-name completions for name-taking subcommands
for cmd in $name_cmds
    complete -c tmux-sandbox \
        -n "__fish_seen_subcommand_from $cmd" \
        -a '(__fish_tmux_sandbox_names)'
end

# Purgeable-name completions for purge
complete -c tmux-sandbox \
    -n '__fish_seen_subcommand_from purge' \
    -a '(__fish_tmux_sandbox_purgeable)'

# delete --purge flag
complete -c tmux-sandbox -n '__fish_seen_subcommand_from delete' \
    -l purge -d 'Delete sandbox and purge saved session state'

# pull --project flag (requires argument; complete project names from the sandbox)
complete -c tmux-sandbox -n '__fish_seen_subcommand_from pull' \
    -l project -r -d 'Only pull changes from this project (repeatable)' \
    -a '(__fish_tmux_sandbox_projects)'

# completions shell argument
complete -c tmux-sandbox -n '__fish_seen_subcommand_from completions' \
    -a 'bash zsh fish'
"#;
