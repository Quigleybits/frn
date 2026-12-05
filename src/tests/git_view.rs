use super::*;

fn g1_whole(app: &App) -> bool {
    app.git.ahead.is_some()
}

#[test]
fn g1_the_top_bar_shows_no_branch_badge_in_a_repo_ahead_and_behind() {
    let root = fixture("g1badge");
    within(&spawned(move || {
        let Some(root) = g1_repo(root) else { return };
        let mut app = App::new(root.clone());
        g1_until(&mut app, g1_whole);
        let terminal = draw_at(&mut app, 80, 8);
        let top = screen_row(&terminal, 0);
        // Row 0 ends with the version only: no branch and no counts.
        let path = top.trim_end().strip_suffix(ui::VERSION).unwrap_or_else(|| panic!("{top}"));
        assert!(!path.contains("main") && !path.contains('↑'), "{top}");
        let _ = fs::remove_dir_all(&root);
    }));
}

#[test]
fn g1_a_file_with_unpushed_changes_shows_up_and_a_file_changed_back_does_not() {
    let root = fixture("g1up");
    within(&spawned(move || {
        let Some(root) = g1_repo(root) else { return };
        let mut app = App::new(root.clone());
        g1_until(&mut app, g1_whole);
        assert_eq!(app.git.shown(&root.join("a.rs"), false, false), (None, Some(Mark::Ahead)), "D3");
        assert_eq!(app.git.shown(&root.join("z.toml"), false, false), (None, None), "D3: no net change");
        assert_eq!(app.git.shown(&root.join("A"), true, false), (None, None), "a change on origin only is not ours");
        let terminal = draw_at(&mut app, 60, 8);
        let y = 1 + app.tree.rows.iter().position(|r| r.name == "a.rs").unwrap() as u16;
        let cell = &terminal.backend().buffer()[(app.tree_w() - 1, y)];
        assert_eq!((cell.symbol(), cell.fg), ("↑", DIM), "{}", screen_row(&terminal, y));
        let _ = fs::remove_dir_all(&root);
    }));
}

#[test]
fn g1_a_closed_folder_with_a_conflict_shows_a_red_bang_over_a_changed_file() {
    let root = fixture("g1bang");
    within(&spawned(move || {
        fs::write(root.join("A/c.rs"), "x\n").unwrap();
        let mut app = App::new(root.clone());
        for (file, mark) in [("A/inner.md", Mark::Changed), ("A/c.rs", Mark::Conflict)] {
            app.git.marks.insert(root.join(file), mark);
        }
        app.git.dirs = git::folders(&root, &app.git.marks);
        let shown = app.git.shown(&root.join("A"), true, false);
        assert_eq!(shown, (Some(Mark::Changed), Some(Mark::Conflict)), "D4");
        let terminal = draw_at(&mut app, 60, 8);
        let y = 1 + app.tree.rows.iter().position(|r| r.name == "A").unwrap() as u16;
        let cell = &terminal.backend().buffer()[(app.tree_w() - 1, y)];
        assert_eq!((cell.symbol(), cell.fg), ("!", ui::RED), "D4: {}", screen_row(&terminal, y));
        let _ = fs::remove_dir_all(&root);
    }));
}

/// Each file under `dir`, with its bytes.
fn g1_files(dir: &std::path::Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let (mut all, mut todo) = (std::collections::BTreeMap::new(), vec![dir.to_path_buf()]);
    while let Some(dir) = todo.pop() {
        for path in fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()) {
            if path.is_dir() {
                todo.push(path);
            } else {
                all.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }
    all
}

#[test]
fn g1_git_reads_the_repo_only_and_never_fetches() {
    let root = fixture("g1read");
    within(&spawned(move || {
        let Some(root) = g1_repo(root) else { return };
        // origin moves back to the merge base, so a fetch would change origin/main and the count behind.
        assert!(g1_git(root.parent().unwrap(), &["--git-dir=o.git", "update-ref", "refs/heads/main", "main~1"]));
        let before = g1_files(&root.join(".git"));
        git::STARTED.lock().unwrap().push((root.clone(), Vec::new()));
        let mut app = App::new(root.clone());
        g1_until(&mut app, g1_whole);
        app.git.start(&root);
        git_idle(&mut app);
        assert_eq!(app.git.shown(&root.join("a.rs"), false, false).1, Some(Mark::Ahead), "no fetch");
        assert!(g1_files(&root.join(".git")) == before, "the .git folder is unchanged");
        // The record holds a fetch that failed and was ignored too, under its root only.
        let started = git::STARTED.lock().unwrap().iter().find(|r| r.0 == root).unwrap().1.clone();
        assert!(started.iter().any(|sub| sub == "status"), "the record sees the runs: {started:?}");
        let net = |sub: &String| ["fetch", "pull", "push", "remote", "rev-list"].contains(&sub.as_str());
        assert!(!started.iter().any(net), "no fetch, pull, push, remote or rev-list: {started:?}");
        let _ = fs::remove_dir_all(&root);
    }));
}

#[test]
fn g1_a_late_ahead_run_waits_for_the_retry_time_then_runs_again() {
    let root = fixture("g1retry");
    within(&spawned(move || {
        let Some(root) = g1_repo(root) else { return };
        let mut app = App::new(root.clone());
        // Each attempt is late while the limit is 0.
        (app.git.ahead_limit, app.git.ahead_retry) = (Some(Duration::ZERO), Some(Duration::from_secs(1)));
        git_idle(&mut app);
        assert!(app.git.watchdog_at().is_some(), "an attempt runs");
        g1_until(&mut app, |a| a.git.watchdog_at().is_none());
        assert!(app.git.ahead.is_none(), "a late attempt shows nothing");
        app.git.ahead_limit = None;
        app.poll_git();
        assert!(app.git.watchdog_at().is_none(), "K waits for the retry time");
        g1_until(&mut app, g1_whole);
        assert_eq!(app.git.shown(&root.join("a.rs"), false, false).1, Some(Mark::Ahead));
        // A behind-only branch (HEAD strictly behind origin/main) publishes an empty ahead result.
        assert!(g1_git(&root, &["reset", "-q", "--hard", "HEAD~2"]));
        let pubs = app.git.pubs;
        app.git.start(&root);
        g1_until(&mut app, |a| a.git.pubs > pubs && g1_whole(a));
        assert_eq!(app.git.ahead, Some(git::Ahead::default()), "behind-only publishes empty ahead");
        assert_eq!(app.git.shown(&root.join("a.rs"), false, false), (None, None));
        // Unrelated histories fail merge-base lookup, leave ahead absent, and start the retry backoff.
        assert!(
            g1_git(&root, &["checkout", "-q", "--orphan", "orphan"]) && g1_git(&root, &["commit", "-q", "-m", "u"])
        );
        assert!(g1_git(&root, &["branch", "-f", "main", "orphan"]) && g1_git(&root, &["checkout", "-q", "main"]));
        app.git.ahead_retry = Some(Duration::from_secs(60));
        let pubs = app.git.pubs;
        app.git.start(&root);
        g1_until(&mut app, |a| a.git.pubs > pubs);
        assert!(app.git.watchdog_at().is_some(), "unrelated-history ahead attempt runs");
        g1_until(&mut app, |a| a.git.watchdog_at().is_none());
        assert!(app.git.ahead.is_none(), "unrelated histories leave ahead absent");
        app.poll_git();
        assert!(app.git.watchdog_at().is_none(), "unrelated histories start the retry backoff");
        let _ = fs::remove_dir_all(&root);
    }));
}

#[test]
fn the_gutter_diff_gives_exact_hunks_and_keeps_its_caps() {
    use crate::diff::{BYTES, RECORDS, hunks};
    let no = &|| false;
    let diff = |old: &str, new: &str| hunks(old.as_bytes(), new.as_bytes(), no).map(|h| h.stops).unwrap();
    assert_eq!(diff("1\n2\n3\n4\n5\n6\n", "1\nX\n3\n4\nY\n5\n"), vec![1, 4, 5]);
    assert_eq!((diff("", ""), diff("", "a\nb\n"), diff("a\nb\n", "")), (vec![], vec![0], vec![0]), "empty, add, del");
    assert_eq!(diff("a\nX\nb\nY\n", "a\nb\n"), vec![1], "one stop");
    assert_eq!(diff("a\nb\nc\n", "a\nX\n"), vec![1], "red wins");
    assert_eq!(diff("a\nb", "a\nb\n"), vec![1], "the end of the file");
    assert_eq!((diff("x\ny\n", "x\r\ny\n"), diff("x\ny\n", "x\ny")), (vec![0], vec![1]), "CRLF and missing final LF");
    let lf: String = (0..300).map(|i| format!("{i}\n")).collect();
    assert_eq!(diff(&lf, &lf.replace('\n', "\r\n")), vec![0], "CRLF");
    // A reindent keeps only a blank record, which Myers reaches only past 512 edits: one replaced hunk.
    let body = |p| (0..300).map(|i| format!("{p}l{i}\n{}", ["", "\n"][usize::from(i == 149)])).collect::<String>();
    let (old, new) = (format!("{{\n{}}}\n", body("    ")), format!("{{\n{}}}\n", body("        ")));
    assert_eq!(diff(&old, &new), vec![1], "the reindent");
    let cap = |s: String| (hunks(s.as_bytes(), b"", no), hunks(b"", s.as_bytes(), no)) == (None, None);
    assert!(cap("x".repeat(BYTES + 1)) && cap("\n".repeat(RECORDS + 1)), "the byte and record caps of both sides");
    assert!(hunks("\n".repeat(RECORDS).as_bytes(), b"", no).is_some(), "20,000 records fit");
    // The step cap: these middles need 474 edits, and pass 2 million steps at 426.
    let blocks = |x: usize, n: usize| format!("{}y\n", "x\n".repeat(x)).repeat(n);
    assert_eq!(hunks(blocks(80, 246).as_bytes(), blocks(82, 240).as_bytes(), no), None, "the step cap");
}

#[test]
fn g2a_a_path_absent_from_head_has_no_marks_and_a_filter_turns_its_gutter_off_and_on() {
    // no marks for a path that HEAD does not have, as its tree U says it is new. A filter attribute
    // turns its gutter off at the next base run, and its removal gives the empty marks again, each after a fresh base
    // publication.
    let root = fixture("g2afilter");
    within(&spawned(move || {
        let Some(root) = g1_repo(root) else { return };
        fs::write(root.join("new.txt"), "p\nq\n").unwrap();
        let (attrs, none) = (root.join(".gitattributes"), g2a_marks(&[]));
        let mut app = App::new_at(root.clone(), Some((root.join("new.txt"), None)));
        app.arm_gutter();
        g2a_until(&mut app, |app| g2a_gut(app) == none);
        for (filter, gut) in [(true, Some(git::Gut::Off)), (false, none)] {
            if filter { fs::write(&attrs, "new.txt filter=x\n") } else { fs::remove_file(&attrs) }.unwrap();
            let pubs = app.git.pubs;
            app.git.start(&root);
            g2a_until(&mut app, |app| app.git.pubs > pubs && g2a_gut(app) == gut);
            assert_eq!(screen_row(&draw_at(&mut app, 160, 8), 7).contains("gutter off (filter attribute)"), filter);
        }
    }));
}

#[test]
fn g2a_the_gutter_follows_its_head_and_saves_starts_after_the_last_reap_and_refuses_nested_paths() {
    let root = fixture("g2abind");
    within(&spawned(move || {
        let Some(root) = g1_repo(root) else { return };
        // z.toml stays `M` when its staged part is committed, and with no upstream the badge stays too.
        fs::write(root.join("z.toml"), "y = 1\n").unwrap();
        assert!(g1_git(&root, &["add", "z.toml"]) && g1_git(&root, &["branch", "--unset-upstream"]));
        fs::write(root.join("z.toml"), "y = 1\nz = 2\n").unwrap();
        let (gate, fresh, reap) = (root.join("gate"), root.join("fresh"), root.join("reap"));
        let a_marks = g2a_marks(&[0]);
        let mut app = App::new_at(root.clone(), Some((root.join("z.toml"), None)));
        app.arm_gutter();
        let (held, since) = (app.git.start_held(Duration::from_secs(10)), Instant::now());
        g2a_until(&mut app, |app| app.doc.is_some() && since.elapsed() > Duration::from_millis(300));
        assert!(app.git.gutter.starts.is_empty(), "the startup base run is held, so no HEAD and no job");
        drop(held);
        app.git.start(&root);
        g2a_until(&mut app, |app| g2a_gut(app) == a_marks);
        // A refresh for HEAD A is held after its work while HEAD B is published.
        let _unhold = (Unhold(gate.clone()), Unhold(fresh.clone()), hold(&gate), hold(&fresh));
        app.git.gutter.hooks.0 = Some(gate.clone());
        fs::write(root.join("poke1.txt"), "1\n").unwrap();
        app.git.start(&root);
        g2a_until(&mut app, |_| waiting(&gate) > 0);
        let (tag_a, era) = (app.gutter_tag().unwrap(), app.git.source_gen);
        assert!(g1_git(&root, &["commit", "-q", "-m", "B"]));
        app.git.start(&root);
        assert!(g2a_until(&mut app, |app| app.git.source_gen > era) && g2a_gut(&app).is_none(), "B redraws");
        (app.git.gutter.got, _) = (None, release(&gate));
        g2a_until(&mut app, |app| app.git.gutter.got.is_some());
        assert_eq!((app.git.gutter.got.clone(), g2a_gut(&app)), (Some((tag_a, a_marks.clone())), None), "A is dropped");
        g2a_until(&mut app, |app| g2a_gut(app) == g2a_marks(&[1]) && !app.git.busy());
        for exit in [true, false] {
            // A's first call is `hash-object --stdin` on a pipe of the test, and each reap of A waits at `reap`.
            let ((stdin, writer), (ack, fds)) = (std::io::pipe().unwrap(), std::sync::mpsc::channel());
            let (_unhold, s) = ((Unhold(reap.clone()), hold(&reap)), app.git.gutter.starts.len());
            (app.git.gutter.hooks.1, _) = ((Some((reap.clone(), ack)), Some(stdin.into())), type_text(&mut app, "a"));
            g2a_until(&mut app, |app| app.git.gutter.starts.len() > s);
            let pidfd = git::Bound::Fd(fds.recv_timeout(Duration::from_secs(10)).unwrap());
            assert_eq!((pidfd.hold(), waiting(&reap)), (git::Held::Attached { ended: false }, 0), "A runs");
            // A ends and B comes at the reap gate, or B stops A while its call reads. C is due after B.
            let _writer = (!exit).then_some(writer);
            g2a_until(&mut app, |_| !exit || waiting(&reap) > 0);
            for (key, ms) in [("b", 20), ("c", 150)] {
                let due = (type_text(&mut app, key), Instant::now() + Duration::from_millis(ms)).1;
                g2a_until(&mut app, |_| Instant::now() > due && waiting(&reap) > 0);
            }
            // The watchdog retires A's slot, but A keeps its permit until the reap, so neither B nor C starts.
            app.git.gutter.run.as_mut().unwrap().1 = git::Deadline::at(0);
            g2a_until(&mut app, |app| app.git.gutter.run.is_none());
            assert_eq!(app.git.gutter.starts.len(), s + 1, "B and C wait for the reap of A");
            assert!(matches!(pidfd.hold(), git::Held::Attached { .. }), "the git child of A is not reaped");
            release(&reap);
            g2a_until(&mut app, |app| app.git.gutter.starts.len() > s + 1);
            assert_eq!(pidfd.hold(), git::Held::Released, "C starts after the reap");
            g2a_until(&mut app, |app| g2a_gut(app) == a_marks);
            assert_eq!(app.git.gutter.starts[s + 1..], [app.gutter_tag().unwrap()], "one start for C and none for B");
        }
        // A save advances `Doc::saves`, not the buffer generation, so a result held across it is of another identity.
        (app.git.gutter.hooks.0, _) = (Some(gate.clone()), hold(&gate));
        fs::remove_file(root.join("poke1.txt")).unwrap();
        app.git.start(&root);
        g2a_until(&mut app, |_| waiting(&gate) > 0);
        let pre = app.gutter_tag().unwrap();
        ctrl(&mut app, 's');
        g2a_until(&mut app, |app| app.gutter_tag().is_some_and(|tag| tag.3 > 0));
        // `got` is cleared first, so only the pre-save result itself, with its tag and marks, can pass.
        (app.git.gutter.got, app.git.gutter.hooks.0, _) = (None, Some(fresh.clone()), release(&gate));
        g2a_until(&mut app, |app| {
            assert_eq!(g2a_gut(app), None, "no marks before the fresh result");
            waiting(&fresh) > 0
        });
        let old = Some((pre, a_marks.clone()));
        assert_eq!(app.git.gutter.got.clone(), old, "the old result comes whole and is dropped");
        release(&fresh);
        g2a_until(&mut app, |app| g2a_gut(app) == a_marks && app.git.gutter_free());
        // Replacing an open file by a symlink is refused even while its W5 HEAD base cache is warm.
        assert!(app.git.gutter.base.is_some(), "z.toml HEAD base cache is warm");
        fs::remove_file(root.join("z.toml")).unwrap();
        std::os::unix::fs::symlink("a.rs", root.join("z.toml")).unwrap();
        (app.git.gutter.got, _) = (None, type_text(&mut app, "x"));
        g2a_until(&mut app, |app| app.git.gutter.got.is_some() && app.git.gutter_free());
        assert_eq!((app.git.gutter.got.clone().unwrap().1, g2a_gut(&app)), (None, None), "warm cache symlink");
        // A file of a nested checkout and a file through a link are not the files of the outer HEAD at their paths.
        assert!(g1_git(&root, &["init", "-q", "n"]) && fs::write(root.join("n/f.txt"), "f\n").is_ok());
        assert!(g1_git(&root, &["-C", "n", "add", "."]) && g1_git(&root, &["-C", "n", "commit", "-q", "-m", "n"]));
        std::os::unix::fs::symlink("A", root.join("l")).unwrap();
        for file in ["n/f.txt", "l/inner.md"] {
            let mut app = App::new_at(root.clone(), Some((root.join(file), None)));
            app.arm_gutter();
            g2a_until(&mut app, |app| app.git.gutter.got.is_some());
            assert_eq!((app.git.gutter.got.clone().unwrap().1, g2a_gut(&app)), (None, None), "{file}");
        }
        // Turning a parent folder into a nested checkout is refused on the next edit even with a warm cache.
        let mut nested = App::new_at(root.clone(), Some((root.join("A/inner.md"), None)));
        nested.arm_gutter();
        g2a_until(&mut nested, |app| g2a_gut(app) == g2a_marks(&[]) && app.git.gutter_free());
        assert!(nested.git.gutter.base.is_some() && g1_git(&root, &["init", "-q", "A"]));
        (nested.git.gutter.got, _) = (None, type_text(&mut nested, "x"));
        g2a_until(&mut nested, |app| app.git.gutter.got.is_some() && app.git.gutter_free());
        assert_eq!((nested.git.gutter.got.clone().unwrap().1, g2a_gut(&nested)), (None, None), "warm cache nested");
    }));
}

#[test]
fn hunk_jumps_take_f6_and_alt_period_and_comma_with_exact_modifiers() {
    let root = fixture("hunkjumps");
    fs::write(root.join("j.txt"), "0\n1\n2\n3\n4\n5\n").unwrap();
    let (mut app, mut parser) = (App::new(root.clone()), crate::input::VtParser::new(16));
    open_file(&mut app, "j.txt");
    app.git.source = Some(git::Source::default());
    // Each case sets the hunk stops, sends one key, and gives the cursor, the selection and the notice.
    let mut key = |app: &mut App, bytes: &str, stops: Option<&[usize]>| {
        (app.msg, app.git.gutter.shown[0]) = (None, app.gutter_tag().zip(stops.and_then(g2a_marks)));
        parser.feed(bytes.as_bytes(), Instant::now());
        let Some(crate::input::InputEvent::Key(key)) = parser.next_event() else { panic!("{bytes:?}") };
        app.key(key);
        (cur(app), app.doc.as_ref().unwrap().buf.selection(), app.msg.clone())
    };
    // F6 and Shift-F6 as CSI-tilde, Alt-. and Alt-, as ESC-prefix, CSI-u and modifyOtherKeys. Both ends wrap.
    // Caps Lock and Num Lock (64 and 128) do not change Alt-. and Alt-,.
    let keys = [
        ("\x1b[17~", 1),
        ("\x1b[46;3u", 4),
        ("\x1b.", 1),
        ("\x1b[17;2~", 4),
        ("\x1b,", 1),
        ("\x1b[27;3;44~", 4),
        ("\x1b[46;67u", 1),
        ("\x1b[44;131u", 4),
    ];
    for (bytes, line) in keys {
        let hunk = Some((format!("hunk {} of 2", line / 3 + 1), Tone::Named(0)));
        assert_eq!(key(&mut app, bytes, Some(&[1, 4])), (Pos::new(line, 0), None, hunk), "{bytes:?}");
    }
    // With no hunks, the cursor and the selection stay.
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
    let (at, sel) = (cur(&app), Some(app.doc.as_ref().unwrap().buf.selection().unwrap()));
    assert_eq!(key(&mut app, "\x1b[17~", Some(&[])), (at, sel, Some(("no hunks".into(), Tone::Named(0)))));
    assert_eq!(key(&mut app, "\x1b,", None), (at, sel, Some(("hunks unavailable".into(), Tone::Bad))));
    // Other modifiers keep their dispatch: Ctrl-F6, Alt-F6, and Shift, Super or Ctrl with Alt-. and Alt-,.
    // Hyper or Meta with Alt-. and Alt-, (17 and 33 added to 3) are not the hunk keys either.
    for seq in ["17;5~", "17;3~", "46;4u", "46;11u", "46;7u", "44;4u", "44;11u", "44;7u", "46;35u", "44;19u"] {
        let msg = key(&mut app, &format!("\x1b[{seq}"), Some(&[1, 4])).2;
        assert!(!msg.as_ref().is_some_and(|(m, _)| m.contains("hunk")), "{seq}: {msg:?}");
    }
}

#[test]
fn g2b_alt_d_takes_its_exact_key_settles_its_loading_and_closes_for_quit_prompts_and_a_new_intent() {
    let root = fixture("g2bview");
    within(&spawned(move || {
        let (mut app, shift_alt) = (App::new(root.clone()), KeyModifiers::ALT | KeyModifiers::SHIFT);
        _ = (pick(&mut app, "a.rs"), app.key(KeyEvent::new(KeyCode::Char('d'), shift_alt)));
        assert!(app.diff.is_none() && (app.key(G2B_ALT_D), app.diff.is_some()).1, "only Alt-D opens the diff");
        // A base run with no source that fails, drops its sender or passes its watchdog settles the note and redraws.
        let ends = [|t: crate::slow::OneTx<_>| t.send(Err(git::Fail::Start("".into()))), drop, std::mem::forget];
        for (end, secs) in ends.into_iter().zip([9, 9, 0]) {
            app.git = app.git.renew();
            _ = (end(app.git.start_held(Duration::from_secs(secs))), assert_eq!(g2b_view(&app).0, "loading diff…"));
            assert!(g2a_until(&mut app, |app| app.git.settled) && g2b_view(&app).0 == "HEAD unavailable");
        }
        // The overwrite prompt of a Ctrl-S conflict closes the diff as it shows, and Ctrl-Q closes it at once.
        _ = (press(&mut app, KeyCode::Esc), open_file(&mut app, "a.rs"), type_text(&mut app, "x"), app.key(G2B_ALT_D));
        _ = (fs::write(root.join("a.rs"), "x\n").unwrap(), app.tick(), ctrl(&mut app, 's'), app.poll_gutter());
        assert!(matches!(app.prompt.take(), Some(Prompt::Overwrite(..))) && app.diff.is_none());
        _ = (app.key(G2B_ALT_D), ctrl(&mut app, 'q'));
        assert!(matches!(app.prompt, Some(Prompt::Unsaved(Then::Quit))) && app.diff.is_none());
        let Some(root) = g1_repo(root) else { return };
        fs::write(root.join("z.toml"), "x = 1\ny\n").unwrap();
        let (g, rows, mut app) = (root.join("gate"), "@@ -1,1 +1,2 @@| x = 1|+y|", App::new(root.clone()));
        // A finished comparison of intent A waits while Esc and Alt-D make intent B of the same path.
        let _unhold = (Unhold(g.clone()), hold(&g), app.git.gutter.hooks.0 = Some(g.clone()));
        _ = (pick(&mut app, "z.toml"), app.key(G2B_ALT_D), g2a_until(&mut app, |_| waiting(&g) > 0));
        let a = (app.gutter_tag().unwrap(), press(&mut app, KeyCode::Esc), app.key(G2B_ALT_D)).0;
        assert!(app.gutter_tag().is_some_and(|b| b != a && app.git.pending(&b)), "B waits");
        _ = (app.git.gutter.got = None, release(&g), g2a_until(&mut app, |app| app.git.gutter.got.is_some()));
        assert!(app.git.gutter.got.as_ref().is_some_and(|got| got.0 == a) && g2b_view(&app).0 == "loading diff…");
        g2a_until(&mut app, |app| g2b_view(app).1 == rows);
        _ = (press(&mut app, KeyCode::PageDown), press(&mut app, KeyCode::Enter));
        assert!((g2a_until(&mut app, |app| app.doc.is_some()), cur(&app)).1 == Pos::new(1, 0) && app.diff.is_none());
        // A changed base result at the same HEAD redraws as refreshing, and Ctrl-Q with a held job and a clean editor quits.
        _ = (app.key(G2B_ALT_D), g2a_until(&mut app, |app| g2b_view(app).1 == rows));
        fs::write(root.join("sibling.txt"), "s\n").unwrap();
        let (_, pubs) = ((app.git.gutter.hooks.0 = Some(g.clone()), hold(&g), app.git.start(&root)), app.git.pubs);
        assert!((g1_until(&mut app, |app| app.git.pubs > pubs), app.poll_gutter()).1);
        assert!([50, 60].iter().all(|&w| screen_row(&draw_at(&mut app, w, 6), 1).contains("refreshing")));
        assert!((g2a_until(&mut app, |_| waiting(&g) > 0), ctrl(&mut app, 'q'), app.quit && app.diff.is_none()).2);
    }));
}

#[test]
fn g2b_an_open_diff_follows_the_disk_a_filter_a_save_and_a_new_head() {
    let root = fixture("g2bfresh");
    within(&spawned(move || {
        let Some(root) = g1_repo(root) else { return };
        let (n, g, attrs) = (root.join("n.txt"), root.join("gate"), root.join(".gitattributes"));
        let mut app = (fs::write(&n, "x\n").unwrap(), App::new_at(root.clone(), Some((n.clone(), None)))).1;
        // The disk text of a path that HEAD lacks, while the editor has edits that Enter keeps as they are.
        _ = (g2a_until(&mut app, |app| app.doc.is_some()), type_text(&mut app, "y"), app.key(G2B_ALT_D));
        g2a_until(&mut app, |app| g2b_view(app).1 == "#new file 100644|@@ -0,0 +1,1 @@|+x|");
        _ = (press(&mut app, KeyCode::Down), press(&mut app, KeyCode::Down), press(&mut app, KeyCode::Enter));
        assert_eq!((cur(&app), app.prompt.is_none(), app.diff.is_some()), (Pos::new(0, 1), true, true));
        // A filter attribute at the same HEAD turns the diff off, and its removal brings the rows back.
        for (filter, note) in [(true, "no diff: the file has a filter attribute"), (false, "")] {
            if filter { fs::write(&attrs, "n.txt filter=x\n") } else { fs::remove_file(&attrs) }.unwrap();
            _ = (app.git.start(&root), g2a_until(&mut app, |app| g2b_view(app).0 == note));
        }
        // A comparison held across Ctrl-S is of the old revision and drops, the saved rows follow, then a new HEAD.
        fs::write(root.join("poke.txt"), "p\n").unwrap();
        let _unhold = (Unhold(g.clone()), hold(&g), app.git.gutter.hooks.0 = Some(g.clone()), app.git.start(&root));
        _ = (g2a_until(&mut app, |_| waiting(&g) > 0), ctrl(&mut app, 's'));
        g2a_until(&mut app, |app| app.gutter_tag().is_some_and(|tag| tag.3 > 0));
        _ = (app.git.gutter.got = None, release(&g), g2a_until(&mut app, |app| app.git.gutter.got.is_some()));
        assert!(app.gutter_tag() != app.git.gutter.got.clone().map(|got| got.0) && g2b_view(&app).1.is_empty());
        g2a_until(&mut app, |app| g2b_view(app).1 == "#new file 100644|@@ -0,0 +1,1 @@|+yx|");
        assert!(g1_git(&root, &["add", "n.txt"]) && g1_git(&root, &["commit", "-q", "-m", "n"]));
        _ = (app.git.start(&root), g2a_until(&mut app, |app| g2b_view(app).0 == "no changes"));
    }));
}

#[test]
fn g2b_preview_reloads_on_folder_rename_starts_no_gutter_job_and_keeps_editor_marks() {
    let root = fixture("g2bpeek");
    within(&spawned(move || {
        // A folder rename reads the kept preview of its child again.
        let ready = |a: &App, name: &str| {
            a.view
                .as_ref()
                .is_some_and(|v| v.path == root.join(name) && matches!(v.content, Content::Text { partial: false, .. }))
        };
        let mut app = App::new(root.clone());
        _ = (press(&mut app, KeyCode::Right), press(&mut app, KeyCode::Down), press(&mut app, KeyCode::Up));
        g2a_until(&mut app, |app| ready(app, "A/inner.md"));
        _ = (press(&mut app, KeyCode::F(2)), type_text(&mut app, "B"), press(&mut app, KeyCode::Enter));
        g2a_until(&mut app, |app| ready(app, "AB/inner.md"));
        fs::rename(root.join("AB"), root.join("A")).unwrap();
        let Some(root) = g1_repo(root) else { return };
        let put = |files: &[(&str, &str)]| files.iter().for_each(|(f, text)| fs::write(root.join(f), text).unwrap());
        put(&[("c.txt", "x\ny\n"), ("e.txt", "x\ny\n"), (".gitattributes", "*.txt -text\n")]);
        assert!(g1_git(&root, &["add", "."]) && g1_git(&root, &["commit", "-q", "-m", "c"]));
        put(&[("c.txt", "x\r\ny\n"), ("e.txt", "x\ny"), ("a.rs", "fn main() { two() }\nx\n")]);
        let a_marks = g2a_marks(&[1]);
        let mut app = App::new_at(root.clone(), Some((root.join("a.rs"), None)));
        app.arm_gutter();
        let a = (g2a_until(&mut app, |app| g2a_gut(app) == a_marks), app.focus = Focus::Tree, app.gutter_tag()).2;
        // Previews start no gutter jobs and keep the open editor's gutter result intact,
        // including when the final loaded preview stays selected past the former 300 ms settle interval.
        let loaded = |app: &App, file: &str| {
            app.view
                .as_ref()
                .is_some_and(|v| v.path == root.join(file) && matches!(v.content, Content::Text { partial: false, .. }))
        };
        let s = app.git.gutter.starts.len();
        for (file, ms) in [("c.txt", 100), ("e.txt", 100), ("c.txt", 100), ("e.txt", 400)] {
            pick(&mut app, file);
            g2a_until(&mut app, |app| loaded(app, file));
            let due = Instant::now() + Duration::from_millis(ms);
            g2a_until(&mut app, |_| Instant::now() > due);
            assert_eq!((app.gutter_tag(), app.git.gut(a.as_ref()).cloned()), (None, a_marks.clone()), "{file}");
        }
        assert_eq!(app.git.gutter.starts.len(), s, "previews start no gutter job");
    }));
}

#[test]
fn g2b_alt_d_shows_the_records_of_an_emptied_and_a_new_file_and_notes_its_caps() {
    assert!(crate::diff::rows(b"x\0\n", b"x\n", &|| false).is_none(), "a NUL is not text");
    let root = fixture("g2bcaps");
    within(&spawned(move || {
        let Some(root) = g1_repo(root) else { return };
        _ = (fs::write(root.join("z.toml"), "").unwrap(), fs::write(root.join("n.txt"), "x\n").unwrap());
        let mut app = App::new(root.clone());
        // One edit row each, with the number of the side that has no record blank.
        let new = "#new file 100644|@@ -0,0 +1,1 @@|+x|";
        for (f, w, s, y) in [("z.toml", "@@ -1,1 +0,0 @@|-x = 1|", "1   -x", 3), ("n.txt", new, "  1 +x", 4)] {
            _ = (pick(&mut app, f), app.key(G2B_ALT_D), g2a_until(&mut app, |app| g2b_view(app).1 == w));
            assert!((screen_row(&draw_at(&mut app, 100, 6), y).contains(s), app.diff = None).0, "{f}");
        }
        // Preview starts no gutter job, though Alt-D above showed the new file's line as added.
        assert!(app.gutter_tag().is_none() && g2a_gut(&app).is_none());
        // A disk file of 2 MiB and 1 byte, or of 20,001 records, gets the note of its cap as a header row.
        let (big, caps) = ("no diff: the file is over 2 MiB", "no diff: a side is not text or passes the diff caps");
        for (text, note) in [("x".repeat(crate::diff::BYTES + 1), big), ("\n".repeat(crate::diff::RECORDS + 1), caps)] {
            _ = (fs::write(root.join("n.txt"), text).unwrap(), pick(&mut app, "n.txt"), app.key(G2B_ALT_D));
            _ = (g2a_until(&mut app, |app| g2b_view(app).1 == format!("#new file 100644|#{note}|")), app.diff = None);
        }
    }));
}

// Alt-G shows only the changed files in the tree. `G5A` counts the git starts and settle waits.
#[test]
fn g5a_closed_folder_changes_show_nested_with_no_loading_and_no_git_run() {
    let root = fixture("g5aclosed");
    within(&spawned(move || {
        let Some(root) = g1_repo(root) else { return };
        // A new file in the closed folder b, an edit in the closed folder A, and a.rs is ahead.
        _ = (fs::write(root.join("b/n.md"), "n\n").unwrap(), fs::write(root.join("A/inner.md"), "# mine\n").unwrap());
        let mut app = App::new(root.clone());
        g1_until(&mut app, |app| g1_whole(app) && app.git.marks.len() == 2);
        let starts = (G5A.with(|c| c.0.get()), app.git.gutter.starts.len());
        app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT));
        let rows: Vec<_> = app.tree.rows.iter().map(|r| (r.name.as_str(), r.depth)).collect();
        assert_eq!(rows, [("A", 0), ("inner.md", 1), ("b", 0), ("n.md", 1), ("a.rs", 0)]);
        // The scroll polls the gutter too. As in the full tree, a preview starts a gutter job only after a pause.
        (0..6).for_each(|_| _ = (press(&mut app, KeyCode::Down), app.poll(&|| false), app.poll_gutter()));
        let screen: String = (0..8).map(|y| screen_row(&draw_at(&mut app, 60, 8), y)).collect();
        assert!(!screen.contains("loading") && screen.contains("n.md"), "{screen}");
        assert_eq!((G5A.with(|c| c.0.get()), app.git.gutter.starts.len()), starts, "no git run and no gutter job");
        // A git run that drops the selected n.md selects a.rs and shows it.
        _ = (pick(&mut app, "n.md"), fs::remove_file(root.join("b/n.md")).unwrap(), app.git.start(&root));
        g1_until(&mut app, |app| app.tree.rows.len() == 3);
        assert_eq!((names(&app.tree), shown(&app)), (vec!["A", "inner.md", "a.rs"], "a.rs".into()));
        let _ = fs::remove_dir_all(&root);
    }));
}

#[test]
fn g5a_deleted_enter_does_nothing_and_live_enter_opens_the_selected_path() {
    let root = fixture("g5agone");
    within(&spawned(move || {
        let Some(root) = g1_repo(root) else { return };
        // Ahead the folder A becomes a file. On the disk the file z.toml becomes a folder, and a.rs has `D` and `?`.
        assert!(g1_git(&root, &["rm", "-q", "-r", "A"]) && fs::write(root.join("A"), "a\n").is_ok());
        assert!(g1_git(&root, &["add", "A"]) && g1_git(&root, &["commit", "-q", "-m", "A"]));
        _ = (fs::remove_file(root.join("z.toml")).unwrap(), fs::create_dir(root.join("z.toml")).unwrap());
        fs::write(root.join("z.toml/n.md"), "n\n").unwrap();
        assert!(g1_git(&root, &["rm", "-q", "--cached", "a.rs"]));
        let mut app = App::new(root.clone());
        g1_until(&mut app, |app| g1_whole(app) && app.git.marks.len() == 3);
        app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT));
        let kind = |r: &crate::tree::Row| ["", "/", "-"][usize::from(r.dir) + 2 * usize::from(app.tree.gone(r))];
        let rows: Vec<_> = app.tree.rows.iter().map(|r| format!("{}{}{}", r.depth, r.name, kind(r))).collect();
        assert_eq!(rows, ["0A/", "1inner.md-", "0z.toml/", "1n.md", "0A", "0a.rs", "0z.toml-"]);
        let mut fg = |x, y| draw_at(&mut app, 60, 10).backend().buffer()[(x, y)].fg;
        assert_eq!((fg(4, 2), fg(4, 4), fg(2, 7)), (DIM, GREEN, DIM), "the deleted leaves are dim");
        // Enter on a deleted row keeps the preview of another file, opens nothing and asks nothing.
        pick(&mut app, "n.md");
        assert!(until(&mut app, |app| shown(app) == "n.md"));
        _ = (app.tree.sel = 1, press(&mut app, KeyCode::Enter));
        let state = (app.focus, shown(&app), app.opening.is_none(), app.prompt.is_none(), app.doc.is_none());
        assert_eq!(state, (Focus::Tree, "n.md".into(), true, true, true));
        // Enter on the file A opens that path, not the folder A or the preview, and does not reveal it.
        _ = (app.tree.sel = 4, press(&mut app, KeyCode::Enter));
        assert_eq!(app.doc.as_ref().map(|d| &d.path), Some(&root.join("A")));
        assert_eq!((app.focus, app.tree.picking(), app.tree.sel), (Focus::Edit, true, 4));
        // The end of Alt-G on the deleted A/inner.md does not take the file A as the folder above it.
        _ = (app.tree.sel = 1, app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT)));
        assert_eq!((app.tree.picking(), app.tree.rows[app.tree.sel].name.as_str()), (false, "b"));
        let _ = fs::remove_dir_all(&root);
    }));
}

#[test]
fn g5a_selection_keeps_its_path_and_the_end_of_alt_g_reveals_it_with_no_wait_and_no_git_run() {
    let root = fixture("g5asel");
    within(&spawned(move || {
        _ = (fs::create_dir_all(root.join("A/c")).unwrap(), fs::write(root.join("A/c/x.md"), "x\n").unwrap());
        let (mut app, mut parser) = (App::new(root.clone()), crate::input::VtParser::new(16));
        let mut key = |app: &mut App, bytes: &str| {
            parser.feed(bytes.as_bytes(), Instant::now());
            let Some(crate::input::InputEvent::Key(key)) = parser.next_event() else { panic!("{bytes:?}") };
            (app.key(key), app.tree.picking()).1
        };
        // ESC g toggles, and Shift and AltGr do not toggle back.
        _ = ["a.rs", "A/c/x.md"].map(|f| app.git.marks.insert(root.join(f), Mark::New));
        assert_eq!(["\x1bg", "\x1b[103;4u", "\x1b[103;7u"].map(|b| key(&mut app, b)), [true; 3]);
        assert_eq!((names(&app.tree), app.tree.filter.as_str()), (vec!["A", "c", "x.md", "a.rs"], ""));
        // New rows above x.md keep its selection, by its path.
        app.tree.sel = 2;
        app.tree.pick_rows(["9/n.md", "A/c/x.md", "a.rs"].map(|f| (root.join(f), false)).to_vec());
        assert_eq!((names(&app.tree)[app.tree.sel], app.tree.sel), ("x.md", 4));
        // CSI-u Alt-G with the listing of A held: the toggle and a poll return with no settle wait.
        let (gate, counts) = (root.join("A/.frn-list"), || G5A.with(|c| (c.0.get(), c.1.get())));
        let (_unhold, before) = (Unhold(gate.clone()), (hold(&gate), counts()).1);
        _ = (assert!(!key(&mut app, "\x1b[103;3u")), wait_at(&gate), app.poll(&|| false));
        assert_eq!((app.tree.filter.as_str(), app.tree.rows.len(), counts()), ("", 4, before));
        // The listings come, with no git run, and reveal the picked file.
        assert!((release(&gate), until(&mut app, |app| app.tree.pend.is_none())).1);
        assert_eq!(
            (names(&app.tree), app.tree.sel, counts()),
            (vec!["A", "c", "x.md", "inner.md", "b", "a.rs", "z.toml"], 2, before)
        );
    }));
}

#[test]
fn g5b_history_lists_the_commits_shows_a_merge_against_its_first_parent_and_goes_back_to_its_page() {
    let root = fixture("g5bhistory");
    within(&spawned(move || {
        let (mut app, mut parser) = (App::new(root.clone()), crate::input::VtParser::new(16));
        // Only l with exactly Alt opens and closes the peek, as ESC-prefix or CSI-u, and a reported repeat does nothing.
        for (k, on) in [("[108;4u", false), ("[108;7u", false), ("l", true), ("[108;3:2u", true), ("[108;3u", false)] {
            parser.feed(format!("\x1b{k}").as_bytes(), Instant::now());
            let Some(crate::input::InputEvent::Key(key)) = parser.next_event() else { panic!("{k}") };
            assert_eq!((app.key(key), app.diff.is_some()).1, on, "{k}");
        }
        let Some(root) = g1_repo(root) else { return };
        assert!(g1_git(&root, &["merge", "-mmerge", "side"]) && g1_git(&root, &["commit", "--allow-empty", "-m4"]));
        let (mut log, mut app) = (crate::spawn::Command::new("git"), App::new(root.clone()));
        log.args(["log", "--format=%H %h %s"]).current_dir(&root).env("GIT_CONFIG_GLOBAL", "/dev/null");
        let log = git::finish(log, by(Duration::from_secs(5)), &Default::default()).unwrap().stdout;
        _ = (app.key(G5B_ALT_L), g2a_until(&mut app, |app| g2b_view(app).1.matches('|').count() == 6));
        let Some(git::Gut::Log(rows, oids, false)) = app.git.gut(app.gutter_tag().as_ref()).cloned() else { panic!() };
        assert_eq!(oids.iter().zip(rows).map(|(o, r)| format!("{o} {}\n", r.3)).collect::<String>().as_bytes(), log);
        // PgDn in a page of one row selects the merge, and Enter shows its stat and its patch against its first parent.
        _ = (draw_at(&mut app, 100, 4), press(&mut app, KeyCode::PageDown), press(&mut app, KeyCode::Enter));
        let show = (g2a_until(&mut app, |app| g2b_view(app).1.contains("|--# inner|++# theirs|")), g2b_view(&app).1).1;
        assert!(show.starts_with(&format!(" commit {}|", oids[1])) && show.contains("  A/inner.md | 2 +-|"), "{show}");
        assert!(screen_row(&(press(&mut app, KeyCode::Esc), draw_at(&mut app, 100, 4)).1, 2).contains(" merge"), "Esc");
        assert!(app.diff.as_ref().is_some_and(|d| d.sel == 1) && (press(&mut app, KeyCode::Esc), app.diff.is_none()).1);
    }));
}

#[test]
fn g5b_read_lifecycle_shows_only_whole_successes_drops_a_revoked_show_and_quits_over_a_held_reap() {
    use crate::spawn::{ExitStatus as E, Output};
    let out = |c, o: &[u8]| Ok(Some(Output { status: E::from_raw(c << 8), stdout: o.into(), stderr: vec![] }));
    let p = format!("{}\0four\0", "a".repeat(40)).into_bytes();
    for (got, rows) in [(out(0, &p), true), (Err("cap".into()), false), (out(1, &p), false), (out(0, &p[1..]), false)] {
        assert_eq!(git::peek_rows(got, true).map(|gut| matches!(gut, git::Gut::Log(..))), Some(rows));
    }
    // Alt-L asks for 1001 commits and lists 1000; the last one only tells that there are more.
    for (n, more) in [(1000, false), (1001, true)] {
        let list: Vec<u8> = (0..n).flat_map(|i| format!("{i:040x}\0s{i}\0").into_bytes()).collect();
        let Some(git::Gut::Log(rows, oids, got)) = git::peek_rows(out(0, &list), true) else { panic!("{n}") };
        assert_eq!((rows.len(), oids.len(), got), (1000, 1000, more));
    }
    let cr = git::peek_rows(out(0, b"-a\r\n+a\n"), false);
    assert!(matches!(cr, Some(git::Gut::Rows(r, ..)) if text::clean(&r[0].3) == "-a\u{fffd}"), "a CR shows");
    let root = fixture("g5blife");
    within(&spawned(move || {
        let Some(root) = g1_repo(root) else { return };
        let (g, reap, mut app) = (root.join("gate"), root.join("reap"), App::new(root.clone()));
        let list = (hold(&g), app.key(G5B_ALT_L), g2a_until(&mut app, |a| g2b_view(a).0.is_empty()), g2b_view(&app)).3;
        // A finished show waits at the send gate while Esc goes back to the list. It comes after that and is dropped.
        let _u = (Unhold(g.clone()), app.git.gutter.hooks.0 = Some(g.clone()), press(&mut app, KeyCode::Enter));
        let s = (g2a_until(&mut app, |_| waiting(&g) > 0), app.gutter_tag().unwrap(), press(&mut app, KeyCode::Esc)).1;
        _ = (app.git.gutter.got = None, release(&g), g2a_until(&mut app, |app| app.git.gutter.got.is_some()));
        assert!(matches!(&app.git.gutter.got, Some((t, Some(git::Gut::Rows(r, ..)))) if *t == s && !r.is_empty()));
        assert_eq!(g2b_view(&app), list, "the list and its note stay");
        // A second show holds at the reap gate after its normal exit, and Ctrl-Q closes the peek and quits in that frame.
        let ((ack, fds), _unreap) = (std::sync::mpsc::channel(), (Unhold(reap.clone()), hold(&reap)));
        (app.git.gutter.hooks.1, _) = ((Some((reap.clone(), ack)), None), press(&mut app, KeyCode::Enter));
        _ = (g2a_until(&mut app, |_| waiting(&reap) > 0), fds.recv_timeout(Duration::from_secs(10)).unwrap());
        assert!((ctrl(&mut app, 'q'), app.quit && app.diff.is_none()).1);
    }));
}
