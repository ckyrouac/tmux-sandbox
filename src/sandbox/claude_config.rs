use std::fs;

use crate::config;
use super::provider::SandboxProvider;

/// Upload Claude Code configuration files into the sandbox.
///
/// If `include_main_config` is true, also upload .claude.json.
pub fn upload_claude_config(provider: &dyn SandboxProvider, name: &str, include_main_config: bool) {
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
                provider.upload_silent(
                    name,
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

    provider.upload_silent(
        name,
        &tmp_claude_dir.to_string_lossy(),
        config::SANDBOX_MOUNT,
    );

    // Ensure skipDangerousModePermissionPrompt is set
    provider.run_cmd_silent(
        name,
        r#"mkdir -p ~/.claude && f=~/.claude/settings.json && if [ -f "$f" ]; then tmp=$(mktemp) && jq ". + {\"skipDangerousModePermissionPrompt\": true}" "$f" > "$tmp" && mv "$tmp" "$f"; else echo "{\"skipDangerousModePermissionPrompt\": true}" > "$f"; fi"#,
    );
}
