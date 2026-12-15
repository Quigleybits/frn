use super::*;

impl App {
    #[inline(never)]
    pub fn paste_too_large(&mut self) {
        (self.bar_drag, self.last_bar_click) = (None, None);
        self.cancel_pending();
        self.bad_s(format!("paste too large, limit {}", preview::human(MAX_BYTES)));
    }

    #[inline(never)]
    pub fn paste_keys_ignored(&mut self, n: usize) {
        let word = if n == 1 { "key" } else { "keys" };
        self.bad_s(format!("ignored {n} {word} that came with a paste"));
    }

    /// The terminal's own paste.
    #[inline(never)]
    pub fn paste(&mut self, text: &str) {
        (self.bar_drag, self.last_bar_click) = (None, None);
        self.cancel_pending();
        if self.help.is_some() {
            return;
        }
        if self.has_git_overlay() {
            #[cfg(feature = "git-write")]
            if let Some(c) = &mut self.commit {
                if text.len() as u64 > MAX_BYTES {
                    self.paste_too_large();
                    return;
                }
                return if c.step <= 2 && text.chars().any(|ch| !ch.is_control()) {
                    c.field.insert(&norm_eol(text, ' '))
                };
            }
            return;
        }
        if text.len() as u64 > MAX_BYTES {
            self.paste_too_large();
            return;
        }
        if let Some(bar) = &mut self.bar {
            let before = bar.edits();
            bar.insert(text);
            bar.changed(&self.tree.root, false);
            if bar.edits() != before {
                self.going.iter_mut().for_each(|g| g.2 = false);
            }
            return;
        }
        if let Some((_, bar)) = &mut self.naming {
            return bar.insert(text);
        }
        if let Some((_, bar)) = &mut self.seek {
            let before = bar.edits();
            bar.insert(text);
            return if bar.edits() != before {
                self.field_rect = None;
                self.search();
            };
        }
        if let Some(ps) = &mut self.psearch {
            let before = ps.bar.edits();
            let prev_hash = crate::fsio::digest(ps.bar.text().as_bytes());
            ps.bar.insert(text);
            if ps.bar.edits() != before {
                ps.clamp_query();
                self.field_rect = None;
                if crate::fsio::digest(ps.bar.text().as_bytes()) != prev_hash {
                    self.psearch_restart();
                }
            }
            return;
        }
        if self.focus == Focus::Edit && self.doc_shown() && self.prompt.is_none() {
            // The paste puts `breaks + 1` lines in place of the lines of the selection, so the check counts the
            // document that the paste would make, before any copy of the text.
            if let Some(doc) = &mut self.doc {
                let (a, b) = doc.buf.selection().unwrap_or((doc.buf.cur, doc.buf.cur));
                if doc.buf.lines.len() - (b.line - a.line) + crate::buffer::breaks(text) > MAX_LINES {
                    let note = format!("cannot paste: the document would have more than {MAX_LINES} lines");
                    return self.bad_s(note);
                }
                doc.buf.insert(&norm_eol(text, '\n'), Kind::Other);
                doc.follow = false;
            }
            self.reveal();
        }
    }

    #[inline(never)]
    pub fn key(&mut self, mut key: KeyEvent) {
        if key.kind == KeyEventKind::Release || !key.modifiers.supported() {
            return;
        }
        // Normalize uppercase Ctrl-letters (e.g. Caps Lock or CSI u) while keeping AltGr (Ctrl+Alt) untouched.
        if let KeyCode::Char(c) = &mut key.code
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT)
        {
            *c = c.to_ascii_lowercase();
        }
        #[cfg(feature = "git-write")]
        let commit_open = self.commit.is_some();
        #[cfg(not(feature = "git-write"))]
        let commit_open = false;
        let field =
            self.bar.is_some() || self.naming.is_some() || self.seek.is_some() || self.psearch.is_some() || commit_open;
        // A key while the button is down ends a text drag or a tree move, so the release copies or moves nothing.
        (self.msg, self.msg_until, self.select_drag, self.bar_drag, self.last_bar_click) =
            (None, None, false, None, None);
        #[cfg(feature = "extras")]
        {
            self.tree_drag = None;
        }
        self.cancel_pending();
        let (quitting, chord) = (std::mem::take(&mut self.quitting), std::mem::take(&mut self.chord));
        // Even a key disabled by a rule ends a drag, a pending move or a two-key sequence.
        let Some(key) = crate::keymap::KeyMap::map(self, key, field) else { return };
        // On laptops the F keys often control media/brightness, so each F-key action also has an Alt letter.
        // Ctrl and Alt together are AltGr, which types a character, so they are no Alt letter.
        let (shift, alt, ctrl) = (
            key.modifiers.contains(KeyModifiers::SHIFT),
            key.modifiers.contains(KeyModifiers::ALT),
            key.modifiers.contains(KeyModifiers::CONTROL),
        );
        let (alt_only, ctrl) = (alt && !ctrl, ctrl && !alt);
        // Ctrl-Q quits directly everywhere outside confirmation prompts, dismissing help or any open input field first.
        #[cfg(feature = "git-write")]
        let push = self.push.is_some() || self.git.gutter.push.is_some();
        #[cfg(not(feature = "git-write"))]
        let push = false;
        if ctrl && key.code == KeyCode::Char('q') && (self.prompt.is_none() || push) {
            self.going.iter_mut().for_each(|g| g.2 = false);
            (self.help, self.bar, self.naming, self.seek, self.psearch) = (None, None, None, None, None);
            #[cfg(feature = "git")]
            {
                self.diff = None;
            }
            #[cfg(feature = "git-write")]
            {
                self.commit.take_if(|c| c.step < 4);
                self.push = None;
                self.git.push_tell(0, false);
            }
            self.prompt = None;
            return self.quit_req(true, quitting);
        }
        let help_key = key.code == KeyCode::F(1) || (alt_only && key.code == KeyCode::Char('h'));
        if self.help.is_some() {
            // Shift-Right leaves the help for the file, as a click on the tree does.
            let leave = help_key || (key.code == KeyCode::Right && key.modifiers == KeyModifiers::SHIFT);
            return if leave { self.help = None } else { self.help_key(key.code) };
        }
        if help_key && self.prompt.is_none() {
            // The help takes all mouse input, so a drag that is on now cannot see its release.
            (self.drag, self.select_drag, self.help_sel) = (false, false, None);
            return self.help = Some(0);
        }
        if self.prompt.is_some() {
            return self.prompt_key(key);
        }
        #[cfg(feature = "git-write")]
        let alt_c =
            key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::ALT && key.kind == KeyEventKind::Press;
        #[cfg(feature = "git-write")]
        if alt_c && self.bar.as_ref().is_some_and(|b| b.text() == pathbar::shown(&self.tree.root)) {
            self.bar.take_if(|_| chord);
            return self.open_commit(chord.then_some(true));
        }
        #[cfg(not(feature = "git-write"))]
        let _ = chord;
        #[cfg(feature = "git")]
        let diff_open = self.diff.is_some();
        #[cfg(not(feature = "git"))]
        let diff_open = false;
        if ctrl && key.code == KeyCode::Char('v') && (field || (self.focus == Focus::Edit && !diff_open)) {
            return self.paste_clip();
        }
        // Ctrl-L in an open path bar arms the root chord too, and every field passes Ctrl-S during a write.
        if ctrl && key.code == KeyCode::Char('l') && self.bar.is_some() {
            return (self.bar, self.chord, self.replay) = (Some(self.root_bar()), true, None);
        }
        if ctrl && key.code == KeyCode::Char('s') && self.git.writing() {
            return self.save(Then::Stay, None);
        }
        if self.bar.is_some() {
            return self.bar_key(key.code, ctrl, alt_only, shift, key.kind == KeyEventKind::Repeat);
        }
        if self.naming.is_some() {
            return self.name_key(key.code, ctrl, alt_only, shift, key.kind == KeyEventKind::Repeat);
        }
        if self.seek.is_some() {
            return self.seek_key(key.code, ctrl, alt_only, shift);
        }
        if self.psearch.is_some() {
            return self.psearch_key(key.code, ctrl, alt_only, shift);
        }
        #[cfg(feature = "git-write")]
        if self.commit.is_some() {
            return self.commit_key(key, ctrl, alt_only, shift);
        }
        #[cfg(feature = "git")]
        let hunk = match (key.code, key.modifiers) {
            (KeyCode::F(6), KeyModifiers::NONE) | (KeyCode::Char('.'), KeyModifiers::ALT) => Some(true),
            (KeyCode::F(6), KeyModifiers::SHIFT) | (KeyCode::Char(','), KeyModifiers::ALT) => Some(false),
            _ => None,
        };
        #[cfg(feature = "git")]
        let (alt_d, diff, alt_l) = (
            key.code == KeyCode::Char('d') && key.modifiers == KeyModifiers::ALT,
            self.diff.is_some(),
            key.code == KeyCode::Char('l') && key.modifiers == KeyModifiers::ALT,
        );
        let press = key.kind == KeyEventKind::Press;
        match key.code {
            #[cfg(feature = "git-write")]
            _ if self.push.is_some() => self.push_key(key.code),
            KeyCode::Char('s') if ctrl => self.save(Then::Stay, None),
            #[cfg(feature = "git-write")]
            KeyCode::Char('p') if key.modifiers == KeyModifiers::ALT && press => self.open_push(),
            #[cfg(feature = "git")]
            _ if alt_d || alt_l => _ = (key.kind == KeyEventKind::Press).then(|| self.toggle_diff(alt_l)),
            #[cfg(feature = "git")]
            _ if diff && hunk.is_some() => self.jump(hunk == Some(true)),
            #[cfg(feature = "git")]
            KeyCode::Up | KeyCode::PageUp if diff => self.diff_move(-1, key.code == KeyCode::PageUp),
            #[cfg(feature = "git")]
            KeyCode::Down | KeyCode::PageDown if diff => self.diff_move(1, key.code == KeyCode::PageDown),
            #[cfg(feature = "git")]
            KeyCode::Esc if diff => self.diff = self.diff.take().and_then(DiffView::back),
            // Ctrl-Left in the log or the diff goes back to the tree.
            #[cfg(feature = "git")]
            KeyCode::Left if diff && ctrl && !shift => (self.diff, self.focus) = (None, Focus::Tree),
            #[cfg(feature = "git")]
            KeyCode::Enter if diff => self.diff_enter(),
            // Tab and s/u take no modifier; S/U come as uppercase with Shift or none, or lowercase with Shift.
            #[cfg(feature = "git")]
            KeyCode::Tab if diff && key.modifiers == KeyModifiers::NONE && press => {
                _ = self.diff.as_mut().filter(|d| d.log.is_none()).map(|d| (d.mode, d.seen) = ((d.mode + 1) % 3, None));
            }
            #[cfg(feature = "git-write")]
            KeyCode::Char(c @ ('s' | 'u' | 'S' | 'U')) if diff && press => match key.modifiers {
                KeyModifiers::NONE => self.stage(c, false),
                KeyModifiers::SHIFT => self.stage(c.to_ascii_uppercase(), false),
                _ => {}
            },
            #[cfg(feature = "git")]
            _ if diff => {}
            #[cfg(feature = "git-write")]
            KeyCode::Char(c @ ('s' | 'u')) if key.modifiers == KeyModifiers::ALT => {
                _ = press.then(|| self.stage(c.to_ascii_uppercase(), true))
            }
            #[cfg(feature = "git-write")]
            _ if alt_c => self.open_commit(Some(false)),
            #[cfg(feature = "git")]
            KeyCode::Char('g') if key.modifiers == KeyModifiers::ALT => _ = press.then(|| self.toggle_pick()),
            KeyCode::Char('f') if ctrl && shift => self.open_psearch(),
            KeyCode::Char('/') if alt_only => self.open_psearch(),
            KeyCode::Char(c @ ('f' | 'g')) if ctrl => self.start_seek(c == 'f'),
            KeyCode::Char('l') if ctrl => {
                (self.bar, self.chord, self.replay, self.field_rect) = (Some(self.root_bar()), true, None, None)
            }
            KeyCode::Char('o') if ctrl => self.back(),
            KeyCode::Char('o') if alt_only => self.open_external(),
            KeyCode::Left if ctrl && !shift => self.focus_tree(),
            KeyCode::Right if ctrl && !shift => self.edit(),
            KeyCode::F(4) => self.copy_ref(),
            KeyCode::Char('k') if alt_only => self.copy_ref(),
            #[cfg(feature = "git")]
            KeyCode::F(7) => self.next_changed(),
            #[cfg(feature = "git")]
            KeyCode::Char('n') if alt_only => self.next_changed(),
            #[cfg(feature = "extras")]
            KeyCode::F(8) => self.follow(),
            #[cfg(feature = "extras")]
            KeyCode::Char('f') if alt_only => self.follow(),
            KeyCode::Char('r') if alt_only && self.focus == Focus::Tree => self.tree_key(KeyCode::F(2), false, false),
            KeyCode::Right if !press && self.focus == Focus::Tree && self.tree.root_selected => {}
            // Right renames a file and opens a folder, so Shift-Right renames a folder too.
            KeyCode::Right if key.modifiers == KeyModifiers::SHIFT && self.focus == Focus::Tree => {
                self.tree_key(KeyCode::F(2), false, false)
            }
            // Ctrl-Up too, as tmux in Omarchy takes Alt-Up.
            KeyCode::Up if (alt || key.modifiers == KeyModifiers::CONTROL) && self.focus == Focus::Tree => {
                self.up_root()
            }
            #[cfg(feature = "git")]
            _ if hunk.is_some() && self.focus == Focus::Edit && self.doc_shown() => self.jump(hunk == Some(true)),
            // Ctrl-D and Ctrl-Z change files in the tree, so only a press of exactly Ctrl (after the user keys) acts.
            // A repeat or another modifier, such as Ctrl-Shift-Z, does nothing there.
            KeyCode::Char('d' | 'z')
                if ctrl && self.focus == Focus::Tree && (key.modifiers != KeyModifiers::CONTROL || !press) => {}
            code if self.focus == Focus::Tree => self.tree_key(code, ctrl, alt_only),
            _ if self.doc_shown() => self.doc_key(key),
            _ => {}
        }
    }

    /// F1 or Esc closes the help (`key` also closes it on Alt-H). Up, Down, PgUp and PgDn scroll it, and the draw keeps the scroll in range.
    #[inline(never)]
    pub(super) fn help_key(&mut self, code: KeyCode) {
        let page = self.page() as isize;
        let delta = match code {
            KeyCode::F(1) | KeyCode::Esc => return self.help = None,
            KeyCode::Up => -1,
            KeyCode::Down => 1,
            KeyCode::PageUp => -page,
            KeyCode::PageDown => page,
            _ => return,
        };
        self.help = self.help.map(|top| top.saturating_add_signed(delta));
    }

    /// Drops spatially from the path bar straight onto the first item at the top of the tree.
    pub(super) fn drop_bar_to_tree_top(&mut self) {
        self.going.iter_mut().for_each(|g| g.2 = false);
        (self.bar, self.bar_drag, self.last_bar_click) = (None, None, None);
        self.focus = Focus::Tree;
        (self.tree.root_selected, self.tree.sel, self.tree.top) = (false, 0, 0);
        self.tree.forget_want();
        self.preview();
    }

    #[inline(never)]
    pub(super) fn bar_key(&mut self, code: KeyCode, ctrl: bool, alt: bool, shift: bool, repeat: bool) {
        let Some(bar) = &mut self.bar else { return };
        let before = bar.edits();
        match code {
            KeyCode::Esc => {
                self.going.iter_mut().for_each(|g| g.2 = false);
                return self.bar = None;
            }
            // Down drops spatially from the path bar straight onto the first item at the top of the tree.
            KeyCode::Down if !ctrl && !alt && !shift => return self.drop_bar_to_tree_top(),
            // Ctrl-Left leaves the path bar back into the tree where left; a second Ctrl-Left reveals the open file.
            KeyCode::Left if ctrl && !shift => {
                self.going.iter_mut().for_each(|g| g.2 = false);
                self.bar = None;
                self.focus = Focus::Tree;
                return;
            }
            // Ctrl-Right leaves the path bar straight into the edit pane.
            KeyCode::Right if ctrl && !shift => {
                self.going.iter_mut().for_each(|g| g.2 = false);
                self.bar = None;
                return self.edit();
            }
            // Right at the end accepts a dim completion hint; with no hint and no selection, a fresh Right (or
            // Shift-Right while Shift is still held) selects the whole path.
            KeyCode::Right if !ctrl && !alt && bar.selection().is_none() && bar.at_end() => {
                if !shift && !bar.hint.is_empty() {
                    _ = bar.accept_hint();
                } else if !repeat && bar.hint.is_empty() {
                    bar.select_all();
                } else {
                    return;
                }
            }
            KeyCode::Enter => return self.go(),
            KeyCode::Tab => bar.tab(&self.tree.root),
            // The notice names the last folder of the text, or the root, for example "frn path copied".
            KeyCode::Char('c') if ctrl && bar.selection().is_some() => return self.bar_copy(FieldKind::Path, false),
            KeyCode::Char('c') if ctrl && !bar.text().is_empty() => {
                let text = bar.text().to_string();
                return self.copy_full_path(text);
            }
            KeyCode::Char('x') if ctrl => return self.bar_copy(FieldKind::Path, true),
            _ if !bar.edit_key(code, ctrl, alt, shift) => return,
            _ => {}
        }
        bar.changed(&self.tree.root, code == KeyCode::Tab);
        if bar.edits() != before {
            self.going.iter_mut().for_each(|g| g.2 = false);
        }
    }

    /// Ctrl-F and Ctrl-G open their field on the open file. On a preview, editing starts first.
    pub(super) fn start_seek(&mut self, find: bool) {
        if self.focus == Focus::Tree || !self.doc_shown() {
            self.edit();
        }
        if self.opening.is_some() {
            return self.replay = Some(Replay::Seek(find));
        }
        let ready = self.focus == Focus::Edit && self.doc_shown() && self.prompt.is_none();
        let Some(doc) = self.doc.as_mut().filter(|_| ready) else { return };
        doc.follow = false;
        let from = doc.buf.selection().map_or(doc.buf.cur, |s| s.0);
        // A selection on one line is the first text of Ctrl-F, so Enter goes on to its next match. A long
        // selection is not, because the field draw counts its columns again for each cut character.
        let short = |(a, z): &(Pos, Pos)| find && a.line == z.line && z.col - a.col <= SEED;
        let text = doc.buf.selection().filter(short).map(|(a, z)| doc.buf.slice(a, z));
        let seeded = text.is_some();
        let seek = if find { Seek::Find { from, found: Matches::default(), at: 0 } } else { Seek::Line };
        (self.seek, self.field_rect) = (Some((seek, Bar::new(text.unwrap_or_default()))), None);
        if seeded {
            self.search();
        }
    }

    #[inline(never)]
    pub(super) fn seek_key(&mut self, code: KeyCode, ctrl: bool, alt: bool, shift: bool) {
        let Some((seek, bar)) = &mut self.seek else { return };
        match code {
            KeyCode::Esc => self.seek = None,
            KeyCode::Enter if matches!(seek, Seek::Line) => self.go_to_line(),
            KeyCode::Enter | KeyCode::Down | KeyCode::Up => {
                if let Seek::Find { found, at, .. } = seek
                    && !found.is_empty()
                {
                    let n = found.len();
                    *at = if code == KeyCode::Up { (*at + n - 1) % n } else { (*at + 1) % n };
                }
                self.show_match();
            }
            KeyCode::Char('c') if ctrl => self.bar_copy(FieldKind::Seek, false),
            KeyCode::Char('x') if ctrl => self.bar_copy(FieldKind::Seek, true),
            _ => {
                let before = bar.edits();
                if bar.edit_key(code, ctrl, alt, shift) && bar.edits() != before {
                    self.field_rect = None;
                    self.search();
                }
            }
        }
    }

    /// Finds the field text in the open file and selects the first match after the start place.
    #[inline(never)]
    pub(super) fn search(&mut self) {
        let (Some((Seek::Find { from, found, at }, bar)), Some(doc)) = (&mut self.seek, &self.doc) else { return };
        *found = Matches::default();
        *found = doc.buf.find(bar.text());
        let idx = found.partition_point_from(*from);
        *at = if idx < found.len() { idx } else { 0 };
        self.show_match();
    }

    /// Selects the shown match. With no match, the cursor goes back to the start place.
    pub(super) fn show_match(&mut self) {
        let (Some((Seek::Find { from, found, at }, bar)), Some(doc)) = (&self.seek, &mut self.doc) else { return };
        match found.get(*at) {
            Some(a) => {
                doc.buf.horizontal(a, false);
                doc.buf.horizontal(Pos::new(a.line, a.col + bar.len_chars()), true);
            }
            None => doc.buf.horizontal(*from, false),
        }
        self.reveal();
    }

    /// Enter in the Ctrl-G field: the cursor goes to the start of the line, or to the last line. A `line:column` goes
    /// to the start of the grapheme cluster at that column.
    pub(super) fn go_to_line(&mut self) {
        let Some((_, bar)) = &self.seek else { return };
        match (crate::buffer::place(bar.text().trim()), &mut self.doc) {
            (Some(at), Some(doc)) => {
                let at = doc.buf.snap(at);
                doc.buf.horizontal(at, false);
                self.seek = None;
                self.reveal();
            }
            _ => self.bad("type a line number"),
        }
    }

    /// Enter in the path bar. The path is read on a thread, so a share that does not answer leaves the keys free.
    /// A second Enter on the same path starts no second read, and takes back a drop of the move.
    #[inline(never)]
    pub(super) fn go(&mut self) {
        let Some(bar) = &self.bar else { return };
        // On Linux a name can end with a space.
        let text = bar.text().trim_start().to_string();
        if let Some(going) = self.going.as_mut().filter(|g| g.0 == text) {
            return going.2 = true;
        }
        (self.going, self.go_until) = (None, slow::deadline(slow::WAIT));
        self.go_path(text.clone(), &text, None);
    }

    /// Reads the path `path` of the bar text `text` on a thread. `at` is the place of a `path:line`.
    pub(super) fn go_path(&mut self, text: String, path: &str, at: Option<Pos>) {
        let (tx, rx) = slow::once();
        let path = pathbar::expand(path, &self.tree.root);
        slow::spawn(&path.clone(), move || {
            let got = match canon_start_target(&path) {
                Err(StartErr::Missing(e)) => match pathbar::resolve_ci_path(&path) {
                    Some(resolved) => canon_start_target(&resolved),
                    None => Err(StartErr::Missing(e)),
                },
                other => other,
            };
            tx.send(got);
        });
        match rx.recv_timeout(self.go_until.saturating_duration_since(Instant::now())) {
            Ok(got) => self.went(&text, got, true, at),
            Err(_) => {
                let msg = Some(("opening the path".into(), Tone::Named(0)));
                (self.going, self.msg) = (Some((text, rx, true, at)), msg)
            }
        }
    }

    /// The end of Enter in the path bar: a folder becomes the root. A file opens, and its folder becomes the root. Esc
    /// or a new text in the bar while the path was read drops the path, but an error still shows.
    #[inline(never)]
    pub(super) fn went(&mut self, text: &str, got: Result<GoFound, StartErr>, live: bool, at: Option<Pos>) {
        let live = live && self.bar.as_ref().is_some_and(|b| b.text().trim_start() == text);
        let (path, dir, pre) = match got {
            Ok(found) => found,
            // Only fall back to `path:line[:col]` when the literal path was absent (`StartErr::Missing`), NEVER after
            // a pinned-parent verification or other lookup failure (`StartErr::Failed`).
            Err(StartErr::Missing(_))
                if let Some((path, at)) =
                    pathbar::split_place(text.trim_end().trim_matches('"')).filter(|_| at.is_none()) =>
            {
                if live {
                    self.go_path(text.to_string(), path, Some(at));
                }
                return;
            }
            // The bar still shows the path, so the message holds only the error.
            Err(StartErr::Missing(e) | StartErr::Failed(e)) => {
                return self.bad_s(format!("cannot open the path: {e}"));
            }
        };
        if !live {
            return;
        }
        (self.bar, self.msg) = (None, None);
        let (root, file) = match path.parent() {
            Some(parent) if !dir => (parent.to_path_buf(), Some(path)),
            _ => (path, None),
        };
        let init = match pre.filter(|p| p.real == root) {
            Some(pin) => RootInit::Pinned(pin, true),
            None => RootInit::Rejected(true),
        };
        self.set_root_state(root, init);
        // A preview from the old root must not stay when the new root has no file selected.
        self.view = None;
        self.pending_view = None;
        self.preview_title_at = None;
        self.focus = Focus::Tree;
        // The file opens also while its folder loads. The tree selects it when its row comes.
        // A move to a folder keeps the open file in the edit pane, and the tree selects it when it is in the root.
        let doc = self.doc.as_ref().map(|d| d.path.clone()).filter(|d| d.starts_with(&self.tree.root));
        match (file, doc) {
            (Some(file), _) => self.ask_open(file, at.map(|at| (at, None)), None),
            (None, Some(doc)) => {
                let at = self.tree.rows.exact_index(&doc);
                match at {
                    Some(i) => self.tree.sel = i,
                    None => self.tree.reveal(&doc),
                }
            }
            (None, None) => self.preview(),
        }
    }

    #[inline(never)]
    pub(super) fn prompt_key(&mut self, key: KeyEvent) {
        let Some(prompt) = self.prompt.take() else { return };
        if key.kind != KeyEventKind::Press {
            self.prompt = Some(prompt);
            return;
        }
        if key.code == KeyCode::Esc && key.modifiers == KeyModifiers::NONE {
            self.prompt_seen_at = None;
            self.prompt_batch = false;
            return;
        }
        // Confirming keys (Enter/d/s) require a fresh Press with advertised modifiers after a frame displaying the
        // prompt has been flushed to the terminal, dwelt for `PROMPT_DWELL`, and in a later batch.
        let seen_at = self.prompt_seen_at;
        if self.prompt_batch || seen_at.is_none_or(|at| Instant::now().saturating_duration_since(at) < PROMPT_DWELL) {
            self.prompt = Some(prompt);
            return;
        }
        let plain = key.modifiers == KeyModifiers::NONE;
        let letter = plain || key.modifiers == KeyModifiers::SHIFT;
        self.prompt_seen_at = None;
        match (prompt, key.code) {
            (Prompt::Unsaved(then), KeyCode::Char('s' | 'S')) if letter => self.save(then, None),
            (Prompt::Unsaved(then), KeyCode::Char('d' | 'D')) if letter => self.then(then),
            (Prompt::Overwrite(then, real, seen), KeyCode::Char('s' | 'S')) if letter => {
                self.save(then, Some((real, seen)))
            }
            (Prompt::Overwrite(..), KeyCode::Char('d' | 'D')) if letter => {
                if let Some(doc) = &self.doc {
                    let (path, place) = (doc.path.clone(), (doc.buf.cur, Some((doc.top, doc.row))));
                    self.open(path, Some(place), None);
                }
            }
            (Prompt::LinkSave(then, prompt_doc, displayed_target, force), KeyCode::Char('s' | 'S')) if letter => {
                let Some(doc) = &mut self.doc else { return };
                if doc.path != prompt_doc {
                    return;
                }
                match doc.out_link.as_deref() {
                    Some(current) if current == displayed_target.as_path() => {
                        doc.link_confirmed = Some((prompt_doc, displayed_target));
                        self.save(then, force);
                    }
                    Some(current) => {
                        let new_target = current.to_path_buf();
                        let doc_path = doc.path.clone();
                        self.set_prompt(Prompt::LinkSave(then, doc_path, new_target, force));
                    }
                    None => self.save(then, force),
                }
            }
            (Prompt::Delete(path, id), KeyCode::Enter) if plain => match check(id, self.tree.listed(&path)) {
                Ok(id) => self.delete(path, id),
                Err(e) => self.trashed(&path, Err(e), None, None),
            },
            (prompt, _) => {
                self.prompt = Some(prompt);
                self.prompt_seen_at = seen_at;
            }
        }
    }

    /// Ctrl-V. No text on the system clipboard (an image or files) pastes nothing. frn's own last
    /// copy is used only when frn cannot read the system clipboard, and the status row says so.
    #[inline(never)]
    pub(super) fn paste_clip(&mut self) {
        let (text, note) = match clip::paste() {
            Clip::Text(text) => (text, None),
            // No text pastes nothing, so a selection stays and no undo step is made.
            Clip::NoText => return self.bad("the clipboard holds no text"),
            Clip::TooLarge => return self.paste_too_large(),
            Clip::Unreadable => (self.clip.clone(), Some("cannot read the system clipboard: pasted frn's own copy")),
            // A read that failed pastes nothing and says why.
            Clip::Failed(e) => return self.bad_s(format!("cannot read the clipboard: {e}")),
        };
        // An empty text pastes nothing, so a selection stays.
        if text.is_empty() {
            return self.bad("the clipboard holds no text");
        }
        if let Some(n) = note {
            self.bad(n);
        }
        self.paste(&text);
    }

    /// Puts `text` on frn's clip and the system clipboard, then shows `done`, or a note if the system clipboard is busy.
    /// Ctrl-C, the end of a mouse drag and a double click copy the selection, if there is one.
    pub(super) fn copy_selection(&mut self) {
        let doc = self.doc.as_ref();
        if let Some(text) = doc.and_then(|d| d.buf.selection().map(|(a, z)| d.buf.slice(a, z))) {
            self.copy(text, Some(("copied".into(), Tone::Copied(0))));
        }
    }

    /// F4: a source reference. In the tree, the path of the item from the root. In the edit pane, the path and the line
    /// of the cursor, or the first and last line of the selection. A path outside the root is the full path.
    pub(super) fn copy_ref(&mut self) {
        let (path, lines) = match &self.doc {
            Some(d) if self.focus == Focus::Edit && self.doc_shown() => {
                let (a, z) = d.buf.selection().unwrap_or((d.buf.cur, d.buf.cur));
                // A selection that ends at the start of a line does not hold that line.
                let z = z.line - usize::from(z.line > a.line && z.col == 0);
                (
                    d.path.clone(),
                    if z > a.line { format!(":{}-{}", a.line + 1, z + 1) } else { format!(":{}", a.line + 1) },
                )
            }
            _ if self.focus == Focus::Tree && self.tree.root_selected => (self.tree.root.clone(), String::new()),
            _ if self.focus == Focus::Tree => match self.tree.selected().filter(|r| !r.note) {
                Some(row) => (row.path(), String::new()),
                None => return,
            },
            _ => return,
        };
        let text = match path.strip_prefix(&self.tree.root) {
            Ok(rel) if rel.as_os_str().is_empty() => ".".into(),
            Ok(rel) => rel.to_string_lossy().into_owned(),
            Err(_) => pathbar::shown(&path),
        } + &lines;
        let done = (format!("{text} copied"), Tone::Copied(text.chars().count()));
        self.copy_path(text, done);
    }

    /// `path` from the tree root, or in full outside it, so a late error names the file that failed.
    pub(super) fn rel(&self, path: &Path) -> String {
        path.strip_prefix(&self.tree.root).map_or_else(|_| pathbar::shown(path), |p| p.to_string_lossy().into_owned())
    }

    pub(super) fn copy_full_path(&mut self, text: String) {
        let name = text.trim_end_matches('/').rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or(&text);
        let done = (format!("{name} path copied"), Tone::Copied(name.chars().count()));
        self.copy_path(text, done);
    }

    /// A path with a control, bidi, line-separator or invisible tag character could spoof or run commands in a shell,
    /// so frn does not copy it.
    #[inline(never)]
    pub(super) fn copy_path(&mut self, text: String, done: (String, Tone)) {
        if text.contains(crate::text::bad_char) {
            let reason = if text.contains(char::is_control) {
                "not copied: the path has a control character"
            } else {
                "not copied: the path has an unsafe formatting character"
            };
            return self.bad(reason);
        }
        self.copy(text, Some(done));
    }

    #[inline(never)]
    pub(super) fn copy(&mut self, text: String, done: Option<(String, Tone)>) {
        self.msg = match clip::copy(&text) {
            clip::CopyStatus::Ok => done,
            clip::CopyStatus::Busy => Some(("the system clipboard is busy: copied inside frn only".into(), Tone::Bad)),
            clip::CopyStatus::TooLarge(limit) => {
                Some((format!("copy too large for {limit}: copied inside frn only"), Tone::Bad))
            }
        };
        self.clip = text;
    }

    #[inline(never)]
    pub(super) fn sync_tree_target(&mut self, target: &Path) -> bool {
        self.tree.forget_want();
        if !self.tree.sync_dirty_for(target) {
            self.bad("folder is still refreshing; try again");
            return false;
        }
        true
    }

    /// True when Ctrl-V and Esc reach the tree: it has the focus, and no field, overlay, prompt or Alt-G list takes them.
    pub(crate) fn tree_has_keys(&self) -> bool {
        self.can_follow_name(self.opens) && !self.tree.picking()
    }

    /// The folder that Ctrl-V or a drop on `row` moves an item into: a folder, or the folder of a file. The root path
    /// row (no row) gives the root, and a note row gives none.
    pub(super) fn drop_dir(&self, row: Option<&tree::Row>) -> Option<PathBuf> {
        let Some(row) = row else { return Some(self.tree.root.clone()) };
        match row {
            _ if row.note => None,
            _ if row.dir => Some(row.path()),
            _ => Some(row.parent_dir()?.to_path_buf()),
        }
    }

    /// The item `path` as frn lists it once its folders read again, or none with a notice.
    #[inline(never)]
    pub(super) fn settled(&mut self, path: &Path, is_dir: bool) -> Option<Option<(Key, Key)>> {
        if !self.sync_tree_target(path) {
            return None;
        }
        let listed = self.tree.settled_item(path, is_dir);
        if listed.is_none() {
            self.bad("that item is gone");
        }
        listed
    }

    /// The path of the selected item and whether it is a folder. Only the keys that act on the item make the path.
    pub(super) fn selected_item(&self) -> Option<(PathBuf, bool)> {
        self.tree.selected().filter(|r| !r.note).map(|r| (r.path(), r.dir))
    }

    #[inline(never)]
    pub(super) fn tree_key(&mut self, code: KeyCode, ctrl: bool, alt: bool) {
        let page = self.page() as isize;
        // New, rename, trash and the filter stay in the full tree.
        let pick = self.tree.picking();
        match code {
            KeyCode::Char('n') if ctrl && !pick => {
                if self.tree.selected().is_some_and(|r| r.note) {
                    return;
                }
                let dir = self.tree.creation_folder().0;
                if !self.sync_tree_target(&dir) {
                    return;
                }
                let Some(key) = self.tree.creation_key(&dir) else {
                    self.bad("that folder is gone");
                    return;
                };
                return (self.naming, self.replay, self.field_rect) =
                    (Some((Naming::New(dir, key), Bar::new(String::new()))), None, None);
            }
            KeyCode::Left | KeyCode::Right if ctrl => return,
            KeyCode::Right | KeyCode::F(2) | KeyCode::Enter if self.tree.root_selected => {
                return (self.bar, self.replay, self.field_rect) = (Some(self.root_bar()), None, None);
            }
            // F2, or Right on a file: rename in place.
            KeyCode::F(2) | KeyCode::Right
                if code == KeyCode::F(2) || self.tree.selected().is_some_and(|r| !r.note && !r.dir) =>
            {
                let Some((path, is_dir)) = self.selected_item().filter(|_| !pick) else { return };
                let Some(listed) = self.settled(&path, is_dir) else { return };
                let name = crate::fsio::leaf_text(&path).into_owned();
                return (self.naming, self.replay, self.field_rect) =
                    (Some((Naming::Rename(path, listed), Bar::new(name))), None, None);
            }
            KeyCode::Delete if !pick => {
                let Some((path, is_dir)) = self.selected_item() else { return };
                let Some(listed) = self.settled(&path, is_dir) else { return };
                return self.set_prompt(Prompt::Delete(path, listed));
            }
            // Ctrl-X marks the item to move, or drops the mark on the marked item. Ctrl-V moves it into the selected
            // folder, beside the selected file, or into the root from the root path row.
            KeyCode::Char('x') if ctrl && !pick => {
                let Some((path, is_dir)) = self.selected_item() else { return };
                if self.cut.take_if(|c| c.0.as_os_str() == path.as_os_str()).is_none()
                    && let Some(listed) = self.settled(&path, is_dir)
                {
                    self.cut = Some((path, listed));
                }
                return;
            }
            KeyCode::Char('v') if ctrl && !pick => {
                let dir = match self.tree.root_selected {
                    true => self.drop_dir(None),
                    false => self.tree.selected().and_then(|r| self.drop_dir(Some(r))),
                };
                if let Some(dir) = dir
                    && let Some(cut) = self.cut.take()
                {
                    self.cut = self.move_into(cut, dir, None);
                }
                return;
            }
            KeyCode::Char('c') if ctrl => {
                let selected = self.selected_item();
                if let Some(path) =
                    selected.as_ref().map(|s| &s.0).or(self.tree.root_selected.then_some(&self.tree.root))
                {
                    match self.path_now(path) {
                        Some(path) => self.copy_full_path(pathbar::shown(&path)),
                        None => self.bad("not copied: frn cannot tell where the folder is now"),
                    }
                }
                return;
            }
            // Ctrl-Z takes back the last move or rename, and Ctrl-D duplicates a file.
            KeyCode::Char('z') if ctrl && !pick => return self.undo_move(),
            KeyCode::Char('d') if ctrl && !pick => return self.duplicate(),
            KeyCode::Char('h' | 'w') if ctrl && !self.tree.filter.is_empty() => self.tree.set_filter(String::new()),
            KeyCode::Char(_) if ctrl || alt || pick => return,
            KeyCode::Char(c) if !c.is_control() => {
                let mut query = self.tree.filter.clone();
                query.push(c);
                self.tree.set_filter(query);
            }
            // Esc after Alt-G shows all files again.
            KeyCode::Esc if pick => return self.toggle_pick(),
            KeyCode::Backspace | KeyCode::Esc if !self.tree.filter.is_empty() => {
                let mut query = String::new();
                if code == KeyCode::Backspace && !ctrl && !alt {
                    query.clone_from(&self.tree.filter);
                    query.pop();
                }
                self.tree.set_filter(query);
            }
            KeyCode::Esc if self.cut.is_some() => return self.cut = None,
            KeyCode::Up => self.tree.move_by(-1),
            KeyCode::Down => self.tree.move_by(1),
            KeyCode::PageUp => self.tree.move_by(-page),
            KeyCode::PageDown => self.tree.move_by(page),
            KeyCode::Home | KeyCode::End if !self.tree.rows.is_empty() => {
                self.tree.forget_want();
                self.tree.root_selected = false;
                self.tree.sel = if code == KeyCode::Home { 0 } else { self.tree.rows.len() - 1 };
            }
            KeyCode::Right => self.tree.right(),
            KeyCode::Left => self.tree.left(),
            KeyCode::Enter => match self.tree.selected().filter(|r| !r.note).map(|r| r.dir) {
                Some(true) => self.tree.toggle(self.tree.sel),
                Some(false) => self.open_selected_file(),
                None => {}
            },
            _ => return,
        }
        self.preview();
    }

    #[inline(never)]
    pub(super) fn doc_key(&mut self, key: KeyEvent) {
        let m = key.modifiers;
        if m.contains(KeyModifiers::SUPER) {
            return;
        }
        let (alt, shift) = (m.contains(KeyModifiers::ALT), m.contains(KeyModifiers::SHIFT));
        // AltGr sends Ctrl and Alt with the character it types.
        let ctrl = m.contains(KeyModifiers::CONTROL) && !alt;
        let (w, page) = (self.layout.w.max(1), self.layout.h.max(1) as isize);
        let Some(doc) = &mut self.doc else { return };
        doc.follow = false;
        let b = &mut doc.buf;
        match key.code {
            KeyCode::Char('z') if ctrl && shift => b.redo(),
            KeyCode::Char('z') if ctrl => b.undo(),
            KeyCode::Char('y') if ctrl => b.redo(),
            KeyCode::Char('a') if ctrl => b.select_all(),
            KeyCode::Char('c') if ctrl => return self.copy_selection(),
            KeyCode::Char('x') if ctrl => {
                let Some((a, z)) = b.selection() else { return };
                let text = b.slice(a, z);
                b.replace(a, z, "", Kind::Other);
                self.copy(text, None);
            }
            KeyCode::Char('h' | 'w') if ctrl => b.delete_word(false),
            KeyCode::Char(_) if ctrl => return,
            KeyCode::Char(c) => b.insert(c.encode_utf8(&mut [0; 4]), Kind::Type),
            KeyCode::Enter => {
                let start = b.selection().map_or(b.cur, |(a, _)| a);
                let indent =
                    b.lines[start.line].bytes().take(start.col).take_while(|&ch| ch == b' ' || ch == b'\t').count();
                if indent == 0 {
                    b.insert("\n", Kind::Other);
                } else {
                    let mut text = String::with_capacity(1 + indent);
                    text.push('\n');
                    text.push_str(crate::text::str_to(&b.lines[start.line], indent));
                    b.insert(&text, Kind::Other);
                }
            }
            KeyCode::Tab => b.insert(if b.tabs { "\t" } else { "    " }, Kind::Type),
            KeyCode::Backspace if ctrl || alt => b.delete_word(false),
            KeyCode::Backspace => b.delete(false),
            KeyCode::Delete if ctrl || alt => b.delete_word(true),
            KeyCode::Delete => b.delete(true),
            KeyCode::Left => {
                b.horizontal(if alt || (ctrl && shift) { b.word(b.cur, false) } else { b.left(b.cur) }, shift)
            }
            KeyCode::Right => {
                b.horizontal(if alt || (ctrl && shift) { b.word(b.cur, true) } else { b.right(b.cur) }, shift)
            }
            KeyCode::Up => b.vertical(-1, w, shift),
            KeyCode::Down => b.vertical(1, w, shift),
            KeyCode::PageUp => b.vertical(-page, w, shift),
            KeyCode::PageDown => b.vertical(page, w, shift),
            KeyCode::Home if ctrl => b.horizontal(Pos::default(), shift),
            KeyCode::End if ctrl => b.horizontal(b.end(), shift),
            KeyCode::Home => b.horizontal(b.home(), shift),
            KeyCode::End => b.horizontal(b.line_end(), shift),
            KeyCode::Esc => b.anchor = None,
            _ => return,
        }
        self.reveal();
    }

    /// Scrolls the open file by screen rows, keeping `SCROLLOFF` lines of context above and below the cursor.
    pub fn reveal(&mut self) {
        self.reveal_with(SCROLLOFF);
    }

    /// Scrolls only enough to bring the cursor row into view (used for exact `path:line` and `Ctrl-O` jumps).
    pub(super) fn reveal_exact(&mut self) {
        self.reveal_with(0);
    }

    pub(super) fn reveal_with(&mut self, margin: usize) {
        let (w, h) = (self.layout.w.max(1), self.layout.h.max(1));
        let Some(doc) = &mut self.doc else { return };
        let (wraps, lines, cur) = (&mut doc.buf.wraps, &doc.buf.lines, doc.buf.cur);
        let at = (cur.line, wraps.get(lines, cur.line, w).starts.partition_point(|&s| s <= cur.col) - 1);
        let m = margin.min(h.saturating_sub(1) / 3);
        let highest = if m == 0 { at } else { wraps.step(lines, at, -(m as isize), w) };
        let bottom = if m == 0 { at } else { wraps.step(lines, at, m as isize, w) };
        let lowest = wraps.step(lines, bottom, 1 - h as isize, w).min(highest);
        (doc.top, doc.row) = (doc.top, doc.row).clamp(lowest, highest);
    }

    pub(super) fn bar_copy(&mut self, kind: FieldKind, cut: bool) {
        let Some(bar) = self.bar_mut(kind) else { return };
        let Some(sel) = bar.selected_text().map(str::to_string) else { return };
        if matches!(kind, FieldKind::Path | FieldKind::Rename) && sel.contains(crate::text::bad_char) {
            return self.copy_path(sel, ("copied".into(), Tone::Copied(0)));
        }
        if cut {
            bar.delete_selection();
        }
        if cut && kind == FieldKind::Path {
            self.going.iter_mut().for_each(|g| g.2 = false);
            if let Some(bar) = self.bar.as_mut() {
                bar.changed(&self.tree.root, false);
            }
        }
        self.copy(sel, (!cut).then(|| ("copied".into(), Tone::Copied(0))));
        if cut && kind == FieldKind::Seek {
            self.field_rect = None;
            self.search();
        }
        if cut && kind == FieldKind::Search {
            self.field_rect = None;
            if let Some(ps) = &mut self.psearch {
                ps.clamp_query();
            }
            self.psearch_restart();
        }
    }

    #[inline(never)]
    pub(super) fn open_psearch(&mut self) {
        self.field_rect = None;
        self.psearch = Some(crate::search::ProjectSearch::new(self.search_pool.handle()));
    }

    #[inline(never)]
    pub(super) fn psearch_restart(&mut self) {
        let Some(ps) = &mut self.psearch else { return };
        let pin = self.root_pin.as_ref().map(|p| Arc::clone(&p.fd));
        ps.start(pin, self.root_gen, self.root_ver, self.root_rejected);
    }

    #[inline(never)]
    pub(super) fn psearch_key(&mut self, code: KeyCode, ctrl: bool, alt: bool, shift: bool) {
        let page = self.page().saturating_sub(2).max(1) as isize;
        let Some(ps) = &mut self.psearch else { return };
        match code {
            KeyCode::Esc => {
                self.psearch = None;
                self.field_rect = None;
            }
            KeyCode::Enter => {
                let Some(hit) = ps.hits.get(ps.sel) else { return };
                let (rel, line, col, ps_gen, ps_ver) =
                    (hit.rel().to_path_buf(), hit.line, hit.col, ps.root_gen, ps.root_ver);
                let pos = Pos::new(line.saturating_sub(1) as usize, col as usize);
                self.psearch = None;
                self.field_rect = None;
                self.ask_open_search(rel, pos, ps_gen, ps_ver);
            }
            KeyCode::Up => ps.move_by(-1),
            KeyCode::Down => ps.move_by(1),
            KeyCode::PageUp => ps.move_by(-page),
            KeyCode::PageDown => ps.move_by(page),
            KeyCode::Home if !ctrl && !alt && !shift && !ps.hits.is_empty() => ps.move_edge(false),
            KeyCode::End if !ctrl && !alt && !shift && !ps.hits.is_empty() => ps.move_edge(true),
            KeyCode::Char('f') if ctrl && shift => ps.bar.select_all(),
            KeyCode::Char('/') if alt => ps.bar.select_all(),
            KeyCode::Char('c') if ctrl => self.bar_copy(FieldKind::Search, false),
            KeyCode::Char('x') if ctrl => self.bar_copy(FieldKind::Search, true),
            _ => {
                let before = ps.bar.edits();
                let prev_hash = crate::fsio::digest(ps.bar.text().as_bytes());
                if ps.bar.edit_key(code, ctrl, alt, shift) && ps.bar.edits() != before {
                    ps.clamp_query();
                    self.field_rect = None;
                    if crate::fsio::digest(ps.bar.text().as_bytes()) != prev_hash {
                        self.psearch_restart();
                    }
                }
            }
        }
    }

    pub(super) fn bar_mut(&mut self, kind: FieldKind) -> Option<&mut Bar> {
        match kind {
            FieldKind::Path => self.bar.as_mut(),
            FieldKind::Rename | FieldKind::New => self.naming.as_mut().map(|(_, b)| b),
            FieldKind::Seek => self.seek.as_mut().map(|(_, b)| b),
            FieldKind::Search => self.psearch.as_mut().map(|s| &mut s.bar),
            #[cfg(feature = "git-write")]
            FieldKind::Commit => self.commit.as_mut().filter(|c| c.step <= 2).map(|c| &mut c.field),
            #[cfg(not(feature = "git-write"))]
            FieldKind::Commit => None,
        }
    }
}

#[inline(never)]
fn norm_eol(text: &str, to: char) -> std::borrow::Cow<'_, str> {
    let b = text.as_bytes();
    if crate::simd::find_byte(b, b'\r').is_none() && (to == '\n' || crate::simd::find_byte(b, b'\n').is_none()) {
        return text.into();
    }
    let mut out = String::with_capacity(b.len());
    let (mut start, mut i) = (0, 0);
    while i < b.len() {
        if b[i] == b'\r' || b[i] == b'\n' {
            out.push_str(crate::text::str_span(text, start, i));
            out.push(to);
            if b[i] == b'\r' && b.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
            start = i + 1;
        }
        i += 1;
    }
    out.push_str(crate::text::str_from(text, start));
    out.into()
}
