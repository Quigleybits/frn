use super::*;

#[test]
fn root_selection_and_path_edit_are_separate() {
    let mut app = App::new(fixture("t3137-root-row"));
    press(&mut app, KeyCode::Up);
    assert!(app.bar.is_none() && app.tree.selected().is_none());
    for (code, mods) in [
        (KeyCode::Right, KeyModifiers::NONE),
        (KeyCode::Right, KeyModifiers::SHIFT),
        (KeyCode::F(2), KeyModifiers::NONE),
        (KeyCode::Char('r'), KeyModifiers::ALT),
        (KeyCode::Enter, KeyModifiers::NONE),
    ] {
        app.key(KeyEvent::new(code, mods));
        assert!(app.bar.is_some(), "{code:?} {mods:?}");
        press(&mut app, KeyCode::Esc);
        assert!(app.bar.is_none() && app.tree.selected().is_none());
    }
    press(&mut app, KeyCode::Down);
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("A"));
}

#[cfg(feature = "git")]
#[test]
fn escape_restores_root_scroll_and_f7_starts_at_row_zero() {
    let root = fixture("t3137-root-restore-scroll");
    fs::remove_dir_all(root.join("A")).unwrap();
    fs::remove_dir(root.join("b")).unwrap();
    for name in ["b.rs", "c.rs", "d.rs", "e.rs", "f.rs", "g.rs", "h.rs"] {
        fs::write(root.join(name), "").unwrap();
    }
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::Up);
    assert!(app.tree.root_selected);
    type_text(&mut app, ".rs");
    wait_filter(&mut app.tree);
    press(&mut app, KeyCode::End);
    draw_at(&mut app, 80, 5);
    assert_eq!(app.tree.selected().unwrap().name, "h.rs");
    assert!(app.tree.sel > 0 && app.tree.top > 0);

    press(&mut app, KeyCode::Esc);
    assert!(app.tree.filter.is_empty() && app.tree.root_selected);
    assert_eq!((app.tree.sel, app.tree.top), (0, 0));

    for name in ["a.rs", "h.rs"] {
        app.git.marks.insert(root.join(name), Mark::Changed);
    }
    press(&mut app, KeyCode::F(7));
    assert!(!app.tree.root_selected);
    assert_eq!(app.tree.sel, 0);
    assert_eq!(shown(&app), "a.rs");
}

#[test]
fn filter_discovers_closed_folders_with_relative_paths() {
    let root = fixture("t3137-filter");
    fs::create_dir_all(root.join("sub/deep")).unwrap();
    let file = root.join("sub/deep/needle.rs");
    fs::write(&file, "needle").unwrap();
    let mut app = App::new(root);
    press(&mut app, KeyCode::Up);
    type_text(&mut app, "sub/deep/*.rs");
    assert!(until(&mut app, |a| a.tree.rows.iter().any(|r| r.path() == file)));
    assert_eq!(names(&app.tree), ["sub", "deep", "needle.rs"]);
    assert_eq!(
        (0..app.tree.rows.len()).map(|i| app.tree.rows.shape(i)).collect::<Vec<_>>(),
        [(0, true), (1, true), (2, false)]
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.tree.selected().is_none());
}

#[test]
fn root_renders_and_accepts_root_actions() {
    let root = fixture("t3137-root-actions");
    let mut app = App::new(root.clone());
    pick(&mut app, "a.rs");
    assert_eq!(shown(&app), "a.rs");
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Left);
    assert!(app.tree.root_selected && app.bar.is_none() && app.view.is_none());
    let text_w = text::str_width(&text::clean(&pathbar::shown(&root))) as u16;
    let path_w = 65.max(text_w + 8);
    let width = path_w + 1 + ui::VERSION.len() as u16;
    for (focus, highlight) in [(Focus::Tree, Modifier::REVERSED), (Focus::Edit, Modifier::BOLD)] {
        app.focus = focus;
        let terminal = draw_at(&mut app, width, 10);
        let buffer = terminal.backend().buffer();
        for x in 0..text_w {
            assert_eq!(buffer[(x, 0)].modifier, highlight, "{focus:?}: path text at column {x}");
        }
        for x in text_w..path_w {
            assert_eq!(buffer[(x, 0)].modifier, Modifier::EMPTY, "{focus:?}: trailing space at column {x}");
        }
        assert!((0..30).all(|x| !buffer[(x, 1)].modifier.intersects(Modifier::REVERSED | Modifier::BOLD)));
    }
    app.focus = Focus::Tree;
    ctrl(&mut app, 'c');
    assert_eq!(app.clip, pathbar::shown(&root));
    assert_eq!(app.msg.as_ref().unwrap().0, "t3137-root-actions path copied");
    press(&mut app, KeyCode::F(4));
    assert_eq!(app.clip, ".");
    press(&mut app, KeyCode::Delete);
    assert!(app.prompt.is_none() && root.is_dir());
    ctrl(&mut app, 'n');
    assert!(matches!(&app.naming, Some((app::Naming::New(path, Some(_)), _)) if path == &root));
    press(&mut app, KeyCode::Esc);
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert!(!app.tree.root_selected && app.tree.root == root.parent().unwrap());
}

#[cfg(feature = "extras")]
#[test]
fn direct_path_edit_and_tree_navigation() {
    let mut app = App::new(fixture("t3137-root-keys"));
    draw_at(&mut app, 80, 4);
    let click = |app: &mut App| {
        mouse(app, MouseEventKind::Down(MouseButton::Left), 3, 0);
        mouse(app, MouseEventKind::Up(MouseButton::Left), 3, 0);
    };
    click(&mut app);
    assert_eq!(app.bar.as_ref().map(|b| (b.cur, b.selection())), Some((3, None)));
    click(&mut app);
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some(pathbar::shown(&app.tree.root).as_str()));
    press(&mut app, KeyCode::Esc);
    assert!(!app.tree.root_selected);
    ctrl(&mut app, 'l');
    assert!(app.bar.is_some());
    press(&mut app, KeyCode::Down);
    for (key, sel) in [(KeyCode::PageDown, 1), (KeyCode::End, 3), (KeyCode::Home, 0)] {
        app.tree.select_root();
        press(&mut app, key);
        assert_eq!((app.tree.root_selected, app.tree.sel), (false, sel));
    }
    app.tree.select_root();
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert!(app.bar.as_ref().is_some_and(|b| b.selected_text() == Some(b.text())));
    press(&mut app, KeyCode::Esc);
    assert!(app.tree.root_selected && app.bar.is_none());
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 3, 2);
    assert!(!app.tree.root_selected);
}

#[test]
fn folder_and_file_scopes_latch_and_restore() {
    let root = fixture("t3137-scope");
    fs::create_dir_all(root.join("scope/nested")).unwrap();
    for name in ["scope/note.txt", "scope/nested/needle.rs", "scope/nested/needed.md", "A/needle-sibling.rs"] {
        fs::write(root.join(name), "text").unwrap();
    }
    let mut app = App::new(root.clone());
    pick(&mut app, "scope");
    let before = app.tree.rows.clone();
    type_text(&mut app, "need");
    assert!(until(&mut app, |a| !a.tree.filter_status().0));
    assert_eq!(app.tree.filter_scope(), Some(root.join("scope").as_path()));
    assert_eq!(names(&app.tree), ["nested", "needed.md", "needle.rs"]);
    assert!(screen_row(&draw_at(&mut app, 70, 8), 7).starts_with("filter (scope): need"));
    assert_eq!(app.tree.selected().unwrap().name, "needed.md");
    press(&mut app, KeyCode::Left);
    assert_eq!(app.tree.selected().unwrap().name, "nested");
    press(&mut app, KeyCode::Right);
    type_text(&mut app, "le");
    assert_eq!(names(&app.tree), ["nested", "needle.rs"]);
    press(&mut app, KeyCode::Backspace);
    assert_eq!(names(&app.tree), ["nested", "needle.rs"]);
    press(&mut app, KeyCode::Backspace);
    assert_eq!(names(&app.tree), ["nested", "needed.md", "needle.rs"]);
    press(&mut app, KeyCode::Left);
    assert_eq!(app.tree.selected().unwrap().name, "nested");
    ctrl(&mut app, 'w');
    assert_eq!(app.tree.rows, before);
    assert_eq!(app.tree.selected().unwrap().name, "scope");

    let file = root.join("scope/nested/needle.rs");
    app.tree.reveal(&file);
    assert!(until(&mut app, |a| a.tree.selected().is_some_and(|r| r.path() == file)));
    let before = app.tree.rows.clone();
    type_text(&mut app, "n");
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.filter_scope(), Some(file.parent().unwrap()));
    assert_eq!(names(&app.tree), ["needed.md", "needle.rs"]);
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.tree.rows, before);
    assert_eq!(app.tree.selected().unwrap().path(), file);
}

#[test]
fn opening_recursive_match_keeps_its_branch_visible() {
    let root = fixture("t3137-enter");
    let hit = root.join("deep/leaf/needle.md");
    fs::create_dir_all(hit.parent().unwrap()).unwrap();
    fs::write(&hit, "needle").unwrap();
    let mut app = App::new(root);
    press(&mut app, KeyCode::Up);
    type_text(&mut app, "needle");
    assert!(until(&mut app, |a| !a.tree.filter_status().0));
    assert_eq!(app.tree.selected().unwrap().path(), hit);
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.focus == Focus::Edit && a.doc.as_ref().is_some_and(|d| d.path == hit)));
    ctrl_key(&mut app, KeyCode::Left);
    assert_eq!(app.tree.selected().unwrap().path(), hit);
    assert_eq!(app.tree.filter, "needle");
    press(&mut app, KeyCode::Esc);
    assert!(app.tree.root_selected);
    assert!(until(&mut app, |a| a.tree.rows.iter().any(|r| r.path() == hit)));
}

#[test]
fn filter_skips_cache_contents_and_git_but_can_search_a_selected_cache() {
    use std::os::unix::fs::symlink;

    let root = fixture("t3137-skip");
    let skipped = ["node_modules", "target", ".venv", "venv", "__pycache__", ".cache"];
    for name in skipped.into_iter().chain([".git", "A/.git"]) {
        fs::create_dir_all(root.join(name)).unwrap();
        fs::write(root.join(name).join("secret.txt"), "secret").unwrap();
    }
    symlink(root.join(".git"), root.join("git-alias")).unwrap();
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::Up);
    type_text(&mut app, "*");
    wait_filter(&mut app.tree);
    assert!(skipped.iter().all(|name| names(&app.tree).contains(name)));
    assert!(app.tree.rows.iter().all(|r| r.name != ".git" && r.name != "secret.txt"));
    for name in ["target", "node_modules", "git-alias"] {
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Down);
        pick(&mut app, name);
        if name == "git-alias" {
            press(&mut app, KeyCode::Right);
            assert!(until(&mut app, |a| names(&a.tree).contains(&"secret.txt")));
        }
        type_text(&mut app, "secret");
        if name == "git-alias" {
            assert!(app.tree.rows.is_empty(), "a warm listing through a link does not expose .git");
        }
        wait_filter(&mut app.tree);
        assert_eq!(app.tree.filter_scope(), Some(root.join(name).as_path()));
        assert_eq!(app.tree.rows.len(), usize::from(name != "git-alias"));
    }
}

#[test]
fn recursive_filter_visits_real_directories_once_through_a_symlink_graph() {
    use std::os::unix::fs::symlink;

    let root = fixture("t3137-links");
    fs::create_dir_all(root.join("real/leaf")).unwrap();
    fs::write(root.join("real/leaf/needle.rs"), "needle").unwrap();
    for (link, target) in [
        ("alias", "real/leaf"),
        ("second", "real/leaf"),
        ("real/self", "."),
        ("real/parent", ".."),
        ("real/leaf/back", ".."),
        ("mutual-one", "mutual-two"),
        ("mutual-two", "mutual-one"),
    ] {
        symlink(target, root.join(link)).unwrap();
    }
    symlink(root.join("real/leaf"), root.join("absolute")).unwrap();
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::Up);
    type_text(&mut app, "needle");
    wait_filter(&mut app.tree);
    assert_eq!(names(&app.tree), ["real", "leaf", "needle.rs"]);
    app.tree.set_filter("real/leaf/*.rs".into());
    assert_eq!(names(&app.tree), ["real", "leaf", "needle.rs"]);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Down);
    pick(&mut app, "absolute");
    type_text(&mut app, "needle");
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.rows[0].path(), root.join("absolute/needle.rs"));
}

#[cfg(feature = "git")]
#[test]
fn held_scan_cancels_and_alt_g_resumes_the_same_scope() {
    let root = fixture("t3137-cancel");
    fs::write(root.join("b/new.rs"), "new").unwrap();
    let mut app = App::new(root.clone());
    let gate = root.join("A/.frn-filter");
    hold(&gate);
    let unhold = Unhold(gate.clone());
    type_text(&mut app, "new");
    wait_at(&gate);
    assert!(app.tree.filter_status().0 && !app.tree.busy());
    assert!(screen_row(&draw_at(&mut app, 80, 8), 1).starts_with("searching..."));
    ctrl(&mut app, 'h');
    assert_eq!(app.tree.selected().unwrap().path(), root.join("A"));
    pick(&mut app, "b");
    type_text(&mut app, "new");
    assert!(until(&mut app, |a| !a.tree.filter_status().0));
    assert_eq!(names(&app.tree), ["new.rs"]);
    drop(unhold);

    app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT));
    assert!(app.tree.picking() && !app.tree.filter_status().0 && !app.tree.root_selected);
    app.tree.set_filter(String::new()); // A late create can clear an active filter while Alt-G is open.
    press(&mut app, KeyCode::Esc);
    assert!(until(&mut app, |a| !a.tree.filter_status().0));
    assert_eq!(app.tree.filter_scope(), Some(root.join("b").as_path()));
    assert_eq!(names(&app.tree), ["new.rs"]);
    type_text(&mut app, "missing");
    assert!(screen_row(&draw_at(&mut app, 80, 8), 1).starts_with("no matches"));
}

#[test]
fn nested_hits_keep_identity_keys_for_rename_create_and_delete() {
    let root = fixture("t3137-c10");
    let nested = root.join("deep/nested");
    let old = nested.join("needle-old.txt");
    let new = nested.join("needle-new.txt");
    fs::create_dir_all(&nested).unwrap();
    fs::write(&old, "original").unwrap();
    let (mut app, trash) = trash_app(&root);
    press(&mut app, KeyCode::Up);
    type_text(&mut app, "needle");
    wait_filter(&mut app.tree);
    let choose = |app: &mut App, path: &Path| {
        app.tree.sel = app.tree.rows.iter().position(|r| r.path() == path).unwrap();
        assert!(app.tree.selected().unwrap().ident().is_some());
    };
    choose(&mut app, &old);
    press(&mut app, KeyCode::F(2));
    app.naming.as_mut().unwrap().1.set("needle-new.txt".into());
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.tree.filter_status().0 && a.tree.rows.iter().any(|r| r.path() == new)));
    assert!(!old.exists() && new.is_file());
    assert!(app.tree.rows.iter().all(|r| r.path() != old));

    choose(&mut app, &new);
    press(&mut app, KeyCode::Delete);
    swap(&new);
    confirm_prompt(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && !a.tree.filter_status().0));
    assert_eq!(fs::read_to_string(&new).unwrap(), "other");

    choose(&mut app, &new);
    press(&mut app, KeyCode::Delete);
    confirm_prompt(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !new.exists() && !a.tree.filter_status().0));
    assert_eq!(fs::read_to_string(trash.join("files/needle-new.txt")).unwrap(), "other");
    assert!(app.tree.rows.iter().all(|r| r.path() != new));

    app.tree.set_filter("nested".into());
    choose(&mut app, &nested);
    ctrl(&mut app, 'n');
    type_text(&mut app, "made.txt");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.tree.filter.is_empty()
        && a.doc.as_ref().is_some_and(|d| d.path == nested.join("made.txt"))));
}

#[test]
fn cached_matches_stay_visible_during_a_partial_scan() {
    let root = fixture("t3137-warm");
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| names(&a.tree).contains(&"inner.md")));
    let gate = root.join("A/.frn-filter");
    hold(&gate);
    let unhold = Unhold(gate.clone());
    press(&mut app, KeyCode::Up);
    type_text(&mut app, "inner");
    assert_eq!(names(&app.tree), ["A", "inner.md"], "cached result is immediate");
    wait_at(&gate);
    assert!(app.poll(&|| false), "the partial root batch arrives before A finishes");
    type_text(&mut app, ".");
    press(&mut app, KeyCode::Backspace);
    assert_eq!(names(&app.tree), ["A", "inner.md"], "the partial batch keeps the cached match");
    assert!(app.tree.filter_status().0);
    fs::write(root.join("inner-late.txt"), "").unwrap();
    assert!(app.tree.refresh_dirs(&[root]));
    drop(unhold);
    wait_filter(&mut app.tree);
    assert_eq!(names(&app.tree), ["A", "inner.md", "inner-late.txt"]);
}

#[test]
fn scope_create_uses_pinned_parent_and_explicit_root_still_wins() {
    let root = fixture("t3137-hard-new");
    let dir = root.join("A");
    let expected = crate::tree::key_of(&app::here(&dir, true).unwrap());
    assert!(expected.is_some());
    let mut app = App::new(root.clone());
    type_text(&mut app, "no-such-match");
    wait_filter(&mut app.tree);
    ctrl(&mut app, 'n');
    assert!(matches!(&app.naming, Some((app::Naming::New(path, key), _)) if path == &dir && key == &expected));
    type_text(&mut app, "scoped.txt");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == dir.join("scoped.txt"))));
    assert!(!root.join("scoped.txt").exists());

    ctrl_key(&mut app, KeyCode::Left);
    type_text(&mut app, "again-no-match");
    swap(&dir);
    ctrl(&mut app, 'n');
    assert!(matches!(&app.naming, Some((app::Naming::New(path, key), _)) if path == &dir && key == &expected));
    type_text(&mut app, "refused.txt");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| matches!(a.msg, Some((_, Tone::Bad)))));
    assert!(!dir.join("refused.txt").exists() && !root.join("refused.txt").exists());

    press(&mut app, KeyCode::Up);
    assert!(app.tree.root_selected);
    ctrl(&mut app, 'n');
    assert!(matches!(&app.naming, Some((app::Naming::New(path, Some(_)), _)) if path == &root));
}

#[test]
fn query_edit_moves_off_root_and_enter_opens_the_hit() {
    let root = fixture("t3137-hard-edit-query");
    let mut app = App::new(root);
    type_text(&mut app, "inner");
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.selected().unwrap().name, "inner.md");
    press(&mut app, KeyCode::Up);
    assert!(app.tree.root_selected);
    type_text(&mut app, ".");
    assert_eq!(app.tree.selected().unwrap().name, "inner.md");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.focus == Focus::Edit && doc_is(a, "inner.md")));
}

#[test]
fn an_arriving_batch_does_not_undo_a_deliberate_root_selection() {
    let root = fixture("t3137-hard-keep-nav");
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| names(&a.tree).contains(&"inner.md")));
    let gate = root.join("A/.frn-filter");
    hold(&gate);
    let unhold = Unhold(gate.clone());
    app.tree.select_root();
    app.tree.set_filter("inner".into());
    assert_eq!(app.tree.selected().unwrap().name, "inner.md");
    wait_at(&gate);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    assert!(app.tree.root_selected);
    drop(unhold);
    wait_filter(&mut app.tree);
    draw_at(&mut app, 80, 4);
    assert!(app.tree.root_selected);
    assert_eq!((app.tree.sel, app.tree.top), (0, 0));
    type_text(&mut app, ".");
    assert_eq!(app.tree.selected().unwrap().name, "inner.md");
}

#[test]
fn warm_cache_finds_late_entries_and_the_rows_of_open_folders() {
    let root = fixture("t3137-hard-warm");
    for n in 0..550 {
        fs::write(root.join(format!("entry-{n:03}.txt")), "").unwrap();
    }
    fs::create_dir_all(root.join("c/d/end")).unwrap();
    let gate = root.join(".frn-filter");
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy() && names(&a.tree).contains(&"c")));
    for dir in ["c", "c/d"] {
        app.tree.open(app.tree.row_index(&root.join(dir)).unwrap());
        assert!(until(&mut app, |a| !a.tree.busy()));
    }
    assert!(names(&app.tree).contains(&"end"));
    hold(&gate);
    let _unhold = Unhold(gate.clone());
    app.tree.select_root();
    app.tree.set_filter("entry-549.txt".into());
    wait_at(&gate);
    assert_eq!(names(&app.tree), ["entry-549.txt"]);
    app.tree.set_filter("c/d".into());
    assert_eq!(names(&app.tree), ["c", "d", "end"]);
    assert_eq!(app.tree.selected().unwrap().path(), root.join("c/d"));
    assert!(app.tree.rows[0].ident().is_some());
    app.tree.set_filter("d".into());
    assert!(app.tree.rows.iter().any(|r| r.path() == root.join("c/d") && r.ident().is_some()));
}

#[test]
fn narrow_status_prioritizes_query_and_clips_on_graphemes() {
    let mut app = App::new(fixture("t3137-hard-columns"));
    for (cols, query) in [(20, "🐈界"), (26, "compatibility_tests"), (20, "abcdefghijk👩‍💻界")] {
        app.tree.set_filter(query.into());
        let terminal = draw_at(&mut app, cols, 8);
        let buffer = terminal.backend().buffer();
        let mut rendered = String::new();
        let mut x = 0;
        while x < app.tree_w() {
            let symbol = buffer[(x, 7)].symbol();
            rendered.push_str(symbol);
            x += text::cell_width(symbol).max(1);
        }
        let shown = rendered.trim().strip_prefix("filter: ").unwrap_or_else(|| rendered.trim());
        assert!(!shown.is_empty() && query.ends_with(shown), "{cols}: {shown:?}");
        if query == "🐈界" {
            assert_eq!(shown, query);
        }
        if cols == 26 {
            assert!(shown.ends_with("tests") && shown.len() > 8, "{shown:?}");
        }
    }
}

#[cfg(feature = "extras")]
#[test]
fn a_closed_result_opens_by_enter_right_and_mouse() {
    let root = fixture("t3137-hard-open-folder");
    fs::create_dir(root.join("docs")).unwrap();
    fs::write(root.join("docs/guide.md"), "guide").unwrap();
    fs::create_dir_all(root.join("parent/terminal")).unwrap();
    fs::write(root.join("parent/terminal/file"), "nested").unwrap();
    for action in [Some(KeyCode::Enter), Some(KeyCode::Right), None] {
        let mut app = App::new(root.clone());
        app.tree.select_root();
        app.tree.set_filter("docs".into());
        wait_filter(&mut app.tree);
        draw_at(&mut app, 80, 9);
        assert!(app.tree.selected().is_some_and(|r| r.name == "docs" && !r.open));
        if let Some(key) = action {
            press(&mut app, key);
        } else {
            // A click opens a folder on the release, so a drag from it moves the folder instead.
            mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, 1);
            mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 2, 1);
        }
        assert!(until(&mut app, |a| a.tree.filter.is_empty() && names(&a.tree).contains(&"guide.md")));
        assert!(app.tree.selected().is_some_and(|r| r.name == "docs" && r.open));
    }

    let mut app = App::new(root.clone());
    app.tree.select_root();
    app.tree.set_filter("parent".into());
    wait_filter(&mut app.tree);
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| names(&a.tree).contains(&"terminal")));
    assert!(app.tree.selected().is_some_and(|r| r.name == "parent" && r.open));
    assert!(!names(&app.tree).contains(&"file"), "the only child folder stays closed on its own row");
}

#[cfg(feature = "git")]
#[test]
fn alt_g_restores_a_filtered_pick_from_a_late_batch() {
    let root = fixture("t3137-hard-resume");
    let file = root.join("A/nested/z-last.rs");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "last").unwrap();
    let gate = file.parent().unwrap().join(".frn-filter");
    let mut app = App::new(root.clone());
    app.tree.select_root();
    app.tree.set_filter(".rs".into());
    wait_filter(&mut app.tree);
    pick(&mut app, "z-last.rs");
    let alt_g = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT);
    app.key(alt_g);
    assert!(app.tree.picking() && app.tree.rows.is_empty());
    hold(&gate);
    let unhold = Unhold(gate.clone());
    app.key(alt_g);
    wait_at(&gate);
    app.poll(&|| false);
    assert!(app.tree.filter_status().0 && app.tree.selected().is_some_and(|r| r.path() != file));
    drop(unhold);
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.selected().unwrap().path(), file);

    app.key(alt_g);
    fs::remove_file(&file).unwrap();
    app.key(alt_g);
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.selected().unwrap().name, "a.rs");
}

#[test]
fn right_repeats_do_not_switch_root_modes() {
    let mut app = App::new(fixture("t3137-hard-repeat"));
    press(&mut app, KeyCode::Up);
    let mut repeat = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
    repeat.kind = crate::event::KeyEventKind::Repeat;
    app.key(repeat);
    assert!(app.bar.is_none());
    press(&mut app, KeyCode::Right);
    for _ in 0..3 {
        app.key(repeat);
        assert!(app.bar.as_ref().is_some_and(|b| b.selection().is_none()), "repeat Right never selects all");
    }
    press(&mut app, KeyCode::Right);
    assert!(app.bar.as_ref().is_some_and(|b| b.selected_text() == Some(b.text())), "fresh Right selects all");
    press(&mut app, KeyCode::Esc);
    assert!(app.bar.is_none() && app.tree.root_selected);
    app.key(repeat);
    assert!(app.bar.is_none() && app.tree.root_selected);
}

#[test]
fn only_latest_filter_restarts_after_a_busy_scope_releases() {
    let root = fixture("t3137-hard-retry");
    let gate = root.join(".frn-filter");
    let mut app = App::new(root);
    hold(&gate);
    let unhold = Unhold(gate.clone());
    app.tree.select_root();
    app.tree.set_filter("a.rs".into());
    wait_at(&gate);
    for query in ["no-match", "a.rs", "z.toml"] {
        app.tree.set_filter(String::new());
        app.tree.set_filter(query.into());
        assert!(app.tree.scan_wait(Instant::now()).is_some(), "the latest scan waits for admission");
    }
    drop(unhold);
    wait_filter(&mut app.tree);
    assert_eq!(names(&app.tree), ["z.toml"]);
    assert_eq!(app.tree.selected().unwrap().name, "z.toml");
}

#[test]
fn unreadable_scope_and_descendant_have_distinct_status() {
    let root = fixture("t3137-hard-read");
    let dir = root.join("A");
    let gate = dir.join(".frn-enumerate");
    refuse(&gate, true);
    let mut app = App::new(root);
    type_text(&mut app, "missing");
    wait_filter(&mut app.tree);
    assert!(screen_row(&draw_at(&mut app, 80, 9), 1).starts_with("cannot read this folder"));
    press(&mut app, KeyCode::Esc);
    app.tree.select_root();
    type_text(&mut app, "missing");
    wait_filter(&mut app.tree);
    assert!(screen_row(&draw_at(&mut app, 80, 9), 1).starts_with("incomplete search"));
    type_text(&mut app, "-no");
    assert_eq!(app.tree.filter_end(), crate::tree::ScanEnd::Partial);
    refuse(&gate, false);
}

#[test]
fn unresolved_git_alias_is_matchable_but_its_contents_are_hidden() {
    let root = fixture("t3137-hard-resolve");
    let alias = root.join("alias");
    fs::write(root.join(".git/secret.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(root.join(".git"), &alias).unwrap();
    let gate = alias.join(".frn-resolve");
    refuse(&gate, true);
    let mut app = App::new(root);
    pick(&mut app, "alias");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| names(&a.tree).contains(&"secret.txt")));
    type_text(&mut app, "secret");
    assert!(app.tree.rows.is_empty(), "unclassified warm listing is excluded");
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.filter_end(), crate::tree::ScanEnd::Unreadable);
    assert!(app.tree.rows.is_empty());

    press(&mut app, KeyCode::Esc);
    app.tree.select_root();
    app.tree.set_filter("*".into());
    wait_filter(&mut app.tree);
    assert!(names(&app.tree).contains(&"alias") && !names(&app.tree).contains(&"secret.txt"));
    assert_eq!(app.tree.filter_end(), crate::tree::ScanEnd::Partial);
    refuse(&gate, false);
}

#[test]
fn a_twenty_level_external_diamond_expands_each_real_directory_once() {
    use std::os::unix::fs::symlink;

    // 18 levels (2^18 = 262,144 paths collapsed linearly) leaves safe symlink headroom on btrfs.
    const LEVELS: usize = 18;
    let root = fixture("t3137-hard-diamond");
    let scope = root.join("scope");
    let outside = root.join("outside");
    fs::create_dir(&scope).unwrap();
    fs::create_dir_all(outside.join(format!("join-{LEVELS}"))).unwrap();
    fs::write(outside.join(format!("join-{LEVELS}/unique.txt")), "outside").unwrap();
    for i in 0..LEVELS {
        for side in ["left", "right"] {
            let fork = outside.join(format!("join-{i}")).join(side);
            fs::create_dir_all(&fork).unwrap();
            symlink(format!("../../join-{}", i + 1), fork.join("next")).unwrap();
        }
    }
    symlink("../outside/join-0", scope.join("portal")).unwrap();
    let mut tree = Tree::new(scope.clone());
    tree.select_root();
    tree.set_filter("*".into());
    wait_filter(&mut tree);
    assert_eq!(tree.filter_end(), crate::tree::ScanEnd::Complete);
    assert_eq!(tree.rows.len(), 1 + LEVELS * 4 + 1, "one portal, four rows per diamond, one terminal file");
    let hits: Vec<_> = tree.rows.iter().filter(|r| r.name == "unique.txt").collect();
    assert_eq!(hits.len(), 1);
    assert_eq!(tree.rows.shape(tree.row_index(&hits[0].path()).unwrap()).0, 1 + LEVELS * 2);
    assert!(hits[0].path().starts_with(scope.join("portal")));
    assert_eq!(fs::read_to_string(hits[0].path()).unwrap(), "outside");
}

#[test]
fn non_utf8_hits_keep_distinct_paths_and_open_exactly() {
    use std::os::unix::ffi::OsStringExt;

    let root = fixture("t3137-hard-utf8");
    let a = root.join(std::ffi::OsString::from_vec(b"bad-\xfe.rs".to_vec()));
    let b = root.join(std::ffi::OsString::from_vec(b"bad-\xff.rs".to_vec()));
    fs::write(&a, "first").unwrap();
    fs::write(&b, "second").unwrap();
    let mut app = App::new(root);
    app.tree.select_root();
    app.tree.set_filter("bad-�.rs".into());
    assert_eq!(app.tree.rows.iter().map(|r| r.path()).collect::<Vec<_>>(), [a.clone(), b.clone()]);
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.rows.iter().map(|r| r.path()).collect::<Vec<_>>(), [a, b.clone()]);
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == b)));
    assert_eq!(lines(&app), ["second"]);
}

#[test]
fn warm_internal_alias_has_the_same_results_as_the_scan() {
    let root = fixture("t3137-hard2-internal");
    let real = root.join("real");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("needle.txt"), "needle").unwrap();
    std::os::unix::fs::symlink("real", root.join("alias")).unwrap();
    let mut app = App::new(root.clone());
    for folder in ["alias", "real"] {
        pick(&mut app, folder);
        press(&mut app, KeyCode::Right);
        assert!(until(&mut app, |a| a.tree.row_index(&root.join(folder).join("needle.txt")).is_some()));
    }

    let gate = root.join(".frn-filter");
    hold(&gate);
    let unhold = Unhold(gate.clone());
    app.tree.select_root();
    app.tree.set_filter("alias/needle".into());
    wait_at(&gate);
    assert!(app.tree.rows.is_empty(), "the warm internal alias is excluded");
    app.tree.set_filter("real/needle".into());
    assert_eq!(app.tree.selected().unwrap().path(), real.join("needle.txt"));
    drop(unhold);
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.selected().unwrap().path(), real.join("needle.txt"));

    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Down);
    pick(&mut app, "alias");
    app.tree.set_filter("needle".into());
    assert_eq!(app.tree.selected().unwrap().path(), root.join("alias/needle.txt"));
    wait_filter(&mut app.tree);
    assert_eq!(app.tree.selected().unwrap().path(), root.join("alias/needle.txt"));
}

#[test]
fn warm_external_aliases_visit_the_same_identity_once() {
    let root = fixture("t3137-hard2-external");
    let target = root.with_file_name("outside");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("needle.txt"), "").unwrap();
    let mut app = {
        for alias in ["left", "right"] {
            std::os::unix::fs::symlink(&target, root.join(alias)).unwrap();
        }
        App::new(root.clone())
    };
    for alias in ["left", "right"] {
        pick(&mut app, alias);
        press(&mut app, KeyCode::Right);
        assert!(until(&mut app, |a| a.tree.row_index(&root.join(alias).join("needle.txt")).is_some()));
    }
    let gate = root.join(".frn-filter");
    hold(&gate);
    let unhold = Unhold(gate.clone());
    app.tree.select_root();
    app.tree.set_filter("needle".into());
    wait_at(&gate);
    assert!(app.tree.rows.is_empty(), "the scanner must confirm the alias spelling");
    drop(unhold);
    wait_filter(&mut app.tree);
    assert_eq!(names(&app.tree).iter().filter(|&&n| n == "needle.txt").count(), 1);
}

#[cfg(feature = "git")]
#[test]
fn path_bar_down_wins_over_a_delayed_alt_g_selection() {
    let root = fixture("t3137-hard2-cursor");
    let late = root.join("A/z-late.rs");
    fs::write(&late, "late").unwrap();
    let mut app = App::new(root);
    app.tree.select_root();
    app.tree.set_filter(".rs".into());
    wait_filter(&mut app.tree);
    pick(&mut app, "z-late.rs");

    let alt_g = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT);
    app.key(alt_g);
    let gate = late.with_file_name(".frn-filter");
    hold(&gate);
    let unhold = Unhold(gate.clone());
    app.key(alt_g);
    wait_at(&gate);
    app.poll(&|| false);
    assert_eq!(app.tree.selected().unwrap().name, "a.rs");
    ctrl(&mut app, 'l');
    press(&mut app, KeyCode::Down);
    assert_eq!(app.tree.selected().unwrap().name, "a.rs");
    drop(unhold);
    wait_filter(&mut app.tree);
    assert!(app.tree.row_index(&late).is_some());
    assert_eq!(app.tree.selected().unwrap().name, "a.rs");
}

#[test]
fn reopened_handles_recheck_physical_resolution_before_reading() {
    use std::os::unix::fs::symlink;

    for move_into_git in [true, false] {
        let root = fixture("t3137-hard2-recheck");
        let target = root.with_file_name("outside");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("secret"), "secret").unwrap();
        let alias = root.join("portal");
        symlink(&target, &alias).unwrap();
        let mut app = App::new(root.clone());
        let gate = alias.join(".frn-filter");
        hold(&gate);
        let unhold = Unhold(gate.clone());
        app.tree.select_root();
        app.tree.set_filter("*".into());
        wait_at(&gate);

        let resolution = alias.join(".frn-resolve");
        if move_into_git {
            fs::rename(&target, root.join(".git/renamed")).unwrap();
        } else {
            refuse(&resolution, true);
        }
        drop(unhold);
        wait_filter(&mut app.tree);
        refuse(&resolution, false);
        assert!(names(&app.tree).contains(&"portal") && !names(&app.tree).contains(&"secret"));
        let expected = if move_into_git { crate::tree::ScanEnd::Complete } else { crate::tree::ScanEnd::Partial };
        assert_eq!(app.tree.filter_end(), expected);
    }
}

#[test]
fn late_create_keeps_a_newer_root_or_filter_session() {
    for switch_root in [true, false] {
        let root = fixture("t3137-hard2-origin");
        let next = if switch_root { fixture("t3137-hard2-destination") } else { root.clone() };
        let created = root.join("A/created.txt");
        let gate = root.join("A/.frn-move");
        let mut app = App::new(root);
        type_text(&mut app, "absent");
        ctrl(&mut app, 'n');
        type_text(&mut app, "created.txt");
        hold(&gate);
        let unhold = Unhold(gate.clone());
        press(&mut app, KeyCode::Enter);
        wait_at(&gate);
        if switch_root {
            bar_type(&mut app, next.to_str().unwrap());
            press(&mut app, KeyCode::Enter);
            assert!(until(&mut app, |a| a.tree.root == next));
        } else {
            press(&mut app, KeyCode::Esc);
        }
        app.tree.select_root();
        app.tree.set_filter("z.toml".into());
        wait_filter(&mut app.tree);
        let selected = next.join("z.toml");
        assert_eq!(app.tree.selected().unwrap().path(), selected);

        drop(unhold);
        assert!(until(&mut app, |a| created.is_file() && !a.busy()));
        assert_eq!(app.tree.root, next);
        assert_eq!(app.tree.filter, "z.toml");
        assert_eq!(app.tree.selected().unwrap().path(), selected);
        assert!(app.doc.is_none());
    }
}

#[test]
fn dangling_relative_and_absolute_links_do_not_mark_the_scan_partial() {
    use std::os::unix::fs::symlink;

    let root = fixture("t3137-hard2-enoent");
    symlink("no-target", root.join("dangling-relative")).unwrap();
    symlink(root.join("no-target"), root.join("dangling-absolute")).unwrap();
    symlink("a.rs/child", root.join("dangling-not-dir")).unwrap();
    let mut app = App::new(root);
    app.tree.select_root();
    app.tree.set_filter("dangling".into());
    wait_filter(&mut app.tree);
    assert_eq!(names(&app.tree), ["dangling-absolute", "dangling-not-dir", "dangling-relative"]);
    assert_eq!(app.tree.filter_end(), crate::tree::ScanEnd::Complete);
    app.tree.set_filter("absent".into());
    assert!(screen_row(&draw_at(&mut app, 80, 8), 1).starts_with("no matches"));
}

#[test]
fn only_the_bfs_owner_of_a_warmed_external_alias_has_searchable_children() {
    let root = fixture("t3137-hard3-alias");
    let target = root.with_file_name("outside");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("needle.txt"), "").unwrap();
    std::os::unix::fs::symlink(&target, root.join("winner")).unwrap();
    std::os::unix::fs::symlink(&target, root.join("A/loser")).unwrap();
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| names(&a.tree).contains(&"loser")));
    pick(&mut app, "loser");
    press(&mut app, KeyCode::Right);
    let wrong = root.join("A/loser/needle.txt");
    assert!(until(&mut app, |a| a.tree.row_index(&wrong).is_some()));

    let gate = root.join(".frn-filter");
    hold(&gate);
    let unhold = Unhold(gate.clone());
    app.tree.select_root();
    app.tree.set_filter("A/loser/needle.txt".into());
    wait_at(&gate);
    assert!(app.tree.rows.is_empty(), "the only warmed alias still has no confirmed children");
    drop(unhold);
    wait_filter(&mut app.tree);
    assert!(app.tree.rows.is_empty());
    app.tree.set_filter("needle.txt".into());
    let paths: Vec<_> = app.tree.rows.iter().filter(|r| !r.dir).map(|r| r.path()).collect();
    assert_eq!(paths, [root.join("winner/needle.txt")]);
}

#[test]
fn late_create_reports_the_origin_even_after_navigation() {
    for unconfirmed in [false, true] {
        let root = fixture("t3137-hard3-error-origin");
        let next = fixture("t3137-hard3-error-destination");
        let file = root.join("A/late.md");
        let gate = root.join("A/.frn-move");
        let mut app = App::new(root.clone());
        ctrl(&mut app, 'n');
        type_text(&mut app, "late.md");
        hold(&gate);
        let unhold = Unhold(gate.clone());
        press(&mut app, KeyCode::Enter);
        wait_at(&gate);

        bar_type(&mut app, next.to_str().unwrap());
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| a.tree.root == next));
        app.tree.select_root();
        app.tree.set_filter("z.toml".into());
        wait_filter(&mut app.tree);
        if unconfirmed {
            fs::rename(root.join("A"), root.join("moved-away")).unwrap();
            fs::create_dir(root.join("A")).unwrap();
        } else {
            fs::write(&file, "existing").unwrap();
        }

        drop(unhold);
        assert!(until(&mut app, |a| !a.busy() && matches!(a.msg, Some((_, Tone::Bad)))));
        let msg = &app.msg.as_ref().unwrap().0;
        assert!(msg.contains(file.to_str().unwrap()), "{msg}");
        assert!(msg.contains(if unconfirmed { "could not verify" } else { "File exists" }), "{msg}");
        assert_eq!(app.tree.filter, "z.toml");
        assert_eq!(app.tree.selected().unwrap().path(), next.join("z.toml"));
        assert!(app.naming.is_none() && app.doc.is_none() && app.focus == Focus::Tree);
    }
}

#[test]
fn late_create_refreshes_an_overlapping_search_without_taking_its_selection() {
    for disappears in [false, true] {
        for folder in [false, true] {
            held_create_selection(disappears, folder);
        }
    }
}

fn held_create_selection(disappears: bool, folder: bool) {
    let root = fixture("t3137-hard3-overlap");
    let deep = root.join("A/deep");
    fs::create_dir(&deep).unwrap();
    fs::write(root.join("A/other.txt"), "").unwrap();
    let selected = deep.join("inner.md");
    fs::rename(root.join("A/inner.md"), &selected).unwrap();
    let gate = root.join("A/.frn-move");
    let mut app = App::new(root.clone());
    type_text(&mut app, "missing");
    ctrl(&mut app, 'n');
    type_text(&mut app, "added.md");
    hold(&gate);
    let unhold = Unhold(gate.clone());
    press(&mut app, KeyCode::Enter);
    wait_at(&gate);

    press(&mut app, KeyCode::Esc);
    app.tree.select_root();
    app.tree.set_filter(".md".into());
    assert!(until(&mut app, |a| !a.tree.scanning() && a.view.as_ref().is_some_and(|v| v.path == selected)));
    assert_eq!(app.tree.selected().unwrap().path(), selected);
    let keep = if folder {
        press(&mut app, KeyCode::Left);
        &deep
    } else {
        &selected
    };
    assert_eq!(&app.tree.selected().unwrap().path(), keep);

    let scan_gate = deep.join(".frn-filter");
    hold(&scan_gate);
    let unhold_scan = Unhold(scan_gate.clone());
    drop(unhold);
    let created = root.join("A/added.md");
    assert!(until(&mut app, |a| a.tree.row_index(&created).is_some()));
    wait_at(&scan_gate);
    assert_eq!(&app.tree.selected().unwrap().path(), keep);
    assert_eq!(app.view.as_ref().unwrap().path, selected);
    for dir in [&root.join("A"), &deep] {
        assert!(app.tree.rows.shape(app.tree.row_index(dir).unwrap()).1);
    }
    if disappears {
        fs::remove_file(&selected).unwrap();
    }
    drop(unhold_scan);
    assert!(until(&mut app, |a| !a.tree.scanning()));
    assert_eq!(app.tree.filter, ".md");
    assert_eq!(&app.tree.selected().unwrap().path(), if disappears { &created } else { keep });
    assert!(app.naming.is_none() && app.doc.is_none() && app.focus == Focus::Tree);
}

#[test]
fn late_alias_create_refreshes_the_alias_scope() {
    for cross_root in [false, true] {
        held_alias_create(cross_root);
    }
}

#[test]
fn late_create_keeps_the_selection_made_before_its_first_batch() {
    let root = fixture("t3137-hard6-first-batch");
    let second_dir = root.join("b/nested");
    fs::create_dir(&second_dir).unwrap();
    let second = second_dir.join("second.md");
    fs::write(&second, "second").unwrap();
    let create_gate = root.join("A/.frn-move");
    let mut app = App::new(root.clone());
    ctrl(&mut app, 'n');
    type_text(&mut app, "added.md");
    hold(&create_gate);
    let create = Unhold(create_gate.clone());
    press(&mut app, KeyCode::Enter);
    wait_at(&create_gate);
    app.tree.select_root();
    type_text(&mut app, ".m");
    let first = root.join("A/inner.md");
    assert!(until(&mut app, |a| !a.tree.scanning() && a.view.as_ref().is_some_and(|v| v.path == first)));

    let start_gate = root.join(".frn-filter");
    let second_gate = second_dir.join(".frn-filter");
    hold(&start_gate);
    let start = Unhold(start_gate.clone());
    hold(&second_gate);
    let finish = Unhold(second_gate.clone());
    drop(create);
    assert!(until(&mut app, |a| a.tree.scanning() && !a.busy()));
    wait_at(&start_gate);
    press(&mut app, KeyCode::End);
    assert!(until(&mut app, |a| a.view.as_ref().is_some_and(|v| v.path == second)));
    type_text(&mut app, "d");
    assert_eq!(app.tree.filter, ".md");
    assert_eq!(app.tree.selected().unwrap().path(), second);
    assert_eq!(app.view.as_ref().unwrap().path, second);
    drop(start);
    assert!(until(&mut app, |a| a.tree.row_index(&root.join("A/added.md")).is_some()));
    wait_at(&second_gate);
    assert_eq!(app.tree.selected().unwrap().path(), second);
    assert_eq!(app.view.as_ref().unwrap().path, second);
    drop(finish);
    assert!(until(&mut app, |a| !a.tree.scanning()));
    assert_eq!(app.tree.selected().unwrap().path(), second);
    assert_eq!(app.view.as_ref().unwrap().path, second);
}

#[test]
fn automatic_refresh_keeps_the_selected_file_and_preview() {
    let root = fixture("t3137-hard7-auto-refresh");
    let nested = root.join("b/nested");
    fs::create_dir(&nested).unwrap();
    let selected = nested.join("second.md");
    fs::write(&selected, "second").unwrap();
    let mut app = App::new(root.clone());
    app.tree.select_root();
    type_text(&mut app, ".md");
    assert!(until(&mut app, |a| !a.tree.scanning()));
    press(&mut app, KeyCode::End);
    assert!(until(&mut app, |a| a.view.as_ref().is_some_and(|v| v.path == selected)));

    let start = root.join(".frn-filter");
    let finish = nested.join(".frn-filter");
    hold(&start);
    let start_gate = Unhold(start.clone());
    hold(&finish);
    let finish_gate = Unhold(finish.clone());
    let new = root.join("added.md");
    fs::write(&new, "new").unwrap();
    assert!(app.tree.refresh_dirs(std::slice::from_ref(&root)));
    assert!(until(&mut app, |a| a.tree.scanning()));
    wait_at(&start);
    assert_eq!(app.tree.selected().unwrap().path(), selected);
    drop(start_gate);
    assert!(until(&mut app, |a| a.tree.row_index(&new).is_some()));
    wait_at(&finish);
    assert_eq!(app.tree.selected().unwrap().path(), selected);
    assert_eq!(app.view.as_ref().unwrap().path, selected);
    drop(finish_gate);
    assert!(until(&mut app, |a| !a.tree.scanning()));
    assert_eq!(app.tree.selected().unwrap().path(), selected);
    assert_eq!(app.view.as_ref().unwrap().path, selected);
}

#[test]
fn failed_physical_check_revalidates_the_submitted_create() {
    let root = fixture("t3137-hard6-recheck-create");
    let gate = root.join("A/.frn-verify-create");
    let path = root.join("A/new");
    let mut app = App::new(root.clone());
    type_text(&mut app, "missing");
    ctrl(&mut app, 'n');
    type_text(&mut app, "new/");
    hold(&gate);
    let unhold = Unhold(gate.clone());
    press(&mut app, KeyCode::Enter);
    wait_at(&gate);
    fs::rename(&path, root.join("A/original")).unwrap();
    fs::create_dir(&path).unwrap();
    drop(unhold);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.msg.as_ref().is_some_and(|(msg, _)| msg.contains("could not verify") && msg.contains("A/new")));
    assert_eq!(app.tree.filter, "missing");
    assert!(app.naming.is_none() && app.doc.is_none());
}

fn held_alias_create(cross_root: bool) {
    let root = fixture("t3137-hard4-alias");
    let (alias, target) = (root.join("alias"), root.join("A"));
    std::os::unix::fs::symlink(&target, &alias).unwrap();
    let gate = alias.join(".frn-move");
    let mut app = App::new(root.clone());
    pick(&mut app, "alias");
    ctrl(&mut app, 'n');
    type_text(&mut app, "deep/new.md");
    hold(&gate);
    let unhold = Unhold(gate.clone());
    press(&mut app, KeyCode::Enter);
    wait_at(&gate);
    let scope = if cross_root {
        bar_type(&mut app, target.to_str().unwrap());
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| a.tree.root == target));
        app.tree.select_root();
        &target
    } else {
        &alias
    };
    app.tree.set_filter(".md".into());
    assert_eq!(app.tree.filter_scope(), Some(scope.as_path()));
    wait_filter(&mut app.tree);

    drop(unhold);
    let made = scope.join("deep/new.md");
    assert!(until(&mut app, |a| !a.tree.scanning() && a.tree.row_index(&made).is_some()));
    assert!(target.join("deep/new.md").is_file());
    assert_eq!(app.tree.selected().unwrap().path(), scope.join("inner.md"));
    assert!(app.naming.is_none() && app.doc.is_none() && app.focus == Focus::Tree);
}

#[test]
fn query_edit_detaches_a_pending_create() {
    for exists in [false, true] {
        let root = fixture("t3137-hard4-query-edit");
        let gate = root.join("A/.frn-move");
        let made = root.join("A/new.md");
        let mut app = App::new(root);
        type_text(&mut app, "missing");
        ctrl(&mut app, 'n');
        type_text(&mut app, "new.md");
        hold(&gate);
        let unhold = Unhold(gate.clone());
        press(&mut app, KeyCode::Enter);
        wait_at(&gate);
        app.tree.set_filter(".md".into());
        wait_filter(&mut app.tree);
        assert_eq!(app.tree.selected().unwrap().name, "inner.md");
        if exists {
            fs::write(&made, "existing").unwrap();
        }

        drop(unhold);
        assert!(until(&mut app, |a| made.is_file() && !a.busy() && !a.tree.scanning()));
        assert_eq!(app.tree.filter, ".md");
        assert_eq!(app.tree.selected().unwrap().name, "inner.md");
        assert!(app.naming.is_none() && app.doc.is_none() && app.focus == Focus::Tree);
        assert_eq!(app.msg.as_ref().is_some_and(|(text, _)| text.contains("File exists")), exists);
    }
}

#[test]
fn greek_final_sigma_matches_all_five_names_for_all_three_queries() {
    let expected = ["ΟΔΟΣ", "ΟΔΟΣ 2.txt", "ΟΔΟΣ.txt", "ΟΔΟΣ_1.txt", "οδος.md"];
    for query in ["οδος", "ΟΔΟΣ", "οδοσ"] {
        for name in expected {
            assert!(
                crate::tree::matches_filter(name, query),
                "matches_filter({name:?}, {query:?}) must match across final sigma"
            );
        }
    }
    let root = fixture("t1-greek-sigma");
    for name in expected {
        fs::write(root.join(name), "x").unwrap();
    }
    let mut tree = Tree::new(root);
    tree.select_root();
    for query in ["οδος", "ΟΔΟΣ", "οδοσ"] {
        tree.set_filter(query.into());
        wait_filter(&mut tree);
        let mut got: Vec<&str> = tree.rows.iter().map(|r| r.name.as_str()).collect();
        got.sort_unstable();
        assert_eq!(got, expected, "Tree filter query {query:?} must match all 5 Greek sigma names");
    }
}
