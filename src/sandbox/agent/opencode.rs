use std::fs;

use crate::config;
use crate::sandbox::provider::SandboxProvider;
use super::provider::AgentProvider;
use super::claude::shell_escape;

pub struct OpenCodeAgent;

impl AgentProvider for OpenCodeAgent {
    fn agent_type(&self) -> &str {
        "opencode"
    }

    fn upload_config(
        &self,
        sandbox: &dyn SandboxProvider,
        sandbox_name: &str,
        _include_main_config: bool,
    ) {
        let home = config::home_dir();

        // Upload ~/.config/opencode/ if it exists
        let opencode_config_dir = home.join(".config").join("opencode");
        if opencode_config_dir.is_dir() {
            let tmpdir = match tempfile::tempdir() {
                Ok(d) => d,
                Err(_) => return,
            };

            // Mirror into a temp dir so we can filter if needed in the future
            let tmp_opencode = tmpdir.path().join("opencode");
            if fs::create_dir_all(&tmp_opencode).is_ok() {
                // Copy the whole directory
                copy_dir(&opencode_config_dir, &tmp_opencode);
                sandbox.upload_silent(
                    sandbox_name,
                    &tmp_opencode.to_string_lossy(),
                    "/sandbox/.config/",
                );
            }
        }
    }

    fn save_session_state(
        &self,
        sandbox: &dyn SandboxProvider,
        sandbox_name: &str,
        state_dir: &std::path::Path,
    ) -> bool {
        // opencode stores its sessions under ~/.local/share/opencode
        let opencode_share = "~/.local/share/opencode";

        if !sandbox.test_dir(sandbox_name, opencode_share) {
            println!("No opencode session state found in sandbox '{}'.", sandbox_name);
            return false;
        }

        println!("Saving opencode session state...");

        let _ = fs::remove_dir_all(state_dir);
        let _ = fs::create_dir_all(state_dir);

        let dest = state_dir.join("opencode");
        if !sandbox.download(
            sandbox_name,
            &format!("/sandbox/{}", opencode_share.trim_start_matches("~/")),
            &dest.to_string_lossy(),
        ) {
            eprintln!("Warning: failed to download opencode session state");
        } else {
            println!("Session state saved to {}", state_dir.display());
        }

        true
    }

    fn restore_session_state(
        &self,
        sandbox: &dyn SandboxProvider,
        sandbox_name: &str,
        state_dir: &std::path::Path,
    ) {
        if !state_dir.is_dir() {
            return;
        }

        let src = state_dir.join("opencode");
        if !src.is_dir() {
            return;
        }

        println!("Restoring opencode session state...");

        sandbox.run_cmd_silent(sandbox_name, "mkdir -p ~/.local/share");

        if !sandbox.upload(
            sandbox_name,
            &src.to_string_lossy(),
            "/sandbox/.local/share/",
        ) {
            eprintln!("Warning: failed to upload opencode session state");
        } else {
            println!("Session state restored.");
        }
    }

    fn agent_cmd(&self, prompt: &str, _has_session_state: bool) -> String {
        // opencode is launched from /sandbox so it can see all projects.
        // AGENTS.md at /sandbox/ is picked up automatically.
        if !prompt.is_empty() {
            let escaped = shell_escape(prompt);
            format!("opencode --prompt {} '{}'", escaped, crate::config::SANDBOX_MOUNT)
        } else {
            format!("opencode '{}'", crate::config::SANDBOX_MOUNT)
        }
    }

    fn agents_md_extra(&self) -> String {
        "\
Use `opencode --continue` (or `-c`) to resume the last session after a sandbox restart.\n\
"
        .to_string()
    }
}

/// Recursively copy a directory tree (best-effort).
fn copy_dir(src: &std::path::Path, dst: &std::path::Path) {
    let Ok(entries) = fs::read_dir(src) else { return };
    for entry in entries.flatten() {
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            if fs::create_dir_all(&dst_path).is_ok() {
                copy_dir(&src_path, &dst_path);
            }
        } else {
            let _ = fs::copy(&src_path, &dst_path);
        }
    }
}
