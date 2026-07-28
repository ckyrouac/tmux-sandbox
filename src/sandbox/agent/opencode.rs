use std::fs;

use regex::Regex;
use serde_json::Value;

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
        headroom: bool,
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
                rewrite_config_for_sandbox(&tmp_opencode.join("opencode.json"), headroom);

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
///    headroom context-compression proxy (localhost:8787) when `headroom` is
///    true, or directly at inference.local when false.  The /v1 suffix is
///    required because the Anthropic SDK appends /messages directly to the
///    base URL.
/// 3. Replace the host's permission block with the permissive sandbox policy.
/// 4. Inject the CodeGraph MCP server entry so agents can use the code graph
///    even when the host config does not include it.
///
/// All rewrites are done through serde_json after an initial regex pass for
/// model-string normalisation.  This guarantees that the JSON is structurally
/// valid at every step, so no rewrite can be silently skipped due to a parse
/// error introduced by an earlier string-surgery pass.
fn rewrite_config_for_sandbox(config_path: &std::path::Path, headroom: bool) {
    let Ok(content) = fs::read_to_string(config_path) else {
        return;
    };

    // Normalise "vertex/" and "google-vertex/" model prefixes to "anthropic/"
    // on raw strings first, before parsing, because the model IDs appear as
    // JSON string values and the regex is simpler and safer than walking the
    // whole AST.
    //
    // "vertex/claude-opus-4-5@20251101" → "anthropic/claude-opus-4-5-20251101"
    let re = Regex::new(r#""vertex/([^"@]+)@([^"]+)"#).unwrap();
    let normalised = re.replace_all(&content, r#""anthropic/$1-$2"#).to_string();
    // "vertex/claude-3-5-sonnet" → "anthropic/claude-3-5-sonnet"  (no @ suffix)
    let re_plain = Regex::new(r#""vertex/([^"@]+)"#).unwrap();
    let normalised = re_plain.replace_all(&normalised, r#""anthropic/$1"#).to_string();
    // "google-vertex/gemini-flash-latest" → "anthropic/gemini-flash-latest"
    let re_gv = Regex::new(r#""google-vertex/([^"@]+)@([^"]+)"#).unwrap();
    let normalised = re_gv.replace_all(&normalised, r#""anthropic/$1-$2"#).to_string();
    let re_gv_plain = Regex::new(r#""google-vertex/([^"@]+)"#).unwrap();
    let normalised = re_gv_plain.replace_all(&normalised, r#""anthropic/$1"#).to_string();

    // Parse once, then do all structural rewrites via the JSON AST so that
    // none of them can produce malformed JSON that would cause a later parse
    // step to fail and silently skip the remaining rewrites.
    let Ok(mut v) = serde_json::from_str::<Value>(&normalised) else {
        return;
    };
    let Some(obj) = v.as_object_mut() else {
        return;
    };

    // ── 1. Inject / overwrite the anthropic provider block ──────────────────
    // When headroom is enabled, route through the local compression proxy
    // (localhost:8787) which forwards to inference.local.  Otherwise point
    // directly at the inference gateway.  Keep any other provider entries
    // the host may have added so the config stays valid.
    let base_url = if headroom {
        // Headroom requires /v1 so the SDK hits /v1/messages (headroom's route).
        "http://localhost:8787/v1"
    } else {
        // The gateway's inference proxy routes /v1/messages to Vertex AI.
        // The Anthropic SDK appends /messages to the baseURL, so including
        // /v1 here produces /v1/messages which the gateway expects.
        "https://inference.local/v1"
    };
    let anthropic_provider = serde_json::json!({
        "options": {
            "baseURL": base_url
        }
    });
    obj.entry("provider")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .and_then(|p| {
            p.insert("anthropic".to_string(), anthropic_provider);
            Some(())
        });

    // ── 2. Replace the host's permission block wholesale ────────────────────
    // The sandbox is isolated by OpenShell so interactive approval prompts are
    // unnecessary friction.  Host-side restrictions such as "webfetch: ask" or
    // "doom_loop: ask" must not survive into the sandbox.
    obj.insert(
        "permission".to_string(),
        serde_json::json!({
            "*": "allow",
            "bash": "allow",
            "edit": "allow",
            "external_directory": "allow"
        }),
    );

    // ── 3. Remove stale "mcpServers" key ────────────────────────────────────
    // Older codegraph versions wrote "mcpServers"; opencode only recognises
    // "mcp" and logs a startup error for the unknown key.
    obj.remove("mcpServers");

    // ── 4. Ensure "mcp.codegraph" is present ────────────────────────────────
    let codegraph = serde_json::json!({
        "type": "local",
        "command": ["codegraph", "serve", "--mcp"],
        "enabled": true
    });
    obj.entry("mcp")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .and_then(|m| { m.entry("codegraph").or_insert(codegraph); Some(()) });

    if let Ok(out) = serde_json::to_string_pretty(&v) {
        let _ = fs::write(config_path, out);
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
