use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::Path;
use std::{env, fs};
use toml::from_str;

#[derive(Debug, Clone)]
pub struct Config<'a> {
    pub repos: HashMap<String, RepositoryConfig>,
    pub look: bool,
    pub profile: Option<&'a str>,
    pub each_cmd: Option<&'a Vec<&'a str>>,
    pub dry_run: bool,
    pub hosts: HashMap<String, String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct RepositoryConfig {
    #[serde(default = "default_root")]
    pub root: String,
    #[serde(default)]
    pub hosts: Vec<String>,
}

fn default_root() -> String {
    // `~` is expanded when the root is used.
    env::var("RRC_ROOT")
        .ok()
        .filter(|root| !root.is_empty())
        .unwrap_or_else(|| "~/repos".to_owned())
}

impl Default for Config<'_> {
    fn default() -> Self {
        let mut repos = HashMap::new();
        let repo_config: RepositoryConfig = Default::default();
        repos.insert("default".to_owned(), repo_config);
        let profile = None;
        let look = false;
        let each_cmd = None;
        let dry_run = false;
        let hosts = HashMap::new();
        Self {
            repos,
            look,
            profile,
            each_cmd,
            dry_run,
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
    pub fn roots(&self) -> BTreeSet<&String> {
        let mut set = BTreeSet::new();
        for repo in self.repos.values() {
            set.insert(&repo.root);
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
        Err(e) if explicit.is_none() && e.kind() == ErrorKind::NotFound => return Ok(config),
        result => result.with_context(|| format!("failed to read config: {}", path.display()))?,
    };

    let repos: HashMap<String, RepositoryConfig> = from_str(&config_toml)
        .with_context(|| format!("failed to parse config: {}", path.display()))?;

    // Iterate in a stable (sorted) order so that a host listed in several
    // profiles always resolves to the same root.
    let mut names: Vec<&String> = repos.keys().collect();
    names.sort();
    for repo_conf in names.into_iter().map(|name| &repos[name]) {
        let root = &repo_conf.root;
        anyhow::ensure!(
            !root.is_empty(),
            "empty repository root in {}",
            path.display()
        );
        for host in &repo_conf.hosts {
            config
                .hosts
                .entry(host.to_ascii_lowercase())
                .or_insert_with(|| root.to_owned());
        }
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
            root: "/foo/bar".to_string(),
            hosts: vec!["github.com".to_string()],
        };
        config.repos.insert("test".to_string(), repo_config);

        let profile = config.profile("test").unwrap();
        assert_eq!(profile.root, "/foo/bar");

        assert!(config.profile("invalid").is_err());
    }

    #[test]
    fn test_config_roots() {
        let mut config = Config::default();
        config.repos.clear();
        config.repos.insert(
            "a".to_string(),
            RepositoryConfig {
                root: "/root1".to_string(),
                hosts: vec![],
            },
        );
        config.repos.insert(
            "b".to_string(),
            RepositoryConfig {
                root: "/root2".to_string(),
                hosts: vec![],
            },
        );
        config.repos.insert(
            "c".to_string(),
            RepositoryConfig {
                root: "/root1".to_string(),
                hosts: vec![],
            },
        );

        let roots = config.roots();
        assert_eq!(roots.len(), 2);
        assert!(roots.contains(&"/root1".to_string()));
        assert!(roots.contains(&"/root2".to_string()));
    }
}
