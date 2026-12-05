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

#[inline(never)]
pub(crate) fn mkdir_700(path: &Path, recursive: bool) -> io::Result<()> {
    let c = cstring(path)?;
    // SAFETY: `c` is a live NUL-terminated path.
    if unsafe { libc::mkdir(c.as_ptr(), 0o700) } == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    if !recursive {
        return Err(e);
    }
    if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() {
        return Ok(());
    }
    if e.kind() == io::ErrorKind::NotFound
        && let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        mkdir_700(parent, true)?;
        // SAFETY: `c` is a live NUL-terminated path.
        if unsafe { libc::mkdir(c.as_ptr(), 0o700) } == 0 {
            return Ok(());
        }
        let e2 = io::Error::last_os_error();
        if e2.kind() == io::ErrorKind::AlreadyExists && path.is_dir() {
            return Ok(());
        }
        return Err(e2);
    }
    Err(e)
}

/// The volume and the number of a file or a folder.
pub(crate) type Id = (u64, u64);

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
/// text.
pub(crate) fn rename2(dir: libc::c_int, from: &Path, to: &Path, flag: libc::c_uint) -> io::Result<()> {
    rename_at(dir, &cstring(from)?, dir, &cstring(to)?, flag)
}

/// `renameat2` of `from` in the folder `fd` to `to` in the folder `td`, with names made before the last check.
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

/// Removes the file `name` in the folder `dir`, with no link follow, and gives the error of the removal.
pub(crate) fn unlink_at(dir: libc::c_int, name: &Path) -> io::Result<()> {
    let name = cstring(name)?;
    // SAFETY: `name` is a C string that lives to the end of the call, and `dir` is an open descriptor.
    if unsafe { libc::unlinkat(dir, name.as_ptr(), 0) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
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
    here(path, false).and_then(|f| ident(&f)).ok().map(|i| (i.0, i.1))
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
