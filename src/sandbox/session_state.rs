use std::fs;

use crate::config;
use super::agent::provider::AgentProvider;
use super::metadata;
use super::provider::SandboxProvider;

/// Save agent session state from a running sandbox to the host.
/// `log` receives progress messages; pass `&|_| {}` to suppress output.
pub fn save_session_state(
    sandbox: &dyn SandboxProvider,
    agent: &dyn AgentProvider,
    sandbox_name: &str,
    log: &dyn Fn(&str),
) {
    let state_dir = config::session_state_dir().join(sandbox_name);

    // Check sandbox is reachable
    if !sandbox.is_reachable(sandbox_name) {
        log(&format!(
            "Warning: sandbox '{}' not reachable, skipping session save",
            sandbox_name
        ));
        return;
    }

    agent.save_session_state(sandbox, sandbox_name, &state_dir, log);

    // Always save the project list so recreate knows what to restore.
    let sandbox_dir = metadata::sandbox_dir(sandbox_name);
    let projects_file = sandbox_dir.join("projects");
    if projects_file.is_file() {
        let _ = fs::create_dir_all(&state_dir);
        let _ = fs::copy(&projects_file, state_dir.join("saved-projects"));
    }
}

/// Restore previously saved agent session state into a sandbox.
/// `log` receives progress messages; pass `&|_| {}` to suppress output.
pub fn restore_session_state(
    sandbox: &dyn SandboxProvider,
    agent: &dyn AgentProvider,
    sandbox_name: &str,
    log: &dyn Fn(&str),
) {
    let state_dir = config::session_state_dir().join(sandbox_name);

    if !state_dir.is_dir() {
        return;
    }

    agent.restore_session_state(sandbox, sandbox_name, &state_dir, log);
}

/// Returns true if saved session state exists for the given sandbox.
pub fn has_session_state(sandbox_name: &str) -> bool {
    config::session_state_dir().join(sandbox_name).is_dir()
}
