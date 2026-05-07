use std::fs;

use anyhow::bail;

use crate::config;
use crate::name::{tmux_session, validate_name};
use crate::sandbox::{metadata, provider, session_state, tmux};

pub fn cmd_delete(args: &[String]) -> anyhow::Result<()> {
    let mut name = String::new();
    let mut purge = false;

    for arg in args {
        match arg.as_str() {
            "--purge" => purge = true,
            _ => {
                if name.is_empty() {
                    name = arg.clone();
                }
            }
        }
    }

    if name.is_empty() {
        bail!("usage: tmux-sandbox delete <name> [--purge]");
    }
    validate_name(&name)?;

    let sandbox_dir = metadata::sandbox_dir(&name);
    if !sandbox_dir.is_dir() {
        bail!("sandbox '{}' does not exist", name);
    }

    let sandbox_type = metadata::read_type(&name);
    let prov = provider::create_provider(&sandbox_type)?;

    let session = tmux_session(&name);

    // Kill tmux session
    tmux::kill_session(&session);

    // Save session state while sandbox is still running
    session_state::save_session_state(&*prov, &name);

    // Kill the backgrounded host process
    if let Some(pid) = metadata::read_pid(&name) {
        // Check if process exists
        if libc_kill(pid as i32, 0) {
            let _ = libc_kill(pid as i32, 15); // SIGTERM
            // Wait briefly for it to exit
            for _ in 0..10 {
                if !libc_kill(pid as i32, 0) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
    }

    // Delete sandbox via provider
    prov.delete(&name);

    // Remove git remotes from host projects
    let projects = metadata::read_projects(&name);
    let remote_name = format!("openshell-{}", name);
    let projects_dir = config::projects_dir();
    for project in &projects {
        let host_project = projects_dir.join(project);
        if host_project.is_dir() {
            let _ = std::process::Command::new("git")
                .args(["-C", &host_project.to_string_lossy(), "remote", "remove", &remote_name])
                .stderr(std::process::Stdio::null())
                .output();
        }
    }

    // Remove metadata directory
    metadata::remove_sandbox_dir(&name)?;

    // Purge saved session state if requested
    let state_dir = config::session_state_dir().join(&name);
    if purge {
        let _ = fs::remove_dir_all(&state_dir);
        println!("Sandbox '{}' deleted (session state purged).", name);
    } else {
        println!("Sandbox '{}' deleted.", name);
        if state_dir.is_dir() {
            println!("  Session state preserved in {}", state_dir.display());
            println!(
                "  Use --purge to remove, or 'tmux-sandbox recreate {}' to continue.",
                name
            );
        }
    }

    Ok(())
}

/// Check if a process exists (kill -0) or send a signal.
/// Returns true if the process exists/signal was sent successfully.
fn libc_kill(pid: i32, sig: i32) -> bool {
    // Use the kill command since we can't use libc directly without the dep
    std::process::Command::new("kill")
        .args([&format!("-{}", sig), &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}
