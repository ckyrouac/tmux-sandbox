use std::fs;

use crate::config;
use super::metadata;
use super::provider::SandboxProvider;

/// Save Claude Code session state from a running sandbox.
pub fn save_session_state(provider: &dyn SandboxProvider, name: &str) {
    let state_dir = config::session_state_dir().join(name);

    // Check sandbox is reachable
    if !provider.is_reachable(name) {
        eprintln!(
            "Warning: sandbox '{}' not reachable, skipping session save",
            name
        );
        return;
    }

    // Check that ~/.claude/projects exists
    if !provider.test_dir(name, "~/.claude/projects") {
        println!("No Claude session state found in sandbox '{}'.", name);
        return;
    }

    println!("Saving Claude session state...");

    // Start fresh
    let _ = fs::remove_dir_all(&state_dir);
    let _ = fs::create_dir_all(&state_dir);

    // Download session-critical directories and files.
    // sessions/ is included because claude --continue uses it to locate the most
    // recent conversation; without it the session reference is broken after recreate.
    for subdir in &["projects", "sessions", "file-history", "todos"] {
        if provider.test_dir(name, &format!("~/.claude/{}", subdir)) {
            let dest = state_dir.join(subdir);
            if !provider.download(
                name,
                &format!("/sandbox/.claude/{}", subdir),
                &dest.to_string_lossy(),
            ) {
                eprintln!("Warning: failed to download {}", subdir);
            }
        }
    }

    // Download .claude.json
    if !provider.download(
        name,
        "/sandbox/.claude.json",
        &state_dir.join(".claude.json").to_string_lossy(),
    ) {
        eprintln!("Warning: failed to download .claude.json");
    }

    // Save project list for non-interactive recreate
    let sandbox_dir = metadata::sandbox_dir(name);
    let projects_file = sandbox_dir.join("projects");
    if projects_file.is_file() {
        let _ = fs::copy(&projects_file, state_dir.join("saved-projects"));
    }

    println!("Session state saved to {}", state_dir.display());
}

/// Restore previously saved Claude Code session state into a sandbox.
pub fn restore_session_state(provider: &dyn SandboxProvider, name: &str) {
    let state_dir = config::session_state_dir().join(name);

    if !state_dir.is_dir() {
        return;
    }

    println!("Restoring Claude session state...");

    // Ensure ~/.claude exists in sandbox
    provider.run_cmd_silent(name, "mkdir -p ~/.claude");

    // Upload session directories.
    // openshell upload places the source *inside* the destination (like cp),
    // so upload into /sandbox/.claude/ — not /sandbox/.claude/$subdir — to
    // restore e.g. /sandbox/.claude/projects/ instead of /sandbox/.claude/projects/projects/.
    for subdir in &["projects", "sessions", "file-history", "todos"] {
        let src = state_dir.join(subdir);
        if src.is_dir() {
            if !provider.upload(
                name,
                &src.to_string_lossy(),
                "/sandbox/.claude/",
            ) {
                eprintln!("Warning: failed to upload {}", subdir);
            }
        }
    }

    // Upload .claude.json
    let claude_json = state_dir.join(".claude.json");
    if claude_json.is_file() {
        if !provider.upload(
            name,
            &claude_json.to_string_lossy(),
            "/sandbox/.claude.json",
        ) {
            eprintln!("Warning: failed to upload .claude.json");
        }
    }

    println!("Session state restored.");
}
