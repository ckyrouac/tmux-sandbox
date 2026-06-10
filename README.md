# tmux-sandbox

> ⚠️ **Work in progress.** This project is primarily for my personal use. It is completely vibe coded and comes with no guarantees of stability, documentation completeness, or suitability for anyone else's setup.

A CLI tool that creates isolated development sandboxes managed through tmux sessions. It handles the full lifecycle: spinning up a sandbox, uploading your projects, configuring credentials, and setting up a multi-pane tmux layout ready for development with your preferred AI coding agent (Claude Code, Goose, Aider, etc.) or without one.

## How it works

When you create a sandbox, tmux-sandbox:

1. Selects projects from `$TMUX_SANDBOX_PROJECTS` (default: `~/projects`) (via fzf or CLI args)
2. Creates a cloud sandbox via the configured provider (currently only supports [OpenShell](https://github.com/nicholasgasior/openshell))
3. Waits for SSH connectivity
4. Uploads your selected projects (including `.git` and `.claude` directories)
5. Uploads API credentials and agent configuration
6. Restores any previously saved session state
7. Creates a tmux session with a 3-pane layout:

```
┌─────────────────────────────┐
│      Shell (editor)         │
├──────────────────┬──────────┤
│  Agent / Shell   │  Shell   │
│  (focused)       │          │
└──────────────────┴──────────┘
```

## Installation

```sh
cargo xtask install
```

This builds a release binary and copies it to `~/.local/bin/tmux-sandbox`.

### Prerequisites

- [tmux](https://github.com/tmux/tmux)
- [fzf](https://github.com/junegunn/fzf) (for interactive project selection)
- [openshell](https://github.com/nicholasgasior/openshell) (sandbox provider)

## Usage

```
tmux-sandbox [<name>]              Create or resume a sandbox
tmux-sandbox add <name>            Add project(s) to an existing sandbox
tmux-sandbox pull <name>           Download, review + pull changes
tmux-sandbox delete <name>         Tear down sandbox and tmux session
tmux-sandbox delete <name> --purge Delete sandbox and purge saved session state
tmux-sandbox save <name>           Save agent session state from a running sandbox
tmux-sandbox recreate <name>       Delete + recreate, preserving agent session
tmux-sandbox list                  List existing sandboxes
```

### Create a sandbox

```sh
# Interactive: prompts for name, opens fzf to select projects (default agent: opencode)
tmux-sandbox

# Named sandbox, interactive project selection
tmux-sandbox my-feature

# Named sandbox with a specific agent
tmux-sandbox my-feature --agent claude
tmux-sandbox my-feature --agent opencode

# Named sandbox with specific projects
tmux-sandbox my-feature -- project-a project-b

# With an initial prompt for the agent
tmux-sandbox my-feature --prompt "Fix the failing tests in src/auth"
```

If you run `tmux-sandbox` from within a project directory under `~/projects`, that project is auto-detected and pre-selected.

If a sandbox with the given name already exists, it resumes the existing session instead of creating a new one.

### List sandboxes

```sh
tmux-sandbox list
```

```
NAME                 PROVIDER        AGENT        TMUX         PROJECTS
----                 --------        -----        ----         --------
my-feature           running         opencode     active       project-a project-b
old-sandbox          absent          claude       none         project-c
```

### Pull changes back

Download changes made inside the sandbox and merge them into your host projects:

```sh
tmux-sandbox pull my-feature
```

For each project with new commits, you get an interactive menu:

- **(c)herry-pick** -- cherry-pick commits one by one
- **(r)ebase** -- rebase onto sandbox changes
- **(a)pply patches** -- generate and apply with `git am`
- **(d)iff** -- show the full diff
- **(s)kip** -- skip this project

### Add projects to an existing sandbox

```sh
tmux-sandbox add my-feature
```

Opens fzf with projects not yet in the sandbox.

### Save session state

```sh
tmux-sandbox save my-feature
```

Manually saves agent session state from the sandbox. This is also done automatically during `delete` and `recreate`.

### Delete a sandbox

```sh
# Preserves session state for later recreate
tmux-sandbox delete my-feature

# Remove everything including saved session state
tmux-sandbox delete my-feature --purge
```

### Recreate a sandbox

```sh
tmux-sandbox recreate my-feature
```

Tears down the sandbox and creates a fresh one with the same name, restoring the previous session state. Useful when the sandbox environment needs a reset but you want to keep your conversation context.

## Environment variables

| Variable | Description | Default |
|---|---|---|
| `SANDBOX_AGENT` | Coding agent to use (`opencode`, `claude`) | `opencode` |
| `SANDBOX_SELECTED_PROJECTS` | Newline-separated list of projects to use (skips fzf) | |
| `SANDBOX_INITIAL_PROMPT` | Initial prompt to send to the agent | |
| `SANDBOX_NO_SWITCH` | Set to `1` to skip attaching to the tmux session | |
| `SANDBOX_POLICY` | Path to OpenShell sandbox policy YAML | auto-detected |
| `OPENSHELL_CREATE_TIMEOUT` | Seconds to wait for sandbox to start | `300` |

## Directory layout

```
~/projects/           # Source git repositories
~/sandboxes/          # Sandbox metadata
  <name>/
    type              # Sandbox provider type (e.g., "openshell")
    agent             # Coding agent type (e.g., "opencode", "claude")
    projects          # Newline-separated project list
    pid               # Background process PID
  .agent-sessions/    # Saved agent session state
    <name>/
      saved-projects  # Project list snapshot for recreate
      opencode/       # opencode session data (when agent=opencode)
      projects/       # Claude session data (when agent=claude)
      sessions/
      file-history/
      todos/
      .claude.json
```

## Architecture

tmux-sandbox uses two independent provider-based systems:

- **`SandboxProvider`** — defines the interface for sandbox backends (create, delete, upload, download, run commands, etc.). Currently the only implementation is `OpenShellProvider`.
- **`AgentProvider`** — defines the interface for coding agent backends (upload config, save/restore session state, build the launch command). Implementations: `OpenCodeAgent` (default) and `ClaudeAgent`.

Adding a new agent requires implementing `AgentProvider` and registering it in `agent::provider::create_agent`.

## Related projects

- **[tmux-sessionizer](https://github.com/ThePrimeagen/tmux-sessionizer)** -- inspired the tmux session management workflow. tmux-sandbox extends this idea to cloud-based sandboxes.
- **[OpenShell](https://github.com/nicholasgasior/openshell)** -- the sandbox runtime that provides container-based development environments with SSH access, file upload/download, and policy-based isolation.
