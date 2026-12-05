//! Delete moves an item to the freedesktop Trash. frn never removes a file for good: if the item cannot go there,
//! frn keeps it and says so.
use crate::app::{Stale, same};
use crate::tree::{Key, key_of};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;

pub const BIN: &str = "the Trash";

/// The Trash folder. An empty or relative XDG_DATA_HOME is not valid, so the Trash is then in `~/.local/share`.
/// `HOME` must also be absolute so a relative `HOME` cannot create a Trash folder in an untrusted CWD.
pub fn trash_dir(data: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    let data = data.map(std::path::PathBuf::from).filter(|p| p.is_absolute());
    let home = home.map(std::path::PathBuf::from).filter(|p| p.is_absolute());
    Some(data.or_else(|| Some(home?.join(".local/share")))?.join("Trash"))
}

/// Opens an existing directory without following symlinks, then checks it with `check_private_dir`.
fn open_private_dir(path: &Path) -> io::Result<std::os::unix::io::OwnedFd> {
    use std::os::unix::io::FromRawFd;
    let c = crate::fsio::cstring(path)?;
    // SAFETY: `c` is a NUL-terminated path; `O_DIRECTORY | O_NOFOLLOW` refuses symlinks and non-directories.
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a newly opened descriptor owned exclusively here.
    let owned = unsafe { std::os::unix::io::OwnedFd::from_raw_fd(fd) };
    check_private_dir(&owned, path)?;
    Ok(owned)
}

/// Checks through the opened handle that a Trash folder belongs to the current user, and makes it private (mode 700)
/// if group or other users have any access. Other users then cannot open the folder or find a name through it, so an
/// item from a private folder stays private in the Trash. A process that had the folder open before the change
/// can still list it. The change goes through the handle, so it cannot reach another folder that took the name.
fn check_private_dir(dir: &std::os::unix::io::OwnedFd, path: &Path) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;
    let stat = || {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `dir` is an open descriptor and `st` is writable storage for one stat.
        if unsafe { libc::fstat(dir.as_raw_fd(), &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(st)
    };
    let st = stat()?;
    verify_private(&st, path, false)?;
    if (st.st_mode & 0o077) != 0 {
        // SAFETY: `fchmod` changes only the mode of the folder that `dir` holds open.
        if unsafe { libc::fchmod(dir.as_raw_fd(), 0o700) } != 0 {
            let e = io::Error::last_os_error();
            return Err(io::Error::new(e.kind(), format!("cannot make {} private (mode 700): {e}", path.display())));
        }
        // A file system can take the change and keep the mode, as vfat does with `quiet`, so frn reads it again
        verify_private(&stat()?, path, true)?;
    }
    Ok(())
}

/// Checks one stat of a Trash folder: the current user owns it, and after `repaired` no group or other user has access.
pub fn verify_private(st: &libc::stat, path: &Path, repaired: bool) -> io::Result<()> {
    // SAFETY: `geteuid` only reads the id of this process.
    if st.st_uid != unsafe { libc::geteuid() } {
        let note = format!("{} belongs to another user, so frn does not use it as {BIN}", path.display());
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, note));
    }
    if repaired && (st.st_mode & 0o077) != 0 {
        let mode = st.st_mode & 0o777;
        let note = format!(
            "{} keeps mode {mode:o} after frn set mode 700, so its file system cannot keep {BIN} private",
            path.display()
        );
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, note));
    }
    Ok(())
}

/// Creates (mode 0700) or opens the Trash subfolder named by the last component of `path` directly under the verified
/// handle `parent`, without following symlinks, then verifies the opened handle.
fn open_private_dir_at(parent: &std::os::unix::io::OwnedFd, path: &Path) -> io::Result<std::os::unix::io::OwnedFd> {
    use std::ffi::CString;
    use std::os::unix::{
        ffi::OsStrExt,
        io::{AsRawFd, FromRawFd},
    };
    let name =
        path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Trash folder has no name"))?;
    let c = CString::new(name.as_bytes()).map_err(|_| crate::fsio::os_err(libc::EINVAL))?;
    // SAFETY: `parent` is a verified directory handle and `c` is a NUL-terminated single path component.
    if unsafe { libc::mkdirat(parent.as_raw_fd(), c.as_ptr(), 0o700) } != 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EEXIST) {
            return Err(e);
        }
    }
    // SAFETY: as above; `O_DIRECTORY | O_NOFOLLOW` refuses symlinks and non-directories.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a newly opened descriptor owned exclusively here.
    let owned = unsafe { std::os::unix::io::OwnedFd::from_raw_fd(fd) };
    check_private_dir(&owned, path)?;
    Ok(owned)
}

/// Maps `renameat2(RENAME_NOREPLACE)` failures into plain-English user messages.
pub(crate) fn format_move_err(e: io::Error) -> io::Error {
    // No fallback: a check and then a plain rename could replace an item that came between the two.
    match e.raw_os_error() {
        Some(libc::EXDEV) => {
            io::Error::new(e.kind(), format!("cannot move to {BIN} across file systems; the item was kept"))
        }
        Some(libc::ENOSYS) => io::Error::new(
            io::ErrorKind::Unsupported,
            format!("this kernel cannot move to {BIN} without overwrite: {e}"),
        ),
        // EINVAL also comes when the item holds the Trash through a link that `put_in` cannot see.
        Some(libc::EINVAL) => io::Error::new(
            io::ErrorKind::Unsupported,
            format!("the file system cannot move to {BIN} without overwrite, or {BIN} is inside this folder: {e}"),
        ),
        _ => e,
    }
}

/// Renames `name` in the folder `dir` into directory handle `files_fd` as `item` without replacing an existing entry.
fn rename_into_no_replace(dir: i32, name: &std::ffi::CStr, files_fd: i32, item: &std::ffi::CStr) -> io::Result<()> {
    crate::fsio::rename_at(dir, name, files_fd, item, libc::RENAME_NOREPLACE).map_err(format_move_err)
}

/// `put_at` for the item at `path` as it is now.
#[cfg(test)]
pub fn put_in(path: &Path, trash: &Path) -> io::Result<()> {
    let dir = crate::fsio::here(path.parent().unwrap_or(path), true)?;
    let key = |name: &Path| crate::tree::key_at(dir.as_raw_fd(), name, false).map(|k| k.0);
    put_at(path, (key(Path::new(""))?, key(Path::new(path.file_name().unwrap_or_default()))?), trash).map(drop)
}

/// The freedesktop Trash in `trash`: a `.trashinfo` file in `info` keeps the old path, and the item moves to `files`.
/// A move to another file system fails, and the item stays. The item is `mine` in the folder `parent` that frn listed:
/// frn checks it after it writes each record, and in `files` after the move. It gives `files` and the name.
pub fn put_at(path: &Path, (parent, mine): (Key, Key), trash: &Path) -> io::Result<(OwnedFd, std::ffi::OsString)> {
    use std::ffi::CString;
    use std::io::Write;
    use std::os::unix::{ffi::OsStrExt, io::FromRawFd};
    // A folder that holds the Trash cannot move into it. The kernel gives EINVAL for that too, and frn must not show
    // it as a file system without RENAME_NOREPLACE.
    if trash.starts_with(path) {
        return Err(crate::fsio::other_s(format!("{BIN} is inside this folder, so the folder cannot move there")));
    }
    let (files, info) = (trash.join("files"), trash.join("info"));
    // The Trash folders are private, so other users cannot open them to see the names of the deleted items. A
    // process that had a folder open before `check_private_dir` made it private can still list it.
    // The configured data parent is trusted; the Trash root is created and verified first.
    crate::fsio::mkdir_700(trash, true)?;
    let trash_fd = open_private_dir(trash)?;
    // `files` and `info` are created and opened relative to the verified root handle, and each handle is verified.
    let files_fd = open_private_dir_at(&trash_fd, &files)?;
    let info_fd = open_private_dir_at(&trash_fd, &info)?;
    let full = path.file_name().ok_or_else(|| crate::fsio::other("no file name"))?;
    let full_c = CString::new(full.as_bytes())?;
    let dir = crate::app::pinned(path.parent().unwrap_or(path), parent)?;
    // A name has at most 255 bytes, and the info file adds a counter and `.trashinfo`. `Path` keeps the whole name.
    let raw = full.as_bytes();
    let cut = raw.len().min(235);
    let cut = full.to_str().map_or(cut, |s| s.floor_char_boundary(cut));
    let name = std::ffi::OsStr::from_bytes(&raw[..cut]);
    // Format the deletion timestamp via libc directly so delete never spawns an external `date` binary from PATH.
    let date = {
        let now = unsafe { libc::time(std::ptr::null_mut()) };
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        // SAFETY: `now` and `tm` are valid stack values, and `localtime_r` is thread-safe.
        if unsafe { !libc::localtime_r(&now, &mut tm).is_null() } {
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
                tm.tm_year + 1900,
                tm.tm_mon + 1,
                tm.tm_mday,
                tm.tm_hour,
                tm.tm_min,
                tm.tm_sec,
            )
        } else {
            "1970-01-01T00:00:00".to_string()
        }
    };
    let mut encoded = String::new();
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            encoded.push(char::from(b));
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    let text = format!("[Trash Info]\nPath={encoded}\nDeletionDate={date}\n");
    for n in 1.. {
        let mut item = name.to_os_string();
        if n > 1 {
            item.push(format!(".{n}"));
        }
        let mut info_name = item.clone();
        info_name.push(".trashinfo");
        let info_c = CString::new(info_name.as_bytes()).map_err(|_| crate::fsio::os_err(libc::EINVAL))?;
        let item_c = CString::new(item.as_bytes()).map_err(|_| crate::fsio::os_err(libc::EINVAL))?;
        // `O_CREAT | O_EXCL | O_NOFOLLOW` relative to verified `info_fd`, mode 0600, prevents races and symlink clobber.
        // SAFETY: `info_fd` is a valid checked directory descriptor and `info_c` is NUL-terminated.
        let fd = unsafe {
            libc::openat(
                info_fd.as_raw_fd(),
                info_c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::AlreadyExists {
                continue;
            }
            return Err(e);
        }
        // SAFETY: `fd` was just returned by `openat`.
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatat(files_fd.as_raw_fd(), item_c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0 {
            drop(file);
            unsafe { libc::unlinkat(info_fd.as_raw_fd(), info_c.as_ptr(), 0) };
            continue;
        }
        // The move cannot replace an item that came in `files` after the check.
        let result = file.write_all(text.as_bytes()).and_then(|()| {
            #[cfg(test)]
            crate::tests::wait_if_held(&path.with_file_name(".frn-check"));
            same(dir.as_raw_fd(), Path::new(full), mine, Stale::Changed)?;
            #[cfg(test)]
            crate::tests::wait_if_held(&path.with_file_name(".frn-move"));
            rename_into_no_replace(dir.as_raw_fd(), &full_c, files_fd.as_raw_fd(), &item_c)
        });
        // Another Trash program can remove the record and reuse its name, so frn removes only its own record.
        // Linux unlinks by name, so a record put there between this check and the unlink still goes (a known limit).
        let at = Path::new(&info_name);
        if result.is_err() && key_of(&file).is_some_and(|k| same(info_fd.as_raw_fd(), at, k, Stale::Changed).is_ok()) {
            drop(file);
            unsafe { libc::unlinkat(info_fd.as_raw_fd(), info_c.as_ptr(), 0) };
        }
        if !result.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::AlreadyExists) {
            // Verify the item in `files` is the one frn listed, else the record stays and frn reports why.
            let check = |()| same(files_fd.as_raw_fd(), Path::new(&item), mine, Stale::Unconfirmed);
            return result.and_then(check).map(|()| (files_fd, item));
        }
    }
    unreachable!("the loop returns")
}
