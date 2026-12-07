//! The Trash: what can go there, which folders frn trusts for it, and what stays after an error.
use super::*;
use crate::trash::{ROOT, can_make, put_in, record, trusted};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

fn why(path: &Path, trash: &Path) -> String {
    put_in(path, trash).unwrap_err().to_string()
}

/// Root can read and change each folder, so a test of a refusal does not apply.
fn is_root() -> bool {
    // SAFETY: `geteuid` only reads the id of this process.
    unsafe { libc::geteuid() == 0 }
}

/// Gives a folder mode 700 at the end of a test, also when an assertion fails, so the test can remove what is in it.
struct Open(PathBuf);

impl Drop for Open {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
    }
}

/// Ends the sync errors of a folder at the end of a test, also when an assertion fails.
struct BadSync(PathBuf);

impl BadSync {
    fn new(dir: &Path) -> BadSync {
        BAD_SYNC.lock().unwrap().push(dir.to_path_buf());
        BadSync(dir.to_path_buf())
    }
}

impl Drop for BadSync {
    fn drop(&mut self) {
        BAD_SYNC.lock().unwrap().retain(|p| *p != self.0);
    }
}

#[test]
fn an_item_that_holds_the_trash_or_is_in_it_stays() {
    let root = fixture("trashoverlap");
    let trash = root.join("b/share/Trash");
    // The Trash is not there yet, and frn makes nothing for an item that it refuses.
    for dir in [root.join("b"), root.clone()] {
        assert!(why(&dir, &trash).contains("is inside this folder"), "{dir:?}");
    }
    assert!(!root.join("b/share").exists());
    put_in(&root.join("a.rs"), &trash).unwrap();
    for dir in [root.join("b"), root.join("b/share"), trash.clone()] {
        assert!(why(&dir, &trash).contains("is inside this folder"), "{dir:?}");
    }
    for item in ["files", "info", "files/a.rs", "info/a.rs.trashinfo"] {
        assert!(why(&trash.join(item), &trash).contains("in the Trash already"), "{item}");
        assert!(trash.join(item).exists());
    }
    // A path with another spelling names the same folder.
    assert!(why(&root.join("b/share/Trash/info"), &root.join("b/./share//Trash")).contains("already"));
    assert!(why(&root.join("z.toml"), &root.join("A/../Trash")).contains("`..`"));
}

#[test]
fn a_link_to_the_trash_stays_and_another_broken_link_can_go() {
    let root = fixture("trashlinks");
    let (trash, l) = (root.join("b/Trash"), root.join("l"));
    symlink(root.join("A"), root.join("dir")).unwrap();
    symlink("gone", root.join("chain")).unwrap();
    symlink("loop", root.join("loop")).unwrap();
    let full = |p: &str| root.join(p).display().to_string();
    let try_link = |to: &str| {
        let _ = fs::remove_file(&l);
        symlink(to, &l).unwrap();
        put_in(&l, &trash).map_err(|e| e.to_string())
    };
    let check = |made: bool| {
        let leads = ["b", ".", "/", "b/Trash", "b/Trash/info/x", "A/../b/Trash", &full("b/Trash/files"), &full("b")];
        for to in leads {
            assert!(try_link(to).unwrap_err().contains("this link leads to the Trash"), "{to}");
        }
        // `..` after a link, a missing name or a file, and a loop: frn cannot tell where the link leads.
        let dark = ["dir/../gone/Trash", "gone/../b/Trash/x", "a.rs/../b/gone", "a.rs/gone", "loop"];
        for to in dark {
            assert!(try_link(to).unwrap_err().contains("cannot tell"), "{to}");
        }
        assert!(l.is_symlink());
        assert_eq!(trash.exists(), made, "frn makes no Trash for an item that it refuses");
    };
    check(false);
    let fine = ["gone", "a.rs", "A/../gone", "../gone/x", "dir/gone", "dir", "chain", "/usr/gone", &full("bb/Trash")];
    for to in fine {
        try_link(to).unwrap_or_else(|e| panic!("{to}: {e}"));
        assert!(!l.is_symlink(), "{to}");
    }
    assert_eq!(fs::read_dir(trash.join("files")).unwrap().count(), fine.len());
    assert_eq!(fs::read_link(trash.join("files/l.3")).unwrap(), Path::new("A/../gone"), "the link itself moved");
    check(true);
}

#[test]
fn only_files_folders_and_links_go_to_the_trash() {
    let root = fixture("trashkinds");
    let (fifo, socket, trash) = (root.join("fifo"), root.join("socket"), root.join("b/Trash"));
    let name = crate::fsio::cstring(&fifo).unwrap();
    // SAFETY: `name` is a C string that lives to the end of the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let _socket = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    for item in [&fifo, &socket] {
        assert!(why(item, &trash).contains("only files, folders and links"), "{item:?}");
        assert!(item.exists());
    }
    assert!(!trash.exists());
}

#[test]
fn frn_uses_the_trash_only_below_folders_that_other_users_cannot_change() {
    let (me, root_id, other) = (1000, 0, 1001);
    for mode in [0o700, 0o750, 0o755, 0o111, 0o2755, 0o1775, 0o1777, 0o3777] {
        assert!(trusted(me, mode, me, root_id) && trusted(root_id, mode, me, root_id), "{mode:o}");
        assert!(!trusted(other, mode, me, root_id), "another user owns it: {mode:o}");
    }
    for mode in [0o775, 0o757, 0o777, 0o720, 0o2775] {
        assert!(!trusted(me, mode, me, root_id) && !trusted(root_id, mode, me, root_id), "{mode:o}");
    }

    let root = fixture("trashabove");
    let (above, share) = (root.join("b"), root.join("b/share"));
    let trash = share.join("Trash");
    for mode in [0o775, 0o757, 0o2775] {
        chmod(&above, mode);
        let e = why(&root.join("a.rs"), &trash);
        assert!(e.contains(&format!("b (mode {mode:o})")), "{e}");
        assert!(!share.exists() && root.join("a.rs").is_file());
    }
    // A link on the way leads to a place that frn did not check.
    chmod(&above, 0o700);
    symlink(root.join("A"), &share).unwrap();
    assert!(why(&root.join("a.rs"), &trash).contains("is a link"));
    assert!(!root.join("A/Trash").exists());
    fs::remove_file(&share).unwrap();
    chmod(&above, 0o1777);
    put_in(&root.join("a.rs"), &trash).unwrap();
    assert_eq!((mode(&above), mode(&share), mode(&trash)), (0o1777, 0o700, 0o700), "frn changes only its own folders");
    // The user can search this folder but not list or change it, and the folders below it are there.
    chmod(&above, 0o111);
    let got = put_in(&root.join("z.toml"), &trash);
    chmod(&above, 0o700);
    got.unwrap();
    assert!(trash.join("files/z.toml").is_file());
}

#[test]
fn each_trash_folder_gets_mode_700_also_from_mode_000() {
    let root = fixture("trashmodes");
    let trash = root.join("Trash");
    let dirs = [trash.join("files"), trash.join("info"), trash.clone()];
    for (n, bad) in [0o000, 0o2700, 0o1700, 0o300, 0o777].into_iter().enumerate() {
        dirs.iter().for_each(|d| fs::create_dir_all(d).unwrap());
        dirs.iter().for_each(|d| chmod(d, bad));
        let item = root.join(format!("item{n}"));
        fs::write(&item, "x").unwrap();
        put_in(&item, &trash).unwrap_or_else(|e| panic!("{bad:o}: {e}"));
        dirs.iter().rev().for_each(|d| assert_eq!(mode(d), 0o700, "{d:?} from {bad:o}"));
        assert_eq!(mode(&trash.join(format!("info/item{n}.trashinfo"))), 0o600);
    }
    // The folders that frn makes below a set-group-id folder do not keep that bit.
    let shared = root.join("b");
    chmod(&shared, 0o2755);
    put_in(&root.join("a.rs"), &shared.join("new/Trash")).unwrap();
    for dir in ["new", "new/Trash", "new/Trash/files", "new/Trash/info"] {
        assert_eq!(mode(&shared.join(dir)), 0o700, "{dir}");
    }
}

#[test]
fn the_item_stays_until_each_trash_folder_is_on_the_disk() {
    let root = fixture("trashsync");
    let (above, file) = (root.join("b"), root.join("a.rs"));
    let trash = above.join("share/Trash");
    // frn can make a name in a folder of mode 300 but cannot sync it, so each try fails.
    chmod(&above, 0o300);
    for _ in 0..2 {
        if !is_root() {
            assert!(why(&file, &trash).contains("cannot sync"));
            assert!(file.is_file() && fs::metadata(above.join("share")).is_err());
        }
    }
    chmod(&above, 0o700);
    // The first try makes the folder and then fails. The second try finds the folder and must not skip its sync.
    for dir in [above.join("share"), trash.clone(), trash.join("files"), trash.join("info")] {
        let _bad = BadSync::new(&dir);
        for _ in 0..2 {
            assert!(why(&file, &trash).contains("Input/output error"), "{dir:?}");
            assert!(dir.is_dir() && file.is_file(), "{dir:?}");
        }
    }
    put_in(&file, &trash).unwrap();
    assert_eq!(fs::read_dir(trash.join("info")).unwrap().count(), 1, "a try that failed left no record");
}

#[test]
fn a_retry_syncs_each_folder_where_an_earlier_try_could_make_a_name() {
    let me = 1000;
    for (uid, mode, want) in [
        (ROOT, 0o1777, true),
        (ROOT, 0o1775, true),
        (ROOT, 0o755, false),
        (ROOT, 0o1755, false),
        (me, 0o700, true),
        (me, 0o1777, true),
        (me, 0o500, false),
    ] {
        assert_eq!(can_make(uid, mode, me), want, "{uid} {mode:o}");
    }
    // `b` stands for `/tmp`: it is sticky, and its owner bits do not let the user make a name. An earlier try made
    // `share` in it and then failed.
    let root = fixture("trashsticky");
    let (above, file) = (root.join("b"), root.join("a.rs"));
    let trash = above.join("share/Trash");
    fs::create_dir(above.join("share")).unwrap();
    chmod(&above.join("share"), 0o700);
    chmod(&above, 0o1577);
    let _open = Open(above.clone());
    let bad = BadSync::new(&above);
    for _ in 0..2 {
        assert!(why(&file, &trash).contains("Input/output error"));
        assert!(file.is_file() && !trash.exists());
    }
    drop(bad);
    put_in(&file, &trash).unwrap();
    assert!(trash.join("files/a.rs").is_file() && !file.exists());
}

#[test]
fn the_trash_needs_a_root_that_is_the_user_0() {
    let (me, unmapped) = (1000, 65534);
    for mode in [0o755, 0o1777] {
        assert!(trusted(0, mode, me, ROOT) && !trusted(unmapped, mode, me, ROOT), "{mode:o}");
    }
    let root = fixture("trashroot");
    let (file, trash) = (root.join("a.rs"), root.join("b/Trash"));
    let got = real_root(|| put_in(&file, &trash));
    if fs::metadata("/").unwrap().uid() != 0 {
        // A user namespace that does not map root, as in the package build and in the run below.
        let e = got.unwrap_err().to_string();
        assert!(e.starts_with("other users can change / (mode"), "{e}");
        assert!(file.is_file() && !trash.exists());
        return println!("refused with no root");
    }
    got.unwrap();
    assert!(trash.join("files/a.rs").is_file());
    if is_root() {
        return;
    }
    let mut run = std::process::Command::new("unshare");
    run.args(["--user", "--map-current-user", "--"]).arg(std::env::current_exe().unwrap());
    run.args(["tests::trash::the_trash_needs_a_root_that_is_the_user_0", "--exact", "--nocapture"]);
    match cmd_output(&mut run) {
        Ok(out) if !String::from_utf8_lossy(&out.stderr).starts_with("unshare: ") => {
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && said.contains("refused with no root"), "{said}");
        }
        _ => eprintln!("no user namespace here: only the mapped root has a test"),
    }
}

#[test]
fn a_move_that_is_not_on_the_disk_names_its_slot() {
    let root = fixture("trashunsynced");
    let (mut app, trash) = trash_app(&root);
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Delete);
    let _bad = BadSync::new(&root);
    confirm_prompt(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    let want = "moved a.rs to the Trash, but frn could not verify the item there (see a.rs in the Trash)";
    assert_eq!(msg(&app), want);
    assert!(trash.join("files/a.rs").is_file() && trash.join("info/a.rs.trashinfo").is_file());
}

#[test]
fn a_name_that_another_program_uses_in_the_trash_is_skipped() {
    let root = fixture("trashtaken");
    let trash = root.join("Trash");
    put_in(&root.join("z.toml"), &trash).unwrap();
    fs::write(trash.join("files/a.rs"), "theirs").unwrap();
    fs::write(trash.join("info/a.rs.2.trashinfo"), "theirs").unwrap();
    put_in(&root.join("a.rs"), &trash).unwrap();
    assert_eq!(fs::read_to_string(trash.join("files/a.rs.3")).unwrap(), "fn main() {}\n");
    assert!(!trash.join("info/a.rs.trashinfo").exists(), "no record next to the item of another program");
    assert_eq!(fs::read_to_string(trash.join("info/a.rs.2.trashinfo")).unwrap(), "theirs");
}

#[test]
fn a_file_system_with_no_nameless_files_gets_the_same_record() {
    let root = fixture("trashnamed");
    let trash = root.join("Trash");
    NO_NAMELESS.lock().unwrap().push(root.clone());
    for n in ["a.rs", "a.rs.2"] {
        fs::write(root.join("a.rs"), n).unwrap();
        put_in(&root.join("a.rs"), &trash).unwrap();
        assert_eq!(fs::read_to_string(trash.join("files").join(n)).unwrap(), n);
        let info = trash.join(format!("info/{n}.trashinfo"));
        assert_eq!(mode(&info), 0o600);
        assert!(fs::read_to_string(info).unwrap().contains("/a.rs\nDeletionDate=20"));
    }
}

#[test]
fn an_item_that_the_user_cannot_move_leaves_no_record() {
    if is_root() {
        return;
    }
    let root = fixture("trashdenied");
    let (dir, trash) = (root.join("A"), root.join("Trash"));
    for (folder, item) in [(&dir, dir.join("inner.md")), (&dir, dir.clone())] {
        chmod(folder, 0o500);
        assert!(why(&item, &trash).contains("denied"), "{item:?}");
        chmod(folder, 0o700);
    }
    assert!(dir.join("inner.md").is_file() && !trash.exists());
}

#[test]
fn the_record_names_the_real_folder_and_needs_the_time() {
    let root = fixture("trashrecord");
    let (dir, moved, trash) = (root.join("A"), root.join("A 2"), root.join("Trash"));
    // Another program moved the folder, and a link at the old path leads to it.
    fs::rename(&dir, &moved).unwrap();
    symlink(&moved, &dir).unwrap();
    put_in(&dir.join("inner.md"), &trash).unwrap();
    let text = fs::read_to_string(trash.join("info/inner.md.trashinfo")).unwrap();
    let want = format!("[Trash Info]\nPath={}/A%202/inner.md\nDeletionDate=20", root.display());
    assert!(text.starts_with(&want), "{text}");

    assert!(record(&dir, 1).unwrap().contains("DeletionDate=19"));
    for bad in [-1, libc::time_t::MAX] {
        assert!(record(&dir, bad).unwrap_err().to_string().contains("the time"));
    }
}

#[test]
fn ctrl_c_copies_the_path_of_a_root_that_another_program_renamed() {
    let root = fixture("copyroot");
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy() && a.root_resolved().is_some()));
    let copy = |app: &mut App, row: Option<&str>| {
        app.clip.clear();
        match row {
            Some(row) => pick(app, row),
            None => app.tree.select_root(),
        }
        ctrl(app, 'c');
        app.clip.clone()
    };
    assert_eq!(copy(&mut app, Some("a.rs")), root.join("a.rs").display().to_string());
    let new = root.with_file_name("renamed");
    fs::rename(&root, &new).unwrap();
    assert_eq!(copy(&mut app, Some("a.rs")), new.join("a.rs").display().to_string());
    assert_eq!(copy(&mut app, None), new.display().to_string());
    fs::remove_dir_all(&new).unwrap();
    assert_eq!(copy(&mut app, Some("a.rs")), "");
    assert_eq!(msg(&app), "not copied: frn cannot tell where the folder is now");
}
