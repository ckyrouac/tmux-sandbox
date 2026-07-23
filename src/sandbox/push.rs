use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::config;
use crate::sandbox::provider::SandboxProvider;
use crate::sandbox::projects;

// ── Public types ──────────────────────────────────────────────────────────────

/// Information gathered during the prepare phase for one project.
pub struct ProjectPushInfo {
    pub name: String,
    /// Commits on host not yet in sandbox: git log --oneline <sandbox-head>..<host-head>
    pub commits: Vec<String>,
    /// Lines from `git diff --stat <sandbox-head> <host-head>` on host.
    pub diff_stat: Vec<String>,
    pub sandbox_head: String,
    pub host_head: String,
    /// Absolute path to the host-side project repo.
    pub host_path: PathBuf,
    /// Path inside the sandbox (e.g. /sandbox/myproject).
    pub sandbox_path: String,
    /// Bundle filename placed in /tmp/ inside the sandbox.
    pub bundle_name: String,
}

/// Outcome of `apply_push`.
pub enum PushActionResult {
    Ok,
    Conflict(String),
    Error(String),
}

// ── Phase 1: prepare ──────────────────────────────────────────────────────────

/// Inspect the diff between host and sandbox for one project.
///
/// Returns `Ok(None)` when:
///   - HEADs are already in sync (nothing to push), or
///   - The sandbox has uncommitted changes (push blocked until clean).
/// Returns `Ok(Some(info))` when there are commits to push and sandbox is clean.
pub fn prepare_push(
    prov: &dyn SandboxProvider,
    sandbox_name: &str,
    project: &str,
    log: impl Fn(&str),
) -> anyhow::Result<Option<ProjectPushInfo>> {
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

    // Get host HEAD
    let host_head = match git_rev_parse(&host_str, "HEAD") {
        Some(h) => h,
        None => {
            log(&format!("[{}] Not a git repo on host, skipping.", project));
            return Ok(None);
        }
    };

    // Get sandbox HEAD via SSH
    log(&format!("[{}] Checking sandbox HEAD...", project));
    let sandbox_head = match prov.run_cmd_output(
        sandbox_name,
        &format!("git -C {} rev-parse HEAD 2>/dev/null", sandbox_path),
    ) {
        Some(h) if !h.is_empty() => h,
        _ => {
            log(&format!("[{}] No git repo in sandbox, skipping.", project));
            return Ok(None);
        }
    };

    if sandbox_head == host_head {
        log(&format!("[{}] Already up to date, skipping.", project));
        return Ok(None);
    }

    // Check sandbox dirty status — block if there are uncommitted changes
    log(&format!("[{}] Checking sandbox working tree...", project));
    let dirty_output = prov.run_cmd_output(
        sandbox_name,
        &format!("git -C {} status --short 2>/dev/null", sandbox_path),
    );
    let dirty_lines: Vec<String> = dirty_output
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.to_string())
        .collect();

    if !dirty_lines.is_empty() {
        log(&format!(
            "[{}] Sandbox has {} uncommitted change(s) — commit or stash inside the sandbox before pushing.",
            project,
            dirty_lines.len()
        ));
        for dl in &dirty_lines {
            log(&format!("  {}", dl));
        }
        return Ok(None);
    }

    // Collect commits host has that sandbox doesn't
    let log_range = format!("{}..{}", sandbox_head, host_head);
    let commits = git_log_oneline(&host_str, &log_range).unwrap_or_default();

    if commits.is_empty() {
        // sandbox_head might be ahead of host — nothing for us to push
        log(&format!("[{}] No new host commits to push.", project));
        return Ok(None);
    }

    // Collect diff stat
    let diff_stat =
        git_diff_stat(&host_str, &sandbox_head, &host_head).unwrap_or_default();

    let bundle_name = format!("{}-{}.bundle", sandbox_name, project);

    Ok(Some(ProjectPushInfo {
        name: project.to_string(),
        commits,
        diff_stat,
        sandbox_head,
        host_head,
        host_path,
        sandbox_path,
        bundle_name,
    }))
}

// ── Phase 2: apply ────────────────────────────────────────────────────────────

/// Push host commits into the sandbox by bundling them, uploading the bundle,
/// fetching it inside the sandbox, then rebasing the sandbox's commits on top.
pub fn apply_push(
    prov: &dyn SandboxProvider,
    sandbox_name: &str,
    info: &ProjectPushInfo,
    log: impl Fn(&str),
) -> PushActionResult {
    let host_str = info.host_path.to_string_lossy().to_string();

    // Create a temporary directory on the host for the bundle file
    let tmpdir = match tempfile::tempdir() {
        Ok(d) => d,
        Err(e) => return PushActionResult::Error(format!("failed to create tmpdir: {}", e)),
    };
    let bundle_path = tmpdir.path().join(&info.bundle_name);
    let bundle_str = bundle_path.to_string_lossy().to_string();

    // Step 1: create git bundle on host
    log("Creating git bundle...");
    let bundle_range = format!("{}..{}", info.sandbox_head, info.host_head);
    let bundle_result = Command::new("git")
        .args([
            "-C",
            &host_str,
            "bundle",
            "create",
            &bundle_str,
            &bundle_range,
        ])
        .stderr(Stdio::piped())
        .output();

    match bundle_result {
        Ok(o) if !o.status.success() => {
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            return PushActionResult::Error(format!("git bundle create failed: {}", stderr));
        }
        Err(e) => return PushActionResult::Error(format!("git bundle create error: {}", e)),
        _ => {}
    }

    // Step 2: upload bundle to /tmp/ inside the sandbox
    log("Uploading bundle to sandbox...");
    projects::upload_file_silent(prov, sandbox_name, &bundle_str, "/tmp/");

    // Step 3: fetch the bundle inside the sandbox (sets FETCH_HEAD)
    log("Fetching bundle in sandbox...");
    let sandbox_bundle = format!("/tmp/{}", info.bundle_name);
    let fetch_output = prov.run_cmd_output(
        sandbox_name,
        &format!(
            "git -C {} fetch {} 2>&1",
            info.sandbox_path, sandbox_bundle
        ),
    );
    if let Some(out) = fetch_output {
        for line in out.lines() {
            if !line.trim().is_empty() {
                log(line);
            }
        }
    } else {
        // fetch failed — clean up and report
        prov.run_cmd_silent(sandbox_name, &format!("rm -f {}", sandbox_bundle));
        return PushActionResult::Error(
            "git fetch failed inside sandbox — is the sandbox reachable?".to_string(),
        );
    }

    // Step 4: rebase sandbox commits onto FETCH_HEAD
    log(&format!(
        "Rebasing sandbox commits onto {} ...",
        &info.host_head[..8.min(info.host_head.len())]
    ));
    let rebase_output = prov.run_cmd_output(
        sandbox_name,
        &format!(
            "git -C {} rebase FETCH_HEAD 2>&1",
            info.sandbox_path
        ),
    );

    // Step 5: clean up bundle from sandbox
    prov.run_cmd_silent(sandbox_name, &format!("rm -f {}", sandbox_bundle));

    match rebase_output {
        Some(out) => {
            // Emit output lines
            for line in out.lines() {
                if !line.trim().is_empty() {
                    log(line);
                }
            }
            // Detect conflict: git rebase leaves a REBASE_HEAD on conflict
            let is_conflict = prov.run_cmd_output(
                sandbox_name,
                &format!(
                    "test -f {}/.git/REBASE_HEAD && echo conflict",
                    info.sandbox_path
                ),
            );
            if is_conflict.as_deref() == Some("conflict") {
                PushActionResult::Conflict(format!(
                    "Rebase conflict in {} sandbox.\n\nResolve in the sandbox terminal:\n  cd {}\n  # fix conflicts, then:\n  git add <files>\n  git rebase --continue",
                    info.name, info.sandbox_path
                ))
            } else {
                PushActionResult::Ok
            }
        }
        None => PushActionResult::Conflict(format!(
            "Rebase may have conflicted in {} — SSH command failed.\n\nCheck the sandbox terminal:\n  cd {}\n  git status",
            info.name, info.sandbox_path
        )),
    }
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

fn git_diff_stat(repo: &str, from: &str, to: &str) -> Option<Vec<String>> {
    let o = Command::new("git")
        .args(["-C", repo, "diff", "--stat", from, to])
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
