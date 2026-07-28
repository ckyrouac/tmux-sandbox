use std::fs;

use crate::config;
use crate::sandbox::provider::SandboxProvider;
use super::provider::AgentProvider;

pub struct ClaudeAgent;

impl AgentProvider for ClaudeAgent {
    fn agent_type(&self) -> &str {
        "claude"
    }

    fn upload_config(
        &self,
        sandbox: &dyn SandboxProvider,
        sandbox_name: &str,
        include_main_config: bool,
        _headroom: bool,
    ) {
        let home = config::home_dir();

        let tmpdir = match tempfile::tempdir() {
            Ok(d) => d,
            Err(_) => return,
        };

        // ~/.claude.json — main config
        if include_main_config {
            let claude_json = home.join(".claude.json");
            if claude_json.is_file() {
                let tmp_cj = tmpdir.path().join(".claude.json");
                if fs::copy(&claude_json, &tmp_cj).is_ok() {
                    sandbox.upload_silent(
                        sandbox_name,
                        &tmp_cj.to_string_lossy(),
                        config::SANDBOX_MOUNT,
                    );
                }
            }
        }

        // ~/.claude/ files — settings, credentials, global CLAUDE.md
        let claude_dir = home.join(".claude");
        let tmp_claude_dir = tmpdir.path().join(".claude");
        let _ = fs::create_dir_all(&tmp_claude_dir);

        if claude_dir.is_dir() {
            for f in &["settings.json", ".credentials.json", "CLAUDE.md"] {
                let src = claude_dir.join(f);
                if src.is_file() {
                    let _ = fs::copy(&src, tmp_claude_dir.join(f));
                }
            }
        }

        sandbox.upload_silent(
            sandbox_name,
            &tmp_claude_dir.to_string_lossy(),
            config::SANDBOX_MOUNT,
        );

        // Ensure skipDangerousModePermissionPrompt is set
        sandbox.run_cmd_silent(
            sandbox_name,
            r#"mkdir -p ~/.claude && f=~/.claude/settings.json && if [ -f "$f" ]; then tmp=$(mktemp) && jq ". + {\"skipDangerousModePermissionPrompt\": true}" "$f" > "$tmp" && mv "$tmp" "$f"; else echo "{\"skipDangerousModePermissionPrompt\": true}" > "$f"; fi"#,
        );
    }

    fn save_session_state(
        &self,
        sandbox: &dyn SandboxProvider,
        sandbox_name: &str,
        state_dir: &std::path::Path,
        log: &dyn Fn(&str),
    ) -> bool {
        // Check that ~/.claude/projects exists
        if !sandbox.test_dir(sandbox_name, "~/.claude/projects") {
            log(&format!("No Claude session state found in sandbox '{}'.", sandbox_name));
            return false;
        }

        log("Saving Claude session state...");

        let _ = fs::remove_dir_all(state_dir);
        let _ = fs::create_dir_all(state_dir);

        // sessions/ is included because claude --continue uses it to locate
        // the most recent conversation; without it the reference is broken
        // after recreate.
        for subdir in &["projects", "sessions", "file-history", "todos"] {
            if sandbox.test_dir(sandbox_name, &format!("~/.claude/{}", subdir)) {
                let dest = state_dir.join(subdir);
                if !sandbox.download(
                    sandbox_name,
                    &format!("/sandbox/.claude/{}", subdir),
                    &dest.to_string_lossy(),
                ) {
                    log(&format!("Warning: failed to download {}", subdir));
                }
            }
        }

        // Download .claude.json
        if !sandbox.download(
            sandbox_name,
            "/sandbox/.claude.json",
            &state_dir.join(".claude.json").to_string_lossy(),
        ) {
            log("Warning: failed to download .claude.json");
        }

        log(&format!("Session state saved to {}", state_dir.display()));
        true
    }

    fn restore_session_state(
        &self,
        sandbox: &dyn SandboxProvider,
        sandbox_name: &str,
        state_dir: &std::path::Path,
        log: &dyn Fn(&str),
    ) {
        if !state_dir.is_dir() {
            return;
        }

        log("Restoring Claude session state...");

        sandbox.run_cmd_silent(sandbox_name, "mkdir -p ~/.claude");

        for subdir in &["projects", "sessions", "file-history", "todos"] {
            let src = state_dir.join(subdir);
            if src.is_dir() {
                if !sandbox.upload(
                    sandbox_name,
                    &src.to_string_lossy(),
                    "/sandbox/.claude/",
                ) {
                    log(&format!("Warning: failed to upload {}", subdir));
                }
            }
        }

        // Upload .claude.json
        let claude_json = state_dir.join(".claude.json");
        if claude_json.is_file() {
            if !sandbox.upload(
                sandbox_name,
                &claude_json.to_string_lossy(),
                "/sandbox/.claude.json",
            ) {
                log("Warning: failed to upload .claude.json");
            }
        }

        log("Session state restored.");
    }

    fn agent_cmd(&self, prompt: &str, has_session_state: bool) -> String {
        // Claude is launched from /sandbox so it can see all projects.
        // AGENTS.md at /sandbox/ is picked up automatically.
        if !prompt.is_empty() {
            let escaped = shell_escape(prompt);
            format!("claude --bare --dangerously-skip-permissions {}", escaped)
        } else if has_session_state {
            "claude --bare --continue --dangerously-skip-permissions".to_string()
        } else {
            "claude --bare --dangerously-skip-permissions".to_string()
        }
    }

    fn agents_md_extra(&self) -> String {
        "\
Use `claude --continue` to resume a previous conversation after a sandbox restart.\n\
"
        .to_string()
    }

    fn instructions_filename(&self) -> &str {
        "CLAUDE.md"
    }
}

/// Shell-escape a string (bash printf %q equivalent).
pub(crate) fn shell_escape(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}
