//! Ctrl-D in the tree: a copy of a regular file in its own folder, which replaces no item and leaves no temporary file.
use super::*;
use crate::app::copy_name;
use std::os::unix::fs::{PermissionsExt, symlink};

/// An app on the fixture `name` after `prep`, with its root resolved.
fn copying(name: &str, prep: impl FnOnce(&Path)) -> (PathBuf, App) {
    let root = fixture(name);
    prep(&root);
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy() && a.root_resolved().is_some()));
    (root, app)
}

/// Ctrl-D on the row `name`, and the notice once the copy ended.
fn dup(app: &mut App, name: &str) -> String {
    pick(app, name);
    ctrl(app, 'd');
    assert!(until(app, |a| !a.busy()));
    msg(app).to_string()
}

/// The temporary files that a copy left in `dir`.
fn temps(dir: &Path) -> Vec<String> {
    let names = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned());
    names.filter(|n| n.starts_with(".frn-")).collect()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[test]
fn a_copy_name_goes_before_the_last_extension_and_has_room_for_its_number() {
    let name = |s: &str, n| copy_name(s.as_bytes(), n).map(|o| o.into_string().unwrap());
    assert_eq!(name("foo.md", 1).as_deref(), Some("foo copy.md"));
    assert_eq!(name("foo.md", 2).as_deref(), Some("foo copy 2.md"));
    assert_eq!(name("Makefile", 1).as_deref(), Some("Makefile copy"));
    assert_eq!(name(".env", 3).as_deref(), Some(".env copy 3"));
    assert_eq!(name("archive.tar.gz", 1).as_deref(), Some("archive.tar copy.gz"));
    assert_eq!(name(&"x".repeat(250), 1).map(|n| n.len()), Some(255));
    assert_eq!(name(&"x".repeat(250), 2), None, "a name has at most 255 bytes");
    assert_eq!(name(&"é".repeat(125), 1).unwrap().len(), 255);
    assert_eq!(name(&"é".repeat(126), 1), None);
}

#[test]
fn ctrl_d_preserves_native_name_bytes_and_copies_empty_and_multiblock_files() {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::OsStr::from_bytes(b"a\xff.b\xfe");
    let copy = std::ffi::OsStr::from_bytes(b"a\xff copy.b\xfe");
    let bytes = vec![0xab; (128 << 10) + 13];
    let (root, mut app) = copying("dupraw", |r| {
        fs::write(r.join(name), &bytes).unwrap();
        fs::write(r.join("empty"), []).unwrap();
    });
    dup(&mut app, &name.to_string_lossy());
    assert_eq!(fs::read(root.join(copy)).unwrap(), bytes);
    assert_eq!(app.tree.selected().unwrap().path(), root.join(copy));
    assert_eq!(dup(&mut app, "empty"), "empty duplicated as empty copy");
    assert_eq!(fs::metadata(root.join("empty copy")).unwrap().len(), 0);
    assert!(temps(&root).is_empty());
}

#[test]
fn ctrl_d_reports_an_open_error_on_an_unreadable_file() {
    let (root, mut app) = copying("dupprotected", |r| {
        fs::set_permissions(r.join("a.rs"), fs::Permissions::from_mode(0o000)).unwrap();
    });
    // A privileged test runner can still open a mode-zero file.
    if let Err(error) = fs::File::open(root.join("a.rs")) {
        assert_eq!(dup(&mut app, "a.rs"), format!("cannot duplicate a.rs: {error}"));
        assert!(!root.join("a copy.rs").exists() && temps(&root).is_empty());
    }
}

#[test]
fn ctrl_d_copies_the_bytes_and_permission_bits_and_selects_the_copy() {
    let (root, mut app) = copying("dup", |r| {
        fs::write(r.join("foo.md"), "# foo\n").unwrap();
        fs::set_permissions(r.join("foo.md"), fs::Permissions::from_mode(0o7751)).unwrap();
        fs::write(r.join("Makefile"), "all:\n").unwrap();
        fs::set_permissions(r.join("Makefile"), fs::Permissions::from_mode(0o640)).unwrap();
        fs::write(r.join(".env"), "A=1\n").unwrap();
        fs::write(r.join("archive.tar.gz"), [0x1f, 0x8b, 0, 1]).unwrap();
    });
    let special = mode(&root.join("foo.md"));
    assert_eq!(dup(&mut app, "foo.md"), "foo.md duplicated as foo copy.md");
    assert_eq!(fs::read(root.join("foo copy.md")).unwrap(), b"# foo\n");
    assert_eq!(mode(&root.join("foo copy.md")), special & 0o777, "no set-ID or sticky bit, and no umask");
    assert_eq!(app.tree.selected().map(|r| r.path()), Some(root.join("foo copy.md")));
    assert_eq!(dup(&mut app, "foo.md"), "foo.md duplicated as foo copy 2.md");
    assert_eq!(dup(&mut app, "Makefile"), "Makefile duplicated as Makefile copy");
    assert_eq!(mode(&root.join("Makefile copy")), 0o640);
    assert_eq!(dup(&mut app, ".env"), ".env duplicated as .env copy");
    assert_eq!(dup(&mut app, "archive.tar.gz"), "archive.tar.gz duplicated as archive.tar copy.gz");
    assert_eq!(fs::read(root.join("archive.tar copy.gz")).unwrap(), [0x1f, 0x8b, 0, 1]);
    assert_eq!(fs::read(root.join("foo.md")).unwrap(), b"# foo\n", "the file stays");
    assert!(temps(&root).is_empty());
}

#[test]
fn ctrl_d_refuses_a_folder_the_root_a_link_and_a_fifo() {
    let (root, mut app) = copying("dupnot", |r| {
        symlink(r.join("a.rs"), r.join("link.rs")).unwrap();
        let pipe = crate::fsio::cstring(&r.join("pipe")).unwrap();
        // SAFETY: `pipe` is a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o644) }, 0);
    });
    // A folder and the root never reach the thread. The thread refuses a link and a FIFO before it opens them.
    let only = "only a regular file can be duplicated";
    assert_eq!(dup(&mut app, "A"), only);
    assert_eq!(dup(&mut app, "link.rs"), format!("cannot duplicate link.rs: {only}"));
    assert_eq!(dup(&mut app, "pipe"), format!("cannot duplicate pipe: {only}"));
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Up);
    assert!(app.tree.root_selected);
    ctrl(&mut app, 'd');
    assert_eq!(msg(&app), only);
    let mut names: Vec<_> = fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, [".git", "A", "a.rs", "b", "link.rs", "pipe", "z.toml"].map(std::ffi::OsString::from));
}

#[test]
fn a_copy_replaces_no_name_that_another_program_took_and_cleans_up_only_its_own_file() {
    let (root, mut app) = copying("duprace", |_| {});
    // Another program takes the first name while frn writes the copy: the copy takes the next one.
    let gate = root.join(".frn-copy");
    hold(&gate);
    pick(&mut app, "a.rs");
    ctrl(&mut app, 'd');
    wait_at(&gate);
    fs::write(root.join("a copy.rs"), "theirs\n").unwrap();
    release(&gate);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(msg(&app), "a.rs duplicated as a copy 2.rs");
    assert_eq!(read(root.join("a copy.rs")), "theirs\n");
    assert_eq!(read(root.join("a copy 2.rs")), "fn main() {}\n");
    // With every name up to copy 99 taken, frn makes nothing and removes its temporary file.
    for n in 3..100 {
        fs::write(root.join(format!("a copy {n}.rs")), "").unwrap();
    }
    assert_eq!(dup(&mut app, "a.rs"), "cannot duplicate a.rs: the names up to copy 99 are taken");
    assert!(temps(&root).is_empty() && !root.join("a copy 100.rs").exists());
    assert_eq!(read(root.join("a copy.rs")), "theirs\n");
}

#[test]
fn a_file_that_changed_after_frn_listed_it_is_not_copied() {
    let (root, mut app) = copying("dupstale", |_| {});
    let held = root.join("a.rs");
    hold(&held);
    pick(&mut app, "a.rs");
    ctrl(&mut app, 'd');
    wait_at(&held);
    fs::write(root.join("a.new"), "new\n").unwrap();
    fs::rename(root.join("a.new"), &held).unwrap();
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(msg(&app), "cannot duplicate a.rs: it changed after frn listed it");
    assert!(!root.join("a copy.rs").exists() && temps(&root).is_empty());
    // A file that became a link after frn listed it is refused before it opens.
    let held = root.join("z.toml");
    hold(&held);
    pick(&mut app, "z.toml");
    ctrl(&mut app, 'd');
    wait_at(&held);
    fs::remove_file(&held).unwrap();
    symlink(root.join("a.rs"), &held).unwrap();
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(msg(&app), "cannot duplicate z.toml: only a regular file can be duplicated");
    assert!(!root.join("z copy.toml").exists() && temps(&root).is_empty());
}

#[test]
fn a_late_copy_keeps_a_selection_that_changed_while_it_ran() {
    let (root, mut app) = copying("duplate", |_| {});
    let held = root.join("a.rs");
    hold(&held);
    pick(&mut app, "a.rs");
    ctrl(&mut app, 'd');
    wait_at(&held);
    pick(&mut app, "z.toml");
    release_and_wait(&held);
    assert!(until(&mut app, |a| !a.busy() && names(&a.tree).contains(&"a copy.rs")), "{:?}", names(&app.tree));
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.toml"));
}

fn read(path: PathBuf) -> String {
    fs::read_to_string(path).unwrap_or_default()
}
