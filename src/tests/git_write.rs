use super::*;

fn g3a_out(root: &std::path::Path, args: &[&str]) -> String {
    let mut git = std::process::Command::new("git");
    git.arg("-C").arg(root).args(args).env("GIT_CONFIG_GLOBAL", "/dev/null");
    let out = cmd_output(&mut git).unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Alt-C, on the root through Ctrl-L when `root`, once frn knows the repo: the rows of the check, or why it refused.
fn g3a_check(app: &mut App, root: bool) -> Result<String, String> {
    _ = (app.msg = None, g2a_until(app, |app| app.git.source.is_some()), root.then(|| ctrl(app, 'l')));
    _ = (app.key(G3A_ALT_C), g2a_until(app, |app| app.commit.as_ref().is_none_or(|c| c.step == 2)));
    let rows = app.commit.as_ref().map(|c| c.snap.rows.iter().map(|(m, p)| format!("{m} {}\n", p.display())).collect());
    rows.ok_or_else(|| g3a_msg(app))
}

fn g3a_msg(app: &mut App) -> String {
    app.msg.take().map(|m| m.0).unwrap_or_default()
}

#[test]
fn g3a_alt_c_commits_the_disk_version_of_its_scope_by_name_and_keeps_the_rest_of_the_index() {
    let root = fixture("g3ascope");
    within(&spawned(move || {
        // plain Alt-C needs a selected row or the shown file, and only the Ctrl-L chord takes the root.
        let mut app = App::new(root.clone());
        _ = (app.git.source = Some(git::Source::default()), type_text(&mut app, "qq"), app.key(G3A_ALT_C));
        assert_eq!(g3a_msg(&mut app), "select a file or a folder in a git repo to commit");
        _ = (press(&mut app, KeyCode::Esc), app.tree.sel = 0, press(&mut app, KeyCode::Up), app.key(G3A_ALT_C));
        assert_eq!(g3a_msg(&mut app), "select a file or a folder in a git repo to commit", "a root field from Up");
        // Ctrl-L in the open root field arms the chord, and a key between Ctrl-L and Alt-C clears it.
        _ = (ctrl(&mut app, 'l'), press(&mut app, KeyCode::End), app.key(G3A_ALT_C));
        assert_eq!(g3a_msg(&mut app), "select a file or a folder in a git repo to commit", "a key between");
        _ = (ctrl(&mut app, 'l'), app.key(G3A_ALT_C));
        assert_eq!(app.commit.take().map(|c| c.scope), Some((app.tree.root.clone(), true)), "Ctrl-L in the bar");
        _ = (press(&mut app, KeyCode::Esc), ctrl(&mut app, 'l'), app.key(G3A_ALT_C));
        assert_eq!(app.commit.take().map(|c| c.scope), Some((app.tree.root.clone(), true)), "the root chord");
        for (file, text) in [("notes[1]/a.md", "1\n"), ("notes1/b.md", "1\n"), ("docs", "d\n")] {
            _ = (fs::create_dir_all(root.join(file).parent().unwrap()), fs::write(root.join(file), text));
        }
        let Some(root) = g3a_repo(root) else { return };
        _ = (fs::write(root.join("notes1/b.md"), "2\n"), g1_git(&root, &["add", "notes1/b.md"]));
        _ = (fs::write(root.join("notes1/b.md"), "3\n"), fs::write(root.join("notes[1]/a.md"), "2\n"));
        _ = (fs::create_dir(root.join("notes[1]/deep")), fs::write(root.join("notes[1]/deep/new.txt"), "n\n"));
        _ = (g1_git(&root, &["config", "status.showUntrackedFiles", "no"]), app = App::new(root.clone()));
        // A nested new file shows with untracked files off, and blocks Enter until `git add -N`.
        pick(&mut app, "notes[1]");
        assert_eq!(g3a_check(&mut app, false), Ok("M notes[1]/a.md\n? notes[1]/deep/new.txt\n".into()));
        press(&mut app, KeyCode::Enter);
        assert_eq!(g3a_msg(&mut app), "stage the new files first: git add -N");
        _ = (press(&mut app, KeyCode::Esc), g1_git(&root, &["--literal-pathspecs", "add", "-N", "notes[1]/deep"]));
        assert_eq!(g3a_check(&mut app, false), Ok("M notes[1]/a.md\nA notes[1]/deep/new.txt\n".into()));
        // A message over 4 KiB is refused before git starts; the largest one commits the scope by its literal name.
        let (msg, c) = ("m".repeat(4095), app.commit.as_mut().unwrap());
        _ = (c.field = pathbar::Bar::new(format!("{msg}m")), press(&mut app, KeyCode::Enter));
        assert_eq!(g3a_msg(&mut app), "the message is over 4 KiB");
        _ = (press(&mut app, KeyCode::Backspace), press(&mut app, KeyCode::Enter));
        _ = (g2a_until(&mut app, |app| app.commit.is_none()), assert_eq!(g3a_msg(&mut app), "committed"));
        assert!(g3a_out(&root, &["cat-file", "commit", "HEAD"]).ends_with(&format!("\n\n{msg}\n")), "verbatim");
        assert_eq!(g3a_out(&root, &["diff", "--name-only", "HEAD~", "HEAD"]), "notes[1]/a.md\nnotes[1]/deep/new.txt\n");
        assert_eq!(g3a_out(&root, &["status", "--porcelain"]), "MM notes1/b.md\n", "the outside entry and file stay");
        // the committed blobs are the disk text, and the outside index and disk texts stay.
        let blobs =
            ["HEAD:notes[1]/a.md", "HEAD:notes[1]/deep/new.txt", ":notes1/b.md"].map(|b| g3a_out(&root, &["show", b]));
        assert_eq!(
            (blobs, fs::read_to_string(root.join("notes1/b.md")).unwrap()),
            (["2\n", "n\n", "2\n"].map(String::from), "3\n".into())
        );
        // `docs/guide.md` staged over the file `docs` of HEAD refuses with no write; HEAD and the index stay.
        _ = (fs::remove_file(root.join("docs")), fs::create_dir(root.join("docs")));
        _ = (fs::write(root.join("docs/guide.md"), "g\n"), g1_git(&root, &["add", "docs/guide.md"]));
        let state = || (g3a_out(&root, &["rev-parse", "HEAD"]), g3a_out(&root, &["ls-files", "--stage"]));
        let (before, mut app) = (state(), App::new(root.clone()));
        _ = (pick(&mut app, "docs"), press(&mut app, KeyCode::Right), pick(&mut app, "guide.md"));
        assert_eq!(g3a_check(&mut app, false), Err("docs/guide.md is a file and a folder across the scope".into()));
        assert_eq!(state(), before);
    }));
}

#[test]
fn g3a_a_refusal_says_why_from_stderr_then_the_end_of_stdout_then_the_status() {
    // an empty commit says why on stdout only, so the footer shows more than a bare `git:`.
    use crate::spawn::{ExitStatus as E, Output};
    let out = |o: &str, e: &str| Output { status: E::from_raw(1 << 8), stdout: o.into(), stderr: e.into() };
    let empty = "On branch main\nUntracked files:\n\tf\n\nnothing added to commit but untracked files present\n\n";
    let whys = [out("x\n", "\nfatal: bad\nmore\n"), out(empty, " \n"), out("", ""), out("", &"é".repeat(300))];
    let long = format!("git: {}", "é".repeat(200));
    let want =
        ["git: fatal: bad", "git: nothing added to commit but untracked files present", "git: exit status: 1", &long];
    assert_eq!(whys.map(|o| crate::commit::why(&o)), want);
}

#[test]
fn g3a_the_preflight_reads_only_whole_status_and_attribute_records() {
    use crate::commit::{filtered, status};
    // a record without its NUL, a missing branch.oid and an empty path are not read as a scope.
    let (all, head) = (|_: &[u8]| true, b"# branch.oid 0123abcd\0# branch.head main\0".to_vec());
    let tail = |t: &[u8]| [&head[..], t].concat();
    let ok = tail(b"? a b.txt\0");
    let snap = status(&ok, &all).unwrap();
    assert_eq!(
        (snap.rows, snap.branch, snap.head),
        (vec![('?', "a b.txt".into())], "main".into(), Some("0123abcd".into()))
    );
    assert_eq!(status(b"# branch.oid (initial)\0# branch.head main\0", &all).map(|s| s.head), Ok(None));
    let bad: [Vec<u8>; 7] = [
        ok[..ok.len() - 1].to_vec(),
        b"# branch.head main\0? a\0".to_vec(),
        b"# branch.oid \0# branch.head main\0".to_vec(),
        b"# branch.oid 0123abcd\0".to_vec(),
        Vec::new(),
        tail(b"? \0"),
        tail(b"1 .M N... 100644 100644 100644 0123abcd 0123abcd \0"),
    ];
    for out in bad {
        let unread = Err("git gave a status record that frn cannot read".to_string());
        assert_eq!(status(&out, &all), unread, "{}", String::from_utf8_lossy(&out));
    }
    // One whole path, filter and value record for each path, in order.
    let paths = [std::ffi::OsStr::new("a b.txt"), std::ffi::OsStr::new("x")];
    let attrs = |v: &str| format!("a b.txt\0filter\0unspecified\0x\0filter\0{v}\0").into_bytes();
    let values = ["unspecified", "unset", "set", "lfs"].map(|v| filtered(&attrs(v), &paths));
    assert_eq!(values, [false, false, true, true].map(Ok));
    let bad = [
        "a b.txt\0filter\0unspecified\0x\0filter\0unset",
        "x\0filter\0unset\0a b.txt\0filter\0unspecified\0",
        "a b.txt\0filter\0unspecified\0\0filter\0unset\0",
        "a b.txt\0diff\0unset\0x\0filter\0unset\0",
        "a b.txt\0filter\0\0x\0filter\0unset\0",
        "a b.txt\0filter\0unspecified\0",
        "",
    ];
    for attrs in bad {
        let unread = Err("git gave an attribute record that frn cannot read".to_string());
        assert_eq!(filtered(attrs.as_bytes(), &paths), unread, "{attrs:?}");
    }
}

#[test]
fn stage_requires_complete_attribute_records_for_the_same_path() {
    use std::os::unix::ffi::OsStrExt;
    let paths = [std::ffi::OsStr::from_bytes(b"a \xff")];
    let names = ["ident", "working-tree-encoding", "filter"];
    let read = |out: &[u8]| crate::commit::attributes_set(out, &paths, &names);
    let whole = b"a \xff\0ident\0unset\0a \xff\0working-tree-encoding\0unspecified\0a \xff\0filter\0unset\0";
    assert_eq!(read(whole), Ok(false));
    for end in 0..whole.len() {
        assert!(read(&whole[..end]).is_err(), "truncated at {end}");
    }
    assert!(read(&[&whole[..], b"\0"].concat()).is_err());
    let mut set = whole.to_vec();
    set[10..15].copy_from_slice(b"value");
    assert_eq!(read(&set), Ok(true));
    set[16] = b'b';
    assert!(read(&set).is_err(), "even after a set attribute, reject the wrong path");
}

#[test]
fn g3a_a_write_refuses_a_head_that_moved_after_a_check_of_a_deleted_folder() {
    let root = fixture("g3ahead");
    within(&spawned(move || {
        let Some(root) = g3a_repo(root) else { return };
        // the files of a deleted tracked folder are rows of the root scope.
        let (gate, _) = (root.join(".git/.frn-commit"), fs::remove_dir_all(root.join("A")));
        let mut app = App::new(root.clone());
        assert_eq!(g3a_check(&mut app, true), Ok("D A/inner.md\n".into()));
        // a write held before its last HEAD check sees the advanced branch, and the index and refs stay.
        let _unhold = (Unhold(gate.clone()), hold(&gate));
        _ = (press(&mut app, KeyCode::Enter), g2a_until(&mut app, |_| waiting(&gate) > 0));
        assert!(app.git.writing() && g1_git(&root, &["commit", "-q", "--allow-empty", "-m", "moved"]));
        let state = || (g3a_out(&root, &["show-ref", "--head"]), g3a_out(&root, &["ls-files", "--stage"]));
        let moved = state();
        _ = (release(&gate), g2a_until(&mut app, |app| !app.git.writing()));
        assert_eq!((g3a_msg(&mut app), state()), ("HEAD moved after the bar opened".into(), moved));
        // a file staged in the scope while the write waits before its last scan refuses the write too.
        // A new App reads the moved HEAD; this test has no main loop whose watch would run git again.
        app = App::new(root.clone());
        _ = (assert_eq!(g3a_check(&mut app, true), Ok("D A/inner.md\n".into())), hold(&gate));
        _ = (press(&mut app, KeyCode::Enter), g2a_until(&mut app, |_| waiting(&gate) > 0));
        assert!(fs::write(root.join("new.txt"), "n\n").is_ok() && g1_git(&root, &["add", "new.txt"]));
        let staged = state();
        _ = (release(&gate), g2a_until(&mut app, |app| !app.git.writing()));
        assert_eq!((g3a_msg(&mut app), state()), ("the scope changed: Alt-C checks it again".into(), staged));
    }));
}

#[test]
fn g3a_hooks_signing_links_and_hidden_gitlinks_refuse_the_check() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = fixture("g3ahooks");
    within(&spawned(move || {
        let n = |args: &[&str]| g1_git(&root.join("n"), args);
        _ = (symlink("a.rs", root.join("l")), g1_git(&root, &["init", "-q", "n"]), fs::write(root.join("n/f"), "1\n"));
        _ = (n(&["add", "f"]), n(&["commit", "-qm1"]));
        let Some(root) = g3a_repo(root.clone()) else { return };
        let (mut app, hook) = (App::new(root.clone()), root.join("hk/reference-transaction"));
        let config = |args: &[&str]| assert!(g1_git(&root, &[&["config"][..], args].concat()), "{args:?}");
        let refused = |app: &mut App| (g3a_check(app, true), app.commit = None).0.err().unwrap_or_default();
        // an index that update-index split, with core.splitIndex unset, refuses.
        assert!(g1_git(&root, &["update-index", "--split-index"]));
        assert_eq!(refused(&mut app), "frn does not commit while the index is split");
        assert!(g1_git(&root, &["update-index", "--no-split-index"]));
        // An executable in a relative core.hooksPath, and a configured hook unless off. The file is the change.
        _ = (fs::create_dir(root.join("hk")), fs::copy("/usr/bin/true", &hook), config(&["core.hooksPath", "hk"]));
        let named = |name: &str| format!("frn does not commit with the reference-transaction hook {name}");
        assert_eq!(refused(&mut app), named(&hook.display().to_string()));
        _ = (fs::set_permissions(&hook, fs::Permissions::from_mode(0o644)), config(&["hook.audit.command", "true"]));
        _ = (config(&["hook.audit.event", "reference-transaction"]), assert_eq!(refused(&mut app), named("audit")));
        _ = (config(&["hook.audit.enabled", "false"]), assert_eq!(refused(&mut app), "", "a turned-off hook"));
        // Commit signing, then a gitlink hidden from status by config, and a deleted link.
        _ = (config(&["commit.gpgSign", "true"]), config(&["diff.ignoreSubmodules", "all"]));
        assert_eq!(refused(&mut app), "frn does not commit while commit.gpgSign is true");
        _ = (config(&["commit.gpgSign", "false"]), fs::write(root.join("n/f"), "2\n"), n(&["commit", "-qam2"]));
        assert_eq!(refused(&mut app), "frn does not commit n: a link or a nested repo");
        fs::remove_file(root.join("l")).unwrap();
        assert_eq!(refused(&mut app), "frn does not commit l: a link or a nested repo");
    }));
}

#[test]
fn g3a_a_dirty_buffer_or_a_save_refuses_alt_c_and_enter_and_a_write_refuses_saves() {
    let root = fixture("g3asave");
    // Alt-C and Enter explain why a running save or a dirty buffer outside the scope blocks the commit.
    let (mut app, file) = (App::new(root.clone()), root.join("a.rs"));
    _ = (app.git.source = Some(git::Source::default()), open_file(&mut app, "a.rs"), type_text(&mut app, "x"));
    _ = (ctrl_key(&mut app, KeyCode::Left), pick(&mut app, "z.toml"), app.key(G3A_ALT_C));
    assert_eq!(g3a_msg(&mut app), "save your changes first, then commit");
    let _unhold = (Unhold(file.clone()), hold(&file), ctrl(&mut app, 's'), app.key(G3A_ALT_C));
    assert_eq!(g3a_msg(&mut app), "a save is running: commit after it");
    _ = (release(&file), until(&mut app, |app| !app.saving()), app.git.source = Some(git::Source::default()));
    _ = (app.key(G3A_ALT_C), app.commit.as_mut().unwrap().step = 2);
    _ = (app.doc.as_mut().unwrap().buf.insert("y", Kind::Other), press(&mut app, KeyCode::Enter));
    assert_eq!(g3a_msg(&mut app), "save your changes first, then commit");
    // Ctrl-S through the live bar of an admitted write refuses and keeps the edits.
    app.git.gutter.commit = Some((crate::slow::once().1, git::Deadline::at(0), 0, true));
    _ = (app.commit.as_mut().unwrap().step = 4, ctrl(&mut app, 's'));
    assert_eq!((g3a_msg(&mut app).as_str(), app.saving()), ("a commit runs: save after it", false));
    // also through the path bar, and with no open file, as after Alt-C from the tree.
    _ = ((app.commit, app.doc) = (None, None), ctrl(&mut app, 'l'), ctrl(&mut app, 's'));
    assert_eq!((g3a_msg(&mut app).as_str(), app.bar.is_some()), ("a commit runs: save after it", true));
    app.git.gutter.commit = None;
}

#[test]
fn g3a_quit_waits_for_the_reap_of_a_write_and_the_watchdog_retires_only_a_check() {
    let root = fixture("g3aquit");
    within(&spawned(move || {
        // a check past its watchdog goes; a write keeps the slot, and quit waits for its end.
        let mut app = App::new(root.clone());
        for write in [false, true] {
            let ((send, receive), since) = (crate::slow::once(), Instant::now());
            app.git.gutter.commit = Some((receive, git::Deadline::at(0), 0, write));
            let shown = (app.git.watchdog_at().is_some(), app.git.take_commit().is_some(), app.git.writing());
            assert_eq!(shown, (!write, !write, write), "write {write}");
            std::thread::spawn(move || (std::thread::sleep(Duration::from_millis(600)), send.send(Err(String::new()))));
            _ = (app.git.quit(), app.git = app.git.renew());
            assert_eq!(since.elapsed() >= Duration::from_millis(600), write, "quit waits only for a write");
        }
        // A write held on its stdin: Ctrl-Q twice and a `Then::Quit` latch, and one quit follows the reap.
        let Some(root) = g3a_repo(root) else { return };
        let reap = root.join("reap");
        _ = (fs::write(root.join("z.toml"), "x = 2\n"), app = App::new(root.clone()), pick(&mut app, "z.toml"));
        let ((stdin, mut writer), (ack, fds)) = (std::io::pipe().unwrap(), std::sync::mpsc::channel());
        _ = (g3a_check(&mut app, false), app.git.gutter.hooks.1 = (Some((reap.clone(), ack)), Some(stdin.into())));
        let _unhold = (Unhold(reap.clone()), hold(&reap));
        _ = (press(&mut app, KeyCode::Enter), g2a_until(&mut app, |app| app.git.writing()));
        let pidfd = git::Bound::Fd(fds.recv_timeout(Duration::from_secs(5)).unwrap());
        assert_eq!(pidfd.hold(), git::Held::Attached { ended: false }, "git commit reads its message");
        _ = (ctrl(&mut app, 'q'), ctrl(&mut app, 'q'), app.prompt = Some(Prompt::Unsaved(Then::Quit)));
        _ = (press(&mut app, KeyCode::Char('d')), app.git.gutter.commit.as_mut().unwrap().1 = git::Deadline::at(0));
        let t = (app.poll_gutter(), draw_at(&mut app, 80, 12)).1;
        assert!(!app.quit && app.git.writing() && (0..12).any(|y| screen_row(&t, y).contains("committing...")));
        // The message ends git; its reap waits at the gate, and the slot and the latch stay until the reap.
        _ = (std::io::Write::write_all(&mut writer, b"held\n"), drop(writer));
        g2a_until(&mut app, |_| waiting(&reap) > 0);
        assert_eq!((pidfd.hold(), app.quit, app.git.writing()), (git::Held::Attached { ended: true }, false, true));
        _ = (release(&reap), g2a_until(&mut app, |app| app.quit));
        assert_eq!((pidfd.hold(), g3a_msg(&mut app)), (git::Held::Released, "committed".into()));
        assert!(g3a_out(&root, &["cat-file", "commit", "HEAD"]).ends_with("\n\nheld\n"), "the message on stdin");
    }));
}

/// In a private home `h`: the receiver `o.git`, and `w` on `topic` one commit (A) ahead of its upstream review (E) at a
/// file or SSH URL. The launcher `ssh` marks each call and its helpers, plays a `fake-<service>` file, and holds while
/// a `hang-<service>` file is there (3,000 waits at most). None without a sandbox, or a failure in strict mode.
fn g3b_repo(name: &str, ssh: bool) -> Option<(PathBuf, PathBuf, String)> {
    use std::os::unix::fs::DirBuilderExt;
    let made = |h: &PathBuf| fs::DirBuilder::new().mode(0o700).create(h).is_ok();
    let run = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let h = run.and_then(|r| (0..99).map(|n| r.join(format!("frn-{name}-{}-{n}", std::process::id()))).find(made));
    let h = h.inspect(|h| MADE.with(|m| m.0.borrow_mut().push(h.clone())));
    let h = h.filter(|h| g1_git(h, &["init", "-q", "-b", "topic", "w"])).or_else(|| (no_repo_here("g3b"), None).1)?;
    let (w, o) = (h.join("w"), h.join("o.git"));
    let url = format!("{}{}", if ssh { "ssh://frn.invalid" } else { "file://" }, o.display());
    let git = |args: &[&str]| assert!(g1_git(&w, args), "{args:?}");
    _ = (assert!(g1_git(&h, &["init", "-q", "--bare", "o.git"])), git(&["commit", "-q", "--allow-empty", "-mone"]));
    _ = (git(&["remote", "add", "origin", o.to_str()?]), git(&["push", "-q", "-u", "origin", "topic:review"]));
    _ = (git(&["remote", "set-url", "origin", &url]), git(&["commit", "-q", "--allow-empty", "-mtwo"]));
    let shim = format!("#!/bin/sh\nfor a; do :; done\ns=${{a%% *}} h={}\necho $s >> $h/marks\n", h.display());
    let shim = shim
        + "git config --get-all credential.helper >> $h/helpers\n[ -e $h/fake-$s ] && { cat $h/fake-$s; \
        cat >/dev/null; printf '000eunpack ok\n0000'; exit; }\n";
    let shim = shim + "while [ -e $h/hang-$s ] && [ $((i+=1)) -lt 3000 ]; do sleep 0.01; done\nexec sh -c \"$a\"\n";
    assert!(made(&h.join("run")) && made(&h.join(".config")) && made(&h.join(".config/frn")));
    write_exec(&h.join("ssh"), shim, 0o700);
    g3b_trust(&h, &[&url]);
    git_sandbox_here(&w).then_some((w, h, url))
}

/// The trusted file of the home `h`, naming `urls` as direct receivers and /usr/bin/true as the helper.
fn g3b_trust(h: &std::path::Path, urls: &[&str]) {
    use std::os::unix::fs::PermissionsExt;
    let (file, urls) = (h.join(".config/frn/push.gitconfig"), urls.iter().map(|u| format!("\tdirectPushUrl = {u}\n")));
    _ = fs::write(&file, format!("[frn]\n{}[credential]\n\thelper = /usr/bin/true\n", urls.collect::<String>()));
    _ = fs::set_permissions(&file, fs::Permissions::from_mode(0o600));
}

fn g3b_rev(dir: &std::path::Path, r: &str) -> String {
    g3a_out(dir, &["rev-parse", "--verify", "-q", r]).trim().into()
}

/// Enter at each stage in `enters` once it drew, then the bar rows at `stop`, or the note at the end of the run.
fn g3b_go(app: &mut App, enters: &[u8], stop: u8) -> String {
    for &step in enters {
        g2a_until(app, |app| app.push.as_ref().is_none_or(|b| b.step == step));
        _ = (draw_at(app, 100, 40), app.push.as_mut().map(|b| b.enter = None), press(app, KeyCode::Enter));
    }
    g2a_until(app, |app| app.push.as_ref().is_none_or(|b| b.step == stop));
    app.push.as_ref().map(|b| b.lines.join("\n")).unwrap_or_else(|| g3a_msg(app))
}

/// Alt-P with the home `h` and its launcher for the run, then `g3b_go`.
fn g3b_alt_p(app: &mut App, h: &std::path::Path, enters: &[u8], stop: u8) -> String {
    let vars = vec![("HOME", h.into()), ("XDG_RUNTIME_DIR", h.join("run").into())];
    _ = (g2a_until(app, |app| app.git.source.is_some()), crate::push::TEST.set(Some((vars, h.join("ssh")))));
    _ = (app.msg = None, app.key(G3B_ALT_P));
    g3b_go(app, enters, stop)
}

#[test]
fn g3b_the_shown_oid_goes_to_the_upstream_branch_alone_and_the_tracking_ref_follows_only_an_unchanged_route() {
    let Some((w, h, url)) = g3b_repo("g3broute", false) else { return };
    within(&spawned(move || {
        let (o, e, a, mut app) = (h.join("o.git"), g3b_rev(&w, "HEAD~"), g3b_rev(&w, "HEAD"), App::new(w.clone()));
        assert!(g1_git(&w, &["update-ref", "refs/remotes/origin/topic", &e]));
        let shown = format!("Push 1 commits? Enter / Esc\n{url}\nrefs/heads/review: {e} → {a}\n{a} two");
        assert_eq!(g3b_alt_p(&mut app, &h, &[2], 3), shown);
        // After the preview HEAD moves and a branch takes the name of A: the push sends the shown A to review alone.
        assert!(g1_git(&w, &["commit", "-q", "--allow-empty", "-m", "three"]));
        assert!(g1_git(&w, &["update-ref", &format!("refs/heads/{a}"), &e]));
        assert_eq!(g3b_go(&mut app, &[3], u8::MAX), format!("Pushed {a}"));
        assert_eq!(g3a_out(&o, &["for-each-ref"]), format!("{a} commit\trefs/heads/review\n"), "review alone");
        assert_eq!((g3b_rev(&w, "origin/review"), g3b_rev(&w, "origin/topic")), (a.clone(), e));
        assert_eq!(g3a_out(&w, &["config", "--get-all", "branch.topic.merge"]), "refs/heads/review\n");
        // A new URL after the preview: the shown receiver gets the push, and the new one and the tracking ref stay.
        let (three, new) = (g3b_rev(&w, "HEAD"), url.replace("o.git", "p.git"));
        assert!(g1_git(&h, &["clone", "-q", "--bare", "o.git", "p.git"]));
        assert!(g3b_alt_p(&mut app, &h, &[2], 3).starts_with("Push 1 commits?"));
        assert!(g1_git(&w, &["remote", "set-url", "origin", &new]));
        assert_eq!(g3b_go(&mut app, &[3], u8::MAX), format!("Pushed {three}; tracking ref not updated"));
        let refs = (g3b_rev(&o, "review"), g3b_rev(&h.join("p.git"), "review"), g3b_rev(&w, "origin/review"));
        assert_eq!(refs, (three, a.clone(), a));
    }));
}

#[test]
fn g3b_the_lease_refuses_a_rewound_or_deleted_branch_and_alt_p_refuses_unverified_receivers_and_aliases() {
    let Some((w, h, url)) = g3b_repo("g3blease", false) else { return };
    within(&spawned(move || {
        let (o, mut app) = (h.join("o.git"), App::new(w.clone()));
        let at = |r: &str| assert!(g1_git(&o, &[&["update-ref"][..], &r.split(' ').collect::<Vec<_>>()].concat()));
        _ = (g1_git(&w, &["push", "-q", "origin", "topic:review"]), g1_git(&w, &["commit", "-qm3", "--allow-empty"]));
        let (one, e, a) = (g3b_rev(&w, "HEAD~2"), g3b_rev(&w, "HEAD~"), g3b_rev(&w, "HEAD"));
        // Between the preview and the push the receiver goes back to an ancestor, or loses review: it stays so.
        for (c, l) in [(format!("refs/heads/review {one}"), one.as_str()), ("-d refs/heads/review".into(), "")] {
            assert!(g3b_alt_p(&mut app, &h, &[2], 3).starts_with("Push 1 commits?"));
            at(&c);
            assert_eq!(g3b_go(&mut app, &[3], u8::MAX), "origin moved. Alt-P again");
            _ = (assert_eq!(g3b_rev(&o, "refs/heads/review"), l), at(&format!("refs/heads/review {e}")));
        }
        // A push of A from elsewhere after the preview: the receiver is already at A. Git's push to origin's URL also
        // moved origin/review, so the tracking ref differs from the one at resolve and frn leaves it.
        assert!(g3b_alt_p(&mut app, &h, &[2], 3).starts_with("Push 1 commits?"));
        assert!(g1_git(&w, &["push", "-q", &url, "HEAD:refs/heads/review"]));
        let already = format!("origin refs/heads/review is already at {a}; tracking ref not updated");
        assert_eq!(g3b_go(&mut app, &[3], u8::MAX), already);
        // A receiver that the trusted file does not name, and a named one whose review is an alias.
        let refused = (g3b_trust(&h, &[]), g3b_alt_p(&mut app, &h, &[], 2)).1;
        assert!(refused.starts_with(&format!("frn pushes to {url} only with frn.directPushUrl")), "{refused}");
        let q = url.replace("o.git", "q.git");
        _ = (g3b_trust(&h, &[&url, &q]), g1_git(&h, &["clone", "-q", "--bare", "o.git", "q.git"]));
        let qq = |args: &[&str]| assert!(g1_git(&h.join("q.git"), args), "{args:?}");
        _ = (qq(&["update-ref", "refs/heads/base", &e]), qq(&["symbolic-ref", "refs/heads/review", "refs/heads/base"]));
        assert!(g1_git(&w, &["remote", "set-url", "origin", &q]));
        assert_eq!(g3b_alt_p(&mut app, &h, &[2], 3), "refs/heads/review on origin is an alias of refs/heads/base");
        assert_eq!(g3b_rev(&h.join("q.git"), "refs/heads/base"), e);
    }));
}

#[test]
fn g3b_d2_names_a_relative_hook_a_configured_hook_and_signing_before_any_net_start() {
    use std::os::unix::fs::PermissionsExt;
    let Some((w, h, _)) = g3b_repo("g3bd2", false) else { return };
    within(&spawned(move || {
        git::STARTED.lock().unwrap().push((h.clone(), Vec::new()));
        let config = |args: &[&str]| assert!(g1_git(&w, &[&["config"][..], args].concat()), "{args:?}");
        let (mut app, hook) = (App::new(w.clone()), w.join("hk/pre-push"));
        let named = |name: &str| format!("frn does not push with the pre-push hook {name}");
        _ = (fs::create_dir(w.join("hk")), fs::copy("/usr/bin/true", &hook), config(&["core.hooksPath", "hk"]));
        assert_eq!(g3b_alt_p(&mut app, &h, &[], 2), named(&hook.display().to_string()));
        _ = (fs::set_permissions(&hook, fs::Permissions::from_mode(0o644)), config(&["hook.audit.command", "true"]));
        _ = (config(&["hook.audit.event", "pre-push"]), assert_eq!(g3b_alt_p(&mut app, &h, &[], 2), named("audit")));
        _ = (config(&["hook.audit.enabled", "false"]), config(&["push.gpgSign", "if-asked"]));
        assert_eq!(g3b_alt_p(&mut app, &h, &[], 2), "frn does not push with push.gpgSign set");
        _ = (config(&["--unset", "push.gpgSign"]), assert!(g3b_alt_p(&mut app, &h, &[], 2).starts_with("Connect to")));
        _ = (press(&mut app, KeyCode::Esc), g2a_until(&mut app, |app| app.git.gutter_free()));
        let started = git::STARTED.lock().unwrap().iter().find(|r| r.0 == h).map(|r| r.1.clone()).unwrap_or_default();
        assert!(started.contains(&"rev-parse".into()) && !started.iter().any(|s| s == "ls-remote" || s == "push"));
    }));
}

#[test]
fn g3b_sec12_late_planted_alternates_and_objects_swap_refused_before_push() {
    let Some((w, h, _)) = g3b_repo("g3balt", false) else { return };
    within(&spawned(move || {
        let (o, e, mut app) = (h.join("o.git"), g3b_rev(&w, "HEAD~"), App::new(w.clone()));
        // 1. Late-planted `objects/info/alternates` between Connect/preview and the second fresh Enter is refused.
        assert!(g3b_alt_p(&mut app, &h, &[2], 3).starts_with("Push 1 commits?"));
        let info_dir = w.join(".git/objects/info");
        fs::create_dir_all(&info_dir).unwrap();
        let alt_file = info_dir.join("alternates");
        fs::write(&alt_file, format!("{}\n", o.join("objects").display())).unwrap();
        assert_eq!(
            g3b_go(&mut app, &[3], u8::MAX),
            "frn pushes only from a full clone with its own .git and object folders"
        );
        assert_eq!(g3b_rev(&o, "refs/heads/review"), e, "remote must stay untouched when alternates is planted late");
        fs::remove_file(&alt_file).unwrap();

        // 2. Replacing `.git/objects` with a new directory inode between preview and second Enter is also refused.
        assert!(g3b_alt_p(&mut app, &h, &[2], 3).starts_with("Push 1 commits?"));
        let objects = w.join(".git/objects");
        let backup = h.join("objects-old");
        fs::rename(&objects, &backup).unwrap();
        fs::create_dir(&objects).unwrap();
        assert_eq!(g3b_go(&mut app, &[3], u8::MAX), "the repo changed after the preview: Alt-P again");
        assert_eq!(g3b_rev(&o, "refs/heads/review"), e, "remote must stay untouched when .git/objects is replaced");
        let _ = (fs::remove_dir_all(&objects), fs::rename(&backup, &objects));
    }));
}

#[test]
fn g3b_n7_symlinked_objects_pack_and_commondir_refused() {
    let Some((w, h, _)) = g3b_repo("g3bn7", false) else { return };
    within(&spawned(move || {
        let (o, e, mut app) = (h.join("o.git"), g3b_rev(&w, "HEAD~"), App::new(w.clone()));
        let want = "frn pushes only from a full clone with its own .git and object folders";
        let pack = w.join(".git/objects/pack");
        let pack_bak = h.join("pack-bak");

        // 1. Pre-check refuses symlinked `.git/objects/pack`.
        fs::rename(&pack, &pack_bak).unwrap();
        std::os::unix::fs::symlink(&pack_bak, &pack).unwrap();
        assert_eq!(g3b_alt_p(&mut app, &h, &[], u8::MAX), want);
        assert_eq!(g3b_rev(&o, "refs/heads/review"), e);
        fs::remove_file(&pack).unwrap();
        fs::rename(&pack_bak, &pack).unwrap();

        // 2. Late-planted symlink inside `.git/objects/` between preview and 2nd Enter is refused by d2.
        assert!(g3b_alt_p(&mut app, &h, &[2], 3).starts_with("Push 1 commits?"));
        let sneaky = w.join(".git/objects/zz-link");
        std::os::unix::fs::symlink(&o, &sneaky).unwrap();
        assert_eq!(g3b_go(&mut app, &[3], u8::MAX), want);
        assert_eq!(g3b_rev(&o, "refs/heads/review"), e);
        fs::remove_file(&sneaky).unwrap();

        // 3. Pre-check and late-planted `.git/commondir` (pointing to a real git dir so `rev-parse` succeeds) are both refused.
        let common = w.join(".git/commondir");
        fs::write(&common, ".\n").unwrap();
        assert_eq!(g3b_alt_p(&mut app, &h, &[], u8::MAX), want);
        fs::remove_file(&common).unwrap();

        assert!(g3b_alt_p(&mut app, &h, &[2], 3).starts_with("Push 1 commits?"));
        fs::write(&common, ".\n").unwrap();
        assert_eq!(g3b_go(&mut app, &[3], u8::MAX), want);
        assert_eq!(g3b_rev(&o, "refs/heads/review"), e);
        fs::remove_file(&common).unwrap();
    }));
}

#[test]
fn push_symlinked_pack_and_info_entries_refused() {
    let Some((w, h, _)) = g3b_repo("g3bksec01", false) else { return };
    within(&spawned(move || {
        let (o, e, mut app) = (h.join("o.git"), g3b_rev(&w, "HEAD~"), App::new(w.clone()));
        let want = "frn pushes only from a full clone with its own .git and object folders";
        let target = h.join("outside-pack");
        fs::write(&target, b"not-a-pack").unwrap();

        // 1. Pre-check refuses symlinked `.git/objects/pack/pack-test.pack`.
        let pack_dir = w.join(".git/objects/pack");
        let _ = fs::create_dir_all(&pack_dir);
        let pack_link = pack_dir.join("pack-test.pack");
        std::os::unix::fs::symlink(&target, &pack_link).unwrap();
        assert_eq!(g3b_alt_p(&mut app, &h, &[], u8::MAX), want);
        assert_eq!(g3b_rev(&o, "refs/heads/review"), e);
        fs::remove_file(&pack_link).unwrap();

        // 2. Late-planted `.git/objects/pack/pack-test.pack` between preview and 2nd Enter is refused by d2.
        assert!(g3b_alt_p(&mut app, &h, &[2], 3).starts_with("Push 1 commits?"));
        std::os::unix::fs::symlink(&target, &pack_link).unwrap();
        assert_eq!(g3b_go(&mut app, &[3], u8::MAX), want);
        assert_eq!(g3b_rev(&o, "refs/heads/review"), e);
        fs::remove_file(&pack_link).unwrap();

        // 3. Pre-check and late-planted symlink inside `.git/objects/info/` are also refused.
        let info_dir = w.join(".git/objects/info");
        let _ = fs::create_dir_all(&info_dir);
        let info_link = info_dir.join("packs");
        std::os::unix::fs::symlink(&target, &info_link).unwrap();
        assert_eq!(g3b_alt_p(&mut app, &h, &[], u8::MAX), want);
        assert_eq!(g3b_rev(&o, "refs/heads/review"), e);
        fs::remove_file(&info_link).unwrap();

        assert!(g3b_alt_p(&mut app, &h, &[2], 3).starts_with("Push 1 commits?"));
        std::os::unix::fs::symlink(&target, &info_link).unwrap();
        assert_eq!(g3b_go(&mut app, &[3], u8::MAX), want);
        assert_eq!(g3b_rev(&o, "refs/heads/review"), e);
        fs::remove_file(&info_link).unwrap();
    }));
}

#[test]
fn g3a_n9_check_attr_stdin_handles_many_and_special_paths() {
    let Some(root) = g3a_repo(fixture("g3a-n9")) else { return };
    let batch = root.join("batch");
    fs::create_dir(&batch).unwrap();
    for i in 0..320 {
        fs::write(batch.join(format!("f_{i:03}.txt")), "x\n").unwrap();
    }
    for name in ["-dash.txt", "with space.txt", "line1\nline2.txt"] {
        fs::write(batch.join(name), "special\n").unwrap();
    }
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    pick(&mut app, "batch");
    let got = g3a_check(&mut app, false).expect("check-attr --stdin handles many and special paths");
    assert_eq!(app.commit.as_ref().unwrap().snap.rows.len(), 323);
    assert!(
        got.contains("? batch/-dash.txt")
            && got.contains("? batch/with space.txt")
            && got.contains("? batch/line1\nline2.txt"),
        "expected special paths in commit bar: {got}"
    );
    // Verify a matching filter attribute on a special path is still refused via `--stdin`.
    fs::write(root.join(".gitattributes"), "*-dash.txt filter=lfs\n").unwrap();
    press(&mut app, KeyCode::Esc);
    pick(&mut app, "batch");
    let err = g3a_check(&mut app, false).expect_err("filtered special path must still be refused");
    assert_eq!(err, "frn does not commit a file with a filter attribute");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn g3b_ssh_runs_only_the_trusted_launcher_after_connect_and_never_the_ssh_or_helper_of_the_checkout() {
    let Some((w, h, url)) = g3b_repo("g3bssh", true) else { return };
    within(&spawned(move || {
        let (e, a, mut app) = (g3b_rev(&w, "HEAD~"), g3b_rev(&w, "HEAD"), App::new(w.clone()));
        let (evil, marks) =
            (format!("echo evil >> {}", h.join("marks").display()), || fs::read_to_string(h.join("marks")));
        fs::write(w.join(".git/inc"), format!("[credential]\n\thelper = !{evil}\n")).unwrap();
        assert!(g1_git(&w, &["config", "core.sshCommand", &evil]) && g1_git(&w, &["config", "include.path", "inc"]));
        assert!(g3b_alt_p(&mut app, &h, &[], 2).starts_with("Connect to origin? Enter / Esc"));
        assert!(marks().is_err(), "no call before Connect");
        let shown = format!("Push 1 commits? Enter / Esc\n{url}\nrefs/heads/review: {e} → {a}\n{a} two");
        _ = (assert_eq!(g3b_go(&mut app, &[2], 3), shown), assert_eq!(marks().unwrap(), "git-upload-pack\n"));
        assert_eq!(g3b_go(&mut app, &[3], u8::MAX), format!("Pushed {a}"));
        assert_eq!(marks().unwrap(), "git-upload-pack\ngit-receive-pack\n");
        assert_eq!(g3b_rev(&h.join("o.git"), "refs/heads/review"), a);
        // No status for the ref: the receiver may have the commits. Each call had the trusted helper alone.
        let fake = format!("004d{a} refs/heads/review\0report-status\n0000");
        _ = (fs::write(h.join("fake-git-receive-pack"), fake), g1_git(&w, &["commit", "-qm3", "--allow-empty"]));
        assert!(g3b_alt_p(&mut app, &h, &[2], 3).starts_with("Push 1 commits?"));
        assert_eq!(g3b_go(&mut app, &[3], u8::MAX), "origin may or may not have the commits. Alt-P to check");
        assert_eq!(fs::read_to_string(h.join("helpers")).unwrap(), "/usr/bin/true\n".repeat(4));
    }));
}

#[test]
fn g3b_exit_drains_a_checking_run_and_a_second_ctrl_q_stops_an_asked_push_that_keeps_its_slot_until_the_reap() {
    let Some((w, h, _)) = g3b_repo("g3bquit", true) else { return };
    within(&spawned(move || {
        let (reap, (ack, fds), mut app) = (h.join("reap"), std::sync::mpsc::channel(), App::new(w.clone()));
        let empty = || fs::read_dir(h.join("run")).unwrap().count() == 0;
        let alive = |b: &git::Bound| b.hold() == git::Held::Attached { ended: false };
        // The pidfd of the one git that runs once the launcher marked `m`; the earlier ones are reaped.
        let live = |m: &str| {
            let marked = || fs::read_to_string(h.join("marks")).unwrap_or_default().contains(m);
            let fd = || marked().then(|| fds.try_iter().map(git::Bound::Fd).find(alive)).flatten();
            (0..2000).find_map(|_| fd().or_else(|| (std::thread::sleep(Duration::from_millis(5)), None).1)).unwrap()
        };
        // Exit while Checking: the drain stops and reaps ls-remote and removes the transfer folder.
        fs::write(h.join("hang-git-upload-pack"), "").unwrap();
        app.git.gutter.hooks.1 = (Some((reap.clone(), ack.clone())), None);
        let ls = (g3b_alt_p(&mut app, &h, &[2], 1), live("git-upload-pack")).1;
        assert_eq!((app.git.quit(), ls.hold(), empty()), (None, git::Held::Released, true));
        app = App::new(w.clone());
        // A running push and a prompt: the first Ctrl-Q revokes both and latches quit, and git runs on.
        fs::rename(h.join("hang-git-upload-pack"), h.join("hang-git-receive-pack")).unwrap();
        app.git.gutter.hooks.1 = (Some((reap.clone(), ack)), None);
        _ = (g3b_alt_p(&mut app, &h, &[2, 3], 4), app.prompt = Some(Prompt::Delete(w.join("f"), None)));
        let push = live("git-receive-pack");
        ctrl(&mut app, 'q');
        let warned = g3a_msg(&mut app) == "a push runs: frn quits after it. Ctrl-Q again stops it";
        assert!(warned && app.prompt.is_none() && app.push.is_none() && !app.quit && alive(&push));
        // The second Ctrl-Q stops it. The slot and the latch stay until the held reap; then frn quits with the note.
        let _unhold = (Unhold(reap.clone()), hold(&reap), std::thread::sleep(crate::push::FRESH));
        _ = (ctrl(&mut app, 'q'), g2a_until(&mut app, |_| waiting(&reap) > 0 && !alive(&push)));
        assert_eq!((push.hold(), app.quit, app.git.gutter_free()), (git::Held::Attached { ended: true }, false, false));
        _ = (release(&reap), g2a_until(&mut app, |app| app.quit));
        let said = "origin may or may not have the commits. Alt-P to check (stopped, or over 120 seconds)";
        assert_eq!((push.hold(), app.git.quit().as_deref(), empty()), (git::Held::Released, Some(said), true));
        assert_eq!(g3b_rev(&h.join("o.git"), "refs/heads/review"), g3b_rev(&w, "HEAD~"));
    }));
}

#[test]
fn g3b_a_held_or_late_key_approves_no_step_and_a_quit_choice_holds_only_for_the_text_it_was_made_on() {
    use crate::push::{Bar, Link};
    use std::sync::{Arc, atomic::Ordering::Relaxed};
    let (mut app, links) = (App::new(fixture("g3bkeys")), [Arc::new(Link::default()), Arc::new(Link::default())]);
    let (bar, [one, two]) = (|step| Some(Bar { step, seen: true, ..Bar::default() }), &links);
    _ = (open_file(&mut app, "a.rs"), type_text(&mut app, "x"), app.push = bar(2));
    app.git.gutter.push = Some((one.clone(), std::thread::spawn(|| ())));
    // No paste or save under the push bar; only a fresh Enter on a drawn step approves it.
    _ = (app.paste("y"), ctrl(&mut app, 's'), app.push.as_mut().map(|b| b.seen = false));
    _ = (press(&mut app, KeyCode::Enter), draw_at(&mut app, 80, 20), press(&mut app, KeyCode::Enter));
    assert_eq!(one.go.load(Relaxed), 0);
    _ = (app.push = bar(3), press(&mut app, KeyCode::Enter), assert_eq!(one.go.load(Relaxed), 3));
    let dirty = app.doc.as_ref().is_some_and(|d| d.buf.dirty()) && !app.saving();
    assert_eq!((lines(&app)[0], dirty, app.push.as_ref().map(|b| b.step)), ("xfn main() {}", true, Some(4)));
    // A Discard choice, Ctrl-Q, and its repeat stop no push; an edit after the choice asks again at the end.
    _ = (app.push = None, app.prompt = Some(Prompt::Unsaved(Then::Quit)), confirm_prompt(&mut app, KeyCode::Char('d')));
    // A Ctrl-Q over FRESH after the choice would stop the push if the choice had counted as a press.
    std::thread::sleep(crate::push::FRESH + Duration::from_millis(50));
    _ = (ctrl(&mut app, 'q'), ctrl(&mut app, 'q'), assert!(!one.stop.load(Relaxed)), type_text(&mut app, "z"));
    _ = (one.show(crate::push::Step::Done(Ok("Pushed".into()))), app.poll_gutter(), assert!(!app.quit));
    assert_eq!((app.prompt.clone(), app.git.said.as_deref()), (Some(Prompt::Unsaved(Then::Quit)), Some("Pushed")));
    // an Enter replayed after the terminal closed approves nothing.
    _ = (app.push = bar(2), app.prompt = None, app.git.gutter.push = Some((two.clone(), std::thread::spawn(|| ()))));
    let mut keys = std::iter::once(crate::input::InputEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
    crate::drain(&mut app, || keys.next(), Duration::ZERO);
    assert_eq!((two.go.load(Relaxed), two.stop.load(Relaxed)), (0, true));
}

// `g4_job` and `g4_view` use plain git even in the namespace. `g4_app` runs only where frn can run git.
fn g4_repo(name: &str) -> Option<PathBuf> {
    let root = Some(fs::canonicalize(fixture(name)).unwrap()).filter(|r| g1_git(r, &["init", "-q"]));
    let root = root.or_else(|| (no_repo_here("g4"), None).1)?;
    let set = "[user]\nname=frn\nemail=frn@example.invalid\n[commit]\ngpgSign=false\n[core]\nhooksPath=.git/hooks\n";
    fs::write(root.join(".git/config"), fs::read_to_string(root.join(".git/config")).unwrap() + set).unwrap();
    Some(root)
}

fn g4_git<T>(root: &Path, then: impl FnOnce(crate::stage::Run) -> T) -> T {
    then(&|args: &[&str], paths: &[&std::ffi::OsStr], input: Option<fs::File>| {
        let mut git = crate::spawn::Command::new("git");
        git.current_dir(root).envs([("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_CONFIG_NOSYSTEM", "1")]);
        git.args(["--literal-pathspecs", "--no-optional-locks"]).args(args).args(paths);
        git.stdin(input.map_or_else(crate::spawn::Stdio::null, Into::into)).output().map_err(|e| e.to_string())
    })
}

fn g4_view(root: &Path, raw: &str, mode: u8) -> (String, Option<crate::stage::Key>) {
    let got = g4_git(root, |run| crate::stage::view(run, root, raw.as_ref(), mode, &|| false));
    let Some(git::Gut::Rows(rows, _, key)) = got else { return Default::default() };
    (rows.iter().map(|r| format!("{}{}|", r.0, r.3)).collect(), Some(key))
}

fn g4_job(root: &Path, raw: &str, act: (char, u8, usize), seen: Option<crate::stage::Key>) -> (String, usize) {
    let (seen, n) = (seen.or_else(|| g4_view(root, raw, act.1).1), std::cell::Cell::new(0));
    let got = g4_git(root, |run| {
        let write = |args: &[&str], paths: &[&std::ffi::OsStr], input| {
            (n.set(n.get() + 1), run(args, paths, input)?).1.status.success().then_some(()).ok_or("git failed".into())
        };
        crate::stage::job(run, &write, root, (raw.into(), act.0, act.1, act.2, seen))
    });
    (got.unwrap_or_else(|e| e), n.get())
}

fn g4_app(root: &Path, file: &str) -> Option<App> {
    (git_sandbox_here(root) || (no_repo_here("the g4 keys"), false).1).then_some(())?;
    git::STARTED.lock().unwrap().push((root.to_path_buf(), Vec::new()));
    let mut app = App::new_at(root.to_path_buf(), Some((root.join(file), None)));
    (g2a_until(&mut app, |app| app.doc.is_some() && app.git.source.is_some()), Some(app)).1
}

fn g4_key(app: &App) -> Option<crate::stage::Key> {
    let tag = app.gutter_tag().filter(|t| !app.git.pending(t));
    app.git.gut(tag.as_ref()).and_then(|g| if let git::Gut::Rows(_, _, key) = g { Some(key.clone()) } else { None })
}

fn g4_draw(app: &mut App, mode: u8, hunk: usize) {
    let root = app.tree.root.clone();
    _ = (app.diff.is_none().then(|| app.key(G2B_ALT_D)), app.git.start(&root));
    (0..(mode + 3 - app.diff.as_ref().unwrap().mode) % 3).for_each(|_| press(app, KeyCode::Tab));
    let want = g4_view(&root, app.diff.as_ref().unwrap().path.strip_prefix(&root).unwrap().to_str().unwrap(), mode);
    g2a_until(app, |app| g4_key(app) == want.1 && app.git.gutter_free());
    let at = want.0.split('|').enumerate().filter(|r| r.1.starts_with('@')).nth(hunk.wrapping_sub(1));
    _ = (app.diff.as_mut().unwrap().sel = at.map_or(0, |r| r.0), draw_at(app, 100, 30));
}

fn g4_hit(app: &mut App, c: char, mods: KeyModifiers) -> String {
    _ = (app.msg = None, app.key(KeyEvent::new(KeyCode::Char(c), mods)));
    (g2a_until(app, |app| app.msg.is_some() && app.git.gutter_free()), g3a_msg(app)).1
}

fn g4_press(root: &Path, a: Option<&mut App>, act: (char, u8, usize), k: Option<crate::stage::Key>) -> (String, usize) {
    let Some(app) = a else { return g4_job(root, "f", act, k) };
    let note = g4_hit(app, act.0, KeyModifiers::NONE);
    let write = |s: &&String| ["add", "apply", "reset", "restore"].contains(&s.as_str());
    (note, git::STARTED.lock().unwrap().iter().filter(|r| r.0 == root).flat_map(|r| &r.1).filter(write).count())
}

#[test]
fn g4_s_and_u_move_hunk_two_exactly_after_an_earlier_line_count_edit_and_refuse_in_all() {
    within(&spawned(|| {
        let Some(root) = g4_repo("g4hunk") else { return };
        let (f, git) = (root.join("f"), |args: &[&str]| assert!(g1_git(&root, args), "{args:?}"));
        _ = (fs::write(&f, "a\nb\nc\nd\nend"), git(&["add", "f"]), git(&["commit", "-qm", "A"]));
        let disk = (fs::write(&f, "a\nB1\nB2\nc\nd\nEND"), "a\nB1\nB2\nc\nd\nEND").1;
        // A stage writes no commit, so commit.gpgSign does not stop the keys.
        git(&["config", "commit.gpgSign", "true"]);
        for mut app in std::iter::once(None).chain(g4_app(&root, "f").map(Some)) {
            for (u, want) in [(0, "a\nb\nc\nd\nEND"), (1, "a\nB1\nB2\nc\nd\nend")] {
                let act = (git(&[["read-tree", "add"][u], ["HEAD", "f"][u]]), (['s', 'u'][u], u as u8, 2)).1;
                let note = (app.as_mut().map(|app| g4_draw(app, act.1, 2)), g4_press(&root, app.as_mut(), act, None)).1;
                let got = [note.0, g3a_out(&root, &["show", ":f"]), fs::read_to_string(&f).unwrap()];
                assert_eq!(got, [["staged the hunk", "unstaged the hunk"][u], want, disk]);
            }
            let all = app.as_mut().map(|a| ['s', 'u'].map(|k| (g4_draw(a, 2, 1), g4_hit(a, k, KeyModifiers::NONE)).1));
            assert!(all.iter().flatten().all(|n| n == "s stages in [unstaged] and u unstages in [staged]"), "{all:?}");
        }
    }));
}

#[test]
fn g4_a_change_after_the_draw_refuses_with_no_write_and_the_view_refreshes() {
    within(&spawned(|| {
        let Some(root) = g4_repo("g4stale") else { return };
        let (f, index) = (root.join("f"), root.join(".git/index"));
        let set = |t: &str, add: bool| assert!(fs::write(&f, t).is_ok() && (!add || g1_git(&root, &["add", "f"])));
        _ = (set("1\n2\n3\n", true), assert!(g1_git(&root, &["commit", "-qm", "A"])));
        for mut app in std::iter::once(None).chain(g4_app(&root, "f").map(Some)) {
            _ = (set("1\n2\nB\n", true), set("1\n2\nC\n", false));
            // After the draw: s the index outside the hunk; S the disk (stat-dirty, clean); U HEAD; U disk B → C.
            for (n, (key, mode)) in "sSUU".chars().zip([0, 0, 1, 1]).enumerate() {
                let seen = (app.as_mut().map(|app| g4_draw(app, mode, 1)), g4_view(&root, "f", mode).1).1;
                match n {
                    0 => _ = (set("X\n2\nB\n", true), set("1\n2\nC\n", false)),
                    1 => (set("X\n2\nB\n", false), fs::File::open(&f).unwrap().set_modified(UNIX_EPOCH).unwrap()).0,
                    2 => assert!(g1_git(&root, &["commit", "-q", "--only", "--allow-empty", "-m", "A2"])),
                    _ => set("X\n2\nC\n", false),
                }
                let (base, want) = (fs::read(&index).unwrap(), g4_view(&root, "f", mode).1);
                let got = (g4_press(&root, app.as_mut(), (key, mode, 1), seen), fs::read(&index).unwrap() == base);
                assert_eq!(got, ((String::from("changed: diff refreshed"), 0), true), "case {n}");
                _ = app.as_mut().map(|app| g2a_until(app, |app| g4_key(app) == want));
            }
        }
    }));
}

#[test]
fn g4_s_and_u_take_empty_intent_deleted_and_mode_only_files_and_refuse_links_and_collisions() {
    within(&spawned(|| {
        let Some(root) = g4_repo("g4kinds") else { return };
        let (git, e, staged) = (|args: &[&str]| assert!(g1_git(&root, args), "{args:?}"), "e[*]?", "staged the file");
        let (ls, job) = (|| g3a_out(&root, &["ls-files", "--stage"]), |p, k, m| g4_job(&root, p, (k, m, 0), None).0);
        let (rows, new) = (|p, m| g4_view(&root, p, m).0, "the file is new or gone: use S or U");
        // An empty file named with pathspec metacharacters, in an unborn repo with no index; then intent-to-add.
        _ = (fs::write(root.join(e), ""), fs::write(root.join("n"), "n\n"), assert!(!root.join(".git/index").exists()));
        let entry = format!("100644 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 0\t{e}\n");
        assert_eq!([rows(e, 0), job(e, 'S', 0), ls()], ["#new file 100644|", staged, &entry]);
        git(&["add", "-N", "n"]);
        let intent = [rows("n", 1), job("n", 'u', 1), job("n", 'S', 0), job("n", 'U', 1), ls()];
        assert_eq!(intent, ["", new, staged, "unstaged the file", &entry]);
        _ = (["d", "t"].map(|d| fs::create_dir(root.join(d))), ["c", "d/x", "t/y"].map(|p| fs::write(root.join(p), p)));
        _ = (git(&["add", "-A"]), git(&["commit", "-qm", "one"]), git(&["rm", "-q", "--cached", "n"]));
        // With a HEAD entry its absent index differs from HEAD and the disk, so S and U refuse too.
        let full = (git(&["add", "-N", "n"]), ls()).1;
        let refused = [rows("n", 1), job("n", 'u', 1), job("n", 'S', 0), job("n", 'U', 1), ls()];
        assert_eq!(refused, ["#deleted file 100644|@@ -1,1 +0,0 @@|-n|", new, "use the hunks", "use the hunks", &full]);
        let full = (git(&["add", "n"]), fs::remove_file(root.join(e)), fs::remove_dir_all(root.join("d")), ls()).3;
        fs::set_permissions(root.join("c"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let got = [rows(e, 0), rows("c", 0), job(e, 'S', 0), job("c", 'S', 0), job("d/x", 'S', 0)];
        assert_eq!(got, ["#deleted file 100644|", "#mode 100644 → 100755|", staged, staged, staged]);
        let line = |p: &str| full.lines().find(|l| l.ends_with(&format!("\t{p}"))).unwrap().to_string() + "\n";
        let c = line("c").replace("100644", "100755");
        assert_eq!(ls(), full.replace(&line(e), "").replace(&line("d/x"), "").replace(&line("c"), &c));
        // A binary disk file shows its note as a header row for S, and [staged] and u read no disk text.
        let u =
            (fs::write(root.join("n"), "N\n"), git(&["add", "n"]), fs::write(root.join("n"), "\0"), job("n", 'S', 0)).3;
        let bin = [u, rows("n", 1), g4_job(&root, "n", ('u', 1, 1), None).0, rows("n", 0), job("n", 'S', 0)];
        assert_eq!(bin, ["use the hunks", "@@ -1,1 +1,1 @@|-n|+N|", "unstaged the hunk", "#binary file, 1 B|", staged]);
        // A path with no stage-0 record, a conflict, has no view and no stage key.
        let info = format!("100644 {} 1\tk\n100644 {0} 3\tk\n", &entry[7..47]);
        let add = g4_git(&root, |run| run(&["update-index", "--index-info"], &[], git::stdin_of(info.as_bytes()).ok()));
        let (made, no) = (fs::write(root.join("k"), "k\n"), "frn does not stage a file with a conflict");
        assert_eq!([rows("k", 0), job("k", 'S', 0), job("k", 'U', 1)], ["", no, no]);
        assert!(add.is_ok_and(|o| o.status.success()) && made.is_ok());
        git(&["update-index", "--force-remove", "k"]);
        // With the keys: a path beneath a link has no view, and a file over a tracked folder refuses; the index stays.
        _ = (fs::create_dir(root.join("L")), fs::write(root.join("L/x"), "x"), fs::remove_dir_all(root.join("t")));
        _ = (std::os::unix::fs::symlink("L", root.join("d")), fs::write(root.join("t"), "t"));
        let (Some(mut app), before) = (g4_app(&root, "d/x"), ls()) else { return };
        let link = "no diff: frn does not compare this path";
        _ = (app.key(G2B_ALT_D), g2a_until(&mut app, |app| g2b_view(app).0 == link), draw_at(&mut app, 100, 30));
        let link = g4_hit(&mut app, 'S', KeyModifiers::NONE);
        _ = (press(&mut app, KeyCode::Esc), app.focus = Focus::Tree, pick(&mut app, "t"));
        let got = [link, g4_hit(&mut app, 's', KeyModifiers::ALT), ls()];
        assert_eq!(got, ["the diff has no current rows", "t/y is a file and a folder across the scope", &before]);
        // A new file in a folder that took the place of a tracked file c refuses too, so git add keeps c (1b-4).
        _ = (fs::remove_file(root.join("c")), fs::create_dir(root.join("c")), fs::write(root.join("c/z"), "z"));
        let Some(mut app) = g4_app(&root, "c/z") else { return };
        let got = (g4_draw(&mut app, 0, 0), [g4_hit(&mut app, 'S', KeyModifiers::NONE), ls()]).1;
        assert_eq!(got, ["c/z is a file and a folder across the scope", &before]);
    }));
}

#[test]
fn g4_crlf_refuses_a_hunk_and_s_stages_the_clean_blob_and_the_stage_keys_take_their_encodings() {
    within(&spawned(|| {
        let Some(root) = g4_repo("g4crlf") else { return };
        let (alt, shift, none) = (KeyModifiers::ALT, KeyModifiers::SHIFT, KeyModifiers::NONE);
        let hit = |app: &mut App, c, m| (app.msg = None, app.key(KeyEvent::new(KeyCode::Char(c), m)), g3a_msg(app)).2;
        // Also in the namespace: Alt-s and Alt-u take a tree file only; the diff takes three encodings of S and of U.
        let mut app = App::new(root.clone());
        // In the commit bar a repeated Enter does not commit, and only a fresh plain Tab switches.
        let (fresh, repeat) = (crate::event::KeyEventKind::Press, crate::event::KeyEventKind::Repeat);
        let ev = |app: &mut App, code, m, kind| app.key(KeyEvent::new_with_kind(code, m, kind));
        let bar = |app: &mut App, c, m, k| (ev(app, c, m, k), app.commit.as_ref().map(|b| (b.only, b.step))).1;
        _ = (open_file(&mut app, "a.rs"), app.git.source = Some(git::Source::default()), app.key(G3A_ALT_C));
        _ = app.commit.as_mut().map(|c| (c.step, c.only, c.seen) = (2, Some(true), true));
        let (tab, enter, ctl) = (KeyCode::Tab, KeyCode::Enter, KeyModifiers::CONTROL);
        let keys = [(enter, none, repeat), (tab, ctl, fresh), (tab, none, repeat), (tab, none, fresh)];
        assert_eq!(keys.map(|(c, m, k)| bar(&mut app, c, m, k)), [true, true, true, false].map(|o| Some((Some(o), 2))));
        _ = (press(&mut app, KeyCode::Esc), type_text(&mut app, "x"), g2a_until(&mut app, |app| app.git.gutter_free()));
        // A repeated Alt-s is spent, not typed.
        let text = (app.doc.as_ref().unwrap().buf.text(), ev(&mut app, KeyCode::Char('s'), alt, repeat)).0;
        let mut got = (assert_eq!(app.doc.as_ref().unwrap().buf.text(), text), vec![hit(&mut app, 's', alt)]).1;
        _ = (app.focus = Focus::Tree, pick(&mut app, "A"), got.push(hit(&mut app, 'u', alt)), pick(&mut app, "a.rs"));
        got.extend([hit(&mut app, 's', alt), hit(&mut app, 'u', alt), hit(&mut app, 's', alt | shift)]);
        let keys = (app.key(G2B_ALT_D), [('S', none), ('S', shift), ('s', shift), ('U', none), ('U', shift)]).1;
        got.extend(keys.into_iter().chain([('u', shift), ('s', alt)]).map(|(c, m)| hit(&mut app, c, m)));
        let (file, wait) = ("select a file in the tree to stage it", "save your changes first, then stage");
        let (rows, staged) = ("the diff has no current rows", "staged the file");
        assert_eq!(got, [file, file, wait, wait, "", rows, rows, rows, rows, rows, rows, ""]);
        // A CRLF hunk refuses and S stages its clean blob; a legacy CRLF index blob stays with S, past a stash header.
        let (f, g, git) = (root.join("f"), root.join("g"), |args: &[&str]| assert!(g1_git(&root, args), "{args:?}"));
        _ = (fs::write(&f, "a\nb\n"), fs::write(&g, "x\ny\n"), git(&["add", "f", "g"]), git(&["commit", "-qm", "A"]));
        _ = (fs::write(&g, "x\r\ny\r\n"), git(&["add", "g"]), fs::write(root.join(".gitattributes"), "* text=auto\n"));
        _ = (fs::write(&g, "x\r\ny\r\n"), fs::write(&f, "a\r\nB\r\n"));
        _ = (git(&["config", "status.showStash", "1"]), git(&["update-ref", "--create-reflog", "refs/stash", "@"]));
        let (show, refused) = (|p| g3a_out(&root, &["show", p]), "line endings convert here: stage the file");
        assert_eq!(g4_job(&root, "f", ('s', 0, 1), None), (refused.into(), 0));
        let job = |p, k| g4_job(&root, p, (k, u8::from(k == 'U'), 0), None).0;
        let got = [job("f", 'S'), job("g", 'S'), show(":f"), show(":g"), job("g", 'U'), show(":g")];
        assert_eq!(got, [staged, staged, "a\nB\n", "x\r\ny\r\n", "unstaged the file", "x\ny\n"]);
        assert_eq!([&f, &g].map(|p| fs::read_to_string(p).unwrap()), ["a\r\nB\r\n", "x\r\ny\r\n"]);
        // With the keys: the hunk refuses in [unstaged], and each encoding of S stages the file from [all].
        let Some(mut app) = g4_app(&root, "f") else { return };
        let keys = [(0, 's', none), (2, 'S', none), (2, 'S', shift), (2, 's', shift)];
        let got = keys.map(|(mode, c, m)| (g4_draw(&mut app, mode, 1), g4_hit(&mut app, c, m)).1);
        assert_eq!(got, [refused, staged, staged, staged]);
    }));
}

#[test]
fn g4_staged_only_refuses_a_staged_path_outside_its_scope_and_then_commits_the_staged_blob() {
    within(&spawned(|| {
        let Some(root) = g4_repo("g4only") else { return };
        let (m, git) = (root.join("m"), |args: &[&str]| assert!(g1_git(&root, args), "{args:?}"));
        _ = (fs::write(&m, "staged\n"), fs::write(root.join("o"), "o\n"), git(&["add", "m", "o"]));
        let state = || [g3a_out(&root, &["rev-parse", "-q", "--verify", "HEAD"]), g3a_out(&root, &["ls-files", "-s"])];
        let (before, Some(mut app)) = ((fs::write(&m, "disk\n"), state()).1, g4_app(&root, "m")) else { return };
        // On an unborn HEAD a mixed file commits its staged version by default, and that commit takes the whole index.
        let commit = |app: &mut App| {
            let rows = g3a_check(app, false);
            assert_eq!((rows, app.commit.as_ref().and_then(|c| c.only)), (Ok("A m\n".into()), Some(true)));
            _ = (app.commit.as_mut().unwrap().field = pathbar::Bar::new("c".into()), draw_at(app, 100, 30));
            (press(app, KeyCode::Enter), g2a_until(app, |app| app.commit.is_none()), g3a_msg(app)).2
        };
        assert_eq!((commit(&mut app), state() == before), ("staged changes outside the scope".into(), true));
        // As git commit --only does, a staged-only commit refuses while a cherry-pick (or a merge) is there.
        let (cp, op) = (root.join(".git/CHERRY_PICK_HEAD"), "frn does not commit while .git/CHERRY_PICK_HEAD is there");
        _ = (git(&["rm", "-q", "--cached", "o"]), fs::write(&cp, "x"), assert_eq!(commit(&mut app), op));
        _ = (fs::remove_file(&cp), assert_eq!(commit(&mut app), "committed"));
        assert_eq!([g3a_out(&root, &["show", "HEAD:m"]), fs::read_to_string(&m).unwrap()], ["staged\n", "disk\n"]);
        // A staged path outside the scope offers no staged-only commit, once the bar binds the new HEAD.
        g2a_until(&mut app, |app| app.git.source.as_ref().is_some_and(|s| s.id.2.is_some()));
        _ = (git(&["add", "o"]), assert_eq!(g3a_check(&mut app, false), Ok("M m\n".into())));
        assert_eq!(app.commit.as_ref().map(|c| c.only), Some(None));
    }));
}
