use crate::config;
use crate::sandbox::{metadata, provider, session_state};
use crate::sandbox::agent;

/// Save agent session state for every known sandbox.
///
/// Intended to be called periodically by an autosave timer so that a sandbox
/// crash or host reboot does not lose the agent conversation. Individual
/// sandbox failures are best-effort: a warning is printed but the loop
/// continues so that other sandboxes are still saved.
pub fn cmd_saveall() -> anyhow::Result<()> {
    let sandboxes_dir = config::sandboxes_dir();

    if !sandboxes_dir.is_dir() {
        println!(
            "No sandboxes directory ({}), nothing to save.",
            sandboxes_dir.display()
        );
        return Ok(());
    }

    let mut found = 0u32;
    let mut saved = 0u32;

    let mut entries: Vec<_> = std::fs::read_dir(&sandboxes_dir)
        .map(|rd| rd.flatten().collect())
        .unwrap_or_default();
    entries.sort_by_key(|e| e.file_name());

    for entry in &entries {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = match path.file_name() {
            Some(n) => n.to_string_lossy().to_string(),
            None => continue,
        };
        // Skip hidden directories (e.g. .agent-sessions)
        if name.starts_with('.') {
            continue;
        }

        let sandbox_type = metadata::read_type(&name);
        let prov = match provider::create_provider(&sandbox_type) {
            Ok(p) => p,
            Err(_) => continue,
        };

        let agent_type = metadata::read_agent(&name);
        let agent_prov = match agent::provider::create_agent(&agent_type) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("Warning: sandbox '{}' has unknown agent '{}': {}", name, agent_type, e);
                continue;
            }
        };

        found += 1;
        println!("Autosaving sandbox '{}' (agent: {})...", name, agent_prov.agent_type());
        session_state::save_session_state(&*prov, &*agent_prov, &name);
        saved += 1;
    }

    if found == 0 {
        println!("No sandboxes found.");
    } else {
        println!("Autosave complete: {}/{} sandbox(es) processed.", saved, found);
    }

    Ok(())
}
