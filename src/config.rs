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
    home_dir().join(".local/share/tmux-sandbox/sandbox-policy.yaml")
}

/// Path to the UI sandbox list cache file.
pub fn ui_cache_path() -> PathBuf {
    home_dir().join(".local/share/tmux-sandbox/ui-cache.json")
}

/// Path to the UI persistent state file (MRU sandbox list, etc.).
pub fn ui_state_path() -> PathBuf {
    home_dir().join(".local/share/tmux-sandbox/ui-state.json")
}

/// Directory for per-project flock lockfiles, used to serialize concurrent
/// git branch operations across multiple sandbox create/pull/add invocations.
pub fn locks_dir() -> PathBuf {
    sandboxes_dir().join(".locks")
}
