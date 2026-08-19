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
    //
    // `git bundle create` requires the *included* (positive) endpoint of the
    // revision range to be a proper ref (branch/tag/HEAD) — a bare commit
    // SHA1 is not accepted and results in "Refusing to create empty bundle."
    // even when the range is non-empty. Use `HEAD` rather than
    // `info.host_head` for the positive side; the excluded (negative) side
    // may remain a raw SHA1.
    match git_rev_parse(&host_str, "HEAD") {
        Some(current_head) if current_head == info.host_head => {}
        _ => {
            return PushActionResult::Error(
                "host repo HEAD changed since the diff was computed — re-run push to retry"
                    .to_string(),
            )
        }
    }

    log("Creating git bundle...");
    let bundle_range = format!("{}..HEAD", info.sandbox_head);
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
}
