//! Linux subprocess launcher using `fork` and `execve`.
//!
//! Pre-builds every `CString`, `argv`, `envp`, resolved executable path, and `cwd` BEFORE `fork()` so the child
//! performs strictly async-signal-safe syscalls only between `fork()` and `execve()` / `_exit(127)`.
//!
//! Every internal pipe and `/dev/null` descriptor is created with `O_CLOEXEC` and relocated above stdio (`>= 3`)
//! before `fork()`, serialized around `fork()` so concurrent threads cannot inherit each other's error pipes, and
//! every remaining descriptor `>= 3` is marked `FD_CLOEXEC` in the common child path before `execve()`.

use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;

/// Serializes errno-pipe/stdio-pipe creation through `fork()` and parent drop of child-side ends so concurrent
/// spawners cannot hold another child's `err_w` open across `fork()`. Never locked inside the child.
pub(crate) static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// Exit status wrapper around the raw Linux `waitpid` status word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitStatus(i32);

impl ExitStatus {
    #[cfg(any(feature = "git", test))]
    pub fn from_raw(raw: i32) -> Self {
        Self(raw)
    }

    pub fn success(self) -> bool {
        self.0 == 0
    }

    pub fn code(self) -> Option<i32> {
        libc::WIFEXITED(self.0).then(|| libc::WEXITSTATUS(self.0))
    }

    pub fn signal(self) -> Option<i32> {
        libc::WIFSIGNALED(self.0).then(|| libc::WTERMSIG(self.0))
    }
}

impl std::fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(code) = self.code() {
            write!(f, "exit status: {code}")
        } else if let Some(sig) = self.signal() {
            write!(f, "signal: {sig}")
        } else {
            write!(f, "exit status: {}", self.0)
        }
    }
}

/// Captured status and pipe bytes from a completed child process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Standard stream configuration for a child process.
#[derive(Default)]
pub enum Stdio {
    #[default]
    Inherit,
    Piped,
    Null,
    File(File),
}

impl Stdio {
    pub fn piped() -> Self {
        Self::Piped
    }

    pub fn null() -> Self {
        Self::Null
    }
}

impl From<File> for Stdio {
    fn from(file: File) -> Self {
        Self::File(file)
    }
}

#[cfg(test)]
impl From<OwnedFd> for Stdio {
    fn from(fd: OwnedFd) -> Self {
        Self::File(File::from(fd))
    }
}

type PreExec = Box<dyn FnMut() -> io::Result<()> + Send + Sync>;

/// Builder for a Linux child process launched via `fork` + `execve`.
pub struct Command {
    program: OsString,
    args: Vec<OsString>,
    envs: Vec<(OsString, OsString)>,
    env_cleared: bool,
    cwd: Option<PathBuf>,
    stdin: Stdio,
    stdout: Stdio,
    stderr: Stdio,
    pgroup: Option<libc::pid_t>,
    pre_execs: Vec<PreExec>,
}

#[derive(Clone, Copy, Debug)]
enum ReapState {
    Running,
    Exited(ExitStatus),
    Gone,
}

/// Live or reaped child process handle. Latches both `Exited` and `ECHILD` (`Gone`) so a second `wait`/`try_wait` can
/// never target a recycled PID.
#[cfg_attr(test, derive(Debug))]
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub struct Child {
    pid: libc::pid_t,
    pub stdin: Option<File>,
    pub stdout: Option<File>,
    pub stderr: Option<File>,
    reaped: ReapState,
}

#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
impl Child {
    pub fn id(&self) -> u32 {
        self.pid as u32
    }

    /// Non-blocking `waitpid(self.pid,..., WNOHANG)`. Latches exit status or `ECHILD` on first terminal observation.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.reaped {
            ReapState::Exited(status) => return Ok(Some(status)),
            ReapState::Gone => return Err(crate::fsio::os_err(libc::ECHILD)),
            ReapState::Running => {}
        }
        let mut raw: libc::c_int = 0;
        loop {
            // SAFETY: `self.pid` is a positive child PID not yet reaped by this handle; `raw` is valid stack storage.
            let rc = unsafe { libc::waitpid(self.pid, &raw mut raw, libc::WNOHANG) };
            if rc == 0 {
                return Ok(None);
            }
            if rc == self.pid {
                let status = ExitStatus(raw);
                self.reaped = ReapState::Exited(status);
                return Ok(Some(status));
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            if err.raw_os_error() == Some(libc::ECHILD) {
                self.reaped = ReapState::Gone;
            }
            return Err(err);
        }
    }

    /// Closes child stdin (preventing deadlock) and blocks in `waitpid(self.pid,..., 0)` until exit.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        drop(self.stdin.take());
        match self.reaped {
            ReapState::Exited(status) => return Ok(status),
            ReapState::Gone => return Err(crate::fsio::os_err(libc::ECHILD)),
            ReapState::Running => {}
        }
        let mut raw: libc::c_int = 0;
        loop {
            // SAFETY: `self.pid` is a positive child PID not yet reaped by this handle; `raw` is valid stack storage.
            let rc = unsafe { libc::waitpid(self.pid, &raw mut raw, 0) };
            if rc == self.pid {
                let status = ExitStatus(raw);
                self.reaped = ReapState::Exited(status);
                return Ok(status);
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            if err.raw_os_error() == Some(libc::ECHILD) {
                self.reaped = ReapState::Gone;
            }
            return Err(err);
        }
    }

    /// Reads stdout/stderr concurrently via `poll` and blocks in `waitpid` until exit.
    #[cfg(test)]
    pub fn wait_with_output(mut self) -> io::Result<Output> {
        drop(self.stdin.take());
        let mut out_f = self.stdout.take();
        let mut err_f = self.stderr.take();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let mut buf = [0u8; 8192];
        loop {
            let mut fds = [
                libc::pollfd { fd: out_f.as_ref().map_or(-1, AsRawFd::as_raw_fd), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: err_f.as_ref().map_or(-1, AsRawFd::as_raw_fd), events: libc::POLLIN, revents: 0 },
            ];
            if fds[0].fd < 0 && fds[1].fd < 0 {
                break;
            }
            // SAFETY: both fds are owned above or `-1` (ignored by `poll`).
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(err);
            }
            for (idx, pfd) in fds.iter().enumerate() {
                if pfd.fd < 0 || pfd.revents == 0 {
                    continue;
                }
                let file_slot = if idx == 0 { &mut out_f } else { &mut err_f };
                let dst = if idx == 0 { &mut stdout } else { &mut stderr };
                if let Some(f) = file_slot.as_mut() {
                    match io::Read::read(f, &mut buf) {
                        Ok(0) => *file_slot = None,
                        Ok(n) => dst.extend_from_slice(&buf[..n]),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        let status = self.wait()?;
        Ok(Output { status, stdout, stderr })
    }
}

impl Command {
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Self {
            program: program.as_ref().to_os_string(),
            args: Vec::new(),
            envs: Vec::new(),
            env_cleared: false,
            cwd: None,
            stdin: Stdio::Inherit,
            stdout: Stdio::Inherit,
            stderr: Stdio::Inherit,
            pgroup: None,
            pre_execs: Vec::new(),
        }
    }

    #[inline(never)]
    fn push_arg(&mut self, arg: &OsStr) {
        self.args.push(arg.to_os_string());
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.push_arg(arg.as_ref());
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        for a in args {
            self.push_arg(a.as_ref());
        }
        self
    }

    pub fn env_clear(&mut self) -> &mut Self {
        self.env_cleared = true;
        self.envs.clear();
        self
    }

    #[inline(never)]
    fn set_env(&mut self, key: &OsStr, val: &OsStr) {
        let val = val.to_os_string();
        if let Some((_, existing)) = self.envs.iter_mut().find(|(k, _)| k.as_os_str() == key) {
            *existing = val;
        } else {
            self.envs.push((key.to_os_string(), val));
        }
    }

    pub fn env(&mut self, key: impl AsRef<OsStr>, val: impl AsRef<OsStr>) -> &mut Self {
        self.set_env(key.as_ref(), val.as_ref());
        self
    }

    #[cfg(all(test, feature = "git"))]
    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        for (k, v) in vars {
            self.set_env(k.as_ref(), v.as_ref());
        }
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.cwd = Some(dir.as_ref().to_path_buf());
        self
    }

    pub fn stdin(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.stdin = cfg.into();
        self
    }

    pub fn stdout(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.stdout = cfg.into();
        self
    }

    pub fn stderr(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.stderr = cfg.into();
        self
    }

    pub fn process_group(&mut self, pgroup: libc::pid_t) -> &mut Self {
        self.pgroup = Some(pgroup);
        self
    }

    /// Registers a closure to run in the child after `fork`, stdio setup, `setpgid`, `chdir`, and `SIGPIPE` reset,
    /// immediately before `execve`.
    ///
    /// # Safety
    /// The closure runs in a forked child of a potentially multi-threaded process and MUST call only async-signal-safe
    /// syscalls without allocating, locking, or panicking.
    pub unsafe fn pre_exec<F>(&mut self, f: F) -> &mut Self
    where
        F: FnMut() -> io::Result<()> + Send + Sync + 'static,
    {
        self.pre_execs.push(Box::new(f));
        self
    }

    #[cfg(all(test, feature = "git"))]
    pub fn get_args(&self) -> impl Iterator<Item = &OsStr> {
        self.args.iter().map(OsString::as_os_str)
    }

    #[cfg(test)]
    pub fn get_envs(&self) -> impl Iterator<Item = (&OsStr, Option<&OsStr>)> {
        self.envs.iter().map(|(k, v)| (k.as_os_str(), Some(v.as_os_str())))
    }

    #[cfg(all(test, feature = "desktop"))]
    pub fn get_current_dir(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }

    #[cfg(test)]
    pub fn status(&mut self) -> io::Result<ExitStatus> {
        self.spawn()?.wait()
    }

    #[cfg(test)]
    pub fn output(&mut self) -> io::Result<Output> {
        self.stdout(Stdio::piped()).stderr(Stdio::piped());
        self.spawn()?.wait_with_output()
    }

    /// Spawns the configured command. A bare program name that no `PATH` folder has gives `ENOENT`.
    pub fn spawn(&mut self) -> io::Result<Child> {
        self.spawn_found()?.ok_or_else(|| crate::fsio::os_err(libc::ENOENT))
    }

    /// Spawns the configured command using `fork` + `execve` with zero post-fork allocation. `None` means only that no
    /// `PATH` folder has the program. A program that is there but cannot start gives the errno of the kernel, also when
    /// that is `ENOENT` for a dangling symlink or for a missing `#!` interpreter or ELF loader.
    #[inline(never)]
    pub fn spawn_found(&mut self) -> io::Result<Option<Child>> {
        let prog_bytes = self.program.as_bytes();
        if prog_bytes.is_empty() {
            return Err(crate::fsio::os_err(libc::ENOENT));
        }
        let prog_cstr = cstring_os(&self.program)?;

        // Pre-build `argv` before `fork()`.
        let mut argv_storage = Vec::with_capacity(self.args.len() + 1);
        argv_storage.push(prog_cstr);
        for arg in &self.args {
            argv_storage.push(cstring_os(arg)?);
        }
        let to_ptrs = |v: &[CString]| {
            let mut out = Vec::with_capacity(v.len() + 1);
            for s in v {
                out.push(s.as_ptr());
            }
            out.push(std::ptr::null());
            out
        };
        let argv_ptrs = to_ptrs(&argv_storage);

        // Pre-build `envp` before `fork()`, plus capture the effective `PATH` for parent-side resolution.
        let (envp_storage, effective_path) = self.build_envp()?;
        let envp_ptrs = to_ptrs(&envp_storage);

        // Resolve bare program names against effective `PATH` in the parent BEFORE `fork()`, so the child performs
        // one direct `execve()` with exact errno reporting.
        let Some(exec_cstr) = resolve_program(prog_bytes, effective_path.as_deref())? else {
            return Ok(None);
        };
        let exec_ptr = exec_cstr.as_ptr();

        // Pre-build optional `cwd` before `fork()`.
        let cwd_storage = self.cwd.as_ref().map(|p| cstring_os(p.as_os_str())).transpose()?;
        let cwd_ptr = cwd_storage.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());

        // Serialize internal pipe creation, `fork()`, and parent drop of child-side ends so no concurrent spawn can
        // inherit our `err_w` across its own `fork()`. Released immediately before blocking on `err_r`.
        let (pid, err_r, stdin_parent, stdout_parent, stderr_parent) = {
            let _fork_guard = SPAWN_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let (err_r, err_w) = pipe_cloexec()?;
            let need_null = matches!(self.stdin, Stdio::Null)
                || matches!(self.stdout, Stdio::Null)
                || matches!(self.stderr, Stdio::Null);
            let devnull = if need_null { Some(open_devnull()?) } else { None };

            let (stdin_parent, stdin_child) = setup_stdio(&self.stdin, true)?;
            let (stdout_parent, stdout_child) = setup_stdio(&self.stdout, false)?;
            let (stderr_parent, stderr_child) = setup_stdio(&self.stderr, false)?;

            // Collect raw fds needed in the child without touching `OwnedFd` drops after `fork()`.
            let err_r_raw = err_r.as_raw_fd();
            let err_w_raw = err_w.as_raw_fd();
            let parent_ends = [
                stdin_parent.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                stdout_parent.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                stderr_parent.as_ref().map_or(-1, AsRawFd::as_raw_fd),
            ];
            let child_slots = [
                child_src_fd(&self.stdin, stdin_child.as_ref(), devnull.as_ref()),
                child_src_fd(&self.stdout, stdout_child.as_ref(), devnull.as_ref()),
                child_src_fd(&self.stderr, stderr_child.as_ref(), devnull.as_ref()),
            ];
            let owned_child_fds = [
                stdin_child.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                stdout_child.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                stderr_child.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                devnull.as_ref().map_or(-1, AsRawFd::as_raw_fd),
            ];
            let file_fds = [file_raw_fd(&self.stdin), file_raw_fd(&self.stdout), file_raw_fd(&self.stderr)];
            let pgroup = self.pgroup;

            // SAFETY: All allocations, CStrings, pointers, and pipes are prepared above; the child executes strictly
            // async-signal-safe syscalls and exits via `execve` or `_exit(127)` without running any `Drop` or touching
            // `SPAWN_LOCK`.
            let pid = unsafe { libc::fork() };
            if pid < 0 {
                return Err(io::Error::last_os_error());
            }

            if pid == 0 {
                // SAFETY: In forked child; all pointers live on parent stack snapshot until `execve` / `_exit`.
                unsafe {
                    child_exec(
                        err_r_raw,
                        err_w_raw,
                        parent_ends,
                        child_slots,
                        owned_child_fds,
                        file_fds,
                        pgroup,
                        cwd_ptr,
                        &mut self.pre_execs,
                        exec_ptr,
                        &argv_ptrs,
                        &envp_ptrs,
                    );
                }
            }

            // Parent: drop child-side ends before unlocking `SPAWN_LOCK` so EOF on `err_r` observes child `execve` / `_exit`.
            drop(err_w);
            drop(stdin_child);
            drop(stdout_child);
            drop(stderr_child);
            drop(devnull);
            (pid, err_r, stdin_parent, stdout_parent, stderr_parent)
        };

        // Read up to 4 bytes of raw errno from `err_r`.
        let mut buf = [0u8; 4];
        let mut got = 0usize;
        let mut read_err: Option<io::Error> = None;
        while got < 4 {
            // SAFETY: `err_r` is an open pipe fd and `&mut buf[got..]` is valid writable storage.
            let n = unsafe { libc::read(err_r.as_raw_fd(), buf[got..].as_mut_ptr().cast(), 4 - got) };
            if n == 0 {
                break;
            }
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                read_err = Some(err);
                break;
            }
            got += n as usize;
        }
        drop(err_r);

        let failed = if let Some(err) = read_err {
            Some(err)
        } else if got == 4 {
            Some(crate::fsio::os_err(i32::from_ne_bytes(buf)))
        } else if got > 0 {
            Some(io::Error::other("child exec error pipe truncated"))
        } else {
            None
        };
        if let Some(err) = failed {
            reap_failed(pid);
            return Err(err);
        }

        Ok(Some(Child {
            pid,
            stdin: stdin_parent.map(File::from),
            stdout: stdout_parent.map(File::from),
            stderr: stderr_parent.map(File::from),
            reaped: ReapState::Running,
        }))
    }

    fn build_envp(&self) -> io::Result<(Vec<CString>, Option<Vec<u8>>)> {
        for (k, v) in &self.envs {
            let kb = k.as_bytes();
            if kb.is_empty() || kb.contains(&b'=') || kb.contains(&0) || v.as_bytes().contains(&0) {
                return Err(crate::fsio::os_err(libc::EINVAL));
            }
        }
        let mut path_val: Option<Vec<u8>> = None;
        let mut out = Vec::with_capacity(self.envs.len());
        let mut push_pair = |kb: &[u8], vb: &[u8]| -> io::Result<()> {
            if kb.is_empty() || kb.contains(&b'=') || kb.contains(&0) || vb.contains(&0) {
                return Ok(());
            }
            if kb == b"PATH" {
                path_val = Some(vb.to_vec());
            }
            let mut entry = Vec::with_capacity(kb.len() + 1 + vb.len());
            entry.extend_from_slice(kb);
            entry.push(b'=');
            entry.extend_from_slice(vb);
            out.push(CString::new(entry).map_err(|_| crate::fsio::os_err(libc::EINVAL))?);
            Ok(())
        };
        if !self.env_cleared {
            for (k, v) in std::env::vars_os() {
                if !self.envs.iter().any(|(ek, _)| ek == &k) {
                    push_pair(k.as_bytes(), v.as_bytes())?;
                }
            }
        }
        for (k, v) in &self.envs {
            push_pair(k.as_bytes(), v.as_bytes())?;
        }
        Ok((out, path_val))
    }
}

fn cstring_os(s: &OsStr) -> io::Result<CString> {
    CString::new(s.as_bytes()).map_err(|_| crate::fsio::os_err(libc::EINVAL))
}

fn parse_fd_name(name: &[u8]) -> Option<RawFd> {
    if name.is_empty() {
        return None;
    }
    let mut val: u32 = 0;
    for &b in name {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    RawFd::try_from(val).ok()
}

/// Async-signal-safe, zero-allocation fallback when `SYS_close_range` is unavailable (`ENOSYS`/`EINVAL`): enumerates
/// every live descriptor via `/proc/self/fd` + `SYS_getdents64` so open fds sitting above a lowered `RLIMIT_NOFILE`
/// soft limit are still marked `FD_CLOEXEC`, failing closed on any unexpected error.
unsafe fn cloexec_above_stdio_via_proc() -> Result<(), i32> {
    #[repr(C, align(8))]
    struct DirentBuf([u8; 4096]);

    let dirfd = loop {
        // SAFETY: static NUL-terminated path and async-signal-safe `open` syscall.
        let fd = unsafe { libc::open(c"/proc/self/fd".as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
        if fd >= 0 {
            break fd;
        }
        let e = unsafe { raw_errno() };
        if e != libc::EINTR {
            return Err(e);
        }
    };
    let mut buf = DirentBuf([0u8; 4096]);
    let mut err: Option<i32> = None;
    'read: loop {
        // SAFETY: `dirfd` is an open directory fd and `buf.0` is valid 8-byte-aligned stack storage.
        let n = unsafe { libc::syscall(libc::SYS_getdents64, dirfd, buf.0.as_mut_ptr(), buf.0.len()) };
        if n < 0 {
            let e = unsafe { raw_errno() };
            if e == libc::EINTR {
                continue;
            }
            err = Some(e);
            break;
        }
        if n == 0 {
            break;
        }
        let n = n as usize;
        if n > buf.0.len() {
            err = Some(libc::EIO);
            break;
        }
        let mut pos = 0usize;
        while pos < n {
            if n - pos < 20 {
                err = Some(libc::EIO);
                break 'read;
            }
            // `struct linux_dirent64`: d_ino(8) + d_off(8) + d_reclen(2) + d_type(1) + d_name(NUL-terminated).
            let reclen = u16::from_ne_bytes([buf.0[pos + 16], buf.0[pos + 17]]) as usize;
            if reclen < 20 || reclen > n - pos {
                err = Some(libc::EIO);
                break 'read;
            }
            let name_field = &buf.0[pos + 19..pos + reclen];
            pos += reclen;
            let Some(nul) = name_field.iter().position(|&b| b == 0) else {
                err = Some(libc::EIO);
                break 'read;
            };
            let Some(fd) = parse_fd_name(&name_field[..nul]) else {
                continue;
            };
            if fd < 3 || fd == dirfd {
                continue;
            }
            // SAFETY: `fcntl(F_GETFD/F_SETFD)` on an integer descriptor is async-signal-safe.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            if flags < 0 {
                let e = unsafe { raw_errno() };
                if e == libc::EBADF {
                    continue;
                }
                err = Some(e);
                break 'read;
            }
            if (flags & libc::FD_CLOEXEC) == 0
                && unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } != 0
            {
                let e = unsafe { raw_errno() };
                if e == libc::EBADF {
                    continue;
                }
                err = Some(e);
                break 'read;
            }
        }
    }
    // SAFETY: `dirfd` is owned exclusively here and closed before returning.
    unsafe { libc::close(dirfd) };
    match err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Resolves `program` in the parent BEFORE `fork()` so the child performs a single `execve()` with exact errno
/// propagation.
///
/// Paths containing `/` are passed through verbatim so relative paths resolve after `chdir(cwd)` and kernel errors
/// such as `ENOTDIR` propagate unchanged. Bare program names are searched across effective `PATH` (defaulting to
/// `/bin:/usr/bin` when unset). Empty and relative `PATH` components (`""`, leading/trailing/doubled `:`, `bin`, `.`)
/// are deliberately skipped rather than resolved against a folder, to prevent CWD binary hijacking when browsing
/// untrusted directories. `None` means that no folder has an entry for the program. Else the first error is kept, such
/// as `EACCES` for a file that is not executable or `ENOENT` for a dangling symlink, unless a later folder has a program
/// that can run.
fn resolve_program(program: &[u8], path: Option<&[u8]>) -> io::Result<Option<CString>> {
    if program.contains(&0) {
        return Err(crate::fsio::os_err(libc::EINVAL));
    }
    if program.contains(&b'/') {
        return CString::new(program).map(Some).map_err(|_| crate::fsio::os_err(libc::EINVAL));
    }
    let search = path.unwrap_or(b"/bin:/usr/bin");
    let mut saved_err = None;
    for dir in search.split(|&b| b == b':') {
        // Skip empty and relative PATH entries instead of resolving them against a folder (CWD hijacking defense).
        if !dir.starts_with(b"/") || dir.contains(&0) {
            continue;
        }
        let mut cand_bytes = Vec::with_capacity(dir.len() + 1 + program.len());
        cand_bytes.extend_from_slice(dir);
        if !dir.ends_with(b"/") {
            cand_bytes.push(b'/');
        }
        cand_bytes.extend_from_slice(program);
        let Ok(cstr) = CString::new(cand_bytes) else {
            continue;
        };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `cstr` is a valid NUL-terminated path and `st` is valid stack storage.
        if unsafe { libc::stat(cstr.as_ptr(), &raw mut st) } != 0 {
            let e = io::Error::last_os_error().raw_os_error().unwrap_or(libc::ENOENT);
            saved_err = saved_err.or_else(|| entry_err(&cstr, e));
            continue;
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            saved_err.get_or_insert(libc::EACCES);
            continue;
        }
        // SAFETY: `cstr` is a valid NUL-terminated path; `AT_EACCESS` checks effective credentials like `execve`.
        if unsafe { libc::faccessat(libc::AT_FDCWD, cstr.as_ptr(), libc::X_OK, libc::AT_EACCESS) } == 0 {
            return Ok(Some(cstr));
        }
        let e = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EACCES);
        saved_err = saved_err.or_else(|| entry_err(&cstr, e));
    }
    saved_err.map_or(Ok(None), |e| Err(crate::fsio::os_err(e)))
}

/// The errno to keep after a check of `path` failed with `e`, or `None` when its folder has no such entry. A symlink that
/// leads nowhere gives the same errno as no entry, so `lstat` looks at the entry itself. Only `ENOENT` and `ENOTDIR` from
/// `lstat` confirm that there is none, and any other error of `lstat` is the one to keep.
fn entry_err(path: &CStr, e: i32) -> Option<i32> {
    let missing = |e| matches!(e, libc::ENOENT | libc::ENOTDIR);
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is NUL-terminated and `st` is valid stack storage.
    if !missing(e) || unsafe { libc::lstat(path.as_ptr(), &raw mut st) } == 0 {
        return Some(e);
    }
    io::Error::last_os_error().raw_os_error().filter(|&e| !missing(e))
}

fn above_stdio(fd: OwnedFd) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() >= 3 {
        return Ok(fd);
    }
    // SAFETY: `fd` is a valid open descriptor; `F_DUPFD_CLOEXEC` duplicates it onto a descriptor `>= 3` with CLOEXEC.
    let moved = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
    if moved < 0 {
        return Err(io::Error::last_os_error());
    }
    drop(fd);
    // SAFETY: `moved` is a newly created descriptor owned exclusively here.
    Ok(unsafe { OwnedFd::from_raw_fd(moved) })
}

fn pipe_cloexec() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is valid writable storage for two file descriptors.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both descriptors were freshly created by `pipe2`.
    let r = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let w = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    Ok((above_stdio(r)?, above_stdio(w)?))
}

fn open_devnull() -> io::Result<OwnedFd> {
    // SAFETY: `/dev/null` is a static NUL-terminated path.
    let fd = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is newly opened and owned exclusively here.
    above_stdio(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn setup_stdio(cfg: &Stdio, child_reads: bool) -> io::Result<(Option<OwnedFd>, Option<OwnedFd>)> {
    match cfg {
        Stdio::Piped => {
            let (r, w) = pipe_cloexec()?;
            if child_reads { Ok((Some(w), Some(r))) } else { Ok((Some(r), Some(w))) }
        }
        Stdio::Inherit | Stdio::Null | Stdio::File(_) => Ok((None, None)),
    }
}

fn child_src_fd(cfg: &Stdio, pipe_child: Option<&OwnedFd>, devnull: Option<&OwnedFd>) -> RawFd {
    match cfg {
        Stdio::Inherit => -1,
        Stdio::Piped => pipe_child.map_or(-1, AsRawFd::as_raw_fd),
        Stdio::Null => devnull.map_or(-1, AsRawFd::as_raw_fd),
        Stdio::File(f) => f.as_raw_fd(),
    }
}

fn file_raw_fd(cfg: &Stdio) -> RawFd {
    match cfg {
        Stdio::File(f) => f.as_raw_fd(),
        _ => -1,
    }
}

fn reap_failed(pid: libc::pid_t) {
    let mut st: libc::c_int = 0;
    loop {
        // SAFETY: `pid` is the positive PID of our failed child.
        let rc = unsafe { libc::waitpid(pid, &raw mut st, 0) };
        if rc == pid || (rc < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR)) {
            break;
        }
    }
}

#[inline]
unsafe fn raw_errno() -> i32 {
    // SAFETY: `__errno_location` is async-signal-safe on Linux glibc/musl and returns thread-local errno pointer.
    unsafe { *libc::__errno_location() }
}

unsafe fn fail_child(err_w: RawFd, errno: i32) -> ! {
    let bytes = errno.to_ne_bytes();
    let mut off = 0usize;
    while off < bytes.len() {
        // SAFETY: `err_w` is an open pipe fd and `bytes[off..]` is valid stack memory.
        let n = unsafe { libc::write(err_w, bytes[off..].as_ptr().cast(), bytes.len() - off) };
        if n > 0 {
            off += n as usize;
        } else if n < 0 && unsafe { raw_errno() } == libc::EINTR {
            continue;
        } else {
            break;
        }
    }
    // SAFETY: terminates forked child immediately without running destructors or stdio flushes.
    unsafe { libc::_exit(127) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn child_exec(
    err_r: RawFd,
    err_w: RawFd,
    parent_ends: [RawFd; 3],
    mut child_slots: [RawFd; 3],
    owned_child_fds: [RawFd; 4],
    file_fds: [RawFd; 3],
    pgroup: Option<libc::pid_t>,
    cwd_ptr: *const libc::c_char,
    pre_execs: &mut [PreExec],
    exec_ptr: *const libc::c_char,
    argv_ptrs: &[*const libc::c_char],
    envp_ptrs: &[*const libc::c_char],
) -> ! {
    // 1. Close parent pipe ends immediately.
    // SAFETY: `err_r` and each positive `parent_ends` fd were created by `pipe_cloexec` (`>= 3`).
    unsafe {
        libc::close(err_r);
        for fd in parent_ends {
            if fd >= 0 {
                libc::close(fd);
            }
        }
    }

    // 2. Relocate any caller-supplied `Stdio::File` fd `< 3` above stdio before `dup2` onto 0/1/2.
    let mut moved_fds = [-1 as RawFd; 3];
    for dst in 0..3 {
        let src = child_slots[dst];
        if (0..3).contains(&src) {
            // SAFETY: `src` is an open descriptor from caller's `Stdio::File`.
            let moved = unsafe { libc::fcntl(src, libc::F_DUPFD_CLOEXEC, 3) };
            if moved < 0 {
                unsafe { fail_child(err_w, raw_errno()) };
            }
            child_slots[dst] = moved;
            moved_fds[dst] = moved;
        }
    }

    // 3. Duplicate stdin/stdout/stderr onto fds 0/1/2. All `src >= 3`, so `dup2` always clears `FD_CLOEXEC`.
    //    For `Stdio::Inherit` (`src < 0`), clear `FD_CLOEXEC` if that slot is open with `FD_CLOEXEC`, while leaving
    //    genuinely closed stdio slots (`EBADF`) closed.
    for (dst, &src) in child_slots.iter().enumerate() {
        let dst_fd = dst as libc::c_int;
        if src < 0 {
            // SAFETY: `fcntl(F_GETFD/F_SETFD)` on `0..=2` is async-signal-safe.
            let flags = unsafe { libc::fcntl(dst_fd, libc::F_GETFD) };
            if flags >= 0
                && (flags & libc::FD_CLOEXEC) != 0
                && unsafe { libc::fcntl(dst_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } != 0
            {
                unsafe { fail_child(err_w, raw_errno()) };
            }
            continue;
        }
        loop {
            // SAFETY: `src >= 3` is open and `dst_fd` is `0..=2`.
            let rc = unsafe { libc::dup2(src, dst_fd) };
            if rc >= 0 {
                break;
            }
            let e = unsafe { raw_errno() };
            if e != libc::EINTR {
                unsafe { fail_child(err_w, e) };
            }
        }
    }

    // 4. Close all child-side staging fds (`>= 3`, distinct from `err_w`).
    for fd in moved_fds {
        if fd >= 3 && fd != err_w {
            // SAFETY: `fd` was freshly created above by `F_DUPFD_CLOEXEC`.
            unsafe { libc::close(fd) };
        }
    }
    for fd in owned_child_fds {
        if fd >= 3 && fd != err_w {
            // SAFETY: each entry is a distinct pipe end or `/dev/null` fd (`>= 3`).
            unsafe { libc::close(fd) };
        }
    }
    for fd in file_fds {
        if fd >= 3 && fd != err_w {
            // SAFETY: each `Stdio::File` owns a distinct fd; closing after `dup2` prevents leaks even without CLOEXEC.
            unsafe { libc::close(fd) };
        }
    }

    // 4b. Mark every remaining descriptor `>= 3` close-on-exec in the common child path so no ambient non-CLOEXEC fd
    //     from the parent process can leak into any child (including desktop helpers). `err_w` and any
    //     `pre_exec` descriptors (such as Landlock ruleset fds) stay open until `execve` and close atomically there.
    //     When `SYS_close_range` is unavailable, enumerate live fds via `/proc/self/fd` + `getdents64` so open fds
    //     above a lowered `RLIMIT_NOFILE` soft limit are never missed.
    // SAFETY: `close_range` and `cloexec_above_stdio_via_proc` use only async-signal-safe syscalls and stack memory.
    if unsafe { libc::syscall(libc::SYS_close_range, 3 as libc::c_uint, libc::c_uint::MAX, CLOSE_RANGE_CLOEXEC) } != 0
        && let Err(e) = unsafe { cloexec_above_stdio_via_proc() }
    {
        unsafe { fail_child(err_w, e) };
    }

    // 5. Process group (before `pre_exec`, matching `std::process::Command`).
    if let Some(pg) = pgroup {
        // SAFETY: `setpgid` is async-signal-safe.
        if unsafe { libc::setpgid(0, pg) } != 0 {
            unsafe { fail_child(err_w, raw_errno()) };
        }
    }

    // 6. Working directory (before `pre_exec`).
    if !cwd_ptr.is_null() {
        // SAFETY: `cwd_ptr` points to a pre-allocated NUL-terminated path.
        if unsafe { libc::chdir(cwd_ptr) } != 0 {
            unsafe { fail_child(err_w, raw_errno()) };
        }
    }

    // 7. Reset `SIGPIPE` to `SIG_DFL` (Rust's runtime sets `SIG_IGN` at process startup).
    // SAFETY: zeroed `sigaction` with `SIG_DFL` is valid and async-signal-safe.
    unsafe {
        let mut act: libc::sigaction = std::mem::zeroed();
        act.sa_sigaction = libc::SIG_DFL;
        if libc::sigaction(libc::SIGPIPE, &raw const act, std::ptr::null_mut()) != 0 {
            fail_child(err_w, raw_errno());
        }
    }

    // 8. Run registered `pre_exec` hooks in exact registration order.
    for hook in pre_execs.iter_mut() {
        if let Err(err) = hook() {
            let errno = err.raw_os_error().unwrap_or(libc::EINVAL);
            // Never call `Drop` (which could `free` heap memory) after `fork()`.
            std::mem::forget(err);
            unsafe { fail_child(err_w, errno) };
        }
    }

    // 9. Exec the single parent-resolved path via `execve`, propagating its exact kernel errno.
    // SAFETY: `exec_ptr`, `argv_ptrs`, and `envp_ptrs` are valid NUL-terminated C string pointers built before `fork()`.
    unsafe {
        libc::execve(exec_ptr, argv_ptrs.as_ptr(), envp_ptrs.as_ptr());
        fail_child(err_w, raw_errno())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn spawn_captures_stdout_stderr_and_exit_status() {
        let out = Command::new("/bin/sh")
            .args(["-c", "printf out; printf err >&2; exit 7"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert_eq!(out.status.code(), Some(7));
        assert_eq!(out.stdout, b"out");
        assert_eq!(out.stderr, b"err");
    }

    #[test]
    fn spawn_path_lookup_env_clear_and_cwd() {
        let out = Command::new("sh")
            .args(["-c", "pwd; printf '%s|%s' \"$A6_KEEP\" \"$A6_DROP\""])
            .current_dir("/")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("A6_KEEP", "ok")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, b"/\nok|");
    }

    #[test]
    fn spawn_stdin_pipe_and_file_redirection() {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "cat"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"hello-a6").unwrap();
        let mut got = Vec::new();
        io::Read::read_to_end(&mut child.stdout.take().unwrap(), &mut got).unwrap();
        let st1 = child.wait().unwrap();
        assert!(st1.success());
        assert_eq!(got, b"hello-a6");
        // Double wait/try_wait returns cached status without touching waitpid again.
        assert_eq!(child.try_wait().unwrap(), Some(st1));
        assert_eq!(child.wait().unwrap(), st1);
    }

    #[test]
    fn spawn_reports_exact_exec_chdir_and_pre_exec_errnos_without_zombies() {
        // Only a bare name that no `PATH` folder has is a miss. An explicit path goes to the kernel.
        let err = Command::new("/nonexistent/frn-a6-missing").spawn_found().err().unwrap();
        assert_eq!(err.raw_os_error(), Some(libc::ENOENT));
        assert!(matches!(Command::new("frn-a6-missing").spawn_found(), Ok(None)));
        let err = Command::new("frn-a6-missing").spawn().err().unwrap();
        assert_eq!(err.raw_os_error(), Some(libc::ENOENT));

        let err = Command::new("/bin/sh").current_dir("/nonexistent/frn-a6-dir").spawn().err().unwrap();
        assert_eq!(err.raw_os_error(), Some(libc::ENOENT));

        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "exit 0"]);
        // SAFETY: async-signal-safe raw errno return.
        unsafe {
            cmd.pre_exec(|| Err(io::Error::from_raw_os_error(libc::ESTALE)));
        }
        let err = cmd.spawn().err().unwrap();
        assert_eq!(err.raw_os_error(), Some(libc::ESTALE));

        // NUL validation fails before fork with EINVAL.
        let err = Command::new("/bin/sh").arg("bad\0arg").spawn().err().unwrap();
        assert_eq!(err.raw_os_error(), Some(libc::EINVAL));
    }

    #[test]
    fn spawn_leaks_no_extra_fds_and_survives_closed_stdio() {
        // Run both checks in a forked child so parent stdio and inherited runner fds do not interfere.
        let pid = unsafe { crate::tests::fork() }.unwrap();
        if pid == 0 {
            let code = (|| -> i32 {
                // Close every inherited fd >= 3 so we can verify `spawn` itself leaks zero descriptors.
                // SAFETY: `close_range` closes fds `>= 3` inside this dedicated test child.
                if unsafe { libc::syscall(libc::SYS_close_range, 3 as libc::c_uint, libc::c_uint::MAX, 0u32) } != 0 {
                    return 1;
                }
                // 1. O_CLOEXEC hygiene: spawned `/usr/bin/ls /proc/self/fd` sees ONLY 0, 1, 2 plus its own dir fd.
                let Ok(out) = Command::new("/usr/bin/ls")
                    .arg("/proc/self/fd")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
                else {
                    return 2;
                };
                let fds: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap_or("").split_whitespace().collect();
                if !out.status.success() || fds.len() > 4 {
                    return 3;
                }
                // 2. Closed stdio fd collision check: close 0 & 1 before spawning a piped command.
                // SAFETY: closing stdio fds inside dedicated test child only.
                unsafe {
                    libc::close(0);
                    libc::close(1);
                }
                let Ok(out) = Command::new("/bin/sh").args(["-c", "printf collision-ok"]).stdin(Stdio::null()).output()
                else {
                    return 4;
                };
                if out.status.success() && out.stdout == b"collision-ok" { 0 } else { 5 }
            })();
            // SAFETY: exit forked test child immediately.
            unsafe { libc::_exit(code) };
        }
        let mut st: libc::c_int = 0;
        loop {
            let rc = unsafe { libc::waitpid(pid, &raw mut st, 0) };
            if rc == pid {
                break;
            }
        }
        assert!(libc::WIFEXITED(st) && libc::WEXITSTATUS(st) == 0, "spawn fd-hygiene child failed: {st:#x}");
    }

    #[test]
    fn spawn_closes_inherited_non_cloexec_fds_in_child() {
        // Intentionally create a pipe WITHOUT `O_CLOEXEC`: child must NOT inherit either fd.
        let mut fds = [-1 as libc::c_int; 2];
        // SAFETY: `fds` is valid stack storage for two descriptors.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: freshly created pipe fds owned exclusively by this test.
        let r = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let w = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        assert_eq!(unsafe { libc::fcntl(r.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC, 0);
        let check = format!("test ! -e /proc/self/fd/{} && test ! -e /proc/self/fd/{}", r.as_raw_fd(), w.as_raw_fd());
        let st = Command::new("/bin/sh").args(["-c", &check]).stdin(Stdio::null()).status().unwrap();
        assert!(st.success(), "spawned child must not inherit parent non-CLOEXEC fds");
    }

    #[test]
    fn spawn_resolves_path_in_parent_skips_empty_entries_and_preserves_enotdir() {
        let dir = crate::tests::private_dir("spawn-path");
        let file = dir.join("plain");
        std::fs::write(&file, "not-a-dir").unwrap();

        // explicit path through a regular file preserves exact `ENOTDIR` from kernel `execve`.
        let err = Command::new(file.join("child")).spawn().err().unwrap();
        assert_eq!(err.raw_os_error(), Some(libc::ENOTDIR));

        // parent-side PATH lookup skips a directory/non-exec decoy in dir1 and executes dir2/tool.
        let dir1 = dir.join("d1");
        let dir2 = dir.join("d2");
        let cwd_dir = dir.join("cwd");
        std::fs::create_dir_all(dir1.join("mytool")).unwrap(); // directory decoy
        std::fs::create_dir_all(&dir2).unwrap();
        std::fs::create_dir_all(&cwd_dir).unwrap();
        let tool = dir2.join("mytool");
        crate::tests::write_exec(&tool, "#!/bin/sh\nprintf from-d2\n", 0o755);

        let path_val = format!("{}:{}", dir1.display(), dir2.display());
        let out = Command::new("mytool").env_clear().env("PATH", &path_val).stdin(Stdio::null()).output().unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, b"from-d2");

        // Deliberate security policy: empty PATH entry (`""`, leading/trailing `:`) is skipped and NEVER runs `./evil`.
        let evil = cwd_dir.join("eviltool");
        crate::tests::write_exec(&evil, "#!/bin/sh\nprintf pwned\n", 0o755);
        let err = Command::new("eviltool")
            .current_dir(&cwd_dir)
            .env_clear()
            .env("PATH", ":/nonexistent::")
            .stdin(Stdio::null())
            .spawn()
            .err()
            .unwrap();
        assert_eq!(err.raw_os_error(), Some(libc::ENOENT));

        // Relative PATH entries (`bin`, `.`, `./bin`) are skipped too: they never resolve against the child's
        // `current_dir` or frn's own working folder, so a planted `bin/eviltool` in a browsed folder never runs.
        std::fs::create_dir_all(cwd_dir.join("bin")).unwrap();
        crate::tests::write_exec(&cwd_dir.join("bin/eviltool"), "#!/bin/sh\nprintf pwned\n", 0o755);
        assert!(matches!(resolve_program(b"eviltool", Some(b"bin:.:./bin")), Ok(None)));
        let found = resolve_program(b"eviltool", Some(format!("bin:{}", cwd_dir.display()).as_bytes())).unwrap();
        assert_eq!(found.as_deref(), Some(cstring_os(evil.as_os_str()).unwrap().as_c_str()), "control: absolute");
        let err = Command::new("eviltool")
            .current_dir(&cwd_dir)
            .env_clear()
            .env("PATH", "bin:.:./bin")
            .stdin(Stdio::null())
            .spawn()
            .err()
            .unwrap();
        assert_eq!(err.raw_os_error(), Some(libc::ENOENT));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_confirmed_missing_entry_is_a_lookup_miss() {
        use std::os::unix::fs::symlink;
        let dir = crate::tests::private_dir("spawn-entry");
        std::fs::write(dir.join("file"), "").unwrap();
        symlink("gone", dir.join("dangling")).unwrap();
        symlink("loop", dir.join("loop")).unwrap();
        let err = |name: &str, e| entry_err(&cstring_os(dir.join(name).as_os_str()).unwrap(), e);
        for e in [libc::ENOENT, libc::ENOTDIR] {
            assert_eq!(err("gone", e), None);
            assert_eq!(err("file/below", e), None, "lstat gives ENOTDIR");
            assert_eq!(err("dangling", e), Some(e), "the link is there");
            // As when a folder becomes unreadable between the two checks. A loop gives the error also to root.
            assert_eq!(err("loop/below", e), Some(libc::ELOOP), "lstat cannot tell, so its error stays");
        }
        assert_eq!(err("gone", libc::EACCES), Some(libc::EACCES), "not an error of a missing entry");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn spawn_inherit_clears_cloexec_on_open_stdio() {
        // in an isolated child, mark fd 1 with `FD_CLOEXEC`; `Stdio::Inherit` must clear it before exec.
        let (r, w) = pipe_cloexec().unwrap();
        let pid = unsafe { crate::tests::fork() }.unwrap();
        if pid == 0 {
            let code = (|| -> i32 {
                drop(r);
                // SAFETY: inside dedicated test child; duplicate pipe write end onto fd 1 and set `FD_CLOEXEC`.
                if unsafe { libc::dup2(w.as_raw_fd(), 1) } < 0 {
                    return 1;
                }
                drop(w);
                if unsafe { libc::fcntl(1, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
                    return 2;
                }
                let Ok(st) = Command::new("/bin/sh")
                    .args(["-c", "printf inherit-ok"])
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                else {
                    return 3;
                };
                if st.success() { 0 } else { 4 }
            })();
            unsafe { libc::_exit(code) };
        }
        drop(w);
        let mut got = Vec::new();
        io::Read::read_to_end(&mut File::from(r), &mut got).unwrap();
        let mut st: libc::c_int = 0;
        loop {
            if unsafe { libc::waitpid(pid, &raw mut st, 0) } == pid {
                break;
            }
        }
        assert!(libc::WIFEXITED(st) && libc::WEXITSTATUS(st) == 0, "inherit test child failed: {st:#x}");
        assert_eq!(got, b"inherit-ok");
    }

    #[test]
    fn spawn_latches_echild_after_external_reap() {
        // if `waitpid` reports `ECHILD`, `Child` latches `Gone` so subsequent calls never poll a recycled PID.
        let mut child = Command::new("/bin/sh").args(["-c", "exit 0"]).stdin(Stdio::null()).spawn().unwrap();
        let pid = child.id() as libc::pid_t;
        let mut st: libc::c_int = 0;
        loop {
            // SAFETY: `pid` is the positive PID of our just-spawned child.
            if unsafe { libc::waitpid(pid, &raw mut st, 0) } == pid {
                break;
            }
        }
        assert_eq!(child.try_wait().err().and_then(|e| e.raw_os_error()), Some(libc::ECHILD));
        assert!(matches!(child.reaped, ReapState::Gone));
        assert_eq!(child.try_wait().err().and_then(|e| e.raw_os_error()), Some(libc::ECHILD));
        assert_eq!(child.wait().err().and_then(|e| e.raw_os_error()), Some(libc::ECHILD));
    }

    #[test]
    fn spawn_proc_fd_fallback_marks_open_fd_above_lowered_rlimit_nofile() {
        assert_eq!(parse_fd_name(b""), None);
        assert_eq!(parse_fd_name(b"."), None);
        assert_eq!(parse_fd_name(b".."), None);
        assert_eq!(parse_fd_name(b"64a"), None);
        assert_eq!(parse_fd_name(b"9999999999999"), None);
        assert_eq!(parse_fd_name(b"64"), Some(64));

        // verify the `/proc/self/fd` + `getdents64` fallback directly in an isolated forked child where an
        // inheritable non-CLOEXEC fd (64) sits above a lowered `RLIMIT_NOFILE` soft limit (32).
        let pid = unsafe { crate::tests::fork() }.unwrap();
        if pid == 0 {
            let code = (|| -> i32 {
                // SAFETY: isolated forked test child; close all inherited fds >= 3 first.
                if unsafe { libc::syscall(libc::SYS_close_range, 3 as libc::c_uint, libc::c_uint::MAX, 0u32) } != 0 {
                    return 1;
                }
                let mut fds = [-1 as libc::c_int; 2];
                if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                    return 2;
                }
                // Duplicate read end onto fd 64 (dup2 clears FD_CLOEXEC) and close the low pipe fds.
                if unsafe { libc::dup2(fds[0], 64) } != 64 {
                    return 3;
                }
                // Also ensure fd 0 is open without FD_CLOEXEC so we verify stdio slots 0..=2 stay untouched.
                if unsafe { libc::dup2(fds[0], 0) } != 0 {
                    return 11;
                }
                unsafe {
                    libc::close(fds[0]);
                    libc::close(fds[1]);
                }
                if (unsafe { libc::fcntl(64, libc::F_GETFD) } & libc::FD_CLOEXEC) != 0 {
                    return 4;
                }
                // Lower RLIMIT_NOFILE soft limit to 32 while fd 64 remains open.
                let mut rl = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
                if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut rl) } != 0 {
                    return 5;
                }
                rl.rlim_cur = rl.rlim_cur.min(32);
                if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const rl) } != 0 {
                    return 6;
                }
                if unsafe { libc::sysconf(libc::_SC_OPEN_MAX) } != 32 {
                    return 7;
                }
                // Run the fallback helper directly: fd 64 (> 32) must receive FD_CLOEXEC, fd 0 stays clear, dirfd closes.
                if unsafe { cloexec_above_stdio_via_proc() }.is_err() {
                    return 8;
                }
                let flags64 = unsafe { libc::fcntl(64, libc::F_GETFD) };
                if flags64 < 0 || (flags64 & libc::FD_CLOEXEC) == 0 {
                    return 9;
                }
                let flags0 = unsafe { libc::fcntl(0, libc::F_GETFD) };
                if flags0 < 0 || (flags0 & libc::FD_CLOEXEC) != 0 {
                    return 12;
                }
                // Verify dirfd (opened at fd 3) was closed before returning.
                let probe = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
                if probe != 3 {
                    return 10;
                }
                unsafe {
                    libc::close(probe);
                    libc::close(64);
                }
                0
            })();
            // SAFETY: exit isolated forked test child immediately.
            unsafe { libc::_exit(code) };
        }
        let mut st: libc::c_int = 0;
        loop {
            if unsafe { libc::waitpid(pid, &raw mut st, 0) } == pid {
                break;
            }
        }
        assert!(
            libc::WIFEXITED(st) && libc::WEXITSTATUS(st) == 0,
            "proc-fd fallback child failed with status {st:#x} (exit={:?})",
            libc::WIFEXITED(st).then(|| libc::WEXITSTATUS(st))
        );
    }
}
