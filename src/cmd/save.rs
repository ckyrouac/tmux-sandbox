use anyhow::bail;

use crate::name::validate_name;
use crate::sandbox::{metadata, session_state};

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

    session_state::save_session_state(name);

    Ok(())
}
