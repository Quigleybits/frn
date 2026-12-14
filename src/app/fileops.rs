use super::*;

/// A tree action that frn did not do because its item changed after frn listed it or frn could not check it, or
/// that frn did with no check of the item at its end. Its notice names the action, so it has no text.
pub enum Stale {
    Changed,
    Unchecked,
    Unconfirmed,
}

impl std::fmt::Debug for Stale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Stale::Changed => "Changed",
            Stale::Unchecked => "Unchecked",
            Stale::Unconfirmed => "Unconfirmed",
        })
    }
}

impl std::fmt::Display for Stale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for Stale {}

impl Stale {
    #[inline(never)]
    pub fn err(self) -> io::Error {
        io::Error::other(self)
    }

    /// Why frn did not act on `what`.
    fn why(&self, what: &str) -> String {
        match self {
            Stale::Unchecked => "frn could not check it".into(),
            _ => format!("{what} changed after frn listed it"),
        }
    }
}

/// Selection and preview follow only the original view. Undo belongs to the root even if the filter changed.
struct Intent {
    root_ver: u64,
    navigation_id: u64,
    opens: u64,
    root_selected: bool,
    selected: Option<PathBuf>,
}

pub(super) fn stale(e: &io::Error) -> Option<&Stale> {
    e.get_ref()?.downcast_ref()
}

/// The identity that an action takes to its worker. Only an identity that frn listed again and that differs refuses
/// at Enter; with no row, `pinned` and `same` decide.
pub(super) fn check<T: PartialEq>(want: Option<T>, now: Option<T>) -> io::Result<T> {
    let want = want.ok_or_else(|| Stale::Unchecked.err())?;
    if now.is_some_and(|n| n != want) { Err(Stale::Changed.err()) } else { Ok(want) }
}

/// The folder at `dir`, through links, when it is still the folder `key` that frn listed.
pub fn pinned(dir: &Path, key: Key) -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    let fd = here(dir, true).map_err(|_| Stale::Changed.err())?;
    same(fd.as_raw_fd(), Path::new(""), key, Stale::Changed).map(|()| fd)
}

/// Fine when `name` in the folder `fd` is the item `key`, with no link follow, else the error `why`.
pub fn same(fd: libc::c_int, name: &Path, key: Key, why: Stale) -> io::Result<()> {
    if tree::key_at(fd, name, false).is_ok_and(|k| k.0 == key) { Ok(()) } else { Err(why.err()) }
}

/// Lets this thread change files only in the folder `root` that frn shows, with `links` also symlinks. The folder `dir` of
/// the action must be in it: a link in the tree can lead to another place, and frn changes nothing there.
fn enter(own: &Own, root: &RootPin, dir: &fs::File, links: bool) -> io::Result<()> {
    inside(root, dir)?;
    own.confine(&[&root.fd], links)
}

/// Fine when the folder `dir` is in the folder `root` that frn shows.
pub fn inside(root: &RootPin, dir: &fs::File) -> io::Result<()> {
    match beneath(root, dir) {
        Beneath::Inside(_) => Ok(()),
        Beneath::Outside(at) => {
            Err(crate::fsio::other_s(format!("{} is outside the folder that frn shows", pathbar::shown(&at))))
        }
        Beneath::Replaced => Err(crate::fsio::other("the folder that frn shows moved or was replaced")),
        Beneath::Unchecked(e) => Err(why("cannot verify folder boundary", e)),
    }
}

/// A name for Ctrl-N or F2 must stay in its folder: no root and no `..`.
pub(super) fn plain(name: &str) -> io::Result<&Path> {
    let path = Path::new(name);
    let normal = path.components().all(|c| matches!(c, Component::Normal(_)));
    if normal && path.components().next().is_some() {
        Ok(path)
    } else {
        Err(crate::fsio::other("the name must stay in the folder"))
    }
}

/// Opens or creates one intermediate directory component relative to `cur`, refusing symlinks so nested `Ctrl-N`
/// creation cannot escape the selected folder.
pub(super) fn step_dir(cur: &fs::File, name: &std::ffi::OsStr) -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    let (cur, name) = (cur.as_raw_fd(), Path::new(name));
    // With both flags, only a folder opens, and a link gives ENOTDIR as a file does.
    let open = || open_at(cur, name, libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW);
    let opened = match open() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => match mkdir_at(cur, name, 0o777) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
            _ => open(),
        },
        opened => opened,
    };
    opened.map_err(|e| match tree::key_at(cur, name, false) {
        Ok((_, mode)) if mode & libc::S_IFMT == libc::S_IFLNK => crate::fsio::other("cannot create through a link"),
        _ => e,
    })
}

/// Creates the final file or directory entry relative to `cur` without overwriting or following links, and gives its
/// key: of the new file from its descriptor, or of the new folder just after it is made.
pub(super) fn create_leaf(cur: &fs::File, leaf: &std::ffi::OsStr, make_dir: bool) -> io::Result<Key> {
    use std::os::fd::AsRawFd;
    let key = if make_dir {
        mkdir_at(cur.as_raw_fd(), Path::new(leaf), 0o777)?;
        tree::key_at(cur.as_raw_fd(), Path::new(leaf), false).ok().map(|k| k.0)
    } else {
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
        tree::key_of(&open_at_mode(cur.as_raw_fd(), Path::new(leaf), flags, 0o666)?)
    };
    key.ok_or_else(|| Stale::Unconfirmed.err())
}

/// Ctrl-N: a name that ends with `/` makes a folder, and intermediate folders are created too. An item that is already
/// there stays as it is. Intermediate folders are walked relative to the opened target directory handle without
/// following symlinks. The walk starts in the folder `key` that frn listed, and the item at the path must be the one
/// that it made.
pub(super) fn create(own: &Own, root: &RootPin, dir: &Path, name: &str, key: Key) -> io::Result<(PathBuf, Key)> {
    let rel = plain(name)?;
    let parts: Vec<&std::ffi::OsStr> = rel
        .components()
        .map(|c| match c {
            Component::Normal(s) => s,
            _ => unreachable!(),
        })
        .collect();
    let (&leaf, parents) = parts.split_last().ok_or_else(|| crate::fsio::other("the name must stay in the folder"))?;
    let mut cur = pinned(dir, key)?;
    enter(own, root, &cur, false)?;
    #[cfg(test)]
    crate::tests::at("create", dir);
    #[cfg(test)]
    crate::tests::wait_if_held(&dir.join(".frn-move"));
    for &part in parents {
        cur = step_dir(&cur, part)?;
    }
    let made = create_leaf(&cur, leaf, name.ends_with('/'))?;
    let mut path = dir.to_path_buf();
    path.extend(rel.components());
    same(libc::AT_FDCWD, &path, made, Stale::Unconfirmed).map(|()| (path, made))
}

/// The notice after a delete.
pub fn moved(name: &str) -> (String, Tone) {
    (format!("{name} moved to {}", trash::BIN), Tone::Named(name.chars().count()))
}

/// F2 or a move: the item `item` in the folder `parent` that frn listed gets the name `to`, in the folder `into` that
/// frn listed (its path and key), or with no folder in its own folder. An item with that name is never replaced,
/// atomically via `renameat2(RENAME_NOREPLACE)`. A kernel or file system without it gives an error, and nothing moves.
/// Landlock lets frn move no device, socket or FIFO, so frn refuses one on each kernel.
fn relocate(
    own: &Own,
    root: &RootPin,
    old: &Path,
    (parent, item): (Key, Key),
    into: Option<(&Path, Key)>,
    to: &Path,
) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    let from = Path::new(old.file_name().unwrap_or_default());
    let new = into.map_or_else(|| old.with_file_name(to), |(dir, _)| dir.join(to));
    let src = pinned(old.parent().unwrap_or(old), parent)?;
    let dst = into.map(|(dir, key)| pinned(dir, key)).transpose()?;
    let (fd, from_c, to_c) = (src.as_raw_fd(), cstring(from)?, cstring(to)?);
    let td = dst.as_ref().map_or(fd, AsRawFd::as_raw_fd);
    let (key, mode) = tree::key_at(fd, from, false).map_err(|_| Stale::Changed.err())?;
    if key != item {
        return Err(Stale::Changed.err());
    }
    let mode = mode & libc::S_IFMT;
    if !matches!(mode, libc::S_IFREG | libc::S_IFDIR | libc::S_IFLNK) {
        let what = ["frn renames only files, folders and links", "frn moves only files, folders and links"];
        return Err(crate::fsio::other(what[usize::from(into.is_some())]));
    }
    if let (Some(dst), Some((_, key))) = (&dst, into) {
        inside(root, dst)?;
        if !same_mount(&src, dst)? {
            return Err(crate::fsio::other("cannot move across file systems"));
        }
        // renameat2 says EINVAL for a folder into itself, which would read as a file system with no RENAME_NOREPLACE.
        if mode == libc::S_IFDIR && into_itself(fd, from, item, key, dst)? {
            return Err(crate::fsio::other("cannot move a folder into itself"));
        }
    }
    enter(own, root, &src, true)?;
    #[cfg(test)]
    crate::tests::at("rename", old);
    #[cfg(test)]
    crate::tests::wait_if_held(&old.with_file_name(".frn-move"));
    rename_at(fd, &from_c, td, &to_c, libc::RENAME_NOREPLACE).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => {
            let (at, dir) =
                into.map_or(("", Path::new("")), |(dir, _)| (" in ", Path::new(dir.file_name().unwrap_or_default())));
            io::Error::new(e.kind(), format!("{} already exists{at}{}", to.display(), dir.display()))
        }
        _ => no_flag(e, "this file system cannot rename without overwrite"),
    })?;
    // Verify that the item at the new name in the folder is the one that frn moved, then run the path check.
    // Known limit: on overlayfs with index=off a renamed lower-layer hard link gets a new inode, so this says Unconfirmed.
    same(td, to, item, Stale::Unconfirmed)?;
    same(libc::AT_FDCWD, &new, item, Stale::Unconfirmed).map(|()| new)
}

/// True when the folder `dst` (listed as `key`) is the folder `name` in the folder `dir`, the item `item`, or is in
/// it. The check runs on live handles, so no link and no rename of a path between the checks can hide it.
#[inline(never)]
fn into_itself(dir: libc::c_int, name: &Path, item: Key, key: Key, dst: &fs::File) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    if key == item {
        return Ok(true);
    }
    let pin =
        open_at(dir, name, libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW).map_err(|_| Stale::Changed.err())?;
    same(pin.as_raw_fd(), Path::new(""), item, Stale::Changed)?;
    let ((dev, ino, _), (mnt, mnt_unique)) = (ident(&pin)?, mount_id(&pin)?);
    let real = fs::read_link(fd_path(&pin))?;
    match beneath(&RootPin { real, id: (dev, ino), mnt, mnt_unique, fd: Arc::new(pin) }, dst) {
        Beneath::Inside(_) => Ok(true),
        Beneath::Outside(_) => Ok(false),
        Beneath::Replaced => Err(Stale::Changed.err()),
        Beneath::Unchecked(e) => Err(why("cannot verify folder boundary", e)),
    }
}

/// Moves `old` on its own confined thread, and gives the open file `cap` (at or in `old`) when its new path, resolved to
/// the end, still leads to the file of its key: its stamps from before and after when only the change time moved, the
/// id of the folder that the item left (`pinned` checked it) and of the folder of the file now, and its real path. The
/// stamp, the folder and the path after the move come from one pin.
#[inline(never)]
fn shift(
    root: &RootPin,
    old: &Path,
    ids: (Key, Key),
    into: Option<(&Path, Key)>,
    to: &Path,
    cap: Option<Cap>,
) -> (io::Result<PathBuf>, Follow) {
    let before = cap.as_ref().and_then(|c| stamp_of(&fs::metadata(&c.1).ok()?));
    let got = writelock::alone(|own| relocate(&own, root, old, ids, into, to));
    let follow = cap.zip(got.as_ref().ok()).and_then(|(cap, new)| {
        let (_, meta, key, dir, _, real, _) = pin(&tree::moved(&cap.1, old, new)?).ok()?;
        // A move changes only the change time. A new modified time or size is a write by another program.
        let stamps = before.zip(stamp_of(&meta)).filter(|(b, a)| (a.0, a.1) == (b.0, b.1));
        (key == cap.2).then_some((cap, stamps, ((ids.0.dev, ids.0.ino), dir), real))
    });
    (got, follow)
}

/// The name of copy `n` of the file `name`: ` copy` (` copy 2` and on) before the last extension, as in `a copy.md`,
/// `a.tar copy.gz`, `Makefile copy` or `.env copy`. None when it would be longer than a name can be.
pub fn copy_name(name: &[u8], n: u32) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStringExt;
    let at = name.iter().rposition(|&b| b == b'.').filter(|&i| i > 0).unwrap_or(name.len());
    let (stem, ext) = name.split_at(at);
    let mut out = Vec::with_capacity(name.len() + b" copy 99".len());
    out.extend_from_slice(stem);
    out.extend_from_slice(b" copy");
    if n > 1 {
        out.extend_from_slice(format!(" {n}").as_bytes());
    }
    out.extend_from_slice(ext);
    (out.len() <= 255).then(|| std::ffi::OsString::from_vec(out))
}

const ONLY_FILES: &str = "only a regular file can be duplicated";

/// Ctrl-D: copies the regular file at `path`, which frn listed as `(parent, item)`, to the first free `copy_name` in its
/// folder. The bytes go to a new temporary file in the folder, which takes the permission bits of the file (no set-ID or
/// sticky bit) and then the name with `renameat2(RENAME_NOREPLACE)`, so frn replaces no item and no name shows half a
/// copy. On an error frn removes the temporary file, and only while that name is still the file that it made. A link,
/// folder, FIFO, socket or device is refused before it opens. Gives the path of the copy.
fn copy(own: &Own, root: &RootPin, path: &Path, (parent, item): (Key, Key)) -> io::Result<PathBuf> {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let (dir, name) = (path.parent().unwrap_or(path), Path::new(path.file_name().unwrap_or_default()));
    let place = pinned(dir, parent)?;
    enter(own, root, &place, false)?;
    #[cfg(test)]
    crate::tests::at("duplicate", path);
    let fd = place.as_raw_fd();
    let regular = |mode: u32| match mode & libc::S_IFMT {
        libc::S_IFREG => Ok(()),
        _ => Err(crate::fsio::other(ONLY_FILES)),
    };
    regular(tree::key_at(fd, name, false).map_err(|_| Stale::Changed.err())?.1)?;
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC;
    let resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS;
    let mut src = openat2_raw(fd, &cstring(name)?, flags as u64, resolve).map_err(|e| match e.raw_os_error() {
        Some(libc::ENOENT | libc::ELOOP | libc::ESTALE) => Stale::Changed.err(),
        _ => e,
    })?;
    let (key, mode) = tree::key_and_mode(&src)?;
    regular(mode)?;
    if key != item {
        return Err(Stale::Changed.err());
    }
    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let (tmp_name, mut tmp) = (0..64u32)
        .find_map(|n| {
            let tmp_name = PathBuf::from(format!(".frn-{}-{}~", crate::fsio::pid(), nanos.wrapping_add(n)));
            match open_at(fd, &tmp_name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => None,
                tmp => Some(tmp.map(|tmp| (tmp_name, tmp))),
            }
        })
        .unwrap_or_else(|| Err(crate::fsio::other("cannot make a unique temporary file")))?;
    // A temporary file that frn cannot identify stays.
    let mine = facts(&tmp)?.id;
    let got = (|| {
        let mut buf = vec![0; 64 << 10];
        loop {
            match src.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => tmp.write_all(crate::text::slice_to(&buf, n))?,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        chmod_fd(&tmp, mode & 0o777)?;
        tmp.sync_all()?;
        #[cfg(test)]
        crate::tests::wait_if_held(&path.with_file_name(".frn-copy"));
        let from = cstring(&tmp_name)?;
        for n in 1..100 {
            let to =
                copy_name(name.as_os_str().as_bytes(), n).ok_or_else(|| crate::fsio::other("the name is too long"))?;
            match rename_at(fd, &from, fd, &cstring(Path::new(&to))?, libc::RENAME_NOREPLACE) {
                Ok(()) if id_at(fd, Path::new(&to)) == Some(mine) => return Ok(dir.join(to)),
                Ok(()) => return Err(crate::fsio::other("frn made a copy but could not verify it")),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(no_flag(e, "this file system cannot rename without overwrite")),
            }
        }
        Err(crate::fsio::other("the names up to copy 99 are taken"))
    })();
    // Where another user can change the names, the name can lead to another file just after the check, so it stays.
    if got.is_err() && id_at(fd, &tmp_name) == Some(mine) && facts(&place).is_ok_and(|f| trash::guards(&f)) {
        let _ = unlink_at(fd, &tmp_name, 0);
    }
    got
}

impl App {
    /// The pin of the folder that frn shows, for an action that changes it.
    fn pin_to_change(&self) -> io::Result<RootPin> {
        let why =
            if self.root_rejected { "the folder that frn shows was replaced" } else { "frn still checks the folder" };
        self.root_pin.clone().ok_or_else(|| crate::fsio::other(why))
    }

    pub(super) fn name_key(&mut self, code: KeyCode, ctrl: bool, alt: bool, shift: bool, repeat: bool) {
        let Some((naming, bar)) = &mut self.naming else { return };
        match code {
            KeyCode::Esc => self.naming = None,
            KeyCode::Enter => self.name_done(AfterName::Stay),
            KeyCode::Up if !ctrl && !alt && !shift => self.name_done_move(-1),
            KeyCode::Down if !ctrl && !alt && !shift => self.name_done_move(1),
            KeyCode::Right if ctrl && !shift => self.name_done(AfterName::Edit),
            // Fresh Right (or Shift-Right while Shift is still held) at the end of an inline rename selects all.
            KeyCode::Right
                if !ctrl
                    && !alt
                    && matches!(naming, Naming::Rename(..))
                    && bar.selection().is_none()
                    && bar.at_end() =>
            {
                if !repeat {
                    bar.select_all();
                }
            }
            KeyCode::Char('c') if ctrl => self.bar_copy(FieldKind::Rename, false),
            KeyCode::Char('x') if ctrl => self.bar_copy(FieldKind::Rename, true),
            _ => _ = bar.edit_key(code, ctrl, alt, shift),
        }
    }

    /// Computes the post-commit tree step for Up or Down while editing a name, preserving the pre-rename neighbor so
    /// alphabetical re-sorts keep walking cleanly through the folder.
    pub(super) fn name_done_move(&mut self, delta: isize) {
        let after = match &self.naming {
            Some((Naming::Rename(old, _), _)) => {
                let at = self.tree.rows.exact_index(old).unwrap_or(self.tree.sel);
                if delta < 0 && at == 0 {
                    AfterName::Root
                } else if let Some(row) = at.checked_add_signed(delta).and_then(|j| self.tree.rows.get(j)) {
                    AfterName::Neighbor { path: row.path(), delta }
                } else {
                    AfterName::Clamp
                }
            }
            Some((Naming::New(..), _)) => AfterName::Step(delta),
            None => return,
        };
        self.name_done(after);
    }

    /// Takes the waiting Ctrl-N step once the new row shows, from its own row. Drops it when the tree has settled
    /// without that row, or when the user has gone somewhere else.
    pub(super) fn pending_step(&mut self) -> bool {
        let Some((path, delta, opens)) = self.pending_create_step.take() else { return false };
        if !self.can_follow_name(opens) {
            self.tree.forget_want_of(&path);
            return false;
        }
        match self.tree.row_index(&path) {
            Some(i) => {
                self.tree.forget_want_of(&path);
                self.tree.sel = i;
                self.finish_name_move(AfterName::Step(delta), None);
                true
            }
            // A lay out can drop the want while another read runs, so only a settled tree means the row is gone.
            None if self.tree.busy() => {
                self.pending_create_step = Some((path, delta, opens));
                false
            }
            None => {
                self.tree.forget_want_of(&path);
                false
            }
        }
    }

    /// A later key, click or paste drops a waiting Ctrl-N step and the reveal of its path (only that path).
    pub(super) fn cancel_pending(&mut self) {
        self.reset_git_interval();
        #[cfg(feature = "git")]
        {
            self.pending_jump = None;
        }
        self.tree.pend = None; // and any pending selection waiting after Alt-G
        if let Some((path, ..)) = self.pending_create_step.take() {
            self.tree.forget_want_of(&path);
        }
    }

    fn intent(&self) -> Intent {
        Intent {
            root_ver: self.root_ver,
            navigation_id: self.tree.navigation_id,
            opens: self.opens,
            root_selected: self.tree.root_selected,
            selected: self.tree.selected().map(|r| r.path()),
        }
    }

    /// True when nothing took the keys, moved the selection or changed the tree since an action began with `intent`.
    fn still(&self, intent: &Intent) -> bool {
        self.can_follow_name(intent.opens)
            && self.root_ver == intent.root_ver
            && self.tree.navigation_id == intent.navigation_id
            && self.tree.root_selected == intent.root_selected
            && match (self.tree.selected(), &intent.selected) {
                (Some(row), Some(path)) => row.path_eq(path),
                (None, None) => true,
                _ => false,
            }
    }

    /// A finished action still updates listings after a root change, but cannot restore the old undo record.
    fn remember_move(&mut self, intent: &Intent, from: &Path, to: PathBuf, ids: (Key, Key), back: Option<Key>) {
        if self.root_ver == intent.root_ver {
            self.last_move = Some(LastMove { from: from.to_path_buf(), to, ids, back });
        }
    }

    #[inline(never)]
    fn name_notice(&mut self, path: &Path, action: &str, target: &str) {
        let name = leaf_text(path);
        self.set_msg(format!("{name} {action} {target}"), Tone::Named(name.chars().count()));
    }

    pub(super) fn can_follow_name(&self, opens: u64) -> bool {
        self.focus == Focus::Tree
            && self.opens == opens
            && self.bar.is_none()
            && self.naming.is_none()
            && self.seek.is_none()
            && self.psearch.is_none()
            && !self.has_git_overlay()
            && self.prompt.is_none()
            && self.help.is_none()
    }

    pub(super) fn finish_name_move(&mut self, after: AfterName, renamed: Option<(&Path, &Path)>) {
        match after {
            AfterName::Stay | AfterName::Clamp => {}
            AfterName::Root => {
                self.tree.select_root();
                self.preview();
            }
            AfterName::Neighbor { path, delta } => {
                // The neighbor wins over the reveal of the new name, which a late listing would honor otherwise.
                self.tree.forget_want();
                let target = renamed.and_then(|(old, new)| tree::moved(&path, old, new)).unwrap_or(path);
                if let Some(i) = self.tree.rows.exact_index(&target) {
                    self.tree.sel = i;
                } else {
                    self.tree.move_by(delta);
                }
                self.preview();
            }
            AfterName::Step(delta) => {
                self.tree.move_by(delta);
                self.preview();
            }
            AfterName::Edit => self.edit(),
        }
    }

    /// Enter, Up, Down or Ctrl-Right in the name field: makes the new item or renames the selected one, then applies
    /// any follow-up move. An error keeps the field open without moving.
    #[inline(never)]
    pub(super) fn name_done(&mut self, after: AfterName) {
        let Some((naming, bar)) = self.naming.take() else { return };
        // Enter with no change keeps the name, also a name with a space at an end.
        if let Naming::Rename(old, _) = &naming
            && old.file_name().is_some_and(|n| n.to_string_lossy() == bar.text())
        {
            return self.finish_name_move(after, None);
        }
        // A trailing space is a valid Linux filename byte and stays preserved.
        let name = bar.text().trim_start().to_string();
        let key = match &naming {
            _ if name.is_empty() => return self.finish_name_move(after, None),
            Naming::New(dir, _) => dir.join(&name),
            Naming::Rename(old, _) => old.clone(),
        };
        // A Ctrl-N that got no key takes the key that the tree has now, if any.
        let tree = &self.tree;
        let ids = match &naming {
            Naming::New(dir, want) => check(want.or(tree.folder_key(dir)), tree.folder_key(dir)).map(|k| (k, k)),
            Naming::Rename(old, want) => check(*want, tree.listed(old)),
        };
        let (ids, root) = match ids.and_then(|ids| Ok((ids, self.pin_to_change()?))) {
            Ok(got) => got,
            Err(e) => return self.named(naming, bar, &name, self.intent(), after, Err(e), None),
        };
        // The item is made or renamed on its own thread.
        let intent = self.intent();
        let cap = if let Naming::Rename(old, _) = &naming { self.cap(old) } else { None };
        self.act(
            &key,
            Lost::None,
            Box::new(move || {
                let (follow, got) = match &naming {
                    Naming::New(dir, _) => (
                        None,
                        writelock::alone(|own| create(&own, &root, dir, &name, ids.0)).and_then(|(path, made)| {
                            #[cfg(test)]
                            crate::tests::wait_if_held(&dir.join(".frn-verify-create"));
                            // Keep the physical spelling for a later root change, and verify it still names this item.
                            let verified = fs::canonicalize(&path)
                                .ok()
                                .filter(|p| same(libc::AT_FDCWD, p, made, Stale::Unconfirmed).is_ok());
                            let path = if let Some(verified) = verified {
                                verified
                            } else {
                                same(libc::AT_FDCWD, &path, made, Stale::Unconfirmed)?;
                                path
                            };
                            Ok((path, (!name.ends_with('/')).then_some(made)))
                        }),
                    ),
                    Naming::Rename(old, _) => {
                        let to = plain(name.trim_end_matches('/')).and_then(|to| match to.components().count() {
                            1 => Ok(to),
                            _ => Err(crate::fsio::other("the new name cannot hold a folder")),
                        });
                        let (got, follow) = match to {
                            Ok(to) => shift(&root, old, ids, None, to, cap),
                            Err(e) => (Err(e), None),
                        };
                        (follow, got.map(|path| (path, None)))
                    }
                };
                Box::new(move |app: &mut App| app.named(naming, bar, &name, intent, after, got, follow))
            }),
        );
    }

    /// The end of Ctrl-N or F2. An error opens the name field again when no other name field is open. A new item in
    /// another listing than the one of the Enter only shows where it is, and a late rename takes the selection only
    /// when it is where the Enter left it.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn named(
        &mut self,
        naming: Naming,
        bar: Bar,
        name: &str,
        intent: Intent,
        after: AfterName,
        got: io::Result<(PathBuf, Option<Key>)>,
        follow: Follow,
    ) {
        let opens = intent.opens;
        let current = !matches!(naming, Naming::New(..)) || self.tree.navigation_id == intent.navigation_id;
        match (got, &naming) {
            (Ok((path, file)), Naming::New(dir, _)) => {
                if !current {
                    return self.refresh_created(&path, &dir.join(name));
                }
                let path = if path.starts_with(&self.tree.root) { path } else { dir.join(name) };
                self.tree.set_filter(String::new());
                self.tree.reveal(&path);
                self.git_run();
                let follow = self.can_follow_name(opens);
                if let AfterName::Step(delta) = after
                    && follow
                {
                    // A held listing has not shown the new row yet, so the step waits for it and no old row moves.
                    if self.tree.row_index(&path).is_none() {
                        self.pending_create_step = Some((path, delta, opens));
                        return;
                    }
                    return self.finish_name_move(after, None);
                }
                // The preview follows the selection only in the tree, so an open after the Enter stays shown.
                if self.focus == Focus::Tree {
                    self.preview();
                }
                // A file opens only when no other open came after the Enter (and no overlay opened for Ctrl-Right).
                if file.is_some()
                    && ((matches!(after, AfterName::Stay) && self.opens == opens)
                        || (matches!(after, AfterName::Edit) && follow))
                {
                    self.ask_open(path, None, file);
                } else if file.is_none() && matches!(after, AfterName::Edit) && follow {
                    self.edit();
                }
            }
            (Ok((path, _)), Naming::Rename(old, ids)) => {
                let still = self.still(&intent);
                self.relocated(old, &path, follow, still);
                self.name_notice(old, "renamed to", &leaf_text(&path));
                // A late rename moves the selection only from where the Enter left it, and the preview goes with it.
                if still {
                    if !matches!(after, AfterName::Neighbor { .. } | AfterName::Step(_)) {
                        self.preview();
                    }
                    self.finish_name_move(after, Some((old, &path)));
                }
                if let Some(ids) = ids {
                    self.remember_move(&intent, old, path, *ids, None);
                }
            }
            (Err(e), _) => {
                // A stale action keeps no name field, and the tree shows the folder as it is now.
                let leaf = Path::new(name).file_name().unwrap_or_default().to_string_lossy();
                let (old, at) = match &naming {
                    Naming::New(dir, _) => (None, self.rel(&dir.join(name))),
                    Naming::Rename(old, _) => {
                        (Some(old.file_name().unwrap_or_default().display()), self.rel(&old.with_file_name(&*leaf)))
                    }
                };
                let reason = stale(&e);
                let text = match (reason, old) {
                    (Some(Stale::Unconfirmed), None) => {
                        format!("made {leaf}, but frn could not verify the item at {at}, so it does not open it")
                    }
                    (Some(Stale::Unconfirmed), Some(old)) => {
                        format!("renamed {old} to {leaf}, but frn could not verify the item at {at}")
                    }
                    (Some(s), None) => {
                        let target = if current { &*leaf } else { &at };
                        format!("frn did not make {target}: {}", s.why("the folder"))
                    }
                    (Some(s), Some(old)) => format!("frn did not rename {old}: {}", s.why("it")),
                    (None, old) => {
                        let what = if old.is_none() { "create" } else { "rename" };
                        let target = if current { name } else { &at };
                        self.bad_s(format!("cannot {what} {target}: {e}"));
                        // The field opens again only in the listing of the Enter, and a rename only on a row that shows.
                        let editable = self.tree.navigation_id == intent.navigation_id
                            && match &naming {
                                Naming::Rename(old, _) => self.tree.rows.exact_index(old).is_some(),
                                Naming::New(..) => true,
                            };
                        if editable && self.can_follow_name(opens) {
                            (self.naming, self.field_rect) = (Some((naming, bar)), None);
                        }
                        return;
                    }
                };
                self.bad_s(text);
                if current {
                    self.tree.build();
                } else if matches!(reason, Some(Stale::Unconfirmed))
                    && let Naming::New(dir, _) = &naming
                {
                    let path = dir.join(name);
                    self.refresh_created(&path, &path);
                }
            }
        }
    }

    /// After F2 or a move of `old` to `new`: the open file, the preview, Ctrl-O, the cut item and the tree follow it.
    /// The open file follows only when it is still the one that the worker found at its new path. It takes the new
    /// stamp and folder id only when they were the ones that it knew, so a write by another program still conflicts.
    /// The selection goes to the new path only when the action is `current`.
    #[inline(never)]
    fn relocated(&mut self, old: &Path, new: &Path, follow: Follow, current: bool) {
        let own = self.owns(follow.as_ref().map(|f| &f.0));
        if let Some((d, (_, stamps, dirs, real))) = self.doc.as_mut().filter(|_| own).zip(follow) {
            if let Some((before, after)) = stamps {
                for stamp in [&mut d.disk.0, &mut d.seen].into_iter().filter(|s| **s == Some(before)) {
                    *stamp = Some(after);
                }
            }
            if d.disk.3 == Some(dirs.0) {
                d.disk.3 = Some(dirs.1);
            }
            // A moved open file takes a new gutter identity, so a move away and back reuses no old tag.
            (d.path, d.real_target, d.saves) = (tree::moved(&d.path, old, new).unwrap_or_default(), real, d.saves + 1);
        }
        // The preview, Ctrl-O and the cut item follow the item.
        let cut = self.cut.as_mut().map(|c| &mut c.0);
        for p in [self.view.as_mut().map(|v| &mut v.path), self.prev.as_mut().map(|p| &mut p.0), cut] {
            if let Some(p) = p.filter(|p| p.starts_with(old)) {
                *p = tree::moved(p, old, new).unwrap_or_default();
            }
        }
        // A cut item that a drag moved to another folder has another folder key, so it is no longer marked.
        self.cut.take_if(|c| c.0.as_os_str() == new.as_os_str() && old.parent() != new.parent());
        // Alt-D does not follow the item, and the preview reads it again with no gutter read.
        self.clear_diff_under(old);
        let root_pin = self.root_pin.clone();
        if let Some(v) = self.view.as_mut().filter(|v| v.path.starts_with(new)) {
            (v.content, v.job) = (Content::Note("loading".into()), None);
            v.load(root_pin, None);
        }
        if self.pending_view.as_ref().is_some_and(|p| p.path.starts_with(old)) {
            self.pending_view = None;
        }
        self.tree.moved(old, new, current);
        if !current && self.focus == Focus::Tree {
            // The listing can show another row at the selection now, so the preview and Enter go to the row that shows.
            self.preview();
        }
        self.git_run();
        // A new extension can change the syntax colors.
        if let Some(d) = &mut self.doc {
            d.syntax = Syntax::new(&d.path);
        }
        if let Some(v) = &mut self.view {
            v.syntax = Syntax::new(&v.path);
        }
    }

    /// Ctrl-V or a drop: moves the item `cut` into the folder `dir` on its own thread. An item in `dir` already stays
    /// where it is, with a notice for Ctrl-V. A drop gives `shown`, the key of the folder that the drag showed: when the
    /// folder at `dir` has another key or none now, the drop moves nothing and gives no notice. Gives the item back when
    /// nothing started (it is in `dir` already, or the folder still reads or is gone), so a Ctrl-V can try again.
    #[inline(never)]
    pub(super) fn move_into(&mut self, cut: Cut, dir: PathBuf, shown: Option<Option<Key>>) -> Option<Cut> {
        if cut.0.parent().is_some_and(|p| p.as_os_str() == dir.as_os_str()) {
            if shown.is_none() {
                self.bad_s(format!("{} is already in that folder", crate::fsio::leaf_text(&cut.0)));
            }
            return Some(cut);
        }
        if !self.sync_tree_target(&dir) {
            return Some(cut);
        }
        let Some(key) = self.tree.creation_key(&dir) else {
            self.bad("that folder is gone");
            return Some(cut);
        };
        if shown.is_some_and(|shown| shown.is_none() || shown != key) {
            return Some(cut);
        }
        let (old, listed) = cut;
        let ready = check(listed, self.tree.listed(&old))
            .and_then(|ids| Ok((ids, Some(key.ok_or_else(|| Stale::Unchecked.err())?), self.pin_to_change()?)));
        let new = dir.join(old.file_name().unwrap_or_default());
        self.shift_to(old, new, ready, false);
        None
    }

    /// Moves or renames the item `old` to `new` on its own thread (`shift`), for Ctrl-V, a drop and Ctrl-Z (`undo`).
    /// `ready` holds the keys of the folder of `old` and of the item, the key of the folder of `new` for a move, and the
    /// pinned root.
    #[inline(never)]
    fn shift_to(
        &mut self,
        old: PathBuf,
        new: PathBuf,
        ready: io::Result<((Key, Key), Option<Key>, RootPin)>,
        undo: bool,
    ) {
        let (cap, intent) = (self.cap(&old), self.intent());
        self.act(
            &old.clone(),
            Lost::None,
            Box::new(move || {
                let (dir, name) = (new.parent().unwrap_or(&new), Path::new(new.file_name().unwrap_or_default()));
                let (got, follow, keys) = match ready {
                    Ok(((was, item), key, root)) => {
                        let (got, follow) = shift(&root, &old, (was, item), key.map(|key| (dir, key)), name, cap);
                        (got, follow, key.filter(|_| !undo).map(|key| (was, item, key)))
                    }
                    Err(e) => (Err(e), None, None),
                };
                Box::new(move |app: &mut App| {
                    app.moved_to(&old, new.parent().unwrap_or(&new), got, follow, &intent, keys)
                })
            }),
        );
    }

    /// The end of a move of `old` into `dir`, or with no `keys` of Ctrl-Z. The listings and the open file always follow
    /// it. The selection, the preview and a folder name relative to the root follow only the `intent` that the move
    /// began with. `keys` (of the folder that the item left, of the item and of `dir`) let Ctrl-Z take the move back.
    #[inline(never)]
    fn moved_to(
        &mut self,
        old: &Path,
        dir: &Path,
        got: io::Result<PathBuf>,
        follow: Follow,
        intent: &Intent,
        keys: Option<(Key, Key, Key)>,
    ) {
        let current = self.still(intent);
        let to = match dir.strip_prefix(&self.tree.root) {
            Ok(rel) if current => format!("./{}", rel.to_string_lossy()),
            _ => pathbar::shown(dir),
        };
        let e = match got {
            Ok(new) => {
                self.relocated(old, &new, follow, current);
                if current {
                    self.preview();
                }
                if let Some((was, item, now)) = keys {
                    self.name_notice(old, "moved to", &to);
                    self.remember_move(intent, old, new, (now, item), Some(was));
                } else {
                    // Ctrl-Z already took its record. A newer move may have finished while it ran.
                    self.name_notice(&new, "is back in", &to);
                }
                return;
            }
            Err(e) => e,
        };
        let leaf = leaf_text(old);
        let text = match stale(&e) {
            None => return self.bad_s(format!("cannot move {leaf}: {e}")),
            Some(Stale::Unconfirmed) => format!("moved {leaf} to {to}, but frn could not verify the item there"),
            Some(s) => format!("frn did not move {leaf}: {}", s.why("it")),
        };
        // A stale or unverified move shows the folders as they are now.
        self.tree.build();
        self.bad_s(text);
    }

    pub(super) fn refresh_created(&mut self, verified: &Path, submitted: &Path) {
        let root = &self.tree.root;
        let overlaps = verified.starts_with(root);
        if overlaps || submitted.starts_with(root) || !self.tree.filter.is_empty() {
            let path = if overlaps { verified } else { submitted };
            self.tree.refresh_created(path);
            self.git_run();
        }
    }

    /// Moves an item to the trash. A clean open file in it closes. Unsaved edits stay in memory. An item that cannot go
    /// to the trash stays where it is.
    pub(super) fn delete(&mut self, path: PathBuf, id: (Key, Key)) {
        let trash = self.trash.clone().ok_or_else(|| crate::fsio::other("no home folder"));
        let (ready, cap) = (trash.and_then(|trash| Ok((trash, self.pin_to_change()?))), self.cap(&path));
        self.act(
            &path.clone(),
            Lost::None,
            Box::new(move || {
                let mut slot = None;
                let got = ready.and_then(|(trash, root)| trash::put_at(&path, id, &trash, &root, &mut slot));
                // A clean open file closes only when it went to the Trash with the item.
                let gone = |(_, p, key): &Cap| {
                    let at = tree::moved(p, &path, Path::new(slot.as_ref()?))?;
                    let files = std::os::fd::AsRawFd::as_raw_fd(got.as_ref().ok()?);
                    Some(tree::key_at(files, &at, true).ok()?.0 == *key)
                };
                let own = cap.filter(|cap| gone(cap) == Some(true));
                Box::new(move |app: &mut App| app.trashed(&path, got.map(drop), slot, own))
            }),
        );
    }

    /// The open file when it is `item` or inside it.
    pub(super) fn cap(&self, item: &Path) -> Option<Cap> {
        let d = self.doc.as_ref().filter(|d| d.path.starts_with(item))?;
        Some((d.open, d.path.clone(), d.key?))
    }

    /// True when the open file is still the one of `cap`: the same open, path and key.
    pub(super) fn owns(&self, cap: Option<&Cap>) -> bool {
        self.doc.as_ref().zip(cap).is_some_and(|(d, c)| (d.open, &d.path, d.key) == (c.0, &c.1, Some(c.2)))
    }

    /// The end of a delete. frn removes nothing from the Trash, so an error after the record was there
    /// names its `slot`: the name in `files`, and with `.trashinfo` in `info`.
    #[inline(never)]
    pub(super) fn trashed(
        &mut self,
        path: &Path,
        got: io::Result<()>,
        slot: Option<std::ffi::OsString>,
        own: Option<Cap>,
    ) {
        if let Err(e) = got {
            let (name, leaf) = (self.rel(path), path.file_name().unwrap_or_default().display());
            let text = match stale(&e) {
                Some(Stale::Unconfirmed) => {
                    format!("moved {leaf} to {}, but frn could not verify the item there", trash::BIN)
                }
                Some(s) => format!("frn did not move {leaf} to {}: {}", trash::BIN, s.why("it")),
                None if e.kind() == io::ErrorKind::Unsupported => format!("kept {name}: {e}"),
                None => format!("cannot delete {name}: {e}"),
            };
            let slot = slot.map(|s| crate::text::clean(&s.to_string_lossy()));
            let text = text + &slot.map_or_else(String::new, |s| format!(" (see {s} in {})", trash::BIN));
            if stale(&e).is_some() {
                self.tree.changed_path(path);
            }
            return self.bad_s(text);
        }
        if self.owns(own.as_ref()) && self.doc.as_ref().is_some_and(|d| !d.buf.dirty()) {
            self.doc = None;
        }
        if self.view.as_ref().is_some_and(|v| v.path.starts_with(path)) {
            self.view = None;
        }
        self.clear_diff_under(path);
        if self.pending_view.as_ref().is_some_and(|v| v.path.starts_with(path)) {
            self.pending_view = None;
        }
        self.cut.take_if(|c| c.0.starts_with(path));
        self.last_move.take_if(|m| m.to.starts_with(path) || m.from.starts_with(path));
        self.focus = Focus::Tree;
        self.tree.changed_path(path);
        self.git_run();
        self.preview();
        let name = path.file_name().map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy());
        self.msg = Some(moved(&name));
    }

    /// Ctrl-Z in the tree: the item of the last move or rename goes back, with each check of a move (`shift_to`). It
    /// must still be the item that frn moved, in the folder that frn moved it into, and frn never replaces an item at its
    /// old name.
    #[inline(never)]
    pub(super) fn undo_move(&mut self) {
        let Some(LastMove { from, to, ids, back }) = self.last_move.take() else {
            // The whole notice is grey.
            return self.set_msg("nothing to undo".into(), Tone::Named(15));
        };
        let ready = self.pin_to_change().map(|root| (ids, back, root));
        self.shift_to(to, from, ready, true);
    }

    /// Ctrl-D in the tree: a copy of the selected regular file in its folder, made on its own thread (`copy`).
    #[inline(never)]
    pub(super) fn duplicate(&mut self) {
        let Some((path, false)) = self.selected_item() else { return self.bad(ONLY_FILES) };
        let Some(listed) = self.settled(&path, false) else { return };
        let ready = listed.ok_or_else(|| Stale::Unchecked.err()).and_then(|ids| Ok((ids, self.pin_to_change()?)));
        let intent = self.intent();
        self.act(
            &path.clone(),
            Lost::None,
            Box::new(move || {
                let got = ready.and_then(|(ids, root)| writelock::alone(|own| copy(&own, &root, &path, ids)));
                Box::new(move |app: &mut App| app.duplicated(&path, got, &intent))
            }),
        );
    }

    /// The end of Ctrl-D. The copy takes the selection only while the user is where Ctrl-D left them, with no filter.
    #[inline(never)]
    fn duplicated(&mut self, path: &Path, got: io::Result<PathBuf>, intent: &Intent) {
        match got {
            Ok(copy) => {
                let still = self.still(intent) && self.tree.filter.is_empty();
                self.refresh_created(&copy, &copy);
                if still {
                    self.tree.reveal(&copy);
                    self.preview();
                }
                self.name_notice(path, "duplicated as", &leaf_text(&copy));
            }
            Err(e) => {
                // A stale item shows the folder as it is now.
                let reason = if let Some(reason) = stale(&e) {
                    self.tree.build();
                    reason.why("it")
                } else {
                    e.to_string()
                };
                self.bad_s(format!("cannot duplicate {}: {reason}", leaf_text(path)));
            }
        }
    }
}
