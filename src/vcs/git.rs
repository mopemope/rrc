use super::VCSBackend;
use crate::utils::{command_in_dir, run_silently, run_with_work_dir};
use anyhow::{Context, Result, bail, ensure};
use std::{fs, io, path::Path};

/// Hosts that only serve git repositories, so no network probe is needed.
const KNOWN_HOSTS: &[&str] = &["github.com", "gitlab.com", "bitbucket.org", "codeberg.org"];

pub const MARKER: &str = ".git";
pub const CLONE_CMD: &[&str] = &["git", "clone"];
pub const UPDATE_CMD: &[&str] = &["git", "pull", "--ff-only"];

pub fn from_str(url: &str, host: &str) -> Result<VCSBackend> {
    if KNOWN_HOSTS.contains(&host) || url.ends_with(".git") {
        return Ok(VCSBackend::GitBackend);
    }

    if run_silently(&["git", "ls-remote", "--", url])? {
        Ok(VCSBackend::GitBackend)
    } else {
        bail!("not a git repository")
    }
}

pub fn remove(path: &Path) -> Result<()> {
    // Git's worktree list can omit a damaged registration. Check the shared
    // registry itself before recursively removing a checkout and its history.
    let output = command_in_dir(
        &[
            "git",
            "--git-dir=.git",
            "rev-parse",
            "--git-path",
            "worktrees",
        ],
        path,
    )?
    .output()
    .with_context(|| {
        format!(
            "failed to locate Git worktree registry for {}",
            path.display()
        )
    })?;
    ensure!(
        output.status.success(),
        "failed to locate Git worktree registry for {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    let bytes = output
        .stdout
        .strip_suffix(b"\n")
        .context("missing worktree registry path from Git")?;
    #[cfg(unix)]
    let name = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(bytes)
    };
    #[cfg(not(unix))]
    let name = std::str::from_utf8(bytes.strip_suffix(b"\r").unwrap_or(bytes))?;

    let registry = path.join(name);
    let has_registrations = match fs::symlink_metadata(&registry) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        result => {
            result.with_context(|| format!("failed to inspect {}", registry.display()))?;
            fs::read_dir(&registry)
                .with_context(|| format!("failed to read {}", registry.display()))?
                .next()
                .transpose()?
                .is_some()
        }
    };
    if has_registrations {
        return run_with_work_dir(
            &["git", "--git-dir=.git", "worktree", "remove", "--", "."],
            path,
        )
        .with_context(|| format!("failed to remove Git worktree {}", path.display()));
    }
    fs::remove_dir_all(path).with_context(|| format!("failed to remove {}", path.display()))
}
