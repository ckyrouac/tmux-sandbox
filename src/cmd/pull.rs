use std::io::{self, BufRead, Write};
use std::process::{Command, Stdio};

use anyhow::bail;

use crate::config;
use crate::name::validate_name;
use crate::sandbox::{metadata, provider};

pub fn cmd_pull(args: &[String]) -> anyhow::Result<()> {
    let name = args.first().map(|s| s.as_str()).unwrap_or("");
    if name.is_empty() {
        bail!("usage: tmux-sandbox pull <name> [--project <project>]...");
    }
    validate_name(name)?;

    // Parse --project flags from the remaining args
    let mut filter_projects: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--project" {
            i += 1;
            if i >= args.len() {
                bail!("--project requires an argument");
            }
            filter_projects.push(args[i].clone());
        } else {
            bail!("unknown argument: {}", args[i]);
        }
        i += 1;
    }

    let sandbox_dir = metadata::sandbox_dir(name);
    if !sandbox_dir.is_dir() {
        bail!("sandbox '{}' does not exist", name);
    }

    let all_projects = metadata::read_projects(name);
    if all_projects.is_empty() {
        println!("No projects found in sandbox '{}'.", name);
        return Ok(());
    }

    // If --project was specified, validate each requested project exists in the sandbox
    if !filter_projects.is_empty() {
        for p in &filter_projects {
            if !all_projects.contains(p) {
                bail!(
                    "project '{}' is not in sandbox '{}'. Available: {}",
                    p,
                    name,
                    all_projects.join(", ")
                );
            }
        }
    }

    // Determine the set of projects to consider
    let projects: Vec<String> = if filter_projects.is_empty() {
        all_projects
    } else {
        filter_projects
    };

    // Create provider from stored type
    let sandbox_type = metadata::read_type(name);
    let prov = provider::create_provider(&sandbox_type)?;

    // Verify sandbox exists
    if !prov.exists(name) {
        bail!("sandbox '{}' not found in provider '{}'", name, sandbox_type);
    }

    // Create temp directory for downloads
    let tmpdir = tempfile::tempdir()?;
    let projects_dir = config::projects_dir();

    let mut project_count = 0;

    for project in &projects {
        let host_project = projects_dir.join(project);
        if !host_project.is_dir() {
            eprintln!(
                "Warning: host project {} not found, skipping {}",
                host_project.display(),
                project
            );
            continue;
        }

        let host_str = host_project.to_string_lossy().to_string();

        // Check sandbox HEAD via SSH before downloading
        let sandbox_path = format!("{}/{}", config::SANDBOX_MOUNT, project);
        let sandbox_head_pre = prov.run_cmd_output(
            name,
            &format!("git -C {} rev-parse HEAD 2>/dev/null", sandbox_path),
        );
        let host_head_pre = git_rev_parse(&host_str, "HEAD");

        if let (Some(ref sb), Some(ref hh)) = (&sandbox_head_pre, &host_head_pre) {
            if sb == hh {
                println!("[{}] No new commits, skipping download.", project);
                continue;
            }
        }

        // Download project from sandbox
        // openshell download places source inside destination (like cp),
        // so download to tmpdir to create tmpdir/project/
        println!("Downloading {} from sandbox...", project);
        let download_dest = tmpdir.path().join(project);
        if !prov.download(
            name,
            &sandbox_path,
            &tmpdir.path().to_string_lossy(),
        ) {
            eprintln!("Warning: failed to download {}, skipping", project);
            continue;
        }

        if !download_dest.is_dir() {
            eprintln!("Warning: downloaded {} is not a directory, skipping", project);
            continue;
        }

        let remote_name = format!("openshell-{}", name);
        let dl_str = download_dest.to_string_lossy().to_string();

        // Add git remote pointing to the downloaded copy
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

        // Compare HEADs
        let sandbox_head = git_rev_parse(&dl_str, "HEAD");
        let host_head = git_rev_parse(&host_str, "HEAD");

        if sandbox_head.is_none() || host_head.is_none() {
            let _ = Command::new("git")
                .args(["-C", &host_str, "remote", "remove", &remote_name])
                .stderr(Stdio::null())
                .output();
            continue;
        }

        let sandbox_head = sandbox_head.unwrap();
        let host_head = host_head.unwrap();

        if sandbox_head == host_head {
            println!("[{}] No new commits.", project);
            let _ = Command::new("git")
                .args(["-C", &host_str, "remote", "remove", &remote_name])
                .stderr(Stdio::null())
                .output();
            continue;
        }

        println!();
        println!("━━━ {} ━━━", project);
        println!();
        println!("New commits:");

        // Try remote_name/HEAD first, fall back to raw SHAs
        let remote_head_ref = format!("{}/HEAD", remote_name);
        let log_range = format!("HEAD..{}", remote_head_ref);
        let log_result = Command::new("git")
            .args(["-C", &host_str, "log", "--oneline", &log_range])
            .output();

        match log_result {
            Ok(o) if o.status.success() => {
                print!("{}", String::from_utf8_lossy(&o.stdout));
            }
            _ => {
                let fallback_range = format!("{}..{}", host_head, sandbox_head);
                let _ = Command::new("git")
                    .args(["-C", &host_str, "log", "--oneline", &fallback_range])
                    .status();
            }
        }

        println!();
        println!("Diff summary:");

        let diff_range = format!("HEAD...{}", remote_head_ref);
        let diff_result = Command::new("git")
            .args(["-C", &host_str, "diff", "--stat", &diff_range])
            .output();

        match diff_result {
            Ok(o) if o.status.success() => {
                print!("{}", String::from_utf8_lossy(&o.stdout));
            }
            _ => {
                let fallback_range = format!("{}...{}", host_head, sandbox_head);
                let _ = Command::new("git")
                    .args(["-C", &host_str, "diff", "--stat", &fallback_range])
                    .status();
            }
        }

        println!();

        // Interactive menu
        loop {
            print!("(c)herry-pick, (r)ebase, (a)pply patches, (d)iff, (s)kip? ");
            io::stdout().flush()?;

            let stdin = io::stdin();
            let mut line = String::new();
            stdin.lock().read_line(&mut line)?;
            let action = line.trim().chars().next().unwrap_or(' ');
            println!();

            match action {
                'c' => {
                    // Cherry-pick
                    let rev_range = format!("HEAD..{}", remote_head_ref);
                    let rev_list = Command::new("git")
                        .args(["-C", &host_str, "rev-list", "--reverse", &rev_range])
                        .output();

                    let commits: Vec<String> = match rev_list {
                        Ok(o) if o.status.success() => {
                            String::from_utf8_lossy(&o.stdout)
                                .lines()
                                .filter(|l| !l.is_empty())
                                .map(|l| l.to_string())
                                .collect()
                        }
                        _ => {
                            let fallback_range = format!("{}..{}", host_head, sandbox_head);
                            Command::new("git")
                                .args(["-C", &host_str, "rev-list", "--reverse", &fallback_range])
                                .output()
                                .map(|o| {
                                    String::from_utf8_lossy(&o.stdout)
                                        .lines()
                                        .filter(|l| !l.is_empty())
                                        .map(|l| l.to_string())
                                        .collect()
                                })
                                .unwrap_or_default()
                        }
                    };

                    for commit in &commits {
                        // Get oneline for display
                        let oneline = Command::new("git")
                            .args(["-C", &host_str, "log", "--oneline", "-1", commit])
                            .output()
                            .map(|o| {
                                String::from_utf8_lossy(&o.stdout).trim().to_string()
                            })
                            .unwrap_or_default();
                        println!("Cherry-picking {}...", oneline);

                        let status = Command::new("git")
                            .args(["-C", &host_str, "cherry-pick", commit])
                            .status();

                        if !status.map(|s| s.success()).unwrap_or(false) {
                            println!(
                                "Cherry-pick conflict — resolve manually in {}",
                                host_str
                            );
                            break;
                        }
                    }
                    break;
                }
                'r' => {
                    // Rebase
                    let rebase_ref = if git_rev_parse(&host_str, &remote_head_ref).is_some() {
                        remote_head_ref.clone()
                    } else {
                        sandbox_head.clone()
                    };

                    let status = Command::new("git")
                        .args(["-C", &host_str, "rebase", &rebase_ref])
                        .status();

                    if !status.map(|s| s.success()).unwrap_or(false) {
                        println!(
                            "Rebase conflict — resolve manually in {} with 'git rebase --continue'",
                            host_str
                        );
                    }
                    break;
                }
                'a' => {
                    // Apply patches
                    let patch_range =
                        if git_rev_parse(&host_str, &format!("{}/HEAD", remote_name)).is_some() {
                            format!("HEAD..{}/HEAD", remote_name)
                        } else {
                            format!("{}..{}", host_head, sandbox_head)
                        };

                    let format_patch = Command::new("git")
                        .args(["-C", &dl_str, "format-patch", "--stdout", &patch_range])
                        .stdout(Stdio::piped())
                        .spawn();

                    if let Ok(mut child) = format_patch {
                        let am = Command::new("git")
                            .args(["-C", &host_str, "am"])
                            .stdin(child.stdout.take().unwrap())
                            .status();

                        let _ = child.wait();

                        if !am.map(|s| s.success()).unwrap_or(false) {
                            println!(
                                "Patch apply conflict — resolve manually in {} with 'git am --continue'",
                                host_str
                            );
                        }
                    }
                    break;
                }
                'd' => {
                    // Show full diff
                    let diff_range2 = format!("HEAD...{}", remote_head_ref);
                    let result = Command::new("git")
                        .args(["-C", &host_str, "diff", &diff_range2])
                        .status();
                    if !result.map(|s| s.success()).unwrap_or(false) {
                        let fallback = format!("{}...{}", host_head, sandbox_head);
                        let _ = Command::new("git")
                            .args(["-C", &host_str, "diff", &fallback])
                            .status();
                    }
                    // Loop continues
                }
                's' => {
                    println!("Skipping {}.", project);
                    break;
                }
                _ => {
                    println!("Invalid option.");
                }
            }
        }

        // Clean up remote
        let _ = Command::new("git")
            .args(["-C", &host_str, "remote", "remove", &remote_name])
            .stderr(Stdio::null())
            .output();

        project_count += 1;
    }

    if project_count == 0 {
        println!("No projects with changes found in sandbox '{}'.", name);
    }

    Ok(())
}

fn git_rev_parse(repo: &str, refspec: &str) -> Option<String> {
    Command::new("git")
        .args(["-C", repo, "rev-parse", refspec])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}
