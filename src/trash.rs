//! Delete moves an item to the freedesktop Trash. frn never removes a file for good: if the item cannot go there,
//! frn keeps it and says so. frn also removes nothing from the Trash, so a record whose item could not follow it stays,
//! and the notice names its slot: `files/<slot>` and `info/<slot>.trashinfo`.
use crate::app::{RootPin, Stale, inside, live_path, pinned, same, same_mount};
use crate::fsio::{Facts, cstring, facts, fd_path, mkdir_at, open_at, openat2_raw, os_err, other, other_s};
use crate::tree::{Key, key_of};
use crate::writelock::alone;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

pub const BIN: &str = "the Trash";

/// The Trash folder. An empty or relative XDG_DATA_HOME is not valid, so the Trash is then in `~/.local/share`.
/// `HOME` must also be absolute so a relative `HOME` cannot create a Trash folder in an untrusted CWD.
pub fn trash_dir(data: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let data = data.map(PathBuf::from).filter(|p| p.is_absolute());
    let home = home.map(PathBuf::from).filter(|p| p.is_absolute());
    Some(data.or_else(|| Some(home?.join(".local/share")))?.join("Trash"))
}

fn denied(note: String) -> io::Error {
    io::Error::new(ErrorKind::PermissionDenied, note)
}

fn euid() -> u32 {
    // SAFETY: `geteuid` only reads the id of this process.
    unsafe { libc::geteuid() }
}

/// The user id of root. A user namespace can show the folders of root with another id, and frn then trusts none of them.
pub const ROOT: u32 = 0;

/// `ROOT`. The package build runs the tests in such a namespace, so a test takes the owner of `/`, except in
/// `tests::real_root`.
fn root_id() -> u32 {
    #[cfg(test)]
    return crate::tests::root_id();
    #[cfg(not(test))]
    ROOT
}

/// True when only the user `me` and root can change the names in a folder with this owner and mode. In a sticky folder,
/// such as `/tmp`, other users cannot move or remove a folder of `me`.
pub fn trusted(uid: u32, mode: u32, me: u32, root: u32) -> bool {
    (uid == me || uid == root) && (mode & 0o022 == 0 || mode & 0o1000 != 0)
}

/// `trusted` for this user and the folder with the facts `m`.
#[inline(never)]
pub fn guards(m: &Facts) -> bool {
    trusted(m.uid, m.mode, euid(), root_id())
}

/// True when the user `me` can make a name in a `trusted` folder with this owner and mode: a folder of `me`, or a sticky
/// one, such as `/tmp`.
pub fn can_make(uid: u32, mode: u32, me: u32) -> bool {
    uid == me && mode & 0o200 != 0 || mode & 0o1000 != 0 && mode & 0o022 != 0
}

/// Checks the owner and the mode of a Trash folder: the current user owns it, and after `repaired` it has mode 700, with
/// no set-group-id or other special bit.
pub fn verify_private(uid: u32, mode: u32, path: &Path, repaired: bool) -> io::Result<()> {
    let (path, mode) = (path.display(), mode & 0o7777);
    if uid != euid() {
        return Err(denied(format!("{path} belongs to another user, so frn does not use it as the Trash")));
    }
    if repaired && mode != 0o700 {
        return Err(denied(format!(
            "{path} keeps mode {mode:o} after frn set mode 700, so its file system cannot keep the Trash private"
        )));
    }
    Ok(())
}

/// An open folder, and the path that must lead to it with no symlink.
struct Dir {
    fd: File,
    path: PathBuf,
}

impl Dir {
    /// Opens the folder `name` in this folder, with no symlink. The handle is `O_PATH`, so a folder that the user cannot
    /// read works too.
    fn child(&self, name: &OsStr) -> io::Result<Dir> {
        let path = self.path.join(name);
        match crate::fsio::openat2_dir_beneath(self.fd.as_raw_fd(), Path::new(name)) {
            Ok(fd) => Ok(Dir { fd, path }),
            Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
                Err(other_s(format!("{} is a link or a file, so frn does not use it for the Trash", path.display())))
            }
            Err(e) => Err(e),
        }
    }

    /// Fine when the path still leads to this folder.
    fn check(&self) -> io::Result<()> {
        if live_path(&self.fd).is_ok_and(|p| p == self.path) {
            return Ok(());
        }
        Err(other_s(format!("{} moved or was replaced", self.path.display())))
    }

    /// Fine when other users cannot change the names in this folder.
    fn trust(&self) -> io::Result<()> {
        let m = facts(&self.fd)?;
        if guards(&m) {
            return Ok(());
        }
        let (path, mode) = (self.path.display(), m.mode & 0o7777);
        Err(denied(format!("other users can change {path} (mode {mode:o}), so frn does not use the Trash in it")))
    }

    fn sync(&self) -> io::Result<()> {
        #[cfg(test)]
        if crate::tests::sync_off(&self.path) {
            return Err(os_err(libc::EIO));
        }
        crate::fsio::sync_dir(&self.fd)
            .map_err(|e| io::Error::new(e.kind(), format!("cannot sync {}: {e}", self.path.display())))
    }

    /// Makes the folder `name` in this folder with mode 700 when it is not there, and opens it. A folder that frn made and
    /// each Trash folder (`own`) must have mode 700, so other users cannot find an item or its name there. A process that
    /// had the folder open before the change can still list it. The change goes through the checked handle, so it cannot
    /// reach another folder that took the name, and it also works for a folder with mode 000. Both folders are on the
    /// disk after it, also when an earlier call made the folder and then failed.
    fn make(&self, name: &OsStr, own: bool, item: &Item) -> io::Result<Dir> {
        self.check()?;
        let made = match mkdir_at(self.fd.as_raw_fd(), Path::new(name), 0o700) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
            made => made.is_ok(),
        };
        let dir = self.child(name)?;
        dir.check()?;
        item.can_reach(&dir.fd)?;
        if made || own {
            let verify = |repaired| {
                let m = facts(&dir.fd)?;
                verify_private(m.uid, m.mode, &dir.path, repaired).map(|()| m.mode & 0o7777)
            };
            if verify(false)? != 0o700 {
                crate::fsio::chmod_fd(&dir.fd, 0o700)
                    .map_err(|e| denied(format!("cannot make {} private (mode 700): {e}", dir.path.display())))?;
                // A file system can take the change and keep the mode, as vfat does with `quiet`, so frn reads it again
                verify(true)?;
            }
        } else {
            dir.trust()?;
        }
        self.sync()?;
        dir.sync()?;
        dir.check().map(|()| dir)
    }
}

/// The item to delete: its folder where it is now, its name there, and the key that frn listed.
struct Item {
    dir: Dir,
    name: OsString,
    key: Key,
}

impl Item {
    /// The item `key` at `path`, in the folder `parent` that frn listed.
    fn open(path: &Path, (parent, key): (Key, Key)) -> io::Result<Item> {
        let name = path.file_name().ok_or_else(|| other("no file name"))?.to_os_string();
        let fd = pinned(path.parent().unwrap_or(path), parent)?;
        let path = live_path(&fd).map_err(|_| Stale::Changed.err())?;
        Ok(Item { dir: Dir { fd, path }, name, key })
    }

    /// Fine when the folder is still at its path and holds the item.
    fn check(&self) -> io::Result<()> {
        self.dir.check().map_err(|_| Stale::Changed.err())?;
        same(self.dir.fd.as_raw_fd(), Path::new(&self.name), self.key, Stale::Changed)
    }

    /// Fine when a rename can move the item to the folder `to`: it must be on the same mount and file system.
    fn can_reach(&self, to: &File) -> io::Result<()> {
        if facts(&self.dir.fd)?.id.0 == facts(to)?.id.0 && same_mount(&self.dir.fd, to)? {
            return Ok(());
        }
        Err(format_move_err(os_err(libc::EXDEV)))
    }

    /// Fine when the item can go to the folder `trash`, which can be missing. It must be a file, a folder or a link. It
    /// must not hold the Trash or be in it, and a link must not lead to such a place. `way` is the open folders above the
    /// Trash.
    fn check_place(&self, trash: &Path, way: &[Dir]) -> io::Result<()> {
        let item = open_at(self.dir.fd.as_raw_fd(), Path::new(&self.name), libc::O_PATH | libc::O_NOFOLLOW);
        let item = item.ok().filter(|f| key_of(f) == Some(self.key)).ok_or_else(|| Stale::Changed.err())?;
        let (m, path) = (facts(&item)?, self.dir.path.join(&self.name));
        let kind = m.mode & libc::S_IFMT;
        if !matches!(kind, libc::S_IFREG | libc::S_IFDIR | libc::S_IFLNK) {
            return Err(io::Error::new(ErrorKind::Unsupported, "frn moves only files, folders and links to the Trash"));
        }
        let holds = |d: &Dir| facts(&d.fd).is_ok_and(|d| d.id == m.id);
        if trash.starts_with(&path) || way.iter().any(holds) {
            return Err(other("the Trash is inside this folder, so the folder cannot move there"));
        }
        if path.starts_with(trash) {
            return Err(other("it is in the Trash already"));
        }
        if kind == libc::S_IFLNK {
            let to = self.target().ok_or_else(|| other("frn cannot tell if this link leads to the Trash"))?;
            if trash.starts_with(&to) || to.starts_with(trash) {
                return Err(other("this link leads to the Trash or to a folder that holds it"));
            }
        }
        self.can_leave(&m)
    }

    /// Fine when the user can move the item, with the facts `m`, out of its folder. A move that the kernel refuses
    /// leaves a record in the Trash, so frn finds the usual reasons before it writes one.
    fn can_leave(&self, m: &Facts) -> io::Result<()> {
        let may = |name: &Path, mode| {
            let name = cstring(name)?;
            // SAFETY: `name` is a C string that lives to the end of the call, and the folder is open.
            let rc = unsafe { libc::faccessat(self.dir.fd.as_raw_fd(), name.as_ptr(), mode, libc::AT_EACCESS) };
            if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
        };
        may(Path::new("."), libc::W_OK | libc::X_OK)?;
        // A move to another folder changes the `..` of a folder.
        if m.mode & libc::S_IFMT == libc::S_IFDIR {
            may(Path::new(&self.name), libc::W_OK)?;
        }
        // In a sticky folder, only root, its owner and the owner of the item can move the item.
        let (dir, me) = (facts(&self.dir.fd)?, euid());
        let mine = dir.mode & 0o1000 == 0 || [0, dir.uid, m.uid].contains(&me);
        if mine { Ok(()) } else { Err(os_err(libc::EPERM)) }
    }

    /// The path that the link leads to, also when nothing is there. `None` when frn cannot tell.
    fn target(&self) -> Option<PathBuf> {
        match open_at(self.dir.fd.as_raw_fd(), Path::new(&self.name), libc::O_PATH) {
            Ok(to) => live_path(&to).ok(),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                missing_target(&self.dir.fd, std::fs::read_link(fd_path(&self.dir.fd).join(&self.name)).ok()?)
            }
            Err(_) => None,
        }
    }
}

/// The path that the link text `rest`, read in the folder `dir`, names when nothing is there. As the kernel does, it takes
/// one name at a time from an open folder, so `..` leaves the folder that is really there. `None` when that is not sure:
/// `..` after a link, a missing name or a file, a loop of links, or a folder that frn cannot open.
fn missing_target(dir: &File, mut rest: PathBuf) -> Option<PathBuf> {
    let (mut cur, mut links) = (dir.try_clone().ok()?, 0);
    loop {
        let mut parts = rest.components();
        let name = PathBuf::from(parts.next()?.as_os_str());
        let after = parts.as_path().to_path_buf();
        let goes_up = after.components().any(|c| c == Component::ParentDir);
        let flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
        match openat2_raw(cur.as_raw_fd(), &cstring(&name).ok()?, flags, libc::RESOLVE_NO_SYMLINKS) {
            Ok(next) => (cur, rest) = (next, after),
            Err(e) if e.kind() == ErrorKind::NotFound && !goes_up => {
                return Some(live_path(&cur).ok()?.join(name).join(after));
            }
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) && !goes_up && links < 40 => {
                links += 1;
                rest = std::fs::read_link(fd_path(&cur).join(name)).ok()?.join(after);
            }
            Err(_) => return None,
        }
    }
}

/// Opens the folders from `/` down to `path`, one name at a time with no symlink, and gives the names that are missing.
/// Other users must not be able to change a name on the way, or they could put another Trash there.
fn walk(path: &Path) -> io::Result<(Vec<Dir>, Vec<OsString>)> {
    let root = PathBuf::from("/");
    let mut way = vec![Dir { fd: open_at(libc::AT_FDCWD, &root, libc::O_PATH | libc::O_DIRECTORY)?, path: root }];
    way[0].trust()?;
    let mut missing = Vec::new();
    for part in path.components().skip(1) {
        let Component::Normal(name) = part else {
            return Err(other("the path of the Trash has `..` in it"));
        };
        if missing.is_empty() {
            match way[way.len() - 1].child(name) {
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                dir => {
                    let dir = dir?;
                    dir.trust()?;
                    way.push(dir);
                    continue;
                }
            }
        }
        missing.push(name.to_os_string());
    }
    Ok((way, missing))
}

/// The Trash folder and its folders `files` and `info`, open and private.
struct Bin {
    trash: Dir,
    files: Dir,
    info: Dir,
}

impl Bin {
    /// Opens the Trash folder `name` below the last folder of `way`, and makes what is missing: first the folders
    /// `missing`, then the Trash. An earlier call can have made a folder and then failed before it was on the disk, so
    /// frn first syncs each folder on the way where the user can make one.
    fn open(way: &[Dir], missing: &[OsString], name: &OsStr, item: &Item) -> io::Result<Bin> {
        for dir in way {
            let m = facts(&dir.fd)?;
            if can_make(m.uid, m.mode, euid()) {
                dir.sync()?;
            }
        }
        let (last, mut made) = (&way[way.len() - 1], None::<Dir>);
        for name in missing {
            made = Some(made.as_ref().unwrap_or(last).make(name, false, item)?);
        }
        let trash = made.as_ref().unwrap_or(last).make(name, true, item)?;
        let files = trash.make(OsStr::new("files"), true, item)?;
        let info = trash.make(OsStr::new("info"), true, item)?;
        Ok(Bin { trash, files, info })
    }

    fn check(&self) -> io::Result<()> {
        [&self.trash, &self.files, &self.info].into_iter().try_for_each(Dir::check)
    }

    /// Writes the record of `item` in `info`, then moves the item to `files`. `slot` gets the name of the item there as
    /// soon as its record is in `info`. After that, an error leaves the record and the item where they are: frn does not
    /// try another slot, because another program can use this one.
    fn take(&self, item: &Item, slot: &mut Option<OsString>) -> io::Result<()> {
        let (files, info) = (self.files.fd.as_raw_fd(), self.info.fd.as_raw_fd());
        // SAFETY: with a null pointer, `time` only returns the time.
        let text = record(&item.dir.path.join(&item.name), unsafe { libc::time(std::ptr::null_mut()) })?;
        // The record gets its name only when it is complete and on the disk.
        let draft = crate::fsio::nameless(info, 0o600)?;
        if let Some(file) = &draft {
            fill(file, &text)?;
        }
        item.check()?;
        self.check()?;
        // A name has at most 255 bytes, and the info file adds a counter and `.trashinfo`. `Path` keeps the whole name.
        let raw = item.name.as_bytes();
        let cut = raw.len().min(235);
        let cut = item.name.to_str().map_or(cut, |s| s.floor_char_boundary(cut));
        for n in 1.. {
            let mut name = OsStr::from_bytes(&raw[..cut]).to_os_string();
            if n > 1 {
                name.push(format!(".{n}"));
            }
            match open_at(files, Path::new(&name), libc::O_PATH | libc::O_NOFOLLOW) {
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            let mut info_name = name.clone();
            info_name.push(".trashinfo");
            let info_name = Path::new(&info_name);
            let named = match &draft {
                Some(file) => crate::fsio::link_fd(file, info, info_name).map(|()| None),
                // A file system with no `O_TMPFILE`: the record has its name while frn writes it.
                None => {
                    open_at(info, info_name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW).map(Some)
                }
            };
            let late = match named {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                late => late?,
            };
            *slot = Some(name.clone());
            if let Some(file) = &late {
                fill(file, &text)?;
            }
            self.info.sync()?;
            #[cfg(test)]
            crate::tests::wait_if_held(&item.dir.path.join(".frn-check"));
            item.check()?;
            let (from, to) = (cstring(Path::new(&item.name))?, cstring(Path::new(&name))?);
            #[cfg(test)]
            crate::tests::wait_if_held(&item.dir.path.join(".frn-move"));
            // The move cannot replace an item that came in `files` after the check.
            crate::fsio::rename_at(item.dir.fd.as_raw_fd(), &from, files, &to, libc::RENAME_NOREPLACE)
                .map_err(format_move_err)?;
            // `files` must hold the item that frn listed, and `info` the record that frn wrote. The Trash must still be at
            // its path, and the folder of the item at the path in the record. Then the move must be on the disk.
            let moved = || {
                same(files, Path::new(&name), item.key, Stale::Unconfirmed)?;
                same(
                    info,
                    info_name,
                    late.as_ref().or(draft.as_ref()).and_then(key_of).ok_or_else(|| other("no key"))?,
                    Stale::Unconfirmed,
                )?;
                self.check()?;
                item.dir.check()?;
                self.files.sync()?;
                item.dir.sync()
            };
            return moved().map_err(|_| Stale::Unconfirmed.err());
        }
        unreachable!("the loop returns")
    }
}

/// The text of a record. It needs the local time, so a time that the system cannot give is an error.
pub fn record(path: &Path, now: libc::time_t) -> io::Result<String> {
    // SAFETY: all zero bytes is a valid `tm`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `now` and `tm` are valid stack values, and `localtime_r` is thread-safe.
    if now == -1 || unsafe { libc::localtime_r(&now, &mut tm).is_null() } {
        return Err(other("frn cannot read the time for the record"));
    }
    let mut text = String::with_capacity(path.as_os_str().len() + 64);
    text.push_str("[Trash Info]\nPath=");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            text.push(char::from(b));
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            text.push('%');
            text.push(char::from(HEX[usize::from(b >> 4)]));
            text.push(char::from(HEX[usize::from(b & 15)]));
        }
    }
    let (y, mo, d, h, mi, s) = (tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec);
    text.push_str(&format!("\nDeletionDate={y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}\n"));
    Ok(text)
}

/// Writes the record to the disk, with mode 600 also when the umask or a default ACL gave another mode.
fn fill(mut file: &File, text: &str) -> io::Result<()> {
    file.write_all(text.as_bytes())?;
    crate::fsio::chmod_fd(file, 0o600)?;
    if facts(file)?.mode & 0o7777 != 0o600 {
        return Err(other("the file system of the Trash cannot keep a record private"));
    }
    file.sync_all()
}

/// Maps `renameat2(RENAME_NOREPLACE)` failures into plain-English user messages.
pub(crate) fn format_move_err(e: io::Error) -> io::Error {
    // No fallback: a check and then a plain rename could replace an item that came between the two.
    match e.raw_os_error() {
        Some(libc::EXDEV) => {
            io::Error::new(e.kind(), "cannot move to the Trash across file systems; the item was kept")
        }
        Some(libc::EEXIST) => io::Error::new(e.kind(), "another program took its place in the Trash"),
        Some(libc::ENOSYS) => io::Error::new(
            ErrorKind::Unsupported,
            format!("this kernel cannot move to the Trash without overwrite: {e}"),
        ),
        Some(libc::EINVAL) => io::Error::new(
            ErrorKind::Unsupported,
            format!(
                "the file system cannot move to the Trash without overwrite, or the Trash is inside this folder: {e}"
            ),
        ),
        _ => e,
    }
}

/// `put_at` for the item at `path` as it is now.
#[cfg(test)]
pub fn put_in(path: &Path, trash: &Path) -> io::Result<()> {
    let dir = crate::fsio::here(path.parent().unwrap_or(path), true)?;
    let key = |name: &Path| crate::tree::key_at(dir.as_raw_fd(), name, false).map(|k| k.0);
    let ids = (key(Path::new(""))?, key(Path::new(path.file_name().unwrap_or_default()))?);
    let crate::app::ResolveDir::Ok(root) = crate::app::pin_dir(path.parent().unwrap_or(path), None, false, None) else {
        return Err(other("no root"));
    };
    put_at(path, ids, trash, &root, &mut None).map(drop)
}

/// The freedesktop Trash in `trash`: a `.trashinfo` file in `info` keeps the old path, and the item moves to `files`.
/// A move to another file system fails, and the item stays. `ids` is the folder of the item and the item, as frn listed
/// them, and the folder must be in `root`. It gives `files`, and `slot` gets the name of the item there (see
/// `Bin::take`). frn makes no folder before it knows that the item can go there. One thread makes the folders, and can
/// write only below the last folder that was there. Another moves the item, and can write only in `root` and the Trash.
pub fn put_at(
    path: &Path,
    ids: (Key, Key),
    trash: &Path,
    root: &RootPin,
    slot: &mut Option<OsString>,
) -> io::Result<File> {
    let item = Item::open(path, ids)?;
    inside(root, &item.dir.fd)?;
    let (Some(above), Some(name)) = (trash.parent(), trash.file_name()) else {
        return Err(other("the Trash has no folder"));
    };
    let (way, missing) = walk(above)?;
    item.check_place(trash, &way)?;
    let last = &way[way.len() - 1].fd;
    item.can_reach(last)?;
    let bin = alone(|own| {
        own.confine(&[last], false)?;
        #[cfg(test)]
        crate::tests::at("trash setup", path);
        Bin::open(&way, &missing, name, &item)
    })?;
    alone(|own| {
        own.confine(&[&root.fd, &bin.trash.fd], true)?;
        #[cfg(test)]
        crate::tests::at("trash move", path);
        bin.take(&item, slot)
    })?;
    Ok(bin.files.fd)
}
