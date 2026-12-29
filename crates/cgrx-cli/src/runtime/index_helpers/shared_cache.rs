use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use super::{EXTRACTION_REVISION, git_bytes};

pub(in crate::runtime) struct Cache(PathBuf);

impl Cache {
    pub(in crate::runtime) fn maintain(&self) {
        let Some(mib) =
            std::env::var("CGRX_SHARED_CACHE_MIB").map_or(Some(1024), |v| v.parse::<u64>().ok())
        else {
            return;
        };
        self.prune(mib.saturating_mul(1024 * 1024));
    }

    fn prune(&self, budget: u64) {
        let directory = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
        if !directory(&self.0) {
            return;
        }
        let mut dirs = vec![self.0.join("graphs")];
        let facts = self.0.join("facts");
        if directory(&facts)
            && let Ok(entries) = fs::read_dir(facts)
        {
            dirs.extend(
                entries
                    .flatten()
                    .filter(|e| hex(&e.file_name(), 2))
                    .map(|e| e.path()),
            );
        }
        let mut files = Vec::new();
        let mut total = 0u64;
        for dir in dirs {
            if !directory(&dir) {
                continue;
            }
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten().filter(|e| hex(&e.file_name(), 64)) {
                let Ok(m) = fs::symlink_metadata(entry.path()) else {
                    continue;
                };
                if m.is_file() {
                    total = total.saturating_add(m.len());
                    files.push((m.modified().ok(), m.len(), entry.path()));
                }
            }
        }
        if total <= budget {
            return;
        }
        files.sort_unstable();
        for (_, bytes, path) in files {
            if total <= budget {
                break;
            }
            if fs::remove_file(path).is_ok() {
                total = total.saturating_sub(bytes)
            }
        }
    }
    pub(super) fn for_repo(root: &Path) -> Option<Self> {
        Some(Self::new(&Self::git_dir(root, "--git-common-dir")?))
    }

    pub(super) fn new(common: &Path) -> Self {
        Self(common.join(format!("cgrx-cache-v1-{EXTRACTION_REVISION}")))
    }

    pub(super) fn for_worktree(root: &Path) -> Option<Self> {
        let admin = Self::git_dir(root, "--git-dir")?;
        Some(Self(
            admin.join(format!("cgrx-compiler-v1-{EXTRACTION_REVISION}")),
        ))
    }

    pub(super) fn compiler_key(&self, root: &Path, tree: &str, hash: super::Hash32) -> PathBuf {
        let mut key = blake3::Hasher::new();
        key.update(&hash.0);
        key.update(tree.as_bytes());
        key.update(root.as_os_str().as_encoded_bytes());
        self.0.join("graphs").join(key.finalize().to_hex().as_str())
    }

    fn entry_dir(&self, path: &Path, create: bool) -> io::Result<()> {
        let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let relative = directory
            .strip_prefix(&self.0)
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        let mut parent = self.0.clone();
        for component in std::iter::once(None).chain(relative.components().map(Some)) {
            if let Some(std::path::Component::Normal(name)) = component {
                parent.push(name);
            } else if component.is_some() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            if create {
                let mut builder = fs::DirBuilder::new();
                #[cfg(unix)]
                std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
                match builder.create(&parent) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
            }
            if !fs::symlink_metadata(&parent)?.is_dir() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        Ok(())
    }

    fn git_dir(root: &Path, flag: &str) -> Option<PathBuf> {
        let output = git_bytes(root, &["rev-parse", "--path-format=absolute", flag]).ok()?;
        let path = Path::new(std::str::from_utf8(output.strip_suffix(b"\n")?).ok()?);
        if !path.is_absolute() {
            return None;
        }
        path.canonicalize().ok()
    }

    pub(super) fn graph_key(&self, revision: &str) -> PathBuf {
        self.0
            .join("graphs")
            .join(blake3::hash(revision.as_bytes()).to_hex().as_str())
    }

    pub(in crate::runtime) fn parse_key(&self, path: &str, hash: blake3::Hash) -> PathBuf {
        // Extracted node IDs and source ranges embed the repository-relative path.
        let mut key = blake3::Hasher::new();
        key.update(hash.as_bytes());
        key.update(path.as_bytes());
        let key = key.finalize().to_hex();
        self.0
            .join("facts")
            .join(&key.as_str()[..2])
            .join(key.as_str())
    }

    pub(in crate::runtime) fn read(&self, path: &Path) -> Option<Vec<u8>> {
        self.entry_dir(path, false).ok()?;
        if !fs::symlink_metadata(path).ok()?.is_file() {
            return None;
        }
        let mut file = fs::File::open(path).ok()?;
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut bytes).ok()?;
        let payload_len = bytes.len().checked_sub(blake3::OUT_LEN)?;
        if blake3::hash(&bytes[..payload_len]).as_bytes() != &bytes[payload_len..] {
            return None;
        }
        bytes.truncate(payload_len);
        // Coarsen recency to avoid a metadata write on every warm access.
        if file
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() >= 3600)
        {
            let _ = file.set_modified(std::time::SystemTime::now());
        }
        Some(bytes)
    }

    pub(in crate::runtime) fn write(&self, path: &Path, bytes: &[u8]) {
        // Writers in separate worktrees publish complete entries with one rename.
        let publish = || -> std::io::Result<()> {
            let directory = path.parent().expect("cache entries have parents");
            self.entry_dir(path, true)?;
            let mut temp = tempfile::NamedTempFile::new_in(directory)?;
            temp.write_all(bytes)?;
            temp.write_all(blake3::hash(bytes).as_bytes())?;
            temp.persist(path)?;
            Ok(())
        };
        let _ = publish();
    }
}

fn hex(name: &std::ffi::OsStr, len: usize) -> bool {
    name.len() == len && name.as_encoded_bytes().iter().all(u8::is_ascii_hexdigit)
}

#[test]
fn cache_limit_keeps_recent_entries_and_ignores_unrelated_files() {
    let temp = tempfile::tempdir().unwrap();
    let cache = Cache::new(temp.path());
    let old = cache.graph_key("a");
    let recent = cache.parse_key("f", blake3::hash(b"y"));
    cache.write(&old, b"x");
    cache.write(&recent, b"y");
    fs::File::open(&old)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let other = old.with_file_name("user");
    fs::write(&other, b"ignore").unwrap();
    cache.prune(33);
    assert!(!old.exists());
    assert!(recent.exists() && other.exists());
}

#[cfg(unix)]
#[test]
fn cache_does_not_follow_symlinked_entry_paths() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let cache = Cache::new(parent.path());
    let unrelated = Cache::new(external.path());
    let existing = unrelated.graph_key("old");
    unrelated.write(&existing, b"outside");
    let graph = cache.graph_key("old");
    fs::create_dir(&cache.0).unwrap();
    symlink(existing.parent().unwrap(), graph.parent().unwrap()).unwrap();
    assert!(cache.read(&graph).is_none());
    cache.write(&graph, b"overwrite");
    assert_eq!(
        unrelated.read(&existing).as_deref(),
        Some(b"outside".as_slice())
    );

    fs::remove_file(graph.parent().unwrap()).unwrap();
    fs::create_dir(graph.parent().unwrap()).unwrap();
    symlink(&existing, &graph).unwrap();
    assert!(cache.read(&graph).is_none());
    cache.write(&graph, b"local");
    assert_eq!(cache.read(&graph).as_deref(), Some(b"local".as_slice()));
    assert_eq!(
        unrelated.read(&existing).as_deref(),
        Some(b"outside".as_slice())
    );
}
