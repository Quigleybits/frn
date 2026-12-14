use super::*;
use crate::input::{InputEvent, VtParser};
use crate::search::{MAX_MATCHES, MAX_QUERY_BYTES, MAX_SNIPPET_BYTES, RESOLVE_CONTAINED, pin_contained};
use crate::term::LiveBackend;
use std::ffi::{CString, OsString};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::sync::Mutex;

type OpenTraceEntry = ((u64, u64), Vec<(u64, bool)>);

static SEARCH_OPEN_TRACE: Mutex<Vec<OpenTraceEntry>> = Mutex::new(Vec::new());

pub(crate) fn record_search_open(dev: u64, ino: u64, flags: u64, reopened: bool) {
    if let Ok(mut g) = SEARCH_OPEN_TRACE.lock()
        && let Some((_, evs)) = g.iter_mut().find(|(k, _)| *k == (dev, ino))
    {
        evs.push((flags, reopened));
    }
}

struct TraceWatch(Vec<(u64, u64)>);
impl TraceWatch {
    fn new(keys: &[(u64, u64)]) -> Self {
        let mut g = SEARCH_OPEN_TRACE.lock().unwrap();
        for &k in keys {
            g.push((k, Vec::new()));
        }
        Self(keys.to_vec())
    }
    fn events(&self, key: (u64, u64)) -> Vec<(u64, bool)> {
        SEARCH_OPEN_TRACE.lock().unwrap().iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone()).unwrap_or_default()
    }
}
impl Drop for TraceWatch {
    fn drop(&mut self) {
        if let Ok(mut g) = SEARCH_OPEN_TRACE.lock() {
            g.retain(|(k, _)| !self.0.contains(k));
        }
    }
}

struct ReleaseOnDrop(PathBuf);
impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        release(&self.0);
    }
}

fn wait_held(p: &Path) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while waiting(p) == 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(2));
    }
    waiting(p) > 0
}

fn ctrl_shift(app: &mut App, c: char) {
    app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL | KeyModifiers::SHIFT));
}

fn alt(app: &mut App, c: char) {
    app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));
}

fn wait_psearch_done(app: &mut App) {
    assert!(until(app, |a| a.psearch.as_ref().is_some_and(|ps| !ps.running)), "project search did not finish in time");
}

fn parse_one_key(bytes: &[u8]) -> KeyEvent {
    let mut p = VtParser::new(1024);
    let now = Instant::now();
    p.feed(bytes, now);
    p.flush_esc(now + Duration::from_secs(1));
    while let Some(ev) = p.next_event() {
        if let InputEvent::Key(k) = ev {
            return k;
        }
    }
    panic!("no key decoded from {bytes:?}");
}

#[test]
fn project_search_containment_blocks_symlinks_git_binary_and_fifo() {
    let root = fs::canonicalize(fixture("psearch-contain")).unwrap();
    let outside = fs::canonicalize(fixture("psearch-contain-out")).unwrap();
    let canary = "CONTAINMENT_CANARY_99";

    // Confirm RESOLVE_NO_XDEV is enforced alongside RESOLVE_BENEATH and RESOLVE_NO_SYMLINKS.
    assert_eq!(RESOLVE_CONTAINED, libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV);

    // Outside targets that must NEVER be searched.
    fs::write(outside.join("secret.txt"), format!("outside secret {canary}\n")).unwrap();
    symlink(&outside, root.join("escape_dir")).unwrap();
    symlink(outside.join("secret.txt"), root.join("escape_file.txt")).unwrap();
    symlink("/etc", root.join("escape_etc")).unwrap();
    fs::create_dir_all(root.join("sub")).unwrap();
    symlink(&outside, root.join("sub/nested_escape")).unwrap();

    // Excluded inside-root items: .git, binary file (NUL in first 8 KiB), and FIFO.
    fs::write(root.join(".git/canary.txt"), format!("git internal {canary}\n")).unwrap();
    fs::write(root.join("binary.dat"), format!("hdr\0payload {canary}\n")).unwrap();
    let fifo = root.join("blocking.fifo");
    let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c_fifo` is a valid NUL-terminated path; `mkfifo` creates a FIFO without opening it.
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0, "mkfifo failed");

    // Positive controls inside root that MUST match.
    fs::write(root.join("real.txt"), format!("first line\ninside hit {canary} here\n")).unwrap();
    fs::write(root.join("sub/real2.txt"), format!("nested hit {canary}\n")).unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    ctrl_shift(&mut app, 'f');
    assert!(app.psearch.is_some());
    type_text(&mut app, canary);
    wait_psearch_done(&mut app);

    let ps = app.psearch.as_ref().unwrap();
    let mut rels: Vec<PathBuf> = ps.hits.iter().map(|h| h.rel().to_path_buf()).collect();
    rels.sort();
    assert_eq!(rels, vec![PathBuf::from("real.txt"), PathBuf::from("sub/real2.txt")]);
    let real_hit = ps.hits.iter().find(|h| h.rel() == Path::new("real.txt")).unwrap();
    assert_eq!(real_hit.line, 2);
    assert_eq!(real_hit.col, 11);

    // Confirm /etc files are never returned via escape_etc.
    press(&mut app, KeyCode::Esc);
    ctrl_shift(&mut app, 'f');
    fs::write(root.join("only_root.txt"), "root:x:0:0:inside\n").unwrap();
    type_text(&mut app, "root:x:0:0:");
    wait_psearch_done(&mut app);
    let ps = app.psearch.as_ref().unwrap();
    assert_eq!(ps.hits.len(), 1, "must not search /etc/passwd through symlink: {:?}", ps.hits);
    assert_eq!(ps.hits[0].rel(), Path::new("only_root.txt"));

    // Confirm moving a subdirectory outside root cannot be resolved beneath the pinned root fd.
    let moved_src = root.join("sub");
    let moved_dst = outside.join("moved_sub");
    fs::rename(&moved_src, &moved_dst).unwrap();
    let rfd = app.root_fd_raw().unwrap();
    let err = pin_contained(rfd, c"sub/real2.txt", false).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    assert!(pin_contained(rfd, c"../psearch-contain-out/secret.txt", false).is_err());
}

#[test]
fn project_search_fifo_dt_unknown_rejected_before_readable_open() {
    let root = fs::canonicalize(fixture("psearch-fifo-dt")).unwrap();
    let fifo = root.join("untyped.fifo");
    let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c_fifo` is a valid NUL-terminated path; `mkfifo` creates a FIFO without opening it.
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0, "mkfifo failed");
    let ok_file = root.join("ok.txt");
    fs::write(&ok_file, "FIFO_FALLBACK_OK\n").unwrap();

    let fifo_meta = fs::symlink_metadata(&fifo).unwrap();
    let ok_meta = fs::symlink_metadata(&ok_file).unwrap();
    let fifo_key = (fifo_meta.dev(), fifo_meta.ino());
    let ok_key = (ok_meta.dev(), ok_meta.ino());

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    // Direct O_PATH pin proves kernel descriptor carries O_PATH and rejects FIFO as S_IFIFO != S_IFREG.
    let rfd = app.root_fd_raw().unwrap();
    let (opath, st) = pin_contained(rfd, c"untyped.fifo", false).expect("O_PATH on FIFO must not block");
    // SAFETY: `opath` is a live open file descriptor.
    let fl = unsafe { libc::fcntl(opath.as_raw_fd(), libc::F_GETFL) };
    assert!(fl >= 0 && (fl & libc::O_PATH) != 0, "pin_contained descriptor must carry O_PATH, flags={fl:#x}");
    assert_eq!(st.st_mode & libc::S_IFMT, libc::S_IFIFO);
    drop(opath);

    // Bypass d_type pre-filtering (simulating DT_UNKNOWN) and record pin vs reopen events during full search.
    let trace = TraceWatch::new(&[fifo_key, ok_key]);
    app.search_pool.set_test_hooks(true, false);
    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "fifo_fallback_ok");
    wait_psearch_done(&mut app);
    let ps = app.psearch.as_ref().unwrap();
    assert_eq!(ps.hits.len(), 1);
    assert_eq!(ps.hits[0].rel(), Path::new("ok.txt"));

    let fifo_evs = trace.events(fifo_key);
    let ok_evs = trace.events(ok_key);
    let fifo_pins: Vec<u64> = fifo_evs.iter().filter(|(_, re)| !re).map(|(f, _)| *f).collect();
    let fifo_reopens = fifo_evs.iter().filter(|(_, re)| *re).count();
    let ok_pins: Vec<u64> = ok_evs.iter().filter(|(_, re)| !re).map(|(f, _)| *f).collect();
    let ok_reopens = ok_evs.iter().filter(|(_, re)| *re).count();

    assert!(!fifo_pins.is_empty(), "forced-DT_UNKNOWN search must reach pin_contained for untyped.fifo");
    assert!(
        fifo_pins.iter().all(|&f| (f & libc::O_PATH as u64) != 0),
        "every pin of untyped.fifo must pass O_PATH: {fifo_pins:?}"
    );
    assert_eq!(fifo_reopens, 0, "reopen_pinned must NEVER be called for forced-DT_UNKNOWN FIFO: {fifo_evs:?}");
    assert!(!ok_pins.is_empty() && ok_pins.iter().all(|&f| (f & libc::O_PATH as u64) != 0));
    assert!(ok_reopens >= 1, "positive control ok.txt must be reopened for reading: {ok_evs:?}");
}

#[test]
fn project_search_enter_symlink_swap_refused_direct_unsaved_and_same_doc() {
    let root = fs::canonicalize(fixture("psearch-swap")).unwrap();
    let outside = fs::canonicalize(fixture("psearch-swap-out")).unwrap();
    let ext = outside.join("outside.txt");
    let secret = "OUTSIDE_SECRET_MUST_NEVER_LOAD\n";
    fs::write(&ext, secret).unwrap();
    let victim = root.join("swap.txt");
    fs::write(&victim, "SWAP_NEEDLE_77\n").unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    assert!(app.doc.is_none());

    // 1. Direct Enter after matched file is swapped to an outside symlink -> refused, outside never loaded.
    alt(&mut app, '/');
    type_text(&mut app, "swap_needle_77");
    wait_psearch_done(&mut app);
    assert_eq!(app.psearch.as_ref().unwrap().hits.len(), 1);

    fs::remove_file(&victim).unwrap();
    symlink(&ext, &victim).unwrap();

    press(&mut app, KeyCode::Enter);
    assert!(app.psearch.is_none());
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.doc.is_none(), "symlink swap on Enter must NOT load an outside Doc");
    assert!(
        matches!(app.msg, Some((ref m, Tone::Bad)) if m.contains("cannot edit")),
        "expected Bad error: {:?}",
        app.msg
    );

    // 2. Enter via Prompt::Unsaved when target is swapped to an outside symlink -> refused, secret never enters app.doc.
    fs::remove_file(&victim).unwrap();
    fs::write(&victim, "SWAP_NEEDLE_77\n").unwrap();
    open_file(&mut app, "a.rs");
    type_text(&mut app, "// dirty unsaved\n");
    assert!(app.doc.as_ref().unwrap().buf.dirty());

    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "swap_needle_77");
    wait_psearch_done(&mut app);
    assert_eq!(app.psearch.as_ref().unwrap().hits.len(), 1);

    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(app.prompt, Some(Prompt::Unsaved(Then::SearchOpen(..)))),
        "expected Unsaved(SearchOpen) prompt: {:?}",
        app.prompt
    );

    // Swap target to outside symlink while Prompt::Unsaved is waiting, then press 'd' (discard).
    fs::remove_file(&victim).unwrap();
    symlink(&ext, &victim).unwrap();
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert!(until(&mut app, |a| !a.busy()));
    assert!(
        matches!(app.msg, Some((ref m, Tone::Bad)) if m.contains("cannot edit")),
        "expected Bad error: {:?}",
        app.msg
    );
    if let Some(doc) = &app.doc {
        assert!(!doc.buf.text().contains("OUTSIDE_SECRET"), "outside secret must never enter app.doc");
        assert!(doc.path.ends_with("a.rs"), "failed strict open must leave previous doc intact: {:?}", doc.path);
    }

    // 3. Same-file already-open fast-path must also refuse if the file on disk was swapped to an outside symlink.
    fs::remove_file(&victim).unwrap();
    fs::write(&victim, "line1\nSWAP_NEEDLE_77\n").unwrap();
    app.focus = Focus::Tree;
    app.tree.refresh();
    pick(&mut app, "swap.txt");
    press(&mut app, KeyCode::Enter);
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert!(until(&mut app, |a| !a.busy() && a.doc.as_ref().is_some_and(|d| d.path.ends_with("swap.txt"))));
    assert_eq!(app.doc.as_ref().unwrap().buf.cur, Pos::new(0, 0));

    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "swap_needle_77");
    wait_psearch_done(&mut app);
    fs::remove_file(&victim).unwrap();
    symlink(&ext, &victim).unwrap();

    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(
        matches!(app.msg, Some((ref m, Tone::Bad)) if m.contains("cannot edit")),
        "expected Bad error: {:?}",
        app.msg
    );
    assert_eq!(app.doc.as_ref().unwrap().buf.cur, Pos::new(0, 0), "same-doc fast-path must refuse after symlink swap");
}

#[test]
fn project_search_same_doc_enter_runs_off_thread_preserves_dirty_and_refuses_stale() {
    let root = fs::canonicalize(fixture("psearch-samedoc")).unwrap();
    let same = root.join("same.txt");
    fs::write(&same, "line1\nmatch SAME_DOC_JUMP_91 here\nline3\n").unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    open_file(&mut app, "same.txt");
    type_text(&mut app, "// dirty ");
    assert!(app.doc.as_ref().unwrap().buf.dirty());
    assert_eq!(app.doc.as_ref().unwrap().buf.cur.line, 0);

    // 1. Hold background verification on `same.txt`: Enter returns without stalling UI, then jumps preserving edits.
    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "same_doc_jump_91");
    wait_psearch_done(&mut app);
    assert_eq!(app.psearch.as_ref().unwrap().hits.len(), 1);

    hold(&same);
    let _guard = ReleaseOnDrop(same.clone());
    press(&mut app, KeyCode::Enter);
    assert!(app.psearch.is_none());
    assert!(wait_held(&same), "same-doc Enter verification must run off the UI thread");

    // UI stays responsive while disk verification is blocked off-thread.
    press(&mut app, KeyCode::F(1));
    assert!(app.help.is_some());
    let _ = draw_at(&mut app, 80, 24);
    press(&mut app, KeyCode::Esc);
    assert!(app.help.is_none());
    assert_eq!(app.doc.as_ref().unwrap().buf.cur.line, 0);

    release(&same);
    assert!(until(&mut app, |a| !a.busy()));
    let doc = app.doc.as_ref().unwrap();
    assert_eq!(doc.buf.cur, Pos::new(1, 6), "cursor must jump to verified match after off-thread check");
    assert!(doc.buf.dirty(), "same-doc jump must preserve dirty state");
    assert!(doc.buf.text().starts_with("// dirty "), "same-doc jump must preserve unsaved edits");

    // 2. If the root is rejected while off-thread same-doc verification is pending, the jump is refused.
    app.doc.as_mut().unwrap().buf.horizontal(Pos::new(0, 0), false);
    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "same_doc_jump_91");
    wait_psearch_done(&mut app);
    hold(&same);
    press(&mut app, KeyCode::Enter);
    assert!(wait_held(&same));
    app.reject_root_for_test();
    release(&same);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.doc.as_ref().unwrap().buf.cur.line, 0, "stale root rejection must block pending jump");
    assert!(
        matches!(app.msg, Some((ref m, Tone::Bad)) if m.contains("cannot edit")),
        "expected Bad error on stale root: {:?}",
        app.msg
    );
}

#[test]
fn project_search_resolving_root_waits_then_auto_starts() {
    let root = fs::canonicalize(fixture("psearch-resolving")).unwrap();
    fs::write(root.join("hello.txt"), "found HELD_ROOT_NEEDLE_31 here\n").unwrap();

    hold(&root);
    let _guard = ReleaseOnDrop(root.clone());
    let mut app = App::new(root.clone());
    assert!(app.root_resolved().is_none(), "root resolution must still be held back");

    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "held_root_needle_31");
    let ps = app.psearch.as_ref().unwrap();
    assert!(ps.waiting && !ps.running && !ps.unreadable && ps.hits.is_empty());
    let hdr_wait = screen_row(&draw_at(&mut app, 80, 24), 2);
    assert!(hdr_wait.contains("resolving folder…"), "expected resolving status: {hdr_wait:?}");
    assert!(!hdr_wait.contains("0 matches"), "must not report false 0 matches while resolving: {hdr_wait:?}");

    // Release held root resolution: waiting query must start automatically and return the real match.
    release(&root);
    assert!(
        until(&mut app, |a| {
            a.root_resolved().is_some() && a.psearch.as_ref().is_some_and(|p| !p.waiting && !p.running)
        }),
        "waiting project search did not auto-start and finish after root resolved"
    );
    let ps = app.psearch.as_ref().unwrap();
    assert_eq!(ps.hits.len(), 1);
    assert_eq!(ps.hits[0].rel(), Path::new("hello.txt"));
    let hdr_done = screen_row(&draw_at(&mut app, 80, 24), 2);
    assert!(hdr_done.contains("1 match"), "expected 1 match after root resolved: {hdr_done:?}");
}

#[test]
fn project_search_root_rejection_invalidates_active_search_and_blocks_stale_enter() {
    let root = fs::canonicalize(fixture("psearch-root-rej")).unwrap();
    fs::write(root.join("target.txt"), "ROOT_REJ_CANARY\n").unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    // 1. Active search hits are cleared and search marked unreadable when root is rejected.
    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "root_rej_canary");
    wait_psearch_done(&mut app);
    assert_eq!(app.psearch.as_ref().unwrap().hits.len(), 1);

    app.reject_root_for_test();
    let ps = app.psearch.as_ref().unwrap();
    assert!(ps.hits.is_empty(), "root rejection must clear stale hits");
    assert!(ps.unreadable, "root rejection must mark search unreadable");
    assert!(!ps.running);

    // Starting a new query while root is rejected stays refused (no worker fallback to reopening root path).
    type_text(&mut app, "x");
    let ps = app.psearch.as_ref().unwrap();
    assert!(ps.unreadable && !ps.running && ps.hits.is_empty());

    // 2. Stale SearchOpen waiting behind Prompt::Unsaved is refused if root is rejected before confirmation.
    let mut app2 = App::new(root.clone());
    assert!(until(&mut app2, |a| !a.tree.busy()));
    open_file(&mut app2, "a.rs");
    type_text(&mut app2, "// dirty\n");
    ctrl_shift(&mut app2, 'f');
    type_text(&mut app2, "root_rej_canary");
    wait_psearch_done(&mut app2);
    press(&mut app2, KeyCode::Enter);
    assert!(matches!(app2.prompt, Some(Prompt::Unsaved(Then::SearchOpen(..)))));

    app2.reject_root_for_test();
    confirm_prompt(&mut app2, KeyCode::Char('d'));
    assert!(until(&mut app2, |a| !a.busy()));
    assert!(
        matches!(app2.msg, Some((ref m, Tone::Bad)) if m.contains("cannot edit")),
        "expected refusal: {:?}",
        app2.msg
    );
    assert!(app2.doc.as_ref().unwrap().path.ends_with("a.rs"));
}

#[test]
fn project_search_reports_partial_on_readdir_and_permission_errors() {
    struct RestorePerm(PathBuf);
    impl Drop for RestorePerm {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }

    let root = fs::canonicalize(fixture("psearch-partial")).unwrap();
    fs::write(root.join("readable.txt"), "PARTIAL_NEEDLE_88\n").unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    // 1. Simulated readdir EIO sets partial = true and displays "· partial".
    app.search_pool.set_test_hooks(false, true);
    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "partial_needle_88");
    wait_psearch_done(&mut app);
    assert!(app.psearch.as_ref().unwrap().partial, "readdir EIO must set partial = true");
    let frame = draw_at(&mut app, 100, 20);
    assert!(screen_row(&frame, 2).contains("· partial"), "header should display partial: {}", screen_row(&frame, 2));
    app.search_pool.set_test_hooks(false, false);
    press(&mut app, KeyCode::Esc);

    // 2. Real unreadable subdirectory (chmod 000) sets partial = true for non-root users while control still matches.
    // SAFETY: `geteuid` takes no pointers.
    if unsafe { libc::geteuid() } != 0 {
        let locked = root.join("locked_dir");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let _restore = RestorePerm(locked);

        alt(&mut app, '/');
        type_text(&mut app, "partial_needle_88");
        wait_psearch_done(&mut app);
        let ps = app.psearch.as_ref().unwrap();
        assert!(ps.partial, "unreadable subdir must set partial = true");
        assert!(ps.hits.iter().any(|h| h.rel() == Path::new("readable.txt")));
    }
}

#[test]
fn project_search_rapid_edits_and_reopens_bound_worker_count() {
    let root = fs::canonicalize(fixture("psearch-pool")).unwrap();
    for i in 0..150u32 {
        fs::write(root.join(format!("f{i:03}.txt")), format!("line {i} common_token\n")).unwrap();
    }
    fs::write(root.join("final_match.txt"), "FINAL_POOL_TARGET_42\n").unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    ctrl_shift(&mut app, 'f');
    for ch in "common_token_rapid_edit_storm_1234567890".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    for _ in 0..15 {
        press(&mut app, KeyCode::Esc);
        alt(&mut app, '/');
        type_text(&mut app, "common");
    }
    press(&mut app, KeyCode::Esc);
    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "final_pool_target_42");
    wait_psearch_done(&mut app);

    assert_eq!(app.psearch.as_ref().unwrap().hits.len(), 1);
    assert_eq!(app.psearch.as_ref().unwrap().hits[0].rel(), Path::new("final_match.txt"));
    assert!(
        app.search_pool.max_workers_seen() <= 1,
        "worker pool must never exceed 1 active worker, saw {}",
        app.search_pool.max_workers_seen()
    );
    let settle = Instant::now();
    while app.search_pool.worker_alive() && settle.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!app.search_pool.worker_alive(), "worker must exit cleanly when idle");
}

#[test]
fn project_search_publishes_early_hit_before_scan_finishes() {
    let root = fs::canonicalize(fixture("psearch-flush")).unwrap();
    // 14 MiB text file (< 16 MiB limit) with two hits on lines 1-2 followed by ~14 MiB of non-matching lines.
    let mut big = Vec::with_capacity(14 * 1024 * 1024 + 64);
    big.extend_from_slice(b"EARLY_STREAM_HIT_ONE\nEARLY_STREAM_HIT_TWO\n");
    let filler = [b'x'; 1023];
    for _ in 0..14_000 {
        big.extend_from_slice(&filler);
        big.push(b'\n');
    }
    fs::write(root.join("stream.txt"), &big).unwrap();
    // Plus 200 extra non-matching files to keep the scan active well past the 15 ms batch deadline.
    let sub = root.join("extra");
    fs::create_dir(&sub).unwrap();
    for i in 0..200u32 {
        fs::write(sub.join(format!("n{i:03}.txt")), &big[64..64 + 65_536]).unwrap();
    }

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "early_stream_hit_");
    let mut saw_live_before_done = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        app.poll(&|| false);
        let ps = app.psearch.as_ref().unwrap();
        if !ps.hits.is_empty() && ps.running {
            saw_live_before_done = true;
            break;
        }
        if !ps.running {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    wait_psearch_done(&mut app);
    let ps = app.psearch.as_ref().unwrap();
    assert_eq!(ps.hits.len(), 2);
    assert!(saw_live_before_done, "early hits must stream to UI before the full scan finishes");
}

#[test]
fn project_search_skips_2gb_sparse_file_handles_long_queries_and_caps_matches() {
    let root = fs::canonicalize(fixture("psearch-scale")).unwrap();

    // 1. 2 GB sparse file + real matching file.
    let huge = fs::File::create(root.join("huge.log")).unwrap();
    huge.set_len(2 * 1024 * 1024 * 1024).unwrap();
    drop(huge);
    fs::write(root.join("small.txt"), "findme_2gb_ok\n").unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "FINDME_2GB_OK");
    wait_psearch_done(&mut app);
    let ps = app.psearch.as_ref().unwrap();
    assert_eq!(ps.skipped_large, 1, "2 GB file must be counted as skipped_large");
    assert_eq!(ps.hits.len(), 1);
    assert_eq!(ps.hits[0].rel(), Path::new("small.txt"));

    // 2. Long 900-byte query straddling the 64 KiB chunk boundary on a >100 KiB line.
    let long_needle = format!("START_{}_END", "Q".repeat(890));
    assert_eq!(long_needle.len(), 900);
    let mut long_line = vec![b'a'; 65_100];
    long_line.extend_from_slice(long_needle.as_bytes());
    long_line.extend(std::iter::repeat_n(b'z', 40_000));
    long_line.push(b'\n');
    fs::write(root.join("long.txt"), &long_line).unwrap();

    press(&mut app, KeyCode::Esc);
    alt(&mut app, '/');
    app.paste(&long_needle.to_ascii_lowercase());
    wait_psearch_done(&mut app);
    let ps = app.psearch.as_ref().unwrap();
    assert_eq!(ps.hits.len(), 1, "900-byte match across 64 KiB chunk boundary must be found");
    assert_eq!(ps.hits[0].line, 1);
    assert_eq!(ps.hits[0].col, 65_100);
    assert!(ps.hits[0].snippet.len() <= MAX_SNIPPET_BYTES);
    assert!(ps.hits[0].snippet.contains("START_QQQQ"), "snippet: {:?}", ps.hits[0].snippet);

    // 3. Query over MAX_QUERY_BYTES (1024) is clamped with visible limit notice instead of silently missing.
    press(&mut app, KeyCode::Esc);
    ctrl_shift(&mut app, 'f');
    let huge_query = "k".repeat(MAX_QUERY_BYTES + 500);
    app.paste(&huge_query);
    let ps = app.psearch.as_ref().unwrap();
    assert_eq!(ps.bar.text().len(), MAX_QUERY_BYTES);
    assert!(ps.query_capped, "oversized query must set query_capped");
    let frame = draw_at(&mut app, 120, 20);
    assert!(screen_row(&frame, 2).contains("limit 1024 B"), "header must show query limit: {}", screen_row(&frame, 2));
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.psearch.as_ref().unwrap().bar.text().len(), MAX_QUERY_BYTES - 1);
    assert!(!app.psearch.as_ref().unwrap().query_capped);

    // 3b. Single oversized grapheme (>1024 B) truncates to empty while keeping the limit notice visible at 80 cols.
    press(&mut app, KeyCode::Esc);
    ctrl_shift(&mut app, 'f');
    let mut big_grapheme = String::from("a");
    for _ in 0..550 {
        big_grapheme.push('\u{0301}');
    }
    assert_eq!(big_grapheme.len(), 1101);
    app.paste(&big_grapheme);
    let ps = app.psearch.as_ref().unwrap();
    assert!(ps.bar.text().is_empty(), "oversized single grapheme must truncate cleanly to empty");
    assert!(ps.query_capped, "oversized single grapheme must keep query_capped = true");
    let hdr_80 = screen_row(&draw_at(&mut app, 80, 24), 2);
    assert!(hdr_80.contains("limit 1024 B"), "80-col header hid limit notice on empty truncated query: {hdr_80:?}");
    type_text(&mut app, "findme_2gb_ok");
    wait_psearch_done(&mut app);
    assert!(!app.psearch.as_ref().unwrap().query_capped);
    assert_eq!(app.psearch.as_ref().unwrap().hits.len(), 1);

    // 4. Match cap (MAX_MATCHES = 2,000).
    let mut many = String::new();
    for i in 0..(MAX_MATCHES + 400) {
        many.push_str(&format!("line {i} CAP_NEEDLE_XYZ\n"));
    }
    fs::write(root.join("many.txt"), many).unwrap();

    press(&mut app, KeyCode::Esc);
    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "cap_needle_xyz");
    wait_psearch_done(&mut app);
    let ps = app.psearch.as_ref().unwrap();
    assert_eq!(ps.hits.len(), MAX_MATCHES);
    assert!(ps.capped, "results must report capped when hitting MAX_MATCHES");
    assert!(ps.hits.iter().all(|h| std::ptr::eq(h.display_path(), ps.hits[0].display_path())));
    let frame = draw_at(&mut app, 120, 20);
    let status_hdr = screen_row(&frame, 2);
    assert!(status_hdr.contains("(capped)"), "header should show capped: {status_hdr}");
}

#[test]
fn project_search_80_col_preview_keeps_match_visible() {
    let root = fs::canonicalize(fixture("psearch-80col")).unwrap();
    fs::create_dir_all(root.join("src/app")).unwrap();
    fs::write(
        root.join("src/app/open.rs"),
        "use super::*;\n\n/// Probes stamp, canonical target path, hard-link count, and optional kernel `beneath()` status through a single\n",
    )
    .unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "status through a single");
    wait_psearch_done(&mut app);
    assert_eq!(app.psearch.as_ref().unwrap().hits.len(), 1);

    let frame = draw_at(&mut app, 80, 24);
    let row = screen_row(&frame, 3);
    assert!(row.contains("open.rs:3"), "80-col row missing location: {row:?}");
    assert!(row.contains("status through a single"), "80-col row clipped away the match: {row:?}");

    // 29-cell match inside 30-cell preview budget must NOT lose its last character to ellipses.
    press(&mut app, KeyCode::Esc);
    ctrl_shift(&mut app, 'f');
    let q29 = "neath()` status through a sin";
    assert_eq!(q29.len(), 29);
    type_text(&mut app, q29);
    wait_psearch_done(&mut app);
    let row29 = screen_row(&draw_at(&mut app, 80, 24), 3);
    assert!(row29.contains(q29), "29-cell match was clipped by ellipses in 30-cell preview: {row29:?}");

    // 30-cell match filling the entire 30-cell preview budget must also stay completely unclipped.
    press(&mut app, KeyCode::Esc);
    ctrl_shift(&mut app, 'f');
    let q30 = "beneath()` status through a si";
    assert_eq!(q30.len(), 30);
    type_text(&mut app, q30);
    wait_psearch_done(&mut app);
    let row30 = screen_row(&draw_at(&mut app, 80, 24), 3);
    assert!(row30.contains(q30), "30-cell match was clipped in 30-cell preview: {row30:?}");
}

#[test]
fn project_search_opens_the_exact_name_when_two_results_display_alike() {
    let root = fs::canonicalize(fixture("psearch-bytes")).unwrap();
    let raw = OsString::from_vec(b"file-\xff.txt".to_vec());
    let shown = "file-\u{fffd}.txt";
    fs::write(root.join(&raw), "same needle, native name").unwrap();
    fs::write(root.join(shown), "same needle, literal replacement character").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "same needle");
    wait_psearch_done(&mut app);
    let search = app.psearch.as_mut().unwrap();
    assert_eq!(search.hits.len(), 2);
    assert!(search.hits.iter().all(|h| h.display_path() == shown));
    assert!(search.hits.iter().any(|h| h.rel() == Path::new(shown)));
    search.sel = search.hits.iter().position(|h| h.rel() == Path::new(&raw)).unwrap();
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == root.join(&raw))));
}

#[test]
fn project_search_sanitizes_terminal_escapes_in_hits_buffer_and_ansi_bytes() {
    let root = fs::canonicalize(fixture("psearch-sanitize")).unwrap();
    let payload = "before\x1b[31mRED\x1b[2J\x1b]52;c;YWJj\x07\x1b\\mid\r\x08\x07\u{009b}\u{202e}ESCAPE_NEEDLE_55\n";
    fs::write(root.join("hostile.txt"), payload).unwrap();
    let bad_name = OsString::from_vec(b"bad\x1b[31m\r\xe2\x80\xaename.txt".to_vec());
    fs::write(root.join(&bad_name), "path test ESCAPE_NEEDLE_55\n").unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    let mut live = LiveBackend::new(120, 20);
    let _ = live.diff_frame(|f| ui::draw(f, &mut app));

    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "escape_needle_55");
    wait_psearch_done(&mut app);

    // Check the exact filename and the sanitized fields before rendering.
    let hits = &app.psearch.as_ref().unwrap().hits;
    assert_eq!(hits.len(), 2);
    for hit in hits {
        assert!(!hit.display_path().chars().any(text::bad_char), "unsanitized display_path: {:?}", hit.display_path());
        assert!(!hit.snippet.chars().any(text::bad_char), "unsanitized snippet: {:?}", hit.snippet);
        for bad in ["\x1b", "\x07", "\x08", "\r", "\u{009b}", "\u{202e}"] {
            assert!(!hit.display_path().contains(bad), "raw {bad:?} in display_path: {:?}", hit.display_path());
            assert!(!hit.snippet.contains(bad), "raw {bad:?} in snippet: {:?}", hit.snippet);
        }
    }
    assert!(
        hits.iter().any(|h| h.rel() == Path::new(&bad_name)
            && h.display_path().contains("bad")
            && h.display_path().contains("name.txt")),
        "sanitized hostile filename should remain identifiable: {:?}",
        hits
    );

    // 2. Verify term::Buffer cells contain zero control/escape/bidi characters.
    let term = draw_at(&mut app, 120, 20);
    let buf = term.backend().buffer();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let sym = buf[(x, y)].symbol();
            assert!(!sym.chars().any(text::bad_char), "bad char in cell ({x},{y}): {sym:?}");
        }
    }

    // 3. Verify emitted ANSI diff frame bytes contain zero injected escape/control payloads.
    let ansi = live.diff_frame(|f| ui::draw(f, &mut app));
    assert!(ansi.windows(b"ESCAPE_NEEDLE_55".len()).any(|w| w == b"ESCAPE_NEEDLE_55"), "match must appear in frame");
    for forbidden in [
        &b"\x1b]52;c;YWJj"[..],
        &b"\x1b[31m"[..],
        &b"\x1b[2J"[..],
        &b"\x1b\\"[..],
        &b"\x07"[..],
        &b"\x08"[..],
        &b"\r"[..],
        "\u{009b}".as_bytes(),
        "\u{202e}".as_bytes(),
    ] {
        assert!(
            !ansi.windows(forbidden.len()).any(|w| w == forbidden),
            "forbidden terminal sequence {forbidden:?} leaked into emitted ANSI frame"
        );
    }
}

#[test]
fn project_search_keys_navigation_enter_esc_quit_unsaved_and_paste() {
    let root = fs::canonicalize(fixture("psearch-ux")).unwrap();
    fs::write(root.join("alpha.txt"), "one\nTwo AlphaNeedle here\nthree\n").unwrap();
    fs::write(root.join("beta.txt"), "x\ny\nz\nfourth ALPHANEEDLE line\n").unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    open_file(&mut app, "a.rs");
    assert_eq!(app.focus, Focus::Edit);

    // 1. All terminal encodings for Ctrl+Shift+F and Alt-/ open project search, while Ctrl+F opens single-file Find.
    for seq in [
        &b"\x1b[102;6u"[..],
        &b"\x1b[70;6u"[..],
        &b"\x1b[102:70;6u"[..],
        &b"\x1b[27;6;70~"[..],
        &b"\x1b[27;6;102~"[..],
        &b"\x1b/"[..],
        &b"\x1b[47;3u"[..],
    ] {
        app.key(parse_one_key(seq));
        assert!(app.psearch.is_some(), "sequence {seq:?} must open project search");
        assert!(app.seek.is_none());
        press(&mut app, KeyCode::Esc);
        assert!(app.psearch.is_none());
    }
    for seq in [&b"\x06"[..], &b"\x1b[102;5u"[..]] {
        app.key(parse_one_key(seq));
        assert!(app.seek.is_some(), "plain Ctrl+F {seq:?} must open single-file Find");
        assert!(app.psearch.is_none(), "plain Ctrl+F {seq:?} must NOT open project search");
        press(&mut app, KeyCode::Esc);
    }

    // 2. Esc restores prior focus/doc; F1 help toggles cleanly over search; paste updates query.
    let prev_doc = app.doc.as_ref().unwrap().path.clone();
    ctrl_shift(&mut app, 'f');
    press(&mut app, KeyCode::F(1));
    assert!(app.help.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.help.is_none() && app.psearch.is_some());

    app.paste("alphaneedle");
    wait_psearch_done(&mut app);
    assert_eq!(app.psearch.as_ref().unwrap().hits.len(), 2);

    // Navigation: Down, Up, End, Home.
    press(&mut app, KeyCode::Down);
    assert_eq!(app.psearch.as_ref().unwrap().sel, 1);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.psearch.as_ref().unwrap().sel, 0);
    press(&mut app, KeyCode::End);
    assert_eq!(app.psearch.as_ref().unwrap().sel, 1);
    press(&mut app, KeyCode::Home);
    assert_eq!(app.psearch.as_ref().unwrap().sel, 0);

    // Esc closes and keeps prior doc & Edit focus intact.
    press(&mut app, KeyCode::Esc);
    assert!(app.psearch.is_none());
    assert_eq!(app.focus, Focus::Edit);
    assert_eq!(app.doc.as_ref().unwrap().path, prev_doc);

    // 3. Enter opens selected hit at exact 1-based line & 0-based col, and updates Ctrl-O history.
    alt(&mut app, '/');
    type_text(&mut app, "alphaneedle");
    wait_psearch_done(&mut app);
    let beta_idx = app.psearch.as_ref().unwrap().hits.iter().position(|h| h.rel() == Path::new("beta.txt")).unwrap();
    app.psearch.as_mut().unwrap().sel = beta_idx;
    press(&mut app, KeyCode::Enter);
    assert!(app.psearch.is_none());
    assert!(until(&mut app, |a| !a.busy() && a.doc.as_ref().is_some_and(|d| d.path.ends_with("beta.txt"))));
    let doc = app.doc.as_ref().unwrap();
    assert_eq!(doc.buf.cur, Pos::new(3, 7));

    // Ctrl-O jumps back to a.rs.
    ctrl(&mut app, 'o');
    assert!(until(&mut app, |a| !a.busy() && a.doc.as_ref().is_some_and(|d| d.path.ends_with("a.rs"))));

    // 4. Unsaved edit triggers Prompt::Unsaved(Then::SearchOpen) when Enter jumps to another file.
    type_text(&mut app, "// dirty\n");
    assert!(app.doc.as_ref().unwrap().buf.dirty());
    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "alphaneedle");
    wait_psearch_done(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(app.prompt, Some(Prompt::Unsaved(Then::SearchOpen(..)))),
        "expected Unsaved(SearchOpen) prompt: {:?}",
        app.prompt
    );
    press(&mut app, KeyCode::Esc);

    // 5. Ctrl-Q quits cleanly from project search (after discarding dirty doc).
    app.focus = Focus::Tree;
    pick(&mut app, "z.toml");
    press(&mut app, KeyCode::Enter);
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert!(until(&mut app, |a| !a.busy() && a.doc.as_ref().is_some_and(|d| d.path.ends_with("z.toml"))));
    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "alphaneedle");
    ctrl(&mut app, 'q');
    assert!(app.quit && app.psearch.is_none());
}

#[test]
#[ignore = "heavy 200,000-file + 2 GB stress benchmark; run explicitly with --ignored --nocapture --test-threads=1"]
fn project_search_stress_200k_files_and_2gb_esc_cancel() {
    struct CleanDir(PathBuf);
    impl Drop for CleanDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn open_fds() -> usize {
        fs::read_dir("/proc/self/fd").expect("cannot read /proc/self/fd").count()
    }
    fn vm_hwm_kib() -> Option<u64> {
        fs::read_to_string("/proc/self/status").ok()?.lines().find_map(|l| {
            l.strip_prefix("VmHWM:").and_then(|v| v.split_whitespace().next()).and_then(|n| n.parse().ok())
        })
    }

    // Initialize lazy global wake eventfd before taking FD baseline so exact 0-leak assertion is deterministic.
    let _ = crate::slow::wake_fd();
    let base = std::env::temp_dir().join(format!("frn-stress-200k-{}", std::process::id()));
    let _guard = CleanDir(base.clone());
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();

    let t_create = Instant::now();
    // 200 directories x 1,000 files = 200,000 files with real text content + 1 x 2 GB sparse file.
    for d in 0..200u32 {
        let dir = base.join(format!("d{d:03}"));
        fs::create_dir(&dir).unwrap();
        for f in 0..1000u32 {
            let body = if f % 500 == 0 {
                "line one\nSTRESS_NEEDLE_200K match here\n"
            } else {
                "regular file text without match\n"
            };
            fs::write(dir.join(format!("f{f:04}.txt")), body).unwrap();
        }
    }
    let huge = fs::File::create(base.join("huge_2gb.bin")).unwrap();
    huge.set_len(2 * 1024 * 1024 * 1024).unwrap();
    drop(huge);
    let create_ms = t_create.elapsed().as_millis();

    let fd_before = open_fds();
    let mut app = App::new(base.clone());
    // Settle initial tree/root/git probes before recording the live-App FD baseline.
    let _ = until(&mut app, |a| !a.tree.busy() && !a.busy());
    #[cfg(feature = "git")]
    {
        let git_settle = Instant::now();
        while app.git.busy() && git_settle.elapsed() < Duration::from_secs(2) {
            app.poll(&|| false);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let fd_app = open_fds();

    let t_start = Instant::now();
    ctrl_shift(&mut app, 'f');
    type_text(&mut app, "stress_needle_200k");
    assert!(app.psearch.as_ref().unwrap().running, "search should be running on 200k tree");

    // Wait for first streamed hit while actively traversing the 200,000 files.
    let wait_hit = Instant::now();
    while wait_hit.elapsed() < Duration::from_secs(2) {
        app.poll(&|| false);
        let ps = app.psearch.as_ref().unwrap();
        if !ps.hits.is_empty() || !ps.running {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let hits_before_esc = app.psearch.as_ref().map_or(0, |ps| ps.hits.len());
    let still_running = app.psearch.as_ref().is_some_and(|ps| ps.running);
    assert!(hits_before_esc >= 1, "expected at least one streamed hit before Esc");
    assert!(still_running, "worker must still be actively scanning when Esc is pressed");

    // Measure Esc response latency + immediate UI responsiveness.
    let t_esc = Instant::now();
    press(&mut app, KeyCode::Esc);
    let esc_us = t_esc.elapsed().as_micros();
    assert!(app.psearch.is_none());

    let t_ui = Instant::now();
    press(&mut app, KeyCode::Down);
    let _ = draw_at(&mut app, 100, 24);
    let ui_us = t_ui.elapsed().as_micros();

    // Confirm cancelled worker exits cleanly with exact zero FD leak.
    let settle = Instant::now();
    while app.search_pool.worker_alive() && settle.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!app.search_pool.worker_alive(), "cancelled worker did not exit cleanly");
    let _ = until(&mut app, |a| !a.busy());
    let fd_after_cancel = open_fds();
    let max_workers = app.search_pool.max_workers_seen();
    drop(app);
    // Allow any detached git/preview helper threads from App::new to exit before exact FD comparison.
    let fd_wait = Instant::now();
    let mut fd_final = open_fds();
    while fd_final != fd_before && fd_wait.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
        fd_final = open_fds();
    }
    let hwm_kib = vm_hwm_kib().expect("VmHWM missing from /proc/self/status");

    eprintln!(
        "STRESS_200K_RESULT: create_ms={create_ms} start_elapsed_ms={} hits_before_esc={hits_before_esc} \
         still_running={still_running} worker_exited=true max_workers={max_workers} esc_us={esc_us} \
         ui_after_esc_us={ui_us} vm_hwm_kib={hwm_kib} ({:.1} MiB) \
         fd_before={fd_before} fd_app={fd_app} fd_after_cancel={fd_after_cancel} fd_final={fd_final}",
        t_start.elapsed().as_millis(),
        hwm_kib as f64 / 1024.0
    );

    assert!(esc_us < 50_000, "Esc took {esc_us} us (>= 50 ms)");
    assert!(ui_us < 50_000, "UI after Esc took {ui_us} us (>= 50 ms)");
    assert!(max_workers <= 1, "worker count exceeded 1: {max_workers}");
    assert_eq!(fd_after_cancel, fd_app, "FD leak after cancel: app={fd_app}, after_cancel={fd_after_cancel}");
    assert_eq!(fd_final, fd_before, "FD leak after drop: before={fd_before}, final={fd_final}");
    assert!(hwm_kib > 0 && hwm_kib < 256 * 1024, "VmHWM out of bounds: {hwm_kib} KiB");
}
