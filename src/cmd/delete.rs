use anyhow::bail;

use crate::name::validate_name;
use crate::sandbox::{core, metadata};

pub fn cmd_delete(args: &[String]) -> anyhow::Result<()> {
    let mut name = String::new();
    let mut purge = false;

    for arg in args {
        match arg.as_str() {
            "--purge" => purge = true,
            _ => {
                if name.is_empty() {
                    name = arg.clone();
                }
            }
        }
    }

    if name.is_empty() {
        bail!("usage: tmux-sandbox delete <name> [--purge]");
    }
    validate_name(&name)?;

    let sandbox_dir = metadata::sandbox_dir(&name);
    if !sandbox_dir.is_dir() {
        bail!("sandbox '{}' does not exist", name);
    }

    core::delete_sandbox(&name, purge, |msg| println!("{}", msg))
}
