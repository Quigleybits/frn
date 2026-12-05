use super::*;

/// Creates a symlink at `link` pointing to folder `to`.
fn dir_link(to: &std::path::Path, link: &std::path::Path) -> bool {
    std::os::unix::fs::symlink(to, link).is_ok()
}

#[cfg(feature = "git")]
#[test]
fn the_git_status_of_frn_turns_off_the_filter_drivers_of_every_config() {
    // S1: a repo config can make the Git LFS driver of the user's own config start a program, so that driver is off too.
    let args = git::safe_args("filter.lfs.clean\0filter.lfs.process\0filter.evil.smudge\0").unwrap().join(" ");
    let lfs = "-c filter.lfs.clean= -c filter.lfs.smudge= -c filter.lfs.process= -c filter.lfs.required=false";
    assert!(args.contains(lfs) && args.contains("-c filter.evil.clean="), "{args}");
    assert_eq!(git::safe_args("filter.a=b.clean\0"), None, "-c would end the key at the =");
}

#[cfg(feature = "git")]
#[test]
fn a_repo_whose_work_tree_is_above_the_opened_folder_gets_no_colors() {
    // S2: core.worktree in the.git of the opened folder cannot make the git status of frn read the folders above it.
    let up = fixture("worktreeup");
    let root = std::fs::canonicalize(up.join("b")).unwrap();
    if !git_sandbox_here(&root) {
        return;
    }
    fs::write(root.join("in.txt"), "x").unwrap();
    let git_in = |args: &[&str]| {
        std::process::Command::new("git").args(args).current_dir(&root).output().is_ok_and(|o| o.status.success())
    };
    if !git_in(&["init", "-q"]) {
        return no_repo_here("this test");
    }
    assert!(git_in(&["config", "core.worktree", "../.."]));
    let marks = frn_marks(&root).marks;
    assert!(marks.is_empty(), "S2: no scan of the folder above: {marks:?}");
    assert!(git_in(&["config", "--unset", "core.worktree"]));
    assert_eq!(frn_marks(&root).mark(&root.join("in.txt"), false), Some(Mark::New), "a plain repo keeps its colors");
    let _ = fs::remove_dir_all(&up);
}

#[test]
fn a_save_over_a_file_that_became_a_link_asks_first_and_names_the_target() {
    // S3 (a): the prompt names the file that the save would write, not the old name.
    let root = fixture("becamelink");
    let out = fixture("becamelink-out");
    let target = out.join("x.rs");
    fs::write(&target, "outside\n").unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "X");
    fs::remove_file(root.join("a.rs")).unwrap();
    std::os::unix::fs::symlink(&target, root.join("a.rs")).unwrap();
    ctrl(&mut app, 's');
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "{:?}", app.prompt);
    let bottom = screen_row(&draw_at(&mut app, 120, 12), 11);
    assert!(bottom.contains("becamelink-out") && bottom.contains("x.rs"), "S3: the real target: {bottom}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "outside\n");
    assert!(temp_files(&out).is_empty());
    let _ = (fs::remove_dir_all(&root), fs::remove_dir_all(&out));
}

#[test]
fn a_save_never_writes_into_a_folder_that_became_a_link() {
    // S3 (b): the save checks the folder before it makes the temporary file, and S on the prompt does not write there.
    let root = fixture("dirlink");
    let out = fixture("dirlink-out");
    let mut app = App::new(root.clone());
    bar_type(&mut app, &root.join("A").join("inner.md").to_string_lossy());
    press(&mut app, KeyCode::Enter);
    assert!(app.doc.as_ref().is_some_and(|d| d.path.ends_with("inner.md")), "{:?}", app.msg);
    type_text(&mut app, "X");
    fs::rename(root.join("A"), root.join("A-old")).unwrap();
    if !dir_link(&out.join("A"), &root.join("A")) {
        return eprintln!("no folder link: the test does not apply");
    }
    ctrl(&mut app, 's');
    let bottom = screen_row(&draw_at(&mut app, 120, 12), 11);
    assert!(bottom.contains("dirlink-out"), "S3: the prompt names the folder that the save would write: {bottom}");
    assert!(temp_files(&out.join("A")).is_empty(), "no temporary file in the other folder");
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert_eq!(fs::read_to_string(out.join("A/inner.md")).unwrap(), "# inner\n", "S does not write there either");
    assert!(temp_files(&out.join("A")).is_empty());
    assert!(matches!(app.msg, Some((_, Tone::Bad))) && app.doc.as_ref().unwrap().buf.dirty(), "{:?}", app.msg);
    let _ = fs::remove_dir(root.join("A"));
    let _ = (fs::remove_dir_all(&root), fs::remove_dir_all(&out));
}

#[test]
fn a_save_makes_its_temporary_file_in_the_folder_that_it_checked() {
    // R9: the folder becomes a link after its check, just before the temporary file is made. The text does not go into
    // the other folder, and the temporary file is made and removed in the checked folder. First a plain save, then S on
    // the prompt (`force`), then S again, where the file in the other folder has two names, so a save there would write
    // in place. Each rename goes by the folder handle, so the text ends in the checked folder. The document path then
    // opens the file in the other folder, so the save is not saved, and the error says where the text is (C9 T13).
    for (n, force, two) in [(0, false, false), (1, true, false), (2, true, true)] {
        let (root, out) = (fixture(&format!("tempat{n}")), fixture(&format!("tempat-out{n}")));
        let (dir, file) = (root.join("A"), root.join("A").join("f.md"));
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(out.join("A")).unwrap();
        fs::write(out.join("A/f.md"), "keep\n").unwrap();
        if two {
            fs::hard_link(out.join("A/f.md"), out.join("A/g.md")).unwrap();
        }
        fs::write(&file, "old\n").unwrap();
        let disk = app::seen(&file).1;
        let gate = dir.join(".frn-temp");
        hold(&gate);
        let _unhold = Unhold(gate.clone());
        let (path, want) = (file.clone(), app::seen(&file));
        let save = spawned(move || {
            let (disk, force) = if force { (Default::default(), Some(want)) } else { (disk, None) };
            app::write_file(&path, "new\n", disk, force.as_ref()).map(|r| r.is_ok()).map_err(|e| e.to_string())
        });
        let end = Instant::now() + Duration::from_secs(5);
        while waiting(&gate) == 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(waiting(&gate), 1, "force {force}: the save waits before its temporary file");
        fs::rename(&dir, root.join("A-old")).unwrap();
        let linked = dir_link(&out.join("A"), &dir);
        release(&gate);
        let saved = within(&save);
        assert!(linked, "the folder link is made");
        assert_eq!(fs::read_to_string(out.join("A/f.md")).unwrap(), "keep\n", "force {force}: no text there");
        assert!(temp_files(&out.join("A")).is_empty(), "force {force}: no temporary file in the other folder");
        assert!(temp_files(&root.join("A-old")).is_empty(), "force {force}: removed in the checked folder");
        assert_eq!(fs::read_to_string(root.join("A-old/f.md")).unwrap(), "new\n", "force {force}: by the handle");
        let at = fs::canonicalize(root.join("A-old")).unwrap().join("f.md").display().to_string();
        assert!(saved.as_ref().is_err_and(|e| e.starts_with(&at)), "force {force}: M9 names {at}: {saved:?}");
        let _ = fs::remove_dir(&dir);
        let _ = (fs::remove_dir_all(&root), fs::remove_dir_all(&out));
    }
}

#[test]
fn an_in_place_save_opens_a_name_that_is_not_utf_8_as_it_is() {
    // The write in place opens the raw bytes of the name, not a lossy copy of it.
    use std::os::unix::ffi::OsStrExt;
    let root = fixture("tempat-bytes");
    let file = root.join(std::ffi::OsStr::from_bytes(b"f\xff.md"));
    fs::write(&file, "old\n").unwrap();
    fs::hard_link(&file, root.join("g.md")).unwrap();
    let saved = app::write_file(&file, "new\n", Default::default(), Some(&app::seen(&file)));
    assert!(matches!(saved, Ok(Ok(_))), "{:?}", saved.map(|r| r.is_ok()));
    assert_eq!(fs::read_to_string(root.join("g.md")).unwrap(), "new\n", "written in place, so both names keep it");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_in_place_save_whose_file_is_replaced_says_so_and_keeps_the_new_text() {
    // X1: no `saved` after another program put a new file in place during an in-place write. X2: the temporary file
    // with the new text stays.
    let root = fixture("inplace");
    let file = root.join("a.rs");
    fs::hard_link(&file, root.join("b.rs")).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "X");
    let gate = root.join(".frn-in-place");
    hold(&gate);
    ctrl(&mut app, 's');
    let end = Instant::now() + Duration::from_secs(5);
    while waiting(&gate) == 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(waiting(&gate), 1, "the save waits before its in-place write");
    fs::rename(&file, root.join("moved.rs")).unwrap();
    fs::write(&file, "other\n").unwrap();
    release(&gate);
    assert!(until(&mut app, |a| !a.busy()));
    let kept = temp_files(&root);
    assert_eq!(kept.len(), 1, "X2: the new text stays on the disk");
    // The error names the temporary file that holds the new text.
    let named = |m: &(String, Tone)| m.0.starts_with("cannot save") && m.0.contains(&kept[0]) && m.1 == Tone::Bad;
    assert!(app.msg.as_ref().is_some_and(named), "{:?}", app.msg);
    assert!(app.doc.as_ref().unwrap().buf.dirty());
    assert_eq!(fs::read_to_string(&file).unwrap(), "other\n");
    assert_eq!(fs::read_to_string(root.join(&kept[0])).unwrap(), "Xfn main() {}\n");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_undo_during_a_slow_save_still_asks_before_another_file_opens() {
    // X3: the save writes the text of its key, so the undo is not on the disk yet.
    let root = fixture("undosave");
    let file = root.join("a.rs");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "X");
    hold(&file);
    ctrl(&mut app, 's');
    ctrl(&mut app, 'z');
    app.focus = Focus::Tree;
    pick(&mut app, "z.toml");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.prompt, Some(Prompt::Unsaved(Then::Open(root.join("z.toml"), None, None))));
    confirm_prompt(&mut app, KeyCode::Char('s'));
    release(&file);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(fs::read_to_string(&file).unwrap(), "fn main() {}\n", "the undo is saved after the slow save");
    assert!(app.doc.as_ref().is_some_and(|d| d.path.ends_with("z.toml")));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_overwrite_prompt_goes_when_another_file_opens() {
    // X4: the prompt for a.rs does not stay for z.toml, so S cannot save z.toml with no check.
    let root = fixture("promptgoes");
    let other = root.join("z.toml");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "X");
    app.focus = Focus::Tree;
    pick(&mut app, "z.toml");
    press(&mut app, KeyCode::Enter);
    hold(&other);
    confirm_prompt(&mut app, KeyCode::Char('d'));
    fs::write(root.join("a.rs"), "changed on the disk\n").unwrap();
    ctrl(&mut app, 's');
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "{:?}", app.prompt);
    release(&other);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.doc.as_ref().is_some_and(|d| d.path == other));
    assert_eq!(app.prompt, None, "X4: the prompt of a.rs goes");
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(fs::read_to_string(&other).unwrap(), "x = 1\n");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn many_saves_while_a_save_hangs_keep_only_the_newest_and_need_little_stack() {
    // X10: a held Ctrl-S during a stalled save keeps one waiting save per file, and the saves do not nest.
    let root = fixture("manysaves");
    let file = root.join("a.rs");
    let run = std::thread::Builder::new().stack_size(1 << 20);
    let (r, f) = (root.clone(), file.clone());
    let done = run.spawn(move || {
        let mut app = App::new(r);
        open_file(&mut app, "a.rs");
        hold(&f);
        ctrl(&mut app, 's');
        for _ in 0..600 {
            type_text(&mut app, "x");
            ctrl(&mut app, 's');
        }
        release(&f);
        assert!(until(&mut app, |a| !a.busy()));
        app.doc.as_ref().unwrap().buf.dirty()
    });
    assert!(!done.unwrap().join().unwrap(), "the newest save leaves the file saved");
    assert_eq!(fs::read_to_string(&file).unwrap(), "x".repeat(600) + "fn main() {}\n");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_q_asks_again_while_a_save_runs() {
    // X13: a save still runs after discarding on the quit prompt or switching to another clean file.
    let root = fixture("quitsave");
    let file = root.join("a.rs");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "X");
    hold(&file);
    ctrl(&mut app, 's');
    ctrl(&mut app, 'q');
    assert_eq!(app.prompt, Some(Prompt::Unsaved(Then::Quit)));
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert!(!app.quit && app.msg.is_some(), "X13: D while a save runs warns instead of quitting mid-save");
    ctrl(&mut app, 'q');
    assert!(app.quit, "a second Ctrl-Q quits");
    app.quit = false;
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    pick(&mut app, "z.toml");
    press(&mut app, KeyCode::Enter);
    confirm_prompt(&mut app, KeyCode::Char('d'));
    ctrl(&mut app, 'q');
    assert!(!app.quit && app.msg.is_some(), "X13: Ctrl-Q with a clean file warns while a save runs");
    ctrl(&mut app, 'q');
    assert!(app.quit, "a second Ctrl-Q quits");
    release(&file);
    assert!(until(&mut app, |a| !a.busy()));
    // A Then::Quit save that finishes while another queued save starts warns instead of killing the queued save.
    app.quit = false;
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    open_file(&mut app, "a.rs");
    type_text(&mut app, "Y");
    hold(&file);
    ctrl(&mut app, 'q');
    confirm_prompt(&mut app, KeyCode::Char('s'));
    press(&mut app, KeyCode::Enter);
    ctrl(&mut app, 's');
    ctrl(&mut app, 'z');
    release(&file);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(fs::read_to_string(&file).unwrap(), "Y\nXfn main() {}\n", "the queued save finished intact");
    assert!(!app.quit, "the first Then::Quit did not kill the queued save");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn undo_puts_back_a_lone_cr_and_the_ending_of_each_line() {
    // X7: undo restores the CR flags of the lines that the change removed.
    let mut buf = Buffer::new("a\r");
    buf.cur = buf.end();
    buf.insert("\n", Kind::Other);
    buf.anchor = Some(Pos::new(0, 0));
    buf.cur = buf.end();
    buf.delete(true);
    assert_eq!(buf.text(), "");
    buf.undo();
    assert_eq!((buf.text().as_str(), buf.lines[0].as_str()), ("a\r\n", "a\r"));
    buf.undo();
    assert_eq!(buf.text(), "a\r");
    assert!(!buf.dirty(), "the text is the saved text");
    buf.redo();
    buf.redo();
    assert_eq!(buf.text(), "");
    let mut mixed = Buffer::new("a\r\nb\nc\r\r\nd");
    mixed.anchor = Some(Pos::new(0, 0));
    mixed.cur = mixed.end();
    mixed.delete(true);
    mixed.undo();
    let crlf = mixed.crlf.clone();
    assert_eq!((mixed.text().as_str(), crlf.as_slice()), ("a\r\nb\nc\r\r\nd", [true, false, true, true].as_slice()));
}

#[test]
fn ctrl_v_with_empty_text_keeps_the_selection() {
    // X8: an empty clipboard text, or an empty own copy, pastes nothing.
    use crate::clip::{Clip, TEST};
    let set = |clip: Clip| TEST.with(|t| *t.borrow_mut() = clip);
    let root = fixture("cliptextempty");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    for clip in [Clip::Text(String::new()), Clip::Unreadable] {
        app.clip = String::new();
        ctrl(&mut app, 'a');
        set(clip);
        ctrl(&mut app, 'v');
        assert_eq!(lines(&app)[0], "fn main() {}", "X8: the selected text stays");
        assert_eq!(app.msg.as_ref().map(|m| m.0.as_str()), Some("the clipboard holds no text"));
    }
    assert!(!app.doc.as_ref().unwrap().buf.dirty(), "no undo step");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_linux_trash_never_replaces_an_item_in_its_files_folder() {
    // X11: the move to `files` is a rename that cannot replace, so an item that comes there first stays.
    let root = fixture("trashkeep");
    let trash = root.join("Trash");
    fs::create_dir_all(trash.join("files")).unwrap();
    fs::write(trash.join("files/a.rs"), "keep").unwrap();
    crate::trash::put_in(&root.join("a.rs"), &trash).unwrap();
    assert_eq!(fs::read_to_string(trash.join("files/a.rs")).unwrap(), "keep");
    assert_eq!(fs::read_to_string(trash.join("files/a.rs.2")).unwrap(), "fn main() {}\n");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_folder_that_holds_the_trash_stays_and_gets_a_clear_note() {
    // M03: the kernel refuses this move with EINVAL, which frn must not report as a file system limit.
    let root = fixture("trashholder");
    let trash = root.join("A/Trash");
    let err = crate::trash::put_in(&root.join("A"), &trash).unwrap_err();
    assert!(err.to_string().contains("inside this folder"), "{err}");
    assert!(root.join("A/inner.md").is_file());
    assert!(!trash.exists(), "frn made no Trash folders");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_folder_that_holds_the_trash_through_a_link_stays_and_the_note_names_both_causes() {
    // the data folder is a link into the folder, so the paths do not show that the folder holds the Trash.
    // The kernel gives EINVAL, and the note must not blame only the file system.
    let root = fixture("trashlink");
    std::os::unix::fs::symlink(root.join("A"), root.join("data")).unwrap();
    let err = crate::trash::put_in(&root.join("A"), &root.join("data/Trash")).unwrap_err();
    assert!(err.to_string().contains("or the Trash is inside this folder"), "{err}");
    assert!(root.join("A/inner.md").is_file());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_save_keeps_the_extended_attributes_and_the_acl_on_linux() {
    // X12: the new file gets the extended attributes of the old one, its ACL among them. The folder is in the current
    // folder, because /tmp can be a tmpfs with no user attributes.
    use std::os::unix::ffi::OsStrExt;
    let dir = std::env::current_dir().unwrap().join(format!("frn-xattr-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let file = dir.join("a.txt");
    fs::write(&file, "old\n").unwrap();
    let c = |b: &[u8]| std::ffi::CString::new(b).unwrap();
    let (path, name) = (c(file.as_os_str().as_bytes()), c(b"user.frn"));
    // SAFETY: the names are C strings and the value has its true length.
    if unsafe { libc::setxattr(path.as_ptr(), name.as_ptr(), b"1".as_ptr().cast(), 1, 0) } != 0 {
        let _ = fs::remove_dir_all(&dir);
        return eprintln!("this file system has no user attributes: the test does not apply");
    }
    let acl = std::process::Command::new("setfacl").args(["-m", "u:nobody:r"]).arg(&file).status();
    let acl = acl.is_ok_and(|s| s.success());
    app::write_file(&file, "new\n", Default::default(), Some(&app::seen(&file))).unwrap().unwrap();
    let mut value = [0u8; 8];
    // SAFETY: as above, and `value` is a valid place for the result.
    let n = unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), value.as_mut_ptr().cast(), value.len()) };
    assert_eq!((n, value[0]), (1, b'1'), "X12: the user attribute stays");
    if acl {
        let out = std::process::Command::new("getfacl").arg(&file).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("user:nobody:r--"), "X12: the ACL stays");
    } else {
        eprintln!("no setfacl: the ACL part did not run");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_file_action_whose_thread_cannot_start_says_so_and_frn_goes_on() {
    // X25: frn shows an error and keeps running when the system starts no more threads.
    let root = fixture("nothread");
    let file = root.join("a.rs");
    let mut app = App::new(root.clone());
    pick(&mut app, "a.rs");
    assert!(until(&mut app, |a| !a.busy()), "the preview read ends first");
    // The thread of the read can still hold the key for a moment after its result.
    let free = |p: &std::path::Path| {
        while crate::slow::now(p, || ()).is_none() {
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    free(&file);
    refuse(&file, true);
    press(&mut app, KeyCode::Enter);
    assert!(app.doc.is_none(), "the open did not start");
    assert!(app.msg.as_ref().is_some_and(|m| m.0.contains("thread") && m.1 == Tone::Bad), "{:?}", app.msg);
    assert!(until(&mut app, |a| !a.busy()), "nothing waits for the open that did not start");
    refuse(&file, false);
    open_file(&mut app, "a.rs");
    type_text(&mut app, "X");
    free(&file);
    refuse(&file, true);
    ctrl(&mut app, 's');
    assert!(app.msg.as_ref().is_some_and(|m| m.0.contains("thread")), "{:?}", app.msg);
    refuse(&file, false);
    ctrl(&mut app, 's');
    assert_eq!(fs::read_to_string(&file).unwrap(), "Xfn main() {}\n", "a later save runs");
    let _ = fs::remove_dir_all(&root);
}

/// The path that the overwrite prompt names for `path`: its folder in full.
fn named_at(path: &std::path::Path) -> PathBuf {
    fs::canonicalize(path.parent().unwrap()).unwrap().join(path.file_name().unwrap())
}

#[test]
fn s_writes_only_the_file_that_its_prompt_named() {
    // if the open name leads to another file than the prompt named, S asks again.
    let root = fixture("snamed");
    let file = root.join("a.rs");
    let got = app::write_file(&file, "new\n", Default::default(), Some(&(root.join("b.rs"), Default::default())));
    let got = got.unwrap();
    assert!(matches!(&got, Err((p, _)) if *p == named_at(&file)), "R1: a new prompt names a.rs");
    assert_eq!(fs::read_to_string(&file).unwrap(), "fn main() {}\n", "R1: S for b.rs does not write a.rs");
    app::write_file(&file, "new\n", Default::default(), Some(&app::seen(&file))).unwrap().unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "new\n");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_plain_save_does_not_jump_a_confirmed_save_that_waits() {
    // the saves that wait keep their order, so the newest text ends on the disk.
    let root = fixture("saveorder");
    let file = root.join("a.rs");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    hold(&file);
    let _unhold = Unhold(file.clone());
    type_text(&mut app, "1");
    ctrl(&mut app, 's');
    type_text(&mut app, "2");
    ctrl(&mut app, 's');
    type_text(&mut app, "3");
    app.prompt = Some(Prompt::Overwrite(Then::Stay, named_at(&file), app::seen(&file).1));
    confirm_prompt(&mut app, KeyCode::Char('s'));
    type_text(&mut app, "4");
    ctrl(&mut app, 's');
    release(&file);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(fs::read_to_string(&file).unwrap(), "1234fn main() {}\n", "R4: the newest text is on the disk");
    // Save 3 asks again, because saves 1 and 2 changed the file that its prompt saw. Save 4 ends last, so its result
    // ends that prompt. A save 4 that jumped save 3 would leave the prompt.
    assert!(app.prompt.is_none(), "no prompt of save 3: {:?}", app.prompt);
    assert_eq!(app.msg.as_ref().map(|m| m.0.as_str()), Some("a.rs saved"), "save 4 ends last");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_file_action_with_no_thread_keeps_the_waiting_save_of_another_file() {
    // an action that gets no thread ends only its own state.
    let root = fixture("lostother");
    let (file, other) = (root.join("a.rs"), root.join("z.toml"));
    let (mut app, _) = trash_app(&root);
    open_file(&mut app, "a.rs");
    hold(&file);
    let _unhold = Unhold(file.clone());
    type_text(&mut app, "1");
    ctrl(&mut app, 's');
    type_text(&mut app, "2");
    ctrl(&mut app, 's');
    let deadline = Instant::now() + Duration::from_secs(5);
    while crate::slow::now(&other, || ()).is_none() {
        assert!(Instant::now() < deadline, "the slow calls stay held");
        std::thread::sleep(Duration::from_millis(1));
    }
    refuse(&other, true);
    app.prompt = Some(Prompt::Delete(other.clone(), app.tree.listed(&other)));
    confirm_prompt(&mut app, KeyCode::Enter);
    refuse(&other, false);
    assert!(app.msg.as_ref().is_some_and(|m| m.0.contains("thread")), "{:?}", app.msg);
    release(&file);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(other.exists());
    assert_eq!(fs::read_to_string(&file).unwrap(), "12fn main() {}\n", "R5: the save that waited still runs");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_overwrite_prompt_keeps_the_file_name_of_a_long_path_and_shows_no_control_text() {
    // A long conflicting target path keeps its tail visible in the overwrite prompt.
    let root = fixture("longprompt");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    let real = root.join("x".repeat(90)).join("odd\u{1b}[2Jname.rs");
    app.prompt = Some(Prompt::Overwrite(Then::Stay, real, Default::default()));
    let bottom = screen_row(&draw_at(&mut app, 80, 12), 11);
    assert!(bottom.contains("name.rs changed on disk") && !bottom.contains('\u{1b}'), "R6: {bottom}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_confirmed_save_of_a_write_only_file_keeps_its_hard_links() {
    // the id of a file with no read permission still comes from a handle.
    use std::os::unix::fs::PermissionsExt;
    let root = fixture("writeonly");
    let (file, other) = (root.join("a.rs"), root.join("b.rs"));
    fs::hard_link(&file, &other).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o200)).unwrap();
    app::write_file(&file, "new\n", Default::default(), Some(&app::seen(&file))).unwrap().unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read_to_string(&other).unwrap(), "new\n", "R2: both names have the new text");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_save_into_a_folder_with_a_default_acl_keeps_the_old_access() {
    // the new file gets no ACL that the old file did not have. The folder is new in the
    // current folder, because /tmp can be a tmpfs with no ACL.
    let dir = std::env::current_dir().unwrap().join(format!("frn-dacl-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let file = dir.join("a.txt");
    fs::write(&file, "old\n").unwrap();
    let set = std::process::Command::new("setfacl").args(["-d", "-m", "u:nobody:r"]).arg(&dir).status();
    if set.is_ok_and(|s| s.success()) {
        app::write_file(&file, "new\n", Default::default(), Some(&app::seen(&file))).unwrap().unwrap();
        let acl = std::process::Command::new("getfacl").arg("-c").arg(&file).output().unwrap();
        assert!(!String::from_utf8_lossy(&acl.stdout).contains("nobody"), "R7: no ACL from the folder");
        assert_eq!(fs::read_to_string(&file).unwrap(), "new\n");
    } else {
        eprintln!("this file system has no ACL: the test does not apply");
    }
    let _ = (fs::remove_file(&file), fs::remove_dir(&dir));
}

fn no_swap(path: &std::path::Path) {
    NO_SWAP.lock().unwrap().push(crate::slow::key(path));
}

fn bad_sync(dir: &std::path::Path) {
    BAD_SYNC.lock().unwrap().push(crate::slow::key(dir));
}

/// Saves `new` to `file` on a thread with `disk` and `force`, holds the save at the gate `gate` next to the file, runs
/// `at_gate` while the save waits there, and gives the result.
fn save_held(
    file: &std::path::Path,
    gate: &str,
    disk: app::Disk,
    force: Option<(PathBuf, app::Disk)>,
    at_gate: impl FnOnce(),
) -> std::io::Result<app::Wrote> {
    let key = file.with_file_name(gate);
    hold(&key);
    let _unhold = Unhold(key.clone());
    let path = file.to_path_buf();
    let save = spawned(move || app::write_file(&path, "new\n", disk, force.as_ref()));
    wait_at(&key);
    at_gate();
    release(&key);
    within(&save)
}

/// The note of a save that saved. Any other result fails the test.
fn note_of(got: std::io::Result<app::Wrote>) -> Option<String> {
    match got {
        Ok(Ok((_, note, ..))) => note.map(|n| n.0),
        other => panic!("not saved: {other:?}"),
    }
}

#[test]
fn s_asks_again_when_the_file_changes_after_the_prompt() {
    // C9 T1: S on the overwrite prompt saves only over what the prompt saw, so a write after the prompt asks again.
    let root = fixture("sagain");
    let file = root.join("a.rs");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "x");
    fs::write(&file, "A\n").unwrap();
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "{:?}", app.prompt);
    fs::write(&file, "BB\n").unwrap();
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "a new prompt: {:?}", app.prompt);
    assert_eq!(fs::read_to_string(&file).unwrap(), "BB\n");
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(fs::read_to_string(&file).unwrap(), "xfn main() {}\n");
    assert!(app.prompt.is_none() && temp_files(&root).is_empty(), "{:?}", app.prompt);
}

#[test]
fn s_after_a_delete_asks_again_when_a_file_comes_back() {
    // C9 T2: the prompt saw no file, and S finds one, so frn asks again and does not replace it.
    let root = fixture("sback");
    let file = root.join("a.rs");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "x");
    fs::remove_file(&file).unwrap();
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "{:?}", app.prompt);
    fs::write(&file, "other\n").unwrap();
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "a new prompt: {:?}", app.prompt);
    assert_eq!(fs::read_to_string(&file).unwrap(), "other\n");
}

#[test]
fn s_asks_again_when_the_folder_is_new_at_the_same_path() {
    // C9 T3: S binds to the folder of the prompt, so a new folder at the same path asks again.
    let root = fixture("snewdir");
    let file = root.join("A/f.md");
    fs::write(&file, "f\n").unwrap();
    let mut app = App::new_at(root.clone(), Some((file.clone(), None)));
    assert!(until(&mut app, |a| !a.busy()) && app.doc.is_some());
    type_text(&mut app, "x");
    fs::remove_file(&file).unwrap();
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "{:?}", app.prompt);
    fs::rename(root.join("A"), root.join("A-old")).unwrap();
    fs::create_dir(root.join("A")).unwrap();
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "a new prompt: {:?}", app.prompt);
    assert!(!file.exists() && !root.join("A-old/f.md").exists());
}

#[test]
fn a_change_at_the_last_moment_is_kept_as_a_conflict_copy() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    // C9 T4: at the gate before the swap, (a) a write, (b) a write of the same size with the old time, (c) a new file
    // with the same bytes and time, (d) a folder and (m) a chmod are each kept as `f.md.frn-conflict-1`. (e) No
    // change gives no copy. (f) A file past the preview limit is read whole, so a late write of the same size and time
    // is M2.
    let set_time = |p: &std::path::Path, t: std::time::SystemTime| {
        fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
    };
    for case in ['a', 'b', 'c', 'd', 'm', 'e'] {
        let root = fixture(&format!("late{case}"));
        let file = root.join("f.md");
        fs::write(&file, "old\n").unwrap();
        let meta = fs::metadata(&file).unwrap();
        let (time, mode) = (meta.modified().unwrap(), (meta.mode() & 0o7777) ^ 0o040);
        let got = save_held(&file, ".frn-swap", app::seen(&file).1, None, || match case {
            'a' => fs::write(&file, "other\n").unwrap(),
            'b' => {
                fs::write(&file, "OLD\n").unwrap();
                set_time(&file, time);
            }
            'c' => {
                let x = root.join("x");
                fs::write(&x, "old\n").unwrap();
                set_time(&x, time);
                fs::rename(&x, &file).unwrap();
            }
            'd' => {
                fs::remove_file(&file).unwrap();
                fs::create_dir(&file).unwrap();
                fs::write(file.join("in.md"), "inside\n").unwrap();
            }
            'm' => fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap(),
            _ => {}
        });
        let (note, copy) = (note_of(got), root.join("f.md.frn-conflict-1"));
        assert_eq!(fs::read_to_string(&file).unwrap(), "new\n", "case {case}");
        assert!(temp_files(&root).is_empty(), "case {case}: no temporary file");
        if case == 'e' {
            assert!(note.is_none() && !copy.exists(), "case {case}: {note:?}");
            continue;
        }
        let note = note.unwrap_or_default();
        let m2 = "f.md.frn-conflict-1 keeps the old file, because another program changed it during the save";
        assert!(note.starts_with(m2), "case {case}: {note}");
        let kept = if case == 'd' { copy.join("in.md") } else { copy };
        let want = ["other\n", "OLD\n", "old\n", "inside\n", "old\n"]["abcdm".find(case).unwrap()];
        assert_eq!(fs::read_to_string(&kept).unwrap(), want, "case {case}");
        assert!(case != 'm' || fs::metadata(&kept).unwrap().mode() & 0o7777 == mode, "the copy keeps the new mode");
    }
    let root = fixture("latef");
    let file = root.join("f.md");
    fs::write(&file, "old\n").unwrap();
    let size = usize::try_from(preview::MAX_BYTES).unwrap() + 1;
    let (path, force) = (file.clone(), app::seen(&file));
    let first = spawned(move || app::write_file(&path, &"a".repeat(size), Default::default(), Some(&force)));
    let (disk, ..) = within(&first).unwrap().unwrap();
    assert!(disk.1.is_some(), "the first save hashes its text");
    let time = fs::metadata(&file).unwrap().modified().unwrap();
    let note = note_of(save_held(&file, ".frn-swap", disk, None, || {
        fs::write(&file, "b".repeat(size)).unwrap();
        set_time(&file, time);
    }));
    assert!(note.as_ref().is_some_and(|n| n.contains("another program changed it")), "M2, not M8: {note:?}");
}

#[test]
fn a_file_whose_mtime_moved_at_the_last_moment_is_kept() {
    // C9 T5: a reset of the modified time with no write is a change, so the old file is kept.
    let root = fixture("latetime");
    let file = root.join("f.md");
    fs::write(&file, "old\n").unwrap();
    let seen = app::seen(&file);
    assert!(seen.1.1.is_some(), "frn hashed the text");
    let back = fs::metadata(&file).unwrap().modified().unwrap() - Duration::from_secs(10);
    let note = note_of(save_held(&file, ".frn-swap", seen.1, None, || {
        fs::File::options().write(true).open(&file).unwrap().set_modified(back).unwrap();
    }));
    assert!(note.as_ref().is_some_and(|n| n.contains("another program changed it")), "M2: {note:?}");
    assert_eq!(fs::read_to_string(root.join("f.md.frn-conflict-1")).unwrap(), "old\n");
    assert_eq!(fs::read_to_string(&file).unwrap(), "new\n");
}

#[test]
fn a_conflict_copy_never_replaces_another_and_stays_put_when_no_name_works() {
    // C9 T6: (a) an older copy keeps its name, and the new copy takes the next number. (b) A leaf of 250 bytes leaves no
    // room for a copy name, so the old file stays at the temporary name, and the note names it.
    let root = fixture("copyname");
    let file = root.join("f.md");
    fs::write(&file, "old\n").unwrap();
    fs::write(root.join("f.md.frn-conflict-1"), "older\n").unwrap();
    let note = note_of(save_held(&file, ".frn-swap", app::seen(&file).1, None, || fs::write(&file, "x\n").unwrap()));
    assert!(note.as_ref().is_some_and(|n| n.starts_with("f.md.frn-conflict-2 keeps the old file")), "{note:?}");
    assert_eq!(fs::read_to_string(root.join("f.md.frn-conflict-1")).unwrap(), "older\n");
    assert_eq!(fs::read_to_string(root.join("f.md.frn-conflict-2")).unwrap(), "x\n");
    let long = root.join(format!("{}.md", "n".repeat(247)));
    fs::write(&long, "old\n").unwrap();
    let got = save_held(&long, ".frn-swap", app::seen(&long).1, None, || fs::write(&long, "x\n").unwrap());
    let note = note_of(got).unwrap_or_default();
    let kept = temp_files(&root);
    assert_eq!(kept.len(), 1, "the old file stays at the temporary name: {note}");
    assert!(note.starts_with(&format!("{} keeps the old file", kept[0])), "{note}");
    assert_eq!(fs::read_to_string(root.join(&kept[0])).unwrap(), "x\n");
    assert_eq!(fs::read_to_string(&long).unwrap(), "new\n");
}

#[test]
fn a_file_deleted_at_the_last_moment_gives_a_new_prompt() {
    // C9 T7: the swap finds no file, so frn asks again with what it sees now. S on that prompt then saves.
    let root = fixture("lategone");
    let file = root.join("f.md");
    fs::write(&file, "old\n").unwrap();
    let prompt = match save_held(&file, ".frn-swap", app::seen(&file).1, None, || fs::remove_file(&file).unwrap()) {
        Ok(Err(prompt)) => prompt,
        other => panic!("a new prompt: {other:?}"),
    };
    assert!(prompt.1.0.is_none(), "the prompt sees no file");
    assert!(!file.exists() && temp_files(&root).is_empty());
    let path = file.clone();
    within(&spawned(move || app::write_file(&path, "new\n", Default::default(), Some(&prompt)))).unwrap().unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "new\n");
}

#[test]
fn a_file_made_at_the_last_moment_is_not_replaced() {
    // C9 T8: S for a missing file, and another program makes the file at the gate. The rename with no replace fails, so
    // frn asks again.
    let root = fixture("latemade");
    let file = root.join("n.md");
    let force = Some(app::seen(&file));
    let got = save_held(&file, ".frn-swap", Default::default(), force, || fs::write(&file, "other\n").unwrap());
    assert!(matches!(got, Ok(Err(_))), "{got:?}");
    assert_eq!(fs::read_to_string(&file).unwrap(), "other\n");
    assert!(temp_files(&root).is_empty());
}

#[test]
fn a_file_system_with_no_exchange_keeps_the_file_and_the_edits() {
    // C9 T9: with no exchange, frn does not replace the file, and the edit stays.
    let root = fixture("noswap");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "X");
    no_swap(&root.join("a.rs"));
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    let m5 = |m: &(String, Tone)| {
        m.0.starts_with("cannot save") && m.0.contains("cannot swap two files in one step") && m.1 == Tone::Bad
    };
    assert!(app.msg.as_ref().is_some_and(m5), "M5: {:?}", app.msg);
    assert_eq!(fs::read_to_string(root.join("a.rs")).unwrap(), "fn main() {}\n");
    assert_eq!(lines(&app), vec!["Xfn main() {}"]);
    assert!(app.doc.as_ref().unwrap().buf.dirty() && temp_files(&root).is_empty());
}

#[test]
fn an_in_place_save_asks_again_after_a_write_at_the_last_moment() {
    // C9 T10: a file with two names is written in place. A write through the other name at the gate moves the stamp of
    // the file, so frn asks again and writes nothing.
    use std::io::Write as _;
    let root = fixture("lateinplace");
    let (file, other) = (root.join("a.rs"), root.join("b.rs"));
    fs::hard_link(&file, &other).unwrap();
    let got = save_held(&file, ".frn-swap", app::seen(&file).1, None, || {
        fs::OpenOptions::new().append(true).open(&other).unwrap().write_all(b"more\n").unwrap();
    });
    assert!(matches!(got, Ok(Err(_))), "{got:?}");
    for p in [&file, &other] {
        assert_eq!(fs::read_to_string(p).unwrap(), "fn main() {}\nmore\n");
    }
    assert!(temp_files(&root).is_empty());
}

#[test]
fn a_save_with_a_conflict_copy_does_not_quit_and_keeps_its_note() {
    // C9 T11: S on the quit prompt saves, and another program writes at the gate, so the old file is kept. (a) frn does
    // not quit, and the note stays. (b) A save that waits is dropped, so the note stays and the later edit is unsaved.
    for wait in [false, true] {
        let root = fixture(&format!("quitnote{}", u8::from(wait)));
        let (file, gate) = (root.join("a.rs"), root.join(".frn-swap"));
        let mut app = App::new(root.clone());
        open_file(&mut app, "a.rs");
        type_text(&mut app, "x");
        hold(&gate);
        let _unhold = Unhold(gate.clone());
        ctrl(&mut app, 'q');
        assert_eq!(app.prompt, Some(Prompt::Unsaved(Then::Quit)));
        confirm_prompt(&mut app, KeyCode::Char('s'));
        if wait {
            type_text(&mut app, "y");
            ctrl(&mut app, 's');
        }
        wait_at(&gate);
        fs::write(&file, "other\n").unwrap();
        release(&gate);
        assert!(until(&mut app, |a| !a.busy()));
        let m2 =
            "a.rs.frn-conflict-1 keeps the old file, because another program changed it during the save. a.rs saved";
        assert_eq!(app.msg, Some((m2.to_string(), Tone::Bad)), "wait {wait}: the note, not M10");
        assert!(!app.quit && app.prompt.is_none(), "wait {wait}: no `then` ran: {:?}", app.prompt);
        if wait {
            assert!(!app.saving(), "the save that waited is dropped");
            assert_eq!(fs::read_to_string(&file).unwrap(), "xfn main() {}\n");
            assert!(app.doc.as_ref().unwrap().buf.dirty());
        }
    }
}

#[test]
fn a_file_that_frn_cannot_compare_is_kept() {
    // C9 T14: frn cannot hash a file that is not text, so after the swap it keeps the old file, also with no change
    //. (a) Other bytes of the same size and time. (b) No change. (c) No free copy name, so the note starts with the
    // temporary name.
    for case in ['a', 'b', 'c'] {
        let root = fixture(&format!("nohash{case}"));
        let file = root.join("f.bin");
        fs::write(&file, b"\x00\x01\x02\x03").unwrap();
        if case == 'c' {
            for n in 1..=9 {
                fs::write(root.join(format!("f.bin.frn-conflict-{n}")), "older\n").unwrap();
            }
        }
        let seen = app::seen(&file);
        assert!(seen.1.1.is_none(), "case {case}: no hash");
        let time = fs::metadata(&file).unwrap().modified().unwrap();
        let note = note_of(save_held(&file, ".frn-swap", seen.1, None, || {
            if case == 'a' {
                fs::write(&file, b"\x00\x01\x02\x04").unwrap();
                fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
            }
        }))
        .unwrap_or_default();
        let copy = match case {
            'c' => temp_files(&root).pop().unwrap_or_default(),
            _ => "f.bin.frn-conflict-1".to_string(),
        };
        let m8 = format!("{copy} keeps the old file, because frn did not verify it");
        assert!(!copy.is_empty() && note.starts_with(&m8), "case {case}: {note}");
        let want: &[u8] = if case == 'a' { b"\x00\x01\x02\x04" } else { b"\x00\x01\x02\x03" };
        assert_eq!(fs::read(root.join(&copy)).unwrap(), want, "case {case}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "new\n");
    }
}

#[test]
fn an_unstable_read_never_fits() {
    // C9 T15: a write between the read and the second look at the stamp makes the look unstable, and an unstable look
    // never fits, also when all that it compares is the same.
    use std::io::Write as _;
    let root = fixture("unstable");
    let file = root.join("f.bin");
    fs::write(&file, b"\x00\x01\x02\x03").unwrap();
    let first = app::look_at(&file);
    let gate = fs::canonicalize(&root).unwrap().join(".frn-look");
    hold(&gate);
    let _unhold = Unhold(gate.clone());
    let path = file.clone();
    let look = spawned(move || app::look_at(&path));
    wait_at(&gate);
    fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"\x04").unwrap();
    release(&gate);
    let second = within(&look);
    assert_eq!((first.0.0, first.0.2), (second.0.0, second.0.2), "the stamp before the read and the id");
    assert!(first.0.1.is_none() && second.0.1.is_none(), "no hash");
    assert!(first.1 && !second.1, "only the second look is unstable");
    assert!(!app::fits(&second.0, second.1, &first.0));
}

#[test]
fn a_save_through_a_link_that_moves_stays_unsaved() {
    // C9 T16: the link of the open file points to another file during the save. The text is in A/f.md, but the path
    // opens B/f.md, so the save is not saved, and the message names A/f.md. The first Ctrl-Q shows it again,
    // and the second asks about the edits. A file with two names is written in place, and gets the same check.
    for in_place in [false, true] {
        let root = fixture(&format!("movedlink{}", u8::from(in_place)));
        fs::create_dir_all(root.join("B")).unwrap();
        let (a, b, link) = (root.join("A/f.md"), root.join("B/f.md"), root.join("L"));
        fs::write(&a, "a\n").unwrap();
        fs::write(&b, "b\n").unwrap();
        if in_place {
            fs::hard_link(&a, root.join("A/g.md")).unwrap();
        }
        std::os::unix::fs::symlink(&a, &link).unwrap();
        let mut app = App::new_at(root.clone(), Some((link.clone(), None)));
        assert!(until(&mut app, |a| !a.busy()) && app.doc.is_some());
        let gate = fs::canonicalize(root.join("A")).unwrap().join(if in_place { ".frn-in-place" } else { ".frn-swap" });
        hold(&gate);
        let _unhold = Unhold(gate.clone());
        ctrl(&mut app, 's');
        wait_at(&gate);
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&b, &link).unwrap();
        release(&gate);
        assert!(until(&mut app, |a| !a.busy()));
        let held = fs::canonicalize(&a).unwrap().display().to_string();
        let m9 = |m: &(String, Tone)| m.0.starts_with(&format!("{held} holds the saved text")) && m.1 == Tone::Bad;
        assert!(app.msg.as_ref().is_some_and(m9), "in place {in_place}: M9: {:?}", app.msg);
        assert_eq!(fs::read_to_string(&b).unwrap(), "b\n", "in place {in_place}: B/f.md does not change");
        assert!(app.doc.as_ref().unwrap().buf.dirty(), "in place {in_place}: not saved, so the buffer is unsaved");
        assert!(temp_files(&root.join("A")).is_empty(), "in place {in_place}: no temporary file");
        ctrl(&mut app, 'q');
        let m10 = |m: &(String, Tone)| m.0.starts_with(&held) && m.0.ends_with("Ctrl-Q again continues the quit");
        assert!(!app.quit && app.msg.as_ref().is_some_and(m10), "in place {in_place}: M10: {:?}", app.msg);
        ctrl(&mut app, 'q');
        assert_eq!((app.quit, app.prompt.clone()), (false, Some(Prompt::Unsaved(Then::Quit))));
    }
}

#[test]
fn an_old_file_that_another_program_removes_after_the_swap_is_not_named() {
    // Another program removes the old entry after the exchange. The note does not name a copy that
    // is not there, and it is not a recovery note.
    let root = fixture("goneold");
    let file = root.join("f.md");
    fs::write(&file, "old\n").unwrap();
    let got = save_held(&file, ".frn-after", app::seen(&file).1, None, || {
        let old = temp_files(&root);
        assert_eq!(old.len(), 1, "the old entry waits at the temporary name");
        fs::remove_file(root.join(&old[0])).unwrap();
    });
    let got = got.map_err(|e| e.to_string());
    let want = "f.md saved, but another program removed the old file during the save".to_string();
    assert!(matches!(&got, Ok(Ok((_, Some((note, false)), ..))) if *note == want), "{got:?}");
    assert_eq!(fs::read_to_string(&file).unwrap(), "new\n");
    assert!(temp_files(&root).is_empty() && !root.join("f.md.frn-conflict-1").exists());
}

#[test]
fn a_later_save_keeps_the_quit_of_an_overwrite_prompt() {
    // S on an overwrite prompt that continues a quit conflicts, and a Ctrl-S waits behind it. (a)
    // The file changes after the first conflict, so the Ctrl-S conflicts too, and its prompt continues the quit with what
    // it saw. (b) The file does not change, so the Ctrl-S saves, ends the prompt and continues
    // the quit. The file has two names, so the Ctrl-S writes in place, and a change at the gate is a conflict.
    use std::io::Write as _;
    for change in [true, false] {
        let root = fixture(&format!("laterquit{}", u8::from(change)));
        let file = root.join("a.rs");
        fs::hard_link(&file, root.join("b.rs")).unwrap();
        let mut app = App::new(root.clone());
        open_file(&mut app, "a.rs");
        type_text(&mut app, "x");
        // The keys of the gates of the save: a regular file keeps the spelling of the document path.
        let (start, gate) = (file.with_file_name(".frn-temp"), file.with_file_name(".frn-swap"));
        hold(&start);
        let _unstart = Unhold(start.clone());
        hold(&gate);
        let _unhold = Unhold(gate.clone());
        // The prompt saw no file, so S finds a file that it did not see, and asks again before the swap gate. It waits
        // at the start gate until the Ctrl-S waits behind it, so its prompt cannot come before the Ctrl-S.
        app.prompt = Some(Prompt::Overwrite(Then::Quit, named_at(&file), Default::default()));
        confirm_prompt(&mut app, KeyCode::Char('s'));
        wait_at(&start);
        type_text(&mut app, "y");
        ctrl(&mut app, 's');
        assert!(app.prompt.is_none(), "the Ctrl-S waits behind the first save: {:?}", app.prompt);
        release(&start);
        assert!(until(&mut app, |a| a.prompt.is_some()), "the first conflict");
        let first = app::seen(&file).1;
        let asks =
            |p: &Option<Prompt>, want: &app::Disk| matches!(p, Some(Prompt::Overwrite(Then::Quit, _, s)) if s == want);
        assert!(asks(&app.prompt, &first), "the first prompt: {:?}", app.prompt);
        wait_at(&gate);
        if change {
            fs::OpenOptions::new().append(true).open(root.join("b.rs")).unwrap().write_all(b"more\n").unwrap();
        }
        release(&gate);
        assert!(until(&mut app, |a| !a.busy()));
        if change {
            let now = app::seen(&file).1;
            assert!(now != first && !app.quit, "(a) the file changed, and frn does not quit");
            assert!(asks(&app.prompt, &now), "(a) the quit and what the second save saw: {:?}", app.prompt);
            assert_eq!(fs::read_to_string(&file).unwrap(), "fn main() {}\nmore\n");
        } else {
            assert!(app.quit && app.prompt.is_none(), "(b) the quit goes on: {:?} {:?}", app.prompt, app.msg);
            assert_eq!(fs::read_to_string(&file).unwrap(), "xyfn main() {}\n");
        }
    }
}

#[test]
fn a_check_from_before_a_save_does_not_reload_after_it() {
    // C9 T17: a check of the open file reads it before a save, and its result comes after the save. The check counts an
    // older save, so it does not put the old disk text in the buffer.
    let root = fixture("latecheck");
    let file = root.join("a.rs");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    fs::write(&file, "changed\n").unwrap();
    hold(&file);
    let _unhold = Unhold(file.clone());
    app.tick_async();
    release_and_wait(&file);
    ctrl(&mut app, 's');
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "{:?}", app.prompt);
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert!(until(&mut app, |a| !a.busy()));
    app.poll(&|| false);
    assert_eq!(lines(&app), vec!["fn main() {}"]);
    let doc = app.doc.as_ref().unwrap();
    assert!(!doc.buf.dirty() && !doc.changed, "the buffer is clean and not changed on the disk");
    assert_eq!(fs::read_to_string(&file).unwrap(), "fn main() {}\n");
}

#[test]
fn a_recovery_note_stays_through_one_quit() {
    // C9 T18: (a) after a save that kept the old file, the first Ctrl-Q shows the note again, and the second quits.
    // (b) D on the quit prompt during that save shows the note again and does not quit.
    for discard in [false, true] {
        let root = fixture(&format!("onequit{}", u8::from(discard)));
        let (file, gate) = (root.join("a.rs"), root.join(".frn-swap"));
        let mut app = App::new(root.clone());
        open_file(&mut app, "a.rs");
        type_text(&mut app, "x");
        hold(&gate);
        let _unhold = Unhold(gate.clone());
        ctrl(&mut app, 's');
        if discard {
            type_text(&mut app, "y");
            ctrl(&mut app, 'q');
            assert_eq!(app.prompt, Some(Prompt::Unsaved(Then::Quit)));
        }
        wait_at(&gate);
        fs::write(&file, "other\n").unwrap();
        release(&gate);
        assert!(until(&mut app, |a| !a.busy()));
        if discard {
            confirm_prompt(&mut app, KeyCode::Char('d'));
        } else {
            ctrl(&mut app, 'q');
        }
        let m10 = |m: &(String, Tone)| {
            m.0.starts_with("a.rs.frn-conflict-1 keeps the old file")
                && m.0.ends_with("Ctrl-Q again continues the quit")
        };
        assert!(!app.quit && app.msg.as_ref().is_some_and(m10), "discard {discard}: {:?}", app.msg);
        if !discard {
            ctrl(&mut app, 'q');
            assert!(app.quit, "the second Ctrl-Q quits");
        }
    }
}

#[test]
fn a_folder_sync_runs_and_its_failure_follows_the_copy_note() {
    // C9 T19: (a) a folder sync that fails gives a note after the save, so the save makes the sync. (b) A folder
    // that frn cannot open for the sync gives M4 after the note of the copy.
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    let root = fixture("dirsync");
    let file = root.join("f.md");
    fs::write(&file, "old\n").unwrap();
    bad_sync(&root);
    let (path, disk) = (file.clone(), app::seen(&file).1);
    let note = note_of(within(&spawned(move || app::write_file(&path, "new\n", disk, None)))).unwrap_or_default();
    let ebadf = std::io::Error::from_raw_os_error(libc::EBADF);
    assert_eq!(note, format!("f.md saved, but the folder sync failed: {ebadf}"));
    assert_eq!(fs::read_to_string(&file).unwrap(), "new\n");
    let root = fixture("dirsyncmode");
    let file = root.join("f.md");
    fs::write(&file, "old\n").unwrap();
    let seen = app::seen(&file);
    fs::set_permissions(&root, fs::Permissions::from_mode(0o300)).unwrap();
    let got = save_held(&file, ".frn-swap", seen.1, None, || {
        fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"more\n").unwrap();
    });
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    let note = note_of(got).unwrap_or_default();
    let eacces = std::io::Error::from_raw_os_error(libc::EACCES);
    assert!(note.starts_with("f.md.frn-conflict-1 keeps the old file, because another program changed it"), "{note}");
    assert!(note.ends_with(&format!(". The folder sync failed: {eacces}")), "{note}");
}

#[test]
fn a_save_takes_the_mode_from_the_file_that_it_pinned() {
    // C9 T20: the folder moves at the gate before the temporary file, and a new folder with a writable file comes in its
    // place. The save takes the mode from the read-only file in the folder that it pinned, so it refuses.
    use std::os::unix::fs::PermissionsExt;
    let root = fixture("pinmode");
    let (dir, file) = (root.join("P"), root.join("P/f.md"));
    fs::create_dir(&dir).unwrap();
    fs::write(&file, "old\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
    let seen = app::seen(&file);
    let got = save_held(&file, ".frn-temp", Default::default(), Some(seen), || {
        fs::rename(&dir, root.join("P-pin")).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(&file, "other\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    });
    assert_eq!(got.map(|_| ()).map_err(|e| e.to_string()), Err("the file is read-only".to_string()));
    assert_eq!(fs::read_to_string(root.join("P-pin/f.md")).unwrap(), "old\n");
    assert_eq!(fs::read_to_string(&file).unwrap(), "other\n");
    assert!(temp_files(&root.join("P-pin")).is_empty() && temp_files(&dir).is_empty());
}

#[test]
fn a_clean_save_that_fails_in_place_clears_the_quit_warning() {
    // C9 T21: Ctrl-Q during a save of a clean file gives the save-running warning. The save then fails (E7), so the
    // buffer is unsaved, and the next Ctrl-Q asks about it and does not quit.
    let root = fixture("cleanfail");
    let file = root.join("a.rs");
    fs::hard_link(&file, root.join("b.rs")).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    let gate = root.join(".frn-in-place");
    hold(&gate);
    let _unhold = Unhold(gate.clone());
    ctrl(&mut app, 's');
    wait_at(&gate);
    ctrl(&mut app, 'q');
    assert!(!app.quit && app.msg.as_ref().is_some_and(|m| m.0.starts_with("a save runs")), "{:?}", app.msg);
    fs::rename(&file, root.join("moved.rs")).unwrap();
    fs::write(&file, "other\n").unwrap();
    release(&gate);
    assert!(until(&mut app, |a| !a.busy()));
    let kept = temp_files(&root);
    assert_eq!(kept.len(), 1, "E7: the text stays in the temporary file");
    let e7 = |m: &(String, Tone)| m.0.starts_with("cannot save") && m.0.contains(&kept[0]);
    assert!(app.msg.as_ref().is_some_and(e7), "{:?}", app.msg);
    assert!(app.doc.as_ref().unwrap().buf.dirty());
    ctrl(&mut app, 'q');
    assert_eq!((app.quit, app.prompt.clone()), (false, Some(Prompt::Unsaved(Then::Quit))));
}
