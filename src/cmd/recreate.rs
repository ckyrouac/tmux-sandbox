use anyhow::bail;

use crate::name::validate_name;
use crate::sandbox::{core, metadata};

pub fn cmd_recreate(args: &[String]) -> anyhow::Result<()> {
    let name = args.first().map(|s| s.as_str()).unwrap_or("");
    if name.is_empty() {
        bail!("usage: tmux-sandbox recreate <name>");
    }
    validate_name(name)?;

    let sandbox_dir = metadata::sandbox_dir(name);
    if !sandbox_dir.is_dir() {
        bail!("sandbox '{}' does not exist", name);
    }

    println!("Recreating sandbox '{}'...", name);

    // Read params before deleting (metadata disappears after delete)
    let agent_type = metadata::read_agent(name);
    let projects = metadata::read_projects(name);
    let headroom = metadata::read_headroom(name);

    // Delete (saves session state automatically, which writes saved-projects)
    core::delete_sandbox(name, false, |msg| println!("{}", msg))?;

    // Recreate with same agent + projects; restore_session_state runs inside create_sandbox
    let params = core::CreateParams {
        name: name.to_string(),
        agent_type,
        projects,
        prompt: String::new(),
        headroom,
    };
    core::create_sandbox(&params, |msg| println!("{}", msg))?;

    // Attach/switch to new session
    crate::sandbox::tmux::switch_or_attach(&crate::name::tmux_session(name));

    Ok(())
}
