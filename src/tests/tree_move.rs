//! Moving files and folders in the tree: Ctrl-X and Ctrl-V, a drag with the mouse, and each check that keeps a move in
//! the folder that frn shows.
use super::*;
use std::os::unix::fs::{FileTypeExt, symlink};
use std::sync::atomic::{AtomicBool, Ordering};

/// The fixture `name`, changed by `prep` before frn lists it, and an app on it whose root is resolved.
fn moving_with(name: &str, prep: impl FnOnce(&Path)) -> (PathBuf, App) {
    let root = fixture(name);
    prep(&root);
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy() && a.root_resolved().is_some()));
    (root, app)
}

fn moving(name: &str) -> (PathBuf, App) {
    moving_with(name, |_| {})
}

/// Ctrl-X on the row `name`.
fn cut(app: &mut App, name: &str) {
    pick(app, name);
    ctrl(app, 'x');
}

/// Ctrl-V on the row `name`, or on the root path row with none, and the notice once the move ended.
fn paste(app: &mut App, on: Option<&str>) -> String {
    match on {
        Some(name) => pick(app, name),
        None => {
            press(app, KeyCode::Home);
            press(app, KeyCode::Up);
        }
    }
    ctrl(app, 'v');
    assert!(until(app, |a| !a.busy()));
    msg(app).to_string()
}

fn marked(app: &App) -> Option<PathBuf> {
    app.cut.as_ref().map(|c| c.0.clone())
}

fn read(path: PathBuf) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

/// The style of the first cell of `name` on screen row `y`.
fn look(t: &Terminal<TestBackend>, y: u16, name: &str) -> Modifier {
    let b = t.backend().buffer();
    let n = name.len() as u16;
    let x = (0..b.area.width - n)
        .find(|&x| (0..n).map(|i| b[(x + i, y)].symbol()).collect::<String>() == name)
        .unwrap_or_else(|| panic!("{name} on row {y}: {}", screen_row(t, y)));
    b[(x, y)].modifier
}

/// Runs `job` once, at the step of the next move or rename in `root`, on the thread of that move.
fn once_at_move(root: &Path, job: impl Fn() + Send + Sync + 'static) {
    let done = AtomicBool::new(false);
    on("rename", root, move |_| {
        if !done.swap(true, Ordering::SeqCst) {
            job();
        }
    });
}

#[test]
fn ctrl_x_and_ctrl_v_move_a_file_into_a_folder_and_out_by_a_file_or_the_root_row() {
    let (root, mut app) = moving("mvkeys");
    cut(&mut app, "a.rs");
    assert_eq!(marked(&app), Some(root.join("a.rs")));
    let t = draw_at(&mut app, 80, 12);
    assert!(look(&t, 3, "a.rs").contains(Modifier::DIM), "the marked row is dim: {}", screen_row(&t, 3));
    assert!(screen_row(&t, 11).contains("move a.rs: Ctrl-V here, Esc cancels"), "{}", screen_row(&t, 11));
    assert_eq!(paste(&mut app, Some("A")), "a.rs moved to ./A");
    assert!(root.join("A/a.rs").is_file() && !root.join("a.rs").exists());
    assert_eq!((marked(&app), app.tree.selected().map(|r| r.path())), (None, Some(root.join("A/a.rs"))));
    // A file row puts the item beside the file, and the root path row puts it in the root.
    cut(&mut app, "a.rs");
    assert_eq!(paste(&mut app, Some("z.toml")), "a.rs moved to ./");
    cut(&mut app, "a.rs");
    assert_eq!(paste(&mut app, Some("b")), "a.rs moved to ./b");
    cut(&mut app, "a.rs");
    assert_eq!(paste(&mut app, None), "a.rs moved to ./");
    assert!(root.join("a.rs").is_file() && !root.join("b/a.rs").exists() && !root.join("A/a.rs").exists());
}

#[test]
fn a_moving_ansi_name_stays_distinct_after_selection_moves_away() {
    let (_, mut app) = moving_with("mvfaint", |root| {
        for name in [".env", "prod.env", ".hidden"] {
            fs::write(root.join(name), "").unwrap();
        }
    });
    for name in [".env", "prod.env", ".hidden", "a.rs"] {
        let mark = (name == "a.rs").then_some(crate::git::Mark::Ahead);
        cut(&mut app, name);
        pick(&mut app, "z.toml");
        let i = app.tree.rows.iter().position(|r| r.name == name).unwrap();
        let row = &app.tree.rows[i];
        let style = |moving| ui::tree_name_modifiers(ui::Theme::Ansi, row, mark, moving);
        assert_eq!(style(false), Modifier::EMPTY, "{name}");
        assert_eq!(style(true), Modifier::DIM | Modifier::ITALIC, "{name}");
        assert!(look(&draw_at(&mut app, 80, 12), 1 + i as u16, name).contains(Modifier::ITALIC));
    }
}

#[test]
fn the_mark_switches_survives_a_filter_and_esc_clears_the_filter_then_the_mark() {
    let (root, mut app) = moving("mvmark");
    cut(&mut app, "a.rs");
    cut(&mut app, "z.toml");
    assert_eq!(marked(&app), Some(root.join("z.toml")), "Ctrl-X on another item moves the mark");
    ctrl(&mut app, 'x');
    assert_eq!(marked(&app), None, "Ctrl-X on the marked item drops the mark");
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Up);
    ctrl(&mut app, 'x');
    assert_eq!(marked(&app), None, "the root does not move");
    press(&mut app, KeyCode::Down);
    // Ctrl-V in its own folder keeps the mark, and its notice shows over the hint.
    cut(&mut app, "a.rs");
    assert_eq!(paste(&mut app, Some("z.toml")), "a.rs is already in that folder");
    assert_eq!(marked(&app), Some(root.join("a.rs")));
    let status = screen_row(&draw_at(&mut app, 80, 12), 11);
    assert!(status.contains("a.rs is already in that folder") && !status.contains("Ctrl-V here"), "{status}");
    type_text(&mut app, "b");
    wait_filter(&mut app.tree);
    assert_eq!(marked(&app), Some(root.join("a.rs")), "a filter keeps the mark");
    press(&mut app, KeyCode::Esc);
    assert!(app.tree.filter.is_empty() && marked(&app).is_some(), "Esc clears the filter first");
    press(&mut app, KeyCode::Esc);
    assert_eq!(marked(&app), None, "then the mark");
    // A move from a filtered tree.
    cut(&mut app, "a.rs");
    type_text(&mut app, "b");
    wait_filter(&mut app.tree);
    assert_eq!(paste(&mut app, Some("b")), "a.rs moved to ./b");
    assert!(root.join("b/a.rs").is_file());
    press(&mut app, KeyCode::Esc);
    // Another root drops the mark.
    cut(&mut app, "z.toml");
    bar_type(&mut app, &plain_path(&root.join("A")));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.tree.root == root.join("A") && !a.busy()));
    assert_eq!(marked(&app), None, "a mark from another root moves nothing");
}

#[test]
fn a_move_never_replaces_an_item_nor_takes_a_folder_into_itself_nor_a_fifo() {
    let (root, mut app) = moving_with("mvrefuse", |r| {
        fs::write(r.join("A/a.rs"), "other\n").unwrap();
        fs::create_dir(r.join("A/sub")).unwrap();
        let pipe = std::ffi::CString::new(r.join("pipe").into_os_string().into_encoded_bytes()).unwrap();
        // SAFETY: `pipe` is a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o644) }, 0);
    });
    cut(&mut app, "a.rs");
    assert_eq!(paste(&mut app, Some("A")), "cannot move a.rs: a.rs already exists in A");
    assert_eq!((read(root.join("a.rs")), read(root.join("A/a.rs"))), ("fn main() {}\n".into(), "other\n".into()));
    cut(&mut app, "A");
    assert_eq!(paste(&mut app, Some("A")), "cannot move A: cannot move a folder into itself");
    pick(&mut app, "A");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| names(&a.tree).contains(&"sub")));
    cut(&mut app, "A");
    assert_eq!(paste(&mut app, Some("sub")), "cannot move A: cannot move a folder into itself");
    assert_eq!(paste(&mut app, Some("inner.md")), "", "the mark went with the last Ctrl-V");
    assert!(root.join("A/sub").is_dir() && root.join("A/inner.md").is_file() && !root.join("A/sub/A").exists());
    cut(&mut app, "pipe");
    assert_eq!(marked(&app), Some(root.join("pipe")));
    assert_eq!(paste(&mut app, Some("b")), "cannot move pipe: frn moves only files, folders and links");
    assert!(fs::symlink_metadata(root.join("pipe")).unwrap().file_type().is_fifo() && !root.join("b/pipe").exists());
}

#[test]
fn a_move_stays_in_the_root_through_a_link_and_a_folder_swapped_for_a_link() {
    let out = fixture("mvlink-out").join("b");
    let (root, mut app) = moving_with("mvlink", |r| symlink(&out, r.join("out")).unwrap());
    cut(&mut app, "a.rs");
    let said = paste(&mut app, Some("out"));
    assert!(said.contains("outside the folder that frn shows"), "{said}");
    assert!(root.join("a.rs").is_file() && !out.join("a.rs").exists());
    // The folder becomes a link out of the root after frn checked it: the item goes into the folder that frn checked.
    let (r, o) = (root.clone(), out.clone());
    once_at_move(&root, move || {
        fs::rename(r.join("A"), r.join("A2")).unwrap();
        symlink(&o, r.join("A")).unwrap();
    });
    cut(&mut app, "a.rs");
    assert_eq!(paste(&mut app, Some("A")), "moved a.rs to ./A, but frn could not verify the item there");
    assert!(root.join("A2/a.rs").is_file() && !out.join("a.rs").exists());
    JOBS.lock().unwrap().retain(|j| !j.1.starts_with(&root));
}

#[test]
fn an_item_or_a_folder_that_changed_after_frn_listed_it_stops_the_move() {
    let (root, mut app) = moving("mvstale");
    cut(&mut app, "a.rs");
    // A new file under the old name: the rename gives it another inode than the one that frn listed.
    fs::write(root.join("a.rs.new"), "new\n").unwrap();
    fs::rename(root.join("a.rs.new"), root.join("a.rs")).unwrap();
    assert_eq!(paste(&mut app, Some("A")), "frn did not move a.rs: it changed after frn listed it");
    assert!(read(root.join("a.rs")) == "new\n" && !root.join("A/a.rs").exists());
    // The folder is replaced while the move waits to start.
    let held = root.join("z.toml");
    cut(&mut app, "z.toml");
    hold(&held);
    pick(&mut app, "b");
    ctrl(&mut app, 'v');
    wait_at(&held);
    fs::rename(root.join("b"), root.join("b.old")).unwrap();
    fs::create_dir(root.join("b")).unwrap();
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(msg(&app), "frn did not move z.toml: it changed after frn listed it");
    assert!(root.join("z.toml").is_file() && fs::read_dir(root.join("b")).unwrap().next().is_none());
}

#[test]
fn an_open_file_follows_its_move_and_saves_there_and_a_write_by_another_program_still_asks() {
    let (root, mut app) = moving("mvdoc");
    open_file(&mut app, "a.rs");
    type_text(&mut app, "X");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    cut(&mut app, "a.rs");
    assert_eq!(paste(&mut app, Some("A")), "a.rs moved to ./A");
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("A/a.rs")));
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.prompt.is_none() && read(root.join("A/a.rs")) == "Xfn main() {}\n", "{:?}", app.msg);
    // Another program writes the file while frn moves it: the save asks first.
    open_file(&mut app, "z.toml");
    type_text(&mut app, "Y");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    let z = root.join("z.toml");
    once_at_move(&root, move || fs::write(&z, "other = 2\n").unwrap());
    cut(&mut app, "z.toml");
    assert_eq!(paste(&mut app, Some("b")), "z.toml moved to ./b");
    ctrl(&mut app, 's');
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "{:?}", app.prompt);
    assert_eq!(read(root.join("b/z.toml")), "other = 2\n");
    JOBS.lock().unwrap().retain(|j| !j.1.starts_with(&root));
}

#[test]
fn a_folder_moves_with_its_open_folders_and_its_open_file() {
    let (root, mut app) = moving_with("mvdir", |r| {
        fs::create_dir(r.join("A/sub")).unwrap();
        fs::write(r.join("A/sub/deep.md"), "deep\n").unwrap();
    });
    for name in ["A", "sub"] {
        pick(&mut app, name);
        press(&mut app, KeyCode::Right);
        assert!(until(&mut app, |a| a.tree.rows.iter().any(|r| r.name == name && r.open)), "{name}");
    }
    assert!(until(&mut app, |a| names(&a.tree).contains(&"deep.md")));
    open_file(&mut app, "deep.md");
    type_text(&mut app, "X");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    cut(&mut app, "A");
    assert_eq!(paste(&mut app, Some("b")), "A moved to ./b");
    let open = |a: &App, p: PathBuf| a.tree.rows.iter().any(|r| r.path() == p && r.open);
    let both = |a: &App| open(a, root.join("b/A")) && open(a, root.join("b/A/sub"));
    assert!(until(&mut app, both), "{:?}", names(&app.tree));
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("b/A/sub/deep.md")));
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.prompt.is_none() && read(root.join("b/A/sub/deep.md")) == "Xdeep\n", "{:?}", app.msg);
}

#[test]
fn the_mark_follows_a_rename_and_goes_with_the_trash() {
    let root = fixture("mvtrash");
    let (mut app, _) = trash_app(&root);
    assert!(until(&mut app, |a| !a.busy() && a.root_resolved().is_some()));
    cut(&mut app, "a.rs");
    press(&mut app, KeyCode::F(2));
    ctrl(&mut app, 'a');
    type_text(&mut app, "c.rs");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(marked(&app), Some(root.join("c.rs")));
    pick(&mut app, "c.rs");
    press(&mut app, KeyCode::Delete);
    confirm_prompt(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(!root.join("c.rs").exists() && marked(&app).is_none(), "{}", msg(&app));
}

#[cfg(feature = "git")]
#[test]
fn alt_g_takes_no_mark_moves_nothing_and_shows_no_move_keys() {
    let (root, mut app) = moving("mvpick");
    cut(&mut app, "a.rs");
    app.tree.toggle_pick();
    // A changed file in A gives Alt-G a folder that Ctrl-V would move the item into in the tree.
    app.tree.pick_rows(vec![(root.join("A/inner.md"), false), (root.join("a.rs"), false)]);
    pick(&mut app, "A");
    for c in ['v', 'x'] {
        ctrl(&mut app, c);
    }
    assert!(until(&mut app, |a| !a.busy()));
    let status = screen_row(&draw_at(&mut app, 80, 12), 11);
    assert!(!status.contains("Ctrl-V") && !status.contains("move"), "{status}");
    press(&mut app, KeyCode::Esc);
    assert!(!app.tree.picking() && marked(&app) == Some(root.join("a.rs")) && root.join("a.rs").is_file());
    assert!(!root.join("A/a.rs").exists());
}

#[cfg(feature = "extras")]
fn drag(app: &mut App, from: (u16, u16), over: &[(u16, u16)]) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), from.0, from.1);
    for &(x, y) in over {
        mouse(app, MouseEventKind::Drag(MouseButton::Left), x, y);
    }
}

#[cfg(feature = "extras")]
fn release(app: &mut App, x: u16, y: u16) {
    mouse(app, MouseEventKind::Up(MouseButton::Left), x, y);
    assert!(until(app, |a| !a.busy()));
}

#[cfg(feature = "extras")]
#[test]
fn a_click_opens_a_folder_on_the_release_and_a_drag_moves_the_item_instead() {
    let (root, mut app) = moving("mvdrag");
    // Rows 1 to 4: A, b, a.rs, z.toml. A press and a move on its own row are still a click.
    drag(&mut app, (3, 1), &[(6, 1)]);
    assert_eq!(names(&app.tree), ["A", "b", "a.rs", "z.toml"], "a press alone opens nothing");
    release(&mut app, 6, 1);
    assert_eq!(names(&app.tree), ["A", "inner.md", "b", "a.rs", "z.toml"], "a click opens a folder");
    drag(&mut app, (3, 1), &[]);
    release(&mut app, 3, 1);
    // a.rs onto A: the target shows, and the release moves it.
    drag(&mut app, (3, 3), &[(3, 2), (3, 1)]);
    let t = draw_at(&mut app, 80, 24);
    assert!(screen_row(&t, 23).contains("move a.rs to ./A"), "{}", screen_row(&t, 23));
    assert!(look(&t, 1, "A").contains(Modifier::REVERSED));
    assert!(look(&t, 3, "a.rs").contains(Modifier::DIM | Modifier::ITALIC));
    release(&mut app, 3, 1);
    assert_eq!(msg(&app), "a.rs moved to ./A");
    assert!(root.join("A/a.rs").is_file());
    // Rows: A, a.rs, inner.md, b, z.toml. Onto the root path row: out of A.
    drag(&mut app, (3, 2), &[(3, 0)]);
    assert!(screen_row(&draw_at(&mut app, 80, 24), 23).contains("move a.rs to ./"));
    release(&mut app, 3, 0);
    assert!(root.join("a.rs").is_file() && !root.join("A/a.rs").exists());
    // Rows: A, inner.md, b, a.rs, z.toml. Onto its own folder, out of the tree, or with a key or a resize on the way:
    // nothing moves, with no notice.
    app.msg = None;
    drag(&mut app, (3, 4), &[(3, 5)]);
    assert!(screen_row(&draw_at(&mut app, 80, 24), 23).contains("move a.rs: release to cancel"));
    release(&mut app, 3, 5);
    drag(&mut app, (3, 4), &[(3, 3), (60, 3)]);
    release(&mut app, 60, 3);
    drag(&mut app, (3, 4), &[(3, 3)]);
    press(&mut app, KeyCode::Up);
    release(&mut app, 3, 3);
    drag(&mut app, (3, 4), &[(3, 3)]);
    app.keymap = crate::keymap::KeyMap::parse(b"find=none");
    ctrl(&mut app, 'f');
    assert!(app.tree_drag.is_none(), "even a disabled key cancels the move");
    release(&mut app, 3, 3);
    drag(&mut app, (3, 4), &[(3, 3)]);
    draw_at(&mut app, 70, 24);
    release(&mut app, 3, 3);
    assert!(root.join("a.rs").is_file() && !root.join("b/a.rs").exists() && msg(&app).is_empty(), "{}", msg(&app));
    // A folder moves without opening or closing.
    app.size = (80, 24);
    drag(&mut app, (3, 3), &[(3, 1)]);
    release(&mut app, 3, 1);
    assert!(root.join("A/b").is_dir() && !root.join("b").exists());
    assert!(!app.tree.rows.iter().any(|r| r.name == "b" && r.open));
}

#[cfg(feature = "extras")]
#[test]
fn a_drag_forged_behind_a_paste_moves_nothing() {
    let (root, mut app) = moving("mvforged");
    let feed = |app: &mut App, bytes: &[u8]| {
        let mut p = crate::input::VtParser::new(1024);
        p.feed(bytes, Instant::now());
        while let Some(ev) = p.next_event() {
            if let crate::input::InputEvent::Mouse(m) = ev {
                app.mouse(m);
            }
        }
        assert!(until(app, |a| !a.busy()));
    };
    // a.rs on screen row 3 onto A on row 1; SGR counts from 1.
    let drag = b"\x1b[<0;4;4M\x1b[<32;4;3M\x1b[<32;4;2M\x1b[<0;4;2m";
    feed(&mut app, &[b"\x1b[200~x\x1b[201~".as_slice(), drag].concat());
    assert!(root.join("a.rs").is_file() && !root.join("A/a.rs").exists());
    feed(&mut app, drag);
    assert!(root.join("A/a.rs").is_file(), "the same drag on its own moves the file");
}

#[cfg(feature = "extras")]
#[test]
fn a_drag_moves_the_item_only_on_a_release_over_the_target_that_shows() {
    let (root, mut app) = moving("mvrelease");
    app.msg = None;
    // Rows 1 to 4: A, b, a.rs, z.toml. Each drag of a.rs shows A as the target, and then ends another way.
    let stays = |app: &App, why: &str| {
        assert!(root.join("a.rs").is_file() && !root.join("A/a.rs").exists(), "{why}");
        assert!(fs::read_dir(root.join("b")).unwrap().next().is_none() && msg(app).is_empty(), "{why}: {}", msg(app));
    };
    drag(&mut app, (3, 3), &[(3, 1)]);
    release(&mut app, 65, 1);
    stays(&app, "a release outside the tree");
    drag(&mut app, (3, 3), &[(3, 1)]);
    release(&mut app, 3, 2);
    stays(&app, "a release on another folder with no motion to it");
    drag(&mut app, (3, 3), &[(3, 1)]);
    mouse(&mut app, MouseEventKind::ScrollDown, 3, 1);
    release(&mut app, 3, 1);
    stays(&app, "the wheel");
    drag(&mut app, (3, 3), &[(3, 1)]);
    assert!(app.focus_lost());
    release(&mut app, 3, 1);
    stays(&app, "a lost focus");
    // A new folder takes row 1 under the pointer, so the row of the release is no longer A.
    drag(&mut app, (3, 3), &[(3, 1)]);
    fs::create_dir(root.join("0000")).unwrap();
    app.tick();
    assert!(until(&mut app, |a| !a.busy() && names(&a.tree)[0] == "0000"));
    release(&mut app, 3, 1);
    stays(&app, "a row that changed under the pointer");
    assert!(fs::read_dir(root.join("0000")).unwrap().next().is_none());
    // Rows: 0000, A, b, a.rs, z.toml. The release on the target moves the item.
    drag(&mut app, (3, 4), &[(3, 2)]);
    release(&mut app, 3, 2);
    assert_eq!(msg(&app), "a.rs moved to ./A");
}

#[cfg(feature = "extras")]
#[test]
fn a_drag_is_not_the_first_click_of_a_double_click() {
    let (root, mut app) = moving("mvdouble");
    // Two drags of a.rs (row 3) onto its own folder: the second press is no double click.
    for _ in 0..2 {
        drag(&mut app, (3, 3), &[(3, 4)]);
        release(&mut app, 3, 4);
        assert_eq!(app.focus, Focus::Tree);
    }
    // A drag out of the tree, then one click: the click only selects.
    drag(&mut app, (3, 3), &[(3, 1), (66, 1)]);
    release(&mut app, 66, 1);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 3, 3);
    release(&mut app, 3, 3);
    assert_eq!(app.focus, Focus::Tree, "one click after a drag only selects");
    // That click and one more are a double click, which opens the file.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 3, 3);
    assert_eq!(app.focus, Focus::Edit, "a double click opens the file");
    release(&mut app, 3, 3);
    assert!(root.join("a.rs").is_file() && fs::read_dir(root.join("b")).unwrap().next().is_none());
}

#[test]
fn a_late_move_or_rename_keeps_a_selection_or_focus_that_changed_while_it_ran() {
    let (root, mut app) = moving("mvlate");
    let held = root.join("a.rs");
    cut(&mut app, "a.rs");
    pick(&mut app, "A");
    hold(&held);
    ctrl(&mut app, 'v');
    wait_at(&held);
    pick(&mut app, "z.toml");
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy() && !names(&a.tree).contains(&"a.rs")), "{:?}", names(&app.tree));
    assert!(root.join("A/a.rs").is_file());
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"));
    assert_eq!(msg(&app), format!("a.rs moved to {}", root.join("A").display()));
    // A rename of z.toml while the selection goes to b.
    let held = root.join("z.toml");
    press(&mut app, KeyCode::F(2));
    ctrl(&mut app, 'a');
    type_text(&mut app, "y.toml");
    hold(&held);
    press(&mut app, KeyCode::Enter);
    wait_at(&held);
    pick(&mut app, "b");
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy() && names(&a.tree).contains(&"y.toml")), "{:?}", names(&app.tree));
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("b"));
    // A move of y.toml beside inner.md while inner.md opens in the edit pane.
    pick(&mut app, "A");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| names(&a.tree).contains(&"inner.md")));
    let held = root.join("y.toml");
    cut(&mut app, "y.toml");
    pick(&mut app, "inner.md");
    hold(&held);
    ctrl(&mut app, 'v');
    wait_at(&held);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.focus, Focus::Edit);
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy() && root.join("A/y.toml").is_file()));
    assert_eq!((app.focus, app.tree.selected().map(|r| r.name.as_str())), (Focus::Edit, Some("inner.md")));
}

#[test]
fn a_late_move_under_a_filter_that_changed_reads_the_folders_again_and_keeps_the_selection() {
    let (root, mut app) = moving("mvlatefilter");
    let held = root.join("z.toml");
    cut(&mut app, "z.toml");
    pick(&mut app, "a.rs");
    type_text(&mut app, "b");
    wait_filter(&mut app.tree);
    pick(&mut app, "b");
    hold(&held);
    ctrl(&mut app, 'v');
    wait_at(&held);
    press(&mut app, KeyCode::Esc);
    assert!(app.tree.filter.is_empty());
    let before = app.tree.selected().map(|r| r.path());
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy() && !names(&a.tree).contains(&"z.toml")), "{:?}", names(&app.tree));
    assert!(root.join("b/z.toml").is_file());
    assert_eq!(app.tree.selected().map(|r| r.path()), before);
}

#[test]
fn a_late_move_after_another_root_and_back_reads_the_folders_again_and_keeps_the_root_row() {
    let (root, mut app) = moving("mvlateroot");
    let held = root.join("a.rs");
    cut(&mut app, "a.rs");
    pick(&mut app, "A");
    hold(&held);
    ctrl(&mut app, 'v');
    wait_at(&held);
    for to in [root.join("b"), root.clone()] {
        bar_type(&mut app, &plain_path(&to));
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| a.tree.root == to && !a.tree.busy()));
    }
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Up);
    assert!(app.tree.root_selected);
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy() && !names(&a.tree).contains(&"a.rs")), "{:?}", names(&app.tree));
    assert!(root.join("A/a.rs").is_file() && app.tree.root_selected);
    assert_eq!(msg(&app), format!("a.rs moved to {}", root.join("A").display()));
    assert_eq!(undo(&mut app), "nothing to undo");
}

#[test]
fn the_mark_hint_names_esc_after_a_filter_and_hides_where_ctrl_v_does_not_move() {
    let (_root, mut app) = moving("mvhint");
    let status = |app: &mut App| screen_row(&draw_at(app, 80, 12), 11);
    cut(&mut app, "a.rs");
    assert!(status(&mut app).contains("move a.rs: Ctrl-V here, Esc cancels"), "{}", status(&mut app));
    type_text(&mut app, "b");
    wait_filter(&mut app.tree);
    assert!(status(&mut app).contains("move a.rs: Ctrl-V here, Esc twice cancels"), "{}", status(&mut app));
    press(&mut app, KeyCode::Esc);
    // In the name field of F2 and in the edit pane, Ctrl-V pastes text.
    pick(&mut app, "z.toml");
    press(&mut app, KeyCode::F(2));
    assert!(!status(&mut app).contains("Ctrl-V"), "{}", status(&mut app));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.focus, Focus::Edit);
    assert!(!status(&mut app).contains("Ctrl-V"), "{}", status(&mut app));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert!(status(&mut app).contains("move a.rs: Ctrl-V here"), "{}", status(&mut app));
}

#[test]
fn a_save_by_frn_keeps_the_mark_so_ctrl_v_still_moves_the_file() {
    use std::os::unix::fs::MetadataExt;
    let (root, mut app) = moving_with("mvsaved", |r| fs::hard_link(r.join("z.toml"), r.join("b/z.link")).unwrap());
    let ino = |name: &str| fs::metadata(root.join(name)).unwrap().ino();
    // The save writes a new file in place of the marked one.
    let before = ino("a.rs");
    open_file(&mut app, "a.rs");
    type_text(&mut app, "X");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    cut(&mut app, "a.rs");
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert_ne!(ino("a.rs"), before, "the save replaced the file");
    assert_eq!(marked(&app), Some(root.join("a.rs")));
    assert_eq!(paste(&mut app, Some("A")), "a.rs moved to ./A");
    assert_eq!(read(root.join("A/a.rs")), "Xfn main() {}\n");
    // The file has another link, so the save writes it in place and its identity stays.
    let before = ino("z.toml");
    open_file(&mut app, "z.toml");
    type_text(&mut app, "Y");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    cut(&mut app, "z.toml");
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(ino("z.toml"), before, "the save wrote the file in place");
    assert_eq!(paste(&mut app, Some("A")), "z.toml moved to ./A");
    assert_eq!(read(root.join("b/z.link")), "Yx = 1\n");
}

#[test]
fn an_open_file_follows_its_move_and_the_move_of_its_folder_with_no_conflict() {
    use std::os::unix::fs::MetadataExt;
    // A second item in b keeps b and A on rows of their own.
    let (root, mut app) = moving_with("mvclean", |r| fs::write(r.join("b/other"), "extra").unwrap());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "X");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    let check = |app: &App, at: &str| {
        let (d, file) = (app.doc.as_ref().unwrap(), root.join(at).join("a.rs"));
        let m = fs::metadata(root.join(at)).unwrap();
        assert_eq!((&d.path, d.real_target.as_deref()), (&file, Some(file.as_path())), "{at}");
        assert_eq!(d.disk_dir(), Some((m.dev(), m.ino())), "{at}");
        assert!(!d.changed && d.out_link.is_none() && app.prompt.is_none(), "{at}");
    };
    cut(&mut app, "a.rs");
    assert_eq!(paste(&mut app, Some("A")), "a.rs moved to ./A");
    check(&app, "A");
    cut(&mut app, "A");
    assert_eq!(paste(&mut app, Some("b")), "A moved to ./b");
    check(&app, "b/A");
    cut(&mut app, "A");
    assert_eq!(paste(&mut app, None), "A moved to ./");
    check(&app, "A");
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.prompt.is_none() && read(root.join("A/a.rs")) == "Xfn main() {}\n", "{:?}", app.msg);
}

#[test]
fn a_write_by_another_program_after_a_clean_move_still_asks_before_the_save() {
    let (root, mut app) = moving("mvafter");
    open_file(&mut app, "a.rs");
    type_text(&mut app, "X");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    cut(&mut app, "a.rs");
    assert_eq!(paste(&mut app, Some("A")), "a.rs moved to ./A");
    assert!(app.prompt.is_none() && app.doc.as_ref().is_some_and(|d| !d.changed), "the move leaves no conflict");
    fs::write(root.join("A/a.rs"), "another program wrote this\n").unwrap();
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "{:?}", app.prompt);
    assert_eq!(read(root.join("A/a.rs")), "another program wrote this\n");
}

#[test]
fn a_link_moves_as_a_link_and_the_folder_it_leads_to_stays() {
    let (root, mut app) = moving_with("mvlinkitem", |r| symlink(r.join("A"), r.join("alias")).unwrap());
    cut(&mut app, "alias");
    assert_eq!(paste(&mut app, Some("b")), "alias moved to ./b");
    assert_eq!(fs::read_link(root.join("b/alias")).unwrap(), root.join("A"));
    assert!(root.join("A/inner.md").is_file() && fs::symlink_metadata(root.join("alias")).is_err());
}

/// The fixture `name` with `link` in A, a link to `to`, and a `z.toml` beside the root. The tree shows `link`.
fn with_link(name: &str, link: &str, to: &str) -> (PathBuf, App, PathBuf) {
    let (root, mut app) = moving_with(name, |r| {
        fs::write(r.parent().unwrap().join("z.toml"), "outside = 1\n").unwrap();
        symlink(to, r.join("A").join(link)).unwrap();
    });
    pick(&mut app, "A");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| names(&a.tree).contains(&link)));
    let outside = fs::canonicalize(root.parent().unwrap().join("z.toml")).unwrap();
    (root, app, outside)
}

#[test]
fn an_open_link_out_of_the_root_follows_its_move_and_asks_again_before_a_save_through_it() {
    let (root, mut app, outside) = with_link("mvlinkout", "out.toml", "../../z.toml");
    open_file(&mut app, "out.toml");
    type_text(&mut app, "X");
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(&app.prompt, Some(Prompt::LinkSave(_, _, t, _)) if *t == outside), "{:?}", app.prompt);
    confirm_prompt(&mut app, KeyCode::Char('s'));
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(read(outside.clone()), "Xoutside = 1\n");
    // In b the link still leads to the same file, so the open file follows it.
    type_text(&mut app, "Y");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    cut(&mut app, "out.toml");
    assert_eq!(paste(&mut app, Some("b")), "out.toml moved to ./b");
    let (d, at) = (app.doc.as_ref().unwrap(), root.join("b/out.toml"));
    assert_eq!((&d.path, d.real_target.as_ref(), d.out_link.as_ref()), (&at, Some(&outside), Some(&outside)));
    // The yes was for the link at its old path, so a save through it asks again.
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(&app.prompt, Some(Prompt::LinkSave(_, p, t, _)) if *p == at && *t == outside), "{:?}", app.prompt);
    assert_eq!(read(outside), "Xoutside = 1\n");
}

#[test]
fn an_open_link_that_leads_to_another_file_after_its_move_stays_at_its_old_path_and_the_save_asks() {
    let (root, mut app, outside) = with_link("mvlinkrel", "in.toml", "../z.toml");
    open_file(&mut app, "in.toml");
    let d = app.doc.as_ref().unwrap();
    assert_eq!((d.real_target.clone(), d.out_link.clone()), (Some(root.join("z.toml")), None));
    type_text(&mut app, "X");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    // In b the link still leads to z.toml in the root.
    cut(&mut app, "in.toml");
    assert_eq!(paste(&mut app, Some("b")), "in.toml moved to ./b");
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("b/in.toml")));
    // In the root it leads out of the root to another file, so the open file stays the one that frn read.
    cut(&mut app, "in.toml");
    assert_eq!(paste(&mut app, None), "in.toml moved to ./");
    let d = app.doc.as_ref().unwrap();
    let want = (&root.join("b/in.toml"), Some(root.join("z.toml")), None);
    assert_eq!((&d.path, d.real_target.clone(), d.out_link.clone()), want);
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "{:?}", app.prompt);
    assert_eq!((read(root.join("z.toml")), read(outside)), ("x = 1\n".into(), "outside = 1\n".into()));
    assert_eq!(fs::read_link(root.join("in.toml")).unwrap(), Path::new("../z.toml"));
}

#[cfg(feature = "extras")]
#[test]
fn a_name_with_control_and_bidi_characters_shows_as_safe_cells_in_the_move_rows() {
    let name = "e\u{1b}[31mvil\u{202e}gpj\u{7}.rs";
    let (root, mut app) = moving_with("mvcells", |r| fs::write(r.join(name), "x\n").unwrap());
    let safe = |t: &Terminal<TestBackend>| {
        let b = t.backend().buffer();
        for (x, y) in (0..b.area.height).flat_map(|y| (0..b.area.width).map(move |x| (x, y))) {
            let s = b[(x, y)].symbol();
            let bidi = |c: char| matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}');
            let isolate = |c: char| ('\u{2066}'..='\u{2069}').contains(&c);
            assert!(!s.chars().any(|c| c.is_control() || bidi(c) || isolate(c)), "cell {x},{y}: {s:?}");
        }
    };
    cut(&mut app, name);
    let t = draw_at(&mut app, 80, 24);
    safe(&t);
    assert!(screen_row(&t, 23).contains("Ctrl-V here"), "{}", screen_row(&t, 23));
    let y = 1 + app.tree.rows.iter().position(|r| r.name == name).unwrap() as u16;
    drag(&mut app, (3, y), &[(3, 1)]);
    let t = draw_at(&mut app, 80, 24);
    safe(&t);
    assert!(screen_row(&t, 23).contains("vil") && screen_row(&t, 23).contains(" to ./A"), "{}", screen_row(&t, 23));
    release(&mut app, 3, 1);
    assert!(root.join("A").join(name).is_file(), "{}", msg(&app));
    safe(&draw_at(&mut app, 80, 24));
}

#[test]
fn a_late_move_or_rename_that_shifts_the_selection_keeps_the_preview_and_enter_on_the_row_that_shows() {
    // The user steps back onto the item while its move runs: once it leaves, z.toml takes its row.
    let (root, mut app) = moving("mvlaterow");
    let held = root.join("a.rs");
    cut(&mut app, "a.rs");
    pick(&mut app, "A");
    hold(&held);
    ctrl(&mut app, 'v');
    wait_at(&held);
    pick(&mut app, "a.rs");
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy() && !names(&a.tree).contains(&"a.rs")), "{:?}", names(&app.tree));
    assert!(root.join("A/a.rs").is_file());
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"));
    assert_eq!(shown(&app), "z.toml");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("z.toml")));
    // A rename that sorts the item after z.toml while the path bar is open, and the bar closes after it.
    let (root, mut app) = moving("mvlaterowbar");
    let held = root.join("a.rs");
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::F(2));
    ctrl(&mut app, 'a');
    type_text(&mut app, "zz.rs");
    hold(&held);
    press(&mut app, KeyCode::Enter);
    wait_at(&held);
    ctrl(&mut app, 'l');
    assert!(app.bar.is_some());
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy() && names(&a.tree).contains(&"zz.rs")), "{:?}", names(&app.tree));
    assert!(app.bar.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"));
    assert_eq!(shown(&app), "z.toml");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("z.toml")));
}

#[test]
fn a_late_failed_rename_after_another_root_shows_its_notice_and_opens_no_name_field() {
    let (root, mut app) = moving("mvlatefail");
    let held = root.join("a.rs");
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::F(2));
    ctrl(&mut app, 'a');
    type_text(&mut app, "z.toml");
    hold(&held);
    press(&mut app, KeyCode::Enter);
    wait_at(&held);
    let to = root.join("b");
    bar_type(&mut app, &plain_path(&to));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.tree.root == to && !a.tree.busy() && a.root_resolved().is_some()));
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(held.is_file() && root.join("z.toml").is_file());
    assert_eq!(msg(&app), "cannot rename z.toml: z.toml already exists");
    assert!(app.naming.is_none());
    // The keys reach the tree of the new root, not a name field with no row.
    type_text(&mut app, "q");
    assert!(app.naming.is_none() && app.tree.filter == "q");
}

#[test]
fn a_late_move_or_rename_while_project_search_is_open_keeps_the_search_and_the_selection() {
    let (root, mut app) = moving("mvlatesearch");
    let held = root.join("a.rs");
    cut(&mut app, "a.rs");
    pick(&mut app, "A");
    hold(&held);
    ctrl(&mut app, 'v');
    wait_at(&held);
    app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::ALT));
    assert!(app.psearch.is_some());
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy() && root.join("A/a.rs").is_file()));
    assert!(app.psearch.is_some());
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("A"));
    assert_eq!(msg(&app), format!("a.rs moved to {}", root.join("A").display()));
    // F2 of a.rs to zz.rs: the search keeps the keys, and the selection does not go after the new name.
    let (root, mut app) = moving("mvlatesearchf2");
    let held = root.join("a.rs");
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::F(2));
    ctrl(&mut app, 'a');
    type_text(&mut app, "zz.rs");
    hold(&held);
    press(&mut app, KeyCode::Enter);
    wait_at(&held);
    app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::ALT));
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy() && names(&a.tree).contains(&"zz.rs")), "{:?}", names(&app.tree));
    assert!(app.psearch.is_some());
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"));
    assert_eq!(shown(&app), "z.toml");
}

#[test]
fn a_filter_with_no_match_keeps_the_esc_hint_but_offers_no_ctrl_v() {
    let (root, mut app) = moving("mvnomatch");
    cut(&mut app, "a.rs");
    type_text(&mut app, "nosuchmatch");
    wait_filter(&mut app.tree);
    assert!(!app.tree.root_selected && app.tree.selected().is_none());
    let status = screen_row(&draw_at(&mut app, 115, 12), 11);
    assert!(status.contains("move a.rs: Esc twice cancels") && !status.contains("Ctrl-V"), "{status}");
    ctrl(&mut app, 'v');
    assert!(root.join("a.rs").is_file() && marked(&app) == Some(root.join("a.rs")));
}

#[cfg(feature = "git")]
#[test]
fn in_alt_g_the_mark_dims_the_folder_and_not_a_deleted_file_at_the_same_path() {
    let (root, mut app) = moving("mvpickdim");
    cut(&mut app, "A");
    // Git lists a file A as deleted and A/inner.md as added: a folder took the place of the file.
    let (zero, old, added) = ("0".repeat(40), "a".repeat(40), "b".repeat(40));
    let status = format!(
        "1 D. N... 100644 000000 000000 {old} {zero} A\x001 A. N... 000000 100644 100644 {zero} {added} A/inner.md\x00"
    );
    let (marks, _, gone) = git::parse(&root, status.as_bytes());
    assert!(gone.contains(&root.join("A")) && marks.contains_key(&root.join("A/inner.md")));
    (app.git.marks, app.git.gone) = (marks, gone);
    app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT));
    assert!(app.tree.picking());
    let t = draw_at(&mut app, 100, 24);
    let rows: Vec<_> = (app.tree.rows.iter().enumerate())
        .filter(|(_, r)| r.path() == root.join("A"))
        .map(|(i, r)| (r.dir, app.tree.gone(r), look(&t, 1 + i as u16, "A").contains(Modifier::DIM)))
        .collect();
    assert_eq!(rows, [(true, false, true), (false, true, false)]);
}

#[cfg(feature = "extras")]
#[test]
fn a_drop_moves_nothing_into_a_folder_that_took_the_name_of_the_one_the_drag_showed() {
    let (root, mut app) = moving("mvdropswap");
    // Rows 1 to 4: A, b, a.rs, z.toml. The drag shows A as the target.
    drag(&mut app, (3, 3), &[(3, 1)]);
    assert!(screen_row(&draw_at(&mut app, 80, 24), 23).contains("move a.rs to ./A"));
    fs::rename(root.join("A"), root.join("prev")).unwrap();
    fs::create_dir(root.join("A")).unwrap();
    app.tick();
    assert!(until(&mut app, |a| !a.busy() && names(&a.tree).contains(&"prev")), "{:?}", names(&app.tree));
    assert_eq!(names(&app.tree)[0], "A");
    release(&mut app, 3, 1);
    assert!(root.join("a.rs").is_file() && !root.join("A/a.rs").exists() && !root.join("prev/a.rs").exists());
    assert!(!msg(&app).contains("a.rs"), "{}", msg(&app));
    // A new drag shows the new folder, and a release over it moves the item there.
    drag(&mut app, (3, 4), &[(3, 1)]);
    release(&mut app, 3, 1);
    assert!(root.join("A/a.rs").is_file() && !root.join("a.rs").exists(), "{}", msg(&app));
}

#[cfg(feature = "extras")]
#[test]
fn a_focus_loss_or_a_new_size_queued_in_the_hangup_drain_ends_the_drag() {
    use crate::input::InputEvent;
    let up = || {
        let kind = MouseEventKind::Up(MouseButton::Left);
        InputEvent::Mouse(MouseEvent { kind, column: 3, row: 1, modifiers: KeyModifiers::NONE })
    };
    for (name, ended) in [("mvdrainfocus", Some(InputEvent::FocusLost)), ("mvdrainsize", Some(InputEvent::Resize))]
        .into_iter()
        .chain([("mvdrainup", None)])
    {
        let (root, mut app) = moving(name);
        let moves = ended.is_none();
        drag(&mut app, (3, 3), &[(3, 1)]);
        assert!(screen_row(&draw_at(&mut app, 80, 24), 23).contains("move a.rs to ./A"));
        let mut events = ended.into_iter().chain([up()]);
        crate::drain(&mut app, || events.next(), Duration::from_millis(500));
        assert!(until(&mut app, |a| !a.busy()));
        assert_eq!((root.join("a.rs").exists(), root.join("A/a.rs").exists()), (!moves, moves), "{name}");
    }
}

/// The tree of the bug report: `test` holds only the folder `test 2`, which holds only `test.md`.
fn nested(name: &str) -> (PathBuf, App) {
    moving_with(name, |root| {
        fs::create_dir_all(root.join("test/test 2")).unwrap();
        fs::write(root.join("test/test 2/test.md"), "# test\n").unwrap();
    })
}

/// Right on the folder row `name`, and the wait for its rows.
fn open_row(app: &mut App, name: &str) {
    pick(app, name);
    press(app, KeyCode::Right);
    assert!(until(app, |a| !a.busy()));
}

/// The name and the depth of each row.
fn shapes(app: &App) -> Vec<(&str, usize)> {
    (0..app.tree.rows.len()).map(|i| (app.tree.rows[i].name.as_str(), app.tree.rows.shape(i).0)).collect()
}

#[test]
fn a_folder_that_holds_only_one_folder_has_its_own_row_and_ctrl_x_ctrl_v_moves_a_file_up_into_it() {
    let (root, mut app) = nested("mvnested");
    assert_eq!(names(&app.tree), ["A", "b", "test", "a.rs", "z.toml"], "test shows alone, never as test/test 2");
    open_row(&mut app, "test");
    assert_eq!(names(&app.tree), ["A", "b", "test", "test 2", "a.rs", "z.toml"]);
    open_row(&mut app, "test 2");
    assert_eq!(names(&app.tree), ["A", "b", "test", "test 2", "test.md", "a.rs", "z.toml"]);
    assert_eq!(shapes(&app)[2..5], [("test", 0), ("test 2", 1), ("test.md", 2)]);
    cut(&mut app, "test.md");
    assert_eq!(paste(&mut app, Some("test")), "test.md moved to ./test");
    assert!(root.join("test/test.md").is_file() && !root.join("test/test 2/test.md").exists());
    assert!(root.join("test/test 2").is_dir(), "test 2 stays");
    assert_eq!(shapes(&app)[2..5], [("test", 0), ("test 2", 1), ("test.md", 1)]);
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(root.join("test/test.md")));
    // And back down into `test 2` by its own row.
    cut(&mut app, "test.md");
    assert_eq!(paste(&mut app, Some("test 2")), "test.md moved to ./test/test 2");
    assert!(root.join("test/test 2/test.md").is_file() && !root.join("test/test.md").exists());
}

#[cfg(feature = "extras")]
#[test]
fn a_drag_moves_a_file_up_onto_a_folder_that_held_only_its_folder_and_back_down() {
    let (root, mut app) = nested("mvnesteddrag");
    open_row(&mut app, "test");
    open_row(&mut app, "test 2");
    app.msg = None;
    // Screen rows 1 to 7: A, b, test, test 2, test.md, a.rs, z.toml. test.md onto test.
    drag(&mut app, (3, 5), &[(3, 4), (3, 3)]);
    assert!(screen_row(&draw_at(&mut app, 80, 24), 23).contains("move test.md to ./test"));
    release(&mut app, 3, 3);
    assert_eq!(msg(&app), "test.md moved to ./test");
    assert!(root.join("test/test.md").is_file() && !root.join("test/test 2/test.md").exists());
    // Rows: A, b, test, test 2 (open, empty), test.md. test.md onto test 2, and then onto test again.
    assert_eq!(shapes(&app)[2..5], [("test", 0), ("test 2", 1), ("test.md", 1)]);
    drag(&mut app, (3, 5), &[(3, 4)]);
    release(&mut app, 3, 4);
    assert_eq!(msg(&app), "test.md moved to ./test/test 2");
    assert!(root.join("test/test 2/test.md").is_file() && !root.join("test/test.md").exists());
    assert_eq!(shapes(&app)[2..5], [("test", 0), ("test 2", 1), ("test.md", 2)]);
    drag(&mut app, (3, 5), &[(3, 4), (3, 3)]);
    release(&mut app, 3, 3);
    assert_eq!(msg(&app), "test.md moved to ./test");
    assert!(root.join("test/test.md").is_file() && root.join("test/test 2").is_dir());
}

#[test]
fn ctrl_n_f2_and_delete_act_on_a_folder_that_holds_only_one_folder() {
    // Ctrl-N on `test` makes the new file in `test`, not in `test 2`.
    let (root, mut app) = nested("mvnestednew");
    pick(&mut app, "test");
    ctrl(&mut app, 'n');
    assert!(matches!(app.naming.as_ref(), Some((app::Naming::New(d, _), _)) if *d == root.join("test")));
    type_text(&mut app, "new.md");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(root.join("test/new.md").is_file() && !root.join("test/test 2/new.md").exists(), "{}", msg(&app));
    // F2 on `test` renames `test` itself.
    let (root, mut app) = nested("mvnestedname");
    pick(&mut app, "test");
    press(&mut app, KeyCode::F(2));
    assert!(matches!(app.naming.as_ref(), Some((app::Naming::Rename(p, _), _)) if *p == root.join("test")));
    ctrl(&mut app, 'a');
    type_text(&mut app, "renamed");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(root.join("renamed/test 2/test.md").is_file() && !root.join("test").exists(), "{}", msg(&app));
    // Delete on `test` takes `test` itself to the Trash.
    let root = fixture("mvnestedtrash");
    fs::create_dir_all(root.join("test/test 2")).unwrap();
    fs::write(root.join("test/test 2/test.md"), "# test\n").unwrap();
    let (mut app, trash) = trash_app(&root);
    assert!(until(&mut app, |a| !a.busy() && a.root_resolved().is_some()));
    pick(&mut app, "test");
    press(&mut app, KeyCode::Delete);
    assert!(matches!(app.prompt.as_ref(), Some(app::Prompt::Delete(p, _)) if *p == root.join("test")));
    confirm_prompt(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(!root.join("test").exists() && root.join("b").is_dir(), "{}", msg(&app));
    assert!(trash.join("files/test/test 2/test.md").is_file(), "test went to the Trash whole");
}

#[cfg(feature = "git")]
#[test]
fn a_closed_folder_that_holds_only_one_folder_takes_the_git_color_of_the_file_below() {
    let (root, mut app) = nested("mvnestedgit");
    app.git.marks = git::parse(&root, b"? test/test 2/test.md\0").0;
    app.git.dirs = git::folders(&root, &app.git.marks);
    let name_fg = |app: &mut App, name: &str| {
        let i = app.tree.rows.iter().position(|r| r.name == name).unwrap();
        let (x, y) = (2 * app.tree.rows.shape(i).0 as u16 + 2, 1 + i as u16);
        draw_at(app, 60, 12).backend().buffer()[(x, y)].fg
    };
    // The row of the closed `test` is the folder `test`, and it takes the color of `test/test 2/test.md`.
    assert_eq!(app.tree.rows.iter().find(|r| r.name == "test").map(|r| r.path()), Some(root.join("test")));
    assert_eq!(app.git.shown(&root.join("test"), true, false), (Some(Mark::New), None));
    assert_eq!(name_fg(&mut app, "test"), ui::GREEN);
    // Open, `test` takes no color, and the closed `test 2` takes it.
    open_row(&mut app, "test");
    assert_ne!(name_fg(&mut app, "test"), ui::GREEN);
    assert_eq!(name_fg(&mut app, "test 2"), ui::GREEN);
}

/// Ctrl-Z in the tree, and the notice once the undo ended.
fn undo(app: &mut App) -> String {
    app.focus = Focus::Tree;
    ctrl(app, 'z');
    assert!(until(app, |a| !a.busy()));
    msg(app).to_string()
}

#[test]
fn ctrl_z_takes_back_a_move_or_a_rename_once_and_the_open_file_and_the_selection_follow() {
    let (root, mut app) = moving("undo");
    open_file(&mut app, "a.rs");
    app.focus = Focus::Tree;
    cut(&mut app, "a.rs");
    assert_eq!(paste(&mut app, Some("A")), "a.rs moved to ./A");
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("A/a.rs")));
    pick(&mut app, "z.toml");
    assert_eq!(undo(&mut app), "a.rs is back in ./");
    assert!(root.join("a.rs").is_file() && !root.join("A/a.rs").exists());
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("a.rs")), "the open file follows");
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(root.join("a.rs")), "and the selection");
    assert!(app.last_move.is_none());
    assert_eq!(undo(&mut app), "nothing to undo", "one level only");
    assert!(root.join("a.rs").is_file());
    // F2 and Right rename a file, and a folder moves with what is in it.
    pick(&mut app, "z.toml");
    press(&mut app, KeyCode::F(2));
    ctrl(&mut app, 'a');
    type_text(&mut app, "y.toml");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(undo(&mut app), "z.toml is back in ./");
    assert!(root.join("z.toml").is_file() && !root.join("y.toml").exists());
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Right);
    ctrl(&mut app, 'a');
    type_text(&mut app, "b.rs");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("b.rs")));
    assert_eq!(undo(&mut app), "a.rs is back in ./");
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("a.rs")));
    cut(&mut app, "b");
    assert_eq!(paste(&mut app, Some("A")), "b moved to ./A");
    assert_eq!(undo(&mut app), "b is back in ./");
    assert!(root.join("b").is_dir() && !root.join("A/b").exists() && root.join("A/inner.md").is_file());
    // A later move replaces the record, so Ctrl-Z takes back only that one.
    cut(&mut app, "a.rs");
    paste(&mut app, Some("A"));
    cut(&mut app, "z.toml");
    paste(&mut app, Some("b"));
    assert_eq!(undo(&mut app), "z.toml is back in ./");
    assert_eq!(undo(&mut app), "nothing to undo");
    assert!(root.join("z.toml").is_file() && root.join("A/a.rs").is_file());
}

/// Opens `name` from the tree, types `text` at its start, saves it with Ctrl-S and goes back to the tree.
fn edit_and_save(app: &mut App, name: &str, text: &str) {
    open_file(app, name);
    type_text(app, text);
    ctrl(app, 's');
    assert!(until(app, |a| !a.busy() && a.doc.as_ref().is_some_and(|d| !d.buf.dirty())), "{}", msg(app));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
}

#[test]
fn a_save_by_frn_after_a_rename_or_a_move_keeps_ctrl_z() {
    use std::os::unix::fs::MetadataExt;
    let (root, mut app) = moving("undosaved");
    let ino = |path: PathBuf| fs::metadata(path).unwrap().ino();
    // F2 renames a.rs to b.rs, and a save writes a new file in place of b.rs.
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::F(2));
    ctrl(&mut app, 'a');
    type_text(&mut app, "b.rs");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && a.last_move.is_some()));
    let before = ino(root.join("b.rs"));
    edit_and_save(&mut app, "b.rs", "X");
    assert_ne!(ino(root.join("b.rs")), before, "the save replaced the file");
    assert_eq!(undo(&mut app), "a.rs is back in ./");
    assert_eq!((read(root.join("a.rs")), root.join("b.rs").exists()), ("Xfn main() {}\n".into(), false));
    // Ctrl-X and Ctrl-V move a.rs into A, and a save there replaces A/a.rs.
    cut(&mut app, "a.rs");
    assert_eq!(paste(&mut app, Some("A")), "a.rs moved to ./A");
    let before = ino(root.join("A/a.rs"));
    edit_and_save(&mut app, "a.rs", "Y");
    assert_ne!(ino(root.join("A/a.rs")), before, "the save replaced the file");
    assert_eq!(undo(&mut app), "a.rs is back in ./");
    assert_eq!((read(root.join("a.rs")), root.join("A/a.rs").exists()), ("XYfn main() {}\n".into(), false));
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("a.rs")), "the open file follows");
    // A save of another file leaves the record of the move alone.
    cut(&mut app, "a.rs");
    assert_eq!(paste(&mut app, Some("A")), "a.rs moved to ./A");
    edit_and_save(&mut app, "z.toml", "Z");
    assert_eq!(undo(&mut app), "a.rs is back in ./");
    assert!(root.join("a.rs").is_file() && read(root.join("z.toml")) == "Zx = 1\n");
}

#[test]
fn a_forced_overwrite_save_never_transfers_tree_undo_to_a_replacement() {
    use std::os::unix::fs::MetadataExt;
    for kind in ["hardlink", "replace", "missing"] {
        let (root, mut app) = moving(&format!("undoforce-{kind}"));
        let (a, b, aside, other) =
            (root.join("a.rs"), root.join("b.rs"), root.join("aside.rs"), root.join("other.txt"));
        // Rename a.rs -> b.rs, then open & edit b.rs.
        pick(&mut app, "a.rs");
        press(&mut app, KeyCode::F(2));
        ctrl(&mut app, 'a');
        type_text(&mut app, "b.rs");
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| !a.busy() && a.last_move.is_some()), "{kind}");
        open_file(&mut app, "b.rs");
        type_text(&mut app, "X");
        // Externally move b.rs aside and place a replacement (or leave it missing).
        fs::rename(&b, &aside).unwrap();
        let other_ino = match kind {
            "hardlink" => {
                fs::write(&other, "other\n").unwrap();
                fs::hard_link(&other, &b).unwrap();
                Some(fs::metadata(&other).unwrap().ino())
            }
            "replace" => {
                fs::write(&b, "unrelated\n").unwrap();
                None
            }
            _ => None,
        };
        // Ctrl-S prompts Overwrite; confirming S saves over b.rs without rekeying last_move.
        ctrl(&mut app, 's');
        assert!(until(&mut app, |a| !a.busy()), "{kind}");
        assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "{kind}: {:?}", app.prompt);
        confirm_prompt(&mut app, KeyCode::Char('s'));
        assert!(
            until(&mut app, |a| !a.busy() && a.doc.as_ref().is_some_and(|d| !d.buf.dirty())),
            "{kind}: {}",
            msg(&app)
        );
        assert_eq!(read(b.clone()), "Xfn main() {}\n", "{kind}");
        // Tree Ctrl-Z must refuse and must not move the replacement to a.rs.
        app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        let note = undo(&mut app);
        assert!(!a.exists() && b.is_file() && aside.is_file(), "{kind}: {note:?}");
        assert_eq!(read(aside), "fn main() {}\n", "{kind}");
        if let Some(ino) = other_ino {
            assert_eq!(fs::metadata(&b).unwrap().ino(), ino, "{kind}");
        }
    }
}

#[cfg(feature = "extras")]
#[test]
fn ctrl_z_takes_back_a_drag() {
    let (root, mut app) = moving("undodrag");
    draw_at(&mut app, 80, 24);
    drag(&mut app, (3, 3), &[(3, 2), (3, 1)]);
    release(&mut app, 3, 1);
    assert!(root.join("A/a.rs").is_file(), "{}", msg(&app));
    assert_eq!(undo(&mut app), "a.rs is back in ./");
    assert!(root.join("a.rs").is_file() && !root.join("A/a.rs").exists());
}

#[test]
fn ctrl_z_replaces_nothing_and_refuses_an_item_or_a_folder_that_changed() {
    let out = fixture("undoout").join("b");
    let (root, mut app) = moving("undorefuse");
    // Another file at the old name stays, and so does the moved one.
    cut(&mut app, "z.toml");
    paste(&mut app, Some("A"));
    fs::write(root.join("z.toml"), "other\n").unwrap();
    assert_eq!(
        undo(&mut app),
        format!("cannot move z.toml: z.toml already exists in {}", root.file_name().unwrap().display())
    );
    assert_eq!((read(root.join("z.toml")), read(root.join("A/z.toml"))), ("other\n".into(), "x = 1\n".into()));
    assert!(app.last_move.is_none(), "a refused undo drops the record");
    // A new file at the new path has another inode than the one that frn moved.
    cut(&mut app, "a.rs");
    paste(&mut app, Some("A"));
    fs::write(root.join("A/new"), "new\n").unwrap();
    fs::rename(root.join("A/new"), root.join("A/a.rs")).unwrap();
    assert_eq!(undo(&mut app), "frn did not move a.rs: it changed after frn listed it");
    assert!(!root.join("a.rs").exists() && read(root.join("A/a.rs")) == "new\n");
    // The folder that the item left became a link out of the root.
    pick(&mut app, "A");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| names(&a.tree).contains(&"inner.md")));
    cut(&mut app, "inner.md");
    paste(&mut app, Some("b"));
    assert!(root.join("b/inner.md").is_file());
    fs::rename(root.join("A"), root.join("A2")).unwrap();
    symlink(&out, root.join("A")).unwrap();
    assert_eq!(undo(&mut app), "frn did not move inner.md: it changed after frn listed it");
    assert!(root.join("b/inner.md").is_file() && !out.join("inner.md").exists() && !root.join("A2/inner.md").exists());
}

#[test]
fn the_record_goes_with_the_trash_and_another_root() {
    let (root, mut app) = moving("undogone");
    app.trash = Some(root.with_file_name("Trash"));
    cut(&mut app, "a.rs");
    paste(&mut app, Some("A"));
    pick(&mut app, "A");
    press(&mut app, KeyCode::Delete);
    confirm_prompt(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.last_move.is_none(), "{}", msg(&app));
    cut(&mut app, "z.toml");
    paste(&mut app, Some("b"));
    assert!(app.last_move.is_some());
    for to in [root.join("b"), root.clone()] {
        bar_type(&mut app, &plain_path(&to));
        press(&mut app, KeyCode::Enter);
        assert!(until(&mut app, |a| a.tree.root == to && !a.busy()));
    }
    assert_eq!(undo(&mut app), "nothing to undo");
    assert!(root.join("b/z.toml").is_file());
}

#[test]
fn a_late_rename_keeps_the_new_roots_undo_record() {
    let (root, mut app) = moving("undoroot");
    let held = root.join("a.rs");
    let _guard = Unhold(held.clone());
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::F(2));
    ctrl(&mut app, 'a');
    type_text(&mut app, "renamed.rs");
    hold(&held);
    press(&mut app, KeyCode::Enter);
    wait_at(&held);
    let to = root.join("A");
    bar_type(&mut app, &plain_path(&to));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.tree.root == to && !a.tree.busy() && a.root_resolved().is_some()));
    pick(&mut app, "inner.md");
    press(&mut app, KeyCode::F(2));
    ctrl(&mut app, 'a');
    type_text(&mut app, "new.md");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.last_move.is_some()));
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(undo(&mut app), "inner.md is back in ./");
    assert!(root.join("renamed.rs").is_file() && to.join("inner.md").is_file());
}

#[test]
fn a_late_undo_leaves_a_newer_move_to_undo() {
    let (root, mut app) = moving("undonewer");
    cut(&mut app, "a.rs");
    paste(&mut app, Some("A"));
    let held = root.join("A/a.rs");
    let _guard = Unhold(held.clone());
    hold(&held);
    ctrl(&mut app, 'z');
    wait_at(&held);
    cut(&mut app, "z.toml");
    pick(&mut app, "b");
    ctrl(&mut app, 'v');
    assert!(until(&mut app, |a| a.last_move.is_some()));
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(undo(&mut app), "z.toml is back in ./");
    assert!(root.join("a.rs").is_file() && root.join("z.toml").is_file());
}

#[test]
fn undo_preserves_an_unrelated_mark_and_active_filter() {
    let (root, mut app) = moving("undofilter");
    cut(&mut app, "a.rs");
    paste(&mut app, Some("A"));
    cut(&mut app, "z.toml");
    type_text(&mut app, "z.toml");
    wait_filter(&mut app.tree);
    assert_eq!(undo(&mut app), "a.rs is back in ./");
    assert_eq!(app.tree.filter, "z.toml");
    assert_eq!(marked(&app), Some(root.join("z.toml")));
    assert_eq!(app.tree.selected().map(|r| r.path()), marked(&app));
    assert!(root.join("a.rs").is_file());
}

#[test]
fn a_late_undo_keeps_a_selection_that_changed_while_it_ran() {
    let (root, mut app) = moving("undolate");
    cut(&mut app, "a.rs");
    paste(&mut app, Some("A"));
    let held = root.join("A/a.rs");
    hold(&held);
    ctrl(&mut app, 'z');
    wait_at(&held);
    pick(&mut app, "z.toml");
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy() && names(&a.tree).contains(&"a.rs")), "{:?}", names(&app.tree));
    assert!(root.join("a.rs").is_file());
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"));
    assert_eq!(msg(&app), format!("a.rs is back in {}", root.display()));
}
