mod dependencies;
pub(super) use dependencies::check_dependency;

use super::VCSBackend;
use crate::utils::{command_in_dir, run_silently, run_with_work_dir};
use anyhow::{Context, Result, bail, ensure};
use std::{fs, io, path::Path};

/// Hosts that only serve git repositories, so no network probe is needed.
const KNOWN_HOSTS: &[&str] = &["github.com", "gitlab.com", "bitbucket.org", "codeberg.org"];

pub const MARKER: &str = ".git";
pub const CLONE_CMD: &[&str] = &["git", "clone"];
pub const UPDATE_CMD: &[&str] = &["git", "--git-dir=.git", "pull", "--ff-only"];

fn is_metadata_file(path: &Path) -> Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        result => result.with_context(|| format!("failed to inspect {path:?}"))?,
    };
    Ok(meta.is_file() || meta.is_symlink())
}

/// Bare repositories and separate Git directories have no enclosing
/// checkout marker. Protect their layout without relying on a .git suffix
/// or running Git in every directory. An unborn branch still has a HEAD.
pub(super) fn has_repository_layout(dir: &Path) -> Result<bool> {
    if !is_metadata_file(&dir.join("HEAD"))? {
        return Ok(false);
    }
    // A common directory can hold both objects and refs elsewhere.
    if is_metadata_file(&dir.join("commondir"))? {
        return Ok(true);
    }
    for name in ["objects", "refs"] {
        let path = dir.join(name);
        let meta = match fs::metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            result => result.with_context(|| format!("failed to inspect {path:?}"))?,
        };
        if !meta.is_dir() {
            return Ok(false);
        }
    }
    Ok(true)
}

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

fn git_path(line: &[u8]) -> Result<&Path> {
    let bytes = line.strip_suffix(b"\n").context("missing path from Git")?;
    native_path(bytes)
}

fn native_path(bytes: &[u8]) -> Result<&Path> {
    ensure!(!bytes.is_empty(), "empty path from Git");
    #[cfg(unix)]
    let name = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(bytes)
    };
    #[cfg(not(unix))]
    let name = std::str::from_utf8(bytes.strip_suffix(b"\r").unwrap_or(bytes))?;

    Ok(Path::new(name))
}

/// Pin discovery to the selected marker. A damaged .git directory can make
/// Git discover an ancestor, and core.worktree can redirect even a valid one.
pub fn verify_checkout(path: &Path) -> Result<()> {
    let output = command_in_dir(
        &[
            "git",
            "--git-dir=.git",
            "rev-parse",
            "--is-inside-work-tree",
            "--show-prefix",
            "--git-dir",
        ],
        path,
    )?
    .output()
    .with_context(|| format!("failed to verify Git checkout at {path:?}"))?;
    ensure!(
        output.status.success(),
        "failed to verify Git checkout at {path:?}: {}",
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    // At the root Git prints true, an empty prefix, then the Git directory.
    // Strip just the known fields: a valid directory name may contain newlines.
    let dir = output
        .stdout
        .strip_prefix(b"true\n\n")
        .or_else(|| output.stdout.strip_prefix(b"true\r\n\r\n"))
        .with_context(|| format!("selected directory is not the Git worktree root: {path:?}"))?;
    let admin = path.join(git_path(dir)?);
    if admin.join("commondir").try_exists()? {
        // A copied gitfile can otherwise operate on another linked worktree's
        // index and branch. Relative backlinks are based at the admin dir.
        let registration = fs::read(admin.join("gitdir"))
            .with_context(|| format!("missing Git worktree registration at {admin:?}"))?;
        // Git trims trailing whitespace in the registration file.
        let marker = admin.join(native_path(registration.trim_ascii_end())?);
        ensure!(
            marker
                .parent()
                .context("invalid Git worktree registration")?
                .canonicalize()?
                == path.canonicalize()?
                && marker.file_name() == Some(MARKER.as_ref()),
            "Git worktree registration does not match {path:?}"
        );
    }
    Ok(())
}

pub fn remove(path: &Path) -> Result<()> {
    verify_checkout(path)?;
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
    let registry = path.join(git_path(&output.stdout)?);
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
