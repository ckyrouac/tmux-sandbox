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
    /// Lines from `git status --short` in the sandbox. Non-empty means the
    /// sandbox has uncommitted changes. In normal (non-force) mode this
    /// blocks the push; in force mode these are shown as "will be discarded".
    pub dirty_lines: Vec<String>,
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
/// When `force` is `false` (normal push):
///   Returns `Ok(None)` when HEADs are already in sync, or when the sandbox
///   has uncommitted changes (push blocked until clean), or when there are
///   no new host commits.
///   Returns `Ok(Some(info))` when there are commits to push and sandbox is clean.
///
/// When `force` is `true` (force-replace):
///   Uncommitted changes and "no new commits" no longer block — the caller
///   intends to discard sandbox-only history/changes and replace with the
///   host's version. Only bails out (`Ok(None)`) when there is genuinely
///   nothing to do (sandbox already matches host and has a clean tree), or
///   when the host/sandbox repos can't be inspected at all.
pub fn prepare_push(
    prov: &dyn SandboxProvider,
    sandbox_name: &str,
    project: &str,
    force: bool,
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

    // Check sandbox dirty status.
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

    if sandbox_head == host_head && dirty_lines.is_empty() {
        log(&format!("[{}] Already up to date, skipping.", project));
        return Ok(None);
    }

    if !force {
        // Normal (rebase) mode: an uncommitted sandbox tree blocks the push.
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
    }

    // Collect commits host has that sandbox doesn't
    let log_range = format!("{}..{}", sandbox_head, host_head);
    let commits = git_log_oneline(&host_str, &log_range).unwrap_or_default();

    if !force && commits.is_empty() {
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
        dirty_lines,
        sandbox_head,
        host_head,
        host_path,
        sandbox_path,
        bundle_name,
    }))
}

// ── Phase 2: apply ────────────────────────────────────────────────────────────

/// Result of the shared bundle-create / upload / fetch steps used by both
/// `apply_push` and `apply_force_push`.
enum BundleFetchOutcome {
    /// Bundle was created, uploaded, and fetched inside the sandbox.
    /// `sandbox_bundle` is the path to remove after the caller finishes.
    Fetched { sandbox_bundle: String },
    /// `sandbox_head` already equals `host_head` — nothing to bundle/fetch.
    /// The caller only needs to deal with the sandbox's dirty tree, if any.
    UpToDate,
}

/// Create a git bundle on the host containing `bundle_range`, upload it, and
/// fetch it inside the sandbox (leaving `FETCH_HEAD` set).
///
/// Shared by `apply_push` (which rebases on top of `FETCH_HEAD`, bundling
/// only `sandbox_head..HEAD`) and `apply_force_push` (which hard-resets to
/// `FETCH_HEAD`, bundling the *entire* history reachable from `HEAD` since
/// the sandbox may have diverged commits the host has never seen, making an
/// incremental range against `sandbox_head` unresolvable on the host).
fn bundle_upload_fetch(
    prov: &dyn SandboxProvider,
    sandbox_name: &str,
    info: &ProjectPushInfo,
    bundle_range: &str,
    log: &dyn Fn(&str),
) -> Result<BundleFetchOutcome, PushActionResult> {
    let host_str = info.host_path.to_string_lossy().to_string();

    // Guard against the host HEAD having moved since `prepare_push` computed
    // this diff — checked unconditionally (even on the `UpToDate` fast path)
    // so a force-push can't silently no-op against a stale snapshot while
    // newer host commits have since landed.
    match git_rev_parse(&host_str, "HEAD") {
        Some(current_head) if current_head == info.host_head => {}
        _ => {
            return Err(PushActionResult::Error(
                "host repo HEAD changed since the diff was computed — re-run push to retry"
                    .to_string(),
            ))
        }
    }

    if info.sandbox_head == info.host_head {
        return Ok(BundleFetchOutcome::UpToDate);
    }

    // Create a temporary directory on the host for the bundle file
    let tmpdir = match tempfile::tempdir() {
        Ok(d) => d,
        Err(e) => return Err(PushActionResult::Error(format!("failed to create tmpdir: {}", e))),
    };
    let bundle_path = tmpdir.path().join(&info.bundle_name);
    let bundle_str = bundle_path.to_string_lossy().to_string();

    // Step 1: create git bundle on host.
    //
    // `git bundle create` requires the *included* (positive) endpoint of the
    // revision range to be a proper ref (branch/tag/HEAD) — a bare commit
    // SHA1 is not accepted and results in "Refusing to create empty bundle."
    // even when the range is non-empty. Callers use `HEAD` rather than
    // `info.host_head` for the positive side; the excluded (negative) side
    // may remain a raw SHA1.
    log("Creating git bundle...");
    let bundle_result = Command::new("git")
        .args([
            "-C",
            &host_str,
            "bundle",
            "create",
            &bundle_str,
            bundle_range,
        ])
        .stderr(Stdio::piped())
        .output();

    match bundle_result {
        Ok(o) if !o.status.success() => {
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            return Err(PushActionResult::Error(format!("git bundle create failed: {}", stderr)));
        }
        Err(e) => return Err(PushActionResult::Error(format!("git bundle create error: {}", e))),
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
    match fetch_output {
        Some(out) => {
            for line in out.lines() {
                if !line.trim().is_empty() {
                    log(line);
                }
            }
            Ok(BundleFetchOutcome::Fetched { sandbox_bundle })
        }
        None => {
            // fetch failed — clean up and report
            prov.run_cmd_silent(sandbox_name, &format!("rm -f {}", sandbox_bundle));
            Err(PushActionResult::Error(
                "git fetch failed inside sandbox — is the sandbox reachable?".to_string(),
            ))
        }
    }
}

/// Push host commits into the sandbox by bundling them, uploading the bundle,
/// fetching it inside the sandbox, then rebasing the sandbox's commits on top.
pub fn apply_push(
    prov: &dyn SandboxProvider,
    sandbox_name: &str,
    info: &ProjectPushInfo,
    log: impl Fn(&str),
) -> PushActionResult {
    let bundle_range = format!("{}..HEAD", info.sandbox_head);
    let sandbox_bundle = match bundle_upload_fetch(prov, sandbox_name, info, &bundle_range, &log) {
        Ok(BundleFetchOutcome::Fetched { sandbox_bundle }) => sandbox_bundle,
        Ok(BundleFetchOutcome::UpToDate) => {
            // Nothing to fetch — sandbox already has host's commits (this
            // path is only reachable if a caller invokes apply_push despite
            // prepare_push reporting no new commits).
            return PushActionResult::Ok;
        }
        Err(result) => return result,
    };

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

/// Completely replace the sandbox's project copy with the host's version.
///
/// Bundles and fetches host commits the same way `apply_push` does, but
/// instead of rebasing, hard-resets the sandbox branch to the fetched
/// commit. This discards any sandbox-only commits and uncommitted tracked
/// changes and cannot conflict. Untracked files in the sandbox are left
/// alone (no `git clean`).
pub fn apply_force_push(
    prov: &dyn SandboxProvider,
    sandbox_name: &str,
    info: &ProjectPushInfo,
    log: impl Fn(&str),
) -> PushActionResult {
    // Bundle the *entire* history reachable from HEAD rather than an
    // incremental range against `sandbox_head`: the sandbox may have local
    // commits the host has never seen, which would make `sandbox_head` an
    // unresolvable revision on the host side.
    let (reset_target, sandbox_bundle) = match bundle_upload_fetch(prov, sandbox_name, info, "HEAD", &log) {
        Ok(BundleFetchOutcome::Fetched { sandbox_bundle }) => {
            ("FETCH_HEAD".to_string(), Some(sandbox_bundle))
        }
        Ok(BundleFetchOutcome::UpToDate) => ("HEAD".to_string(), None),
        Err(result) => return result,
    };

    log(&format!(
        "Force-resetting sandbox to {} ...",
        &info.host_head[..8.min(info.host_head.len())]
    ));
    let reset_output = prov.run_cmd_output(
        sandbox_name,
        &format!(
            "git -C {} reset --hard {} 2>&1",
            info.sandbox_path, reset_target
        ),
    );

    // Clean up bundle from sandbox, if one was uploaded.
    if let Some(sandbox_bundle) = &sandbox_bundle {
        prov.run_cmd_silent(sandbox_name, &format!("rm -f {}", sandbox_bundle));
    }

    match reset_output {
        Some(out) => {
            for line in out.lines() {
                if !line.trim().is_empty() {
                    log(line);
                }
            }
            PushActionResult::Ok
        }
        None => PushActionResult::Error(
            "git reset --hard failed inside sandbox — is the sandbox reachable?".to_string(),
        ),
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

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Mutex;

    /// A `SandboxProvider` stand-in that runs commands against a plain local
    /// directory instead of a real remote sandbox. Any occurrence of the
    /// magic `/__SANDBOX__` or `/__TMP__` path prefixes in commands/uploads
    /// is rewritten to point at real temp directories on disk, so the
    /// existing push.rs code (which hardcodes the sandbox project path and
    /// `/tmp/`) can be exercised end-to-end without touching the real
    /// filesystem root.
    struct LocalMockProvider {
        // Real path standing in for the sandbox's project checkout.
        project_dir: PathBuf,
        // Real path standing in for the sandbox's /tmp.
        tmp_dir: PathBuf,
        last_cmd: Mutex<Vec<String>>,
    }

    impl LocalMockProvider {
        fn rewrite(&self, cmd: &str) -> String {
            // Replace the `/tmp/` placeholder *before* substituting the real
            // sandbox project path — the project path itself typically lives
            // under the real `/tmp`, so doing this in the other order would
            // corrupt it via a second, unwanted substitution.
            cmd.replace("/tmp/", &format!("{}/", self.tmp_dir.to_string_lossy()))
                .replace("/__SANDBOX__", &self.project_dir.to_string_lossy())
        }
    }

    impl SandboxProvider for LocalMockProvider {
        fn provider_type(&self) -> &str {
            "mock"
        }
        fn create(&self, _name: &str) -> anyhow::Result<u32> {
            Ok(0)
        }
        fn delete(&self, _name: &str) {}
        fn exists(&self, _name: &str) -> bool {
            true
        }
        fn status(&self, _name: &str) -> &'static str {
            "running"
        }
        fn is_reachable(&self, _name: &str) -> bool {
            true
        }
        fn upload(&self, _name: &str, _src: &str, _dest: &str) -> bool {
            true
        }
        fn upload_no_gitignore(&self, _name: &str, _src: &str, _dest: &str) -> bool {
            true
        }
        fn upload_silent(&self, _name: &str, src: &str, dest: &str) {
            let dest = self.rewrite(dest);
            let dest_path = PathBuf::from(&dest);
            let file_name = PathBuf::from(src)
                .file_name()
                .map(|f| f.to_owned())
                .unwrap_or_default();
            let _ = fs::create_dir_all(&dest_path);
            let _ = fs::copy(src, dest_path.join(file_name));
        }
        fn download(&self, _name: &str, _sandbox_path: &str, _dest: &str) -> bool {
            true
        }
        fn run_cmd(&self, name: &str, cmd: &str) -> bool {
            self.run_cmd_output(name, cmd).is_some()
        }
        fn run_cmd_silent(&self, name: &str, cmd: &str) {
            let _ = self.run_cmd_output(name, cmd);
        }
        fn run_cmd_output(&self, _name: &str, cmd: &str) -> Option<String> {
            let real_cmd = self.rewrite(cmd);
            self.last_cmd.lock().unwrap().push(real_cmd.clone());
            let o = Command::new("sh").arg("-c").arg(&real_cmd).output().ok()?;
            if !o.status.success() {
                return None;
            }
            Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
        }
        fn test_dir(&self, _name: &str, _path: &str) -> bool {
            true
        }
        fn shell_cmd(&self, _name: &str) -> String {
            String::new()
        }
    }

    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git command failed to run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn init_repo(dir: &std::path::Path) {
        fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q"]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
    }

    /// Regression test for: `git bundle create` fails with "Refusing to
    /// create empty bundle." when the *positive* end of the revision range
    /// is a bare commit SHA1 instead of a ref (e.g. HEAD). `apply_push` used
    /// to pass `info.host_head` (a raw SHA1) directly, which triggered this
    /// failure even though there were real commits to push. This test drives
    /// `apply_push` through a full prepare -> apply cycle against real local
    /// git repos and asserts the push succeeds.
    #[test]
    fn apply_push_bundles_and_rebases_successfully() {
        let host_tmp = tempfile::tempdir().unwrap();
        let sandbox_tmp = tempfile::tempdir().unwrap();
        let sandbox_side_tmp = tempfile::tempdir().unwrap();

        let host_repo = host_tmp.path().join("proj");
        let sandbox_repo = sandbox_tmp.path().join("proj");

        // Set up a shared history, then diverge: the "sandbox" repo is a
        // clone at commit c1; the host repo gains additional commits c2, c3.
        init_repo(&host_repo);
        fs::write(host_repo.join("f.txt"), "one\n").unwrap();
        git(&host_repo, &["add", "."]);
        git(&host_repo, &["commit", "-q", "-m", "c1"]);

        git(
            host_tmp.path(),
            &[
                "clone",
                "-q",
                host_repo.to_str().unwrap(),
                sandbox_repo.to_str().unwrap(),
            ],
        );

        fs::write(host_repo.join("f.txt"), "two\n").unwrap();
        git(&host_repo, &["commit", "-q", "-am", "c2"]);
        fs::write(host_repo.join("f.txt"), "three\n").unwrap();
        git(&host_repo, &["commit", "-q", "-am", "c3"]);

        let sandbox_head = git(&sandbox_repo, &["rev-parse", "HEAD"]);
        let host_head = git(&host_repo, &["rev-parse", "HEAD"]);
        assert_ne!(sandbox_head, host_head);

        let commits = git_log_oneline(
            &host_repo.to_string_lossy(),
            &format!("{}..{}", sandbox_head, host_head),
        )
        .unwrap();
        assert_eq!(commits.len(), 2);

        let info = ProjectPushInfo {
            name: "proj".to_string(),
            commits,
            diff_stat: Vec::new(),
            dirty_lines: Vec::new(),
            sandbox_head,
            host_head,
            host_path: host_repo.clone(),
            sandbox_path: "/__SANDBOX__".to_string(),
            bundle_name: "test-proj.bundle".to_string(),
        };

        let prov = LocalMockProvider {
            project_dir: sandbox_repo.clone(),
            tmp_dir: sandbox_side_tmp.path().to_path_buf(),
            last_cmd: Mutex::new(Vec::new()),
        };

        let logs: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let result = apply_push(&prov, "testsandbox", &info, |msg| {
            logs.lock().unwrap().push(msg.to_string())
        });

        let joined_logs = logs.lock().unwrap().join("\n");
        let result_desc = match &result {
            PushActionResult::Ok => "Ok".to_string(),
            PushActionResult::Conflict(m) => format!("Conflict({})", m),
            PushActionResult::Error(m) => format!("Error({})", m),
        };
        assert!(
            matches!(result, PushActionResult::Ok),
            "expected push to succeed, got {}. Logs:\n{}",
            result_desc,
            joined_logs
        );

        // Verify the sandbox repo actually advanced to the host's HEAD.
        let sandbox_head_after = git(&sandbox_repo, &["rev-parse", "HEAD"]);
        let host_head_final = git(&host_repo, &["rev-parse", "HEAD"]);
        assert_eq!(sandbox_head_after, host_head_final);

        // The bundle should have been cleaned up from the "sandbox" tmp dir.
        assert!(!sandbox_side_tmp.path().join("test-proj.bundle").exists());
    }

    /// `apply_force_push` must completely replace the sandbox's project copy
    /// with the host's version: any sandbox-only commit is discarded, any
    /// uncommitted tracked-file change is discarded, and the result can
    /// never be a conflict.
    #[test]
    fn apply_force_push_discards_sandbox_only_commits_and_dirty_changes() {
        let host_tmp = tempfile::tempdir().unwrap();
        let sandbox_tmp = tempfile::tempdir().unwrap();
        let sandbox_side_tmp = tempfile::tempdir().unwrap();

        let host_repo = host_tmp.path().join("proj");
        let sandbox_repo = sandbox_tmp.path().join("proj");

        // Shared history, then diverge: host gains c2; sandbox gains its own
        // local commit "sandbox-only" not present on host.
        init_repo(&host_repo);
        fs::write(host_repo.join("f.txt"), "one\n").unwrap();
        git(&host_repo, &["add", "."]);
        git(&host_repo, &["commit", "-q", "-m", "c1"]);

        git(
            host_tmp.path(),
            &[
                "clone",
                "-q",
                host_repo.to_str().unwrap(),
                sandbox_repo.to_str().unwrap(),
            ],
        );

        // Host advances.
        fs::write(host_repo.join("f.txt"), "two\n").unwrap();
        git(&host_repo, &["commit", "-q", "-am", "c2"]);

        // Sandbox advances independently with its own commit.
        fs::write(sandbox_repo.join("g.txt"), "sandbox-only\n").unwrap();
        git(&sandbox_repo, &["add", "."]);
        git(&sandbox_repo, &["commit", "-q", "-m", "sandbox-only"]);

        // Sandbox also has an uncommitted change to a tracked file.
        fs::write(sandbox_repo.join("f.txt"), "dirty-uncommitted\n").unwrap();

        let sandbox_head = git(&sandbox_repo, &["rev-parse", "HEAD"]);
        let host_head = git(&host_repo, &["rev-parse", "HEAD"]);
        assert_ne!(sandbox_head, host_head);

        let dirty_status = git(&sandbox_repo, &["status", "--short"]);
        assert!(!dirty_status.is_empty());

        let info = ProjectPushInfo {
            name: "proj".to_string(),
            commits: Vec::new(),
            diff_stat: Vec::new(),
            dirty_lines: dirty_status.lines().map(|l| l.to_string()).collect(),
            sandbox_head,
            host_head: host_head.clone(),
            host_path: host_repo.clone(),
            sandbox_path: "/__SANDBOX__".to_string(),
            bundle_name: "test-proj-force.bundle".to_string(),
        };

        let prov = LocalMockProvider {
            project_dir: sandbox_repo.clone(),
            tmp_dir: sandbox_side_tmp.path().to_path_buf(),
            last_cmd: Mutex::new(Vec::new()),
        };

        let logs: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let result = apply_force_push(&prov, "testsandbox", &info, |msg| {
            logs.lock().unwrap().push(msg.to_string())
        });

        let joined_logs = logs.lock().unwrap().join("\n");
        let result_desc = match &result {
            PushActionResult::Ok => "Ok".to_string(),
            PushActionResult::Conflict(m) => format!("Conflict({})", m),
            PushActionResult::Error(m) => format!("Error({})", m),
        };
        assert!(
            matches!(result, PushActionResult::Ok),
            "expected force push to succeed, got {}. Logs:\n{}",
            result_desc,
            joined_logs
        );

        // Sandbox HEAD now matches host exactly; sandbox-only commit is gone.
        let sandbox_head_after = git(&sandbox_repo, &["rev-parse", "HEAD"]);
        assert_eq!(sandbox_head_after, host_head);

        // Working tree is clean and matches host's content — the
        // uncommitted change to f.txt was discarded.
        let dirty_after = git(&sandbox_repo, &["status", "--short"]);
        assert!(dirty_after.is_empty(), "expected clean tree, got: {}", dirty_after);
        let content = fs::read_to_string(sandbox_repo.join("f.txt")).unwrap();
        assert_eq!(content, "two\n");

        // Untracked file left behind by `git commit`'s working dir is gone
        // because it was part of the discarded sandbox-only commit (reset
        // --hard removes it from the tree); g.txt should no longer exist.
        assert!(!sandbox_repo.join("g.txt").exists());

        // The bundle should have been cleaned up from the "sandbox" tmp dir.
        assert!(!sandbox_side_tmp.path().join("test-proj-force.bundle").exists());
    }

    /// When sandbox HEAD already equals host HEAD (only a dirty tree
    /// differs), `apply_force_push` should skip the bundle/fetch entirely
    /// and just hard-reset locally in the sandbox.
    #[test]
    fn apply_force_push_resets_dirty_tree_when_heads_already_match() {
        let host_tmp = tempfile::tempdir().unwrap();
        let sandbox_tmp = tempfile::tempdir().unwrap();
        let sandbox_side_tmp = tempfile::tempdir().unwrap();

        let host_repo = host_tmp.path().join("proj");
        let sandbox_repo = sandbox_tmp.path().join("proj");

        init_repo(&host_repo);
        fs::write(host_repo.join("f.txt"), "one\n").unwrap();
        git(&host_repo, &["add", "."]);
        git(&host_repo, &["commit", "-q", "-m", "c1"]);

        git(
            host_tmp.path(),
            &[
                "clone",
                "-q",
                host_repo.to_str().unwrap(),
                sandbox_repo.to_str().unwrap(),
            ],
        );

        // Sandbox has an uncommitted change but the same HEAD as host.
        fs::write(sandbox_repo.join("f.txt"), "dirty-uncommitted\n").unwrap();

        let sandbox_head = git(&sandbox_repo, &["rev-parse", "HEAD"]);
        let host_head = git(&host_repo, &["rev-parse", "HEAD"]);
        assert_eq!(sandbox_head, host_head);

        let info = ProjectPushInfo {
            name: "proj".to_string(),
            commits: Vec::new(),
            diff_stat: Vec::new(),
            dirty_lines: vec![" M f.txt".to_string()],
            sandbox_head,
            host_head: host_head.clone(),
            host_path: host_repo.clone(),
            sandbox_path: "/__SANDBOX__".to_string(),
            bundle_name: "test-proj-force2.bundle".to_string(),
        };

        let prov = LocalMockProvider {
            project_dir: sandbox_repo.clone(),
            tmp_dir: sandbox_side_tmp.path().to_path_buf(),
            last_cmd: Mutex::new(Vec::new()),
        };

        let result = apply_force_push(&prov, "testsandbox", &info, |_| {});
        assert!(matches!(result, PushActionResult::Ok));

        let dirty_after = git(&sandbox_repo, &["status", "--short"]);
        assert!(dirty_after.is_empty(), "expected clean tree, got: {}", dirty_after);
        let content = fs::read_to_string(sandbox_repo.join("f.txt")).unwrap();
        assert_eq!(content, "one\n");

        // Verify the bundle/fetch shortcut was actually taken: no `git
        // fetch` should have run, and the reset should target plain `HEAD`
        // (the sandbox's own current head), not `FETCH_HEAD`.
        let cmds = prov.last_cmd.lock().unwrap();
        assert!(
            !cmds.iter().any(|c| c.contains("fetch")),
            "expected no bundle/fetch when heads already match, got commands: {:?}",
            *cmds
        );
        assert!(
            cmds.iter().any(|c| c.contains("reset --hard HEAD")),
            "expected a 'reset --hard HEAD' command, got: {:?}",
            *cmds
        );
    }
}
