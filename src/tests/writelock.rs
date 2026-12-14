//! Landlock on the threads that write, and the private folder of a save.
use super::*;
use crate::writelock::{abi, alone};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

/// True when the kernel can confine the writes. Before Linux 5.19, the checks of frn stand alone.
fn locks() -> bool {
    abi().is_ok_and(|n| n >= 2)
}

fn fifo(path: &Path) -> io::Result<()> {
    let name = crate::fsio::cstring(path)?;
    // SAFETY: `name` is a C string that lives to the end of the call.
    if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[test]
fn a_confined_thread_writes_only_below_its_folders_and_the_caller_keeps_its_rights() {
    let (root, out) = (fixture("lockroot"), fixture("lockout"));
    let dir = app::here(&root, true).unwrap();
    let bound = || fs::read_to_string("/proc/thread-self/status").unwrap().contains("NoNewPrivs:\t1");
    let before = bound();
    for links in [false, true].into_iter().filter(|_| locks()) {
        let (inside, link, special, outside) = alone(|own| {
            own.confine(&[&dir], links)?;
            let code = |got: io::Result<()>| got.err().and_then(|e| e.raw_os_error());
            let inside = [
                code(fs::write(root.join("A/new"), "new")),
                code(fs::rename(root.join("A/new"), root.join("new"))),
                code(fs::remove_file(root.join("new"))),
            ];
            let outside = [
                code(fs::write(out.join("new"), "new")),
                code(fs::write(out.join("a.rs"), "new")),
                code(fs::create_dir(out.join("dir"))),
                code(fs::remove_file(out.join("a.rs"))),
                code(fs::rename(out.join("a.rs"), root.join("taken"))),
            ];
            Ok((inside, code(symlink("to", root.join("link"))), code(fifo(&root.join("fifo"))), outside))
        })
        .unwrap();
        assert_eq!(inside, [None; 3], "links {links}");
        assert_eq!(link, (!links).then_some(libc::EACCES), "links {links}");
        assert_eq!(special, Some(libc::EACCES), "links {links}");
        assert_eq!(outside, [Some(libc::EACCES); 5], "links {links}");
    }
    assert_eq!(bound(), before, "the caller has no new limit");
    assert_eq!(fs::read_to_string(out.join("a.rs")).unwrap(), "fn main() {}\n");
    fs::write(out.join("new"), "new").unwrap();
    // Landlock takes no folder rule for a namespace file. The write must not run after that error.
    let ns = fs::File::open("/proc/self/ns/mnt").unwrap();
    let got = alone(|own| {
        own.confine(&[&ns], false)?;
        fs::write(root.join("never"), "")
    });
    assert_eq!(got.is_err_and(|e| e.to_string().contains("cannot confine the write with Landlock")), locks());
    assert_eq!(root.join("never").exists(), !locks());
}

#[test]
fn the_tree_actions_change_only_the_folder_that_frn_shows() {
    let (root, out) = (fixture("actroot"), fixture("actout"));
    fs::write(out.join("only.md"), "only\n").unwrap();
    symlink(&out, root.join("out")).unwrap();
    symlink("a.rs", root.join("link")).unwrap();
    fifo(&root.join("fifo")).unwrap();
    let (mut app, trash) = trash_app(&root);
    let rename = |app: &mut App, name: &str, to: &str| {
        pick(app, name);
        press(app, KeyCode::F(2));
        ctrl(app, 'a');
        type_text(app, to);
        press(app, KeyCode::Enter);
        assert!(until(app, |a| !a.busy()));
        let said = msg(app).to_string();
        press(app, KeyCode::Esc);
        said
    };
    let delete = |app: &mut App, name: &str| {
        pick(app, name);
        press(app, KeyCode::Delete);
        confirm_prompt(app, KeyCode::Enter);
        assert!(until(app, |a| !a.busy()));
        msg(app).to_string()
    };
    // A link is one of the items that frn moves, and a FIFO is not.
    rename(&mut app, "link", "moved");
    assert_eq!(fs::read_link(root.join("moved")).unwrap(), Path::new("a.rs"));
    delete(&mut app, "moved");
    assert_eq!(fs::read_link(trash.join("files/moved")).unwrap(), Path::new("a.rs"));
    assert!(rename(&mut app, "fifo", "pipe").contains("renames only files, folders and links"));
    assert!(root.join("fifo").exists());
    // A folder that a link shows in the tree is not in the root.
    let no = "is outside the folder that frn shows";
    pick(&mut app, "out");
    ctrl(&mut app, 'n');
    type_text(&mut app, "new.md");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(msg(&app).contains(no), "{}", msg(&app));
    press(&mut app, KeyCode::Esc);
    pick(&mut app, "out");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| a.tree.rows.iter().any(|r| r.name == "only.md")));
    let said = [rename(&mut app, "only.md", "new.md"), delete(&mut app, "only.md")];
    assert!(said.iter().all(|m| m.contains(no)), "{said:?}");
    assert!(out.join("only.md").is_file() && !out.join("new.md").exists());
}

#[test]
fn a_save_keeps_the_new_text_and_the_old_file_in_a_private_folder() {
    // With and without files that have no name, in a folder that gives its group to new items.
    for named in [false, true] {
        let root = fixture(&format!("stage{}", u8::from(named)));
        let file = root.join("f.md");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o3777)).unwrap();
        fs::write(&file, "old\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o664)).unwrap();
        if named {
            NO_NAMELESS.lock().unwrap().push(root.clone());
        }
        for (gate, text) in [(".frn-swap", "new\n"), (".frn-after", "old\n")] {
            fs::write(&file, "old\n").unwrap();
            let got = save::save_held(&file, gate, app::seen(&file).1, None, || {
                let held = staged(&root);
                assert_eq!(held.len(), 1);
                let at = root.join(&held[0]);
                let dir = fs::symlink_metadata(at.parent().unwrap()).unwrap();
                assert!(dir.is_dir() && dir.mode() & 0o777 == 0o700, "{:o}", dir.mode());
                assert_eq!(fs::read_to_string(at).unwrap(), text);
            });
            assert_eq!(save::note_of(got), None);
            assert_eq!(fs::read_to_string(&file).unwrap(), "new\n");
            assert_eq!(fs::metadata(&file).unwrap().mode() & 0o7777, 0o664);
            assert!(temp_files(&root).is_empty());
        }
    }
}

#[test]
fn a_save_that_cannot_remove_the_old_file_counts_only_when_it_is_still_there() {
    // SAFETY: `geteuid` only reads the id of this process.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let chmod = |dir: &Path, mode| fs::set_permissions(dir, fs::Permissions::from_mode(mode)).unwrap();
    for case in ["kept", "written", "moved"] {
        let root = fixture(&format!("left{case}"));
        let (file, left) = (root.join("f.md"), root.join(".frn-left"));
        fs::write(&file, "old\n").unwrap();
        hold(&left);
        let _unhold = Unhold(left.clone());
        let (dir, gate) = (root.clone(), left.clone());
        let other = spawned(move || {
            wait_at(&gate);
            let old = dir.join(&staged(&dir)[0]);
            match case {
                "written" => fs::write(&old, "late\n").unwrap(),
                "moved" => fs::rename(old.parent().unwrap(), dir.join("away")).unwrap(),
                _ => {}
            }
            release(&gate);
        });
        let got = save::save_held(&file, ".frn-after", app::seen(&file).1, None, || {
            chmod(&root.join(&temp_files(&root)[0]), 0o500);
        });
        within(&other);
        assert_eq!(fs::read_to_string(&file).unwrap(), "new\n", "{case}");
        let at = if case == "moved" { "away".to_string() } else { temp_files(&root).remove(0) };
        let want = if case == "written" { "late\n" } else { "old\n" };
        assert_eq!(fs::read_to_string(root.join(&at).join("s")).unwrap(), want, "{case}");
        match (case, got) {
            ("kept", got) => {
                let note = save::note_of(got).unwrap_or_default();
                let said = format!("f.md saved, but frn did not remove the old file {}/s", root.join(&at).display());
                assert!(note.starts_with(&said), "{note}");
            }
            (_, got) => {
                let e = got.map(|_| ()).unwrap_err().to_string();
                assert!(e.starts_with("f.md has the new text, but frn cannot confirm its temporary folder"), "{e}");
            }
        }
        chmod(&root.join(&at), 0o700);
    }
}

#[test]
fn a_link_that_takes_the_name_at_the_last_moment_stays_and_frn_asks_again() {
    let root = fixture("latelink");
    let file = root.join("f.md");
    fs::write(&file, "old\n").unwrap();
    let got = save::save_held(&file, ".frn-commit", app::seen(&file).1, None, || {
        fs::remove_file(&file).unwrap();
        symlink("a.rs", &file).unwrap();
    });
    if locks() {
        assert!(matches!(got, Ok(Err(_))), "{got:?}");
        assert_eq!(fs::read_link(&file).unwrap(), Path::new("a.rs"));
    }
    assert_eq!(fs::read_to_string(root.join("a.rs")).unwrap(), "fn main() {}\n");
    assert!(temp_files(&root).is_empty());
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap()
}

/// Saves `new` to the file `old`, which frn just looked at.
fn save_new(file: &Path) -> io::Result<app::Wrote> {
    app::write_file(file, "new\n", app::seen(file).1, None)
}

#[test]
fn a_save_that_stops_removes_only_the_file_that_it_put_in_its_folder() {
    for named in [false, true] {
        let root = fixture(&format!("theirs{}", u8::from(named)));
        let file = root.join("f.md");
        fs::write(&file, "old\n").unwrap();
        if named {
            NO_NAMELESS.lock().unwrap().push(root.clone());
        }
        // The save made `s` and then finds a change of the file: `s` goes.
        let got = save::save_held(&file, ".frn-look", app::seen(&file).1, None, || {
            assert_eq!(read(root.join(&staged(&root)[0])), "new\n");
            fs::write(&file, "more\n").unwrap();
        });
        assert!(matches!(got, Ok(Err(_))), "{got:?}");
        assert!(temp_files(&root).is_empty());
        // Another program made `s` first: it stays.
        on("stage", &root, |stage| fs::write(stage.join("s"), "theirs\n").unwrap());
        assert_eq!(save_new(&file).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(read(root.join(&staged(&root)[0])), "theirs\n");
        assert_eq!(read(&file), "more\n");
    }
}

#[test]
fn a_save_changes_and_removes_its_folder_only_where_no_other_user_can_swap_it() {
    for (above, guarded) in
        [(0o755, true), (0o2755, true), (0o3777, true), (0o775, false), (0o777, false), (0o2777, false)]
    {
        for made in [0o700, 0o755] {
            let root = fixture(&format!("swap{above:o}x{made:o}"));
            let file = root.join("f.md");
            fs::write(&file, "old\n").unwrap();
            chmod(&root, above);
            on("stage", &root, move |stage| chmod(stage, made));
            let case = format!("{above:o} {made:o}");
            if !guarded && made != 0o700 {
                let e = save_new(&file).unwrap_err().to_string();
                assert!(e.contains("cannot make a private folder"), "{case}: {e}");
                assert_eq!(read(&file), "old\n", "{case}");
                assert_eq!(mode(&root.join(&temp_files(&root)[0])), made, "{case}");
                continue;
            }
            let got = save::save_held(&file, ".frn-swap", app::seen(&file).1, None, || {
                assert_eq!(mode(&root.join(&temp_files(&root)[0])) & 0o777, 0o700, "{case}");
            });
            assert_eq!(save::note_of(got), None, "{case}");
            assert_eq!(read(&file), "new\n", "{case}");
            // The folder stays where another user can swap it, and it is empty.
            let left = temp_files(&root);
            assert_eq!(left.len(), usize::from(!guarded), "{case}");
            assert!(left.iter().all(|d| fs::read_dir(root.join(d)).unwrap().count() == 0), "{case}");
        }
    }
    // Another folder of the user takes the name before frn opens it. frn changes nothing in it.
    for theirs in [0o700, 0o755] {
        let root = fixture(&format!("swapped{theirs:o}"));
        let (file, mine) = (root.join("f.md"), root.join("mine"));
        fs::write(&file, "old\n").unwrap();
        fs::create_dir(&mine).unwrap();
        fs::write(mine.join("s"), "mine\n").unwrap();
        chmod(&mine, theirs);
        chmod(&root, 0o777);
        on("stage", &root, move |stage| {
            fs::rename(stage, stage.with_file_name("away")).unwrap();
            fs::rename(&mine, stage).unwrap();
        });
        assert!(save_new(&file).is_err());
        let at = root.join(&temp_files(&root)[0]);
        assert_eq!((mode(&at), read(at.join("s")), read(&file)), (theirs, "mine\n".into(), "old\n".into()));
    }
}

#[test]
fn a_file_system_that_keeps_its_modes_takes_a_save_only_in_a_private_folder() {
    // FAT refuses a change of the mode, and with `quiet` it takes the change and keeps the mode.
    for (code, made) in [(libc::EPERM, 0o755), (0, 0o755), (libc::EPERM, 0o711), (libc::EPERM, 0o700), (0, 0o700)] {
        let root = fixture(&format!("fixed{code}x{made:o}"));
        let file = root.join("f.md");
        fs::write(&file, "old\n").unwrap();
        on("stage", &root, move |stage| {
            chmod(stage, made);
            FIXED.lock().unwrap().push((stage.to_path_buf(), code));
        });
        let got = save_new(&file);
        if made == 0o700 {
            assert_eq!(save::note_of(got), None);
            assert_eq!(read(&file), "new\n");
        } else {
            let e = got.unwrap_err().to_string();
            assert!(e.contains("cannot make a private folder"), "{e}");
            assert_eq!(read(&file), "old\n");
        }
        assert!(temp_files(&root).is_empty(), "{code} {made:o}");
    }
}

#[test]
fn a_write_in_place_starts_only_when_the_copy_and_its_names_are_on_the_disk() {
    for bad in ["", "stage", "place"] {
        let root = fixture(&format!("copysync{bad}"));
        let (file, other) = (root.join("f.md"), root.join("g.md"));
        fs::write(&file, "old\n").unwrap();
        fs::hard_link(&file, &other).unwrap();
        let before = fs::metadata(&file).unwrap();
        match bad {
            "stage" => on("stage", &root, |stage| BAD_SYNC.lock().unwrap().push(stage.to_path_buf())),
            "place" => BAD_SYNC.lock().unwrap().push(root.clone()),
            _ => {}
        }
        let got = save_new(&file);
        let after = fs::metadata(&other).unwrap();
        assert_eq!((after.ino(), after.nlink()), (before.ino(), 2), "{bad}");
        if bad.is_empty() {
            assert_eq!(save::note_of(got), None);
            assert_eq!(read(&other), "new\n");
        } else {
            let e = got.unwrap_err().to_string();
            assert!(e.starts_with("frn did not write the file, because it cannot sync the copy of the text"), "{e}");
            assert_eq!(read(&other), "old\n", "{bad}");
            assert_eq!((after.mtime_nsec(), after.ctime_nsec()), (before.mtime_nsec(), before.ctime_nsec()), "{bad}");
        }
        assert!(temp_files(&root).is_empty(), "{bad}");
    }
}

/// Another program moves the folder of the save in `root`, or puts its own folder or copy there.
fn take_copy(root: &Path, case: &str) {
    let stage = root.join(&temp_files(root)[0]);
    if case.starts_with("stage") {
        fs::rename(&stage, root.join("away")).unwrap();
    }
    if case == "stage swapped" {
        fs::create_dir(&stage).unwrap();
    }
    if case.ends_with("swapped") {
        fs::write(stage.join("new"), "theirs\n").unwrap();
        fs::rename(stage.join("new"), stage.join("s")).unwrap();
    }
}

#[test]
fn a_write_in_place_needs_a_copy_at_a_path_that_no_other_user_can_change() {
    let moved = "frn did not write the file, because another program moved the copy of the text";
    let shared = "frn did not write the file in place, because other users can change the names in its folder";
    for (case, above, want) in [
        ("stage moved", 0o755, moved),
        ("stage swapped", 0o755, moved),
        ("copy swapped", 0o755, moved),
        ("", 0o775, shared),
        ("", 0o777, shared),
        ("", 0o2777, shared),
        ("", 0o755, ""),
        ("", 0o3777, ""),
    ] {
        let root = fixture(&format!("copypath{above:o}{}", case.replace(' ', "")));
        let (file, other) = (root.join("f.md"), root.join("g.md"));
        fs::write(&file, "old\n").unwrap();
        fs::hard_link(&file, &other).unwrap();
        chmod(&root, above);
        let before = state(&file);
        let got = save::save_held(&file, ".frn-swap", app::seen(&file).1, None, || {
            if !case.is_empty() {
                take_copy(&root, case);
            }
        });
        if want.is_empty() {
            assert_eq!(save::note_of(got), None);
            assert_eq!((read(&other), temp_files(&root).len()), ("new\n".into(), 0));
            continue;
        }
        assert_eq!(got.unwrap_err().to_string(), want, "{case} {above:o}");
        assert!(state(&file) == before, "{case} {above:o}: the file changed");
        // frn removes only its own copy, also from a folder that moved.
        let left: Vec<_> = staged(&root).iter().filter_map(|s| fs::read_to_string(root.join(s)).ok()).collect();
        assert_eq!(left, vec!["theirs\n"; usize::from(case.ends_with("swapped"))], "{case} {above:o}");
        assert!(!root.join("away/s").exists(), "{case} {above:o}");
    }
}

#[test]
fn a_write_in_place_that_fails_names_only_a_copy_that_is_there() {
    for case in ["", "stage moved", "stage swapped", "copy swapped"] {
        let root = fixture(&format!("copyname{}", case.replace(' ', "")));
        let file = root.join("f.md");
        fs::write(&file, "old\n").unwrap();
        fs::hard_link(&file, root.join("g.md")).unwrap();
        let mut name = String::new();
        let got = save::save_held(&file, ".frn-in-place", app::seen(&file).1, None, || {
            name = staged(&root).remove(0);
            if !case.is_empty() {
                take_copy(&root, case);
            }
            // The save then fails after its write, because another file has the name.
            fs::rename(&file, root.join("moved.md")).unwrap();
            fs::write(&file, "other\n").unwrap();
        });
        let copy = match case {
            "" => format!("the editor text is in the temporary file {}", root.join(&name).display()),
            _ => "frn cannot confirm its temporary file".to_string(),
        };
        let start = "another program replaced the file during the write. The file can be partly written, and ";
        assert_eq!(got.unwrap_err().to_string(), format!("{start}{copy}"), "{case}");
        if case.is_empty() {
            assert_eq!(read(root.join(&name)), "new\n");
        }
    }
}

#[test]
fn an_empty_folder_that_must_stay_does_not_stop_what_comes_after_the_save() {
    // In a shared folder, the folder of the save stays, and the quit, the open or the next save goes on. In a folder that
    // only the user can change, the removal fails when another program put a file there, and the note stops all three.
    for (above, goes_on) in [(0o775, true), (0o755, false)] {
        for next in ["quit", "open", "save"] {
            let root = fixture(&format!("after{next}{above:o}"));
            let (file, gate) = (root.join("a.rs"), root.join(".frn-after"));
            chmod(&root, above);
            let mut app = App::new(root.clone());
            open_file(&mut app, "a.rs");
            type_text(&mut app, "x");
            hold(&gate);
            let _unhold = Unhold(gate.clone());
            let dir = root.clone();
            let open_gate = move || {
                wait_at(&gate);
                if !goes_on {
                    fs::write(dir.join(&temp_files(&dir)[0]).join("theirs"), "").unwrap();
                }
                release(&gate);
            };
            match next {
                "quit" => ctrl(&mut app, 'q'),
                "open" => {
                    app.focus = Focus::Tree;
                    pick(&mut app, "z.toml");
                    press(&mut app, KeyCode::Enter);
                }
                _ => ctrl(&mut app, 's'),
            }
            if next == "save" {
                // The second save waits for the first one, which is at the gate.
                type_text(&mut app, "y");
                ctrl(&mut app, 's');
                open_gate();
            } else {
                assert!(matches!(app.prompt, Some(Prompt::Unsaved(_))), "{next}: {:?}", app.prompt);
                let gate = spawned(open_gate);
                confirm_prompt(&mut app, KeyCode::Char('s'));
                within(&gate);
            }
            assert!(until(&mut app, |a| !a.busy()));
            let case = format!("{next} {above:o}: {:?}", app.msg);
            let twice = next == "save" && goes_on;
            let doc = app.doc.as_ref().unwrap();
            assert_eq!(read(&file), if twice { "xyfn main() {}\n" } else { "xfn main() {}\n" }, "{case}");
            assert_eq!(app.quit, next == "quit" && goes_on, "{case}");
            assert_eq!(doc.path.ends_with("z.toml"), next == "open" && goes_on, "{case}");
            assert_eq!(doc.buf.dirty(), next == "save" && !goes_on, "{case}");
            assert_eq!(temp_files(&root).len(), 1 + usize::from(twice), "{case}");
            let note = app.msg.as_ref().is_some_and(|m| m.1 == Tone::Bad && m.0.contains("the temporary folder"));
            assert_eq!(note, !goes_on, "{case}");
        }
    }
}

/// The error of each change that this thread tries in `dir`: a new file, a new folder, a write to a file, a truncation
/// by path (ABI 3), a removal, a new link and a new FIFO. `ready` made the files that it needs.
fn rights(dir: &Path) -> [Option<i32>; 7] {
    let code = |got: io::Result<()>| got.err().and_then(|e| e.raw_os_error());
    let [new, sub, keep, gone, link, pipe] =
        ["p-new", "p-sub", "p-keep", "p-gone", "p-link", "p-fifo"].map(|n| dir.join(n));
    let name = crate::fsio::cstring(&keep).unwrap();
    let got = [
        code(fs::write(&new, "")),
        code(fs::create_dir(&sub)),
        code(fs::OpenOptions::new().write(true).open(&keep).map(drop)),
        // SAFETY: `name` is a C string that lives to the end of the call.
        code(if unsafe { libc::truncate(name.as_ptr(), 2) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }),
        code(fs::remove_file(&gone)),
        code(symlink("to", &link)),
        code(fifo(&pipe)),
    ];
    let _ = (fs::remove_file(new), fs::remove_dir(sub), fs::remove_file(link), fs::remove_file(pipe));
    if got[4].is_none() {
        // The next thread of the same action tries it again.
        fs::write(gone, "gone").unwrap();
    }
    got
}

fn ready(dir: &Path) {
    fs::write(dir.join("p-keep"), "keep").unwrap();
    fs::write(dir.join("p-gone"), "gone").unwrap();
}

/// A folder `top` with the folders that the actions use, and an app that shows `top/root`.
fn scopes(name: &str) -> (PathBuf, App) {
    let top = fixture(name);
    for dir in ["root", "root/A", "data", "ext", "ext/deep", "other"] {
        fs::create_dir(top.join(dir)).unwrap();
        chmod(&top.join(dir), 0o755);
    }
    for file in ["root/a.rs", "root/d.md", "root/m.md", "root/s.md", "ext/deep/t.md"] {
        fs::write(top.join(file), "old\n").unwrap();
    }
    symlink(top.join("ext/deep/t.md"), top.join("root/link.md")).unwrap();
    let mut app = App::new(top.join("root"));
    app.trash = Some(top.join("data/Trash"));
    assert!(until(&mut app, |a| !a.busy() && a.root_resolved().is_some()));
    (top, app)
}

/// Does one action in the folder that `app` shows, waits for it, and gives the message.
fn act(app: &mut App, what: &str) -> String {
    app.focus = Focus::Tree;
    match what {
        "create" => {
            pick(app, "s.md");
            ctrl(app, 'n');
            type_text(app, "new.md");
            press(app, KeyCode::Enter);
        }
        "rename" => {
            pick(app, "a.rs");
            press(app, KeyCode::F(2));
            ctrl(app, 'a');
            type_text(app, "b.rs");
            press(app, KeyCode::Enter);
        }
        "move" => {
            pick(app, "m.md");
            ctrl(app, 'x');
            pick(app, "A");
            ctrl(app, 'v');
        }
        "undo" => ctrl(app, 'z'),
        "duplicate" => {
            pick(app, "s.md");
            ctrl(app, 'd');
        }
        "delete" => {
            pick(app, "d.md");
            press(app, KeyCode::Delete);
            confirm_prompt(app, KeyCode::Enter);
        }
        file => {
            open_file(app, file);
            type_text(app, "A");
            ctrl(app, 's');
            if file == "link.md" {
                confirm_prompt(app, KeyCode::Char('s'));
            }
        }
    }
    assert!(until(app, |a| !a.busy()), "{what}");
    let said = msg(app).to_string();
    if app.naming.is_some() {
        press(app, KeyCode::Esc);
    }
    said
}

/// The step of a thread, the folder of that step, the folders that the thread can change, and if it can make links.
type Scope = (&'static str, &'static str, &'static [&'static str], bool);

#[test]
fn each_action_writes_on_a_thread_that_can_change_only_its_folders() {
    let Ok(abi @ 2..) = abi() else { return eprintln!("no Landlock ABI 2: the test does not apply") };
    eprintln!("Checking write scopes with Landlock ABI {abi}");
    let (top, mut app) = scopes("scopes");
    let bin = top.join("data/Trash");
    fs::create_dir(&bin).unwrap();
    chmod(&bin, 0o700);
    let all = ["", "root", "root/A", "data", "data/Trash", "ext", "ext/deep", "other"];
    let cases: [(&str, &[Scope]); 8] = [
        ("create", &[("create", "root", &["root", "root/A"], false)]),
        ("rename", &[("rename", "root", &["root", "root/A"], true)]),
        ("move", &[("rename", "root", &["root", "root/A"], true)]),
        // Ctrl-Z moves m.md back with the thread of a move.
        ("undo", &[("rename", "root", &["root", "root/A"], true)]),
        ("duplicate", &[("duplicate", "root", &["root", "root/A"], false)]),
        (
            "delete",
            &[
                ("trash setup", "root", &["data", "data/Trash"], false),
                ("trash move", "root", &["root", "root/A", "data/Trash"], true),
            ],
        ),
        ("s.md", &[("save", "root", &["root", "root/A"], false)]),
        ("link.md", &[("save", "ext", &["ext/deep"], false)]),
    ];
    for (what, steps) in cases {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        for (step, dir, ..) in steps {
            let (seen, dirs) = (seen.clone(), all.map(|d| top.join(d)));
            on(step, &top.join(dir), move |_| {
                seen.lock().unwrap().push((*step, dirs.each_ref().map(|d| rights(d))));
            });
        }
        all.iter().for_each(|d| ready(&top.join(d)));
        let said = act(&mut app, what);
        JOBS.lock().unwrap().retain(|j| !j.1.starts_with(&top));
        let seen = std::mem::take(&mut *seen.lock().unwrap());
        assert_eq!(seen.len(), steps.len(), "{what}: {said}");
        for ((step, _, can, links), (at, got)) in steps.iter().zip(seen) {
            assert_eq!(*step, at);
            for (dir, got) in all.iter().zip(got) {
                let no = Some(libc::EACCES);
                let cut = if abi >= 3 { no } else { None };
                let want = match can.contains(dir) {
                    true => [None, None, None, None, None, if *links { None } else { no }, no],
                    false => [no, no, no, cut, no, no, no],
                };
                assert_eq!(got, want, "{what}, {step}, in {dir:?}");
            }
        }
        assert_eq!(read(top.join("other/p-keep")).len(), if abi >= 3 { 4 } else { 2 }, "{what}");
    }
    let root = top.join("root");
    assert!(root.join("new.md").is_file() && root.join("b.rs").is_file() && bin.join("files/d.md").is_file());
    assert!(root.join("m.md").is_file() && !root.join("A/m.md").exists() && read(root.join("s copy.md")) == "old\n");
    assert_eq!((read(root.join("s.md")), read(top.join("ext/deep/t.md"))), ("Aold\n".into(), "Aold\n".into()));

    // The thread of the keys and the threads that frn uses again have no limit: the next root takes each action.
    let other = top.join("other");
    for file in ["a.rs", "d.md", "s.md"] {
        fs::write(other.join(file), "old\n").unwrap();
    }
    app.focus = Focus::Tree;
    ctrl(&mut app, 'l');
    ctrl(&mut app, 'a');
    type_text(&mut app, &plain_path(&other));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.tree.root == other && !a.busy() && a.root_resolved().is_some()));
    for what in ["create", "rename", "delete", "s.md"] {
        act(&mut app, what);
    }
    assert!(other.join("new.md").is_file() && other.join("b.rs").is_file() && bin.join("files/d.md.2").is_file());
    assert_eq!(read(other.join("s.md")), "Aold\n");
    let jobs: Vec<_> = (0..8)
        .map(|n| {
            let ((tx, rx), dir) = (std::sync::mpsc::channel(), top.join(format!("job{n}")));
            fs::create_dir(&dir).unwrap();
            ready(&dir);
            assert!(crate::slow::spawn(&dir.clone(), move || tx.send(rights(&dir)).unwrap()));
            rx
        })
        .collect();
    jobs.iter().for_each(|job| assert_eq!(within(job), [None; 7]));
    ready(&top);
    assert_eq!(rights(&top), [None; 7]);
}

/// Each item below `dir` with its inode number, mode, times and text. A name that came and went changes the times of its
/// folder.
fn state(dir: &Path) -> Vec<(PathBuf, [i64; 5], String)> {
    let m = fs::symlink_metadata(dir).unwrap();
    let facts = [m.ino() as i64, m.mode().into(), m.mtime(), m.mtime_nsec(), m.ctime_nsec()];
    let mut all = vec![(dir.to_path_buf(), facts, if m.is_file() { read(dir) } else { String::new() })];
    if m.is_dir() {
        let mut names: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
        names.sort();
        all.extend(names.iter().flat_map(|p| state(p)));
    }
    all
}

#[test]
fn an_old_kernel_writes_with_no_landlock_and_another_error_stops_each_write() {
    let actions = ["create", "rename", "move", "duplicate", "delete", "s.md", "link.md"];
    // Linux 5.13 to 5.18, a kernel with no Landlock, and one that has it off.
    for (n, abi) in [Ok(1), Err(libc::ENOSYS), Err(libc::EOPNOTSUPP)].into_iter().enumerate() {
        let (top, mut app) = scopes(&format!("nolock{n}"));
        LANDLOCK.lock().unwrap().push((top.clone(), "abi", abi));
        let (seen, other) = (std::sync::Arc::new(std::sync::Mutex::new(Vec::new())), top.join("other"));
        for (step, dir) in [
            ("create", "root"),
            ("rename", "root"),
            ("duplicate", "root"),
            ("trash setup", "root"),
            ("trash move", "root"),
            ("save", ""),
        ] {
            let (seen, other) = (seen.clone(), other.clone());
            on(step, &top.join(dir), move |_| {
                ready(&other);
                seen.lock().unwrap().push(rights(&other));
            });
        }
        let said = actions.map(|what| act(&mut app, what));
        let root = top.join("root");
        assert!(root.join("new.md").is_file() && root.join("b.rs").is_file(), "{abi:?}: {said:?}");
        assert!(root.join("A/m.md").is_file() && root.join("s copy.md").is_file(), "{abi:?}: {said:?}");
        assert!(top.join("data/Trash/files/d.md").is_file() && !root.join("d.md").exists(), "{abi:?}: {said:?}");
        assert_eq!([read(root.join("s.md")), read(top.join("ext/deep/t.md"))], ["Aold\n"; 2], "{abi:?}: {said:?}");
        assert_eq!(*seen.lock().unwrap(), [[None; 7]; 8], "{abi:?}: no thread has a limit");
    }
    if !locks() {
        return;
    }
    let faults = [("abi", libc::EPERM), ("ruleset", libc::EMFILE), ("allow", libc::EBADFD), ("restrict", libc::EPERM)];
    let no = "frn cannot confine the write with Landlock: ";
    for (call, code) in faults {
        let (top, mut app) = scopes(&format!("nolock{call}"));
        LANDLOCK.lock().unwrap().push((top.clone(), call, Err(code)));
        let before = state(&top);
        for what in actions {
            let said = act(&mut app, what);
            let want = format!("{no}{}", io::Error::from_raw_os_error(code));
            assert!(said.contains(&want), "{call}, {what}: {said}");
            assert!(state(&top) == before, "{call}, {what}: something changed");
            if what.ends_with(".md") {
                assert!(app.doc.as_ref().is_some_and(|d| d.buf.dirty()), "{call}, {what}: the edit is not saved");
                app.doc = None;
            }
        }
        // The second thread of a delete: the Trash is there, with no record, and the item stays.
        let (top, mut app) = scopes(&format!("nomove{call}"));
        LANDLOCK.lock().unwrap().push((top.join("root"), call, Err(code)));
        let before = state(&top.join("root"));
        assert!(act(&mut app, "delete").contains(no), "{call}");
        assert!(state(&top.join("root")) == before, "{call}: something changed");
        for dir in ["files", "info"] {
            assert_eq!(fs::read_dir(top.join("data/Trash").join(dir)).unwrap().count(), 0, "{call}, {dir}");
        }
    }
}
