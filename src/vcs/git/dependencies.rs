use super::native_path;
use anyhow::{Context, Result, bail, ensure};
use std::collections::HashSet;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::{fs, fs::File};

// Do not run Git in every checkout or read a pipe as a path file.
fn read_pointer(path: &Path, source: &Path, marker: &Path) -> Result<Option<Vec<u8>>> {
    let meta = match fs::metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result.with_context(|| format!("failed to inspect {path:?}"))?,
    };
    ensure!(meta.is_file(), "invalid Git metadata at {path:?}");
    check_path(path, source, marker)?;
    const LIMIT: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= LIMIT,
        "oversized Git metadata at {path:?}"
    );
    Ok(Some(bytes))
}

fn check_path(path: &Path, source: &Path, marker: &Path) -> Result<Option<PathBuf>> {
    let resolved = match path.canonicalize() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result.with_context(|| format!("failed to resolve {path:?}"))?,
    };
    ensure!(
        !resolved.starts_with(source) && (path == resolved || !uses_link_in(path, source)?),
        "cannot remove {source:?}: Git metadata or objects used by {marker:?} at {path:?}"
    );
    Ok(Some(resolved))
}

// The final canonical path can be outside the checkout even though a
// link in the middle of the chain would be removed along with it.
fn uses_link_in(path: &Path, source: &Path) -> Result<bool> {
    let mut pending = path.to_owned();
    // canonicalize already succeeded. Bound the walk in case a link changes.
    'resolve: for _ in 0..64 {
        let mut current = PathBuf::new();
        let mut parts = pending.components();
        while let Some(part) = parts.next() {
            if part == Component::ParentDir {
                current.pop();
                continue;
            }
            current.push(part);
            if current == source {
                return Ok(true);
            }
            if matches!(part, Component::Normal(_)) && fs::symlink_metadata(&current)?.is_symlink()
            {
                let target = fs::read_link(&current)?;
                current.pop();
                current.push(target);
                if !parts.as_path().as_os_str().is_empty() {
                    current.push(parts.as_path());
                }
                pending = current;
                continue 'resolve;
            }
        }
        return Ok(false);
    }
    bail!("too many symbolic links at {path:?}")
}

// A trailing space can be part of the directory name.
fn trim_newlines(mut bytes: &[u8]) -> &[u8] {
    while matches!(bytes.last(), Some(b'\r' | b'\n')) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

pub(in crate::vcs) fn check_dependency(marker: &Path, source: &Path) -> Result<()> {
    let meta = match fs::metadata(marker) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result.with_context(|| format!("failed to inspect {marker:?}"))?,
    };
    let admin = if meta.is_dir() {
        marker.to_owned()
    } else if meta.is_file() && super::super::is_gitfile(marker)? {
        let bytes = read_pointer(marker, source, marker)?.context("missing gitfile")?;
        let target = bytes.strip_prefix(b"gitdir: ").context("invalid gitfile")?;
        marker
            .parent()
            .context("invalid gitfile path")?
            .join(native_path(trim_newlines(target))?)
    } else {
        return Ok(());
    };
    let Some(admin) = check_path(&admin, source, marker)? else {
        return Ok(());
    };
    let common = match read_pointer(&admin.join("commondir"), source, marker)? {
        Some(bytes) => admin.join(native_path(trim_newlines(&bytes))?),
        None => admin,
    };
    let mut pending = vec![common.join("objects")];
    let mut seen = HashSet::new();
    while let Some(path) = pending.pop() {
        let Some(objects) = check_path(&path, source, marker)? else {
            continue;
        };
        if !seen.insert(objects.clone()) {
            continue;
        }
        let file = objects.join("info/alternates");
        let Some(bytes) = read_pointer(&file, source, marker)? else {
            continue;
        };
        for line in bytes.split(|&byte| byte == b'\n') {
            if line.is_empty() || line.starts_with(b"#") {
                continue;
            }
            // Relative entries start at the object directory, not info/.
            let decoded;
            let entry = if line.starts_with(b"\"") {
                decoded =
                    unquote(line).with_context(|| format!("invalid Git alternate at {file:?}"))?;
                decoded.as_slice()
            } else {
                line
            };
            pending.push(objects.join(native_path(entry)?));
        }
    }
    Ok(())
}

// Alternates can use Git's C-style quoting, including octal path bytes.
fn unquote(line: &[u8]) -> Result<Vec<u8>> {
    let mut bytes = line[1..].iter();
    let mut out = Vec::new();
    while let Some(&byte) = bytes.next() {
        match byte {
            b'"' => {
                // Git can read a second path after a closing quote. Never
                // silently discard a possible dependency on the same line.
                ensure!(
                    matches!(bytes.as_slice(), [] | [b'\r']),
                    "unexpected text after quote"
                );
                return Ok(out);
            }
            b'\\' => out.push(match *bytes.next().context("missing escape")? {
                b'a' => 7,
                b'b' => 8,
                b't' => b'\t',
                b'n' => b'\n',
                b'v' => 11,
                b'f' => 12,
                b'r' => b'\r',
                c @ (b'\\' | b'"') => c,
                c @ b'0'..=b'3' => {
                    let mut value = c - b'0';
                    for _ in 0..2 {
                        let digit = *bytes
                            .next()
                            .filter(|c| matches!(c, b'0'..=b'7'))
                            .context("invalid octal escape")?;
                        value = value * 8 + (digit - b'0');
                    }
                    value
                }
                _ => bail!("invalid escape"),
            }),
            c => out.push(c),
        }
    }
    bail!("unterminated quote")
}
