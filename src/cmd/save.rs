use anyhow::bail;

use crate::name::validate_name;
use crate::sandbox::{metadata, provider, session_state};
use crate::sandbox::agent;

pub fn cmd_save(args: &[String]) -> anyhow::Result<()> {
    let name = args.first().map(|s| s.as_str()).unwrap_or("");
    if name.is_empty() {
        bail!("usage: tmux-sandbox save <name>");
    }
    validate_name(name)?;

    let sandbox_dir = metadata::sandbox_dir(name);
    if !sandbox_dir.is_dir() {
        bail!("sandbox '{}' does not exist", name);
    }

    let sandbox_type = metadata::read_type(name);
    let prov = provider::create_provider(&sandbox_type)?;

    let agent_type = metadata::read_agent(name);
    let agent_prov = agent::provider::create_agent(&agent_type)?;

    session_state::save_session_state(&*prov, &*agent_prov, name);

    Ok(())
}
