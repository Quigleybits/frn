use super::*;

// =================================================================================================
// Security invariants (boundary containment, external openers, sanitization, paste taint, caps) and UX regressions.
// =================================================================================================

#[test]
fn right_shift_right_rename_and_select_all() {
    let root = fixture("ux-rename-select");
    fs::create_dir_all(root.join("alpha")).unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));

    let mut repeat_right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
    repeat_right.kind = crate::event::KeyEventKind::Repeat;
    let shift_right = KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT);
    let mut repeat_shift_right = shift_right;
    repeat_shift_right.kind = crate::event::KeyEventKind::Repeat;

    // 1. File rename via Right: fresh 2nd Right (or Shift-Right) at end selects all; repeat does not; next Right collapses.
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Right);
    assert!(matches!(app.naming, Some((crate::app::Naming::Rename(..), _))), "Right on file opens inline rename");
    assert_eq!(app.naming.as_ref().unwrap().1.selection(), None);
    app.key(repeat_right);
    assert_eq!(app.naming.as_ref().unwrap().1.selection(), None, "repeat Right does not select all");
    press(&mut app, KeyCode::Right);
    assert_eq!(app.naming.as_ref().unwrap().1.selected_text(), Some("a.rs"), "fresh 2nd Right selects all");
    press(&mut app, KeyCode::Right);
    assert!(app.naming.as_ref().unwrap().1.selection().is_none() && app.naming.as_ref().unwrap().1.at_end());
    app.key(shift_right);
    assert_eq!(app.naming.as_ref().unwrap().1.selected_text(), Some("a.rs"), "fresh Shift-Right selects all");
    press(&mut app, KeyCode::Right);
    assert!(app.naming.as_ref().unwrap().1.selection().is_none() && app.naming.as_ref().unwrap().1.at_end());
    press(&mut app, KeyCode::Esc);
    assert!(app.naming.is_none());

    // 2. Folder rename via Shift-Right (plain Right still expands); fresh 2nd Shift-Right / Right selects all; repeat does not.
    pick(&mut app, "A");
    press(&mut app, KeyCode::Right);
    assert!(app.naming.is_none(), "plain Right on folder expands, does not rename");
    assert!(names(&app.tree).contains(&"inner.md"), "folder A expanded");
    pick(&mut app, "A");
    app.key(shift_right);
    assert!(matches!(app.naming, Some((crate::app::Naming::Rename(..), _))), "Shift-Right on folder opens rename");
    assert_eq!(app.naming.as_ref().unwrap().1.text(), "A");
    assert_eq!(app.naming.as_ref().unwrap().1.selection(), None);
    app.key(repeat_shift_right);
    assert_eq!(app.naming.as_ref().unwrap().1.selection(), None, "repeat Shift-Right does not select all");
    app.key(shift_right);
    assert_eq!(
        app.naming.as_ref().unwrap().1.selected_text(),
        Some("A"),
        "fresh 2nd Shift-Right (Shift still held) selects all"
    );
    press(&mut app, KeyCode::Right);
    assert!(app.naming.as_ref().unwrap().1.selection().is_none() && app.naming.as_ref().unwrap().1.at_end());
    press(&mut app, KeyCode::Right);
    assert_eq!(app.naming.as_ref().unwrap().1.selected_text(), Some("A"), "fresh Right selects all");
    press(&mut app, KeyCode::Esc);
    assert!(app.naming.is_none());

    // 3. Root path bar: Right/Shift-Right at end with no hint selects all; hint acceptance wins; Esc/Down/Ctrl-Left close.
    app.tree.select_root();
    press(&mut app, KeyCode::Right);
    assert!(app.bar.is_some() && app.bar.as_ref().unwrap().selection().is_none());
    app.key(repeat_right);
    assert!(app.bar.as_ref().unwrap().selection().is_none(), "repeat Right in root bar does not select all");
    press(&mut app, KeyCode::Right);
    let shown_root = bar_text(&app).to_string();
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some(shown_root.as_str()));
    press(&mut app, KeyCode::Right);
    assert!(app.bar.as_ref().unwrap().selection().is_none() && app.bar.as_ref().unwrap().at_end());
    app.key(shift_right);
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some(shown_root.as_str()));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert!(app.bar.is_none() && app.focus == Focus::Tree, "Ctrl-Left closes root bar");

    // Hint acceptance still wins over select-all when a dim hint is present.
    bar_type(&mut app, "al");
    assert_eq!(app.bar.as_ref().unwrap().hint, "pha");
    press(&mut app, KeyCode::Right);
    assert_eq!(bar_text(&app), "alpha/");
    assert!(app.bar.as_ref().unwrap().selection().is_none() && app.bar.as_ref().unwrap().hint.is_empty());
    press(&mut app, KeyCode::Right);
    assert_eq!(app.bar.as_ref().unwrap().selected_text(), Some("alpha/"));
    press(&mut app, KeyCode::Down);
    assert!(app.bar.is_none() && !app.tree.root_selected && app.tree.sel == 0, "Down drops to top of tree");

    // 4. Verify Kitty/xterm encodings for Right/Shift-Right press, repeat, release, BackTab, and unmapped PUA drop.
    let mut parser = crate::input::VtParser::new(1024);
    let now = Instant::now();
    for (seq, want_code, want_mod, want_kind) in [
        (&b"\x1b[1;1:2C"[..], KeyCode::Right, KeyModifiers::NONE, crate::event::KeyEventKind::Repeat),
        (&b"\x1b[1;1:3C"[..], KeyCode::Right, KeyModifiers::NONE, crate::event::KeyEventKind::Release),
        (&b"\x1b[1;2C"[..], KeyCode::Right, KeyModifiers::SHIFT, crate::event::KeyEventKind::Press),
        (&b"\x1b[1;2:2C"[..], KeyCode::Right, KeyModifiers::SHIFT, crate::event::KeyEventKind::Repeat),
        (&b"\x1b[57418;2u"[..], KeyCode::Right, KeyModifiers::SHIFT, crate::event::KeyEventKind::Press),
        (&b"\x1b[57418;2:2u"[..], KeyCode::Right, KeyModifiers::SHIFT, crate::event::KeyEventKind::Repeat),
        (&b"\x1b[9;2u"[..], KeyCode::BackTab, KeyModifiers::SHIFT, crate::event::KeyEventKind::Press),
    ] {
        parser.feed(seq, now);
        let ev = parser.next_event();
        assert!(
            matches!(
                ev,
                Some(crate::input::InputEvent::Key(k))
                    if k.code == want_code && k.modifiers == want_mod && k.kind == want_kind
            ),
            "unexpected decoded key for {seq:?}: {ev:?}"
        );
    }
    // Unmapped Kitty PUA modifier key (e.g. Left Shift 57441) must be dropped, never emitted as a Char.
    parser.feed(b"\x1b[57441u", now);
    assert!(parser.next_event().is_none(), "unmapped Kitty PUA codepoint must be dropped");
    // Release events are ignored by App::key everywhere.
    let mut rel_right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
    rel_right.kind = crate::event::KeyEventKind::Release;
    pick(&mut app, "a.rs");
    app.key(rel_right);
    assert!(app.naming.is_none(), "Release key must not open rename");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn tell_to_sanitizes_osc_csi_c1_preserving_newlines() {
    use std::sync::{Arc, Mutex};
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let out = Arc::new(Mutex::new(Vec::<u8>::new()));
    let payload = "line1 \x1b]52;c;Zm9v\x07\x1b[31mred\nline2 \u{009b}2Jend".to_string();
    crate::tell_to(SharedBuf(Arc::clone(&out)), payload, Duration::from_secs(2), || false);
    let rendered = String::from_utf8(out.lock().unwrap().clone()).unwrap();
    assert!(!rendered.contains('\x1b'), "ESC leaked to stderr: {rendered:?}");
    assert!(!rendered.contains('\x07'), "BEL leaked to stderr: {rendered:?}");
    assert!(!rendered.contains('\u{009b}'), "C1 CSI leaked to stderr: {rendered:?}");
    let lines: Vec<&str> = rendered.trim_end_matches('\n').split('\n').collect();
    assert_eq!(lines.len(), 2, "intentional newline between lines must be preserved: {rendered:?}");
    assert!(lines[0].contains("line1 ") && lines[0].contains("red"), "{rendered:?}");
    assert!(lines[1].contains("line2 ") && lines[1].contains("end"), "{rendered:?}");
}

#[cfg(feature = "desktop")]
#[test]
fn external_openers_hardening_and_reaper() {
    use std::os::unix::net::UnixListener;
    let opened_count = |p: &Path| {
        crate::app::EXTERNAL_OPENED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(path, _, _)| path == p)
            .count()
    };
    let last_opened = |p: &Path| {
        crate::app::EXTERNAL_OPENED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .rev()
            .find(|(path, _, _)| path == p)
            .map(|(_, prog, args)| (*prog, *args))
    };

    let root = fs::canonicalize(fixture("s02")).unwrap();
    let outside = fs::canonicalize(fixture("s02-out")).unwrap();
    let outside_file = outside.join("secret.txt");
    fs::write(&outside_file, "top secret\n").unwrap();
    fs::write(root.join("evil.desktop"), "[Desktop Entry]\nType=Application\nExec=sh\n").unwrap();
    fs::write(root.join("UPPER.DESKTOP"), "[Desktop Entry]\n").unwrap();
    fs::write(root.join("evil.directory"), "[Desktop Entry]\n").unwrap();
    fs::write(root.join(".desktop"), "[Desktop Entry]\n").unwrap();
    fs::write(root.join(".directory"), "[Desktop Entry]\n").unwrap();
    fs::write(root.join(".DIRECTORY"), "[Desktop Entry]\n").unwrap();
    assert!(cmd_status(std::process::Command::new("mkfifo").arg(root.join("pipe.fifo"))).unwrap().success());
    let sock_path = root.join("s");
    let _sock = UnixListener::bind(&sock_path).unwrap();
    std::os::unix::fs::symlink(&outside_file, root.join("escape.txt")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("linked-dir")).unwrap();
    std::os::unix::fs::symlink(root.join("a.rs"), root.join("local-link.rs")).unwrap();
    std::os::unix::fs::symlink(root.join("evil.desktop"), root.join("link-desktop.txt")).unwrap();
    std::os::unix::fs::symlink(root.join(".directory"), root.join("link-dotdir.txt")).unwrap();
    std::os::unix::fs::symlink(root.join("pipe.fifo"), root.join("link-fifo.txt")).unwrap();
    fs::write(root.join("song.mp3"), b"\xFF\xFB\x90\x64\0\0\0\0").unwrap();
    fs::write(root.join("clip.mp4"), b"\0\0\0\x18ftypisom\0\0\0\0").unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    let alt_o = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT);

    // Refuse.desktop,.DESKTOP,.directory, literal dotfiles (.desktop/.directory/.DIRECTORY), FIFO, socket, and symlinks to them.
    for bad in [
        "evil.desktop",
        "UPPER.DESKTOP",
        "evil.directory",
        ".desktop",
        ".directory",
        ".DIRECTORY",
        "pipe.fifo",
        "s",
        "link-desktop.txt",
        "link-dotdir.txt",
        "link-fifo.txt",
    ] {
        pick(&mut app, bad);
        let target = root.join(bad);
        let before = opened_count(&target);
        app.key(alt_o);
        assert!(until(&mut app, |a| !a.busy()));
        assert_eq!(opened_count(&target), before, "Alt-O must refuse {bad}");
        assert!(matches!(app.msg, Some((_, Tone::Bad))), "Alt-O should report refusal for {bad}: {:?}", app.msg);
    }

    // Refuse leaf out-of-tree symlink and name resolved target in error message.
    pick(&mut app, "escape.txt");
    let esc_before = opened_count(&outside_file);
    app.key(alt_o);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(opened_count(&outside_file), esc_before, "Alt-O must refuse out-of-tree leaf symlink");
    assert!(
        msg(&app).contains("symlink points outside folder") && msg(&app).contains("secret.txt"),
        "error should name resolved target: {}",
        msg(&app)
    );

    // Refuse file inside parent-directory symlink pointing outside root.
    pick(&mut app, "linked-dir");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && names(&a.tree).contains(&"secret.txt")));
    pick(&mut app, "secret.txt");
    let parent_before = opened_count(&outside_file);
    app.key(alt_o);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(opened_count(&outside_file), parent_before, "Alt-O must refuse file under out-of-tree parent symlink");
    assert!(
        msg(&app).contains("symlink points outside folder") && msg(&app).contains("secret.txt"),
        "parent symlink refusal should name resolved target: {}",
        msg(&app)
    );

    // Allow in-tree symlink to regular file, launching the verified canonical target `a.rs`.
    pick(&mut app, "local-link.rs");
    let canon_a = root.join("a.rs");
    let ok_before = opened_count(&canon_a);
    app.key(alt_o);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(opened_count(&canon_a), ok_before + 1, "in-tree symlink launches verified canonical target");

    // Enter on audio passes hardened mpv flags; Enter on video uses xdg-open, as an image does.
    pick(&mut app, "song.mp3");
    assert!(until(&mut app, |a| !a.busy()));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(
        last_opened(&root.join("song.mp3")),
        Some((
            "omarchy-launch-tui",
            &["mpv", "--no-video", "--no-config", "--sub-auto=no", "--audio-file-auto=no", "--"][..]
        ))
    );
    pick(&mut app, "clip.mp4");
    assert!(until(&mut app, |a| !a.busy()));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(last_opened(&root.join("clip.mp4")), Some(("xdg-open", &[][..])));

    // external_command sets CWD to `/` and strips LD_PRELOAD / LD_LIBRARY_PATH / LD_AUDIT.
    use std::os::unix::fs::MetadataExt as _;
    let root_pin = match app::pin_dir(&root, None, false, None) {
        app::ResolveDir::Ok(pin) => pin,
        _ => panic!("pin_dir failed for test root"),
    };
    let verified_a = app::check_external_target(&root.join("a.rs"), Some(&root_pin)).unwrap();
    assert!(
        app::check_external_target(&root.join("a.rs"), None)
            .is_err_and(|e| e.to_string().contains("cannot verify folder boundary")),
        "unresolved canonical boundary must fail closed"
    );
    let cmd = app::external_command(&verified_a, ("xdg-open", &[])).unwrap();
    assert_eq!(cmd.get_current_dir(), Some(Path::new("/")));
    let envs: Vec<_> = cmd.get_envs().collect();
    assert!(
        !envs.iter().any(|(k, _)| k.as_encoded_bytes().starts_with(b"LD_")),
        "external_command must clear env and omit all LD_* variables: {envs:?}"
    );
    // The opener gets the same PATH as the clipboard helpers: always set, with only absolute folders.
    let path_of = |cmd: &crate::spawn::Command| {
        cmd.get_envs().find(|(k, _)| *k == "PATH").and_then(|(_, v)| v).map(std::ffi::OsStr::to_os_string)
    };
    let path = path_of(&cmd).expect("external_command sets PATH");
    assert!(std::env::split_paths(&path).all(|dir| dir.is_absolute()), "{path:?}");
    assert_eq!(Some(path), path_of(&crate::clip::clip_cmd("wl-copy")));
    // Also verify a live spawned external_command sees zero LD_* variables in its actual environment.
    let env_out = app::external_command(&verified_a, ("/bin/sh", &["-c", "env", "--"]))
        .unwrap()
        .stdout(crate::spawn::Stdio::piped())
        .output()
        .unwrap();
    assert!(env_out.status.success());
    let env_text = String::from_utf8_lossy(&env_out.stdout);
    assert!(
        !env_text.lines().any(|l| l.starts_with("LD_")),
        "spawned external_command must not inherit any LD_* variable: {env_text}"
    );

    // Retained external opener boundary pinning:
    // Positive consumer opens `$1` ONCE into fd 3 and reports BOTH `(dev, ino)` (`stat -L /dev/fd/3`) and bytes
    // (`cat <&3`) over captured stdout (no shell path interpolation). Negative tests verify swapped file AND parent
    // symlink pointing BACK to the original dir (same `(dev, ino)` still reachable!) both fail `spawn()` with ESTALE.
    let swap_dir = root.join("swapdir");
    fs::create_dir(&swap_dir).unwrap();
    let swap_file = swap_dir.join("target.txt");
    fs::write(&swap_file, "v1-payload\n").unwrap();
    let consumer_args: &[&str] = &["-c", "exec 3<\"$1\" && stat -L -c '%d:%i' /dev/fd/3 && cat <&3", "--"];

    let verified = app::check_external_target(&swap_file, Some(&root_pin)).unwrap();
    let mut ok_cmd = app::external_command(&verified, ("/bin/sh", consumer_args)).unwrap();
    let ok_out = ok_cmd.stdout(crate::spawn::Stdio::piped()).output().unwrap();
    assert!(ok_out.status.success(), "unchanged verified target must spawn consumer cleanly");
    assert_eq!(
        String::from_utf8_lossy(&ok_out.stdout),
        format!("{}:{}\nv1-payload\n", verified.dev, verified.ino),
        "single-fd consumer must read exact validated (dev, ino) and content"
    );

    // Replace the file inode after validation -> pre_exec must reject with ESTALE before consumer runs.
    let swap_tmp = swap_dir.join("target.new");
    fs::write(&swap_tmp, "v2-swapped\n").unwrap();
    fs::rename(&swap_tmp, &swap_file).unwrap();
    let swapped_err = app::external_command(&verified, ("/bin/sh", consumer_args)).unwrap().spawn().unwrap_err();
    assert_eq!(
        swapped_err.raw_os_error(),
        Some(libc::ESTALE),
        "swapped file must fail pre_exec with ESTALE: {swapped_err}"
    );

    // Validate again, then move `swapdir` aside and symlink `swapdir -> swapdir-old` so `swapdir/target.txt` STILL
    // reaches the exact same `(dev, ino)` inode: isolates `openat2(RESOLVE_NO_SYMLINKS)` blocking parent symlinks!
    let verified2 = app::check_external_target(&swap_file, Some(&root_pin)).unwrap();
    let swap_dir_old = root.join("swapdir-old");
    fs::rename(&swap_dir, &swap_dir_old).unwrap();
    std::os::unix::fs::symlink(&swap_dir_old, &swap_dir).unwrap();
    let via_sym = fs::metadata(&swap_file).unwrap();
    assert_eq!(
        (via_sym.dev(), via_sym.ino()),
        (verified2.dev, verified2.ino),
        "precondition: identical (dev, ino) remains reachable through the parent symlink"
    );
    let parent_err = app::external_command(&verified2, ("/bin/sh", consumer_args)).unwrap().spawn().unwrap_err();
    assert_eq!(
        parent_err.raw_os_error(),
        Some(libc::ESTALE),
        "parent symlink reaching identical (dev, ino) must fail pre_exec with ESTALE: {parent_err}"
    );
    fs::remove_file(&swap_dir).unwrap();
    fs::rename(&swap_dir_old, &swap_dir).unwrap();

    // Retained document external launch preserves original root boundary:
    // Alt-O on a retained ordinary open file after changing root to an unrelated directory succeeds against its
    // retained canonical boundary, AND refuses if that retained directory pathname is later replaced by a symlink
    // pointing to an outside directory containing a same-named file (never re-canonicalizes `d.boundary_root`!).
    let ret_dir = fs::canonicalize(fixture("ext-retained")).unwrap();
    let ret_file = ret_dir.join("a.rs");
    let canon_ret = fs::canonicalize(&ret_file).unwrap();
    let unrelated_open = fs::canonicalize(fixture("ext-unrelated")).unwrap();
    let attacker_dir = fs::canonicalize(fixture("ext-attacker")).unwrap();
    let attacker_file = attacker_dir.join("a.rs");
    fs::write(&attacker_file, "attacker\n").unwrap();
    let mut app_ret = App::new(ret_dir.clone());
    open_file(&mut app_ret, "a.rs");
    bar_type(&mut app_ret, &unrelated_open.to_string_lossy());
    press(&mut app_ret, KeyCode::Enter);
    assert!(until(&mut app_ret, |a| a.tree.root == unrelated_open && !a.busy()));
    app_ret.focus = Focus::Edit;
    let ret_before = opened_count(&canon_ret);
    app_ret.key(alt_o);
    assert!(until(&mut app_ret, |a| !a.busy()));
    assert_eq!(
        opened_count(&canon_ret),
        ret_before + 1,
        "Alt-O on retained ordinary open file after root change must succeed: {}",
        msg(&app_ret)
    );
    // Replace the retained root directory pathname itself with a symlink to `attacker_dir`:
    let ret_dir_aside = ret_dir.with_file_name("ext-retained-aside");
    fs::rename(&ret_dir, &ret_dir_aside).unwrap();
    std::os::unix::fs::symlink(&attacker_dir, &ret_dir).unwrap();
    let atk_before = opened_count(&attacker_file);
    app_ret.key(alt_o);
    assert!(until(&mut app_ret, |a| !a.busy()));
    assert_eq!(
        opened_count(&attacker_file),
        atk_before,
        "Alt-O MUST reject retained doc when retained boundary dir is replaced with a symlink outside: {}",
        msg(&app_ret)
    );
    assert!(matches!(app_ret.msg, Some((_, Tone::Bad))));
    let _ = (
        app_ret.git.quit(),
        fs::remove_file(&ret_dir),
        fs::remove_dir_all(&ret_dir_aside),
        fs::remove_dir_all(&unrelated_open),
        fs::remove_dir_all(&attacker_dir),
    );

    // non-UTF-8 basenames ending in `.desktop` or `.directory` (original and resolved target).
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let bad_desktop = root.join(OsStr::from_bytes(b"\xffbad.desktop"));
    let bad_directory = root.join(OsStr::from_bytes(b"\xfe.DiReCtOrY"));
    let link_to_bad = root.join("benign-name.txt");
    fs::write(&bad_desktop, "[Desktop Entry]\n").unwrap();
    fs::write(&bad_directory, "[Desktop Entry]\n").unwrap();
    std::os::unix::fs::symlink(&bad_desktop, &link_to_bad).unwrap();
    for p in [&bad_desktop, &bad_directory, &link_to_bad] {
        let err = app::check_external_target(p, Some(&root_pin))
            .err()
            .expect("non-UTF-8 desktop/directory entry must be refused");
        assert!(err.to_string().contains("desktop entry"), "expected desktop entry refusal for {p:?}: {err}");
    }

    // ExternalReaper atomic slot reservation, Drop release on failed spawn, and background reaping.
    let reaper = app::ExternalReaper::start().expect("reaper thread started");
    let slot = reaper.reserve(1).expect("first slot reserved");
    assert!(reaper.reserve(1).is_none(), "concurrent reservation must fail while slot is held");
    drop(slot);
    let slot = reaper.reserve(1).expect("dropped reservation must be released");
    let quick = crate::spawn::Command::new("/bin/true").spawn().unwrap();
    slot.commit(quick);
    let deadline = Instant::now() + Duration::from_secs(3);
    while reaper.live_count() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(reaper.live_count(), 0, "short-lived child reaped");
    let slot = reaper.reserve(1).expect("slot free after reap");
    let polls_before = reaper.poll_count();
    let sleeper = crate::spawn::Command::new("/bin/sleep").arg("0.25").spawn().unwrap();
    slot.commit(sleeper);
    assert!(reaper.reserve(1).is_none(), "cap enforced while child runs");
    let deadline = Instant::now() + Duration::from_secs(3);
    while reaper.live_count() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(reaper.live_count(), 0, "exited child reaped");
    let polls_delta = reaper.poll_count().saturating_sub(polls_before);
    assert!(polls_delta <= 3, "S8 pidfd reaper must not poll on a timer while child lives: polls={polls_delta}");

    // only drop on Ok(Some(_)) or ECHILD; retain on Ok(None) and transient/other errors.
    let exited = crate::spawn::ExitStatus::from_raw(0);
    assert!(!app::ExternalReaper::keep_wait_result(&Ok(Some(exited))), "reaped child drops");
    assert!(
        !app::ExternalReaper::keep_wait_result(&Err(std::io::Error::from_raw_os_error(libc::ECHILD))),
        "ECHILD drops"
    );
    assert!(app::ExternalReaper::keep_wait_result(&Ok(None)), "running child stays");
    assert!(
        app::ExternalReaper::keep_wait_result(&Err(std::io::Error::from_raw_os_error(libc::EINTR))),
        "transient EINTR must retain child"
    );
    assert!(
        app::ExternalReaper::keep_wait_result(&Err(std::io::Error::from_raw_os_error(libc::EACCES))),
        "unexpected wait error must retain child and fail closed on slot cap"
    );

    let _ = (app.git.quit(), fs::remove_dir_all(&root), fs::remove_dir_all(&outside));
}

#[cfg(feature = "git")]
#[test]
fn git_sibling_worktree_escape_and_no_prompt() {
    use std::ffi::OsStr;
    let pkg = fs::canonicalize(fixture("git-worktree-esc")).unwrap();
    // Always verify GIT_TERMINAL_PROMPT=0 is wired on git::command even if git sandbox is unavailable.
    if let Some(sb) = crate::sandbox::required(crate::sandbox::GIT) {
        let cmd = crate::git::command(&sb, &pkg, by(Duration::from_secs(5)));
        let has_no_prompt = cmd.get_envs().any(|(k, v)| k == "GIT_TERMINAL_PROMPT" && v == Some(OsStr::new("0")));
        assert!(has_no_prompt, "git::command must set GIT_TERMINAL_PROMPT=0");
    }
    if !git_sandbox_here(&pkg) {
        return;
    }
    // Build sibling gitfile attack: `pkg/meta` is the git dir with `core.worktree = pkg`,
    // and `pkg/app/.git` points to `../meta` (sitting beside `pkg/app`, NOT inside it).
    let meta = pkg.join("meta");
    let app_dir = pkg.join("app");
    let sub_dir = app_dir.join("sub");
    fs::create_dir_all(&meta).unwrap();
    fs::create_dir_all(&sub_dir).unwrap();
    fs::write(pkg.join("outside.txt"), "secret\n").unwrap();
    fs::write(sub_dir.join("inside.txt"), "ok\n").unwrap();
    assert!(git_ok(&meta, &["init", "--bare", "-q"]));
    assert!(git_ok(&meta, &["config", "core.bare", "false"]));
    assert!(git_ok(&meta, &["config", "core.worktree", &pkg.to_string_lossy()]));
    fs::write(app_dir.join(".git"), "gitdir: ../meta\n").unwrap();

    // Both `pkg/app` and `pkg/app/sub` must refuse the sibling-gitfile worktree escape and return no marks.
    for dir in [&app_dir, &sub_dir] {
        let repo = frn_marks(dir);
        assert!(
            repo.marks.is_empty(),
            "sibling gitfile worktree escape leaked marks for {}: {:?}",
            dir.display(),
            repo.marks
        );
        assert!(repo.source.is_none(), "sibling gitfile must not publish a bound git source for {}", dir.display());
    }

    // Legitimate repo at `legit/.git` opened at `legit/child` still works normally.
    let legit = fs::canonicalize(fixture("git-worktree-legit")).unwrap();
    let child = legit.join("child");
    fs::create_dir_all(&child).unwrap();
    fs::write(child.join("new.txt"), "hello\n").unwrap();
    assert!(git_ok(&legit, &["init", "-q"]));
    let ok_repo = frn_marks(&child);
    assert_eq!(ok_repo.mark(&child.join("new.txt"), false), Some(Mark::New), "legitimate parent repo still works");

    let _ = (fs::remove_dir_all(&pkg), fs::remove_dir_all(&legit));
}

#[test]
fn width_overflow_cluster_cap_and_invisible_chars() {
    // 1. cell_width saturates at u16::MAX instead of wrapping on >65535 halfwidth kana marks.
    let wide = format!("a{}", "\u{ff9e}".repeat(65536));
    assert_eq!(crate::text::cell_width(&wide), u16::MAX, "cell_width must saturate, never wrap");

    // 2. Buffer::put_str caps cluster bytes (<=64) and scalars (<=16) while keeping complex ZWJ emoji intact.
    let mut buf = crate::term::Buffer::empty(crate::term::Rect::new(0, 0, 40, 2));
    let bomb = format!("a{}", "\u{0301}".repeat(2000));
    buf.put_str(0, 0, 40, &bomb, crate::term::Style::default());
    let sym = buf[(0, 0)].symbol();
    assert!(sym.len() <= 64, "cluster bytes exceeded cap: {}", sym.len());
    assert!(sym.chars().count() <= 16, "cluster scalars exceeded cap: {}", sym.chars().count());
    let zwj_emoji = "👩🏽‍❤️‍💋‍👨🏾";
    buf.put_str(0, 1, 40, zwj_emoji, crate::term::Style::default());
    assert_eq!(buf[(0, 1)].symbol(), zwj_emoji, "multi-scalar ZWJ emoji must remain intact");

    // Renderer, editor layout (text::columns), and pathbar width all agree on oversized cluster.
    let kana_cluster = format!("a{}", "\u{ff9e}".repeat(25));
    let mut rbuf = crate::term::Buffer::empty(crate::term::Rect::new(0, 0, 60, 1));
    let rendered_w = usize::from(rbuf.put_str(0, 0, 60, &kana_cluster, crate::term::Style::default()));
    let layout_w = *crate::text::columns(&kana_cluster).last().unwrap();
    let bar_w = crate::pathbar::Bar::new(kana_cluster.clone()).display_width_capped(60);
    assert_eq!(rendered_w, 31, "capped to 16 scalars: 1 + 15*(1+1) = 31 cells, not 51");
    assert_eq!(layout_w, rendered_w, "editor columns must match rendered width");
    assert_eq!(bar_w, rendered_w, "pathbar width must match rendered width");

    // 3. All 11 invisible/zero-width spoofing codepoints are caught by bad_char/clean while ZWJ U+200D stays allowed.
    let invisible = [
        '\u{00ad}', '\u{200b}', '\u{200c}', '\u{2060}', '\u{2061}', '\u{2062}', '\u{2063}', '\u{2064}', '\u{3164}',
        '\u{feff}', '\u{ffa0}',
    ];
    for ch in invisible {
        assert!(crate::text::bad_char(ch), "U+{:04X} must be flagged by bad_char", ch as u32);
        let cleaned = crate::text::clean(&format!("a{ch}b"));
        assert_eq!(cleaned, "a\u{fffd}b", "U+{:04X} must be sanitized by clean()", ch as u32);
    }
    assert!(!crate::text::bad_char('\u{200d}'), "ZWJ U+200D must stay allowed for emoji sequences");

    // Verify Alt-O refuses a filename containing zero-width space U+200B, and inline rename Ctrl-C/Ctrl-X refuse it too.
    let root = fs::canonicalize(fixture("cluster-width-cap")).unwrap();
    let spoof = root.join("ok\u{200b}.txt");
    fs::write(&spoof, "x\n").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    pick(&mut app, "ok\u{200b}.txt");
    #[cfg(feature = "desktop")]
    {
        let before = crate::app::EXTERNAL_OPENED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(p, _, _)| p == &spoof)
            .count();
        app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT));
        assert!(until(&mut app, |a| !a.busy()));
        let after = crate::app::EXTERNAL_OPENED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(p, _, _)| p == &spoof)
            .count();
        assert_eq!(after, before, "Alt-O must refuse filename with zero-width space");
        assert!(matches!(app.msg, Some((_, Tone::Bad))));
    }

    // Inline rename select-all + Ctrl-C / Ctrl-X must refuse copying/cutting unsafe characters.
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.naming.as_ref().unwrap().1.selected_text(), Some("ok\u{200b}.txt"));
    ctrl(&mut app, 'c');
    assert!(app.clip.is_empty() && matches!(app.msg, Some((_, Tone::Bad))), "rename Ctrl-C must refuse unsafe name");
    ctrl(&mut app, 'x');
    assert!(app.clip.is_empty() && matches!(app.msg, Some((_, Tone::Bad))), "rename Ctrl-X must refuse unsafe name");
    assert_eq!(app.naming.as_ref().unwrap().1.text(), "ok\u{200b}.txt", "refused Ctrl-X must not cut selection");
    press(&mut app, KeyCode::Esc);

    // 40-column tree filter renders the 31-cell `kana_cluster` instead of collapsing it to "…".
    app.tree_width = 40;
    app.tree.set_filter(kana_cluster.clone());
    let term = draw_at(&mut app, 100, 12);
    let filter_row = screen_row(&term, 11);
    assert!(
        filter_row.contains("filter: a") && !filter_row.trim_start().starts_with('…'),
        "40-col tree filter must display 31-cell bounded cluster: {filter_row:?}"
    );

    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[cfg(feature = "watch")]
#[test]
fn watch_skips_procfs_magiclinks_and_admits_off_thread() {
    // 1. mountinfo pre-filter rejects NFS/FUSE/CIFS/proc/sysfs/autofs and accepts local filesystems.
    let sample_mountinfo = "\
10 1 0:30 / / rw - btrfs /dev/sda1 rw\n\
11 10 0:4 / /proc rw - proc proc rw\n\
12 10 0:50 / /mnt/nfs rw - nfs4 server:/export rw\n\
13 10 0:51 / /mnt/ssh rw - fuse.sshfs host:/dir rw\n\
14 10 0:52 / /home/u/data rw - ext4 /dev/sdb1 rw\n";
    assert!(crate::watch::mountinfo_local_in(Path::new("/home/u/data/sub"), sample_mountinfo));
    assert!(!crate::watch::mountinfo_local_in(Path::new("/mnt/nfs/sub"), sample_mountinfo));
    assert!(!crate::watch::mountinfo_local_in(Path::new("/mnt/ssh/sub"), sample_mountinfo));
    assert!(!crate::watch::mountinfo_local_in(Path::new("/proc/self"), sample_mountinfo));

    let Some(mut w) = crate::watch::Watcher::new() else { return };
    let root = fs::canonicalize(fixture("watch-procfs-admit")).unwrap();
    let proc_link = root.join("to-proc");
    let magic_link = root.join("to-magic");
    std::os::unix::fs::symlink("/proc", &proc_link).unwrap();
    std::os::unix::fs::symlink("/proc/self/fd", &magic_link).unwrap();

    // 2. Syncing local dir + symlink to /proc or /proc/self/fd degrades to polling (!fully_watched).
    assert!(w.sync([root.clone(), proc_link.clone()]));
    assert!(!w.fully_watched(), "symlink to /proc must not be watched");
    assert!(w.sync([root.clone(), magic_link.clone()]));
    assert!(!w.fully_watched(), "magiclink /proc/self/fd must not be watched");

    // Same-mount local symlink still watches cleanly.
    let local_link = root.join("to-local");
    std::os::unix::fs::symlink(root.join("A"), &local_link).unwrap();
    assert!(w.sync([root.clone(), local_link.clone()]));
    assert!(w.fully_watched(), "same-mount local symlink should still be watched");

    // 3. Stalled watch admission runs off-thread so sync_nowait never blocks the UI thread.
    let stalled = root.join("stalled");
    fs::create_dir(&stalled).unwrap();
    let gate = stalled.join(".frn-watch-admit");
    hold(&gate);
    let _unhold = Unhold(gate.clone());
    let t0 = Instant::now();
    assert!(w.sync_nowait([stalled.clone()]));
    assert!(t0.elapsed() < Duration::from_millis(100), "sync_nowait must not block UI thread");
    assert!(!w.fully_watched() && !w.watching(&stalled), "stalled dir falls back to polling");
    wait_at(&gate);
    release(&gate);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !w.has_ready_admits() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(w.has_ready_admits(), "background admission finished and marked ready");
    assert!(w.sync_nowait([stalled.clone()]));
    assert!(w.fully_watched() && w.watching(&stalled), "ready admission attaches watch");

    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "git")]
#[test]
fn stage_blocks_intermediate_symlink_and_short_status() {
    use std::ffi::OsStr;
    let ok = |stdout: Vec<u8>| -> Result<crate::spawn::Output, String> {
        Ok(crate::spawn::Output { status: crate::spawn::ExitStatus::from_raw(0), stdout, stderr: Vec::new() })
    };
    let root = fs::canonicalize(fixture("stage-symlink-blk")).unwrap();
    let outside = fs::canonicalize(fixture("stage-symlink-out")).unwrap();
    fs::write(outside.join("secret.txt"), "outside-secret\n").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("sub")).unwrap();

    // 1. Intermediate directory symlink `sub/secret.txt` must be refused by openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS).
    let run_sym = |args: &[&str], _: &[&OsStr], _: Option<fs::File>| match args.first().copied() {
        Some("rev-parse") => ok(Vec::new()),
        Some("ls-files") => ok(Vec::new()),
        Some("config") => ok(b"true\n".to_vec()),
        _ => ok(Vec::new()),
    };
    let err = crate::stage::snap(&run_sym, &root, OsStr::new("sub/secret.txt"), 0, true)
        .err()
        .expect("intermediate symlink must be refused by stage::snap");
    assert!(err.starts_with("cannot read the file:"), "unexpected error: {err}");

    // 2. Short porcelain-v2 status records (`1 ` / `1 M`) must not panic on r.get(3).
    let run_short = |args: &[&str], _: &[&OsStr], _: Option<fs::File>| match args.first().copied() {
        Some("rev-parse") => ok(Vec::new()),
        Some("ls-files") => ok(Vec::new()),
        Some("config") => ok(b"true\n".to_vec()),
        Some("status") => ok(b"1 \x001 M\0".to_vec()),
        _ => ok(Vec::new()),
    };
    let snap = crate::stage::snap(&run_short, &root, OsStr::new("a.rs"), 1, false)
        .expect("short status records must not panic");
    assert_eq!(snap.mixed, Ok(false));

    let _ = (fs::remove_dir_all(&root), fs::remove_dir_all(&outside));
}

#[test]
fn trash_relative_home_and_preview_virtual_fs_and_out_of_tree_symlink() {
    use std::ffi::OsString;
    // 1. trash_dir rejects relative or empty HOME and accepts absolute HOME.
    assert_eq!(crate::trash::trash_dir(None, Some(OsString::from("."))), None);
    assert_eq!(crate::trash::trash_dir(None, Some(OsString::from("rel/home"))), None);
    assert_eq!(crate::trash::trash_dir(None, Some(OsString::from(""))), None);
    assert_eq!(
        crate::trash::trash_dir(None, Some(OsString::from("/home/u"))),
        Some(PathBuf::from("/home/u/.local/share/Trash"))
    );

    // 2. preview::read and preview::load refuse procfs / sysfs virtual files.
    let proc_err = preview::read(Path::new("/proc/version"), preview::MAX_BYTES).unwrap_err();
    assert!(proc_err.contains("virtual filesystem"), "expected virtual fs refusal: {proc_err}");
    assert!(
        matches!(preview::load(Path::new("/proc/version"), 65536), Content::Note(ref n) if n.contains("virtual filesystem"))
    );
    // probe only genuine sysfs regular files (no cgroup2fs entries).
    let sysfs_candidates = ["/sys/kernel/uevent_seqnum", "/sys/kernel/profiling", "/sys/kernel/ostype"];
    let sysfs_file =
        sysfs_candidates.iter().map(Path::new).find(|p| p.is_file()).map(Path::to_path_buf).or_else(|| {
            fs::read_dir("/sys/kernel")
                .ok()
                .and_then(|rd| rd.flatten().map(|e| e.path()).find(|p| p.metadata().is_ok_and(|m| m.is_file())))
        });
    if Path::new("/sys/kernel").is_dir() {
        let sys_path = sysfs_file.expect("at least one readable sysfs regular file must exist under /sys");
        let sys_err = preview::read(&sys_path, preview::MAX_BYTES).unwrap_err();
        assert!(sys_err.contains("virtual filesystem"), "expected sysfs refusal for {}: {sys_err}", sys_path.display());
    }

    // `fstatfs` failure fails closed (Err), and unverifiable root boundary fails closed to a Note.
    assert!(preview::is_virtual_fs_fd(-1).is_err(), "fstatfs error must fail closed");

    // 3. preview::load_in refuses BOTH leaf out-of-tree symlink AND file inside parent-dir symlink.
    let root = fs::canonicalize(fixture("preview-vfs-out")).unwrap();
    let outside = fs::canonicalize(fixture("preview-vfs-ext")).unwrap();
    let secret = outside.join("secret.txt");
    fs::write(&secret, "SUPER_SECRET_CONTENT\n").unwrap();
    let out_link = root.join("out.txt");
    let linked_dir = root.join("linked-dir");
    let in_link = root.join("in.txt");
    std::os::unix::fs::symlink(&secret, &out_link).unwrap();
    std::os::unix::fs::symlink(&outside, &linked_dir).unwrap();
    std::os::unix::fs::symlink(root.join("a.rs"), &in_link).unwrap();

    for path in [&out_link, &linked_dir.join("secret.txt")] {
        match preview::load_in(path, Some(&root), 65536) {
            Content::Note(note) => {
                assert!(note.starts_with("symlink outside folder → ") && note.contains("secret.txt"), "{note}");
                assert!(!note.contains("SUPER_SECRET_CONTENT"));
            }
            other => panic!("expected Note for out-of-tree target {}, got {other:?}", path.display()),
        }
    }
    assert!(matches!(preview::load_in(&in_link, Some(&root), 65536), Content::Text { .. }));
    // transient `fstatfs` verification failure returns `None` stamp so next refresh retries.
    let root_pin = match app::pin_dir(&root, None, false, None) {
        app::ResolveDir::Ok(p) => p,
        _ => panic!("pin_dir failed for preview-boundary root"),
    };
    preview::fail_fstatfs_once();
    let failed = preview::load_in_meta(&in_link, Some(&root_pin), 65536, |_, _| false).expect("not skipped");
    assert!(
        failed.0.is_none() && matches!(failed.2, Content::Note(ref n) if n.contains("cannot check filesystem")),
        "transient fstatfs error must return None cache stamp so later refresh retries: {failed:?}"
    );
    // Simulate cached stamp from failed pass (`None`): `skip_if` sees `None != Some(meta)` so retry loads real text!
    let retried =
        preview::load_in_meta(&in_link, Some(&root_pin), 65536, |_m, _o| failed.0.is_some()).expect("retried");
    assert!(
        retried.0.is_some() && matches!(retried.2, Content::Text { .. }),
        "retry after transient fstatfs failure must load file content: {retried:?}"
    );
    let missing_root = root.join("does-not-exist-root");
    assert!(
        matches!(preview::load_in(&in_link, Some(&missing_root), 65536), Content::Note(ref n) if n.contains("cannot verify")),
        "unverifiable root boundary must fail closed to a preview Note"
    );

    // repointing a symlink from an in-tree file to an outside hardlink of the SAME inode
    // (identical stamp!) must invalidate the preview cache and replace cached text with the outside-tree note.
    let in_hl = root.join("in_hl.txt");
    let out_hl = outside.join("out_hl.txt");
    fs::write(&in_hl, "SAME_INODE_BODY\n").unwrap();
    fs::hard_link(&in_hl, &out_hl).unwrap();
    let hl_sym = root.join("hl_sym.txt");
    std::os::unix::fs::symlink(&in_hl, &hl_sym).unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    pick(&mut app, "hl_sym.txt");
    assert!(until(&mut app, |a| !a.busy()));
    assert!(
        matches!(app.view.as_ref().map(|v| &v.content), Some(Content::Text { lines, .. }) if lines.iter().any(|l| l.contains("SAME_INODE_BODY"))),
        "initial in-tree preview should load text: {:?}",
        app.view.as_ref().map(|v| &v.content)
    );
    let hl_tmp = root.join("hl_sym.tmp");
    std::os::unix::fs::symlink(&out_hl, &hl_tmp).unwrap();
    fs::rename(&hl_tmp, &hl_sym).unwrap();
    app.tick();
    assert!(until(&mut app, |a| !a.busy()));
    match app.view.as_ref().map(|v| &v.content) {
        Some(Content::Note(n)) => {
            assert!(n.starts_with("symlink outside folder → ") && n.contains("out_hl.txt"), "{n}");
            assert!(!n.contains("SAME_INODE_BODY"));
        }
        other => panic!("same-inode outside hardlink repoint must invalidate preview cache: {other:?}"),
    }

    // 4. saturating_add(1) handles u64::MAX without overflow.
    assert!(matches!(preview::load(&root.join("a.rs"), u64::MAX), Content::Text { .. }));

    let _ = (app.git.quit(), fs::remove_dir_all(&root), fs::remove_dir_all(&outside));
}

#[test]
fn clip_cmd_size_cap_xattr_and_temp_retry() {
    // 1. clip_cmd sets CWD to `/` and uses env_clear() + safe copy omitting ALL `LD_*` variables.
    #[cfg(feature = "desktop")]
    {
        use std::ffi::OsString;
        let mut cmd = crate::clip::clip_cmd("wl-copy");
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/")));
        assert!(!cmd.get_envs().any(|(k, _)| k.as_encoded_bytes().starts_with(b"LD_")));
        crate::clip::strip_ld_env_from(
            &mut cmd,
            [
                (OsString::from("LD_PRELOAD"), OsString::from("/tmp/evil.so")),
                (OsString::from("LD_LIBRARY_PATH"), OsString::from("/tmp/lib")),
                (OsString::from("LD_AUDIT"), OsString::from("/tmp/audit.so")),
                (OsString::from("LD_DEBUG"), OsString::from("all")),
                (OsString::from("LD_DEBUG_OUTPUT"), OsString::from("/tmp/dbg")),
                (OsString::from("HOME"), OsString::from("/home/u")),
            ],
        );
        let envs: Vec<_> = cmd.get_envs().collect();
        for var in ["LD_PRELOAD", "LD_LIBRARY_PATH", "LD_AUDIT", "LD_DEBUG", "LD_DEBUG_OUTPUT"] {
            assert!(!envs.iter().any(|(k, _)| *k == var), "strip_ld_env_from must omit {var}: {envs:?}");
        }
        let want = [("PATH", "/usr/bin:/bin"), ("HOME", "/home/u")].map(|(k, v)| (k.as_ref(), Some(v.as_ref())));
        assert_eq!(envs, want, "an unset PATH gives the default");

        // 2. The `wl-copy` byte cap matches `preview::MAX_BYTES`, and `CopyStatus` carries the limit message.
        assert!(!crate::clip::wl_copy_too_large(preview::MAX_BYTES as usize));
        assert!(crate::clip::wl_copy_too_large(preview::MAX_BYTES as usize + 1));
        assert_eq!(
            crate::clip::CopyStatus::TooLarge("wl-copy (limit 16 MB)"),
            crate::clip::CopyStatus::TooLarge("wl-copy (limit 16 MB)")
        );
    }

    // 3. xattr_names returns NUL-inclusive `&CStr` slices and fails closed when n >= buf.len().
    let mut full = [b'a', b'b', b'c', b'd', 0xFF];
    let names = app::xattr_names(&mut full, 4).expect("valid CStr vec");
    assert_eq!(names.len(), 1);
    assert_eq!(names[0].to_bytes_with_nul(), b"abcd\0", "provenance includes trailing NUL");
    assert_eq!(full[4], 0, "sentinel NUL written at buf[n]");
    assert_eq!(app::xattr_names(&mut full, 5), None, "n >= buf.len() must fail closed");

    // 4. The private folder of a save retries past an existing `.frn-{pid}-{nanos}~` without modifying it.
    let root = fs::canonicalize(fixture("clip-xattr-retry")).unwrap();
    let dir_fd = app::here(&root, true).unwrap();
    let (pid, nanos) = (4242u32, 999u32);
    let pre = root.join(format!(".frn-{pid}-{nanos}~"));
    fs::write(&pre, "existing-sentinel").unwrap();
    let stage = app::Stage::new(&dir_fd, pid, nanos).unwrap();
    assert_ne!(root.join(&stage.name), pre, "must retry past EEXIST");
    assert_eq!(fs::read_to_string(&pre).unwrap(), "existing-sentinel", "pre-existing file untouched");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "desktop")]
#[test]
fn desktop_helpers_get_only_absolute_path_folders() {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::OsStrExt;
    let mut cmd = crate::clip::clip_cmd("wl-copy");
    for (path, want) in [
        (&b"/usr/local/bin:/usr/bin"[..], &b"/usr/local/bin:/usr/bin"[..]),
        (b".:/usr/bin:./bin:bin:../x:~/bin", b"/usr/bin"),
        (b":/opt/a::/usr/bin:", b"/opt/a:/usr/bin"),
        (b"/opt/\xff:rel\xff:/bin", b"/opt/\xff:/bin"),
        (b"/b:/a:rel:/b:/a", b"/b:/a:/b:/a"),
        (b"", b"/usr/bin:/bin"),
        (b":::", b"/usr/bin:/bin"),
        (b".:bin:./x", b"/usr/bin:/bin"),
    ] {
        let vars = [("PATH", OsStr::from_bytes(path)), ("MANPATH", "rel:".as_ref()), ("LD_PRELOAD", "x".as_ref())];
        crate::clip::strip_ld_env_from(&mut cmd, vars.map(|(k, v)| (OsString::from(k), v.to_os_string())));
        let want = [("PATH".as_ref(), Some(OsStr::from_bytes(want))), ("MANPATH".as_ref(), Some("rel:".as_ref()))];
        assert_eq!(cmd.get_envs().collect::<Vec<_>>(), want, "{:?}", OsStr::from_bytes(path));
    }
    let mut check = |vars: &[(&str, &str)], want: &[(&str, &str)]| {
        crate::clip::strip_ld_env_from(&mut cmd, vars.iter().map(|&(k, v)| (k.into(), v.into())));
        let got: Vec<_> = cmd.get_envs().map(|(k, v)| (k.to_str().unwrap(), v.unwrap().to_str().unwrap())).collect();
        assert_eq!(got, want, "{vars:?}");
    };
    check(&[], &[("PATH", "/usr/bin:/bin")]);
    check(&[("PATH", "/a:rel"), ("PATH", "rel:/b")], &[("PATH", "/b")]);
    check(&[("PATH", "/a"), ("PATH", "rel")], &[("PATH", "/usr/bin:/bin")]);
    check(&[("path", "rel:/a")], &[("PATH", "/usr/bin:/bin"), ("path", "rel:/a")]);
}

/// A program that is in `PATH` but cannot run keeps its errno, wherever it is. Only a program that no folder has is a
/// miss.
#[cfg(feature = "desktop")]
#[test]
fn path_lookup_keeps_permission_denied_for_a_program_that_cannot_run() {
    use crate::spawn::{Command, Stdio};
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = private_dir("path-eacces");
    let names = ["plain", "folder", "empty", "looped", "closed", "gone", "dangling", "through", "good"];
    let dirs = names.map(|name| root.join(name));
    let [plain, folder, empty, looped, closed, gone, dangling, through, good] = &dirs;
    for dir in [plain, &folder.join("omarchy-launch-tui"), empty, looped, closed, dangling, through, good] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(plain.join("omarchy-launch-tui"), "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(plain.join("omarchy-launch-tui"), fs::Permissions::from_mode(0o644)).unwrap();
    symlink("omarchy-launch-tui", looped.join("omarchy-launch-tui")).unwrap();
    symlink(gone, dangling.join("omarchy-launch-tui")).unwrap();
    symlink(plain.join("omarchy-launch-tui/below"), through.join("omarchy-launch-tui")).unwrap();
    symlink("/bin/sh", good.join("omarchy-launch-tui")).unwrap();
    fs::set_permissions(closed, fs::Permissions::from_mode(0o000)).unwrap();
    // `Ok(false)` is a miss.
    let found = |dirs: &[&PathBuf]| {
        let mut cmd = Command::new("omarchy-launch-tui");
        crate::clip::strip_ld_env_from(&mut cmd, [("PATH".into(), std::env::join_paths(dirs).unwrap())]);
        let child = cmd.stdin(Stdio::null()).spawn_found().map_err(|e| e.raw_os_error())?;
        Ok(child.map(|mut child| child.wait().unwrap()).is_some())
    };
    let denied = Err(Some(libc::EACCES));
    assert_eq!(found(&[plain]), denied, "a 0644 file");
    assert_eq!(found(&[folder]), denied, "a folder with the name of the program");
    assert_eq!(found(&[plain, empty]), denied, "a later folder does not have it");
    assert_eq!(found(&[empty, gone, plain]), denied, "an earlier folder does not have it");
    // Root can search each folder, and this one is empty.
    let locked = fs::metadata(closed.join("omarchy-launch-tui"))
        .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
    assert_eq!(found(&[closed]), if locked { denied } else { Ok(false) }, "a PATH folder of mode 0000");
    assert_eq!(found(&[looped, empty]), Err(Some(libc::ELOOP)), "a symlink loop");
    assert_eq!(found(&[looped, plain]), Err(Some(libc::ELOOP)), "the first error stays");
    assert_eq!(found(&[dangling, empty]), Err(Some(libc::ENOENT)), "a dangling symlink");
    assert_eq!(found(&[empty, through]), Err(Some(libc::ENOTDIR)), "a symlink to a place below a file");
    assert_eq!(found(&[dangling, through, plain, good]), Ok(true), "a later program that can run wins");
    assert_eq!(found(&[empty, gone, &plain.join("omarchy-launch-tui")]), Ok(false), "control: no folder has it");
    fs::set_permissions(closed, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_dir_all(&root).unwrap();
}

#[cfg(feature = "desktop")]
#[test]
fn xdg_open_runs_only_when_the_launcher_is_not_installed() {
    use crate::spawn::{Command, Stdio};
    use std::os::unix::fs::symlink;
    let root = private_dir("opener-fallback");
    let dirs = ["none", "xdg", "good", "broken", "plain", "dangling"].map(|name| root.join(name));
    let [none, xdg, good, broken, plain, dangling] = &dirs;
    for dir in &dirs {
        fs::create_dir(dir).unwrap();
    }
    // A shell with no arguments and an empty stdin ends at once with status 0.
    symlink("/bin/sh", xdg.join("xdg-open")).unwrap();
    symlink("/bin/sh", good.join("omarchy-launch-tui")).unwrap();
    symlink(root.join("gone"), dangling.join("omarchy-launch-tui")).unwrap();
    for (dir, text, mode) in [(broken, "#!/nonexistent-frn-interp\n", 0o755), (plain, "#!/bin/sh\n", 0o644)] {
        write_exec(&dir.join("omarchy-launch-tui"), text, mode);
    }
    // The program that ran or the errno, and each program that frn tried.
    let open_with = |opener, dirs: &[&PathBuf]| {
        let tried = std::cell::RefCell::new(Vec::new());
        let got = app::spawn_opener((opener, &[]), &|(program, args)| {
            tried.borrow_mut().push(program);
            let mut cmd = Command::new(program);
            crate::clip::strip_ld_env_from(&mut cmd, [("PATH".into(), std::env::join_paths(dirs).unwrap())]);
            cmd.args(args).stdin(Stdio::null());
            Ok(cmd)
        });
        let got = got.map(|(mut child, ran)| {
            assert!(child.wait().unwrap().success());
            ran
        });
        (got.map_err(|e| e.raw_os_error()), tried.into_inner())
    };
    let open = |dirs: &[&PathBuf]| open_with("omarchy-launch-tui", dirs);
    assert_eq!(open(&[good, xdg]), (Ok("omarchy-launch-tui"), vec!["omarchy-launch-tui"]));
    assert_eq!(open(&[none, xdg]), (Ok("xdg-open"), vec!["omarchy-launch-tui", "xdg-open"]), "not installed");
    assert_eq!(
        open(&[broken, xdg]),
        (Err(Some(libc::ENOENT)), vec!["omarchy-launch-tui"]),
        "its interpreter is missing"
    );
    assert_eq!(open(&[plain, xdg]), (Err(Some(libc::EACCES)), vec!["omarchy-launch-tui"]), "not executable");
    assert_eq!(open(&[dangling, xdg]), (Err(Some(libc::ENOENT)), vec!["omarchy-launch-tui"]), "a dangling symlink");
    assert_eq!(
        open(&[dangling, good, xdg]),
        (Ok("omarchy-launch-tui"), vec!["omarchy-launch-tui"]),
        "a later folder has it"
    );
    assert_eq!(
        open(&[none]),
        (Err(Some(libc::ENOENT)), vec!["omarchy-launch-tui", "xdg-open"]),
        "neither is installed"
    );
    assert_eq!(open_with("xdg-open", &[xdg]), (Ok("xdg-open"), vec!["xdg-open"]));
    assert_eq!(open_with("xdg-open", &[none]), (Err(Some(libc::ENOENT)), vec!["xdg-open"]), "no second try");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn duplicate_write_cwd_cpr_drop_and_frn_cd() {
    use std::ffi::OsString;
    // 1. Duplicate --write-cwd is rejected in all flag spellings; a single flag is accepted.
    let os = |s: &[&str]| s.iter().map(OsString::from).collect::<Vec<_>>();
    assert!(crate::parse_args(os(&["frn", "--write-cwd", "a"])).is_ok());
    assert!(crate::parse_args(os(&["frn", "--write-cwd=a"])).is_ok());
    for dup in [
        &["frn", "--write-cwd", "a", "--write-cwd", "b"][..],
        &["frn", "--write-cwd=a", "--write-cwd=b"][..],
        &["frn", "--write-cwd", "a", "--write-cwd=b"][..],
        &["frn", "--write-cwd=a", "--write-cwd", "b"][..],
    ] {
        let err = crate::parse_args(os(dup)).unwrap_err();
        assert!(err.contains("duplicate --write-cwd"), "expected duplicate --write-cwd rejection for {dup:?}: {err}");
    }

    // 2. VtParser drops CPRs and malformed F3 modifiers while decoding valid modified and SS3 forms of F3.
    let mut parser = crate::input::VtParser::new(1024);
    let now = Instant::now();
    for bad in [
        &b"\x1b[24;80R"[..],
        &b"\x1b[1;1R"[..],
        &b"\x1b[?24;80R"[..],
        &b"\x1b[R"[..],
        &b"\x1b[1;:R"[..],
        &b"\x1b[1;:2R"[..],
        &b"\x1b[1;2:R"[..],
        &b"\x1b[1;0:2R"[..],
        &b"\x1b[1;2:9R"[..],
        &b"\x1b[1;2:2:1R"[..],
    ] {
        parser.feed(bad, now);
        assert!(parser.next_event().is_none(), "sequence {bad:?} must be dropped, not decoded as F3");
    }
    for (seq, want_mod, want_kind) in [
        (&b"\x1b[1;2R"[..], KeyModifiers::SHIFT, crate::event::KeyEventKind::Press),
        (&b"\x1b[1;5R"[..], KeyModifiers::CONTROL, crate::event::KeyEventKind::Press),
        (&b"\x1b[1;1:2R"[..], KeyModifiers::NONE, crate::event::KeyEventKind::Repeat),
        (&b"\x1bOR"[..], KeyModifiers::NONE, crate::event::KeyEventKind::Press),
    ] {
        parser.feed(seq, now);
        let ev = parser.next_event();
        assert!(
            matches!(
                ev,
                Some(crate::input::InputEvent::Key(k))
                    if k.code == KeyCode::F(3) && k.modifiers == want_mod && k.kind == want_kind
            ),
            "expected F3 for {seq:?}, got {ev:?}"
        );
    }

    // 3. contrib/frn-cd.sh passes bash -n, handles `-`, cleans up tmp, AND preserves caller INT/TERM/HUP traps
    //    across both error and success exits in an isolated bash subprocess.
    let script_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("contrib/frn-cd.sh");
    assert!(cmd_status(std::process::Command::new("bash").arg("-n").arg(&script_path)).unwrap().success());
    let work = fs::canonicalize(fixture("frncd-shell")).unwrap();
    let dash_dir = work.join("-");
    fs::create_dir(&dash_dir).unwrap();
    let mock_bin = work.join("bin");
    fs::create_dir(&mock_bin).unwrap();
    let mock_frn = mock_bin.join("frn");
    write_exec(
        &mock_frn,
        "#!/bin/sh\nif [ -n \"${FRN_LAUNCHED:-}\" ]; then printf '%s' \"$2\" > \"$FRN_LAUNCHED\"; fi\nif [ \"$3\" = --version ]; then echo 'frn test-version'; exit 0; fi\nif [ \"$3\" = fail ]; then exit 42; fi\nif [ \"$3\" = slow ]; then printf '%s' \"$2\" > \"$TMP_SEEN\"; sleep 0.3; exit 0; fi\nprintf '%s' \"$3\" > \"$2\"\n",
        0o755,
    );
    let mock_rm = mock_bin.join("rm");
    write_exec(
        &mock_rm,
        "#!/bin/sh\nif [ -n \"${RM_LOG:-}\" ]; then printf '%s\\n' \"$*\" >> \"$RM_LOG\"; fi\nif [ -n \"${KILL_INSIDE_RM:-}\" ] && [ ! -e \"$KILL_INSIDE_RM\" ]; then : > \"$KILL_INSIDE_RM\"; kill -TERM \"$TARGET_PID\"; fi\nif [ -n \"${PG_KILL_IN_RM:-}\" ] && [ ! -e \"$PG_KILL_IN_RM\" ]; then : > \"$PG_KILL_IN_RM\"; kill -TERM -- -\"$PG_TARGET\"; sleep 0.05; fi\nif [ -n \"${RM_FAIL_CODE:-}\" ]; then /bin/rm \"$@\"; exit \"$RM_FAIL_CODE\"; fi\nexec /bin/rm \"$@\"\n",
        0o755,
    );
    let mock_mktemp = mock_bin.join("mktemp");
    write_exec(
        &mock_mktemp,
        "#!/bin/sh\nout=$(/bin/mktemp \"$@\") || exit $?\nif [ -n \"${MKTEMP_LOG:-}\" ]; then printf '%s\\n' \"$out\" >> \"$MKTEMP_LOG\"; fi\nif [ -n \"${PG_KILL_IN_MKTEMP:-}\" ]; then kill -TERM -- -\"$PG_TARGET\"; sleep 0.05; fi\nprintf '%s\\n' \"$out\"\n",
        0o755,
    );

    let parent_hit = work.join("parent_hit");
    let tmp_seen = work.join("tmp_seen");
    let test_bash = format!(
        r#"
set -u
export PATH="{bin}:$PATH"
export TMP_SEEN="{tmp_seen}"
cd "{work}"
trap 'echo caller-int' INT
trap 'echo caller-term' TERM
trap 'echo caller-hup' HUP
source "{script}"
f fail
rc=$?
[ "$rc" -eq 42 ] || exit 10
[ "$(trap -p INT)" = "trap -- 'echo caller-int' SIGINT" ] || exit 11
[ "$(trap -p TERM)" = "trap -- 'echo caller-term' SIGTERM" ] || exit 12
[ "$(trap -p HUP)" = "trap -- 'echo caller-hup' SIGHUP" ] || exit 13
f -
rc=$?
[ "$rc" -eq 0 ] || exit 14
[ "$(pwd)" = "{dash}" ] || exit 15
[ "$(trap -p INT)" = "trap -- 'echo caller-int' SIGINT" ] || exit 16
[ "$(trap -p TERM)" = "trap -- 'echo caller-term' SIGTERM" ] || exit 17
[ "$(trap -p HUP)" = "trap -- 'echo caller-hup' SIGHUP" ] || exit 18
# Under `set -T` with caller traps on RETURN, USR1, USR2, and TERM (`exit 31`),
# TERM sent to a Bash subshell `( f slow )` MUST terminate the subshell with 143 (NOT 31), clean $tmp,
# and NEVER invoke the parent's TERM handler.
cd "{work}"
set -T
trap 'true' RETURN
trap 'true' USR1
trap 'true' USR2
trap 'touch "{parent_hit}"; exit 31' TERM
( f slow ) &
sub=$!
for _ in $(seq 1 50); do [ -s "$TMP_SEEN" ] && break; sleep 0.02; done
tmpfile=$(cat "$TMP_SEEN")
[ -n "$tmpfile" ] || exit 19
tmpdir_seen=$(dirname "$tmpfile")
[ -d "$tmpdir_seen" ] || exit 23
kill -TERM "$sub"
sub_rc=0
wait "$sub" || sub_rc=$?
[ "$sub_rc" -eq 143 ] || exit 22
[ ! -e "$tmpfile" ] && [ ! -e "$tmpdir_seen" ] || exit 20
[ ! -e "{parent_hit}" ] || exit 21
# Returning caller TERM trap and cleanup verification:
# (a) Returning caller TERM during setup (right before `old_int=$(trap -p INT)`): preserves caller's INT/HUP/TERM,
#     removes $tmp, returns 143, and NEVER launches `command frn` on the released temp name!
(
  set -T
  trap - RETURN USR1 USR2
  export FRN_LAUNCHED="{work}/launched_setup"
  term_hit=0
  fired=0
  trap 'echo keep-int' INT
  trap 'echo keep-hup' HUP
  trap 'term_hit=$((term_hit + 1))' TERM
  trap 'if [ "$fired" -eq 0 ] && [ "$BASH_COMMAND" = '\''old_int=$(trap -p INT)'\'' ]; then fired=1; kill -TERM "$BASHPID"; fi' DEBUG
  rc=0
  f - || rc=$?
  trap - DEBUG
  [ "$rc" -eq 143 ] || exit 29
  [ "$term_hit" -eq 1 ] || exit 30
  [ ! -e "$FRN_LAUNCHED" ] || exit 39
  [ "$(trap -p INT)" = "trap -- 'echo keep-int' SIGINT" ] || exit 31
  [ "$(trap -p HUP)" = "trap -- 'echo keep-hup' SIGHUP" ] || exit 32
  [ "$(trap -p TERM)" = "trap -- 'term_hit=\$((term_hit + 1))' SIGTERM" ] || exit 33
) || exit $?
# (b) Unwinding caller TERM (`return 77`) during setup: returns 77, preserves INT/HUP/TERM, never launches frn!
(
  set -T
  trap - RETURN USR1 USR2
  export FRN_LAUNCHED="{work}/launched_unwind"
  term_hit=0
  fired=0
  trap 'echo keep-int2' INT
  trap 'echo keep-hup2' HUP
  trap 'term_hit=$((term_hit + 1)); return 77' TERM
  trap 'if [ "$fired" -eq 0 ] && [ "$BASH_COMMAND" = '\''old_int=$(trap -p INT)'\'' ]; then fired=1; kill -TERM "$BASHPID"; fi' DEBUG
  rc=0
  f - || rc=$?
  trap - DEBUG
  [ "$rc" -eq 77 ] || exit 34
  [ "$term_hit" -eq 1 ] || exit 35
  [ ! -e "$FRN_LAUNCHED" ] || exit 40
  [ "$(trap -p INT)" = "trap -- 'echo keep-int2' SIGINT" ] || exit 36
  [ "$(trap -p HUP)" = "trap -- 'echo keep-hup2' SIGHUP" ] || exit 37
  [ "$(trap -p TERM)" = "trap -- 'term_hit=\$((term_hit + 1)); return 77' SIGTERM" ] || exit 38
) || exit $?
# (c) Returning caller TERM right at `command frn` launch boundary MUST unwind `f` with 143,
#     NEVER execute `command frn` on the released temp name, and preserve all caller traps!
(
  set -T
  trap - RETURN USR1 USR2
  cd "{work}"
  export FRN_LAUNCHED="{work}/launched_at_exec"
  term_hit=0
  fired=0
  trap 'echo keep-int3' INT
  trap 'echo keep-hup3' HUP
  trap 'term_hit=$((term_hit + 1))' TERM
  trap 'if [ "$fired" -eq 0 ] && [[ "$BASH_COMMAND" == command\ frn* ]]; then fired=1; kill -TERM "$BASHPID"; fi' DEBUG
  rc=0
  f - || rc=$?
  trap - DEBUG
  [ "$fired" -eq 1 ] || exit 41
  [ "$term_hit" -eq 1 ] || exit 42
  [ "$rc" -eq 143 ] || exit 43
  [ ! -e "$FRN_LAUNCHED" ] || exit 44
  [ "$(pwd)" = "{work}" ] || exit 45
  [ "$(trap -p INT)" = "trap -- 'echo keep-int3' SIGINT" ] || exit 46
  [ "$(trap -p HUP)" = "trap -- 'echo keep-hup3' SIGHUP" ] || exit 47
  [ "$(trap -p TERM)" = "trap -- 'term_hit=\$((term_hit + 1))' SIGTERM" ] || exit 48
) || exit $?
# (d) Returning caller TERM right at `dir=$(cat ...)` MUST unwind `f` with 143, delete $tmpdir,
#     NEVER read the released path or `cd`, and preserve all caller traps!
(
  set -T
  trap - RETURN USR1 USR2
  cd "{work}"
  export FRN_LAUNCHED="{work}/launched_at_cat"
  term_hit=0
  fired=0
  trap 'echo keep-int4' INT
  trap 'echo keep-hup4' HUP
  trap 'term_hit=$((term_hit + 1))' TERM
  trap 'if [ "$fired" -eq 0 ] && [[ "$BASH_COMMAND" == dir=\$\(cat* ]]; then fired=1; kill -TERM "$BASHPID"; fi' DEBUG
  rc=0
  f - || rc=$?
  trap - DEBUG
  [ "$fired" -eq 1 ] || exit 49
  [ "$term_hit" -eq 1 ] || exit 50
  [ "$rc" -eq 143 ] || exit 51
  [ "$(pwd)" = "{work}" ] || exit 52
  cat_tmp=$(cat "$FRN_LAUNCHED")
  [ -n "$cat_tmp" ] && [ ! -e "$cat_tmp" ] && [ ! -e "$(dirname "$cat_tmp")" ] || exit 53
  [ "$(trap -p INT)" = "trap -- 'echo keep-int4' SIGINT" ] || exit 54
  [ "$(trap -p HUP)" = "trap -- 'echo keep-hup4' SIGHUP" ] || exit 55
  [ "$(trap -p TERM)" = "trap -- 'term_hit=\$((term_hit + 1))' SIGTERM" ] || exit 56
) || exit $?
# (e) `f --version` exits 0 cleanly without writing `$tmp`, removes `$tmpdir`, and preserves caller traps.
(
  cd "{work}"
  trap - RETURN USR1 USR2
  trap 'echo keep-int5' INT
  trap 'echo keep-hup5' HUP
  trap 'echo keep-term5' TERM
  export FRN_LAUNCHED="{work}/launched_ver"
  out=$(f --version)
  rc=$?
  [ "$rc" -eq 0 ] || exit 57
  [ "$out" = "frn test-version" ] || exit 58
  ver_tmp=$(cat "$FRN_LAUNCHED")
  [ -n "$ver_tmp" ] && [ ! -e "$(dirname "$ver_tmp")" ] || exit 59
  [ "$(trap -p INT)" = "trap -- 'echo keep-int5' SIGINT" ] || exit 60
  [ "$(trap -p HUP)" = "trap -- 'echo keep-hup5' SIGHUP" ] || exit 61
  [ "$(trap -p TERM)" = "trap -- 'echo keep-term5' SIGTERM" ] || exit 62
) || exit $?
# (f) Unwinding caller TERM (`return 77`) immediately after `mktemp -d` (at `tmp="$tmpdir/cwd"`)
#     MUST return 77 with EXACTLY 1 cleanup (dir removed, frn never launched, caller traps preserved)!
(
  set -T
  trap - RETURN USR1 USR2
  cd "{work}"
  export MKTEMP_LOG="{work}/mk_f.log" RM_LOG="{work}/rm_f.log" FRN_LAUNCHED="{work}/fn_f.log"
  fired=0
  trap 'echo keep-int6' INT
  trap 'echo keep-hup6' HUP
  trap 'return 77' TERM
  trap 'if [ "$fired" -eq 0 ] && [ "$BASH_COMMAND" = '\''tmp="$tmpdir/cwd"'\'' ]; then fired=1; kill -TERM "$BASHPID"; fi' DEBUG
  rc=0
  f - || rc=$?
  trap - DEBUG
  [ "$fired" -eq 1 ] || exit 63
  [ "$rc" -eq 77 ] || exit 64
  [ "$(wc -l < "$MKTEMP_LOG")" -eq 1 ] || exit 65
  [ "$(wc -l < "$RM_LOG")" -eq 1 ] || exit 66
  [ ! -e "$FRN_LAUNCHED" ] || exit 67
  td=$(cat "$MKTEMP_LOG")
  [ -n "$td" ] && [ ! -e "$td" ] || exit 68
  [ "$(trap -p INT)" = "trap -- 'echo keep-int6' SIGINT" ] || exit 69
  [ "$(trap -p HUP)" = "trap -- 'echo keep-hup6' SIGHUP" ] || exit 70
  [ "$(trap -p TERM)" = "trap -- 'return 77' SIGTERM" ] || exit 71
) || exit $?
# (g) Returning caller TERM DURING normal cleanup (inside `rm`) MUST run `rm` EXACTLY ONCE
#     (zero second `rm -rf` on the released pathname), return 143, and preserve caller traps!
(
  set -T
  trap - RETURN USR1 USR2
  cd "{work}"
  export MKTEMP_LOG="{work}/mk_g.log" RM_LOG="{work}/rm_g.log" KILL_INSIDE_RM="{work}/kill_g" TARGET_PID="$BASHPID"
  term_hit=0
  trap 'echo keep-int7' INT
  trap 'echo keep-hup7' HUP
  trap 'term_hit=$((term_hit + 1))' TERM
  rc=0
  f - || rc=$?
  [ "$term_hit" -eq 1 ] || exit 72
  [ "$rc" -eq 143 ] || exit 73
  [ "$(wc -l < "$RM_LOG")" -eq 1 ] || exit 74
  td=$(cat "$MKTEMP_LOG")
  [ -n "$td" ] && [ ! -e "$td" ] || exit 75
  [ "$(trap -p INT)" = "trap -- 'echo keep-int7' SIGINT" ] || exit 76
  [ "$(trap -p HUP)" = "trap -- 'echo keep-hup7' SIGHUP" ] || exit 77
  [ "$(trap -p TERM)" = "trap -- 'term_hit=\$((term_hit + 1))' SIGTERM" ] || exit 78
) || exit $?
# (h) Returning caller TERM AFTER normal cleanup and right BEFORE `eval "$restore"` MUST run `rm`
#     EXACTLY ONCE (zero second `rm -rf` on the released pathname), return 143, and preserve caller traps!
(
  set -T
  trap - RETURN USR1 USR2
  cd "{work}"
  export MKTEMP_LOG="{work}/mk_h.log" RM_LOG="{work}/rm_h.log"
  fired=0
  term_hit=0
  trap 'echo keep-int8' INT
  trap 'echo keep-hup8' HUP
  trap 'term_hit=$((term_hit + 1))' TERM
  trap 'if [ "$fired" -eq 0 ] && [ "$BASH_COMMAND" = '\''eval "$restore"'\'' ]; then fired=1; kill -TERM "$BASHPID"; fi' DEBUG
  rc=0
  f - || rc=$?
  trap - DEBUG
  [ "$fired" -eq 1 ] || exit 79
  [ "$term_hit" -eq 1 ] || exit 80
  [ "$rc" -eq 143 ] || exit 81
  [ "$(wc -l < "$RM_LOG")" -eq 1 ] || exit 82
  td=$(cat "$MKTEMP_LOG")
  [ -n "$td" ] && [ ! -e "$td" ] || exit 83
  [ "$(trap -p INT)" = "trap -- 'echo keep-int8' SIGINT" ] || exit 84
  [ "$(trap -p HUP)" = "trap -- 'echo keep-hup8' SIGHUP" ] || exit 85
  [ "$(trap -p TERM)" = "trap -- 'term_hit=\$((term_hit + 1))' SIGTERM" ] || exit 86
) || exit $?
# (i) Process-group TERM (`kill -TERM -- -"$PG_TARGET"`) during `mktemp -d` allocation MUST NOT
#     strand `$tmpdir`: `mktemp` finishes under `trap ''`, parent trap deletes `$tmpdir` once, and `frn` never runs!
rc=0
setsid bash -c '
  set -u
  cd "{work}"
  export PATH="{bin}:$PATH" PG_TARGET="$$" PG_KILL_IN_MKTEMP=1
  export MKTEMP_LOG="{work}/mk_i.log" RM_LOG="{work}/rm_i.log" FRN_LAUNCHED="{work}/fn_i.log"
  source "{script}"
  f -
' || rc=$?
[ "$rc" -eq 143 ] || exit 87
[ "$(wc -l < "{work}/mk_i.log")" -eq 1 ] || exit 88
[ "$(wc -l < "{work}/rm_i.log")" -eq 1 ] || exit 89
[ ! -e "{work}/fn_i.log" ] || exit 90
td_i=$(cat "{work}/mk_i.log")
[ -n "$td_i" ] && [ ! -e "$td_i" ] || exit 91
# (j) Process-group TERM during `rm -rf` cleanup MUST NOT strand `$tmpdir`: `rm` completes under
#     `trap ''`, runs EXACTLY ONCE, and deletes `$tmpdir` completely!
rc=0
setsid bash -c '
  set -u
  cd "{work}"
  export PATH="{bin}:$PATH" PG_TARGET="$$" PG_KILL_IN_RM="{work}/pg_j_hit"
  export MKTEMP_LOG="{work}/mk_j.log" RM_LOG="{work}/rm_j.log"
  source "{script}"
  f -
' || rc=$?
[ "$rc" -eq 143 ] || exit 92
[ "$(wc -l < "{work}/mk_j.log")" -eq 1 ] || exit 93
[ "$(wc -l < "{work}/rm_j.log")" -eq 1 ] || exit 94
td_j=$(cat "{work}/mk_j.log")
[ -n "$td_j" ] && [ ! -e "$td_j" ] || exit 95
# (k) Simulated `rm` failure (`exit 9`) MUST be preserved (f returns 9, not 0) with traps restored!
(
  trap - RETURN USR1 USR2
  cd "{work}"
  export RM_FAIL_CODE=9 RM_LOG="{work}/rm_k.log" MKTEMP_LOG="{work}/mk_k.log"
  trap 'echo keep-int9' INT
  trap 'echo keep-hup9' HUP
  trap 'echo keep-term9' TERM
  rc=0
  f - || rc=$?
  [ "$rc" -eq 9 ] || exit 96
  [ "$(wc -l < "$RM_LOG")" -eq 1 ] || exit 97
  [ "$(trap -p INT)" = "trap -- 'echo keep-int9' SIGINT" ] || exit 98
  [ "$(trap -p HUP)" = "trap -- 'echo keep-hup9' SIGHUP" ] || exit 99
  [ "$(trap -p TERM)" = "trap -- 'echo keep-term9' SIGTERM" ] || exit 100
) || exit $?
"#,
        bin = mock_bin.display(),
        work = work.display(),
        script = script_path.display(),
        dash = dash_dir.display(),
        parent_hit = parent_hit.display(),
        tmp_seen = tmp_seen.display(),
    );
    use std::os::unix::process::CommandExt;
    let mut bash_cmd = std::process::Command::new("bash");
    bash_cmd.arg("-c").arg(&test_bash);
    // Reset SIGHUP to SIG_DFL in the child so non-interactive bash can install and verify a HUP trap even under nohup.
    // SAFETY: `signal(SIGHUP, SIG_DFL)` is async-signal-safe in the forked child before exec.
    unsafe {
        bash_cmd.pre_exec(|| {
            libc::signal(libc::SIGHUP, libc::SIG_DFL);
            Ok(())
        });
    }
    let st = cmd_status(&mut bash_cmd).unwrap();
    assert!(st.success(), "frn-cd.sh isolated bash trap/dash test failed with status {st}");
    let _ = fs::remove_dir_all(&work);
}

#[test]
fn paste_end_injection_and_prompt_seen_gate() {
    // 1. VtParser drops keys queued after paste end in the same feed() call and notifies the user,
    //    while keeping non-key events (e.g. FocusGained).
    let mut parser = crate::input::VtParser::new(1024);
    let now = Instant::now();
    parser.feed(b"\x1b[200~hello\x1b[201~\x1b[3~\r\x1b[201~", now);
    let mut events = Vec::new();
    while let Some(ev) = parser.next_event() {
        events.push(ev);
    }
    assert_eq!(events.len(), 2, "only Paste + PasteKeysIgnored should remain: {events:?}");
    assert!(matches!(&events[0], crate::input::InputEvent::Paste(s) if s == "hello"));
    assert!(matches!(events[1], crate::input::InputEvent::PasteKeysIgnored(2)));

    // Drive those events through App with a file selected: nothing is trashed and status warns the user.
    let root = fixture("paste-dwell-gate");
    let (mut app, trash) = trash_app(&root);
    pick(&mut app, "a.rs");
    for ev in events {
        match ev {
            crate::input::InputEvent::Paste(s) => app.paste(&s),
            crate::input::InputEvent::PasteKeysIgnored(n) => app.paste_keys_ignored(n),
            crate::input::InputEvent::Key(k) => app.key(k),
            _ => {}
        }
    }
    assert!(app.prompt.is_none() && root.join("a.rs").is_file() && !trash.exists());
    assert_eq!(msg(&app), "ignored 2 keys that came with a paste");

    // Non-key events (FocusGained) after paste end survive while keys are dropped.
    parser.feed(b"\x1b[200~hi\x1b[201~\x1b[I\x1b[3~", now);
    let mut mixed = Vec::new();
    while let Some(ev) = parser.next_event() {
        mixed.push(ev);
    }
    assert_eq!(mixed.len(), 3, "{mixed:?}");
    assert!(matches!(&mixed[0], crate::input::InputEvent::Paste(s) if s == "hi"));
    assert!(matches!(mixed[1], crate::input::InputEvent::FocusGained));
    assert!(matches!(mixed[2], crate::input::InputEvent::PasteKeysIgnored(1)));

    // 2. Post-flush dwell clock: in-memory `ui::draw` alone MUST NOT start the 200 ms clock,
    //    and a slow flush (>200 ms between draw and flush completion) still requires a full 200 ms AFTER flush!
    pick(&mut app, "a.rs");
    app.set_defer_preview(true);
    press(&mut app, KeyCode::Delete);
    assert!(matches!(app.prompt, Some(Prompt::Delete(..))));
    // In-memory draw only (not yet flushed to terminal): `prompt_seen_at` stays None!
    draw_at(&mut app, 80, 12);
    assert!(app.prompt_seen_at.is_none() && app.prompt_batch, "in-memory draw must NOT arm prompt_seen_at");
    app.stop_deferring_preview();
    // Simulate >200 ms slow flush delay before flush completes: Enter is STILL ignored and cut flush stays unarmed.
    std::thread::sleep(app::PROMPT_DWELL + Duration::from_millis(15));
    app.mark_prompt_flushed(false);
    assert!(app.prompt_seen_at.is_none(), "cut flush must NOT arm prompt_seen_at");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.prompt, Some(Prompt::Delete(..))), "unflushed prompt must ignore Enter even after >200 ms");
    // Now flush succeeds mid-batch (e.g. Resize) -> arms `prompt_seen_at` NOW (after flush), NOT at old draw time!
    app.set_defer_preview(true);
    app.mark_prompt_flushed(true);
    assert!(app.prompt_seen_at.is_some());
    app.stop_deferring_preview();
    // Immediately after flush completes (0 ms post-flush dwell): Enter MUST STILL be rejected!
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(app.prompt, Some(Prompt::Delete(..))),
        "Enter immediately after slow flush completes must still wait full 200 ms post-flush dwell"
    );
    assert!(root.join("a.rs").is_file());
    // Wait full 200 ms post-flush dwell and verify Repeat & wrong modifiers are rejected on Delete Enter.
    std::thread::sleep(app::PROMPT_DWELL + Duration::from_millis(15));
    let mut rep_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    rep_enter.kind = crate::event::KeyEventKind::Repeat;
    app.key(rep_enter);
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    assert!(matches!(app.prompt, Some(Prompt::Delete(..))), "Repeat / modified Enter must NOT confirm Delete");
    // Fresh plain Enter Press after post-flush dwell confirms!
    press(&mut app, KeyCode::Enter);
    assert!(
        until(&mut app, |a| !a.busy() && !root.join("a.rs").exists()),
        "fresh plain Enter Press after post-flush dwell confirms"
    );

    // 3. Held Ctrl-S / Repeat / bad modifiers are rejected on Unsaved, Overwrite, and LinkSave.
    open_file(&mut app, "z.toml");
    type_text(&mut app, "x");
    ctrl(&mut app, 'q');
    assert_eq!(app.prompt, Some(Prompt::Unsaved(Then::Quit)));
    // Unflushed prompt ignores D while plain Esc cancels immediately (and Alt-Esc / Repeat Esc do NOT cancel).
    press(&mut app, KeyCode::Char('d'));
    assert!(!app.quit && app.prompt.is_some(), "unseen Unsaved prompt must ignore D");
    let mut rep_esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    rep_esc.kind = crate::event::KeyEventKind::Repeat;
    app.key(rep_esc);
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::ALT));
    assert!(app.prompt.is_some(), "Repeat or Alt-Esc must NOT cancel prompt");
    // Flush + backdate dwell -> Ctrl-S, Ctrl-D, Repeat 'd', Repeat 's' must ALL be rejected on Unsaved!
    app.mark_prompt_flushed(true);
    if let Some(at) = app.prompt_seen_at.as_mut() {
        *at = at.checked_sub(app::PROMPT_DWELL).unwrap_or(*at);
    }
    ctrl(&mut app, 's');
    let mut rep_ctrl_s = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
    rep_ctrl_s.kind = crate::event::KeyEventKind::Repeat;
    app.key(rep_ctrl_s);
    ctrl(&mut app, 'd');
    let mut rep_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE);
    rep_d.kind = crate::event::KeyEventKind::Repeat;
    app.key(rep_d);
    assert!(
        !app.quit && app.prompt == Some(Prompt::Unsaved(Then::Quit)),
        "Ctrl-S/Ctrl-D/Repeat must NOT approve Unsaved"
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.prompt.is_none());

    // Overwrite prompt: holding Ctrl-S (Press or Repeat) or plain Repeat 's' after >= 200 ms MUST NOT overwrite!
    fs::write(root.join("z.toml"), "external\n").unwrap();
    ctrl(&mut app, 's');
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))));
    app.mark_prompt_flushed(true);
    if let Some(at) = app.prompt_seen_at.as_mut() {
        *at = at.checked_sub(app::PROMPT_DWELL).unwrap_or(*at);
    }
    ctrl(&mut app, 's');
    app.key(rep_ctrl_s);
    let mut rep_s = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE);
    rep_s.kind = crate::event::KeyEventKind::Repeat;
    app.key(rep_s);
    assert!(matches!(app.prompt, Some(Prompt::Overwrite(..))), "held Ctrl-S or Repeat 's' must NOT approve Overwrite");
    assert_eq!(fs::read_to_string(root.join("z.toml")).unwrap(), "external\n");
    press(&mut app, KeyCode::Esc);

    // LinkSave prompt: holding Ctrl-S (Press or Repeat) or Repeat 's' after >= 200 ms MUST NOT approve LinkSave!
    let out_dir = fs::canonicalize(fixture("paste-dwell-out")).unwrap();
    let out_file = out_dir.join("ext.txt");
    fs::write(&out_file, "keep-ext\n").unwrap();
    std::os::unix::fs::symlink(&out_file, root.join("ext.txt")).unwrap();
    app.tree.refresh_dirs(std::slice::from_ref(&root));
    assert!(until(&mut app, |a| !a.tree.busy()));
    app.focus = Focus::Tree;
    pick(&mut app, "ext.txt");
    press(&mut app, KeyCode::Enter);
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path.ends_with("ext.txt"))));
    type_text(&mut app, "M");
    ctrl(&mut app, 's');
    assert!(matches!(app.prompt, Some(Prompt::LinkSave(..))));
    app.mark_prompt_flushed(true);
    if let Some(at) = app.prompt_seen_at.as_mut() {
        *at = at.checked_sub(app::PROMPT_DWELL).unwrap_or(*at);
    }
    ctrl(&mut app, 's');
    app.key(rep_ctrl_s);
    app.key(rep_s);
    assert!(matches!(app.prompt, Some(Prompt::LinkSave(..))), "held Ctrl-S or Repeat 's' must NOT approve LinkSave");
    assert_eq!(fs::read_to_string(&out_file).unwrap(), "keep-ext\n");
    // Kitty modifier 256 (max valid 1..=256) decodes with full modifier mask (NEVER overflows
    // u8 to unmodified!) and unknown event kinds (`:4`, `:9`) / out-of-range modifiers (`0`, `257`) are dropped!
    let mut kparser = crate::input::VtParser::new(1024);
    let full_mods = KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL | KeyModifiers::SUPER;
    for (seq, want_code) in [
        (&b"\x1b[115;256u"[..], KeyCode::Char('s')),
        (&b"\x1b[1;256A"[..], KeyCode::Up),
        (&b"\x1b[1;256R"[..], KeyCode::F(3)),
        (&b"\x1b[3;256~"[..], KeyCode::Delete),
    ] {
        kparser.feed(seq, now);
        let ev = kparser.next_event();
        assert!(
            matches!(
                ev,
                Some(crate::input::InputEvent::Key(k))
                    if k.code == want_code && k.modifiers == full_mods && k.kind == crate::event::KeyEventKind::Press
            ),
            "modifier 256 must decode as full modifiers for {seq:?}, got {ev:?}"
        );
    }
    for bad in [
        &b"\x1b[115;0u"[..],
        &b"\x1b[115;257u"[..],
        &b"\x1b[115;1:4u"[..],
        &b"\x1b[115;1:9u"[..],
        &b"\x1b[115;1:0u"[..],
        &b"\x1b[115;1:u"[..],
        &b"\x1b[1;1:4A"[..],
        &b"\x1b[1;257A"[..],
        &b"\x1b[1;1:4R"[..],
        &b"\x1b[1;257R"[..],
        &b"\x1b[3;1:4~"[..],
        &b"\x1b[27;257;115~"[..],
    ] {
        kparser.feed(bad, now);
        assert!(kparser.next_event().is_none(), "malformed/unknown Kitty sequence {bad:?} must be dropped");
    }
    // Feed modifier-256 's' into the LinkSave prompt -> rejected because modifiers != NONE/SHIFT!
    kparser.feed(b"\x1b[115;256u", now);
    let Some(crate::input::InputEvent::Key(mod256_s)) = kparser.next_event() else {
        panic!("expected decoded modifier-256 key");
    };
    app.key(mod256_s);
    assert!(matches!(app.prompt, Some(Prompt::LinkSave(..))), "Kitty modifier 256 's' must NOT approve LinkSave");
    assert_eq!(fs::read_to_string(&out_file).unwrap(), "keep-ext\n");

    // Suspended/hidden screen time MUST NOT count toward the 200 ms prompt dwell floor!
    // Arm prompt_seen_at, clear on suspend, sleep >= 220 ms while suspended, verify rejection before restored flush
    // AND immediately after restored flush, then confirm only after >= 200 ms post-restored-flush dwell!
    app.mark_prompt_flushed(true);
    assert!(app.prompt_seen_at.is_some());
    app.clear_prompt_seen();
    assert!(app.prompt_seen_at.is_none(), "suspend/hide must invalidate prompt_seen_at");
    std::thread::sleep(Duration::from_millis(220));
    // Resumed before restored frame flushes: 's' MUST be rejected!
    press(&mut app, KeyCode::Char('s'));
    assert!(matches!(app.prompt, Some(Prompt::LinkSave(..))), "confirm before restored flush must be rejected");
    assert_eq!(fs::read_to_string(&out_file).unwrap(), "keep-ext\n");
    // Restored frame flushes: immediately after flush (0 ms post-restore dwell), 's' MUST STILL be rejected!
    draw_at(&mut app, 80, 12);
    app.mark_prompt_flushed(true);
    assert!(app.prompt_seen_at.is_some(), "restored flush rearms fresh dwell clock");
    press(&mut app, KeyCode::Char('s'));
    assert!(
        matches!(app.prompt, Some(Prompt::LinkSave(..))),
        "confirm immediately after restored flush must be rejected"
    );
    assert_eq!(fs::read_to_string(&out_file).unwrap(), "keep-ext\n");
    // Advance past fresh 200 ms post-restored-flush dwell -> fresh Shift+S Press succeeds!
    if let Some(at) = app.prompt_seen_at.as_mut() {
        *at = at.checked_sub(app::PROMPT_DWELL).unwrap_or(*at);
    }
    app.key(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT));
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(fs::read_to_string(&out_file).unwrap(), "Mkeep-ext\n");

    let _ = (app.git.quit(), fs::remove_dir_all(&root), fs::remove_dir_all(&out_dir));
}

#[test]
fn dir_listing_cap_and_note_row() {
    let root = fs::canonicalize(fixture("dir-cap-note")).unwrap();
    let big = root.join("big");
    let nested_dir = big.join("aaa_sub");
    fs::create_dir_all(&nested_dir).unwrap();
    fs::write(nested_dir.join("child.txt"), "hi\n").unwrap();
    for i in 0..12 {
        fs::write(big.join(format!("file_{i:02}.txt")), "x\n").unwrap();
    }
    let _cap = crate::tree::with_dir_cap(&big, 5);
    // read_dir preserves stamp (`sure == true`) while setting `capped == true`.
    let (entries, sure, capped, _, stamp, _) = crate::tree::read_dir(&big).unwrap();
    assert_eq!((entries.len(), sure, capped), (5, true, true));
    assert!(stamp.is_some(), "capped listing must preserve directory stamp");

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    pick(&mut app, "big");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.rows.iter().any(|r| r.note)));

    let note_idx = app.tree.rows.iter().position(|r| r.note).expect("cap note row present");
    assert_eq!(app.tree.rows[note_idx].name, "capped: more entries not listed");

    app.tree_width = 40;
    let term = draw_at(&mut app, 100, 14);
    let screen: String = (0..14).map(|y| screen_row(&term, y)).collect::<Vec<_>>().join("\n");
    assert!(screen.contains("capped: more entries not listed"), "note row missing from UI:\n{screen}");

    // Ctrl-N and other tree actions have no effect on a nested folder's limit notice.
    #[cfg(feature = "extras")]
    {
        let note_y = 1 + (note_idx - app.tree.top) as u16;
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, note_y);
    }
    #[cfg(not(feature = "extras"))]
    {
        app.tree.sel = note_idx;
    }
    assert_eq!(app.tree.sel, note_idx);
    let opened_before = app.doc.is_some();
    for key in [
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT),
        KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE),
    ] {
        app.key(key);
        assert!(app.prompt.is_none() && app.naming.is_none() && app.doc.is_some() == opened_before);
    }

    // Partial capped refresh must NOT purge an omitted expanded subdirectory's remembered open
    // state (nor treat omission from a capped parent as deletion in `settled_item`).
    // Use TWO expanded subdirs (`keep_sub_a`, `keep_sub_b`) with `cap = 1` so at least one is DETERMINISTICALLY omitted!
    drop(_cap);
    let partial = root.join("partial");
    let keep_a = partial.join("keep_sub_a");
    let keep_b = partial.join("keep_sub_b");
    fs::create_dir_all(&keep_a).unwrap();
    fs::create_dir_all(&keep_b).unwrap();
    fs::write(keep_a.join("inside_a.txt"), "inside_a\n").unwrap();
    fs::write(keep_b.join("inside_b.txt"), "inside_b\n").unwrap();
    let mut app2 = App::new(partial.clone());
    assert!(until(&mut app2, |a| !a.tree.busy()));
    for (dir_name, child_name) in [("keep_sub_a", "inside_a.txt"), ("keep_sub_b", "inside_b.txt")] {
        pick(&mut app2, dir_name);
        press(&mut app2, KeyCode::Right);
        assert!(until(&mut app2, |a| !a.tree.busy() && names(&a.tree).contains(&child_name)));
    }
    // Refresh `partial` with cap=1: at most 1 entry fits, so at least one of keep_sub_a / keep_sub_b MUST be omitted.
    let cap1 = crate::tree::with_dir_cap(&partial, 1);
    app2.tree.refresh_dirs(std::slice::from_ref(&partial));
    assert!(until(&mut app2, |a| !a.tree.busy()));
    let shown_capped = names(&app2.tree);
    let (omitted_dir, omitted_child) = if !shown_capped.contains(&"keep_sub_a") {
        ("keep_sub_a", "inside_a.txt")
    } else {
        ("keep_sub_b", "inside_b.txt")
    };
    assert!(
        !shown_capped.contains(&omitted_dir),
        "cap=1 must deterministically omit at least one expanded subdir: {shown_capped:?}"
    );
    // While parent `partial` is capped, filtering finds `omitted_dir` (direct child of capped `partial`) and
    // `settled_item` must NOT treat its omission from the capped parent sample as deletion!
    app2.tree.select_root();
    app2.tree.set_filter(omitted_dir.into());
    assert!(until(&mut app2, |a| !a.tree.busy() && names(&a.tree).contains(&omitted_dir)));
    assert!(
        app2.tree.settled_item(&partial.join(omitted_dir), true).is_some(),
        "settled_item must not treat direct-child omission from capped parent listing as deletion"
    );
    app2.tree.set_filter(String::new());
    drop(cap1);
    // Lifting cap and refreshing restores `omitted_dir` STILL EXPANDED (`omitted_child` visible)!
    fs::write(partial.join("trigger.txt"), "t\n").unwrap();
    app2.tree.refresh_dirs(std::slice::from_ref(&partial));
    assert!(until(&mut app2, |a| !a.tree.busy() && names(&a.tree).contains(&omitted_dir)));
    assert!(
        names(&app2.tree).contains(&omitted_child),
        "partial capped listing must not purge omitted expanded subdir `{omitted_dir}`: {:?}",
        names(&app2.tree)
    );

    let _ = (app.git.quit(), app2.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn buffer_find_match_cap_and_ui_counter() {
    // Direct find_capped across ASCII single-char, ASCII multi-char, Unicode, and combining-mark grapheme paths.
    let m1 = Buffer::new(&"a".repeat(20)).find_capped("a", 5);
    assert_eq!((m1.len(), m1.capped), (5, true));
    let m2 = Buffer::new(&"ab".repeat(12)).find_capped("ab", 4);
    assert_eq!((m2.len(), m2.capped), (4, true));
    let m3 = Buffer::new(&"é".repeat(12)).find_capped("é", 3);
    assert_eq!((m3.len(), m3.capped), (3, true));
    let m4 = Buffer::new(&"e\u{0301}".repeat(12)).find_capped("e\u{0301}", 3);
    assert_eq!((m4.len(), m4.capped), (3, true));
    let uncapped = Buffer::new("aaa").find_capped("a", 5);
    assert_eq!((uncapped.len(), uncapped.capped), (3, false));

    // UI status bar shows "more than N matches" when capped.
    let root = fixture("find-match-cap");
    fs::write(root.join("many.txt"), "a".repeat(30)).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "many.txt");
    crate::buffer::with_match_cap(5, || {
        ctrl(&mut app, 'f');
        type_text(&mut app, "a");
    });
    let term = draw_at(&mut app, 120, 12);
    let bottom = screen_row(&term, 11);
    assert!(bottom.contains("more than 5 matches"), "capped match note missing from Find bar: {bottom}");

    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[cfg(all(feature = "watch", feature = "git"))]
#[test]
fn content_only_watch_events_skip_relist_update_open_preview_and_debounce_git() {
    let root = fs::canonicalize(fixture("watch-content-fast")).unwrap();
    let other = root.join("other.log");
    let preview_f = root.join("preview.txt");
    fs::write(&other, "0\n").unwrap();
    fs::write(&preview_f, "p0\n").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    open_file(&mut app, "a.rs");
    assert!(until(&mut app, |a| !a.busy()));
    let Some(mut w) = crate::watch::Watcher::new() else {
        let _ = (app.git.quit(), fs::remove_dir_all(&root));
        return;
    };
    let sync_end = Instant::now() + Duration::from_secs(2);
    while !(w.sync([root.clone()]) && w.fully_watched()) {
        assert!(Instant::now() < sync_end, "watch sync failed to settle for {root:?}");
        std::thread::sleep(Duration::from_millis(10));
    }

    // Rapid IN_MODIFY / IN_CLOSE_WRITE spam on an unrelated sibling file must NOT trigger a folder re-list.
    for i in 1..=20 {
        fs::write(&other, format!("line {i}\n")).unwrap();
    }
    let hit = w.drain();
    assert!(hit.dirs.is_empty(), "content-only writes must not put folder in hit.dirs: {:?}", hit.dirs);
    assert_eq!(hit.files, vec![other.clone()], "deduped content-only file path");
    app.refresh_watched_hit(&hit.dirs, &hit.files, &|| false);
    assert!(!app.tree.busy(), "content-only watch hit must not queue a folder re-list");
    assert!(app.git_debounce_pending(), "content-only watch hit schedules debounced git refresh");

    // Modifying the open file reloads it without queueing any folder re-list.
    let doc_path = root.join("a.rs");
    fs::write(&doc_path, "fn main() { /* updated */ }\n").unwrap();
    let hit = w.drain();
    assert!(hit.dirs.is_empty() && hit.files == vec![doc_path.clone()]);
    app.refresh_watched_hit(&hit.dirs, &hit.files, &|| false);
    assert!(!app.tree.busy(), "open-doc modify must not queue a folder re-list");
    assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.buf.text().contains("updated"))));

    // Previewing `preview.txt`: writes to `other.log` do not reload `preview.txt`, while writes to `preview.txt` do.
    app.focus = Focus::Tree;
    pick(&mut app, "preview.txt");
    assert!(until(&mut app, |a| a.view.as_ref().is_some_and(|v| v.path == preview_f && !a.busy())));
    fs::write(&other, "unrelated\n").unwrap();
    let hit = w.drain();
    assert!(hit.dirs.is_empty() && hit.files == vec![other.clone()]);
    app.refresh_watched_hit(&hit.dirs, &hit.files, &|| false);
    assert!(!app.tree.busy() && !app.view_busy(), "sibling write leaves preview idle");

    fs::write(&preview_f, "p-fresh\n").unwrap();
    let hit = w.drain();
    assert!(hit.dirs.is_empty() && hit.files == vec![preview_f.clone()]);
    app.refresh_watched_hit(&hit.dirs, &hit.files, &|| false);
    assert!(!app.tree.busy(), "preview content modify must not queue a folder re-list");
    assert!(until(&mut app, |a| matches!(
        a.view.as_ref().map(|v| &v.content),
        Some(Content::Text { lines, .. }) if lines.iter().any(|l| l.contains("p-fresh"))
    )));

    // Structural file creation goes to `hit.dirs` and lands asynchronously via `poll()`.
    let created = root.join("created.txt");
    fs::write(&created, "hello\n").unwrap();
    let hit = w.drain();
    assert!(hit.dirs.contains(&root), "structural create must appear in hit.dirs");
    app.refresh_watched_hit(&hit.dirs, &hit.files, &|| false);
    assert!(until(&mut app, |a| names(&a.tree).contains(&"created.txt")));

    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn multibyte_filter_bitmask_matches_ascii_and_unicode_identically() {
    let root = fixture("filter-bitmask");
    for name in ["alpha.rs", "alphabet.txt", "beta_gamma.rs", "aa_double.txt", "Café_Note.md", "Übung.txt", "αβγ.rs"]
    {
        fs::write(root.join(name), "x\n").unwrap();
    }
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    app.tree.select_root();
    for (query, expected) in [
        ("a", vec!["A", "a.rs", "alpha.rs", "alphabet.txt", "beta_gamma.rs", "aa_double.txt", "Café_Note.md"]),
        ("alp", vec!["alpha.rs", "alphabet.txt"]),
        ("aa", vec!["aa_double.txt"]),
        ("al*rs", vec!["alpha.rs"]),
        ("café", vec!["Café_Note.md"]),
        ("CAFÉ", vec!["Café_Note.md"]),
        ("üb", vec!["Übung.txt"]),
        ("αβ", vec!["αβγ.rs"]),
        ("zzz_none", vec![]),
    ] {
        app.tree.set_filter(query.into());
        assert!(until(&mut app, |a| !a.tree.busy()));
        let got: Vec<&str> = names(&app.tree);
        for want in &expected {
            assert!(got.contains(want), "query {query:?} missing {want:?} in {got:?}");
        }
        assert_eq!(got.len(), expected.len(), "query {query:?} unexpected extra rows: {got:?} vs {expected:?}");
    }
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[cfg(feature = "extras")]
#[test]
fn syntax_caps_overlong_lines_at_64kib() {
    let huge_json = format!("[{}]", "\"a\":1,".repeat(12_000));
    assert!(huge_json.len() > 65_536);
    let json_lines = vec!["{\"k\": 1}".to_string(), huge_json, "{\"ok\": true}".to_string()];
    let mut js = Syntax::new(Path::new("big.json"));
    assert!(!js.tokens(&json_lines, 0).is_empty());
    assert!(js.tokens(&json_lines, 1).is_empty(), "over-64KiB JSON line must return empty tokens");
    assert!(!js.tokens(&json_lines, 2).is_empty(), "short line after overlong JSON line still highlights");

    let huge_rs = format!("let x = \"{}\";", "a".repeat(70_000));
    let rs_lines = vec!["fn f() {".to_string(), huge_rs, "return 1;".to_string()];
    let mut rs = Syntax::new(Path::new("big.rs"));
    assert!(!rs.tokens(&rs_lines, 0).is_empty());
    assert!(rs.tokens(&rs_lines, 1).is_empty(), "over-64KiB Rust line must return empty tokens");
    assert!(!rs.tokens(&rs_lines, 2).is_empty(), "short line after overlong Rust line still highlights");
}

#[test]
fn human_u64_exact_parity_and_edges() {
    fn ref_u128(size: u64) -> String {
        let (unit, name) = match size {
            0..1024 => return format!("{size} B"),
            1024..1_048_576 => (1024u128, "KB"),
            _ => (1_048_576u128, "MB"),
        };
        let (q, r) = (u128::from(size) * 10 / unit, u128::from(size) * 10 % unit);
        let t = q + u128::from(2 * r > unit || (2 * r == unit && q % 2 == 1));
        format!("{}.{} {name}", t / 10, t % 10)
    }
    let samples = [
        0,
        1,
        1023,
        1024,
        1075,
        1076,
        1126,
        1127,
        1536,
        1587,
        2047,
        2048,
        1_048_575,
        1_048_576,
        1_048_576 + 52_428,
        1_048_576 + 52_429,
        1_048_576 + 157_286,
        1_048_576 + 157_287,
        1_048_576 * 10 + 996_147,
        u64::MAX / 2,
        u64::MAX - 1,
        u64::MAX,
    ];
    for s in samples {
        assert_eq!(crate::preview::human(s), ref_u128(s), "mismatch at {s}");
    }
    // Sweep every remainder class across one KB and carry boundary.
    for s in 1024..=2100 {
        assert_eq!(crate::preview::human(s), ref_u128(s), "KB sweep mismatch at {s}");
    }
}

#[test]
fn ux_polish_indent_copy_find_and_hints() {
    // Empty initial status row shows dim starter hint on a folder selection.
    let root = fs::canonicalize(fixture("ux-polish-set")).unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    let t = draw_at(&mut app, 100, 10);
    let bottom = screen_row(&t, 9);
    assert!(bottom.contains("F1 keys · Ctrl-S save · Ctrl-Q quit"), "U2 starter hint missing: {bottom:?}");

    // Responsive default tree width min(30, cols * 2 / 5) until divider dragged.
    app.size = (50, 20);
    assert_eq!(app.tree_w(), 20, "U8 narrow terminal uses 2/5 width");
    app.size = (80, 20);
    assert_eq!(app.tree_w(), 30, "U8 normal terminal caps at 30");
    // Drag divider at col 30 to col 22: locks custom width across resize.
    #[cfg(feature = "extras")]
    {
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 30,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        app.mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: 22,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        app.mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 22,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.tree_w(), 22);
        app.size = (100, 20);
        assert_eq!(app.tree_w(), 22, "U8 custom dragged width stays locked after resize");
    }

    // In-place rename reports `<old> renamed to <new>` in Tone::Named.
    pick(&mut app, "z.toml");
    press(&mut app, KeyCode::F(2));
    press(&mut app, KeyCode::Home);
    type_text(&mut app, "my_");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.msg, Some(("z.toml renamed to my_z.toml".into(), Tone::Named(6))), "U3 rename notice");

    // Enter preserves leading spaces/tabs as one undoable edit. Ctrl-Shift-Z redoes.
    fs::write(root.join("indent.rs"), "    let a = 1;\n\tlet b = 2;\n").unwrap();
    app.tree.refresh();
    assert!(until(&mut app, |a| !a.busy()));
    open_file(&mut app, "indent.rs");
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.doc.as_ref().unwrap().buf.lines[1], "    ", "U4 space indent preserved");
    assert_eq!(cur(&app), Pos::new(1, 4));
    // Single Ctrl-Z removes both newline and auto-indent; Ctrl-Shift-Z redoes it!
    ctrl(&mut app, 'z');
    assert_eq!(app.doc.as_ref().unwrap().buf.lines.len(), 2, "U4 single undo step");
    app.key(KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::CONTROL | KeyModifiers::SHIFT));
    assert_eq!(app.doc.as_ref().unwrap().buf.lines.len(), 3, "U7 Ctrl-Shift-Z redoes");
    assert_eq!(app.doc.as_ref().unwrap().buf.lines[1], "    ");
    // Tab indent preserved too, and paste does not pass through Enter auto-indent.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.doc.as_ref().unwrap().buf.lines[3], "\t", "U4 tab indent preserved");
    app.paste("raw\nline");
    assert_eq!(app.doc.as_ref().unwrap().buf.lines[4], "line", "U4 paste untouched");

    // Failed save leaves lasting red `not saved` span even after next keypress clears `app.msg`,
    // and clears once a subsequent save succeeds.
    use std::os::unix::fs::PermissionsExt;
    let ro_dir = root.join("ro");
    let ro_file = ro_dir.join("locked.txt");
    fs::create_dir(&ro_dir).unwrap();
    fs::write(&ro_file, "v0\n").unwrap();
    let mut app_ro = App::new_at(root.clone(), Some((ro_file.clone(), None)));
    assert!(until(&mut app_ro, |a| a.doc.is_some() && !a.busy()));
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();
    type_text(&mut app_ro, "edit");
    ctrl(&mut app_ro, 's');
    assert!(until(&mut app_ro, |a| !a.busy()));
    assert!(app_ro.doc.as_ref().unwrap().save_failed, "U1 save_failed set on save error");
    // Next keypress clears transient error message, yet red `not saved` persists in status bar.
    press(&mut app_ro, KeyCode::Right);
    assert!(app_ro.msg.is_none());
    let t_fail = draw_at(&mut app_ro, 120, 10);
    let st_fail = screen_row(&t_fail, 9);
    assert!(st_fail.contains("not saved"), "U1 lasting `not saved` missing after keypress: {st_fail:?}");
    let col_ns = st_fail.find("not saved").unwrap() as u16;
    assert_eq!(t_fail.backend().buffer()[(col_ns, 9)].fg, crate::ui::RED, "U1 `not saved` must be red");
    // Restore write permission on parent dir (leaving file ctime unchanged) and save cleanly -> `not saved` clears.
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).unwrap();
    ctrl(&mut app_ro, 's');
    assert!(until(&mut app_ro, |a| !a.busy()));
    assert!(!app_ro.doc.as_ref().unwrap().save_failed, "U1 save_failed cleared after good save");
    let t_ok = draw_at(&mut app_ro, 120, 10);
    assert!(!screen_row(&t_ok, 9).contains("not saved"));

    // EXDEV error maps to plain English without raw os error 18.
    let exdev = crate::trash::format_move_err(std::io::Error::from_raw_os_error(libc::EXDEV));
    assert!(
        exdev.to_string().contains("across file systems") && !exdev.to_string().contains("os error 18"),
        "U5 plain-English EXDEV: {exdev}"
    );

    // All four read-only preview notes include `· Alt-O: external` when `desktop` is enabled.
    fs::write(root.join("longline.txt"), "x".repeat(70_000)).unwrap();
    let expected = if cfg!(feature = "desktop") { "· Alt-O: external" } else { "longer than 64 KB" };
    assert!(matches!(
        preview::load(&root.join("longline.txt"), PREVIEW_BYTES),
        Content::Note(ref s) if s.contains(expected)
    ));

    let _ = (app.git.quit(), app_ro.git.quit(), fs::remove_dir_all(&root));
}

#[cfg(all(feature = "watch", feature = "extras"))]
#[test]
fn f8_unfocused_follow_and_d_conflict_reload() {
    let root = fs::canonicalize(fixture("f8-conflict-reload")).unwrap();
    let log = root.join("tail.log");
    fs::write(&log, "line1\n").unwrap();
    let mut app = App::new_at(root.clone(), Some((log.clone(), None)));
    assert!(until(&mut app, |a| a.doc.is_some() && !a.busy()));

    // Unfocused idle drops watch fd when F8 follow is OFF, keeps it when F8 follow is ON.
    let Some(mut w) = crate::watch::Watcher::new() else {
        let _ = (app.git.quit(), fs::remove_dir_all(&root));
        return;
    };
    let sync_end = Instant::now() + Duration::from_secs(2);
    while !(w.sync([root.clone()]) && w.fully_watched()) {
        assert!(Instant::now() < sync_end, "watch sync failed to settle for {root:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!app.following());
    assert_eq!(crate::watch_fd_for(Some(&w), &app, false), None, "unfocused without F8 keeps 0 wakeups");
    assert!(crate::watch_fd_for(Some(&w), &app, true).is_some(), "focused polls inotify");
    press(&mut app, KeyCode::F(8));
    assert!(app.following());
    assert!(crate::watch_fd_for(Some(&w), &app, false).is_some(), "unfocused F8 follow keeps inotify fd");
    // Append while unfocused and run production `reconcile(..., focused = false,...)` -> reloads and jumps to end.
    fs::write(&log, "line1\nline2\nline3\n").unwrap();
    let (mut watcher, mut held, mut resync, mut last_tick) = (Some(w), None, false, Instant::now());
    crate::reconcile(&mut watcher, &mut app, true, false, &mut held, &mut resync, &mut last_tick);
    assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.buf.lines.len() >= 3)));
    assert_eq!(app.doc.as_ref().unwrap().buf.lines[2], "line3");
    assert_eq!(cur(&app).line, 2, "F8 follow moved cursor to end while unfocused");

    // `D` in changed-on-disk Overwrite prompt discards edits and reloads disk contents.
    type_text(&mut app, "unsaved-local");
    assert!(app.doc.as_ref().unwrap().buf.dirty());
    fs::write(&log, "disk-replacement\n").unwrap();
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| matches!(a.prompt, Some(Prompt::Overwrite(..)))));
    let t = draw_at(&mut app, 120, 10);
    assert!(screen_row(&t, 9).contains("D reload"), "Overwrite prompt shows D reload");
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert!(until(&mut app, |a| !a.busy() && a.doc.as_ref().is_some_and(|d| d.buf.text() == "disk-replacement\n")));
    assert!(!app.doc.as_ref().unwrap().buf.dirty());
    assert!(!app.doc.as_ref().unwrap().changed);
    assert!(app.prompt.is_none());

    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn read_at_and_reload_fail_closed_on_replaced_and_unchecked() {
    let base = fs::canonicalize(fixture("reload-fail-closed")).unwrap();
    let root = base.join("root");
    let moved = base.join("moved");
    fs::create_dir(&root).unwrap();
    let file = root.join("a.txt");
    fs::write(&file, "orig\n").unwrap();

    // 1. Direct `read_at` refuses `Unchecked` (injected EIO) without returning file bytes.
    let pin = match crate::app::pin_dir(&root, None, false, None) {
        crate::app::ResolveDir::Ok(p) => p,
        _ => panic!("pin_dir failed"),
    };
    crate::app::FAIL_BOUNDARY_CHECK_ONCE.lock().unwrap().push((root.clone(), libc::EIO));
    let (k_out, b_rep, res) = crate::app::read_at_for_test(&file, Some(&pin));
    assert!((k_out, b_rep) == (true, false) && res.is_err(), "Unchecked must fail closed: {res:?}");

    // 2. Live clean-buffer reload refuses `Unchecked` without replacing editor bytes.
    let mut app = App::new_at(root.clone(), Some((file.clone(), None)));
    assert!(until(&mut app, |a| a.doc.is_some() && !a.busy()));
    assert_eq!(app.doc.as_ref().unwrap().buf.text(), "orig\n");
    fs::write(&file, "unchecked-secret\n").unwrap();
    {
        let mut q = crate::app::FAIL_BOUNDARY_CHECK_ONCE.lock().unwrap();
        q.push((root.clone(), libc::EIO));
        q.push((root.clone(), libc::EIO));
    }
    app.tick();
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.doc.as_ref().unwrap().buf.text(), "orig\n", "Unchecked reload must not read bytes");
    assert!(app.doc.as_ref().unwrap().changed);
    assert!(app.msg.as_ref().is_some_and(|(m, t)| m.contains("cannot verify folder boundary") && *t == Tone::Bad));

    // 3. Direct `read_at` AND live clean-buffer reload refuse `Replaced` without reading bytes (even on later edits).
    let mut app2 = App::new_at(root.clone(), Some((file.clone(), None)));
    assert!(until(&mut app2, |a| a.doc.is_some() && !a.busy()));
    assert_eq!(app2.doc.as_ref().unwrap().buf.text(), "unchecked-secret\n");
    let pin2 = app2.root_pin_for_test().unwrap();
    fs::rename(&root, &moved).unwrap();
    fs::create_dir(&root).unwrap();
    fs::write(&file, "replaced-secret-1\n").unwrap();

    let (k_out, b_rep, res) = crate::app::read_at_for_test(&file, Some(&pin2));
    assert!((k_out, b_rep) == (true, true) && res.is_err(), "Replaced read_at must fail closed: {res:?}");

    app2.tick();
    assert!(until(&mut app2, |a| !a.busy()));
    assert_eq!(
        app2.doc.as_ref().unwrap().buf.text(),
        "unchecked-secret\n",
        "clean-buffer reload on Replaced boundary must not display new bytes"
    );
    assert!(app2.doc.as_ref().unwrap().changed);

    // Subsequent edit after boundary became rejected must STILL fail closed without reading bytes.
    fs::write(&file, "replaced-secret-2-longer\n").unwrap();
    app2.tick();
    assert!(until(&mut app2, |a| !a.busy()));
    assert_eq!(
        app2.doc.as_ref().unwrap().buf.text(),
        "unchecked-secret\n",
        "rejected boundary must stay fail-closed on later reloads"
    );

    let _ = (app.git.quit(), app2.git.quit(), fs::remove_dir_all(&base));
}

#[test]
fn tree_rows_never_follow_a_directory_symlink_that_was_not_opened() {
    let base = fs::canonicalize(fixture("tree-no-symlink")).unwrap();
    let root = base.join("root");
    let outside = base.join("outside");
    fs::create_dir_all(outside.join("secret_external_child")).unwrap();
    fs::create_dir_all(root.join("real_a/real_b")).unwrap();
    fs::create_dir_all(root.join("link_dir")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("ext_link")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("link_dir/nested_link")).unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    assert_eq!(names(&app.tree), ["ext_link", "link_dir", "real_a"], "each folder and link has its own row");
    // Open the plain folders down to the nested link: each shows on its own row, and no link is followed.
    for dir in [root.join("real_a"), root.join("link_dir")] {
        let i = app.tree.row_index(&dir).unwrap();
        app.tree.open(i);
        assert!(until(&mut app, |a| !a.tree.busy()));
    }
    let listed = names(&app.tree);
    assert_eq!(listed, ["ext_link", "link_dir", "nested_link", "real_a", "real_b"], "{listed:?}");
    assert!(
        !listed.iter().any(|n| n.contains("secret_external_child")),
        "external target child name must NEVER leak into tree rows: {listed:?}"
    );
    assert!(
        !app.tree.rows.iter().any(|r| r.path().to_string_lossy().contains("secret_external_child")),
        "external target child path must NEVER appear in tree rows"
    );

    let _ = (app.git.quit(), fs::remove_dir_all(&base));
}

#[test]
fn save_conflict_recovery_rechecks_beneath() {
    let base = fs::canonicalize(fixture("conflict-recheck")).unwrap();
    let root = base.join("root");
    let outside = base.join("outside");
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let file = sub.join("a.txt");
    fs::write(&file, "orig\n").unwrap();

    let mut app = App::new_at(root.clone(), Some((file.clone(), None)));
    assert!(until(&mut app, |a| a.doc.is_some() && !a.busy()));
    let after_gate = sub.join(".frn-after");
    hold(&after_gate);
    let _ua = Unhold(after_gate.clone());
    type_text(&mut app, "NEW ");
    ctrl(&mut app, 's');
    assert!(r11_wait_held(&after_gate), "save must pause at .frn-after right after RENAME_EXCHANGE");

    // Mutate the swapped-out temp file so the post-swap `after` check sees a conflict (`!clean`), then move `sub`
    // outside the pinned root before conflict recovery renames it to `.frn-conflict-1`.
    let tmp = staged(&sub).pop().expect("the private folder must hold the old file after RENAME_EXCHANGE");
    fs::write(sub.join(&tmp), "external-write-during-save\n").unwrap();
    let escaped = outside.join("escaped-sub");
    fs::rename(&sub, &escaped).unwrap();
    release(&after_gate);
    assert!(until(&mut app, |a| !a.busy()));

    assert!(
        !escaped.join("a.txt.frn-conflict-1").exists(),
        "conflict recovery rename must abort when parent moved outside pinned root"
    );
    let retained = escaped.join(&tmp);
    assert!(retained.exists(), "existing temp file name must be retained when recovery aborts");
    assert_eq!(fs::read_to_string(&retained).unwrap(), "external-write-during-save\n");

    let _ = (app.git.quit(), fs::remove_dir_all(&base));
}

#[cfg(feature = "git")]
#[test]
fn open_alt_d_refreshes_already_modified_file() {
    let root = fixture("alt-d-refresh");
    within(&spawned(move || {
        let Some(root) = g1_repo(root) else { return };
        let f = root.join("a.rs");
        fs::write(&f, "fn main() {}\n// first-edit\n").unwrap();
        let mut app = App::new_at(root.clone(), Some((f.clone(), None)));
        g2a_until(&mut app, |a| a.doc.is_some() && a.git.settled);
        app.key(G2B_ALT_D);
        g2a_until(&mut app, |a| g2b_view(a).1.contains("+// first-edit"));
        let pubs_before = app.git.pubs;

        // Edit the already-`M` file again on disk (status mark remains `M` -> `M`) and run a base git poll.
        fs::write(&f, "fn main() {}\n// second-edit\n").unwrap();
        app.git.start(&root);
        g2a_until(&mut app, |a| g2b_view(a).1.contains("+// second-edit"));
        assert_eq!(app.git.pubs, pubs_before, "S9: HEAD/state-change pubs stays unchanged on M->M poll");

        // Closing Alt-D and running an unchanged poll still backs off idle interval to GIT_IDLE (60s).
        press(&mut app, KeyCode::Esc);
        assert!(app.diff.is_none());
        app.git.start(&root);
        g2a_until(&mut app, |a| !a.git.busy());
        assert_eq!(app.git_interval(), crate::app::GIT_IDLE, "S9 idle backoff preserved");
    }));
}

#[cfg(all(feature = "watch", feature = "extras"))]
#[test]
fn hardlink_alias_write_reloads_and_follows() {
    use std::io::Write;
    let root = fs::canonicalize(fixture("hardlink-follow")).unwrap();
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    fs::write(&a, "line1\n").unwrap();
    fs::hard_link(&a, &b).unwrap();

    let Some(mut w) = crate::watch::Watcher::new() else {
        let _ = fs::remove_dir_all(&root);
        return;
    };
    let sync_end = Instant::now() + Duration::from_secs(2);
    while !(w.sync([root.clone()]) && w.fully_watched()) {
        assert!(Instant::now() < sync_end, "watch sync failed to settle for {root:?}");
        std::thread::sleep(Duration::from_millis(10));
    }

    let mut app = App::new_at(root.clone(), Some((a.clone(), None)));
    assert!(until(&mut app, |x| x.doc.is_some() && !x.busy()));
    press(&mut app, KeyCode::F(8));
    assert!(app.following());

    // Append through the hardlink alias `b.txt` while `a.txt` is open with F8 follow.
    writeln!(fs::OpenOptions::new().append(true).open(&b).unwrap(), "via-hardlink-alias").unwrap();
    let hit = w.drain();
    assert!(
        hit.dirs.is_empty() && hit.files == vec![b.clone()],
        "unexpected watch hit: dirs={:?} files={:?}",
        hit.dirs,
        hit.files
    );
    app.refresh_watched_hit(&hit.dirs, &hit.files, &|| false);
    assert!(!app.tree.busy(), "hardlink content hit must not trigger folder re-list");
    assert!(
        until(&mut app, |x| x.doc.as_ref().is_some_and(|d| d.buf.text().contains("via-hardlink-alias"))),
        "write through hardlink alias must reload open file"
    );
    assert_eq!(cur(&app), app.doc.as_ref().unwrap().buf.end(), "F8 follow stays at end");

    // Live preview of hardlinked `b.txt` (distinct from open `a.txt`) also refreshes when written via alias `a.txt`.
    app.focus = Focus::Tree;
    pick(&mut app, "b.txt");
    assert!(until(&mut app, |x| x.view.as_ref().is_some_and(|v| v.path == b && !x.view_busy())));
    writeln!(fs::OpenOptions::new().append(true).open(&a).unwrap(), "preview-hardlink-update").unwrap();
    let hit = w.drain();
    assert!(hit.dirs.is_empty() && hit.files == vec![a.clone()]);
    app.refresh_watched_hit(&hit.dirs, &hit.files, &|| false);
    assert!(
        until(&mut app, |x| matches!(
            x.view.as_ref().map(|v| &v.content),
            Some(Content::Text { lines, .. }) if lines.iter().any(|l| l.contains("preview-hardlink-update"))
        )),
        "write through hardlink alias must refresh live preview"
    );

    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[cfg(all(feature = "watch", feature = "git", feature = "extras"))]
#[test]
fn unfocused_follow_fallback_and_partial_watch_git_debounce() {
    let root = fs::canonicalize(fixture("unfocused-debounce")).unwrap();
    let log = root.join("tail.log");
    fs::write(&log, "first\n").unwrap();
    let mut app = App::new_at(root.clone(), Some((log.clone(), None)));
    g1_until(&mut app, |a| a.doc.is_some() && !a.busy() && !a.git.busy());

    let now = Instant::now();
    // Unfocused without F8 follow -> None (0 wakeups).
    assert_eq!(crate::loop_wait(false, false, false, &app, now, now), None);
    assert_eq!(crate::loop_wait(false, false, true, &app, now, now), None);

    // Enable F8 follow.
    press(&mut app, KeyCode::F(8));
    assert!(app.following());

    // Unfocused with F8 follow + fully watched -> None (inotify wakes it, 0 timer wakeups);
    //       unfocused with F8 follow + watch failed/incomplete -> bounded by TICK (<= 1s) and fallback tick reloads.
    assert_eq!(crate::loop_wait(false, true, true, &app, now, now), None);
    let fallback_wait = crate::loop_wait(false, true, false, &app, now, now);
    assert!(
        fallback_wait.is_some_and(|d| d <= crate::TICK),
        "unfocused follow without watches must keep fallback timer: {fallback_wait:?}"
    );
    fs::write(&log, "first\nsecond-without-inotify\n").unwrap();
    let (mut watcher, mut held, mut resync, mut last_tick) = (None, None, false, now - crate::TICK);
    crate::reconcile(&mut watcher, &mut app, false, false, &mut held, &mut resync, &mut last_tick);
    assert!(
        until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.buf.text().contains("second-without-inotify"))),
        "unfocused F8 follow fallback must reload even when watcher is None"
    );
    assert!(resync, "unfocused follow fallback must also schedule watch retry");

    // Partial watch coverage (`fully_watched == false`) MUST still honor pending 300 ms `git_debounce`.
    app.refresh_watched_hit(&[], std::slice::from_ref(&log), &|| false);
    assert!(app.git_debounce_pending());
    let now2 = Instant::now();
    let partial_wait = crate::loop_wait(true, false, false, &app, now2, now2);
    assert!(
        partial_wait.is_some_and(|d| d <= Duration::from_millis(350)),
        "partial watch wait must honor 300 ms git_debounce, got {partial_wait:?}"
    );
    // Unfocused F8 with watches working must NOT spin on pending git_debounce.
    assert_eq!(
        crate::loop_wait(false, true, true, &app, now2, now2 + Duration::from_secs(1)),
        None,
        "unfocused watched follow must stay 0-wakeup even if git_debounce elapsed"
    );
    // Once 300 ms passes while focused with partial watches (`last_tick` fresh < TICK), `reconcile` fires git_run().
    std::thread::sleep(Duration::from_millis(320));
    let (mut watcher2, mut held2, mut resync2, mut fresh_tick) = (None, None, false, Instant::now());
    crate::reconcile(&mut watcher2, &mut app, false, true, &mut held2, &mut resync2, &mut fresh_tick);
    assert!(!app.git_debounce_pending(), "debounced git refresh must fire under partial watch coverage");

    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[test]
fn pending_root_pin_and_transient_reload_recovery() {
    let base = fs::canonicalize(fixture("pending-pin-reload")).unwrap();
    let root = base.join("root");
    let moved = base.join("moved");
    fs::create_dir(&root).unwrap();
    let file = root.join("a.txt");
    fs::write(&file, "v1\n").unwrap();

    // 1. direct `read_at` with `boundary = None` MUST fail closed and never read file bytes.
    let (k_out, b_rep, res) = crate::app::read_at_for_test(&file, None);
    assert!((k_out, b_rep) == (true, false) && res.is_err(), "read_at(None) must fail closed: {res:?}");

    // 2. when `root_pin` is pending (`None`, `!root_rejected`, e.g. right after Alt-Up), opening a file
    //    must verify containment first: fails closed if root was replaced by a symlink, and resolves + pins when valid.
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    app.clear_root_pin_for_test();
    assert!(app.root_pin_for_test().is_none());
    // Replace root with symlink while `root_pin` is pending and `root_no_symlinks` is true (as after Alt-Up).
    fs::rename(&root, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &root).unwrap();
    pick(&mut app, "a.txt");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.doc.is_none(), "open with pending pin over symlinked root must NOT read file bytes");
    assert!(app.msg.as_ref().is_some_and(|(_, t)| *t == Tone::Bad), "refusal error shown: {:?}", app.msg);
    // Restore real root and verify pending pin resolves cleanly on open and populates `root_pin`.
    fs::remove_file(&root).unwrap();
    fs::rename(&moved, &root).unwrap();
    let mut app2 = App::new(root.clone());
    assert!(until(&mut app2, |a| !a.busy()));
    app2.clear_root_pin_for_test();
    assert!(app2.root_pin_for_test().is_none());
    open_file(&mut app2, "a.txt");
    assert_eq!(app2.doc.as_ref().unwrap().buf.text(), "v1\n");
    assert!(app2.root_pin_for_test().is_some(), "open resolved and cached pending root_pin");

    // 3. transient `Unchecked` error during clean-buffer reload must NOT stamp `doc.seen`, so once
    //    containment recovers, the very next check automatically reloads the disk revision without another edit.
    fs::write(&file, "v2-after-recovery\n").unwrap();
    {
        let mut q = crate::app::FAIL_BOUNDARY_CHECK_ONCE.lock().unwrap();
        q.push((root.clone(), libc::EIO));
        q.push((root.clone(), libc::EIO));
    }
    app2.tick();
    assert!(until(&mut app2, |a| !a.busy()));
    assert_eq!(app2.doc.as_ref().unwrap().buf.text(), "v1\n", "transient EIO must not read bytes");
    assert!(app2.doc.as_ref().unwrap().changed);
    // No further disk writes: now that EIO is cleared, the next tick MUST reload `v2-after-recovery\n`.
    app2.tick();
    assert!(until(&mut app2, |a| !a.busy()));
    assert_eq!(
        app2.doc.as_ref().unwrap().buf.text(),
        "v2-after-recovery\n",
        "clean buffer must automatically reload once transient containment error clears"
    );
    assert!(!app2.doc.as_ref().unwrap().changed);

    let _ = (app.git.quit(), app2.git.quit(), fs::remove_dir_all(&base));
}

#[test]
fn expanded_dir_swapped_for_symlink_refuses_and_collapses() {
    let base = fs::canonicalize(fixture("expanded-swap-link")).unwrap();
    let root = base.join("root");
    let outside = base.join("outside");
    let outside_nested = base.join("outside-nested");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::create_dir_all(root.join("sub2")).unwrap();
    fs::create_dir_all(root.join("parent/child")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(outside_nested.join("child")).unwrap();
    fs::write(root.join("sub/inside.txt"), "ok\n").unwrap();
    fs::write(root.join("sub2/inside2.txt"), "ok2\n").unwrap();
    fs::write(root.join("parent/child/ok.txt"), "ok3\n").unwrap();
    fs::write(outside.join("secret_from_outside.txt"), "secret\n").unwrap();
    fs::write(outside_nested.join("child/deep_secret.txt"), "deep-secret\n").unwrap();

    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    // Expand `sub`, `sub2`, and `parent` -> `parent/child`.
    for dir in [root.join("sub"), root.join("sub2"), root.join("parent"), root.join("parent/child")] {
        let idx = app.tree.row_index(&dir).expect("dir row listed");
        app.tree.open(idx);
        assert!(until(&mut app, |a| !a.tree.busy()));
    }
    assert!(names(&app.tree).contains(&"inside.txt"));
    assert!(names(&app.tree).contains(&"inside2.txt"));
    assert!(names(&app.tree).contains(&"ok.txt"));

    // Order 1: swap expanded `sub` for symlink to `outside`, refresh `sub` directly (simulating inotify on child).
    let sub = root.join("sub");
    fs::remove_dir_all(&sub).unwrap();
    std::os::unix::fs::symlink(&outside, &sub).unwrap();
    app.tree.refresh_dirs(std::slice::from_ref(&sub));
    assert!(until(&mut app, |a| !a.tree.busy()));
    let listed = names(&app.tree);
    assert!(
        !listed.iter().any(|n| n.contains("secret_from_outside")),
        "Order 1: refreshing symlink-replaced expanded dir must never list outside target: {listed:?}"
    );
    assert!(!listed.contains(&"inside.txt"), "Order 1: replaced dir must collapse");

    // Order 2: swap expanded `sub2` for symlink to `outside`, run full periodic `app.tick()` (parent + child).
    let sub2 = root.join("sub2");
    std::thread::sleep(Duration::from_millis(15));
    fs::remove_dir_all(&sub2).unwrap();
    std::os::unix::fs::symlink(&outside, &sub2).unwrap();
    app.tick();
    assert!(until(&mut app, |a| !a.tree.busy()));
    let listed = names(&app.tree);
    assert!(
        !listed.iter().any(|n| n.contains("secret_from_outside")),
        "Order 2: periodic refresh after dir->symlink swap must never list outside target: {listed:?}"
    );
    assert!(!listed.contains(&"inside2.txt"), "Order 2: replaced dir must collapse");

    // Order 3: swap intermediate `parent` for symlink to `outside_nested`, refresh nested `parent/child`.
    let parent = root.join("parent");
    let child = parent.join("child");
    fs::remove_dir_all(&parent).unwrap();
    std::os::unix::fs::symlink(&outside_nested, &parent).unwrap();
    app.tree.refresh_dirs(std::slice::from_ref(&child));
    assert!(until(&mut app, |a| !a.tree.busy()));
    let listed = names(&app.tree);
    assert!(
        !listed.iter().any(|n| n.contains("deep_secret")),
        "Order 3: refreshing nested dir through symlink-replaced parent must never list outside: {listed:?}"
    );

    let _ = (app.git.quit(), fs::remove_dir_all(&base));
}

#[cfg(all(feature = "watch", feature = "extras"))]
#[test]
fn cross_dir_hardlink_unfocused_f8_follow_polls() {
    use std::io::Write;
    let base = fs::canonicalize(fixture("hardlink-unfocused")).unwrap();
    let root = base.join("watched");
    let unwatched = base.join("unwatched");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&unwatched).unwrap();
    let single = root.join("single.txt");
    let linked = root.join("linked.txt");
    let alias = unwatched.join("alias.txt");
    fs::write(&single, "s0\n").unwrap();
    fs::write(&linked, "h0\n").unwrap();
    fs::hard_link(&linked, &alias).unwrap();

    // 1. Single-link watched file with F8 follow stays strictly 0-wakeup while unfocused.
    let mut app_single = App::new_at(root.clone(), Some((single.clone(), None)));
    #[cfg(feature = "git")]
    g1_until(&mut app_single, |a| a.doc.is_some() && !a.busy() && !a.git.busy());
    #[cfg(not(feature = "git"))]
    assert!(until(&mut app_single, |a| a.doc.is_some() && !a.busy()));
    press(&mut app_single, KeyCode::F(8));
    assert!(app_single.following() && !app_single.follow_needs_poll());
    let now = Instant::now();
    assert_eq!(
        crate::loop_wait(false, true, true, &app_single, now, now),
        None,
        "single-link watched F8 follow must keep 0-wakeup unfocused idle"
    );

    // 2. Hardlinked file (`links > 1`) with F8 follow keeps 1s TICK fallback active even when `root` is fully watched,
    //    so appends through an unwatched directory's hardlink still reload and follow while unfocused.
    let Some(mut w) = crate::watch::Watcher::new() else {
        let _ = (app_single.git.quit(), fs::remove_dir_all(&base));
        return;
    };
    let sync_end = Instant::now() + Duration::from_secs(2);
    while !(w.sync([root.clone()]) && w.fully_watched()) {
        assert!(Instant::now() < sync_end, "watch sync failed to settle for {root:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut app = App::new_at(root.clone(), Some((linked.clone(), None)));
    #[cfg(feature = "git")]
    g1_until(&mut app, |a| a.doc.is_some() && !a.busy() && !a.git.busy());
    #[cfg(not(feature = "git"))]
    assert!(until(&mut app, |a| a.doc.is_some() && !a.busy()));
    press(&mut app, KeyCode::F(8));
    assert!(app.following() && app.follow_needs_poll(), "hardlinked F8 doc must request unfocused poll");
    let wait = crate::loop_wait(false, true, true, &app, now, now);
    assert!(
        wait.is_some_and(|d| d <= crate::TICK),
        "unfocused hardlink F8 follow must keep 1s fallback timer: {wait:?}"
    );

    // Append through the unwatched directory's hardlink alias: inotify on `root` sees nothing!
    writeln!(fs::OpenOptions::new().append(true).open(&alias).unwrap(), "from-unwatched-hardlink").unwrap();
    let hit = w.drain();
    assert!(hit.dirs.is_empty() && hit.files.is_empty(), "unwatched alias write emits no inotify on watched root");

    // Unfocused reconcile on TICK expiry checks the open hardlinked doc and reloads + follows to end!
    let (mut watcher, mut held, mut resync, mut last_tick) = (Some(w), None, false, Instant::now() - crate::TICK);
    crate::reconcile(&mut watcher, &mut app, false, false, &mut held, &mut resync, &mut last_tick);
    assert!(
        until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.buf.text().contains("from-unwatched-hardlink"))),
        "cross-dir hardlink append must reload and follow while unfocused"
    );
    assert_eq!(cur(&app), app.doc.as_ref().unwrap().buf.end(), "cursor jumped to end");
    assert!(!resync, "already fully watched root must not thrash watch resync on hardlink follow tick");

    let _ = (app_single.git.quit(), app.git.quit(), fs::remove_dir_all(&base));
}

#[test]
fn ctrl_o_broken_prev_parent_does_not_reject_healthy_root() {
    let base = fs::canonicalize(fixture("ctrl-o-prev-parent")).unwrap();
    let prev_dir = base.join("prev");
    let moved_prev = base.join("prev-moved");
    let cur_dir = base.join("cur");
    fs::create_dir_all(&prev_dir).unwrap();
    fs::create_dir_all(&cur_dir).unwrap();
    fs::write(prev_dir.join("old.txt"), "old\n").unwrap();
    fs::write(cur_dir.join("a.txt"), "a\n").unwrap();
    fs::write(cur_dir.join("b.txt"), "b\n").unwrap();

    // Open `prev/old.txt`, move to healthy `cur`, then open `cur/a.txt` so `self.prev` points outside `cur`.
    let mut app = App::new(prev_dir.clone());
    assert!(until(&mut app, |a| !a.busy()));
    open_file(&mut app, "old.txt");
    bar_type(&mut app, &cur_dir.display().to_string());
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.tree.root, cur_dir);
    open_file(&mut app, "a.txt");
    assert_eq!(app.doc.as_ref().map(|d| d.path.as_path()), Some(cur_dir.join("a.txt").as_path()));
    assert!(app.root_pin_for_test().is_some() && !app.root_constraints().2);

    // 1. Ctrl-O hits `Beneath::Replaced` while verifying `prev_dir`: must refuse Ctrl-O without rejecting `cur_dir`.
    crate::app::FAIL_BOUNDARY_CHECK_ONCE.lock().unwrap().push((prev_dir.clone(), libc::ELOOP));
    ctrl(&mut app, 'o');
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.doc.as_ref().map(|d| d.path.as_path()), Some(cur_dir.join("a.txt").as_path()));
    assert!(app.msg.as_ref().is_some_and(|(_, t)| *t == Tone::Bad), "Ctrl-O failure message shown: {:?}", app.msg);
    assert_eq!(app.tree.root, cur_dir);
    assert!(!app.root_constraints().2, "failed Ctrl-O must NOT set root_rejected on healthy current root");
    assert!(app.root_pin_for_test().is_some(), "healthy current root_pin must remain intact");

    // 2. Ctrl-O hits permanent `pin_dir` failure (`prev_dir` swapped for a symlink): still must NOT reject `cur_dir`.
    fs::rename(&prev_dir, &moved_prev).unwrap();
    std::os::unix::fs::symlink(&moved_prev, &prev_dir).unwrap();
    ctrl(&mut app, 'o');
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.doc.as_ref().map(|d| d.path.as_path()), Some(cur_dir.join("a.txt").as_path()));
    assert!(!app.root_constraints().2, "permanent pin_dir error on prev parent must NOT reject cur_dir");
    assert!(app.root_pin_for_test().is_some(), "healthy current root_pin must stay pinned");

    // 3. Subsequent file opens in the healthy current root still work.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    open_file(&mut app, "b.txt");
    assert_eq!(app.doc.as_ref().unwrap().buf.text(), "b\n");

    let _ = (app.git.quit(), fs::remove_dir_all(&base));
}

#[cfg(feature = "git-write")]
#[test]
fn help_overlay_blocks_paste_into_commit_modal() {
    let root = fixture("help-paste-guard");
    let mut app = App::new(root.clone());
    app.git.source = Some(git::Source::default());
    ctrl(&mut app, 'l');
    app.key(G3A_ALT_C);
    let c = app.commit.as_mut().expect("commit modal opened");
    c.step = 2;
    c.field.insert("orig");
    let before = c.field.text().to_owned();
    press(&mut app, KeyCode::F(1));
    assert!(app.help.is_some(), "F1 opened Help overlay over commit modal");
    app.paste("hijack");
    press(&mut app, KeyCode::Esc);
    assert!(app.help.is_none());
    assert_eq!(
        app.commit.as_ref().unwrap().field.text(),
        before,
        "paste while Help is open must NOT modify hidden commit message"
    );
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[cfg(feature = "desktop")]
#[test]
fn reaper_backs_off_on_readable_unreapable_pidfd() {
    use std::os::fd::{FromRawFd, OwnedFd};
    let reaper = crate::app::ExternalReaper::start().unwrap();
    // Create a pipe whose write end is closed so its read end is permanently readable (`POLLHUP`),
    // mimicking a readable pidfd whose child cannot yet be reaped (`try_wait() == Ok(None)`).
    let mut fds = [-1 as libc::c_int; 2];
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    let read_end = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    unsafe { libc::close(fds[1]) };
    let child = crate::spawn::Command::new("/bin/sh")
        .args(["-c", "sleep 0.35"])
        .stdin(crate::spawn::Stdio::null())
        .stdout(crate::spawn::Stdio::null())
        .stderr(crate::spawn::Stdio::null())
        .spawn()
        .unwrap();
    reaper.push_with_fd_for_test(child, read_end);
    std::thread::sleep(Duration::from_millis(250));
    let polls = reaper.poll_count();
    assert!(polls <= 12, "reaper spun on readable unreapable pidfd ({polls} polls in 250 ms)");
    let end = Instant::now() + Duration::from_secs(2);
    while reaper.live_count() > 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(reaper.live_count(), 0, "child reaped once it exited");
}
