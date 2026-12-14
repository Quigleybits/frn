use super::*;

// Path bar & shared Bar selection, mouse routing, narrow Find priority, and CSI Ctrl+Shift+Left/Right modifiers.

#[cfg(feature = "extras")]
#[test]
fn path_bar_click_double_click_version_label_and_replacement() {
    let root = fixture("t3134-path");
    let deep = root.join("very_long_segment_alpha").join("very_long_segment_beta");
    fs::create_dir_all(&deep).unwrap();
    let mut app = App::new(deep.clone());
    draw_at(&mut app, 40, 12);
    let shown = pathbar::shown(&deep);
    assert!(shown.len() > 30);
    let ver_w = ui::VERSION.len() as u16;
    let path_w = 40u16.saturating_sub(ver_w + 1);

    // Clicking on the space or version label when closed never opens Path bar or changes focus.
    app.focus = Focus::Tree;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), path_w, 0);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), path_w, 0);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 39, 0);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 39, 0);
    assert!(app.bar.is_none() && app.focus == Focus::Tree, "version label click stays closed");

    // First single-click on closed long Path bar opens with scroll=0 and puts caret at exact clicked char.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 5, 0);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 5, 0);
    let bar = app.bar.as_ref().expect("path bar opened");
    assert_eq!((bar.cur, bar.scroll, bar.selection()), (5, 0, None));

    // Clicking version label while open dismisses Path bar without falling through to tree or editor.
    let sel_before = app.tree.sel;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), path_w, 0);
    assert!(app.bar.is_none() && app.focus == Focus::Tree && app.tree.sel == sel_before);
    // Clicking below row 0 while open also dismisses Path bar without falling through.
    ctrl(&mut app, 'l');
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 35, 2);
    assert!(app.bar.is_none() && app.focus == Focus::Tree && app.doc.is_none());

    // Double-click from closed state: click 1 opens, click 2 selects all; wobble drag & release do NOT shrink or copy.
    app.clip = "keep-clip".into();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 4, 0);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 4, 0);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 4, 0);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 6, 0);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 6, 0);
    let bar = app.bar.as_ref().unwrap();
    assert_eq!(bar.selected_text(), Some(shown.as_str()));
    assert_eq!(app.clip, "keep-clip", "mouse-up in Path bar never overwrites clipboard");

    // Paste replaces the full selection.
    app.paste("/tmp/pasted");
    assert_eq!((bar_text(&app), app.bar.as_ref().unwrap().selection()), ("/tmp/pasted", None));

    // Double-click from open state (with a dim completion hint) selects all and clears hint.
    press(&mut app, KeyCode::Esc);
    let mut app2 = App::new(root.clone());
    fs::create_dir_all(root.join("alpha")).unwrap();
    draw_at(&mut app2, 80, 12);
    bar_type(&mut app2, "al");
    assert_eq!(app2.bar.as_ref().unwrap().hint, "pha");
    app2.clip = "keep".into();
    mouse(&mut app2, MouseEventKind::Down(MouseButton::Left), 1, 0);
    mouse(&mut app2, MouseEventKind::Up(MouseButton::Left), 1, 0);
    mouse(&mut app2, MouseEventKind::Down(MouseButton::Left), 1, 0);
    mouse(&mut app2, MouseEventKind::Up(MouseButton::Left), 1, 0);
    assert_eq!(app2.bar.as_ref().unwrap().selected_text(), Some("al"));
    assert!(app2.bar.as_ref().unwrap().hint.is_empty(), "double-click clears dim hint");
    assert_eq!(app2.clip, "keep");

    // Typing, Backspace, and Delete each replace/remove the active selection cleanly.
    type_text(&mut app2, "z");
    assert_eq!((bar_text(&app2), app2.bar.as_ref().unwrap().selection()), ("z", None));
    ctrl(&mut app2, 'a');
    press(&mut app2, KeyCode::Backspace);
    assert_eq!(bar_text(&app2), "");
    type_text(&mut app2, "xyz");
    ctrl(&mut app2, 'a');
    press(&mut app2, KeyCode::Delete);
    assert_eq!(bar_text(&app2), "");
}

#[test]
fn bar_keyboard_selection_ctrl_shift_and_super_guard() {
    let root = fixture("t3134-keys");
    fs::create_dir_all(root.join("alpha")).unwrap();
    fs::write(root.join("ed.txt"), "one two three\n").unwrap();
    let mut app = App::new(root.clone());

    // Path bar: Shift+Home/End, Ctrl+A, Shift+Left/Right, Alt+Shift+Left/Right, Ctrl+Shift+Left/Right.
    bar_type(&mut app, "/home/dev/proj");
    app.key(KeyEvent::new(KeyCode::Home, KeyModifiers::SHIFT));
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("/home/dev/proj"));
    assert_eq!(app.bar.as_ref().unwrap().cur, 0);
    press(&mut app, KeyCode::Right); // plain Right collapses selection to right end
    assert_eq!((app.bar.as_ref().unwrap().cur, app.bar.as_ref().unwrap().selection()), (14, None));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT));
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("proj"));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT | KeyModifiers::SHIFT));
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("dev/proj"));
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL | KeyModifiers::SHIFT));
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("/proj"));
    press(&mut app, KeyCode::Left); // plain Left collapses selection to left end
    assert_eq!((app.bar.as_ref().unwrap().cur, app.bar.as_ref().unwrap().selection()), (9, None));
    app.key(KeyEvent::new(KeyCode::End, KeyModifiers::SHIFT));
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("/proj"));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("/pro"));

    // SUPER modifier never fires Ctrl/Alt shortcuts or mutates field text.
    app.clip = "untouched".into();
    app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::SUPER | KeyModifiers::CONTROL));
    app.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::SUPER | KeyModifiers::CONTROL));
    app.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::SUPER));
    app.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::SUPER));
    assert_eq!(
        (bar_text(&app), app.bar.as_ref().unwrap().selected_text(), app.clip.as_str()),
        ("/home/dev/proj", Some("/pro"), "untouched")
    );

    // Shift+Right at end never accepts a dim hint and never closes Path bar; Shift+Down does not drop to tree.
    bar_type(&mut app, "al");
    assert_eq!(app.bar.as_ref().unwrap().hint, "pha");
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
    assert_eq!((bar_text(&app), app.bar.as_ref().unwrap().hint.as_str()), ("al", "pha"));
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
    assert!(app.bar.is_some());
    // Tab clears selection while completing.
    ctrl(&mut app, 'a');
    assert!(app.bar.as_ref().unwrap().hint.is_empty());
    press(&mut app, KeyCode::Tab);
    assert_eq!((bar_text(&app), app.bar.as_ref().unwrap().selection()), ("alpha/", None));

    // Unedited root Path bar: fresh Shift+Right or plain Right at end with no selection selects all,
    // another Right collapses to end, and Esc closes the bar.
    press(&mut app, KeyCode::Esc);
    ctrl(&mut app, 'l');
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
    assert!(
        app.bar.is_some() && app.bar.as_ref().unwrap().selected_text() == Some(bar_text(&app)),
        "Shift+Right at end with no selection selects all in unedited Path bar"
    );
    press(&mut app, KeyCode::Right);
    assert!(app.bar.is_some() && app.bar.as_ref().unwrap().selection().is_none(), "plain Right collapses selection");
    press(&mut app, KeyCode::Right);
    assert!(
        app.bar.is_some() && app.bar.as_ref().unwrap().selected_text() == Some(bar_text(&app)),
        "second plain Right at end with no selection selects all"
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.bar.is_none(), "Esc closes Path bar");

    // Editor doc_key: Ctrl+Shift+Left/Right and Alt+Shift+Left/Right select by word, while plain Ctrl+Left/Right switches tree<->editor.
    open_file(&mut app, "ed.txt");
    draw_at(&mut app, 80, 12);
    press(&mut app, KeyCode::End);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT));
    let doc = app.doc.as_ref().unwrap();
    assert_eq!(doc.buf.selection().map(|(a, b)| doc.buf.slice(a, b)), Some("three".into()));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT | KeyModifiers::SHIFT));
    let doc = app.doc.as_ref().unwrap();
    assert_eq!(doc.buf.selection().map(|(a, b)| doc.buf.slice(a, b)), Some("two three".into()));
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL | KeyModifiers::SHIFT));
    let doc = app.doc.as_ref().unwrap();
    assert_eq!(doc.buf.selection().map(|(a, b)| doc.buf.slice(a, b)), Some(" three".into()));
    // Plain Ctrl+Left still returns to tree; Ctrl+Shift+Right in tree does NOT rename; plain Ctrl+Right returns to editor.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!(app.focus, Focus::Tree);
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL | KeyModifiers::SHIFT));
    assert!(app.naming.is_none() && app.focus == Focus::Tree);
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert_eq!(app.focus, Focus::Edit);

    // Rename: Shift+Up/Down do not commit & step; Ctrl+Shift+Left selects word; plain Ctrl+Right commits & edits.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::F(2));
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
    assert!(app.naming.is_some());
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT));
    assert_eq!(app.naming.as_ref().unwrap().1.selected_text(), Some("rs"));
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert!(app.naming.is_none() && app.focus == Focus::Edit);
}

#[test]
fn legacy_vt_and_csi_u_selection_keys_routed_to_app() {
    let root = fixture("t3134-vt");
    fs::write(root.join("words.txt"), "alpha beta gamma\n").unwrap();
    let mut app = App::new(root.clone());
    let feed = |app: &mut App, seq: &[u8]| {
        let mut p = crate::input::VtParser::new(1024);
        p.feed(seq, Instant::now());
        let Some(crate::input::InputEvent::Key(k)) = p.next_event() else { panic!("no key for {seq:?}") };
        app.key(k);
    };

    // Path bar: legacy VT and CSI-u for Shift+Home, Shift+End, Ctrl+Shift+Left/Right, Alt+Shift+Left/Right.
    for (sh_home, sh_end, cs_left, cs_right, as_left, as_right) in [
        (
            b"\x1b[1;2H".as_slice(),
            b"\x1b[1;2F".as_slice(),
            b"\x1b[1;6D".as_slice(),
            b"\x1b[1;6C".as_slice(),
            b"\x1b[1;4D".as_slice(),
            b"\x1b[1;4C".as_slice(),
        ),
        (b"\x1b[57423;2u", b"\x1b[57424;2u", b"\x1b[57417;6u", b"\x1b[57418;6u", b"\x1b[57417;4u", b"\x1b[57418;4u"),
    ] {
        bar_type(&mut app, "foo/bar/baz");
        feed(&mut app, sh_home);
        assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("foo/bar/baz"));
        press(&mut app, KeyCode::Left);
        feed(&mut app, sh_end);
        assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("foo/bar/baz"));
        press(&mut app, KeyCode::Right);
        feed(&mut app, cs_left);
        assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("baz"));
        feed(&mut app, as_left);
        assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("bar/baz"));
        feed(&mut app, cs_right);
        assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("/baz"));
        feed(&mut app, as_right);
        assert_eq!(app.bar.as_ref().unwrap().selected_text(), None);
        press(&mut app, KeyCode::Esc);
    }

    // Editor doc_key: both legacy VT and CSI-u Ctrl+Shift+Left/Right and Alt+Shift+Left/Right.
    open_file(&mut app, "words.txt");
    draw_at(&mut app, 80, 12);
    for (cs_left, cs_right, as_left) in [
        (b"\x1b[1;6D".as_slice(), b"\x1b[1;6C".as_slice(), b"\x1b[1;4D".as_slice()),
        (b"\x1b[57417;6u", b"\x1b[57418;6u", b"\x1b[57417;4u"),
    ] {
        press(&mut app, KeyCode::End);
        feed(&mut app, cs_left);
        let d = app.doc.as_ref().unwrap();
        assert_eq!(d.buf.selection().map(|(a, b)| d.buf.slice(a, b)), Some("gamma".into()));
        feed(&mut app, as_left);
        let d = app.doc.as_ref().unwrap();
        assert_eq!(d.buf.selection().map(|(a, b)| d.buf.slice(a, b)), Some("beta gamma".into()));
        feed(&mut app, cs_right);
        let d = app.doc.as_ref().unwrap();
        assert_eq!(d.buf.selection().map(|(a, b)| d.buf.slice(a, b)), Some(" gamma".into()));
        press(&mut app, KeyCode::Esc);
    }
}

#[cfg(feature = "git-write")]
#[test]
fn copy_cut_paste_across_all_six_bar_fields() {
    use crate::clip::{Clip, TEST};
    let set_clip = |c: Clip| TEST.with(|t| *t.borrow_mut() = c);
    let root = fixture("t3134-six");
    fs::write(root.join("doc.txt"), "hello world\nhello again\n").unwrap();
    let mut app = App::new(root.clone());

    // 1. Path bar selection, whole-path fallback, character checks, cut and paste.
    bar_type(&mut app, "/tmp/demo");
    ctrl(&mut app, 'c'); // no selection -> whole path
    assert_eq!((app.clip.as_str(), &app.msg), ("/tmp/demo", &Some(("demo path copied".into(), Tone::Copied(4)))));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT));
    ctrl(&mut app, 'c'); // selection -> "copied"
    assert_eq!((app.clip.as_str(), &app.msg), ("demo", &copied()));
    ctrl(&mut app, 'x'); // cut -> deletes selection, no status notice
    assert_eq!((bar_text(&app), app.clip.as_str(), &app.msg), ("/tmp/", "demo", &None));
    // Ctrl+C and Ctrl+X must leave both the clipboard and text alone for an invalid selection.
    app.bar.as_mut().unwrap().set("/tmp/a\nb".into());
    app.bar.as_mut().unwrap().set_selection(5, 8);
    app.clip = "safe".into();
    ctrl(&mut app, 'c');
    assert_eq!(app.clip, "safe");
    assert!(matches!(app.msg, Some((_, Tone::Bad))));
    ctrl(&mut app, 'x');
    assert_eq!((bar_text(&app), app.clip.as_str()), ("/tmp/a\nb", "safe"), "S5 Ctrl+X preserves text");
    assert!(matches!(app.msg, Some((_, Tone::Bad))));
    // An empty paste or one with only controls keeps the selection. Pasting text replaces it.
    app.paste("");
    app.paste("\n\r\t\x1b");
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("a\nb"));
    set_clip(Clip::Text("ok".into()));
    ctrl(&mut app, 'v');
    assert_eq!(bar_text(&app), "/tmp/ok");
    press(&mut app, KeyCode::Esc);

    // Check copying with and without a selection, pasting only controls, replacing a selection and cutting.
    let check_field = |app: &mut App, get: fn(&App) -> &pathbar::Bar, label: &str| {
        app.clip = "prev".into();
        ctrl(app, 'c');
        assert_eq!(app.clip, "prev", "{label}: Ctrl+C without selection is a no-op");
        app.key(KeyEvent::new(KeyCode::Home, KeyModifiers::SHIFT));
        let whole = get(app).text().to_string();
        ctrl(app, 'c');
        assert_eq!((app.clip.as_str(), &app.msg), (whole.as_str(), &copied()), "{label}: Ctrl+C copies selection");
        // Empty and control-only pastes preserve active selection.
        app.paste("");
        app.paste("\r\n\t\x07");
        assert_eq!(get(app).selected_text(), Some(whole.as_str()), "{label}: X8 paste preserves selection");
        set_clip(Clip::Text("\n\t".into()));
        ctrl(app, 'v');
        assert_eq!(get(app).selected_text(), Some(whole.as_str()), "{label}: X8 Ctrl+V preserves selection");
        // Real Ctrl+V replaces selection; Ctrl+A + Ctrl+X cuts it.
        set_clip(Clip::Text("rep".into()));
        ctrl(app, 'v');
        assert_eq!((get(app).text(), get(app).selection()), ("rep", None), "{label}: Ctrl+V replaces selection");
        ctrl(app, 'a');
        ctrl(app, 'x');
        assert_eq!((get(app).text(), app.clip.as_str(), &app.msg), ("", "rep", &None), "{label}: Ctrl+X cuts");
    };

    // 2. Rename (F2)
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::F(2));
    check_field(&mut app, |a| &a.naming.as_ref().unwrap().1, "Rename");
    press(&mut app, KeyCode::Esc);

    // 3. New (Ctrl+N)
    ctrl(&mut app, 'n');
    type_text(&mut app, "fresh.rs");
    check_field(&mut app, |a| &a.naming.as_ref().unwrap().1, "New");
    press(&mut app, KeyCode::Esc);

    // 4. Find (Ctrl+F)
    open_file(&mut app, "doc.txt");
    ctrl(&mut app, 'f');
    type_text(&mut app, "hello");
    check_field(&mut app, |a| &a.seek.as_ref().unwrap().1, "Find");
    press(&mut app, KeyCode::Esc);

    // 5. Go to Line (Ctrl+G)
    ctrl(&mut app, 'g');
    type_text(&mut app, "12");
    check_field(&mut app, |a| &a.seek.as_ref().unwrap().1, "Line");
    press(&mut app, KeyCode::Esc);

    // 6. Commit (Alt+C)
    app.git.source = Some(git::Source::default());
    app.key(G3A_ALT_C);
    app.commit.as_mut().unwrap().step = 2;
    check_field(&mut app, |a| &a.commit.as_ref().unwrap().field, "Commit");
    press(&mut app, KeyCode::Esc);
    set_clip(Clip::Unreadable);
}

#[cfg(all(feature = "git-write", feature = "extras"))]
#[test]
fn mouse_ownership_across_rename_new_find_line_commit_and_word_drag() {
    let root = fixture("t3134-mouse");
    fs::write(root.join("sample.txt"), "hello world\nsecond line\n").unwrap();
    let mut app = App::new(root.clone());
    draw_at(&mut app, 80, 12);

    // 1. Rename: headless click (before draw) + double-click (word) + triple-click (all) + drag never dismiss or copy.
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::F(2));
    let ren_y = 1 + (app.tree.sel - app.tree.top) as u16;
    app.clip = "keep".into();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, ren_y); // headless before draw!
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 5, ren_y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 5, ren_y);
    assert!(app.naming.is_some(), "drag inside Rename keeps Rename open");
    assert_eq!((app.naming.as_ref().unwrap().1.selected_text(), app.clip.as_str()), (Some("a.r"), "keep"));
    draw_at(&mut app, 80, 12);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 4, ren_y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 4, ren_y);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 4, ren_y); // double-click -> word "rs"
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 4, ren_y);
    assert_eq!((app.naming.as_ref().unwrap().1.selected_text(), app.clip.as_str()), (Some("rs"), "keep"));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 4, ren_y); // triple-click -> all "a.rs"
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 4, ren_y);
    assert_eq!((app.naming.as_ref().unwrap().1.selected_text(), app.clip.as_str()), (Some("a.rs"), "keep"));
    // Clicking outside Rename dismisses it and selects the clicked tree row.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, 1);
    assert!(app.naming.is_none() && app.tree.sel == 0);

    // 2. New (Ctrl+N): click, double-click (word), triple-click (all), drag inside rect never dismiss or copy.
    ctrl(&mut app, 'n');
    type_text(&mut app, "foo_bar.rs");
    draw_at(&mut app, 80, 12);
    let new_r = app.field_rect.expect("New field rect recorded");
    assert_eq!(new_r.kind, app::FieldKind::New);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), new_r.x + 1, new_r.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), new_r.x + 1, new_r.y);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), new_r.x + 1, new_r.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), new_r.x + 1, new_r.y);
    assert_eq!((app.naming.as_ref().unwrap().1.selected_text(), app.clip.as_str()), (Some("foo_bar"), "keep"));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), new_r.x + 1, new_r.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), new_r.x + 1, new_r.y);
    assert_eq!(app.naming.as_ref().unwrap().1.selected_text(), Some("foo_bar.rs"));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, 2); // outside dismisses
    assert!(app.naming.is_none());

    // 3. Find & Go to Line: click, double-click, triple-click, drag inside rendered rect keep field open and don't copy.
    open_file(&mut app, "sample.txt");
    ctrl(&mut app, 'f');
    type_text(&mut app, "hello world");
    draw_at(&mut app, 80, 12);
    let sr = app.field_rect.expect("Find rect recorded");
    assert_eq!(sr.kind, app::FieldKind::Seek);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), sr.x + 1, sr.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), sr.x + 1, sr.y);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), sr.x + 1, sr.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), sr.x + 1, sr.y);
    assert!(app.seek.is_some());
    assert_eq!((app.seek.as_ref().unwrap().1.selected_text(), app.clip.as_str()), (Some("hello"), "keep"));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), sr.x + 1, sr.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), sr.x + 1, sr.y);
    assert_eq!(app.seek.as_ref().unwrap().1.selected_text(), Some("hello world"));
    // Clicking outside Find (in editor text) dismisses Find and positions editor cursor.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 34, 1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 34, 1);
    assert!(app.seek.is_none() && app.focus == Focus::Edit);

    // Go to Line click/drag
    ctrl(&mut app, 'g');
    type_text(&mut app, "2:3");
    draw_at(&mut app, 80, 12);
    let lr = app.field_rect.expect("Line rect recorded");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), lr.x, lr.y);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), lr.x + 2, lr.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), lr.x + 2, lr.y);
    assert_eq!((app.seek.as_ref().unwrap().1.selected_text(), app.clip.as_str()), (Some("2:"), "keep"));
    press(&mut app, KeyCode::Esc);

    // 4. Commit: clicks inside field own gesture; clicks outside (row 0, tree, editor) NEVER fall through!
    app.git.source = Some(git::Source::default());
    app.key(G3A_ALT_C);
    app.commit.as_mut().unwrap().step = 2;
    draw_at(&mut app, 80, 12);
    let cr = app.field_rect.expect("Commit rect recorded");
    assert_eq!((cr.kind, cr.y, cr.x, cr.max_x), (app::FieldKind::Commit, 10, app.tree_w() + 1, 80));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), cr.x + 1, cr.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), cr.x + 1, cr.y);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), cr.x + 1, cr.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), cr.x + 1, cr.y);
    assert_eq!((app.commit.as_ref().unwrap().field.selected_text(), app.clip.as_str()), (Some("Edit"), "keep"));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), cr.x + 1, cr.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), cr.x + 1, cr.y);
    assert_eq!(app.commit.as_ref().unwrap().field.selected_text(), Some("Edit sample.txt"));
    // Clicks outside Commit field (row 0, tree, editor area) must not open Path bar or move tree/editor cursor.
    let doc_cur = cur(&app);
    let tree_sel = app.tree.sel;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 4, 0);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, 2);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 40, 2);
    assert!(app.commit.is_some() && app.bar.is_none() && app.tree.sel == tree_sel && cur(&app) == doc_cur);
    press(&mut app, KeyCode::Esc);

    // 5. Editor AND F1 help still copy on mouse release and clear highlight.
    let term = draw_at(&mut app, 80, 12);
    let _ = term;
    app.clip.clear();
    let tx = app.layout.x;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), tx, 1);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), tx + 5, 1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), tx + 5, 1);
    assert_eq!((app.clip.as_str(), app.doc.as_ref().unwrap().buf.selection()), ("hello", None));
    press(&mut app, KeyCode::F(1));
    draw_at(&mut app, 120, 24);
    app.clip.clear();
    let hx = app.tree_w() + 1;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), hx, 1);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), hx + 4, 1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), hx + 4, 1);
    assert!(!app.clip.is_empty() && app.help_sel.is_none(), "F1 help still copies on release and clears highlight");
}

#[cfg(feature = "extras")]
#[test]
fn narrow_find_priority_and_caret_moves_keep_match() {
    let root = fixture("t3134-find");
    fs::write(root.join("very_long_file_name.rs"), "foo one\nfoo two\nfoo three\n").unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "very_long_file_name.rs");
    ctrl(&mut app, 'f');
    type_text(&mut app, "foo");

    // Advance to match #2 of 3; caret moves, selections, Ctrl+C, and control-only paste MUST NOT restart search!
    press(&mut app, KeyCode::Enter);
    let at_of = |app: &App| match &app.seek {
        Some((Seek::Find { at, .. }, _)) => *at,
        _ => panic!("expected Find"),
    };
    assert_eq!(at_of(&app), 1);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::End);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT));
    ctrl(&mut app, 'a');
    ctrl(&mut app, 'c');
    app.paste("\n\t");
    assert_eq!(at_of(&app), 1, "caret/selection/copy/no-op paste must keep match #2 of 3");
    press(&mut app, KeyCode::Right); // collapse selection back to end

    // Narrow terminals: 40 columns and 60 columns keep `find: foo` + caret + counter visible and clickable!
    for width in [40u16, 60u16] {
        let term = draw_at(&mut app, width, 10);
        let pane_x = app.tree_w() + 1;
        let b = term.backend().buffer();
        let pane: String = (pane_x..width).map(|x| b[(x, 9)].symbol()).collect();
        assert!(pane.contains("find: foo"), "width {width}: missing query in {pane:?}");
        assert!(pane.contains("2 of 3") || pane.contains("2/3"), "width {width}: missing match count in {pane:?}");
        assert!(
            (pane_x..width).any(|x| b[(x, 9)].modifier.contains(Modifier::REVERSED)),
            "width {width}: caret visible"
        );
        let r = app.field_rect.expect("Find rect recorded");
        assert_eq!((r.kind, r.y), (app::FieldKind::Seek, 9));
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), r.x + 1, r.y);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), r.x + 1, r.y);
        assert!(app.seek.is_some() && app.seek.as_ref().unwrap().1.cur == 1, "width {width}: clickable at col 1");
        assert_eq!(at_of(&app), 1, "width {width}: clicking inside Find keeps match #2");
        press(&mut app, KeyCode::End);
    }

    // F1 help concisely documents the selection keys and path-bar double-click.
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::F(1));
    let term = draw_at(&mut app, 140, 120);
    let all: String = (1..119).map(|y| screen_row(&term, y)).collect();
    for want in ["Ctrl-Shift-Left/Right", "Shift-Home/End", "double click selects the full path"] {
        assert!(all.contains(want), "missing {want:?} in F1 help");
    }
}

#[cfg(feature = "extras")]
#[test]
fn unicode_grapheme_viewport_drag_clamping_and_theme_styles() {
    // 1. Grapheme cluster stepping, deletion, word_at, and defensive clamping on direct field mutation.
    let mut bar = pathbar::Bar::new("ae\u{0301}漢⚠\u{fe0f}b".into());
    // Clusters: "a"(0..1), "e\u{0301}"(1..3), "漢"(3..4), "⚠\u{fe0f}"(4..6), "b"(6..7).
    assert_eq!(bar.cur, 7);
    assert!(bar.edit_key(KeyCode::Left, false, false, false)); // -> 6 ("b")
    assert_eq!(bar.cur, 6);
    assert!(bar.edit_key(KeyCode::Left, false, false, false)); // -> 4 ("⚠\u{fe0f}")
    assert_eq!(bar.cur, 4);
    assert!(bar.edit_key(KeyCode::Left, false, false, false)); // -> 3 ("漢")
    assert_eq!(bar.cur, 3);
    assert!(bar.edit_key(KeyCode::Left, false, false, false)); // -> 1 ("e\u{0301}")
    assert_eq!(bar.cur, 1);
    assert!(bar.edit_key(KeyCode::Delete, false, false, false)); // deletes whole "e\u{0301}" cluster
    assert_eq!((bar.text(), bar.cur), ("a漢⚠\u{fe0f}b", 1));
    assert!(bar.edit_key(KeyCode::Right, false, false, false)); // -> 2 ("⚠\u{fe0f}")
    assert!(bar.edit_key(KeyCode::Right, false, false, false)); // -> 4 ("b")
    assert!(bar.edit_key(KeyCode::Backspace, false, false, false)); // deletes whole "⚠\u{fe0f}" cluster
    assert_eq!((bar.text(), bar.cur), ("a漢b", 2));
    // Direct out-of-bounds / mid-cluster mutations never panic.
    let mut dirty = pathbar::Bar::new("e\u{0301}x/漢".into());
    (dirty.cur, dirty.anchor, dirty.scroll) = (999, Some(1), 500);
    dirty.sync_scroll(1);
    assert!(dirty.cur <= dirty.len_chars() && dirty.scroll <= dirty.len_chars());
    assert_eq!(dirty.word_at(1), (0, 3), "mid-cluster word_at snaps to whole grapheme word");

    // 2. Scrolled Unicode viewport: draw <-> click <-> edge-drag nudging never splits a cluster.
    let root = fixture("t3134-uni");
    let mut app = App::new(root.clone());
    ctrl(&mut app, 'l');
    // Text width: a(1) + é(1) + 漢(2) + 漢(2) + ⚠(2) + b(1) + c(1) + d(1) = 11 cells; open with exact path_w=5.
    let uni = "ae\u{0301}漢漢⚠\u{fe0f}bcd".to_string();
    *app.bar.as_mut().unwrap() = pathbar::Bar::new(uni.clone());
    app.bar.as_mut().unwrap().move_to(0, false);
    let w = (ui::VERSION.len() + 6) as u16; // VERSION + 1 space + 5 path cells
    let term = draw_at(&mut app, w, 8);
    let rect = app.field_rect.expect("path rect");
    assert_eq!(rect.max_x - rect.x, 5);
    // Row 0 at scroll=0 fits: 'a'(0), 'é'(1), '漢'(2..4), leaving 1 cell (next '漢' width 2 doesn't fit).
    let b = term.backend().buffer();
    assert_eq!((b[(0, 0)].symbol(), b[(1, 0)].symbol(), b[(2, 0)].symbol()), ("a", "e\u{0301}", "漢"));
    // Clicking right half of wide '漢' (col 3) lands on start of '漢' (char idx 3), never splitting it.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 3, 0);
    assert_eq!(app.bar.as_ref().unwrap().cur, 3);
    // Dragging past right edge nudges scroll forward across wide/emoji clusters without splitting.
    for _ in 0..6 {
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), rect.max_x, 0);
    }
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), rect.max_x, 0);
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("漢漢⚠\u{fe0f}bcd"));
    assert!(app.bar.as_ref().unwrap().scroll > 0);
    // Dragging at physical left edge (col 0) from scrolled position nudges scroll all the way back to start.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), rect.x + 1, 0);
    for _ in 0..10 {
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 0, 0);
    }
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 0, 0);
    assert_eq!(app.bar.as_ref().unwrap().scroll, 0, "physical col-0 drag scrolls back to 0");
    assert_eq!(app.bar.as_ref().unwrap().cur, 0, "physical col-0 drag selects to start");
    let mut scrolled = pathbar::Bar::new(uni);
    scrolled.sync_scroll(5);
    assert!(scrolled.scroll > 0);
    let nudged = scrolled.hit(5, 2, 5, 10, 40, true);
    assert!(nudged < scrolled.scroll, "left-edge drag nudges left by 1 cluster");

    // 3. All 4 styles (unselected, selected, caret, hint) are pairwise distinct across Mocha, ANSI-16, and Mono.
    for theme in [ui::Theme::Mocha, ui::Theme::Ansi, ui::Theme::Mono] {
        let styles = ui::field_styles_for(theme);
        for i in 0..4 {
            for j in (i + 1)..4 {
                assert_ne!(styles[i], styles[j], "{theme:?}: styles[{i}] vs styles[{j}]");
            }
        }
        assert!(styles[1].modifier.contains(Modifier::REVERSED) && !styles[1].modifier.contains(Modifier::BOLD));
        assert!(styles[2].modifier.contains(Modifier::REVERSED | Modifier::BOLD));
        assert!(styles[3].modifier.contains(Modifier::DIM), "{theme:?}: hint uses Modifier::DIM");
    }
    // Verify rendered cells in Path bar show distinct unselected, selected, and caret styles.
    *app.bar.as_mut().unwrap() = pathbar::Bar::new("abcd".into());
    app.bar.as_mut().unwrap().move_to(3, false);
    app.bar.as_mut().unwrap().move_to(1, true); // cur=1 ('b' caret), sel=(1..3) ('c' selected), 'a','d' unselected
    let term = draw_at(&mut app, 40, 8);
    let buf = term.backend().buffer();
    assert_eq!((buf[(0, 0)].fg, buf[(0, 0)].modifier), (TEXT, Modifier::EMPTY), "'a' unselected");
    assert_eq!((buf[(1, 0)].fg, buf[(1, 0)].modifier), (BLUE, Modifier::REVERSED | Modifier::BOLD), "'b' caret");
    assert_eq!((buf[(2, 0)].fg, buf[(2, 0)].modifier), (TEXT, Modifier::REVERSED), "'c' selected");
    assert_eq!((buf[(3, 0)].fg, buf[(3, 0)].modifier), (TEXT, Modifier::EMPTY), "'d' unselected");
}

#[cfg(all(feature = "git-write", feature = "extras"))]
#[test]
fn commit_plain_enter_height3_and_physical_right_edge_drag() {
    let root = fixture("t3134-r1-commit");
    fs::write(root.join("a.txt"), "hello\n").unwrap();
    let mut app = App::new(root.clone());
    app.git.source = Some(git::Source::default());
    app.key(G3A_ALT_C);
    app.commit.as_mut().unwrap().step = 2;

    // modified Enter (Shift/Ctrl/Alt) NEVER submits Commit; only fresh plain Enter does.
    for mods in [KeyModifiers::SHIFT, KeyModifiers::CONTROL, KeyModifiers::ALT] {
        app.key(KeyEvent::new(KeyCode::Enter, mods));
        assert_eq!(app.commit.as_ref().unwrap().step, 2, "Enter with {mods:?} must not submit commit");
    }

    // at terminal height 3, Commit message field is not drawn and clicks cannot target it.
    draw_at(&mut app, 80, 3);
    assert!(app.field_rect.is_none(), "height 3 does not record Commit field_rect");
    let before_cur = app.commit.as_ref().unwrap().field.cur;
    let cx = app.tree_w() + 2;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), cx, 1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), cx, 1);
    assert_eq!(app.commit.as_ref().unwrap().field.cur, before_cur, "click at height 3 ignores undrawn Commit field");

    // at height >= 4 in a 40-col terminal, Commit ends at physical right boundary (term_w == 40);
    // repeated drags at col == 39 scroll through the full hidden tail including the final character.
    let long = "0123456789abcdefghijklmnopqrstuvwxyz";
    app.commit.as_mut().unwrap().field = pathbar::Bar::new(long.into());
    app.commit.as_mut().unwrap().field.move_to(0, false);
    draw_at(&mut app, 40, 8);
    let crect = app.field_rect.expect("Commit rect drawn at height 8");
    assert_eq!((crect.kind, crect.max_x), (app::FieldKind::Commit, 40));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), crect.x + 2, crect.y);
    for _ in 0..30 {
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 39, crect.y);
    }
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 39, crect.y);
    assert_eq!(app.commit.as_ref().unwrap().field.selected_text(), Some(&long[2..]));

    // Fresh plain Enter DOES advance step from 2 to 3.
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.commit.as_ref().unwrap().step, 3, "fresh plain Enter submits commit");
}

#[cfg(feature = "extras")]
#[test]
fn paste_click_reset_single_field_invariant_and_global_super_guard() {
    let root = fixture("t3134-r1-invariants");
    fs::write(root.join("a.txt"), "hello world\n").unwrap();
    fs::write(root.join("b.txt"), "second\n").unwrap();
    let mut app = App::new(root.clone());
    draw_at(&mut app, 80, 12);

    // bracketed paste resets bar click count so an immediate click starts at 1 (not triple-click).
    ctrl(&mut app, 'n');
    type_text(&mut app, "hello world");
    draw_at(&mut app, 80, 12);
    let nrect = app.field_rect.expect("New rect");
    let x = nrect.x + 1;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, nrect.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, nrect.y);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, nrect.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, nrect.y);
    assert_eq!(app.naming.as_ref().unwrap().1.selected_text(), Some("hello"));
    app.paste("abc");
    assert_eq!(app.naming.as_ref().unwrap().1.text(), "abc world");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, nrect.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, nrect.y);
    assert_eq!(app.naming.as_ref().unwrap().1.selected_text(), None, "click after paste must not triple-click");
    type_text(&mut app, "Z");
    assert_eq!(app.naming.as_ref().unwrap().1.text(), "aZbc world");

    // wheel scroll up on tree top NEVER opens Path while New is open.
    assert_eq!(app.tree.sel, 0);
    mouse(&mut app, MouseEventKind::ScrollUp, 2, 2);
    assert!(app.bar.is_none() && app.naming.is_some(), "wheel up over tree must not open Path alongside New");
    type_text(&mut app, "X");
    assert_eq!(app.naming.as_ref().unwrap().1.text(), "aZXbc world");
    press(&mut app, KeyCode::Esc);

    // wheel scroll up over tree NEVER opens Path while Find is open.
    open_file(&mut app, "a.txt");
    ctrl(&mut app, 'f');
    mouse(&mut app, MouseEventKind::ScrollUp, 2, 2);
    assert!(app.bar.is_none() && app.seek.is_some(), "wheel up over tree must not open Path alongside Find");
    press(&mut app, KeyCode::Esc);

    // slow-open Replay::Seek never opens Find if Path bar opened before the file finished loading.
    app.doc = None;
    app.focus = Focus::Tree;
    let b = root.join("b.txt");
    pick(&mut app, "b.txt");
    hold(&b);
    ctrl(&mut app, 'f'); // starts slow open and queues Replay::Seek(true)
    assert_eq!(app.opening.as_ref(), Some(&b));
    ctrl(&mut app, 'l'); // opens Path bar -> cancels Replay::Seek
    assert!(app.bar.is_some());
    release(&b);
    assert!(until(&mut app, |a| a.opening.is_none()));
    assert!(app.bar.is_some() && app.seek.is_none(), "Path open must prevent Replay::Seek from opening Find");

    // KeyModifiers::SUPER is blocked globally before Help, Quit, Prompt, fields, tree filter, and editor.
    app.key(KeyEvent::new(KeyCode::F(1), KeyModifiers::SUPER));
    assert!(app.help.is_none(), "Super+F1 from Path must not open Help");
    app.key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::SUPER | KeyModifiers::ALT));
    assert!(app.help.is_none(), "Super+Alt+H must not open Help");
    app.key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::SUPER | KeyModifiers::CONTROL));
    assert!(!app.quit, "Super+Ctrl+Q must not quit");
    press(&mut app, KeyCode::Esc);
    app.focus = Focus::Tree;
    app.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::SUPER));
    assert!(app.tree.filter.is_empty(), "Super+X must not type into tree filter");
    app.key(KeyEvent::new(KeyCode::F(1), KeyModifiers::SUPER));
    assert!(app.help.is_none(), "Super+F1 from tree must not open Help");
}

#[cfg(feature = "extras")]
#[test]
fn grapheme_insert_selection_crlf_zero_width_hit_and_long_unicode_perf() {
    // insert snaps caret FORWARD across newly formed grapheme cluster (ZWJ emoji & base+combining).
    let mut zwj = pathbar::Bar::new("👩🔬".into());
    zwj.move_to(1, false);
    zwj.insert("\u{200d}");
    assert_eq!(zwj.cur, 3, "ZWJ join advances caret to end of joined cluster");
    zwj.insert("!");
    assert_eq!(zwj.text(), "👩\u{200d}🔬!");

    let mut comb = pathbar::Bar::new("\u{0301}x".into());
    comb.move_to(0, false);
    comb.insert("e");
    assert_eq!(comb.cur, 2, "base before combining mark advances caret past combined cluster");
    comb.insert("b");
    assert_eq!(comb.text(), "e\u{0301}bx");

    // selection and deletion snap endpoints to grapheme boundaries and never split a cluster.
    let mut split = pathbar::Bar::new("e\u{0301}x".into());
    split.set_selection(1, 2);
    assert_eq!(split.selection(), Some((0, 2)), "set_selection snaps mid-cluster start");
    assert!(split.delete_selection());
    assert_eq!(split.text(), "x", "delete_selection removes whole grapheme cluster");
    let mut direct = pathbar::Bar::new("e\u{0301}x".into());
    (direct.anchor, direct.cur) = (Some(1), 2);
    assert_eq!(direct.selection(), Some((0, 2)));
    assert!(direct.delete_selection() && direct.text() == "x");

    // ASCII CRLF behaves as one grapheme cluster on move and delete.
    let mut crlf = pathbar::Bar::new("a\r\nb".into());
    assert_eq!(crlf.cur, 4);
    crlf.edit_key(KeyCode::Left, false, false, false);
    assert_eq!(crlf.cur, 3);
    crlf.edit_key(KeyCode::Left, false, false, false);
    assert_eq!(crlf.cur, 1, "Left steps over CRLF as one cluster");
    crlf.edit_key(KeyCode::Right, false, false, false);
    assert_eq!(crlf.cur, 3, "Right steps over CRLF as one cluster");
    crlf.edit_key(KeyCode::Backspace, false, false, false);
    assert_eq!((crlf.text(), crlf.cur), ("ab", 1), "Backspace deletes whole CRLF cluster");

    // zero-width leading combining mark with caret (1 cell) matches mouse hit-testing on 'a'.
    let root = fixture("t3134-r1-zw");
    let mut app = App::new(root.clone());
    ctrl(&mut app, 'l');
    *app.bar.as_mut().unwrap() = pathbar::Bar::new("\u{0301}ab".into());
    press(&mut app, KeyCode::Home);
    let term = draw_at(&mut app, 40, 8);
    let b = term.backend().buffer();
    assert_eq!((b[(0, 0)].symbol(), b[(1, 0)].symbol(), b[(2, 0)].symbol()), (" ", "a", "b"));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 1, 0);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 1, 0);
    assert_eq!(app.bar.as_ref().unwrap().cur, 1, "clicking displayed 'a' lands before 'a'");
    type_text(&mut app, "Z");
    assert_eq!(bar_text(&app), "\u{0301}Zab");

    // 200,000-char Unicode field stays O(width) / zero per-grapheme alloc and fast (< 50 ms even in debug).
    let mut huge = "a".repeat(100_000);
    huge.push('é');
    huge.push_str(&"b".repeat(99_999));
    let mut bar = pathbar::Bar::new(huge);
    let t0 = Instant::now();
    bar.edit_key(KeyCode::Home, false, false, false);
    bar.sync_scroll(80);
    let mut drawn = 0usize;
    bar.visit_visible(80, |s, _| drawn += s.len());
    bar.edit_key(KeyCode::End, false, false, false);
    bar.sync_scroll(80);
    bar.visit_visible(80, |s, _| drawn += s.len());
    let _ = bar.hit(80, 10, 0, 80, 80, false);
    let elapsed = t0.elapsed();
    assert!(drawn >= 150 && elapsed < Duration::from_millis(50), "200K Unicode bar took {elapsed:?}");
}

#[cfg(feature = "extras")]
#[test]
fn find_counter_click_boundary_30col_and_dirty_marker() {
    let root = fixture("t3134-r1-find");
    fs::write(root.join("notes.txt"), "frn one\nfrn two\nfrn three\nz\n").unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "notes.txt");

    // at 80 cols, clicking 'o' in "1 of 3" is OUTSIDE Find's field_rect and does not edit Find.
    ctrl(&mut app, 'f');
    type_text(&mut app, "frn");
    let term = draw_at(&mut app, 80, 10);
    let rect = app.field_rect.expect("Find rect");
    let b = term.backend().buffer();
    let row: String = (0..80u16).map(|x| b[(x, 9)].symbol()).collect();
    let cnt_col = row.find("1 of 3").expect("counter rendered") as u16;
    let o_col = cnt_col + 2; // 'o' in "1 of 3"
    assert!(o_col >= rect.max_x, "counter col {o_col} must be outside field_rect {rect:?}");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), o_col, 9);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), o_col, 9);
    assert!(app.seek.is_none(), "clicking counter dismisses Find rather than keeping/repositioning it");

    // at 24 total cols (12-col tree + divider -> 11-cell edit pane), `find: z` keeps `1/1`
    // counter and caret visible, with field_rect ending strictly before `1/1`.
    ctrl(&mut app, 'f');
    type_text(&mut app, "z");
    let term = draw_at(&mut app, 24, 10);
    let pane_x = app.tree_w() + 1;
    let b = term.backend().buffer();
    let pane: String = (pane_x..24).map(|x| b[(x, 9)].symbol()).collect();
    assert!(pane.contains("find: z"), "24 cols: missing query in {pane:?}");
    assert!(pane.contains("1/1"), "24 cols: missing compact 1/1 counter in {pane:?}");
    assert!((pane_x..24).any(|x| b[(x, 9)].modifier.contains(Modifier::REVERSED)), "24 cols: caret visible");
    let r24 = app.field_rect.expect("24-col Find rect");
    let c24 = pane_x + pane.find("1/1").unwrap() as u16;
    assert!(r24.max_x <= c24, "24-col field_rect {r24:?} must end before counter at {c24}");
    press(&mut app, KeyCode::Esc);

    // Follow-Up #1: dirty `+` marker stays visible when Find has spare space at 60 cols.
    press(&mut app, KeyCode::Home);
    type_text(&mut app, "x");
    assert!(app.doc.as_ref().unwrap().buf.dirty());
    ctrl(&mut app, 'f');
    type_text(&mut app, "z");
    let term = draw_at(&mut app, 60, 10);
    let pane_x = app.tree_w() + 1;
    let b = term.backend().buffer();
    let pane: String = (pane_x..60).map(|x| b[(x, 9)].symbol()).collect();
    assert!(pane.contains("find: z") && pane.contains("1 of 1"), "60 cols dirty: {pane:?}");
    let plus_byte = pane.find('+').expect("60 cols dirty: yellow '+' must stay visible");
    let plus_x = pane_x + pane[..plus_byte].chars().count() as u16;
    assert_eq!(b[(plus_x, 9)].fg, YELLOW, "dirty '+' renders in yellow");
}

#[cfg(feature = "extras")]
#[test]
fn rejected_paste_resets_click_count() {
    let root = fixture("t3134-r2-paste-large");
    let mut app = App::new(root.clone());
    draw_at(&mut app, 80, 12);

    // double-click word, oversized paste rejected, single-click same pos, type Z -> no triple-click.
    ctrl(&mut app, 'n');
    type_text(&mut app, "hello world");
    draw_at(&mut app, 80, 12);
    let r = app.field_rect.expect("New rect");
    let x = r.x + 1;
    for _ in 0..2 {
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, r.y);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, r.y);
    }
    assert_eq!(app.naming.as_ref().unwrap().1.selected_text(), Some("hello"));
    app.paste_too_large();
    assert!(app.msg.as_ref().is_some_and(|(m, _)| m.contains("paste too large")));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, r.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, r.y);
    assert_eq!(app.naming.as_ref().unwrap().1.selected_text(), None, "click after PasteTooLarge must start at count 1");
    type_text(&mut app, "Z");
    assert_eq!(app.naming.as_ref().unwrap().1.text(), "hZello world");
    press(&mut app, KeyCode::Esc);

    // Also verify Path bar clears click count and drag after PasteTooLarge.
    ctrl(&mut app, 'l');
    *app.bar.as_mut().unwrap() = pathbar::Bar::new("alpha beta".into());
    draw_at(&mut app, 80, 12);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, 0);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 2, 0);
    app.paste_too_large();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, 0);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 2, 0);
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), None);
    type_text(&mut app, "Z");
    assert_eq!(bar_text(&app), "alZpha beta");
}

#[cfg(all(feature = "git-write", feature = "extras"))]
#[test]
fn deferred_name_error_never_opens_second_field() {
    let root = fixture("t3134-r2-late-name");
    fs::write(root.join("a.txt"), "alpha\n").unwrap();
    let mut app = App::new(root.clone());
    draw_at(&mut app, 80, 12);
    let target = root.join("a.txt");

    // Normal synchronous collision (nothing else open) still restores `self.naming` cleanly.
    pick(&mut app, "a.txt");
    ctrl(&mut app, 'n');
    type_text(&mut app, "a.txt");
    press(&mut app, KeyCode::Enter);
    assert!(app.naming.is_some(), "synchronous create collision restores naming field");
    assert!(app.msg.as_ref().is_some_and(|(m, _)| m.contains("cannot create a.txt")));
    press(&mut app, KeyCode::Esc);

    // Deferred create collision while Find is open: shows error, keeps `naming == None`, next key goes to Find.
    open_file(&mut app, "a.txt");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    pick(&mut app, "a.txt");
    hold(&target);
    ctrl(&mut app, 'n');
    type_text(&mut app, "a.txt");
    press(&mut app, KeyCode::Enter);
    assert!(app.naming.is_none());
    ctrl(&mut app, 'f');
    assert!(app.seek.is_some());
    release(&target);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.msg.as_ref().is_some_and(|(m, _)| m.contains("cannot create a.txt")));
    assert!(app.naming.is_none() && app.seek.is_some(), "late create error must not open New alongside Find");
    type_text(&mut app, "a");
    assert_eq!(app.seek.as_ref().unwrap().1.text(), "a");
    press(&mut app, KeyCode::Esc);

    // Deferred create collision while Path bar is open: keeps `naming == None`, next key goes to Path bar.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    pick(&mut app, "a.txt");
    hold(&target);
    ctrl(&mut app, 'n');
    type_text(&mut app, "a.txt");
    press(&mut app, KeyCode::Enter);
    ctrl(&mut app, 'l');
    assert!(app.bar.is_some());
    release(&target);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.msg.as_ref().is_some_and(|(m, _)| m.contains("cannot create a.txt")));
    assert!(app.naming.is_none() && app.bar.is_some(), "late create error must not open New alongside Path");
    let before_path = bar_text(&app).to_string();
    type_text(&mut app, "Z");
    assert_eq!(bar_text(&app), format!("{before_path}Z"));
    press(&mut app, KeyCode::Esc);

    // Deferred create collision while Commit is open: keeps `naming == None`, next key goes to Commit.
    app.git.source = Some(git::Source::default());
    pick(&mut app, "a.txt");
    hold(&target);
    ctrl(&mut app, 'n');
    type_text(&mut app, "a.txt");
    press(&mut app, KeyCode::Enter);
    app.key(G3A_ALT_C);
    app.commit.as_mut().unwrap().step = 2;
    release(&target);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.msg.as_ref().is_some_and(|(m, _)| m.contains("cannot create a.txt")));
    assert!(app.naming.is_none() && app.commit.is_some(), "late create error must not open New alongside Commit");
    let before_commit = app.commit.as_ref().unwrap().field.text().to_string();
    type_text(&mut app, "!");
    assert_eq!(app.commit.as_ref().unwrap().field.text(), format!("{before_commit}!"));
}

#[test]
fn dense_cjk_400k_o1_navigation_and_edits_counter() {
    // 400,000 dense CJK (`漢`) characters keep Left/Right near end, Home/End, scroll, draw, and hit O(1)/O(width).
    let mut bar = pathbar::Bar::new("漢".repeat(400_000));
    assert_eq!(bar.len_chars(), 400_000);
    let e0 = bar.edits();
    let t0 = Instant::now();
    bar.edit_key(KeyCode::End, false, false, false);
    bar.sync_scroll(80);
    for _ in 0..20 {
        assert!(bar.edit_key(KeyCode::Left, false, false, false));
        bar.sync_scroll(80);
        bar.visit_visible(80, |_, _| {});
    }
    assert_eq!(bar.cur, 399_980);
    for _ in 0..20 {
        assert!(bar.edit_key(KeyCode::Right, false, false, false));
        bar.sync_scroll(80);
        bar.visit_visible(80, |_, _| {});
    }
    assert_eq!(bar.cur, 400_000);
    bar.edit_key(KeyCode::Home, false, false, false);
    bar.sync_scroll(80);
    let mut vis = 0usize;
    bar.visit_visible(80, |s, _| vis += s.chars().count());
    assert_eq!((bar.cur, bar.scroll, vis), (0, 0, 40));
    bar.edit_key(KeyCode::End, false, false, false);
    bar.sync_scroll(80);
    let hit = bar.hit(80, 10, 0, 80, 80, false);
    assert_eq!(hit, bar.scroll + 5);
    assert_eq!(bar.edits(), e0, "navigation/selection must not bump edits counter");
    let elapsed = t0.elapsed();
    assert!(elapsed < Duration::from_millis(25), "400k CJK nav/draw/hit took {elapsed:?}");

    // Verify `edits()` increments on actual mutations and stays unchanged on control-only insert.
    bar.edit_key(KeyCode::Left, false, false, true);
    assert_eq!(bar.edits(), e0);
    bar.insert("\n\t");
    assert_eq!(bar.edits(), e0);
    bar.insert("!");
    assert!(bar.edits() > e0 && bar.len_chars() == 400_000);

    // App-level Path bar arrow navigation on 400k CJK never clones the 1.2 MB string.
    let root = fixture("t3134-r2-cjk-app");
    let mut app = App::new(root);
    ctrl(&mut app, 'l');
    *app.bar.as_mut().unwrap() = bar;
    let t1 = Instant::now();
    for _ in 0..10 {
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Right);
    }
    assert!(t1.elapsed() < Duration::from_millis(25), "App Path bar 400k CJK arrows took {:?}", t1.elapsed());
}

#[test]
fn tab_in_bar_always_keeps_caret_visible() {
    // Exhaustive invariant over tab-containing inputs, widths 1..=16, and every cursor position.
    let check = |bar: &mut pathbar::Bar, w: usize, label: &str| {
        let (mut has_caret, mut total_w) = (false, 0usize);
        bar.visit_visible(w, |s, st| {
            if st == 2 {
                has_caret = true;
            }
            total_w += crate::text::str_width(s);
        });
        assert!(has_caret, "{label}: missing caret at width={w}, cur={}, scroll={}", bar.cur, bar.scroll);
        assert!(total_w <= w, "{label}: emitted width {total_w} > {w} at cur={}, scroll={}", bar.cur, bar.scroll);
    };
    for sample in ["aaaa\t", "\t", "\t\t", "a\tb\t", "aaaa\tbb", "漢\ta\t"] {
        for w in 1..=16 {
            let mut bar = pathbar::Bar::new(sample.into());
            check(&mut bar, w, sample);
            bar.edit_key(KeyCode::Home, false, false, false);
            check(&mut bar, w, sample);
            while !bar.at_end() {
                bar.edit_key(KeyCode::Right, false, false, false);
                check(&mut bar, w, sample);
            }
            while bar.cur > 0 {
                bar.edit_key(KeyCode::Left, false, false, false);
                check(&mut bar, w, sample);
            }
            bar.edit_key(KeyCode::End, false, false, false);
            check(&mut bar, w, sample);
        }
    }

    // 52-col terminal regression: select "aaaa\t" in editor, Ctrl+F, Home, Right to end.
    let root = fixture("t3134-r2-tab-find");
    fs::write(root.join("tab.txt"), "aaaa\trest\n").unwrap();
    let mut app = App::new(root);
    open_file(&mut app, "tab.txt");
    for _ in 0..5 {
        app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
    }
    ctrl(&mut app, 'f');
    assert_eq!(app.seek.as_ref().unwrap().1.text(), "aaaa\t");
    let has_caret_cell = |app: &mut App| {
        let term = draw_at(app, 52, 10);
        let pane_x = app.tree_w() + 1;
        let b = term.backend().buffer();
        (pane_x..52).any(|x| b[(x, 9)].modifier.contains(Modifier::REVERSED | Modifier::BOLD))
    };
    assert!(has_caret_cell(&mut app), "52 cols: caret must be visible immediately after Ctrl+F on aaaa\\t");
    press(&mut app, KeyCode::Home);
    assert!(has_caret_cell(&mut app), "52 cols: caret visible after Home");
    for step in 1..=5 {
        press(&mut app, KeyCode::Right);
        assert!(has_caret_cell(&mut app), "52 cols: caret visible after Right #{step}");
    }
}

#[test]
fn identical_selection_replacement_preserves_find_match_and_going() {
    // Replacing a selection with identical text (typing or paste) must not bump `Bar::edits()`,
    // so Find stays on the current match and Path preserves a pending `going`.
    let root = fixture("t3134-r3-ident-replace");
    fs::write(root.join("find.txt"), "zzq one zzq two zzq\n").unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "find.txt");
    ctrl(&mut app, 'f');
    type_text(&mut app, "zzq");
    press(&mut app, KeyCode::Enter);
    let find_at = |app: &App| match app.seek.as_ref().unwrap().0 {
        Seek::Find { at, ref found, .. } => (at, found.len()),
        Seek::Line => panic!("expected Find"),
    };
    assert_eq!(find_at(&app), (1, 3), "advanced to 2 of 3");
    let e0 = app.seek.as_ref().unwrap().1.edits();

    // (a) Select final 'q' and type 'q': match must remain 2 of 3 and `edits()` unchanged.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    press(&mut app, KeyCode::Char('q'));
    let (_, bar) = app.seek.as_ref().unwrap();
    assert_eq!((bar.text(), bar.selection(), bar.edits()), ("zzq", None, e0));
    assert_eq!(find_at(&app), (1, 3), "typing identical selected char keeps match 2 of 3");

    // (b) Select all and paste "zzq" (and "zzq\n" which strips control chars to "zzq"): match remains 2 of 3.
    ctrl(&mut app, 'a');
    app.paste("zzq");
    assert_eq!((app.seek.as_ref().unwrap().1.edits(), find_at(&app)), (e0, (1, 3)));
    ctrl(&mut app, 'a');
    app.paste("zzq\n");
    assert_eq!((app.seek.as_ref().unwrap().1.edits(), find_at(&app)), (e0, (1, 3)));

    // (c) Replacing final 'q' with 'x' DOES change text, bumps `edits()`, and reruns search.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    press(&mut app, KeyCode::Char('x'));
    let (_, bar) = app.seek.as_ref().unwrap();
    assert_eq!((bar.text(), bar.edits()), ("zzx", e0 + 1));
    assert_eq!(find_at(&app), (0, 0));

    // `Bar::set` with identical text does not bump `edits()`, while different text does.
    let mut b = pathbar::Bar::new("same".into());
    b.set("same".into());
    assert_eq!(b.edits(), 0);
    b.set("diff".into());
    assert_eq!(b.edits(), 1);

    // Path bar preserves a held pending `going` when a selection is replaced with identical text.
    press(&mut app, KeyCode::Esc);
    let target = root.join("A");
    ctrl(&mut app, 'l');
    let shown = pathbar::shown(&target);
    app.bar.as_mut().unwrap().set(shown.clone());
    hold(&target);
    press(&mut app, KeyCode::Enter);
    assert!(app.going.as_ref().is_some_and(|g| g.2), "pending go is live");
    let pe0 = app.bar.as_ref().unwrap().edits();
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    press(&mut app, KeyCode::Char('A'));
    assert_eq!(app.bar.as_ref().unwrap().edits(), pe0);
    assert!(app.going.as_ref().is_some_and(|g| g.2), "typing identical char keeps going live");
    ctrl(&mut app, 'a');
    app.paste(&shown);
    assert_eq!(app.bar.as_ref().unwrap().edits(), pe0);
    assert!(app.going.as_ref().is_some_and(|g| g.2), "pasting identical path keeps going live");
    release(&target);
    assert!(until(&mut app, |a| a.going.is_none()));
    assert_eq!(app.tree.root, fs::canonicalize(&target).unwrap(), "held go completed");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn encapsulated_bar_text_same_byte_len_unicode_and_clamping() {
    // Replacing 2-byte ASCII "ab" with 2-byte UTF-8 "é" (and back) updates TextCache cleanly
    // with zero stale-cache slicing panics, and out-of-range cur/anchor/scroll stay safely clamped.
    let mut bar = pathbar::Bar::new("ab".into());
    bar.select_all();
    bar.insert("é");
    assert_eq!((bar.text(), bar.len_chars(), bar.cur), ("é", 1, 1));
    let mut pieces = Vec::new();
    bar.visit_visible(10, |s, st| pieces.push((s.to_string(), st)));
    assert_eq!(pieces, vec![("é".into(), 0), (" ".into(), 2)]);
    assert_eq!(bar.hit(10, 0, 0, 10, 80, false), 0);
    assert_eq!(bar.hit(10, 1, 0, 10, 80, false), 1);
    assert!(bar.edit_key(KeyCode::Left, false, false, false) && bar.cur == 0);
    assert!(bar.edit_key(KeyCode::Right, false, false, false) && bar.cur == 1);

    // Replace back to same-byte-length ASCII via both `insert` and `set`.
    bar.select_all();
    bar.insert("xy");
    assert_eq!((bar.text(), bar.len_chars(), bar.cur), ("xy", 2, 2));
    bar.set("é".into());
    assert_eq!((bar.text(), bar.len_chars(), bar.cur), ("é", 1, 1));

    // Out-of-range direct mutations of public cursor/anchor/scroll fields remain panic-free.
    bar.cur = 999;
    bar.anchor = Some(777);
    bar.scroll = 888;
    assert_eq!(bar.selection(), None);
    assert_eq!(bar.selected_text(), None);
    bar.sync_scroll(10);
    assert_eq!((bar.cur, bar.anchor, bar.scroll), (1, None, 0));
    bar.cur = 500;
    bar.scroll = 500;
    assert_eq!(bar.hit(10, 5, 0, 10, 80, false), 1);
    bar.visit_visible(10, |_, _| {});
    assert!(bar.edit_key(KeyCode::Left, false, false, false) && bar.cur == 0);
}

#[test]
fn regional_indicator_flags_400k_o1_navigation() {
    // 400,000 consecutive Regional Indicator chars (200,000 `🇫🇷`) keep Left/Right/Shift/Home/End
    // O(1) via cached `GraphemeCursor` slots while stepping over complete 2-char flag clusters.
    let mut bar = pathbar::Bar::new("🇫🇷".repeat(200_000));
    assert_eq!(bar.len_chars(), 400_000);
    bar.sync_scroll(80); // warms the tail cursor once on initial render

    let t0 = Instant::now();
    for _ in 0..20 {
        assert!(bar.edit_key(KeyCode::Left, false, false, false));
        bar.visit_visible(80, |_, _| {});
    }
    assert_eq!(bar.cur, 399_960, "each Left steps over a 2-char flag cluster");
    for _ in 0..10 {
        assert!(bar.edit_key(KeyCode::Left, false, false, true));
        bar.sync_scroll(80);
    }
    assert_eq!(bar.selection(), Some((399_940, 399_960)));
    assert_eq!(bar.selected_text().unwrap().chars().count(), 20);
    assert!(bar.edit_key(KeyCode::Right, false, false, false));
    assert_eq!((bar.cur, bar.selection()), (399_960, None));
    for _ in 0..20 {
        assert!(bar.edit_key(KeyCode::Right, false, false, false));
        bar.visit_visible(80, |_, _| {});
    }
    assert_eq!(bar.cur, 400_000);

    // Home -> Right -> End -> Left -> Home -> End round-trips keep the warm tail cursor hot.
    bar.edit_key(KeyCode::Home, false, false, false);
    bar.visit_visible(80, |_, _| {});
    assert_eq!((bar.cur, bar.scroll), (0, 0));
    bar.edit_key(KeyCode::Right, false, false, false);
    assert_eq!(bar.cur, 2, "Right from Home steps over one complete flag");
    bar.edit_key(KeyCode::End, false, false, false);
    bar.visit_visible(80, |_, _| {});
    assert_eq!(bar.cur, 400_000);
    bar.edit_key(KeyCode::Left, false, false, false);
    bar.visit_visible(80, |_, _| {});
    assert_eq!(bar.cur, 399_998);
    let elapsed = t0.elapsed();
    assert!(elapsed < Duration::from_millis(100), "400k flag navigation took {elapsed:?}");

    // Backward word navigation/selection right after a 400k-RI prefix stays O(1) for the trailing word.
    let mut with_word = pathbar::Bar::new(format!("{} word", "🇫🇷".repeat(200_000)));
    with_word.sync_scroll(80);
    let tw = Instant::now();
    assert_eq!(with_word.word_at(400_002), (400_001, 400_005));
    with_word.move_word(false, true);
    assert_eq!(with_word.selected_text(), Some("word"));
    assert!(tw.elapsed() < Duration::from_millis(50), "word nav after 400k RI took {:?}", tw.elapsed());
}

#[test]
fn tabbed_bar_widen_512_1024_2048_o_width_dp() {
    // Widening long tabbed fields from 52 cols to 512/1024/2048 cols runs in O(width) via the
    // 4-state `[usize; 4]` tab-phase backward DP and keeps the caret visible with exact maximal backfill.
    let samples = [format!("{}\t", "a".repeat(3_000)), "a\t".repeat(1_500), "漢\t".repeat(1_500)];
    let t0 = Instant::now();
    for sample in &samples {
        let mut bar = pathbar::Bar::new(sample.clone());
        bar.sync_scroll(52);
        for w in [512usize, 1024, 2048, 52, 2048] {
            let (mut has_caret, mut total_w) = (false, 0usize);
            bar.visit_visible(w, |s, st| {
                if st == 2 {
                    has_caret = true;
                }
                total_w += crate::text::str_width(s);
            });
            assert!(has_caret, "missing caret after widening to {w} (scroll={})", bar.scroll);
            assert!(total_w <= w, "emitted width {total_w} > {w}");
            if bar.scroll > 0 {
                // Maximality: one cluster earlier must NOT fit the full tail + trailing caret in `w`.
                let mut probe = pathbar::Bar::new(bar.text().to_string());
                probe.cur = bar.cur;
                let prev_scroll = bar.scroll - 1;
                let prev_scroll = probe.snap(prev_scroll);
                let tail_w: usize = {
                    let mut cx = 0;
                    let start_b = probe.text().char_indices().nth(prev_scroll).unwrap().0;
                    for g in unicode_segmentation::UnicodeSegmentation::graphemes(&probe.text()[start_b..], true) {
                        let mut scratch = String::new();
                        crate::text::show(&mut scratch, g, cx, w);
                        cx += if scratch.is_ascii() {
                            scratch.len()
                        } else {
                            usize::from(crate::text::cell_width(&scratch))
                        };
                    }
                    cx
                };
                assert!(
                    tail_w + 1 > w,
                    "scroll={} was not maximally backfilled at width={w} (tail_w={tail_w})",
                    bar.scroll
                );
            }
        }
        // Mid-string right-edge scroll DP keeps caret visible at every width.
        bar.scroll = 0;
        bar.cur = bar.snap(2_500);
        for w in [52usize, 512, 1024, 2048] {
            let (mut has_caret, mut total_w) = (false, 0usize);
            bar.visit_visible(w, |s, st| {
                if st == 2 {
                    has_caret = true;
                }
                total_w += crate::text::str_width(s);
            });
            assert!(has_caret && total_w <= w, "mid-string tabbed caret check failed at width={w}");
        }
    }
    let elapsed = t0.elapsed();
    assert!(elapsed < Duration::from_millis(100), "tabbed 512/1024/2048 widen DP took {elapsed:?}");
}

#[test]
fn long_flag_selection_preserves_anchor_boundary_o1() {
    // Long selections (> 16 KiB) across repeated Regional Indicator flags (`🇫🇷`)
    // preserve the validated anchor boundary and 3-slot LRU caches so Shift+Left/Shift+Right stay O(1).
    let mut bar = pathbar::Bar::new("🇫🇷".repeat(200_000));
    assert_eq!(bar.len_chars(), 400_000);
    bar.sync_scroll(80);

    for flags_back in [2_200usize, 50_000] {
        let anchor_col = 400_000 - flags_back * 2;
        bar.move_to(anchor_col, false);
        bar.visit_visible(80, |_, _| {});
        bar.edit_key(KeyCode::End, false, false, true);
        bar.visit_visible(80, |_, _| {});
        assert_eq!(bar.selection(), Some((anchor_col, 400_000)));
        assert_eq!(bar.selected_text().unwrap().chars().count(), flags_back * 2);

        let t0 = Instant::now();
        for _ in 0..20 {
            assert!(bar.edit_key(KeyCode::Left, false, false, true));
            bar.visit_visible(80, |_, _| {});
        }
        assert_eq!(bar.selection(), Some((anchor_col, 399_960)));
        for _ in 0..20 {
            assert!(bar.edit_key(KeyCode::Right, false, false, true));
            bar.visit_visible(80, |_, _| {});
        }
        assert_eq!(bar.selection(), Some((anchor_col, 400_000)));
        assert_eq!(bar.selected_text().unwrap().len(), flags_back * 8);
        // Collapsing to the distant anchor and stepping left again stays O(1) via 3-slot LRU + anchor_snap.
        assert!(bar.edit_key(KeyCode::Left, false, false, false));
        assert_eq!((bar.cur, bar.selection()), (anchor_col, None));
        bar.visit_visible(80, |_, _| {});
        assert!(bar.edit_key(KeyCode::Left, false, false, false));
        bar.visit_visible(80, |_, _| {});
        assert_eq!(bar.cur, anchor_col - 2);
        let elapsed = t0.elapsed();
        assert!(elapsed < Duration::from_millis(100), "{flags_back}-flag selection adjust took {elapsed:?}");
    }
}

#[test]
fn field_drag_at_the_largest_terminal_coordinate_stays_in_the_field() {
    let mut bar = crate::pathbar::Bar::new("ab界def".into());
    bar.cur = 1;
    assert_eq!(bar.hit(2, u16::MAX, 0, u16::MAX, u16::MAX, true), 2);
}
