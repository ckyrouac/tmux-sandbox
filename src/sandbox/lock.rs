use std::fs::{self, File};
use std::os::unix::io::AsRawFd;

use crate::config;

/// An exclusive per-project flock guard.
///
/// Acquiring a `ProjectLock` blocks until no other `tmux-sandbox` process
/// holds a lock for the same project name. The lock is automatically released
/// when this value is dropped (the kernel closes the file descriptor).
///
/// Lock files live at `~/sandboxes/.locks/<project>.lock`. Stale files left
/// by crashed processes are harmless — the next caller just re-acquires them.
pub struct ProjectLock {
    // Held open so the kernel flock stays active. Dropped (and lock released)
    // when the ProjectLock is dropped.
    _file: File,
}

impl ProjectLock {
    /// Acquire an exclusive lock for `project`, blocking until available.
    pub fn acquire(project: &str) -> anyhow::Result<ProjectLock> {
        let locks_dir = config::locks_dir();
        fs::create_dir_all(&locks_dir)?;

        let lock_path = locks_dir.join(format!("{}.lock", project));
        let file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .open(&lock_path)?;

        // LOCK_EX: exclusive lock; blocks until acquired.
        let fd = file.as_raw_fd();
        let ret = unsafe { libc::flock(fd, libc::LOCK_EX) };
        if ret != 0 {
            let err = std::io::Error::last_os_error();
            anyhow::bail!("failed to lock {}: {}", lock_path.display(), err);
        }

        Ok(ProjectLock { _file: file })
    }
}
