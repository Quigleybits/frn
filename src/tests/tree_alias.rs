use super::*;

#[test]
fn atomic_parent_leaf_pin_preserves_save_conflict() {
    use std::os::unix::fs::MetadataExt;
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("alias-inv1")).unwrap();
    let (dir1, dir2, alias) = (root.join("dir1"), root.join("dir2"), root.join("alias"));
    fs::create_dir_all(&dir1).unwrap();
    fs::create_dir_all(&dir2).unwrap();
    fs::write(dir1.join("shared.txt"), "initial\n").unwrap();
    fs::hard_link(dir1.join("shared.txt"), dir2.join("shared.txt")).unwrap();
    std::os::unix::fs::symlink(&dir1, &alias).unwrap();
    let dir1_id = {
        let m = fs::metadata(&dir1).unwrap();
        (m.dev(), m.ino())
    };
    let alias_file = alias.join("shared.txt");
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    pick(&mut app, "alias");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&alias_file).is_some()));
    app.tree.sel = 1 + app.tree.row_index(&alias_file).unwrap();
    press(&mut app, KeyCode::Up);

    // Pause pin_leaf right after opening both parent (`dir1`) and leaf (`shared.txt`), then swap `alias -> dir2`.
    // `read_at` must record `dir1` (never reopening `alias` by pathname), so a later save hits the parent conflict.
    let gate = alias.join(".frn-pin");
    let _ug = (Unhold(gate.clone()), hold(&gate));
    let (alias_bg, dir2_bg, gate_bg) = (alias.clone(), dir2.clone(), gate.clone());
    let swapper = std::thread::spawn(move || {
        wait_at(&gate_bg);
        fs::remove_file(&alias_bg).unwrap();
        std::os::unix::fs::symlink(&dir2_bg, &alias_bg).unwrap();
        release(&gate_bg);
    });
    press(&mut app, KeyCode::Enter);
    swapper.join().unwrap();
    assert!(until(&mut app, |a| !a.busy() && !a.tree.busy() && doc_is(a, "shared.txt")));
    assert_eq!(app.doc.as_ref().unwrap().disk_dir(), Some(dir1_id), "doc recorded dir1 from the atomic parent handle");

    // Saving through the retargeted alias must trigger the Overwrite conflict prompt instead of saving silently.
    type_text(&mut app, "// edited\n");
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| a.prompt.is_some() && !a.saving()));
    assert!(matches!(app.prompt.take(), Some(Prompt::Overwrite(..))), "parent conflict check preserved");
    assert_eq!(fs::read_to_string(dir2.join("shared.txt")).unwrap(), "initial\n");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn same_mtime_leaf_replacement_after_pin_reconciles() {
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("alias-inv2")).unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    let path = root.join("a.rs");
    let old_key = app.tree.listed(&path).unwrap().1;
    let prev_m = fs::metadata(&root).unwrap().modified().unwrap();
    pick(&mut app, "a.rs");

    // Hold `root` so pin() finishes on old `a.rs`, then atomically replace `a.rs` and restore `root`'s exact mtime.
    let _hr = (Unhold(root.clone()), hold(&root));
    let (root_bg, path_bg) = (root.clone(), path.clone());
    let swapper = std::thread::spawn(move || {
        wait_at(&root_bg);
        let tmp = root_bg.join(".swap-same-mtime");
        fs::write(&tmp, "fn replaced_same_mtime() {}\n").unwrap();
        fs::rename(&tmp, &path_bg).unwrap();
        fs::File::open(&root_bg).unwrap().set_modified(prev_m).unwrap();
        assert_eq!(fs::metadata(&root_bg).unwrap().modified().unwrap(), prev_m, "directory mtime restored");
        let newer = crate::tree::key_of(&fs::File::open(&path_bg).unwrap()).unwrap();
        release(&root_bg);
        newer
    });
    press(&mut app, KeyCode::Enter);
    let newer_key = swapper.join().unwrap();
    assert_ne!(newer_key, old_key);
    // Enter returned synchronously with updated newer_key (before any poll).
    assert!(doc_is(&app, "a.rs") && app.opening.is_none() && !app.tree.busy());
    assert_eq!(app.tree.listed(&path).map(|k| k.1), Some(newer_key), "same-mtime replacement reconciled on Enter");
    type_text(&mut app, "// local\n");
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| a.prompt.is_some() && !a.saving()));
    assert!(matches!(app.prompt.take(), Some(Prompt::Overwrite(..))), "refused to overwrite newer inode");
    assert_eq!(fs::read_to_string(&path).unwrap(), "fn replaced_same_mtime() {}\n");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn refused_alias_check_syncs_before_immediate_f2_ctrl_n_delete() {
    let _w2a = w2a_hold_guard();
    struct Unrefuse(PathBuf);
    impl Drop for Unrefuse {
        fn drop(&mut self) {
            refuse(&self.0, false);
        }
    }
    let root = fs::canonicalize(fixture("alias-inv3")).unwrap();
    let (dir1, dir2, alias) = (root.join("dir1"), root.join("dir2"), root.join("alias"));
    fs::create_dir_all(&dir1).unwrap();
    fs::create_dir_all(&dir2).unwrap();
    fs::write(dir1.join("shared.txt"), "same\n").unwrap();
    fs::hard_link(dir1.join("shared.txt"), dir2.join("shared.txt")).unwrap();
    std::os::unix::fs::symlink(&dir1, &alias).unwrap();
    let alias_file = alias.join("shared.txt");
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    pick(&mut app, "alias");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&alias_file).is_some()));
    app.tree.sel = 1 + app.tree.row_index(&alias_file).unwrap();
    press(&mut app, KeyCode::Up);

    // Retarget alias after pin() while worker capacity refuses alias's stamp check during reveal_opened().
    let gate = alias.join(".frn-pin");
    let _ug = (Unhold(gate.clone()), hold(&gate));
    let unref = Unrefuse(alias.clone());
    let (alias_bg, dir2_bg, gate_bg) = (alias.clone(), dir2.clone(), gate.clone());
    let swapper = std::thread::spawn(move || {
        wait_at(&gate_bg);
        fs::remove_file(&alias_bg).unwrap();
        std::os::unix::fs::symlink(&dir2_bg, &alias_bg).unwrap();
        refuse(&alias_bg, true);
        release(&gate_bg);
    });
    press(&mut app, KeyCode::Enter);
    swapper.join().unwrap();
    assert!(doc_is(&app, "shared.txt") && app.opening.is_none());
    assert!(!app.tree.busy() && app.tree.retry_waits(), "refused alias check settled into dirty");

    // Capacity returns. Do NOT poll or refresh manually: immediate F2 must sync dirty and rename inside dir2.
    drop(unref);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    press(&mut app, KeyCode::F(2));
    for _ in 0.."shared.txt".len() {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "renamed_dir2.txt");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()
        && !a.tree.busy()
        && a.tree.row_index(&alias.join("renamed_dir2.txt")).is_some()));
    assert!(dir2.join("renamed_dir2.txt").is_file() && !dir2.join("shared.txt").exists(), "renamed inside dir2");
    assert!(dir1.join("shared.txt").is_file(), "dir1 untouched");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn ctrl_n_immediate_enter_after_parent_alias_update() {
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("alias-inv4")).unwrap();
    let (dir1, dir2, alias) = (root.join("dir1"), root.join("dir2"), root.join("alias"));
    fs::create_dir_all(&dir1).unwrap();
    fs::create_dir_all(&dir2).unwrap();
    fs::write(dir1.join("one.txt"), "1\n").unwrap();
    fs::write(dir2.join("two.txt"), "2\n").unwrap();
    std::os::unix::fs::symlink(&dir1, &alias).unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    pick(&mut app, "alias");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&alias.join("one.txt")).is_some()));

    // Retarget alias -> dir2 while holding alias's own listing so ONLY root updates first.
    let alias_gate = alias.join(".frn-list");
    let _ua = (Unhold(alias_gate.clone()), hold(&alias_gate));
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&dir2, &alias).unwrap();
    let key2 = crate::tree::key_of(&crate::app::here(&dir2, false).unwrap()).unwrap();
    assert!(app.tree.refresh_dirs(std::slice::from_ref(&root)));
    assert_eq!(app.tree.folder_key(&alias), Some(key2), "parent update invalidated stale child key");

    // Release alias's hold, then immediately Ctrl-N -> type -> Enter with ZERO manual refresh or wait.
    drop(_ua);
    pick(&mut app, "alias");
    ctrl(&mut app, 'n');
    type_text(&mut app, "created_now.txt");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()
        && !a.tree.busy()
        && a.tree.row_index(&alias.join("created_now.txt")).is_some()));
    assert!(dir2.join("created_now.txt").is_file() && !dir1.join("created_now.txt").exists(), "created in dir2");

    // Also verify immediate Ctrl-N -> Enter succeeds EVEN WHEN `alias`'s own listing is refused and cannot catch up yet.
    struct Unrefuse(PathBuf);
    impl Drop for Unrefuse {
        fn drop(&mut self) {
            refuse(&self.0, false);
        }
    }
    let dir3 = root.join("dir3");
    fs::create_dir_all(&dir3).unwrap();
    let _unref = Unrefuse(alias.clone());
    refuse(&alias, true);
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&dir3, &alias).unwrap();
    let key3 = crate::tree::key_of(&crate::app::here(&dir3, false).unwrap()).unwrap();
    assert!(app.tree.refresh_dirs(std::slice::from_ref(&root)));
    assert_eq!(app.tree.folder_key(&alias), Some(key3), "root update provides key3 while alias read is refused");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    pick(&mut app, "alias");
    ctrl(&mut app, 'n');
    type_text(&mut app, "created_refused.txt");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && dir3.join("created_refused.txt").is_file()));
    assert!(!dir2.join("created_refused.txt").exists(), "created in dir3 even before alias re-listed");
    drop(_unref);
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[cfg(feature = "extras")]
#[test]
fn click_and_keys_cancel_want_while_unrelated_reply_keeps_explicit_reveal() {
    let _w2a = w2a_hold_guard();
    // Part A: A pending reveal `want` while `ca` reads again — clicking `z.toml` before releasing `ca` cancels `want`.
    let root = fs::canonicalize(fixture("alias-inv5a")).unwrap();
    let (ca, cb) = (root.join("ca"), root.join("ca/cb"));
    fs::create_dir_all(&cb).unwrap();
    let file = cb.join("file.txt");
    fs::write(&file, "nested\n").unwrap();
    let mut app = App::new(root.clone());
    for dir in [&ca, &cb] {
        assert!(until(&mut app, |a| !a.tree.busy()));
        app.tree.sel = app.tree.row_index(dir).unwrap();
        press(&mut app, KeyCode::Right);
    }
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&file).is_some()));
    app.tree.sel = 1 + app.tree.row_index(&file).unwrap();
    press(&mut app, KeyCode::Up);
    let ca_gate = ca.join(".frn-list");
    let _uca = (Unhold(ca_gate.clone()), hold(&ca_gate));
    fs::write(ca.join("sib.txt"), "s\n").unwrap();
    press(&mut app, KeyCode::Enter);
    assert!(doc_is(&app, "file.txt") && app.opening.is_none());
    assert!(until(&mut app, |a| a.tree.row_index(&ca).is_some() && waiting(&ca_gate) > 0));
    assert!(app.tree.has_want(), "the reveal of file.txt waits while ca reads again");
    let z_idx = app.tree.row_index(&root.join("z.toml")).unwrap();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 3, 1 + z_idx as u16);
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"), "click selected z.toml");
    release(&ca_gate);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&file).is_some()));
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"), "late ca listing did not override click");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));

    // Part B: Unrelated folder reply arriving while an already-listed parent is re-reading keeps explicit reveal `want`.
    let root = fs::canonicalize(fixture("alias-inv5b")).unwrap();
    let (dir_a, dir_b) = (root.join("A"), root.join("b"));
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    for name in ["A", "b"] {
        pick(&mut app, name);
        press(&mut app, KeyCode::Right);
        assert!(until(&mut app, |a| !a.tree.busy()));
    }
    let a_gate = dir_a.join(".frn-list");
    let _ua = (Unhold(a_gate.clone()), hold(&a_gate));
    let late = dir_a.join("late.txt");
    fs::write(&late, "late\n").unwrap();
    app.tree.reveal(&late);
    assert!(waiting(&a_gate) > 0 && app.tree.row_index(&late).is_none(), "A is already listed and re-reading");
    let unrelated = dir_b.join("unrelated.txt");
    fs::write(&unrelated, "b\n").unwrap();
    assert!(app.tree.refresh_dirs(std::slice::from_ref(&dir_b)));
    assert!(app.tree.row_index(&unrelated).is_some(), "unrelated B reply laid out while A still re-reads");
    release(&a_gate);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&late).is_some()));
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(late), "unrelated reply did not drop explicit reveal want");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn deleted_child_late_failed_read_never_disables_fast_open() {
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("alias-inv6")).unwrap();
    let (dir_a, dir_b) = (root.join("A"), root.join("A/B"));
    fs::create_dir_all(&dir_b).unwrap();
    fs::write(dir_b.join("deep.txt"), "d\n").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    pick(&mut app, "A");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&dir_b).is_some()));
    pick(&mut app, "B");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&dir_b.join("deep.txt")).is_some()));

    // Hold B's read, delete B on disk, and refresh A + B so A reports B gone FIRST and B's failed read arrives LATE.
    let _hb = (Unhold(dir_b.clone()), hold(&dir_b));
    fs::remove_dir_all(&dir_b).unwrap();
    app.tree.refresh_dirs(&[dir_a.clone(), dir_b.clone()]);
    assert!(until(&mut app, |a| a.tree.row_index(&dir_b).is_none() && waiting(&dir_b) > 0));
    release(&dir_b);
    assert!(until(&mut app, |a| !a.tree.busy()));
    assert!(!app.tree.unreadable(&dir_b), "late failed read of deleted B was dropped");

    // Fast open for healthy `a.rs` must still bypass `read_dir(&root)` (so holding `root/.frn-list` is never hit).
    let list_gate = root.join(".frn-list");
    let _ul = (Unhold(list_gate.clone()), hold(&list_gate));
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Enter);
    assert!(doc_is(&app, "a.rs") && app.opening.is_none() && !app.tree.busy());
    assert_eq!(waiting(&list_gate), 0, "fast open bypassed read_dir after deleted child cleanup");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[cfg(feature = "git")]
#[test]
fn alt_g_quiet_mode_does_not_survive_delete_and_recreate() {
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("alias-inv7")).unwrap();
    let (dir_a, dir_b) = (root.join("A"), root.join("A/B"));
    let absent = dir_b.join("gone.txt");
    let mut tree = Tree::new(root.clone());
    for _ in 0..200 {
        if !tree.busy() {
            break;
        }
        tree.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    // Enter Alt-G with an absent deleted path `A/B/gone.txt` (`A` is closed, `A/B` does not exist).
    tree.toggle_pick();
    tree.pick_rows(vec![(absent.clone(), true)]);
    tree.sel = tree.row_index(&absent).unwrap();
    // Exit Alt-G: `A` loads quietly, discovers `B` is absent, and prunes `B` from `open` and `quiet.0`.
    tree.toggle_pick();
    for _ in 0..200 {
        tree.poll();
        if !tree.busy() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(tree.row_index(&dir_a.join("inner.md")).is_some());
    assert!(tree.row_index(&dir_b).is_none());

    // Now recreate `A/B`, refresh `A`, and open `A/B` normally — its listing must NOT be quiet (Git must run).
    fs::create_dir_all(&dir_b).unwrap();
    fs::write(dir_b.join("fresh.txt"), "ok\n").unwrap();
    assert!(tree.refresh());
    let b_idx = tree.row_index(&dir_b).expect("recreated B visible under A");
    let _hb = (Unhold(dir_b.join(".frn-list")), hold(&dir_b.join(".frn-list")));
    tree.open(b_idx);
    assert!(waiting(&dir_b.join(".frn-list")) > 0);
    release(&dir_b.join(".frn-list"));
    let mut saw_non_quiet = false;
    for _ in 0..200 {
        if tree.poll() == Some(true) {
            saw_non_quiet = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_non_quiet, "recreated B opened with non-quiet poll Some(true) so Git is not suppressed");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn retargeted_alias_without_parent_event_rebinds_kernel_fdinfo() {
    use std::os::unix::fs::MetadataExt;
    let base = fs::canonicalize(fixture("alias-inv8")).unwrap();
    let (dir1, dir2, alias) = (base.join("dir1"), base.join("dir2"), base.join("alias"));
    fs::create_dir_all(&dir1).unwrap();
    fs::create_dir_all(&dir2).unwrap();
    fs::write(dir1.join("f1.txt"), "one\n").unwrap();
    fs::write(dir2.join("f2.txt"), "two\n").unwrap();
    std::os::unix::fs::symlink(&dir1, &alias).unwrap();

    // Open App rooted directly at `alias` so `base` (its parent) is NOT watched -> zero parent-dir events on swap.
    let mut app = App::new(alias.clone());
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&alias.join("f1.txt")).is_some()));
    let Some(mut w) = crate::watch::Watcher::new() else { return };
    let (mut resync, mut stamp) = (true, None);
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    assert!(!resync && w.fully_watched());

    let fdinfo_inodes = |fd: i32| -> std::collections::HashSet<u64> {
        fs::read_to_string(format!("/proc/self/fdinfo/{fd}"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("inotify "))
            .filter_map(|l| {
                l.split_whitespace().find_map(|t| t.strip_prefix("ino:")).and_then(|h| u64::from_str_radix(h, 16).ok())
            })
            .collect()
    };
    let (ino1, ino2) = (fs::metadata(&dir1).unwrap().ino(), fs::metadata(&dir2).unwrap().ino());
    assert!(fdinfo_inodes(w.fd().unwrap()).contains(&ino1));

    // Retarget `alias -> dir2` with NO watched parent directory.
    let tmp = base.join("alias-tmp");
    std::os::unix::fs::symlink(&dir2, &tmp).unwrap();
    fs::rename(&tmp, &alias).unwrap();
    assert!(w.drain().is_empty(), "unwatched parent produced no inotify event");

    // Refresh sees the root inode changed, schedules watch_rebind + watch_gen bump, and sync_watches rebinds kernel fd.
    assert!(app.tree.refresh());
    assert!(app.tree.row_index(&alias.join("f2.txt")).is_some());
    assert!(app.tree.has_watch_rebind());
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    assert!(!resync && w.fully_watched() && !app.tree.has_watch_rebind());

    let after = fdinfo_inodes(w.fd().unwrap());
    assert!(after.contains(&ino2) && !after.contains(&ino1), "kernel fdinfo rebound from {ino1} to {ino2}: {after:?}");
    fs::write(dir2.join("live.txt"), "live\n").unwrap();
    assert!(w.drain().dirs.contains(&alias), "rebound watch receives events from dir2");
    fs::write(dir1.join("stale.txt"), "stale\n").unwrap();
    assert!(w.drain().dirs.is_empty(), "old dir1 delivers no events");
    let _ = (app.git.quit(), fs::remove_dir_all(&base));
}

#[test]
fn fast_open_skips_read_dir_and_preserves_filter_and_root_selected() {
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("alias-fast-open")).unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    // 1. Unchanged regular visible file opens via fast path without calling read_dir(&root), clearing root_selected.
    let list_gate = root.join(".frn-list");
    let _ul = (Unhold(list_gate.clone()), hold(&list_gate));
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Enter);
    assert!(doc_is(&app, "a.rs") && app.opening.is_none() && !app.tree.busy());
    assert!(!app.tree.root_selected, "fast open cleared root_selected");
    assert_eq!(waiting(&list_gate), 0, "fast open did not call read_dir(&root)");
    let keys = app.tree.listed(&root.join("a.rs"));
    app.tree.select_root();
    assert!(app.tree.root_selected);
    app.tree.reveal_opened(&root.join("a.rs"), keys, None);
    assert!(!app.tree.root_selected, "reveal_opened cleared root_selected without read_dir");
    assert_eq!(waiting(&list_gate), 0, "reveal_opened fast path did not call read_dir(&root)");
    drop(_ul);

    // 2. Active recursive filter preserves filter state when opening a matching file.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    type_text(&mut app, "z.toml");
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && doc_is(a, "z.toml")));
    assert_eq!(app.tree.filter, "z.toml", "active recursive filter preserved on open");
    assert!(!app.tree.root_selected);
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn second_refusal_and_timeout_refuse_f2_right_ctrl_n_delete() {
    let _w2a = w2a_hold_guard();
    struct Unrefuse(PathBuf);
    impl Drop for Unrefuse {
        fn drop(&mut self) {
            refuse(&self.0, false);
        }
    }
    let root = fs::canonicalize(fixture("alias-refusal-timeout")).unwrap();
    let (dir1, dir2, alias) = (root.join("dir1"), root.join("dir2"), root.join("alias"));
    fs::create_dir_all(&dir1).unwrap();
    fs::create_dir_all(&dir2).unwrap();
    fs::write(dir1.join("shared.txt"), "same\n").unwrap();
    fs::hard_link(dir1.join("shared.txt"), dir2.join("shared.txt")).unwrap();
    std::os::unix::fs::symlink(&dir1, &alias).unwrap();
    let alias_file = alias.join("shared.txt");
    let (mut app, _trash) = trash_app(&root);
    assert!(until(&mut app, |a| !a.tree.busy()));
    pick(&mut app, "alias");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&alias_file).is_some()));

    // Trigger a refused check on `alias` during reveal_opened so `alias` enters `stale` with old key1 still cached.
    app.tree.sel = 1 + app.tree.row_index(&alias_file).unwrap();
    press(&mut app, KeyCode::Up);
    let pin_gate = alias.join(".frn-pin");
    let _up = (Unhold(pin_gate.clone()), hold(&pin_gate));
    let unref = Unrefuse(alias.clone());
    let (alias_bg, dir2_bg, gate_bg) = (alias.clone(), dir2.clone(), pin_gate.clone());
    let swapper = std::thread::spawn(move || {
        wait_at(&gate_bg);
        fs::remove_file(&alias_bg).unwrap();
        std::os::unix::fs::symlink(&dir2_bg, &alias_bg).unwrap();
        refuse(&alias_bg, true);
        release(&gate_bg);
    });
    press(&mut app, KeyCode::Enter);
    swapper.join().unwrap();
    assert!(doc_is(&app, "shared.txt") && app.tree.retry_waits());

    // 1. Second refusal: F2, Right-on-file, and Delete on `alias/shared.txt` (child inside stale `alias`) MUST refuse!
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(alias_file.clone()));
    for key in [KeyCode::F(2), KeyCode::Right, KeyCode::Delete] {
        press(&mut app, key);
        assert!(app.naming.is_none() && app.prompt.is_none(), "{key:?} refused stale capture on second refusal");
        assert!(msg(&app).contains("still refreshing"), "{key:?}: {}", msg(&app));
    }

    // 2. Timeout through capture: lift refusal, hold `alias/.frn-list` so sync times out -> MUST still refuse!
    let list_gate = alias.join(".frn-list");
    let _ul = (Unhold(list_gate.clone()), hold(&list_gate));
    drop(unref);
    press(&mut app, KeyCode::F(2));
    assert!(app.naming.is_none(), "F2 refused stale capture on sync timeout");
    assert!(msg(&app).contains("still refreshing"), "F2 timeout: {}", msg(&app));
    press(&mut app, KeyCode::Delete);
    assert!(app.prompt.is_none(), "Delete refused stale capture on sync timeout");

    // Also test Ctrl-N on stale `root` under BOTH second refusal AND timeout through capture!
    let unref_root = Unrefuse(root.clone());
    refuse(&root, true);
    for _ in 0..50 {
        app.tree.refresh();
        app.tree.poll();
        if app.tree.retry_waits() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    app.tree.select_root();
    ctrl(&mut app, 'n');
    assert!(app.naming.is_none(), "Ctrl-N refused stale capture on second refusal");
    assert!(msg(&app).contains("still refreshing"), "Ctrl-N refusal: {}", msg(&app));
    let root_list_gate = root.join(".frn-list");
    let _url = (Unhold(root_list_gate.clone()), hold(&root_list_gate));
    drop(unref_root);
    ctrl(&mut app, 'n');
    assert!(app.naming.is_none(), "Ctrl-N refused stale capture on sync timeout");
    assert!(msg(&app).contains("still refreshing"), "Ctrl-N timeout: {}", msg(&app));
    drop(_url);

    // 3. Release hold -> Right-on-file, Ctrl-N, and Delete all succeed against dir2 (leaving dir1 untouched)!
    drop(_ul);
    assert!(until(&mut app, |a| !a.tree.busy()));
    app.tree.root_selected = false;
    pick(&mut app, "shared.txt");
    press(&mut app, KeyCode::Right);
    assert!(
        matches!(app.naming, Some((crate::app::Naming::Rename(..), _))),
        "Right-on-file opened rename after settle"
    );
    for _ in 0.."shared.txt".len() {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "right_renamed.txt");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && dir2.join("right_renamed.txt").is_file()));
    assert!(dir1.join("shared.txt").is_file());

    // Delete `right_renamed.txt` in dir2.
    pick(&mut app, "right_renamed.txt");
    press(&mut app, KeyCode::Delete);
    assert!(matches!(app.prompt, Some(Prompt::Delete(..))), "Delete opened after settle");
    confirm_prompt(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && !dir2.join("right_renamed.txt").exists()));

    // Ctrl-N inside alias creates in dir2.
    pick(&mut app, "alias");
    ctrl(&mut app, 'n');
    assert!(matches!(app.naming, Some((crate::app::Naming::New(..), _))), "Ctrl-N opened after settle");
    type_text(&mut app, "created_dir2.txt");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && dir2.join("created_dir2.txt").is_file()));
    assert!(!dir1.join("created_dir2.txt").exists());
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn ctrl_n_on_vanished_folder_refuses_instead_of_neighbor() {
    let _w2a = w2a_hold_guard();
    struct Unrefuse(PathBuf);
    impl Drop for Unrefuse {
        fn drop(&mut self) {
            refuse(&self.0, false);
        }
    }
    let root = fs::canonicalize(fixture("alias-vanished-dir")).unwrap();
    let (dir_a, dir_b) = (root.join("A"), root.join("B"));
    fs::create_dir_all(&dir_b).unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    // Put `root` in stale via a refused check while `A` is selected (neighbor `B` sits right below `A`).
    let unref = Unrefuse(root.clone());
    refuse(&root, true);
    for _ in 0..50 {
        app.tree.refresh();
        app.tree.poll();
        if app.tree.retry_waits() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.tree.retry_waits());
    drop(unref);

    // Delete `A` on disk, select `A` in the stale tree, and press Ctrl-N: sync refreshes `root` (moving selection to
    // neighbor `B`), and Ctrl-N MUST report "that folder is gone" instead of opening Naming::New on `B`!
    fs::remove_dir_all(&dir_a).unwrap();
    pick(&mut app, "A");
    ctrl(&mut app, 'n');
    assert!(app.naming.is_none(), "Ctrl-N must not retarget vanished folder A to neighbor B");
    assert_eq!(msg(&app), "that folder is gone");
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(dir_b));
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn timed_out_reveal_keeps_want_across_a_late_listing_and_keys_right_cancel() {
    let _w2a = w2a_hold_guard();
    // Part A: Timed-out fast open (`ca/.frn-list` held while a new item comes into `ca`) retains `want` so the
    // opened file `ca/cb/file.txt` is re-selected after `ca` finishes, instead of drifting to neighbor.
    let root = fs::canonicalize(fixture("alias-reveal-split")).unwrap();
    let (ca, cb) = (root.join("ca"), root.join("ca/cb"));
    fs::create_dir_all(&cb).unwrap();
    let file = cb.join("file.txt");
    fs::write(&file, "nested\n").unwrap();
    let mut app = App::new(root.clone());
    for dir in [&ca, &cb] {
        assert!(until(&mut app, |a| !a.tree.busy()));
        app.tree.sel = app.tree.row_index(dir).unwrap();
        press(&mut app, KeyCode::Right);
    }
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&file).is_some()));
    app.tree.sel = 1 + app.tree.row_index(&file).unwrap();
    press(&mut app, KeyCode::Up);

    let ca_gate = ca.join(".frn-list");
    let _uc = (Unhold(ca_gate.clone()), hold(&ca_gate));
    fs::write(ca.join("sib.txt"), "new\n").unwrap();
    press(&mut app, KeyCode::Enter);
    assert!(doc_is(&app, "file.txt") && app.opening.is_none());
    assert!(waiting(&ca_gate) > 0, "ca check saw its stamp change and hit list_gate (timed out)");
    assert!(app.tree.has_want(), "timed-out reveal_opened kept want");
    drop(_uc);
    assert!(until(&mut app, |a| !a.tree.busy()
        && a.tree.row_index(&ca.join("sib.txt")).is_some()
        && a.tree.row_index(&file).is_some()));
    assert_eq!(
        app.tree.selected().map(|r| r.path()),
        Some(file.clone()),
        "timed-out reveal_opened preserved want across the late listing of ca"
    );

    // Part B: Explicit Right-on-file while a reveal is pending cancels `want` directly (without `pick()`'s Up key!).
    let a_gate = root.join("A/.frn-list");
    let _ua = (Unhold(a_gate.clone()), hold(&a_gate));
    let target = root.join("A/late_key.txt");
    fs::write(&target, "k\n").unwrap();
    app.tree.reveal(&target);
    assert!(waiting(&a_gate) > 0 && app.tree.has_want(), "reveal left pending want");
    app.focus = Focus::Tree;
    app.tree.sel = app.tree.row_index(&root.join("a.rs")).unwrap();
    assert!(app.tree.has_want(), "direct selection kept pending want before Right");
    press(&mut app, KeyCode::Right); // Right-on-file dispatches rename and must cancel pending `want`.
    assert!(!app.tree.has_want(), "Right-on-file itself cleared pending want");
    assert!(matches!(app.naming, Some((crate::app::Naming::Rename(..), _))));
    press(&mut app, KeyCode::Esc);
    drop(_ua);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&target).is_some()));
    assert_eq!(
        app.tree.selected().map(|r| r.name.as_str()),
        Some("a.rs"),
        "Right-on-file cancelled pending want so late listing did not hijack selection"
    );
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn collapse_and_reopen_preserves_nested_expansion() {
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("alias-collapse-reopen")).unwrap();
    let america = root.join("America");
    let argentina = america.join("Argentina");
    let buenos = argentina.join("Buenos_Aires");
    fs::create_dir_all(&argentina).unwrap();
    fs::write(america.join("New_York"), "ny\n").unwrap();
    fs::write(&buenos, "ba\n").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    // Expand America, then Argentina -> Buenos_Aires visible.
    pick(&mut app, "America");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&argentina).is_some()));
    pick(&mut app, "Argentina");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&buenos).is_some()));

    // Collapse America -> Argentina and Buenos_Aires hidden, but Argentina stays remembered in `open`.
    pick(&mut app, "America");
    press(&mut app, KeyCode::Left);
    assert!(app.tree.row_index(&argentina).is_none() && app.tree.row_index(&buenos).is_none());

    // Reopen America -> Argentina MUST be restored expanded with Buenos_Aires visible!
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&buenos).is_some()));
    assert!(app.tree.rows.shape(app.tree.row_index(&argentina).unwrap()).1, "Argentina restored expanded");

    // Collapse America, delete America on disk, refresh -> America & Argentina pruned cleanly; recreated America
    // opens collapsed (does NOT inherit deleted Argentina expansion).
    pick(&mut app, "America");
    press(&mut app, KeyCode::Left);
    fs::remove_dir_all(&america).unwrap();
    assert!(app.tree.refresh());
    assert!(app.tree.row_index(&america).is_none());
    fs::create_dir_all(&argentina).unwrap();
    fs::write(america.join("New_York"), "ny2\n").unwrap();
    fs::write(&buenos, "ba2\n").unwrap();
    assert!(app.tree.refresh());
    pick(&mut app, "America");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&argentina).is_some()));
    assert!(!app.tree.rows.shape(app.tree.row_index(&argentina).unwrap()).1, "pruned after confirmed deletion");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn set_root_carries_watch_rebind_and_rebinds_retained_doc_alias() {
    use std::os::unix::fs::MetadataExt;
    let _w2a = w2a_hold_guard();
    let base = fs::canonicalize(fixture("alias-set-root-rebind")).unwrap();
    let (dir1, dir2, other, alias) = (base.join("dir1"), base.join("dir2"), base.join("other"), base.join("alias"));
    for d in [&dir1, &dir2, &other] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(dir1.join("doc.txt"), "one\n").unwrap();
    fs::write(dir2.join("doc.txt"), "two\n").unwrap();
    fs::write(other.join("x.txt"), "x\n").unwrap();
    std::os::unix::fs::symlink(&dir1, &alias).unwrap();

    let mut app = App::new(alias.clone());
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&alias.join("doc.txt")).is_some()));
    open_file(&mut app, "doc.txt");
    let Some(mut w) = crate::watch::Watcher::new() else { return };
    let (mut resync, mut stamp) = (true, None);
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    let (ino1, ino2) = (fs::metadata(&dir1).unwrap().ino(), fs::metadata(&dir2).unwrap().ino());

    // Retarget `alias -> dir2`, then switch root to `other` BEFORE `sync_watches` runs (while `doc` still retains
    // `alias` in `app.watch_parents()`!). `set_root` must carry watch_rebind for `alias` so `sync_watches` rebinds it.
    let tmp = base.join("alias-tmp");
    std::os::unix::fs::symlink(&dir2, &tmp).unwrap();
    fs::rename(&tmp, &alias).unwrap();
    bar_type(&mut app, other.to_str().unwrap());
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && a.tree.root == other));
    assert!(app.tree.has_watch_rebind(), "set_root carried rebind for retained doc alias parent");
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    let fdinfo = fs::read_to_string(format!("/proc/self/fdinfo/{}", w.fd().unwrap())).unwrap_or_default();
    let inodes: std::collections::HashSet<u64> = fdinfo
        .lines()
        .filter(|l| l.starts_with("inotify "))
        .filter_map(|l| {
            l.split_whitespace().find_map(|t| t.strip_prefix("ino:")).and_then(|h| u64::from_str_radix(h, 16).ok())
        })
        .collect();
    assert!(inodes.contains(&ino2) && !inodes.contains(&ino1), "retained doc alias watch rebound to dir2: {inodes:?}");
    let _ = (app.git.quit(), fs::remove_dir_all(&base));
}

#[test]
fn fast_open_inside_nested_open_folders_skips_read_dir() {
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("alias-nested-fast")).unwrap();
    let (ca, cb) = (root.join("ca"), root.join("ca/cb"));
    fs::create_dir_all(&cb).unwrap();
    let file = cb.join("inside.rs");
    fs::write(&file, "fn inside() {}\n").unwrap();
    let mut app = App::new(root.clone());
    // Open `ca`, which holds only `cb`, and then `cb`: each is its own row and is in `open`.
    for dir in [&ca, &cb] {
        assert!(until(&mut app, |a| !a.tree.busy()));
        app.tree.sel = app.tree.row_index(dir).unwrap();
        press(&mut app, KeyCode::Right);
    }
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&file).is_some()));

    // Opening already-visible `ca/cb/inside.rs` must hit the fast path without calling `read_dir` on `root`, `ca` or
    // `cb`!
    let (root_gate, ca_gate, cb_gate) = (root.join(".frn-list"), ca.join(".frn-list"), cb.join(".frn-list"));
    let _ur = (Unhold(root_gate.clone()), hold(&root_gate));
    let _ua = (Unhold(ca_gate.clone()), hold(&ca_gate));
    let _uc = (Unhold(cb_gate.clone()), hold(&cb_gate));
    pick(&mut app, "inside.rs");
    press(&mut app, KeyCode::Enter);
    assert!(doc_is(&app, "inside.rs") && app.opening.is_none() && !app.tree.busy());
    assert_eq!(
        (waiting(&root_gate), waiting(&ca_gate), waiting(&cb_gate)),
        (0, 0, 0),
        "fast path skipped read_dir inside nested open folders"
    );
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn double_root_switch_rebinds_external_doc_alias() {
    use std::os::unix::fs::MetadataExt;
    let _w2a = w2a_hold_guard();
    let base = fs::canonicalize(fixture("alias-double-root")).unwrap();
    let (dir1, dir2, other1, other2, alias) =
        (base.join("dir1"), base.join("dir2"), base.join("other1"), base.join("other2"), base.join("alias"));
    for d in [&dir1, &dir2, &other1, &other2] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(dir1.join("doc.txt"), "one\n").unwrap();
    fs::write(dir2.join("doc.txt"), "two\n").unwrap();
    fs::write(other1.join("o1.txt"), "1\n").unwrap();
    fs::write(other2.join("o2.txt"), "2\n").unwrap();
    std::os::unix::fs::symlink(&dir1, &alias).unwrap();

    let mut app = App::new(alias.clone());
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&alias.join("doc.txt")).is_some()));
    open_file(&mut app, "doc.txt");
    let Some(mut w) = crate::watch::Watcher::new() else { return };
    let (mut resync, mut stamp) = (true, None);
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    let (ino1, ino2) = (fs::metadata(&dir1).unwrap().ino(), fs::metadata(&dir2).unwrap().ino());

    // Switch 1: unrelated root `other1` (now doc parent `alias` is OUTSIDE `tree.root`).
    bar_type(&mut app, other1.to_str().unwrap());
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && a.tree.root == other1));
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));

    // Retarget `alias -> dir2` while rooted at `other1`, then Switch 2: unrelated root `other2`!
    let tmp = base.join("alias-tmp");
    std::os::unix::fs::symlink(&dir2, &tmp).unwrap();
    fs::rename(&tmp, &alias).unwrap();
    bar_type(&mut app, other2.to_str().unwrap());
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && a.tree.root == other2));
    assert!(app.tree.has_watch_rebind(), "second root switch rebinds retained external doc parent");
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));

    let fdinfo = fs::read_to_string(format!("/proc/self/fdinfo/{}", w.fd().unwrap())).unwrap_or_default();
    let inodes: std::collections::HashSet<u64> = fdinfo
        .lines()
        .filter(|l| l.starts_with("inotify "))
        .filter_map(|l| {
            l.split_whitespace().find_map(|t| t.strip_prefix("ino:")).and_then(|h| u64::from_str_radix(h, 16).ok())
        })
        .collect();
    assert!(inodes.contains(&ino2) && !inodes.contains(&ino1), "external doc alias rebound to dir2: {inodes:?}");
    let _ = (app.git.quit(), fs::remove_dir_all(&base));
}

#[test]
fn watcher_timeout_and_failed_refresh_refuse_mutation_capture() {
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("alias-watch-timeout")).unwrap();
    let dir_a = root.join("A");
    let inner = dir_a.join("inner.md");
    let (mut app, _trash) = trash_app(&root);
    assert!(until(&mut app, |a| !a.tree.busy()));
    pick(&mut app, "A");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&inner).is_some()));

    // Part A: Watcher-started refresh (`refresh_dirs`) times out on `root/.frn-list` -> mutations refuse!
    let root_gate = root.join(".frn-list");
    let _ur = (Unhold(root_gate.clone()), hold(&root_gate));
    app.tree.refresh_dirs(std::slice::from_ref(&root));
    assert!(waiting(&root_gate) > 0, "watcher read blocked on root");
    app.tree.sel = app.tree.row_index(&root.join("a.rs")).unwrap();
    for key in [KeyCode::F(2), KeyCode::Right, KeyCode::Delete] {
        press(&mut app, key);
        assert!(app.naming.is_none() && app.prompt.is_none(), "{key:?} must refuse while watcher read is in flight");
        assert!(msg(&app).contains("still refreshing"), "{key:?}: {}", msg(&app));
    }
    ctrl(&mut app, 'n');
    assert!(app.naming.is_none() && msg(&app).contains("still refreshing"), "Ctrl-N refused during watcher read");
    drop(_ur);
    assert!(until(&mut app, |a| !a.tree.busy()));

    // Part B: Failed refresh (`chmod 000` on `A`) retains old rows but stays stale -> mutations inside `A` refuse!
    lock(&dir_a, true);
    if fs::read_dir(&dir_a).is_ok() {
        lock(&dir_a, false);
        let _ = (app.git.quit(), fs::remove_dir_all(&root));
        return;
    }
    app.tree.refresh();
    assert!(app.tree.unreadable(&dir_a), "A refresh failed while retaining old rows");
    app.tree.sel = app.tree.row_index(&inner).unwrap();
    for key in [KeyCode::F(2), KeyCode::Right, KeyCode::Delete] {
        press(&mut app, key);
        assert!(app.naming.is_none() && app.prompt.is_none(), "{key:?} must refuse on failed-refresh folder");
        assert!(msg(&app).contains("still refreshing"), "{key:?}: {}", msg(&app));
    }
    app.tree.sel = app.tree.row_index(&dir_a).unwrap();
    ctrl(&mut app, 'n');
    assert!(app.naming.is_none() && msg(&app).contains("still refreshing"), "Ctrl-N refused on failed folder");
    lock(&dir_a, false);
    ctrl(&mut app, 'n');
    assert!(matches!(app.naming, Some((crate::app::Naming::New(..), _))), "Ctrl-N succeeds once A is readable again");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn filtered_ctrl_n_refuses_vanished_folder() {
    let _w2a = w2a_hold_guard();
    struct Unrefuse(PathBuf);
    impl Drop for Unrefuse {
        fn drop(&mut self) {
            refuse(&self.0, false);
        }
    }
    let root = fs::canonicalize(fixture("alias-filtered-vanish")).unwrap();
    let dir_a = root.join("A");
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    // Enter recursive filter selecting folder `A`.
    app.tree.select_root();
    type_text(&mut app, "A");
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(dir_a.clone()));

    // Mark `root` stale via refused refresh, then delete `A` on disk while search still displays old row `A`.
    let unref = Unrefuse(root.clone());
    refuse(&root, true);
    for _ in 0..50 {
        app.tree.refresh();
        app.tree.poll();
        if app.tree.retry_waits() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(unref);
    fs::remove_dir_all(&dir_a).unwrap();

    // Ctrl-N syncs `root` (confirming `A` absent!) before next search batch -> MUST report "that folder is gone"!
    ctrl(&mut app, 'n');
    assert!(app.naming.is_none(), "filtered Ctrl-N must not open dialog for confirmed-gone folder");
    assert_eq!(msg(&app), "that folder is gone");
    // Delete and F2 on vanished filtered `A` also report "that item is gone"!
    press(&mut app, KeyCode::F(2));
    assert!(app.naming.is_none() && msg(&app) == "that item is gone");
    press(&mut app, KeyCode::Delete);
    assert!(app.prompt.is_none() && msg(&app) == "that item is gone");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn unrelated_layout_preserves_want_until_pending_ancestor_settles() {
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("alias-pending-split")).unwrap();
    let (ca, cb, dir_b) = (root.join("ca"), root.join("ca/cb"), root.join("b"));
    fs::create_dir_all(&cb).unwrap();
    let file = cb.join("file.txt");
    fs::write(&file, "nested\n").unwrap();
    let mut app = App::new(root.clone());
    for dir in [&ca, &cb] {
        assert!(until(&mut app, |a| !a.tree.busy()));
        app.tree.sel = app.tree.row_index(dir).unwrap();
        press(&mut app, KeyCode::Right);
    }
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&file).is_some()));
    pick(&mut app, "b");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy()));

    // Select `ca/cb/file.txt` (updating preview), hold `ca/.frn-list`, add `ca/sib.txt`, and press Enter so
    // `reveal_opened` times out with `ca` still pending and `want = Some(file)`.
    app.tree.sel = 1 + app.tree.row_index(&file).unwrap();
    press(&mut app, KeyCode::Up);
    let ca_gate = ca.join(".frn-list");
    let _uc = (Unhold(ca_gate.clone()), hold(&ca_gate));
    fs::write(ca.join("sib.txt"), "new\n").unwrap();
    press(&mut app, KeyCode::Enter);
    assert!(doc_is(&app, "file.txt") && app.tree.has_want() && waiting(&ca_gate) > 0);

    // Trigger an UNRELATED folder (`b`) refresh + layout while `ca` is still pending and old layout still shows `file`.
    fs::write(dir_b.join("unrelated.txt"), "u\n").unwrap();
    assert!(app.tree.refresh_dirs(std::slice::from_ref(&dir_b)));
    assert!(app.tree.row_index(&dir_b.join("unrelated.txt")).is_some(), "unrelated b laid out");
    assert!(app.tree.has_want(), "unrelated layout did NOT consume want while pending ancestor ca has not settled");

    // Release `ca` -> its listing arrives -> `file.txt` stays selected!
    drop(_uc);
    assert!(until(&mut app, |a| !a.tree.busy()
        && a.tree.row_index(&ca.join("sib.txt")).is_some()
        && a.tree.row_index(&file).is_some()));
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(file));
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn accepted_build_read_in_flight_refuses_stale_capture() {
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("alias-inflight-stale")).unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    pick(&mut app, "a.rs");
    let _hr = (Unhold(root.clone()), hold(&root));
    // `build()` accepts the read of `root` (putting `root` in `reading` without marking `stale`) and times out!
    app.tree.build();
    assert!(app.tree.busy());
    // Ctrl-N, F2, Right-on-file, and Delete MUST refuse stale identity capture while `root`'s read is still in flight.
    ctrl(&mut app, 'n');
    assert!(app.naming.is_none() && msg(&app).contains("refreshing"));
    press(&mut app, KeyCode::F(2));
    assert!(app.naming.is_none() && msg(&app).contains("refreshing"));
    press(&mut app, KeyCode::Right);
    assert!(app.naming.is_none() && msg(&app).contains("refreshing"));
    press(&mut app, KeyCode::Delete);
    assert!(app.prompt.is_none() && msg(&app).contains("refreshing"));
    drop(_hr);
    assert!(until(&mut app, |a| !a.tree.busy()));
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn filtered_action_refuses_stale_capture_during_replacement_scan() {
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("alias-replace-scan")).unwrap();
    let deep = root.join("sub/deep");
    fs::create_dir_all(&deep).unwrap();
    fs::write(root.join("sub/side.txt"), "s\n").unwrap();
    let leaf = deep.join("needle.txt");
    fs::write(&leaf, "n\n").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    // Enter recursive filter matching collapsed `sub/deep/needle.txt` (`sub` is NOT expanded in normal `lists`).
    app.tree.select_root();
    type_text(&mut app, "needle");
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(leaf.clone()));

    // Hold replacement scan on `root/.frn-filter` and trigger `build()` so `search.dirty` resets to `false`
    // while `search.replacing` is `true` and `root` itself settles normally!
    let gate = root.join(".frn-filter");
    let _hg = (Unhold(gate.clone()), hold(&gate));
    fs::remove_file(&leaf).unwrap();
    app.tree.build();
    assert!(until(&mut app, |a| !a.tree.busy()));
    assert!(app.tree.scanning(), "replacement scan parked on gate");

    // Ctrl-N (`sub/deep`), F2 (`leaf`), and Delete (`leaf`) MUST refuse stale capture while replacement scan runs!
    ctrl(&mut app, 'n');
    assert!(app.naming.is_none() && msg(&app).contains("refreshing"));
    press(&mut app, KeyCode::F(2));
    assert!(app.naming.is_none() && msg(&app).contains("refreshing"));
    press(&mut app, KeyCode::Delete);
    assert!(app.prompt.is_none() && msg(&app).contains("refreshing"));

    drop(_hg);
    wait_filter(&mut app.tree);
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn file_replaced_by_dir_same_name_refuses_rename_and_delete() {
    let root = fs::canonicalize(fixture("alias-file-to-dir")).unwrap();
    let target = root.join("a.rs");
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    pick(&mut app, "a.rs");

    // Replace file `a.rs` with a directory named `a.rs`, mark `root` stale so `sync_tree_target` refreshes `root`.
    fs::remove_file(&target).unwrap();
    fs::create_dir(&target).unwrap();
    app.tree.refresh_dirs(std::slice::from_ref(&root));
    // Re-simulate pressing Right/F2/Delete with stale selected file kind before layout, or even after layout:
    // verify `settled_item(&target, false)` rejects the directory at `a.rs`!
    assert!(app.tree.settled_item(&target, false).is_none(), "file kind rejected when directory replaced it");
    assert!(app.tree.settled_item(&target, true).is_some(), "directory kind accepted for the new directory");

    // Now test the live UI path: recreate file `a.rs`, refresh, select it, replace with dir while `root` is stale
    // (via active filter or before refresh), then press Right / F2 / Delete -> MUST refuse with "that item is gone"!
    fs::remove_dir(&target).unwrap();
    fs::write(&target, "fn a() {}\n").unwrap();
    app.tree.build();
    assert!(until(&mut app, |a| !a.tree.busy()));
    app.tree.select_root();
    type_text(&mut app, "a.rs");
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.selected().map(|r| (r.path(), r.dir)), Some((target.clone(), false)));

    fs::remove_file(&target).unwrap();
    fs::create_dir(&target).unwrap();
    // Refresh normal `root` so `self.lists[root]` has `a.rs` as a directory while filtered `rows` still shows file!
    app.tree.refresh_dirs(std::slice::from_ref(&root));
    assert!(until(&mut app, |a| !a.tree.busy()));
    press(&mut app, KeyCode::Right);
    assert!(app.naming.is_none() && msg(&app) == "that item is gone");
    press(&mut app, KeyCode::F(2));
    assert!(app.naming.is_none() && msg(&app) == "that item is gone");
    press(&mut app, KeyCode::Delete);
    assert!(app.prompt.is_none() && msg(&app) == "that item is gone");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn filtered_ctrl_n_on_a_replaced_folder_uses_fresh_parent_key() {
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("alias-replaced-create")).unwrap();
    let (ca, cb) = (root.join("ca"), root.join("ca/cb"));
    fs::create_dir_all(&cb).unwrap();
    fs::write(cb.join("leaf.txt"), "x\n").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    // Enter recursive filter selecting folder `ca`, which holds only `cb` and is a row of the normal `root` listing.
    app.tree.select_root();
    type_text(&mut app, "ca");
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.selected().map(|r| (r.path(), r.dir)), Some((ca.clone(), true)));
    let old_key = app.tree.creation_key(&ca).flatten().unwrap();

    // Replace `ca` on disk with a brand-new inode while holding the replacement filter scan at `.frn-filter`.
    let gate = root.join(".frn-filter");
    let _hg = (Unhold(gate.clone()), hold(&gate));
    let tmp = root.join("ca_new");
    fs::create_dir_all(tmp.join("cb")).unwrap();
    fs::write(tmp.join("cb/leaf.txt"), "y\n").unwrap();
    fs::remove_dir_all(&ca).unwrap();
    fs::rename(&tmp, &ca).unwrap();
    app.tree.build();
    assert!(until(&mut app, |a| !a.tree.busy()));
    let new_key = app.tree.creation_key(&ca).flatten().unwrap();
    assert_ne!(new_key, old_key, "the settled root listing must supply the fresh key of ca");

    // Ctrl-N on filtered `ca` MUST capture `new_key` and create `created.txt` cleanly on Enter (not stale-key error!).
    ctrl(&mut app, 'n');
    assert!(
        matches!(app.naming.as_ref(), Some((app::Naming::New(d, k), _)) if *d == ca && *k == Some(new_key)),
        "Ctrl-N captured the fresh folder key of ca"
    );
    type_text(&mut app, "created.txt");
    press(&mut app, KeyCode::Enter);
    drop(_hg);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(ca.join("created.txt").is_file(), "file created cleanly without stale folder-key rejection");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn file_replaced_by_a_dir_in_an_open_folder_refuses_right_f2_and_delete() {
    let root = fs::canonicalize(fixture("alias-file-replace")).unwrap();
    let etc = root.join("etc");
    let profile = etc.join("profile");
    fs::create_dir_all(&etc).unwrap();
    fs::write(&profile, "export PATH\n").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    // `etc` is open, so the settled listing of `etc` decides. Select file `etc/profile` in the filter.
    pick(&mut app, "etc");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&profile).is_some()));
    app.tree.select_root();
    type_text(&mut app, "profile");
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.selected().map(|r| (r.path(), r.dir)), Some((profile.clone(), false)));

    // Replace file `etc/profile` with directory `etc/profile` -> the settled `etc` listing has a dir row there!
    fs::remove_file(&profile).unwrap();
    fs::create_dir(&profile).unwrap();
    app.tree.refresh_dirs(std::slice::from_ref(&etc));
    assert!(until(&mut app, |a| !a.tree.busy()));

    // Right, F2, and Delete MUST all see the settled dir row kind and refuse with "that item is gone"!
    press(&mut app, KeyCode::Right);
    assert!(app.naming.is_none() && msg(&app) == "that item is gone");
    press(&mut app, KeyCode::F(2));
    assert!(app.naming.is_none() && msg(&app) == "that item is gone");
    press(&mut app, KeyCode::Delete);
    assert!(app.prompt.is_none() && msg(&app) == "that item is gone");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn vanished_file_in_an_open_folder_refuses_actions() {
    let root = fs::canonicalize(fixture("alias-vanish-open")).unwrap();
    let tests_dir = root.join("tests");
    let other_dir = tests_dir.join("other");
    let target = tests_dir.join("helper.py");
    fs::create_dir_all(&other_dir).unwrap();
    fs::write(&target, "print('probe')\n").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    // Open `tests`, so its settled listing decides, then select file `tests/helper.py` in the filter.
    pick(&mut app, "tests");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&target).is_some()));
    app.tree.select_root();
    type_text(&mut app, "helper.py");
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.selected().map(|r| (r.path(), r.dir)), Some((target.clone(), false)));

    // Delete `tests/helper.py` -> `tests` now holds only the folder `other/` (still on its own row), while the
    // filtered `rows` still hold the stale file row!
    fs::remove_file(&target).unwrap();
    app.tree.refresh_dirs(std::slice::from_ref(&tests_dir));
    assert!(until(&mut app, |a| !a.tree.busy()));

    // Right, F2, and Delete MUST consult the settled listing of `tests` and refuse with "that item is gone"!
    press(&mut app, KeyCode::Right);
    assert!(app.naming.is_none() && msg(&app) == "that item is gone");
    press(&mut app, KeyCode::F(2));
    assert!(app.naming.is_none() && msg(&app) == "that item is gone");
    press(&mut app, KeyCode::Delete);
    assert!(app.prompt.is_none() && msg(&app) == "that item is gone");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

/// Selects the file `leaf` of the closed folder `dir` with the filter `query` from the root, and checks that the tree
/// neither lists nor watches `dir`: only the preview of the file watches it.
fn filter_to_closed_file(app: &mut App, query: &str, dir: &Path, leaf: &Path) {
    app.tree.select_root();
    type_text(app, query);
    wait_filter(&mut app.tree);
    // Up to the folder row and Down to the file, as a user moves, so the preview shows the file.
    press(app, KeyCode::Up);
    press(app, KeyCode::Down);
    assert_eq!(app.tree.selected().map(|r| (r.path(), r.dir)), Some((leaf.to_path_buf(), false)));
    assert!(!app.tree.watch_dirs().any(|d| d == dir), "a closed folder takes no tree watch");
    assert!(until(app, |a| a.watch_dirs().iter().any(|d| d == dir)), "the preview watches the folder of its file");
}

/// The watch of the closed folder `dir` sees a change, and the scan that it starts waits at `gate`.
fn watch_hit_with_scan_held(app: &mut App, dir: &Path, gate: &Path) {
    hold(gate);
    app.refresh_watched(&[dir.to_path_buf()], &|| false);
    app.poll(&|| false);
    wait_at(gate);
    assert!(app.tree.scanning(), "the change in the closed folder starts a scan");
}

/// Up and Down until the row of `path` is selected.
fn select_row(app: &mut App, path: &Path) {
    let i = app.tree.row_index(path).expect("the row shows");
    for _ in 0..8 {
        if app.tree.selected().is_some_and(|r| r.path_eq(path)) {
            return;
        }
        press(app, if app.tree.sel < i || app.tree.root_selected { KeyCode::Down } else { KeyCode::Up });
    }
    panic!("{} is not selected", path.display());
}

/// While the scan waits, the stale file row `leaf` still shows and gives no item to Right, F2 or Delete.
fn stale_row_refuses_keys(app: &mut App, leaf: &Path) {
    select_row(app, leaf);
    assert!(!app.tree.selected().unwrap().dir, "the row is the old file row");
    for code in [KeyCode::Right, KeyCode::F(2), KeyCode::Delete] {
        app.msg = None;
        press(app, code);
        assert!(app.naming.is_none() && app.prompt.is_none(), "{code:?} opens nothing");
        assert_eq!(msg(app), "folder is still refreshing; try again", "{code:?}");
    }
}

#[test]
fn file_replaced_by_a_dir_in_a_closed_folder_rescans_the_filter_and_refuses_stale_actions() {
    let root = fs::canonicalize(fixture("alias-replace-closed")).unwrap();
    let (etc, gate) = (root.join("etc"), root.join(".frn-filter"));
    let profile = etc.join("profile");
    fs::create_dir_all(&etc).unwrap();
    fs::write(&profile, "export PATH\n").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    filter_to_closed_file(&mut app, "profile", &etc, &profile);
    // A change outside the filter scope starts no scan.
    app.refresh_watched(&[root.with_file_name("alias-replace-closed-elsewhere")], &|| false);
    app.poll(&|| false);
    assert!(!app.tree.scanning());

    // Ctrl-X marks `etc/profile` while it is a file. The file becomes a folder, and the watch of `etc` sees it.
    ctrl(&mut app, 'x');
    assert_eq!(app.cut.as_ref().map(|c| c.0.clone()), Some(profile.clone()));
    fs::remove_file(&profile).unwrap();
    fs::create_dir(&profile).unwrap();
    let _unhold = Unhold(gate.clone());
    watch_hit_with_scan_held(&mut app, &etc, &gate);
    stale_row_refuses_keys(&mut app, &profile);
    // Ctrl-V of the old mark into the root moves nothing.
    app.tree.select_root();
    ctrl(&mut app, 'v');
    assert!(until(&mut app, |a| !a.busy()));
    assert!(profile.is_dir() && !root.join("profile").exists(), "the folder stays: {}", msg(&app));
    assert_eq!(msg(&app), "frn did not move profile: it changed after frn listed it");

    // The scan ends: the row is the folder `profile`, and F2 renames that folder.
    release_and_wait(&gate);
    wait_filter(&mut app.tree);
    select_row(&mut app, &profile);
    assert!(app.tree.selected().unwrap().dir, "the row is the folder");
    assert_eq!(screen_row(&draw_at(&mut app, 80, 8), 2).split('│').next().unwrap().trim(), "▸ profile");
    press(&mut app, KeyCode::F(2));
    assert!(matches!(app.naming.as_ref(), Some((app::Naming::Rename(p, _), _)) if *p == profile));
    press(&mut app, KeyCode::Esc);
    assert!(app.naming.is_none() && profile.is_dir() && fs::read_dir(&etc).unwrap().count() == 1);
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn vanished_file_in_a_closed_folder_leaves_the_filter_and_refuses_stale_actions() {
    let root = fs::canonicalize(fixture("alias-vanish-closed")).unwrap();
    let (tests_dir, gate) = (root.join("tests"), root.join(".frn-filter"));
    let (other_dir, target, renamed) =
        (tests_dir.join("other"), tests_dir.join("helper.py"), tests_dir.join("renamed"));
    fs::create_dir_all(&other_dir).unwrap();
    fs::write(&target, "print('probe')\n").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    filter_to_closed_file(&mut app, "helper.py", &tests_dir, &target);

    // F2 opens the name field while `tests/helper.py` is there. The file goes before Enter, and the watch of `tests`
    // sees it. The rename that the old field asks for makes nothing.
    press(&mut app, KeyCode::F(2));
    assert!(matches!(app.naming.as_ref(), Some((app::Naming::Rename(p, _), _)) if *p == target));
    fs::remove_file(&target).unwrap();
    let _unhold = Unhold(gate.clone());
    watch_hit_with_scan_held(&mut app, &tests_dir, &gate);
    ctrl(&mut app, 'a');
    type_text(&mut app, "renamed");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.naming.is_none() && !renamed.exists() && !target.exists() && other_dir.is_dir());
    assert_eq!(msg(&app), "frn did not rename helper.py: it changed after frn listed it");
    stale_row_refuses_keys(&mut app, &target);
    app.msg = None;
    ctrl(&mut app, 'x');
    assert!(app.cut.is_none() && msg(&app) == "folder is still refreshing; try again", "Ctrl-X marks nothing");

    // The scan ends: no row matches, and the keys act on nothing.
    release_and_wait(&gate);
    wait_filter(&mut app.tree);
    assert!(app.tree.row_index(&target).is_none());
    assert!(screen_row(&draw_at(&mut app, 80, 8), 1).starts_with("no matches"));
    for code in [KeyCode::Right, KeyCode::F(2), KeyCode::Delete] {
        press(&mut app, code);
        assert!(app.naming.is_none() && app.prompt.is_none(), "{code:?} opens nothing");
    }
    assert_eq!(fs::read_dir(&tests_dir).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>(), ["other"]);
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}
