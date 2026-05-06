use std::process::{Command, Stdio};

/// Build the SSH command string for tmux send-keys (human-readable).
pub fn ssh_cmd_string(name: &str) -> String {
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

/// Run a command inside the sandbox via SSH (blocking).
pub fn run(name: &str, remote_cmd: &str) -> bool {
    Command::new("ssh")
        .args([
            "-o", "StrictHostKeyChecking=no",
            "-o", "UserKnownHostsFile=/dev/null",
            "-o", "GlobalKnownHostsFile=/dev/null",
            "-o", "LogLevel=ERROR",
            "-o", "ConnectTimeout=10",
            "-o", "ServerAliveInterval=30",
            "-o", "ServerAliveCountMax=3",
            "-o", &format!("ProxyCommand=openshell ssh-proxy --gateway-name openshell --name {}", name),
            &format!("sandbox@openshell-{}", name),
            remote_cmd,
        ])
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Run a command inside the sandbox via SSH (blocking, suppressing stderr).
pub fn run_silent(name: &str, remote_cmd: &str) {
    let _ = Command::new("ssh")
        .args([
            "-o", "StrictHostKeyChecking=no",
            "-o", "UserKnownHostsFile=/dev/null",
            "-o", "GlobalKnownHostsFile=/dev/null",
            "-o", "LogLevel=ERROR",
            "-o", "ConnectTimeout=10",
            "-o", "ServerAliveInterval=30",
            "-o", "ServerAliveCountMax=3",
            "-o", &format!("ProxyCommand=openshell ssh-proxy --gateway-name openshell --name {}", name),
            &format!("sandbox@openshell-{}", name),
            remote_cmd,
        ])
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .output();
}

/// Check if the sandbox is reachable (ssh true).
pub fn is_reachable(name: &str) -> bool {
    run(name, "true")
}

/// Check if a path exists inside the sandbox.
pub fn test_dir(name: &str, path: &str) -> bool {
    Command::new("ssh")
        .args([
            "-o", "StrictHostKeyChecking=no",
            "-o", "UserKnownHostsFile=/dev/null",
            "-o", "GlobalKnownHostsFile=/dev/null",
            "-o", "LogLevel=ERROR",
            "-o", "ConnectTimeout=10",
            "-o", "ServerAliveInterval=30",
            "-o", "ServerAliveCountMax=3",
            "-o", &format!("ProxyCommand=openshell ssh-proxy --gateway-name openshell --name {}", name),
            &format!("sandbox@openshell-{}", name),
            &format!("test -d {}", path),
        ])
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}
