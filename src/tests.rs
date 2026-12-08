#![cfg_attr(
    not(all(feature = "git", feature = "git-write", feature = "desktop", feature = "watch", feature = "extras")),
    allow(dead_code, unused_imports)
)]
use crate::app::{self, App, Focus, Prompt, Seek, Then, Tone};
use crate::buffer::{Buffer, Kind, Pos};
#[cfg(feature = "git")]
use crate::diff::Hunks;
use crate::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
#[cfg(feature = "git")]
use crate::git::{self, Git, Mark};
use crate::pathbar;
use crate::preview::{self, Content, PREVIEW_BYTES};
#[cfg(feature = "extras")]
use crate::syntax::{self, Lang, State, Syntax, Token};
use crate::term::{Color, Modifier, Terminal, TestBackend};
use crate::text;
use crate::tree::Tree;
use crate::ui::{self, BLUE, DIM, DIVIDER, GREEN, PURPLE, TEAL, TEXT, YELLOW};
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(feature = "git")]
use std::time::UNIX_EPOCH;
use std::time::{Duration, Instant};

mod basics;
mod boundary;
mod edit_prompts;
mod editor_nav;
mod fields;
#[cfg(feature = "git")]
mod git_proc;
#[cfg(feature = "git")]
mod git_view;
#[cfg(feature = "git-write")]
mod git_write;
mod limits_identity;
mod parity;
mod project_search;
pub(crate) use project_search::record_search_open;
mod save;
mod security;
mod signals;
mod slow_io;
mod trash;
mod tree_alias;
mod tree_filter;
mod ui_misc;
mod writelock;

/// The folders that the test of this thread made. Each test runs on its own thread, so they go when the test ends,
/// also when it fails.
struct Made(std::cell::RefCell<Vec<PathBuf>>);

impl Drop for Made {
    fn drop(&mut self) {
        // A git or a reader thread of the test can use the folder for a short time after the test ends.
        for dir in self.0.take() {
            for _ in 0..50 {
                if fs::remove_dir_all(&dir).is_ok() || !dir.exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
}

thread_local! {
    static MADE: Made = const { Made(std::cell::RefCell::new(Vec::new())) };
    /// Counts of git runs requested and `Tree::settle` waits on this thread.
    pub static G5A: (std::cell::Cell<usize>, std::cell::Cell<usize>) = const { (std::cell::Cell::new(0), std::cell::Cell::new(0)) };
}

/// A fresh folder with `b/`, `A/` (holding `inner.md`), `.git/`, `z.toml` and `a.rs`. It is in a folder that no
/// other run uses, also a run in another PID namespace with the same process id, and only that folder goes at the end
/// of the test. That outer folder keeps its name until the end of the test, also when the test
/// removes the fixture first, so no other run can take the name that the end of this test removes.
fn fixture(name: &str) -> PathBuf {
    let outer = exclusive_dir(|n| format!("frn-test-{}-{n}-{name}", std::process::id()));
    MADE.with(|made| made.0.borrow_mut().push(outer.clone()));
    // The name ends with the name of the test, which a test can look for.
    let root = outer.join(name);
    // With a umask of 002, other users could change these folders, and frn then keeps the folder of a save and refuses
    // the Trash.
    for dir in ["", "b", "A", ".git"] {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o755).create(root.join(dir)).unwrap();
    }
    fs::write(root.join("A/inner.md"), "# inner\n").unwrap();
    fs::write(root.join("z.toml"), "x = 1\n").unwrap();
    fs::write(root.join("a.rs"), "fn main() {}\n").unwrap();
    root
}

fn names(tree: &Tree) -> Vec<&str> {
    tree.rows.iter().map(|r| r.name.as_str()).collect()
}

fn press(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
    app.mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE });
}

fn shown(app: &App) -> String {
    app.view.as_ref().and_then(|v| v.path.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn ctrl(app: &mut App, c: char) {
    app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
}

fn type_text(app: &mut App, text: &str) {
    text.chars().for_each(|c| press(app, KeyCode::Char(c)));
}

fn lines(app: &App) -> Vec<&str> {
    app.doc.as_ref().unwrap().buf.lines.iter().map(String::as_str).collect()
}

/// Opens the path bar with Ctrl-L, clears it and types `text`.
fn bar_type(app: &mut App, text: &str) {
    ctrl(app, 'l');
    let bar = app.bar.as_mut().unwrap();
    bar.set(String::new());
    type_text(app, text);
}

fn bar_text(app: &App) -> &str {
    app.bar.as_ref().unwrap().text()
}

/// The tokens of one line, one letter for each character: `.` plain, `w` keyword or heading, `s` string, `c` comment,
/// `k` Markdown code.
#[cfg(feature = "extras")]
fn toks(lang: Lang, text: &str, state: State) -> (String, State) {
    let (tokens, next) = syntax::line(lang, text, state);
    let letter = |t: &Token| match t {
        Token::Plain => '.',
        Token::Word => 'w',
        Token::Str => 's',
        Token::Comment => 'c',
        Token::Code => 'k',
    };
    (tokens.iter().map(letter).collect(), next)
}

fn copied() -> Option<(String, Tone)> {
    Some(("copied".into(), Tone::Copied(0)))
}

// Save, open, and reload file-preservation tests.

/// Selects `name` with a key, so that the preview runs as for a user, then presses Enter.
fn open_file(app: &mut App, name: &str) {
    pick(app, name);
    press(app, KeyCode::Enter);
    assert_eq!(app.doc.as_ref().map(|d| d.path.ends_with(name)), Some(true), "{name} opens");
}

// Keys, prompts, and file-operation tests.

/// A path as the path bar and the clipboard show it.
fn plain_path(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

fn draw_at(app: &mut App, w: u16, h: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    terminal
}

/// Renders and flushes the open prompt, then satisfies the post-flush dwell floor before pressing its confirm key.
fn confirm_prompt(app: &mut App, code: KeyCode) {
    draw_at(app, 80, 12);
    app.mark_prompt_flushed(true);
    if let Some(at) = app.prompt_seen_at.as_mut() {
        *at = at.checked_sub(app::PROMPT_DWELL).unwrap_or(*at);
    }
    press(app, code);
}

/// Selects the row `name` with a key, so the preview shows it.
fn pick(app: &mut App, name: &str) {
    app.tree.sel = 1 + app.tree.rows.iter().position(|r| r.name == name).unwrap();
    press(app, KeyCode::Up);
}

fn screen_row(terminal: &Terminal<TestBackend>, y: u16) -> String {
    let b = terminal.backend().buffer();
    (0..b.area.width).map(|x| b[(x, y)].symbol()).collect()
}

fn timed(f: impl FnOnce()) -> Duration {
    let t = Instant::now();
    f();
    t.elapsed()
}

/// The text of screen row `y` from column `from` to the end.
fn row_text(terminal: &Terminal<TestBackend>, y: u16, from: u16) -> String {
    let buffer = terminal.backend().buffer();
    (from..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect()
}

// Tree, git, clipboard, Trash, and start-up tests.

/// True when the git sandbox runs on this host. Where it cannot, as on a host with no unprivileged user namespaces,
/// frn must show the fallback: no marks and a note that says why. `sandbox::required` fails the
/// test on a host where the sandbox must work.
#[cfg(feature = "git")]
fn git_sandbox_here(root: &std::path::Path) -> bool {
    if crate::sandbox::required(crate::sandbox::GIT).is_some() {
        return true;
    }
    if std::path::Path::new(crate::sandbox::GIT).exists() {
        let mut repo = frn_marks(root);
        assert!(repo.marks.is_empty(), "the fallback shows no marks: {:?}", repo.marks);
        let note = repo.take_note().unwrap_or_default();
        assert!(note.starts_with("no git colors: "), "the fallback says why: {note:?}");
    }
    false
}

/// A new private folder for one test, in the temp folder. `create` fails on a path that is there, so the folder
/// holds only what the test puts in it, also when a run in another PID namespace has the same process id
pub fn private_dir(name: &str) -> std::path::PathBuf {
    exclusive_dir(|n| format!("frn-{name}-{}-{n}", std::process::id()))
}

/// A new folder in the temp folder, at the first name `name_of(n)` that is free, for n from 0 up. Only the user can
/// open it.
fn exclusive_dir(name_of: impl Fn(u32) -> String) -> std::path::PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    let mut n = 0u32;
    loop {
        let dir = std::env::temp_dir().join(name_of(n));
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return dir,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => panic!("{}: {e}", dir.display()),
        }
    }
}

/// Waits until no git run is busy. A late run shows its note in the status row.
#[cfg(feature = "git")]
fn git_idle(app: &mut App) {
    for _ in 0..400 {
        app.poll_git();
        if !app.git.busy() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("git did not finish");
}

/// Runs git in `root` with a fixed name, and gives true when it succeeds.
fn git_ok(root: &std::path::Path, args: &[&str]) -> bool {
    let mut cmd = std::process::Command::new("git");
    cmd.args(["-c", "user.name=frn", "-c", "user.email=frn@example.invalid", "-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(root);
    cmd_output(&mut cmd).is_ok_and(|o| o.status.success())
}

/// Says that git could not make the repo of a test, so `what` did not run. A strict run must make it, so it cannot
/// pass without the checks.
#[cfg(feature = "git")]
fn no_repo_here(what: &str) {
    assert!(!crate::sandbox::strict(), "FRN_SANDBOX_STRICT=1, so git must make the repo of the test");
    eprintln!("no git on the PATH: {what} did not run");
}

/// Waits until the child of `held` ended, with no reap.
#[cfg(feature = "git")]
fn ended(held: &git::Bound) {
    let until = Instant::now() + Duration::from_secs(10);
    while !held.exited().expect("a look through the pidfd of the test") {
        assert!(Instant::now() < until, "the child did not end");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The most waits of a stop in a test. With the pauses of `stop_with` that is about 11 seconds. A stop that
/// needs more ends with a failure of the test, and does not wait for good.
const STOP_WAITS: u32 = 20;

/// Counts one wait of a stop in a test in `waits`, real or scripted, and fails the test in that wait after
/// `STOP_WAITS` waits. The failure comes from the wait itself, so a stop that ignores what its wait gives cannot wait
/// for good either.
fn budget(waits: &mut u32) {
    *waits += 1;
    assert!(*waits <= STOP_WAITS, "the stop did not end in {STOP_WAITS} waits");
}

/// The deadline of a git run `limit` from now.
#[cfg(feature = "git")]
fn by(limit: Duration) -> git::Deadline {
    git::Deadline::after(limit).expect("the clock")
}

#[cfg(feature = "git")]
thread_local! {
    /// The pidfds that a test holds on the children of `held_fork`, so it sees their reaps with no wait by their ids
    static PIDFDS: std::cell::RefCell<Vec<Kept>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The pidfds of setup children that a cleanup did not reap. The drop of each tries again, at the latest when the
    /// thread ends.
    static LEFT: std::cell::RefCell<Vec<Kept>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A pidfd of a test on a child of `held_fork`, and the id of that child. Its drop reaps the child if it is still there
/// (`reap_soon`), also when a failed assertion ends the test. The id 0 disarms it: a cleanup
/// reaped the child, so the drop makes no second wait.
#[cfg(feature = "git")]
struct Kept(git::Bound, libc::pid_t);

#[cfg(feature = "git")]
impl std::ops::Deref for Kept {
    type Target = git::Bound;
    fn deref(&self) -> &git::Bound {
        &self.0
    }
}

#[cfg(feature = "git")]
impl Drop for Kept {
    fn drop(&mut self) {
        if self.1 == 0 {
            return;
        }
        say_left(self.1, &self.0, reap_soon(|| self.0.reap_now().map(|status| status.is_some())));
    }
}

#[cfg(feature = "git")]
fn held_fork_with(open: fn(u32) -> std::io::Result<git::Bound>) -> std::io::Result<libc::pid_t> {
    held_fork_by(open, git::Bound::exited, git::Bound::reap_now)
}

#[cfg(feature = "git")]
fn held_fork_by(
    open: fn(u32) -> std::io::Result<git::Bound>,
    look: fn(&git::Bound) -> std::io::Result<bool>,
    reap: fn(&git::Bound) -> std::io::Result<Option<crate::spawn::ExitStatus>>,
) -> std::io::Result<libc::pid_t> {
    let pid = fork_kept()?;
    let named = |e: std::io::Error| std::io::Error::new(e.kind(), format!("child {pid}: {e}"));
    let mut held = match open(pid as u32) {
        Ok(held) => Kept(held, pid),
        Err(e) => return Err(with_cleanup(e, reap_soon(|| fixture_wait(pid)).map_err(named))),
    };
    let until = Instant::now() + Duration::from_secs(10);
    let end = loop {
        match look(&held) {
            Ok(true) => break Ok(()),
            Ok(false) if Instant::now() < until => std::thread::sleep(Duration::from_millis(1)),
            Ok(false) => break Err(std::io::Error::from(std::io::ErrorKind::TimedOut)),
            Err(e) => break Err(e),
        }
    };
    match end {
        Ok(()) => {
            PIDFDS.with_borrow_mut(|all| all.push(held));
            Ok(pid)
        }
        Err(e) => {
            let cleanup = reap_soon(|| reap(&held).map(|status| status.is_some())).map_err(named);
            if cleanup.is_err() {
                LEFT.with_borrow_mut(|left| left.push(held));
            } else {
                held.1 = 0;
            }
            Err(with_cleanup(e, cleanup))
        }
    }
}

/// Reaps a test child with `reap`, a wait that does not block and gives true when it reaped the child, for at most
/// 10 seconds: a wait that finds the child running, or that gives EINTR, gets a new try. Ok only when a wait reaped
/// the child.
fn reap_soon(mut reap: impl FnMut() -> std::io::Result<bool>) -> std::io::Result<()> {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let again = Instant::now() < until;
        match reap() {
            Ok(true) => return Ok(()),
            Ok(false) if again => {}
            Err(e) if again && e.kind() == std::io::ErrorKind::Interrupted => {}
            Ok(false) => return Err(std::io::Error::other("the child was not reaped")),
            Err(e) => return Err(e),
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Writes the id of a test child whose pidfd is `held`, which the cleanup `cleanup` of a drop did not reap, to the
/// stderr of the process, past the capture of libtest, so the R2 teardown can name it. A write that fails is ignored.
/// ECHILD shows an earlier reap only with proof (`echild_proven`).
#[cfg(feature = "git")]
fn say_left(pid: libc::pid_t, held: &git::Bound, cleanup: std::io::Result<()>) {
    use std::io::Write as _;
    match cleanup {
        Ok(()) => {}
        Err(e) if echild_proven(&e, || pidfd_view(held)) => {}
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "test child {pid} is not reaped: {e}");
        }
    }
}

/// True when the error `e` of a look or a reap through the pidfd of a test child proves that a wait reaped the child:
/// ECHILD, and then a sample of that pidfd (`view`) that shows the release (`reap_shown`). A host policy can give
/// ECHILD for a child that is still attached, so ECHILD alone, or with a sample that failed or shows nothing, is no
/// proof. The tests need a host that shows the release: Linux 6.9 on, or 6.2 on with `/proc`, as R2 has. The test
/// takes the sample only after ECHILD.
fn echild_proven(e: &std::io::Error, view: impl FnOnce() -> PidfdView) -> bool {
    e.raw_os_error() == Some(libc::ECHILD) && reap_shown(&view())
}

/// The error `e` of a test setup, with the error of its cleanup `cleanup` when that failed too.
fn with_cleanup(e: std::io::Error, cleanup: std::io::Result<()>) -> std::io::Error {
    match cleanup {
        Ok(()) => e,
        Err(c) => std::io::Error::new(e.kind(), format!("{e}, then its cleanup: {c}")),
    }
}

/// True when the sample `view` of a pidfd shows the reap: a hangup, or the id -1.
fn reap_shown(view: &PidfdView) -> bool {
    view.revents.is_ok_and(|revents| revents & libc::POLLHUP != 0) || view.info == FdInfo::Id("-1".into())
}

/// What a pidfd shows now, which the test reads itself: its fdinfo, and the bits of a poll that worked
///. `revents` holds the errno of a poll that failed, and EBADF for a `Bound::Pid`, which has no pidfd
#[derive(Clone, Debug)]
struct PidfdView {
    info: FdInfo,
    revents: Result<libc::c_short, i32>,
}

/// The fdinfo of a pidfd, as the test reads it. `Id`: the id of its line `Pid:`. `NoId`: a file with no such line.
/// `NoFile`: no fdinfo, as with no `/proc`. `Failed`: a read that failed, which shows nothing about the host
#[derive(Clone, Debug, PartialEq, Eq)]
enum FdInfo {
    Id(String),
    NoId,
    NoFile,
    Failed,
}

/// The `PidfdView` of the pidfd `held`. A `Bound::Pid` shows nothing. The test reads the fdinfo with one open and at
/// most 4 reads of 4096 bytes in all, with no new try after EINTR, so the read has a bound of its own and does not
/// use the read of frn. It stops at a whole line `Pid:`, so a later read that fails cannot hide that
/// line.
#[cfg(feature = "git")]
fn pidfd_view(held: &git::Bound) -> PidfdView {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let git::Bound::Fd(fd) = held else { return PidfdView { info: FdInfo::NoFile, revents: Err(libc::EBADF) } };
    let fd = fd.as_raw_fd();
    let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: poll reads and writes one live pollfd, and the time 0 makes it return at once.
    let polled = unsafe { libc::poll(&raw mut poll, 1, 0) } >= 0;
    let errno = || std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    let revents = if polled { Ok(poll.revents) } else { Err(errno()) };
    let Ok(path) = std::ffi::CString::new(format!("/proc/self/fdinfo/{fd}")) else {
        return PidfdView { info: FdInfo::Failed, revents };
    };
    // SAFETY: `path` is a live C string, and the call makes no new try after EINTR.
    let file = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if file < 0 {
        let missing = std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT);
        return PidfdView { info: if missing { FdInfo::NoFile } else { FdInfo::Failed }, revents };
    }
    // SAFETY: the open gave this fd, and nothing else owns it.
    let file = unsafe { OwnedFd::from_raw_fd(file) };
    let mut buf = [0u8; 4096];
    let mut got = 0;
    for _ in 0..4 {
        let free = &mut buf[got..];
        // SAFETY: reads at most `free.len()` bytes into the live slice `free`.
        let rc = unsafe { libc::read(file.as_raw_fd(), free.as_mut_ptr().cast(), free.len()) };
        if rc < 0 {
            break;
        }
        got += rc as usize;
        // Only whole lines count, and a file that ends in a part of a line is a failed sample.
        let text = String::from_utf8_lossy(&buf[..got]);
        let whole = |line: &&str| line.ends_with('\n');
        if let Some(id) = text.split_inclusive('\n').filter(whole).find_map(|line| line.strip_prefix("Pid:\t")) {
            return PidfdView { info: FdInfo::Id(id.trim_end().to_owned()), revents };
        }
        if rc == 0 {
            let info = if text.is_empty() || text.ends_with('\n') { FdInfo::NoId } else { FdInfo::Failed };
            return PidfdView { info, revents };
        }
        if got == buf.len() {
            break;
        }
    }
    PidfdView { info: FdInfo::Failed, revents }
}

/// `held_fork_with` with the pidfd of Linux.
#[cfg(feature = "git")]
fn held_fork() -> std::io::Result<libc::pid_t> {
    held_fork_with(git::Bound::of)
}

#[cfg(feature = "git")]
fn fork_kept() -> std::io::Result<libc::pid_t> {
    if !crate::kill::Ticket::take().kept() {
        return Err(std::io::Error::other("Linux could reap a test child by itself"));
    }
    crate::sandbox::fork_end()
}

/// A wait by the id that does not block, for the cleanup of a fixture. It has no seam of frn, so it takes no try that
/// a test scripts (`INTERRUPTS`). Gives true when it reaped the child.
fn fixture_wait(pid: libc::pid_t) -> std::io::Result<bool> {
    let mut status = 0;
    // SAFETY: `status` is a live int.
    match unsafe { libc::waitpid(pid, &raw mut status, libc::WNOHANG) } {
        0 => Ok(false),
        got if got == pid => Ok(true),
        _ => Err(std::io::Error::last_os_error()),
    }
}

// Slow folders do not freeze frn, and grapheme cluster edge cases preserve layout.

/// The paths whose slow calls wait in a test, and the number of calls that wait for each. A held path stands for a
/// folder on a share that does not answer.
static HELD: std::sync::Mutex<Vec<(PathBuf, usize)>> = std::sync::Mutex::new(Vec::new());

/// The start of each slow call on its thread: it waits while a test holds its path.
pub fn wait_if_held(key: &std::path::Path) {
    let mut counted = false;
    loop {
        if let Some((_, n)) = HELD.lock().unwrap().iter_mut().find(|(p, _)| *p == crate::slow::key(key)) {
            *n += usize::from(!std::mem::replace(&mut counted, true));
        } else {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

pub(crate) fn hold(key: &std::path::Path) {
    HELD.lock().unwrap().push((crate::slow::key(key), 0));
}

pub(crate) fn waiting(key: &std::path::Path) -> usize {
    HELD.lock().unwrap().iter().find(|(p, _)| *p == crate::slow::key(key)).map_or(0, |(_, n)| *n)
}

fn release(key: &std::path::Path) {
    HELD.lock().unwrap().retain(|(p, _)| *p != crate::slow::key(key));
}

/// The number of slow calls that ended for each path, so a test knows when a held call has read its file.
static RAN: std::sync::Mutex<Vec<(PathBuf, usize)>> = std::sync::Mutex::new(Vec::new());

/// The end of each slow call on its thread. Only a path that a test waits for counts, so the timing tests pay
/// nothing for it.
pub fn ran(key: &std::path::Path) {
    if let Some((_, n)) = RAN.lock().unwrap().iter_mut().find(|(p, _)| p == key) {
        *n += 1;
    }
}

/// Releases `key`, then waits until the call that waited for it has ended, for 5 seconds at most.
pub(crate) fn release_and_wait(key: &std::path::Path) {
    let key = crate::slow::key(key);
    let mut ran = RAN.lock().unwrap();
    if !ran.iter().any(|(p, _)| *p == key) {
        ran.push((key.clone(), 0));
    }
    drop(ran);
    let count = || RAN.lock().unwrap().iter().find(|(p, _)| *p == key).map_or(0, |(_, n)| *n);
    let (before, end) = (count(), std::time::Instant::now() + std::time::Duration::from_secs(5));
    release(&key);
    while count() == before && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(count() > before, "the held call ends");
}

/// Runs the poll of the main loop until `done`, for 5 seconds at most.
/// Delegates to a non-generic inner loop so `App::poll` is not monomorphized per call site (T0a).
pub fn until(app: &mut App, done: impl Fn(&App) -> bool) -> bool {
    #[inline(never)]
    fn go(app: &mut App, done: &dyn Fn(&App) -> bool) -> bool {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !done(app) && std::time::Instant::now() < end {
            app.poll(&|| false);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        done(app)
    }
    go(app, &done)
}

/// Releases a held path at the end of a test, also when an assertion fails, so no read stays held.
pub(crate) struct Unhold(pub(crate) PathBuf);

impl Drop for Unhold {
    fn drop(&mut self) {
        release(&self.0);
    }
}

/// Held by the tests that call `wait_wake`, so one test does not take the wake of another's call.
static WAKE_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Sleeps until a background call ends or `until`, as the main loop's `poll(2)` on the wake eventfd does (O01). Gives
/// true when the eventfd woke it.
fn wait_wake(until: Instant) -> bool {
    let fd = crate::slow::wake_fd().expect("wake eventfd");
    let ms = until.saturating_duration_since(Instant::now()).as_millis().min(i32::MAX as u128) as i32;
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid `pollfd` for the duration of the call.
    let woke = unsafe { libc::poll(&mut p, 1, ms) } == 1;
    if woke {
        crate::slow::drain_wake();
    }
    woke
}

/// The state change of a forked child that `waitpid` reports.
#[derive(Debug, PartialEq)]
enum Job {
    Stopped(i32),
    Killed(i32),
    Exited(i32),
}

/// Runs `child` in a forked child, which has one thread and its own process group. That group is not orphaned, as the
/// test process, its parent, is in another group of the same session. So Linux stops the child as it stops a job of a
/// shell, and no signal of the child reaches another test. The child ends with the code that `child`
/// gives. It prints nothing, as another thread of the test process can hold the lock of the output.
fn fork_job(child: impl FnOnce() -> i32) -> Forked {
    let ticket = crate::kill::Ticket::take();
    // Without a kept ticket the guard refuses each signal, so a stopped job could not be ended.
    assert!(ticket.kept(), "SIGCHLD does not keep children until their reap");
    // SAFETY: the child runs only `child` and `_exit`; glibc keeps malloc usable in the child of a fork.
    let pid = unsafe { fork() }.unwrap_or_else(|e| panic!("fork: {e}"));
    if pid == 0 {
        // SAFETY: setpgid and _exit take integers only.
        unsafe {
            if libc::setpgid(0, 0) != 0 {
                libc::_exit(98);
            }
            libc::_exit(child());
        }
    }
    Forked { pid, owned: ticket.own(pid).into() }
}

/// A child of `fork_job`, and its ticket for the guard.
struct Forked {
    pid: libc::pid_t,
    owned: std::cell::RefCell<crate::kill::Owned>,
}

/// The next state change of the job. After 10 s, kills it and gives None.
fn next_state(job: &Forked) -> Option<Job> {
    let pid = job.pid;
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        let mut status = 0;
        // SAFETY: `status` is writable; WNOHANG makes the call return at once.
        let rc = unsafe { libc::waitpid(pid, &raw mut status, libc::WUNTRACED | libc::WNOHANG) };
        if rc == pid {
            if !libc::WIFSTOPPED(status) {
                job.owned.borrow_mut().lose();
            }
            return Some(match status {
                s if libc::WIFSTOPPED(s) => Job::Stopped(libc::WSTOPSIG(s)),
                s if libc::WIFSIGNALED(s) => Job::Killed(libc::WTERMSIG(s)),
                s => Job::Exited(libc::WEXITSTATUS(s)),
            });
        }
        // Another reaper took the child, so Linux can give its id to another process: no signal goes to it
        if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
            job.owned.borrow_mut().lose();
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // A refused or failed send leaves the child, as a wait could then hang.
    if crate::kill::signal_pid(&mut job.owned.borrow_mut(), libc::SIGKILL).is_ok() {
        reap(pid);
    }
    job.owned.borrow_mut().lose();
    None
}

/// Waits for the end of `pid`, a child that got SIGKILL, also through EINTR.
fn reap(pid: libc::pid_t) {
    // SAFETY: `pid` is above 0, so the wait is for this one child only.
    while unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) } < 0
        && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
    {}
}

impl Drop for Forked {
    fn drop(&mut self) {
        // As `Kid`: the guard sends only to the child of the ticket before its reap, and the wait comes only after a
        // sent signal, so an assertion that fails cannot leave the job.
        if self.pid > 0 && crate::kill::signal_pid(self.owned.get_mut(), libc::SIGKILL).is_ok() {
            reap(self.pid);
        }
        self.owned.get_mut().lose();
    }
}

fn signal(job: &Forked, sig: libc::c_int) {
    if let Err(e) = crate::kill::signal_pid(&mut job.owned.borrow_mut(), sig) {
        panic!("signal {sig} to {}: {e}", job.pid);
    }
}

/// The fork gate: `fork` below holds it across its `libc::fork()` call, so no two of these calls in one process run at
/// the same time. It orders the forks of one process only: a fork inside a forked child, such as the held-key fork of
/// the writer fixture in term/linux.rs, can run at the same time as a fork in the test process. The test that changes
/// the terminal state that a forked frn copies (`OUT`, `CUT` and `CLOSED` in term/linux.rs) runs in a child of its
/// own.
static FORKS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Before each fork in the tests: sets the one-time state that a child reads, and takes the fork gate. Tests in the test
/// process set the time base of the parser and the wake `eventfd` too. A fork while another thread sets one of them
/// gives a child that waits for that thread for good, as the thread is not in the child.
/// The wake `eventfd` made here is in the descriptor table before the fork, so a child never
/// gets its number without it.
fn before_fork() -> std::sync::MutexGuard<'static, ()> {
    crate::input::settle_epoch();
    let _ = crate::slow::wake_fd();
    FORKS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The fork of the tests: `before_fork`, `slow::hold` and the locks of the test hooks, then `fork`, then the fork gate
/// is released in the parent and in the child. The child then empties its slow queue and pool and makes a wake
/// `eventfd` of its own. Gives 0 in the child, the pid of the child in the parent, or the error of a failed fork, read
/// before the release.
///
/// # Safety
///
/// As `libc::fork` in a process with threads: the child must run only what is safe after such a fork, and end with
/// `_exit`.
pub unsafe fn fork() -> std::io::Result<libc::pid_t> {
    let (forks, slow) = (before_fork(), crate::slow::hold());
    // The locks of the test hooks come last: no thread takes a lock while it holds one of them.
    let _hooks = (REFUSED.lock(), HELD.lock(), RAN.lock(), NO_SWAP.lock(), BAD_SYNC.lock(), NO_NAMELESS.lock());
    let _more = (JOBS.lock(), FIXED.lock(), LANDLOCK.lock());
    #[cfg(feature = "git")]
    let _git_started = git::STARTED.lock();
    // A child that starts a program takes this lock, and would wait for ever when another thread had it at the fork.
    #[cfg(any(feature = "git", feature = "desktop"))]
    let _spawn = crate::spawn::SPAWN_LOCK.lock();
    // SAFETY: the caller keeps the contract of `fork` in a process with threads.
    let pid = unsafe { libc::fork() };
    let err = std::io::Error::last_os_error();
    drop(forks);
    match pid {
        -1 => Err(err),
        0 => {
            slow();
            crate::slow::fresh_wake();
            Ok(0)
        }
        pid => Ok(pid),
    }
}

/// Writes an executable test script while holding the fork gate (`SPAWN_LOCK`, or `FORKS` when subprocess modules
/// are compiled out) so no concurrent `fork()` can inherit the open writable descriptor and cause `ETXTBSY` on a
/// subsequent `execve()`. Drops the guard before returning so callers never deadlock `Command::spawn()`.
pub fn write_exec(path: &Path, content: impl AsRef<[u8]>, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    #[cfg(any(feature = "git", feature = "desktop"))]
    let _guard = crate::spawn::SPAWN_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    #[cfg(not(any(feature = "git", feature = "desktop")))]
    let _guard = FORKS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Spawns a test-only `std::process::Command` while holding the same fork gate as `write_exec` (`SPAWN_LOCK` when
/// subprocess modules are compiled, else `FORKS`), dropping the guard immediately after `spawn()` and before any wait.
/// Prevents a concurrent `fork()` inside `std::process::Command` from inheriting an open writable descriptor from
/// `write_exec` and causing `ETXTBSY`.
pub fn spawn_cmd(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    #[cfg(any(feature = "git", feature = "desktop"))]
    let _guard = crate::spawn::SPAWN_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    #[cfg(not(any(feature = "git", feature = "desktop")))]
    let _guard = FORKS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cmd.spawn()
}

/// Runs a test-only `std::process::Command` to completion through `spawn_cmd` (fork-gated spawn, unlocked wait).
pub fn cmd_status(cmd: &mut std::process::Command) -> std::io::Result<std::process::ExitStatus> {
    spawn_cmd(cmd)?.wait()
}

/// Captures stdout/stderr of a test-only `std::process::Command` through `spawn_cmd` (fork-gated spawn, unlocked wait).
pub fn cmd_output(cmd: &mut std::process::Command) -> std::io::Result<std::process::Output> {
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    spawn_cmd(cmd)?.wait_with_output()
}

/// The action of `sig` now.
fn action(sig: libc::c_int) -> libc::sighandler_t {
    // SAFETY: an all-zero `sigaction` is valid storage, which the call fills.
    let mut old: libc::sigaction = unsafe { std::mem::MaybeUninit::zeroed().assume_init() };
    // SAFETY: `old` is writable; the new action is null, so nothing changes.
    unsafe { libc::sigaction(sig, std::ptr::null(), &raw mut old) };
    old.sa_sigaction
}

// Fix batch 8: data loss and security.

/// The paths whose slow calls get no thread in a test, as if the system could start no more threads.
static REFUSED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

pub fn refused(key: &std::path::Path) -> bool {
    REFUSED.lock().unwrap().contains(&crate::slow::key(key))
}

pub fn refuse(key: &std::path::Path, on: bool) {
    let mut list = REFUSED.lock().unwrap();
    list.retain(|p| *p != crate::slow::key(key));
    if on {
        list.push(crate::slow::key(key));
    }
}

/// The git marks that frn finds for `root`.
#[cfg(feature = "git")]
fn frn_marks(root: &std::path::Path) -> Git {
    let mut repo = Git::default();
    repo.start(root);
    for _ in 0..400 {
        repo.poll(root);
        if !repo.busy() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    repo
}

fn temp_files(dir: &std::path::Path) -> Vec<String> {
    let names = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned());
    names.filter(|n| n.starts_with(".frn-") && n.ends_with('~')).collect()
}

/// The file in each temporary folder of a save in `dir`: the new text before the swap, and the old file after it.
fn staged(dir: &std::path::Path) -> Vec<String> {
    temp_files(dir).iter().map(|n| format!("{n}/s")).collect()
}

// C9: a save never replaces a file that another program changed after frn last looked, and it keeps the old file when
// it changes at the last moment. A "direct" test calls
// `app::write_file` on a thread that waits at a test gate.

/// The files whose save sees a file system with no exchange (C9 T9).
static NO_SWAP: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// The folders whose save gets a folder handle that cannot sync (C9 T19).
static BAD_SYNC: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

pub fn swap_off(path: &std::path::Path) -> bool {
    NO_SWAP.lock().unwrap().contains(&crate::slow::key(path))
}

pub fn sync_off(dir: &std::path::Path) -> bool {
    BAD_SYNC.lock().unwrap().contains(&crate::slow::key(dir))
}

/// The folders that stand for a file system with no `O_TMPFILE`, with each folder in them.
static NO_NAMELESS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

pub fn nameless_off(dir: libc::c_int) -> bool {
    let dir = fs::read_link(format!("/proc/self/fd/{dir}")).unwrap_or_default();
    NO_NAMELESS.lock().unwrap().iter().any(|p| dir.starts_with(p))
}

type AtStep = std::sync::Arc<dyn Fn(&std::path::Path) + Send + Sync>;

/// The jobs that tests run at a step of a write: the step, the folder of the test, and the job.
static JOBS: std::sync::Mutex<Vec<(&str, PathBuf, AtStep)>> = std::sync::Mutex::new(Vec::new());

/// The `step` of a write at `path`. The jobs run on the thread of the write, with its limits.
pub fn at(step: &str, path: &std::path::Path) {
    let mut jobs = JOBS.lock().unwrap().clone();
    jobs.retain(|j| j.0 == step && path.starts_with(&j.1));
    jobs.iter().for_each(|j| j.2(path));
}

/// Runs `job` at each `step` of a write in `dir`.
fn on(step: &'static str, dir: &std::path::Path, job: impl Fn(&std::path::Path) + Send + Sync + 'static) {
    JOBS.lock().unwrap().push((step, dir.to_path_buf(), std::sync::Arc::new(job)));
}

/// The folders that keep their mode, as on FAT, and the error of a change. With 0 there is no error, as with `quiet`.
static FIXED: std::sync::Mutex<Vec<(PathBuf, i32)>> = std::sync::Mutex::new(Vec::new());

pub fn fixed_mode(path: &std::path::Path) -> Option<std::io::Result<()>> {
    let code = FIXED.lock().unwrap().iter().find(|f| f.0 == path)?.1;
    Some(if code == 0 { Ok(()) } else { Err(std::io::Error::from_raw_os_error(code)) })
}

/// Another result of a Landlock call for a thread that writes in a folder: the folder, the call, and the ABI or the error.
type Faked = (PathBuf, &'static str, Result<i64, i32>);
static LANDLOCK: std::sync::Mutex<Vec<Faked>> = std::sync::Mutex::new(Vec::new());

/// One call of `writelock::Own::confine` for the folders `dirs`.
pub fn landlock_call<T: 'static>(
    name: &str,
    dirs: &[&fs::File],
    real: impl FnOnce() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let dir = fs::read_link(crate::fsio::fd_path(dirs[0]))?;
    let fake = LANDLOCK.lock().unwrap().iter().find(|f| f.1 == name && dir.starts_with(&f.0)).map(|f| f.2);
    match fake {
        None => real(),
        Some(Err(code)) => Err(std::io::Error::from_raw_os_error(code)),
        Some(Ok(abi)) => Ok(*(Box::new(abi) as Box<dyn std::any::Any>).downcast().expect("only `abi` is a number")),
    }
}

thread_local! {
    static REAL_ROOT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The user id that `trash` takes for root: the owner of `/`, or the one of the release in `real_root`.
pub fn root_id() -> u32 {
    use std::os::unix::fs::MetadataExt;
    if REAL_ROOT.get() { crate::trash::ROOT } else { fs::metadata("/").unwrap().uid() }
}

/// Runs `job` with the user id of root that the release uses.
fn real_root<T>(job: impl FnOnce() -> T) -> T {
    REAL_ROOT.set(true);
    let got = job();
    REAL_ROOT.set(false);
    got
}

/// Runs `job` on a thread and gives its result, so that a test can wait for it with a deadline.
fn spawned<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> std::sync::mpsc::Receiver<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(job());
    });
    rx
}

/// The result of a `spawned` job, for 10 seconds at most.
pub(crate) fn within<T>(rx: &std::sync::mpsc::Receiver<T>) -> T {
    rx.recv_timeout(Duration::from_secs(10)).expect("the call ends within 10 seconds")
}

/// Waits until one call waits at the held `gate`, for 5 seconds at most.
pub(crate) fn wait_at(gate: &std::path::Path) {
    let end = Instant::now() + Duration::from_secs(5);
    while waiting(gate) == 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(waiting(gate), 1, "a call waits at {}", gate.display());
}

fn select(app: &mut App, a: Pos, z: Pos) {
    let buf = &mut app.doc.as_mut().unwrap().buf;
    buf.horizontal(a, false);
    buf.horizontal(z, true);
}

fn cur(app: &App) -> Pos {
    app.doc.as_ref().unwrap().buf.cur
}

fn ctrl_key(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::CONTROL));
}

/// A run of this test binary that runs only the test `name`, with the variable `var` set.
fn helper(name: &str, var: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args([name, "--exact", "--nocapture", "--test-threads=1"]).env(var, "1").stdin(std::process::Stdio::null());
    cmd
}

/// For the S6 test, in its own process: the panic hook of frn gets a message with an escape sequence.
#[test]
fn panic_hook_helper_sanitizes_escape() {
    if std::env::var_os("FRN_PANIC_ESC_TEST").is_some() {
        crate::hook();
        panic!("quoted \x1b[2J text");
    }
}

#[test]
fn the_panic_note_shows_no_control_character_of_its_message() {
    // S6: a panic message can quote file text, and the hook wrote it raw to the terminal.
    let mut cmd = helper("tests::panic_hook_helper_sanitizes_escape", "FRN_PANIC_ESC_TEST");
    cmd.env("RUST_BACKTRACE", "0");
    let out = cmd_output(&mut cmd).unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && stdout.contains("1 failed"), "helper did not run: {stdout}");
    assert!(err.contains("quoted") && !err.contains('\x1b'), "{err:?}");
    // RUST_BACKTRACE gives the trace of the panic in unstripped debug builds.
    let mut cmd = helper("tests::panic_hook_helper_sanitizes_escape", "FRN_PANIC_ESC_TEST");
    cmd.env("RUST_BACKTRACE", "1");
    let out = cmd_output(&mut cmd).unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && stdout.contains("1 failed"), "helper did not run: {stdout}");
    if cfg!(debug_assertions) {
        assert!(err.contains("panic_hook_helper_sanitizes_escape") && !err.contains('\x1b'), "{err:?}");
    } else {
        assert!(err.contains("frn panicked at") && err.contains("quoted") && !err.contains('\x1b'), "{err:?}");
    }
}

/// Takes the right to list `dir` away, or gives it back.
fn lock(dir: &std::path::Path, on: bool) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(if on { 0o300 } else { 0o755 })).unwrap();
}

// C11: the editor line budget. L line breaks are enough for each boundary, so each input is at most 2 MiB.
const L: usize = preview::MAX_LINES;

fn doc_is(app: &App, name: &str) -> bool {
    app.doc.as_ref().is_some_and(|d| d.path.ends_with(name))
}

/// C10: moves `path` to `<path>.old` and puts a new item at `path`: an empty folder for a folder, else a file that
/// holds "other".
fn swap(path: &std::path::Path) {
    let old = PathBuf::from(format!("{}.old", path.display()));
    fs::rename(path, &old).unwrap();
    if old.is_dir() { fs::create_dir(path).unwrap() } else { fs::write(path, "other").unwrap() }
}

/// C10: an app on `root` with its Trash next to the root.
fn trash_app(root: &std::path::Path) -> (App, PathBuf) {
    let mut app = App::new(root.to_path_buf());
    app.trash = Some(root.with_file_name("Trash"));
    (app, root.with_file_name("Trash"))
}

fn msg(app: &App) -> &str {
    app.msg.as_ref().map_or("", |m| m.0.as_str())
}

// Branch badge, `↑` ahead marks, and closed-folder git letters. Each test body runs under
// `spawned` and `within`, so no fixture git and no poll can hold the suite. Each test makes its
// fixture on the test thread, so the fixture goes when the test ends, also in the last test.

/// Runs git in `dir` as `git_ok` does, with no system, global or hook config and no signing. `git::finish` stops git
/// with its process group and reaps it after 5 seconds, so no hook or config can hold the test.
#[cfg(feature = "git")]
fn g1_git(dir: &std::path::Path, args: &[&str]) -> bool {
    let mut git = crate::spawn::Command::new("git");
    git.args(["-c", "user.name=frn", "-c", "user.email=frn@example.invalid", "-c", "init.defaultBranch=main"])
        .args(["-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false"])
        .args(args)
        .envs([("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", "/dev/null")])
        .current_dir(dir)
        .stdin(crate::spawn::Stdio::null())
        .stderr(crate::spawn::Stdio::null());
    let out = git::finish(git, by(Duration::from_secs(5)), &std::sync::atomic::AtomicBool::new(false));
    out.is_some_and(|out| out.status.success())
}

/// A repo in the fixture `root` whose `main` tracks `origin/main` of the bare repo `o.git` beside it. `main` is 2
/// commits ahead (a.rs changed, z.toml changed and then changed back) and 1 behind (A/inner.md changed on `origin`).
/// None when git or its sandbox is not on this host.
#[cfg(feature = "git")]
fn g1_repo(root: PathBuf) -> Option<PathBuf> {
    let root = fs::canonicalize(root).unwrap();
    fs::remove_dir_all(root.join(".git")).unwrap();
    if !g1_git(&root, &["init", "-q"]) {
        no_repo_here("this test");
        return None;
    }
    if !git_sandbox_here(&root) {
        return None;
    }
    let outer = root.parent().unwrap();
    let commit = |files: &[(&str, &str)], msg: &str| {
        files.iter().for_each(|(file, text)| fs::write(root.join(file), text).unwrap());
        assert!(g1_git(&root, &["commit", "-q", "-a", "-m", msg]), "{msg}");
    };
    assert!(g1_git(outer, &["init", "-q", "--bare", "o.git"]));
    assert!(g1_git(&root, &["add", "."]) && g1_git(&root, &["commit", "-q", "-m", "one"]));
    assert!(g1_git(&root, &["remote", "add", "origin", outer.join("o.git").to_str().unwrap()]));
    assert!(g1_git(&root, &["push", "-q", "-u", "origin", "main"]));
    assert!(g1_git(&root, &["checkout", "-q", "-b", "side"]));
    commit(&[("A/inner.md", "# theirs\n")], "theirs");
    assert!(g1_git(&root, &["push", "-q", "origin", "side:main"]) && g1_git(&root, &["checkout", "-q", "main"]));
    commit(&[("a.rs", "fn main() { two() }\n"), ("z.toml", "x = 2\n")], "two");
    commit(&[("z.toml", "x = 1\n")], "three");
    Some(root)
}

/// Polls git until `done`, for 10 seconds at most, so the thread of the test body ends too.
fn g1_until(app: &mut App, done: impl Fn(&App) -> bool) {
    #[inline(never)]
    fn go(app: &mut App, done: &dyn Fn(&App) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done(app) {
            assert!(Instant::now() < end, "git did not get there in 10 seconds");
            app.poll_git();
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    go(app, &done);
}

// Gutter diff marks and hunk jumps.

/// Pumps the git, file and gutter polls in main-loop order until `done`, for 10 seconds at most. Gives true when the
/// last git poll asked for a draw. Delegates to a non-generic inner loop (T0a).
fn g2a_until(app: &mut App, done: impl Fn(&App) -> bool) -> bool {
    #[inline(never)]
    fn go(app: &mut App, done: &dyn Fn(&App) -> bool) -> bool {
        let (end, mut drawn) = (Instant::now() + Duration::from_secs(10), false);
        while !done(app) {
            assert!(Instant::now() < end, "the gutter did not get there in 10 seconds");
            (drawn, _) = (app.poll_git(), app.poll(&|| false) | app.poll_gutter());
            std::thread::sleep(Duration::from_millis(5));
        }
        drawn
    }
    go(app, &done)
}

/// The gutter of the open file for its identity now.
#[cfg(feature = "git")]
fn g2a_gut(app: &App) -> Option<git::Gut> {
    app.git.gut(app.gutter_tag().as_ref()).cloned()
}

#[cfg(feature = "git")]
fn g2a_marks(stops: &[usize]) -> Option<git::Gut> {
    Some(git::Gut::Marks(Hunks { stops: stops.to_vec() }))
}

// Alt-D diff view and preview gutter.
const G2B_ALT_D: KeyEvent = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT);

/// The note of the open diff, and the sign and the text of each row.
#[cfg(feature = "git")]
fn g2b_view(app: &App) -> (String, String) {
    let gut = app.git.gut(app.gutter_tag().as_ref());
    let rows = if let Some(git::Gut::Rows(rows, ..) | git::Gut::Log(rows, ..)) = gut { &rows[..] } else { &[] };
    (app.diff_note(gut).into(), rows.iter().map(|r| format!("{}{}|", r.0, r.3)).collect())
}

// Alt-C single-scope commits.
const G3A_ALT_C: KeyEvent = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT);

/// The fixture `root` as a repo with one commit, its own name, no signing and hook folder; None without git or sandbox.
#[cfg(feature = "git")]
fn g3a_repo(root: PathBuf) -> Option<PathBuf> {
    let root = fs::canonicalize(root).unwrap();
    fs::remove_dir_all(root.join(".git")).unwrap();
    let here = g1_git(&root, &["init", "-q"]) || (no_repo_here("this test"), false).1;
    (here && git_sandbox_here(&root)).then_some(())?;
    let set = "[user]\nname=frn\nemail=frn@example.invalid\n[commit]\ngpgSign=false\n[core]\nhooksPath=.git/hooks\n";
    fs::write(root.join(".git/config"), fs::read_to_string(root.join(".git/config")).unwrap() + set).unwrap();
    assert!(g1_git(&root, &["--literal-pathspecs", "add", "."]) && g1_git(&root, &["commit", "-q", "-m", "one"]));
    Some(root)
}

// Alt-L commit log viewer.
const G5B_ALT_L: KeyEvent = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::ALT);

// Alt-P allowlisted push. Each test has a private home under the runtime folder that passes the trust checks.
const G3B_ALT_P: KeyEvent = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT);

/// Serializes Wave 2a tests that park workers on `hold()` gates so parallel test runs never saturate `slow::POOL`.
pub(crate) fn w2a_hold_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn wait_filter(tree: &mut Tree) {
    let end = Instant::now() + Duration::from_secs(5);
    while tree.filter_status().0 && Instant::now() < end {
        tree.poll();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!tree.filter_status().0, "recursive scan finishes");
}

#[test]
fn sigset_zero_initialized_runtime_and_source() {
    // Runtime check: bytes beyond the first 8-byte word of sigset_t are zero-initialized.
    let set = crate::input::test_set_of(&[libc::SIGTERM, libc::SIGINT]);
    // SAFETY: reading the raw byte representation of an initialized `libc::sigset_t`.
    let bytes =
        unsafe { std::slice::from_raw_parts((&raw const set).cast::<u8>(), std::mem::size_of::<libc::sigset_t>()) };
    assert_eq!(unsafe { libc::sigismember(&raw const set, libc::SIGTERM) }, 1);
    assert_eq!(unsafe { libc::sigismember(&raw const set, libc::SIGINT) }, 1);
    assert_eq!(unsafe { libc::sigismember(&raw const set, libc::SIGHUP) }, 0);
    assert!(bytes.len() > 8 && bytes[8..].iter().all(|&b| b == 0), "uninitialized padding bytes in sigset_t");

    // Source scan: zero `MaybeUninit::<libc::sigset_t>::uninit()` anywhere in `src/` (outside tests/comments).
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    fn scan(dir: &Path, hits: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let p = entry.path();
            if p.is_dir() {
                scan(&p, hits);
            } else if p.extension().is_some_and(|e| e == "rs") && p.file_name().is_some_and(|n| n != "tests.rs") {
                for (i, line) in fs::read_to_string(&p).unwrap().lines().enumerate() {
                    let code = line.split("//").next().unwrap_or("");
                    if code.contains("MaybeUninit::<libc::sigset_t>::uninit") {
                        hits.push(format!("{}:{}", p.display(), i + 1));
                    }
                }
            }
        }
    }
    let mut hits = Vec::new();
    scan(&src_dir, &mut hits);
    assert!(hits.is_empty(), "found uninit sigset_t in src: {hits:?}");
}

fn r11_wait_held(p: &Path) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while waiting(p) == 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(2));
    }
    waiting(p) > 0
}
