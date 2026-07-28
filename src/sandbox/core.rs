use std::env;
use std::fs;

use anyhow::bail;

use crate::config;
use crate::name::{tmux_session, validate_name};
use crate::sandbox::{
    agent, credentials, metadata, projects, provider, session_state, tmux,
};

/// Parameters for creating a new sandbox.
pub struct CreateParams {
    pub name: String,
    pub agent_type: String,
    pub projects: Vec<String>,
    pub prompt: String,
    /// When true, route traffic through the headroom context-compression proxy.
    /// Defaults to true; set to false with `--no-headroom`.
    pub headroom: bool,
}

/// Core sandbox creation logic, decoupled from CLI I/O.
///
/// `log` is called with progress messages throughout. The caller decides
/// how to render them (print to stdout, send over a channel to a TUI, etc.).
///
/// On success, the tmux session is created and ready. The caller is
/// responsible for switching/attaching to it if desired.
pub fn create_sandbox(params: &CreateParams, log: impl Fn(&str)) -> anyhow::Result<()> {
    validate_name(&params.name)?;

    if params.projects.is_empty() {
        bail!("no projects selected");
    }

    // Validate agent type early so we fail before doing any work
    agent::provider::create_agent(&params.agent_type)?;

    let sandbox_dir = metadata::sandbox_dir(&params.name);
    if sandbox_dir.is_dir() {
        bail!(
            "sandbox '{}' already exists — use resume instead",
            params.name
        );
    }

    // Create sandbox provider
    let sandbox_provider = provider::create_provider("openshell")?;

    // Create agent provider
    let agent_provider = agent::provider::create_agent(&params.agent_type)?;

    // Write metadata
    metadata::write_type(&params.name, sandbox_provider.provider_type())?;
    metadata::write_agent(&params.name, agent_provider.agent_type())?;
    metadata::write_projects(&params.name, &params.projects)?;
    metadata::write_headroom(&params.name, params.headroom)?;

    let primary_project = params.projects[0].clone();

    log(&format!(
        "Creating {} sandbox '{}' (agent: {})...",
        sandbox_provider.provider_type(),
        params.name,
        agent_provider.agent_type(),
    ));

    let pid = sandbox_provider.create(&params.name)?;
    metadata::write_pid(&params.name, pid)?;

    // Wait for sandbox to become ready
    let max_retries: u64 = env::var("OPENSHELL_CREATE_TIMEOUT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);

    log("Waiting for sandbox to become ready...");
    let mut retries = 0u64;
    while !sandbox_provider.is_reachable(&params.name) {
        retries += 1;
        if retries > max_retries {
            metadata::remove_sandbox_dir(&params.name)?;
            bail!("timed out waiting for sandbox '{}' to start", params.name);
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }

    // Ensure the sandbox container restarts automatically after a host reboot.
    sandbox_provider.configure_restart_policy(&params.name);

    // Upload each selected project
    let mut upload_success = 0;
    for project in &params.projects {
        log(&format!("Uploading {}...", project));
        if projects::upload_project(&*sandbox_provider, &params.name, project) {
            upload_success += 1;
        }
    }

    if upload_success == 0 {
        sandbox_provider.delete(&params.name);
        metadata::remove_sandbox_dir(&params.name)?;
        bail!("all project uploads failed");
    }

    // Run `codegraph init` in each project directory to build the code graph.
    // Must run after all projects are uploaded so the files are in place.
    // CODEGRAPH_NO_DAEMON=1 prevents codegraph from spawning a background watcher
    // process, which would keep the SSH connection open indefinitely.
    // Failures are logged but non-fatal — codegraph can be re-run manually.
    for project in &params.projects {
        let project_path = format!("{}/{}", config::SANDBOX_MOUNT, project);
        log(&format!("Initializing codegraph for {}...", project));
        let ok = sandbox_provider.run_cmd(
            &params.name,
            &format!("CODEGRAPH_NO_DAEMON=1 codegraph init {}", project_path),
        );
        if !ok {
            log(&format!("Warning: codegraph init failed for {}", project));
        }
    }

    // Upload API credentials and agent config
    log("Uploading credentials...");
    credentials::upload_credentials(&*sandbox_provider, &params.name, params.headroom);
    log(&format!("Uploading {} config...", agent_provider.agent_type()));
    agent_provider.upload_config(&*sandbox_provider, &params.name, true, params.headroom);

    // Re-run `rtk init -g --opencode` after config upload: upload_config copies
    // the host's ~/.config/opencode/ into the sandbox, which may not include the
    // rtk plugin written during image build. Running init again is idempotent and
    // ensures the plugin file is always present regardless of what the host has.
    sandbox_provider.run_cmd_silent(&params.name, "rtk init -g --opencode --auto-patch");

    // Write AGENTS.md to /sandbox/ so the agent understands the layout
    agent::provider::write_agents_md(
        &*sandbox_provider,
        &params.name,
        &*agent_provider,
        &params.projects,
    );

    // Restore saved session state
    session_state::restore_session_state(
        &*sandbox_provider,
        &*agent_provider,
        &params.name,
        &log,
    );

    let has_state = session_state::has_session_state(&params.name);
    let session = tmux_session(&params.name);
    let connect_cmd = sandbox_provider.shell_cmd(&params.name);
    let agent_cmd = agent_provider.agent_cmd(&params.prompt, has_state);

    // Create tmux session with 3-pane layout
    log("Setting up tmux session...");
    tmux::setup_sandbox_layout(
        &session,
        &params.name,
        &primary_project,
        &connect_cmd,
        &agent_cmd,
    );

    log(&format!("Sandbox '{}' created.", params.name));
    log(&format!("  Agent:    {}", agent_provider.agent_type()));
    log(&format!("  Session:  {}", session));

    Ok(())
}

/// Resume an existing sandbox: ensure it's running, re-upload credentials/config,
/// and (re-)create the tmux session if it doesn't already exist.
///
/// Returns the tmux session name so the caller can switch to it.
pub fn resume_sandbox(name: &str, log: impl Fn(&str)) -> anyhow::Result<String> {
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
            "sandbox '{}' not found in provider — use delete and recreate",
            name
        );
    }

    // Start the container if it was stopped (e.g., after a host reboot)
    log("Starting container if stopped...");
    sandbox_provider.ensure_running(name)?;

    // If tmux session already exists, just switch to it
    if tmux::has_session(&session) {
        log(&format!("Switching to sandbox '{}'.", name));
        return Ok(session);
    }

    // Determine primary project
    let primary_project = metadata::primary_project(name)?;

    let headroom = metadata::read_headroom(name);

    // Re-upload credentials and agent config (may have changed since create)
    log("Uploading credentials...");
    credentials::upload_credentials(&*sandbox_provider, name, headroom);
    log(&format!("Uploading {} config...", agent_provider.agent_type()));
    agent_provider.upload_config(&*sandbox_provider, name, false, headroom);

    // Refresh AGENTS.md
    let sandbox_projects = metadata::read_projects(name);
    agent::provider::write_agents_md(
        &*sandbox_provider,
        name,
        &*agent_provider,
        &sandbox_projects,
    );

    let has_state = session_state::has_session_state(name);
    let connect_cmd = sandbox_provider.shell_cmd(name);
    let agent_cmd = agent_provider.agent_cmd("", has_state);

    log("Setting up tmux session...");
    tmux::setup_sandbox_layout(&session, name, &primary_project, &connect_cmd, &agent_cmd);

    log(&format!("Sandbox '{}' resumed.", name));
    log(&format!("  Agent:    {}", agent_provider.agent_type()));
    log(&format!("  Session:  {}", session));

    Ok(session)
}

/// Core sandbox deletion logic, decoupled from CLI I/O.
///
/// Saves session state, kills the sandbox process and container, removes git
/// remotes, and deletes metadata. `log` receives all progress messages.
pub fn delete_sandbox(name: &str, purge: bool, log: impl Fn(&str)) -> anyhow::Result<()> {
    validate_name(name)?;

    let sandbox_dir = metadata::sandbox_dir(name);
    if !sandbox_dir.is_dir() {
        bail!("sandbox '{}' does not exist", name);
    }

    let sandbox_type = metadata::read_type(name);
    let prov = provider::create_provider(&sandbox_type)?;

    let agent_type = metadata::read_agent(name);
    let agent_prov = agent::provider::create_agent(&agent_type)?;

    let session = tmux_session(name);

    // Kill tmux session
    tmux::kill_session(&session);

    // Save session state while sandbox is still running
    session_state::save_session_state(&*prov, &*agent_prov, name, &log);

    // Kill the backgrounded host process
    if let Some(pid) = metadata::read_pid(name) {
        if libc_kill(pid as i32, 0) {
            let _ = libc_kill(pid as i32, 15); // SIGTERM
            for _ in 0..10 {
                if !libc_kill(pid as i32, 0) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
    }

    // Delete sandbox via provider
    prov.delete(name);

    // Remove git remotes from host projects
    let sandbox_projects = metadata::read_projects(name);
    let remote_name = format!("openshell-{}", name);
    let projects_dir = config::projects_dir();
    for project in &sandbox_projects {
        let host_project = projects_dir.join(project);
        if host_project.is_dir() {
            let _ = std::process::Command::new("git")
                .args([
                    "-C",
                    &host_project.to_string_lossy(),
                    "remote",
                    "remove",
                    &remote_name,
                ])
                .stderr(std::process::Stdio::null())
                .output();
        }
    }

    // Remove metadata directory
    metadata::remove_sandbox_dir(name)?;

    // Purge saved session state if requested
    let state_dir = config::session_state_dir().join(name);
    if purge {
        let _ = fs::remove_dir_all(&state_dir);
        log(&format!("Sandbox '{}' deleted (session state purged).", name));
    } else {
        log(&format!("Sandbox '{}' deleted.", name));
        if state_dir.is_dir() {
            log(&format!("  Session state preserved in {}", state_dir.display()));
            log(&format!(
                "  Use --purge to remove, or 'tmux-sandbox recreate {}' to continue.",
                name
            ));
        }
    }

    Ok(())
}

/// Core sandbox save logic, decoupled from CLI I/O.
///
/// Saves agent session state from a running sandbox to the host.
/// `log` receives all progress messages.
pub fn save_sandbox(name: &str, log: impl Fn(&str)) -> anyhow::Result<()> {
    validate_name(name)?;

    let sandbox_dir = metadata::sandbox_dir(name);
    if !sandbox_dir.is_dir() {
        bail!("sandbox '{}' does not exist", name);
    }

    let sandbox_type = metadata::read_type(name);
    let prov = provider::create_provider(&sandbox_type)?;

    let agent_type = metadata::read_agent(name);
    let agent_prov = agent::provider::create_agent(&agent_type)?;

    session_state::save_session_state(&*prov, &*agent_prov, name, &log);

    Ok(())
}

/// Returns the list of all available git projects in ~/projects.
pub fn discover_projects() -> Vec<String> {
    projects::discover_git_projects()
}

/// Derive a default sandbox name from the current working directory.
/// Returns an empty string if $PWD is not under ~/projects.
pub fn default_name_from_pwd() -> String {
    let pwd = env::current_dir().unwrap_or_default();
    let projects_dir = config::projects_dir();
    if let Ok(stripped) = pwd.strip_prefix(&projects_dir) {
        if let Some(first) = stripped.components().next() {
            return first.as_os_str().to_string_lossy().to_string();
        }
    }
    String::new()
}

/// Check if a process exists (kill -0) or send a signal.
fn libc_kill(pid: i32, sig: i32) -> bool {
    std::process::Command::new("kill")
        .args([&format!("-{}", sig), &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}
