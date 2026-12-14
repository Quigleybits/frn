//! Linux terminal primitives built directly on libc. frn uses one terminal: `/dev/tty`, the controlling terminal of
//! its session, opened once on a non-blocking description of its own. Keys, the attributes, the size and every screen
//! byte use it, so they cannot go to different terminals, and stdin and stdout stay free for redirection.
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use crate::input::TtyOp;

/// The terminal. It is never closed, so a late write or the panic hook cannot reach a reused descriptor.
static TTY: OnceLock<OwnedFd> = OnceLock::new();

/// Opens the controlling terminal, once.
pub fn open() -> io::Result<RawFd> {
    if let Ok(fd) = fd() {
        return Ok(fd);
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open("/dev/tty")
        .map_err(|e| io::Error::new(e.kind(), format!("frn needs a terminal, and /dev/tty does not open: {e}")))?;
    // SAFETY: `isatty` only queries the descriptor.
    if unsafe { libc::isatty(file.as_raw_fd()) } != 1 {
        return Err(crate::fsio::other("/dev/tty is not a terminal"));
    }
    let _ = TTY.set(file.into());
    fd()
}

/// The terminal that `open` opened.
pub fn fd() -> io::Result<RawFd> {
    TTY.get().map(AsRawFd::as_raw_fd).ok_or_else(|| crate::fsio::other("the terminal is not open"))
}

/// True when the process group of frn owns the terminal, so frn can change it, write the screen and read keys. Each
/// look of frn at the owner comes here: the main loop, the wait for the foreground, the set of the attributes, the
/// display cleanup and the reads and writes. So each look that sees another owner starts the EIO records again
/// (`other_owner`), as frn gets the terminal back only through a handback after it. A look that fails keeps them
pub fn foreground(fd: RawFd) -> io::Result<bool> {
    // SAFETY: `tcgetpgrp` and `getpgrp` only query ids.
    let owner = unsafe { libc::tcgetpgrp(fd) };
    if owner < 0 {
        return Err(io::Error::last_os_error());
    }
    let own = owner == unsafe { libc::getpgrp() };
    if !own {
        crate::input::other_owner();
    }
    Ok(own)
}

fn get_attrs(fd: RawFd) -> io::Result<libc::termios> {
    let mut attrs = MaybeUninit::<libc::termios>::zeroed();
    // SAFETY: the pointer refers to writable storage, zero-filled for fields the kernel may leave untouched.
    if unsafe { libc::tcgetattr(fd, attrs.as_mut_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: termios contains integer fields, all initialized by zero-fill or the successful call.
    Ok(unsafe { attrs.assume_init() })
}

/// Sets the attributes. Linux checks the foreground first and changes nothing in the background: `refused` then makes
/// the call give `Interrupted`, and frn does not stop in it with its ending signals blocked. In an
/// orphaned process group, Linux gives EIO and sends no signal.
fn set_attrs(fd: RawFd, attrs: &libc::termios) -> io::Result<()> {
    // SAFETY: `attrs` points to a valid termios for the duration of the call.
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, attrs) } != -1 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// The tests hand the terminal to this process group at the next `gate`, as a shell can between a check of the
/// foreground and the terminal call. 0 hands nothing.
#[cfg(test)]
pub static GIVE_AWAY: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// The number of `gate` calls that hand nothing before the one that hands the terminal away.
#[cfg(test)]
pub static GIVE_SKIP: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// The tests hand the terminal back and forth this many times: to `FLIP_TO` at each `gate_set`, and back to
/// `FLIP_BACK` just after the look at the owner that follows an EIO (`looked`), as a shell that hands it back and
/// forth can. Only the attribute sets meet it, so a write of the display cleanup does not hand the
/// terminal away with no look after it. 0 hands nothing.
#[cfg(test)]
pub static FLIPS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The process group that `gate_set` hands the terminal to while `FLIPS` is above 0.
#[cfg(test)]
pub static FLIP_TO: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// The process group that `looked` hands the terminal back to.
#[cfg(test)]
pub static FLIP_BACK: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// A point between a check of the foreground and the terminal call that it guards. In the tests it can hand the
/// terminal to another group once.
#[cfg(test)]
pub fn gate(fd: RawFd) {
    if GIVE_SKIP.load(Ordering::SeqCst) > 0 {
        GIVE_SKIP.fetch_sub(1, Ordering::SeqCst);
        return;
    }
    let to = GIVE_AWAY.swap(0, Ordering::SeqCst);
    if to > 0 {
        // SAFETY: tcsetpgrp takes integers only.
        unsafe { libc::tcsetpgrp(fd, to) };
    }
}

#[cfg(not(test))]
#[inline(always)]
pub fn gate(_: RawFd) {}

/// The `gate` of an attribute set. In the tests it also hands the terminal to `FLIP_TO` while `FLIPS` is above 0.
#[cfg(test)]
pub fn gate_set(fd: RawFd) {
    if FLIPS.load(Ordering::SeqCst) > 0 {
        // SAFETY: tcsetpgrp takes integers only.
        unsafe { libc::tcsetpgrp(fd, FLIP_TO.load(Ordering::SeqCst)) };
    }
    gate(fd);
}

#[cfg(not(test))]
#[inline(always)]
pub fn gate_set(_: RawFd) {}

/// The tests hand the terminal to this process group at the next `gate_after`, as a shell can between the check of
/// Linux and the change that it applies. 0 hands nothing.
#[cfg(test)]
pub static GIVE_AFTER: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// A point just after a set of the attributes, also one that Linux refused, and just after a read of keys and a write
/// of a frame. In the tests it can hand the terminal to another group once, also from the background: SIGTTOU is
/// blocked for that call, so Linux lets it.
#[cfg(test)]
pub fn gate_after(fd: RawFd) {
    let to = GIVE_AFTER.swap(0, Ordering::SeqCst);
    if to > 0 {
        hand_back(fd, to);
    }
}

/// Hands the terminal to the process group `to`, also from the background: SIGTTOU is blocked for that call, so Linux
/// lets it.
#[cfg(test)]
fn hand_back(fd: RawFd, to: i32) {
    // SAFETY: integers and a live sigset only. The old mask goes back after the call.
    unsafe {
        let mut ttou: libc::sigset_t = std::mem::zeroed();
        let mut old: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&raw mut ttou);
        libc::sigaddset(&raw mut ttou, libc::SIGTTOU);
        libc::pthread_sigmask(libc::SIG_BLOCK, &raw const ttou, &raw mut old);
        libc::tcsetpgrp(fd, to);
        libc::pthread_sigmask(libc::SIG_SETMASK, &raw const old, std::ptr::null_mut());
    }
}

#[cfg(not(test))]
#[inline(always)]
pub fn gate_after(_: RawFd) {}

/// A point just after the look at the owner that follows an EIO (`input::eio_refused`). In the tests it can hand the
/// terminal back while `FLIPS` is above 0.
#[cfg(test)]
pub fn looked() {
    if FLIPS.load(Ordering::SeqCst) > 0
        && let Ok(fd) = fd()
    {
        FLIPS.fetch_sub(1, Ordering::SeqCst);
        hand_back(fd, FLIP_BACK.load(Ordering::SeqCst));
    }
}

#[cfg(not(test))]
#[inline(always)]
pub fn looked() {}

/// Waits until frn owns the terminal. Linux checks the foreground in TIOCCBRK itself. In the background
/// it stops frn with SIGTTOU, as it stops a background job that touches its terminal, and runs the call again after
/// each continue. After `bg`, frn stops again. An ending signal that comes while frn waits there,
/// also while it is stopped, makes the wait give an error when frn runs again. frn then ends through its normal
/// exit, which puts the terminal back if frn owns it then. In an orphaned process group Linux gives
/// EIO, and frn gives an error. On a PTY the call changes nothing. On a serial terminal it also ends a break that is
/// on. Linux reads the foreground group and sends SIGTTOU in two steps, so an `fg` that comes between them gives a
/// stop with the terminal, and the job needs one more continue. The step gives SIGTTOU its default action: when it is
/// ignored or blocked, Linux lets the call go on. The handler of an ending signal gives SIGTTOU the handler `refused`,
/// so an ending signal that frn takes while it runs, before the call, does not let the call stop frn
///. Linux then refuses the call with EINTR and does not run it. An ending that came before
/// the call ends the wait with no call.
fn wait_foreground(fd: RawFd) -> io::Result<()> {
    if crate::input::ended_by().is_some() {
        return Err(crate::fsio::other("frn is ending"));
    }
    if foreground(fd)? {
        return Ok(());
    }
    let step = crate::input::foreground_step(|| {
        // An ending that came when the step opened the ending signals ends the wait with no terminal call, so the call
        // cannot stop frn after it.
        if crate::input::ended_by().is_some() {
            return Err(crate::fsio::os_err(libc::EINTR));
        }
        // A test can send an ending signal here, after the last check.
        #[cfg(test)]
        crate::input::late_signal();
        // SAFETY: TIOCCBRK takes no argument.
        if unsafe { libc::ioctl(fd, libc::TIOCCBRK) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    })?;
    if crate::input::ended_by().is_some() {
        return Err(crate::fsio::other("frn is ending"));
    }
    match step {
        Err(e) if e.raw_os_error() == Some(libc::EIO) => Err(crate::fsio::other(
            "frn is in the background of an orphaned process group, so no shell can give it the terminal",
        )),
        Err(e) => Err(e),
        Ok(()) if foreground(fd)? => Ok(()),
        Ok(()) => Err(crate::fsio::other("frn is in the background, and its terminal belongs to another job")),
    }
}

/// True when frn does not know that it owns its terminal: another job owns it, or frn cannot tell. frn then paints
/// and reads nothing, so it must wait for the foreground, or end when it cannot.
pub fn background() -> bool {
    !matches!(fd().and_then(foreground), Ok(true))
}

/// The attributes from before raw mode. The first `enable_raw_mode` after the start or a `disable_raw_mode` saves them.
static ORIGINAL: Mutex<Option<libc::termios>> = Mutex::new(None);

/// The most sets of the attributes in one call that Linux refuses with EIO as a loss. A terminal that goes back and
/// forth between jobs then cannot hold a call, and with it the lock of the attributes to put back, for ever
const SET_TRIES: u32 = 3;

/// Waits until frn owns the terminal, then applies `cfmakeraw` to its attributes of now. So a change that a shell made
/// while frn was stopped stays, also after a stop that frn did not undo (SIGSTOP). The attributes to put back stay
/// those from before raw mode. If another job takes the terminal between the wait and the check of
/// Linux, Linux changes nothing, and frn waits again and reads the attributes again. Linux checks the
/// owner and applies the set in two steps, so a job that takes the terminal between them gets the raw attributes.
/// frn checks the owner again after the set and then waits again too, but it cannot undo the set for the new owner
///. After `close`, gives an error, so a resume cannot take the terminal again after the panic hook put
/// it back.
pub fn enable_raw_mode() -> io::Result<()> {
    let fd = fd()?;
    let mut refusals = 0;
    loop {
        // The wait holds no lock, so the panic hook can put the terminal back while frn waits for `fg`
        wait_foreground(fd)?;
        let mut saved = ORIGINAL.lock().unwrap_or_else(PoisonError::into_inner);
        if CLOSED.load(Ordering::SeqCst) {
            return Err(crate::fsio::other("the terminal was put back after a panic"));
        }
        let now = get_attrs(fd)?;
        let mut raw = now;
        // SAFETY: `raw` is an initialised termios owned by this frame; cfmakeraw only edits it in place.
        unsafe { libc::cfmakeraw(&raw mut raw) };
        // The attributes to put back are saved before the set, so a panic hook that waits for the lock finds them
        // also when the set is out.
        let before = *saved;
        *saved = Some(before.unwrap_or(now));
        gate_set(fd);
        let set = set_attrs(fd, &raw);
        gate_after(fd);
        match set {
            Ok(()) => {
                crate::input::tty_works(TtyOp::Set);
                if foreground(fd)? {
                    return Ok(());
                }
            }
            Err(e) => {
                *saved = before;
                // In an orphaned process group, Linux refuses a set from the background with EIO and no SIGTTOU. A
                // loss stays for job control and waits for the terminal again, and a second EIO in a row is an error
                //. At most `SET_TRIES` sets in one call are such losses.
                let refused = e.raw_os_error() == Some(libc::EIO) && crate::input::eio_refused(TtyOp::Set);
                let lost = refused && crate::input::lose();
                refusals += u32::from(lost);
                if e.kind() != io::ErrorKind::Interrupted && (!lost || refusals >= SET_TRIES) {
                    return Err(e);
                }
            }
        }
    }
}

/// Longest wait for the lock of the saved attributes when frn puts the terminal back, so the panic hook cannot wait
/// for a main thread that holds it. The main thread holds it only to read and set the attributes, not
/// while it waits for the foreground, so the wait ends early unless that thread is stopped or does not get the CPU.
const RESTORE_LIMIT: Duration = Duration::from_millis(250);

/// Restores the saved attributes. Does nothing when raw mode is off. A job that takes the terminal need not set its
/// own attributes, so the terminal can still be raw. In the background, or when frn cannot tell who owns the
/// terminal, frn changes nothing there, keeps the saved attributes and gives an error, so the exit is not taken as
/// done and a later call can try again. Linux refuses a set after a change of owner before its own check.
/// A change after that check gets the attributes, so frn checks the owner again after the set. When it changed, frn
/// keeps the saved attributes and gives an error, as it cannot tell which job has them now.
pub fn disable_raw_mode() -> io::Result<()> {
    let mut saved = lock(&ORIGINAL, Some(crate::slow::deadline(RESTORE_LIMIT)))?;
    let Some(original) = *saved else { return Ok(()) };
    let fd = fd()?;
    let mut refusals = 0;
    loop {
        if !foreground(fd)? {
            return Err(crate::fsio::other("another job owns the terminal, so frn did not put its attributes back"));
        }
        gate_set(fd);
        let set = set_attrs(fd, &original);
        gate_after(fd);
        match set {
            Ok(()) => {
                crate::input::tty_works(TtyOp::Set);
                if foreground(fd)? {
                    break;
                }
                return Err(io::Error::other(
                    "another job took the terminal during the put-back, so frn keeps its attributes to put back",
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            // In an orphaned process group, Linux refuses a set from the background with EIO and no SIGTTOU. The loss
            // stays for job control, frn tries again when the terminal came back, and a second EIO in a row is an
            // error. The attributes to put back stay until a set that works. At most `SET_TRIES`
            // sets in one call are such losses.
            Err(e) if e.raw_os_error() == Some(libc::EIO) && crate::input::eio_refused(TtyOp::Set) => {
                crate::input::lose();
                refusals += 1;
                if refusals >= SET_TRIES {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
    }
    *saved = None;
    Ok(())
}

/// The display modes that screen bytes turned on. They live under the writer lock, so a change of modes and its bytes
/// are one step, and two cleanups cannot both undo the same modes.
pub struct Modes {
    /// The display modes may be on. Set before their bytes, so a write that stops part way is still undone.
    pub shown: bool,
    /// All of the title push is out, so the cleanup pops the title once.
    pub titled: bool,
    /// Kitty keyboard mode (`CSI > 3 u`) is pushed on the alternate screen stack; cleared as soon as `CSI < u` is out.
    pub kitty_kbd: bool,
}

/// One writer at a time: the main loop, or the panic hook, which waits for it only until its deadline.
static OUT: Mutex<Modes> = Mutex::new(Modes { shown: false, titled: false, kitty_kbd: false });
/// A write stopped part way, so the terminal can be inside an escape sequence. The next write starts with CAN, which
/// ends any sequence in a VT parser. Changed only under `OUT`.
static CUT: AtomicBool = AtomicBool::new(false);
/// The panic hook put the terminal back, so no more screen bytes go out and raw mode does not come back.
static CLOSED: AtomicBool = AtomicBool::new(false);
/// Longest wait between two checks of the deadline and the stop request.
const STEP: Duration = Duration::from_millis(100);

/// The writer, held for one step of screen bytes or for one cleanup, with the display modes.
pub struct Out {
    fd: RawFd,
    end: Option<Instant>,
    stop: fn() -> bool,
    /// Screen bytes, which `close` stops. The cleanup bytes go out also after `close`.
    screen: bool,
    /// A wait for the terminal gives way to keys that come in, so a terminal that does not read its output cannot
    /// hold Ctrl-Q.
    input: bool,
    /// Each write checks first that frn owns the terminal. Off only in the tests of a PTY that is not the
    /// controlling terminal of the test.
    #[cfg(test)]
    owner: bool,
    pub modes: MutexGuard<'static, Modes>,
}

impl Out {
    /// Writes all of `bytes`. A terminal that does not take them makes the write wait, but it gives up at `end`, when
    /// `stop()` is true or, for screen bytes, after `close`. A signal is then not held by a terminal that stopped
    /// reading.
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let (stop, screen) = (self.stop, self.screen);
        let stop = || stop() || (screen && CLOSED.load(Ordering::SeqCst));
        #[cfg(test)]
        if !self.owner {
            return write_to(self.fd, bytes, self.end, &stop, self.input);
        }
        write_owned(self.fd, bytes, self.end, &stop, self.input)
    }
}

/// `write_to`, which also gives `Interrupted` as soon as frn does not own the terminal or cannot tell. frn checks
/// before each write, also after each wait, so a job stop and `bg` during a frame end it: with TOSTOP off, Linux takes
/// the bytes of a background job and shows them over the shell. A loss that it sees stays for job control
/// (`owned`).
fn write_owned(fd: RawFd, bytes: &[u8], end: Option<Instant>, stop: &dyn Fn() -> bool, input: bool) -> io::Result<()> {
    write_to(fd, bytes, end, &|| stop() || !owned(fd), input)
}

/// True when frn owns the terminal `fd`. A loss stays for job control, which then sets raw mode again and repaints
/// all, also when the terminal comes back before job control looks.
fn owned(fd: RawFd) -> bool {
    match foreground(fd) {
        Ok(true) => true,
        Ok(false) => !crate::input::lose(),
        Err(_) => false,
    }
}

/// True when a write stopped part way and its CAN is not out yet.
pub fn cut_owed() -> bool {
    CUT.load(Ordering::SeqCst)
}

/// Takes the writer for screen bytes: frames, display modes and OSC 52. Waits for the lock until `end`, and gives an
/// error after `close`. The check is under the lock, so no screen bytes follow the cleanup of the panic hook. A frn
/// that does not own the terminal, or cannot tell, gets `Interrupted` and paints nothing. `input` lets a
/// wait for the terminal give way to keys.
pub fn screen(end: Option<Instant>, stop: fn() -> bool, input: bool) -> io::Result<Out> {
    let fd = fd()?;
    if !owned(fd) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    take(fd, end, stop, true, input, true)
}

/// Takes the writer for the bytes that put the display back, before `end`. Also after `close`.
pub fn cleanup(end: Instant) -> io::Result<Out> {
    take(fd()?, Some(end), || false, false, false, true)
}

fn take(
    fd: RawFd,
    end: Option<Instant>,
    stop: fn() -> bool,
    screen: bool,
    input: bool,
    _owner: bool,
) -> io::Result<Out> {
    let modes = lock(&OUT, end)?;
    if screen && CLOSED.load(Ordering::SeqCst) {
        return Err(io::Error::other("the terminal was put back after a panic"));
    }
    Ok(Out {
        fd,
        end,
        stop,
        screen,
        input,
        #[cfg(test)]
        owner: _owner,
        modes,
    })
}

/// Stops all screen output and raw mode after this call. A screen write that waits gives up within `STEP`.
pub fn close() {
    CLOSED.store(true, Ordering::SeqCst);
}

/// Writes `bytes`, after the CAN that a cut write is owed. With no `bytes`, sends only that CAN.
fn write_to(fd: RawFd, bytes: &[u8], end: Option<Instant>, stop: &dyn Fn() -> bool, input: bool) -> io::Result<()> {
    if CUT.load(Ordering::SeqCst) {
        write_all(fd, b"\x18", end, stop, input)?;
        CUT.store(false, Ordering::SeqCst);
    }
    write_all(fd, bytes, end, stop, input).inspect_err(|_| CUT.store(true, Ordering::SeqCst))
}

/// Takes `m`, and waits for it only until `end`.
fn lock<T>(m: &'static Mutex<T>, end: Option<Instant>) -> io::Result<MutexGuard<'static, T>> {
    let Some(end) = end else { return Ok(m.lock().unwrap_or_else(PoisonError::into_inner)) };
    loop {
        match m.try_lock() {
            Ok(one) => return Ok(one),
            Err(TryLockError::Poisoned(one)) => return Ok(one.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() < end => std::thread::sleep(Duration::from_millis(1)),
            Err(TryLockError::WouldBlock) => return Err(io::ErrorKind::TimedOut.into()),
        }
    }
}

/// Writes all of `rest` to the non-blocking `fd`. Checks `stop` and `end` before each write, so a partial write does
/// not go on after them. While the terminal takes no bytes, waits for it in steps of at most `STEP`. With
/// `input`, an event that the parser holds, or a key that comes in during the wait, ends the wait with `Interrupted`,
/// so a resize frame cannot hold a `Ctrl-Q` that came with it. A closed or failed terminal ends it
/// with an error. An EIO that is a loss of the terminal (`eio_refused`) ends a frame with `Interrupted` and the loss
/// kept for job control, and another write tries again when frn owns the terminal.
fn write_all(fd: RawFd, mut rest: &[u8], end: Option<Instant>, stop: &dyn Fn() -> bool, input: bool) -> io::Result<()> {
    while !rest.is_empty() {
        if stop() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let left = end.map(|end| end.saturating_duration_since(Instant::now()));
        if left.is_some_and(|left| left.is_zero()) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        gate(fd);
        // SAFETY: `rest` is live, readable memory of `rest.len()` bytes for the call. With TOSTOP, Linux refuses the
        // write of a background job, `refused` makes it EINTR, and the check of `stop` comes next.
        let n = unsafe { libc::write(fd, rest.as_ptr().cast(), rest.len()) };
        if n > 0 {
            gate_after(fd);
            crate::input::tty_works(TtyOp::Write);
            rest = &rest[n as usize..];
            continue;
        }
        let err = if n == 0 { io::ErrorKind::WriteZero.into() } else { io::Error::last_os_error() };
        gate_after(fd);
        match err.kind() {
            io::ErrorKind::WouldBlock => {
                if input && crate::input::queued() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                // A frame waits at most until the Escape that the parser holds is due, so it gives way to it then
                let step = frame_wait(left, if input { crate::input::esc_left() } else { None });
                let events = if input { libc::POLLOUT | libc::POLLIN } else { libc::POLLOUT };
                let mut p = libc::pollfd { fd, events, revents: 0 };
                let step_ms = step
                    .as_secs()
                    .saturating_mul(1000)
                    .saturating_add(u64::from(step.subsec_millis()))
                    .clamp(1, i32::MAX as u64) as i32;
                // SAFETY: one valid `pollfd`. A signal only ends the wait early.
                if unsafe { libc::poll(&raw mut p, 1, step_ms) } < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() != io::ErrorKind::Interrupted {
                        return Err(err);
                    }
                }
                if p.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the terminal closed"));
                }
                if p.revents & libc::POLLIN != 0 {
                    return Err(io::ErrorKind::Interrupted.into());
                }
            }
            io::ErrorKind::Interrupted => {}
            // In an orphaned process group, Linux refuses a TOSTOP write from the background with EIO and no SIGTTOU.
            // The loss stays for job control first, so a handback before the next look cannot hide it. A frame gives
            // way, and job control takes the terminal again and repaints all. Another write, as in the put-back of the
            // display, tries again when frn owns the terminal. A second EIO in a row while frn owns it, or a terminal
            // that is gone, is an error.
            _ if err.raw_os_error() == Some(libc::EIO) && crate::input::eio_refused(TtyOp::Write) => {
                crate::input::lose();
                if input || !foreground(fd).unwrap_or(false) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
            }
            _ => return Err(err),
        }
    }
    Ok(())
}

/// Largest terminal side, in cells, from any source.
const MAX_DIM: u16 = 4096;
/// The longest wait of a frame for the terminal: `STEP`, and at most the time to its deadline and to a due Escape.
fn frame_wait(left: Option<Duration>, esc: Option<Duration>) -> Duration {
    let mut d = STEP;
    if let Some(x) = left {
        d = d.min(x);
    }
    if let Some(x) = esc {
        d = d.min(x);
    }
    d
}

/// Largest `columns * rows` from any source, so a bad size cannot make the renderer allocate gigabytes.
const MAX_CELLS: u32 = 262_144;

/// Return `(columns, rows)`: TIOCGWINSZ on the terminal, then bounded `COLUMNS` and `LINES`. A kernel size larger than
/// `MAX_DIM` or `MAX_CELLS` is cut to fit, so frn draws in its top left part.
pub fn size() -> io::Result<(u16, u16)> {
    let env = || env_size(std::env::var_os("COLUMNS").as_deref(), std::env::var_os("LINES").as_deref());
    size_from(fd().ok(), env)
}

/// The kernel size alone, for a resize. A zero or failed sample gives None, so the caller keeps its last size. The
/// environment is only a hint for the start, so a resize never takes it.
pub fn kernel_size() -> Option<(u16, u16)> {
    fd().ok().and_then(winsize)
}

/// The kernel size of `fd`, then the lazy env fallback.
fn size_from(fd: Option<RawFd>, env: impl FnOnce() -> Option<(u16, u16)>) -> io::Result<(u16, u16)> {
    fd.and_then(winsize).or_else(env).ok_or_else(|| {
        io::Error::other(
            "terminal size unavailable: TIOCGWINSZ failed on /dev/tty, and COLUMNS/LINES are missing or invalid",
        )
    })
}

/// TIOCGWINSZ on `fd` as `(columns, rows)` cut by `fit`, or None if the ioctl fails or either dimension is zero.
fn winsize(fd: RawFd) -> Option<(u16, u16)> {
    let mut ws = libc::winsize { ws_row: 0, ws_col: 0, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: TIOCGWINSZ writes one winsize through a pointer to a live local; an invalid fd only makes it fail.
    let ok = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &raw mut ws) } != -1;
    (ok && ws.ws_col > 0 && ws.ws_row > 0).then(|| fit(ws.ws_col, ws.ws_row))
}

/// Cuts a size to at most `MAX_DIM` on each side and `MAX_CELLS` in all, taking rows off first.
fn fit(w: u16, h: u16) -> (u16, u16) {
    let w = w.min(MAX_DIM);
    // `w` is at most 4096, so at least 64 rows fit. The minimum is taken in u32, so the result fits in u16.
    let h = u32::from(h.min(MAX_DIM)).min(MAX_CELLS / u32::from(w)) as u16;
    (w, h)
}

/// Both `COLUMNS` and `LINES` must be valid, and their product must be at most `MAX_CELLS`. The environment is only a
/// hint, so a value out of range is refused, not cut.
fn env_size(cols: Option<&OsStr>, lines: Option<&OsStr>) -> Option<(u16, u16)> {
    let (w, h) = (env_dim(cols?)?, env_dim(lines?)?);
    (u32::from(w) * u32::from(h) <= MAX_CELLS).then_some((w, h))
}

/// 1 to 4 ASCII digits with no sign or whitespace, in `1..=MAX_DIM`. Longer values are rejected before parsing.
fn env_dim(v: &OsStr) -> Option<u16> {
    let b = v.as_bytes();
    if b.is_empty() || b.len() > 4 || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let n = b.iter().fold(0u16, |n, &d| n * 10 + u16::from(d - b'0'));
    (1..=MAX_DIM).contains(&n).then_some(n)
}

#[cfg(test)]
mod size_tests {
    use super::*;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::FromRawFd;

    /// A new PTY pair whose window size is `cols` x `rows`: (master, slave).
    fn pty(cols: u16, rows: u16) -> (File, File) {
        let (mut master, mut slave) = (-1, -1);
        let ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: `openpty` writes two new descriptors; the name and termios may be null, and `ws` is a live local.
        let rc =
            unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), &raw const ws) };
        assert_eq!(rc, 0, "openpty: {}", io::Error::last_os_error());
        // SAFETY: both descriptors are new and owned only here.
        unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) }
    }

    fn set_size(f: &File, cols: u16, rows: u16) {
        let ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: TIOCSWINSZ reads one winsize from a live local; `f` is an open PTY end.
        assert_ne!(unsafe { libc::ioctl(f.as_raw_fd(), libc::TIOCSWINSZ, &raw const ws) }, -1);
    }

    fn nonblocking(f: &File) {
        // SAFETY: F_GETFL and F_SETFL only change the status flags of a descriptor that this test owns.
        unsafe {
            let flags = libc::fcntl(f.as_raw_fd(), libc::F_GETFL);
            assert_eq!(libc::fcntl(f.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK), 0);
        }
    }

    #[test]
    fn the_terminal_size_wins_without_reading_the_environment() {
        let (_m, tty) = pty(80, 24);
        assert_eq!(size_from(Some(tty.as_raw_fd()), || panic!("env read")).unwrap(), (80, 24));
    }

    #[test]
    fn a_zero_side_or_no_terminal_falls_back_to_the_environment() {
        let (_m, no_rows) = pty(80, 0);
        assert_eq!(size_from(Some(no_rows.as_raw_fd()), || Some((90, 20))).unwrap(), (90, 20));
        assert_eq!(size_from(Some(-1), || Some((90, 20))).unwrap(), (90, 20));
        assert_eq!(size_from(None, || Some((90, 20))).unwrap(), (90, 20));
    }

    #[test]
    fn a_resize_sample_with_a_zero_side_keeps_no_size_and_takes_no_env() {
        // A good size, then a zero sample while COLUMNS and LINES may be valid, then the new size.
        let (master, tty) = pty(100, 30);
        assert_eq!(winsize(tty.as_raw_fd()), Some((100, 30)));
        set_size(&master, 0, 30);
        assert_eq!(winsize(tty.as_raw_fd()), None, "the caller keeps its last size");
        set_size(&master, 120, 40);
        assert_eq!(winsize(tty.as_raw_fd()), Some((120, 40)));
    }

    #[test]
    fn a_huge_kernel_size_is_cut_to_the_cell_cap() {
        // Cap the reported size so a bad PTY size cannot make the renderer allocate gigabytes.
        let (_m, huge) = pty(u16::MAX, u16::MAX);
        assert_eq!(size_from(Some(huge.as_raw_fd()), || panic!("env read")).unwrap(), (4096, 64));
        let (_m, tall) = pty(80, u16::MAX);
        assert_eq!(size_from(Some(tall.as_raw_fd()), || panic!("env read")).unwrap(), (80, 3276));
    }

    #[test]
    fn clear_error_when_nothing_is_valid() {
        let err = size_from(None, || None).unwrap_err();
        assert!(err.to_string().contains("COLUMNS/LINES"), "{err}");
    }

    /// A child process that this test made. Its pid is always above 0, so no kill of it can reach other processes
    /// (kill(-1) signals each process that the caller can signal). A drop before its end was reaped
    /// kills and reaps it, also when an assert panics.
    struct Kid {
        pid: libc::pid_t,
        /// The child for the guard, from a ticket taken before the fork.
        owned: std::cell::RefCell<crate::kill::Owned>,
        reaped: bool,
    }

    impl Kid {
        /// The parent side of a fork: a Kid only for a real child. No Kid exists for any other pid, not even for a
        /// moment, as its drop would send SIGKILL: `then_some` builds its value first and drops it on false, and a
        /// drop of `Kid { pid: -1 }` once killed each process of the test account.
        fn from_fork(pid: libc::pid_t, ticket: crate::kill::Ticket) -> Option<Kid> {
            if pid > 0 { Some(Kid { pid, owned: ticket.own(pid).into(), reaped: false }) } else { None }
        }

        fn signal(&self, sig: libc::c_int) -> bool {
            crate::kill::signal_pid(&mut self.owned.borrow_mut(), sig).is_ok()
        }

        /// The next state change, as a raw wait status, or None after `limit`. An end reaps the child.
        fn next(&mut self, limit: Duration) -> Option<i32> {
            let end = Instant::now() + limit;
            while !self.reaped && Instant::now() < end {
                let mut status = 0;
                // SAFETY: `status` is writable; WNOHANG makes the call return at once.
                let rc = unsafe { libc::waitpid(self.pid, &raw mut status, libc::WUNTRACED | libc::WNOHANG) };
                if rc == self.pid {
                    self.reaped = !libc::WIFSTOPPED(status);
                    if self.reaped {
                        self.owned.get_mut().lose();
                    }
                    return Some(status);
                }
                // Another reaper took the child, so Linux can give its id to another process. No later signal goes
                // to it.
                if rc < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
                    self.reaped = true;
                    self.owned.get_mut().lose();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            None
        }

        /// The exit code, or None for another state change or none within `limit`.
        fn exit_code(&mut self, limit: Duration) -> Option<i32> {
            self.next(limit).filter(|&s| libc::WIFEXITED(s)).map(|s| libc::WEXITSTATUS(s))
        }
    }

    impl Drop for Kid {
        fn drop(&mut self) {
            // Also the waitpid needs a pid above 0, as waitpid(-1) reaps any child, also one of another test.
            if !self.reaped && self.pid > 0 {
                // The guard sends only to the child of the ticket, before its reap. When it refuses, the child is not
                // this test's to reap, and when the send fails, a wait could hang, so the drop waits only after a
                // sent signal.
                if crate::kill::signal_pid(self.owned.get_mut(), libc::SIGKILL).is_ok() {
                    // SAFETY: `pid` is above 0, so the wait is for this one child only.
                    while unsafe { libc::waitpid(self.pid, std::ptr::null_mut(), 0) } < 0
                        && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
                    {}
                }
            }
        }
    }

    /// Runs `child` in a forked child, which ends with its code, or 99 when it panics. None when the fork fails, or
    /// when SIGCHLD does not keep the child until its reap: the guard then refuses each signal, so a stopped child
    /// could not be ended.
    fn fork_kid(child: impl FnOnce() -> i32) -> Option<Kid> {
        let ticket = crate::kill::Ticket::take();
        if !ticket.kept() {
            return None;
        }
        // SAFETY: the child runs only `child` and `_exit`; glibc keeps malloc usable in the child of a fork.
        let pid = unsafe { crate::tests::fork() }.unwrap_or(-1);
        if pid == 0 {
            let code = std::panic::catch_unwind(std::panic::AssertUnwindSafe(child)).unwrap_or(99);
            // SAFETY: _exit takes an integer only.
            unsafe { libc::_exit(code) };
        }
        Kid::from_fork(pid, ticket)
    }

    fn stopped_by(s: Option<i32>, sig: libc::c_int) -> bool {
        s.is_some_and(|s| libc::WIFSTOPPED(s) && libc::WSTOPSIG(s) == sig)
    }

    /// Runs `shell` in a forked session leader with the PTY `tty` as its controlling terminal and SIGTTOU blocked, as a
    /// shell has. Its group is orphaned, as its parent is in another session. Gives the code of `shell`.
    fn in_session(tty: &File, limit: Duration, shell: impl FnOnce(RawFd) -> i32) -> Option<i32> {
        let fd = tty.as_raw_fd();
        let mut kid = fork_kid(|| {
            // SAFETY: integer and sigset syscalls on live locals only.
            unsafe {
                if libc::setsid() < 0 || libc::ioctl(fd, libc::TIOCSCTTY, 0) != 0 {
                    return 1;
                }
                let mut ttou = std::mem::MaybeUninit::<libc::sigset_t>::zeroed();
                libc::sigemptyset(ttou.as_mut_ptr());
                libc::sigaddset(ttou.as_mut_ptr(), libc::SIGTTOU);
                libc::pthread_sigmask(libc::SIG_BLOCK, ttou.as_ptr(), std::ptr::null_mut());
            }
            shell(fd)
        })
        .expect("fork");
        kid.exit_code(limit)
    }

    /// For the shell: starts `frn` as a job in a group of its own. With `fg`, gives that group the terminal, and the
    /// job waits for it. The job then sets up the signals as `main` and `init` do, and opens the terminal.
    fn job(fd: RawFd, fg: bool, frn: impl FnOnce() -> i32) -> Option<Kid> {
        let kid = fork_kid(|| {
            // SAFETY: setpgid takes integers only.
            if unsafe { libc::setpgid(0, 0) } != 0 {
                return 1;
            }
            let end = Instant::now() + Duration::from_secs(5);
            while fg && !foreground(fd).unwrap_or(false) {
                if Instant::now() > end {
                    return 2;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 3;
            }
            frn()
        })?;
        // SAFETY: integers only. The job sets its group too, so the order does not matter. Each call must work, else
        // the drop ends the job.
        let set = unsafe { libc::setpgid(kid.pid, kid.pid) == 0 && (!fg || libc::tcsetpgrp(fd, kid.pid) == 0) };
        set.then_some(kid)
    }

    #[test]
    fn a_failed_fork_gives_no_child_to_signal() {
        // a fork that fails gives -1, and kill(-1) would reach each process of the test account. Safe
        // to run: no Kid is made for -1, and the drop of one would go through `signal_pid`, which refuses -1.
        assert!(Kid::from_fork(-1, crate::kill::Ticket::take()).is_none());
        assert!(Kid::from_fork(0, crate::kill::Ticket::take()).is_none());
    }

    #[test]
    fn a_kid_that_another_reaper_took_gets_no_signal() {
        // after another reaper, Linux can give the id of the child to another process. The wait stops at
        // once, and the drop sends nothing: the Kid counts as reaped, and the guard refuses an id that is no child.
        // The case runs in a forked process of one thread, which makes no other child while the ticket is out of date,
        // so no child of the test process can get the id of the reaped one.
        let checks = || {
            let Some(mut kid) = fork_kid(|| 0) else { return 1 };
            // SAFETY: the reap of this process's own child, as another reaper would do it.
            if unsafe { libc::waitpid(kid.pid, std::ptr::null_mut(), 0) } != kid.pid {
                return 2;
            }
            let start = Instant::now();
            if kid.next(Duration::from_secs(5)).is_some() || !kid.reaped || start.elapsed() >= Duration::from_secs(1) {
                return 3;
            }
            let refused = crate::kill::signal_pid(kid.owned.get_mut(), 0);
            if !refused.is_err_and(|e| e.kind() == io::ErrorKind::InvalidInput) {
                return 4;
            }
            0
        };
        let code = fork_kid(checks).and_then(|mut outer| outer.exit_code(Duration::from_secs(10)));
        assert_eq!(code, Some(0));
    }

    #[test]
    fn a_write_that_loses_the_terminal_part_way_stops_at_the_next_check() {
        // a job stop and `bg` during a frame. The writer waits for a PTY that does not read, and another
        // group of its session takes the terminal, as a shell does. The writer stops at its next check, long before
        // its deadline.
        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(10), |fd| {
            // SAFETY: fcntl takes integers only.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
            // A process outside the foreground can set it while SIGTTOU is blocked, as it is in the shell.
            let Some(_other) = fork_kid(|| {
                // SAFETY: integers only.
                unsafe {
                    libc::setpgid(0, 0);
                    libc::usleep(300_000);
                    libc::tcsetpgrp(fd, libc::getpgrp());
                    libc::usleep(5_000_000);
                }
                0
            }) else {
                return 5;
            };
            let big = vec![b'x'; 1 << 20];
            let start = Instant::now();
            match write_owned(fd, &big, Some(start + Duration::from_secs(4)), &|| false, false) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted && start.elapsed() < Duration::from_secs(2) => 0,
                Err(e) if e.kind() == io::ErrorKind::TimedOut => 2,
                Ok(()) => 3,
                Err(_) => 4,
            }
        });
        // The master reads nothing, so the writer waits.
        drop(master);
        assert_eq!(code, Some(0));
    }

    #[test]
    fn a_background_frn_stops_until_one_fg_and_an_ending_signal_or_an_orphaned_group_ends_the_wait() {
        // Linux checks the foreground in the call of `wait_foreground`, so the stop and the check are
        // one step. The session leader acts as the shell, and it ends with the orphan case.
        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let step = Duration::from_secs(5);
            // An ending signal ends the wait, and the job then gives 128 + the signal, as frn does at its exit.
            let wait =
                move || if wait_foreground(fd).is_ok() { 0 } else { crate::input::ended_by().map_or(4, |s| 128 + s) };
            let Some(mut frn) = job(fd, false, wait) else { return 5 };
            if !stopped_by(frn.next(step), libc::SIGTTOU) {
                return 10;
            }
            // A continue with no `fg` (`bg`): frn stops again.
            if !frn.signal(libc::SIGCONT) || !stopped_by(frn.next(step), libc::SIGTTOU) {
                return 11;
            }
            // SAFETY: tcsetpgrp takes integers only.
            if unsafe { libc::tcsetpgrp(fd, frn.pid) } != 0 || !frn.signal(libc::SIGCONT) {
                return 12;
            }
            if frn.exit_code(step) != Some(0) {
                return 13;
            }
            // SAFETY: as above.
            unsafe { libc::tcsetpgrp(fd, libc::getpgrp()) };
            // `kill %1` on a stopped frn: TERM, then CONT. TERM ends the wait when frn continues, and frn ends
            // through its normal exit.
            let Some(mut frn) = job(fd, false, wait) else { return 5 };
            if !stopped_by(frn.next(step), libc::SIGTTOU) {
                return 20;
            }
            frn.signal(libc::SIGTERM);
            frn.signal(libc::SIGCONT);
            if frn.exit_code(step) != Some(128 + libc::SIGTERM) {
                return 21;
            }
            // An orphaned group: this shell, once another group owns the terminal.
            let Some(other) = fork_kid(|| {
                // SAFETY: integers only.
                unsafe {
                    libc::setpgid(0, 0);
                    libc::usleep(5_000_000);
                }
                0
            }) else {
                return 5;
            };
            // SAFETY: integers only.
            unsafe {
                libc::setpgid(other.pid, other.pid);
                libc::tcsetpgrp(fd, other.pid);
            }
            let ready = crate::input::block_signals().is_ok() && crate::input::catch_signals().is_ok();
            if ready && matches!(wait_foreground(fd), Err(e) if e.to_string().contains("orphaned")) { 0 } else { 30 }
        });
        drop(master);
        assert_eq!(code, Some(0));
    }

    #[test]
    fn a_terminal_lost_at_the_raw_mode_set_gives_a_wait_that_term_ends_and_a_new_read_of_the_attributes() {
        // another job takes the terminal between the wait and the set. Linux refuses the set, and frn
        // stops in its own wait, where an ending signal is noted, not in the set with the signals blocked.
        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let step = Duration::from_secs(5);
            // SAFETY: getpgrp takes no argument.
            let shell = unsafe { libc::getpgrp() };
            let lose = move || {
                GIVE_AWAY.store(shell, Ordering::SeqCst);
                if enable_raw_mode().is_ok() { 0 } else { crate::input::ended_by().map_or(4, |s| 128 + s) }
            };
            let Some(mut frn) = job(fd, true, lose) else { return 5 };
            if !stopped_by(frn.next(step), libc::SIGTTOU) {
                return 10;
            }
            frn.signal(libc::SIGTERM);
            frn.signal(libc::SIGCONT);
            if frn.exit_code(step) != Some(128 + libc::SIGTERM) {
                return 11;
            }
            // A change that the shell makes while frn waits stays, as frn reads the attributes again after `fg`.
            let check = move || {
                GIVE_AWAY.store(shell, Ordering::SeqCst);
                if enable_raw_mode().is_err() {
                    return 4;
                }
                let Ok(now) = get_attrs(fd) else { return 6 };
                if (now.c_lflag & libc::ICANON) == 0 && (now.c_lflag & libc::TOSTOP) != 0 { 0 } else { 7 }
            };
            let Some(mut frn) = job(fd, true, check) else { return 5 };
            if !stopped_by(frn.next(step), libc::SIGTTOU) {
                return 20;
            }
            let Ok(mut attrs) = get_attrs(fd) else { return 21 };
            attrs.c_lflag |= libc::TOSTOP;
            if set_attrs(fd, &attrs).is_err() {
                return 22;
            }
            // SAFETY: tcsetpgrp takes integers only.
            if unsafe { libc::tcsetpgrp(fd, frn.pid) } != 0 || !frn.signal(libc::SIGCONT) {
                return 23;
            }
            match frn.exit_code(step) {
                Some(0) => 0,
                Some(c) => 30 + c,
                None => 29,
            }
        });
        drop(master);
        assert_eq!(code, Some(0));
    }

    #[test]
    fn a_terminal_lost_at_a_read_or_a_tostop_write_gives_eintr_and_no_stop() {
        // Linux refuses the read with SIGTTIN, and the write with SIGTTOU when TOSTOP is on. `refused` makes
        // each one EINTR, so frn does not stop there with its ending signals blocked. After the read, frn waits for
        // the foreground as `resume` does, and TERM then CONT ends the wait there.
        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let step = Duration::from_secs(5);
            // SAFETY: getpgrp takes no argument.
            let shell = unsafe { libc::getpgrp() };
            let read = move || {
                let Ok(mut input) = crate::input::UnixInput::new(64) else { return 4 };
                GIVE_AWAY.store(shell, Ordering::SeqCst);
                if !matches!(input.has_pending(), Ok(false)) || !background() {
                    return 6;
                }
                if enable_raw_mode().is_ok() { 0 } else { crate::input::ended_by().map_or(4, |s| 128 + s) }
            };
            let Some(mut frn) = job(fd, true, read) else { return 5 };
            // The stop is the one of the wait (SIGTTOU), not one of the read (SIGTTIN).
            if !stopped_by(frn.next(step), libc::SIGTTOU) {
                return 10;
            }
            frn.signal(libc::SIGTERM);
            frn.signal(libc::SIGCONT);
            if frn.exit_code(step) != Some(128 + libc::SIGTERM) {
                return 11;
            }
            let write = move || {
                let Ok(mut attrs) = get_attrs(fd) else { return 4 };
                attrs.c_lflag |= libc::TOSTOP;
                if set_attrs(fd, &attrs).is_err() {
                    return 6;
                }
                GIVE_AWAY.store(shell, Ordering::SeqCst);
                let end = Instant::now() + Duration::from_secs(2);
                match write_owned(fd, b"frame", Some(end), &|| false, false) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => 0,
                    _ => 7,
                }
            };
            let Some(mut frn) = job(fd, true, write) else { return 5 };
            match frn.exit_code(step) {
                Some(0) => 0,
                Some(c) => 20 + c,
                None => 29,
            }
        });
        drop(master);
        assert_eq!(code, Some(0));
    }

    #[test]
    fn a_terminal_lost_before_the_put_back_keeps_the_attributes_to_put_back() {
        // a job can take the terminal and not set its own attributes. frn then gives an error and keeps
        // the attributes to put back, and puts them back once it owns the terminal again.
        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let step = Duration::from_secs(5);
            // SAFETY: getpgrp takes no argument.
            let shell = unsafe { libc::getpgrp() };
            let frn = move || {
                let raw = || get_attrs(fd).is_ok_and(|a| (a.c_lflag & libc::ICANON) == 0);
                if enable_raw_mode().is_err() || !raw() {
                    return 4;
                }
                // Lost between the check and the set: Linux refuses the set.
                GIVE_AWAY.store(shell, Ordering::SeqCst);
                if disable_raw_mode().is_ok() || !raw() {
                    return 6;
                }
                // Lost before the check: an error again, and the attributes are still kept.
                if disable_raw_mode().is_ok() || !raw() {
                    return 7;
                }
                if wait_foreground(fd).is_err() {
                    return 8;
                }
                if disable_raw_mode().is_err() || raw() {
                    return 9;
                }
                0
            };
            let Some(mut frn) = job(fd, true, frn) else { return 5 };
            if !stopped_by(frn.next(step), libc::SIGTTOU) {
                return 10;
            }
            // SAFETY: tcsetpgrp takes integers only.
            if unsafe { libc::tcsetpgrp(fd, frn.pid) } != 0 || !frn.signal(libc::SIGCONT) {
                return 11;
            }
            match frn.exit_code(step) {
                Some(0) => 0,
                Some(c) => 20 + c,
                None => 29,
            }
        });
        drop(master);
        assert_eq!(code, Some(0));
    }

    #[test]
    fn an_ending_signal_in_the_wait_after_the_screen_was_shown_ends_frn_after_its_put_back() {
        // after `show`, the shell takes the terminal, and the resume of frn waits for it. A SIGTERM in
        // that wait ends the wait, and not frn, so frn puts back its attributes and display modes when it owns the
        // terminal again, and then ends with 128 + SIGTERM.
        let (master, tty) = pty(80, 24);
        nonblocking(&master);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let step = Duration::from_secs(5);
            // SAFETY: getpgrp takes no argument.
            let shell = unsafe { libc::getpgrp() };
            // VMIN and VTIME that are not the default, which the put-back gives back too.
            let Ok(mut set) = get_attrs(fd) else { return 30 };
            set.c_cc[libc::VMIN] = 3;
            set.c_cc[libc::VTIME] = 2;
            if set_attrs(fd, &set).is_err() {
                return 30;
            }
            let Ok(before) = get_attrs(fd) else { return 30 };
            let frn = move || {
                if enable_raw_mode().is_err() || crate::term::show().is_err() {
                    return 4;
                }
                let end = Instant::now() + Duration::from_secs(5);
                while foreground(fd).unwrap_or(false) {
                    if Instant::now() > end {
                        return 6;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                let stop = || crate::input::stop_here().map(drop);
                if !matches!(crate::job_control(background(), crate::term::leave, stop, enable_raw_mode), Ok(None)) {
                    return 7;
                }
                let Some(sig) = crate::input::ended_by() else { return 8 };
                if !foreground(fd).unwrap_or(false) || crate::term::leave().is_err() {
                    return 9;
                }
                128 + sig
            };
            let Some(mut frn) = job(fd, true, frn) else { return 5 };
            let at = |out: &[u8], what: &[u8]| out.windows(what.len()).position(|w| w == what);
            let (mut out, mut buf) = (Vec::new(), [0; 512]);
            let mut read = |out: &mut Vec<u8>| match (&master).read(&mut buf) {
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(_) => std::thread::sleep(Duration::from_millis(1)),
            };
            let end = Instant::now() + step;
            while at(&out, crate::term::SHOW).is_none() {
                if Instant::now() > end {
                    return 31;
                }
                read(&mut out);
            }
            // SAFETY: tcsetpgrp takes integers only, and the shell blocks SIGTTOU.
            if unsafe { libc::tcsetpgrp(fd, shell) } != 0 {
                return 32;
            }
            if !stopped_by(frn.next(step), libc::SIGTTOU) {
                return 33;
            }
            // SAFETY: as above.
            if !frn.signal(libc::SIGTERM) || unsafe { libc::tcsetpgrp(fd, frn.pid) } != 0 || !frn.signal(libc::SIGCONT)
            {
                return 34;
            }
            match frn.exit_code(step) {
                Some(c) if c == 128 + libc::SIGTERM => {}
                Some(c) if c < 100 => return 100 + c,
                _ => return 35,
            }
            let Ok(after) = get_attrs(fd) else { return 36 };
            let flags = |a: &libc::termios| {
                (a.c_iflag, a.c_oflag, a.c_cflag, a.c_lflag, a.c_cc[libc::VMIN], a.c_cc[libc::VTIME])
            };
            if flags(&after) != flags(&before) {
                return 37;
            }
            let end = Instant::now() + step;
            loop {
                let shown = at(&out, crate::term::SHOW).unwrap_or(0);
                let rest = &out[shown..];
                if at(rest, crate::term::HIDE).is_some() && at(rest, crate::term::TITLE_POP).is_some() {
                    break 0;
                }
                if Instant::now() > end {
                    break 38;
                }
                read(&mut out);
            }
        });
        drop(master);
        assert_eq!(code, Some(0));
    }

    #[test]
    fn a_signal_that_the_read_of_keys_takes_after_a_part_of_a_paste_wakes_the_wait_at_once() {
        // the read of keys in `wait` reads the signalfd too. A part of a paste gives no event and no
        // deadline, so an ending signal that came during that read is then only in a flag, and the poll would not wake
        // for it. `LATE` sends the signal just after the read of the chunk.
        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let frn = move || {
                if enable_raw_mode().is_err() {
                    return 4;
                }
                let Ok(mut input) = crate::input::UnixInput::new(64) else { return 6 };
                let mut ready = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                // SAFETY: `ready` is one live entry.
                if unsafe { libc::poll(&raw mut ready, 1, 5000) } != 1 {
                    return 7;
                }
                crate::input::LATE.store(libc::SIGTERM, Ordering::SeqCst);
                let start = Instant::now();
                let Ok(wake) = input.wait(Some(Duration::from_secs(3)), None, false) else { return 8 };
                if !wake.term || wake.input || start.elapsed() >= Duration::from_secs(1) {
                    return 9;
                }
                if crate::input::ended_by() != Some(libc::SIGTERM) || disable_raw_mode().is_err() {
                    return 10;
                }
                0
            };
            let Some(mut frn) = job(fd, true, frn) else { return 5 };
            // The bytes go after raw mode, so the terminal gives them to the read with no line end.
            let end = Instant::now() + Duration::from_secs(5);
            while get_attrs(fd).is_ok_and(|a| (a.c_lflag & libc::ICANON) != 0) {
                if Instant::now() > end {
                    return 30;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if (&master).write_all(b"\x1b[200~ab").is_err() {
                return 31;
            }
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 20 + c,
                None => 29,
            }
        });
        drop(master);
        assert_eq!(code, Some(0));
    }

    #[test]
    fn an_ending_signal_that_frn_takes_while_it_runs_does_not_let_the_wait_for_the_foreground_stop_it() {
        // an ending signal that waits when the step opens the ending signals, or that comes after the
        // last check before the terminal call, runs `noted` while frn runs. The call then must not stop frn, as no
        // continue may come: frn ends at once with 128 + SIGTERM, and Linux gives the shell no stop. An ending that
        // waited makes no terminal call.
        for late in [false, true] {
            let (_master, tty) = pty(80, 24);
            let code = in_session(&tty, Duration::from_secs(20), |fd| {
                let frn = move || {
                    if late {
                        crate::input::LATE.store(libc::SIGTERM, Ordering::SeqCst);
                    } else {
                        // SAFETY: raise takes an integer only. SIGTERM is blocked, so it waits.
                        unsafe { libc::raise(libc::SIGTERM) };
                    }
                    if wait_foreground(fd).is_ok() {
                        return 4;
                    }
                    // An ending that waited makes no terminal call, so no SIGTTOU keeps a loss.
                    if !late && crate::input::take_lost() {
                        return 7;
                    }
                    crate::input::ended_by().map_or(6, |s| 128 + s)
                };
                let Some(mut frn) = job(fd, false, frn) else { return 5 };
                match frn.next(Duration::from_secs(5)) {
                    Some(s) if libc::WIFEXITED(s) && libc::WEXITSTATUS(s) == 128 + libc::SIGTERM => 0,
                    Some(s) if libc::WIFSTOPPED(s) => 10 + libc::WSTOPSIG(s),
                    Some(s) if libc::WIFEXITED(s) => 50 + libc::WEXITSTATUS(s),
                    _ => 49,
                }
            });
            assert_eq!(code, Some(0), "late: {late}");
        }
    }

    #[test]
    fn an_ending_signal_while_another_job_keeps_the_terminal_ends_frn_with_status_1_and_no_cwd() {
        // after `show`, the shell takes the terminal and keeps it. TERM and then CONT end the wait for
        // the foreground, and the put-back fails in the background. The exit then gives status 1 and the line of the
        // failed put-back, and writes no cwd, also after the ending signal, as the terminal can still be raw.
        let dir = crate::tests::private_dir("cwd");
        let cwd = dir.join("cwd");
        let dest = cwd.as_path();
        let note = dir.join("note");
        let (master, tty) = pty(80, 24);
        nonblocking(&master);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let step = Duration::from_secs(5);
            // SAFETY: getpgrp takes no argument.
            let shell = unsafe { libc::getpgrp() };
            let frn = move || {
                if enable_raw_mode().is_err() || crate::term::show().is_err() {
                    return 4;
                }
                let end = Instant::now() + Duration::from_secs(5);
                while foreground(fd).unwrap_or(false) {
                    if Instant::now() > end {
                        return 6;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                let stop = || crate::input::stop_here().map(drop);
                if !matches!(crate::job_control(background(), crate::term::leave, stop, enable_raw_mode), Ok(None)) {
                    return 7;
                }
                let mut lines = Vec::new();
                let root = Ok(Some(std::path::PathBuf::from("/")));
                let code = crate::finish(crate::term::leave(), root, Some(dest), &mut |line: String| lines.push(line));
                if code != 1 || lines.len() != 1 || !lines[0].starts_with("frn: cannot restore the terminal: ") {
                    return 8;
                }
                0
            };
            let Some(mut frn) = job(fd, true, frn) else { return 5 };
            let (mut out, mut buf) = (Vec::new(), [0; 512]);
            let end = Instant::now() + step;
            while !out.windows(crate::term::SHOW.len()).any(|w| w == crate::term::SHOW) {
                if Instant::now() > end {
                    // On timeout, report what the child did:
                    // its wait status (it ended or stopped), or its kernel state and wait channel while it runs.
                    let pid = frn.pid;
                    let look = |f: &str| std::fs::read_to_string(format!("/proc/{pid}/{f}")).unwrap_or_default();
                    let (stat, wchan) = (look("stat"), look("wchan"));
                    let status = frn.next(Duration::from_millis(20));
                    let seen = String::from_utf8_lossy(&out);
                    let _ = std::fs::write(&note, format!("job {pid}: {status:?} {stat:?} {wchan:?}, read {seen:?}"));
                    return 31;
                }
                match (&master).read(&mut buf) {
                    Ok(n) => out.extend_from_slice(&buf[..n]),
                    Err(_) => std::thread::sleep(Duration::from_millis(1)),
                }
            }
            // SAFETY: tcsetpgrp takes integers only, and the shell blocks SIGTTOU.
            if unsafe { libc::tcsetpgrp(fd, shell) } != 0 {
                return 32;
            }
            if !stopped_by(frn.next(step), libc::SIGTTOU) {
                return 33;
            }
            if !frn.signal(libc::SIGTERM) || !frn.signal(libc::SIGCONT) {
                return 34;
            }
            match frn.exit_code(step) {
                Some(0) => {}
                Some(c) => return 100 + c,
                None => return 35,
            }
            // frn could not put back the attributes, so the terminal is still raw.
            match get_attrs(fd) {
                Ok(a) if (a.c_lflag & libc::ICANON) == 0 => 0,
                _ => 36,
            }
        });
        drop(master);
        let written = cwd.exists();
        let note = std::fs::read_to_string(&note).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, Some(0), "{note}");
        assert!(!written, "no cwd after a failed put-back");
    }

    #[test]
    fn a_loss_of_the_terminal_that_ends_before_job_control_still_sets_raw_mode_again() {
        // another group takes the terminal just before the read of keys, puts it in canonical mode and
        // gives it back before job control runs, with no continue. frn saw the loss, so job control takes the
        // terminal again: raw mode and a full repaint.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            // SAFETY: getpgrp takes no argument.
            let shell = unsafe { libc::getpgrp() };
            let frn = move || {
                let Ok(mut input) = crate::input::UnixInput::new(64) else { return 4 };
                if enable_raw_mode().is_err() {
                    return 5;
                }
                GIVE_AWAY.store(shell, Ordering::SeqCst);
                match input.wait(None, None, false) {
                    Ok(w) if !w.input && !w.term && background() => {}
                    _ => return 6,
                }
                // The other job gives the terminal back in canonical mode. A group in the background with SIGTTOU
                // blocked can take the terminal.
                // SAFETY: sigset and integer syscalls on live locals only.
                let back = unsafe {
                    let mut ttou: libc::sigset_t = std::mem::zeroed();
                    libc::sigemptyset(&raw mut ttou);
                    libc::sigaddset(&raw mut ttou, libc::SIGTTOU);
                    libc::pthread_sigmask(libc::SIG_BLOCK, &raw const ttou, std::ptr::null_mut());
                    let given = libc::tcsetpgrp(fd, libc::getpgrp()) == 0;
                    libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const ttou, std::ptr::null_mut());
                    given
                };
                let Ok(mut cooked) = get_attrs(fd) else { return 7 };
                cooked.c_lflag |= libc::ICANON | libc::ECHO;
                if !back || set_attrs(fd, &cooked).is_err() || background() {
                    return 8;
                }
                let stop = || crate::input::stop_here().map(drop);
                let took = crate::job_control(background(), || Ok(()), stop, enable_raw_mode);
                if !matches!(took, Ok(Some((true, None)))) {
                    return 9;
                }
                match get_attrs(fd) {
                    Ok(a) if (a.c_lflag & libc::ICANON) == 0 => 0,
                    _ => 10,
                }
            };
            let Some(mut frn) = job(fd, true, frn) else { return 3 };
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 20 + c,
                None => 29,
            }
        });
        assert_eq!(code, Some(0));
    }

    #[test]
    fn an_ending_signal_in_the_wait_for_the_terminal_lets_no_terminal_call_run_in_the_background() {
        // after an ending signal in the wait for the foreground, SIGTTOU has a handler, not the ignore
        // action. So Linux refuses the terminal call in the background with EINTR and does not run it. On a serial
        // line, TIOCCBRK would end a break of the job that owns the terminal. A child that frn starts then gets the
        // default action of SIGTTOU through exec, and the child reports it. The job sends its own TERM.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let frn = move || {
                let step = crate::input::foreground_step(|| {
                    // SAFETY: raise takes an integer, and TIOCCBRK takes no argument.
                    let rc = unsafe {
                        libc::raise(libc::SIGTERM);
                        libc::ioctl(fd, libc::TIOCCBRK)
                    };
                    let err = io::Error::last_os_error().raw_os_error();
                    let child = crate::tests::cmd_output(
                        std::process::Command::new("grep").args(["^SigIgn:", "/proc/self/status"]),
                    );
                    (rc, err, child)
                });
                let Ok((rc, err, child)) = step else { return 4 };
                if crate::input::ended_by() != Some(libc::SIGTERM) {
                    return 5;
                }
                if rc != -1 || err != Some(libc::EINTR) {
                    return 6;
                }
                let Ok(out) = child else { return 7 };
                let text = String::from_utf8_lossy(&out.stdout);
                let mask = text.trim().strip_prefix("SigIgn:").and_then(|m| u64::from_str_radix(m.trim(), 16).ok());
                let Some(mask) = mask else { return 8 };
                if mask & (1 << (libc::SIGTTOU - 1)) != 0 {
                    return 9;
                }
                0
            };
            let Some(mut frn) = job(fd, false, frn) else { return 3 };
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 20 + c,
                None => 29,
            }
        });
        assert_eq!(code, Some(0));
    }

    #[test]
    fn the_rest_of_an_escape_sequence_that_comes_while_a_key_runs_stays_one_key() {
        // a chunk ends with ESC after a key, and the rest of an arrow key comes 5 ms later, while
        // the main loop runs that key for 100 ms. frn waits for the rest before it gives the key, so it reads Up,
        // not Escape and two more keys. A lone ESC after a key is still an Escape.
        use crate::event::KeyCode;
        use crate::input::InputEvent;
        let (master, tty) = pty(80, 24);
        let fd = tty.as_raw_fd();
        let mut frn = fork_kid(|| {
            // SAFETY: integers only.
            if unsafe { libc::setsid() < 0 || libc::ioctl(fd, libc::TIOCSCTTY, 0) != 0 } {
                return 1;
            }
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 2;
            }
            if enable_raw_mode().is_err() {
                return 3;
            }
            let Ok(mut input) = crate::input::UnixInput::new(64) else { return 4 };
            let mut got = Vec::new();
            let end = Instant::now() + Duration::from_secs(5);
            // The loop of a batch, with a key that takes 100 ms.
            while got.len() < 4 && Instant::now() < end {
                if !matches!(input.has_pending(), Ok(true)) {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                let Some(ev) = input.next_event() else { continue };
                if let InputEvent::Key(key) = ev {
                    got.push(key.code);
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            let want = [KeyCode::Char('x'), KeyCode::Up, KeyCode::Char('y'), KeyCode::Esc];
            if got == want { 0 } else { 10 + got.len() as i32 }
        })
        .expect("fork");
        // frn is in its loop well before this.
        std::thread::sleep(Duration::from_millis(300));
        (&master).write_all(b"x\x1b").unwrap();
        std::thread::sleep(Duration::from_millis(5));
        (&master).write_all(b"[A").unwrap();
        std::thread::sleep(Duration::from_millis(500));
        (&master).write_all(b"y\x1b").unwrap();
        let code = frn.exit_code(Duration::from_secs(10));
        drop(master);
        assert_eq!(code, Some(0));
    }

    #[test]
    fn a_loss_of_the_terminal_that_the_second_read_of_keys_sees_stays_for_job_control() {
        // a chunk ends with ESC after a key, so frn reads again for the rest. Another group takes the
        // terminal just before that read, so Linux refuses it. The loss stays for job control, and the key of the
        // first read still comes.
        let (master, tty) = pty(80, 24);
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            (&master).write_all(b"x\x1b").unwrap();
            std::thread::sleep(Duration::from_millis(5));
            (&master).write_all(b"[A").unwrap();
            master
        });
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            // SAFETY: getpgrp takes no argument.
            let shell = unsafe { libc::getpgrp() };
            let frn = move || {
                let Ok(mut input) = crate::input::UnixInput::new(64) else { return 4 };
                if enable_raw_mode().is_err() {
                    return 5;
                }
                // The first bytes are there before the wait, so its first read gets them, and the next read is the
                // one that waits for the rest.
                let mut first = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                // SAFETY: `first` is one live pollfd for the call.
                if unsafe { libc::poll(&raw mut first, 1, 5000) } != 1 {
                    return 11;
                }
                GIVE_SKIP.store(1, Ordering::SeqCst);
                GIVE_AWAY.store(shell, Ordering::SeqCst);
                if input.wait(Some(Duration::from_secs(5)), None, false).is_err() || !background() {
                    return 6;
                }
                if !crate::input::take_lost() {
                    return 7;
                }
                // A resize flag that the fork copied can come first.
                let key = std::iter::from_fn(|| input.next_event())
                    .find(|ev| !matches!(ev, crate::input::InputEvent::Resize));
                match key {
                    Some(crate::input::InputEvent::Key(k)) if k.code == crate::event::KeyCode::Char('x') => 0,
                    None => 8,
                    Some(_) => 10,
                }
            };
            let Some(mut frn) = job(fd, true, frn) else { return 3 };
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 20 + c,
                None => 29,
            }
        });
        drop(writer.join());
        assert_eq!(
            code,
            Some(0),
            "26: the second read was not refused, 27: no loss stays, 28: no key, 30: another event, 31: no bytes"
        );
    }

    #[test]
    fn a_read_of_keys_that_linux_refuses_with_eio_is_a_loss_and_not_an_error() {
        // in an orphaned process group, Linux refuses a read from the background with EIO and sends
        // no SIGTTIN. The shell of `in_session` is such a group. It takes the place of frn, and another group takes
        // the terminal just before the read. That is a loss for job control, not an error that ends frn.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 2;
            }
            let Some(mut other) = job(fd, false, || {
                std::thread::sleep(Duration::from_secs(2));
                0
            }) else {
                return 3;
            };
            let Ok(mut input) = crate::input::UnixInput::new(64) else { return 4 };
            GIVE_AWAY.store(other.pid, Ordering::SeqCst);
            let got = input.has_pending();
            let lost = crate::input::take_lost();
            let _ = other.exit_code(Duration::from_secs(5));
            match got {
                Ok(_) if lost => 0,
                Ok(_) => 6,
                Err(_) => 5,
            }
        });
        assert_eq!(code, Some(0), "5: the refusal ended frn with an error, 6: no loss stays");
    }

    #[test]
    fn a_read_that_linux_refuses_stays_a_loss_when_the_terminal_comes_back_before_frn_looks() {
        // Linux refuses a read of keys from the background with SIGTTIN. The terminal comes back before
        // frn looks at the owner, so only the action of the signal can keep the loss. Job control then sets raw mode
        // again and repaints all.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            // SAFETY: getpgrp takes no argument.
            let shell = unsafe { libc::getpgrp() };
            let frn = move || {
                let Ok(mut input) = crate::input::UnixInput::new(64) else { return 4 };
                if enable_raw_mode().is_err() {
                    return 5;
                }
                // SAFETY: getpgrp takes no argument.
                GIVE_AFTER.store(unsafe { libc::getpgrp() }, Ordering::SeqCst);
                GIVE_AWAY.store(shell, Ordering::SeqCst);
                let got = input.has_pending();
                if background() || GIVE_AFTER.load(Ordering::SeqCst) != 0 {
                    return 6;
                }
                match got {
                    Ok(_) if crate::input::take_lost() => 0,
                    Ok(_) => 7,
                    Err(_) => 8,
                }
            };
            let Some(mut frn) = job(fd, true, frn) else { return 3 };
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 20 + c,
                None => 29,
            }
        });
        assert_eq!(code, Some(0), "26: the terminal did not come back, 27: no loss stays, 28: an error");
    }

    #[test]
    fn a_read_refused_with_eio_stays_a_loss_when_the_terminal_comes_back_before_frn_looks() {
        // in an orphaned process group, Linux refuses a read from the background with EIO. The
        // terminal comes back before frn looks at the owner. That is still a loss, and not an error that ends frn.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 2;
            }
            let Some(mut other) = job(fd, false, || {
                std::thread::sleep(Duration::from_secs(2));
                0
            }) else {
                return 3;
            };
            let Ok(mut input) = crate::input::UnixInput::new(64) else { return 4 };
            // SAFETY: getpgrp takes no argument.
            GIVE_AFTER.store(unsafe { libc::getpgrp() }, Ordering::SeqCst);
            GIVE_AWAY.store(other.pid, Ordering::SeqCst);
            let got = input.has_pending();
            let back = !background() && GIVE_AFTER.load(Ordering::SeqCst) == 0;
            let lost = crate::input::take_lost();
            let _ = other.exit_code(Duration::from_secs(5));
            match got {
                Ok(_) if !back => 7,
                Ok(_) if lost => 0,
                Ok(_) => 6,
                Err(_) => 5,
            }
        });
        assert_eq!(code, Some(0), "5: the refusal ended frn with an error, 6: no loss stays, 7: no handback");
    }

    #[test]
    fn a_write_that_linux_refuses_stays_a_loss_when_the_terminal_comes_back_before_frn_looks() {
        // with TOSTOP, Linux refuses a write of a frame from the background with SIGTTOU. The terminal
        // comes back before the writer looks at the owner again, so the writer writes the frame. Only the action of the
        // signal can keep the loss, and job control then repaints all.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            // SAFETY: getpgrp takes no argument.
            let shell = unsafe { libc::getpgrp() };
            let frn = move || {
                if enable_raw_mode().is_err() {
                    return 5;
                }
                // SAFETY: `t` is writable storage that tcgetattr fills. The job owns the terminal.
                let tostop = unsafe {
                    let mut t: libc::termios = std::mem::zeroed();
                    libc::tcgetattr(fd, &raw mut t) == 0 && {
                        t.c_lflag |= libc::TOSTOP;
                        libc::tcsetattr(fd, libc::TCSANOW, &raw const t) == 0
                    }
                };
                if !tostop {
                    return 6;
                }
                // SAFETY: getpgrp takes no argument.
                GIVE_AFTER.store(unsafe { libc::getpgrp() }, Ordering::SeqCst);
                GIVE_AWAY.store(shell, Ordering::SeqCst);
                let wrote = write_owned(fd, b"frame", Some(Instant::now() + Duration::from_secs(5)), &|| false, false);
                if background() || GIVE_AFTER.load(Ordering::SeqCst) != 0 {
                    return 7;
                }
                match wrote {
                    Ok(()) if crate::input::take_lost() => 0,
                    Ok(()) => 8,
                    Err(_) => 10,
                }
            };
            let Some(mut frn) = job(fd, true, frn) else { return 3 };
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 20 + c,
                None => 29,
            }
        });
        assert_eq!(code, Some(0), "27: the terminal did not come back, 28: no loss stays, 30: no write");
    }

    #[test]
    fn a_second_eio_in_a_row_while_frn_owns_the_terminal_is_an_error() {
        // the first EIO while frn owns the terminal can be a refusal before a handback, so it is a
        // loss. A second one of the same kind with no call of that kind that worked between them is a terminal that
        // is gone. A look at the owner that fails is an error too. A read that gives EIO again and again is an error
        // also when the writes between them work. The records are set in a child, so no other
        // test sees them.
        let mut kid = fork_kid(|| {
            use crate::input::{eio_is_loss, tty_works};
            let (yes, no) = (Some(true), Some(false));
            let steps = [
                (TtyOp::Read, yes, true),
                (TtyOp::Read, yes, false),
                (TtyOp::Read, no, true),
                (TtyOp::Read, yes, true),
                (TtyOp::Write, yes, true),
                (TtyOp::Set, yes, true),
                (TtyOp::Read, None, false),
            ];
            if let Some(i) = steps.iter().position(|&(op, owner, loss)| eio_is_loss(op, owner) != loss) {
                return 10 + i as i32;
            }
            tty_works(TtyOp::Write);
            tty_works(TtyOp::Set);
            if eio_is_loss(TtyOp::Read, yes) {
                return 20;
            }
            tty_works(TtyOp::Read);
            if !eio_is_loss(TtyOp::Read, yes) {
                return 21;
            }
            0
        })
        .expect("fork");
        let code = kid.exit_code(Duration::from_secs(10));
        assert_eq!(code, Some(0), "10 + the wrong step, 20: a write cleared the read, 21: a read did not clear it");
    }

    /// True when the local mode `flag` of the terminal `fd` is on.
    fn lflag(fd: RawFd, flag: libc::tcflag_t) -> bool {
        get_attrs(fd).is_ok_and(|t| t.c_lflag & flag != 0)
    }

    /// Turns the local mode `flag` of the terminal `fd` on or off, as the job that owns it can.
    fn set_lflag(fd: RawFd, flag: libc::tcflag_t, on: bool) -> bool {
        get_attrs(fd).is_ok_and(|mut t| {
            if on {
                t.c_lflag |= flag;
            } else {
                t.c_lflag &= !flag;
            }
            set_attrs(fd, &t).is_ok()
        })
    }

    #[test]
    fn a_frame_refused_with_eio_is_a_loss_and_job_control_takes_the_terminal_again() {
        // in an orphaned process group, Linux refuses a TOSTOP write from the background with EIO and
        // no SIGTTOU. The terminal comes back before the writer looks at the owner. The frame gives way and does not
        // end frn, and job control then sets raw mode again and repaints all.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 2;
            }
            if enable_raw_mode().is_err() || !set_lflag(fd, libc::TOSTOP, true) {
                return 3;
            }
            let Some(mut other) = job(fd, false, || {
                std::thread::sleep(Duration::from_secs(2));
                0
            }) else {
                return 4;
            };
            // SAFETY: getpgrp takes no argument.
            GIVE_AFTER.store(unsafe { libc::getpgrp() }, Ordering::SeqCst);
            GIVE_AWAY.store(other.pid, Ordering::SeqCst);
            let wrote = screen(None, || false, true).and_then(|mut out| out.write(b"frame"));
            let back = !background() && GIVE_AFTER.load(Ordering::SeqCst) == 0;
            let _ = other.exit_code(Duration::from_secs(5));
            if !back {
                return 5;
            }
            if !matches!(&wrote, Err(e) if e.kind() == io::ErrorKind::Interrupted) {
                return 6;
            }
            // The other job can leave the terminal canonical.
            if !set_lflag(fd, libc::ICANON, true) {
                return 7;
            }
            let stop = || crate::input::stop_here().map(drop);
            match crate::job_control(background(), || Ok(()), stop, enable_raw_mode) {
                Ok(Some((true, None))) if !lflag(fd, libc::ICANON) => 0,
                Ok(Some((true, None))) => 8,
                _ => 9,
            }
        });
        assert_eq!(code, Some(0), "5: no handback, 6: the frame did not give way, 8: no raw mode, 9: no repaint");
    }

    #[test]
    fn a_set_of_the_attributes_refused_with_eio_is_tried_again_when_the_terminal_comes_back() {
        // in an orphaned process group, Linux refuses an attribute set from the background with EIO
        // and no SIGTTOU. The terminal comes back before frn looks at the owner. Raw mode and its put-back try again
        // and work, and the put-back keeps the attributes to put back until then. A read that finds no key between
        // the two handbacks shows a terminal that works, so the second EIO is a first one again.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 2;
            }
            let Some(mut other) = job(fd, false, || {
                std::thread::sleep(Duration::from_secs(3));
                0
            }) else {
                return 3;
            };
            let pid = other.pid;
            // SAFETY: getpgrp takes no argument.
            let me = unsafe { libc::getpgrp() };
            let hand = || {
                GIVE_AFTER.store(me, Ordering::SeqCst);
                GIVE_AWAY.store(pid, Ordering::SeqCst);
            };
            let handed =
                || !background() && GIVE_AFTER.load(Ordering::SeqCst) == 0 && GIVE_AWAY.load(Ordering::SeqCst) == 0;
            hand();
            let raw = enable_raw_mode();
            let code = if !handed() {
                4
            } else if raw.is_err() || lflag(fd, libc::ICANON) || !crate::input::take_lost() {
                5
            } else {
                // Job control takes the loss, so the read that comes next is not skipped.
                let idle = crate::input::UnixInput::new(64).and_then(|mut input| input.has_pending());
                hand();
                let back = disable_raw_mode();
                let kept = ORIGINAL.lock().is_ok_and(|original| original.is_some());
                if !matches!(idle, Ok(false)) {
                    6
                } else if !handed() {
                    7
                } else if back.is_err() || !lflag(fd, libc::ICANON) || kept || !crate::input::take_lost() {
                    8
                } else {
                    0
                }
            };
            let _ = other.exit_code(Duration::from_secs(5));
            code
        });
        assert_eq!(code, Some(0), "5: raw mode failed or kept no loss, 8: the put-back failed or kept no loss");
    }

    #[test]
    fn a_terminal_that_goes_back_and_forth_between_jobs_ends_a_set_of_the_attributes_after_set_tries() {
        // Linux refuses each set from the background with EIO, and the terminal comes back after each
        // look at the owner, so each EIO is a loss. Raw mode and its put-back give an error after `SET_TRIES` such
        // losses. The put-back keeps the attributes to put back, and the cleanup of the display still runs;
        // only the attribute sets meet the handoff, and frn owns the terminal before and after the display
        // cleanup.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 2;
            }
            let Some(mut other) = job(fd, false, || {
                std::thread::sleep(Duration::from_secs(3));
                0
            }) else {
                return 3;
            };
            // SAFETY: getpgrp takes no argument.
            FLIP_BACK.store(unsafe { libc::getpgrp() }, Ordering::SeqCst);
            FLIP_TO.store(other.pid, Ordering::SeqCst);
            let flips = 10;
            let left = flips - SET_TRIES;
            let check = || {
                FLIPS.store(flips, Ordering::SeqCst);
                let raw = enable_raw_mode();
                if raw.is_ok() || FLIPS.load(Ordering::SeqCst) != left || !lflag(fd, libc::ICANON) {
                    return 4;
                }
                FLIPS.store(0, Ordering::SeqCst);
                if !crate::input::take_lost() || enable_raw_mode().is_err() || crate::term::show().is_err() {
                    return 5;
                }
                if !foreground(fd).unwrap_or(false) {
                    return 9;
                }
                FLIPS.store(flips, Ordering::SeqCst);
                let back = crate::term::leave();
                let kept = ORIGINAL.lock().is_ok_and(|original| original.is_some());
                if back.is_ok() || FLIPS.load(Ordering::SeqCst) != left || !kept || lflag(fd, libc::ICANON) {
                    return 6;
                }
                if !foreground(fd).unwrap_or(false) {
                    return 10;
                }
                FLIPS.store(0, Ordering::SeqCst);
                let on = cleanup(Instant::now() + Duration::from_secs(1))
                    .map(|out| out.modes.shown || out.modes.titled || out.modes.kitty_kbd);
                if !matches!(on, Ok(false)) || !crate::input::take_lost() {
                    return 7;
                }
                if crate::term::leave().is_err() || !lflag(fd, libc::ICANON) {
                    return 8;
                }
                0
            };
            let code = check();
            let _ = other.exit_code(Duration::from_secs(5));
            code
        });
        let codes = "4: raw mode, 6: the put-back, 7: the display cleanup, 8: the put-back after it, 9, 10: the owner";
        assert_eq!(code, Some(0), "{codes}");
    }

    #[test]
    fn two_handbacks_with_a_read_that_finds_no_key_between_them_are_two_losses() {
        // a read that Linux refuses with EIO before a handback is a loss. A read after it that
        // finds no key (EAGAIN) shows a terminal that works, so the EIO of a second handback is a loss again, and not
        // an error that ends frn.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 2;
            }
            let Some(mut other) = job(fd, false, || {
                std::thread::sleep(Duration::from_secs(3));
                0
            }) else {
                return 3;
            };
            let pid = other.pid;
            let Ok(mut input) = crate::input::UnixInput::new(64) else { return 4 };
            // SAFETY: getpgrp takes no argument.
            let me = unsafe { libc::getpgrp() };
            let mut code = 0;
            for (i, give) in [true, false, true].into_iter().enumerate() {
                if give {
                    GIVE_AFTER.store(me, Ordering::SeqCst);
                    GIVE_AWAY.store(pid, Ordering::SeqCst);
                }
                let got = input.has_pending();
                let back = !background() && GIVE_AFTER.load(Ordering::SeqCst) == 0;
                let lost = crate::input::take_lost();
                if !matches!(got, Ok(false)) || !back || lost != give {
                    code = 10 + i as i32;
                    break;
                }
            }
            let _ = other.exit_code(Duration::from_secs(5));
            code
        });
        assert_eq!(code, Some(0), "10 + the read with the wrong answer: 12 is a second handback that ended frn");
    }

    #[test]
    fn a_read_refused_with_eio_after_frn_saw_another_owner_is_a_loss_again() {
        // a read that Linux refuses with EIO before a handback is a loss. Then frn sees another
        // job own the terminal at the look before a read, and gets it back. That look starts the records again, so
        // the EIO of the next handback is a loss again, and not an error that ends frn. No read works between them.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 2;
            }
            let Some(mut other) = job(fd, false, || {
                std::thread::sleep(Duration::from_secs(3));
                0
            }) else {
                return 3;
            };
            let pid = other.pid;
            let Ok(mut input) = crate::input::UnixInput::new(64) else { return 4 };
            // SAFETY: getpgrp takes no argument.
            let me = unsafe { libc::getpgrp() };
            let mut lost = |give: bool| {
                if give {
                    GIVE_AFTER.store(me, Ordering::SeqCst);
                    GIVE_AWAY.store(pid, Ordering::SeqCst);
                }
                matches!(input.has_pending(), Ok(false)) && crate::input::take_lost()
            };
            let first = lost(true) && !background();
            // SAFETY: tcsetpgrp takes integers only. frn owns the terminal, so Linux lets it give it away.
            let given = first && unsafe { libc::tcsetpgrp(fd, pid) } == 0;
            let code = if !first {
                10
            } else if !given || !lost(false) {
                11
            } else {
                hand_back(fd, me);
                if background() || !lost(true) || background() { 12 } else { 0 }
            };
            let _ = other.exit_code(Duration::from_secs(5));
            code
        });
        let codes = "10: the first handback, 11: the look that sees another owner, 12: the second handback";
        assert_eq!(code, Some(0), "{codes}");
    }

    #[test]
    fn a_look_of_the_main_loop_that_sees_another_owner_starts_the_eio_records_again() {
        // after a first EIO of a read, the main loop sees another job own the terminal through
        // `background`, and the terminal comes back before any other look. That look starts the records again, so the
        // EIO of the next handback is a first one again, and not an error that ends frn. A look that fails keeps them.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 2;
            }
            let Some(mut other) = job(fd, false, || {
                std::thread::sleep(Duration::from_secs(3));
                0
            }) else {
                return 3;
            };
            // SAFETY: getpgrp takes no argument.
            let me = unsafe { libc::getpgrp() };
            let read = crate::input::TtyOp::Read;
            let first = crate::input::eio_is_loss(read, Some(true));
            let mut pipe = [-1; 2];
            // SAFETY: `pipe` is storage for two descriptors, which the closes below end.
            let failed = unsafe { libc::pipe(pipe.as_mut_ptr()) } == 0 && foreground(pipe[0]).is_err();
            // SAFETY: as above.
            let _ = unsafe { pipe.map(|end| libc::close(end)) };
            let kept = !crate::input::eio_is_loss(read, Some(true));
            // SAFETY: tcsetpgrp takes integers only. frn owns the terminal, so Linux lets it give it away.
            let seen = unsafe { libc::tcsetpgrp(fd, other.pid) } == 0 && background();
            hand_back(fd, me);
            let code = if !first {
                10
            } else if !failed || !kept {
                11
            } else if !seen || background() {
                12
            } else if !crate::input::eio_is_loss(read, Some(true)) {
                13
            } else {
                0
            };
            let _ = other.exit_code(Duration::from_secs(5));
            code
        });
        let codes = "10: the first EIO, 11: a failed look, 12: the handback, 13: the look of the main loop";
        assert_eq!(code, Some(0), "{codes}");
    }

    #[test]
    fn a_loss_of_the_terminal_that_the_frame_writer_sees_stays_for_job_control() {
        // another group takes the terminal before a frame. The writer paints nothing, and the loss
        // stays for job control, which then sets raw mode again and repaints all, also when the terminal comes back
        // first.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            // SAFETY: getpgrp takes no argument.
            let shell = unsafe { libc::getpgrp() };
            let frn = move || {
                if enable_raw_mode().is_err() {
                    return 5;
                }
                // SAFETY: tcsetpgrp takes integers only. The job owns the terminal, so Linux lets it give it away.
                let given = unsafe { libc::tcsetpgrp(fd, shell) } == 0;
                if !given || !background() {
                    return 6;
                }
                let refused = screen(None, || false, false).err().map(|e| e.kind());
                if refused != Some(io::ErrorKind::Interrupted) {
                    return 7;
                }
                if crate::input::take_lost() { 0 } else { 8 }
            };
            let Some(mut frn) = job(fd, true, frn) else { return 3 };
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 20 + c,
                None => 29,
            }
        });
        assert_eq!(code, Some(0), "27: the writer did not refuse, 28: no loss stays");
    }

    #[test]
    fn an_ending_signal_that_waits_goes_before_a_stop_that_came_for_the_thread() {
        // Linux delivers a signal for the thread before one for the process, whatever their
        // numbers. A SIGTSTP for the thread and a SIGTERM for the process wait when frn stops after the put-back of
        // the terminal. The ending signal opens first, so the TERM ends frn, and frn does not stop.
        an_ending_goes_before_the_stop(true);
    }

    #[test]
    fn an_ending_signal_that_comes_after_the_endings_open_goes_before_the_stop() {
        // the ending signals stay open while SIGTSTP opens, so a SIGTERM that comes between the
        // two opens ends frn, and frn does not stop.
        an_ending_goes_before_the_stop(false);
    }

    /// A kid in a group of its own with the signals of frn blocked and a SIGTSTP for its thread. It tells the test
    /// through a pipe when it is ready for a SIGTERM: `at_entry`, before `stop_here`, and the SIGTERM then waits at
    /// the entry. Else in `stop_after`, after the ending signals open, where the kid then waits 5 s. The kid must end
    /// by the SIGTERM and not stop (a child that got the SIGTERM before blocking it ended in the
    /// same way, so the test requires `stop_here`).
    fn an_ending_goes_before_the_stop(at_entry: bool) {
        let mut ends = [0; 2];
        // SAFETY: `ends` is writable storage for two descriptors.
        assert_eq!(unsafe { libc::pipe(ends.as_mut_ptr()) }, 0);
        let [took, tell] = ends;
        // SAFETY: `tell` is the write end of the pipe, and the byte is live.
        let ready = || unsafe { libc::write(tell, [1u8].as_ptr().cast(), 1) } == 1;
        let mut kid = fork_kid(|| {
            // SAFETY: setpgid takes integers only. A group of its own, which is not orphaned, can stop.
            if unsafe { libc::setpgid(0, 0) } != 0 {
                return 1;
            }
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() {
                return 2;
            }
            // SAFETY: raise takes an integer only. SIGTSTP is blocked, so it waits for this thread.
            unsafe { libc::raise(libc::SIGTSTP) };
            if !at_entry {
                let between = || {
                    if ready() {
                        std::thread::sleep(Duration::from_secs(5));
                    }
                };
                return if crate::input::stop_after(between).is_err() { 4 } else { 5 };
            }
            if !ready() {
                return 3;
            }
            let term_waits = || {
                // SAFETY: an all-zero sigset is valid storage, which sigpending fills.
                unsafe {
                    let mut set: libc::sigset_t = std::mem::zeroed();
                    libc::sigpending(&raw mut set) == 0 && libc::sigismember(&raw const set, libc::SIGTERM) == 1
                }
            };
            let end = Instant::now() + Duration::from_secs(5);
            while !term_waits() {
                if Instant::now() > end {
                    return 6;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if crate::input::stop_here().is_err() { 4 } else { 5 }
        })
        .expect("fork");
        let mut poll = libc::pollfd { fd: took, events: libc::POLLIN, revents: 0 };
        let mut byte = 0u8;
        // SAFETY: `poll` is one live pollfd, and `byte` is writable storage for one byte.
        let got =
            unsafe { libc::poll(&raw mut poll, 1, 5000) == 1 && libc::read(took, (&raw mut byte).cast(), 1) == 1 };
        // SAFETY: the test owns both ends of the pipe and uses neither after this.
        unsafe {
            libc::close(took);
            libc::close(tell);
        }
        assert!(got, "the kid did not get ready: {:?}", kid.next(Duration::ZERO));
        assert!(kid.signal(libc::SIGTERM), "the guard sends SIGTERM to the kid");
        let status = kid.next(Duration::from_secs(10));
        let ended = status.is_some_and(|s| libc::WIFSIGNALED(s) && libc::WTERMSIG(s) == libc::SIGTERM);
        assert!(ended, "the kid stopped or ended in another way: {status:?}");
    }

    #[test]
    fn sigttin_and_sigttou_change_only_after_the_endings_open() {
        // another process of the group can make Linux send SIGTTIN or SIGTTOU at any time. A stop
        // step keeps their action `refused`, and a step that waits for the foreground gives them their default action
        // only after the ending signals open, so an ending that waits acts first. An ending that comes during that
        // change keeps them `refused`, and they come back before the endings close
        // Only SIGTTOU gets its default action, and not after frn took an ending, at the
        // change itself. The test raises that signal on its own thread only.
        let mut kid = fork_kid(|| {
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() {
                return 1;
            }
            let state = || {
                // SAFETY: an all-zero sigaction and sigset are valid storage, which the calls fill.
                unsafe {
                    let mut act: libc::sigaction = std::mem::zeroed();
                    let mut mask: libc::sigset_t = std::mem::zeroed();
                    let kept = [libc::SIGTTIN, libc::SIGTTOU].into_iter().all(|sig| {
                        libc::sigaction(sig, std::ptr::null(), &raw mut act) == 0 && act.sa_sigaction != libc::SIG_DFL
                    });
                    let open = libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &raw mut mask) == 0
                        && libc::sigismember(&raw const mask, libc::SIGTERM) == 0;
                    kept && open
                }
            };
            // SAFETY: an all-zero sigaction is valid storage, which the call fills.
            let tin = || unsafe {
                let mut act: libc::sigaction = std::mem::zeroed();
                libc::sigaction(libc::SIGTTIN, std::ptr::null(), &raw mut act) == 0 && act.sa_sigaction != libc::SIG_DFL
            };
            let (mut seen, mut tin_kept) = ([false; 2], false);
            if !matches!(crate::input::stop_after(|| seen[0] = state()), Ok(false)) {
                return 2;
            }
            if crate::input::foreground_step_after(|| seen[1] = state(), || tin_kept = tin()).is_err() {
                return 3;
            }
            if !tin_kept {
                return 9;
            }
            let kept = crate::input::EXIT_KEPT.load(Ordering::SeqCst);
            crate::input::SWAP_LATE.store(libc::SIGTERM, Ordering::SeqCst);
            let mut late = false;
            if crate::input::foreground_step_after(|| (), || late = state()).is_err() {
                return 3;
            }
            // An ending that frn took before the step keeps both handlers at the change and in the step.
            let mut after = false;
            if crate::input::foreground_step_after(|| (), || after = state()).is_err() {
                return 3;
            }
            if crate::input::DEFAULT_AFTER_END.load(Ordering::SeqCst) || !after {
                return 8;
            }
            if crate::input::TTOU_OPEN.load(Ordering::SeqCst) {
                return 10;
            }
            match (seen, kept, late, crate::input::ended_by()) {
                ([true, true], true, true, Some(libc::SIGTERM)) => 0,
                ([false, _], ..) => 4,
                ([_, false], ..) => 5,
                (_, false, ..) => 7,
                _ => 6,
            }
        })
        .expect("fork");
        let code = kid.exit_code(Duration::from_secs(10));
        let codes = "4: stop step, 5: wait for the foreground, 6: an ending in the change, 7: exit";
        assert_eq!(code, Some(0), "{codes}, 8: after an ending, 9: SIGTTIN in the step, 10: SIGTTOU open");
    }

    #[cfg(feature = "watch")]
    #[test]
    fn watch_work_waits_while_job_control_waits() {
        // a stop, continue, loss or ending that waits goes to job control before any watch work, which
        // can wait on a stalled mount. `drain` leaves the events in the kernel, and `sync` adds no watch and gives
        // false, so the main loop keeps the sync owed. The flag is set in a child, so no other test sees it.
        let dir = crate::tests::private_dir("watchgate");
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let (ka, kb) = (a.clone(), b.clone());
        let mut kid = fork_kid(move || {
            let Some(mut w) = crate::watch::Watcher::new() else { return 1 };
            if !w.sync([ka.clone()]) || !w.watching(&ka) {
                return 2;
            }
            if std::fs::write(ka.join("f"), "x").is_err() {
                return 3;
            }
            crate::input::SIGNAL.store(libc::SIGTERM, Ordering::SeqCst);
            let held = w.drain();
            if !held.dirs.is_empty() || held.overflow || held.topology {
                return 4;
            }
            if w.sync([ka.clone(), kb.clone()]) || w.watching(&kb) || w.fully_watched() {
                return 5;
            }
            crate::input::SIGNAL.store(0, Ordering::SeqCst);
            if !w.drain().dirs.contains(&ka) {
                return 6;
            }
            if !w.sync([ka.clone(), kb.clone()]) || !w.watching(&kb) {
                return 7;
            }
            0
        })
        .expect("fork");
        let code = kid.exit_code(Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, Some(0), "4: a drain read the events, 5: a sync added a watch, while job control waits");
    }

    /// Runs `check` in a forked child with a new watcher and a folder `a` in a private folder, and gives its code. The
    /// child can set the job flag, and no other test sees it.
    #[cfg(feature = "watch")]
    fn watch_kid(name: &str, check: impl FnOnce(crate::watch::Watcher, std::path::PathBuf) -> i32) -> Option<i32> {
        let dir = crate::tests::private_dir(name);
        let a = dir.join("a");
        std::fs::create_dir(&a).unwrap();
        let mut kid = fork_kid(move || {
            let Some(w) = crate::watch::Watcher::new() else { return 1 };
            check(w, a)
        })
        .expect("fork");
        let code = kid.exit_code(Duration::from_secs(20));
        let _ = std::fs::remove_dir_all(&dir);
        code
    }

    /// A probe for `Watcher::probe` that makes job control come at its first call.
    #[cfg(feature = "watch")]
    fn term_at_first_probe() -> Option<Box<dyn FnMut()>> {
        Some(Box::new(|| crate::input::SIGNAL.store(libc::SIGTERM, Ordering::SeqCst)))
    }

    #[cfg(feature = "watch")]
    #[test]
    fn a_sync_adds_no_watch_when_job_control_comes_after_the_check_of_the_folder() {
        // the check of a folder (`statfs`) and its watch each make a lookup of the path, so job
        // control that comes during the check goes before the watch.
        let code = watch_kid("watchcheck", |mut w, a| {
            w.probe = term_at_first_probe();
            if w.sync([a.clone()]) || w.watching(&a) || w.fully_watched() {
                return 2;
            }
            crate::input::SIGNAL.store(0, Ordering::SeqCst);
            w.probe = None;
            if !w.sync([a.clone()]) || !w.watching(&a) {
                return 3;
            }
            0
        });
        assert_eq!(code, Some(0), "2: the sync added the watch after job control came");
    }

    #[cfg(feature = "watch")]
    #[test]
    fn drop_subtrees_yields_to_job_control_between_chunks() {
        // a large watch-drop batch checks `job_pending()` between 32-path chunks and keeps `roots` intact.
        let code = watch_kid("watchdropchunk", |mut w, a| {
            let mut dirs = Vec::with_capacity(40);
            for i in 0..40 {
                let d = a.join(format!("s{i:02}"));
                if std::fs::create_dir(&d).is_err() {
                    return 2;
                }
                dirs.push(d);
            }
            if !w.sync(dirs.clone()) || !w.fully_watched() {
                return 3;
            }
            w.probe = term_at_first_probe();
            let mut roots = std::collections::HashSet::from([a.clone()]);
            if w.drop_subtrees(&mut roots) || roots.is_empty() {
                return 4;
            }
            let remaining = dirs.iter().filter(|d| w.watching(d)).count();
            if remaining == 0 || remaining == dirs.len() {
                return 5;
            }
            crate::input::SIGNAL.store(0, Ordering::SeqCst);
            w.probe = None;
            if !w.drop_subtrees(&mut roots) || !roots.is_empty() || dirs.iter().any(|d| w.watching(d)) {
                return 6;
            }
            0
        });
        assert_eq!(code, Some(0), "drop_subtrees did not yield and resume cleanly: {code:?}");
    }

    #[cfg(feature = "watch")]
    #[test]
    fn a_drain_stops_between_reads_for_job_control_and_keeps_what_it_read() {
        // a queue that keeps filling cannot hold job control back. The drain stops after the read in
        // which job control came, its hit keeps the events of that read, and the rest wait in the kernel.
        let code = watch_kid("watchdrain", |mut w, a| {
            if !w.sync([a.clone()]) {
                return 2;
            }
            // Each event of a new file is at least 32 bytes, so 400 files need more than one read of 4 KiB.
            for i in 0..400 {
                if std::fs::write(a.join(format!("f{i:03}")), "").is_err() {
                    return 3;
                }
            }
            w.probe = term_at_first_probe();
            let first = w.drain();
            if !first.deferred || !first.dirs.contains(&a) {
                return 4;
            }
            crate::input::SIGNAL.store(0, Ordering::SeqCst);
            w.probe = None;
            let rest = w.drain();
            if rest.deferred || !rest.dirs.contains(&a) {
                return 5;
            }
            0
        });
        assert_eq!(code, Some(0), "4: the drain read on after job control came, 5: no events waited in the kernel");
    }

    #[cfg(feature = "watch")]
    #[test]
    fn a_watch_hit_that_job_control_holds_back_gets_its_work_only_after_job_control() {
        // a hit that the drain already read asks for a sync, and job control comes during that
        // sync. The hit stays held with the sync owed, and no reconciliation runs. The next pass after job control
        // does the work.
        let code = watch_kid("watchheld", |mut w, a| {
            let mut app = crate::app::App::new_at(a, None);
            let root = app.tree.root.clone();
            w.probe = term_at_first_probe();
            let mut held = Some(crate::watch::WatchHit { topology: true, ..Default::default() });
            let (mut resync, before) = (false, Instant::now());
            let mut last_tick = before;
            if crate::watch_pass(&mut w, &mut app, false, &mut held, &mut resync, &mut last_tick).is_some() {
                return 2;
            }
            if held.is_none() || !resync || last_tick != before || w.watching(&root) {
                return 3;
            }
            crate::input::SIGNAL.store(0, Ordering::SeqCst);
            w.probe = None;
            std::thread::sleep(Duration::from_millis(2));
            crate::watch_pass(&mut w, &mut app, false, &mut held, &mut resync, &mut last_tick);
            if held.is_some() || last_tick == before || !w.watching(&root) {
                return 4;
            }
            0
        });
        assert_eq!(
            code,
            Some(0),
            "3: the pass did the work or lost the hit while job control waited, 4: no work after"
        );
    }

    #[cfg(feature = "watch")]
    #[test]
    fn a_pass_does_no_work_after_its_keys_while_job_control_or_a_quit_waits() {
        // a held hit of changed folders only, and a fallback tick that is due. While job control or a
        // quit that a key asked for waits, the pass after the keys refreshes nothing, takes no result and runs no
        // tick, and the hit stays held. The pass after that does the work.
        let code = watch_kid("passgate", |w, a| {
            let mut app = crate::app::App::new_at(a.clone(), None);
            let mut watcher = Some(w);
            let mut held = Some(crate::watch::WatchHit { dirs: vec![a.clone()], ..Default::default() });
            let mut resync = false;
            // Past the fallback tick and the watch safety tick.
            let Some(due) = Instant::now().checked_sub(Duration::from_secs(60)) else { return 1 };
            let mut last_tick = due;
            crate::input::SIGNAL.store(libc::SIGTERM, Ordering::SeqCst);
            crate::reconcile(&mut watcher, &mut app, false, true, &mut held, &mut resync, &mut last_tick);
            if held.is_none() || last_tick != due {
                return 2;
            }
            crate::input::SIGNAL.store(0, Ordering::SeqCst);
            app.quit = true;
            crate::reconcile(&mut watcher, &mut app, false, true, &mut held, &mut resync, &mut last_tick);
            if held.is_none() || last_tick != due {
                return 3;
            }
            app.quit = false;
            crate::reconcile(&mut watcher, &mut app, false, true, &mut held, &mut resync, &mut last_tick);
            if held.is_some() || last_tick == due {
                return 4;
            }
            // job control that comes after the refresh of a rearm began goes before its tick, which
            // stays owed. Job control that comes during the results of background calls goes before the fallback
            // tick.
            let mut pass = |held: &mut Option<crate::watch::WatchHit>, last_tick: &mut Instant, mid: bool| {
                crate::input::MID.store(mid, Ordering::SeqCst);
                crate::reconcile(&mut watcher, &mut app, false, true, held, &mut resync, last_tick);
                crate::input::SIGNAL.store(0, Ordering::SeqCst);
            };
            held = Some(crate::watch::WatchHit { dirs: vec![a.clone()], topology: true, ..Default::default() });
            last_tick = due;
            pass(&mut held, &mut last_tick, true);
            if !held.as_ref().is_some_and(|h| h.tick) || last_tick != due {
                return 5;
            }
            pass(&mut held, &mut last_tick, false);
            if held.is_some() || last_tick == due {
                return 6;
            }
            last_tick = due;
            pass(&mut held, &mut last_tick, true);
            if last_tick != due {
                return 7;
            }
            pass(&mut held, &mut last_tick, false);
            if last_tick == due {
                return 8;
            }
            // a preview that the keys queued waits for job control, and the pass after it starts it.
            app.set_defer_preview(true);
            app.queue_preview();
            crate::input::SIGNAL.store(libc::SIGTERM, Ordering::SeqCst);
            crate::reconcile(&mut watcher, &mut app, false, true, &mut held, &mut resync, &mut last_tick);
            if !app.preview_queued() {
                return 9;
            }
            crate::input::SIGNAL.store(0, Ordering::SeqCst);
            crate::reconcile(&mut watcher, &mut app, false, true, &mut held, &mut resync, &mut last_tick);
            if app.preview_queued() {
                return 10;
            }
            0
        });
        assert_eq!(
            code,
            Some(0),
            "2: work while job control waits, 3: work after a quit, 4: no work after them, 5: a rearm tick after job \
             control in the refresh, 6: no owed tick after it, 7: a tick after job control in the results, 8: no tick \
             after it, 9: a preview before job control, 10: no preview after it"
        );
    }

    #[test]
    fn the_main_wait_keeps_an_escape_sequence_whose_next_byte_it_saw_within_the_escape_wait() {
        // frn holds a lone `Esc`, and the rest of an arrow key comes 5 ms later, within the
        // Escape wait, while the main wait polls. The thread runs only 40 ms after the poll, after that wait. The poll
        // saw the byte before the end of its timer, so it continues the start, and the arrow is one key.
        // Each byte after a string introducer meets the first-byte check (`may_start_reply`) whether dated or not,
        // so a lone Escape demonstrates this rule. The continuation arrives just before the poll while >= 15 ms of
        // the Escape wait remain; runs disrupted by scheduling pauses or missing `SAW_OPEN` retry cleanly after
        // draining any leftover bytes.
        use crate::event::KeyCode;
        use crate::input::InputEvent;
        let (master, tty) = pty(80, 24);
        let (fd, mfd) = (tty.as_raw_fd(), master.as_raw_fd());
        let mut frn = fork_kid(|| {
            // SAFETY: integers only.
            if unsafe { libc::setsid() < 0 || libc::ioctl(fd, libc::TIOCSCTTY, 0) != 0 } {
                return 1;
            }
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 2;
            }
            if enable_raw_mode().is_err() {
                return 3;
            }
            let Ok(mut input) = crate::input::UnixInput::new(64) else { return 4 };
            let send = move |bytes: &[u8]| {
                // SAFETY: live bytes for the call.
                unsafe { libc::write(mfd, bytes.as_ptr().cast(), bytes.len()) == bytes.len() as isize }
            };
            // One wait of the main loop, and the keys that it gave.
            let wait = |input: &mut crate::input::UnixInput, ms| {
                let woke = input.wait(Some(Duration::from_millis(ms)), None, false).is_ok();
                let keys = std::iter::from_fn(|| input.next_event())
                    .filter_map(|ev| match ev {
                        InputEvent::Key(key) => Some(key.code),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                woke.then_some(keys)
            };
            let tries = Instant::now() + Duration::from_secs(5);
            while Instant::now() < tries {
                while !wait(&mut input, 30).unwrap_or_default().is_empty() && Instant::now() < tries {}
                // A read of the main loop gives frn the Escape.
                let start = Instant::now();
                if !send(b"\x1b") {
                    return 5;
                }
                let mut late = false;
                while crate::input::esc_left().is_none() {
                    if input.has_pending().is_err() {
                        return 5;
                    }
                    if crate::input::esc_left().is_some() {
                        break;
                    }
                    if let Some(ev) = input.next_event() {
                        if !matches!(ev, InputEvent::Key(key) if key.code == KeyCode::Esc) {
                            return 7;
                        }
                        late = true;
                        break;
                    }
                    if start.elapsed() > Duration::from_secs(1) {
                        return 5;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                if late {
                    continue;
                }
                crate::input::SAW_OPEN.store(false, Ordering::SeqCst);
                let sent = std::sync::Arc::new(AtomicBool::new(false));
                let mark = std::sync::Arc::clone(&sent);
                *crate::input::BEFORE_POLL.lock().unwrap() = Some(Box::new(move || {
                    if crate::input::esc_left().is_some_and(|left| left > Duration::from_millis(15)) {
                        mark.store(send(b"[A"), Ordering::SeqCst);
                    }
                }));
                crate::input::LATE_WAKE.store(40, Ordering::SeqCst);
                let mut keys = wait(&mut input, 1000).unwrap_or_default();
                let end = Instant::now() + Duration::from_secs(2);
                while keys.is_empty() && Instant::now() < end {
                    keys.extend(wait(&mut input, 100).unwrap_or_default());
                }
                let sent = sent.load(Ordering::SeqCst);
                if sent && crate::input::SAW_OPEN.load(Ordering::SeqCst) {
                    return if keys == [KeyCode::Up] { 0 } else { 10 + keys.len() as i32 };
                }
                if !sent && keys != [KeyCode::Esc] {
                    return 7;
                }
            }
            6
        })
        .expect("fork");
        let code = frn.exit_code(Duration::from_secs(10));
        drop(master);
        let codes = "5: no Escape, 6: no run in 5 s sent the rest and saw it in time, 7: a run that sent nothing gave \
                     other keys than one Escape, 1x: x keys, not one arrow key";
        assert_eq!(code, Some(0), "{codes}");
    }

    #[test]
    fn input_whose_terminal_closed_is_hung_up_with_no_signal() {
        // a terminal that is no controlling terminal gets no SIGHUP when its
        // other side closes, so only the poll for `POLLHUP` shows the close to `hung_up`.
        let mut frn = fork_kid(|| {
            let (master, tty) = pty(80, 24);
            if super::TTY.set(tty.into()).is_err() {
                return 1;
            }
            let Ok(input) = crate::input::UnixInput::new(64) else { return 2 };
            if input.hung_up() {
                return 3;
            }
            drop(master);
            if input.hung_up() { 0 } else { 4 }
        })
        .expect("fork");
        let code = frn.exit_code(Duration::from_secs(10));
        let codes = "1: a terminal was open, 2: no input, 3: hung up before the close, 4: not hung up after the close";
        assert_eq!(code, Some(0), "{codes}");
    }

    #[test]
    fn the_wait_for_the_rest_of_an_escape_start_ends_when_job_control_comes() {
        // the wait ends at once while job control waits, and soon after another thread keeps a
        // loss, which wakes no descriptor of the poll; a wait with no byte ends with the kernel timer.
        // A byte that comes before the end of the timer is within the wait. A byte that is there when the look starts
        // after the end is late. The flag is set in a child, so no other test sees it.
        let mut kid = fork_kid(|| {
            use crate::input::Ready;
            let mut fds = [0; 2];
            // SAFETY: `fds` is writable storage for two descriptors.
            if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                return 2;
            }
            let Ok(timer) = crate::input::esc_timer() else { return 2 };
            let ready = |due| crate::input::key_ready(fds[0], -1, timer.as_raw_fd(), due);
            let (long, soon) = (Duration::from_secs(2), Duration::from_millis(500));
            crate::input::SIGNAL.store(libc::SIGTERM, Ordering::SeqCst);
            let start = Instant::now();
            if ready(start + long) != Ready::Nothing || start.elapsed() > soon {
                return 3;
            }
            crate::input::SIGNAL.store(0, Ordering::SeqCst);
            let other = std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                crate::input::SIGNAL.store(libc::SIGTERM, Ordering::SeqCst);
            });
            let start = Instant::now();
            let seen = ready(start + long);
            let took = start.elapsed();
            if other.join().is_err() || seen != Ready::Nothing || took > soon {
                return 4;
            }
            crate::input::SIGNAL.store(0, Ordering::SeqCst);
            let start = Instant::now();
            if ready(start + Duration::from_millis(30)) != Ready::Over || start.elapsed() < Duration::from_millis(29) {
                return 5;
            }
            // SAFETY: one byte of live storage.
            if unsafe { libc::write(fds[1], b"x".as_ptr().cast(), 1) } != 1 {
                return 6;
            }
            if ready(Instant::now() + long) != Ready::Within {
                return 7;
            }
            if ready(start) != Ready::Late {
                return 8;
            }
            let mut one = [0u8; 1];
            // SAFETY: one byte of live storage.
            if unsafe { libc::read(fds[0], one.as_mut_ptr().cast(), 1) } != 1 || ready(start) != Ready::Over {
                return 9;
            }
            0
        })
        .expect("fork");
        let codes = "3: job control, 4: a loss elsewhere, 5: no byte, 7: within, 8: a late byte, 9: late, no byte";
        assert_eq!(kid.exit_code(Duration::from_secs(20)), Some(0), "{codes}");
    }

    #[test]
    fn the_loop_top_draws_and_syncs_only_when_no_job_control_waits() {
        // while job control waits, the loop top draws no frame and collects no watch paths, and
        // both stay owed. The flag is set in a child, so no other test sees it.
        let mut kid = fork_kid(|| {
            let (mut draw, mut resync) = (true, true);
            crate::input::SIGNAL.store(libc::SIGTERM, Ordering::SeqCst);
            if crate::due(&mut draw) || crate::due(&mut resync) || !draw || !resync {
                return 2;
            }
            crate::input::SIGNAL.store(0, Ordering::SeqCst);
            if !crate::due(&mut draw) || draw {
                return 3;
            }
            0
        })
        .expect("fork");
        assert_eq!(kid.exit_code(Duration::from_secs(10)), Some(0), "2: work while job control waits, 3: none after");
    }

    #[cfg(feature = "watch")]
    #[test]
    fn a_drain_that_job_control_stops_keeps_the_drops_of_replaced_links_for_the_next_drain() {
        // links that frn watches get new targets, and job control comes after the first read.
        // The drain stops there, and its hit asks for a rearm. The links and the folders watched through them keep
        // their watches until the pass after job control, whose drain drops them, also with no new event
        let code = watch_kid("watchlinks", |mut w, a| {
            let Some(base) = a.parent().map(std::path::Path::to_path_buf) else { return 1 };
            let mut want = vec![a.clone()];
            let mut links = Vec::new();
            for i in 0..8 {
                let (old, new) = (base.join(format!("old{i}")), base.join(format!("new{i}")));
                if std::fs::create_dir_all(old.join("s")).is_err() || std::fs::create_dir_all(new.join("s")).is_err() {
                    return 2;
                }
                let link = a.join(format!("k{i}"));
                if std::os::unix::fs::symlink(&old, &link).is_err() {
                    return 3;
                }
                want.extend([link.clone(), link.join("s")]);
                links.push((link, new));
            }
            if !w.sync(want.clone()) || !want.iter().all(|p| w.watching(p)) {
                return 4;
            }
            for (link, new) in &links {
                if std::fs::remove_file(link).is_err() || std::os::unix::fs::symlink(new, link).is_err() {
                    return 5;
                }
            }
            w.probe = term_at_first_probe();
            let hit = w.drain();
            crate::input::SIGNAL.store(0, Ordering::SeqCst);
            let kept = want[1..].iter().all(|p| w.watching(p));
            if !hit.deferred {
                return 6;
            }
            if !kept || !hit.topology || !w.owes() {
                return 7;
            }
            // The pass after job control, with the hit that it held and no new event. The app lists the links, so the
            // pass watches them again, at their new targets: a new entry in `new0/s` comes in the next drain.
            w.probe = None;
            let mut app = crate::app::App::new_at(a.clone(), None);
            if !crate::tests::until(&mut app, |app| !app.tree.busy()) {
                return 9;
            }
            // The app watches only the folders that it lists: open each link and then its child `s`, so the app
            // watches both `k{i}` and `k{i}/s` at the new target.
            for (link, _) in &links {
                for dir in [link.clone(), link.join("s")] {
                    if !crate::tests::until(&mut app, |app| !app.tree.busy()) {
                        return 9;
                    }
                    let Some(idx) = app.tree.row_index(&dir) else { return 9 };
                    app.tree.open(idx);
                }
            }
            if !crate::tests::until(&mut app, |app| want.iter().all(|p| app.watch_dirs().contains(p))) {
                return 9;
            }
            let mut held = Some(crate::watch::WatchHit { deferred: false, ..hit });
            let (mut resync, mut last_tick) = (false, Instant::now());
            crate::watch_pass(&mut w, &mut app, false, &mut held, &mut resync, &mut last_tick);
            let made = std::fs::create_dir(base.join("new0/s/x")).is_ok();
            if w.owes() || !want.iter().all(|p| w.watching(p)) || !made || !w.drain().dirs.contains(&a.join("k0/s")) {
                return 8;
            }
            0
        });
        assert_eq!(code, Some(0), "6: no stop, 7: drops in job control, 8: a link kept its old watch, 9: no listing");
    }

    #[cfg(feature = "watch")]
    #[test]
    fn a_drain_looks_at_each_spelling_of_a_folder_once_and_drops_its_spellings_in_one_pass() {
        // 64 links name one watched folder. New entries in it put each spelling in the hit, with
        // work that grows with the spellings and the names, not with their product. When the links get a new
        // target, the drop of their spellings makes one pass over the spellings of the folder.
        let code = watch_kid("watchalias", |mut w, a| {
            let Some(base) = a.parent().map(std::path::Path::to_path_buf) else { return 1 };
            let links: Vec<_> = (0..64).map(|i| base.join(format!("l{i}"))).collect();
            if links.iter().any(|link| std::os::unix::fs::symlink(&a, link).is_err()) {
                return 2;
            }
            let want: Vec<_> = [base.clone(), a.clone()].into_iter().chain(links.iter().cloned()).collect();
            if !w.sync(want.clone()) || !want.iter().all(|p| w.watching(p)) {
                return 3;
            }
            for i in 0..32 {
                if std::fs::write(a.join(format!("f{i}")), "").is_err() {
                    return 4;
                }
            }
            // The product of the spellings and the events is more than 2,000 steps.
            let bound = 4 * want.len() + 64;
            w.work = 0;
            let hit = w.drain();
            if hit.deferred || !links.iter().chain([&a]).all(|p| hit.dirs.contains(p)) {
                return 5;
            }
            if w.work > bound {
                return 6;
            }
            let other = base.join("other");
            if std::fs::create_dir(&other).is_err() {
                return 7;
            }
            for link in &links {
                if std::fs::remove_file(link).is_err() || std::os::unix::fs::symlink(&other, link).is_err() {
                    return 7;
                }
            }
            w.work = 0;
            let hit = w.drain();
            let gone = links.iter().all(|link| !w.watching(link) && hit.dirs.contains(link));
            if hit.deferred || !gone || !w.watching(&a) || !hit.topology {
                return 8;
            }
            if w.work > bound {
                return 9;
            }
            0
        });
        assert_eq!(code, Some(0), "5: a spelling missed, 6: entry work, 8: a link kept its watch, 9: drop work");
    }

    #[cfg(feature = "watch")]
    #[test]
    fn a_drain_reads_at_most_a_set_count_of_chunks_in_one_pass() {
        // a queue that keeps filling cannot hold the main loop in one drain. After `DRAIN_READS`
        // reads the rest waits in the kernel for the next pass, and the folder is in the hit.
        let code = watch_kid("watchcap", |mut w, a| {
            if !w.sync([a.clone()]) {
                return 1;
            }
            for i in 0..3000 {
                if std::fs::write(a.join(format!("f{i:05}")), "").is_err() {
                    return 2;
                }
            }
            let reads = std::rc::Rc::new(std::cell::Cell::new(0));
            let count = reads.clone();
            w.probe = Some(Box::new(move || count.set(count.get() + 1)));
            let hit = w.drain();
            if hit.deferred || !hit.dirs.contains(&a) {
                return 3;
            }
            if reads.get() != crate::watch::DRAIN_READS {
                return 4;
            }
            let mut p = libc::pollfd { fd: w.fd().unwrap_or(-1), events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd.
            if unsafe { libc::poll(&raw mut p, 1, 0) } != 1 {
                return 5;
            }
            0
        });
        assert_eq!(code, Some(0), "4: the count of reads, 5: no event waits for the next pass");
    }

    #[test]
    fn each_new_start_of_an_escape_sequence_in_a_continuation_waits_for_its_rest_until_its_own_deadline() {
        // an arrow key after a key comes in three reads, and the second read ends with the start of
        // another arrow key. frn waits for each rest, so it reads x, Up, y and Down. A rest that comes after the
        // Escape wait is late: the start is an Escape and the rest are keys of their own.
        use crate::event::KeyCode;
        use crate::input::InputEvent;
        let (master, tty) = pty(80, 24);
        let fd = tty.as_raw_fd();
        let mut frn = fork_kid(|| {
            // SAFETY: integers only.
            if unsafe { libc::setsid() < 0 || libc::ioctl(fd, libc::TIOCSCTTY, 0) != 0 } {
                return 1;
            }
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 2;
            }
            if enable_raw_mode().is_err() {
                return 3;
            }
            let Ok(mut input) = crate::input::UnixInput::new(64) else { return 4 };
            let mut got = Vec::new();
            let end = Instant::now() + Duration::from_secs(5);
            // The loop of a batch, with a key that takes 100 ms.
            while got.len() < 8 && Instant::now() < end {
                if !matches!(input.has_pending(), Ok(true)) {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                let Some(ev) = input.next_event() else { continue };
                if let InputEvent::Key(key) = ev {
                    got.push(key.code);
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            let want = [
                KeyCode::Char('x'),
                KeyCode::Up,
                KeyCode::Char('y'),
                KeyCode::Down,
                KeyCode::Char('q'),
                KeyCode::Esc,
                KeyCode::Char('['),
                KeyCode::Char('C'),
            ];
            if got == want { 0 } else { 10 + got.len() as i32 }
        })
        .expect("fork");
        std::thread::sleep(Duration::from_millis(300));
        (&master).write_all(b"x\x1b").unwrap();
        std::thread::sleep(Duration::from_millis(5));
        (&master).write_all(b"[Ay\x1b").unwrap();
        std::thread::sleep(Duration::from_millis(5));
        (&master).write_all(b"[B").unwrap();
        std::thread::sleep(Duration::from_millis(700));
        (&master).write_all(b"q\x1b").unwrap();
        std::thread::sleep(Duration::from_millis(60));
        (&master).write_all(b"[C").unwrap();
        let code = frn.exit_code(Duration::from_secs(10));
        drop(master);
        assert_eq!(code, Some(0));
    }

    /// Runs `check` with the input of frn in a forked session leader with the PTY `tty` as its controlling terminal
    /// in raw mode, and gives its code.
    fn input_kid(tty: &File, check: impl FnOnce(crate::input::UnixInput) -> i32) -> Kid {
        let fd = tty.as_raw_fd();
        fork_kid(|| {
            // SAFETY: integers only.
            if unsafe { libc::setsid() < 0 || libc::ioctl(fd, libc::TIOCSCTTY, 0) != 0 } {
                return 1;
            }
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 2;
            }
            if enable_raw_mode().is_err() {
                return 3;
            }
            let Ok(input) = crate::input::UnixInput::new(64) else { return 4 };
            check(input)
        })
        .expect("fork")
    }

    #[test]
    fn ten_continuations_that_each_end_with_a_new_start_all_get_their_rest() {
        // ten continuations each end with the start of another arrow key, 5 ms apart, and the keys
        // take 100 ms each. frn reads one byte past each start before the keys run, and the rest waits in the kernel
        // for the next read with the start that comes with it: x, then Up and y ten times, then Down.
        use crate::event::KeyCode;
        use crate::input::InputEvent;
        let (master, tty) = pty(80, 24);
        let mut frn = input_kid(&tty, |mut input| {
            let mut got = Vec::new();
            let end = Instant::now() + Duration::from_secs(8);
            while got.len() < 22 && Instant::now() < end {
                if !matches!(input.has_pending(), Ok(true)) {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                let Some(ev) = input.next_event() else { continue };
                if let InputEvent::Key(key) = ev {
                    got.push(key.code);
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            let mut want = vec![KeyCode::Char('x')];
            for _ in 0..10 {
                want.extend([KeyCode::Up, KeyCode::Char('y')]);
            }
            want.push(KeyCode::Down);
            if got == want { 0 } else { 10 + got.len() as i32 }
        });
        std::thread::sleep(Duration::from_millis(300));
        (&master).write_all(b"x\x1b").unwrap();
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(5));
            (&master).write_all(b"[Ay\x1b").unwrap();
        }
        std::thread::sleep(Duration::from_millis(5));
        (&master).write_all(b"[B").unwrap();
        let code = frn.exit_code(Duration::from_secs(15));
        drop(master);
        assert_eq!(code, Some(0), "10 + the count of keys: a rest came after its keys ran");
    }

    #[test]
    fn a_key_before_an_escape_start_comes_within_one_escape_wait_while_a_terminal_keeps_sending() {
        // a terminal sends the rest of an arrow key and a new start every 10 ms for 1 s, so a start is
        // open at nearly every read. frn reads one byte past the start that it holds, so the key before it comes
        // within one Escape wait, and not after the stream. The scripted tests in `input.rs` check the decode.
        use crate::event::KeyCode;
        use crate::input::InputEvent;
        let (master, tty) = pty(80, 24);
        let mut frn = input_kid(&tty, |mut input| {
            let end = Instant::now() + Duration::from_secs(5);
            loop {
                let start = Instant::now();
                match input.has_pending() {
                    Ok(true) => {
                        let took = start.elapsed();
                        let x = matches!(input.next_event(), Some(InputEvent::Key(k)) if k.code == KeyCode::Char('x'));
                        return if !x {
                            6
                        } else if took < Duration::from_millis(200) {
                            0
                        } else {
                            7
                        };
                    }
                    Ok(false) if start < end => std::thread::sleep(Duration::from_millis(1)),
                    _ => return 5,
                }
            }
        });
        std::thread::sleep(Duration::from_millis(300));
        (&master).write_all(b"x\x1b").unwrap();
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(10));
            (&master).write_all(b"[Ay\x1b").unwrap();
        }
        let code = frn.exit_code(Duration::from_secs(10));
        drop(master);
        assert_eq!(code, Some(0), "6: the first key was not x, 7: the key waited for the stream");
    }

    #[test]
    fn a_loss_of_the_terminal_that_the_read_of_keys_sees_wakes_the_wait_with_no_key() {
        // another group takes the terminal just before the read of keys. Linux refuses the read,
        // which gives no bytes, as no key does. The wait then gives a wake for job control at once, with no key,
        // signal or deadline after it. A second wait, with frn still in the background, gives that wake too.
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            // SAFETY: getpgrp takes no argument.
            let shell = unsafe { libc::getpgrp() };
            let frn = move || {
                let Ok(mut input) = crate::input::UnixInput::new(64) else { return 4 };
                GIVE_AWAY.store(shell, Ordering::SeqCst);
                for code in [6, 7] {
                    match input.wait(None, None, false) {
                        Ok(w) if !w.input && !w.watch && !w.term && !w.writable && background() => {}
                        _ => return code,
                    }
                }
                0
            };
            let Some(mut frn) = job(fd, true, frn) else { return 5 };
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 20 + c,
                None => 29,
            }
        });
        assert_eq!(code, Some(0));
    }

    #[test]
    fn a_loss_that_the_action_keeps_after_the_last_look_wakes_the_wait() {
        // the action of SIGTTIN and SIGTTOU can run on another thread, or between the last look of the
        // wait and its poll. It wakes the poll through the wake eventfd, with no key and no timer, and it keeps errno.
        // Job control then sets raw mode again and repaints all.
        let (_master, tty) = pty(80, 24);
        let fd = tty.as_raw_fd();
        let mut frn = input_kid(&tty, move |mut input| {
            let late = std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                // SAFETY: the errno of this thread.
                unsafe { *libc::__errno_location() = libc::E2BIG };
                crate::input::refuse();
                // SAFETY: as above.
                unsafe { *libc::__errno_location() == libc::E2BIG }
            });
            let woke = input.wait(None, None, false).is_ok() && crate::input::job_pending();
            if !late.join().unwrap_or(false) {
                return 5;
            }
            if !woke {
                return 6;
            }
            // The job that had the terminal can leave it canonical.
            if !set_lflag(fd, libc::ICANON, true) {
                return 7;
            }
            let stop = || crate::input::stop_here().map(drop);
            match crate::job_control(background(), || Ok(()), stop, enable_raw_mode) {
                Ok(Some((true, None))) if !lflag(fd, libc::ICANON) => 0,
                Ok(Some((true, None))) => 8,
                _ => 9,
            }
        });
        let code = frn.exit_code(Duration::from_secs(10));
        assert_eq!(code, Some(0), "None: no wake, 5: errno changed, 6: no loss, 8: no raw mode, 9: no repaint");
    }

    #[test]
    fn a_frame_waits_at_most_until_its_deadline_or_a_due_escape() {
        let ms = Duration::from_millis;
        assert_eq!(frame_wait(None, None), STEP);
        assert_eq!(frame_wait(Some(Duration::from_secs(5)), None), STEP);
        assert_eq!(frame_wait(None, Some(ms(25))), ms(25));
        assert_eq!(frame_wait(Some(ms(10)), Some(ms(25))), ms(10));
    }

    #[test]
    fn a_continue_that_a_read_took_and_a_due_escape_end_the_wait_of_a_frame() {
        // the wait of a frame for a full PTY uses the state of the main loop. A SIGCONT that a read
        // of the signalfd already took ends it, and so does an Escape that the parser holds, once it is due, with no
        // new byte on the terminal. Each case runs in a forked child, as that state is shared by the whole process.
        let (master, tty) = pty(80, 24);
        nonblocking(&tty);
        let fd = tty.as_raw_fd();
        let big = vec![b'x'; 1 << 20];
        let waits = |stop: &dyn Fn() -> bool, input: bool| {
            let start = Instant::now();
            let got = write_all(fd, &big, Some(start + Duration::from_secs(3)), stop, input);
            let cut = matches!(got, Err(e) if e.kind() == io::ErrorKind::Interrupted);
            if cut && start.elapsed() < Duration::from_secs(2) { 0 } else { 1 }
        };
        let mut cont = fork_kid(|| {
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() {
                return 3;
            }
            crate::input::SIGNAL.store(0, Ordering::SeqCst);
            let _ = crate::input::take_cont();
            let (start, sent, early) = (Instant::now(), std::cell::Cell::new(false), std::cell::Cell::new(false));
            // Partial writes take no time, so 50 ms is after the PTY is full and the write waits for it. Then a
            // SIGCONT comes, and a read of the signalfd takes it, as a read of keys does, so the kernel holds none.
            let stop = || {
                if !sent.get() && start.elapsed() >= Duration::from_millis(50) {
                    // SAFETY: raise sends to this thread only, which blocks the signal for the signalfd.
                    unsafe { libc::raise(libc::SIGCONT) };
                    crate::input::read_signals();
                    sent.set(true);
                }
                let cut = crate::input::interrupting();
                early.set(early.get() || (cut && !sent.get()));
                cut
            };
            if crate::input::stop_pending() {
                return 4;
            }
            let code = waits(&stop, false);
            if early.get() { 2 } else { code }
        })
        .expect("fork");
        assert_eq!(cont.exit_code(Duration::from_secs(10)), Some(0), "a SIGCONT that a read took");
        let mut esc = fork_kid(|| {
            crate::input::set_queued(false);
            let mut parser = crate::input::VtParser::new(64);
            parser.feed(b"\x1b", Instant::now());
            crate::input::publish(&parser);
            if crate::input::queued() {
                return 2;
            }
            waits(&|| false, true)
        })
        .expect("fork");
        assert_eq!(esc.exit_code(Duration::from_secs(10)), Some(0), "an Escape that is due");
        drop(master);
    }

    #[test]
    fn a_terminal_lost_just_after_a_set_makes_frn_check_the_owner_again() {
        // Linux checks the owner, then applies the set, and a job can take the terminal between the
        // two. After the raw-mode set frn waits for the foreground again. After the put-back it gives an error and
        // keeps the attributes to put back, which a later call puts back.
        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let step = Duration::from_secs(5);
            // SAFETY: getpgrp takes no argument.
            let shell = unsafe { libc::getpgrp() };
            let frn = move || {
                let raw = || get_attrs(fd).is_ok_and(|a| (a.c_lflag & libc::ICANON) == 0);
                GIVE_AFTER.store(shell, Ordering::SeqCst);
                if enable_raw_mode().is_err() || !raw() {
                    return 4;
                }
                // The failed put-back keeps the record of the attributes, and the retry takes it.
                let kept = || ORIGINAL.lock().is_ok_and(|original| original.is_some());
                GIVE_AFTER.store(shell, Ordering::SeqCst);
                if disable_raw_mode().is_ok() || raw() || !kept() {
                    return 6;
                }
                if wait_foreground(fd).is_err() {
                    return 7;
                }
                if disable_raw_mode().is_err() || raw() || kept() {
                    return 8;
                }
                0
            };
            let Some(mut frn) = job(fd, true, frn) else { return 5 };
            for (stop, give) in [(10, 11), (12, 13)] {
                if !stopped_by(frn.next(step), libc::SIGTTOU) {
                    return stop;
                }
                // SAFETY: tcsetpgrp takes integers only.
                if unsafe { libc::tcsetpgrp(fd, frn.pid) } != 0 || !frn.signal(libc::SIGCONT) {
                    return give;
                }
            }
            match frn.exit_code(step) {
                Some(0) => 0,
                Some(c) => 20 + c,
                None => 29,
            }
        });
        drop(master);
        assert_eq!(code, Some(0));
    }

    #[cfg(feature = "extras")]
    #[test]
    fn a_resize_in_an_input_batch_goes_before_a_click_that_came_after_it() {
        // the main loop took a key, and in the same batch the terminal resizes and sends a click. The
        // resize comes first, so the click hits the new layout. The child is frn, in the foreground of its session.
        use crate::input::InputEvent;
        let (master, tty) = pty(80, 24);
        let fd = tty.as_raw_fd();
        let mut ends = [0; 2];
        // SAFETY: `ends` is writable storage for two descriptors.
        assert_eq!(unsafe { libc::pipe(ends.as_mut_ptr()) }, 0);
        let [took, tell] = ends;
        let mut frn = fork_kid(|| {
            // SAFETY: integers only.
            if unsafe { libc::setsid() < 0 || libc::ioctl(fd, libc::TIOCSCTTY, 0) != 0 } {
                return 1;
            }
            if crate::input::block_signals().is_err() || crate::input::catch_signals().is_err() || open().is_err() {
                return 2;
            }
            // Raw mode, as frn sets it, so one key is readable at once.
            if enable_raw_mode().is_err() {
                return 4;
            }
            let Ok(mut input) = crate::input::UnixInput::new(64) else { return 3 };
            let (mut got, end) = (Vec::new(), Instant::now() + Duration::from_secs(5));
            // The loop of a batch: `has_pending` and `next_event`, with no wait.
            while got.len() < 3 && Instant::now() < end {
                if !matches!(input.has_pending(), Ok(true)) {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                let Some(ev) = input.next_event() else { continue };
                got.push(match ev {
                    InputEvent::Key(_) => 'k',
                    InputEvent::Resize => 'r',
                    InputEvent::Mouse(_) => 'm',
                    _ => '?',
                });
                if got.len() == 1 {
                    // SAFETY: one byte from a live static.
                    unsafe { libc::write(tell, b"k".as_ptr().cast(), 1) };
                }
            }
            if got == ['k', 'r', 'm'] { 0 } else { 10 + got.len() as i32 }
        })
        .expect("fork");
        (&master).write_all(b"a").unwrap();
        let mut p = libc::pollfd { fd: took, events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid `pollfd`.
        assert_eq!(unsafe { libc::poll(&raw mut p, 1, 5000) }, 1, "frn did not take the key");
        // Linux sends SIGWINCH to the foreground group before the click bytes go in.
        set_size(&master, 100, 30);
        (&master).write_all(b"\x1b[<0;10;5M").unwrap();
        let code = frn.exit_code(Duration::from_secs(10));
        // SAFETY: both ends are open and owned only here.
        unsafe {
            libc::close(took);
            libc::close(tell);
        }
        drop(master);
        assert_eq!(code, Some(0));
    }

    #[test]
    fn a_write_to_a_terminal_that_stopped_reading_ends_at_its_deadline_or_its_stop() {
        // The fixture runs in a child with a deadline that this parent enforces: a writer that hangs in any way is
        // killed and fails the test, and does not hang the run.
        let code = fork_kid(write_fixture).and_then(|mut kid| kid.exit_code(Duration::from_secs(20)));
        assert_eq!(code, Some(0), "99: a check of the fixture failed, None: it did not end within 20 s");
    }

    fn write_fixture() -> i32 {
        // the master side never reads, so the PTY fills and the write waits.
        let (master, tty) = pty(80, 24);
        nonblocking(&tty);
        let big = vec![b'x'; 1 << 20];
        let start = Instant::now();
        let end = Some(start + Duration::from_millis(200));
        let err = write_all(tty.as_raw_fd(), &big, end, &|| false, false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
        let start = Instant::now();
        // Here and in the cut write below, a deadline ends a write that ignores the stop, so it fails, not hangs.
        let err = write_all(tty.as_raw_fd(), &big, Some(start + Duration::from_secs(2)), &|| true, false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(start.elapsed() < Duration::from_secs(1), "a pending stop ends the wait");
        // a frame that waits for a full terminal gives way to a key, so Ctrl-Q is not held.
        // Raw mode, as frn sets it: one key is readable at once, and the PTY does not echo it.
        let mut raw = get_attrs(tty.as_raw_fd()).unwrap();
        // SAFETY: `raw` is an initialised termios owned by this frame; cfmakeraw only edits it in place.
        unsafe { libc::cfmakeraw(&raw mut raw) };
        set_attrs(tty.as_raw_fd(), &raw).unwrap();
        (&master).write_all(b"\x11").unwrap();
        let start = Instant::now();
        // A deadline, so a wait that does not give way fails with TimedOut and does not hang the run.
        let err = write_all(tty.as_raw_fd(), &big, Some(start + Duration::from_secs(2)), &|| false, true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(start.elapsed() < Duration::from_secs(1), "a key ends the wait of a frame");
        let mut key = [0; 4];
        assert_eq!((&tty).read(&mut key).unwrap(), 1);
        // a key that the parser already holds ends the wait too, with no new byte on the terminal. In a
        // forked child, as the flag is shared by the whole process.
        let kid = fork_kid(|| {
            crate::input::set_queued(true);
            let start = Instant::now();
            let got = write_all(tty.as_raw_fd(), &big, Some(start + Duration::from_secs(2)), &|| false, true);
            let ok = matches!(got, Err(e) if e.kind() == io::ErrorKind::Interrupted)
                && start.elapsed() < Duration::from_secs(1);
            i32::from(!ok)
        });
        assert_eq!(kid.and_then(|mut kid| kid.exit_code(Duration::from_secs(5))), Some(0), "a held key ends the wait");

        // From here to its end the fixture changes CUT, OUT and CLOSED. It runs in a child of its own and forks no
        // more, so the changes do not reach the tests in the parent.
        // A cut write leaves CUT set, so the next write starts with CAN, which ends a cut escape sequence.
        CUT.store(false, Ordering::SeqCst);
        let err = write_to(tty.as_raw_fd(), &big, Some(Instant::now() + Duration::from_secs(2)), &|| true, false);
        assert!(err.is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
        assert!(CUT.load(Ordering::SeqCst));
        nonblocking(&master);
        let mut drain = vec![0; 1 << 16];
        while (&master).read(&mut drain).is_ok_and(|n| n > 0) {}
        write_to(tty.as_raw_fd(), b"ok", None, &|| false, false).unwrap();
        assert!(!CUT.load(Ordering::SeqCst));
        // CAN and the bytes are two writes, so the PTY can give them in two reads.
        let (mut got, end) = (Vec::new(), Instant::now() + Duration::from_secs(2));
        while got.len() < 3 && Instant::now() < end {
            match (&master).read(&mut drain) {
                Ok(n) => got.extend_from_slice(&drain[..n]),
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        assert_eq!(got, b"\x18ok");

        // a screen writer that waits for the lock while the panic hook cleans up writes nothing after the
        // cleanup, and no screen writer comes after `close`. One test, as CUT, OUT and CLOSED are shared.
        let fd = tty.as_raw_fd();
        let mut hook = take(fd, Some(Instant::now() + Duration::from_secs(1)), || false, false, false, false).unwrap();
        let late = std::thread::spawn(move || {
            take(fd, None, || false, true, false, false).and_then(|mut out| out.write(b"late"))
        });
        std::thread::sleep(Duration::from_millis(50));
        close();
        hook.write(b"hide").unwrap();
        drop(hook);
        assert!(late.join().unwrap().is_err(), "the screen write after the cleanup is refused");
        assert!(take(fd, None, || false, true, false, false).is_err());
        assert!(take(fd, Some(Instant::now() + Duration::from_secs(1)), || false, false, false, false).is_ok());
        CLOSED.store(false, Ordering::SeqCst);
        let n = (&master).read(&mut drain).unwrap();
        assert_eq!(&drain[..n], b"hide");
        0
    }

    #[test]
    fn env_dim_bounds() {
        let dim = |s: &str| env_dim(OsStr::new(s));
        assert_eq!(dim("1"), Some(1));
        assert_eq!(dim("0080"), Some(80));
        assert_eq!(dim("4096"), Some(4096));
        for bad in ["", "0", "0000", "4097", "9999", "10000", "00080", "+80", "-80", " 80", "80 ", "8x", "８０"] {
            assert_eq!(dim(bad), None, "{bad:?}");
        }
        assert_eq!(env_dim(OsStr::from_bytes(b"8\xff")), None);
    }

    #[test]
    fn env_size_requires_pair_and_caps_cells() {
        let s = |c: &str, l: &str| env_size(Some(OsStr::new(c)), Some(OsStr::new(l)));
        assert_eq!(s("80", "24"), Some((80, 24)));
        assert_eq!(s("512", "512"), Some((512, 512)));
        assert_eq!(s("4096", "64"), Some((4096, 64)));
        assert_eq!(s("4096", "65"), None);
        assert_eq!(s("4096", "4096"), None);
        assert_eq!(s("80", "0"), None);
        assert_eq!(env_size(Some(OsStr::new("80")), None), None);
        assert_eq!(env_size(None, Some(OsStr::new("24"))), None);
        assert_eq!(env_size(None, None), None);
    }

    #[test]
    fn pty_4095_boundary_paste_injection_drops_all_keys() {
        // Live-PTY regression: a single contiguous 4111-byte write where forged `ESC[201~` ends
        // at byte 4095 (Linux N_TTY per-read boundary), followed immediately by `\x1b[Cpwned\r\x1b[201~`.
        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let frn = move || {
                if enable_raw_mode().is_err() {
                    return 4;
                }
                let Ok(mut input) = crate::input::UnixInput::new(crate::preview::MAX_BYTES as usize) else {
                    return 5;
                };
                let mut got_paste = false;
                let mut got_ignored = 0usize;
                let mut got_q = false;
                let deadline = Instant::now() + Duration::from_secs(5);
                while !got_q && Instant::now() < deadline {
                    let Ok(wake) = input.wait(Some(Duration::from_millis(50)), None, false) else { return 6 };
                    if wake.term {
                        break;
                    }
                    if !wake.input {
                        continue;
                    }
                    loop {
                        let Some(ev) = input.next_event() else {
                            if !input.has_pending().unwrap_or(false) {
                                break;
                            }
                            continue;
                        };
                        match ev {
                            crate::input::InputEvent::Paste(s) if s.len() == 4083 && s.bytes().all(|b| b == b'A') => {
                                got_paste = true;
                            }
                            crate::input::InputEvent::PasteKeysIgnored(n) => {
                                got_ignored += n;
                            }
                            crate::input::InputEvent::Key(k)
                                if got_paste && got_ignored >= 7 && k.code == crate::event::KeyCode::Char('q') =>
                            {
                                got_q = true;
                            }
                            crate::input::InputEvent::Key(_) => {
                                // Any injected key (`Right`, `p`, `w`, `n`, `e`, `d`, `Enter`) is a bypass failure!
                                let _ = disable_raw_mode();
                                return 9;
                            }
                            _ => {}
                        }
                    }
                }
                if disable_raw_mode().is_err() {
                    return 10;
                }
                if !got_paste {
                    return 11;
                }
                if got_ignored < 7 {
                    return 12;
                }
                if !got_q {
                    return 13;
                }
                0
            };
            let Some(mut frn) = job(fd, true, frn) else { return 20 };
            let end = Instant::now() + Duration::from_secs(5);
            while get_attrs(fd).is_ok_and(|a| (a.c_lflag & libc::ICANON) != 0) {
                if Instant::now() > end {
                    return 21;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            // Exact 4095-byte N_TTY line-discipline boundary payload in one contiguous write.
            let mut payload = Vec::with_capacity(4111);
            payload.extend_from_slice(b"\x1b[200~");
            payload.extend(std::iter::repeat_n(b'A', 4083));
            payload.extend_from_slice(b"\x1b[201~");
            assert_eq!(payload.len(), 4095);
            payload.extend_from_slice(b"\x1b[Cpwned\r\x1b[201~");
            if (&master).write_all(&payload).is_err() {
                return 22;
            }
            // Wait past 60 ms quiet grace, then send a genuine later keypress `q` to verify taint cleared cleanly.
            std::thread::sleep(Duration::from_millis(120));
            if (&master).write_all(b"q").is_err() {
                return 23;
            }
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 40 + c,
                None => 29,
            }
        });
        drop(master);
        assert_eq!(code, Some(0), "4095-byte PTY boundary paste injection check failed (code={code:?})");
    }

    #[test]
    fn a_cut_between_keyboard_requests_still_owes_the_kitty_pop() {
        let (_master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(10), |fd| {
            // SAFETY: getpgrp takes no argument.
            let shell = unsafe { libc::getpgrp() };
            let Some(mut child) = job(fd, true, || {
                // With TOSTOP off the third write (Kitty) succeeds after the handoff. The next write stops.
                GIVE_SKIP.store(2, Ordering::SeqCst);
                GIVE_AWAY.store(shell, Ordering::SeqCst);
                if crate::term::show().is_ok() {
                    return 4;
                }
                // SAFETY: getpgrp takes no argument.
                hand_back(fd, unsafe { libc::getpgrp() });
                let owed = || cleanup(Instant::now() + Duration::from_secs(1)).unwrap().modes.kitty_kbd;
                if !owed() || crate::term::leave().is_err() || owed() {
                    return 5;
                }
                0
            }) else {
                return 6;
            };
            child.exit_code(Duration::from_secs(5)).unwrap_or(7)
        });
        assert_eq!(code, Some(0));
    }

    #[test]
    fn pty_kitty_kbd_balanced_across_sigcont_and_sigtstp() {
        // Real PTY verification using LiveBackend + UnixInput + job_control:
        // (a) `SIGCONT` while already running + clean `Ctrl-Q` emits exactly 1 push (`\x1b[>3u`) and 1 pop (`\x1b[<u`).
        // (b) `SIGTSTP` -> `SIGCONT` -> clean `Ctrl-Q` emits exactly 2 pushes and 2 pops.
        let count_seq = |buf: &[u8], pat: &[u8]| buf.windows(pat.len()).filter(|w| *w == pat).count();

        for (with_stop, want_pairs) in [(false, 1usize), (true, 2usize)] {
            let (master, tty) = pty(80, 24);
            nonblocking(&master);
            let code = in_session(&tty, Duration::from_secs(20), |fd| {
                let frn = move || {
                    if enable_raw_mode().is_err() {
                        return 4;
                    }
                    let mut terminal = crate::term::LiveBackend::new(80, 24);
                    let Ok(mut input) = crate::input::UnixInput::new(crate::preview::MAX_BYTES as usize) else {
                        let _ = crate::term::leave();
                        return 5;
                    };
                    let mut draw = true;
                    let mut quit = false;
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while !quit && !input.terminated() && Instant::now() < deadline {
                        if draw && !crate::input::job_pending() {
                            if terminal.render(|_| {}).is_err()
                                || terminal.flush_meta(None, std::path::Path::new("/")).is_err()
                            {
                                let _ = crate::term::leave();
                                return 6;
                            }
                            draw = false;
                        }
                        let Ok(wake) = input.wait(Some(Duration::from_millis(50)), None, false) else {
                            let _ = crate::term::leave();
                            return 7;
                        };
                        if wake.term {
                            break;
                        }
                        let stop = || crate::input::stop_here().map(drop);
                        match crate::job_control(background(), crate::term::leave, stop, || terminal.resume()) {
                            Ok(Some((took, _))) => draw |= took,
                            Ok(None) => break,
                            Err(_) => {
                                let _ = crate::term::leave();
                                return 8;
                            }
                        }
                        if wake.input {
                            while let Some(ev) = input.next_event() {
                                if let crate::input::InputEvent::Key(k) = ev
                                    && k.code == crate::event::KeyCode::Char('q')
                                    && k.modifiers.contains(crate::event::KeyModifiers::CONTROL)
                                {
                                    quit = true;
                                }
                            }
                        }
                    }
                    if crate::term::leave().is_err() {
                        return 9;
                    }
                    if !quit { 10 } else { 0 }
                };
                let Some(mut frn) = job(fd, true, frn) else { return 20 };
                let step = Duration::from_secs(5);
                let (mut out, mut buf) = (Vec::new(), [0u8; 2048]);
                let mut read_some = |out: &mut Vec<u8>| match (&master).read(&mut buf) {
                    Ok(n) if n > 0 => {
                        out.extend_from_slice(&buf[..n]);
                        true
                    }
                    _ => {
                        std::thread::sleep(Duration::from_millis(5));
                        false
                    }
                };
                let end = Instant::now() + step;
                while count_seq(&out, crate::term::KEYS_PUSH) < 1 {
                    if Instant::now() > end {
                        return 21;
                    }
                    read_some(&mut out);
                }
                if with_stop {
                    if !frn.signal(libc::SIGTSTP) {
                        return 22;
                    }
                    if !stopped_by(frn.next(step), libc::SIGTSTP) {
                        return 23;
                    }
                    // Drain stop cleanup bytes so first pop is observed before resume.
                    let end = Instant::now() + step;
                    while count_seq(&out, crate::term::KEYS_POP) < 1 {
                        if Instant::now() > end {
                            return 24;
                        }
                        read_some(&mut out);
                    }
                    if !frn.signal(libc::SIGCONT) {
                        return 25;
                    }
                    let end = Instant::now() + step;
                    while count_seq(&out, crate::term::KEYS_PUSH) < 2 {
                        if Instant::now() > end {
                            return 26;
                        }
                        read_some(&mut out);
                    }
                } else {
                    // Send SIGCONT while already running (no stop!): resume() triggers show(), which MUST emit
                    // a second SHOW_DEC (`\x1b[?1049h`) WITHOUT pushing `\x1b[>3u` a second time!
                    let dec_before = count_seq(&out, b"\x1b[?1049h");
                    if !frn.signal(libc::SIGCONT) {
                        return 27;
                    }
                    let end = Instant::now() + step;
                    while count_seq(&out, b"\x1b[?1049h") <= dec_before {
                        if Instant::now() > end {
                            return 27;
                        }
                        read_some(&mut out);
                    }
                }
                // Clean Ctrl-Q quit (works identically under Kitty CSI u or legacy 0x11).
                if (&master).write_all(b"\x11").is_err() {
                    return 28;
                }
                if frn.exit_code(step) != Some(0) {
                    return 29;
                }
                let drain_end = Instant::now() + Duration::from_millis(500);
                while Instant::now() < drain_end {
                    if !read_some(&mut out) && count_seq(&out, crate::term::KEYS_POP) >= want_pairs {
                        break;
                    }
                }
                let pushes = count_seq(&out, crate::term::KEYS_PUSH);
                let pops = count_seq(&out, crate::term::KEYS_POP);
                if pushes != want_pairs {
                    return 60 + pushes as i32;
                }
                if pops != want_pairs {
                    return 80 + pops as i32;
                }
                0
            });
            drop(master);
            assert_eq!(
                code,
                Some(0),
                "Kitty kbd push/pop balance failed (with_stop={with_stop}, want_pairs={want_pairs}, code={code:?})"
            );
        }
    }

    #[test]
    fn pty_64_chunk_yield_preserves_quiet_grace_and_resets_csiskip() {
        // 1. Ceiling ms conversion never rounds positive remaining grace down to 0 ms.
        let now = Instant::now();
        assert_eq!(crate::input::poll_ms_ceil(None, now), 0);
        assert_eq!(crate::input::poll_ms_ceil(Some(now), now), 0);
        assert_eq!(crate::input::poll_ms_ceil(Some(now + Duration::from_nanos(1)), now), 1);
        assert_eq!(crate::input::poll_ms_ceil(Some(now + Duration::from_nanos(999_999)), now), 1);
        assert_eq!(crate::input::poll_ms_ceil(Some(now + Duration::from_millis(1)), now), 1);
        assert_eq!(crate::input::poll_ms_ceil(Some(now + Duration::from_micros(4_900)), now), 5);
        assert_eq!(crate::input::poll_ms_ceil(Some(now + Duration::from_millis(5)), now), 5);

        // 2. `discard_pending_esc` resets `State::CsiSkip` so an unfinished overlong CSI in a tainted
        //    paste tail cannot swallow subsequent genuine input like `Ctrl-Q`.
        let mut p = crate::input::VtParser::new(1024);
        let mut overlong = Vec::with_capacity(320);
        overlong.extend_from_slice(b"\x1b[");
        overlong.extend(std::iter::repeat_n(b'1', 300));
        let _ = p.feed_tainted(&overlong, now);
        assert!(p.discard_pending_esc(), "unfinished overlong CSI (`CsiSkip`) must be reset");
        p.feed(b"\x11", now);
        assert!(
            matches!(
                p.next_event(),
                Some(crate::input::InputEvent::Key(k))
                    if k.code == crate::event::KeyCode::Char('q')
                        && k.modifiers.contains(crate::event::KeyModifiers::CONTROL)
            ),
            "Ctrl-Q must work immediately after CsiSkip reset"
        );

        // 3. Synchronized real PTY 64-chunk yield + continuation-pass 64-chunk cap +
        //    empty-PTY ack:
        //    - Pass 1 drains `chunk0` (paste) + EXACTLY 64 tainted chunks (`last_taint_chunks == 64`), yielding with
        //      `(paste_tainted, has_quiet) == (true, true)`.
        //    - Pass 2 starts tainted, drains exactly 64 chunks and yields again with `(true, true)`.
        //    - Pass 3 arms `TAINT_EMPTY_PIPE` so `yw` is pinged ONLY AFTER `drain_tty` observes `read_keys() == 0`
        //      (eliminating any scheduling race); writer then sleeps 1.5 ms (< 5 ms quiet
        //      grace), sends injected keys + unfinished overlong CSI, waits past quiet, and sends genuine `Ctrl-Q`.
        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let mut ypipe = [-1; 2];
            let mut apipe = [-1; 2];
            // SAFETY: valid 2-element fd arrays.
            if unsafe {
                libc::pipe2(ypipe.as_mut_ptr(), libc::O_CLOEXEC) != 0
                    || libc::pipe2(apipe.as_mut_ptr(), libc::O_CLOEXEC) != 0
            } {
                return 19;
            }
            let (yr, yw, ar, aw) = (ypipe[0], ypipe[1], apipe[0], apipe[1]);
            let frn = move || {
                // SAFETY: child only writes to `yw` and `aw`.
                unsafe {
                    libc::close(yr);
                    libc::close(ar);
                }
                if enable_raw_mode().is_err() {
                    return 4;
                }
                let Ok(mut input) = crate::input::UnixInput::new(crate::preview::MAX_BYTES as usize) else {
                    return 5;
                };
                // Give the 128 lockstep chunk handoffs headroom against OS scheduler jitter while Pass 3 below
                // restores the real 5 ms quiet-grace deadline.
                input.set_taint_quiet_for_test(Duration::from_millis(250));
                crate::input::TAINT_CHUNK_PIPE.store(aw, Ordering::SeqCst);
                let mut pfd =
                    libc::pollfd { fd: crate::term::tty_fd().unwrap_or(-1), events: libc::POLLIN, revents: 0 };
                // Pass 1: chunk0 (paste, which N_TTY may split across two reads under heavy load) + 64 tainted chunks.
                let p1_end = Instant::now() + Duration::from_secs(5);
                while input.last_taint_chunks() == 0 && Instant::now() < p1_end {
                    // SAFETY: one live pollfd.
                    if unsafe { libc::poll(&raw mut pfd, 1, 5000) } <= 0 {
                        return 6;
                    }
                    if input.drain_tty_for_test(Some(Duration::from_secs(2))).unwrap_or(true) {
                        return 7;
                    }
                }
                if input.last_taint_chunks() != crate::input::MAX_TAINT_CHUNKS {
                    return 8;
                }
                if input.paste_taint_state() != (true, true) {
                    return 9;
                }
                let Some(crate::input::InputEvent::Paste(s)) = input.next_event() else {
                    return 10;
                };
                if s.len() != 4083 || !s.bytes().all(|b| b == b'A') {
                    return 11;
                }
                // Pass 2 (continuation pass while already tainted): MUST consume at most 64 chunks (NOT 65!).
                if unsafe { libc::poll(&raw mut pfd, 1, 5000) } <= 0 {
                    return 12;
                }
                if input.drain_tty_for_test(Some(Duration::from_secs(2))).unwrap_or(true) {
                    return 13;
                }
                crate::input::TAINT_CHUNK_PIPE.store(-1, Ordering::SeqCst);
                unsafe { libc::close(aw) };
                if input.last_taint_chunks() != crate::input::MAX_TAINT_CHUNKS {
                    return 31;
                }
                if input.paste_taint_state() != (true, true) {
                    return 32;
                }
                // Restore the real 5 ms quiet grace and clamp Pass 2's carried deadline before Pass 3 tests 1.5 ms < 5 ms.
                input.set_taint_quiet_for_test(Duration::from_millis(5));
                // Pass 3: arm `TAINT_EMPTY_PIPE` so writer is notified ONLY AFTER `drain_tty` observes `read == 0`!
                crate::input::TAINT_EMPTY_PIPE.store(yw, Ordering::SeqCst);
                let res = input.drain_tty_for_test(Some(Duration::from_secs(2)));
                crate::input::TAINT_EMPTY_PIPE.store(-1, Ordering::SeqCst);
                unsafe { libc::close(yw) };
                if res.unwrap_or(true) {
                    return 33;
                }
                if input.paste_taint_state() != (false, false) {
                    return 14;
                }
                let mut got_ignored = 0usize;
                while let Some(ev) = input.next_event() {
                    match ev {
                        crate::input::InputEvent::PasteKeysIgnored(n) => got_ignored += n,
                        crate::input::InputEvent::Key(_) => return 15,
                        _ => {}
                    }
                }
                if got_ignored < crate::input::MAX_TAINT_CHUNKS * 2 * 16 + 8 {
                    return 16;
                }
                // Now wait for genuine Ctrl-Q (verifying CsiSkip was reset and taint is cleanly cleared).
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut got_ctrl_q = false;
                while !got_ctrl_q && Instant::now() < deadline {
                    let Ok(wake) = input.wait(Some(Duration::from_millis(50)), None, false) else { return 17 };
                    if !wake.input {
                        continue;
                    }
                    while let Some(ev) = input.next_event() {
                        match ev {
                            crate::input::InputEvent::Key(k)
                                if k.code == crate::event::KeyCode::Char('q')
                                    && k.modifiers.contains(crate::event::KeyModifiers::CONTROL) =>
                            {
                                got_ctrl_q = true;
                            }
                            crate::input::InputEvent::Key(_) => return 18,
                            _ => {}
                        }
                    }
                }
                let _ = disable_raw_mode();
                if got_ctrl_q { 0 } else { 19 }
            };
            let Some(mut frn) = job(fd, true, frn) else {
                unsafe {
                    libc::close(yr);
                    libc::close(yw);
                    libc::close(ar);
                    libc::close(aw);
                }
                return 20;
            };
            unsafe {
                libc::close(yw);
                libc::close(aw);
            }
            let end = Instant::now() + Duration::from_secs(5);
            while get_attrs(fd).is_ok_and(|a| (a.c_lflag & libc::ICANON) != 0) {
                if Instant::now() > end {
                    unsafe {
                        libc::close(yr);
                        libc::close(ar);
                    }
                    return 21;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let wait_ack = |ack_fd: i32| -> bool {
                let mut p = libc::pollfd { fd: ack_fd, events: libc::POLLIN, revents: 0 };
                let mut b = [0u8; 1];
                // SAFETY: live pollfd and 1-byte buffer.
                unsafe { libc::poll(&raw mut p, 1, 5000) > 0 && libc::read(ack_fd, b.as_mut_ptr().cast(), 1) == 1 }
            };
            let mut chunk0 = Vec::with_capacity(4095);
            chunk0.extend_from_slice(b"\x1b[200~");
            chunk0.extend(std::iter::repeat_n(b'A', 4083));
            chunk0.extend_from_slice(b"\x1b[201~");
            if (&master).write_all(&chunk0).is_err() || !wait_ack(ar) {
                unsafe {
                    libc::close(yr);
                    libc::close(ar);
                }
                return 22;
            }
            // Feed 64 chunks for Pass 1 AND 64 chunks for continuation Pass 2 (128 total):
            let filler = [b'x'; 16];
            for _ in 0..(crate::input::MAX_TAINT_CHUNKS * 2) {
                if (&master).write_all(&filler).is_err() || !wait_ack(ar) {
                    unsafe {
                        libc::close(yr);
                        libc::close(ar);
                    }
                    return 23;
                }
            }
            unsafe { libc::close(ar) };
            // Wait until Pass 3 ACTUALLY observes `read == 0` (`TAINT_EMPTY_PIPE`), then pause 1.5 ms (< 5 ms carried
            // quiet grace) and send `tail` + unfinished overlong CSI!
            let got = wait_ack(yr);
            unsafe { libc::close(yr) };
            if !got {
                return 24;
            }
            std::thread::sleep(Duration::from_micros(1500));
            let mut tail = Vec::with_capacity(340);
            tail.extend_from_slice(b"\x1b[Cpwned\r\x1b[");
            tail.extend(std::iter::repeat_n(b'1', 300));
            if (&master).write_all(&tail).is_err() {
                return 25;
            }
            // Wait past quiet grace, then send genuine Ctrl-Q.
            std::thread::sleep(Duration::from_millis(80));
            if (&master).write_all(b"\x11").is_err() {
                return 26;
            }
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 40 + c,
                None => 29,
            }
        });
        drop(master);
        assert_eq!(code, Some(0), "64-chunk PTY yield + continuation cap + empty-read ack failed (code={code:?})");
    }

    #[test]
    fn pty_paste_drain_bounds_ui_pass_while_suppressing_drip() {
        // Reproduces a 48-char / 3 ms post-paste drip on a real
        // PTY, measuring elapsed wall-clock time from paste delivery to the reader's first opportunity to paint and
        // asserting `< 45 ms` (vs ~149 ms unbounded) while suppressing all 48 keys and delivering genuine `Ctrl-Q`.
        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let mut ppipe = [-1; 2];
            // SAFETY: valid 2-element fd array.
            if unsafe { libc::pipe2(ppipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
                return 19;
            }
            let (pr, pw) = (ppipe[0], ppipe[1]);
            let frn = move || {
                unsafe { libc::close(pr) };
                if enable_raw_mode().is_err() {
                    unsafe { libc::close(pw) };
                    return 4;
                }
                let Ok(mut input) = crate::input::UnixInput::new(crate::preview::MAX_BYTES as usize) else {
                    unsafe { libc::close(pw) };
                    return 5;
                };
                let mut saw_paste = false;
                let mut yielded_for_paint = false;
                let mut got_ignored = 0usize;
                let mut got_ctrl_q = false;
                let deadline = Instant::now() + Duration::from_secs(10);
                while !got_ctrl_q && Instant::now() < deadline {
                    let Ok(wake) = input.wait(Some(Duration::from_millis(50)), None, false) else { return 6 };
                    if wake.term {
                        break;
                    }
                    if !wake.input {
                        continue;
                    }
                    loop {
                        let Some(ev) = input.next_event() else {
                            if !input.has_pending().unwrap_or(false) {
                                break;
                            }
                            continue;
                        };
                        match ev {
                            crate::input::InputEvent::Paste(s) if s == "hello" => {
                                saw_paste = true;
                            }
                            crate::input::InputEvent::PasteKeysIgnored(n) => {
                                got_ignored += n;
                            }
                            crate::input::InputEvent::Key(k)
                                if saw_paste
                                    && got_ignored == 48
                                    && k.code == crate::event::KeyCode::Char('q')
                                    && k.modifiers.contains(crate::event::KeyModifiers::CONTROL) =>
                            {
                                got_ctrl_q = true;
                            }
                            crate::input::InputEvent::Key(_) => {
                                let _ = disable_raw_mode();
                                unsafe { libc::close(pw) };
                                return 9;
                            }
                            _ => {}
                        }
                    }
                    // Notify parent at the EXACT first opportunity to paint after `Paste`, and confirm still tainted!
                    if !yielded_for_paint && saw_paste {
                        yielded_for_paint = true;
                        let one = [1u8];
                        // SAFETY: `pw` is open and `one` is 1 live byte.
                        let _ = unsafe { libc::write(pw, one.as_ptr().cast(), 1) };
                        unsafe { libc::close(pw) };
                        if got_ignored >= 48 || input.paste_taint_state() != (true, true) {
                            let _ = disable_raw_mode();
                            return 10;
                        }
                    }
                }
                let _ = disable_raw_mode();
                if !yielded_for_paint {
                    return 11;
                }
                if got_ignored != 48 {
                    return 12;
                }
                if !got_ctrl_q {
                    return 13;
                }
                0
            };
            let Some(mut frn) = job(fd, true, frn) else {
                unsafe {
                    libc::close(pr);
                    libc::close(pw);
                }
                return 20;
            };
            unsafe { libc::close(pw) };
            let end = Instant::now() + Duration::from_secs(5);
            while get_attrs(fd).is_ok_and(|a| (a.c_lflag & libc::ICANON) != 0) {
                if Instant::now() > end {
                    unsafe { libc::close(pr) };
                    return 21;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let t_paste = Instant::now();
            let mut first_paint_elapsed: Option<Duration> = None;
            let poll_paint = |read_fd: i32, slot: &mut Option<Duration>, start: Instant| {
                if slot.is_none() {
                    let mut p = libc::pollfd { fd: read_fd, events: libc::POLLIN, revents: 0 };
                    let mut b = [0u8; 1];
                    // SAFETY: live pollfd and 1-byte buffer.
                    if unsafe { libc::poll(&raw mut p, 1, 0) > 0 && libc::read(read_fd, b.as_mut_ptr().cast(), 1) == 1 }
                    {
                        *slot = Some(start.elapsed());
                    }
                }
            };
            if (&master).write_all(b"\x1b[200~hello\x1b[201~").is_err() {
                unsafe { libc::close(pr) };
                return 22;
            }
            for _ in 0..48 {
                std::thread::sleep(Duration::from_millis(3));
                poll_paint(pr, &mut first_paint_elapsed, t_paste);
                if (&master).write_all(b"x").is_err() {
                    unsafe { libc::close(pr) };
                    return 23;
                }
            }
            poll_paint(pr, &mut first_paint_elapsed, t_paste);
            unsafe { libc::close(pr) };
            if !first_paint_elapsed.is_some_and(|d| d < Duration::from_millis(45)) {
                return 25;
            }
            std::thread::sleep(Duration::from_millis(120));
            if (&master).write_all(b"\x11").is_err() {
                return 24;
            }
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 40 + c,
                None => 29,
            }
        });
        drop(master);
        assert_eq!(code, Some(0), "bounded paste drain pass check failed (code={code:?})");
    }

    #[test]
    fn pty_short_poll_deschedule_does_not_clear_paste_taint() {
        // Simulates OS descheduling right after a short poll (before `paste_quiet_until`) returns
        // empty, during which the clock advances past `paste_quiet_until` and trailing injected keys arrive on `tty`.
        // Verifies `try_clear_paste_taint` performs a FRESH `poll(0)` at/after `quiet_until`, sees the queued bytes,
        // refuses to clear suppression, drops all injected keys as tainted, and clears only after an actual empty
        // post-deadline check (then delivers genuine `Ctrl-Q`).
        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let mut req_pipe = [-1; 2];
            let mut ack_pipe = [-1; 2];
            // SAFETY: valid 2-element fd arrays.
            if unsafe {
                libc::pipe2(req_pipe.as_mut_ptr(), libc::O_CLOEXEC) != 0
                    || libc::pipe2(ack_pipe.as_mut_ptr(), libc::O_CLOEXEC) != 0
            } {
                return 19;
            }
            let (rr, rw, ar, aw) = (req_pipe[0], req_pipe[1], ack_pipe[0], ack_pipe[1]);
            let frn = move || {
                unsafe {
                    libc::close(rr);
                    libc::close(aw);
                }
                if enable_raw_mode().is_err() {
                    return 4;
                }
                let Ok(mut input) = crate::input::UnixInput::new(crate::preview::MAX_BYTES as usize) else {
                    return 5;
                };
                // Keep a short 5 ms quiet deadline so the simulated 8 ms deschedule deterministically crosses it.
                input.set_taint_quiet_for_test(Duration::from_millis(5));
                // Arm `AFTER_SHORT_POLL`: right after the 2 ms short poll returns empty (BEFORE the 5 ms quiet
                // deadline), tell parent to sleep past 5 ms AND inject `ESC[Cpwned\r`, then wait for parent ack!
                *crate::input::AFTER_SHORT_POLL.lock().unwrap() = Some(Box::new(move || {
                    let b = [1u8];
                    // SAFETY: `rw` and `ar` are open test pipe fds.
                    unsafe {
                        let _ = libc::write(rw, b.as_ptr().cast(), 1);
                        let mut p = libc::pollfd { fd: ar, events: libc::POLLIN, revents: 0 };
                        let mut r = [0u8; 1];
                        if libc::poll(&raw mut p, 1, 5000) > 0 {
                            let _ = libc::read(ar, r.as_mut_ptr().cast(), 1);
                        }
                        libc::close(rw);
                        libc::close(ar);
                    }
                }));
                let mut pfd =
                    libc::pollfd { fd: crate::term::tty_fd().unwrap_or(-1), events: libc::POLLIN, revents: 0 };
                // SAFETY: one live pollfd.
                if unsafe { libc::poll(&raw mut pfd, 1, 5000) } <= 0 {
                    return 6;
                }
                // Short 2 ms pass (< 5 ms quiet grace) triggers `AFTER_SHORT_POLL` right after empty `tty_ready_until`:
                if input.drain_tty_for_test(Some(Duration::from_millis(2))).unwrap_or(true) {
                    return 7;
                }
                // After draining injected bytes, run normal wait loop until quiet clears and genuine Ctrl-Q arrives.
                let mut got_paste = false;
                let mut got_ignored = 0usize;
                let mut got_ctrl_q = false;
                let deadline = Instant::now() + Duration::from_secs(5);
                while !got_ctrl_q && Instant::now() < deadline {
                    while let Some(ev) = input.next_event() {
                        match ev {
                            crate::input::InputEvent::Paste(s) if s == "hello" => got_paste = true,
                            crate::input::InputEvent::PasteKeysIgnored(n) => got_ignored += n,
                            crate::input::InputEvent::Key(k)
                                if got_paste
                                    && got_ignored == 7
                                    && k.code == crate::event::KeyCode::Char('q')
                                    && k.modifiers.contains(crate::event::KeyModifiers::CONTROL) =>
                            {
                                got_ctrl_q = true;
                            }
                            crate::input::InputEvent::Key(_) => {
                                let _ = disable_raw_mode();
                                return 9;
                            }
                            _ => {}
                        }
                    }
                    if got_ctrl_q {
                        break;
                    }
                    let Ok(wake) = input.wait(Some(Duration::from_millis(50)), None, false) else { return 8 };
                    if wake.term {
                        break;
                    }
                }
                let _ = disable_raw_mode();
                if !got_paste {
                    return 10;
                }
                if got_ignored != 7 {
                    return 11;
                }
                if !got_ctrl_q {
                    return 12;
                }
                0
            };
            let Some(mut frn) = job(fd, true, frn) else {
                unsafe {
                    libc::close(rr);
                    libc::close(rw);
                    libc::close(ar);
                    libc::close(aw);
                }
                return 20;
            };
            unsafe {
                libc::close(rw);
                libc::close(ar);
            }
            let end = Instant::now() + Duration::from_secs(5);
            while get_attrs(fd).is_ok_and(|a| (a.c_lflag & libc::ICANON) != 0) {
                if Instant::now() > end {
                    unsafe {
                        libc::close(rr);
                        libc::close(aw);
                    }
                    return 21;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if (&master).write_all(b"\x1b[200~hello\x1b[201~").is_err() {
                unsafe {
                    libc::close(rr);
                    libc::close(aw);
                }
                return 22;
            }
            // Wait for child's short poll to finish empty and enter `AFTER_SHORT_POLL`:
            let mut p = libc::pollfd { fd: rr, events: libc::POLLIN, revents: 0 };
            let mut b = [0u8; 1];
            let got = unsafe { libc::poll(&raw mut p, 1, 5000) > 0 && libc::read(rr, b.as_mut_ptr().cast(), 1) == 1 };
            unsafe { libc::close(rr) };
            if !got {
                unsafe { libc::close(aw) };
                return 23;
            }
            // Simulate OS descheduling across `paste_quiet_until` (sleep 8 ms > 5 ms grace!) and deliver 7 injected
            // keys (`Right`, `p`, `w`, `n`, `e`, `d`, `Enter`) BEFORE letting `try_clear_paste_taint` run!
            std::thread::sleep(Duration::from_millis(8));
            if (&master).write_all(b"\x1b[Cpwned\r").is_err() {
                unsafe { libc::close(aw) };
                return 24;
            }
            // Wait deterministically for the slave PTY to become readable (`POLLIN`) before acknowledging the child,
            // removing any scheduling sleep before `try_clear_paste_taint` performs its fresh post-deadline `poll(0)`.
            let mut sp = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            let ready = unsafe { libc::poll(&raw mut sp, 1, 2000) };
            if ready <= 0 || (sp.revents & libc::POLLIN) == 0 {
                unsafe { libc::close(aw) };
                return 26;
            }
            let one = [1u8];
            let _ = unsafe { libc::write(aw, one.as_ptr().cast(), 1) };
            unsafe { libc::close(aw) };
            // Wait past quiet grace, then send genuine Ctrl-Q.
            std::thread::sleep(Duration::from_millis(80));
            if (&master).write_all(b"\x11").is_err() {
                return 25;
            }
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 40 + c,
                None => 29,
            }
        });
        drop(master);
        assert_eq!(code, Some(0), "short-poll deschedule must not clear paste taint (code={code:?})");
    }

    #[test]
    fn pty_failed_post_deadline_poll_preserves_paste_taint() {
        // `tty_ready_until` must require a successful `rc == 0` poll to return `ReadyNow::Empty`
        // and return `ReadyNow::Inconclusive` on any non-`EINTR` failure, invalid/closed fd (`POLLNVAL`), or failed
        // post-deadline check — never clearing `paste_tainted` without a proven empty tty observation.
        use std::io::Write;
        use std::sync::atomic::Ordering;

        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let mut pipe = [0i32; 2];
            if unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
                return 20;
            }
            let (pr, pw) = (pipe[0], pipe[1]);
            // Run child with a pipe signaling right after the two failed-poll assertions so parent injects `pwned\r`
            // deterministically before `input.wait()` runs its first normal empty poll!
            let frn_synced = move || -> i32 {
                unsafe { libc::close(pr) };
                if enable_raw_mode().is_err() {
                    unsafe { libc::close(pw) };
                    return 2;
                }
                let Ok(mut input) = crate::input::UnixInput::new(crate::preview::MAX_BYTES as usize) else {
                    unsafe { libc::close(pw) };
                    let _ = disable_raw_mode();
                    return 3;
                };
                // Keep a short 5 ms quiet deadline so the simulated 8 ms deschedule deterministically crosses it.
                input.set_taint_quiet_for_test(Duration::from_millis(5));
                let tty = crate::term::tty_fd().unwrap_or(-1);
                if tty < 0 {
                    unsafe { libc::close(pw) };
                    let _ = disable_raw_mode();
                    return 4;
                }
                // 1. Direct inconclusive checks: negative fd, closed positive fd (`POLLNVAL`), and `ENOMEM` poll error.
                if crate::input::tty_ready_until(-1, None) != crate::input::ReadyNow::Inconclusive {
                    unsafe { libc::close(pw) };
                    let _ = disable_raw_mode();
                    return 5;
                }
                let bad_fd = unsafe { libc::dup(tty) };
                if bad_fd < 0 {
                    unsafe { libc::close(pw) };
                    let _ = disable_raw_mode();
                    return 6;
                }
                unsafe { libc::close(bad_fd) };
                if crate::input::tty_ready_until(bad_fd, None) != crate::input::ReadyNow::Inconclusive {
                    unsafe { libc::close(pw) };
                    let _ = disable_raw_mode();
                    return 7;
                }
                crate::input::FAIL_POLL_ONCE.store(true, Ordering::SeqCst);
                if crate::input::tty_ready_until(tty, None) != crate::input::ReadyNow::Inconclusive {
                    unsafe { libc::close(pw) };
                    let _ = disable_raw_mode();
                    return 8;
                }
                // 2. Real PTY paste followed by post-deadline poll failure inside BOTH `try_clear_paste_taint`'s fresh
                //    `poll(0)` (intercepted deterministically on the first empty check via `AFTER_SHORT_POLL`, explicitly
                //    confirming the hook ran and `FAIL_POLL_ONCE` was consumed) AND the outer post-deadline
                //    `tty_ready_until`: taint MUST stay armed!
                let mut pfd = libc::pollfd { fd: tty, events: libc::POLLIN, revents: 0 };
                if unsafe { libc::poll(&raw mut pfd, 1, 5000) } <= 0 {
                    unsafe { libc::close(pw) };
                    let _ = disable_raw_mode();
                    return 9;
                }
                let hook_ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let ran = std::sync::Arc::clone(&hook_ran);
                *crate::input::AFTER_SHORT_POLL.lock().unwrap() = Some(Box::new(move || {
                    ran.store(true, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(8));
                    crate::input::FAIL_POLL_ONCE.store(true, Ordering::SeqCst);
                }));
                let wait_end = Instant::now() + Duration::from_secs(2);
                while !hook_ran.load(Ordering::SeqCst) && Instant::now() < wait_end {
                    if input.drain_tty_for_test(Some(Duration::from_millis(20))).unwrap_or(true) {
                        unsafe { libc::close(pw) };
                        let _ = disable_raw_mode();
                        return 10;
                    }
                }
                if !hook_ran.load(Ordering::SeqCst)
                    || crate::input::FAIL_POLL_ONCE.load(Ordering::SeqCst)
                    || input.paste_taint_state() != (true, true)
                {
                    unsafe { libc::close(pw) };
                    let _ = disable_raw_mode();
                    return 11;
                }
                // First hook ran and `try_clear_paste_taint` consumed `FAIL_POLL_ONCE`; `paste_quiet_until` has
                // elapsed, so arm a second `FAIL_POLL_ONCE` for the outer post-deadline `tty_ready_until` and verify
                // it is consumed while taint STILL stays armed!
                crate::input::FAIL_POLL_ONCE.store(true, Ordering::SeqCst);
                if input.drain_tty_for_test(Some(Duration::from_millis(20))).unwrap_or(true) {
                    unsafe { libc::close(pw) };
                    let _ = disable_raw_mode();
                    return 12;
                }
                if crate::input::FAIL_POLL_ONCE.load(Ordering::SeqCst) || input.paste_taint_state() != (true, true) {
                    unsafe { libc::close(pw) };
                    let _ = disable_raw_mode();
                    return 13;
                }
                // Tell parent that BOTH failed polls preserved taint; now wait for `pwned\r` on tty before polling!
                let one = [1u8];
                let _ = unsafe { libc::write(pw, one.as_ptr().cast(), 1) };
                unsafe { libc::close(pw) };
                let mut p2 = libc::pollfd { fd: tty, events: libc::POLLIN, revents: 0 };
                if unsafe { libc::poll(&raw mut p2, 1, 5000) } <= 0 {
                    let _ = disable_raw_mode();
                    return 19;
                }
                if input.drain_tty_for_test(Some(Duration::from_millis(20))).unwrap_or(true) {
                    let _ = disable_raw_mode();
                    return 20;
                }
                let mut got_paste = false;
                let mut got_ignored = 0usize;
                let mut got_ctrl_q = false;
                let deadline = Instant::now() + Duration::from_secs(5);
                while !got_ctrl_q && Instant::now() < deadline {
                    while let Some(ev) = input.next_event() {
                        match ev {
                            crate::input::InputEvent::Paste(s) if s == "hello" => got_paste = true,
                            crate::input::InputEvent::PasteKeysIgnored(n) => got_ignored += n,
                            crate::input::InputEvent::Key(k)
                                if got_paste
                                    && got_ignored == 6
                                    && k.code == crate::event::KeyCode::Char('q')
                                    && k.modifiers.contains(crate::event::KeyModifiers::CONTROL) =>
                            {
                                got_ctrl_q = true;
                            }
                            crate::input::InputEvent::Key(_) => {
                                let _ = disable_raw_mode();
                                return 16;
                            }
                            _ => {}
                        }
                    }
                    if got_ctrl_q {
                        break;
                    }
                    let Ok(wake) = input.wait(Some(Duration::from_millis(20)), None, false) else {
                        let _ = disable_raw_mode();
                        return 17;
                    };
                    if wake.term {
                        break;
                    }
                }
                let _ = disable_raw_mode();
                if !got_paste || got_ignored != 6 || !got_ctrl_q {
                    return 18;
                }
                0
            };
            let Some(mut child) = job(fd, true, frn_synced) else {
                unsafe {
                    libc::close(pr);
                    libc::close(pw);
                }
                return 21;
            };
            unsafe { libc::close(pw) };
            let end = Instant::now() + Duration::from_secs(5);
            while get_attrs(fd).is_ok_and(|a| (a.c_lflag & libc::ICANON) != 0) {
                if Instant::now() > end {
                    unsafe { libc::close(pr) };
                    return 22;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if (&master).write_all(b"\x1b[200~hello\x1b[201~").is_err() {
                unsafe { libc::close(pr) };
                return 23;
            }
            let mut p = libc::pollfd { fd: pr, events: libc::POLLIN, revents: 0 };
            let mut b = [0u8; 1];
            let got = unsafe { libc::poll(&raw mut p, 1, 5000) > 0 && libc::read(pr, b.as_mut_ptr().cast(), 1) == 1 };
            unsafe { libc::close(pr) };
            if !got {
                return 24;
            }
            if (&master).write_all(b"pwned\r").is_err() {
                return 25;
            }
            std::thread::sleep(Duration::from_millis(80));
            if (&master).write_all(b"\x11").is_err() {
                return 26;
            }
            match child.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 40 + c,
                None => 29,
            }
        });
        drop(master);
        assert_eq!(code, Some(0), "failed post-deadline poll must preserve paste taint (code={code:?})");
    }

    #[test]
    fn pty_split_paste_20ms_gap_dropped_and_normal_typing_unaffected() {
        // A split paste chunk arriving 20 ms after a short paste end-marker (and a second short chunk 20 ms
        // after that, simulating SSH jitter / split writes) MUST still be dropped within the 60 ms quiet grace, while
        // normal untainted typing suffers zero extra latency.
        use std::io::Write;

        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(20), |fd| {
            let frn = move || {
                if enable_raw_mode().is_err() {
                    return 4;
                }
                let Ok(mut input) = crate::input::UnixInput::new(crate::preview::MAX_BYTES as usize) else {
                    return 5;
                };
                // 1. Measure normal untainted typing ('a' then 'b'): no paste end-marker occurred, so zero 60 ms delay.
                let mut normal_keys = Vec::new();
                let mut normal_start: Option<Instant> = None;
                let deadline = Instant::now() + Duration::from_secs(5);
                while normal_keys.len() < 2 && Instant::now() < deadline {
                    let Ok(wake) = input.wait(Some(Duration::from_millis(50)), None, false) else { return 6 };
                    if wake.term {
                        break;
                    }
                    if !wake.input {
                        continue;
                    }
                    while let Ok(Some(ev)) = input.next_pending() {
                        if let crate::input::InputEvent::Key(k) = ev {
                            normal_start.get_or_insert_with(Instant::now);
                            normal_keys.push(k.code);
                        }
                    }
                }
                if normal_keys != [crate::event::KeyCode::Char('a'), crate::event::KeyCode::Char('b')] {
                    let _ = disable_raw_mode();
                    return 7;
                }
                if normal_start.is_none_or(|t| t.elapsed() >= Duration::from_millis(45)) {
                    let _ = disable_raw_mode();
                    return 8;
                }
                // 2. Receive short paste chunk + two split injected chunks separated by 20 ms gaps, then genuine Ctrl-Q.
                let mut got_paste = false;
                let mut got_ignored = 0usize;
                let mut got_ctrl_q = false;
                let deadline = Instant::now() + Duration::from_secs(5);
                while !got_ctrl_q && Instant::now() < deadline {
                    let Ok(wake) = input.wait(Some(Duration::from_millis(50)), None, false) else { return 9 };
                    if wake.term {
                        break;
                    }
                    if !wake.input {
                        continue;
                    }
                    while let Ok(Some(ev)) = input.next_pending() {
                        match ev {
                            crate::input::InputEvent::Paste(s) if s == "hi" => got_paste = true,
                            crate::input::InputEvent::PasteKeysIgnored(n) => got_ignored += n,
                            crate::input::InputEvent::Key(k)
                                if got_paste
                                    && got_ignored == 10
                                    && k.code == crate::event::KeyCode::Char('q')
                                    && k.modifiers.contains(crate::event::KeyModifiers::CONTROL) =>
                            {
                                got_ctrl_q = true;
                            }
                            crate::input::InputEvent::Key(_) => {
                                let _ = disable_raw_mode();
                                return 10;
                            }
                            _ => {}
                        }
                    }
                }
                let _ = disable_raw_mode();
                if !got_paste {
                    return 11;
                }
                if got_ignored != 10 {
                    return 12;
                }
                if !got_ctrl_q {
                    return 13;
                }
                0
            };
            let Some(mut frn) = job(fd, true, frn) else { return 20 };
            let end = Instant::now() + Duration::from_secs(5);
            while get_attrs(fd).is_ok_and(|a| (a.c_lflag & libc::ICANON) != 0) {
                if Instant::now() > end {
                    return 21;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            // Normal untainted typing: 'a', 5 ms, 'b'.
            if (&master).write_all(b"a").is_err() {
                return 22;
            }
            std::thread::sleep(Duration::from_millis(5));
            if (&master).write_all(b"b").is_err() {
                return 23;
            }
            std::thread::sleep(Duration::from_millis(10));
            // Short paste chunk, then 20 ms SSH-jitter gap, then 7 injected keys, then 20 ms gap, then 3 more keys.
            if (&master).write_all(b"\x1b[200~hi\x1b[201~").is_err() {
                return 24;
            }
            std::thread::sleep(Duration::from_millis(20));
            if (&master).write_all(b"\x1b[Cpwned\r").is_err() {
                return 25;
            }
            std::thread::sleep(Duration::from_millis(20));
            if (&master).write_all(b"abc").is_err() {
                return 26;
            }
            // Wait past the 60 ms quiet grace, then send genuine Ctrl-Q.
            std::thread::sleep(Duration::from_millis(120));
            if (&master).write_all(b"\x11").is_err() {
                return 27;
            }
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 40 + c,
                None => 29,
            }
        });
        drop(master);
        assert_eq!(code, Some(0), "60 ms split-paste grace check failed (code={code:?})");
    }

    #[test]
    fn next_pending_returns_none_after_sigterm() {
        use std::io::{Read, Write};

        fn wait_readable(fd: RawFd, limit: Duration) -> bool {
            let deadline = Instant::now() + limit;
            loop {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return false;
                }
                let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                let ms = rem.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
                // SAFETY: `pfd` is a valid stack `libc::pollfd` for `nfds = 1`.
                let n = unsafe { libc::poll(&mut pfd, 1, ms) };
                if n > 0 {
                    return (pfd.revents & libc::POLLIN) != 0;
                }
                if n == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    return false;
                }
            }
        }

        let (master, tty) = pty(80, 24);
        let code = in_session(&tty, Duration::from_secs(15), |fd| {
            let frn = move || {
                if enable_raw_mode().is_err() {
                    return 4;
                }
                let Ok(tty_fd) = super::fd() else {
                    let _ = disable_raw_mode();
                    return 13;
                };
                let Ok(mut input) = crate::input::UnixInput::new(64) else {
                    let _ = disable_raw_mode();
                    return 5;
                };
                // 1. Wait for 'a' + Ctrl-S written together; pop only 'a' so Ctrl-S stays queued in parser.
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut got_a = false;
                while !got_a && Instant::now() < deadline {
                    let Ok(wake) = input.wait(Some(Duration::from_millis(50)), None, false) else {
                        let _ = disable_raw_mode();
                        return 6;
                    };
                    if wake.input
                        && let Ok(Some(crate::input::InputEvent::Key(k))) = input.next_pending()
                        && k.code == crate::event::KeyCode::Char('a')
                    {
                        got_a = true;
                    }
                }
                if !got_a {
                    let _ = disable_raw_mode();
                    return 7;
                }
                // 1. Entry guard (line 2112): observe SIGTERM while Ctrl-S is already queued in `parser`.
                input.set_terminated_for_test(libc::SIGTERM);
                if !matches!(input.next_pending(), Ok(None)) {
                    let _ = disable_raw_mode();
                    return 8;
                }
                // 2. Post-pump guard: reset SIGNAL to 0, empty the parser queue, signal the PTY
                //    writer that Phase 1 is drained, wait deterministically via `poll()` for the fresh Ctrl-S to be
                //    readable on the PTY slave fd, and inject SIGTERM immediately after `drain_tty` pumps that key
                //    into `parser` inside `has_pending()`. `next_pending()` MUST pass the entry check, pump Ctrl-S,
                //    observe SIGTERM at the post-pump check, return `Ok(None)`, and leave Ctrl-S unpopped.
                while input.next_event().is_some() {}
                input.set_terminated_for_test(0);
                let ready = b'R';
                loop {
                    // SAFETY: `tty_fd` is an open TTY descriptor and `&ready` is a valid 1-byte buffer.
                    let n = unsafe { libc::write(tty_fd, (&raw const ready).cast(), 1) };
                    if n == 1 {
                        break;
                    }
                    if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    let _ = disable_raw_mode();
                    return 12;
                }
                if !wait_readable(tty_fd, Duration::from_secs(5)) {
                    let _ = disable_raw_mode();
                    return 14;
                }
                input.set_after_pump_for_test(Box::new(|| {
                    crate::input::SIGNAL.store(libc::SIGTERM, Ordering::SeqCst);
                }));
                if !matches!(input.next_pending(), Ok(None)) {
                    let _ = disable_raw_mode();
                    return 9;
                }
                if !input.terminated() {
                    let _ = disable_raw_mode();
                    return 10;
                }
                // Verify `has_pending()` actually pumped Ctrl-S from the PTY fd and line 2118 stopped it before pop.
                if !matches!(
                    input.next_event(),
                    Some(crate::input::InputEvent::Key(k))
                        if k.code == crate::event::KeyCode::Char('s')
                            && k.modifiers.contains(crate::event::KeyModifiers::CONTROL)
                ) {
                    let _ = disable_raw_mode();
                    return 11;
                }
                let _ = disable_raw_mode();
                0
            };
            let Some(mut frn) = job(fd, true, frn) else { return 20 };
            let end = Instant::now() + Duration::from_secs(5);
            while get_attrs(fd).is_ok_and(|a| (a.c_lflag & libc::ICANON) != 0) {
                if Instant::now() > end {
                    return 21;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if (&master).write_all(b"a\x13").is_err() {
                return 22;
            }
            if !wait_readable(master.as_raw_fd(), Duration::from_secs(5)) {
                return 24;
            }
            let mut ack = [0u8; 1];
            if (&master).read_exact(&mut ack).is_err() || ack[0] != b'R' {
                return 25;
            }
            if (&master).write_all(b"\x13").is_err() {
                return 23;
            }
            match frn.exit_code(Duration::from_secs(10)) {
                Some(0) => 0,
                Some(c) => 40 + c,
                None => 29,
            }
        });
        drop(master);
        assert_eq!(code, Some(0), "next_pending must suppress queued keys after SIGTERM (code={code:?})");
    }
}
