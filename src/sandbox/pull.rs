use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::config;
use crate::sandbox::lock::ProjectLock;
use crate::sandbox::provider::SandboxProvider;

// ── Public types ──────────────────────────────────────────────────────────────

/// All information gathered about one project during the download/prepare phase.
/// Passed to `apply_action` once the caller has chosen what to do.
pub struct ProjectPullInfo {
    pub name: String,
    /// Oneline git log entries (newest-first) for commits not yet on host.
    pub commits: Vec<String>,
    /// Lines from `git diff --stat` between host HEAD and sandbox HEAD.
    pub diff_stat: Vec<String>,
    pub sandbox_head: String,
    pub host_head: String,
    /// Name of the temporary git remote added on the host repo.
    pub remote_name: String,
    /// Absolute path to the host-side project repo.
    pub host_path: PathBuf,
    /// Absolute path to the downloaded (temporary) sandbox copy.
    pub dl_path: PathBuf,
    /// Held for the lifetime of this struct to prevent concurrent git branch
    /// operations on the same host project repo from other sandbox processes.
    pub _lock: ProjectLock,
}

/// The operation the caller wants to perform on a prepared project.
pub enum PullAction {
    CherryPick,
    Rebase,
    ApplyPatches,
    Skip,
}

/// Outcome of `apply_action`.
pub enum PullActionResult {
    /// Operation completed successfully.
    Ok,
    /// A git conflict occurred; the message explains how to resolve.
    Conflict(String),
    /// Unrecoverable error.
    Error(String),
}

// ── Phase 1: prepare ──────────────────────────────────────────────────────────

/// Download a single project from the sandbox and compute the diff info.
///
/// Returns `Ok(None)` when there are no new commits (nothing to pull).
/// Returns `Ok(Some(info))` when there are commits to review.
/// `tmpdir` must outlive the returned `ProjectPullInfo` (the `dl_path` lives inside it).
pub fn prepare_project(
    prov: &dyn SandboxProvider,
    sandbox_name: &str,
    project: &str,
    tmpdir: &Path,
    log: impl Fn(&str),
) -> anyhow::Result<Option<ProjectPullInfo>> {
    let projects_dir = config::projects_dir();
    let host_path = projects_dir.join(project);

    if !host_path.is_dir() {
        log(&format!(
            "Warning: host project {} not found, skipping",
            host_path.display()
        ));
        return Ok(None);
    }

    let host_str = host_path.to_string_lossy().to_string();
    let sandbox_path = format!("{}/{}", config::SANDBOX_MOUNT, project);

    // Quick pre-check: compare HEADs before downloading
    let sandbox_head_pre = prov.run_cmd_output(
        sandbox_name,
        &format!("git -C {} rev-parse HEAD 2>/dev/null", sandbox_path),
    );
    let host_head_pre = git_rev_parse(&host_str, "HEAD");

    if let (Some(ref sb), Some(ref hh)) = (&sandbox_head_pre, &host_head_pre) {
        if sb == hh {
            log(&format!("[{}] No new commits, skipping.", project));
            return Ok(None);
        }
    }

    // Download project from sandbox into tmpdir
    log(&format!("Downloading {}...", project));
    let dl_path = tmpdir.join(project);
    if !prov.download(sandbox_name, &sandbox_path, &dl_path.to_string_lossy()) {
        return Err(anyhow::anyhow!("failed to download {}", project));
    }
    if !dl_path.is_dir() {
        return Err(anyhow::anyhow!(
            "downloaded {} is not a directory",
            project
        ));
    }

    let remote_name = format!("openshell-{}", sandbox_name);
    let dl_str = dl_path.to_string_lossy().to_string();

    // Set up / update the temporary git remote on the host repo
    log("Fetching remote...");
    let has_remote = Command::new("git")
        .args(["-C", &host_str, "remote", "get-url", &remote_name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if !has_remote {
        let _ = Command::new("git")
            .args(["-C", &host_str, "remote", "add", &remote_name, &dl_str])
            .output();
    } else {
        let _ = Command::new("git")
            .args(["-C", &host_str, "remote", "set-url", &remote_name, &dl_str])
            .output();
    }

    let _ = Command::new("git")
        .args(["-C", &host_str, "fetch", &remote_name])
        .stderr(Stdio::null())
        .output();

    // Acquire the per-project lock before mutating the host branch.
    // Held through apply_action (via ProjectPullInfo._lock) so no concurrent
    // sandbox create/add/pull can switch branches on this repo underneath us.
    let lock = ProjectLock::acquire(project)?;

    // Ensure the host is on the sandbox-named branch before resolving HEADs
    // and applying changes. Creates the branch from HEAD if it doesn't exist.
    ensure_sandbox_branch_host(&host_str, sandbox_name);

    // Resolve HEADs from the downloaded copy
    let sandbox_head = match git_rev_parse(&dl_str, "HEAD") {
        Some(h) => h,
        None => {
            cleanup_remote(&host_str, &remote_name);
            return Ok(None);
        }
    };
    let host_head = match git_rev_parse(&host_str, "HEAD") {
        Some(h) => h,
        None => {
            cleanup_remote(&host_str, &remote_name);
            return Ok(None);
        }
    };

    if sandbox_head == host_head {
        log(&format!("[{}] No new commits.", project));
        cleanup_remote(&host_str, &remote_name);
        return Ok(None);
    }

    // Collect commit log
    let remote_head_ref = format!("{}/HEAD", remote_name);
    let log_range = format!("HEAD..{}", remote_head_ref);
    let commits = git_log_oneline(&host_str, &log_range)
        .unwrap_or_else(|| {
            // Fallback to raw SHAs
            let range = format!("{}..{}", host_head, sandbox_head);
            git_log_oneline(&host_str, &range).unwrap_or_default()
        });

    // Collect diff stat
    let diff_range = format!("HEAD...{}", remote_head_ref);
    let diff_stat = git_diff_stat(&host_str, &diff_range)
        .unwrap_or_else(|| {
            let range = format!("{}...{}", host_head, sandbox_head);
            git_diff_stat(&host_str, &range).unwrap_or_default()
        });

    Ok(Some(ProjectPullInfo {
        name: project.to_string(),
        commits,
        diff_stat,
        sandbox_head,
        host_head,
        remote_name,
        host_path,
        dl_path,
        _lock: lock,
    }))
}

// ── Phase 2: apply ────────────────────────────────────────────────────────────

/// Apply the chosen action to a prepared project.
/// `log` receives output lines as they are produced.
pub fn apply_action(
    info: &ProjectPullInfo,
    action: PullAction,
    log: impl Fn(&str),
) -> PullActionResult {
    let host_str = info.host_path.to_string_lossy().to_string();
    let dl_str = info.dl_path.to_string_lossy().to_string();
    let remote_head_ref = format!("{}/HEAD", info.remote_name);

    match action {
        PullAction::Skip => {
            log(&format!("Skipping {}.", info.name));
            PullActionResult::Ok
        }

        PullAction::CherryPick => {
            let rev_range = format!("HEAD..{}", remote_head_ref);
            let commits = git_rev_list(&host_str, &rev_range).unwrap_or_else(|| {
                let range = format!("{}..{}", info.host_head, info.sandbox_head);
                git_rev_list(&host_str, &range).unwrap_or_default()
            });

            for commit in &commits {
                let oneline = git_log_oneline_single(&host_str, commit);
                log(&format!("Cherry-picking {}...", oneline));

                let output = Command::new("git")
                    .args(["-C", &host_str, "cherry-pick", commit])
                    .output();

                match output {
                    Ok(o) if o.status.success() => {
                        // Log any stdout from git
                        for line in String::from_utf8_lossy(&o.stdout).lines() {
                            if !line.trim().is_empty() {
                                log(line);
                            }
                        }
                    }
                    Ok(o) => {
                        let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
                        return PullActionResult::Conflict(format!(
                            "Cherry-pick conflict on {}.\n\nResolve in another terminal:\n  cd {}\n  # fix conflicts\n  git cherry-pick --continue\n\n{}",
                            oneline, host_str, stderr
                        ));
                    }
                    Err(e) => return PullActionResult::Error(e.to_string()),
                }
            }
            PullActionResult::Ok
        }

        PullAction::Rebase => {
            let rebase_ref = if git_rev_parse(&host_str, &remote_head_ref).is_some() {
                remote_head_ref.clone()
            } else {
                info.sandbox_head.clone()
            };

            log(&format!("Rebasing onto {}...", rebase_ref));
            let output = Command::new("git")
                .args(["-C", &host_str, "rebase", &rebase_ref])
                .output();

            match output {
                Ok(o) if o.status.success() => {
                    for line in String::from_utf8_lossy(&o.stdout).lines() {
                        if !line.trim().is_empty() {
                            log(line);
                        }
                    }
                    PullActionResult::Ok
                }
                Ok(o) => {
                    let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    PullActionResult::Conflict(format!(
                        "Rebase conflict.\n\nResolve in another terminal:\n  cd {}\n  # fix conflicts\n  git rebase --continue\n\n{}",
                        host_str, stderr
                    ))
                }
                Err(e) => PullActionResult::Error(e.to_string()),
            }
        }

        PullAction::ApplyPatches => {
            let patch_range =
                if git_rev_parse(&host_str, &format!("{}/HEAD", info.remote_name)).is_some() {
                    format!("HEAD..{}/HEAD", info.remote_name)
                } else {
                    format!("{}..{}", info.host_head, info.sandbox_head)
                };

            log("Generating patches...");
            let format_patch = Command::new("git")
                .args(["-C", &dl_str, "format-patch", "--stdout", &patch_range])
                .stdout(Stdio::piped())
                .spawn();

            match format_patch {
                Ok(mut child) => {
                    log("Applying patches...");
                    let am = Command::new("git")
                        .args(["-C", &host_str, "am"])
                        .stdin(child.stdout.take().unwrap())
                        .output();
                    let _ = child.wait();

                    match am {
                        Ok(o) if o.status.success() => {
                            for line in String::from_utf8_lossy(&o.stdout).lines() {
                                if !line.trim().is_empty() {
                                    log(line);
                                }
                            }
                            PullActionResult::Ok
                        }
                        Ok(o) => {
                            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
                            PullActionResult::Conflict(format!(
                                "Patch apply conflict.\n\nResolve in another terminal:\n  cd {}\n  # fix conflicts\n  git am --continue\n\n{}",
                                host_str, stderr
                            ))
                        }
                        Err(e) => PullActionResult::Error(e.to_string()),
                    }
                }
                Err(e) => PullActionResult::Error(format!("failed to run format-patch: {}", e)),
            }
        }
    }
}

// ── Phase 3: cleanup ──────────────────────────────────────────────────────────

/// Remove the temporary git remote added during prepare.
pub fn cleanup_project(info: &ProjectPullInfo) {
    cleanup_remote(
        &info.host_path.to_string_lossy(),
        &info.remote_name,
    );
}

// ── Internal helpers ──────────────────────────────────────────────────────────

fn git_rev_parse(repo: &str, refspec: &str) -> Option<String> {
    Command::new("git")
        .args(["-C", repo, "rev-parse", refspec])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn git_log_oneline(repo: &str, range: &str) -> Option<Vec<String>> {
    let o = Command::new("git")
        .args(["-C", repo, "log", "--oneline", range])
        .output()
        .ok()?;
    if !o.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| l.to_string())
            .collect(),
    )
}

fn git_log_oneline_single(repo: &str, commit: &str) -> String {
    Command::new("git")
        .args(["-C", repo, "log", "--oneline", "-1", commit])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| commit[..8.min(commit.len())].to_string())
}

fn git_diff_stat(repo: &str, range: &str) -> Option<Vec<String>> {
    let o = Command::new("git")
        .args(["-C", repo, "diff", "--stat", range])
        .output()
        .ok()?;
    if !o.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| l.to_string())
            .collect(),
    )
}

fn git_rev_list(repo: &str, range: &str) -> Option<Vec<String>> {
    let o = Command::new("git")
        .args(["-C", repo, "rev-list", "--reverse", range])
        .output()
        .ok()?;
    if !o.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| l.to_string())
            .collect(),
    )
}

fn cleanup_remote(repo: &str, remote_name: &str) {
    let _ = Command::new("git")
        .args(["-C", repo, "remote", "remove", remote_name])
        .stderr(Stdio::null())
        .output();
}

/// Ensure the host project repo is on a branch named `branch`.
/// Checks out the branch if it already exists; otherwise creates it from HEAD.
/// Errors are non-fatal and only printed as warnings.
fn ensure_sandbox_branch_host(repo: &str, branch: &str) {
    // Try switching to an existing branch first.
    let switched = Command::new("git")
        .args(["-C", repo, "checkout", branch])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if !switched {
        // Branch doesn't exist yet — create it from HEAD.
        let created = Command::new("git")
            .args(["-C", repo, "checkout", "-b", branch])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if !created {
            eprintln!(
                "Warning: could not create branch '{}' in {}",
                branch, repo
            );
        }
    }
}
