use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::{env, fs};
use toml::from_str;

#[derive(Debug, Clone)]
pub struct Config<'a> {
    pub repos: HashMap<String, RepositoryConfig>,
    pub look: bool,
    pub profile: Option<&'a str>,
    pub hosts: HashMap<String, PathBuf>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct RepositoryConfig {
    #[serde(default = "default_root")]
    pub root: PathBuf,
    #[serde(default)]
    pub hosts: Vec<String>,
}

fn default_root() -> PathBuf {
    env::var_os("RRC_ROOT")
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("~/repos"))
}

impl Default for Config<'_> {
    fn default() -> Self {
        let mut repos = HashMap::new();
        let repo_config: RepositoryConfig = Default::default();
        repos.insert("default".to_owned(), repo_config);
        let profile = None;
        let look = false;
        let hosts = HashMap::new();
        Self {
            repos,
            look,
            profile,
            hosts,
        }
    }
}

impl Default for RepositoryConfig {
    fn default() -> Self {
        let root = default_root();
        let hosts = vec![];
        Self { root, hosts }
    }
}

impl Config<'_> {
    pub fn roots(&self) -> BTreeSet<&Path> {
        let mut set = BTreeSet::new();
        for repo in self.repos.values() {
            set.insert(repo.root.as_path());
        }
        set
    }

    pub fn profile(&self, name: &str) -> Result<&RepositoryConfig> {
        if let Some(config) = self.repos.get(name) {
            Ok(config)
        } else {
            Err(anyhow::format_err!("profile '{name}' not found"))
        }
    }
}

pub fn parse_config<'a>(explicit: Option<&Path>) -> Result<Config<'a>> {
    let mut config: Config = Default::default();
    let path = explicit
        .map(Path::to_owned)
        .unwrap_or_else(|| env::home_dir().unwrap_or_default().join("rrc.toml"));
    let config_toml = match fs::read_to_string(&path) {
        // Reading a dangling symlink also returns NotFound. Only a truly
        // absent implicit config should enable the default repository root.
        Err(e)
            if explicit.is_none()
                && e.kind() == ErrorKind::NotFound
                && fs::symlink_metadata(&path)
                    .is_err_and(|err| err.kind() == ErrorKind::NotFound) =>
        {
            return Ok(config);
        }
        result => result.with_context(|| format!("failed to read config: {}", path.display()))?,
    };

    // Require a table per profile. Serde can otherwise deserialize arrays
    // as positional struct fields, interpreting e.g. hosts = ["host"] as a root.
    // Sorted profiles also keep duplicate host routing deterministic.
    let profiles: BTreeMap<String, toml::Table> = from_str(&config_toml)
        .with_context(|| format!("failed to parse config: {}", path.display()))?;
    let mut repos = HashMap::new();
    for (name, table) in profiles {
        let repo_conf = RepositoryConfig::deserialize(table)
            .with_context(|| format!("invalid profile {name:?} in {}", path.display()))?;
        let root = &repo_conf.root;
        anyhow::ensure!(
            !root.as_os_str().is_empty(),
            "empty repository root in {}",
            path.display()
        );
        for host in &repo_conf.hosts {
            config
                .hosts
                .entry(host.to_ascii_lowercase())
                .or_insert_with(|| root.to_owned());
        }
        repos.insert(name, repo_conf);
    }
    config.repos = repos;

    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_profile() {
        let mut config = Config::default();
        let repo_config = RepositoryConfig {
            root: "/foo/bar".into(),
            hosts: vec!["github.com".to_string()],
        };
        config.repos.insert("test".to_string(), repo_config);

        let profile = config.profile("test").unwrap();
        assert_eq!(profile.root, Path::new("/foo/bar"));

        assert!(config.profile("invalid").is_err());
    }

    #[test]
    fn test_config_roots() {
        let mut config = Config::default();
        config.repos.clear();
        config.repos.insert(
            "a".to_string(),
            RepositoryConfig {
                root: "/root1".into(),
                hosts: vec![],
            },
        );
        config.repos.insert(
            "b".to_string(),
            RepositoryConfig {
                root: "/root2".into(),
                hosts: vec![],
            },
        );
        config.repos.insert(
            "c".to_string(),
            RepositoryConfig {
                root: "/root1".into(),
                hosts: vec![],
            },
        );

        let roots = config.roots();
        assert_eq!(roots.len(), 2);
        assert!(roots.contains(Path::new("/root1")));
        assert!(roots.contains(Path::new("/root2")));
    }
}
