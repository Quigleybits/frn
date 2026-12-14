use super::*;

#[cfg(not(feature = "extras"))]
impl App {
    pub fn mouse(&mut self, _m: MouseEvent) {}
}

#[cfg(feature = "extras")]
impl App {
    /// The text place under a mouse position in the edit pane. Reuses the cached `Wraps` columns instead of re-scanning
    /// the line on every drag event.
    pub(super) fn pos_at(&mut self, x: u16, y: u16) -> Option<Pos> {
        let l = &self.layout;
        let row = usize::from(y.checked_sub(l.y)?);
        let target = l.rows.get(row).copied();
        let fallback = l.rows.last().copied();
        let (lx, lw) = (l.x, l.w.max(1));
        let doc = self.doc.as_mut()?;
        // A row below the text is the end of the last row that shows, with its last letter, not the end of its line
        let Some((line, start, end, last)) = target else {
            let (line, _, end, _) = fallback?;
            return Some(doc.buf.clamp(Pos::new(line, end)));
        };
        if line >= doc.buf.lines.len() {
            return None;
        }
        let rows = doc.buf.wraps.get(&doc.buf.lines, line, lw);
        // An edit since the last draw can make the line shorter than the row.
        let (start, end) = (start.min(rows.chars), end.min(rows.chars));
        let end = if last { end } else { rows.cluster_start(end.saturating_sub(1).max(start)) };
        let col = rows.col_at(start, end, usize::from(x.saturating_sub(lx)));
        Some(doc.buf.clamp(Pos::new(line, col)))
    }

    pub fn mouse(&mut self, m: MouseEvent) {
        let tree_w = self.tree_w();
        // Moving the pointer is not a choice, so only a press, a drag or the wheel drops a waiting Ctrl-N step.
        if !matches!(m.kind, MouseEventKind::Moved) {
            self.cancel_pending();
        }
        // Any new press ends a text drag or a tree move, so its release copies or moves nothing. The wheel moves the
        // rows under a tree move, so it ends the move too.
        match m.kind {
            MouseEventKind::Down(_) => {
                (self.select_drag, self.bar_drag, self.chord, self.tree_drag) = (false, None, false, None);
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => self.tree_drag = None,
            _ => {}
        }
        if self.prompt.is_some() {
            return;
        }
        if let Some(top) = self.help {
            // A click on the tree leaves the help, and then picks its row, so the file shows.
            if !(matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) && m.column < tree_w && m.row > 0) {
                return self.help_mouse(m, top, tree_w);
            }
            (self.help, self.help_sel, self.last_click) = (None, None, None);
        }
        if let Some(kind) = self.bar_drag {
            match m.kind {
                MouseEventKind::Drag(MouseButton::Left) => {
                    if let Some(r) = self.field_rect_for(kind) {
                        self.bar_pointer(kind, r, m.column, true);
                    }
                    return;
                }
                MouseEventKind::Up(MouseButton::Left) => return (self.drag, self.bar_drag) = (false, None),
                _ => {}
            }
        }
        if self.psearch.is_some() {
            match m.kind {
                MouseEventKind::ScrollDown | MouseEventKind::ScrollUp if m.column > tree_w => {
                    if let Some(ps) = &mut self.psearch {
                        ps.move_by(if m.kind == MouseEventKind::ScrollDown { 3 } else { -3 });
                    }
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some(rect) = self.field_rect_for(FieldKind::Search).filter(|r| r.contains(m.column, m.row)) {
                        self.bar_pointer(FieldKind::Search, rect, m.column, false);
                    } else if m.column > tree_w && m.row >= 3 && m.row < self.size.1.saturating_sub(1) {
                        if let Some(ps) = &mut self.psearch {
                            let idx = ps.top + usize::from(m.row - 3);
                            if idx < ps.hits.len() {
                                ps.sel = idx;
                            }
                        }
                    } else {
                        self.last_bar_click = None;
                    }
                }
                _ => {}
            }
            return;
        }
        #[cfg(feature = "git-write")]
        if self.commit.is_some() {
            if m.kind == MouseEventKind::Down(MouseButton::Left) {
                match self.field_rect_for(FieldKind::Commit).filter(|r| r.contains(m.column, m.row)) {
                    Some(rect) => self.bar_pointer(FieldKind::Commit, rect, m.column, false),
                    None => self.last_bar_click = None,
                }
            }
            return;
        }
        #[cfg(feature = "git-write")]
        {
            let wheel = matches!(m.kind, MouseEventKind::ScrollDown | MouseEventKind::ScrollUp) && m.column > tree_w;
            if let Some(b) = self.push.as_mut().filter(|_| wheel) {
                return b.top = if m.kind == MouseEventKind::ScrollUp { b.top.saturating_sub(3) } else { b.top + 3 };
            }
        }
        #[cfg(feature = "git")]
        if self.diff.is_some() {
            if matches!(m.kind, MouseEventKind::ScrollDown | MouseEventKind::ScrollUp) && m.column > tree_w {
                self.diff_move(if m.kind == MouseEventKind::ScrollDown { 3 } else { -3 }, false);
            }
            return;
        }
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let path = self.field_rect_for(FieldKind::Path).unwrap();
                if self.bar.is_some() || m.row == 0 {
                    if path.contains(m.column, m.row) {
                        if self.bar.is_none() {
                            (self.naming, self.seek, self.bar, self.replay, self.field_rect) =
                                (None, None, Some(self.root_bar()), None, None);
                        }
                        return self.bar_pointer(FieldKind::Path, path, m.column, false);
                    }
                    self.going.iter_mut().for_each(|g| g.2 = false);
                    (self.bar, self.naming, self.seek, self.field_rect, self.last_bar_click) =
                        (None, None, None, None, None);
                    if m.row == 0 || m.column >= tree_w {
                        return;
                    }
                }
                let kind = self
                    .naming
                    .as_ref()
                    .map(|(n, _)| if matches!(n, Naming::Rename(..)) { FieldKind::Rename } else { FieldKind::New })
                    .or(self.seek.is_some().then_some(FieldKind::Seek));
                if let Some(rect) = kind.and_then(|k| self.field_rect_for(k)).filter(|r| r.contains(m.column, m.row)) {
                    return self.bar_pointer(rect.kind, rect, m.column, false);
                }
                (self.naming, self.seek, self.field_rect, self.last_bar_click) = (None, None, None, None);
                if m.column == tree_w {
                    self.drag = true;
                } else if m.column > tree_w {
                    self.click_text(m.column, m.row);
                } else if usize::from(m.row) <= self.tree_h() {
                    self.click_tree(self.tree.top + usize::from(m.row - 1), m.row);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.tree_drag.is_some() => {
                self.drag_tree(m.column, m.row, tree_w)
            }
            MouseEventKind::Drag(MouseButton::Left) if self.drag => {
                self.tree_width = clamp_tree(self.size.0, m.column);
                self.tree_width_custom = true;
            }
            MouseEventKind::Drag(MouseButton::Left) if self.select_drag => {
                if let Some(p) = self.pos_at(m.column, m.row)
                    && let Some(doc) = &mut self.doc
                {
                    doc.buf.move_to(p, true);
                }
            }
            // Releasing the button copies a drag or a double-clicked word, clears the highlight and shows the notice
            // for one second.
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(d) = self.tree_drag.take() {
                    self.drop_tree(d, m.column, m.row, tree_w);
                }
                if let Some(Replay::Click(.., up)) = &mut self.replay {
                    *up = true;
                }
                if self.select_drag && self.doc.as_ref().is_some_and(|d| d.buf.selection().is_some()) {
                    self.copy_selection();
                    self.msg_until = Some(crate::slow::deadline(Duration::from_millis(1000)));
                    if let Some(doc) = &mut self.doc {
                        doc.buf.anchor = None;
                    }
                }
                (self.drag, self.select_drag) = (false, false);
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let delta = if m.kind == MouseEventKind::ScrollDown { 1 } else { -1 };
                if m.column < tree_w || ((self.bar.is_some() || self.tree.root_selected) && m.row == 0) {
                    if self.bar.is_some() {
                        if delta > 0 {
                            self.drop_bar_to_tree_top();
                        }
                    } else if self.naming.is_none() && self.seek.is_none() {
                        self.focus = Focus::Tree;
                        self.tree.move_by(delta);
                        self.preview();
                    }
                } else {
                    self.scroll_text(delta * 3);
                }
            }
            _ => {}
        }
    }

    pub(super) fn field_rect_for(&self, kind: FieldKind) -> Option<FieldRect> {
        if kind == FieldKind::Path {
            let vw = (crate::ui::VERSION.len() as u16).min(self.size.0);
            return Some(FieldRect { kind, y: 0, x: 0, max_x: self.size.0.saturating_sub(vw + 1) });
        }
        if let Some(r) = self.field_rect.filter(|r| r.kind == kind) {
            return Some(r);
        }
        let tw = self.tree_w();
        match kind {
            #[cfg(feature = "git-write")]
            FieldKind::Commit => (self.commit.as_ref().is_some_and(|c| c.step <= 2) && self.size.1 >= 4).then(|| {
                FieldRect { kind, y: self.size.1 - 2, x: tw.saturating_add(1).min(self.size.0), max_x: self.size.0 }
            }),
            #[cfg(not(feature = "git-write"))]
            FieldKind::Commit => None,
            FieldKind::Rename => {
                let Some((Naming::Rename(path, _), _)) = &self.naming else { return None };
                let idx = self.tree.rows.exact_index(path)?;
                let off = idx.checked_sub(self.tree.top).filter(|&o| o < self.tree_h())?;
                Some(FieldRect {
                    kind,
                    y: 1 + off as u16,
                    x: (self.tree.rows.shape(idx).0 * 2 + 2).min(usize::from(tw)) as u16,
                    max_x: tw,
                })
            }
            FieldKind::New => matches!(self.naming, Some((Naming::New(..), _))).then(|| FieldRect {
                kind,
                y: 1 + self.tree_h() as u16,
                x: 5u16.min(tw),
                max_x: tw,
            }),
            FieldKind::Seek => crate::ui::seek_rect(self),
            FieldKind::Search => self.psearch.is_some().then(|| FieldRect {
                kind,
                y: 1,
                x: tw.saturating_add(9).min(self.size.0),
                max_x: self.size.0,
            }),
            FieldKind::Path => unreachable!(),
        }
    }

    pub(super) fn bar_pointer(&mut self, kind: FieldKind, rect: FieldRect, col_x: u16, drag: bool) {
        let width = usize::from(rect.max_x.saturating_sub(rect.x));
        if width == 0 {
            return;
        }
        let count = if drag {
            self.last_bar_click = None;
            0
        } else {
            let n = match self.last_bar_click {
                Some((t, k, cx, n)) if k == kind && t.elapsed() < DOUBLE_CLICK && col_x.abs_diff(cx) <= 1 => n % 3 + 1,
                _ => 1,
            };
            self.last_bar_click = Some((Instant::now(), kind, col_x, n));
            n
        };
        let term_w = self.size.0;
        let Some(bar) = self.bar_mut(kind) else { return self.bar_drag = None };
        let col = bar.hit(width, col_x, rect.x, rect.max_x, term_w, drag);
        match count {
            0 => {
                bar.move_to(col, true);
                bar.sync_scroll(width);
            }
            1 => {
                bar.move_to(col, false);
                bar.sync_scroll(width);
                self.bar_drag = Some(kind);
            }
            2 if kind != FieldKind::Path => {
                let (a, b) = bar.word_at(col);
                bar.set_selection(a, b);
            }
            _ => bar.select_all(),
        }
        if kind == FieldKind::Path
            && let Some(bar) = self.bar.as_mut()
        {
            bar.changed(&self.tree.root, false);
        }
    }

    /// In the help, the wheel scrolls, and a drag selects text that its release copies, as in the edit pane.
    pub(super) fn help_mouse(&mut self, m: MouseEvent, top: usize, tree_w: u16) {
        let at = (top + usize::from(m.row.saturating_sub(1)), usize::from(m.column.saturating_sub(tree_w + 1)));
        match m.kind {
            MouseEventKind::ScrollDown if m.column > tree_w => self.help = Some(top + 3),
            MouseEventKind::ScrollUp if m.column > tree_w => self.help = Some(top.saturating_sub(3)),
            MouseEventKind::Down(MouseButton::Left) if m.column > tree_w && m.row > 0 => self.help_sel = Some([at, at]),
            MouseEventKind::Drag(MouseButton::Left) => self.help_sel.iter_mut().for_each(|s| s[1] = at),
            MouseEventKind::Up(MouseButton::Left) => {
                let width = usize::from(self.size.0.saturating_sub(tree_w + 1));
                let text = self
                    .help_sel
                    .take()
                    .map(|sel| crate::ui::help_copy(&mut self.help_cache, width, sel, &self.keymap))
                    .unwrap_or_default();
                if !text.is_empty() {
                    self.copy(text, Some(("copied".into(), Tone::Copied(0))));
                    self.msg_until = Some(crate::slow::deadline(Duration::from_millis(1000)));
                }
            }
            _ => {}
        }
    }

    /// A click in the edit pane starts editing and puts the cursor there. A double click selects a word.
    pub(super) fn click_text(&mut self, x: u16, y: u16) {
        if !self.doc_shown() {
            self.edit();
            // The place of the click is on the preview rows, which the next draw replaces.
            if self.opening.is_some() {
                return self.replay = Some(Replay::Click(x, y, std::mem::take(&mut self.layout), false));
            }
        }
        if !self.doc_shown() {
            return;
        }
        if self.pending_view.take().is_some() {
            self.view_gen.fetch_add(1, Ordering::Relaxed);
            self.preview_title_at = None;
        }
        self.focus = Focus::Edit;
        let Some(p) = self.pos_at(x, y) else { return };
        let double = self.last_text_click.is_some_and(|(t, q)| q == p && t.elapsed() < DOUBLE_CLICK);
        self.last_text_click = Some((Instant::now(), p));
        let Some(doc) = &mut self.doc else { return };
        doc.follow = false;
        if double {
            let (a, b) = doc.buf.word_at(p);
            doc.buf.move_to(a, false);
            doc.buf.move_to(b, true);
        } else {
            doc.buf.horizontal(p, false);
        }
        self.select_drag = true;
    }

    /// A press on tree row `i`, at screen row `y`. A folder opens or closes on the release, so the rows under a drag
    /// that starts on it stay where they are.
    pub(super) fn click_tree(&mut self, i: usize, y: u16) {
        self.focus = Focus::Tree;
        let Some(row) = self.tree.rows.get(i) else { return };
        if row.note {
            self.tree.root_selected = false;
            self.tree.forget_want();
            self.tree.sel = i;
            return;
        }
        let double = self.last_click.as_ref().is_some_and(|(t, p)| row.path_eq(p) && t.elapsed() < DOUBLE_CLICK);
        let (src, listed) = (row.path(), row.ident().map(|i| (i.parent, i.key)));
        self.last_click = Some((Instant::now(), src.clone()));
        let (dir, open) = (row.dir, self.tree.rows.shape(i).1);
        self.tree.root_selected = false;
        self.tree.forget_want();
        self.tree.sel = i;
        let toggle = dir && (self.tree.filter.is_empty() || !open);
        if !toggle {
            self.preview();
            if double && !dir {
                return self.open_selected_file();
            }
        }
        self.tree_drag = Some(TreeDrag { src, listed, at: (y, true), toggle, active: false, dst: None, dst_key: None });
    }

    /// The folder that a drag of `src` targets with the pointer at `x`, `y`: the folder under the pointer (the root on
    /// the path row, the folder of a file), or none outside the tree, on a note, on the item or in its own folder.
    fn drag_target(&self, src: &Path, x: u16, y: u16, tree_w: u16) -> Option<PathBuf> {
        let dst = match y {
            _ if x >= tree_w => None,
            0 => self.drop_dir(None),
            y if usize::from(y) <= self.tree_h() => {
                self.tree.rows.get(self.tree.top + usize::from(y) - 1).and_then(|r| self.drop_dir(Some(r)))
            }
            _ => None,
        }?;
        let is = |b: Option<&Path>| b.is_some_and(|b| dst.as_os_str() == b.as_os_str());
        (!is(Some(src)) && !is(src.parent())).then_some(dst)
    }

    /// A drag from a tree row becomes a move on the first other row, with the target under the pointer.
    pub(super) fn drag_tree(&mut self, x: u16, y: u16, tree_w: u16) {
        let at = (y, x < tree_w);
        let Some(d) = self.tree_drag.as_ref().filter(|d| if d.active { d.at != at } else { d.at.0 != y }) else {
            return;
        };
        if self.tree.picking() {
            return;
        }
        let dst = self.drag_target(&d.src, x, y, tree_w);
        // The folder that shows now: a release moves only into it, not into one that took its name since.
        let dst_key = dst.as_deref().and_then(|dir| self.tree.folder_key(dir));
        // A press that became a drag is not the first half of a double click.
        self.last_click = None;
        if let Some(d) = &mut self.tree_drag {
            (d.active, d.at, d.dst, d.dst_key) = (true, at, dst, dst_key);
        }
    }

    /// The release at `x`, `y` of a press on a tree row. A click on the row opens or closes its folder. A drag moves the
    /// item only when the release is on the target that the screen shows, so a release anywhere else moves nothing.
    fn drop_tree(&mut self, d: TreeDrag, x: u16, y: u16, tree_w: u16) {
        if d.active {
            let hit = self.drag_target(&d.src, x, y, tree_w);
            if let Some(dir) = d.dst.filter(|dst| hit.is_some_and(|h| h.as_os_str() == dst.as_os_str())) {
                _ = self.move_into((d.src, d.listed), dir, Some(d.dst_key));
            }
        // A listing that came after the press can move the row, so the folder is found again by its path.
        } else if d.toggle
            && d.at == (y, x < tree_w)
            && let Some(i) = self.tree.rows.exact_index(&d.src)
        {
            self.tree.toggle(i);
        }
    }
}
