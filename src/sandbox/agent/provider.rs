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
    /// `primary_project` is the name of the project directory (relative to
    /// `/sandbox`) that the agent should open.
    ///
    /// `prompt` is an optional initial prompt to pass to the agent. If empty
    /// the agent should start normally.
    ///
    /// `has_session_state` indicates whether previously saved session state
    /// was found; agents may use this to continue a previous conversation.
    fn agent_cmd(
        &self,
        primary_project: &str,
        prompt: &str,
        has_session_state: bool,
    ) -> String;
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
