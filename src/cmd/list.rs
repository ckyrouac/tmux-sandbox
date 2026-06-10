use std::fs;

use crate::config;
use crate::name::tmux_session;
use crate::sandbox::{metadata, provider, tmux};
use crate::sandbox::agent;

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

    // Collect sandbox names, skipping hidden dirs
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

    if names.is_empty() {
        println!("No sandboxes found.");
        return Ok(());
    }

    // Check if any sandboxes have a known provider type
    let has_valid = names
        .iter()
        .any(|name| provider::create_provider(&metadata::read_type(name)).is_ok());

    if !has_valid {
        println!("No sandboxes found.");
        return Ok(());
    }

    println!(
        "{:<20} {:<15} {:<12} {:<12} {}",
        "NAME", "PROVIDER", "AGENT", "TMUX", "PROJECTS"
    );
    println!(
        "{:<20} {:<15} {:<12} {:<12} {}",
        "----", "--------", "-----", "----", "--------"
    );

    for name in &names {
        let sandbox_type = metadata::read_type(name);
        let prov = match provider::create_provider(&sandbox_type) {
            Ok(p) => p,
            Err(_) => continue,
        };

        let agent_type = metadata::read_agent(name);
        // Show the raw string even if it's an unknown agent
        let agent_display = agent::provider::create_agent(&agent_type)
            .map(|a| a.agent_type().to_string())
            .unwrap_or_else(|_| format!("{}(?)", agent_type));

        let session = tmux_session(name);

        let prov_status = prov.status(name);

        let tmux_status = if tmux::has_session(&session) {
            "active"
        } else {
            "none"
        };

        let projects = metadata::read_projects(name);
        let projects_str = projects.join(" ");

        println!(
            "{:<20} {:<15} {:<12} {:<12} {}",
            name, prov_status, agent_display, tmux_status, projects_str
        );
    }

    Ok(())
}
