use std::process::{Command, Stdio};
use std::io::Write;

use crate::config;
use super::provider::SandboxProvider;

/// Discover git projects in ~/projects.
pub fn discover_git_projects() -> Vec<String> {
    let projects_dir = config::projects_dir();
    let mut projects = Vec::new();

    if let Ok(entries) = std::fs::read_dir(&projects_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            // Check if it's a git repo
            let git_check = Command::new("git")
                .args(["-C", &path.to_string_lossy(), "rev-parse", "--git-dir"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if git_check.map_or(false, |s| s.success()) {
                if let Some(name) = path.file_name() {
                    projects.push(name.to_string_lossy().to_string());
                }
            }
        }
    }

    projects.sort();
    projects
}

/// Run fzf with the given items and header. Returns selected items.
pub fn fzf_select(items: &[String], header: &str, preselect_first: bool) -> Vec<String> {
    let mut args = vec![
        "--multi".to_string(),
        "--reverse".to_string(),
        format!("--header={}", header),
    ];

    if preselect_first {
        args.push("--bind".to_string());
        args.push("start:toggle".to_string());
    }

    let mut child = match Command::new("fzf")
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return Vec::new(),
    };

    if let Some(mut stdin) = child.stdin.take() {
        let input = items.join("\n");
        let _ = stdin.write_all(input.as_bytes());
        let _ = stdin.write_all(b"\n");
    }

    let output = match child.wait_with_output() {
        Ok(o) => o,
        Err(_) => return Vec::new(),
    };

    if !output.status.success() {
        return Vec::new();
    }

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect()
}

/// Upload a single file to a sandbox directory (no gitignore filtering).
/// Returns true on success.
pub fn upload_file_silent(provider: &dyn SandboxProvider, name: &str, src_file: &str, dest_dir: &str) {
    provider.upload_silent(name, src_file, dest_dir);
}

/// Upload a project (and its .git and .claude dirs) to a sandbox.
/// Returns true on success.
pub fn upload_project(provider: &dyn SandboxProvider, name: &str, project: &str) -> bool {
    let projects_dir = config::projects_dir();
    let project_root = projects_dir.join(project);
    let project_root_str = project_root.to_string_lossy().to_string();
    // openshell upload places the source *inside* the destination (like cp),
    // so upload to SANDBOX_MOUNT to create SANDBOX_MOUNT/project/.
    let sandbox_dest = config::SANDBOX_MOUNT;
    let project_dest = format!("{}/{}", config::SANDBOX_MOUNT, project);

    println!("Uploading {}...", project);
    if !provider.upload(name, &project_root_str, sandbox_dest) {
        eprintln!("Warning: failed to upload {}, skipping", project);
        return false;
    }

    // Upload .git directory (excluded by default gitignore filtering)
    let git_dir = project_root.join(".git");
    if git_dir.is_dir() {
        provider.upload_no_gitignore(
            name,
            &git_dir.to_string_lossy(),
            &project_dest,
        );
    }

    // Upload .claude directory if present
    let claude_dir = project_root.join(".claude");
    if claude_dir.is_dir() {
        provider.upload_silent(
            name,
            &claude_dir.to_string_lossy(),
            &project_dest,
        );
        println!("Uploaded .claude directory to {}", project);
    }

    true
}
