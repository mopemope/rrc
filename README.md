# rrc - Manage remote repository clones

[![crates.io](https://img.shields.io/crates/v/rrc.svg)](https://crates.io/crates/rrc)

`rrc` is a remote repository management tool like [ghq][1] written in Rust.

`rrc` provides a way to organize remote repository clones, like go get does.

`rrc` makes a directory under a specific root directory (by default ~/repos) using the remote repository URL’s host and path.

## Installation

```shell
$ cargo install rrc
```

## Usage

`rrc` command is almost compatible with [ghq][1].

```
A manage remote repository clones

Usage: rrc [OPTIONS] <COMMAND>

Commands:
  get     Clone remote repository
  list    List local repositories
  update  Update local repositories
  look    Look local repository
  remove  Remove local repositories
  each    Execute command for each local repositories
  help    Print this message or the help of the given subcommand(s)

Options:
  -c, --config <FILE>  Set config file (defaults to RRC_CONFIG or ~/rrc.toml)
  -h, --help           Print help
  -V, --version        Print version
```

Repositories can be given as `https://host/user/repo`, `ssh://...`,
scp-like `[user@]host:user/repo`, `host/user/repo` or `user/repo` (GitHub).
Use the repository path directly. `get` rejects `.` and `..` path components.
The host and path components cannot be named `.git` or `.hg` in any letter
case. Names such as `project.git` and `.github` are accepted.

Local searches stop at the first checkout. To keep new clones discoverable,
`get` refuses to create a clone inside an existing Git or Mercurial checkout
at or below the selected profile root. This check follows the physical
destination of directory symlinks. It treats `.git` and `.hg` symlinks as
checkout markers even if their targets are missing. Any `..` in the
configured root must already resolve before cloning. The same protection
applies to bare repositories and separate Git directories at or below the
profile root. Existing nested clones can still be addressed by URL.
When run without a profile, `get -u` checks the preferred destination first,
then searches other configured roots for an existing clone. If several
distinct checkouts match there, use `get -u --profile NAME` to select one.
Multiple paths to the same checkout count as one match.

`update` and `each` run in parallel and exit with an error if any repository
failed. The output of `update` is printed as one block per repository.
Before a Git pull (`update` or `get -u`) or checkout removal, rrc checks
that the selected directory is the worktree root for its own `.git` marker.
It stops that operation if Git would fall back to an enclosing checkout,
if `core.worktree` points elsewhere, or if a linked worktree's registration
does not point back to the selected directory.
Child commands use the selected checkout even when invoked from a Git hook
that sets `GIT_DIR`, `GIT_WORK_TREE` or `GIT_INDEX_FILE`.
On Unix, commands started in a checkout receive its physical absolute
path in `PWD`. The command and arguments after `each --` are passed
directly to the OS, including non-UTF-8 filenames.
`--exact` on `list`, `update` and `each` matches whole trailing path components
such as `project`, `team/project` or `host/team/project`. On Unix, `--exact`
also accepts non-UTF-8 paths. When profiles overlap, a query can match any
of their relative paths. Each physical checkout is selected only once.
Use `--profile NAME` to search only within that profile.

`look` opens the best match. `remove` prompts for all matches in the same
order. An exact relative path ranks first, followed by whole trailing path
components, prefixes and other fuzzy matches. For example, `look app`
prefers `host/team/app` over `app-tools`. Local searches skip hidden
directories below a configured root. Use `get -u` with the URL to update a
hidden repository such as `org/.github`.
`remove` asks for confirmation for each repository (default: no).
Local searches stop at the first checkout. To avoid deleting unlisted work,
`remove` refuses to delete a checkout containing another Git or Mercurial
checkout, including initialized Git submodules and checkouts in hidden
directories. The check also covers metadata directories, treats marker
names case-insensitively and preserves symlinks named `.git` or `.hg`.
Move or remove nested checkouts separately first.
The check also protects nested bare repositories and separate Git
directories, including those without a `.git` suffix. As a precaution,
rrc treats a `HEAD` file or symlink alongside either a `commondir` pointer
or both `objects` and `refs` directories as Git storage.
Bare repositories remain outside the list of
working copies managed by `list`, `update`, `each`, `look` and `remove`.

Before removal, `remove` checks all configured roots for
other working copies that depend on it, even with `--profile`. This covers
Git object alternates (including `git clone --shared` and `--reference`),
separate Git directories and Mercurial `hg share` stores. Remove dependent
copies or make them independent first. For Git, an alternates entry still
counts as a dependency after repacking.

The scan includes hidden and nested working copies and bare Git repositories.
It skips `.git` and `.hg` directories and does not follow directory links
below a root. It can take time on large trees. Check for dependents outside
these roots manually before removal. If the scan cannot read a directory
or verify a Git path file (including files over 1 MiB), removal stops.
An empty `.hg` directory alone is insufficient for removal. A checkout with
both Git and Mercurial metadata must be handled manually.

When Git worktrees share a repository, Git handles removal. A linked worktree must be
clean and unlocked, and the main checkout can be removed after its linked
worktrees have been removed. If a profile points directly to a checkout, its
directory name can be used as the query. Removing a profile root that is a
symlink unlinks that name and retains the checkout it references. A shared
clone that depends on the link name prevents its removal.

The config file can also be set with `RRC_CONFIG`, and the default root with `RRC_ROOT`.
An absent `~/rrc.toml` allows the default root. A broken link at that path
or a missing explicitly selected config causes an error.

For how to use this tool, [ghq-handbook][2] will be helpful.

## Config

`rrc` provides a simple toml-style configuration file.

Define each profile as a TOML table. Use `--profile NAME` to select it.
Profiles accept only `root` and `hosts`. Unknown keys cause an error before
any command runs. Omitting `root` uses the default root. Put `hosts` inside a
profile table. Host filters take precedence over `--profile` for clone
destinations. If several profiles claim the same host, the first profile
in lexicographic order wins.

```toml
# default profile
[default]
# customize repo root path
root = "~/repos"

# personal profile
[personal]
# customize repo root path
root = "~/personal_repos"
# hosts filter. gitlab repository cloned '~/personal_repos'
hosts = ["gitlab.com"]

```


[1]: https://github.com/motemen/ghq
[2]: https://github.com/Songmu/ghq-handbook
