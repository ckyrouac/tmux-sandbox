use std::io::{self, BufRead, Write};

use anyhow::bail;

use crate::name::validate_name;
use crate::sandbox::{metadata, provider, pull};

pub fn cmd_pull(args: &[String]) -> anyhow::Result<()> {
    let name = args.first().map(|s| s.as_str()).unwrap_or("");
    if name.is_empty() {
        bail!("usage: tmux-sandbox pull <name> [--project <project>]...");
    }
    validate_name(name)?;

    // Parse --project flags
    let mut filter_projects: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--project" {
            i += 1;
            if i >= args.len() {
                bail!("--project requires an argument");
            }
            filter_projects.push(args[i].clone());
        } else {
            bail!("unknown argument: {}", args[i]);
        }
        i += 1;
    }

    let sandbox_dir = metadata::sandbox_dir(name);
    if !sandbox_dir.is_dir() {
        bail!("sandbox '{}' does not exist", name);
    }

    let all_projects = metadata::read_projects(name);
    if all_projects.is_empty() {
        println!("No projects found in sandbox '{}'.", name);
        return Ok(());
    }

    if !filter_projects.is_empty() {
        for p in &filter_projects {
            if !all_projects.contains(p) {
                bail!(
                    "project '{}' is not in sandbox '{}'. Available: {}",
                    p,
                    name,
                    all_projects.join(", ")
                );
            }
        }
    }

    let projects: Vec<String> = if filter_projects.is_empty() {
        all_projects
    } else {
        filter_projects
    };

    let sandbox_type = metadata::read_type(name);
    let prov = provider::create_provider(&sandbox_type)?;

    if !prov.exists(name) {
        bail!("sandbox '{}' not found in provider '{}'", name, sandbox_type);
    }

    let tmpdir = tempfile::tempdir()?;
    let mut project_count = 0;

    for project in &projects {
        // Phase 1: prepare
        let info = match pull::prepare_project(&*prov, name, project, tmpdir.path(), |msg| {
            println!("{}", msg)
        }) {
            Ok(Some(info)) => info,
            Ok(None) => continue,
            Err(e) => {
                eprintln!("Warning: {}", e);
                continue;
            }
        };

        // Display commit log and diff stat
        println!();
        println!("━━━ {} ━━━", project);
        println!();
        println!("New commits:");
        for c in &info.commits {
            println!("  {}", c);
        }
        println!();
        println!("Diff summary:");
        for line in &info.diff_stat {
            println!("  {}", line);
        }
        println!();

        // Phase 2: interactive action selection
        loop {
            print!("(c)herry-pick, (r)ebase, (a)pply patches, (d)iff, (s)kip? ");
            io::stdout().flush()?;

            let stdin = io::stdin();
            let mut line = String::new();
            stdin.lock().read_line(&mut line)?;
            let action_char = line.trim().chars().next().unwrap_or(' ');
            println!();

            let action = match action_char {
                'c' => pull::PullAction::CherryPick,
                'r' => pull::PullAction::Rebase,
                'a' => pull::PullAction::ApplyPatches,
                's' => pull::PullAction::Skip,
                'd' => {
                    // Show full diff inline and re-prompt
                    let remote_head_ref = format!("{}/HEAD", info.remote_name);
                    let diff_range = format!("HEAD...{}", remote_head_ref);
                    let host_str = info.host_path.to_string_lossy().to_string();
                    let ok = std::process::Command::new("git")
                        .args(["-C", &host_str, "diff", &diff_range])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    if !ok {
                        let fallback = format!("{}...{}", info.host_head, info.sandbox_head);
                        let _ = std::process::Command::new("git")
                            .args(["-C", &host_str, "diff", &fallback])
                            .status();
                    }
                    continue;
                }
                _ => {
                    println!("Invalid option.");
                    continue;
                }
            };

            // Apply the chosen action
            match pull::apply_action(&info, action, |msg| println!("{}", msg)) {
                pull::PullActionResult::Ok => {}
                pull::PullActionResult::Conflict(msg) => {
                    println!("{}", msg);
                }
                pull::PullActionResult::Error(e) => {
                    eprintln!("Error: {}", e);
                }
            }
            break;
        }

        // Phase 3: cleanup
        pull::cleanup_project(&info);
        project_count += 1;
    }

    if project_count == 0 {
        println!("No projects with changes found in sandbox '{}'.", name);
    }

    Ok(())
}
