use super::{EditError, Result, random_id};
use rustix::fd::OwnedFd;
use rustix::fs::{self, AtFlags, FileType, FlockOperation, Mode, OFlags, RenameFlags, Stat};
use rustix::io::Errno;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub(super) const MAX_SOURCE_BYTES: usize = 256 * 1024;
const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const READ: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    device: u64,
    inode: u64,
    uid: u32,
    gid: u32,
    mode: Mode,
}

impl Stamp {
    fn new(stat: Stat) -> Self {
        #[allow(clippy::unnecessary_cast)]
        Self {
            device: stat.st_dev as u64,
            inode: stat.st_ino as u64,
            uid: stat.st_uid,
            gid: stat.st_gid,
            mode: Mode::from_raw_mode(stat.st_mode),
        }
    }
}

pub(super) struct Worktree {
    root: OwnedFd,
    path: PathBuf,
    pub stamp: Stamp,
}

impl Worktree {
    pub fn open(path: &Path) -> Result<Self> {
        let root = fs::open(path, DIR, Mode::empty()).map_err(EditError::io)?;
        let git = fs::statat(&root, ".git", AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| EditError::invalid("expected a Git worktree root"))?;
        if !matches!(
            FileType::from_raw_mode(git.st_mode),
            FileType::Directory | FileType::RegularFile
        ) {
            return Err(EditError::invalid("expected a Git worktree root"));
        }
        let stamp = Stamp::new(fs::fstat(&root).map_err(EditError::io)?);
        Ok(Self {
            root,
            path: path.to_owned(),
            stamp,
        })
    }

    fn locate<'path>(&self, path: &'path str) -> Result<(OwnedFd, &'path str)> {
        if path.len() > 4096
            || path.contains(['\\', '\0'])
            || path
                .split('/')
                .any(|part| part.is_empty() || part.starts_with('.'))
        {
            return Err(EditError::invalid(
                "expected a worktree-relative path without hidden or traversal components",
            ));
        }
        let mut components = path.rsplitn(2, '/');
        let name = components.next().expect("nonempty path");
        let mut parent = fs::openat(&self.root, ".", DIR, Mode::empty()).map_err(EditError::io)?;
        if let Some(prefix) = components.next() {
            for component in prefix.split('/') {
                parent =
                    fs::openat(&parent, component, DIR, Mode::empty()).map_err(EditError::io)?;
                match fs::statat(&parent, ".git", AtFlags::SYMLINK_NOFOLLOW) {
                    Err(Errno::NOENT) => (),
                    Ok(_) => {
                        return Err(EditError::invalid(
                            "nested Git worktrees are outside this repository scope",
                        ));
                    }
                    Err(error) => return Err(EditError::io(error)),
                }
            }
        }
        if Stamp::new(fs::fstat(&parent).map_err(EditError::io)?).device != self.stamp.device {
            return Err(EditError::invalid(
                "source must be on the worktree filesystem",
            ));
        }
        Ok((parent, name))
    }

    pub fn read(&self, path: &str) -> Result<(String, Stamp, Stamp)> {
        let (parent, name) = self.locate(path)?;
        let (source, stamp) = read(&parent, name)?;
        let parent_stamp = Stamp::new(fs::fstat(&parent).map_err(EditError::io)?);
        Ok((source, stamp, parent_stamp))
    }

    pub fn exchange(
        &self,
        path: &str,
        parent_stamp: Stamp,
        stamp: Stamp,
        expected: &str,
        replacement: &str,
    ) -> Result<(Stamp, Option<String>)> {
        fs::flock(&self.root, FlockOperation::NonBlockingLockExclusive).map_err(EditError::io)?;
        let (directory, name) = self.locate(path).map_err(EditError::into_stale)?;
        if !self.matches_directory(path, parent_stamp)
            || !matches(&directory, name, stamp, expected)
        {
            return Err(EditError::stale(
                "source or parent directory changed since the edit was prepared",
            ));
        }

        let mut staged = Stage {
            directory: &directory,
            name: format!(".cgrx-native-edit-{}.tmp", random_id()?),
            remove_on_drop: false,
        };
        let mut file = File::from(
            fs::openat(
                &directory,
                staged.name.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(EditError::io)?,
        );
        staged.remove_on_drop = true;
        let staged_stamp = Stamp::new(fs::fstat(&file).map_err(EditError::io)?);
        if (stamp.uid, stamp.gid) != (staged_stamp.uid, staged_stamp.gid) {
            return Err(EditError::invalid(
                "atomic replacement would change source ownership",
            ));
        }
        file.write_all(replacement.as_bytes())
            .map_err(EditError::io)?;
        fs::fchmod(&file, stamp.mode).map_err(EditError::io)?;
        file.sync_all().map_err(EditError::io)?;
        let staged_stamp = Stamp::new(fs::fstat(&file).map_err(EditError::io)?);
        if !self.matches_directory(path, parent_stamp)
            || !matches(&directory, name, stamp, expected)
            || !matches(&directory, &staged.name, staged_stamp, replacement)
        {
            return Err(EditError::stale(
                "source or staged file changed before publication",
            ));
        }

        // The displaced file remains available until its identity and bytes have been checked.
        staged.swap(name)?;
        staged.remove_on_drop = false;
        let replacement_intact = matches(&directory, name, staged_stamp, replacement);
        if !replacement_intact
            || !matches(&directory, &staged.name, stamp, expected)
            || !self.matches_directory(path, parent_stamp)
        {
            if replacement_intact
                && staged.swap(name).is_ok()
                && matches(&directory, &staged.name, staged_stamp, replacement)
            {
                staged.remove_on_drop = true;
                return Err(EditError::stale(
                    "source changed during publication; the displaced entry was restored",
                ));
            }
            return Err(EditError::recovery(format!(
                "concurrent filesystem change; inspect {path} and adjacent {}",
                staged.name
            )));
        }

        let cleanup = fs::unlinkat(&directory, staged.name.as_str(), AtFlags::empty());
        let sync = fs::fsync(&directory);
        let warning = match (cleanup, sync) {
            (Ok(()), Ok(())) => None,
            (cleanup, sync) => Some(format!(
                "published {path}; cleanup of {}: {cleanup:?}; directory sync: {sync:?}",
                staged.name
            )),
        };
        Ok((staged_stamp, warning))
    }

    fn matches_directory(&self, path: &str, stamp: Stamp) -> bool {
        let current_root = fs::open(&self.path, DIR, Mode::empty()).and_then(fs::fstat);
        current_root.is_ok_and(|stat| Stamp::new(stat) == self.stamp)
            && self
                .locate(path)
                .ok()
                .and_then(|(parent, _)| fs::fstat(parent).ok())
                .is_some_and(|stat| Stamp::new(stat) == stamp)
    }
}

fn matches(parent: &OwnedFd, name: &str, stamp: Stamp, expected: &str) -> bool {
    read(parent, name).is_ok_and(|(source, actual)| stamp == actual && source == expected)
}

fn read(parent: &OwnedFd, name: &str) -> Result<(String, Stamp)> {
    let file = File::from(fs::openat(parent, name, READ, Mode::empty()).map_err(EditError::io)?);
    let stat = fs::fstat(&file).map_err(EditError::io)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || stat.st_nlink != 1
        || stat.st_size > MAX_SOURCE_BYTES as _
    {
        return Err(EditError::invalid(
            "source must be a singly linked regular file up to 256 KiB",
        ));
    }
    let stamp = Stamp::new(stat);
    if stamp.mode.intersects(Mode::SUID | Mode::SGID | Mode::SVTX) {
        return Err(EditError::invalid(
            "special file permissions are unsupported",
        ));
    }
    let mut attributes = [0; 1024];
    let count = fs::flistxattr(&file, &mut attributes[..]).map_err(EditError::io)?;
    if count != 0
        && !(cfg!(target_os = "macos") && &attributes[..count] == b"com.apple.provenance\0")
    {
        return Err(EditError::invalid(
            "atomic replacement could discard extended attributes",
        ));
    }
    #[cfg(target_os = "macos")]
    check_acl(&file)?;
    let mut source = String::new();
    file.take((MAX_SOURCE_BYTES + 1) as u64)
        .read_to_string(&mut source)
        .map_err(EditError::io)?;
    if source.len() > MAX_SOURCE_BYTES {
        return Err(EditError::invalid("source exceeds 256 KiB"));
    }
    Ok((source, stamp))
}

#[cfg(target_os = "macos")]
fn check_acl(file: &File) -> Result<()> {
    use std::{ffi::c_void, os::fd::AsRawFd};

    const ACL_TYPE_EXTENDED: i32 = 0x100;
    unsafe extern "C" {
        fn acl_get_fd_np(fd: i32, acl_type: i32) -> *mut c_void;
        fn acl_free(acl: *mut c_void) -> i32;
    }
    // The descriptor stays open through the call; non-null results are owned by this scope.
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if !acl.is_null() {
        unsafe { acl_free(acl) };
        return Err(EditError::invalid(
            "atomic replacement could discard a source ACL",
        ));
    }
    let error = std::io::Error::last_os_error();
    if error.kind() != std::io::ErrorKind::NotFound {
        return Err(EditError::io(error));
    }
    Ok(())
}

struct Stage<'a> {
    directory: &'a OwnedFd,
    name: String,
    remove_on_drop: bool,
}

impl Stage<'_> {
    fn swap(&self, name: &str) -> Result<()> {
        fs::renameat_with(
            self.directory,
            &self.name,
            self.directory,
            name,
            RenameFlags::EXCHANGE,
        )
        .map_err(EditError::io)
    }
}

impl Drop for Stage<'_> {
    fn drop(&mut self) {
        if self.remove_on_drop {
            let _ = fs::unlinkat(self.directory, self.name.as_str(), AtFlags::empty());
        }
    }
}
