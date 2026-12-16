//! frn: a fast Linux terminal file browser and editor built for Omarchy.
mod app;
mod buffer;
mod clip;
#[cfg(feature = "git-write")]
mod commit;
#[cfg(feature = "git")]
mod diff;
mod event;
mod fsio;
#[cfg(feature = "git")]
mod git;
#[cfg(not(feature = "git"))]
#[path = "git_stub.rs"]
mod git;
mod input;
mod keymap;
#[cfg(any(feature = "git", feature = "desktop", test))]
mod kill;
mod pathbar;
mod preview;
#[cfg(feature = "git-write")]
mod push;
#[cfg(feature = "git")]
mod sandbox;
mod search;
mod simd;
mod slow;
#[cfg(any(feature = "git", feature = "desktop"))]
mod spawn;
#[cfg(feature = "git")]
mod stage;
mod syntax;
mod term;
#[cfg(test)]
mod tests;
mod text;
mod trash;
mod tree;
mod ui;
mod watch;
mod width_table;
mod writelock;

#[cfg(test)]
use input::SIGNAL;
use input::catch_signals;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Fallback poll interval when Linux `inotify` is not covering a directory.
const TICK: Duration = Duration::from_secs(1);
/// Max time spent draining non-paste input events before painting a frame (60 FPS smooth scrolling).
const FRAME_BUDGET: Duration = Duration::from_millis(16);
/// How often a long paste burst stops to take and draw finished background results.
const BURST_POLL: Duration = Duration::from_millis(50);
/// Safety tick interval when Linux `inotify` covers all watched local directories.
const WATCH_SAFETY_TICK: Duration = Duration::from_secs(30);
/// How long frn waits for the start path.
const START: Duration = Duration::from_secs(10);

/// A new empty set with its own random hash keys, as `HashSet::new` gives it. The uses of one item type share one
/// copy, so the keys are not read inline at each new set.
#[inline(never)]
fn new_set<T>() -> std::collections::HashSet<T> {
    std::collections::HashSet::new()
}

/// A new empty map, as `new_set`.
#[inline(never)]
fn new_map<K, V>() -> std::collections::HashMap<K, V> {
    std::collections::HashMap::new()
}

const USAGE: &str = concat!(
    "frn ",
    env!("CARGO_PKG_VERSION"),
    " - fast Linux terminal file browser and editor\n\n",
    "Usage: frn [OPTIONS] [+LINE[:COL]] [PATH | FILE[:LINE[:COL]]]\n\n",
    "Options:\n",
    "  --theme <ansi|mocha|mono>  Color palette: ansi (default) uses the terminal palette\n",
    "                             (or FRN_THEME; NO_COLOR selects mono)\n",
    "  --write-cwd <PATH>         Write final folder path to PATH on clean exit\n",
    "  -V, --version              Print version\n",
    "  -h, --help                 Print this help\n",
);

#[derive(Debug, PartialEq, Eq)]
pub enum CliAction {
    Version,
    Help,
    Run { path: Option<OsString>, pos: Option<buffer::Pos>, theme: Option<String>, write_cwd: Option<PathBuf> },
}

#[derive(Debug, PartialEq, Eq)]
pub struct StartTarget {
    pub root: PathBuf,
    pub open: Option<(PathBuf, Option<buffer::Pos>)>,
    pub(crate) root_pin: Option<app::RootPin>,
    /// The file of `open` is not on the disk yet.
    pub new: bool,
}

fn clean_os(arg: &OsStr) -> String {
    let text = arg.to_string_lossy();
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if crate::text::bad_char(c) {
            match c {
                '\t' => out.push_str("\\t"),
                '\r' => out.push_str("\\r"),
                '\n' => out.push_str("\\n"),
                _ => {
                    let (mut n, mut hex, mut k) = (u32::from(c), [0u8; 6], 6usize);
                    loop {
                        k -= 1;
                        hex[k] = b"0123456789abcdef"[(n & 0xf) as usize];
                        n >>= 4;
                        if n == 0 {
                            break;
                        }
                    }
                    out.push_str("\\u{");
                    out.push_str(std::str::from_utf8(crate::text::slice_from(&hex, k)).unwrap_or(""));
                    out.push('}');
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Reads the arguments. After the first `--`, one more `--` right behind it is skipped when an argument follows, because
/// a launcher puts its own `--` before the one of `sudoedit`. `+LINE[:COL]` before the path, on either side of `--`, is
/// the place in it, as `less` gives it. With no path after it, it is a file name.
pub fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<CliAction, String> {
    let mut iter = args.into_iter().skip(1);
    let (mut path, mut pos, mut theme, mut write_cwd) = (None, None, None, None);
    // `spare` is a skipped `--` or a `+LINE`: the file name when no path comes after it.
    let (mut spare, mut literal, mut extra) = (None, false, false);
    while let Some(arg) = iter.next() {
        if std::mem::take(&mut extra) && arg == "--" {
            spare = Some(arg);
            continue;
        }
        if !literal && let Some(s) = arg.to_str() {
            let (name, value) = s.split_once('=').map_or((s, None), |(name, value)| (name, Some(value)));
            match (name, value) {
                ("--", None) => {
                    literal = true;
                    extra = path.is_none() && pos.is_none();
                    continue;
                }
                ("-V" | "--version", None) => return Ok(CliAction::Version),
                ("-h" | "--help", None) => return Ok(CliAction::Help),
                ("--theme" | "--write-cwd", _) => {
                    let cwd = name == "--write-cwd";
                    if cwd && write_cwd.is_some() {
                        return Err("duplicate --write-cwd".into());
                    }
                    let Some(val) = (match value {
                        Some(val) => Some(val.into()),
                        None => iter.next(),
                    }) else {
                        return Err(format!("missing value for {name}"));
                    };
                    if !cwd {
                        theme = Some(val.to_string_lossy().into_owned());
                    } else if val.is_empty() {
                        return Err("empty path for --write-cwd".into());
                    } else {
                        write_cwd = Some(PathBuf::from(val));
                    }
                    continue;
                }
                _ if s.starts_with('-') && s != "-" => {
                    return Err(format!("unknown option '{}'", clean_os(&arg)));
                }
                _ => {}
            }
        }
        if path.is_some() {
            return Err(format!("unexpected extra argument '{}'", clean_os(&arg)));
        }
        if pos.is_none() {
            pos = arg.to_str().and_then(|s| s.strip_prefix('+')).and_then(buffer::place);
            if pos.is_some() {
                spare = Some(arg);
                continue;
            }
        }
        path = Some(arg);
    }
    if path.is_none() && spare.is_some() {
        (path, pos) = (spare, None);
    }
    Ok(CliAction::Run { path, pos, theme, write_cwd })
}

/// Ends frn before its session with the line of `e` and status 2. An ending signal still ends frn during the write.
#[inline(never)]
fn refuse(e: &str) -> ! {
    input::with_endings_open(|| say(2, &format!("frn: {e}\n")));
    std::process::exit(2);
}

fn main() {
    // The help, the version and the errors of the arguments go out before frn blocks its signals, so Ctrl-C and TERM
    // end frn also when stdout or stderr takes no bytes.
    let (path, pos, theme_flag, write_cwd_path) = match parse_args(std::env::args_os()) {
        Ok(CliAction::Version) => {
            say(1, concat!("frn ", env!("CARGO_PKG_VERSION"), "\n"));
            return;
        }
        Ok(CliAction::Help) => {
            say(1, USAGE);
            return;
        }
        Ok(CliAction::Run { path, pos, theme, write_cwd }) => (path, pos, theme, write_cwd),
        Err(e) => refuse(&e),
    };
    let env_theme = std::env::var("FRN_THEME").ok();
    let no_color = std::env::var_os("NO_COLOR");
    match ui::resolve_theme(theme_flag.as_deref(), env_theme.as_deref(), no_color.as_deref()) {
        Ok(t) => ui::set_theme(t),
        Err(e) => refuse(&e),
    }
    // Before any thread starts, so only the main loop takes the signals of frn.
    if let Err(e) = input::block_signals() {
        refuse(&format!("cannot block the signals of frn: {e}"));
    }
    let target = match start(path.as_deref().unwrap_or(".".as_ref()), pos, START) {
        Ok(target) => target,
        Err(e) => refuse(&e),
    };
    let (restored, outcome) = run(target);
    let code = finish(restored, outcome, write_cwd_path.as_deref(), &mut tell);
    if code != 0 {
        std::process::exit(code);
    }
}

/// The status of frn after its terminal session, and its cwd write, in this order:
/// 1. A failed put-back gives 1 and its line, and no cwd, also after an ending signal: the terminal can still be raw
///    or in the alternate screen. It goes before the ending signals open, so one that waits cannot hide it.
/// 2. An ending signal gives 128 + signal and no cwd. Its error is not printed: stderr can be a terminal that stopped
///    taking bytes, and a blocking write there would hold the exit. From here an ending signal ends frn
///    at once, so a signal during the cwd write gives its status and not 0, and one that waits ends frn now.
/// 3. An error of the session gives 1 and its line, and no cwd, also when the line cannot go out.
/// 4. Else 0, after the cwd write when it was asked for, or 1 and its line when that write fails.
#[inline(never)]
fn finish(
    restored: io::Result<()>,
    outcome: io::Result<Option<PathBuf>>,
    cwd: Option<&Path>,
    tell: &mut dyn FnMut(String),
) -> i32 {
    if let Err(e) = restored {
        // Both lines go out in one write, with one time limit.
        let mut lines = format!("frn: cannot restore the terminal: {e}");
        if let Err(e) = outcome {
            lines.push_str(&format!("\nfrn: {e}"));
        }
        tell(lines);
        return 1;
    }
    // An ending that frn took goes before the default actions of `end_session`, so no tty stop can meet it
    //. One that the action `noted` of a failed job step keeps after this look ends frn in `end_session`
    if let Some(sig) = input::ended_by() {
        return 128 + sig;
    }
    input::end_session();
    match (outcome, cwd) {
        (Ok(Some(root)), Some(dest)) => match write_cwd(dest, &root) {
            Ok(()) => 0,
            Err(e) => {
                tell(format!("frn: cannot write cwd to {}: {e}", clean_os(dest.as_os_str())));
                1
            }
        },
        (Ok(_), _) => 0,
        (Err(e), _) => {
            tell(format!("frn: {e}"));
            1
        }
    }
}

/// The start target, read on its own thread, so a slow mount that does not answer ends frn with an error.
/// The terminal is not raw yet, so Ctrl-C works while frn waits.
fn start(arg: &OsStr, pos: Option<buffer::Pos>, limit: Duration) -> Result<StartTarget, String> {
    let (tx, rx) = slow::once();
    let arg = arg.to_os_string();
    slow::spawn(&PathBuf::from(&arg), move || tx.send(resolve(&arg, pos)));
    input::with_endings_open(|| rx.recv_timeout(limit))
        .unwrap_or_else(|_| Err("the start folder does not answer".into()))
}

/// Resolves a CLI target: a folder, a file, `file:line[:col]`, or a new file in a folder that is there. Checks the
/// literal path first so filenames holding colons work cleanly, pinning the folder descriptor (`RootPin`) once through
/// `O_PATH` so startup preserves root identity and `no_symlinks` without a second symlink-allowing lookup. With the
/// place `pos` of a `+LINE`, the path is only literal.
#[inline(never)]
fn resolve(arg: &OsStr, mut pos: Option<buffer::Pos>) -> Result<StartTarget, String> {
    let fail = |e: io::Error| format!("{}: {e}", clean_os(arg));
    let mut found = app::canon_start_target(Path::new(arg));
    if pos.is_none()
        && let Err(app::StartErr::Missing(_)) = found
        && let Some((file, at)) = arg.to_str().and_then(pathbar::split_place)
    {
        let placed = app::canon_start_target(Path::new(file));
        if !matches!(placed, Err(app::StartErr::Missing(_))) {
            (found, pos) = (placed, Some(at));
        }
    }
    let (path, is_dir, root_pin) = match found {
        Ok(found) => found,
        Err(app::StartErr::Missing(e)) => {
            let (path, pin) = app::canon_new_target(Path::new(arg), e).map_err(fail)?;
            return Ok(StartTarget {
                root: pin.real.clone(),
                open: Some((path, None)),
                root_pin: Some(pin),
                new: true,
            });
        }
        Err(app::StartErr::Failed(e)) => return Err(fail(e)),
    };
    if is_dir {
        if pos.is_some() {
            return Err(format!("{} is a folder, not a file", clean_os(arg)));
        }
        return Ok(StartTarget { root: path, open: None, root_pin, new: false });
    }
    // A file always has a folder above it.
    let root = path.parent().unwrap_or(&path).to_path_buf();
    Ok(StartTarget { root, open: Some((path, pos)), root_pin, new: false })
}

/// Writes the final tree root to `dest` for shell `cd`-on-exit wrappers without following symlinks.
#[inline(never)]
pub fn write_cwd(dest: &Path, root: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    // `O_NOFOLLOW` refuses symlinks at `dest`, `O_NONBLOCK` keeps a FIFO from blocking, and no `O_TRUNC` leaves an
    // existing file intact until the opened descriptor is checked. `open_at` gives a new path the private mode 0600.
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_NONBLOCK | libc::O_NOFOLLOW;
    let mut file = fsio::open_at(libc::AT_FDCWD, dest, flags)?;
    // Check the opened descriptor itself, so a non-regular file at `dest` is never truncated or written.
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "refusing to write cwd to a non-regular file"));
    }
    file.set_len(0)?;
    file.write_all(root.as_os_str().as_bytes())
}

/// Draws a frame. Gives false when the write was cut short, so the frame is owed.
/// The watch work of one pass of the main loop: the events in the kernel when `wake`, and a hit that job control held
/// back (`held`). When a stop, continue, loss of the terminal or ending comes before or during the drain, during the
/// sync that a reset or a moved folder asks for, or after that sync, the hit stays in `held` with the sync owed
/// (`resync`), and no reconciliation runs, so job control goes first. That work can read from a stalled mount
///. Gives None then, and else true when the app needs a draw. Job control that comes during the refresh goes
/// before the tick of a rearm, which stays owed in `held`.
#[inline(never)]
fn watch_pass(
    w: &mut watch::Watcher,
    app: &mut app::App,
    wake: bool,
    held: &mut Option<watch::WatchHit>,
    resync: &mut bool,
    last_tick: &mut Instant,
) -> Option<bool> {
    let mut hit = held.take().unwrap_or_default();
    // A drain also does the rebinds that job control came before.
    if wake || w.owes() {
        hit.merge(w.drain());
    }
    let rearm = hit.overflow || hit.topology;
    // Re-register before any reconciliation so changes made after the reset are not missed.
    if hit.deferred || input::job_pending() {
        *resync |= rearm;
        hit.deferred = false;
        if !hit.is_empty() {
            *held = Some(hit);
        }
        return None;
    }
    if rearm {
        let mut rebind = app.tree.take_watch_rebind();
        let dropped = w.drop_subtrees(&mut rebind);
        if !dropped || !w.sync_nonblocking(app.watch_dirs()) || input::job_pending() {
            app.tree.extend_watch_rebind(rebind);
            *resync = true;
            hit.deferred = false;
            if !hit.is_empty() {
                *held = Some(hit);
            }
            return None;
        }
    }
    let mut draw = false;
    if !hit.dirs.is_empty() || !hit.files.is_empty() {
        draw |= app.refresh_watched_hit(&hit.dirs, &hit.files, &input::job_pending);
        #[cfg(test)]
        input::mid_pass();
    }
    if rearm || hit.tick {
        if input::job_pending() {
            *held = Some(watch::WatchHit { tick: true, ..Default::default() });
            return Some(draw);
        }
        draw |= app.tick_async();
        *last_tick = Instant::now();
    }
    Some(draw)
}

/// The work of one pass of the main loop after its keys: the watch work (`watch_pass`), the results of background
/// calls, the timers and the ticks. A stop, continue, loss of the terminal or ending that came during the keys or the
/// watch work, or a quit that a key asked for, goes first: the pass then does no more of this work, a hit stays held,
/// and the next pass does the work after job control. This holds also for a fallback tick that is due, as a tick can
/// read from a stalled mount. The pass ends the deferral of the preview that the keys asked for, and
/// starts a preview that they queued only after that check, as its read can wait on a stalled mount too. It checks
/// again before each later stage that can wait. Gives true when the app needs a draw.
#[inline(never)]
fn reconcile(
    watcher: &mut Option<watch::Watcher>,
    app: &mut app::App,
    watch_wake: bool,
    focused: bool,
    held: &mut Option<watch::WatchHit>,
    resync: &mut bool,
    last_tick: &mut Instant,
) -> bool {
    app.stop_deferring_preview();
    if app.quit || input::job_pending() {
        return false;
    }
    let mut draw = app.flush_preview();
    if input::job_pending() {
        return draw;
    }
    draw |= app.owed_files(&input::job_pending);
    if input::job_pending() {
        return draw;
    }
    let watch_active = focused || app.following();
    if (watch_wake || (watch_active && held.is_some()))
        && let Some(w) = watcher
    {
        let Some(watched) = watch_pass(w, app, watch_wake, held, resync, last_tick) else { return draw };
        draw |= watched;
        if input::job_pending() {
            return draw;
        }
    }
    let now = Instant::now();
    draw |= app.poll_git() | app.poll(&input::job_pending) | app.expire(now) | app.flush_title(now);
    #[cfg(test)]
    input::mid_pass();
    // The poll can end a save that quits, so a quit goes before the tick too.
    if app.quit || input::job_pending() {
        return draw;
    }
    draw |= app.poll_gutter();
    let watched_now = watcher.as_ref().is_some_and(watch::Watcher::fully_watched) && !app.retry_waits();
    if focused {
        // Always honor debounced content-watch git refreshes even when watch coverage is partial.
        app.tick_git();
        if watched_now {
            if last_tick.elapsed() >= WATCH_SAFETY_TICK {
                draw |= app.tick_async();
                *last_tick = Instant::now();
            }
        } else if last_tick.elapsed() >= TICK {
            draw |= app.tick_async();
            *last_tick = Instant::now();
            // Unavailable or incomplete watches are retried at each fallback tick, even with no redraw.
            *resync = true;
            if watcher.is_none() {
                *watcher = watch::Watcher::new();
            }
        }
    } else if app.following() && (!watched_now || app.follow_needs_poll()) && last_tick.elapsed() >= TICK {
        // Unfocused F8 follow fallback when inotify watch registration failed/incomplete or the open file has
        // multiple hard links that can be written from an unwatched directory.
        draw |= app.tick_follow_fallback();
        *last_tick = Instant::now();
        if !watched_now {
            *resync = true;
            if watcher.is_none() {
                *watcher = watch::Watcher::new();
            }
        }
    }
    draw
}

/// The poll in a burst of pasted keys. A quit or job control that comes by the poll, such as the end of a save that
/// quits, goes before the frame, which then stays owed: with a full output queue its write has no time limit, and it
/// would hold the put-back of the terminal. None when the poll changed nothing, else true when a
/// frame is still owed.
fn burst_poll(
    app: &mut app::App,
    poll: impl FnOnce(&mut app::App) -> bool,
    frame: impl FnOnce(&mut app::App) -> io::Result<bool>,
) -> io::Result<Option<bool>> {
    if !poll(app) {
        return Ok(None);
    }
    if app.quit || input::job_pending() {
        return Ok(Some(true));
    }
    frame(app).map(|drawn| Some(!drawn))
}

/// Takes the owed work in `flag`, a frame or a sync of the watches, when no job control waits. Else the work stays owed
fn due(flag: &mut bool) -> bool {
    !input::job_pending() && std::mem::take(flag)
}

type WatchStamp = Option<(u64, [Option<PathBuf>; 3])>;

#[inline(never)]
fn sync_watches(w: &mut watch::Watcher, app: &mut app::App, resync: &mut bool, stamp: &mut WatchStamp) -> bool {
    let gen_id = app.tree.watch_gen;
    *resync |= w.has_ready_admits()
        || app.tree.has_watch_rebind()
        || stamp
            .as_ref()
            .is_none_or(|(g, p)| *g != gen_id || p.each_ref().map(Option::as_deref) != app.watch_parents());
    if !due(resync) {
        return false;
    }
    let mut rebind = app.tree.take_watch_rebind();
    if !w.drop_subtrees(&mut rebind) {
        app.tree.extend_watch_rebind(rebind);
        *resync = true;
        return false;
    }
    *resync = !w.sync_nonblocking(app.watch_dirs());
    _ = (!*resync).then(|| *stamp = Some((gen_id, app.watch_parents().map(|p| p.map(Path::to_path_buf)))));
    true
}

fn watch_fd_for(watcher: Option<&watch::Watcher>, app: &app::App, focused: bool) -> Option<i32> {
    watcher.filter(|_| focused || app.following()).and_then(watch::Watcher::fd)
}

/// Computes the main-loop wait deadline. Focused runs always honor `app.git_wait()` (including pending 300 ms
/// `git_debounce` under partial watch coverage). Unfocused runs stay 0-wakeup unless `F8` follow is active with
/// unavailable/incomplete inotify watches.
fn loop_wait(
    focused: bool,
    following: bool,
    fully_watched: bool,
    app: &app::App,
    last_tick: Instant,
    now: Instant,
) -> Option<Duration> {
    let mut wait: Option<Duration> = if focused {
        let tick = if fully_watched { WATCH_SAFETY_TICK } else { TICK };
        Some(app.git_wait().min(tick.saturating_sub(last_tick.elapsed())))
    } else if following && (!fully_watched || app.follow_needs_poll()) {
        Some(TICK.saturating_sub(last_tick.elapsed()))
    } else {
        None
    };
    // The end of a background call (git, preview, tree, file action) wakes `input.wait` through the wake
    // eventfd, so only the states with no result channel need a timer here.
    if let Some(left) = app.wake_in(now) {
        wait = Some(wait.map_or(left, |w| w.min(left)));
    }
    if let Some(t) = app.msg_until {
        let left = t.saturating_duration_since(now);
        wait = Some(wait.map_or(left, |w| w.min(left)));
    }
    if let Some(left) = app.title_wait(now) {
        wait = Some(wait.map_or(left, |w| w.min(left)));
    }
    wait
}

#[inline(never)]
fn draw_frame(terminal: &mut term::LiveBackend, app: &mut app::App) -> io::Result<bool> {
    terminal.render(|frame| ui::draw(frame, app))?;
    let title = app.title_due().then(|| ui::window_title(app));
    let drawn = terminal.flush_meta(title.as_deref(), &app.tree.root)?;
    // A push step or confirmation prompt arms its confirm key only once its frame is flushed to the terminal.
    app.mark_push_flushed(drawn);
    app.mark_prompt_flushed(drawn);
    Ok(drawn)
}

/// The terminal session. Gives the result of the put-back of the terminal, and the result of the session.
#[inline(never)]
fn run(target: StartTarget) -> (io::Result<()>, io::Result<Option<PathBuf>>) {
    // A start that fails part way puts the terminal back too.
    // Before the terminal, so a slow config folder cannot hold a raw terminal.
    let var = std::env::var_os;
    let keymap = keymap::KeyMap::load(keymap::path(var("XDG_CONFIG_HOME").as_deref(), var("HOME").as_deref()));
    let mut terminal = match init() {
        Ok(terminal) => terminal,
        Err(e) => return (restore(), Err(e)),
    };
    let mut input = match input::UnixInput::new(preview::MAX_BYTES as usize) {
        Ok(input) => input,
        Err(e) => return (restore(), Err(e)),
    };
    // SIGWINCH is caught from here on, so a resize during the start is read now.
    terminal.resized();
    let mut app = app::App::new_at_verified(target.root, target.root_pin, true, target.open, target.new);
    app.keymap = keymap;
    if app.msg.is_none() {
        app.msg = app.keymap.warn.take().map(|warn| (warn, app::Tone::Bad));
    }
    let mut watcher = watch::Watcher::new();
    let mut resync = true;
    let mut watch_stamp: WatchStamp = None;
    let result = (|| {
        let (mut last_tick, mut draw, mut focused) = (Instant::now(), true, true);
        // A frame that was cut short stays owed until a frame is all out. While it is owed, the wait also ends when
        // the terminal can take bytes again, also with no event that asks for a frame.
        let mut owed = false;
        // A watch hit that job control held back, which the next pass does first.
        let mut held: Option<watch::WatchHit> = None;
        while !app.quit && !input.terminated() {
            // frn draws after an event, a git result, an inotify hit or a tick. While job control waits, the
            // frame and the sync of the watches stay owed: job control takes the terminal first, and the sync can look
            // at a stalled mount.
            if due(&mut draw) {
                owed = !draw_frame(&mut terminal, &mut app)?;
                resync |= watcher.as_ref().is_some_and(|w| !w.fully_watched());
            }
            // Watches are registered when the watch set changes or on a fallback tick, never on every redraw. While job
            // control waits, the sync stays owed.
            if let Some(w) = &mut watcher {
                sync_watches(w, &mut app, &mut resync, &mut watch_stamp);
            }
            let fully_watched = watcher.as_ref().is_some_and(watch::Watcher::fully_watched) && !app.retry_waits();
            let now = Instant::now();
            let mut wait = loop_wait(focused, app.following(), fully_watched, &app, last_tick, now);
            let watch_active = focused || app.following();
            // A held watch hit runs in the next pass, once job control is done.
            if held.is_some() && watch_active && !input::job_pending() {
                wait = Some(Duration::ZERO);
            }
            let watch_fd = watch_fd_for(watcher.as_ref(), &app, focused);

            let wake = input.wait(wait, watch_fd, owed)?;
            if wake.term {
                break;
            }
            draw |= wake.writable;
            let stop = || input::stop_here().map(drop);
            // An ending signal in job control ends the loop at once, before any other work: a watch sync could wait on
            // a stalled mount while frn owns a raw terminal.
            let Some((took, note)) = job_control(
                term::background(),
                || {
                    app.clear_prompt_seen();
                    restore()
                },
                stop,
                || terminal.resume(),
            )?
            else {
                break;
            };
            if took {
                // Suspended or hidden screen time must not count toward the 200 ms confirmation dwell floor; re-arm
                // only after the restored prompt frame actually finishes flushing.
                app.clear_prompt_seen();
                draw = true;
            }
            if let Some(note) = note {
                app.msg = Some((note, app::Tone::Bad));
                draw = true;
            }
            if wake.input {
                let mut first = None;
                let mut paste_burst = false;
                app.set_defer_preview(true);
                // SIGTERM ends dispatch even while has_pending() keeps reporting the signal; quit stays false, so no
                // cwd is written.
                while !app.quit && !input.terminated() && !input::job_pending() {
                    let Some(ev) = input.next_pending()? else {
                        break;
                    };
                    if input.terminated() {
                        break;
                    }
                    match ev {
                        input::InputEvent::Key(key) => {
                            if first.is_some()
                                && key.kind != event::KeyEventKind::Release
                                && matches!(key.code, event::KeyCode::Char(_))
                                && !key.modifiers.contains(event::KeyModifiers::CONTROL)
                            {
                                paste_burst = true;
                            }
                            if key.kind != event::KeyEventKind::Release {
                                app.key(key);
                                draw = true;
                            }
                        }
                        input::InputEvent::Mouse(mouse) => {
                            if !matches!(mouse.kind, event::MouseEventKind::Moved) {
                                app.mouse(mouse);
                                draw = true;
                            }
                        }
                        input::InputEvent::Paste(text) => {
                            app.paste(&text);
                            draw = true;
                        }
                        input::InputEvent::PasteTooLarge => {
                            app.paste_too_large();
                            draw = true;
                        }
                        input::InputEvent::PasteKeysIgnored(n) => {
                            app.paste_keys_ignored(n);
                            draw = true;
                        }
                        input::InputEvent::FocusLost => {
                            focused = false;
                            draw |= app.focus_lost();
                        }
                        input::InputEvent::FocusGained => {
                            focused = true;
                            draw |= app.focus_gained();
                            last_tick = Instant::now();
                        }
                        input::InputEvent::Resize => {
                            // The frame is drawn now, so a click later in this batch hits the new layout.
                            terminal.resized();
                            owed = !draw_frame(&mut terminal, &mut app)?;
                            draw = false;
                            resync |= watcher.as_ref().is_some_and(|w| !w.fully_watched());
                        }
                    }
                    let elapsed = first.get_or_insert_with(Instant::now).elapsed();
                    if !paste_burst && draw && elapsed >= FRAME_BUDGET {
                        break;
                    }
                    // A quit or job control that a key of the burst asked for goes first.
                    if paste_burst && elapsed >= BURST_POLL && !app.quit && !input::job_pending() {
                        first = None;
                        let poll = |app: &mut app::App| app.poll_git() | app.poll(&input::job_pending);
                        if let Some(still) = burst_poll(&mut app, poll, |app| draw_frame(&mut terminal, app))? {
                            owed = still;
                        }
                    }
                }
            }
            // A stop, continue, loss or ending that came during the keys goes to job control before any watch work
            //, and a quit ends the loop first.
            draw |= reconcile(&mut watcher, &mut app, wake.watch, focused, &mut held, &mut resync, &mut last_tick);
        }
        Ok(app.quit.then(|| app.tree.root.clone()))
    })();
    let restored = restore();
    // Keys that frn read before the terminal closed still run, so a Ctrl-S that frn read still saves
    //. The result of the session is set before them, so they change no exit status and
    // write no cwd.
    if input.hung_up() {
        drain(&mut app, || input.next_event(), SAVE_WAIT);
    }
    if let Some(said) = app.git.quit() {
        tell(said);
    }
    (restored, result)
}

/// The wait of `drain` after a hangup for the saves that run, also those that started before the hangup. `drain`
/// says when that wait starts and how it ends.
const SAVE_WAIT: Duration = Duration::from_secs(2);

/// Runs the events that frn read before a hangup, with no frame: keys, clicks and pastes, until a quit or the last
/// event. A click uses the layout of the last frame with the changes of the events before it, such as a drag of the
/// divider, as in a batch of the main loop. Focus and resize events are dropped. The events are only those that frn
/// read, and each has a limit, so this ends. It has no time limit of its own, because a time limit can leave a
/// `Ctrl-S` after slow keys, such as pastes, unrun. Then it waits for the
/// saves and takes the results of its work, so a queued save can start. It looks at the time before each poll, and
/// stops when `save_wait` has passed. A poll that passed that look can still start just after
/// that time, and a poll can take results after it, which run to their end and can start a queued save.
/// Then it closes the gate for writes in place when none runs, as
/// such a write has no order that is safe to cut, so it can wait longer for one. Its poll acts
/// as if job control waits, so it skips the preview and the retries. A good save, a new root or a lookup result can
/// still start git, which `git.quit` stops.
fn drain(app: &mut app::App, mut next: impl FnMut() -> Option<input::InputEvent>, save_wait: Duration) {
    // No key that runs after the terminal closed approves a push step or confirmation prompt.
    app.disarm_after_hangup();
    app.set_defer_preview(true);
    while !app.quit {
        match next() {
            Some(input::InputEvent::Key(key)) if key.kind != event::KeyEventKind::Release => app.key(key),
            Some(input::InputEvent::Mouse(mouse)) if !matches!(mouse.kind, event::MouseEventKind::Moved) => {
                app.mouse(mouse)
            }
            Some(input::InputEvent::Paste(text)) => app.paste(&text),
            Some(input::InputEvent::PasteTooLarge) => app.paste_too_large(),
            Some(input::InputEvent::PasteKeysIgnored(n)) => app.paste_keys_ignored(n),
            // As in the main loop, a loss of the focus ends a drag. A new size moves the target that the drag showed,
            // so it ends the drag too, and a release after either moves nothing.
            Some(input::InputEvent::FocusLost | input::InputEvent::Resize) => _ = app.focus_lost(),
            Some(_) => {}
            None => break,
        }
    }
    let until = crate::slow::deadline(save_wait);
    while app.saving() && Instant::now() < until {
        app.poll(&|| true);
        std::thread::sleep(Duration::from_millis(5));
    }
    while !app.close_in_place() {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Stop and continue. A SIGTSTP from outside (raw mode reads Ctrl-Z as a key) waits in the kernel
/// while frn puts the terminal back. Then `stop` lets the kernel act on it: a SIGCONT that came after it has dropped
/// it, an ending signal ends frn, and an orphaned process group does not stop. A failed put-back takes the SIGTSTP
/// with no stop and gives a note, so the shell never gets a terminal that is still half frn's. After a put-back, a
/// SIGCONT (also one after a SIGSTOP that frn could not catch), with `background` (another job owns the terminal), or
/// after a loss of the terminal that a read of keys saw, also when frn owns the terminal again now,
/// frn takes the terminal again with `resume`, which first waits for the foreground. The resume takes each continue
/// that came before it, so a continue during the resume gives one more. Gives true when frn took the terminal
/// again, and the note of a failed stop. Gives None after an ending signal, also one in the wait for the foreground:
/// the main loop then ends at once, and puts the terminal back if frn owns it. A stop step
/// that cannot set its signals gives an error.
fn job_control(
    background: bool,
    restore: impl FnOnce() -> io::Result<()>,
    stop: impl FnOnce() -> io::Result<()>,
    resume: impl FnOnce() -> io::Result<()>,
) -> io::Result<Option<(bool, Option<String>)>> {
    let (mut take, mut note) = (background, None);
    // An ending signal that the main loop already read goes before a stop, so frn ends and does not stop
    if input::stop_pending() && input::ended_by().is_none() {
        match restore() {
            Ok(()) => stop()?,
            Err(e) => {
                input::drop_stop();
                note = Some(format!("frn did not stop: {e}"));
            }
        }
        take = true;
    }
    take |= input::take_cont();
    take |= input::take_lost();
    let took = if take && input::ended_by().is_none() { resume().map(|()| true) } else { Ok(false) };
    // An ending signal that came during a resume waits in the signalfd, so frn reads it before more work. A continue
    // that came then stays for the next pass.
    if take {
        input::read_signals();
    }
    if input::ended_by().is_some() {
        return Ok(None);
    }
    Ok(Some((took?, note)))
}

/// Longest wait for stderr to take a line after the terminal session.
const TELL_LIMIT: std::time::Duration = std::time::Duration::from_millis(500);

/// Writes a line to stderr, and frn waits for it at most `TELL_LIMIT`. stderr can be a terminal or a pipe that stopped
/// taking bytes, and a blocking write there would hold the exit. The check of the owner of stderr is in
/// the limit too: `tcgetpgrp` of a file on a FUSE mount can wait for its server. The limit is on
/// the wait of frn, not on the write: a write that still waits stays in the helper thread until the exit ends it
#[inline(never)]
fn tell(line: String) {
    tell_to(Out(libc::STDERR_FILENO), line, TELL_LIMIT, || held_by_another_group(libc::STDERR_FILENO));
}

/// The standard stream of a descriptor, with no lock and no buffer, which `print!` and `eprint!` bring into the binary.
struct Out(libc::c_int);

impl Write for Out {
    fn write(&mut self, text: &[u8]) -> io::Result<usize> {
        // SAFETY: `text` is readable for its whole length.
        let n = unsafe { libc::write(self.0, text.as_ptr().cast(), text.len()) };
        if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Writes `text` to the output (1) or the error output (2) before the terminal session. An error has no place to go.
fn say(fd: libc::c_int, text: &str) {
    let _ = Out(fd).write_all(text.as_bytes());
}

/// True when `fd` is a terminal that another process group holds, as after `bg` or when the shell took it back. A
/// line there would go over the screen of another job.
fn held_by_another_group(fd: libc::c_int) -> bool {
    // SAFETY: tcgetpgrp and getpgrp take integers only.
    let held = unsafe { libc::tcgetpgrp(fd) };
    held > 0 && held != unsafe { libc::getpgrp() }
}

/// Writes the line from a helper thread, which the exit ends if it still waits. The helper first runs `quiet`, and a
/// true result drops the line. The helper blocks SIGTTOU, so Linux lets its write go on: with TOSTOP set, a write to a
/// terminal that another group took after the check would otherwise stop all of frn, also the thread that keeps
/// the limit.
fn tell_to(
    mut to: impl Write + Send + 'static,
    line: String,
    limit: std::time::Duration,
    quiet: impl FnOnce() -> bool + Send + 'static,
) {
    let (tx, rx) = slow::once_quiet();
    // The limit counts from before the start of the helper, so its start is in the limit too.
    let start = std::time::Instant::now();
    let helper = crate::input::spawn(move || {
        // SAFETY: an all-zero `sigset_t` is valid storage, which sigemptyset fills. The mask is of this thread only.
        let masked = unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut set);
            libc::sigaddset(&raw mut set, libc::SIGTTOU);
            libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut()) == 0
        };
        // Without the block, a TOSTOP terminal that another job took could stop frn in the write, so the line does
        // not go out.
        // One write for all the text: `writeln!` can make a write for each part.
        // Sanitize every line after terminal restore so untrusted remote/stderr bytes cannot inject escapes.
        if masked && !quiet() {
            let mut out = String::with_capacity(line.len() + 1);
            for part in line.split('\n') {
                out.push_str(&text::clean(part));
                out.push('\n');
            }
            let _ = to.write_all(out.as_bytes());
        }
        tx.send(());
    });
    if helper.is_ok() {
        let _ = rx.recv_timeout(limit.saturating_sub(start.elapsed()));
    }
}

/// Puts the terminal back, on a normal exit, a failed start or a panic. A second call does nothing.
fn restore() -> io::Result<()> {
    term::leave()
}

/// The panic hook restores the terminal, then prints the panic. The message can quote file text, so its control
/// characters show as U+FFFD.
fn hook() {
    std::panic::set_hook(Box::new(|info| {
        // No screen bytes go out after the cleanup, so a frame of the main thread cannot draw over it.
        term::close();
        let _ = restore();
        let at = info.location().map(|l| format!(" at {l}")).unwrap_or_default();
        // Keep Backtrace::capture() only in debug builds where symbols and unwind tables exist; stripped release
        // builds use panic = "abort" (and optional FRN_SLIM unwind discard), where Backtrace only emits `<unknown>`
        // frames and adds ~5.6 KB of std::backtrace code.
        #[cfg(debug_assertions)]
        let trace = {
            let bt = std::backtrace::Backtrace::capture();
            if bt.status() == std::backtrace::BacktraceStatus::Captured { format!("\n{bt}") } else { String::new() }
        };
        #[cfg(not(debug_assertions))]
        let trace = "";
        tell(format!("frn panicked{at}: {}{trace}", text::clean(info.payload_as_str().unwrap_or(""))));
    }));
}

fn init() -> io::Result<term::LiveBackend> {
    hook();
    // The handlers come first, so every signal that can reach frn while the terminal is raw has one.
    catch_signals()?;
    term::enter()
}
