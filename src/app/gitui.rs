use super::*;

/// The Alt-D view: its target, its intent token and the selected row.
pub struct DiffView {
    pub path: PathBuf,
    pub token: u64,
    pub sel: usize,
    /// Alt-L: the pin once a base run settled, and the list selection and token under a shown commit (`path`).
    pub log: Option<(Option<Option<Pin>>, usize, u64)>,
    /// 0 unstaged, 1 staged or 2 all, and the snapshot key of the rows that drew.
    pub mode: u8,
    pub seen: Option<crate::stage::Key>,
}

impl DiffView {
    /// Esc on a shown commit goes back to the list with its selection, page and token, and on the list closes.
    pub(super) fn back(self) -> Option<DiffView> {
        let (pin, sel, token) = self.log.filter(|_| !self.path.as_os_str().is_empty())?;
        Some(DiffView { path: PathBuf::new(), token, sel, log: Some((pin, sel, token)), mode: 0, seen: None })
    }
}

impl App {
    pub(super) fn gutter_reqs(&self) -> [Option<Tag>; 2] {
        // An Alt-L read goes with its pin, also while the source is unknown now.
        let pinned = |d: &&DiffView| d.log.as_ref().is_some_and(|l| matches!(l.0, Some(Some(_))));
        let log = self.diff.as_ref().filter(pinned).map(|d| (0, d.path.clone(), LOG, 0, d.token, 0));
        let Some(g) = self.git.source.as_ref().map(|_| self.git.source_gen) else { return [None, log] };
        let ed = self.doc.as_ref().map(|d| (g, d.path.clone(), d.open, d.saves, d.buf.buf_id, d.buf.edit_gen));
        let pane = match &self.diff {
            Some(d) if d.log.is_some() => log,
            Some(d) => {
                let rev = self.doc.as_ref().filter(|doc| doc.path == d.path).map_or(0, |doc| doc.saves);
                Some((g, d.path.clone(), 0, rev, d.token, u64::from(d.mode)))
            }
            None => None,
        };
        [ed, pane]
    }

    pub fn gutter_tag(&self) -> Option<Tag> {
        let [edit, pane] = self.gutter_reqs();
        if self.diff.is_some() || self.view.is_some() { pane } else { edit }
    }

    /// The debounce wake only when admission can proceed; else the end of the worker wakes the main loop.
    pub(super) fn gutter_at(&self) -> Option<(Instant, usize)> {
        let reqs = self.gutter_reqs();
        let edit_wait = if self.pending_jump.is_some() { Duration::ZERO } else { GUTTER_WAIT };
        let wait = [edit_wait, Duration::ZERO];
        let open = [self.diff.is_none() && self.gutter_armed, true];
        let wanted = |k: usize| open[k] && reqs[k].as_ref().is_some_and(|tag| self.git.gutter_wanted(tag));
        (0..2).filter(|&k| wanted(k) && self.git.gutter_free()).map(|k| (self.gut_seen[k].1 + wait[k], k)).min()
    }

    #[cfg(test)]
    pub fn arm_gutter(&mut self) {
        self.gutter_armed = true;
    }

    #[cfg(test)]
    pub fn git_interval(&self) -> Duration {
        self.git_interval
    }

    #[cfg(all(test, feature = "watch"))]
    pub fn git_debounce_pending(&self) -> bool {
        self.git_debounce.is_some()
    }

    pub fn poll_gutter(&mut self) -> bool {
        // A confirmation revokes Alt-D as it shows.
        self.diff.take_if(|_| self.prompt.is_some());
        #[cfg(feature = "git-write")]
        let commit = {
            self.commit.take_if(|c| c.step < 4 && self.prompt.is_some());
            let c = self.poll_commit() | self.poll_push();
            if let Some((_, rev)) = self.latch.take_if(|_| !self.git.writing() && self.git.gutter.push.is_none()) {
                // A Save or Discard choice holds only while the text stays at its revision.
                self.quit_req(rev.is_none() || rev != self.doc.as_ref().map(|d| (d.buf.buf_id, d.buf.edit_gen)), false);
            }
            c
        };
        #[cfg(not(feature = "git-write"))]
        let commit = false;
        // A peek pins once a base run of this root settled, and another verified repo revokes it.
        if let Some((pin @ None, ..)) = self.diff.as_mut().and_then(|d| d.log.as_mut()) {
            *pin = self.git.settled.then(|| Some((self.git.source.clone()?, self.git.bind.clone())));
        }
        let other = |p: &Pin| self.git.source.as_ref().is_some_and(|s| s.id.0 != p.0.id.0 || s.id.1 != p.0.id.1);
        self.diff.take_if(|d| d.log.as_ref().and_then(|l| l.0.as_ref()?.as_ref()).is_some_and(other));
        let (now, mut reqs) = (Instant::now(), self.gutter_reqs());
        let tags = reqs.each_ref().map(Option::as_ref);
        for (seen, content) in self.gut_seen.iter_mut().zip(tags.map(|t| t.map(|t| (t.4, t.5)))) {
            if content != seen.0 {
                *seen = (content, now);
            }
        }
        // An open diff whose job waits redraws as refreshing.
        let waits = tags[1].is_some_and(|tag| self.diff.is_some() && self.git.gutter_wanted(tag));
        let took = self.git.take_gutter(tags);
        let mut draw = took | waits;
        if took
            && self.diff.is_none()
            && self.focus == Focus::Edit
            && self.doc_shown()
            && let Some(forward) = self.pending_jump.take()
        {
            self.jump(forward);
        }
        if let Some((_, k)) = self.gutter_at().filter(|at| at.0 <= now)
            && let Some(tag) = reqs[k].take()
        {
            let ok = |d: &&Doc| d.buf.records() <= crate::diff::RECORDS && d.buf.size() <= crate::diff::BYTES;
            let text = if k > 0 { Some(None) } else { self.doc.as_ref().filter(ok).map(|d| Some(d.buf.text().into())) };
            let pin = self.diff.as_ref().and_then(|d| d.log.as_ref()?.0.clone()?).filter(|_| k > 0);
            draw |= self.git.gutter_start(k, tag, text, pin);
        }
        draw | commit
    }

    /// Takes the end of the commit run, and starts an asked check or write in a free slot.
    #[cfg(feature = "git-write")]
    #[inline(never)]
    pub(super) fn poll_commit(&mut self) -> bool {
        if let Some((token, write, got)) = self.git.take_commit() {
            let bound = |c: &Commit| self.git.source.as_ref() == Some(&c.source);
            match (self.commit.take_if(|c| c.token == token), got) {
                (Some(c), Ok(snap)) if !write && bound(&c) => {
                    // a scope with a staged path that changed again commits the staged version by default.
                    let only = snap.inside.then_some(snap.mixed);
                    self.commit = Some(Commit { snap, step: 2, only, ..c })
                }
                (_, Ok(note)) if write => self.set_msg(note.branch, Tone::Named(0)),
                (Some(_), Ok(_)) => self.bad("HEAD moved after the bar opened"),
                (c, Err(e)) if write || c.is_some() => self.bad_s(e),
                _ => {}
            }
            if write {
                self.git_interval = GIT_EVERY;
                self.git_run();
                // The view reloads its mode after a stage; the cursor stays, clamped to the new rows.
                _ = self.diff.as_mut().map(|d| d.token = fresh_id());
            }
            return true;
        }
        let free = self.git.gutter_free();
        let Some(c) = self.commit.as_mut().filter(|c| free && c.step.is_multiple_of(3)) else { return false };
        let write = (c.step == 3)
            .then(|| crate::commit::Write::Commit(c.field.text().to_string(), c.snap.clone(), c.only == Some(true)));
        c.step += 1;
        if !self.git.commit_start((c.source.clone(), c.scope.clone(), c.token), write) {
            self.commit = None;
            self.bad("frn cannot start git");
        }
        true
    }

    /// Takes the newest step of the push run and starts an asked bar in a free slot; a prompt revokes a bar.
    #[cfg(feature = "git-write")]
    #[inline(never)]
    pub(super) fn poll_push(&mut self) -> bool {
        if self.prompt.is_some() && self.push.take_if(|b| b.step < 4).is_some() {
            self.git.push_tell(0, false);
        }
        match (self.git.push_step(), &mut self.push) {
            (Some((crate::push::Step::Show(mut rows, step), _)), Some(b)) => {
                match (&mut rows[..], b.lines.first_mut()) {
                    ([row], Some(first)) => std::mem::swap(row, first),
                    _ => b.lines = rows,
                }
                (b.step, b.seen) = (step, false);
            }
            (Some((crate::push::Step::Done(got), asked)), b) if asked || b.is_some() => {
                let note = got.map_or_else(|e| (e, Tone::Bad), |n| (n, Tone::Named(0)));
                (self.git.said, self.push) = (self.latch.map(|_| note.0.clone()), None);
                self.set_msg(note.0, note.1);
                self.git_interval = GIT_EVERY;
                self.git_run();
            }
            (Some(_), _) => {}
            (None, Some(b)) if b.step == 0 && self.git.gutter_free() => {
                b.step = 1;
                if !self.git.push_start() {
                    self.push = None;
                    self.bad("frn cannot start git");
                }
            }
            (None, _) => return false,
        }
        true
    }

    /// The keys of the push bar: Esc revokes it, a fresh Enter approves a step on the terminal, the rest scroll.
    #[cfg(feature = "git-write")]
    pub(super) fn push_key(&mut self, code: KeyCode) {
        let (page, now, Some(b)) = (self.page(), Instant::now(), self.push.as_mut()) else { return };
        match code {
            KeyCode::Esc if b.step < 4 => (self.push, _) = (None, self.git.push_tell(0, false)),
            // A held Enter repeats within `FRESH`, so it cannot approve the next step too.
            KeyCode::Enter
                if b.enter.replace(now).is_none_or(|t| now - t >= FRESH) && b.seen && matches!(b.step, 2 | 3) =>
            {
                (_, b.step) = (self.git.push_tell(b.step, false), if b.step == 2 { 1 } else { 4 });
            }
            KeyCode::Up | KeyCode::PageUp => b.top = b.top.saturating_sub(if code == KeyCode::Up { 1 } else { page }),
            KeyCode::Down | KeyCode::PageDown => b.top += if code == KeyCode::Down { 1 } else { page },
            _ => {}
        }
    }

    /// Alt-C: the bar of the root (Some(true)), of the shown file or the selected item (Some(false)), or why not.
    #[cfg(feature = "git-write")]
    pub(super) fn open_commit(&mut self, root: Option<bool>) {
        let doc = self.doc.as_ref().filter(|_| self.focus == Focus::Edit && self.doc_shown());
        let item = doc
            .map(|d| (d.path.clone(), false))
            .or_else(|| self.tree.selected().filter(|r| !r.note).map(|r| (r.path(), r.dir)));
        let item = root.and_then(|root| root.then(|| (self.tree.root.clone(), true)).or(item));
        let (Some(scope), Some(source), None) = (item, self.git.source.clone(), self.commit_waits()) else {
            let why = self.commit_waits().unwrap_or("select a file or a folder in a git repo to commit");
            return self.bad(why);
        };
        let name = scope.0.file_name().map_or_else(|| pathbar::shown(&scope.0), |n| n.to_string_lossy().into_owned());
        let field = Bar::new(if scope.1 { format!("Edit files in {name}") } else { format!("Edit {name}") });
        self.git.take_gutter([None, None]);
        let (token, snap) = (crate::buffer::fresh_id(), Default::default());
        let commit = Commit { scope, token, source, snap, field, top: 0, step: 0, only: None, seen: false };
        (
            self.diff,
            self.commit,
            self.bar,
            self.naming,
            self.seek,
            self.replay,
            self.drag,
            self.bar_drag,
            self.field_rect,
        ) = (None, Some(commit), None, None, None, None, false, None, None);
    }

    #[cfg(feature = "git-write")]
    #[inline(never)]
    pub(super) fn open_push(&mut self) {
        match (&self.git.source, &self.git.gutter.push) {
            (Some(_), None) => (self.diff, self.push) = (None, Some(crate::push::Bar::default())),
            (_, Some(_)) => self.bad("a push runs: Alt-P after it"),
            _ => self.bad("open a git repo to push"),
        }
    }

    /// Why a commit waits: unsaved edits or a running save.
    #[cfg(feature = "git-write")]
    pub(super) fn commit_waits(&self) -> Option<&'static str> {
        let saving = self.saving.as_ref().map(|_| "a save is running: commit after it");
        saving.or(self.doc.as_ref().is_some_and(|d| d.buf.dirty()).then_some("save your changes first, then commit"))
    }

    /// The keys of the commit bar: Esc closes it, Up and Down scroll the rows, Enter asks the write once.
    #[cfg(feature = "git-write")]
    pub(super) fn commit_key(&mut self, k: KeyEvent, ctrl: bool, alt: bool, shift: bool) {
        let (waits, press) = (self.commit_waits(), k.kind == KeyEventKind::Press);
        let Some(c) = self.commit.as_mut().filter(|c| c.step <= 2) else { return };
        match k.code {
            KeyCode::Esc => self.commit = None,
            KeyCode::Up => c.top = c.top.saturating_sub(1),
            KeyCode::Down => c.top += 1,
            // only a fresh plain Tab switches, and only a fresh plain Enter commits.
            KeyCode::Tab | KeyCode::Enter if !press || k.modifiers != KeyModifiers::NONE => {}
            KeyCode::Tab => (c.only, c.seen) = (c.only.map(|o| !o), false),
            KeyCode::Enter if c.step == 2 => {
                let (text, new) = (c.field.text(), c.snap.rows.iter().any(|r| r.0 == '?'));
                let only = c.only == Some(true);
                let why = [
                    (only && !c.seen, "the staged paths have not shown yet"),
                    (new && !only, "stage the new files first: git add -N"),
                    (text.trim().is_empty(), "write a commit message"),
                    (text.len() >= 4096, "the message is over 4 KiB"),
                    (self.git.source.as_ref() != Some(&c.source), "HEAD moved after the bar opened"),
                ];
                match why.into_iter().find(|w| w.0).map(|w| w.1).or(waits) {
                    Some(why) => self.bad(why),
                    None => c.step = 3,
                }
            }
            KeyCode::Char('c') if ctrl => self.bar_copy(FieldKind::Commit, false),
            KeyCode::Char('x') if ctrl => self.bar_copy(FieldKind::Commit, true),
            _ => _ = c.field.edit_key(k.code, ctrl, alt, shift),
        }
    }

    /// What the Alt-D view shows in place of the rows of `gut`, empty with rows.
    pub fn diff_note<'a>(&self, gut: Option<&'a Gut>) -> &'a str {
        let (tag, log) = (self.gutter_tag(), usize::from(self.diff.as_ref().is_some_and(|d| d.log.is_some())));
        match (gut, &tag) {
            (Some(Gut::Rows(rows, ..) | Gut::Log(rows, ..)), _) => ["", "no changes"][usize::from(rows.is_empty())],
            (Some(Gut::Off), _) => "no diff: the file has a filter attribute",
            (Some(Gut::Note(note)), _) => note,
            (_, Some(tag)) if self.git.pending(tag) => ["loading diff…", "loading log…"][log],
            (_, None) if !self.git.settled => ["loading diff…", "loading log…"][log],
            (_, None) => "HEAD unavailable",
            (_, Some((_, p, LOG, ..))) if !p.as_os_str().is_empty() => "no show: git failed or took over 10 seconds",
            _ => ["no diff: git failed or took over 10 seconds", "no log: git failed or took over 10 seconds"][log],
        }
    }

    pub(super) fn git_run(&mut self) {
        self.git_debounce = None;
        // A tree refresh does not run git again before the retry time either.
        if self.git.failing && self.git_at.elapsed() < GIT_RETRY {
            return;
        }
        self.git.start(&self.tree.root);
        self.git_at = Instant::now();
    }

    #[inline(never)]
    pub fn poll_git(&mut self) -> bool {
        let was_running = self.git.busy();
        let (late, done) = (self.git.late, self.git.poll(&self.tree.root));
        if was_running && !self.git.busy() {
            self.git_interval = if done || self.git.late || self.git.failing { GIT_EVERY } else { GIT_IDLE };
        }
        _ = (done && self.tree.picking()).then(|| self.pick_rows());
        if self.git.late && !late {
            self.bad("git status took over 10 seconds, so the git colors are old");
        }
        // A failed run keeps the marks and says why, once for each cause.
        if let Some(note) = self.git.take_note() {
            self.bad_s(note);
            return true;
        }
        done
    }

    /// F7: the tree selects the next file row with a git letter after the selection, from the top again at the end,
    /// and the edit pane shows it. A file in a closed folder has no row, so it is not a stop.
    #[inline(never)]
    pub(super) fn next_changed(&mut self) {
        let (rows, n) = (&self.tree.rows, self.tree.rows.len());
        let mut path = PathBuf::new();
        let changed = |i: &usize| {
            !rows[*i].dir && {
                rows[*i].path_in(&mut path);
                self.git.marks.contains_key(&path)
            }
        };
        let start = self.tree.sel + usize::from(!self.tree.root_selected);
        let from_root = std::mem::take(&mut self.tree.root_selected);
        let Some(i) = (0..n).map(|d| (start + d) % n).find(changed) else {
            if from_root && self.focus == Focus::Tree {
                self.preview();
            }
            return self.bad("no changed file shows in the tree");
        };
        self.tree.forget_want();
        (self.tree.sel, self.focus) = (i, Focus::Tree);
        self.preview();
    }

    /// Goes to the next or the previous hunk start, wrapping. A deletion hunk starts at its gutter row.
    /// Arms editor HEAD gutter comparison lazily on first use in the editor.
    #[inline(never)]
    pub(super) fn jump(&mut self, forward: bool) {
        let line = self.diff.as_ref().map_or_else(|| self.doc.as_ref().map_or(0, |d| d.buf.cur.line), |d| d.sel);
        let first_arm = self.diff.is_none() && !self.gutter_armed;
        if first_arm {
            self.gutter_armed = true;
        }
        let stops: Vec<usize> = match self.git.gut(self.gutter_tag().as_ref()) {
            Some(Gut::Marks(hunks)) => hunks.stops.clone(),
            Some(Gut::Rows(rows, ..)) => {
                let mut out = Vec::new();
                for (i, r) in rows.iter().enumerate() {
                    if r.0 == '@' {
                        out.push(i);
                    }
                }
                out
            }
            _ => {
                if first_arm && self.git.source.is_some() && self.gutter_tag().is_some() {
                    self.pending_jump = Some(forward);
                    self.set_msg("loading hunks…".into(), Tone::Named(0));
                } else {
                    self.bad("hunks unavailable");
                }
                return;
            }
        };
        let n = stops.len();
        if n == 0 {
            return self.set_msg("no hunks".into(), Tone::Named(0));
        }
        let i =
            if forward { stops.partition_point(|&s| s <= line) } else { stops.partition_point(|&s| s < line) + n - 1 };
        let (row, i) = (stops[i % n], i % n);
        self.set_msg(format!("hunk {} of {n}", i + 1), Tone::Named(0));
        if let Some(d) = &mut self.diff {
            return d.sel = row;
        }
        let Some(doc) = &mut self.doc else { return };
        doc.follow = false;
        doc.buf.horizontal(Pos::new(row, 0), false);
        self.reveal();
    }

    pub(super) fn toggle_diff(&mut self, log: bool) {
        let doc = self.doc.as_ref().filter(|_| self.focus == Focus::Edit && self.doc_shown()).map(|d| d.path.clone());
        let (path, token) =
            (doc.or_else(|| self.tree.selected().filter(|r| !r.dir && !r.note).map(|r| r.path())), fresh_id());
        match if log { Some(PathBuf::new()) } else { path } {
            _ if self.diff.take().is_some() => {}
            Some(path) => {
                let log = log.then_some((None, 0, token));
                self.diff = Some(DiffView { path, token, sel: 0, log, mode: 0, seen: None });
            }
            None => self.bad("select a file"),
        }
    }

    pub(super) fn diff_move(&mut self, step: isize, page: bool) {
        let gut = self.git.gut(self.gutter_tag().as_ref());
        let n = if let Some(Gut::Rows(rows, ..) | Gut::Log(rows, ..)) = gut { rows.len() } else { 0 };
        let dirty = self.diff.as_ref().zip(self.doc.as_ref()).is_some_and(|(d, o)| d.path == o.path && o.buf.dirty());
        let body = self.page().saturating_sub(1 + usize::from(dirty)).max(1) as isize;
        if let Some(d) = &mut self.diff {
            d.sel = d.sel.saturating_add_signed(step * [1, body][usize::from(page)]).min(n.max(1) - 1);
        }
    }

    /// A stage key: `s`, `u`, `S` or `U` on the drawn rows of the view, or Alt-S and Alt-U (`tree`) on the
    /// selected file with a fresh snapshot. It runs as a write in the commit slot.
    #[cfg(feature = "git-write")]
    pub(super) fn stage(&mut self, key: char, tree: bool) {
        let gut = self.gutter_tag().filter(|t| !self.git.pending(t)).and_then(|t| self.git.gut(Some(&t)));
        let at = match (&self.diff, gut) {
            _ if tree => self
                .tree
                .selected()
                .filter(|r| !r.dir && !r.note && self.focus == Focus::Tree)
                .map(|r| (r.path(), 2, 0, None)),
            (Some(d), Some(Gut::Rows(rows, _, k))) if d.seen.as_ref() == Some(k) => Some((
                d.path.clone(),
                d.mode,
                rows.iter().take(d.sel + 1).filter(|r| r.0 == '@').count(),
                Some(k.clone()),
            )),
            _ => None,
        };
        let top = self.git.source.as_ref().map(|s| &s.id.0);
        let raw = at.as_ref().zip(top).and_then(|(at, top)| at.0.strip_prefix(top).ok()).map(Path::to_path_buf);
        let why = match at {
            None => {
                [Some("the diff has no current rows"), Some("select a file in the tree to stage it")][usize::from(tree)]
            }
            _ if raw.is_none() => Some("open a git repo to stage"),
            Some((_, m, _, _)) if key.is_ascii_lowercase() && (m, key) != (0, 's') && (m, key) != (1, 'u') => {
                Some("s stages in [unstaged] and u unstages in [staged]")
            }
            Some((_, _, 0, _)) if key.is_ascii_lowercase() => Some("select a hunk"),
            _ if !self.git.gutter_free() => Some("git is busy: press it again"),
            _ => self.commit_waits(),
        };
        let (Some((path, mode, hunk, seen)), Some(raw), None) = (at, raw, why) else {
            return self.msg = why.map(|why| (crate::text::replace_str(why, "commit", "stage"), Tone::Bad));
        };
        let (path, source) = (path.clone(), self.git.source.clone().unwrap_or_default());
        let act = crate::commit::Write::Stage((raw, key, mode, hunk, seen));
        if !self.git.commit_start((source, (path, false), fresh_id()), Some(act)) {
            self.bad("frn cannot start git");
        }
    }

    /// Enter in the open diff: a `+` or context row of current rows opens its disk line, when no edit and no save can
    /// make the editor differ from the disk text of the rows.
    #[inline(never)]
    pub(super) fn diff_enter(&mut self) {
        let tag = self.gutter_tag().filter(|tag| !self.git.pending(tag));
        // Alt-L: Enter on a listed commit shows it with a fresh token, and keeps the list selection and token.
        if let Some(DiffView { path, token, sel, log: Some(log), .. }) = &mut self.diff {
            if let Some(Gut::Log(_, oids, _)) = self.git.gut(tag.as_ref())
                && let Some(oid) = oids.get(*sel)
            {
                (log.1, log.2, *path, *token, *sel) = (*sel, *token, oid.into(), fresh_id(), 0);
            }
            return;
        }
        let (Some(d), Some(Gut::Rows(rows, hash, _))) = (&self.diff, self.git.gut(tag.as_ref())) else {
            return self.bad("the diff has no current rows");
        };
        if d.mode == 1 {
            return self.bad("switch to a disk view");
        }
        let Some(&(_, _, Some(line), _)) = rows.get(d.sel) else {
            return self.bad("Enter opens the disk line of a + or context row");
        };
        let note = match &self.doc {
            Some(doc) if doc.buf.dirty() => "Ctrl-S first: the diff is of the disk",
            _ if self.saving.is_some() => "a save runs: Enter again after it",
            Some(doc) if doc.path == d.path && doc.disk.1 != Some(*hash) => "the disk changed: the diff refreshes",
            _ => {
                let path = self.diff.take().map(|d| d.path).unwrap_or_default();
                return self.ask_open(path, Some((Pos::new(line, 0), None)), None);
            }
        };
        self.bad(note);
    }

    /// Periodic git refresh (5 s active, 60 s idle) and debounced content-watch git trigger.
    pub fn tick_git(&mut self) {
        let debounced = self.git_debounce.is_some_and(|at| Instant::now() >= at);
        if debounced || self.git_at.elapsed() >= self.git_every() {
            self.git_run();
        }
    }

    pub fn git_wait(&self) -> Duration {
        let poll = self.git_every().saturating_sub(self.git_at.elapsed());
        match self.git_debounce {
            Some(at) => poll.min(at.saturating_duration_since(Instant::now())),
            None => poll,
        }
    }

    /// The time between git runs: longer after a failure or while focused and idle with no changes.
    pub(super) fn git_every(&self) -> Duration {
        if self.git.failing { GIT_RETRY } else { self.git_interval }
    }

    pub(super) fn reset_git_interval(&mut self) {
        self.git_interval = GIT_EVERY;
    }

    pub(super) fn schedule_git_debounce(&mut self) {
        self.git_debounce = Some(crate::slow::deadline(GIT_DEBOUNCE));
    }

    /// A git run for a listing that changed: at once when the last run is older than the debounce, else at most one
    /// more run `GIT_DEBOUNCE` after the first change that had to wait (prototype: rate limit for name-event storms).
    pub(super) fn git_run_soon(&mut self) {
        if self.git_at.elapsed() >= GIT_DEBOUNCE {
            self.git_run();
        } else {
            self.git_debounce.get_or_insert(crate::slow::deadline(GIT_DEBOUNCE));
        }
    }

    pub(super) fn toggle_pick(&mut self) {
        self.tree.toggle_pick();
        self.pick_rows();
        _ = (self.focus == Focus::Tree).then(|| self.preview());
    }

    /// The rows of Alt-G from the last git run. A base record goes first: it is deleted when it has no file. A
    /// selection that moves to another path shows it.
    #[inline(never)]
    pub(super) fn pick_rows(&mut self) {
        let was = self.tree.selected().map(|r| r.path());
        let mut items = Vec::with_capacity(self.git.marks.len());
        for p in self.git.marks.keys() {
            items.push((p.clone(), self.git.gone.contains(p.as_path())));
        }
        if let Some(a) = &self.git.ahead {
            for p in a.paths.keys() {
                if !self.git.marks.contains_key(p.as_path()) {
                    items.push((p.clone(), a.gone.contains(p.as_path())));
                }
            }
        }
        self.tree.pick_rows(items);
        self.last_click = None;
        _ = (self.focus == Focus::Tree && self.tree.selected().map(|r| r.path()) != was).then(|| self.preview());
    }
}
