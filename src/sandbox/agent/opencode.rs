use std::fs;

use regex::Regex;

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

            // Mirror into a temp dir so we can rewrite config before upload
            let tmp_opencode = tmpdir.path().join("opencode");
            if fs::create_dir_all(&tmp_opencode).is_ok() {
                copy_dir(&opencode_config_dir, &tmp_opencode);

                // Rewrite opencode.json to route through the inference.local
                // gateway proxy instead of calling Vertex AI directly.  The
                // host config typically uses "vertex/..." models which require
                // ADC credentials we don't have inside the sandbox.  Switching
                // the provider to "anthropic" with baseURL=inference.local lets
                // the gateway handle Vertex AI auth transparently.
                rewrite_config_for_sandbox(&tmp_opencode.join("opencode.json"));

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
        log: &dyn Fn(&str),
    ) -> bool {
        // opencode stores its sessions under ~/.local/share/opencode
        let opencode_share = "~/.local/share/opencode";

        if !sandbox.test_dir(sandbox_name, opencode_share) {
            log(&format!("No opencode session state found in sandbox '{}'.", sandbox_name));
            return false;
        }

        log("Saving opencode session state...");

        let _ = fs::remove_dir_all(state_dir);
        let _ = fs::create_dir_all(state_dir);

        let dest = state_dir.join("opencode");
        if !sandbox.download(
            sandbox_name,
            &format!("/sandbox/{}", opencode_share.trim_start_matches("~/")),
            &dest.to_string_lossy(),
        ) {
            log("Warning: failed to download opencode session state");
        } else {
            log(&format!("Session state saved to {}", state_dir.display()));
        }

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

        let src = state_dir.join("opencode");
        if !src.is_dir() {
            return;
        }

        log("Restoring opencode session state...");

        sandbox.run_cmd_silent(sandbox_name, "mkdir -p ~/.local/share");

        if !sandbox.upload(
            sandbox_name,
            &src.to_string_lossy(),
            "/sandbox/.local/share/",
        ) {
            log("Warning: failed to upload opencode session state");
        } else {
            log("Session state restored.");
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

/// Rewrite opencode.json so it works inside the sandbox without credentials.
///
/// 1. Replace "vertex/..." model references with "anthropic/..." so OpenCode
///    uses the Anthropic provider instead of Vertex AI directly.
/// 2. Inject an `anthropic` provider block with `baseURL` pointing to the
///    inference.local gateway proxy (which handles Vertex AI auth).
///    The baseURL must include `/v1` because the Anthropic SDK in opencode
///    appends `/messages` directly — the gateway router only matches
///    `/v1/messages`.
/// 3. Inject the CodeGraph MCP server entry so agents can use the code graph
///    even when the host config does not include it.
fn rewrite_config_for_sandbox(config_path: &std::path::Path) {
    let Ok(content) = fs::read_to_string(config_path) else {
        return;
    };

    // Replace "vertex/" model prefix with "anthropic/" and convert the Vertex
    // model ID separator "@" to the Anthropic format "-".
    // e.g. "vertex/claude-opus-4-5@20251101" → "anthropic/claude-opus-4-5-20251101"
    let re = Regex::new(r#""vertex/([^"@]+)@([^"]+)"#).unwrap();
    let mut rewritten = re.replace_all(&content, r#""anthropic/$1-$2"#).to_string();
    // Also handle vertex models without a version suffix (no @)
    let re_plain = Regex::new(r#""vertex/([^"@]+)"#).unwrap();
    rewritten = re_plain.replace_all(&rewritten, r#""anthropic/$1"#).to_string();

    // Auto-approve all permissions (equivalent to Claude Code's
    // --dangerously-skip-permissions).  The sandbox is already isolated by
    // OpenShell so interactive approval is unnecessary friction.
    let re_perm = Regex::new(r#""permission"\s*:\s*\{[^}]*\}"#).unwrap();
    if re_perm.is_match(&rewritten) {
        rewritten = re_perm
            .replace(
                &rewritten,
                r#""permission":{"*":"allow","bash":"allow","edit":"allow","external_directory":"allow"}"#,
            )
            .to_string();
    } else if let Some(pos) = rewritten.find('{') {
        rewritten.insert_str(
            pos + 1,
            r#""permission":{"*":"allow","bash":"allow","edit":"allow","external_directory":"allow"},"#,
        );
    }

    // Inject the anthropic provider block with inference.local baseURL.
    // If a "provider" key already exists, insert inside it; otherwise add one.
    if rewritten.contains(r#""provider""#) {
        // Insert anthropic config at the start of the provider object
        let re_provider = Regex::new(r#""provider"\s*:\s*\{"#).unwrap();
        rewritten = re_provider
            .replace(
                &rewritten,
                r#""provider":{"anthropic":{"options":{"baseURL":"https://inference.local/v1"}},"#,
            )
            .to_string();
    } else {
        // No provider block — add one before the closing brace
        if let Some(pos) = rewritten.rfind('}') {
            rewritten.insert_str(
                pos,
                r#","provider":{"anthropic":{"options":{"baseURL":"https://inference.local/v1"}}}"#,
            );
        }
    }

    // Inject CodeGraph MCP server entry if not already present.
    // codegraph install writes this into the image's opencode.json, but the
    // host config uploaded at sandbox creation time won't have it — so we
    // always ensure it's present after the rewrite.
    if !rewritten.contains(r#""codegraph""#) {
        let codegraph_mcp = r#","mcpServers":{"codegraph":{"type":"stdio","command":"codegraph","args":["serve","--mcp"]}}"#;
        if rewritten.contains(r#""mcpServers""#) {
            // mcpServers block already exists — insert codegraph entry inside it
            let re_mcp = Regex::new(r#""mcpServers"\s*:\s*\{"#).unwrap();
            rewritten = re_mcp
                .replace(
                    &rewritten,
                    r#""mcpServers":{"codegraph":{"type":"stdio","command":"codegraph","args":["serve","--mcp"]},"#,
                )
                .to_string();
        } else {
            // No mcpServers block — add one before the closing brace
            if let Some(pos) = rewritten.rfind('}') {
                rewritten.insert_str(pos, codegraph_mcp);
            }
        }
    }

    let _ = fs::write(config_path, rewritten);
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
