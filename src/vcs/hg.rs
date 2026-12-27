use super::VCSBackend;
use crate::utils::{expand_home, run_silently};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

pub const MARKER: &str = ".hg";
pub const CLONE_CMD: &[&str] = &["hg", "clone"];
pub const UPDATE_CMD: &[&str] = &["hg", "pull", "--update"];

pub fn from_str(url: &str) -> Result<VCSBackend> {
    if run_silently(&["hg", "identify", "--", url])? {
        Ok(VCSBackend::MercurialBackend)
    } else {
        bail!("not a hg repository")
    }
}

/// Mercurial shares record the store in the borrowing checkout only.
/// A profile filter limits deletion candidates, not the search for dependents.
pub fn check_removal<'a>(path: &Path, roots: impl IntoIterator<Item = &'a Path>) -> Result<()> {
    let source = path.canonicalize()?;
    let hg = source.join(MARKER);
    // Mercurial also recognizes an empty .hg directory as a legacy repo.
    // Require evidence of a modern repository or an actual legacy changelog.
    ensure!(
        hg.join("requires").is_file() || hg.join("00changelog.i").is_file(),
        "cannot verify Mercurial metadata at {hg:?}"
    );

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
        if dir.starts_with(&source) {
            continue;
        }
        for entry in fs::read_dir(&dir).with_context(|| format!("failed to inspect {dir:?}"))? {
            let entry = entry?;
            let name = entry.file_name();
            let kind = entry.file_type()?;
            if name.eq_ignore_ascii_case(MARKER) && (kind.is_dir() || kind.is_symlink()) {
                check_dependency(&entry.path(), &source)?;
            } else if kind.is_dir() && !name.eq_ignore_ascii_case(super::git::MARKER) {
                pending.push(entry.path());
            }
        }
    }
    Ok(())
}

fn check_dependency(hg: &Path, source: &Path) -> Result<()> {
    let marker = match hg.canonicalize() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result.with_context(|| format!("failed to resolve {hg:?}"))?,
    };
    if !marker.is_dir() {
        return Ok(());
    }
    ensure!(
        !marker.starts_with(source),
        "cannot remove {source:?}: used by {hg:?}"
    );
    let pointer = marker.join("sharedpath");
    match fs::symlink_metadata(&pointer) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => ensure!(result?.is_file(), "invalid Mercurial share at {pointer:?}"),
    }
    // Mercurial strips trailing LF bytes but preserves spaces in paths.
    let mut bytes = fs::read(&pointer).with_context(|| format!("failed to read {pointer:?}"))?;
    while bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    #[cfg(unix)]
    let target = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(&bytes)
    };
    #[cfg(not(unix))]
    let target = std::str::from_utf8(&bytes)?;
    let location = shared_location(hg, Path::new(target));
    let store = match location.canonicalize() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => {
            result.with_context(|| format!("failed to resolve Mercurial share at {pointer:?}"))?
        }
    };
    // A symlinked source .hg can live outside the checkout. Removing
    // the checkout would still take away the path used by its dependents.
    let owner = location
        .parent()
        .context("invalid Mercurial store path")?
        .canonicalize()?;
    ensure!(
        !location.starts_with(source) && !owner.starts_with(source) && !store.starts_with(source),
        "cannot remove {source:?}: Mercurial history is shared by {hg:?}"
    );
    Ok(())
}

// Mercurial normalizes relative shares before resolving links. In particular,
// ".." from a symlinked .hg means the working copy, not the link target's parent.
fn shared_location(hg: &Path, target: &Path) -> PathBuf {
    if target.is_absolute() {
        return target.to_owned();
    }
    let mut path = hg.to_owned();
    for component in target.components() {
        match component {
            Component::ParentDir => {
                path.pop();
            }
            Component::CurDir => {}
            other => path.push(other),
        }
    }
    path
}
