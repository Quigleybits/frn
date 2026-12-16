use super::*;

impl App {
    /// Once a second: reads the previewed file again when it changed, and reloads the open file at the same line when
    /// it changed on disk and has no unsaved edits. Returns true when visible state changed, so an idle tick skips a
    /// redundant redraw.
    #[cfg(test)]
    pub fn tick(&mut self) -> bool {
        let refreshed = self.tree.refresh();
        let stepped = self.pending_create_step.is_some() && (refreshed || !self.tree.busy()) && self.pending_step();
        let mut draw = refreshed || stepped;
        if refreshed && !stepped && self.focus == Focus::Tree {
            self.preview();
        }
        #[cfg(feature = "git")]
        if refreshed || self.git_at.elapsed() >= self.git_every() {
            self.git_run();
        }
        draw |= self.retry_root();
        draw |= self.check_files();
        draw
    }

    /// Non-blocking once-a-second tick for the live event loop so background disk checks never stall scrolling.
    pub fn tick_async(&mut self) -> bool {
        self.tree.refresh_async();
        let stepped = self.pending_create_step.is_some() && !self.tree.busy() && self.pending_step();
        self.tick_git();
        if self.pending_view.is_none()
            && let Some(view) = &mut self.view
        {
            view.load(self.root_pin.clone(), Some(view.stamp.clone()));
        }
        self.start_open_doc_check(Duration::ZERO);
        stepped | self.retry_root()
    }

    /// Unfocused `F8` follow fallback tick when inotify watch registration failed or is incomplete: checks the
    /// open document and retries root pinning without waking git or tree polls.
    pub fn tick_follow_fallback(&mut self) -> bool {
        self.start_open_doc_check(Duration::ZERO);
        self.retry_root()
    }

    /// Resets idle git backoff, invalidates cached HEAD attributes on the next base run, and refreshes on focus return.
    pub fn focus_gained(&mut self) -> bool {
        self.reset_git_interval();
        self.git.invalidate_on_next_base();
        self.git_run();
        self.tick_async()
    }

    /// The release of a drag may come in another window or not at all, so a drag that loses the focus moves nothing.
    pub fn focus_lost(&mut self) -> bool {
        #[cfg(feature = "extras")]
        return self.tree_drag.take().is_some();
        #[cfg(not(feature = "extras"))]
        false
    }

    pub fn watch_parents(&self) -> [Option<&Path>; 3] {
        [
            self.doc.as_ref().and_then(|d| d.path.parent()),
            self.pending_view.as_ref().and_then(|v| v.path.parent()),
            self.view.as_ref().and_then(|v| v.path.parent()),
        ]
    }

    /// Directories to watch with Linux `inotify`, prioritizing active document, preview, and root ahead of subdirectories.
    pub fn watch_dirs(&self) -> Vec<PathBuf> {
        let listed = self.tree.watch_dirs();
        let mut dirs = Vec::with_capacity(listed.len() + 4);
        for p in self.watch_parents() {
            let Some(p) = p else { continue };
            dirs.push(p.to_path_buf());
        }
        dirs.push(self.tree.root.clone());
        dirs.extend(listed.cloned());
        dirs
    }

    /// Event-driven refresh triggered by Linux `inotify` for structural (`dirs`) and content-only (`files`) hits.
    /// Structural `dirs` schedule non-blocking background directory re-lists (never blocking the UI thread).
    /// Content-only `files` never re-list any folder and route strictly to open-doc reload, matching live preview,
    /// and a debounced git status refresh.
    #[inline(never)]
    pub fn refresh_watched_hit(&mut self, dirs: &[PathBuf], files: &[PathBuf], pending: &dyn Fn() -> bool) -> bool {
        self.reset_git_interval();
        let queued = self.tree.refresh_dirs_async(dirs);
        // Job control that came during a stage goes before each later stage, which stays owed.
        let late = pending();
        // Structural events in listed folders trigger `git_run` when their async listing lands in `App::poll`.
        // Content-only events (and structural events in unlisted watched dirs) schedule a debounced git refresh.
        if !files.is_empty() || (!dirs.is_empty() && !queued) {
            self.schedule_git_debounce();
        }
        let dir_hit = |p: Option<&Path>| p.is_some_and(|p| dirs.iter().any(|d| d == p));
        let file_in_dir = |p: Option<&Path>| p.is_some_and(|p| files.iter().any(|f| f.parent() == Some(p)));
        let doc_hit = self.doc.as_ref().is_some_and(|d| {
            dir_hit(d.path.parent())
                || file_in_dir(d.path.parent())
                || file_in_dir(d.real_target.as_deref().and_then(Path::parent))
                || (d.links > 1 && !files.is_empty())
                || files.iter().any(|f| f == &d.path || d.real_target.as_deref() == Some(f.as_path()))
        });
        let file_matches_view = |vp: &Path, links: u64| {
            let link_dir = self.tree.selected().is_some_and(|r| r.path_eq(vp) && r.is_link());
            files.iter().any(|f| f == vp || ((link_dir || links > 1) && f.parent() == vp.parent()))
        };
        let mut view_hit = false;
        if let Some(waiting) = &self.pending_view {
            if dir_hit(waiting.path.parent()) || file_matches_view(&waiting.path, 2) {
                self.again.0 = Some(waiting.path.clone());
            }
        } else if let Some(view) = &self.view {
            view_hit = dir_hit(view.path.parent()) || file_matches_view(&view.path, view.stamp.2);
        }
        if doc_hit || view_hit {
            let owed = self.owed.get_or_insert_default();
            owed.view |= view_hit;
            owed.doc |= doc_hit;
        }
        if late {
            return false;
        }
        self.owed_files(pending)
    }

    /// Event-driven refresh triggered by Linux `inotify` for structural directory hits.
    #[cfg(test)]
    pub fn refresh_watched(&mut self, dirs: &[PathBuf], pending: &dyn Fn() -> bool) -> bool {
        self.refresh_watched_hit(dirs, &[], pending)
    }

    /// Runs the stages of a watch refresh that are owed: a git run, the reload of the shown file, the check of the open
    /// file and the retries after them. Job control (`pending`) goes before each stage, also the first, and the stages
    /// from there stay owed. Gives true when the app needs a draw.
    #[inline(never)]
    pub fn owed_files(&mut self, pending: &dyn Fn() -> bool) -> bool {
        let Some(owed) = self.owed.take_if(|_| !pending()) else { return false };
        let mut draw = false;
        if owed.git {
            self.git_run();
            if pending() {
                self.owed = Some(OwedFiles { git: false, ..owed });
                return draw;
            }
        }
        if owed.view
            && self.pending_view.is_none()
            && let Some(view) = &mut self.view
        {
            if view.job.is_some() {
                self.again.0 = Some(view.path.clone());
            }
            view.load(self.root_pin.clone(), Some(view.stamp.clone()));
            draw |= view.take(Duration::ZERO);
            if pending() {
                self.owed = Some(OwedFiles { git: false, view: false, ..owed });
                return draw;
            }
        }
        if owed.doc {
            if let Some(d) = self.doc.as_ref().filter(|x| self.checking.as_ref() == Some(&x.path)) {
                self.again.1 = Some((d.path.clone(), d.open));
            }
            self.start_open_doc_check(Duration::ZERO);
            if pending() {
                self.owed = Some(OwedFiles::default());
                return draw;
            }
        }
        draw | self.retry()
    }

    /// When an event found the preview read or the open file check running, the read or check runs once more after
    /// the old result has come. A new selection or a new open drops the mark.
    pub(super) fn retry(&mut self) -> bool {
        let mut draw = self.retry_root();
        if self.view.as_ref().is_none_or(|v| v.job.is_none())
            && let Some(path) = self.again.0.take()
            && let Some(view) = self.view.as_mut().filter(|v| v.path == path)
        {
            view.load(self.root_pin.clone(), Some(view.stamp.clone()));
        }
        let free = self.again.1.as_ref().is_some_and(|(p, _)| self.checking.as_ref() != Some(p));
        if free
            && let Some((path, open)) = self.again.1.take()
            && self.doc.as_ref().is_some_and(|d| d.path == path && d.open == open)
        {
            draw |= self.check_open_doc();
        }
        draw
    }

    /// A tree read or root/doc-boundary canonicalization that needs a retry, so the main loop checks until it succeeds.
    pub fn retry_waits(&self) -> bool {
        self.tree.retry_waits()
            || self.root_retry.is_some()
            || self.doc.as_ref().is_some_and(|d| d.boundary_retry.is_some())
    }

    #[cfg(test)]
    pub(super) fn check_files(&mut self) -> bool {
        let mut draw = false;
        if let Some(view) = &mut self.view {
            view.load(self.root_pin.clone(), Some(view.stamp.clone()));
            draw |= view.take(slow::WAIT);
        }
        draw | self.start_open_doc_check(slow::WAIT)
    }

    pub(super) fn check_open_doc(&mut self) -> bool {
        self.start_open_doc_check(slow::WAIT)
    }

    pub(super) fn doc_check_state(&self) -> DocCheckState {
        (self.doc.as_ref().map(|d| (d.changed, d.buf.edit_gen, d.seen, d.out_link.clone(), d.links)), self.msg.clone())
    }

    pub(super) fn start_open_doc_check(&mut self, wait: Duration) -> bool {
        // One check of the open file at a time, on its own thread.
        let Some(doc) = self.doc.as_ref().filter(|d| self.checking.as_ref() != Some(&d.path)) else { return false };
        let (path, seen, dirty, open, saves) = (doc.path.clone(), doc.seen, doc.buf.dirty(), doc.open, doc.saves);
        let (bpin, rejected) = (doc.boundary_pin.clone(), doc.boundary_rejected);
        let new_in = doc.disk.3.filter(|_| doc.uncreated());
        let before = self.doc_check_state();
        self.checking = Some(path.clone());
        let rx = Self::start_bg(
            &path.clone(),
            Box::new(move || {
                let (mut now, mut probed_target, mut probed_links, mut probed_outside, mut probed_replaced) =
                    probe_target(&path, bpin.as_ref());
                // With edits, a change on disk waits with no read until the edits are saved or undone. A reload keeps the
                // stamp that its read checked. Fail closed when containment cannot be verified;
                // preserve `transient` so `checked()` does not stamp `doc.seen` on transient errors.
                let read = (now.is_some() && now != seen && !dirty).then(|| {
                    if bpin.is_none() {
                        probed_outside = true;
                        probed_replaced |= rejected;
                        return Err((
                            if rejected {
                                "folder changed while verifying containment".into()
                            } else {
                                "cannot verify folder boundary".into()
                            },
                            !rejected,
                        ));
                    }
                    let (at, text) = read_at(&path, MAX_BYTES, None, bpin.as_ref(), None);
                    now = at.0;
                    if at.5.is_some() {
                        probed_target = at.5.clone();
                    }
                    if at.6 > 0 {
                        probed_links = at.6;
                    }
                    probed_outside |= at.7;
                    probed_replaced |= at.8;
                    text.and_then(|s| editable(s).map_err(|m| (m, false)))
                        .map(|text| (text, at.2, at.5, at.6, at.7, at.8))
                });
                // With no stamp, a target means that the name of a new file is confirmed free.
                if now.is_none() {
                    let free = absent(&path, new_in).then(|| path.clone());
                    (probed_target, probed_links, probed_outside) = (free, 0, false);
                }
                Box::new(move |app: &mut App| {
                    app.checked(
                        path,
                        (open, saves),
                        now,
                        (probed_target, probed_links, probed_outside, probed_replaced),
                        read,
                    )
                })
            }),
        );
        if wait.is_zero() {
            self.doc_check = Some(rx);
            return false;
        }
        match rx.recv_timeout(wait) {
            Ok(done) => {
                done(self);
                self.doc_check_state() != before
            }
            Err(RecvTimeoutError::Timeout) => {
                self.doc_check = Some(rx);
                false
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.lost(Lost::Check);
                true
            }
        }
    }

    /// Updates `doc`'s live target/containment/link-count state and clears stale approvals/prompts (pure in-memory).
    pub(super) fn apply_doc_target(
        &mut self,
        path: &Path,
        real_target: Option<PathBuf>,
        links: u64,
        kernel_outside: bool,
        boundary_replaced: bool,
    ) {
        if boundary_replaced && self.doc.as_ref().is_some_and(|d| d.path == path && d.boundary_ver == self.root_ver) {
            self.reject_active_root(None);
        }
        let Some(doc) = self.doc.as_mut().filter(|d| d.path == path) else { return };
        if boundary_replaced {
            doc.boundary_pin = None;
            doc.boundary_rejected = true;
        }
        let out_link = if kernel_outside {
            Some(real_target.clone().unwrap_or_else(|| doc.path.clone()))
        } else {
            out_link_for(real_target.as_deref(), doc.boundary_pin.as_ref(), &doc.path)
        };
        if out_link.as_ref().is_none_or(|t| doc.link_confirmed.as_ref() != Some(&(doc.path.clone(), t.clone()))) {
            doc.link_confirmed = None;
        }
        (doc.real_target, doc.kernel_outside, doc.out_link, doc.links) =
            (real_target, kernel_outside, out_link.clone(), links);
        if let Some(Prompt::LinkSave(_, pdoc, ptarget, _)) = &self.prompt
            && *pdoc == path
            && out_link.as_deref() != Some(ptarget.as_path())
        {
            self.prompt = None;
            (self.prompt_seen_at, self.prompt_batch) = (None, false);
        }
    }

    /// The end of the check of the open file. A late check of a file that is no longer open, that opened again, or
    /// that a save ended after the check started, is dropped. With no stamp in `now`, a target in `probed` means that the
    /// name of a new file is confirmed free.
    pub(super) fn checked(
        &mut self,
        path: PathBuf,
        (open, saves): (u64, u64),
        now: Option<Stamp>,
        probed: (Option<PathBuf>, u64, bool, bool),
        read: Option<Result<Reloaded, (String, bool)>>,
    ) {
        if self.checking.as_ref() == Some(&path) {
            self.checking = None;
        }
        if !self.doc.as_ref().is_some_and(|d| d.path == path && d.open == open && d.saves == saves) {
            return;
        }
        // Always refresh containment and link count while the file exists on disk, even when the stamp did not move
        // (e.g. symlink retargeted to an outside hardlink of the same inode) or the buffer has unsaved edits.
        let free = now.is_none() && probed.0.is_some();
        if now.is_some() || free {
            self.apply_doc_target(&path, probed.0, probed.1, probed.2, probed.3);
        }
        let Some(doc) = self.doc.as_mut().filter(|d| d.path == path && d.open == open && d.saves == saves) else {
            return;
        };
        // A new file is not on the disk yet, so its absence is no change. When the name is free, what a check kept of an
        // entry that another program made there and removed goes, with its notice. A save error stays.
        if now.is_none() && doc.uncreated() {
            if free {
                (doc.changed, doc.seen) = (false, None);
                self.msg.take_if(|(msg, _)| msg.starts_with("cannot reload "));
            }
            return;
        }
        if now.is_some() && doc.buf.dirty() {
            return doc.changed |= now != doc.disk.0;
        }
        if now == doc.seen {
            return;
        }
        let name = doc.path.file_name().unwrap_or_default().to_string_lossy();
        let read = match (now, read) {
            (None, _) => Err((format!("{name} is not on the disk now"), false)),
            (Some(_), Some(Ok(ok))) => Ok(ok),
            (Some(_), Some(Err((note, transient)))) => Err((format!("cannot reload {name}: {note}"), transient)),
            // The file had edits at the check, so the next check reads it.
            (Some(_), None) => return,
        };
        let (text, key, real_target, links, k_out, b_rep) = match read {
            Ok(reloaded) => {
                doc.seen = now;
                reloaded
            }
            Err((note, transient)) => {
                // On transient containment errors (Unchecked / pending pin), leave `doc.seen` at the prior revision
                // so the clean buffer automatically reloads once verification recovers.
                if !transient {
                    doc.seen = now;
                }
                doc.changed = true;
                self.bad_s(note);
                return;
            }
        };
        doc.key = key;
        self.apply_doc_target(&path, real_target, links, k_out, b_rep);
        let Some(doc) = self.doc.as_mut() else { return };
        let hash = Some(digest(text.as_bytes()));
        // The same text with a new stamp (a touch, or the save itself) needs no reload.
        // A new file at the path has an id that frn does not know until the next save.
        if hash == doc.disk.1 {
            return (doc.disk.0, doc.disk.2, doc.changed) = (now, None, false);
        }
        doc.changed = false;
        let (cur, follow) = (doc.buf.cur, doc.follow);
        doc.buf = Buffer::new(&text);
        // The cursor goes to the start of the cluster that holds it in the new text.
        doc.buf.cur = if follow { doc.buf.end() } else { doc.buf.snap(cur) };
        // In follow mode, the reveal at the end then puts the end on the last row.
        (doc.top, doc.row) = (if follow { 0 } else { doc.top.min(doc.buf.lines.len() - 1) }, 0);
        doc.disk = (now, hash, None, doc.disk.3);
        // An open Find takes the matches of the new text.
        if let Some((Seek::Find { from, found, at }, bar)) = &mut self.seek {
            *found = Matches::default();
            *found = doc.buf.find(bar.text());
            *at = (*at).min(found.len().saturating_sub(1));
            *from = doc.buf.snap(*from);
        }
        // Follow mode shows the end as the last row.
        if follow {
            self.reveal();
        }
    }
}

#[cfg(test)]
mod dirty_retry_tests {
    use super::*;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn idle(app: &mut App) {
        let end = Instant::now() + Duration::from_secs(10);
        while app.busy() && Instant::now() < end {
            app.poll(&|| false);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn edit_during_running_check_reloads() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("frn-dirty-app-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("a.txt");
        std::fs::write(&file, "old\n").unwrap();
        let mut app = App::new_at(root.clone(), Some((file, None)));
        idle(&mut app);
        let doc = app.doc.as_ref().unwrap();
        let (path, open, saves, seen) = (doc.path.clone(), doc.open, doc.saves, doc.seen);
        let dir = path.parent().unwrap().to_path_buf();
        // An old check result that saw the file before the edit is ready, and the UI has not taken it yet.
        let (tx, rx) = crate::slow::once();
        let key = path.clone();
        let done: Done =
            Box::new(move |app: &mut App| app.checked(key, (open, saves), seen, (None, 0, false, false), None));
        tx.send(done);
        app.checking = Some(path.clone());
        app.acts.push((rx, Lost::Check));
        std::fs::write(&path, "new text\n").unwrap();
        app.refresh_watched(&[dir], &|| false);
        app.poll(&|| false);
        idle(&mut app);
        assert!(app.doc.as_ref().unwrap().buf.text().contains("new text"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(feature = "git")]
    #[test]
    fn job_control_or_a_quit_in_the_poll_keeps_its_later_stages_owed() {
        // job control in the poll goes before the git run of a tree read that ended, which stays owed.
        // A quit that a ready result accepts in the poll, or job control, goes before the retry of the check of the
        // open file, which stays owed. A poll with neither takes the retry.
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("frn-poll-owed-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("a.txt");
        std::fs::write(&file, "text\n").unwrap();
        // The root listing waits, so it ends in the poll under job control and not in `new_at`. The file opens only
        // after that poll, so no open result reaches it and no reveal starts a new listing before its asserts.
        crate::tests::hold(&root);
        let held = crate::tests::Unhold(root.clone());
        let mut app = App::new_at(root.clone(), None);
        assert!(app.tree.busy(), "the held root listing ended in new_at");
        let at = app.git_at;
        crate::tests::release_and_wait(&root);
        drop(held);
        app.poll(&|| true);
        assert!(!app.tree.busy(), "the poll did not take the tree read");
        assert_eq!(app.git_at, at, "the poll ran git while job control waited");
        assert!(app.owed.as_ref().is_some_and(|owed| owed.git), "the git run of the tree read is not owed");
        idle(&mut app);
        app.open(file, None, None);
        idle(&mut app);
        let doc = app.doc.as_ref().unwrap();
        let owed = Some((doc.path.clone(), doc.open));
        for (quits, job) in [(true, false), (false, true)] {
            app.quit = false;
            app.again.1 = owed.clone();
            let (tx, rx) = crate::slow::once();
            let done: Done = Box::new(move |app: &mut App| app.quit = quits);
            tx.send(done);
            app.acts.push((rx, Lost::Check));
            app.poll(&|| job);
            assert!(app.acts.is_empty(), "the poll did not take the ready result");
            assert_eq!(app.again.1, owed, "the poll took the retry after a quit ({quits}) or job control ({job})");
        }
        app.quit = false;
        app.poll(&|| false);
        assert_eq!(app.again.1, None, "a poll with no quit and no job control did not take the retry");
        idle(&mut app);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(feature = "git")]
    #[test]
    fn job_control_during_a_watch_refresh_keeps_the_later_stages_owed() {
        // job control that comes during the tree stage leaves the check of the open file owed, and
        // job control during the check leaves the retries owed. A pass after job control runs them:
        // each stage looks for job control before it starts, also the first one, and the step to a new entry and a git
        // run wait too.
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("frn-owed-app-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("a.txt");
        std::fs::write(&file, "old\n").unwrap();
        let mut app = App::new_at(root.clone(), Some((file, None)));
        idle(&mut app);
        let path = app.doc.as_ref().unwrap().path.clone();
        let dir = path.parent().unwrap().to_path_buf();
        // A new entry queues an async background re-list (0 ms UI wait); job control keeps doc check owed.
        std::fs::write(&path, "new text\n").unwrap();
        std::fs::write(root.join("c.txt"), "c\n").unwrap();
        let old = app.git_at;
        app.pending_create_step = Some((path.clone(), 1, 0));
        app.refresh_watched(std::slice::from_ref(&dir), &|| true);
        assert!(app.pending_create_step.is_some(), "the step ran while job control waited");
        assert!(app.owed.is_some_and(|o| o.doc), "the check ran while job control waited");
        // Wait for the async listing worker to finish, then poll under job control: step and git stay owed.
        let end = Instant::now() + Duration::from_secs(5);
        while app.tree.busy() && Instant::now() < end {
            app.poll(&|| true);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.pending_create_step.is_some(), "the step ran while job control waited");
        assert!(app.git_at == old && app.owed.is_some_and(|o| o.git), "git ran while job control waited");
        app.pending_create_step = None;
        app.owed_files(&|| true);
        assert!(app.git_at == old && app.owed.is_some_and(|o| o.git && o.doc), "a stage ran before job control");
        app.owed_files(&|| false);
        idle(&mut app);
        assert!(app.owed.is_none(), "the owed stages did not run");
        assert!(app.doc.as_ref().unwrap().buf.text().contains("new text"));
        // Job control from the second look on: it comes during the check, so the retries stay owed.
        let looks = std::cell::Cell::new(0);
        let later = || {
            looks.set(looks.get() + 1);
            looks.get() > 1
        };
        app.owed = Some(OwedFiles { doc: true, ..OwedFiles::default() });
        app.owed_files(&later);
        assert!(app.owed.is_some_and(|o| !o.git && !o.view && !o.doc), "the retries ran while job control waited");
        idle(&mut app);
        app.owed_files(&|| false);
        assert!(app.owed.is_none(), "the owed retries did not run");
        // Job control that comes during the preview in `poll` leaves git owed.
        std::fs::write(&path, "newer text\n").unwrap();
        std::fs::write(root.join("b.txt"), "b\n").unwrap();
        (app.focus, app.owed) = (Focus::Tree, None);
        let old = app.git_at;
        app.refresh_watched(&[dir], &|| true);
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            looks.set(0);
            if app.poll(&later) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(looks.get(), 3, "job checked before tree, after preview, and before retry");
        assert!(app.git_at == old && app.owed.is_some_and(|o| o.git && o.doc), "a stage ran after the preview");
        app.owed_files(&|| false);
        idle(&mut app);
        assert!(app.owed.is_none(), "the owed stages did not run");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_quit_that_the_poll_of_the_pass_takes_goes_before_the_tick() {
        // the poll of the pass after the keys ends a save that quits. A done call that sets the
        // quit stands for the end of that save. The fallback tick that is due does not run after it.
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("frn-quit-poll-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let mut app = App::new_at(root.clone(), None);
        idle(&mut app);
        let (tx, rx) = crate::slow::once();
        let done: Done = Box::new(|app: &mut App| app.quit = true);
        tx.send(done);
        app.acts.push((rx, Lost::Check));
        let (mut watcher, mut held, mut resync) = (None, None, false);
        let old = Instant::now().checked_sub(crate::TICK * 2).unwrap();
        let mut last_tick = old;
        crate::reconcile(&mut watcher, &mut app, false, true, &mut held, &mut resync, &mut last_tick);
        assert!(app.quit, "the poll did not take the quit");
        assert!(last_tick == old && !resync && watcher.is_none(), "the tick ran after the quit");
        let _ = std::fs::remove_dir_all(&root);
    }
}
