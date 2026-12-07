use super::*;

#[test]
fn strip_setid_and_symlink_hardlink_save_warnings() {
    use std::os::unix::fs::PermissionsExt;
    let root = fs::canonicalize(fixture("save-perm-warn")).unwrap();
    let outside = fs::canonicalize(fixture("save-perm-warn-out")).unwrap();

    // 1. Atomic save strips setgid (0o2755 -> 0o0755) and sticky (0o1755 -> 0o0755).
    for (before_mode, label) in [(0o2755, "setgid"), (0o1755, "sticky")] {
        let f = root.join(format!("{label}.sh"));
        fs::write(&f, "old\n").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(before_mode)).unwrap();
        app::write_file(&f, "new\n", Default::default(), Some(&app::seen(&f))).unwrap().unwrap();
        assert_eq!(
            fs::metadata(&f).unwrap().permissions().mode() & 0o7777,
            0o0755,
            "atomic save must strip {label} bit on atomic save"
        );
    }

    // 2. Hardlinked file shows `2 links` in status bar.
    let hl_a = root.join("hl_a.txt");
    let hl_b = root.join("hl_b.txt");
    fs::write(&hl_a, "shared\n").unwrap();
    fs::hard_link(&hl_a, &hl_b).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "hl_a.txt");
    assert_eq!(app.doc.as_ref().unwrap().links, 2);
    let bottom = screen_row(&draw_at(&mut app, 120, 12), 11);
    assert!(bottom.contains("2 links"), "hardlink count missing from status bar: {bottom}");

    // 3. Leaf out-of-tree symlink shows `symlink → <target>` and binds approval to displayed target.
    let ext_target = outside.join("outside-target.txt");
    let ext_target2 = outside.join("outside-target2.txt");
    fs::write(&ext_target, "original\n").unwrap();
    fs::write(&ext_target2, "second-secret\n").unwrap();
    std::os::unix::fs::symlink(&ext_target, root.join("ext-link.txt")).unwrap();
    app.tree.refresh_dirs(std::slice::from_ref(&root));
    assert!(until(&mut app, |a| !a.tree.busy()));
    app.focus = Focus::Tree;
    open_file(&mut app, "ext-link.txt");
    assert_eq!(app.doc.as_ref().unwrap().out_link.as_deref(), Some(ext_target.as_path()));
    let bottom = screen_row(&draw_at(&mut app, 220, 12), 11);
    assert!(
        bottom.contains("symlink →") && bottom.contains("outside-target.txt"),
        "out-of-tree symlink indicator missing: {bottom}"
    );

    // First Ctrl-S opens Prompt::LinkSave naming the resolved target; Esc leaves target untouched.
    type_text(&mut app, "A");
    ctrl(&mut app, 's');
    assert!(
        matches!(app.prompt, Some(Prompt::LinkSave(Then::Stay, _, ref t, _)) if t == &ext_target),
        "{:?}",
        app.prompt
    );
    let prompt_row = screen_row(&draw_at(&mut app, 140, 12), 11);
    assert!(
        prompt_row.contains("save through symlink to") && prompt_row.contains("outside-target.txt"),
        "{prompt_row}"
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.prompt.is_none());
    assert_eq!(fs::read_to_string(&ext_target).unwrap(), "original\n", "Esc must not write target");

    // If target changes before confirmation/write, old approval MUST NOT write to the new target.
    ctrl(&mut app, 's');
    draw_at(&mut app, 140, 12);
    app.mark_prompt_flushed(true);
    if let Some(at) = app.prompt_seen_at.as_mut() {
        *at = at.checked_sub(app::PROMPT_DWELL).unwrap_or(*at);
    }
    // Retarget symlink on disk to ext_target2 while prompt for ext_target is on screen.
    fs::remove_file(root.join("ext-link.txt")).unwrap();
    std::os::unix::fs::symlink(&ext_target2, root.join("ext-link.txt")).unwrap();
    press(&mut app, KeyCode::Char('s'));
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(
        fs::read_to_string(&ext_target2).unwrap(),
        "second-secret\n",
        "write-time recheck must NOT overwrite newly swapped outside target"
    );
    assert!(
        matches!(app.prompt, Some(Prompt::LinkSave(_, _, ref t, _)) if t == &ext_target2),
        "must re-prompt naming new target ext_target2: {:?}",
        app.prompt
    );
    press(&mut app, KeyCode::Esc);

    // Restore symlink to ext_target, discard dirty doc, reopen, confirm S, verify write + no re-prompt on 2nd save.
    fs::remove_file(root.join("ext-link.txt")).unwrap();
    std::os::unix::fs::symlink(&ext_target, root.join("ext-link.txt")).unwrap();
    app.focus = Focus::Tree;
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Enter);
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path.ends_with("a.rs"))));
    app.focus = Focus::Tree;
    open_file(&mut app, "ext-link.txt");
    type_text(&mut app, "A");
    ctrl(&mut app, 's');
    assert!(matches!(app.prompt, Some(Prompt::LinkSave(_, _, ref t, _)) if t == &ext_target));
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(fs::read_to_string(&ext_target).unwrap(), "Aoriginal\n");
    type_text(&mut app, "B");
    ctrl(&mut app, 's');
    assert!(app.prompt.is_none(), "second save to already-confirmed target should not re-prompt");
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(fs::read_to_string(&ext_target).unwrap(), "ABoriginal\n");

    // Queued save also rechecks containment at write time if symlink retargets before it runs.
    hold(&ext_target);
    let _unhold_ext = Unhold(ext_target.clone());
    type_text(&mut app, "1");
    ctrl(&mut app, 's');
    // Queue a second save behind the held first save.
    type_text(&mut app, "2");
    ctrl(&mut app, 's');
    // Release the first save so it writes `ext_target`, wait until first save finishes? Better: swap symlink right
    // after first save holds at `.frn-temp` so the queued second save sees `ext_target2` when it runs!
    drop(_unhold_ext);
    assert!(until(&mut app, |a| !a.busy()));
    let temp_gate = ext_target.with_file_name(".frn-temp");
    hold(&temp_gate);
    let _unhold_temp = Unhold(temp_gate.clone());
    type_text(&mut app, "3");
    ctrl(&mut app, 's');
    wait_at(&temp_gate);
    // Queue second save while first save is paused at `.frn-temp`, then retarget symlink to `ext_target2`!
    type_text(&mut app, "4");
    ctrl(&mut app, 's');
    fs::remove_file(root.join("ext-link.txt")).unwrap();
    std::os::unix::fs::symlink(&ext_target2, root.join("ext-link.txt")).unwrap();
    release(&temp_gate);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(
        fs::read_to_string(&ext_target2).unwrap(),
        "second-secret\n",
        "queued save write-time recheck must NOT overwrite swapped target"
    );
    assert!(
        matches!(app.prompt, Some(Prompt::LinkSave(_, _, ref t, _)) if t == &ext_target2),
        "queued save must prompt LinkSave for newly swapped target: {:?}",
        app.prompt
    );
    press(&mut app, KeyCode::Esc);

    // File inside parent-directory symlink pointing outside root gets indicator + first-save prompt.
    std::os::unix::fs::symlink(&outside, root.join("linked-dir")).unwrap();
    app.tree.refresh_dirs(std::slice::from_ref(&root));
    assert!(until(&mut app, |a| !a.tree.busy()));
    app.focus = Focus::Tree;
    pick(&mut app, "linked-dir");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && names(&a.tree).contains(&"outside-target2.txt")));
    pick(&mut app, "outside-target2.txt");
    press(&mut app, KeyCode::Enter);
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path.ends_with("outside-target2.txt"))));
    assert_eq!(
        app.doc.as_ref().unwrap().out_link.as_deref(),
        Some(ext_target2.as_path()),
        "parent-dir symlink escape must set doc.out_link"
    );
    type_text(&mut app, "P");
    ctrl(&mut app, 's');
    assert!(
        matches!(app.prompt, Some(Prompt::LinkSave(_, _, ref t, _)) if t == &ext_target2),
        "saving through parent-dir symlink must require LinkSave prompt: {:?}",
        app.prompt
    );
    press(&mut app, KeyCode::Esc);
    assert_eq!(fs::read_to_string(&ext_target2).unwrap(), "second-secret\n");

    // (a) Changing root to an unrelated directory must preserve the open document's boundary
    // (`open_root_real`) so `out_link` stays set and first save still prompts `LinkSave` instead of writing silently.
    let unrelated = fs::canonicalize(fixture("save-perm-warn-unrel")).unwrap();
    bar_type(&mut app, &unrelated.to_string_lossy());
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.tree.root == unrelated && !a.busy()));
    assert_eq!(
        app.doc.as_ref().unwrap().out_link.as_deref(),
        Some(ext_target2.as_path()),
        "changing to unrelated root must preserve out_link warning for doc opened through linked-dir"
    );
    ctrl(&mut app, 's');
    assert!(
        matches!(app.prompt, Some(Prompt::LinkSave(_, _, ref t, _)) if t == &ext_target2),
        "save after changing to unrelated root must still prompt LinkSave: {:?}",
        app.prompt
    );
    press(&mut app, KeyCode::Esc);
    assert_eq!(fs::read_to_string(&ext_target2).unwrap(), "second-secret\n");

    // (b) Forced `Overwrite` on a file replaced by an outside symlink must STILL enforce
    // target-specific `LinkSave` confirmation before writing.
    let ov_target = outside.join("overwrite-target.txt");
    fs::write(&ov_target, "do-not-clobber\n").unwrap();
    let mut app3 = App::new(root.clone());
    open_file(&mut app3, "a.rs");
    type_text(&mut app3, "Z");
    fs::remove_file(root.join("a.rs")).unwrap();
    std::os::unix::fs::symlink(&ov_target, root.join("a.rs")).unwrap();
    ctrl(&mut app3, 's');
    assert!(matches!(app3.prompt, Some(Prompt::Overwrite(..))), "conflict opens Overwrite: {:?}", app3.prompt);
    confirm_prompt(&mut app3, KeyCode::Char('s'));
    assert!(until(&mut app3, |a| !a.busy()));
    assert_eq!(
        fs::read_to_string(&ov_target).unwrap(),
        "do-not-clobber\n",
        "accepting generic Overwrite MUST NOT bypass outside-symlink confirmation"
    );
    assert!(
        matches!(app3.prompt, Some(Prompt::LinkSave(_, _, ref t, Some(_))) if t == &ov_target),
        "forced Overwrite on outside symlink must chain into target-specific LinkSave: {:?}",
        app3.prompt
    );
    // Explicitly confirming LinkSave then completes the write.
    confirm_prompt(&mut app3, KeyCode::Char('s'));
    assert!(until(&mut app3, |a| !a.busy()));
    assert!(fs::read_to_string(&ov_target).unwrap().starts_with('Z'));

    // Narrowing root recomputes containment so previously in-tree symlink now triggers LinkSave.
    let sub = root.join("sub");
    fs::create_dir(&sub).unwrap();
    let in_root_other = root.join("other.txt");
    fs::write(&in_root_other, "in-root\n").unwrap();
    std::os::unix::fs::symlink(&in_root_other, sub.join("up-link.txt")).unwrap();
    let mut app2 = App::new(root.clone());
    pick(&mut app2, "sub");
    press(&mut app2, KeyCode::Right);
    assert!(until(&mut app2, |a| !a.tree.busy() && names(&a.tree).contains(&"up-link.txt")));
    open_file(&mut app2, "up-link.txt");
    assert_eq!(app2.doc.as_ref().unwrap().out_link, None, "initially inside root");
    // Narrow root to `root/sub` via path bar.
    bar_type(&mut app2, &sub.to_string_lossy());
    press(&mut app2, KeyCode::Enter);
    assert!(until(&mut app2, |a| a.tree.root == sub && !a.busy()));
    assert_eq!(
        app2.doc.as_ref().unwrap().out_link.as_deref(),
        Some(in_root_other.as_path()),
        "narrowing root must recompute doc.out_link"
    );
    type_text(&mut app2, "N");
    ctrl(&mut app2, 's');
    assert!(
        matches!(app2.prompt, Some(Prompt::LinkSave(_, _, ref t, _)) if t == &in_root_other),
        "first save after narrowing root must prompt LinkSave: {:?}",
        app2.prompt
    );
    press(&mut app2, KeyCode::Esc);

    // Second root change (sub -> unrelated) MUST retain the narrowed `sub` boundary instead of
    // reverting to the original wider `root`, so `out_link` stays raised and first save STILL prompts `LinkSave`!
    bar_type(&mut app2, &unrelated.to_string_lossy());
    press(&mut app2, KeyCode::Enter);
    assert!(until(&mut app2, |a| a.tree.root == unrelated && !a.busy()));
    assert_eq!(
        app2.doc.as_ref().unwrap().out_link.as_deref(),
        Some(in_root_other.as_path()),
        "two root changes (root -> sub -> unrelated) must retain narrowed boundary warning"
    );
    ctrl(&mut app2, 's');
    assert!(
        matches!(app2.prompt, Some(Prompt::LinkSave(_, _, ref t, _)) if t == &in_root_other),
        "first save after root -> sub -> unrelated must STILL prompt LinkSave: {:?}",
        app2.prompt
    );
    press(&mut app2, KeyCode::Esc);
    assert_eq!(fs::read_to_string(&in_root_other).unwrap(), "in-root\n");

    // Repointing an open document's symlink to an outside hardlink of the SAME inode
    // refreshes `doc.out_link` and the status bar on disk check even when the stamp is unchanged OR buffer is dirty!
    let doc_in_hl = root.join("doc_in_hl.txt");
    let doc_out_hl = outside.join("doc_out_hl.txt");
    fs::write(&doc_in_hl, "shared-body\n").unwrap();
    fs::hard_link(&doc_in_hl, &doc_out_hl).unwrap();
    let doc_hl_sym = root.join("doc_hl_sym.txt");
    std::os::unix::fs::symlink(&doc_in_hl, &doc_hl_sym).unwrap();
    let mut app4 = App::new(root.clone());
    open_file(&mut app4, "doc_hl_sym.txt");
    assert_eq!(app4.doc.as_ref().unwrap().out_link, None, "initially inside root");
    // Repoint while clean (same inode -> identical stamp): tick must immediately raise `doc.out_link` + status badge!
    let doc_hl_tmp = root.join("doc_hl_sym.tmp");
    std::os::unix::fs::symlink(&doc_out_hl, &doc_hl_tmp).unwrap();
    fs::rename(&doc_hl_tmp, &doc_hl_sym).unwrap();
    app4.tick();
    assert!(until(&mut app4, |a| !a.busy()));
    assert_eq!(
        app4.doc.as_ref().unwrap().out_link.as_deref(),
        Some(doc_out_hl.as_path()),
        "clean doc check must refresh out_link even when stamp is unchanged"
    );
    let status = screen_row(&draw_at(&mut app4, 220, 12), 11);
    assert!(status.contains("symlink →") && status.contains("doc_out_hl.txt"), "status missing indicator: {status}");
    // Repoint back in-tree, dirty the buffer, then repoint outside again: dirty check must STILL refresh `out_link`!
    std::os::unix::fs::symlink(&doc_in_hl, &doc_hl_tmp).unwrap();
    fs::rename(&doc_hl_tmp, &doc_hl_sym).unwrap();
    app4.tick();
    assert!(until(&mut app4, |a| !a.busy()));
    assert_eq!(app4.doc.as_ref().unwrap().out_link, None);
    type_text(&mut app4, "dirty");
    std::os::unix::fs::symlink(&doc_out_hl, &doc_hl_tmp).unwrap();
    fs::rename(&doc_hl_tmp, &doc_hl_sym).unwrap();
    app4.tick();
    assert!(until(&mut app4, |a| !a.busy()));
    assert_eq!(
        app4.doc.as_ref().unwrap().out_link.as_deref(),
        Some(doc_out_hl.as_path()),
        "dirty doc check must also refresh out_link when symlink retargets to outside hardlink"
    );

    // Retained boundary re-pinning and replacement handling:
    // 1. `went()` carries the path-bar worker's verified canonical root directly into `root_real` without starting
    //    a duplicate lookup (even when `sub` is refused right after `go_path` finishes).
    // 2. If `self.root_real` IS unresolved (`None`) when a pending `open(sub/up-link.txt)` started under the wider
    //    `root` finishes in `opened()`, it MUST NOT reuse `root`'s `open_root_real`, staying fail-closed (`LinkSave`).
    let up_link = sub.join("up-link.txt");
    let mut app_pend = App::new(root.clone());
    pick(&mut app_pend, "sub");
    press(&mut app_pend, KeyCode::Right);
    assert!(until(&mut app_pend, |a| !a.tree.busy() && names(&a.tree).contains(&"up-link.txt")));
    pick(&mut app_pend, "up-link.txt");
    assert!(until(&mut app_pend, |a| !a.busy()));
    let wait_held = |p: &Path| {
        let end = Instant::now() + Duration::from_secs(5);
        while waiting(p) == 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        waiting(p) > 0
    };
    hold(&up_link);
    press(&mut app_pend, KeyCode::Enter);
    assert!(wait_held(&up_link), "open(up-link.txt) worker must be held in flight");
    // Navigate root to `sub` via path bar, let `go_path` finish into `app_pend.going`, then refuse `sub` before
    // `poll` calls `went()`: `went()` MUST carry `sub`'s verified canonical path forward immediately (zero retry!).
    hold(&sub);
    bar_type(&mut app_pend, &sub.to_string_lossy());
    press(&mut app_pend, KeyCode::Enter);
    assert!(wait_held(&sub), "pathbar go(sub) worker must be held");
    release_and_wait(&sub);
    refuse(&sub, true);
    app_pend.poll(&|| false);
    assert_eq!(app_pend.tree.root, sub, "root narrowed to sub while open(up-link.txt) is still in flight");
    assert_eq!(
        app_pend.root_resolved(),
        Some(sub.as_path()),
        "went() must carry verified canonical root directly into App::root_real without discarding it"
    );
    // Now simulate `self.root_real == None` under narrowed `sub` right before `opened()` runs for the pending open:
    app_pend.clear_root_real_for_test();
    release(&up_link);
    assert!(until(&mut app_pend, |a| a.doc.is_some()));
    assert_eq!(
        app_pend.doc.as_ref().unwrap().out_link.as_deref(),
        Some(in_root_other.as_path()),
        "pending open under old root must stay fail-closed under narrowed unresolved root"
    );
    type_text(&mut app_pend, "P");
    ctrl(&mut app_pend, 's');
    assert!(
        matches!(app_pend.prompt, Some(Prompt::LinkSave(_, _, ref t, _)) if t == &in_root_other),
        "save after pending-open root narrowing MUST prompt LinkSave instead of silently saving: {:?}",
        app_pend.prompt
    );
    press(&mut app_pend, KeyCode::Esc);
    assert_eq!(fs::read_to_string(&in_root_other).unwrap(), "in-root\n");
    refuse(&sub, false);
    assert!(until(&mut app_pend, |a| !a.busy()));
    assert_eq!(app_pend.doc.as_ref().unwrap().out_link.as_deref(), Some(in_root_other.as_path()));

    // Pending retained boundary retry and symlink replacement:
    // 1. Transient `resolve_root` admission failure retries automatically while staying fail-closed, AND if navigation
    //    moves `tree.root` elsewhere before recovery, the retained document keeps its own boundary retry and recovers!
    // 2. If the pending/retried boundary directory is replaced by a symlink (or a different directory inode!) before
    //    the retry resolves, the retry MUST reject it (stays fail-closed, never clears warning or trusts replacement!).
    let retry_dir = fs::canonicalize(fixture("save-perm-warn-retry")).unwrap();
    let retry_sub = retry_dir.join("sub");
    fs::create_dir(&retry_sub).unwrap();
    let retry_file = retry_sub.join("plain.txt");
    fs::write(&retry_file, "ok\n").unwrap();
    let mut app5 = App::new_at(retry_sub.clone(), Some((retry_file.clone(), None)));
    assert!(until(&mut app5, |a| a.doc.is_some() && !a.busy()));
    assert_eq!(app5.doc.as_ref().unwrap().out_link, None, "initially resolved inside retry_sub");
    app5.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    refuse(&retry_dir, true);
    app5.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert_eq!(app5.tree.root, retry_dir, "Alt-Up moves root to parent retry_dir");
    assert!(app5.retry_waits(), "failed root resolution must schedule retry");
    assert_eq!(
        app5.doc.as_ref().unwrap().out_link.as_deref(),
        Some(retry_file.as_path()),
        "unresolved root must stay fail-closed on open doc"
    );
    // Navigate away to `unrelated` while `retry_dir` is STILL refused: `app5.tree.root` resolves `unrelated`, while
    // the retained document MUST keep its own boundary retry (`retry_waits() == true`) and stay fail-closed!
    bar_type(&mut app5, &unrelated.to_string_lossy());
    press(&mut app5, KeyCode::Enter);
    assert!(until(&mut app5, |a| a.tree.root == unrelated && !a.tree.busy()));
    assert!(app5.retry_waits(), "unresolved retained doc boundary must keep retry armed after root moves away");
    assert_eq!(
        app5.doc.as_ref().unwrap().out_link.as_deref(),
        Some(retry_file.as_path()),
        "retained doc with unresolved boundary stays fail-closed until retry succeeds"
    );
    refuse(&retry_dir, false);
    // Wait past the 50 ms disconnect retry delay and poll until the retained doc's boundary resolves automatically!
    std::thread::sleep(Duration::from_millis(65));
    app5.poll(&|| false);
    assert!(
        until(&mut app5, |a| a.doc.as_ref().unwrap().out_link.is_none() && !a.retry_waits()),
        "retained ordinary doc must recover automatically under unrelated root once its boundary resolves"
    );
    assert_eq!(app5.tree.root, unrelated);

    // Replace a pending/retried retained boundary directory with a symlink -> another dir
    // (AND a second case replacing a directory whose `(dev, ino)` was captured via `doc.disk.3` with a new dir inode):
    // both retries MUST reject the replacement and keep `doc.out_link` fail-closed!
    let rep_base = fs::canonicalize(fixture("save-perm-warn-rep")).unwrap();
    let rep_dir = rep_base.join("orig");
    let rep_sub = rep_dir.join("sub");
    fs::create_dir_all(&rep_sub).unwrap();
    let rep_file = rep_sub.join("plain.txt");
    fs::write(&rep_file, "ok\n").unwrap();
    let rep_evil = rep_base.join("evil");
    fs::create_dir(&rep_evil).unwrap();
    fs::create_dir(rep_evil.join("sub")).unwrap();
    fs::write(rep_evil.join("sub/plain.txt"), "evil\n").unwrap();
    let mut app6 = App::new_at(rep_sub.clone(), Some((rep_file.clone(), None)));
    assert!(until(&mut app6, |a| a.doc.is_some() && !a.busy()));
    app6.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    refuse(&rep_dir, true);
    app6.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert_eq!(app6.tree.root, rep_dir);
    bar_type(&mut app6, &unrelated.to_string_lossy());
    press(&mut app6, KeyCode::Enter);
    assert!(until(&mut app6, |a| a.tree.root == unrelated && !a.tree.busy()));
    assert!(app6.retry_waits());
    // Replace `rep_dir` with a symlink pointing to `rep_evil` BEFORE lifting refusal!
    let rep_dir_aside = rep_base.join("orig-aside");
    fs::rename(&rep_dir, &rep_dir_aside).unwrap();
    std::os::unix::fs::symlink(&rep_evil, &rep_dir).unwrap();
    refuse(&rep_dir, false);
    std::thread::sleep(Duration::from_millis(65));
    app6.poll(&|| false);
    assert!(until(&mut app6, |a| !a.busy()), "mismatch retry must finish");
    assert!(!app6.retry_waits(), "permanent symlink mismatch must stop retrying");
    assert_eq!(
        app6.doc.as_ref().unwrap().out_link.as_deref(),
        Some(rep_file.as_path()),
        "retry MUST reject boundary directory replaced by symlink and remain fail-closed"
    );
    // Also verify direct-parent `(dev, ino)` mismatch: replace real dir with a fresh real dir inode!
    let rep_dir2 = rep_base.join("inode-orig");
    fs::create_dir(&rep_dir2).unwrap();
    let rep_file2 = rep_dir2.join("direct.txt");
    fs::write(&rep_file2, "direct\n").unwrap();
    let rep_dir2_sub = rep_dir2.join("inner");
    fs::create_dir(&rep_dir2_sub).unwrap();
    let mut app7 = App::new_at(rep_dir2.clone(), Some((rep_file2.clone(), None)));
    assert!(until(&mut app7, |a| a.doc.is_some() && !a.busy()));
    // Move to `inner`, then `Alt-Up` back to refused `rep_dir2` (which carries expected `boundary_id = doc.disk.3`!),
    // then move away to `unrelated` and replace `rep_dir2` with a brand-new real directory inode:
    bar_type(&mut app7, &rep_dir2_sub.to_string_lossy());
    press(&mut app7, KeyCode::Enter);
    assert!(until(&mut app7, |a| a.tree.root == rep_dir2_sub && !a.busy()));
    refuse(&rep_dir2, true);
    app7.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert_eq!(app7.tree.root, rep_dir2);
    bar_type(&mut app7, &unrelated.to_string_lossy());
    press(&mut app7, KeyCode::Enter);
    assert!(until(&mut app7, |a| a.tree.root == unrelated && !a.tree.busy()));
    let rep_dir2_aside = rep_base.join("inode-orig-aside");
    fs::rename(&rep_dir2, &rep_dir2_aside).unwrap();
    fs::create_dir(&rep_dir2).unwrap();
    refuse(&rep_dir2, false);
    std::thread::sleep(Duration::from_millis(65));
    app7.poll(&|| false);
    assert!(until(&mut app7, |a| !a.busy()));
    assert!(!app7.retry_waits(), "inode mismatch must stop retrying");
    assert_eq!(
        app7.doc.as_ref().unwrap().out_link.as_deref(),
        Some(rep_file2.as_path()),
        "retry MUST reject replacement directory with different (dev, ino) and remain fail-closed"
    );

    let _ = (
        app.git.quit(),
        app2.git.quit(),
        app3.git.quit(),
        app4.git.quit(),
        app5.git.quit(),
        app6.git.quit(),
        app7.git.quit(),
        app_pend.git.quit(),
        fs::remove_dir_all(&root),
        fs::remove_dir_all(&outside),
        fs::remove_dir_all(&unrelated),
        fs::remove_dir_all(&retry_dir),
        fs::remove_dir_all(&rep_base),
    );
}

fn r11_id_of(p: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(p).unwrap();
    (m.dev(), m.ino())
}

fn mount_ns_available() -> bool {
    match cmd_output(std::process::Command::new("unshare").args(["-r", "-m", "--", "true"])) {
        Ok(o) if o.status.success() => true,
        other => {
            #[cfg(feature = "git")]
            assert!(
                crate::sandbox::required(crate::sandbox::GIT).is_none() && !crate::sandbox::strict(),
                "mount namespace prerequisite unavailable on sandbox-required host: {other:?}"
            );
            #[cfg(not(feature = "git"))]
            let _ = other;
            false
        }
    }
}

fn require_private_mount_ns() {
    let parent_ns = std::env::var_os("FRN_PARENT_MNT_NS")
        .expect("child mount test requires private mount namespace (FRN_PARENT_MNT_NS)");
    // SAFETY: single-threaded child (`--test-threads=1`) inside its own `unshare -r -m` namespace.
    let rc = unsafe { libc::unshare(libc::CLONE_NEWNS) };
    assert_eq!(rc, 0, "unshare(CLONE_NEWNS) failed: {}", std::io::Error::last_os_error());
    // SAFETY: `c"/"` is NUL-terminated; remounting `/` `MS_REC | MS_PRIVATE` isolates all child bind mounts.
    let mrc = unsafe {
        libc::mount(
            std::ptr::null(),
            c"/".as_ptr(),
            std::ptr::null(),
            libc::MS_REC | libc::MS_PRIVATE,
            std::ptr::null(),
        )
    };
    assert_eq!(mrc, 0, "mount(/, MS_REC | MS_PRIVATE) failed: {}", std::io::Error::last_os_error());
    let self_ns = fs::read_link("/proc/thread-self/ns/mnt").expect("read /proc/thread-self/ns/mnt");
    assert_ne!(
        self_ns.as_os_str(),
        parent_ns.as_os_str(),
        "child mount test must run in a distinct private mount namespace from parent"
    );
}

#[test]
fn self_bind_mount_alt_up() {
    if let Some(sub_os) = std::env::var_os("FRN_SELF_BIND_MOUNT_DIR") {
        require_private_mount_ns();
        let sub = PathBuf::from(sub_os);
        let parent = sub.parent().expect("parent").to_path_buf();
        assert!(
            cmd_status(std::process::Command::new("mount").args(["--bind"]).arg(&parent).arg(&sub)).unwrap().success(),
            "mount --bind parent sub failed"
        );
        assert_eq!(r11_id_of(&sub), r11_id_of(&parent), "self-bind-mount child and parent must share exact (dev, ino)");
        let (real, is_dir, pin) = crate::app::canon_start_target(&sub).expect("self-bind-mount target must pin");
        assert!(is_dir && real == sub);
        let mut app = App::new_at_verified(sub.clone(), pin, true, None);
        assert!(until(&mut app, |a| !a.busy()));
        assert_eq!(app.root_resolved(), Some(sub.as_path()));
        app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        assert!(until(&mut app, |a| !a.busy()));
        assert_eq!(app.tree.root, parent);
        assert_eq!(app.root_resolved(), Some(parent.as_path()), "Alt-Up from self-bind-mount must succeed");
        assert!(!app.root_constraints().2);
        assert!(app.root_fd_raw().is_some());
        let _ = app.git.quit();
        return;
    }

    if !mount_ns_available() {
        return;
    }
    let base = fs::canonicalize(fixture("self-bind-alt-up")).unwrap();
    let parent = base.join("parent");
    let sub = parent.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let exe = std::env::current_exe().unwrap();
    let parent_ns = fs::read_link("/proc/thread-self/ns/mnt").expect("read parent mnt ns");
    let out = cmd_output(
        std::process::Command::new("unshare")
            .env("FRN_PARENT_MNT_NS", &parent_ns)
            .args([
                "-r",
                "-m",
                "--",
                "sh",
                "-c",
                "FRN_SELF_BIND_MOUNT_DIR=\"$1\" \"$2\" --exact tests::boundary::self_bind_mount_alt_up --test-threads=1 --nocapture",
                "--",
            ])
            .arg(&sub)
            .arg(&exe),
    )
    .expect("spawn unshare -r -m");
    let _ = fs::remove_dir_all(&base);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "self-bind-mount child test failed (status={:?}):\nstdout:\n{stdout}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn overmount_mnt_id_reselection() {
    if let Some(dir_os) = std::env::var_os("FRN_OVERMOUNT_DIR") {
        require_private_mount_ns();
        use std::io::Read as _;
        let dir = PathBuf::from(dir_os);
        let sub = dir.join("sub");
        let other = dir.parent().unwrap().join("other");
        let orig_id = r11_id_of(&dir);

        let (_, _, pin) = crate::app::canon_start_target(&dir).expect("initial dir pin");
        let old_pin = pin.clone().unwrap();
        let old_mnt = crate::app::mount_id(&old_pin.fd).expect("statx mount_id");
        let mut app = App::new_at_verified(dir.clone(), pin, true, None);
        assert!(until(&mut app, |a| !a.busy()));

        // Bind-mount `dir` over itself (same pathname and `(dev, ino)`, DIFFERENT `mnt_id`) and mount `other` on `sub`.
        assert!(
            cmd_status(std::process::Command::new("mount").args(["--bind"]).arg(&dir).arg(&dir)).unwrap().success(),
            "mount --bind dir dir failed"
        );
        assert!(
            cmd_status(std::process::Command::new("mount").args(["--bind"]).arg(&other).arg(&sub)).unwrap().success(),
            "mount --bind other sub failed"
        );
        assert_eq!(r11_id_of(&dir), orig_id, "overmounted dir shares exact (dev, ino)");

        // Old `RootPin` MUST detect the overmount as `Beneath::Replaced`!
        let new_dir_f = crate::app::open_at(libc::AT_FDCWD, &dir, libc::O_PATH | libc::O_DIRECTORY).unwrap();
        assert!(matches!(crate::app::beneath(&old_pin, &new_dir_f), crate::app::Beneath::Replaced));

        // Explicit path-bar reselection installs a fresh descriptor seeing `sub/marker.txt` with the new mount ID.
        let ver2 = app.root_ver_for_test();
        bar_type(&mut app, &dir.to_string_lossy());
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| a.root_ver_for_test() != ver2 && !a.busy()));
        assert_eq!(app.root_resolved(), Some(dir.as_path()));
        assert!(!app.root_constraints().2);
        let new_fd = app.root_fd_raw().expect("fresh root fd after overmount");
        let new_file = crate::app::open_at(libc::AT_FDCWD, Path::new(&format!("/proc/self/fd/{new_fd}")), libc::O_PATH)
            .expect("dup new_fd");
        let new_mnt = crate::app::mount_id(&new_file).expect("new mount_id");
        assert_ne!(new_mnt, old_mnt, "fresh root fd must belong to the new overmount, not the shadowed mount");
        let mut marker = crate::app::open_at(new_fd, Path::new("sub/marker.txt"), libc::O_RDONLY)
            .expect("fresh root fd must see submount marker.txt");
        let mut content = String::new();
        marker.read_to_string(&mut content).unwrap();
        assert_eq!(content, "from-overmount\n");

        let _ = app.git.quit();
        return;
    }

    if !mount_ns_available() {
        return;
    }
    let base = fs::canonicalize(fixture("overmount-reselect")).unwrap();
    let dir = base.join("dir");
    let sub = dir.join("sub");
    let other = base.join("other");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("marker.txt"), "from-overmount\n").unwrap();
    let exe = std::env::current_exe().unwrap();
    let parent_ns = fs::read_link("/proc/thread-self/ns/mnt").expect("read parent mnt ns");
    let out = cmd_output(
        std::process::Command::new("unshare")
            .env("FRN_PARENT_MNT_NS", &parent_ns)
            .args([
                "-r",
                "-m",
                "--",
                "sh",
                "-c",
                "FRN_OVERMOUNT_DIR=\"$1\" \"$2\" --exact tests::boundary::overmount_mnt_id_reselection --test-threads=1 --nocapture",
                "--",
            ])
            .arg(&dir)
            .arg(&exe),
    )
    .expect("spawn unshare -r -m");
    let _ = fs::remove_dir_all(&base);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "overmount mnt_id child test failed (status={:?}):\nstdout:\n{stdout}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn bounded_slow_queue() {
    let base = fs::canonicalize(fixture("bounded-slow-queue")).unwrap();
    let u_dir = base.join("u");
    let s_dir = base.join("stalled");
    let s_sub = s_dir.join("sub");
    fs::create_dir_all(&u_dir).unwrap();
    fs::create_dir_all(&s_sub).unwrap();
    let (_, _, pin_sub) = crate::app::canon_start_target(&s_sub).unwrap();
    let mut app = App::new_at_verified(s_sub.clone(), pin_sub, true, None);
    assert!(until(&mut app, |a| !a.busy()));

    hold(&s_dir);
    let _us = Unhold(s_dir.clone());
    for i in 0..40 {
        app.focus = Focus::Tree;
        app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        assert_eq!(app.tree.root, s_dir);
        if i == 0 {
            assert!(r11_wait_held(&s_dir), "stalled S worker must be held");
        }
        assert!(crate::slow::queued_for_key(&s_dir) <= 16, "iter {i}: per-key slow queue exceeded 16");
        assert!(crate::slow::total_queued() <= 64, "iter {i}: total slow queue exceeded 64");

        bar_type(&mut app, &u_dir.to_string_lossy());
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| a.tree.root == u_dir && a.root_resolved() == Some(u_dir.as_path())));

        bar_type(&mut app, &s_sub.to_string_lossy());
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| a.tree.root == s_sub && a.root_resolved() == Some(s_sub.as_path())));
    }
    release(&s_dir);
    let _ = (app.git.quit(), fs::remove_dir_all(&base));
}

#[test]
fn boundary_root_move_ancestor_rename_parent_swap_and_alt_o() {
    let base = fs::canonicalize(fixture("boundary-guar")).unwrap();
    let outside = fs::canonicalize(fixture("boundary-out")).unwrap();
    let unrelated = fs::canonicalize(fixture("boundary-unrel")).unwrap();

    // 1. Root folder moved/renamed underneath open frn -> `beneath` returns `Replaced`, save prompts `LinkSave`,
    //    and `Alt-O` refuses with `"folder boundary changed before launch"`.
    {
        let root = base.join("moved-root");
        let moved = base.join("moved-root-renamed");
        fs::create_dir(&root).unwrap();
        let file = root.join("a.txt");
        fs::write(&file, "orig\n").unwrap();
        let mut app = App::new_at(root.clone(), Some((file.clone(), None)));
        assert!(until(&mut app, |a| a.doc.is_some() && !a.busy()));
        let pin = app.root_pin_for_test().expect("root pinned");
        #[cfg(feature = "desktop")]
        let ext_before = crate::app::EXTERNAL_OPENED.lock().unwrap().len();

        // Rename root aside and create a fresh dir + file at the same path.
        fs::rename(&root, &moved).unwrap();
        fs::create_dir(&root).unwrap();
        fs::write(&file, "fresh\n").unwrap();
        let f_new = crate::app::open_at(libc::AT_FDCWD, &file, libc::O_PATH).unwrap();
        assert!(matches!(crate::app::beneath(&pin, &f_new), crate::app::Beneath::Replaced));

        // Alt-O refuses on replaced boundary and launches zero external openers.
        #[cfg(feature = "desktop")]
        {
            app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT));
            assert!(until(&mut app, |a| !a.busy()));
            assert!(
                app.msg
                    .as_ref()
                    .is_some_and(|(m, t)| m.contains("folder boundary changed before launch") && *t == Tone::Bad),
                "Alt-O must refuse replaced boundary: {:?}",
                app.msg
            );
            assert_eq!(crate::app::EXTERNAL_OPENED.lock().unwrap().len(), ext_before);
        }

        // Save prompts LinkSave (after conflict/overwrite or directly) and does NOT silently overwrite `fresh\n`.
        let file2 = moved.join("a.txt");
        assert_eq!(fs::read_to_string(&file2).unwrap(), "orig\n");
        let mut app_moved = App::new_at(moved.clone(), Some((file2.clone(), None)));
        assert!(until(&mut app_moved, |a| a.doc.is_some() && !a.busy()));
        let moved2 = base.join("moved-root-renamed-2");
        fs::rename(&moved, &moved2).unwrap();
        std::os::unix::fs::symlink(&moved2, &moved).unwrap();
        type_text(&mut app_moved, "X");
        ctrl(&mut app_moved, 's');
        assert!(until(&mut app_moved, |a| !a.busy()));
        assert!(
            matches!(app_moved.prompt, Some(Prompt::LinkSave(..))),
            "saving after root replaced by symlink must prompt LinkSave: {:?}",
            app_moved.prompt
        );
        assert_eq!(fs::read_to_string(moved2.join("a.txt")).unwrap(), "orig\n");
        let _ = (app.git.quit(), app_moved.git.quit());
    }

    // 2. Ancestor folder renamed above root -> `beneath` returns `Replaced`, Alt-O refuses, save prompts LinkSave.
    {
        let anc = base.join("anc-orig");
        let anc_renamed = base.join("anc-renamed");
        let root = anc.join("child");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("doc.txt");
        fs::write(&file, "anc-body\n").unwrap();
        let mut app = App::new_at(root.clone(), Some((file.clone(), None)));
        assert!(until(&mut app, |a| a.doc.is_some() && !a.busy()));

        fs::rename(&anc, &anc_renamed).unwrap();
        std::os::unix::fs::symlink(&anc_renamed, &anc).unwrap();
        #[cfg(feature = "desktop")]
        {
            app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT));
            assert!(until(&mut app, |a| !a.busy()));
            assert!(
                app.msg
                    .as_ref()
                    .is_some_and(|(m, t)| m.contains("folder boundary changed before launch") && *t == Tone::Bad),
                "ancestor rename above root must make Alt-O refuse: {:?}",
                app.msg
            );
        }
        type_text(&mut app, "A");
        ctrl(&mut app, 's');
        assert!(until(&mut app, |a| !a.busy()));
        assert!(
            matches!(app.prompt, Some(Prompt::LinkSave(..))),
            "ancestor rename must trigger LinkSave: {:?}",
            app.prompt
        );
        assert_eq!(fs::read_to_string(anc_renamed.join("child/doc.txt")).unwrap(), "anc-body\n");
        let _ = app.git.quit();
    }

    // 3. Parent directory swapped for escaping symlink right before `renameat2` (`.frn-commit`) AND right before
    //    in-place hardlinked write (`.frn-in-place`) -> second `beneath()` check blocks BOTH writes!
    {
        let root = base.join("double-check");
        let sub = root.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let f_swap = sub.join("swap.txt");
        let f_hl = sub.join("hl.txt");
        let f_hl2 = sub.join("hl2.txt");
        fs::write(&f_swap, "swap-orig\n").unwrap();
        fs::write(&f_hl, "hl-orig\n").unwrap();
        fs::hard_link(&f_hl, &f_hl2).unwrap();

        // 3a. Atomic renameat2 path: hold at `.frn-commit`, move `sub` outside `root`, release -> refused!
        let mut app = App::new_at(root.clone(), Some((f_swap.clone(), None)));
        assert!(until(&mut app, |a| a.doc.is_some() && !a.busy()));
        let commit_gate = sub.join(".frn-commit");
        hold(&commit_gate);
        let _uc = Unhold(commit_gate.clone());
        type_text(&mut app, "BOOM");
        ctrl(&mut app, 's');
        assert!(r11_wait_held(&commit_gate), "save must pause at .frn-commit");
        let escaped_sub = outside.join("escaped-sub");
        fs::rename(&sub, &escaped_sub).unwrap();
        release(&commit_gate);
        assert!(until(&mut app, |a| !a.busy()));
        assert_eq!(
            fs::read_to_string(escaped_sub.join("swap.txt")).unwrap(),
            "swap-orig\n",
            "second beneath() check before renameat2 must NOT write to moved-out parent"
        );
        assert!(matches!(app.prompt, Some(Prompt::LinkSave(..))), "{:?}", app.prompt);
        fs::rename(&escaped_sub, &sub).unwrap();

        // 3b. In-place hardlink write path: hold at `.frn-in-place`, move `sub` outside `root`, release -> refused!
        let mut app_hl = App::new_at(root.clone(), Some((f_hl.clone(), None)));
        assert!(until(&mut app_hl, |a| a.doc.is_some() && !a.busy()));
        let ip_gate = sub.join(".frn-in-place");
        hold(&ip_gate);
        let _uip = Unhold(ip_gate.clone());
        type_text(&mut app_hl, "INPLACE");
        ctrl(&mut app_hl, 's');
        assert!(r11_wait_held(&ip_gate), "hardlink save must pause at .frn-in-place");
        fs::rename(&sub, &escaped_sub).unwrap();
        release(&ip_gate);
        assert!(until(&mut app_hl, |a| !a.busy()));
        assert_eq!(
            fs::read_to_string(escaped_sub.join("hl.txt")).unwrap(),
            "hl-orig\n",
            "second beneath() check before in-place write must NOT write to moved-out parent"
        );
        assert!(matches!(app_hl.prompt, Some(Prompt::LinkSave(..))), "{:?}", app_hl.prompt);
        let _ = (app.git.quit(), app_hl.git.quit());
    }

    // 4. `canon_start_target` leaf-parent swap protection (copied file AND hardlinked same-inode parent swap)
    //    and delayed nested open through symlink parent stays fail-closed.
    {
        let p2a = base.join("start-swap-copy");
        fs::create_dir(&p2a).unwrap();
        let p2a_file = p2a.join("leaf.txt");
        fs::write(&p2a_file, "orig\n").unwrap();
        let p2a_swap = p2a.clone();
        let p2a_aside = base.join("start-swap-copy-aside");
        crate::app::BEFORE_START_PARENT.lock().unwrap().push((
            p2a_file.clone(),
            Box::new(move || {
                fs::rename(&p2a_swap, &p2a_aside).unwrap();
                fs::create_dir(&p2a_swap).unwrap();
                fs::write(p2a_swap.join("leaf.txt"), "evil\n").unwrap();
            }),
        ));
        assert!(crate::app::canon_start_target(&p2a_file).is_err());

        let p2b = base.join("start-swap-hl");
        fs::create_dir(&p2b).unwrap();
        let p2b_file = p2b.join("leaf.txt");
        fs::write(&p2b_file, "orig\n").unwrap();
        let p2b_swap = p2b.clone();
        let p2b_aside = base.join("start-swap-hl-aside");
        crate::app::BEFORE_START_PARENT.lock().unwrap().push((
            p2b_file.clone(),
            Box::new(move || {
                fs::rename(&p2b_swap, &p2b_aside).unwrap();
                fs::create_dir(&p2b_swap).unwrap();
                fs::hard_link(p2b_aside.join("leaf.txt"), p2b_swap.join("leaf.txt")).unwrap();
            }),
        ));
        assert!(crate::app::canon_start_target(&p2b_file).is_err());

        // Delayed nested open through symlink parent refuses symlink parent on B32 switch.
        let r_sym = base.join("delayed-sym");
        fs::create_dir(&r_sym).unwrap();
        let out_file = outside.join("secret.txt");
        fs::write(&out_file, "secret\n").unwrap();
        let linked_sub = r_sym.join("linked");
        std::os::unix::fs::symlink(&outside, &linked_sub).unwrap();
        let mut app_sym = App::new(r_sym.clone());
        assert!(until(&mut app_sym, |a| !a.busy()));
        pick(&mut app_sym, "linked");
        press(&mut app_sym, KeyCode::Right);
        assert!(until(&mut app_sym, |a| !a.tree.busy() && names(&a.tree).contains(&"secret.txt")));
        pick(&mut app_sym, "secret.txt");
        let delayed_path = linked_sub.join("secret.txt");
        hold(&delayed_path);
        press(&mut app_sym, KeyCode::Enter);
        assert!(r11_wait_held(&delayed_path));
        bar_type(&mut app_sym, &unrelated.to_string_lossy());
        press(&mut app_sym, KeyCode::Enter);
        assert!(until(&mut app_sym, |a| a.tree.root == unrelated && !a.tree.busy()));
        release(&delayed_path);
        assert!(until(&mut app_sym, |a| a.doc.is_some() && !a.busy()));
        assert_eq!(app_sym.root_resolved(), None);
        assert!(app_sym.root_constraints().2, "symlink parent must be permanently rejected");
        assert_eq!(app_sym.doc.as_ref().unwrap().out_link.as_deref(), Some(out_file.as_path()));
        let _ = app_sym.git.quit();
    }

    let _ = (fs::remove_dir_all(&base), fs::remove_dir_all(&outside), fs::remove_dir_all(&unrelated));
}

#[test]
fn preview_cross_mount_prefix_spoof_refused() {
    if let Some(base_os) = std::env::var_os("FRN_CROSS_MOUNT_BASE") {
        require_private_mount_ns();
        use std::io::{Read as _, Write as _};
        use std::os::fd::FromRawFd;
        let base = PathBuf::from(base_os);
        let root = base.join("root");
        let outside = base.join("outside");
        let orig_pin = match crate::app::pin_dir(&root, None, false, None) {
            crate::app::ResolveDir::Ok(p) => p,
            _ => panic!("initial pin_dir failed"),
        };

        // Case 1 (B1 exact exploit): Child unshares a second mount namespace and bind-mounts `outside` over `root`.
        // A symlink inside `root` pointing to `/proc/<child>/root/<root>/secret.txt` resolves in the parent's procfs
        // `readlink(/proc/self/fd/<fd>)` to `<root>/secret.txt` (IDENTICAL string prefix to `root.real`!), yet
        // belongs to the child's mount namespace. `beneath()` + `preview::load_in_pin` MUST refuse it!
        let mut ready_pipe = [0i32; 2];
        let mut done_pipe = [0i32; 2];
        // SAFETY: valid pipe arrays.
        assert_eq!(unsafe { libc::pipe(ready_pipe.as_mut_ptr()) }, 0);
        assert_eq!(unsafe { libc::pipe(done_pipe.as_mut_ptr()) }, 0);
        // SAFETY: forks a short-lived mount-ns helper through `crate::tests::fork()` (holding the fork gate
        // `FORKS`/`SPAWN_LOCK` so it cannot race `write_exec` or deadlock `cmd_status` in the child); reaped below.
        let pid = unsafe { fork() }.unwrap();
        if pid == 0 {
            let code = (|| -> i32 {
                // SAFETY: closes unused ends and enters child's own mount namespace.
                unsafe {
                    libc::close(ready_pipe[0]);
                    libc::close(done_pipe[1]);
                }
                if unsafe { libc::unshare(libc::CLONE_NEWNS) } != 0 {
                    return 2;
                }
                if unsafe {
                    libc::mount(
                        std::ptr::null(),
                        c"/".as_ptr(),
                        std::ptr::null(),
                        libc::MS_REC | libc::MS_PRIVATE,
                        std::ptr::null(),
                    )
                } != 0
                {
                    return 3;
                }
                let ok = cmd_status(std::process::Command::new("mount").args(["--bind"]).arg(&outside).arg(&root))
                    .is_ok_and(|s| s.success());
                if !ok {
                    return 4;
                }
                let mut w = unsafe { fs::File::from_raw_fd(ready_pipe[1]) };
                let mut r = unsafe { fs::File::from_raw_fd(done_pipe[0]) };
                if w.write_all(b"R").is_err() {
                    return 5;
                }
                let mut b = [0u8; 1];
                let _ = r.read(&mut b);
                0
            })();
            // SAFETY: exits forked helper immediately.
            unsafe { libc::_exit(code) };
        }
        unsafe {
            libc::close(ready_pipe[1]);
            libc::close(done_pipe[0]);
        }
        let mut r = unsafe { fs::File::from_raw_fd(ready_pipe[0]) };
        let w = unsafe { fs::File::from_raw_fd(done_pipe[1]) };
        let mut ack = [0u8; 1];
        assert_eq!(r.read(&mut ack).unwrap(), 1);

        let spoof_target = PathBuf::from(format!("/proc/{pid}/root{}/secret.txt", root.display()));
        let spoof_link = root.join("spoof.txt");
        std::os::unix::fs::symlink(&spoof_target, &spoof_link).unwrap();
        // Verify precondition: `/proc/self/fd` string literally starts with `root.real` (the exact B1 trap!).
        let opath = crate::app::open_at(libc::AT_FDCWD, &spoof_link, libc::O_PATH).unwrap();
        let fd_str = fs::read_link(crate::app::fd_path(&opath)).unwrap();
        assert!(
            fd_str.starts_with(&root),
            "B1 precondition: spoofed fd link should share root string prefix: {} vs {}",
            fd_str.display(),
            root.display()
        );
        match preview::load_in_pin(&spoof_link, &orig_pin, 65536) {
            Content::Note(note) => {
                assert!(note.starts_with("symlink outside folder"), "B1 must refuse prefix-spoofed symlink: {note}");
                assert!(!note.contains("SUPER_SECRET"));
            }
            other => panic!("B1: cross-namespace prefix spoof MUST NOT preview secret content: {other:?}"),
        }
        drop(w);
        let mut st = 0i32;
        loop {
            // SAFETY: reaps exact `pid` forked above.
            let got = unsafe { libc::waitpid(pid, &raw mut st, 0) };
            if got == pid {
                break;
            }
        }
        assert!(libc::WIFEXITED(st) && libc::WEXITSTATUS(st) == 0, "helper status={st:#x}");

        // Case 2: Bind-mount `outside` directly over `root` in this namespace -> preview refuses (`folder boundary changed`),
        // `beneath` returns `Replaced`, and `check_external_target` refuses `"folder boundary changed before launch"`.
        assert!(
            cmd_status(std::process::Command::new("mount").args(["--bind"]).arg(&outside).arg(&root))
                .unwrap()
                .success()
        );
        let over_file = root.join("secret.txt");
        match preview::load_in_pin(&over_file, &orig_pin, 65536) {
            Content::Note(note) => {
                assert!(note.contains("folder boundary changed"), "expected boundary-changed note: {note}");
                assert!(!note.contains("SUPER_SECRET"));
            }
            other => panic!("overmounted root must never preview outside content: {other:?}"),
        }
        #[cfg(feature = "desktop")]
        {
            let ext_err = crate::app::check_external_target(&over_file, Some(&orig_pin)).err().unwrap();
            assert!(ext_err.to_string().contains("folder boundary changed before launch"), "{ext_err}");
        }
        return;
    }

    if !mount_ns_available() {
        return;
    }
    let base = fs::canonicalize(fixture("cross-mount-spoof")).unwrap();
    let root = base.join("root");
    let outside = base.join("outside");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(root.join("in.txt"), "inside\n").unwrap();
    fs::write(outside.join("secret.txt"), "SUPER_SECRET\n").unwrap();
    let exe = std::env::current_exe().unwrap();
    let parent_ns = fs::read_link("/proc/thread-self/ns/mnt").expect("read parent mnt ns");
    let out = cmd_output(
        std::process::Command::new("unshare")
            .env("FRN_PARENT_MNT_NS", &parent_ns)
            .args([
                "-r",
                "-m",
                "--",
                "sh",
                "-c",
                "FRN_CROSS_MOUNT_BASE=\"$1\" \"$2\" --exact tests::boundary::preview_cross_mount_prefix_spoof_refused --test-threads=1 --nocapture",
                "--",
            ])
            .arg(&base)
            .arg(&exe),
    )
    .expect("spawn unshare -r -m");
    let _ = fs::remove_dir_all(&base);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "B1 mount-ns child test failed (status={:?}):\nstdout:\n{stdout}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn out_link_fail_closed_openat2_permanent_and_depth_65() {
    let base = fs::canonicalize(fixture("outlink-depth65")).unwrap();

    // B2: `out_link_for` MUST fail closed whenever `real_target` is `None` OR `boundary` is `None`.
    let pin = match crate::app::pin_dir(&base, None, false, None) {
        crate::app::ResolveDir::Ok(p) => p,
        _ => panic!("pin_dir failed"),
    };
    let inside_path = base.join("inside.txt");
    assert_eq!(crate::app::out_link_for(Some(&inside_path), Some(&pin), &inside_path), None);
    assert_eq!(
        crate::app::out_link_for(None, Some(&pin), &inside_path),
        Some(inside_path.clone()),
        "B2: None real_target must fail closed, never return None"
    );
    assert_eq!(
        crate::app::out_link_for(Some(&inside_path), None, &inside_path),
        Some(inside_path.clone()),
        "B2: None boundary must fail closed"
    );

    // B3: Permanent `openat2` errors (`ENOSYS`, `EPERM`, `EACCES`, `ENOENT`, `ENOTDIR`, `ELOOP`) MUST NOT spin in a
    //     1-second retry loop; `ENOSYS` carries a clear Linux 5.8+ message.
    assert!(
        matches!(
            crate::app::classify_openat2_err(libc::ENOSYS),
            crate::app::ResolveDir::Permanent(Some(m)) if m.contains("Linux 5.8+") && m.contains("openat2")
        ),
        "B3: ENOSYS must be permanent with clear Linux 5.8+ openat2 message"
    );
    for perm in [libc::EPERM, libc::EACCES, libc::ENOENT, libc::ENOTDIR, libc::ELOOP] {
        assert!(
            matches!(crate::app::classify_openat2_err(perm), crate::app::ResolveDir::Permanent(None)),
            "B3: errno {perm} must be classified permanent"
        );
    }
    for trans in [libc::EMFILE, libc::ENOMEM, libc::EIO, libc::EINTR] {
        assert!(
            matches!(crate::app::classify_openat2_err(trans), crate::app::ResolveDir::Transient),
            "B3: errno {trans} must remain retryable transient"
        );
    }
    fs::write(&inside_path, "b3\n").unwrap();
    let f = crate::app::open_at(libc::AT_FDCWD, &inside_path, libc::O_PATH).unwrap();
    crate::app::FAIL_BOUNDARY_CHECK_ONCE.lock().unwrap().push((base.clone(), libc::ENOSYS));
    match crate::app::beneath(&pin, &f) {
        crate::app::Beneath::Unchecked(e) => {
            assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
            assert!(e.to_string().contains("Linux 5.8+"), "{e}");
        }
        _ => panic!("B3: injected ENOSYS must return Unchecked(Unsupported)"),
    }
    crate::app::FAIL_BOUNDARY_CHECK_ONCE.lock().unwrap().push((base.clone(), libc::EMFILE));
    assert!(
        matches!(crate::app::beneath(&pin, &f), crate::app::Beneath::Unchecked(e) if e.raw_os_error() == Some(libc::EMFILE))
    );

    // Healthy 65-directory deep chain opens, previews, and saves with ZERO false-alarm `symlink` warning!
    let mut deep = base.clone();
    for i in 0..65 {
        deep.push(format!("d{i:02}"));
    }
    fs::create_dir_all(&deep).unwrap();
    let deep_file = deep.join("deep.txt");
    fs::write(&deep_file, "deep-ok\n").unwrap();
    let (_, is_dir, deep_pin) = crate::app::canon_start_target(&deep).expect("65-deep dir must pin cleanly");
    assert!(is_dir && deep_pin.is_some());
    let mut app = App::new_at_verified(deep.clone(), deep_pin, true, None);
    assert!(until(&mut app, |a| !a.busy()));
    pick(&mut app, "deep.txt");
    assert!(until(&mut app, |a| !a.busy()));
    assert!(
        matches!(app.view.as_ref().map(|v| &v.content), Some(Content::Text { .. })),
        "65-deep file must preview cleanly without false alarm: {:?}",
        app.view.as_ref().map(|v| &v.content)
    );
    open_file(&mut app, "deep.txt");
    assert_eq!(app.doc.as_ref().unwrap().out_link, None, "65-deep file must have no false symlink warning");
    type_text(&mut app, "OK ");
    ctrl(&mut app, 's');
    assert!(app.prompt.is_none(), "saving 65-deep file must not prompt LinkSave: {:?}", app.prompt);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(fs::read_to_string(&deep_file).unwrap(), "OK deep-ok\n");

    let _ = (app.git.quit(), fs::remove_dir_all(&base));
}

#[test]
fn refused_save_preserves_queued_saves() {
    struct Unrefuse(PathBuf);
    impl Drop for Unrefuse {
        fn drop(&mut self) {
            refuse(&self.0, false);
        }
    }

    let root = fs::canonicalize(fixture("refused-save-queue")).unwrap();
    let (da, db, dc, dd) = (root.join("a"), root.join("b"), root.join("c"), root.join("d"));
    for d in [&da, &db, &dc, &dd] {
        fs::create_dir_all(d).unwrap();
    }
    let fa = da.join("a.txt");
    let fb = db.join("b.txt");
    let fc = dc.join("c.txt");
    let fd = dd.join("d.txt");
    fs::write(&fa, "aaa\n").unwrap();
    fs::write(&fb, "bbb\n").unwrap();
    fs::write(&fc, "ccc\n").unwrap();
    fs::write(&fd, "ddd\n").unwrap();

    // Case 1: Real `MAX_KEY_PENDING` saturation refuses `b.txt`'s queued save while `c.txt` and `d.txt` queued behind
    // it on healthy keys MUST both complete in exact FIFO order and `app.kept` preserves `b.txt`'s notice.
    {
        let mut app = App::new_at(root.clone(), Some((fa.clone(), None)));
        assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == fa) && !a.busy()));

        app.focus = Focus::Edit;
        type_text(&mut app, "A1");
        hold(&fa);
        let _ua = Unhold(fa.clone());
        ctrl(&mut app, 's');
        assert!(r11_wait_held(&fa));

        app.open_async_for_test(fb.clone(), Duration::from_secs(30));
        assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == fb) && a.opening.is_none()));
        app.focus = Focus::Edit;
        type_text(&mut app, "B1");
        ctrl(&mut app, 's');

        app.open_async_for_test(fc.clone(), Duration::from_secs(30));
        assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == fc) && a.opening.is_none()));
        app.focus = Focus::Edit;
        type_text(&mut app, "C1");
        ctrl(&mut app, 's');

        app.open_async_for_test(fd.clone(), Duration::from_secs(30));
        assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == fd) && a.opening.is_none()));
        app.focus = Focus::Edit;
        type_text(&mut app, "D1");
        ctrl(&mut app, 's');

        // Saturate `fb`'s per-key `slow::QUEUE` (`1` running + `16` queued = `MAX_KEY_PENDING`).
        let (b_started_tx, b_started_rx) = std::sync::mpsc::channel();
        let (b_done_tx, b_done_rx) = std::sync::mpsc::channel();
        crate::slow::spawn(&fb, move || {
            let _ = b_started_tx.send(());
            let _ = b_done_rx.recv();
        });
        b_started_rx.recv_timeout(Duration::from_secs(5)).expect("fb blocker started");
        for _ in 0..16 {
            crate::slow::spawn(&fb, || {});
        }
        assert_eq!(crate::slow::queued_for_key(&fb), 16, "fb queue must be saturated at MAX_KEY_PENDING");

        let d_saved_hold = fd.with_file_name(".frn-saved");
        hold(&d_saved_hold);
        let _ud = Unhold(d_saved_hold.clone());

        release(&fa);
        assert!(until(&mut app, |_| waiting(&d_saved_hold) > 0), "D must start after B is refused and C completes");
        assert_eq!(fs::read_to_string(&fa).unwrap(), "A1aaa\n", "A must be saved first");
        assert_eq!(fs::read_to_string(&fb).unwrap(), "bbb\n", "saturated B must NOT be written");
        assert_eq!(fs::read_to_string(&fc).unwrap(), "C1ccc\n", "C must be saved BEFORE D in FIFO order");

        release(&d_saved_hold);
        assert!(until(&mut app, |a| !a.saving() && !a.busy()));
        assert_eq!(fs::read_to_string(&fd).unwrap(), "D1ddd\n", "D must be saved after C");
        // Ctrl-Q must surface `kept`'s path-scoped refusal notice for `b.txt` instead of quitting silently!
        ctrl(&mut app, 'q');
        assert!(!app.quit, "first Ctrl-Q must surface kept refusal for b.txt instead of quitting");
        assert!(
            app.msg.as_ref().is_some_and(|(m, t)| m.contains("b.txt") && m.contains("thread") && *t == Tone::Bad),
            "Ctrl-Q warning must preserve b.txt refusal notice, got {:?}",
            app.msg
        );

        let _ = b_done_tx.send(());
        let deadline = Instant::now() + Duration::from_secs(5);
        while crate::slow::queued_for_key(&fb) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = app.git.quit();
    }

    // Case 2: Refused save on the currently open document (`b.txt`) marks `b.txt` unsaved (`buf.dirty()`) and names
    // `b.txt` while earlier queued healthy saves (`a.txt`, `c.txt`) complete intact.
    {
        fs::write(&fa, "aaa\n").unwrap();
        fs::write(&fb, "bbb\n").unwrap();
        fs::write(&fc, "ccc\n").unwrap();
        let mut app = App::new_at(root.clone(), Some((fa.clone(), None)));
        assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == fa) && !a.busy()));
        app.focus = Focus::Edit;
        type_text(&mut app, "A2");
        hold(&fa);
        let _ua = Unhold(fa.clone());
        ctrl(&mut app, 's');
        assert!(r11_wait_held(&fa));

        app.open_async_for_test(fc.clone(), Duration::from_secs(30));
        assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == fc) && a.opening.is_none()));
        app.focus = Focus::Edit;
        type_text(&mut app, "C2");
        ctrl(&mut app, 's');

        app.open_async_for_test(fb.clone(), Duration::from_secs(30));
        assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == fb) && a.opening.is_none()));
        app.focus = Focus::Edit;
        type_text(&mut app, "B2");
        ctrl(&mut app, 's');

        refuse(&fb, true);
        let _ur = Unrefuse(fb.clone());
        release(&fa);
        assert!(until(&mut app, |a| !a.saving() && !a.busy()));
        assert_eq!(fs::read_to_string(&fa).unwrap(), "A2aaa\n");
        assert_eq!(fs::read_to_string(&fc).unwrap(), "C2ccc\n");
        assert_eq!(fs::read_to_string(&fb).unwrap(), "bbb\n");
        assert!(app.doc.as_ref().is_some_and(|d| d.path == fb && d.buf.dirty()), "refused open doc B must stay dirty");
        assert!(
            app.msg.as_ref().is_some_and(|(m, t)| m.contains("b.txt") && m.contains("thread") && *t == Tone::Bad),
            "refusal message must identify b.txt, got {:?}",
            app.msg
        );
        let _ = app.git.quit();
    }

    // Case 3: A refused save (`Lost::Save`) MUST append to `self.kept` rather than overwriting an
    // earlier `.frn-conflict-1` recovery filename, so `Ctrl-Q` surfaces BOTH notes.
    {
        fs::write(&fa, "aaa\n").unwrap();
        fs::write(&fb, "bbb\n").unwrap();
        fs::write(&fc, "ccc\n").unwrap();
        let mut app = App::new_at(root.clone(), Some((fa.clone(), None)));
        assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == fa) && !a.busy()));

        let a_commit_hold = fa.with_file_name(".frn-commit");
        hold(&a_commit_hold);
        let _ua = Unhold(a_commit_hold.clone());
        app.focus = Focus::Edit;
        type_text(&mut app, "A3");
        ctrl(&mut app, 's');
        assert!(r11_wait_held(&a_commit_hold), "a.txt save must pause at .frn-commit");

        // Queue `b.txt`'s save behind `a.txt` and move to clean `c.txt` so `Ctrl-Q` surfaces `self.kept` directly.
        app.open_async_for_test(fb.clone(), Duration::from_secs(30));
        assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == fb) && a.opening.is_none()));
        app.focus = Focus::Edit;
        type_text(&mut app, "B3");
        ctrl(&mut app, 's');

        app.open_async_for_test(fc.clone(), Duration::from_secs(30));
        assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == fc) && a.opening.is_none()));

        // Trigger a concurrent external edit on `a.txt` so `a.txt` saves with a `.frn-conflict-1` recovery file in
        // `self.kept`, while `b.txt`'s queued save is refused (`Lost::Save`) right after it!
        fs::write(&fa, "external-edit\n").unwrap();
        refuse(&fb, true);
        let _ur = Unrefuse(fb.clone());
        release(&a_commit_hold);
        assert!(until(&mut app, |a| !a.saving() && !a.busy()));

        ctrl(&mut app, 'q');
        assert!(!app.quit, "first Ctrl-Q must surface preserved kept notes instead of quitting");
        assert!(
            app.msg
                .as_ref()
                .is_some_and(|(m, t)| { m.contains("a.txt.frn-conflict-1") && m.contains("b.txt") && *t == Tone::Bad }),
            "Ctrl-Q must surface BOTH recovery filename and refused b.txt save, got {:?}",
            app.msg
        );
        let _ = app.git.quit();
    }

    let _ = fs::remove_dir_all(&root);
}
