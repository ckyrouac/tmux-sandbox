use std::fs;
use std::path::PathBuf;

use anyhow::bail;

use crate::config;
use crate::sandbox::agent::provider::DEFAULT_AGENT;

pub fn sandbox_dir(name: &str) -> PathBuf {
    config::sandboxes_dir().join(name)
}

pub fn read_type(name: &str) -> String {
    let type_file = sandbox_dir(name).join("type");
    fs::read_to_string(&type_file)
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "openshell".to_string())
}

pub fn write_type(name: &str, sandbox_type: &str) -> anyhow::Result<()> {
    let dir = sandbox_dir(name);
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("type"), sandbox_type)?;
    Ok(())
}

/// Read the agent type for a sandbox. Falls back to the default agent if unset.
pub fn read_agent(name: &str) -> String {
    let agent_file = sandbox_dir(name).join("agent");
    fs::read_to_string(&agent_file)
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| DEFAULT_AGENT.to_string())
}

/// Persist the agent type for a sandbox.
pub fn write_agent(name: &str, agent_type: &str) -> anyhow::Result<()> {
    let dir = sandbox_dir(name);
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("agent"), agent_type)?;
    Ok(())
}

/// Read whether the headroom proxy is enabled for a sandbox. Defaults to false.
pub fn read_headroom(name: &str) -> bool {
    let file = sandbox_dir(name).join("headroom");
    fs::read_to_string(&file)
        .map(|s| s.trim() == "1")
        .unwrap_or(false)
}

/// Persist whether the headroom proxy is enabled for a sandbox.
pub fn write_headroom(name: &str, enabled: bool) -> anyhow::Result<()> {
    let dir = sandbox_dir(name);
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("headroom"), if enabled { "1" } else { "0" })?;
    Ok(())
}

pub fn read_projects(name: &str) -> Vec<String> {
    let projects_file = sandbox_dir(name).join("projects");
    fs::read_to_string(&projects_file)
        .map(|s| {
            s.lines()
                .filter(|l| !l.is_empty())
                .map(|l| l.to_string())
                .collect()
        })
        .unwrap_or_default()
}

pub fn write_projects(name: &str, projects: &[String]) -> anyhow::Result<()> {
    let dir = sandbox_dir(name);
    fs::create_dir_all(&dir)?;
    let content = projects.join("\n");
    fs::write(dir.join("projects"), format!("{}\n", content))?;
    Ok(())
}

pub fn append_projects(name: &str, new_projects: &[String]) -> anyhow::Result<()> {
    let projects_file = sandbox_dir(name).join("projects");
    let mut content = fs::read_to_string(&projects_file).unwrap_or_default();
    for p in new_projects {
        if !content.ends_with('\n') && !content.is_empty() {
            content.push('\n');
        }
        content.push_str(p);
        content.push('\n');
    }
    fs::write(&projects_file, content)?;
    Ok(())
}

pub fn read_pid(name: &str) -> Option<u32> {
    let pid_file = sandbox_dir(name).join("pid");
    fs::read_to_string(&pid_file)
        .ok()
        .and_then(|s| s.trim().parse().ok())
}

pub fn write_pid(name: &str, pid: u32) -> anyhow::Result<()> {
    let dir = sandbox_dir(name);
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("pid"), pid.to_string())?;
    Ok(())
}

/// List all sandbox names from the sandboxes directory.
/// Returns names sorted alphabetically, skipping hidden directories.
/// Intentionally does no provider validation — used for fast shell completion.
pub fn list_sandbox_names() -> Vec<String> {
    let sandboxes_dir = config::sandboxes_dir();
    if !sandboxes_dir.is_dir() {
        return vec![];
    }
    let mut names = Vec::new();
    if let Ok(entries) = fs::read_dir(&sandboxes_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if let Some(n) = path.file_name() {
                let name = n.to_string_lossy().to_string();
                if !name.starts_with('.') {
                    names.push(name);
                }
            }
        }
    }
    names.sort();
    names
}

/// List sandbox names that have saved session state.
/// Used for shell completion of the `purge` subcommand — the sandbox itself
/// may already be deleted, so we enumerate `.agent-sessions/` directly.
pub fn list_session_state_names() -> Vec<String> {
    let state_dir = config::session_state_dir();
    if !state_dir.is_dir() {
        return vec![];
    }
    let mut names = Vec::new();
    if let Ok(entries) = fs::read_dir(&state_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if let Some(n) = path.file_name() {
                let name = n.to_string_lossy().to_string();
                if !name.starts_with('.') {
                    names.push(name);
                }
            }
        }
    }
    names.sort();
    names
}

pub fn remove_sandbox_dir(name: &str) -> anyhow::Result<()> {
    let dir = sandbox_dir(name);
    if dir.is_dir() {
        fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

pub fn primary_project(name: &str) -> anyhow::Result<String> {
    let projects = read_projects(name);
    if projects.is_empty() {
        bail!("no projects found in sandbox '{}'", name);
    }
    Ok(projects[0].clone())
}
