use std::env;
use std::process::{Command, Stdio};

use crate::config;

fn tmux(args: &[&str]) -> bool {
    Command::new("tmux")
        .args(args)
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn has_session(session: &str) -> bool {
    Command::new("tmux")
        .args(["has-session", &format!("-t={}", session)])
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn new_session(session: &str) {
    let home = config::home_dir();
    tmux(&["new-session", "-ds", session, "-c", &home.to_string_lossy()]);
}

pub fn rename_window(session: &str, window: u32, name: &str) {
    tmux(&[
        "rename-window",
        "-t",
        &format!("{}:{}", session, window),
        name,
    ]);
}

pub fn split_window_v(_session: &str, size: &str, target: &str) {
    tmux(&["split-window", "-v", "-l", size, "-t", target]);
}

pub fn split_window_h(session: &str, size: &str, target: &str) {
    let _ = session;
    tmux(&["split-window", "-h", "-l", size, "-t", target]);
}

pub fn send_keys(target: &str, keys: &str) {
    tmux(&["send-keys", "-t", target, keys, "Enter"]);
}

pub fn select_pane(target: &str) {
    tmux(&["select-pane", "-t", target]);
}

pub fn kill_session(session: &str) {
    let _ = Command::new("tmux")
        .args(["kill-session", "-t", session])
        .stderr(Stdio::null())
        .output();
}

pub fn switch_or_attach(session: &str) {
    if env::var("TMUX").map_or(false, |v| !v.is_empty()) {
        tmux(&["switch-client", "-t", session]);
    } else {
        tmux(&["attach-session", "-t", session]);
    }
}

/// Set up the standard 3-pane layout for a sandbox session.
pub fn setup_sandbox_layout(session: &str, _name: &str, primary_project: &str, connect_cmd: &str, agent_cmd: &str) {
    let sandbox_env_file = config::SANDBOX_ENV_FILE;
    let shell_init = format!("test -f '{}' && . '{}';", sandbox_env_file, sandbox_env_file);
    let primary_dir = format!("{}/{}", config::SANDBOX_MOUNT, primary_project);

    new_session(session);
    rename_window(session, 1, "sandbox");

    // Pane 1 (top): shell, cd into primary project for editor use
    send_keys(
        &format!("{}:1.1", session),
        connect_cmd,
    );

    // Bottom 50% split
    split_window_v(session, "50%", &format!("{}:1", session));

    // Pane 3 (bottom-right): shell, cd into primary project
    split_window_h(session, "50%", &format!("{}:1.2", session));
    send_keys(
        &format!("{}:1.3", session),
        connect_cmd,
    );

    // Pane 2 (bottom-left): agent, launched from /sandbox root
    send_keys(
        &format!("{}:1.2", session),
        connect_cmd,
    );

    // Wait briefly for shells to start, then source env and launch agent from /sandbox
    std::thread::sleep(std::time::Duration::from_millis(500));

    // Top pane and bottom-right: cd into primary project for convenience
    send_keys(
        &format!("{}:1.1", session),
        &format!("{} cd '{}'", shell_init, primary_dir),
    );
    send_keys(
        &format!("{}:1.3", session),
        &format!("{} cd '{}'", shell_init, primary_dir),
    );

    // Agent pane: cd to /sandbox root then launch agent
    send_keys(
        &format!("{}:1.2", session),
        &format!("{} cd '{}' && {}", shell_init, config::SANDBOX_MOUNT, agent_cmd),
    );

    // Focus agent pane
    select_pane(&format!("{}:1.2", session));
}
