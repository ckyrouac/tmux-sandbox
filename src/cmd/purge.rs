use std::fs;

use anyhow::bail;

use crate::config;
use crate::name::validate_name;

pub fn cmd_purge(args: &[String]) -> anyhow::Result<()> {
    let name = args.first().map(|s| s.as_str()).unwrap_or("");
    if name.is_empty() {
        bail!("usage: tmux-sandbox purge <name>");
    }
    validate_name(name)?;

    let state_dir = config::session_state_dir().join(name);
    if !state_dir.is_dir() {
        bail!(
            "no saved session state found for '{}' (looked in {})",
            name,
            state_dir.display()
        );
    }

    fs::remove_dir_all(&state_dir)?;
    println!("Purged saved session state for '{}'.", name);

    Ok(())
}
