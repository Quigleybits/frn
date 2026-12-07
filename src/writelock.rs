//! Landlock for the writes of frn. Each save, rename, new item and delete runs on a thread of its own, which can change
//! files only below the folders that the action needs. Landlock and `no_new_privs` bind one thread and cannot be undone,
//! so that thread ends with its action, and the other threads of frn keep their rights. It starts no process.
use crate::fsio::why;
use std::fs::File;
use std::io;
use std::marker::PhantomData;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const CREATE_RULESET_VERSION: u32 = 1;
const RULE_PATH_BENEATH: libc::c_int = 1;
pub const FS_WRITE_FILE: u64 = 1 << 1;
/// REMOVE_DIR (bit 4) to MAKE_SYM (bit 12): every remove and make.
pub const FS_REMOVE_AND_MAKE: u64 = 0x1ff << 4;
/// The special files: MAKE_CHAR, MAKE_SOCK, MAKE_FIFO and MAKE_BLOCK.
const FS_MAKE_SPECIAL: u64 = 1 << 6 | 1 << 9 | 1 << 10 | 1 << 11;
const FS_MAKE_SYM: u64 = 1 << 12;
/// A link or a move to another folder (ABI 2).
pub const FS_REFER: u64 = 1 << 13;
/// Truncation (ABI 3).
pub const FS_TRUNCATE: u64 = 1 << 14;

/// `struct landlock_ruleset_attr`. An older kernel takes the larger size when the fields that it does not know are zero.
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

/// The Landlock ABI of the kernel, at least 1.
pub fn abi() -> io::Result<i64> {
    let none = std::ptr::null::<RulesetAttr>();
    // SAFETY: with a null attribute, size 0 and the VERSION flag, the call only returns the ABI version.
    let abi = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, none, 0usize, CREATE_RULESET_VERSION) };
    if abi < 0 { Err(io::Error::last_os_error()) } else { Ok(abi) }
}

/// New rules that stop each access of `fs`, `net` and `scoped` that no `allow` gives back.
pub fn ruleset(fs: u64, net: u64, scoped: u64) -> io::Result<OwnedFd> {
    let attr = RulesetAttr { handled_access_fs: fs, handled_access_net: net, scoped };
    // SAFETY: `attr` is a live ruleset attribute of the given size.
    let fd =
        unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, &raw const attr, size_of::<RulesetAttr>(), 0u32) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel gave a new descriptor (close-on-exec), which nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

/// Gives back `access` to `file`, and to each item below it when it is a folder.
pub fn allow(rules: &OwnedFd, file: &File, access: u64) -> io::Result<()> {
    let attr = PathBeneath { allowed_access: access, parent_fd: file.as_raw_fd() };
    // SAFETY: `attr` is a live path-beneath attribute whose descriptor stays open for the call; flags 0.
    let rc = unsafe {
        libc::syscall(libc::SYS_landlock_add_rule, rules.as_raw_fd(), RULE_PATH_BENEATH, &raw const attr, 0u32)
    };
    if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Puts this thread under `rules` for good. It makes only syscalls, so a child can call it between `fork` and `exec`.
pub fn restrict(rules: &OwnedFd) -> io::Result<()> {
    // SAFETY: PR_SET_NO_NEW_PRIVS takes integer arguments only, and `rules` is a live ruleset descriptor; flags 0.
    let ok = unsafe {
        libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
            && libc::syscall(libc::SYS_landlock_restrict_self, rules.as_raw_fd(), 0u32) == 0
    };
    if ok { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Only `alone` makes it, and it stays on its thread, so `confine` cannot bind a thread that goes on to other work.
pub struct Own(PhantomData<*const ()>);

impl Own {
    /// From now on, this thread can change files only below the folders `dirs`. It can make no device, socket or FIFO, and
    /// a symlink only with `links`: a move of a symlink needs that right. A kernel with no Landlock, or with ABI 1, which
    /// stops each move to another folder, leaves the thread as it is (before Linux 5.19). Any other error must stop the
    /// write.
    pub fn confine(&self, dirs: &[&File], links: bool) -> io::Result<()> {
        let abi = match call("abi", dirs, abi) {
            Ok(..=1) => return Ok(()),
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EOPNOTSUPP)) => return Ok(()),
            abi => abi,
        };
        abi.and_then(|abi| {
            let all = FS_WRITE_FILE | FS_REMOVE_AND_MAKE | FS_REFER | if abi >= 3 { FS_TRUNCATE } else { 0 };
            let rules = call("ruleset", dirs, || ruleset(all, 0, 0))?;
            let no = FS_MAKE_SPECIAL | if links { 0 } else { FS_MAKE_SYM };
            // A move between two folders needs the same rights on both.
            call("allow", dirs, || dirs.iter().try_for_each(|dir| allow(&rules, dir, all & !no)))?;
            call("restrict", dirs, || restrict(&rules))
        })
        .map_err(|e| why("frn cannot confine the write with Landlock", e))
    }
}

/// Makes one Landlock call of `confine`. A test can put another result in its place.
#[cfg(not(test))]
fn call<T>(_: &str, _: &[&File], real: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    real()
}

#[cfg(test)]
use crate::tests::landlock_call as call;

/// Runs `job` on a new thread that ends with it, and waits for it. With no thread, the job does not run.
pub fn alone<T: Send>(job: impl FnOnce(Own) -> io::Result<T> + Send) -> io::Result<T> {
    let mut out = None;
    run(Box::new(|| out = Some(job(Own(PhantomData)))))?;
    out.unwrap_or_else(|| Err(crate::fsio::other("the write did not end")))
}

#[inline(never)]
fn run(job: Box<dyn FnOnce() + Send + '_>) -> io::Result<()> {
    // SAFETY: the join below waits for the end of the thread, so what `job` borrows lives longer than the thread.
    let thread = unsafe { crate::input::start(job) };
    let _ = thread.map_err(|e| why("frn cannot start a thread for the write", e))?.join();
    Ok(())
}
