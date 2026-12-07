use super::*;

/// Startup in a folder that answers after 400 ms, with a first file that answers 820 ms after
/// that, so the root and the file take more than WAIT together. The folder is a git repository with an untracked file,
/// so the first git result shows as marks. Every second round has a key at 1100 ms, in the start wait, and times only
/// the key. Run with --release -- --ignored --nocapture timing_of_r10.
#[cfg(feature = "git")]
#[test]
#[ignore]
fn timing_of_r10_the_first_preview_of_a_slow_start() {
    let _one = WAKE_TESTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::slow::wake_fd().expect("wake eventfd");
    let start = fixture("r10-start").join("A");
    let file = start.join("inner.md");
    let git = cmd_status(std::process::Command::new("git").args(["init", "-q"]).current_dir(start.parent().unwrap()));
    assert!(git.is_ok_and(|s| s.success()), "git init");
    let loaded = |a: &App| a.view.as_ref().is_some_and(|v| v.content != Content::Note("loading".into()));
    let (mut frames, mut shown, mut colors, mut keyed) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for with_key in [false, true].repeat(5) {
        hold(&start);
        hold(&file);
        let (s, f) = (start.clone(), file.clone());
        let (press, keys) = std::sync::mpsc::channel::<Instant>();
        let p = press.clone();
        let t = Instant::now();
        let late = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            release(&s);
            std::thread::sleep(Duration::from_millis(700));
            if with_key {
                let _ = p.send(Instant::now());
            }
            std::thread::sleep(Duration::from_millis(120));
            release(&f);
        });
        let mut app = App::new(start.clone());
        let frame = t.elapsed();
        // The main loop: a draw, then a wait of up to 50 ms while a slow call runs, ended early by input, then polls.
        let (mut preview, mut git, mut key) = (None, None, None);
        let look = |a: &App, preview: &mut Option<Duration>, git: &mut Option<Duration>| {
            if loaded(a) {
                preview.get_or_insert(t.elapsed());
            }
            if !a.git.marks.is_empty() {
                git.get_or_insert(t.elapsed());
            }
        };
        while t.elapsed() < Duration::from_secs(5) {
            look(&app, &mut preview, &mut git);
            if preview.is_some() && git.is_some() && (key.is_some() || !with_key) {
                break;
            }
            // The main loop sleeps until a background call ends (the wake eventfd) or input comes. Here the key is a
            // channel, so the sleep ends each 1 ms to look for it.
            wait_wake(Instant::now() + Duration::from_millis(1));
            if let Ok(sent) = keys.try_recv() {
                key.get_or_insert(sent.elapsed());
            }
            app.poll_git();
            app.poll(&|| false);
        }
        late.join().unwrap();
        drop(press);
        if with_key {
            keyed.push(key.unwrap());
        } else {
            frames.push(frame);
            shown.push(preview.unwrap());
            colors.push(git.unwrap());
        }
    }
    frames.sort();
    shown.sort();
    colors.sort();
    keyed.sort();
    eprintln!("speed R10 first frame of a slow start: {:?}", frames[2]);
    eprintln!("speed R10 first preview of a slow start: {:?}", shown[2]);
    eprintln!("speed R10 first git result of a slow start: {:?}", colors[2]);
    eprintln!("speed R10 git rounds: {colors:?}");
    eprintln!("speed R10 key in the start wait, from the key to its turn: {:?}", keyed[2]);
    let _ = fs::remove_dir_all(start.parent().unwrap());
}

#[cfg(feature = "extras")]
#[test]
fn a_click_released_during_a_slow_open_leaves_no_drag() {
    // R6 of the fix 8 and fix 9 ruling: the release comes during the open, so the replayed press starts no drag.
    let root = fixture("slowup");
    let z = root.join("z.toml");
    let mut app = App::new(root.clone());
    pick(&mut app, "z.toml");
    draw_at(&mut app, 80, 24);
    let (x, y) = (app.layout.x + 1, app.layout.y);
    hold(&z);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, y);
    release(&z);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.doc_shown());
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x + 3, y);
    let buf = &app.doc.as_ref().unwrap().buf;
    assert_eq!(buf.cur, Pos::new(0, 1), "the drag after the release does not move the cursor");
    assert!(buf.selection().is_none(), "no selection after the replayed press");
    draw_at(&mut app, 80, 24);
    let (x, y) = (app.layout.x, app.layout.y);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x + 2, y);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x + 4, y);
    assert_eq!(app.doc.as_ref().unwrap().buf.selection(), Some((Pos::new(0, 2), Pos::new(0, 4))), "a new drag selects");
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x + 4, y);
    assert!(app.doc.as_ref().unwrap().buf.selection().is_none(), "the release ends the drag as normal");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn a_click_held_past_a_slow_open_keeps_its_drag() {
    // R6 of the fix 8 and fix 9 ruling: the press is still held when the file opens, so the drag goes on.
    let root = fixture("slowheld");
    let z = root.join("z.toml");
    let mut app = App::new(root.clone());
    pick(&mut app, "z.toml");
    draw_at(&mut app, 80, 24);
    let (x, y) = (app.layout.x + 1, app.layout.y);
    hold(&z);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
    release(&z);
    assert!(until(&mut app, |a| !a.busy()));
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x + 3, y);
    assert_eq!(app.doc.as_ref().unwrap().buf.selection(), Some((Pos::new(0, 1), Pos::new(0, 4))), "the drag goes on");
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x + 3, y);
    assert!(app.doc.as_ref().unwrap().buf.selection().is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_f_starts_with_a_selection_on_one_line() {
    let root = fixture("seedfind");
    fs::write(root.join("f.txt"), format!("one two\ntwo one\n{}\n", "x".repeat(app::SEED + 1))).unwrap();
    let mut app = App::new(root.clone());
    pick(&mut app, "f.txt");
    press(&mut app, KeyCode::Enter);
    select(&mut app, Pos::new(0, 4), Pos::new(0, 7));
    ctrl(&mut app, 'f');
    let sel = |app: &App| app.doc.as_ref().and_then(|d| d.buf.selection());
    let text = |app: &App| app.seek.as_ref().unwrap().1.text().to_string();
    assert_eq!((text(&app), sel(&app)), ("two".to_string(), Some((Pos::new(0, 4), Pos::new(0, 7)))));
    press(&mut app, KeyCode::Enter);
    assert_eq!(sel(&app), Some((Pos::new(1, 0), Pos::new(1, 3))), "C1: Enter goes to the next match");
    press(&mut app, KeyCode::Esc);
    select(&mut app, Pos::new(0, 4), Pos::new(1, 3));
    ctrl(&mut app, 'f');
    assert_eq!(text(&app), "", "a selection over two lines is not the text");
    assert_eq!(sel(&app), Some((Pos::new(0, 4), Pos::new(1, 3))), "and the selection stays");
    press(&mut app, KeyCode::Esc);
    for (n, want) in [(app::SEED, app::SEED), (app::SEED + 1, 0)] {
        select(&mut app, Pos::new(2, 0), Pos::new(2, n));
        ctrl(&mut app, 'f');
        assert_eq!(text(&app).len(), want, "V1: a long selection is not the text");
        press(&mut app, KeyCode::Esc);
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_g_takes_a_line_and_column_and_lands_on_a_cluster_start() {
    use crate::buffer::place;
    assert_eq!(place("12"), Some(Pos::new(11, 0)));
    assert_eq!(place("12:5"), Some(Pos::new(11, 4)));
    assert_eq!(place("+3"), Some(Pos::new(2, 0)), "a line number works as before");
    for bad in ["", "0", "3:0", "x", "3:", ":3", "3:4:5", "-1"] {
        assert_eq!(place(bad), None, "{bad}");
    }
    let root = fixture("linecol");
    fs::write(root.join("f.txt"), "abc\nxe\u{301}yz\n").unwrap();
    let mut app = App::new(root.clone());
    pick(&mut app, "f.txt");
    press(&mut app, KeyCode::Enter);
    let cases = [("2:3", Pos::new(1, 1)), ("2:4", Pos::new(1, 3)), ("1:99", Pos::new(0, 3)), (" 2 ", Pos::new(1, 0))];
    for (text, want) in cases {
        ctrl(&mut app, 'g');
        type_text(&mut app, text);
        press(&mut app, KeyCode::Enter);
        assert_eq!((cur(&app), app.seek.is_none()), (want, true), "C3: {text}");
    }
    ctrl(&mut app, 'g');
    type_text(&mut app, "2:x");
    press(&mut app, KeyCode::Enter);
    assert!(app.seek.is_some() && app.msg.as_ref().is_some_and(|m| m.0 == "type a line number"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn alt_up_in_the_tree_makes_the_parent_folder_the_root() {
    let root = std::fs::canonicalize(fixture("altup")).unwrap();
    let a = root.join("A");
    let mut app = App::new(a.clone());
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert_eq!((app.tree.root.clone(), app.focus), (root.clone(), Focus::Tree), "C2");
    assert!(until(&mut app, |app| app.tree.selected().is_some_and(|r| r.path() == a)), "the old root is selected");
    assert!(screen_row(&draw_at(&mut app, 200, 8), 0).contains(&plain_path(&root)), "the path bar shows the new root");
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Enter);
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert_eq!((app.tree.root.clone(), app.focus), (root.clone(), Focus::Edit), "no root move in the edit pane");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn f4_copies_a_source_reference() {
    let root = std::fs::canonicalize(fixture("srcref")).unwrap();
    fs::write(root.join("A").join("f.txt"), "1\n2\n3\n4\n").unwrap();
    let mut app = App::new(root.clone());
    let f4 = |app: &mut App, want: &str| {
        press(app, KeyCode::F(4));
        assert_eq!(app.clip, want);
        assert_eq!(app.msg, Some((format!("{want} copied"), Tone::Copied(want.chars().count()))), "C4: {want}");
    };
    pick(&mut app, "a.rs");
    f4(&mut app, "a.rs");
    app.tree.sel = 0;
    f4(&mut app, "A");
    app.tree.right();
    pick(&mut app, "f.txt");
    press(&mut app, KeyCode::Enter);
    let rel = "A/f.txt".to_string();
    f4(&mut app, &format!("{rel}:1"));
    select(&mut app, Pos::new(1, 0), Pos::new(3, 0));
    f4(&mut app, &format!("{rel}:2-3"));
    select(&mut app, Pos::new(1, 1), Pos::new(3, 1));
    f4(&mut app, &format!("{rel}:2-4"));
    select(&mut app, Pos::new(2, 0), Pos::new(2, 1));
    f4(&mut app, &format!("{rel}:3"));
    // A file outside the root gives its full path.
    bar_type(&mut app, "b");
    press(&mut app, KeyCode::Enter);
    ctrl_key(&mut app, KeyCode::Right);
    f4(&mut app, &format!("{}:3", plain_path(&root.join("A").join("f.txt"))));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_path_bar_opens_a_pasted_path_at_its_line_and_column() {
    assert_eq!(pathbar::split_place("src/a.rs:12"), Some(("src/a.rs", Pos::new(11, 0))));
    assert_eq!(pathbar::split_place("a.rs:12:5"), Some(("a.rs", Pos::new(11, 4))));
    assert_eq!(pathbar::split_place("dir:1/a.rs:3"), Some(("dir:1/a.rs", Pos::new(2, 0))));
    for bad in ["dir:1/a.rs", "a.rs", "a:b", ":5", "a.rs:0", "a.rs:2:"] {
        assert_eq!(pathbar::split_place(bad), None, "{bad}");
    }
    let root = std::fs::canonicalize(fixture("place")).unwrap();
    fs::write(root.join("f.txt"), "one\ntwo\nthree\n").unwrap();
    let mut app = App::new(root.clone());
    let full = format!("{}:2", plain_path(&root.join("f.txt")));
    let cases = [("f.txt:2:3", Pos::new(1, 2)), ("\"f.txt:3\"", Pos::new(2, 0)), (full.as_str(), Pos::new(1, 0))];
    for (i, (text, want)) in cases.into_iter().enumerate() {
        bar_type(&mut app, text);
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |app| app.doc.is_some() && app.opening.is_none() && app.bar.is_none()), "{text}");
        assert_eq!((cur(&app), app.focus), (want, Focus::Edit), "C8: {text}");
        let doc = app.doc.as_ref().unwrap();
        assert!(i > 0 || (doc.top, doc.row) == (1, 0), "V7: with no draw yet, the line is the top row");
    }
    // V4: a place in the open file moves its cursor, and its edits stay. Another file asks first and keeps the place.
    type_text(&mut app, "x");
    bar_type(&mut app, "f.txt:3:2");
    press(&mut app, KeyCode::Enter);
    assert_eq!((app.prompt.is_none(), cur(&app), lines(&app)), (true, Pos::new(2, 1), vec!["one", "xtwo", "three"]));
    assert!(app.doc.as_ref().unwrap().buf.dirty() && app.focus == Focus::Edit);
    fs::write(root.join("h.txt"), "a\nb\nc\n").unwrap();
    bar_type(&mut app, "h.txt:2:2");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |app| app.prompt.is_some()));
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert!(until(&mut app, |app| app.opening.is_none() && !app.busy()));
    assert_eq!((cur(&app), lines(&app)), (Pos::new(1, 1), vec!["a", "b", "c"]));
    bar_type(&mut app, "missing.txt:2");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |app| app.msg.is_some()));
    assert!(app.bar.is_some() && matches!(app.msg, Some((_, Tone::Bad))), "a missing file keeps the bar open");
    // The whole name comes first: on Linux a file name can hold a colon.
    fs::write(root.join("g.txt:2"), "g\n").unwrap();
    bar_type(&mut app, "g.txt:2");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |app| app.doc.as_ref().is_some_and(|d| d.path.ends_with("g.txt:2"))));
    assert_eq!(cur(&app), Pos::new(0, 0));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn alt_up_selects_the_chain_row_that_holds_the_old_root() {
    // V9: `s` holds only `bin`, so the parent shows the row `s/bin`.
    let root = std::fs::canonicalize(fixture("altchain")).unwrap();
    fs::create_dir_all(root.join("s").join("bin")).unwrap();
    let mut app = App::new(root.join("s"));
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    let s = root.join("s").join("bin");
    assert!(
        until(&mut app, |app| app.tree.selected().is_some_and(|r| r.path() == s)),
        "{:?}",
        app.tree.selected().map(|r| r.path())
    );
    // A filter that already shows the revealed folder stays active.
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Up);
    app.tree.set_filter("bin".into());
    wait_filter(&mut app.tree);
    app.tree.reveal(&root.join("s"));
    assert_eq!((app.tree.filter.as_str(), app.tree.selected().map(|r| r.path())), ("bin", Some(root.join("s"))));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_place_in_the_open_file_drops_an_older_open_and_tops_its_line() {
    let root = std::fs::canonicalize(fixture("placeolder")).unwrap();
    fs::write(root.join("a.txt"), "1\n2\n3\n").unwrap();
    fs::write(root.join("b.txt"), "b\n").unwrap();
    let mut app = App::new(root.clone());
    bar_type(&mut app, "a.txt:1");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |app| app.doc.is_some() && !app.busy()));
    // W1: a held open of b.txt from the tree, then a place in a.txt.
    let b = root.join("b.txt");
    hold(&b);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    press(&mut app, KeyCode::Down);
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(b.clone()));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.opening.as_ref(), Some(&b));
    bar_type(&mut app, "a.txt:3");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |app| app.opening.is_none() && app.bar.is_none()), "W1: {:?}", app.opening);
    release(&b);
    assert!(until(&mut app, |app| !app.busy()));
    let doc = app.doc.as_ref().unwrap();
    assert_eq!((doc.path.clone(), cur(&app)), (root.join("a.txt"), Pos::new(2, 0)), "W1");
    assert_eq!((doc.top, doc.row), (2, 0), "W3: the line of the place is the top row");
}

#[test]
fn a_held_path_bar_read_of_a_place_drops_on_esc_and_on_a_new_root() {
    let root = std::fs::canonicalize(fixture("placeheld")).unwrap();
    for f in [root.join("f.txt"), root.join("A").join("f.txt")] {
        fs::write(f, "1\n2\n").unwrap();
    }
    let mut app = App::new(root.join("A"));
    // V14: Esc while the whole text is read drops the move with no error.
    let literal = root.join("A").join("f.txt:2");
    hold(&literal);
    bar_type(&mut app, "f.txt:2");
    press(&mut app, KeyCode::Enter);
    assert!(app.going.is_some());
    press(&mut app, KeyCode::Esc);
    release(&literal);
    assert!(until(&mut app, |app| app.going.is_none() && !app.busy()));
    assert!(app.doc.is_none() && !matches!(app.msg, Some((_, Tone::Bad))), "V14: {:?}", app.msg);
    // V3: a new root drops the read, so the same text in the new root reads the new root.
    hold(&literal);
    bar_type(&mut app, "f.txt:2");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Esc);
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    bar_type(&mut app, "f.txt:2");
    press(&mut app, KeyCode::Enter);
    release(&literal);
    assert!(until(&mut app, |app| app.doc.is_some() && !app.busy()));
    assert_eq!((app.doc.as_ref().unwrap().path.clone(), cur(&app)), (root.join("f.txt"), Pos::new(1, 0)), "V3");
    // V12: the second read of a held first read does not wait in the poll.
    let (whole, part) = (root.join("A").join("f.txt:2"), root.join("A").join("f.txt"));
    hold(&whole);
    hold(&part);
    bar_type(&mut app, "A/f.txt:2");
    press(&mut app, KeyCode::Enter);
    release(&whole);
    let start = Instant::now();
    assert!(until(&mut app, |app| app.going.as_ref().is_some_and(|g| g.3.is_some())));
    assert!(start.elapsed() < Duration::from_millis(500), "V12: {:?}", start.elapsed());
    release(&part);
    assert!(until(&mut app, |app| app.doc.as_ref().is_some_and(|d| d.path == part) && !app.busy()));
    assert_eq!(cur(&app), Pos::new(1, 0));
    let _ = fs::remove_dir_all(&root);
}

// Features C5 to C7: F7 next changed, Ctrl-O with place, F8 follow.

#[cfg(feature = "git")]
#[test]
fn f7_selects_the_next_changed_file_in_the_visible_tree_and_wraps_at_the_end() {
    let root = fixture("next-change");
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::F(7));
    assert_eq!(app.msg, Some(("no changed file shows in the tree".into(), Tone::Bad)), "no git letters");
    // A folder row is no stop, and a file in a closed folder does not show.
    for (name, mark) in [("b", Mark::Changed), ("a.rs", Mark::New), ("z.toml", Mark::Staged)] {
        app.git.marks.insert(root.join(name), mark);
    }
    app.git.marks.insert(root.join("A").join("inner.md"), Mark::Conflict);
    let at = |app: &App| app.tree.selected().map(|r| r.name.clone()).unwrap_or_default();
    press(&mut app, KeyCode::F(7));
    assert_eq!((at(&app), shown(&app)), ("a.rs".into(), "a.rs".into()), "the edit pane shows the file");
    press(&mut app, KeyCode::F(7));
    assert_eq!(at(&app), "z.toml");
    press(&mut app, KeyCode::F(7));
    assert_eq!(at(&app), "a.rs", "the end goes on at the top, past the closed folder A");
    app.tree.open(0);
    press(&mut app, KeyCode::F(7));
    press(&mut app, KeyCode::F(7));
    assert_eq!(at(&app), "inner.md", "a file in an open folder is a stop");
    // In the edit pane, F7 goes to the tree and shows the next changed file. The open file stays open.
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.focus, Focus::Edit);
    press(&mut app, KeyCode::F(7));
    assert_eq!((app.focus, at(&app), shown(&app)), (Focus::Tree, "a.rs".into(), "a.rs".into()));
    assert!(app.doc.as_ref().is_some_and(|d| d.path.ends_with("inner.md")));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_o_opens_the_previous_file_at_its_cursor_and_scroll_clamped_to_its_text() {
    let root = fixture("back-place");
    let mut text: String = (0..100).map(|i| format!("line {i}\n")).collect();
    text = text.replace("line 50\n", &format!("{}\n", "word ".repeat(60)));
    fs::write(root.join("a.rs"), &text).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    draw_at(&mut app, 60, 20);
    let doc = app.doc.as_mut().unwrap();
    (doc.buf.cur, doc.top, doc.row) = (Pos::new(50, 290), 50, 1);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    open_file(&mut app, "z.toml");
    let place = |app: &App| app.doc.as_ref().map(|d| (d.path.clone(), d.buf.cur, d.top, d.row)).unwrap();
    ctrl(&mut app, 'o');
    assert_eq!(place(&app), (root.join("a.rs"), Pos::new(50, 290), 50, 1), "the cursor and the scroll come back");
    // The place of the file that Ctrl-O left comes back too.
    ctrl(&mut app, 'o');
    assert_eq!(place(&app), (root.join("z.toml"), Pos::new(0, 0), 0, 0));
    // A file that got shorter opens on its last line, with the cursor line at the top.
    fs::write(root.join("a.rs"), "one\ntwo\n").unwrap();
    ctrl(&mut app, 'o');
    assert_eq!(place(&app), (root.join("a.rs"), Pos::new(1, 3), 1, 0), "clamped to the text");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn f8_follows_the_end_of_a_clean_open_file_until_a_scroll_a_key_or_an_edit() {
    use std::io::Write;
    let root = fixture("follow");
    let log = root.join("run.log");
    fs::write(&log, (0..50).map(|i| format!("step {i}\n")).collect::<String>()).unwrap();
    let append =
        |text: &str| fs::OpenOptions::new().append(true).open(&log).unwrap().write_all(text.as_bytes()).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "run.log");
    let mut terminal = draw_at(&mut app, 100, 20);
    let draw = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        (screen_row(terminal, 19), app.layout.rows.last().map(|r| r.0))
    };
    press(&mut app, KeyCode::F(8));
    assert_eq!(cur(&app), Pos::new(49, 7), "the cursor goes to the end");
    let (status, last) = draw(&mut app, &mut terminal);
    assert!(status.contains("following the end") && last == Some(49), "{status}");
    append("step 50\nstep 51\n");
    app.tick();
    assert_eq!(cur(&app), Pos::new(51, 7), "a reload keeps the end");
    assert_eq!(draw(&mut app, &mut terminal).1, Some(51), "the last line shows at the bottom");
    // The wheel on the edit pane ends follow mode, and a reload keeps the cursor line, as before.
    mouse(&mut app, MouseEventKind::ScrollUp, 60, 5);
    append("step 52\n");
    app.tick();
    let (status, _) = draw(&mut app, &mut terminal);
    assert!(cur(&app) == Pos::new(51, 7) && !status.contains("following"), "{status}");
    // A key that the edit pane takes ends it. F4 does not.
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::F(4));
    assert!(app.doc.as_ref().unwrap().follow, "F4 keeps follow mode");
    press(&mut app, KeyCode::Up);
    append("step 53\n");
    app.tick();
    assert_eq!(cur(&app), Pos::new(51, 7), "Up ends follow mode");
    // An edit ends it, and a file with unsaved edits does not follow.
    press(&mut app, KeyCode::F(8));
    type_text(&mut app, "x");
    assert!(!app.doc.as_ref().unwrap().follow, "an edit ends follow mode");
    press(&mut app, KeyCode::F(8));
    assert_eq!(app.msg, Some(("F8 or Alt-F follows an open file that has no unsaved edits".into(), Tone::Bad)));
    assert!(!app.doc.as_ref().unwrap().follow);
    // F8 again ends it.
    ctrl(&mut app, 'z');
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::F(8));
    assert!(!app.doc.as_ref().unwrap().follow, "a second F8 ends follow mode");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(all(feature = "git", feature = "extras"))]
#[test]
fn f1_help_lists_f7_f8_and_the_place_of_ctrl_o() {
    let root = fixture("help-c5c7");
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::F(1));
    let terminal = draw_at(&mut app, 140, 120);
    let screen: String = (0..120).map(|y| screen_row(&terminal, y)).collect();
    for text in ["F7", "next changed file", "F8", "follow the end", "at its cursor and scroll place"] {
        assert!(screen.contains(text), "{text}");
    }
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn f8_puts_the_end_on_the_last_row_keeps_the_focus_and_a_second_f8_ends_it_after_an_edit() {
    let root = fixture("follow-review");
    let log = root.join("run.log");
    let steps = |n: usize| (0..n).map(|i| format!("step {i}\n")).collect::<String>();
    fs::write(&log, steps(100)).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "run.log");
    let _terminal = draw_at(&mut app, 100, 20);
    let h = app.layout.h;
    let place = |app: &App| app.doc.as_ref().map(|d| (d.follow, d.buf.cur, d.top, d.row)).unwrap();
    // Up and Down keep a column for the next vertical move. F8 drops it.
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Down);
    // The end shows in the middle of the pane, and the focus is on the tree.
    (app.doc.as_mut().unwrap().top, app.focus) = (90, Focus::Tree);
    press(&mut app, KeyCode::F(8));
    assert_eq!(place(&app), (true, Pos::new(99, 7), 100 - h, 0), "the end is the last row");
    assert_eq!(app.focus, Focus::Tree, "F8 keeps the focus");
    app.focus = Focus::Edit;
    press(&mut app, KeyCode::Up);
    assert_eq!(place(&app).1, Pos::new(98, 7), "Up goes from the column of the end");
    // A reload of a shorter file puts its end on the last row, with no empty rows under it.
    press(&mut app, KeyCode::F(8));
    fs::write(&log, steps(40)).unwrap();
    app.tick();
    assert_eq!(place(&app), (true, Pos::new(39, 7), 40 - h, 0), "the end of the shorter file is the last row");
    // A slow save that ends after an undo can give unsaved edits while follow mode is on. F8 then ends it.
    type_text(&mut app, "x");
    app.doc.as_mut().unwrap().follow = true;
    press(&mut app, KeyCode::F(8));
    assert!(!place(&app).0, "F8 ends follow mode also with unsaved edits");
    assert_eq!(place(&app).1, Pos::new(39, 8), "the cursor of a file with unsaved edits stays");
    let _ = fs::remove_dir_all(&root);
}

// Fix 10.

#[test]
fn a_reload_puts_the_cursor_at_the_start_of_its_cluster() {
    // X33: the old cursor column can be inside a cluster of the new text.
    let root = fixture("x33");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    ctrl(&mut app, 'f');
    fs::write(root.join("a.rs"), "ae\u{301}x\n").unwrap();
    app.tick();
    assert_eq!(lines(&app), ["ae\u{301}x"]);
    assert_eq!(cur(&app), Pos::new(0, 1), "the cursor is on e, not on its accent");
    type_text(&mut app, "q");
    assert_eq!(cur(&app), Pos::new(0, 1), "Find with no match goes back to e, not to its accent");
}

#[cfg(feature = "extras")]
#[test]
fn a_click_on_a_letter_after_a_halfwidth_voiced_kana_puts_the_cursor_before_it() {
    // X34: the columns of a cluster are the cells that the renderer draws it in.
    let root = fixture("x34");
    fs::write(root.join("a.rs"), "\u{ff76}\u{ff9e}X\n").unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    let terminal = draw_at(&mut app, 60, 8);
    let x = (0..60).find(|&x| terminal.backend().buffer()[(x, 1)].symbol() == "X").unwrap();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, 1);
    assert_eq!(cur(&app), Pos::new(0, 2), "the cursor is before X");
    let mark = text::cell_width("\u{ff9e}");
    assert_eq!(text::columns("\u{ff9e}X"), [0, usize::from(mark), usize::from(mark) + 1], "a mark alone");
}

#[test]
fn a_long_file_name_leaves_room_for_the_message_and_the_unsaved_mark() {
    // X35: at 80 columns a 55-character name filled the status row.
    let root = fixture("x35");
    let name = format!("{}.rs", "n".repeat(52));
    fs::write(root.join(&name), "x\n").unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, &name);
    type_text(&mut app, "y");
    app.msg = Some(("cannot save: the file is read-only".into(), Tone::Bad));
    let terminal = draw_at(&mut app, 80, 8);
    let status: String = (0..80).map(|x| terminal.backend().buffer()[(x, 7)].symbol()).collect();
    assert!(status.contains("cannot save: the file is read-only") && status.contains(" +"), "{status}");
    assert!(status.contains("… +"), "the name is cut: {status}");
    // In the preview of another file the name of the unsaved file gives way too.
    app.msg = None;
    app.focus = Focus::Tree;
    pick(&mut app, "z.toml");
    let terminal = draw_at(&mut app, 80, 8);
    let status: String = (0..80).map(|x| terminal.backend().buffer()[(x, 7)].symbol()).collect();
    assert!(app.view.is_some() && status.contains("… +"), "the unsaved mark shows in the preview: {status}");
}

#[test]
fn a_narrower_pane_keeps_the_cursor_row_on_the_screen() {
    // X38: the cursor at the end of a long line was below the pane after the window got narrower.
    let root = fixture("x38");
    fs::write(root.join("a.rs"), format!("{}\n", "word ".repeat(600))).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    draw_at(&mut app, 200, 10);
    press(&mut app, KeyCode::End);
    draw_at(&mut app, 200, 10);
    draw_at(&mut app, 70, 10);
    let c = cur(&app);
    let shown = |app: &App| {
        app.layout.rows.iter().any(|&(line, start, end, last)| {
            line == c.line && start <= c.col && (c.col < end || (last && c.col == end))
        })
    };
    assert!(shown(&app), "the cursor row shows at 70 columns");
    // The preview of another file at the new size does not take the size change from the open file.
    draw_at(&mut app, 200, 10);
    app.focus = Focus::Tree;
    pick(&mut app, "z.toml");
    draw_at(&mut app, 70, 10);
    pick(&mut app, "a.rs");
    draw_at(&mut app, 70, 10);
    assert!(app.doc_shown() && shown(&app), "the cursor row shows after a preview at 70 columns");
}

#[cfg(feature = "extras")]
#[test]
fn a_drag_onto_the_status_row_selects_to_the_end_of_the_last_shown_row() {
    // X39: the drag took the rest of the line, also the part below the pane.
    let root = fixture("x39");
    fs::write(root.join("a.rs"), format!("{}\n", "word ".repeat(600))).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    draw_at(&mut app, 70, 8);
    let (x, y) = (app.layout.x, app.layout.y);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x + 3, 7);
    let (&(line, start, end, _), c) = (app.layout.rows.last().unwrap(), cur(&app));
    assert!(c.line == line && c.col == end, "the drag takes the whole last shown row: {c:?}, {start}..{end}");
}

#[test]
fn a_first_line_that_the_preview_read_cuts_does_not_show() {
    // X40: a first line longer than the 64 KB read showed cut.
    let root = fixture("x40");
    let file = root.join("min.js");
    fs::write(&file, "x".repeat(70_000)).unwrap();
    assert!(matches!(preview::load(&file, PREVIEW_BYTES), Content::Note(_)), "the cut line does not show");
}

#[test]
fn a_test_folder_goes_when_its_test_ends() {
    // X42: the test folders stayed in the temp folder after each run.
    let made = std::thread::spawn(|| fixture("x42")).join().unwrap();
    assert!(!made.exists(), "the folder of the ended test thread is gone");
}

#[test]
fn ctrl_c_and_f4_do_not_copy_a_path_with_a_control_character() {
    // S5: a newline in a name could run a second line when the path is pasted in a shell.
    let root = fixture("s5");
    fs::write(root.join("x\ny.rs"), "").unwrap();
    let mut app = App::new(root.clone());
    app.clip = "before".into();
    pick(&mut app, "x\ny.rs");
    ctrl(&mut app, 'c');
    assert_eq!(app.clip, "before", "Ctrl-C copies nothing");
    assert!(matches!(app.msg, Some((_, Tone::Bad))), "and says so");
    press(&mut app, KeyCode::F(4));
    assert_eq!(app.clip, "before", "F4 copies nothing");
    open_file(&mut app, "x\ny.rs");
    press(&mut app, KeyCode::F(4));
    assert_eq!(app.clip, "before", "F4 in the edit pane copies nothing");
    fs::create_dir(root.join("a\tb")).unwrap();
    let mut app = App::new(root.join("a\tb"));
    app.clip = "before".into();
    ctrl(&mut app, 'l');
    ctrl(&mut app, 'c');
    assert_eq!(app.clip, "before", "Ctrl-C in the path bar copies nothing");
}

#[test]
fn a_late_open_error_names_the_file_from_the_root() {
    // B10: after the selection moved to a file of the same name, "cannot edit" did not say which file failed.
    let root = fixture("b10");
    let (bad, other) = (root.join("A").join("inner.md"), root.join("b").join("inner.md"));
    fs::write(&bad, [0xff, 0xfe, 0]).unwrap();
    fs::write(&other, "# other\n").unwrap();
    let mut app = App::new(root.clone());
    app.tree.reveal(&other);
    app.tree.reveal(&bad);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    hold(&bad);
    press(&mut app, KeyCode::Enter);
    app.tree.reveal(&other);
    release(&bad);
    assert!(until(&mut app, |a| !a.busy()));
    let want = format!("cannot edit {}: ", std::path::Path::new("A").join("inner.md").display());
    assert!(app.msg.as_ref().is_some_and(|m| m.0.starts_with(&want)), "{:?}", app.msg);
}

#[test]
fn a_late_save_conflict_names_the_file_from_the_root() {
    // B10: a save that found a change on the disk after its file closed named only the base name.
    let root = fixture("b10s");
    let file = root.join("A").join("inner.md");
    fs::write(&file, "# a\n").unwrap();
    let mut app = App::new(root.clone());
    app.tree.reveal(&file);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path.ends_with("inner.md"))), "the file opens");
    type_text(&mut app, "x");
    hold(&file);
    ctrl(&mut app, 's');
    fs::write(&file, "# changed by another program\n").unwrap();
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    pick(&mut app, "z.toml");
    press(&mut app, KeyCode::Enter);
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert_eq!(app.doc.as_ref().map(|d| d.path.ends_with("z.toml")), Some(true), "switched away from inner.md");
    release(&file);
    assert!(until(&mut app, |a| !a.busy()));
    let want = format!("{} changed on the disk", std::path::Path::new("A").join("inner.md").display());
    assert!(app.msg.as_ref().is_some_and(|m| m.0.starts_with(&want)), "{:?}", app.msg);
}

#[test]
fn a_folder_that_cannot_be_read_says_so_and_keeps_its_old_rows() {
    // B10: an unreadable folder looked empty, and a failed read dropped the rows that showed.
    let root = fixture("b10dir");
    let dir = root.join("A");
    let mut app = App::new(root.clone());
    app.tree.open(0);
    assert_eq!(names(&app.tree), ["A", "inner.md", "b", "a.rs", "z.toml"]);
    fs::write(dir.join("new.md"), "").unwrap();
    lock(&dir, true);
    if fs::read_dir(&dir).is_ok() {
        lock(&dir, false);
        return eprintln!("note: this user can read a locked folder, so this test did not run");
    }
    app.tree.refresh();
    let terminal = draw_at(&mut app, 60, 8);
    // A check that fails again changes nothing, so it starts no git run and no lay out each second.
    let settled = (0..50).any(|_| !app.tree.refresh());
    lock(&dir, false);
    let row: String = (0..30).map(|x| terminal.backend().buffer()[(x, 1)].symbol()).collect();
    assert!(row.contains("cannot read"), "{row}");
    assert_eq!(names(&app.tree), ["A", "inner.md", "b", "a.rs", "z.toml"], "the old rows stay");
    assert!(settled, "a folder that still cannot be read changes nothing");
    assert!(
        (0..50).any(|_| (app.tree.refresh(), names(&app.tree).contains(&"new.md")).1),
        "a read after the fix shows"
    );
    assert!(!app.tree.unreadable(&dir));
}

#[test]
fn ctrl_with_shift_acts_as_ctrl_and_altgr_types_its_character() {
    // B11, spec 5: Shift gives a Ctrl key no other meaning, and AltGr (Ctrl and Alt) types its character.
    let root = fixture("b11");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    app.key(KeyEvent::new(KeyCode::Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT));
    app.key(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::CONTROL | KeyModifiers::SHIFT));
    assert_eq!(fs::read_to_string(root.join("a.rs")).unwrap(), "@fn main() {}\n", "AltGr typed @, Ctrl-Shift-S saved");
    press(&mut app, KeyCode::F(1));
    let terminal = draw_at(&mut app, 160, 90);
    let text: String = (0..120).map(|x| terminal.backend().buffer()[(x, 1)].symbol()).collect();
    assert!(text.contains("Tree or editor"), "F1 says where its first keys work: {text}");
    let all: String = (0..90).map(|y| screen_row(&terminal, y)).collect();
    assert!(all.contains("also from the path bar, a name field or Find"), "F1 says where F1 works");
    assert!(all.contains("also in the path bar, a name field or Find"), "and where Ctrl-V works");
}

#[test]
fn sizes_show_in_tenths_with_a_tie_to_the_even_tenth() {
    // A1: integer tenths give what `{:.1}` of the exact quotient gave.
    let big = (1..4000u64).map(|k| k * 524_287 + k % 7);
    for size in (0..300_000).chain(big).chain([1_048_575, 1_048_576, 1 << 53, (1 << 53) + 524_288]) {
        let unit = if size < 1_048_576 { 1024.0 } else { 1_048_576.0 };
        let old = match size {
            0..1024 => format!("{size} B"),
            1024..1_048_576 => format!("{:.1} KB", size as f64 / unit),
            _ => format!("{:.1} MB", size as f64 / unit),
        };
        assert_eq!(preview::human(size), old, "{size}");
    }
    assert_eq!((preview::human(1280), preview::human(u64::MAX)), ("1.2 KB".into(), "17592186044416.0 MB".into()));
    // Above 2^53 bytes a float is not exact, so this check of the exact tenths has its own number.
    assert_eq!(preview::human(9_007_199_255_003_137), "8589934592.3 MB");
}

// Review items V2, V8 and V10 of features C5 to C7.

#[test]
fn ctrl_o_shows_the_cursor_row_with_the_gutter_of_the_file_it_opens() {
    // V2: the one-line file has a narrower gutter, so its rows are wider. The draw after Ctrl-O measures the rows of
    // the file that it opens, so the cursor row at the end of a long last line shows.
    let root = fixture("back-gutter");
    let text = (0..99).map(|i| format!("line {i}\n")).collect::<String>() + &"x".repeat(2700);
    fs::write(root.join("a.rs"), text).unwrap();
    fs::write(root.join("b.rs"), "one").unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    draw_at(&mut app, 60, 10);
    app.doc.as_mut().unwrap().buf.cur = Pos::new(99, 0);
    press(&mut app, KeyCode::End);
    draw_at(&mut app, 60, 10);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    open_file(&mut app, "b.rs");
    draw_at(&mut app, 60, 10);
    ctrl(&mut app, 'o');
    draw_at(&mut app, 60, 10);
    assert_eq!(cur(&app), Pos::new(99, 2700));
    assert!(app.layout.rows.iter().any(|r| r.0 == 99 && r.3), "the cursor row shows: {:?}", app.layout.rows);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_o_keeps_no_row_that_the_top_line_lost() {
    // V8: the saved scroll was row 5 of a long line. That line is now one row, so the scroll starts at its row 0.
    let root = fixture("back-row");
    let text = |top: &str| -> String {
        (0..100).map(|i| if i == 50 { format!("{top}\n") } else { format!("line {i}\n") }).collect()
    };
    fs::write(root.join("a.rs"), text(&"word ".repeat(60))).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    draw_at(&mut app, 60, 20);
    let doc = app.doc.as_mut().unwrap();
    (doc.buf.cur, doc.top, doc.row) = (Pos::new(55, 0), 50, 5);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    open_file(&mut app, "z.toml");
    fs::write(root.join("a.rs"), text("short")).unwrap();
    ctrl(&mut app, 'o');
    let doc = app.doc.as_ref().unwrap();
    assert_eq!((doc.path.clone(), doc.top, doc.row), (root.join("a.rs"), 50, 0), "the row is in the line");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn the_follow_mark_shows_after_a_long_name_in_an_80_column_window() {
    // V10: the name gives way first, so the mark of follow mode shows in the status row of 49 columns.
    let root = fixture("follow-name");
    let name = format!("{}.log", "n".repeat(32));
    fs::write(root.join(&name), "one\ntwo\n").unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, &name);
    press(&mut app, KeyCode::F(8));
    let terminal = draw_at(&mut app, 80, 20);
    let status = screen_row(&terminal, 19);
    assert!(status.contains("following the end") && status.contains('…'), "{status}");
    let _ = fs::remove_dir_all(&root);
}

// On laptops the F keys often control media/brightness, so each F-key action also has an
// Alt letter. The F keys stay.
#[cfg(all(feature = "git", feature = "extras"))]
#[test]
fn alt_letters_do_the_actions_of_the_f_keys() {
    let root = fixture("alt-keys");
    let mut app = App::new(root.clone());
    let alt = |app: &mut App, c: char| app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));
    alt(&mut app, 'h');
    assert!(app.help.is_some(), "Alt-H opens the help, as F1");
    alt(&mut app, 'h');
    assert!(app.help.is_none(), "Alt-H closes the help, as F1");
    alt(&mut app, 'n');
    assert_eq!(app.msg, Some(("no changed file shows in the tree".into(), Tone::Bad)), "Alt-N acts as F7");
    alt(&mut app, 'f');
    assert_eq!(
        app.msg,
        Some(("F8 or Alt-F follows an open file that has no unsaved edits".into(), Tone::Bad)),
        "Alt-F acts as F8"
    );
    for _ in 0..10 {
        if app.tree.selected().is_some_and(|r| r.name == "a.rs") {
            break;
        }
        press(&mut app, KeyCode::Down);
    }
    alt(&mut app, 'r');
    assert!(
        matches!(&app.naming, Some((app::Naming::Rename(p, _), _)) if p == &root.join("a.rs")),
        "Alt-R renames, as F2"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn security_hardening_s1_unicode_and_memory_caps() {
    // S1: NUL-delimited (-z) filter output fails closed on control characters and malformed entries, and deduplicates.
    #[cfg(feature = "git")]
    {
        let z = git::safe_args("filter.lfs.clean\0filter.lfs.process\0filter.x.smudge\0").unwrap().join(" ");
        assert_eq!(z.matches("filter.lfs.clean=").count(), 1, "deduplicated driver args: {z}");
        assert!(z.contains("-c filter.x.clean="), "{z}");
        assert_eq!(git::safe_args("filter.a\nb.clean\0"), None, "control char in driver name fails closed");
        assert_eq!(git::safe_args("notafilter\0"), None, "malformed entry fails closed");
        assert_eq!(git::safe_args("filter..clean\0"), None, "empty driver name fails closed");
    }

    // Unicode spoofing: bidi LRM/RLM/ALM, line separators, and invisible tag characters in clusters are neutralized.
    for ch in ['\u{061c}', '\u{200e}', '\u{200f}', '\u{2028}', '\u{2029}', '\u{202e}', '\u{e0041}'] {
        assert!(text::bad_char(ch), "bad_char catches U+{:04X}", ch as u32);
        assert_eq!(text::cell(ch, 0), ('\u{fffd}', 1));
    }
    let tagged = "a\u{e0041}\u{e0042}";
    let mut rendered = String::new();
    text::show(&mut rendered, tagged, 0, 20);
    assert_eq!(rendered, "a\u{fffd}\u{fffd}", "multi-char cluster strips invisible tag characters");
    assert_eq!(text::columns(tagged), [0, 3, 3, 3], "columns agrees with sanitized display width");

    // copy_path refuses bidi overrides and Unicode line separators in filenames.
    let root = fixture("sec-bidi-copy");
    let evil_name = "safe\u{202e}txt.rs";
    fs::write(root.join(evil_name), "x\n").unwrap();
    let mut app = App::new(root.clone());
    app.clip = "keep".into();
    pick(&mut app, evil_name);
    ctrl(&mut app, 'c');
    assert_eq!(app.clip, "keep", "bidi filename is not copied");
    assert!(matches!(app.msg, Some((ref m, Tone::Bad)) if m.contains("formatting")), "{:?}", app.msg);

    // Paste cap rejects payloads over MAX_BYTES (16 MB).
    open_file(&mut app, "a.rs");
    let huge = "x".repeat(preview::MAX_BYTES as usize + 1);
    app.paste(&huge);
    assert_eq!(lines(&app), ["fn main() {}"], "oversized paste is rejected");
    assert!(matches!(app.msg, Some((ref m, Tone::Bad)) if m.contains("paste too large")), "{:?}", app.msg);

    // Undo history cap bounds memory while preserving the latest edit and dirty state.
    let mut buf = Buffer::new("init\n");
    let chunk = "a".repeat(8 * 1024 * 1024);
    for _ in 0..6 {
        buf.replace(Pos::new(0, 0), Pos::new(0, 0), &chunk, Kind::Other);
    }
    assert!(buf.dirty(), "buffer stays dirty after oldest undo entries evict");
    buf.undo();
    assert_eq!(buf.lines[0].len(), 5 * 8 * 1024 * 1024 + 4, "most recent large edit still undoes");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn speed_batch_fast_paths_match_semantics() {
    // Syntax ASCII byte scanner and state_after agree with multi-line states across languages.
    #[cfg(feature = "extras")]
    {
        let rs = ["fn main() { /*", "still comment */ let x = r#\"raw", "line\"#; // end", "Self::new()"];
        let rs_lines: Vec<String> = rs.iter().map(|s| s.to_string()).collect();
        let mut syn_seq = Syntax::new(std::path::Path::new("a.rs"));
        let mut syn_jump = Syntax::new(std::path::Path::new("a.rs"));
        let seq_last = (0..rs_lines.len()).map(|i| syn_seq.tokens(&rs_lines, i)).last().unwrap();
        let jump_last = syn_jump.tokens(&rs_lines, rs_lines.len() - 1);
        assert_eq!(seq_last, jump_last, "state_after matches full sequential lex");
        assert_eq!(seq_last[0], Token::Word, "Self is highlighted as a Rust keyword");
    }

    // Idle tick returns false when nothing changed on disk.
    let root = fixture("idle-tick");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    assert!(!app.tick(), "idle tick with no changes skips redraw");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn direct_renderer_diffs_cells_sgr_and_wide_glyph_overwrites() {
    let mut live = crate::term::LiveBackend::new(10, 2);
    // Frame 1: full repaint emits clear + colored text + wide emoji + trailing reset.
    let f1 = String::from_utf8(live.diff_frame(|frame| {
        let b = frame.buffer_mut();
        b.put_str(0, 0, 10, "hi", crate::term::Style::new().fg(BLUE).add_modifier(Modifier::REVERSED));
        b.put_str(0, 1, 10, "\u{26a0}\u{fe0f}Z", crate::term::Style::new().fg(TEXT));
    }))
    .unwrap();
    assert!(f1.starts_with("\x1b[?2026h\x1b[0m\x1b[2J"), "first frame starts synced and clears: {f1:?}");
    assert!(f1.ends_with("\x1b[0m\x1b[?2026l"), "resets style and ends DEC 2026 sync at frame end: {f1:?}");
    assert!(f1.contains("\x1b[7;38;2;137;180;250mhi"), "reversed blue SGR: {f1:?}");
    assert!(f1.contains("\u{26a0}\u{fe0f}\x1b[2;3HZ"), "explicit CUP after wide emoji (C6): {f1:?}");

    // Frame 2: identical content produces zero output bytes.
    let f2 = live.diff_frame(|frame| {
        let b = frame.buffer_mut();
        b.put_str(0, 0, 10, "hi", crate::term::Style::new().fg(BLUE).add_modifier(Modifier::REVERSED));
        b.put_str(0, 1, 10, "\u{26a0}\u{fe0f}Z", crate::term::Style::new().fg(TEXT));
    });
    assert!(f2.is_empty(), "unchanged frame emits no bytes: {f2:?}");

    // Frame 3: overwriting wide emoji with single-width 'a' emits 'a' and clears cell (1, 1) with a space.
    let f3 = String::from_utf8(live.diff_frame(|frame| {
        let b = frame.buffer_mut();
        b.put_str(0, 0, 10, "hi", crate::term::Style::new().fg(BLUE).add_modifier(Modifier::REVERSED));
        b.put_str(0, 1, 10, "a", crate::term::Style::new().fg(TEXT));
        b.put_str(2, 1, 10, "Z", crate::term::Style::new().fg(TEXT));
    }))
    .unwrap();
    assert!(f3.contains("\x1b[2;1H") && f3.contains("a") && !f3.contains("hi"), "only changed row updates: {f3:?}");
    assert!(f3.contains("\x1b[39m "), "former continuation cell is cleared to plain space: {f3:?}");

    // Defense-in-depth: raw control bytes passed to Buffer::put_str are replaced with U+FFFD, never raw ESC.
    let f4 = String::from_utf8(live.diff_frame(|frame| {
        frame.buffer_mut().put_str(0, 0, 10, "a\x1b[2Jb", crate::term::Style::new().fg(TEXT));
    }))
    .unwrap();
    assert!(!f4.contains("\x1b[2J") && f4.contains("a\u{fffd}\x1b[1;3H[2Jb"), "raw ESC sanitized in buffer: {f4:?}");

    // slow::key handles short non-ASCII paths without panicking on UTF-8 char boundaries.
    assert_eq!(crate::slow::key(std::path::Path::new("中")), PathBuf::from("中"));
    assert_eq!(crate::slow::key(std::path::Path::new("é")), PathBuf::from("é"));

    // Ctrl-V paste over 16 MB reports "paste too large" instead of being overwritten by paste_clip().
    {
        use crate::clip::{Clip, TEST};
        let root = fixture("sec-ctrlv-cap");
        let mut app = App::new(root.clone());
        open_file(&mut app, "a.rs");
        TEST.with(|t| *t.borrow_mut() = Clip::Text("x".repeat(preview::MAX_BYTES as usize + 1)));
        ctrl(&mut app, 'v');
        assert_eq!(lines(&app), ["fn main() {}"], "Ctrl-V oversized paste rejected");
        assert!(matches!(app.msg, Some((ref m, Tone::Bad)) if m.contains("paste too large")), "{:?}", app.msg);
        TEST.with(|t| *t.borrow_mut() = Clip::TooLarge);
        ctrl(&mut app, 'v');
        assert!(matches!(app.msg, Some((ref m, Tone::Bad)) if m.contains("paste too large")), "{:?}", app.msg);
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(feature = "git")]
#[test]
fn review_regressions_c1_c5_c8_c10_c14_c15_c16_c17() {
    // C1: Buffer::new gives distinct buf_id so reload never collides with an earlier edit_gen.
    let (b1, b2) = (Buffer::new("old\n"), Buffer::new("reloaded\n"));
    assert_ne!(b1.buf_id, b2.buf_id, "C1: reloaded buffer has unique buf_id");
    assert_eq!((b1.edit_gen, b2.edit_gen), (0, 0));

    // C8: VS16 emoji in filename does not push B43 git letter off a narrow 12-column tree.
    {
        let root = fixture("c8-emoji-git");
        let name = "\u{26a0}\u{fe0f}\u{26a0}\u{fe0f}abcdef.rs";
        fs::write(root.join(name), "x\n").unwrap();
        let mut app = App::new(root.clone());
        app.git.marks.insert(root.join(name), Mark::Changed);
        app.tree_width = 12;
        let terminal = draw_at(&mut app, 40, 8);
        let row_y = (1..7).find(|&y| screen_row(&terminal, y).contains('\u{26a0}')).unwrap();
        assert_eq!(terminal.backend().buffer()[(11, row_y)].symbol(), "M", "C8: B43 git letter stays visible");
        let _ = fs::remove_dir_all(&root);
    }

    // C10: A single oversized undo change (> 32 MiB) is evicted while keeping buffer dirty.
    {
        let mut buf = Buffer::new("init\n");
        let huge = "a".repeat(33 * 1024 * 1024);
        buf.replace(Pos::new(0, 0), Pos::new(0, 0), &huge, Kind::Other);
        assert!(buf.dirty(), "C10: buffer stays dirty after single oversized change evicted");
        let len_before = buf.lines[0].len();
        buf.undo();
        assert_eq!(buf.lines[0].len(), len_before, "C10: oversized undo entry was not retained");
    }

    // C15: ASCII shell vertical tab before `#` matches Unicode scanner comment recognition.
    #[cfg(feature = "extras")]
    {
        let line = "echo hi\x0b# 'not a string";
        let (toks_ascii, st_ascii) = syntax::line(Lang::Shell, line, State::Normal);
        let (toks_uni, st_uni) = syntax::line(Lang::Shell, &format!("{line}\u{00e9}"), State::Normal);
        assert_eq!(st_ascii, State::Normal, "C15: comment ends line without leaving Str state");
        assert_eq!(st_uni, State::Normal);
        assert_eq!(toks_ascii[8], Token::Comment, "C15: `#` after vertical tab starts shell comment");
        assert_eq!(toks_ascii[..], toks_uni[..toks_ascii.len()]);
    }

    // C16: Tree `loading` suffix stays unreversed on focused selected row and remains visible during F2.
    {
        let root = fixture("c16-suffix");
        let sub = root.join("b");
        let mut app = App::new(root.clone());
        hold(&sub);
        app.tree.sel = 1;
        press(&mut app, KeyCode::Right);
        let term = draw_at(&mut app, 60, 8);
        let b = term.backend().buffer();
        let lx = (0..30).find(|&x| b[(x, 2)].symbol() == "l" && b[(x + 1, 2)].symbol() == "o").unwrap();
        assert!(!b[(lx, 2)].modifier.contains(Modifier::REVERSED), "C16: loading suffix is not reversed");
        press(&mut app, KeyCode::F(2));
        let term2 = draw_at(&mut app, 60, 8);
        assert!(screen_row(&term2, 2).contains("loading"), "C16: loading suffix stays visible during F2");
        release(&sub);
        assert!(until(&mut app, |a| !a.tree.busy()));
        let _ = fs::remove_dir_all(&root);
    }

    // C17: wrap_plain_ascii matches general wrap() across varied ASCII strings and widths.
    for s in ["", "a", "abcde", "abcde ", " a    ", "ab   x", "a b c", "word ".repeat(20).as_str(), "abcdefghij k"] {
        let xs = text::columns(s);
        for w in [1, 2, 3, 4, 5, 7, 12, 80] {
            assert_eq!(text::wrap_plain_ascii(s.as_bytes(), w), text::wrap(s, &xs, w), "C17: {s:?} w={w}");
        }
    }

    // C5: Empty-prefix `core.worktree` pointing outside opened folder gets no git colors.
    {
        let outer = fixture("c5-worktree-out");
        let opened = fixture("c5-worktree-in");
        let _ = fs::remove_dir_all(opened.join(".git"));
        if git_ok(&opened, &["init", "-q"]) {
            let wt = outer.to_string_lossy().replace('\\', "/");
            assert!(git_ok(&opened, &["config", "core.worktree", &wt]));
            fs::write(outer.join("secret.txt"), "x\n").unwrap();
            let repo = frn_marks(&opened);
            assert!(repo.marks.is_empty(), "C5: external core.worktree with empty prefix gives no colors");
        }
        let _ = (fs::remove_dir_all(&outer), fs::remove_dir_all(&opened));
    }
}

#[test]
fn path_bar_right_accepts_hint_or_mirrors_left_and_down_drops_to_top_of_tree() {
    let root = fixture("bar-right-down");
    fs::create_dir_all(root.join("long_name")).unwrap();
    let mut app = App::new(root.clone());

    // Direct editing preserves the selection. Right at the end with no hint selects all, replacing the
    // old close-bar behavior; another Right collapses the cursor to the end, while Esc still closes and keeps selection.
    let file_row = app.tree.rows.iter().position(|r| r.name == "a.rs").unwrap();
    assert!(file_row > 0);
    app.tree.sel = file_row;
    ctrl(&mut app, 'l');
    assert!(app.bar.is_some());
    // Moving Left inside the bar and pressing Right once brings cursor back to end without selecting all yet.
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Right);
    assert!(app.bar.is_some() && app.bar.as_ref().unwrap().selection().is_none(), "first Right lands at end");
    // Fresh second Right at end selects all.
    press(&mut app, KeyCode::Right);
    assert!(app.bar.is_some() && app.bar.as_ref().unwrap().selected_text() == Some(bar_text(&app)));
    // Another Right collapses the cursor back to the end.
    press(&mut app, KeyCode::Right);
    assert!(app.bar.as_ref().unwrap().selection().is_none() && app.bar.as_ref().unwrap().at_end());
    press(&mut app, KeyCode::Esc);
    assert!(app.bar.is_none() && app.focus == Focus::Tree && app.tree.sel == file_row, "Esc closes and keeps sel");

    // Typing a partial folder name shows a dim hint; Right at the end accepts the hint and appends a separator.
    bar_type(&mut app, "lo");
    assert_eq!(app.bar.as_ref().unwrap().hint, "ng_name");
    press(&mut app, KeyCode::Right);
    let expected = "long_name/".to_string();
    assert_eq!(bar_text(&app), expected, "Right accepts dim completion hint");
    assert!(app.bar.as_ref().unwrap().hint.is_empty());

    // At the end of an edited path with no hint, a fresh Right selects all while keeping the edited text intact.
    press(&mut app, KeyCode::Right);
    assert!(app.bar.is_some() && bar_text(&app) == expected, "Right does not discard edited path");
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some(expected.as_str()));

    // Down in the path bar drops straight to row 0 of the tree, even if opened from further down or from Focus::Edit.
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.tree.sel, file_row, "Esc keeps previous tree selection");
    open_file(&mut app, "a.rs");
    assert_eq!(app.focus, Focus::Edit);
    app.tree.sel = file_row;
    ctrl(&mut app, 'l');
    assert!(app.bar.is_some());
    press(&mut app, KeyCode::Down);
    assert!(app.bar.is_none() && app.focus == Focus::Tree && app.tree.sel == 0 && app.tree.top == 0);

    // When row 0 is a file, Down updates the preview to that top file.
    let files_only = fixture("bar-down-file");
    let _ = (fs::remove_dir_all(files_only.join("A")), fs::remove_dir_all(files_only.join("b")));
    let mut app2 = App::new(files_only.clone());
    assert_eq!(app2.tree.rows[0].name, "a.rs");
    pick(&mut app2, "z.toml");
    assert_eq!(shown(&app2), "z.toml");
    ctrl(&mut app2, 'l');
    press(&mut app2, KeyCode::Down);
    assert_eq!((app2.tree.sel, shown(&app2).as_str()), (0, "a.rs"));
    let _ = (fs::remove_dir_all(&root), fs::remove_dir_all(&files_only));
}
