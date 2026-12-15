use super::*;

/// Reads preview metadata and up to `PREVIEW_BYTES` through a single pinned `O_PATH` handle, validating containment
/// via kernel `beneath()` against `root` and failing closed when `root` is absent.
pub(super) fn preview_read(path: &Path, root: Option<&RootPin>, old: Option<PreviewStamp>) -> Loaded {
    use std::os::unix::fs::MetadataExt;
    let Some(root) = root else {
        return Some(((None, None, 0), Content::Note("cannot verify folder location".into())));
    };
    let loaded = preview::load_in_meta(path, Some(root), PREVIEW_BYTES, |m, out| {
        old.as_ref().is_some_and(|(st, o, links)| *st == stamp_of(m) && o.as_deref() == out && *links == m.nlink())
    })?;
    let links = loaded.0.as_ref().map_or(0, MetadataExt::nlink);
    let now = (loaded.0.as_ref().and_then(stamp_of), loaded.1, links);
    Some((now, loaded.2))
}

impl View {
    pub(super) fn from_loaded(path: PathBuf, scroll: usize, stamp: PreviewStamp, content: Content) -> Self {
        let scroll = scroll.min(content.line_count().saturating_sub(1));
        let syntax = Syntax::new(&path);
        Self { content, syntax, path, scroll, row: 0, wraps: Wraps::default(), stamp, job: None }
    }

    #[inline(never)]
    pub(super) fn loading(path: PathBuf, scroll: usize, job: Option<OneRx<Loaded>>) -> Self {
        let (content, syntax) = (Content::Note("loading".into()), Syntax::new(&path));
        Self { content, syntax, path, scroll, row: 0, wraps: Wraps::default(), stamp: (None, None, 0), job }
    }

    /// Spawns a cancellable navigation preview read; stale queued reads exit before touching disk if `gen_counter` advanced.
    fn spawn_nav(path: PathBuf, root: Option<RootPin>, gen_counter: &Arc<AtomicU64>) -> OneRx<Loaded> {
        let gen_id = gen_counter.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let counter = Arc::clone(gen_counter);
        let (tx, rx) = slow::once();
        let key = path.clone();
        slow::spawn(&key, move || {
            if counter.load(Ordering::Relaxed) != gen_id {
                return;
            }
            tx.send(preview_read(&path, root.as_ref(), None));
        });
        rx
    }

    /// Reads the file on a thread, unless a read runs. With `old`, the thread reads only when the stamp is new.
    pub(super) fn load(&mut self, root: Option<RootPin>, old: Option<PreviewStamp>) {
        if self.job.is_some() {
            return;
        }
        let (tx, rx) = slow::once();
        let path = self.path.clone();
        slow::spawn(&self.path, move || {
            tx.send(preview_read(&path, root.as_ref(), old));
        });
        self.job = Some(rx);
    }

    /// Takes the read if it ends within `wait`. Returns true when the content changed.
    pub(super) fn take(&mut self, wait: Duration) -> bool {
        let Some(got) = self.job.as_ref().map(|rx| rx.recv_timeout(wait)) else { return false };
        if matches!(got, Err(RecvTimeoutError::Timeout)) {
            return false;
        }
        self.job = None;
        let Ok(Some((stamp, content))) = got else {
            if got.is_err() {
                *self = View::loading(std::mem::take(&mut self.path), self.scroll, None);
                return true;
            }
            return false;
        };
        self.scroll = self.scroll.min(content.line_count() - 1);
        (self.stamp, self.content, self.row, self.wraps) = (stamp, content, 0, Wraps::default());
        self.syntax = Syntax::new(&self.path);
        true
    }

    /// The size of the file at the read, so a draw makes no file call.
    pub fn size(&self) -> Option<u64> {
        self.stamp.0.filter(|_| self.stamp.1.is_none()).map(|s| s.1)
    }
}

impl App {
    /// The live preview: shows the selected file at once. A folder keeps the last file. The open file shows its edits.
    pub(super) fn preview(&mut self) {
        if self.defer_preview {
            self.preview_pending = true;
            return;
        }
        self.preview_pending = false;
        self.preview_in(self.preview_wait());
    }

    pub(super) fn preview_wait(&self) -> Duration {
        if self.tree.filter.is_empty() { PREVIEW_WAIT } else { Duration::ZERO }
    }

    /// Defers preview reads across a queued input burst so scrolling skips intermediate files without blocking disk I/O.
    pub fn set_defer_preview(&mut self, defer: bool) {
        self.defer_preview = defer;
        if !defer {
            self.prompt_batch = false;
            self.flush_preview();
        }
    }

    /// Ends the deferral of the preview after a batch of keys, and keeps a queued preview for `flush_preview`, which
    /// the main loop runs after job control. Also closes the current input batch for prompt confirmation.
    pub fn stop_deferring_preview(&mut self) {
        self.defer_preview = false;
        self.prompt_batch = false;
    }

    /// Starts a queued preview. Gives true when one was queued.
    pub fn flush_preview(&mut self) -> bool {
        let queued = std::mem::take(&mut self.preview_pending);
        if queued {
            self.preview_in(self.preview_wait());
        }
        queued
    }

    /// Queues a preview, as a key in a batch does, for a test.
    #[cfg(all(test, feature = "watch"))]
    pub fn queue_preview(&mut self) {
        self.preview_pending = true;
    }

    /// True while a preview is queued.
    #[cfg(all(test, feature = "watch"))]
    pub fn preview_queued(&self) -> bool {
        self.preview_pending
    }

    /// For a test: whether a preview read waits off screen, and whether the shown view waits for its read.
    #[cfg(all(test, feature = "desktop"))]
    pub fn preview_reads(&self) -> (bool, bool) {
        (self.pending_view.is_some(), self.view.as_ref().is_some_and(|v| v.job.is_some()))
    }

    /// Waits briefly for the read of the preview before actions that inspect preview content (Enter/F8): an off-screen
    /// pending read or the read of the shown view, in one shared `slow::WAIT`. Gives true while it still loads, and
    /// then starts the read again if none runs, so a later Enter finds it.
    #[cfg(any(feature = "desktop", feature = "extras"))]
    pub(super) fn settle_pending_view(&mut self) -> bool {
        if std::mem::take(&mut self.preview_pending) {
            self.preview_in(Duration::ZERO);
        }
        if let Some(pending) = self.pending_view.take() {
            self.view = Some(View::loading(pending.path, 0, Some(pending.rx)));
        }
        let Some(view) = self.view.as_mut() else { return false };
        view.take(slow::WAIT);
        if view.job.is_some() || self.again.0.as_ref() == Some(&view.path) {
            return true;
        }
        let loading = matches!(&view.content, Content::Note(n) if n == "loading");
        if loading {
            view.load(self.root_pin.clone(), None);
        }
        loading
    }

    /// True when the current window title should be synced via OSC 0 immediately rather than waiting for scroll settle.
    pub fn title_due(&self) -> bool {
        self.doc_shown() || self.preview_title_at.is_none()
    }

    /// Remaining wait until a debounced preview OSC 0 title should fire, if armed.
    pub fn title_wait(&self, now: Instant) -> Option<Duration> {
        (!self.doc_shown()).then_some(self.preview_title_at).flatten().map(|t| t.saturating_duration_since(now))
    }

    /// Fires a settled preview OSC 0 title update once the user stops scrolling past files.
    pub fn flush_title(&mut self, now: Instant) -> bool {
        if self.doc_shown() {
            self.preview_title_at = None;
            return false;
        }
        self.preview_title_at.take_if(|t| *t <= now).is_some()
    }

    #[cfg(test)]
    pub(crate) fn preview_in_test(&mut self, wait: Duration) {
        self.preview_in(wait);
    }

    #[inline(never)]
    pub(super) fn preview_in(&mut self, wait: Duration) {
        self.preview_pending = false;
        if self.tree.root_selected || (!self.tree.filter.is_empty() && self.tree.rows.is_empty()) {
            (self.view, self.pending_view, self.preview_title_at) = (None, None, None);
            self.view_gen.fetch_add(1, Ordering::Relaxed);
        }
        let Some(row) = self.tree.selected().filter(|r| !r.dir && !r.note) else { return };
        let path = row.path();
        if self.doc.as_ref().is_some_and(|d| d.path == path) {
            self.view = None;
            self.pending_view = None;
            self.preview_title_at = None;
            self.view_gen.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if self.view.as_ref().is_some_and(|v| v.path == path) {
            self.pending_view = None;
            self.view_gen.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if self.pending_view.as_ref().is_some_and(|p| p.path == path) {
            return;
        }
        let started = Instant::now();
        let rx = View::spawn_nav(path.clone(), self.root_pin.clone(), &self.view_gen);
        match rx.recv_timeout(wait) {
            Ok(Some((stamp, content))) => {
                self.view = Some(View::from_loaded(path, 0, stamp, content));
                self.pending_view = None;
                self.preview_title_at = Some(crate::slow::deadline(TITLE_DEBOUNCE));
            }
            Ok(None) | Err(RecvTimeoutError::Disconnected) => {
                self.view = Some(View::loading(path, 0, None));
                self.pending_view = None;
            }
            Err(RecvTimeoutError::Timeout) => {
                if started.elapsed() >= LOADING_DELAY || (self.view.is_none() && self.doc.is_none()) {
                    self.view = Some(View::loading(path, 0, Some(rx)));
                    self.pending_view = None;
                } else {
                    self.pending_view = Some(PendingView { path, rx, started });
                }
                self.preview_title_at = Some(crate::slow::deadline(TITLE_DEBOUNCE));
            }
        }
    }

    /// The wheel scrolls the edit pane by screen rows, also inside a long line.
    #[cfg(feature = "extras")]
    pub(super) fn scroll_text(&mut self, delta: isize) {
        self.flush_preview();
        if let Some(pending) = self.pending_view.take() {
            match pending.rx.try_recv() {
                Ok(Some((stamp, content))) => {
                    self.view = Some(View::from_loaded(pending.path, 0, stamp, content));
                }
                Ok(None) | Err(TryRecvError::Disconnected) => {}
                Err(TryRecvError::Empty) => self.pending_view = Some(pending),
            }
        }
        let (w, shown) = (self.layout.w.max(1), self.doc_shown());
        match (&mut self.doc, &mut self.view) {
            (Some(d), _) if shown => {
                (d.top, d.row) = d.buf.wraps.step(&d.buf.lines, (d.top, d.row), delta, w);
                d.follow = false;
            }
            (_, Some(View { content: Content::Text { lines, .. }, scroll, row, wraps, .. })) => {
                (*scroll, *row) = wraps.step(lines, (*scroll, *row), delta, w);
            }
            _ => {}
        }
    }
}
