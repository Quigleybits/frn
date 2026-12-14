use super::*;

#[test]
fn folders_come_first_sorted_without_case_and_git_is_hidden() {
    let tree = Tree::new(fixture("sort"));
    assert_eq!(names(&tree), ["A", "b", "a.rs", "z.toml"]);
}

#[test]
fn right_opens_then_enters_and_left_goes_up_then_closes() {
    let mut tree = Tree::new(fixture("arrows"));
    tree.right();
    assert_eq!(names(&tree), ["A", "inner.md", "b", "a.rs", "z.toml"]);
    tree.right();
    assert_eq!(tree.sel, 1);
    tree.left();
    assert_eq!(tree.sel, 0);
    tree.left();
    assert_eq!(names(&tree), ["A", "b", "a.rs", "z.toml"]);
    tree.sel = 3;
    tree.open(0);
    assert_eq!(tree.sel, 4, "the selection stays on z.toml when rows open above it");
}

#[cfg(feature = "extras")]
#[test]
fn the_preview_follows_the_selection_and_a_folder_keeps_the_last_file() {
    let mut app = App::new(fixture("live"));
    assert_eq!(shown(&app), "");
    press(&mut app, KeyCode::End);
    assert_eq!(shown(&app), "z.toml");
    press(&mut app, KeyCode::Up);
    assert_eq!(shown(&app), "a.rs");
    press(&mut app, KeyCode::Home);
    assert_eq!(shown(&app), "a.rs", "a folder keeps the last file");
    mouse(&mut app, MouseEventKind::ScrollDown, 2, 5);
    mouse(&mut app, MouseEventKind::ScrollDown, 2, 5);
    assert_eq!(shown(&app), "a.rs", "the wheel on the tree moves the selection");
    assert_eq!(app.tree.sel, 2);
}

#[cfg(feature = "extras")]
#[test]
fn enter_or_a_double_click_on_a_file_starts_editing() {
    let mut app = App::new(fixture("edit"));
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.focus, Focus::Edit);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!(app.focus, Focus::Tree);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 3, 3);
    assert_eq!((shown(&app).as_str(), app.focus), ("a.rs", Focus::Tree));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 3, 3);
    assert_eq!(app.focus, Focus::Edit);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 3, 1);
    assert_eq!(names(&app.tree)[..2], ["A", "b"], "a press alone leaves the folder, so a drag can start from it");
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 3, 1);
    assert_eq!(names(&app.tree)[..2], ["A", "inner.md"], "a click opens a folder");
}

#[cfg(feature = "extras")]
#[test]
fn a_click_on_the_tree_or_shift_right_leaves_the_help_for_the_file() {
    let mut app = App::new(fixture("helpleave"));
    press(&mut app, KeyCode::F(1));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 3, 3);
    assert_eq!((app.help, shown(&app).as_str(), app.focus), (None, "a.rs", Focus::Tree));
    press(&mut app, KeyCode::F(1));
    let x = app.tree_w() + 5;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, 3);
    assert!(app.help.is_some(), "a click in the help stays in it");
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
    assert_eq!((app.help, shown(&app).as_str(), app.focus), (None, "a.rs", Focus::Tree));
}

#[cfg(feature = "git")]
#[test]
fn the_log_counts_its_commits_ctrl_left_goes_to_the_tree_and_esc_ends_alt_g() {
    // The bottom row of the log gives the count and Esc; Ctrl-Left leaves it; Esc ends Alt-G.
    let mut app = App::new(fixture("lognote"));
    let pin = Some(Some((git::Source::default(), Vec::new())));
    app.diff =
        Some(app::DiffView { path: PathBuf::new(), token: 1, sel: 0, log: Some((pin, 0, 1)), mode: 0, seen: None });
    let cases =
        [(1, false, "1 commit · Esc goes back"), (3, false, "3 commits · Esc"), (1000, true, "the last 1000 commits")];
    for (n, more, want) in cases {
        let rows = (0..n).map(|i| (' ', None, None, format!("{i:07} c{i}"))).collect();
        app.git.gutter.shown[0] = app.gutter_tag().zip(Some(git::Gut::Log(rows, vec![String::new(); n], more)));
        let row = screen_row(&draw_at(&mut app, 100, 6), 5);
        assert!(row.contains(want), "{want} in {row}");
    }
    app.focus = Focus::Edit;
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!((app.diff.is_none(), app.focus), (true, Focus::Tree));
    app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT));
    assert!(app.tree.picking());
    press(&mut app, KeyCode::Esc);
    assert!(!app.tree.picking(), "Esc shows all files again");
}

#[cfg(feature = "extras")]
#[test]
fn a_drag_on_the_divider_changes_the_tree_width() {
    let mut app = App::new(fixture("drag"));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 30, 4);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 20, 4);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 20, 4);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 40, 4);
    assert_eq!(app.tree_w(), 20);
    assert_eq!(crate::app::clamp_tree(80, 2), 12);
    assert_eq!(crate::app::clamp_tree(80, 79), 48);
}

#[test]
fn the_preview_reads_64_kb_and_names_binary_and_non_utf8_files() {
    let root = fixture("preview");
    fs::write(root.join("big.txt"), "line\n".repeat(20_000)).unwrap();
    fs::write(root.join("bin"), [1, 0, 2]).unwrap();
    fs::write(root.join("latin"), [b'c', 0xe9, b'\n']).unwrap();
    fs::write(root.join("crlf"), "a\tb\r\n\x1b[2J\r\n").unwrap();
    let Content::Text { lines, partial } = preview::load(&root.join("big.txt"), PREVIEW_BYTES) else { panic!() };
    assert!(partial && lines.len() < 20_000 && lines.iter().all(|l| l == "line"));
    let ext = if cfg!(feature = "desktop") { " · Alt-O: external" } else { "" };
    assert_eq!(preview::load(&root.join("bin"), PREVIEW_BYTES), Content::Note(format!("binary file, 3 B{ext}")));
    assert_eq!(preview::load(&root.join("latin"), PREVIEW_BYTES), Content::Note(format!("not UTF-8, 3 B{ext}")));
    assert_eq!(preview::load(&root.join("A"), PREVIEW_BYTES), Content::Note("not a regular file".into()));
    let lines = vec!["a\tb".to_string(), "\x1b[2J".to_string()];
    let text = |name: &str| match preview::load(&root.join(name), PREVIEW_BYTES) {
        Content::Text { lines, partial } => (lines, partial),
        _ => panic!(),
    };
    assert_eq!(text("crlf"), (lines, false));
    // A final CR with no LF after it is not a line ending, so it stays and the cleaner shows it.
    fs::write(root.join("lonecr"), "a\r\nb\r").unwrap();
    let lines = vec!["a".to_string(), "b\r".to_string()];
    assert_eq!(text("lonecr"), (lines, false));
    fs::write(root.join("empty"), "").unwrap();
    assert_eq!(text("empty"), (vec![String::new()], false), "an empty file has one empty line");
    assert_eq!(text::clean("a\tb\x1b[2J\r"), "a   b\u{fffd}[2J\u{fffd}", "the edit pane cleans the text it shows");
}

#[test]
fn file_types_take_palette_colors() {
    assert_eq!(ui::file_color("src", true), BLUE);
    assert_eq!(ui::file_color(".env", false), DIM);
    assert_eq!(ui::file_color("prod.env", false), DIM);
    assert_eq!(ui::file_color("README.md", false), TEAL);
    assert_eq!(ui::file_color("Cargo.toml", false), PURPLE);
    assert_eq!(ui::file_color("main.rs", false), TEXT);
}

#[test]
fn the_screen_has_the_path_row_tree_divider_and_preview() {
    let mut app = App::new(fixture("render"));
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Down);
    let terminal = draw_at(&mut app, 80, 8);
    let buffer = terminal.backend().buffer();
    let cols = |y: u16, from: u16| (from..80).map(|x| buffer[(x, y)].symbol()).collect::<String>();
    let row = |y: u16| cols(y, 0);
    assert!(row(0).trim_end().ends_with(ui::VERSION));
    assert!(row(1).starts_with("▾ A"));
    assert!(row(2).starts_with("    inner.md"));
    assert!(cols(1, 31).starts_with("1 # inner"), "the live preview shows the selected file: {}", row(1));
    assert!(!(0..4).any(|x| buffer[(x, 2)].modifier.contains(Modifier::REVERSED)));
    assert!(buffer[(4, 2)].modifier.contains(Modifier::REVERSED));
    assert!(row(7).contains("inner.md") && row(7).contains("lines 1-1 of 1"));
    for y in 1..8 {
        assert_eq!((buffer[(30, y)].symbol(), buffer[(30, y)].fg), ("│", DIVIDER));
    }
}

#[cfg(feature = "git")]
#[test]
fn the_selected_row_reverses_only_its_colored_parts() {
    let mut app = App::new(fixture("selbar"));
    press(&mut app, KeyCode::Right);
    // Selected open folder reverses only its chevron and name ("▾ A", cols 0..3).
    let folder_term = draw_at(&mut app, 80, 8);
    let fb = folder_term.backend().buffer();
    assert!((0..3).all(|x| fb[(x, 1)].modifier.contains(Modifier::REVERSED)));
    assert!(!(3..30).any(|x| fb[(x, 1)].modifier.contains(Modifier::REVERSED)));

    press(&mut app, KeyCode::Down);
    let path = app.tree.selected().unwrap().path();
    app.git.marks.insert(path, Mark::Changed);
    let terminal = draw_at(&mut app, 80, 8);
    let buffer = terminal.backend().buffer();
    let rev = |x: u16| buffer[(x, 2)].modifier.contains(Modifier::REVERSED);
    // "    inner.md" puts leading indent in 0..4, name in 4..12, gap in 12..29, and git letter in column 29.
    assert!(!(0..4).any(rev), "leading indent stays unreversed");
    assert!((4..12).all(rev), "the name keeps the highlight");
    assert!(!(12..29).any(rev), "no bright bar after the name");
    assert_eq!((buffer[(29, 2)].symbol(), rev(29)), ("M", true), "the git letter keeps the highlight");
}

#[test]
fn with_the_selector_on_the_path_line_no_tree_row_shows_as_selected() {
    // The root row owns the highlight whether selected or being edited.
    let mut app = App::new(fixture("pathsel"));
    let mut terminal = Terminal::new(TestBackend::new(60, 8)).unwrap();
    let mut marked = |app: &mut App| {
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..30).any(|x| buffer[(x, 1)].modifier.intersects(Modifier::REVERSED | Modifier::BOLD))
    };
    assert!(marked(&mut app), "the top tree row shows as selected");
    press(&mut app, KeyCode::Up);
    assert!(app.tree.root_selected && app.bar.is_none() && !marked(&mut app));
    press(&mut app, KeyCode::Right);
    assert!(app.bar.is_some() && !marked(&mut app), "on the path line, the top tree row shows no highlight");
    press(&mut app, KeyCode::Down);
    assert!(app.bar.is_none() && marked(&mut app), "Down selects the top tree row again");
}

#[test]
fn left_on_a_top_row_that_is_not_open_selects_the_root_path() {
    // Left on a non-open top-level row brings focus up to the path line.
    let root = fixture("leftbar");
    let mut app = App::new(root.clone());
    let path = root.to_string_lossy().into_owned();
    assert_eq!((app.tree.sel, app.tree.rows[0].name.as_str(), app.tree.rows[0].open), (0, "A", false));
    press(&mut app, KeyCode::Left);
    assert!(app.tree.root_selected && app.bar.is_none(), "a closed top folder goes to the root row");
    press(&mut app, KeyCode::Right);
    assert_eq!(app.bar.as_ref().map(pathbar::Bar::text), Some(path.as_str()));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Left);
    assert!(app.bar.is_none() && app.tree.sel == 0, "Left in a folder goes to the parent folder, as before");
    press(&mut app, KeyCode::Left);
    assert!(app.bar.is_none() && !app.tree.rows[0].open, "Left on an open top folder closes it, as before");
    let file = app.tree.rows.iter().position(|r| r.name == "a.rs").unwrap();
    app.tree.sel = file;
    press(&mut app, KeyCode::Left);
    assert!(app.tree.root_selected && app.bar.is_none(), "a top file goes to the root row too");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_buffer_keeps_line_endings_and_the_final_newline() {
    let crlf = Buffer::new("ab\r\ncd\r\n");
    assert!(crlf.crlf == [true, true] && crlf.final_newline && !crlf.tabs);
    assert_eq!(
        (crlf.lines.as_slice(), crlf.text().as_str()),
        (["ab", "cd"].map(String::from).as_slice(), "ab\r\ncd\r\n")
    );
    let mut lf = Buffer::new("x\ny");
    assert_eq!((lf.crlf.as_slice(), lf.final_newline, lf.text().as_str()), ([false, false].as_slice(), false, "x\ny"));
    // a newline typed at the end leaves an empty last row that is no record, as git counts the text.
    _ = (lf.cur = Pos::new(1, 1), lf.insert("\n", Kind::Other));
    assert_eq!((lf.lines.len(), lf.text().as_str(), lf.records(), Buffer::new("").records()), (3, "x\ny\n", 2, 0));
    assert_eq!((Buffer::new("x\n").records(), Buffer::new("x\n\n").records(), Buffer::new("x").records()), (1, 2, 1));
    assert!(Buffer::new("\tfoo\n\tbar\n").tabs);
    assert!(!Buffer::new(" space\n\ttab\nplain\t").tabs);
    assert!(Buffer::new(&format!("\t{}\n\ttab\n space", "x".repeat(4096))).tabs);
    assert_eq!(Buffer::new("").lines, [""]);
}

#[test]
fn typing_is_one_undo_step_and_undo_to_the_save_is_clean() {
    let mut b = Buffer::new("one\n");
    "abc".chars().for_each(|c| b.insert(&c.to_string(), Kind::Type));
    assert_eq!(b.lines[0], "abcone");
    b.undo();
    assert_eq!((b.lines[0].as_str(), b.cur, b.dirty()), ("one", Pos::new(0, 0), false));
    b.redo();
    assert_eq!(b.lines[0], "abcone");
    b.mark_saved();
    b.insert("\n", Kind::Other);
    assert_eq!((b.lines.len(), b.dirty()), (2, true));
    b.undo();
    assert!(!b.dirty());
    let mut b = Buffer::new("abc");
    b.cur = Pos::new(0, 3);
    b.delete(false);
    b.delete(false);
    b.undo();
    assert_eq!(b.lines[0], "abc", "two backspaces are one undo step");
}

#[test]
fn a_selection_spans_lines_and_typing_replaces_it() {
    let mut b = Buffer::new("hello\nworld\n");
    b.cur = Pos::new(0, 2);
    b.move_to(Pos::new(1, 3), true);
    let (a, z) = b.selection().unwrap();
    assert_eq!(b.slice(a, z), "llo\nwor");
    b.insert("X", Kind::Type);
    assert_eq!(b.lines, ["heXld"]);
    b.undo();
    assert_eq!(b.lines, ["hello", "world"]);
    let mut b = Buffer::new("ab\ncd");
    b.cur = Pos::new(1, 0);
    b.delete(false);
    assert_eq!((b.lines.as_slice(), b.cur), (["abcd".to_string()].as_slice(), Pos::new(0, 2)));
    let b = Buffer::new("foo.bar  baz");
    assert_eq!(b.word(Pos::new(0, 0), true), Pos::new(0, 3));
    assert_eq!(b.word(Pos::new(0, 12), false), Pos::new(0, 9));
    assert_eq!(b.word_at(Pos::new(0, 5)), (Pos::new(0, 4), Pos::new(0, 7)));
}

#[test]
fn lines_wrap_at_spaces_and_up_and_down_move_by_rows() {
    let line = "hello world foo";
    assert_eq!(text::wrap(line, &text::columns(line), 8), [0, 6, 12]);
    assert_eq!(text::columns("\tа中"), [0, 4, 5, 7]);
    // The ASCII branch of columns gives each character the width that cell gives it.
    let ascii: String = (0u8..128).map(char::from).chain("\tx\t".chars()).collect();
    let mut want = vec![0];
    for c in ascii.chars() {
        let x = *want.last().unwrap();
        want.push(x + text::cell(c, x).1);
    }
    assert_eq!(text::columns(&ascii), want);
    let mut b = Buffer::new("aaaa bbbb cccc\nx");
    b.cur = Pos::new(0, 1);
    b.vertical(1, 5, false);
    assert_eq!(b.cur, Pos::new(0, 6));
    b.vertical(1, 5, true);
    assert_eq!(b.cur, Pos::new(0, 11));
    b.vertical(1, 5, true);
    assert_eq!((b.cur, b.selection()), (Pos::new(1, 1), Some((Pos::new(0, 6), Pos::new(1, 1)))));
}

#[test]
fn ctrl_s_saves_through_a_rename_and_keeps_crlf() {
    let root = fixture("save");
    fs::write(root.join("crlf.txt"), "one\r\ntwo\r\n").unwrap();
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    assert_eq!((app.focus, app.doc_shown()), (Focus::Edit, true));
    type_text(&mut app, "A");
    ctrl(&mut app, 's');
    assert_eq!(fs::read_to_string(root.join("crlf.txt")).unwrap(), "Aone\r\ntwo\r\n");
    assert_eq!(app.msg, Some(("crlf.txt saved".into(), Tone::Named(8))), "the notice names the file first (B58)");
    assert!(!app.doc.as_ref().unwrap().buf.dirty());
    assert!(!fs::read_dir(&root).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().ends_with("frn~")));
    let locked = root.join("locked.txt");
    fs::write(&locked, "x").unwrap();
    let mut perms = fs::metadata(&locked).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&locked, perms.clone()).unwrap();
    assert!(app::write_file(&locked, "y", Default::default(), Some(&app::seen(&locked))).is_err());
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    fs::set_permissions(&locked, perms).unwrap();
    assert_eq!(fs::read_to_string(&locked).unwrap(), "x");
}

#[test]
fn unsaved_edits_ask_save_discard_or_cancel_and_ctrl_q_quits_directly() {
    let root = fixture("prompt");
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    // Clean file with focus in the edit pane quits frn on a single Ctrl-Q.
    ctrl(&mut app, 'q');
    assert_eq!((app.quit, app.focus, app.prompt.is_none()), (true, Focus::Edit, true));
    app.quit = false;
    // Clean open file with focus in the tree also quits frn on a single Ctrl-Q.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    ctrl(&mut app, 'q');
    assert_eq!((app.quit, app.focus, app.prompt.is_none()), (true, Focus::Tree, true));
    app.quit = false;
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    type_text(&mut app, "x");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    press(&mut app, KeyCode::Down);
    assert_eq!((shown(&app).as_str(), lines(&app)[0]), ("z.toml", "xfn main() {}"), "the edits stay in memory");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.prompt, Some(Prompt::Unsaved(Then::Open(root.join("z.toml"), None, None))));
    press(&mut app, KeyCode::Esc);
    assert_eq!((app.prompt.is_none(), lines(&app)[0]), (true, "xfn main() {}"));
    press(&mut app, KeyCode::Enter);
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert_eq!(fs::read_to_string(root.join("a.rs")).unwrap(), "fn main() {}\n", "D discards");
    assert_eq!(lines(&app), ["x = 1"]);
    type_text(&mut app, "y");
    ctrl(&mut app, 'q');
    assert_eq!(app.prompt, Some(Prompt::Unsaved(Then::Quit)));
    press(&mut app, KeyCode::Esc);
    assert_eq!((app.prompt.is_none(), app.quit), (true, false));
    ctrl(&mut app, 'q');
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert_eq!(fs::read_to_string(root.join("z.toml")).unwrap(), "yx = 1\n");
    assert!(app.quit, "S saves and quits directly");
    app.quit = false;
    type_text(&mut app, "z");
    ctrl(&mut app, 'q');
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert_eq!(fs::read_to_string(root.join("z.toml")).unwrap(), "yx = 1\n", "D discards without saving");
    assert!(app.quit, "D discards and quits directly");
}

#[test]
fn ctrl_q_works_from_bars_fields_and_help_but_not_prompts() {
    let root = fixture("qglobal");
    let mut app = App::new(root.clone());
    // Clean states: path bar, new/rename field, Find, Go to line, and F1 help all quit on Ctrl-Q.
    ctrl(&mut app, 'l');
    assert!(app.bar.is_some());
    ctrl(&mut app, 'q');
    assert_eq!((app.quit, app.bar.is_none()), (true, true), "Ctrl-Q quits from path bar");
    app.quit = false;

    ctrl(&mut app, 'n');
    assert!(app.naming.is_some());
    ctrl(&mut app, 'q');
    assert_eq!((app.quit, app.naming.is_none()), (true, true), "Ctrl-Q quits from Ctrl-N field");
    app.quit = false;

    press(&mut app, KeyCode::F(2));
    assert!(app.naming.is_some());
    ctrl(&mut app, 'q');
    assert_eq!((app.quit, app.naming.is_none()), (true, true), "Ctrl-Q quits from F2 rename field");
    app.quit = false;

    open_file(&mut app, "a.rs");
    ctrl(&mut app, 'f');
    assert!(app.seek.is_some());
    ctrl(&mut app, 'q');
    assert_eq!((app.quit, app.seek.is_none()), (true, true), "Ctrl-Q quits from Find");
    app.quit = false;

    ctrl(&mut app, 'g');
    assert!(app.seek.is_some());
    ctrl(&mut app, 'q');
    assert_eq!((app.quit, app.seek.is_none()), (true, true), "Ctrl-Q quits from Go to line");
    app.quit = false;

    press(&mut app, KeyCode::F(1));
    assert!(app.help.is_some());
    ctrl(&mut app, 'q');
    assert_eq!((app.quit, app.help.is_none()), (true, true), "Ctrl-Q quits from F1 help");
    app.quit = false;

    // Dirty file: Ctrl-Q from help, path bar, or Find closes the overlay and prompts S/D/Esc.
    type_text(&mut app, "x");
    press(&mut app, KeyCode::F(1));
    ctrl(&mut app, 'q');
    assert_eq!((app.quit, app.help.is_none(), app.prompt.clone()), (false, true, Some(Prompt::Unsaved(Then::Quit))));
    // While the confirmation prompt is open, Ctrl-Q does not bypass it.
    ctrl(&mut app, 'q');
    assert_eq!((app.quit, app.prompt.clone()), (false, Some(Prompt::Unsaved(Then::Quit))));
    press(&mut app, KeyCode::Esc);

    ctrl(&mut app, 'l');
    ctrl(&mut app, 'q');
    assert_eq!((app.quit, app.bar.is_none(), app.prompt.clone()), (false, true, Some(Prompt::Unsaved(Then::Quit))));
    press(&mut app, KeyCode::Esc);

    ctrl(&mut app, 'f');
    ctrl(&mut app, 'q');
    assert_eq!((app.quit, app.seek.is_none(), app.prompt.clone()), (false, true, Some(Prompt::Unsaved(Then::Quit))));
    press(&mut app, KeyCode::Esc);

    // Delete confirmation prompt also blocks Ctrl-Q until confirmed or Esc.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    press(&mut app, KeyCode::Delete);
    assert!(matches!(app.prompt, Some(Prompt::Delete(..))));
    ctrl(&mut app, 'q');
    assert!(!app.quit && matches!(app.prompt, Some(Prompt::Delete(..))));
}

#[test]
fn a_change_on_disk_reloads_a_clean_file_and_warns_before_it_overwrites_edits() {
    let root = fixture("reload");
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    fs::write(root.join("a.rs"), "fn other() {}\n").unwrap();
    app.tick();
    assert_eq!(lines(&app), ["fn other() {}"]);
    type_text(&mut app, "z");
    fs::write(root.join("a.rs"), "fn third() {}\n\n").unwrap();
    app.tick();
    assert!(app.doc.as_ref().unwrap().changed);
    assert_eq!(lines(&app), ["zfn other() {}"]);
    ctrl(&mut app, 's');
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(Then::Stay, ..))));
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert_eq!(fs::read_to_string(root.join("a.rs")).unwrap(), "zfn other() {}\n");
}

#[cfg(feature = "git")]
#[test]
fn the_text_shows_no_gutter_bars_and_the_name_below_takes_the_git_color_of_the_file() {
    let mut app = App::new(fixture("nobars"));
    _ = (app.git.source = Some(git::Source::default()), open_file(&mut app, "a.rs"));
    let path = app.doc.as_ref().unwrap().path.clone();
    app.git.gutter.shown[0] = app.gutter_tag().zip(g2a_marks(&[0]));
    assert!(app.git.gut(app.gutter_tag().as_ref()).is_some(), "the gutter has marks for line 1");
    let cells = |app: &mut App| {
        let terminal = draw_at(app, 60, 8);
        let b = terminal.backend().buffer();
        let x0 = app.tree_w() + 1;
        (b[(x0, 1)].symbol().to_string() + b[(x0 + 1, 1)].symbol(), b[(x0, 7)].fg)
    };
    // No gutter bars in the text; the name on the bottom row says what the tree says.
    assert_eq!(cells(&mut app), ("1 ".into(), BLUE));
    app.git.marks.insert(path.clone(), Mark::Changed);
    assert_eq!(cells(&mut app), ("1 ".into(), YELLOW));
    app.git.marks.insert(path, Mark::Staged);
    assert_eq!(cells(&mut app), ("1 ".into(), PURPLE));
}

#[cfg(feature = "extras")]
#[test]
fn the_edit_pane_shows_numbers_the_cursor_the_mark_and_takes_clicks() {
    let mut app = App::new(fixture("editpane"));
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Up);
    let mut terminal = draw_at(&mut app, 80, 8);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 36, 1);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 40, 1);
    let buf = &app.doc.as_ref().unwrap().buf;
    assert_eq!(buf.selection(), Some((Pos::new(0, 3), Pos::new(0, 7))), "a click starts editing, a drag selects");
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 40, 1);
    for _ in 0..4 {
        app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    }
    type_text(&mut app, "x");
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let buffer = terminal.backend().buffer();
    let cols = |y: u16, from: u16| (from..60).map(|x| buffer[(x, y)].symbol()).collect::<String>();
    assert!(cols(1, 31).starts_with("1 fn x() {}"), "{}", cols(1, 31));
    assert_eq!(buffer[(31, 1)].fg, TEXT, "the current line number is in the text color");
    let cursor = &buffer[(37, 1)];
    assert_eq!((cursor.fg, cursor.modifier.contains(Modifier::REVERSED)), (BLUE, true));
    assert!(cols(7, 31).starts_with("a.rs +  ln 1, col 5"), "{}", cols(7, 31));
}

#[test]
fn the_path_bar_expands_home_relative_and_quoted_paths() {
    let root = PathBuf::from("/r");
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    assert_eq!(pathbar::expand("~", &root), home);
    assert_eq!(pathbar::expand("~/x", &root), home.join("x"));
    assert_eq!(pathbar::expand("src", &root), root.join("src"));
    assert_eq!(pathbar::expand(" \"src\" ", &root), root.join("src"), "quotes from a pasted path go away");
}

#[test]
fn tab_completes_the_common_start_then_goes_through_the_matches() {
    let root = fixture("complete");
    for dir in ["alpha", "alps", "beta"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    let mut app = App::new(root.clone());
    bar_type(&mut app, "al");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "alp");
    for want in ["alpha", "alps", "alpha"] {
        press(&mut app, KeyCode::Tab);
        assert_eq!(bar_text(&app), want);
    }
    bar_type(&mut app, "be");
    assert_eq!(app.bar.as_ref().unwrap().hint, "ta", "the first match shows dim after the cursor");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "beta/");
    press(&mut app, KeyCode::Esc);
    assert!(app.bar.is_none() && app.tree.root == root);
}

#[cfg(feature = "extras")]
#[test]
fn enter_in_the_path_bar_changes_the_root_or_opens_a_file() {
    let root = fixture("go");
    let mut app = App::new(root.clone());
    bar_type(&mut app, "missing");
    press(&mut app, KeyCode::Enter);
    assert!(app.bar.is_some() && matches!(app.msg, Some((_, Tone::Bad))), "a missing path keeps the bar open");
    bar_type(&mut app, "A");
    press(&mut app, KeyCode::Enter);
    let a = std::fs::canonicalize(root.join("A")).unwrap();
    assert_eq!((app.bar.is_none(), &app.tree.root), (true, &a));
    assert_eq!(names(&app.tree), ["inner.md"]);
    bar_type(&mut app, &root.join("z.toml").to_string_lossy());
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.tree.root, std::fs::canonicalize(&root).unwrap());
    assert_eq!((app.focus, lines(&app)), (Focus::Edit, vec!["x = 1"]), "a file opens and its folder is the root");
    let w = (plain_path(&app.tree.root).len() + 24).max(60) as u16;
    let mut terminal = Terminal::new(TestBackend::new(w, 8)).unwrap();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 5, 0);
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let top: String = (0..w).map(|x| terminal.backend().buffer()[(x, 0)].symbol()).collect();
    assert!(app.bar.is_some() && top.contains("-go/go "), "a click opens the bar at the end of the path: {top}");
}

#[test]
fn a_new_root_drops_the_old_preview() {
    let root = fixture("new-root");
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert!(app.view.as_ref().is_some_and(|v| v.path.ends_with("a.rs")));
    bar_type(&mut app, "b");
    press(&mut app, KeyCode::Enter);
    assert!(app.view.is_none(), "the empty folder b shows no file from the old root");
}

#[test]
fn each_folder_has_its_own_row_the_filter_keeps_parents_and_changes_refresh() {
    let root = fixture("chain");
    fs::create_dir_all(root.join("c/d")).unwrap();
    fs::write(root.join("c/d/e.txt"), "e").unwrap();
    let mut tree = Tree::new(root.clone());
    assert_eq!(names(&tree), ["A", "b", "c", "a.rs", "z.toml"], "c holds only d and still shows alone");
    tree.open(2);
    assert_eq!(names(&tree), ["A", "b", "c", "d", "a.rs", "z.toml"]);
    tree.open(3);
    tree.open(0);
    assert_eq!(names(&tree), ["A", "inner.md", "b", "c", "d", "e.txt", "a.rs", "z.toml"]);
    tree.select_root();
    tree.set_filter("E".into());
    wait_filter(&mut tree);
    assert_eq!(names(&tree), ["A", "inner.md", "c", "d", "e.txt"], "names match without case, and parents stay");
    tree.set_filter(String::new());
    // A folder that the filter left to read again reads in full at its next check, so a check with a change can come
    // before one with no change. The test takes the first check with no change and looks at that check.
    let check = |tree: &mut Tree| {
        let rows = tree.rows.as_ptr();
        (tree.refresh(), tree.rows.as_ptr() == rows)
    };
    let first = (0..50).map(|_| check(&mut tree)).find(|&(changed, _)| !changed);
    assert_eq!(first, Some((false, true)), "the times settle, and B1: a check with no change keeps the rows");
    fs::write(root.join("c/d/f.txt"), "f").unwrap();
    fs::write(root.join("c/g.txt"), "g").unwrap();
    assert!(tree.refresh());
    assert_eq!(
        names(&tree),
        ["A", "inner.md", "b", "c", "d", "e.txt", "f.txt", "g.txt", "a.rs", "z.toml"],
        "the new files in the open folders c and d show"
    );
}

#[test]
fn ctrl_n_makes_files_and_folders_and_never_overwrites() {
    let root = fixture("new");
    let mut app = App::new(root.clone());
    ctrl(&mut app, 'n');
    type_text(&mut app, "x/y.md");
    press(&mut app, KeyCode::Enter);
    let made = root.join("A").join("x/y.md");
    assert!(made.is_file() && app.naming.is_none(), "the name goes in the selected folder A");
    assert_eq!((app.focus, app.doc.as_ref().map(|d| d.path.clone())), (Focus::Edit, Some(made)));
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("y.md"), "the new file is open and selected");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    app.tree.sel = 0;
    ctrl(&mut app, 'n');
    type_text(&mut app, "inner.md");
    press(&mut app, KeyCode::Enter);
    assert!(app.naming.is_some() && matches!(app.msg, Some((_, Tone::Bad))), "a name in use keeps the field open");
    assert_eq!(fs::read_to_string(root.join("A/inner.md")).unwrap(), "# inner\n");
    press(&mut app, KeyCode::Esc);
    ctrl(&mut app, 'n');
    type_text(&mut app, "../out");
    press(&mut app, KeyCode::Enter);
    assert!(app.naming.is_some() && !root.join("../out").exists(), "a name must stay in its folder");
    press(&mut app, KeyCode::Esc);
    ctrl(&mut app, 'n');
    type_text(&mut app, "new/");
    press(&mut app, KeyCode::Enter);
    assert!(root.join("A/new").is_dir());
}

#[test]
fn f2_renames_in_place_and_the_open_file_follows() {
    let root = fixture("rename");
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.focus, Focus::Edit);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    // a rename away and back gives the open file a new gutter tag, so an old request cannot hold it.
    #[cfg(feature = "git")]
    let tag = {
        app.git.source = Some(git::Source::default());
        app.gutter_tag()
    };
    for name in ["x.rs", "a.rs"] {
        press(&mut app, KeyCode::F(2));
        _ = ((0..4).for_each(|_| press(&mut app, KeyCode::Backspace)), type_text(&mut app, name));
        press(&mut app, KeyCode::Enter);
    }
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("a.rs")));
    #[cfg(feature = "git")]
    {
        assert!(tag.is_some() && app.gutter_tag() != tag, "{tag:?}");
        app.git.source = None;
    }
    press(&mut app, KeyCode::F(2));
    assert_eq!(app.naming.as_ref().map(|(_, bar)| bar.text()), Some("a.rs"));
    press(&mut app, KeyCode::Home);
    type_text(&mut app, "b");
    press(&mut app, KeyCode::Enter);
    assert!(root.join("ba.rs").is_file() && !root.join("a.rs").exists());
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("ba.rs")));
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("ba.rs"));
    press(&mut app, KeyCode::F(2));
    for _ in 0..5 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "z.toml");
    press(&mut app, KeyCode::Enter);
    assert!(app.naming.is_some() && root.join("ba.rs").is_file(), "an item with that name is never replaced");
    assert_eq!(app.msg.as_ref().unwrap().0, "cannot rename z.toml: z.toml already exists");
}

#[test]
fn delete_asks_in_red_and_esc_keeps_the_file() {
    let root = fixture("delete");
    let mut app = App::new(root.clone());
    app.tree.sel = 2;
    press(&mut app, KeyCode::Delete);
    assert_eq!(app.prompt, Some(Prompt::Delete(root.join("a.rs"), app.tree.listed(&root.join("a.rs")))));
    let terminal = draw_at(&mut app, 100, 8);
    // A prompt takes the whole bottom row, so its keys show in a narrow pane too.
    let status: String = (0..100).map(|x| terminal.backend().buffer()[(x, 7)].symbol()).collect();
    assert!(status.starts_with("delete a.rs? Enter moves it to the"), "{status}");
    assert_eq!(terminal.backend().buffer()[(10, 7)].fg, ui::RED);
    press(&mut app, KeyCode::Esc);
    assert!(app.prompt.is_none() && root.join("a.rs").is_file());
}

#[test]
fn the_linux_trash_keeps_the_old_path_and_never_reuses_a_name() {
    let root = fixture("trash");
    let trash = root.join("Trash");
    for _ in 0..2 {
        fs::write(root.join("a b.txt"), "x").unwrap();
        crate::trash::put_in(&root.join("a b.txt"), &trash).unwrap();
    }
    assert!(!root.join("a b.txt").exists());
    assert!(trash.join("files/a b.txt").is_file() && trash.join("files/a b.txt.2").is_file());
    use std::os::unix::fs::PermissionsExt;
    let file = trash.join("info/a b.txt.trashinfo");
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o077, 0);
    let info = fs::read_to_string(file).unwrap();
    assert!(info.starts_with("[Trash Info]\nPath=/") && info.contains("/a%20b.txt\nDeletionDate=20"), "{info}");
}

#[test]
fn ctrl_o_goes_back_to_the_previous_file_and_the_tree_shows_it() {
    let root = fixture("back");
    let mut app = App::new(root.clone());
    for code in [KeyCode::Right, KeyCode::Down, KeyCode::Enter] {
        press(&mut app, code);
    }
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    for code in [KeyCode::Left, KeyCode::Left, KeyCode::Down, KeyCode::Down, KeyCode::Down, KeyCode::Enter] {
        press(&mut app, code);
    }
    assert_eq!(names(&app.tree), ["A", "b", "a.rs", "z.toml"]);
    ctrl(&mut app, 'o');
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("A").join("inner.md")));
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("inner.md"), "the folder opens again");
    ctrl(&mut app, 'o');
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("z.toml")));
}

#[test]
fn the_filter_and_the_new_name_take_the_last_tree_row() {
    let root = fixture("rows");
    let mut app = App::new(root);
    press(&mut app, KeyCode::Up);
    type_text(&mut app, "z");
    wait_filter(&mut app.tree);
    let mut terminal = draw_at(&mut app, 80, 6);
    let row = |terminal: &Terminal<TestBackend>, y: u16| -> String {
        (0..29).map(|x| terminal.backend().buffer()[(x, y)].symbol()).collect::<String>().trim_end().to_string()
    };
    assert_eq!((row(&terminal, 1), row(&terminal, 5)), ("  z.toml".into(), "filter: z".into()));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Down);
    ctrl(&mut app, 'n');
    type_text(&mut app, "q");
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert_eq!((row(&terminal, 2), row(&terminal, 5)), ("▸ b".into(), "new: q".into()));
}

#[cfg(feature = "git")]
#[test]
fn git_status_gives_marks_and_a_closed_folder_takes_one_color() {
    let top = PathBuf::from("top");
    // Porcelain v2: `1` changed, `2` renamed with its old path next, `u` unmerged, `?` new.
    let (m, u) = ("N... 100644 100644 100644 h h", "N... 100644 100644 100644 100644 h h h");
    let out = format!(
        "1 .M {m} src/a.rs\0? new/x.txt\x002 R. {m} R100 b.rs\0old.rs\0u UU {u} c.rs\x001 A. {m} d.rs\0? new/y.txt\0\
         1 .D {m} src/gone.rs\x001 M. {m} st/s.rs\x001 D. {m} st/t.rs\x001 MM {m} part.rs\x001 AM {m} added.rs\0\
         1 M. {m} mix/s.rs\0? mix/n.rs\0"
    );
    let mut git = Git::default();
    git.marks = git::parse(&top, out.as_bytes()).0;
    git.dirs = git::folders(&top, &git.marks);
    let mark = |rel: &str| git.marks.get(&top.join(rel.split('/').collect::<PathBuf>())).copied();
    assert_eq!(mark("src/a.rs"), Some(Mark::Changed));
    assert_eq!(mark("new/x.txt"), Some(Mark::New));
    assert_eq!(mark("b.rs"), Some(Mark::Staged), "a staged rename marks the new path");
    assert_eq!(mark("old.rs"), None, "the old path of a rename is not a file");
    assert_eq!(mark("c.rs"), Some(Mark::Conflict));
    assert_eq!(mark("d.rs"), Some(Mark::Staged), "a staged new file shows S");
    assert_eq!(
        (mark("st/s.rs"), mark("part.rs"), mark("added.rs")),
        (Some(Mark::Staged), Some(Mark::Changed), Some(Mark::New))
    );
    assert_eq!(git.marks.len(), 13);
    assert_eq!(git.mark(&top.join("st"), true), Some(Mark::Staged), "all changes staged: purple");
    assert_eq!(git.mark(&top.join("mix"), true), Some(Mark::Changed), "staged and new: yellow");
    assert_eq!(git.mark(&top.join("new"), true), Some(Mark::New), "only new files: green");
    assert_eq!(git.mark(&top.join("src"), true), Some(Mark::Changed), "a changed or deleted file: yellow");
    assert_eq!(git.mark(&top.join("src"), false), None, "an open folder takes no color");
    assert_eq!(git.mark(&top.join("other"), true), None);
    assert!(git::parse(&top, b"").0.is_empty());
}

#[cfg(feature = "git")]
#[test]
fn the_folder_colors_made_once_match_a_scan_of_all_marks() {
    // the color of each folder, made once for each git run, is the color that a scan of all the
    // marks under the folder gives: green when all are new, purple when all are staged, else yellow.
    let (top, root) = (PathBuf::from("top"), PathBuf::from("top").join("r"));
    for seed in 0..40u64 {
        let mut x = seed;
        let mut next = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) % n
        };
        let mut marks = std::collections::HashMap::new();
        for _ in 0..12 {
            let parts: Vec<String> = (0..1 + next(4)).map(|_| ["a", "b", "c"][next(3) as usize].to_string()).collect();
            let base = if next(5) == 0 { &top } else { &root };
            let mark = [Mark::New, Mark::Staged, Mark::Changed, Mark::Conflict][next(4) as usize];
            marks.insert(base.join(parts.iter().collect::<PathBuf>()), mark);
        }
        let dirs = git::folders(&root, &marks);
        let mut git = Git::default();
        (git.marks, git.dirs) = (marks.clone(), dirs.clone());
        let scan = |dir: &PathBuf| {
            let mut inside = marks.iter().filter(|(p, _)| p.starts_with(dir)).map(|(_, m)| *m);
            let first = inside.next()?;
            let same = [Mark::New, Mark::Staged].contains(&first) && inside.all(|m| m == first);
            Some(if same { first } else { Mark::Changed })
        };
        for dir in marks.keys().flat_map(|p| p.ancestors()).filter(|d| d.starts_with(&root) && *d != root) {
            assert_eq!(git.mark(dir, true), scan(&dir.to_path_buf()), "{dir:?} in {marks:?}");
        }
        assert!(dirs.keys().all(|d| d.starts_with(&root) && *d != root), "no folder outside the root: {dirs:?}");
        // A path is in the folder list only when a mark is under it, so a file mark is not copied there.
        let under = |d: &PathBuf| marks.keys().any(|p| p != d && p.starts_with(d));
        assert!(dirs.keys().all(under), "folders only: {dirs:?}");
    }
}

#[cfg(feature = "git")]
#[test]
fn a_git_repo_colors_changed_and_new_files_and_no_repo_gives_no_colors() {
    let root = std::fs::canonicalize(fixture("git")).unwrap();
    fs::remove_dir_all(root.join(".git")).unwrap();
    if !git_ok(&root, &["init", "-q"]) {
        return no_repo_here("the repo half of this test");
    }
    if !git_sandbox_here(&root) {
        return;
    }
    fs::create_dir(root.join("c")).unwrap();
    fs::write(root.join("c/old.txt"), "old\n").unwrap();
    assert!(git_ok(&root, &["add", "."]) && git_ok(&root, &["commit", "-q", "-m", "one"]));
    fs::write(root.join("a.rs"), "fn main() { changed() }\n").unwrap();
    fs::write(root.join("b/new.txt"), "new\n").unwrap();
    fs::write(root.join("c/old.txt"), "changed\n").unwrap();
    fs::write(root.join("n.md"), "new\n").unwrap();
    let mut app = App::new(root.clone());
    git_idle(&mut app);
    assert_eq!(names(&app.tree), ["A", "b", "c", "a.rs", "n.md", "z.toml"]);
    let terminal = draw_at(&mut app, 80, 9);
    let buffer = terminal.backend().buffer();
    let at = |x: u16, y: u16| (buffer[(x, y)].symbol().to_string(), buffer[(x, y)].fg);
    assert_eq!(at(2, 1).1, BLUE, "A has no change, so it keeps the folder color");
    assert_eq!(at(2, 2).1, GREEN, "b holds only a new file");
    assert_eq!(at(2, 3).1, YELLOW, "c holds a changed file");
    assert_eq!((at(2, 4).1, at(29, 4)), (YELLOW, ("M".into(), YELLOW)));
    assert_eq!((at(2, 5).1, at(29, 5)), (GREEN, ("U".into(), GREEN)));
    assert_ne!(at(2, 6).1, YELLOW, "z.toml has no change, so it keeps its file type color");
    assert_eq!(at(29, 6).0, " ");
    assert_eq!(at(29, 3).0, " ", "a folder shows no letter");
    // A save runs git again, so a file that is clean again loses its color.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.focus, Focus::Edit);
    for _ in 0.."fn main() { changed() }".len() {
        app.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
    }
    type_text(&mut app, "fn main() {}");
    ctrl(&mut app, 's');
    git_idle(&mut app);
    assert!(app.git.mark(&root.join("a.rs"), false).is_none(), "the saved file matches the commit");
    assert!(app.git.mark(&root.join("n.md"), false).is_some());
    let _ = fs::remove_dir_all(&root);
    // No repo: no colors and no error.
    let plain = std::fs::canonicalize(fixture("nogit")).unwrap();
    let mut app = App::new(plain.clone());
    git_idle(&mut app);
    assert!(app.git.marks.is_empty());
    assert!(app.msg.is_none());
    let _ = fs::remove_dir_all(&plain);
}

#[cfg(feature = "git")]
#[test]
fn a_repo_config_cannot_make_git_status_run_its_programs() {
    let list = "filter.evil.clean\0filter.a.b.process\0";
    let args = git::safe_args(list).unwrap().join(" ");
    assert!(
        args.starts_with(
            "-c core.fsmonitor=false -c protocol.allow=never -c filter.evil.clean= -c filter.evil.smudge= "
        ),
        "{args}"
    );
    assert!(
        args.contains("-c filter.evil.required=false -c filter.a.b.clean= ") && args.ends_with("a.b.required=false")
    );
    let root = std::fs::canonicalize(fixture("hostile")).unwrap();
    fs::remove_dir_all(root.join(".git")).unwrap();
    let git_in = |args: &[&str]| {
        let id = ["-c", "user.name=frn", "-c", "user.email=frn@example.invalid"];
        cmd_output(std::process::Command::new("git").args(id).args(args).current_dir(&root))
            .is_ok_and(|o| o.status.success())
    };
    if !git_in(&["init", "-q"]) {
        return no_repo_here("this test");
    }
    if !git_sandbox_here(&root) {
        return;
    }
    assert!(git_in(&["add", "."]) && git_in(&["commit", "-q", "-m", "one"]));
    let probes = private_dir("probe");
    MADE.with(|made| made.0.borrow_mut().push(probes.clone()));
    let marker = |m: &str| probes.join(m);
    let touch = |m: &str| format!("touch '{}'; ", marker(m).to_string_lossy().replace('\\', "/"));
    assert!(git_in(&["config", "core.fsmonitor", &(touch("fsmonitor") + "true")]));
    assert!(git_in(&["config", "filter.evil.clean", &(touch("clean") + "cat")]));
    assert!(git_in(&["config", "filter.evil.process", &touch("process")]));
    fs::write(root.join(".git/info/attributes"), "* filter=evil\n").unwrap();
    fs::write(root.join("a.rs"), "fn naim() {}\n").unwrap();
    let ran = || ["fsmonitor", "clean", "process"].into_iter().filter(|m| marker(m).exists()).collect::<Vec<_>>();
    let clear = || ["fsmonitor", "clean", "process"].map(|m| fs::remove_file(marker(m)).is_ok());
    let frn_git = || {
        let mut repo = Git::default();
        repo.start(&root);
        for _ in 0..400 {
            repo.poll(&root);
            if !repo.busy() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        repo
    };
    assert_eq!(frn_git().mark(&root.join("a.rs"), false), Some(Mark::Changed));
    assert_eq!(ran(), Vec::<&str>::new(), "frn's git status ran no program from the repo config");
    // The same repo makes a plain git status run them, so the check above means something.
    assert!(git_in(&["--no-optional-locks", "status", "--porcelain"]));
    assert!(!ran().is_empty());
    clear();
    // A driver name with = would end the -c key early, so frn shows no colors for that repo.
    assert!(git_in(&["config", "--unset", "core.fsmonitor"]) && git_in(&["config", "--unset", "filter.evil.process"]));
    assert!(git_in(&["config", "filter.a=b.clean", &(touch("clean") + "cat")]));
    fs::write(root.join(".git/info/attributes"), "* filter=a=b\n").unwrap();
    assert!(frn_git().marks.is_empty());
    assert_eq!(ran(), Vec::<&str>::new());
    assert!(git_in(&["--no-optional-locks", "status", "--porcelain"]));
    assert_eq!(ran(), ["clean"], "a plain git status runs the a=b driver");
    clear();
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn syntax_colors_keywords_strings_comments_and_markdown_code() {
    use Lang::*;
    let n = State::Normal;
    let t = |lang, text, state| toks(lang, text, state);
    assert_eq!(t(Rust, r#"fn x "a\"" // c"#, n), ("ww...sssss.cccc".into(), n));
    assert_eq!(t(Rust, "a /* b", n), ("..cccc".into(), State::Block));
    assert_eq!(t(Rust, "c */ fn", State::Block), ("cccc.ww".into(), n));
    assert_eq!(t(Rust, "'a 'b'", n).0, "...sss", "a lifetime is not a string");
    assert_eq!(t(Rust, r"'\n'", n).0, "ssss");
    assert_eq!(t(Rust, "if1 x_if r#", n).0, "...........", "keywords are whole words");
    assert_eq!(t(Python, r#"x = """a"#, n), ("....ssss".into(), State::Triple('"')));
    assert_eq!(t(Python, r#"b""" # c"#, State::Triple('"')), ("ssss.ccc".into(), n));
    assert_eq!(t(Python, "if 'it' and x:", n).0, "ww.ssss.www...");
    assert_eq!(t(Python, "'open", n), ("sssss".into(), n), "a Python string ends at the line end");
    assert_eq!(t(Shell, "echo $# a#b # c", n).0, "............ccc");
    assert_eq!(t(Shell, "if x; then", n).0, "ww....wwww");
    assert_eq!(t(Shell, r"'a\' b", n).0, "ssss..", "a backslash in single quotes is kept as it is");
    assert_eq!(t(Shell, "\"open", n).1, State::Str('"'), "a shell string goes on to the next line");
    assert_eq!(t(Json, r#"{"k": true, "n": null}"#, n).0, ".sss..wwww..sss..wwww.");
    assert_eq!(t(Toml, "[pkg]", n).0, "wwwww");
    assert_eq!(t(Toml, r"a = 'C:\x' # c", n).0, "....ssssss.ccc");
    assert_eq!(t(Markdown, "# Title", n).0, "wwwwwww");
    assert_eq!(t(Markdown, "#tag", n).0, "....");
    assert_eq!(t(Markdown, "a `b` c", n).0, "..kkk..");
    assert_eq!(t(Markdown, "a ``b`c`` d `e", n).0, "..kkkkkkk.....", "a run of two ends at a run of two");
    let fence = State::Fence('`', 3);
    assert_eq!(t(Markdown, "``` rust", n), ("kkkkkkkk".into(), fence));
    assert_eq!(t(Markdown, "# not a heading", fence), ("kkkkkkkkkkkkkkk".into(), fence));
    assert_eq!(t(Markdown, "```", fence), ("kkk".into(), n));
    assert_eq!(syntax::lang(std::path::Path::new("a.RS")), Some(Rust));
    assert_eq!(syntax::lang(std::path::Path::new(".bashrc")), Some(Shell));
    assert_eq!(syntax::lang(std::path::Path::new("a.txt")), None);
    // The kept line states follow an edit.
    let mut lines: Vec<String> = ["/* a", "b */", "c"].map(String::from).to_vec();
    let mut colors = Syntax::new(std::path::Path::new("x.rs"));
    assert_eq!(colors.tokens(&lines, 1)[0], Token::Comment);
    lines[0] = "a".into();
    colors.edited(0);
    assert_eq!(colors.tokens(&lines, 1)[0], Token::Plain);
    assert!(Syntax::new(std::path::Path::new("x.txt")).tokens(&lines, 2).is_empty());
}

#[cfg(feature = "extras")]
#[test]
fn the_preview_and_the_open_file_show_syntax_colors_and_an_edit_recolors_later_lines() {
    let root = fixture("syntax");
    fs::write(root.join("s.rs"), "fn f() { \"s\" } // c\nlet x = 1;\n").unwrap();
    let mut app = App::new(root.clone());
    for code in [KeyCode::End, KeyCode::Up] {
        press(&mut app, code);
    }
    assert_eq!(shown(&app), "s.rs");
    let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
    let mut cells = |app: &mut App, y: u16, xs: [u16; 4]| {
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        xs.map(|x| (buffer[(x, y)].fg, buffer[(x, y)].modifier.contains(Modifier::ITALIC)))
    };
    // The text starts at column 33, after the divider and "1 ".
    let first = cells(&mut app, 1, [33, 42, 48, 38]);
    assert_eq!(first, [(BLUE, false), (GREEN, false), (DIM, true), (TEXT, false)], "fn, \"s\", // c and f");
    assert_eq!(cells(&mut app, 2, [33, 34, 35, 36])[0], (BLUE, false), "let");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.focus, Focus::Edit);
    type_text(&mut app, "/*");
    assert_eq!(cells(&mut app, 2, [33, 34, 35, 36])[0], (DIM, true), "line 2 is in the new block comment");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_f_finds_without_case_and_ctrl_g_goes_to_a_line() {
    let root = fixture("find");
    fs::write(root.join("f.txt"), "Alpha beta\nalpha\nBETA alpha\n").unwrap();
    let mut app = App::new(root.clone());
    for code in [KeyCode::End, KeyCode::Up] {
        press(&mut app, code);
    }
    assert_eq!(shown(&app), "f.txt");
    ctrl(&mut app, 'f');
    assert_eq!(app.focus, Focus::Edit, "Ctrl-F on a preview starts editing");
    assert!(matches!(app.seek, Some((Seek::Find { .. }, _))));
    let sel = |app: &App| app.doc.as_ref().and_then(|d| d.buf.selection());
    let m = |l, a, z| Some((Pos::new(l, a), Pos::new(l, z)));
    type_text(&mut app, "alpha");
    assert_eq!(sel(&app), m(0, 0, 5));
    press(&mut app, KeyCode::Enter);
    assert_eq!(sel(&app), m(1, 0, 5));
    press(&mut app, KeyCode::Down);
    assert_eq!(sel(&app), m(2, 5, 10));
    let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
    let mut status = |app: &mut App| {
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        let text: String = (31..80).map(|x| buffer[(x, 7)].symbol()).collect();
        let red = (31..80).any(|x| buffer[(x, 7)].fg == ui::RED);
        (text, red)
    };
    let (text, red) = status(&mut app);
    assert!(text.contains("find: alpha") && text.contains("3 of 3") && !red, "{text}");
    press(&mut app, KeyCode::Down);
    assert_eq!(sel(&app), m(0, 0, 5), "Down after the last match goes to the first");
    press(&mut app, KeyCode::Up);
    assert_eq!(sel(&app), m(2, 5, 10), "Up goes to the previous match");
    type_text(&mut app, "x");
    assert_eq!((sel(&app), app.doc.as_ref().unwrap().buf.cur), (None, Pos::new(0, 0)), "no match: back to the start");
    let (text, red) = status(&mut app);
    assert!(text.contains("no match") && red, "{text}");
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Esc);
    assert!(app.seek.is_none());
    assert_eq!(sel(&app), m(0, 0, 5), "Esc keeps the match selected");
    ctrl(&mut app, 'g');
    type_text(&mut app, "3");
    press(&mut app, KeyCode::Enter);
    assert_eq!((app.doc.as_ref().unwrap().buf.cur, app.seek.is_none()), (Pos::new(2, 0), true));
    ctrl(&mut app, 'g');
    type_text(&mut app, "99");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.doc.as_ref().unwrap().buf.cur, Pos::new(2, 0), "a number after the end goes to the last line");
    ctrl(&mut app, 'g');
    type_text(&mut app, "x");
    press(&mut app, KeyCode::Enter);
    assert!(app.seek.is_some() && app.msg.as_ref().is_some_and(|m| m.0 == "type a line number"));
    press(&mut app, KeyCode::Esc);
    assert!(app.seek.is_none());
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn up_on_the_top_row_selects_the_root_and_down_or_esc_closes_the_path_bar() {
    let root = fixture("up");
    let mut app = App::new(root.clone());
    let path = root.to_string_lossy().into_owned();
    mouse(&mut app, MouseEventKind::ScrollUp, 2, 1);
    assert!(app.tree.root_selected && app.bar.is_none(), "the wheel at the first item selects the root");
    press(&mut app, KeyCode::Right);
    mouse(&mut app, MouseEventKind::ScrollUp, 2, 1);
    assert!(app.bar.is_some(), "scrolling up while in the path bar stays in the path bar");
    mouse(&mut app, MouseEventKind::ScrollDown, 2, 1);
    assert!(app.bar.is_none() && app.focus == Focus::Tree && app.tree.sel == 0, "wheel down drops to row 0 like Down");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    assert!(app.bar.is_none() && app.tree.sel == 0, "Up below the top row moves");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.bar.as_ref().map(|b| (b.text(), b.cur)), Some((path.as_str(), path.chars().count())));
    type_text(&mut app, "x");
    press(&mut app, KeyCode::Down);
    assert!(app.bar.is_none() && app.tree.root == root, "Down closes the bar like Esc");
    assert_eq!((app.focus, app.tree.sel), (Focus::Tree, 0));
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Esc);
    assert!(app.tree.root_selected && app.bar.is_none() && app.tree.root == root);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Right);
    type_text(&mut app, "/b");
    press(&mut app, KeyCode::Enter);
    assert!(app.bar.is_none() && app.tree.root.ends_with("b"), "{}", app.tree.root.display());
    press(&mut app, KeyCode::Up);
    assert!(app.tree.root_selected && app.bar.is_none(), "an empty tree lets Up select the root too");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn right_on_a_file_renames_it_and_right_on_a_folder_still_opens_it() {
    let root = fixture("right");
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::Right);
    assert!(app.naming.is_none());
    assert_eq!(names(&app.tree), ["A", "inner.md", "b", "a.rs", "z.toml"]);
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Right);
    assert_eq!(app.naming.as_ref().map(|(_, bar)| bar.text()), Some("a.rs"));
    press(&mut app, KeyCode::Home);
    type_text(&mut app, "c");
    press(&mut app, KeyCode::Enter);
    assert!(root.join("ca.rs").is_file() && !root.join("a.rs").exists());
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert!(app.naming.is_none() && app.focus == Focus::Edit, "Ctrl-Right still edits");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_delete_notice_names_the_item_first_in_grey() {
    let root = fixture("notice");
    let mut app = App::new(root.clone());
    app.msg = Some(app::moved("test.md"));
    let terminal = draw_at(&mut app, 100, 8);
    let buffer = terminal.backend().buffer();
    let status: String = (31..100).map(|x| buffer[(x, 7)].symbol()).collect();
    let want = format!("test.md moved to {}", crate::trash::BIN);
    let at = 31 + status.find(&want).unwrap_or_else(|| panic!("{status}")) as u16;
    assert!((at..at + 7).all(|x| buffer[(x, 7)].fg == DIM), "the name is grey");
    assert!((at + 8..at + want.len() as u16).all(|x| buffer[(x, 7)].fg == GREEN), "the message is green");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "git")]
#[test]
fn f1_shows_the_keys_and_git_letters_and_f1_or_esc_closes_it() {
    let root = fixture("help");
    let mut app = App::new(root.clone());
    let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
    let mut pane = |app: &mut App| -> Vec<(String, Vec<Color>)> {
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        let b = terminal.backend().buffer();
        (1..11)
            .map(|y| ((31..100).map(|x| b[(x, y)].symbol()).collect(), (31..100).map(|x| b[(x, y)].fg).collect()))
            .collect()
    };
    let text = |rows: &[(String, Vec<Color>)]| rows.iter().map(|r| r.0.trim_end()).collect::<Vec<_>>().join("\n");
    press(&mut app, KeyCode::F(1));
    let first = pane(&mut app);
    assert!(text(&first).contains("Tree or editor") && text(&first).contains("Ctrl-L"), "{}", text(&first));
    press(&mut app, KeyCode::Char('x'));
    assert!(app.tree.filter.is_empty(), "other keys do nothing");
    press(&mut app, KeyCode::Down);
    assert_eq!(pane(&mut app)[0].0, first[1].0, "Down scrolls by one row");
    for _ in 0..20 {
        press(&mut app, KeyCode::PageDown);
    }
    let end = pane(&mut app);
    let all = text(&end);
    let row = |c: &str| {
        end.iter().find(|r| r.0.trim_start().starts_with(&format!("{c} "))).unwrap_or_else(|| panic!("{c} in\n{all}"))
    };
    for (letter, color, word) in [("M", YELLOW, "changed"), ("U", GREEN, "new"), ("!", ui::RED, "conflict")] {
        let (line, colors) = row(letter);
        let x = line.find(letter).unwrap();
        assert!(line.contains(word) && colors[x] == color, "{line}");
    }
    // A theme decides the colors, so the closed-folder help line names the letters, not colors.
    let flat = all.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains("closed folder S color if all staged, U color if all new, else M color"), "{flat}");
    assert!(!["purple", "green", "yellow"].iter().any(|c| flat.contains(c)), "{flat}");
    press(&mut app, KeyCode::F(1));
    assert!(!text(&pane(&mut app)).contains("closed folder"), "F1 closes the help");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::F(1));
    assert!(text(&pane(&mut app)).contains("Tree or editor"), "F1 works in the edit pane");
    type_text(&mut app, "y");
    press(&mut app, KeyCode::Esc);
    assert_eq!(
        (lines(&app), app.focus),
        (vec!["fn main() {}"], Focus::Edit),
        "Esc closes it and the file is unchanged"
    );
    assert!(text(&pane(&mut app)).contains("fn main"));
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "git")]
#[test]
fn the_help_wraps_long_rows_in_a_narrow_pane() {
    let root = fixture("helpwrap");
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::F(1));
    // Help, including F7/F8 and project search, takes more than 220 rows at this width.
    let terminal = draw_at(&mut app, 80, 240);
    let b = terminal.backend().buffer();
    let text: String = (1..239).map(|y| (31..80).map(|x| b[(x, y)].symbol()).collect::<String>() + " ").collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let new = [
        "the parent folder the root",
        "the line or lines",
        "at that line and column",
        "to line:column",
        "256",
        "Ctrl-Shift-F, Alt-/",
        "~/.config/frn/keys custom keys (edit directly or ask your agent — see README / llms.txt)",
    ];
    for want in [
        "or a folder if the name ends in /",
        "unsaved edits: save, discard, cancel",
        "else M color",
        "every change is ready to commit",
    ]
    .into_iter()
    .chain(new)
    {
        assert!(text.contains(want), "{want} in {text}");
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn f1_during_a_divider_drag_ends_the_drag() {
    let root = fixture("helpdrag");
    let mut app = App::new(root.clone());
    let w = app.tree_w();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), w, 3);
    press(&mut app, KeyCode::F(1));
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), w, 3);
    press(&mut app, KeyCode::F(1));
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 50, 3);
    assert_eq!(app.tree_w(), w, "the release during the help ended the drag");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn the_help_scrolls_with_the_wheel_copies_a_drag_and_shows_the_most_used_keys_bright() {
    let root = fixture("helpmouse");
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::F(1));
    let terminal = draw_at(&mut app, 200, 30);
    let x = app.tree_w() + 1;
    let y_of = |key: &str| (1..29).find(|&y| row_text(&terminal, y, x).starts_with(&format!("  {key} "))).unwrap();
    // The text of Ctrl-S shows half way between its key and the dim text of Ctrl-L.
    let b = terminal.backend().buffer();
    let (save, path) = (y_of("Ctrl-S"), y_of("Ctrl-L"));
    let what = |y: u16| b[(x + 22, y)].fg;
    assert_eq!((b[(x + 2, save)].fg, what(save), what(path)), (TEXT, ui::HALF, DIM));
    // A terminal theme gives no color to mix, so the most-used rows take the plain text and the others color 8.
    let plain = crate::term::Style::new().fg(Color::Reset);
    assert_eq!((ui::half(ui::Theme::Ansi), ui::half(ui::Theme::Mono)), (plain, plain));
    assert_eq!(ui::dim_for(ui::Theme::Ansi).0, plain.fg(Color::Ansi(8)), "the other rows are muted");
    // Right and Shift-Right are keys, so they show in the key column.
    let tall = draw_at(&mut app, 200, 80);
    let rename = (1..79).map(|y| row_text(&tall, y, x)).find(|r| r.starts_with("  Right, Shift-Right "));
    assert!(rename.is_some_and(|r| r.trim_end().ends_with("rename a file, a folder; again at end selects all")));
    mouse(&mut app, MouseEventKind::ScrollDown, 5, 3);
    assert_eq!(app.help, Some(0), "the wheel over the tree does not scroll the help");
    mouse(&mut app, MouseEventKind::ScrollDown, x + 5, 3);
    assert_eq!(app.help, Some(3));
    mouse(&mut app, MouseEventKind::ScrollUp, x + 5, 3);
    assert_eq!(app.help, Some(0));
    // A drag over two rows highlights, and its release copies the text it covered, the end not in.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x + 2, path - 1);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x + 8, path);
    let terminal = draw_at(&mut app, 200, 30);
    assert!(terminal.backend().buffer()[(x + 7, path)].modifier.contains(Modifier::REVERSED));
    assert!(app.clip.is_empty(), "the copy waits for the button to go up");
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x + 8, path);
    let want = "F1 or Alt-H         this help, also from the path bar, a name field or Find\n  Ctrl-L";
    assert_eq!((app.clip.as_str(), &app.msg, app.help_sel), (want, &copied(), None));
    // A click with no drag copies nothing.
    app.clip.clear();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x + 4, path);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x + 4, path);
    assert!(app.clip.is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_c_in_the_tree_copies_the_full_path_of_the_selected_row() {
    let root = std::fs::canonicalize(fixture("copypath")).unwrap();
    fs::create_dir_all(root.join("c").join("d")).unwrap();
    fs::write(root.join("c").join("d").join("e.txt"), "e\n").unwrap();
    let mut app = App::new(root.clone());
    let cases = [("A", root.join("A"), "A"), ("c", root.join("c"), "c"), ("a.rs", root.join("a.rs"), "a.rs")];
    for (row, path, name) in cases {
        app.tree.sel = app.tree.rows.iter().position(|r| r.name == row).unwrap();
        ctrl(&mut app, 'c');
        assert_eq!(app.clip, plain_path(&path), "row {row}");
        assert!(app.clip.starts_with('/'), "{}", app.clip);
        assert_eq!(app.msg, Some((format!("{name} path copied"), Tone::Copied(name.chars().count()))));
    }
    // With the filter on, Ctrl-C copies and does not type a c into the filter.
    press(&mut app, KeyCode::Char('z'));
    ctrl(&mut app, 'c');
    assert_eq!((app.clip.as_str(), app.tree.filter.as_str()), (&*plain_path(&root.join("z.toml")), "z"));
    // In an empty tree, Ctrl-C does nothing.
    type_text(&mut app, "qqq");
    assert!(app.tree.rows.is_empty());
    ctrl(&mut app, 'c');
    assert!(app.msg.is_none() && app.clip.ends_with("z.toml"), "{:?} {}", app.msg, app.clip);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_c_in_the_path_bar_copies_its_text_and_the_bar_stays_open() {
    let root = std::fs::canonicalize(fixture("copybar")).unwrap();
    let mut app = App::new(root.clone());
    ctrl(&mut app, 'l');
    type_text(&mut app, "/A");
    ctrl(&mut app, 'c');
    let bar = app.bar.as_ref().expect("the bar stays open");
    assert_eq!((app.clip.as_str(), bar.text()), (bar.text(), &*format!("{}/A", plain_path(&root))));
    assert_eq!(app.msg, Some(("A path copied".into(), Tone::Copied(1))), "the notice names the folder (F10)");
    press(&mut app, KeyCode::F(1));
    let terminal = draw_at(&mut app, 140, 100);
    let b = terminal.backend().buffer();
    let all: String = (0..100).map(|y| (0..140).map(|x| b[(x, y)].symbol()).collect::<String>() + "\n").collect();
    assert!(all.contains("copy the full path of the item") && all.contains("copy the path in the bar"), "{all}");
    let _ = fs::remove_dir_all(&root);
}

// A mouse selection copies itself on release, and copy notices are yellow.

/// Shows a.rs ("fn main() {}") in an 80 x 8 terminal (tree width 30), so column 36 of row 1 is on the m of main.
fn show_a_rs(name: &str) -> (App, PathBuf) {
    let root = fixture(name);
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Up);
    draw_at(&mut app, 80, 8);
    (app, root)
}

#[cfg(feature = "extras")]
#[test]
fn the_end_of_a_mouse_drag_copies_the_selection_and_clears_it() {
    let (mut app, root) = show_a_rs("dragcopy");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 36, 1);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 40, 1);
    assert!(app.clip.is_empty() && app.msg.is_none(), "the copy waits for the button to go up");
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 40, 1);
    assert_eq!((app.clip.as_str(), &app.msg), ("main", &copied()));
    let buf = &app.doc.as_ref().unwrap().buf;
    assert_eq!((buf.selection(), buf.cur), (None, Pos::new(0, 7)), "the highlight goes at the release (F11)");
    // A click with no drag, and a drag back to where it started, copy nothing.
    (app.clip, app.msg) = (String::new(), None);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 38, 1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 38, 1);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 36, 1);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 40, 1);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 36, 1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 36, 1);
    assert!(app.clip.is_empty() && app.msg.is_none(), "{} {:?}", app.clip, app.msg);
    // A selection made with the keys copies nothing until Ctrl-C, which shows the same notice.
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
    assert!(app.clip.is_empty() && app.msg.is_none(), "{} {:?}", app.clip, app.msg);
    ctrl(&mut app, 'c');
    assert_eq!((app.clip.as_str(), &app.msg), ("m", &copied()));
    assert!(app.doc.as_ref().unwrap().buf.selection().is_some(), "Ctrl-C keeps the selection");
    assert!(!app.expire(Instant::now() + Duration::from_secs(5)) && app.msg == copied(), "and its notice");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn a_double_click_copies_the_word_at_the_release_and_clears_it() {
    let (mut app, root) = show_a_rs("wordcopy");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 38, 1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 38, 1);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 38, 1);
    assert_eq!(app.doc.as_ref().unwrap().buf.selection(), Some((Pos::new(0, 3), Pos::new(0, 7))));
    assert!(app.clip.is_empty() && app.msg.is_none(), "the copy waits for the release (F11)");
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 38, 1);
    assert_eq!((app.clip.as_str(), &app.msg), ("main", &copied()));
    let buf = &app.doc.as_ref().unwrap().buf;
    assert_eq!((buf.selection(), buf.cur), (None, Pos::new(0, 7)));
    assert!(app.msg_until.is_some(), "the notice has its one second");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn a_mouse_copy_notice_clears_itself_after_one_second() {
    let (mut app, root) = show_a_rs("copytime");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 36, 1);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 40, 1);
    let before = Instant::now();
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 40, 1);
    let until = app.msg_until.expect("a mouse copy sets a time");
    assert!(until >= before + Duration::from_millis(1000) && until <= Instant::now() + Duration::from_millis(1000));
    assert!(!app.expire(until - Duration::from_millis(1)) && app.msg == copied(), "the notice stays for 1000 ms");
    assert!(app.expire(until) && app.msg.is_none() && app.msg_until.is_none(), "then it goes and frn draws");
    assert!(!app.expire(until + Duration::from_secs(1)), "once");
    // A key clears it sooner, and the old time then clears no later notice.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 36, 1);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 40, 1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 40, 1);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    assert!(app.msg.is_none() && app.msg_until.is_none());
    ctrl(&mut app, 'c');
    assert!(!app.expire(Instant::now() + Duration::from_secs(5)) && app.msg == copied());
    // A red notice, such as a busy clipboard, has no timer.
    (app.msg, app.msg_until) = (Some(("busy".into(), Tone::Bad)), Some(Instant::now()));
    assert!(!app.expire(Instant::now() + Duration::from_secs(1)) && app.msg.is_some() && app.msg_until.is_none());
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn a_key_while_the_button_is_down_stops_the_copy_at_the_release() {
    let (mut app, root) = show_a_rs("keycopy");
    // A click held with no drag, Ctrl-A, then the release.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 38, 1);
    ctrl(&mut app, 'a');
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 38, 1);
    assert!(app.clip.is_empty() && app.msg.is_none(), "{} {:?}", app.clip, app.msg);
    // Ctrl-Q during a drag opens the unsaved prompt. Release, press Esc, then click in the tree.
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('x'));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 36, 1);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 40, 1);
    ctrl(&mut app, 'q');
    assert_eq!(app.prompt, Some(Prompt::Unsaved(Then::Quit)));
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 40, 1);
    press(&mut app, KeyCode::Esc);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, 1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 2, 1);
    assert!(app.clip.is_empty() && app.msg.is_none(), "{} {:?}", app.clip, app.msg);
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn a_click_on_the_top_row_while_the_button_is_down_stops_the_copy() {
    // A drag or the second press of a double click, then a press and release on the path bar row.
    let (mut app, root) = show_a_rs("barcopy");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 36, 1);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 40, 1);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 5, 0);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 5, 0);
    assert!(app.clip.is_empty() && app.msg_until.is_none(), "{}", app.clip);
    press(&mut app, KeyCode::Esc);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 38, 1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 38, 1);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 38, 1);
    assert!(app.doc.as_ref().unwrap().buf.selection().is_some(), "the second press selects the word");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 5, 0);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 5, 0);
    assert!(app.clip.is_empty() && app.msg_until.is_none(), "{}", app.clip);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn copy_notices_are_yellow_after_a_grey_name() {
    let root = std::fs::canonicalize(fixture("copycolor")).unwrap();
    let mut app = App::new(root.clone());
    let mut terminal = Terminal::new(TestBackend::new(100, 8)).unwrap();
    for (msg, name) in [(copied(), ""), (None, "A")] {
        app.msg = msg;
        if app.msg.is_none() {
            ctrl(&mut app, 'c');
        }
        terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        let status: String = (31..100).map(|x| buffer[(x, 7)].symbol()).collect();
        let want = format!("{name}{}copied", if name.is_empty() { "" } else { " path " });
        let at = 31 + status.find(&want).unwrap_or_else(|| panic!("{status}")) as u16;
        let n = name.len() as u16;
        assert!((at..at + n).all(|x| buffer[(x, 7)].fg == DIM), "the name is grey");
        assert!((at + n..at + want.len() as u16).all(|x| buffer[(x, 7)].fg == YELLOW), "{want} is yellow");
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_path_bar_notice_names_the_last_folder_and_an_empty_bar_copies_nothing() {
    let root = std::fs::canonicalize(fixture("copyname")).unwrap();
    let mut app = App::new(root.clone());
    let base = plain_path(&root);
    let cases = vec![
        (format!("{base}/A/"), "A"),
        (format!("{base}/A/.."), ".."),
        ("/".into(), "/"),
        (format!("{base}/x:"), "x:"),
    ];
    for (text, name) in cases {
        bar_type(&mut app, &text);
        ctrl(&mut app, 'c');
        assert_eq!(app.clip, text);
        assert_eq!(app.msg, Some((format!("{name} path copied"), Tone::Copied(name.chars().count()))));
    }
    bar_type(&mut app, "");
    (app.clip, app.msg) = ("kept".into(), None);
    ctrl(&mut app, 'c');
    assert_eq!((app.clip.as_str(), &app.msg, app.bar.is_some()), ("kept", &None, true));
    let _ = fs::remove_dir_all(&root);
}
