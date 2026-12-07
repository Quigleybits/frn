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

/// F2: a new name in the same folder, for the item `item` in the folder `parent` that frn listed. An item
/// with that name is never replaced, atomically via `renameat2(RENAME_NOREPLACE)`. A kernel or file system without it
/// gives an error, and nothing moves. Landlock lets frn move no device, socket or FIFO, so frn refuses one on each kernel.
pub(super) fn rename(
    own: &Own,
    root: &RootPin,
    old: &Path,
    name: &str,
    (parent, item): (Key, Key),
) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    let name = name.trim_end_matches('/');
    if plain(name)?.components().count() != 1 {
        return Err(crate::fsio::other("the new name cannot hold a folder"));
    }
    let (new, from, to) = (old.with_file_name(name), Path::new(old.file_name().unwrap_or_default()), Path::new(name));
    let dir = pinned(old.parent().unwrap_or(old), parent)?;
    let (fd, from_c, to_c) = (dir.as_raw_fd(), cstring(from)?, cstring(to)?);
    let (key, mode) = tree::key_at(fd, from, false).map_err(|_| Stale::Changed.err())?;
    if key != item {
        return Err(Stale::Changed.err());
    }
    if !matches!(mode & libc::S_IFMT, libc::S_IFREG | libc::S_IFDIR | libc::S_IFLNK) {
        return Err(crate::fsio::other("frn renames only files, folders and links"));
    }
    enter(own, root, &dir, true)?;
    #[cfg(test)]
    crate::tests::at("rename", old);
    #[cfg(test)]
    crate::tests::wait_if_held(&old.with_file_name(".frn-move"));
    rename_at(fd, &from_c, fd, &to_c, libc::RENAME_NOREPLACE).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => io::Error::new(e.kind(), format!("{name} already exists")),
        _ => no_flag(e, "this file system cannot rename without overwrite"),
    })?;
    // Verify that the item at the new name in the folder is the one that frn moved, then run the path check.
    // Known limit: on overlayfs with index=off a renamed lower-layer hard link gets a new inode, so this says Unconfirmed.
    same(fd, to, item, Stale::Unconfirmed)?;
    same(libc::AT_FDCWD, &new, item, Stale::Unconfirmed).map(|()| new)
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

    pub(super) fn can_follow_name(&self, opens: u64) -> bool {
        self.focus == Focus::Tree
            && self.opens == opens
            && self.bar.is_none()
            && self.naming.is_none()
            && self.seek.is_none()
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
            Err(e) => return self.named(naming, bar, &name, self.opens, after, Err(e), None, None, true),
        };
        // The item is made or renamed on its own thread (R-F5-1 of fix 5).
        let (opens, navigation) = (self.opens, self.tree.navigation_id);
        let watch = self.doc.as_ref().is_some_and(|d| matches!(&naming, Naming::Rename(old, _) if d.path == *old));
        let cap = if let Naming::Rename(old, _) = &naming { self.cap(old) } else { None };
        self.act(
            &key,
            Lost::None,
            Box::new(move || {
                let (own, stamps, got) = match &naming {
                    Naming::New(dir, _) => (
                        None,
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
                        // Only the open file needs its stamps, so a rename of a link does not follow it.
                        let before = watch.then(|| stamp(old)).flatten();
                        let got = writelock::alone(|own| rename(&own, &root, old, &name, ids));
                        // The open file follows only when its new path, resolved to the end, leads to the file of its key,
                        // and its stamp after the move comes from that one pin.
                        let doc = cap.zip(got.as_ref().ok()).and_then(|(cap, new)| {
                            let (_, meta, ..) = pin(&tree::moved(&cap.1, old, new)?).ok().filter(|f| f.2 == cap.2)?;
                            Some((cap, stamp_of(&meta)))
                        });
                        // A rename moves only the change time. A new modified time or size is a write by another program.
                        let stamps =
                            before.zip(doc.as_ref().and_then(|d| d.1)).filter(|(b, a)| (a.0, a.1) == (b.0, b.1));
                        (doc.map(|d| d.0), stamps, got.map(|path| (path, None)))
                    }
                };
                Box::new(move |app: &mut App| {
                    let current = !matches!(naming, Naming::New(..)) || app.tree.navigation_id == navigation;
                    app.named(naming, bar, &name, opens, after, got, stamps, own, current);
                })
            }),
        );
    }

    /// The end of Ctrl-N or F2. An error opens the name field again when no other name field is open.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn named(
        &mut self,
        naming: Naming,
        bar: Bar,
        name: &str,
        opens: u64,
        after: AfterName,
        got: io::Result<(PathBuf, Option<Key>)>,
        stamps: Moved,
        own: Option<Cap>,
        current: bool,
    ) {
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
            (Ok((path, _)), Naming::Rename(old, _)) => {
                // On Linux the rename moves the change time of the item, so the open file takes its new stamp when it
                // had no other change.
                // The open file follows only when it is still the one that the worker found at its new path.
                let own = self.owns(own.as_ref());
                if let (Some(d), Some((before, after_stamp))) =
                    (self.doc.as_mut().filter(|d| own && d.path == *old), stamps)
                {
                    for stamp in [&mut d.disk.0, &mut d.seen].into_iter().filter(|s| **s == Some(before)) {
                        *stamp = Some(after_stamp);
                    }
                }
                // The open file, the preview and Ctrl-O follow the item.
                for p in [
                    self.doc.as_mut().filter(|_| own).map(|d| &mut d.path),
                    self.view.as_mut().map(|v| &mut v.path),
                    self.prev.as_mut().map(|p| &mut p.0),
                ] {
                    if let Some(p) = p.filter(|p| p.starts_with(old)) {
                        *p = tree::moved(p, old, &path).unwrap_or_default();
                    }
                }
                // A moved open file takes a new gutter identity, so a rename away and back reuses no old tag.
                _ = self.doc.as_mut().filter(|d| own && d.path.starts_with(&path)).map(|d| d.saves += 1);
                // Alt-D does not follow the item, and the preview reads it again with no gutter read.
                self.clear_diff_under(old);
                let root_pin = self.root_pin.clone();
                if let Some(v) = self.view.as_mut().filter(|v| v.path.starts_with(&path)) {
                    (v.content, v.job) = (Content::Note("loading".into()), None);
                    v.load(root_pin, None);
                }
                if self.pending_view.as_ref().is_some_and(|p| p.path.starts_with(old)) {
                    self.pending_view = None;
                }
                let old_name = crate::fsio::leaf_text(old);
                let new_name = crate::fsio::leaf_text(&path);
                self.set_msg(format!("{old_name} renamed to {new_name}"), Tone::Named(old_name.chars().count()));
                self.tree.moved(old, &path);
                if self.tree.filter.is_empty() {
                    self.tree.reveal(&path);
                }
                self.git_run();
                // A new extension can change the syntax colors.
                if let Some(d) = &mut self.doc {
                    d.syntax = Syntax::new(&d.path);
                }
                if let Some(v) = &mut self.view {
                    v.syntax = Syntax::new(&v.path);
                }
                let follow = self.can_follow_name(opens);
                if matches!(after, AfterName::Neighbor { .. } | AfterName::Step(_)) && follow {
                    return self.finish_name_move(after, Some((old, &path)));
                }
                // A late rename moves the selection, so the preview goes with it.
                if self.focus == Focus::Tree {
                    self.preview();
                }
                if follow {
                    self.finish_name_move(after, Some((old, &path)));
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
                        if current && self.can_follow_name(opens) {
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

    /// The end of a delete (R-F5-1 of fix 5). frn removes nothing from the Trash, so an error after the record was there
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
        self.focus = Focus::Tree;
        self.tree.changed_path(path);
        self.git_run();
        self.preview();
        let name = path.file_name().map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy());
        self.msg = Some(moved(&name));
    }
}
