//! Git colors: `git status` runs in a background thread, so a slow repo never stops the keys. Outside a repo, or
//! with no `/usr/bin/git`, the tree shows no git colors and no error. Git runs in the sandbox of `sandbox.rs`; with no
//! sandbox, frn shows no git colors and one note.
#[cfg(feature = "git-write")]
use crate::push::Step;
use crate::slow::{self, OneRx};
use crate::spawn::{Child, Command, ExitStatus, Output, Stdio};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

/// The time limit of the git calls of one run.
const LIMIT: Duration = Duration::from_secs(10);
/// Time after the run deadline before the watchdog gives up on a worker that cannot send.
const GRACE: Duration = Duration::from_millis(500);
/// The most git workers that live at once, also those of an old root that still end.
const WORKERS: usize = 2;

/// In rank order: a folder takes the highest mark under it (`folders`), and New with Staged gives Changed (`join`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mark {
    New,
    /// Every change of the file is in the index: a purple `S`.
    Staged,
    Changed,
    Conflict,
    /// A file whose net change against the merge base is not on the upstream. Never in `marks`.
    Ahead,
}

impl Mark {
    pub fn letter(self) -> &'static str {
        match self {
            Mark::Changed => "M",
            Mark::New => "U",
            Mark::Staged => "S",
            Mark::Conflict => "!",
            Mark::Ahead => "↑",
        }
    }

    /// The mark of a folder that holds both: purple only when all its changes are staged, green when all are new.
    pub fn join(self, other: Mark) -> Mark {
        let both = (self.min(other), self.max(other));
        if both == (Mark::New, Mark::Staged) { Mark::Changed } else { both.1 }
    }
}

type Marks = HashMap<PathBuf, Mark>;
/// The key K of a base result: the top folder of the repo, the HEAD oid and the upstream oid U.
type Key = (PathBuf, String, String);
/// A base result: the folder colors, the marks, the top folder, K when an ahead run can be made, and the
/// binding of the run, for the ahead run and the gutter.
#[derive(Default)]
pub struct Base {
    dirs: Marks,
    marks: Marks,
    gone: HashSet<PathBuf>,
    top: Option<PathBuf>,
    key: Option<Key>,
    bind: Vec<OsString>,
    /// The marks were done in time, so a late call for U does not make the run late.
    timely: bool,
    source: Option<Source>,
}
/// The bound source of the gutter: the top folder, the git folder and the HEAD oid, None when unborn.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Source {
    pub id: (PathBuf, PathBuf, Option<String>),
}
/// The identity of a gutter job: the source generation, the path, `Doc::open`, `Doc::saves`, the buffer id and its
/// edit generation.
pub type Tag = (u64, PathBuf, u64, u64, u64, u64);
/// The `open` field of an Alt-L tag, whose read runs once, and the source and binding that its peek pinned.
pub const LOG: u64 = u64::MAX;
pub type Pin = (Source, Vec<OsString>);
/// A gutter result: the hunks, or Off when the path has a `filter` attribute.
#[derive(Clone, Debug, PartialEq)]
pub enum Gut {
    Marks(crate::diff::Hunks),
    Off,
    /// The Alt-D rows, the hash of the disk text and the snapshot key.
    Rows(Vec<crate::diff::Row>, u64, crate::stage::Key),
    Note(String),
    /// The Alt-L list: a row and the full OID of each commit, and true when older commits are not listed.
    Log(Vec<crate::diff::Row>, Vec<String>, bool),
}
/// Cached editor HEAD base while HEAD, binding, publication count and file identity stay unchanged.
#[derive(Clone)]
pub(crate) enum HeadBase {
    Off,
    Empty,
    Blob(Arc<[u8]>),
}
pub(crate) type BaseKey = (Source, Vec<OsString>, u64, Tag);
type GutOut = (Option<Gut>, Option<(BaseKey, HeadBase)>);
/// A gutter job: its result, deadline, stop flag and tag, and true once an identity change cancelled it.
type GutRun = (OneRx<GutOut>, Deadline, Arc<AtomicBool>, Tag, bool);
/// A commit run: its result, deadline, intent token, and true for a write.
#[cfg(feature = "git-write")]
type CommitRun = (OneRx<Result<crate::commit::Snap, String>>, Deadline, u64, bool);
/// A push run: what it shares with the bar, and its thread.
#[cfg(feature = "git-write")]
type PushRun = (Arc<crate::push::Link>, std::thread::JoinHandle<()>);
/// The gutter slot of the open file. It lives across root changes, with its one permit.
#[derive(Default)]
pub struct Gutter {
    pub(crate) run: Option<GutRun>,
    /// The check or the write of the commit bar.
    #[cfg(feature = "git-write")]
    pub(crate) commit: Option<CommitRun>,
    /// The Alt-P push run, until its end, after the reaps and the removal of its transfer folder.
    #[cfg(feature = "git-write")]
    pub(crate) push: Option<PushRun>,
    /// The tag and the base publication count of the last request that started.
    asked: [Option<(Tag, u64)>; 2],
    /// The live gutter worker until its last git child is reaped, also one of a retired slot: at most 1.
    live: Arc<AtomicUsize>,
    /// The accepted results of the editor and of the pane, for their tags.
    pub shown: [Option<(Tag, Gut)>; 2],
    /// The Alt-L list, kept for its peek while a shown commit takes the pane slot.
    kept: Option<(Tag, Gut)>,
    /// Cached editor HEAD base for edit pauses; invalidated on HEAD, binding, root, file identity or base publication.
    pub(crate) base: Option<(BaseKey, HeadBase)>,
    /// For the tests: the send gate and the thread hook of the next job, the tags of started jobs, the last result.
    #[cfg(test)]
    pub hooks: (Option<PathBuf>, Hook),
    #[cfg(test)]
    pub starts: Vec<Tag>,
    #[cfg(test)]
    pub got: Option<(Tag, Option<Gut>)>,
}
/// The shown ahead state of the current K: the `↑` paths and their folders.
#[derive(Debug, Default, PartialEq)]
pub struct Ahead {
    pub paths: Marks,
    pub dirs: Marks,
    /// The paths that the commits delete.
    pub gone: HashSet<PathBuf>,
}
type AheadRun = (OneRx<Option<Ahead>>, Deadline, Arc<AtomicBool>, Key);
/// Why a run gave no marks.
#[derive(Debug, PartialEq)]
pub enum Fail {
    /// git did not start, or did not give its whole output. The text says why, for the note.
    Start(String),
    /// The run passed its time limit or was stopped.
    Late,
}
/// The end of a run, or why it gave no marks.
type Ran = Result<Base, Fail>;
type GitRun = (OneRx<Ran>, Deadline, Arc<AtomicBool>);

/// Counts a live git worker until its thread ends.
struct Out(Arc<AtomicUsize>);

impl Drop for Out {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Default)]
pub struct Git {
    /// The marks of the last run, by full path.
    pub marks: Marks,
    /// The color of each closed folder that holds a mark, made once for each run.
    pub dirs: Marks,
    /// The marked paths whose tracked file is gone from the work tree, with no live record.
    pub gone: HashSet<PathBuf>,
    /// A run gives None when it passed the time limit or was stopped. Keeps the run deadline and per-run stop flag so
    /// even blocked OS discovery cannot leave `Git` permanently busy without showing the timeout notice.
    running: Option<GitRun>,
    /// A request came during a run, so one more run follows it.
    again: bool,
    /// The last run passed the time limit, so the marks are from an older run.
    pub late: bool,
    /// The time limit, LIMIT when None. The tests set a short one.
    #[cfg(test)]
    pub limit: Option<Duration>,
    /// Set for a new root, so the git child of the old root stops.
    pub stop: Arc<AtomicBool>,
    /// The last run failed, so the tree keeps its marks, and the next run, also a queued one, waits `GIT_RETRY`
    pub failing: bool,
    /// The note of the last failure, and whether the UI took it. A new cause shows again, and a run that works clears
    /// it.
    note: Option<(String, bool)>,
    /// The most bytes of output that frn takes from one git call, OUTPUT_CAP when None. The tests set a small one.
    #[cfg(test)]
    pub cap: Option<u64>,
    /// The top folder of the repo that the last run that worked found, for `no_repo_now`.
    top: Option<PathBuf>,
    /// The live workers, also those of the Git of an old root (`renew`).
    workers: Arc<AtomicUsize>,
    /// While set, a new worker waits before it runs git, so a test can hold it.
    #[cfg(test)]
    pub hold: Option<Arc<AtomicBool>>,
    /// K of the last base result, and the binding of its run.
    key: Option<Key>,
    pub bind: Vec<OsString>,
    /// The shown ahead state. It is always that of `key`: a base result with another K clears it.
    pub ahead: Option<Ahead>,
    /// The ahead slot beside `running`, with the K of its attempt.
    ahead_run: Option<AheadRun>,
    /// Each K whose next attempt waits, with the time it waits until. A failure of another K does not end the wait,
    /// and `admit` drops each time that passed.
    ahead_wait: Vec<(Key, Instant)>,
    /// The live ahead worker, also one of an old root (`renew`): at most 1.
    ahead_live: Arc<AtomicUsize>,
    /// The ahead deadline and the retry wait, LIMIT and `GIT_RETRY` when None. The tests set them.
    #[cfg(test)]
    pub ahead_limit: Option<Duration>,
    #[cfg(test)]
    pub ahead_retry: Option<Duration>,
    /// The source of the last accepted base result, None when unknown, its generation, and the publication counts
    /// (`pubs` for HEAD/state-changed/forced gutter updates; `diff_pubs` bumped on every accepted base run for Alt-D).
    pub source: Option<Source>,
    pub source_gen: u64,
    pub pubs: u64,
    diff_pubs: u64,
    pub gutter: Gutter,
    /// The end of an asked push that frn prints after the terminal is back at exit.
    pub said: Option<String>,
    /// A base run of this root ended in any way, or could not start.
    pub settled: bool,
    /// Forces the next accepted base run to bump `pubs` and invalidate the cached HEAD base (e.g. on focus-in).
    force_pub: bool,
}

impl Git {
    fn run_limit(&self) -> Duration {
        #[cfg(test)]
        {
            self.limit.unwrap_or(LIMIT)
        }
        #[cfg(not(test))]
        {
            LIMIT
        }
    }

    fn run_cap(&self) -> u64 {
        #[cfg(test)]
        {
            self.cap.unwrap_or(OUTPUT_CAP)
        }
        #[cfg(not(test))]
        {
            OUTPUT_CAP
        }
    }

    fn run_ahead_limit(&self) -> Duration {
        #[cfg(test)]
        {
            self.ahead_limit.unwrap_or(LIMIT)
        }
        #[cfg(not(test))]
        {
            LIMIT
        }
    }

    fn run_ahead_retry(&self) -> Duration {
        #[cfg(test)]
        {
            self.ahead_retry.unwrap_or(crate::app::GIT_RETRY)
        }
        #[cfg(not(test))]
        {
            crate::app::GIT_RETRY
        }
    }

    pub fn start(&mut self, root: &Path) {
        #[cfg(test)]
        crate::tests::G5A.with(|c| c.0.set(c.0.get() + 1));
        if self.running.is_some() {
            self.again = true;
            return;
        }
        // Workers that still end, such as one in a kernel call on a dead mount, hold at most WORKERS threads and git
        // children.
        if self.workers.load(Ordering::Acquire) >= WORKERS {
            self.fail(&format!("{WORKERS} earlier git runs have not ended"));
            return;
        }
        // frn reads the clock once for the run. frn and each git child of the run use this deadline
        let Ok(end) = Deadline::after(self.run_limit()) else {
            self.fail("frn cannot read the clock");
            return;
        };
        let (send, receive) = slow::once();
        let run_stop = Arc::new(AtomicBool::new(false));
        let (root, stop, rstop) = (root.to_path_buf(), self.stop.clone(), run_stop.clone());
        let cap = self.run_cap();
        let known = self.top.clone();
        self.workers.fetch_add(1, Ordering::AcqRel);
        let out = Out(self.workers.clone());
        #[cfg(test)]
        let hold = self.hold.clone();
        // A result after the time limit is not used, also when part of it came in time.
        let run = move || {
            #[cfg(test)]
            while hold.as_ref().is_some_and(|h| h.load(Ordering::Acquire)) {
                std::thread::sleep(Duration::from_millis(1));
            }
            // A run that was over stays over, also after a failed read of the clock. The marks
            // of a run that ended in time publish, also when its call for U ran late.
            let result = match status(&root, known.as_deref(), end, cap, &stop, &rstop) {
                Err(why) => Err(Fail::Start(why)),
                Ok(base) if base.timely || !over(end, &stop, &rstop) => Ok(base),
                Ok(_) => Err(Fail::Late),
            };
            // The place goes back before the result, so a run that the result lets start finds it free
            drop(out);
            send.send(result);
        };
        // With no thread, no run, and the note says why.
        match crate::input::spawn(run) {
            Ok(_) => self.running = Some((receive, end, run_stop)),
            Err(e) => self.fail(&format!("frn cannot start a thread for git: {e}")),
        }
    }

    /// A run that failed: the marks stay, with no late note, the next run waits `GIT_RETRY`, and the note says why.
    fn fail(&mut self, cause: &str) {
        (self.failing, self.late, self.settled) = (true, false, true);
        let note = if self.marks.is_empty() {
            format!("no git colors: {cause}")
        } else {
            format!("the git colors can be old: {cause}")
        };
        if self.note.as_ref().is_none_or(|(old, _)| *old != note) {
            self.note = Some((note, false));
        }
    }

    /// The note of the last failure, once.
    pub fn take_note(&mut self) -> Option<String> {
        match &mut self.note {
            Some((note, shown)) if !*shown => {
                *shown = true;
                Some(note.clone())
            }
            _ => None,
        }
    }

    /// The Git of a new root. The runs of this one stop, and their workers still count.
    pub fn renew(&mut self) -> Git {
        self.stop.store(true, Ordering::Relaxed);
        #[cfg(feature = "git-write")]
        self.push_tell(0, false);
        let (workers, ahead_live, mut gutter) =
            (self.workers.clone(), self.ahead_live.clone(), std::mem::take(&mut self.gutter));
        gutter.base = None;
        Git { workers, ahead_live, gutter, source_gen: self.source_gen + 1, ..Git::default() }
    }

    #[cfg(test)]
    pub fn workers(&self) -> usize {
        self.workers.load(Ordering::Acquire)
    }

    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    /// Marks the next accepted base run as a fresh publication so focus-in catches attribute-only edits.
    pub fn invalidate_on_next_base(&mut self) {
        self.force_pub = true;
    }

    /// A run whose worker never sends, as one blocked on a dead mount before it can send. The test holds the sender.
    #[cfg(test)]
    pub fn start_held(&mut self, limit: Duration) -> slow::OneTx<Ran> {
        let (send, receive) = slow::once();
        self.running = Some((receive, Deadline::after(limit).expect("the clock"), Arc::new(AtomicBool::new(false))));
        send
    }

    /// An ahead run whose worker never sends, like `start_held`.
    #[cfg(test)]
    pub fn hold_ahead(&mut self, limit: Duration) -> slow::OneTx<Option<Ahead>> {
        let (send, receive) = slow::once();
        let stop = Arc::new(AtomicBool::new(false));
        self.ahead_run = Some((receive, Deadline::after(limit).expect("the clock"), stop, Default::default()));
        send
    }

    /// When the watchdog of the running call fires. A worker that blocks before it can send writes no wake, so the
    /// main loop sleeps at most until then, focused or not.
    #[inline(never)]
    pub fn watchdog_at(&self) -> Option<Instant> {
        let mut best: Option<Instant> = None;
        let mut take = |d: Deadline| {
            let t = d.wake_at(GRACE);
            best = Some(best.map_or(t, |b| b.min(t)));
        };
        if let Some((_, d, _)) = &self.running {
            take(*d);
        }
        if let Some((_, d, ..)) = &self.ahead_run {
            take(*d);
        }
        if let Some((_, d, ..)) = &self.gutter.run {
            take(*d);
        }
        #[cfg(feature = "git-write")]
        if let Some((_, d, _, false)) = &self.gutter.commit {
            take(*d);
        }
        best
    }

    /// At quit: the base run, the ahead run and the gutter job that still go stop with their children, and frn waits
    /// a short time for the stop, 500 ms for all together, so each can reap its git child. Each
    /// wait ends at the one deadline, so a pause between them cannot make the total longer.
    pub fn quit(&mut self) -> Option<String> {
        self.stop.store(true, Ordering::Relaxed);
        let end = crate::slow::deadline(Duration::from_millis(500));
        if let Some((receive, ..)) = self.running.take() {
            let _ = receive.recv_until(end);
        }
        if let Some((receive, ..)) = self.ahead_run.take() {
            let _ = receive.recv_until(end);
        }
        if let Some((receive, ..)) = self.gutter.run.take() {
            let _ = receive.recv_until(end);
        }
        // A commit write is not stopped, and frn waits for its reap.
        #[cfg(feature = "git-write")]
        if let Some((receive, _, _, write)) = self.gutter.commit.take() {
            let _ = receive.recv_until(if write { crate::slow::deadline(Duration::from_secs(1 << 30)) } else { end });
        }
        #[cfg(feature = "git-write")]
        if let Some((link, run)) = self.gutter.push.take() {
            let asked = link.go.load(Ordering::Relaxed) > 2;
            _ = (link.stop.fetch_or(!asked, Ordering::Relaxed), run.thread().unpark(), run.join());
            if let Some(Step::Done(end)) = link.take().filter(|_| asked) {
                self.said = Some(end.unwrap_or_else(|e| e));
            }
        }
        self.said.take()
    }

    /// Takes a finished base run, then a finished ahead run, and only then admits an ahead run. Gives true only
    /// when visible marks, late status, the badge or the shown ahead state changed.
    pub fn poll(&mut self, root: &Path) -> bool {
        let changed = self.take_base(root) | self.take_ahead();
        self.admit(root);
        changed
    }

    fn take_base(&mut self, root: &Path) -> bool {
        let Some((receive, deadline, run_stop)) = &self.running else { return false };
        let mut got = receive.try_recv();
        if matches!(got, Err(TryRecvError::Empty)) {
            // Watchdog: if OS discovery blocked past deadline + grace on a dead mount, surface late.
            if !deadline.passed_by(GRACE) {
                return false;
            }
            run_stop.store(true, Ordering::Relaxed);
        }
        // Each accepted base result publishes its bound source. A failed or late run makes it unknown. A new identity
        // redraws, so the marks of the old one leave the screen. Unchanged idle polls keep `pubs` and the
        // cached HEAD blob intact so no redundant gutter git jobs spawn.
        let source = if let Ok(Ok(base)) = &mut got { base.source.take() } else { None };
        let (moved, first) = (self.source != source, !self.settled);
        (self.source_gen, self.source, self.settled) = (self.source_gen + u64::from(moved), source, true);
        let mut changed = false;
        let mut published = false;
        match got {
            Err(TryRecvError::Empty) | Ok(Err(Fail::Late)) => {
                changed = !self.late;
                self.late = true;
            }
            Ok(Ok(base)) => {
                // Another K clears the shown ahead state at once, so `↑` never shows for endpoints that the last base
                // result did not verify.
                let key_changed = self.key != base.key;
                if key_changed {
                    changed = self.ahead.take().is_some();
                }
                let state_changed = key_changed
                    || self.bind != base.bind
                    || self.top != base.top
                    || self.dirs != base.dirs
                    || self.marks != base.marks
                    || self.gone != base.gone
                    || self.late;
                changed |= state_changed;
                let forced = std::mem::take(&mut self.force_pub);
                published = moved || first || state_changed || forced;
                self.diff_pubs += 1;
                (self.dirs, self.marks, self.late, self.failing, self.note, self.top) =
                    (base.dirs, base.marks, false, false, None, base.top);
                (self.key, self.bind, self.gone) = (base.key, base.bind, base.gone);
            }
            // A failure is not a late run.
            Ok(Err(Fail::Start(why))) => self.fail(&why),
            Err(TryRecvError::Disconnected) => {}
        }
        if published {
            self.pubs += 1;
            self.gutter.base = None;
        } else if moved {
            self.gutter.base = None;
        }
        self.running = None;
        // A queued run after a failure waits for the retry time too.
        if std::mem::take(&mut self.again) && !self.failing {
            self.start(root);
        }
        changed || moved || first
    }

    /// Takes a finished ahead run. Only an attempt for the current K lands; any other is dropped, and `admit` tries the
    /// current K at once. After a failed or late attempt, that K waits before its next attempt.
    fn take_ahead(&mut self) -> bool {
        let Some((receive, deadline, run_stop, _)) = &self.ahead_run else { return false };
        let got = match receive.try_recv() {
            Err(TryRecvError::Empty) if !deadline.passed_by(GRACE) => return false,
            Ok(got) => got,
            // The watchdog retires the slot. The worker still counts in `ahead_live` until it ends.
            Err(_) => {
                run_stop.store(true, Ordering::Relaxed);
                None
            }
        };
        let Some((.., key)) = self.ahead_run.take().filter(|run| self.key.as_ref() == Some(&run.3)) else {
            return false;
        };
        let Some(got) = got else {
            self.wait(key);
            return false;
        };
        if self.ahead.as_ref() == Some(&got) {
            return false;
        }
        self.ahead = Some(got);
        true
    }

    /// K waits `GIT_RETRY` before its next ahead attempt.
    fn wait(&mut self, key: Key) {
        self.ahead_wait.retain(|(k, _)| *k != key);
        self.ahead_wait.push((key, crate::slow::deadline(self.run_ahead_retry())));
    }

    /// Starts an ahead run for the current K when K has no shown state and does not wait, the slot is empty, and no
    /// ahead worker lives, also one of an old root. When U is the HEAD oid, there is no run.
    fn admit(&mut self, root: &Path) {
        let now = Instant::now();
        self.ahead_wait.retain(|(_, at)| now < *at);
        let Some(key) = self.key.clone() else { return };
        let waits = self.ahead_wait.iter().any(|(k, _)| *k == key);
        let busy = self.ahead_run.is_some() || self.ahead_live.load(Ordering::Acquire) > 0;
        if self.ahead.is_some() || waits || busy {
            return;
        }
        if key.1 == key.2 {
            self.ahead = Some(Ahead::default());
            return;
        }
        let Ok(end) = Deadline::after(self.run_ahead_limit()) else { return };
        let (send, receive) = slow::once();
        let run_stop = Arc::new(AtomicBool::new(false));
        let (root, k, bind, stop, rstop) =
            (root.to_path_buf(), key.clone(), self.bind.clone(), self.stop.clone(), run_stop.clone());
        let cap = self.run_cap();
        self.ahead_live.fetch_add(1, Ordering::AcqRel);
        let out = Out(self.ahead_live.clone());
        // The worker counts until its last git child is reaped, also after the watchdog retired the slot.
        let run = move || {
            let got = ahead(&root, &k, &bind, end, cap, &stop, &rstop);
            drop(out);
            send.send(got);
        };
        match crate::input::spawn(run) {
            Ok(_) => self.ahead_run = Some((receive, end, run_stop, key)),
            Err(_) => self.wait(key),
        }
    }

    #[inline(never)]
    pub fn gut(&self, tag: Option<&Tag>) -> Option<&Gut> {
        let tag = tag?;
        for slot in [&self.gutter.shown[0], &self.gutter.shown[1], &self.gutter.kept] {
            if let Some((t, gut)) = slot
                && t == tag
            {
                return Some(gut);
            }
        }
        None
    }

    /// True when the identity `tag` or the relevant base publication count changed since the last gutter job started
    /// (`diff_pubs` for Alt-D file diffs so already-M files refresh on disk/index edits, `pubs` for HEAD gutter).
    pub fn gutter_wanted(&self, tag: &Tag) -> bool {
        let kept = self.gutter.kept.as_ref().is_some_and(|(t, _)| t == tag);
        let cur_pub = if tag.2 == 0 { self.diff_pubs } else { self.pubs };
        !kept && !self.gutter.asked.iter().flatten().any(|(t, pubs)| t == tag && (*pubs == cur_pub || t.2 == LOG))
    }

    /// True when a gutter job can start: the slot is empty and no gutter worker lives, also one of an old root.
    pub fn gutter_free(&self) -> bool {
        #[cfg(feature = "git-write")]
        let write_free = self.gutter.commit.is_none() && self.gutter.push.is_none();
        #[cfg(not(feature = "git-write"))]
        let write_free = true;
        self.gutter.run.is_none() && write_free && self.gutter.live.load(Ordering::Acquire) == 0
    }

    /// True while a commit write holds the slot, until its reap.
    pub fn writing(&self) -> bool {
        #[cfg(feature = "git-write")]
        {
            self.gutter.commit.as_ref().is_some_and(|c| c.3)
        }
        #[cfg(not(feature = "git-write"))]
        false
    }

    /// Starts the check of the commit bar of `source`, `scope` and `token`, or with `write` its write or a stage.
    /// Nothing stops a write.
    #[cfg(feature = "git-write")]
    pub fn commit_start(&mut self, c: (Source, (PathBuf, bool), u64), write: Option<crate::commit::Write>) -> bool {
        let Ok(end) = Deadline::after(self.run_limit()) else { return false };
        let (send, receive) = slow::once();
        let ((source, scope, token), bind, is_write) = (c, self.bind.clone(), write.is_some());
        let stage = matches!(write, Some(crate::commit::Write::Stage(_)));
        let stop = if is_write { Arc::default() } else { self.stop.clone() };
        self.gutter.live.fetch_add(1, Ordering::AcqRel);
        let out = Out(self.gutter.live.clone());
        #[cfg(test)]
        let hook = std::mem::take(&mut self.gutter.hooks.1);
        let started = crate::input::spawn(move || {
            #[cfg(test)]
            HOOK.with(|h| *h.borrow_mut() = hook);
            let got = crate::commit::job(&source, &bind, &scope, write, end, &stop);
            // The shared commit preflight refusals name the stage write that they stop.
            let got = got.map_err(|e| if stage { crate::text::replace_str(&e, "commit", "stage") } else { e });
            drop(out);
            send.send(got);
        });
        self.gutter.commit = started.is_ok().then_some((receive, end, token, is_write));
        self.gutter.commit.is_some()
    }

    #[cfg(feature = "git-write")]
    pub fn push_start(&mut self) -> bool {
        let (Some(source), link) = (self.source.clone(), Arc::new(crate::push::Link::default())) else { return false };
        let (bind, out, shared) = (self.bind.clone(), Out(self.gutter.live.clone()), link.clone());
        self.gutter.live.fetch_add(1, Ordering::AcqRel);
        #[cfg(test)]
        let hook = (std::mem::take(&mut self.gutter.hooks.1), crate::push::TEST.take());
        let run = crate::input::spawn(move || {
            #[cfg(test)]
            let _ = (HOOK.with(|h| *h.borrow_mut() = hook.0), crate::push::TEST.set(hook.1));
            let got = crate::push::job(&source, &bind, &shared);
            drop(out);
            shared.show(Step::Done(got));
        });
        self.gutter.push = run.ok().map(|run| (link, run));
        self.gutter.push.is_some()
    }

    #[cfg(feature = "git-write")]
    pub fn push_step(&mut self) -> Option<(Step, bool)> {
        let link = &self.gutter.push.as_ref()?.0;
        let (step, asked) = (link.take()?, link.go.load(Ordering::Relaxed) > 2);
        self.gutter.push.take_if(|_| matches!(step, Step::Done(_)));
        Some((step, asked))
    }

    #[cfg(feature = "git-write")]
    pub fn pushing(&self) -> bool {
        self.gutter.push.as_ref().is_some_and(|r| r.0.go.load(Ordering::Relaxed) > 2)
    }

    /// Approves step `go` (3 asks the push), or with 0 revokes a run not asked, and with `kill` an asked push too.
    #[cfg(feature = "git-write")]
    pub fn push_tell(&mut self, go: u8, kill: bool) {
        if let Some((link, run)) = &self.gutter.push {
            let stop = go == 0 && (kill || link.go.load(Ordering::Relaxed) < 3);
            _ = (link.go.fetch_max(go, Ordering::Relaxed), link.stop.fetch_or(stop, Ordering::Relaxed));
            run.thread().unpark();
        }
    }

    /// Takes the end of the commit run: its token, true for a write, and the result. Only a check can time out.
    #[cfg(feature = "git-write")]
    pub fn take_commit(&mut self) -> Option<(u64, bool, Result<crate::commit::Snap, String>)> {
        let (receive, deadline, _, write) = self.gutter.commit.as_ref()?;
        let got = match receive.try_recv() {
            Err(TryRecvError::Empty) if *write || !deadline.passed_by(GRACE) => return None,
            Ok(got) => got,
            Err(_) => Err("git took over 10 seconds".into()),
        };
        self.gutter.commit.take().map(|(_, _, token, write)| (token, write, got))
    }

    pub fn pending(&self, tag: &Tag) -> bool {
        self.gutter_wanted(tag) || self.gutter.run.as_ref().is_some_and(|run| run.3 == *tag && !run.4)
    }

    /// Takes a finished gutter job. A job of an identity other than the `current` ones is cancelled, and its
    /// result is dropped also when the identity comes back. Gives true when a shown result changed.
    pub fn take_gutter(&mut self, current: [Option<&Tag>; 2]) -> bool {
        let Some((receive, deadline, run_stop, tag, cancelled)) = &mut self.gutter.run else { return false };
        let k = current.iter().position(|t| *t == Some(&*tag));
        if !*cancelled && k.is_none() {
            *cancelled = true;
            run_stop.store(true, Ordering::Relaxed);
            // The identity asks again if it comes back, as no result of it shows.
            self.gutter.asked.iter_mut().for_each(|a| _ = a.take_if(|a| a.0 == *tag));
        }
        let (got, fetched) = match receive.try_recv() {
            Err(TryRecvError::Empty) if !deadline.passed_by(GRACE) => return false,
            Ok(got) => got,
            // The watchdog retires the slot. The worker keeps its permit until its last git child is reaped.
            Err(_) => {
                run_stop.store(true, Ordering::Relaxed);
                (None, None)
            }
        };
        let Some((.., tag, cancelled)) = self.gutter.run.take() else { return false };
        #[cfg(test)]
        self.gutter.got.replace((tag.clone(), got.clone()));
        if let (false, Some(k)) = (cancelled, k) {
            if k == 0
                && let Some((key, base)) = fetched
                && self.source.as_ref() == Some(&key.0)
                && self.bind == key.1
                && self.pubs == key.2
                && self.source_gen == key.3.0
            {
                self.gutter.base = Some((key, base));
            }
            let list = tag.2 == LOG && tag.1.as_os_str().is_empty();
            *if list { &mut self.gutter.kept } else { &mut self.gutter.shown[k] } = got.map(|got| (tag, got));
        }
        !cancelled
    }

    /// Starts the gutter job `k` for `tag` on `text`, None past the caps, or for Alt-D on the disk text that the job
    /// reads after the path checks (`Some(None)`). True when that or a failed start cleared marks.
    pub fn gutter_start(&mut self, k: usize, tag: Tag, text: Option<Option<Arc<str>>>, pin: Option<Pin>) -> bool {
        let cur_pub = if tag.2 == 0 { self.diff_pubs } else { self.pubs };
        self.gutter.asked[k] = Some((tag.clone(), cur_pub));
        let clear = |g: &mut Gutter| g.shown[k].take().is_some();
        let (log, pin) = (pin.is_some(), pin.or_else(|| Some((self.source.clone()?, self.bind.clone()))));
        let (Some(text), Some((source, bind))) = (text, pin) else { return clear(&mut self.gutter) };
        let Ok(end) = Deadline::after(self.run_limit()) else { return clear(&mut self.gutter) };
        let (send, receive) = slow::once();
        let run_stop = Arc::new(AtomicBool::new(false));
        let (path, stop, rstop, mode) = (tag.1.clone(), self.stop.clone(), run_stop.clone(), tag.5 as u8);
        self.gutter.live.fetch_add(1, Ordering::AcqRel);
        let out = Out(self.gutter.live.clone());
        #[cfg(test)]
        let (gate, hook) = (self.gutter.starts.push(tag.clone()), std::mem::take(&mut self.gutter.hooks)).1;
        let base_key = (k == 0 && !log && text.is_some())
            .then(|| (source.clone(), bind.clone(), self.pubs, (tag.0, tag.1.clone(), tag.2, tag.3, tag.4, 0)));
        #[cfg(test)]
        let cached = base_key.as_ref().filter(|_| hook.0.is_none() && hook.1.is_none());
        #[cfg(not(test))]
        let cached = base_key.as_ref();
        let cached = cached.and_then(|key| self.gutter.base.as_ref().filter(|(k, _)| k == key).map(|(_, b)| b.clone()));
        // The permit goes after the last reap and before the wake of the result, also when no one takes it.
        let run = move || {
            #[cfg(test)]
            HOOK.with(|h| *h.borrow_mut() = hook);
            let out_val = if log {
                (peek((&source, &bind), path.as_os_str(), (end, &stop, &rstop)), None)
            } else {
                let (rows, refused) =
                    (text.is_none().then_some(mode), || "no diff: frn does not compare this path".into());
                let disk = || inside(&source.id.0, &path).ok_or_else(refused).map(|_| Arc::from(""));
                match text.map_or_else(disk, Ok) {
                    Ok(text) => {
                        match gutter((&source, &bind), (&path, text.as_bytes(), rows), cached, (end, &stop, &rstop)) {
                            Some((got, base)) => (Some(got), base_key.zip(base)),
                            None => (None, None),
                        }
                    }
                    Err(note) => (Some(Gut::Note(note)), None),
                }
            };
            #[cfg(test)]
            gate.iter().for_each(|gate| crate::tests::wait_if_held(gate));
            drop(out);
            send.send(out_val);
        };
        let Ok(_) = crate::input::spawn(run) else { return clear(&mut self.gutter) };
        self.gutter.run = Some((receive, end, run_stop, tag, false));
        false
    }

    /// The color of a row: its own mark, and for a closed folder the joined mark in and on it, with a conflict as
    /// Changed: purple if all its changes are staged, green if all are new, else yellow.
    pub fn mark(&self, path: &Path, closed_dir: bool) -> Option<Mark> {
        if closed_dir { self.shown(path, true, false).0 } else { self.marks.get(path).copied() }
    }

    /// The color and the letter of a tree row. A file shows its own letter, else a dim `↑`. A closed
    /// folder keeps its color, with a red `!` when it holds a conflict, else a dim `↑` when it holds an `↑` file
    /// and has no color. An open folder shows no letter.
    pub fn shown(&self, path: &Path, dir: bool, open: bool) -> (Option<Mark>, Option<Mark>) {
        let own = self.marks.get(path).copied();
        if dir && open {
            return (own, None);
        }
        let ahead = || {
            let a = self.ahead.as_ref()?;
            (a.paths.contains_key(path) || a.dirs.contains_key(path)).then_some(Mark::Ahead)
        };
        if !dir {
            return (own, own.or_else(ahead));
        }
        let joined = own.into_iter().chain(self.dirs.get(path).copied()).reduce(Mark::join);
        match joined {
            Some(m) => (Some(m.min(Mark::Changed)), joined.filter(|&m| m == Mark::Conflict)),
            None => (None, ahead()),
        }
    }
}

/// A folder with a conflict shows Conflict. Otherwise it shows New or Staged if every mark agrees, and Changed
/// for a mix. `mark` adds the folder's own mark. If the combined mark stays the same, its ancestors already
/// account for it and the walk can stop.
pub fn folders(root: &Path, marks: &Marks) -> Marks {
    let mut dirs: Marks = crate::new_map();
    for (path, &mark) in marks {
        // The folders above the mark only: a mark on a folder itself stays in `marks`.
        for dir in path.ancestors().skip(1) {
            match dirs.get_mut(dir) {
                Some(old) => {
                    let joined = old.join(mark);
                    if joined == *old {
                        break;
                    }
                    *old = joined;
                }
                // Only strict descendants can enter the map. An existing entry already passed this check.
                None if dir == root || !dir.starts_with(root) => break,
                None => drop(dirs.insert(dir.to_path_buf(), mark)),
            }
        }
    }
    dirs
}

/// The `-c` settings that stop a folder's own git config from making `git status` run programs: the fsmonitor hook,
/// and the filters of every driver that any config defines. frn runs git in each folder that it shows, also in a
/// downloaded one. A repo config can make the Git LFS driver of the user's own config start a program, so the drivers
/// of the global and system config are off too. Fails closed on any unparseable key, driver
/// name with `=`, or control character. Reads the `config --name-only -z` form: every name ends with a NUL, so output
/// without a final NUL (cut short) also fails closed.
pub fn safe_args(filters: &str) -> Option<Vec<String>> {
    let mut args = vec![
        "-c".to_string(),
        "core.fsmonitor=false".to_string(),
        "-c".to_string(),
        "protocol.allow=never".to_string(),
    ];
    if !filters.is_empty() {
        let mut seen = crate::new_set();
        for key in filters.strip_suffix('\0')?.split('\0') {
            if key.is_empty() || key.contains(char::is_control) {
                return None;
            }
            let (driver, var) = key.rsplit_once('.')?;
            let name = driver.strip_prefix("filter.")?;
            let var_ok = matches!(var.bytes().next(), Some(b) if b.is_ascii_alphabetic())
                && var.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
            if name.is_empty() || name.as_bytes().contains(&b'=') || !var_ok {
                return None;
            }
            if seen.insert(name) {
                args.reserve(8);
                for v in ["clean=", "smudge=", "process=", "required=false"] {
                    args.push("-c".to_string());
                    args.push([driver, ".", v].concat());
                }
            }
        }
    }
    Some(args)
}

/// The variables that git keeps, so that it reads the config of the user, each only when it is an absolute path: git
/// goes to the repo (`-C`) before it reads its config, so a relative path would make a file of the checkout the global
/// config of the user. frn trusts an absolute path from its launcher. git gets no other variable of
/// frn: a
/// loader variable such as `LD_PRELOAD` or `LD_LIBRARY_PATH` can make the loader map a file of the repo,
/// and a `GIT_*` variable can choose another repo, index or config (`GIT_DIR`, `GIT_INDEX_FILE`, `GIT_CONFIG_*`), for
/// example when frn is the editor of `git commit`.
const KEEP: [&str; 2] = ["HOME", "XDG_CONFIG_HOME"];

/// A value of a `KEEP` variable that git gets: only an absolute path.
pub fn kept(value: Option<OsString>) -> Option<OsString> {
    value.filter(|v| Path::new(v).is_absolute())
}

/// A git command in `root` that runs in the sandbox, with only the `KEEP` variables. GIT_NO_LAZY_FETCH keeps a
/// partial clone from going to the network. git starts in `/` and goes to `root` itself (`-C`), so the loader starts
/// with no folder of the repo as its working folder. The child is frn's until the time `end` (`arm`).
pub fn command(sandbox: &Arc<crate::sandbox::Sandbox>, root: &Path, end: Deadline) -> Command {
    let mut git = Command::new(sandbox.program());
    git.env_clear();
    for name in KEEP {
        if let Some(value) = kept(std::env::var_os(name)) {
            git.env(name, value);
        }
    }
    git.env("GIT_NO_LAZY_FETCH", "1").env("GIT_TERMINAL_PROMPT", "0").current_dir("/").arg("-C").arg(root);
    git.stdin(Stdio::null()).stderr(Stdio::null());
    let sandbox = sandbox.clone();
    // SAFETY: `enter` makes only the close_range, prctl and Landlock syscalls, which are safe between fork and exec.
    unsafe { arm_with(&mut git, end, monotonic, move || sandbox.enter()) };
    git
}

/// The deadline of a git run, in nanoseconds on CLOCK_MONOTONIC, the clock of `Instant`. frn reads the clock once,
/// when the run starts. frn and each git child of the run use this one value, so a pause between two reads of the
/// clock cannot move the deadline of the child. The child reads it with no allocation. `wake` is the
/// `Instant` of the deadline for the waits of the main loop only. frn reads it after the clock, so it is never before
/// the deadline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Deadline {
    ns: u64,
    wake: Instant,
}

impl Deadline {
    /// The time `limit` after now. A failed read of the clock is an error and not the time 0, so no run starts
    pub fn after(limit: Duration) -> std::io::Result<Deadline> {
        Deadline::after_with(limit, monotonic)
    }

    /// `after` with the clock `clock`, which a test can change.
    pub fn after_with(limit: Duration, clock: fn() -> std::io::Result<u64>) -> std::io::Result<Deadline> {
        let limit_ns = limit.as_secs().saturating_mul(1_000_000_000).saturating_add(u64::from(limit.subsec_nanos()));
        let ns = clock()?.saturating_add(limit_ns);
        Ok(Deadline { ns, wake: crate::slow::deadline(limit) })
    }

    /// The deadline at `ns` on the clock.
    #[cfg(test)]
    pub fn at(ns: u64) -> Deadline {
        let left = ns.saturating_sub(monotonic().unwrap_or(0));
        Deadline { ns, wake: crate::slow::deadline(Duration::from_nanos(left)) }
    }

    /// True when the deadline and the time `grace` after it have passed. A failed read of the clock counts as passed,
    /// so frn stops git then.
    pub fn passed_by(self, grace: Duration) -> bool {
        let grace = grace.as_secs().saturating_mul(1_000_000_000).saturating_add(u64::from(grace.subsec_nanos()));
        !monotonic().is_ok_and(|now| now < self.ns.saturating_add(grace))
    }

    /// The `Instant` of the time `grace` after the deadline, for a wait of the main loop.
    pub fn wake_at(self, grace: Duration) -> Instant {
        self.wake + grace
    }
}

/// Ties a child to frn and to the deadline `end`, from before the rest of its setup in the child.
/// Linux sends SIGKILL to the child when the thread of frn that started it ends, also when frn ends by a signal and
/// so does not run `quit`. Up to exec, an absolute timer of CLOCK_MONOTONIC sends SIGALRM at `end`, so a pause of the
/// child before or during its setup cannot move it, and the spawn of frn, which waits for that setup, ends at the
/// deadline. A deadline that passed fires at once. Linux deletes that timer at exec, so the last step
/// of the child is an alarm, which ends git at most one second after `end`, plus any pause between its read of the
/// clock and the alarm. frn stops git itself at the deadline too. The child reads the clock before its setup and
/// after it, and a child that reads a time at or after `end` does not start. A child whose parent
/// ended before the setting stops before exec. The parent-death signal and the alarm stay through `unshare` and exec,
/// so they hold for git itself, but not for the children of git. `spawn` keeps SIGALRM open up to exec
///. Linux ends the child when the signal comes, so a child in a kernel call that no signal stops, such as a
/// read from a dead mount, can end later, and the scheduler can add a short time.
#[cfg(test)]
pub fn arm(cmd: &mut Command, end: Deadline) -> &mut Command {
    // SAFETY: the setup does nothing.
    unsafe { arm_with(cmd, end, monotonic, || Ok(())) }
}

/// `arm` with the clock `clock`, which a test can change, and with the setup `setup` of the child between the two reads
/// of the clock. A failed read of the clock in the child stops the start of the child.
///
/// # Safety
///
/// `setup` runs between fork and exec, so it must make only calls that are safe there, as for `pre_exec`.
pub unsafe fn arm_with(
    cmd: &mut Command,
    end: Deadline,
    clock: fn() -> std::io::Result<u64>,
    mut setup: impl FnMut() -> std::io::Result<()> + Send + Sync + 'static,
) -> &mut Command {
    // SAFETY: getpid only reads the id of this process.
    let parent = unsafe { libc::getpid() };
    let hook = move || {
        // SAFETY: prctl, getppid, sigaction, sigemptyset, sigaddset, pthread_sigmask, timer_create, timer_settime and
        // clock_gettime take integers or live stack values. They are safe between fork and exec, and the errors
        // allocate nothing.
        unsafe {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(crate::fsio::os_err(libc::ESRCH));
            }
            let mut act: libc::sigaction = std::mem::zeroed();
            act.sa_sigaction = libc::SIG_DFL;
            if libc::sigaction(libc::SIGALRM, &act, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGALRM);
            let rc = libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
            if rc != 0 {
                return Err(crate::fsio::os_err(rc));
            }
            // The timer of the deadline comes before the first read of the clock.
            let mut event: libc::sigevent = std::mem::zeroed();
            event.sigev_notify = libc::SIGEV_SIGNAL;
            event.sigev_signo = libc::SIGALRM;
            let mut timer: libc::c_int = 0;
            if libc::syscall(libc::SYS_timer_create, libc::CLOCK_MONOTONIC, &raw mut event, &raw mut timer) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let ns = 1_000_000_000;
            let at = libc::timespec { tv_sec: (end.ns / ns) as libc::time_t, tv_nsec: (end.ns % ns) as libc::c_long };
            let when = libc::itimerspec { it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 }, it_value: at };
            let old = std::ptr::null_mut::<libc::itimerspec>();
            if libc::syscall(libc::SYS_timer_settime, timer, libc::TIMER_ABSTIME, &raw const when, old) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if clock()? >= end.ns {
                return Err(crate::fsio::os_err(libc::ETIME));
            }
        }
        setup()?;
        // The setup can end after the deadline, before the signal of the timer comes.
        let now = clock()?;
        if now >= end.ns {
            return Err(crate::fsio::os_err(libc::ETIME));
        }
        // Linux deletes the timer at exec, so the alarm holds for git itself. It rounds up to a whole second.
        let secs = (end.ns - now) / 1_000_000_000 + 1;
        // SAFETY: alarm takes an integer only, and is safe between fork and exec.
        unsafe { libc::alarm(u32::try_from(secs).unwrap_or(u32::MAX)) };
        Ok(())
    };
    // SAFETY: the hook makes only the calls above, and `setup` is safe there by the contract of this function.
    unsafe { cmd.pre_exec(hook) }
}

/// The time of CLOCK_MONOTONIC in nanoseconds, with one syscall and no allocation, so also between fork and exec. A
/// failed read is an error and not the time 0.
pub fn monotonic() -> std::io::Result<u64> {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a live timespec.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((ts.tv_sec as u64).saturating_mul(1_000_000_000).saturating_add(ts.tv_nsec as u64))
}

/// True when the run is over: its deadline passed, the clock cannot be read, or a stop came. A true answer stays in
/// `run_stop`, so a later read of the clock that works cannot let a run that was over give a result
pub fn over(end: Deadline, stop: &AtomicBool, run_stop: &AtomicBool) -> bool {
    over_with(end, stop, run_stop, monotonic)
}

/// `over` with the clock `clock`, which a test can change.
pub fn over_with(end: Deadline, stop: &AtomicBool, run_stop: &AtomicBool, clock: fn() -> std::io::Result<u64>) -> bool {
    left_with(end, stop, run_stop, clock).is_none()
}

/// The time to the deadline of the run, or None when the run is over (`over`), from one read of the clock `clock`.
/// None stays in `run_stop`, so a failed read that the output loop of git makes ends the run too
pub fn left_with(
    end: Deadline,
    stop: &AtomicBool,
    run_stop: &AtomicBool,
    clock: fn() -> std::io::Result<u64>,
) -> Option<Duration> {
    let left = if run_stop.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
        None
    } else {
        clock().ok().filter(|&now| now < end.ns).map(|now| Duration::from_nanos(end.ns - now))
    };
    if left.is_none() {
        run_stop.store(true, Ordering::Relaxed);
    }
    left
}

/// The fields of NUL-separated git output, as `split` gives them: a final NUL leaves an empty last field.
#[inline(never)]
pub fn nul_fields(out: &[u8]) -> impl Iterator<Item = &[u8]> {
    out.split(|&b| b == 0)
}

#[inline(never)]
pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The marks of the repo at `root`, or why git did not start or did not give its whole output, so that the tree keeps
/// the marks that it has. The git calls stop at the time `end` or when `stop` is set, and each takes
/// at most `cap` bytes of output. `known` is the top folder of the repo that the last run that worked found, and the
/// marks come with the top folder that this run found.
#[inline(never)]
fn status(
    root: &Path,
    known: Option<&Path>,
    end: Deadline,
    cap: u64,
    stop: &AtomicBool,
    run_stop: &AtomicBool,
) -> Result<Base, String> {
    // A run that is stopped or late makes no sandbox.
    if over(end, stop, run_stop) {
        return Ok(Base::default());
    }
    // With no sandbox, frn runs no git, so a repo that names a program cannot start it.
    let sandbox = match crate::sandbox::git() {
        Ok(sandbox) => sandbox,
        // No git gives no colors and no note.
        Err(None) => return Ok(Base::default()),
        Err(Some(why)) => return Err(format!("frn cannot make the sandbox of git: {why}")),
    };
    let failed = std::cell::Cell::new(None);
    let base = marks(&sandbox, root, known, end, cap, stop, run_stop, &failed);
    failed.take().map_or(Ok(base), Err)
}

/// The base result of `status`, with the top folder of the repo that `rev-parse` gave and frn checked. A git call
/// that cannot start, also when the sandbox setup in the child fails, or that does not give its whole output, puts why
/// in `failed`. The call for U does not: it gives U unknown.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn marks(
    sandbox: &Arc<crate::sandbox::Sandbox>,
    root: &Path,
    known: Option<&Path>,
    end: Deadline,
    cap: u64,
    stop: &AtomicBool,
    run_stop: &AtomicBool,
    failed: &std::cell::Cell<Option<String>>,
) -> Base {
    let cancelled = || over(end, stop, run_stop);
    // `--no-optional-locks` keeps frn from taking the index lock that the user's own git commands need.
    let run = |pre: &[OsString], args: &[&str], errors: bool| {
        if cancelled() {
            return None;
        }
        let mut git = command(sandbox, root, end);
        git.arg("--no-optional-locks").args(pre).args(args);
        if errors {
            git.stderr(Stdio::piped());
        }
        finish_with(git, end, stop, Some(run_stop), cap, monotonic).unwrap_or_else(|e| {
            failed.set(Some(e));
            None
        })
    };
    // A call that ends with a status that is not an answer puts why in `failed`, so the marks stay (`answer`).
    let call = |pre: &[OsString], args: &[&str], quiet: &dyn Fn(i32, &[u8]) -> bool| {
        let out = run(pre, args, args[0] == "rev-parse")?;
        answer(out, args[0], quiet).map_err(|e| failed.set(Some(e))).ok()
    };
    let to_os = |args: Vec<String>| args.into_iter().map(OsString::from).collect::<Vec<_>>();
    let Some(mut pre) = safe_args("").map(to_os) else { return Base::default() };
    // The status paths start at the top folder of the repo. git gives the folders from the top folder down to `root`,
    // so the top folder has the form of `root` and the marks have the paths of the tree rows. frn reads no path for
    // this, so a mount that does not answer cannot hold it. Status 128 is an answer of git only with its message
    // for a folder that is in no repo, or in a repo that git refuses, such as one of another user: no marks and no
    // note (`no_repo`). git ends with 128 for other fatal errors too, such as a `-C` to a folder that git cannot open
    // now or a broken config, and those are failures, so the marks stay. So is a search that finds no
    // repo where the last run found one whose `.git` is still there (`no_repo_now`).
    // In a shallow repo, U is unknown, as history that ends at the boundary can give wrong counts and paths.
    let rev_parse = ["rev-parse", "--show-prefix", "--show-toplevel", "--absolute-git-dir", "--is-shallow-repository"];
    let Some(Some(out)) = call(&pre, &rev_parse, &|code, errors| no_repo_now(code, errors, known)) else {
        return Base::default();
    };
    // Fail closed if a Linux path contains a literal newline (which shifts the four rev-parse lines).
    if !out.ends_with(b"\n") || out.iter().filter(|&&b| b == b'\n').count() != 4 {
        return Base::default();
    }
    // Keep the exact bytes of each line, so Linux folders with trailing spaces or a final CR keep their names.
    let mut lines = out.split(|&b| b == b'\n').map(os_path);
    let (Some(prefix), Some(top), Some(git_dir), Some(shallow)) =
        (lines.next(), lines.next(), lines.next(), lines.next())
    else {
        return Base::default();
    };
    // A.git in the opened folder can move the work tree above or outside it (core.worktree), and git would then read
    // files outside the folder. Verify both that `top.join(prefix)` matches `root` (blocks empty-prefix external
    // `core.worktree`) and that `git_dir` is not inside the opened folder when `up > 0`.
    let up = prefix.components().count();
    let k_root = crate::slow::key(root);
    let k_work = crate::slow::key(&top.join(prefix));
    let k_git = crate::slow::key(git_dir);
    let inside = k_git.starts_with(&k_work);
    let reported = top;
    let Some(top) = root.ancestors().nth(up).filter(|_| k_work == k_root && (up == 0 || !inside)) else {
        return Base::default();
    };
    // git skips a repo whose `objects` folder it cannot open now, and then finds the repo above it. So a repo above
    // the repo of the last run is a failure while that repo still has its `.git`, and the old colors stay
    if skips_known(top, known) {
        failed.set(Some("git found a repo above the one of the last run, whose .git is still there".into()));
        return Base::default();
    }
    // when `up > 0`, refuse if `root` or any folder strictly between `root` and `top` has its own `.git`
    // entry (closes the sibling-gitfile `core.worktree` escape where `git_dir` sits beside `root`, not inside it).
    if up > 0 && root.ancestors().take(up).any(has_git) {
        return Base::default();
    }
    // The next calls name the git folder and work tree that were just checked, so git does not search for `.git`
    // again. These are paths: a checkout that is replaced at the same path during the run can still give its own marks
    // and config.
    let bind = |name: &str, path: &Path| {
        let mut arg = OsString::from(name);
        arg.push(path);
        arg
    };
    let bound = [bind("--git-dir=", git_dir), bind("--work-tree=", top)];
    pre.extend(bound.iter().cloned());
    // Exit 1 means no filter drivers. Any other failure, or a name that is not UTF-8 or that frn cannot turn off, is a
    // failure: git status is not safe then, and the old colors stay. `-z` prevents
    // newline-splitting tricks in driver names.
    // The sandbox already stops any program that a filter names. Turning the filters off as well keeps git from
    // trying, and from reporting a failed filter as a change.
    match call(&pre, &["config", "--name-only", "-z", "--get-regexp", r"^filter\."], &|code, _| code == 1) {
        Some(Some(out)) => {
            let Some(args) = std::str::from_utf8(&out).ok().and_then(safe_args) else {
                failed.set(Some("git config gave a filter name that frn cannot turn off".into()));
                return Base::default();
            };
            pre = to_os(args);
            pre.extend(bound);
        }
        Some(None) => {}
        None => return Base::default(),
    }
    let args =
        ["status", "--porcelain=v2", "--branch", "--no-ahead-behind", "-z", "-uall", "--ignore-submodules=dirty"];
    let Some(Some(out)) = call(&pre, &args, &|_, _| false).filter(|_| !cancelled()) else { return Base::default() };
    let (marks, head, gone) = parse(top, &out);
    let dirs = folders(root, &marks);
    // The check is again after the folders, which can take long for a big repo.
    let timely = !cancelled();
    let mut base = Base { dirs, marks, gone, top: Some(top.into()), timely, ..Base::default() };
    // The bound source, before the call for U: frn's top folder is the one that git gave, and HEAD is an oid or unborn.
    let id = if head.unborn { Some(None) } else { head.oid.clone().map(Some) }.filter(|_| reported == top);
    (base.source, base.bind) = (id.map(|head| Source { id: (top.into(), git_dir.to_path_buf(), head) }), pre);
    let Some(oid) = head.oid.filter(|_| timely && head.upstream && shallow != Path::new("true")) else { return base };
    // `+0 -0`: U is HEAD. `+? -?`: the same binding and deadline resolve U, also when the marks then publish alone.
    // `@{upstream}` goes through the branch config to the full ref, so a tag or a branch with the same short name
    // cannot be U. It reads refs only.
    let up = match head.ab.as_slice() {
        b"+0 -0" => Some(oid.clone()),
        b"+? -?" => {
            let mut spec = OsString::from(OsStr::from_bytes(&head.name));
            spec.push("@{upstream}^{commit}");
            let mut git = command(sandbox, root, end);
            git.arg("--no-optional-locks")
                .args(&base.bind)
                .args(["rev-parse", "--verify", "-q", "--end-of-options"])
                .arg(spec);
            let out = finish_with(git, end, stop, Some(run_stop), cap, monotonic).ok().flatten();
            out.filter(|o| o.status.success()).and_then(|o| hex(o.stdout.strip_suffix(b"\n")?))
        }
        _ => None,
    };
    base.key = up.map(|up| (top.into(), oid, up));
    base
}

/// The work of an ahead run for K, with `-C top` and the binding of the base run: the paths from the top
/// folder whose net change against the merge base is not on the upstream, and their folders under `root`. It
/// names the oids of K, never a ref. None when the diff fails or comes late.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn ahead(
    root: &Path,
    (top, oid, up): &Key,
    bind: &[OsString],
    end: Deadline,
    cap: u64,
    stop: &AtomicBool,
    run_stop: &AtomicBool,
) -> Option<Ahead> {
    let sandbox = crate::sandbox::git().ok()?;
    let range = format!("{up}...{oid}");
    // A committed gitlink change counts. The paths are those of status: from the top folder, with no rename.
    let diff = [
        "diff",
        "--name-status",
        "-z",
        "--no-renames",
        "--no-relative",
        "--no-ext-diff",
        "--ignore-submodules=none",
        "-O/dev/null",
    ];
    let mut git = command(&sandbox, top, end);
    git.arg("--no-optional-locks").args(bind).args(diff).args(["--end-of-options", &range]);
    let out = finish_with(git, end, stop, Some(run_stop), cap, monotonic).ok()??;
    let out = out.status.success().then_some(out.stdout)?;
    let mut got = Ahead::default();
    if !out.is_empty() {
        // Each change gives its status, then its path. `D` is a path that the commits delete.
        let (mut paths, mut gone, mut items) = (crate::new_map(), crate::new_set(), nul_fields(&out));
        while let (Some(status), Some(path)) = (items.next(), items.next().map(|p| top.join(os_path(p)))) {
            gone.extend((status == b"D").then(|| path.clone()));
            paths.insert(path, Mark::Ahead);
        }
        let dirs = folders(root, &paths);
        if !over(end, stop, run_stop) {
            (got.paths, got.dirs, got.gone) = (paths, dirs, gone);
        }
    }
    (!over(end, stop, run_stop)).then_some(got)
}

/// The gutter of `path` with the text `text` against the bound HEAD, with one deadline. Off for a `filter`
/// attribute, None for a refused path, a failed or late call, output that frn does not take, or a diff past its caps.
/// With `rows`, the Alt-D view in that mode.
#[inline(never)]
fn gutter(
    s: (&Source, &[OsString]),
    f: (&Path, &[u8], Option<u8>),
    cached: Option<HeadBase>,
    r: (Deadline, &AtomicBool, &AtomicBool),
) -> Option<(Gut, Option<HeadBase>)> {
    let (((top, _, head), bind), (path, text, rows), (end, stop, run_stop)) = ((&s.0.id, s.1), f, r);
    let (cancelled, rel) = (|| over(end, stop, run_stop), inside(top, path)?);
    if let Some(base) = cached.filter(|_| rows.is_none()) {
        let got = match base {
            HeadBase::Off => Gut::Off,
            HeadBase::Empty => Gut::Marks(Default::default()),
            HeadBase::Blob(base) => Gut::Marks(crate::diff::hunks(&base, text, &cancelled)?),
        };
        return (!cancelled()).then_some((got, None));
    }
    let (raw, sandbox) = (rel.as_os_str(), crate::sandbox::git().ok()?);
    let run = |args: &[&str], tail: &[&OsStr], input: Option<std::fs::File>| {
        let mut git = command(&sandbox, top, end);
        git.args(bind).args(["--no-optional-locks", "--literal-pathspecs", "--no-replace-objects"]);
        _ = input.map(|input| git.stdin(input));
        #[cfg(test)]
        let hook = HOOK.with(|h| h.borrow_mut().1.take()).map(|i| git.args(["hash-object", "--stdin"]).stdin(i));
        #[cfg(test)]
        let (args, tail) = if hook.is_some() { (&[][..], &[][..]) } else { (args, tail) };
        git.args(args).args(tail);
        finish_with(git, end, stop, Some(run_stop), crate::diff::BYTES as u64, monotonic)?.ok_or_else(String::new)
    };
    let call =
        |args: &[&str], tail: &[&OsStr]| run(args, tail, None).ok().filter(|o| o.status.success()).map(|o| o.stdout);
    // Each item ends with a NUL, and they come in threes: the path, an attribute and its value.
    let (attrs, mut off) = (call(&["check-attr", "-z", "--all", "--"], &[raw])?, false);
    let mut items = nul_fields(&attrs);
    loop {
        match (items.next(), items.next(), items.next()) {
            (Some(b""), None, None) => break,
            (Some(name), Some(attr), Some(_)) if name == raw.as_bytes() => off |= attr == b"filter",
            _ => return None,
        }
    }
    if off {
        return (!cancelled()).then_some((Gut::Off, rows.is_none().then_some(HeadBase::Off)));
    }
    if let Some(mode) = rows {
        return crate::stage::view(&run, top, raw, mode, &cancelled).map(|g| (g, None));
    }
    // After `--end-of-options`, ls-tree takes `--` as a path, so none comes before the path.
    let list = match head {
        Some(oid) => call(&["ls-tree", "-z", "--full-tree", "--end-of-options", oid], &[raw])?,
        None => Vec::new(),
    };
    // A file not in HEAD gets no marks, since its `U` already says it is new; Alt-D still shows it.
    if list.is_empty() {
        return (!cancelled()).then(|| (Gut::Marks(Default::default()), Some(HeadBase::Empty)));
    }
    let base: Arc<[u8]> = {
        let entry = list.strip_suffix(b"\0").filter(|entry| !entry.contains(&0))?;
        let tab = entry.iter().position(|&b| b == b'\t')?;
        let mut meta = entry[..tab].split(|&b| b == b' ');
        let (mode, kind, blob) = (meta.next()?, meta.next()?, hex(meta.next()?)?);
        let blob_ok = matches!(mode, b"100644" | b"100755") && kind == b"blob" && meta.next().is_none();
        if !blob_ok || entry[tab + 1..] != *raw.as_bytes() {
            return None;
        }
        let mut at = OsString::from("--path=");
        at.push(raw);
        call(&["cat-file", "--filters"], &[&at, "--end-of-options".as_ref(), blob.as_ref()])?.into()
    };
    let hunks = crate::diff::hunks(&base, text, &cancelled)?;
    (!cancelled()).then_some((Gut::Marks(hunks), Some(HeadBase::Blob(base))))
}

/// The most commits that Alt-L lists: git gives 1000 in well under 0.1 s.
const LOG_MAX: usize = 1000;

/// An Alt-L read at the pinned top folder with the pinned binding: with no `oid`, `log` of the last 1001 commits
/// from the pinned HEAD under 1 MiB (the last one only tells that there are more), else `show` of `oid` with its stat
/// and first-parent patch under 2 MiB.
#[inline(never)]
fn peek(p: (&Source, &[OsString]), oid: &OsStr, r: (Deadline, &AtomicBool, &AtomicBool)) -> Option<Gut> {
    let ((top, _, head), (end, stop, run_stop), list) = (&p.0.id, r, oid.is_empty());
    let rev = if list { head.as_deref().map(OsStr::new) } else { Some(oid) };
    let Some(rev) = rev else { return Some(Gut::Note("No commits".into())) };
    let mut git = command(&crate::sandbox::git().ok()?, top, end);
    git.args(["--no-pager", "--no-replace-objects"]).args(p.1).arg(["show", "log"][usize::from(list)]);
    git.args(["--root", "--no-color", "--no-notes", "--no-decorate", "--no-show-signature", "--encoding=UTF-8"]);
    let show = ["--stat", "-p", "--no-ext-diff", "--no-textconv", "--diff-merges=first-parent", "--no-relative"];
    git.args(if list { &["-n", "1001", "-z", "--no-patch"][..] } else { &show });
    git.arg(["--format=medium", "--format=%H%x00%s"][usize::from(list)]).arg("--end-of-options").arg(rev).arg("--");
    let cap = if list { 1 << 20 } else { crate::diff::BYTES as u64 };
    peek_rows(finish_with(git, end, stop, Some(run_stop), cap, monotonic), list)
}

/// The rows of an ended Alt-L read. Only a success parses. A failure, a cap or a list that is not whole pairs of
/// an OID of 40 or 64 hex digits and a subject, each ended by a NUL, is a note. None when late or stopped.
pub fn peek_rows(got: Result<Option<Output>, String>, list: bool) -> Option<Gut> {
    let what = ["show", "log"][usize::from(list)];
    let out = match got.and_then(|out| out.map(|out| answer(out, what, &|_, _| false)).transpose()) {
        Ok(out) => out.flatten()?,
        Err(why) => return Some(Gut::Note(format!("no {what}: {why}"))),
    };
    if !list {
        let sign = |l: &str| l.chars().next().filter(|c| matches!(c, '@' | '+' | '-')).unwrap_or(' ');
        // A row keeps its CR, so a CRLF change shows it as the Alt-D view does.
        let text = String::from_utf8_lossy(&out);
        let mut rows = Vec::new();
        for l in text.split_terminator('\n') {
            rows.push((sign(l), None, None, l.into()));
        }
        return Some(Gut::Rows(rows, 0, Default::default()));
    }
    let (mut rows, mut oids) = (Vec::new(), Vec::new());
    let malformed = || Gut::Note("no log: git gave a list that frn does not take".into());
    if let Some(o) = out.strip_suffix(b"\0") {
        let mut items = nul_fields(o);
        while let Some(id) = items.next() {
            let Some((oid, subject)) = hex(id).zip(items.next()) else { return Some(malformed()) };
            rows.push((
                ' ',
                None,
                None,
                format!("{} {}", crate::text::str_to(&oid, 7), String::from_utf8_lossy(subject)),
            ));
            oids.push(oid);
        }
    }
    let more = rows.len() > LOG_MAX;
    _ = (rows.truncate(LOG_MAX), oids.truncate(LOG_MAX));
    Some(if rows.is_empty() { malformed() } else { Gut::Log(rows, oids, more) })
}

/// The path of `path` from the top folder `top`, when each folder on the way is a real folder with no `.git` in it,
/// and the file is a regular file or missing, also under a missing folder. None for any other path or a `.git`.
pub fn inside(top: &Path, path: &Path) -> Option<PathBuf> {
    let rel = path.strip_prefix(top).ok()?;
    let (mut at, n) = (top.to_path_buf(), rel.components().count());
    let missing = |e: std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    for (i, part) in rel.components().enumerate() {
        let std::path::Component::Normal(name) = part else { return None };
        at.push(name);
        let ok = match at.symlink_metadata() {
            Ok(meta) if i + 1 < n => meta.is_dir() && at.join(".git").symlink_metadata().is_err_and(missing),
            got => got.map_or_else(missing, |meta| meta.is_file()),
        };
        if name == ".git" || !ok {
            return None;
        }
    }
    (n > 0).then(|| rel.to_path_buf())
}

/// A rewound anonymous file with `bytes`, as the stdin of git: no write waits for a reader.
pub fn stdin_of(bytes: &[u8]) -> Result<std::fs::File, String> {
    use std::io::{Seek as _, Write as _};
    // SAFETY: the name is a C string, and the new descriptor goes to the file that owns it.
    let mut file = match unsafe { libc::memfd_create(c"frn".as_ptr(), libc::MFD_CLOEXEC) } {
        -1 => return Err(std::io::Error::last_os_error().to_string()),
        fd => unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd) },
    };
    file.write_all(bytes).and_then(|_| file.rewind()).map(|_| file).map_err(|e| e.to_string())
}

/// For the tests: the reap gate of a gutter job, a one-shot for its git child's pidfd, and stdin for `hash-object`.
#[cfg(test)]
type Hook = (Option<(PathBuf, std::sync::mpsc::Sender<std::os::fd::OwnedFd>)>, Option<std::os::fd::OwnedFd>);
#[cfg(test)]
thread_local! {
    pub(crate) static HOOK: std::cell::RefCell<Hook> = const { std::cell::RefCell::new((None, None)) };
}

/// The output of a git call `what` that ran to its end. Ok(Some) on success. Ok(None) when `quiet` takes the status
/// and the error output, as an answer of git and not a failure. Any other status is a failure: a loader that cannot
/// map a library ends with 127 after exec, and a repo with a broken index ends `status` with 128.
pub fn answer(out: Output, what: &str, quiet: &dyn Fn(i32, &[u8]) -> bool) -> Result<Option<Vec<u8>>, String> {
    match out.status.code() {
        _ if out.status.success() => Ok(Some(out.stdout)),
        Some(code) if quiet(code, &out.stderr) => Ok(None),
        Some(code) => Err(format!("git {what} ended with status {code}")),
        None => Err(format!("git {what} ended with {}", out.status)),
    }
}

/// True for the answer of `rev-parse` for a folder in no repo, or for a repo that git refuses as one of another user:
/// status 128, and the message of git for it as the one fatal line of the error output. Only the exact forms count: a
/// search that ends at the root or at a mount point, and a refused owner. A `.git` file that names a git folder that
/// git cannot open now, such as a linked work tree on a disk that is not mounted, gives `not a git repository: <path>`
/// in some versions of git, and that is a failure, so the old colors stay. git gets no locale variable
/// (`KEEP`), so it gives these messages untranslated. git ends after its first fatal message, so a second line that
/// starts with `fatal:` comes from a name with a newline in it, such as the file of a broken config. That output, and
/// one of `ERRORS_CAP` bytes or more, is not clear, so it is a failure and the old colors stay. git
/// writes a fatal message from a buffer of 4096 bytes, with a newline at its end also when it cut the message, so an
/// output of that size can be a cut message.
pub fn no_repo(code: i32, errors: &[u8]) -> bool {
    if code != 128 || errors.len() >= ERRORS_CAP {
        return false;
    }
    let mut one: Option<&[u8]> = None;
    for line in errors.split(|&b| b == b'\n') {
        if line.starts_with(b"fatal:") {
            if one.is_some() {
                return false;
            }
            one = Some(line);
        }
    }
    match one {
        Some(line) => {
            line == b"fatal: not a git repository (or any of the parent directories): .git"
                || (line.starts_with(b"fatal: not a git repository (or any parent up to mount point ")
                    && line.ends_with(b")"))
                || refused(line).is_some()
        }
        None => false,
    }
}

/// The start of the message of git for a repo that it refuses as one of another user.
const DUBIOUS: &[u8] = b"fatal: detected dubious ownership in repository at '";

/// The path in the line `line` of git for a repo that it refuses as one of another user, when the line has the whole
/// form: the start, a full path, and the closing quote. A line that git cut, or a path that is not full, gives none,
/// so the search is a failure and the old colors stay.
fn refused(line: &[u8]) -> Option<&[u8]> {
    line.strip_prefix(DUBIOUS)?.strip_suffix(b"'").filter(|path| path.starts_with(b"/"))
}

/// True when git prints the path `path` in its message with the same bytes, and the path cannot end the quote of the
/// line early. git turns each control byte but a tab and a newline into `?`, and a newline or a quote in a path can end
/// the line or the quote. So the path has no control byte but a tab, no `?` and no quote.
fn plain(path: &[u8]) -> bool {
    !path.iter().any(|&b| (b.is_ascii_control() && b != b'\t') || b == b'?' || b == b'\'')
}

/// `no_repo` for a root whose repo had the top folder `known` in the last run that worked. A search that finds no repo
/// while `known` still has its `.git` entry is a failure, so the old colors stay: git also finds no repo when it
/// cannot open the `objects` folder of one now. A `.git` entry that frn cannot look at counts as
/// there. While it is there, only a refusal of `known` itself as one of another user stays an answer. git can refuse
/// a repo above `known` after it skipped `known`, so a refusal of another folder, or of a folder that frn cannot read
/// from the message, is a failure too. A refusal names `known` only with the same bytes, and only
/// for a `plain` path: git can print two paths the same, and a refusal that names another path stays a failure
///. The last line must then be the hint of git for that path too (`hinted`). A refusal of `known`
/// itself is an answer with or without its `.git`, so frn makes no look then. frn looks only after the answer, on
/// the worker.
pub fn no_repo_now(code: i32, errors: &[u8], known: Option<&Path>) -> bool {
    no_repo_with(code, errors, known, has_git)
}

/// `no_repo_now` with the look `there` for the `.git` entry of `known` (`has_git`), which a test can choose, so it can
/// match fixed paths with any temp folder.
pub fn no_repo_with(code: i32, errors: &[u8], known: Option<&Path>, there: impl Fn(&Path) -> bool) -> bool {
    if !no_repo(code, errors) {
        return false;
    }
    let Some(known) = known else { return true };
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(known.as_os_str());
    (plain(bytes) && refused_at(errors) == Some(bytes) && hinted(errors, bytes)) || !there(known)
}

/// True when `errors` ends with the hint of git for the `plain` path `path` and its newline: `git config --global --add
/// safe.directory` and the path as git quotes it for a shell, in quotes with `'\''` and `'\!'` for a quote and a `!`
/// when it has a byte other than a letter, a digit and `+,-./:=@_^` (`sq_quote_buf_pretty` of git). git prints the path
/// in the first line and in this hint. The path of another folder with a quote and a newline in it can make the first
/// line name `path`, but then the last line comes from the end of that path after a quote, and it is no hint for a
/// `plain` path.
fn hinted(errors: &[u8], path: &[u8]) -> bool {
    let mut hint = b"\n\tgit config --global --add safe.directory ".to_vec();
    if path.iter().all(|b| b.is_ascii_alphanumeric() || b"+,-./:=@_^".contains(b)) {
        hint.extend_from_slice(path);
    } else {
        hint.push(b'\'');
        for &b in path {
            if b == b'\'' || b == b'!' {
                hint.extend_from_slice(&[b'\'', b'\\', b, b'\'']);
            } else {
                hint.push(b);
            }
        }
        hint.push(b'\'');
    }
    hint.push(b'\n');
    errors.ends_with(&hint)
}

/// The path of the repo that git refused as one of another user, as its one fatal line names it (`refused`).
fn refused_at(errors: &[u8]) -> Option<&[u8]> {
    errors.split(|&b| b == b'\n').find_map(refused)
}

/// True when the folder `top` has its `.git` entry. An entry that frn cannot look at counts as there.
fn has_git(top: &Path) -> bool {
    !matches!(top.join(".git").symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// True when the repo that git found, with the top folder `top`, is above the repo of the last run that worked, with
/// the top folder `known`, while `known` still has its `.git` entry. A closer repo, the same repo,
/// and a repo above a folder whose `.git` is gone are no skip. frn looks only after the answer, on the worker.
pub fn skips_known(top: &Path, known: Option<&Path>) -> bool {
    known.is_some_and(|known| known != top && known.starts_with(top) && has_git(known))
}

/// The most bytes of error output that frn keeps from git. An output of this size or more is not clear (`no_repo`),
/// so frn keeps no byte more, but it still reads the pipe to its end.
pub const ERRORS_CAP: usize = 4 << 10;

/// The error output of a git call that asks for it. frn reads it without a wait, in the same loop as the output, and
/// drops what is over the cap, so git cannot wait in a write to a full pipe of errors. frn does not
/// wait for the end of the pipe, which a child of git can keep open.
struct Errors {
    pipe: Option<std::fs::File>,
    got: Vec<u8>,
    /// True when frn could not set up the pipe or read from it, so `got` can be a part only.
    broken: bool,
}

impl Errors {
    fn of(pipe: Option<std::fs::File>) -> Errors {
        let asked = pipe.is_some();
        let pipe = pipe.filter(|pipe| {
            let fd = pipe.as_raw_fd();
            // SAFETY: fcntl on the live fd of the pipe, with integer arguments. Each call is checked by itself.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
            }
        });
        let broken = asked && pipe.is_none();
        Errors { pipe, got: Vec::new(), broken }
    }

    /// The fd for a poll, or -1, which poll skips.
    fn fd(&self) -> i32 {
        self.pipe.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }

    /// Reads what the pipe holds now, at most 64 chunks in one call. The end of the pipe or an error closes it, and an
    /// error marks the output as `broken`.
    fn drain(&mut self) {
        let fd = self.fd();
        if fd < 0 {
            return;
        }
        let mut chunk = [0u8; 4096];
        for _ in 0..64 {
            // SAFETY: `chunk` is writable storage of `chunk.len()` bytes, and `fd` is the open pipe of `self`.
            let n = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            if n > 0 {
                let room = ERRORS_CAP.saturating_sub(self.got.len());
                self.got.extend_from_slice(&chunk[..(n as usize).min(room)]);
                continue;
            }
            if n < 0 {
                match std::io::Error::last_os_error().kind() {
                    std::io::ErrorKind::Interrupted => continue,
                    std::io::ErrorKind::WouldBlock => return,
                    _ => self.broken = true,
                }
            }
            // The end of the pipe, or an error: a poll would else see the pipe as ready again and again.
            self.pipe = None;
            return;
        }
    }
}

/// Runs `cmd` to its end. When the time `end` passes or `stop` is set first, frn stops the child and gives None, so
/// no part of its output is used. None also when the command cannot start.
#[cfg(test)]
pub fn finish(cmd: Command, end: Deadline, stop: &AtomicBool) -> Option<Output> {
    finish_capped(cmd, end, stop, OUTPUT_CAP).ok().flatten()
}

/// `finish` with the cap `cap`, and why a command did not start or did not give its whole output.
#[cfg(test)]
pub fn finish_capped(cmd: Command, end: Deadline, stop: &AtomicBool, cap: u64) -> Result<Option<Output>, String> {
    finish_with(cmd, end, stop, Some(&AtomicBool::new(false)), cap, monotonic)
}

/// `finish_capped` with the run stop `run_stop` and the clock `clock`, which a test can change.
#[cfg(test)]
pub fn finish_clocked(
    cmd: Command,
    end: Deadline,
    stop: &AtomicBool,
    run_stop: &AtomicBool,
    cap: u64,
    clock: fn() -> std::io::Result<u64>,
) -> Result<Option<Output>, String> {
    finish_with(cmd, end, stop, Some(run_stop), cap, clock)
}

/// The roots that tests register, each with the subcommand of each git command in it that `finish_with` gets, also
/// one that then fails or does not start. Other commands are not kept.
#[cfg(test)]
pub static STARTED: std::sync::Mutex<Vec<(PathBuf, Vec<String>)>> = std::sync::Mutex::new(Vec::new());

/// Puts the `-C` folder and the subcommand of `cmd` in `STARTED`. The subcommand is the first word that is not an
/// option and not the value of a `-C` or `-c`.
#[cfg(test)]
fn note_started(cmd: &Command) {
    let (mut args, mut dir) = (cmd.get_args(), PathBuf::new());
    while let Some(arg) = args.next().map(|a| a.to_string_lossy()) {
        match &*arg {
            "-C" => dir = args.next().map(PathBuf::from).unwrap_or_default(),
            "-c" => _ = args.next(),
            option if option.starts_with('-') => {}
            sub => {
                let mut started = STARTED.lock().unwrap();
                return started.iter_mut().filter(|r| dir.starts_with(&r.0)).for_each(|r| r.1.push(sub.into()));
            }
        }
    }
}

/// `finish`, with why a command did not start or did not give its whole output.
pub fn finish_with(
    mut cmd: Command,
    end: Deadline,
    stop: &AtomicBool,
    run_stop: Option<&AtomicBool>,
    cap: u64,
    clock: fn() -> std::io::Result<u64>,
) -> Result<Option<Output>, String> {
    #[cfg(test)]
    note_started(&cmd);
    let (write, alone) = (run_stop.is_none(), AtomicBool::new(false));
    let run_stop = run_stop.unwrap_or(&alone);
    // One read of the clock gives both the end of the run and the time to its deadline.
    let left = || left_with(end, stop, run_stop, clock);
    let stopped = || left().is_none();
    if stopped() {
        return Ok(None);
    }
    // frn starts no git that it could not stop.
    let ticket = crate::kill::Ticket::take();
    if !ticket.kept() {
        return Err("frn cannot stop git, as Linux could reap its children by itself".into());
    }
    let mut child = match spawn(&mut cmd) {
        Ok(child) => child,
        Err(e) => return not_started(&e, &stopped),
    };
    let mut owned = ticket.own(child.id());
    // With no pidfd, frn stops git through the guard and reaps it by its id, as its only reaper, and the call fails.
    let bound = match Bound::of(child.id()) {
        Ok(bound) => bound,
        // A commit (no run stop) keeps its git, and frn, its only reaper, waits for it by its id.
        Err(_) if write => Bound::Pid(child.id()),
        Err(e) => {
            stop_child(&Bound::Pid(child.id()), &mut owned, Reap::Owed);
            return Err(format!("frn cannot hold git by a pidfd: {e}"));
        }
    };
    #[cfg(test)]
    if let (Some((_, ack)), Bound::Fd(fd)) = (HOOK.with(|h| h.borrow().0.clone()), &bound) {
        let _ = ack.send(fd.try_clone().unwrap());
    }
    wait_for(&mut child, &bound, &mut owned, cap, &left)
}

/// The result of a spawn that failed with `e`. A child that read a time at or after the deadline gives ETIME and does
/// not start. The run is then late, as when frn sees the deadline itself, and not a failure.
/// frn takes ETIME as late only when its own check `stopped` shows that the run is over, and that check keeps the
/// run over. Any other ETIME, such as one that a host policy gives for a call of the setup, is a failure, so the
/// marks stay.
pub fn not_started(e: &std::io::Error, stopped: &dyn Fn() -> bool) -> Result<Option<Output>, String> {
    if e.raw_os_error() == Some(libc::ETIME) && stopped() {
        return Ok(None);
    }
    Err(format!("git did not start in its sandbox: {e}"))
}

/// The most bytes of output that frn takes from one git call.
pub const OUTPUT_CAP: u64 = 64 << 20;

/// The output of a started `child`, None when the run is over first (`left`), or why there is no whole output: more
/// than `cap` bytes, a failed read, or a child that a signal ended before frn stopped it, such as one whose setup
/// failed. Each way stops the child.
#[inline(never)]
fn wait_for(
    child: &mut Child,
    bound: &Bound,
    owned: &mut crate::kill::Owned,
    cap: u64,
    left: &dyn Fn() -> Option<Duration>,
) -> Result<Option<Output>, String> {
    let stopped = || left().is_none();
    // This thread reads the output itself, with a poll of at most 20 ms between checks of `stopped`, so a full pipe
    // cannot stop the child. No reader outlives the run, also when a process that left the group of git keeps the pipe
    // open. More than `cap` bytes stops the child, so a huge listing cannot take all memory
    let Some(mut out) = child.stdout.take() else {
        stop_child(bound, owned, Reap::Owed);
        return Err("frn has no pipe for the output of git".into());
    };
    // The error output, for a call that asks for it, is read in the same loop (`Errors`).
    let mut errors = Errors::of(child.stderr.take());
    let unread = |e: std::io::Error| Err(format!("frn could not read the output of git: {e}"));
    let mut stdout = Vec::new();
    let mut chunk = vec![0u8; 64 << 10];
    let mut reap = Reap::Owed;
    let result = loop {
        let Some(rest) = left() else { break Ok(None) };
        let step = rest.min(Duration::from_millis(20));
        let has_output = match ready([out.as_raw_fd(), errors.fd()], step) {
            Ok([has_output, _]) => has_output,
            Err(e) => break unread(e),
        };
        errors.drain();
        if !has_output {
            continue;
        }
        match out.read(&mut chunk) {
            Ok(0) => {
                break exit_of(bound, owned, &mut reap, std::mem::take(&mut stdout), &stopped, &mut || errors.drain());
            }
            Ok(n) if (stdout.len() + n) as u64 > cap => {
                let limit = if cap >= 1 << 20 { format!("{} MiB", cap >> 20) } else { format!("{cap} bytes") };
                break Err(format!("git gave more output than frn takes ({limit})"));
            }
            Ok(n) => stdout.extend_from_slice(crate::text::slice_to(&chunk, n)),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => break unread(e),
        }
    };
    drop(out);
    // After the reap, frn does not own git any more, so this sends nothing.
    stop_child(bound, owned, reap);
    errors.drain();
    let mut result = result;
    if let Ok(Some(output)) = &mut result {
        // A call that did not succeed, with error output that frn could not read whole, is a failure: `quiet` would
        // see a part only.
        if errors.broken && !output.status.success() {
            return Err("frn could not read the error output of git".into());
        }
        output.stderr = errors.got;
    }
    result
}

/// Who still has to reap git. `Owed`: frn, as no wait has shown its end yet. `Ended`: frn, after a check showed the
/// end of git and frn chose that end over a stop, so git gets no signal, only its reap: its group can still hold a
/// child of git. `Done`: frn reaped it. `Gone`: a wait gave ECHILD. Another reaper can have
/// taken git, and a later process can have its id then, but a host policy can give ECHILD too. So the id of git gets
/// no signal and no wait, and the pidfd still gets its reap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reap {
    Owed,
    Ended,
    Done,
    Gone,
}

/// The `Reap` after a wait or a check of git. ECHILD makes the id of git unsure (`Reap::Gone`). Any other error
/// proves nothing, so frn still has to reap git.
pub fn settle(waited: Result<(), &std::io::Error>) -> Reap {
    match waited {
        Ok(()) => Reap::Done,
        Err(e) if e.raw_os_error() == Some(libc::ECHILD) => Reap::Gone,
        Err(_) => Reap::Owed,
    }
}

/// How frn names its git child in its checks and waits. A pidfd names the one process that had the id when frn
/// opened it: a check through it gives ECHILD after another reaper took that process, and no wait through it can reap
/// another process that got its id. frn opens it from the id after the spawn, and the guard of
/// `kill.rs` sends by the id, so the pidfd and the signals reach git only because frn is the only reaper of its
/// children (`kill::Ticket`): no code of frn waits for any child (`tests::signals::no_code_waits_for_any_child`). frn makes
/// no claim for a child that another reaper can take. `Pid` names git by its id, only for the stop
/// after a failed `pidfd_open`.
pub enum Bound {
    Fd(std::os::fd::OwnedFd),
    Pid(u32),
}

impl Bound {
    /// The pidfd of the child `id`, which frn takes right after the spawn. frn is the only reaper of its children
    /// (`kill::Ticket`), so the id is still that of git then, also when git ended.
    pub fn of(id: u32) -> std::io::Result<Bound> {
        let pid = libc::pid_t::try_from(id).map_err(|_| crate::fsio::os_err(libc::EINVAL))?;
        // SAFETY: pidfd_open takes integers only.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: pidfd_open gave a new descriptor, which nothing else owns.
        Ok(Bound::Fd(unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd as i32) }))
    }

    /// `waitid` for git with WEXITED and `flags`: the status when git ended, None when WNOHANG finds it running.
    fn wait(&self, flags: libc::c_int) -> std::io::Result<Option<ExitStatus>> {
        let (kind, id) = match self {
            Bound::Fd(fd) => (libc::P_PIDFD, fd.as_raw_fd() as libc::id_t),
            Bound::Pid(id) => (libc::P_PID, *id as libc::id_t),
        };
        // An EINTR gets a bounded number of tries.
        let (pid, status, code) = crate::sandbox::retried(crate::sandbox::Call::Waitid, || {
            // SAFETY: an all-zero siginfo_t is valid storage, which waitid fills. `si_pid` and `si_status` read the
            // fields of the child that waitid set, and `si_pid` gives 0 when no child changed.
            let (rc, pid, status, code) = unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                let rc = libc::waitid(kind, id, &raw mut info, libc::WEXITED | flags);
                (rc, info.si_pid(), info.si_status(), info.si_code)
            };
            if rc == 0 { Ok((pid, status, code)) } else { Err(std::io::Error::last_os_error()) }
        })?;
        if pid == 0 {
            return Ok(None);
        }
        // The wait status of the end, as `waitpid` gives it.
        let raw = match code {
            libc::CLD_EXITED => (status & 0xff) << 8,
            libc::CLD_KILLED => status & 0x7f,
            libc::CLD_DUMPED => (status & 0x7f) | 0x80,
            _ => return Err(std::io::Error::other("waitid gave no end of git")),
        };
        Ok(Some(ExitStatus::from_raw(raw)))
    }

    /// True when git ended. WNOWAIT leaves the reap to frn.
    pub fn exited(&self) -> std::io::Result<bool> {
        self.wait(libc::WNOHANG | libc::WNOWAIT).map(|status| status.is_some())
    }

    /// Reaps git when it ended. None when it still runs.
    pub fn reap_now(&self) -> std::io::Result<Option<ExitStatus>> {
        // A reap while the thread ends can come after HOOK is gone: then no gate holds it.
        #[cfg(test)]
        HOOK.try_with(|h| h.borrow().0.as_ref().map(|r| r.0.clone()))
            .ok()
            .flatten()
            .inspect(|gate| crate::tests::wait_if_held(gate));
        self.wait(libc::WNOHANG)
    }

    /// What the pidfd shows of git, with no wait (`Held`). frn asks only after a check or a wait through the pidfd
    /// failed, so the read of `/proc` comes only then. By the id, nothing shows.
    pub fn hold(&self) -> Held {
        let Bound::Fd(fd) = self else { return Held::Unknown };
        let fd = fd.as_raw_fd();
        let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: poll reads and writes one live pollfd, and the time 0 makes it return at once.
        let rc = unsafe { libc::poll(&raw mut poll, 1, 0) };
        let revents = if rc >= 0 { Some(poll.revents) } else { None };
        held_from(revents, || fdinfo(fd))
    }
}

/// The most read calls for the fdinfo of a pidfd, also the calls that give EINTR, and its most bytes. Linux writes a
/// few short lines there, so a file that needs more is not the one that frn reads. These limits count
/// calls and bytes, and give no time: one call takes the time that the kernel takes for it.
pub const INFO_TRIES: u32 = 4;
pub const INFO_CAP: usize = 1024;

/// The fdinfo of the pidfd `fd`, or None when frn cannot read all of it with one open, `INFO_TRIES` reads and
/// `INFO_CAP` bytes. The open of std and its reads try again after each EINTR with no end, so a host policy that
/// gives EINTR again and again would keep the caller there with the lock of the check children.
/// frn takes `/proc` as the procfs of Linux: the fdinfo has meaning only when it comes from the kernel for this
/// pidfd. A host that mounts other files there is not supported. The read stops at the first whole line `Pid:`
/// (`pid_line`), the line that `held_from` reads, so a later call that fails cannot lose it, and that whole line is
/// enough. Only whole lines go to `held_from`.
fn fdinfo(fd: std::os::fd::RawFd) -> Option<String> {
    use std::os::fd::{FromRawFd, OwnedFd};
    let path = std::ffi::CString::new(format!("/proc/self/fdinfo/{fd}")).ok()?;
    // SAFETY: `path` is a live C string, and the call makes no new try after EINTR.
    let file = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if file < 0 {
        return None;
    }
    // SAFETY: the open gave this fd, and nothing else owns it.
    let file = unsafe { OwnedFd::from_raw_fd(file) };
    let mut buf = [0u8; INFO_CAP];
    let read = |part: &mut [u8]| {
        // SAFETY: reads at most `part.len()` bytes into the live slice `part`.
        let rc = unsafe { libc::read(file.as_raw_fd(), part.as_mut_ptr().cast(), part.len()) };
        if rc >= 0 { Ok(rc as usize) } else { Err(std::io::Error::last_os_error()) }
    };
    let got = read_capped(read, &mut buf, INFO_TRIES, pid_line)?;
    whole_lines(crate::text::slice_to(&buf, got))
}

/// The whole lines of `bytes`, each with its newline, as text, or None when they are not UTF-8. A last line with no
/// newline is not whole, as Linux ends each line of an fdinfo with one.
pub fn whole_lines(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().rposition(|&byte| byte == b'\n').map_or(0, |at| at + 1);
    String::from_utf8(bytes[..end].to_vec()).ok()
}

/// Reads with `read` into `buf` until its end, or until `done` holds for the bytes so far, with at most `tries`
/// calls, also the calls that give EINTR. Gives the count of bytes, or None when the calls or the room run out first,
/// or when a call fails first.
pub fn read_capped(
    mut read: impl FnMut(&mut [u8]) -> std::io::Result<usize>,
    buf: &mut [u8],
    tries: u32,
    done: impl Fn(&[u8]) -> bool,
) -> Option<usize> {
    let mut got = 0;
    for _ in 0..tries {
        if got == buf.len() {
            return None;
        }
        match read(&mut buf[got..]) {
            Ok(0) => return Some(got),
            Ok(n) => {
                got += n;
                if done(crate::text::slice_to(buf, got)) {
                    return Some(got);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    None
}

/// True when `text` has a whole line `Pid:`, with its newline.
pub fn pid_line(text: &[u8]) -> bool {
    text.split_inclusive(|&byte| byte == b'\n').any(|line| line.starts_with(b"Pid:") && line.ends_with(b"\n"))
}

/// What a pidfd shows of its process. `Attached`: Linux still holds the process, so its id is still its own, and
/// `ended` is true when the poll showed its end, so it waits for its reap. `Released`: a reaper took it. `Unknown`:
/// the pidfd shows neither. From Linux 6.9 on, a pidfd gives a hangup (POLLHUP) once a reaper took its process. From
/// Linux 6.2 on, the line `Pid:` of the fdinfo of the pidfd gives -1 then, and the id while Linux holds the process.
/// A host policy that fails a wait can make neither.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Held {
    Attached { ended: bool },
    Released,
    Unknown,
}

/// `Held` from the events `revents` of a poll of the pidfd, None when the poll failed, and from its fdinfo, which
/// `info` reads, None when frn could not read it. A hangup shows the reap, and then `info` is not called
///. Else `Pid:` -1 shows the reap, and a `Pid:` above 0 shows the process. frn reads the fdinfo after the
/// poll, so an end that the poll showed is the end of a process that waits for its reap. Any other fdinfo shows
/// nothing: `Pid:` 0 is a process that the `/proc` of frn cannot see.
pub fn held_from(revents: Option<libc::c_short>, info: impl FnOnce() -> Option<String>) -> Held {
    if revents.is_some_and(|revents| revents & libc::POLLHUP != 0) {
        return Held::Released;
    }
    let pid = |line: &str| line.strip_prefix("Pid:")?.trim().parse::<i64>().ok();
    match info().and_then(|info| info.lines().find_map(pid)) {
        Some(-1) => Held::Released,
        Some(pid) if pid > 0 => Held::Attached { ended: revents.is_some_and(|revents| revents & libc::POLLIN != 0) },
        _ => Held::Unknown,
    }
}

/// After the end of the output: the output once git ends, None when `stopped` comes first, or why there is none.
fn exit_of(
    bound: &Bound,
    owned: &mut crate::kill::Owned,
    reap: &mut Reap,
    stdout: Vec<u8>,
    stopped: &dyn Fn() -> bool,
    drain: &mut dyn FnMut(),
) -> Result<Option<Output>, String> {
    // The output ended, and the stop and the deadline still come before the status. frn sees the end of git
    // before the reap, so a stop that comes then finds the id of git and of its group still held, and reaches the
    // children of git through the group. After the reap the run is complete. The error output
    // stays open to git until then.
    exit_with(owned, reap, stdout, stopped, drain, &mut || bound.exited(), &mut || bound.reap_now())
}

/// `exit_of` with the check `check` (`Bound::exited`) and the reap `reap_now`, which a test can script. frn
/// decides once between a stop and the end of git: at the check of `stopped` after `check` shows the end, while git is
/// not reaped yet. A stop up to that check keeps git unreaped, so `stop_child` reaches its group. A stop after it comes
/// after the end of git for frn, and the call is complete: its children end on their own, as those of any git that
/// ended, and the run gives no result. A reap that fails after that choice keeps it (`Reap::Ended`), so
/// the stop sends no signal then.
#[inline(never)]
pub fn exit_with(
    owned: &mut crate::kill::Owned,
    reap: &mut Reap,
    stdout: Vec<u8>,
    stopped: &dyn Fn() -> bool,
    drain: &mut dyn FnMut(),
    check: &mut dyn FnMut() -> std::io::Result<bool>,
    reap_now: &mut dyn FnMut() -> std::io::Result<Option<ExitStatus>>,
) -> Result<Option<Output>, String> {
    let failed = |e: std::io::Error, reap: &mut Reap, owned: &mut crate::kill::Owned| {
        *reap = match settle(Err(&e)) {
            Reap::Owed if *reap == Reap::Ended => Reap::Ended,
            settled => settled,
        };
        if *reap == Reap::Gone {
            // Another reaper or a host policy can give ECHILD, so the id is not surely frn's any more. The
            // note says what failed, not why.
            owned.lose();
            return Err(format!("frn could not wait for git: {e}"));
        }
        Err(format!("frn could not check git: {e}"))
    };
    while !stopped() {
        drain();
        match check() {
            Ok(false) => std::thread::sleep(Duration::from_millis(1)),
            Ok(true) if stopped() => break,
            Ok(true) => {
                *reap = Reap::Ended;
                match reap_now() {
                    Ok(Some(status)) => {
                        *reap = Reap::Done;
                        owned.lose();
                        if let Some(signal) = status.signal() {
                            return Err(format!("git ended by signal {signal}"));
                        }
                        return Ok(Some(Output { status, stdout, stderr: Vec::new() }));
                    }
                    Ok(None) => {}
                    Err(e) => return failed(e, reap, owned),
                }
            }
            Err(e) => return failed(e, reap, owned),
        }
    }
    Ok(None)
}

/// For each fd, true when it has data or its end within `wait`, rounded up to whole milliseconds. An fd of -1 is
/// skipped. All false after EINTR.
fn ready(fds: [i32; 2], wait: Duration) -> std::io::Result<[bool; 2]> {
    let ms = wait
        .as_secs()
        .saturating_mul(1000)
        .saturating_add(u64::from(wait.subsec_micros()).div_ceil(1000))
        .min(libc::c_int::MAX as u64) as libc::c_int;
    let mut polls = fds.map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
    // SAFETY: `polls` is an array of two live pollfds for the call.
    match unsafe { libc::poll(polls.as_mut_ptr(), 2, ms) } {
        n if n >= 0 => Ok(polls.map(|p| p.revents != 0)),
        _ => {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted { Ok([false; 2]) } else { Err(e) }
        }
    }
}

/// Stops git and reaps it, when `reap` says that frn still has to. A git that frn reaped gets nothing. A git that
/// a check or a wait called no child of frn (ECHILD) gets no signal: the id can be of a new process then, such as
/// the git of another run. Through its pidfd it still gets its reap (`stop_with`). A git whose end
/// frn chose gets no signal, only its reap (`Reap::Ended`). Else the process group of the
/// child holds only git and its children, and the second signal reaches a git that left it. frn then waits for the
/// reap, also when the guard refused a signal or a send failed, so the run keeps its place of `WORKERS` until git ends
///. The guard also refuses when it cannot check the child, for example when a policy denies
/// `waitid`, and git is still frn's unreaped child then. frn checks and waits through `bound`, a
/// pidfd, so no wait can reap another process. The reap does not block, as frn uses only the waits
/// that `sandbox::reaps` checked, and a host can deny a wait that blocks. A reap that finds git still
/// running reaps nothing, so frn tries again, at most once a second, and the run keeps its place. By
/// the id, an error other than ECHILD gets a new try. Through the pidfd each error does, also ECHILD, as a host policy
/// can give it, and only a reap, or a pidfd that shows the reap (`Held::Released`), ends the stop.
/// The reap comes when Linux ends git: by the SIGKILL, else by the alarm
/// of `arm` at most one second after the deadline. It can be later while git is in a kernel call that no signal stops
pub fn stop_child(bound: &Bound, owned: &mut crate::kill::Owned, reap: Reap) {
    let mut signal = |owned: &mut crate::kill::Owned| {
        let _ = crate::kill::signal_group(owned, libc::SIGKILL);
        let _ = crate::kill::signal_pid(owned, libc::SIGKILL);
    };
    let mut reap_now = || bound.reap_now().map(|status| status.is_some());
    let by_fd = matches!(bound, Bound::Fd(_));
    stop_with(owned, reap, by_fd, &mut || bound.exited(), &mut reap_now, &mut || bound.hold(), &mut signal);
}

/// `stop_child` with the check `check` (`Bound::exited`), the reap `wait` (`Bound::reap_now`, true when it reaped git),
/// the look `hold` (`Bound::hold`) and the signals `signal`, which a test can script. The guard gives no reason for a
/// refusal, so the refusal does not show whether git is still a child of frn. So frn checks itself before the
/// signals: an ECHILD makes the identity of git unsure, as a host policy can give it too, so git gets no signal after
/// one. Through the pidfd, each check that fails makes the id unsure, unless the pidfd
/// shows that Linux still holds git (`Held::Attached`): another reaper could have taken git, and a later child of frn
/// could have its id. The guard still checks by the id: another reaper that takes git between
/// the check and a signal could make the id that of a new child of frn. That cannot happen while frn is the only
/// reaper of its children. With `by_fd`, `check`, `wait` and `hold` go through a pidfd, which names only git. frn
/// then makes no check before a wait, and only a reap, or a pidfd that shows the reap (`Held::Released`), ends the
/// stop, as a host policy can give any error of a wait, also ECHILD, for a git that is still frn's. So the run keeps
/// its place until git is reaped, or until the pidfd shows that another reaper took it. On a host whose pidfd shows
/// neither, the place stays. By the id, frn checks before each wait, and an ECHILD ends the
/// stop, as a wait could reap a new process with the id of git. Any other error proves nothing, so frn waits again.
pub fn stop_with(
    owned: &mut crate::kill::Owned,
    reap: Reap,
    by_fd: bool,
    check: &mut dyn FnMut() -> std::io::Result<bool>,
    wait: &mut dyn FnMut() -> std::io::Result<bool>,
    hold: &mut dyn FnMut() -> Held,
    signal: &mut dyn FnMut(&mut crate::kill::Owned),
) {
    let gone =
        |checked: &std::io::Result<bool>| checked.as_ref().is_err_and(|e| e.raw_os_error() == Some(libc::ECHILD));
    // A pidfd that shows the reap ends the stop at once: Linux released that process for good.
    let (unsure, released) = match reap {
        Reap::Gone => (true, false),
        Reap::Done => (false, false),
        Reap::Owed | Reap::Ended => match check() {
            Err(e) if by_fd && e.raw_os_error() != Some(libc::ECHILD) => {
                let held = hold();
                (!matches!(held, Held::Attached { .. }), held == Held::Released)
            }
            checked => (gone(&checked), false),
        },
    };
    if unsure {
        owned.lose();
    }
    // A lost `Owned` refuses each signal, so frn asks for none.
    if reap == Reap::Owed && !owned.lost() {
        signal(owned);
    }
    if reap != Reap::Done && !released && (by_fd || !unsure) {
        let mut ended = |reaped: std::io::Result<bool>| match reaped {
            Ok(reaped) => reaped,
            Err(_) if by_fd => hold() == Held::Released,
            Err(e) => e.raw_os_error() == Some(libc::ECHILD),
        };
        let mut pause = Duration::from_millis(1);
        while (by_fd || !gone(&check())) && !ended(wait()) {
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_secs(1));
        }
    }
    owned.lose();
}

/// Starts `cmd` with its output on a pipe. The child leads its own process group, so a stop can reach the children of
/// git too. It gets the first signal mask of frn (`input::child_mask_open`) with SIGALRM open, as the last step
/// before exec, so the alarm of `arm` can end it up to exec and after.
pub fn spawn(cmd: &mut Command) -> std::io::Result<Child> {
    cmd.process_group(0);
    crate::input::child_mask_open(cmd, libc::SIGALRM).stdout(Stdio::piped()).spawn()
}

/// A path from the bytes of git. On Linux a name need not be UTF-8.
fn os_path(bytes: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(bytes))
}

/// The branch headers of `git status --porcelain=v2 --branch`.
#[derive(Debug, Default, PartialEq)]
pub struct Head {
    /// `branch.oid`, when it is an oid and not `(initial)`.
    pub oid: Option<String>,
    /// `branch.head`: the branch, or `(detached)`.
    pub name: Vec<u8>,
    pub upstream: bool,
    /// `branch.oid` is `(initial)`: HEAD is unborn.
    pub unborn: bool,
    /// `branch.ab`, empty when absent: `+0 -0` or `+? -?` with `--no-ahead-behind`.
    pub ab: Vec<u8>,
}

/// An object id: 40 or 64 hex digits.
fn hex(bytes: &[u8]) -> Option<String> {
    let oid = matches!(bytes.len(), 40 | 64) && bytes.iter().all(u8::is_ascii_hexdigit);
    oid.then(|| String::from_utf8_lossy(bytes).into())
}

/// Reads `git status --porcelain=v2 --branch -z` output, each item ended by NUL: the `#` headers, and the records `1`
/// (changed), `2` (renamed or copied, with its old path in the next item), `u` (unmerged) and `?` (new). A `1`
/// or `2` record with only its index letter X set is staged, else new when X is `A`. The path is the rest of the item after a fixed count of
/// fields, so it can hold spaces. The set holds each path whose records all have the work tree mode 000000.
pub fn parse(top: &Path, out: &[u8]) -> (Marks, Head, HashSet<PathBuf>) {
    let (mut marks, mut head, mut dead) = (crate::new_map(), Head::default(), crate::new_set());
    let mut items = nul_fields(out);
    while let Some(item) = items.next() {
        let entry = |mark, path: usize, mode: usize| {
            let mut fields = status_fields(item, path + 1);
            let missing = fields.nth(mode) == Some(&b"000000"[..]);
            (mark, fields.nth(path - mode - 1), missing)
        };
        let xy = |x: u8, y: u8| match (x, y) {
            (b'.', _) => Mark::Changed,
            (_, b'.') => Mark::Staged,
            (b'A', _) => Mark::New,
            _ => Mark::Changed,
        };
        let (mark, path, missing) = match item {
            [b'1', b' ', x, y, ..] => entry(xy(*x, *y), 8, 5),
            [b'2', b' ', x, y, ..] => {
                items.next();
                entry(xy(*x, *y), 9, 5)
            }
            [b'u', b' ', ..] => entry(Mark::Conflict, 10, 6),
            [b'?', b' ', path @ ..] => (Mark::New, Some(path), false),
            [b'#', b' ', ..] => {
                let mut kv = item[2..].splitn(2, |&b| b == b' ');
                let (key, value) = (kv.next().unwrap_or_default(), kv.next().unwrap_or_default());
                match key {
                    b"branch.oid" => (head.oid, head.unborn) = (hex(value), value == b"(initial)"),
                    b"branch.head" => head.name = value.to_vec(),
                    b"branch.upstream" => head.upstream = true,
                    b"branch.ab" => head.ab = value.to_vec(),
                    _ => {}
                }
                continue;
            }
            _ => continue,
        };
        if let Some(path) = path.map(|p| top.join(os_path(p))) {
            // Only the first record can add a deletion. Any live record rules it out for good.
            if missing {
                if !marks.contains_key(path.as_path()) {
                    dead.insert(path.clone());
                }
            } else if !dead.is_empty() {
                dead.remove(path.as_path());
            }
            marks.insert(path, mark);
        }
    }
    (marks, head, dead)
}

/// The last field of a porcelain record is the path, which can contain spaces.
pub fn status_fields(item: &[u8], n: usize) -> impl Iterator<Item = &[u8]> {
    item.splitn(n, |&b| b == b' ')
}
