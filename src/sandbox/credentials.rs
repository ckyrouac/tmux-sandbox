use std::fs;
use std::io::Write;

use crate::config;
use super::provider::SandboxProvider;

/// Upload API credentials and env vars into the sandbox.
pub fn upload_credentials(provider: &dyn SandboxProvider, name: &str) {
    let home = config::home_dir();

    // Source local.rc for Vertex/API environment variables
    // Shell out to bash to source the file and extract specific vars
    let localrc = home.join(".local.rc");
    let mut env_vars: Vec<(String, String)> = Vec::new();

    if localrc.is_file() {
        let output = std::process::Command::new("bash")
            .args([
                "-c",
                &format!(
                    "source {:?} 2>/dev/null; for var in ANTHROPIC_MODEL CLOUD_ML_REGION; do echo \"$var=${{!var}}\"; done",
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
    } else {
        // Check env vars directly (may already be set)
        for var in &["ANTHROPIC_MODEL", "CLOUD_ML_REGION"] {
            if let Ok(val) = std::env::var(var) {
                if !val.is_empty() {
                    env_vars.push((var.to_string(), val));
                }
            }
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

    // Ensure $HOME/.local/bin is on PATH
    let _ = writeln!(f, "export PATH=\"$HOME/.local/bin:$PATH\"");
    // No browser in the sandbox
    let _ = writeln!(f, "export BROWSER=echo");

    for (key, value) in &env_vars {
        let _ = writeln!(f, "export {}='{}'", key, value);
    }
    drop(f);

    // Upload env file
    provider.upload_silent(name, &env_file.to_string_lossy(), config::SANDBOX_MOUNT);

    // Ensure every new shell sources the env file
    let sandbox_env = config::SANDBOX_ENV_FILE;
    provider.run_cmd_silent(
        name,
        &format!(
            "grep -q 'sandbox-env' ~/.bashrc 2>/dev/null || echo 'test -f {} && . {}' >> ~/.bashrc",
            sandbox_env, sandbox_env
        ),
    );
}
