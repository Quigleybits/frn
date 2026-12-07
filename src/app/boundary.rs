use super::*;

/// Pinned folder boundary: its canonical path at pin time, `(dev, ino)` identity, Linux mount ID
/// (`STATX_MNT_ID_UNIQUE` when supported, else `STATX_MNT_ID`), and a live `O_PATH | O_DIRECTORY | O_CLOEXEC`
/// descriptor that keeps the inode alive.
#[derive(Clone, Debug)]
pub(crate) struct RootPin {
    pub(crate) real: PathBuf,
    pub(crate) id: Id,
    pub(crate) mnt: u64,
    pub(crate) mnt_unique: bool,
    pub(crate) fd: Arc<fs::File>,
}

impl PartialEq for RootPin {
    fn eq(&self, other: &Self) -> bool {
        self.real == other.real && self.id == other.id && self.mnt == other.mnt && self.mnt_unique == other.mnt_unique
    }
}

impl Eq for RootPin {}

const OPENAT2_UNSUPPORTED: &str = "frn requires Linux 5.8+ (openat2 / statx)";

fn statx_mnt_id(file: &fs::File, mask: u32) -> io::Result<Option<u64>> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: zeroed `libc::statx` is valid; `file` is an open descriptor and `c""` is NUL-terminated.
    let mut stx: libc::statx = unsafe { std::mem::zeroed() };
    let flags = libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW | libc::AT_STATX_DONT_SYNC;
    // SAFETY: `file` is open, `c""` is NUL-terminated, and `stx` is valid writable storage.
    let rc = unsafe { libc::statx(file.as_raw_fd(), c"".as_ptr(), flags, mask, &mut stx) };
    if rc < 0 {
        let err = io::Error::last_os_error();
        return if err.raw_os_error() == Some(libc::EINVAL) { Ok(None) } else { Err(err) };
    }
    Ok(((stx.stx_mask & mask) != 0).then_some(stx.stx_mnt_id))
}

/// Queries the Linux mount ID of an open descriptor (`STATX_MNT_ID_UNIQUE`, falling back to `STATX_MNT_ID`)
/// without forcing a remote filesystem sync (`AT_STATX_DONT_SYNC`).
pub(crate) fn mount_id(file: &fs::File) -> io::Result<(u64, bool)> {
    if let Some(id) = statx_mnt_id(file, libc::STATX_MNT_ID_UNIQUE)? {
        return Ok((id, true));
    }
    if let Some(id) = statx_mnt_id(file, libc::STATX_MNT_ID)? {
        return Ok((id, false));
    }
    Err(crate::fsio::other("statx did not report mount id"))
}

/// Compares the Linux mount identities of two open file descriptors using a common `statx` mask.
pub(crate) fn same_mount(a: &fs::File, b: &fs::File) -> io::Result<bool> {
    let (ma, ua) = mount_id(a)?;
    let (mb, ub) = mount_id(b)?;
    if ua == ub {
        return Ok(ma == mb);
    }
    match (statx_mnt_id(a, libc::STATX_MNT_ID)?, statx_mnt_id(b, libc::STATX_MNT_ID)?) {
        (Some(la), Some(lb)) => Ok(la == lb),
        _ => Err(crate::fsio::other("cannot compare mount identities")),
    }
}

/// The path of the file or folder `f` now, checked: the path leads to `f` on the same mount, with no symlink in it. A
/// removed item, or one that another mount covers, gives an error.
pub(crate) fn live_path(f: &fs::File) -> io::Result<PathBuf> {
    let path = fs::read_link(fd_path(f))?;
    if path.is_absolute() {
        let flags = (libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC) as u64;
        let at = openat2_raw(libc::AT_FDCWD, &crate::fsio::cstring(&path)?, flags, libc::RESOLVE_NO_SYMLINKS)?;
        let (a, b) = (ident(&at)?, ident(f)?);
        if (a.0, a.1) == (b.0, b.1) && same_mount(&at, f)? {
            return Ok(path);
        }
    }
    Err(crate::fsio::other("it moved or was removed"))
}

/// Result of pinning a boundary directory off the UI thread.
pub(crate) enum ResolveDir {
    Ok(RootPin),
    /// Permanent failure (`ELOOP`, `ENOTDIR`, `ENOENT`, `EACCES`, `EPERM`, `ENOSYS`, or replacement mismatch):
    /// stops retrying immediately while staying fail-closed.
    Permanent(Option<&'static str>),
    /// Retryable transient OS error (`EMFILE`, `ENOMEM`, `EIO`, `EINTR`, etc.).
    Transient,
}

/// Classifies an `openat2` errno into permanent vs retryable failure.
pub(crate) fn classify_openat2_err(errno: i32) -> ResolveDir {
    match errno {
        libc::ENOSYS => ResolveDir::Permanent(Some(OPENAT2_UNSUPPORTED)),
        libc::ELOOP | libc::ENOTDIR | libc::ENOENT | libc::EACCES | libc::EPERM => ResolveDir::Permanent(None),
        _ => ResolveDir::Transient,
    }
}

/// Error from `canon_start_target`: distinguishes literal absence (`Missing`, eligible for `file:line` fallback)
/// from all other open or pinned-parent verification failures (`Failed`, propagated directly without fallback).
#[derive(Debug)]
pub(crate) enum StartErr {
    Missing(io::Error),
    Failed(io::Error),
}

#[cfg(test)]
type StartParentHook = (PathBuf, Box<dyn FnOnce() + Send>);

/// Test-only hooks keyed by exact canonical target path, invoked inside `canon_start_target` after pinning the leaf
/// file and before opening/verifying its parent directory.
#[cfg(test)]
pub(crate) static BEFORE_START_PARENT: std::sync::Mutex<Vec<StartParentHook>> = std::sync::Mutex::new(Vec::new());

/// Test-only path-scoped errno injector for `beneath` right before `openat2(AT_FDCWD, root.real,...)`.
#[cfg(test)]
pub(crate) static FAIL_BOUNDARY_CHECK_ONCE: std::sync::Mutex<Vec<(PathBuf, i32)>> = std::sync::Mutex::new(Vec::new());

/// Pins a boundary directory once via `O_PATH | O_DIRECTORY | O_CLOEXEC`. When `from_child` is supplied (`Alt-Up`),
/// steps up via `openat(child_fd, "..")` and verifies the resulting folder still lives at `path` on the same mount
/// without symlinks.
pub(crate) fn pin_dir(
    path: &Path,
    expected: Option<&RootPin>,
    no_symlinks: bool,
    from_child: Option<&fs::File>,
) -> ResolveDir {
    use std::os::unix::{ffi::OsStrExt, io::AsRawFd};
    if let Some(exp) = expected {
        let Ok((edev, eino, _)) = ident(&exp.fd) else { return ResolveDir::Transient };
        if (edev, eino) != exp.id {
            return ResolveDir::Permanent(None);
        }
        let Ok(exp_now) = fs::read_link(fd_path(&exp.fd)) else { return ResolveDir::Transient };
        if !exp_now.is_absolute() || (no_symlinks && exp_now != path) {
            return ResolveDir::Permanent(None);
        }
    }
    let file = if let Some(child_fd) = from_child {
        let parent_f = match open_at(child_fd.as_raw_fd(), Path::new(".."), libc::O_PATH | libc::O_DIRECTORY) {
            Ok(f) => f,
            Err(e) => {
                return match e.raw_os_error() {
                    Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP | libc::EACCES | libc::EPERM) => {
                        ResolveDir::Permanent(None)
                    }
                    _ => ResolveDir::Transient,
                };
            }
        };
        let Ok(p_real) = fs::read_link(fd_path(&parent_f)) else { return ResolveDir::Transient };
        if !p_real.is_absolute() || p_real != path {
            return ResolveDir::Permanent(None);
        }
        let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return ResolveDir::Permanent(None) };
        let via_path = match openat2_raw(
            libc::AT_FDCWD,
            &c,
            (libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64,
            libc::RESOLVE_NO_SYMLINKS,
        ) {
            Ok(f) => f,
            Err(e) => return classify_openat2_err(e.raw_os_error().unwrap_or(libc::EIO)),
        };
        let (Ok((d1, i1, _)), Ok((d2, i2, _))) = (ident(&parent_f), ident(&via_path)) else {
            return ResolveDir::Transient;
        };
        if (d1, i1) != (d2, i2) {
            return ResolveDir::Permanent(None);
        }
        match same_mount(&parent_f, &via_path) {
            Ok(true) => parent_f,
            Ok(false) => return ResolveDir::Permanent(None),
            Err(_) => return ResolveDir::Transient,
        }
    } else if no_symlinks {
        let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return ResolveDir::Permanent(None) };
        match openat2_raw(
            libc::AT_FDCWD,
            &c,
            (libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64,
            libc::RESOLVE_NO_SYMLINKS,
        ) {
            Ok(f) => f,
            Err(e) => return classify_openat2_err(e.raw_os_error().unwrap_or(libc::EIO)),
        }
    } else {
        match open_at(libc::AT_FDCWD, path, libc::O_PATH | libc::O_DIRECTORY) {
            Ok(f) => f,
            Err(e) => {
                return match e.raw_os_error() {
                    Some(libc::ENOTDIR | libc::ENOENT | libc::ELOOP | libc::EACCES | libc::EPERM) => {
                        ResolveDir::Permanent(None)
                    }
                    _ => ResolveDir::Transient,
                };
            }
        }
    };
    let Ok((dev, ino, _)) = ident(&file) else { return ResolveDir::Transient };
    let id = (dev, ino);
    let Ok(real) = fs::read_link(fd_path(&file)) else { return ResolveDir::Transient };
    if !real.is_absolute() {
        return ResolveDir::Transient;
    }
    if no_symlinks && real != path {
        return ResolveDir::Permanent(None);
    }
    if let Some(exp) = expected {
        if id != exp.id || real != exp.real {
            return ResolveDir::Permanent(None);
        }
        match same_mount(&file, &exp.fd) {
            Ok(true) => {
                return ResolveDir::Ok(RootPin {
                    real,
                    id,
                    mnt: exp.mnt,
                    mnt_unique: exp.mnt_unique,
                    fd: Arc::clone(&exp.fd),
                });
            }
            Ok(false) => return ResolveDir::Permanent(None),
            Err(_) => return ResolveDir::Transient,
        }
    }
    let Ok((mnt, mnt_unique)) = mount_id(&file) else { return ResolveDir::Transient };
    ResolveDir::Ok(RootPin { real, id, mnt, mnt_unique, fd: Arc::new(file) })
}

/// Resolves a CLI or path-bar target through pinned `O_PATH | O_DIRECTORY | O_CLOEXEC` handles so startup and
/// navigation carry a verified `RootPin` forward without a second symlink-allowing lookup. Only literal absence at
/// the initial `open_at` returns `StartErr::Missing`.
pub(crate) fn canon_start_target(path: &Path) -> Result<(PathBuf, bool, Option<RootPin>), StartErr> {
    use std::os::unix::{fs::MetadataExt, io::AsRawFd};
    let f = match open_at(libc::AT_FDCWD, path, libc::O_PATH) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(StartErr::Missing(e)),
        Err(e) => return Err(StartErr::Failed(e)),
    };
    let meta = f.metadata().map_err(StartErr::Failed)?;
    let id = (meta.dev(), meta.ino());
    let real = fs::read_link(fd_path(&f)).map_err(StartErr::Failed)?;
    if !real.is_absolute() {
        return Err(StartErr::Failed(crate::fsio::other("cannot resolve start target")));
    }
    if meta.is_dir() {
        let dir_f =
            open_at(libc::AT_FDCWD, &fd_path(&f), libc::O_PATH | libc::O_DIRECTORY).map_err(StartErr::Failed)?;
        let (ddev, dino, _) = ident(&dir_f).map_err(StartErr::Failed)?;
        if (ddev, dino) != id {
            return Err(StartErr::Failed(crate::fsio::other("start folder changed during lookup")));
        }
        let (mnt, mnt_unique) = mount_id(&dir_f).map_err(StartErr::Failed)?;
        return Ok((real.clone(), true, Some(RootPin { real, id, mnt, mnt_unique, fd: Arc::new(dir_f) })));
    }
    #[cfg(test)]
    {
        let hook = {
            let mut hooks = BEFORE_START_PARENT.lock().unwrap();
            hooks.iter().position(|(p, _)| p == &real).map(|i| hooks.remove(i).1)
        };
        if let Some(hook) = hook {
            hook();
        }
    }
    let Some(parent) = real.parent() else {
        return Err(StartErr::Failed(crate::fsio::other("cannot verify parent folder")));
    };
    let Some(leaf_name) = real.file_name() else {
        return Err(StartErr::Failed(crate::fsio::other("cannot verify target filename")));
    };
    let c_parent = crate::fsio::cstring(parent).map_err(StartErr::Failed)?;
    let pfile = openat2_raw(
        libc::AT_FDCWD,
        &c_parent,
        (libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64,
        libc::RESOLVE_NO_SYMLINKS,
    )
    .map_err(|e| {
        if e.raw_os_error() == Some(libc::ENOSYS) {
            StartErr::Failed(io::Error::new(io::ErrorKind::Unsupported, OPENAT2_UNSUPPORTED))
        } else {
            StartErr::Failed(e)
        }
    })?;
    let (pdev, pino, _) = ident(&pfile).map_err(StartErr::Failed)?;
    let preal = fs::read_link(fd_path(&pfile)).map_err(StartErr::Failed)?;
    if !preal.is_absolute() || preal != parent {
        return Err(StartErr::Failed(crate::fsio::other("parent folder changed during lookup")));
    }
    let leaf_via_parent = open_at(pfile.as_raw_fd(), Path::new(leaf_name), libc::O_PATH | libc::O_NOFOLLOW)
        .map_err(|_| StartErr::Failed(crate::fsio::other("target file changed during parent lookup")))?;
    let lmeta = leaf_via_parent.metadata().map_err(StartErr::Failed)?;
    if (lmeta.dev(), lmeta.ino()) != id {
        return Err(StartErr::Failed(crate::fsio::other("target file changed during parent lookup")));
    }
    match same_mount(&leaf_via_parent, &f) {
        Ok(true) => {}
        Ok(false) => return Err(StartErr::Failed(crate::fsio::other("target file changed during parent lookup"))),
        Err(e) => return Err(StartErr::Failed(e)),
    }
    drop(leaf_via_parent);
    let f_still = fs::read_link(fd_path(&f)).map_err(StartErr::Failed)?;
    drop(f);
    if f_still != real {
        return Err(StartErr::Failed(crate::fsio::other("target path moved during parent lookup")));
    }
    let (pmnt, pmnt_unique) = mount_id(&pfile).map_err(StartErr::Failed)?;
    Ok((
        real,
        false,
        Some(RootPin { real: preal, id: (pdev, pino), mnt: pmnt, mnt_unique: pmnt_unique, fd: Arc::new(pfile) }),
    ))
}

/// Result of verifying an open file or directory descriptor against a pinned `RootPin`.
pub(crate) enum Beneath {
    /// Target is provably beneath `root` on the same mount via `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`.
    Inside(PathBuf),
    /// Target resolves outside `root` (or on a different mount / namespace sharing the prefix string).
    Outside(PathBuf),
    /// The pinned `root` itself moved, was unlinked, was replaced by a symlink/new dir, or was overmounted.
    Replaced,
    /// Temporary or environmental OS error (`EMFILE`, `ENOMEM`, `EIO`, `ENOSYS`, `EACCES`, etc.).
    Unchecked(io::Error),
}

/// Unified kernel containment check for preview, open, save, and external launch (`Alt-O`).
pub(crate) fn beneath(root: &RootPin, obj: &fs::File) -> Beneath {
    use std::os::unix::{ffi::OsStrExt, io::AsRawFd};
    if !root.real.is_absolute() {
        return Beneath::Replaced;
    }
    match ident(&root.fd) {
        Ok((d, i, _)) if (d, i) == root.id => {}
        Ok(_) => return Beneath::Replaced,
        Err(e) => return Beneath::Unchecked(e),
    }
    match fs::read_link(fd_path(&root.fd)) {
        Ok(p) if p == root.real => {}
        Ok(_) => return Beneath::Replaced,
        Err(e) => return Beneath::Unchecked(e),
    }
    let Ok(c_root) = std::ffi::CString::new(root.real.as_os_str().as_bytes()) else {
        return Beneath::Replaced;
    };
    let cur_root = {
        #[cfg(test)]
        let injected = {
            let mut fails = FAIL_BOUNDARY_CHECK_ONCE.lock().unwrap();
            fails.iter().position(|(p, _)| p == &root.real).map(|i| fails.remove(i).1)
        };
        #[cfg(not(test))]
        let injected: Option<i32> = None;
        match injected {
            Some(code) => Err(io::Error::from_raw_os_error(code)),
            None => openat2_raw(
                libc::AT_FDCWD,
                &c_root,
                (libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64,
                libc::RESOLVE_NO_SYMLINKS,
            ),
        }
    };
    let cur_root = match cur_root {
        Ok(f) => f,
        Err(e) => {
            return match e.raw_os_error() {
                Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP) => Beneath::Replaced,
                Some(libc::ENOSYS) => {
                    Beneath::Unchecked(io::Error::new(io::ErrorKind::Unsupported, OPENAT2_UNSUPPORTED))
                }
                _ => Beneath::Unchecked(e),
            };
        }
    };
    match ident(&cur_root) {
        Ok((d, i, _)) if (d, i) == root.id => {}
        Ok(_) => return Beneath::Replaced,
        Err(e) => return Beneath::Unchecked(e),
    }
    match fs::read_link(fd_path(&cur_root)) {
        Ok(p) if p == root.real => {}
        Ok(_) => return Beneath::Replaced,
        Err(e) => return Beneath::Unchecked(e),
    }
    match same_mount(&cur_root, &root.fd) {
        Ok(true) => {}
        Ok(false) => return Beneath::Replaced,
        Err(e) => return Beneath::Unchecked(e),
    }
    let (odev, oino, _) = match ident(obj) {
        Ok(id) => id,
        Err(e) => return Beneath::Unchecked(e),
    };
    let obj_real = match fs::read_link(fd_path(obj)) {
        Ok(p) => p,
        Err(e) => return Beneath::Unchecked(e),
    };
    if !obj_real.is_absolute() {
        return Beneath::Outside(obj_real);
    }
    let Ok(rel) = obj_real.strip_prefix(&root.real) else {
        return Beneath::Outside(obj_real);
    };
    if rel.as_os_str().is_empty() {
        if (odev, oino) != root.id {
            return Beneath::Outside(obj_real);
        }
        return match same_mount(obj, &root.fd) {
            Ok(true) => Beneath::Inside(obj_real),
            Ok(false) => Beneath::Outside(obj_real),
            Err(e) => Beneath::Unchecked(e),
        };
    }
    let Ok(c_rel) = std::ffi::CString::new(rel.as_os_str().as_bytes()) else {
        return Beneath::Outside(obj_real);
    };
    let verified = match openat2_raw(
        root.fd.as_raw_fd(),
        &c_rel,
        (libc::O_PATH | libc::O_CLOEXEC) as u64,
        libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS,
    ) {
        Ok(f) => f,
        Err(e) => {
            return match e.raw_os_error() {
                Some(libc::EXDEV | libc::ELOOP | libc::ENOENT | libc::ENOTDIR) => Beneath::Outside(obj_real),
                Some(libc::ENOSYS) => {
                    Beneath::Unchecked(io::Error::new(io::ErrorKind::Unsupported, OPENAT2_UNSUPPORTED))
                }
                _ => Beneath::Unchecked(e),
            };
        }
    };
    match ident(&verified) {
        Ok((d, i, _)) if (d, i) == (odev, oino) => {}
        Ok(_) => return Beneath::Outside(obj_real),
        Err(e) => return Beneath::Unchecked(e),
    }
    match same_mount(&verified, obj) {
        Ok(true) => Beneath::Inside(obj_real),
        Ok(false) => Beneath::Outside(obj_real),
        Err(e) => Beneath::Unchecked(e),
    }
}

/// Returns `None` only when `real_target` is known and starts with a verified `boundary`'s canonical path; fails
/// closed (`Some(...)`) whenever either `real_target` or `boundary` is missing.
pub(crate) fn out_link_for(real_target: Option<&Path>, boundary: Option<&RootPin>, fallback: &Path) -> Option<PathBuf> {
    match (real_target, boundary) {
        (Some(t), Some(b)) if t.starts_with(&b.real) => None,
        (Some(t), _) => Some(t.to_path_buf()),
        (None, _) => Some(fallback.to_path_buf()),
    }
}

/// How a root transition initializes root identity verification.
pub(super) enum RootInit {
    /// Pre-verified pin from startup, path bar, or file open (`RootPin` and `no_symlinks`).
    Pinned(RootPin, bool),
    /// Pin off-thread with `(no_symlinks, optional Alt-Up child fd)`.
    Resolve(bool, Option<Arc<fs::File>>),
    /// Permanently rejected / fail-closed (no background retry).
    Rejected(bool),
}
