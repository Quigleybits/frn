use super::*;

#[test]
fn git_skips_the_old_path_of_a_rename_in_either_column() {
    // B42: a rename in the work tree column (an intent-to-add file) also has the old path in the next item.
    let top = PathBuf::from("top");
    let out = b"2 .R N... 100644 100644 100644 h h R100 moved.txt\0ab c.txt\x002 RM N... 100644 100644 100644 h h R90 x.txt\0de f.txt\0";
    let marks = git::parse(&top, out).0;
    assert!(!marks.contains_key(&top.join("c.txt")) && !marks.contains_key(&top.join("f.txt")), "B42: {marks:?}");
    assert!(marks.contains_key(&top.join("moved.txt")) && marks.contains_key(&top.join("x.txt")));
}

#[test]
fn git_marks_match_a_name_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
    let top = PathBuf::from("/top");
    let marks = git::parse(&top, b"? d/caf\xe9.txt\0").0;
    assert!(marks.contains_key(&top.join("d").join(name)), "B41: {marks:?}");
    // A repo in a folder whose name is not UTF-8.
    let root = fixture("nonutf8").join(std::ffi::OsStr::from_bytes(b"r\xff"));
    fs::create_dir_all(&root).unwrap();
    if !git_ok(&root, &["init", "-q"]) {
        return no_repo_here("the repo half of this test");
    }
    if !git_sandbox_here(&root) {
        return;
    }
    fs::write(root.join(name), "new\n").unwrap();
    let mut app = App::new(root.clone());
    git_idle(&mut app);
    assert_eq!(app.git.mark(&root.join(name), false), Some(Mark::New), "B41: {:?}", app.git.marks);
    let _ = fs::remove_dir_all(root.parent().unwrap());
}

#[test]
fn a_closed_chain_refreshes_when_a_folder_in_it_changes() {
    let root = fixture("closedchain");
    fs::create_dir_all(root.join("c").join("d")).unwrap();
    let mut tree = Tree::new(root.clone());
    assert_eq!(names(&tree), ["A", "b", "c/d", "a.rs", "z.toml"]);
    // Wait past filesystem mtime tick granularity so each change bumps mtime reliably.
    let tick = || std::thread::sleep(std::time::Duration::from_millis(40));
    tick();
    fs::write(root.join("c").join("g.txt"), "").unwrap();
    assert!(tree.refresh(), "B54: a new file in c");
    assert_eq!(names(&tree), ["A", "b", "c", "a.rs", "z.toml"]);
    tick();
    fs::remove_file(root.join("c").join("g.txt")).unwrap();
    assert!(tree.refresh());
    tick();
    fs::write(root.join("c").join("d").join("h.txt"), "").unwrap();
    assert!(tree.refresh(), "B54: a new file in d");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn new_and_rename_run_git_at_once() {
    let root = fixture("gitnow");
    if !git_sandbox_here(&root) {
        return;
    }
    let mut app = App::new(root.clone());
    git_idle(&mut app);
    ctrl(&mut app, 'n');
    type_text(&mut app, "x.txt");
    press(&mut app, KeyCode::Enter);
    assert!(app.git.busy(), "B44: a new file runs git at once");
    git_idle(&mut app);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("x.txt"));
    press(&mut app, KeyCode::F(2));
    type_text(&mut app, "y");
    press(&mut app, KeyCode::Enter);
    assert!(app.tree.rows.iter().any(|r| r.name == "x.txty"));
    assert!(app.git.busy(), "B44: a rename runs git at once");
    git_idle(&mut app);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_o_to_a_file_outside_the_root_makes_its_folder_the_root() {
    let root = std::fs::canonicalize(fixture("backroot")).unwrap();
    let mut app = App::new(root.clone());
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Enter);
    bar_type(&mut app, "A");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.tree.root, root.join("A"));
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("a.rs")), "the open file stays open");
    pick(&mut app, "inner.md");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("A").join("inner.md")));
    ctrl(&mut app, 'o');
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("a.rs")));
    assert_eq!(app.tree.root, root, "B32: the root is the folder of the file");
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("a.rs"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_start_error_shows_control_characters_as_escapes() {
    let error = crate::resolve("no\u{1b}]0;x\u{7}folder".as_ref()).unwrap_err();
    assert!(!error.chars().any(char::is_control), "B14: {error:?}");
    assert!(error.starts_with(r"no\u{1b}]0;x\u{7}folder: "), "{error}");
}

#[test]
fn the_linux_trash_folders_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let root = fixture("trashmode");
    let trash = root.join("new").join("Trash");
    crate::trash::put_in(&root.join("a.rs"), &trash).unwrap();
    for dir in [trash.clone(), trash.join("files"), trash.join("info")] {
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "B11: {dir:?} has mode {mode:o}");
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_git_run_stops_at_its_time_limit_or_on_a_stop() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    let slow = || {
        let mut cmd = crate::spawn::Command::new("sleep");
        cmd.args(["30"]);
        cmd
    };
    let stop = AtomicBool::new(false);
    let start = Instant::now();
    assert!(git::finish(slow(), by(Duration::from_millis(300)), &stop).is_none(), "B20: the limit ends the run");
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    stop.store(true, Ordering::Relaxed);
    let start = Instant::now();
    assert!(git::finish(slow(), by(Duration::from_secs(60)), &stop).is_none(), "B20: a stop ends the run");
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    let mut quick = crate::spawn::Command::new("git");
    quick.arg("--version");
    if let Some(out) = git::finish(quick, by(Duration::from_secs(10)), &AtomicBool::new(false)) {
        assert!(out.status.success() && out.stdout.starts_with(b"git version"));
    }
}

#[test]
fn a_git_run_over_the_time_limit_keeps_the_old_colors_and_says_so_once() {
    let root = std::fs::canonicalize(fixture("gitslow")).unwrap();
    fs::remove_dir_all(root.join(".git")).unwrap();
    if !git_ok(&root, &["init", "-q"]) {
        return no_repo_here("this test");
    }
    if !git_sandbox_here(&root) {
        return;
    }
    assert!(git_ok(&root, &["add", "."]) && git_ok(&root, &["commit", "-q", "-m", "one"]));
    fs::write(root.join("a.rs"), "changed\n").unwrap();
    let mut app = App::new(root.clone());
    git_idle(&mut app);
    assert_eq!(app.git.mark(&root.join("a.rs"), false), Some(Mark::Changed));
    app.git.limit = Some(std::time::Duration::ZERO);
    ctrl(&mut app, 'n');
    type_text(&mut app, "n.txt");
    press(&mut app, KeyCode::Enter);
    git_idle(&mut app);
    let note = app.msg.clone().map(|m| m.0).unwrap_or_default();
    assert_eq!(note, "git status took over 10 seconds, so the git colors are old", "B20");
    assert_eq!(app.git.mark(&root.join("a.rs"), false), Some(Mark::Changed), "the old colors stay");
    assert!(app.git.marks.keys().all(|p| !p.ends_with("n.txt")), "no part of the late run");
    ctrl(&mut app, 's');
    git_idle(&mut app);
    assert!(app.msg.as_ref().is_none_or(|m| !m.0.contains("10 seconds")), "once: {:?}", app.msg);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_git_worker_that_never_sends_still_wakes_the_loop_and_retires_at_the_deadline() {
    // A worker blocked before it can send writes no wake, so `wake_in` carries the watchdog.
    let root = fixture("githeld");
    let mut app = App::new(root.clone());
    git_idle(&mut app);
    app.msg = None;
    let limit = Duration::from_millis(100);
    let _held = app.git.start_held(limit);
    let wait = app.wake_in(Instant::now()).expect("the watchdog is scheduled");
    assert!(wait <= limit + Duration::from_millis(500), "{wait:?}");
    assert!(wait >= limit, "{wait:?}");
    assert!(!app.poll_git(), "no change before the deadline");
    std::thread::sleep(wait);
    assert!(app.poll_git(), "the watchdog fires at the time that wake_in gave");
    assert!(!app.git.busy(), "the run slot is free again");
    let note = app.msg.clone().map(|m| m.0).unwrap_or_default();
    assert_eq!(note, "git status took over 10 seconds, so the git colors are old");
    assert_eq!(app.git.watchdog_at(), None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_path_lookup_or_folder_read_whose_thread_did_not_start_still_ends() {
    // A lost sender is an outcome, so the note and the completion do not wait forever.
    let root = fixture("lostlookup");
    let mut app = App::new(root.clone());
    let (tx, rx) = crate::slow::once();
    drop(tx);
    app.going = Some(("nowhere".into(), rx, false, None));
    app.poll(&|| false);
    assert!(app.going.is_none(), "the lookup ended");
    let note = app.msg.clone().map(|m| m.0).unwrap_or_default();
    assert_eq!(note, "cannot open the path: frn could not start the lookup");

    let mut bar = pathbar::Bar::new(String::new());
    drop(bar.start_held(root.clone()));
    assert!(bar.busy());
    assert!(bar.poll(&root), "the read ended with no names");
    assert!(!bar.busy());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn git_gets_home_and_xdg_config_home_only_as_absolute_paths() {
    // git goes to the repo before it reads its config, so a relative HOME or XDG_CONFIG_HOME would make
    // a file of the checkout the global config of the user.
    use std::ffi::OsString;
    assert_eq!(crate::git::kept(Some(OsString::from("/home/u"))), Some(OsString::from("/home/u")));
    for value in ["", ".", "home", "./x", "../x"] {
        assert_eq!(crate::git::kept(Some(OsString::from(value))), None, "{value:?}");
    }
    assert_eq!(crate::git::kept(None), None);
}

#[test]
fn only_a_missing_git_means_no_git_and_each_new_cause_of_a_git_failure_shows_once() {
    // a setup failure keeps the marks and says why, also after a recovery and for a second cause.
    assert!(matches!(crate::sandbox::sandbox_for(std::path::Path::new("/nonexistent/frn-git")), Err(None)));
    // with no git, a host where frn cannot reap its children shows no note either. An owed check child still gets its
    // waits then, and no check starts; each lookup checks once before looking up.
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    static CALLS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
    fn denied(check: bool) -> Result<(), String> {
        CALLS[usize::from(check)].fetch_add(1, SeqCst);
        if check { Err("denied".to_string()) } else { Ok(()) }
    }
    assert!(matches!(crate::sandbox::git_with(std::path::Path::new("/nonexistent/frn-git"), denied), Err(None)));
    assert_eq!(CALLS.each_ref().map(|calls| calls.load(SeqCst)), [1, 0], "the waits of an owed child, and no check");
    // The test binary is there, but the user can change it, so it is no program for the sandbox.
    assert!(matches!(crate::sandbox::sandbox_for(std::path::Path::new("/proc/self/exe")), Err(Some(_))));
    // The waits come before the lookup: here they make the program, so the lookup finds a file of the user, which it
    // refuses. A lookup before the waits finds no program.
    thread_local! {
        static PROGRAM: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
    }
    fn makes(check: bool) -> Result<(), String> {
        assert!(!check, "no sandbox, so no check");
        PROGRAM.with_borrow(|made| std::fs::write(made.as_ref().expect("the path"), b"")).map_err(|e| e.to_string())
    }
    let dir = private_dir("lookup-order");
    let program = dir.join("git");
    PROGRAM.set(Some(program.clone()));
    assert!(matches!(crate::sandbox::git_with(&program, makes), Err(Some(_))), "the lookup after the waits");
    assert!(program.exists(), "the waits ran");
    std::fs::remove_dir_all(&dir).expect("the test folder");
    // The note belongs to the Git of one root, and each run sets it, so the steps need no fork.
    let root = std::path::Path::new("/");
    let held = || Duration::from_secs(10);
    let fail = |git: &mut Git, why: &str| {
        git.start_held(held()).send(Err(git::Fail::Start(why.into())));
        git.poll(root);
    };
    let mut repo = Git::default();
    fail(&mut repo, "a");
    assert_eq!(repo.take_note().as_deref(), Some("no git colors: a"));
    assert_eq!(repo.take_note(), None, "once");
    fail(&mut repo, "a");
    assert_eq!(repo.take_note(), None, "the same cause shows once");
    repo.marks.insert("/x".into(), Mark::Changed);
    fail(&mut repo, "b");
    assert_eq!(repo.take_note().as_deref(), Some("the git colors can be old: b"), "with marks, they stay");
    repo.start_held(held()).send(Ok(Default::default()));
    repo.poll(root);
    assert!(!repo.failing && repo.take_note().is_none(), "a run that works clears the note");
    fail(&mut repo, "a");
    assert_eq!(repo.take_note().as_deref(), Some("no git colors: a"), "the same cause after a run that works");
    // A run that comes during a run waits for the retry time when that run fails.
    let send = repo.start_held(held());
    repo.start(root);
    send.send(Err(git::Fail::Start("c".into())));
    repo.poll(root);
    assert!(!repo.busy(), "a queued run waits for the retry time after a failure");
    // The failure of a run of the old root does not reach the Git of the new root.
    let send = repo.start_held(held());
    let mut new = repo.renew();
    send.send(Err(git::Fail::Start("old".into())));
    assert!(!new.poll(root) && new.take_note().is_none() && !new.failing);
}

#[test]
fn quit_waits_for_two_held_git_runs_under_one_shared_deadline() {
    // Git::quit gives the base and the ahead receives one end time, so two held runs take 500 ms, not 1 s.
    let mut repo = Git::default();
    let (_base, _ahead) = (repo.start_held(Duration::from_secs(60)), repo.hold_ahead(Duration::from_secs(60)));
    let start = Instant::now();
    repo.quit();
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(500) && took < Duration::from_millis(900), "{took:?}");
}

#[test]
fn at_most_two_git_workers_live_also_across_a_new_root() {
    // workers that still end, such as ones on a dead mount, hold no more threads and children.
    use std::sync::{Arc, atomic::AtomicBool, atomic::Ordering};
    let root = fixture("gitworkers");
    let hold = Arc::new(AtomicBool::new(true));
    let mut repo = Git::default();
    repo.hold = Some(hold.clone());
    repo.start(&root);
    let mut repo = repo.renew();
    repo.hold = Some(hold.clone());
    repo.start(&root);
    assert_eq!(repo.workers(), 2);
    let mut repo = repo.renew();
    repo.start(&root);
    assert!(!repo.busy() && repo.failing, "a third worker does not start");
    assert_eq!(repo.take_note().as_deref(), Some("no git colors: 2 earlier git runs have not ended"));
    hold.store(false, Ordering::Release);
    let end = Instant::now() + Duration::from_secs(20);
    while repo.workers() > 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(repo.workers(), 0, "the workers of the old roots end and give their places back");
    repo.start(&root);
    assert!(repo.busy(), "a run starts again");
    repo.quit();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_git_child_that_stalls_before_exec_ends_by_its_alarm_soon_after_the_deadline() {
    // the spawn of frn waits while the child makes its sandbox, so it cannot stop a stalled setup.
    // The alarm of `git::arm` ends the child, so the spawn and the run end soon after the deadline.
    let mut cmd = crate::spawn::Command::new("/usr/bin/true");
    let end = by(Duration::from_millis(500));
    crate::git::arm(&mut cmd, end);
    // SAFETY: the step only sleeps, which is safe between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            std::thread::sleep(Duration::from_secs(30));
            Ok(())
        })
    };
    let start = Instant::now();
    let out = crate::git::finish_capped(cmd, end, &std::sync::atomic::AtomicBool::new(false), 1000);
    assert_eq!(out.map(|o| o.is_some()), Ok(false), "a run past its deadline gives no output");
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
}

#[test]
fn a_git_child_ends_with_the_thread_of_frn_that_started_it_also_in_a_new_user_namespace() {
    // a git child must not outlive frn, also when frn ends by a signal and runs no `quit`. The
    // parent-death signal of `git::arm` stays through `unshare(CLONE_NEWUSER)` and exec.
    let ticket = crate::kill::Ticket::take();
    assert!(ticket.kept(), "Linux keeps the children of the test until their reap");
    // A host or a namespace that makes no new user namespace cannot run this test, and a strict run must. The probe
    // makes only the unshare, so a skip is for that lack and not for another failure of the spawn.
    let mut probe = crate::spawn::Command::new("/usr/bin/true");
    // SAFETY: unshare takes integer flags, and the child of a fork has one thread, as a new user namespace needs.
    unsafe {
        probe.pre_exec(|| {
            if libc::unshare(libc::CLONE_NEWUSER) == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
        })
    };
    if let Err(e) = probe.status() {
        let lack =
            matches!(e.raw_os_error(), Some(libc::EPERM | libc::EACCES | libc::ENOSPC | libc::EUSERS | libc::EINVAL));
        assert!(lack && !crate::sandbox::strict(), "this host must make a new user namespace: {e}");
        return eprintln!("this host makes no new user namespace here ({e}): this test did not run");
    }
    let spawned = std::thread::spawn(|| {
        let mut cmd = crate::spawn::Command::new("sleep");
        cmd.arg("30");
        crate::git::arm(&mut cmd, by(Duration::from_secs(60)));
        // SAFETY: unshare takes integer flags, and the child of a fork has one thread, as a new user namespace needs.
        unsafe {
            cmd.pre_exec(|| {
                if libc::unshare(libc::CLONE_NEWUSER) == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
            })
        };
        cmd.spawn().map(|child| child.id())
    })
    .join()
    .unwrap();
    let pid = spawned.expect("the spawn after the probe");
    let mut owned = ticket.own(pid);
    let end = Instant::now() + Duration::from_secs(5);
    let mut status = 0;
    let got = loop {
        // SAFETY: waitpid with WNOHANG for the child of this test, with a live status word.
        let rc = unsafe { libc::waitpid(pid as i32, &mut status, libc::WNOHANG) };
        if rc != 0 || Instant::now() >= end {
            break rc;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if got == 0 {
        // The test failed: the guard stops the child that the test owns, and the test reaps it.
        if crate::kill::signal_pid(&mut owned, libc::SIGKILL).is_ok() {
            // SAFETY: as above, without WNOHANG.
            unsafe { libc::waitpid(pid as i32, &mut status, 0) };
        }
    }
    owned.lose();
    assert_eq!(got, pid as i32, "the child ended when its thread ended");
    assert!(libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGKILL, "{status:#x}");
}

#[test]
fn a_git_run_over_the_output_cap_keeps_the_old_colors_and_says_why() {
    // output over the cap is a failure, not a clean repo, so the marks of the last run stay.
    let root = std::fs::canonicalize(fixture("gitcap")).unwrap();
    if !git_fixture(&root) || !git_sandbox_here(&root) {
        return;
    }
    assert!(git_ok(&root, &["add", "."]) && git_ok(&root, &["commit", "-q", "-m", "one"]));
    fs::write(root.join("a.rs"), "changed\n").unwrap();
    let mut app = App::new(root.clone());
    git_idle(&mut app);
    assert_eq!(app.git.mark(&root.join("a.rs"), false), Some(Mark::Changed));
    app.git.cap = Some(10);
    app.git.start(&root);
    git_idle(&mut app);
    assert_eq!(app.git.mark(&root.join("a.rs"), false), Some(Mark::Changed), "the old colors stay");
    assert!(app.git.failing, "the next run waits for the retry time");
    let note = app.msg.clone().map(|m| m.0).unwrap_or_default();
    assert_eq!(note, "the git colors can be old: git gave more output than frn takes (10 bytes)");
    let _ = fs::remove_dir_all(&root);
}

/// A new repo in the fixture `root`, or false after a note when git cannot make it. With `FRN_SANDBOX_STRICT=1`
/// the host must make it, so a strict run cannot pass without the checks.
fn git_fixture(root: &std::path::Path) -> bool {
    fs::remove_dir_all(root.join(".git")).unwrap();
    if git_ok(root, &["init", "-q"]) {
        return true;
    }
    no_repo_here("this test");
    false
}

#[test]
fn a_git_status_that_fails_keeps_the_old_colors_and_says_why() {
    // a git call that ends with a failing status, here `status` with a broken index, is a failure and
    // not a clean repo, so the marks of the last run stay.
    let root = std::fs::canonicalize(fixture("gitbroken")).unwrap();
    if !git_fixture(&root) || !git_sandbox_here(&root) {
        return;
    }
    assert!(git_ok(&root, &["add", "."]) && git_ok(&root, &["commit", "-q", "-m", "one"]));
    fs::write(root.join("a.rs"), "changed\n").unwrap();
    let mut app = App::new(root.clone());
    git_idle(&mut app);
    assert_eq!(app.git.mark(&root.join("a.rs"), false), Some(Mark::Changed));
    fs::write(root.join(".git").join("index"), "not an index").unwrap();
    app.git.start(&root);
    git_idle(&mut app);
    assert_eq!(app.git.mark(&root.join("a.rs"), false), Some(Mark::Changed), "the old colors stay");
    assert!(app.git.failing, "the next run waits for the retry time");
    let note = app.msg.clone().map(|m| m.0).unwrap_or_default();
    assert_eq!(note, "the git colors can be old: git status ended with status 128");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_filter_name_that_frn_cannot_turn_off_keeps_the_old_colors_and_says_why() {
    // git status is not safe with a filter that frn cannot turn off, so the run is a failure and
    // not a repo with no changes.
    let root = std::fs::canonicalize(fixture("gitfilter")).unwrap();
    if !git_fixture(&root) || !git_sandbox_here(&root) {
        return;
    }
    assert!(git_ok(&root, &["add", "."]) && git_ok(&root, &["commit", "-q", "-m", "one"]));
    fs::write(root.join("a.rs"), "changed\n").unwrap();
    let mut app = App::new(root.clone());
    git_idle(&mut app);
    assert_eq!(app.git.mark(&root.join("a.rs"), false), Some(Mark::Changed));
    assert!(git_ok(&root, &["config", "filter.a=b.clean", "cat"]), "a filter name with = in it");
    app.git.start(&root);
    git_idle(&mut app);
    assert_eq!(app.git.mark(&root.join("a.rs"), false), Some(Mark::Changed), "the old colors stay");
    assert!(app.git.failing, "the next run waits for the retry time");
    let note = app.msg.clone().map(|m| m.0).unwrap_or_default();
    assert_eq!(note, "the git colors can be old: git config gave a filter name that frn cannot turn off");
}

#[test]
fn a_git_search_that_skips_the_repo_of_the_last_run_keeps_the_old_colors_and_says_why() {
    // git skips a repo whose objects folder it cannot open now, and finds the repo above it. The old
    // colors stay while the inner repo has its.git. After its.git is gone, the repo above gives the colors. The test
    // moves the objects folder away, so git cannot open it for each user, also root. It needs the real
    // owner of git, so it runs outside a user namespace (R5a). No signal.
    let outer = std::fs::canonicalize(fixture("gitskip")).unwrap();
    if !git_fixture(&outer) || !git_sandbox_here(&outer) {
        return;
    }
    let inner = outer.join("inner");
    fs::create_dir_all(&inner).unwrap();
    fs::write(inner.join("a.rs"), "one\n").unwrap();
    assert!(git_ok(&inner, &["init", "-q"]) && git_ok(&inner, &["add", "."]));
    assert!(git_ok(&inner, &["commit", "-q", "-m", "one"]));
    fs::write(inner.join("a.rs"), "changed\n").unwrap();
    let mut app = App::new(inner.clone());
    git_idle(&mut app);
    assert_eq!(app.git.mark(&inner.join("a.rs"), false), Some(Mark::Changed));
    let (objects, away) = (inner.join(".git").join("objects"), inner.join(".git").join("objects-away"));
    fs::rename(&objects, &away).unwrap();
    app.git.start(&inner);
    git_idle(&mut app);
    fs::rename(&away, &objects).unwrap();
    assert_eq!(app.git.mark(&inner.join("a.rs"), false), Some(Mark::Changed), "the old colors stay");
    assert!(app.git.failing, "the next run waits for the retry time");
    let note = app.msg.clone().map(|m| m.0).unwrap_or_default();
    let why = "git found a repo above the one of the last run, whose .git is still there";
    assert_eq!(note, format!("the git colors can be old: {why}"));
    fs::remove_dir_all(inner.join(".git")).unwrap();
    app.git.start(&inner);
    git_idle(&mut app);
    assert_eq!(app.git.mark(&inner.join("a.rs"), false), Some(Mark::New), "the repo above gives the colors");
    let _ = fs::remove_dir_all(&outer);
}

#[test]
fn a_git_call_that_ends_with_a_failing_status_is_a_failure_unless_git_answers_with_it() {
    // a loader that cannot map a library ends with 127 after exec. Only 128 from rev-parse (no repo)
    // and 1 from config (no filters) are answers.
    // 128 from rev-parse is an answer only with the message of git for no repo or a refused repo.
    let out = |code: i32, errors: &str| crate::spawn::Output {
        status: crate::spawn::ExitStatus::from_raw(code << 8),
        stdout: b"x".to_vec(),
        stderr: errors.as_bytes().to_vec(),
    };
    let rev_parse = |code, errors| crate::git::answer(out(code, errors), "rev-parse", &crate::git::no_repo);
    let quiet_on = |q: i32| move |c: i32, _: &[u8]| c == q;
    let answer = |code, what, quiet: &dyn Fn(i32, &[u8]) -> bool| crate::git::answer(out(code, ""), what, quiet);
    let failed = |what: &str, code: i32| Err(format!("git {what} ended with status {code}"));
    assert_eq!(answer(0, "status", &|_, _| false), Ok(Some(b"x".to_vec())));
    let no_repo = "fatal: not a git repository (or any of the parent directories): .git\n";
    assert_eq!(rev_parse(128, no_repo), Ok(None), "no repo");
    let refused = "warning: a warning of git\nfatal: detected dubious ownership in repository at '/r'\n";
    assert_eq!(rev_parse(128, refused), Ok(None), "a repo of another user");
    assert_eq!(rev_parse(128, "fatal: cannot change to '/r': Permission denied\n"), failed("rev-parse", 128));
    assert_eq!(rev_parse(128, "fatal: bad config line 1 in file .git/config\n"), failed("rev-parse", 128));
    assert_eq!(rev_parse(128, ""), failed("rev-parse", 128), "no message");
    // git ends after its first fatal line, so a second one comes from a name with a newline in it.
    let named =
        "fatal: bad config line 1 in file /r/a\nfatal: not a git repository (or any of the parent directories): .git\n";
    assert_eq!(rev_parse(128, named), failed("rev-parse", 128), "a newline in the name of a broken config");
    let long: &'static str = Box::leak(format!("{no_repo}{}", "x".repeat(crate::git::ERRORS_CAP)).into_boxed_str());
    assert_eq!(rev_parse(128, long), failed("rev-parse", 128), "more error output than frn keeps");
    let mount = "fatal: not a git repository (or any parent up to mount point /m)\nStopping at filesystem boundary.\n";
    assert_eq!(rev_parse(128, mount), Ok(None), "the message at a mount point");
    // only the exact forms count. A `.git` file that names a git folder that git cannot open now,
    // such as a linked work tree on a disk that is not mounted, is a failure, so the old colors stay.
    let gitfile = "fatal: not a git repository: /m/r/.git/worktrees/w\n";
    assert_eq!(rev_parse(128, gitfile), failed("rev-parse", 128), "a broken linked work tree");
    let other = "fatal: not a git repository (or any of the parent directories): /x\n";
    assert_eq!(rev_parse(128, other), failed("rev-parse", 128), "another git folder name");
    assert_eq!(rev_parse(127, no_repo), failed("rev-parse", 127), "no library");
    assert_eq!(answer(1, "config", &quiet_on(1)), Ok(None), "no filters");
    assert_eq!(answer(3, "config", &quiet_on(1)), failed("config", 3));
    assert_eq!(answer(128, "status", &|_, _| false), failed("status", 128));
}

#[test]
fn a_git_folder_that_git_cannot_find_keeps_the_old_colors_and_says_why() {
    // git ends rev-parse with 128 for a fatal error too, here a broken config of the repo. That is a
    // failure, not a folder in no repo, so the marks of the last run stay. A folder in no repo is quiet
    // (`a_git_repo_colors_changed_and_new_files_and_no_repo_gives_no_colors`).
    let root = std::fs::canonicalize(fixture("gitlost")).unwrap();
    if !git_fixture(&root) || !git_sandbox_here(&root) {
        return;
    }
    assert!(git_ok(&root, &["add", "."]) && git_ok(&root, &["commit", "-q", "-m", "one"]));
    fs::write(root.join("a.rs"), "changed").unwrap();
    let mut app = App::new(root.clone());
    git_idle(&mut app);
    assert_eq!(app.git.mark(&root.join("a.rs"), false), Some(Mark::Changed));
    fs::write(root.join(".git").join("config"), "[core").unwrap();
    app.git.start(&root);
    git_idle(&mut app);
    assert_eq!(app.git.mark(&root.join("a.rs"), false), Some(Mark::Changed), "the old colors stay");
    assert!(app.git.failing, "the next run waits for the retry time");
    let note = app.msg.clone().map(|m| m.0).unwrap_or_default();
    assert_eq!(note, "the git colors can be old: git rev-parse ended with status 128");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_git_that_the_guard_cannot_check_is_still_reaped_after_a_stop() {
    // the guard refuses each signal when it cannot check the child, for example when a policy denies
    // `waitid`, and the child can still be frn's. A lost `Owned` refuses each signal, as then. The stop must still
    // wait for the reap, so no zombie stays. This test sends no signal: the child ends when the test closes its stdin.
    // frn reaps it through its pidfd. The test sees the end and the reap through
    // its own pidfd, and no clock decides; the stop borrows that pidfd, with the calls of `stop_child`,
    // and its first wait that finds the child running tells the test, which then closes the stdin
    // (`stopped_while_running`).
    let (_, mut owned, held) = gated();
    owned.lose();
    let running = stopped_while_running(&held, |wait, signal| {
        git::stop_with(&mut owned, git::Reap::Owed, true, &mut || held.exited(), wait, &mut || held.hold(), signal);
    });
    assert!(running, "the stop waited while the child ran");
    assert!(reaped_held(&held), "frn reaped the child");
    assert_reap_shown(&held, &format!("test child {}", held.pid));
    assert_eq!(held.hold(), git::Held::Released, "the pidfd shows the reap");
}

#[test]
fn only_echild_from_a_wait_makes_the_id_of_git_unsure() {
    // any other error of a wait proves no reap, so frn still has to reap git. Fake outcomes, with no
    // child and no signal.
    use crate::git::{Reap, settle};
    let err = std::io::Error::from_raw_os_error;
    assert_eq!(settle(Ok(())), Reap::Done);
    assert_eq!(settle(Err(&err(libc::ECHILD))), Reap::Gone);
    for code in [libc::EPERM, libc::EINTR, libc::EACCES, libc::EINVAL] {
        assert_eq!(settle(Err(&err(code))), Reap::Owed, "{code}");
    }
}

#[test]
fn a_git_that_another_reaper_took_gets_no_wait_by_its_id_and_its_reap_through_its_pidfd() {
    // after ECHILD the id of git can be of a new process, such as the git of another run, so a stop by
    // the id makes no wait for it. Here the child is still frn's. A host policy can give that
    // ECHILD too, and a pidfd names only git, so a stop through the pidfd reaps a git that is still frn's. `Gone`
    // asks for no signal, so this test sends none: the child ends when the test closes its stdin.
    // the test sees the end and the reap through its own pidfd, and no clock decides; each wait of the
    // test has a bound, and the test closes the stdin also when a stop waits by the id, so the child ends.
    // By the id, the stop returns while the child runs, and the child stays for the test to reap; the
    // stop has the calls of `stop_child` by the id and a budget of waits, so a stop that waits by the id fails the
    // test and does not wait for good. The test ends and reaps the child before it asserts.
    let (pid, mut owned, held) = gated();
    let by_id = git::Bound::Pid(pid);
    let (mut waits, mut sent) = (0, 0);
    let mut wait = || {
        budget(&mut waits);
        by_id.reap_now().map(|status| status.is_some())
    };
    git::stop_with(
        &mut owned,
        git::Reap::Gone,
        false,
        &mut || by_id.exited(),
        &mut wait,
        &mut || by_id.hold(),
        &mut |_| sent += 1,
    );
    let running = held.exited().is_ok_and(|ended| !ended);
    held.close();
    ended(&held);
    let reaped = held.reap_now();
    assert_eq!((waits, sent), (0, 0), "by the id: no wait and no signal");
    assert!(running, "by the id: the stop returned while the child ran");
    assert!(owned.lost(), "by the id: the id is not frn's any more");
    assert!(reaped.is_ok_and(|status| status.is_some_and(|s| s.success())), "the test reaps the child");
    // Through the pidfd, the stop waits for the end of the child and reaps it.
    let (_, mut owned, held) = gated();
    let running = stopped_while_running(&held, |wait, signal| {
        git::stop_with(&mut owned, git::Reap::Gone, true, &mut || held.exited(), wait, &mut || held.hold(), signal);
    });
    assert!(running, "through the pidfd: the stop waited while the child ran");
    assert!(owned.lost(), "through the pidfd: the id is not frn's any more");
    assert!(reaped_held(&held), "frn reaped the child");
}

/// Runs `stop` on a thread with a wait of `held` as in `stop_child`, which tells the test when it finds the child
/// running. The test closes the stdin of `held` when it hears that, or after 10 seconds, so the child ends in each
/// case. True when
/// a wait found the child running before the gate closed. `signal` counts, and a signal fails the
/// test. The wait has a budget (`budget`), so the join ends also when the stop would not, and that fails the test
fn stopped_while_running(
    held: &Gated,
    stop: impl FnOnce(&mut dyn FnMut() -> std::io::Result<bool>, &mut dyn FnMut(&mut crate::kill::Owned)) + Send,
) -> bool {
    let (ran, running) = std::sync::mpsc::channel();
    let (mut signals, mut waits) = (0, 0);
    let found = std::thread::scope(|scope| {
        let stop = scope.spawn(|| {
            let mut wait = || {
                budget(&mut waits);
                let reaped = held.reap_now().map(|status| status.is_some());
                if matches!(reaped, Ok(false)) {
                    let _ = ran.send(());
                }
                reaped
            };
            stop(&mut wait, &mut |_| signals += 1);
        });
        let found = running.recv_timeout(Duration::from_secs(10)).is_ok();
        held.close();
        stop.join().expect("the stop");
        found
    });
    assert_eq!(signals, 0, "the stop asked for no signal");
    found
}

/// A child that runs until the test closes its stdin (`cat`), with the `Owned` of the signal guard, and its `Gated`.
/// A setup that fails reaps the child first, and says how that reap ended.
#[allow(clippy::zombie_processes, reason = "the test reaps the child by its id, not by `Child::wait`")]
fn gated() -> (u32, crate::kill::Owned, Gated) {
    let mut cmd = crate::spawn::Command::new("cat");
    cmd.stdin(crate::spawn::Stdio::piped());
    let ticket = crate::kill::Ticket::take();
    let mut child = git::spawn(&mut cmd).expect("spawn cat");
    let held = match git::Bound::of(child.id()) {
        Ok(held) => held,
        Err(e) => {
            // The test closes the stdin of cat, so cat ends, and reaps it with waits that do not block
            drop(child.stdin.take());
            let pid = child.id() as libc::pid_t;
            let reaped = reap_soon(|| (crate::sandbox::WAITS.wait_pid_now)(pid));
            panic!("the pidfd of the test: {e}, then the reap of cat {pid}: {reaped:?}");
        }
    };
    let (pid, gate) = (child.id(), std::sync::Mutex::new(child.stdin.take()));
    (pid, ticket.own(pid), Gated { pid: pid as libc::pid_t, gate, held })
}

/// The stdin of a child of `gated` and a pidfd of the test on it, so the test sees the end and the reap of the child
/// with no wait by its id. It owns the child from its start: its drop closes the stdin and then
/// reaps the child with waits that do not block (`reap_soon`), also when a failed assertion, or a stop that used all of
/// its budget, ends the test.
struct Gated {
    pid: libc::pid_t,
    gate: std::sync::Mutex<Option<std::fs::File>>,
    held: git::Bound,
}

impl Gated {
    /// Closes the stdin of the child, so the child ends.
    fn close(&self) {
        drop(self.gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take());
    }
}

impl std::ops::Deref for Gated {
    type Target = git::Bound;
    fn deref(&self) -> &git::Bound {
        &self.held
    }
}

impl Drop for Gated {
    fn drop(&mut self) {
        self.close();
        say_left(self.pid, &self.held, reap_soon(|| self.held.reap_now().map(|status| status.is_some())));
    }
}

#[test]
#[allow(clippy::zombie_processes, reason = "the test reaps the child by its id, not by `Child::wait`")]
fn a_git_that_another_reaper_took_is_no_child_of_frn_for_its_pidfd() {
    // frn checks and waits for git through a pidfd, which names that one process. After another
    // reaper took git, the check gives ECHILD, also when a new process has the id, so the stop sends no signal, and
    // its one reap through the pidfd gives ECHILD at once. The pidfd then shows the reap, which
    // ends the stop. The child ends by itself, and this test sends no signal.
    let mut cmd = crate::spawn::Command::new("/usr/bin/true");
    cmd.stdin(crate::spawn::Stdio::null());
    let ticket = crate::kill::Ticket::take();
    let child = git::spawn(&mut cmd).expect("spawn true");
    let mut owned = ticket.own(child.id());
    let bound = match git::Bound::of(child.id()) {
        Ok(bound) => bound,
        // a setup that fails reaps the child first, with waits that do not block
        //. `true` ends by itself.
        Err(e) => {
            let pid = child.id() as libc::pid_t;
            let reaped = reap_soon(|| (crate::sandbox::WAITS.wait_pid_now)(pid));
            panic!("the pidfd: {e}, then the reap of true {pid}: {reaped:?}");
        }
    };
    // the other reaper reaps by the id with waits that do not block, and a failure names the child.
    let pid = child.id() as libc::pid_t;
    let reaped = reap_soon(|| (crate::sandbox::WAITS.wait_pid_now)(pid));
    assert!(matches!(bound, git::Bound::Fd(_)), "frn holds git by a pidfd");
    assert!(reaped.is_ok(), "another reaper takes the child {pid}: {reaped:?}");
    let echild = |e: std::io::Error| e.raw_os_error() == Some(libc::ECHILD);
    assert!(bound.exited().is_err_and(echild), "the pidfd names no child of frn");
    // The tests need a host whose pidfd shows the reap, so a sample that shows none fails the test, with the id of the
    // child and the sample.
    assert_reap_shown(&bound, &format!("true {pid}"));
    // the stop has the calls of `stop_child` and a budget of waits, so a stop that does not see the
    // reap fails the test and does not wait for good.
    let (mut waits, mut sent) = (0, 0);
    let mut wait = || {
        budget(&mut waits);
        bound.reap_now().map(|status| status.is_some())
    };
    git::stop_with(
        &mut owned,
        git::Reap::Owed,
        true,
        &mut || bound.exited(),
        &mut wait,
        &mut || bound.hold(),
        &mut |_| sent += 1,
    );
    assert_eq!((waits, sent), (1, 0), "one reap through the pidfd, which shows the reap, and no signal");
    assert!(owned.lost(), "the id is not frn's any more");
}

#[test]
fn a_git_call_that_writes_more_errors_than_a_pipe_holds_ends_in_time_with_its_errors_capped() {
    // frn reads the error output in the same loop as the output, so a child that writes more than a
    // pipe holds to stderr does not wait in that write until the deadline. This test sends no signal.
    let mut cmd = crate::spawn::Command::new("sh");
    cmd.args(["-c", "yes e | head -c 300000 >&2; echo done"]);
    cmd.stdin(crate::spawn::Stdio::null()).stderr(crate::spawn::Stdio::piped());
    let start = Instant::now();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let out = git::finish(cmd, by(Duration::from_secs(10)), &stop).expect("the whole output");
    assert!(start.elapsed() < Duration::from_secs(5), "no wait for the deadline: {:?}", start.elapsed());
    assert_eq!(out.stdout, b"done\n");
    assert_eq!(out.stderr.len(), git::ERRORS_CAP, "the cap, with no byte more");
}

/// The time that `fake_clock` gives. A test sets it before the spawn, and the child has its own copy.
static FAKE_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn fake_clock() -> std::io::Result<u64> {
    Ok(FAKE_NOW.load(std::sync::atomic::Ordering::SeqCst))
}

/// The count of reads of `second_read_fails`. A test sets it to 0 before the spawn, and the child has its own copy.
static READS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A clock whose first read works and whose later reads fail. It makes no allocation, so it can run before exec.
fn second_read_fails() -> std::io::Result<u64> {
    if READS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
        git::monotonic()
    } else {
        Err(std::io::Error::from_raw_os_error(libc::EIO))
    }
}

#[test]
fn a_git_child_keeps_the_deadline_of_its_run() {
    // frn reads the clock once for a run, and the child compares its own clock with that value, so a
    // pause or a jump of the clock between the start of the run and the spawn cannot move it. The fake clock of the
    // child gives a time 1 ns before the deadline, then the deadline itself. The deadline is 60 s ahead on the live
    // clock, so the timer of the child cannot fire during the test. No child gets a signal.
    let base = git::monotonic().expect("the clock") + 60_000_000_000;
    let end = git::Deadline::at(base);
    let status = |now: u64| {
        FAKE_NOW.store(now, std::sync::atomic::Ordering::SeqCst);
        let mut cmd = crate::spawn::Command::new("/usr/bin/true");
        // SAFETY: the setup does nothing.
        unsafe { git::arm_with(&mut cmd, end, fake_clock, || Ok(())) };
        cmd.status().map_err(|e| e.raw_os_error())
    };
    assert!(status(base - 1).is_ok_and(|s| s.success()), "1 ns before the deadline");
    assert_eq!(status(base), Err(Some(libc::ETIME)), "at the deadline");
}

#[test]
fn a_failed_read_of_the_clock_stops_the_start_of_a_git_child() {
    // a failed read is an error and not the time 0, in frn and in the child, before its setup and
    // after it. No child runs, and this test sends no signal.
    let failing = || Err(std::io::Error::from_raw_os_error(libc::EIO));
    assert!(git::Deadline::after_with(Duration::from_secs(5), failing).is_err(), "in frn");
    let end = by(Duration::from_secs(5));
    let status = |clock: fn() -> std::io::Result<u64>| {
        READS.store(0, std::sync::atomic::Ordering::SeqCst);
        let mut cmd = crate::spawn::Command::new("/usr/bin/true");
        // SAFETY: the setup does nothing.
        unsafe { git::arm_with(&mut cmd, end, clock, || Ok(())) };
        cmd.status().map_err(|e| e.raw_os_error())
    };
    assert_eq!(status(failing), Err(Some(libc::EIO)), "in the child, before the setup");
    assert_eq!(status(second_read_fails), Err(Some(libc::EIO)), "in the child, after the setup");
    assert!(status(git::monotonic).is_ok_and(|s| s.success()), "control");
}

#[test]
fn a_git_child_whose_setup_comes_after_the_deadline_does_not_start() {
    // the child measures the time to the deadline itself, so a late hook gets no fresh alarm, and
    // checks again after its setup so a setup ending past the deadline does not start either.
    // the timer of the deadline ends such a child at the deadline, and the run is late, not a failure.
    // The pause comes before the hook, then in the setup.
    let late = |before: bool| {
        let pause = || -> std::io::Result<()> {
            std::thread::sleep(Duration::from_millis(400));
            Ok(())
        };
        let mut cmd = crate::spawn::Command::new("/usr/bin/true");
        if before {
            // SAFETY: the step only sleeps, which is safe between fork and exec.
            unsafe { cmd.pre_exec(pause) };
        }
        let end = by(Duration::from_millis(200));
        // SAFETY: the setup only sleeps or does nothing, which is safe between fork and exec.
        unsafe { git::arm_with(&mut cmd, end, git::monotonic, move || if before { Ok(()) } else { pause() }) };
        let start = Instant::now();
        let out = git::finish_capped(cmd, end, &std::sync::atomic::AtomicBool::new(false), 1000);
        assert_eq!(out.map(|o| o.is_some()), Ok(false), "{before}: a late run gives no output");
        assert!(start.elapsed() < Duration::from_secs(1), "{before}: {:?}", start.elapsed());
    };
    late(true);
    late(false);
    // A child that reads a time at or after the deadline gives ETIME. frn and the child have one deadline, 60 s ahead
    // on the live clock, so the timer of the child cannot fire, and the fake clock of the child is the only reason for
    // ETIME. The run is late only when frn sees it over too: here a stop that comes while the child
    // pauses before its setup. With no stop, the ETIME is a failure, as a host policy can give it for a setup call.
    fn after() -> std::io::Result<u64> {
        Ok(u64::MAX)
    }
    let etime = |stop_in: Option<Duration>| {
        let mut cmd = crate::spawn::Command::new("/usr/bin/true");
        let pause = || -> std::io::Result<()> {
            std::thread::sleep(Duration::from_millis(300));
            Ok(())
        };
        // SAFETY: the step only sleeps, which is safe between fork and exec.
        unsafe { cmd.pre_exec(pause) };
        let end = by(Duration::from_secs(60));
        // SAFETY: the setup does nothing.
        unsafe { git::arm_with(&mut cmd, end, after, || Ok(())) };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stops = stop_in.map(|wait| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                std::thread::sleep(wait);
                stop.store(true, std::sync::atomic::Ordering::SeqCst);
            })
        });
        let out = git::finish_capped(cmd, end, &stop, 1000);
        if let Some(stops) = stops {
            stops.join().unwrap();
        }
        out
    };
    let late = etime(Some(Duration::from_millis(50)));
    assert_eq!(late.map(|o| o.is_some()), Ok(false), "ETIME in a run that is over: late");
    let failed = etime(None);
    assert!(failed.as_ref().is_err_and(|e| e.starts_with("git did not start in its sandbox")), "{failed:?}");
}

#[test]
fn a_failed_read_of_the_clock_in_the_output_loop_ends_the_run() {
    // the output loop took its poll time from a read of the clock that kept no failure. Each check
    // now reads the clock once, and a failed read ends the run and stays. The third read fails: the check before the
    // spawn and the first pass of the loop read before it. The guard stops the child of the test, and the test itself
    // sends no signal.
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
    static READS3: AtomicU32 = AtomicU32::new(0);
    fn third_fails() -> std::io::Result<u64> {
        let n = READS3.fetch_add(1, SeqCst);
        if n == 2 { Err(std::io::Error::from_raw_os_error(libc::EIO)) } else { git::monotonic() }
    }
    let mut cmd = crate::spawn::Command::new("/usr/bin/sleep");
    cmd.arg("2");
    let (stop, run_stop) = (AtomicBool::new(false), AtomicBool::new(false));
    let start = Instant::now();
    let out = git::finish_clocked(cmd, by(Duration::from_secs(5)), &stop, &run_stop, 1000, third_fails);
    assert_eq!(out.map(|o| o.is_some()), Ok(false), "a failed read ends the run");
    assert!(run_stop.load(SeqCst), "the run stays over");
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
}

#[test]
fn a_pause_of_a_git_child_after_its_read_of_the_clock_does_not_move_its_deadline() {
    // an alarm counts from the time when the child sets it, so a pause between the read of the clock
    // and the alarm moved the end of the child by that pause. The timer of the deadline fires at `end` on the clock.
    // The clock of the child reads the time, then pauses 400 ms before it gives that time, and the setup then stalls.
    // Linux ends the child by the signal of its timer. The test itself sends no signal.
    fn slow() -> std::io::Result<u64> {
        let now = git::monotonic();
        std::thread::sleep(Duration::from_millis(400));
        now
    }
    let mut cmd = crate::spawn::Command::new("/usr/bin/true");
    let end = by(Duration::from_millis(200));
    let stall = || -> std::io::Result<()> {
        std::thread::sleep(Duration::from_secs(3));
        Ok(())
    };
    // SAFETY: the clock and the setup only read the clock and sleep, which is safe between fork and exec.
    unsafe { git::arm_with(&mut cmd, end, slow, stall) };
    let start = Instant::now();
    let out = git::finish_capped(cmd, end, &std::sync::atomic::AtomicBool::new(false), 1000);
    assert_eq!(out.map(|o| o.is_some()), Ok(false), "a run past its deadline gives no output");
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
}

#[test]
fn a_stop_waits_by_the_id_of_git_only_while_git_can_be_a_child_of_frn() {
    // the guard gives no reason for a refusal, so a stop by the id checks itself before each wait.
    // Only ECHILD shows that git is no child of frn, and then no wait uses its id. A host policy
    // can give that ECHILD too, and a wait through the pidfd can reap only git, so it still decides then. Scripted
    // answers, with no child and no signal: a lost `Owned` asks for none, and the signals are a count.
    let run = |check: Result<bool, i32>, by_fd: bool| {
        let mut owned = crate::kill::Ticket::take().own(1u32);
        owned.lose();
        let (mut waits, mut sent) = (0, 0);
        let mut checked = || check.map_err(std::io::Error::from_raw_os_error);
        let mut wait = || {
            budget(&mut waits);
            Ok(true)
        };
        let mut hold = || git::Held::Unknown;
        git::stop_with(&mut owned, git::Reap::Owed, by_fd, &mut checked, &mut wait, &mut hold, &mut |_| sent += 1);
        assert_eq!(sent, 0, "a lost `Owned` asks for no signal");
        waits
    };
    assert_eq!(run(Err(libc::ECHILD), false), 0, "another reaper took git");
    assert_eq!(run(Err(libc::ECHILD), true), 1, "the reap through the pidfd decides");
    for code in [libc::EPERM, libc::EINTR, libc::EINVAL] {
        assert_eq!(run(Err(code), false), 1, "a check that proves nothing: {code}");
    }
    assert_eq!(run(Ok(false), false), 1, "git still runs");
    assert_eq!(run(Ok(true), false), 1, "git ended and waits for its reap");
}

#[test]
fn a_git_whose_end_frn_chose_gets_no_signal_also_when_its_reap_fails() {
    // after the check shows the end of git and frn chose that end, a reap that fails with an error
    // other than ECHILD keeps the choice (`Reap::Ended`). The stop then only waits for the reap. Scripted answers,
    // with no child and no signal: the signals are a count.
    use crate::git::{Reap, exit_with, stop_with};
    let reaped = |code: i32| {
        let mut owned = crate::kill::Ticket::take().own(1u32);
        let mut reap = Reap::Owed;
        let mut reap_now = || Err(std::io::Error::from_raw_os_error(code));
        let out = exit_with(&mut owned, &mut reap, Vec::new(), &|| false, &mut || {}, &mut || Ok(true), &mut reap_now);
        (out.is_err(), reap, owned.lost())
    };
    assert_eq!(reaped(libc::EPERM), (true, Reap::Ended, false), "a failed reap keeps the choice");
    assert_eq!(reaped(libc::ECHILD), (true, Reap::Gone, true), "another reaper took git");
    let stop = |reap: Reap, check: Result<bool, i32>| {
        let mut owned = crate::kill::Ticket::take().own(1u32);
        let (mut waits, mut sent) = (0, 0);
        let mut wait = || {
            budget(&mut waits);
            Ok(true)
        };
        let mut checked = || check.map_err(std::io::Error::from_raw_os_error);
        stop_with(&mut owned, reap, true, &mut checked, &mut wait, &mut || git::Held::Unknown, &mut |_| sent += 1);
        assert!(owned.lost(), "the id is not frn's after the stop");
        (waits, sent)
    };
    assert_eq!(stop(Reap::Ended, Ok(true)), (1, 0), "only the reap");
    assert_eq!(stop(Reap::Owed, Ok(true)), (1, 1), "a git whose end frn did not choose gets the stop");
    assert_eq!(stop(Reap::Done, Ok(true)), (0, 0), "a reaped git gets nothing");
    // an ECHILD makes the identity of git unsure, so no signal comes, and the reap through the
    // pidfd still comes.
    assert_eq!(stop(Reap::Owed, Err(libc::ECHILD)), (1, 0), "an ECHILD of the check of the stop");
    assert_eq!(stop(Reap::Gone, Ok(true)), (1, 0), "an ECHILD of the run");
    // the reap does not block, so a reap that finds git still running reaps again.
    let mut owned = crate::kill::Ticket::take().own(1u32);
    let (mut answers, mut waits, mut sent) = ([false, false, true].into_iter(), 0, 0);
    let mut wait = || {
        budget(&mut waits);
        Ok(answers.next().unwrap_or(true))
    };
    let mut hold = || git::Held::Unknown;
    stop_with(&mut owned, Reap::Ended, true, &mut || Ok(true), &mut wait, &mut hold, &mut |_| sent += 1);
    assert_eq!((waits, sent), (3, 0), "a git that still runs gets the reap again");
}

#[test]
fn a_stop_through_the_pidfd_ends_only_at_the_reap_or_a_hangup_of_the_pidfd() {
    // a host policy can fail each wait of a git that is still frn's, also with ECHILD. Through the
    // pidfd, the stop then ends only when a wait reaps git, or when the pidfd shows that a reaper took git
    //. By the id, an ECHILD ends the stop. Scripted answers first, with
    // no child and no signal: a lost `Owned` asks for none.
    use crate::git::{Held, Reap, stop_with};
    let stop = |answers: &[Result<bool, i32>], hangup: bool, by_fd: bool| {
        let mut owned = crate::kill::Ticket::take().own(1u32);
        owned.lose();
        let mut answers = answers.iter().copied();
        let (mut waits, mut looks) = (0, 0);
        let mut wait = || {
            budget(&mut waits);
            answers.next().unwrap_or(Ok(true)).map_err(std::io::Error::from_raw_os_error)
        };
        let mut hold = || {
            looks += 1;
            if hangup { Held::Released } else { Held::Attached { ended: true } }
        };
        stop_with(&mut owned, Reap::Owed, by_fd, &mut || Ok(false), &mut wait, &mut hold, &mut |_| {});
        (waits, looks)
    };
    let (echild, eperm) = (Err(libc::ECHILD), Err(libc::EPERM));
    assert_eq!(stop(&[echild, echild, Ok(true)], false, true), (3, 2), "an ECHILD with no hangup proves no reap");
    assert_eq!(stop(&[eperm], true, true), (1, 1), "the hangup shows that a reaper took git");
    assert_eq!(stop(&[echild], true, true), (1, 1), "an ECHILD and the hangup");
    assert_eq!(stop(&[Ok(false), Ok(true)], true, true), (2, 0), "a git that still runs: no look for a hangup");
    assert_eq!(stop(&[echild], false, false), (1, 0), "by the id, an ECHILD ends the stop");
    assert_eq!(stop(&[eperm, Ok(true)], true, false), (2, 0), "by the id, another error proves nothing");
    // Real children, which end when the test closes their stdin, scripted failures of the waits, and the pidfd of the
    // test, which the stop borrows. A child that ended but is not reaped shows no reap, so the reap comes after two
    // ECHILDs.
    let (_, mut owned, held) = gated();
    owned.lose();
    held.close();
    ended(&held);
    let mut waits = 0;
    let mut wait = || {
        budget(&mut waits);
        if waits > 2 {
            return held.reap_now().map(|status| status.is_some());
        }
        Err(std::io::Error::from_raw_os_error(libc::ECHILD))
    };
    stop_with(&mut owned, Reap::Owed, true, &mut || Ok(true), &mut wait, &mut || held.hold(), &mut |_| {});
    assert_eq!(waits, 3, "an ended child that is not reaped shows no reap");
    assert!(reaped_held(&held), "the stop reaped the child");
    // After another reaper took the child, a pidfd that shows the reap ends the stop at the first wait that fails. A
    // stop that does not see it waits until the scripted wait reaps, at the fifth.
    let (_, mut owned, held) = gated();
    owned.lose();
    held.close();
    ended(&held);
    assert!(held.reap_now().is_ok_and(|status| status.is_some()), "another reaper takes the child");
    let mut waits = 0;
    let mut wait = || {
        budget(&mut waits);
        if waits < 5 { Err(std::io::Error::from_raw_os_error(libc::EPERM)) } else { Ok(true) }
    };
    stop_with(&mut owned, Reap::Owed, true, &mut || Ok(true), &mut wait, &mut || held.hold(), &mut |_| {});
    assert_reap_shown(&held, &format!("test child {}", held.pid));
    assert_eq!(waits, 1, "the reap that the pidfd shows ends the stop");
}

#[test]
fn a_stop_through_the_pidfd_sends_no_signal_after_a_failed_check_unless_the_pidfd_shows_git() {
    // a check through the pidfd that fails with an error other than ECHILD proves nothing about the
    // id. Another reaper could have taken git, and a later child of frn could have its id, so a signal by the id needs
    // a pidfd that shows that Linux still holds git. Scripted answers, with no child and no signal: the `Owned` is not
    // lost, and the signals are a count.
    use crate::git::{Held, Reap, stop_with};
    let stop = |check: Result<bool, i32>, held: Held| {
        let mut owned = crate::kill::Ticket::take().own(1u32);
        let (mut waits, mut looks, mut sent) = (0, 0, 0);
        let mut checked = || check.map_err(std::io::Error::from_raw_os_error);
        let mut wait = || {
            budget(&mut waits);
            Ok(true)
        };
        let mut hold = || {
            looks += 1;
            held
        };
        stop_with(&mut owned, Reap::Owed, true, &mut checked, &mut wait, &mut hold, &mut |_| sent += 1);
        assert!(owned.lost(), "the id is not frn's after the stop");
        (waits, looks, sent)
    };
    let eperm = Err(libc::EPERM);
    // a pidfd that shows the reap ends the stop, with no wait.
    assert_eq!(stop(eperm, Held::Released), (0, 1, 0), "the pidfd shows that a reaper took git");
    assert_eq!(stop(eperm, Held::Unknown), (1, 1, 0), "the pidfd shows nothing");
    assert_eq!(stop(eperm, Held::Attached { ended: false }), (1, 1, 1), "the pidfd shows git");
    assert_eq!(stop(Ok(false), Held::Released), (1, 0, 1), "a check that works needs no look");
    assert_eq!(stop(Err(libc::ECHILD), Held::Attached { ended: true }), (1, 0, 0), "an ECHILD needs no look");
}

#[test]
fn a_run_that_was_over_stays_over_after_a_read_of_the_clock_that_works() {
    // a failed read of the clock ends the run, and a later read that works must not let the run
    // give a result. The clock fails once, then gives the time 0. No child and no signal.
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    static READ: AtomicU32 = AtomicU32::new(0);
    fn once() -> std::io::Result<u64> {
        if READ.fetch_add(1, Ordering::SeqCst) == 0 { Err(std::io::Error::from_raw_os_error(libc::EIO)) } else { Ok(0) }
    }
    let (stop, run_stop, fresh) = (AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(false));
    let end = git::Deadline::at(1 << 50);
    assert!(git::over_with(end, &stop, &run_stop, once), "a failed read ends the run");
    assert!(git::over_with(end, &stop, &run_stop, once), "the run stays over");
    assert!(!git::over_with(end, &stop, &fresh, once), "control: another run goes on");
}

#[test]
fn a_repo_above_the_repo_of_the_last_run_is_a_failure_while_that_repo_has_its_git() {
    // git skips a repo whose objects folder it cannot open now, and finds the repo above it. No git and
    // no signal.
    use crate::git::skips_known;
    let outer = private_dir("skip");
    let inner = outer.join("inner");
    fs::create_dir_all(inner.join(".git")).unwrap();
    assert!(skips_known(&outer, Some(&inner)), "a repo above, while the inner .git is there");
    assert!(!skips_known(&inner, Some(&inner)), "the same repo");
    assert!(!skips_known(&inner.join("closer"), Some(&inner)), "a closer repo");
    assert!(!skips_known(&outer, None), "no repo in the last run");
    fs::remove_dir(inner.join(".git")).unwrap();
    assert!(!skips_known(&outer, Some(&inner)), "the inner .git is gone");
    let _ = fs::remove_dir_all(&outer);
}

#[test]
fn a_search_that_finds_no_repo_is_a_failure_while_the_repo_that_frn_found_has_its_git() {
    // git also finds no repo when it cannot open the objects folder of one, so the old colors stay
    // while the `.git` of the repo that the last run found is there. No git and no signal; the paths
    // are fixed, and the test chooses whether their `.git` is there (`no_repo_with`), so the name of the temp folder
    // cannot change a case. Only the cases of the real look (`has_git`) use a folder of the test.
    use crate::git::{no_repo_now, no_repo_with};
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    let there = |code: i32, errors: &[u8], known: &Path| no_repo_with(code, errors, Some(known), |_| true);
    let gone = |code: i32, errors: &[u8], known: &Path| no_repo_with(code, errors, Some(known), |_| false);
    let top = Path::new("/frn-fixture/repo");
    let none = b"fatal: not a git repository (or any of the parent directories): .git\n";
    // while that `.git` is there, only a refusal of that repo itself is an answer:
    // the error output of git has the raw bytes of the path, in its first line and in its last line, the hint
    // with the path as git quotes it for a shell.
    let line = |at: &[u8]| [b"fatal: detected dubious ownership in repository at '".as_slice(), at, b"'\n"].concat();
    let hint = b"To add an exception for this directory, call:\n\n\tgit config --global --add safe.directory ";
    let message = |at: &[u8], quoted: &[u8]| {
        let owners = b"'/x' is owned by:\n\t'1000'\nbut the current user is:\n\t'0'\n";
        [line(at).as_slice(), owners, hint, quoted, b"\n"].concat()
    };
    // The quotes of git for a path (`sq_quote_buf_pretty`), so the folder of the test can have any name;
    // fixed paths pin each form so this helper cannot share a fault with frn.
    let quote = |path: &[u8]| -> Vec<u8> {
        if path.iter().all(|b| b.is_ascii_alphanumeric() || b"+,-./:=@_^".contains(b)) {
            return path.to_vec();
        }
        let mut quoted = vec![b'\''];
        for &b in path {
            if b == b'\'' || b == b'!' { quoted.extend_from_slice(&[b'\'', b'\\', b, b'\'']) } else { quoted.push(b) }
        }
        quoted.push(b'\'');
        quoted
    };
    assert_eq!(quote(b"/frn-fixture/repo"), b"/frn-fixture/repo");
    assert_eq!(quote(b"/frn-fixture/a b!"), b"'/frn-fixture/a b'\\!''");
    assert_eq!(quote(b"/frn-fixture/a'b"), b"'/frn-fixture/a'\\''b'");
    assert_eq!(quote(b"/frn-fixture/a\tb"), b"'/frn-fixture/a\tb'");
    assert_eq!(quote(b"/frn-fixture/a\xffb"), b"'/frn-fixture/a\xffb'");
    let refused = |at: &Path| {
        let at = at.as_os_str().as_bytes();
        message(at, &quote(at))
    };
    let (own, above, other) = (refused(top), refused(top.parent().unwrap()), refused(Path::new("/x")));
    assert!(no_repo_now(128, none, None), "no repo before: an answer");
    assert!(gone(128, none, top), "the repo has no `.git` now: an answer");
    assert!(no_repo_now(128, &above, None), "a refused owner with no repo before: an answer");
    assert!(gone(128, &above, top), "a refused owner, the repo has no `.git` now: an answer");
    // a line that git cut, or a path that is not full, is no refusal, with or without a repo before.
    let start = "fatal: detected dubious ownership in repository at '";
    for cut in [format!("{start}/x"), format!("{start}x'\n"), format!("{start}'\n")] {
        assert!(!no_repo_now(128, cut.as_bytes(), None), "{cut:?}");
        assert!(!gone(128, cut.as_bytes(), top), "{cut:?}");
    }
    assert!(!there(128, none, top), "its `.git` is there: a failure");
    assert!(there(128, &own, top), "a refusal of the repo itself stays an answer");
    assert!(!there(128, &above, top), "a refusal of a repo above it is a failure");
    assert!(!there(128, &other, top), "a refusal of another folder is a failure");
    assert!(!there(128, &line(top.as_os_str().as_bytes()), top), "a refusal with no hint is a failure");
    assert!(!no_repo_now(1, none, None), "another exit code is no answer");
    // A path with a space and a `!` gets the quotes of git, with `'\!'` for the `!`. A tab and a byte that is no
    // UTF-8 are plain: git prints them as they are.
    for name in [&b"a b!"[..], b"a\tb", b"a\xffb"] {
        let known = top.join(OsStr::from_bytes(name));
        let at = known.as_os_str().as_bytes();
        assert!(there(128, &message(at, &quote(at)), &known), "the hint of git for {name:?}");
    }
    let spaced = top.join("a b!");
    let at = spaced.as_os_str().as_bytes();
    let wrong = [b"'".as_slice(), at, b"'"].concat();
    assert!(!there(128, &message(at, &wrong), &spaced), "a hint with other quotes");
    // git writes a fatal message of at most 4096 bytes, with its newline also when it cut the message,
    // so an output of that size is not clear. The hint ends with its newline.
    let sized = |len: usize| {
        let mut errors = line(b"/x");
        errors.resize(len - 1, b'x');
        errors.push(b'\n');
        errors
    };
    assert!(!no_repo_now(128, &sized(crate::git::ERRORS_CAP), None), "an output that git can have cut");
    assert!(no_repo_now(128, &sized(crate::git::ERRORS_CAP - 1), None), "control: one byte less");
    let whole = message(at, &quote(at));
    assert!(!there(128, &whole[..whole.len() - 1], &spaced), "a hint with no newline");
    // git prints each control byte of a path but a tab and a newline as `?`, and a quote or a
    // newline in a path can end the quote or the line. So a refusal names such a repo only in an unclear way, and it
    // is a failure: two paths can print the same.
    for name in [&b"a?b"[..], b"a\rb", b"a'b", b"a\nb"] {
        let known = top.join(OsStr::from_bytes(name));
        let printed: Vec<u8> =
            known.as_os_str().as_bytes().iter().map(|&b| if b == b'\r' { b'?' } else { b }).collect();
        let quoted = [b"'".as_slice(), printed.as_slice(), b"'"].concat();
        assert!(!there(128, &message(&printed, &quoted), &known), "{name:?}");
    }
    // The first line of a refusal of a folder whose name has a quote and a newline can name another repo, but its last
    // line is no hint for that repo.
    let plain = top.join("q");
    let trap = [top.as_os_str().as_bytes(), b"/q'\nx"].concat();
    let quoted = [b"'".as_slice(), top.as_os_str().as_bytes(), b"/q'\\''\nx'"].concat();
    assert!(!there(128, &message(&trap, &quoted), &plain), "a path with a quote and a newline");
    assert!(there(128, &refused(plain.as_path()), &plain), "control: a refusal of that repo itself");
    // The real look for the `.git` of the repo, in a folder of the test, with a refusal of a fixed folder.
    let real = private_dir("no-repo-now");
    let fixture = refused(Path::new("/frn-fixture"));
    assert!(no_repo_now(128, none, Some(&real)), "no `.git`: an answer");
    assert!(no_repo_now(128, &fixture, Some(&real)), "a refusal of another folder, with no `.git`: an answer");
    fs::create_dir(real.join(".git")).unwrap();
    assert!(!no_repo_now(128, none, Some(&real)), "its `.git` is there: a failure");
    assert!(!no_repo_now(128, &fixture, Some(&real)), "a refusal of another folder, with its `.git`: a failure");
    let _ = fs::remove_dir_all(&real);
}

#[test]
fn git_stays_off_where_frn_cannot_reap_its_children() {
    // the spawn of std waits for a child that gives an error before exec, and stops frn when that
    // wait fails. So frn checks that it can reap a child. The scripted wait fails as a policy that denies the wait
    // would, and reaps nothing, so the child stays frn's, and a wait that does not block reaps it at once
    //. Real children that only end, and no signal.
    use crate::sandbox::{Reaps, WAITS, Waits};
    fn denied(_: libc::pid_t) -> std::io::Result<()> {
        Err(std::io::Error::from_raw_os_error(libc::EPERM))
    }
    let mut reaps = Reaps::new();
    let why = reaps.check(&Waits { wait_pid: denied, ..WAITS });
    assert!(why.as_ref().is_err_and(|w| w.starts_with("frn cannot wait for its children")), "{why:?}");
    assert!(!reaps.owes(), "the reap by the id took the child");
    assert_eq!(Reaps::new().check(&WAITS), Ok(()), "control");
}

#[test]
fn the_check_of_git_needs_each_wait_of_git_and_keeps_a_child_that_no_wait_reaped() {
    // a host can allow the wait of std and deny a wait through a pidfd, so the first git would get a
    // wait that fails. Each denial of one wait of git fails the check, and the denial stays. The check child that the
    // denied wait did not reap stays owed, and a later check reaps it with a wait that works. Real children that only
    // end, scripted denials, and no signal; a wait that works reaps that child at once when it ended,
    // and the reap by the id, which a stop after a failed `pidfd_open` uses, is a wait of git too.
    use crate::git::Bound;
    use crate::sandbox::{Reaps, WAITS, Waits};
    fn deny<T>() -> std::io::Result<T> {
        Err(std::io::Error::from_raw_os_error(libc::EPERM))
    }
    fn no_fd(b: &Bound) -> std::io::Result<bool> {
        if matches!(b, Bound::Fd(_)) { deny() } else { b.exited() }
    }
    fn no_id(b: &Bound) -> std::io::Result<bool> {
        if matches!(b, Bound::Pid(_)) { deny() } else { b.exited() }
    }
    fn no_id_reap(b: &Bound) -> std::io::Result<Option<crate::spawn::ExitStatus>> {
        if matches!(b, Bound::Pid(_)) { deny() } else { b.reap_now() }
    }
    let cases = [
        ("the check through the pidfd", Waits { exited: no_fd, ..WAITS }),
        ("the check by the id", Waits { exited: no_id, ..WAITS }),
        ("the reap through the pidfd", Waits { reap_now: |_| deny(), ..WAITS }),
        ("the reap by the id", Waits { reap_now: no_id_reap, ..WAITS }),
        ("the wait of std", Waits { wait_pid: |_| deny(), ..WAITS }),
    ];
    for (what, waits) in cases {
        let mut reaps = Reaps::new();
        let why = reaps.check(&waits);
        assert!(why.as_ref().is_err_and(|w| w.starts_with("frn cannot wait for its children")), "{what}: {why:?}");
        // The child can still run at the denial, so the later checks look until it ended.
        let reaped = (0..200).any(|_| {
            assert_eq!(reaps.check(&WAITS), why, "{what}: the denial stays");
            let reaped = !reaps.owes();
            if !reaped {
                std::thread::sleep(Duration::from_millis(5));
            }
            reaped
        });
        assert!(reaped, "{what}: a wait that works reaps the check child");
    }
}

#[test]
fn a_check_of_git_starts_no_new_child_while_one_is_owed() {
    // a check child that no wait can reap stays owed, and frn starts no other, so at most one
    // stays. The reap finds no end, so the check can pass later, and every wait that could reap the child finds none
    // or fails, also the wait of std that a child whose end the check saw gets. Real children
    // that only end, scripted waits, and no signal.
    use crate::sandbox::{Reaps, WAITS, Waits};
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
    static FORKS: AtomicU32 = AtomicU32::new(0);
    let fork = || {
        FORKS.fetch_add(1, SeqCst);
        (WAITS.fork)()
    };
    fn denied(_: libc::pid_t) -> std::io::Result<()> {
        Err(std::io::Error::from_raw_os_error(libc::EPERM))
    }
    let none = Waits { fork, reap_now: |_| Ok(None), wait_pid_now: |_| Ok(false), wait_pid: denied, ..WAITS };
    let mut reaps = Reaps::new();
    let why = reaps.check(&none);
    assert!(why.as_ref().is_err_and(|w| w.contains("its reap found no end")), "{why:?}");
    let why = reaps.check(&none);
    assert_eq!(why.err().as_deref(), Some("frn has not reaped its last check child yet"));
    assert!(reaps.owes() && FORKS.load(SeqCst) == 1, "a second check child");
    assert_eq!(reaps.check(&Waits { fork, ..WAITS }), Ok(()), "the check passes after the reap");
    assert!(!reaps.owes() && FORKS.load(SeqCst) == 4, "the check after the reap");
}

#[test]
fn a_check_of_git_reaps_no_child_whose_end_it_did_not_see_and_keeps_one_deadline() {
    // The check holds the lock of `reaps`, so it waits for no child that still runs, and one
    // deadline 2 seconds after its start bounds its looks, its pauses and its starts. After a failed `pidfd_open`, and
    // for each later child, it first looks for the end by the id, and keeps a child whose end it did not see. The last
    // pause ends at the deadline, and no child starts after it. Each call that can give the pass
    // starts before the deadline, also when a pause or the start of a child ends after it. A scripted clock, pauses
    // and starts, scripted looks that take time or do not see the end, real children that ended before the first look
    // (`held_fork`), and no signal. One case runs on the real clock.
    use crate::git::Bound;
    use crate::sandbox::{Reaps, WAITS, Waits};
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    thread_local! {
        static START: Instant = Instant::now();
        static AHEAD: Cell<Duration> = const { Cell::new(Duration::ZERO) };
        static PAUSES: RefCell<Vec<Duration>> = const { RefCell::new(Vec::new()) };
        static PIDS: RefCell<Vec<libc::pid_t>> = const { RefCell::new(Vec::new()) };
        static SEEN: Cell<usize> = const { Cell::new(0) };
        static FROM: Cell<Option<Duration>> = const { Cell::new(None) };
        static COSTS: RefCell<VecDeque<Duration>> = const { RefCell::new(VecDeque::new()) };
        static FORK_COSTS: RefCell<VecDeque<Duration>> = const { RefCell::new(VecDeque::new()) };
        static REAP_COSTS: RefCell<VecDeque<Duration>> = const { RefCell::new(VecDeque::new()) };
        static OVER: Cell<Duration> = const { Cell::new(Duration::ZERO) };
        static BLOCKED: Cell<bool> = const { Cell::new(false) };
        static LATE_FAILS: Cell<bool> = const { Cell::new(false) };
        static OPENS: Cell<u32> = const { Cell::new(0) };
    }
    fn now() -> Instant {
        START.with(|start| *start) + AHEAD.get()
    }
    // Each pause takes `OVER` more than it asks for, as when Linux runs frn late.
    fn sleep(pause: Duration) {
        AHEAD.set(AHEAD.get() + pause + OVER.get());
        PAUSES.with_borrow_mut(|pauses| pauses.push(pause));
    }
    // A child that ended before the first look of the check, so a wait that does not block reaps it at once. Its
    // start takes the next time of `FORK_COSTS` on the scripted clock.
    fn fork() -> std::io::Result<libc::pid_t> {
        let pid = held_fork()?;
        PIDS.with_borrow_mut(|pids| pids.push(pid));
        AHEAD.set(AHEAD.get() + FORK_COSTS.with_borrow_mut(VecDeque::pop_front).unwrap_or_default());
        Ok(pid)
    }
    // Each look takes the next time of `COSTS` on the scripted clock. The looks by the id see the end only of the
    // first `SEEN` children, and of each child from the time `FROM` on.
    fn seen(b: &Bound) -> std::io::Result<bool> {
        let cost = COSTS.with_borrow_mut(VecDeque::pop_front).unwrap_or_default();
        AHEAD.set(AHEAD.get() + cost);
        let first = |pid: u32| PIDS.with_borrow(|pids| pids.iter().take(SEEN.get()).any(|&p| p as u32 == pid));
        let from = FROM.get().is_some_and(|from| AHEAD.get() >= from);
        match b {
            Bound::Pid(pid) if !first(*pid) && !from => Ok(false),
            _ => b.exited(),
        }
    }
    // Each reap that does not block takes the next time of `REAP_COSTS` on the scripted clock. With `LATE_FAILS`, a
    // reap that starts at or after the deadline fails, as a host policy can make it fail.
    fn reap_now(b: &Bound) -> std::io::Result<Option<crate::spawn::ExitStatus>> {
        let late = LATE_FAILS.get() && AHEAD.get() >= Duration::from_secs(2);
        AHEAD.set(AHEAD.get() + REAP_COSTS.with_borrow_mut(VecDeque::pop_front).unwrap_or_default());
        if late { Err(std::io::Error::from_raw_os_error(libc::EPERM)) } else { b.reap_now() }
    }
    fn wait_pid(pid: libc::pid_t) -> std::io::Result<()> {
        BLOCKED.set(true);
        (WAITS.wait_pid)(pid)
    }
    fn no_fd(_: u32) -> std::io::Result<Bound> {
        Err(std::io::Error::from_raw_os_error(libc::EMFILE))
    }
    // An open that fails for good, which would deny.
    fn no_fd_ever(_: u32) -> std::io::Result<Bound> {
        Err(std::io::Error::from_raw_os_error(libc::EINVAL))
    }
    // The open of Linux, which counts its calls.
    fn counted(pid: u32) -> std::io::Result<Bound> {
        OPENS.set(OPENS.get() + 1);
        Bound::of(pid)
    }
    let ms = Duration::from_millis;
    let late = "a check child of frn did not end in 2 seconds";
    let over = "the check of the waits of frn took more than 2 seconds";
    let timed = || Waits { fork, exited: seen, reap_now, wait_pid, now, sleep, ..WAITS };
    // A case: the children whose end the looks by the id see, the time in ms from which they see each end, the times
    // of the first looks, starts and reaps, the time that each pause takes more, whether the reaps fail after the
    // deadline, the children that start, the reason, and the pauses in all and the time at the end, in ms.
    struct Case {
        what: &'static str,
        waits: Waits,
        seen: usize,
        from: Option<u64>,
        costs: Vec<u64>,
        fork_costs: Vec<u64>,
        reap_costs: Vec<u64>,
        over: u64,
        late_fails: bool,
        opens: Option<u32>,
        forks: usize,
        why: &'static str,
        paused: u64,
        ends: u64,
    }
    let case = |what, seen, forks, why, paused, ends| Case {
        what,
        waits: timed(),
        seen,
        from: None,
        costs: vec![],
        fork_costs: vec![],
        reap_costs: vec![],
        over: 0,
        late_fails: false,
        opens: None,
        forks,
        why,
        paused,
        ends,
    };
    let cases = [
        Case { waits: Waits { open: no_fd, ..timed() }, ..case("after a failed pidfd_open", 0, 1, late, 2000, 2000) },
        case("for the second child", 1, 2, late, 2000, 2000),
        case("for the third child", 2, 3, late, 2000, 2000),
        Case { costs: vec![1990], ..case("in the time that the first child left", 1, 2, late, 10, 2000) },
        Case { costs: vec![1990, 0, 20], ..case("past the deadline after the second child", 3, 2, over, 0, 2010) },
        // An end that a look would see only after the deadline: after a pause that ended late, after a start that
        // ended late, and at the deadline itself, before the wait of std.
        Case { from: Some(2000), over: 30, ..case("a pause that ends after the deadline", 2, 3, late, 1279, 2029) },
        Case {
            costs: vec![1999],
            fork_costs: vec![0, 0, 11],
            ..case("a start that ends after the deadline", 3, 3, late, 0, 2010)
        },
        Case { costs: vec![0, 0, 0, 2000], ..case("a look that ends at the deadline", 3, 3, over, 0, 2000) },
        // A look by the id after the deadline, which would deny, and a start after a reap that ended after it.
        Case { costs: vec![2010], ..case("a look by the id after the deadline", 0, 1, over, 0, 2010) },
        Case { reap_costs: vec![2010], ..case("a reap that ends after the deadline", 3, 1, over, 0, 2010) },
        // a reap that would start at the deadline. After a pidfd_open that failed for good, its reap
        // would give that denial. Through the pidfd and for the second child, the reap fails there, which would deny.
        // And an open of a pidfd after a start that ended after the deadline.
        Case {
            waits: Waits { open: no_fd_ever, ..timed() },
            costs: vec![2000],
            ..case("a reap by the id after a failed pidfd_open at the deadline", 1, 1, over, 0, 2000)
        },
        Case {
            costs: vec![0, 2000],
            late_fails: true,
            ..case("a reap through the pidfd at the deadline", 1, 1, over, 0, 2000)
        },
        Case {
            costs: vec![0, 0, 2000],
            late_fails: true,
            ..case("a reap of the second child at the deadline", 2, 2, over, 0, 2000)
        },
        Case {
            waits: Waits { open: counted, ..timed() },
            fork_costs: vec![2010],
            opens: Some(0),
            ..case("an open of a pidfd after a start that ended late", 0, 1, over, 0, 2010)
        },
    ];
    for c in cases {
        AHEAD.set(Duration::ZERO);
        PAUSES.with_borrow_mut(Vec::clear);
        PIDS.with_borrow_mut(Vec::clear);
        PIDFDS.with_borrow_mut(Vec::clear);
        SEEN.set(c.seen);
        FROM.set(c.from.map(ms));
        COSTS.set(c.costs.into_iter().map(ms).collect());
        FORK_COSTS.set(c.fork_costs.into_iter().map(ms).collect());
        REAP_COSTS.set(c.reap_costs.into_iter().map(ms).collect());
        OVER.set(ms(c.over));
        LATE_FAILS.set(c.late_fails);
        OPENS.set(0);
        BLOCKED.set(false);
        let (what, mut reaps) = (c.what, Reaps::new());
        assert_eq!(reaps.check(&c.waits), Err(c.why.to_string()), "{what}");
        let pauses = PAUSES.take();
        assert_eq!(pauses.iter().sum::<Duration>(), ms(c.paused), "{what}: the pauses {pauses:?}");
        assert!(pauses.iter().all(|p| !p.is_zero() && *p <= ms(64)), "{what}: {pauses:?}");
        assert_eq!(AHEAD.get(), ms(c.ends), "{what}: the time at the end");
        assert!(!BLOCKED.get(), "{what}: a wait that blocks");
        assert!(c.opens.is_none_or(|opens| OPENS.get() == opens), "{what}: {} opens of a pidfd", OPENS.get());
        assert_eq!(PIDS.with_borrow(Vec::len), c.forks, "{what}: the children of the check");
        assert!(!reaps.owes(), "{what}: the child that ended stays owed");
        assert!(
            PIDFDS.with_borrow(|held| held.iter().all(|one| reaped_held(one))),
            "{what}: a child that no wait reaped"
        );
        assert_eq!(reaps.check(&Waits { fork: held_fork, ..WAITS }), Ok(()), "{what}: a new check passes");
    }
    // The real clock and pauses.
    LATE_FAILS.set(false);
    SEEN.set(0);
    FROM.set(None);
    OVER.set(Duration::ZERO);
    let mut reaps = Reaps::new();
    let start = Instant::now();
    let why = reaps.check(&Waits { fork, open: no_fd, exited: seen, ..WAITS });
    assert_eq!(why, Err(late.to_string()), "on the real clock");
    assert!(start.elapsed() >= Duration::from_secs(2), "{:?}", start.elapsed());
    assert!(!reaps.owes(), "on the real clock: the child that ended stays owed");
}

#[test]
fn a_check_of_git_whose_waits_keep_giving_eintr_ends_at_once_and_keeps_its_child_owed() {
    // a host policy can give EINTR for a wait that it does not run, and no wait of frn sleeps, so each
    // wait tries at most 3 times. The check then ends at once, also while it holds the lock of `reaps`, keeps its
    // child owed until a wait reaps it, and can pass later. The seam gives EINTR on this thread with no call
    // (`INTERRUPTS`). Real children that only end, and no signal. While each look gives EINTR, the scripted pidfd
    // shows that Linux still holds the child, so `collect` makes the waits by the id too.
    use crate::sandbox::{INTERRUPTS, Reaps, WAITS, Waits};
    let set = |tries: [usize; 3]| INTERRUPTS.with(|cell| cell.set(tries));
    // each child has a pidfd of the test (`kept_fork`), which reaps it at the end if frn did not.
    PIDFDS.with_borrow_mut(Vec::clear);
    let kept = Waits { fork: kept_fork, ..WAITS };
    let shown = Waits { hold: |_| git::Held::Attached { ended: false }, ..kept };
    let left = || INTERRUPTS.with(std::cell::Cell::get);
    let why = Err("frn cannot wait for its children: Interrupted system call (os error 4)".to_string());
    // `waitid` and `waitpid` with no wait: the look through the pidfd tries 3 times, then the new look and each wait
    // of `collect`.
    // the test keeps what it sees, and asserts only after a wait reaped the child, so a failed
    // assertion leaves no child.
    set([100, 0, 100]);
    let mut reaps = Reaps::new();
    let first = (reaps.check(&shown), left(), reaps.owes());
    // The owed child gets the same look and waits at the start of the next check, which starts no new child.
    let next = (reaps.check(&shown).err(), left());
    // With waits that work, a wait reaps the child once it ended, and the check runs again and passes.
    set([0; 3]);
    let until = Instant::now() + Duration::from_secs(10);
    let mut passed = reaps.check(&kept).is_ok();
    while !passed && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(1));
        passed = reaps.check(&kept).is_ok();
    }
    assert!(passed && !reaps.owes(), "the check did not pass");
    // 3 tries of each: the look through the pidfd, then in `collect` the look through the pidfd, its reap, the reap
    // by the id, `waitpid` with no wait, and the look by the id that a pidfd that shows the child allows.
    assert_eq!(first, (why.clone(), [85, 0, 97], true), "the look through the pidfd, and no wait reaped the child");
    let owed = Some("frn has not reaped its last check child yet".to_string());
    assert_eq!(next, (owed, [73, 0, 94]), "the look and the waits of `collect`");
    // `waitpid` that waits, on the third child, whose end the check saw: the reap by the id takes it at once.
    set([0, 100, 0]);
    let mut reaps = Reaps::new();
    assert_eq!(reaps.check(&kept), why, "the wait of std");
    assert_eq!(left(), [0, 97, 0], "3 tries of the wait of std");
    assert!(!reaps.owes(), "the reap by the id took the child that ended");
    set([0; 3]);
    assert_eq!(reaps.check(&kept), Ok(()), "a later check runs and passes");
    // Two tries that give EINTR, then the call: the wait tries again, and the check passes.
    set([2, 2, 0]);
    assert_eq!(Reaps::new().check(&kept), Ok(()), "2 tries that give EINTR");
    assert_eq!(left(), [0; 3]);
    // frn reaped each child, so the drop of the pidfds of the test reaps none, and a debt that a
    // check dropped shows here.
    assert!(PIDFDS.with_borrow(|held| held.iter().all(|one| reaped_held(one))), "frn reaped each child");
    PIDFDS.with_borrow_mut(Vec::clear);
}

#[test]
fn a_wait_of_the_check_that_gives_eintr_at_its_deadline_gets_no_new_try() {
    // a try of a wait that starts at or after the deadline of the check is no evidence. So a wait
    // that gave EINTR then gives EINTR, the check gives `Later`, and a new check can pass. A scripted clock, on which
    // the wait of std of the third child takes `COST`, one scripted EINTR of that wait (`INTERRUPTS`), real children
    // that ended before the check (`held_fork`), and no signal.
    use crate::sandbox::{INTERRUPTS, Reaps, WAITS, Waits};
    use std::cell::Cell;
    thread_local! {
        static START: Instant = Instant::now();
        static AHEAD: Cell<Duration> = const { Cell::new(Duration::ZERO) };
        static COST: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    }
    fn now() -> Instant {
        START.with(|start| *start) + AHEAD.get()
    }
    fn wait_pid(pid: libc::pid_t) -> std::io::Result<()> {
        AHEAD.set(AHEAD.get() + COST.get());
        (WAITS.wait_pid)(pid)
    }
    let waits = Waits { fork: held_fork, now, wait_pid, ..WAITS };
    let run = |cost| {
        PIDFDS.with_borrow_mut(Vec::clear);
        AHEAD.set(Duration::ZERO);
        COST.set(cost);
        INTERRUPTS.with(|cell| cell.set([0, 1, 0]));
        let mut reaps = Reaps::new();
        let why = reaps.check(&waits);
        assert_eq!(INTERRUPTS.with(Cell::get), [0; 3], "the one EINTR");
        assert!(!reaps.owes(), "the cleanup reaped the child");
        assert!(
            PIDFDS.with_borrow(|held| held.len() == 3 && held.iter().all(|one| reaped_held(one))),
            "each child is reaped"
        );
        (why, reaps)
    };
    let (why, mut reaps) = run(Duration::from_millis(2010));
    assert_eq!(why, Err("frn cannot wait for its children: Interrupted system call (os error 4)".to_string()));
    assert_eq!(reaps.check(&Waits { fork: held_fork, ..WAITS }), Ok(()), "a new check passes");
    // The control: the same EINTR before the deadline gets its new try, which reaps the child.
    assert_eq!(run(Duration::ZERO).0, Ok(()), "a new try before the deadline");
}

#[test]
fn an_echild_from_one_wait_does_not_drop_a_check_child_that_another_wait_reaps() {
    // a host policy can give ECHILD for a wait that it does not run, so the child can still be
    // there. frn then reaps it at once with another wait, and no ECHILD drops it. The policy stays
    // during that reap, and the child is gone after it. A child whose end the check saw gets the
    // wait of std too, and the test looks at the child through its own pidfd, which names only that child. Real
    // children that ended before the check (`held_fork`), and no signal.
    use crate::git::Bound;
    use crate::sandbox::{Reaps, WAITS, Waits};
    let fork = held_fork;
    fn echild<T>() -> std::io::Result<T> {
        Err(std::io::Error::from_raw_os_error(libc::ECHILD))
    }
    fn no_id(b: &Bound) -> std::io::Result<bool> {
        if matches!(b, Bound::Pid(_)) { echild() } else { b.exited() }
    }
    fn no_id_reap(b: &Bound) -> std::io::Result<Option<crate::spawn::ExitStatus>> {
        if matches!(b, Bound::Pid(_)) { echild() } else { b.reap_now() }
    }
    fn no_fd(_: u32) -> std::io::Result<Bound> {
        Err(std::io::Error::from_raw_os_error(libc::EINVAL))
    }
    let cases = [
        ("the check by the id, and the pidfd reaps", Waits { fork, exited: no_id, ..WAITS }),
        ("the reap by the id, and waitpid reaps", Waits { fork, open: no_fd, reap_now: no_id_reap, ..WAITS }),
        (
            "each wait that does not block, and the wait of std reaps",
            Waits { fork, reap_now: |_| echild(), wait_pid_now: |_| echild(), ..WAITS },
        ),
    ];
    for (what, waits) in cases {
        PIDFDS.with_borrow_mut(Vec::clear);
        let mut reaps = Reaps::new();
        let why = reaps.check(&waits);
        assert!(why.as_ref().is_err_and(|w| w.starts_with("frn cannot wait for its children")), "{what}: {why:?}");
        assert!(!reaps.owes(), "{what}: the check child stays owed");
        let gone = PIDFDS.with_borrow(|held| held.len() == 1 && reaped_held(&held[0]));
        assert!(gone, "{what}: the check child is still there");
    }
}

#[test]
fn a_check_child_that_each_wait_calls_no_child_of_frn_stays_owed_until_a_reap_or_a_hangup() {
    // a host policy can give EINTR for each look and ECHILD for each wait of a child that is still
    // frn's. So no ECHILD drops a check child, and frn starts no other while it is owed. Only a reap, or a pidfd that
    // shows that a reaper took it, ends the debt. `collect` looks again first, so a look that works
    // later lets the wait of std reap it. Children that ended before the check (`held_fork`), scripted waits, and no
    // signal.
    use crate::sandbox::{Reaps, WAITS, Waits};
    use std::cell::Cell;
    fn err<T>(code: i32) -> std::io::Result<T> {
        Err(std::io::Error::from_raw_os_error(code))
    }
    let denied = Waits {
        fork: held_fork,
        exited: |_| err(libc::EINTR),
        reap_now: |_| err(libc::ECHILD),
        wait_pid_now: |_| err(libc::ECHILD),
        wait_pid: |_| err(libc::ECHILD),
        ..WAITS
    };
    let why = "frn cannot wait for its children: Interrupted system call (os error 4)";
    // A check whose child is owed. A second check starts no child.
    let owed = || {
        PIDFDS.with_borrow_mut(Vec::clear);
        let mut reaps = Reaps::new();
        assert_eq!(reaps.check(&denied), Err(why.to_string()));
        assert_eq!(reaps.check(&denied).err().as_deref(), Some("frn has not reaped its last check child yet"));
        assert!(reaps.owes(), "a check child that no wait reaped");
        let there = PIDFDS.with_borrow(|held| held.len() == 1 && held[0].exited().is_ok_and(|ended| ended));
        assert!(there, "one check child, which is not reaped");
        reaps
    };
    // A wait that works reaps the owed child, and the check then runs and passes.
    let mut reaps = owed();
    assert_eq!(reaps.check(&Waits { fork: held_fork, ..WAITS }), Ok(()), "the reap through the pidfd");
    assert!(!reaps.owes());
    assert!(
        PIDFDS.with_borrow(|held| held.len() == 4 && held.iter().all(|one| reaped_held(one))),
        "each child is reaped"
    );
    // Another reaper takes the owed child: a pidfd that shows the reap ends the debt, with no wait.
    let mut reaps = owed();
    assert!(PIDFDS.with_borrow(|held| held[0].reap_now().is_ok_and(|status| status.is_some())), "the test reaps it");
    PIDFDS.with_borrow(|held| assert_reap_shown(&held[0], &format!("test child {}", held[0].1)));
    assert_eq!(reaps.check(&Waits { fork: held_fork, ..WAITS }), Ok(()), "the pidfd ends the debt");
    assert!(!reaps.owes());
    assert!(
        PIDFDS.with_borrow(|held| held.len() == 4 && held.iter().all(|one| reaped_held(one))),
        "each child is reaped"
    );
    // A look that fails once and then works: the new look of `collect` sees the end, so the wait of std reaps the
    // child after each wait that does not block gave ECHILD.
    thread_local! {
        static LOOKS: Cell<usize> = const { Cell::new(0) };
    }
    fn once(b: &git::Bound) -> std::io::Result<bool> {
        LOOKS.set(LOOKS.get() + 1);
        if LOOKS.get() == 1 { err(libc::EINTR) } else { b.exited() }
    }
    PIDFDS.with_borrow_mut(Vec::clear);
    let mut reaps = Reaps::new();
    assert_eq!(reaps.check(&Waits { exited: once, wait_pid: WAITS.wait_pid, ..denied }), Err(why.to_string()));
    assert!(!reaps.owes(), "the wait of std reaped the child after the new look");
    assert!(PIDFDS.with_borrow(|held| held.len() == 1 && reaped_held(&held[0])), "the child is reaped");
    assert_eq!(LOOKS.get(), 2, "one new look");
}

#[test]
fn a_lookup_of_git_reaps_an_owed_check_child_also_when_git_is_gone() {
    // Each lookup of git takes the lock of the check once, and an owed check child
    // gets its waits then, also when frn cannot make the sandbox, and no check starts. Children that ended before the
    // check (`held_fork`), scripted waits that reap nothing, and no signal.
    use crate::sandbox::{Reaps, WAITS, Waits, git_with, reaps_with};
    use std::sync::Mutex;
    static OWED: Mutex<Reaps> = Mutex::new(Reaps::new());
    fn denied(_: libc::pid_t) -> std::io::Result<()> {
        Err(std::io::Error::from_raw_os_error(libc::EPERM))
    }
    fn collected(check: bool) -> Result<(), String> {
        reaps_with(&OWED, &Waits { fork: held_fork, ..WAITS }, check)
    }
    PIDFDS.with_borrow_mut(Vec::clear);
    let none =
        Waits { fork: held_fork, reap_now: |_| Ok(None), wait_pid_now: |_| Ok(false), wait_pid: denied, ..WAITS };
    let why = OWED.lock().unwrap().check(&none);
    assert!(why.is_err_and(|w| w.contains("its reap found no end")));
    assert!(OWED.lock().unwrap().owes(), "an owed check child");
    assert!(matches!(git_with(std::path::Path::new("/nonexistent/frn-git"), collected), Err(None)));
    assert!(!OWED.lock().unwrap().owes(), "the lookup reaped the owed check child");
    let reaped = PIDFDS.with_borrow(|held| held.len() == 1 && reaped_held(&held[0]));
    assert!(reaped, "the child is reaped, and no check started");
}

#[test]
fn a_test_child_whose_setup_fails_is_reaped() {
    // a fixture that starts a child reaps it when its setup fails, so no child stays. The pidfd
    // of the fixture fails here, after the test took its own. No signal.
    use crate::git::Bound;
    use std::cell::RefCell;
    thread_local! {
        static SPARE: RefCell<Option<Bound>> = const { RefCell::new(None) };
    }
    fn fails(pid: u32) -> std::io::Result<Bound> {
        SPARE.set(Some(Bound::of(pid)?));
        Err(std::io::Error::from_raw_os_error(libc::EMFILE))
    }
    PIDFDS.with_borrow_mut(Vec::clear);
    assert!(held_fork_with(fails).is_err_and(|e| e.raw_os_error() == Some(libc::EMFILE)));
    assert!(PIDFDS.with_borrow(Vec::is_empty), "the fixture holds no child");
    let spare = SPARE.take().expect("the pidfd of the test");
    assert!(spare.exited().is_err_and(|e| e.raw_os_error() == Some(libc::ECHILD)), "the fixture reaped its child");
    assert_reap_shown(&spare, "the child of the failed setup");
    assert_eq!(spare.hold(), git::Held::Released, "the pidfd shows the reap");
    // through the fixture, a look that fails, a first reap that finds no end, then a reap. The error is
    // that of the look alone, and the child is reaped.
    thread_local! {
        static REAPS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    fn spare_too(pid: u32) -> std::io::Result<Bound> {
        SPARE.set(Some(Bound::of(pid)?));
        Bound::of(pid)
    }
    fn eio(_: &Bound) -> std::io::Result<bool> {
        Err(std::io::Error::from_raw_os_error(libc::EIO))
    }
    fn empty_first(held: &Bound) -> std::io::Result<Option<crate::spawn::ExitStatus>> {
        REAPS.set(REAPS.get() + 1);
        if REAPS.get() == 1 { Ok(None) } else { held.reap_now() }
    }
    fn denied(_: &Bound) -> std::io::Result<Option<crate::spawn::ExitStatus>> {
        Err(std::io::Error::from_raw_os_error(libc::EPERM))
    }
    LEFT.with_borrow_mut(Vec::clear);
    let failed = held_fork_by(spare_too, eio, empty_first);
    assert!(failed.is_err_and(|e| e.raw_os_error() == Some(libc::EIO)), "the error of the look, after a cleanup");
    assert!(REAPS.get() >= 2, "a reap that found no end, then a new try");
    let spare = SPARE.take().expect("the pidfd of the test");
    assert!(reaped_held(&spare), "the fixture reaped its child");
    assert!(PIDFDS.with_borrow(Vec::is_empty) && LEFT.with_borrow(Vec::is_empty), "the fixture holds no child");
    // A cleanup that keeps failing names the child, and the fixture keeps its pidfd for a later cleanup.
    let failed = held_fork_by(spare_too, eio, denied).err().map(|e| e.to_string()).unwrap_or_default();
    assert!(failed.contains(", then its cleanup: child "), "{failed}");
    assert!(failed.ends_with(": Operation not permitted (os error 1)"), "{failed}");
    assert_eq!(LEFT.with_borrow(Vec::len), 1, "the fixture keeps the child that its cleanup did not reap");
    LEFT.with_borrow_mut(Vec::clear);
    let spare = SPARE.take().expect("the pidfd of the test");
    assert!(reaped_held(&spare), "the later cleanup reaped it");
}

/// Fails the test when the pidfd `held` of `child`, which the test saw reaped, does not show the reap: a hangup of a
/// poll (Linux 6.9 on), or the line `Pid:\t-1` of its fdinfo (Linux 6.2 on, with `/proc`). The tests need a host that
/// shows it, so the failure names the child and the sample. The test looks itself, with no call of `Bound::hold`, so
/// a change to `hold` cannot change it.
fn assert_reap_shown(held: &git::Bound, child: &str) {
    let view = pidfd_view(held);
    assert!(reap_shown(&view), "the pidfd of {child} shows no reap: {view:?}");
}

#[test]
fn a_pidfd_shows_a_child_that_runs_a_child_that_ended_and_its_reap() {
    // `Bound::hold` on a real child that ends when the test closes its stdin, and the fdinfo line that
    // it reads. Where `/proc` shows the fdinfo, Linux still holds the child until its reap. No signal;
    // at each step the test reads the id of the fdinfo and the bits of a poll itself, and it asserts only after
    // its reap, so a failed assertion leaves no child. Linux gives that id in the PID namespace of the `/proc` mount,
    // so the test needs a `/proc` of its own namespace (R2, `--mount-proc`).
    use crate::git::Held;
    let (pid, mut owned, held) = gated();
    owned.lose();
    let runs = (held.hold(), pidfd_view(&held));
    held.close();
    ended(&held);
    let ends = (held.hold(), pidfd_view(&held));
    // the test reaps by the id with a wait of its own (`fixture_wait`), and not with `Bound::reap_now`,
    // whose behaviour other tests check.
    let reaped = reap_soon(|| fixture_wait(held.pid));
    let after = (held.hold(), pidfd_view(&held));
    assert!(reaped.is_ok(), "the test reaps the child {}: {reaped:?}", held.pid);
    let bits = |view: &PidfdView, bit: libc::c_short| view.revents.ok().map(|revents| revents & bit != 0);
    let (end, hangup) = (libc::POLLIN, libc::POLLHUP);
    // each poll of the test must work, so a poll that failed shows as a failure of the test, and
    // no assertion below takes it for a state.
    let polled = [&runs.1, &ends.1, &after.1].iter().all(|view| view.revents.is_ok());
    let polls = [runs.1.revents, ends.1.revents, after.1.revents];
    assert!(polled, "a poll of the pidfd of the test failed, at the run, the end or the reap: {polls:?}");
    let info = runs.1.info.clone();
    let shown = matches!(info, FdInfo::Id(_));
    let host = info == FdInfo::Id(pid.to_string()) || matches!(info, FdInfo::NoId | FdInfo::NoFile);
    assert!(host, "the id of the child, or a host with no id in the fdinfo: {info:?}");
    assert!(bits(&runs.1, end | hangup).is_none_or(|set| !set), "a child that runs shows no end");
    let runs_now = if shown { Held::Attached { ended: false } } else { Held::Unknown };
    assert_eq!(runs.0, runs_now, "a child that runs: {:?}", runs.1);
    assert_eq!(ends.1.info, info, "the same fdinfo until the reap");
    assert!(bits(&ends.1, end).is_none_or(|set| set) && bits(&ends.1, hangup).is_none_or(|set| !set), "an end");
    let ended_now = if shown { Held::Attached { ended: true } } else { Held::Unknown };
    assert_eq!(ends.0, ended_now, "a child that ended and waits for its reap: {:?}", ends.1);
    // where the fdinfo showed the id, the id after the reap must be -1.
    let gone = if shown { after.1.info == FdInfo::Id("-1".into()) } else { after.1.info == info };
    assert!(gone, "Linux 6.2 on shows the reap in the fdinfo: {:?}", after.1.info);
    // the tests need a host that shows the reap, and a reaped child stays readable. No poll gives
    // an error bit.
    assert!(reap_shown(&after.1), "the tests need a host that shows the reap: {:?}", after.1);
    assert!(bits(&after.1, end).is_some_and(|set| set), "a reaped child stays readable: {:?}", after.1);
    let errors = libc::POLLERR | libc::POLLNVAL;
    assert!(polls.iter().all(|revents| revents.is_ok_and(|set| set & errors == 0)), "error bits: {polls:?}");
    assert_eq!(after.0, Held::Released, "the pidfd shows the reap: {:?}", after.1);
}

#[test]
fn the_state_of_a_pidfd_comes_from_its_hangup_and_the_pid_line_of_its_fdinfo() {
    // a hangup, or `Pid:` -1, shows the reap, a `Pid:` above 0 shows the process, and anything else
    // shows nothing.
    use crate::git::{Held, held_from};
    let info = |pid: &str| format!("pos:\t0\nflags:\t02000002\nmnt_id:\t15\nino:\t1057\nPid:\t{pid}\nNSpid:\t{pid}\n");
    let (hup, read) = (libc::POLLHUP | libc::POLLIN, libc::POLLIN);
    let rows = [
        (Some(hup), None, Held::Released),
        (Some(hup), Some(info("42")), Held::Released),
        (Some(0), Some(info("-1")), Held::Released),
        (None, Some(info("-1")), Held::Released),
        (Some(0), Some(info("42")), Held::Attached { ended: false }),
        (Some(read), Some(info("42")), Held::Attached { ended: true }),
        (None, Some(info("42")), Held::Attached { ended: false }),
        (Some(read), Some(info("0")), Held::Unknown),
        (Some(read), Some(info("x")), Held::Unknown),
        (Some(read), Some("pos:\t0\nNSpid:\t42\n".to_string()), Held::Unknown),
        (Some(read), None, Held::Unknown),
        (None, None, Held::Unknown),
    ];
    for (revents, info, want) in rows {
        // a hangup shows the reap with no read of the fdinfo.
        let reads = std::cell::Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            info.clone()
        };
        assert_eq!(held_from(revents, read), want, "{revents:?} {info:?}");
        let hangup = revents.is_some_and(|revents| revents & libc::POLLHUP != 0);
        assert_eq!(reads.get(), usize::from(!hangup), "the reads of the fdinfo: {revents:?} {info:?}");
    }
}

#[test]
fn a_read_of_the_fdinfo_has_a_limit_of_calls_and_bytes() {
    // a host policy that gives EINTR again and again, or a file that does not end, gives no state, and
    // the read ends after `INFO_TRIES` calls.
    use crate::git::{INFO_CAP, INFO_TRIES, pid_line, read_capped};
    let never = |_: &[u8]| false;
    let calls = std::cell::Cell::new(0u32);
    let eintr = |_: &mut [u8]| {
        calls.set(calls.get() + 1);
        Err(std::io::Error::from_raw_os_error(libc::EINTR))
    };
    let mut buf = [0u8; INFO_CAP];
    assert_eq!(read_capped(eintr, &mut buf, INFO_TRIES, never), None, "EINTR at each call");
    assert_eq!(calls.get(), INFO_TRIES, "one call for each try");
    let mut parts = vec![b"Pid:\t".to_vec(), b"42\n".to_vec()].into_iter();
    let two = |part: &mut [u8]| {
        let next = parts.next().unwrap_or_default();
        part[..next.len()].copy_from_slice(&next);
        Ok(next.len())
    };
    assert_eq!(read_capped(two, &mut buf, INFO_TRIES, never), Some(8), "two parts, then the end");
    assert_eq!(&buf[..8], b"Pid:\t42\n");
    let full = |part: &mut [u8]| {
        part.fill(b'x');
        Ok(part.len())
    };
    assert_eq!(read_capped(full, &mut buf, INFO_TRIES, never), None, "more than the cap");
    let slow = |part: &mut [u8]| {
        part[0] = b'x';
        Ok(1)
    };
    assert_eq!(read_capped(slow, &mut buf, INFO_TRIES, never), None, "no end in the calls");
    let failed = |_: &mut [u8]| Err(std::io::Error::from_raw_os_error(libc::EIO));
    assert_eq!(read_capped(failed, &mut buf, INFO_TRIES, never), None, "a call that fails");
    // a whole line `Pid:` ends the read, also when the next call would fail. A part of the line
    // does not.
    fn then_eio(bytes: &'static [u8]) -> impl FnMut(&mut [u8]) -> std::io::Result<usize> {
        let mut first = Some(bytes);
        move |part: &mut [u8]| match first.take() {
            Some(bytes) => {
                part[..bytes.len()].copy_from_slice(bytes);
                Ok(bytes.len())
            }
            None => Err(std::io::Error::from_raw_os_error(libc::EIO)),
        }
    }
    let whole = then_eio(b"Pos:\t0\nPid:\t-1\n");
    assert_eq!(read_capped(whole, &mut buf, INFO_TRIES, pid_line), Some(15), "a whole line, then a call that fails");
    assert_eq!(read_capped(then_eio(b"Pid:\t-1\n"), &mut buf, INFO_TRIES, never), None, "no line to stop at");
    let part = then_eio(b"Pos:\t0\nPid:\t-1");
    assert_eq!(read_capped(part, &mut buf, INFO_TRIES, pid_line), None, "a part of the line, then a call that fails");
    assert!(pid_line(b"Pid:\t5\nNSpid:\t5") && !pid_line(b"NSpid:\t5\n") && !pid_line(b"Pid:\t5"), "whole lines only");
    // a part line, and then the end of the file. Only whole lines go to `held_from`.
    let mut pieces = vec![b"Pos:\t0\nPid:\t-1".to_vec()].into_iter();
    let cut = |part: &mut [u8]| {
        let next = pieces.next().unwrap_or_default();
        part[..next.len()].copy_from_slice(&next);
        Ok(next.len())
    };
    assert_eq!(read_capped(cut, &mut buf, INFO_TRIES, pid_line), Some(14), "a part line, then the end");
    assert_eq!(crate::git::whole_lines(&buf[..14]).as_deref(), Some("Pos:\t0\n"), "only whole lines");
    let info = || crate::git::whole_lines(b"Pos:\t0\nPid:\t-1");
    assert_eq!(crate::git::held_from(Some(0), info), crate::git::Held::Unknown, "a part line shows nothing");
    assert_eq!(crate::git::held_from(Some(libc::POLLIN), || None), crate::git::Held::Unknown, "no fdinfo: no state");
}

#[test]
fn a_check_child_with_a_pidfd_gets_waits_by_its_id_only_while_its_pidfd_shows_it() {
    // a look through the pidfd of an owed check child that fails proves nothing about its id. So the
    // waits by the id come only when the pidfd shows that Linux still holds the child, and the wait of std only when
    // it shows its end. A pidfd that shows the reap drops the child with no wait. Children that ended before the check
    // (`held_fork`), scripted looks, states and waits, and no signal.
    use crate::git::{Bound, Held};
    use crate::sandbox::{Reaps, WAITS, Waits};
    use std::cell::Cell;
    thread_local! {
        /// True when the first look through the pidfd is real, else it gives EINTR. Each later look gives ECHILD.
        static FIRST: Cell<bool> = const { Cell::new(true) };
        static LOOKS: Cell<usize> = const { Cell::new(0) };
        static HOLD: Cell<Held> = const { Cell::new(Held::Unknown) };
        /// What each look by the id gives.
        static ID_ENDED: Cell<bool> = const { Cell::new(true) };
        /// The looks by the id.
        static ID_LOOKS: Cell<usize> = const { Cell::new(0) };
        /// The reaps through the pidfd, the reaps by the id, the waits with `waitpid` that do not block, and the waits
        /// of std.
        static WAITED: Cell<[usize; 4]> = const { Cell::new([0; 4]) };
        /// True when a reap through the pidfd is real, else it gives ECHILD.
        static REAL_REAP: Cell<bool> = const { Cell::new(false) };
    }
    fn err<T>(code: i32) -> std::io::Result<T> {
        Err(std::io::Error::from_raw_os_error(code))
    }
    fn count(which: usize) {
        let mut waited = WAITED.get();
        waited[which] += 1;
        WAITED.set(waited);
    }
    fn look(b: &Bound) -> std::io::Result<bool> {
        if matches!(b, Bound::Pid(_)) {
            ID_LOOKS.set(ID_LOOKS.get() + 1);
            return Ok(ID_ENDED.get());
        }
        LOOKS.set(LOOKS.get() + 1);
        match (LOOKS.get(), FIRST.get()) {
            (1, true) => b.exited(),
            (1, false) => err(libc::EINTR),
            _ => err(libc::ECHILD),
        }
    }
    fn reap_now(b: &Bound) -> std::io::Result<Option<crate::spawn::ExitStatus>> {
        let fd = matches!(b, Bound::Fd(_));
        count(usize::from(!fd));
        if fd && REAL_REAP.get() {
            return b.reap_now();
        }
        err(if fd { libc::ECHILD } else { libc::EPERM })
    }
    let waits = Waits {
        fork: held_fork,
        exited: look,
        reap_now,
        hold: |_| HOLD.get(),
        wait_pid_now: |_| {
            count(2);
            err(libc::EPERM)
        },
        wait_pid: |pid| {
            count(3);
            (WAITS.wait_pid)(pid)
        },
        ..WAITS
    };
    let start = |first, hold| {
        PIDFDS.with_borrow_mut(Vec::clear);
        FIRST.set(first);
        LOOKS.set(0);
        HOLD.set(hold);
        ID_ENDED.set(true);
        ID_LOOKS.set(0);
        WAITED.set([0; 4]);
        REAL_REAP.set(false);
        Reaps::new()
    };
    let denied = "frn cannot wait for its children: No child processes (os error 10)";
    // A pidfd that shows nothing: no wait by the id, and the child stays owed.
    let mut reaps = start(true, Held::Unknown);
    assert_eq!(reaps.check(&waits), Err(denied.to_string()));
    assert!(reaps.owes(), "the child stays owed");
    assert_eq!(WAITED.get(), [2, 0, 0, 0], "the reaps through the pidfd only");
    assert_eq!(ID_LOOKS.get(), 1, "the check by the id of the check, and no look by the id in `collect`");
    assert!(PIDFDS.with_borrow(|held| held[0].exited().is_ok_and(|ended| ended)), "the child is not reaped");
    // Another reaper takes it, and the pidfd shows that: the debt ends with no wait, and the denial stays.
    assert!(PIDFDS.with_borrow(|held| held[0].reap_now().is_ok_and(|status| status.is_some())), "the test reaps it");
    HOLD.set(Held::Released);
    WAITED.set([0; 4]);
    ID_LOOKS.set(0);
    assert_eq!(reaps.check(&waits), Err(denied.to_string()), "the denial stays");
    assert!(!reaps.owes(), "a pidfd that shows the reap ends the debt");
    assert_eq!((WAITED.get(), ID_LOOKS.get()), ([0; 4], 0), "no wait, and no look by the id");
    // A pidfd that shows the end, after a first look that gave EINTR: each wait by the id, and the wait of std reaps.
    let mut reaps = start(false, Held::Attached { ended: true });
    let later = "frn cannot wait for its children: Interrupted system call (os error 4)";
    assert_eq!(reaps.check(&waits), Err(later.to_string()));
    assert!(!reaps.owes(), "the wait of std reaped the child");
    assert_eq!(WAITED.get(), [1, 1, 1, 1], "each wait, in turn");
    assert!(PIDFDS.with_borrow(|held| held.len() == 1 && reaped_held(&held[0])), "the child is reaped");
    assert_eq!(LOOKS.get(), 2, "the first look, and the new look of the cleanup");
    assert_eq!(ID_LOOKS.get(), 0, "an end that the pidfd shows needs no look by the id");
    // a pidfd that shows the child but not its end, as after a poll that failed. After the reaps
    // fail, a look by the id that shows the end allows the wait of std, which reaps.
    let mut reaps = start(false, Held::Attached { ended: false });
    assert_eq!(reaps.check(&waits), Err(later.to_string()));
    assert!(!reaps.owes(), "the wait of std reaped the child");
    assert_eq!(WAITED.get(), [1, 1, 1, 1], "each wait, in turn");
    assert!(PIDFDS.with_borrow(|held| held.len() == 1 && reaped_held(&held[0])), "the child is reaped");
    assert_eq!(ID_LOOKS.get(), 1, "one look by the id, after the reaps");
    // A look by the id that shows no end allows no wait of std, and the child stays owed.
    let mut reaps = start(false, Held::Attached { ended: false });
    ID_ENDED.set(false);
    assert_eq!(reaps.check(&waits), Err(later.to_string()));
    assert!(reaps.owes(), "the child stays owed");
    assert_eq!((WAITED.get(), ID_LOOKS.get()), ([1, 1, 1, 0], 1), "one look by the id, and no wait of std");
    assert!(PIDFDS.with_borrow(|held| held[0].reap_now().is_ok_and(|status| status.is_some())), "the test reaps it");
    // a reap through the pidfd that works ends the cleanup, before any look by the id.
    let mut reaps = start(false, Held::Attached { ended: false });
    REAL_REAP.set(true);
    assert_eq!(reaps.check(&waits), Err(later.to_string()));
    assert!(!reaps.owes(), "the reap through the pidfd took the child");
    assert_eq!((WAITED.get(), ID_LOOKS.get()), ([1, 0, 0, 0], 0), "one reap, and no look by the id");
    assert!(PIDFDS.with_borrow(|held| held.len() == 1 && reaped_held(&held[0])), "the child is reaped");
}

/// True when the child of `held` is reaped: a look through that pidfd gives ECHILD with proof (`echild_proven`). The
/// test takes one sample of the pidfd.
fn reaped_held(held: &git::Bound) -> bool {
    held.exited().err().is_some_and(|e| echild_proven(&e, || pidfd_view(held)))
}

#[test]
fn an_echild_proves_a_reap_only_with_a_sample_that_shows_it() {
    // ECHILD proves a reap only with a sample that shows the release, a hangup, or the id -1.
    // The id -1 is proof also after a failed poll. ECHILD with the id of the child, an error bit with the id of the
    // child, a failed read, no fdinfo, no line `Pid:` or a failed poll with no id is no proof. Another error is no
    // proof, and the test takes no sample for it. Scripted samples, with no child and no signal.
    let echild = std::io::Error::from_raw_os_error(libc::ECHILD);
    let eperm = std::io::Error::from_raw_os_error(libc::EPERM);
    let view = |info, revents| PidfdView { info, revents };
    let released = view(FdInfo::Id("-1".into()), Ok(libc::POLLIN));
    assert!(echild_proven(&echild, || released.clone()), "the id -1");
    assert!(echild_proven(&echild, || view(FdInfo::NoFile, Ok(libc::POLLIN | libc::POLLHUP))), "a hangup");
    let unpolled = view(FdInfo::Id("-1".into()), Err(libc::EINTR));
    assert!(echild_proven(&echild, || unpolled), "the id -1 after a failed poll");
    let none = [
        (view(FdInfo::Id("42".into()), Ok(libc::POLLIN)), "the id of the child"),
        (view(FdInfo::Id("42".into()), Ok(libc::POLLIN | libc::POLLERR)), "an error bit and the id of the child"),
        (view(FdInfo::Failed, Ok(libc::POLLIN)), "a failed read"),
        (view(FdInfo::NoFile, Ok(libc::POLLIN)), "no fdinfo"),
        (view(FdInfo::NoId, Ok(0)), "no line `Pid:`"),
        (view(FdInfo::NoId, Err(libc::EINTR)), "a failed poll and no id"),
    ];
    for (sample, what) in none {
        assert!(!echild_proven(&echild, || sample), "ECHILD with {what}");
    }
    let looks = std::cell::Cell::new(0);
    let counted = || {
        looks.set(looks.get() + 1);
        released.clone()
    };
    assert!(!echild_proven(&eperm, counted) && looks.get() == 0, "no ECHILD, and no sample");
}

/// A check child for a test (`sandbox::fork_end`) with a pidfd of the test in `PIDFDS`, and no look or wait, so the
/// tries that a test scripts (`INTERRUPTS`) count only the calls of frn. The `Kept` reaps the child when it drops, if
/// no wait of frn reaped it.
fn kept_fork() -> std::io::Result<libc::pid_t> {
    let pid = fork_kept()?;
    match git::Bound::of(pid as u32) {
        Ok(held) => {
            PIDFDS.with_borrow_mut(|all| all.push(Kept(held, pid)));
            Ok(pid)
        }
        Err(e) => {
            let named = |c: std::io::Error| std::io::Error::new(c.kind(), format!("child {pid}: {c}"));
            Err(with_cleanup(e, reap_soon(|| fixture_wait(pid)).map_err(named)))
        }
    }
}

#[test]
fn a_check_of_git_needs_the_check_by_the_id_to_see_the_end_that_the_pidfd_saw() {
    // a stop after a failed `pidfd_open` checks git by its id, so that check must see the end that
    // the pidfd showed. A host where it finds no end gets no git. Real children that only end, and no signal.
    use crate::git::Bound;
    use crate::sandbox::{Reaps, WAITS, Waits};
    fn no_end(b: &Bound) -> std::io::Result<bool> {
        if matches!(b, Bound::Pid(_)) { Ok(false) } else { b.exited() }
    }
    let mut reaps = Reaps::new();
    let why = reaps.check(&Waits { exited: no_end, ..WAITS });
    assert_eq!(why, Err("a check by the id of a check child of frn that ended found no end".to_string()));
    assert!(!reaps.owes(), "the pidfd reaps the check child at once");
    assert_eq!(reaps.check(&WAITS), why, "the denial stays");
}

#[test]
fn a_check_of_git_that_could_not_start_its_child_runs_again() {
    // a fork with no memory can pass, so only a pass and a denial stay. Real children that only
    // end, and no signal.
    use crate::sandbox::{Reaps, WAITS, Waits};
    let no_fork = Waits { fork: || Err(std::io::Error::from_raw_os_error(libc::EAGAIN)), ..WAITS };
    let mut reaps = Reaps::new();
    let why = reaps.check(&no_fork);
    assert!(why.as_ref().is_err_and(|w| w.starts_with("frn cannot start a child")), "{why:?}");
    assert_eq!(reaps.check(&WAITS), Ok(()), "a later check runs and passes");
    assert_eq!(reaps.check(&no_fork), Ok(()), "the pass stays, with no new check");
    assert!(!reaps.owes());
}

#[test]
fn the_sandbox_of_git_needs_a_host_where_frn_can_reap_its_children() {
    // the check of `reaps_with` is part of the sandbox of git, so no git starts where it fails.
    // The check is scripted. It needs the real owner of git, so it runs outside a user namespace (R5a). No signal.
    let Some(_) = crate::sandbox::required(crate::sandbox::GIT) else { return };
    let git = std::path::Path::new(crate::sandbox::GIT);
    fn denied(_: bool) -> Result<(), String> {
        Err("denied".to_string())
    }
    fn passed(_: bool) -> Result<(), String> {
        Ok(())
    }
    assert!(matches!(crate::sandbox::git_with(git, denied), Err(Some(why)) if why == "denied"));
    assert!(crate::sandbox::git_with(git, passed).is_ok(), "control");
}

#[test]
fn frn_decides_once_between_a_stop_and_the_end_of_git() {
    // scripted answers of `stopped`, in order, then the last one again. No child and no signal.
    use crate::git::{Reap, exit_with};
    let run = |stops: &[bool]| {
        let calls = std::cell::Cell::new(0usize);
        let stopped = || {
            let i = calls.get();
            calls.set(i + 1);
            stops[i.min(stops.len() - 1)]
        };
        let mut owned = crate::kill::Ticket::take().own(1u32);
        owned.lose();
        let (mut reap, mut reaps) = (Reap::Owed, 0);
        let mut reap_now = || {
            reaps += 1;
            Ok(Some(crate::spawn::ExitStatus::from_raw(0)))
        };
        let out =
            exit_with(&mut owned, &mut reap, b"x".to_vec(), &stopped, &mut || {}, &mut || Ok(true), &mut reap_now);
        (out.map(|o| o.is_some()), reap, reaps)
    };
    assert_eq!(run(&[true]), (Ok(false), Reap::Owed, 0), "a stop before the end: git stays for the stop");
    assert_eq!(run(&[false, true]), (Ok(false), Reap::Owed, 0), "a stop at the decision: git stays for the stop");
    assert_eq!(
        run(&[false, false, true]),
        (Ok(true), Reap::Done, 1),
        "a stop after the decision: the call is complete"
    );
}

#[test]
fn a_fixture_keeps_its_name_until_its_test_ends() {
    // a test can remove its fixture before it ends. Another run with the same process id, as in
    // another PID namespace, must not get that name then, or the end of the first test removes the folder of the other
    // run. No git and no signal.
    let (sent, got) = std::sync::mpsc::channel();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let first = std::thread::spawn(move || {
        let root = fixture("reuse");
        fs::remove_dir_all(&root).unwrap();
        sent.send(root).unwrap();
        let _ = wait.recv();
    });
    let root = got.recv().unwrap();
    let other = exclusive_dir(|n| format!("frn-test-{}-{n}-reuse", std::process::id()));
    go.send(()).unwrap();
    first.join().unwrap();
    let kept = other.exists();
    let _ = fs::remove_dir_all(&other);
    assert!(kept, "the end of the first test removed {} (its fixture: {})", other.display(), root.display());
}

#[test]
fn the_last_step_before_the_exec_of_git_keeps_its_alarm_open_and_the_rest_of_the_first_mask() {
    // the first mask of frn comes back in the last step before exec. When the launcher blocked
    // SIGALRM, that step must not block the alarm of `git::arm` again, and the rest of the mask stays.
    let job = fork_job(|| {
        // SAFETY: an all-zero sigset is valid before sigemptyset, and the calls take live stack values.
        let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        unsafe {
            libc::sigemptyset(&raw mut set);
            libc::sigaddset(&raw mut set, libc::SIGALRM);
            libc::sigaddset(&raw mut set, libc::SIGUSR2);
            libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut());
        }
        if crate::input::block_signals().is_err() {
            return 10;
        }
        let mut cmd = crate::spawn::Command::new("grep");
        cmd.args(["^SigBlk:", "/proc/self/status"]);
        let end = by(Duration::from_secs(5));
        crate::git::arm(&mut cmd, end);
        let Ok(Some(out)) = crate::git::finish_capped(cmd, end, &std::sync::atomic::AtomicBool::new(false), 1000)
        else {
            return 11;
        };
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let Some(Ok(bits)) = text.trim().strip_prefix("SigBlk:").map(|h| u64::from_str_radix(h.trim(), 16)) else {
            return 12;
        };
        let blocked = |sig: libc::c_int| (bits >> (sig - 1)) & 1 == 1;
        match (blocked(libc::SIGALRM), blocked(libc::SIGUSR2)) {
            (false, true) => 0,
            (true, _) => 1,
            (false, false) => 2,
        }
    });
    assert_eq!(next_state(&job), Some(Job::Exited(0)), "1: SIGALRM blocked at exec, 2: the first mask is lost");
}

#[test]
fn a_process_that_keeps_the_pipe_of_git_open_holds_no_thread_of_frn_after_the_run() {
    // a process that left the group of git can keep the pipe open after git ends. frn reads the pipe
    // in the thread of the run, so no reader stays after the run. The forked job has one thread, so a count of its
    // threads shows it.
    let job = fork_job(|| {
        let mut cmd = crate::spawn::Command::new("sh");
        cmd.args(["-c", "setsid sleep 2 &"]);
        let start = Instant::now();
        let end = by(Duration::from_millis(300));
        let out = crate::git::finish_capped(cmd, end, &std::sync::atomic::AtomicBool::new(false), 1000);
        let threads = fs::read_dir("/proc/self/task").map(|d| d.count()).unwrap_or(0);
        match (out, threads, start.elapsed() < Duration::from_secs(1)) {
            (_, n, _) if n != 1 => 2,
            (Ok(None), _, true) => 0,
            _ => 1,
        }
    });
    assert_eq!(next_state(&job), Some(Job::Exited(0)), "1: output or a slow end, 2: another thread stayed");
}

#[test]
fn a_git_call_with_more_output_than_the_cap_stops_and_gives_nothing() {
    // `-uall` can list very many files, so frn takes at most a cap of bytes (OUTPUT_CAP), and more is a
    // failure that says why, not an empty result.
    use std::sync::atomic::AtomicBool;
    let run = |bytes: u64| {
        let mut cmd = crate::spawn::Command::new("head");
        cmd.args(["-c", &bytes.to_string(), "/dev/zero"]);
        crate::git::finish_capped(cmd, by(Duration::from_secs(20)), &AtomicBool::new(false), 1000)
    };
    assert_eq!(run(1000).map(|o| o.map(|o| o.stdout.len())), Ok(Some(1000)));
    assert_eq!(run(1001).map(|o| o.is_some()), Err("git gave more output than frn takes (1000 bytes)".to_string()));
}

#[test]
fn a_repo_filter_that_frn_did_not_turn_off_still_cannot_start_a_program() {
    // The sandbox stops the program, not the list of filters that frn turns off; git itself says
    // that the kernel refused the start, so the check does not depend on a file that the program could not make.
    let Some(sandbox) = crate::sandbox::required(crate::sandbox::GIT) else { return };
    let root = fixture("gitfilter");
    fs::remove_dir_all(root.join(".git")).unwrap();
    let git = |args: &[&str]| {
        crate::spawn::Command::new("git").args(args).current_dir(&root).output().is_ok_and(|o| o.status.success())
    };
    assert!(git(&["init", "-q"]));
    fs::write(root.join("a.txt"), "one\n").unwrap();
    assert!(git(&["add", "a.txt"]));
    assert!(git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "one"]));
    fs::create_dir_all(root.join(".git/info")).unwrap();
    fs::write(root.join(".git/info/attributes"), "a.txt filter=evil\n").unwrap();
    let marker = root.join("ran");
    assert!(git(&["config", "filter.evil.clean", &format!("sh -c 'cat; touch {}'", marker.display())]));
    // The same bytes again: the stat changes, so git compares the content through the clean filter.
    let touch = || fs::write(root.join("a.txt"), "one\n").unwrap();
    touch();
    assert!(git(&["status", "--porcelain"]));
    assert!(marker.exists(), "control: with no sandbox, git starts the filter program");
    fs::remove_file(&marker).unwrap();
    touch();
    let mut status = crate::git::command(&sandbox, &root, by(Duration::from_secs(10)));
    let out =
        status.args(["--no-optional-locks", "status", "--porcelain"]).stderr(crate::spawn::Stdio::piped()).output();
    let out = out.unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    let refused = format!("cannot exec 'sh -c 'cat; touch {}'': Permission denied", marker.display());
    assert!(out.status.success() && err.contains(&refused), "{out:?}");
    assert!(!marker.exists(), "in the sandbox, the filter program does not start");
}

#[test]
fn ctrl_v_with_no_text_on_the_clipboard_pastes_nothing_and_says_so() {
    use crate::clip::{Clip, TEST};
    let set = |clip: Clip| TEST.with(|t| *t.borrow_mut() = clip);
    let root = fixture("cliptext");
    let mut app = App::new(root.clone());
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Enter);
    app.clip = "old".into();
    set(Clip::NoText);
    ctrl(&mut app, 'v');
    assert_eq!(lines(&app)[0], "fn main() {}", "B55: an image on the clipboard pastes nothing");
    assert_eq!(app.msg.as_ref().map(|m| m.0.as_str()), Some("the clipboard holds no text"));
    bar_type(&mut app, "x");
    ctrl(&mut app, 'v');
    assert_eq!((bar_text(&app), app.msg.is_some()), ("x", true), "the path bar too");
    press(&mut app, KeyCode::Esc);
    set(Clip::Unreadable);
    ctrl(&mut app, 'v');
    assert_eq!(lines(&app)[0], "oldfn main() {}", "B48: frn's own copy");
    assert_eq!(app.msg.as_ref().map(|m| m.0.as_str()), Some("cannot read the system clipboard: pasted frn's own copy"));
    set(Clip::Text("new".into()));
    ctrl(&mut app, 'v');
    assert_eq!((lines(&app)[0], app.msg.is_none()), ("oldnewfn main() {}", true));
    // No text on the clipboard keeps the selection, and makes no undo step.
    ctrl(&mut app, 'a');
    set(Clip::NoText);
    ctrl(&mut app, 'v');
    assert_eq!(lines(&app)[0], "oldnewfn main() {}", "R1: the selected text stays");
    // a read that failed pastes nothing and shows its message.
    set(Clip::Failed("Failed to spawn cat".into()));
    ctrl(&mut app, 'v');
    assert_eq!(lines(&app)[0], "oldnewfn main() {}", "R3: the selected text stays");
    let msg = app.msg.as_ref().map(|m| (m.0.as_str(), m.1));
    assert_eq!(msg, Some(("cannot read the clipboard: Failed to spawn cat", Tone::Bad)), "R3");
    ctrl(&mut app, 'z');
    assert_eq!(lines(&app)[0], "oldfn main() {}", "R1: the paste with no text made no undo step");
    let _ = fs::remove_dir_all(&root);
}

/// A stopped git run stops descendant processes in its process group too.
#[test]
fn a_stopped_git_run_also_stops_the_children_of_git() {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;
    let root = fixture("gitkids");
    let marker = root.join("marker");
    let mut cmd = crate::spawn::Command::new("sh");
    cmd.args(["-c", &format!("(sleep 1; touch '{}') & wait", marker.display())]);
    assert!(git::finish(cmd, by(Duration::from_millis(300)), &AtomicBool::new(false)).is_none());
    std::thread::sleep(Duration::from_millis(2500));
    assert!(!marker.exists(), "R2: the child of the child kept on and made the marker");
    let _ = fs::remove_dir_all(&root);
}

/// A child of git that ends immediately and leaves a grandchild running stops with the process group.
#[test]
fn a_stopped_git_run_also_stops_a_child_whose_parent_ended() {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;
    let root = fixture("gitorphan");
    let marker = root.join("marker");
    let mut cmd = crate::spawn::Command::new("sh");
    cmd.args(["-c", &format!("(sleep 1; touch '{}') &", marker.display())]);
    assert!(git::finish(cmd, by(Duration::from_millis(300)), &AtomicBool::new(false)).is_none());
    std::thread::sleep(Duration::from_millis(2500));
    assert!(!marker.exists(), "the child of the child kept on and made the marker");
    let _ = fs::remove_dir_all(&root);
}

/// A `wl-paste` that cannot reach the compositor means that frn cannot read the clipboard, so
/// Ctrl-V pastes frn's own copy. A `wl-paste` that finds no text means that the clipboard holds no text.
#[cfg(feature = "desktop")]
#[test]
fn wl_paste_that_cannot_reach_the_compositor_means_frn_cannot_read_the_clipboard() {
    use crate::clip::{Clip, kind};
    let run = |code: i32, stderr: &str| {
        let status = crate::spawn::ExitStatus::from_raw(code << 8);
        Some(Ok(crate::spawn::Output { status, stdout: b"hi".to_vec(), stderr: stderr.as_bytes().to_vec() }))
    };
    let dead = "Failed to connect to a Wayland server: No such file or directory\n";
    assert!(matches!(kind(run(1, dead)), Clip::Unreadable), "R3: no compositor");
    assert!(matches!(kind(run(1, "Nothing is copied\n")), Clip::NoText));
    let image = "Clipboard content is not available as requested type \"text\"\n";
    assert!(matches!(kind(run(1, image)), Clip::NoText), "B55: an image is no text");
    assert!(matches!(kind(run(0, "")), Clip::Text(t) if t == "hi"));
    assert!(matches!(kind(None), Clip::Unreadable), "no Wayland, or no wl-paste");
    // another failure is not "no text". frn shows the first line, with no control characters.
    let failed = kind(run(2, "Failed to spawn cat: \x1b[31mno such file\nsecond line\n"));
    assert!(matches!(&failed, Clip::Failed(m) if m == "Failed to spawn cat: [31mno such file"), "R3");
    // libwayland can write a line on stderr before wl-paste's own message.
    // of wl-paste, and wl-paste writes notes after it.
    let notes =
        "Note: WAYLAND_DISPLAY is set to x\nPlease check whether /run/user/1000/x socket exists and is accessible.\n";
    assert!(matches!(kind(run(1, &format!("{dead}{notes}"))), Clip::Unreadable), "V1: notes after the message");
    let env = "error: XDG_RUNTIME_DIR is invalid or not set in the environment.\n";
    assert!(matches!(kind(run(1, &format!("{env}{dead}{notes}"))), Clip::Unreadable), "V1: a line before");
    assert!(matches!(kind(run(1, "")), Clip::Failed(m) if m == "wl-paste failed"), "R3: a failure with no message");
}

#[test]
fn an_empty_or_relative_xdg_data_home_is_not_used() {
    let home = || Some("/home/u".into());
    let trash = PathBuf::from("/home/u/.local/share/Trash");
    assert_eq!(crate::trash::trash_dir(Some("".into()), home()), Some(trash.clone()), "B12");
    assert_eq!(crate::trash::trash_dir(Some("rel".into()), home()), Some(trash.clone()), "B12");
    assert_eq!(crate::trash::trash_dir(None, home()), Some(trash));
    assert_eq!(crate::trash::trash_dir(Some("/x".into()), home()), Some(PathBuf::from("/x/Trash")));
}

#[test]
fn a_start_folder_whose_name_is_not_utf8_opens() {
    use std::os::unix::ffi::OsStrExt;
    let dir = fixture("startarg").join(std::ffi::OsStr::from_bytes(b"s\xff"));
    fs::create_dir_all(&dir).unwrap();
    assert!(crate::resolve(dir.as_os_str()).is_ok(), "B37");
    let _ = fs::remove_dir_all(dir.parent().unwrap());
}
