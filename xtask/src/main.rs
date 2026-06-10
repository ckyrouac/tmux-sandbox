use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

type DynError = Box<dyn std::error::Error>;

const USAGE: &str = "\
Usage:
  cargo xtask <command>

Commands:
  install    Build and install tmux-sandbox into ~/.local/bin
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

/// Build the `tmux-sandbox` binary in release mode and copy it to
/// `~/.local/bin/tmux-sandbox`, creating the directory if needed.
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

    // --- copy ---
    fs::copy(&binary_src, &binary_dst)?;

    // Make sure the file is executable (unix only; no-op on Windows builds).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&binary_dst)?.permissions();
        perms.set_mode(perms.mode() | 0o111);
        fs::set_permissions(&binary_dst, perms)?;
    }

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
