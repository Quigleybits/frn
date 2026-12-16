use super::*;

/// Probes stamp, canonical target path, hard-link count, and optional kernel `beneath()` status through a single
/// non-blocking `O_PATH` handle.
pub(super) fn probe_target(
    path: &Path,
    boundary: Option<&RootPin>,
) -> (Option<Stamp>, Option<PathBuf>, u64, bool, bool) {
    use std::os::unix::fs::MetadataExt;
    let Ok(opath) = open_at(libc::AT_FDCWD, path, libc::O_PATH) else {
        return (None, None, 0, false, false);
    };
    let Ok(meta) = opath.metadata() else {
        return (None, None, 0, false, false);
    };
    let st = stamp_of(&meta);
    let links = meta.nlink();
    let real = fs::read_link(fd_path(&opath)).ok();
    match boundary.map(|pin| beneath(pin, &opath)) {
        Some(Beneath::Inside(p)) => (st, Some(p), links, false, false),
        Some(Beneath::Outside(p)) => (st, Some(p), links, true, false),
        Some(Beneath::Replaced) => (st, real, links, true, true),
        Some(Beneath::Unchecked(_)) => (st, real, links, true, false),
        None => (st, real, links, false, false),
    }
}

/// True when the folder `dir` is still the one above `path` and has no entry at its name, also no link. Any other
/// error of the lookup gives false.
#[inline(never)]
pub(super) fn absent(path: &Path, dir: Option<Id>) -> bool {
    dir.is_some()
        && path.parent().and_then(id_of) == dir
        && open_at(libc::AT_FDCWD, path, libc::O_PATH | libc::O_NOFOLLOW)
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// Opens `target`'s parent directory first, requires its `(dev, ino)` identity (and file handle key when available),
/// and opens the leaf relative to that handle with `O_PATH | O_NOFOLLOW` so the file and its parent always come from
/// the exact same directory handle and save conflict protection never skips the parent directory check.
pub(super) fn pin_leaf(target: &Path) -> io::Result<(fs::File, fs::Metadata, Id, Option<Key>)> {
    use std::os::fd::AsRawFd;
    if !target.as_os_str().as_encoded_bytes().ends_with(b"/")
        && let (Some(parent), Some(leaf)) = (target.parent(), target.file_name())
    {
        let dir = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
        let place = here(dir, true)?;
        let dir_key = tree::key_of(&place);
        let dir_id = match dir_key {
            Some(k) => (k.dev, k.ino),
            None => {
                let id = ident(&place)?;
                (id.0, id.1)
            }
        };
        let pin = open_at(place.as_raw_fd(), Path::new(leaf), libc::O_PATH | libc::O_NOFOLLOW)?;
        #[cfg(test)]
        crate::tests::wait_if_held(&target.with_file_name(".frn-pin"));
        let meta = pin.metadata()?;
        return Ok((pin, meta, dir_id, dir_key));
    }
    Err(crate::fsio::os_err(libc::EISDIR))
}

/// The file that `path` leads to, pinned relative to its parent handle with `O_PATH | O_NOFOLLOW`, returning the leaf
/// handle, metadata, leaf key, parent directory id and key, the canonical resolved target path (covering both leaf and
/// parent-directory symlinks), and whether the leaf itself was a symlink.
#[allow(clippy::type_complexity)]
pub(super) fn pin(path: &Path) -> io::Result<(fs::File, fs::Metadata, Key, Id, Option<Key>, Option<PathBuf>, bool)> {
    let mut cur = path.to_path_buf();
    let mut is_link = false;
    for _ in 0..8 {
        let (pin, meta, dir_id, dir_key) = pin_leaf(&cur)?;
        if !meta.file_type().is_symlink() {
            let key = tree::key_of(&pin).ok_or_else(|| io::Error::other("no key"))?;
            let real_target = fs::read_link(fd_path(&pin)).ok();
            return Ok((pin, meta, key, dir_id, dir_key, real_target, is_link));
        }
        is_link = true;
        cur = fs::canonicalize(&cur)?;
    }
    Err(crate::fsio::os_err(libc::ELOOP))
}

/// Pins `rel` strictly beneath `pin.fd` (`RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV`, `O_PATH`) and
/// requires `S_IFREG` before any readable open, mirroring `pin()`'s return tuple for `read_at`.
#[allow(clippy::type_complexity)]
#[inline(never)]
fn pin_strict(
    rel: &Path,
    pin: &RootPin,
) -> io::Result<(fs::File, fs::Metadata, Key, Id, Option<Key>, Option<PathBuf>, bool)> {
    use std::os::fd::AsRawFd;
    let c_rel = crate::fsio::cstring(rel)?;
    let (opath, st) = crate::search::pin_contained(pin.fd.as_raw_fd(), &c_rel, false)?;
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(crate::fsio::other("not a regular file"));
    }
    let meta = opath.metadata()?;
    let key = tree::key_of(&opath).ok_or_else(|| crate::fsio::other("no key"))?;
    let parent_rel = rel.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let (pdir, pst) = crate::search::pin_contained(pin.fd.as_raw_fd(), &crate::fsio::cstring(parent_rel)?, true)?;
    Ok((opath, meta, key, (pst.st_dev, pst.st_ino), tree::key_of(&pdir), None, false))
}

/// The stamp, the ids, the key, canonical resolved target, link count, kernel `beneath()` result, and the text up to
/// `limit` bytes of the file that `path` leads to, all through one `pin`.
/// Never reads file bytes when `boundary` is absent or verification fails; when `strict_rel` is `Some`, refuses
/// symlinks, mount crossings, non-regular files, and `Beneath::Outside` before reading any bytes.
pub(super) fn read_at(
    path: &Path,
    limit: u64,
    want: Option<Key>,
    boundary: Option<&RootPin>,
    strict_rel: Option<&Path>,
) -> (Opened, Result<String, (String, bool)>) {
    use std::os::unix::fs::MetadataExt;
    let pinned = match (strict_rel, boundary) {
        (Some(rel), Some(b)) => pin_strict(rel, b),
        (Some(_), None) => Err(crate::fsio::other("cannot verify folder boundary")),
        (None, _) => pin(path),
    };
    let (pin, meta, key, dir_id, dir_key, mut real_target, leaf_is_link) = match pinned {
        Ok(pin) => pin,
        Err(e) => {
            return (
                (None, (None, None), None, None, None, None, 0, strict_rel.is_some(), false),
                Err((format!("cannot read the file: {e}"), false)),
            );
        }
    };
    let stamp = stamp_of(&meta);
    let links = meta.nlink();
    let ids = (Some((meta.dev(), meta.ino())), Some(dir_id));
    let parent_key = dir_key.filter(|_| !leaf_is_link);
    let kernel_outside = match boundary.map(|b| beneath(b, &pin)) {
        Some(Beneath::Inside(p)) => {
            real_target = Some(p);
            false
        }
        Some(Beneath::Outside(_)) if strict_rel.is_some() => {
            return (
                (stamp, ids, Some(key), parent_key, None, real_target, links, true, false),
                Err(("file is outside the opened folder".into(), false)),
            );
        }
        Some(Beneath::Outside(p)) => {
            real_target = Some(p);
            true
        }
        Some(Beneath::Replaced) => {
            return (
                (stamp, ids, Some(key), parent_key, None, real_target, links, true, true),
                Err(("folder changed while verifying containment".into(), false)),
            );
        }
        Some(Beneath::Unchecked(e)) => {
            let transient = e.kind() != io::ErrorKind::Unsupported;
            return (
                (stamp, ids, Some(key), parent_key, None, real_target, links, true, false),
                Err((format!("cannot verify folder boundary: {e}"), transient)),
            );
        }
        None => {
            return (
                (stamp, ids, Some(key), parent_key, None, real_target, links, true, false),
                Err(("cannot verify folder boundary".into(), true)),
            );
        }
    };
    if want.is_some_and(|w| w != key) {
        return (
            (stamp, ids, Some(key), parent_key, None, real_target, links, kernel_outside, false),
            Err(("it changed after frn made it".into(), false)),
        );
    }
    if limit == 0 {
        return (
            (stamp, ids, Some(key), parent_key, None, real_target, links, kernel_outside, false),
            Ok(String::new()),
        );
    }
    let text = match preview::read_known_at(path, &fd_path(&pin), Ok(meta), limit) {
        Ok((text, false)) if pin.metadata().ok().as_ref().and_then(stamp_of) == stamp => Ok(text),
        Ok(_) => Err(("the file changed while frn read it".into(), false)),
        Err(note) => Err((note, false)),
    };
    let held_pin = (text.is_ok() && parent_key.is_some()).then_some(pin);
    ((stamp, ids, Some(key), parent_key, held_pin, real_target, links, kernel_outside, false), text)
}

#[cfg(test)]
pub(crate) fn read_at_for_test(path: &Path, boundary: Option<&RootPin>) -> (bool, bool, Result<String, String>) {
    let (at, text) = read_at(path, MAX_BYTES, None, boundary, None);
    (at.7, at.8, text.map_err(|(m, _)| m))
}

/// An open or a reload refuses a text of more than `MAX_LINES` lines before it makes the buffer. `read_at` stays
/// free of this limit.
pub(super) fn editable(text: String) -> Result<String, String> {
    match crate::buffer::lines_of(&text) > MAX_LINES {
        true => Err(format!("too many lines, limit {MAX_LINES}")),
        false => Ok(text),
    }
}

impl App {
    /// Editing starts on the shown file. Focusing an already-open file keeps the tree scroll, selection and collapsed
    /// folders intact; opening a different file asks first when unsaved edits exist.
    pub(super) fn edit(&mut self) {
        self.flush_preview();
        let path = if let Some(pending) = self.pending_view.take() {
            self.view_gen.fetch_add(1, Ordering::Relaxed);
            pending.path
        } else if let Some(view) = &self.view {
            view.path.clone()
        } else {
            if self.doc.is_some() {
                self.focus = Focus::Edit;
            }
            return;
        };
        self.ask_open(path, None, None);
    }

    /// Ctrl-Left: focuses the tree without disturbing its selection or collapsed folders. Pressing Ctrl-Left again
    /// while already in the tree reveals and selects the open file.
    pub(super) fn focus_tree(&mut self) {
        if self.focus != Focus::Tree {
            self.focus = Focus::Tree;
            return;
        }
        let Some(path) = self.doc.as_ref().map(|d| d.path.clone()) else { return };
        if !path.starts_with(&self.tree.root) {
            self.bad("the open file is outside this folder");
            return;
        }
        self.tree.root_selected = false;
        self.tree.forget_want();
        if let Some(i) = self.tree.rows.exact_index(&path) {
            self.tree.sel = i;
        } else {
            self.tree.reveal(&path);
        }
        self.preview();
    }

    #[inline(never)]
    pub(super) fn bad_edit(&mut self, path: &Path, msg: &str) {
        self.bad_s(format!("cannot edit {}: {msg}", self.rel(path)));
    }

    /// The edit pane shows the open file and has the focus. A preview and an open that run are dropped.
    #[inline(never)]
    pub(super) fn show_doc(&mut self) {
        (self.focus, self.view, self.pending_view, self.preview_title_at, self.opening, self.replay) =
            (Focus::Edit, None, None, None, None, None);
        self.opens += 1;
    }

    #[inline(never)]
    fn jump_open_doc(&mut self, path: &Path, at: Place) {
        if let Some(doc) = self.doc.as_mut() {
            doc.buf.horizontal(doc.buf.snap(at.0), false);
            self.show_doc();
            self.tree.reveal(path);
            self.show_place(at.1);
        }
    }

    fn search_root_ok(&self, pin: &RootPin, root_gen: u64, root_ver: u64) -> bool {
        !self.root_rejected
            && self.root_gen == root_gen
            && self.root_ver == root_ver
            && self.root_pin.as_ref().is_some_and(|p| Arc::ptr_eq(&p.fd, &pin.fd))
    }

    /// Opens `path`. A different open file with unsaved edits asks first, also while a save runs, because the save
    /// writes the text of its key and an undo after it is not on the disk.
    pub(super) fn ask_open(&mut self, path: PathBuf, at: Option<Place>, want: Option<Key>) {
        // A place in the open file moves its cursor, so its edits and undo stay.
        if let Some(at) = at
            && self.doc.as_ref().is_some_and(|d| d.path == path)
        {
            return self.jump_open_doc(&path, at);
        }
        self.ask(Then::Open(path, at, want));
    }

    /// Opens a file now, or asks first when the open file has unsaved edits or a save runs.
    pub(super) fn ask(&mut self, then: Then) {
        if self.doc.as_ref().is_some_and(|d| d.buf.dirty() || self.saving.is_some()) {
            self.set_prompt(Prompt::Unsaved(then));
        } else {
            self.then(then);
        }
    }

    #[inline(never)]
    fn same_contained_doc(&self, path: &Path, pin: &RootPin, root_ver: u64) -> Option<u64> {
        self.doc
            .as_ref()
            .filter(|d| {
                d.path == path
                    && d.out_link.is_none()
                    && !d.kernel_outside
                    && !d.boundary_rejected
                    && d.boundary_root == self.tree.root
                    && d.boundary_ver == root_ver
                    && d.boundary_pin.as_ref().is_some_and(|p| Arc::ptr_eq(&p.fd, &pin.fd))
            })
            .map(|d| d.open)
    }

    /// Strictly contained open for a project-search hit: verifies root generation and containment off-thread before
    /// jumping into an already-open doc, and carries the strict search policy across `Prompt::Unsaved`.
    #[inline(never)]
    pub(super) fn ask_open_search(&mut self, rel: PathBuf, pos: Pos, root_gen: u64, root_ver: u64) {
        let path = self.tree.root.join(&rel);
        let Some(pin) = self
            .root_pin
            .as_ref()
            .filter(|_| !self.root_rejected && self.root_gen == root_gen && self.root_ver == root_ver)
            .cloned()
        else {
            return self.bad_edit(&path, "folder changed while verifying containment");
        };
        let so = SearchOpen { path, rel, pin, root_gen, root_ver, place: (pos, None) };
        if let Some(doc_open) = self.same_contained_doc(&so.path, &so.pin, root_ver) {
            return self.open_search_in(so, doc_open);
        }
        self.ask(Then::SearchOpen(Box::new(so)));
    }

    /// Executes a strict project-search open after any unsaved-edit prompt.
    #[inline(never)]
    pub(super) fn open_search(&mut self, so: SearchOpen) {
        self.open_search_in(so, 0);
    }

    #[inline(never)]
    fn open_search_in(&mut self, so: SearchOpen, same_doc: u64) {
        if !self.search_root_ok(&so.pin, so.root_gen, so.root_ver)
            || so.path.strip_prefix(&self.tree.root).ok() != Some(so.rel.as_path())
        {
            return self.bad_edit(&so.path, "folder changed while verifying containment");
        }
        self.open_in(
            so.path,
            Some(so.place),
            None,
            slow::WAIT,
            slow::WAIT,
            Some((so.rel, so.pin, so.root_gen, so.root_ver, same_doc)),
        );
    }

    /// The edit pane shows `loading` until the read ends. The cursor goes to `place`, if any.
    pub(super) fn open(&mut self, path: PathBuf, place: Option<Place>, want: Option<Key>) {
        self.open_in(path, place, want, slow::WAIT, slow::WAIT, None);
    }

    #[cfg(test)]
    pub(crate) fn open_async_for_test(&mut self, path: PathBuf, fast_cutoff: Duration) {
        self.open_in(path, None, None, Duration::ZERO, fast_cutoff, None);
    }

    #[cfg(test)]
    pub(crate) fn clear_root_pin_for_test(&mut self) {
        self.root_pin = None;
        self.root_rejected = false;
        self.tree.set_root_pin(None);
    }

    /// Edits `path`, which is not on the disk yet, in the pinned root. Nothing is made there before the first save, which
    /// expects no file at the name.
    #[inline(never)]
    pub(super) fn open_new(&mut self, path: PathBuf) {
        self.opens += 1;
        let dir = self.root_pin.as_ref().map(|p| p.id);
        let at = (None, (None, dir), None, None, None, Some(path.clone()), 0, false, false);
        // The doc takes the boundary of the root that it is in, so the open brings none.
        self.opened(path, self.opens, at, Ok((Buffer::new(""), 0)), None, PathBuf::new(), 0, false, None, None);
    }

    pub(super) fn open_in(
        &mut self,
        path: PathBuf,
        place: Option<Place>,
        want: Option<Key>,
        wait: Duration,
        fast_cutoff: Duration,
        strict: Option<(PathBuf, RootPin, u64, u64, u64)>,
    ) {
        enum OpenBoundary {
            Pin(RootPin, Option<PathBuf>),
            Resolve { dir: PathBuf, no_symlinks: bool, from_child: Option<Arc<fs::File>> },
            Rejected,
        }
        // The text of a fast read, or the buffer and the hash of a slow one.
        enum Read {
            Text(String),
            Made(Box<(Buffer, u64)>),
        }
        #[inline(never)]
        fn made(text: String) -> (Buffer, u64) {
            (Buffer::new(&text), digest(text.as_bytes()))
        }
        if self.pending_view.take().is_some() {
            self.view_gen.fetch_add(1, Ordering::Relaxed);
        }
        self.opens += 1;
        let (n, end) = (self.opens, crate::slow::deadline(fast_cutoff));
        let mut limit = MAX_BYTES;
        let mut strict_guard = None;
        let (bound_root, bound_ver, bound_is_root, bound) = if let Some((rel, pin, g, v, same_doc)) = strict {
            if same_doc != 0 {
                limit = 0;
            }
            strict_guard = Some((g, same_doc));
            (self.tree.root.clone(), v, true, OpenBoundary::Pin(pin, Some(rel)))
        } else if path.starts_with(&self.tree.root) {
            let b = if self.root_rejected {
                OpenBoundary::Rejected
            } else if let Some(pin) = self.root_pin.clone() {
                OpenBoundary::Pin(pin, None)
            } else {
                OpenBoundary::Resolve {
                    dir: self.tree.root.clone(),
                    no_symlinks: self.root_no_symlinks,
                    from_child: self.root_up_from.clone(),
                }
            };
            (self.tree.root.clone(), self.root_ver, true, b)
        } else if let Some(doc) = self.doc.as_ref().filter(|d| path.starts_with(&d.boundary_root)) {
            let b = if doc.boundary_rejected {
                OpenBoundary::Rejected
            } else if let Some(pin) = doc.boundary_pin.clone() {
                OpenBoundary::Pin(pin, None)
            } else {
                OpenBoundary::Resolve {
                    dir: doc.boundary_root.clone(),
                    no_symlinks: doc.boundary_no_symlinks,
                    from_child: doc.boundary_up_from.clone(),
                }
            };
            (doc.boundary_root.clone(), doc.boundary_ver, false, b)
        } else {
            let dir = path.parent().unwrap_or(Path::new("/")).to_path_buf();
            let b = OpenBoundary::Resolve { dir: dir.clone(), no_symlinks: true, from_child: None };
            (dir, 0, false, b)
        };
        (self.opening, self.replay) = ((limit != 0).then(|| path.clone()), None);
        let rx = Self::start(
            &path.clone(),
            Box::new(move || {
                let mut resolved_pin: Option<RootPin> = None;
                let (at, got) = match bound {
                    OpenBoundary::Rejected => (
                        (None, (None, None), None, None, None, None, 0, true, true),
                        Err("folder changed while verifying containment".into()),
                    ),
                    OpenBoundary::Pin(pin, strict_rel) => {
                        let (at, res) = read_at(&path, limit, want, Some(&pin), strict_rel.as_deref());
                        (at, res.map_err(|(m, _)| m))
                    }
                    OpenBoundary::Resolve { dir, no_symlinks, from_child } => {
                        match pin_dir(&dir, None, no_symlinks, from_child.as_deref()) {
                            ResolveDir::Ok(pin) => {
                                let (at, res) = read_at(&path, MAX_BYTES, want, Some(&pin), None);
                                resolved_pin = Some(pin);
                                (at, res.map_err(|(m, _)| m))
                            }
                            ResolveDir::Permanent(msg) => (
                                (None, (None, None), None, None, None, None, 0, true, true),
                                Err(msg.unwrap_or("folder changed while verifying containment").into()),
                            ),
                            ResolveDir::Transient => (
                                (None, (None, None), None, None, None, None, 0, true, false),
                                Err("cannot verify folder boundary".into()),
                            ),
                        }
                    }
                };
                #[cfg(test)]
                crate::tests::wait_if_held(&path.with_file_name(".frn-opened"));
                let got = got.and_then(editable);
                // A read that ends while the key waits makes the buffer on the UI thread, so the keys that come next go to
                // the file. After a slow read the worker makes the buffer and the hash, so a big file does not stop the
                // keys.
                let got = got
                    .map(|text| if Instant::now() < end { Read::Text(text) } else { Read::Made(Box::new(made(text))) });
                Box::new(move |app: &mut App| {
                    if app.opens == n {
                        let got = got.map(|read| match read {
                            Read::Text(text) => made(text),
                            Read::Made(buf) => *buf,
                        });
                        app.opened(
                            path,
                            n,
                            at,
                            got,
                            place,
                            bound_root,
                            bound_ver,
                            bound_is_root,
                            resolved_pin,
                            strict_guard,
                        );
                    } else if let Ok(Read::Made(buf)) = got {
                        // The result of an older open goes on another thread, so its lines are not freed on the UI thread.
                        drop(crate::input::spawn(move || drop(buf)));
                    }
                })
            }),
        );
        if wait.is_zero() {
            self.acts.push((rx, Lost::Open));
        } else {
            self.act_rx(rx, Lost::Open);
        }
    }

    /// The end of an open. The caller drops the result of an older open, also an older open of the same file.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn opened(
        &mut self,
        path: PathBuf,
        n: u64,
        (seen, ids, key, parent, leaf_pin, real_target, links, mut kernel_outside, boundary_replaced): Opened,
        got: Result<(Buffer, u64), String>,
        place: Option<Place>,
        bound_root: PathBuf,
        bound_ver: u64,
        bound_is_root: bool,
        resolved_pin: Option<RootPin>,
        strict_guard: Option<(u64, u64)>,
    ) {
        self.opening = None;
        if boundary_replaced {
            if bound_is_root && self.tree.root == bound_root && self.root_ver == bound_ver {
                self.reject_active_root(None);
            } else if !bound_is_root
                && bound_ver != 0
                && self.doc.as_ref().is_some_and(|d| d.boundary_root == bound_root && d.boundary_ver == bound_ver)
            {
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
        }
        let mut outside_pin = None;
        if let Some(pin) = resolved_pin {
            if bound_is_root {
                if self.tree.root == bound_root
                    && self.root_ver == bound_ver
                    && self.root_pin.is_none()
                    && !self.root_rejected
                {
                    self.root_pin = Some(pin.clone());
                    self.tree.set_root_pin(Some(Arc::clone(&pin.fd)));
                    self.root_up_from = None;
                    self.root_retry = None;
                    self.psearch_restart();
                }
            } else {
                outside_pin = Some(pin);
            }
        }
        if let Some((want_gen, same_doc)) = strict_guard {
            let ok = !self.root_rejected
                && self.root_gen == want_gen
                && self.root_ver == bound_ver
                && !kernel_outside
                && self
                    .root_pin
                    .as_ref()
                    .is_some_and(|p| same_doc == 0 || self.same_contained_doc(&path, p, bound_ver) == Some(same_doc));
            if !ok {
                let msg = match &got {
                    Err(note) => note.as_str(),
                    Ok(_) => "folder changed while verifying containment",
                };
                self.bad_edit(&path, msg);
                self.replay = None;
                return;
            }
            if same_doc != 0 {
                if let Some(at) = place {
                    self.jump_open_doc(&path, at);
                }
                return;
            }
        }
        match got {
            Ok((mut buf, hash)) => {
                // A prompt of the old file does not stay for the new one.
                self.prompt = self.prompt.take().filter(|p| matches!(p, Prompt::Delete(..)));
                if self.prompt.is_none() {
                    (self.prompt_seen_at, self.prompt_batch) = (None, false);
                }
                let (top, row) = self.view.as_ref().filter(|v| v.path == path).map_or((0, 0), |v| (v.scroll, v.row));
                buf.cur = place.map_or(buf.clamp(Pos::new(top, 0)), |at| buf.snap(at.0));
                // The file can be shorter than the preview was.
                let (top, row) = if top < buf.lines.len() { (top, row) } else { (buf.cur.line, 0) };
                if let Some(old) = self.doc.as_ref().filter(|d| d.path != path && !d.uncreated()) {
                    self.prev = Some((old.path.clone(), (old.buf.cur, Some((old.top, old.row)))));
                }
                // The tree shows and selects the open file. A file outside the root makes its folder the root,
                // resolving with `no_symlinks = true` so a delayed open through a symlink parent never widens silently.
                if let Some(dir) = path.parent().filter(|_| !path.starts_with(&self.tree.root)) {
                    let init = if boundary_replaced {
                        RootInit::Rejected(true)
                    } else if let Some(pin) = outside_pin.take().filter(|p| p.real == dir) {
                        RootInit::Pinned(pin, true)
                    } else {
                        RootInit::Resolve(true, None)
                    };
                    self.set_root_state(dir.to_path_buf(), init);
                    kernel_outside = false;
                } else if !bound_is_root || self.tree.root != bound_root || self.root_ver != bound_ver {
                    kernel_outside = false;
                }
                _ = (self.pick_open != n).then(|| self.tree.reveal_opened(&path, parent.zip(key), leaf_pin));
                let (disk, syntax) = ((seen, ids.0.map(|_| hash), ids.0, ids.1), Syntax::new(&path));
                let (
                    boundary_root,
                    boundary_pin,
                    boundary_ver,
                    boundary_no_symlinks,
                    boundary_rejected,
                    boundary_up_from,
                ) = if path.starts_with(&self.tree.root) {
                    (
                        self.tree.root.clone(),
                        self.root_pin.clone(),
                        self.root_ver,
                        self.root_no_symlinks,
                        self.root_rejected,
                        self.root_up_from.clone(),
                    )
                } else {
                    let ver = self.next_ver();
                    (bound_root, None, ver, true, boundary_replaced, None)
                };
                let out_link = if kernel_outside {
                    Some(real_target.clone().unwrap_or_else(|| path.clone()))
                } else {
                    out_link_for(real_target.as_deref(), boundary_pin.as_ref(), &path)
                };
                self.doc = Some(Doc {
                    buf,
                    disk,
                    seen,
                    syntax,
                    path,
                    top,
                    row,
                    changed: false,
                    save_failed: false,
                    open: n,
                    saves: 0,
                    follow: false,
                    key,
                    boundary_root,
                    boundary_pin,
                    boundary_ver,
                    boundary_no_symlinks,
                    boundary_rejected,
                    boundary_up_from,
                    boundary_job: None,
                    boundary_retry: None,
                    real_target,
                    kernel_outside,
                    out_link,
                    links,
                    link_confirmed: None,
                });
                let _ = self.ensure_doc_boundary();
                self.view = None;
                self.pending_view = None;
                self.preview_title_at = None;
                self.focus = Focus::Edit;
                if let Some((_, scroll)) = place {
                    self.show_place(scroll);
                }
                match self.replay.take() {
                    Some(Replay::Seek(find)) if !self.modal_open() && self.prompt.is_none() => self.start_seek(find),
                    Some(Replay::Seek(_)) => {}
                    // A press whose release came during the open starts no drag.
                    #[cfg(feature = "extras")]
                    Some(Replay::Click(x, y, layout, up)) => {
                        self.layout = layout;
                        self.click_text(x, y);
                        self.select_drag &= !up;
                    }
                    None => {}
                }
            }
            Err(note) => {
                self.bad_edit(&path, &note);
                self.replay = None;
            }
        }
    }

    /// The line of a place is the top row. After a draw, the cursor shows too. Ctrl-O
    /// gives the scroll, which keeps its line when the text still has it. A place ends follow mode.
    pub(super) fn show_place(&mut self, scroll: Option<(usize, usize)>) {
        let w = self.layout.w;
        if let Some(doc) = &mut self.doc {
            let lines = doc.buf.lines.len();
            (doc.top, doc.row) = scroll.filter(|s| s.0 < lines).unwrap_or((doc.buf.cur.line, 0));
            doc.follow = false;
            // The top line can have fewer rows than when its scroll was kept.
            if w > 0 {
                doc.row = doc.row.min(doc.buf.wraps.get(&doc.buf.lines, doc.top, w).starts.len() - 1);
            }
        }
        if w > 0 {
            self.reveal_exact();
        }
    }

    /// Ctrl-O: the previous edited file opens again, at its cursor and scroll, clamped to its text now.
    pub(super) fn back(&mut self) {
        let open = self.doc.as_ref().map(|d| &d.path);
        let Some((path, place)) = self.prev.clone().filter(|p| Some(&p.0) != open) else {
            return self.bad("there is no other file to go back to");
        };
        self.ask_open(path, Some(place), None);
    }

    /// F8: the open file follows its end while another program adds to it, and F8 again ends it. The reload of
    /// the once-a-second check puts the cursor at the end. A file with unsaved edits does not start to follow. The
    /// focus stays.
    #[cfg(feature = "extras")]
    pub(super) fn follow(&mut self) {
        self.settle_pending_view();
        let shown = self.doc_shown();
        let Some(doc) = self.doc.as_mut().filter(|d| shown && (d.follow || !d.buf.dirty())) else {
            return self.bad("F8 or Alt-F follows an open file that has no unsaved edits");
        };
        doc.follow = !doc.follow;
        if doc.follow {
            // From the top row 0, the reveal puts the end on the last row. Up then starts at the end.
            (doc.top, doc.row) = (0, 0);
            doc.buf.horizontal(doc.buf.end(), false);
            self.reveal();
        }
    }
}
