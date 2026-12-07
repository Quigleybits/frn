//! Low-level file descriptor, identity, and path primitives.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[inline]
pub(crate) fn pid() -> u32 {
    // SAFETY: `getpid()` always succeeds and returns the current positive process id.
    unsafe { libc::getpid() as u32 }
}

pub(crate) fn openat2_raw(dirfd: libc::c_int, path: &std::ffi::CStr, flags: u64, resolve: u64) -> io::Result<fs::File> {
    use std::os::unix::io::FromRawFd;
    // SAFETY: zeroed `open_how` is valid; `path` is a live NUL-terminated C string.
    let fd = unsafe {
        let mut how: libc::open_how = std::mem::zeroed();
        how.flags = flags;
        how.resolve = resolve;
        libc::syscall(libc::SYS_openat2, dirfd, path.as_ptr(), &how, size_of_val(&how))
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a newly opened descriptor owned exclusively here.
    Ok(unsafe { fs::File::from_raw_fd(fd as libc::c_int) })
}

/// Opens a relative subdirectory `rel` beneath `dirfd` with `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS` so no component
/// can traverse a symlink or escape `dirfd`.
pub(crate) fn openat2_dir_beneath(dirfd: libc::c_int, rel: &Path) -> io::Result<fs::File> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(rel.as_os_str().as_bytes()).map_err(|_| os_err(libc::EINVAL))?;
    openat2_raw(
        dirfd,
        &c,
        (libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64,
        libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS,
    )
}

pub(crate) type Stamp = (SystemTime, u64, i64);

pub(crate) fn stamp(path: &Path) -> Option<Stamp> {
    stamp_of(&path.metadata().ok()?)
}

pub(crate) fn stamp_of(m: &fs::Metadata) -> Option<Stamp> {
    // On Linux the change time also moves on a chmod or a reset of the modified time.
    let changed =
        std::os::unix::fs::MetadataExt::ctime(m) * 1_000_000_000 + std::os::unix::fs::MetadataExt::ctime_nsec(m);
    Some((m.modified().ok()?, m.len(), changed))
}

/// A hash of the bytes of a file, so a save sees a write that keeps the size and the time.
#[inline(never)]
pub(crate) fn digest(bytes: &[u8]) -> u64 {
    std::hash::BuildHasher::hash_one(&std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::default(), bytes)
}

#[inline(never)]
pub(crate) fn digest_tagged(tag: i32, bytes: &[u8]) -> u64 {
    std::hash::BuildHasher::hash_one(
        &std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::default(),
        (tag, bytes),
    )
}

#[inline(never)]
pub(crate) fn other(msg: &str) -> io::Error {
    io::Error::other(msg)
}

#[inline(never)]
pub(crate) fn other_s(msg: String) -> io::Error {
    io::Error::other(msg)
}

/// The error `e` with what frn could not do before it.
#[inline(never)]
pub(crate) fn why(what: &str, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{what}: {e}"))
}

/// The I/O error of the OS error `code`. `io::Error::from_raw_os_error` goes inline at each use with ~30 bytes of
/// setup, so the uses share this one copy.
#[inline(never)]
pub(crate) fn os_err(code: i32) -> io::Error {
    io::Error::from_raw_os_error(code)
}

/// The last name of `path` as text, and no text for a path with none.
#[inline(never)]
pub(crate) fn leaf_text(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

#[inline(never)]
pub(crate) fn cstring(p: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| os_err(libc::EINVAL))
}

#[cfg(any(feature = "git", feature = "watch"))]
#[inline(never)]
pub(crate) fn read_to_string(path: &Path) -> io::Result<String> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    String::from_utf8(bytes).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8"))
}

#[cfg(feature = "git-write")]
pub(crate) fn mkdir_700(path: &Path) -> io::Result<()> {
    mkdir_at(libc::AT_FDCWD, path, 0o700)
}

/// Makes the folder `name` in the folder `dir`.
#[inline(never)]
pub(crate) fn mkdir_at(dir: libc::c_int, name: &Path, mode: libc::mode_t) -> io::Result<()> {
    let name = cstring(name)?;
    // SAFETY: `name` is a C string that lives to the end of the call, and `dir` is a descriptor or AT_FDCWD.
    if unsafe { libc::mkdirat(dir, name.as_ptr(), mode) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Sets the mode of the file or folder that `f` holds, also of a folder with mode 000. `fchmod` takes no `O_PATH` handle,
/// so the call goes through `/proc`.
pub(crate) fn chmod_fd(f: &fs::File, mode: u32) -> io::Result<()> {
    #[cfg(test)]
    if let Some(fixed) = crate::tests::fixed_mode(&fs::read_link(fd_path(f))?) {
        return fixed;
    }
    let path = cstring(&fd_path(f))?;
    // SAFETY: `path` is a C string that lives to the end of the call.
    if unsafe { libc::chmod(path.as_ptr(), mode) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Gives the open file `f`, also one with no name yet (`O_TMPFILE`), the name `name` in the folder `dir`. An item that is
/// there stays.
pub(crate) fn link_fd(f: &fs::File, dir: libc::c_int, name: &Path) -> io::Result<()> {
    let (from, name) = (cstring(&fd_path(f))?, cstring(name)?);
    let flags = libc::AT_SYMLINK_FOLLOW;
    // SAFETY: both names are C strings that live to the end of the call, and `dir` is an open descriptor.
    let rc = unsafe { libc::linkat(libc::AT_FDCWD, from.as_ptr(), dir, name.as_ptr(), flags) };
    if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// A new file in the folder `dir` that has no name, with mode 600, or `None` when the file system has no such files.
pub(crate) fn nameless(dir: libc::c_int) -> io::Result<Option<fs::File>> {
    #[cfg(test)]
    if crate::tests::nameless_off(dir) {
        return Ok(None);
    }
    match open_at(dir, Path::new("."), libc::O_TMPFILE | libc::O_RDWR) {
        Ok(f) => Ok(Some(f)),
        Err(e) if matches!(e.raw_os_error(), Some(libc::EOPNOTSUPP | libc::EINVAL | libc::EISDIR)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Puts the names in the folder that `dir` holds on the disk. The handle can be `O_PATH`.
pub(crate) fn sync_dir(dir: &fs::File) -> io::Result<()> {
    // A test can mark the folder, and the sync then fails as one of an `O_PATH` handle does (C9 T19).
    #[cfg(test)]
    if crate::tests::sync_off(&fs::read_link(fd_path(dir))?) {
        return dir.sync_all();
    }
    open_at(libc::AT_FDCWD, &fd_path(dir), libc::O_RDONLY | libc::O_DIRECTORY)?.sync_all()
}

/// The volume and the number of a file or a folder.
pub(crate) type Id = (u64, u64);

/// What frn checks of an open file or folder. `Metadata` has 176 bytes, and each use copies them.
pub(crate) struct Facts {
    pub id: Id,
    pub uid: u32,
    pub mode: u32,
    pub links: u64,
}

#[inline(never)]
pub(crate) fn facts(f: &fs::File) -> io::Result<Facts> {
    use std::os::unix::fs::MetadataExt;
    let m = f.metadata()?;
    Ok(Facts { id: (m.dev(), m.ino()), uid: m.uid(), mode: m.mode(), links: m.nlink() })
}

/// The device, inode number, and hard-link count of an open file.
fn unix_ident(m: fs::Metadata) -> (u64, u64, u32) {
    use std::os::unix::fs::MetadataExt;
    (m.dev(), m.ino(), m.nlink() as u32)
}

pub fn ident(file: &fs::File) -> io::Result<(u64, u64, u32)> {
    Ok(unix_ident(file.metadata()?))
}

/// `renameat2` with one flag, `RENAME_EXCHANGE` or `RENAME_NOREPLACE`, from `from` in the folder `fd` to `to` in the
/// folder `td` (folder handles, or `AT_FDCWD` for full paths), so a folder that becomes a link during the call gets no
/// text. The names come from before the last check.
pub fn rename_at(fd: i32, from: &std::ffi::CStr, td: i32, to: &std::ffi::CStr, flag: u32) -> io::Result<()> {
    let (fd, td) = (libc::c_long::from(fd), libc::c_long::from(td));
    // SAFETY: both names are C strings that live to the end of the call, and `fd` and `td` are descriptors or AT_FDCWD.
    let ok =
        unsafe { libc::syscall(libc::SYS_renameat2, fd, from.as_ptr(), td, to.as_ptr(), libc::c_long::from(flag)) };
    if ok == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// EINVAL or ENOSYS from `renameat2`: the file system has no such rename, and `what` says so. There is no fallback,
/// because a check and then a plain rename could replace an item that came between the two.
pub(crate) fn no_flag(e: io::Error, what: &str) -> io::Error {
    match e.raw_os_error() {
        Some(libc::EINVAL | libc::ENOSYS) => io::Error::new(io::ErrorKind::Unsupported, format!("{what}: {e}")),
        _ => e,
    }
}

/// Removes the file `name` in the folder `dir`, with no link follow, or with `AT_REMOVEDIR` the empty folder `name`.
pub(crate) fn unlink_at(dir: libc::c_int, name: &Path, flag: libc::c_int) -> io::Result<()> {
    let name = cstring(name)?;
    // SAFETY: `name` is a C string that lives to the end of the call, and `dir` is an open descriptor.
    if unsafe { libc::unlinkat(dir, name.as_ptr(), flag) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// The path that opens the file of the descriptor `f` again, also for an `O_PATH` handle.
pub(crate) fn fd_path(f: &fs::File) -> PathBuf {
    use std::os::fd::AsRawFd;
    PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd()))
}

/// The file that a save of `path` writes: a link leads to its target.
pub(crate) fn real(path: &Path) -> io::Result<PathBuf> {
    let is_link = path.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink());
    if is_link { fs::canonicalize(path) } else { Ok(path.to_path_buf()) }
}

/// Opens `path` with `O_PATH` and no link follow (or `O_DIRECTORY` when `follow`), so a FIFO never blocks and a file
/// or folder with no read permission still yields its inode identity.
pub(crate) fn here(path: &Path, follow: bool) -> io::Result<fs::File> {
    open_at(libc::AT_FDCWD, path, libc::O_PATH | if follow { libc::O_DIRECTORY } else { libc::O_NOFOLLOW })
}

/// The device and inode number of the file or folder at `path`, without following symlinks.
pub fn id_of(path: &Path) -> Option<Id> {
    id_at(libc::AT_FDCWD, path)
}

/// As `id_of`, for `name` in the folder `dir`.
#[inline(never)]
pub(crate) fn id_at(dir: libc::c_int, name: &Path) -> Option<Id> {
    Some(facts(&open_at(dir, name, libc::O_PATH | libc::O_NOFOLLOW).ok()?).ok()?.id)
}

/// `openat` via libc so `O_PATH` is always preserved. A new file gets mode 600.
pub(crate) fn open_at(dir: libc::c_int, path: &Path, flags: libc::c_int) -> io::Result<fs::File> {
    open_at_mode(dir, path, flags, 0o600)
}

/// `openat` with an explicit creation mode (e.g. `0o600` for save temps, `0o666` masked by umask for new files).
pub(crate) fn open_at_mode(
    dir: libc::c_int,
    path: &Path,
    flags: libc::c_int,
    mode: libc::c_uint,
) -> io::Result<fs::File> {
    use std::os::fd::FromRawFd;
    let name = cstring(path)?;
    // SAFETY: `name` is a C string, and the new descriptor goes to one File only.
    let fd = unsafe { libc::openat(dir, name.as_ptr(), flags | libc::O_CLOEXEC, mode) };
    // SAFETY: as above.
    if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(unsafe { fs::File::from_raw_fd(fd) }) }
}
