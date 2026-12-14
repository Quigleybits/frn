use super::*;

impl App {
    pub(super) fn next_ver(&mut self) -> u64 {
        self.ver_seq = self.ver_seq.wrapping_add(1);
        self.ver_seq
    }

    /// Cancels any active project-search worker and clears stale results when the root boundary changes or is rejected.
    pub(super) fn invalidate_psearch(&mut self) {
        self.search_pool.cancel();
        if let Some(ps) = &mut self.psearch {
            ps.invalidate(self.root_rejected);
        }
    }

    /// Marks the active root boundary permanently rejected (stopping retries, invalidating queued saves for this root
    /// generation, and surfacing an optional fatal error message such as `ENOSYS` on Linux < 5.8).
    pub(super) fn reject_active_root(&mut self, msg: Option<&'static str>) {
        self.root_gen = self.root_gen.wrapping_add(1);
        self.root_ver = self.next_ver();
        self.root_pin = None;
        self.tree.set_root_pin(None);
        self.root_up_from = None;
        self.root_rejected = true;
        self.root_job = None;
        self.root_retry = None;
        self.invalidate_psearch();
        if let Some(m) = msg {
            self.bad(m);
        }
        self.recompute_doc_containment();
    }

    pub(super) fn apply_root_resolve(&mut self, outcome: ResolveDir, recompute: bool) -> bool {
        if self.root_rejected {
            return false;
        }
        match outcome {
            ResolveDir::Ok(pin) => {
                let was_unresolved = self.root_pin.is_none();
                if was_unresolved {
                    self.root_ver = self.next_ver();
                }
                self.root_no_symlinks |= pin.real == self.tree.root;
                self.tree.set_root_pin(Some(Arc::clone(&pin.fd)));
                self.root_pin = Some(pin);
                self.root_up_from = None;
                self.root_rejected = false;
                self.root_retry = None;
                if was_unresolved {
                    self.invalidate_psearch();
                    self.psearch_restart();
                }
                if recompute {
                    self.recompute_doc_containment();
                }
                if was_unresolved
                    && self.focus == Focus::Tree
                    && self.view.as_ref().is_some_and(|v| v.stamp.0.is_none())
                {
                    let root = self.root_pin.clone();
                    if let Some(view) = &mut self.view {
                        view.load(root, None);
                    }
                }
                true
            }
            ResolveDir::Permanent(msg) => {
                self.reject_active_root(msg);
                true
            }
            ResolveDir::Transient => {
                if self.root_pin.is_none() && !self.root_rejected {
                    self.root_retry = Some(crate::slow::deadline(crate::TICK));
                }
                if recompute {
                    self.recompute_doc_containment();
                }
                false
            }
        }
    }

    /// `path`, from where the root folder is now: the pin follows a root that another program renamed, and the path that
    /// frn listed does not. `None` when the root was removed or has no path. It only reads the link of the pin in `/proc`,
    /// so a share that does not answer cannot hold it.
    pub(super) fn path_now(&self, path: &Path) -> Option<PathBuf> {
        let (Some(pin), Ok(rel)) = (&self.root_pin, path.strip_prefix(&self.tree.root)) else {
            return (!self.root_rejected).then(|| path.to_path_buf());
        };
        let now = fs::read_link(fd_path(&pin.fd)).ok().filter(|p| p.is_absolute())?;
        // The kernel puts this after the path of a removed folder. A folder can also have such a name.
        let gone = now != pin.real && now.as_os_str().as_encoded_bytes().ends_with(b" (deleted)");
        (!gone).then(|| if rel.as_os_str().is_empty() { now } else { now.join(rel) })
    }

    /// Pins `self.tree.root` off-thread with bounded wait.
    pub(super) fn resolve_root(&mut self, wait: Duration) {
        self.root_gen = self.root_gen.wrapping_add(1);
        let gen_id = self.root_gen;
        self.root_pin = None;
        self.root_rejected = false;
        self.root_job = None;
        self.root_retry = None;
        self.invalidate_psearch();
        let root = self.tree.root.clone();
        let no_symlinks = self.root_no_symlinks;
        let from_child = self.root_up_from.clone();
        let (tx, rx) = slow::once();
        slow::spawn(&root.clone(), move || {
            tx.send(pin_dir(&root, None, no_symlinks, from_child.as_deref()));
        });
        let got = if !wait.is_zero() {
            match rx.recv_timeout(wait) {
                Ok(v) => Some(Ok(v)),
                Err(RecvTimeoutError::Disconnected) => Some(Err(())),
                Err(RecvTimeoutError::Timeout) => None,
            }
        } else {
            match rx.try_recv() {
                Ok(v) => Some(Ok(v)),
                Err(TryRecvError::Disconnected) => Some(Err(())),
                Err(TryRecvError::Empty) => None,
            }
        };
        match got {
            Some(Ok(outcome)) => {
                let _ = self.apply_root_resolve(outcome, false);
            }
            Some(Err(())) => self.root_retry = Some(crate::slow::deadline(Duration::from_millis(50))),
            None => self.root_job = Some((gen_id, rx)),
        }
    }

    #[cfg(test)]
    pub(crate) fn clear_root_real_for_test(&mut self) {
        self.root_gen = self.root_gen.wrapping_add(1);
        self.root_pin = None;
        self.root_job = None;
        self.root_retry = None;
    }

    #[cfg(test)]
    pub(crate) fn root_resolved(&self) -> Option<&Path> {
        self.root_pin.as_ref().map(|p| p.real.as_path())
    }

    #[cfg(test)]
    pub(crate) fn root_fd_raw(&self) -> Option<i32> {
        use std::os::unix::io::AsRawFd;
        self.root_pin.as_ref().map(|p| p.fd.as_raw_fd())
    }

    #[cfg(test)]
    pub(crate) fn root_constraints(&self) -> (Option<Id>, bool, bool) {
        (self.root_pin.as_ref().map(|p| p.id), self.root_no_symlinks, self.root_rejected)
    }

    #[cfg(test)]
    pub(crate) fn root_ver_for_test(&self) -> u64 {
        self.root_ver
    }

    #[cfg(test)]
    pub(crate) fn root_pin_for_test(&self) -> Option<RootPin> {
        self.root_pin.clone()
    }

    #[cfg(test)]
    pub(crate) fn reject_root_for_test(&mut self) {
        self.reject_active_root(None);
    }

    pub(super) fn apply_doc_boundary(&mut self, outcome: ResolveDir) -> bool {
        let Some(rejected) = self.doc.as_ref().map(|d| d.boundary_rejected) else { return false };
        if rejected {
            return false;
        }
        match outcome {
            ResolveDir::Ok(pin) => {
                let next_ver = self.doc.as_ref().is_some_and(|d| d.boundary_pin.is_none()).then(|| self.next_ver());
                if let Some(doc) = &mut self.doc {
                    if let Some(ver) = next_ver {
                        doc.boundary_ver = ver;
                    }
                    doc.boundary_no_symlinks |= pin.real == doc.boundary_root;
                    doc.boundary_pin = Some(pin);
                    doc.boundary_up_from = None;
                    doc.boundary_rejected = false;
                    doc.boundary_retry = None;
                    doc.kernel_outside = false;
                }
                self.recompute_doc_containment();
                true
            }
            ResolveDir::Permanent(msg) => {
                let ver = self.next_ver();
                if let Some(doc) = &mut self.doc {
                    doc.boundary_pin = None;
                    doc.boundary_up_from = None;
                    doc.boundary_rejected = true;
                    doc.boundary_job = None;
                    doc.boundary_retry = None;
                    doc.boundary_ver = ver;
                }
                if let Some(m) = msg {
                    self.bad(m);
                }
                self.recompute_doc_containment();
                true
            }
            ResolveDir::Transient => {
                if let Some(doc) = &mut self.doc
                    && doc.boundary_pin.is_none()
                    && !doc.boundary_rejected
                {
                    doc.boundary_retry = Some(crate::slow::deadline(crate::TICK));
                }
                false
            }
        }
    }

    pub(super) fn retry_root(&mut self) -> bool {
        let mut draw = false;
        if self.root_job.is_none() && self.root_retry.is_some_and(|at| Instant::now() >= at) {
            self.resolve_root(Duration::ZERO);
            if self.root_pin.is_some() || self.root_rejected {
                self.recompute_doc_containment();
                draw = true;
            }
        }
        draw | self.ensure_doc_boundary()
    }

    /// Starts or retries off-thread pinning of a retained document's unresolved `boundary_root`.
    pub(super) fn ensure_doc_boundary(&mut self) -> bool {
        let (root, no_symlinks, from_child) = {
            let Some(doc) = &mut self.doc else { return false };
            if doc.boundary_rejected || doc.boundary_pin.is_some() {
                doc.boundary_job = None;
                doc.boundary_retry = None;
                return false;
            }
            if doc.boundary_root == self.tree.root {
                return false;
            }
            if doc.boundary_job.is_some() || doc.boundary_retry.is_some_and(|at| Instant::now() < at) {
                return false;
            }
            doc.boundary_retry = None;
            (doc.boundary_root.clone(), doc.boundary_no_symlinks, doc.boundary_up_from.clone())
        };
        let (tx, rx) = slow::once();
        slow::spawn(&root.clone(), move || {
            tx.send(pin_dir(&root, None, no_symlinks, from_child.as_deref()));
        });
        match rx.try_recv() {
            Ok(outcome) => self.apply_doc_boundary(outcome),
            Err(TryRecvError::Disconnected) => {
                if let Some(doc) = &mut self.doc {
                    doc.boundary_retry = Some(crate::slow::deadline(Duration::from_millis(50)));
                }
                false
            }
            Err(TryRecvError::Empty) => {
                if let Some(doc) = &mut self.doc {
                    doc.boundary_job = Some(rx);
                }
                false
            }
        }
    }

    /// Recomputes `doc.out_link` in memory and clears stale approvals and prompts.
    /// A missing target or boundary fails closed.
    pub(super) fn recompute_doc_containment(&mut self) {
        if let Some(doc) = &mut self.doc {
            if doc.path.starts_with(&self.tree.root) {
                if doc.boundary_root != self.tree.root || doc.boundary_ver != self.root_ver {
                    doc.kernel_outside = false;
                }
                doc.boundary_root = self.tree.root.clone();
                doc.boundary_pin = self.root_pin.clone();
                doc.boundary_ver = self.root_ver;
                doc.boundary_no_symlinks =
                    self.root_no_symlinks || self.root_pin.as_ref().is_some_and(|p| p.real == self.tree.root);
                doc.boundary_rejected = self.root_rejected;
                doc.boundary_up_from = self.root_up_from.clone();
                doc.boundary_job = None;
                doc.boundary_retry = None;
            }
            doc.out_link = if doc.kernel_outside {
                Some(doc.real_target.clone().unwrap_or_else(|| doc.path.clone()))
            } else {
                out_link_for(doc.real_target.as_deref(), doc.boundary_pin.as_ref(), &doc.path)
            };
            if doc.out_link.as_ref().is_none_or(|t| doc.link_confirmed.as_ref() != Some(&(doc.path.clone(), t.clone())))
            {
                doc.link_confirmed = None;
            }
            if let Some(Prompt::LinkSave(_, pdoc, ptarget, _)) = &self.prompt
                && *pdoc == doc.path
                && doc.out_link.as_deref() != Some(ptarget.as_path())
            {
                self.prompt = None;
                (self.prompt_seen_at, self.prompt_batch) = (None, false);
            }
        }
        let _ = self.ensure_doc_boundary();
    }

    pub(super) fn set_root_state(&mut self, root: PathBuf, init: RootInit) {
        let watch_gen = self.tree.watch_gen.wrapping_add(1);
        let old_root = self.tree.root.clone();
        let mut rebind = self.tree.take_watch_rebind();
        if old_root == root {
            rebind.insert(root.clone());
        }
        for p in self.watch_parents() {
            let Some(p) = p else { continue };
            rebind.insert(p.to_path_buf());
        }
        self.tree.cancel_scan();
        // A mark from another root moves nothing.
        (self.tree, self.going, self.pending_create_step, self.pending_view, self.preview_title_at, self.cut) =
            (Tree::new(root), None, None, None, None, None);
        self.last_move = None;
        #[cfg(feature = "extras")]
        {
            self.tree_drag = None;
        }
        self.tree.watch_gen = watch_gen;
        self.tree.extend_watch_rebind(rebind);
        self.root_ver = self.next_ver();
        self.root_gen = self.root_gen.wrapping_add(1);
        match init {
            RootInit::Pinned(pin, no_symlinks) => {
                self.root_no_symlinks = no_symlinks || pin.real == self.tree.root;
                self.tree.set_root_pin(Some(Arc::clone(&pin.fd)));
                self.root_pin = Some(pin);
                self.root_up_from = None;
                self.root_rejected = false;
                self.root_job = None;
                self.root_retry = None;
            }
            RootInit::Resolve(no_symlinks, up_from) => {
                self.root_no_symlinks = no_symlinks;
                self.root_pin = None;
                self.root_up_from = up_from;
                self.root_rejected = false;
                self.resolve_root(Duration::from_millis(5));
            }
            RootInit::Rejected(no_symlinks) => {
                self.root_no_symlinks = no_symlinks;
                self.root_pin = None;
                self.root_up_from = None;
                self.root_rejected = true;
                self.root_job = None;
                self.root_retry = None;
            }
        }
        self.recompute_doc_containment();
        self.clear_git_overlays();
        self.psearch = None;
        self.search_pool.cancel();
        self.view_gen.fetch_add(1, Ordering::Relaxed);
        self.git = self.git.renew();
        self.git_run();
    }

    /// Alt-Up in the tree: the parent folder becomes the root, stepped via `openat(root_fd, "..")` + `readlink`,
    /// and the old root is selected.
    pub(super) fn up_root(&mut self) {
        let old = self.tree.root.clone();
        let Some(parent) = old.parent() else { return };
        let no_symlinks = self.root_no_symlinks || self.root_pin.as_ref().is_some_and(|p| p.real == old);
        let from_child = self.root_pin.as_ref().map(|p| Arc::clone(&p.fd));
        let init =
            if self.root_rejected { RootInit::Rejected(true) } else { RootInit::Resolve(no_symlinks, from_child) };
        self.set_root_state(parent.to_path_buf(), init);
        self.tree.reveal(&old);
        self.view = None;
        self.pending_view = None;
        self.preview_title_at = None;
        self.preview();
    }
}
