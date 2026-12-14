//! Calls that can block for a long time, such as a read of a folder on a share that does not answer, run on their own
//! thread, so the keys, the draw and Ctrl-Q stay free. The caller waits `WAIT` for the result, so a fast call
//! shows at once, and takes a late result from its channel in the main loop. Idle worker threads are reused via a small
//! pool so the 1-second tree refresh avoids spawning fresh OS threads for every folder, while hung threads stay
//! isolated and never block new tasks.
use std::any::Any;
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

struct OneSlot {
    slot: Mutex<Option<Option<Box<dyn Any + Send>>>>,
    cv: Condvar,
}

#[inline(never)]
fn make_slot() -> Arc<OneSlot> {
    Arc::new(OneSlot { slot: Mutex::new(None), cv: Condvar::new() })
}

#[inline(never)]
fn send_slot(shared: &OneSlot, val: Box<dyn Any + Send>) {
    let mut slot = shared.slot.lock().unwrap_or_else(PoisonError::into_inner);
    *slot = Some(Some(val));
    shared.cv.notify_all();
}

#[inline(never)]
fn drop_slot(shared: &OneSlot, notify: &Notify) {
    {
        let mut slot = shared.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            *slot = Some(None);
            shared.cv.notify_all();
        }
    }
    match *notify {
        Notify::Main => wake(),
        Notify::Quiet => {}
        #[cfg(test)]
        Notify::Fd(fd) => self::notify(fd),
    }
}

#[cfg(feature = "watch")]
#[inline(never)]
fn is_ready_slot(shared: &OneSlot) -> bool {
    shared.slot.lock().unwrap_or_else(PoisonError::into_inner).is_some()
}

#[inline(never)]
fn try_recv_slot(shared: &OneSlot) -> Result<Box<dyn Any + Send>, TryRecvError> {
    let mut slot = shared.slot.lock().unwrap_or_else(PoisonError::into_inner);
    match slot.as_mut() {
        Some(opt) => opt.take().ok_or(TryRecvError::Disconnected),
        None => Err(TryRecvError::Empty),
    }
}

/// The instant `wait` from now. Each wait of frn adds to the clock here, so one checked sum serves them all.
#[inline(never)]
pub fn deadline(wait: Duration) -> Instant {
    Instant::now() + wait
}

#[inline(never)]
fn recv_until_slot(shared: &OneSlot, deadline: Instant) -> Result<Box<dyn Any + Send>, RecvTimeoutError> {
    let mut slot = shared.slot.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(opt) = slot.as_mut() {
        return opt.take().ok_or(RecvTimeoutError::Disconnected);
    }
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(RecvTimeoutError::Timeout);
        }
        let (guard, _) = shared.cv.wait_timeout(slot, left).unwrap_or_else(PoisonError::into_inner);
        slot = guard;
        if let Some(opt) = slot.as_mut() {
            return opt.take().ok_or(RecvTimeoutError::Disconnected);
        }
    }
}

/// Lightweight one-shot channel replacing `mpsc::channel` for single-result background jobs. `Notify` tells what the
/// end of the call wakes.
pub struct OneTx<T>(Arc<OneSlot>, Notify, PhantomData<fn(T) -> T>);

enum Notify {
    /// The main loop, through `WAKE`.
    Main,
    /// Nothing: only the caller waits.
    Quiet,
    /// An eventfd of a test, so the test sees only the wake of its own call.
    #[cfg(test)]
    Fd(i32),
}
pub struct OneRx<T>(Arc<OneSlot>, PhantomData<fn(T) -> T>);

/// A result channel that wakes the main loop on completion.
pub fn once<T: Send + 'static>() -> (OneTx<T>, OneRx<T>) {
    let shared = make_slot();
    (OneTx(shared.clone(), Notify::Main, PhantomData), OneRx(shared, PhantomData))
}

/// A channel for a helper result that only its caller waits for, such as the output of a git child, so its end does not
/// wake the main loop.
pub fn once_quiet<T: Send + 'static>() -> (OneTx<T>, OneRx<T>) {
    let shared = make_slot();
    (OneTx(shared.clone(), Notify::Quiet, PhantomData), OneRx(shared, PhantomData))
}

/// A channel whose end writes the test eventfd `fd` in place of `WAKE`.
#[cfg(test)]
pub fn once_to<T: Send + 'static>(fd: i32) -> (OneTx<T>, OneRx<T>) {
    let shared = make_slot();
    (OneTx(shared.clone(), Notify::Fd(fd), PhantomData), OneRx(shared, PhantomData))
}

impl<T: Send + 'static> OneTx<T> {
    pub fn send(self, val: T) {
        send_slot(&self.0, Box::new(val));
    }
}

impl<T> Drop for OneTx<T> {
    fn drop(&mut self) {
        // `send` ends here too, so a sent result and a lost sender both wake the main loop.
        drop_slot(&self.0, &self.1);
    }
}

/// Background calls wake the main loop through this `eventfd` so it can sleep in `poll(2)` without a timer.
/// Holds `UNMADE` before the first `wake_fd` call and -1 if creation failed. Atomic initialization avoids
/// a `OnceLock` that a forked test child might inherit while the initializing thread stays in its parent.
static WAKE: AtomicI32 = AtomicI32::new(UNMADE);
const UNMADE: i32 = -2;

/// The wake `eventfd`, made on the first call. The main loop polls it with the terminal. When two threads make one at
/// once, the first store wins, and the other closes its own.
pub fn wake_fd() -> Option<i32> {
    let mut fd = WAKE.load(Ordering::SeqCst);
    if fd == UNMADE {
        // SAFETY: `eventfd` takes no pointers; the descriptor lives until the process ends.
        let made = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        fd = match WAKE.compare_exchange(UNMADE, made, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => made,
            Err(first) => {
                if made >= 0 {
                    // SAFETY: `made` is the descriptor of this call, which nothing else holds.
                    unsafe { libc::close(made) };
                }
                first
            }
        };
    }
    (fd >= 0).then_some(fd)
}

/// For the tests: in the child of a fork, a wake `eventfd` of its own in place of its copy of the parent's. So the
/// background results of the parent do not wake the child, and the child takes no wake of the parent. The tests make
/// the parent's before each fork, so the number that this closes is the child's copy of it.
#[cfg(test)]
pub fn fresh_wake() {
    // SAFETY: `eventfd` takes no pointers.
    let made = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    let old = WAKE.swap(made, Ordering::SeqCst);
    if old >= 0 {
        // SAFETY: `old` is the copy of the parent's wake `eventfd` in this child, and nothing in the child holds it now.
        unsafe { libc::close(old) };
    }
}

/// For the tests: holds the queue and then the pool across a fork, the order of `spawn_boxed`, so that no other thread
/// holds them in the child. Called in the child, it empties both, as the workers of the parent are not there. It
/// leaks the jobs of the parent, as a drop could take a lock that a thread of the parent held.
#[cfg(test)]
pub fn hold() -> impl FnOnce() {
    let (mut queue, mut pool) = (queue(), POOL.0.lock().unwrap_or_else(PoisonError::into_inner));
    move || std::mem::forget((std::mem::take(&mut *queue), std::mem::take(&mut *pool)))
}

/// The wake `eventfd` when `wake_fd` made one.
fn made() -> Option<i32> {
    Some(WAKE.load(Ordering::SeqCst)).filter(|&fd| fd >= 0)
}

/// Tells the main loop that a background result is ready. Does nothing until `wake_fd` made the descriptor.
pub fn wake() {
    if let Some(fd) = made() {
        notify(fd);
    }
}

/// Adds 1 to the eventfd `fd`. Only `write(2)` runs, so a signal handler can call it.
fn notify(fd: i32) {
    let one = 1u64;
    // SAFETY: writes the 8 bytes of a live `u64` to the eventfd. A full counter (EAGAIN) still polls readable.
    unsafe { libc::write(fd, (&raw const one).cast(), 8) };
}

/// Resets the wake counter after the main loop woke, before it takes the results.
pub fn drain_wake() {
    if let Some(fd) = made() {
        let mut count = 0u64;
        // SAFETY: reads at most 8 bytes into a live `u64`; the descriptor is non-blocking.
        unsafe { libc::read(fd, (&raw mut count).cast(), 8) };
    }
}

/// The result out of its box: one copy for each type of result, which `try_recv` and `recv_until` share.
fn typed<T: 'static>(v: Box<dyn Any + Send>) -> T {
    *v.downcast::<T>().unwrap()
}

impl<T: Send + 'static> OneRx<T> {
    #[cfg(feature = "watch")]
    pub fn is_ready(&self) -> bool {
        is_ready_slot(&self.0)
    }

    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        try_recv_slot(&self.0).map(typed)
    }

    pub fn recv_timeout(&self, wait: Duration) -> Result<T, RecvTimeoutError> {
        self.recv_until(deadline(wait))
    }

    /// `recv_timeout` up to the time `deadline`, so waits in turn share one deadline.
    pub fn recv_until(&self, deadline: Instant) -> Result<T, RecvTimeoutError> {
        recv_until_slot(&self.0, deadline).map(typed)
    }
}

/// How long a key waits for a slow call. The tests wait longer, so a busy test machine does not fail them.
pub const WAIT: Duration = Duration::from_millis(if cfg!(test) { 1000 } else { 150 });

/// Maximum idle threads retained in the worker pool.
const MAX_IDLE: usize = 16;
/// Maximum active threads that background refreshes/checks may occupy, reserving capacity for interactive work.
const MAX_BG_ACTIVE: usize = 16;
/// Hard cap on total active worker threads (leaves at least `MAX_TOTAL_ACTIVE - MAX_BG_ACTIVE` slots for interactive).
const MAX_TOTAL_ACTIVE: usize = 32;
/// Bounded overflow queue for interactive jobs when all `MAX_TOTAL_ACTIVE` workers are busy.
const MAX_PENDING: usize = 64;
/// Bounded per-key backlog so repeated requests against a stalled path cannot grow `QUEUE` unboundedly.
const MAX_KEY_PENDING: usize = 16;
const IDLE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Priority {
    Interactive,
    Background,
}

// A completion runs on the worker after the queue has released the path or assigned it to a waiting job.
type Completion = Box<dyn FnOnce()>;
type Job = Box<dyn FnOnce() -> Option<Completion> + Send>;
type Task = (PathBuf, Job, Priority);
type Queue = Vec<(PathBuf, VecDeque<Job>)>;

/// Active paths and their waiting calls. Tree, path bar, preview and file actions share the queue.
/// Running one call per path keeps a stalled path from tying up multiple threads.
static QUEUE: Mutex<Queue> = Mutex::new(Vec::new());

#[cfg_attr(test, derive(Default))]
struct Pool {
    active: usize,
    bg_active: usize,
    idle: usize,
    pending: VecDeque<Task>,
}

static POOL: (Mutex<Pool>, Condvar) =
    (Mutex::new(Pool { active: 0, bg_active: 0, idle: 0, pending: VecDeque::new() }), Condvar::new());

fn queue() -> MutexGuard<'static, Queue> {
    QUEUE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The key of a path on Linux: repeated `/`, `.` parts and a trailing `/` dropped, and each `..` taking off the name
/// before it. A leading `..` stays (`../../x` is not `x`), `/..` stays at the root, and an empty path and a lone `.`
/// both have the key `.`. Every other byte is part of a name, so `\`, `C:` and invalid UTF-8 are plain name bytes and
/// stay as they are.
pub fn key(path: &Path) -> PathBuf {
    let bytes = path.as_os_str().as_encoded_bytes();
    // Path::parent can represent the current directory with an empty path. Use one scheduling key for both spellings.
    // The root already has its final form.
    match bytes {
        b"" => return PathBuf::from("."),
        b"/" => return path.to_path_buf(),
        _ => {}
    }
    // Fast path: one scan finds no empty part (except before the root `/`) and no `.` or `..` part.
    let normal = bytes.split(|&b| b == b'/').enumerate().all(|(i, part)| match part {
        b"" => i == 0,
        b"." | b".." => false,
        _ => true,
    });
    if normal {
        return path.to_path_buf();
    }
    // `components` drops repeated `/` and `.` the way path equality does; only `..` is left to fold here.
    let mut key = PathBuf::with_capacity(bytes.len());
    for part in path.components() {
        match part {
            Component::ParentDir if matches!(key.components().next_back(), Some(Component::Normal(_))) => {
                key.pop();
            }
            Component::ParentDir if key.has_root() => {}
            Component::CurDir => {}
            part => key.push(part),
        }
    }
    if key.as_os_str().is_empty() {
        key.push(".");
    }
    key
}

fn job(f: impl FnOnce() + Send + 'static) -> Job {
    Box::new(move || {
        f();
        None
    })
}

/// Runs `f` on its own thread with interactive priority. `key` is the path that `f` reads. While another call uses
/// `key`, `f` waits for it. Returns false only when admission or OS thread creation refuses the job.
pub fn spawn(key: &Path, f: impl FnOnce() + Send + 'static) -> bool {
    spawn_boxed(key, job(f), Priority::Interactive, true)
}

/// Runs a periodic background check (`Tree::refresh`, idle file stamp check) under the background active-worker cap so
/// stalled mounts can never exhaust interactive worker capacity.
pub fn spawn_bg(key: &Path, f: impl FnOnce() + Send + 'static) -> bool {
    spawn_boxed(key, job(f), Priority::Background, true)
}

/// A replaceable background job retries from its caller when this key is busy.
pub fn try_spawn_bg(key: &Path, f: impl FnOnce() + Send + 'static) -> bool {
    spawn_boxed(key, job(f), Priority::Background, false)
}

/// Like `try_spawn_bg`, but publish the result only after the read has given up the path.
#[cfg(feature = "watch")]
pub fn try_spawn_bg_then<F: FnOnce() + 'static>(key: &Path, read: impl FnOnce() -> F + Send + 'static) -> bool {
    let work: Job = Box::new(move || Some(Box::new(read())));
    spawn_boxed(key, work, Priority::Background, false)
}

fn spawn_boxed(key: &Path, job: Job, prio: Priority, queue_busy: bool) -> bool {
    let key = self::key(key);
    let mut queue = queue();
    if let Some(at) = queue.iter().position(|(k, _)| k == &key) {
        if !queue_busy || queue[at].1.len() >= MAX_KEY_PENDING {
            return false;
        }
        let total_queued: usize = queue.iter().map(|(_, jobs)| jobs.len()).sum();
        if total_queued >= MAX_PENDING {
            return false;
        }
        queue[at].1.push_back(job);
        return true;
    }
    // The queue lock stays held through admission. A worker cannot take its
    // next job or release this key before the entry is in the queue.
    if !start(&key, job, prio) {
        return false;
    }
    queue.push((key, VecDeque::new()));
    true
}

#[cfg(test)]
pub fn queued_for_key(path: &Path) -> usize {
    let key = self::key(path);
    queue().iter().find(|(k, _)| k == &key).map_or(0, |(_, jobs)| jobs.len())
}

#[cfg(test)]
pub fn total_queued() -> usize {
    queue().iter().map(|(_, jobs)| jobs.len()).sum()
}

/// Admits `(key, job)` into the bounded worker pool. Background jobs cannot exceed `MAX_BG_ACTIVE`, reserving dedicated
/// active threads for interactive actions even when many distinct mounts stall.
fn start(key: &Path, job: Job, prio: Priority) -> bool {
    #[cfg(test)]
    if crate::tests::refused(key) {
        return false;
    }
    let key = key.to_path_buf();
    let spawn_new = {
        let mut pool = POOL.0.lock().unwrap_or_else(PoisonError::into_inner);
        let bg_queued = pool.pending.iter().filter(|(_, _, p)| *p == Priority::Background).count();
        if prio == Priority::Background && pool.bg_active + bg_queued >= MAX_BG_ACTIVE {
            return false;
        }
        if pool.idle > pool.pending.len() {
            pool.pending.push_back((key, job, prio));
            POOL.1.notify_one();
            return true;
        }
        if pool.active >= MAX_TOTAL_ACTIVE {
            if prio == Priority::Interactive && pool.pending.len() < MAX_PENDING {
                pool.pending.push_back((key, job, prio));
                POOL.1.notify_one();
                return true;
            }
            return false;
        }
        pool.active += 1;
        if prio == Priority::Background {
            pool.bg_active += 1;
        }
        true
    };
    debug_assert!(spawn_new);
    if crate::input::spawn(move || worker(key, job, prio)).is_ok() {
        return true;
    }
    let mut pool = POOL.0.lock().unwrap_or_else(PoisonError::into_inner);
    pool.active = pool.active.saturating_sub(1);
    if prio == Priority::Background {
        pool.bg_active = pool.bg_active.saturating_sub(1);
    }
    false
}

/// Decrements active worker counters even if a job panics.
struct ActiveSlot(Priority);

impl Drop for ActiveSlot {
    fn drop(&mut self) {
        let mut pool = POOL.0.lock().unwrap_or_else(PoisonError::into_inner);
        pool.active = pool.active.saturating_sub(1);
        if self.0 == Priority::Background {
            pool.bg_active = pool.bg_active.saturating_sub(1);
        }
    }
}

/// Executes `(key, job)` and then parks in the idle pool up to `IDLE_TTL` for reuse.
fn worker(mut key: PathBuf, mut job: Job, mut prio: Priority) {
    loop {
        let guard = ActiveSlot(prio);
        run(&key, job);
        std::mem::forget(guard);
        let mut pool = POOL.0.lock().unwrap_or_else(PoisonError::into_inner);
        if prio == Priority::Background {
            pool.bg_active = pool.bg_active.saturating_sub(1);
        }
        if let Some((k, j, p)) = pop_eligible(&mut pool) {
            if p == Priority::Background {
                pool.bg_active += 1;
            }
            (key, job, prio) = (k, j, p);
            continue;
        }
        pool.active = pool.active.saturating_sub(1);
        if pool.idle >= MAX_IDLE {
            return;
        }
        pool.idle += 1;
        let deadline = deadline(IDLE_TTL);
        loop {
            if let Some((k, j, p)) = take_idle(&mut pool) {
                (key, job, prio) = (k, j, p);
                break;
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                pool.idle -= 1;
                return;
            }
            let (guard, res) = POOL.1.wait_timeout(pool, left).unwrap_or_else(PoisonError::into_inner);
            pool = guard;
            if res.timed_out() && pool.pending.is_empty() {
                pool.idle -= 1;
                return;
            }
        }
    }
}

/// Takes a task for a parked worker if an active slot is free.
fn take_idle(pool: &mut Pool) -> Option<Task> {
    if pool.active >= MAX_TOTAL_ACTIVE {
        return None;
    }
    let task = pop_eligible(pool)?;
    pool.idle -= 1;
    pool.active += 1;
    if task.2 == Priority::Background {
        pool.bg_active += 1;
    }
    Some(task)
}

/// Pops the next queued task that respects the background active cap, preferring interactive work.
fn pop_eligible(pool: &mut Pool) -> Option<Task> {
    if let Some(i) = pool.pending.iter().position(|(_, _, p)| *p == Priority::Interactive) {
        return pool.pending.remove(i);
    }
    if pool.bg_active < MAX_BG_ACTIVE { pool.pending.pop_front() } else { None }
}

/// Runs `f` on this thread if no call uses `key`, else gives `None`.
pub fn now<T>(key: &Path, f: impl FnOnce() -> T) -> Option<T> {
    let key = begin_now(key)?;
    #[cfg(test)]
    crate::tests::wait_if_held(&key);
    let out = f();
    end_now(&key);
    Some(out)
}

#[inline(never)]
fn begin_now(path: &Path) -> Option<PathBuf> {
    let key = self::key(path);
    let mut queue = queue();
    if queue.iter().any(|(k, _)| *k == key) {
        return None;
    }
    queue.push((key.clone(), VecDeque::new()));
    Some(key)
}

#[inline(never)]
fn end_now(key: &Path) {
    if let Some(job) = next(key)
        && !start(key, job, Priority::Interactive)
    {
        self::queue().retain(|(k, _)| k != key);
    }
}

/// Runs `job`, then each call that waits for `key`.
fn run(key: &Path, mut job: Job) {
    loop {
        #[cfg(test)]
        crate::tests::wait_if_held(key);
        let complete = job();
        #[cfg(test)]
        crate::tests::ran(key);
        let pending = next(key);
        if let Some(publish) = complete {
            publish();
        }
        let Some(more) = pending else { return };
        job = more;
    }
}

#[cfg(feature = "watch")]
#[test]
fn a_completed_read_can_start_another_read_of_the_same_path() {
    let path = std::env::temp_dir().join("watch-completion");
    let again = path.clone();
    let (tx, rx) = once_quiet();
    assert!(try_spawn_bg_then(&path, move || {
        let busy = now(&again, || ()).is_none();
        move || tx.send((busy, now(&again, || ()).is_some()))
    }));
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok((true, true)));
}

#[test]
fn busy_scan_key_refuses_restarts_without_queueing() {
    let path = PathBuf::from(format!("/tmp/frn-scan-queue-test-{}", std::process::id()));
    crate::tests::hold(&path);
    let unhold = crate::tests::Unhold(path.clone());
    let key = path.clone();
    let held = std::thread::spawn(move || now(&key, || {}));
    crate::tests::wait_at(&path);
    for _ in 0..64 {
        assert!(!try_spawn_bg(&path, || panic!("a discarded scan ran")));
    }
    {
        let q = queue();
        assert!(q.iter().find(|(p, _)| p == &path).unwrap().1.is_empty());
    }
    drop(unhold);
    assert_eq!(held.join().unwrap(), Some(()));
}

#[cfg(test)]
pub fn verify_admission_policy() {
    let mut pool = Pool { active: 0, bg_active: 0, idle: 0, pending: VecDeque::new() };
    // Simulate 16 active background workers saturating MAX_BG_ACTIVE.
    pool.active = MAX_BG_ACTIVE;
    pool.bg_active = MAX_BG_ACTIVE;
    let bg_queued = pool.pending.iter().filter(|(_, _, p)| *p == Priority::Background).count();
    assert!(pool.bg_active + bg_queued >= MAX_BG_ACTIVE, "17th background worker must be refused");
    assert!(pool.active < MAX_TOTAL_ACTIVE, "reserved interactive capacity remains available");

    // Enqueue a background task followed by an interactive task; interactive is popped first.
    pool.bg_active = 0;
    pool.pending.push_back((PathBuf::from("bg"), job(|| {}), Priority::Background));
    pool.pending.push_back((PathBuf::from("ui"), job(|| {}), Priority::Interactive));
    let first = pop_eligible(&mut pool).unwrap();
    assert_eq!(first.0, PathBuf::from("ui"));
    // Once bg_active hits MAX_BG_ACTIVE, queued background tasks are held back.
    pool.bg_active = MAX_BG_ACTIVE;
    assert!(pop_eligible(&mut pool).is_none());
    pool.idle = 1;
    pool.active = MAX_TOTAL_ACTIVE;
    pool.pending.push_front((PathBuf::from("ui"), job(|| {}), Priority::Interactive));
    assert!(take_idle(&mut pool).is_none());
    pool.active -= 1;
    assert!(take_idle(&mut pool).is_some());
    assert_eq!((pool.idle, pool.active), (0, MAX_TOTAL_ACTIVE));
}

#[cfg(test)]
#[test]
fn oneslot_send_recv_and_invariance() {
    let (tx, rx) = once_quiet::<fn(&'static ())>();
    fn f(_: &'static ()) {}
    tx.send(f);
    assert!(rx.try_recv().is_ok());
    // Dropping sender without sending wakes receiver with Disconnected.
    let (tx2, rx2) = once_quiet::<u32>();
    drop(tx2);
    assert!(matches!(rx2.try_recv(), Err(TryRecvError::Disconnected)));
}

/// The next call that waits for `key`. With none, `key` is free.
fn next(key: &Path) -> Option<Job> {
    let mut queue = queue();
    let at = queue.iter().position(|(k, _)| k == key)?;
    let job = queue[at].1.pop_front();
    if job.is_none() {
        queue.swap_remove(at);
    }
    job
}
