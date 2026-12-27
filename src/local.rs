use crate::config::Config;
use crate::utils::{
    chdir, confirm, display_arg, expand_home, output_with_work_dir, run_with_work_dir,
};
use crate::vcs::{VCSBackend, detect_vcs_from_dir};
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use std::collections::{BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

struct LocalRepository {
    path: PathBuf,
    relpath: PathBuf,
    backend: VCSBackend,
}

/// Recursively scans directories in parallel, pruning at the first repository.
fn scan_dir(root: &Path, dir: &Path) -> Result<Vec<LocalRepository>> {
    let entries = fs::read_dir(dir).with_context(|| format!("failed to scan {}", dir.display()))?;
    let mut subdirs: Vec<PathBuf> = vec![];
    for entry in entries {
        let entry = entry.with_context(|| format!("failed to read entry in {}", dir.display()))?;
        let name = entry.file_name();
        if (name == ".git" || name == ".hg")
            && let Some(backend) = detect_vcs_from_dir(dir)
        {
            return Ok(vec![LocalRepository {
                path: dir.to_owned(),
                relpath: dir.strip_prefix(root)?.to_owned(),
                backend,
            }]);
        }
        // Symbolic links are not followed, and hidden directories are skipped.
        if !name.as_encoded_bytes().starts_with(b".") && entry.file_type()?.is_dir() {
            subdirs.push(entry.path());
        }
    }

    // Sort for a stable output order; `collect` keeps the order of `par_iter`.
    subdirs.sort_unstable();
    let children: Result<Vec<_>> = subdirs
        .par_iter()
        .map(|subdir| scan_dir(root, subdir))
        .collect();
    Ok(children?.into_iter().flatten().collect())
}

enum Query<'a> {
    Exact(Option<&'a OsStr>),
    Fuzzy(&'a str),
}

// Earlier variants take priority. Preserve scan order within each group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum MatchRank {
    Full,
    Suffix,
    Prefix,
    Subsequence,
}

impl Query<'_> {
    fn rank(&self, path: &Path) -> Option<MatchRank> {
        match self {
            Self::Exact(None) => Some(MatchRank::Full),
            Self::Exact(Some(query)) => {
                (!query.is_empty() && path.ends_with(query)).then_some(MatchRank::Suffix)
            }
            // Compare native path components before fuzzy text matching.
            // This handles trailing separators and distinguishes non-UTF-8
            // names from names containing the Unicode replacement character.
            Self::Fuzzy(query) if path == Path::new(query) => Some(MatchRank::Full),
            Self::Fuzzy(query) if path.ends_with(query) => Some(MatchRank::Suffix),
            Self::Fuzzy(query) => {
                let text = path.to_string_lossy();
                if text.starts_with(query) {
                    return Some(MatchRank::Prefix);
                }
                let mut chars = text.chars();
                query
                    .chars()
                    .all(|q| chars.any(|c| c == q))
                    .then_some(MatchRank::Subsequence)
            }
        }
    }
}

fn walk_repositories<'a>(
    roots: impl IntoIterator<Item = &'a Path>,
    query: Query<'_>,
) -> Result<Vec<LocalRepository>> {
    let roots: BTreeSet<_> = roots
        .into_iter()
        .map(|root| {
            expand_home(root).with_context(|| format!("failed to expand {}", root.display()))
        })
        .collect::<Result<_>>()?;
    let mut result: Vec<(MatchRank, usize, LocalRepository)> = Vec::new();
    let mut index: HashMap<PathBuf, usize> = HashMap::new();
    for root in roots {
        // Use the physical root for identity, but keep the configured spelling for output.
        let physical = match root.canonicalize() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            res => res.with_context(|| format!("failed to resolve {}", root.display()))?,
        };
        for mut repo in scan_dir(&root, &root)? {
            let key = physical.join(&repo.relpath);
            let depth = repo.relpath.components().count();
            if depth == 0
                && let Some(name) = repo.path.file_name().or_else(|| physical.file_name())
            {
                repo.relpath = PathBuf::from(name);
            }
            // A checkout can have several profile-relative names. Match
            // before deduplication, preferring the innermost root on ties.
            let Some(rank) = query.rank(&repo.relpath) else {
                continue;
            };
            if let Some(&i) = index.get(&key) {
                let (old_rank, old_depth, _) = &result[i];
                if (rank, depth) < (*old_rank, *old_depth) {
                    result[i] = (rank, depth, repo);
                }
            } else {
                index.insert(key, result.len());
                result.push((rank, depth, repo));
            }
        }
    }
    if matches!(query, Query::Fuzzy(_)) {
        result.sort_by_key(|(rank, _, _)| *rank);
    }
    Ok(result.into_iter().map(|(_, _, repo)| repo).collect())
}

fn each_repo(
    config: &Config<'_>,
    query: Query<'_>,
    f: impl FnOnce(&[LocalRepository]) -> Result<()>,
) -> Result<()> {
    let repos = match config.profile {
        Some(profile) => walk_repositories([config.profile(profile)?.root.as_path()], query)?,
        None => walk_repositories(config.roots(), query)?,
    };
    f(&repos)
}

/// Runs `run` for each repository in parallel, logging each failure.
/// Returns an error if `run` failed for any repository.
fn run_parallel(
    repos: &[LocalRepository],
    label: &str,
    run: impl Fn(&LocalRepository) -> Result<()> + Sync,
) -> Result<()> {
    let failures = AtomicUsize::new(0);
    repos.par_iter().for_each(|repo| {
        if let Err(e) = run(repo) {
            failures.fetch_add(1, Ordering::Relaxed);
            let _ = writeln!(
                io::stderr().lock(),
                "failed to {label} {}: {e:#}",
                display_arg(repo.path.as_os_str())
            );
        }
    });

    let failures = failures.into_inner();
    if failures > 0 {
        bail!(
            "{label} failed in {failures} of {} repositories",
            repos.len()
        );
    }
    Ok(())
}

/// Runs the update command of `repo` and prints its output as one block, so
/// that the outputs of updates running in parallel do not interleave.
fn update_repository(repo: &LocalRepository) -> Result<()> {
    let output = output_with_work_dir(repo.backend.update_command(&repo.path)?, &repo.path);

    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    writeln!(stdout, "update {}", display_arg(repo.path.as_os_str()))?;
    let output = output?;
    stdout.write_all(&output.stdout)?;
    stdout.flush()?;
    stderr.write_all(&output.stderr)?;
    if !output.status.success() {
        bail!("{}", output.status);
    }
    Ok(())
}

pub fn list(config: &Config<'_>, exact: Option<&OsStr>) -> Result<()> {
    each_repo(config, Query::Exact(exact), |repos| {
        let mut stdout = io::BufWriter::new(io::stdout().lock());
        for repo in repos {
            stdout.write_all(repo.path.as_os_str().as_encoded_bytes())?;
            stdout.write_all(b"\n")?;
        }
        stdout.flush()?;
        Ok(())
    })
}

pub fn update(config: &Config<'_>, exact: Option<&OsStr>) -> Result<()> {
    each_repo(config, Query::Exact(exact), |repos| {
        run_parallel(repos, "update", update_repository)
    })
}

pub fn look(config: &Config<'_>, query: &str) -> Result<()> {
    each_repo(config, Query::Fuzzy(query), |repos| match repos.first() {
        Some(repo) => chdir(&repo.path),
        None => bail!("{query} not found"),
    })
}

pub fn remove(config: &Config<'_>, query: &str) -> Result<()> {
    each_repo(config, Query::Fuzzy(query), |repos| {
        if repos.is_empty() {
            bail!("{query} not found");
        }
        for repo in repos {
            // Do not pass a trailing slash or a final "."/".." to recursive deletion.
            let mut path: PathBuf = repo.path.components().collect();
            if path.file_name().is_none() {
                path = path.canonicalize()?;
            }
            writeln!(io::stdout().lock(), "{path:?}")?;
            if confirm("do you want to remove this? [y/N]", false)? {
                repo.backend.remove(&path, config.roots())?;
                writeln!(io::stdout().lock(), "removed {path:?}")?;
            }
            writeln!(io::stdout().lock())?;
        }
        Ok(())
    })
}

pub fn each_exec(
    config: &Config<'_>,
    exact: Option<&OsStr>,
    cmd: &[OsString],
    dry_run: bool,
) -> Result<()> {
    each_repo(config, Query::Exact(exact), |repos| {
        if dry_run {
            for repo in repos {
                writeln!(
                    io::stdout().lock(),
                    "{} : dry-run {:?} ",
                    display_arg(repo.path.as_os_str()),
                    cmd
                )?;
            }
            Ok(())
        } else {
            // Standard streams are inherited, so that the output is shown live
            // and interactive commands keep working.
            run_parallel(repos, "exec", |repo| {
                writeln!(
                    io::stdout().lock(),
                    "{} : exec {:?} ",
                    display_arg(repo.path.as_os_str()),
                    cmd
                )?;
                run_with_work_dir(cmd, &repo.path)
            })
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_match_ranks() {
        let rank = |name: &str| Query::Fuzzy("abc").rank(Path::new(name));
        assert_eq!(rank("abc"), Some(MatchRank::Full));
        assert_eq!(rank("host/abc"), Some(MatchRank::Suffix));
        assert_eq!(rank("abcd"), Some(MatchRank::Prefix));
        assert_eq!(rank("axbxc"), Some(MatchRank::Subsequence));
        assert_eq!(rank("acb"), None);
    }

    #[test]
    fn test_fuzzy_search() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in ["repo1", "foo/repo1", "bar/repo3"] {
            fs::create_dir_all(root.join(name).join(".git")).unwrap();
        }
        let search = |q| walk_repositories([root], Query::Fuzzy(q)).unwrap();
        assert_eq!(search("").len(), 3);
        let results = search("repo3");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].relpath, Path::new("bar/repo3"));
        assert_eq!(search("r1").len(), 2);
        let results = search("repo1");
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].relpath, Path::new("repo1"));
    }

    #[test]
    fn test_walk_repository() {
        use std::fs::create_dir_all;
        let temp_dir = tempfile::tempdir().unwrap();
        let root = temp_dir.path();

        let repo1 = root.join("repo1");
        create_dir_all(repo1.join(".git")).unwrap();

        let sub = root.join("sub");
        let repo2 = sub.join("repo2");
        create_dir_all(repo2.join(".git")).unwrap();

        let repos = scan_dir(root, root).unwrap();

        assert_eq!(repos.len(), 2);
        let paths: Vec<PathBuf> = repos.iter().map(|r| r.relpath.clone()).collect();
        assert!(paths.contains(&"repo1".into()));
        assert!(paths.contains(&"sub/repo2".into()));
    }

    #[test]
    fn test_walk_repository_prunes_nested_repositories() {
        use std::fs::create_dir_all;
        let temp_dir = tempfile::tempdir().unwrap();
        let root = temp_dir.path();

        create_dir_all(root.join("repo1/.git")).unwrap();
        create_dir_all(root.join("repo1/nested/.git")).unwrap();
        create_dir_all(root.join("outside/repo2/.git")).unwrap();

        let repos = scan_dir(root, root).unwrap();

        let paths: Vec<PathBuf> = repos.iter().map(|r| r.relpath.clone()).collect();
        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&"repo1".into()));
        assert!(paths.contains(&"outside/repo2".into()));
        assert!(!paths.contains(&"repo1/nested".into()));
    }

    #[test]
    fn test_walk_repositories_nested_roots() {
        use std::fs::create_dir_all;
        let temp_dir = tempfile::tempdir().unwrap();
        let outer = temp_dir.path().join("src");
        let hidden = outer.join(".private");
        let work = outer.join("work");
        create_dir_all(outer.join("a/.git")).unwrap();
        create_dir_all(hidden.join("secret/.git")).unwrap();
        create_dir_all(work.join("proj/.git")).unwrap();

        let repos = walk_repositories(
            [outer.as_path(), hidden.as_path(), work.as_path()],
            Query::Exact(None),
        )
        .unwrap();

        let mut relpaths: Vec<&str> = repos.iter().map(|r| r.relpath.to_str().unwrap()).collect();
        relpaths.sort_unstable();
        // A hidden root is scanned, and a repository under nested roots is
        // listed once, relative to the innermost root.
        assert_eq!(relpaths, ["a", "proj", "secret"]);
    }

    #[test]
    fn test_walk_repository_skips_hidden_directories() {
        use std::fs::create_dir_all;
        let temp_dir = tempfile::tempdir().unwrap();
        let root = temp_dir.path();

        create_dir_all(root.join(".cache/repo_hidden/.git")).unwrap();
        create_dir_all(root.join("visible/repo1/.git")).unwrap();
        create_dir_all(root.join("visible/.tmp/repo_hidden2/.git")).unwrap();

        let repos = scan_dir(root, root).unwrap();

        let paths: Vec<PathBuf> = repos.iter().map(|r| r.relpath.clone()).collect();
        assert_eq!(paths.len(), 1);
        assert!(paths.contains(&"visible/repo1".into()));
        assert!(!paths.contains(&".cache/repo_hidden".into()));
        assert!(!paths.contains(&"visible/.tmp/repo_hidden2".into()));
    }
}
