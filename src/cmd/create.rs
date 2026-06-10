use std::env;
use std::io::{self, BufRead, Write};

use anyhow::bail;

use crate::config;
use crate::name::{tmux_session, validate_name};
use crate::sandbox::{
    credentials, metadata, projects, provider, session_state, tmux,
};
use crate::sandbox::agent;

pub fn cmd_create(args: &[String]) -> anyhow::Result<()> {
    let mut name = String::new();
    let mut initial_prompt = String::new();
    let mut agent_type = String::new();
    let mut cli_projects: Vec<String> = Vec::new();

    // Parse arguments: [name] [--agent AGENT] [--prompt TEXT] [-- PROJECT ...]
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
    let pwd = env::current_dir().unwrap_or_default();
    let projects_dir = config::projects_dir();
    let mut default_name = String::new();

    if let Ok(stripped) = pwd.strip_prefix(&projects_dir) {
        if let Some(first_component) = stripped.components().next() {
            default_name = first_component.as_os_str().to_string_lossy().to_string();
        }
    }

    // Prompt for sandbox name if not provided
    if name.is_empty() {
        print!("Sandbox name: ");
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

    let sandbox_dir = metadata::sandbox_dir(&name);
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

    // Validate agent type early so we fail before doing any work
    agent::provider::create_agent(&agent_type)?;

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
            // Restore project list from previous session
            println!("Restoring project list from previous session...");
            let content = std::fs::read_to_string(&saved_projects_file)?;
            selected = content
                .lines()
                .filter(|l| !l.is_empty())
                .map(|l| l.to_string())
                .collect();
        } else {
            // Enumerate git projects
            let mut git_projects = projects::discover_git_projects();
            if git_projects.is_empty() {
                bail!("no git projects found in {}", projects_dir.display());
            }

            // Sort current project to top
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

            // Ensure current project is always included
            if !current_project.is_empty()
                && !fzf_selected.contains(&current_project)
            {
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

    // Create sandbox provider
    let sandbox_provider = provider::create_provider("openshell")?;

    // Create agent provider
    let agent_provider = agent::provider::create_agent(&agent_type)?;

    // Write metadata
    metadata::write_type(&name, sandbox_provider.provider_type())?;
    metadata::write_agent(&name, agent_provider.agent_type())?;
    metadata::write_projects(&name, &selected)?;

    let primary_project = selected[0].clone();

    println!(
        "Creating {} sandbox '{}' (agent: {})...",
        sandbox_provider.provider_type(),
        name,
        agent_provider.agent_type(),
    );

    let pid = sandbox_provider.create(&name)?;
    metadata::write_pid(&name, pid)?;

    // Wait for sandbox to become ready
    let max_retries: u64 = env::var("OPENSHELL_CREATE_TIMEOUT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);

    let mut retries = 0u64;
    while !sandbox_provider.is_reachable(&name) {
        retries += 1;
        if retries > max_retries {
            metadata::remove_sandbox_dir(&name)?;
            bail!("timed out waiting for sandbox '{}' to start", name);
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }

    // Ensure the sandbox container restarts automatically after a host reboot.
    sandbox_provider.configure_restart_policy(&name);

    // Upload each selected project
    let mut upload_success = 0;
    for project in &selected {
        if projects::upload_project(&*sandbox_provider, &name, project) {
            upload_success += 1;
        }
    }

    if upload_success == 0 {
        sandbox_provider.delete(&name);
        metadata::remove_sandbox_dir(&name)?;
        bail!("all project uploads failed");
    }

    // Upload API credentials and agent config
    credentials::upload_credentials(&*sandbox_provider, &name);
    agent_provider.upload_config(&*sandbox_provider, &name, true);

    // Write AGENTS.md to /sandbox/ so the agent understands the layout
    agent::provider::write_agents_md(&*sandbox_provider, &name, &*agent_provider, &selected);

    // Restore saved session state
    session_state::restore_session_state(&*sandbox_provider, &*agent_provider, &name);

    let has_state = session_state::has_session_state(&name);
    let session = tmux_session(&name);
    let connect_cmd = sandbox_provider.shell_cmd(&name);

    let prompt = if !initial_prompt.is_empty() {
        initial_prompt
    } else {
        env::var("SANDBOX_INITIAL_PROMPT").unwrap_or_default()
    };

    let agent_cmd = agent_provider.agent_cmd(&prompt, has_state);

    // Create tmux session with 3-pane layout
    tmux::setup_sandbox_layout(&session, &name, &primary_project, &connect_cmd, &agent_cmd);

    println!();
    println!("Sandbox '{}' created.", name);
    println!("  Type:     {}", sandbox_provider.provider_type());
    println!("  Agent:    {}", agent_provider.agent_type());
    println!("  Session:  {}", session);

    // Attach or switch (skip when running non-interactively)
    if cli_projects.is_empty() && env::var("SANDBOX_NO_SWITCH").unwrap_or_default() != "1" {
        tmux::switch_or_attach(&session);
    }

    Ok(())
}

pub fn cmd_resume(name: &str) -> anyhow::Result<()> {
    validate_name(name)?;

    let sandbox_dir = metadata::sandbox_dir(name);
    if !sandbox_dir.is_dir() {
        bail!("sandbox '{}' does not exist", name);
    }

    let sandbox_type = metadata::read_type(name);
    let sandbox_provider = provider::create_provider(&sandbox_type)?;

    let agent_type = metadata::read_agent(name);
    let agent_provider = agent::provider::create_agent(&agent_type)?;

    let session = tmux_session(name);

    // Verify sandbox still exists
    if !sandbox_provider.exists(name) {
        bail!(
            "sandbox '{}' not found in provider '{}' — use 'tmux-sandbox delete {}' and recreate",
            name,
            sandbox_type,
            name
        );
    }

    // Start the container if it was stopped (e.g., after a host reboot)
    sandbox_provider.ensure_running(name)?;

    // If tmux session already exists, just switch to it
    if tmux::has_session(&session) {
        println!("Switching to sandbox '{}'.", name);
        tmux::switch_or_attach(&session);
        return Ok(());
    }

    // Determine primary project
    let primary_project = metadata::primary_project(name)?;

    // Re-upload credentials and agent config (may have changed since create)
    credentials::upload_credentials(&*sandbox_provider, name);
    agent_provider.upload_config(&*sandbox_provider, name, false);

    // Refresh AGENTS.md (projects list is unchanged but agent notes may differ)
    let projects = metadata::read_projects(name);
    agent::provider::write_agents_md(&*sandbox_provider, name, &*agent_provider, &projects);

    let has_state = session_state::has_session_state(name);
    let connect_cmd = sandbox_provider.shell_cmd(name);
    let agent_cmd = agent_provider.agent_cmd("", has_state);

    tmux::setup_sandbox_layout(&session, name, &primary_project, &connect_cmd, &agent_cmd);

    println!();
    println!("Sandbox '{}' resumed.", name);
    println!("  Type:     {}", sandbox_provider.provider_type());
    println!("  Agent:    {}", agent_provider.agent_type());
    println!("  Session:  {}", session);

    // Attach or switch
    tmux::switch_or_attach(&session);

    Ok(())
}
