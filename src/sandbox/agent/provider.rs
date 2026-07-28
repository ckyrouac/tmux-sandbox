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
    ///
    /// `headroom` indicates whether the headroom context-compression proxy is
    /// enabled. When true, agent configs are rewritten to route through
    /// localhost:8787. When false, they point directly at inference.local.
    fn upload_config(
        &self,
        sandbox: &dyn crate::sandbox::provider::SandboxProvider,
        sandbox_name: &str,
        include_main_config: bool,
        headroom: bool,
    );

    /// Save agent session state from a running sandbox to the host.
    ///
    /// Returns `true` if anything was saved (the sandbox had session state).
    /// `log` receives progress messages; pass `&|_| {}` to suppress output.
    fn save_session_state(
        &self,
        sandbox: &dyn crate::sandbox::provider::SandboxProvider,
        sandbox_name: &str,
        state_dir: &std::path::Path,
        log: &dyn Fn(&str),
    ) -> bool;

    /// Restore previously saved agent session state into a sandbox.
    /// `log` receives progress messages; pass `&|_| {}` to suppress output.
    fn restore_session_state(
        &self,
        sandbox: &dyn crate::sandbox::provider::SandboxProvider,
        sandbox_name: &str,
        state_dir: &std::path::Path,
        log: &dyn Fn(&str),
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

    /// Return any agent-specific lines to append to the instructions file.
    ///
    /// The default implementation returns an empty string.  Override to add
    /// agent-specific tips (e.g. useful flags, how to resume a session).
    fn agents_md_extra(&self) -> String {
        String::new()
    }

    /// The filename this agent reads for root-level instructions.
    ///
    /// Agents look for their own conventional filename when walking up the
    /// directory tree from the working directory:
    /// - opencode → `AGENTS.md`
    /// - claude   → `CLAUDE.md`
    ///
    /// The file is written at `/sandbox/<filename>` so it is found by the
    /// agent regardless of which project subdirectory it is working in.
    fn instructions_filename(&self) -> &str {
        "AGENTS.md"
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

/// Generate and upload the agent instructions file to `/sandbox/<filename>`
/// inside the sandbox (e.g. `AGENTS.md` for opencode, `CLAUDE.md` for claude).
///
/// Agents walk up from their working directory looking for their conventional
/// instructions filename, so a file at the `/sandbox/` root is found
/// regardless of which project subdirectory the agent is operating in.
pub fn write_agents_md(
    sandbox: &dyn crate::sandbox::provider::SandboxProvider,
    sandbox_name: &str,
    agent: &dyn AgentProvider,
    projects: &[String],
) {
    use std::fmt::Write as _;

    let filename = agent.instructions_filename();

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
        "- The sandbox has network access and you can install packages freely (e.g. `dnf install`, `cargo`, `npm`, `pip`)."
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
            eprintln!("Warning: could not create tempdir for {}: {}", filename, e);
            return;
        }
    };
    let instructions_path = tmpdir.path().join(filename);
    if std::fs::write(&instructions_path, &md).is_err() {
        eprintln!("Warning: could not write {} to temp file", filename);
        return;
    }
    sandbox.upload_silent(
        sandbox_name,
        &instructions_path.to_string_lossy(),
        crate::config::SANDBOX_MOUNT,
    );
}
