use std::env;
use std::path::PathBuf;

pub const SANDBOX_MOUNT: &str = "/sandbox";
pub const SANDBOX_ENV_FILE: &str = "/sandbox/.sandbox-env";
pub const SANDBOX_IMAGE: &str = "quay.io/ckyrouac/sandbox:latest";

pub fn home_dir() -> PathBuf {
    PathBuf::from(env::var("HOME").unwrap_or_else(|_| "/root".to_string()))
}

pub fn projects_dir() -> PathBuf {
    home_dir().join("projects")
}

pub fn sandboxes_dir() -> PathBuf {
    home_dir().join("sandboxes")
}

/// Root directory for saved agent session state.
/// Each sandbox gets a subdirectory: `<session_state_dir>/<sandbox-name>/`.
pub fn session_state_dir() -> PathBuf {
    sandboxes_dir().join(".agent-sessions")
}

pub fn sandbox_policy() -> PathBuf {
    if let Ok(val) = env::var("SANDBOX_POLICY") {
        return PathBuf::from(val);
    }
    // Resolve SCRIPT_DIR equivalent: the directory containing the binary
    // Then go up one level to find the repo root
    if let Ok(exe) = env::current_exe() {
        if let Ok(resolved) = exe.canonicalize() {
            if let Some(bin_dir) = resolved.parent() {
                // Check if we're in target/debug or target/release
                let repo_dir = if bin_dir.ends_with("debug") || bin_dir.ends_with("release") {
                    bin_dir.parent().and_then(|p| p.parent())
                } else {
                    bin_dir.parent()
                };
                if let Some(repo) = repo_dir {
                    let policy = repo.join("dotconfig/openshell/sandbox-policy.yaml");
                    if policy.exists() {
                        return policy;
                    }
                }
            }
        }
    }
    // Fall back to dotfiles repo path
    home_dir()
        .join("projects/dotfiles/dotconfig/openshell/sandbox-policy.yaml")
}
