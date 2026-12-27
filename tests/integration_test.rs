use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[test]
fn test_list_command() {
    let temp_dir = tempfile::tempdir().unwrap();
    let test_root = temp_dir.path().join("test_env");
    let test_root = test_root.to_str().unwrap();
    fs::create_dir_all(format!("{test_root}/repo1/.git")).unwrap();
    fs::create_dir_all(format!("{test_root}/category/repo2/.git")).unwrap();
    fs::create_dir_all(format!("{test_root}/not_a_repo")).unwrap();

    let config_path = temp_dir.path().join("integration_config.toml");
    fs::write(
        &config_path,
        format!(
            r#"
[default]
root = "{test_root}"
"#
        ),
    )
    .unwrap();

    let status = Command::new(env!("CARGO_BIN_EXE_rrc"))
        .arg("-c")
        .arg(&config_path)
        .arg("list")
        .output()
        .expect("Failed to execute command");

    assert!(status.status.success());
    let output = String::from_utf8(status.stdout).unwrap();

    assert!(output.contains(&format!("{test_root}/repo1")));
    assert!(output.contains(&format!("{test_root}/category/repo2")));
    assert!(!output.contains("not_a_repo")); // Should not list non-repos
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

/// A temporary root with a config file pointing to `<tmp>/root`.
struct Env {
    _temp: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    config: PathBuf,
}

impl Env {
    fn new() -> Env {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().to_path_buf();
        let root = base.join("root");
        fs::create_dir_all(&root).unwrap();
        let config = base.join("config.toml");
        fs::write(
            &config,
            format!("[default]\nroot = {:?}\n", root.to_str().unwrap()),
        )
        .unwrap();
        Env {
            _temp: temp,
            base,
            root,
            config,
        }
    }

    /// Creates a bare upstream with one commit and clones it to `<root>/<relpath>`.
    fn clone_repo(&self, relpath: &str) -> PathBuf {
        let upstream = self.base.join("upstream").join(relpath);
        fs::create_dir_all(&upstream).unwrap();
        git(&upstream, &["init", "--bare", "-q"]);
        let work = self.base.join("work").join(relpath);
        fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "-q"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(
            &work,
            &[
                "push",
                "-q",
                upstream.to_str().unwrap(),
                "HEAD:refs/heads/main",
            ],
        );
        git(&upstream, &["symbolic-ref", "HEAD", "refs/heads/main"]);

        let dest = self.root.join(relpath);
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        git(
            &self.base,
            &[
                "clone",
                "-q",
                upstream.to_str().unwrap(),
                dest.to_str().unwrap(),
            ],
        );
        dest
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rrc"));
        command
            .arg("-c")
            .arg(&self.config)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null());
        command
    }

    fn rrc(&self, args: &[&str]) -> Output {
        self.command(args)
            .output()
            .expect("Failed to execute command")
    }

    fn confirm_removal(&self, query: &str) -> Output {
        self.confirm_removal_args(&["remove", query])
    }

    fn confirm_removal_args(&self, args: &[&str]) -> Output {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"yes\n").unwrap();
        child.wait_with_output().unwrap()
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn test_update_succeeds_and_reports_failures() {
    let env = Env::new();
    let ok = env.clone_repo("example.invalid/user/ok");
    let ok_output = env.rrc(&["update"]);
    assert!(ok_output.status.success(), "{ok_output:?}");
    assert!(stdout(&ok_output).contains(&format!("update {}", ok.display())));

    // A repository without an upstream cannot be pulled.
    let broken = env.root.join("example.invalid/user/broken");
    fs::create_dir_all(&broken).unwrap();
    git(&broken, &["init", "-q"]);

    let output = env.rrc(&["update"]);
    assert!(!output.status.success(), "update must fail: {output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("update failed in 1 of 2 repositories"),
        "{stderr}"
    );
}

#[test]
fn test_each_reports_failures() {
    let env = Env::new();
    fs::create_dir_all(env.root.join("a/.git")).unwrap();
    fs::create_dir_all(env.root.join("b/.git")).unwrap();

    let output = env.rrc(&["each", "--", "sh", "-c", "echo hello-from-each"]);
    assert!(output.status.success(), "{output:?}");
    let out = stdout(&output);
    assert_eq!(out.lines().filter(|l| *l == "hello-from-each").count(), 2);

    let output = env.rrc(&["each", "-e", "a", "--", "false"]);
    assert!(!output.status.success(), "{output:?}");
}

#[test]
fn test_remove_without_input_keeps_repositories() {
    let env = Env::new();
    let repo = env.root.join("example.invalid/user/repo");
    fs::create_dir_all(repo.join(".git")).unwrap();

    let output = env.rrc(&["remove", "repo"]);
    assert!(output.status.success(), "{output:?}");
    assert!(repo.exists(), "closed stdin must not confirm removal");

    let output = env.rrc(&["remove", "no-such-repository"]);
    assert!(!output.status.success(), "{output:?}");
}

#[test]
fn test_get_existing_repository_is_skipped() {
    let env = Env::new();
    let repo = env.root.join("example.invalid/user/repo");
    fs::create_dir_all(repo.join(".git")).unwrap();

    // No network access happens: the clone exists locally.
    let output = env.rrc(&["get", "git@example.invalid:user/repo.git"]);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).contains(&format!("exists {}", repo.display())));
}

#[test]
fn test_get_update_uses_local_clone() {
    let env = Env::new();
    let repo = env.clone_repo("example.invalid/user/repo");

    let output = env.rrc(&["get", "-u", "https://example.invalid/user/repo"]);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).contains(&format!("update {}", repo.display())));
}

#[test]
fn exact_filter_matches_trailing_components_and_limits_execution() {
    let env = Env::new();
    let docs = env.clone_repo("host/team/docs");
    for path in ["host/team/docker-services", "host/other/docs"] {
        fs::create_dir_all(env.root.join(path).join(".git")).unwrap();
    }
    let list = env.rrc(&["list", "--exact", "docs"]);
    assert!(list.status.success(), "{list:?}");
    assert_eq!(stdout(&list).lines().count(), 2);
    assert!(!stdout(&list).contains("docker-services"));
    let update = env.rrc(&["update", "-e", "team/docs"]);
    assert!(update.status.success(), "{update:?}");
    assert_eq!(stdout(&update).matches("update ").count(), 1);
    let each = env.rrc(&["each", "-e", "team/docs", "--", "touch", "selected"]);
    assert!(each.status.success(), "{each:?}");
    assert!(docs.join("selected").exists());
    assert!(!env.root.join("host/other/docs/selected").exists());
    assert!(!env.root.join("host/team/docker-services/selected").exists());
    assert!(!env.rrc(&["remove", ""]).status.success());
}

#[test]
fn missing_explicit_config_errors_even_when_logging_is_off() {
    let env = Env::new();
    let missing = env.base.join("missing.toml");
    for from_env in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rrc"));
        if from_env {
            cmd.env("RRC_CONFIG", &missing);
        } else {
            cmd.arg("-c").arg(&missing);
        }
        let out = cmd
            .env("RUST_LOG", "off")
            .env("RRC_ROOT", &env.root)
            .arg("list")
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("missing.toml"));
    }
}

#[test]
fn get_uses_host_routing_without_default_profile_and_reuses_old_clones() {
    let env = Env::new();
    let routed = env.base.join("routed");
    fs::create_dir_all(routed.join("example.invalid/team/current/.git")).unwrap();
    let old = env.clone_repo("example.invalid/team/old");
    fs::write(
        &env.config,
        format!(
            "[work]\nroot = {routed:?}\nhosts = ['EXAMPLE.INVALID']\n[archive]\nroot = {:?}\n",
            env.root
        ),
    )
    .unwrap();

    let out = env.rrc(&["get", "ssh://git@Example.Invalid/team/current"]);
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).contains("exists "));
    let out = env.rrc(&["get", "-u", "https://example.invalid/team/old"]);
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).contains(&format!("update {}", old.display())));
    assert!(!routed.join("example.invalid/team/old").exists());
    let out = env.rrc(&["get", "-p", "typo", "https://example.invalid/team/current"]);
    assert!(!out.status.success(), "{out:?}");
}

#[test]
fn regular_marker_files_do_not_hide_real_repositories() {
    let env = Env::new();
    let repo = env.root.join("host/team/repo");
    fs::create_dir_all(repo.join(".hg")).unwrap();
    fs::write(env.root.join(".hg"), "ordinary file").unwrap();
    fs::write(env.root.join("host/.git"), "ordinary file").unwrap();
    let out = env.rrc(&["list"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out).trim(), repo.to_str().unwrap());
}

#[cfg(unix)]
#[test]
fn aliases_are_deduplicated_and_non_utf8_paths_are_preserved() {
    use std::ffi::OsStr;
    use std::os::unix::{ffi::OsStrExt, fs::symlink};

    let env = Env::new();
    let alias = env.base.join("z-alias");
    symlink(&env.root, &alias).unwrap();
    fs::write(
        &env.config,
        format!(
            "[default]\nroot = {:?}\n[other]\nroot = {alias:?}\n",
            env.root
        ),
    )
    .unwrap();
    let repo = env.root.join(OsStr::from_bytes(b"r\xff"));
    fs::create_dir_all(repo.join(".git")).unwrap();
    let out = env.rrc(&["list"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, [repo.as_os_str().as_bytes(), b"\n"].concat());
    let out = env.rrc(&["each", "--", "sh", "-c", "echo run >> count"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read_to_string(repo.join("count")).unwrap(), "run\n");

    let other = env.root.join("r�");
    fs::create_dir_all(other.join(".git")).unwrap();
    let preview = env.rrc(&["each", "--dry-run", "--", "true"]);
    assert!(preview.status.success(), "{preview:?}");
    assert!(stdout(&preview).contains(&format!("{repo:?} : dry-run")));
    assert!(stdout(&preview).contains(&format!("{} : dry-run", other.display())));
    let out = env.rrc(&["remove", "r�"]);
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).lines().any(|line| line == format!("{repo:?}")));
    assert!(
        stdout(&out)
            .lines()
            .any(|line| line == format!("{other:?}"))
    );
    assert!(repo.is_dir() && other.is_dir());
}

#[cfg(unix)]
#[test]
fn get_respects_root_boundary_and_reuses_legacy_ssh_directory() {
    use std::os::unix::fs::symlink;

    let env = Env::new();
    let legacy = env.root.join("Example.Invalid/team/repo");
    fs::create_dir_all(legacy.join(".git")).unwrap();
    for url in [
        "ssh://git@Example.Invalid/team/repo",
        "git@example.invalid:team/repo",
        "https://EXAMPLE.INVALID/team/repo",
    ] {
        let out = env.rrc(&["get", url]);
        assert!(out.status.success(), "{out:?}");
        assert!(stdout(&out).contains(legacy.to_str().unwrap()));
    }

    let normalized = env.root.join("example.invalid/team/repo");
    fs::create_dir_all(normalized.join(".git")).unwrap();
    for (url, expected) in [
        ("ssh://git@Example.Invalid/team/repo", &legacy),
        ("git@example.invalid:team/repo", &normalized),
    ] {
        let out = env.rrc(&["get", url]);
        assert!(out.status.success(), "{out:?}");
        assert!(stdout(&out).contains(expected.to_str().unwrap()));
    }
    let outside = env.base.join("outside");
    fs::create_dir_all(outside.join("team/repo/.git")).unwrap();
    symlink(&outside, env.root.join("linked.invalid")).unwrap();
    let out = env.rrc(&["get", "https://linked.invalid/team/repo"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("configured root"));
}

#[test]
fn invalid_root_reports_a_scan_error() {
    let env = Env::new();
    fs::write(&env.config, format!("[default]\nroot = {:?}\n", env.config)).unwrap();
    let out = env.rrc(&["list"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("failed to scan"));
}

#[test]
fn an_empty_config_keeps_the_repository_set_empty() {
    let env = Env::new();
    fs::write(&env.config, "# No managed profiles\n").unwrap();
    fs::create_dir_all(env.root.join("unmanaged/.git")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rrc"))
        .arg("-c")
        .arg(&env.config)
        .env("RRC_ROOT", &env.root)
        .args(["each", "--", "touch", "selected"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(!env.root.join("unmanaged/selected").exists());
}

#[cfg(unix)]
#[test]
fn root_home_expands_to_an_absolute_clone_directory() {
    let env = Env::new();
    let repo = env.root.join("example.invalid/team/project");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let root = env.root.strip_prefix("/").unwrap();
    fs::write(
        &env.config,
        format!("[default]\nroot = '~/{}'\n", root.display()),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rrc"))
        .current_dir(&env.base)
        .env("HOME", "/")
        .arg("-c")
        .arg(&env.config)
        .arg("list")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out).trim(), repo.to_str().unwrap());
}

#[test]
fn removing_git_worktrees_preserves_siblings_and_unregisters_the_selected_tree() {
    let env = Env::new();
    let main = env.clone_repo("main");
    let side = env.root.join("linked");
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "topic",
            side.to_str().unwrap(),
        ],
    );
    let out = env.confirm_removal("main");
    assert!(!out.status.success(), "{out:?}");
    git(&side, &["status", "--porcelain"]);

    git(&main, &["worktree", "lock", side.to_str().unwrap()]);
    assert!(!env.confirm_removal("linked").status.success());
    git(&main, &["worktree", "unlock", side.to_str().unwrap()]);
    fs::write(side.join("untracked"), "keep").unwrap();
    assert!(!env.confirm_removal("linked").status.success());
    assert_eq!(fs::read(side.join("untracked")).unwrap(), b"keep");
    fs::remove_file(side.join("untracked")).unwrap();

    let out = env.confirm_removal("linked");
    assert!(out.status.success() && !side.exists(), "{out:?}");
    // Without unregistering the worktree Git still considers topic checked out.
    git(&main, &["switch", "topic"]);
    let out = env.confirm_removal("main");
    assert!(out.status.success() && !main.exists(), "{out:?}");
}

#[test]
fn commands_use_the_selected_git_checkout_even_when_called_from_another_repository() {
    let env = Env::new();
    let selected = env.clone_repo("selected");
    let caller = env.base.join("caller");
    fs::create_dir(&caller).unwrap();
    git(&caller, &["init", "-q"]);
    git(&caller, &["config", "rrctest.checkout", "caller"]);
    git(&selected, &["config", "rrctest.checkout", "selected"]);
    let run = |args: &[&str]| {
        env.command(args)
            .env("GIT_CONFIG", caller.join(".git/config"))
            .env("GIT_DIR", caller.join(".git"))
            .env("GIT_WORK_TREE", &caller)
            .env("GIT_INDEX_FILE", caller.join(".git/index"))
            .output()
            .unwrap()
    };
    let out = run(&["each", "--", "git", "rev-parse", "--show-toplevel"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out).lines().last(), selected.to_str());
    let out = run(&["each", "--", "git", "config", "--get", "rrctest.checkout"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out).lines().last(), Some("selected"));
    let out = run(&["update", "--exact", "selected"]);
    assert!(out.status.success(), "{out:?}");
}

#[cfg(unix)]
#[test]
fn native_environment_paths_are_used_for_local_and_remote_operations() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let env = Env::new();
    let root = env.base.join(OsStr::from_bytes(b"repos-\xff"));
    let repo = root.join("example.invalid/team/project");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::write(&env.config, "[default]\nhosts = ['example.invalid']\n").unwrap();
    let run = |args: &[&str]| {
        env.command(args)
            .env("RRC_ROOT", &root)
            .env("HOME", &env.base)
            .env("GIT_ALLOW_PROTOCOL", "file")
            .output()
            .unwrap()
    };
    let out = run(&["list"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, [repo.as_os_str().as_bytes(), b"\n"].concat());
    let out = run(&["get", "example.invalid:team/project.git"]);
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).starts_with("exists "));

    // Keep the shell's real executable name, including on multi-call systems.
    let bin = env.base.join(OsStr::from_bytes(b"bin-\xff"));
    std::os::unix::fs::symlink("/bin", &bin).unwrap();
    let shell = bin.join("sh");
    let input = env.base.join("input.sh");
    fs::write(&input, b"printf '%s\\n' \"$0\"\npwd -P\n").unwrap();
    let out = env
        .command(&["look", "project"])
        .env("RRC_ROOT", &root)
        .env("SHELL", &shell)
        .stdin(fs::File::open(input).unwrap())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        out.stdout,
        [
            shell.as_os_str().as_bytes(),
            b"\n",
            repo.canonicalize().unwrap().as_os_str().as_bytes(),
            b"\n",
        ]
        .concat()
    );
}

#[test]
fn a_closed_output_pipe_reports_failure_without_executing_the_command() {
    let env = Env::new();
    let repo = env.root.join("project");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = env
        .command(&["each", "--", "touch", "ran"])
        .env("RUST_LOG", "off")
        .stdout(writer)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(!repo.join("ran").exists());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("project") && !stderr.contains("panicked"),
        "{stderr}"
    );
}

#[test]
fn incomplete_worktree_registration_protects_the_shared_repository() {
    let env = Env::new();
    let main = env.clone_repo("main");
    let side = env.base.join("side");
    git(
        &main,
        &["worktree", "add", "--detach", side.to_str().unwrap()],
    );
    let pointer = main.join(".git/worktrees/side/gitdir");
    let saved = fs::read(&pointer).unwrap();
    fs::remove_file(&pointer).unwrap();

    let out = env.confirm_removal("main");
    assert!(!out.status.success(), "{out:?}");
    assert!(main.join(".git/objects").is_dir());
    fs::write(pointer, saved).unwrap();
    git(&side, &["status", "--porcelain"]);
}

#[test]
fn a_checkout_that_is_itself_a_profile_root_can_be_selected_by_name() {
    let env = Env::new();
    let repo = env.clone_repo("project");
    fs::write(&env.config, "[default]\nroot = '.'\n").unwrap();
    let out = env
        .command(&["list", "--exact", "project"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out).trim(), ".");

    fs::write(&env.config, format!("[default]\nroot = {repo:?}\n")).unwrap();
    let out = env.rrc(&["each", "--exact", "project", "--", "touch", "selected"]);
    assert!(out.status.success(), "{out:?}");
    assert!(repo.join("selected").exists());
}

#[cfg(unix)]
#[test]
fn removing_a_symlink_profile_root_unlinks_only_the_named_alias() {
    let env = Env::new();
    let main = env.clone_repo("main");
    let side = env.root.join("side");
    let link = env.base.join("z-alias");
    git(
        &main,
        &["worktree", "add", "--detach", side.to_str().unwrap()],
    );
    std::os::unix::fs::symlink(&side, &link).unwrap();
    fs::write(
        &env.config,
        format!(
            "[default]\nroot = {:?}\n[linked]\nroot = '{}/'\n",
            env.root,
            link.display()
        ),
    )
    .unwrap();
    let out = env.rrc(&["list", "--exact", "z-alias"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(Path::new(stdout(&out).trim()), link);
    let out = env.confirm_removal("z-alias");
    assert!(out.status.success(), "{out:?}");
    assert!(!link.exists());
    git(&side, &["status", "--porcelain"]);
}

#[test]
fn get_rejects_paths_that_collapse_onto_another_checkout() {
    let env = Env::new();
    let repo = env.clone_repo("github.com/team/project");
    for url in [
        "https://github.com/team/other/../project",
        "ssh://git@github.com/team/%2e/project",
        "git@github.com:team/project/.git",
        "https://github.com/team/project/.git/",
    ] {
        let out = env.rrc(&["get", "-u", url]);
        assert!(!out.status.success(), "{url}: {out:?}");
        assert!(out.stdout.is_empty(), "{url}: {out:?}");
        assert!(!repo.join(".git/FETCH_HEAD").exists());
    }
}

#[test]
fn get_update_searches_other_roots_when_a_file_blocks_the_preferred_path() {
    let env = Env::new();
    let repo = env.clone_repo("github.com/team/project");
    let preferred = env.base.join("preferred");
    fs::create_dir_all(preferred.join("github.com")).unwrap();
    let notes = preferred.join("github.com/team");
    fs::write(&notes, "notes").unwrap();
    fs::write(
        &env.config,
        format!(
            "[default]\nroot = {preferred:?}\n[old]\nroot = {:?}\n",
            env.root
        ),
    )
    .unwrap();

    let out = env.rrc(&["get", "-u", "-p", "default", "team/project"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(!repo.join(".git/FETCH_HEAD").exists());

    let out = env.rrc(&["get", "-u", "team/project"]);
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).contains(&format!("update {}", repo.display())));
    assert!(repo.join(".git/FETCH_HEAD").is_file());
    assert_eq!(fs::read_to_string(notes).unwrap(), "notes");
}

#[test]
fn get_update_skips_a_profile_root_that_is_a_file() {
    let env = Env::new();
    let repo = env.clone_repo("github.com/team/project");
    fs::write(
        &env.config,
        format!(
            "[default]\nroot = {:?}\n[old]\nroot = {:?}\n",
            env.config, env.root
        ),
    )
    .unwrap();
    let out = env.rrc(&["get", "-u", "team/project"]);
    assert!(out.status.success(), "{out:?}");
    assert!(repo.join(".git/FETCH_HEAD").is_file());
}

#[test]
fn remove_preserves_nested_checkouts_hidden_from_list() {
    let env = Env::new();
    let outer = env.clone_repo("outer");
    let inner = outer.join(".local/work/inner");
    fs::create_dir_all(&inner).unwrap();
    git(&inner, &["init", "-q"]);
    fs::write(inner.join("notes"), "uncommitted").unwrap();
    let listed = env.rrc(&["list"]);
    assert_eq!(stdout(&listed).trim(), outer.to_str().unwrap());

    let out = env.confirm_removal("outer");
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("inner"));
    assert_eq!(fs::read(inner.join("notes")).unwrap(), b"uncommitted");
    git(&outer, &["status", "--porcelain"]);
    git(&inner, &["status", "--porcelain"]);
}

#[test]
fn remove_preserves_worktree_registration_inside_another_checkout() {
    let env = Env::new();
    let main = env.clone_repo("main");
    let outer = env.root.join("outer");
    fs::create_dir_all(outer.join(".hg")).unwrap();
    let linked = outer.join("linked");
    git(
        &main,
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );

    let out = env.confirm_removal("outer");
    assert!(!out.status.success(), "{out:?}");
    git(&linked, &["status", "--porcelain"]);
    assert!(outer.join(".hg").is_dir());
}

#[test]
fn remove_preserves_nested_mercurial_checkout() {
    let env = Env::new();
    let outer = env.clone_repo("outer");
    let inner = outer.join("subproject/.hg");
    fs::create_dir_all(&inner).unwrap();
    let out = env.confirm_removal("outer");
    assert!(!out.status.success(), "{out:?}");
    assert!(inner.is_dir());
}

#[cfg(unix)]
#[test]
fn remove_ignores_ordinary_marker_files_and_does_not_follow_directory_links() {
    let env = Env::new();
    let outer = env.clone_repo("outer");
    let other = env.clone_repo("other");
    let docs = outer.join("docs");
    fs::create_dir(&docs).unwrap();
    fs::write(docs.join(".git"), "plain").unwrap();
    fs::write(docs.join(".hg"), "ordinary text").unwrap();
    std::os::unix::fs::symlink(&other, docs.join("link")).unwrap();
    let out = env.confirm_removal("outer");
    assert!(out.status.success(), "{out:?}");
    assert!(!outer.exists());
    git(&other, &["status", "--porcelain"]);
}

#[cfg(unix)]
#[test]
fn remove_preserves_a_checkout_with_symlinked_git_metadata() {
    let env = Env::new();
    let outer = env.clone_repo("outer");
    let inner = outer.join("inner");
    let store = env.base.join("metadata");
    fs::create_dir(&inner).unwrap();
    git(&inner, &["init", "-q"]);
    fs::rename(inner.join(".git"), &store).unwrap();
    std::os::unix::fs::symlink(store, inner.join(".git")).unwrap();
    fs::write(inner.join("notes"), "keep").unwrap();
    let out = env.confirm_removal("outer");
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(fs::read(inner.join("notes")).unwrap(), b"keep");
    git(&inner, &["status", "--porcelain"]);
}

#[test]
fn remove_preserves_a_hooks_checkout_in_the_git_directory() {
    let env = Env::new();
    let outer = env.clone_repo("outer");
    let hooks = outer.join(".git/hooks/tools");
    fs::create_dir_all(&hooks).unwrap();
    git(&hooks, &["init", "-q"]);
    fs::write(hooks.join("script"), "keep").unwrap();
    let out = env.confirm_removal("outer");
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(fs::read(hooks.join("script")).unwrap(), b"keep");
}

#[test]
fn remove_checks_marker_names_case_insensitively() {
    let env = Env::new();
    let outer = env.clone_repo("outer");
    let marker = outer.join("inner/.GiT");
    fs::create_dir_all(&marker).unwrap();
    let out = env.confirm_removal("outer");
    assert!(!out.status.success(), "{out:?}");
    assert!(marker.is_dir());
}

#[cfg(unix)]
#[test]
fn each_sets_pwd_for_every_checkout_under_a_relative_symlink_root() {
    let env = Env::new();
    std::os::unix::fs::symlink(&env.root, env.base.join("alias")).unwrap();
    fs::write(&env.config, "[default]\nroot = 'alias'\n").unwrap();
    let repos = [env.root.join("a"), env.root.join("b")];
    for repo in &repos {
        fs::create_dir_all(repo.join(".git")).unwrap();
    }
    let out = env
        .command(&["each", "--", "printenv", "PWD"])
        .current_dir(&env.base)
        .env("PWD", &env.base)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    for repo in repos {
        let physical = repo.canonicalize().unwrap();
        assert!(
            stdout(&out).lines().any(|line| Path::new(line) == physical),
            "{out:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn each_forwards_native_arguments_without_loss() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let env = Env::new();
    let repo = env.root.join("project");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let name = OsStr::from_bytes(b"notes-\xff");
    let dry_run = env
        .command(&["each", "--dry-run", "--", "touch"])
        .arg(name)
        .output()
        .unwrap();
    assert!(dry_run.status.success(), "{dry_run:?}");
    assert!(!repo.join(name).exists());
    let out = env
        .command(&["each", "--", "touch"])
        .arg(name)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(repo.join(name).is_file());
    assert!(!repo.join("notes-�").exists());
}

#[test]
fn unknown_profile_keys_cannot_redirect_commands_to_the_default_root() {
    let env = Env::new();
    let repo = env.root.join("unintended");
    fs::create_dir_all(repo.join(".git")).unwrap();
    for (key, value) in [("roots", "'elsewhere'"), ("host", "['github.com']")] {
        fs::write(&env.config, format!("[work]\n{key} = {value}\n")).unwrap();
        let out = env
            .command(&["each", "-p", "work", "--", "touch", "ran"])
            .env("RRC_ROOT", &env.root)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(!repo.join("ran").exists());
        assert!(String::from_utf8_lossy(&out.stderr).contains(key));
    }
}

#[cfg(unix)]
#[test]
fn default_config_distinguishes_absence_from_a_broken_link() {
    let env = Env::new();
    let repo = env.root.join("project");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_rrc"))
            .env_remove("RRC_CONFIG")
            .env("HOME", &env.base)
            .env("RRC_ROOT", &env.root)
            .arg("list")
            .output()
            .unwrap()
    };
    let out = run();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out).trim(), repo.to_str().unwrap());
    let config = env.base.join("rrc.toml");
    std::os::unix::fs::symlink("missing.toml", &config).unwrap();
    let out = run();
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("rrc.toml"));
    fs::write(env.base.join("missing.toml"), "# no profiles").unwrap();
    let out = run();
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
}

#[test]
fn get_update_requires_a_profile_for_distinct_fallback_clones() {
    let env = Env::new();
    let a = env.clone_repo("a/github.com/team/project");
    let b = env.clone_repo("b/github.com/team/project");
    fs::write(
        &env.config,
        format!(
            "[default]\nroot = {:?}\n[a]\nroot = {:?}\n[b]\nroot = {:?}\n",
            env.root.join("preferred"),
            env.root.join("a"),
            env.root.join("b")
        ),
    )
    .unwrap();
    let out = env.rrc(&["get", "-u", "team/project"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("--profile"));
    assert!(!a.join(".git/FETCH_HEAD").exists());
    assert!(!b.join(".git/FETCH_HEAD").exists());
    let out = env.rrc(&["get", "-u", "-p", "b", "team/project"]);
    assert!(out.status.success(), "{out:?}");
    assert!(b.join(".git/FETCH_HEAD").is_file());
    assert!(!a.join(".git/FETCH_HEAD").exists());
    let preferred = env.clone_repo("preferred/github.com/team/project");
    let out = env.rrc(&["get", "-u", "team/project"]);
    assert!(out.status.success(), "{out:?}");
    assert!(preferred.join(".git/FETCH_HEAD").is_file());
}

#[cfg(unix)]
#[test]
fn get_update_accepts_multiple_fallback_paths_to_one_checkout() {
    let env = Env::new();
    let repo = env.clone_repo("github.com/team/project");
    let alias = env.base.join("alias");
    std::os::unix::fs::symlink(&env.root, &alias).unwrap();
    fs::write(
        &env.config,
        format!("[a]\nroot = {alias:?}\n[b]\nroot = {:?}\n", env.root),
    )
    .unwrap();
    let out = env.rrc(&["get", "-u", "team/project"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out).matches("update ").count(), 1);
    assert!(repo.join(".git/FETCH_HEAD").is_file());
}

#[test]
fn top_level_hosts_array_is_not_a_profile_root() {
    let env = Env::new();
    fs::create_dir_all(env.base.join("github.com/project/.git")).unwrap();
    fs::write(&env.config, "hosts = ['github.com']\n").unwrap();
    let out = env
        .command(&["each", "--", "touch", "ran"])
        .current_dir(&env.base)
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("hosts"));
    assert!(!env.base.join("github.com/project/ran").exists());
}

#[test]
fn get_update_prefers_the_host_route_over_an_explicit_profile() {
    let env = Env::new();
    let routed = env.clone_repo("a/github.com/team/project");
    let other = env.clone_repo("b/github.com/team/project");
    fs::write(
        &env.config,
        format!(
            "[b]\nroot = {:?}\nhosts = ['github.com']\n[a]\nroot = {:?}\nhosts = ['GITHUB.COM']\n",
            env.root.join("b"),
            env.root.join("a")
        ),
    )
    .unwrap();
    let out = env.rrc(&["get", "-u", "--profile", "b", "team/project"]);
    assert!(out.status.success(), "{out:?}");
    assert!(routed.join(".git/FETCH_HEAD").is_file());
    assert!(!other.join(".git/FETCH_HEAD").exists());
}

fn push_change(env: &Env, relpath: &str) {
    let work = env.base.join("work").join(relpath);
    let upstream = env.base.join("upstream").join(relpath);
    fs::write(work.join("incoming"), "upstream").unwrap();
    git(&work, &["add", "incoming"]);
    git(&work, &["commit", "-qm", "add incoming"]);
    git(
        &work,
        &[
            "push",
            "-q",
            upstream.to_str().unwrap(),
            "HEAD:refs/heads/main",
        ],
    );
}

#[test]
fn update_never_pulls_an_enclosing_checkout() {
    let env = Env::new();
    let parent = env.clone_repo("parent");
    push_change(&env, "parent");
    let root = parent.join("repos");
    fs::create_dir_all(root.join("github.com/team/project/.git")).unwrap();
    fs::write(&env.config, format!("[default]\nroot = {root:?}\n")).unwrap();

    for args in [
        ["update", "--exact", "project"],
        ["get", "-u", "team/project"],
    ] {
        let out = env.rrc(&args);
        assert!(!parent.join("incoming").exists(), "{out:?}");
        assert!(!parent.join(".git/FETCH_HEAD").exists(), "{out:?}");
        assert!(!out.status.success(), "{out:?}");
    }
}

#[test]
fn update_rejects_a_different_configured_worktree() {
    let env = Env::new();
    let relpath = "github.com/team/project";
    let selected = env.clone_repo(relpath);
    push_change(&env, relpath);
    let other = env.base.join("other");
    fs::create_dir(&other).unwrap();
    git(
        &selected,
        &["config", "core.worktree", other.to_str().unwrap()],
    );

    for args in [
        ["update", "--exact", "project"],
        ["get", "-u", "team/project"],
    ] {
        let out = env.rrc(&args);
        assert!(!other.join("incoming").exists(), "{out:?}");
        assert!(!selected.join(".git/FETCH_HEAD").exists(), "{out:?}");
        assert!(!out.status.success(), "{out:?}");
    }
}

#[test]
fn remove_rejects_metadata_belonging_to_another_worktree() {
    let env = Env::new();
    let selected = env.clone_repo("selected");
    let other = env.base.join("other");
    fs::create_dir(&other).unwrap();
    git(
        &selected,
        &["config", "core.worktree", other.to_str().unwrap()],
    );
    let out = env.confirm_removal("selected");
    assert!(selected.join(".git/objects").is_dir(), "{out:?}");
    assert!(!out.status.success(), "{out:?}");
}

#[test]
fn update_rejects_a_checkout_below_the_configured_worktree_root() {
    let env = Env::new();
    let selected = env.clone_repo("project");
    git(
        &selected,
        &["config", "core.worktree", env.root.to_str().unwrap()],
    );
    let out = env.rrc(&["update", "-e", "project"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("worktree root"));
    assert!(!selected.join(".git/FETCH_HEAD").exists());
}

#[test]
fn update_accepts_a_linked_worktree_and_pulls_into_it() {
    let env = Env::new();
    let main = env.clone_repo("main");
    let linked = env.root.join("github.com/team/linked");
    fs::create_dir_all(linked.parent().unwrap()).unwrap();
    git(
        &main,
        &[
            "worktree",
            "add",
            "--track",
            "-b",
            "topic",
            linked.to_str().unwrap(),
            "origin/main",
        ],
    );
    push_change(&env, "main");
    let out = env.rrc(&["get", "-u", "team/linked"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read(linked.join("incoming")).unwrap(), b"upstream");
    assert!(!main.join("incoming").exists());
    // Git accepts a registration with or without a final newline.
    let registration = main.join(".git/worktrees/linked/gitdir");
    let saved = fs::read(&registration).unwrap();
    for ending in [b"".as_slice(), b"\r\n"] {
        fs::write(&registration, [saved.trim_ascii_end(), ending].concat()).unwrap();
        let out = env.rrc(&["update", "--exact", "linked"]);
        assert!(out.status.success(), "{out:?}");
    }
}

#[test]
fn update_rejects_a_copy_of_another_linked_worktrees_gitfile() {
    let env = Env::new();
    let main = env.clone_repo("main");
    let linked = env.root.join("linked");
    git(
        &main,
        &[
            "worktree",
            "add",
            "--track",
            "-b",
            "topic",
            linked.to_str().unwrap(),
            "origin/main",
        ],
    );
    let copy = env.root.join("copy");
    fs::create_dir(&copy).unwrap();
    fs::copy(linked.join(".git"), copy.join(".git")).unwrap();
    push_change(&env, "main");

    let out = env.rrc(&["update", "--exact", "copy"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(!copy.join("incoming").exists());
    git(&linked, &["diff", "--exit-code", "HEAD", "origin/main"]);
    git(&linked, &["diff", "--exit-code"]);
}

#[test]
fn overlapping_profiles_keep_qualified_queries_and_run_once() {
    let env = Env::new();
    let repo = env.clone_repo("host/team/app");
    let team = env.root.join("host/team");
    fs::write(
        &env.config,
        format!(
            "[outer]\nroot = {:?}\n[team]\nroot = {team:?}\n[direct]\nroot = {repo:?}\n",
            env.root
        ),
    )
    .unwrap();
    for query in ["host/team/app", "team/app", "app"] {
        let list = env.rrc(&["list", "--exact", query]);
        assert!(list.status.success(), "{list:?}");
        assert_eq!(
            stdout(&list).lines().collect::<Vec<_>>(),
            [repo.to_str().unwrap()]
        );
        let out = env.rrc(&[
            "each",
            "--exact",
            query,
            "--",
            "sh",
            "-c",
            "echo run >> count",
        ]);
        assert!(out.status.success(), "{out:?}");
    }
    assert_eq!(
        fs::read_to_string(repo.join("count")).unwrap(),
        "run\nrun\nrun\n"
    );
    let out = env.rrc(&["update", "--exact", "host/team/app"]);
    assert!(out.status.success(), "{out:?}");
    assert!(repo.join(".git/FETCH_HEAD").exists());
    let out = env.rrc(&["list", "-p", "team", "-e", "host/team/app"]);
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    let out = env.rrc(&["remove", "team/app"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out).matches("do you want").count(), 1);
    assert!(repo.exists());
}

#[cfg(unix)]
#[test]
fn look_and_remove_rank_whole_trailing_components_before_partial_matches() {
    let env = Env::new();
    let partial = env.clone_repo("app-tools");
    let exact = env.clone_repo("host/team/app");
    for query in ["app", "app/", "team/./app"] {
        let out = env
            .command(&["look", query])
            .env("SHELL", "/bin/pwd")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            Path::new(stdout(&out).trim()),
            exact.canonicalize().unwrap()
        );
    }
    let preview = env.rrc(&["remove", "app/"]);
    assert!(preview.status.success(), "{preview:?}");
    assert_eq!(
        stdout(&preview).lines().next().unwrap(),
        format!("{exact:?}")
    );
    let out = env.confirm_removal("app");
    assert!(out.status.success(), "{out:?}");
    assert!(!exact.exists() && partial.exists(), "{out:?}");
    assert_eq!(stdout(&out).matches("do you want").count(), 2);
}

#[cfg(unix)]
#[test]
fn exact_filters_preserve_native_path_bytes() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let env = Env::new();
    let name = OsStr::from_bytes(b"app-\xff");
    let repo = env.root.join(name);
    let other = env.root.join("app-�");
    for path in [&repo, &other] {
        fs::create_dir_all(path.join(".git")).unwrap();
    }
    let out = env.command(&["list", "-e"]).arg(name).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, [repo.as_os_str().as_bytes(), b"\n"].concat());
    let out = env
        .command(&["each", "-e"])
        .arg(name)
        .args(["--", "touch", "selected"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(repo.join("selected").exists());
    assert!(!other.join("selected").exists());
}

#[cfg(unix)]
#[test]
fn removing_a_second_alias_uses_the_matching_name_once() {
    let env = Env::new();
    let repo = env.clone_repo("project");
    let first = env.base.join("a-alias");
    let second = env.base.join("alias");
    for link in [&first, &second] {
        std::os::unix::fs::symlink(&repo, link).unwrap();
    }
    fs::write(
        &env.config,
        format!("[one]\nroot = {first:?}\n[two]\nroot = {second:?}\n"),
    )
    .unwrap();
    let out = env.confirm_removal("alias");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out).matches("do you want").count(), 1);
    assert!(!second.is_symlink());
    assert!(first.is_symlink() && repo.is_dir());
}

#[cfg(unix)]
#[test]
fn literal_name_outranks_a_lossy_fuzzy_match() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let env = Env::new();
    let literal = env.root.join("app-�");
    let non_utf8 = env.root.join(OsStr::from_bytes(b"app-\x80"));
    for repo in [&literal, &non_utf8] {
        fs::create_dir_all(repo.join(".git")).unwrap();
    }
    let out = env.rrc(&["remove", "app-�"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out).lines().next().unwrap(), format!("{literal:?}"));
    assert_eq!(stdout(&out).matches("do you want").count(), 2);
}

#[test]
fn empty_exact_filters_still_select_nothing() {
    let env = Env::new();
    let repo = env.clone_repo("project");
    for args in [
        &["list", "--exact", ""][..],
        &["update", "--exact="],
        &["each", "-e", "", "--", "touch", "ran"],
    ] {
        let out = env.rrc(args);
        assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    }
    assert!(!repo.join(".git/FETCH_HEAD").exists());
    assert!(!repo.join("ran").exists());
}

/// Exercise the real clone path without contacting a network host.
fn get_from_local_source(env: &Env, url: &str) -> Output {
    let source = env.base.join("source.git");
    if !source.exists() {
        git(&env.base, &["init", "--bare", "-q", "source.git"]);
    }
    env.command(&["get", url])
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("url.{}.insteadOf", source.display()),
        )
        .env("GIT_CONFIG_VALUE_0", url)
        .output()
        .unwrap()
}

#[test]
fn get_does_not_create_a_repository_marker_from_the_remote_name() {
    let env = Env::new();
    let existing = env.clone_repo("existing");
    for url in [
        "https://.hg/team/repo.git",
        "git@.git:team/repo.git",
        "https://github.com/team/.GiT/repo.git",
        "https://github.com/team/.HG.git",
    ] {
        let out = get_from_local_source(&env, url);
        assert!(
            !out.status.success() && out.stdout.is_empty(),
            "{url}: {out:?}"
        );
    }
    let list = env.rrc(&["list"]);
    assert_eq!(stdout(&list).trim(), existing.to_str().unwrap());
    assert!(!env.root.join("github.com").exists());
}

#[test]
fn get_does_not_create_a_checkout_that_local_search_would_prune() {
    let env = Env::new();
    let outer = env.clone_repo("github.com/team/outer");
    let out = get_from_local_source(&env, "https://github.com/team/outer/vendor/inner.git");
    assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert!(!outer.join("vendor").exists());

    let hg = env.root.join("github.com/team/hg");
    fs::create_dir_all(hg.join(".hg")).unwrap();
    let out = get_from_local_source(&env, "https://github.com/team/hg/inner.git");
    assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert!(!hg.join("inner").exists());
}

#[cfg(unix)]
#[test]
fn get_checks_the_physical_clone_destination_under_a_symlink() {
    let env = Env::new();
    let outer = env.clone_repo("outer");
    let subdir = outer.join("vendor");
    fs::create_dir(&subdir).unwrap();
    std::os::unix::fs::symlink(&subdir, env.root.join("github.com")).unwrap();
    let out = get_from_local_source(&env, "https://github.com/team/inner.git");
    assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert!(!subdir.join("team").exists());
}

#[test]
fn get_still_clones_into_a_new_profile_root_and_accepts_dot_names() {
    let env = Env::new();
    let root = env.base.join("new/root");
    fs::write(&env.config, format!("[default]\nroot = {root:?}\n")).unwrap();
    for name in ["project", ".github"] {
        let out = get_from_local_source(&env, &format!("https://github.com/team/{name}.git"));
        assert!(out.status.success(), "{out:?}");
        assert!(
            root.join("github.com/team")
                .join(name)
                .join(".git")
                .is_dir()
        );
    }
}

#[test]
fn get_update_can_reuse_a_clone_when_the_preferred_root_is_a_checkout() {
    let env = Env::new();
    let preferred = env.clone_repo("preferred");
    let old = env.clone_repo("old/github.com/team/project");
    fs::write(
        &env.config,
        format!(
            "[default]\nroot = {preferred:?}\n[old]\nroot = {:?}\n",
            env.root.join("old")
        ),
    )
    .unwrap();
    let out = get_from_local_source(&env, "https://github.com/team/project.git");
    assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert!(!preferred.join("github.com").exists());

    let out = env.rrc(&["get", "-u", "team/project"]);
    assert!(out.status.success(), "{out:?}");
    assert!(old.join(".git/FETCH_HEAD").exists());
    assert!(!preferred.join("github.com").exists());
}

#[test]
fn get_checks_parent_components_before_creating_a_missing_root() {
    let env = Env::new();
    let outer = env.clone_repo("outer");
    let configure = |root: &Path| {
        fs::write(&env.config, format!("[default]\nroot = {root:?}\n")).unwrap();
    };
    configure(&outer.join("missing/.."));
    let out = get_from_local_source(&env, "https://github.com/team/project.git");
    assert!(!out.status.success(), "{out:?}");
    assert!(!outer.join("missing").exists());
    assert!(!outer.join("github.com").exists());

    configure(&outer.join("../new"));
    let out = get_from_local_source(&env, "https://github.com/team/project.git");
    assert!(out.status.success(), "{out:?}");
    assert!(env.root.join("new/github.com/team/project/.git").is_dir());
}

#[cfg(unix)]
#[test]
fn get_does_not_turn_a_dangling_marker_into_a_checkout() {
    let env = Env::new();
    std::os::unix::fs::symlink("github.com", env.root.join(".git")).unwrap();
    let out = get_from_local_source(&env, "https://github.com/team/project.git");
    assert!(!out.status.success(), "{out:?}");
    assert!(!env.root.join("github.com").exists());
}

fn hg_store(path: &Path) -> PathBuf {
    let hg = path.join(".hg");
    fs::create_dir_all(hg.join("store")).unwrap();
    fs::write(hg.join("requires"), b"share-safe\n").unwrap();
    fs::write(hg.join("store/requires"), b"revlogv1\nstore\n").unwrap();
    hg
}

#[test]
fn remove_protects_mercurial_history_shared_across_profiles() {
    for relative in [false, true] {
        let env = Env::new();
        let source = env.root.join("source");
        let store = hg_store(&source);
        let side = env.base.join("other/side");
        let hg = side.join(".hg");
        fs::create_dir_all(&hg).unwrap();
        let (requirement, pointer) = if relative {
            ("relshared", Path::new("../../../root/source/.hg"))
        } else {
            ("shared", store.as_path())
        };
        fs::write(hg.join("requires"), format!("share-safe\n{requirement}\n")).unwrap();
        fs::write(
            hg.join("sharedpath"),
            pointer.as_os_str().as_encoded_bytes(),
        )
        .unwrap();
        fs::write(
            &env.config,
            format!(
                "[main]\nroot = {:?}\n[second]\nroot = {:?}\n",
                env.root,
                env.base.join("other")
            ),
        )
        .unwrap();

        let out = env.confirm_removal_args(&["remove", "--profile", "main", "source"]);
        assert!(!out.status.success(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("side"));
        assert!(store.join("store/requires").is_file());
        assert!(hg.join("sharedpath").is_file());

        let out = env.confirm_removal("side");
        assert!(out.status.success() && !side.exists(), "{out:?}");
        assert!(store.is_dir());
        let out = env.confirm_removal("source");
        assert!(out.status.success() && !source.exists(), "{out:?}");
    }
}

#[test]
fn remove_refuses_an_empty_mercurial_marker() {
    let env = Env::new();
    let dir = env.root.join("notes");
    fs::create_dir_all(dir.join(".hg")).unwrap();
    fs::write(dir.join("keep"), "personal notes").unwrap();
    let out = env.confirm_removal("notes");
    assert!(!out.status.success(), "{out:?}");
    assert!(dir.join("keep").is_file());
}

#[test]
fn remove_refuses_a_checkout_with_both_git_and_mercurial_history() {
    let env = Env::new();
    let dir = env.clone_repo("mixed");
    let hg = hg_store(&dir);
    let out = env.confirm_removal("mixed");
    assert!(!out.status.success(), "{out:?}");
    assert!(dir.join(".git/objects").is_dir() && hg.join("store").is_dir());
}

#[test]
fn remove_checks_hidden_mercurial_shares_and_ignores_unrelated_stale_paths() {
    let env = Env::new();
    let source = env.root.join("source");
    let store = hg_store(&source);
    let side = env.root.join(".hidden/side/.hg");
    fs::create_dir_all(&side).unwrap();
    fs::write(side.join("requires"), b"shared\n").unwrap();
    let pointer = side.join("sharedpath");
    fs::write(
        &pointer,
        [store.as_os_str().as_encoded_bytes(), b"\n"].concat(),
    )
    .unwrap();
    let out = env.confirm_removal("source");
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("side"));
    assert!(store.is_dir());

    fs::write(
        pointer,
        env.base.join("missing/.hg").as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    let out = env.confirm_removal("source");
    assert!(out.status.success() && !source.exists(), "{out:?}");
    assert!(side.exists());
}

#[cfg(unix)]
#[test]
fn relshared_uses_the_working_copy_path_even_for_symlinked_metadata() {
    let env = Env::new();
    let store = hg_store(&env.root.join("source"));
    let side = env.root.join("side");
    let metadata = env.base.join("metadata");
    fs::create_dir(&side).unwrap();
    fs::create_dir(&metadata).unwrap();
    fs::write(metadata.join("requires"), b"relshared\nshare-safe\n").unwrap();
    fs::write(metadata.join("sharedpath"), b"../../source/.hg").unwrap();
    std::os::unix::fs::symlink(&metadata, side.join(".hg")).unwrap();
    let out = env.confirm_removal("source");
    assert!(!out.status.success(), "{out:?}");
    assert!(store.is_dir());
}

#[cfg(unix)]
#[test]
fn remove_protects_the_link_to_a_shared_mercurial_store() {
    let env = Env::new();
    let store = hg_store(&env.base.join("external"));
    let source = env.root.join("source");
    fs::create_dir(&source).unwrap();
    std::os::unix::fs::symlink(&store, source.join(".hg")).unwrap();
    let alias = env.base.join("alias");
    std::os::unix::fs::symlink(&source, &alias).unwrap();
    let side = env.root.join("side/.hg");
    fs::create_dir_all(&side).unwrap();
    fs::write(side.join("requires"), b"shared\n").unwrap();
    fs::write(
        side.join("sharedpath"),
        alias.join(".hg").as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    let out = env.confirm_removal("source");
    assert!(!out.status.success(), "{out:?}");
    assert!(alias.join(".hg/store").is_dir());
}

#[test]
fn remove_protects_shared_git_objects_across_profiles_until_dissociated() {
    let env = Env::new();
    let source = env.clone_repo("source");
    let side = env.base.join("other/side");
    git(
        &env.base,
        &[
            "clone",
            "--shared",
            source.to_str().unwrap(),
            side.to_str().unwrap(),
        ],
    );
    fs::write(
        &env.config,
        format!(
            "[main]\nroot = {:?}\n[second]\nroot = {:?}\n",
            env.root,
            env.base.join("other")
        ),
    )
    .unwrap();
    let out = env.confirm_removal_args(&["remove", "--profile", "main", "source"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("side"));
    git(&side, &["cat-file", "-e", "HEAD^{commit}"]);

    git(&side, &["repack", "-a", "-d"]);
    fs::remove_file(side.join(".git/objects/info/alternates")).unwrap();
    let out = env.confirm_removal("source");
    assert!(out.status.success() && !source.exists(), "{out:?}");
    git(&side, &["cat-file", "-e", "HEAD^{commit}"]);
}

#[test]
fn remove_checks_hidden_git_alternates_relative_to_the_object_database() {
    let env = Env::new();
    let source = env.clone_repo("source repo");
    let side = env.root.join(".hidden/side");
    git(
        &env.base,
        &[
            "clone",
            "--shared",
            source.to_str().unwrap(),
            side.to_str().unwrap(),
        ],
    );
    let alternates = side.join(".git/objects/info/alternates");
    for entry in [
        "../../../../source repo/.git/objects",
        r#""../../../../source\040repo/.git/objects""#,
    ] {
        fs::write(&alternates, format!("# comment\n{entry}\n")).unwrap();
        git(&side, &["cat-file", "-e", "HEAD^{commit}"]);
        let out = env.confirm_removal("source repo");
        assert!(!out.status.success(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("side"));
    }
    // Git can also consume a second path after the first quoted entry.
    fs::write(
        &alternates,
        r#""missing" "../../../../source repo/.git/objects""#,
    )
    .unwrap();
    git(&side, &["cat-file", "-e", "HEAD^{commit}"]);
    let out = env.confirm_removal("source repo");
    assert!(!out.status.success() && source.exists(), "{out:?}");
    fs::write(alternates, "missing\n").unwrap();
    let out = env.confirm_removal("source repo");
    assert!(out.status.success() && !source.exists(), "{out:?}");
}

#[test]
fn remove_preserves_another_checkouts_separate_git_directory() {
    let env = Env::new();
    let source = env.clone_repo("source");
    let side = env.root.join("side");
    let admin = source.join("metadata");
    git(
        &env.base,
        &[
            "init",
            "--separate-git-dir",
            admin.to_str().unwrap(),
            side.to_str().unwrap(),
        ],
    );
    let out = env.confirm_removal("source");
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("side"));
    git(&side, &["status", "--porcelain"]);
}

#[test]
fn remove_follows_git_alternates_through_a_separate_object_store() {
    let env = Env::new();
    let source = env.clone_repo("source");
    let middle = env.base.join("middle");
    let side = env.root.join("side");
    git(
        &env.base,
        &[
            "clone",
            "--shared",
            source.to_str().unwrap(),
            middle.to_str().unwrap(),
        ],
    );
    git(
        &env.base,
        &[
            "clone",
            "--shared",
            "--separate-git-dir",
            "side admin ",
            middle.to_str().unwrap(),
            side.to_str().unwrap(),
        ],
    );
    let out = env.confirm_removal("source");
    assert!(!out.status.success(), "{out:?}");
    git(&side, &["cat-file", "-e", "HEAD^{commit}"]);
    let out = env.confirm_removal("side");
    assert!(out.status.success() && !side.exists(), "{out:?}");
    git(&source, &["cat-file", "-e", "HEAD^{commit}"]);
}

#[cfg(unix)]
#[test]
fn remove_preserves_a_symlink_to_shared_git_objects() {
    let env = Env::new();
    let source = env.clone_repo("source");
    let side = env.root.join("side");
    git(
        &env.base,
        &[
            "clone",
            "--shared",
            source.to_str().unwrap(),
            side.to_str().unwrap(),
        ],
    );
    let external = env.base.join("external");
    fs::rename(source.join(".git"), &external).unwrap();
    std::os::unix::fs::symlink(&external, source.join(".git")).unwrap();
    std::os::unix::fs::symlink(&source, env.base.join("alias")).unwrap();
    std::os::unix::fs::symlink("root/source/.git", env.base.join("pool")).unwrap();
    for entry in ["../../../../pool/objects", "../../../../alias/.git/objects"] {
        fs::write(side.join(".git/objects/info/alternates"), entry).unwrap();
        git(&side, &["cat-file", "-e", "HEAD^{commit}"]);
        let out = env.confirm_removal("source");
        assert!(!out.status.success() && source.exists(), "{out:?}");
    }
}

#[test]
fn remove_allows_independent_local_git_clones() {
    let env = Env::new();
    let source = env.clone_repo("source");
    let side = env.root.join("side");
    git(
        &env.base,
        &[
            "clone",
            "--local",
            source.to_str().unwrap(),
            side.to_str().unwrap(),
        ],
    );
    let out = env.confirm_removal("source");
    assert!(out.status.success() && !source.exists(), "{out:?}");
    git(&side, &["cat-file", "-e", "HEAD^{commit}"]);
}

#[cfg(unix)]
#[test]
fn remove_protects_a_profile_alias_used_by_a_shared_clone() {
    let env = Env::new();
    let source = env.clone_repo("source");
    let alias = env.base.join("alias");
    std::os::unix::fs::symlink(&source, &alias).unwrap();
    fs::write(
        &env.config,
        format!(
            "[main]\nroot = {:?}\n[linked]\nroot = {:?}\n",
            env.root, alias
        ),
    )
    .unwrap();
    git(&env.base, &["clone", "--shared", "alias", "root/side"]);
    let side = env.root.join("side");
    let alternates = side.join(".git/objects/info/alternates");
    for entry in [
        alias.join(".git/objects"),
        PathBuf::from("../../../../alias/.git/objects"),
    ] {
        fs::write(&alternates, entry.as_os_str().as_encoded_bytes()).unwrap();
        git(&side, &["cat-file", "-e", "HEAD^{commit}"]);
        let out = env.confirm_removal("alias");
        assert!(!out.status.success() && alias.exists(), "{out:?}");
    }
    fs::write(
        alternates,
        source.join(".git/objects").as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    let out = env.confirm_removal("alias");
    assert!(out.status.success() && !alias.exists(), "{out:?}");
    git(&side, &["cat-file", "-e", "HEAD^{commit}"]);
}

#[test]
fn remove_preserves_nested_bare_repositories_even_under_git_metadata() {
    for nested in [".hidden/archive", ".git/hooks/archive.git"] {
        let env = Env::new();
        let outer = env.clone_repo("outer");
        git(&outer, &["clone", "--bare", ".", nested]);
        let archive = outer.join(nested);
        let out = env.confirm_removal("outer");
        assert!(!out.status.success(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("archive"));
        git(&archive, &["cat-file", "-e", "HEAD^{commit}"]);
    }
}

#[test]
fn remove_preserves_bare_repositories_inside_mercurial_checkouts() {
    let env = Env::new();
    let outer = env.root.join("outer");
    hg_store(&outer);
    git(&outer, &["init", "--bare", "archive"]);
    let out = env.confirm_removal("outer");
    assert!(!out.status.success(), "{out:?}");
    assert!(outer.join("archive/HEAD").is_file());
}

#[test]
fn remove_protects_objects_used_by_bare_clones_across_profiles() {
    let env = Env::new();
    let source = env.clone_repo("source");
    let mirror = env.base.join("backups/.hidden/mirror");
    git(
        &env.base,
        &[
            "clone",
            "--bare",
            "--shared",
            source.to_str().unwrap(),
            mirror.to_str().unwrap(),
        ],
    );
    fs::write(
        &env.config,
        format!(
            "[main]\nroot = {:?}\n[backups]\nroot = {:?}\n",
            env.root,
            env.base.join("backups")
        ),
    )
    .unwrap();
    let out = env.confirm_removal_args(&["remove", "--profile", "main", "source"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("mirror"));
    git(&mirror, &["cat-file", "-e", "HEAD^{commit}"]);

    git(&mirror, &["repack", "-a", "-d"]);
    fs::remove_file(mirror.join("objects/info/alternates")).unwrap();
    let out = env.confirm_removal("source");
    assert!(out.status.success() && !source.exists(), "{out:?}");
    git(&mirror, &["cat-file", "-e", "HEAD^{commit}"]);
}

#[test]
fn get_refuses_to_clone_inside_a_bare_git_repository() {
    let env = Env::new();
    git(&env.root, &["init", "--bare", "github.com/team"]);
    let out = get_from_local_source(&env, "https://github.com/team/refs/heads/project.git");
    assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert!(!env.root.join("github.com/team/refs/heads/project").exists());
}

#[test]
fn ordinary_head_files_and_dot_git_suffixes_are_not_repositories() {
    let env = Env::new();
    let outer = env.clone_repo("outer");
    fs::create_dir_all(outer.join("docs.git/objects")).unwrap();
    fs::write(outer.join("docs.git/HEAD"), "title").unwrap();
    fs::create_dir_all(outer.join("assets/refs")).unwrap();
    fs::create_dir_all(outer.join("assets/objects")).unwrap();
    let out = env.confirm_removal("outer");
    assert!(out.status.success() && !outer.exists(), "{out:?}");
}

#[test]
fn remove_checks_bare_git_dependencies_with_an_external_common_directory() {
    let env = Env::new();
    let source = env.clone_repo("source");
    git(
        &env.base,
        &["clone", "--bare", "--shared", "root/source", "common.git"],
    );
    let mirror = env.root.join("mirror");
    fs::create_dir(&mirror).unwrap();
    fs::copy(env.base.join("common.git/HEAD"), mirror.join("HEAD")).unwrap();
    fs::write(mirror.join("commondir"), "../../common.git\n").unwrap();
    git(&mirror, &["cat-file", "-e", "HEAD^{commit}"]);
    let out = env.confirm_removal("source");
    assert!(!out.status.success() && source.exists(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("mirror"));
    git(&mirror, &["cat-file", "-e", "HEAD^{commit}"]);
}
