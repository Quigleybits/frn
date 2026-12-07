//! The system clipboard on Linux: Wayland `wl-copy` and `wl-paste`, with OSC 52 fallback when `wl-copy` is unavailable.

/// Outcome of copying to the system clipboard (distinguishes Wayland / OSC 52 size caps from busy).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyStatus {
    Ok,
    Busy,
    TooLarge(&'static str),
}

/// Puts `text` on the system clipboard.
pub fn copy(text: &str) -> CopyStatus {
    // The tests must not change the clipboard of the person who runs them.
    if cfg!(test) {
        return CopyStatus::Ok;
    }
    linux::copy(text)
}

/// What Ctrl-V finds on the system clipboard.
#[derive(Clone)]
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub enum Clip {
    Text(String),
    /// The clipboard holds no text, for example an image or files.
    NoText,
    /// Clipboard text exceeded MAX_BYTES during acquisition.
    TooLarge,
    /// frn cannot read the system clipboard.
    Unreadable,
    /// The read of the clipboard failed with this message.
    Failed(String),
}

// The tests set the clipboard that they need, so the clipboard of the person who runs them stays out.
#[cfg(test)]
thread_local! {
    pub static TEST: std::cell::RefCell<Clip> = const { std::cell::RefCell::new(Clip::Unreadable) };
}

#[cfg_attr(test, allow(unreachable_code))]
pub fn paste() -> Clip {
    #[cfg(test)]
    return TEST.with(|t| t.borrow().clone());
    linux::paste()
}

#[cfg(all(test, feature = "desktop", feature = "git"))]
pub use linux::kind;
#[cfg(feature = "desktop")]
pub(crate) use linux::strip_ld_env;
#[cfg(all(test, feature = "desktop"))]
pub use linux::{clip_cmd, strip_ld_env_from, wl_copy_too_large};

/// Cap OSC 52 fallback at 75 KB raw (~100 KB base64) so large copies do not flood the terminal.
const MAX_OSC52_BYTES: usize = 75 * 1024;

/// Encodes an OSC 52 clipboard sequence using the shared 75 KiB cap for both `desktop` and `lite` builds.
fn osc52_payload(text: &str) -> Option<String> {
    if text.len() > MAX_OSC52_BYTES {
        return None;
    }
    Some(format!("\x1b]52;c;{}\x07", base64(text.as_bytes())))
}

fn osc52_copy(text: &str) -> CopyStatus {
    let Some(osc) = osc52_payload(text) else {
        return CopyStatus::TooLarge("OSC 52 (limit 75 KB)");
    };
    // OSC 52: the terminal puts the text on its clipboard. The write goes to the terminal of frn and is
    // bounded, as a frame is. After a cut write, the result is not known: some terminals act on the
    // part of the OSC that came before the CAN, so `Busy` means "maybe not copied".
    if crate::term::send(osc.as_bytes()).is_ok() { CopyStatus::Ok } else { CopyStatus::Busy }
}

#[cfg(not(feature = "desktop"))]
mod linux {
    use super::CopyStatus;

    pub fn copy(text: &str) -> CopyStatus {
        super::osc52_copy(text)
    }

    pub fn paste() -> super::Clip {
        super::Clip::Unreadable
    }
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { char::from(ABC[(n >> (18 - 6 * i) & 63) as usize]) } else { '=' });
        }
    }
    out
}

#[cfg(feature = "desktop")]
mod linux {
    use super::CopyStatus;
    use crate::spawn::{Child, Command, Output, Stdio};
    use std::ffi::{OsStr, OsString};
    use std::io::Write;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    fn wayland() -> bool {
        std::env::var_os("WAYLAND_DISPLAY").is_some()
    }

    /// Cap `wl-copy` input size at `MAX_BYTES` (16 MiB) matching `wl-paste`.
    const MAX_WL_COPY_BYTES: usize = crate::preview::MAX_BYTES as usize;

    pub fn wl_copy_too_large(len: usize) -> bool {
        len > MAX_WL_COPY_BYTES
    }

    const DEFAULT_PATH: &str = "/usr/bin:/bin";

    /// Clears `cmd`'s environment and copies every entry in `vars` except `LD_*` loader variables. `PATH` keeps only its
    /// absolute folders, so neither frn nor a helper that looks up its own tools runs a program from a relative folder.
    /// With no `PATH` in `vars`, the child gets `DEFAULT_PATH`, not the default of each helper.
    /// Using `env_clear()` + `env()` avoids pulling `Command::env_remove`'s `BTreeMap` removal paths into the binary
    /// and ensures no ambient `LD_*` variable can be inherited.
    pub fn strip_ld_env_from(cmd: &mut Command, vars: impl IntoIterator<Item = (OsString, OsString)>) {
        cmd.env_clear().env("PATH", DEFAULT_PATH);
        for (k, v) in vars {
            if !k.as_encoded_bytes().starts_with(b"LD_") {
                let v = if k == "PATH" { absolute_dirs(&v) } else { v };
                cmd.env(k, v);
            }
        }
    }

    /// The absolute folders of `path`, in order, or `DEFAULT_PATH` when it has none.
    fn absolute_dirs(path: &OsStr) -> OsString {
        let mut out = Vec::new();
        for dir in path.as_bytes().split(|&b| b == b':').filter(|dir| dir.starts_with(b"/")) {
            if !out.is_empty() {
                out.push(b':');
            }
            out.extend_from_slice(dir);
        }
        if out.is_empty() {
            return DEFAULT_PATH.into();
        }
        OsString::from_vec(out)
    }

    pub(crate) fn strip_ld_env(cmd: &mut Command) {
        strip_ld_env_from(cmd, std::env::vars_os());
    }

    /// Builds a `wl-copy`/`wl-paste` command with the environment of `strip_ld_env_from` and a neutral working dir.
    pub fn clip_cmd(program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir("/");
        strip_ld_env(&mut cmd);
        cmd
    }

    /// wl-copy can hang, so it runs on its own thread, one run at a time, and frn waits one second for it. A
    /// wl-copy that does not end in that time is stopped, so it cannot take the clipboard after the OSC 52 copy.
    /// Uses `waitid(..., WNOWAIT)` and a per-call mutex so `SIGKILL` can never hit a recycled PID after reaping.
    pub fn copy(text: &str) -> CopyStatus {
        if wayland() && wl_copy_too_large(text.len()) {
            return CopyStatus::TooLarge("wl-copy (limit 16 MB)");
        }
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering::SeqCst},
        };
        static RUNNING: AtomicBool = AtomicBool::new(false);
        #[derive(Default)]
        struct CopyState {
            /// The child while the worker keeps it from its reap (`waitid` with WNOWAIT), for the timeout to stop.
            pid: Option<crate::kill::Owned>,
            timed_out: bool,
        }
        // The ticket makes Linux keep the child until its reap (`kill::Ticket`), so `waitid(..., WNOWAIT)` can pin its
        // id. When it cannot, frn starts no wl-copy that it could not stop, and the copy goes by OSC 52
        //. Only a Wayland session takes a ticket, so an OSC 52 copy outside Wayland leaves SIGCHLD as it is. In
        // Wayland the ticket can reset it also for a copy that then goes by OSC 52, as when wl-copy is missing (f1 and
        // f2 reviews).
        let ticket = wayland().then(crate::kill::Ticket::take).filter(crate::kill::Ticket::kept);
        if let Some(ticket) = ticket
            && !RUNNING.swap(true, SeqCst)
        {
            let (tx, rx) = crate::slow::once_quiet();
            let state = Arc::new(Mutex::new(CopyState::default()));
            let wstate = state.clone();
            let text = text.to_string();
            // With no thread, the copy goes by OSC 52.
            let spawned = crate::input::spawn(move || {
                let mut cmd = clip_cmd("wl-copy");
                cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
                let child = crate::input::child_mask(&mut cmd).spawn();
                let ok = child.is_ok_and(|mut child| {
                    let pid = child.id();
                    let mut owner = Some(ticket.own(pid));
                    let aborted = {
                        let mut s = wstate.lock().unwrap_or_else(|e| e.into_inner());
                        if s.timed_out {
                            true
                        } else {
                            s.pid = owner.take();
                            false
                        }
                    };
                    if aborted {
                        // A refused or failed send leaves the child, so no wait holds this worker and RUNNING
                        if owner.as_mut().is_some_and(|o| crate::kill::signal_pid(o, libc::SIGKILL).is_ok()) {
                            let _ = child.wait();
                        }
                        return false;
                    }
                    let written = child.stdin.take().is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
                    // Wait for exit without reaping so the kernel cannot recycle `pid` before we clear `s.pid`.
                    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                    loop {
                        // SAFETY: `info` is valid stack storage and `pid` is our un-reaped child.
                        let r = unsafe { libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT) };
                        if r == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                            break;
                        }
                    }
                    wstate.lock().unwrap_or_else(|e| e.into_inner()).pid = None;
                    child.wait().is_ok_and(|s| s.success()) && written
                });
                tx.send(ok);
                RUNNING.store(false, SeqCst);
            });
            if spawned.is_err() {
                RUNNING.store(false, SeqCst);
            } else {
                match rx.recv_timeout(std::time::Duration::from_secs(1)) {
                    Ok(true) => return CopyStatus::Ok,
                    Ok(false) => {}
                    Err(_) => {
                        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                        s.timed_out = true;
                        if let Some(mut owner) = s.pid.take() {
                            // `s` is held while the worker keeps the child from its reap.
                            let _ = crate::kill::signal_pid(&mut owner, libc::SIGKILL);
                        }
                    }
                }
            }
        }
        super::osc52_copy(text)
    }

    /// Ties an owned direct child to frn on Linux: SIGKILL reaches it if its spawning thread ends first. Workers reap
    /// their child before they end, so in practice only the death of frn sends it. The child also gets the first
    /// signal mask of frn (`input::child_mask`).
    fn owned(cmd: &mut Command) -> &mut Command {
        let parent = crate::fsio::pid() as libc::pid_t;
        // SAFETY: the hook runs in the forked child before exec. It makes only the async-signal-safe syscalls
        // prctl and getppid, reads errno, and builds errors without allocating or locking.
        unsafe {
            cmd.pre_exec(move || {
                let zero: libc::c_ulong = 0;
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, zero, zero, zero) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // frn died before the signal was armed, so the child was reparented and must not run.
                if libc::getppid() != parent {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        crate::input::child_mask(cmd)
    }

    /// Reads both pipes under one deadline. The worker owns and reaps the direct child on every exit.
    fn read_paste(
        mut child: Child,
        ticket: crate::kill::Ticket,
        end: std::time::Instant,
        max: usize,
    ) -> std::io::Result<Option<Output>> {
        let mut owner = ticket.own(child.id());
        use std::io::{Error, ErrorKind, Read};
        use std::os::fd::AsRawFd;
        use std::time::{Duration, Instant};
        const ERR_KEEP: usize = 4096;
        const READY: libc::c_short = libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL;
        let expired = || Error::new(ErrorKind::TimedOut, "wl-paste timed out");
        let res = (|| -> std::io::Result<Option<Output>> {
            let missing = || Error::other("wl-paste pipe missing");
            let mut out = child.stdout.take().ok_or_else(missing)?;
            let mut err = child.stderr.take().ok_or_else(missing)?;
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            let mut fds = [
                libc::pollfd { fd: out.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: err.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            ];
            let mut buf = [0u8; 8192];
            while fds.iter().any(|p| p.fd >= 0) {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(expired());
                }
                let ms = left
                    .as_secs()
                    .saturating_mul(1000)
                    .saturating_add(u64::from(left.subsec_millis()))
                    .clamp(1, libc::c_int::MAX as u64) as libc::c_int;
                // SAFETY: both pipe owners outlive this call and `fds` contains exactly the supplied number of entries.
                let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
                if rc < 0 {
                    let e = Error::last_os_error();
                    if e.kind() == ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(e);
                }
                for (i, p) in fds.iter_mut().enumerate() {
                    if p.fd < 0 || p.revents & READY == 0 {
                        continue;
                    }
                    let room = max.saturating_sub(stdout.len());
                    let r = if i == 0 {
                        let cap = buf.len().min(room.saturating_add(1));
                        out.read(&mut buf[..cap])
                    } else {
                        err.read(&mut buf)
                    };
                    let n = match r {
                        Ok(n) => n,
                        Err(e) if e.kind() == ErrorKind::Interrupted => break,
                        Err(e) => return Err(e),
                    };
                    if n == 0 {
                        p.fd = -1;
                    } else if i == 0 {
                        if n > room {
                            return Ok(None);
                        }
                        stdout.extend_from_slice(&buf[..n]);
                    } else {
                        let keep = ERR_KEEP.saturating_sub(stderr.len()).min(n);
                        stderr.extend_from_slice(&buf[..keep]);
                    }
                }
            }
            loop {
                if let Some(status) = child.try_wait()? {
                    return Ok(Some(Output { status, stdout, stderr }));
                }
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(expired());
                }
                std::thread::sleep(left.min(Duration::from_millis(5)));
            }
        })();
        match res {
            Ok(Some(output)) => Ok(Some(output)),
            other => {
                // A refused or failed send leaves the child, as a wait for a helper that can hang could hold this
                // thread.
                if crate::kill::signal_pid(&mut owner, libc::SIGKILL).is_ok() {
                    let _ = child.wait();
                }
                other
            }
        }
    }

    /// wl-paste can hang, so it runs on its own thread, one run at a time, and frn waits one second for it.
    /// Drain both pipes within one deadline. The worker reaps a timed-out helper before admitting the next paste, and a
    /// paste queued behind it waits for the gate only until its own one-second deadline.
    pub fn paste() -> super::Clip {
        use std::sync::{Condvar, Mutex, PoisonError};
        use std::time::{Duration, Instant};
        // The flag stays set through reaping. Waiting on the condition variable releases the mutex.
        static GATE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
        fn release() {
            *GATE.0.lock().unwrap_or_else(PoisonError::into_inner) = false;
            GATE.1.notify_all();
        }
        if !wayland() {
            return kind(None);
        }
        let ticket = crate::kill::Ticket::take();
        if !ticket.kept() {
            return kind(None);
        }
        let end = Instant::now() + Duration::from_secs(1);
        {
            let busy = GATE.0.lock().unwrap_or_else(PoisonError::into_inner);
            let left = end.saturating_duration_since(Instant::now());
            let (mut busy, _) = GATE.1.wait_timeout_while(busy, left, |b| *b).unwrap_or_else(PoisonError::into_inner);
            if *busy || Instant::now() >= end {
                return kind(None);
            }
            *busy = true;
        }
        let (tx, rx) = crate::slow::once_quiet();
        let run = crate::input::spawn(move || {
            let max = crate::preview::MAX_BYTES as usize;
            // `--type text` takes only text, so an image on the clipboard gives no text.
            let mut cmd = clip_cmd("wl-paste");
            cmd.args(["--no-newline", "--type", "text"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let res = owned(&mut cmd).spawn().and_then(|child| read_paste(child, ticket, end, max));
            release();
            tx.send(res);
        });
        // With no thread, frn cannot read the clipboard, and a later paste tries again.
        if run.is_err() {
            release();
        }
        match rx.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
            Ok(Ok(None)) => super::Clip::TooLarge,
            Ok(Ok(Some(out))) => kind(Some(Ok(out))),
            Ok(Err(e)) => kind(Some(Err(e))),
            Err(_) => kind(None),
        }
    }

    /// The clipboard from a run of `wl-paste`. A `wl-paste` that cannot reach the compositor means that frn cannot
    /// read the clipboard. An empty clipboard or one with no text has its own message, and any other
    /// failure gives the first line of its message. frn looks for the messages of `wl-paste` on each
    /// line: libwayland can write a line before them, and `wl-paste` writes notes after them.
    pub fn kind(out: Option<std::io::Result<Output>>) -> super::Clip {
        use super::Clip;
        let none = ["Nothing is copied", "Clipboard content is not available as"];
        let has = |e: &[u8], m: &str| String::from_utf8_lossy(e).lines().any(|l| l.starts_with(m));
        let first =
            |e| String::from_utf8_lossy(e).lines().next().unwrap_or("wl-paste failed").replace(char::is_control, "");
        match out {
            Some(Ok(out)) if out.status.success() => paste_text(out.stdout),
            Some(Ok(out)) if none.iter().any(|m| has(&out.stderr, m)) => Clip::NoText,
            Some(Ok(out)) if !has(&out.stderr, "Failed to connect") => Clip::Failed(first(&out.stderr)),
            _ => Clip::Unreadable,
        }
    }

    /// Decodes owned clipboard bytes into `Clip::Text`, rejecting anything over
    /// `crate::preview::MAX_BYTES` before or after lossy decoding.
    fn paste_text(bytes: Vec<u8>) -> super::Clip {
        use super::Clip;

        let max = crate::preview::MAX_BYTES as usize;
        if bytes.len() > max {
            return Clip::TooLarge;
        }
        let bytes = match String::from_utf8(bytes) {
            Ok(text) => return Clip::Text(text),
            Err(err) => err.into_bytes(),
        };

        // Invalid subsequences each become one replacement character. At most three output bytes per input byte.
        let size: usize = bytes
            .utf8_chunks()
            .map(|chunk| {
                chunk.valid().len()
                    + if chunk.invalid().is_empty() { 0 } else { char::REPLACEMENT_CHARACTER.len_utf8() }
            })
            .sum();
        if size > max {
            return Clip::TooLarge;
        }
        let mut text = String::with_capacity(size);
        for chunk in bytes.utf8_chunks() {
            text.push_str(chunk.valid());
            if !chunk.invalid().is_empty() {
                text.push(char::REPLACEMENT_CHARACTER);
            }
        }

        Clip::Text(text)
    }

    #[cfg(test)]
    mod paste_tests {
        use super::*;
        use std::io::ErrorKind;
        use std::time::{Duration, Instant};

        fn child(script: &str) -> Child {
            owned(
                Command::new("sh")
                    .args(["-c", script])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped()),
            )
            .spawn()
            .unwrap()
        }

        #[test]
        fn paste_child_ends_with_its_spawning_thread() {
            let mut child = std::thread::spawn(|| child("exec sleep 5")).join().unwrap();
            assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
        }

        #[test]
        fn owned_clipboard_text_respects_the_decoded_byte_limit() {
            let bytes = b"clipboard".to_vec();
            let ptr = bytes.as_ptr();
            let super::super::Clip::Text(text) = paste_text(bytes) else { panic!("expected text") };
            assert_eq!(text.as_ptr(), ptr);
            let bad = vec![0xe2, 0x82, b'!', 0xff];
            let expected = String::from_utf8_lossy(&bad).into_owned();
            let super::super::Clip::Text(text) = paste_text(bad) else { panic!("expected repaired text") };
            assert_eq!(text, expected);
            let too_big = vec![0xff; crate::preview::MAX_BYTES as usize / 3 + 1];
            assert!(matches!(paste_text(too_big), super::super::Clip::TooLarge));
        }

        #[test]
        fn paste_worker_reaps_its_child_on_success_overflow_and_timeout() {
            let ticket = crate::kill::Ticket::take();
            let helper = child("printf abc; printf message >&2");
            let result = read_paste(helper, ticket, Instant::now() + Duration::from_secs(3), 3).unwrap().unwrap();
            assert!(result.status.success());
            assert_eq!((&*result.stdout, &*result.stderr), (&b"abc"[..], &b"message"[..]));
            for (command, timed_out) in [("printf abcd", false), ("exec sleep 5", true)] {
                let ticket = crate::kill::Ticket::take();
                let helper = child(command);
                // SAFETY: opens a new fd that names only this test's child; the OwnedFd below closes it.
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, helper.id() as libc::pid_t, 0) } as libc::c_int;
                assert!(fd >= 0, "pidfd_open");
                // SAFETY: fd is new and nothing else owns it.
                let pidfd = unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) };
                let limit = if timed_out { Duration::from_millis(80) } else { Duration::from_secs(3) };
                let got = read_paste(helper, ticket, Instant::now() + limit, 3);
                if timed_out {
                    assert_eq!(got.unwrap_err().kind(), ErrorKind::TimedOut);
                } else {
                    assert!(got.unwrap().is_none());
                }
                // The pidfd names this child only, so a later process with its id stays out of the check, and WNOWAIT
                // reaps nothing: a second numeric wait could reap the child of a parallel test.
                let (id, flags) = (
                    std::os::fd::AsRawFd::as_raw_fd(&pidfd) as libc::id_t,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                );
                // SAFETY: a zeroed siginfo_t is valid; the query does not block and reaps nothing.
                let got = unsafe { libc::waitid(libc::P_PIDFD, id, &mut std::mem::zeroed(), flags) };
                assert_eq!(got, -1, "the worker reaped its child");
                assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ECHILD));
            }
        }
    }
}

#[cfg(test)]
mod osc52_tests {
    use super::*;

    #[test]
    fn osc52_shared_helper_enforces_75_kib_cap() {
        assert_eq!(osc52_payload("hello").as_deref(), Some("\x1b]52;c;aGVsbG8=\x07"));
        let exact = "a".repeat(MAX_OSC52_BYTES);
        assert!(osc52_payload(&exact).is_some(), "exact 75 KiB payload must be accepted");
        let over = "a".repeat(MAX_OSC52_BYTES + 1);
        assert!(osc52_payload(&over).is_none(), "75 KiB + 1 byte payload must be rejected");
    }
}
