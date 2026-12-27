mod git;
mod hg;

use crate::utils::{check_status, command, expand_home, run_with_work_dir};
use anyhow::{Context, Result, ensure, format_err};
use std::ffi::OsStr;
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
    pub fn remove<'a>(&self, path: &Path, roots: impl IntoIterator<Item = &'a Path>) -> Result<()> {
        ensure!(
            detect_vcs_from_dir(path) == Some(*self),
            "repository marker changed at {}",
            path.display()
        );
        // An explicitly configured root may itself be a directory symlink.
        // Remove the confirmed link, leaving the checkout it points to intact.
        if fs::symlink_metadata(path)?.is_symlink() {
            // Git can record the spelling of a link in an alternates file.
            // Resolve only its parent so references to the target remain valid.
            let link = path
                .parent()
                .context("missing link parent")?
                .join(".")
                .canonicalize()?
                .join(path.file_name().context("missing link name")?);
            check_dependencies(&link, roots)?;
            #[cfg(windows)]
            let removed = fs::remove_dir(path);
            #[cfg(not(windows))]
            let removed = fs::remove_file(path);
            return removed.with_context(|| format!("failed to unlink {}", path.display()));
        }
        if matches!(self, Self::GitBackend) {
            ensure!(
                !path.join(hg::MARKER).is_dir(),
                "refusing to remove {path:?} with both Git and Mercurial metadata"
            );
        } else {
            hg::verify_checkout(path)?;
        }
        // Report the borrowing checkout before a separate Git directory
        // inside the selected tree is identified as nested storage.
        check_dependencies(&path.canonicalize()?, roots)?;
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

/// Reserve marker names even on case-insensitive filesystems.
pub fn is_vcs_marker(name: &OsStr) -> bool {
    name.eq_ignore_ascii_case(git::MARKER) || name.eq_ignore_ascii_case(hg::MARKER)
}

// Marker symlinks also matter before cloning: creating the destination
// could turn a dangling link into a directory and hide its entire subtree.
fn is_checkout_marker(path: &Path, kind: fs::FileType) -> Result<bool> {
    Ok(kind.is_symlink()
        || kind.is_dir()
        || (kind.is_file()
            && path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(git::MARKER))
            && is_gitfile(path).with_context(|| format!("failed to inspect {path:?}"))?))
}

pub fn check_clone_parent(dir: &Path) -> Result<()> {
    ensure!(
        !git::has_repository_layout(dir)?,
        "cannot clone inside Git metadata at {dir:?}"
    );
    for name in [git::MARKER, hg::MARKER] {
        let path = dir.join(name);
        let meta = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => result.with_context(|| format!("failed to inspect {path:?}"))?,
        };
        ensure!(
            !is_checkout_marker(&path, meta.file_type())?,
            "cannot clone inside checkout with marker {path:?}"
        );
    }
    Ok(())
}

// Discovery prunes at the first checkout. Recursive removal would also
// delete any unlisted checkouts below it, including those in hidden dirs.
fn check_nested_checkouts(root: &Path) -> Result<()> {
    let own_git = root.join(git::MARKER);
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        let entries =
            fs::read_dir(&dir).with_context(|| format!("failed to inspect {}", dir.display()))?;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let kind = entry.file_type()?;
            if name.eq_ignore_ascii_case("HEAD") && dir != own_git {
                ensure!(
                    !git::has_repository_layout(&dir)?,
                    "cannot remove {root:?}: Git repository at {dir:?}"
                );
            }
            // Exempt the checkout's own markers, but still inspect their
            // contents (e.g. a separate checkout under .git/hooks).
            if dir != root && is_vcs_marker(&name) {
                ensure!(
                    !is_checkout_marker(&entry.path(), kind)?,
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

// Only the borrower may record a shared history. A profile filter limits
// deletion candidates, not the search for dependent working copies.
fn check_dependencies<'a>(source: &Path, roots: impl IntoIterator<Item = &'a Path>) -> Result<()> {
    let mut pending = Vec::new();
    for root in roots {
        let root = expand_home(root).context("failed to expand repository root")?;
        match root.canonicalize() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => pending.push(result.with_context(|| format!("failed to resolve {root:?}"))?),
        }
    }
    pending.sort_unstable();
    pending.dedup();
    // Include hidden and nested working copies, but never descend into
    // metadata or follow directory links beneath a configured root.
    while let Some(dir) = pending.pop() {
        if dir.starts_with(source) {
            continue;
        }
        for entry in fs::read_dir(&dir).with_context(|| format!("failed to inspect {dir:?}"))? {
            let entry = entry?;
            let name = entry.file_name();
            let kind = entry.file_type()?;
            if name.eq_ignore_ascii_case("HEAD") && git::has_repository_layout(&dir)? {
                git::check_dependency(&dir, source)?;
            }
            if name.eq_ignore_ascii_case(git::MARKER) {
                git::check_dependency(&entry.path(), source)?;
            } else if name.eq_ignore_ascii_case(hg::MARKER) {
                if kind.is_dir() || kind.is_symlink() {
                    hg::check_dependency(&entry.path(), source)?;
                }
            } else if kind.is_dir() {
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
