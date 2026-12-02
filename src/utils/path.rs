use std::path::{Path, PathBuf};

pub fn expand_home(path: &Path) -> Option<PathBuf> {
    match path.strip_prefix("~") {
        Ok(rest) => std::env::home_dir().map(|home| home.join(rest)),
        Err(_) => Some(path.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_expand_home() {
        // No expansion
        assert_eq!(
            expand_home(Path::new("/foo/bar")).unwrap(),
            Path::new("/foo/bar")
        );

        // ~ expansion
        let home = std::env::home_dir().unwrap();
        assert_eq!(expand_home(Path::new("~")).unwrap(), home);

        // ~/path expansion
        assert_eq!(expand_home(Path::new("~/foo")).unwrap(), home.join("foo"));
    }
}
