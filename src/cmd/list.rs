use std::fs;

use crate::config;
use crate::name::tmux_session;
use crate::sandbox::{metadata, openshell, tmux};

pub fn cmd_list() -> anyhow::Result<()> {
    let sandboxes_dir = config::sandboxes_dir();

    if !sandboxes_dir.is_dir() {
        println!("No sandboxes found.");
        return Ok(());
    }

    let entries: Vec<_> = fs::read_dir(&sandboxes_dir)
        .map(|rd| rd.flatten().collect())
        .unwrap_or_default();

    if entries.is_empty() {
        println!("No sandboxes found.");
        return Ok(());
    }

    // Check if any openshell-type sandboxes exist
    let mut has_openshell = false;
    for entry in &entries {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = match path.file_name() {
            Some(n) => n.to_string_lossy().to_string(),
            None => continue,
        };
        // Skip hidden dirs like .claude-sessions
        if name.starts_with('.') {
            continue;
        }
        let sandbox_type = metadata::read_type(&name);
        if sandbox_type == "openshell" {
            has_openshell = true;
            break;
        }
    }

    if !has_openshell {
        println!("No sandboxes found.");
        return Ok(());
    }

    // Get OpenShell sandbox statuses
    let openshell_status = openshell::list();

    println!(
        "{:<20} {:<15} {:<12} {}",
        "NAME", "OPENSHELL", "TMUX", "PROJECTS"
    );
    println!(
        "{:<20} {:<15} {:<12} {}",
        "----", "---------", "----", "--------"
    );

    let mut names: Vec<String> = Vec::new();
    for entry in &entries {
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
    names.sort();

    for name in &names {
        let sandbox_type = metadata::read_type(name);
        if sandbox_type != "openshell" {
            continue;
        }

        let session = tmux_session(name);

        // OpenShell status
        let os_status = if !openshell_status.is_empty() && openshell_status.contains(name.as_str())
        {
            "running"
        } else if openshell::get(name) {
            "exists"
        } else {
            "absent"
        };

        // Tmux status
        let tmux_status = if tmux::has_session(&session) {
            "active"
        } else {
            "none"
        };

        // Projects
        let projects = metadata::read_projects(name);
        let projects_str = projects.join(" ");

        println!(
            "{:<20} {:<15} {:<12} {}",
            name, os_status, tmux_status, projects_str
        );
    }

    Ok(())
}
