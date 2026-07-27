use anyhow::bail;

use crate::config;
use crate::name::validate_name;
use crate::sandbox::{metadata, projects, provider};

pub fn cmd_add(args: &[String]) -> anyhow::Result<()> {
    let name = args.first().map(|s| s.as_str()).unwrap_or("");
    if name.is_empty() {
        bail!("usage: tmux-sandbox add <name>");
    }
    validate_name(name)?;

    let sandbox_dir = metadata::sandbox_dir(name);
    if !sandbox_dir.is_dir() {
        bail!("sandbox '{}' does not exist", name);
    }

    // Create provider from stored type
    let sandbox_type = metadata::read_type(name);
    let prov = provider::create_provider(&sandbox_type)?;

    // Verify sandbox is running
    if !prov.exists(name) {
        bail!("sandbox '{}' not found in provider '{}' — recreate it first", name, sandbox_type);
    }

    // Read existing projects
    let existing_projects = metadata::read_projects(name);

    // Enumerate git projects, excluding already-added ones
    let all_git_projects = projects::discover_git_projects();
    let available: Vec<String> = all_git_projects
        .into_iter()
        .filter(|p| !existing_projects.contains(p))
        .collect();

    if available.is_empty() {
        bail!("no additional git projects available to add");
    }

    // Select projects via fzf
    let selected = projects::fzf_select(
        &available,
        "Select projects to add (TAB to toggle, ENTER to confirm)",
        false,
    );

    if selected.is_empty() {
        println!("No projects selected.");
        std::process::exit(0);
    }

    println!("Adding projects to sandbox '{}':", name);
    for p in &selected {
        println!("  - {}", p);
    }

    // Upload each selected project
    let mut upload_success = 0;
    for project in &selected {
        if projects::upload_project(&*prov, name, project) {
            upload_success += 1;
        }
    }

    if upload_success == 0 {
        bail!("all project uploads failed");
    }

    // Run `codegraph init` in each newly added project directory.
    // CODEGRAPH_NO_DAEMON=1 prevents codegraph from spawning a background
    // watcher process that would keep the SSH connection open indefinitely.
    for project in &selected {
        println!("Initializing codegraph for {}...", project);
        let project_path = format!("{}/{}", config::SANDBOX_MOUNT, project);
        let ok = prov.run_cmd(
            name,
            &format!("CODEGRAPH_NO_DAEMON=1 codegraph init {}", project_path),
        );
        if !ok {
            eprintln!("Warning: codegraph init failed for {}", project);
        }
    }

    // Append new projects to metadata file
    metadata::append_projects(name, &selected)?;

    println!();
    println!("Added {} project(s) to sandbox '{}'.", upload_success, name);

    Ok(())
}
