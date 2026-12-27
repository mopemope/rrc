use crate::config::Config;
use crate::utils::{chdir, expand_home};
use crate::vcs::{VCSBackend, check_clone_parent, detect_vcs, detect_vcs_from_dir, is_vcs_marker};
use anyhow::{Context, Result, bail, ensure};
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::{fs, io};
use url::Url;

/// A remote repository and its path relative to the host directory.
#[derive(Debug)]
struct Remote {
    /// The url passed to the VCS.
    url: String,
    host: String,
    /// The repository path below the host directory.
    path: String,
}

/// Parses scp-like syntax (`[user@]host:path`) the way git does: it is only
/// recognized when there is no slash before the first colon.
fn parse_scp_like(s: &str) -> Option<(&str, &str)> {
    let authority = s.split('/').next()?;
    let host_port = authority
        .split_once('@')
        .filter(|(user, _)| !user.contains(':'))
        .map_or(s, |(user, _)| &s[user.len() + 1..]);
    let (host, path) = if host_port.starts_with('[') {
        let end = host_port.find(']')? + 1;
        (&host_port[..end], host_port[end..].strip_prefix(':')?)
    } else {
        host_port.split_once(':')?
    };
    if host.contains('/') || host.is_empty() || path.is_empty() {
        return None;
    }
    Some((host, path))
}

/// Normalizes a repository path: trims slashes and a single trailing `.git`.
fn repo_path(raw_url: &str, path: &str) -> Result<String> {
    let path = path.trim_matches('/');
    // A standalone .git names its parent repository's metadata, not a suffix.
    if path.ends_with("/.git") {
        bail!("invalid repository path in {raw_url}");
    }
    let path = path.strip_suffix(".git").unwrap_or(path);
    let valid = !path.is_empty()
        && !path.contains('\\')
        && !path
            .split('/')
            .any(|part| part == "." || is_vcs_marker(part.as_ref()))
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
    if !valid {
        bail!("invalid repository path in {raw_url}");
    }
    Ok(path.to_owned())
}

/// Splits `raw_url` into the url passed to the VCS, its host and repository path.
fn split_url(raw_url: &str) -> Result<(String, String, String)> {
    let parse_url = |url: String| -> Result<(String, String, String)> {
        // Url removes dot segments before exposing path(), while the VCS
        // receives the original spelling. Reject ambiguous paths before lookup.
        let address = url.split(['?', '#']).next().unwrap_or_default();
        if address.contains('\\')
            || address.trim_end_matches(' ').split('/').any(|part| {
                matches!(
                    part.to_ascii_lowercase().as_str(),
                    "." | ".." | "%2e" | ".%2e" | "%2e." | "%2e%2e"
                )
            })
        {
            bail!("invalid repository path in {raw_url}");
        }
        let parsed = Url::parse(&url).with_context(|| format!("invalid url {raw_url}"))?;
        let host = parsed
            .host_str()
            .with_context(|| format!("unrecognized import path {raw_url}"))?
            .to_owned();
        let path = repo_path(raw_url, parsed.path())?;
        Ok((url, host, path))
    };

    if raw_url.contains("://") {
        parse_url(raw_url.to_owned())
    } else if let Some((host, path)) = parse_scp_like(raw_url) {
        // Host names are case-insensitive; normalize like `Url` does.
        Ok((
            raw_url.to_owned(),
            host.to_ascii_lowercase(),
            repo_path(raw_url, path)?,
        ))
    } else if raw_url.trim_matches('/').split('/').count() == 2 {
        // `user/repo` is a shorthand for GitHub.
        parse_url(format!("https://github.com/{raw_url}"))
    } else {
        parse_url(format!("https://{raw_url}"))
    }
}

impl Remote {
    fn parse(raw_url: &str) -> Result<Self> {
        let (url, host, path) = split_url(raw_url)?;
        if is_vcs_marker(host.as_ref())
            || Path::new(&host).file_name() != Some(host.as_ref())
            || host.contains('\\')
            || raw_url.starts_with('-')
            || url.contains(char::is_control)
            || path.starts_with(':')
        {
            bail!("invalid repository address: {raw_url}");
        }
        Ok(Self { url, host, path })
    }

    fn checked_path(&self, root: &Path, host: &OsStr) -> Result<PathBuf> {
        let path = root.join(host).join(&self.path);
        let mut ancestor = root.to_owned();
        for part in path.strip_prefix(root)? {
            ancestor.push(part);
            match fs::symlink_metadata(&ancestor) {
                Ok(meta) if meta.is_symlink() => {
                    let target = ancestor
                        .canonicalize()
                        .with_context(|| format!("failed to resolve {}", ancestor.display()))?;
                    if !target.starts_with(root.canonicalize()?) {
                        bail!(
                            "repository path leaves the configured root at {}",
                            ancestor.display()
                        );
                    }
                }
                // A file blocks this candidate, but a legacy host spelling
                // or another configured root can still contain the checkout.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    break;
                }
                Ok(_) => {}
                Err(e) => {
                    return Err(e)
                        .with_context(|| format!("failed to inspect {}", ancestor.display()));
                }
            }
        }
        Ok(path)
    }

    /// Before host normalization, SSH URLs could leave a mixed-case directory
    /// on a case-sensitive filesystem. Check for an actual clone before reuse.
    fn locate(&self, root: &Path) -> Result<(PathBuf, Option<VCSBackend>)> {
        let normalized = self.host.to_ascii_lowercase();
        if self.host != normalized && root.join(&self.host).join(&self.path).is_dir() {
            // An existing clone at the original SSH spelling takes precedence:
            // older releases could manage both spellings as separate worktrees.
            let original = self.checked_path(root, self.host.as_ref())?;
            if let Some(vcs) = detect_vcs_from_dir(&original) {
                return Ok((original, Some(vcs)));
            }
        }
        let host = OsStr::new(&normalized);
        let path = self.checked_path(root, host)?;
        if let Some(vcs) = detect_vcs_from_dir(&path) {
            return Ok((path, Some(vcs)));
        }
        let entries = match fs::read_dir(root) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::NotADirectory
                        | io::ErrorKind::PermissionDenied
                ) =>
            {
                return Ok((path, None));
            }
            result => result.with_context(|| format!("failed to read {}", root.display()))?,
        };
        let mut found: Option<(PathBuf, VCSBackend)> = None;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            if name != host
                && name.eq_ignore_ascii_case(host)
                && entry.path().join(&self.path).is_dir()
            {
                let candidate = self.checked_path(root, &name)?;
                if let Some(vcs) = detect_vcs_from_dir(&candidate) {
                    if let Some((other, _)) = &found {
                        ensure!(
                            other.canonicalize()? == candidate.canonicalize()?,
                            "ambiguous host directories for {} under {}",
                            self.host,
                            root.display()
                        );
                    } else {
                        found = Some((candidate, vcs));
                    }
                }
            }
        }
        Ok(match found {
            Some((path, vcs)) => (path, Some(vcs)),
            None => (path, None),
        })
    }
}

/// Local discovery stops at the first checkout. Check physical ancestors
/// before creating any directories, including when an alias skips a checkout root.
fn check_clone_destination(root: &Path, path: &Path) -> Result<()> {
    let mut existing = path;
    let physical = loop {
        match existing.canonicalize() {
            Ok(dir) => break dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if existing == root {
                    // Creating "missing/.." could make this path resolve to
                    // a checkout we cannot see yet. Allow resolved parents.
                    if let Some(parent) = root.ancestors().find(|p| p.ends_with("..")) {
                        parent
                            .canonicalize()
                            .with_context(|| format!("unresolved parent in clone root {root:?}"))?;
                    }
                    return Ok(());
                }
                existing = existing
                    .parent()
                    .context("missing clone destination parent")?;
            }
            Err(e) => return Err(e).with_context(|| format!("failed to resolve {existing:?}")),
        }
    };
    let root = root.canonicalize()?;
    let relative = physical
        .strip_prefix(&root)
        .context("clone destination leaves the configured root")?;
    ensure!(
        !relative.iter().any(is_vcs_marker),
        "cannot clone into VCS metadata at {physical:?}"
    );
    for dir in physical.ancestors() {
        check_clone_parent(dir)?;
        if dir == root {
            break;
        }
    }
    Ok(())
}

/// Reuse the clone at the configured destination first. An unscoped update
/// also searches other configured roots for a clone made before a routing change.
pub fn get(config: &Config<'_>, raw_url: &str, update: bool) -> Result<()> {
    let remote = Remote::parse(raw_url)?;
    let host = remote.host.to_ascii_lowercase();
    let profile = match config.profile {
        Some(name) => Some(config.profile(name)?),
        None => config.repos.get("default"),
    };
    let preferred = config
        .hosts
        .get(&host)
        .map(PathBuf::as_path)
        .or_else(|| profile.map(|p| p.root.as_path()));
    let mut roots = preferred.into_iter().collect::<Vec<_>>();
    if update {
        match config.profile {
            None => roots.extend(config.roots().into_iter().filter(|r| Some(*r) != preferred)),
            Some(_) => roots.extend(
                profile
                    .map(|p| p.root.as_path())
                    .filter(|r| Some(*r) != preferred),
            ),
        }
    }

    let mut destination = None;
    let mut existing: Option<(VCSBackend, PathBuf)> = None;
    for root in roots {
        let expanded = expand_home(root).context("failed to expand home")?;
        let (path, vcs) = remote.locate(&expanded)?;
        if let Some(vcs) = vcs {
            // The preferred root is first and authoritative. Other roots
            // have equal priority, even when their paths sort differently.
            if let Some((_, other)) = &existing {
                ensure!(
                    other.canonicalize()? == path.canonicalize()?,
                    "multiple checkouts at {other:?} and {path:?}; select a profile with --profile"
                );
            } else {
                existing = Some((vcs, path));
            }
            if Some(root) == preferred {
                break;
            }
            continue;
        }
        if Some(root) == preferred {
            destination = Some((expanded, path));
        }
    }

    let path = match existing {
        Some((vcs, path)) => {
            if update {
                writeln!(io::stdout().lock(), "update {}", path.display())?;
                vcs.update(&path)?;
            } else {
                writeln!(io::stdout().lock(), "exists {}", path.display())?;
            }
            path
        }
        None => {
            let (root, path) = destination
                .context("no default profile or matching host; select a profile with --profile")?;
            // Defer a blocked destination until all eligible roots have been
            // searched, but report it before probing the remote.
            match fs::metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                result => {
                    let meta =
                        result.with_context(|| format!("failed to inspect {}", path.display()))?;
                    ensure!(meta.is_dir(), "not a directory: {}", path.display());
                }
            }
            check_clone_destination(&root, &path)?;
            let vcs = detect_vcs(&remote.url, &host)?;
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("failed to create {}", parent.display()))?;
            }
            writeln!(
                io::stdout().lock(),
                "clone {} -> {}",
                remote.url,
                path.display()
            )?;
            vcs.clone_repository(&remote.url, &path)?;
            path
        }
    };
    if config.look {
        chdir(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_scp_like() {
        assert_eq!(
            parse_scp_like("git@github.com:mopemope/rrc.git"),
            Some(("github.com", "mopemope/rrc.git"))
        );
        assert_eq!(
            parse_scp_like("github.com:mopemope/rrc"),
            Some(("github.com", "mopemope/rrc"))
        );
        assert_eq!(
            parse_scp_like("user@host:/path/to/repo"),
            Some(("host", "/path/to/repo"))
        );
        // A slash before the colon means a local path, as in git.
        assert_eq!(parse_scp_like("./foo:bar"), None);
        assert_eq!(parse_scp_like("mopemope/rrc"), None);
        assert_eq!(parse_scp_like(":path"), None);
        assert_eq!(parse_scp_like("host:"), None);
    }

    fn path_of(raw_url: &str) -> PathBuf {
        let remote = Remote::parse(raw_url).unwrap();
        let root = tempfile::tempdir().unwrap();
        let (path, _) = remote.locate(root.path()).unwrap();
        path.strip_prefix(root.path()).unwrap().to_owned()
    }

    #[test]
    fn test_parse_url() {
        // HTTPS URL
        let remote = Remote::parse("https://github.com/mopemope/rrc").unwrap();
        assert_eq!(remote.url, "https://github.com/mopemope/rrc");
        assert_eq!(remote.host, "github.com");
        assert_eq!(remote.path, "mopemope/rrc");

        // Git SCP-like URL
        let remote = Remote::parse("git@github.com:mopemope/rrc.git").unwrap();
        assert_eq!(remote.url, "git@github.com:mopemope/rrc.git");
        assert_eq!(remote.path, "mopemope/rrc");

        // The host is normalized to lower case, as for URLs.
        let remote = Remote::parse("git@GitHub.com:mopemope/rrc").unwrap();
        assert_eq!(remote.host, "github.com");
        assert_eq!(remote.path, "mopemope/rrc");

        // SCP-like URL without user
        let remote = Remote::parse("github.com:mopemope/rrc").unwrap();
        assert_eq!(remote.url, "github.com:mopemope/rrc");
        assert_eq!(remote.path, "mopemope/rrc");

        // Short GitHub URL
        let remote = Remote::parse("mopemope/rrc").unwrap();
        assert_eq!(remote.url, "https://github.com/mopemope/rrc");
        assert_eq!(remote.path, "mopemope/rrc");

        // Host and path without scheme
        let remote = Remote::parse("gitlab.com/a/b").unwrap();
        assert_eq!(remote.url, "https://gitlab.com/a/b");
        assert_eq!(remote.path, "a/b");

        // ssh:// URL
        assert_eq!(
            path_of("ssh://git@example.com:2222/a/b.git"),
            Path::new("example.com/a/b")
        );
    }

    #[test]
    fn test_parse_url_keeps_dots_in_name() {
        assert_eq!(
            path_of("https://github.com/socketio/socket.io"),
            Path::new("github.com/socketio/socket.io")
        );
        assert_eq!(
            path_of("git@github.com:socketio/socket.io.git"),
            Path::new("github.com/socketio/socket.io")
        );
        assert_eq!(
            path_of("https://github.com/a/b.git/"),
            Path::new("github.com/a/b")
        );
        assert_eq!(
            path_of("https://github.com/org/.github.git?ref=/../#/."),
            Path::new("github.com/org/.github")
        );
        // Only a single `.git` suffix is removed.
        assert_eq!(
            path_of("https://github.com/a/b.git.git"),
            Path::new("github.com/a/b.git")
        );
    }

    #[test]
    fn test_parse_url_rejects_invalid_paths() {
        for raw_url in [
            "https://github.com",
            "https://github.com/",
            "https://github.com/.git",
            "https://github.com/org/.git",
            "https://github.com/other/%2E%2e/org/repo",
            "github.com/other/.%2E/org/repo",
            r"https://github.com/org\repo",
            "host:../../etc",
            "host:./repo",
        ] {
            assert!(
                Remote::parse(raw_url).is_err(),
                "{raw_url} should be rejected"
            );
        }
    }

    #[test]
    fn host_lookup_ignores_similarly_named_files() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("Example.Invalid"), "host notes").unwrap();
        for url in [
            "https://example.invalid/team/project",
            "ssh://git@Example.Invalid/team/project",
        ] {
            let remote = Remote::parse(url).unwrap();
            let (path, vcs) = remote.locate(root.path()).unwrap();
            assert_eq!(path, root.path().join("example.invalid/team/project"));
            assert_eq!(vcs, None);
        }
    }

    #[test]
    fn test_normalize_ssh_hosts() {
        assert_eq!(
            path_of("ssh://user@GitLab.COM/team/project"),
            Path::new("gitlab.com/team/project")
        );
        assert_eq!(
            Remote::parse("git@[::1]:team/project.git").unwrap().host,
            "[::1]"
        );
    }
}
