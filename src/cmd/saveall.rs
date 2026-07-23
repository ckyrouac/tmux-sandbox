use crate::config;
use crate::sandbox::core;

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

    let mut entries: Vec<_> = std::fs::read_dir(&sandboxes_dir)
        .map(|rd| rd.flatten().collect())
        .unwrap_or_default();
    entries.sort_by_key(|e| e.file_name());

    let mut found = 0u32;
    let mut saved = 0u32;

    for entry in &entries {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = match path.file_name() {
            Some(n) => n.to_string_lossy().to_string(),
            None => continue,
        };
        if name.starts_with('.') {
            continue;
        }

        found += 1;
        println!("Autosaving sandbox '{}'...", name);
        match core::save_sandbox(&name, |msg| println!("{}", msg)) {
            Ok(()) => saved += 1,
            Err(e) => eprintln!("Warning: failed to save '{}': {}", name, e),
        }
    }

    if found == 0 {
        println!("No sandboxes found.");
    } else {
        println!("Autosave complete: {}/{} sandbox(es) processed.", saved, found);
    }

    Ok(())
}
