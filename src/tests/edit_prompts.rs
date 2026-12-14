use super::*;

#[test]
fn every_line_keeps_its_own_ending_and_enter_takes_the_ending_of_its_line() {
    for s in ["a\r\nb\n", "a\nb\r\n", "a\r", "a\r\nb\nc\r", "x\ny", "ab\r\ncd\r\n", "", "\n", "a\r\r\n", "\r\n\n"] {
        assert_eq!(Buffer::new(s).text(), s, "{s:?}");
    }
    let mut b = Buffer::new("one\r\ntwo\nthree");
    b.cur = Pos::new(0, 1);
    b.insert("\n", Kind::Other);
    b.cur = Pos::new(2, 3);
    b.insert("\n", Kind::Other);
    assert_eq!(b.text(), "o\r\nne\r\ntwo\n\nthree");
    b.anchor = Some(Pos::new(0, 0));
    b.cur = b.end();
    b.delete(true);
    b.undo();
    b.undo();
    b.undo();
    assert_eq!(b.text(), "one\r\ntwo\nthree", "undo puts back each ending");
    assert_eq!(b.slice(Pos::new(0, 0), Pos::new(1, 1)), "one\nt", "a copy has plain newlines");
}

#[test]
fn a_save_sees_a_write_that_keeps_the_size_and_the_time() {
    let root = fixture("samestamp");
    let path = root.join("a.rs");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "z");
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, "fn ma1n() {}\n").unwrap();
    fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
    ctrl(&mut app, 's');
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(Then::Stay, ..))));
    assert_eq!(fs::read_to_string(&path).unwrap(), "fn ma1n() {}\n");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_save_keeps_hard_links_the_mode_and_long_names_save() {
    use std::os::unix::fs::PermissionsExt;
    let root = fixture("keepmeta");
    let (linked, other, plain) = (root.join("linked.txt"), root.join("other.txt"), root.join("plain.txt"));
    fs::write(&linked, "old\n").unwrap();
    fs::write(&plain, "old\n").unwrap();
    fs::hard_link(&linked, &other).unwrap();
    for p in [&linked, &plain] {
        fs::set_permissions(p, fs::Permissions::from_mode(0o640)).unwrap();
    }
    for p in [&linked, &plain] {
        app::write_file(p, "new\n", Default::default(), Some(&app::seen(p))).unwrap().unwrap();
        assert_eq!(fs::read_to_string(p).unwrap(), "new\n");
    }
    assert_eq!(fs::read_to_string(&other).unwrap(), "new\n", "the other hard link has the new text");
    for p in [&linked, &plain] {
        assert_eq!(fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o640);
    }
    let long = root.join(format!("{}.txt", "n".repeat(246)));
    fs::write(&long, "x").unwrap();
    app::write_file(&long, "y", Default::default(), Some(&app::seen(&long))).unwrap().unwrap();
    assert_eq!(fs::read_to_string(&long).unwrap(), "y");
    assert!(!fs::read_dir(&root).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().ends_with('~')));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_file_with_a_late_nul_does_not_open_and_the_preview_keeps_a_whole_last_line() {
    let root = fixture("late");
    let mut bytes = vec![b'a'; 9000];
    bytes.extend_from_slice(b"\0b\n");
    fs::write(root.join("late.bin"), &bytes).unwrap();
    assert!(preview::read(&root.join("late.bin"), preview::MAX_BYTES).unwrap_err().starts_with("binary file"));
    let mut text = "aaaaaaaaaaaaaaa\n".repeat(4096);
    text.push_str("tail\n");
    fs::write(root.join("edge.txt"), &text).unwrap();
    let Content::Text { lines, partial, .. } = preview::load(&root.join("edge.txt"), PREVIEW_BYTES) else { panic!() };
    assert_eq!((lines.len(), partial), (4096, true), "byte 65,536 is a newline, so the last line is whole");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_preview_reads_a_changed_file_again() {
    let root = fixture("fresh");
    let mut app = App::new(root.clone());
    app.tree.sel = 3;
    press(&mut app, KeyCode::Up);
    assert_eq!(shown(&app), "a.rs");
    fs::write(root.join("a.rs"), "fn two() {}\nfn three() {}\n").unwrap();
    app.tick();
    let Some(Content::Text { lines, .. }) = app.view.as_ref().map(|v| &v.content) else { panic!() };
    assert_eq!(lines, &["fn two() {}", "fn three() {}"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_deleted_or_unreadable_open_file_warns_once_and_a_reload_refreshes_find() {
    let root = fixture("gone");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "x");
    fs::remove_file(root.join("a.rs")).unwrap();
    app.tick();
    assert_eq!(app.msg, Some(("a.rs is not on the disk now".into(), Tone::Bad)));
    app.msg = None;
    app.tick();
    assert!(app.msg.is_none(), "once");
    ctrl(&mut app, 's');
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(Then::Stay, ..))));
    press(&mut app, KeyCode::Esc);
    // A clean file that turns binary warns once and keeps its text.
    ctrl(&mut app, 'z');
    app.focus = Focus::Tree;
    open_file(&mut app, "z.toml");
    fs::write(root.join("z.toml"), b"x\0y").unwrap();
    app.tick();
    assert_eq!(app.msg, Some(("cannot reload z.toml: binary file, 3 B".into(), Tone::Bad)));
    app.msg = None;
    app.tick();
    assert_eq!((app.msg.is_none(), lines(&app)), (true, vec!["x = 1"]));
    // An open Find takes the matches of the new text.
    fs::write(root.join("z.toml"), "alpha one\nalpha two\n").unwrap();
    app.tick();
    ctrl(&mut app, 'f');
    type_text(&mut app, "alpha");
    fs::write(root.join("z.toml"), "zzz\nbeta gamma alpha\n").unwrap();
    app.tick();
    press(&mut app, KeyCode::Down);
    let b = &app.doc.as_ref().unwrap().buf;
    assert_eq!(b.selection().map(|(a, z)| b.slice(a, z)).as_deref(), Some("alpha"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_click_with_the_layout_of_the_last_draw_cannot_panic() {
    let root = fixture("oldlayout");
    fs::write(root.join("a.rs"), "hello world\n").unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    draw_at(&mut app, 60, 10);
    ctrl(&mut app, 'a');
    press(&mut app, KeyCode::Delete);
    let (x, y) = (app.layout.x + 8, app.layout.y);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
    assert_eq!(app.doc.as_ref().unwrap().buf.cur, Pos::new(0, 0));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_linux_trash_takes_a_name_of_255_bytes() {
    let root = fixture("trashlong");
    let name = "t".repeat(255);
    fs::write(root.join(&name), "x").unwrap();
    crate::trash::put_in(&root.join(&name), &root.join("Trash")).unwrap();
    assert!(!root.join(&name).exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn undo_after_enter_behind_a_lone_cr_keeps_the_cr_and_the_cursor_stays_in_the_line() {
    let mut b = Buffer::new("a\r");
    b.cur = b.end();
    b.insert("\n", Kind::Other);
    b.undo();
    assert_eq!(b.text(), "a\r");
    b.vertical(1, 80, false);
    // A literal CR before an LF ending comes back from undo as a CRLF ending: the bytes and the cursor stay valid.
    b.cur = b.end();
    b.insert("\nb", Kind::Other);
    b.anchor = Some(Pos::new(0, 0));
    b.cur = b.end();
    b.delete(true);
    b.undo();
    assert_eq!(b.text(), "a\r\nb");
    b.vertical(-1, 80, false);
    b.vertical(1, 80, false);
}

#[test]
fn a_deleted_open_file_saves_again_after_the_overwrite_prompt() {
    let root = fixture("resave");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "x");
    fs::remove_file(root.join("a.rs")).unwrap();
    ctrl(&mut app, 's');
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(Then::Stay, ..))));
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert_eq!(fs::read_to_string(root.join("a.rs")).unwrap(), "xfn main() {}\n");
    assert!(!fs::read_dir(&root).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().ends_with('~')));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_change_on_disk_during_edits_reloads_when_the_edits_are_undone() {
    let root = fixture("pending");
    let mut app = App::new(root.clone());
    open_file(&mut app, "z.toml");
    type_text(&mut app, "y");
    fs::write(root.join("z.toml"), "x = 2\n").unwrap();
    app.tick();
    assert!(app.doc.as_ref().unwrap().changed);
    ctrl(&mut app, 'z');
    app.tick();
    assert_eq!(lines(&app), vec!["x = 2"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_save_over_a_fifo_does_not_block_a_setgid_mode_stays_and_a_chmod_warns() {
    use std::os::unix::fs::PermissionsExt;
    let root = fixture("linuxsave");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "x");
    fs::remove_file(root.join("a.rs")).unwrap();
    assert!(cmd_status(std::process::Command::new("mkfifo").arg(root.join("a.rs"))).unwrap().success());
    ctrl(&mut app, 's');
    assert!(
        matches!(app.prompt, Some(Prompt::Overwrite(Then::Stay, ..))),
        "the save asks and does not wait for a writer: {:?} {:?}",
        app.prompt,
        app.msg
    );
    // S on the prompt finds the FIFO again and does not save over it.
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert!(until(&mut app, |a| !a.busy()));
    let m7 = |m: &(String, Tone)| m.0.contains("a.rs is not a regular file now") && m.1 == Tone::Bad;
    assert!(app.msg.as_ref().is_some_and(m7), "M7: {:?}", app.msg);
    let fifo = fs::symlink_metadata(root.join("a.rs")).unwrap().file_type();
    assert!(std::os::unix::fs::FileTypeExt::is_fifo(&fifo), "the FIFO stays");
    assert!(app.doc.as_ref().unwrap().buf.dirty(), "the edit stays unsaved");
    let gid = root.join("g.sh");
    fs::write(&gid, "old\n").unwrap();
    fs::set_permissions(&gid, fs::Permissions::from_mode(0o2755)).unwrap();
    app::write_file(&gid, "new\n", Default::default(), Some(&app::seen(&gid))).unwrap().unwrap();
    assert_eq!(fs::metadata(&gid).unwrap().permissions().mode() & 0o7777, 0o0755, "atomic save strips setgid");
    let mut app = App::new(root.clone());
    open_file(&mut app, "z.toml");
    fs::set_permissions(root.join("z.toml"), fs::Permissions::from_mode(0o000)).unwrap();
    app.tick();
    let msg = app.msg.clone().map(|(m, _)| m).unwrap_or_default();
    assert!(msg.starts_with("cannot reload z.toml"), "{msg}");
    fs::set_permissions(root.join("z.toml"), fs::Permissions::from_mode(0o644)).unwrap();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_keys_work_with_caps_lock_on() {
    // Uppercase Ctrl letters (Caps Lock or CSI u) dispatch identically to lowercase Ctrl keys.
    let root = fixture("caps");
    let mut app = App::new(root.clone());
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "x");
    ctrl(&mut app, 'S');
    assert_eq!(fs::read_to_string(root.join("a.rs")).unwrap(), "xfn main() {}\n", "Ctrl-S saves");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    ctrl(&mut app, 'C');
    assert!(app.clip.ends_with("a.rs"), "Ctrl-C copies the path: {}", app.clip);
    ctrl(&mut app, 'L');
    assert!(app.bar.is_some(), "Ctrl-L opens the path bar");
    press(&mut app, KeyCode::Esc);
    ctrl(&mut app, 'Q');
    assert!(app.quit, "Ctrl-Q quits frn");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_o_on_the_open_file_does_nothing_and_says_so() {
    let root = fixture("backsame");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "x");
    ctrl(&mut app, 'o');
    assert_eq!(app.prompt, None, "no unsaved prompt for the file that is open (B57)");
    assert_eq!(lines(&app), ["xfn main() {}"]);
    assert!(matches!(&app.msg, Some((m, Tone::Bad)) if m.contains("no other file")), "{:?}", app.msg);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_n_in_subfolder_edits_the_new_file() {
    let root = std::fs::canonicalize(fixture("newcase")).unwrap();
    let mut app = App::new(root.clone());
    app.tree.sel = 2;
    ctrl(&mut app, 'n');
    type_text(&mut app, "A/new.md");
    press(&mut app, KeyCode::Enter);
    let made = root.join("A").join("new.md");
    assert!(made.is_file());
    assert_eq!((app.focus, app.doc.as_ref().map(|d| d.path.clone())), (Focus::Edit, Some(made)));
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("new.md"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn f2_then_enter_with_no_change_keeps_the_name() {
    let root = fixture("samename");
    fs::write(root.join(" lead.txt"), "x\n").unwrap();
    let mut app = App::new(root.clone());
    app.tree.sel = app.tree.rows.iter().position(|r| r.name == " lead.txt").unwrap();
    press(&mut app, KeyCode::F(2));
    press(&mut app, KeyCode::Enter);
    assert!(app.naming.is_none() && app.msg.is_none(), "{:?}", app.msg);
    assert!(root.join(" lead.txt").is_file() && !root.join("lead.txt").exists(), "B39");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn f2_never_replaces_a_dangling_link() {
    let root = fixture("dangling");
    let link = |name: &str| std::os::unix::fs::symlink(root.join("gone"), root.join(name));
    link("one").unwrap();
    link("two").unwrap();
    let mut app = App::new(root.clone());
    app.tree.sel = app.tree.rows.iter().position(|r| r.name == "one").unwrap();
    press(&mut app, KeyCode::F(2));
    (0..3).for_each(|_| press(&mut app, KeyCode::Backspace));
    type_text(&mut app, "two");
    press(&mut app, KeyCode::Enter);
    assert!(app.naming.is_some() && matches!(app.msg, Some((_, Tone::Bad))), "B2: {:?}", app.msg);
    assert!(root.join("one").symlink_metadata().is_ok() && root.join("two").symlink_metadata().is_ok());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_prompt_shows_its_keys_first_in_a_narrow_window() {
    let root = fixture("narrowask");
    let long = "a-file-with-a-very-long-name-for-the-prompt.rs";
    fs::write(root.join(long), "x\n").unwrap();
    let mut app = App::new(root.clone());
    pick(&mut app, long);
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "y");
    ctrl(&mut app, 'q');
    let bottom = screen_row(&draw_at(&mut app, 60, 10), 9);
    assert!(bottom.trim_end().ends_with("S save, D discard, Esc cancel") && bottom.contains('…'), "B30: {bottom}");
    let bottom = screen_row(&draw_at(&mut app, 40, 10), 9);
    assert!(bottom.trim_end().ends_with("S save, D discard, Esc cancel"), "40 columns: {bottom}");
    press(&mut app, KeyCode::Esc);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Delete);
    let bottom = screen_row(&draw_at(&mut app, 80, 24), 23);
    assert!(bottom.contains("delete a.rs?") && bottom.trim_end().ends_with("Esc cancels"), "B30: {bottom}");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "git")]
#[test]
fn a_long_name_is_cut_so_the_git_letter_shows() {
    let root = fixture("longmark");
    let long = "a-name-of-twenty-eight-chars";
    fs::write(root.join(long), "x\n").unwrap();
    let mut app = App::new(root.clone());
    app.git.marks.insert(root.join(long), Mark::Changed);
    let terminal = draw_at(&mut app, 80, 8);
    let y = 1 + app.tree.rows.iter().position(|r| r.name == long).unwrap() as u16;
    let row = screen_row(&terminal, y);
    assert_eq!(terminal.backend().buffer()[(29, y)].symbol(), "M", "B43: {row}");
    assert!(row.contains("a-name-of-twenty-eig") && row.contains('…'), "{row}");
    app.git.marks.insert(root.join(long), Mark::Staged);
    let cell = draw_at(&mut app, 80, 8).backend().buffer()[(29, y)].clone();
    assert_eq!((cell.symbol(), cell.fg), ("S", PURPLE), "a staged file");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_help_is_readable_in_a_pane_of_29_columns() {
    let root = fixture("helpthin");
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::F(1));
    // A window of 50 columns leaves 19 for the help, less than the longest key.
    for w in [60, 50] {
        let terminal = draw_at(&mut app, w, 400);
        let (b, x0) = (terminal.backend().buffer(), app.tree_w() + 1);
        let text: String = (1..399).map(|y| (x0..w).map(|x| b[(x, y)].symbol()).collect::<String>() + " ").collect();
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        for want in ["or a folder if the name ends in /", "unsaved edits: save, discard, cancel", "Ctrl-Home, Ctrl-End"]
        {
            assert!(text.contains(want), "B47: {want} in {text}");
        }
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_long_field_shows_the_same_end_as_a_cut_of_one_character_at_a_time() {
    // the field finds the part that shows in one pass from the end.
    let old = |s: &str, room: usize| {
        let mut head = s.to_string();
        while crate::width_table::str_width(head.as_str()) > room && !head.is_empty() {
            head.remove(0);
        }
        head
    };
    let long = "x".repeat(2_000) + "end";
    let mut texts: Vec<String> =
        [long.as_str(), "", "abc", "漢字a漢b", "a漢漢漢漢c", "漢漢漢"].map(String::from).into();
    // A flag, an Arabic ligature, a joined emoji, an emoji with its selector, and a combining mark.
    let parts =
        ["🇬🇧", "\u{1F1EC}", "لا", "ل", "ا", "👨\u{200D}👩", "\u{200D}", "❤\u{FE0F}", "\u{FE0F}", "e\u{301}", "a", "漢"];
    texts.extend(parts.map(String::from));
    let mut x = 11u64;
    for _ in 0..400 {
        let mut next = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) % n
        };
        texts.push((0..next(9)).map(|_| parts[next(parts.len() as u64) as usize]).collect());
    }
    for s in &texts {
        for room in 0..12 {
            assert_eq!(&s[text::tail(s, room)..], old(s, room), "{s:?} in {room}");
        }
    }
}

#[test]
fn a_folder_that_closes_and_opens_during_its_check_is_read_again() {
    // a check with no change lays out nothing, but a shown folder with no listing is read.
    let root = fixture("reopen");
    let a = root.join("A");
    let mut tree = Tree::new(root.clone());
    let at = |tree: &Tree| tree.rows.iter().position(|r| r.path() == a).unwrap();
    tree.open(at(&tree));
    assert!(!tree.loading(&a));
    hold(&a);
    tree.refresh();
    tree.close(at(&tree));
    tree.open(at(&tree));
    assert!(tree.loading(&a), "the check of A still runs");
    release(&a);
    let end = Instant::now() + Duration::from_secs(5);
    while tree.loading(&a) && Instant::now() < end {
        tree.poll();
        tree.refresh();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!tree.loading(&a), "A shows its files again");
    assert!(tree.rows.iter().any(|r| r.name == "inner.md"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_wanted_file_that_is_not_there_ends_at_the_next_check() {
    // a check with no change still ends a want, so a file made later does not take the
    // selection.
    let root = fixture("wantgone");
    fs::write(root.join("a.txt"), "a").unwrap();
    fs::write(root.join("b.txt"), "b").unwrap();
    let mut tree = Tree::new(root.clone());
    tree.reveal(&root.join("gone.txt"));
    tree.sel = tree.rows.iter().position(|r| r.name == "b.txt").unwrap();
    assert!(!tree.refresh(), "no change");
    fs::write(root.join("gone.txt"), "back").unwrap();
    assert!(tree.refresh(), "the new file shows");
    assert_eq!(tree.rows[tree.sel].name, "b.txt", "the selection stays");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_edit_inside_one_line_gives_the_same_text_and_undo_and_new_rows_for_that_line() {
    // the edit in place gives what the edit of whole lines gave.
    let mut b = Buffer::new("h\u{e9}llo w\u{f6}rld\r\nsecond line here\r\n");
    let first = b.wraps.get(&b.lines, 0, 5);
    assert_eq!(b.wraps.get(&b.lines, 1, 5).chars + 1, 17);
    b.replace(Pos::new(1, 2), Pos::new(1, 4), "XYZ\r", Kind::Other);
    assert_eq!(b.lines, ["h\u{e9}llo w\u{f6}rld", "seXYZ\rnd line here"], "a \\r with no \\n stays in the line");
    assert_eq!(b.crlf, [true, true]);
    assert_eq!(b.wraps.get(&b.lines, 1, 5).chars + 1, 19, "the edited line wraps again");
    assert!(std::sync::Arc::ptr_eq(&b.wraps.get(&b.lines, 0, 5), &first), "the other line keeps its rows");
    b.replace(Pos::new(0, 1), Pos::new(0, 7), "", Kind::Delete);
    assert_eq!(b.lines[0], "h\u{f6}rld");
    b.undo();
    b.undo();
    assert_eq!(b.lines, ["h\u{e9}llo w\u{f6}rld", "second line here"]);
    assert_eq!(b.wraps.get(&b.lines, 1, 5).chars + 1, 17);
    b.redo();
    assert_eq!(b.lines[1], "seXYZ\rnd line here");
}

#[cfg(feature = "extras")]
#[test]
fn markdown_code_spans_match_a_search_for_each_run() {
    // the runs are found once, and the code spans are the same as a search for each run.
    let old = |c: &[char]| {
        let mut t = vec![Token::Plain; c.len()];
        let mut i = 0;
        while i < c.len() {
            if c[i] != '`' {
                i += 1;
                continue;
            }
            let n = c[i..].iter().take_while(|&&ch| ch == '`').count();
            let mut j = i + n;
            let close = loop {
                match c[j..].iter().position(|&ch| ch == '`').map(|p| j + p) {
                    None => break None,
                    Some(k) => {
                        let m = c[k..].iter().take_while(|&&ch| ch == '`').count();
                        if m == n {
                            break Some(k + m);
                        }
                        j = k + m;
                    }
                }
            };
            if let Some(end) = close {
                t[i..end].fill(Token::Code);
            }
            i = close.unwrap_or(i + n);
        }
        t
    };
    let mut x = 7u64;
    for _ in 0..3000 {
        let mut next = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) % n
        };
        let len = next(24);
        let mut text = String::new();
        for _ in 0..len {
            match next(12) {
                0 => text.push_str(&"`".repeat(62 + next(4) as usize)),
                k => text.push(['`', '`', '`', '`', 'a', 'a', ' ', ' ', '`', 'a', ' '][k as usize - 1]),
            }
        }
        let text = format!("p {text}");
        let c: Vec<char> = text.chars().collect();
        assert_eq!(syntax::line(Lang::Markdown, &text, State::Normal).0, old(&c), "{text:?}");
    }
}

#[test]
fn a_field_of_wide_characters_keeps_its_cursor_on_screen() {
    let root = fixture("widefield");
    let mut app = App::new(root.clone());
    bar_type(&mut app, &"漢".repeat(30));
    let terminal = draw_at(&mut app, 60, 8);
    let b = terminal.backend().buffer();
    assert!((0..60).any(|x| b[(x, 0)].modifier.contains(Modifier::REVERSED)), "B26: {}", screen_row(&terminal, 0));
    // The find field in the status row of a narrow pane.
    press(&mut app, KeyCode::Esc);
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Enter);
    ctrl(&mut app, 'f');
    type_text(&mut app, &"漢".repeat(30));
    let terminal = draw_at(&mut app, 60, 8);
    let b = terminal.backend().buffer();
    assert!((31..60).any(|x| b[(x, 7)].modifier.contains(Modifier::REVERSED)), "find: {}", screen_row(&terminal, 7));
    let _ = fs::remove_dir_all(&root);
}

/// B22: the draw, Page Down and typing times of a 1 MB line. Run with --release -- --ignored --nocapture.
#[test]
#[ignore]
fn timing_of_a_one_mb_line() {
    for name in ["long.txt", "long.json"] {
        let root = fixture(&format!("timing-{name}"));
        let line =
            if name.ends_with(".json") { "{\"key\": \"value\"}, ".repeat(55_000) } else { "word ".repeat(210_000) };
        fs::write(root.join(name), &line).unwrap();
        let mut app = App::new(root.clone());
        open_file(&mut app, name);
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        let time = |what: &str, app: &mut App, terminal: &mut Terminal<TestBackend>, f: &dyn Fn(&mut App)| {
            let t = std::time::Instant::now();
            f(app);
            terminal.draw(|frame| ui::draw(frame, app)).unwrap();
            eprintln!("{name} {what}: {:?}", t.elapsed());
        };
        time("first draw", &mut app, &mut terminal, &|_| {});
        time("draw", &mut app, &mut terminal, &|_| {});
        time("Page Down", &mut app, &mut terminal, &|a| press(a, KeyCode::PageDown));
        time("Ctrl-End", &mut app, &mut terminal, &|a| a.key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL)));
        time("type at the end", &mut app, &mut terminal, &|a| press(a, KeyCode::Char('x')));
        time("Page Up", &mut app, &mut terminal, &|a| press(a, KeyCode::PageUp));
        time("Ctrl-F word", &mut app, &mut terminal, &|a| {
            ctrl(a, 'f');
            type_text(a, "e");
        });
        let _ = fs::remove_dir_all(&root);
    }
}

/// The median of 5 runs of `f`.
fn median(mut f: impl FnMut() -> Duration) -> Duration {
    let mut runs: Vec<Duration> = (0..5).map(|_| f()).collect();
    runs.sort();
    runs[2]
}

/// the time of each case. Run with --release -- --ignored --nocapture --test-threads=1.
#[cfg(feature = "git")]
#[test]
#[ignore]
fn timing_of_the_speed_cases() {
    let draw = |app: &mut App, t: &mut Terminal<TestBackend>| t.draw(|frame| ui::draw(frame, app)).map(|_| ()).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    // B1 and X26: the one-second check of 300 open folders that did not change.
    let root = fixture("speed-tree");
    for i in 0..300 {
        fs::create_dir_all(root.join(format!("d{i:03}"))).unwrap();
        (0..3).for_each(|j| fs::write(root.join(format!("d{i:03}/f{j}.txt")), "x").unwrap());
    }
    let mut tree = Tree::new(root.clone());
    for i in (0..tree.rows.len()).rev() {
        if tree.rows[i].dir {
            tree.open(i);
        }
    }
    assert!(tree.rows.len() > 1200 && !tree.busy());
    eprintln!("speed B1 refresh of 300 open folders: {:?}", median(|| timed(|| _ = tree.refresh())));
    // B4: a draw with 300 closed folders on the screen and 12,000 git marks.
    let mut app = App::new(root.clone());
    let mut marks = std::collections::HashMap::new();
    for i in 0..300 {
        (0..40).for_each(|j| _ = marks.insert(root.join(format!("d{i:03}/m{j}.txt")), Mark::Changed));
    }
    app.git.marks = marks;
    app.git.dirs = git::folders(&root, &app.git.marks);
    draw(&mut app, &mut terminal);
    eprintln!("speed B4 draw with 12,000 marks: {:?}", median(|| timed(|| draw(&mut app, &mut terminal))));
    // B7: the first read of a folder of 20,000 files, and a key in the path bar with 3,000 folders.
    let big = fixture("speed-big");
    (0..20_000).for_each(|i| fs::write(big.join(format!("F{:05}.txt", (i * 7919) % 20_000)), "").unwrap());
    (0..3_000).for_each(|i| fs::create_dir_all(big.join(format!("dir{i:04}"))).unwrap());
    eprintln!("speed B7 tree of 23,000 items: {:?}", median(|| timed(|| _ = Tree::new(big.clone()))));
    assert!(Tree::new(big.clone()).rows.len() >= 23_000, "the timed tree has all its rows");
    let mut app = App::new(big.clone());
    ctrl(&mut app, 'l');
    type_text(&mut app, "/d");
    eprintln!(
        "speed B7 path bar key: {:?}",
        median(|| timed(|| type_text(&mut app, "i")) + timed(|| press(&mut app, KeyCode::Backspace)))
    );
    // X28: a draw of the path bar after a paste of 20,000 characters.
    app.paste(&"x".repeat(20_000));
    eprintln!("speed X28 draw of a long field: {:?}", median(|| timed(|| draw(&mut app, &mut terminal))));
    // B5 and B6: a screen of Rust, a draw, and a key and a draw.
    let code = "    let value = some_function(argument, \"text\", 42); // a comment here\n".repeat(200);
    fs::write(root.join("code.rs"), &code).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "code.rs");
    draw(&mut app, &mut terminal);
    let twenty = |app: &mut App, t: &mut Terminal<TestBackend>| timed(|| (0..20).for_each(|_| draw(app, t))) / 20;
    eprintln!("speed B5 draw of a screen of Rust: {:?}", median(|| twenty(&mut app, &mut terminal)));
    press(&mut app, KeyCode::End);
    let key = |app: &mut App, t: &mut Terminal<TestBackend>| {
        timed(|| (0..20).for_each(|_| (press(app, KeyCode::Char('x')), draw(app, t)).1)) / 20
    };
    eprintln!("speed B6 key and draw: {:?}", median(|| key(&mut app, &mut terminal)));
    // B5: the first draw of a 1 MB Rust block comment.
    fs::write(root.join("block.rs"), format!("/* {} */\n", "comment ".repeat(130_000))).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "block.rs");
    eprintln!("speed B5 first draw of a 1 MB comment: {:?}", timed(|| draw(&mut app, &mut terminal)));
    // X29: the first draw of a Markdown line with backtick runs of 1 to 1,400 that have no closer.
    let runs: String = (1..=1400).map(|n| format!("{} ", "`".repeat(n))).collect();
    fs::write(root.join("ticks.md"), format!("p {runs}\n")).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "ticks.md");
    eprintln!("speed X29 first draw of the backtick line: {:?}", timed(|| draw(&mut app, &mut terminal)));
    // R3 measures the first draw of a Markdown line of 4 MiB, `a` and one backtick in turn.
    fs::write(root.join("pairs.md"), format!("p {}\n", "a`".repeat(1 << 21))).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "pairs.md");
    eprintln!("speed R3 first draw of a 4 MiB line of a and backtick: {:?}", timed(|| draw(&mut app, &mut terminal)));
    // R19 measures the first draw of a Rust line of 1 MB of keywords and names.
    fs::write(root.join("words.rs"), "let x = if y { return z } else { match w }; ".repeat(23_000)).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "words.rs");
    eprintln!("speed R19 first draw of a 1 MB line of Rust words: {:?}", timed(|| draw(&mut app, &mut terminal)));
    // B3: Find of `a` in a line of 1,048,576 `a`.
    fs::write(root.join("aaa.txt"), "a".repeat(1 << 20)).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "aaa.txt");
    let find = |app: &mut App| timed(|| (ctrl(app, 'f'), type_text(app, "a"), press(app, KeyCode::Esc)).1);
    eprintln!("speed B3 Find of 1,048,576 matches: {:?}", median(|| find(&mut app)));
    // B8: the open of a 1 MB file of short lines.
    fs::write(root.join("short.txt"), "ab\n".repeat(350_000)).unwrap();
    let mut app = App::new(root.clone());
    let open = |app: &mut App| timed(|| (open_file(app, "short.txt"), (app.doc, app.focus) = (None, Focus::Tree)).1);
    eprintln!("speed B8 open of 350,000 lines: {:?}", median(|| open(&mut app)));
    let file = root.join("short.txt");
    pick(&mut app, "short.txt");
    let ui = median(|| {
        hold(&file);
        press(&mut app, KeyCode::Enter);
        release(&file);
        std::thread::sleep(Duration::from_millis(400));
        let took = timed(|| assert!(app.poll(&|| false) && app.doc.is_some()));
        (app.doc, app.focus) = (None, Focus::Tree);
        pick(&mut app, "short.txt");
        took
    });
    eprintln!("speed B8 open of 350,000 lines, the part on the UI thread after a slow read: {ui:?}");
    // B2: the start in a folder that answers after 100 ms, with a first file that does not answer.
    let start = fixture("speed-start").join("A");
    let file = start.join("inner.md");
    let took = median(|| {
        hold(&start);
        hold(&file);
        let s = start.clone();
        let late = std::thread::spawn(move || (std::thread::sleep(Duration::from_millis(400)), release(&s)));
        let took = timed(|| drop(App::new(start.clone())));
        release(&file);
        late.join().unwrap();
        took
    });
    eprintln!("speed B2 start with a slow folder and file: {took:?}");
    // B6: a key at the end of a line of 1 MB.
    fs::write(root.join("long.txt"), "word ".repeat(210_000)).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "long.txt");
    press(&mut app, KeyCode::End);
    let keys = |app: &mut App| timed(|| (0..20).for_each(|_| press(app, KeyCode::Char('x')))) / 20;
    eprintln!("speed B6 key at the end of a 1 MB line: {:?}", median(|| keys(&mut app)));
    let _ = (fs::remove_dir_all(&root), fs::remove_dir_all(&big), fs::remove_dir_all(start.parent().unwrap()));
}

fn cursor_shows(terminal: &Terminal<TestBackend>) -> bool {
    let buffer = terminal.backend().buffer();
    let area = buffer.area;
    (1..area.height - 1).any(|y| (31..area.width).any(|x| buffer[(x, y)].modifier.contains(Modifier::REVERSED)))
}

#[cfg(feature = "extras")]
#[test]
fn a_line_longer_than_the_pane_scrolls_by_rows_and_shows_the_cursor() {
    let root = fixture("longline");
    fs::write(root.join("long.txt"), "word ".repeat(1000)).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "long.txt");
    let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
    let draw = |app: &mut App, t: &mut Terminal<TestBackend>| t.draw(|frame| ui::draw(frame, app)).map(|_| ()).unwrap();
    draw(&mut app, &mut terminal);
    app.key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL));
    type_text(&mut app, "ZZZ");
    draw(&mut app, &mut terminal);
    let screen = |t: &Terminal<TestBackend>| (1..9).map(|y| row_text(t, y, 31)).collect::<Vec<_>>();
    assert!(screen(&terminal).concat().contains("ZZZ"), "the typed text shows: {:?}", screen(&terminal));
    assert!(cursor_shows(&terminal), "the cursor shows at the end of the long line");
    let end = screen(&terminal);
    mouse(&mut app, MouseEventKind::ScrollUp, 40, 3);
    draw(&mut app, &mut terminal);
    assert_ne!(screen(&terminal), end, "the wheel scrolls inside the line");
    mouse(&mut app, MouseEventKind::ScrollDown, 40, 3);
    draw(&mut app, &mut terminal);
    assert_eq!(screen(&terminal), end, "the wheel goes back down by the same rows");
    press(&mut app, KeyCode::PageUp);
    press(&mut app, KeyCode::PageUp);
    draw(&mut app, &mut terminal);
    assert!(cursor_shows(&terminal), "Page Up keeps the cursor on screen");
    for _ in 0..200 {
        press(&mut app, KeyCode::Up);
        draw(&mut app, &mut terminal);
        assert!(cursor_shows(&terminal), "Up keeps the cursor on screen, row by row");
    }
    assert!(row_text(&terminal, 1, 31).starts_with("1 word"), "Up reaches the first row");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn wrapped_rows_start_at_the_same_character_and_byte_boundaries() {
    for line in ["", "a b", "x\txyz", "é 界\tZ", "e\u{301}x 👩‍💻y", "a".repeat(128).as_str()] {
        let offsets: Vec<_> = line.char_indices().map(|(i, _)| i).chain([line.len()]).collect();
        let xs = text::columns(line);
        for width in 0..=12 {
            let rows = text::Rows::new(0, line, width);
            assert_eq!(rows.is_ascii(), line.is_ascii());
            let starts = text::wrap(line, &xs, width);
            let bytes: Vec<_> = starts.iter().map(|&i| offsets[i]).collect();
            assert_eq!(rows.starts, starts, "{line:?} at width {width}");
            assert_eq!(rows.byte_starts(), bytes, "{line:?} at width {width}");
        }
    }
}

#[test]
fn wrap_never_makes_a_row_wider_than_the_pane() {
    for (line, width) in [(" bb\u{4e2d}", 3), ("a b\u{4e2d}\u{4e2d}", 4), ("x yy\u{4e2d}z", 4)] {
        let xs = text::columns(line);
        let starts = text::wrap(line, &xs, width);
        let n = line.chars().count();
        for (r, &s) in starts.iter().enumerate() {
            let e = starts.get(r + 1).copied().unwrap_or(n);
            assert!(xs[e] - xs[s] <= width, "{line:?} at {width}: row {r} ({s}..{e}) is {} wide", xs[e] - xs[s]);
        }
    }
}

#[cfg(feature = "extras")]
#[test]
fn a_grapheme_cluster_takes_the_cells_that_the_renderer_draws() {
    assert_eq!(text::columns("\u{26a0}\u{fe0f}Y"), [0, 2, 2, 3], "VS16 makes the warning sign 2 cells");
    assert_eq!(text::columns("e\u{301}x"), [0, 1, 1, 2], "a combining mark takes no cell");
    let root = fixture("graphemes");
    fs::write(root.join("w.txt"), "\u{26a0}\u{fe0f}Y\n").unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "w.txt");
    let terminal = draw_at(&mut app, 60, 10);
    let (lx, ly) = (app.layout.x, app.layout.y);
    let at = (lx..60).find(|&x| terminal.backend().buffer()[(x, ly)].symbol() == "Y").unwrap();
    assert_eq!(at - lx, 2, "the renderer draws Y after 2 cells");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), at, ly);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), at, ly);
    assert_eq!(app.doc.as_ref().unwrap().buf.cur, Pos::new(0, 2), "a click on Y puts the cursor before Y");
    app.doc.as_mut().unwrap().buf.cur = Pos::new(0, 0);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.doc.as_ref().unwrap().buf.cur, Pos::new(0, 2), "Right steps over the whole cluster");
    press(&mut app, KeyCode::Left);
    assert_eq!(app.doc.as_ref().unwrap().buf.cur, Pos::new(0, 0), "Left steps back over the whole cluster");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn find_and_page_down_on_a_long_line_take_time_in_proportion_to_the_line() {
    let b = Buffer::new(&"e".repeat(400_000));
    let t = std::time::Instant::now();
    let found = b.find("E");
    assert_eq!((found.len(), found.last()), (400_000, Some(Pos::new(0, 399_999))));
    assert!(t.elapsed().as_millis() < 1000, "Find took {:?}", t.elapsed());
    eprintln!("Find of 400,000 matches: {:?}", t.elapsed());
    let root = fixture("bigline");
    fs::write(root.join("big.txt"), "word ".repeat(200_000)).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "big.txt");
    let mut terminal = draw_at(&mut app, 120, 40);
    let t = std::time::Instant::now();
    for _ in 0..3 {
        press(&mut app, KeyCode::PageDown);
        terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    }
    assert!(t.elapsed().as_millis() < 1000, "three Page Down keys took {:?}", t.elapsed());
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn rust_raw_strings_and_markdown_fences_end_at_the_right_mark() {
    use Lang::*;
    let n = State::Normal;
    assert_eq!(toks(Rust, r#"r"\\?\" x"#, n), ("sssssss..".into(), n), "a raw string has no escapes");
    assert_eq!(toks(Rust, r###"br#"a "b" c"# if"###, n), ("sssssssssssss.ww".into(), n));
    assert_eq!(toks(Rust, r#"cr"a" x rb"c""#, n), ("sssss.....sss".into(), n), "rb is not a raw string");
    assert_eq!(toks(Python, "x = '''a''' b", n), ("....sssssss..".into(), n), "single quotes three times");
    let (_, open) = toks(Rust, r##"let s = r#"one"##, n);
    assert_ne!(open, n, "a raw string goes on to the next line");
    assert_eq!(toks(Rust, r##"two"# fn"##, open), ("sssss.ww".into(), n));
    let mut state = n;
    for (line, code) in [("```", true), ("~~~", true), ("still code", true), ("```", true), ("after", false)] {
        let (t, next) = toks(Markdown, line, state);
        assert_eq!(t.starts_with('k'), code, "{line:?} from {state:?}");
        state = next;
    }
    assert_eq!(state, n);
    let (_, four) = toks(Markdown, "````", n);
    assert_ne!(toks(Markdown, "```", four).1, n, "three backticks do not end a fence of four");
    assert_eq!(toks(Markdown, "`````", four).1, n, "five backticks end a fence of four");
}

#[cfg(feature = "extras")]
#[test]
fn a_raw_string_costs_time_in_proportion_to_the_line() {
    let long = format!("r{}\"{}", "#".repeat(20_000), "a".repeat(1_000_000));
    let t = std::time::Instant::now();
    let (tokens, state) = syntax::line(Lang::Rust, &long, State::Normal);
    assert!(t.elapsed().as_millis() < 500, "a raw string with 20,000 # took {:?}", t.elapsed());
    let tokens: String = tokens.iter().take(1).map(|t| if *t == Token::Str { 's' } else { '.' }).collect();
    assert_eq!((tokens.as_str(), state), (".", State::Str('"')), "more than 255 # is not a raw string");
    let hashes = "#".repeat(255);
    let max = format!("r{hashes}\"x\"{}\"{hashes}", "#".repeat(254));
    assert_eq!(toks(Lang::Rust, &max, State::Normal), ("s".repeat(max.len()), State::Normal), "255 # is the most");
}

#[cfg(feature = "extras")]
#[test]
fn a_wider_pane_a_clicked_preview_a_full_last_row_and_an_old_layout_keep_the_text_on_screen() {
    let root = fixture("wide-preview");
    let numbered: String = (0..1000).map(|i| format!("w{i} ")).collect();
    fs::write(root.join("long.txt"), &numbered).unwrap();
    fs::write(root.join("full.txt"), "a".repeat(54)).unwrap();
    let draw = |terminal: &mut Terminal<TestBackend>, app: &mut App| {
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    };
    let mut terminal = Terminal::new(TestBackend::new(60, 10)).unwrap();
    // A wider pane after Ctrl-End still shows the line.
    let mut app = App::new(root.clone());
    open_file(&mut app, "long.txt");
    draw(&mut terminal, &mut app);
    app.key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL));
    draw(&mut terminal, &mut app);
    let mut wide = Terminal::new(TestBackend::new(120, 10)).unwrap();
    draw(&mut wide, &mut app);
    assert!((1..9).any(|y| row_text(&wide, y, 31).contains("w999")), "R1: a wider pane still shows the line");
    assert!(cursor_shows(&wide), "R1: and the cursor");
    // A click on a row of the last draw after an edit made the line short.
    let mut app = App::new(root.clone());
    open_file(&mut app, "long.txt");
    draw(&mut terminal, &mut app);
    app.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    type_text(&mut app, "x");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 40, 2);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 40, 2);
    assert_eq!(app.doc.as_ref().unwrap().buf.lines, ["x"], "R4: no panic");
    // The cursor at the end of a line whose last row is full.
    assert_eq!(text::wrap(&"a".repeat(54), &text::columns(&"a".repeat(54)), 27), [0, 27, 54]);
    let mut app = App::new(root.clone());
    open_file(&mut app, "full.txt");
    draw(&mut terminal, &mut app);
    press(&mut app, KeyCode::End);
    draw(&mut terminal, &mut app);
    assert!(cursor_shows(&terminal), "R3: the cursor shows after a full last row");
    // A click on a preview that is scrolled inside a long line keeps the rows that show.
    let mut app = App::new(root.clone());
    app.tree.sel = app.tree.rows.iter().position(|r| r.name == "long.txt").unwrap() - 1;
    press(&mut app, KeyCode::Down);
    assert_eq!(shown(&app), "long.txt");
    draw(&mut terminal, &mut app);
    for _ in 0..10 {
        mouse(&mut app, MouseEventKind::ScrollDown, 40, 3);
    }
    draw(&mut terminal, &mut app);
    let before = row_text(&terminal, 2, 31);
    assert!(!before.starts_with("w0 "), "the preview scrolled");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 40, 3);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 40, 3);
    draw(&mut terminal, &mut app);
    assert!(app.doc_shown(), "the click opens the file");
    assert_eq!(row_text(&terminal, 2, 31), before, "R2: the click keeps the rows that show");
    assert!(cursor_shows(&terminal), "R2: the cursor shows where the click was");
    let _ = fs::remove_dir_all(&root);
}
