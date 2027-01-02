//! Small Unix filesystem boundary: nonblocking regular-file opens and metadata policy.

use super::Error;
use crate::recovery::catalog::NamedVersion;
use nix::{libc, sys::statvfs::fstatvfs};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Descriptors that opening a document leaves free, so that saving, search,
/// the catalog and Quit still work in a process that can open no more tabs.
const SPARE_DESCRIPTORS: u64 = 32;

/// Refuse to open another document, with the system's own "Too many open
/// files", when fewer than [`SPARE_DESCRIPTORS`] are free.
///
/// The open descriptors are counted, not probed: taking the spare ones even
/// briefly could fail a save running in another thread. A system that does
/// not list them is not checked, and an open then fails when none is left.
pub(super) fn check_descriptors() -> io::Result<()> {
    use nix::sys::resource::{Resource::RLIMIT_NOFILE, getrlimit};
    let Ok(open) = fs::read_dir("/dev/fd") else {
        return Ok(());
    };
    let (limit, _) = getrlimit(RLIMIT_NOFILE)?;
    if (open.count() as u64).saturating_add(SPARE_DESCRIPTORS) > limit {
        return Err(io::Error::from_raw_os_error(libc::EMFILE));
    }
    Ok(())
}

/// Whether a file could not be opened because this program or the system has too many
/// open at the moment.
pub(crate) fn is_short_of_files(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::EMFILE | libc::ENFILE))
}

/// Whether `path` is the file that `file` holds open. A path that cannot be
/// looked at is not.
pub(super) fn is_named(path: &Path, file: &File) -> bool {
    let (Ok(named), Ok(held)) = (fs::symlink_metadata(path), file.metadata()) else {
        return false;
    };
    (named.dev(), named.ino()) == (held.dev(), held.ino())
}

/// How much a working file may get before its writer waits for the disk.
pub(super) const UNSYNCED_BYTES: u64 = 8 << 20;

/// How much less than that may be left in the working files of all documents
/// together. An ordinary Replace Next stays below it.
pub(super) const LEFT_BYTES: u64 = 64 << 20;

/// What a worker has written to a working file that the disk may not have yet.
///
/// Linux counts it as memory of ede, and kills ede when a limit (of a container,
/// of a service) is reached before the disk has taken enough. No other system
/// needs the wait, and it is much slower on macOS, where a sync also empties
/// the disk's own cache.
#[derive(Debug, Default)]
pub(crate) struct Unsynced(u64);
impl Unsynced {
    /// Count `bytes` that were written to `file`, and wait for the disk each
    /// time that [`UNSYNCED_BYTES`] have come together.
    ///
    /// An error is about all that was written to `file` until now, and is
    /// reported once: what the disk did not take reads as zeros later.
    pub(crate) fn wrote(
        &mut self,
        bytes: u64,
        file: &File,
        faults: Option<&dyn super::FaultInjector>,
    ) -> io::Result<()> {
        if !cfg!(target_os = "linux") {
            return Ok(());
        }
        self.0 += bytes;
        if self.0 >= UNSYNCED_BYTES {
            if let Some(faults) = faults {
                faults.check(super::IoPoint::Sync)?;
            }
            file.sync_data()?;
            self.0 = 0;
        }
        Ok(())
    }

    /// How much that is now, which is less than [`UNSYNCED_BYTES`]. Nothing where
    /// no one waits for it.
    pub(super) fn bytes(&self) -> u64 {
        self.0
    }
}

/// Give what was written to `file` to the disk, and wait for that. On macOS the
/// disk can still have it in its cache, which [`File::sync_all`] on any file
/// empties. That takes long, so many files need it once.
pub(super) fn pass_to_disk(file: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    return Ok(nix::unistd::fsync(file)?);
    #[cfg(not(target_os = "macos"))]
    file.sync_data()
}

/// Wait until the disk has this file, and that it is the one at `path`.
pub(super) fn confirm(
    file: &File,
    path: &Path,
    faults: Option<&dyn super::FaultInjector>,
) -> io::Result<()> {
    if let Some(faults) = faults {
        faults.check(super::IoPoint::DirectorySync)?;
    }
    file.sync_all()?;
    let parent = path.parent().unwrap_or(Path::new("/"));
    File::open(parent)?.sync_all()
}

/// Copy a captured immutable prefix without holding an owner or shared cache
/// lock, and tell what of it the disk may not have yet.
pub(super) fn copy_prefix(
    input: &File,
    output: &File,
    length: u64,
    buffer: &mut [u8],
    cancel: &super::Cancellation,
    faults: Option<&dyn super::FaultInjector>,
) -> Result<Unsynced, Error> {
    let mut unsynced = Unsynced::default();
    let mut offset = 0;
    while offset < length {
        cancel.check()?;
        let count = (length - offset).min(buffer.len() as u64) as usize;
        if let Some(faults) = faults {
            faults.check(super::IoPoint::Read)?;
        }
        input.read_exact_at(&mut buffer[..count], offset)?;
        if let Some(faults) = faults {
            faults.check(super::IoPoint::Write)?;
        }
        output.write_all_at(&buffer[..count], offset)?;
        unsynced.wrote(count as u64, output, faults)?;
        offset += count as u64;
    }
    output.set_len(length)?;
    Ok(unsynced)
}

/// File identity and observed version; contents are additionally compared on save.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Version {
    pub dev: u64,
    pub ino: u64,
    pub len: u64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub links: u64,
    pub(super) modified: (i64, i64),
    pub(super) changed: (i64, i64),
    flags: u32,
}
impl Version {
    /// A pinned immutable object may be unlinked after another checkpoint wins.
    pub(super) fn same_immutable_content(&self, prior: &Self) -> bool {
        self.same_object(prior) && self.len == prior.len && self.modified == prior.modified
    }

    /// Capture nanosecond version information without relying on atime.
    pub fn of(metadata: &Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            len: metadata.len(),
            mode: metadata.mode(),
            uid: metadata.uid(),
            gid: metadata.gid(),
            links: metadata.nlink(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            flags: flags(metadata),
        }
    }
    /// What a server says about one of its files. It has no numbers that tell
    /// one file from another, and its times are whole seconds.
    pub(super) fn on_server(file: &crate::ssh::files::Attributes) -> Self {
        Self::noted(
            file.size.unwrap_or_default(),
            file.mode.unwrap_or_default(),
            file.owner.unwrap_or((u32::MAX, u32::MAX)),
            file.times.map_or(-1, |(_, changed)| changed.into()),
        )
    }
    /// The same from what was noted of an earlier answer.
    pub(super) fn noted(len: u64, mode: u32, (uid, gid): (u32, u32), modified: i64) -> Self {
        Self {
            dev: 0,
            ino: 0,
            len,
            mode,
            uid,
            gid,
            links: 1,
            modified: (modified, 0),
            changed: (0, 0),
            flags: 0,
        }
    }
    /// Whether the file was last changed longer ago than `time`. Nothing but a change sets
    /// this time of a file, unlike that of its text. A server does not tell it.
    pub(super) fn is_older_than(&self, time: Duration) -> bool {
        let (Ok(seconds), Ok(nanos)) = (self.changed.0.try_into(), self.changed.1.try_into())
        else {
            return false;
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        // It is in the future when the clock of the disk is ahead. That says nothing.
        let age = now
            .unwrap_or_default()
            .checked_sub(Duration::new(seconds, nanos));
        self.changed != (0, 0) && age.is_some_and(|age| age >= time)
    }
    /// When the file of a server was changed, in seconds since 1970. It is -1
    /// when the server does not say.
    pub(super) fn modified_on_server(&self) -> i64 {
        self.modified.0
    }
    /// What is stored of it in the profile.
    pub(super) fn named(&self) -> NamedVersion {
        NamedVersion {
            device: self.dev,
            inode: self.ino,
            len: self.len,
            modified: (self.modified.0, self.modified.1 as u32),
            changed: (self.changed.0, self.changed.1 as u32),
        }
    }
    /// Whether two observations refer to the same filesystem object.
    pub fn same_object(&self, other: &Self) -> bool {
        self.dev == other.dev && self.ino == other.ino
    }
    /// Whether length or modification time warrants rechecking a follower's witness.
    pub(crate) fn content_changed(&self, other: &Self) -> bool {
        self.len != other.len || self.modified != other.modified
    }
    /// Publication may update ctime; all other captured output fields must stay unchanged.
    pub fn unchanged_after_rename(&self, before: &Self) -> bool {
        self.same_object(before)
            && self.len == before.len
            && self.mode == before.mode
            && self.uid == before.uid
            && self.gid == before.gid
            && self.links == before.links
            && self.modified == before.modified
            && self.flags == before.flags
    }
}
/// macOS file flags are metadata that atomic replacement must not silently drop.
#[cfg(target_os = "macos")]
fn flags(metadata: &Metadata) -> u32 {
    std::os::macos::fs::MetadataExt::st_flags(metadata)
}
/// Linux inode flags are queried separately before replacing an existing target.
#[cfg(target_os = "linux")]
fn flags(_: &Metadata) -> u32 {
    0
}

/// Open without FIFO blocking, then validate descriptor and resolved pathname identity.
pub(super) fn open(path: &Path) -> Result<(File, PathBuf, Version), Error> {
    let (file, version) = open_regular(path)?;
    let resolved = fs::canonicalize(path)?;
    if Version::of(&fs::metadata(&resolved)?) != version {
        return Err(Error::SourceChanged);
    }
    Ok((file, resolved, version))
}

/// A growing follower requires descriptor identity but accepts changing length and mtime.
pub(crate) fn open_regular(path: &Path) -> Result<(File, Version), Error> {
    if !fs::metadata(path)?.is_file() {
        return Err(Error::UnsupportedType);
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(Error::UnsupportedType);
    }
    let version = Version::of(&metadata);
    if !Version::of(&fs::metadata(path)?).same_object(&version) {
        return Err(Error::SourceChanged);
    }
    Ok((file, version))
}
/// What stays free at least beside a working file. The saved list and the user's own
/// files ask for less, so that both can still be written when the next letter is refused.
const LEAST: u64 = 8 << 20;
/// What stays free beside a file of the user that is saved, here and on a server.
pub(super) const BESIDE_A_SAVE: u64 = 1 << 20;

/// How much stays free beside `bytes` that ede writes for itself: as much again, so that
/// it takes no more than half of what is left on a disk that is nearly full. `least` is
/// for what has to be written after that, and `most` is enough beside large files.
pub(crate) fn headroom(bytes: u64, least: u64, most: u64) -> u64 {
    bytes.max(least).min(most)
}

/// Check that a working file can grow by `bytes` and leaves enough free, at `most` that
/// much. `before` is what the same piece of work has written already: what it writes in
/// small steps counts as a whole.
pub(super) fn reserve(file: &File, before: u64, bytes: u64, most: u64) -> Result<(), Error> {
    has_room(
        file,
        bytes,
        headroom(before.saturating_add(bytes), LEAST, most),
    )
}

/// Check that there is room for `bytes` and, beside them, `headroom`.
pub(super) fn has_room(file: &File, bytes: u64, headroom: u64) -> Result<(), Error> {
    let free = free_space(file)?;
    if free
        < bytes
            .checked_add(headroom)
            .ok_or(Error::ResourceLimit("disk estimate overflow"))?
    {
        return Err(Error::ResourceLimit("insufficient working disk space"));
    }
    Ok(())
}
/// Bytes an unprivileged writer may still use on `file`'s file system.
fn free_space(file: &File) -> io::Result<u64> {
    #[cfg(test)]
    if let Some(free) = free_space_override::free(file) {
        return Ok(free);
    }
    let stat = fstatvfs(file)?;
    #[cfg(target_os = "macos")]
    let free = u64::from(stat.blocks_available()).saturating_mul(stat.fragment_size());
    #[cfg(target_os = "linux")]
    let free = stat.blocks_available().saturating_mul(stat.fragment_size());
    Ok(free)
}

/// Attempt a private filesystem clone. Unsupported clones use the portable copy path.
#[cfg(target_os = "macos")]
pub(super) fn clone_file(source: &File, path: &Path) -> Result<Option<File>, Error> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let path_c = CString::new(path.as_os_str().as_bytes()).map_err(|_| Error::InvalidRange)?;
    // SAFETY: source is live, path is NUL terminated, and AT_FDCWD accepts absolute paths.
    let result =
        unsafe { libc::fclonefileat(source.as_raw_fd(), libc::AT_FDCWD, path_c.as_ptr(), 0) };
    if result != 0 {
        return Ok(None);
    }
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(Some(file))
}
/// Linux FICLONE preserves independent inodes; fallback never uses a hard link.
#[cfg(target_os = "linux")]
pub(super) fn clone_file(source: &File, path: &Path) -> Result<Option<File>, Error> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    // SAFETY: both descriptors are live regular files; FICLONE takes the source FD value.
    if unsafe { libc::ioctl(file.as_raw_fd(), libc::FICLONE, source.as_raw_fd()) } == 0 {
        return Ok(Some(file));
    }
    drop(file);
    fs::remove_file(path)?;
    Ok(None)
}
/// Reject metadata we cannot yet preserve, before any destination publication.
pub(super) fn replaceable(file: &File, version: &Version) -> Result<(), Error> {
    if version.links != 1 {
        return Err(Error::SaveAsRequired("multiple hard links"));
    }
    if version.mode & 0o7000 != 0 || version.flags != 0 {
        return Err(Error::SaveAsRequired("special permissions or flags"));
    }
    if unsupported_xattrs(file)? || acl(file)? || inode_flags(file)? {
        return Err(Error::SaveAsRequired(
            "extended attributes, ACLs or filesystem flags",
        ));
    }
    Ok(())
}
/// Check all xattr names without allocating an unbounded list (also detects Linux ACLs).
#[cfg(target_os = "linux")]
fn extended(file: &File) -> Result<bool, Error> {
    #[cfg(target_os = "macos")]
    // SAFETY: null/zero requests only the size; descriptor remains live.
    let size = unsafe { libc::flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0, 0) };
    #[cfg(target_os = "linux")]
    // SAFETY: null/zero requests only the size; descriptor remains live.
    let size = unsafe { libc::flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0) };
    if size >= 0 {
        return Ok(size != 0);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ENOTSUP) {
        return Ok(false);
    }
    Err(error.into())
}
/// Linux ACLs are xattrs, already inspected above.
#[cfg(target_os = "linux")]
fn acl(_: &File) -> Result<bool, Error> {
    Ok(false)
}
/// Darwin exposes ACLs separately from xattrs. Use the platform ACL API read-only.
#[cfg(target_os = "macos")]
fn acl(file: &File) -> Result<bool, Error> {
    use std::ffi::{c_int, c_void};
    unsafe extern "C" {
        fn acl_get_fd_np(fd: c_int, kind: c_int) -> *mut c_void;
        fn acl_get_entry(acl: *mut c_void, entry: c_int, out: *mut *mut c_void) -> c_int;
        fn acl_free(acl: *mut c_void) -> c_int;
    }
    // SAFETY: live descriptor; Darwin ACL_TYPE_EXTENDED is 0x100.
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), 0x100) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(false);
        }
        return Err(error.into());
    }
    let mut entry = std::ptr::null_mut();
    // SAFETY: acl is owned and valid until freed; ACL_FIRST_ENTRY is zero.
    let result = unsafe { acl_get_entry(acl, 0, &mut entry) };
    let error = io::Error::last_os_error();
    // SAFETY: release exactly the ACL returned above, after the last access.
    unsafe {
        acl_free(acl);
    }
    // Darwin returns 0 for success and -1/EINVAL when the ACL has no entries.
    if result == 0 {
        return Ok(true);
    }
    if error.raw_os_error() == Some(libc::EINVAL) {
        return Ok(false);
    }
    Err(error.into())
}
/// Darwin flags are included in Version.
#[cfg(target_os = "macos")]
fn inode_flags(_: &File) -> Result<bool, Error> {
    Ok(false)
}
/// Detect Linux inode flags that atomic replacement would discard.
#[cfg(target_os = "linux")]
fn inode_flags(file: &File) -> Result<bool, Error> {
    let mut flags: libc::c_long = 0;
    // FS_IOC_GETFLAGS encodes a long-sized output, despite commonly returning 32 bits.
    const GETFLAGS: libc::c_ulong =
        0x8000_6601 | ((std::mem::size_of::<libc::c_long>() as libc::c_ulong) << 16);
    // SAFETY: ioctl writes at most one c_long into a valid live local allocation.
    let result = unsafe { libc::ioctl(file.as_raw_fd(), GETFLAGS, &mut flags) };
    if result == 0 {
        // EXTENTS is a storage-layout detail, not user metadata to preserve.
        return Ok(flags & !0x0008_0000 != 0);
    }
    let error = io::Error::last_os_error();
    if matches!(error.raw_os_error(), Some(libc::ENOTTY | libc::EOPNOTSUPP)) {
        return Ok(false);
    }
    Err(error.into())
}
/// Preserve and verify ownership and ordinary mode bits on private save output.
pub(super) fn preserve(original: &File, file: &File, version: &Version) -> Result<(), Error> {
    copy_xattrs(original, file)?;
    let current = Version::of(&file.metadata()?);
    if current.uid != version.uid || current.gid != version.gid {
        // SAFETY: live descriptor and numeric owner/group from the accepted target.
        if unsafe { libc::fchown(file.as_raw_fd(), version.uid, version.gid) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    file.set_permissions(fs::Permissions::from_mode(version.mode & 0o777))?;
    let current = Version::of(&file.metadata()?);
    if current.uid != version.uid
        || current.gid != version.gid
        || current.mode & 0o777 != version.mode & 0o777
    {
        return Err(Error::SaveAsRequired(
            "unable to preserve ownership or permissions",
        ));
    }
    Ok(())
}

/// Linux ACLs/xattrs require a later preservation adapter; reject before publication.
#[cfg(target_os = "linux")]
fn unsupported_xattrs(file: &File) -> Result<bool, Error> {
    extended(file)
}
/// Darwin xattrs are supported only within a bounded, verified native-copy envelope.
#[cfg(target_os = "macos")]
fn unsupported_xattrs(file: &File) -> Result<bool, Error> {
    xattrs(file).map(|_| false)
}
/// Linux metadata policy currently accepts only files without xattrs.
#[cfg(target_os = "linux")]
fn copy_xattrs(original: &File, _: &File) -> Result<(), Error> {
    if extended(original)? {
        return Err(Error::SaveAsRequired("extended attributes"));
    }
    Ok(())
}
#[cfg(target_os = "macos")]
type Xattrs = std::collections::BTreeMap<Vec<u8>, Vec<u8>>;

/// Bounded Darwin xattr snapshot. Names and values together may not exceed 64 KiB.
#[cfg(target_os = "macos")]
fn xattrs(file: &File) -> Result<Xattrs, Error> {
    use std::ffi::CString;
    const LIMIT: usize = 64 << 10;
    // SAFETY: null/zero requests the size on a live descriptor.
    let length = unsafe { libc::flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0, 0) };
    if length < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if length as usize > LIMIT {
        return Err(Error::SaveAsRequired("extended metadata exceeds 64 KiB"));
    }
    let mut names = vec![0u8; length as usize];
    // SAFETY: names has exactly the allocation passed to the OS.
    let count =
        unsafe { libc::flistxattr(file.as_raw_fd(), names.as_mut_ptr().cast(), names.len(), 0) };
    if count < 0 {
        return Err(io::Error::last_os_error().into());
    }
    names.truncate(count as usize);
    let mut result = std::collections::BTreeMap::new();
    let mut total = names.len();
    for name in names.split(|&b| b == 0).filter(|name| !name.is_empty()) {
        let c_name = CString::new(name).map_err(|_| Error::CorruptStorage)?;
        // SAFETY: NUL-terminated name and live descriptor; null/zero queries size.
        let size = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                c_name.as_ptr(),
                std::ptr::null_mut(),
                0,
                0,
                0,
            )
        };
        if size < 0 {
            return Err(io::Error::last_os_error().into());
        }
        total = total
            .checked_add(size as usize + 256)
            .ok_or(Error::ResourceLimit("metadata size overflow"))?;
        if total > LIMIT {
            return Err(Error::SaveAsRequired("extended metadata exceeds 64 KiB"));
        }
        let mut value = vec![0u8; size as usize];
        // SAFETY: value allocation and NUL-terminated name remain live throughout the call.
        let read = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                c_name.as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
                0,
                0,
            )
        };
        if read < 0 {
            return Err(io::Error::last_os_error().into());
        }
        value.truncate(read as usize);
        result.insert(name.to_vec(), value);
    }
    Ok(result)
}
/// The name of the provenance attribute macOS can attach when creating a file.
#[cfg(target_os = "macos")]
const PROVENANCE: &[u8] = b"com.apple.provenance";

/// Verify exact source metadata, allowing the staged file's own pre-copy provenance.
#[cfg(target_os = "macos")]
fn copied_xattrs_match(
    source: &Xattrs,
    mut staged: Xattrs,
    staged_provenance: Option<&[u8]>,
) -> bool {
    if !source.contains_key(PROVENANCE)
        && staged
            .get(PROVENANCE)
            .is_some_and(|value| Some(value.as_slice()) == staged_provenance)
    {
        staged.remove(PROVENANCE);
    }
    staged == *source
}

/// Copy macOS xattrs through the native descriptor API and verify the resulting metadata.
#[cfg(target_os = "macos")]
fn copy_xattrs(original: &File, output: &File) -> Result<(), Error> {
    unsafe extern "C" {
        fn fcopyfile(
            from: libc::c_int,
            to: libc::c_int,
            state: *mut libc::c_void,
            flags: u32,
        ) -> libc::c_int;
    }
    let before = xattrs(original)?;
    // macOS can stamp the output on creation. Record that tag before the native copy.
    let staged_provenance = xattrs(output)?.remove(PROVENANCE);
    // SAFETY: live descriptors; null state requests internal temporary state; flag 4 is COPYFILE_XATTR only.
    if unsafe {
        fcopyfile(
            original.as_raw_fd(),
            output.as_raw_fd(),
            std::ptr::null_mut(),
            4,
        )
    } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    if !copied_xattrs_match(&before, xattrs(output)?, staged_provenance.as_deref())
        || xattrs(original)? != before
    {
        return Err(Error::SaveAsRequired(
            "extended metadata could not be preserved exactly",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod unsynced_tests {
    use super::*;

    /// Whoever takes over a file goes on with this count, so that it may not
    /// grow where no one waits: the first letter typed would wait then.
    #[test]
    fn less_than_a_wait_is_left() {
        let file = tempfile::tempfile().unwrap();
        let mut unsynced = Unsynced::default();
        for _ in 0..20 {
            unsynced.wrote(1 << 20, &file, None).unwrap();
            assert!(unsynced.bytes() < UNSYNCED_BYTES);
        }
        let left = if cfg!(target_os = "linux") {
            4 << 20
        } else {
            0
        };
        assert_eq!(unsynced.bytes(), left);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// Allow a pre-existing staged provenance value only as an addition to exact source metadata.
    #[test]
    fn copied_xattrs_allow_only_preexisting_staged_provenance() {
        let name = b"user.ede".to_vec();
        let source = Xattrs::from([(name.clone(), b"source".to_vec())]);
        let mut staged = source.clone();
        let provenance = b"staged";
        staged.insert(PROVENANCE.to_vec(), provenance.to_vec());
        assert!(copied_xattrs_match(
            &source,
            staged.clone(),
            Some(provenance)
        ));
        assert!(!copied_xattrs_match(&source, staged.clone(), None));
        assert!(!copied_xattrs_match(
            &source,
            staged.clone(),
            Some(b"different")
        ));

        let mut tagged_source = source.clone();
        tagged_source.insert(PROVENANCE.to_vec(), b"original".to_vec());
        assert!(copied_xattrs_match(
            &tagged_source,
            tagged_source.clone(),
            Some(provenance)
        ));
        assert!(!copied_xattrs_match(
            &tagged_source,
            source.clone(),
            Some(provenance)
        ));
        assert!(!copied_xattrs_match(
            &tagged_source,
            staged.clone(),
            Some(provenance)
        ));

        staged.insert(b"com.apple.quarantine".to_vec(), b"unexpected".to_vec());
        assert!(!copied_xattrs_match(
            &source,
            staged.clone(),
            Some(provenance)
        ));
        staged.remove(b"com.apple.quarantine".as_slice());
        staged.insert(name.clone(), b"changed".to_vec());
        assert!(!copied_xattrs_match(
            &source,
            staged.clone(),
            Some(provenance)
        ));
        staged.remove(&name);
        assert!(!copied_xattrs_match(&source, staged, Some(provenance)));
    }
}

/// Restrict a newly created, empty owner directory before putting private bytes in it.
/// Darwin inherited ACLs can grant access despite mode bits, so fail closed there.
pub(super) fn secure_directory(path: &Path) -> Result<(), Error> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    #[cfg(target_os = "macos")]
    if acl(&File::open(path)?)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Private storage directory inherits an ACL; choose another working directory",
        )
        .into());
    }
    Ok(())
}

/// A test seam for [`reserve`]: report chosen free space for chosen file
/// systems, so headroom checks are tested exactly without filling a disk.
#[cfg(test)]
pub(super) mod free_space_override {
    use std::{cell::RefCell, fs::File};

    type Report = Box<dyn Fn(&File) -> Option<u64>>;

    thread_local! {
        static REPORT: RefCell<Option<Report>> = const { RefCell::new(None) };
    }

    /// Run `body` with `report` deciding the free space [`super::has_room`]
    /// sees on this thread; `None` from it means the real free space.
    pub(in crate::document) fn with<T>(
        report: impl Fn(&File) -> Option<u64> + 'static,
        body: impl FnOnce() -> T,
    ) -> T {
        /// Clears the report even when `body` panics.
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                REPORT.with(|slot| slot.borrow_mut().take());
            }
        }
        REPORT.with(|slot| *slot.borrow_mut() = Some(Box::new(report)));
        let _reset = Reset;
        body()
    }

    pub(super) fn free(file: &File) -> Option<u64> {
        REPORT.with(|slot| slot.borrow().as_ref().and_then(|report| report(file)))
    }
}
