//! Event-driven Linux directory watching via raw `libc` `inotify` (zero extra crates).
//! Lets the main loop sleep without 1-second stat polling on local filesystems while reloading external edits at once.

use std::collections::HashSet;
use std::path::PathBuf;

/// Result of draining queued filesystem events.
#[derive(Default)]
pub struct WatchHit {
    pub dirs: Vec<PathBuf>,
    /// File paths that saw only content/metadata events (`IN_MODIFY`, `IN_CLOSE_WRITE`, non-dir `IN_ATTRIB`),
    /// routed to open-file reload, live preview refresh, and debounced git without re-listing their folder.
    pub files: Vec<PathBuf>,
    pub overflow: bool,
    /// A watched directory itself moved, was deleted or unmounted, or its watch was dropped by the kernel.
    pub topology: bool,
    /// Job control came during the drain. The hit holds the events that the drain read before that, and the rest wait
    /// in the kernel.
    pub deferred: bool,
    /// A rearm ran its sync, and the tick of the app after it is still owed, as job control came first
    pub tick: bool,
}

fn extend_unique(dst: &mut Vec<PathBuf>, src: Vec<PathBuf>) {
    if dst.is_empty() {
        *dst = src;
    } else if !src.is_empty() {
        let mut have = HashSet::with_capacity(dst.len());
        for p in dst.iter() {
            have.insert(p.clone());
        }
        for p in src {
            if have.insert(p.clone()) {
                dst.push(p);
            }
        }
    }
}

impl WatchHit {
    /// True when the hit asks for no work.
    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty() && self.files.is_empty() && !self.overflow && !self.topology && !self.tick
    }

    /// Adds the work of `other` to this hit. A hit with no folders takes the folders of `other` as they are, and else
    /// one set of its folders keeps out the ones it has. Each hit holds each path once.
    pub fn merge(&mut self, other: WatchHit) {
        extend_unique(&mut self.dirs, other.dirs);
        extend_unique(&mut self.files, other.files);
        self.overflow |= other.overflow;
        self.topology |= other.topology;
        self.deferred |= other.deferred;
        self.tick |= other.tick;
    }
}

#[cfg(feature = "watch")]
mod imp {
    use super::WatchHit;
    use std::borrow::Cow;
    use std::collections::{HashMap, HashSet};
    use std::ffi::{OsStr, OsString};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::{Component, Path, PathBuf};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};

    /// Maximum concurrent off-thread watch admission checks so stalled mounts stay strictly bounded.
    /// Cap concurrent off-thread local-directory admission workers at 4 to prevent thread fan-out on deep trees.
    const MAX_ADMIT_INFLIGHT: usize = 4;

    /// RAII permit keeping the live watch-admission worker count strictly `<= MAX_ADMIT_INFLIGHT` even if the parent
    /// invalidates, clears, or resets `Watcher::admitting` while earlier workers remain blocked.
    struct AdmitPermit(Arc<AtomicUsize>);

    impl AdmitPermit {
        fn try_acquire(counter: &Arc<AtomicUsize>) -> Option<Self> {
            let mut cur = counter.load(Ordering::Acquire);
            loop {
                if cur >= MAX_ADMIT_INFLIGHT {
                    return None;
                }
                match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => return Some(Self(Arc::clone(counter))),
                    Err(next) => cur = next,
                }
            }
        }
    }

    impl Drop for AdmitPermit {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Encodes `(wd, name)` into two normal `Path` components (`<8-hex-wd>/n<name>`) so `Path::eq` and `Path::hash`
    /// form an exact bijection over `(i32, &[u8])` for Linux dirent names (which never contain `/`).
    fn encode_wd_name(buf: &mut Vec<u8>, wd: i32, name: &[u8]) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let v = wd as u32;
        for shift in (0..8).rev() {
            buf.push(HEX[((v >> (shift * 4)) & 0xf) as usize]);
        }
        buf.extend_from_slice(b"/n");
        buf.extend_from_slice(name);
    }

    fn decode_wd_name(key: &Path) -> Option<(i32, &[u8])> {
        let bytes = key.as_os_str().as_bytes();
        if bytes.len() < 10 || &bytes[8..10] != b"/n" {
            return None;
        }
        let hex = std::str::from_utf8(crate::text::slice_to(bytes, 8)).ok()?;
        let wd = u32::from_str_radix(hex, 16).ok()? as i32;
        Some((wd, crate::text::slice_from(bytes, 10)))
    }

    /// Cap active kernel watch descriptors so opening huge nested trees never exhausts `max_user_watches`.
    const MAX_WATCHES: usize = 1024;
    /// Most reads of 4 KiB in one drain (`Watcher::drain`).
    pub const DRAIN_READS: usize = 16;
    const MASK: u32 = libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_MOVED_FROM
        | libc::IN_MOVED_TO
        | libc::IN_MODIFY
        | libc::IN_CLOSE_WRITE
        | libc::IN_ATTRIB
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF
        | libc::IN_ONLYDIR;

    fn is_local_magic(f_type: u64) -> bool {
        matches!(
            f_type,
            0xEF53       // EXT2/EXT3/EXT4
            | 0x9123683E // BTRFS
            | 0x58465342 // XFS
            | 0x01021994 // TMPFS
            | 0xF2F52010 // F2FS
            | 0x2FC12FC1 // ZFS
            | 0x794C7630 // OVERLAYFS
            | 0x3153464A // JFS
            | 0x52654973 // REISERFS
            | 0xCA451A4E // BCACHEFS
            | 0x858458F6 // RAMFS
        )
    }

    fn is_local_fs_name(fs_type: &str) -> bool {
        matches!(
            fs_type,
            "ext2"
                | "ext3"
                | "ext4"
                | "btrfs"
                | "xfs"
                | "tmpfs"
                | "f2fs"
                | "zfs"
                | "overlay"
                | "jfs"
                | "reiserfs"
                | "bcachefs"
                | "ramfs"
        )
    }

    fn unescape_mount_path(raw: &str) -> Cow<'_, str> {
        if !raw.as_bytes().contains(&b'\\') {
            return Cow::Borrowed(raw);
        }
        let mut out = String::with_capacity(raw.len());
        let bytes = raw.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 3 < bytes.len() && bytes[i + 1..i + 4].iter().all(|b| (b'0'..=b'7').contains(b))
            {
                let v = ((bytes[i + 1] - b'0') << 6) | ((bytes[i + 2] - b'0') << 3) | (bytes[i + 3] - b'0');
                out.push(char::from(v));
                i += 4;
            } else {
                let ch = crate::text::str_from(raw, i).chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        Cow::Owned(out)
    }

    /// Admission checks the path and the prefixes built by walking its components, including any `..`.
    /// A mount covering any of those prefixes also covers the full path in this lexical comparison.
    fn parse_mountinfo(path: &Path, info: &str) -> Vec<(PathBuf, bool)> {
        let mut out = Vec::new();
        for line in info.lines() {
            let Some(sep) = crate::simd::find(line, " - ") else { continue };
            let (left, right) = (crate::text::str_to(line, sep), crate::text::str_from(line, sep + 3));
            let Some(raw_mp) = left.split(' ').nth(4) else { continue };
            let Some(fs_type) = right.split(' ').next() else { continue };
            let mp = unescape_mount_path(raw_mp);
            if path.starts_with(mp.as_ref()) {
                out.push((PathBuf::from(mp.into_owned()), is_local_fs_name(fs_type)));
            }
        }
        out
    }

    fn mountinfo_local_entries(path: &Path, mounts: &[(PathBuf, bool)]) -> bool {
        if !path.is_absolute() {
            return true;
        }
        let mut best: Option<(usize, bool)> = None;
        for (mp, local) in mounts {
            if path.starts_with(mp) {
                let len = mp.as_os_str().len();
                if best.is_none_or(|(b, _)| len >= b) {
                    best = Some((len, *local));
                }
            }
        }
        best.is_none_or(|(_, local)| local)
    }

    #[cfg(test)]
    pub fn mountinfo_local_in(path: &Path, info: &str) -> bool {
        mountinfo_local_entries(path, &parse_mountinfo(path, info))
    }

    #[test]
    fn mount_hints_keep_each_parent_and_the_last_mount_at_a_given_path() {
        let info = r"1 0 0:1 / / rw - ext4 root rw
2 1 0:2 / /mnt/data\040set rw - nfs remote rw
3 2 0:3 / /mnt/data\040set/local rw - proc proc rw
4 2 0:4 / /mnt/data\040set/local rw - tmpfs local rw
5 1 0:5 / /mnt/data rw - ext4 other rw";
        let path = Path::new("/mnt//data set/./local/file");
        let mounts = parse_mountinfo(path, info);
        assert!(mountinfo_local_entries(path, &mounts));
        assert!(!mountinfo_local_entries(Path::new("/mnt/data set"), &mounts));
        assert!(mountinfo_local_entries(Path::new("/mnt"), &mounts));
        assert!(!mountinfo_local_in(Path::new("/mnt/data set/../data"), info));
    }

    /// No-follow, no-automount `statx`-only probe returning `(dev, mode)` without invoking `name_to_handle_at`.
    fn statx_dev_mode(dir: i32, rel: &Path) -> Option<(u64, u32)> {
        let c = crate::fsio::cstring(rel).ok()?;
        let empty = if rel.as_os_str().is_empty() { libc::AT_EMPTY_PATH } else { 0 };
        let flags = empty | libc::AT_NO_AUTOMOUNT | libc::AT_SYMLINK_NOFOLLOW;
        // SAFETY: `statx` is plain data and all zero bytes is valid; `c` stays live for the syscall.
        let mut sx: libc::statx = unsafe { std::mem::zeroed() };
        if unsafe { libc::statx(dir, c.as_ptr(), flags, libc::STATX_TYPE, &mut sx) } != 0 {
            return None;
        }
        if sx.stx_attributes & libc::STATX_ATTR_AUTOMOUNT as u64 != 0 || sx.stx_mask & libc::STATX_TYPE == 0 {
            return None;
        }
        Some((libc::makedev(sx.stx_dev_major, sx.stx_dev_minor), u32::from(sx.stx_mode)))
    }

    fn fstatfs_local(fd: i32) -> bool {
        // SAFETY: `fstatfs` writes into valid zero-initialized stack storage for an open descriptor.
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        unsafe { libc::fstatfs(fd, &mut st) == 0 && is_local_magic(st.f_type as u64) }
    }

    fn openat2_flags(base: i32, rel: &Path, flags: libc::c_int) -> Option<std::fs::File> {
        let c = crate::fsio::cstring(rel).ok()?;
        let resolve = libc::RESOLVE_NO_XDEV | libc::RESOLVE_NO_MAGICLINKS;
        crate::fsio::openat2_raw(base, &c, (flags | libc::O_CLOEXEC) as u64, resolve).ok()
    }

    fn openat2_no_xdev(base: i32, rel: &Path) -> Option<std::fs::File> {
        openat2_flags(base, rel, libc::O_PATH | libc::O_DIRECTORY)
    }

    /// Opens `path` as an `O_PATH | O_DIRECTORY` handle on a local kernel filesystem without triggering automounts,
    /// crossing mount boundaries below `anchor` (even for ordinary directories), or following symlinks across mount
    /// boundaries. Reads and parses `/proc/self/mountinfo` once per admission and uses `statx`-only probes
    ///. Always runs off the UI thread when invoked from `Watcher` so a stalled mount cannot freeze input or draw.
    fn open_local_dir(path: &Path, anchor: Option<&Path>) -> Option<std::fs::File> {
        #[cfg(test)]
        crate::tests::wait_if_held(&path.join(".frn-watch-admit"));
        let mounts =
            crate::fsio::read_to_string(Path::new("/proc/self/mountinfo")).ok().map(|s| parse_mountinfo(path, &s));
        let local_hint = |p: &Path| mounts.as_deref().is_none_or(|m| mountinfo_local_entries(p, m));
        if !local_hint(path) {
            return None;
        }
        let start = if path.is_absolute() { Path::new("/") } else { Path::new(".") };
        let first = crate::fsio::open_at(libc::AT_FDCWD, start, libc::O_PATH | libc::O_DIRECTORY).ok()?;
        let (first_dev, _) = statx_dev_mode(first.as_raw_fd(), Path::new(""))?;
        let mut chain: Vec<(PathBuf, u64, std::fs::File)> = vec![(start.to_path_buf(), first_dev, first)];
        let track_anchor = anchor.filter(|a| *a != path && path.starts_with(a));
        let mut below_anchor = track_anchor.is_some_and(|a| a == start);
        for comp in path.components() {
            match comp {
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir => {
                    let cur_fd = chain.last()?.2.as_raw_fd();
                    let next = crate::fsio::open_at(
                        cur_fd,
                        Path::new(".."),
                        libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                    )
                    .ok()?;
                    let (ndev, _) = statx_dev_mode(next.as_raw_fd(), Path::new(""))?;
                    let next_path = chain.last()?.0.join("..");
                    chain.push((next_path, ndev, next));
                }
                Component::Normal(part) => {
                    let cur_dev = chain.last()?.1;
                    let cur_fd = chain.last()?.2.as_raw_fd();
                    let next_path = chain.last()?.0.join(part);
                    if !local_hint(&next_path) {
                        return None;
                    }
                    let at = Path::new(part);
                    // No-follow, no-automount statx first so automount points and foreign symlinks cannot block.
                    let (_, mode) = statx_dev_mode(cur_fd, at)?;
                    let (ndev, next) = if mode & libc::S_IFMT == libc::S_IFLNK {
                        let resolved = openat2_no_xdev(cur_fd, at).or_else(|| {
                            let target = std::fs::read_link(crate::fsio::fd_path(&chain.last()?.2).join(at)).ok()?;
                            if !target.is_absolute() {
                                return None;
                            }
                            chain.iter().rev().find_map(|(ap, adev, afd)| {
                                if *adev != cur_dev {
                                    return None;
                                }
                                let rel = target.strip_prefix(ap).ok()?;
                                let rel = if rel.as_os_str().is_empty() { Path::new(".") } else { rel };
                                openat2_no_xdev(afd.as_raw_fd(), rel)
                            })
                        })?;
                        let (ndev, nmode) = statx_dev_mode(resolved.as_raw_fd(), Path::new(""))?;
                        if (nmode & libc::S_IFMT) != libc::S_IFDIR || ndev != cur_dev {
                            return None;
                        }
                        (ndev, resolved)
                    } else if mode & libc::S_IFMT == libc::S_IFDIR {
                        // Below `anchor`, ordinary directories may not cross mount boundaries either (`RESOLVE_NO_XDEV`).
                        let next = if below_anchor {
                            openat2_flags(cur_fd, at, libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)?
                        } else {
                            crate::fsio::open_at(cur_fd, at, libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
                                .ok()?
                        };
                        let (ndev, _) = statx_dev_mode(next.as_raw_fd(), Path::new(""))?;
                        if ndev != cur_dev && (below_anchor || !fstatfs_local(next.as_raw_fd())) {
                            return None;
                        }
                        (ndev, next)
                    } else {
                        return None;
                    };
                    if track_anchor.is_some_and(|a| next_path == a) {
                        below_anchor = true;
                    }
                    chain.push((next_path, ndev, next));
                }
                Component::Prefix(_) => return None,
            }
        }
        let dir = chain.pop()?.2;
        fstatfs_local(dir.as_raw_fd()).then_some(dir)
    }

    /// True when `path` resides on a known local Linux filesystem reachable without automounts or cross-mount symlinks.
    #[cfg(test)]
    fn is_local_fs(path: &Path) -> bool {
        open_local_dir(path, None).is_some()
    }

    fn wd_insert(set: &mut Vec<i32>, wd: i32) {
        if let Err(i) = set.binary_search(&wd) {
            set.insert(i, wd);
        }
    }

    fn wd_remove(set: &mut Vec<i32>, wd: i32) -> bool {
        if let Ok(i) = set.binary_search(&wd) {
            set.remove(i);
            true
        } else {
            false
        }
    }

    fn wd_get(map: &[(i32, Vec<PathBuf>)], wd: i32) -> &[PathBuf] {
        map.binary_search_by_key(&wd, |&(k, _)| k).ok().map_or(&[], |i| &map[i].1)
    }

    fn wd_get_mut(map: &mut [(i32, Vec<PathBuf>)], wd: i32) -> Option<&mut Vec<PathBuf>> {
        map.binary_search_by_key(&wd, |&(k, _)| k).ok().map(|i| &mut map[i].1)
    }

    fn wd_take(map: &mut Vec<(i32, Vec<PathBuf>)>, wd: i32) -> Vec<PathBuf> {
        map.binary_search_by_key(&wd, |&(k, _)| k).ok().map_or_else(Vec::new, |i| map.remove(i).1)
    }

    fn wd_entry(map: &mut Vec<(i32, Vec<PathBuf>)>, wd: i32) -> &mut Vec<PathBuf> {
        match map.binary_search_by_key(&wd, |&(k, _)| k) {
            Ok(i) => &mut map[i].1,
            Err(i) => {
                map.insert(i, (wd, Vec::new()));
                &mut map[i].1
            }
        }
    }

    pub struct Watcher {
        fd: i32,
        by_path: HashMap<PathBuf, i32>,
        /// Every wanted spelling (symlink or bind-mount alias) that shares one kernel watch descriptor, sorted by `wd`.
        by_wd: Vec<(i32, Vec<PathBuf>)>,
        /// Descriptors frn removed whose final `IN_IGNORED` may still be queued, sorted by `wd`.
        ignoring: Vec<i32>,
        /// Watched entries whose name changed in a watched folder, which a drain that job control stopped did not
        /// rebind yet. The next drain does it first.
        owed: HashSet<PathBuf>,
        /// In-flight off-thread local-directory admission probes (bounded at `MAX_ADMIT_INFLIGHT = 4`).
        /// Rebind/rename invalidation removes only entries under the affected prefix so unrelated watches proceed.
        admitting: Vec<(PathBuf, crate::slow::OneRx<Option<std::fs::File>>)>,
        /// Live worker counter backing RAII `AdmitPermit`s; persists across `admitting` invalidation and `reset()` so
        /// cancelled receivers cannot bypass the 4-worker ceiling.
        admit_live: Arc<AtomicUsize>,
        all_local: bool,
        /// For a test: a count of the steps of the alias work in `drain`, one for each spelling or entry that it
        /// looks at.
        #[cfg(test)]
        pub work: usize,
        /// For a test: runs after each check of a folder in `sync` and after each read of `drain`, so a test can make
        /// job control come there.
        #[cfg(test)]
        pub probe: Option<Box<dyn FnMut()>>,
    }

    impl Watcher {
        pub fn new() -> Option<Self> {
            let mut w = Self {
                fd: -1,
                by_path: crate::new_map(),
                by_wd: Vec::new(),
                ignoring: Vec::new(),
                owed: crate::new_set(),
                admitting: Vec::new(),
                admit_live: Arc::new(AtomicUsize::new(0)),
                #[cfg(test)]
                probe: None,
                #[cfg(test)]
                work: 0,
                all_local: false,
            };
            w.reset().then_some(w)
        }

        /// The current inotify descriptor, or `None` while a failed reset waits for its retry.
        pub fn fd(&self) -> Option<i32> {
            (self.fd >= 0).then_some(self.fd)
        }

        /// True when `path` has a watch.
        #[cfg(test)]
        pub fn watching(&self, path: &std::path::Path) -> bool {
            self.by_path.contains_key(path)
        }

        /// True when every watched path succeeded and lives on a local kernel filesystem.
        pub fn fully_watched(&self) -> bool {
            self.all_local
        }

        /// True when at least one background watch-admission check has completed and is ready to attach.
        pub fn has_ready_admits(&self) -> bool {
            self.admitting.iter().any(|(_, rx)| rx.is_ready())
        }

        #[cfg(test)]
        pub fn live_admits(&self) -> usize {
            self.admit_live.load(Ordering::Acquire)
        }

        /// Swaps in a fresh inotify instance and forgets every mapping so the next sync rebuilds all watches.
        fn reset(&mut self) -> bool {
            // SAFETY: creates a non-blocking, close-on-exec inotify file descriptor.
            let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            self.install(fd)
        }

        fn install(&mut self, fd: i32) -> bool {
            if self.fd >= 0 {
                // SAFETY: closes the previous owned inotify descriptor exactly once.
                unsafe { libc::close(self.fd) };
            }
            self.fd = fd.max(-1);
            self.by_path.clear();
            self.by_wd.clear();
            self.ignoring.clear();
            self.owed.clear();
            self.admitting.clear();
            self.all_local = false;
            self.fd >= 0
        }

        /// Removes a kernel watch; its later `IN_IGNORED` is then known to be stale.
        fn unwatch(&mut self, wd: i32) {
            // SAFETY: `self.fd` is a valid inotify fd; a dead `wd` only fails with EINVAL.
            if self.fd >= 0 && unsafe { libc::inotify_rm_watch(self.fd, wd) } == 0 {
                wd_insert(&mut self.ignoring, wd);
            }
        }

        /// Drops every alias mapped to `wd` and marks the set incomplete so the next sync rebinds them.
        fn forget(&mut self, wd: i32) -> Vec<PathBuf> {
            let paths = wd_take(&mut self.by_wd, wd);
            for p in &paths {
                if self.by_path.get(p.as_path()) == Some(&wd) {
                    self.by_path.remove(p.as_path());
                }
            }
            if !paths.is_empty() {
                self.all_local = false;
            }
            paths
        }

        /// True while rebinds that job control came before wait for the next drain.
        pub fn owes(&self) -> bool {
            !self.owed.is_empty()
        }

        /// Drops only pending admissions at or under `roots` so an old in-flight descriptor cannot attach under a
        /// replaced directory's name while unrelated directories keep their in-flight admissions.
        fn invalidate_admitting(&mut self, roots: &HashSet<PathBuf>) {
            let before = self.admitting.len();
            self.admitting.retain(|(p, _)| !p.ancestors().any(|a| roots.contains(a)));
            if self.admitting.len() != before {
                self.all_local = false;
            }
        }

        fn drop_under(&mut self, roots: &HashSet<PathBuf>) -> HashSet<PathBuf> {
            self.invalidate_admitting(roots);
            let mut doomed = crate::new_set();
            for p in self.by_path.keys() {
                if p.ancestors().any(|a| roots.contains(a)) {
                    doomed.insert(p.clone());
                }
            }
            #[cfg(test)]
            {
                self.work += self.by_path.len();
            }
            if !doomed.is_empty() {
                self.drop_paths(&doomed);
                self.all_local = false;
            }
            doomed
        }

        /// Drops watched entries at or under any path in `roots` grouped by watch descriptor with bounded 32-alias
        /// slices so `input::job_pending()` interrupts promptly even when one `wd` owns many aliases, keeping `by_path`
        /// and `by_wd` synchronized across yields.
        #[inline(never)]
        pub fn drop_subtrees(&mut self, roots: &mut HashSet<PathBuf>) -> bool {
            if roots.is_empty() {
                return true;
            }
            self.invalidate_admitting(roots);
            if crate::input::job_pending() {
                self.all_local = false;
                return false;
            }
            let mut wds: Vec<i32> = Vec::new();
            for (i, (p, &wd)) in self.by_path.iter().enumerate() {
                if i & 31 == 0 && crate::input::job_pending() {
                    self.all_local = false;
                    return false;
                }
                #[cfg(test)]
                {
                    self.work += 1;
                }
                if p.ancestors().any(|a| roots.contains(a)) {
                    wd_insert(&mut wds, wd);
                }
            }
            if wds.is_empty() {
                roots.clear();
                return true;
            }
            self.all_local = false;
            if crate::input::job_pending() {
                return false;
            }
            let mut batch_work = 0usize;
            for wd in wds {
                let mut i = 0;
                while let Some(v) = wd_get_mut(&mut self.by_wd, wd) {
                    while i < v.len() && batch_work < 32 {
                        batch_work += 1;
                        #[cfg(test)]
                        {
                            self.work += 1;
                        }
                        if v[i].ancestors().any(|a| roots.contains(a)) {
                            let last = v.len() - 1;
                            v.swap(i, last);
                            if let Some(p) = v.pop() {
                                self.by_path.remove(p.as_path());
                            }
                        } else {
                            i += 1;
                        }
                    }
                    if i >= v.len() {
                        if v.is_empty() {
                            wd_take(&mut self.by_wd, wd);
                            self.unwatch(wd);
                        }
                        break;
                    }
                    batch_work = 0;
                    self.run_probe();
                    if crate::input::job_pending() {
                        return false;
                    }
                }
            }
            self.run_probe();
            if crate::input::job_pending() {
                return false;
            }
            roots.clear();
            true
        }

        /// Drops the spellings in `paths`, with one pass over the spellings of each descriptor.
        /// A kernel watch stays until its last wanted alias departs.
        fn drop_paths(&mut self, paths: &HashSet<PathBuf>) {
            let mut wds: Vec<i32> = Vec::new();
            for p in paths {
                if let Some(wd) = self.by_path.remove(p.as_path()) {
                    wd_insert(&mut wds, wd);
                }
            }
            for wd in wds {
                let last = wd_get_mut(&mut self.by_wd, wd).is_none_or(|v| {
                    #[cfg(test)]
                    {
                        self.work += v.len();
                    }
                    v.retain(|p| !paths.contains(p.as_path()));
                    v.is_empty()
                });
                if last {
                    wd_take(&mut self.by_wd, wd);
                    self.unwatch(wd);
                }
            }
        }

        /// Synchronizes watched directories with `dirs` using off-thread local-fs admission with bounded wait.
        #[cfg(test)]
        pub fn sync(&mut self, dirs: impl IntoIterator<Item = PathBuf>) -> bool {
            let dirs: Vec<PathBuf> = dirs.into_iter().collect();
            self.sync_with_budget(dirs, Duration::from_millis(200))
        }

        /// Bounded off-thread UI-thread variant of `sync`: shares a tiny total deadline across the batch (5 ms in
        /// production) so fast local filesystems attach watches on the first pass while any stalled mount falls back
        /// to polling without freezing the UI thread.
        pub fn sync_nonblocking(&mut self, dirs: Vec<PathBuf>) -> bool {
            const BUDGET: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 5 });
            self.sync_with_budget(dirs, BUDGET)
        }

        /// Zero-wait variant for tests verifying immediate non-blocking fallback on a stalled admission worker.
        #[cfg(test)]
        pub fn sync_nowait(&mut self, dirs: impl IntoIterator<Item = PathBuf>) -> bool {
            let dirs: Vec<PathBuf> = dirs.into_iter().collect();
            self.sync_with_budget(dirs, Duration::ZERO)
        }

        fn attach_watch(&mut self, path: PathBuf, dir: &std::fs::File) -> Result<bool, ()> {
            self.run_probe();
            if crate::input::job_pending() {
                self.all_local = false;
                return Err(());
            }
            let fd_path = crate::fsio::fd_path(dir);
            let Ok(c) = crate::fsio::cstring(&fd_path) else { return Ok(false) };
            // SAFETY: `self.fd` is valid and `c` names the verified local `O_PATH` directory handle.
            let wd = unsafe { libc::inotify_add_watch(self.fd, c.as_ptr(), MASK) };
            if wd < 0 {
                return Ok(false);
            }
            let paths = wd_entry(&mut self.by_wd, wd);
            if !paths.contains(&path) {
                paths.push(path.clone());
            }
            self.by_path.insert(path, wd);
            Ok(true)
        }

        #[inline(never)]
        fn sync_with_budget(&mut self, dirs: Vec<PathBuf>, wait_budget: Duration) -> bool {
            if crate::input::job_pending() {
                self.all_local = false;
                return false;
            }
            if self.fd < 0 && !self.reset() {
                return true;
            }
            // Reuse the caller's paths for membership. Only new admissions need a second
            // owned path, in the caller's priority order.
            let anchor = dirs.first().cloned();
            let mut missing = Vec::new();
            let mut want = HashSet::with_capacity(dirs.len().min(MAX_WATCHES));
            let mut capped = false;
            for dir in dirs {
                if want.len() >= MAX_WATCHES && !want.contains(dir.as_path()) {
                    capped = true;
                    break;
                }
                if !self.by_path.contains_key(dir.as_path()) && !want.contains(dir.as_path()) {
                    missing.push(dir.clone());
                }
                want.insert(dir);
            }
            let mut stale = crate::new_set();
            for p in self.by_path.keys() {
                if !want.contains(p.as_path()) {
                    stale.insert(p.clone());
                }
            }
            self.drop_paths(&stale);
            self.admitting.retain(|(p, _)| want.contains(p.as_path()));
            let deadline = (!wait_budget.is_zero()).then(|| crate::slow::deadline(wait_budget));
            let mut ok_all = !capped && !want.is_empty();
            for path in missing {
                if crate::input::job_pending() {
                    self.all_local = false;
                    return false;
                }
                if let Some(pos) = self.admitting.iter().position(|(p, _)| p == &path) {
                    match self.admitting[pos].1.try_recv() {
                        Ok(Some(dir)) => {
                            self.admitting.swap_remove(pos);
                            match self.attach_watch(path, &dir) {
                                Ok(true) => {}
                                Ok(false) => ok_all = false,
                                Err(()) => return false,
                            }
                        }
                        Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            self.admitting.swap_remove(pos);
                            ok_all = false;
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => {
                            ok_all = false;
                        }
                    }
                    continue;
                }
                // Never queue an admission behind a stalled listing on the same path.
                let mut rx_opt = None;
                let mut tries = 0u8;
                loop {
                    let Some(permit) = AdmitPermit::try_acquire(&self.admit_live) else {
                        break;
                    };
                    let (tx, rx) = crate::slow::once();
                    let (p, anc) = (path.clone(), anchor.clone());
                    if crate::slow::try_spawn_bg_then(&path, move || {
                        let res = open_local_dir(&p, anc.as_deref());
                        // A replacement can need another admission immediately after the first one.
                        // Release both the permit and the worker's claim on the path before waking the caller.
                        drop(permit);
                        move || tx.send(res)
                    }) {
                        rx_opt = Some(rx);
                        break;
                    }
                    // A different read may be finishing on this path. Yield briefly within the same budget.
                    tries += 1;
                    if deadline.is_none_or(|end| tries >= 8 || Instant::now() >= end) {
                        break;
                    }
                    std::thread::yield_now();
                }
                let Some(rx) = rx_opt else {
                    ok_all = false;
                    continue;
                };
                let got = match deadline {
                    Some(end) => match rx.recv_until(end) {
                        Ok(v) => Some(v),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Some(None),
                    },
                    None => match rx.try_recv() {
                        Ok(v) => Some(v),
                        Err(std::sync::mpsc::TryRecvError::Empty) => None,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(None),
                    },
                };
                match got {
                    Some(Some(dir)) => match self.attach_watch(path, &dir) {
                        Ok(true) => {}
                        Ok(false) => ok_all = false,
                        Err(()) => return false,
                    },
                    Some(None) => ok_all = false,
                    None => {
                        self.admitting.push((path, rx));
                        ok_all = false;
                    }
                }
            }
            if crate::input::job_pending() {
                self.all_local = false;
                return false;
            }
            self.all_local = ok_all;
            true
        }

        /// Drains the queued inotify events without blocking, in at most `DRAIN_READS` reads. The rest waits in the
        /// kernel and keeps the descriptor readable, so the next pass goes on with it after its keys and job control
        ///. When job control waits (`sync`), before the first read or after any read, the hit is
        /// `deferred`: it holds the events read before that, and the rest wait in the kernel. The caller then keeps the
        /// hit and does its work after job control, as that work can read from a stalled mount
        ///. Each changed folder is in the hit with all its spellings, and the drain looks at each spelling of
        /// a descriptor once, after the reads. A watched entry whose name changed is found in one map of the watched
        /// entries, by the descriptor of their folder and their name, which the drain makes once. The drop of the
        /// watches through a replaced link then costs one look per watched folder and level of its path, and one pass
        /// over the spellings of each descriptor. A drain that job control stopped keeps these drops for the next
        /// drain, and the hit asks for a rearm. The spellings of a descriptor that Linux moved,
        /// deleted or unwatched drop the watches below them too, as those watch the old place. The drain keeps them
        /// when it forgets the descriptor, so a name event of the parent that came before in the same drain cannot
        /// lose them.
        #[inline(never)]
        pub fn drain(&mut self) -> WatchHit {
            let mut hit = WatchHit::default();
            if self.fd < 0 {
                return hit;
            }
            if crate::input::job_pending() {
                hit.deferred = true;
                return hit;
            }
            let mut seen = crate::new_set();
            // Descriptors of structurally changed folders, and encoded `(wd, name)` keys for entry renames (`named`)
            // and file content-only events (`content_named`), reusing `HashSet<PathBuf>` with zero extra table types.
            let mut touched: Vec<i32> = Vec::new();
            let mut named: HashSet<PathBuf> = crate::new_set();
            let mut content_named: HashSet<PathBuf> = crate::new_set();
            // The spellings of the descriptors that the drain forgot.
            let mut removed: HashSet<PathBuf> = crate::new_set();
            let mut reads = 0;
            let mut buf = [0u8; 4096];
            let hdr_len = std::mem::size_of::<libc::inotify_event>();
            'read: loop {
                // SAFETY: `self.fd` is non-blocking; `buf` is valid writable storage.
                let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 {
                    match std::io::Error::last_os_error().kind() {
                        std::io::ErrorKind::Interrupted => continue,
                        std::io::ErrorKind::WouldBlock => break,
                        // An unexpected read failure is handled like overflow: reset and reconcile.
                        _ => {
                            hit.overflow = true;
                            break;
                        }
                    }
                }
                if n == 0 {
                    break;
                }
                let n = n as usize;
                let mut off = 0usize;
                while off + hdr_len <= n {
                    // SAFETY: `off + hdr_len <= n`; `read_unaligned` avoids alignment assumptions.
                    let ev = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off).cast::<libc::inotify_event>()) };
                    let step = hdr_len.saturating_add(ev.len as usize);
                    if step == 0 || off + step > n {
                        break;
                    }
                    // The entry name is NUL-padded to `ev.len`; keep its raw bytes so no spelling is lost.
                    let name = &buf[off + hdr_len..off + step];
                    let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
                    off += step;
                    if ev.mask & libc::IN_Q_OVERFLOW != 0 {
                        // Lost events may include IN_IGNORED, so no mapping can be trusted any more.
                        hit.overflow = true;
                        break 'read;
                    }
                    let paths = if ev.mask & libc::IN_IGNORED != 0 {
                        // IGNORED for a watch frn removed is stale, unless the number was reused meanwhile.
                        let stale = wd_remove(&mut self.ignoring, ev.wd);
                        let paths = self.forget(ev.wd);
                        if stale && !paths.is_empty() {
                            self.unwatch(ev.wd);
                        }
                        hit.topology |= !paths.is_empty();
                        paths
                    } else if ev.mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_UNMOUNT) != 0 {
                        let paths = self.forget(ev.wd);
                        if !paths.is_empty() {
                            // MOVE_SELF would keep watching the old inode; drop it so sync binds the path afresh.
                            self.unwatch(ev.wd);
                            hit.topology = true;
                        }
                        paths
                    } else {
                        const ENTRY: u32 = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO;
                        const CONTENT: u32 = libc::IN_MODIFY | libc::IN_CLOSE_WRITE | libc::IN_ATTRIB;
                        if ev.mask & ENTRY != 0 {
                            // A swapped symlink sends no MOVE_SELF to its old target; only the parent sees the name.
                            if !name.is_empty() {
                                let mut key = Vec::with_capacity(10 + name.len());
                                encode_wd_name(&mut key, ev.wd, name);
                                named.insert(PathBuf::from(OsString::from_vec(key)));
                            }
                            wd_insert(&mut touched, ev.wd);
                        } else if ev.mask & libc::IN_ATTRIB != 0 && ((ev.mask & libc::IN_ISDIR) != 0 || name.is_empty())
                        {
                            // Directory permission/metadata changes can affect whether frn can read the folder.
                            wd_insert(&mut touched, ev.wd);
                        } else if ev.mask & CONTENT != 0 && !name.is_empty() {
                            // Content-only file events never trigger a folder re-list.
                            let mut key = Vec::with_capacity(10 + name.len());
                            encode_wd_name(&mut key, ev.wd, name);
                            content_named.insert(PathBuf::from(OsString::from_vec(key)));
                        } else {
                            wd_insert(&mut touched, ev.wd);
                        }
                        Vec::new()
                    };
                    for path in paths {
                        removed.insert(path.clone());
                        if seen.insert(path.clone()) {
                            hit.dirs.push(path);
                        }
                    }
                }
                // Each read is at most 4 KiB, so a queue that keeps filling cannot hold job control back, and the
                // count of reads bounds the work of one pass.
                self.run_probe();
                if crate::input::job_pending() {
                    hit.deferred = true;
                    break;
                }
                reads += 1;
                if reads >= DRAIN_READS {
                    break;
                }
            }
            for &wd in &touched {
                for path in wd_get(&self.by_wd, wd) {
                    #[cfg(test)]
                    {
                        self.work += 1;
                    }
                    if seen.insert(path.clone()) {
                        hit.dirs.push(path.clone());
                    }
                }
            }
            if !content_named.is_empty() {
                let mut seen_files: HashSet<PathBuf> = crate::new_set();
                for encoded in &content_named {
                    let Some((wd, name)) = decode_wd_name(encoded) else { continue };
                    let file_name = OsStr::from_bytes(name);
                    for dir in wd_get(&self.by_wd, wd) {
                        let file_path = dir.join(file_name);
                        if seen_files.insert(file_path.clone()) {
                            hit.files.push(file_path);
                        }
                    }
                }
            }
            let mut invalid = std::mem::take(&mut self.owed);
            invalid.extend(removed);
            if !hit.overflow && !named.is_empty() {
                invalid.extend(self.renamed(&named));
            }
            // An overflow resets all watches below.
            if !hit.overflow && !invalid.is_empty() && hit.deferred {
                self.invalidate_admitting(&invalid);
                self.owed = invalid;
                hit.topology = true;
            } else if !hit.overflow && !invalid.is_empty() {
                // Rebind replaced entries and anything watched through them; other aliases of the inode stay.
                for path in self.drop_under(&invalid) {
                    if seen.insert(path.clone()) {
                        hit.dirs.push(path);
                    }
                }
                self.all_local = false;
                hit.topology = true;
            }
            if hit.overflow {
                // A failed reset leaves no fd; `sync` retries while the caller polls.
                self.reset();
            }
            hit
        }
    }

    impl Watcher {
        /// The watched entries whose name changed in a watched folder: `named` holds encoded `(wd, name)` keys.
        /// Each watched path walks upward to its nearest watched ancestor and checks its encoded `(wd, name)` key
        /// against `named` in O(1), costing O(by_path.len() * unwatched_depth + named.len()) and never growing with
        /// names times spellings.
        #[inline(never)]
        fn renamed(&mut self, named: &HashSet<PathBuf>) -> Vec<PathBuf> {
            let mut found = Vec::new();
            let mut key = Vec::new();
            #[cfg(test)]
            let mut steps = 0usize;
            for path in self.by_path.keys().chain(self.admitting.iter().map(|(p, _)| p)) {
                let mut entry = path.as_path();
                while let Some(parent) = entry.parent() {
                    #[cfg(test)]
                    {
                        steps += 1;
                    }
                    if let Some(&wd) = self.by_path.get(parent) {
                        if let Some(name) = entry.file_name() {
                            key.clear();
                            encode_wd_name(&mut key, wd, name.as_bytes());
                            if named.contains(Path::new(OsStr::from_bytes(&key))) {
                                found.push(path.clone());
                            }
                        }
                        break;
                    }
                    entry = parent;
                }
            }
            #[cfg(test)]
            {
                self.work += steps + named.len();
            }
            found
        }

        #[cfg(test)]
        fn run_probe(&mut self) {
            if let Some(probe) = &mut self.probe {
                probe();
            }
        }

        #[cfg(not(test))]
        fn run_probe(&mut self) {}
    }

    impl Drop for Watcher {
        fn drop(&mut self) {
            if self.fd >= 0 {
                // SAFETY: closes the owned inotify descriptor once on drop.
                unsafe { libc::close(self.fd) };
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::fs;
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};

        /// Independent temp directory, removed on drop even when an assertion fails.
        struct Tmp(PathBuf);

        impl Tmp {
            /// `None` skips the test when the temp dir is not on a local inotify filesystem.
            fn new(tag: &str) -> Option<Self> {
                static N: AtomicU32 = AtomicU32::new(0);
                let n = N.fetch_add(1, Ordering::Relaxed);
                let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
                let dir = std::env::temp_dir().join(format!("frn-watch-{tag}-{}-{n}-{nanos}", std::process::id()));
                fs::create_dir(&dir).ok()?;
                let tmp = Self(dir);
                is_local_fs(&tmp.0).then_some(tmp)
            }
        }

        impl Drop for Tmp {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        fn setup(tag: &str) -> Option<(Tmp, PathBuf, Watcher)> {
            let tmp = Tmp::new(tag)?;
            let d = tmp.0.join("d");
            fs::create_dir(&d).unwrap();
            let w = Watcher::new()?;
            Some((tmp, d, w))
        }

        #[test]
        fn move_self_rebinds_to_replacement() {
            let Some((t, d, mut w)) = setup("mv") else { return };
            w.sync([d.clone()]);
            assert!(w.fully_watched());
            let old = t.0.join("old");
            fs::rename(&d, &old).unwrap();
            fs::create_dir(&d).unwrap();
            let hit = w.drain();
            assert!(hit.topology && hit.dirs.contains(&d));
            assert!(!w.fully_watched());
            w.sync([d.clone()]);
            assert!(w.fully_watched());
            fs::write(d.join("f"), b"x").unwrap();
            assert!(w.drain().dirs.contains(&d));
            fs::write(old.join("g"), b"x").unwrap();
            assert!(w.drain().dirs.is_empty());
        }

        #[test]
        fn moved_folder_rebinds_its_watched_subfolder() {
            // `pkg` moves aside and a new `pkg` with its own `sub` takes its place before the
            // drain, so the drain reads the name events of the root and the move of `pkg` together. The watch of
            // `pkg/sub` binds again to the new folder, and the old one gives it nothing.
            let Some(t) = Tmp::new("mvsub") else { return };
            let (root, pkg, aside) = (t.0.clone(), t.0.join("pkg"), t.0.join("aside"));
            let sub = pkg.join("sub");
            fs::create_dir_all(&sub).unwrap();
            let Some(mut w) = Watcher::new() else { return };
            let dirs = || [root.clone(), pkg.clone(), sub.clone()];
            w.sync(dirs());
            assert!(w.fully_watched());
            fs::rename(&pkg, &aside).unwrap();
            fs::create_dir_all(&sub).unwrap();
            let hit = w.drain();
            assert!(hit.topology && hit.dirs.contains(&pkg) && hit.dirs.contains(&sub));
            w.sync(dirs());
            assert!(w.fully_watched());
            fs::write(sub.join("f"), b"x").unwrap();
            assert!(w.drain().dirs.contains(&sub), "the new subfolder has no watch");
            fs::write(aside.join("sub").join("g"), b"x").unwrap();
            assert!(!w.drain().dirs.contains(&sub), "the old subfolder still has the watch");
        }

        #[test]
        fn replaced_symlink_rebinds_its_watched_subfolder_when_the_old_target_moves() {
            // the link `ln` gets a new target, and then its old target moves, before the drain. The
            // move forgets the spelling `ln` before the drain looks at the name event of the root. The watch of
            // `ln/sub` binds again to the new target, and the old target gives it nothing.
            let Some((t, d, mut w)) = setup("swapsub") else { return };
            let (root, ln, d2) = (t.0.clone(), t.0.join("ln"), t.0.join("d2"));
            let (tmp, aside) = (t.0.join("tmp"), t.0.join("aside"));
            fs::create_dir_all(d.join("sub")).unwrap();
            fs::create_dir_all(d2.join("sub")).unwrap();
            std::os::unix::fs::symlink(&d, &ln).unwrap();
            let sub = ln.join("sub");
            let dirs = || [root.clone(), ln.clone(), sub.clone()];
            w.sync(dirs());
            assert!(w.fully_watched());
            std::os::unix::fs::symlink(&d2, &tmp).unwrap();
            fs::rename(&tmp, &ln).unwrap();
            fs::rename(&d, &aside).unwrap();
            let hit = w.drain();
            assert!(hit.topology && hit.dirs.contains(&ln) && hit.dirs.contains(&sub));
            w.sync(dirs());
            assert!(w.fully_watched());
            fs::write(d2.join("sub").join("new"), b"x").unwrap();
            assert!(w.drain().dirs.contains(&sub), "the subfolder of the new target has no watch");
            fs::write(aside.join("sub").join("old"), b"x").unwrap();
            assert!(!w.drain().dirs.contains(&sub), "the subfolder of the old target still has the watch");
        }

        #[test]
        fn replaced_symlink_rebinds_a_watched_subfolder_below_a_folder_that_has_no_watch() {
            // the root and `ln/sub` have watches, and `ln` has none. `ln` gets a new target, and
            // the old target stays where it is, so only the root sees the name, and the old `sub` gets no event of its
            // own. The watch of `ln/sub` binds again to the new target, and the old target gives it nothing.
            let Some((t, d, mut w)) = setup("gapsub") else { return };
            let (root, ln, d2, tmp) = (t.0.clone(), t.0.join("ln"), t.0.join("d2"), t.0.join("tmp"));
            fs::create_dir_all(d.join("sub")).unwrap();
            fs::create_dir_all(d2.join("sub")).unwrap();
            std::os::unix::fs::symlink(&d, &ln).unwrap();
            let sub = ln.join("sub");
            let dirs = || [root.clone(), sub.clone()];
            w.sync(dirs());
            assert!(w.fully_watched());
            std::os::unix::fs::symlink(&d2, &tmp).unwrap();
            fs::rename(&tmp, &ln).unwrap();
            let hit = w.drain();
            assert!(hit.topology && hit.dirs.contains(&sub), "the drain kept the watch of the old target");
            w.sync(dirs());
            assert!(w.fully_watched());
            fs::write(d2.join("sub").join("new"), b"x").unwrap();
            assert!(w.drain().dirs.contains(&sub), "the subfolder of the new target has no watch");
            fs::write(d.join("sub").join("old"), b"x").unwrap();
            assert!(!w.drain().dirs.contains(&sub), "the subfolder of the old target still has the watch");
        }

        #[test]
        fn alias_survives_removing_one_spelling() {
            let Some((t, d, mut w)) = setup("alias") else { return };
            let ln = t.0.join("ln");
            std::os::unix::fs::symlink(&d, &ln).unwrap();
            w.sync([d.clone(), ln.clone()]);
            assert!(w.fully_watched());
            fs::write(d.join("a"), b"x").unwrap();
            let hit = w.drain();
            assert!(hit.dirs.contains(&d) && hit.dirs.contains(&ln));
            w.sync([ln.clone()]);
            assert!(w.fully_watched());
            fs::write(d.join("b"), b"x").unwrap();
            let hit = w.drain();
            assert!(hit.dirs.contains(&ln) && !hit.dirs.contains(&d));
        }

        #[test]
        fn replaced_symlink_rebinds_to_new_target() {
            let Some((t, d, mut w)) = setup("swap") else { return };
            let (root, ln, d2, tmp) = (t.0.to_path_buf(), t.0.join("ln"), t.0.join("d2"), t.0.join("tmp"));
            fs::create_dir(&d2).unwrap();
            std::os::unix::fs::symlink(&d, &ln).unwrap();
            w.sync([root.clone(), ln.clone()]);
            assert!(w.fully_watched());
            std::os::unix::fs::symlink(&d2, &tmp).unwrap();
            fs::rename(&tmp, &ln).unwrap();
            let hit = w.drain();
            assert!(hit.topology && hit.dirs.contains(&ln));
            w.sync([root.clone(), ln.clone()]);
            assert!(w.fully_watched());
            fs::write(d.join("old"), b"x").unwrap();
            assert!(!w.drain().dirs.contains(&ln));
            fs::write(d2.join("new"), b"x").unwrap();
            assert!(w.drain().dirs.contains(&ln));
        }

        #[test]
        fn delete_then_recreate_rewatches() {
            let Some((_t, d, mut w)) = setup("rm") else { return };
            w.sync([d.clone()]);
            assert!(w.fully_watched());
            fs::remove_dir(&d).unwrap();
            let hit = w.drain();
            assert!(hit.topology && hit.dirs.contains(&d));
            w.sync([d.clone()]);
            assert!(!w.fully_watched());
            fs::create_dir(&d).unwrap();
            w.sync([d.clone()]);
            assert!(w.fully_watched());
            fs::write(d.join("f"), b"x").unwrap();
            assert!(w.drain().dirs.contains(&d));
        }

        #[test]
        fn overflow_reset_and_failed_reset_recover() {
            let Some((_t, d, mut w)) = setup("ovf") else { return };
            w.sync([d.clone()]);
            let old = w.fd;
            assert!(w.reset());
            assert_ne!(w.fd, old);
            assert!(!w.fully_watched() && w.by_wd.is_empty() && w.by_path.is_empty());
            // Injected failed descriptor creation: no fd, quiet drain, and sync retries.
            w.install(-1);
            assert!(w.fd().is_none() && !w.fully_watched());
            assert!(w.drain().dirs.is_empty());
            w.sync([d.clone()]);
            assert!(w.fd().is_some() && w.fully_watched());
            fs::write(d.join("f"), b"x").unwrap();
            assert!(w.drain().dirs.contains(&d));
        }

        fn fdinfo_inodes(fd: i32) -> HashSet<u64> {
            let text = fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).unwrap_or_default();
            text.lines()
                .filter(|line| line.starts_with("inotify "))
                .filter_map(|line| {
                    line.split_whitespace()
                        .find_map(|tok| tok.strip_prefix("ino:"))
                        .and_then(|hex| u64::from_str_radix(hex, 16).ok())
                })
                .collect()
        }

        #[test]
        fn drop_subtrees_rebinds_kernel_watch_without_parent_event() {
            use std::os::unix::fs::MetadataExt;
            let Some((t, d1, mut w)) = setup("rebind") else { return };
            let (d2, ln, tmp) = (t.0.join("d2"), t.0.join("ln"), t.0.join("tmp"));
            fs::create_dir_all(d1.join("sub")).unwrap();
            fs::create_dir_all(d2.join("sub")).unwrap();
            std::os::unix::fs::symlink(&d1, &ln).unwrap();
            let sub = ln.join("sub");
            // Watch ONLY `ln` and `ln/sub` (NOT parent `t.0`), so retargeting `ln` produces zero parent-dir events.
            w.sync([ln.clone(), sub.clone()]);
            assert!(w.fully_watched());
            let (ino1, sub1) = (fs::metadata(&d1).unwrap().ino(), fs::metadata(d1.join("sub")).unwrap().ino());
            let (ino2, sub2) = (fs::metadata(&d2).unwrap().ino(), fs::metadata(d2.join("sub")).unwrap().ino());
            let before = fdinfo_inodes(w.fd().unwrap());
            assert!(before.contains(&ino1) && before.contains(&sub1), "watching old inodes: {before:?}");

            std::os::unix::fs::symlink(&d2, &tmp).unwrap();
            fs::rename(&tmp, &ln).unwrap();
            assert!(w.drain().is_empty(), "parent is unwatched so kernel emits no event");

            let mut roots = HashSet::from([ln.clone()]);
            assert!(w.drop_subtrees(&mut roots));
            assert!(!w.fully_watched() && !w.watching(&ln) && !w.watching(&sub));
            w.sync([ln.clone(), sub.clone()]);
            assert!(w.fully_watched() && w.watching(&ln) && w.watching(&sub));

            let after = fdinfo_inodes(w.fd().unwrap());
            assert!(after.contains(&ino2) && after.contains(&sub2), "watching new inodes: {after:?}");
            assert!(!after.contains(&ino1) && !after.contains(&sub1), "old inodes unwatched: {after:?}");

            fs::write(d2.join("sub/new"), b"x").unwrap();
            assert!(w.drain().dirs.contains(&sub), "new target subtree delivers events");
            fs::write(d1.join("sub/old"), b"x").unwrap();
            assert!(w.drain().dirs.is_empty(), "old target subtree delivers nothing");
        }

        #[test]
        fn drop_subtrees_groups_by_wd_without_rescanning_aliases() {
            let Some((t, d1, mut w)) = setup("wdgroup") else { return };
            let n = 80usize;
            let mut aliases = Vec::with_capacity(n);
            for i in 0..n {
                let ln = t.0.join(format!("a{i:03}"));
                std::os::unix::fs::symlink(&d1, &ln).unwrap();
                aliases.push(ln);
            }
            assert!(w.sync(aliases.clone()) && w.fully_watched());
            assert_eq!(w.by_wd.len(), 1, "all N symlink aliases share one kernel watch descriptor");
            w.work = 0;
            let mut roots = HashSet::from([t.0.clone()]);
            assert!(w.drop_subtrees(&mut roots) && roots.is_empty());
            assert!(w.by_path.is_empty() && w.by_wd.is_empty());
            // Discovery touches N paths + one alias-vector pass touches N aliases = 2N (NOT quadratic chunk rescans!).
            assert!(w.work <= 3 * n, "grouped drop_subtrees stayed O(N): work={}, n={n}", w.work);
        }

        #[test]
        fn drop_subtrees_yields_mid_single_wd_consistently() {
            let Some((t, d1, mut w)) = setup("wdmid") else { return };
            let n = 96usize;
            let mut aliases = Vec::with_capacity(n);
            for i in 0..n {
                let ln = t.0.join(format!("m{i:03}"));
                std::os::unix::fs::symlink(&d1, &ln).unwrap();
                aliases.push(ln);
            }
            assert!(w.sync(aliases) && w.fully_watched());
            assert_eq!(w.by_wd.len(), 1);
            let probes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let p_clone = std::sync::Arc::clone(&probes);
            w.probe = Some(Box::new(move || {
                p_clone.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }));
            let mut roots = HashSet::from([t.0.clone()]);
            assert!(w.drop_subtrees(&mut roots) && roots.is_empty());
            // 96 aliases in ONE wd must hit the 32-alias probe checkpoint multiple times (not once per wd).
            assert!(
                probes.load(std::sync::atomic::Ordering::Relaxed) >= 3,
                "single-wd drop_subtrees yielded/probed every 32 aliases"
            );
            assert!(w.by_path.is_empty() && w.by_wd.is_empty());
        }

        #[test]
        fn rebind_and_rename_invalidate_pending_admissions() {
            use std::os::unix::fs::MetadataExt;
            let Some((t, d1, mut w)) = setup("admit_rebind") else { return };
            let d2 = t.0.join("d2");
            let keep = t.0.join("keep");
            fs::create_dir(&d2).unwrap();
            fs::create_dir(&keep).unwrap();
            let (ino1, ino2, ino_keep) = (
                fs::metadata(&d1).unwrap().ino(),
                fs::metadata(&d2).unwrap().ino(),
                fs::metadata(&keep).unwrap().ino(),
            );
            let ln = t.0.join("ln");
            std::os::unix::fs::symlink(&d1, &ln).unwrap();

            // 1. drop_subtrees drops ONLY pending admissions under `ln`, keeping unrelated pending `keep` intact!
            let (tx1, rx1) = crate::slow::once();
            tx1.send(open_local_dir(&ln, None));
            w.admitting.push((ln.clone(), rx1));
            let (tx_keep, rx_keep) = crate::slow::once();
            tx_keep.send(open_local_dir(&keep, None));
            w.admitting.push((keep.clone(), rx_keep));

            let tmp = t.0.join("ln.new");
            std::os::unix::fs::symlink(&d2, &tmp).unwrap();
            fs::rename(&tmp, &ln).unwrap();

            let mut roots = HashSet::from([ln.clone()]);
            assert!(w.drop_subtrees(&mut roots));
            assert!(
                !w.admitting.iter().any(|(p, _)| p == &ln),
                "pending admission under replaced root must be dropped"
            );
            assert!(
                w.admitting.iter().any(|(p, _)| p == &keep) && w.has_ready_admits(),
                "rebind of `ln` must NOT invalidate unrelated pending watch `keep`"
            );

            // Next sync attaches the preserved `keep` admission AND opens fresh `d2` (ino2) for `ln` (never old ino1).
            assert!(w.sync([ln.clone(), keep.clone()]) && w.fully_watched());
            let inos = fdinfo_inodes(w.fd().unwrap());
            assert!(
                inos.contains(&ino2) && inos.contains(&ino_keep) && !inos.contains(&ino1),
                "must watch new target ino2 + preserved keep only: {inos:?}"
            );

            // 2. Parent directory rename event (`drain` -> `renamed`) invalidates `ln` while preserving unrelated `keep2`.
            let keep2 = t.0.join("keep2");
            fs::create_dir(&keep2).unwrap();
            assert!(w.sync([t.0.clone()]) && w.fully_watched());
            let (tx2, rx2) = crate::slow::once();
            tx2.send(open_local_dir(&d2, None));
            w.admitting.push((ln.clone(), rx2));
            let (tx_keep2, rx_keep2) = crate::slow::once();
            tx_keep2.send(open_local_dir(&keep2, None));
            w.admitting.push((keep2.clone(), rx_keep2));

            let tmp2 = t.0.join("ln.new2");
            std::os::unix::fs::symlink(&d1, &tmp2).unwrap();
            fs::rename(&tmp2, &ln).unwrap();
            let hit = w.drain();
            assert!(hit.topology, "parent rename should trigger topology invalidation");
            assert!(
                !w.admitting.iter().any(|(p, _)| p == &ln),
                "drain must invalidate pending admission for renamed entry"
            );
            assert!(
                w.admitting.iter().any(|(p, _)| p == &keep2),
                "parent rename of `ln` must NOT invalidate unrelated pending admission `keep2`"
            );
        }

        #[test]
        fn parallel_admission_workers_capped_at_four() {
            let _w2a = crate::tests::w2a_hold_guard();
            assert_eq!(MAX_ADMIT_INFLIGHT, 4);
            let Some((t, _d0, mut w)) = setup("s7cap") else { return };
            let mut dirs = Vec::new();
            let mut guards = Vec::new();
            for i in 0..6 {
                let d = t.0.join(format!("d{i}"));
                fs::create_dir(&d).unwrap();
                let gate = d.join(".frn-watch-admit");
                crate::tests::hold(&gate);
                guards.push(crate::tests::Unhold(gate));
                dirs.push(d);
            }
            assert!(w.sync_nowait(dirs.clone()));
            assert!(
                w.admitting.len() <= 4,
                "in-flight admission workers must be capped at 4, got {}",
                w.admitting.len()
            );
            drop(guards);
            // Once released, subsequent sync finishes admitting all 6 directories.
            let end = Instant::now() + Duration::from_secs(5);
            while !w.fully_watched() && Instant::now() < end {
                assert!(w.sync(dirs.clone()));
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(w.fully_watched());
        }

        #[test]
        fn live_admit_permit_survives_invalidation_and_reset() {
            let _w2a = crate::tests::w2a_hold_guard();
            let Some((t, _d0, mut w)) = setup("s7permit") else { return };
            let mut blocked = Vec::new();
            let mut guards = Vec::new();
            for i in 0..4 {
                let d = t.0.join(format!("b{i}"));
                fs::create_dir(&d).unwrap();
                let gate = d.join(".frn-watch-admit");
                crate::tests::hold(&gate);
                guards.push(crate::tests::Unhold(gate));
                blocked.push(d);
            }
            let mut fresh = Vec::new();
            for i in 0..4 {
                let d = t.0.join(format!("f{i}"));
                fs::create_dir(&d).unwrap();
                fresh.push(d);
            }
            assert!(w.sync_nowait(blocked.clone()));
            assert_eq!(w.admitting.len(), 4);
            assert_eq!(w.live_admits(), 4);

            // Invalidate all pending receivers via `drop_subtrees` AND `reset()`: live permits must stay at 4.
            let mut roots: HashSet<PathBuf> = blocked.iter().cloned().collect();
            assert!(w.drop_subtrees(&mut roots));
            assert!(w.admitting.is_empty());
            assert!(w.reset());
            assert_eq!(w.live_admits(), 4, "cancelled receivers must not free live worker permits");

            // Attempting to admit 4 fresh dirs while the 4 old workers are still blocked spawns ZERO new workers.
            assert!(w.sync_nowait(fresh.clone()));
            assert!(w.admitting.is_empty(), "permit cap must block new spawns until live workers exit");
            assert_eq!(w.live_admits(), 4);

            // Releasing the 4 old gates frees all 4 permits so the fresh dirs admit cleanly.
            drop(guards);
            let end = Instant::now() + Duration::from_secs(5);
            while w.live_admits() > 0 && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(w.live_admits(), 0);
            assert!(w.sync(fresh) && w.fully_watched());
        }

        #[test]
        fn stalled_key_does_not_queue_or_starve_healthy_watch() {
            let _w2a = crate::tests::w2a_hold_guard();
            let Some((t, _d0, mut w)) = setup("b4try") else { return };
            let stalled = t.0.join("stalled");
            let healthy = t.0.join("healthy");
            fs::create_dir(&stalled).unwrap();
            fs::create_dir(&healthy).unwrap();
            crate::tests::hold(&stalled);
            let unhold = crate::tests::Unhold(stalled.clone());
            let key = stalled.clone();
            let holder = std::thread::spawn(move || crate::slow::now(&key, || {}));
            crate::tests::wait_at(&stalled);

            assert!(w.sync([stalled.clone(), healthy.clone()]));
            assert!(!w.fully_watched());
            assert!(w.watching(&healthy), "healthy dir must attach without stalling behind busy key");
            assert_eq!(crate::slow::queued_for_key(&stalled), 0, "try_spawn_bg must never queue behind stalled key");
            assert_eq!(w.live_admits(), 0, "rejected try_spawn_bg must release its permit immediately");

            drop(unhold);
            assert_eq!(holder.join().unwrap(), Some(()));
        }
    }
}

#[cfg(not(feature = "watch"))]
mod imp {
    use super::WatchHit;
    use std::collections::HashSet;
    use std::path::PathBuf;

    pub struct Watcher;

    impl Watcher {
        pub fn new() -> Option<Self> {
            None
        }
        pub fn fd(&self) -> Option<i32> {
            None
        }
        pub fn fully_watched(&self) -> bool {
            false
        }
        pub fn has_ready_admits(&self) -> bool {
            false
        }
        pub fn owes(&self) -> bool {
            false
        }
        pub fn drain(&mut self) -> WatchHit {
            WatchHit::default()
        }
        pub fn drop_subtrees(&mut self, _roots: &mut HashSet<PathBuf>) -> bool {
            true
        }
        pub fn sync_nonblocking(&mut self, _dirs: Vec<PathBuf>) -> bool {
            true
        }
    }
}

pub use imp::Watcher;
#[cfg(all(test, feature = "watch"))]
pub use imp::{DRAIN_READS, mountinfo_local_in};
