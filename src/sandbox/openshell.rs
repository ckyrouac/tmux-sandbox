use std::process::{Command, Stdio};

use anyhow::Context;

use crate::config;
use super::provider::SandboxProvider;

pub struct OpenShellProvider;

impl SandboxProvider for OpenShellProvider {
    fn provider_type(&self) -> &str {
        "openshell"
    }

    fn create(&self, name: &str) -> anyhow::Result<u32> {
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

    fn delete(&self, name: &str) {
        let _ = Command::new("openshell")
            .args(["sandbox", "delete", name])
            .stderr(Stdio::null())
            .output();
    }

    fn exists(&self, name: &str) -> bool {
        Command::new("openshell")
            .args(["sandbox", "get", name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn status(&self, name: &str) -> &'static str {
        let list_output = openshell_list();
        if !list_output.is_empty() && list_output.contains(name) {
            "running"
        } else if self.exists(name) {
            "exists"
        } else {
            "absent"
        }
    }

    fn is_reachable(&self, name: &str) -> bool {
        self.run_cmd(name, "true")
    }

    fn upload(&self, name: &str, src: &str, dest: &str) -> bool {
        Command::new("openshell")
            .args(["sandbox", "upload", name, src, dest])
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn upload_no_gitignore(&self, name: &str, src: &str, dest: &str) -> bool {
        Command::new("openshell")
            .args(["sandbox", "upload", "--no-git-ignore", name, src, dest])
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn upload_silent(&self, name: &str, src: &str, dest: &str) {
        let _ = Command::new("openshell")
            .args(["sandbox", "upload", name, src, dest])
            .stderr(Stdio::null())
            .output();
    }

    fn download(&self, name: &str, sandbox_path: &str, dest: &str) -> bool {
        Command::new("openshell")
            .args(["sandbox", "download", name, sandbox_path, dest])
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn run_cmd(&self, name: &str, cmd: &str) -> bool {
        Command::new("ssh")
            .args(ssh_args(name))
            .arg(cmd)
            .stderr(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn run_cmd_silent(&self, name: &str, cmd: &str) {
        let _ = Command::new("ssh")
            .args(ssh_args(name))
            .arg(cmd)
            .stderr(Stdio::null())
            .stdout(Stdio::null())
            .output();
    }

    fn test_dir(&self, name: &str, path: &str) -> bool {
        Command::new("ssh")
            .args(ssh_args(name))
            .arg(format!("test -d {}", path))
            .stderr(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn shell_cmd(&self, name: &str) -> String {
        format!(
            "ssh -t \
-o StrictHostKeyChecking=no \
-o UserKnownHostsFile=/dev/null \
-o GlobalKnownHostsFile=/dev/null \
-o LogLevel=ERROR \
-o ConnectTimeout=10 \
-o ServerAliveInterval=30 \
-o ServerAliveCountMax=3 \
-o 'ProxyCommand=openshell ssh-proxy --gateway-name openshell --name {name}' \
sandbox@openshell-{name}"
        )
    }
}

/// Build the common SSH argument list for OpenShell sandboxes.
fn ssh_args(name: &str) -> Vec<String> {
    vec![
        "-o".to_string(), "StrictHostKeyChecking=no".to_string(),
        "-o".to_string(), "UserKnownHostsFile=/dev/null".to_string(),
        "-o".to_string(), "GlobalKnownHostsFile=/dev/null".to_string(),
        "-o".to_string(), "LogLevel=ERROR".to_string(),
        "-o".to_string(), "ConnectTimeout=10".to_string(),
        "-o".to_string(), "ServerAliveInterval=30".to_string(),
        "-o".to_string(), "ServerAliveCountMax=3".to_string(),
        "-o".to_string(), format!("ProxyCommand=openshell ssh-proxy --gateway-name openshell --name {}", name),
        format!("sandbox@openshell-{}", name),
    ]
}

/// List OpenShell sandboxes (raw output).
fn openshell_list() -> String {
    Command::new("openshell")
        .args(["sandbox", "list"])
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}
