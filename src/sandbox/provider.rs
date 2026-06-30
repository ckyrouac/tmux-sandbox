use anyhow::bail;

/// Trait representing a sandbox provider backend.
///
/// Each provider implements the full lifecycle of a sandbox: creation,
/// deletion, file transfer, command execution, and status queries.
pub trait SandboxProvider {
    /// Provider type identifier stored in metadata (e.g., "openshell").
    fn provider_type(&self) -> &str;

    /// Create a new sandbox. Returns a background process PID.
    fn create(&self, name: &str) -> anyhow::Result<u32>;

    /// Apply post-creation configuration (e.g., set restart policy).
    /// Best-effort: errors are ignored.
    fn configure_restart_policy(&self, _name: &str) {}

    /// Ensure the sandbox container is running, starting it if it was stopped
    /// (e.g., after a host reboot). Returns an error if it cannot be started.
    fn ensure_running(&self, _name: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// Delete a sandbox (best-effort, ignores errors).
    fn delete(&self, name: &str);

    /// Check if a sandbox exists.
    fn exists(&self, name: &str) -> bool;

    /// Get provider-specific status for display (e.g., "running", "exists", "absent").
    fn status(&self, name: &str) -> &'static str;

    /// Check if the sandbox is reachable (ready for commands).
    fn is_reachable(&self, name: &str) -> bool;

    /// Upload a file/directory to the sandbox.
    fn upload(&self, name: &str, src: &str, dest: &str) -> bool;

    /// Upload without gitignore filtering.
    fn upload_no_gitignore(&self, name: &str, src: &str, dest: &str) -> bool;

    /// Upload silently (errors ignored).
    fn upload_silent(&self, name: &str, src: &str, dest: &str);

    /// Download a path from the sandbox.
    fn download(&self, name: &str, sandbox_path: &str, dest: &str) -> bool;

    /// Run a command inside the sandbox (blocking). Returns success.
    fn run_cmd(&self, name: &str, cmd: &str) -> bool;

    /// Run a command inside the sandbox silently.
    fn run_cmd_silent(&self, name: &str, cmd: &str);

    /// Run a command inside the sandbox and return its stdout, or None on failure.
    fn run_cmd_output(&self, name: &str, cmd: &str) -> Option<String>;

    /// Check if a directory exists inside the sandbox.
    fn test_dir(&self, name: &str, path: &str) -> bool;

    /// Get the shell command string for interactive access (used in tmux send-keys).
    fn shell_cmd(&self, name: &str) -> String;
}

/// Create a provider instance from a type string (read from metadata).
pub fn create_provider(provider_type: &str) -> anyhow::Result<Box<dyn SandboxProvider>> {
    match provider_type {
        "openshell" => Ok(Box::new(super::openshell::OpenShellProvider)),
        _ => bail!("unknown sandbox provider: {}", provider_type),
    }
}
