use super::*;

// Right renames a file, and Shift-Right renames a folder (Right opens a folder).
#[test]
fn shift_right_renames_a_folder_in_the_tree() {
    let root = fixture("shift-right");
    let mut app = App::new(root.clone());
    assert_eq!(app.tree.selected().map(|r| r.name.clone()), Some("A".into()), "the top row is the folder A");
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
    assert!(
        matches!(&app.naming, Some((app::Naming::Rename(p, _), _)) if p == &root.join("A")),
        "Shift-Right renames the folder"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ascii_word_motion_matches_unicode_path_for_all_ascii_bytes() {
    // Compare ASCII fast path against the Unicode `classes` path (forced by appending `" é"`) across every byte 0..=127
    // except `\n`, explicitly covering `_`, vertical tab `\x0b`, `\r`, `\t`, control chars, punctuation, and alnum.
    let ascii: String = (0u8..=127).filter(|&b| b != b'\n').map(char::from).collect();
    let padded = format!("{ascii} ");
    let uni = format!("{ascii} é");
    let (b_ascii, b_uni) = (Buffer::new(&padded), Buffer::new(&uni));
    for col in 0..ascii.len() {
        let p = Pos::new(0, col);
        assert_eq!(b_ascii.word(p, false), b_uni.word(p, false), "word backward at col {col}");
        assert_eq!(b_ascii.word_at(p), b_uni.word_at(p), "word_at at col {col}");
        // Forward from inside `ascii` stops before the trailing `' '` in both buffers.
        let (fa, fu) = (b_ascii.word(p, true), b_uni.word(p, true));
        if fa.col <= ascii.len() {
            assert_eq!(fa, fu, "word forward at col {col}");
        }
    }
    // Check explicit `_` joining and vertical tab `\x0b` whitespace behavior.
    let b = Buffer::new("foo_bar\x0bbaz");
    assert_eq!(b.word(Pos::new(0, 0), true), Pos::new(0, 7), "_ stays part of the word");
    assert_eq!(b.word(Pos::new(0, 7), true), Pos::new(0, 11), "\\x0b acts as whitespace");
    assert_eq!(b.word(Pos::new(0, 11), false), Pos::new(0, 8));
    assert_eq!(b.word(Pos::new(0, 8), false), Pos::new(0, 0));
    assert_eq!(b.word_at(Pos::new(0, 7)), (Pos::new(0, 7), Pos::new(0, 8)));
}

#[test]
fn find_matches_compact_widening_and_lazy_unicode_boundaries() {
    use crate::buffer::Matches;
    // Compact storage widens cleanly while preserving prior hits, order, and partition_point_from.
    let mut m = Matches::default();
    let p0 = Pos::new(0, 4);
    let p1 = Pos::new(10, 2);
    m.push(p0);
    m.push(p1);
    assert!(m.is_compact());
    assert_eq!(m.partition_point_from(Pos::new(0, 4)), 0);
    assert_eq!(m.partition_point_from(Pos::new(0, 5)), 1);
    assert_eq!(m.partition_point_from(Pos::new(10, usize::MAX)), 2);
    assert_eq!(m.partition_point_from(Pos::new(usize::MAX, 0)), 2);
    #[cfg(target_pointer_width = "64")]
    {
        let big = Pos::new(u32::MAX as usize + 5, 1);
        m.push(big);
        assert!(!m.is_compact());
        assert_eq!((m.len(), m.get(0), m.get(1), m.get(2)), (3, Some(p0), Some(p1), Some(big)));
        assert_eq!(m.partition_point_from(Pos::new(u32::MAX as usize + 5, 0)), 2);
        assert_eq!(m.partition_point_from(Pos::new(u32::MAX as usize + 5, 1)), 2);
        assert_eq!(m.partition_point_from(Pos::new(u32::MAX as usize + 5, 2)), 3);
    }

    // Lazy Unicode grapheme boundaries: non-matching line returns empty, matching line enforces both boundaries.
    let uni = Buffer::new("éééé\ncafe\u{301} e\u{301}x\n");
    assert!(uni.find("z").is_empty());
    assert!(uni.find("e").is_empty(), "never matches inside combining cluster");
    assert_eq!(uni.find("e\u{301}"), [Pos::new(1, 3), Pos::new(1, 6)]);
    assert_eq!(uni.find("E\u{301}X"), [Pos::new(1, 6)]);
}

#[test]
fn pathbar_tab_handles_ascii_and_unicode_prefixes() {
    let root = fixture("bar-tab-unicode");
    fs::create_dir_all(root.join("alpha_one")).unwrap();
    fs::create_dir_all(root.join("alpha_two")).unwrap();
    fs::create_dir_all(root.join("AI_meetups")).unwrap();
    let mut bar = pathbar::Bar::new("al".into());
    bar.tab(&root);
    assert_eq!(bar.text(), "alpha_", "single common pass extends ASCII prefix");
    bar.tab(&root);
    assert_eq!(bar.text(), "alpha_one", "next Tab enters cycle");
    bar.tab(&root);
    assert_eq!(bar.text(), "alpha_two", "repeat Tab cycles");

    let mut ci_prefix = pathbar::Bar::new("ai_m".into());
    ci_prefix.tab(&root);
    assert_eq!(ci_prefix.text(), "AI_meetups/", "case-insensitive prefix completes true on-disk casing");
    let mut ci_exact = pathbar::Bar::new("ai_meetups".into());
    ci_exact.tab(&root);
    assert_eq!(ci_exact.text(), "AI_meetups/", "exact-length wrong-case Tab adopts on-disk casing");

    // Unicode Kelvin sign U+212A folds to 'k' identically to tree::fold when no exact-case match exists,
    // while exact-case `ke` prioritizes `kelvin_b`.
    let uni = fixture("bar-tab-kelvin");
    let k_dir = "\u{212a}elvin_a";
    let a_dir = "kelvin_b";
    if fs::create_dir_all(uni.join(k_dir)).is_ok() && fs::create_dir_all(uni.join(a_dir)).is_ok() {
        let mut exact = pathbar::Bar::new("ke".into());
        exact.tab(&uni);
        assert_eq!(exact.text(), "kelvin_b/", "exact-case prefix takes priority over Unicode fold");

        let mut common_ci = pathbar::Bar::new("KE".into());
        common_ci.tab(&uni);
        assert_eq!(common_ci.text(), "\u{212a}elvin_", "Unicode case-folding shares common prefix on CI fallback");

        let mut cycle_ci = pathbar::Bar::new("KELVIN_".into());
        cycle_ci.tab(&uni);
        assert_eq!(cycle_ci.text(), k_dir, "CI fallback enters cycle at first sorted match");
        cycle_ci.tab(&uni);
        assert_eq!(cycle_ci.text(), a_dir, "repeat Tab cycles through ASCII match");
    }
    let _ = (fs::remove_dir_all(&root), fs::remove_dir_all(&uni));
}

#[test]
fn tree_filter_includes_closed_leaves_and_keeps_ancestors_of_matches() {
    let root = fixture("tree-filter-opt");
    fs::create_dir_all(root.join("parent/nested")).unwrap();
    fs::write(root.join("parent/nested/Needle.txt"), "hi").unwrap();
    fs::write(root.join("unrelated.txt"), "no").unwrap();
    fs::create_dir_all(root.join("closed_dir")).unwrap();
    fs::write(root.join("closed_dir/needle_hidden.txt"), "no").unwrap();
    let mut tree = Tree::new(root.clone());
    // Open `parent`, then `nested`: each folder has its own row.
    for name in ["parent", "nested"] {
        let idx = tree.rows.iter().position(|r| r.name == name).unwrap();
        tree.open(idx);
    }
    tree.select_root();
    tree.set_filter("NEEDLE".into());
    wait_filter(&mut tree);
    let names: Vec<&str> = tree.rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["closed_dir", "needle_hidden.txt", "parent", "nested", "Needle.txt"]);
    // Single-char ASCII filter (uppercase + non-alpha) and repeated-prefix near-match stay exact.
    tree.set_filter("N".into());
    assert!(tree.rows.iter().any(|r| r.name == "Needle.txt") && tree.rows.iter().any(|r| r.name == "unrelated.txt"));
    tree.set_filter(".txt".into());
    assert!(tree.rows.iter().any(|r| r.name == "Needle.txt") && !tree.rows.iter().any(|r| r.name == "A"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn unicode_find_stream_handles_adjacent_and_rejected_boundaries() {
    let doc = Buffer::new("a\u{301}AaA\u{301}a\n🇬🇧🇬🇧\n🙂x🙂x");
    assert_eq!(doc.find("a"), [Pos::new(0, 2), Pos::new(0, 3), Pos::new(0, 6)]);
    assert_eq!(doc.find("a\u{301}"), [Pos::new(0, 0), Pos::new(0, 4)]);
    assert!(doc.find("\u{301}").is_empty());
    assert!(Buffer::new("a\u{301}\u{301}\u{301}").find("\u{301}").is_empty());
    assert!(doc.find("🇬").is_empty());
    assert_eq!(doc.find("🇬🇧"), [Pos::new(1, 0), Pos::new(1, 2)]);
    assert_eq!(doc.find("🙂x"), [Pos::new(2, 0), Pos::new(2, 2)]);
}

#[test]
fn startup_errors_escape_invisible_filename_characters() {
    let dir = fixture("startup-escape");
    let path = dir.join("é\u{202e}a\u{2069}b/");
    let err = crate::resolve(path.as_os_str(), None).unwrap_err();
    assert!(err.contains(r"é\u{202e}a\u{2069}b"), "{err:?}");
    assert!(!err.chars().any(crate::text::bad_char));
}

#[test]
fn unix_path_keys_preserve_native_components() {
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    for (path, wanted) in [
        (r"\\?\literal", r"\\?\literal"),
        (r"dir\/./entry", r"dir\/entry"),
        ("./a/../b//", "b"),
        ("../a/../../b", "../../b"),
        ("/../a/..", "/"),
        (".", "."),
        ("", "."),
        ("/", "/"),
        ("a/..", "."),
    ] {
        assert_eq!(crate::slow::key(Path::new(path)).as_os_str(), Path::new(wanted).as_os_str());
    }
    let raw = Path::new(std::ffi::OsStr::from_bytes(b"\\\\?\\raw-\xff"));
    assert_eq!(crate::slow::key(raw).as_os_str().as_bytes(), raw.as_os_str().as_bytes());
    let folded = Path::new(std::ffi::OsStr::from_bytes(b"x/../a/\xff/./b"));
    assert_eq!(crate::slow::key(folded).as_os_str().as_bytes(), b"a/\xff/b");
}

#[cfg(feature = "git")]
#[test]
fn filter_discovery_validates_the_whole_variable() {
    for input in ["filter.a.smudge\tbad\0", "filter.a.1bad\0", "filter.a.clean=bad\0"] {
        assert!(git::safe_args(input).is_none());
    }
    let expected = git::safe_args("filter.Drí.ver.long-option2\0").unwrap();
    // Only git's NUL-terminated `-z` form is read: newline lists, a final CR and cut-short output fail closed.
    for input in ["filter.Drí.ver.long-option2\r\n", "filter.Drí.ver.long-option2\n", "filter.a.clean\0filter.b.clean"]
    {
        assert_eq!(git::safe_args(input), None, "{input:?}");
    }
    assert_eq!(git::safe_args("\0"), None, "an empty name fails closed");
    assert!(expected.contains(&"filter.Drí.ver.clean=".to_string()));
}

#[test]
fn ctrl_n_refuses_intermediate_links() {
    use std::os::unix::fs::PermissionsExt;
    let root = fixture("ctrl-n-links");
    let outside = root.with_file_name(format!("{}-outside", root.file_name().unwrap().to_string_lossy()));
    let _ = fs::remove_dir_all(&outside);
    fs::create_dir_all(&outside).unwrap();
    let real_sub = root.join("A").join("real_sub");
    fs::create_dir_all(&real_sub).unwrap();

    std::os::unix::fs::symlink(&outside, root.join("A/escape")).unwrap();
    std::os::unix::fs::symlink(&real_sub, root.join("A/inside_link")).unwrap();
    std::os::unix::fs::symlink(outside.join("missing"), root.join("A/dangling")).unwrap();
    std::os::unix::fs::symlink(outside.join("leaf-target"), root.join("A/leaf_link")).unwrap();

    let mut app = App::new(root.clone());
    let try_create = |app: &mut App, typed: &str| {
        app.tree.sel = 0; // folder A
        ctrl(app, 'n');
        type_text(app, typed);
        press(app, KeyCode::Enter);
        let failed = app.naming.is_some() && matches!(app.msg, Some((_, Tone::Bad)));
        let msg = app.msg.as_ref().map(|(m, _)| m.clone()).unwrap_or_default();
        if app.naming.is_some() {
            press(app, KeyCode::Esc);
        }
        (failed, msg)
    };

    for typed in ["escape/pwn.txt", "escape/sub/pwn.txt", "escape/newdir/", "inside_link/nested.txt", "dangling/x.txt"]
    {
        let (failed, msg) = try_create(&mut app, typed);
        assert!(failed && msg.contains("link"), "{typed}: expected link error, got {msg:?}");
    }
    let (failed, msg) = try_create(&mut app, "leaf_link");
    assert!(failed, "dangling leaf symlink must not be followed: {msg:?}");
    assert!(!outside.join("leaf-target").exists());
    // An existing regular file cannot be traversed as an intermediate directory.
    let (failed, _) = try_create(&mut app, "inner.md/x.txt");
    assert!(failed);

    assert!(!outside.join("pwn.txt").exists());
    assert!(!outside.join("sub").exists());
    assert!(!outside.join("newdir").exists());
    assert!(!outside.join("missing").exists());
    assert!(!real_sub.join("nested.txt").exists());

    // Normal nested file and folder creation still works and keeps standard permissions.
    let (failed, msg) = try_create(&mut app, "safe/deep/ok.txt");
    assert!(!failed, "normal nested create failed: {msg:?}");
    assert!(root.join("A/safe/deep/ok.txt").is_file());
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    let (failed, msg) = try_create(&mut app, "safe/sub/");
    assert!(!failed, "normal nested dir create failed: {msg:?}");
    assert!(root.join("A/safe/sub").is_dir());

    let probe = root.join("A/umask_probe.txt");
    fs::File::create(&probe).unwrap();
    let expected_mode = fs::metadata(&probe).unwrap().permissions().mode() & 0o777;
    let got_mode = fs::metadata(root.join("A/safe/deep/ok.txt")).unwrap().permissions().mode() & 0o777;
    assert_eq!(got_mode, expected_mode, "Ctrl-N file should honor process umask");

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn rename_up_and_down_commit_and_step_across_resorts_and_top_row() {
    let root = fixture("rename-arrows");
    let mut app = App::new(root.clone());
    assert_eq!(names(&app.tree), ["A", "b", "a.rs", "z.toml"]);

    // Down during rename commits and moves to the pre-rename neighbor even when the new name sorts later.
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::F(2));
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "zz.rs");
    press(&mut app, KeyCode::Down);
    assert!(root.join("zz.rs").is_file() && !root.join("a.rs").exists());
    assert!(app.naming.is_none() && app.focus == Focus::Tree);
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"));
    assert_eq!(app.view.as_ref().map(|v| v.path.clone()), Some(root.join("z.toml")));

    // Up during rename commits and moves to the pre-rename neighbor above even when the new name sorts earlier.
    pick(&mut app, "zz.rs");
    press(&mut app, KeyCode::Right);
    for _ in 0..5 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "00.rs");
    press(&mut app, KeyCode::Up);
    assert!(root.join("00.rs").is_file() && !root.join("zz.rs").exists());
    assert!(app.naming.is_none() && app.focus == Focus::Tree);
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"));
    assert_eq!(app.view.as_ref().map(|v| v.path.clone()), Some(root.join("z.toml")));

    // Unchanged rename + Up exits naming and moves up one row.
    press(&mut app, KeyCode::F(2));
    press(&mut app, KeyCode::Up);
    assert!(app.naming.is_none() && app.tree.selected().map(|r| r.name.as_str()) == Some("00.rs"));

    // Renaming an open folder + Down moves onto its moved first child.
    pick(&mut app, "A");
    press(&mut app, KeyCode::Right);
    assert_eq!(names(&app.tree), ["A", "inner.md", "b", "00.rs", "z.toml"]);
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
    press(&mut app, KeyCode::Backspace);
    type_text(&mut app, "Z");
    press(&mut app, KeyCode::Down);
    assert!(root.join("Z").is_dir() && !root.join("A").exists());
    assert!(app.naming.is_none() && app.focus == Focus::Tree);
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(root.join("Z/inner.md")));
    assert_eq!(app.view.as_ref().map(|v| v.path.clone()), Some(root.join("Z/inner.md")));

    // Up on row 0 commits the rename and selects the root path.
    app.tree.sel = 0;
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("b"));
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
    type_text(&mut app, "b");
    press(&mut app, KeyCode::Up);
    assert!(root.join("bb").is_dir() && !root.join("b").exists());
    assert!(app.naming.is_none() && app.tree.root_selected && app.bar.is_none());
    press(&mut app, KeyCode::Down);

    // Unchanged rename + Up on row 0 also selects the root path.
    app.tree.sel = 0;
    press(&mut app, KeyCode::F(2));
    press(&mut app, KeyCode::Up);
    assert!(app.naming.is_none() && app.tree.root_selected && app.bar.is_none());
    press(&mut app, KeyCode::Down);

    // Rename error keeps the field open and does not open the path bar or move away.
    app.tree.sel = 0;
    press(&mut app, KeyCode::F(2));
    for _ in 0..2 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "Z");
    press(&mut app, KeyCode::Up);
    assert!(app.naming.is_some() && app.bar.is_none() && matches!(app.msg, Some((_, Tone::Bad))));
    press(&mut app, KeyCode::Down);
    assert!(app.naming.is_some() && app.tree.selected().map(|r| r.name.as_str()) == Some("bb"));
    press(&mut app, KeyCode::Esc);

    // Bottom row rename + Down stays on the renamed item rather than stepping backwards.
    pick(&mut app, "z.toml");
    assert_eq!(app.tree.sel + 1, app.tree.rows.len());
    press(&mut app, KeyCode::F(2));
    for _ in 0..6 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "00_first.toml");
    press(&mut app, KeyCode::Down);
    assert!(root.join("00_first.toml").is_file() && app.naming.is_none());
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("00_first.toml"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rename_and_ctrl_n_ctrl_right_commit_and_enter_edit_pane() {
    let root = fixture("rename-ctrl-right");
    let mut app = App::new(root.clone());

    // Renaming a previewed file + Ctrl-Right saves the rename and opens it in the edit pane.
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Right);
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "a.md");
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert!(root.join("a.md").is_file() && !root.join("a.rs").exists());
    assert!(app.naming.is_none() && app.focus == Focus::Edit);
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("a.md")));

    // Renaming an open file with unsaved edits + Ctrl-Right returns to editing with edits intact.
    type_text(&mut app, "// draft\n");
    assert!(app.doc.as_ref().is_some_and(|d| d.buf.dirty()));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    press(&mut app, KeyCode::F(2));
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "edited.rs");
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert!(root.join("edited.rs").is_file() && !root.join("a.md").exists());
    assert!(app.naming.is_none() && app.prompt.is_none() && app.focus == Focus::Edit);
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("edited.rs")));
    assert!(app.doc.as_ref().is_some_and(|d| d.buf.dirty() && d.buf.text().starts_with("// draft\n")));

    // Unchanged rename + Ctrl-Right enters the edit pane.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    press(&mut app, KeyCode::F(2));
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert!(app.naming.is_none() && app.focus == Focus::Edit);

    // Rename failure + Ctrl-Right keeps the name field open and stays in the tree.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    pick(&mut app, "z.toml");
    press(&mut app, KeyCode::F(2));
    for _ in 0..6 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "edited.rs");
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert!(app.naming.is_some() && app.focus == Focus::Tree && matches!(app.msg, Some((_, Tone::Bad))));
    press(&mut app, KeyCode::Esc);

    // Save dirty doc, then verify Ctrl-N with Down/Up stays in tree mode and Ctrl-N with Ctrl-Right edits.
    pick(&mut app, "edited.rs");
    ctrl(&mut app, 's');
    assert!(app.doc.as_ref().is_some_and(|d| !d.buf.dirty()));

    pick(&mut app, "z.toml");
    ctrl(&mut app, 'n');
    type_text(&mut app, "m.txt");
    press(&mut app, KeyCode::Down);
    assert!(root.join("m.txt").is_file() && app.naming.is_none() && app.focus == Focus::Tree);
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"));

    ctrl(&mut app, 'n');
    type_text(&mut app, "n.txt");
    press(&mut app, KeyCode::Up);
    assert!(root.join("n.txt").is_file() && app.naming.is_none() && app.focus == Focus::Tree);
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("m.txt"));

    // Empty Ctrl-N + Up closes naming and moves up in the tree.
    ctrl(&mut app, 'n');
    press(&mut app, KeyCode::Up);
    assert!(app.naming.is_none() && app.tree.selected().map(|r| r.name.as_str()) == Some("edited.rs"));

    // Ctrl-N file + Ctrl-Right creates and opens it in the edit pane.
    ctrl(&mut app, 'n');
    type_text(&mut app, "open_me.rs");
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert!(root.join("open_me.rs").is_file() && app.naming.is_none() && app.focus == Focus::Edit);
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("open_me.rs")));

    // Ctrl-N folder + Ctrl-Right creates the folder and focuses the edit pane.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    pick(&mut app, "A");
    ctrl(&mut app, 'n');
    type_text(&mut app, "newdir/");
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert!(root.join("A/newdir").is_dir() && app.naming.is_none() && app.focus == Focus::Edit);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_right_keeps_tree_position_and_second_ctrl_left_reveals_open_file() {
    let root = fixture("ctrl-left-reveal");
    let mut app = App::new(root.clone());

    // Pressing Ctrl-Left in the tree with no open file is a clean no-op.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert!(app.focus == Focus::Tree && app.msg.is_none());

    // Open A/inner.md, then return to the tree, collapse A, and move to folder b.
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!((app.focus, app.doc.as_ref().map(|d| d.path.clone())), (Focus::Edit, Some(root.join("A/inner.md"))));

    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    press(&mut app, KeyCode::Left); // select folder A
    press(&mut app, KeyCode::Left); // collapse folder A
    press(&mut app, KeyCode::Down); // select folder b (doc stays shown on the right)
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("b"));
    assert!(!app.tree.rows[0].open && app.view.is_none());

    // Ctrl-Right returns focus to the open file without re-expanding A or moving selection off b.
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert_eq!(app.focus, Focus::Edit);
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("b"));
    assert!(!app.tree.rows[0].open);

    // First Ctrl-Left from the editor returns to b with A still collapsed.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!((app.focus, app.tree.selected().map(|r| r.name.as_str())), (Focus::Tree, Some("b")));
    assert!(!app.tree.rows[0].open);

    // Browse to z.toml so a different preview shows, then press Ctrl-Left in the tree to reveal A/inner.md.
    pick(&mut app, "z.toml");
    assert_eq!(app.view.as_ref().map(|v| v.path.clone()), Some(root.join("z.toml")));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!(app.focus, Focus::Tree);
    assert!(app.tree.rows[0].open);
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(root.join("A/inner.md")));
    assert!(app.view.is_none(), "revealing the open file clears another file's preview");

    // Fast path when A is already open: select z.toml and press Ctrl-Left again to jump straight to A/inner.md.
    pick(&mut app, "z.toml");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(root.join("A/inner.md")));
    assert!(app.view.is_none());

    // When the open file is outside the current root, Ctrl-Left in the tree reports a clear notice.
    bar_type(&mut app, "b");
    press(&mut app, KeyCode::Enter);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert!(matches!(app.msg, Some((ref m, Tone::Bad)) if m.contains("outside")));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn theme_resolution_ansi_sgr_and_sanitized_osc_escapes() {
    use crate::term::{Color, LiveBackend, Style, push_osc0, push_osc7};
    use crate::ui::{Theme, dim_for, file_style_for, resolve_theme};
    use std::ffi::OsStr;

    assert_eq!(resolve_theme(None, None, None), Ok(Theme::Ansi));
    assert_eq!(resolve_theme(Some("ansi"), None, None), Ok(Theme::Ansi));
    assert!(resolve_theme(Some("default"), None, None).is_err(), "undocumented theme aliases rejected");
    assert!(resolve_theme(Some("ansi16"), None, None).is_err());
    assert!(resolve_theme(Some("nocolor"), None, None).is_err());
    assert_eq!(resolve_theme(Some("Mocha"), None, None), Ok(Theme::Mocha));
    assert_eq!(resolve_theme(Some("mono"), None, None), Ok(Theme::Mono));
    assert_eq!(resolve_theme(None, None, Some(OsStr::new("1"))), Ok(Theme::Mono));
    assert_eq!(resolve_theme(None, None, Some(OsStr::new(""))), Ok(Theme::Ansi));
    assert_eq!(resolve_theme(None, Some("ansi"), Some(OsStr::new("1"))), Ok(Theme::Ansi));
    assert_eq!(resolve_theme(Some("mocha"), Some("ansi"), Some(OsStr::new("1"))), Ok(Theme::Mocha));
    assert!(resolve_theme(Some("vivid\x1b[31m"), None, None).is_err());

    assert_eq!(file_style_for(Theme::Ansi, "dir", true), Style::new().fg(Color::Ansi(4)));
    assert_eq!(file_style_for(Theme::Ansi, "a.rs", false), Style::new());
    assert_eq!(file_style_for(Theme::Mono, "dir", true), Style::new());
    assert_eq!(file_style_for(Theme::Mono, "a.md", false), Style::new());
    // ANSI dim text is color 8, the muted color of each theme. A comment is italic in it and not also faint, and
    // Mocha and mono keep their colors.
    let muted = Style::new().fg(Color::Ansi(8));
    assert_eq!(dim_for(Theme::Ansi), (muted, muted.add_modifier(Modifier::ITALIC), Color::Ansi(8)));
    assert_eq!(file_style_for(Theme::Ansi, ".env", false), muted);
    assert_eq!(file_style_for(Theme::Ansi, "prod.env", false), muted);
    let mocha = Style::new().fg(crate::ui::DIM);
    assert_eq!(dim_for(Theme::Mocha), (mocha, mocha.add_modifier(Modifier::ITALIC), crate::ui::DIVIDER));
    assert_eq!(dim_for(Theme::Mono), (Style::new(), Style::new().add_modifier(Modifier::ITALIC), Color::Reset));

    // ANSI-16 emits standard 30-37 / 90-97 SGR; Mono (Color::Reset) emits zero color codes.
    let mut live = LiveBackend::new(10, 1);
    let ansi = String::from_utf8(live.diff_frame(|f| {
        f.buffer_mut().put_str(0, 0, 10, "a", Style::new().fg(Color::Ansi(4)));
        f.buffer_mut().put_str(1, 0, 10, "b", Style::new().fg(Color::Ansi(8)));
        f.buffer_mut().put_str(2, 0, 10, "c", Style::new().fg(Color::Reset).add_modifier(Modifier::DIM));
    }))
    .unwrap();
    assert!(ansi.contains("\x1b[34ma") && ansi.contains("\x1b[90mb") && ansi.contains("\x1b[2;39mc"), "{ansi:?}");

    let mut mono = LiveBackend::new(10, 1);
    let plain = String::from_utf8(mono.diff_frame(|f| {
        f.buffer_mut().put_str(0, 0, 10, "hi", Style::new().fg(Color::Reset).add_modifier(Modifier::BOLD));
    }))
    .unwrap();
    assert!(!plain.contains("38;") && !plain.contains("\x1b[3"), "NO_COLOR emits no color SGR: {plain:?}");

    // OSC 0 strips ESC/BEL/bidi; OSC 7 percent-encodes spaces and control characters.
    let mut osc0 = Vec::new();
    push_osc0(&mut osc0, "frn - a\x1b]0;evil\x07\u{202e}b");
    let osc0 = String::from_utf8(osc0).unwrap();
    assert!(osc0.starts_with("\x1b]0;") && osc0.ends_with('\x07'));
    assert!(!osc0[4..osc0.len() - 1].contains('\x1b') && !osc0[4..osc0.len() - 1].contains('\x07'));
    assert!(!osc0.contains('\u{202e}'));

    let mut osc7 = Vec::new();
    push_osc7(&mut osc7, "work\x1bhost", std::path::Path::new("/tmp/my dir\x07/sub"));
    let osc7 = String::from_utf8(osc7).unwrap();
    assert_eq!(osc7, "\x1b]7;file://workhost/tmp/my%20dir%07/sub\x07");
}

#[test]
fn cli_parsing_file_line_targets_and_safe_write_cwd() {
    use crate::{CliAction, parse_args, resolve, write_cwd};
    use std::ffi::OsString;

    let args = |xs: &[&str]| xs.iter().map(OsString::from).collect::<Vec<_>>();
    assert_eq!(parse_args(args(&["frn", "--version"])), Ok(CliAction::Version));
    assert_eq!(parse_args(args(&["frn", "-h"])), Ok(CliAction::Help));
    assert_eq!(
        parse_args(args(&["frn", "--theme", "ansi", "--write-cwd=/tmp/cwd", "--", "-file.rs"])),
        Ok(CliAction::Run {
            path: Some(OsString::from("-file.rs")),
            pos: None,
            theme: Some("ansi".into()),
            write_cwd: Some(PathBuf::from("/tmp/cwd")),
        })
    );
    assert!(parse_args(args(&["frn", "--unknown"])).is_err());
    assert!(parse_args(args(&["frn", "a", "b"])).is_err());

    // Direct file and file:line:col resolution + App::new_at opens straight into the editor.
    let root = std::fs::canonicalize(fixture("cli-direct-file")).unwrap();
    let file = root.join("notes.txt");
    fs::write(&file, "one\ntwo three\nfour\n").unwrap();
    let plain_file = crate::pathbar::shown(&file);
    let target = resolve(std::ffi::OsStr::new(&format!("{plain_file}:2:5")), None).unwrap();
    assert_eq!(target.root, root);
    assert_eq!(target.open, Some((file.clone(), Some(Pos::new(1, 4)))));

    let mut app = App::new_at(target.root, target.open);
    assert!(until(&mut app, |app| app.doc.is_some() && app.opening.is_none()));
    assert_eq!((app.focus, cur(&app)), (Focus::Edit, Pos::new(1, 4)));
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(file));

    // write_cwd writes the final root cleanly.
    let out = root.join("cwd.out");
    write_cwd(&out, &root).unwrap();
    assert_eq!(fs::read_to_string(&out).unwrap(), crate::pathbar::shown(&root));

    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn vt_parser_handles_csi_u_focus_mouse_and_bounded_paste_resync() {
    use crate::input::{InputEvent, VtParser};
    let now = Instant::now();
    let mut p = VtParser::new(16);

    // foot Shift-Return CSI u, Ctrl-Backspace CSI u, Alt-Backspace, FocusGained/Lost, SGR mouse.
    p.feed(b"\x1b[13;2u\x1b[127;5u\x1b\x7f\x1b[I\x1b[O\x1b[<0;5;3M", now);
    assert_eq!(p.next_event(), Some(InputEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT))));
    assert_eq!(p.next_event(), Some(InputEvent::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL))));
    assert_eq!(p.next_event(), Some(InputEvent::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT))));
    assert_eq!(p.next_event(), Some(InputEvent::FocusGained));
    assert_eq!(p.next_event(), Some(InputEvent::FocusLost));
    assert_eq!(
        p.next_event(),
        Some(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row: 2,
            modifiers: KeyModifiers::NONE,
        }))
    );

    // Bracketed paste within cap, with end marker split across feeds.
    p.feed(b"\x1b[200~hello\x1b[20", now);
    assert_eq!(p.next_event(), None);
    p.feed(b"1~", now);
    assert_eq!(p.next_event(), Some(InputEvent::Paste("hello".into())));

    // Bare ESC waits for disambiguation window then flushes cleanly as KeyCode::Esc.
    p.feed(b"\x1b", now);
    assert_eq!(p.next_event(), None);
    assert!(p.esc_timeout(now).is_some());
    assert!(p.flush_esc(now + Duration::from_millis(30)));
    assert_eq!(p.next_event(), Some(InputEvent::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))));

    // Oversized paste (100 bytes > 16 byte cap) drops buffer, emits PasteTooLarge, and resyncs cleanly for a later 'z'.
    p.feed(b"\x1b[200~", now);
    for _ in 0..10 {
        p.feed(b"0123456789", now);
    }
    p.feed(b"\x1b[201~", now);
    p.feed(b"z", now);
    assert_eq!(p.next_event(), Some(InputEvent::PasteTooLarge));
    assert_eq!(p.next_event(), Some(InputEvent::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE))));
}

#[test]
fn word_delete_shift_return_and_scroll_context_margin() {
    let root = fixture("word-del-scrolloff");
    let big = (1..=30).map(|i| format!("line {i} alpha beta\n")).collect::<String>();
    fs::write(root.join("big.txt"), &big).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "big.txt");
    let _term = draw_at(&mut app, 80, 12); // text height = 10 -> scrolloff margin = 2

    // Move down to row 8 (line index 8): scrolloff=2 keeps lines 9 and 10 visible below, so top advances from 0 to 1.
    for _ in 0..8 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(cur(&app).line, 8);
    assert_eq!(app.doc.as_ref().unwrap().top, 1, "scrolloff keeps 2 context rows below cursor");

    // Word delete in editor: End, Ctrl-Backspace deletes "beta", Ctrl-W deletes "alpha", Ctrl-Z restores "alpha".
    press(&mut app, KeyCode::End);
    app.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL));
    assert_eq!(app.doc.as_ref().unwrap().buf.lines[8], "line 9 alpha ");
    ctrl(&mut app, 'w');
    assert_eq!(app.doc.as_ref().unwrap().buf.lines[8], "line 9 ");
    ctrl(&mut app, 'z');
    assert_eq!(app.doc.as_ref().unwrap().buf.lines[8], "line 9 alpha ");

    // Shift-Return (CSI u from foot) inserts a newline in the editor.
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    assert_eq!(cur(&app), Pos::new(9, 0));

    // Forward word delete with Alt-Delete.
    app.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::ALT));
    assert_eq!(app.doc.as_ref().unwrap().buf.lines[8], " 9 alpha ");

    // Word delete and Alt-Left in path bar and Find bar.
    ctrl(&mut app, 'l');
    let bar_before = app.bar.as_ref().unwrap().text().to_string();
    app.bar.as_mut().unwrap().set(format!("{bar_before}/foo/bar_baz"));
    app.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT));
    assert_eq!(app.bar.as_ref().unwrap().text(), format!("{bar_before}/foo/"));
    press(&mut app, KeyCode::Esc);

    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "desktop")]
#[test]
fn alt_o_external_open_and_overlapping_unicode_find() {
    // Overlapping rejected grapheme candidates no longer hide valid matches.
    let zwj = Buffer::new("\u{1f469}\u{200d}\u{1f469}\u{1f469}\u{1f469}");
    assert_eq!(zwj.find("\u{1f469}\u{1f469}"), [Pos::new(0, 3)]);
    let comb = Buffer::new("a\u{301}a\u{301}a");
    assert_eq!(comb.find("a\u{301}a"), [Pos::new(0, 2)]);

    // Alt-O records the selected tree item and the open edited file.
    let root = fixture("alt-o-open");
    let mut app = App::new(root.clone());
    pick(&mut app, "a.rs");
    app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT));
    assert!(until(&mut app, |app| !app.busy()));
    assert!(matches!(app.msg, Some((ref m, Tone::Named(_))) if m.ends_with(" open requested")), "{:?}", app.msg);
    let opened = crate::app::EXTERNAL_OPENED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(opened.contains(&(root.join("a.rs"), "xdg-open", &[][..])), "{:?}", *opened);
    drop(opened);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn slow_pool_caps_background_workers_without_starving_interactive_work() {
    crate::slow::verify_admission_policy();
    // Live round-trip through both spawn_bg and interactive spawn.
    let (tx1, rx1) = crate::slow::once();
    assert!(crate::slow::spawn_bg(&PathBuf::from("__slow_bg_live"), move || tx1.send(1)));
    let (tx2, rx2) = crate::slow::once();
    assert!(crate::slow::spawn(&PathBuf::from("__slow_ui_live"), move || tx2.send(2)));
    assert_eq!(rx1.recv_timeout(Duration::from_secs(1)), Ok(1));
    assert_eq!(rx2.recv_timeout(Duration::from_secs(1)), Ok(2));
}

#[cfg(feature = "watch")]
#[test]
fn linux_inotify_watcher_and_trash_symlink_rejection() {
    use std::os::unix::fs::symlink;
    let root = fixture("linux-watch-trash");

    // inotify detects file creation inside a watched local directory.
    let mut watcher = crate::watch::Watcher::new().expect("inotify available");
    watcher.sync([root.clone()]);
    assert!(watcher.fully_watched());
    fs::write(root.join("touched.txt"), "hi").unwrap();
    let hit = watcher.drain();
    assert!(hit.dirs.contains(&root) || hit.overflow, "expected inotify event for {root:?}");

    // Trash refuses a symlinked `files` directory and a group/world-writable Trash hierarchy.
    let victim = root.join("victim.txt");
    fs::write(&victim, "keep").unwrap();
    let sym_trash = root.join("sym-trash");
    let decoy = root.join("decoy");
    fs::create_dir_all(&decoy).unwrap();
    fs::create_dir_all(sym_trash.join("info")).unwrap();
    symlink(&decoy, sym_trash.join("files")).unwrap();
    assert!(crate::trash::put_in(&victim, &sym_trash).is_err());
    assert!(victim.exists(), "victim stays untouched when Trash/files is a symlink");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_trash_that_other_users_can_reach_is_made_private_before_the_move() {
    // Trash folders that the user owns and that group or other users can open, read or write become mode 700
    // before the item moves, so an item from a private folder stays private.
    use std::os::unix::fs::PermissionsExt;
    let root = fixture("trashopen");
    let trash = root.join("Trash");
    let modes = [(trash.clone(), 0o755), (trash.join("files"), 0o777), (trash.join("info"), 0o750)];
    for (dir, mode) in &modes {
        fs::create_dir_all(dir).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(*mode)).unwrap();
    }
    crate::trash::put_in(&root.join("a.rs"), &trash).unwrap();
    for (dir, _) in &modes {
        assert_eq!(fs::metadata(dir).unwrap().permissions().mode() & 0o7777, 0o700, "{dir:?}");
    }
    assert!(trash.join("files/a.rs").is_file() && !root.join("a.rs").exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_trash_folder_that_stays_shared_after_the_mode_change_is_refused() {
    // vfat with `quiet` takes the mode change and keeps the mode, so frn checks the mode that it reads
    // again, and refuses a folder that other users can still open.
    // SAFETY: `geteuid` only reads the id of this process.
    let me = unsafe { libc::geteuid() };
    let verify = |uid, mode, repaired| {
        let path = std::path::Path::new("/mnt/usb/.Trash-1000");
        crate::trash::verify_private(uid, libc::S_IFDIR | mode, path, repaired)
    };
    assert!(verify(me, 0o755, false).is_ok(), "before the change the mode is not checked");
    for mode in [0o755, 0o2700, 0o1700, 0o600] {
        let err = verify(me, mode, true).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains(&format!("keeps mode {mode:o}")), "{err}");
    }
    assert!(verify(me, 0o700, true).is_ok());
    assert!(verify(me + 1, 0o700, false).is_err(), "another user's folder");
}

#[test]
fn watch_dirs_prioritizes_active_files_and_root() {
    let root = fixture("watch-priority");
    let sub_a = root.join("alpha");
    let sub_b = root.join("beta");
    fs::create_dir_all(&sub_a).unwrap();
    fs::create_dir_all(&sub_b).unwrap();
    fs::write(sub_a.join("open.txt"), "doc\n").unwrap();
    fs::write(sub_b.join("view.txt"), "preview\n").unwrap();
    let mut app = App::new_at(root.clone(), Some((sub_a.join("open.txt"), None)));
    assert!(until(&mut app, |a| !a.busy()));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    pick(&mut app, "beta");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.busy()));
    pick(&mut app, "view.txt");
    assert!(until(&mut app, |a| !a.busy()));

    let dirs = app.watch_dirs();
    assert_eq!(dirs.first(), Some(&sub_a), "active document parent goes first");
    assert_eq!(dirs.get(1), Some(&sub_b), "active preview parent goes second");
    assert_eq!(dirs.get(2), Some(&root), "tree root goes third");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn unix_mouse_enable_skips_all_motion_hover_tracking() {
    let on = std::str::from_utf8(crate::term::SHOW).unwrap();
    assert!(on.contains("\x1B[?1000h") && on.contains("\x1B[?1002h") && on.contains("\x1B[?1006h"));
    assert!(!on.contains("1003"), "all-motion hover tracking should stay disabled: {on:?}");

    let off = std::str::from_utf8(crate::term::HIDE).unwrap();
    assert!(off.contains("\x1B[?1006l") && off.contains("\x1B[?1002l") && off.contains("\x1B[?1000l"));
    assert!(!off.contains("1003"), "the cleanup should stay symmetric: {off:?}");
}

#[test]
fn the_cleanup_undoes_every_display_mode_and_ends_a_cut_frame_first() {
    // Kitty keyboard reporting (`CSI > 3 u`) and xterm modifyOtherKeys (`CSI > 4 ; 2 m`) go on on the alt screen, and
    // off (`CSI > 4 ; 0 m`, `CSI < u`) before `?1049l`.
    let on = std::str::from_utf8(crate::term::SHOW).unwrap();
    let off = std::str::from_utf8(crate::term::HIDE).unwrap();
    // CAN ends a cut escape sequence, then DEC 2026, the key modes off on alt screen, alt screen leave, and SGR reset.
    assert!(off.starts_with("\x18\x1B[?2026l\x1B[>4;0m\x1B[<u\x1B[?1049l\x1B[0m"), "the cleanup order: {off:?}");
    let dec_on = on.strip_suffix("\x1B[>3u\x1B[>4;2m").expect("SHOW ends with the key modes on alt screen");
    assert!(on.find("\x1B[?1049h").unwrap() < on.find("\x1B[>3u").unwrap());
    assert!(off.find("\x1B[<u").unwrap() < off.find("\x1B[?1049l").unwrap());
    for mode in dec_on.split("\x1B[?").filter(|m| !m.is_empty()) {
        // `h` sets a DEC mode and `l` resets it; SHOW resets one (25, the cursor), so HIDE sets it again.
        let undo = match mode.split_at(mode.len() - 1) {
            (n, "h") => format!("\x1B[?{n}l"),
            (n, "l") => format!("\x1B[?{n}h"),
            _ => panic!("SHOW holds only DEC mode changes and the key modes: {on:?}"),
        };
        assert!(off.contains(&undo), "mode {mode} is not undone: {off:?}");
    }
}

#[cfg(feature = "extras")]
#[test]
fn mousewheel_and_ctrl_left_move_cleanly_between_path_bar_and_tree() {
    let root = fixture("wheel-pathbar");
    let mut app = App::new(root.clone());
    draw_at(&mut app, 80, 12);

    // Open a file, then select the root from the first item via the mouse wheel.
    open_file(&mut app, "z.toml");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    press(&mut app, KeyCode::Home);
    assert_eq!(app.tree.sel, 0);
    mouse(&mut app, MouseEventKind::ScrollUp, 2, 2);
    assert!(app.tree.root_selected && app.bar.is_none(), "ScrollUp at row 0 selects the root");
    press(&mut app, KeyCode::Right);

    // Scrolling up further in the path bar neither changes tree selection nor swaps the right-pane view.
    let before_view = app.view.as_ref().map(|v| v.path.clone());
    mouse(&mut app, MouseEventKind::ScrollUp, 2, 0);
    assert!(app.bar.is_some() && app.tree.sel == 0);
    assert_eq!(app.view.as_ref().map(|v| v.path.clone()), before_view);

    // Scrolling down over the path bar row (or over the tree) closes the bar and highlights row 0, then walks down.
    mouse(&mut app, MouseEventKind::ScrollDown, 45, 0);
    assert!(app.bar.is_none() && app.focus == Focus::Tree && app.tree.sel == 0 && app.tree.top == 0);
    mouse(&mut app, MouseEventKind::ScrollDown, 2, 2);
    assert_eq!(app.tree.sel, 1);

    // Ctrl-Left from the path bar returns focus to the tree at its saved row; second Ctrl-Left reveals the open file.
    ctrl(&mut app, 'l');
    assert!(app.bar.is_some());
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert!(app.bar.is_none() && app.focus == Focus::Tree && app.tree.sel == 1);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"));

    // Ctrl-Right from the path bar closes the bar and focuses the open file in the edit pane.
    ctrl(&mut app, 'l');
    assert!(app.bar.is_some());
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert!(app.bar.is_none() && app.focus == Focus::Edit);

    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "desktop")]
#[test]
fn image_header_metadata_parsing_covers_formats_and_rejects_malformed_input() {
    use crate::preview::{ImageInfo, parse_image};

    // PNG valid + truncated/zero dims.
    let mut png = Vec::from(&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..]);
    png.extend_from_slice(&1920u32.to_be_bytes());
    png.extend_from_slice(&1080u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]);
    assert_eq!(
        parse_image(&png, png.len() as u64),
        Some(ImageInfo { format: "PNG", dims: Some((1920, 1080)), size: png.len() as u64 })
    );
    assert_eq!(parse_image(b"\x89PNG\r\n\x1a\n\0\0", 10), Some(ImageInfo { format: "PNG", dims: None, size: 10 }));

    // JPEG with APP1 EXIF holding a fake embedded thumbnail SOF0 (160x120) before the real SOF2 (640x480).
    let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x0D];
    jpg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 8, 0, 120, 0, 160, 3, 1]); // inside APP1 payload (11 bytes)
    jpg.extend_from_slice(&[0xFF, 0xFF, 0xC2, 0x00, 0x0B, 8]); // padded 0xFF + progressive SOF2
    jpg.extend_from_slice(&480u16.to_be_bytes());
    jpg.extend_from_slice(&640u16.to_be_bytes());
    jpg.extend_from_slice(&[3, 1, 0xFF, 0xD9]);
    assert_eq!(
        parse_image(&jpg, jpg.len() as u64),
        Some(ImageInfo { format: "JPEG", dims: Some((640, 480)), size: jpg.len() as u64 })
    );
    // Malformed seg_len < 2 must stop cleanly without panicking or looping.
    assert_eq!(parse_image(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x01, 0xFF, 0xD9], 8).unwrap().dims, None);

    // GIF89a.
    let mut gif = Vec::from(&b"GIF89a"[..]);
    gif.extend_from_slice(&320u16.to_le_bytes());
    gif.extend_from_slice(&240u16.to_le_bytes());
    gif.extend_from_slice(&[0xF7, 0, 0]);
    assert_eq!(parse_image(&gif, gif.len() as u64).unwrap().dims, Some((320, 240)));

    // WebP lossy (VP8 ), lossless (VP8L), and extended (VP8X).
    let mut vp8 = Vec::from(&b"RIFF\x20\0\0\0WEBPVP8 \x14\0\0\0\0\0\0\x9d\x01\x2a"[..]);
    vp8.extend_from_slice(&800u16.to_le_bytes());
    vp8.extend_from_slice(&600u16.to_le_bytes());
    assert_eq!(parse_image(&vp8, 40), Some(ImageInfo { format: "WebP", dims: Some((800, 600)), size: 40 }));

    let mut vp8l = Vec::from(&b"RIFF\x18\0\0\0WEBPVP8L\x0c\0\0\0\x2f"[..]);
    vp8l.extend_from_slice(&(511u32 | (255u32 << 14)).to_le_bytes());
    assert_eq!(parse_image(&vp8l, 32), Some(ImageInfo { format: "WebP", dims: Some((512, 256)), size: 32 }));

    let mut vp8x = Vec::from(&b"RIFF\x1e\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0"[..]);
    vp8x.extend_from_slice(&3999u32.to_le_bytes()[..3]);
    vp8x.extend_from_slice(&2999u32.to_le_bytes()[..3]);
    assert_eq!(parse_image(&vp8x, 38), Some(ImageInfo { format: "WebP", dims: Some((4000, 3000)), size: 38 }));

    // BMP gives its size from a DIB header of 40 B or more (a negative height is a top-down image).
    let mut bmp = Vec::from(&b"BM"[..]);
    bmp.extend_from_slice(&128u32.to_le_bytes());
    bmp.extend_from_slice(&[0, 0, 0, 0]);
    bmp.extend_from_slice(&54u32.to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&640i32.to_le_bytes());
    bmp.extend_from_slice(&(-480i32).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&24u16.to_le_bytes());
    assert_eq!(parse_image(&bmp, 128), Some(ImageInfo { format: "BMP", dims: Some((640, 480)), size: 128 }));
    bmp[14] = 12; // An OS/2 core header: no size.
    assert_eq!(parse_image(&bmp, 128), Some(ImageInfo { format: "BMP", dims: None, size: 128 }));
    assert_eq!(parse_image(&bmp[..25], 25), None, "a cut BMP header");
    // AVIF wins over a generic HEIF major brand; HEIC and HEIF give their own format.
    let avif = b"\0\0\0\x18ftypmif1\0\0\0\0miafavif";
    assert_eq!(parse_image(avif, 64), Some(ImageInfo { format: "AVIF", dims: None, size: 64 }));
    let fmt = |b: &[u8]| parse_image(b, 64).map(|i| (i.format, i.dims));
    assert_eq!(fmt(b"\0\0\0\x14ftypheic\0\0\0\0heic"), Some(("HEIC", None)));
    assert_eq!(fmt(b"\0\0\0\x18ftypmif1\0\0\0\0mif1hevc"), Some(("HEIC", None)));
    assert_eq!(fmt(b"\0\0\0\x14ftypmsf1\0\0\0\0msf1"), Some(("HEIF", None)));
    assert_eq!(fmt(b"\0\0\0\x14ftypisom\0\0\0\0mp41"), None, "an MP4 is not an image");
    assert_eq!(fmt(b"II\x2A\0\x08\0\0\0"), Some(("TIFF", None)));
    assert_eq!(fmt(b"MM\0\x2A\0\0\0\x08"), Some(("TIFF", None)));
    assert_eq!(fmt(b"\0\0\x01\0\x01\0\x10\x10"), Some(("ICO", None)));
    assert_eq!(fmt(b"\0\0\x01\0\0\0"), None, "an ICO with no images");
    assert_eq!(fmt(b"\xFF\x0A\xFA\x7F"), Some(("JXL", None)));
    assert_eq!(fmt(b"\0\0\0\x0CJXL \r\n\x87\n\0\0"), Some(("JXL", None)));
    assert_eq!(parse_image(&[0, 1, 2], 3), None);
    for ext in ["avif", "bmp", "tif", "TIFF", "ico", "heic", "heif", "jxl"] {
        assert!(crate::preview::is_image_ext(Path::new(&format!("a.{ext}"))), "{ext}");
    }
    assert!(!crate::preview::is_image_ext(Path::new("a.svg")));
}

#[cfg(feature = "desktop")]
#[test]
fn enter_opens_a_confirmed_video_or_audio_with_xdg_open_and_never_a_text_body_or_a_polyglot() {
    let root = fixture("video-open");
    let mp4 = b"\0\0\0\x18ftypisom\0\0\x02\0isommp41";
    fs::write(root.join("clip.mp4"), mp4).unwrap();
    fs::write(root.join("clip.bat"), mp4).unwrap();
    fs::write(root.join("note.mp4"), "not a video\n").unwrap();
    fs::write(root.join("song.mp3"), b"\xFF\xFB\x90\x64\0\0\0\0").unwrap();
    fs::write(root.join("note.wav"), "not audio\n").unwrap();
    fs::write(root.join("flac.txt"), b"fLaC\0\0\0\x22\x10\0").unwrap();
    let enter = |app: &mut App, name: &str| {
        app.focus = Focus::Tree;
        pick(app, name);
        assert!(until(app, |a| !a.busy()));
        press(app, KeyCode::Enter);
        assert!(until(app, |a| !a.busy()));
    };
    let mut app = App::new(root.clone());
    enter(&mut app, "clip.mp4");
    assert!(matches!(app.msg, Some((ref m, _)) if m == "clip.mp4 open requested"), "{:?}", app.msg);
    enter(&mut app, "song.mp3");
    assert!(matches!(app.msg, Some((ref m, _)) if m == "song.mp3 open requested"), "{:?}", app.msg);
    let line = "MP3 audio, 8 B · Enter or Alt-O: external";
    assert_eq!(app.view.as_ref().map(|v| &v.content), Some(&Content::Media("audio", line.into())));
    for name in ["clip.bat", "flac.txt", "note.wav", "note.mp4"] {
        enter(&mut app, name);
    }
    let opened = crate::app::EXTERNAL_OPENED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let opened: Vec<_> = opened.into_iter().filter(|o| o.0.starts_with(&root)).collect();
    assert!(root.is_absolute());
    let want = [(root.join("clip.mp4"), "xdg-open", &[][..]), (root.join("song.mp3"), "xdg-open", &[][..])];
    assert_eq!(opened, want, "only the confirmed video and audio launch, both with xdg-open");
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("note.mp4")), "a text .mp4 is edited");
}

#[cfg(feature = "desktop")]
#[test]
fn a_video_or_audio_file_over_16_mb_previews_as_one_media_line() {
    let root = fixture("video-preview");
    let heads = [("clip.mkv", &b"\x1A\x45\xDF\xA3\x01\0"[..]), ("fake.mkv", b"plain text"), ("song.flac", b"fLaC")];
    for (name, head) in heads {
        fs::write(root.join(name), head).unwrap();
        fs::File::options().write(true).open(root.join(name)).unwrap().set_len(20 << 20).unwrap();
    }
    let line = "MKV video, 20.0 MB · Enter or Alt-O: external";
    let load = |name: &str| preview::load(&root.join(name), PREVIEW_BYTES);
    let audio = "FLAC audio, 20.0 MB · Enter or Alt-O: external";
    assert_eq!(load("clip.mkv"), Content::Media("video", line.into()));
    assert_eq!(load("song.flac"), Content::Media("audio", audio.into()));
    assert_eq!(load("fake.mkv"), Content::Note("file too large to open, 20.0 MB · Alt-O: external".into()));
    let mut app = App::new(root);
    for (name, line) in [("clip.mkv", line), ("song.flac", audio)] {
        pick(&mut app, name);
        assert!(until(&mut app, |a| !a.busy()));
        assert!(screen_row(&draw_at(&mut app, 100, 4), 1).contains(line), "{name}");
    }
}

#[cfg(feature = "desktop")]
#[test]
fn enter_opens_verified_documents_archives_and_omarchy_images_with_xdg_open_and_never_a_spoof() {
    let root = fixture("omarchy46-open");
    let mut bmp = Vec::from(&b"BM\x80\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0"[..]);
    bmp.extend_from_slice(&[640i32.to_le_bytes(), (-480i32).to_le_bytes(), [1, 0, 24, 0]].concat());
    let mut tar = vec![b'a'; 512];
    tar[257..263].copy_from_slice(b"ustar\0");
    let pk = &b"PK\x03\x04\x14\0\x06\0\0\0"[..];
    let files: [(&str, &[u8]); 22] = [
        ("doc.pdf", b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n"),
        ("report.docx", pk),
        ("notes.odt", pk),
        ("memo.rtf", b"{\\rtf1\\ansi hello}\n"),
        ("bundle.zip", pk),
        ("pack.7z", b"7z\xBC\xAF\x27\x1C\0\x04"),
        ("logs.gz", b"\x1F\x8B\x08\0\0\0\0\0"),
        ("src.tar", &tar),
        ("pic.bmp", &bmp),
        ("scan.tiff", b"II\x2A\0\x08\0\0\0"),
        ("fav.ico", b"\0\0\x01\0\x01\0\x10\x10"),
        ("photo.heic", b"\0\0\0\x14ftypheic\0\0\0\0mif1"),
        ("art.jxl", b"\xFF\x0A\xFA\x7F\0"),
        ("big.pdf", b"%PDF-1.4\n"),
        ("big.zip", pk),
        // Spoofs: the extension without its header, or the header under another extension.
        ("fake.pdf", b"not a pdf\n"),
        ("fake.zip", b"PK\x05\x05\0\0"),
        ("fake.docx", b"%PDF-1.7\n\0"),
        ("fake.bmp", b"BM\0\0\0"),
        ("fake.heic", b"\0\0\0\x14ftypisom\0\0\0\0mp41"),
        ("doc.bat", b"%PDF-1.7\n\0"),
        ("app.ts", b"const x: number = 1;\n"),
    ];
    for (name, bytes) in files {
        fs::write(root.join(name), bytes).unwrap();
    }
    for name in ["big.pdf", "big.zip"] {
        fs::File::options().write(true).open(root.join(name)).unwrap().set_len(20 << 20).unwrap();
    }
    let load = |name: &str| preview::load(&root.join(name), PREVIEW_BYTES);
    let media = |kind, line: &str| Content::Media(kind, format!("{line} · Enter or Alt-O: external"));
    assert_eq!(load("doc.pdf"), media("document", "PDF document, 15 B"));
    assert_eq!(load("src.tar"), media("archive", "TAR archive, 512 B"));
    assert_eq!(load("big.pdf"), media("document", "PDF document, 20.0 MB"));
    assert_eq!(load("big.zip"), media("archive", "ZIP archive, 20.0 MB"));
    assert!(matches!(load("pic.bmp"), Content::Image(ref i) if i.format == "BMP" && i.dims == Some((640, 480))));
    assert!(matches!(load("app.ts"), Content::Text { .. }), "TypeScript is not an MPEG-TS video");
    let mut app = App::new(root.clone());
    for (name, _) in files {
        app.focus = Focus::Tree;
        pick(&mut app, name);
        assert!(until(&mut app, |a| !a.busy()));
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| !a.busy()));
        if !name.starts_with("fake") && name != "doc.bat" && name != "app.ts" {
            assert!(
                matches!(app.msg, Some((ref m, _)) if *m == format!("{name} open requested")),
                "{name}: {:?}",
                app.msg
            );
        }
    }
    let opened = crate::app::EXTERNAL_OPENED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let opened: Vec<_> = opened.into_iter().filter(|o| o.0.starts_with(&root)).collect();
    let want: Vec<_> = files[..15].iter().map(|(name, _)| (root.join(name), "xdg-open", &[][..])).collect();
    assert_eq!(opened, want, "only verified files launch, all with xdg-open");
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("app.ts")), "a .ts file is edited");
}

#[cfg(feature = "desktop")]
#[test]
fn office_ebook_archive_alias_and_video_headers_preview_as_external_and_spoofs_do_not() {
    let root = fixture("more-formats");
    let pk = &b"PK\x03\x04\x14\0\x06\0\0\0"[..];
    let files: [(&str, &[u8], Option<&str>); 18] = [
        ("sheet.xlsx", pk, Some("document")),
        ("deck.pptx", pk, Some("document")),
        ("calc.ODS", pk, Some("document")),
        ("show.odp", pk, Some("document")),
        ("book.epub", pk, Some("document")),
        ("pack.rar", b"Rar!\x1A\x07\x01\0", Some("archive")),
        ("src.tgz", b"\x1F\x8B\x08\0", Some("archive")),
        ("src.txz", b"\xFD7zXZ\0\0", Some("archive")),
        ("src.tzst", b"\x28\xB5\x2F\xFD\0", Some("archive")),
        ("src.tbz2", b"BZh91AY", Some("archive")),
        ("clip.flv", b"FLV\x01\x05", Some("video")),
        ("clip.ogv", b"OggS\0\x02", Some("video")),
        // Spoofs and boundaries: a header one byte short, another family's header, and no header at all.
        ("short.rar", b"Rar!\x1A", None),
        ("zip.epub", b"PK\x05\x06\0\0", None),
        ("gz.txz", b"\x1F\x8B\x08\0", None),
        ("ogg.flv", b"OggS\0\x02", None),
        ("text.ogv", b"just text\n", None),
        ("empty.tgz", b"", None),
    ];
    for (name, bytes, _) in files {
        fs::write(root.join(name), bytes).unwrap();
    }
    for (name, bytes, kind) in files {
        let got = preview::load(&root.join(name), PREVIEW_BYTES);
        let ext = name.rsplit('.').next().unwrap().to_ascii_uppercase();
        let size = format!("{} B", bytes.len());
        match kind {
            Some(kind) => {
                let line = format!("{ext} {kind}, {size} \u{b7} Enter or Alt-O: external");
                assert_eq!(got, Content::Media(kind, line), "{name}");
            }
            None => assert!(!matches!(got, Content::Media(..)), "{name}: {got:?}"),
        }
        assert!(preview::external_ext(&root.join(name)), "{name}: Enter waits for its preview");
    }
    // A large file of each new family still shows one external line.
    for (name, head, line) in [("big.rar", &b"Rar!\x1A\x07\0"[..], "RAR archive"), ("big.xlsx", pk, "XLSX document")] {
        fs::write(root.join(name), head).unwrap();
        fs::File::options().write(true).open(root.join(name)).unwrap().set_len(20 << 20).unwrap();
        let want = format!("{line}, 20.0 MB \u{b7} Enter or Alt-O: external");
        assert!(
            matches!(preview::load(&root.join(name), PREVIEW_BYTES), Content::Media(_, ref l) if *l == want),
            "{name}"
        );
    }
    // Text and source files never wait on Enter for a preview.
    for name in ["app.ts", "notes.txt", "Makefile", "a.rs", "x.tar.bak"] {
        assert!(!preview::external_ext(Path::new(name)), "{name}");
    }
}

/// Selects `name` and starts its preview with no wait, as a key after a filter does, so a held read stays in flight.
#[cfg(feature = "desktop")]
fn select_held(app: &mut App, name: &str) {
    app.tree.root_selected = false;
    app.tree.sel = app.tree.rows.iter().position(|r| r.name == name).unwrap();
    app.preview_in_test(Duration::ZERO);
}

/// Releases `path` on another thread a little later, while the main thread waits in a key.
#[cfg(feature = "desktop")]
fn release_soon(path: &Path) -> std::thread::JoinHandle<()> {
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        release(&path);
    })
}

#[cfg(feature = "desktop")]
#[test]
fn enter_during_a_held_preview_read_waits_for_it_and_never_edits_an_external_file() {
    let root = fs::canonicalize(fixture("enter-held")).unwrap();
    let files: [(&str, &[u8]); 3] = [
        ("memo.rtf", b"{\\rtf1\\ansi hello}\n"),
        ("memo.gz", b"\x1F\x8B\x08\0\0\0\0\0"),
        ("app.ts", b"const x = 1;\n"),
    ];
    for (name, bytes) in files {
        fs::write(root.join(name), bytes).unwrap();
    }
    let launched = || -> Vec<PathBuf> {
        let opened = crate::app::EXTERNAL_OPENED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        opened.into_iter().map(|o| o.0).filter(|p| p.starts_with(&root)).collect()
    };
    let (rtf, gz, ts, sub) = (root.join("memo.rtf"), root.join("memo.gz"), root.join("app.ts"), root.join("A"));
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    // The read of the RTF waits off screen behind the preview of another file. Enter waits for it and opens it.
    app.tree.root_selected = false;
    pick(&mut app, "app.ts");
    assert!(until(&mut app, |a| !a.busy()));
    hold(&rtf);
    select_held(&mut app, "memo.rtf");
    assert_eq!(app.preview_reads(), (true, false));
    let done = release_soon(&rtf);
    press(&mut app, KeyCode::Enter);
    done.join().unwrap();
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!((launched(), app.doc.is_none()), (vec![rtf.clone()], true), "{:?}", app.msg);
    assert_eq!(msg(&app), "memo.rtf open requested");
    // With no preview shown, the read of the gzip file is the view's own. Enter waits for it too.
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Up);
    assert!(app.tree.root_selected && app.view.is_none());
    hold(&gz);
    select_held(&mut app, "memo.gz");
    assert_eq!(app.preview_reads(), (false, true));
    let done = release_soon(&gz);
    press(&mut app, KeyCode::Enter);
    done.join().unwrap();
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!((launched(), app.doc.is_none()), (vec![rtf.clone(), gz.clone()], true), "{:?}", app.msg);
    // A read that does not end within the wait opens nothing, and nothing opens after a move or a root change.
    app.tree.root_selected = false;
    pick(&mut app, "app.ts");
    assert!(until(&mut app, |a| !a.busy()));
    hold(&rtf);
    select_held(&mut app, "memo.rtf");
    press(&mut app, KeyCode::Enter);
    assert_eq!(msg(&app), "still loading the preview: press Enter again");
    assert!(app.doc.is_none() && app.prompt.is_none());
    app.tree.root_selected = false;
    pick(&mut app, "app.ts");
    release(&rtf);
    assert!(until(&mut app, |a| !a.busy()));
    hold(&rtf);
    select_held(&mut app, "memo.rtf");
    press(&mut app, KeyCode::Enter);
    assert_eq!(msg(&app), "still loading the preview: press Enter again");
    bar_type(&mut app, &plain_path(&sub));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.tree.root == sub && !a.tree.busy()));
    release(&rtf);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!((launched().len(), app.doc.is_none()), (2, true), "nothing more opens: {:?}", app.msg);
    // Back in the folder, Enter on the settled RTF opens it once.
    bar_type(&mut app, &plain_path(&root));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.tree.root == root && !a.busy()));
    app.tree.root_selected = false;
    pick(&mut app, "memo.rtf");
    assert!(until(&mut app, |a| !a.busy()));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(launched(), vec![rtf.clone(), gz, rtf]);
    // TypeScript is text: Enter opens it in the editor once its held read ends.
    hold(&ts);
    select_held(&mut app, "app.ts");
    let done = release_soon(&ts);
    press(&mut app, KeyCode::Enter);
    done.join().unwrap();
    assert!(until(&mut app, |a| !a.busy() && a.doc.is_some()), "{:?}", app.msg);
    assert_eq!((app.doc.as_ref().map(|d| d.path.clone()), launched().len()), (Some(ts), 3));
}

#[cfg(feature = "desktop")]
#[test]
fn enter_during_a_held_preview_refresh_never_trusts_stale_content() {
    let root = fs::canonicalize(fixture("enter-refresh-held")).unwrap();
    let (rtf, gz, ts, sub) = (root.join("memo.rtf"), root.join("memo.gz"), root.join("app.ts"), root.join("A"));
    fs::write(&rtf, b"plain rtf\n").unwrap();
    fs::write(&gz, b"plain gz\n").unwrap();
    fs::write(&ts, b"const x = 1;\n").unwrap();
    let launched = || -> Vec<PathBuf> {
        let opened = crate::app::EXTERNAL_OPENED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        opened.into_iter().map(|o| o.0).filter(|p| p.starts_with(&root)).collect()
    };
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    app.tree.root_selected = false;

    // 1. Plain text memo.rtf / memo.gz replaced with matching header during a held refresh must stay loading on Enter
    //    and never open in the editor (nor report binary file error); after release, Enter opens externally.
    let mut expected = Vec::new();
    for (name, path, bytes) in
        [("memo.rtf", &rtf, &b"{\\rtf1\\ansi hello}\n"[..]), ("memo.gz", &gz, &b"\x1F\x8B\x08\0\0\0\0\0"[..])]
    {
        pick(&mut app, name);
        assert!(until(&mut app, |a| !a.busy()));
        assert!(matches!(app.view.as_ref().map(|v| &v.content), Some(Content::Text { .. })));
        hold(path);
        let guard = Unhold(path.clone());
        fs::write(path, bytes).unwrap();
        app.refresh_watched_hit(&[], std::slice::from_ref(path), &|| false);
        assert_eq!(app.preview_reads(), (false, true));
        press(&mut app, KeyCode::Enter);
        assert_eq!(msg(&app), "still loading the preview: press Enter again");
        assert!(app.doc.is_none() && app.prompt.is_none(), "{:?}", app.msg);
        assert_eq!(launched(), expected);
        release(path);
        drop(guard);
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| !a.busy()));
        expected.push(path.clone());
        assert_eq!((launched(), app.doc.is_none()), (expected.clone(), true), "{:?}", app.msg);
        assert_eq!(msg(&app), format!("{name} open requested"));
    }

    // 2. Valid RTF replaced with plain text during a held refresh must not dispatch a stale or late external open.
    pick(&mut app, "memo.rtf");
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.view.as_ref().map(|v| &v.content), Some(Content::Media(..))));
    hold(&rtf);
    let guard = Unhold(rtf.clone());
    fs::write(&rtf, b"plain text now\n").unwrap();
    app.refresh_watched_hit(&[], std::slice::from_ref(&rtf), &|| false);
    assert_eq!(app.preview_reads(), (false, true));
    press(&mut app, KeyCode::Enter);
    assert_eq!(msg(&app), "still loading the preview: press Enter again");
    assert_eq!(launched(), expected);
    pick(&mut app, "app.ts");
    bar_type(&mut app, &plain_path(&sub));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.tree.root == sub && !a.tree.busy()));
    release(&rtf);
    drop(guard);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!((launched(), app.doc.is_none()), (expected, true), "no late external open: {:?}", app.msg);
}

#[cfg(feature = "desktop")]
#[test]
fn enter_with_queued_preview_retry_never_trusts_stale_content() {
    let root = fs::canonicalize(fixture("enter-retry-queued")).unwrap();
    let (rtf, ts, sub) = (root.join("memo.rtf"), root.join("app.ts"), root.join("A"));
    fs::write(&rtf, b"plain rtf\n").unwrap();
    fs::write(&ts, b"const x = 1;\n").unwrap();
    let launched = || -> Vec<PathBuf> {
        let opened = crate::app::EXTERNAL_OPENED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        opened.into_iter().map(|o| o.0).filter(|p| p.starts_with(&root)).collect()
    };
    let wait_idle_key = |p: &Path| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while crate::slow::now(p, || ()).is_none() {
            assert!(Instant::now() < deadline, "preview worker did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    app.tree.root_selected = false;

    // 1. Plain -> RTF: first refresh completes with stale plain text while a second watch hit is queued in `again.0`.
    pick(&mut app, "memo.rtf");
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.view.as_ref().map(|v| &v.content), Some(Content::Text { .. })));
    wait_idle_key(&rtf);
    fs::write(&rtf, b"plain rtf intermediate\n").unwrap();
    hold(&rtf);
    let guard = Unhold(rtf.clone());
    app.refresh_watched_hit(&[], std::slice::from_ref(&rtf), &|| false);
    assert_eq!(app.preview_reads(), (false, true));
    // Second watch hit while the first refresh is still in flight queues `again.0` for `memo.rtf`.
    app.refresh_watched_hit(&[], std::slice::from_ref(&rtf), &|| false);
    release(&rtf);
    drop(guard);
    wait_idle_key(&rtf);
    // Worker 1 has delivered its stale plain-text result into `view.job`; replace with real RTF before Enter.
    fs::write(&rtf, b"{\\rtf1\\ansi hello}\n").unwrap();
    press(&mut app, KeyCode::Enter);
    assert_eq!(msg(&app), "still loading the preview: press Enter again");
    assert_eq!(app.preview_reads(), (false, false), "first job drained without starting a duplicate read");
    assert!(app.doc.is_none() && app.prompt.is_none(), "must never open raw RTF in editor: {:?}", app.msg);
    assert!(launched().is_empty());
    // Next poll runs the queued `again.0` retry and settles to RTF; Enter then opens externally.
    app.poll(&|| false);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.view.as_ref().map(|v| &v.content), Some(Content::Media(..))));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!((launched(), app.doc.is_none()), (vec![rtf.clone()], true), "{:?}", app.msg);
    assert_eq!(msg(&app), "memo.rtf open requested");

    // 2. RTF -> Plain: first refresh completes with stale RTF while `again.0` is queued; Enter reports still-loading
    //    and never triggers a stale external launch after selection and root change.
    wait_idle_key(&rtf);
    fs::write(&rtf, b"{\\rtf1\\ansi hello 2}\n").unwrap();
    hold(&rtf);
    let guard = Unhold(rtf.clone());
    app.refresh_watched_hit(&[], std::slice::from_ref(&rtf), &|| false);
    assert_eq!(app.preview_reads(), (false, true));
    app.refresh_watched_hit(&[], std::slice::from_ref(&rtf), &|| false);
    release(&rtf);
    drop(guard);
    wait_idle_key(&rtf);
    fs::write(&rtf, b"plain text now\n").unwrap();
    hold(&rtf);
    let guard = Unhold(rtf.clone());
    press(&mut app, KeyCode::Enter);
    assert_eq!(msg(&app), "still loading the preview: press Enter again");
    assert_eq!(app.preview_reads(), (false, false));
    assert_eq!(launched(), vec![rtf.clone()]);
    app.poll(&|| false);
    pick(&mut app, "app.ts");
    bar_type(&mut app, &plain_path(&sub));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.tree.root == sub && !a.tree.busy()));
    release(&rtf);
    drop(guard);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!((launched(), app.doc.is_none()), (vec![rtf.clone()], true), "no stale external launch: {:?}", app.msg);
    // Back in the original root, settled plain memo.rtf opens in the editor with zero additional external launches.
    bar_type(&mut app, &plain_path(&root));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.tree.root == root && !a.busy()));
    app.tree.root_selected = false;
    pick(&mut app, "memo.rtf");
    assert!(until(&mut app, |a| !a.busy()));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && a.doc.is_some()), "{:?}", app.msg);
    assert_eq!((app.doc.as_ref().map(|d| d.path.clone()), launched()), (Some(rtf.clone()), vec![rtf]));
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "desktop")]
#[test]
fn enter_after_refused_preview_refresh_never_trusts_stale_content() {
    struct Unrefuse(PathBuf);
    impl Drop for Unrefuse {
        fn drop(&mut self) {
            refuse(&self.0, false);
        }
    }
    let root = fs::canonicalize(fixture("enter-refresh-refused")).unwrap();
    let (rtf, ts, sub) = (root.join("memo.rtf"), root.join("app.ts"), root.join("A"));
    fs::write(&rtf, b"plain rtf\n").unwrap();
    fs::write(&ts, b"const x = 1;\n").unwrap();
    let launched = || -> Vec<PathBuf> {
        let opened = crate::app::EXTERNAL_OPENED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        opened.into_iter().map(|o| o.0).filter(|p| p.starts_with(&root)).collect()
    };
    let wait_idle_key = |p: &Path| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while crate::slow::now(p, || ()).is_none() {
            assert!(Instant::now() < deadline, "preview worker did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    app.tree.root_selected = false;

    // 1. Plain -> RTF with refused refresh: Enter reports still-loading, never opens raw RTF in editor, and succeeds
    //    once `refuse` is lifted.
    pick(&mut app, "memo.rtf");
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.view.as_ref().map(|v| &v.content), Some(Content::Text { .. })));
    // Control: an unrefused watch hit on an unchanged file (`Ok(None)`) retains existing preview content.
    wait_idle_key(&rtf);
    app.refresh_watched_hit(&[], std::slice::from_ref(&rtf), &|| false);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.view.as_ref().map(|v| &v.content), Some(Content::Text { .. })));

    wait_idle_key(&rtf);
    fs::write(&rtf, b"{\\rtf1\\ansi hello}\n").unwrap();
    refuse(&rtf, true);
    let guard = Unrefuse(rtf.clone());
    app.refresh_watched_hit(&[], std::slice::from_ref(&rtf), &|| false);
    assert_eq!(app.preview_reads(), (false, false));
    assert_eq!(app.view.as_ref().map(|v| &v.content), Some(&Content::Note("loading".into())));
    drop(guard);
    app.set_defer_preview(true);
    press(&mut app, KeyCode::Enter);
    app.set_defer_preview(false);
    assert_eq!(msg(&app), "still loading the preview: press Enter again");
    assert!(app.doc.is_none() && app.prompt.is_none(), "must never open raw RTF in editor: {:?}", app.msg);
    assert!(launched().is_empty());
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.view.as_ref().map(|v| &v.content), Some(Content::Media(..))));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!((launched(), app.doc.is_none()), (vec![rtf.clone()], true), "{:?}", app.msg);
    assert_eq!(msg(&app), "memo.rtf open requested");

    // 2. RTF -> Plain with refused refresh: Enter stays loading, never dispatches a stale external open (even after
    //    selection/root change), and opens in the editor once `refuse` is lifted and settled.
    wait_idle_key(&rtf);
    fs::write(&rtf, b"plain text now\n").unwrap();
    refuse(&rtf, true);
    let guard = Unrefuse(rtf.clone());
    app.refresh_watched_hit(&[], std::slice::from_ref(&rtf), &|| false);
    assert_eq!(app.preview_reads(), (false, false));
    assert_eq!(app.view.as_ref().map(|v| &v.content), Some(&Content::Note("loading".into())));
    drop(guard);
    app.set_defer_preview(true);
    press(&mut app, KeyCode::Enter);
    app.set_defer_preview(false);
    assert_eq!(msg(&app), "still loading the preview: press Enter again");
    assert_eq!(launched(), vec![rtf.clone()]);
    pick(&mut app, "app.ts");
    bar_type(&mut app, &plain_path(&sub));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.tree.root == sub && !a.tree.busy()));
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!((launched(), app.doc.is_none()), (vec![rtf.clone()], true), "no stale external open: {:?}", app.msg);
    // Back in the original root, settled plain memo.rtf opens in the editor with zero additional external launches.
    bar_type(&mut app, &plain_path(&root));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.tree.root == root && !a.busy()));
    app.tree.root_selected = false;
    pick(&mut app, "memo.rtf");
    assert!(until(&mut app, |a| !a.busy()));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && a.doc.is_some()), "{:?}", app.msg);
    assert_eq!((app.doc.as_ref().map(|d| d.path.clone()), launched()), (Some(rtf.clone()), vec![rtf]));
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "desktop")]
#[test]
fn deferred_down_and_enter_on_held_external_file_waits_at_most_one_slow_wait() {
    let root = fs::canonicalize(fixture("enter-defer-wait")).unwrap();
    let rtf = root.join("memo.rtf");
    fs::write(&rtf, b"{\\rtf1\\ansi hello}\n").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.tree.filter.is_empty());
    app.tree.root_selected = false;
    pick(&mut app, "a.rs");
    assert!(until(&mut app, |a| !a.busy()));
    hold(&rtf);
    let guard = Unhold(rtf.clone());
    app.set_defer_preview(true);
    let started = Instant::now();
    press(&mut app, KeyCode::Down);
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("memo.rtf"));
    press(&mut app, KeyCode::Enter);
    let elapsed = started.elapsed();
    let note = msg(&app).to_string();
    app.set_defer_preview(false);
    release(&rtf);
    drop(guard);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(note, "still loading the preview: press Enter again");
    assert!(app.doc.is_none() && app.prompt.is_none());
    assert!(
        elapsed < crate::slow::WAIT + Duration::from_millis(500),
        "deferred Down+Enter waited {elapsed:?}, exceeding one shared {:?}",
        crate::slow::WAIT
    );
}

#[cfg(all(feature = "desktop", feature = "extras"))]
#[test]
fn image_preview_shows_metadata_and_enter_or_double_click_opens_externally() {
    let root = fixture("image-open");
    let mut png = Vec::from(&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..]);
    png.extend_from_slice(&1920u32.to_be_bytes());
    png.extend_from_slice(&1080u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]);

    // JPEG header without NUL bytes verifies the non-UTF-8 image path too.
    let jpg_no_nul = [0xFF, 0xD8, 0xFF, 0xC0, 0x01, 0x01, 0x08, 0x01, 0xE0, 0x02, 0x80, 0x03, 0x01];

    let photo = root.join("photo.png");
    let snap = root.join("snap.jpg");
    let polyglot = root.join("evil.bat");
    let broken = root.join("broken.png");
    fs::write(&photo, &png).unwrap();
    fs::write(&snap, jpg_no_nul).unwrap();
    fs::write(&polyglot, &png).unwrap();
    fs::write(&broken, "<html>404</html>\n").unwrap();

    // preview::load and preview::read behavior.
    assert!(matches!(
        preview::load(&snap, PREVIEW_BYTES),
        Content::Image(ref info) if info.format == "JPEG" && info.dims == Some((640, 480))
    ));
    assert!(matches!(preview::load(&broken, PREVIEW_BYTES), Content::Text { .. }));
    assert_eq!(
        preview::read(&photo, preview::MAX_BYTES).unwrap_err(),
        format!("PNG image, 1920 x 1080, {}", preview::human(png.len() as u64))
    );

    let opened_count = |target: &PathBuf| {
        crate::app::EXTERNAL_OPENED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|p| p.0 == *target)
            .count()
    };

    let mut app = App::new(root.clone());
    let mut terminal = Terminal::new(TestBackend::new(90, 12)).unwrap();
    let mut render_right = |app: &mut App| -> String {
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        let b = terminal.backend().buffer();
        (1..12)
            .map(|y| (31..90).map(|x| b[(x, y)].symbol()).collect::<String>().trim_end().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    };
    render_right(&mut app);

    // Dirty open text file must stay untouched (no unsaved prompt) when opening an image externally via Enter.
    open_file(&mut app, "a.rs");
    press(&mut app, KeyCode::Char('x'));
    assert!(app.doc.as_ref().is_some_and(|d| d.buf.dirty()));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));

    // Selecting photo.png renders the metadata card and status tag.
    pick(&mut app, "photo.png");
    assert!(until(&mut app, |a| !a.busy()));
    let screen = render_right(&mut app);
    assert!(screen.contains("PNG image"), "missing format line:\n{screen}");
    assert!(screen.contains("1920 x 1080"), "missing dimensions:\n{screen}");
    assert!(screen.contains("Enter or Alt-O to open externally"), "missing open hint:\n{screen}");
    assert!(screen.contains("PNG 1920x1080"), "missing status tag:\n{screen}");

    // Enter opens photo.png externally without prompting about dirty a.rs.
    let before = opened_count(&photo);
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.prompt.is_none(), "opening an image must not prompt to save dirty editor doc");
    assert!(app.doc.as_ref().is_some_and(|d| d.buf.dirty()), "dirty editor doc stays intact");
    assert_eq!(opened_count(&photo), before + 1, "Enter launches external opener for image");

    // Double-clicking photo.png in the tree also opens externally.
    let row = app.tree.rows.iter().position(|r| r.path() == photo).unwrap();
    let y = 1 + (row - app.tree.top) as u16;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, y);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, y);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(opened_count(&photo), before + 2, "double click launches external opener for image");

    // Polyglot non-image extension with PNG bytes shows metadata + Alt-O only, and Enter refuses to execute it.
    pick(&mut app, "evil.bat");
    assert!(until(&mut app, |a| !a.busy()));
    let poly_screen = render_right(&mut app);
    assert!(poly_screen.contains("PNG image") && poly_screen.contains("Alt-O to open externally"));
    assert!(!poly_screen.contains("Enter or Alt-O"), "non-image extension must not advertise Enter open");
    let poly_before = opened_count(&polyglot);
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(opened_count(&polyglot), poly_before, "Enter must never execute non-image polyglot");
    // Discard the unsaved prompt triggered by Enter trying to edit evil.bat, then verify broken.png opens in editor.
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.msg, Some((ref m, Tone::Bad)) if m.contains("cannot edit evil.bat: PNG image")));

    pick(&mut app, "broken.png");
    assert!(until(&mut app, |a| !a.busy()));
    press(&mut app, KeyCode::Enter);
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.focus, Focus::Edit);
    assert_eq!(app.doc.as_ref().map(|d| d.path.as_path()), Some(broken.as_path()));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn deferred_preview_skips_intermediate_rows_and_flushes_on_enter() {
    let root = fixture("defer-preview");
    fs::write(root.join("m.txt"), "middle\n").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    draw_at(&mut app, 80, 12);
    // Start on row 0 (folder A) with no file previewed yet.
    assert!(app.view.is_none());

    // During a scroll burst, moving past a.rs and m.txt onto z.toml skips loading intermediate previews.
    app.set_defer_preview(true);
    for _ in 0..4 {
        #[cfg(feature = "extras")]
        mouse(&mut app, MouseEventKind::ScrollDown, 2, 2);
        #[cfg(not(feature = "extras"))]
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"));
    assert!(app.view.is_none(), "intermediate files must not load while preview is deferred");
    app.set_defer_preview(false);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(shown(&app), "z.toml", "final landed file loads once after the burst");

    // Moving up to m.txt and pressing Enter in the same burst flushes preview and opens m.txt in the editor.
    app.set_defer_preview(true);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    app.set_defer_preview(false);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.focus, Focus::Edit);
    assert_eq!(app.doc.as_ref().map(|d| d.path.as_path()), Some(root.join("m.txt").as_path()));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn tick_async_reloads_open_file_and_tree_without_idle_redraws() {
    let root = fixture("tick-async");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    assert!(until(&mut app, |a| !a.busy()));

    // Idle async tick finishes via poll() with zero redraws.
    assert!(!app.tick_async());
    let mut drew = false;
    let end = Instant::now() + Duration::from_secs(5);
    while app.busy() && Instant::now() < end {
        drew |= app.poll(&|| false);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!app.busy() && !drew, "unchanged tick_async must not trigger a redraw");

    // External file edit and new folder entry are picked up asynchronously via tick_async() + poll().
    std::thread::sleep(Duration::from_millis(25));
    fs::write(root.join("a.rs"), "fn main() { /* updated */ }\n").unwrap();
    fs::write(root.join("new_async.txt"), "hi\n").unwrap();
    app.tick_async();
    assert!(until(&mut app, |a| {
        a.doc.as_ref().is_some_and(|d| d.buf.text().contains("updated"))
            && a.tree.rows.iter().any(|r| r.name == "new_async.txt")
    }));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn renderer_uses_el_for_long_cleared_tails_and_preserves_short_edits() {
    let mut live = crate::term::LiveBackend::new(20, 2);
    let _ = live.diff_frame(|frame| {
        let b = frame.buffer_mut();
        b.put_str(0, 0, 20, "0123456789abcdefghij", crate::term::Style::new().fg(TEXT));
        b.put_str(0, 1, 20, "row2-has-many-chars!", crate::term::Style::new().fg(BLUE));
    });
    // Shrinking row 0 to 2 chars and clearing row 1 completely uses EL (\x1b[K) instead of writing dozens of spaces.
    let f2 = String::from_utf8(live.diff_frame(|frame| {
        frame.buffer_mut().put_str(0, 0, 20, "hi", crate::term::Style::new().fg(TEXT));
    }))
    .unwrap();
    assert!(f2.contains("hi\x1b[0m\x1b[K"), "row 0 tail cleared with EL right after hi: {f2:?}");
    assert!(f2.contains("\x1b[2;1H\x1b[K"), "row 1 cleared with EL: {f2:?}");
    assert!(!f2.contains("        "), "EL avoids emitting long runs of spaces: {f2:?}");
    // Shrinking a row whose prefix did not change emits CUP to the tail start then EL.
    let _ = live.diff_frame(|frame| {
        frame.buffer_mut().put_str(0, 0, 20, "hello world 12345678", crate::term::Style::new().fg(TEXT));
    });
    let f3 = String::from_utf8(live.diff_frame(|frame| {
        frame.buffer_mut().put_str(0, 0, 20, "hello", crate::term::Style::new().fg(TEXT));
    }))
    .unwrap();
    assert!(f3.contains("\x1b[1;6H\x1b[K"), "unchanged prefix jumps straight to col 6 and clears tail: {f3:?}");
}

#[test]
fn pending_preview_keeps_prior_content_cancels_stale_and_debounces_osc0_title() {
    let root = fixture("pending-preview");
    let png_path = root.join("pic.png");
    let mut png = Vec::from(&b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"[..]);
    png.extend_from_slice(&32u32.to_be_bytes());
    png.extend_from_slice(&16u32.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
    fs::write(&png_path, &png).unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    // Startup title is immediately due.
    assert!(app.title_due(), "startup title is emitted on frame 1");

    // Preview a.rs normally; preview navigation arms the OSC 0 title debounce.
    pick(&mut app, "a.rs");
    assert_eq!(shown(&app), "a.rs");
    assert!(!app.title_due(), "preview navigation debounces OSC 0 while scrolling");
    let now = Instant::now();
    assert!(app.title_wait(now).is_some());
    assert!(!app.flush_title(now));
    assert!(app.flush_title(now + Duration::from_millis(300)));
    assert!(app.title_due(), "title flushes once scrolling settles");

    // Hold z.toml and preview it with a zero sync wait: a.rs stays visible off-screen without flashing `loading`.
    let z = root.join("z.toml");
    hold(&z);
    app.tree.sel = app.tree.rows.iter().position(|r| r.path() == z).unwrap();
    app.preview_in_test(Duration::ZERO);
    assert!(app.busy(), "pending preview keeps app busy");
    assert_eq!(shown(&app), "a.rs", "prior preview stays visible during short load");
    assert!(!matches!(app.view.as_ref().map(|v| &v.content), Some(Content::Note(_))));

    // Moving back to a.rs cancels the stale z.toml preview cleanly.
    pick(&mut app, "a.rs");
    release(&z);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(shown(&app), "a.rs", "cancelled stale preview does not overwrite current selection");

    // Pressing Enter while an image preview is still pending settles it and opens the image externally.
    #[cfg(feature = "desktop")]
    {
        hold(&png_path);
        app.tree.sel = app.tree.rows.iter().position(|r| r.path() == png_path).unwrap();
        app.preview_in_test(Duration::ZERO);
        assert_eq!(shown(&app), "a.rs", "image load is pending off-screen");
        release(&png_path);
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| !a.busy()));
        let opened = crate::app::EXTERNAL_OPENED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let opened: Vec<_> = opened.into_iter().filter(|o| o.0 == png_path).collect();
        let want = vec![(png_path, "xdg-open", &[][..])];
        assert_eq!(opened, want, "Enter settles pending image preview and opens externally");
    }

    // Opening a text file in the editor immediately marks title due (no debounce for open doc).
    open_file(&mut app, "a.rs");
    assert!(app.title_due(), "open editor doc updates window title immediately");
    assert!(app.title_wait(Instant::now()).is_none());

    // While editing a.rs, selecting slow z.toml keeps a.rs visible; clicking back into the edit pane cancels z.toml
    // so finishing the read never replaces the active editor pane.
    #[cfg(feature = "extras")]
    {
        app.focus = Focus::Tree;
        hold(&z);
        app.tree.sel = app.tree.rows.iter().position(|r| r.path() == z).unwrap();
        app.preview_in_test(Duration::ZERO);
        assert!(app.doc_shown(), "open editor stays visible while slow preview loads off-screen");
        let col = app.tree_w() + 2;
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), col, 2);
        assert_eq!(app.focus, Focus::Edit);
        release(&z);
        assert!(until(&mut app, |a| !a.busy()));
        assert!(app.doc_shown(), "clicking into open editor cancels pending preview instead of replacing doc");
        assert!(app.view.is_none());
        assert_eq!(app.doc.as_ref().unwrap().path, root.join("a.rs"));
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn pathbar_strip_prefix_ci_and_resolve_ci_path() {
    assert_eq!(pathbar::strip_prefix_ci("AI_meetups", ""), Some("AI_meetups"));
    assert_eq!(pathbar::strip_prefix_ci("AI_meetups", "ai_m"), Some("eetups"));
    assert_eq!(pathbar::strip_prefix_ci("AI_meetups", "ai_meetups"), Some(""));
    assert_eq!(pathbar::strip_prefix_ci("AI_meetups", "ai_meetups_x"), None);
    assert_eq!(pathbar::strip_prefix_ci("Über", "üb"), Some("er"));
    assert_eq!(pathbar::strip_prefix_ci("ÜBER", "über"), Some(""));
    assert_eq!(pathbar::strip_prefix_ci("İnfo", "İ"), Some("nfo"));
    assert_eq!(pathbar::strip_prefix_ci("İnfo", "i\u{0307}"), Some("nfo"));
    assert_eq!(pathbar::strip_prefix_ci("i\u{0307}nfo", "İ"), Some("nfo"));
    assert_eq!(pathbar::strip_prefix_ci("İnfo", "i"), None, "never panics or splits multi-char fold");
    assert_eq!(pathbar::strip_prefix_ci("ẞeta", "ß"), Some("eta"));
    assert_eq!(pathbar::strip_prefix_ci("ßeta", "ẞ"), Some("eta"));
    assert_eq!(pathbar::strip_prefix_ci("Σigma", "ςi"), Some("gma"));
    assert_eq!(pathbar::strip_prefix_ci("ςigma", "Σi"), Some("gma"));
    assert_eq!(pathbar::strip_prefix_ci("\u{212a}elvin", "ke"), Some("lvin"));
    assert_eq!(pathbar::strip_prefix_ci("kelvin", "\u{212a}e"), Some("lvin"));
    assert_eq!(pathbar::strip_prefix_ci("k", "\u{212a}"), Some(""));

    let root = fs::canonicalize(fixture("ci-resolve")).unwrap();
    fs::create_dir_all(root.join("AI_meetups/SubDir")).unwrap();
    fs::write(root.join("AI_meetups/SubDir/README.md"), "hello\n").unwrap();
    fs::create_dir_all(root.join("Alpha")).unwrap();
    fs::create_dir_all(root.join("alpha")).unwrap();
    fs::write(root.join("alpha/Inner.txt"), "lower\n").unwrap();
    fs::create_dir_all(root.join("Über")).unwrap();
    fs::create_dir_all(root.join("\u{212a}elvin")).unwrap();

    assert_eq!(pathbar::resolve_ci_path(Path::new("ai_meetups")), None, "relative path rejected");
    assert_eq!(pathbar::resolve_ci_path(&root.join("AI_meetups")), None, "exact on-disk path returns None");
    assert_eq!(
        pathbar::resolve_ci_path(&root.join("ai_meetups/subdir/readme.md")),
        Some(root.join("AI_meetups/SubDir/README.md")),
        "multi-segment unique case-insensitive path resolves"
    );
    assert_eq!(
        pathbar::resolve_ci_path(&root.join("alpha/inner.txt")),
        Some(root.join("alpha/Inner.txt")),
        "exact parent wins over case sibling"
    );
    assert_eq!(pathbar::resolve_ci_path(&root.join("ALPHA")), None, "ambiguous siblings never guessed");
    assert_eq!(pathbar::resolve_ci_path(&root.join("ALPHA/inner.txt")), None, "ambiguous parent never guessed");
    assert_eq!(pathbar::resolve_ci_path(&root.join("ai_meetups/missing")), None, "missing leaf returns None");
    assert_eq!(pathbar::resolve_ci_path(&root.join("über")), Some(root.join("Über")));
    assert_eq!(pathbar::resolve_ci_path(&root.join("KElvin")), Some(root.join("\u{212a}elvin")));

    // `effective_base` preserves `~/` when under HOME, preserves relative form under root, and falls back to absolute.
    let home = Path::new("/home/alice");
    assert_eq!(
        pathbar::effective_base("~/ai_meetups/", &root, Some(Path::new("/home/alice/AI_meetups")), Some(home)),
        "~/AI_meetups/"
    );
    assert_eq!(
        pathbar::effective_base("ai_meetups/", &root, Some(&root.join("AI_meetups")), Some(home)),
        "AI_meetups/"
    );
    assert_eq!(
        pathbar::effective_base("/other/ai_meetups/", &root, Some(Path::new("/other/AI_meetups")), Some(home)),
        "/other/AI_meetups/"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn pathbar_case_insensitive_hint_accept_tab_and_cycling() {
    let root = fs::canonicalize(fixture("ci-pathbar-complete")).unwrap();
    fs::create_dir_all(root.join("AI_meetups")).unwrap();
    let mut app = App::new(root.clone());

    // `ai_m`: dim hint "eetups", Right accepts true on-disk casing "AI_meetups/".
    bar_type(&mut app, "ai_m");
    assert_eq!(app.bar.as_ref().unwrap().hint, "eetups");
    press(&mut app, KeyCode::Right);
    assert_eq!(bar_text(&app), "AI_meetups/");
    assert!(app.bar.as_ref().unwrap().hint.is_empty());

    // `ai_m` + Tab -> "AI_meetups/".
    bar_type(&mut app, "ai_m");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "AI_meetups/");

    // Exact-length wrong-case `ai_meetups` has no dim tail; Tab adopts on-disk casing + "/".
    bar_type(&mut app, "ai_meetups");
    assert_eq!(app.bar.as_ref().unwrap().hint, "");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "AI_meetups/");
    press(&mut app, KeyCode::Esc);

    // Multi-match: `AI_meetups` + `AI_models`.
    fs::create_dir_all(root.join("AI_models")).unwrap();
    bar_type(&mut app, "ai");
    assert_eq!(app.bar.as_ref().unwrap().hint, "_meetups");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "AI_m");
    for want in ["AI_meetups", "AI_models", "AI_meetups"] {
        press(&mut app, KeyCode::Tab);
        assert_eq!(bar_text(&app), want);
    }
    press(&mut app, KeyCode::Esc);

    // Multi-match with mixed-case siblings: `AI_meetups` + `ai_models`.
    // Exact-case `ai` / `AI` win unambiguously; wrong-case `Ai` / `Ai_m` fall back to CI common prefix and cycling.
    fs::remove_dir_all(root.join("AI_models")).unwrap();
    fs::create_dir_all(root.join("ai_models")).unwrap();
    bar_type(&mut app, "ai");
    assert_eq!(app.bar.as_ref().unwrap().hint, "_models");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "ai_models/");
    bar_type(&mut app, "AI");
    assert_eq!(app.bar.as_ref().unwrap().hint, "_meetups");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "AI_meetups/");
    bar_type(&mut app, "Ai");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "AI_m");
    bar_type(&mut app, "Ai_m");
    for want in ["AI_meetups", "ai_models", "AI_meetups"] {
        press(&mut app, KeyCode::Tab);
        assert_eq!(bar_text(&app), want);
    }

    // Multi-match diverging right after `_`: `AI_meetups` + `ai_notes`.
    fs::remove_dir_all(root.join("ai_models")).unwrap();
    fs::create_dir_all(root.join("ai_notes")).unwrap();
    bar_type(&mut app, "ai");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "ai_notes/");
    bar_type(&mut app, "Ai");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "AI_");
    bar_type(&mut app, "Ai_");
    for want in ["AI_meetups", "ai_notes", "AI_meetups"] {
        press(&mut app, KeyCode::Tab);
        assert_eq!(bar_text(&app), want);
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn pathbar_exact_case_prefix_priority_over_ci_fallback() {
    let root = fs::canonicalize(fixture("ci-pathbar-exact-priority")).unwrap();
    for dir in ["Work", "windows-rescue", "Projects", "project_workspaces", "Alpha", "alpha", "AI_meetups"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    let mut app = App::new(root.clone());

    // `[Work, windows-rescue]`: exact-case `W` -> `Work/`, `w` -> `windows-rescue/`, wrong-case `wo` -> `Work/`.
    bar_type(&mut app, "W");
    assert_eq!(app.bar.as_ref().unwrap().hint, "ork");
    press(&mut app, KeyCode::Right);
    assert_eq!(bar_text(&app), "Work/");
    bar_type(&mut app, "W");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "Work/");
    bar_type(&mut app, "w");
    assert_eq!(app.bar.as_ref().unwrap().hint, "indows-rescue");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "windows-rescue/");
    bar_type(&mut app, "wo");
    assert_eq!(app.bar.as_ref().unwrap().hint, "rk");
    press(&mut app, KeyCode::Right);
    assert_eq!(bar_text(&app), "Work/");

    // `[Projects, project_workspaces]`: exact-case `Pro` -> `Projects/`, `pro` -> `project_workspaces/`.
    bar_type(&mut app, "Pro");
    assert_eq!(app.bar.as_ref().unwrap().hint, "jects");
    press(&mut app, KeyCode::Right);
    assert_eq!(bar_text(&app), "Projects/");
    bar_type(&mut app, "Pro");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "Projects/");
    bar_type(&mut app, "pro");
    assert_eq!(app.bar.as_ref().unwrap().hint, "ject_workspaces");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "project_workspaces/");
    bar_type(&mut app, "project_W");
    assert_eq!(app.bar.as_ref().unwrap().hint, "orkspaces");
    press(&mut app, KeyCode::Right);
    assert_eq!(bar_text(&app), "project_workspaces/");

    // `[Alpha, alpha]`: exact-case `alpha` -> `alpha/`, `Alpha` -> `Alpha/`, `al` -> `alpha/`, `Al` -> `Alpha/`.
    bar_type(&mut app, "alpha");
    assert_eq!(app.bar.as_ref().unwrap().hint, "");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "alpha/");
    bar_type(&mut app, "Alpha");
    assert_eq!(app.bar.as_ref().unwrap().hint, "");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "Alpha/");
    bar_type(&mut app, "al");
    assert_eq!(app.bar.as_ref().unwrap().hint, "pha");
    press(&mut app, KeyCode::Right);
    assert_eq!(bar_text(&app), "alpha/");
    bar_type(&mut app, "Al");
    assert_eq!(app.bar.as_ref().unwrap().hint, "pha");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "Alpha/");
    bar_type(&mut app, "ALPHA");
    for want in ["Alpha", "alpha", "Alpha"] {
        press(&mut app, KeyCode::Tab);
        assert_eq!(bar_text(&app), want);
    }

    // Wrong-case fallback still works seamlessly when zero exact-case matches exist (`ai_m` / `ai_meetups`).
    bar_type(&mut app, "ai_m");
    assert_eq!(app.bar.as_ref().unwrap().hint, "eetups");
    press(&mut app, KeyCode::Right);
    assert_eq!(bar_text(&app), "AI_meetups/");
    bar_type(&mut app, "ai_meetups");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "AI_meetups/");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn pathbar_case_insensitive_multisegment_and_unicode() {
    let root = fs::canonicalize(fixture("ci-pathbar-multi")).unwrap();
    fs::create_dir_all(root.join("AI_meetups/SubDir")).unwrap();
    fs::create_dir_all(root.join("Über")).unwrap();
    fs::create_dir_all(root.join("İnfo")).unwrap();
    let mut app = App::new(root.clone());

    // Multi-segment wrong-case parent (relative): Right and Tab both repair parent casing.
    bar_type(&mut app, "ai_meetups/su");
    assert_eq!(app.bar.as_ref().unwrap().hint, "bDir");
    press(&mut app, KeyCode::Right);
    assert_eq!(bar_text(&app), "AI_meetups/SubDir/");

    bar_type(&mut app, "ai_meetups/su");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "AI_meetups/SubDir/");

    // Multi-segment wrong-case parent (absolute).
    let abs_wrong = format!("{}/ai_meetups/su", pathbar::shown(&root));
    let abs_want = format!("{}/AI_meetups/SubDir/", pathbar::shown(&root));
    bar_type(&mut app, &abs_wrong);
    assert_eq!(app.bar.as_ref().unwrap().hint, "bDir");
    press(&mut app, KeyCode::Right);
    assert_eq!(bar_text(&app), abs_want);

    bar_type(&mut app, &abs_wrong);
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), abs_want);

    // Unicode case-folding: `üb` / `über` -> `Über/`, `i\u{0307}n` -> `İnfo/`.
    bar_type(&mut app, "üb");
    assert_eq!(app.bar.as_ref().unwrap().hint, "er");
    press(&mut app, KeyCode::Right);
    assert_eq!(bar_text(&app), "Über/");

    bar_type(&mut app, "über");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "Über/");

    bar_type(&mut app, "i\u{0307}n");
    assert_eq!(app.bar.as_ref().unwrap().hint, "fo");
    press(&mut app, KeyCode::Right);
    assert_eq!(bar_text(&app), "İnfo/");

    // Plain `i` must not panic or match `İnfo`.
    bar_type(&mut app, "i");
    assert_eq!(app.bar.as_ref().unwrap().hint, "");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn pathbar_case_insensitive_enter_and_ambiguous_siblings() {
    let root = fs::canonicalize(fixture("ci-pathbar-enter")).unwrap();
    fs::create_dir_all(root.join("AI_meetups")).unwrap();
    fs::write(root.join("AI_meetups/README.md"), "line one\nline two\nline three\n").unwrap();
    fs::create_dir_all(root.join("Alpha/OnlyUpper")).unwrap();
    fs::create_dir_all(root.join("alpha/OnlyLower")).unwrap();
    fs::create_dir_all(root.join("Über")).unwrap();
    let mut app = App::new(root.clone());

    // Wrong-case unique folder opens the real on-disk folder.
    bar_type(&mut app, "ai_meetups");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.going.is_none() && a.bar.is_none()));
    assert_eq!(app.tree.root, root.join("AI_meetups"));

    // Navigate back to `root`, then open wrong-case nested file.
    bar_type(&mut app, &pathbar::shown(&root));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.going.is_none() && a.tree.root == root));

    bar_type(&mut app, "ai_meetups/readme.md");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.going.is_none() && a.doc.is_some() && a.opening.is_none() && a.bar.is_none()));
    assert_eq!(app.tree.root, root.join("AI_meetups"));
    assert_eq!(app.doc.as_ref().unwrap().path, root.join("AI_meetups/README.md"));
    assert_eq!((app.focus, cur(&app)), (Focus::Edit, Pos::new(0, 0)));

    // Wrong-case nested file with `:line` falls through to `split_place` and opens at line 2.
    bar_type(&mut app, &format!("{}/ai_meetups/readme.md:2", pathbar::shown(&root)));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.going.is_none() && a.opening.is_none() && a.bar.is_none()));
    assert_eq!(app.doc.as_ref().unwrap().path, root.join("AI_meetups/README.md"));
    assert_eq!((app.focus, cur(&app)), (Focus::Edit, Pos::new(1, 0)));

    // Unicode folder via wrong case on Enter.
    bar_type(&mut app, &format!("{}/über", pathbar::shown(&root)));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.going.is_none() && a.bar.is_none()));
    assert_eq!(app.tree.root, root.join("Über"));

    // Back to `root`: ambiguous case-only siblings (`Alpha` + `alpha`) MUST NOT be guessed on Enter.
    bar_type(&mut app, &pathbar::shown(&root));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.going.is_none() && a.tree.root == root));

    bar_type(&mut app, "ALPHA");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.going.is_none()));
    assert!(app.bar.is_some(), "ambiguous path must keep path bar open");
    assert_eq!(app.tree.root, root, "ambiguous Enter must not switch root");
    assert!(
        app.msg.as_ref().is_some_and(|(m, t)| m.contains("cannot open the path") && *t == Tone::Bad),
        "expected cannot open the path error, got {:?}",
        app.msg
    );

    // Tab still cycles both ambiguous siblings cleanly.
    bar_type(&mut app, "ALPHA");
    for want in ["Alpha", "alpha", "Alpha"] {
        press(&mut app, KeyCode::Tab);
        assert_eq!(bar_text(&app), want);
    }

    // Exact match still wins even when a case-only sibling exists.
    bar_type(&mut app, "alpha");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.going.is_none() && a.bar.is_none()));
    assert_eq!(app.tree.root, root.join("alpha"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn tree_filter_case_insensitive_flat_relative_wildcard_and_unicode() {
    let root = fs::canonicalize(fixture("ci-tree-filter")).unwrap();
    fs::create_dir_all(root.join("AI_meetups/SubDir")).unwrap();
    fs::write(root.join("AI_meetups/SubDir/Notes.md"), "hi").unwrap();
    fs::create_dir_all(root.join("Über")).unwrap();
    fs::write(root.join("Über/Σigma.txt"), "hi").unwrap();

    let mut tree = Tree::new(root.clone());
    tree.select_root();

    // Flat name filter: lowercase matches mixed-case folder.
    tree.set_filter("ai_meetups".into());
    wait_filter(&mut tree);
    assert!(tree.rows.iter().any(|r| r.name == "AI_meetups"), "{:?}", names(&tree));

    // Relative `/` path filter: lowercase matches nested mixed-case path.
    tree.set_filter("ai_meetups/subdir/notes".into());
    wait_filter(&mut tree);
    assert_eq!(names(&tree), ["AI_meetups", "SubDir", "Notes.md"]);

    // Wildcard `*` filter (both flat and relative `/`).
    tree.set_filter("ai_*ps".into());
    wait_filter(&mut tree);
    assert_eq!(names(&tree), ["AI_meetups"]);

    tree.set_filter("ai_*/sub*/*.md".into());
    wait_filter(&mut tree);
    assert_eq!(names(&tree), ["AI_meetups", "SubDir", "Notes.md"]);

    // Unicode case-folding (umlaut and Greek final sigma).
    tree.set_filter("über".into());
    wait_filter(&mut tree);
    assert!(tree.rows.iter().any(|r| r.name == "Über"), "{:?}", names(&tree));

    tree.set_filter("ςigma".into());
    wait_filter(&mut tree);
    assert_eq!(names(&tree), ["Über", "Σigma.txt"]);

    let _ = fs::remove_dir_all(&root);
}
