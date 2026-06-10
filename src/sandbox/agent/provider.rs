use anyhow::bail;

/// Trait representing a coding agent backend.
///
/// Each agent provider knows how to:
///   - Upload its own config files into the sandbox.
///   - Save and restore session state.
///   - Build the shell command that launches the agent in the tmux pane.
pub trait AgentProvider {
    /// Agent type identifier stored in metadata (e.g., "opencode", "claude").
    fn agent_type(&self) -> &str;

    /// Upload agent configuration files into the sandbox.
    ///
    /// `include_main_config` controls whether the top-level config file
    /// (e.g. `~/.claude.json`) is included. It is typically `true` on first
    /// create and `false` on resume (where the sandbox already has it).
    fn upload_config(
        &self,
        sandbox: &dyn crate::sandbox::provider::SandboxProvider,
        sandbox_name: &str,
        include_main_config: bool,
    );

    /// Save agent session state from a running sandbox to the host.
    ///
    /// Returns `true` if anything was saved (the sandbox had session state).
    fn save_session_state(
        &self,
        sandbox: &dyn crate::sandbox::provider::SandboxProvider,
        sandbox_name: &str,
        state_dir: &std::path::Path,
    ) -> bool;

    /// Restore previously saved agent session state into a sandbox.
    fn restore_session_state(
        &self,
        sandbox: &dyn crate::sandbox::provider::SandboxProvider,
        sandbox_name: &str,
        state_dir: &std::path::Path,
    );

    /// Build the shell command that launches the agent in the tmux pane.
    ///
    /// The agent is always started in `SANDBOX_MOUNT` (`/sandbox`), which
    /// contains all uploaded projects as subdirectories. An `AGENTS.md` file
    /// at that root describes the layout to the agent.
    ///
    /// `prompt` is an optional initial prompt to pass to the agent. If empty
    /// the agent should start normally (or continue a previous session).
    ///
    /// `has_session_state` indicates whether previously saved session state
    /// was found; agents may use this to continue a previous conversation.
    fn agent_cmd(&self, prompt: &str, has_session_state: bool) -> String;

    /// Return any agent-specific lines to append to the AGENTS.md file.
    ///
    /// The default implementation returns an empty string.  Override to add
    /// agent-specific tips (e.g. useful flags, how to resume a session).
    fn agents_md_extra(&self) -> String {
        String::new()
    }
}

/// Create an agent provider from a type string (read from metadata).
pub fn create_agent(agent_type: &str) -> anyhow::Result<Box<dyn AgentProvider>> {
    match agent_type {
        "opencode" => Ok(Box::new(super::opencode::OpenCodeAgent)),
        "claude" => Ok(Box::new(super::claude::ClaudeAgent)),
        _ => bail!("unknown agent type: {}", agent_type),
    }
}

/// Default agent type used when none is specified.
pub const DEFAULT_AGENT: &str = "opencode";

/// Generate and upload `AGENTS.md` to `/sandbox/AGENTS.md` inside the sandbox.
///
/// This file is automatically read by most coding agents and tells them about
/// the sandbox environment: where projects live, how to commit, etc.
pub fn write_agents_md(
    sandbox: &dyn crate::sandbox::provider::SandboxProvider,
    sandbox_name: &str,
    agent: &dyn AgentProvider,
    projects: &[String],
) {
    use std::fmt::Write as _;

    let mut md = String::new();
    let _ = writeln!(md, "# Sandbox Agent Instructions");
    let _ = writeln!(md);
    let _ = writeln!(md, "You are running inside an isolated development sandbox.");
    let _ = writeln!(md);
    let _ = writeln!(md, "## Layout");
    let _ = writeln!(md);
    let _ = writeln!(
        md,
        "All projects are mounted under `/sandbox/`. Your working directory is `/sandbox/`."
    );
    let _ = writeln!(md);
    let _ = writeln!(md, "### Projects");
    let _ = writeln!(md);
    for project in projects {
        let _ = writeln!(md, "- `/sandbox/{}`", project);
    }
    let _ = writeln!(md);
    let _ = writeln!(md, "## Guidelines");
    let _ = writeln!(md);
    let _ = writeln!(md, "- Make changes inside the project directories listed above.");
    let _ = writeln!(md, "- Commit your work with `git commit` inside each project.");
    let _ = writeln!(
        md,
        "- Do not install system packages or modify anything outside `/sandbox/`."
    );
    let _ = writeln!(
        md,
        "- The sandbox has network access. Use it to fetch dependencies (`cargo`, `npm`, etc.)."
    );
    let _ = writeln!(md);

    let extra = agent.agents_md_extra();
    if !extra.is_empty() {
        let _ = writeln!(md, "## Agent Notes");
        let _ = writeln!(md);
        let _ = write!(md, "{}", extra);
    }

    // Write to a temp file and upload
    let tmpdir = match tempfile::tempdir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("Warning: could not create tempdir for AGENTS.md: {}", e);
            return;
        }
    };
    let agents_md_path = tmpdir.path().join("AGENTS.md");
    if std::fs::write(&agents_md_path, &md).is_err() {
        eprintln!("Warning: could not write AGENTS.md to temp file");
        return;
    }
    sandbox.upload_silent(
        sandbox_name,
        &agents_md_path.to_string_lossy(),
        crate::config::SANDBOX_MOUNT,
    );
}
