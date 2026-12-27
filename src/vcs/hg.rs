use super::VCSBackend;
use crate::utils::run_silently;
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

pub fn verify_checkout(path: &Path) -> Result<()> {
    let hg = path.join(MARKER);
    // Mercurial also recognizes an empty .hg directory as a legacy repo.
    // Require evidence of a modern repository or an actual legacy changelog.
    ensure!(
        hg.join("requires").is_file() || hg.join("00changelog.i").is_file(),
        "cannot verify Mercurial metadata at {hg:?}"
    );
    Ok(())
}

pub(super) fn check_dependency(hg: &Path, source: &Path) -> Result<()> {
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
