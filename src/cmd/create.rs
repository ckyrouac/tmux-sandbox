use std::env;
use std::io::{self, BufRead, Write};

use anyhow::bail;

use crate::config;
use crate::name::validate_name;
use crate::sandbox::{agent, core, metadata, projects, provider};
use crate::sandbox::tmux;

pub fn cmd_create(args: &[String]) -> anyhow::Result<()> {
    let mut name = String::new();
    let mut initial_prompt = String::new();
    let mut agent_type = String::new();
    let mut no_headroom = false;
    let mut cli_projects: Vec<String> = Vec::new();

    // Parse arguments: [name] [--agent AGENT] [--prompt TEXT] [--no-headroom] [-- PROJECT ...]
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--prompt" => {
                if i + 1 < args.len() {
                    initial_prompt = args[i + 1].clone();
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--agent" => {
                if i + 1 < args.len() {
                    agent_type = args[i + 1].clone();
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--no-headroom" => {
                no_headroom = true;
                i += 1;
            }
            "--" => {
                cli_projects = args[i + 1..].to_vec();
                break;
            }
            _ => {
                if name.is_empty() {
                    name = args[i].clone();
                }
                i += 1;
            }
        }
    }

    // Default agent from env var or compiled-in default
    if agent_type.is_empty() {
        agent_type = env::var("SANDBOX_AGENT")
            .unwrap_or_else(|_| agent::provider::DEFAULT_AGENT.to_string());
    }

    // Auto-detect sandbox name from PWD
    let default_name = core::default_name_from_pwd();

    // Prompt for sandbox name if not provided
    if name.is_empty() {
        print!("Sandbox name");
        if !default_name.is_empty() {
            print!(" ({})", default_name);
        }
        print!(": ");
        io::stdout().flush()?;
        let stdin = io::stdin();
        let mut line = String::new();
        stdin.lock().read_line(&mut line)?;
        name = line.trim().to_string();
        if name.is_empty() {
            name = default_name;
        }
    }

    validate_name(&name)?;

    let sandbox_dir = crate::sandbox::metadata::sandbox_dir(&name);
    if sandbox_dir.is_dir() {
        // Check if existing sandbox is a known provider type
        let existing_type = metadata::read_type(&name);
        if provider::create_provider(&existing_type).is_err() {
            bail!(
                "sandbox '{}' has unknown type '{}' — delete it first or choose a different name",
                name,
                existing_type
            );
        }
        return cmd_resume(&name);
    }

    // Select projects: CLI args > env var > saved session > interactive fzf
    let selected: Vec<String>;

    if !cli_projects.is_empty() {
        selected = cli_projects.clone();
    } else if let Ok(env_projects) = env::var("SANDBOX_SELECTED_PROJECTS") {
        if !env_projects.is_empty() {
            selected = env_projects
                .lines()
                .filter(|l| !l.is_empty())
                .map(|l| l.to_string())
                .collect();
        } else {
            selected = Vec::new();
        }
    } else {
        let state_dir = config::session_state_dir().join(&name);
        let saved_projects_file = state_dir.join("saved-projects");

        if saved_projects_file.is_file() {
            println!("Restoring project list from previous session...");
            let content = std::fs::read_to_string(&saved_projects_file)?;
            selected = content
                .lines()
                .filter(|l| !l.is_empty())
                .map(|l| l.to_string())
                .collect();
        } else {
            let pwd = env::current_dir().unwrap_or_default();
            let projects_dir = config::projects_dir();

            let mut git_projects = projects::discover_git_projects();
            if git_projects.is_empty() {
                bail!("no git projects found in {}", projects_dir.display());
            }

            let mut current_project = String::new();
            if let Ok(stripped) = pwd.strip_prefix(&projects_dir) {
                if let Some(first_component) = stripped.components().next() {
                    current_project =
                        first_component.as_os_str().to_string_lossy().to_string();
                }
            }

            let preselect = if !current_project.is_empty() {
                git_projects.retain(|p| p != &current_project);
                git_projects.insert(0, current_project.clone());
                true
            } else {
                false
            };

            let mut fzf_selected = projects::fzf_select(
                &git_projects,
                "Select projects (TAB to toggle, ENTER to confirm)",
                preselect,
            );

            if !current_project.is_empty() && !fzf_selected.contains(&current_project) {
                fzf_selected.insert(0, current_project);
            }

            selected = fzf_selected;
        }
    };

    if selected.is_empty() {
        println!("No projects selected.");
        std::process::exit(0);
    }

    println!("Selected projects:");
    for p in &selected {
        println!("  - {}", p);
    }

    let prompt = if !initial_prompt.is_empty() {
        initial_prompt
    } else {
        env::var("SANDBOX_INITIAL_PROMPT").unwrap_or_default()
    };

    let params = core::CreateParams {
        name: name.clone(),
        agent_type,
        projects: selected,
        prompt,
        headroom: !no_headroom,
    };

    core::create_sandbox(&params, |msg| println!("{}", msg))?;

    // Attach or switch (skip when running non-interactively)
    let session = crate::name::tmux_session(&name);
    if cli_projects.is_empty() && env::var("SANDBOX_NO_SWITCH").unwrap_or_default() != "1" {
        tmux::switch_or_attach(&session);
    }

    Ok(())
}

pub fn cmd_resume(name: &str) -> anyhow::Result<()> {
    let session = core::resume_sandbox(name, |msg| println!("{}", msg))?;
    tmux::switch_or_attach(&session);
    Ok(())
}
