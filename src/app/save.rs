use super::*;

/// What a save saw of a leaf in its folder: the stamp before the read, the hash of the whole text, the id, the
/// link count, and whether the leaf is a regular file. `stable` is false when the read was partial or the stamp moved
/// during it, and the hash is then `None`. A missing leaf has no stamp and no id.
#[derive(Clone, Copy, Default)]
pub(super) struct Look {
    stamp: Option<Stamp>,
    hash: Option<u64>,
    id: Option<Id>,
    links: u64,
    file: bool,
    stable: bool,
    mode: u32,
}

impl Look {
    fn disk(&self, dir: Option<Id>) -> Disk {
        (self.stamp, self.hash, self.id, dir)
    }
}

/// Looks at `leaf` in the folder `place` through one `O_PATH` handle with no link follow, so the look sees one inode
/// and no other leaf. The text of a regular file is read through `/proc/self/fd`, up to `limit` bytes, and a second
/// `fstat` after the read finds a write during it. A FIFO is never opened for a read.
pub(super) fn look(place: &fs::File, leaf: &Path, limit: u64) -> io::Result<Look> {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
    let pin = match open_at(place.as_raw_fd(), leaf, libc::O_PATH | libc::O_NOFOLLOW) {
        Ok(pin) => pin,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Look { stable: true, ..Look::default() }),
        Err(e) => return Err(e),
    };
    let meta = pin.metadata()?;
    let (stamp, id, links, file) = (stamp_of(&meta), Some((meta.dev(), meta.ino())), meta.nlink(), meta.is_file());
    let mode = meta.mode();
    let read = file.then(|| preview::read_known(&fd_path(&pin), Ok(meta), limit));
    #[cfg(test)]
    if let Ok(folder) = fs::read_link(fd_path(place)) {
        crate::tests::wait_if_held(&folder.join(".frn-look"));
    }
    let stable = stamp_of(&pin.metadata()?) == stamp && !matches!(read, Some(Ok((_, true))));
    let hash = match read {
        Some(Ok((text, false))) if stable => Some(digest(text.as_bytes())),
        _ => None,
    };
    Ok(Look { stamp, hash, id, links, file, stable, mode })
}

/// True when the look `now` is what the save expects: a stable read, the same stamp, the same hash (`None` equals only
/// `None`), and the same id when frn knows it.
pub(crate) fn fits(now: &Disk, stable: bool, exp: &Disk) -> bool {
    stable && now.0 == exp.0 && now.1 == exp.1 && exp.2.is_none_or(|id| now.2 == Some(id))
}

/// The look of `path` that a save would make, with no write: the `Disk` and `stable` (C9 T15).
#[cfg(test)]
pub fn look_at(path: &Path) -> (Disk, bool) {
    let target = real(path).unwrap();
    let place = here(target.parent().unwrap(), true).unwrap();
    let now = look(&place, Path::new(target.file_name().unwrap()), u64::MAX).unwrap();
    (now.disk(ident(&place).ok().map(|i| (i.0, i.1))), now.stable)
}

/// What the overwrite prompt of `path` holds: the full path that S writes and what frn sees there.
#[cfg(test)]
pub fn seen(path: &Path) -> (PathBuf, Disk) {
    (full_name(&real(path).unwrap()), look_at(path).0)
}

/// The full path of `target` with its folder resolved, as the overwrite prompt names it.
pub(super) fn full_name(target: &Path) -> PathBuf {
    let dir = target.parent().unwrap_or(Path::new("."));
    fs::canonicalize(dir).map_or_else(|_| target.to_path_buf(), |d| d.join(target.file_name().unwrap_or_default()))
}

/// A save error whose text says where the saved text is, so `saved` shows it with no `cannot save` prefix (C9 M9).
pub(super) struct Unverified(String);

impl std::fmt::Debug for Unverified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Unverified")
    }
}

impl std::fmt::Display for Unverified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unverified {}

/// A save refused at write time because the target now resolves outside the pinned boundary (or that exact boundary
/// itself was replaced).
pub(super) struct LinkNeedsConfirm {
    target: PathBuf,
    force: Option<(PathBuf, Disk)>,
}

/// As `Display`. An error needs `Debug`, and a derived one keeps ~3 KB of `Debug` code for the fields in the binary.
impl std::fmt::Debug for LinkNeedsConfirm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::fmt::Display for LinkNeedsConfirm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "target resolves outside folder to {}", crate::text::clean(&pathbar::shown(&self.target)))
    }
}

impl std::error::Error for LinkNeedsConfirm {}

/// One fsync of the folder of a save, through a second handle, because an fsync of an `O_PATH` handle gives EBADF
///. A test can mark the folder so that the sync gets such a handle and fails (C9 T19).
pub(super) fn sync_folder(place: &fs::File, dir: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let handle = open_at(place.as_raw_fd(), Path::new("."), libc::O_RDONLY | libc::O_DIRECTORY)?;
    #[cfg(test)]
    let handle = match crate::tests::sync_off(dir) {
        true => open_at(place.as_raw_fd(), Path::new("."), libc::O_PATH | libc::O_DIRECTORY)?,
        false => handle,
    };
    let _ = dir;
    handle.sync_all()
}

// True when a test makes the save of a file see a file system with no exchange (C9 T9).
#[cfg(test)]
use crate::tests::swap_off;

#[cfg(not(test))]
fn swap_off(_: &Path) -> bool {
    false
}

/// In the folder `dir`, by its handle and with no link follow: `how` 0 deletes the file `name`, 1 makes it, and 2 opens
/// it for a write in place.
pub(super) fn in_folder(dir: &fs::File, name: &std::ffi::OsStr, how: usize) -> io::Result<fs::File> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    if how == 0 {
        let name = std::ffi::CString::new(name.as_bytes()).map_err(io::Error::other)?;
        // SAFETY: `name` is a C string, and `dir` is an open descriptor.
        unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
    }
    let flags =
        libc::O_WRONLY | libc::O_NOFOLLOW | [0, libc::O_CREAT | libc::O_EXCL, libc::O_NONBLOCK | libc::O_NOCTTY][how];
    if how == 0 { Err(io::ErrorKind::NotFound.into()) } else { open_at(dir.as_raw_fd(), Path::new(name), flags) }
}

/// Splits a `listxattr` buffer of `n` written bytes after placing a trailing NUL sentinel at `buf[n]` so every
/// returned `&CStr` owns its terminating NUL byte within its slice provenance.
pub(crate) fn xattr_names(buf: &mut [u8], n: usize) -> Option<Vec<&std::ffi::CStr>> {
    if n >= buf.len() {
        return None;
    }
    buf[n] = 0;
    let slice = &buf[..=n];
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &b) in slice.iter().enumerate() {
        if b == 0 {
            if i > start {
                out.push(std::ffi::CStr::from_bytes_with_nul(&slice[start..=i]).ok()?);
            }
            start = i + 1;
        }
    }
    Some(out)
}

/// Copies the extended attributes of `from` to the new file, including ACLs and SELinux labels. Returns false when one
/// cannot be set, so the save writes in place and preserves them all. `from` is the `/proc/self/fd` path of the leaf
/// that the save pinned, so the calls follow that link to the file.
fn keep_xattrs(from: &Path, to: &fs::File) -> bool {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    const XATTR_BUF: usize = 1 << 16;
    let Ok(from) = std::ffi::CString::new(from.as_os_str().as_bytes()) else { return false };
    // Extra sentinel byte guarantees both `listxattr` and `flistxattr` outputs yield valid NUL-inclusive `&CStr`s.
    let (mut names, mut value, mut have) = (vec![0u8; XATTR_BUF + 1], vec![0u8; XATTR_BUF + 1], vec![0u8; XATTR_BUF]);
    // SAFETY: each name is a valid `&CStr` inside `names`, and each buffer goes with its true length.
    unsafe {
        let n = libc::listxattr(from.as_ptr(), names.as_mut_ptr().cast(), XATTR_BUF);
        if n < 0 {
            return io::Error::last_os_error().raw_os_error() == Some(libc::ENOTSUP);
        }
        let Some(old) = xattr_names(&mut names, n as usize) else { return false };
        // A name that only the new file has, such as an ACL from the default ACL of the folder, would change who has
        // access, so that file is written in place.
        let m = libc::flistxattr(to.as_raw_fd(), value.as_mut_ptr().cast(), XATTR_BUF);
        if m < 0 {
            return false;
        }
        let Some(new_names) = xattr_names(&mut value, m as usize) else { return false };
        if new_names.iter().any(|name| !old.contains(name)) {
            return false;
        }
        old.iter().all(|name| {
            let (fd, cname) = (to.as_raw_fd(), name.as_ptr());
            let len = libc::getxattr(from.as_ptr(), cname, value.as_mut_ptr().cast(), XATTR_BUF);
            // A value that the new file has already, such as the label of its folder, needs no set.
            let got = libc::fgetxattr(fd, cname, have.as_mut_ptr().cast(), have.len());
            len >= 0
                && (got == len && have[..got as usize] == value[..len as usize]
                    || libc::fsetxattr(fd, cname, value.as_ptr().cast(), len as usize, 0) == 0)
        })
    }
}

/// Creates a unique temporary save file in `place` with bounded retry on `EEXIST`.
pub(crate) fn create_save_temp(place: &fs::File, pid: u32, nanos: u32) -> io::Result<(String, fs::File)> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    for attempt in 0u32..64 {
        let tag = if attempt == 0 {
            nanos
        } else {
            let step = SEQ.fetch_add(1, Ordering::Relaxed) as u32;
            nanos.wrapping_add(attempt).wrapping_add(step.wrapping_mul(2654435761))
        };
        let name = format!(".frn-{pid}-{tag}~");
        match in_folder(place, name.as_ref(), 1) {
            Ok(file) => return Ok((name, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "cannot create a unique temporary save file"))
}

/// Saves `text` and returns what frn then knows of the file on disk, with a note when the save kept another version
/// or could not sync its folder. The file on disk must still be what the save expects just before the commit, else
/// frn writes nothing and gives `Err` with the full path and what it saw there (the file changed on disk).
///
/// The save expects the `disk` of the open or of the last save. With `force` (S on the overwrite prompt), it expects
/// what the prompt saw: the same file and the same folder, so a change after the prompt asks again.
///
/// The text goes to a new temporary file in the same folder first, so a crash cannot leave half a file. One
/// `renameat2(RENAME_EXCHANGE)` then swaps it with the old file, or `RENAME_NOREPLACE` puts it at a missing name. A
/// file system with neither gives an error and keeps the file and the edits. After the swap, the old entry
/// is at the temporary name: frn removes it only when it is the file of the last check, else it keeps it as
/// `<name>.frn-conflict-<n>` and the note says so. A file with a second name (hard link), or a file whose
/// owner, group, or extended attributes frn cannot give the new file, gets the text written in place instead, as vim
/// does, and the temporary file stays until that write is done.
///
/// Every check goes through one handle of the folder, opened before the checks, so a folder that becomes a link during
/// the save gets no text. At the end, the document path must open the new file, else the error says where the
/// text is. frn does not defend the folders and links on the document path during the save (C9 L7).
///
/// A write in place has no order that is safe to cut: a cut between the write and the truncate leaves the new text with
/// the tail of the old. So it counts in `gate` from its first write to its truncate, and starts only while the gate is
/// open. After a hangup, frn closes the gate once no write in place runs, and only then exits
///. A closed gate gives an error and keeps the temporary file with the text.
#[cfg(test)]
pub fn write_file_in(
    path: &Path,
    text: &str,
    disk: Disk,
    force: Option<&(PathBuf, Disk)>,
    gate: &AtomicUsize,
) -> io::Result<Wrote> {
    write_file_in_guarded(path, text, disk, force, gate, None).0
}

pub(super) fn write_file_in_guarded(
    path: &Path,
    text: &str,
    disk: Disk,
    force: Option<&(PathBuf, Disk)>,
    gate: &AtomicUsize,
    link_guard: Option<&LinkGuard>,
) -> (io::Result<Wrote>, bool) {
    let mut replaced_boundary = false;
    let out = write_file_in_inner(path, text, disk, force, gate, link_guard, &mut replaced_boundary);
    (out, replaced_boundary)
}

#[inline(never)]
fn write_file_in_inner(
    path: &Path,
    text: &str,
    disk: Disk,
    force: Option<&(PathBuf, Disk)>,
    gate: &AtomicUsize,
    link_guard: Option<&LinkGuard>,
    replaced_boundary: &mut bool,
) -> io::Result<Wrote> {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
    let target = real(path)?;
    let dir = target.parent().unwrap_or(Path::new("."));
    let leaf = Path::new(target.file_name().unwrap_or_default());
    let shown = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // the folder handle comes first, so each conflict can say what frn sees through it.
    let place = here(dir, true)?;
    let fd = place.as_raw_fd();
    let (pdev, pino, _) = ident(&place)?;
    let dir_id = Some((pdev, pino));
    let exp = force.map_or(disk, |f| f.1);
    // A text file is read whole, also past 16 MB up to the size that frn expects. A file that frn could not
    // hash when it took `exp` is read only up to the usual limit, so S on a big file does not ask a second time.
    let limit = if exp.1.is_some() { MAX_BYTES.max(exp.0.map_or(0, |s| s.1)) } else { MAX_BYTES };
    let conflict = |now: Option<Look>| -> io::Result<Wrote> {
        let now = match now {
            Some(now) => now,
            None => look(&place, leaf, limit)?,
        };
        Ok(Err((full_name(&target), now.disk(dir_id))))
    };
    // An open name that now leads to another file than the prompt named asks again.
    if force.is_some_and(|(want, _)| *want != full_name(&target)) {
        return conflict(None);
    }
    // Under S, the folder of the open must not now be reached through a link.
    let linked = || !fs::canonicalize(dir).is_ok_and(|d| slow::key(&d) == slow::key(dir));
    if force.is_some() && disk.3.is_some_and(|id| Some(id) != dir_id) && linked() {
        return Err(crate::fsio::other(
            "the folder of the file is now a link to another place, so frn does not save there",
        ));
    }
    // The folder of the open or of the last save, or of the prompt under S.
    if exp.3.is_some_and(|id| Some(id) != dir_id) {
        return conflict(None);
    }
    // Write-time kernel containment check via `beneath()`: run ONCE here before creating the temp file,
    // and AGAIN immediately before each `renameat2` and before any in-place write.
    let check_boundary = |replaced: &mut bool| -> io::Result<()> {
        let Some((boundary_pin, approved, _)) = link_guard else { return Ok(()) };
        let dir_real =
            fs::read_link(fd_path(&place)).map_err(|_| crate::fsio::other("cannot verify save target path"))?;
        let actual_target = dir_real.join(leaf);
        let exact_approved = approved.as_deref() == Some(actual_target.as_path());
        let Some(pin) = boundary_pin.as_ref() else {
            return if exact_approved {
                Ok(())
            } else {
                Err(io::Error::other(LinkNeedsConfirm { target: actual_target, force: force.cloned() }))
            };
        };
        match beneath(pin, &place) {
            Beneath::Inside(_) => Ok(()),
            Beneath::Unchecked(e) => Err(io::Error::new(e.kind(), format!("cannot verify folder boundary: {e}"))),
            Beneath::Outside(out_dir) => {
                if exact_approved {
                    Ok(())
                } else {
                    Err(io::Error::other(LinkNeedsConfirm { target: out_dir.join(leaf), force: force.cloned() }))
                }
            }
            Beneath::Replaced => {
                *replaced = true;
                if exact_approved {
                    Ok(())
                } else {
                    Err(io::Error::other(LinkNeedsConfirm { target: actual_target, force: force.cloned() }))
                }
            }
        }
    };
    check_boundary(replaced_boundary)?;
    // A short name, so a long file name still saves, with bounded retry on EEXIST.
    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    #[cfg(test)]
    crate::tests::wait_if_held(&target.with_file_name(".frn-temp"));
    // the mode, the owner and the xattrs come from the leaf that the folder handle holds now.
    let src = match open_at(fd, leaf, libc::O_PATH | libc::O_NOFOLLOW) {
        Ok(src) => Some((src.metadata()?, src)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let src_id = src.as_ref().map(|(m, _)| (m.dev(), m.ino()));
    let old = src.as_ref().filter(|(m, _)| m.is_file());
    if old.is_some_and(|(m, _)| m.permissions().readonly()) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "the file is read-only"));
    }
    // The create fails on any file or link already at `tmp`, so a planted link cannot redirect the write.
    let (name, mut file) = create_save_temp(&place, crate::fsio::pid(), nanos)?;
    let tmp = Path::new(&name);
    let (mut keep, mut moved) = (false, false);
    let result = (|| {
        file.write_all(text.as_bytes())?;
        // The mode, owner and group go through the handle, so a link put at `tmp` cannot take them. A file that frn
        // cannot give the same owner or extended attributes is written in place. Mask set-ID bits.
        let foreign = old.is_some_and(|(m, src)| {
            use std::os::unix::fs::PermissionsExt;
            let perms = fs::Permissions::from_mode(m.mode() & 0o777);
            std::os::unix::fs::fchown(&file, Some(m.uid()), Some(m.gid())).is_err()
                || file.set_permissions(perms).is_err()
                || !keep_xattrs(&fd_path(src), &file)
        });
        file.sync_all()?;
        // the last check before the commit, through the folder handle. The leaf must be the one that gave the
        // mode.
        let now = look(&place, leaf, limit)?;
        let replaced = src_id.is_some() && now.id.is_some() && src_id != now.id;
        if !fits(&now.disk(dir_id), now.stable, &exp) || replaced {
            return conflict(Some(now));
        }
        // Only S can get here with a leaf that is not a regular file: the exchange would move it, and the after-swap
        // check would then remove it.
        if now.id.is_some() && !now.file {
            return Err(crate::fsio::other_s(format!(
                "{shown} is not a regular file now, so frn does not save over it"
            )));
        }
        #[cfg(test)]
        crate::tests::wait_if_held(&target.with_file_name(".frn-swap"));
        let hash = digest(text.as_bytes());
        // the document path must open the new file. The stamp comes from the same call, because the swap moves
        // the change time.
        let confirm = |mine: Id, key: Option<Key>, note: Option<(String, bool)>| -> io::Result<Wrote> {
            match fs::metadata(path) {
                Ok(m) if (m.dev(), m.ino()) == mine => {
                    Ok(Ok(((stamp_of(&m), Some(hash), Some(mine), dir_id), note, key, target.clone())))
                }
                _ => {
                    let held = open_at(fd, leaf, libc::O_PATH | libc::O_NOFOLLOW).and_then(|f| ident(&f));
                    let text = match held.is_ok_and(|i| (i.0, i.1) == mine) {
                        true => {
                            let folder = fs::read_link(fd_path(&place)).unwrap_or_else(|_| dir.to_path_buf());
                            let at = folder.join(leaf);
                            format!(
                                "{} holds the saved text. frn cannot confirm the file at {}",
                                at.display(),
                                path.display()
                            )
                        }
                        false => {
                            format!(
                                "frn cannot confirm the file at {}. The text is still in the editor",
                                path.display()
                            )
                        }
                    };
                    let text = match note {
                        Some((note, _)) => format!("{text}. {note}"),
                        None => text,
                    };
                    Err(io::Error::other(Unverified(text)))
                }
            }
        };
        // A file with more than one name keeps all of them only when it is written in place, through a handle that is
        // the file of the check.
        if now.file && (foreign || now.links > 1) {
            // the leaf of the check, opened again with no link follow, and then a write open of that inode only.
            let checked =
                |m: &fs::Metadata| m.is_file() && Some((m.dev(), m.ino())) == now.id && stamp_of(m) == now.stamp;
            let pin = open_at(fd, leaf, libc::O_PATH | libc::O_NOFOLLOW).ok();
            let Some(pin) = pin.filter(|p| p.metadata().is_ok_and(|m| checked(&m))) else { return conflict(None) };
            let mut out = open_at(libc::AT_FDCWD, &fd_path(&pin), libc::O_WRONLY | libc::O_NONBLOCK | libc::O_NOCTTY)?;
            if ident(&out).ok().map(|i| (i.0, i.1)) != now.id {
                return conflict(None);
            }
            keep = true;
            let Some(writing) = InPlace::start(gate) else {
                return Err(crate::fsio::other("frn closes, so it does not write the file in place"));
            };
            #[cfg(test)]
            crate::tests::wait_if_held(&target.with_file_name(".frn-in-place"));
            if let Err(e) = check_boundary(replaced_boundary) {
                keep = false;
                return Err(e);
            }
            out.write_all(text.as_bytes())?;
            out.set_len(text.len() as u64)?;
            drop(writing);
            out.sync_all()?;
            // Another program can put its own file or a symlink at the path during the write.
            if id_of(&target) != now.id {
                return Err(crate::fsio::other("another program replaced the file during the write"));
            }
            // The document path must open the file that frn wrote, as after a swap. The
            // temporary file is then not the only copy of the text, or the leaf in the pinned folder is still that file.
            // Else the temporary file stays, and the error names it.
            let done = confirm(now.id.unwrap_or_default(), tree::key_of(&out), None);
            let named = open_at(fd, leaf, libc::O_PATH | libc::O_NOFOLLOW).and_then(|f| ident(&f));
            keep = done.is_err() && !named.is_ok_and(|i| Some((i.0, i.1)) == now.id);
            return done;
        }
        // The writer stays open to the check, so its inode number cannot come back on another file.
        let (mine, key) = (ident(&file).map(|i| (i.0, i.1))?, tree::key_of(&file));
        let mut note = None;
        if now.id.is_some() {
            // one exchange, so the old entry stays at the temporary name until the check after it.
            let swap_disabled = swap_off(&target);
            #[cfg(test)]
            crate::tests::wait_if_held(&target.with_file_name(".frn-commit"));
            check_boundary(replaced_boundary)?;
            let swapped = match swap_disabled {
                true => Err(io::Error::from_raw_os_error(libc::EINVAL)),
                false => rename2(fd, tmp, leaf, libc::RENAME_EXCHANGE),
            };
            match swapped {
                Ok(()) => moved = true,
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return conflict(None),
                Err(e) => {
                    let what = "this file system cannot swap two files in one step, so frn did not change the file";
                    return Err(no_flag(e, what));
                }
            }
            #[cfg(test)]
            crate::tests::wait_if_held(&target.with_file_name(".frn-after"));
            // the old entry is removed only when it is the file of the last check, read whole. A chmod after
            // that check is a change too, as the exchange put the new file there with the mode from before.
            let after = look(&place, tmp, MAX_BYTES.max(now.stamp.map_or(0, |s| s.1)));
            let time_size = |s: Option<Stamp>| s.map(|s| (s.0, s.1));
            let same = |a: &Look| a.id == now.id && time_size(a.stamp) == time_size(now.stamp) && a.mode == now.mode;
            let clean = after.as_ref().is_ok_and(|a| same(a) && a.hash.is_some() && a.hash == now.hash);
            let changed = after.as_ref().is_ok_and(|a| !same(a) || (a.hash.is_some() && now.hash.is_some()));
            note = if clean {
                // E11: the new text is in place, and the old file stays at the temporary name.
                unlink_at(fd, tmp).err().map(|e| {
                    let old = target.with_file_name(tmp);
                    (format!("{shown} saved, but frn did not remove the old file {}: {e}", old.display()), false)
                })
            } else {
                // E12, E13: a rename with no replace never takes the name of an older copy. Re-verify containment
                // immediately before each recovery rename; abort and keep the temp file if verification fails.
                let mut copy = None;
                for n in 1..=9 {
                    if check_boundary(replaced_boundary).is_err() {
                        break;
                    }
                    let mut cand = leaf.as_os_str().to_os_string();
                    cand.push(format!(".frn-conflict-{n}"));
                    let cand = PathBuf::from(cand);
                    if rename2(fd, tmp, &cand, libc::RENAME_NOREPLACE).is_ok() {
                        copy = Some(cand);
                        break;
                    }
                }
                // Another program can remove the old entry after the exchange, so a note names only an entry that is
                // there.
                let gone = open_at(fd, tmp, libc::O_PATH | libc::O_NOFOLLOW)
                    .is_err_and(|e| e.raw_os_error() == Some(libc::ENOENT));
                let there = copy.is_some() || !gone;
                let why = if changed { "another program changed it during the save" } else { "frn did not verify it" };
                Some(match copy.or_else(|| there.then(|| tmp.to_path_buf())) {
                    Some(copy) => {
                        (format!("{} keeps the old file, because {why}. {shown} saved", copy.display()), true)
                    }
                    None => (format!("{shown} saved, but another program removed the old file during the save"), false),
                })
            };
        } else {
            // a leaf that was missing at the check stays missing until this rename, which never replaces a file
            // that came in the gap.
            #[cfg(test)]
            crate::tests::wait_if_held(&target.with_file_name(".frn-commit"));
            check_boundary(replaced_boundary)?;
            match rename2(fd, tmp, leaf, libc::RENAME_NOREPLACE) {
                Ok(()) => moved = true,
                Err(e) if e.raw_os_error() == Some(libc::EEXIST) => return conflict(None),
                Err(e) => return Err(no_flag(e, "this file system cannot rename without overwrite")),
            }
        }
        // one fsync of the folder makes the new name, the removal and the copy name durable.
        if let Err(e) = sync_folder(&place, dir) {
            note = Some(match note {
                Some((text, kept)) => (format!("{text}. The folder sync failed: {e}"), kept),
                None => (format!("{shown} saved, but the folder sync failed: {e}"), false),
            });
        }
        confirm(mine, key, note)
    })();
    // Before the commit, frn removes its temporary file on every exit, except after an in-place write that started:
    // that file can hold the only copy of the text, so the error names it. After the commit, S6 decides.
    if !moved && (result.is_ok() || !keep) {
        let _ = in_folder(&place, name.as_ref(), 0);
    } else if !moved {
        // The folder of the handle, as in S8, because the folder can move during the write.
        let kept = fs::read_link(fd_path(&place)).unwrap_or_else(|_| dir.to_path_buf()).join(&name);
        return result.map_err(|e| {
            let at = kept.display();
            io::Error::new(
                e.kind(),
                format!("{e}. The file can be partly written, and the editor text is in the temporary file {at}"),
            )
        });
    }
    result
}

/// `write_file_in` with a gate of its own, for the tests.
#[cfg(test)]
pub fn write_file(path: &Path, text: &str, disk: Disk, force: Option<&(PathBuf, Disk)>) -> io::Result<Wrote> {
    write_file_in(path, text, disk, force, &AtomicUsize::new(0))
}

/// The bit of a gate for writes in place that is set when the gate is closed (`write_file_in`).
pub(super) const CLOSED: usize = 1 << (usize::BITS - 1);

/// Counts one write in place in its gate until it drops, also on an error.
pub(super) struct InPlace<'a>(&'a AtomicUsize);

impl<'a> InPlace<'a> {
    /// None when the gate is closed.
    fn start(gate: &'a AtomicUsize) -> Option<Self> {
        gate.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n & CLOSED == 0).then_some(n + 1)).ok()?;
        Some(Self(gate))
    }
}

impl Drop for InPlace<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl App {
    /// Writes the text of this time on its own thread. A second save waits for the first, and keeps the text and the
    /// file of its own key.
    pub(super) fn save(&mut self, then: Then, force: Option<(PathBuf, Disk)>) {
        // The refusal shows also with no open file, as after Alt-C from the tree.
        if self.git.writing() {
            return self.bad("a commit runs: save after it");
        }
        let Some(doc) = &self.doc else { return };
        // Ask confirmation before saving through a leaf or parent symlink resolving outside the folder boundary
        // including on forced `Overwrite` saves unless this exact target was already confirmed.
        if let Some(target) = &doc.out_link
            && doc.link_confirmed.as_ref() != Some(&(doc.path.clone(), target.clone()))
        {
            let (doc_path, target) = (doc.path.clone(), target.clone());
            return self.set_prompt(Prompt::LinkSave(then, doc_path, target, force));
        }
        let gen_key = (doc.buf.buf_id, doc.buf.edit_gen);
        let approved = doc.link_confirmed.as_ref().filter(|(p, _)| *p == doc.path).map(|(_, t)| t.clone());
        let link_guard = (doc.boundary_pin.clone(), approved, doc.boundary_ver);
        let save = (doc.path.clone(), doc.buf.text(), doc.disk, force, then, doc.open, gen_key, link_guard);
        let Some(waiting) = &mut self.saving else { return self.write(save, true) };
        // A save takes the place of the last save that waits if both are plain saves of one open, so a held Ctrl-S
        // during a save that hangs keeps one copy of the text, and the saves keep their order
        match waiting.back_mut().filter(|s| (&s.0, &s.3, &s.4, s.5) == (&save.0, &save.3, &Then::Stay, save.5)) {
            Some(old) => *old = save,
            None => waiting.push_back(save),
        }
    }

    /// Pops and starts the next queued save in exact FIFO order, clearing `self.saving` only when the queue is empty.
    pub(super) fn pump_next_save(&mut self) {
        match self.saving.as_mut().and_then(VecDeque::pop_front) {
            Some(save) => self.write(save, false),
            None => self.saving = None,
        }
    }

    /// Starts a save. A key waits for it as for any file action. The next save that waited starts from `saved` with no
    /// wait, so the saves do not nest on the stack.
    pub(super) fn write(&mut self, (path, text, disk, force, then, open, gen_key, link_guard): Save, wait: bool) {
        self.saving.get_or_insert_default();
        let key = path.clone();
        let lost = Lost::Save(path.clone(), open);
        let gate = Arc::clone(&self.in_place);
        let save_ver = link_guard.2;
        let job = move || -> Done {
            let (got, replaced_boundary) =
                write_file_in_guarded(&path, &text, disk, force.as_ref(), &gate, Some(&link_guard));
            drop(link_guard.0);
            #[cfg(test)]
            crate::tests::wait_if_held(&path.with_file_name(".frn-saved"));
            Box::new(move |app: &mut App| {
                app.saved(path, text, then, open, gen_key, save_ver, got, replaced_boundary);
            })
        };
        if wait {
            self.act(&key, lost, Box::new(job))
        } else {
            self.acts.push((Self::start(&key, Box::new(job)), lost))
        }
    }

    /// The end of a save. The file counts as saved only when the text did not change after the key. The prompt and
    /// `then` go only to the open of the file that the key saved. A save with a note runs no `then` and drops the
    /// waiting saves of the file, so the note stays on the screen. After a save error the buffer is unsaved
    ///.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn saved(
        &mut self,
        path: PathBuf,
        text: String,
        then: Then,
        open: u64,
        (buf_id, edit_gen): (u64, u64),
        save_ver: u64,
        got: io::Result<Wrote>,
        replaced_boundary: bool,
    ) {
        let name = crate::fsio::leaf_text(&path);
        let same_doc_boundary =
            self.doc.as_ref().is_some_and(|d| d.path == path && d.open == open && d.boundary_ver == save_ver);
        if replaced_boundary {
            if self.root_ver == save_ver {
                self.reject_active_root(None);
            } else if same_doc_boundary {
                let ver = self.next_ver();
                if let Some(doc) = &mut self.doc {
                    doc.boundary_pin = None;
                    doc.boundary_up_from = None;
                    doc.boundary_rejected = true;
                    doc.boundary_job = None;
                    doc.boundary_retry = None;
                    doc.boundary_ver = ver;
                }
                self.recompute_doc_containment();
            }
            if let Some(waiting) = &mut self.saving {
                for s in waiting.iter_mut().filter(|s| s.7.2 == save_ver) {
                    s.7.0 = None;
                }
            }
        }
        let doc = self.doc.as_mut().filter(|d| d.path == path && d.open == open);
        let mine = doc.is_some();
        let saved_ok = matches!(got, Ok(Ok(_)));
        let mut run_then = None;
        match got {
            Ok(Err((real, seen))) => match doc {
                // The buffer stays as it was before the save, so a clean buffer stays clean.
                Some(doc) => {
                    // A later save that also conflicts keeps the quit or the open of the prompt that it replaces.
                    let then = match (&self.prompt, then) {
                        (Some(Prompt::Overwrite(old, ..)), Then::Stay) => old.clone(),
                        (_, then) => then,
                    };
                    doc.changed = true;
                    self.set_prompt(Prompt::Overwrite(then, real, seen));
                }
                None => self.bad_s(format!("{} changed on the disk, so it is not saved", self.rel(&path))),
            },
            Ok(Ok((disk, note, key, at))) => {
                match note {
                    // A waiting save would replace the note.
                    Some(_) => self.saving.iter_mut().for_each(|w| w.retain(|s| s.0 != path)),
                    // A save of the file that waits expects the disk that this save leaves.
                    None => self.saving.iter_mut().flatten().filter(|s| s.0 == path).for_each(|s| s.2 = disk),
                }
                // An overwrite prompt of an older save is out of date now. Its quit or open goes
                // on through the checks of this save.
                let then = match self.prompt.take_if(|p| mine && matches!(p, Prompt::Overwrite(..))) {
                    Some(Prompt::Overwrite(old, ..)) if then == Then::Stay => old,
                    _ => then,
                };
                if let Some(doc) = doc {
                    // An edit or auto-reload after the key keeps the file unsaved unless text still matches.
                    // Checking `(buf_id, edit_gen)` avoids rebuilding the full text in the common unedited case.
                    if (doc.buf.buf_id == buf_id && doc.buf.edit_gen == edit_gen) || doc.buf.text() == text {
                        doc.buf.mark_saved()
                    } else {
                        doc.buf.saved = usize::MAX
                    }
                    // The row at the open path and the row of the file that the save replaced.
                    self.tree.saved(&path, &at, doc.key.zip(key));
                    (doc.disk, doc.seen, doc.changed, doc.save_failed, doc.key) = (disk, disk.0, false, false, key);
                    // A check that started before this save does not reload after it.
                    doc.saves += 1;
                }
                self.msg = Some(match &note {
                    Some((note, _)) => (note.clone(), Tone::Bad),
                    // The notice names the file first, as the delete and copy notices do.
                    None => (format!("{name} saved"), Tone::Named(name.chars().count())),
                });
                // An edit after the key asks again before frn quits or opens another file.
                match then {
                    _ if !mine || then == Then::Stay || note.is_some() => {}
                    _ if self.doc.as_ref().is_some_and(|d| d.buf.dirty()) => self.set_prompt(Prompt::Unsaved(then)),
                    _ => run_then = Some(then),
                }
                if let Some((note, true)) = note {
                    self.push_kept(note);
                }
            }
            Err(e) => {
                if let Some(need) = e.get_ref().and_then(|r| r.downcast_ref::<LinkNeedsConfirm>()) {
                    let (target, force) = (need.target.clone(), need.force.clone());
                    self.saving.iter_mut().for_each(|w| {
                        w.retain(|s| !(s.0 == path && s.5 == open && (s.7.2 == save_ver || replaced_boundary)))
                    });
                    self.quitting = false;
                    if let Some(doc) = self.doc.as_mut().filter(|d| d.path == path && d.open == open) {
                        if !same_doc_boundary {
                            doc.buf.saved = usize::MAX;
                            doc.save_failed = true;
                            self.bad_s(format!(
                                "cannot save {}: folder changed during save; save again",
                                self.rel(&path)
                            ));
                        } else {
                            doc.real_target = Some(target.clone());
                            doc.kernel_outside = true;
                            doc.out_link = Some(target.clone());
                            doc.link_confirmed = None;
                            let doc_path = doc.path.clone();
                            self.set_prompt(Prompt::LinkSave(then, doc_path, target, force));
                        }
                    } else {
                        self.bad_s(format!("cannot save {}: {need}", self.rel(&path)));
                    }
                } else {
                    // After an error frn does not know what the path opens. So a clean buffer becomes unsaved, and the
                    // quit warning of a running save goes: the next Ctrl-Q asks about the edits.
                    if let Some(doc) = doc {
                        doc.buf.saved = usize::MAX;
                        doc.save_failed = true;
                    }
                    self.quitting = false;
                    let unverified = e.get_ref().and_then(|r| r.downcast_ref::<Unverified>()).map(|u| u.0.clone());
                    self.msg = Some(match unverified {
                        Some(text) => {
                            self.push_kept(text.clone());
                            (text, Tone::Bad)
                        }
                        None => (format!("cannot save {}: {e}", self.rel(&path)), Tone::Bad),
                    });
                }
            }
        }
        self.pump_next_save();
        if let Some(then) = run_then {
            self.then(then);
        }
        if saved_ok && !self.quit {
            self.reset_git_interval();
            self.git_run();
        }
    }
}
