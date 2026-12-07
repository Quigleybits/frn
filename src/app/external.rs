use super::*;

#[cfg(feature = "desktop")]
mod imp {
    use super::*;

    #[cfg(test)]
    pub static EXTERNAL_OPENED: std::sync::Mutex<Vec<(PathBuf, &str, &[&str])>> = std::sync::Mutex::new(Vec::new());

    fn ends_with_ascii_ci(bytes: &[u8], suffix: &[u8]) -> bool {
        bytes.len() >= suffix.len() && bytes[bytes.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
    }

    /// True for `.desktop` and `.directory` entries (including literal dotfile basenames and non-UTF-8 stems), which
    /// must not be launched via `Alt-O` / `xdg-open`.
    pub(super) fn is_desktop_entry(path: &Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let Some(name) = path.file_name().map(OsStrExt::as_bytes) else { return false };
        ends_with_ascii_ci(name, b".desktop") || ends_with_ascii_ci(name, b".directory")
    }

    /// Validated external-opener target holding the pinned `O_PATH` descriptor across `spawn()` so the inode stays alive
    /// and `pre_exec` can re-verify `(dev, ino)` with `RESOLVE_NO_SYMLINKS` right before `execve`.
    ///
    /// Note on the Linux OS boundary: external openers (`xdg-open`, `omacut`, `omarchy-launch-tui`) take pathname CLI
    /// arguments after `execve`, so the child resolves the pathname itself after exec; frn pins the object and confirms
    /// that the canonical path contains no symlinks and matches `(dev, ino)` immediately before `execve`.
    pub(crate) struct VerifiedTarget {
        pub _pin: fs::File,
        pub _boundary_pin: Arc<fs::File>,
        pub path: PathBuf,
        pub dev: u64,
        pub ino: u64,
        pub boundary_path: PathBuf,
        pub boundary_id: Id,
    }

    /// Opens `c_path` with `O_PATH | O_CLOEXEC` and `RESOLVE_NO_SYMLINKS`, returning its `(st_dev, st_ino)`.
    /// Uses only async-signal-safe syscalls (`openat2`, `fstat`, `close`), so it is safe inside `CommandExt::pre_exec`.
    unsafe fn stat_no_symlinks(c_path: &std::ffi::CStr) -> Result<(u64, u64), libc::c_int> {
        // SAFETY: Caller ensures `c_path` is a valid NUL-terminated C string; all buffers are stack-allocated.
        unsafe {
            let mut how: libc::open_how = std::mem::zeroed();
            how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
            how.resolve = libc::RESOLVE_NO_SYMLINKS;
            let fd = libc::syscall(libc::SYS_openat2, libc::AT_FDCWD, c_path.as_ptr(), &how, size_of_val(&how));
            if fd < 0 {
                return Err(libc::ESTALE);
            }
            let mut st: libc::stat = std::mem::zeroed();
            let ok = libc::fstat(fd as libc::c_int, &raw mut st) == 0;
            libc::close(fd as libc::c_int);
            if !ok {
                return Err(libc::ESTALE);
            }
            Ok((st.st_dev, st.st_ino))
        }
    }

    /// Validates an external-opener target before spawning and returns its pinned `VerifiedTarget`:
    /// Verifies an external-launch target (`Alt-O` / image / media open) using unified `beneath()` against `boundary`,
    /// refusing replaced boundaries, targets outside the pinned folder, `.desktop`/`.directory` entries on raw
    /// bytes of both original and resolved names, and unsafe characters.
    #[inline(never)]
    pub(crate) fn check_external_target(abs: &Path, boundary: Option<&RootPin>) -> io::Result<VerifiedTarget> {
        use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
        if is_desktop_entry(abs) {
            return Err(crate::fsio::other("refusing to launch desktop entry"));
        }
        let Some(root) = boundary else {
            return Err(crate::fsio::other("cannot verify folder boundary"));
        };
        let opath = open_at(libc::AT_FDCWD, abs, libc::O_PATH)?;
        let meta = opath.metadata()?;
        if !(meta.is_file() || meta.is_dir()) {
            return Err(crate::fsio::other("not a regular file or folder"));
        }
        let dest = match beneath(root, &opath) {
            Beneath::Inside(dest) => dest,
            Beneath::Outside(dest) => {
                return Err(crate::fsio::other_s(format!(
                    "symlink points outside folder to {}",
                    crate::text::clean(&pathbar::shown(&dest))
                )));
            }
            Beneath::Replaced => return Err(crate::fsio::other("folder boundary changed before launch")),
            Beneath::Unchecked(e) => return Err(crate::fsio::other_s(format!("cannot verify folder boundary: {e}"))),
        };
        if is_desktop_entry(&dest) {
            return Err(crate::fsio::other("refusing to launch desktop entry"));
        }
        if pathbar::shown(&dest).contains(crate::text::bad_char) {
            return Err(crate::fsio::other("target path has an unsafe character"));
        }
        let (dev, ino) = (meta.dev(), meta.ino());
        let c_dest = std::ffi::CString::new(dest.as_os_str().as_bytes())
            .map_err(|_| crate::fsio::other("target path has an unsafe character"))?;
        // SAFETY: `c_dest` is a live NUL-terminated C string.
        match unsafe { stat_no_symlinks(&c_dest) } {
            Ok((d, i)) if d == dev && i == ino => {}
            _ => return Err(crate::fsio::other("target changed before launch")),
        }
        Ok(VerifiedTarget {
            _pin: opath,
            _boundary_pin: Arc::clone(&root.fd),
            path: dest,
            dev,
            ino,
            boundary_path: root.real.clone(),
            boundary_id: root.id,
        })
    }

    /// Builds the hardened `Command` for launching an external opener: neutral CWD `/`, all `LD_*` stripped, and
    /// an async-signal-safe `pre_exec` re-check via `openat2(RESOLVE_NO_SYMLINKS)` + `fstat` on both boundary and target
    /// immediately before `execve`.
    pub(crate) fn external_command(
        target: &VerifiedTarget,
        (program, args): (&'static str, &'static [&'static str]),
    ) -> io::Result<crate::spawn::Command> {
        use crate::spawn::{Command, Stdio};
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(target.path.as_os_str().as_bytes())
            .map_err(|_| io::Error::other("target path has an unsafe character"))?;
        let c_boundary = std::ffi::CString::new(target.boundary_path.as_os_str().as_bytes())
            .map_err(|_| io::Error::other("cannot verify folder boundary"))?;
        let (dev, ino, boundary_id) = (target.dev, target.ino, target.boundary_id);
        let mut cmd = Command::new(program);
        let arg = if target.path.is_absolute() { target.path.clone() } else { Path::new(".").join(&target.path) };
        cmd.args(args)
            .arg(arg)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        crate::clip::strip_ld_env(&mut cmd);
        crate::input::child_mask(&mut cmd);
        // SAFETY: Runs after `fork` and before `execve` with async-signal-safe syscalls only (`openat2`, `fstat`, `close`),
        // using `c_boundary` and `c_path` pre-allocated before `fork`.
        unsafe {
            cmd.pre_exec(move || {
                if stat_no_symlinks(&c_boundary).ok() != Some(boundary_id) {
                    return Err(io::Error::from_raw_os_error(libc::ESTALE));
                }
                match stat_no_symlinks(&c_path) {
                    Ok((d, i)) if d == dev && i == ino => Ok(()),
                    _ => Err(io::Error::from_raw_os_error(libc::ESTALE)),
                }
            });
        }
        Ok(cmd)
    }

    struct TrackedChild {
        child: crate::spawn::Child,
        pidfd: Option<Arc<std::os::fd::OwnedFd>>,
    }

    struct ReaperState {
        kids: Vec<TrackedChild>,
        reserved: usize,
    }

    /// RAII reservation of one slot in `ExternalReaper` so concurrent launches cannot exceed the child cap.
    pub(crate) struct ReaperSlot<'a> {
        reaper: &'a ExternalReaper,
        committed: bool,
    }

    impl ReaperSlot<'_> {
        pub(crate) fn commit(mut self, child: crate::spawn::Child) {
            let pidfd = open_pidfd(child.id()).map(Arc::new);
            {
                let mut state = self.reaper.inner.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                state.reserved = state.reserved.saturating_sub(1);
                state.kids.push(TrackedChild { child, pidfd });
                self.committed = true;
            }
            self.reaper.inner.wake();
        }
    }

    impl Drop for ReaperSlot<'_> {
        fn drop(&mut self) {
            if !self.committed {
                let mut state = self.reaper.inner.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                state.reserved = state.reserved.saturating_sub(1);
            }
        }
    }

    struct ReaperInner {
        state: std::sync::Mutex<ReaperState>,
        wake_fd: std::os::fd::OwnedFd,
        shutdown: std::sync::atomic::AtomicBool,
        #[cfg(test)]
        polls: AtomicUsize,
    }

    impl ReaperInner {
        fn wake(&self) {
            use std::os::fd::AsRawFd;
            let one: u64 = 1;
            // SAFETY: `wake_fd` is a valid non-blocking eventfd owned by `self` and `one` is an 8-byte stack integer.
            let _ = unsafe { libc::write(self.wake_fd.as_raw_fd(), (&raw const one).cast(), size_of_val(&one)) };
        }

        fn drain_wake(&self) {
            use std::os::fd::AsRawFd;
            let mut val: u64 = 0;
            // SAFETY: `wake_fd` is a valid non-blocking eventfd owned by `self` and `val` is an 8-byte stack buffer.
            let _ = unsafe { libc::read(self.wake_fd.as_raw_fd(), (&raw mut val).cast(), size_of_val(&val)) };
        }
    }

    fn open_pidfd(pid: u32) -> Option<std::os::fd::OwnedFd> {
        use std::os::fd::FromRawFd;
        // SAFETY: `pidfd_open` takes integer arguments and creates a close-on-exec pidfd on Linux 5.3+.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0 as libc::c_uint) };
        if fd < 0 {
            None
        } else {
            // SAFETY: `fd` is a newly created descriptor owned exclusively here.
            Some(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) })
        }
    }

    /// Bounded single-thread event-driven reaper for externally launched children (`pidfd_open` + `poll` + `eventfd`,
    /// zero polling wakeups/sec while external apps live).
    pub(crate) struct ExternalReaper {
        inner: Arc<ReaperInner>,
    }

    impl Drop for ExternalReaper {
        fn drop(&mut self) {
            self.inner.shutdown.store(true, Ordering::Release);
            self.inner.wake();
        }
    }

    impl ExternalReaper {
        /// Retain a child unless `try_wait()` confirms it exited or `ECHILD` reports it is already gone.
        pub(crate) fn keep_wait_result(res: &io::Result<Option<crate::spawn::ExitStatus>>) -> bool {
            match res {
                Ok(Some(_)) => false,
                Err(e) if e.raw_os_error() == Some(libc::ECHILD) => false,
                Ok(None) | Err(_) => true,
            }
        }

        pub(crate) fn start() -> io::Result<Arc<Self>> {
            use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
            // SAFETY: `eventfd` takes integer flags only.
            let efd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
            if efd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `efd` is a newly created eventfd owned exclusively here.
            let wake_fd = unsafe { OwnedFd::from_raw_fd(efd) };
            let inner = Arc::new(ReaperInner {
                state: std::sync::Mutex::new(ReaperState { kids: Vec::new(), reserved: 0 }),
                wake_fd,
                shutdown: std::sync::atomic::AtomicBool::new(false),
                #[cfg(test)]
                polls: AtomicUsize::new(0),
            });
            let bg = Arc::clone(&inner);
            crate::input::spawn(move || {
                let mut poll_fds: Vec<libc::pollfd> = Vec::new();
                let mut held: Vec<Arc<OwnedFd>> = Vec::new();
                let wake_raw = bg.wake_fd.as_raw_fd();
                loop {
                    bg.drain_wake();
                    if bg.shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    let exited = poll_fds.get(1..).is_some_and(|s| s.iter().any(|p| p.revents != 0));
                    poll_fds.clear();
                    held.clear();
                    poll_fds.push(libc::pollfd { fd: wake_raw, events: libc::POLLIN, revents: 0 });
                    let mut fallback_poll = false;
                    let (done, stalled) = {
                        let mut state = bg.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        let before = state.kids.len();
                        state.kids.retain_mut(|t| Self::keep_wait_result(&t.child.try_wait()));
                        // If a pidfd signaled readable yet no child could be reaped (e.g. ptrace-stopped zombie or
                        // persistent non-ECHILD `try_wait` error), back off on `wake_fd` alone for 100 ms so the
                        // reaper cannot spin at 100% CPU while keeping the slot charged.
                        let stalled = exited && state.kids.len() == before && !state.kids.is_empty();
                        if !stalled {
                            for t in &state.kids {
                                if let Some(ref pfd) = t.pidfd {
                                    held.push(Arc::clone(pfd));
                                    poll_fds.push(libc::pollfd {
                                        fd: pfd.as_raw_fd(),
                                        events: libc::POLLIN,
                                        revents: 0,
                                    });
                                } else {
                                    fallback_poll = true;
                                }
                            }
                        }
                        (bg.shutdown.load(Ordering::Acquire) && state.kids.is_empty(), stalled)
                    };
                    if done {
                        break;
                    }
                    #[cfg(test)]
                    bg.polls.fetch_add(1, Ordering::Relaxed);
                    let timeout = if fallback_poll || stalled { 100 } else { -1 };
                    // SAFETY: `wake_raw` lives in `bg` and every pidfd in `poll_fds` is kept open by `held`.
                    let _ = unsafe { libc::poll(poll_fds.as_mut_ptr(), poll_fds.len() as libc::nfds_t, timeout) };
                }
            })?;
            Ok(Arc::new(Self { inner }))
        }

        pub(crate) fn reserve(&self, cap: usize) -> Option<ReaperSlot<'_>> {
            let mut state = self.inner.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.kids.retain_mut(|t| Self::keep_wait_result(&t.child.try_wait()));
            if state.kids.len() + state.reserved >= cap {
                return None;
            }
            state.reserved += 1;
            Some(ReaperSlot { reaper: self, committed: false })
        }

        #[cfg(test)]
        pub(crate) fn live_count(&self) -> usize {
            let state = self.inner.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.kids.len() + state.reserved
        }

        #[cfg(test)]
        pub(crate) fn poll_count(&self) -> usize {
            self.inner.polls.load(Ordering::Relaxed)
        }

        #[cfg(test)]
        pub(crate) fn push_with_fd_for_test(&self, child: crate::spawn::Child, fd: std::os::fd::OwnedFd) {
            {
                let mut state = self.inner.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                state.kids.push(TrackedChild { child, pidfd: Some(Arc::new(fd)) });
            }
            self.inner.wake();
        }
    }

    /// Starts `opener`, or `xdg-open` when no `PATH` folder has `opener`. An opener that is installed but cannot start
    /// gives its error, and `xdg-open` does not run. Gives the child and the program that ran.
    pub(crate) fn spawn_opener(
        opener: (&'static str, &'static [&'static str]),
        command: &dyn Fn((&'static str, &'static [&'static str])) -> io::Result<crate::spawn::Command>,
    ) -> io::Result<(crate::spawn::Child, &'static str)> {
        match command(opener)?.spawn_found()? {
            Some(child) => Ok((child, opener.0)),
            None if opener.0 != "xdg-open" => Ok((command(("xdg-open", &[]))?.spawn()?, "xdg-open")),
            None => Err(io::Error::from_raw_os_error(libc::ENOENT)),
        }
    }

    /// Opens `target` with `program`, and with `xdg-open` when `program` is not installed. Holds `target._pin` alive
    /// across `spawn()` so the verified inode cannot be recycled before `pre_exec` re-checks it. Gives the program that ran.
    pub(super) fn launch_external(
        target: &VerifiedTarget,
        (program, args): (&'static str, &'static [&'static str]),
    ) -> io::Result<&'static str> {
        #[cfg(test)]
        {
            EXTERNAL_OPENED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((
                target.path.clone(),
                program,
                args,
            ));
            Ok(program)
        }
        #[cfg(not(test))]
        {
            const MAX_EXTERNAL_CHILDREN: usize = 64;
            static REAPER: std::sync::Mutex<Option<Arc<ExternalReaper>>> = std::sync::Mutex::new(None);
            let reaper = {
                let mut guard = REAPER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(r) = guard.as_ref() {
                    Arc::clone(r)
                } else {
                    let started = ExternalReaper::start()?;
                    *guard = Some(Arc::clone(&started));
                    started
                }
            };
            let Some(slot) = reaper.reserve(MAX_EXTERNAL_CHILDREN) else {
                return Err(io::Error::other("too many external programs running"));
            };
            let (child, ran) = spawn_opener((program, args), &|opener| external_command(target, opener))?;
            slot.commit(child);
            Ok(ran)
        }
    }
} // mod imp

#[cfg(all(test, feature = "desktop"))]
pub(crate) use imp::{EXTERNAL_OPENED, ExternalReaper, check_external_target, external_command, spawn_opener};

impl App {
    /// Alt-O: opens the active file or selected tree item with the system external opener.
    #[cfg(feature = "desktop")]
    pub(super) fn open_external(&mut self) {
        let (target, base, boundary) = match &self.doc {
            Some(d) if self.focus == Focus::Edit && self.doc_shown() => {
                (d.path.clone(), d.boundary_root.clone(), d.boundary_pin.clone())
            }
            _ if self.focus == Focus::Tree && self.tree.root_selected => {
                (self.tree.root.clone(), self.tree.root.clone(), self.root_pin.clone())
            }
            _ if self.focus == Focus::Tree => match self.tree.selected().filter(|r| !r.note) {
                Some(row) => (row.path(), self.tree.root.clone(), self.root_pin.clone()),
                None => return,
            },
            _ => return,
        };
        self.open_external_in(target, base, boundary, ("xdg-open", &[]));
    }

    #[cfg(not(feature = "desktop"))]
    pub(super) fn open_external(&mut self) {
        self.bad("external opener unavailable in this build");
    }

    #[cfg(feature = "desktop")]
    pub(super) fn open_external_path(&mut self, target: PathBuf, opener: (&'static str, &'static [&'static str])) {
        let root = self.tree.root.clone();
        let boundary = self.root_pin.clone();
        self.open_external_in(target, root, boundary, opener);
    }

    #[cfg(feature = "desktop")]
    #[inline(never)]
    pub(super) fn open_external_in(
        &mut self,
        target: PathBuf,
        base: PathBuf,
        boundary: Option<RootPin>,
        opener: (&'static str, &'static [&'static str]),
    ) {
        let shown = pathbar::shown(&target);
        if shown.contains(crate::text::bad_char) {
            return self.bad("not opened: the path has an unsafe character");
        }
        let abs = if target.is_absolute() { target.clone() } else { base.join(&target) };
        if imp::is_desktop_entry(&abs) {
            return self.bad("not opened: desktop entries are not launched externally");
        }
        let name = abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| shown);
        self.act(
            &abs.clone(),
            Lost::None,
            Box::new(move || {
                let got = imp::check_external_target(&abs, boundary.as_ref())
                    .and_then(|dest| imp::launch_external(&dest, opener));
                Box::new(move |app: &mut App| {
                    app.msg = Some(match got {
                        Ok("omacut") => (format!("{name} opened in Omacut"), Tone::Named(name.chars().count())),
                        Ok("omarchy-launch-tui") => {
                            (format!("{name} opened in mpv"), Tone::Named(name.chars().count()))
                        }
                        Ok(_) => (format!("{name} opened"), Tone::Named(name.chars().count())),
                        Err(e) => (format!("cannot open {name}: {e}"), Tone::Bad),
                    });
                })
            }),
        );
    }

    #[cfg(feature = "desktop")]
    pub(super) fn enter_opener(&self, path: &Path) -> Option<(&'static str, &'static [&'static str])> {
        let content = &self.view.as_ref().filter(|v| v.path == path)?.content;
        let image = matches!(content, Content::Image(_)) && preview::is_image_ext(path);
        let Content::Media(kind, _) = content else { return image.then_some(("xdg-open", &[])) };
        // `omarchy-launch-tui` runs `exec... -e "$1" "${@:2}"`, so mpv receives `--` before the path;
        // `omacut` reads `arguments()[1]` directly into `QFileInfo` (no option parser), so it must not receive `--`.
        Some(if *kind == "audio" {
            ("omarchy-launch-tui", &["mpv", "--no-video", "--no-config", "--sub-auto=no", "--audio-file-auto=no", "--"])
        } else {
            ("omacut", &[])
        })
    }

    pub(super) fn open_selected_file(&mut self) {
        self.settle_pending_view();
        #[cfg(feature = "desktop")]
        if let Some(path) = self.tree.selected().filter(|r| !r.dir && !r.note).map(|r| r.path())
            && let Some(opener) = self.enter_opener(&path)
        {
            if !self.tree.filter.is_empty() {
                self.tree.reveal(&path);
            }
            return self.open_external_path(path, opener);
        }
        let filtered = !self.tree.filter.is_empty();
        match self.tree.selected().filter(|r| !r.dir && !r.note).map(|r| r.path()) {
            _ if !filtered && !self.tree.picking() => self.edit(),
            Some(path) if self.doc.as_ref().is_some_and(|d| d.path == path) => {
                if filtered {
                    self.tree.reveal(&path);
                }
                (self.focus, self.view, self.pending_view, self.preview_title_at, self.opening, self.replay) =
                    (Focus::Edit, None, None, None, None, None);
                self.opens += 1;
            }
            Some(path) if filtered => self.ask_open(path, None, None),
            Some(path) => self.ask(Then::Pick(path)),
            None => {}
        }
    }
}
