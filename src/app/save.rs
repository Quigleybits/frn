use super::*;

/// What a save saw of a leaf in its folder: the stamp before the read, the hash of the whole text, the id, the
/// link count, and whether the leaf is a regular file. `stable` is false when the read was partial or the stamp moved
/// during it, and the hash is then `None`. A missing leaf has no stamp and no id.
#[derive(Clone, Copy, Default, PartialEq)]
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

/// Read the same disk state and stability flag as a save without writing.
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

/// A save error that names the location of the text. `saved` shows it without a `cannot save` prefix.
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

// True when a test simulates a filesystem without atomic exchange.
#[cfg(test)]
use crate::tests::swap_off;

#[cfg(not(test))]
fn swap_off(_: &Path) -> bool {
    false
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
                && (got == len
                    && crate::text::slice_to(&have, got as usize) == crate::text::slice_to(&value, len as usize)
                    || libc::fsetxattr(fd, cname, value.as_ptr().cast(), len as usize, 0) == 0)
        })
    }
}

/// The private folder of one save, next to the file. Only the user can open it, so no other user reaches the new text
/// before the swap or the old file after it. Both have the name `STAGED` in it. Its handle stays open to the end of the
/// save, so its inode number cannot come back on another folder.
pub(crate) struct Stage {
    dir: fs::File,
    pub name: PathBuf,
    id: Id,
    /// True when no other user can change the names in the folder above, so this is the folder that frn made.
    owned: bool,
}

const STAGED: &str = "s";

impl Stage {
    /// Makes it in the folder `place`, with bounded retry on `EEXIST`. A short name, so a long file name still saves.
    pub fn new(place: &fs::File, pid: u32, nanos: u32) -> io::Result<Self> {
        use std::os::fd::AsRawFd;
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let owned = crate::trash::guards(&facts(place)?);
        for attempt in 0u32..64 {
            let tag = if attempt == 0 {
                nanos
            } else {
                let step = SEQ.fetch_add(1, Ordering::Relaxed) as u32;
                nanos.wrapping_add(attempt).wrapping_add(step.wrapping_mul(2654435761))
            };
            let name = PathBuf::from(format!(".frn-{pid}-{tag}~"));
            match mkdir_at(place.as_raw_fd(), &name, 0o700) {
                Ok(()) => return Self::open(place, name, owned),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "cannot create a unique temporary save folder"))
    }

    /// Pins the folder that frn just made, which must be private (mode 700). The umask or an ACL can change its mode, so
    /// frn sets it, and refuses a file system that keeps another mode, as FAT does. The group bit of the folder above
    /// stays, so a file in it gets the group of that folder. When another user can change the names in `place`, the folder
    /// at the name can be another one of the user, so frn then neither changes its mode nor removes it.
    fn open(place: &fs::File, name: PathBuf, owned: bool) -> io::Result<Self> {
        use std::os::fd::AsRawFd;
        #[cfg(test)]
        crate::tests::at("stage", &fs::read_link(fd_path(place))?.join(&name));
        let dir = open_at(place.as_raw_fd(), &name, libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
        let meta = facts(&dir)?;
        // A folder with no folder in it has a count of 2, or 1 on btrfs.
        // SAFETY: geteuid only reads the id of this process.
        if meta.uid != unsafe { libc::geteuid() } || meta.links > 2 {
            return Err(crate::fsio::other("another program replaced the temporary folder of the save"));
        }
        let (stage, mut mode) = (Self { dir, name, id: meta.id, owned }, meta.mode);
        if mode & 0o777 != 0o700 && owned {
            let _ = chmod_fd(&stage.dir, 0o700);
            mode = facts(&stage.dir)?.mode;
        }
        if mode & 0o777 != 0o700 {
            let _ = stage.remove(place);
            return Err(crate::fsio::other("frn cannot make a private folder here for the save"));
        }
        Ok(stage)
    }

    /// True while the folder has its name in `place`.
    fn named(&self, place: &fs::File) -> bool {
        use std::os::fd::AsRawFd;
        id_at(place.as_raw_fd(), &self.name) == Some(self.id)
    }

    /// True while `STAGED` is the file `file`, at a path that leads from `place` through this folder.
    fn holds(&self, place: &fs::File, file: Option<Id>) -> bool {
        use std::os::fd::AsRawFd;
        file.is_some() && id_at(self.dir.as_raw_fd(), Path::new(STAGED)) == file && self.named(place)
    }

    /// Removes the empty folder, and never another one that has its name now. Where another user can change the names, the
    /// name can lead to another folder just after the check, so the folder stays.
    fn remove(&self, place: &fs::File) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        if !self.owned || !self.named(place) {
            return Err(crate::fsio::other("another program moved it"));
        }
        unlink_at(place.as_raw_fd(), &self.name, libc::AT_REMOVEDIR)
    }

    /// `renameat2` of the staged file to `to` in the folder `place`.
    fn swap(&self, place: &fs::File, to: &Path, flag: libc::c_uint) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let (from, to) = (crate::fsio::cstring(Path::new(STAGED))?, crate::fsio::cstring(to)?);
        rename_at(self.dir.as_raw_fd(), &from, place.as_raw_fd(), &to, flag)
    }
}

/// Saves `text` and returns what frn then knows of the file on disk, with a note when the save kept another version
/// or could not sync its folder. The file on disk must still be what the save expects just before the commit, else
/// frn writes nothing and gives `Err` with the full path and what it saw there (the file changed on disk).
///
/// The save expects the `disk` of the open or of the last save. With `force` (S on the overwrite prompt), it expects
/// what the prompt saw: the same file and the same folder, so a change after the prompt asks again.
///
/// The save runs on a thread of its own, which can write only in the folder of the boundary, or only in the folder of the
/// file when the user confirmed a target outside (`writelock`).
///
/// The text goes to a new file with no name first, or to one in the `Stage` on a file system without such files, so a
/// crash cannot leave half a file. It gets its name in the `Stage`. One `renameat2(RENAME_EXCHANGE)` then swaps it with
/// the old file, or `RENAME_NOREPLACE` puts it at a missing name. A file system with neither gives an error and keeps
/// the file and the edits. After the swap, the old entry is in the `Stage`: frn removes it only when it is the file of
/// the last check, else it keeps it as `<name>.frn-conflict-<n>` and the note says so. When something stays in the
/// `Stage`, the save counts only if it is still there after the sync. A file with a second name (hard link), or a file whose
/// owner, group, or extended attributes frn cannot give the new file, gets the text written in place instead, as vim
/// does, and the temporary file stays until that write is done.
///
/// Use one open folder handle throughout the save. Another program can replace part of the document path
/// with a link, but the write stays in the original folder. If the document path no longer opens the saved file,
/// report where the text was written.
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
    let out = writelock::alone(|own| {
        write_file_in_inner(&own, path, text, disk, force, gate, link_guard, &mut replaced_boundary)
    });
    (out, replaced_boundary)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_file_in_inner(
    own: &Own,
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
    let shown = crate::fsio::leaf_text(path);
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
    // and AGAIN immediately before each `renameat2` and before any in-place write. It gives the folder that the save can
    // write in: the boundary, or only the folder of a target outside that the user confirmed.
    let check_boundary = |replaced: &mut bool| -> io::Result<&fs::File> {
        let Some((boundary_pin, approved, _)) = link_guard else { return Ok(&place) };
        let dir_real =
            fs::read_link(fd_path(&place)).map_err(|_| crate::fsio::other("cannot verify save target path"))?;
        let actual_target = dir_real.join(leaf);
        let exact_approved = approved.as_deref() == Some(actual_target.as_path());
        let target = match boundary_pin.as_ref().map(|pin| (pin, beneath(pin, &place))) {
            Some((pin, Beneath::Inside(_))) => return Ok(&pin.fd),
            Some((_, Beneath::Unchecked(e))) => return Err(why("cannot verify folder boundary", e)),
            Some((_, Beneath::Outside(out_dir))) => out_dir.join(leaf),
            Some((_, Beneath::Replaced)) => {
                *replaced = true;
                actual_target
            }
            None => actual_target,
        };
        if exact_approved {
            return Ok(&place);
        }
        Err(io::Error::other(LinkNeedsConfirm { target, force: force.cloned() }))
    };
    own.confine(&[check_boundary(replaced_boundary)?], false)?;
    #[cfg(test)]
    crate::tests::at("save", &target);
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
    let stage = Stage::new(&place, crate::fsio::pid(), nanos)?;
    let (staged, tmp) = (stage.dir.as_raw_fd(), Path::new(STAGED));
    // `published` is the file that this save put at `s`. Another file there is not for frn to remove.
    let (mut keep, mut moved, mut published) = (false, false, None);
    let result = (|| {
        // The file with no name starts in the folder of the file, so it gets the group and the ACL of that folder.
        // A new file of the editor gets the mode that the umask gives, as from Ctrl-N.
        let mode = if disk.1.is_none() && src.is_none() { 0o666 } else { 0o600 };
        let draft = crate::fsio::nameless(fd, mode)?;
        let unnamed = draft.is_some();
        let mut file = match draft {
            Some(file) => file,
            None => crate::fsio::open_at_mode(
                staged,
                tmp,
                libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_CREAT | libc::O_EXCL,
                mode,
            )?,
        };
        // The writer stays open to the last check, so its inode number cannot come back on another file.
        let mine = facts(&file)?.id;
        published = (!unnamed).then_some(mine);
        file.write_all(text.as_bytes())?;
        // The mode, owner and group go through the handle. A file that frn cannot give the same owner or extended
        // attributes is written in place. Mask set-ID bits.
        let foreign = old.is_some_and(|(m, src)| {
            std::os::unix::fs::fchown(&file, Some(m.uid()), Some(m.gid())).is_err()
                || chmod_fd(&file, m.mode() & 0o777).is_err()
                || !keep_xattrs(&fd_path(src), &file)
        });
        if unnamed {
            crate::fsio::link_fd(&file, staged, tmp)?;
            published = Some(mine);
        }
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
                    let text = match id_at(fd, leaf) == Some(mine) {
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
            // A crash can cut the write, so the copy of the text must be on the disk with its name and the name of the
            // stage. Else frn writes nothing.
            sync_dir(&stage.dir)
                .and_then(|()| sync_dir(&place))
                .map_err(|e| why("frn did not write the file, because it cannot sync the copy of the text", e))?;
            // After a cut, the user must find the copy at its path, so no other user can have the right to move it.
            if !stage.owned {
                return Err(crate::fsio::other(
                    "frn did not write the file in place, because other users can change the names in its folder",
                ));
            }
            if !stage.holds(&place, published) {
                return Err(crate::fsio::other(
                    "frn did not write the file, because another program moved the copy of the text",
                ));
            }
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
            keep = done.is_err() && id_at(fd, leaf) != now.id;
            return done;
        }
        let key = tree::key_of(&file);
        // `left` is what stays in the stage.
        let (mut note, mut left) = (None, None);
        let whole = MAX_BYTES.max(now.stamp.map_or(0, |s| s.1));
        let held = || target.with_file_name(&stage.name);
        if now.id.is_some() {
            // one exchange, so the old entry stays in the stage until the check after it.
            let swap_disabled = swap_off(&target);
            #[cfg(test)]
            crate::tests::wait_if_held(&target.with_file_name(".frn-commit"));
            check_boundary(replaced_boundary)?;
            let swapped = match swap_disabled {
                true => Err(crate::fsio::os_err(libc::EINVAL)),
                false => stage.swap(&place, leaf, libc::RENAME_EXCHANGE),
            };
            match swapped {
                Ok(()) => moved = true,
                Err(e) => match look(&place, leaf, limit) {
                    // The file is gone, or a link or another item that frn cannot move took its name.
                    Ok(seen) if seen.id != now.id => return conflict(Some(seen)),
                    _ => {
                        let what = "this file system cannot swap two files in one step, so frn did not change the file";
                        return Err(no_flag(e, what));
                    }
                },
            }
            #[cfg(test)]
            crate::tests::wait_if_held(&target.with_file_name(".frn-after"));
            // the old entry is removed only when it is the file of the last check, read whole. A chmod after
            // that check is a change too, as the exchange put the new file there with the mode from before.
            // A look that failed is not stable and has no id, so it fits no other.
            let after = look(&stage.dir, tmp, whole).unwrap_or_default();
            let time_size = |s: Option<Stamp>| s.map(|s| (s.0, s.1));
            let same = after.id == now.id && time_size(after.stamp) == time_size(now.stamp) && after.mode == now.mode;
            let clean = same && after.hash.is_some() && after.hash == now.hash;
            let changed =
                if same { after.hash.is_some() && now.hash.is_some() } else { after.stable || after.id.is_some() };
            note = if clean {
                // If cleanup fails, the new text is in place and the old file remains in the stage.
                unlink_at(staged, tmp, 0).err().map(|e| {
                    left = Some(after);
                    let old = held().join(tmp);
                    (format!("{shown} saved, but frn did not remove the old file {}: {e}", old.display()), false)
                })
            } else {
                // Never replace an older copy. Check containment again before each recovery rename.
                // If verification fails, stop and keep the temporary file.
                let mut copy = None;
                for n in 1..=9 {
                    if check_boundary(replaced_boundary).is_err() {
                        break;
                    }
                    let mut cand = leaf.as_os_str().to_os_string();
                    cand.push(format!(".frn-conflict-{n}"));
                    let cand = PathBuf::from(cand);
                    if stage.swap(&place, &cand, libc::RENAME_NOREPLACE).is_ok() {
                        copy = Some(cand);
                        break;
                    }
                }
                // Another program can remove the old entry after the exchange, so a note names only an entry that is
                // there.
                let gone = open_at(staged, tmp, libc::O_PATH | libc::O_NOFOLLOW)
                    .is_err_and(|e| e.raw_os_error() == Some(libc::ENOENT));
                let stays = copy.is_none() && !gone;
                left = stays.then_some(after);
                let why = if changed { "another program changed it during the save" } else { "frn did not verify it" };
                Some(match copy.or_else(|| stays.then(|| stage.name.join(tmp))) {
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
            match stage.swap(&place, leaf, libc::RENAME_NOREPLACE) {
                Ok(()) => moved = true,
                Err(e) if e.raw_os_error() == Some(libc::EEXIST) => return conflict(None),
                Err(e) => return Err(no_flag(e, "this file system cannot rename without overwrite")),
            }
        }
        let mut also = |what: String| {
            note = Some(match note.take() {
                Some((text, kept)) => (format!("{text}. The {what}"), kept),
                None => (format!("{shown} saved, but the {what}"), false),
            })
        };
        // Where another user can change the names, the empty folder always stays. That is no reason for a note, which would
        // stop the quit, the open or the save that comes after this one.
        if left.is_none()
            && stage.owned
            && let Err(e) = stage.remove(&place)
        {
            also(format!("temporary folder {} stays: {e}", held().display()));
            left = Some(Look { stable: true, ..Look::default() });
        }
        // one fsync of the folder makes the new name, the removal and the copy name durable.
        let kept = if left.is_some() { sync_dir(&stage.dir) } else { Ok(()) };
        if let Err(e) = kept.and_then(|()| sync_dir(&place)) {
            also(format!("folder sync failed: {e}"));
        }
        #[cfg(test)]
        crate::tests::wait_if_held(&target.with_file_name(".frn-left"));
        // The note names the stage, so the stage must still be there, with what the swap left in it.
        if let Some(left) = left
            && !(stage.named(&place) && look(&stage.dir, tmp, whole).is_ok_and(|now| now == left))
        {
            // A copy of the old file that left the stage keeps its name in the message.
            let copy = note.filter(|_| left.id.is_none()).map_or(String::new(), |(text, _)| format!(". {text}"));
            return Err(io::Error::other(Unverified(format!(
                "{shown} has the new text, but frn cannot confirm its temporary folder {}, which can hold the old file{copy}",
                held().display()
            ))));
        }
        confirm(mine, key, note)
    })();
    // Before a rename, clean up unless an in-place write failed partway through. In that case the temporary
    // file may hold the only complete copy, so keep it and tell the user where to find it.
    if !moved && (result.is_ok() || !keep) {
        if published.is_some() && id_at(staged, tmp) == published {
            let _ = unlink_at(staged, tmp, 0);
        }
        let _ = stage.remove(&place);
    } else if !moved {
        // Use the handle to locate the folder in case it moved during the write.
        let folder = fs::read_link(fd_path(&place)).unwrap_or_else(|_| dir.to_path_buf());
        let kept = folder.join(&stage.name).join(tmp);
        let copy = match stage.holds(&place, published) {
            true => format!("the editor text is in the temporary file {}", kept.display()),
            false => "frn cannot confirm its temporary file".into(),
        };
        return result
            .map_err(|e| io::Error::new(e.kind(), format!("{e}. The file can be partly written, and {copy}")));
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
    /// The rows, the mark and the undo record of the file that a save replaced at `path`, or at its real path `at`,
    /// take its new key from `keys` (old, new), so Ctrl-V still moves it and Ctrl-Z still takes back its move or
    /// rename. The folder keys stay; a save with a note or a confirmed overwrite keeps the undo record on the old key.
    #[inline(never)]
    fn rekey_saved(&mut self, path: &Path, at: &Path, keys: Option<(Key, Key)>, rekey_undo: bool) {
        self.tree.saved(path, at, keys);
        let Some((was, now)) = keys else { return };
        if let Some((p, Some(ids))) = &mut self.cut
            && ids.1 == was
            && (p == path || p == at)
        {
            ids.1 = now;
        }
        if let Some(m) = self.last_move.as_mut().filter(|m| rekey_undo && m.ids.1 == was && m.to == at) {
            m.ids.1 = now;
        }
    }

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
        let approved = doc.link_confirmed.as_ref().filter(|(p, _)| *p == doc.path).map(|(_, t)| t);
        if let Some(target) = &doc.out_link
            && approved != Some(target)
        {
            let (doc_path, target) = (doc.path.clone(), target.clone());
            return self.set_prompt(Prompt::LinkSave(then, doc_path, target, force));
        }
        let gen_key = (doc.buf.buf_id, doc.buf.edit_gen);
        let link_guard = (doc.boundary_pin.clone(), approved.cloned(), doc.boundary_ver);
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
        let gate = Arc::clone(&self.in_place);
        let save_ver = link_guard.2;
        let job = move || -> Done {
            let (got, replaced_boundary) =
                write_file_in_guarded(&path, &text, disk, force.as_ref(), &gate, Some(&link_guard));
            let forced = force.is_some();
            drop(link_guard.0);
            #[cfg(test)]
            crate::tests::wait_if_held(&path.with_file_name(".frn-saved"));
            Box::new(move |app: &mut App| {
                app.saved(path, text, then, open, gen_key, save_ver, got, (replaced_boundary, forced));
            })
        };
        let rx = Self::start(&key, Box::new(job));
        let lost = Lost::Save(key, open);
        if wait { self.act_rx(rx, lost) } else { self.acts.push((rx, lost)) }
    }

    /// The end of a save. The file counts as saved only when the text did not change after the key. The prompt and
    /// `then` go only to the open of the file that the key saved. A save with a note runs no `then` and drops the
    /// waiting saves of the file, so the note stays on the screen. After a save error the buffer is unsaved.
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
        (replaced_boundary, forced): (bool, bool),
    ) {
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
                if let Some(waiting) = &mut self.saving {
                    if note.is_some() {
                        // A waiting save would replace the note.
                        waiting.retain(|s| s.0 != path);
                    } else {
                        // A queued save expects the disk that this save leaves.
                        for save in waiting.iter_mut().filter(|s| s.0 == path) {
                            save.2 = disk;
                        }
                    }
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
                    if (doc.buf.buf_id == buf_id && doc.buf.edit_gen == edit_gen) || doc.buf.matches_text(&text) {
                        doc.buf.mark_saved()
                    } else {
                        doc.buf.saved = usize::MAX
                    }
                    let (keys, made) = (doc.key.zip(key), doc.uncreated());
                    (doc.disk, doc.seen, doc.changed, doc.save_failed, doc.key) = (disk, disk.0, false, false, key);
                    // A check that started before this save does not reload after it.
                    doc.saves += 1;
                    self.rekey_saved(&path, &at, keys, note.is_none() && !forced);
                    if made {
                        self.tree.made(&path);
                    }
                }
                self.msg = Some(match &note {
                    Some((note, _)) => (note.clone(), Tone::Bad),
                    // The notice names the file first, as the delete and copy notices do.
                    None => {
                        let name = crate::fsio::leaf_text(&path);
                        (format!("{name} saved"), Tone::Named(name.chars().count()))
                    }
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
                    if let Some(waiting) = &mut self.saving {
                        waiting.retain(|s| !(s.0 == path && s.5 == open && (s.7.2 == save_ver || replaced_boundary)));
                    }
                    self.quitting = false;
                    if let Some(doc) = doc {
                        if !same_doc_boundary {
                            doc.buf.saved = usize::MAX;
                            doc.save_failed = true;
                            self.bad_s(format!(
                                "cannot save {}: folder changed during save; save again",
                                self.rel(&path)
                            ));
                        } else {
                            let (target, force) = (need.target.clone(), need.force.clone());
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
