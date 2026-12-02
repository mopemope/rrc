mod git;
mod hg;

use crate::utils::{check_status, command, run_with_work_dir};
use anyhow::{Context, Result, ensure, format_err};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VCSBackend {
    GitBackend,
    MercurialBackend,
}

impl VCSBackend {
    /// Clones the remote repository `url` into `path`.
    pub fn clone_repository(&self, url: &str, path: &Path) -> Result<()> {
        let clone = match self {
            VCSBackend::GitBackend => git::CLONE_CMD,
            VCSBackend::MercurialBackend => hg::CLONE_CMD,
        };
        let status = command(clone).args(["--", url]).arg(path).status()?;
        check_status(clone, status)
    }

    /// Removes the confirmed checkout. Let Git unregister linked worktrees
    /// and enforce its protections when another checkout shares the repository.
    pub fn remove(&self, path: &Path) -> Result<()> {
        ensure!(
            detect_vcs_from_dir(path) == Some(*self),
            "repository marker changed at {}",
            path.display()
        );
        // An explicitly configured root may itself be a directory symlink.
        // Remove the confirmed link, leaving the checkout it points to intact.
        if fs::symlink_metadata(path)?.is_symlink() {
            #[cfg(windows)]
            let removed = fs::remove_dir(path);
            #[cfg(not(windows))]
            let removed = fs::remove_file(path);
            return removed.with_context(|| format!("failed to unlink {}", path.display()));
        }
        if matches!(self, Self::GitBackend) {
            return git::remove(path);
        }
        fs::remove_dir_all(path).with_context(|| format!("failed to remove {}", path.display()))
    }

    /// Updates the local repository at `path`.
    pub fn update(&self, path: &Path) -> Result<()> {
        run_with_work_dir(self.update_command(), path)
    }

    /// The command that updates a local repository of this backend.
    pub fn update_command(&self) -> &'static [&'static str] {
        match self {
            VCSBackend::GitBackend => git::UPDATE_CMD,
            VCSBackend::MercurialBackend => hg::UPDATE_CMD,
        }
    }
}

/// Detects the backend of the remote repository `url` hosted on `host`.
/// This may probe the remote over the network.
pub fn detect_vcs(url: &str, host: &str) -> Result<VCSBackend> {
    git::from_str(url, host).or_else(|git_err| {
        hg::from_str(url).map_err(|hg_err| {
            format_err!("failed to detect vcs backend of {url} (git: {git_err:#}, hg: {hg_err:#})")
        })
    })
}

/// Detects the backend of the local repository at `dir`, if it is one.
pub fn detect_vcs_from_dir(dir: &Path) -> Option<VCSBackend> {
    let git = dir.join(git::MARKER);
    if let Ok(meta) = fs::metadata(&git) {
        // Worktrees and submodules use a gitfile pointing at their metadata.
        let mut header = [0; 8];
        if meta.is_dir()
            || (meta.is_file()
                && File::open(git)
                    .and_then(|mut file| file.read_exact(&mut header))
                    .is_ok()
                && &header == b"gitdir: ")
        {
            return Some(VCSBackend::GitBackend);
        }
    }
    if dir.join(hg::MARKER).is_dir() {
        Some(VCSBackend::MercurialBackend)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_vcs_known_hosts() {
        for (url, host) in [
            ("https://github.com/user/repo", "github.com"),
            ("https://gitlab.com/user/repo", "gitlab.com"),
            ("git@github.com:user/repo.git", "github.com"),
            ("https://example.invalid/user/repo.git", "example.invalid"),
        ] {
            assert_eq!(detect_vcs(url, host).unwrap(), VCSBackend::GitBackend);
        }
    }

    #[test]
    fn test_detect_vcs_from_dir() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(detect_vcs_from_dir(dir.path()), None);
        assert_eq!(detect_vcs_from_dir(&dir.path().join("missing")), None);

        std::fs::create_dir(dir.path().join(".hg")).unwrap();
        assert_eq!(
            detect_vcs_from_dir(dir.path()),
            Some(VCSBackend::MercurialBackend)
        );

        // A `.git` file (worktree / submodule) also marks a git repository.
        std::fs::write(dir.path().join(".git"), "gitdir: elsewhere").unwrap();
        assert_eq!(
            detect_vcs_from_dir(dir.path()),
            Some(VCSBackend::GitBackend)
        );
    }
}
