use super::*;

const NO_PASTE: &str = "cannot paste: the document would have more than 1048576 lines";

fn is_text(app: &App) -> bool {
    matches!(app.view.as_ref().map(|v| &v.content), Some(Content::Text { .. }))
}

#[test]
fn line_counts_match_the_buffer_and_the_paste() {
    for s in ["", "\n", "a", "a\n", "a\r\n", "\r", "a\rb", "\n\n", "a\r\r\n", "\r\n\n", "\r\r"] {
        assert_eq!(crate::buffer::lines_of(s), Buffer::new(s).lines.len(), "lines_of {s:?}");
        let mut b = Buffer::new("");
        b.insert(&s.replace("\r\n", "\n").replace('\r', "\n"), Kind::Other);
        assert_eq!(crate::buffer::breaks(s) + 1, b.lines.len(), "breaks {s:?}");
    }
}

#[test]
fn an_open_above_the_line_limit_is_refused_and_keeps_the_preview() {
    let root = fixture("c11-open");
    fs::write(root.join("over.txt"), "\n".repeat(L + 1)).unwrap();
    fs::write(root.join("tail.txt"), "\n".repeat(L) + "x").unwrap();
    fs::write(root.join("at.txt"), "\n".repeat(L)).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    app.focus = Focus::Tree;
    for name in ["over.txt", "tail.txt"] {
        pick(&mut app, name);
        assert!(until(&mut app, |a| shown(a) == name && is_text(a)), "the preview of {name} shows");
        app.msg = None;
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| a.msg.is_some()), "the open of {name} ends");
        assert_eq!(app.msg, Some((format!("cannot edit {name}: too many lines, limit 1048576"), Tone::Bad)));
        assert!(doc_is(&app, "a.rs") && app.focus == Focus::Tree, "the document and the focus stay");
        assert!(shown(&app) == name && is_text(&app), "the preview of {name} stays");
    }
    pick(&mut app, "at.txt");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| doc_is(a, "at.txt")), "at.txt opens: {:?}", app.msg);
    assert_eq!(lines(&app).len(), L);
}

#[test]
fn a_reload_above_the_line_limit_keeps_the_buffer_and_warns_once() {
    let root = fixture("c11-reload");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    // A tick waits 1 s for the check, so each tick here then waits until the check has ended.
    let tick = |app: &mut App| {
        app.tick();
        assert!(until(app, |a| !a.busy()), "the check of a.rs ends");
    };
    fs::write(root.join("a.rs"), "\n".repeat(L + 1)).unwrap();
    tick(&mut app);
    assert_eq!(app.msg, Some(("cannot reload a.rs: too many lines, limit 1048576".into(), Tone::Bad)));
    assert_eq!(lines(&app), ["fn main() {}"]);
    assert!(app.doc.as_ref().unwrap().changed, "the status row says changed on disk");
    app.msg = None;
    tick(&mut app);
    assert!(app.msg.is_none(), "the message shows once: {:?}", app.msg);
    fs::write(root.join("a.rs"), "\n".repeat(L)).unwrap();
    tick(&mut app);
    let doc = app.doc.as_ref().unwrap();
    assert_eq!((doc.buf.lines.len(), doc.changed), (L, false), "a write that fits reloads");
}

#[test]
fn a_paste_above_the_line_limit_changes_nothing() {
    let root = fixture("c11-paste");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    press(&mut app, KeyCode::End);
    let end = Pos::new(0, 12);
    assert_eq!(app.doc.as_ref().unwrap().buf.cur, end);
    for text in ["\n".repeat(L), "\r".repeat(L)] {
        app.msg = None;
        app.paste(&text);
        assert_eq!(app.msg, Some((NO_PASTE.into(), Tone::Bad)));
        let buf = &app.doc.as_ref().unwrap().buf;
        assert_eq!((lines(&app), buf.cur, buf.dirty()), (vec!["fn main() {}"], end, false), "{:?}", &text[..1]);
    }
    app.paste(&"\r\n".repeat(L - 1));
    assert_eq!((lines(&app).len(), lines(&app)[0]), (L, "fn main() {}"), "a paste to the limit fits");
    app.msg = None;
    ctrl(&mut app, 'a');
    app.paste(&"\n".repeat(L - 1));
    let buf = &app.doc.as_ref().unwrap().buf;
    let got = (buf.lines.len(), buf.lines[0].as_str(), buf.selection(), buf.cur);
    assert_eq!(got, (L, "", None, Pos::new(L - 1, 0)), "a paste over the whole selection fits");
    assert!(app.msg.is_none(), "{:?}", app.msg);
    app.paste("\n");
    assert_eq!(app.msg, Some((NO_PASTE.into(), Tone::Bad)));
    assert_eq!(lines(&app).len(), L);
}

#[test]
fn ctrl_v_above_the_line_limit_changes_nothing() {
    use crate::clip::{Clip, TEST};
    let root = fixture("c11-ctrlv");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    TEST.with(|t| *t.borrow_mut() = Clip::Text("\n".repeat(L)));
    ctrl(&mut app, 'v');
    assert_eq!(lines(&app), ["fn main() {}"]);
    assert_eq!(app.msg, Some((NO_PASTE.into(), Tone::Bad)));
}

#[test]
fn a_file_typed_past_the_line_limit_saves_and_then_is_refused_at_open() {
    let root = fixture("c11-typed");
    let at = root.join("at.txt");
    fs::write(&at, "\n".repeat(L)).unwrap();
    let mut app = App::new(root.clone());
    pick(&mut app, "at.txt");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| doc_is(a, "at.txt")), "at.txt opens: {:?}", app.msg);
    let saved = |a: &App| matches!(&a.msg, Some((m, _)) if m == "at.txt saved");
    for n in [L + 1, L + 2] {
        app.msg = None;
        press(&mut app, KeyCode::Enter);
        ctrl(&mut app, 's');
        assert!(until(&mut app, saved), "the save of {n} lines ends: {:?}", app.msg);
        assert!(app.prompt.is_none(), "no overwrite prompt");
        assert_eq!(fs::read(&at).unwrap(), vec![b'\n'; n], "{n} newline bytes on the disk");
    }
    app.focus = Focus::Tree;
    open_file(&mut app, "a.rs");
    app.focus = Focus::Tree;
    pick(&mut app, "at.txt");
    app.msg = None;
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.msg.is_some()), "the reopen ends");
    assert_eq!(app.msg, Some(("cannot edit at.txt: too many lines, limit 1048576".into(), Tone::Bad)));
    assert!(doc_is(&app, "a.rs"), "the document stays a.rs");
}

/// C10: Enter with the action held at `gate`, `change` while it waits there, then the end of the action.
fn enter_held(app: &mut App, gate: &std::path::Path, change: impl FnOnce(&mut App)) {
    hold(gate);
    let unhold = Unhold(gate.to_path_buf());
    if app.prompt.is_some() {
        confirm_prompt(app, KeyCode::Enter);
    } else {
        press(app, KeyCode::Enter);
    }
    wait_at(gate);
    change(app);
    drop(unhold);
    assert!(until(app, |a| !a.busy()));
}

/// C10: F2 on the row `row`, with the new name `name` in the field.
fn f2_to(app: &mut App, row: &str, name: &str) {
    app.focus = Focus::Tree;
    pick(app, row);
    press(app, KeyCode::F(2));
    let (_, bar) = app.naming.as_mut().unwrap();
    bar.set(name.into());
}

#[test]
fn delete_f2_and_ctrl_n_refuse_an_item_that_changed_after_frn_listed_it() {
    // C10 T2: Enter checks the row that frn listed again. T6 and T8: the worker checks the item, or the folder that a
    // link leads to, and Ctrl-N on the link makes the file while that folder stays.
    let root = fixture("c10stale");
    let file = root.join("a.rs");
    std::os::unix::fs::symlink(root.join("A"), root.join("l")).unwrap();
    let (mut app, trash) = trash_app(&root);
    let before = app.tree.listed(&file);
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Delete);
    swap(&file);
    app.tree.build();
    assert!(until(&mut app, |a| a.tree.listed(&file) != before));
    confirm_prompt(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| msg(a) == "frn did not move a.rs to the Trash: it changed after frn listed it"));
    assert!(!trash.exists() && fs::read_to_string(&file).unwrap() == "other");
    f2_to(&mut app, "a.rs", "ca.rs");
    swap(&file);
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(msg(&app), "frn did not rename a.rs: it changed after frn listed it");
    assert!(!root.join("ca.rs").exists() && app.naming.is_none());
    for (name, change) in [("new.md", false), ("b.md", true)] {
        app.focus = Focus::Tree;
        pick(&mut app, "l");
        ctrl(&mut app, 'n');
        type_text(&mut app, name);
        if change {
            swap(&root.join("A"));
        }
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| !a.busy()));
    }
    assert_eq!(msg(&app), "frn did not make b.md: the folder changed after frn listed it");
    assert!(root.join("A.old/new.md").is_file() && !root.join("A/b.md").exists() && !root.join("A.old/b.md").exists());
}

#[test]
fn delete_checks_the_item_after_each_record_and_after_the_move() {
    // C10 T3, T4 and T5: the item changes at the gate after the record, or before the move. In T4 another program takes
    // `files/a.rs`, so frn stops. In case 6 another program puts its record at the name. frn removes no record, and the
    // notice names the slot.
    for (case, gate) in [(3, ".frn-check"), (4, ".frn-move"), (5, ".frn-move"), (6, ".frn-check")] {
        let root = fixture(&format!("c10trash{case}"));
        let (mut app, trash) = trash_app(&root);
        let (file, info) = (root.join("a.rs"), trash.join("info/a.rs.trashinfo"));
        let record = "/a.rs\nDeletionDate=";
        pick(&mut app, "a.rs");
        press(&mut app, KeyCode::Delete);
        enter_held(&mut app, &root.join(gate), |_| {
            if case == 3 {
                assert!(fs::read_to_string(&info).unwrap().contains(record));
            } else if case == 4 {
                fs::write(trash.join("files/a.rs"), "test").unwrap();
            } else if case == 6 {
                fs::remove_file(&info).and_then(|()| fs::write(&info, "theirs")).unwrap();
            }
            swap(&file);
        });
        let count = |dir: &str| fs::read_dir(trash.join(dir)).unwrap().count();
        let why = match case {
            4 => "cannot delete a.rs: another program took its place in the Trash",
            5 => "moved a.rs to the Trash, but frn could not verify the item there",
            _ => "frn did not move a.rs to the Trash: it changed after frn listed it",
        };
        assert_eq!(msg(&app), format!("{why} (see a.rs in the Trash)"));
        assert_eq!((count("files"), count("info")), (usize::from(matches!(case, 4 | 5)), 1), "T{case}");
        assert_eq!(fs::read_to_string(&info).unwrap().contains(record), case != 6, "each record stays");
        assert_eq!(fs::read_to_string(if case == 5 { trash.join("files/a.rs") } else { file }).unwrap(), "other");
        assert_eq!(fs::read_to_string(root.join("a.rs.old")).unwrap(), "fn main() {}\n");
    }
}

#[test]
fn an_action_stays_in_the_folder_that_it_checked_when_the_folder_moves() {
    // C10 T10: A moves away at the gate, and a new A holds another inner.md, x.md and new.md.
    for case in ['a', 'b', 'c'] {
        let root = fixture(&format!("c10moved{case}"));
        let (a, moved) = (root.join("A"), root.join("A.moved"));
        let (mut app, trash) = trash_app(&root);
        app.tree.open(0);
        open_file(&mut app, "inner.md");
        app.focus = Focus::Tree;
        match case {
            'a' => press(&mut app, KeyCode::Delete),
            'b' => f2_to(&mut app, "inner.md", "x.md"),
            _ => {
                ctrl(&mut app, 'n');
                type_text(&mut app, "new.md");
            }
        }
        enter_held(&mut app, &a.join(".frn-move"), |_| {
            fs::rename(&a, &moved).unwrap();
            fs::create_dir(&a).unwrap();
            for (name, text) in [("inner.md", "other"), ("x.md", "decoy"), ("new.md", "decoy")] {
                fs::write(a.join(name), text).unwrap();
            }
        });
        let (text, at) = match case {
            // The record names A/inner.md, and the item came from A.moved.
            'a' => (
                "moved inner.md to the Trash, but frn could not verify the item there (see inner.md in the Trash)",
                trash.join("files/inner.md"),
            ),
            'b' => ("renamed inner.md to x.md, but frn could not verify the item at A/x.md", moved.join("x.md")),
            _ => (
                "made new.md, but frn could not verify the item at A/new.md, so it does not open it",
                moved.join("new.md"),
            ),
        };
        assert_eq!(msg(&app), text);
        assert_eq!(fs::read_to_string(at).unwrap(), if case == 'c' { "" } else { "# inner\n" });
        assert_eq!(fs::read_to_string(a.join("new.md")).unwrap(), "decoy");
        if case == 'b' {
            assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(a.join("inner.md")));
        }
    }
}

#[test]
fn ctrl_n_opens_only_the_file_that_it_made() {
    // C10 T13: the new file is replaced while its open waits at the Unsaved prompt, and S saves.
    let root = fixture("c10made");
    std::os::unix::fs::symlink("a.rs", root.join("l.rs")).unwrap();
    let (new, mut app) = (root.join("b/new.md"), App::new(root.clone()));
    open_file(&mut app, "l.rs");
    type_text(&mut app, "1");
    app.focus = Focus::Tree;
    pick(&mut app, "b");
    ctrl(&mut app, 'n');
    type_text(&mut app, "new.md");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| matches!(a.prompt, Some(Prompt::Unsaved(_)))));
    swap(&new);
    let unhold = Unhold(root.join(".frn-list"));
    hold(&unhold.0);
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert!(until(&mut app, |a| msg(a) == "cannot edit b/new.md: it changed after frn made it"));
    // C10 code reviews 1 and 2: F2 right after the save through the link, before the tree reads the folder again,
    // renames the saved file.
    f2_to(&mut app, "a.rs", "ca.rs");
    press(&mut app, KeyCode::Enter);
    drop(unhold);
    assert!(until(&mut app, |a| !a.busy()) && !root.join("a.rs").exists(), "{}", msg(&app));
    assert_eq!(fs::read_to_string(root.join("ca.rs")).unwrap(), "1fn main() {}\n");
}

#[test]
fn the_open_file_follows_a_tree_action_only_when_it_is_the_file_that_moved() {
    // C10 T15: the open file opens again while F2 of its folder waits, so it is another open and stays. T14: (b) Delete
    // of a folder that another program replaced, (c) F2 of a link to the open file, also after a save that wrote a new
    // file, (a) F2 of a file that another program replaced.
    let root = fixture("c10own");
    let (file, dir, link) = (root.join("a.rs"), root.join("A"), root.join("l"));
    std::os::unix::fs::symlink(root.join("z.toml"), &link).unwrap();
    let (mut app, trash) = trash_app(&root);
    app.tree.open(0);
    open_file(&mut app, "inner.md");
    let id = |a: &App| a.doc.as_ref().map(|d| d.buf.buf_id);
    let first = id(&app);
    f2_to(&mut app, "A", "cA");
    enter_held(&mut app, &root.join(".frn-move"), |app| {
        open_file(app, "a.rs");
        app.focus = Focus::Tree;
        open_file(app, "inner.md");
    });
    assert!(id(&app) != first && root.join("cA/inner.md").is_file() && doc_is(&app, "A/inner.md"));
    fs::rename(root.join("cA"), &dir).unwrap();
    let before = app.tree.listed(&dir);
    swap(&dir);
    fs::write(dir.join("inner.md"), "other").unwrap();
    app.tree.build();
    assert!(until(&mut app, |a| a.tree.listed(&dir) != before));
    app.focus = Focus::Tree;
    pick(&mut app, "A");
    press(&mut app, KeyCode::Delete);
    confirm_prompt(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| msg(a) == "A moved to the Trash"));
    assert_eq!(fs::read_to_string(trash.join("files/A/inner.md")).unwrap(), "other");
    assert!(doc_is(&app, "A/inner.md") && lines(&app) == ["# inner"]);
    open_file(&mut app, "l");
    for (from, to) in [("l", "cl"), ("cl", "dl")] {
        f2_to(&mut app, from, to);
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| !a.busy()));
        assert!(doc_is(&app, to), "{}", msg(&app));
        app.focus = Focus::Edit;
        type_text(&mut app, "2");
        ctrl(&mut app, 's');
        assert!(until(&mut app, |a| !a.busy() && !a.doc.as_ref().unwrap().buf.dirty()));
    }
    app.focus = Focus::Tree;
    open_file(&mut app, "a.rs");
    type_text(&mut app, "1");
    let before = app.tree.listed(&file);
    swap(&file);
    app.tree.build();
    assert!(until(&mut app, |a| a.tree.listed(&file) != before));
    f2_to(&mut app, "a.rs", "ca.rs");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(fs::read_to_string(root.join("ca.rs")).unwrap(), "other");
    assert!(doc_is(&app, "a.rs") && lines(&app) == ["1fn main() {}"]);
}
