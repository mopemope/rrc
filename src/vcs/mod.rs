mod git;
mod hg;

use crate::utils::{check_status, command, run_with_work_dir};
use anyhow::{Context, Result, ensure, format_err};
use std::fs::{self, File};
use std::io::{self, Read};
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
        check_nested_checkouts(path)?;
        if matches!(self, Self::GitBackend) {
            return git::remove(path);
        }
        fs::remove_dir_all(path).with_context(|| format!("failed to remove {}", path.display()))
    }

    /// Updates the local repository at `path`.
    pub fn update(&self, path: &Path) -> Result<()> {
        run_with_work_dir(self.update_command(path)?, path)
    }

    /// Validate the target for both batch updates and get -u.
    pub fn update_command(&self, path: &Path) -> Result<&'static [&'static str]> {
        match self {
            VCSBackend::GitBackend => {
                git::verify_checkout(path)?;
                Ok(git::UPDATE_CMD)
            }
            VCSBackend::MercurialBackend => Ok(hg::UPDATE_CMD),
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

fn is_gitfile(path: &Path) -> io::Result<bool> {
    let mut header = [0; 8];
    match File::open(path)?.read_exact(&mut header) {
        Ok(()) => Ok(&header == b"gitdir: "),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

// Discovery prunes at the first checkout. Recursive removal would also
// delete any unlisted checkouts below it, including those in hidden dirs.
fn check_nested_checkouts(root: &Path) -> Result<()> {
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        let entries =
            fs::read_dir(&dir).with_context(|| format!("failed to inspect {}", dir.display()))?;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let kind = entry.file_type()?;
            // Exempt the checkout's own markers, but still inspect their
            // contents (e.g. a separate checkout under .git/hooks).
            let git_marker = name.eq_ignore_ascii_case(git::MARKER);
            if dir != root && (git_marker || name.eq_ignore_ascii_case(hg::MARKER)) {
                // A checkout can store its metadata elsewhere. Preserve
                // marker symlinks without traversing their targets.
                let marker = kind.is_symlink()
                    || kind.is_dir()
                    || (git_marker
                        && kind.is_file()
                        && is_gitfile(&entry.path()).with_context(|| {
                            format!("failed to inspect {}", entry.path().display())
                        })?);
                ensure!(
                    !marker,
                    "cannot remove {root:?}: nested checkout at {dir:?}"
                );
            } else if kind.is_dir() {
                // DirEntry::file_type does not follow symlinks.
                pending.push(entry.path());
            }
        }
    }
    Ok(())
}

/// Detects the backend of the local repository at `dir`, if it is one.
pub fn detect_vcs_from_dir(dir: &Path) -> Option<VCSBackend> {
    let git = dir.join(git::MARKER);
    if let Ok(meta) = fs::metadata(&git) {
        // Worktrees and submodules use a gitfile pointing at their metadata.
        if meta.is_dir() || (meta.is_file() && is_gitfile(&git).unwrap_or(false)) {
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
