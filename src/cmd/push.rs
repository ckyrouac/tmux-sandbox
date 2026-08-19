use std::io::{self, BufRead, Write};

use anyhow::bail;

use crate::name::validate_name;
use crate::sandbox::{metadata, provider, push};

pub fn cmd_push(args: &[String]) -> anyhow::Result<()> {
    let name = args.first().map(|s| s.as_str()).unwrap_or("");
    if name.is_empty() {
        bail!("usage: tmux-sandbox push <name> [--project <project>]... [--force]");
    }
    validate_name(name)?;

    // Parse --project and --force flags
    let mut filter_projects: Vec<String> = Vec::new();
    let mut force = false;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--project" {
            i += 1;
            if i >= args.len() {
                bail!("--project requires an argument");
            }
            filter_projects.push(args[i].clone());
        } else if args[i] == "--force" {
            force = true;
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

    let mut project_count = 0;

    for project in &projects {
        // Phase 1: prepare
        let info = match push::prepare_push(&*prov, name, project, force, |msg| println!("{}", msg)) {
            Ok(Some(info)) => info,
            Ok(None) => continue,
            Err(e) => {
                eprintln!("Warning: {}", e);
                continue;
            }
        };

        // Display what will be pushed
        println!();
        println!("━━━ {} ━━━", project);
        println!();
        println!("Commits to push into sandbox:");
        for c in &info.commits {
            println!("  {}", c);
        }
        println!();
        println!("Diff summary:");
        for line in &info.diff_stat {
            println!("  {}", line);
        }
        println!();
        if force && !info.dirty_lines.is_empty() {
            println!(
                "⚠ Sandbox has {} uncommitted change(s) that will be DISCARDED:",
                info.dirty_lines.len()
            );
            for dl in &info.dirty_lines {
                println!("  {}", dl);
            }
            println!();
        }

        // Prompt for action
        loop {
            if force {
                print!("(f)orce replace, (s)kip? ");
            } else {
                print!("(u)pload and rebase, (s)kip? ");
            }
            io::stdout().flush()?;

            let stdin = io::stdin();
            let mut line = String::new();
            stdin.lock().read_line(&mut line)?;
            let action_char = line.trim().chars().next().unwrap_or(' ');
            println!();

            match action_char {
                'u' if !force => {
                    match push::apply_push(&*prov, name, &info, |msg| println!("{}", msg)) {
                        push::PushActionResult::Ok => {
                            println!("Pushed {} successfully.", project);
                        }
                        push::PushActionResult::Conflict(msg) => {
                            println!("{}", msg);
                        }
                        push::PushActionResult::Error(e) => {
                            eprintln!("Error: {}", e);
                        }
                    }
                    break;
                }
                'f' if force => {
                    match push::apply_force_push(&*prov, name, &info, |msg| println!("{}", msg)) {
                        push::PushActionResult::Ok => {
                            println!("Force-pushed {} successfully.", project);
                        }
                        push::PushActionResult::Conflict(msg) => {
                            println!("{}", msg);
                        }
                        push::PushActionResult::Error(e) => {
                            eprintln!("Error: {}", e);
                        }
                    }
                    break;
                }
                's' => {
                    println!("Skipping {}.", project);
                    break;
                }
                _ => {
                    println!("Invalid option.");
                }
            }
        }

        project_count += 1;
    }

    if project_count == 0 {
        println!("No projects with new host commits found for sandbox '{}'.", name);
    }

    Ok(())
}
