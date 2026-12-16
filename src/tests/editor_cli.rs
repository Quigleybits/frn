//! frn as `$EDITOR`: a second `--`, `+LINE[:COL]` before the file, and a file that is not on the disk yet.
use super::*;
use crate::{CliAction, parse_args, resolve};
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::{MetadataExt, symlink};

/// The path and the place (line, column) from 1 that the arguments give, or the error.
fn parsed(args: &[&str]) -> Result<(String, Option<(usize, usize)>), String> {
    match parse_args(std::iter::once("frn").chain(args.iter().copied()).map(OsString::from))? {
        CliAction::Run { path, pos, .. } => {
            Ok((path.unwrap_or_default().into_string().unwrap(), pos.map(|p| (p.line + 1, p.col + 1))))
        }
        other => panic!("{other:?}"),
    }
}

fn target(path: &Path, pos: Option<Pos>) -> Result<crate::StartTarget, String> {
    resolve(path.as_os_str(), pos)
}

/// frn as it starts on the missing file `path`.
fn start_new(path: &Path) -> App {
    let t = target(path, None).unwrap();
    assert!(t.new, "{} is not a new file", path.display());
    let mut app = App::new_at_verified(t.root, t.root_pin, true, t.open, t.new);
    assert!(until(&mut app, |app| !app.busy()));
    app
}

fn missing(path: &Path) -> bool {
    path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn root_of(name: &str) -> PathBuf {
    fs::canonicalize(fixture(name)).unwrap()
}

#[test]
fn a_second_dash_dash_is_skipped_once_and_only_before_an_argument() {
    let at = |path: &str, pos| Ok((path.to_string(), pos));
    for (args, want) in [
        (&["--", "--", "file"][..], at("file", None)),
        (&["--", "--", "-dash.txt"], at("-dash.txt", None)),
        (&["--", "-dash.txt"], at("-dash.txt", None)),
        (&["--", "--", "+57", "file"], at("file", Some((57, 1)))),
        (&["--", "--"], at("--", None)),
        (&["--", "--", "--"], at("--", None)),
        (&["--"], at("", None)),
    ] {
        assert_eq!(parsed(args), want, "{args:?}");
    }
    for (args, extra) in [
        (&["--", "--", "--", "file"][..], "file"),
        (&["a.txt", "b.txt"], "b.txt"),
        (&["--", "a.txt", "b.txt"], "b.txt"),
        (&["--", "--", "a.txt", "b.txt"], "b.txt"),
        (&["a.txt", "--", "--"], "--"),
    ] {
        assert_eq!(parsed(args), Err(format!("unexpected extra argument '{extra}'")), "{args:?}");
    }
    assert_eq!(parsed(&["-x", "--", "a"]), Err("unknown option '-x'".into()));
    assert_eq!(parsed(&["--version=1"]), Err("unknown option '--version=1'".into()));
    assert_eq!(parsed(&["--write-cwd"]), Err("missing value for --write-cwd".into()));
    assert_eq!(parsed(&["--theme"]), Err("missing value for --theme".into()));
}

#[test]
fn a_plus_line_goes_to_the_path_after_it_and_is_a_name_with_none() {
    let at = |path: &str, pos| Ok((path.to_string(), pos));
    for (args, want) in [
        (&["+57", "file"][..], at("file", Some((57, 1)))),
        (&["--", "+57", "file"], at("file", Some((57, 1)))),
        (&["+57", "--", "file"], at("file", Some((57, 1)))),
        (&["--", "+57:10", "file"], at("file", Some((57, 10)))),
        (&["+57:10", "file"], at("file", Some((57, 10)))),
        (&["+57"], at("+57", None)),
        (&["--", "+57"], at("+57", None)),
        (&["+57", "--theme", "mono"], at("+57", None)),
        (&["+abc"], at("+abc", None)),
    ] {
        assert_eq!(parsed(args), want, "{args:?}");
    }
    for args in [&["+57", "+10", "file"][..], &["+abc", "file"], &["+0", "file"], &["--", "+0", "file"]] {
        assert_eq!(parsed(args), Err("unexpected extra argument 'file'".into()), "{args:?}");
    }
}

#[test]
fn a_plus_line_opens_the_literal_path_and_refuses_a_folder() {
    let root = root_of("plus-line");
    let (file, odd) = (root.join("t.rs"), root.join("t.rs:3"));
    fs::write(&file, "x\n".repeat(99)).unwrap();
    let pos = Some(Pos::new(56, 0));
    assert_eq!(target(&file, pos).unwrap().open, Some((file.clone(), pos)));
    // With no place before it, `file:line` still splits.
    assert_eq!(target(&root.join("t.rs:42"), None).unwrap().open, Some((file, Some(Pos::new(41, 0)))));
    // With one, it does not.
    let t = target(&odd, pos).unwrap();
    assert!(t.new && t.open == Some((odd, None)));
    for (path, pos) in [(root.join("b"), pos), (root.join("b:57"), None)] {
        assert!(target(&path, pos).unwrap_err().ends_with("is a folder, not a file"));
    }
}

#[test]
fn a_lone_plus_line_with_a_column_prefers_the_exact_name() {
    // With no path after it, `+57:10` is a file name, and a file name splits as `file:line` when only `+57` is there.
    let root = root_of("plus-name");
    let (short, exact) = (root.join("+57"), root.join("+57:10"));
    assert_eq!(parsed(&["--", "+57:10"]), Ok(("+57:10".into(), None)));
    fs::write(&short, "x\n".repeat(20)).unwrap();
    assert_eq!(target(&exact, None).unwrap().open, Some((short, Some(Pos::new(9, 0)))));
    fs::write(&exact, "").unwrap();
    assert_eq!(target(&exact, None).unwrap().open, Some((exact, None)));
}

#[test]
fn a_new_file_needs_a_folder_that_is_there_and_a_free_name() {
    let root = root_of("new-targets");
    fs::write(root.join("plain"), "x").unwrap();
    symlink(root.join("nowhere"), root.join("dangling")).unwrap();
    symlink(root.join("b"), root.join("link")).unwrap();
    for bad in ["gone/", "gone/f.txt", "gone/.", "gone/..", "plain/f.txt", "dangling", "dangling/f.txt"] {
        assert!(target(&root.join(bad), None).is_err(), "{bad}");
        assert!(target(&root.join(bad), Some(Pos::new(4, 0))).is_err(), "+5 {bad}");
    }
    assert!(resolve(OsStr::new(""), None).is_err());
    assert!(target(&root.join("x".repeat(300)), None).is_err(), "a name that is too long");
    // The folder is resolved through its link, and the pin is of the real folder.
    let t = target(&root.join("link/n.txt"), None).unwrap();
    assert!(t.new && t.root == root.join("b") && t.root_pin.is_some_and(|p| p.real == root.join("b")));
    assert_eq!(t.open, Some((root.join("b/n.txt"), None)));
    assert!(missing(&root.join("b/n.txt")) && missing(&root.join("nowhere")));
}

#[test]
fn a_new_file_starts_in_the_editor_and_a_quit_leaves_nothing() {
    let root = root_of("new-quit");
    let file = root.join("n.rs");
    let mut app = start_new(&file);
    let doc = app.doc.as_ref().unwrap();
    assert!(app.focus == Focus::Edit && app.msg.is_none() && !doc.buf.dirty() && doc.out_link.is_none());
    // The checks stay quiet while the file is missing, also with edits, and no view fails.
    for text in ["", "x"] {
        type_text(&mut app, text);
        app.tick();
        assert!(until(&mut app, |app| !app.busy()));
        let bottom = screen_row(&draw_at(&mut app, 120, 12), 11);
        assert!(bottom.contains("n.rs") && bottom.contains("ln 1, col"), "{bottom}");
        assert!(!bottom.contains("not saved") && !bottom.contains("disk"), "{bottom}");
    }
    ctrl(&mut app, 'q');
    assert_eq!(app.prompt, Some(Prompt::Unsaved(Then::Quit)));
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert!(app.quit && missing(&file));

    let mut app = start_new(&file);
    ctrl(&mut app, 'q');
    assert!(app.quit && app.prompt.is_none() && missing(&file));

    // Save at the quit prompt makes the file.
    let mut app = start_new(&file);
    type_text(&mut app, "hi");
    ctrl(&mut app, 'q');
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert!(until(&mut app, |app| app.quit));
    assert_eq!(fs::read_to_string(&file).unwrap(), "hi");
}

#[test]
fn the_first_save_makes_the_file_and_later_saves_and_reloads_work() {
    let root = root_of("new-save");
    let (file, made) = (root.join("n.txt"), root.join("made-by-umask"));
    let mut app = start_new(&file);
    ctrl(&mut app, 's');
    assert!(until(&mut app, |app| !app.busy() && !app.saving()));
    assert_eq!(fs::read(&file).unwrap(), b"", "an empty new file saves too");
    assert_eq!(app.msg.as_ref().unwrap().0, "n.txt saved");
    fs::write(&made, "").unwrap();
    assert_eq!(file.metadata().unwrap().mode(), made.metadata().unwrap().mode(), "the mode of any new file");
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(file.clone()), "the tree selects it");
    type_text(&mut app, "ab");
    ctrl(&mut app, 's');
    assert!(until(&mut app, |app| !app.busy() && !app.saving()));
    assert!(fs::read(&file).unwrap() == b"ab" && app.prompt.is_none());
    fs::write(&file, "from outside\n").unwrap();
    app.tick();
    assert_eq!(lines(&app)[0], "from outside");
    assert!(temp_files(&root).is_empty());
}

#[test]
fn a_first_save_never_takes_a_name_that_another_program_took() {
    let root = root_of("new-race");
    let out = root.join("b/out.txt");
    type Take = fn(&Path, &Path);
    let takes: [(&str, Take); 4] = [
        ("file", |at, _| fs::write(at, "theirs").unwrap()),
        ("empty", |at, _| fs::write(at, "").unwrap()),
        ("folder", |at, _| fs::create_dir(at).unwrap()),
        ("link", |at, out| {
            fs::write(out, "theirs").unwrap();
            symlink(out, at).unwrap();
        }),
    ];
    for (name, take) in takes {
        let file = root.join(name);
        let mut app = start_new(&file);
        type_text(&mut app, "mine");
        take(&file, &out);
        ctrl(&mut app, 's');
        assert!(until(&mut app, |app| !app.busy() && !app.saving()));
        assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "{name}: {:?} {:?}", app.prompt, app.msg);
        assert!(app.doc.as_ref().unwrap().buf.dirty());
    }
    assert_eq!(fs::read(root.join("file")).unwrap(), b"theirs");
    assert_eq!(fs::read(root.join("empty")).unwrap(), b"");
    assert!(root.join("folder").symlink_metadata().unwrap().is_dir());
    assert_eq!(fs::read_dir(root.join("folder")).unwrap().count(), 0);
    assert_eq!((fs::read_link(root.join("link")).unwrap(), fs::read(&out).unwrap()), (out, b"theirs".to_vec()));
    // A link to a missing file gives an error, and the save does not go through it.
    let (file, gone) = (root.join("dangling"), root.join("b/gone.txt"));
    let mut app = start_new(&file);
    type_text(&mut app, "mine");
    symlink(&gone, &file).unwrap();
    ctrl(&mut app, 's');
    assert!(until(&mut app, |app| !app.busy() && !app.saving()));
    assert!(app.msg.as_ref().unwrap().0.starts_with("cannot save dangling"), "{:?}", app.msg);
    assert!(app.doc.as_ref().unwrap().buf.dirty() && missing(&gone));
    assert_eq!(fs::read_link(&file).unwrap(), gone);
    assert!(temp_files(&root).is_empty());
}

#[test]
fn a_new_file_that_another_program_makes_reloads_or_shows_a_conflict() {
    let root = root_of("new-appears");
    let file = root.join("n.txt");
    let mut app = start_new(&file);
    fs::write(&file, "theirs\n").unwrap();
    app.tick();
    let doc = app.doc.as_ref().unwrap();
    assert!(lines(&app)[0] == "theirs" && !doc.changed && !doc.buf.dirty());
    type_text(&mut app, "x");
    ctrl(&mut app, 's');
    assert!(until(&mut app, |app| !app.busy() && !app.saving()));
    assert_eq!((fs::read_to_string(&file).unwrap().as_str(), &app.prompt), ("xtheirs\n", &None));

    let file = root.join("m.txt");
    let mut app = start_new(&file);
    type_text(&mut app, "mine");
    fs::write(&file, "theirs\n").unwrap();
    app.tick();
    assert!(app.doc.as_ref().unwrap().changed && lines(&app) == ["mine"]);
}

#[test]
fn a_new_file_is_left_for_another_file_with_no_trace() {
    let root = root_of("new-switch");
    let file = root.join("n.txt");
    fs::write(root.join("z.txt"), "z\n").unwrap();
    let mut app = start_new(&file);
    // The other keys of the editor act on a file that is not there.
    #[cfg(feature = "extras")]
    for _ in 0..2 {
        press(&mut app, KeyCode::F(8));
        app.tick();
    }
    app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT));
    app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT));
    assert!(until(&mut app, |app| !app.busy()));
    press(&mut app, KeyCode::Esc);
    draw_at(&mut app, 80, 12);
    assert!(app.doc.as_ref().is_some_and(|d| !d.changed && !d.save_failed) && missing(&file));
    app.focus = Focus::Tree;
    open_file(&mut app, "z.txt");
    assert!(app.prompt.is_none() && lines(&app)[0] == "z" && missing(&file));
    // Ctrl-O has no file to go back to.
    ctrl(&mut app, 'o');
    assert_eq!(app.msg.as_ref().unwrap().0, "there is no other file to go back to");

    let mut app = start_new(&file);
    type_text(&mut app, "x");
    app.focus = Focus::Tree;
    pick(&mut app, "z.txt");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.prompt, Some(Prompt::Unsaved(Then::Open(..)))), "{:?}", app.prompt);
    assert!(missing(&file));
}

#[test]
fn enter_on_the_selected_row_opens_it_also_with_no_preview() {
    let root = root_of("new-enter");
    let (file, other) = (root.join("n.txt"), root.join("a.rs"));
    let at = |app: &App| app.tree.rows.exact_index(&other).unwrap();
    // Focus goes to the tree, and the row is selected with no key that loads its preview.
    let mut app = start_new(&file);
    ctrl_key(&mut app, KeyCode::Left);
    app.tree.sel = at(&app);
    assert!(app.view.is_none() && app.focus == Focus::Tree);
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |app| !app.busy()));
    assert!(app.doc.as_ref().unwrap().path == other && app.doc_shown() && app.focus == Focus::Edit);
    // Enter on the open file keeps its edits, also when the preview shows another file.
    type_text(&mut app, "x");
    ctrl_key(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Home);
    app.tree.sel = at(&app);
    press(&mut app, KeyCode::Enter);
    assert!(app.prompt.is_none() && app.doc_shown() && app.focus == Focus::Edit);
    assert!(app.doc.as_ref().unwrap().buf.dirty() && missing(&file));
}

/// A check of the open file, and its result.
fn check(app: &mut App) {
    app.tick();
    assert!(until(app, |app| !app.busy()));
}

#[test]
fn an_entry_that_came_and_went_at_a_new_name_leaves_no_warning() {
    type Act = fn(&Path);
    let root = root_of("new-vacated");
    let cases: [(&str, &str, Act, Act); 4] = [
        ("dirty.txt", "mine", |at| fs::write(at, "theirs").unwrap(), |at| fs::remove_file(at).unwrap()),
        ("folder.txt", "", |at| fs::create_dir(at).unwrap(), |at| fs::remove_dir(at).unwrap()),
        ("binary.txt", "", |at| fs::write(at, b"\0\xff\0").unwrap(), |at| fs::remove_file(at).unwrap()),
        ("edited.txt", "mine", |at| fs::create_dir(at).unwrap(), |at| fs::remove_dir(at).unwrap()),
    ];
    for (name, text, make, remove) in cases {
        let file = root.join(name);
        let mut app = start_new(&file);
        type_text(&mut app, text);
        make(&file);
        check(&mut app);
        assert!(app.doc.as_ref().unwrap().changed, "{name} is taken");
        remove(&file);
        check(&mut app);
        let doc = app.doc.as_ref().unwrap();
        assert!(!doc.changed && doc.links == 0 && doc.out_link.is_none(), "{name} is free again");
        assert!(app.msg.is_none() && doc.buf.dirty() != text.is_empty(), "{name}: {:?}", app.msg);
        ctrl(&mut app, 's');
        assert!(until(&mut app, |app| !app.busy() && !app.saving()));
        assert!(app.prompt.is_none() && !app.doc.as_ref().unwrap().changed, "{name}: {:?}", app.msg);
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
        // The file is on the disk now, so its removal shows.
        fs::remove_file(&file).unwrap();
        check(&mut app);
        assert!(app.doc.as_ref().unwrap().changed, "{name} was saved and is gone");
        assert_eq!(app.msg.as_ref().unwrap().0, format!("{name} is not on the disk now"));
    }
}

#[test]
fn a_new_file_keeps_its_warnings_while_the_name_is_not_free() {
    let root = root_of("new-unresolved");
    // A dangling link takes the name, and a save error is not a notice of a check.
    let file = root.join("n.txt");
    let mut app = start_new(&file);
    type_text(&mut app, "mine");
    fs::write(&file, "theirs").unwrap();
    check(&mut app);
    fs::remove_file(&file).unwrap();
    symlink(root.join("nowhere"), &file).unwrap();
    check(&mut app);
    assert!(app.doc.as_ref().unwrap().changed, "a link to a missing file is at the name");
    ctrl(&mut app, 's');
    assert!(until(&mut app, |app| !app.busy() && !app.saving()));
    fs::remove_file(&file).unwrap();
    check(&mut app);
    let doc = app.doc.as_ref().unwrap();
    assert!(!doc.changed && doc.save_failed && lines(&app) == ["mine"]);
    assert!(app.msg.as_ref().unwrap().0.starts_with("cannot save n.txt"), "{:?}", app.msg);
    // Another folder at the path of the parent is not the folder of the file.
    let (dir, file) = (root.join("b"), root.join("b/m.txt"));
    let mut app = start_new(&file);
    type_text(&mut app, "mine");
    fs::write(&file, "theirs").unwrap();
    check(&mut app);
    fs::rename(&dir, root.join("moved")).unwrap();
    fs::create_dir(&dir).unwrap();
    check(&mut app);
    assert!(app.doc.as_ref().unwrap().changed, "the folder of the file moved");
}
