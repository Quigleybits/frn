//! The single guarded path through which frn and its tests send a signal to another process. To
//! `kill`, 0 is the process group of the caller, -1 is each process that the caller can signal and -N is group N. A
//! test guard once gave -1 to `kill` and ended each process of the test account. So frn signals only a child that it
//! owns, or the process group that such a child leads, through an `Owned` from a `Ticket`:
//!
//! 1. `Ticket::take` comes before the spawn. It gives SIGCHLD its default action when a launcher left it ignored or
//!    with SA_NOCLDWAIT, so Linux keeps each child that ends until its owner reaps it, and the id of the child goes
//!    to no other process before that reap. No code of frn changes SIGCHLD back, and no code waits for any child
//!    (`-1`), so the thread that started the child is its only reaper.
//! 2. `Ticket::own` binds the ticket to the id of that one child. A ticket that could not keep children gives an
//!    `Owned` that refuses each signal.
//! 3. The owner calls `Owned::lose` after the reap. A send that finds no unreaped child with the id (`waitid` with
//!    WNOWAIT, ECHILD) marks the `Owned` as lost too, so no later send can reach a new process with that id.
//!
//! Before any call, `send` also checks that the id is above 1 and inside `pid_t` (no value of a failed fork), that it
//! is not the process group of frn (`getpgrp`), which holds frn and can hold its shell, and for a group, that the
//! child leads its own process group (`getpgid`), as git does: frn starts it in a new group. A refusal gives
//! `InvalidInput`, and a failed delivery gives the error of `kill`.
//!
//! `Real::deliver` holds the only raw signal call. `tests::signals::each_signal_goes_through_the_guard` checks the source for
//! other raw calls that can reach another process, and for `Child::kill`, which makes none of these checks. The check
//! does not cover the parent-death signal (`PR_SET_PDEATHSIG`, `clip.rs`), which the kernel sends to that one child.

use std::io;

/// The calls of `send`, so that a test can give fakes that send nothing.
trait Os {
    fn deliver(&self, pid: libc::pid_t, sig: libc::c_int) -> libc::c_int;
    /// The process group of frn.
    fn own_group(&self) -> libc::pid_t;
    /// True when `pid` is a child of frn that is not reaped yet, and Linux keeps children until their reap.
    fn unreaped_child(&self, pid: libc::pid_t) -> bool;
    /// The process group of `pid`, if Linux gives it.
    fn group_of(&self, pid: libc::pid_t) -> Option<libc::pid_t>;
}

struct Real;

/// True when the SIGCHLD `action` lets Linux keep each child that ends until its reap.
fn keeps(action: &libc::sigaction) -> bool {
    action.sa_sigaction != libc::SIG_IGN && action.sa_flags & libc::SA_NOCLDWAIT == 0
}

/// Makes Linux keep each child that ends until its reap. True when it does now.
fn keep_children() -> bool {
    // SAFETY: an all-zero `sigaction` is valid: SIG_DFL, an empty mask and no flags. The first call only reads.
    unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(libc::SIGCHLD, std::ptr::null(), &raw mut old) != 0 {
            return false;
        }
        keeps(&old) || {
            let dfl: libc::sigaction = std::mem::zeroed();
            libc::sigaction(libc::SIGCHLD, &raw const dfl, std::ptr::null_mut()) == 0
        }
    }
}

impl Os for Real {
    /// The only raw call in frn that sends a signal to another process.
    fn deliver(&self, pid: libc::pid_t, sig: libc::c_int) -> libc::c_int {
        // SAFETY: kill takes integers only. `send` is the only caller, after its checks.
        unsafe { libc::kill(pid, sig) }
    }

    fn own_group(&self) -> libc::pid_t {
        // SAFETY: getpgrp takes no argument and cannot fail.
        unsafe { libc::getpgrp() }
    }

    fn unreaped_child(&self, pid: libc::pid_t) -> bool {
        // SAFETY: an all-zero `sigaction` or `siginfo_t` is valid storage, which the calls fill. The null action
        // changes nothing, WNOHANG returns at once, and WNOWAIT leaves the child to its owner to reap.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::sigaction(libc::SIGCHLD, std::ptr::null(), &raw mut old) == 0
                && keeps(&old)
                && libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    &raw mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                ) == 0
        }
    }

    fn group_of(&self, pid: libc::pid_t) -> Option<libc::pid_t> {
        // SAFETY: getpgid takes an integer only.
        let group = unsafe { libc::getpgid(pid) };
        if group > 0 { Some(group) } else { None }
    }
}

/// Taken before the spawn of a child that frn may signal. See the module doc.
pub struct Ticket {
    kept: bool,
}

impl Ticket {
    pub fn take() -> Ticket {
        Ticket { kept: keep_children() }
    }

    /// True when Linux keeps each child that ends until its reap.
    pub fn kept(&self) -> bool {
        self.kept
    }

    /// The child `id` that the caller started after `take`. The caller is its only owner and its only reaper.
    pub fn own(self, id: impl Into<i64>) -> Owned {
        Owned { id: id.into(), kept: self.kept, lost: false }
    }
}

/// A child that frn owns, for `signal_pid` and `signal_group`.
pub struct Owned {
    id: i64,
    kept: bool,
    lost: bool,
}

impl Owned {
    /// After the reap, or when another reaper took the child: no signal goes to its id any more.
    #[cfg(any(feature = "git", test))]
    pub fn lose(&mut self) {
        self.lost = true;
    }

    #[cfg(any(feature = "git", test))]
    pub fn lost(&self) -> bool {
        self.lost
    }
}

/// Sends `sig` to the child, or to the process group that it leads when `group` is set, after the checks of the
/// module doc. A refused target gives `InvalidInput` and no call to `deliver`.
#[inline(never)]
fn send(child: &mut Owned, group: bool, sig: libc::c_int, os: &dyn Os) -> io::Result<()> {
    let id = child.id;
    let refuse = |why: &str| -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::InvalidInput, format!("frn sends no signal to {id}: {why}")))
    };
    if !child.kept {
        return refuse("Linux could reap children by itself when frn started it");
    }
    if child.lost {
        return refuse("it is reaped, or another reaper took it");
    }
    let Some(pid) = libc::pid_t::try_from(id).ok().filter(|&p| p > 1) else {
        return refuse("it is not a process id above 1");
    };
    if pid == os.own_group() {
        return refuse("it is the process group of frn");
    }
    if !os.unreaped_child(pid) {
        child.lost = true;
        return refuse("it is not a child of frn that is not reaped yet");
    }
    if group && os.group_of(pid) != Some(pid) {
        return refuse("the child does not lead its own process group");
    }
    if os.deliver(if group { -pid } else { pid }, sig) == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Sends `sig` to the child.
pub fn signal_pid(child: &mut Owned, sig: libc::c_int) -> io::Result<()> {
    send(child, false, sig, &Real)
}

/// Sends `sig` to each process in the group that the child leads.
#[cfg(feature = "git")]
pub fn signal_group(child: &mut Owned, sig: libc::c_int) -> io::Result<()> {
    send(child, true, sig, &Real)
}

#[cfg(test)]
mod tests {
    use super::{Os, Owned, Real, keep_children, send};
    use std::cell::RefCell;
    use std::io::ErrorKind::InvalidInput;
    use std::time::{Duration, Instant};

    /// frn is in group 7. Each child is (pid, its group). `deliver` records the call, sends nothing and gives `rc`.
    struct Fake {
        kids: RefCell<Vec<(libc::pid_t, libc::pid_t)>>,
        rc: libc::c_int,
        calls: RefCell<Vec<(libc::pid_t, libc::c_int)>>,
    }

    impl Os for Fake {
        fn deliver(&self, pid: libc::pid_t, sig: libc::c_int) -> libc::c_int {
            self.calls.borrow_mut().push((pid, sig));
            if self.rc != 0 {
                // SAFETY: the errno of this thread, as a failed `kill` sets it.
                unsafe { *libc::__errno_location() = libc::ESRCH };
            }
            self.rc
        }

        fn own_group(&self) -> libc::pid_t {
            7
        }

        fn unreaped_child(&self, pid: libc::pid_t) -> bool {
            self.kids.borrow().iter().any(|&(kid, _)| kid == pid)
        }

        fn group_of(&self, pid: libc::pid_t) -> Option<libc::pid_t> {
            self.kids.borrow().iter().find(|&&(kid, _)| kid == pid).map(|&(_, group)| group)
        }
    }

    fn fake(kids: &[(libc::pid_t, libc::pid_t)]) -> Fake {
        Fake { kids: RefCell::new(kids.to_vec()), rc: 0, calls: RefCell::new(Vec::new()) }
    }

    fn owned(id: i64) -> Owned {
        Owned { id, kept: true, lost: false }
    }

    fn refused(child: &mut Owned, group: bool, os: &Fake) -> bool {
        send(child, group, libc::SIGKILL, os).is_err_and(|e| e.kind() == InvalidInput)
    }

    /// Each target-guard refusal holds for a pid and for a group, before any call to `deliver`. The fake
    /// gives -1, 0, 1 and 7 as children that lead their own groups, so each refusal comes from its own check: -1, 0
    /// and 1 from the id check, 7 from the check of the group of frn. 4 is no child. Child 11 is in group 9.
    #[test]
    fn no_signal_goes_to_a_refused_target() {
        let os = fake(&[(-1, -1), (0, 0), (1, 1), (7, 7), (9, 9), (11, 9)]);
        let max = i64::from(libc::pid_t::MAX);
        for id in [i64::MIN, -9, -1, 0, 1, max + 1, i64::MAX, 7, 4] {
            for group in [false, true] {
                assert!(refused(&mut owned(id), group, &os), "id {id}, group {group}");
            }
        }
        assert!(refused(&mut owned(11), true, &os));
        assert!(os.calls.borrow().is_empty(), "{:?}", os.calls.borrow());
    }

    /// A new child that gets the id of a lost child gets no signal. Another reaper took child 9, so
    /// the first send finds no child and marks the `Owned` as lost. Then a new child gets id 9, and each later send is
    /// refused. An `Owned` that its owner reaped, and one from a ticket that could not keep children, are refused
    /// too, while a child with their id is there.
    #[test]
    fn a_new_child_with_the_id_of_a_lost_child_gets_no_signal() {
        let os = fake(&[]);
        let mut first = owned(9);
        assert!(refused(&mut first, false, &os) && first.lost());
        os.kids.borrow_mut().push((9, 9));
        for group in [false, true] {
            assert!(refused(&mut first, group, &os), "group {group}");
            let mut reaped = owned(9);
            reaped.lose();
            assert!(refused(&mut reaped, group, &os), "group {group}");
            assert!(refused(&mut Owned { id: 9, kept: false, lost: false }, group, &os), "group {group}");
        }
        assert!(os.calls.borrow().is_empty(), "{:?}", os.calls.borrow());
    }

    /// The lowest and the highest id get through, and a group goes to `deliver` as its negative id. A child in the
    /// group of another child gets a signal of its own. A failed `deliver` gives its error, not `InvalidInput`.
    #[test]
    fn a_child_and_the_group_that_it_leads_get_the_signal() {
        let max = libc::pid_t::MAX;
        let os = fake(&[(2, 2), (max, max), (11, 9)]);
        for (id, group, to) in [(2, false, 2), (2, true, -2), (max, false, max), (max, true, -max), (11, false, 11)] {
            assert!(send(&mut owned(id.into()), group, libc::SIGTERM, &os).is_ok(), "id {id}, group {group}");
            assert_eq!(os.calls.borrow_mut().pop(), Some((to, libc::SIGTERM)));
        }
        let failing = Fake { rc: -1, ..fake(&[(5, 5)]) };
        let mut child = owned(5);
        assert!(send(&mut child, false, libc::SIGTERM, &failing).is_err_and(|e| e.kind() != InvalidInput));
        assert!(!child.lost());
    }

    /// The real checks, with no signal: this process is no child of itself, and a child that ended passes them, also
    /// as the leader of its own group, until its reap. The child is `/bin/sh -c 'exit 0'`, and the wait has a
    /// deadline.
    #[test]
    fn the_real_checks_hold_a_child_until_its_reap() {
        use std::os::unix::process::CommandExt;
        assert!(keep_children());
        assert!(!Real.unreaped_child(std::process::id() as libc::pid_t));
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", "exit 0"]).process_group(0);
        let mut child = crate::tests::spawn_cmd(&mut cmd).expect("spawn sh");
        let pid = child.id() as libc::pid_t;
        let end = Instant::now() + Duration::from_secs(10);
        let ended = loop {
            // SAFETY: an all-zero `siginfo_t` is valid storage. WNOHANG returns at once, and WNOWAIT leaves this
            // test's own child to be reaped.
            let at = unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
                let rc = libc::waitid(libc::P_PID, pid as libc::id_t, &raw mut info, flags);
                if rc == 0 { info.si_pid() } else { -1 }
            };
            if at == pid || at < 0 || Instant::now() > end {
                break at == pid;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(ended, "sh did not end");
        assert!(Real.unreaped_child(pid));
        assert_eq!(Real.group_of(pid), Some(pid));
        assert_ne!(Real.own_group(), pid);
        assert!(child.try_wait().expect("reap").is_some());
        assert!(!Real.unreaped_child(pid));
    }
}
