//! The state of frn and its key and mouse input.
#[cfg(feature = "git")]
use crate::buffer::fresh_id;
use crate::buffer::{Buffer, Kind, Matches, Pos};
use crate::clip::{self, Clip};
#[cfg(feature = "git-write")]
use crate::commit::Commit;
use crate::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent};
#[cfg(feature = "extras")]
use crate::event::{MouseButton, MouseEventKind};
use crate::git::{Git, Tag};
#[cfg(feature = "git")]
use crate::git::{Gut, LOG, Pin};
use crate::pathbar::{self, Bar};
use crate::preview::{self, Content, MAX_BYTES, MAX_LINES, PREVIEW_BYTES};
#[cfg(feature = "git-write")]
use crate::push::FRESH;
use crate::slow::{self, OneRx};
use crate::syntax::Syntax;
use crate::text::Wraps;
use crate::trash;
use crate::tree::{self, Key, Tree};
use crate::writelock::{self, Own};
use std::collections::VecDeque;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

mod boundary;
mod check;
mod external;
mod fileops;
#[cfg(feature = "git")]
mod gitui;
#[cfg(not(feature = "git"))]
#[path = "app/gitui_stub.rs"]
mod gitui;
mod keys;
mod mouse;
mod open;
mod root;
mod save;
mod view;

pub use crate::fsio::*;
pub(crate) use boundary::*;
#[cfg(all(test, feature = "desktop"))]
pub(crate) use external::*;
pub use fileops::*;
#[cfg(feature = "git")]
pub use gitui::*;
#[cfg(test)]
pub(crate) use open::read_at_for_test;
use open::*;
pub(crate) use save::*;

pub const START_TREE: u16 = 30;

const MIN_TREE: u16 = 12;

#[cfg(feature = "extras")]
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// Git runs on each tree refresh, after each save and every 5 seconds while active, backing off to 60 s idle.
#[cfg(feature = "git")]
pub const GIT_EVERY: Duration = Duration::from_secs(5);

/// Backed-off git poll interval when focused and idle with no changes.
#[cfg(feature = "git")]
pub const GIT_IDLE: Duration = Duration::from_secs(60);

/// Trailing debounce for git status refreshes triggered by content-only watch events.
#[cfg(feature = "git")]
pub const GIT_DEBOUNCE: Duration = Duration::from_millis(300);

/// The wait after a git run that could not start git.
#[cfg(feature = "git")]
pub const GIT_RETRY: Duration = Duration::from_secs(60);

/// Lines of context kept above and below the cursor when scrolling in the edit pane.
const SCROLLOFF: usize = 2;

/// Sync wait budget for live preview reads during tree navigation: warm local files finish within 2 ms on the same
/// frame while cold or slow-mount files never stall scrolling.
const PREVIEW_WAIT: Duration = if cfg!(test) { slow::WAIT } else { Duration::from_millis(2) };

/// Grace period before replacing the previous preview with `loading` during a slow file read.
const LOADING_DELAY: Duration = Duration::from_millis(80);

/// Settle delay before emitting OSC 0 window title updates for preview-only tree selection changes.
const TITLE_DEBOUNCE: Duration = Duration::from_millis(250);

#[cfg(feature = "git")]
const GUTTER_WAIT: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Focus {
    Tree,
    Edit,
}

/// The stages of a watch refresh that job control came before. The retries of `App::retry` are
/// owed with them.
#[derive(Clone, Copy, Debug, Default)]
struct OwedFiles {
    /// A git run.
    git: bool,
    /// The reload of the shown file.
    view: bool,
    /// The check of the open file.
    doc: bool,
}

/// A newly requested preview that has not completed within `PREVIEW_WAIT`, kept off-screen until ready or `LOADING_DELAY`.
struct PendingView {
    path: PathBuf,
    rx: OneRx<Loaded>,
    started: Instant,
}

/// The read-only preview of the selected file.
pub struct View {
    pub path: PathBuf,
    pub content: Content,
    pub scroll: usize,
    /// The first row that shows of the top line, when the line wraps to more rows than the pane.
    pub row: usize,
    pub wraps: Wraps,
    pub syntax: Syntax,
    /// The stamp and containment state of the file before the read, so content or outside-tree changes show again.
    stamp: PreviewStamp,
    /// The read of the file on a thread. The thread sends `None` when the stamp did not change.
    job: Option<OneRx<Loaded>>,
}

/// Minimum visible dwell before a confirmation key (`Enter`, `d`, `s`) can approve a destructive prompt.
pub(crate) const PROMPT_DWELL: Duration = Duration::from_millis(200);

type PreviewStamp = (Option<Stamp>, Option<PathBuf>, u64);

type DocCheckState = (Option<(bool, u64, Option<Stamp>, Option<PathBuf>, u64)>, Option<(String, Tone)>);

type Loaded = Option<(PreviewStamp, Content)>;

/// What an open reads besides the text: the stamp, the ids of the file and of its folder, its key, non-link parent key,
/// the pinned `O_PATH` leaf descriptor held through `reveal_opened` so inode reuse cannot spoof verification, the
/// canonical resolved target path, hard-link count, and `(kernel_outside, boundary_replaced)` from `beneath()`.
type Opened = (
    Option<Stamp>,
    (Option<Id>, Option<Id>),
    Option<Key>,
    Option<Key>,
    Option<fs::File>,
    Option<PathBuf>,
    u64,
    bool,
    bool,
);

type Reloaded = (String, Option<Key>, Option<PathBuf>, u64, bool, bool);

/// The last flag is false when Esc or a new text in the bar dropped the move.
/// The most characters of a selection that Ctrl-F takes as its first text.
pub const SEED: usize = 256;

type GoFound = (PathBuf, bool, Option<RootPin>);

type Going = (String, OneRx<Result<GoFound, StartErr>>, bool, Option<Pos>);

/// The end of a file action, which runs on the UI thread when the result comes.
type Done = Box<dyn FnOnce(&mut App) + Send>;

/// The stamps of the renamed open file from before and after the rename.
type Moved = Option<(Stamp, Stamp)>;

/// `(boundary_pin, approved_outside_target, boundary_ver)` for write-time `beneath()` containment checks.
type LinkGuard = (Option<RootPin>, Option<PathBuf>, u64);

/// A save as at its key: the file, the text, the disk that it expects, S on the overwrite prompt (the file that the
/// prompt named and what frn saw there), what comes after it, the open of its file, the buffer identity +
/// edit generation at the time of the key, and `LinkGuard` for write-time symlink containment recheck.
type Save = (PathBuf, String, Disk, Option<(PathBuf, Disk)>, Then, u64, (u64, u64), LinkGuard);

/// The end of a save: what frn then knows of the file and a note (its text, and true for a recovery note that a quit
/// shows again), the key of the file that it wrote and its full path, or a conflict with the full
/// path that S writes and what frn saw there.
pub type Wrote = Result<(Disk, Option<(String, bool)>, Option<Key>, PathBuf), (PathBuf, Disk)>;

/// The open file at the key of a tree action, when it is the item or inside it: the number of its open, its path and
/// its key.
type Cap = (u64, PathBuf, Key);

/// The item that Ctrl-X marked to move, with the keys of its folder and of the item as frn listed them.
type Cut = (PathBuf, Option<(Key, Key)>);

/// The last move or rename in the tree, which Ctrl-Z there takes back: the path before and the path now, the keys of
/// the folder that holds the item now and of the item, and for a move the key of the folder that held it before.
pub struct LastMove {
    from: PathBuf,
    to: PathBuf,
    ids: (Key, Key),
    back: Option<Key>,
}

/// The open file after a move: its `Cap`, its stamps before and after, the ids of its folder before and after, and its
/// real path.
type Follow = Option<(Cap, Moved, (Id, Id), Option<PathBuf>)>;

/// A press on a tree row: the item and what frn listed of it, the screen row and side of the pointer, and whether the
/// release opens or closes the folder. A drag to another row makes it a move into the folder `dst`, which had the key
/// `dst_key` when the drag showed it.
#[cfg(feature = "extras")]
pub struct TreeDrag {
    pub src: PathBuf,
    listed: Option<(Key, Key)>,
    at: (u16, bool),
    toggle: bool,
    pub active: bool,
    pub dst: Option<PathBuf>,
    dst_key: Option<Key>,
}

/// Ends the state of a file action that gave no result.
enum Lost {
    Open,
    Save(PathBuf, u64),
    Check,
    None,
}

/// What frn knows of the file on disk: its stamp, the hash of its bytes, and the ids of the file and of its folder.
/// An id that frn does not know is not checked. The hash is `None` when frn did not read the whole text: the file
/// is missing, cannot be read, is not text or is too big, or it changed during the read.
pub type Disk = (Option<Stamp>, Option<u64>, Option<Id>, Option<Id>);

/// The open file. Its edits stay in memory while the tree selection moves.
pub struct Doc {
    pub path: PathBuf,
    pub buf: Buffer,
    /// The top line and its first row that shows: the pane scrolls by screen rows, also inside a long line.
    pub top: usize,
    pub row: usize,
    /// The file on disk that the text came from or went to.
    disk: Disk,
    /// The stamp that the last tick saw, so each change on disk is handled once.
    seen: Option<Stamp>,
    /// The file on disk is not the text: it changed while the text had unsaved edits, or it cannot be read again.
    pub changed: bool,
    /// True after a save failure until a subsequent save succeeds, driving a lasting red `not saved` status span.
    pub save_failed: bool,
    pub syntax: Syntax,
    /// The number of the open that read the file, so a late result for an earlier open of it is dropped.
    open: u64,
    /// The saves of this open that ended, so a check that started before a save is dropped.
    saves: u64,
    /// F8: a reload puts the cursor at the end, and the end shows.
    pub follow: bool,
    /// The file that the text came from or went to, through links.
    key: Option<Key>,
    /// Last applicable folder boundary for this document, updated while `path` is under `tree.root` and retained
    /// unchanged if navigation moves to an unrelated root.
    boundary_root: PathBuf,
    boundary_pin: Option<RootPin>,
    boundary_ver: u64,
    boundary_no_symlinks: bool,
    boundary_rejected: bool,
    boundary_up_from: Option<Arc<fs::File>>,
    boundary_job: Option<OneRx<ResolveDir>>,
    boundary_retry: Option<Instant>,
    /// Canonical resolved target path of this file on disk (used to recompute containment on root changes).
    pub real_target: Option<PathBuf>,
    /// True when kernel `beneath()` rejected containment even if string prefixes matched across mounts or namespaces.
    kernel_outside: bool,
    /// Canonical target when this path resolves outside its containment boundary via a leaf or parent symlink.
    pub out_link: Option<PathBuf>,
    /// Hard-link count observed when opened or reloaded (`> 1` warns in status bar).
    pub links: u64,
    /// `(doc_path, approved_real_target)` confirmed by the user for saving through an out-of-tree symlink.
    link_confirmed: Option<(PathBuf, PathBuf)>,
}

impl Doc {
    /// True for a new file that is not on the disk yet: no open, reload or save gave the hash of its bytes.
    fn uncreated(&self) -> bool {
        self.disk.1.is_none()
    }

    #[cfg(test)]
    pub fn disk_dir(&self) -> Option<Id> {
        self.disk.3
    }
}

/// Where a file opens: the cursor, and the scroll of Ctrl-O. With no scroll, the cursor line is the top row.
pub type Place = (Pos, Option<(usize, usize)>);

/// Strict project-search open request carried across any `Prompt::Unsaved` confirmation.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchOpen {
    pub path: PathBuf,
    pub rel: PathBuf,
    pub(crate) pin: RootPin,
    pub root_gen: u64,
    pub root_ver: u64,
    pub place: Place,
}

/// What happens after the answer to a prompt.
#[derive(Clone, Debug, PartialEq)]
pub enum Then {
    Stay,
    /// The file to open, and the place of a path bar `path:line` or of Ctrl-O.
    /// A file to open, with the key of the file that Ctrl-N made.
    Open(PathBuf, Option<Place>, Option<Key>),
    /// Strict contained open from project-wide search (`Ctrl-Shift-F` / `Alt-/`).
    SearchOpen(Box<SearchOpen>),
    /// A file to open from Alt-G. The tree does not reveal it.
    Pick(PathBuf),
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Prompt {
    /// S saves, D discards, Esc cancels.
    Unsaved(Then),
    /// The file changed on disk: S saves over it, Esc cancels. The path is the file that S writes, and S saves
    /// only while the file and its folder are as the prompt saw them.
    Overwrite(Then, PathBuf, Disk),
    /// First save through a leaf or parent symlink whose target lies outside the folder boundary: `(then, doc_path,
    /// displayed_target, pending_force)`. S saves only if the open document still targets `displayed_target`; Esc
    /// cancels.
    LinkSave(Then, PathBuf, PathBuf, Option<(PathBuf, Disk)>),
    /// Enter moves the item to the trash, Esc cancels.
    Delete(PathBuf, Option<(Key, Key)>),
}

/// The find or go-to-line field of the open file.
pub enum Seek {
    /// Ctrl-F: the place where the search started, the matches, and the selected match.
    Find { from: Pos, found: Matches, at: usize },
    /// Ctrl-G.
    Line,
}

/// A name typed in the tree: a new item in a folder, or a new name for an item.
/// Each holds what frn listed: the key of the folder, or the keys of the folder and of the item.
pub enum Naming {
    New(PathBuf, Option<Key>),
    Rename(PathBuf, Option<(Key, Key)>),
}

/// Follow-up action after committing a name field with Enter, Up, Down or Ctrl-Right.
enum AfterName {
    Stay,
    Root,
    Neighbor { path: PathBuf, delta: isize },
    Step(isize),
    Clamp,
    Edit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Bad,
    /// Green, and the first n characters are the name of an item, shown grey.
    Named(usize),
    /// A copy: yellow, so that it does not look like a save. The first n characters are grey.
    Copied(usize),
}

/// Where the last draw put the text rows: (line, first char, end char, last row of the line).
#[derive(Default)]
#[cfg_attr(not(feature = "extras"), allow(dead_code))]
pub struct Layout {
    pub x: u16,
    pub y: u16,
    pub w: usize,
    pub h: usize,
    pub rows: Vec<(usize, usize, usize, bool)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "git-write"), allow(dead_code))]
pub enum FieldKind {
    Path,
    Rename,
    New,
    Seek,
    Search,
    Commit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldRect {
    pub kind: FieldKind,
    pub y: u16,
    pub x: u16,
    pub max_x: u16,
}

impl FieldRect {
    #[cfg(feature = "extras")]
    pub fn contains(self, col: u16, row: u16) -> bool {
        row == self.y && col >= self.x && col < self.max_x
    }
}

/// A Ctrl-F, a Ctrl-G or a click on the preview that started a slow open. It is done when the file opens.
enum Replay {
    Seek(bool),
    #[cfg(feature = "extras")]
    Click(u16, u16, Layout, bool),
}

/// A held quit: its last Ctrl-Q, and the revision of the text that a Save or Discard choice was made on.
#[cfg(feature = "git-write")]
type Latch = (Option<Instant>, Option<(u64, u64)>);

pub struct App {
    pub tree: Tree,
    pub view: Option<View>,
    pub doc: Option<Doc>,
    pub focus: Focus,
    pub prompt: Option<Prompt>,
    /// Monotonic time when a frame showing the active prompt was first drawn and flushed.
    pub prompt_seen_at: Option<Instant>,
    /// True while the current event batch is still the one that opened `self.prompt`.
    pub prompt_batch: bool,
    /// Pinned folder boundary for `self.tree.root`, resolved off the UI thread.
    root_pin: Option<RootPin>,
    /// True when `self.tree.root` must resolve without symlink traversal (`RESOLVE_NO_SYMLINKS`) on retry.
    root_no_symlinks: bool,
    /// True once `self.tree.root` failed permanently so background retries stop spinning.
    root_rejected: bool,
    /// Generation counter for `root_pin` so stale background resolve completions are discarded.
    root_gen: u64,
    /// Monotonic verification generation allocator shared by `root_ver` and `Doc::boundary_ver`.
    ver_seq: u64,
    root_ver: u64,
    /// In-flight off-thread pinning of `self.tree.root`.
    root_job: Option<(u64, OneRx<ResolveDir>)>,
    /// Optional child fd carried into `Alt-Up` retries so `openat(child, "..")` detects parent replacement.
    root_up_from: Option<Arc<fs::File>>,
    /// Scheduled retry time after transient root-pin failure.
    root_retry: Option<Instant>,
    /// The path bar, while it is open.
    pub bar: Option<Bar>,
    /// The name field of Ctrl-N or F2, while it is open.
    pub naming: Option<(Naming, Bar)>,
    /// The field of Ctrl-F or Ctrl-G, while it is open.
    pub seek: Option<(Seek, Bar)>,
    /// Project-wide text search overlay (Ctrl-Shift-F or Alt-/), while it is open.
    pub psearch: Option<crate::search::ProjectSearch>,
    /// Per-`App` single-worker pool backing `psearch` across rapid edits and reopen cycles.
    pub(crate) search_pool: crate::search::SearchPool,
    /// The scroll of the F1 help, while it shows.
    pub help: Option<usize>,
    /// A drag in the help: its start and its end, as (row, column) in the help rows.
    pub help_sel: Option<[(usize, usize); 2]>,
    /// Cached wrapped F1 help rows keyed by `(pane_width, Theme)`.
    pub(crate) help_cache: crate::ui::HelpCache,
    /// Opt-in user keys from `~/.config/frn/keys`, empty by default.
    pub keymap: crate::keymap::KeyMap,
    /// The file that Ctrl-O opens again, at its cursor and scroll.
    prev: Option<(PathBuf, Place)>,
    pub git: Git,
    #[cfg(feature = "git")]
    git_at: Instant,
    /// Current focused git poll interval (`GIT_EVERY` when active, backed off to `GIT_IDLE` when unchanged).
    #[cfg(feature = "git")]
    git_interval: Duration,
    /// Debounced git refresh deadline for content-only watch events.
    #[cfg(feature = "git")]
    git_debounce: Option<Instant>,
    pub msg: Option<(String, Tone)>,
    /// When the notice of a mouse copy goes away.
    pub msg_until: Option<Instant>,
    pub tree_width: u16,
    /// True once the user has manually dragged the tree/editor divider, locking `tree_width` across resizes.
    tree_width_custom: bool,
    /// The terminal size at the last draw. Mouse input uses it to find the panes.
    pub size: (u16, u16),
    pub layout: Layout,
    /// The text width and height of the last draw of the open file. The preview has its own.
    pub doc_size: (usize, usize),
    pub quit: bool,
    /// Ctrl-Q warned that a save runs, so the next key Ctrl-Q quits.
    quitting: bool,
    /// The last note that names a copy of the old file or the place of the saved text. The next quit request shows it
    /// again and does not quit.
    kept: Option<String>,
    /// The text of an Enter in the path bar, and the read of its path on a thread.
    pub going: Option<Going>,
    /// The end of the wait of the last path bar Enter, for both reads of a `path:line`.
    go_until: Instant,
    /// The file that opens when its read ends. A newer open takes its place.
    pub opening: Option<PathBuf>,
    /// The number of the last open, and that of the last open from Alt-G.
    opens: u64,
    pick_open: u64,
    /// A Ctrl-N Up or Down whose new row has not shown yet: the made path, the step and the number of the open.
    pending_create_step: Option<(PathBuf, isize, u64)>,
    /// The Trash of Delete. A test sets its own, so no test moves an item to the Trash of the user.
    pub trash: Option<PathBuf>,
    replay: Option<Replay>,
    /// `Some` while a save runs, with the saves that wait for it in order.
    saving: Option<VecDeque<Save>>,
    /// The gate for the writes in place of the saves (`write_file_in`).
    in_place: Arc<AtomicUsize>,
    /// The file whose once-a-second check runs.
    checking: Option<PathBuf>,
    /// In-flight background check of the open file; polled separately so unchanged checks cause zero redraws.
    doc_check: Option<OneRx<Done>>,
    /// While draining a burst of queued input events, defer preview reads until the burst settles.
    defer_preview: bool,
    preview_pending: bool,
    /// In-flight preview load kept off-screen during `LOADING_DELAY` so scrolling does not flash `loading`.
    pending_view: Option<PendingView>,
    /// Per-instance generation counter so superseded navigation preview jobs skip disk I/O.
    view_gen: Arc<AtomicU64>,
    /// Settle deadline before emitting an OSC 0 title change for preview-only navigation.
    preview_title_at: Option<Instant>,
    /// The preview path and the open file (path, open) that an event found busy. Each is checked once more after the
    /// running read or check ends.
    again: (Option<PathBuf>, Option<(PathBuf, u64)>),
    /// The stages of a watch refresh that job control came before (`owed_files`).
    owed: Option<OwedFiles>,
    /// The file actions whose results have not come.
    acts: Vec<(OneRx<Done>, Lost)>,
    /// The last copied text. Paste uses it when no system clipboard can be read.
    pub clip: String,
    pub field_rect: Option<FieldRect>,
    drag: bool,
    select_drag: bool,
    bar_drag: Option<FieldKind>,
    #[cfg_attr(not(feature = "extras"), allow(dead_code))]
    pub(crate) last_click: Option<(Instant, PathBuf)>,
    #[cfg_attr(not(feature = "extras"), allow(dead_code))]
    last_text_click: Option<(Instant, Pos)>,
    last_bar_click: Option<(Instant, FieldKind, u16, u8)>,
    /// The buffer id and edit generation that the gutter saw last, and when they changed.
    #[cfg(feature = "git")]
    gut_seen: [(Option<(u64, u64)>, Instant); 2],
    /// Armed lazily on first `F6` / `Alt-.` / `Alt-,` hunk jump so editing never spawns hidden HEAD gutter jobs.
    #[cfg(feature = "git")]
    gutter_armed: bool,
    /// Deferred first hunk jump while lazy `F6` gutter diff computes.
    #[cfg(feature = "git")]
    pending_jump: Option<bool>,
    #[cfg(feature = "git")]
    pub diff: Option<DiffView>,
    /// The Alt-C commit bar.
    #[cfg(feature = "git-write")]
    pub commit: Option<Commit>,
    #[cfg(feature = "git-write")]
    pub push: Option<crate::push::Bar>,
    /// A quit held for the reap of a commit write or asked push.
    #[cfg(feature = "git-write")]
    latch: Option<Latch>,
    /// Ctrl-L opened the root field, and no other key or click came after it: Alt-C takes the root.
    chord: bool,
    /// The item that Ctrl-X marked, until Ctrl-V moves it, Esc drops it or the root changes.
    pub cut: Option<Cut>,
    /// Until Ctrl-Z takes it back, another move or rename replaces it, the root changes or the item goes to the Trash.
    pub last_move: Option<LastMove>,
    #[cfg(feature = "extras")]
    pub tree_drag: Option<TreeDrag>,
}

/// The tree width: at least 12 columns and at most 60% of the screen.
pub fn clamp_tree(width: u16, want: u16) -> u16 {
    let max = (u32::from(width) * 3 / 5) as u16;
    if max < MIN_TREE { width / 2 } else { want.clamp(MIN_TREE, max) }
}

impl App {
    #[cfg(test)]
    pub fn new(root: PathBuf) -> Self {
        Self::new_at(root, None)
    }

    /// Starts frn in `root`, optionally opening `file` straight into the editor at an initial cursor position.
    #[cfg(test)]
    pub fn new_at(root: PathBuf, open: Option<(PathBuf, Option<Pos>)>) -> Self {
        Self::new_at_verified(root, None, false, open, false)
    }

    /// Starts frn in `root` with an optional pre-verified startup `RootPin`, enforcing `no_symlinks` from frame 1
    /// without discarding startup verification into a symlink-allowing re-lookup. `new` opens a file that is not on the
    /// disk yet.
    pub(crate) fn new_at_verified(
        root: PathBuf,
        pin: Option<RootPin>,
        no_symlinks: bool,
        open: Option<(PathBuf, Option<Pos>)>,
        new: bool,
    ) -> Self {
        let start = Instant::now();
        let mut app = Self {
            tree: Tree::new(root),
            view: None,
            doc: None,
            focus: Focus::Tree,
            prompt: None,
            prompt_seen_at: None,
            prompt_batch: false,
            root_pin: None,
            root_no_symlinks: no_symlinks,
            root_rejected: false,
            root_gen: 0,
            ver_seq: 1,
            root_ver: 1,
            root_job: None,
            root_up_from: None,
            root_retry: None,
            bar: None,
            naming: None,
            seek: None,
            psearch: None,
            search_pool: crate::search::SearchPool::new(),
            help: None,
            help_sel: None,
            help_cache: None,
            keymap: Default::default(),
            prev: None,
            git: Git::default(),
            #[cfg(feature = "git")]
            git_at: Instant::now(),
            #[cfg(feature = "git")]
            git_interval: GIT_EVERY,
            #[cfg(feature = "git")]
            git_debounce: None,
            msg: None,
            msg_until: None,
            tree_width: START_TREE,
            tree_width_custom: false,
            size: (80, 24),
            layout: Layout::default(),
            doc_size: (0, 0),
            quit: false,
            quitting: false,
            kept: None,
            going: None,
            go_until: Instant::now(),
            opening: None,
            opens: 0,
            pick_open: 0,
            pending_create_step: None,
            trash: trash::trash_dir(std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME"))
                .filter(|_| !cfg!(test)),
            replay: None,
            saving: None,
            in_place: Arc::default(),
            checking: None,
            doc_check: None,
            defer_preview: false,
            preview_pending: false,
            pending_view: None,
            view_gen: Arc::new(AtomicU64::new(0)),
            preview_title_at: None,
            again: (None, None),
            owed: None,
            acts: Vec::new(),
            clip: String::new(),
            field_rect: None,
            drag: false,
            select_drag: false,
            bar_drag: None,
            last_click: None,
            last_text_click: None,
            last_bar_click: None,
            #[cfg(feature = "git")]
            gut_seen: [(None, Instant::now()); 2],
            #[cfg(feature = "git")]
            gutter_armed: false,
            #[cfg(feature = "git")]
            pending_jump: None,
            #[cfg(feature = "git")]
            diff: None,
            #[cfg(feature = "git-write")]
            commit: None,
            #[cfg(feature = "git-write")]
            push: None,
            #[cfg(feature = "git-write")]
            latch: None,
            chord: false,
            cut: None,
            last_move: None,
            #[cfg(feature = "extras")]
            tree_drag: None,
        };
        if let Some(pin) = pin.filter(|p| p.real == app.tree.root) {
            app.tree.set_root_pin(Some(Arc::clone(&pin.fd)));
            app.root_pin = Some(pin);
            app.root_no_symlinks = true;
        } else if no_symlinks {
            app.root_rejected = true;
        } else {
            app.resolve_root(slow::WAIT.saturating_sub(start.elapsed()));
        }
        if let Some((file, pos)) = open {
            match new {
                true => app.open_new(file),
                false => app.open(file, pos.map(|p| (p, None)), None),
            }
        } else {
            // The first frame waits WAIT at most in all, so a slow root and a slow first file do not add up
            //. A read that has not ended shows `loading`, and `poll` takes it.
            app.preview_in(slow::WAIT.saturating_sub(start.elapsed()));
            app.preview_title_at = None;
        }
        app.git_run();
        app
    }

    /// How long the main loop may sleep before a state that sends no wake needs a look: the `loading` note of a late
    /// preview, a Ctrl-N step whose tree reads have ended, and the git watchdog. The end of a background call wakes the
    /// loop through `slow::wake_fd` instead.
    pub fn wake_in(&self, now: Instant) -> Option<Duration> {
        let step = (self.pending_create_step.is_some() && !self.tree.busy()).then_some(Duration::ZERO);
        let loading = self.pending_view.as_ref().map(|p| (p.started + LOADING_DELAY).saturating_duration_since(now));
        let git = self.git.watchdog_at().map(|t| t.saturating_duration_since(now));
        let gutter = self.gutter_at().map(|t| t.0.saturating_duration_since(now));
        let root_retry = self.root_retry.map(|t| t.saturating_duration_since(now));
        let doc_retry = self.doc.as_ref().and_then(|d| d.boundary_retry).map(|t| t.saturating_duration_since(now));
        step.into_iter()
            .chain(loading)
            .chain(git)
            .chain(gutter)
            .chain(root_retry)
            .chain(doc_retry)
            .chain(self.tree.scan_wait(now))
            .min()
    }

    /// Opens a confirmation prompt and arms the seen/dwell/batch gate so confirming keys require a later batch
    /// after the frame displaying the prompt has been flushed to the terminal and dwelt for `PROMPT_DWELL`.
    fn set_prompt(&mut self, prompt: Prompt) {
        self.prompt = Some(prompt);
        self.prompt_seen_at = None;
        self.prompt_batch = self.defer_preview;
    }

    /// Starts the 200 ms confirmation dwell clock once a frame displaying the active prompt has been flushed to the
    /// terminal (`drawn == true`). Preserves the first flush timestamp across subsequent redraws.
    pub fn mark_prompt_flushed(&mut self, drawn: bool) {
        if drawn && self.prompt.is_some() {
            self.prompt_seen_at.get_or_insert_with(Instant::now);
        }
    }

    pub fn mark_push_flushed(&mut self, drawn: bool) {
        #[cfg(feature = "git-write")]
        self.push.iter_mut().for_each(|b| b.seen &= drawn);
        #[cfg(not(feature = "git-write"))]
        let _ = drawn;
    }

    pub fn disarm_after_hangup(&mut self) {
        self.prompt_seen_at = None;
        #[cfg(feature = "git-write")]
        {
            self.push = None;
            self.git.push_tell(0, false);
        }
    }

    #[cfg(feature = "git-write")]
    pub(crate) fn has_git_overlay(&self) -> bool {
        self.diff.is_some() || self.commit.is_some() || self.push.is_some()
    }

    #[cfg(all(feature = "git", not(feature = "git-write")))]
    pub(crate) fn has_git_overlay(&self) -> bool {
        self.diff.is_some()
    }

    #[cfg(not(feature = "git"))]
    pub(crate) fn has_git_overlay(&self) -> bool {
        false
    }

    /// True while a text field or full-pane overlay owns keyboard input (matches `keymap::scope` non-tree/editor views).
    #[inline(never)]
    pub(crate) fn modal_open(&self) -> bool {
        self.help.is_some()
            || self.bar.is_some()
            || self.naming.is_some()
            || self.seek.is_some()
            || self.psearch.is_some()
            || self.has_git_overlay()
    }

    pub(crate) fn clear_git_overlays(&mut self) {
        #[cfg(feature = "git")]
        {
            self.diff = None;
        }
        #[cfg(feature = "git-write")]
        {
            self.commit = None;
            self.push = None;
        }
    }

    pub(crate) fn clear_diff_under(&mut self, path: &Path) {
        #[cfg(feature = "git")]
        self.diff.take_if(|d| d.path.starts_with(path));
        #[cfg(not(feature = "git"))]
        let _ = path;
    }

    /// Invalidates the prompt dwell timestamp when frn gives up the terminal screen (e.g. `SIGTSTP`, `SIGSTOP`, or
    /// background/foreground handoff) so suspended time cannot count toward the 200 ms visible dwell floor.
    pub fn clear_prompt_seen(&mut self) {
        self.prompt_seen_at = None;
    }

    /// Takes a finished git run, and gives true when the screen must draw again. A late run says so once.
    #[inline(never)]
    pub(super) fn bad(&mut self, msg: &str) {
        self.msg = Some((msg.to_owned(), Tone::Bad));
    }

    #[inline(never)]
    pub(super) fn bad_s(&mut self, msg: String) {
        self.msg = Some((msg, Tone::Bad));
    }

    #[inline(never)]
    pub(super) fn set_msg(&mut self, msg: String, tone: Tone) {
        self.msg = Some((msg, tone));
    }

    /// For the main loop: takes the slow calls that ended. Returns true when the screen must draw again. Job
    /// control (`job`) goes before the stages of a tree read that ended, as in `refresh_watched`: the step to a new
    /// entry, its preview and the git run stay owed. A quit that a result accepts, or job control, also goes before the
    /// retries at the end, which can start a check of the open file that waits up to `slow::WAIT`, so they stay owed
    /// for a later poll.
    #[inline(never)]
    pub fn poll(&mut self, job: &dyn Fn() -> bool) -> bool {
        let polled = self.tree.poll();
        let tree_changed = polled == Some(true);
        let mut late = job();
        let stepped =
            !late && self.pending_create_step.is_some() && (tree_changed || !self.tree.busy()) && self.pending_step();
        late = late || (stepped && job());
        if tree_changed {
            if !stepped && self.focus == Focus::Tree {
                if late {
                    self.preview_pending = true;
                } else {
                    self.preview();
                    late = job();
                }
            }
            if late {
                self.owed.get_or_insert_default().git = true;
            } else {
                self.git_run_soon();
            }
        }
        // A listing that only the end of Alt-G asked for draws and previews, with no git run.
        _ = (polled == Some(false) && self.focus == Focus::Tree).then(|| self.preview());
        let mut draw = polled.is_some() | stepped;
        if let Some(pending) = self.pending_view.take() {
            match pending.rx.try_recv() {
                Ok(Some((stamp, content))) => {
                    self.view = Some(View::from_loaded(pending.path, 0, stamp, content));
                    self.preview_title_at = Some(crate::slow::deadline(TITLE_DEBOUNCE));
                    draw = true;
                }
                Ok(None) | Err(TryRecvError::Disconnected) => {}
                Err(TryRecvError::Empty) => {
                    if pending.started.elapsed() >= LOADING_DELAY {
                        self.view = Some(View::loading(pending.path, 0, Some(pending.rx)));
                        self.preview_title_at = Some(crate::slow::deadline(TITLE_DEBOUNCE));
                        draw = true;
                    } else {
                        self.pending_view = Some(pending);
                    }
                }
            }
        }
        draw |= self.view.as_mut().is_some_and(|v| v.take(Duration::ZERO));
        draw |= self.bar.as_mut().is_some_and(|b| b.poll(&self.tree.root));
        draw |= self.psearch.as_mut().is_some_and(crate::search::ProjectSearch::poll);
        if let Some((gen_id, rx)) = self.root_job.take() {
            match rx.try_recv() {
                Ok(outcome) if gen_id == self.root_gen => {
                    draw |= self.apply_root_resolve(outcome, true);
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => self.root_job = Some((gen_id, rx)),
                Err(TryRecvError::Disconnected) if gen_id == self.root_gen => {
                    if self.root_pin.is_none() && !self.root_rejected {
                        self.root_retry = Some(crate::slow::deadline(Duration::from_millis(50)));
                    }
                }
                Err(TryRecvError::Disconnected) => {}
            }
        }
        // A lookup whose thread did not start ends with an error, so its note does not stay.
        if let Some((text, rx, live, at)) = &self.going
            && let Some(got) = match rx.try_recv() {
                Ok(got) => Some(got),
                Err(TryRecvError::Disconnected) => {
                    Some(Err(StartErr::Failed(io::Error::other("frn could not start the lookup"))))
                }
                Err(TryRecvError::Empty) => None,
            }
        {
            let (text, live, at) = (text.clone(), *live, *at);
            self.going = None;
            self.went(&text, got, live, at);
            draw = true;
        }
        if let Some(rx) = self.doc_check.take() {
            match rx.try_recv() {
                Ok(done) => {
                    let before = self.doc_check_state();
                    done(self);
                    draw |= self.doc_check_state() != before;
                }
                Err(TryRecvError::Empty) => self.doc_check = Some(rx),
                Err(TryRecvError::Disconnected) => {
                    self.lost(Lost::Check);
                    draw = true;
                }
            }
        }
        if let Some(rx) = self.doc.as_mut().and_then(|d| d.boundary_job.take()) {
            match rx.try_recv() {
                Ok(outcome) => {
                    draw |= self.apply_doc_boundary(outcome);
                }
                Err(TryRecvError::Empty) => {
                    if let Some(doc) = &mut self.doc {
                        doc.boundary_job = Some(rx);
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    if let Some(doc) = &mut self.doc
                        && doc.boundary_pin.is_none()
                        && !doc.boundary_rejected
                    {
                        doc.boundary_retry = Some(crate::slow::deadline(Duration::from_millis(50)));
                    }
                }
            }
        }
        for (rx, lost) in std::mem::take(&mut self.acts) {
            match rx.try_recv() {
                Ok(done) => {
                    done(self);
                    draw = true;
                }
                Err(TryRecvError::Empty) => self.acts.push((rx, lost)),
                Err(TryRecvError::Disconnected) => {
                    self.lost(lost);
                    draw = true;
                }
            }
        }
        if self.quit || job() {
            return draw;
        }
        draw | self.retry()
    }

    /// Tests wait for the view to settle. The main loop wakes as each call finishes.
    #[cfg(all(test, feature = "watch", any(feature = "git", feature = "extras")))]
    pub fn view_busy(&self) -> bool {
        self.pending_view.is_some() || self.view.as_ref().is_some_and(|v| v.job.is_some())
    }

    #[cfg(test)]
    pub fn busy(&self) -> bool {
        let view = self.view.as_ref().is_some_and(|v| v.job.is_some());
        let bar = self.bar.as_ref().is_some_and(Bar::busy);
        let psearch = self.psearch.as_ref().is_some_and(|s| s.running);
        self.pending_create_step.is_some()
            || self.tree.busy()
            || self.going.is_some()
            || self.pending_view.is_some()
            || view
            || bar
            || psearch
            || self.doc_check.is_some()
            || self.root_job.is_some()
            || self.doc.as_ref().is_some_and(|d| d.boundary_job.is_some())
            || !self.acts.is_empty()
    }

    /// Starts a file action on its own thread and returns the result channel.
    /// Uses a boxed closure so callers share one non-generic spawn/channel path instead of monomorphizing per closure.
    #[inline(never)]
    fn start_boxed(key: &Path, f: Box<dyn FnOnce() -> Done + Send>, bg: bool) -> OneRx<Done> {
        let (tx, rx) = slow::once();
        let job = move || tx.send(f());
        if bg {
            slow::spawn_bg(key, job);
        } else {
            slow::spawn(key, job);
        }
        rx
    }

    fn start(key: &Path, f: Box<dyn FnOnce() -> Done + Send>) -> OneRx<Done> {
        Self::start_boxed(key, f, false)
    }

    fn start_bg(key: &Path, f: Box<dyn FnOnce() -> Done + Send>) -> OneRx<Done> {
        Self::start_boxed(key, f, true)
    }

    /// Runs a file action on its own thread. A key waits up to 150 ms for it, so a fast action ends at once, and `poll`
    /// takes a later result. `lost` ends the state of the action if it gives no result.
    #[inline(never)]
    fn act(&mut self, key: &Path, lost: Lost, f: Box<dyn FnOnce() -> Done + Send>) {
        let rx = Self::start_boxed(key, f, false);
        self.act_rx(rx, lost);
    }

    fn act_rx(&mut self, rx: OneRx<Done>, lost: Lost) {
        match rx.recv_timeout(slow::WAIT) {
            Ok(done) => done(self),
            Err(RecvTimeoutError::Timeout) => self.acts.push((rx, lost)),
            Err(RecvTimeoutError::Disconnected) => self.lost(lost),
        }
    }

    /// Appends a quit-retention notice without overwriting an earlier recovery filename.
    fn push_kept(&mut self, note: String) {
        match &mut self.kept {
            Some(existing) if !crate::text::has(existing, &note) => {
                existing.push_str("; ");
                existing.push_str(&note);
            }
            Some(_) => {}
            None => self.kept = Some(note),
        }
    }

    /// A file action that gave no result, because the system started no thread for it.
    /// `lost` ends only the state of that individual action so queued saves for other files stay intact.
    fn lost(&mut self, lost: Lost) {
        match lost {
            Lost::Open => {
                self.opening = None;
                self.bad("cannot start a thread for the file action");
            }
            Lost::Check => {
                self.checking = None;
                self.bad("cannot start a thread for the file action");
            }
            Lost::None => {
                self.bad("cannot start a thread for the file action");
            }
            Lost::Save(path, open) => {
                let mine = if let Some(doc) = self.doc.as_mut().filter(|d| d.path == path && d.open == open) {
                    doc.buf.saved = usize::MAX;
                    doc.save_failed = true;
                    true
                } else {
                    false
                };
                self.quitting = false;
                let msg = format!("cannot save {}: cannot start a thread for the file action", self.rel(&path));
                self.pump_next_save();
                if !mine || self.saving.is_some() {
                    self.push_kept(msg.clone());
                }
                self.bad_s(msg);
            }
        }
    }

    pub fn tree_w(&self) -> u16 {
        let target = if self.tree_width_custom || self.tree_width != START_TREE {
            self.tree_width
        } else {
            START_TREE.min(self.size.0.saturating_mul(2) / 5)
        };
        clamp_tree(self.size.0, target)
    }

    /// True while the open document has `F8` follow mode enabled (used to keep `inotify` active while unfocused).
    pub fn following(&self) -> bool {
        cfg!(feature = "extras") && self.doc.as_ref().is_some_and(|d| d.follow)
    }

    /// True when unfocused `F8` follow must keep the 1 s periodic fallback poll active because the open file has
    /// multiple hard links (`nlink > 1`) that can be appended through an unwatched directory.
    pub fn follow_needs_poll(&self) -> bool {
        cfg!(feature = "extras") && self.doc.as_ref().is_some_and(|d| d.follow && d.links > 1)
    }

    /// The edit pane shows the open file, not a preview.
    pub fn doc_shown(&self) -> bool {
        self.doc.is_some() && self.view.is_none() && self.opening.is_none()
    }

    /// The tree rows on the screen. When the filter or a new name shows, it takes the last row.
    pub fn tree_h(&self) -> usize {
        let h = usize::from(self.size.1.saturating_sub(1));
        let field = !self.tree.filter.is_empty() || matches!(self.naming, Some((Naming::New(..), _)));
        // A prompt takes the bottom row of the screen.
        h.saturating_sub(usize::from(field) + usize::from(self.prompt.is_some()))
    }

    fn root_bar(&self) -> Bar {
        Bar::new(pathbar::shown(&self.tree.root))
    }

    /// The number of text rows in the edit pane (the top row and the status row excluded).
    fn page(&self) -> usize {
        usize::from(self.size.1.saturating_sub(2)).max(1)
    }

    /// A save runs, or waits for one that runs.
    pub fn saving(&self) -> bool {
        self.saving.is_some()
    }

    /// Closes the gate for writes in place when none runs, so no write in place starts after that. True when the gate
    /// is closed, also when it was closed before.
    pub fn close_in_place(&self) -> bool {
        self.in_place.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n & !CLOSED == 0).then_some(CLOSED)).is_ok()
    }

    fn then(&mut self, then: Then) {
        match then {
            Then::Stay => {}
            Then::Open(path, at, want) => self.open(path, at, want),
            Then::SearchOpen(so) => self.open_search(*so),
            Then::Pick(path) => {
                self.pick_open = self.opens + 1;
                self.open(path, None, None);
            }
            Then::Quit => self.quit_req(false, false),
        }
    }

    /// A quit request after a note that names a copy of the old file or the place of the saved text shows that note
    /// again and does not quit. The next quit request goes on as before.
    fn kept_quit(&mut self) -> bool {
        let Some(note) = self.kept.take() else { return false };
        self.bad_s(format!("{note}. Ctrl-Q again continues the quit"));
        true
    }

    /// Clears the notice of a mouse copy when its time is over. True when frn must draw again.
    pub fn expire(&mut self, now: Instant) -> bool {
        let due = self.msg_until.take_if(|t| *t <= now).is_some();
        // A later notice, for example a busy clipboard, stays.
        let copied = due && matches!(self.msg, Some((_, Tone::Copied(_))));
        self.msg = self.msg.take().filter(|_| !copied);
        copied
    }

    /// A quit request: Ctrl-Q (`ctrl_q`) or `Then::Quit`. A commit write or asked push holds it until the reap.
    fn quit_req(&mut self, ctrl_q: bool, quitting: bool) {
        #[cfg(feature = "git-write")]
        if self.git.writing() || self.git.pushing() {
            let ((mut press, rev), now) = (self.latch.unwrap_or_default(), Instant::now());
            // A held Ctrl-Q repeats within `FRESH`, so only a fresh press after the first stops the push.
            self.git.push_tell(0, ctrl_q && press.replace(now).is_some_and(|t| now - t >= FRESH));
            let text = self.doc.as_ref().map(|d| (d.buf.buf_id, d.buf.edit_gen));
            self.latch = Some((press, if ctrl_q { rev } else { text }));
            if self.git.pushing() {
                self.bad("a push runs: frn quits after it. Ctrl-Q again stops it");
            }
            return;
        }
        if self.kept_quit() {
            return;
        }
        match &self.doc {
            // A second Ctrl-Q after the save-running warning quits right away.
            _ if quitting => self.quit = true,
            Some(d) if ctrl_q && d.buf.dirty() => self.set_prompt(Prompt::Unsaved(Then::Quit)),
            _ if self.saving.is_some() => {
                self.quitting = true;
                self.bad("a save runs: Ctrl-Q again quits before it ends");
            }
            _ => self.quit = true,
        }
    }
}
