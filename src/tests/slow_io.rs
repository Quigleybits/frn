use super::*;

#[test]
fn rename_down_keeps_the_old_neighbor_when_the_root_listing_comes_late() {
    fn shows(app: &App, name: &str) -> bool {
        names(&app.tree).contains(&name)
    }
    fn sel(app: &App) -> Option<String> {
        app.tree.selected().map(|r| r.name.clone())
    }
    let root = fixture("rename-late-listing");
    let mut app = App::new(root.clone());
    assert_eq!(names(&app.tree), ["A", "b", "a.rs", "z.toml"]);
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::F(2));
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "zz.rs");

    // The root listing waits, so the rename shows on the old rows and the reveal of zz.rs stays wanted.
    hold(&root);
    let held = Unhold(root.clone());
    press(&mut app, KeyCode::Down);
    let moved = until(&mut app, |a| a.naming.is_none() && sel(a).as_deref() == Some("z.toml"));
    assert!(moved, "Down selects the old neighbor");
    assert!(root.join("zz.rs").is_file() && !root.join("a.rs").exists());
    assert!(!shows(&app, "zz.rs"), "the root listing is still held");

    // The late listing shows zz.rs and keeps the neighbor selected.
    drop(held);
    assert!(until(&mut app, |a| !a.busy() && shows(a, "zz.rs")), "the held listing comes");
    assert_eq!(sel(&app).as_deref(), Some("z.toml"));
    assert_eq!(app.view.as_ref().map(|v| v.path.clone()), Some(root.join("z.toml")));
}

#[test]
fn ctrl_n_up_and_down_step_from_the_new_row_when_the_root_listing_comes_late() {
    fn sel(app: &App) -> Option<String> {
        app.tree.selected().map(|r| r.name.clone())
    }
    let root = fixture("create-late-listing").join("held");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("b.txt"), "b").unwrap();
    std::fs::write(root.join("d.txt"), "d").unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy() && names(&a.tree) == ["b.txt", "d.txt"]));

    // Makes `name` next to `from` while the root listing waits, then lets the listing come.
    let create = |app: &mut App, from: &str, name: &str, key: KeyCode| {
        pick(app, from);
        ctrl(app, 'n');
        type_text(app, name);
        hold(&root);
        let held = Unhold(root.clone());
        press(app, key);
        assert!(
            until(app, |a| a.tree.busy() && waiting(&root) > 0 && root.join(name).is_file()),
            "the step after {name} waits for the held listing"
        );
        assert!(root.join(name).is_file() && app.naming.is_none() && app.focus == Focus::Tree);
        assert_eq!(sel(app).as_deref(), Some(from), "no old row moves before {name} shows");
        drop(held);
        assert!(until(app, |a| !a.busy() && names(&a.tree).contains(&name)), "{name} shows and the step ends");
        assert!(names(&app.tree).contains(&name));
    };

    // Down from a new middle row selects the row below it and previews it.
    create(&mut app, "b.txt", "c.txt", KeyCode::Down);
    assert_eq!(sel(&app).as_deref(), Some("d.txt"));
    assert_eq!(app.view.as_ref().map(|v| v.path.clone()), Some(root.join("d.txt")));

    // Up from a new first row selects the root path.
    create(&mut app, "b.txt", "a.txt", KeyCode::Up);
    assert!(app.tree.root_selected && app.bar.is_none());
    press(&mut app, KeyCode::Down);
    assert_eq!(sel(&app).as_deref(), Some("a.txt"));

    // Up from a new middle row selects the row above it.
    create(&mut app, "d.txt", "cc.txt", KeyCode::Up);
    assert_eq!(names(&app.tree), ["a.txt", "b.txt", "c.txt", "cc.txt", "d.txt"]);
    assert_eq!(sel(&app).as_deref(), Some("c.txt"));
    assert_eq!(app.view.as_ref().map(|v| v.path.clone()), Some(root.join("c.txt")));

    // Down from a new last row stays on it.
    create(&mut app, "a.txt", "z.txt", KeyCode::Down);
    assert!(app.bar.is_none() && app.focus == Focus::Tree && sel(&app).as_deref() == Some("z.txt"));
    assert_eq!(app.view.as_ref().map(|v| v.path.clone()), Some(root.join("z.txt")));

    // A key while the listing waits drops the step and the reveal, so the selection of that key stays.
    pick(&mut app, "b.txt");
    ctrl(&mut app, 'n');
    type_text(&mut app, "e.txt");
    hold(&root);
    let held = Unhold(root.clone());
    press(&mut app, KeyCode::Down);
    assert!(
        until(&mut app, |a| a.tree.busy() && waiting(&root) > 0 && root.join("e.txt").is_file()),
        "the step after e.txt waits"
    );
    press(&mut app, KeyCode::Up);
    assert_eq!(sel(&app).as_deref(), Some("a.txt"));
    drop(held);
    assert!(until(&mut app, |a| !a.busy() && names(&a.tree).contains(&"e.txt")), "the held listing comes");
    assert_eq!(sel(&app).as_deref(), Some("a.txt"));
}

#[test]
fn the_end_of_a_background_call_wakes_the_main_loop() {
    // O01: a sent result and a lost sender both make the eventfd readable, so the loop needs no poll timer. The channel
    // writes an eventfd of this test only, so no other test can cause the wake.
    use std::sync::mpsc::TryRecvError;
    // SAFETY: `eventfd` takes no pointers; the test closes the descriptor at the end.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    assert!(fd >= 0, "eventfd");
    for (send, before_poll) in [(true, true), (false, true), (true, false), (false, false)] {
        let (tx, rx) = crate::slow::once_to::<u8>(fd);
        let mut job = Some(std::thread::spawn(move || {
            if !before_poll {
                std::thread::sleep(Duration::from_millis(50));
            }
            if send { tx.send(7) } else { drop(tx) }
        }));
        if before_poll {
            job.take().unwrap().join().unwrap();
        }
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid `pollfd` for the duration of the call.
        let rc = unsafe { libc::poll(&raw mut p, 1, 2000) };
        assert_eq!((rc, p.revents & libc::POLLIN), (1, libc::POLLIN), "send={send} before_poll={before_poll}");
        let mut count = 0u64;
        // SAFETY: reads at most 8 bytes into a live `u64`.
        assert_eq!(unsafe { libc::read(fd, (&raw mut count).cast(), 8) }, 8);
        assert_eq!(count, 1, "one call, one wake");
        let want = if send { Ok(7) } else { Err(TryRecvError::Disconnected) };
        assert_eq!(rx.try_recv(), want, "the result is there at the wake");
        if let Some(job) = job {
            job.join().unwrap();
        }
    }
    // SAFETY: closes the eventfd made above; no channel holds it now.
    unsafe { libc::close(fd) };
}

#[test]
fn a_slow_root_and_a_slow_first_file_share_one_wait_before_the_first_frame() {
    // the start waits WAIT at most in all, and the preview shows `loading` until its read ends.
    let _one = WAKE_TESTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::slow::wake_fd().expect("wake eventfd");
    let start = fixture("slowstart").join("A");
    let file = start.join("inner.md");
    hold(&start);
    hold(&file);
    let late = start.clone();
    let root = std::thread::spawn(move || (std::thread::sleep(Duration::from_millis(600)), release(&late)));
    let t = Instant::now();
    let mut app = App::new(start.clone());
    let took = t.elapsed();
    root.join().unwrap();
    assert!(took < crate::slow::WAIT + Duration::from_millis(300), "the start took {took:?}");
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("inner.md"));
    assert!(app.view.as_ref().is_some_and(|v| v.content == Content::Note("loading".into())), "the preview loads");
    // R10 of the speed review with the wake eventfd (O01): the main loop sleeps in poll(2) until a background call ends,
    // so the preview shows when its read ends, with no timer and no spin.
    let loading = |a: &App| a.view.as_ref().is_some_and(|v| v.content == Content::Note("loading".into()));
    assert!(loading(&app));
    // Only the git watchdog of the start run is due; the running read adds no timer.
    let now = Instant::now();
    assert_eq!(app.wake_in(now), app.git.watchdog_at().map(|t| t.saturating_duration_since(now)), "no read timer");
    let late = std::thread::spawn(move || (std::thread::sleep(Duration::from_millis(100)), release(&file)));
    let t = Instant::now();
    while loading(&app) && wait_wake(t + Duration::from_millis(500)) {
        app.poll_git();
        app.poll(&|| false);
    }
    assert!(t.elapsed() < Duration::from_millis(300), "the preview shows when its read ends: {:?}", t.elapsed());
    assert!(!loading(&app), "the preview came");
    late.join().unwrap();
    let _ = fs::remove_dir_all(start.parent().unwrap());
}

#[test]
fn a_hung_folder_read_leaves_the_keys_and_the_draw_free() {
    let root = fixture("slowdir");
    let slow = root.join("b");
    fs::write(slow.join("x.txt"), "x").unwrap();
    let mut app = App::new(root.clone());
    assert_eq!(names(&app.tree), ["A", "b", "a.rs", "z.toml"]);
    hold(&slow);
    app.tree.sel = 1;
    let start = std::time::Instant::now();
    press(&mut app, KeyCode::Right);
    assert!(start.elapsed() < std::time::Duration::from_secs(3), "Right returns while the read waits");
    assert!(app.tree.rows[1].open && app.tree.loading(&slow), "b is open and still loading");
    let terminal = draw_at(&mut app, 60, 8);
    assert!(screen_row(&terminal, 2).contains("b loading"), "the tree shows the load: {}", screen_row(&terminal, 2));
    press(&mut app, KeyCode::Down);
    assert_eq!(app.tree.sel, 2, "Down works while the read waits");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Right);
    app.tick();
    assert_eq!(waiting(&slow), 1, "a close, an open and a tick start no second read of b");
    ctrl(&mut app, 'q');
    assert!(app.quit, "Ctrl-Q works while the read waits");
    release(&slow);
    assert!(until(&mut app, |a| names(&a.tree).contains(&"x.txt")), "b shows when its read ends");
    assert!(!app.tree.loading(&slow) && !app.tree.busy());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_read_for_a_closed_folder_or_an_old_root_is_dropped() {
    let root = fixture("stale");
    let slow = root.join("b");
    fs::write(slow.join("x.txt"), "x").unwrap();
    let mut app = App::new(root.clone());
    hold(&slow);
    app.tree.sel = 1;
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Left);
    release(&slow);
    assert!(until(&mut app, |a| !a.tree.busy()));
    assert!(app.tree.loading(&slow), "the late listing of the closed folder is not kept");
    hold(&slow);
    press(&mut app, KeyCode::Right);
    bar_type(&mut app, &pathbar::shown(&root.join("A")));
    press(&mut app, KeyCode::Enter);
    release(&slow);
    assert!(until(&mut app, |a| a.going.is_none() && !a.tree.busy()));
    assert_eq!(names(&app.tree), ["inner.md"], "the read for the old root does not show");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_root_that_loads_shows_loading_in_the_tree() {
    let root = fixture("slowroot");
    hold(&root);
    let mut app = App::new(root.clone());
    let terminal = draw_at(&mut app, 60, 8);
    assert!(app.tree.rows.is_empty() && screen_row(&terminal, 1).contains("loading"), "{}", screen_row(&terminal, 1));
    release(&root);
    assert!(until(&mut app, |a| a.tree.rows.len() == 4), "the rows show when the read ends");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn enter_on_a_path_that_hangs_leaves_the_keys_free_and_shows_the_error_later() {
    let root = fixture("hungbar");
    let mut app = App::new(root.clone());
    let text = pathbar::shown(&root.join("nowhere"));
    let gone = pathbar::expand(&text, &root);
    hold(&gone);
    bar_type(&mut app, &text);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    assert_eq!(waiting(&gone), 1, "a second Enter on the same path starts no second read");
    press(&mut app, KeyCode::Down);
    assert!(app.bar.is_none(), "Down closes the bar while the path opens");
    press(&mut app, KeyCode::F(1));
    assert!(app.help.is_some(), "F1 works while the path opens");
    press(&mut app, KeyCode::Esc);
    assert!(app.help.is_none());
    release(&gone);
    assert!(until(&mut app, |a| a.msg.as_ref().is_some_and(|m| m.0.starts_with("cannot open the path"))));
    assert_eq!(app.tree.root, root);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_path_bar_hint_shows_when_a_slow_folder_read_ends() {
    let root = fixture("hungtab");
    fs::create_dir_all(root.join("long_name")).unwrap();
    let mut app = App::new(root.clone());
    hold(&root);
    bar_type(&mut app, "lo");
    assert_eq!(app.bar.as_ref().unwrap().hint, "", "no hint while the folder read waits");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "lo", "Tab waits for the read too");
    assert_eq!(waiting(&root), 1, "the keys start one read of the folder");
    release(&root);
    assert!(until(&mut app, |a| a.bar.as_ref().unwrap().hint == "ng_name"), "the hint shows when the read ends");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn enter_on_a_file_whose_folder_loads_slowly_opens_it_and_selects_it_later() {
    // Delayed open and rapid navigation regressions.
    let root = fixture("slowfile");
    let dir = std::fs::canonicalize(root.join("A")).unwrap();
    let mut app = App::new(root.clone());
    hold(&dir);
    bar_type(&mut app, &pathbar::shown(&dir.join("inner.md")));
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| a.going.is_none()));
    assert_eq!(app.tree.root, dir);
    assert!(app.tree.rows.is_empty(), "the folder still loads");
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(dir.join("inner.md")), "the file opens");
    release(&dir);
    assert!(
        until(&mut app, |a| a.tree.selected().is_some_and(|r| r.path() == dir.join("inner.md"))),
        "then it is selected"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_new_text_or_esc_drops_a_path_move_that_waits() {
    // the same text again later does not bring the move back.
    let root = fixture("dropmove");
    let mut app = App::new(root.clone());
    let text = pathbar::shown(&root.join("A"));
    let target = pathbar::expand(&text, &root);
    hold(&target);
    bar_type(&mut app, &text);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Backspace);
    release(&target);
    assert!(until(&mut app, |a| a.going.is_none()));
    assert_eq!((&app.tree.root, bar_text(&app)), (&root, text.as_str()), "a new text dropped the move");
    hold(&target);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Esc);
    ctrl(&mut app, 'l');
    app.bar.as_mut().unwrap().set(text.clone());
    release(&target);
    assert!(until(&mut app, |a| a.going.is_none()));
    assert_eq!(app.tree.root, root, "Esc dropped the move");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn tab_reads_the_folder_again() {
    // a folder made after the last read is a match.
    let root = fixture("freshtab");
    let mut app = App::new(root.clone());
    bar_type(&mut app, "lo");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bar_text(&app), "lo");
    fs::create_dir_all(root.join("long_name")).unwrap();
    press(&mut app, KeyCode::Tab);
    assert!(bar_text(&app).starts_with("long_name"), "{}", bar_text(&app));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_preview_that_hangs_shows_loading_and_the_draw_reads_no_file() {
    let root = fixture("slowview");
    let mut app = App::new(root.clone());
    let file = root.join("z.toml");
    hold(&file);
    pick(&mut app, "z.toml");
    assert_eq!(app.view.as_ref().map(|v| &v.content), Some(&Content::Note("loading".into())));
    press(&mut app, KeyCode::Up);
    assert_eq!(app.tree.sel, 2, "Up works while the file loads");
    press(&mut app, KeyCode::Down);
    release(&file);
    assert!(until(&mut app, |a| a.view.as_ref().is_some_and(|v| !matches!(v.content, Content::Note(_)))));
    assert_eq!(shown(&app), "z.toml");
    // The status row takes the size from the read, so a draw makes no file call.
    fs::remove_file(&file).unwrap();
    let terminal = draw_at(&mut app, 60, 8);
    assert!(screen_row(&terminal, 7).contains("z.toml  6 B"), "{}", screen_row(&terminal, 7));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_cluster_or_a_tab_wider_than_the_pane_does_not_overflow_it() {
    // the pane has 1 to 3 cells for text.
    let show = |g: &str, x: usize, room: usize| {
        let mut out = String::from(">");
        text::show(&mut out, g, x, room);
        out[1..].to_string()
    };
    assert_eq!(show("\t", 0, 3), "   ", "a tab is cut to the pane");
    assert_eq!(show("\t", 2, 3), "  ");
    assert_eq!(show("\u{4e2d}", 1, 1), "\u{2026}", "a wide character shows as an ellipsis");
    assert_eq!(show("\u{26a0}\u{fe0f}", 0, 1), "\u{2026}");
    assert_eq!(show("\u{4e2d}", 0, 2), "\u{4e2d}");
    let root = fixture("narrow");
    fs::write(root.join("w.txt"), "a\u{4e2d}\n").unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "w.txt");
    press(&mut app, KeyCode::Right);
    let terminal = draw_at(&mut app, 8, 8);
    assert_eq!(app.layout.w, 1, "the edit pane has one cell for text");
    let y = app.layout.rows.iter().position(|r| r.1 == 1).expect("the row of the wide character shows") as u16;
    let cell = &terminal.backend().buffer()[(app.layout.x, app.layout.y + y)];
    assert_eq!(cell.symbol(), "\u{2026}", "the wide character shows in its row");
    assert!(cell.modifier.contains(Modifier::REVERSED), "the cursor on it shows");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn word_moves_find_and_a_double_click_stop_only_between_clusters() {
    // e and U+0301 are one cluster.
    let b = Buffer::new("e\u{301}x e\u{301}");
    assert_eq!(b.word(Pos::new(0, 0), true), Pos::new(0, 3), "Alt-Right");
    assert_eq!(b.word(Pos::new(0, 6), false), Pos::new(0, 4), "Alt-Left");
    assert_eq!(b.word(Pos::new(0, 3), false), Pos::new(0, 0));
    assert_eq!(b.word_at(Pos::new(0, 4)), (Pos::new(0, 4), Pos::new(0, 6)), "a double click");
    let b = Buffer::new("a\u{301}.e\u{301}");
    assert_eq!(b.word(Pos::new(0, 0), true), Pos::new(0, 2), "a cluster with a mark has the class of its letter");
    assert!(b.find("e").is_empty(), "Find does not stop inside e and its accent");
    assert_eq!(b.find("e\u{301}"), [Pos::new(0, 3)]);
    assert_eq!(Buffer::new("ee").find("e").len(), 2);
}

// Fix batch 7: file actions run on their own threads (R-F5-1 of fix 5), and frn reads each path once at a time
// (R-F5-2 and R-F5-3 of fix 5).

#[test]
fn an_open_that_hangs_shows_loading_and_a_newer_open_drops_it() {
    let root = fixture("slowopen");
    let mut app = App::new(root.clone());
    let file = root.join("z.toml");
    pick(&mut app, "z.toml");
    hold(&file);
    press(&mut app, KeyCode::Enter);
    assert!(app.doc.is_none(), "the file still loads");
    let terminal = draw_at(&mut app, 60, 8);
    assert!(screen_row(&terminal, 1).contains("loading z.toml"), "{}", screen_row(&terminal, 1));
    press(&mut app, KeyCode::Up);
    assert_eq!(app.tree.sel, 2, "Up works while the file loads");
    ctrl(&mut app, 'q');
    assert!(app.quit, "Ctrl-Q works while the file loads");
    app.quit = false;
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("a.rs")), "a newer open");
    release(&file);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("a.rs")), "the late read is dropped");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_save_that_hangs_leaves_the_keys_free_and_a_later_edit_stays_unsaved() {
    let root = fixture("slowsave");
    let file = root.join("a.rs");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "A");
    hold(&file);
    ctrl(&mut app, 's');
    ctrl(&mut app, 'q');
    assert_eq!(app.prompt, Some(Prompt::Unsaved(Then::Quit)), "Ctrl-Q asks first while the save runs");
    press(&mut app, KeyCode::Esc);
    type_text(&mut app, "B");
    assert_eq!(lines(&app)[0], "ABfn main() {}", "the keys edit while the save waits");
    release(&file);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(fs::read_to_string(&file).unwrap(), "Afn main() {}\n", "the text of the Ctrl-S key is on the disk");
    assert!(app.doc.as_ref().unwrap().buf.dirty(), "the B after the key is not saved");
    assert_eq!(app.msg.as_ref().map(|m| m.0.as_str()), Some("a.rs saved"), "the notice shows when the save ends");
    hold(&file);
    ctrl(&mut app, 's');
    type_text(&mut app, "C");
    ctrl(&mut app, 's');
    assert_eq!(waiting(&file), 1, "the second save waits for the first");
    release(&file);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(fs::read_to_string(&file).unwrap(), "ABCfn main() {}\n", "then the second save runs");
    assert!(!app.doc.as_ref().unwrap().buf.dirty());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_rename_a_new_item_and_a_delete_that_hang_leave_the_keys_free() {
    let root = fixture("slownames");
    let mut app = App::new(root.clone());
    let old = root.join("a.rs");
    hold(&old);
    app.tree.sel = 2;
    press(&mut app, KeyCode::F(2));
    press(&mut app, KeyCode::Home);
    type_text(&mut app, "b");
    press(&mut app, KeyCode::Enter);
    assert_eq!(waiting(&old), 1, "the rename runs on its thread");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.tree.sel, 3, "Down works while the rename waits");
    release(&old);
    assert!(until(&mut app, |a| names(&a.tree).contains(&"ba.rs")), "the tree shows the new name when it comes");
    let made = root.join("A").join("n.md");
    hold(&made);
    app.tree.sel = 0;
    ctrl(&mut app, 'n');
    type_text(&mut app, "n.md");
    press(&mut app, KeyCode::Enter);
    assert_eq!(waiting(&made), 1, "the new file is made on its thread");
    ctrl(&mut app, 'q');
    assert!(app.quit, "Ctrl-Q works while the new file waits");
    app.quit = false;
    release(&made);
    assert!(until(&mut app, |a| a.doc.as_ref().is_some_and(|d| d.path == made)), "the new file opens when it comes");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_check_of_the_open_file_runs_once_at_a_time_and_a_late_one_is_dropped() {
    let root = fixture("slowcheck");
    let file = root.join("a.rs");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    hold(&file);
    app.tick();
    app.tick();
    assert_eq!(waiting(&file), 1, "one check runs at a time");
    fs::write(&file, "changed\n").unwrap();
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    open_file(&mut app, "z.toml");
    release(&file);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!((lines(&app), app.msg.as_ref()), (vec!["x = 1"], None), "the late check of a.rs is dropped");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_tree_the_path_bar_and_the_preview_read_a_path_once_at_a_time() {
    let root = std::fs::canonicalize(fixture("onceread")).unwrap();
    let dir = root.join("A");
    fs::create_dir_all(dir.join("long_name")).unwrap();
    let mut app = App::new(root.clone());
    hold(&dir);
    app.tree.sel = 0;
    press(&mut app, KeyCode::Right);
    bar_type(&mut app, "A/lo");
    assert_eq!(waiting(&dir), 1, "the path bar waits for the tree read of A");
    assert_eq!(app.bar.as_ref().unwrap().hint, "", "the hint waits for the read of A too");
    press(&mut app, KeyCode::Esc);
    let file = root.join("z.toml");
    hold(&file);
    pick(&mut app, "z.toml");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Down);
    assert_eq!(waiting(&file), 1, "a new preview of the file waits for the old read");
    release(&dir);
    release(&file);
    assert!(until(&mut app, |a| a.view.as_ref().is_some_and(|v| !matches!(v.content, Content::Note(_)))));
    assert!(until(&mut app, |a| !a.busy()));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_read_of_a_folder_does_not_read_a_child_folder_that_another_read_reads() {
    let root = fixture("chainbusy");
    let dir = root.join("A");
    let mut app = App::new(root.clone());
    hold(&dir);
    app.tree.sel = 0;
    press(&mut app, KeyCode::Right);
    assert!(app.tree.loading(&dir), "A is open and loads");
    fs::write(root.join("new.txt"), "n").unwrap();
    app.tick();
    assert_eq!(waiting(&dir), 1, "the read of the root does not read A again");
    assert!(until(&mut app, |a| names(&a.tree).contains(&"new.txt")), "the root shows its new file while A waits");
    release(&dir);
    assert!(until(&mut app, |a| names(&a.tree).contains(&"inner.md")));
    let _ = fs::remove_dir_all(&root);
}

// Stalled folder and concurrent action regressions.

#[test]
fn a_save_that_waits_keeps_its_own_text_and_file_and_an_old_save_does_not_close_a_new_file() {
    // V1: the second save writes the text of its key to its own file, also after a discard. V2: the close that waited
    // for a save of a.rs does not close z.toml.
    let root = fixture("savequeue");
    let file = root.join("a.rs");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    type_text(&mut app, "A");
    hold(&file);
    ctrl(&mut app, 'q');
    confirm_prompt(&mut app, KeyCode::Char('s'));
    type_text(&mut app, "B");
    ctrl(&mut app, 's');
    type_text(&mut app, "C");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    pick(&mut app, "z.toml");
    press(&mut app, KeyCode::Enter);
    confirm_prompt(&mut app, KeyCode::Char('d'));
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("z.toml")), "D discards the C");
    type_text(&mut app, "Z");
    release(&file);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(fs::read_to_string(&file).unwrap(), "ABfn main() {}\n", "the second save wrote the text of its key");
    assert_eq!(fs::read_to_string(root.join("z.toml")).unwrap(), "x = 1\n", "z.toml is not saved");
    assert_eq!(app.doc.as_ref().map(|d| (d.path.clone(), d.buf.dirty())), Some((root.join("z.toml"), true)));
    assert_eq!((app.prompt.as_ref(), app.quit), (None, false), "no prompt and no quit for z.toml");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_late_check_does_not_reload_a_file_that_opened_again() {
    // V3: the check read the old text before the file closed and opened again.
    let root = fixture("latecheck");
    let file = root.join("a.rs");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    fs::write(&file, "one\n").unwrap();
    hold(&file);
    app.tick();
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    open_file(&mut app, "z.toml");
    release_and_wait(&file);
    fs::write(&file, "second\n").unwrap();
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    open_file(&mut app, "a.rs");
    assert_eq!(lines(&app), ["second"]);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(lines(&app), ["second"], "the late check of the old text is dropped");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_newest_of_two_opens_of_one_file_wins() {
    // V4: the first read took the old text, the second read the new text.
    let root = fixture("twoopens");
    let file = root.join("z.toml");
    let mut app = App::new(root.clone());
    pick(&mut app, "z.toml");
    hold(&file);
    press(&mut app, KeyCode::Enter);
    release_and_wait(&file);
    hold(&file);
    press(&mut app, KeyCode::Enter);
    fs::write(&file, "y = 22\n").unwrap();
    release(&file);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(lines(&app), ["y = 22"], "the result of the newer open stays");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_new_file_that_comes_after_a_newer_open_does_not_open() {
    // V5.
    let root = fixture("lateopen");
    let mut app = App::new(root.clone());
    let made = root.join("A").join("n.md");
    hold(&made);
    app.tree.sel = app.tree.rows.iter().position(|r| r.name == "A").unwrap();
    ctrl(&mut app, 'n');
    type_text(&mut app, "n.md");
    press(&mut app, KeyCode::Enter);
    open_file(&mut app, "a.rs");
    release(&made);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(made.is_file() && names(&app.tree).contains(&"n.md"), "the tree shows the new file");
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(root.join("a.rs")), "a.rs stays open");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn calls_that_wait_for_a_path_run_in_order_after_the_call_that_uses_it() {
    // V7: the hand-off from `now` to the calls that `spawn` puts in the queue.
    let key = fixture("queue").join("q");
    let (tx, rx) = std::sync::mpsc::channel();
    let got = crate::slow::now(&key, || {
        for n in 0..3 {
            let tx = tx.clone();
            crate::slow::spawn(&key, move || tx.send(n).unwrap());
        }
        assert!(crate::slow::now(&key, || ()).is_none(), "the path is in use");
        "first"
    });
    assert_eq!(got, Some("first"));
    let order: Vec<i32> = (0..3).map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
    assert_eq!(order, [0, 1, 2], "the waiting calls run in order");
    let end = Instant::now() + Duration::from_secs(5);
    while crate::slow::now(&key, || ()).is_none() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(crate::slow::now(&key, || ()).is_some(), "then the path is free");
    let _ = fs::remove_dir_all(key.parent().unwrap());
}

// Freeze, crash, and stale-file regression tests.

#[test]
fn a_late_rename_moves_the_preview_with_the_selection() {
    // X5: Enter then opens the selected file.
    let root = fixture("laterename");
    let a = root.join("a.rs");
    let mut app = App::new(root.clone());
    pick(&mut app, "a.rs");
    hold(&a);
    press(&mut app, KeyCode::F(2));
    let (_, bar) = app.naming.as_mut().unwrap();
    bar.set("c.rs".into());
    press(&mut app, KeyCode::Enter);
    pick(&mut app, "z.toml");
    release(&a);
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("c.rs"));
    assert_eq!(shown(&app), "c.rs", "the preview shows the selected file");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_n_and_f2_keep_a_final_space() {
    let root = fixture("finalspace");
    let mut app = App::new(root.clone());
    app.tree.sel = 2;
    ctrl(&mut app, 'n');
    type_text(&mut app, "new ");
    press(&mut app, KeyCode::Enter);
    assert!(root.join("new ").is_file());
    assert!(!root.join("new").exists());
    app.focus = Focus::Tree;
    app.tree.sel = app.tree.rows.iter().position(|r| r.name == "z.toml").unwrap();
    press(&mut app, KeyCode::F(2));
    let (_, bar) = app.naming.as_mut().unwrap();
    bar.set("y.toml ".into());
    press(&mut app, KeyCode::Enter);
    assert!(!root.join("y.toml").exists());
    assert!(root.join("y.toml ").is_file(), "{:?}", app.msg);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_wheel_after_an_open_of_a_file_that_got_shorter_does_not_panic() {
    // X9: the open file starts at the scroll of the preview only while that line is in the text.
    let root = fixture("shorter");
    let f = root.join("long.txt");
    fs::write(&f, (0..200).map(|i| format!("line {i}\n")).collect::<String>()).unwrap();
    let mut app = App::new(root.clone());
    pick(&mut app, "long.txt");
    draw_at(&mut app, 80, 24);
    for _ in 0..40 {
        mouse(&mut app, MouseEventKind::ScrollDown, 50, 5);
    }
    fs::write(&f, "one\n").unwrap();
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    mouse(&mut app, MouseEventKind::ScrollDown, 50, 5);
    draw_at(&mut app, 80, 24);
    let doc = app.doc.as_ref().unwrap();
    assert!(doc.top < doc.buf.lines.len());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_late_ctrl_n_leaves_the_edit_pane_on_the_file_that_opened_after_it() {
    // X15.
    let root = fixture("latenewpane");
    let mut app = App::new(root.clone());
    let made = root.join("A").join("n.md");
    hold(&made);
    app.tree.sel = app.tree.rows.iter().position(|r| r.name == "A").unwrap();
    ctrl(&mut app, 'n');
    type_text(&mut app, "n.md");
    press(&mut app, KeyCode::Enter);
    open_file(&mut app, "a.rs");
    release(&made);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.doc_shown() && app.focus == Focus::Edit, "a.rs stays in the edit pane");
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(lines(&app)[0], "wfn main() {}");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn a_slow_open_keeps_the_ctrl_f_field_and_the_click_place() {
    // X16.
    let root = fixture("slowseek");
    let z = root.join("z.toml");
    let mut app = App::new(root.clone());
    pick(&mut app, "z.toml");
    hold(&z);
    ctrl(&mut app, 'f');
    release(&z);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.seek.is_some() && app.doc_shown(), "the find field opens with the file");
    type_text(&mut app, "1");
    assert_eq!(lines(&app), ["x = 1"], "the key goes to the field");
    press(&mut app, KeyCode::Esc);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    open_file(&mut app, "a.rs");
    app.focus = Focus::Tree;
    pick(&mut app, "z.toml");
    draw_at(&mut app, 80, 24);
    let (x, y) = (app.layout.x + 2, app.layout.y);
    hold(&z);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
    release(&z);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.doc_shown());
    assert_eq!(app.doc.as_ref().unwrap().buf.cur, Pos::new(0, 2), "the cursor goes to the click place");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_save_after_the_file_passed_16_mb_does_not_ask_again() {
    // X19.
    let root = fixture("over16");
    let f = root.join("big.txt");
    fs::write(&f, format!("{}\n", "a".repeat(63)).repeat(16 * 1024 * 1024 / 64)).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "big.txt");
    assert!(until(&mut app, |a| a.doc_shown()));
    press(&mut app, KeyCode::Char('x'));
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert_eq!(fs::metadata(&f).unwrap().len(), 16 * 1024 * 1024 + 1);
    press(&mut app, KeyCode::Char('y'));
    ctrl(&mut app, 's');
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.prompt.is_none(), "no overwrite question: {:?}", app.msg);
    assert_eq!(fs::metadata(&f).unwrap().len(), 16 * 1024 * 1024 + 2);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn f2_on_the_open_file_with_edits_gives_no_changed_on_disk() {
    // X20: on Linux the rename moves the change time of the file.
    let root = fixture("renameedited");
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    press(&mut app, KeyCode::Char('w'));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    std::thread::sleep(Duration::from_millis(20));
    press(&mut app, KeyCode::F(2));
    let (_, bar) = app.naming.as_mut().unwrap();
    bar.set("c.rs".into());
    press(&mut app, KeyCode::Enter);
    assert!(root.join("c.rs").is_file());
    app.tick();
    assert!(until(&mut app, |a| !a.busy()));
    let doc = app.doc.as_ref().unwrap();
    assert!(doc.path.ends_with("c.rs") && !doc.changed, "no false changed on disk");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_link_is_checked_as_a_slow_call_on_the_link() {
    // X30: the check of a link follows it, so it takes the link path like any other slow call.
    let root = fixture("linkdir");
    let (file, dir) = (root.join("F"), root.join("L"));
    let made = std::os::unix::fs::symlink(root.join("a.rs"), &file)
        .and_then(|()| std::os::unix::fs::symlink(root.join("A"), &dir));
    assert!(made.is_ok());
    hold(&file);
    let mut tree = Tree::new(root.clone());
    assert_eq!(waiting(&file), 1, "the check of the link waits for its path");
    release(&file);
    let end = Instant::now() + Duration::from_secs(5);
    while !tree.rows.iter().any(|r| r.name == "F") && Instant::now() < end {
        tree.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(tree.rows.iter().any(|r| r.name == "F" && !r.dir), "the link to a file shows as a file");
    assert!(tree.rows.iter().any(|r| r.name == "L" && r.dir), "the link to a folder shows as a folder");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_n_finds_the_letter_case_also_while_another_call_uses_the_root() {
    // X31.
    let root = std::fs::canonicalize(fixture("newcasebusy")).unwrap();
    let mut app = App::new(root.clone());
    app.tree.sel = 2;
    ctrl(&mut app, 'n');
    type_text(&mut app, "A/new.md");
    hold(&root);
    app.tree.build();
    press(&mut app, KeyCode::Enter);
    release(&root);
    assert!(until(&mut app, |a| !a.busy()));
    let made = root.join("A").join("new.md");
    assert_eq!(app.doc.as_ref().map(|d| d.path.clone()), Some(made));
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("new.md"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_path_bar_move_to_the_folder_of_the_open_file_keeps_it_in_the_edit_pane() {
    // X32.
    let root = std::fs::canonicalize(fixture("barkeeps")).unwrap();
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub").join("a.txt"), "a\n").unwrap();
    fs::write(root.join("sub").join("z.txt"), "z\n").unwrap();
    let mut app = App::new(root.clone());
    app.tree.sel = app.tree.rows.iter().position(|r| r.name == "sub").unwrap();
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.busy()));
    open_file(&mut app, "z.txt");
    bar_type(&mut app, "sub");
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy()));
    assert!(app.tree.root.ends_with("sub") && app.doc_shown(), "the edit pane keeps z.txt");
    assert_eq!(app.tree.selected().map(|r| r.name.as_str()), Some("z.txt"), "the tree selects it");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_start_folder_that_does_not_answer_ends_frn_with_an_error() {
    // X21.
    let root = fixture("startslow");
    hold(&root);
    let got = crate::start(root.as_os_str(), Duration::from_millis(100));
    release(&root);
    assert_eq!(got, Err("the start folder does not answer".to_string()));
    let got = crate::start(root.as_os_str(), Duration::from_secs(5)).unwrap();
    let canon = std::fs::canonicalize(&root).unwrap();
    assert_eq!(got.root, canon);
    assert_eq!(got.open, None);
    assert!(got.root_pin.as_ref().is_some_and(|p| p.real == canon), "startup must carry verified root_pin");
    let _ = fs::remove_dir_all(&root);
}
