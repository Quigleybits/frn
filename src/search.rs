//! Contained, streaming project-wide text search beneath the verified opened root folder.
//! Resolves every candidate relative to the pinned root fd via `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS |
//! RESOLVE_NO_XDEV)` with `O_PATH` before verifying `fstat` and reopening via `/proc/self/fd`, bounds workers to at most
//! one active thread per `App`, reuses a single 64 KiB read buffer, and cancels on `Esc` without blocking the UI.
use crate::buffer::{Fail, find_ci_bytes};
use crate::fsio::openat2_raw;
use crate::pathbar::Bar;
use crate::simd::find_byte;
use std::ffi::{CStr, OsStr};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

pub const MAX_MATCHES: usize = 2_000;
pub const MAX_DEPTH: usize = 64;
pub const MAX_FILE_BYTES: u64 = crate::preview::MAX_BYTES;
pub const BIN_SNIFF_BYTES: usize = 8 * 1024;
pub const CHUNK_BYTES: usize = 64 * 1024;
pub const MAX_SNIPPET_BYTES: usize = 256;
pub const MAX_QUERY_BYTES: usize = 1024;
const BATCH_SIZE: usize = 32;
const BATCH_INTERVAL: Duration = Duration::from_millis(15);

pub(crate) const RESOLVE_CONTAINED: u64 = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;

#[derive(Clone, Debug, PartialEq, Eq)]
struct HitPath {
    display: String,
    /// Only needed if UTF-8 replacement, tab expansion or sanitization changed the bytes.
    native: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// All matches from a file share its path.
    path: Arc<HitPath>,
    /// 1-based line number.
    pub line: u32,
    /// 0-based Unicode scalar column of the match start on that line.
    pub col: u32,
    /// Sanitized, bounded preview snippet of the matching line.
    pub snippet: String,
    /// Byte offset of the matched text within `snippet`.
    pub match_start: u16,
    /// Byte length of the matched text within `snippet`.
    pub match_len: u16,
}

impl Hit {
    /// Exact native bytes for opening the file, even when two names display the same way.
    pub fn rel(&self) -> &Path {
        self.path.native.as_deref().unwrap_or_else(|| Path::new(&self.path.display))
    }

    pub fn display_path(&self) -> &str {
        &self.path.display
    }
}

#[derive(Default)]
struct Inbox {
    hits: Vec<Hit>,
    skipped_large: u32,
    partial: bool,
    unreadable: bool,
    capped: bool,
    done: bool,
}

struct Shared {
    cancel: Arc<AtomicBool>,
    inbox: Mutex<Inbox>,
}

impl Shared {
    fn new() -> Self {
        Self { cancel: Arc::new(AtomicBool::new(false)), inbox: Mutex::new(Inbox::default()) }
    }
}

struct Job {
    root_pin: Arc<fs::File>,
    needle: Vec<u8>,
    out: Arc<Shared>,
}

#[derive(Default)]
struct PoolState {
    alive: bool,
    pending: Option<Job>,
    active_cancel: Option<Arc<AtomicBool>>,
    #[cfg(test)]
    active_workers: usize,
    #[cfg(test)]
    max_workers: usize,
    #[cfg(test)]
    ignore_dtype: bool,
    #[cfg(test)]
    fail_readdir_once: bool,
}

/// Per-`App` bounded search worker pool (at most 1 active worker thread across rapid edits and reopen cycles).
pub struct SearchPool {
    inner: Arc<Mutex<PoolState>>,
}

#[derive(Clone)]
pub struct SearchHandle {
    inner: Arc<Mutex<PoolState>>,
}

impl SearchPool {
    pub fn new() -> Self {
        Self { inner: Arc::new(Mutex::new(PoolState::default())) }
    }

    pub fn handle(&self) -> SearchHandle {
        SearchHandle { inner: Arc::clone(&self.inner) }
    }

    pub fn cancel(&self) {
        cancel_pool(&self.inner);
    }

    #[cfg(test)]
    pub fn worker_alive(&self) -> bool {
        let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.alive || g.active_workers > 0
    }

    #[cfg(test)]
    pub fn max_workers_seen(&self) -> usize {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).max_workers
    }

    #[cfg(test)]
    pub fn set_test_hooks(&self, ignore_dtype: bool, fail_readdir_once: bool) {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.ignore_dtype = ignore_dtype;
        g.fail_readdir_once = fail_readdir_once;
    }
}

impl Drop for SearchPool {
    fn drop(&mut self) {
        // Cancel any running/queued worker on `App` drop; never call `LocalKey::with` or join here.
        self.cancel();
    }
}

fn cancel_pool(inner: &Mutex<PoolState>) {
    let mut g = inner.lock().unwrap_or_else(PoisonError::into_inner);
    g.pending = None;
    if let Some(c) = g.active_cancel.as_ref() {
        c.store(true, Ordering::Relaxed);
    }
}

impl SearchHandle {
    pub fn cancel(&self) {
        cancel_pool(&self.inner);
    }

    #[inline(never)]
    fn submit(&self, job: Job) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(c) = g.active_cancel.as_ref() {
            c.store(true, Ordering::Relaxed);
        }
        g.pending = Some(job);
        if g.alive {
            return true;
        }
        g.alive = true;
        #[cfg(test)]
        {
            g.active_workers += 1;
            g.max_workers = g.max_workers.max(g.active_workers);
        }
        drop(g);
        let pool = Arc::clone(&self.inner);
        if crate::input::spawn(move || worker_loop(pool)).is_ok() {
            true
        } else {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            g.alive = false;
            g.pending = None;
            #[cfg(test)]
            {
                g.active_workers = g.active_workers.saturating_sub(1);
            }
            false
        }
    }
}

pub struct ProjectSearch {
    pub bar: Bar,
    pub hits: Vec<Hit>,
    pub sel: usize,
    pub top: usize,
    pub running: bool,
    pub capped: bool,
    pub query_capped: bool,
    pub skipped_large: u32,
    pub partial: bool,
    pub unreadable: bool,
    pub waiting: bool,
    pub root_gen: u64,
    pub root_ver: u64,
    pool: SearchHandle,
    shared: Option<Arc<Shared>>,
}

impl Drop for ProjectSearch {
    fn drop(&mut self) {
        self.cancel_worker();
    }
}

impl ProjectSearch {
    pub fn new(pool: SearchHandle) -> Self {
        Self {
            bar: Bar::new(String::new()),
            hits: Vec::new(),
            sel: 0,
            top: 0,
            running: false,
            capped: false,
            query_capped: false,
            skipped_large: 0,
            partial: false,
            unreadable: false,
            waiting: false,
            root_gen: 0,
            root_ver: 0,
            pool,
            shared: None,
        }
    }

    pub fn cancel_worker(&mut self) {
        if let Some(s) = self.shared.take() {
            s.cancel.store(true, Ordering::Relaxed);
        }
        self.pool.cancel();
        self.running = false;
    }

    /// Cancels active work and clears hits when the app's root boundary changes or is rejected.
    #[inline(never)]
    pub fn invalidate(&mut self, rejected: bool) {
        self.cancel_worker();
        self.hits.clear();
        (self.sel, self.top, self.capped, self.skipped_large, self.partial) = (0, 0, false, 0, false);
        (self.root_gen, self.root_ver, self.unreadable, self.waiting) =
            (0, 0, rejected, !rejected && !self.bar.text().is_empty());
    }

    pub fn clamp_query(&mut self) -> bool {
        let clamped = self.bar.truncate_bytes(MAX_QUERY_BYTES);
        self.query_capped = clamped;
        clamped
    }

    #[inline(never)]
    pub fn start(&mut self, root_pin: Option<Arc<fs::File>>, root_gen: u64, root_ver: u64, rejected: bool) {
        self.cancel_worker();
        self.hits.clear();
        (self.sel, self.top, self.capped, self.skipped_large, self.partial, self.unreadable, self.waiting) =
            (0, 0, false, 0, false, false, false);
        (self.root_gen, self.root_ver) = (root_gen, root_ver);
        if self.bar.truncate_bytes(MAX_QUERY_BYTES) {
            self.query_capped = true;
        }
        let query = self.bar.text();
        if query.is_empty() {
            return;
        }
        let Some(root_pin) = root_pin.filter(|_| !rejected) else {
            (self.unreadable, self.waiting) = (rejected, !rejected);
            return;
        };
        let needle = query.to_ascii_lowercase().into_bytes();
        let shared = Arc::new(Shared::new());
        let job = Job { root_pin, needle, out: Arc::clone(&shared) };
        if self.pool.submit(job) {
            self.shared = Some(shared);
            self.running = true;
        } else {
            self.partial = true;
        }
    }

    #[inline(never)]
    pub fn poll(&mut self) -> bool {
        let Some(shared) = self.shared.as_ref() else { return false };
        let mut g = shared.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        let mut changed = !g.hits.is_empty();
        if changed {
            let room = MAX_MATCHES.saturating_sub(self.hits.len());
            if g.hits.len() > room {
                g.hits.truncate(room);
            }
            self.hits.append(&mut g.hits);
        }
        if (g.skipped_large, g.partial, g.unreadable, g.capped)
            != (self.skipped_large, self.partial, self.unreadable, self.capped)
        {
            (self.skipped_large, self.partial, self.unreadable, self.capped) =
                (g.skipped_large, g.partial, g.unreadable, g.capped);
            changed = true;
        }
        let done = g.done;
        drop(g);
        if done {
            (self.running, self.shared, changed) = (false, None, true);
        }
        if self.hits.is_empty() {
            (self.sel, self.top) = (0, 0);
        } else {
            self.sel = self.sel.min(self.hits.len() - 1);
        }
        changed
    }

    pub fn move_by(&mut self, delta: isize) {
        self.sel =
            if self.hits.is_empty() { 0 } else { self.sel.saturating_add_signed(delta).min(self.hits.len() - 1) };
    }

    pub fn move_edge(&mut self, end: bool) {
        self.sel = if end { self.hits.len().saturating_sub(1) } else { 0 };
    }

    pub fn scroll_into_view(&mut self, h: usize) {
        if h == 0 || self.hits.is_empty() {
            self.top = 0;
            return;
        }
        self.sel = self.sel.min(self.hits.len() - 1);
        if self.sel < self.top {
            self.top = self.sel;
        } else if self.sel >= self.top + h {
            self.top = self.sel + 1 - h;
        }
        self.top = self.top.min(self.hits.len().saturating_sub(h));
    }
}

#[inline(never)]
pub(crate) fn fstat_raw(fd: libc::c_int) -> io::Result<libc::stat> {
    // SAFETY: zeroed `libc::stat` is valid writable storage; `fd` is an open descriptor.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } == 0 { Ok(st) } else { Err(io::Error::last_os_error()) }
}

/// Pins `rel` strictly beneath `root_fd` using `O_PATH | O_CLOEXEC` and `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS |
/// RESOLVE_NO_XDEV`, then `fstat`s it before any readable open can touch a device, FIFO, or symlink.
#[inline(never)]
pub(crate) fn pin_contained(root_fd: libc::c_int, rel: &CStr, dir: bool) -> io::Result<(fs::File, libc::stat)> {
    let flags = (libc::O_PATH | libc::O_CLOEXEC | if dir { libc::O_DIRECTORY } else { 0 }) as u64;
    let opath = openat2_raw(root_fd, rel, flags, RESOLVE_CONTAINED)?;
    let st = fstat_raw(opath.as_raw_fd())?;
    #[cfg(test)]
    crate::tests::record_search_open(st.st_dev, st.st_ino, flags, false);
    Ok((opath, st))
}

/// Reopens an `O_PATH` descriptor through `/proc/self/fd/<fd>` with `flags`, verifying via `fstat` that `(st_dev,
/// st_ino, S_IFMT)` matches the already-verified `st`.
#[inline(never)]
pub(crate) fn reopen_pinned(
    opath: &fs::File,
    st: &libc::stat,
    flags: libc::c_int,
) -> io::Result<(fs::File, libc::stat)> {
    #[cfg(test)]
    crate::tests::record_search_open(st.st_dev, st.st_ino, flags as u64, true);
    let file = crate::fsio::open_at(libc::AT_FDCWD, &crate::fsio::fd_path(opath), flags)?;
    let st2 = fstat_raw(file.as_raw_fd())?;
    if (st2.st_dev, st2.st_ino, st2.st_mode & libc::S_IFMT) != (st.st_dev, st.st_ino, st.st_mode & libc::S_IFMT) {
        return Err(crate::fsio::os_err(libc::ELOOP));
    }
    Ok((file, st2))
}

/// RAII wrapper around `DIR*` obtained from `fdopendir` on a verified `O_RDONLY | O_DIRECTORY` descriptor.
struct DirStream {
    ptr: *mut libc::DIR,
    rel_len: usize,
}

impl DirStream {
    fn from_file(file: fs::File, rel_len: usize) -> Option<Self> {
        let fd = file.into_raw_fd();
        // SAFETY: `fd` is an exclusively owned `O_RDONLY | O_DIRECTORY` descriptor; `fdopendir` takes ownership on
        // success and leaves `fd` untouched on failure.
        let ptr = unsafe { libc::fdopendir(fd) };
        if ptr.is_null() {
            // SAFETY: `fdopendir` failed so we still own `fd`.
            unsafe { libc::close(fd) };
            return None;
        }
        Some(Self { ptr, rel_len })
    }
}

impl Drop for DirStream {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was returned by `fdopendir` and is closed once here (closing its underlying fd).
        unsafe { libc::closedir(self.ptr) };
    }
}

struct Sink<'a> {
    shared: &'a Shared,
    batch: Vec<Hit>,
    total_hits: usize,
    skipped_large: u32,
    partial: bool,
    unreadable: bool,
    capped: bool,
    last_flush: Instant,
}

impl Sink<'_> {
    #[inline]
    fn cancelled(&self) -> bool {
        self.shared.cancel.load(Ordering::Relaxed)
    }

    #[inline(never)]
    fn flush(&mut self, done: bool) {
        if self.cancelled() {
            return;
        }
        let mut g = self.shared.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        g.hits.append(&mut self.batch);
        (g.skipped_large, g.partial, g.unreadable, g.capped) =
            (self.skipped_large, self.partial, self.unreadable, self.capped);
        g.done |= done;
        drop(g);
        crate::slow::wake();
        self.last_flush = Instant::now();
    }

    #[inline]
    fn maybe_flush(&mut self) {
        if !self.batch.is_empty() && self.last_flush.elapsed() >= BATCH_INTERVAL {
            self.flush(false);
        }
    }

    #[inline(never)]
    fn push(&mut self, hit: Hit) -> bool {
        if self.total_hits >= MAX_MATCHES {
            self.capped = true;
            return false;
        }
        self.total_hits += 1;
        self.batch.push(hit);
        if self.total_hits == 1 || self.batch.len() >= BATCH_SIZE || self.last_flush.elapsed() >= BATCH_INTERVAL {
            self.flush(false);
        }
        if self.total_hits >= MAX_MATCHES {
            self.capped = true;
            return false;
        }
        true
    }
}

#[inline(never)]
fn worker_loop(inner: Arc<Mutex<PoolState>>) {
    #[cfg(test)]
    struct TestPanicGuard(Arc<Mutex<PoolState>>, bool);
    #[cfg(test)]
    impl Drop for TestPanicGuard {
        fn drop(&mut self) {
            if !self.1 {
                let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
                g.alive = false;
                g.active_cancel = None;
                g.active_workers = g.active_workers.saturating_sub(1);
            }
        }
    }
    #[cfg(test)]
    let mut _guard = TestPanicGuard(Arc::clone(&inner), false);
    let mut buf = Vec::new();
    let mut rel_buf = Vec::new();
    loop {
        let (job, hooks) = {
            let mut g = inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(job) = g.pending.take() {
                g.active_cancel = Some(Arc::clone(&job.out.cancel));
                #[cfg(test)]
                let h = (g.ignore_dtype, g.fail_readdir_once);
                #[cfg(not(test))]
                let h = (false, false);
                (job, h)
            } else if !buf.is_empty() {
                drop(g);
                // Free the 64 KiB read buffer and scratch path before clearing `alive`, then recheck pending atomically.
                buf = Vec::new();
                rel_buf = Vec::new();
                continue;
            } else {
                g.alive = false;
                g.active_cancel = None;
                #[cfg(test)]
                {
                    g.active_workers = g.active_workers.saturating_sub(1);
                    _guard.1 = true;
                }
                return;
            }
        };
        if buf.len() != CHUNK_BYTES {
            buf.resize(CHUNK_BYTES, 0);
        }
        rel_buf.clear();
        let mut sink = Sink {
            shared: &job.out,
            batch: Vec::with_capacity(BATCH_SIZE),
            total_hits: 0,
            skipped_large: 0,
            partial: false,
            unreadable: false,
            capped: false,
            last_flush: Instant::now(),
        };
        if !sink.cancelled() {
            let root_fd = job.root_pin.as_raw_fd();
            let root_dir = pin_contained(root_fd, c".", true)
                .ok()
                .filter(|(_, st)| (st.st_mode & libc::S_IFMT) == libc::S_IFDIR)
                .and_then(|(op, st)| {
                    reopen_pinned(&op, &st, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK).ok()
                })
                .and_then(|(f, _)| DirStream::from_file(f, 0));
            if let Some(root_dir) = root_dir {
                walk_root(root_fd, root_dir, &job.needle, &mut rel_buf, &mut buf, &mut sink, hooks);
            } else {
                sink.unreadable = true;
            }
            sink.flush(true);
        }
    }
}

#[inline(never)]
fn walk_root(
    root_fd: libc::c_int,
    root_dir: DirStream,
    needle: &[u8],
    rel_buf: &mut Vec<u8>,
    buf: &mut [u8],
    sink: &mut Sink<'_>,
    #[allow(unused_mut, unused_variables)] mut hooks: (bool, bool),
) {
    let mut stack: Vec<DirStream> = Vec::with_capacity(16);
    stack.push(root_dir);
    let mut kmp: Option<Fail> = None;

    while !sink.cancelled() {
        sink.maybe_flush();
        let depth = stack.len();
        let Some(top) = stack.last_mut() else { break };
        // Clear errno before readdir so NULL cleanly separates EOF (errno == 0) from read error (errno != 0).
        // SAFETY: `__errno_location()` is valid on glibc Linux; `top.ptr` is a live `DIR*`.
        let ent = unsafe {
            *libc::__errno_location() = 0;
            #[cfg(test)]
            let forced = std::mem::replace(&mut hooks.1, false);
            #[cfg(not(test))]
            let forced = false;
            if forced {
                *libc::__errno_location() = libc::EIO;
                std::ptr::null_mut()
            } else {
                libc::readdir(top.ptr)
            }
        };
        if ent.is_null() {
            // SAFETY: `__errno_location()` is valid on glibc Linux.
            if unsafe { *libc::__errno_location() } != 0 {
                sink.partial = true;
            }
            rel_buf.truncate(top.rel_len);
            stack.pop();
            continue;
        }
        // SAFETY: `ent` points to a valid `dirent`. Use raw pointer projection to `d_name` without forming a Rust
        // reference to `[c_char; 256]`, which could extend past glibc's variable-length dirent buffer.
        let (d_type, name_ptr) = unsafe { ((*ent).d_type, std::ptr::addr_of!((*ent).d_name).cast::<libc::c_char>()) };
        #[cfg(test)]
        let d_type = if hooks.0 { libc::DT_UNKNOWN } else { d_type };
        // SAFETY: `name_ptr` points to a NUL-terminated entry name valid until the next `readdir`/`closedir`.
        let name = unsafe { CStr::from_ptr(name_ptr) }.to_bytes();
        if name.is_empty()
            || name == b"."
            || name == b".."
            || name == b".git"
            || find_byte(name, b'/').is_some()
            || matches!(d_type, libc::DT_LNK | libc::DT_FIFO | libc::DT_SOCK | libc::DT_BLK | libc::DT_CHR)
        {
            continue;
        }
        if d_type == libc::DT_DIR && depth >= MAX_DEPTH {
            sink.partial = true;
            continue;
        }
        let dir_len = rel_buf.len();
        if dir_len > 0 {
            rel_buf.push(b'/');
        }
        rel_buf.extend_from_slice(name);
        rel_buf.push(0);
        // SAFETY: `rel_buf` ends with a single NUL byte and neither parent segments nor `name` contain interior NULs.
        let cand = unsafe { CStr::from_bytes_with_nul_unchecked(rel_buf) };
        let pinned = pin_contained(root_fd, cand, false);
        rel_buf.pop();
        let (opath, st) = match pinned {
            Ok(v) => v,
            Err(e) => {
                rel_buf.truncate(dir_len);
                if !ignorable_walk_err(&e) {
                    sink.partial = true;
                }
                continue;
            }
        };
        match st.st_mode & libc::S_IFMT {
            libc::S_IFDIR => {
                if depth < MAX_DEPTH {
                    match reopen_pinned(&opath, &st, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK) {
                        Ok((dir_file, _)) => {
                            if let Some(stream) = DirStream::from_file(dir_file, dir_len) {
                                stack.push(stream);
                            } else {
                                rel_buf.truncate(dir_len);
                                sink.partial = true;
                            }
                        }
                        Err(e) => {
                            rel_buf.truncate(dir_len);
                            if !ignorable_walk_err(&e) {
                                sink.partial = true;
                            }
                        }
                    }
                } else {
                    rel_buf.truncate(dir_len);
                    sink.partial = true;
                }
            }
            libc::S_IFREG => {
                if st.st_size < 0 || (st.st_size as u64) > MAX_FILE_BYTES {
                    sink.skipped_large = sink.skipped_large.saturating_add(1);
                } else if st.st_size > 0 {
                    match reopen_pinned(&opath, &st, libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY) {
                        Ok((file, _)) => {
                            if !search_file(file, rel_buf, needle, &mut kmp, buf, sink) {
                                rel_buf.truncate(dir_len);
                                break;
                            }
                        }
                        Err(e) => {
                            if !ignorable_walk_err(&e) {
                                sink.partial = true;
                            }
                        }
                    }
                }
                rel_buf.truncate(dir_len);
            }
            _ => rel_buf.truncate(dir_len),
        }
    }
}

struct FileCtx<'a> {
    rel_bytes: &'a [u8],
    needle: &'a [u8],
    kmp: &'a mut Option<Fail>,
    cached: Option<Arc<HitPath>>,
    line_no: u32,
    line_char_off: usize,
    line_matched: bool,
}

impl FileCtx<'_> {
    #[inline(never)]
    fn scan_line(&mut self, raw: &[u8], sink: &mut Sink<'_>) -> bool {
        if self.line_matched {
            return true;
        }
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        let Some(m) = find_ci_bytes(raw, self.needle, self.kmp) else { return true };
        let path = self.cached.get_or_insert_with(|| {
            let rel = OsStr::from_bytes(self.rel_bytes);
            let display = crate::text::clean(&rel.to_string_lossy());
            let native = (display.as_bytes() != self.rel_bytes).then(|| PathBuf::from(rel));
            Arc::new(HitPath { display, native })
        });
        let col = (self.line_char_off + utf8_chars(crate::text::slice_to(raw, m))).min(u32::MAX as usize) as u32;
        let (snippet, match_start, match_len) = make_snippet(raw, m, self.needle.len(), self.line_char_off > 0);
        self.line_matched = true;
        sink.push(Hit { path: Arc::clone(path), line: self.line_no, col, snippet, match_start, match_len })
    }
}

/// Streams a single regular file through the single reusable `buf` (64 KiB). Returns `false` if cancelled or capped.
#[inline(never)]
fn search_file(
    file: fs::File,
    rel_bytes: &[u8],
    needle: &[u8],
    kmp: &mut Option<Fail>,
    buf: &mut [u8],
    sink: &mut Sink<'_>,
) -> bool {
    let fd = file.as_raw_fd();
    let (mut total_read, mut sniffed, mut carry) = (0u64, 0usize, 0usize);
    let mut ctx = FileCtx { rel_bytes, needle, kmp, cached: None, line_no: 1, line_char_off: 0, line_matched: false };
    loop {
        if sink.cancelled() {
            return false;
        }
        sink.maybe_flush();
        let want = (buf.len() - carry).min((MAX_FILE_BYTES + 1).saturating_sub(total_read) as usize);
        let mut eof = want == 0;
        if !eof {
            // SAFETY: `buf[carry..carry + want]` is valid writable memory of length `want`.
            let rc = unsafe { libc::read(fd, buf.as_mut_ptr().add(carry).cast(), want) };
            if rc < 0 {
                // SAFETY: `__errno_location()` always returns a valid thread-local errno pointer on glibc Linux.
                if unsafe { *libc::__errno_location() } == libc::EINTR {
                    continue;
                }
                sink.partial = true;
                return true;
            }
            let n = rc as usize;
            if n == 0 {
                eof = true;
            } else {
                total_read += n as u64;
                if total_read > MAX_FILE_BYTES {
                    sink.skipped_large = sink.skipped_large.saturating_add(1);
                    return true;
                }
                if sniffed < BIN_SNIFF_BYTES {
                    let check = n.min(BIN_SNIFF_BYTES - sniffed);
                    if find_byte(&buf[carry..carry + check], 0).is_some() {
                        return true;
                    }
                    sniffed += check;
                }
                carry += n;
                if sniffed < BIN_SNIFF_BYTES && carry < buf.len() {
                    continue;
                }
            }
        }
        let valid = carry;
        let mut pos = 0usize;
        while let Some(rel_nl) = find_byte(&buf[pos..valid], b'\n') {
            let nl = pos + rel_nl;
            if !ctx.scan_line(&buf[pos..nl], sink) {
                return false;
            }
            pos = nl + 1;
            ctx.line_no = ctx.line_no.saturating_add(1);
            ctx.line_matched = false;
            ctx.line_char_off = 0;
        }
        let tail_len = valid - pos;
        if eof {
            return tail_len == 0 || ctx.scan_line(&buf[pos..valid], sink);
        }
        if tail_len <= buf.len() / 2 {
            buf.copy_within(pos..valid, 0);
            carry = tail_len;
        } else {
            if !ctx.scan_line(&buf[pos..valid], sink) {
                return false;
            }
            let keep = ctx.needle.len().saturating_sub(1).saturating_add(64).min(buf.len() / 2);
            let mut drop_len = tail_len.saturating_sub(keep);
            while drop_len > 0 && (buf[pos + drop_len] & 0xC0) == 0x80 && tail_len - drop_len < buf.len() / 2 + 4 {
                drop_len -= 1;
            }
            ctx.line_char_off += utf8_chars(&buf[pos..pos + drop_len]);
            buf.copy_within(pos + drop_len..valid, 0);
            carry = tail_len - drop_len;
        }
    }
}

fn ignorable_walk_err(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ELOOP | libc::EXDEV | libc::ENOENT | libc::ENOTDIR | libc::ENXIO))
}

#[inline(never)]
fn push_clean(out: &mut String, raw: &[u8]) {
    crate::text::push_clean(out, &String::from_utf8_lossy(raw));
}

fn utf8_chars(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| (b & 0xC0) != 0x80).count()
}

/// Builds a sanitized, bounded preview snippet (<= `MAX_SNIPPET_BYTES` bytes) around `match_off`, returning
/// `(snippet, match_start_byte, match_len_bytes)` inside the sanitized string.
#[inline(never)]
pub(crate) fn make_snippet(raw: &[u8], match_off: usize, needle_len: usize, has_prefix: bool) -> (String, u16, u16) {
    let lead = if has_prefix { 0 } else { raw.iter().position(|&b| b != b' ' && b != b'\t').unwrap_or(raw.len()) };
    let mut ws = if match_off >= lead && match_off - lead <= 64 { lead } else { match_off.saturating_sub(48) };
    while ws < match_off && (raw[ws] & 0xC0) == 0x80 {
        ws += 1;
    }
    let m_end = match_off.saturating_add(needle_len).min(raw.len());
    let mut we = (ws + 200).max(m_end.saturating_add(64).min(ws + 220)).min(raw.len());
    if we < raw.len() {
        while we > m_end && (raw[we] & 0xC0) == 0x80 {
            we -= 1;
        }
    }
    let m_clip = m_end.min(we);
    let prefix = has_prefix || ws > lead;
    let ellipses = usize::from(prefix) + usize::from(we < raw.len());
    let mut out = String::with_capacity(we - ws + ellipses * '…'.len_utf8());
    if prefix {
        out.push('…');
    }
    push_clean(&mut out, &raw[ws..match_off]);
    let mut m_start = out.len();
    push_clean(&mut out, &raw[match_off..m_clip]);
    let mut m_len = out.len() - m_start;
    let suf_start = out.len();
    push_clean(&mut out, &raw[m_clip..we]);
    while out.len() > suf_start && out.ends_with(' ') {
        out.pop();
    }
    if we < raw.len() {
        out.push('…');
    }
    if out.len() > MAX_SNIPPET_BYTES {
        if m_start > 96 {
            let mut drop_b = m_start - 48;
            while drop_b < m_start && !out.is_char_boundary(drop_b) {
                drop_b += 1;
            }
            crate::text::replace(&mut out, 0..drop_b, "…");
            m_start = m_start - drop_b + '…'.len_utf8();
        }
        if out.len() > MAX_SNIPPET_BYTES {
            let mut cut = MAX_SNIPPET_BYTES - 3;
            while cut > 0 && !out.is_char_boundary(cut) {
                cut -= 1;
            }
            out.truncate(cut);
            out.push('…');
            m_start = m_start.min(cut);
            m_len = m_len.min(cut.saturating_sub(m_start));
        }
    }
    (out, m_start as u16, m_len as u16)
}
