//! The folder tree: a flat list of the visible rows, in display order, built from the set of open folders.
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
#[cfg(feature = "git")]
use std::path::Component;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    data: Arc<RowData>,
    /// 32 bits, so that a row is 16 B: a listing and each view of it hold one `Row` for each item.
    pub depth: u32,
    pub open: bool,
}

/// Shared parent directory path and identity for every row in a listing.
#[derive(Clone, Debug, PartialEq)]
struct DirMeta {
    path: PathBuf,
    key: Option<Key>,
}

/// The name, shared-parent path, and identity shared by the listing and every view of the row.
#[derive(Clone, Debug)]
pub struct RowData {
    /// Shared folder path and parent key (one allocation per listed folder, 8 B per row).
    parent: Arc<DirMeta>,
    pub name: String,
    folded: Option<Box<str>>,
    /// What few rows have. An ordinary row (a UTF-8 name that is clean for display, not a symlink) pays 8 B inline
    /// and 0 B heap for all of it.
    rare: Option<Box<Rare>>,
    /// Item identity key (valid when `has_ident` is true; parent key is shared once in `parent.key`).
    key: Key,
    has_ident: bool,
    pub dir: bool,
    /// True for a synthetic non-file note row (e.g. when a folder exceeds `DIR_CAP`).
    pub note: bool,
}

#[derive(Clone, Debug, Default)]
struct Rare {
    /// Native leaf filename when it differs from `name` (non-UTF-8 entries or compacted folder chains).
    raw_leaf: Option<Box<OsStr>>,
    /// Cached `text::clean(&name)` when `name` contains tabs, control, bidi, or invisible characters; `None` when
    /// `name` is already display-clean.
    cleaned: Option<Box<str>>,
    /// Symlink target folder key.
    target: Option<Option<Key>>,
}

impl PartialEq for RowData {
    fn eq(&self, other: &Self) -> bool {
        self.note == other.note
            && self.dir == other.dir
            && self.parent.path == other.parent.path
            && self.leaf() == other.leaf()
            && self.name == other.name
            && self.folded == other.folded
            && self.cleaned() == other.cleaned()
            && self.ident() == other.ident()
    }
}

impl RowData {
    /// Sanitized single-line display name for drawing in the tree without per-frame allocations.
    pub fn display_name(&self) -> &str {
        self.cleaned().unwrap_or(&self.name)
    }

    fn cleaned(&self) -> Option<&str> {
        self.rare.as_deref()?.cleaned.as_deref()
    }

    fn raw_leaf(&self) -> Option<&OsStr> {
        self.rare.as_deref()?.raw_leaf.as_deref()
    }

    fn target(&self) -> Option<Option<Key>> {
        self.rare.as_deref()?.target
    }

    fn set_target(&mut self, target: Option<Option<Key>>) {
        if target.is_some() || self.rare.is_some() {
            self.rare.get_or_insert_default().target = target;
        }
    }

    #[inline]
    fn leaf(&self) -> &OsStr {
        if self.note { OsStr::new("") } else { self.raw_leaf().unwrap_or_else(|| OsStr::new(self.name.as_str())) }
    }

    /// Reconstructs the full native path of this row on demand from its shared parent folder + leaf.
    #[inline(never)]
    pub fn path(&self) -> PathBuf {
        let mut buf = PathBuf::with_capacity(self.parent.path.as_os_str().len() + 1 + self.leaf().len());
        self.path_in(&mut buf);
        buf
    }

    /// The same path as `path()`, written into `buf`, so a loop over rows reuses one allocation.
    #[inline(never)]
    pub fn path_in<'a>(&self, buf: &'a mut PathBuf) -> &'a Path {
        buf.clear();
        if !self.note {
            buf.push(&self.parent.path);
            buf.push(self.leaf());
        }
        buf
    }

    /// Borrowed parent directory path (`None` on synthetic note rows or root-less paths), zero allocations.
    #[inline(never)]
    pub fn parent_dir(&self) -> Option<&Path> {
        if self.note || (self.parent.path.as_os_str().is_empty() && self.leaf().is_empty()) {
            None
        } else {
            Some(self.parent.path.as_path())
        }
    }

    /// Borrowed native leaf filename (`None` on synthetic note rows or empty paths), zero allocations.
    #[inline(never)]
    pub fn file_name(&self) -> Option<&OsStr> {
        let leaf = self.leaf();
        (!self.note && !leaf.is_empty()).then_some(leaf)
    }

    /// Zero-allocation equality check against a full `Path`.
    #[inline(never)]
    pub fn path_eq(&self, other: &Path) -> bool {
        if self.note {
            return other.as_os_str().is_empty();
        }
        let leaf = self.leaf();
        if leaf.is_empty() {
            return other == self.parent.path.as_path();
        }
        other.file_name() == Some(leaf) && other.parent() == Some(self.parent.path.as_path())
    }

    /// Zero-allocation `row.path().starts_with(prefix)`.
    #[inline(never)]
    pub fn starts_with_path(&self, prefix: &Path) -> bool {
        if self.note {
            return prefix.as_os_str().is_empty();
        }
        if self.parent.path.as_os_str().is_empty() {
            return Path::new(self.leaf()).starts_with(prefix);
        }
        self.parent.path.starts_with(prefix) || self.path_eq(prefix)
    }

    /// Allocates the relative path stripped against `base`.
    #[cfg(test)]
    pub fn strip_prefix_path(&self, base: &Path) -> Option<PathBuf> {
        if self.note {
            return None;
        }
        if self.parent.path.as_path() == base {
            return Some(PathBuf::from(self.leaf()));
        }
        self.parent.path.strip_prefix(base).ok().map(|rel| rel.join(self.leaf()))
    }

    /// Full item identity reconstructed from the shared parent key + per-row item key.
    #[inline(never)]
    pub fn ident(&self) -> Option<Ident> {
        if !self.has_ident {
            return None;
        }
        let parent = self.parent.key?;
        Some(Ident { parent, key: self.key, target: self.target() })
    }

    #[inline]
    fn parent_key(&self) -> Option<Key> {
        self.has_ident.then_some(self.parent.key).flatten()
    }

    #[inline]
    fn set_ident(&mut self, ident: Option<Ident>) {
        match ident {
            Some(id) => {
                if self.parent.key != Some(id.parent) {
                    self.parent = Arc::new(DirMeta { path: self.parent.path.clone(), key: Some(id.parent) });
                }
                self.key = id.key;
                self.set_target(id.target);
                self.has_ident = true;
            }
            None => {
                self.key = Key::ZERO;
                self.set_target(None);
                self.has_ident = false;
            }
        }
    }
}

impl std::ops::Deref for Row {
    type Target = RowData;
    fn deref(&self) -> &RowData {
        &self.data
    }
}

impl Row {
    #[inline(never)]
    fn in_dir(
        parent: Arc<DirMeta>,
        raw_leaf: Option<Box<OsStr>>,
        name: String,
        dir: bool,
        key: Option<Key>,
        target: Option<Option<Key>>,
    ) -> Self {
        let folded = fold(&name).map(String::into_boxed_str);
        let cleaned = clean_opt(&name).map(String::into_boxed_str);
        let has_ident = key.is_some() && parent.key.is_some();
        let target = target.filter(|_| has_ident);
        let rare = raw_leaf.is_some() || cleaned.is_some() || target.is_some();
        Self {
            data: Arc::new(RowData {
                parent,
                name,
                folded,
                rare: rare.then(|| Box::new(Rare { raw_leaf, cleaned, target })),
                key: key.unwrap_or(Key::ZERO),
                has_ident,
                dir,
                note: false,
            }),
            depth: 0,
            open: false,
        }
    }

    #[inline(never)]
    fn new(path: PathBuf, name: String, dir: bool, ident: Option<Ident>) -> Self {
        let (parent_path, leaf_os) = match (path.parent(), path.file_name()) {
            (Some(p), Some(l)) => (p.to_path_buf(), l),
            _ => (path.clone(), OsStr::new("")),
        };
        let raw_leaf = (leaf_os != OsStr::new(name.as_str())).then(|| Box::<OsStr>::from(leaf_os));
        let parent = Arc::new(DirMeta { path: parent_path, key: ident.map(|id| id.parent) });
        Self::in_dir(parent, raw_leaf, name, dir, ident.map(|id| id.key), ident.and_then(|id| id.target))
    }

    fn note_row(name: String, depth: usize) -> Self {
        let cleaned = clean_opt(&name).map(String::into_boxed_str);
        let parent = Arc::new(DirMeta { path: PathBuf::new(), key: None });
        Self {
            data: Arc::new(RowData {
                parent,
                name,
                folded: None,
                rare: cleaned.map(|c| Box::new(Rare { cleaned: Some(c), ..Rare::default() })),
                key: Key::ZERO,
                has_ident: false,
                dir: false,
                note: true,
            }),
            depth: depth as u32,
            open: false,
        }
    }

    #[inline(never)]
    fn edit(&mut self) -> &mut RowData {
        if Arc::get_mut(&mut self.data).is_none() {
            self.data = Arc::new(self.data.as_ref().clone());
        }
        Arc::get_mut(&mut self.data).unwrap()
    }

    fn folded(&self) -> &str {
        self.folded.as_deref().unwrap_or(&self.name)
    }

    fn folder_key(&self) -> Option<Key> {
        let id = self.ident()?;
        id.target.unwrap_or(Some(id.key))
    }

    pub(crate) fn is_link(&self) -> bool {
        self.has_ident && self.target().is_some()
    }
}

#[inline(never)]
pub(crate) fn fold(name: &str) -> Option<String> {
    if name.is_ascii() {
        return name.bytes().any(|b| b.is_ascii_uppercase()).then(|| name.to_ascii_lowercase());
    }
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        // Final sigma folds to sigma, as in Unicode case folding, so `Σ`, `σ` and `ς` match one another whatever
        // follows the letter.
        out.extend(c.to_lowercase().map(|l| if l == 'ς' { 'σ' } else { l }));
    }
    // A name with no capital letter needs no second copy: each caller reads the name itself then.
    (out != name).then_some(out)
}

#[inline(never)]
fn clean_opt(name: &str) -> Option<String> {
    if crate::simd::printable(name.as_bytes()) == name.len() {
        return None;
    }
    let cleaned = crate::text::clean(name);
    (cleaned != name).then_some(cleaned)
}

/// A contiguous range in an immutable directory snapshot, starting at `at` in the view.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Hit {
    at: usize,
    source: usize,
    row: usize,
    depth: u8,
    open: bool,
    cached: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchRows {
    sources: Vec<Arc<Vec<Row>>>,
    hits: Vec<Hit>,
    len: usize,
}

impl SearchRows {
    #[inline(never)]
    fn push(&mut self, mut hit: Hit, row: usize, end: usize) {
        if row < end {
            hit.at = self.len;
            hit.row = row;
            self.hits.push(hit);
            self.len += end - row;
        }
    }

    #[inline(never)]
    fn hit(&self, i: usize) -> &Hit {
        assert!(i < self.len);
        &self.hits[self.hits.partition_point(|hit| hit.at <= i) - 1]
    }

    fn run_rows(&self, i: usize, hit: &Hit) -> &[Row] {
        let end = hit.row + self.hits.get(i + 1).map_or(self.len, |next| next.at) - hit.at;
        &self.sources[hit.source][hit.row..end]
    }

    fn omit(&mut self, path: &Path) {
        let len = std::mem::take(&mut self.len);
        let hits = std::mem::take(&mut self.hits);
        for (i, &hit) in hits.iter().enumerate() {
            let end = hit.row + (hits.get(i + 1).map_or(len, |next| next.at) - hit.at);
            let mut start = hit.row;
            for row in hit.row..end {
                if self.sources[hit.source][row].starts_with_path(path) {
                    self.push(hit, start, row);
                    start = row + 1;
                }
            }
            self.push(hit, start, end);
        }
    }
}

struct CapCheck {
    view: SearchRows,
    limit: Arc<ScanLimit>,
    live: Option<Arc<Vec<Row>>>,
}

/// Validate eligible cached rows once per scan and prepare sorted supplements for the live index.
#[cold]
#[inline(never)]
fn verify_cached(scope: &Path, cancel: &AtomicBool, check: &CapCheck) -> HashMap<PathBuf, Listing> {
    let CapCheck { view, limit, live } = check;
    #[cfg(test)]
    crate::tests::wait_if_held(&scope.join(".frn-cap"));
    let mut lists = HashMap::new();
    if !view.hits.iter().any(|hit| hit.cached) {
        return lists;
    }
    let Some(root) = scan_root(scope) else {
        return lists;
    };
    let mut last = None;
    let mut open = None;
    let cached = view.hits.iter().enumerate().filter(|(_, hit)| hit.cached).flat_map(|(i, hit)| view.run_rows(i, hit));
    // A rejected cached directory invalidates the following candidates in its branch.
    let mut rejected: Option<PathBuf> = None;
    for row in cached {
        if cancel.load(Ordering::Relaxed) {
            return lists;
        }
        let dir = row.parent_dir().unwrap();
        if let Some(ref path) = rejected {
            if row.starts_with_path(path) {
                continue;
            }
            rejected = None;
        }
        let keep = row.ident().is_some_and(|id| {
            if dir == limit.dir && id.parent != limit.key {
                return false;
            }
            if last != Some(dir) {
                last = Some(dir);
                open = dir.strip_prefix(scope).ok().and_then(|rel| {
                    let rel = if rel.as_os_str().is_empty() { Path::new(".") } else { rel };
                    scan_open(&root, rel, &mut 40).ok().and_then(|fd| {
                        let key = key_of(&fd)?;
                        (limit.owns(dir, key) && !in_git(&resolved_folder(&fd, dir)?)).then_some((fd, key))
                    })
                });
            }
            open.as_ref().is_some_and(|(fd, key)| {
                let leaf = Path::new(row.file_name().unwrap());
                *key == id.parent
                    && key_at(fd.as_raw_fd(), leaf, false).is_ok_and(|(key, _)| key == id.key)
                    && id.target.is_none_or(|key| scan_target(fd, leaf, None) == Some(key) && row.dir == key.is_some())
            })
        });
        if keep {
            edit_rows(&mut listing(&mut lists, dir).rows).push(row.clone());
        } else if row.dir {
            rejected = Some(row.path());
        }
    }
    if let Some(live) = live
        && let Some(list) = lists.get_mut(limit.dir.as_path())
    {
        merge_listings(&mut list.rows, live);
    }
    lists
}

#[derive(Clone, Debug, PartialEq)]
pub enum Rows {
    Normal(Vec<Row>),
    Filtered(SearchRows),
}

impl Default for Rows {
    fn default() -> Self {
        Self::Normal(Vec::new())
    }
}

impl std::ops::Index<usize> for Rows {
    type Output = Row;
    #[inline(never)]
    fn index(&self, i: usize) -> &Row {
        match self {
            Self::Normal(rows) => &rows[i],
            Self::Filtered(view) => {
                let hit = view.hit(i);
                &view.sources[hit.source][hit.row + (i - hit.at)]
            }
        }
    }
}

impl Rows {
    #[inline(never)]
    pub fn len(&self) -> usize {
        match self {
            Self::Normal(rows) => rows.len(),
            Self::Filtered(view) => view.len,
        }
    }

    #[inline(never)]
    pub fn shape(&self, i: usize) -> (usize, bool) {
        match self {
            Self::Normal(rows) => (rows[i].depth as usize, rows[i].open),
            Self::Filtered(view) => {
                let hit = view.hit(i);
                (usize::from(hit.depth), hit.open)
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline(never)]
    pub fn get(&self, i: usize) -> Option<&Row> {
        if i < self.len() { Some(&self[i]) } else { None }
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Row> {
        (0..self.len()).map(|i| &self[i])
    }

    #[inline(never)]
    pub fn exact_index(&self, path: &Path) -> Option<usize> {
        match self {
            Self::Normal(rows) => rows.iter().position(|r| !r.note && r.path_eq(path)),
            Self::Filtered(view) => view.hits.iter().enumerate().find_map(|(i, hit)| {
                Some(hit.at + view.run_rows(i, hit).iter().position(|r| !r.note && r.path_eq(path))?)
            }),
        }
    }

    /// The row that shares `data` with a row of the layout before, else the row of the same path. A layout shares
    /// the rows of every listing that is not new, and the address is compared without a read of the other rows.
    #[inline(never)]
    fn index_of(&self, data: &Arc<RowData>) -> Option<usize> {
        let same = |r: &Row| Arc::ptr_eq(&r.data, data) && !data.note;
        let shared = match self {
            Self::Normal(rows) => rows.iter().position(same),
            Self::Filtered(view) => view
                .hits
                .iter()
                .enumerate()
                .find_map(|(i, hit)| Some(hit.at + view.run_rows(i, hit).iter().position(same)?)),
        };
        shared.or_else(|| self.exact_index(&data.path()))
    }

    #[cfg(test)]
    pub fn as_ptr(&self) -> *const Row {
        self.get(0).map_or(std::ptr::null(), std::ptr::from_ref)
    }
}

/// An item: its device, its inode number, and a digest of its file handle, which holds a generation on ext4, XFS,
/// btrfs and tmpfs. `fid` is 0 when the handle call fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub dev: u64,
    pub ino: u64,
    pub fid: u64,
}

impl Key {
    const ZERO: Self = Self { dev: 0, ino: 0, fid: 0 };
}

/// A row as frn listed it: the folder that holds it, the item, and the folder that a link leads to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ident {
    pub parent: Key,
    pub key: Key,
    /// `None` for an item that is not a link, `Some(None)` for a link with no folder that frn read.
    pub target: Option<Option<Key>>,
}

/// The key and the mode of `name` in the folder `dir`, or of `dir` itself for an empty name. `follow` follows a link at
/// the end. The lookup never mounts an automount point.
pub fn key_at(dir: RawFd, name: &Path, follow: bool) -> io::Result<(Key, u32)> {
    /// `struct file_handle` with room for 128 bytes, the most that a handle holds.
    #[repr(C)]
    struct Handle(libc::c_uint, libc::c_int, [u8; 128]);
    let c = crate::fsio::cstring(name)?;
    let empty = if name.as_os_str().is_empty() { libc::AT_EMPTY_PATH } else { 0 };
    let mask = libc::STATX_TYPE | libc::STATX_INO;
    // SAFETY: statx is plain data, and all zero bytes is a valid value.
    let mut sx: libc::statx = unsafe { std::mem::zeroed() };
    let flags = empty | libc::AT_NO_AUTOMOUNT | if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    // SAFETY: `c` is a C string that lives to the end of the call, and `sx` is storage for one statx.
    if unsafe { libc::statx(dir, c.as_ptr(), flags, mask, &mut sx) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if sx.stx_attributes & libc::STATX_ATTR_AUTOMOUNT as u64 != 0 {
        return Err(io::Error::other("automount point"));
    }
    if sx.stx_mask & mask != mask {
        return Err(io::Error::other("no inode number"));
    }
    let (mut h, mut mount) = (Handle(128, 0, [0; 128]), 0);
    let flags = empty | libc::AT_HANDLE_FID | if follow { libc::AT_SYMLINK_FOLLOW } else { 0 };
    // SAFETY: `h` has room for the 128 bytes that its first field gives, and `c` lives to the end of the call.
    let fid = match unsafe { libc::name_to_handle_at(dir, c.as_ptr(), (&raw mut h).cast(), &mut mount, flags) } {
        0 => crate::fsio::digest_tagged(h.1, &h.2[..(h.0 as usize).min(128)]),
        _ => 0,
    };
    let dev = libc::makedev(sx.stx_dev_major, sx.stx_dev_minor);
    Ok((Key { dev, ino: sx.stx_ino, fid }, u32::from(sx.stx_mode)))
}

/// The key of the item that the handle `f` holds.
pub fn key_of(f: &fs::File) -> Option<Key> {
    key_at(f.as_raw_fd(), Path::new(""), false).ok().map(|k| k.0)
}

/// True when the link at `path` points to a folder. The check follows the link, so it is a slow call on the link path
///. A link that another call uses counts as a folder, and `sure` becomes false.
pub fn link_dir(path: &Path, sure: &mut bool) -> bool {
    crate::slow::now(path, || path.is_dir()).unwrap_or_else(|| {
        *sure = false;
        true
    })
}

/// Maximum entries listed from one folder before marking the listing capped/partial and showing a note row.
pub const DIR_CAP: usize = 100_000;

#[cfg(test)]
static DIR_CAPS: Mutex<Option<HashMap<PathBuf, usize>>> = Mutex::new(None);

#[cfg(test)]
pub struct DirCapGuard(PathBuf);

#[cfg(test)]
impl Drop for DirCapGuard {
    fn drop(&mut self) {
        if let Some(map) = DIR_CAPS.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            map.remove(&self.0);
        }
    }
}

#[cfg(test)]
pub fn with_dir_cap(dir: &Path, cap: usize) -> DirCapGuard {
    let key = crate::slow::key(dir);
    DIR_CAPS.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(HashMap::new).insert(key.clone(), cap);
    DirCapGuard(key)
}

fn dir_cap(path: &Path) -> usize {
    #[cfg(test)]
    {
        let key = crate::slow::key(path);
        if let Some(cap) =
            DIR_CAPS.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|m| m.get(&key).copied())
        {
            return cap;
        }
    }
    let _ = path;
    DIR_CAP
}

/// Reads one folder through an already-opened directory descriptor `fd`: folders first, then files, each sorted
/// without regard to case. `.git` is hidden. The first bool (`sure`) is false when a link or entry could not be
/// checked; the second bool (`capped`) is true when the listing stopped at `DIR_CAP`.
#[allow(clippy::type_complexity)]
fn read_dir_from_fd(
    path: &Path,
    fd: fs::File,
) -> Result<(Vec<Row>, bool, bool, Option<Key>, Option<DirStamp>, fs::File), Option<Key>> {
    #[cfg(test)]
    crate::tests::wait_if_held(&path.join(".frn-list"));
    let key = key_of(&fd);
    let stamp = stamp_fd(&fd);
    let entries = fs::read_dir(crate::fsio::fd_path(&fd)).map_err(|_| key)?;
    let cap = dir_cap(path);
    let mut sure = true;
    let mut capped = false;
    let mut rows: Vec<Row> = Vec::new();
    let dir_meta = Arc::new(DirMeta { path: path.to_path_buf(), key });
    for e in entries {
        let Ok(e) = e else { continue };
        if rows.len() >= cap {
            if e.file_name() != ".git" {
                capped = true;
                break;
            }
            continue;
        }
        if let Some((row, _)) = entry(&dir_meta, e, &fd, &mut sure, false) {
            rows.push(row);
        }
    }
    sort_rows(&mut rows, row_order);
    Ok((rows, sure, capped, key, stamp, fd))
}

/// Reads one folder by pathname (for tests). Production folder reads go through `open_dir_confined` +
/// `read_dir_from_fd` so replaced directory symlinks are never followed.
#[cfg(test)]
#[allow(clippy::type_complexity)]
pub fn read_dir(path: &Path) -> Result<(Vec<Row>, bool, bool, Option<Key>, Option<DirStamp>, fs::File), Option<Key>> {
    let fd = crate::fsio::here(path, true).map_err(|_| None)?;
    read_dir_from_fd(path, fd)
}

fn is_symlink_or_escape(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ELOOP | libc::EXDEV))
}

/// Opens `dir` for tree listing or stamping without following any non-explicit symlink below `root` (or below an
/// explicitly user-opened symlink `anchor`) via kernel `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`.
fn open_dir_confined(
    root: &Path,
    root_pin: Option<&fs::File>,
    dir: &Path,
    anchor: Option<&Path>,
) -> std::io::Result<fs::File> {
    if dir == root || anchor == Some(dir) {
        return crate::fsio::here(dir, true);
    }
    let base = anchor.unwrap_or(root);
    let rel = dir.strip_prefix(base).map_err(|_| std::io::Error::from_raw_os_error(libc::EXDEV))?;
    if rel.as_os_str().is_empty() {
        return Err(std::io::Error::from_raw_os_error(libc::EXDEV));
    }
    let owned;
    let base_fd = if anchor.is_none()
        && let Some(pin) = root_pin
    {
        pin.as_raw_fd()
    } else {
        owned = crate::fsio::here(base, true)?;
        owned.as_raw_fd()
    };
    crate::fsio::openat2_dir_beneath(base_fd, rel)
}

// Use the same descriptor-relative identities for visible rows and recursive hits.
fn entry(
    parent: &Arc<DirMeta>,
    e: fs::DirEntry,
    fd: &fs::File,
    sure: &mut bool,
    scan: bool,
) -> Option<(Row, Option<PathBuf>)> {
    let raw_name = e.file_name();
    if raw_name == ".git" {
        return None;
    }
    let (at, raw) = (Path::new(&raw_name), fd.as_raw_fd());
    let key = key_at(raw, at, false).ok();
    let kind = entry_kind(key.map(|(_, mode)| mode), || e.file_type(), sure);
    let mut actual = None;
    let link = (kind == libc::S_IFLNK).then(|| {
        let path = parent.path.join(&raw_name);
        if !scan {
            return crate::slow::now(&path, || followed_target(raw, at).flatten());
        }
        let target = scan_target(fd, at, Some((&path, &mut actual)));
        *sure &= target.is_some();
        Some(target.flatten())
    });
    let unknown = matches!(link, Some(None));
    *sure &= !unknown;
    let target = link.map(Option::flatten);
    let dir = kind == libc::S_IFDIR || target.flatten().is_some() || unknown;
    let (name, raw_leaf) = match raw_name.into_string() {
        Ok(s) => (s, None),
        Err(os) => (os.to_string_lossy().into_owned(), Some(os.into_boxed_os_str())),
    };
    Some((Row::in_dir(Arc::clone(parent), raw_leaf, name, dir, key.map(|(k, _)| k), target), actual))
}

/// The directory target key, or a successful non-directory classification including broken links.
#[inline(never)]
fn scan_target(fd: &fs::File, name: &Path, actual: Option<(&Path, &mut Option<PathBuf>)>) -> Option<Option<Key>> {
    let target = match scan_open(fd, name, &mut 40) {
        Ok(target) => target,
        Err(libc::ENOENT | libc::ENOTDIR) => return Some(None),
        Err(libc::ELOOP) if procfs(fd.as_raw_fd()) => {
            // A descriptor link can be classified without admitting it to the recursive walk.
            return followed_target(fd.as_raw_fd(), name);
        }
        Err(_) => return None,
    };
    let (key, mode) = key_at(target.as_raw_fd(), Path::new(""), false).ok()?;
    if mode & libc::S_IFMT != libc::S_IFDIR {
        return Some(None);
    }
    if let Some((path, actual)) = actual {
        *actual = resolved_folder(&target, path);
    }
    Some(Some(key))
}

#[inline(never)]
fn followed_target(fd: RawFd, name: &Path) -> Option<Option<Key>> {
    let (key, mode) = key_at(fd, name, true).ok()?;
    Some((mode & libc::S_IFMT == libc::S_IFDIR).then_some(key))
}

fn procfs(fd: RawFd) -> bool {
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: `stat` is zero-initialized and `fstatfs` writes the structure on success.
    unsafe { libc::fstatfs(fd, stat.as_mut_ptr()) == 0 && stat.assume_init().f_type == libc::PROC_SUPER_MAGIC }
}

fn entry_kind(mode: Option<u32>, file_type: impl FnOnce() -> io::Result<fs::FileType>, sure: &mut bool) -> u32 {
    if let Some(kind) = mode.map(|m| m & libc::S_IFMT).filter(|&m| m != 0) {
        return kind;
    }
    match file_type() {
        Ok(t) if t.is_dir() => libc::S_IFDIR,
        Ok(t) if t.is_symlink() => libc::S_IFLNK,
        Ok(_) => libc::S_IFREG,
        Err(_) => {
            *sure = false;
            0
        }
    }
}

/// Fast on one mount. Across mounts, inspect each component through an O_PATH handle before taking another step.
fn scan_open(base: &fs::File, path: &Path, links: &mut u8) -> Result<fs::File, i32> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| libc::EINVAL)?;
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_NO_XDEV | libc::RESOLVE_NO_MAGICLINKS;
    // SAFETY: the path and open_how buffers are live for the call. A nonnegative result is a new descriptor.
    let fd = unsafe { libc::syscall(libc::SYS_openat2, base.as_raw_fd(), c.as_ptr(), &how, size_of_val(&how)) };
    if fd >= 0 {
        // SAFETY: openat2 returned a new descriptor.
        return Ok(unsafe { fs::File::from_raw_fd(fd as RawFd) });
    }
    let err = errno(io::Error::last_os_error());
    if !matches!(err, libc::EXDEV | libc::ENOSYS) {
        return Err(err);
    }
    let mut cur = if path.is_absolute() {
        crate::fsio::here(Path::new("/"), true).map_err(errno)?
    } else {
        base.try_clone().map_err(errno)?
    };
    for part in path.components().filter(|p| *p != std::path::Component::RootDir) {
        let at = Path::new(part.as_os_str());
        let next = crate::fsio::open_at(cur.as_raw_fd(), at, libc::O_PATH | libc::O_NOFOLLOW).map_err(errno)?;
        let (_, mode) = key_at(next.as_raw_fd(), Path::new(""), false).map_err(errno)?;
        cur = if mode & libc::S_IFMT == libc::S_IFLNK {
            *links = links.checked_sub(1).ok_or(libc::ELOOP)?;
            let dest = scan_open(&cur, &fs::read_link(crate::fsio::fd_path(&cur).join(at)).map_err(errno)?, links)?;
            key_at(dest.as_raw_fd(), Path::new(""), false).map_err(errno)?;
            dest
        } else {
            next
        };
    }
    Ok(cur)
}

#[inline(never)]
fn scan_root(scope: &Path) -> Option<fs::File> {
    scan_open(&crate::fsio::here(Path::new("."), true).ok()?, scope, &mut 40).ok()
}

fn errno(err: io::Error) -> i32 {
    err.raw_os_error().unwrap_or(libc::EIO)
}

const FILTER_CAP: usize = 50_000;
const FILTER_DEPTH: usize = 64;

#[inline(never)]
fn in_git(path: &Path) -> bool {
    path.iter().any(|name| name == ".git")
}

/// Links inside the scope use their real spelling. Git metadata is excluded under every spelling.
fn eligible_folder(physical: &Path, link_scope: Option<&Path>) -> bool {
    !in_git(physical) && !link_scope.is_some_and(|scope| physical.starts_with(scope))
}

fn resolved_folder(fd: &fs::File, _path: &Path) -> Option<PathBuf> {
    #[cfg(test)]
    if crate::tests::refused(&_path.join(".frn-resolve")) {
        return None;
    }
    fs::read_link(crate::fsio::fd_path(fd)).ok()
}

#[inline(never)]
fn skip_folder(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| matches!(n, "node_modules" | "target" | ".venv" | "venv" | "__pycache__" | ".cache"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScanEnd {
    #[default]
    Complete,
    Partial,
    Capped,
    CappedPartial,
    Unreadable,
}

struct ScanFinish {
    end: ScanEnd,
    limit: Option<Arc<ScanLimit>>,
}

struct ScanBatch {
    rows: Vec<Row>,
    checked: Vec<PathBuf>,
    finish: Option<ScanFinish>,
}

struct ScanLimit {
    dir: PathBuf,
    key: Key,
    owners: HashMap<(u64, u64), PathBuf>,
}

impl ScanLimit {
    #[inline(never)]
    fn owns(&self, dir: &Path, key: Key) -> bool {
        self.owners.get(&(key.dev, key.ino)).is_none_or(|owner| owner == dir)
    }
}

impl From<ScanEnd> for ScanFinish {
    fn from(end: ScanEnd) -> Self {
        Self { end, limit: None }
    }
}

fn scan_folders(scope: PathBuf, cancel: &AtomicBool, mut send: impl FnMut(ScanBatch), cap: usize) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    if in_git(&scope) {
        return send(ScanBatch { rows: Vec::new(), checked: Vec::new(), finish: Some(ScanEnd::Complete.into()) });
    }
    let Some(root) = scan_root(&scope) else {
        return send(ScanBatch { rows: Vec::new(), checked: Vec::new(), finish: Some(ScanEnd::Unreadable.into()) });
    };
    let mut actual_root = PathBuf::new();
    let mut checked = Vec::new();
    let mut current = None;
    let mut end = ScanEnd::Complete;
    let mut owners = HashMap::new();
    let mut dirs = VecDeque::from([(scope.clone(), 0, None::<(Key, bool)>)]);
    let (mut count, mut batch, mut since, mut level) = (0, Vec::new(), Instant::now(), 0);
    while let Some((dir, depth, want)) = dirs.pop_front() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if let Some(previous) = current.replace(dir) {
            checked.push(previous);
        }
        let dir = current.as_ref().unwrap();
        if (depth != level || checked.len() >= 2_000 || since.elapsed() >= Duration::from_millis(25))
            && (!batch.is_empty() || !checked.is_empty())
        {
            send(ScanBatch { rows: std::mem::take(&mut batch), checked: std::mem::take(&mut checked), finish: None });
            since = Instant::now();
        }
        level = depth;
        let child;
        let fd = if depth == 0 {
            Some(&root)
        } else {
            child = dir.strip_prefix(&scope).ok().and_then(|rel| scan_open(&root, rel, &mut 40).ok());
            child.as_ref()
        };
        let entries = if let Some(fd) = fd
            && let Some(key) = key_of(fd).filter(|&key| want.is_none_or(|(want, _)| key == want))
        {
            #[cfg(test)]
            crate::tests::wait_if_held(&dir.join(".frn-filter"));
            if let Some(physical) = resolved_folder(fd, dir) {
                let link_scope = want.and_then(|(_, link)| link.then_some(actual_root.as_path()));
                if !eligible_folder(&physical, link_scope) {
                    continue;
                }
                let std::collections::hash_map::Entry::Vacant(owner) = owners.entry((key.dev, key.ino)) else {
                    continue;
                };
                owner.insert(dir.clone());
                if depth == 0 {
                    actual_root = physical;
                }
            } else if depth == 0 {
                return send(ScanBatch { rows: batch, checked, finish: Some(ScanEnd::Unreadable.into()) });
            } else {
                end = ScanEnd::Partial;
                continue;
            }
            #[cfg(test)]
            let readable = !crate::tests::refused(&dir.join(".frn-enumerate"));
            #[cfg(not(test))]
            let readable = true;
            if readable { fs::read_dir(crate::fsio::fd_path(fd)).ok().map(|entries| (fd, key, entries)) } else { None }
        } else {
            None
        };
        let Some((fd, key, entries)) = entries else {
            if depth == 0 {
                return send(ScanBatch { rows: batch, checked, finish: Some(ScanEnd::Unreadable.into()) });
            }
            end = ScanEnd::Partial;
            continue;
        };
        let mut sure = true;
        let dir_meta = Arc::new(DirMeta { path: dir.to_path_buf(), key: Some(key) });
        for e in entries {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            if count == cap {
                let capped = if end == ScanEnd::Partial { ScanEnd::CappedPartial } else { ScanEnd::Capped };
                let dir = current.unwrap();
                let finish = Some(ScanFinish { end: capped, limit: Some(Arc::new(ScanLimit { dir, key, owners })) });
                return send(ScanBatch { rows: batch, checked, finish });
            }
            count += 1;
            match e {
                Ok(e) => {
                    if let Some((row, actual)) = entry(&dir_meta, e, fd, &mut sure, true) {
                        if row.dir && depth + 1 < FILTER_DEPTH {
                            let rpath = row.path();
                            if !skip_folder(&rpath) {
                                if let Some(id) = row.ident() {
                                    let next = match id.target {
                                        None => Some(id.key),
                                        Some(target)
                                            if actual
                                                .as_deref()
                                                .is_some_and(|path| eligible_folder(path, Some(&actual_root))) =>
                                        {
                                            target
                                        }
                                        Some(target) => {
                                            if actual.is_none() && target.is_some() {
                                                end = ScanEnd::Partial;
                                            }
                                            checked.push(rpath.clone());
                                            None
                                        }
                                    };
                                    if let Some(key) = next
                                        && !owners.contains_key(&(key.dev, key.ino))
                                    {
                                        dirs.push_back((rpath, depth + 1, Some((key, id.target.is_some()))));
                                    }
                                } else {
                                    end = ScanEnd::Partial;
                                }
                            }
                        }
                        batch.push(row);
                    }
                }
                Err(_) => end = ScanEnd::Partial,
            }
            if !sure {
                end = ScanEnd::Partial;
            }
            if batch.len() >= 2_000 || (!batch.is_empty() && since.elapsed() >= Duration::from_millis(25)) {
                send(ScanBatch {
                    rows: std::mem::take(&mut batch),
                    checked: std::mem::take(&mut checked),
                    finish: None,
                });
                since = Instant::now();
            }
        }
    }
    checked.extend(current);
    send(ScanBatch { rows: batch, checked, finish: Some(end.into()) });
}

struct Search {
    scope: PathBuf,
    scope_key: Option<Key>,
    selected: Option<PathBuf>,
    root_selected: bool,
    saved_rows: Rows,
    lists: HashMap<PathBuf, Listing>,
    previous: HashMap<PathBuf, Listing>,
    staged: HashMap<PathBuf, Listing>,
    updated: HashSet<PathBuf>,
    checked: HashSet<PathBuf>,
    replacing: bool,
    cancel: Option<Arc<AtomicBool>>,
    retry: Option<Instant>,
    dirty: bool,
    warm: bool,
    cap: Option<Arc<ScanLimit>>,
    end: ScanEnd,
}

// A compact chain's interior is a one-row range into the same kind of snapshot.
type SearchSource<'a> = (&'a Arc<Vec<Row>>, std::ops::Range<usize>, &'a [u128]);

// A folder row to search below, with its path and its scanned listing, which the caller already looked up.
type SearchFolder<'a> = (&'a Row, &'a Path, Option<&'a Listing>);

impl Search {
    fn stop_worker(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.retry = None;
    }

    fn clear_index(&mut self) {
        self.lists.clear();
        self.updated.clear();
        self.clear_previous();
        self.replacing = false;
        self.end = ScanEnd::Complete;
    }

    fn clear_previous(&mut self) {
        self.previous.clear();
        self.staged.clear();
        self.checked.clear();
        self.cap = None;
        self.warm = false;
    }

    fn cancel(&mut self) {
        self.stop_worker();
        self.clear_index();
        self.dirty = false;
    }

    fn finished(&mut self, finish: ScanFinish) {
        (self.cancel, self.end) = (None, finish.end);
        if let Some(limit) = finish.limit {
            self.warm = true;
            self.cap = Some(limit);
        } else {
            self.clear_previous();
        }
    }

    /// Keep the most recent observations when an unfinished replacement is itself replaced.
    #[inline(never)]
    fn begin_replacement(&mut self, normal: &HashMap<PathBuf, Listing>) {
        if self.previous.is_empty() {
            std::mem::swap(&mut self.previous, &mut self.lists);
        } else {
            for (dir, list) in self.lists.drain() {
                if let Some(old) = self.previous.get_mut(dir.as_path()) {
                    merge_listings(&mut old.rows, &list.rows);
                } else {
                    self.previous.insert(dir, list);
                }
            }
        }
        // Only a newer normal read can override the previous scoped snapshot.
        for dir in &self.updated {
            if let Some(new) =
                self.staged.get(dir.as_path()).or_else(|| normal.get(dir.as_path())).filter(|list| list.searchable)
            {
                refresh_previous(&mut self.previous, dir, new.key.as_ref(), new.children());
                if let Some(warm) = &new.warm {
                    for row in warm.branches.iter() {
                        let parent = row.parent_dir().unwrap();
                        if !self.updated.contains(parent) {
                            refresh_previous(
                                &mut self.previous,
                                parent,
                                row.parent_key().as_ref(),
                                std::slice::from_ref(row),
                            );
                        }
                    }
                }
            }
        }
        self.updated.clear();
        self.checked.clear();
        self.cap = None;
        self.replacing = false;
        self.end = ScanEnd::Complete;
    }
}

#[inline(never)]
fn refresh_previous(previous: &mut HashMap<PathBuf, Listing>, dir: &Path, key: Option<&Key>, rows: &[Row]) {
    let Some(old) = previous.get(dir) else { return };
    if old.rows.iter().find_map(|r| r.parent_key()).is_some_and(|pk| key != Some(&pk)) {
        discard_previous(previous, dir);
    } else {
        prune_previous_branches(previous, rows);
        merge_listings(&mut previous.get_mut(dir).unwrap().rows, rows);
    }
}

#[inline(never)]
fn merge_listings(old: &mut Arc<Vec<Row>>, new: &[Row]) {
    let mut rows = Vec::new();
    merge_ranges(old, new, &mut |cached, range| {
        let source = if cached { old.as_slice() } else { new };
        rows.extend(source[range].iter().cloned());
    });
    *old = Arc::new(rows);
}

#[inline(never)]
fn prune_previous_branches(previous: &mut HashMap<PathBuf, Listing>, rows: &[Row]) {
    if previous.is_empty() {
        return;
    }
    let mut path = PathBuf::new();
    for row in rows {
        let rpath = row.path_in(&mut path);
        if previous.contains_key(rpath)
            && previous
                .get(row.parent_dir().unwrap())
                .and_then(|list| same_path(&list.rows, row))
                .is_none_or(|old| row.dir != old.dir || !row.has_ident || row.ident() != old.ident())
        {
            discard_previous(previous, rpath);
        }
    }
}

#[inline(never)]
fn discard_previous(previous: &mut HashMap<PathBuf, Listing>, path: &Path) {
    previous.retain(|dir, _| !dir.starts_with(path));
}

#[inline(never)]
fn listing<'a>(lists: &'a mut HashMap<PathBuf, Listing>, dir: &Path) -> &'a mut Listing {
    if !lists.contains_key(dir) {
        lists.insert(dir.to_path_buf(), Listing::default());
    }
    lists.get_mut(dir).unwrap()
}

/// In-place introsort (median-of-3 quicksort with heapsort fallback and insertion sort for tiny slices): O(n log n)
/// worst-case without pulling in std's 4 KB `ipnsort` / `smallsort` machinery for a single call site.
#[inline(never)]
fn sort_rows(rows: &mut [Row], order: fn(&Row, &Row) -> std::cmp::Ordering) {
    fn sift_down(s: &mut [Row], mut i: usize, order: fn(&Row, &Row) -> std::cmp::Ordering) {
        let len = s.len();
        loop {
            let mut best = i;
            let l = 2 * i + 1;
            let r = l + 1;
            if l < len && order(&s[l], &s[best]) == std::cmp::Ordering::Greater {
                best = l;
            }
            if r < len && order(&s[r], &s[best]) == std::cmp::Ordering::Greater {
                best = r;
            }
            if best == i {
                break;
            }
            s.swap(i, best);
            i = best;
        }
    }
    fn heapsort(s: &mut [Row], order: fn(&Row, &Row) -> std::cmp::Ordering) {
        for i in (0..s.len() / 2).rev() {
            sift_down(s, i, order);
        }
        for end in (1..s.len()).rev() {
            s.swap(0, end);
            sift_down(&mut s[..end], 0, order);
        }
    }
    fn intro(mut s: &mut [Row], mut depth: u32, order: fn(&Row, &Row) -> std::cmp::Ordering) {
        while s.len() > 16 {
            if depth == 0 {
                heapsort(s, order);
                return;
            }
            depth -= 1;
            let n = s.len();
            let mid = n / 2;
            if order(&s[mid], &s[0]) == std::cmp::Ordering::Less {
                s.swap(0, mid);
            }
            if order(&s[n - 1], &s[0]) == std::cmp::Ordering::Less {
                s.swap(0, n - 1);
            }
            if order(&s[mid], &s[n - 1]) == std::cmp::Ordering::Less {
                s.swap(mid, n - 1);
            }
            // Pivot is at s[n - 1]. Hoare/Lomuto partition with equal-key progress:
            let mut i = 0;
            let mut j = n - 1;
            loop {
                while i < j && order(&s[i], &s[n - 1]) == std::cmp::Ordering::Less {
                    i += 1;
                }
                while j > i && order(&s[n - 1], &s[j - 1]) != std::cmp::Ordering::Greater {
                    j -= 1;
                }
                if i >= j {
                    break;
                }
                s.swap(i, j - 1);
                i += 1;
                j -= 1;
            }
            s.swap(i, n - 1);
            let (left, right_all) = s.split_at_mut(i);
            let right = &mut right_all[1..];
            if left.len() < right.len() {
                intro(left, depth, order);
                s = right;
            } else {
                intro(right, depth, order);
                s = left;
            }
        }
        for i in 1..s.len() {
            let mut j = i;
            while j > 0 && order(&s[j], &s[j - 1]) == std::cmp::Ordering::Less {
                s.swap(j, j - 1);
                j -= 1;
            }
        }
    }
    // A folder often lists in order already (numbered names that were made in order), and one pass sees that.
    if rows.windows(2).any(|w| order(&w[0], &w[1]) == std::cmp::Ordering::Greater) {
        let depth = 2 * (usize::BITS - rows.len().leading_zeros());
        intro(rows, depth, order);
    }
}

#[inline(never)]
fn name_order(a: &Row, b: &Row) -> std::cmp::Ordering {
    a.folded().cmp(b.folded()).then_with(|| a.name.cmp(&b.name)).then_with(|| {
        if Arc::ptr_eq(&a.parent, &b.parent) {
            a.leaf().cmp(b.leaf())
        } else {
            a.parent.path.as_os_str().cmp(b.parent.path.as_os_str()).then_with(|| a.leaf().cmp(b.leaf()))
        }
    })
}

fn row_order(a: &Row, b: &Row) -> std::cmp::Ordering {
    b.dir.cmp(&a.dir).then_with(|| name_order(a, b))
}

pub(crate) fn sorted_names(names: impl Iterator<Item = String>) -> Vec<String> {
    let mut rows: Vec<_> = names.map(|name| Row::new(PathBuf::new(), name, false, None)).collect();
    sort_rows(&mut rows, name_order);
    rows.into_iter().map(|row| Arc::unwrap_or_clone(row.data).name).collect()
}

/// Emit the sorted union as ranges into the inputs. The opposite kind catches a type change.
#[inline(never)]
fn merge_ranges(cached: &[Row], live: &[Row], emit: &mut dyn FnMut(bool, std::ops::Range<usize>)) {
    let mut pending: Option<(bool, std::ops::Range<usize>)> = None;
    let mut push = |cached, range: std::ops::Range<usize>| {
        if range.is_empty() {
            return;
        }
        if let Some((source, previous)) = &mut pending
            && *source == cached
            && previous.end == range.start
        {
            previous.end = range.end;
        } else if let Some((source, old)) = pending.replace((cached, range)) {
            emit(source, old);
        }
    };
    let cached_dirs = cached.partition_point(|r| r.dir);
    let live_dirs = live.partition_point(|r| r.dir);
    for (cached_kind, mut live_kind, mut opposite) in [
        (0..cached_dirs, 0..live_dirs, live_dirs..live.len()),
        (cached_dirs..cached.len(), live_dirs..live.len(), 0..live_dirs),
    ] {
        let mut start = cached_kind.start;
        for i in cached_kind.clone() {
            if live_kind.is_empty() && opposite.is_empty() {
                break;
            }
            let row = &cached[i];
            let observed = live_kind.start;
            while live_kind.start < live_kind.end && name_order(&live[live_kind.start], row).is_lt() {
                live_kind.start += 1;
            }
            if live_kind.start != observed {
                push(true, start..i);
                push(false, observed..live_kind.start);
                start = i;
            }
            while opposite.start < opposite.end && name_order(&live[opposite.start], row).is_lt() {
                opposite.start += 1;
            }
            if (live_kind.start < live_kind.end && name_order(&live[live_kind.start], row).is_eq())
                || (opposite.start < opposite.end && name_order(&live[opposite.start], row).is_eq())
            {
                push(true, start..i);
                start = i + 1;
            }
        }
        push(true, start..cached_kind.end);
        push(false, live_kind);
    }
    if let Some((source, range)) = pending {
        emit(source, range);
    }
}

#[inline(never)]
fn same_path<'a>(sorted: &'a [Row], row: &Row) -> Option<&'a Row> {
    // An observed row takes precedence even if its kind changed.
    [row.dir, !row.dir].into_iter().find_map(|dir| {
        sorted.binary_search_by(|r| dir.cmp(&r.dir).then_with(|| name_order(r, row))).ok().map(|i| &sorted[i])
    })
}

/// Directory identity and timestamps from one `metadata()` call: device, inode, mtime, and ctime.
type DirStamp = (u64, u64, i64, i64, i64, i64);

/// Optional direct leaf verification inside a target parent directory's stamp check:
/// `(leaf_name, parent_key, leaf_key, leaf_pin)`. Retaining `leaf_pin` in the worker keeps the `O_PATH` leaf
/// descriptor open across `key_at` even if the UI's synchronous wait expires.
type Verify = (std::ffi::OsString, Key, Key, Option<fs::File>);

fn stamp_meta(m: &fs::Metadata) -> DirStamp {
    use std::os::unix::fs::MetadataExt;
    (m.dev(), m.ino(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec())
}

fn stamp_fd(fd: &fs::File) -> Option<DirStamp> {
    fd.metadata().ok().as_ref().map(stamp_meta)
}

#[cfg(test)]
fn modified(path: &Path) -> Option<DirStamp> {
    path.metadata().ok().as_ref().map(stamp_meta)
}

/// A lowercased query prepared once per layout.
struct Filter<'a> {
    parts: Vec<&'a str>,
    relative: bool,
    single_ascii: bool,
    checking: bool,
    mask: u128,
    /// For a query with `/`: the folder of the last row, its folded path below the scope (with the `/` after it),
    /// and the buffer for the text that the query is matched against. The rows of one folder come together.
    rel: std::cell::Cell<(Option<Arc<DirMeta>>, String, String)>,
}

struct SearchWalk<'a> {
    search: &'a Search,
    branch: Option<&'a Listing>,
    filter: &'a Filter<'a>,
    boundary: Option<&'a Path>,
}

impl<'a> Filter<'a> {
    fn new(text: &'a str) -> Self {
        let mut parts = Vec::new();
        for part in text.split('*') {
            if !part.is_empty() {
                parts.push(part);
            }
        }
        let relative = text.as_bytes().contains(&b'/');
        let mut mask = 0u128;
        let mut single_ascii = false;
        if !relative {
            if let [part] = parts.as_slice()
                && let &[byte @ 1..=127] = part.as_bytes()
            {
                mask = 1u128 << byte;
                single_ascii = true;
            } else {
                // Build necessary byte-membership mask across all parts: bit 0 marks any non-ASCII byte,
                // matching `name_bits` so Unicode case-folding results stay 100% identical.
                for &part in &parts {
                    for b in part.bytes() {
                        if b != 0 {
                            mask |= 1u128 << if b.is_ascii() { b } else { 0 };
                        }
                    }
                }
            }
        }
        Self { parts, relative, single_ascii, checking: false, mask, rel: Default::default() }
    }

    #[inline(never)]
    fn row(&self, row: &Row, scope: &Path) -> bool {
        if !self.relative {
            return self.matches(row.folded());
        }
        // The text is the folded path of the row below the scope, as before, but without an allocation per row.
        let (mut parent, mut dir, mut text) = self.rel.take();
        // A merged listing mixes the rows of two reads of one folder, so the same bytes count as the same folder.
        let same = |p: &Arc<DirMeta>| Arc::ptr_eq(p, &row.parent) || p.path.as_os_str() == row.parent.path.as_os_str();
        if !parent.as_ref().is_some_and(same) {
            dir.clear();
            push_folded(&mut dir, row.parent.path.strip_prefix(scope).unwrap_or(&row.parent.path).as_os_str());
            if !dir.is_empty() && !dir.ends_with('/') {
                dir.push('/');
            }
            parent = Some(Arc::clone(&row.parent));
        }
        text.clear();
        text.push_str(&dir);
        if row.raw_leaf().is_none() && !row.note {
            text.push_str(row.folded());
        } else {
            push_folded(&mut text, row.leaf());
        }
        let hit = self.matches(&text);
        self.rel.set((parent, dir, text));
        hit
    }

    fn matches(&self, mut rest: &str) -> bool {
        for &part in &self.parts {
            let Some(i) = crate::simd::find(rest, part) else { return false };
            rest = &rest[i + part.len()..];
        }
        true
    }
}

#[inline(never)]
fn push_folded(text: &mut String, part: &OsStr) {
    let part = part.to_string_lossy();
    text.push_str(fold(&part).as_deref().unwrap_or(&part));
}

#[cfg(test)]
pub(crate) fn matches_filter(name: &str, filter: &str) -> bool {
    let q = fold(filter);
    Filter::new(q.as_deref().unwrap_or(filter)).matches(fold(name).as_deref().unwrap_or(name))
}

/// The only child of the folder `cur` when that child is a folder, else `None`. The child opens through `cur`.
fn only_folder(cur: &fs::File) -> Option<(std::ffi::OsString, fs::File, Ident)> {
    let mut found = None;
    for entry in fs::read_dir(crate::fsio::fd_path(cur)).ok()? {
        let Ok(e) = entry else { continue };
        if e.file_name() == ".git" {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(e);
    }
    let child = found?;
    // A link to a folder ends the chain, so a link loop cannot make an endless row.
    if !child.file_type().is_ok_and(|t| t.is_dir()) {
        return None;
    }
    let name = child.file_name();
    let next = crate::fsio::open_at(cur.as_raw_fd(), Path::new(&name), DIR | libc::O_NOFOLLOW).ok()?;
    let ident = Ident { parent: key_of(cur)?, key: key_of(&next)?, target: None };
    Some((name, next, ident))
}

#[inline(never)]
fn edit_rows(rows: &mut Arc<Vec<Row>>) -> &mut Vec<Row> {
    if Arc::get_mut(rows).is_none() {
        *rows = Arc::new(rows.as_ref().clone());
    }
    Arc::get_mut(rows).unwrap()
}

const DIR: libc::c_int = libc::O_PATH | libc::O_DIRECTORY;

/// Immutable directory stamps shared with the worker that checks them each second.
type Seen = Arc<[Stamp]>;

/// One folder and its device, inode, mtime, and ctime from before a read; `None` when unknown or not read.
type Stamp = (PathBuf, Option<DirStamp>);

#[cfg(test)]
thread_local! {
    static DIR_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PURGE_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LAYOUT_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static AFTER_TAKE: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// The rows of one folder, with each chain on one row, and the modified times of the folder and of the chain folders
/// from before the read. `failed` is true when the folder could not be read.
#[derive(Default)]
struct Listing {
    rows: Arc<Vec<Row>>,
    /// O(1) index of directory rows in `rows`, keyed by displayed `row.path` and every interior prefix component of
    /// compacted chains under this folder (reuses the `HashMap<PathBuf, i32>` instantiation from `watch.rs`).
    dir_idx: HashMap<PathBuf, i32>,
    /// Byte membership for each entry, using the original names before chain compaction.
    letters: Vec<u128>,
    warm: Option<Box<WarmRows>>,
    stamps: Seen,
    failed: bool,
    capped: bool,
    searchable: bool,
    sort_pending: bool,
    /// Monotonic `Tree::read_gen` of the read that produced this listing (for parent/child disagreement ordering).
    obs_gen: i32,
    /// The key of the folder.
    key: Option<Key>,
}

impl Listing {
    fn children(&self) -> &Arc<Vec<Row>> {
        self.warm.as_deref().map_or(&self.rows, |w| &w.children)
    }

    #[inline(never)]
    fn child_row(&self, path: &Path) -> Option<&Row> {
        self.children().iter().find(|r| r.path_eq(path))
    }

    #[inline(never)]
    fn compact_child(&self, dir: &Path) -> Option<SearchSource<'_>> {
        let rows = &self.warm.as_deref()?.branches;
        let i = rows.binary_search_by(|r| r.parent_dir().cmp(&Some(dir))).ok()?;
        Some((rows, i..i + 1, &[]))
    }

    /// O(1) lookup of the directory row in this listing (`dir`) that covers `target`: equals `target`, contains
    /// `target` as a compact-chain interior, or is an ancestor of `target`.
    #[inline(never)]
    fn dir_row(&self, dir: &Path, target: &Path) -> Option<&Row> {
        #[cfg(test)]
        DIR_PROBES.with(|c| c.set(c.get() + 1));
        if let Some(&idx) = self.dir_idx.get(target) {
            return self.rows.get(idx as usize);
        }
        let first = target.strip_prefix(dir).ok()?.components().next()?;
        let &idx = self.dir_idx.get(dir.join(first).as_path())?;
        let row = self.rows.get(idx as usize)?;
        target.starts_with(row.path()).then_some(row)
    }

    /// O(1) check whether `target` is live under this listing (`dir`).
    fn covers_dir(&self, dir: &Path, target: &Path) -> bool {
        self.dir_row(dir, target).is_some()
    }

    /// O(1) lookup of a directory row whose displayed `row.path` equals `target`.
    #[inline(never)]
    fn exact_dir_row(&self, target: &Path) -> Option<&Row> {
        #[cfg(test)]
        DIR_PROBES.with(|c| c.set(c.get() + 1));
        let &idx = self.dir_idx.get(target)?;
        let row = self.rows.get(idx as usize)?;
        row.path_eq(target).then_some(row)
    }
}

/// The original children and the interior rows of any compacted folder chains.
struct WarmRows {
    children: Arc<Vec<Row>>,
    branches: Arc<Vec<Row>>,
}

/// Reads one folder for the tree from an already-opened descriptor `fd`.
fn list_from_fd(dir: &Path, fd: fs::File) -> Listing {
    // A folder that cannot be read has no time, so each check reads it again.
    let (mut rows, sure, capped, key, root_stamp, fd) = match read_dir_from_fd(dir, fd) {
        Ok(read) => read,
        Err(key) => {
            return Listing { stamps: [(dir.to_path_buf(), None)].into(), failed: true, key, ..Listing::default() };
        }
    };
    let mut stamps = vec![(dir.to_path_buf(), root_stamp.filter(|_| sure))];
    let searchable = resolved_folder(&fd, dir).is_some_and(|path| eligible_folder(&path, None));
    let mut branches = Vec::new();
    let mut replaced = Vec::new();
    for (i, row) in rows.iter_mut().enumerate() {
        if !row.dir {
            break;
        }
        if let Some(original) = chain(row, &fd, &mut stamps, &mut branches, searchable) {
            replaced.push((i, original));
        }
    }
    let mut dir_idx = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        if !row.dir {
            break;
        }
        let idx = i as i32;
        let full = row.path();
        let mut cur = full.as_path();
        while cur != dir && cur.starts_with(dir) {
            dir_idx.insert(cur.to_path_buf(), idx);
            let Some(parent) = cur.parent() else { break };
            cur = parent;
        }
    }
    let warm = if replaced.is_empty() {
        None
    } else {
        let mut children = rows.clone();
        for (i, row) in replaced {
            children[i] = row;
        }
        sort_rows(&mut branches, branch_order);
        Some(Box::new(WarmRows { children: Arc::new(children), branches: Arc::new(branches) }))
    };
    let indexed = warm.as_deref().map_or(&rows, |w| &w.children);
    let letters = indexed.iter().map(|r| name_bits(r.folded())).collect();
    Listing {
        rows: Arc::new(rows),
        dir_idx,
        letters,
        warm,
        stamps: stamps.into(),
        searchable,
        obs_gen: 0,
        key,
        failed: false,
        capped,
        sort_pending: false,
    }
}

/// Reads one folder for the tree (used in tests).
#[cfg(test)]
fn list(dir: &Path) -> Listing {
    match crate::fsio::here(dir, true) {
        Ok(fd) => list_from_fd(dir, fd),
        Err(_) => Listing { stamps: [(dir.to_path_buf(), None)].into(), failed: true, key: None, ..Listing::default() },
    }
}

fn name_bits(folded: &str) -> u128 {
    let mut found = 0;
    for b in folded.bytes() {
        // Filenames cannot contain NUL, so bit zero indexes names with non-ASCII characters.
        found |= 1u128 << if b.is_ascii() { b } else { 0 };
    }
    found
}

fn branch_order(a: &Row, b: &Row) -> std::cmp::Ordering {
    a.parent_dir().cmp(&b.parent_dir())
}

/// Walks the chain from one folder row and appends the stamp of each chain folder. A chain of folders with one child
/// folder each shows on one row, for example `src/bin`. A closed chain also changes when an item comes into one of its
/// folders. A chain folder that another read uses now is not read: its row ends there, and its time stays
/// unknown, so a later check reads this folder again (R-F5-3). Each step opens through the handle of the step before
/// with `O_NOFOLLOW`, never following a directory symlink.
#[inline(never)]
fn chain(
    row: &mut Row,
    dir: &fs::File,
    stamps: &mut Vec<Stamp>,
    branches: &mut Vec<Row>,
    searchable: bool,
) -> Option<Row> {
    if row.is_link() {
        return None;
    }
    let want = row.ident().map(|i| i.key);
    let at = Path::new(row.file_name().unwrap_or_default());
    let mut cur = crate::fsio::open_at(dir.as_raw_fd(), at, DIR | libc::O_NOFOLLOW).ok().filter(|c| key_of(c) == want);
    let mut original = None;
    let interiors = searchable;
    let mut path = row.path();
    loop {
        // Stamp the exact open directory descriptor `cur` before enumerating it, so an alias swap cannot
        // pair one inode's stamp with another inode's entries.
        let Some((time, child)) =
            crate::slow::now(&path, || (cur.as_ref().and_then(stamp_fd), cur.as_ref().and_then(only_folder)))
        else {
            break stamps.push((path, None));
        };
        stamps.push((path.clone(), time));
        let Some((name, next, ident)) = child else { break };
        if searchable {
            if original.is_none() {
                original = Some(row.clone());
            } else if interiors {
                branches.push(raw_folder(row));
            }
        }
        let next_parent = Arc::new(DirMeta { path: path.clone(), key: Some(ident.parent) });
        let leaf = path.join(&name);
        let data = row.edit();
        data.name.push('/');
        data.name.push_str(&name.to_string_lossy());
        let cleaned = clean_opt(&data.name).map(String::into_boxed_str);
        data.rare = Some(Box::new(Rare { raw_leaf: Some(name.into_boxed_os_str()), cleaned, target: ident.target }));
        data.parent = next_parent;
        data.key = ident.key;
        data.has_ident = true;
        path = leaf;
        cur = Some(next);
    }
    if interiors && original.is_some() {
        branches.push(raw_folder(row));
    }
    original
}

fn raw_folder(row: &Row) -> Row {
    let raw = row.file_name().unwrap_or_default();
    let name = raw.to_string_lossy().into_owned();
    let raw_leaf = (raw != OsStr::new(name.as_str())).then(|| Box::<OsStr>::from(raw));
    Row::in_dir(Arc::clone(&row.parent), raw_leaf, name, true, row.has_ident.then_some(row.key), row.target())
}

/// Many child folders list with chains, mixed files, and exact stamps.
#[test]
fn many_folders_list_as_serial() {
    let root = std::env::temp_dir().join(format!("frn-split-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for i in 0..300 {
        fs::create_dir_all(root.join(format!("d{i:03}"))).unwrap();
    }
    fs::create_dir_all(root.join("d000/a/b")).unwrap();
    fs::create_dir_all(root.join("d001/x")).unwrap();
    fs::write(root.join("d002/f.txt"), "").unwrap();
    fs::create_dir_all(root.join("d003/p")).unwrap();
    fs::create_dir_all(root.join("d003/q")).unwrap();
    for i in 0..5 {
        fs::write(root.join(format!("f{i}.txt")), "").unwrap();
    }
    let got = list(&root);
    let _ = fs::remove_dir_all(&root);
    let stamped: Vec<_> = got.stamps.iter().map(|s| s.0.strip_prefix(&root).unwrap().to_str().unwrap()).collect();
    assert!(!got.failed);
    assert_eq!((stamped.len(), &stamped[..6]), (304, &["", "d000", "d000/a", "d000/a/b", "d001", "d001/x"][..]));
    assert_eq!(got.rows.iter().filter(|r| r.dir).count(), 300);
    let names: Vec<&str> = got.rows.iter().map(|r| r.name.as_str()).collect();
    for name in ["d000/a/b", "d001/x", "d002", "d003", "d299"] {
        assert!(names.contains(&name), "missing row {name}");
    }
}

enum ReadOutcome {
    Listed(Box<Listing>),
    Unchanged,
    /// A compact-chain stamp could not be checked without blocking another worker; never treated as settled unchanged.
    Incomplete,
    /// An expanded non-symlink directory (or an ancestor below root) became a symlink or escaped root.
    Symlinked,
    /// The read was dropped before running (e.g. thread pool refusal).
    Dropped,
}

/// The end of one read: its folder, its read generation, and its outcome.
type Read = (PathBuf, i32, ReadOutcome);

// Separate queues let a synchronous listing wait leave search batches for the next app poll.
enum TreeUpdate {
    Read(Read),
    Search(u64, SearchUpdate),
}

enum SearchUpdate {
    Scan(ScanBatch),
    Verified(HashMap<PathBuf, Listing>),
}

#[cfg(test)]
impl SearchUpdate {
    fn scan(rows: Vec<Row>, finish: Option<ScanFinish>) -> Self {
        Self::Scan(ScanBatch { rows, checked: Vec::new(), finish })
    }
}

/// Shared update queue between worker threads and `Tree`.
/// Ownership invariant: `Tree` owns both the `UpdateRx` and a template `UpdateTx` clone, so `receiver_closed`
/// transitions to `true` only when `UpdateRx` (i.e. `Tree`) is dropped; late worker sends then drop immediately.
struct UpdateState {
    queue: VecDeque<TreeUpdate>,
    receiver_closed: bool,
}

type UpdateQueue = Arc<(Mutex<UpdateState>, Condvar)>;

#[derive(Clone)]
struct UpdateTx(UpdateQueue);

struct UpdateRx(UpdateQueue);

impl UpdateTx {
    fn send(&self, update: TreeUpdate) -> bool {
        let mut slot = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.receiver_closed {
            return false;
        }
        slot.queue.push_back(update);
        self.0.1.notify_one();
        true
    }
}

impl UpdateRx {
    fn try_recv(&self) -> Option<TreeUpdate> {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner).queue.pop_front()
    }

    fn recv_timeout(&self, wait: Duration) -> Option<TreeUpdate> {
        let deadline = Instant::now() + wait;
        let mut slot = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(update) = slot.queue.pop_front() {
            return Some(update);
        }
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let (guard, _) = self.0.1.wait_timeout(slot, left).unwrap_or_else(PoisonError::into_inner);
            slot = guard;
            if let Some(update) = slot.queue.pop_front() {
                return Some(update);
            }
        }
    }
}

impl Drop for UpdateRx {
    fn drop(&mut self) {
        let mut slot = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        slot.receiver_closed = true;
        slot.queue.clear();
    }
}

fn updates() -> Updates {
    let shared = Arc::new((Mutex::new(UpdateState { queue: VecDeque::new(), receiver_closed: false }), Condvar::new()));
    (UpdateTx(shared.clone()), UpdateRx(shared))
}

type Updates = (UpdateTx, UpdateRx);

fn post(tx: &UpdateTx, update: TreeUpdate) {
    if tx.send(update) {
        crate::slow::wake();
    }
}

/// Sends the end of one read and wakes the main loop. A read that is dropped before it sends, also when it is dropped
/// after `slow` took it, sends `ReadOutcome::Dropped`, so `reading` cannot keep its folder for ever.
struct Reply(Option<(PathBuf, i32, UpdateTx)>);

impl Reply {
    fn send(mut self, outcome: ReadOutcome) {
        if let Some((dir, gen_id, tx)) = self.0.take() {
            post(&tx, TreeUpdate::Read((dir, gen_id, outcome)));
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some((dir, gen_id, tx)) = self.0.take() {
            post(&tx, TreeUpdate::Read((dir, gen_id, ReadOutcome::Dropped)));
        }
    }
}

pub struct Tree {
    pub root: PathBuf,
    pub watch_gen: u64,
    /// Paths whose directory or alias inode changed and whose kernel inotify watches must be dropped and rebound.
    watch_rebind: HashSet<PathBuf>,
    /// Stable across query edits and rescans, renewed when the root or filter session changes.
    pub navigation_id: u64,
    pub rows: Rows,
    pub sel: usize,
    pub top: usize,
    pub root_selected: bool,
    pub filter: String,
    search: Option<Search>,
    scan_gen: u64,
    scans: Updates,
    /// The normal tree's open folders, preserved while collapsed or while the filter has its own rows.
    open: HashSet<PathBuf>,
    /// Directory symlinks that the user explicitly expanded via `open()`/`toggle()`. Non-symlink directories
    /// replaced by symlinks are never in this set and fail closed on automatic refresh.
    explicit_links: HashSet<PathBuf>,
    /// Pinned root directory descriptor synced from `App::root_pin` so child refreshes open with `RESOLVE_BENEATH`
    /// + `RESOLVE_NO_SYMLINKS` relative to the pinned root.
    root_pin: Option<Arc<fs::File>>,
    /// Currently displayed root and open folder paths from the last normal layout (O(1) `is_shown_live` lookup).
    shown: HashSet<PathBuf>,
    /// The listings of the root and of the open folders.
    lists: HashMap<PathBuf, Listing>,
    /// The folders that a thread reads now, mapped to the active read generation (reuses `HashMap<PathBuf, i32>`).
    reading: HashMap<PathBuf, i32>,
    /// Monotonic generation assigned to each directory read so invalidated pre-removal replies are dropped on arrival.
    read_gen: i32,
    /// True when `settle_until` deferred a normal tree layout at deadline expiry so `poll` runs it without overrun.
    layout_pending: bool,
    /// The reads come back on this channel. A new root makes a new tree, so a read for an old root is dropped.
    reads: Updates,
    /// A path that `reveal` selects when its row comes, after a slow read.
    want: Option<PathBuf>,
    /// Count of listings with `failed == true`, maintained in O(1) so draw and reveal checks never scan `lists`.
    failed: usize,
    /// Shown folders that an event found busy (a read ran, or it got no thread). Each reads once more later.
    dirty: HashSet<PathBuf>,
    /// Shown folders whose listing identity is unverified (refused/dropped, incomplete check, or parent/child mismatch).
    stale: HashSet<PathBuf>,
    /// Alt-G: the filter and the selected path before it, and the deleted rows.
    pick: Option<(String, Option<PathBuf>, HashSet<PathBuf>)>,
    /// After Alt-G: the path to select when its row comes, and the selection before Alt-G.
    pub pend: Option<(PathBuf, Option<PathBuf>)>,
    /// The folders that the end of Alt-G reads with no wait and no git run, and true when one came.
    quiet: (HashSet<PathBuf>, bool),
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.cancel_scan();
    }
}

impl Tree {
    pub fn new(root: PathBuf) -> Self {
        let (rows, open, lists, reading, want) =
            (Rows::default(), HashSet::new(), HashMap::new(), HashMap::new(), None);
        let mut tree = Self {
            root,
            watch_gen: 0,
            watch_rebind: HashSet::new(),
            navigation_id: crate::buffer::fresh_id(),
            rows,
            sel: 0,
            top: 0,
            root_selected: false,
            filter: String::new(),
            search: None,
            scan_gen: 0,
            scans: updates(),
            open,
            explicit_links: HashSet::new(),
            root_pin: None,
            shown: HashSet::new(),
            lists,
            reading,
            read_gen: 0,
            layout_pending: false,
            reads: updates(),
            want,
            failed: 0,
            dirty: HashSet::new(),
            stale: HashSet::new(),
            pick: None,
            pend: None,
            quiet: (HashSet::new(), false),
        };
        tree.build();
        tree
    }

    /// Syncs the pinned root directory descriptor from `App::root_pin` for confined child refreshes.
    pub fn set_root_pin(&mut self, pin: Option<Arc<fs::File>>) {
        self.root_pin = pin;
    }

    fn anchor_for(&self, dir: &Path) -> Option<PathBuf> {
        self.explicit_links
            .iter()
            .filter(|l| dir == l.as_path() || dir.starts_with(l.as_path()))
            .max_by_key(|l| l.as_os_str().len())
            .cloned()
    }

    /// Reads the shown folders again. The old rows of a folder stay until its read ends. A folder that a read uses now
    /// reads once more after that read.
    pub fn build(&mut self) {
        self.scan(Some(false));
        let dirs: Vec<PathBuf> = self.lists.keys().cloned().collect();
        let (asked, busy): (Vec<_>, Vec<_>) = dirs.into_iter().partition(|d| self.read(d, None, None, false));
        self.stale.extend(busy.iter().cloned());
        self.dirty.extend(busy);
        self.settle(asked, true);
    }

    /// Lays out the normal tree after opening or closing a folder.
    pub fn show(&mut self) {
        self.settle(Vec::new(), true);
    }

    pub fn filter_scope(&self) -> Option<&Path> {
        self.search.as_ref().map(|s| s.scope.as_path())
    }

    pub fn scanning(&self) -> bool {
        self.search.as_ref().is_some_and(|s| s.cancel.is_some() || s.retry.is_some())
    }

    #[cfg(test)]
    pub fn filter_status(&self) -> (bool, bool) {
        (self.scanning(), matches!(self.filter_end(), ScanEnd::Capped | ScanEnd::CappedPartial))
    }

    pub fn filter_end(&self) -> ScanEnd {
        self.search.as_ref().map_or(ScanEnd::Complete, |s| s.end)
    }

    pub fn set_filter(&mut self, query: String) {
        if query.is_empty() {
            return self.clear_filter();
        }
        self.navigation_id = crate::buffer::fresh_id();
        self.filter = query;
        if self.search.is_none() {
            let (scope, scope_key) = self.creation_folder();
            self.search = Some(Search {
                scope: scope.to_path_buf(),
                scope_key,
                selected: self.selected().map(|r| r.path()),
                root_selected: self.root_selected,
                saved_rows: std::mem::take(&mut self.rows),
                lists: HashMap::new(),
                previous: HashMap::new(),
                staged: HashMap::new(),
                updated: HashSet::new(),
                checked: HashSet::new(),
                replacing: false,
                cancel: None,
                retry: None,
                dirty: false,
                warm: false,
                cap: None,
                end: ScanEnd::Complete,
            });
            (self.root_selected, self.sel, self.top, self.want, self.pend) = (false, 0, 0, None, None);
            self.scan(Some(true));
        }
        self.want = None;
        self.root_selected = false;
        let keep = self.selected().map(|r| Arc::clone(&r.data));
        self.lay_out_search(keep.as_ref(), true);
    }

    fn clear_filter(&mut self) {
        if self.filter.is_empty() {
            return;
        }
        self.filter.clear();
        self.navigation_id = crate::buffer::fresh_id();
        self.cancel_scan();
        let Some(search) = self.search.take() else { return };
        (self.root_selected, self.want, self.rows) = (search.root_selected, search.selected, search.saved_rows);
        if self.root_selected {
            (self.sel, self.top) = (0, 0);
        }
        self.lay_out_now();
    }

    pub fn cancel_scan(&mut self) {
        if let Some(search) = &mut self.search {
            search.cancel();
            self.scan_gen = self.scan_gen.wrapping_add(1);
        }
    }

    pub fn scan_wait(&self, now: Instant) -> Option<Duration> {
        self.search.as_ref()?.retry.map(|at| at.saturating_duration_since(now))
    }

    /// A refresh keeps the current index until the first replacement batch.
    fn scan(&mut self, seeded: Option<bool>) {
        if self.pick.is_some() {
            return;
        }
        let Some(search) = &mut self.search else { return };
        search.stop_worker();
        search.dirty = false;
        self.scan_gen = self.scan_gen.wrapping_add(1);
        if let Some(seeded) = seeded {
            search.clear_index();
            search.warm = seeded && !in_git(&search.scope);
        } else {
            search.replacing = true;
        }
        self.start_scan();
    }

    fn start_scan(&mut self) {
        let Some(search) = &self.search else { return };
        let verify = search.cap.as_ref().filter(|_| !search.replacing).map(|cap| {
            // Check the whole eligible cache so later query edits can reuse this generation's index.
            let mut view = SearchRows::default();
            let all = Filter {
                parts: Vec::new(),
                relative: false,
                single_ascii: false,
                checking: true,
                mask: 0,
                rel: Default::default(),
            };
            self.walk_search(search, None, None, 0, &all, &mut view);
            let live = search.lists.get(cap.dir.as_path()).map(|l| l.rows.clone());
            Box::new(CapCheck { view, limit: Arc::clone(cap), live })
        });
        let (generation, scope, tx) = (self.scan_gen, search.scope.clone(), self.scans.0.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        let worker = Arc::clone(&cancel);
        let job = if verify.is_some() { ".frn-cap" } else { ".frn-filter" };
        let started = crate::slow::try_spawn_bg(&scope.join(job), move || {
            if let Some(check) = verify {
                let checked = verify_cached(&scope, &worker, &check);
                if !worker.load(Ordering::Relaxed) {
                    post(&tx, TreeUpdate::Search(generation, SearchUpdate::Verified(checked)));
                }
            } else {
                scan_folders(
                    scope,
                    &worker,
                    |batch| post(&tx, TreeUpdate::Search(generation, SearchUpdate::Scan(batch))),
                    FILTER_CAP,
                );
            }
        });
        let search = self.search.as_mut().unwrap();
        search.cancel = started.then_some(cancel);
        search.retry = (!started).then(|| Instant::now() + crate::slow::WAIT);
    }

    #[inline(never)]
    fn poll_search(&mut self) -> bool {
        if self.scan_wait(Instant::now()) == Some(Duration::ZERO) {
            self.start_scan();
        }
        let mut changed = false;
        let mut keep = None;
        while let Some(reply) = self.scans.1.try_recv() {
            let TreeUpdate::Search(generation, update) = reply else { continue };
            if generation != self.scan_gen || self.pick.is_some() || self.search.is_none() {
                continue;
            }
            if !changed {
                keep = self.selected().map(|r| Arc::clone(&r.data));
                let search = self.search.as_mut().unwrap();
                if search.replacing {
                    search.begin_replacement(&self.lists);
                }
                // Release the old view before extending its scanned snapshots.
                self.rows = Rows::default();
                changed = true;
            }
            let search = self.search.as_mut().unwrap();
            let ScanBatch { rows, checked, finish } = match update {
                SearchUpdate::Scan(batch) => batch,
                SearchUpdate::Verified(lists) => {
                    search.cancel = None;
                    search.clear_previous();
                    for (dir, list) in lists {
                        search.lists.insert(dir, list);
                    }
                    continue;
                }
            };
            // Retire old descendants before a completed listing removes the old ancestor row.
            prune_previous_branches(&mut search.previous, &rows);
            let mut rows = rows.into_iter();
            let mut next = rows.next();
            while let Some(row) = next {
                let parent = row.parent_dir().unwrap().to_path_buf();
                // A scan emits each directory's children in order, possibly across several batches.
                let entry = listing(&mut search.lists, &parent);
                entry.sort_pending = true;
                let list = edit_rows(&mut entry.rows);
                list.push(row);
                next = loop {
                    match rows.next() {
                        Some(row) if row.parent_dir() == Some(&parent) => list.push(row),
                        next => break next,
                    }
                };
            }
            for dir in checked {
                if search.previous.remove(dir.as_path()).is_some() && !search.lists.contains_key(dir.as_path()) {
                    discard_previous(&mut search.previous, &dir);
                }
                search.checked.insert(dir);
            }
            if let Some(finish) = finish {
                search.finished(finish);
            }
        }
        if changed {
            let search = self.search.as_mut().unwrap();
            for list in search.lists.values_mut() {
                if std::mem::take(&mut list.sort_pending) {
                    sort_rows(edit_rows(&mut list.rows), row_order);
                }
            }
            let verify = search.cancel.is_none() && search.cap.is_some();
            self.lay_out_search(keep.as_ref(), false);
            if verify {
                self.start_scan();
            }
        }
        if !self.picking() && self.search.as_ref().is_some_and(|s| s.dirty && s.cancel.is_none() && s.retry.is_none()) {
            self.scan(None);
            return true;
        }
        changed
    }

    #[inline(never)]
    fn lay_out_search(&mut self, keep: Option<&Arc<RowData>>, edited: bool) {
        let Some(search) = &self.search else { return };
        let query = fold(&self.filter);
        let filter = Filter::new(query.as_deref().unwrap_or(&self.filter));
        let mut view = SearchRows::default();
        self.walk_search(search, None, None, 0, &filter, &mut view);
        let rows = Rows::Filtered(view);
        let wanted = self.want.as_deref().and_then(|p| rows.exact_index(p));
        let keep = keep.and_then(|k| rows.index_of(k)).filter(|&i| !edited || filter.row(&rows[i], &search.scope));
        if wanted.is_some() || !self.scanning() {
            self.want = None;
        }
        if self.root_selected {
            (self.sel, self.top) = (0, 0);
        } else {
            self.sel = wanted.or(keep).or_else(|| rows.iter().position(|r| filter.row(r, &search.scope))).unwrap_or(0);
        }
        self.rows = rows;
    }

    fn walk_search(
        &self,
        search: &Search,
        branch: Option<&Listing>,
        at: Option<SearchFolder<'_>>,
        depth: u8,
        f: &Filter<'_>,
        view: &mut SearchRows,
    ) {
        let (folder, dir, live) = match at {
            Some((row, path, live)) => (Some(row), path, live),
            None => (None, search.scope.as_path(), search.lists.get(search.scope.as_path())),
        };
        let folder_key = folder.and_then(Row::folder_key);
        let cap = search.cap.as_deref();
        if let Some(cap) = cap
            && let Some(key) = folder_key
            && !cap.owns(dir, key)
        {
            return;
        }
        let boundary = cap.map(|cap| cap.dir.as_path());
        let at_limit = boundary == Some(dir);
        let key = cap.filter(|_| at_limit).map(|cap| &cap.key).or(folder_key.as_ref());
        let (branch, warm) =
            if search.warm && (at_limit || !folder.is_some_and(Row::is_link)) && (key.is_some() || folder.is_none()) {
                self.cached_folder(search, dir, branch, key)
            } else {
                (None, None)
            };
        let cached = search
            .previous
            .get(dir)
            .map(|list| (&list.rows, 0..list.rows.len(), &[][..]))
            .or(warm)
            .filter(|_| !search.checked.contains(dir));
        let walk = SearchWalk { search, branch, filter: f, boundary };
        let source = view.sources.len();
        let run = Hit { at: 0, source, row: 0, depth, open: false, cached: false };
        let (rows, range, letters, cached) = match (cached, live) {
            (Some((rows, range, letters)), Some(l)) => {
                view.sources.push(Arc::clone(rows));
                view.sources.push(Arc::clone(&l.rows));
                let offset = range.start;
                merge_ranges(&rows[range], &l.rows, &mut |cached, span| {
                    if cached {
                        let run = Hit { cached: f.checking, ..run };
                        self.project_search(&walk, rows, span.start + offset..span.end + offset, letters, run, view);
                    } else {
                        let run = Hit { source: source + 1, ..run };
                        self.project_search(&walk, &l.rows, span, &[], run, view);
                    }
                });
                return;
            }
            (Some((rows, range, letters)), None) => (rows, range, letters, f.checking),
            (_, Some(l)) => (&l.rows, 0..l.rows.len(), &[][..], false),
            _ => return,
        };
        view.sources.push(Arc::clone(rows));
        self.project_search(&walk, rows, range, letters, Hit { cached, ..run }, view);
    }

    #[inline(never)]
    fn project_search(
        &self,
        walk: &SearchWalk<'_>,
        rows: &[Row],
        range: std::ops::Range<usize>,
        letters: &[u128],
        run: Hit,
        view: &mut SearchRows,
    ) {
        if range.is_empty() {
            return;
        }
        let SearchWalk { search, branch, filter: f, boundary } = *walk;
        let depth = run.depth;
        let slash = f.parts == ["/"];
        let all = f.parts.is_empty() || (slash && depth != 0);
        let warm_children = search.warm && (branch.is_some() || self.lists.len() > 1);
        let descend = rows.get(range.start).is_some_and(|r| r.dir)
            && (warm_children || !search.lists.is_empty() || !search.previous.is_empty())
            && usize::from(depth) + 1 < FILTER_DEPTH;
        if !descend && (all || slash) {
            if all {
                view.push(run, range.start, range.end);
            }
            return;
        }
        let mask = if letters.is_empty() { 0 } else { f.mask };
        let mut start = range.start;
        let mut path = PathBuf::new();
        for i in range.clone() {
            let mut live = None;
            let expand = descend && rows[i].dir && {
                let rpath = rows[i].path_in(&mut path);
                live = search.lists.get(rpath);
                (live.is_some()
                    || search.previous.contains_key(rpath)
                    || boundary == Some(rpath)
                    || (warm_children
                        && !rows[i].is_link()
                        && (self.lists.contains_key(rpath)
                            || branch.is_some_and(|l| l.compact_child(rpath).is_some()))))
                    && !skip_folder(rpath)
            };
            let hit = all
                || (!slash
                    && if mask == 0 {
                        f.row(&rows[i], &search.scope)
                    } else if (letters[i] & mask) != mask {
                        false
                    } else {
                        f.single_ascii || f.matches(rows[i].folded())
                    });
            if expand || !hit {
                view.push(run, start, i);
                start = i + 1;
            }
            if expand {
                let at = view.hits.len();
                view.push(run, i, i + 1);
                self.walk_search(search, branch, Some((&rows[i], &path, live)), depth + 1, f, view);
                if view.hits.len() > at + 1 {
                    view.hits[at].open = true;
                } else if !hit {
                    view.hits.pop();
                    view.len -= 1;
                }
            }
        }
        view.push(run, start, range.end);
    }

    #[inline(never)]
    fn cached_folder<'a>(
        &'a self,
        search: &'a Search,
        dir: &Path,
        branch: Option<&'a Listing>,
        key: Option<&Key>,
    ) -> (Option<&'a Listing>, Option<SearchSource<'a>>) {
        let l = search
            .staged
            .get(dir)
            .filter(|l| l.searchable && key.is_some() && l.key.as_ref() == key)
            .or_else(|| self.lists.get(dir));
        if let Some(l) = l {
            if !l.searchable || (key.is_some() && l.key.as_ref() != key) {
                return (None, None);
            }
            let warm = l.warm.as_deref();
            let rows = l.children();
            return (warm.map(|_| l), Some((rows, 0..rows.len(), &l.letters)));
        }
        let cached = branch
            .and_then(|l| l.compact_child(dir))
            .filter(|(rows, range, _)| key == rows[range.start].parent_key().as_ref());
        (branch, cached)
    }

    /// Starts a read of `dir` on a thread, unless one runs. With `stamps`, the thread checks every stamp explicitly
    /// (treating unknown stamps or stat failures as changed and busy chain children as `Incomplete` rather than
    /// `Unchanged`) and confirms `verify` when provided.
    fn read(&mut self, dir: &Path, stamps: Option<Seen>, verify: Option<Verify>, bg: bool) -> bool {
        if self.reading.contains_key(dir) {
            return false;
        }
        self.read_gen = self.read_gen.wrapping_add(1);
        if self.read_gen == 0 {
            self.read_gen = 1;
        }
        let gen_id = self.read_gen;
        let dir = dir.to_path_buf();
        self.reading.insert(dir.clone(), gen_id);
        let (dir_key, reply) = (dir.clone(), Reply(Some((dir.clone(), gen_id, self.reads.0.clone()))));
        let (root, root_pin, anchor) = (self.root.clone(), self.root_pin.clone(), self.anchor_for(&dir));
        let job = move || {
            let list_dir = || match open_dir_confined(&root, root_pin.as_deref(), &dir, anchor.as_deref()) {
                Ok(fd) => ReadOutcome::Listed(Box::new(list_from_fd(&dir, fd))),
                Err(e) if is_symlink_or_escape(&e) => ReadOutcome::Symlinked,
                Err(_) => ReadOutcome::Listed(Box::new(Listing {
                    stamps: [(dir.clone(), None)].into(),
                    failed: true,
                    key: None,
                    ..Listing::default()
                })),
            };
            let outcome = if let Some(stamps) = stamps.as_ref() {
                let (mut changed, mut incomplete, mut symlinked) = (false, false, false);
                for (p, t) in stamps.iter() {
                    let Some(expected) = *t else {
                        changed = true;
                        break;
                    };
                    if *p == dir {
                        match open_dir_confined(&root, root_pin.as_deref(), p, anchor.as_deref()) {
                            Ok(fd) if stamp_fd(&fd) == Some(expected) => {}
                            Err(e) if is_symlink_or_escape(&e) => {
                                symlinked = true;
                                break;
                            }
                            _ => {
                                changed = true;
                                break;
                            }
                        }
                    } else {
                        // A chain folder another read uses now is never blocked on (R-F5-3), but marks the check
                        // `Incomplete` rather than `Unchanged` so stale state is never mistaken for verified.
                        let probed = crate::slow::now(p, || {
                            open_dir_confined(&root, root_pin.as_deref(), p, anchor.as_deref())
                                .ok()
                                .and_then(|fd| stamp_fd(&fd))
                        });
                        match probed {
                            Some(Some(m)) if m == expected => {}
                            Some(_) => {
                                changed = true;
                                break;
                            }
                            None => incomplete = true,
                        }
                    }
                }
                if !symlinked
                    && !changed
                    && let Some((leaf, parent, key, _pin)) = verify.as_ref()
                {
                    match open_dir_confined(&root, root_pin.as_deref(), &dir, anchor.as_deref()) {
                        Ok(fd) => {
                            let ok = key_of(&fd) == Some(*parent)
                                && key_at(fd.as_raw_fd(), Path::new(leaf), false)
                                    .is_ok_and(|(k, mode)| k == *key && mode & libc::S_IFMT == libc::S_IFREG);
                            if !ok {
                                changed = true;
                            }
                        }
                        Err(e) if is_symlink_or_escape(&e) => symlinked = true,
                        Err(_) => changed = true,
                    }
                }
                if symlinked {
                    ReadOutcome::Symlinked
                } else if changed {
                    list_dir()
                } else if incomplete {
                    ReadOutcome::Incomplete
                } else {
                    ReadOutcome::Unchanged
                }
            } else {
                list_dir()
            };
            reply.send(outcome);
        };
        // A refused job drops its reply, which sends `Dropped`. Only that reply frees the folder in `take`, so it
        // cannot free a newer read of the same folder.
        if bg { crate::slow::spawn_bg(&dir_key, job) } else { crate::slow::spawn(&dir_key, job) }
    }

    /// Lays out the rows when `new` is set or a read brings a change, asks for the folders with no listing, and waits a
    /// short time for the reads in `asked` and those that it starts, so a fast folder shows at once. A reply with no
    /// change lays out nothing. Enforces an absolute deadline so ready backlogs cannot overrun
    /// the synchronous budget. Returns true when a new listing came.
    fn settle(&mut self, asked: Vec<PathBuf>, new: bool) -> bool {
        self.settle_until(asked, new, Instant::now() + crate::slow::WAIT)
    }

    #[inline(never)]
    fn settle_until(&mut self, asked: Vec<PathBuf>, mut new: bool, end: Instant) -> bool {
        let mut waiting: HashSet<PathBuf> =
            asked.into_iter().filter(|d| self.reading.contains_key(d.as_path())).collect();
        let mut changed = false;
        new |= std::mem::take(&mut self.layout_pending);
        loop {
            if Instant::now() >= end {
                break;
            }
            if std::mem::take(&mut new) {
                let before_reading = self.reading.len();
                let missing = self.lay_out();
                if self.reading.len() < before_reading {
                    let reading = &self.reading;
                    retain_paths(&mut waiting, &mut |d| reading.contains_key(d));
                }
                for dir in missing {
                    if self.read(&dir, None, None, false) && !self.quiet.0.contains(dir.as_path()) {
                        waiting.insert(dir);
                    }
                }
            }
            if waiting.is_empty() {
                if self.search.is_none()
                    && let Some(p) = &self.want
                    && !self.has_pending_ancestor(p)
                    && self.lists_cover(p)
                {
                    self.want = None;
                }
                return changed;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            #[cfg(test)]
            crate::tests::G5A.with(|c| c.1.set(c.1.get() + 1));
            match self.reads.1.recv_timeout(left) {
                Some(read) => {
                    let (did_change, dir, followups, purged_reading) = self.take_with_dir(read, false);
                    #[cfg(test)]
                    if did_change && let Some(d) = AFTER_TAKE.with(|c| c.take()) {
                        std::thread::sleep(d);
                    }
                    new = did_change;
                    if purged_reading {
                        let reading = &self.reading;
                        retain_paths(&mut waiting, &mut |d| reading.contains_key(d));
                    }
                    for f in followups {
                        if self.reading.contains_key(f.as_path()) && !self.quiet.0.contains(f.as_path()) {
                            waiting.insert(f);
                        }
                    }
                    if let Some(dir) = dir
                        && !self.reading.contains_key(dir.as_path())
                    {
                        waiting.remove(dir.as_path());
                    }
                }
                None => break,
            }
            changed |= new;
            if Instant::now() >= end {
                break;
            }
        }
        self.layout_pending |= new;
        if self.layout_pending {
            crate::slow::wake();
        }
        changed
    }

    /// True when any ancestor of `path` (from `self.root` down to its parent) is currently reading, dirty, or stale.
    fn has_pending_ancestor(&self, path: &Path) -> bool {
        let mut cur = path.parent();
        while let Some(a) = cur {
            if !a.starts_with(&self.root) {
                break;
            }
            if self.reading.contains_key(a) || self.dirty.contains(a) || self.stale.contains(a) {
                return true;
            }
            cur = a.parent();
        }
        false
    }

    /// True when every open ancestor of `path` (including `self.root`) already has a listing.
    fn lists_cover(&self, path: &Path) -> bool {
        let mut cur = path.parent();
        while let Some(a) = cur {
            if !a.starts_with(&self.root) {
                break;
            }
            if (a == self.root || self.open.contains(a)) && !self.lists.contains_key(a) {
                return false;
            }
            cur = a.parent();
        }
        true
    }

    /// True when the nearest settled non-failed ancestor confirms `dir` is no longer present as a folder (O(1) per
    /// ancestor via `dir_idx`). Stops at the first settled non-failed ancestor so a busy grandparent never overrides
    /// a closer settled parent that confirmed `dir` gone.
    fn parent_confirms_absent(&self, dir: &Path) -> bool {
        parent_confirms_absent_in(&self.root, &self.reading, &self.dirty, &self.lists, dir)
    }

    /// Verifies that `path` still exists with the same kind (`is_dir`) after synchronization and returns its listed
    /// `(parent, item)` identity from that same matched row, or `None` if it vanished or changed kind.
    #[inline(never)]
    pub fn settled_item(&self, path: &Path, is_dir: bool) -> Option<Option<(Key, Key)>> {
        let parent = path.parent()?;
        if self.parent_confirms_absent(if is_dir { path } else { parent }) {
            return None;
        }
        let mut cur = Some(parent);
        while let Some(anc) = cur {
            if !anc.starts_with(&self.root) {
                break;
            }
            if !self.reading.contains_key(anc)
                && !self.dirty.contains(anc)
                && !self.stale.contains(anc)
                && let Some(l) = self.lists.get(anc)
                && !l.failed
            {
                if anc == parent {
                    if let Some(r) = l.child_row(path) {
                        return (r.dir == is_dir).then(|| r.ident().map(|i| (i.parent, i.key)));
                    }
                    if !l.capped && !l.covers_dir(anc, path) {
                        return None;
                    }
                } else if let Some(&idx) = l.dir_idx.get(parent)
                    && let Some(r) = l.rows.get(idx as usize)
                    && !r.path_eq(parent)
                {
                    // Settled ancestor compacted `parent` through its sole child directory (`r.path`):
                    // no file can exist in `parent`, and only a directory along `r.path` can exist.
                    if !is_dir || !r.starts_with_path(path) {
                        return None;
                    }
                }
                if let Some(&idx) = l.dir_idx.get(path) {
                    if !is_dir {
                        return None;
                    }
                    if let Some(r) = l.rows.get(idx as usize)
                        && r.path_eq(path)
                    {
                        return Some(r.ident().map(|i| (i.parent, i.key)));
                    }
                }
            }
            cur = anc.parent();
        }
        let row = &self.rows[self.rows.exact_index(path)?];
        (row.dir == is_dir).then(|| row.ident().map(|i| (i.parent, i.key)))
    }

    /// O(1)-per-level borrowed lookup of the nearest settled non-failed ancestor listing whose exact displayed row is `dir`.
    #[inline(never)]
    fn owner_dir_row<'a>(&self, dir: &'a Path) -> Option<(&'a Path, Option<Key>, i32)> {
        let mut cur = dir.parent();
        while let Some(a) = cur {
            if !a.starts_with(&self.root) {
                break;
            }
            if let Some(l) = self.lists.get(a)
                && !l.failed
                && let Some(r) = l.exact_dir_row(dir)
            {
                return Some((a, r.folder_key(), l.obs_gen));
            }
            cur = a.parent();
        }
        None
    }

    #[inline(never)]
    fn dispatch_reconcile(&mut self, reconcile: Vec<PathBuf>, bg: bool, followups: &mut Vec<PathBuf>) {
        for p in reconcile {
            if self.search.is_some() {
                self.dirty.insert(p);
            } else if self.read(&p, None, None, bg) {
                self.dirty.remove(p.as_path());
                followups.push(p);
            } else if self.reading.contains_key(p.as_path()) {
                self.dirty.insert(p.clone());
                followups.push(p);
            } else {
                self.dirty.insert(p);
            }
        }
    }

    /// True when `dir` is `self.root`, or is in `self.open` and not hidden inside a collapsed displayed ancestor or
    /// absorbed as a compact-chain interior. O(1) via `self.shown` for displayed folders.
    /// Caller must already know `!self.parent_confirms_absent(dir)`.
    #[inline(never)]
    fn is_shown_live(&self, dir: &Path) -> bool {
        if dir == self.root {
            return true;
        }
        if !self.open.contains(dir) {
            return false;
        }
        if !self.layout_pending && self.shown.contains(dir) {
            return true;
        }
        let mut cur = dir.parent();
        while let Some(anc) = cur {
            if !anc.starts_with(&self.root) {
                break;
            }
            let anc_shown = !self.layout_pending && self.shown.contains(anc);
            let anc_list = self.lists.get(anc);
            if !anc_shown && anc != self.root && !self.open.contains(anc) && anc_list.is_some() {
                return false;
            }
            if let Some(l) = anc_list
                && !l.failed
            {
                if l.dir_idx.contains_key(dir) && l.exact_dir_row(dir).is_none() {
                    return false;
                }
                if let Some(row) = l.dir_row(anc, dir)
                    && !row.path_eq(dir)
                    && !self.open.contains(row.path().as_path())
                {
                    return false;
                }
            }
            if anc_shown {
                return true;
            }
            cur = anc.parent();
        }
        true
    }

    #[inline(never)]
    fn remove_listing(&mut self, dir: &Path) -> bool {
        if let Some(old) = self.lists.remove(dir) {
            if old.failed {
                self.failed = self.failed.saturating_sub(1);
            }
            true
        } else {
            false
        }
    }

    /// Atomically purges every path in `dead` and its descendants from `open`, `shown`, `lists`, `dirty`, `stale`,
    /// `quiet.0`, and `reading` in strictly O(N) inner probes using a single-root fast path and memoized ancestor
    /// walk for multi-root batches. Returns `true` when any in-flight `reading` entry was invalidated.
    #[inline(never)]
    fn purge_subtrees(&mut self, dead: &HashSet<PathBuf>) -> bool {
        if dead.is_empty() {
            return false;
        }
        let before_reading = self.reading.len();
        let dead_lists: Vec<PathBuf> = {
            let mut prune = Prune::new(&self.root, dead);
            let mut keep = |p: &Path| prune.keep(p);
            retain_paths(&mut self.open, &mut keep);
            retain_paths(&mut self.explicit_links, &mut keep);
            retain_paths(&mut self.shown, &mut keep);
            retain_paths(&mut self.dirty, &mut keep);
            retain_paths(&mut self.stale, &mut keep);
            retain_paths(&mut self.quiet.0, &mut keep);
            let mut dead_lists = Vec::new();
            for p in self.lists.keys() {
                if !keep(p) {
                    dead_lists.push(p.clone());
                }
            }
            retain_reading(&mut self.reading, &mut keep);
            dead_lists
        };
        let mut dropped = false;
        for p in &dead_lists {
            dropped |= self.remove_listing(p);
        }
        if dropped {
            self.watch_gen = self.watch_gen.wrapping_add(1);
        }
        self.reading.len() < before_reading
    }

    #[inline(never)]
    fn drop_unshown(&mut self, dir: &Path, absent: bool) -> bool {
        if absent {
            let mut one = HashSet::with_capacity(1);
            one.insert(dir.to_path_buf());
            self.purge_subtrees(&one)
        } else {
            self.shown.remove(dir);
            if self.remove_listing(dir) {
                self.watch_gen = self.watch_gen.wrapping_add(1);
            }
            self.dirty.remove(dir);
            self.stale.remove(dir);
            self.quiet.0.remove(dir);
            false
        }
    }

    /// Keeps a listing for a folder that the tree still shows. A listing for a closed or deleted folder is dropped.
    /// Returns true when the rows must lay out again.
    fn take(&mut self, update: TreeUpdate) -> bool {
        self.take_with_dir(update, true).0
    }

    #[inline(never)]
    fn take_with_dir(&mut self, update: TreeUpdate, bg: bool) -> (bool, Option<PathBuf>, Vec<PathBuf>, bool) {
        let TreeUpdate::Read((dir, gen_id, outcome)) = update else { return (false, None, Vec::new(), false) };
        if self.reading.get(dir.as_path()) != Some(&gen_id) {
            return (false, None, Vec::new(), false);
        }
        self.reading.remove(dir.as_path());
        let absent = self.parent_confirms_absent(&dir);
        let shown = !absent && self.is_shown_live(&dir);
        let mut list = match outcome {
            ReadOutcome::Dropped | ReadOutcome::Incomplete => {
                // A dropped or incomplete read starts no read and lays out nothing, so a thread refusal or busy chain
                // child cannot spin-loop. A shown folder stays dirty and stale until a full read completes.
                let purged = if shown {
                    self.dirty.insert(dir.clone());
                    self.stale.insert(dir.clone());
                    false
                } else {
                    self.drop_unshown(&dir, absent)
                };
                return (false, Some(dir), Vec::new(), purged);
            }
            ReadOutcome::Unchanged => {
                let mut followups = Vec::new();
                if self.redo(&dir, shown, bg) {
                    followups.push(dir.clone());
                }
                if !shown {
                    let purged = self.drop_unshown(&dir, absent);
                    return (false, Some(dir), followups, purged);
                }
                if !self.dirty.contains(dir.as_path()) && !self.reading.contains_key(dir.as_path()) {
                    self.stale.remove(dir.as_path());
                }
                return (!self.lists.contains_key(dir.as_path()), Some(dir), followups, false);
            }
            ReadOutcome::Symlinked => {
                // An expanded non-symlink directory (or an ancestor below root) became a symlink.
                // Collapse it immediately without enumerating the replacement target and refresh its parent.
                let purged = self.purge_subtrees(&HashSet::from([dir.clone()]));
                self.watch_rebind.insert(dir.clone());
                self.watch_gen = self.watch_gen.wrapping_add(1);
                let mut followups = Vec::new();
                if let Some(parent) = dir.parent()
                    && self.lists.contains_key(parent)
                {
                    self.stale.insert(parent.to_path_buf());
                    self.dispatch_reconcile(vec![parent.to_path_buf()], bg, &mut followups);
                }
                return (true, Some(dir), followups, purged);
            }
            ReadOutcome::Listed(list) => *list,
        };
        list.obs_gen = gen_id;
        let mut followups = Vec::new();
        if self.redo(&dir, shown, bg) {
            followups.push(dir.clone());
        }
        if !shown {
            let purged = self.drop_unshown(&dir, absent);
            return (false, Some(dir), followups, purged);
        }
        // A folder that cannot be read now keeps the rows of its last read. A read that fails again changes
        // nothing, so it lays out nothing and starts no git run.
        let mut old = self.lists.remove(dir.as_path());
        if old.as_ref().is_some_and(|o| o.failed) {
            self.failed = self.failed.saturating_sub(1);
        }
        let mut reconcile = Vec::new();
        let mut rebind_any = false;
        // Reconcile parent/child key disagreement BEFORE updating search, purging subtrees, or installing rows.
        if dir != self.root
            && !list.failed
            && let Some((parent_path, Some(pk), parent_obs)) = self.owner_dir_row(&dir)
            && let Some(ck) = list.key
            && ck != pk
        {
            let child_older = parent_obs != 0 && gen_id.wrapping_sub(parent_obs) < 0;
            self.watch_rebind.insert(dir.clone());
            // Always quarantine normal `self.lists[dir]` so disagreeing replies never overwrite or prune live subtrees.
            self.stale.insert(dir.clone());
            reconcile.push(dir.clone());
            let mut staged_search = false;
            if !child_older {
                let parent_path = parent_path.to_path_buf();
                self.stale.insert(parent_path.clone());
                reconcile.push(parent_path);
                if let Some(o) = old.as_mut() {
                    o.key = None;
                }
                if old.is_some()
                    && let Some(search) = &mut self.search
                    && (dir.starts_with(&search.scope) || search.scope.starts_with(&dir))
                {
                    search.staged.insert(dir.clone(), list);
                    search.updated.insert(dir.clone());
                    search.dirty = true;
                    staged_search = true;
                }
            }
            if let Some(old) = old {
                if old.failed {
                    self.failed += 1;
                }
                self.lists.insert(dir.clone(), old);
            }
            self.watch_gen = self.watch_gen.wrapping_add(1);
            self.dispatch_reconcile(reconcile, bg, &mut followups);
            return (staged_search, Some(dir), followups, false);
        }
        let again = list.failed && old.as_ref().is_some_and(|old| old.failed);
        let key_changed = old.as_ref().is_none_or(|old| old.key != list.key);
        let key_moved = old.as_ref().is_some_and(|old| old.key != list.key);
        if let Some(old) = &old
            && list.stamps.len() > 1
        {
            // O(M) index reusing existing `HashMap<PathBuf, i32>` instantiation (no extra sort/table monomorphization).
            let mut old_idx: HashMap<PathBuf, i32> = HashMap::with_capacity(old.stamps.len());
            for (i, (op, _)) in old.stamps.iter().enumerate() {
                old_idx.insert(op.clone(), i as i32);
            }
            for (p, s) in list.stamps.iter() {
                if p != &dir
                    && let Some(&i) = old_idx.get(p.as_path())
                {
                    let moved = match (old.stamps[i as usize].1, *s) {
                        (Some(os), Some(s)) => (os.0, os.1) != (s.0, s.1),
                        // Unknown -> known stamp cannot prove inode continuity; rebind conservatively.
                        (None, Some(_)) => true,
                        _ => false,
                    };
                    if moved {
                        self.watch_rebind.insert(p.clone());
                        rebind_any = true;
                    }
                }
            }
        }
        if list.failed
            && let Some(old) = &mut old
        {
            list.rows = std::mem::take(&mut old.rows);
            list.dir_idx = std::mem::take(&mut old.dir_idx);
            list.searchable = false;
        }
        if let Some(search) = &mut self.search
            && !list.failed
            && (dir.starts_with(&search.scope) || search.scope.starts_with(&dir))
        {
            search.updated.insert(dir.clone());
            search.dirty |= key_changed
                || old.as_ref().is_some_and(|old| {
                    old.rows != list.rows
                        || ((old.warm.is_some() || list.warm.is_some()) && old.children() != list.children())
                });
        }
        if dir == self.root {
            if key_moved {
                self.watch_rebind.insert(dir.clone());
                rebind_any = true;
            }
        } else if key_moved {
            self.watch_rebind.insert(dir.clone());
            rebind_any = true;
            if self.owner_dir_row(&dir).is_none()
                && let Some(parent) = dir.parent()
                && self.lists.contains_key(parent)
            {
                self.stale.insert(parent.to_path_buf());
                reconcile.push(parent.to_path_buf());
            }
        }
        let mut purged_reading = false;
        if !list.failed {
            if let Some(old) = &old {
                let mut removed = HashSet::new();
                let mut unshown = HashSet::new();
                for or in old.rows.iter().take_while(|r| r.dir) {
                    let or_path = or.path();
                    if !list.covers_dir(&dir, &or_path) {
                        if !list.capped {
                            removed.insert(or_path);
                        } else {
                            // A capped listing is partial and is not evidence of deletion: keep remembered
                            // expansion state (even after a transient child read error) and refresh cached children.
                            if self.lists.contains_key(or_path.as_path()) {
                                self.stale.insert(or_path.clone());
                            }
                            unshown.insert(or_path);
                        }
                    } else if list.exact_dir_row(&or_path).is_none() {
                        // `or_path` split (e.g. `a/b` -> collapsed `a`) or became an interior (`a/b` -> `a/b/c`):
                        // invalidate `shown` for `or_path` and its descendants without purging remembered `open`.
                        unshown.insert(or_path);
                    }
                }
                if !unshown.is_empty() {
                    Prune::retain_one(&self.root, &unshown, &mut self.shown);
                }
                purged_reading = self.purge_subtrees(&removed);
            }
            if list.rows.len() == 1
                && list.rows[0].dir
                && old.as_ref().is_none_or(|o| !(o.rows.len() == 1 && o.rows[0].dir))
                && let Some((parent, _, _)) = self.owner_dir_row(&dir)
                && !reconcile.iter().any(|p| p == parent)
            {
                reconcile.push(parent.to_path_buf());
            }
            let mut symlinked = HashSet::new();
            for r in list.rows.iter().take_while(|r| r.dir) {
                let rpath = r.path();
                if r.is_link()
                    && !self.explicit_links.contains(rpath.as_path())
                    && (self.open.contains(rpath.as_path()) || self.lists.contains_key(rpath.as_path()))
                {
                    symlinked.insert(rpath.clone());
                    self.watch_rebind.insert(rpath);
                    rebind_any = true;
                    continue;
                }
                let rk = r.folder_key();
                if let Some(child) = self.lists.get_mut(rpath.as_path()) {
                    // Only a concrete known key `Some(rk)` disagreeing invalidates the child listing.
                    if let Some(rk) = rk
                        && child.key != Some(rk)
                    {
                        child.key = None;
                        self.stale.insert(rpath.clone());
                        self.watch_rebind.insert(rpath.clone());
                        rebind_any = true;
                        reconcile.push(rpath);
                    }
                } else if let Some(old) = &old {
                    let changed = match old.exact_dir_row(&rpath) {
                        Some(or) => or.folder_key() != rk,
                        None => rpath
                            .strip_prefix(&dir)
                            .ok()
                            .and_then(|rel| rel.components().next())
                            .is_some_and(|first| old.dir_idx.contains_key(dir.join(first).as_path())),
                    };
                    if changed {
                        if let Some(first) = rpath.strip_prefix(&dir).ok().and_then(|rel| rel.components().next()) {
                            self.watch_rebind.insert(dir.join(first));
                        }
                        self.watch_rebind.insert(rpath);
                        rebind_any = true;
                    }
                }
            }
            if !symlinked.is_empty() {
                purged_reading |= self.purge_subtrees(&symlinked);
            }
        }
        if key_changed
            || rebind_any
            || old.as_ref().is_some_and(|old| !old.stamps.iter().map(|s| &s.0).eq(list.stamps.iter().map(|s| &s.0)))
        {
            self.watch_gen = self.watch_gen.wrapping_add(1);
        }
        // A listing after Alt-G lays out at the next poll.
        let quiet = self.quiet.0.remove(dir.as_path());
        self.quiet.1 |= quiet;
        let failed = list.failed;
        if failed {
            self.failed += 1;
            // Failed refresh retains old rows and MUST stay stale until a healthy read succeeds.
            self.stale.insert(dir.clone());
        } else if !self.reading.contains_key(dir.as_path()) && !self.dirty.contains(dir.as_path()) {
            self.stale.remove(dir.as_path());
        }
        self.lists.insert(dir.clone(), list);
        self.dispatch_reconcile(reconcile, bg, &mut followups);
        (!again && !quiet, Some(dir), followups, purged_reading)
    }

    /// For the main loop: takes the reads that ended. Some(true): the rows changed. Some(false): only reads after Alt-G.
    pub fn poll(&mut self) -> Option<bool> {
        let mut changed = false;
        let mut replied = false;
        while let Some(read) = self.reads.1.try_recv() {
            replied = true;
            changed |= self.take(read);
        }
        let pending_layout = std::mem::take(&mut self.layout_pending);
        if changed || pending_layout {
            self.settle(Vec::new(), true);
        } else if replied
            && self.search.is_none()
            && let Some(p) = &self.want
            && !self.has_pending_ancestor(p)
            && self.lists_cover(p)
        {
            self.lay_out();
        }
        let quiet = std::mem::take(&mut self.quiet.1);
        _ = quiet.then(|| self.lay_out_now());
        let scanned = self.poll_search();
        (changed || pending_layout || quiet || scanned).then_some(changed || pending_layout)
    }

    /// Lays out the rows and reads the shown folders with no listing, with no wait and no git run.
    fn lay_out_now(&mut self) {
        for dir in self.lay_out() {
            self.read(&dir, None, None, false);
        }
    }

    /// The folder and the item of the row at `path`, as frn listed them.
    pub fn listed(&self, path: &Path) -> Option<(Key, Key)> {
        self.rows[self.rows.exact_index(path)?].ident().map(|i| (i.parent, i.key))
    }

    /// Fresh folder key from settled normal-tree listings (direct listing, displayed compact row, or parent's
    /// original children) before falling back to `self.rows`.
    #[inline(never)]
    fn normal_folder_key(&self, dir: &Path) -> Option<Option<Key>> {
        if let Some(l) = self.lists.get(dir)
            && !l.failed
            && l.key.is_some()
        {
            return Some(l.key);
        }
        if let Some((_, key, _)) = self.owner_dir_row(dir) {
            return Some(key);
        }
        if let Some(parent) = dir.parent()
            && let Some(l) = self.lists.get(parent)
            && !l.failed
            && let Some(row) = l.child_row(dir)
            && row.dir
        {
            return Some(row.folder_key());
        }
        None
    }

    /// The key of the folder `dir` as frn listed it: from settled normal listings, else from its row, where a link
    /// gives the key of its folder.
    #[inline(never)]
    pub fn folder_key(&self, dir: &Path) -> Option<Key> {
        let row = || self.rows[self.rows.exact_index(dir)?].folder_key();
        self.normal_folder_key(dir).flatten().or_else(|| self.lists.get(dir).and_then(|l| l.key)).or_else(row)
    }

    pub fn creation_folder(&self) -> (PathBuf, Option<Key>) {
        if let Some(row) = self.selected().filter(|r| !r.note) {
            return if row.dir {
                let rpath = row.path();
                let key = if self.search.is_none() { self.folder_key(&rpath) } else { row.folder_key() };
                (rpath, key)
            } else {
                (row.parent_dir().unwrap_or(&self.root).to_path_buf(), row.parent_key())
            };
        }
        if !self.root_selected
            && let Some(search) = &self.search
        {
            return (search.scope.clone(), search.scope_key);
        }
        (self.root.clone(), self.folder_key(&self.root))
    }

    /// Verifies that `dir` still exists in the settled tree and returns its current folder key, or `None` if `dir`
    /// disappeared during synchronization.
    #[inline(never)]
    pub fn creation_key(&self, dir: &Path) -> Option<Option<Key>> {
        if dir == self.root {
            return Some(self.folder_key(&self.root));
        }
        // Always consult conclusive settled parent deletion evidence before trusting cached search rows.
        if self.parent_confirms_absent(dir) {
            return None;
        }
        if let Some(key) = self.normal_folder_key(dir) {
            return Some(key);
        }
        if let Some(search) = &self.search {
            if let Some(i) = self.rows.exact_index(dir)
                && self.rows[i].dir
            {
                return Some(self.rows[i].folder_key());
            }
            if dir == search.scope.as_path() {
                let live = self.lists.contains_key(dir);
                let has_child = self.rows.iter().any(|r| r.parent_dir() == Some(dir));
                if live || has_child || search.scope_key.is_some() {
                    return Some(self.lists.get(dir).and_then(|l| l.key).or(search.scope_key));
                }
                return None;
            }
            return self.rows.iter().find(|r| r.parent_dir() == Some(dir)).map(|r| r.parent_key());
        }
        (self.lists.contains_key(dir) || self.rows.exact_index(dir).is_some_and(|i| self.rows[i].dir))
            .then(|| self.folder_key(dir))
    }

    /// A save that wrote a new file at `path` in place of the file `was` gives its row the key `now`. Its folder reads
    /// again, so a listing that began before the save does not stay.
    pub fn saved(&mut self, path: &Path, physical: &Path, keys: Option<(Key, Key)>) {
        let Some((was, now)) = keys else { return };
        self.saved_at(path, was, now);
        if physical != path {
            self.saved_at(physical, was, now);
        }
        if self.scanning() {
            self.scan(None);
        }
    }

    fn saved_at(&mut self, path: &Path, was: Key, now: Key) {
        let Some(parent) = path.parent() else { return };
        self.dirty.insert(parent.to_path_buf());
        let at = self.rows.exact_index(path);
        match &mut self.rows {
            Rows::Normal(rows) => saved_key(rows, path, was, now),
            Rows::Filtered(view) => {
                if let Some(i) = at {
                    let source = view.hit(i).source;
                    saved_key(edit_rows(&mut view.sources[source]), path, was, now);
                }
            }
        }
        let normal = self.lists.get_mut(parent);
        let (scanned, previous) =
            self.search.as_mut().map_or((None, None), |s| (s.lists.get_mut(parent), s.previous.get_mut(parent)));
        for list in [normal, scanned, previous] {
            let Some(list) = list else { continue };
            saved_key(edit_rows(&mut list.rows), path, was, now);
            if let Some(warm) = &mut list.warm {
                saved_key(edit_rows(&mut warm.children), path, was, now);
            }
        }
    }

    pub fn busy(&self) -> bool {
        !self.reading.is_empty()
    }

    /// True when the last read of `dir` failed.
    pub fn unreadable(&self, dir: &Path) -> bool {
        self.failed > 0 && self.lists.get(dir).is_some_and(|l| l.failed)
    }

    /// True while the tree waits for the first read of `dir`.
    pub fn loading(&self, dir: &Path) -> bool {
        !self.lists.contains_key(dir)
    }

    pub fn has_watch_rebind(&self) -> bool {
        !self.watch_rebind.is_empty()
    }

    pub fn take_watch_rebind(&mut self) -> HashSet<PathBuf> {
        std::mem::take(&mut self.watch_rebind)
    }

    pub fn extend_watch_rebind(&mut self, dirs: HashSet<PathBuf>) {
        self.watch_rebind.extend(dirs);
    }

    /// Synchronously reconciles any stale or in-flight ancestor listings affecting `target` before identity capture.
    /// Returns `true` only when every relevant identity source is settled and healthy — refusing stale capture on
    /// refusal, timeout, unresolved watcher/refresh reads, failed refreshes, or stale filtered targets.
    #[inline(never)]
    pub fn sync_dirty_for(&mut self, target: &Path) -> bool {
        let mut asked = Vec::new();
        let stale: Vec<PathBuf> = self
            .stale
            .iter()
            .filter(|d| {
                (d.as_path() == self.root || self.shown.contains(d.as_path()) || self.lists.contains_key(d.as_path()))
                    && target.starts_with(d)
            })
            .cloned()
            .collect();
        for d in stale {
            if self.read(&d, None, None, false) {
                self.dirty.remove(d.as_path());
                asked.push(d);
            } else if self.reading.contains_key(d.as_path()) {
                asked.push(d);
            }
        }
        for d in self.reading.keys() {
            if target.starts_with(d) && !asked.contains(d) {
                asked.push(d.clone());
            }
        }
        if !asked.is_empty() {
            self.settle(asked, false);
        }
        let mut cur = Some(target);
        while let Some(d) = cur {
            if !d.starts_with(&self.root) {
                break;
            }
            let list = self.lists.get(d);
            let reading = self.reading.contains_key(d);
            if d == self.root || self.shown.contains(d) || list.is_some() || reading {
                let failed = list.is_some_and(|l| l.failed);
                if self.stale.contains(d) || reading || failed || list.is_none() {
                    let resolved_by_parent = d == target
                        && d != self.root
                        && !failed
                        && list.is_none_or(|l| l.key.is_none())
                        && self.owner_dir_row(d).is_some_and(|(a, k, _)| {
                            k.is_some() && !self.stale.contains(a) && !self.reading.contains_key(a)
                        });
                    if !resolved_by_parent {
                        return false;
                    }
                }
            }
            cur = d.parent();
        }
        if let Some(search) = &self.search {
            let parent = target.parent();
            let verified = !search.dirty
                && !search.replacing
                && (search.checked.contains(target) || parent.is_some_and(|p| search.checked.contains(p)));
            if search.dirty || search.replacing || (self.scanning() && !verified) {
                let parent_settled = parent.is_some_and(|p| {
                    !self.stale.contains(p)
                        && !self.reading.contains_key(p)
                        && self
                            .lists
                            .get(p)
                            .is_some_and(|l| !l.failed && (l.child_row(target).is_some() || !l.covers_dir(p, target)))
                });
                let confirmed_present = target == self.root
                    || self.lists.get(target).is_some_and(|l| !l.failed)
                    || parent_settled
                    || self
                        .owner_dir_row(target)
                        .is_some_and(|(a, _, _)| !self.stale.contains(a) && !self.reading.contains_key(a));
                let confirmed_absent =
                    self.parent_confirms_absent(target) || parent.is_some_and(|p| self.parent_confirms_absent(p));
                if !confirmed_present && !confirmed_absent {
                    return false;
                }
            }
        }
        true
    }

    /// The rows from the listings. The selection stays on the same path when it is still there. Returns the shown
    /// folders that have no listing.
    #[inline(never)]
    fn lay_out(&mut self) -> Vec<PathBuf> {
        if self.pick.is_some() || self.search.is_some() {
            return Vec::new();
        }
        #[cfg(test)]
        LAYOUT_RUNS.with(|c| c.set(c.get() + 1));
        self.layout_pending = false;
        let keep = self.selected().map(|r| Arc::clone(&r.data));
        let (mut rows, mut missing, mut visited) = (Vec::new(), Vec::new(), HashSet::new());
        self.walk(&self.root, 0, &mut rows, &mut missing, &mut visited);
        self.rows = Rows::Normal(rows);
        let want = self.want.take();
        // Only a wanted path can be in a chain row. The kept path is a row path, so its exact
        // match costs what it did before.
        let w = want.as_ref().and_then(|p| row_of(&self.rows, p));
        if let (Some(path), Some(i)) = (want.as_deref(), w)
            && !self.rows[i].path_eq(path)
            && self.open.remove(path)
        {
            self.open.insert(self.rows[i].path());
            self.want = want;
            return self.lay_out();
        }
        let under_missing = |p: &Path| missing.iter().any(|m| p.starts_with(m));
        let mut dropped_any = false;
        // Drop listings no longer displayed (collapsed folders, absorbed compact interiors) BEFORE pruning `open`,
        // so stale unvisited listings cannot shadow a settled parent's absence check.
        let unvisited: Vec<PathBuf> = self
            .lists
            .keys()
            .filter(|p| *p != &self.root && !visited.contains(*p) && !under_missing(p))
            .cloned()
            .collect();
        for p in &unvisited {
            dropped_any |= self.remove_listing(p);
        }
        // Prune `open` ONLY when the nearest settled non-failed ancestor confirms absence.
        // Live collapsed folders keep their descendants in `open` so reopening restores expansion.
        let (root, reading, dirty, lists) = (&self.root, &self.reading, &self.dirty, &self.lists);
        retain_paths(&mut self.open, &mut |d| !parent_confirms_absent_in(root, reading, dirty, lists, d));
        let keep_live = |p: &Path, root: &Path, open: &HashSet<PathBuf>| {
            p == root || (open.contains(p) && (visited.contains(p) || under_missing(p)))
        };
        let mut dead = Vec::new();
        for p in self.lists.keys() {
            if !keep_live(p, &self.root, &self.open) {
                dead.push(p.clone());
            }
        }
        for p in &dead {
            dropped_any |= self.remove_listing(p);
        }
        if dropped_any {
            self.watch_gen = self.watch_gen.wrapping_add(1);
        }
        let (root, open, lists) = (&self.root, &self.open, &self.lists);
        let mut keep_aux = |p: &Path| keep_live(p, root, open) || lists.contains_key(p);
        retain_paths(&mut self.dirty, &mut keep_aux);
        retain_paths(&mut self.stale, &mut keep_aux);
        retain_reading(&mut self.reading, &mut keep_aux);
        let reading = &self.reading;
        retain_paths(&mut self.quiet.0, &mut |d| open.contains(d) && (reading.contains_key(d) || under_missing(d)));
        self.shown = visited;
        let at = |rows: &Rows, p: Option<&PathBuf>| p.and_then(|p| rows.exact_index(p));
        match w.or_else(|| self.rows.index_of(keep.as_ref()?)) {
            Some(i) => self.sel = i,
            None => self.sel = self.sel.min(self.rows.len().saturating_sub(1)),
        }
        // Retain `want` whenever an ancestor of `want` is still pending (even if `w.is_some()` in the old layout!)
        // or missing, so an unrelated folder's layout cannot consume `want` before a compact split arrives.
        self.want = want.filter(|p| (w.is_none() && under_missing(p)) || self.has_pending_ancestor(p));
        // After Alt-G: the row of its path, else the nearest shown folder above it, else the selection before Alt-G,
        // else the first row. The path waits while a shown folder still loads.
        if let Some((path, saved)) = self.pend.take() {
            let (rows, root, hit) = (&self.rows, &self.root, row_of(&self.rows, &path));
            let mut up = path.ancestors().skip(1).take_while(|p| *p != *root).filter_map(|p| row_of(rows, p));
            self.sel = hit.or_else(|| up.find(|&i| rows[i].dir)).or_else(|| at(rows, saved.as_ref())).unwrap_or(0);
            self.pend = (hit.is_none() && !missing.is_empty()).then_some((path, saved));
        }
        missing
    }

    fn walk(
        &self,
        dir: &Path,
        depth: usize,
        rows: &mut Vec<Row>,
        missing: &mut Vec<PathBuf>,
        visited: &mut HashSet<PathBuf>,
    ) {
        visited.insert(dir.to_path_buf());
        let Some(list) = self.lists.get(dir) else {
            return missing.push(dir.to_path_buf());
        };
        let mut path = PathBuf::new();
        for row in list.rows.iter() {
            let open = row.dir && !self.open.is_empty() && self.open.contains(row.path_in(&mut path));
            rows.push(Row { depth: depth as u32, open, ..row.clone() });
            if open {
                self.walk(&path, depth + 1, rows, missing, visited);
            }
        }
        if list.capped {
            rows.push(Row::note_row("capped: more entries not listed".into(), depth));
        }
    }

    /// Filters out child-directory stamps already verified directly by an open child's own concurrent check in the
    /// same batch, avoiding self-inflicted `slow::now` lock collisions between parent and open child workers.
    #[inline(never)]
    fn check_stamps(&self, dir: &Path, stamps: &Seen) -> Seen {
        if self.lists.len() <= 1 || stamps.len() <= 1 {
            return stamps.clone();
        }
        let covered = |p: &Path| {
            p != dir
                && !self.reading.contains_key(p)
                && !self.dirty.contains(p)
                && !self.stale.contains(p)
                && self.lists.get(p).is_some_and(|cl| {
                    !cl.failed
                        && cl.stamps.first().is_some_and(|(cp, cs)| cp == p && cs.is_some())
                        && !(cl.rows.len() == 1 && cl.rows[0].dir)
                })
        };
        if !stamps.iter().any(|(p, _)| covered(p)) {
            return stamps.clone();
        }
        let mut kept = Vec::new();
        for item in stamps.iter() {
            if !covered(&item.0) {
                kept.push(item.clone());
            }
        }
        kept.into()
    }

    #[inline(never)]
    fn stamp_watch(&self) -> Vec<(PathBuf, Seen)> {
        let mut out = Vec::with_capacity(self.lists.len());
        for (p, l) in &self.lists {
            out.push((p.clone(), self.check_stamps(p, &l.stamps)));
        }
        out
    }

    #[inline(never)]
    fn open_ancestors(&mut self, path: &Path) {
        let mut cur = path.parent();
        while let Some(a) = cur {
            if a == self.root || !a.starts_with(&self.root) {
                break;
            }
            self.open.insert(a.to_path_buf());
            cur = a.parent();
        }
    }

    /// Once a second: reads again each shown folder whose modified time changed. The times are read on the
    /// reader threads too.
    #[cfg(test)]
    pub fn refresh(&mut self) -> bool {
        let watch = self.stamp_watch();
        self.dirty.retain(|d| *d == self.root || self.open.contains(d));
        let asked = watch.into_iter().filter_map(|(d, s)| self.check(d, s)).collect();
        // A check with no change lays out nothing. A wanted row still lays out, so a want that did not come ends
        // at the next check, as before.
        let want = self.want.is_some();
        self.settle(asked, want)
    }

    /// Non-blocking once-a-second refresh for the live event loop: queues background folder checks without stalling UI
    /// input or scrolling. `poll()` applies any finished changes when they arrive.
    pub fn refresh_async(&mut self) {
        let watch = self.stamp_watch();
        self.dirty.retain(|d| *d == self.root || self.open.contains(d.as_path()));
        let mut asked = false;
        for (d, s) in watch {
            asked |= self.check(d, s).is_some();
        }
        // A dirty folder with no listing, such as a first read that got no thread, is not in `lists`.
        let mut first = Vec::new();
        for d in &self.dirty {
            if !self.lists.contains_key(d.as_path()) {
                first.push(d.clone());
            }
        }
        for d in first {
            if self.read(&d, None, None, true) {
                self.dirty.remove(d.as_path());
                asked = true;
            }
        }
        if !asked
            && let Some(p) = &self.want
            && self.reading.is_empty()
            && !self.has_pending_ancestor(p)
        {
            self.lay_out();
        }
    }

    /// The once-a-second check of `dir`. A folder that an event found busy or stale gets a full read instead.
    fn check(&mut self, dir: PathBuf, stamps: Seen) -> Option<PathBuf> {
        if self.dirty.contains(dir.as_path()) || self.stale.contains(dir.as_path()) {
            let ok = self.read(&dir, None, None, true);
            if ok {
                self.dirty.remove(dir.as_path());
            }
            self.stale.insert(dir.clone());
            return ok.then_some(dir);
        }
        if self.read(&dir, Some(stamps), None, true) {
            self.stale.insert(dir.clone());
            Some(dir)
        } else {
            None
        }
    }

    /// When a read of `dir` ends, a dirty mark on a shown folder reads it once more. The mark is dropped for a
    /// closed or deleted folder. It stays when the read gets no thread, so the once-a-second check tries again.
    fn redo(&mut self, dir: &Path, shown: bool, bg: bool) -> bool {
        if !self.dirty.remove(dir) || !shown {
            return false;
        }
        if self.read(dir, None, None, bg) {
            true
        } else {
            self.dirty.insert(dir.to_path_buf());
            if !self.reading.contains_key(dir) {
                self.stale.insert(dir.to_path_buf());
            }
            self.reading.contains_key(dir)
        }
    }

    /// A dirty or stale folder waits with no read running, so the main loop checks once a second until it is read.
    pub fn retry_waits(&self) -> bool {
        self.dirty.iter().any(|d| !self.reading.contains_key(d.as_path()))
            || self.stale.iter().any(|d| !self.reading.contains_key(d.as_path()))
    }

    /// All directories currently tracked by the tree (root, open folders, and compact chain folders) for `inotify`.
    pub fn watch_dirs(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for (dir, listing) in &self.lists {
            out.push(dir.clone());
            for (p, _) in listing.stamps.iter() {
                if p != dir {
                    out.push(p.clone());
                }
            }
        }
        out
    }

    /// Queues background re-reads for only the listed folders affected by `changed` (from `inotify`) without blocking
    /// the UI thread. Returns true when at least one background listing was queued.
    pub fn refresh_dirs_async(&mut self, changed: &[PathBuf]) -> bool {
        if changed.is_empty() {
            return false;
        }
        !self.queue_listings(&|p| changed.iter().any(|dir| dir == p)).is_empty()
    }

    /// Synchronous test helper that re-reads and settles only the listed folders affected by `changed`.
    #[cfg(test)]
    pub fn refresh_dirs(&mut self, changed: &[PathBuf]) -> bool {
        if changed.is_empty() {
            return false;
        }
        self.refresh_listings(&|p| changed.iter().any(|dir| dir == p))
    }

    fn queue_listings(&mut self, affected: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        for (dir, listing) in &self.lists {
            if affected(dir) || listing.stamps.iter().any(|(p, _)| affected(p)) {
                dirs.push(dir.clone());
            }
        }
        // A folder notified changed by the watcher or a create stays stale until a healthy read settles.
        dirs.into_iter()
            .filter(|d| {
                self.stale.insert(d.clone());
                let ok = self.read(d, None, None, true);
                if ok {
                    self.dirty.remove(d.as_path())
                } else {
                    self.dirty.insert(d.clone())
                };
                ok
            })
            .collect()
    }

    fn refresh_listings(&mut self, affected: &dyn Fn(&Path) -> bool) -> bool {
        let asked = self.queue_listings(affected);
        let want = self.want.is_some();
        self.settle(asked, want)
    }

    pub fn refresh_created(&mut self, path: &Path) {
        let parent = path.parent().unwrap_or(path);
        self.refresh_listings(&|dir| parent.starts_with(dir));
        // A search under this root can reach either spelling through a directory link.
        self.scan(None);
    }

    /// True when `path`'s parent directory is listed and connected to `self.root` through currently open, listed
    /// displayed folder rows (handling compacted chains like `a/b` without requiring interior segment `a` in `open`).
    #[inline(never)]
    fn displayed_chain_open(&self, path: &Path) -> bool {
        if !path.starts_with(&self.root) {
            return false;
        }
        let Some(mut cur) = path.parent() else { return false };
        if !self.lists.contains_key(cur) {
            return false;
        }
        while cur != self.root {
            if !self.open.contains(cur) || !self.lists.contains_key(cur) {
                return false;
            }
            let Some((owner, _, _)) = self.owner_dir_row(cur) else {
                return false;
            };
            cur = owner;
        }
        true
    }

    /// Selects an already-visible regular file matching `keys` after synchronous stamp and leaf checks confirm nothing
    /// changed, avoiding `read_dir()` and row rebuilds on unchanged opens while falling back to full `reveal` on change.
    /// Keeps `leaf_pin` alive across verification so immediate inode reuse cannot spoof a same-tick check when `fid == 0`.
    #[inline(never)]
    pub fn reveal_opened(&mut self, path: &Path, keys: Option<(Key, Key)>, mut leaf_pin: Option<fs::File>) {
        let ready = self.pick.is_none()
            && self.search.is_none()
            && self.want.is_none()
            && self.pend.is_none()
            && self.dirty.is_empty()
            && self.stale.is_empty()
            && !self.busy()
            && self.failed == 0;
        let hit =
            ready.then_some(keys).flatten().filter(|_| self.displayed_chain_open(path)).and_then(|(parent, key)| {
                let i = self.rows.exact_index(path)?;
                let r = &self.rows[i];
                (!r.dir && r.ident() == Some(Ident { parent, key, target: None })).then_some((i, parent, key))
            });
        let Some((i, parent, key)) = hit else { return self.reveal(path) };
        self.root_selected = false;
        self.sel = i;
        let parent_dir = path.parent();
        let leaf = path.file_name();
        let watch = self.stamp_watch();
        let mut asked = Vec::with_capacity(watch.len());
        for (d, s) in watch {
            let verify = (Some(d.as_path()) == parent_dir)
                .then(|| leaf.map(|n| (n.to_os_string(), parent, key, leaf_pin.take())))
                .flatten();
            if self.read(&d, Some(s), verify, false) || self.reading.contains_key(d.as_path()) {
                asked.push(d);
            } else {
                self.dirty.insert(d.clone());
                self.stale.insert(d);
            }
        }
        let timed_out = asked.clone();
        let changed = self.settle(asked, false);
        for d in timed_out {
            if self.reading.contains_key(d.as_path()) {
                self.stale.insert(d);
            }
        }
        if self.layout_pending {
            // A reply arrived at the deadline and deferred layout: preserve reveal intent without reading stale rows
            // or re-entering `reveal()` past deadline; `poll()` will lay out and select `path`.
            self.open_ancestors(path);
            self.want = Some(path.to_path_buf());
            return;
        }
        if changed {
            if !self.busy() && self.dirty.is_empty() && self.stale.is_empty() {
                return self.reveal(path);
            }
            self.open_ancestors(path);
            self.select_revealed(path);
        } else if self.busy() || !self.dirty.is_empty() || !self.stale.is_empty() {
            // Verification did not complete within the synchronous budget (timed out, dropped, or incomplete):
            // preserve reveal intent so a late compact split or refresh selects `path` instead of drifting.
            self.open_ancestors(path);
            self.want = Some(path.to_path_buf());
        }
    }

    fn select_revealed(&mut self, path: &Path) {
        self.root_selected = false;
        if !self.layout_pending
            && let Some(i) = row_of(&self.rows, path)
        {
            self.sel = i;
            self.want = self.has_pending_ancestor(path).then(|| path.to_path_buf());
        } else {
            self.want = Some(path.to_path_buf());
        }
    }

    /// Selects `path` and opens its ancestors. A filter that already shows it stays active.
    pub fn reveal(&mut self, path: &Path) {
        self.root_selected = false;
        if !path.starts_with(&self.root) {
            return;
        }
        if !self.filter.is_empty() {
            self.want = None;
            if let Some(i) = row_of(&self.rows, path) {
                self.open_ancestors(path);
                return self.sel = i;
            }
            self.clear_filter();
            self.root_selected = false;
        }
        self.open_ancestors(path);
        self.build();
        self.select_revealed(path);
    }

    /// After a rename: open folders at or under `old` move to `new`.
    pub fn moved(&mut self, old: &Path, new: &Path) {
        let open = std::mem::take(&mut self.open);
        self.open = open.into_iter().map(|p| moved(&p, old, new).unwrap_or(p)).collect();
        if let Some(path) = self.search.as_mut().and_then(|s| s.selected.as_mut())
            && let Some(at) = moved(path, old, new)
        {
            *path = at;
        }
        self.changed_path(old);
    }

    pub fn changed_path(&mut self, path: &Path) {
        if !self.filter.is_empty() {
            let keep = self.selected().map(|r| r.path());
            if let Rows::Filtered(view) = &mut self.rows {
                view.omit(path);
            }
            self.sel = keep.as_deref().and_then(|p| row_of(&self.rows, p)).unwrap_or(0);
        }
        for anc in path.ancestors().skip(1).take_while(|a| a.starts_with(&self.root)) {
            if self.lists.contains_key(anc) {
                self.stale.insert(anc.to_path_buf());
            }
        }
        self.build();
    }

    #[cfg(test)]
    pub fn has_want(&self) -> bool {
        self.want.is_some()
    }

    /// Drops a wanted path, so a selection made after a reveal stays when a late listing comes.
    pub fn forget_want(&mut self) {
        self.want = None;
    }

    /// Drops the wanted path only when it is `path`, so a newer reveal stays wanted.
    pub fn forget_want_of(&mut self, path: &Path) {
        if self.want.as_deref() == Some(path) {
            self.want = None;
        }
    }

    /// The row of `path`, or the chain row that holds it.
    pub fn row_index(&self, path: &Path) -> Option<usize> {
        row_of(&self.rows, path)
    }

    /// The selected row. A deleted row of Alt-G gives none, so no file action takes it.
    pub fn selected(&self) -> Option<&Row> {
        self.rows.get(self.sel).filter(|r| !self.root_selected && !self.gone(r))
    }

    /// True for a deleted row of Alt-G.
    pub fn gone(&self, row: &Row) -> bool {
        !row.dir && self.pick.as_ref().is_some_and(|p| !p.2.is_empty() && p.2.contains(row.path().as_path()))
    }

    pub fn picking(&self) -> bool {
        self.pick.is_some()
    }

    /// Alt-G: the filter waits for the rows of `pick_rows`, or it comes back and the folders above the selected path
    /// open. Their reads have no wait and no git run, and the path is selected when its row comes.
    #[cfg(feature = "git")]
    pub fn toggle_pick(&mut self) {
        self.navigation_id = crate::buffer::fresh_id();
        let Some((filter, saved, _)) = self.pick.take() else {
            let sel = self.selected().map(|r| r.path());
            self.root_selected = false;
            self.cancel_scan();
            return (self.pick, self.pend) = (Some((std::mem::take(&mut self.filter), sel, HashSet::new())), None);
        };
        self.root_selected = false;
        self.filter = filter;
        if self.search.is_some() {
            self.want = saved;
            self.rows = Rows::default();
            self.scan(Some(true));
            return self.lay_out_search(None, false);
        }
        let path = self.rows.get(self.sel).map(|r| r.path()).or(saved.clone());
        if let Some(p) = &path {
            let mut cur = p.parent();
            while let Some(a) = cur {
                if a == self.root || !a.starts_with(&self.root) {
                    break;
                }
                let d = a.to_path_buf();
                if !self.lists.contains_key(d.as_path()) {
                    self.quiet.0.insert(d.clone());
                }
                self.open.insert(d);
                cur = a.parent();
            }
        }
        (self.want, self.pend) = (None, path.map(|p| (p, saved)));
        self.lay_out_now();
    }

    /// The rows of Alt-G: each changed path under the root (true when deleted) below its open folders. Folders go first,
    /// then the names in any case, then their bytes. The selection keeps its path and kind.
    #[cfg(feature = "git")]
    #[inline(never)]
    pub fn pick_rows(&mut self, leaves: Vec<(PathBuf, bool)>) {
        let Some(pick) = &mut self.pick else { return };
        pick.2 = leaves.iter().filter(|l| l.1).map(|l| l.0.clone()).collect();
        let (keep, mut rows) = (self.rows.get(self.sel).map(|r| (r.path(), r.dir)), Vec::new());
        let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
        for (path, _) in leaves.iter().filter(|(p, _)| p.starts_with(&self.root) && *p != self.root) {
            let parts: Vec<&Path> = path.ancestors().take_while(|p| *p != self.root).collect();
            for (depth, p) in parts.iter().rev().enumerate() {
                let dir = depth + 1 < parts.len();
                if dir && seen_dirs.contains(*p) {
                    continue;
                }
                let owned = p.to_path_buf();
                if dir {
                    seen_dirs.insert(owned.clone());
                }
                let name = owned.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let mut row = Row::new(owned, name, dir, None);
                (row.depth, row.open) = (depth as u32, dir);
                rows.push(row);
            }
        }
        sort_rows(&mut rows, pick_order);
        rows.dedup_by(|a, b| a.dir == b.dir && a.parent.path == b.parent.path && a.leaf() == b.leaf());
        self.rows = Rows::Normal(rows);
        let at = self.rows.iter().position(|r| keep.as_ref().is_some_and(|k| r.dir == k.1 && r.path_eq(&k.0)));
        self.sel = at.unwrap_or(self.sel.min(self.rows.len().saturating_sub(1)));
        self.top = self.top.min(self.rows.len().saturating_sub(1));
    }

    pub fn open(&mut self, i: usize) {
        let row = &self.rows[i];
        if !row.dir || self.rows.shape(i).1 {
            return;
        }
        self.want = None;
        let path = row.path();
        let is_link = row.is_link();
        if !self.filter.is_empty() {
            self.clear_filter();
            self.open_ancestors(&path);
            self.root_selected = false;
            self.want = Some(path.clone());
        }
        if is_link {
            self.explicit_links.insert(path.clone());
        }
        self.open.insert(path);
        self.show();
    }

    /// Closes a folder. A selection in it moves to the folder.
    pub fn close(&mut self, i: usize) {
        if self.rows.shape(i).1 && self.pick.is_none() && self.search.is_none() {
            self.want = None;
            let closed = self.rows[i].path();
            if self.selected().is_some_and(|r| r.starts_with_path(&closed)) {
                self.sel = i;
            }
            self.open.remove(closed.as_path());
            self.explicit_links.remove(closed.as_path());
            self.show();
        }
    }

    pub fn toggle(&mut self, i: usize) {
        if !self.rows.shape(i).1 {
            self.open(i);
        } else if self.filter.is_empty() {
            self.close(i);
        } else {
            self.right();
        }
    }

    /// Right opens a closed folder, or goes to the first child of an open folder.
    pub fn right(&mut self) {
        self.want = None;
        let Some(row) = self.selected() else { return };
        let (depth, open) = self.rows.shape(self.sel);
        if row.dir && !open {
            self.open(self.sel);
        } else if open && self.sel + 1 < self.rows.len() && self.rows.shape(self.sel + 1).0 > depth {
            self.sel += 1;
        }
    }

    /// Left closes an open folder, or goes to the parent folder.
    pub fn left(&mut self) {
        self.want = None;
        if self.root_selected {
            return;
        }
        if self.sel >= self.rows.len() {
            return self.select_root();
        }
        let (depth, open) = self.rows.shape(self.sel);
        if open && self.pick.is_none() && self.search.is_none() {
            self.close(self.sel);
        } else if depth == 0 && (!open || !self.filter.is_empty()) {
            self.select_root();
        } else if let Some(parent) = (0..self.sel).rev().find(|&j| self.rows.shape(j).0 < depth) {
            self.sel = parent;
        }
    }

    pub fn move_by(&mut self, delta: isize) {
        self.want = None;
        if delta < 0 && (self.root_selected || self.sel == 0 || self.rows.is_empty()) {
            self.select_root();
        } else if let Some(last) = self.rows.len().checked_sub(1) {
            if self.root_selected {
                (self.root_selected, self.sel) = (false, (delta.max(1) as usize - 1).min(last));
            } else {
                self.sel = self.sel.saturating_add_signed(delta).min(last);
            }
        }
    }

    pub fn select_root(&mut self) {
        (self.root_selected, self.sel, self.top) = (true, 0, 0);
        self.forget_want();
    }

    pub fn scroll_into_view(&mut self, height: usize) {
        if height == 0 {
            return;
        }
        if self.sel < self.top {
            self.top = self.sel;
        } else if self.sel >= self.top + height {
            self.top = self.sel + 1 - height;
        }
        self.top = self.top.min(self.rows.len().saturating_sub(height));
    }
}

#[cfg(feature = "git")]
fn pick_order(a: &Row, b: &Row) -> std::cmp::Ordering {
    use std::os::unix::ffi::OsStrExt;
    // The folders that the two rows share cannot decide the order, and a sort reads them millions of times. So the
    // comparison starts after the last `/` in the bytes that the two parent paths share. A part that starts with
    // `.` or `/` reads differently alone, and a row with no name ends at its parent: these start at the root.
    let (pa, pb) = (a.parent.path.as_os_str().as_bytes(), b.parent.path.as_os_str().as_bytes());
    let shared = pa.iter().zip(pb).take_while(|(x, y)| x == y).count();
    let mut cut = pa[..shared].iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1);
    let odd = |p: &[u8]| matches!(p.get(cut), Some(b'.' | b'/'));
    if odd(pa) || odd(pb) || a.file_name().is_none() || b.file_name().is_none() {
        cut = 0;
    }
    let (pa, pb) = (Path::new(OsStr::from_bytes(&pa[cut..])), Path::new(OsStr::from_bytes(&pb[cut..])));
    let mut ac = pa.components().chain(a.file_name().map(Component::Normal)).peekable();
    let mut bc = pb.components().chain(b.file_name().map(Component::Normal)).peekable();
    loop {
        match (ac.next(), bc.next()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(ca), Some(cb)) => {
                let da = ac.peek().is_some() || a.dir;
                let db = bc.peek().is_some() || b.dir;
                if ca == cb && da == db {
                    continue;
                }
                let (sa, sb) = (ca.as_os_str().to_string_lossy(), cb.as_os_str().to_string_lossy());
                let (fa, fb) = (fold(&sa), fold(&sb));
                let ord = (!da)
                    .cmp(&!db)
                    .then_with(|| fa.as_deref().unwrap_or(&sa).cmp(fb.as_deref().unwrap_or(&sb)))
                    .then_with(|| ca.as_os_str().cmp(cb.as_os_str()));
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

#[inline(never)]
fn retain_paths(set: &mut HashSet<PathBuf>, keep: &mut dyn FnMut(&Path) -> bool) {
    set.retain(|p| keep(p));
}

struct Prune<'a> {
    root: &'a Path,
    dead: &'a HashSet<PathBuf>,
    single: Option<&'a Path>,
    killed: HashSet<PathBuf>,
    alive: HashSet<PathBuf>,
}

impl<'a> Prune<'a> {
    fn new(root: &'a Path, dead: &'a HashSet<PathBuf>) -> Self {
        let single = (dead.len() == 1).then(|| dead.iter().next().unwrap().as_path());
        Self { root, dead, single, killed: HashSet::new(), alive: HashSet::new() }
    }

    fn retain_one(root: &Path, dead: &HashSet<PathBuf>, set: &mut HashSet<PathBuf>) {
        let mut prune = Prune::new(root, dead);
        retain_paths(set, &mut |p| prune.keep(p));
    }

    #[inline(never)]
    fn keep(&mut self, p: &Path) -> bool {
        if let Some(one) = self.single {
            #[cfg(test)]
            PURGE_SCANS.with(|c| c.set(c.get() + 1));
            return !p.starts_with(one);
        }
        let mut stop = p;
        let mut is_dead = false;
        loop {
            #[cfg(test)]
            PURGE_SCANS.with(|c| c.set(c.get() + 1));
            if self.dead.contains(stop) || self.killed.contains(stop) {
                is_dead = true;
                break;
            }
            if stop == self.root || self.alive.contains(stop) || !stop.starts_with(self.root) {
                break;
            }
            let Some(par) = stop.parent() else { break };
            stop = par;
        }
        let dest = if is_dead { &mut self.killed } else { &mut self.alive };
        let mut mark = p;
        while mark != stop {
            dest.insert(mark.to_path_buf());
            let Some(par) = mark.parent() else { break };
            mark = par;
        }
        !is_dead
    }
}

#[inline(never)]
fn retain_reading(map: &mut HashMap<PathBuf, i32>, keep: &mut dyn FnMut(&Path) -> bool) {
    map.retain(|p, _| keep(p));
}

#[inline(never)]
fn parent_confirms_absent_in(
    root: &Path,
    reading: &HashMap<PathBuf, i32>,
    dirty: &HashSet<PathBuf>,
    lists: &HashMap<PathBuf, Listing>,
    dir: &Path,
) -> bool {
    if dir == root {
        return false;
    }
    let mut cur = dir.parent();
    while let Some(anc) = cur {
        if !anc.starts_with(root) {
            break;
        }
        if reading.contains_key(anc) || dirty.contains(anc) {
            return false;
        }
        if let Some(l) = lists.get(anc)
            && !l.failed
            && !l.capped
        {
            return !l.covers_dir(anc, dir);
        }
        cur = anc.parent();
    }
    false
}

#[inline(never)]
fn saved_key(rows: &mut [Row], path: &Path, was: Key, now: Key) {
    for row in rows {
        if row.path_eq(path)
            && let Some(mut id) = row.ident()
            && id.key == was
        {
            id.key = now;
            row.edit().set_ident(Some(id));
        }
    }
}

/// The row of `path`, or the chain row that holds it (`src/bin` for `src`).
fn row_of(rows: &Rows, path: &Path) -> Option<usize> {
    let holds = |r: &Row| r.dir && r.starts_with_path(path);
    rows.exact_index(path).or_else(|| rows.iter().position(holds))
}

/// `path` after a rename of `old` to `new`, if `path` is `old` or in it.
pub fn moved(path: &Path, old: &Path, new: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(old).ok()?;
    Some(if rest.as_os_str().is_empty() { new.to_path_buf() } else { new.join(rest) })
}

#[cfg(test)]
mod dirty_retry_tests {
    use super::*;

    #[test]
    fn filter_cap_counts_entries_breadth_first_and_discards_stale_generations() {
        let root = temp("filter-cap");
        fs::create_dir_all(root.join("sub/deep")).unwrap();
        fs::write(root.join("top.txt"), "").unwrap();
        fs::write(root.join("sub/child.txt"), "").unwrap();
        fs::write(root.join("sub/deep/too-deep.txt"), "").unwrap();
        let cancel = AtomicBool::new(false);
        let mut batches = Vec::new();
        scan_folders(root.clone(), &cancel, |batch| batches.push(batch), 4);
        let paths: HashSet<_> = batches.iter().flat_map(|batch| batch.rows.iter().map(|r| r.path())).collect();
        assert_eq!(paths, ["sub", "top.txt", "sub/child.txt", "sub/deep"].map(|p| root.join(p)).into());
        let checked: Vec<_> = batches.iter().flat_map(|batch| &batch.checked).collect();
        assert_eq!(checked, [&root, &root.join("sub")]);
        assert_eq!(batches.last().unwrap().finish.as_ref().unwrap().end, ScanEnd::Capped);

        let mut tree = Tree::new(root.clone());
        tree.select_root();
        tree.set_filter("*".into());
        tree.search.as_mut().unwrap().cancel();
        let stale = tree.scan_gen;
        tree.scan_gen = stale.wrapping_add(1);
        post(&tree.scans.0, TreeUpdate::Search(stale, SearchUpdate::scan(Vec::new(), Some(ScanEnd::Complete.into()))));
        for batch in batches {
            post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::Scan(batch)));
        }
        tree.poll();
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_status(), (false, true));
        assert_eq!(tree.rows.iter().map(|r| r.path()).collect::<HashSet<_>>(), paths);
        tree.set_filter(String::new());
        assert!(tree.root_selected && tree.filter_scope().is_none());
        cancel.store(true, Ordering::Relaxed);
        scan_folders(root.clone(), &cancel, |_| panic!("a cancelled scan sent a result"), 4);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capped_empty_scan_explains_the_limit_above_a_full_query() {
        let root = temp("filter-cap-label");
        fs::create_dir_all(root.join("nested")).unwrap();
        let name = "needle-that-is-beyond-this-scan.txt";
        fs::write(root.join("nested").join(name), "").unwrap();
        let mut app = crate::app::App::new(root.clone());
        app.tree.select_root();
        app.tree.set_filter(format!("nested/{name}"));
        app.tree.cancel_scan();
        let generation = app.tree.scan_gen;
        scan_folders(
            root.clone(),
            &AtomicBool::new(false),
            |batch| post(&app.tree.scans.0, TreeUpdate::Search(generation, SearchUpdate::Scan(batch))),
            1,
        );
        app.poll(&|| false);
        crate::tests::wait_filter(&mut app.tree);
        assert_eq!(app.tree.filter_end(), ScanEnd::Capped);
        assert!(app.tree.rows.is_empty());
        let mut term = crate::term::Terminal::new(crate::term::TestBackend::new(60, 5)).unwrap();
        term.draw(|frame| crate::ui::draw(frame, &mut app)).unwrap();
        let buffer = term.backend().buffer();
        let text: String = (0..app.tree_w()).map(|x| buffer[(x, 1)].symbol()).collect();
        assert!(text.starts_with("search limit reached"), "{text:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cap_keeps_the_only_cached_match_past_the_boundary() {
        let root = temp("cached-cap");
        fs::create_dir_all(&root).unwrap();
        for name in ["first.txt", "second.txt"] {
            fs::write(root.join(name), "").unwrap();
        }
        let mut batches = Vec::new();
        scan_folders(root.clone(), &AtomicBool::new(false), |batch| batches.push(batch), 1);
        let mut tree = Tree::new(root.clone());
        let wanted = tree.lists[&root]
            .rows
            .iter()
            .find(|r| !batches.iter().flat_map(|batch| &batch.rows).any(|got| got.path() == r.path()))
            .unwrap()
            .clone();
        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        tree.select_root();
        tree.set_filter(wanted.name.clone());
        crate::tests::wait_at(&gate);
        assert_eq!(tree.selected().unwrap().path(), wanted.path());
        for batch in batches {
            post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::Scan(batch)));
        }
        tree.poll();
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_end(), ScanEnd::Capped);
        assert_eq!(tree.rows.len(), 1);
        assert_eq!(tree.selected().unwrap().ident(), wanted.ident());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cap_keeps_unvisited_branches_and_drops_stale_completed_rows() {
        let root = temp("cached-cap-branches");
        fs::create_dir(&root).unwrap();
        for name in ["one", "two", "three"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        let dirs: Vec<_> = fs::read_dir(&root).unwrap().map(|r| r.unwrap().path()).collect();
        let old = dirs[0].join("needle.txt");
        let wanted = dirs[2].join("needle.txt");
        fs::write(&old, "").unwrap();
        fs::write(&wanted, "").unwrap();
        for name in ["first.txt", "second.txt"] {
            fs::write(dirs[1].join(name), "").unwrap();
        }
        let mut tree = Tree::new(root.clone());
        for dir in [&dirs[0], &dirs[2]] {
            tree.open(tree.row_index(dir).unwrap());
        }
        fs::remove_file(&old).unwrap();
        let [first, refresh] = std::array::from_fn(|_| {
            let mut batches = Vec::new();
            scan_folders(root.clone(), &AtomicBool::new(false), |batch| batches.push(batch), 4);
            batches
        });
        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        tree.select_root();
        tree.set_filter("needle".into());
        crate::tests::wait_at(&gate);
        assert!(tree.row_index(&old).is_some() && tree.row_index(&wanted).is_some());
        for batch in first {
            post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::Scan(batch)));
        }
        tree.poll();
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_end(), ScanEnd::Capped);
        assert_eq!(tree.rows.len(), 2);
        assert_eq!(tree.selected().unwrap().path(), wanted);
        assert!(tree.row_index(&old).is_none());

        // A capped automatic replacement holds the selected branch while its cache is verified.
        let gate_cap = root.join(".frn-cap");
        crate::tests::hold(&gate_cap);
        let hold_cap = crate::tests::Unhold(gate_cap.clone());
        tree.search.as_mut().unwrap().dirty = true;
        tree.poll();
        let generation = tree.scan_gen;
        for batch in refresh {
            post(&tree.scans.0, TreeUpdate::Search(generation, SearchUpdate::Scan(batch)));
        }
        tree.poll();
        crate::tests::wait_at(&gate_cap);
        assert_eq!(tree.selected().unwrap().path(), wanted);
        drop(hold_cap);
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_status(), (false, true));
        assert_eq!(tree.selected().unwrap().path(), wanted);
        assert_eq!(tree.scan_gen, generation);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capped_candidates_are_verified_under_the_winning_alias() {
        let root = temp("capped-alias");
        let target = temp("capped-alias-target");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&target).unwrap();
        let alias = root.join("portal");
        std::os::unix::fs::symlink(&target, &alias).unwrap();
        for name in ["deleted.txt", "replaced.txt", "unchanged.txt", "outside-query.md"] {
            fs::write(target.join(name), name).unwrap();
        }
        let mut tree = Tree::new(root.clone());
        tree.open(tree.row_index(&alias).unwrap());
        let warm = tree.lists[&alias].rows.clone();
        let mut batches = Vec::new();
        scan_folders(root.clone(), &AtomicBool::new(false), |batch| batches.push(batch), 1);
        let limit = batches.last().unwrap().finish.as_ref().unwrap().limit.as_ref().unwrap();
        assert_eq!(limit.dir, alias);
        assert_eq!(Some(limit.key), tree.lists[&alias].key);
        fs::remove_file(target.join("deleted.txt")).unwrap();
        fs::rename(target.join("replaced.txt"), target.join("original")).unwrap();
        fs::write(target.join("replaced.txt"), "different item").unwrap();

        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        let gate_cap = root.join(".frn-cap");
        crate::tests::hold(&gate_cap);
        let hold_cap = crate::tests::Unhold(gate_cap.clone());
        tree.select_root();
        tree.set_filter("portal/*.txt".into());
        crate::tests::wait_at(&gate);
        for batch in batches {
            post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::Scan(batch)));
        }
        tree.poll();
        crate::tests::wait_at(&gate_cap);
        assert_eq!(tree.filter_status(), (true, true));
        assert!(tree.row_index(&alias.join("deleted.txt")).is_some());
        tree.move_by(isize::MAX);
        let want = alias.join("unchanged.txt");
        assert_eq!(tree.selected().unwrap().path(), want);
        drop(hold_cap);
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_end(), ScanEnd::Capped);
        assert_eq!(tree.rows.iter().map(|r| r.path()).collect::<Vec<_>>(), [alias.clone(), want.clone()]);
        assert_eq!(tree.selected().unwrap().path(), want);
        assert_eq!(tree.selected().unwrap().ident(), warm.iter().find(|r| r.path() == want).unwrap().ident());
        let generation = tree.scan_gen;
        for query in ["deleted.txt", "deleted.txt*", "replaced.txt"] {
            tree.set_filter(query.into());
            assert!(tree.rows.is_empty(), "{query}");
            assert_eq!(tree.filter_status(), (false, true));
        }
        let other = alias.join("outside-query.md");
        for query in ["*", "**", "*"] {
            tree.set_filter(query.into());
            assert_eq!(
                tree.rows.iter().map(|r| r.path()).collect::<Vec<_>>(),
                [alias.clone(), other.clone(), want.clone()]
            );
            assert_eq!(tree.filter_status(), (false, true));
        }
        assert_eq!(tree.scan_gen, generation);
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(target).unwrap();
    }

    #[test]
    fn cap_before_first_compact_child_keeps_the_verified_range() {
        let root = temp("capped-compact");
        let child = root.join("A/B");
        fs::create_dir_all(&child).unwrap();
        let mut tree = Tree::new(root.clone());
        let mut batches = Vec::new();
        scan_folders(root.clone(), &AtomicBool::new(false), |batch| batches.push(batch), 1);
        let limit = Arc::clone(batches.last().unwrap().finish.as_ref().unwrap().limit.as_ref().unwrap());
        let top: Vec<_> = batches.iter().flat_map(|batch| batch.rows.iter().cloned()).collect();
        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        tree.select_root();
        tree.set_filter("B".into());
        crate::tests::wait_at(&gate);
        assert_eq!(tree.selected().unwrap().path(), child);
        for batch in batches {
            post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::Scan(batch)));
        }
        tree.poll();
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_end(), ScanEnd::Capped);
        assert_eq!(tree.selected().unwrap().path(), child);
        let search = tree.search.as_ref().unwrap();
        assert!(search.cap.is_none());
        assert_eq!(search.lists[&root.join("A")].rows[0].path(), child);

        let renamed = root.join("A/C");
        fs::rename(&child, &renamed).unwrap();
        let refreshed = list(&root);
        assert_eq!(refreshed.rows[0].path(), renamed);
        tree.reading.insert(root.clone(), 1);
        assert!(tree.take(TreeUpdate::Read((root.clone(), 1, ReadOutcome::Listed(Box::new(refreshed))))));
        tree.poll();
        let generation = tree.scan_gen;
        tree.set_filter("C".into());
        let batch = ScanBatch {
            rows: top,
            checked: vec![root.clone()],
            finish: Some(ScanFinish { end: ScanEnd::Capped, limit: Some(limit) }),
        };
        post(&tree.scans.0, TreeUpdate::Search(generation, SearchUpdate::Scan(batch)));
        tree.poll();
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_status(), (false, true));
        assert_eq!(tree.selected().map(|r| r.path()), Some(renamed));
        assert!(tree.row_index(&child).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn filter_edits_keep_observed_boundary_rows_and_selection() {
        let root = temp("cap-live");
        fs::create_dir(&root).unwrap();
        let cached = root.join("11234");
        let live = root.join("41234");
        fs::write(&cached, "").unwrap();
        let mut tree = Tree::new(root.clone());
        assert!(tree.row_index(&cached).is_some());
        fs::write(&live, "").unwrap();
        let listing = list(&root);
        let row = listing.rows.iter().find(|r| r.path() == live).unwrap().clone();

        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        let gate_cap = root.join(".frn-cap");
        crate::tests::hold(&gate_cap);
        let hold_cap = crate::tests::Unhold(gate_cap.clone());
        tree.select_root();
        tree.set_filter("1234".into());
        crate::tests::wait_at(&gate);
        let generation = tree.scan_gen;
        post(&tree.scans.0, TreeUpdate::Search(generation, SearchUpdate::scan(vec![row], None)));
        tree.poll();

        let limit = ScanLimit { dir: root.clone(), key: listing.key.unwrap(), owners: HashMap::new() };
        let done = ScanFinish { end: ScanEnd::Capped, limit: Some(Arc::new(limit)) };
        post(&tree.scans.0, TreeUpdate::Search(generation, SearchUpdate::scan(Vec::new(), Some(done))));
        tree.poll();
        crate::tests::wait_at(&gate_cap);
        tree.move_by(isize::MAX);
        assert_eq!(tree.selected().unwrap().path(), live);
        tree.set_filter("1234*".into());
        assert_eq!(tree.selected().unwrap().path(), live);
        assert_eq!(tree.scan_gen, generation);
        drop(hold_cap);
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.rows.iter().map(|r| r.path()).collect::<Vec<_>>(), [cached.clone(), live.clone()]);
        assert_eq!(tree.selected().unwrap().path(), live);
        assert_eq!(tree.filter_status(), (false, true));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn live_batches_keep_the_selected_warm_match_until_it_is_verified() {
        let root = temp("cap-held-warm");
        fs::create_dir(&root).unwrap();
        let wanted = root.join("60099");
        let live = root.join("16009");
        fs::write(&wanted, "warm").unwrap();
        let mut tree = Tree::new(root.clone());
        fs::write(&live, "live").unwrap();
        let listing = list(&root);
        let row = listing.rows.iter().find(|r| r.path() == live).unwrap().clone();
        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        let gate_cap = root.join(".frn-cap");
        crate::tests::hold(&gate_cap);
        let hold_cap = crate::tests::Unhold(gate_cap.clone());
        tree.select_root();
        tree.set_filter("6009".into());
        crate::tests::wait_at(&gate);
        assert_eq!(tree.selected().unwrap().path(), wanted);

        let generation = tree.scan_gen;
        post(&tree.scans.0, TreeUpdate::Search(generation, SearchUpdate::scan(vec![row], None)));
        tree.poll();
        assert_eq!(tree.rows[0].path(), live);
        assert_eq!(tree.selected().unwrap().path(), wanted);

        let limit = ScanLimit { dir: root.clone(), key: listing.key.unwrap(), owners: HashMap::new() };
        let done = ScanFinish { end: ScanEnd::Capped, limit: Some(Arc::new(limit)) };
        post(&tree.scans.0, TreeUpdate::Search(generation, SearchUpdate::scan(Vec::new(), Some(done))));
        tree.poll();
        crate::tests::wait_at(&gate_cap);
        assert_eq!(tree.selected().unwrap().path(), wanted);
        tree.set_filter("60099".into());
        assert_eq!(tree.rows.len(), 1);
        assert_eq!(tree.selected().unwrap().path(), wanted);

        drop(hold_cap);
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_status(), (false, true));
        assert_eq!(tree.selected().unwrap().path(), wanted);

        // A later observed copy of the selected path replaces its held identity without adding a duplicate.
        fs::rename(&wanted, root.join("old")).unwrap();
        fs::write(&wanted, "new").unwrap();
        let fresh = list(&root).rows.iter().find(|r| r.path() == wanted).unwrap().clone();
        let observed = fresh.ident();
        tree.scan(None);
        let generation = tree.scan_gen;
        post(&tree.scans.0, TreeUpdate::Search(generation, SearchUpdate::scan(vec![fresh], None)));
        tree.poll();
        assert_eq!(tree.rows.len(), 1);
        assert_eq!(tree.selected().unwrap().path(), wanted);
        assert_eq!(tree.selected().unwrap().ident(), observed);
        tree.cancel_scan();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn live_batches_merge_with_unselected_cached_matches() {
        let root = temp("cap-merge-warm");
        fs::create_dir(&root).unwrap();
        let observed = root.join("16009");
        let cached = root.join("60099");
        let rejected = root.join("76009");
        for path in [&observed, &cached, &rejected] {
            fs::write(path, "").unwrap();
        }
        let mut tree = Tree::new(root.clone());
        let original = tree.lists[&root].rows.iter().find(|r| r.path() == observed).unwrap().ident();
        fs::remove_file(&rejected).unwrap();
        fs::rename(&observed, root.join("old")).unwrap();
        fs::create_dir(&observed).unwrap();
        let live = list(&root);
        let row = live.rows.iter().find(|r| r.path() == observed).unwrap().clone();
        assert_ne!(row.ident(), original);

        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        let gate_cap = root.join(".frn-cap");
        crate::tests::hold(&gate_cap);
        let hold_cap = crate::tests::Unhold(gate_cap.clone());
        tree.select_root();
        tree.set_filter("6009".into());
        crate::tests::wait_at(&gate);
        assert_eq!(tree.selected().unwrap().path(), observed);
        let generation = tree.scan_gen;
        post(&tree.scans.0, TreeUpdate::Search(generation, SearchUpdate::scan(vec![row.clone()], None)));
        tree.poll();
        assert_eq!(
            tree.rows.iter().map(|r| r.path()).collect::<Vec<_>>(),
            [observed.clone(), cached.clone(), rejected.clone()]
        );
        assert_eq!(tree.selected().unwrap().ident(), row.ident());
        assert!(tree.selected().unwrap().dir);
        tree.set_filter("60099".into());
        assert_eq!(tree.selected().unwrap().path(), cached);

        let limit = ScanLimit { dir: root.clone(), key: live.key.unwrap(), owners: HashMap::new() };
        let done = ScanFinish { end: ScanEnd::Capped, limit: Some(Arc::new(limit)) };
        post(&tree.scans.0, TreeUpdate::Search(generation, SearchUpdate::scan(Vec::new(), Some(done))));
        tree.poll();
        crate::tests::wait_at(&gate_cap);
        assert_eq!(tree.selected().unwrap().path(), cached);
        tree.set_filter("6009".into());
        assert_eq!(
            tree.rows.iter().map(|r| r.path()).collect::<Vec<_>>(),
            [observed.clone(), cached.clone(), rejected.clone()]
        );
        assert_eq!(tree.selected().unwrap().path(), cached);
        drop(hold_cap);
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_status(), (false, true));
        assert_eq!(tree.selected().unwrap().path(), cached);
        assert_eq!(tree.rows.iter().map(|r| r.path()).collect::<Vec<_>>(), [observed.clone(), cached.clone()]);

        // An automatic replacement must keep the other old matches through its first batch.
        tree.move_by(isize::MIN);
        assert_eq!(tree.selected().unwrap().path(), observed);
        fs::rename(&observed, root.join("retired")).unwrap();
        fs::create_dir(&observed).unwrap();
        let new = list(&root).rows.iter().find(|r| r.path() == observed).unwrap().clone();
        assert_ne!(row.ident(), new.ident());
        let observed_ident = new.ident();
        tree.search.as_mut().unwrap().dirty = true;
        tree.poll();
        let replacement = tree.scan_gen;
        assert_ne!(replacement, generation);
        let search = tree.search.as_mut().unwrap();
        search.retry = None;
        search.cancel.get_or_insert_with(|| Arc::new(AtomicBool::new(false)));
        post(&tree.scans.0, TreeUpdate::Search(replacement, SearchUpdate::scan(vec![new], None)));
        tree.poll();
        assert_eq!(tree.rows.iter().map(|r| r.path()).collect::<Vec<_>>(), [observed.clone(), cached.clone()]);
        assert_eq!(tree.selected().unwrap().ident(), observed_ident);
        tree.set_filter("60099".into());
        assert_eq!(tree.selected().unwrap().path(), cached);
        fs::remove_file(&cached).unwrap();
        let batch = ScanBatch { rows: Vec::new(), checked: vec![root.clone()], finish: None };
        post(&tree.scans.0, TreeUpdate::Search(replacement, SearchUpdate::Scan(batch)));
        tree.poll();
        assert!(tree.rows.is_empty());
        assert!(tree.scanning());
        tree.cancel_scan();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn merge_coalesces_consecutive_observed_matches() {
        let rows: Vec<_> = ["000", "001", "002", "003", "004"]
            .map(|name| Row::new(PathBuf::from(name), name.into(), false, None))
            .into();
        let mut runs = Vec::new();
        merge_ranges(&rows, &rows[1..4], &mut |cached, range| runs.push((cached, range)));
        assert_eq!(runs, [(true, 0..1), (false, 0..3), (true, 4..5)]);
    }

    #[test]
    fn retargeted_scope_uses_the_refreshed_directory() {
        let root = temp("cap-retargeted-scope");
        let outside = temp("cap-retargeted-scope-target");
        let old = outside.join("old");
        let new = outside.join("new");
        fs::create_dir(&root).unwrap();
        fs::create_dir_all(&old).unwrap();
        fs::create_dir(&new).unwrap();
        fs::write(old.join("before65099"), "").unwrap();
        fs::write(new.join("65099"), "").unwrap();
        let scope = root.join("61");
        let wanted = scope.join("65099");
        std::os::unix::fs::symlink(&old, &scope).unwrap();
        let mut tree = Tree::new(root.clone());
        tree.sel = tree.row_index(&scope).unwrap();
        tree.open(tree.sel);
        let old_key = tree.folder_key(&scope).unwrap();
        tree.set_filter("65099".into());
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_scope(), Some(scope.as_path()));
        assert_eq!(tree.selected().unwrap().path(), scope.join("before65099"));

        fs::remove_file(&scope).unwrap();
        std::os::unix::fs::symlink(&new, &scope).unwrap();
        let fresh = list(&scope);
        let new_key = fresh.key.unwrap();
        assert_ne!(old_key, new_key);
        tree.reading.insert(scope.clone(), 1);
        assert!(tree.take(TreeUpdate::Read((scope.clone(), 1, ReadOutcome::Listed(Box::new(fresh))))));
        let mut batches = Vec::new();
        scan_folders(scope.clone(), &AtomicBool::new(false), |batch| batches.push(batch), 0);
        let limit = batches.last().unwrap().finish.as_ref().unwrap().limit.as_ref().unwrap();
        assert_eq!(limit.key, new_key);
        let gate = scope.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate);
        let gate_cap = scope.join(".frn-cap");
        crate::tests::hold(&gate_cap);
        let hold_cap = crate::tests::Unhold(gate_cap.clone());
        tree.poll();
        for batch in batches {
            post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::Scan(batch)));
        }
        tree.poll();
        crate::tests::wait_at(&gate_cap);
        assert_eq!(tree.rows.len(), 1);
        assert_eq!(tree.selected().unwrap().path(), wanted);
        drop(hold_cap);
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_status(), (false, true));
        assert_eq!(tree.listed(&wanted).map(|(parent, _)| parent), Some(new_key));
        tree.set_filter("absent".into());
        assert_eq!(tree.creation_folder(), (scope.clone(), Some(old_key)));
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn capped_refresh_prunes_an_observed_link_that_became_internal() {
        let root = temp("cap-alias-became-internal");
        let outside = temp("cap-alias-became-internal-target");
        let parent = root.join("A");
        let moved = parent.join("moved");
        let alias = root.join("alias");
        let wanted = alias.join("needle");
        fs::create_dir_all(&parent).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("needle"), "").unwrap();
        std::os::unix::fs::symlink(&outside, &alias).unwrap();
        let mut tree = Tree::new(root.clone());
        tree.select_root();
        tree.set_filter("needle".into());
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.selected().unwrap().path(), wanted);
        let old = tree.rows[tree.row_index(&alias).unwrap()].ident().unwrap();

        fs::rename(&outside, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &outside).unwrap();
        let mut batches = Vec::new();
        scan_folders(root.clone(), &AtomicBool::new(false), |batch| batches.push(batch), 2);
        let limit = batches.last().unwrap().finish.as_ref().unwrap().limit.as_ref().unwrap();
        assert_eq!(limit.dir, parent);
        let key = old.target.flatten().unwrap();
        assert!(!limit.owners.contains_key(&(key.dev, key.ino)));
        let row = batches.iter().flat_map(|batch| &batch.rows).find(|row| row.path() == alias).unwrap();
        assert_eq!(row.ident(), Some(old));
        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate);
        let gate_cap = root.join(".frn-cap");
        crate::tests::hold(&gate_cap);
        let hold_cap = crate::tests::Unhold(gate_cap.clone());
        tree.search.as_mut().unwrap().dirty = true;
        tree.poll();
        for batch in batches {
            post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::Scan(batch)));
        }
        tree.poll();
        crate::tests::wait_at(&gate_cap);
        assert!(tree.rows.is_empty());
        drop(hold_cap);
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_status(), (false, true));
        assert!(tree.rows.is_empty());
        assert!(wanted.is_file());
        fs::remove_file(outside).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refresh_merges_newer_warm_rows_and_keeps_observed_precedence() {
        let root = temp("cap-newer-warm");
        let outside = temp("cap-newer-warm-outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        let target = outside.join("target");
        fs::write(&target, "").unwrap();
        let flipped = root.join("54099");
        let observed = root.join("61099");
        let added = root.join("65099");
        let vanished = root.join("67099");
        let kept = root.join("70099");
        std::os::unix::fs::symlink(&target, &flipped).unwrap();
        for file in [&observed, &kept] {
            fs::write(file, "").unwrap();
        }
        let mut tree = Tree::new(root.clone());
        tree.select_root();
        tree.set_filter("99".into());
        crate::tests::wait_filter(&mut tree);
        assert!(!tree.rows[tree.row_index(&flipped).unwrap()].dir);
        assert!(tree.row_index(&added).is_none());
        fs::remove_file(&target).unwrap();
        fs::create_dir(&target).unwrap();
        for file in [&added, &vanished] {
            fs::write(file, "").unwrap();
        }
        tree.reading.insert(root.clone(), 1);
        assert!(tree.take(TreeUpdate::Read((root.clone(), 1, ReadOutcome::Listed(Box::new(list(&root)))))));
        assert!(tree.search.as_ref().unwrap().dirty);
        fs::remove_file(&vanished).unwrap();

        // This replacement scan saw a newer version of another row after the normal listing was read.
        fs::rename(&observed, outside.join("old")).unwrap();
        fs::create_dir(&observed).unwrap();
        let fresh = list(&root).children().iter().find(|r| r.path() == observed).unwrap().clone();
        let mut batches = Vec::new();
        scan_folders(root.clone(), &AtomicBool::new(false), |batch| batches.push(batch), 0);
        let cutoff = batches.last_mut().unwrap();
        assert_eq!(cutoff.finish.as_ref().unwrap().end, ScanEnd::Capped);
        cutoff.rows.push(fresh.clone());
        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate);
        let gate_cap = root.join(".frn-cap");
        crate::tests::hold(&gate_cap);
        let hold_cap = crate::tests::Unhold(gate_cap.clone());
        tree.poll();
        let generation = tree.scan_gen;
        for batch in batches {
            post(&tree.scans.0, TreeUpdate::Search(generation, SearchUpdate::Scan(batch)));
        }
        tree.poll();
        crate::tests::wait_at(&gate_cap);
        let check_rows = |tree: &Tree, expected: &[&PathBuf]| {
            let got: Vec<_> = tree.rows.iter().map(|r| r.path()).collect();
            assert_eq!(got.iter().collect::<Vec<_>>(), expected);
            assert!(tree.rows[0].dir);
            assert!(tree.rows[1].dir);
            assert_eq!(tree.rows[1].ident(), fresh.ident());
        };
        check_rows(&tree, &[&flipped, &observed, &added, &vanished, &kept]);
        drop(hold_cap);
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_status(), (false, true));
        check_rows(&tree, &[&flipped, &observed, &added, &kept]);
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn capped_refresh_keeps_only_the_current_bfs_alias() {
        let root = temp("cap-replaced-owner");
        let outside = temp("cap-replaced-owner-target");
        fs::create_dir_all(root.join("A")).unwrap();
        fs::create_dir(&outside).unwrap();
        for name in ["needle-one", "needle-two", "needle-three", "needle-four"] {
            fs::write(outside.join(name), "").unwrap();
        }
        let name = fs::read_dir(&outside).unwrap().next().unwrap().unwrap().file_name();
        let old = root.join("A/old");
        let winner = root.join("winner");
        let wanted = winner.join(&name);
        std::os::unix::fs::symlink(&outside, &old).unwrap();
        let mut tree = Tree::new(root.clone());
        tree.select_root();
        tree.set_filter(name.to_str().unwrap().into());
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.selected().unwrap().path(), old.join(&name));

        std::os::unix::fs::symlink(&outside, &winner).unwrap();
        let mut batches = Vec::new();
        scan_folders(root.clone(), &AtomicBool::new(false), |batch| batches.push(batch), 4);
        let limit = batches.last().unwrap().finish.as_ref().unwrap().limit.as_ref().unwrap();
        assert_eq!(limit.dir, winner);
        assert!(batches.iter().flat_map(|batch| &batch.rows).any(|row| row.path() == wanted));

        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate);
        let gate_cap = root.join(".frn-cap");
        crate::tests::hold(&gate_cap);
        let hold_cap = crate::tests::Unhold(gate_cap.clone());
        tree.search.as_mut().unwrap().dirty = true;
        tree.poll();
        let generation = tree.scan_gen;
        for batch in batches {
            post(&tree.scans.0, TreeUpdate::Search(generation, SearchUpdate::Scan(batch)));
        }
        tree.poll();
        crate::tests::wait_at(&gate_cap);
        assert_eq!(
            tree.rows.iter().filter(|r| !r.dir).map(|r| r.path()).collect::<Vec<_>>(),
            std::slice::from_ref(&wanted)
        );
        assert_eq!(tree.selected().unwrap().path(), wanted);
        drop(hold_cap);
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_status(), (false, true));
        assert_eq!(
            tree.rows.iter().filter(|r| !r.dir).map(|r| r.path()).collect::<Vec<_>>(),
            std::slice::from_ref(&wanted)
        );
        assert!(!tree.search.as_ref().unwrap().lists.contains_key(&old));
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn cap_excludes_an_opened_cache_under_an_observed_internal_alias() {
        let root = temp("cap-cached-replacement");
        let branch = root.join("A");
        let moved = root.join("moved");
        let wanted = branch.join("needle");
        fs::create_dir_all(&branch).unwrap();
        fs::write(&wanted, "").unwrap();
        let mut tree = Tree::new(root.clone());
        tree.open(tree.row_index(&branch).unwrap());
        assert_eq!(tree.lists[&branch].rows[0].path(), wanted);
        fs::rename(&branch, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &branch).unwrap();
        let fd = scan_root(&root).unwrap();
        let child = fs::read_dir(&root).unwrap().flatten().find(|e| e.path() == branch).unwrap();
        let key = key_of(&fd).unwrap();
        let root_meta = Arc::new(DirMeta { path: root.clone(), key: Some(key) });
        let (replacement, physical) = entry(&root_meta, child, &fd, &mut true, true).unwrap();
        assert_eq!(physical.as_deref(), Some(moved.as_path()));

        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        let gate_cap = root.join(".frn-cap");
        crate::tests::hold(&gate_cap);
        let hold_cap = crate::tests::Unhold(gate_cap.clone());
        tree.select_root();
        tree.set_filter("needle".into());
        crate::tests::wait_at(&gate);
        assert_eq!(tree.selected().unwrap().path(), wanted);
        let limit = ScanLimit { dir: root.clone(), key, owners: HashMap::new() };
        let done = ScanFinish { end: ScanEnd::Capped, limit: Some(Arc::new(limit)) };
        post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::scan(vec![replacement], Some(done))));
        tree.poll();
        crate::tests::wait_at(&gate_cap);
        assert!(tree.rows.is_empty());
        drop(hold_cap);
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_status(), (false, true));
        assert!(tree.rows.is_empty());
        assert!(wanted.is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capped_refresh_verifies_selected_branch_from_a_closed_folder() {
        capped_refresh_with_replaced_ancestor(false);
    }

    #[test]
    fn observed_replacement_invalidates_its_held_branch() {
        capped_refresh_with_replaced_ancestor(true);
    }

    fn capped_refresh_with_replaced_ancestor(observed: bool) {
        let root = temp("cap-held-closed");
        let scope = root.join("scope");
        fs::create_dir_all(&scope).unwrap();
        for name in ["one", "two"] {
            fs::create_dir(scope.join(name)).unwrap();
        }
        let dirs: Vec<_> = fs::read_dir(&scope).unwrap().map(|r| r.unwrap().path()).collect();
        let branch = dirs[1].join("deeper");
        let wanted = branch.join("needle.txt");
        fs::create_dir(&branch).unwrap();
        fs::write(&wanted, "selected").unwrap();
        fs::write(dirs[1].join("sibling"), "").unwrap();
        for name in ["first", "second"] {
            fs::write(dirs[0].join(name), "").unwrap();
        }
        let mut tree = Tree::new(scope.clone());
        tree.select_root();
        tree.set_filter("needle".into());
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.selected().unwrap().path(), wanted);
        assert!(!tree.lists.contains_key(&dirs[1]));
        assert!(!tree.lists.contains_key(&branch));
        let [first, second] = std::array::from_fn(|_| {
            let mut batches = Vec::new();
            scan_folders(scope.clone(), &AtomicBool::new(false), |batch| batches.push(batch), 3);
            batches
        });
        let gate = scope.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        let gate_cap = scope.join(".frn-cap");
        crate::tests::hold(&gate_cap);
        let hold_cap = crate::tests::Unhold(gate_cap.clone());
        let refresh = |tree: &mut Tree, batches: Vec<ScanBatch>| {
            tree.search.as_mut().unwrap().dirty = true;
            tree.poll();
            for batch in batches {
                post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::Scan(batch)));
            }
            tree.poll();
        };
        refresh(&mut tree, first);
        crate::tests::wait_at(&gate_cap);
        assert_eq!(tree.selected().unwrap().path(), wanted);
        drop(hold_cap);
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_status(), (false, true));
        assert_eq!(tree.selected().unwrap().path(), wanted);

        // The old leaf and its parent still resolve, but the held ancestor has changed identity.
        let moved = scope.join("moved");
        fs::rename(&branch, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &branch).unwrap();
        assert!(wanted.is_file());
        if observed {
            let fd = scan_root(&dirs[1]).unwrap();
            let child = fs::read_dir(&dirs[1]).unwrap().flatten().find(|e| e.path() == branch).unwrap();
            let key = key_of(&fd).unwrap();
            let dir_meta = Arc::new(DirMeta { path: dirs[1].clone(), key: Some(key) });
            let (replacement, physical) = entry(&dir_meta, child, &fd, &mut true, true).unwrap();
            assert_eq!(physical.as_deref(), Some(moved.as_path()));
            assert!(replacement.is_link());
            tree.scan(None);
            let search = tree.search.as_mut().unwrap();
            search.retry = None;
            search.cancel.get_or_insert_with(|| Arc::new(AtomicBool::new(false)));
            let top = list(&scope).children().as_ref().clone();
            post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::scan(top, None)));
            tree.poll();
            assert_eq!(tree.selected().unwrap().path(), wanted);
            post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::scan(vec![replacement], None)));
            tree.poll();
            assert!(tree.row_index(&wanted).is_none());
            let checked = [scope.clone(), dirs[0].clone()].into();
            let limit = ScanLimit { dir: dirs[1].clone(), key, owners: HashMap::new() };
            let finish = Some(ScanFinish { end: ScanEnd::Capped, limit: Some(Arc::new(limit)) });
            let batch = ScanBatch { rows: Vec::new(), checked, finish };
            post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::Scan(batch)));
            tree.poll();
        } else {
            refresh(&mut tree, second);
        }
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_status(), (false, true));
        assert!(tree.rows.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cap_rechecks_cached_symlink_target_kind() {
        let root = temp("cap-link-kind");
        let target = root.join("outside");
        let scope = root.join("scope");
        fs::create_dir_all(&scope).unwrap();
        let link = scope.join("needle");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        fs::write(&target, "").unwrap();
        let mut tree = Tree::new(scope.clone());
        let ident = tree.selected().unwrap().ident().unwrap();
        assert!(!tree.selected().unwrap().dir);

        fs::remove_file(&target).unwrap();
        fs::create_dir(&target).unwrap();
        let fresh = list(&scope);
        assert!(fresh.rows[0].dir);
        assert_eq!(fresh.rows[0].ident().unwrap().key, ident.key);
        let mut batches = Vec::new();
        scan_folders(scope.clone(), &AtomicBool::new(false), |batch| batches.push(batch), 0);

        let gate = scope.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        tree.select_root();
        tree.set_filter("needle".into());
        crate::tests::wait_at(&gate);
        assert!(!tree.selected().unwrap().dir);
        for batch in batches {
            post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::Scan(batch)));
        }
        tree.poll();
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.filter_status(), (false, true));
        assert!(tree.rows.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cap_validates_unchanged_procfs_links_and_rejects_kind_flips() {
        let root = temp("cap-procfs-kind");
        let scope = root.join("scope");
        fs::create_dir_all(&scope).unwrap();
        let file = fs::File::open("/dev/null").unwrap();
        let dir = fs::File::open(&root).unwrap();
        let duplicate = |fd: &fs::File| {
            // SAFETY: fcntl accepts the owned descriptor and returns a new one on success.
            let raw = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 500) };
            assert!(raw >= 0);
            // SAFETY: the successful call returned a fresh descriptor.
            unsafe { fs::File::from_raw_fd(raw) }
        };
        let stable_file = duplicate(&file);
        let stable_dir = duplicate(&dir);
        let from_file = duplicate(&file);
        let from_dir = duplicate(&dir);
        let alias = scope.join("portal");
        let proc = PathBuf::from(format!("/proc/{}/fd", std::process::id()));
        std::os::unix::fs::symlink(proc, &alias).unwrap();
        let path = |fd: &fs::File| alias.join(fd.as_raw_fd().to_string());
        let mut tree = Tree::new(scope.clone());
        tree.open(tree.row_index(&alias).unwrap());
        let links = [&stable_file, &stable_dir, &from_file, &from_dir];
        let keys: Vec<_> = links.iter().map(|fd| key_at(libc::AT_FDCWD, &path(fd), false).unwrap().0).collect();
        let warm = tree.lists[&alias].children();
        for (fd, want_dir) in links.into_iter().zip([false, true, false, true]) {
            assert_eq!(warm.iter().find(|r| r.path() == path(fd)).unwrap().dir, want_dir);
        }
        let proc_dir = scan_root(&alias).unwrap();
        assert_eq!(
            scan_open(&proc_dir, Path::new(&stable_file.as_raw_fd().to_string()), &mut 40).unwrap_err(),
            libc::ELOOP
        );
        let parent = key_of(&proc_dir);
        for (fd, want_dir) in [(&stable_file, false), (&stable_dir, true)] {
            let at = path(fd);
            let child = fs::read_dir(&alias).unwrap().flatten().find(|e| e.path() == at).unwrap();
            let alias_meta = Arc::new(DirMeta { path: alias.clone(), key: parent });
            let (row, descent) = entry(&alias_meta, child, &proc_dir, &mut true, true).unwrap();
            assert_eq!(row.dir, want_dir, "observed {}", at.display());
            assert!(descent.is_none());
        }
        // SAFETY: all inputs are live and each target descriptor is still owned by its File.
        assert_eq!(
            unsafe { libc::dup3(dir.as_raw_fd(), from_file.as_raw_fd(), libc::O_CLOEXEC) },
            from_file.as_raw_fd()
        );
        assert_eq!(
            unsafe { libc::dup3(file.as_raw_fd(), from_dir.as_raw_fd(), libc::O_CLOEXEC) },
            from_dir.as_raw_fd()
        );
        for (fd, key) in links.into_iter().zip(keys) {
            assert_eq!(key_at(libc::AT_FDCWD, &path(fd), false).unwrap().0, key);
        }
        let mut batches = Vec::new();
        scan_folders(scope.clone(), &AtomicBool::new(false), |batch| batches.push(batch), 1);
        let gate = scope.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        tree.select_root();
        tree.set_filter("portal/".into());
        crate::tests::wait_at(&gate);
        for batch in batches {
            post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::Scan(batch)));
        }
        tree.poll();
        crate::tests::wait_filter(&mut tree);
        for (fd, want_dir) in [(&stable_file, false), (&stable_dir, true)] {
            let at = tree.row_index(&path(fd)).unwrap();
            assert_eq!(tree.rows[at].dir, want_dir);
            assert!(!tree.rows.shape(at).1);
        }
        assert!(tree.row_index(&path(&from_file)).is_none());
        assert!(tree.row_index(&path(&from_dir)).is_none());
        assert_eq!(tree.filter_status(), (false, true));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(feature = "git")]
    #[test]
    fn a_warm_alt_g_restore_consumes_the_saved_selection() {
        let root = temp("filter-resume-once");
        fs::create_dir(&root).unwrap();
        for name in ["first.rs", "last.rs"] {
            fs::write(root.join(name), "").unwrap();
        }
        let gate = root.join(".frn-filter");
        let mut tree = Tree::new(root.clone());
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        tree.select_root();
        tree.set_filter(".rs".into());
        crate::tests::wait_at(&gate);
        tree.sel = 1;
        tree.toggle_pick();
        tree.pick_rows(Vec::new());
        tree.toggle_pick();
        assert_eq!(tree.selected().unwrap().name, "last.rs");
        assert!(tree.scanning() && tree.want.is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn broad_queries_share_cached_and_scanned_row_payloads() {
        let root = temp("filter-shared-rows");
        fs::create_dir(&root).unwrap();
        for i in 0..512 {
            fs::write(root.join(format!("file-{i:03}.3")), "").unwrap();
        }
        let gate = root.join(".frn-filter");
        let mut tree = Tree::new(root.clone());
        crate::tests::hold(&gate);
        let hold = crate::tests::Unhold(gate.clone());
        tree.select_root();
        tree.set_filter(".".into());
        crate::tests::wait_at(&gate);
        for query in [".", "3"] {
            tree.set_filter(query.into());
            assert_eq!(tree.rows.len(), 512);
            for (hit, cached) in tree.rows.iter().zip(tree.lists[&root].rows.iter()) {
                assert!(std::ptr::eq(hit, cached));
            }
        }
        drop(hold);
        let end = Instant::now() + Duration::from_secs(5);
        while tree.scanning() && Instant::now() < end {
            tree.poll();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!tree.scanning());
        for (hit, scanned) in tree.rows.iter().zip(tree.search.as_ref().unwrap().lists[&root].rows.iter()) {
            assert!(std::ptr::eq(hit, scanned));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn opened_large_child_is_projected_from_its_cached_rows() {
        let root = temp("indexed-child");
        let child = root.join("man3");
        fs::create_dir_all(&child).unwrap();
        const ENTRIES: usize = 19_075;
        for i in 0..ENTRIES {
            fs::File::create(child.join(format!("{i:05}.3"))).unwrap();
        }
        let mut tree = Tree::new(root.clone());
        tree.open(tree.row_index(&child).unwrap());
        let seed = tree.lists[&child].rows.clone();
        assert_eq!(seed.len(), ENTRIES);
        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        tree.select_root();
        tree.set_filter(".".into());
        crate::tests::wait_at(&gate);
        for query in [".", "3", "/", "*"] {
            tree.set_filter(query.into());
            assert_eq!(tree.rows.len(), ENTRIES + 1);
            assert_eq!(tree.rows.shape(0), (0, true));
            assert_eq!(tree.rows.shape(1), (1, false));
            assert!(std::ptr::eq(&tree.rows[1], &seed[0]));
            assert!(std::ptr::eq(&tree.rows[ENTRIES], &seed[ENTRIES - 1]));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ranges_preserve_sparse_rows_and_folded_unicode_order() {
        let root = temp("indexed-unicode");
        fs::create_dir(&root).unwrap();
        fs::create_dir_all(root.join("folder/chain")).unwrap();
        for name in ["a.3", "b.3", "c.txt", "d.3", "résumé", "zÉ"] {
            fs::write(root.join(name), "").unwrap();
        }
        let mut tree = Tree::new(root.clone());
        assert_eq!(tree.lists[&root].letters.len(), 7);
        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        tree.select_root();
        tree.set_filter("3".into());
        crate::tests::wait_at(&gate);
        for (query, want) in [("3", &["a.3", "b.3", "d.3"][..]), ("É", &["résumé", "zÉ"])] {
            tree.set_filter(query.into());
            assert_eq!(tree.rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), want);
            for (i, name) in want.iter().enumerate() {
                assert_eq!(tree.row_index(&root.join(name)), Some(i));
                assert_eq!(tree.rows.shape(i), (0, false));
            }
        }
        tree.set_filter("/".into());
        assert_eq!(tree.rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["folder", "chain"]);
        tree.set_filter("*".into());
        tree.changed_path(&root.join("c.txt"));
        assert_eq!(
            tree.rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["folder", "chain", "a.3", "b.3", "d.3", "résumé", "zÉ"]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn held_file_merges_with_live_siblings_and_keeps_its_saved_key() {
        let root = temp("held-batches");
        fs::create_dir(&root).unwrap();
        let selected = root.join("selected.md");
        fs::write(&selected, "old").unwrap();
        let mut tree = Tree::new(root.clone());
        tree.select_root();
        tree.set_filter(".md".into());
        let end = Instant::now() + Duration::from_secs(5);
        while tree.scanning() && Instant::now() < end {
            tree.poll();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!tree.scanning());
        let old = tree.selected().unwrap().ident().unwrap().key;
        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let hold = crate::tests::Unhold(gate.clone());
        let sibling = root.join("a.md");
        fs::write(&sibling, "").unwrap();
        tree.refresh_created(&sibling);
        crate::tests::wait_at(&gate);
        let emit = |tree: &mut Tree, path: &Path, end| {
            let row = list(&root).rows.iter().find(|r| r.path() == path).unwrap().clone();
            post(&tree.scans.0, TreeUpdate::Search(tree.scan_gen, SearchUpdate::scan(vec![row], end)));
            tree.poll();
        };
        emit(&mut tree, &sibling, None);
        assert_eq!(tree.rows[0].path(), sibling);
        assert_eq!(tree.selected().unwrap().path(), selected);
        let stale = list(&root).children().iter().find(|r| r.path() == selected).unwrap().clone();
        let generation = tree.scan_gen;
        let replacement = root.join("save.tmp");
        fs::write(&replacement, "new").unwrap();
        fs::rename(&replacement, &selected).unwrap();
        let new = key_at(libc::AT_FDCWD, &selected, false).unwrap().0;
        tree.saved(&selected, &selected, Some((old, new)));
        assert_eq!(tree.scan_gen, generation.wrapping_add(1));
        post(&tree.scans.0, TreeUpdate::Search(generation, SearchUpdate::scan(vec![stale], None)));
        tree.poll();
        assert_eq!(tree.selected().unwrap().ident().unwrap().key, new);
        let last = root.join("z.md");
        fs::write(&last, "").unwrap();
        drop(hold);
        let end = Instant::now() + Duration::from_secs(5);
        while tree.scanning() && Instant::now() < end {
            tree.poll();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!tree.scanning());
        assert_eq!(
            tree.rows.iter().map(|r| r.path()).collect::<Vec<_>>(),
            [sibling.clone(), selected.clone(), last.clone()]
        );
        assert_eq!(tree.selected().unwrap().path(), selected);
        assert_eq!(tree.selected().unwrap().ident().unwrap().key, new);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn entry_mode_precedes_dirent_and_unknown_types_stay_incomplete() {
        let mut sure = true;
        let absent = || Err(io::Error::other("no entry type"));
        assert_eq!(entry_kind(Some(libc::S_IFDIR | 0o700), absent, &mut sure), libc::S_IFDIR);
        assert!(sure);
        assert_eq!(entry_kind(Some(libc::S_IFLNK), absent, &mut sure), libc::S_IFLNK);
        let dirent = || fs::metadata(".").map(|meta| meta.file_type());
        assert_eq!(entry_kind(None, dirent, &mut sure), libc::S_IFDIR);
        assert!(sure);
        assert_eq!(entry_kind(None, absent, &mut sure), 0);
        assert!(!sure);
    }

    #[test]
    fn a_star_in_the_filter_matches_any_text_and_the_names_narrow_as_you_type() {
        let cases = [
            ("Clip.MP4", "*.mp4", true),
            ("a.mp4.txt", "*.mp4", true),
            ("a.txt", "*.", true),
            ("Makefile", "*.", false),
            ("big.txt", "g*.txt", true),
            ("notes", "n*s", true),
            ("notes.md", "n*s", true),
            ("nope", "n*s", false),
            ("abba", "ab*ba", true),
            ("aba", "ab*ba", false),
            ("report_2026.pdf", "re*20*.pdf", true),
            ("report_2026.pdf", "re********20**.pdf", true),
            ("re.pdf", "re*20*.pdf", false),
            ("x", "*", true),
        ];
        for (name, filter, want) in cases {
            assert_eq!(matches_filter(name, filter), want, "{name} with {filter}");
        }
        // As you type *.mp4, a name that the filter takes stays in at each shorter filter.
        for name in ["clip.mp4", "a.txt", "Makefile", "x.mp3"] {
            let took: Vec<bool> = (1..=5).map(|n| matches_filter(name, &"*.mp4"[..n])).collect();
            assert!(took.windows(2).all(|w| w[0] || !w[1]), "{name}: {took:?}");
            assert_eq!(took[1], name.contains('.'), "{name}: *. keeps each name with a dot");
        }
    }
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn idle(tree: &mut Tree) {
        let end = Instant::now() + Duration::from_secs(10);
        while tree.busy() && Instant::now() < end {
            tree.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_read_dropped_before_it_ran_frees_its_folder_and_reads_nothing() {
        // A job that `slow` took and then dropped, because its thread did not start, sends `Dropped`.
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("frn-dropped-read-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        tree.reading.insert(root.clone(), 1);
        tree.dirty.insert(root.clone());
        assert!(tree.busy());
        drop(Reply(Some((root.clone(), 1, tree.reads.0.clone()))));
        let got = tree.reads.1.try_recv().expect("the dropped read sends");
        assert!(matches!(got, TreeUpdate::Read((_, 1, ReadOutcome::Dropped))));
        assert!(!tree.take(got), "a dropped read lays out nothing");
        assert!(!tree.busy(), "the folder is free again, and no new read started");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_the_reply_of_a_refused_read_frees_its_folder_and_the_next_tick_reads_it() {
        // A refused first read keeps its folder until its reply is taken, so a read that starts later
        // cannot lose its mark to the old reply. The next tick reads the folder, which has no listing yet.
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("frn-refused-read-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        crate::tests::refuse(&root, true);
        let mut tree = Tree::new(root.clone());
        assert!(tree.busy(), "the folder waits for the reply of the refused read");
        crate::tests::refuse(&root, false);
        assert!(!tree.read(&root, None, None, false), "no new read starts before the old reply is taken");
        let old = tree.reads.1.try_recv().expect("the refused read sent its reply");
        assert!(matches!(old, TreeUpdate::Read((_, _, ReadOutcome::Dropped))));
        assert!(!tree.take(old) && !tree.busy());
        assert!(tree.rows.is_empty() && tree.retry_waits(), "the folder has no listing and waits for the tick");
        tree.refresh_async();
        idle(&mut tree);
        assert!(tree.rows.iter().any(|r| r.name == "a.txt"), "the tick read the first listing");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn edit_during_running_read_reads_again() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("frn-dirty-tree-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        let (dir, before) = (tree.root.clone(), tree.rows.len());
        let seen = tree.lists[&dir].stamps.clone();
        // A stamp check that saw the folder before the edit has ended, but the UI has not taken its result yet.
        assert!(tree.read(&dir, Some(seen), None, true));
        let old = tree.reads.1.recv_timeout(Duration::from_secs(10)).unwrap();
        std::fs::write(root.join("b.txt"), "b").unwrap();
        tree.refresh_dirs(&[dir.clone(), dir.clone()]);
        tree.refresh_dirs(std::slice::from_ref(&dir));
        std::thread::sleep(Duration::from_millis(50));
        tree.take(old);
        idle(&mut tree);
        assert_eq!(tree.rows.len(), before + 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn temp(name: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("{name}-{}-{nanos}", std::process::id()))
    }

    /// The device and the inode number of `path`, from std.
    fn std_id(path: &Path, follow: bool) -> (u64, u64) {
        use std::os::unix::fs::MetadataExt;
        let m = if follow { fs::metadata(path) } else { fs::symlink_metadata(path) }.unwrap();
        (m.dev(), m.ino())
    }

    /// The raw file handle of `path` from its own call, or `None` when the kernel gives none.
    fn handle(path: &Path, follow: bool) -> Option<Vec<u8>> {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let (mut buf, mut mount) = ([0u32; 34], 0);
        buf[0] = 128;
        let flags = libc::AT_HANDLE_FID | if follow { libc::AT_SYMLINK_FOLLOW } else { 0 };
        // SAFETY: `buf` is a file_handle with room for 128 bytes, and `c` lives to the end of the call.
        let ok =
            unsafe { libc::name_to_handle_at(libc::AT_FDCWD, c.as_ptr(), buf.as_mut_ptr().cast(), &mut mount, flags) };
        (ok == 0).then(|| buf.iter().flat_map(|w| w.to_ne_bytes()).collect())
    }

    #[test]
    fn rows_hold_the_keys_of_their_items() {
        // C10 T11: the keys match std, and the handle digest is 0 exactly when the kernel gives no handle.
        let root = temp("frn-keys");
        fs::create_dir_all(root.join("A")).unwrap();
        fs::create_dir_all(root.join("c/d")).unwrap();
        fs::write(root.join("a.rs"), "").unwrap();
        std::os::unix::fs::symlink("A", root.join("l")).unwrap();
        let got = list(&root);
        let row = |n: &str| got.rows.iter().find(|r| r.name == n).and_then(|r| r.ident()).unwrap();
        let (l, cd) = (row("l"), row("c/d"));
        let all = [
            (row("a.rs").key, root.join("a.rs"), false),
            (l.key, root.join("l"), false),
            (l.target.flatten().unwrap(), root.join("l"), true),
            (cd.key, root.join("c/d"), false),
            (cd.parent, root.join("c"), false),
            (got.key.unwrap(), root.clone(), false),
        ];
        let handles: Vec<_> = all.iter().map(|(_, p, follow)| handle(p, *follow)).collect();
        for (i, (key, path, follow)) in all.iter().enumerate() {
            assert_eq!((key.dev, key.ino), std_id(path, *follow), "{}", path.display());
            assert_eq!(key.fid != 0, handles[i].is_some(), "{}", path.display());
            for j in (i + 1..all.len()).filter(|&j| handles[i] != handles[j]) {
                assert_ne!(key.fid, all[j].0.fid, "{} and {}", path.display(), all[j].1.display());
            }
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_listing_reads_the_folder_that_it_opened() {
        // C10 T9: `p` moves away after the read opened it. The rows, the chain and the keys are those of the old `p`.
        let p = temp("frn-pinned-list");
        fs::create_dir_all(p.join("c/d")).unwrap();
        let gate = p.join(".frn-list");
        crate::tests::hold(&gate);
        let unhold = crate::tests::Unhold(gate.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        let dir = p.clone();
        std::thread::spawn(move || {
            let _ = tx.send(list(&dir));
        });
        crate::tests::wait_at(&gate);
        let old = p.with_extension("old");
        fs::rename(&p, &old).unwrap();
        fs::create_dir_all(p.join("x/y")).unwrap();
        drop(unhold);
        let got = crate::tests::within(&rx);
        let id = |k: Key| (k.dev, k.ino);
        let (names, row) = (got.rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), got.rows[0].ident().unwrap());
        assert_eq!(names, ["c/d"]);
        assert_eq!((id(row.key), id(row.parent)), (std_id(&old.join("c/d"), false), std_id(&old.join("c"), false)));
        assert_eq!(got.key.map(id), Some(std_id(&old, false)));
        let _ = (fs::remove_dir_all(&p), fs::remove_dir_all(&old));
    }

    #[test]
    fn direct_leaf_verify_catches_same_tick_and_symlink_replacement() {
        let root = temp("frn-inv2-leaf");
        fs::create_dir(&root).unwrap();
        let file = root.join("a.rs");
        fs::write(&file, "v1\n").unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        let (parent_key, old_key) = tree.listed(&file).unwrap();

        // 1. Replace `a.rs` with a new file, then overwrite `lists[root].stamps` with current `modified(&root)` to
        // simulate a same-mtime AND same-ctime timer-tick replacement. Direct leaf verify must still trigger re-read.
        let tmp = root.join(".swap");
        fs::write(&tmp, "v2\n").unwrap();
        fs::rename(&tmp, &file).unwrap();
        let new_key = key_of(&fs::File::open(&file).unwrap()).unwrap();
        assert_ne!(new_key, old_key);
        tree.lists.get_mut(&root).unwrap().stamps = Arc::from([(root.clone(), modified(&root))]);
        tree.reveal_opened(&file, Some((parent_key, old_key)), None);
        assert!(!tree.busy());
        assert_eq!(tree.listed(&file), Some((parent_key, new_key)), "verify caught same-tick file replacement");

        // 2. Replace `a.rs` with a symlink to `b.rs` (same target inode, different link inode & S_IFLNK mode), again
        // faking identical directory stamp. Direct leaf verify must detect S_IFLNK / link inode and re-read.
        let target = root.join("b.rs");
        fs::rename(&file, &target).unwrap();
        std::os::unix::fs::symlink("b.rs", &file).unwrap();
        let link_key = key_of(&crate::fsio::here(&file, false).unwrap()).unwrap();
        assert_ne!(link_key, new_key);
        tree.lists.get_mut(&root).unwrap().stamps = Arc::from([(root.clone(), modified(&root))]);
        tree.reveal_opened(&file, Some((parent_key, new_key)), None);
        assert!(!tree.busy());
        assert_eq!(tree.listed(&file), Some((parent_key, link_key)), "verify caught same-tick symlink replacement");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn settle_unchanged_replies_is_o_n() {
        let root = temp("frn-inv9-linear");
        fs::create_dir(&root).unwrap();
        let n = 250usize;
        for i in 0..n {
            let dir = root.join(format!("d{i:04}"));
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("f.txt"), "x").unwrap();
        }
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        let mut asked = Vec::with_capacity(n);
        for i in 0..n {
            let dir = root.join(format!("d{i:04}"));
            tree.open.insert(dir.clone());
            tree.lists.insert(dir.clone(), list(&dir));
        }
        tree.lay_out();
        assert_eq!(tree.lists.len(), n + 1, "all N real siblings are open and listed under root");
        for i in 0..n {
            let dir = root.join(format!("d{i:04}"));
            tree.read_gen = tree.read_gen.wrapping_add(1).max(1);
            let gen_id = tree.read_gen;
            tree.reading.insert(dir.clone(), gen_id);
            asked.push(dir.clone());
            // Post unchanged replies in submission order (the exact worst case for quadratic prefix/row scans).
            post(&tree.reads.0, TreeUpdate::Read((dir, gen_id, ReadOutcome::Unchanged)));
        }
        let before_recvs = crate::tests::G5A.with(|c| c.1.get());
        let before_probes = DIR_PROBES.with(|c| c.get());
        let start = Instant::now();
        let changed = tree.settle(asked, false);
        let elapsed = start.elapsed();
        let recvs = crate::tests::G5A.with(|c| c.1.get()) - before_recvs;
        let probes = DIR_PROBES.with(|c| c.get()) - before_probes;
        assert!(!changed, "unchanged replies report no change");
        assert!(tree.reading.is_empty(), "all replies drained");
        assert_eq!(recvs, n, "exactly one recv per reply (O(N), no redundant loops)");
        assert!(probes <= 2 * n, "O(1) dir_idx lookup per open sibling reply: probes={probes}, n={n}");
        assert!(elapsed < Duration::from_secs(1), "O(N) settle finished quickly: {elapsed:?}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn first_child_arrival_reconciles_stale_key_and_unknown_symlink_does_not_loop() {
        let root = temp("frn-reconcile");
        let (dir1, dir2, alias) = (root.join("dir1"), root.join("dir2"), root.join("alias"));
        fs::create_dir_all(&dir1).unwrap();
        fs::create_dir_all(&dir2).unwrap();
        fs::write(dir1.join("one.txt"), "1").unwrap();
        fs::write(dir2.join("two.txt"), "2").unwrap();
        std::os::unix::fs::symlink(&dir1, &alias).unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);

        // Capture stale listing of `alias -> dir1`, then retarget `alias -> dir2` and refresh `root` FIRST.
        // Sleep past Linux's coarse filesystem timestamp tick so `root`'s own dir mtime/ctime advances even without
        // following the symlink target.
        let stale_first = list(&alias);
        let key1 = stale_first.key.unwrap();
        std::thread::sleep(Duration::from_millis(15));
        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&dir2, &alias).unwrap();
        let key2 = key_of(&crate::fsio::here(&dir2, false).unwrap()).unwrap();
        assert_ne!(key1, key2);
        assert!(tree.refresh());
        assert_eq!(tree.folder_key(&alias), Some(key2));

        // Simulate late first arrival of `alias` carrying stale `key1` (`old.is_none()`!).
        tree.explicit_links.insert(alias.clone());
        tree.open.insert(alias.clone());
        tree.reading.insert(alias.clone(), 42);
        let (_, _, followups, _) = tree
            .take_with_dir(TreeUpdate::Read((alias.clone(), 42, ReadOutcome::Listed(Box::new(stale_first)))), false);
        assert!(!followups.is_empty(), "disagreeing first arrival queued reconciliation");
        assert!(!tree.lists.contains_key(&alias), "stale first arrival quarantined (neither rows nor key1 installed)");
        assert_eq!(tree.folder_key(&alias), Some(key2), "folder_key still reflects newer parent key2");
        idle(&mut tree);
        assert_eq!(tree.lists[&alias].key, Some(key2), "reconciliation converged child listing to key2");
        assert!(tree.lists[&alias].rows.iter().any(|r| r.name == "two.txt"), "converged rows match dir2");

        // Part B: Unknown symlink target (`target: Some(None)`, `folder_key() == None`) must NOT invalidate child key.
        let mut root_unknown = list(&root);
        let rows = edit_rows(&mut root_unknown.rows);
        let r = rows.iter_mut().find(|r| r.path() == alias).unwrap();
        r.edit().set_target(Some(None));
        tree.reading.insert(root.clone(), 99);
        let (_, _, followups, _) = tree
            .take_with_dir(TreeUpdate::Read((root.clone(), 99, ReadOutcome::Listed(Box::new(root_unknown)))), false);
        assert!(followups.is_empty(), "unknown symlink target did not trigger parent<->child re-read loop");
        assert_eq!(tree.lists[&alias].key, Some(key2), "known child key stayed intact");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn normal_settle_does_not_clear_recursive_search_want() {
        let _w2a = crate::tests::w2a_hold_guard();
        let root = temp("frn-search-want");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        let gate = root.join(".frn-filter");
        crate::tests::hold(&gate);
        let _hold = crate::tests::Unhold(gate.clone());
        tree.select_root();
        tree.set_filter(".txt".into());
        assert!(tree.scanning(), "recursive search scan started");
        let end = Instant::now() + Duration::from_secs(5);
        while crate::tests::waiting(&gate) == 0 && Instant::now() < end {
            tree.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(crate::tests::waiting(&gate) > 0, "filter scan worker reached gate");
        // Simulate Alt-G restore leaving `want = Some(b)` while search scan is in progress.
        tree.want = Some(b.clone());
        // An ordinary normal-tree `settle()` completing with empty `waiting` must NOT clear `self.want`!
        tree.settle(Vec::new(), false);
        assert_eq!(tree.want.as_deref(), Some(b.as_path()), "normal settle preserved recursive-filter want");
        drop(_hold);
        crate::tests::wait_filter(&mut tree);
        assert_eq!(tree.selected().map(|r| r.path()), Some(b.clone()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn busy_grandparent_does_not_keep_deleted_child_failed_or_quiet_and_drops_old_gen() {
        let root = temp("frn-nearest");
        let (dir_a, dir_b) = (root.join("A"), root.join("A/B"));
        fs::create_dir_all(&dir_b).unwrap();
        fs::write(dir_a.join("sibling.txt"), "s").unwrap();
        fs::write(dir_b.join("f.txt"), "x").unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        tree.open(tree.row_index(&dir_a).unwrap());
        idle(&mut tree);
        tree.open(tree.row_index(&dir_b).unwrap());
        idle(&mut tree);

        // Give B a failed listing, an in-flight read (gen 77), and a quiet.0 marker, while `root` (grandparent) is busy!
        tree.lists.get_mut(&dir_b).unwrap().failed = true;
        tree.failed = 1;
        tree.quiet.0.insert(dir_b.clone());
        tree.reading.insert(dir_b.clone(), 77);
        tree.reading.insert(root.clone(), 88);

        // Delete B on disk and deliver settled listing of A (parent of B) WITHOUT B.
        fs::remove_dir_all(&dir_b).unwrap();
        let fresh_a = list(&dir_a);
        tree.reading.insert(dir_a.clone(), 89);
        assert!(tree.take(TreeUpdate::Read((dir_a.clone(), 89, ReadOutcome::Listed(Box::new(fresh_a))))));
        tree.lay_out();

        // Nearest settled parent A confirmed B absent even though grandparent `root` is still busy!
        assert!(!tree.open.contains(&dir_b), "B pruned from open despite busy grandparent");
        assert!(!tree.lists.contains_key(&dir_b), "B failed listing purged despite busy grandparent");
        assert_eq!(tree.failed, 0, "failed counter decremented to 0");
        assert!(!tree.quiet.0.contains(&dir_b), "B quiet.0 marker purged atomically");
        assert!(!tree.reading.contains_key(&dir_b), "B pre-removal read generation invalidated");

        // Recreate B and deliver the stale pre-removal failed reply (gen 77): it MUST be dropped on arrival!
        fs::create_dir_all(&dir_b).unwrap();
        let stale_failed = Listing { stamps: [(dir_b.clone(), None)].into(), failed: true, ..Listing::default() };
        assert!(!tree.take(TreeUpdate::Read((dir_b.clone(), 77, ReadOutcome::Listed(Box::new(stale_failed))))));
        assert_eq!(tree.failed, 0, "stale pre-removal failed reply dropped by generation check");
        assert!(!tree.lists.contains_key(&dir_b));
        tree.reading.remove(&root);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn settle_enforces_absolute_deadline_on_ready_backlog() {
        let root = temp("frn-deadline");
        fs::create_dir_all(&root).unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        // Part A: expired deadline with `new=false` leaves ready backlog untouched for `poll()`.
        let n = 25;
        let mut asked = Vec::with_capacity(n);
        for i in 0..n {
            let d = root.join(format!("d{i}"));
            tree.reading.insert(d.clone(), (i + 10) as i32);
            asked.push(d.clone());
            post(&tree.reads.0, TreeUpdate::Read((d, (i + 10) as i32, ReadOutcome::Unchanged)));
        }
        let expired = Instant::now().checked_sub(Duration::from_millis(1)).unwrap_or_else(Instant::now);
        assert!(!tree.settle_until(asked, false, expired));
        assert_eq!(tree.reading.len(), n, "expired deadline left ready backlog untouched for poll()");
        tree.poll();
        assert!(tree.reading.is_empty(), "poll() drained the remaining ready replies");

        // Part B: expired deadline with `new=true` must NOT run `lay_out()`, deferring via `layout_pending` to `poll()`.
        fs::write(root.join("added_b.txt"), "b").unwrap();
        tree.lists.insert(root.clone(), list(&root));
        assert!(tree.row_index(&root.join("added_b.txt")).is_none(), "not yet laid out");
        let expired = Instant::now().checked_sub(Duration::from_millis(1)).unwrap_or_else(Instant::now);
        assert!(!tree.settle_until(Vec::new(), true, expired));
        assert!(tree.layout_pending, "new=true past deadline deferred layout to poll()");
        assert!(tree.row_index(&root.join("added_b.txt")).is_none(), "no layout ran past expired deadline");
        assert_eq!(tree.poll(), Some(true));
        assert!(!tree.layout_pending && tree.row_index(&root.join("added_b.txt")).is_some());

        // Part C: a changed reply that crosses the deadline MUST deterministically set `layout_pending` and defer
        // layout until `poll()` without laying out post-expiry.
        fs::write(root.join("added_d.txt"), "d").unwrap();
        let fresh_d = list(&root);
        tree.reading.insert(root.clone(), 502);
        post(&tree.reads.0, TreeUpdate::Read((root.clone(), 502, ReadOutcome::Listed(Box::new(fresh_d)))));
        AFTER_TAKE.with(|c| c.set(Some(Duration::from_millis(20))));
        let changed = tree.settle_until(vec![root.clone()], false, Instant::now() + Duration::from_millis(5));
        assert!(changed, "changed reply was processed before post-take expiry");
        assert!(tree.layout_pending, "changed reply crossing deadline MUST set layout_pending");
        assert!(tree.row_index(&root.join("added_d.txt")).is_none(), "no layout ran past expired deadline");
        assert_eq!(tree.poll(), Some(true));
        assert!(!tree.layout_pending && tree.row_index(&root.join("added_d.txt")).is_some());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn leaf_pin_survives_sync_timeout_in_worker() {
        use std::os::unix::fs::MetadataExt;
        let _w2a = crate::tests::w2a_hold_guard();
        let root = temp("frn-leaf-pin");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("pin.rs");
        fs::write(&file, "fn pin() {}\n").unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        let keys = tree.listed(&file);
        let pin = crate::fsio::here(&file, false).unwrap();
        let pin_ino = pin.metadata().unwrap().ino();

        // Hold `root` worker lane so `reveal_opened` times out and returns while the parent verification job is parked.
        let _hr = (crate::tests::Unhold(root.clone()), crate::tests::hold(&root));
        tree.reveal_opened(&file, keys, Some(pin));
        assert!(tree.busy(), "verification worker still parked after sync timeout");
        // Verify the worker closure STILL owns an open FD pointing to `pin_ino` after `reveal_opened` returned!
        let still_pinned = fs::read_dir("/proc/self/fd")
            .unwrap()
            .flatten()
            .any(|e| fs::metadata(e.path()).is_ok_and(|m| m.ino() == pin_ino));
        assert!(still_pinned, "O_PATH leaf pin stayed open in worker past sync timeout");
        drop(_hr);
        idle(&mut tree);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn late_older_child_reply_quarantined_without_overwriting_parent_b() {
        let root = temp("frn-quarantine");
        let (dir_a, dir_b, alias) = (root.join("dir_a"), root.join("dir_b"), root.join("alias"));
        let sub_b = dir_b.join("sub_b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&sub_b).unwrap();
        fs::write(dir_a.join("file_a.txt"), "a").unwrap();
        fs::write(dir_b.join("keep_b.txt"), "k").unwrap();
        fs::write(sub_b.join("leaf_b.txt"), "b").unwrap();
        std::os::unix::fs::symlink(&dir_b, &alias).unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        tree.open(tree.row_index(&alias).unwrap());
        idle(&mut tree);
        let alias_sub_b = alias.join("sub_b");
        tree.open(tree.row_index(&alias_sub_b).unwrap());
        idle(&mut tree);
        let key_b = tree.lists[&alias].key.unwrap();
        assert!(tree.lists.contains_key(&alias_sub_b) && tree.open.contains(&alias_sub_b));

        // 1. Capture child listing while alias temporarily points to A (assigned older generation 100).
        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&dir_a, &alias).unwrap();
        let stale_a = list(&alias);
        assert_ne!(stale_a.key, Some(key_b));

        // 2. Restore alias -> B and let root publish B at a NEWER generation (101).
        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&dir_b, &alias).unwrap();
        let fresh_root = list(&root);
        tree.read_gen = 101;
        tree.reading.insert(root.clone(), 101);
        assert!(tree.take(TreeUpdate::Read((root.clone(), 101, ReadOutcome::Listed(Box::new(fresh_root))))));
        assert_eq!(tree.lists[&root].obs_gen, 101);

        // 3. Deliver the late child reply (gen 100, key A) — MUST be quarantined without installing A's rows or
        // purging B's open descendant `sub_b`!
        tree.reading.insert(alias.clone(), 100);
        let (changed, _, followups, _) =
            tree.take_with_dir(TreeUpdate::Read((alias.clone(), 100, ReadOutcome::Listed(Box::new(stale_a)))), false);
        assert!(!changed, "quarantined stale child reply did not lay out");
        assert!(!followups.is_empty(), "quarantined child scheduled reconciliation read");
        assert_eq!(tree.lists[&alias].key, Some(key_b), "older child reply did not overwrite B's key with A");
        assert!(!tree.lists[&alias].rows.iter().any(|r| r.name == "file_a.txt"), "A's rows were quarantined");
        assert!(tree.open.contains(&alias_sub_b) && tree.lists.contains_key(&alias_sub_b), "live sub_b not purged");
        idle(&mut tree);
        assert_eq!(tree.lists[&alias].key, Some(key_b));
        assert!(tree.lists[&alias].rows.iter().any(|r| r.name == "sub_b"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn compact_chain_extension_preserves_expanded_child() {
        let root = temp("frn-compact-ext");
        let ab = root.join("a/b");
        let abc = ab.join("c");
        fs::create_dir_all(&abc).unwrap();
        let sib = ab.join("sib.txt");
        let leaf = abc.join("leaf.txt");
        fs::write(&sib, "s").unwrap();
        fs::write(&leaf, "l").unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        assert!(tree.rows.exact_index(&ab).is_some(), "root initially compacts to a/b");
        tree.open(tree.row_index(&ab).unwrap());
        idle(&mut tree);
        tree.open(tree.row_index(&abc).unwrap());
        idle(&mut tree);
        assert!(tree.row_index(&leaf).is_some(), "c is expanded with leaf.txt visible");

        // Remove sib.txt so root extends the compact chain from a/b to a/b/c.
        fs::remove_file(&sib).unwrap();
        assert!(tree.refresh_dirs(&[ab.clone(), root.clone()]));
        idle(&mut tree);
        assert!(tree.rows.exact_index(&abc).is_some(), "root compacted row to a/b/c");
        assert!(tree.open.contains(&abc), "compact-chain extension did NOT purge live child c from open");
        assert!(tree.lists.contains_key(&abc), "c's listing survived compact-chain extension");
        assert!(tree.row_index(&leaf).is_some(), "leaf.txt remains visible under expanded a/b/c");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn deep_nested_and_bulk_delete_are_o_n() {
        // Part A: Deep nested open directories (N levels, side file at each level to prevent compaction).
        let root_deep = temp("frn-nested-deep");
        fs::create_dir(&root_deep).unwrap();
        let depth = 80usize;
        let mut cur = root_deep.clone();
        let mut chain = Vec::with_capacity(depth);
        for i in 0..depth {
            fs::write(cur.join("side.txt"), "s").unwrap();
            cur = cur.join(format!("d{i:02}"));
            fs::create_dir(&cur).unwrap();
            chain.push(cur.clone());
        }
        fs::write(cur.join("bottom.txt"), "b").unwrap();
        let mut tree = Tree::new(root_deep.clone());
        idle(&mut tree);
        for d in &chain {
            tree.open.insert(d.clone());
            tree.lists.insert(d.clone(), list(d));
        }
        tree.lay_out();
        assert_eq!(tree.lists.len(), depth + 1);
        let mut asked = Vec::with_capacity(depth);
        for d in &chain {
            tree.read_gen = tree.read_gen.wrapping_add(1).max(1);
            let g = tree.read_gen;
            tree.reading.insert(d.clone(), g);
            asked.push(d.clone());
            post(&tree.reads.0, TreeUpdate::Read((d.clone(), g, ReadOutcome::Unchanged)));
        }
        let before_probes = DIR_PROBES.with(|c| c.get());
        assert!(!tree.settle(asked, false));
        let probes = DIR_PROBES.with(|c| c.get()) - before_probes;
        assert!(probes <= 2 * depth, "deep nested settle must be O(N), not O(N^2): probes={probes}, depth={depth}");
        let _ = fs::remove_dir_all(&root_deep);

        // Part B: Bulk deletion of N open siblings in ONE parent reply must be O(N), not O(N^2).
        let root_bulk = temp("frn-nested-bulk");
        fs::create_dir(&root_bulk).unwrap();
        let n = 200usize;
        for i in 0..n {
            let d = root_bulk.join(format!("s{i:04}"));
            fs::create_dir(&d).unwrap();
            fs::write(d.join("f.txt"), "x").unwrap();
        }
        let mut tree = Tree::new(root_bulk.clone());
        idle(&mut tree);
        for i in 0..n {
            let d = root_bulk.join(format!("s{i:04}"));
            tree.open.insert(d.clone());
            tree.lists.insert(d.clone(), list(&d));
        }
        tree.lay_out();
        for i in 0..n {
            fs::remove_dir_all(root_bulk.join(format!("s{i:04}"))).unwrap();
        }
        let empty_root = list(&root_bulk);
        tree.reading.insert(root_bulk.clone(), 777);
        let before_scans = PURGE_SCANS.with(|c| c.get());
        assert!(tree.take(TreeUpdate::Read((root_bulk.clone(), 777, ReadOutcome::Listed(Box::new(empty_root))))));
        let scans = PURGE_SCANS.with(|c| c.get()) - before_scans;
        assert!(tree.open.is_empty() && tree.lists.len() == 1, "all N deleted open siblings purged");
        assert!(scans <= 12 * n, "bulk sibling delete must be single-pass O(N): scans={scans}, n={n}");
        let _ = fs::remove_dir_all(&root_bulk);

        // Part C: Deleting the top of an 80-level deep open branch (single-root AND multi-root batch)
        // must be strictly O(N) total inner probes, NOT O(N * depth)!
        let root_chain = temp("frn-deep-purge");
        fs::create_dir(&root_chain).unwrap();
        let depth = 80usize;
        let mut heads = Vec::new();
        let mut all_dirs = Vec::new();
        for branch in ["b1", "b2"] {
            let mut cur = root_chain.join(branch);
            fs::create_dir(&cur).unwrap();
            heads.push(cur.clone());
            all_dirs.push(cur.clone());
            for i in 0..depth {
                fs::write(cur.join("s.txt"), "s").unwrap();
                cur = cur.join(format!("l{i:02}"));
                fs::create_dir(&cur).unwrap();
                all_dirs.push(cur.clone());
            }
        }
        let mut tree = Tree::new(root_chain.clone());
        idle(&mut tree);
        for d in &all_dirs {
            tree.open.insert(d.clone());
            tree.lists.insert(d.clone(), list(d));
        }
        tree.lay_out();
        // Single-root purge of b1 (81 deep open dirs).
        let before_single = PURGE_SCANS.with(|c| c.get());
        tree.purge_subtrees(&HashSet::from([heads[0].clone()]));
        let single_probes = PURGE_SCANS.with(|c| c.get()) - before_single;
        assert!(
            single_probes <= 12 * all_dirs.len(),
            "single-root deep purge must be O(N), not O(N*depth): probes={single_probes}"
        );
        // Re-populate b1 and do a multi-root batch purge of BOTH b1 and b2 (162 deep open dirs).
        for d in &all_dirs {
            tree.open.insert(d.clone());
            tree.lists.insert(d.clone(), list(d));
        }
        tree.lay_out();
        let before_multi = PURGE_SCANS.with(|c| c.get());
        tree.purge_subtrees(&HashSet::from([heads[0].clone(), heads[1].clone()]));
        let multi_probes = PURGE_SCANS.with(|c| c.get()) - before_multi;
        assert!(tree.open.is_empty() && tree.lists.len() == 1);
        assert!(
            multi_probes <= 12 * all_dirs.len(),
            "multi-root deep purge must be O(N), not O(N*depth): probes={multi_probes}, nodes={}",
            all_dirs.len()
        );
        let _ = fs::remove_dir_all(&root_chain);
    }

    #[test]
    fn purged_child_retires_waiter_immediately() {
        let root = temp("frn-retire");
        let dir_b = root.join("B");
        fs::create_dir_all(&dir_b).unwrap();
        fs::write(dir_b.join("f.txt"), "x").unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        tree.open(tree.row_index(&dir_b).unwrap());
        idle(&mut tree);

        // Delete B, put BOTH `root` and `B` in `reading` & `asked`, and deliver ONLY `root`'s reply (without B).
        fs::remove_dir_all(&dir_b).unwrap();
        let fresh_root = list(&root);
        tree.reading.insert(root.clone(), 901);
        tree.reading.insert(dir_b.clone(), 902);
        post(&tree.reads.0, TreeUpdate::Read((root.clone(), 901, ReadOutcome::Listed(Box::new(fresh_root)))));

        let start = Instant::now();
        let changed = tree.settle_until(vec![root.clone(), dir_b.clone()], false, start + Duration::from_secs(5));
        let elapsed = start.elapsed();
        assert!(changed);
        assert!(!tree.reading.contains_key(&dir_b), "purged B invalidated from reading");
        assert!(
            elapsed < Duration::from_millis(500),
            "purged waiter retired immediately instead of stalling: {elapsed:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(feature = "git")]
    #[test]
    fn pick_rows_dedups_shared_ancestors_before_allocating() {
        let root = temp("frn-pick-dedup");
        fs::create_dir_all(&root).unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        tree.toggle_pick();
        let base = root.join("a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q/r/s/t");
        let mut leaves: Vec<(PathBuf, bool)> = (0..100).map(|i| (base.join(format!("f{i:03}.rs")), false)).collect();
        // Also include a deleted file at the exact same path as ancestor directory `a/b` to verify kind distinction.
        leaves.push((root.join("a/b"), true));
        tree.pick_rows(leaves);
        // 20 ancestor dirs + 100 leaf files + 1 deleted file at `a/b` = 121 distinct rows.
        assert_eq!(tree.rows.len(), 121);
        let cap = match &tree.rows {
            Rows::Normal(v) => v.capacity(),
            Rows::Filtered(_) => unreachable!(),
        };
        assert!(cap <= 512, "shared ancestors deduplicated before allocation: cap={cap}");
        let ab = root.join("a/b");
        assert!(tree.rows.iter().any(|r| r.path() == ab && r.dir), "dir entry at a/b present");
        assert!(tree.rows.iter().any(|r| r.path() == ab && !r.dir), "file entry at a/b kept distinct from dir");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn active_search_quarantines_disagreeing_child_without_pruning_subtrees() {
        let root = temp("frn-search-quarantine");
        let (dir_a, dir_b, alias) = (root.join("dir_a"), root.join("dir_b"), root.join("alias"));
        let sub_b = dir_b.join("sub_b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&sub_b).unwrap();
        fs::write(dir_a.join("a.txt"), "a").unwrap();
        fs::write(dir_b.join("keep.txt"), "k").unwrap();
        fs::write(sub_b.join("leaf.txt"), "b").unwrap();
        std::os::unix::fs::symlink(&dir_b, &alias).unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        tree.open(tree.row_index(&alias).unwrap());
        idle(&mut tree);
        let alias_sub_b = alias.join("sub_b");
        tree.open(tree.row_index(&alias_sub_b).unwrap());
        idle(&mut tree);
        assert!(tree.open.contains(&alias_sub_b) && tree.lists.contains_key(&alias_sub_b));

        // Activate recursive search so `self.search.is_some()`.
        tree.select_root();
        tree.set_filter("leaf".into());
        crate::tests::wait_filter(&mut tree);

        // Retarget `alias` to `dir_a` and deliver a newer-gen disagreeing child reply while `root` still has `dir_b`.
        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&dir_a, &alias).unwrap();
        let fresh_a = list(&alias);
        let next_gen = tree.read_gen.wrapping_add(5).max(10);
        tree.read_gen = next_gen;
        tree.reading.insert(alias.clone(), next_gen);
        assert!(tree.take(TreeUpdate::Read((alias.clone(), next_gen, ReadOutcome::Listed(Box::new(fresh_a))))));

        // Normal tree `lists[alias]` MUST stay quarantined (NO overwrite, NO subtree pruning of `alias_sub_b`)!
        assert_eq!(tree.lists[&alias].key, None, "quarantined normal key cleared pending parent reconciliation");
        assert!(!tree.lists[&alias].rows.iter().any(|r| r.name == "a.txt"), "normal rows not overwritten");
        assert!(tree.open.contains(&alias_sub_b) && tree.lists.contains_key(&alias_sub_b), "live sub_b NOT pruned");
        assert!(tree.dirty.contains(&root) && tree.stale.contains(&root), "parent queued for reconciliation");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reveal_opened_compact_split_at_deadline_preserves_want_and_defers_layout() {
        let root = temp("frn-reveal-deadline");
        let (ca, cb) = (root.join("ca"), root.join("ca/cb"));
        fs::create_dir_all(&cb).unwrap();
        let leaf = cb.join("leaf.txt");
        fs::write(&leaf, "leaf\n").unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        tree.open(tree.row_index(&cb).unwrap());
        idle(&mut tree);
        let keys = tree.listed(&leaf);

        // Split compact chain `ca/cb` -> `ca` on disk, then force `settle` to cross deadline right after `take_with_dir`.
        fs::write(ca.join("sib.txt"), "split\n").unwrap();
        AFTER_TAKE.with(|c| c.set(Some(crate::slow::WAIT + Duration::from_millis(30))));
        let before_layouts = LAYOUT_RUNS.with(|c| c.get());
        tree.reveal_opened(&leaf, keys, None);
        let layouts_during = LAYOUT_RUNS.with(|c| c.get()) - before_layouts;
        assert_eq!(layouts_during, 0, "reveal_opened did not lay out or re-enter reveal() past deadline");
        assert!(tree.layout_pending, "deferred layout recorded");
        assert_eq!(tree.want.as_deref(), Some(leaf.as_path()), "want retained across deferred split layout");
        assert!(tree.open.contains(&ca) && tree.open.contains(&cb), "ancestors queued open");

        // Next `poll()` runs the deferred layout and converges selection onto `leaf`.
        tree.poll();
        idle(&mut tree);
        assert!(!tree.layout_pending);
        assert_eq!(tree.selected().map(|r| r.path()), Some(leaf.clone()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn compact_split_invalidates_shown_descendants_before_layout() {
        let root = temp("frn-shown-split");
        let (a, ab, abc, abcd) = (root.join("a"), root.join("a/b"), root.join("a/b/c"), root.join("a/b/c/d"));
        fs::create_dir_all(&abcd).unwrap();
        fs::write(ab.join("sib_b.txt"), "b").unwrap();
        fs::write(abc.join("sib_c.txt"), "c").unwrap();
        fs::write(abcd.join("leaf.txt"), "d").unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        tree.open(tree.row_index(&ab).unwrap());
        idle(&mut tree);
        tree.open(tree.row_index(&abc).unwrap());
        idle(&mut tree);
        tree.open(tree.row_index(&abcd).unwrap());
        idle(&mut tree);
        assert!(tree.shown.contains(&ab) && tree.shown.contains(&abc) && tree.shown.contains(&abcd));

        // Add sibling in `a` so `a/b` splits into collapsed `a`; deliver `root` then queued `abc` BEFORE `lay_out()`.
        fs::write(a.join("split.txt"), "s").unwrap();
        let split_root = list(&root);
        let fresh_abc = list(&abc);
        tree.reading.insert(root.clone(), 601);
        tree.reading.insert(abc.clone(), 602);
        assert!(tree.take(TreeUpdate::Read((root.clone(), 601, ReadOutcome::Listed(Box::new(split_root))))));
        assert!(!tree.shown.contains(&ab) && !tree.shown.contains(&abc) && !tree.shown.contains(&abcd));
        assert!(!tree.is_shown_live(&abc), "split descendant is NOT live under collapsed a");
        // Queued reply for `abc` arriving before `lay_out()` drops `abc`'s listing without erasing remembered `open`!
        assert!(!tree.take(TreeUpdate::Read((abc.clone(), 602, ReadOutcome::Listed(Box::new(fresh_abc))))));
        assert!(!tree.lists.contains_key(&abc), "unshown split descendant listing dropped");
        assert!(tree.open.contains(&abc) && tree.open.contains(&abcd), "remembered expansion preserved");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn idle_poll_does_not_spin_layout_when_failed_ancestor_retains_want() {
        let root = temp("frn-idle-poll");
        let dir_a = root.join("A");
        fs::create_dir_all(&dir_a).unwrap();
        let leaf = dir_a.join("leaf.txt");
        fs::write(&leaf, "x").unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        tree.open(tree.row_index(&dir_a).unwrap());
        idle(&mut tree);
        // Mark `A` failed & stale while `want` targets `A/leaf.txt` and `reading` is empty.
        tree.lists.get_mut(&dir_a).unwrap().failed = true;
        tree.failed = 1;
        tree.stale.insert(dir_a.clone());
        tree.want = Some(leaf);
        assert!(tree.reading.is_empty());

        let before = LAYOUT_RUNS.with(|c| c.get());
        for _ in 0..10 {
            assert_eq!(tree.poll(), None);
        }
        assert_eq!(LAYOUT_RUNS.with(|c| c.get()), before, "idle poll ran zero layouts with failed ancestor want");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn row_display_name_caches_sanitized_text_and_tracks_compaction() {
        let plain = Row::new(PathBuf::from("/tmp/main.rs"), "main.rs".into(), false, None);
        assert!(plain.cleaned().is_none(), "printable ASCII row needs no extra cleaned allocation");
        assert_eq!(plain.display_name().as_ptr(), plain.name.as_ptr());

        let dirty_name = "a\x1b[31m\t\u{202e}b.txt";
        let dirty = Row::new(PathBuf::from("/tmp/x"), dirty_name.into(), false, None);
        assert!(dirty.cleaned().is_some());
        assert_eq!(dirty.display_name(), crate::text::clean(dirty_name));

        let root = temp("frn-clean-compact");
        let chain = root.join("dir\t1").join("sub\x1b[31m2");
        fs::create_dir_all(&chain).unwrap();
        let mut tree = Tree::new(root.clone());
        idle(&mut tree);
        let row = tree.rows.iter().find(|r| r.path() == chain).expect("compacted row");
        assert!(row.name.contains('/'));
        assert_eq!(row.display_name(), crate::text::clean(&row.name));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn row_data_shares_parent_path_and_matches_full_path_semantics() {
        assert!(
            std::mem::size_of::<RowData>() <= 128,
            "RowData grew unexpectedly: {} bytes",
            std::mem::size_of::<RowData>()
        );
        let root = temp("frn-s6-shared-parent");
        fs::create_dir_all(root.join("solo/deep")).unwrap();
        fs::write(root.join("alpha.txt"), "1").unwrap();
        fs::write(root.join("beta.txt"), "2").unwrap();
        let list = list(&root);
        assert_eq!(list.rows.len(), 3);
        let files: Vec<&Row> = list.rows.iter().filter(|r| !r.dir).collect();
        assert_eq!(files.len(), 2);
        assert!(
            Arc::ptr_eq(&files[0].parent, &files[1].parent),
            "siblings in one listing must share a single Arc<DirMeta>"
        );
        assert!(files[0].raw_leaf().is_none(), "UTF-8 file row needs no separate raw_leaf allocation");
        for r in list.rows.iter() {
            let full = r.path();
            assert!(r.path_eq(&full));
            assert!(!r.path_eq(&root));
            assert!(r.starts_with_path(&root));
            assert!(r.starts_with_path(&full));
            assert_eq!(r.parent_dir(), full.parent());
            assert_eq!(r.file_name(), full.file_name());
            assert_eq!(r.strip_prefix_path(&root), full.strip_prefix(&root).ok().map(Path::to_path_buf));
        }
        let _ = fs::remove_dir_all(&root);
    }
}
