use std::fs;
use std::io::Write;

use crate::config;
use super::provider::SandboxProvider;

/// Upload API credentials and env vars into the sandbox.
///
/// When `headroom` is true, traffic is routed through the headroom
/// context-compression proxy (localhost:8787 -> inference.local).
/// When false, `ANTHROPIC_BASE_URL` points directly at inference.local
/// and the headroom proxy is not started.
pub fn upload_credentials(provider: &dyn SandboxProvider, name: &str, headroom: bool) {
    let home = config::home_dir();

    // Source local.rc for optional environment variables
    // Shell out to bash to source the file and extract specific vars
    let localrc = home.join(".local.rc");
    let mut env_vars: Vec<(String, String)> = Vec::new();

    // Priority 1: source ~/.local.rc and extract vars from it.
    if localrc.is_file() {
        let output = std::process::Command::new("bash")
            .args([
                "-c",
                    &format!(
                        "source {:?} 2>/dev/null; for var in ANTHROPIC_MODEL GITHUB_TOKEN GH_TOKEN; do echo \"$var=${{!var}}\"; done",
                        localrc.to_string_lossy()
                    ),
            ])
            .output();

        if let Ok(o) = output {
            let stdout = String::from_utf8_lossy(&o.stdout);
            for line in stdout.lines() {
                if let Some((key, value)) = line.split_once('=') {
                    if !value.is_empty() {
                        env_vars.push((key.to_string(), value.to_string()));
                    }
                }
            }
        }
    }

    // Priority 2: fall back to the current environment for any vars not yet found.
    {
        let already_set: std::collections::HashSet<String> =
            env_vars.iter().map(|(k, _)| k.clone()).collect();
        for var in &["ANTHROPIC_MODEL", "GITHUB_TOKEN", "GH_TOKEN"] {
            if already_set.contains(*var) {
                continue;
            }
            if let Ok(val) = std::env::var(var) {
                if !val.is_empty() {
                    env_vars.push((var.to_string(), val));
                }
            }
        }
    }

    // Priority 3: for GitHub token, fall back to `gh auth token` if still not set.
    // This reuses credentials from `gh auth login` on the host without requiring
    // the user to manually export GITHUB_TOKEN.
    let has_github_token = env_vars.iter().any(|(k, _)| k == "GITHUB_TOKEN" || k == "GH_TOKEN");
    if !has_github_token {
        let gh_token = std::process::Command::new("gh")
            .args(["auth", "token"])
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|t| !t.is_empty());
        if let Some(token) = gh_token {
            env_vars.push(("GITHUB_TOKEN".to_string(), token));
        }
    }

    let tmpdir = match tempfile::tempdir() {
        Ok(d) => d,
        Err(_) => return,
    };

    let env_file = tmpdir.path().join(".sandbox-env");
    let mut f = match fs::File::create(&env_file) {
        Ok(f) => f,
        Err(_) => return,
    };

    // Ensure $HOME/.local/bin is on PATH (claude symlink lives there)
    let _ = writeln!(f, "export PATH=\"$HOME/.local/bin:$PATH\"");
    // No browser in the sandbox — print OAuth URLs for manual copy-paste
    let _ = writeln!(f, "export BROWSER=echo");
    if headroom {
        // Route opencode through the headroom context-compression proxy.
        // Headroom listens on localhost:8787 and forwards (compressed) requests to
        // inference.local (the OpenShell gateway).
        // The /v1 suffix is required: the opencode Anthropic SDK resolves baseURL
        // from ANTHROPIC_BASE_URL first (env wins over config), then appends
        // /messages — so the env var must include /v1 or requests land on
        // /messages instead of /v1/messages, missing headroom's route.
        let _ = writeln!(f, "export ANTHROPIC_BASE_URL=\"http://localhost:8787/v1\"");
    } else {
        // No headroom — point directly at the inference gateway.
        // No /v1 suffix here: Claude Code's SDK appends /messages directly.
        // OpenCode ignores this env var and uses its config baseURL instead.
        let _ = writeln!(f, "export ANTHROPIC_BASE_URL=\"https://inference.local\"");
    }
    let _ = writeln!(f, "export ANTHROPIC_API_KEY=unused");
    let _ = writeln!(f, "export CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS=1");

    // Write optional env vars (only if set on the host)
    for (key, value) in &env_vars {
        let _ = writeln!(f, "export {}='{}'", key, value);
    }

    if headroom {
        // Start (or restart) the headroom proxy so it always points at inference.local.
        // This runs on every shell login via .sandbox-env, which is re-uploaded by
        // tmux-sandbox on every create/resume — ensuring the correct --anthropic-api-url
        // is always in effect even if the image's bash_profile started an old instance.
        // The restart is unconditional so a stale proxy from a previous image is replaced.
        // Use >| (clobber) instead of > because zsh sets noclobber by default.
        let _ = writeln!(f, "pkill -f 'headroom proxy' 2>/dev/null; sleep 0.2; rm -f /tmp/headroom.log");
        let _ = writeln!(
            f,
            "nohup \"$HOME/.local/bin/headroom\" proxy --port 8787 \
             --anthropic-api-url \"https://inference.local\" \
             --no-subscription-tracking \
             >| /tmp/headroom.log 2>&1 &"
        );
    } else {
        // Kill any stale headroom proxy from a previous image or session.
        let _ = writeln!(f, "pkill -f 'headroom proxy' 2>/dev/null");
    }

    drop(f);

    // Upload env file
    provider.upload_silent(name, &env_file.to_string_lossy(), config::SANDBOX_MOUNT);

    // Ensure every new shell inside the sandbox sources the env file
    // automatically (survives SSH reconnects).
    let sandbox_env = config::SANDBOX_ENV_FILE;
    provider.run_cmd_silent(
        name,
        &format!(
            "grep -q 'sandbox-env' ~/.bashrc 2>/dev/null || echo 'test -f {} && . {}' >> ~/.bashrc",
            sandbox_env, sandbox_env
        ),
    );
}
