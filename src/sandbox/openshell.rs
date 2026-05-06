use std::process::{Command, Stdio};

use anyhow::Context;

use crate::config;

/// Create an OpenShell sandbox (non-blocking, returns child PID).
pub fn create(name: &str) -> anyhow::Result<u32> {
    let policy = config::sandbox_policy();
    let child = Command::new("openshell")
        .args([
            "sandbox",
            "create",
            "--name",
            name,
            "--from",
            config::SANDBOX_IMAGE,
            "--policy",
            &policy.to_string_lossy(),
            "--provider",
            "vertex",
            "--auto-providers",
            "--no-tty",
            "--",
            "sleep",
            "infinity",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to spawn openshell sandbox create")?;

    Ok(child.id())
}

/// Delete an OpenShell sandbox (best-effort, ignores errors).
pub fn delete(name: &str) {
    let _ = Command::new("openshell")
        .args(["sandbox", "delete", name])
        .stderr(Stdio::null())
        .output();
}

/// Check if an OpenShell sandbox exists.
pub fn get(name: &str) -> bool {
    Command::new("openshell")
        .args(["sandbox", "get", name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// List OpenShell sandboxes.
pub fn list() -> String {
    Command::new("openshell")
        .args(["sandbox", "list"])
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}

/// Upload a file/directory to a sandbox.
pub fn upload(name: &str, src: &str, dest: &str) -> bool {
    Command::new("openshell")
        .args(["sandbox", "upload", name, src, dest])
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Upload with --no-git-ignore flag.
pub fn upload_no_gitignore(name: &str, src: &str, dest: &str) -> bool {
    Command::new("openshell")
        .args(["sandbox", "upload", "--no-git-ignore", name, src, dest])
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Upload (silently — stderr suppressed, errors ignored).
pub fn upload_silent(name: &str, src: &str, dest: &str) {
    let _ = Command::new("openshell")
        .args(["sandbox", "upload", name, src, dest])
        .stderr(Stdio::null())
        .output();
}

/// Download a path from a sandbox.
pub fn download(name: &str, sandbox_path: &str, dest: &str) -> bool {
    Command::new("openshell")
        .args(["sandbox", "download", name, sandbox_path, dest])
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}
