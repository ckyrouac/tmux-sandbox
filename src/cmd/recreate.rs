use anyhow::bail;

use crate::name::validate_name;
use crate::sandbox::metadata;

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

    // Delete (saves session state automatically)
    super::delete::cmd_delete(&[name.to_string()])?;

    // Create with saved projects (restore_session_state runs inside cmd_create)
    super::create::cmd_create(&[name.to_string()])?;

    Ok(())
}
