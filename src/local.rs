use crate::config::Config;
use crate::utils::{
    chdir, confirm, display_arg, expand_home, output_with_work_dir, run_with_work_dir,
};
use crate::vcs::{VCSBackend, detect_vcs_from_dir};
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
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

fn walk_repositories<'a>(
    roots: impl IntoIterator<Item = &'a Path>,
) -> Result<Vec<LocalRepository>> {
    let roots: BTreeSet<_> = roots
        .into_iter()
        .map(|root| {
            expand_home(root).with_context(|| format!("failed to expand {}", root.display()))
        })
        .collect::<Result<_>>()?;
    let mut result: Vec<LocalRepository> = Vec::new();
    let mut index: HashMap<PathBuf, usize> = HashMap::new();
    for root in roots {
        // Use the physical root for identity, but keep the configured spelling for output.
        let physical = match root.canonicalize() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            res => res.with_context(|| format!("failed to resolve {}", root.display()))?,
        };
        for repo in scan_dir(&root, &root)? {
            let key = physical.join(&repo.relpath);
            if let Some(&i) = index.get(&key) {
                if repo.relpath.components().count() < result[i].relpath.components().count() {
                    result[i] = repo;
                }
            } else {
                index.insert(key, result.len());
                result.push(repo);
            }
        }
    }
    // Keep the innermost root during deduplication. A checkout rooted at
    // itself has depth zero, but still needs a name for subsequent queries.
    for (physical, i) in index {
        let repo = &mut result[i];
        if repo.relpath.as_os_str().is_empty()
            && let Some(name) = repo.path.file_name().or_else(|| physical.file_name())
        {
            repo.relpath = PathBuf::from(name);
        }
    }
    Ok(result)
}

enum Query<'a> {
    Exact(Option<&'a str>),
    Fuzzy(&'a str),
}

fn each_repo(
    config: &Config<'_>,
    query: Query<'_>,
    f: impl FnOnce(&[&LocalRepository]) -> Result<()>,
) -> Result<()> {
    let repos = match config.profile {
        Some(profile) => walk_repositories([config.profile(profile)?.root.as_path()])?,
        None => walk_repositories(config.roots())?,
    };
    let matches = match query {
        Query::Exact(None) => repos.iter().collect(),
        Query::Exact(Some(query)) => repos
            .iter()
            .filter(|repo| !query.is_empty() && repo.relpath.ends_with(query))
            .collect(),
        Query::Fuzzy(query) => fuzzy_search(&repos, query),
    };
    f(&matches)
}

/// Runs `run` for each repository in parallel, logging each failure.
/// Returns an error if `run` failed for any repository.
fn run_parallel(
    repos: &[&LocalRepository],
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

pub fn list(config: &Config<'_>, exact: Option<&str>) -> Result<()> {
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

pub fn update(config: &Config<'_>, exact: Option<&str>) -> Result<()> {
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
                repo.backend.remove(&path)?;
                writeln!(io::stdout().lock(), "removed {path:?}")?;
            }
            writeln!(io::stdout().lock())?;
        }
        Ok(())
    })
}

pub fn each_exec(
    config: &Config<'_>,
    exact: Option<&str>,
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

fn fuzzy_search<'a>(entries: &'a [LocalRepository], query: &str) -> Vec<&'a LocalRepository> {
    if query.is_empty() {
        // Return the all entries.
        return entries.iter().collect();
    }

    /// Check if entries contain the query characters with correct order.
    fn is_fuzzily_matched(s: &str, query: &str) -> bool {
        let mut iter = s.chars();
        for q in query.chars() {
            loop {
                match iter.next() {
                    None => return false,
                    Some(c) if c == q => break,
                    Some(_) => {}
                }
            }
        }
        true
    }

    // Filter entries by the query.
    let mut filtered = entries
        .iter()
        .filter(|repo| is_fuzzily_matched(&repo.relpath.to_string_lossy(), query))
        .collect::<Vec<_>>();
    filtered.sort_by_cached_key(|entry| compute_score(&entry.relpath.to_string_lossy(), query));
    filtered
}

/// Computes the similarity. Lower is more similar.
fn compute_score(entry: &str, query: &str) -> u8 {
    let mut score = u8::MAX;

    if entry == query {
        score -= 100;
    }

    if entry.starts_with(query) {
        score -= 10;
    }

    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_score() {
        assert!(compute_score("abc", "abc") < compute_score("abcd", "abc"));
        assert!(compute_score("abcd", "abc") < compute_score("axbxc", "abc"));
        assert!(compute_score("abc", "a") < compute_score("abc", "b"));
    }

    #[test]
    fn test_fuzzy_search() {
        let backend = VCSBackend::GitBackend;
        let repos = vec![
            LocalRepository {
                path: "/path/to/repo1".into(),
                relpath: "repo1".into(),
                backend,
            },
            LocalRepository {
                path: "/path/to/foo/repo2".into(),
                relpath: "foo/repo1".into(),
                backend,
            },
            LocalRepository {
                path: "/path/to/bar/repo3".into(),
                relpath: "bar/repo3".into(),
                backend,
            },
        ];

        // Empty query returns all
        assert_eq!(fuzzy_search(&repos, "").len(), 3);

        // Exact match
        let results = fuzzy_search(&repos, "repo3");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].relpath, Path::new("bar/repo3"));

        // Fuzzy match
        let results = fuzzy_search(&repos, "r1");
        assert_eq!(results.len(), 2);

        // Correct order (relpath: "repo1" should be higher score than "foo/repo1")
        let results = fuzzy_search(&repos, "repo1");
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

        let repos = walk_repositories([outer.as_path(), hidden.as_path(), work.as_path()]).unwrap();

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
