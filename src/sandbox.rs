//! A Landlock sandbox for the git children of frn. A folder that frn shows can hold a git config and
//! attributes that name a program, and `git status` can start such a program (a filter driver) to compare file content.
//!
//! frn runs only `/usr/bin/git`, and only when it, its ELF loader and the libraries that they need are files that
//! only root can change. In the sandbox, git and every process that it starts can start only git and its loader. They
//! can write, truncate, make, remove or rename no file except `/dev/null`, and they keep no descriptor from frn other
//! than stdin, stdout and stderr. Newer kernels also stop TCP (ABI 4), device ioctls (ABI 5), signals and abstract unix
//! sockets out of the sandbox (ABI 6), pathname unix sockets (ABI 9) and UDP (ABI 10). frn needs ABI 3 (Linux 6.2),
//! the first that stops truncation.
//!
//! Landlock does not stop the loader from mapping a readable file as code, so the loader, started as a program with
//! the path of a file as its argument, could run a file of the repo. So git also starts in a user and mount namespace
//! of its own, where every mount is `noexec` except one bind mount for each file of code: git, its loader, and the
//! libraries that git and the loader name (`DT_NEEDED`), found in the folder of the loader. These files must be under
//! `/usr`, and `trusted` makes sure that only root can change them. frn keeps each checked file open for the run, so
//! Linux cannot give its inode to another file, and each bind is of that file (its device and inode). So no other
//! file, also not one in the same folder, and no file of a repo can be mapped through the mounts as code.
//! frn assumes that a package update replaces a file of code and does not write into it. A library that the
//! loader finds in another folder cannot be mapped, and git then does not start. This does not depend on how a git
//! version starts programs. `git::command` also gives git a fixed environment with no loader variables.
//!
//! frn makes no sandbox when it runs as root: a git child as root keeps the rights to change the mounts of its
//! namespace, also with Landlock, so it could take `noexec` off again.
//!
//! The scope is code that is mapped from a file. frn trusts the code of git and of its libraries. Code that git runs
//! can still make executable memory of its own, and a descriptor that git gets later over a unix socket that it can
//! reach (each pathname socket below ABI 9) keeps the mount of its file.
//!
//! The limits: Landlock does not stop reads, so git can read each file that the user can read. It does not stop
//! changes of mode, times or extended attributes. The namespace needs unprivileged user namespaces; without them git
//! does not start, and frn shows no git colors and one note.
//!
//! frn makes the rules again for each status run, so a package update that replaces git or its loader while frn
//! runs takes effect at the next run.
use std::ffi::{CString, OsStr};
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::git::{Bound, Held};

/// The git that frn runs: the git of the system package. A git in another PATH folder can belong to the user or sit in
/// a folder that frn shows, so frn does not search the PATH.
pub const GIT: &str = "/usr/bin/git";

const CREATE_RULESET_VERSION: u32 = 1;
const RULE_PATH_BENEATH: libc::c_int = 1;
const FS_EXECUTE: u64 = 1 << 0;
const FS_WRITE_FILE: u64 = 1 << 1;
/// REMOVE_DIR (bit 4) to MAKE_SYM (bit 12): every remove and make.
const FS_REMOVE_AND_MAKE: u64 = 0x1ff << 4;
const FS_REFER: u64 = 1 << 13;
const FS_TRUNCATE: u64 = 1 << 14;
/// Device ioctls (ABI 5).
const FS_IOCTL_DEV: u64 = 1 << 15;
/// Connections to pathname unix sockets (ABI 9).
const FS_RESOLVE_UNIX: u64 = 1 << 16;
/// TCP bind and connect (ABI 4).
const NET_TCP: u64 = 0b11;
/// UDP bind, and UDP connect or send (ABI 10).
const NET_UDP: u64 = 0b1100;
/// Abstract unix sockets and signals (ABI 6).
const SCOPE_ALL: u64 = 0b11;
/// The first ABI that also stops truncation (Linux 6.2). Below it, git could cut a file that it cannot write.
const MIN_ABI: i64 = 3;
/// The `close_range` flag that marks the descriptors close-on-exec and closes none.
const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
/// The folder that must hold git and its loader: the files of the system packages.
const SYSTEM: &str = "/usr";
/// `mount_setattr`: the flag for the mount and every mount below it, and the attribute that stops exec and code maps.
const AT_RECURSIVE: libc::c_uint = 0x8000;
const MOUNT_ATTR_NOEXEC: u64 = 0x8;
const MOUNT_ATTR_NOSUID: u64 = 0x2;
const MOUNT_ATTR_RDONLY: u64 = 0x1;
/// `open_tree`: make a clone of the mount at the path, with a close-on-exec descriptor. `move_mount`: the source is
/// the descriptor itself.
const OPEN_TREE_CLONE: libc::c_uint = 1;
const OPEN_TREE_CLOEXEC: libc::c_uint = libc::O_CLOEXEC as libc::c_uint;
const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 0x4;
/// The most files of code (git, its loader and its libraries), and the most libraries that one file can name.
const MAX_CODE: usize = 64;

#[repr(C)]
struct MountAttr {
    attr_set: u64,
    attr_clr: u64,
    propagation: u64,
    userns_fd: u64,
}
/// The ELF machine of this build.
const MACHINE: u16 = if cfg!(target_arch = "x86_64") {
    62
} else if cfg!(target_arch = "aarch64") {
    183
} else {
    0
};

#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
}

#[repr(C, packed)]
struct PathBeneath {
    allowed_access: u64,
    parent_fd: i32,
}

/// The Landlock rules for one program, and the id maps of its user namespace. The parent makes them, so that `enter`
/// makes only syscalls in the child and allocates nothing.
pub struct Sandbox {
    program: PathBuf,
    rules: OwnedFd,
    /// The lines for `/proc/self/uid_map` and `gid_map`: the user and group of frn map to themselves.
    maps: [Vec<u8>; 2],
    /// The files of code: the only files that keep exec in the namespace.
    code: Vec<Code>,
    /// The pinned Git folder that a commit writes.
    git: Option<Code>,
    /// The Net class of a push: no namespace and no Landlock.
    net: bool,
    /// Any non-`/dev/pts` console/serial character device attached to stdio (`0..=2`), hidden behind `/dev/null`
    /// inside the mount namespace so sandboxed git cannot read frn's terminal after `setsid()`.
    console: Vec<CString>,
}

/// A file of code: its canonical path, the device and inode of the file that frn checked, and that file, open for the
/// life of the sandbox. The open file keeps its inode, so no other file can get the same device and inode
///. It is close-on-exec, so git does not get it.
struct Code {
    path: CString,
    dev: u64,
    ino: u64,
    _file: File,
}

impl Code {
    fn of(real: &Path, file: File) -> io::Result<Self> {
        let meta = file.metadata()?;
        let path = CString::new(real.as_os_str().as_bytes()).map_err(io::Error::other)?;
        Ok(Self { path, dev: meta.dev(), ino: meta.ino(), _file: file })
    }
}

/// A new sandbox for `GIT`. `Err(None)`: no git at `GIT`. `Err(Some(why))`: git is there but frn cannot make the
/// sandbox, also when another file that it needs is missing, such as the loader or `/dev/null`. From
/// each file of code, the parent reads the 64-byte header, 56 bytes for each program header, the loader path, the
/// dynamic section and up to 256 bytes for each library name: at most about 150 KiB for each file. Each git child then
/// makes 15 syscalls in `enter`, and 3 more for each file of code: 30 for the git of Arch, with 5 files of code. With
/// git there, frn also checks that it can reap its children (`reaps`), and git is off with a note if not.
pub fn git() -> Result<Arc<Sandbox>, Option<String>> {
    git_with(Path::new(GIT), reaps)
}

/// `git`, for the program at `program` and with the check `reaps`, which a test can change. A check child that is
/// still owed gets its waits first (`reaps(false)`, `Reaps::collect`): before the lookup, which reads files and can
/// stall, and also when frn cannot make the sandbox, such as after git was removed. The
/// check itself comes only with a sandbox (`reaps(true)`). So a lookup takes the lock of the check once with no
/// sandbox and twice with one, and with no owed child the first lock makes no wait. A lookup that fails gives its own
/// reason.
pub fn git_with(program: &Path, reaps: fn(bool) -> Result<(), String>) -> Result<Arc<Sandbox>, Option<String>> {
    reaps(false).map_err(Some)?;
    let sandbox = sandbox_for(program)?;
    reaps(true).map_err(Some)?;
    Ok(sandbox)
}

/// True when frn can reap a child that it starts, with each wait that it uses for git.
/// The spawn of std waits with `waitpid` for a child that gives an error before exec, such as a sandbox setup that
/// fails, and stops frn when that wait fails. frn itself checks for the end of git and reaps it through a pidfd
/// (`git::Bound`), with waits that do not block, also when it stops git. After a failed `pidfd_open` it checks for
/// the end and reaps by the id of git. So a host that denies one of these gets no git child. This is a check of the
/// host when git first starts, not a promise for each later wait, so a pass stays. A denial stays too. A failure that
/// can pass, such as a fork with no memory, gives a new check at the next run. With `check` false, only a check
/// child that is still owed gets its waits (`Reaps::collect`).
fn reaps(check: bool) -> Result<(), String> {
    static REAPS: std::sync::Mutex<Reaps> = std::sync::Mutex::new(Reaps::new());
    reaps_with(&REAPS, &WAITS, check)
}

/// `reaps`, with the state `reaps` and the calls `waits`, which a test can choose.
pub fn reaps_with(reaps: &std::sync::Mutex<Reaps>, waits: &Waits, check: bool) -> Result<(), String> {
    let mut reaps = reaps.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if check {
        reaps.check(waits)
    } else {
        reaps.collect(waits);
        Ok(())
    }
}

/// The calls of the check of `reaps`, which a test can script.
pub struct Waits {
    /// Starts a child that only ends (`fork_end`).
    pub fork: fn() -> io::Result<libc::pid_t>,
    /// `Bound::of`.
    pub open: fn(u32) -> io::Result<Bound>,
    /// `Bound::exited`.
    pub exited: fn(&Bound) -> io::Result<bool>,
    /// `Bound::reap_now`.
    pub reap_now: fn(&Bound) -> io::Result<Option<crate::spawn::ExitStatus>>,
    /// `Bound::hold`.
    pub hold: fn(&Bound) -> Held,
    /// The wait of std (`wait_pid`).
    pub wait_pid: fn(libc::pid_t) -> io::Result<()>,
    /// `wait_pid` with no wait (`wait_pid_now`).
    pub wait_pid_now: fn(libc::pid_t) -> io::Result<bool>,
    /// The clock of the deadline of the check (`Instant::now`).
    pub now: fn() -> std::time::Instant,
    /// A pause between two looks for an end (`std::thread::sleep`).
    pub sleep: fn(std::time::Duration),
}

/// The real calls of the check.
pub const WAITS: Waits = Waits {
    fork: fork_end,
    open: Bound::of,
    exited: Bound::exited,
    reap_now: Bound::reap_now,
    hold: Bound::hold,
    wait_pid,
    wait_pid_now,
    now: std::time::Instant::now,
    sleep: std::thread::sleep,
};

/// The state of the check of `reaps`.
pub struct Reaps {
    passed: bool,
    denied: Option<String>,
    /// A check child that no wait reaped. frn keeps it until a wait reaps it, or until its pidfd shows that a reaper
    /// took it. No ECHILD drops it, as a host policy can give one for each wait.
    left: Option<Left>,
}

/// A check child that frn still has to reap, with its pidfd when frn has one.
struct Left {
    pid: libc::pid_t,
    bound: Option<Bound>,
    /// True when a look of the check showed the end of the child. As frn is the only reaper of its children, the
    /// child then stays until a wait of frn reaps it, so the wait of std reaps it at once. For a
    /// child with a pidfd, `collect` does not use it: it looks through the pidfd again each time.
    ended: bool,
}

impl Left {
    fn new(pid: libc::pid_t, bound: Option<Bound>) -> Left {
        Left { pid, bound, ended: false }
    }
}

/// What one check gives. `Denied`: a failure that stays, such as a wait that the host denies. `Later`: a failure
/// that can pass, such as a fork with no memory. Each can leave a check child.
enum Found {
    Passed,
    Denied(String, Option<Left>),
    Later(String, Option<Left>),
}

impl Reaps {
    pub const fn new() -> Reaps {
        Reaps { passed: false, denied: None, left: None }
    }

    /// The check, with the calls `waits`. A check child that is still there comes first: frn tries each wait that
    /// it has on it. frn starts no new check while one is left, so at most one check child stays unreaped. A check
    /// that fails tries each wait at once on the child that it leaves.
    pub fn check(&mut self, waits: &Waits) -> Result<(), String> {
        self.collect(waits);
        if self.passed {
            return Ok(());
        }
        if let Some(why) = &self.denied {
            return Err(why.clone());
        }
        if self.left.is_some() {
            return Err("frn has not reaped its last check child yet".into());
        }
        match probe(waits) {
            Found::Passed => {
                self.passed = true;
                Ok(())
            }
            Found::Denied(why, left) => {
                (self.denied, self.left) = (Some(why.clone()), left.and_then(|left| collect(left, waits)));
                Err(why)
            }
            Found::Later(why, left) => {
                self.left = left.and_then(|left| collect(left, waits));
                Err(why)
            }
        }
    }

    /// Tries each wait on a check child that frn still has to reap (`collect`).
    pub fn collect(&mut self, waits: &Waits) {
        self.left = self.left.take().and_then(|left| collect(left, waits));
    }

    /// True while frn still has to reap a check child.
    #[cfg(test)]
    pub fn owes(&self) -> bool {
        self.left.is_some()
    }
}

/// One check, with three children that only end, with at most 2 seconds of waits. Each child gets the same SIGCHLD
/// action as git (`kill::Ticket`), so it stays until its reap. frn first sees the end of each child with a check that
/// leaves it (WNOWAIT, `end_of`), and reaps it only then. So no wait of the check waits for a child that still runs
///. The first child checks the
/// pidfd and the waits of git on it: the checks for its end through the pidfd and by its id, which must both show the
/// end, then the reap through the pidfd. The second checks the reap by its id, which a stop uses after a failed
/// `pidfd_open`. The third checks the wait of std, on a child that ended. A failure leaves the child
/// that no wait reaped. One deadline 2 seconds after the start bounds the evidence of the check: each look, check,
/// reap, start of a child, open of its pidfd and new try of a wait after EINTR (`retried`) must start before it, and
/// one that would start at or after it gives `Later` instead, with no pass and no denial. A child
/// that is still there then gets the waits of `collect`, which are cleanup and no evidence.
/// The deadline does not bound that cleanup. Its bounds are counts of calls, and no times: the new tries after EINTR
/// (`retried`), and the reads and bytes of the fdinfo (`git::read_capped`). A call that started
/// before the deadline can end after it, by the time that Linux takes to run frn and the call, and the cleanup comes
/// after the deadline too. No call of the check or of its cleanup waits for a child, but no clock bounds the time of
/// one call, so the lock of `reaps` is free only when the cleanup ends.
fn probe(waits: &Waits) -> Found {
    let ticket = crate::kill::Ticket::take();
    if !ticket.kept() {
        return Found::Later("frn cannot stop git, as Linux could reap its children by itself".into(), None);
    }
    match children(waits, (waits.now)() + std::time::Duration::from_secs(2)) {
        Ok(()) => Found::Passed,
        Err(found) => found,
    }
}

/// The three children of `probe`, whose looks for their ends and whose starts end at `until`.
fn children(waits: &Waits, until: std::time::Instant) -> Result<(), Found> {
    const OVER: &str = "the check of the waits of frn took more than 2 seconds";
    let start = || {
        if (waits.now)() >= until {
            return Err(Found::Later(OVER.into(), None));
        }
        (waits.fork)().map_err(|e| Found::Later(format!("frn cannot start a child: {e}"), None))
    };
    // A call that can give the pass starts only before `until`.
    let due = |left: Left| if (waits.now)() >= until { Err(Found::Later(OVER.into(), Some(left))) } else { Ok(left) };
    let by_id = |left: &Left| (waits.exited)(&Bound::Pid(left.pid as u32));
    let reap_by_id = |left: &Left| (waits.reap_now)(&Bound::Pid(left.pid as u32));
    let _deadline = CheckDeadline::set(waits.now, until);
    // A start can end after the deadline, so the clock comes before the pidfd too.
    let pid = due(Left::new(start()?, None))?.pid;
    let bound = match (waits.open)(pid as u32) {
        Ok(bound) => bound,
        Err(e) => {
            // A stop after a failed `pidfd_open` checks and reaps git by its id, so this child gets those waits.
            reap(due(end_of(Left::new(pid, None), waits, until, &by_id)?)?, &reap_by_id)?;
            let why = format!("frn cannot hold a child by a pidfd: {e}");
            let later = matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE | libc::ENOMEM | libc::EAGAIN));
            return Err(if later { Found::Later(why, None) } else { Found::Denied(why, None) });
        }
    };
    let by_fd = |left: &Left| left.bound.as_ref().map_or(Ok(false), waits.exited);
    let left = due(end_of(Left::new(pid, Some(bound)), waits, until, &by_fd)?)?;
    // The check by the id must show the end that the pidfd showed.
    match by_id(&left) {
        Ok(true) => {}
        Ok(false) => {
            let why = "a check by the id of a check child of frn that ended found no end".to_string();
            return Err(Found::Denied(why, Some(left)));
        }
        Err(e) => return Err(failed(e, left)),
    }
    reap(due(left)?, &|left| left.bound.as_ref().map_or(Ok(None), waits.reap_now))?;
    reap(due(end_of(Left::new(start()?, None), waits, until, &by_id)?)?, &reap_by_id)?;
    let left = due(end_of(Left::new(start()?, None), waits, until, &by_id)?)?;
    (waits.wait_pid)(left.pid).map_err(|e| failed(e, left))
}

/// Looks with `seen` until it shows the end of the check child `left`, with the clock and the pauses of `waits`. Each
/// look starts before `until`. Gives the child back to reap it, or what the check found: `Later` when no look before
/// `until` showed the end, else what `failed` gives. Each keeps the child. The last pause ends at `until`, and a pause
/// that Linux makes longer ends the looks too.
#[inline(never)]
fn end_of(
    left: Left,
    waits: &Waits,
    until: std::time::Instant,
    seen: &dyn Fn(&Left) -> io::Result<bool>,
) -> Result<Left, Found> {
    let mut pause = std::time::Duration::from_millis(1);
    loop {
        if (waits.now)() >= until {
            let why = "a check child of frn did not end in 2 seconds".to_string();
            return Err(Found::Later(why, Some(left)));
        }
        match seen(&left) {
            Ok(true) => return Ok(Left { ended: true, ..left }),
            Ok(false) => {
                let rest = until.saturating_duration_since((waits.now)());
                if !rest.is_zero() {
                    (waits.sleep)(rest.min(pause));
                }
                pause = (pause * 2).min(std::time::Duration::from_millis(64));
            }
            Err(e) => return Err(failed(e, left)),
        }
    }
}

/// Reaps the check child `left` with `with`, after a check showed its end, so the reap must find that end.
#[inline(never)]
fn reap(left: Left, with: &dyn Fn(&Left) -> io::Result<Option<crate::spawn::ExitStatus>>) -> Result<(), Found> {
    match with(&left) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(Found::Later("a check child of frn ended, but its reap found no end".into(), Some(left))),
        Err(e) => Err(failed(e, left)),
    }
}

/// A wait that failed. The check child stays: also an ECHILD can come from a host policy, and another wait can still
/// reap the child then. A wait that kept giving EINTR (`retried`) is a failure that
/// can pass, so a new check comes after a wait reaped the child. Any other failure stays.
fn failed(e: io::Error, left: Left) -> Found {
    let why = format!("frn cannot wait for its children: {e}");
    if e.kind() == io::ErrorKind::Interrupted { Found::Later(why, Some(left)) } else { Found::Denied(why, Some(left)) }
}

/// Reaps the check child `left` with each wait that frn has: through its pidfd, by its id with `waitid`, and with
/// `waitpid`, none of which waits for a child that still runs, and each of which can see and reap an end in one call.
/// The wait of std blocks, so it comes last, and only on a child whose end a look showed: a look now, or by the id
/// alone an earlier look, as only a wait of frn reaps that child. frn
/// stops at the first wait that reaps it. None when a wait reaped it, or when its pidfd shows the reap
/// (`Held::Released`): frn then makes no wait, as its id can be of a new process. An error, also ECHILD, keeps the
/// child, as a host policy can give one for each wait.
///
/// A child with a pidfd gets a new look through it first. The waits by its id come only when that look works, or when
/// the pidfd shows that Linux still holds the child (`Held::Attached`), as only then is the id still the child's. An
/// end that an earlier look showed proves nothing now, so the wait of std needs an end that this look or that poll
/// showed. With neither, only the pidfd gets its reap, and the child stays owed. A pidfd that shows
/// the child but not its end, as after a poll that failed, lets frn look by the id once the reaps fail, and an end
/// that this look shows allows the wait of std. frn holds the lock of `reaps` from the look to
/// the waits, and no other code of frn reaps a check child. By the id alone, the id stays the child's until a wait
/// of frn reaps it, as frn is the only reaper of its children, and a child whose end no look showed first gets a
/// new look, as a look can fail once and work later.
fn collect(mut left: Left, waits: &Waits) -> Option<Left> {
    let by_id = Bound::Pid(left.pid as u32);
    // `named`: the id is still the child's. `ended`: a look showed its end now. `look`: a look by the id can still
    // show the end.
    let (named, ended, look) = match &left.bound {
        None => {
            left.ended = left.ended || matches!((waits.exited)(&by_id), Ok(true));
            (true, left.ended, false)
        }
        Some(bound) => match (waits.exited)(bound) {
            Ok(ended) => (true, ended, false),
            Err(_) => match (waits.hold)(bound) {
                Held::Attached { ended } => (true, ended, !ended),
                Held::Released => return None,
                Held::Unknown => (false, false, false),
            },
        },
    };
    let reaped = |result: io::Result<bool>| matches!(result, Ok(true));
    let now = |bound: &Bound| reaped((waits.reap_now)(bound).map(|status| status.is_some()));
    let ends = || ended || (look && matches!((waits.exited)(&by_id), Ok(true)));
    let gone = left.bound.as_ref().is_some_and(now)
        || (named
            && (now(&by_id)
                || reaped((waits.wait_pid_now)(left.pid))
                || (ends() && reaped((waits.wait_pid)(left.pid).map(|()| true)))));
    if gone { None } else { Some(left) }
}

/// Starts a child that only ends, and gives its id.
pub fn fork_end() -> io::Result<libc::pid_t> {
    // SAFETY: fork takes no argument. The child makes only the call _exit, which is safe after fork also in a process
    // with threads.
    match unsafe { libc::fork() } {
        -1 => Err(last_error()),
        // SAFETY: _exit takes an integer only.
        0 => unsafe { libc::_exit(0) },
        pid => Ok(pid),
    }
}

/// Waits for the end of the child `pid` and reaps it, with the call of the wait of std. The spawn of std tries this
/// call again after each EINTR, with no end, so a host that keeps giving EINTR for it gets no git. frn makes it only
/// for a child whose end it saw, so it does not block.
pub fn wait_pid(pid: libc::pid_t) -> io::Result<()> {
    retried(Call::WaitPid, || {
        let mut status = 0;
        // SAFETY: waitpid writes the status of the child `pid` into a live integer.
        if unsafe { libc::waitpid(pid, &raw mut status, 0) } == pid { Ok(()) } else { Err(last_error()) }
    })
}

/// Reaps the child `pid` when it ended, with no wait. True when it reaped it.
pub fn wait_pid_now(pid: libc::pid_t) -> io::Result<bool> {
    retried(Call::WaitPidNow, || {
        let mut status = 0;
        // SAFETY: waitpid writes the status of the child `pid` into a live integer.
        match unsafe { libc::waitpid(pid, &raw mut status, libc::WNOHANG) } {
            0 => Ok(false),
            got if got == pid => Ok(true),
            _ => Err(last_error()),
        }
    })
}

/// The number of tries of a wait that gives EINTR. Linux lets a signal stop only a wait that sleeps, and no wait of
/// frn sleeps: each one does not block, or is for a child that ended. So EINTR comes from a host policy, and a wait
/// that keeps giving it fails after these tries. So no check, reap or stop of frn makes a wait with no end
///. A stop tries again after its pauses.
const TRIES: usize = 3;

/// The calls of `retried`, for the seam of a test.
#[derive(Clone, Copy)]
pub enum Call {
    /// `waitid`, for `git::Bound`.
    Waitid,
    /// `waitpid` that waits (`wait_pid`).
    WaitPid,
    /// `waitpid` with no wait (`wait_pid_now`).
    WaitPidNow,
}

/// Runs the wait `call` again after EINTR, at most `TRIES` times in all, and gives the last result. In a check
/// (`CheckDeadline`), a wait that gave EINTR at or after its deadline gets no new try, so it gives EINTR, and the check
/// gives `Later`: a try that starts then is no evidence. Only a wait that gave EINTR reads the
/// clock.
pub fn retried<T>(which: Call, mut call: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut tries = 1;
    loop {
        let out = if interrupted(which) { Err(io::Error::from_raw_os_error(libc::EINTR)) } else { call() };
        match out {
            Err(e) if e.kind() == io::ErrorKind::Interrupted && tries < TRIES && !past_deadline() => tries += 1,
            out => return out,
        }
    }
}

/// The clock and the deadline of a check.
type Deadline = (fn() -> std::time::Instant, std::time::Instant);

thread_local! {
    /// The clock and the deadline of the check that runs on this thread, while one runs (`CheckDeadline`).
    static DEADLINE: std::cell::Cell<Option<Deadline>> = const { std::cell::Cell::new(None) };
}

/// The deadline of a check on this thread for `retried`, from its start to the drop of the value. The waits of
/// `collect` come after it, so they are cleanup with no deadline.
struct CheckDeadline;

impl CheckDeadline {
    fn set(now: fn() -> std::time::Instant, until: std::time::Instant) -> CheckDeadline {
        DEADLINE.set(Some((now, until)));
        CheckDeadline
    }
}

impl Drop for CheckDeadline {
    fn drop(&mut self) {
        DEADLINE.set(None);
    }
}

/// True when a check runs on this thread and its clock is at or after its deadline.
fn past_deadline() -> bool {
    DEADLINE.get().is_some_and(|(now, until)| now() >= until)
}

/// No seam outside the tests.
#[cfg(not(test))]
const fn interrupted(_: Call) -> bool {
    false
}

#[cfg(test)]
thread_local! {
    /// For each `Call`, the number of tries on this thread that give EINTR with no call, for a test. No signal comes.
    pub static INTERRUPTS: std::cell::Cell<[usize; 3]> = const { std::cell::Cell::new([0; 3]) };
}

/// True when a test makes this try of `which` give EINTR (`INTERRUPTS`).
#[cfg(test)]
fn interrupted(which: Call) -> bool {
    INTERRUPTS.with(|cell| {
        let mut left = cell.get();
        let slot = &mut left[which as usize];
        let hit = *slot > 0;
        *slot = slot.saturating_sub(1);
        cell.set(left);
        hit
    })
}

/// `git`, for the program at `program`.
pub fn sandbox_for(program: &Path) -> Result<Arc<Sandbox>, Option<String>> {
    match Sandbox::for_program(program) {
        Ok(sandbox) => Ok(Arc::new(sandbox)),
        Err(_) if matches!(std::fs::symlink_metadata(program), Err(e) if e.kind() == io::ErrorKind::NotFound) => {
            Err(None)
        }
        Err(e) => Err(Some(e.to_string())),
    }
}

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

/// The Landlock ABI of the kernel, or a negative number without Landlock.
fn abi() -> i64 {
    // SAFETY: with a null attribute, size 0 and the VERSION flag, the call only returns the ABI version.
    unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<RulesetAttr>(),
            0usize,
            CREATE_RULESET_VERSION,
        )
    }
}

impl Sandbox {
    /// The rules that let `program` and its loader start, and nothing else. A missing `program` gives NotFound.
    pub fn for_program(program: &Path) -> io::Result<Self> {
        // SAFETY: geteuid only reads the id of this process.
        not_root(unsafe { libc::geteuid() })?;
        if !first_namespace(&crate::fsio::read_to_string(Path::new("/proc/self/uid_map"))?) {
            return Err(crate::fsio::other(NOT_FIRST));
        }
        let (program, exe) = trusted(program)?;
        system(&program, "the program")?;
        let abi = abi();
        if abi < 1 {
            return Err(crate::fsio::other_s(format!("the kernel has no Landlock sandbox ({})", last_error())));
        }
        if abi < MIN_ABI {
            let why = format!("the kernel has Landlock ABI {abi}, and frn needs ABI {MIN_ABI} (Linux 6.2) or later");
            return Err(crate::fsio::other_s(why));
        }
        let mut fs = FS_EXECUTE | FS_WRITE_FILE | FS_REMOVE_AND_MAKE | FS_REFER | FS_TRUNCATE;
        if abi >= 5 {
            fs |= FS_IOCTL_DEV;
        }
        if abi >= 9 {
            fs |= FS_RESOLVE_UNIX;
        }
        let net = match abi {
            10.. => NET_TCP | NET_UDP,
            4.. => NET_TCP,
            _ => 0,
        };
        let attr = RulesetAttr {
            handled_access_fs: fs,
            handled_access_net: net,
            scoped: if abi >= 6 { SCOPE_ALL } else { 0 },
        };
        // SAFETY: `attr` is a live ruleset attribute of the given size; a kernel with a larger attribute takes the
        // smaller size, and its other fields are zero.
        let fd = unsafe {
            libc::syscall(libc::SYS_landlock_create_ruleset, &raw const attr, size_of::<RulesetAttr>(), 0u32)
        };
        if fd < 0 {
            return Err(last_error());
        }
        // SAFETY: the kernel gave a new descriptor (close-on-exec), which nothing else owns.
        let rules = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        allow(&rules, &exe, FS_EXECUTE)?;
        let elf = elf(&exe, &program)?;
        let mut code = vec![Code::of(&program, exe)?];
        if let Some(loader) = elf.interp {
            let named = |e: io::Error| crate::fsio::other_s(format!("the loader {} of git: {e}", loader.display()));
            let (real, file) = trusted(&loader).map_err(named)?;
            system(&real, "the loader")?;
            allow(&rules, &file, FS_EXECUTE)?;
            // The loader gets the same checks as git, and the libraries that it names go in with those of git
            let own = loader_needs(&file, &real).map_err(named)?;
            code.push(Code::of(&real, file)?);
            let dir = real.parent().unwrap_or(Path::new(SYSTEM)).to_path_buf();
            libraries(&dir, elf.needed.into_iter().chain(own).collect(), &mut code)?;
        } else if !elf.needed.is_empty() {
            return Err(crate::fsio::other_s(format!("{} names libraries but no loader", program.display())));
        }
        allow(&rules, &dev_null()?, FS_WRITE_FILE | FS_TRUNCATE | (fs & FS_IOCTL_DEV))?;
        // SAFETY: geteuid and getegid only read the ids of this process.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let maps = [format!("{uid} {uid} 1\n").into_bytes(), format!("{gid} {gid} 1\n").into_bytes()];
        let console = console_ttys()?;
        Ok(Self { program, rules, maps, code, git: None, net: false, console })
    }

    /// The write class of a commit: `GIT`, which may also write under the Git folder `dir`, with no network
    /// and every other mount read-only. Landlock ABI 9 also stops pathname unix sockets.
    #[cfg(feature = "git-write")]
    pub fn writer(dir: &Path) -> io::Result<Self> {
        if abi() < 9 {
            return Err(crate::fsio::other("a commit needs Landlock ABI 9 (pathname unix sockets) or later"));
        }
        let mut sandbox = Sandbox::for_program(Path::new(GIT))?;
        let file = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(dir)?;
        allow(&sandbox.rules, &file, FS_WRITE_FILE | FS_REMOVE_AND_MAKE | FS_REFER | FS_TRUNCATE)?;
        sandbox.git = Some(Code::of(dir, file)?);
        Ok(sandbox)
    }

    /// The Net class of a push: `GIT` with the checks of `for_program`, in a session of its own.
    #[cfg(feature = "git-write")]
    pub fn net() -> io::Result<Self> {
        Ok(Sandbox { net: true, ..Sandbox::for_program(Path::new(GIT))? })
    }

    /// The canonical path of the program, which the caller must run. The rules allow only the file that frn checked,
    /// so a file put at that path later does not start.
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// Puts the calling process under the rules, for good. For `pre_exec`: it makes only syscalls (`close_range`,
    /// `setsid`, `getppid`, `getpgid`, `setpgid`, `unshare`, `open`, `write`, `close`, `mount`, `open_tree`, `fstat`,
    /// `move_mount`, `mount_setattr`, `prctl` and Landlock), which are safe between `fork` and `exec`, and allocates
    /// nothing.
    pub fn enter(&self) -> io::Result<()> {
        // Only stdin, stdout and stderr go on to git. A descriptor that frn got from its launcher, such as a file
        // open for writing, closes at exec: Landlock checks a file when it opens, so an open file keeps its rights in
        // the sandbox. The error pipe of the spawn is close-on-exec already, so it works until exec.
        // SAFETY: close_range takes integer arguments only.
        if unsafe { libc::syscall(libc::SYS_close_range, 3 as libc::c_uint, libc::c_uint::MAX, CLOSE_RANGE_CLOEXEC) }
            != 0
        {
            return Err(last_error());
        }
        // Detach any controlling terminal and lead a fresh session+process group for all sandbox classes.
        detach_tty()?;
        if self.net {
            return Ok(());
        }
        // The mounts change before Landlock, which stops mounts.
        self.noexec_but_code()?;
        // SAFETY: PR_SET_PDEATHSIG takes integer arguments only.
        if self.git.is_some() && unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, 0, 0, 0, 0) } != 0 {
            return Err(last_error());
        }
        // SAFETY: PR_SET_NO_NEW_PRIVS takes integer arguments only.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            return Err(last_error());
        }
        // SAFETY: `rules` is a live ruleset descriptor; flags 0.
        if unsafe { libc::syscall(libc::SYS_landlock_restrict_self, self.rules.as_raw_fd(), 0u32) } != 0 {
            return Err(last_error());
        }
        Ok(())
    }

    /// In the namespace of `namespace`, hides terminals (`/dev/pts` tmpfs + console tty bind-mount), makes every
    /// mount `noexec`, `nosuid`, and `ro` except a bind mount of each file of code (exec) and the pinned `.git` folder
    /// for Write-class commits (rw). The child has all capabilities of the new namespace until exec, and a file
    /// capability of git or its loader could keep some of them through exec, and also end the parent-death signal of
    /// `git::arm`. On a `nosuid` mount Linux gives no setuid bit and no file capability at exec.
    fn noexec_but_code(&self) -> io::Result<()> {
        namespace(&self.maps)?;
        // Hide `/dev/pts` so a hostile `.git/config` cannot open frn's PTY after `setsid()` detached job control.
        // SAFETY: all pointers are live NUL-terminated C strings.
        if unsafe {
            libc::mount(
                c"tmpfs".as_ptr(),
                c"/dev/pts".as_ptr(),
                c"tmpfs".as_ptr(),
                libc::MS_NOSUID | libc::MS_NOEXEC | libc::MS_NODEV,
                c"size=4k,mode=000".as_ptr().cast(),
            )
        } != 0
        {
            let err = last_error();
            if err.raw_os_error() != Some(libc::ENOENT) {
                return Err(err);
            }
        }
        for tty in &self.console {
            // SAFETY: both paths are live NUL-terminated C strings; `MS_BIND` ignores fstype and data.
            if unsafe {
                libc::mount(c"/dev/null".as_ptr(), tty.as_ptr(), std::ptr::null(), libc::MS_BIND, std::ptr::null())
            } != 0
            {
                let err = last_error();
                if !matches!(err.raw_os_error(), Some(libc::ENOENT | libc::EINVAL | libc::ENOTDIR)) {
                    return Err(err);
                }
            }
        }
        let setattr = |dir: libc::c_int, path: &std::ffi::CStr, attr_set: u64, attr_clr: u64, flags: libc::c_uint| {
            let attr = MountAttr { attr_set, attr_clr, propagation: 0, userns_fd: 0 };
            // SAFETY: `path` is a C string and `attr` a live mount attribute of the given size.
            ok(unsafe {
                libc::syscall(
                    libc::SYS_mount_setattr,
                    dir,
                    path.as_ptr(),
                    flags,
                    &raw const attr,
                    size_of::<MountAttr>(),
                )
            })
        };
        // A clone of the mount at a file of code, put on that file, is a mount of its own, which can keep exec below a
        // noexec `/`. A file has no mount below it, so the clone takes no other mount with it. The
        // clone must be of the file that frn checked, which frn keeps open, so the same device and inode prove it.
        // frn then puts the clone on the path and changes it through its own descriptor, not through the path again
        let mut trees: [libc::c_int; MAX_CODE + 1] = [-1; MAX_CODE + 1];
        let mut make = || {
            for (code, tree) in self.code.iter().chain(&self.git).zip(trees.iter_mut()) {
                let flags = OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC | libc::AT_SYMLINK_NOFOLLOW as libc::c_uint;
                // SAFETY: the path is a C string, and the flags make a new descriptor.
                let fd = unsafe { libc::syscall(libc::SYS_open_tree, libc::AT_FDCWD, code.path.as_ptr(), flags) };
                ok(fd)?;
                *tree = fd as libc::c_int;
                // SAFETY: an all-zero stat is a valid value, which fstat fills for the open descriptor.
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                // SAFETY: as above.
                ok(unsafe { libc::fstat(*tree, &mut st) }.into())?;
                if (st.st_dev, st.st_ino) != (code.dev, code.ino) {
                    return Err(io::Error::from_raw_os_error(libc::ESTALE));
                }
                // SAFETY: the descriptor is the clone and the paths are C strings.
                ok(unsafe {
                    libc::syscall(
                        libc::SYS_move_mount,
                        *tree,
                        c"".as_ptr(),
                        libc::AT_FDCWD,
                        code.path.as_ptr(),
                        MOVE_MOUNT_F_EMPTY_PATH,
                    )
                })?;
            }
            setattr(libc::AT_FDCWD, c"/", MOUNT_ATTR_NOEXEC | MOUNT_ATTR_NOSUID | MOUNT_ATTR_RDONLY, 0, AT_RECURSIVE)?;
            let empty = libc::AT_EMPTY_PATH as libc::c_uint;
            let code = |&tree: &libc::c_int| setattr(tree, c"", MOUNT_ATTR_NOSUID, MOUNT_ATTR_NOEXEC, empty);
            trees.iter().take(self.code.len()).try_for_each(code)?;
            let git = self.git.as_ref().map(|_| trees[self.code.len()]);
            git.map_or(Ok(()), |tree| setattr(tree, c"", 0, MOUNT_ATTR_RDONLY, empty))
        };
        let made = make();
        for &tree in trees.iter().filter(|&&t| t >= 0) {
            // SAFETY: each descriptor is open and closed once here. The mounts stay, as they are on the tree.
            unsafe { libc::close(tree) };
        }
        made
    }
}

fn ok(rc: libc::c_long) -> io::Result<()> {
    if rc < 0 { Err(last_error()) } else { Ok(()) }
}

/// Detaches any controlling terminal via `setsid()` so `/dev/tty` fails with `ENXIO` (`TIOCSTI` impossible) while
/// keeping the child as session and process-group leader (`pgid == pid`, required by `kill::signal_group`). If `std`
/// already made the child a process-group leader (`process_group(0)`), `setsid()` fails with `EPERM`, so the child
/// briefly rejoins its parent's process group first. Safe between `fork` and `exec`.
fn detach_tty() -> io::Result<()> {
    // SAFETY: setsid, getppid, getpgid and setpgid take integers only and are async-signal-safe.
    if unsafe { libc::setsid() } >= 0 {
        return Ok(());
    }
    let err = last_error();
    if err.raw_os_error() != Some(libc::EPERM) {
        return Err(err);
    }
    // SAFETY: as above.
    let ppgid = unsafe { libc::getpgid(libc::getppid()) };
    ok(ppgid.into())?;
    // SAFETY: as above.
    ok(unsafe { libc::setpgid(0, ppgid) }.into())?;
    // SAFETY: as above.
    ok(unsafe { libc::setsid() }.into())
}

/// Moves the calling process to new user, mount, network, and IPC namespaces, where the user and group of frn
/// (`maps`) map to themselves. The mounts of the namespace are private copies, so a change of them does
/// not reach frn or any other process. For `pre_exec`, as `Sandbox::enter`.
fn namespace(maps: &[Vec<u8>; 2]) -> io::Result<()> {
    let null = std::ptr::null::<libc::c_char>();
    // SAFETY: unshare takes integer flags. The child of a fork has one thread, as a new user namespace needs.
    ok(unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS | libc::CLONE_NEWNET | libc::CLONE_NEWIPC) }
        .into())?;
    write_proc(c"/proc/self/setgroups", b"deny")?;
    write_proc(c"/proc/self/uid_map", &maps[0])?;
    write_proc(c"/proc/self/gid_map", &maps[1])?;
    // SAFETY: the path is a C string; the null type and data are allowed for these flags.
    ok(unsafe { libc::mount(null, c"/".as_ptr(), null, libc::MS_REC | libc::MS_PRIVATE, std::ptr::null()) }.into())
}

/// True when `path` is a non-`/dev/pts` device path under `/dev/` that should be hidden behind `/dev/null` if it is
/// attached as a character-device TTY on stdio.
fn is_console_tty_path(path: &Path) -> bool {
    let bytes = path.as_os_str().as_bytes();
    if !bytes.starts_with(b"/dev/") || bytes.starts_with(b"/dev/pts/") {
        return false;
    }
    !matches!(bytes, b"/dev/null" | b"/dev/zero" | b"/dev/full" | b"/dev/random" | b"/dev/urandom")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatTty {
    None,
    Dev(u32, u32),
}

/// Parses field 7 (`tty_nr`) from `/proc/self/stat` (skipping past the last `)` of `comm`) and decodes Linux
/// `(major, minor)` device numbers. Returns `None` only when the stat record is malformed.
fn parse_stat_tty(stat: &str) -> Option<StatTty> {
    let after = stat.rsplit_once(')')?.1;
    let raw = after.split_ascii_whitespace().nth(4)?.parse::<i64>().ok()?;
    let dev = u32::try_from(raw).ok().or_else(|| i32::try_from(raw).ok().map(|n| n as u32))?;
    if dev == 0 {
        return Some(StatTty::None);
    }
    let major = (dev >> 8) & 0xfff;
    let minor = (dev & 0xff) | ((dev >> 12) & 0xfff00);
    Some(StatTty::Dev(major, minor))
}

#[cfg(test)]
fn parse_stat_tty_nr(stat: &str) -> Option<(u32, u32)> {
    match parse_stat_tty(stat) {
        Some(StatTty::Dev(major, minor)) => Some((major, minor)),
        _ => None,
    }
}

/// Parses `DEVNAME=<name>` from `/sys/dev/char/<major>:<minor>/uevent` into a validated `/dev/<name>` path.
fn parse_uevent_devname(uevent: &str) -> Option<PathBuf> {
    let name = uevent.lines().find_map(|l| l.strip_prefix("DEVNAME="))?.trim();
    if name.is_empty() || name.starts_with('/') {
        return None;
    }
    let rel = Path::new(name);
    if rel.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return None;
    }
    Some(Path::new("/dev").join(rel))
}

/// True for Linux Unix98 PTY slave major numbers (`136..=143`), which are already hidden behind the `/dev/pts` tmpfs.
fn is_unix98_pts_major(major: u32) -> bool {
    (136..=143).contains(&major)
}

fn rdev_major_minor(rdev: u64) -> (u32, u32) {
    let maj = (((rdev >> 8) & 0xfff) as u32) | (((rdev >> 32) as u32) & !0xfff);
    let min = ((rdev & 0xff) as u32) | (((rdev >> 12) as u32) & !0xff);
    (maj, min)
}

fn verify_char_dev(path: &Path, want: (u32, u32)) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    meta.file_type().is_char_device() && rdev_major_minor(meta.rdev()) == want
}

fn push_console_path(out: &mut Vec<CString>, path: &Path) -> io::Result<()> {
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::other("invalid NUL byte in console device path"))?;
    if !out.contains(&cpath) {
        out.push(cpath);
    }
    Ok(())
}

/// Resolves a non-Unix98-PTS controlling/stdio console character device `(major, minor)` to its `/dev/...` path,
/// with a verified `/dev/tty<minor>` fallback for Linux VTs (`major == 4`, `minor 1..=63`). Fails closed if a physical
/// console device cannot be resolved and verified.
#[inline(never)]
fn resolve_console_dev(
    major: u32,
    minor: u32,
    read_uevent: &dyn Fn(u32, u32) -> io::Result<String>,
    verify_dev: &dyn Fn(&Path, (u32, u32)) -> bool,
) -> io::Result<Option<PathBuf>> {
    if is_unix98_pts_major(major) {
        return Ok(None);
    }
    if let Ok(uevent) = read_uevent(major, minor)
        && let Some(path) = parse_uevent_devname(&uevent)
        && is_console_tty_path(&path)
        && verify_dev(&path, (major, minor))
    {
        return Ok(Some(path));
    }
    if major == 4 && (1..=63).contains(&minor) {
        let vt = PathBuf::from(format!("/dev/tty{minor}"));
        if verify_dev(&vt, (4, minor)) {
            return Ok(Some(vt));
        }
    }
    Err(crate::fsio::other_s(format!(
        "cannot resolve controlling console device {major}:{minor} for sandbox isolation"
    )))
}

fn resolve_controlling_console(
    stat_res: io::Result<String>,
    read_uevent: &dyn Fn(u32, u32) -> io::Result<String>,
    verify_dev: &dyn Fn(&Path, (u32, u32)) -> bool,
) -> io::Result<Option<PathBuf>> {
    let stat = stat_res
        .map_err(|e| io::Error::new(e.kind(), format!("cannot read /proc/self/stat for console isolation: {e}")))?;
    match parse_stat_tty(&stat) {
        Some(StatTty::None) => Ok(None),
        Some(StatTty::Dev(major, minor)) => resolve_console_dev(major, minor, read_uevent, verify_dev),
        None => Err(crate::fsio::other("cannot parse /proc/self/stat tty_nr for console isolation")),
    }
}

/// Resolves a stdio TTY fd's console path to mask in the mount namespace.
/// Checks the fd's resolved pathname (`!path.starts_with("/dev/pts/")`) BEFORE skipping Unix98 PTS majors (`136..=143`)
/// so a container PTY bind-mounted at `/dev/console` is still masked.
fn resolve_stdio_console_tty(
    fd_link: io::Result<PathBuf>,
    major: u32,
    minor: u32,
    read_uevent: &dyn Fn(u32, u32) -> io::Result<String>,
    verify_dev: &dyn Fn(&Path, (u32, u32)) -> bool,
) -> io::Result<Option<PathBuf>> {
    if let Ok(path) = fd_link
        && is_console_tty_path(&path)
        && verify_dev(&path, (major, minor))
    {
        return Ok(Some(path));
    }
    resolve_console_dev(major, minor, read_uevent, verify_dev)
}

/// Resolves any non-`/dev/pts` Linux console/serial TTY character device attached to stdio fds `0..=2` OR the
/// process's controlling terminal (`/proc/self/stat` `tty_nr` -> `/sys/dev/char/<maj>:<min>/uevent`) outside
/// `pre_exec`. Fails closed if a physical controlling/stdio console cannot be resolved.
#[inline(never)]
fn console_ttys() -> io::Result<Vec<CString>> {
    let read_uevent =
        |maj: u32, min: u32| crate::fsio::read_to_string(Path::new(&format!("/sys/dev/char/{maj}:{min}/uevent")));
    let mut out = Vec::new();
    for fd in 0..=2 {
        // SAFETY: `isatty` takes an integer file descriptor only.
        if unsafe { libc::isatty(fd) } != 1 {
            continue;
        }
        // SAFETY: zeroed `libc::stat` filled by `fstat` on a valid stdio fd.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return Err(io::Error::new(
                io::Error::last_os_error().kind(),
                format!("cannot stat stdio tty fd {fd} for sandbox isolation"),
            ));
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFCHR {
            continue;
        }
        let (major, minor) = rdev_major_minor(st.st_rdev);
        if let Some(path) = resolve_stdio_console_tty(
            std::fs::read_link(format!("/proc/self/fd/{fd}")),
            major,
            minor,
            &read_uevent,
            &verify_char_dev,
        )? {
            push_console_path(&mut out, &path)?;
        }
    }
    if let Some(path) = resolve_controlling_console(
        crate::fsio::read_to_string(Path::new("/proc/self/stat")),
        &read_uevent,
        &verify_char_dev,
    )? {
        push_console_path(&mut out, &path)?;
    }
    Ok(out)
}

/// Refuses the effective user root (`euid` 0). A git child as root keeps the right to change the mounts of its own
/// namespace through exec, and Landlock does not stop `mount_setattr`, so it could take `noexec` off again
///. Any other user loses its rights in the namespace at the exec of git, as the mounts are `nosuid`.
fn not_root(euid: libc::uid_t) -> io::Result<()> {
    if euid == 0 {
        return Err(crate::fsio::other("frn runs as root, and a git child as root could undo its sandbox"));
    }
    Ok(())
}

/// The libraries that the loader `file` names. The loader gets the checks of `elf`, so also no library path of its
/// own, and it must need no loader of its own.
fn loader_needs(file: &File, path: &Path) -> io::Result<Vec<Vec<u8>>> {
    let own = elf(file, path)?;
    if own.interp.is_some() {
        return Err(crate::fsio::other_s(format!("{} names a loader of its own", path.display())));
    }
    Ok(own.needed)
}

/// Accepts a file of code only under `/usr`.
#[inline(never)]
fn system(path: &Path, what: &str) -> io::Result<()> {
    if path.starts_with(SYSTEM) {
        return Ok(());
    }
    Err(crate::fsio::other_s(format!(
        "{what} {} is not under {SYSTEM}, the one folder that can run code",
        path.display()
    )))
}

/// Adds to `code` each library that the loader maps for the names `needed`, and the libraries that those need, breadth
/// first. The loader looks for them in its own folder `dir`, as `elf` refuses a file that names a folder of its own.
/// Each must be a file that only root can change, under `/usr`.
#[inline(never)]
fn libraries(dir: &Path, needed: Vec<Vec<u8>>, code: &mut Vec<Code>) -> io::Result<()> {
    let mut queue = std::collections::VecDeque::from(needed);
    let mut seen: Vec<Vec<u8>> = Vec::new();
    while let Some(name) = queue.pop_front() {
        if seen.contains(&name) {
            continue;
        }
        let path = dir.join(OsStr::from_bytes(&name));
        seen.push(name);
        let named = |e: io::Error| crate::fsio::other_s(format!("the library {} of git: {e}", path.display()));
        let (real, file) = trusted(&path).map_err(named)?;
        system(&real, "the library").map_err(named)?;
        if code.iter().any(|c| c.path.as_bytes() == real.as_os_str().as_bytes()) {
            continue;
        }
        if code.len() >= MAX_CODE {
            return Err(crate::fsio::other_s(format!("git needs more than {MAX_CODE} files of code")));
        }
        queue.extend(elf(&file, &real).map_err(named)?.needed);
        code.push(Code::of(&real, file)?);
    }
    Ok(())
}

/// Writes `bytes` to the proc file `path` in one write, with syscalls only.
fn write_proc(path: &std::ffi::CStr, bytes: &[u8]) -> io::Result<()> {
    // SAFETY: `path` is a C string; the flags open a file for writing only.
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(last_error());
    }
    // SAFETY: `bytes` is live for the call, and `fd` is the descriptor opened above.
    let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
    let error = last_error();
    // SAFETY: `fd` is open and closed once here.
    unsafe { libc::close(fd) };
    if n != bytes.len() as isize {
        // An error kind needs no allocation, which is not safe after a fork.
        return Err(if n < 0 { error } else { io::ErrorKind::WriteZero.into() });
    }
    Ok(())
}

fn allow(rules: &OwnedFd, file: &File, access: u64) -> io::Result<()> {
    let attr = PathBeneath { allowed_access: access, parent_fd: file.as_raw_fd() };
    // SAFETY: `attr` is a live path-beneath attribute whose descriptor stays open for the call; flags 0.
    let rc = unsafe {
        libc::syscall(libc::SYS_landlock_add_rule, rules.as_raw_fd(), RULE_PATH_BENEATH, &raw const attr, 0u32)
    };
    if rc != 0 {
        return Err(last_error());
    }
    Ok(())
}

/// Why frn makes no sandbox in a user namespace that is not the first one.
const NOT_FIRST: &str = "frn runs in a user namespace that does not show the real owner of a file";

/// True for the map of the first user namespace, which maps each user id to itself (`/proc/self/uid_map`). Only there
/// does the owner 0 of a file prove the real root. In another namespace the id 0 can be another user, and Linux shows
/// an owner that the map does not hold as the overflow id, which can be 0 too. The check shows the
/// map only: a namespace that root makes can have the same map. The checks of `trusted` use the owner that Linux shows,
/// so they assume that the system files are on mounts with no ID mapping. On an idmapped mount, Linux shows the owner
/// through the map of the mount, and that owner can differ from the owner on the disk.
pub fn first_namespace(uid_map: &str) -> bool {
    let mut lines = uid_map.lines();
    match (lines.next(), lines.next()) {
        (Some(line), None) => line.split_whitespace().eq(["0", "0", "4294967295"]),
        _ => false,
    }
}

/// Opens `path` as a file that only root can change: a regular file that root owns and that no group or other user
/// can write, in folders of the same kind up to `/`. No other user can then put another file at that path. The rules
/// and the ELF read use the descriptor that frn checked.
fn trusted(path: &Path) -> io::Result<(PathBuf, File)> {
    let real = std::fs::canonicalize(path)?;
    // O_NONBLOCK, so a FIFO at the path cannot hold the open before the type check.
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&real)?;
    let root_only = |m: &Metadata| m.uid() == 0 && m.mode() & 0o022 == 0;
    let meta = file.metadata()?;
    if !meta.is_file() || !root_only(&meta) {
        return Err(crate::fsio::other_s(format!("{} is not a file that only root can change", real.display())));
    }
    for dir in real.ancestors().skip(1) {
        let meta = std::fs::symlink_metadata(dir)?;
        if !meta.is_dir() || !root_only(&meta) {
            return Err(crate::fsio::other_s(format!("{} is not a folder that only root can change", dir.display())));
        }
    }
    Ok((real, file))
}

/// The null device, the one file that git can write. Checked to be the character device 1:3.
fn dev_null() -> io::Result<File> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open("/dev/null")?;
    let meta = file.metadata()?;
    if !meta.file_type().is_char_device() || meta.rdev() != libc::makedev(1, 3) {
        return Err(crate::fsio::other("/dev/null is not the null device"));
    }
    Ok(file)
}

/// The parts of an ELF file that say what the loader maps with it.
struct Elf {
    /// The loader that Linux opens to start the file (its first PT_INTERP), or None for a static binary.
    interp: Option<PathBuf>,
    /// The names of the libraries that it needs (DT_NEEDED), in order.
    needed: Vec<Vec<u8>>,
}

/// Reads `Elf` by offset from the checked `file`, with the checks of Linux: a 64-bit little-endian executable or
/// shared object for this machine, a program header table of at most 64 KiB, and a loader path of 2 to 4096 bytes that
/// ends with NUL. frn also needs an absolute loader path: Linux would look for a relative one in the folder where git
/// starts. The dynamic section, of at most 64 KiB, can name at most 64 libraries, each a plain file name of
/// at most 255 bytes. A file with a library path of its own (DT_RPATH or DT_RUNPATH) is refused, as the loader would
/// look in a folder that frn does not check.
#[inline(never)]
fn elf(file: &File, path: &Path) -> io::Result<Elf> {
    let bad =
        |why: &str| crate::fsio::other_s(format!("{} is not an ELF file that frn can run: {why}", path.display()));
    let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
    let u32_at = |b: &[u8], at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let u64_at = |b: &[u8], at: usize| {
        let mut n = [0; 8];
        n.copy_from_slice(&b[at..at + 8]);
        u64::from_le_bytes(n)
    };
    let mut head = [0u8; 64];
    file.read_exact_at(&mut head, 0).map_err(|_| bad("it has no ELF header"))?;
    if head[..7] != *b"\x7fELF\x02\x01\x01" {
        return Err(bad("it is not a 64-bit little-endian ELF file"));
    }
    if !matches!(u16_at(&head, 0x10), 2 | 3) || u16_at(&head, 0x12) != MACHINE {
        return Err(bad("it is not a program for this machine"));
    }
    if u16_at(&head, 0x34) != 64 || u16_at(&head, 0x36) != 56 {
        return Err(bad("its header sizes are not those of ELF64"));
    }
    let size = usize::from(u16_at(&head, 0x38)) * 56;
    if size == 0 || size > 65536 {
        return Err(bad("its program header table is empty or too large"));
    }
    let mut table = vec![0u8; size];
    file.read_exact_at(&mut table, u64_at(&head, 0x20)).map_err(|_| bad("its program header table is cut short"))?;
    let phs = table.as_chunks::<56>().0;
    let interp = match phs.iter().find(|ph| u32_at(&ph[..], 0) == 3) {
        None => None,
        Some(ph) => {
            let len = u64_at(ph, 32);
            if !(2..=4096).contains(&len) {
                return Err(bad("its loader path has a bad length"));
            }
            let mut loader = vec![0u8; len as usize];
            file.read_exact_at(&mut loader, u64_at(ph, 8)).map_err(|_| bad("its loader path is cut short"))?;
            match loader.strip_suffix(b"\0") {
                Some(loader) if loader.starts_with(b"/") && !loader.contains(&0) => {
                    Some(OsStr::from_bytes(loader).into())
                }
                _ => return Err(bad("its loader path is not an absolute path that ends with NUL")),
            }
        }
    };
    let Some(dynamic) = phs.iter().find(|ph| u32_at(&ph[..], 0) == 2) else {
        return Ok(Elf { interp, needed: Vec::new() });
    };
    let size = u64_at(dynamic, 32);
    if size % 16 != 0 || size > 65536 {
        return Err(bad("its dynamic section has a bad size"));
    }
    let mut entries = vec![0u8; size as usize];
    file.read_exact_at(&mut entries, u64_at(dynamic, 8)).map_err(|_| bad("its dynamic section is cut short"))?;
    let (mut names, mut strtab, mut strsz) = (Vec::new(), None, None);
    for entry in entries.as_chunks::<16>().0 {
        let value = u64_at(entry, 8);
        match u64_at(entry, 0) {
            0 => break,
            1 => names.push(value),
            5 => strtab = Some(value),
            10 => strsz = Some(value),
            15 | 29 => return Err(bad("it has a library path of its own")),
            _ => {}
        }
    }
    if names.len() > MAX_CODE {
        return Err(bad("it names too many libraries"));
    }
    if names.is_empty() {
        return Ok(Elf { interp, needed: Vec::new() });
    }
    let (Some(strtab), Some(strsz)) = (strtab, strsz) else {
        return Err(bad("it names libraries but has no string table"));
    };
    // DT_STRTAB is an address: the PT_LOAD segment that holds the table gives its offset in the file.
    let table_at = phs
        .iter()
        .filter(|ph| u32_at(&ph[..], 0) == 1)
        .find_map(|ph| {
            let (offset, vaddr, filesz) = (u64_at(ph, 8), u64_at(ph, 16), u64_at(ph, 32));
            let inside = strtab >= vaddr && strtab.checked_add(strsz)? <= vaddr.checked_add(filesz)?;
            if inside { offset.checked_add(strtab - vaddr) } else { None }
        })
        .ok_or_else(|| bad("its string table is not in the file"))?;
    let mut needed = Vec::with_capacity(names.len());
    for at in names {
        let start = table_at.checked_add(at).filter(|_| at < strsz);
        let start = start.ok_or_else(|| bad("a library name is outside its string table"))?;
        let mut name = vec![0u8; (strsz - at).min(256) as usize];
        file.read_exact_at(&mut name, start).map_err(|_| bad("a library name is cut short"))?;
        let end = name.iter().position(|&b| b == 0).ok_or_else(|| bad("a library name is too long"))?;
        name.truncate(end);
        if name.is_empty() || name.contains(&b'/') || name == b"." || name == b".." {
            return Err(bad("a library name is not a plain file name"));
        }
        needed.push(name);
    }
    Ok(Elf { interp, needed })
}

/// True when `FRN_SANDBOX_STRICT=1` says that this host must run the sandbox and its fixtures.
#[cfg(test)]
pub fn strict() -> bool {
    std::env::var_os("FRN_SANDBOX_STRICT").is_some_and(|v| v == "1")
}

/// The sandbox of `program` for a test. Where it can work (the program is there, Landlock ABI 3 or later), a failure
/// to make it fails the test, so a run cannot pass without the checks. A host that makes no unprivileged
/// user and mount namespace cannot run it, and the test then says that it did not run, unless `strict` says that the
/// host must run it: then each lack fails the test. Two more lacks of the run come from the product
/// checks themselves, and the skip names them: frn as root (`not_root`), and a user namespace that is not the first
/// one, such as the one of the package check (`first_namespace`). The App tests then check the fallback. The strict
/// run outside such a namespace still needs the real owner.
#[cfg(test)]
pub fn required(program: &str) -> Option<Arc<Sandbox>> {
    let lack = match Sandbox::for_program(Path::new(program)) {
        Ok(sandbox) => match namespaces(&sandbox) {
            Ok(()) => return Some(Arc::new(sandbox)),
            Err(e) => format!("this host makes no user and mount namespace for it: {e}"),
        },
        // SAFETY: geteuid only reads the id of this process.
        Err(e) if not_root(unsafe { libc::geteuid() }).is_err() => format!("frn refuses root: {e}"),
        Err(e) if e.to_string() == NOT_FIRST => e.to_string(),
        Err(e) => {
            let abi = abi();
            assert!(!(Path::new(program).exists() && abi >= MIN_ABI), "the sandbox must work here: {e}");
            format!("{e}, Landlock ABI {abi}")
        }
    };
    assert!(!strict(), "FRN_SANDBOX_STRICT=1, so the sandbox must work here: {lack}");
    eprintln!("no sandbox for {program} ({lack}): this test did not run");
    None
}

/// Starts `/usr/bin/true` in the namespace of `namespace`, to show that this host can make it.
#[cfg(test)]
fn namespaces(sandbox: &Sandbox) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    let maps = sandbox.maps.clone();
    let mut probe = std::process::Command::new("/usr/bin/true");
    // SAFETY: `namespace` makes only syscalls and allocates nothing.
    unsafe { probe.pre_exec(move || namespace(&maps)) };
    let status = probe.status()?;
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("the probe ended with {status}"))) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    fn sandboxed(program: &Path, sandbox: &Arc<Sandbox>) -> Command {
        let mut cmd = Command::new(program);
        let sandbox = sandbox.clone();
        // SAFETY: `enter` makes only the close_range, prctl and Landlock syscalls.
        unsafe { cmd.pre_exec(move || sandbox.enter()) };
        cmd
    }

    /// A new private folder for one test, next to the test binary, so its files can run as programs also on a host whose
    /// temp folder is `noexec`. `create` fails on a path that is there, so the folder holds only what the test puts in
    /// it, also when another run in another PID namespace has the same process id.
    fn temp(name: &str) -> PathBuf {
        use std::os::unix::fs::DirBuilderExt;
        let exe = std::env::current_exe().unwrap();
        let mut n = 0u32;
        loop {
            let dir = exe.with_file_name(format!("frn-sandbox-{name}-{}-{n}", std::process::id()));
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return dir,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
                Err(e) => panic!("{}: {e}", dir.display()),
            }
        }
    }

    /// An ELF64 shared object for this machine: one PT_LOAD of the whole file at address 0, and a PT_DYNAMIC with the
    /// entries `tags`, then DT_STRTAB and DT_STRSZ for the string table `strings`, then DT_NULL.
    fn fake_elf(tags: &[(u64, u64)], strings: &[u8]) -> Vec<u8> {
        fn put(f: &mut [u8], at: usize, bytes: &[u8]) {
            f[at..at + bytes.len()].copy_from_slice(bytes);
        }
        let (dyn_at, dyn_len) = (64 + 2 * 56, 16 * (tags.len() + 3));
        let str_at = dyn_at + dyn_len;
        let total = str_at + strings.len();
        let mut f = vec![0u8; total];
        put(&mut f, 0, b"\x7fELF\x02\x01\x01");
        put(&mut f, 0x10, &3u16.to_le_bytes());
        put(&mut f, 0x12, &MACHINE.to_le_bytes());
        put(&mut f, 0x20, &64u64.to_le_bytes());
        put(&mut f, 0x34, &64u16.to_le_bytes());
        put(&mut f, 0x36, &56u16.to_le_bytes());
        put(&mut f, 0x38, &2u16.to_le_bytes());
        put(&mut f, 64, &1u32.to_le_bytes());
        put(&mut f, 64 + 32, &(total as u64).to_le_bytes());
        put(&mut f, 120, &2u32.to_le_bytes());
        put(&mut f, 120 + 8, &(dyn_at as u64).to_le_bytes());
        put(&mut f, 120 + 32, &(dyn_len as u64).to_le_bytes());
        let all = tags.iter().copied().chain([(5, str_at as u64), (10, strings.len() as u64), (0, 0)]);
        for (i, (tag, value)) in all.enumerate() {
            put(&mut f, dyn_at + 16 * i, &tag.to_le_bytes());
            put(&mut f, dyn_at + 16 * i + 8, &value.to_le_bytes());
        }
        put(&mut f, str_at, strings);
        f
    }

    #[test]
    fn the_elf_reader_gives_the_libraries_and_refuses_a_library_path_or_a_name_with_a_folder() {
        // the loader looks for a library in a folder that a file names (DT_RUNPATH), or at a path that
        // a name gives. frn checks no such folder, so it refuses both.
        let dir = temp("elf");
        let read = |tags: &[(u64, u64)], strings: &[u8]| {
            let path = dir.join("lib.so");
            std::fs::write(&path, fake_elf(tags, strings)).unwrap();
            elf(&File::open(&path).unwrap(), &path).map(|e| e.needed).map_err(|e| e.to_string())
        };
        let two = read(&[(1, 1), (1, 11)], b"\0libz.so.1\0libc.so.6\0");
        assert_eq!(two, Ok(vec![b"libz.so.1".to_vec(), b"libc.so.6".to_vec()]));
        let runpath = read(&[(1, 1), (29, 1)], b"\0libz.so.1\0").unwrap_err();
        assert!(runpath.contains("a library path of its own"), "{runpath}");
        let folder = read(&[(1, 1)], b"\0../x.so\0").unwrap_err();
        assert!(folder.contains("not a plain file name"), "{folder}");
        let _ = std::fs::remove_dir_all(&dir);
        if Path::new(GIT).exists() {
            let git = elf(&File::open(GIT).unwrap(), Path::new(GIT)).unwrap();
            assert!(git.interp.is_some() && git.needed.iter().any(|n| n == b"libc.so.6"), "{:?}", git.needed);
        }
    }

    #[test]
    fn the_loader_gets_the_checks_of_git_and_its_libraries_go_in_too() {
        // a library that only the loader names needs a mount with exec too, and a loader with a
        // library path of its own is refused like git.
        let dir = temp("loader");
        let read = |tags: &[(u64, u64)], strings: &[u8]| {
            let path = dir.join("ld.so");
            std::fs::write(&path, fake_elf(tags, strings)).unwrap();
            loader_needs(&File::open(&path).unwrap(), &path).map_err(|e| e.to_string())
        };
        assert_eq!(read(&[(1, 1)], b"\0libextra.so.1\0"), Ok(vec![b"libextra.so.1".to_vec()]));
        assert_eq!(read(&[], b"\0"), Ok(Vec::new()));
        let runpath = read(&[(1, 1), (15, 1)], b"\0libz.so.1\0").unwrap_err();
        assert!(runpath.contains("a library path of its own"), "{runpath}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frn_as_root_makes_no_sandbox() {
        // root keeps the right to change the mounts of the namespace, so `noexec` would not hold.
        let root = not_root(0).unwrap_err().to_string();
        assert_eq!(root, "frn runs as root, and a git child as root could undo its sandbox");
        assert!(not_root(1000).is_ok());
    }

    #[test]
    fn the_loader_in_the_sandbox_maps_only_git_its_loader_and_their_libraries() {
        // exec stays only on a bind of each checked file of code, not on its folder. So the loader in
        // the sandbox maps git and its libraries, and refuses another program or library of the same folders.
        let Some(sandbox) = required(GIT) else { return };
        let git = elf(&File::open(GIT).unwrap(), Path::new(GIT)).unwrap();
        let loader = std::fs::canonicalize(git.interp.unwrap()).unwrap();
        let has = |s: &Sandbox, p: &Path| s.code.iter().any(|c| c.path.as_bytes() == p.as_os_str().as_bytes());
        let other = ["libcap.so.2", "libm.so.6", "libacl.so.1"]
            .iter()
            .filter_map(|n| std::fs::canonicalize(loader.with_file_name(n)).ok())
            .find(|p| !has(&sandbox, p))
            .expect("a library that git does not need");
        let list = sandboxed(&loader, &sandbox).args(["--list", GIT]).output().unwrap();
        assert!(list.status.success() && String::from_utf8_lossy(&list.stdout).contains("libc.so.6"), "{list:?}");
        // /usr/bin/true is in the folder of git, where the folder binds of r5 kept exec.
        let free = Command::new(&loader).arg("/usr/bin/true").output().unwrap();
        assert!(free.status.success(), "control: {free:?}");
        let caged = sandboxed(&loader, &sandbox).arg("/usr/bin/true").output().unwrap();
        let err = String::from_utf8_lossy(&caged.stderr);
        assert!(!caged.status.success() && err.contains("failed to map segment"), "{caged:?}");
        let preload = |cmd: &mut Command| cmd.arg("--preload").arg(&other).args([GIT, "--version"]).output().unwrap();
        let free = preload(&mut Command::new(&loader));
        assert!(free.status.success() && free.stderr.is_empty(), "control: {free:?}");
        let caged = preload(&mut sandboxed(&loader, &sandbox));
        let err = String::from_utf8_lossy(&caged.stderr);
        assert!(caged.stdout.starts_with(b"git version") && err.contains("cannot be preloaded"), "{caged:?}");
        // The mounts in a sandbox: exec only on one mount for each file of code, at its own path, and noexec on every
        // other mount. `cat` is the program here, as git prints no file as it is.
        let Some(cat) = required("/usr/bin/cat") else { return };
        let out = sandboxed(cat.program(), &cat).arg("/proc/self/mountinfo").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let info = String::from_utf8(out.stdout).unwrap();
        let mut exec: Vec<&str> = info
            .lines()
            .map(|line| line.split(' ').collect::<Vec<_>>())
            .filter(|f| !f[5].split(',').any(|o| o == "noexec"))
            .map(|f| f[4])
            .collect();
        let mut want: Vec<&str> = cat.code.iter().map(|c| c.path.to_str().unwrap()).collect();
        exec.sort();
        want.sort();
        assert_eq!(exec, want, "{info}");
    }

    #[test]
    fn the_git_sandbox_runs_git_but_no_other_program_and_writes_nothing() {
        let Some(sandbox) = required(GIT) else { return };
        let out = sandboxed(sandbox.program(), &sandbox).arg("--version").output().expect("git runs");
        assert!(out.status.success() && out.stdout.starts_with(b"git version"), "{out:?}");

        let shell = sandboxed(Path::new("/bin/sh"), &sandbox).args(["-c", "true"]).status();
        assert_eq!(shell.map_err(|e| e.kind()).err(), Some(io::ErrorKind::PermissionDenied), "sh must not start");

        let dir = temp("init");
        let init = sandboxed(sandbox.program(), &sandbox).args(["init", "-q"]).current_dir(&dir).output().unwrap();
        assert!(!init.status.success(), "git cannot write a repo in the sandbox");
        assert!(!dir.join(".git").join("HEAD").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_in_the_sandbox_cannot_start_a_program_and_says_that_the_kernel_refused() {
        // the parent sees the refused start in the report of git, not in a file that the program would
        // make. The control: with no sandbox, the same alias runs `true`, and git ends with 0.
        let Some(sandbox) = required(GIT) else { return };
        let alias = ["-c", "alias.x=!true", "x"];
        let free = Command::new(sandbox.program()).args(alias).current_dir("/").output().unwrap();
        assert!(free.status.success(), "{free:?}");
        let caged = sandboxed(sandbox.program(), &sandbox).args(alias).current_dir("/").output().unwrap();
        let err = String::from_utf8_lossy(&caged.stderr);
        assert!(!caged.status.success() && err.contains("cannot exec 'true': Permission denied"), "{caged:?}");
    }

    #[test]
    fn the_loader_in_the_sandbox_cannot_run_a_program_from_another_folder() {
        // Landlock lets the loader start, and the loader can map a file as code. The noexec mounts of the
        // namespace stop that for every file outside the folders of git and its loader, such as a program in a repo.
        let Some(sandbox) = required(GIT) else { return };
        let git = File::open(GIT).unwrap();
        let loader = std::fs::canonicalize(elf(&git, Path::new(GIT)).unwrap().interp.unwrap()).unwrap();
        let dir = temp("loader");
        let copy = dir.join("true");
        std::fs::copy("/usr/bin/true", &copy).unwrap();
        let free = Command::new(&loader).arg(&copy).output().unwrap();
        assert!(free.status.success(), "control: the loader runs the copy: {free:?}");
        let caged = sandboxed(&loader, &sandbox).arg(&copy).output().unwrap();
        let err = String::from_utf8_lossy(&caged.stderr);
        assert!(!caged.status.success() && err.contains("failed to map segment"), "{caged:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_map_of_the_first_user_namespace_shows_the_real_owner_of_a_file() {
        // in another namespace the owner 0 can be another user or the overflow id.
        assert!(first_namespace("         0          0 4294967295\n"));
        for map in ["0 1000 1\n", "1000 1000 1\n", "0 0 4294967294\n", "0 0 1\n1 1 4294967294\n", "", "0 0\n"] {
            assert!(!first_namespace(map), "{map:?}");
        }
    }

    #[test]
    fn a_program_in_the_sandbox_has_no_capability_and_each_mount_is_nosuid() {
        // the mounts are `nosuid`, so a file capability cannot keep a capability of the new
        // namespace through exec. Every mount but those of the code files is `noexec` too.
        let Some(sandbox) = required("/usr/bin/cat") else { return };
        let out = sandboxed(sandbox.program(), &sandbox).args(["/proc/self/status", "/proc/self/mountinfo"]).output();
        let out = out.unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(out.status.success(), "{text}");
        for cap in ["CapPrm", "CapEff", "CapAmb"] {
            let line = text.lines().find(|l| l.starts_with(&format!("{cap}:"))).unwrap_or_default();
            assert_eq!(line.split_whitespace().nth(1), Some("0000000000000000"), "{line}");
        }
        let code: Vec<&[u8]> = sandbox.code.iter().map(|c| c.path.to_bytes()).collect();
        let mounts: Vec<Vec<&str>> = text
            .lines()
            .map(|l| l.split(' ').collect::<Vec<_>>())
            .filter(|f| f.len() > 6 && f.contains(&"-"))
            .collect();
        assert!(mounts.len() > code.len(), "{text}");
        for f in &mounts {
            let opts: Vec<&str> = f[5].split(',').collect();
            assert!(opts.contains(&"nosuid"), "{f:?}");
            assert!(opts.contains(&"ro"), "N8: Read-mode mounts must be read-only: {f:?}");
            assert_eq!(opts.contains(&"noexec"), !code.contains(&f[4].as_bytes()), "{f:?}");
        }
    }

    #[test]
    fn a_sandboxed_program_keeps_no_descriptor_but_stdin_stdout_and_stderr() {
        // a file that frn got open for writing does not reach the sandbox. `ls` lists its own
        // descriptors; the control without the sandbox sees the open file.
        let Some(sandbox) = required("/usr/bin/ls") else { return };
        let dir = temp("fds");
        let file = std::fs::File::create(dir.join("open")).unwrap();
        // SAFETY: F_DUPFD makes a new descriptor, without close-on-exec, at 70 or above. It is closed below.
        let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 70) };
        assert!(fd >= 70);
        // Each listing must work and show stdin, stdout and stderr, so a child that fails to list gives no pass.
        let list = |cmd: &mut Command| {
            let out = cmd.arg("/proc/self/fd").output().unwrap();
            let list = String::from_utf8(out.stdout).unwrap();
            assert!(out.status.success() && ["0", "1", "2"].iter().all(|n| list.lines().any(|l| l == *n)), "{list}");
            list
        };
        let free = list(&mut Command::new("/usr/bin/ls"));
        let caged = list(&mut sandboxed(sandbox.program(), &sandbox));
        // SAFETY: `fd` is the descriptor that fcntl made above, and nothing else uses it.
        unsafe { libc::close(fd) };
        let has = |list: &str| list.lines().any(|n| n == fd.to_string());
        assert!(has(&free), "control: {free}");
        assert!(!has(&caged), "{caged}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_script_or_a_file_that_the_user_can_change_is_not_a_program_for_the_sandbox() {
        let dir = temp("script");
        let script = dir.join("git");
        std::fs::write(&script, "#!/bin/sh\nexec /usr/bin/git \"$@\"\n").unwrap();
        assert!(elf(&File::open(&script).unwrap(), &script).is_err());
        // The temp folder and the file belong to the user, so another file could take that path.
        assert!(trusted(&script).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn net_ifaces(net_dev: &str) -> Vec<&str> {
        net_dev.lines().skip(2).filter_map(|line| line.split_once(':').map(|(name, _)| name.trim())).collect()
    }

    fn parse_stat_ids(stat: &str) -> (i32, i32, i32, i32) {
        let pid: i32 = stat.split_whitespace().next().unwrap().parse().unwrap();
        let tail = stat.rsplit_once(") ").unwrap().1;
        let fields: Vec<&str> = tail.split_whitespace().collect();
        // After ") ": [0]=state, [1]=ppid, [2]=pgrp, [3]=session, [4]=tty_nr.
        (pid, fields[2].parse().unwrap(), fields[3].parse().unwrap(), fields[4].parse().unwrap())
    }

    #[test]
    fn read_sandbox_isolates_network_namespace_to_loopback_only() {
        let Some(cat) = required("/usr/bin/cat") else { return };
        let Some(git) = required(GIT) else { return };
        for own_group in [false, true] {
            let mut cmd = sandboxed(cat.program(), &cat);
            if own_group {
                cmd.process_group(0);
            }
            let out = cmd.arg("/proc/self/net/dev").output().unwrap();
            assert!(out.status.success(), "own_group={own_group}: {out:?}");
            let text = String::from_utf8(out.stdout).unwrap();
            assert_eq!(net_ifaces(&text), ["lo"], "own_group={own_group}: {text}");
        }
        // Also verify a live Read-mode git child (with process_group(0)) sees only `lo`.
        let mut cmd = sandboxed(git.program(), &git);
        cmd.args(["hash-object", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .process_group(0);
        let mut child = cmd.spawn().expect("spawn sandboxed git");
        let net_dev = std::fs::read_to_string(format!("/proc/{}/net/dev", child.id())).expect("read child net/dev");
        drop(child.stdin.take());
        let out = child.wait_with_output().expect("reap sandboxed git");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(net_ifaces(&net_dev), ["lo"], "{net_dev}");
    }

    #[test]
    fn read_sandbox_detaches_controlling_tty_and_allows_signal_group() {
        let Some(git) = required(GIT) else { return };
        let Some(cat) = required("/usr/bin/cat") else { return };

        // 1. Inside a child session with a real PTY controlling terminal, verify the unsandboxed control can open
        //    `/dev/tty`, whereas Read-mode sandboxed git (with and without `process_group(0)`) fails with `ENXIO`
        //    ("No such device or address") and reports `tty_nr == 0`, `pgrp == pid`, `session == pid`.
        // SAFETY: posix_openpt/grantpt/unlockpt/ioctl create a fresh PTY pair for this test.
        let master_fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
        assert!(master_fd >= 0, "posix_openpt: {}", last_error());
        // SAFETY: `master_fd` is an open owned pty master descriptor.
        let master = unsafe { OwnedFd::from_raw_fd(master_fd) };
        let mut pty_num: libc::c_uint = 0;
        // SAFETY: valid master pty fd and live c_uint out-pointer for TIOCGPTN.
        assert_eq!(unsafe { libc::grantpt(master.as_raw_fd()) }, 0);
        assert_eq!(unsafe { libc::unlockpt(master.as_raw_fd()) }, 0);
        assert_eq!(unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCGPTN, &raw mut pty_num) }, 0);
        let slave_path = CString::new(format!("/dev/pts/{pty_num}")).unwrap();

        let ticket_helper = crate::kill::Ticket::take();
        assert!(ticket_helper.kept());
        // SAFETY: test forks a single-purpose child that establishes a controlling PTY and spawns sandboxed children.
        let helper_pid = unsafe { libc::fork() };
        assert!(helper_pid >= 0, "fork: {}", last_error());
        if helper_pid == 0 {
            let code = (|| -> i32 {
                // SAFETY: new child creates its own session and acquires the slave PTY as controlling terminal.
                if unsafe { libc::setsid() } < 0 {
                    return 2;
                }
                let sfd = unsafe { libc::open(slave_path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
                if sfd < 0 {
                    return 3;
                }
                if unsafe { libc::ioctl(sfd, libc::TIOCSCTTY, 0 as libc::c_int) } != 0 {
                    return 4;
                }
                // Control: this session holds a real controlling terminal, so opening `/dev/tty` succeeds.
                let ctrl =
                    unsafe { libc::open(c"/dev/tty".as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
                if ctrl < 0 {
                    return 5;
                }
                unsafe { libc::close(ctrl) };
                for own_group in [false, true] {
                    let mut cmd = sandboxed(git.program(), &git);
                    if own_group {
                        cmd.process_group(0);
                    }
                    let Ok(out) = cmd
                        .env("LC_ALL", "C")
                        .args(["-C", "/", "config", "--file", "/dev/tty", "--list"])
                        .stdin(std::process::Stdio::null())
                        .output()
                    else {
                        return if own_group { 6 } else { 7 };
                    };
                    let err = String::from_utf8_lossy(&out.stderr);
                    if out.status.success() || !err.contains("No such device or address") {
                        return if own_group { 8 } else { 9 };
                    }
                }
                let mut cmd = sandboxed(cat.program(), &cat);
                cmd.process_group(0);
                let Ok(stat_out) = cmd.arg("/proc/self/stat").output() else { return 10 };
                if !stat_out.status.success() {
                    return 11;
                }
                let stat = String::from_utf8_lossy(&stat_out.stdout);
                let (pid, pgrp, sid, tty_nr) = parse_stat_ids(&stat);
                if pgrp != pid || sid != pid || tty_nr != 0 {
                    return 12;
                }
                0
            })();
            // SAFETY: `_exit` terminates the forked helper without running parent destructors.
            unsafe { libc::_exit(code) };
        }
        let mut status: libc::c_int = 0;
        loop {
            // SAFETY: reaps only this test's exact `helper_pid`.
            let r = unsafe { libc::waitpid(helper_pid, &raw mut status, 0) };
            if r == helper_pid {
                break;
            }
            assert_eq!(last_error().kind(), io::ErrorKind::Interrupted);
        }
        drop(master);
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, "helper status={status:#x}");

        // 2. Verify `kill::signal_group` still terminates a Read-mode sandboxed git child cleanly (`pgid == pid`).
        let ticket = crate::kill::Ticket::take();
        assert!(ticket.kept());
        let deadline = crate::git::Deadline::after(std::time::Duration::from_secs(10)).unwrap();
        let mut cmd = crate::git::command(&git, Path::new("/"), deadline);
        cmd.args(["hash-object", "--stdin"]).stdin(crate::spawn::Stdio::piped());
        let mut child = crate::git::spawn(&mut cmd).expect("spawn read-mode git");
        let pid = child.id() as i32;
        let mut owned = ticket.own(child.id());
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("read child stat");
        let (spid, pgrp, sid, tty_nr) = parse_stat_ids(&stat);
        assert_eq!((spid, pgrp, sid, tty_nr), (pid, pid, pid, 0), "{stat}");
        crate::kill::signal_group(&mut owned, libc::SIGKILL).expect("signal_group terminates sandboxed git");
        let exit = child.wait().expect("reap signaled git");
        owned.lose();
        assert_eq!(exit.signal(), Some(libc::SIGKILL), "{exit:?}");
    }

    #[test]
    fn p9_sandboxed_git_cannot_open_or_read_pty_slave() {
        use std::io::{Read, Write};
        assert!(is_console_tty_path(Path::new("/dev/tty1")));
        assert!(is_console_tty_path(Path::new("/dev/ttyS0")));
        assert!(!is_console_tty_path(Path::new("/dev/pts/0")));
        assert!(!is_console_tty_path(Path::new("/dev/null")));
        assert!(!is_console_tty_path(Path::new("/dev/zero")));
        assert!(!is_console_tty_path(Path::new("/dev/full")));
        assert!(!is_console_tty_path(Path::new("/dev/random")));
        assert!(!is_console_tty_path(Path::new("/dev/urandom")));
        assert!(!is_console_tty_path(Path::new("/tmp/tty1")));

        let Some(git) = required(GIT) else { return };
        // Create a real PTY pair so the test works both interactively and headless.
        // SAFETY: posix_openpt/grantpt/unlockpt/ioctl create a fresh PTY pair for this test.
        let master_fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
        assert!(master_fd >= 0, "posix_openpt: {}", last_error());
        // SAFETY: `master_fd` is an open owned descriptor.
        let mut master = unsafe { File::from_raw_fd(master_fd) };
        let mut pty_num: libc::c_uint = 0;
        // SAFETY: valid master pty fd and live c_uint out-pointer for TIOCGPTN.
        assert_eq!(unsafe { libc::grantpt(master.as_raw_fd()) }, 0);
        assert_eq!(unsafe { libc::unlockpt(master.as_raw_fd()) }, 0);
        assert_eq!(unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCGPTN, &raw mut pty_num) }, 0);
        let slave_path = format!("/dev/pts/{pty_num}");
        let mut slave = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(&slave_path)
            .unwrap();
        // Put raw bytes into the PTY master; sandboxed git MUST fail promptly without consuming a single byte.
        let sentinel = b"frn-ctrl-q-sentinel\n";
        master.write_all(sentinel).unwrap();

        let deadline = crate::git::Deadline::after(std::time::Duration::from_secs(5)).unwrap();
        let mut cmd = crate::git::command(&git, Path::new("/"), deadline);
        cmd.env("LC_ALL", "C")
            .args(["-c", "protocol.allow=never", "config", "-f", &slave_path, "-l"])
            .stdin(crate::spawn::Stdio::null())
            .stdout(crate::spawn::Stdio::piped())
            .stderr(crate::spawn::Stdio::piped());
        let started = std::time::Instant::now();
        let child = crate::git::spawn(&mut cmd).expect("spawn sandboxed git");
        let out = child.wait_with_output().expect("wait sandboxed git");
        assert!(started.elapsed() < std::time::Duration::from_secs(3), "git stalled on PTY: {:?}", started.elapsed());
        assert!(!out.status.success(), "sandboxed git must not open {slave_path}: {out:?}");
        assert!(out.stdout.is_empty(), "sandboxed git must not read PTY data: {out:?}");

        // Confirm every sentinel byte is still untouched on the slave fd.
        let mut got = [0u8; 64];
        let n = slave.read(&mut got).expect("read sentinel from slave");
        assert!(got[..n].starts_with(b"frn-ctrl-q-sentinel"), "PTY bytes were stolen: {:?}", &got[..n]);
    }

    #[test]
    fn read_sandbox_isolates_ipc_and_blocks_chmod_on_ro_mounts() {
        let Some(cat) = required("/usr/bin/cat") else { return };
        let Some(chmod) = required("/usr/bin/chmod") else { return };
        // 1. Verify IPC namespace is isolated from the host.
        let host_ipc = std::fs::read_link("/proc/self/ns/ipc").unwrap();
        let mut cmd = sandboxed(cat.program(), &cat);
        let child = cmd
            .arg("/proc/self/mountinfo")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let info = String::from_utf8(out.stdout).unwrap();
        if Path::new("/dev/pts").exists() {
            assert!(
                info.lines().any(|l| {
                    let f: Vec<&str> = l.split(' ').collect();
                    f.get(4) == Some(&"/dev/pts") && l.contains(" - tmpfs tmpfs ")
                }),
                "P9: /dev/pts must be shadowed by tmpfs:\n{info}"
            );
        }
        let Some(git) = required(GIT) else { return };
        let mut gcmd = sandboxed(git.program(), &git);
        let mut gchild = gcmd
            .args(["hash-object", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let child_ipc = std::fs::read_link(format!("/proc/{}/ns/ipc", gchild.id())).unwrap();
        drop(gchild.stdin.take());
        let gout = gchild.wait_with_output().unwrap();
        assert!(gout.status.success(), "{gout:?}");
        assert_ne!(child_ipc, host_ipc, "N8: sandboxed child must run in its own IPC namespace");

        // 2. Verify Read-mode mounts reject chmod with EROFS ("Read-only file system").
        let dir = temp("n8-ro");
        let target = dir.join("probe.txt");
        std::fs::write(&target, "hi\n").unwrap();
        let out = sandboxed(chmod.program(), &chmod).env("LC_ALL", "C").args(["0600"]).arg(&target).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains("Read-only file system"),
            "N8: chmod in Read-mode sandbox must fail with EROFS: {out:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_stat_tty_nr_and_uevent_devname() {
        // Standard comm + /dev/tty1 (major 4, minor 1 => (4 << 8) | 1 = 1025).
        assert_eq!(parse_stat_tty_nr("1234 (frn) S 100 1234 1234 1025 1234 4194304"), Some((4, 1)));
        // comm containing spaces and multiple `)` characters + /dev/ttyS0 (major 4, minor 64 => 1088).
        assert_eq!(parse_stat_tty_nr("42 (weird (app) ) with spaces) R 1 42 42 1088 42 0"), Some((4, 64)));
        // No controlling tty (tty_nr == 0).
        assert_eq!(parse_stat_tty_nr("99 (bg) S 1 99 99 0 -1 0"), None);
        // Large minor (>255): major 136, minor 300 (0x12c) => 0x2c | (136 << 8) | (0x100 << 12) = 0x0010_882c.
        let encoded = 0x2cu32 | (136u32 << 8) | (0x100u32 << 12);
        assert_eq!(parse_stat_tty_nr(&format!("7 (x) S 1 7 7 {encoded} 7")), Some((136, 300)));
        // High bit set (Linux prints 32-bit tty_nr as signed %d): major 4, minor 0x80001.
        let neg = (1u32 | (4u32 << 8) | (0x80000u32 << 12)) as i32;
        assert!(neg < 0);
        assert_eq!(parse_stat_tty_nr(&format!("8 (x) S 1 8 8 {neg} 8")), Some((4, 0x80001)));

        // uevent DEVNAME parsing & traversal/safety rejections.
        assert_eq!(parse_uevent_devname("MAJOR=4\nMINOR=1\nDEVNAME=tty1\n"), Some(PathBuf::from("/dev/tty1")));
        assert_eq!(parse_uevent_devname("DEVNAME=ttyS0\n"), Some(PathBuf::from("/dev/ttyS0")));
        assert_eq!(parse_uevent_devname("DEVNAME=pts/3\n"), Some(PathBuf::from("/dev/pts/3")));
        assert_eq!(parse_uevent_devname("DEVNAME=../etc/passwd\n"), None);
        assert_eq!(parse_uevent_devname("DEVNAME=/etc/passwd\n"), None);
        assert_eq!(parse_uevent_devname("DEVNAME=\n"), None);

        assert!(is_console_tty_path(Path::new("/dev/tty1")));
        assert!(is_console_tty_path(Path::new("/dev/ttyS0")));
        assert!(!is_console_tty_path(Path::new("/dev/pts/3")));
        assert!(!is_console_tty_path(Path::new("/dev/null")));
        assert!(!is_console_tty_path(Path::new("/dev/urandom")));
        assert!(!is_console_tty_path(Path::new("/tmp/tty1")));

        // Fail-closed console resolution checks:
        let no_uevent = |_, _| Err(io::Error::from_raw_os_error(libc::ENOENT));
        let never_dev = |_: &Path, _: (u32, u32)| false;
        // 1. No controlling tty (tty_nr == 0) -> Ok(None).
        assert_eq!(
            resolve_controlling_console(Ok("99 (bg) S 1 99 99 0 -1 0".into()), &no_uevent, &never_dev).unwrap(),
            None
        );
        // 2. Unix98 PTS slave (major 136..=143) -> Ok(None) even if sysfs uevent fails (covered by /dev/pts tmpfs).
        let pts_nr = (136u32 << 8) | 3;
        assert_eq!(
            resolve_controlling_console(Ok(format!("10 (sh) S 1 10 10 {pts_nr} 10")), &no_uevent, &never_dev).unwrap(),
            None
        );
        // 3. Physical serial tty (major 4, minor 64) with failing sysfs uevent -> MUST FAIL CLOSED (Err).
        let serial_err =
            resolve_controlling_console(Ok("10 (frn) S 1 10 10 1088 10".into()), &no_uevent, &never_dev).unwrap_err();
        assert!(serial_err.to_string().contains("4:64"), "{serial_err}");
        // 4. Physical serial tty with valid uevent + verified S_ISCHR rdev -> Ok(Some("/dev/ttyS0")).
        assert_eq!(
            resolve_controlling_console(
                Ok("10 (frn) S 1 10 10 1088 10".into()),
                &|_, _| Ok("DEVNAME=ttyS0\n".into()),
                &|p, d| p == Path::new("/dev/ttyS0") && d == (4, 64),
            )
            .unwrap(),
            Some(PathBuf::from("/dev/ttyS0"))
        );
        // 5. Physical serial tty whose uevent resolves to /dev/pts or unverified rdev -> MUST FAIL CLOSED.
        assert!(
            resolve_controlling_console(
                Ok("10 (frn) S 1 10 10 1088 10".into()),
                &|_, _| Ok("DEVNAME=pts/0\n".into()),
                &|_, _| true,
            )
            .is_err()
        );
        assert!(
            resolve_controlling_console(
                Ok("10 (frn) S 1 10 10 1088 10".into()),
                &|_, _| Ok("DEVNAME=ttyS0\n".into()),
                &never_dev,
            )
            .is_err()
        );
        // 6. Linux VT (major 4, minor 1) with failing uevent uses verified /dev/tty1 fallback, else fails closed.
        assert_eq!(
            resolve_controlling_console(Ok("10 (frn) S 1 10 10 1025 10".into()), &no_uevent, &|p, d| {
                p == Path::new("/dev/tty1") && d == (4, 1)
            })
            .unwrap(),
            Some(PathBuf::from("/dev/tty1"))
        );
        assert!(resolve_controlling_console(Ok("10 (frn) S 1 10 10 1025 10".into()), &no_uevent, &never_dev).is_err());
        // 7. Unreadable or malformed /proc/self/stat -> MUST FAIL CLOSED.
        assert!(
            resolve_controlling_console(Err(io::Error::from_raw_os_error(libc::EACCES)), &no_uevent, &never_dev)
                .is_err()
        );
        assert!(resolve_controlling_console(Ok("malformed".into()), &no_uevent, &never_dev).is_err());

        // 8. Stdio path-before-major check: a container Unix98 PTY bind-mounted at `/dev/console`
        //    (outside `/dev/pts/`) MUST still be masked even though its major is in `136..=143`.
        assert_eq!(
            resolve_stdio_console_tty(Ok(PathBuf::from("/dev/console")), 136, 0, &no_uevent, &|p, d| {
                p == Path::new("/dev/console") && d == (136, 0)
            })
            .unwrap(),
            Some(PathBuf::from("/dev/console"))
        );
        // Normal Unix98 PTY under `/dev/pts/` is covered by the `/dev/pts` tmpfs and skipped.
        assert_eq!(
            resolve_stdio_console_tty(Ok(PathBuf::from("/dev/pts/3")), 136, 3, &no_uevent, &|_, _| true).unwrap(),
            None
        );
        // Physical serial stdio tty with unreadable `/proc/self/fd` still fails closed when uevent is missing.
        assert!(
            resolve_stdio_console_tty(Err(io::Error::from_raw_os_error(libc::EACCES)), 4, 64, &no_uevent, &never_dev)
                .is_err()
        );
    }
}
