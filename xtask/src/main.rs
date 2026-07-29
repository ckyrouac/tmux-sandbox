use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

type DynError = Box<dyn std::error::Error>;

const USAGE: &str = "\
Usage:
  cargo xtask <command>

Commands:
  install    Build and install tmux-sandbox into ~/.local/bin and install shell completions
";

fn main() {
    if let Err(e) = run() {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), DynError> {
    let task = env::args().nth(1);
    match task.as_deref() {
        Some("install") => install(),
        _ => {
            print!("{USAGE}");
            Ok(())
        }
    }
}

/// Build the `tmux-sandbox` binary in release mode, copy it to
/// `~/.local/bin/tmux-sandbox`, and install shell completion scripts.
fn install() -> Result<(), DynError> {
    let workspace_root = workspace_root();

    // --- build ---
    let status = cargo()
        .current_dir(&workspace_root)
        .args(["build", "--release", "--package", "tmux-sandbox"])
        .status()?;

    check_status(status, "cargo build")?;

    // --- locate the produced binary ---
    let binary_src = workspace_root
        .join("target")
        .join("release")
        .join("tmux-sandbox");

    if !binary_src.exists() {
        return Err(format!("expected binary not found at {}", binary_src.display()).into());
    }

    // --- resolve install destination ---
    let install_dir = install_dir()?;
    fs::create_dir_all(&install_dir)?;

    let binary_dst = install_dir.join("tmux-sandbox");

    // --- copy binary (atomically, to avoid ETXTBSY) ---
    install_binary(&binary_src, &binary_dst)?;

    println!("Installed: {}", binary_dst.display());

    // Friendly reminder when the directory is not in PATH.
    if !dir_in_path(&install_dir) {
        eprintln!(
            "Note: {} is not in your PATH. \
             Add the following line to your shell profile:\n  \
             export PATH=\"{}:$PATH\"",
            install_dir.display(),
            install_dir.display(),
        );
    }

    // --- install sandbox policy ---
    // install_sandbox_policy(&workspace_root)?;

    // --- install shell completions ---
    install_completions(&binary_dst)?;

    Ok(())
}

/// Install `src` at `dst`, replacing any existing file there, without ever
/// truncating/overwriting `dst` in place.
///
/// A naive `fs::copy(src, dst)` opens the destination for writing and
/// truncates it. If the file already installed at `dst` happens to be
/// executing at that moment (e.g. a lingering `tmux-sandbox` process, or a
/// helper subprocess spawned while generating completions), the kernel
/// rejects the write with `ETXTBSY` ("Text file is busy").
///
/// Instead, we copy to a temporary file in the same directory as `dst` and
/// `rename` it into place. `rename(2)` atomically swaps the directory entry
/// without touching the inode a running process may still have
/// mapped/executing, so it can never fail with `ETXTBSY`.
fn install_binary(src: &Path, dst: &Path) -> Result<(), DynError> {
    let dir = dst
        .parent()
        .ok_or("install destination has no parent directory")?;
    let file_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("tmux-sandbox");
    let tmp_dst = dir.join(format!(".{file_name}.tmp.{}", std::process::id()));

    let result = (|| -> Result<(), DynError> {
        fs::copy(src, &tmp_dst)?;

        // Make sure the file is executable (unix only; no-op on Windows builds).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&tmp_dst)?.permissions();
            perms.set_mode(perms.mode() | 0o111);
            fs::set_permissions(&tmp_dst, perms)?;
        }

        fs::rename(&tmp_dst, dst)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp_dst);
    }

    result
}

/// Copy `sandbox-policy.yaml` from the workspace root into
/// `~/.local/share/tmux-sandbox/sandbox-policy.yaml`.
fn install_sandbox_policy(workspace_root: &Path) -> Result<(), DynError> {
    let policy_src = workspace_root.join("sandbox-policy.yaml");
    if !policy_src.exists() {
        return Err(format!(
            "sandbox-policy.yaml not found at {}",
            policy_src.display()
        )
        .into());
    }

    let home = home_dir().ok_or("could not determine home directory")?;
    let data_dir = home.join(".local/share/tmux-sandbox");
    fs::create_dir_all(&data_dir)?;

    let policy_dst = data_dir.join("sandbox-policy.yaml");
    fs::copy(&policy_src, &policy_dst)?;
    println!("Policy:    {}", policy_dst.display());

    Ok(())
}

/// Run `tmux-sandbox completions <shell>` and write the output to the
/// conventional completion file location for each supported shell.
fn install_completions(binary: &Path) -> Result<(), DynError> {
    let home = home_dir().ok_or("could not determine home directory")?;

    let shells: &[(&str, PathBuf)] = &[
        (
            "bash",
            home.join(".local/share/bash-completion/completions/tmux-sandbox"),
        ),
        (
            "zsh",
            home.join(".local/share/zsh/site-functions/_tmux_sandbox"),
        ),
        (
            "fish",
            home.join(".config/fish/completions/tmux-sandbox.fish"),
        ),
    ];

    for (shell, dest) in shells {
        let output = Command::new(binary)
            .args(["completions", shell])
            .output()
            .map_err(|e| format!("failed to run completions for {shell}: {e}"))?;

        if !output.status.success() {
            eprintln!("Warning: could not generate {shell} completions, skipping.");
            continue;
        }

        if let Some(parent) = dest.parent() {
            // Skip if the parent directory doesn't exist and we can't create it
            // (e.g. fish isn't installed). We try to create it but tolerate failure.
            if let Err(e) = fs::create_dir_all(parent) {
                eprintln!(
                    "Warning: could not create {}: {e}, skipping {shell} completions.",
                    parent.display()
                );
                continue;
            }
        }

        fs::write(dest, &output.stdout)
            .map_err(|e| format!("failed to write {shell} completions to {}: {e}", dest.display()))?;

        println!("Completions ({}): {}", shell, dest.display());
    }

    println!();
    println!("To activate completions for your current session, run the appropriate command:");
    println!("  bash: source ~/.local/share/bash-completion/completions/tmux-sandbox");
    println!("  zsh:  source ~/.local/share/zsh/site-functions/_tmux_sandbox");
    println!("  fish: # completions are loaded automatically from ~/.config/fish/completions/");

    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn cargo() -> Command {
    // Respect a CARGO override (e.g. from rustup's cargo wrapper).
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    Command::new(cargo)
}

/// Returns the root of the Cargo workspace (the directory that contains the
/// top-level `Cargo.toml`).  When xtask is invoked via `cargo xtask` the
/// `CARGO_MANIFEST_DIR` env var points at the *xtask* package, so we walk up
/// one level to reach the workspace root.
fn workspace_root() -> PathBuf {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            env::current_dir().expect("could not determine current directory")
        });

    // The xtask crate lives at <workspace_root>/xtask, so its parent is the
    // workspace root.
    manifest_dir
        .parent()
        .unwrap_or(&manifest_dir)
        .to_path_buf()
}

/// Returns `~/.local/bin`, expanding the home directory.
fn install_dir() -> Result<PathBuf, DynError> {
    let home = home_dir().ok_or("could not determine home directory")?;
    Ok(home.join(".local").join("bin"))
}

/// Best-effort home-directory detection without pulling in extra crates.
fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Returns `true` when `dir` appears in the `PATH` environment variable.
fn dir_in_path(dir: &Path) -> bool {
    env::var_os("PATH")
        .map(|path_var| {
            env::split_paths(&path_var)
                .any(|p| p == dir)
        })
        .unwrap_or(false)
}

fn check_status(status: ExitStatus, cmd: &str) -> Result<(), DynError> {
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{cmd}` failed with exit code: {}", status.code().unwrap_or(-1)).into())
    }
}
