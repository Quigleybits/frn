use super::*;

#[cfg(feature = "git")]
#[test]
fn explicit_diff_and_log_skip_gutter_wait_while_edits_keep_it() {
    let root = fixture("w1wait");
    let gate = root.join("gate");
    let _unhold = Unhold(gate.clone());
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    git_idle(&mut app);
    (app.git.source, app.git.settled) = (Some(git::Source::default()), true);
    app.arm_gutter();
    type_text(&mut app, "x");
    app.poll_gutter();
    assert!(app.wake_in(Instant::now()).is_some_and(|d| d > Duration::from_millis(40)), "edit keeps 100 ms debounce");
    assert!(app.git.gutter.starts.is_empty(), "edit did not start before debounce");
    // Alt-D starts on the very first poll with a free slot.
    app.key(G2B_ALT_D);
    let tag_d = app.gutter_tag().unwrap();
    app.poll_gutter();
    assert_eq!(app.git.gutter.starts, vec![tag_d], "Alt-D admitted on first poll");
    g2a_until(&mut app, |app| app.git.gutter_free());
    // Tab starts on the very first poll with a free slot, and a superseded Tab keeps the permit through reap.
    hold(&gate);
    app.git.gutter.hooks.0 = Some(gate.clone());
    press(&mut app, KeyCode::Tab);
    let tag_t1 = app.gutter_tag().unwrap();
    app.poll_gutter();
    assert_eq!(app.git.gutter.starts.last(), Some(&tag_t1), "Tab admitted on first poll");
    g2a_until(&mut app, |_| waiting(&gate) > 0);
    press(&mut app, KeyCode::Tab);
    let tag_t2 = app.gutter_tag().unwrap();
    assert_ne!(tag_t2, tag_t1);
    app.poll_gutter();
    app.git.gutter.run.as_mut().unwrap().1 = git::Deadline::at(0);
    g2a_until(&mut app, |app| app.git.gutter.run.is_none());
    assert!(!app.git.gutter_free() && app.git.gutter.starts.last() == Some(&tag_t1), "superseded Tab holds permit");
    release(&gate);
    g2a_until(&mut app, |app| app.git.gutter.starts.last() == Some(&tag_t2) && app.git.gutter_free());
    // Alt-L starts on the very first poll with a free slot.
    press(&mut app, KeyCode::Esc);
    app.key(G5B_ALT_L);
    app.poll_gutter();
    assert_eq!(app.git.gutter.starts.last(), app.gutter_tag().as_ref(), "Alt-L admitted on first poll");
    g2a_until(&mut app, |app| app.git.gutter_free());
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[cfg(feature = "extras")]
#[test]
fn state_after_matches_line_across_languages_and_unicode() {
    use Lang::*;
    use State::*;
    let states = [
        Normal,
        Block,
        Str('"'),
        Str('\''),
        Triple('"'),
        Triple('\''),
        Raw(0),
        Raw(1),
        Raw(2),
        Fence('`', 3),
        Fence('~', 4),
    ];
    let long_raw = format!("r{}\"", "#".repeat(256));
    let lines = [
        r###"fn f() { let s = "a\"b\\"; } // "open"###,
        r###"let x = r"raw" + r#"a"# + br##"b" + cr#"c"###,
        r###"let u = πr#"not_raw + —r#"is_raw + foo_r#"not_raw + 0r#"not_raw"###,
        r###"let k = r#"a"#r#"b + r#"a"##" + 'r#"is_raw + a/r#"is_raw + /* x */r#"is_raw"###,
        r###"match c { '—'|'"' => '\u{10FFFF}', '\'' => '\u{0010FFFF}', '\\' => '\é', _ => 'a }"###,
        "/* block — open",
        "close */ \"str — open\\",
        "\"\"\"triple \\\"\"\" and \\é\"\"\"",
        "'''single \\' triple''' # comment",
        "  [section] # \"open",
        "echo\u{00a0}# \"open",
        "echo $# a#b 'a\\' \"open",
        "``` rust",
        "~~~~",
        "``` trailing",
        r#"{"k": "v\"—", "n": true}"#,
        &long_raw,
    ];
    for lang in [Rust, Python, Markdown, Json, Toml, Shell] {
        for &st in &states {
            if lang == Json && st != Normal {
                continue;
            }
            for &text in &lines {
                let got = (syntax::state_after(lang, text, st), syntax::line(lang, text, st).1);
                assert_eq!(got.0, got.1, "{lang:?} {st:?} {text:?}");
            }
        }
    }
}

#[cfg(feature = "git-write")]
#[test]
fn diff_fast_path_and_stage_snap_single_cat_file() {
    let no = &|| false;
    assert_eq!(crate::diff::rows(b"a\nb\n", b"a\nb\n", no), Some(vec![]));
    assert_eq!(crate::diff::hunks(b"a\nb\n", b"a\nb\n", &|| true), None, "cancel still honored");
    assert_eq!(crate::diff::rows(b"a\0\n", b"a\0\n", no), None, "NUL rejected on equal sides");
    assert_eq!(crate::diff::rows(b"\xff", b"\xff", no), None, "invalid UTF-8 rejected on equal sides");
    let over_rec = "\n".repeat(crate::diff::RECORDS + 1);
    assert_eq!(crate::diff::hunks(over_rec.as_bytes(), over_rec.as_bytes(), no), None, "record cap on equal sides");
    let p = crate::stage::patch(b"f.rs", b"a\nb", b"a\nB", 1, true).unwrap();
    let ps = String::from_utf8(p).unwrap();
    assert!(ps.contains("-b\n\\ No newline at end of file\n+B\n\\ No newline at end of file\n"), "{ps}");
    assert!(crate::stage::patch(b"f", b"a", b"b", 0, true).is_none());
    assert!(crate::stage::patch(b"f", b"a", b"b", 2, true).is_none());
    let second = crate::stage::patch(b"dir/a\t\"\\\xff", b"a\nb\nc\n", b"x\ny\nb\nz\n", 2, false).unwrap();
    let second = String::from_utf8(second).unwrap();
    assert!(second.starts_with("diff --git \"a/dir/a\\011\\\"\\\\\\377\" "), "{second}");
    assert!(second.ends_with("@@ -3,2 +3,2 @@\n b\n-c\n+z\n"), "{second}");
    // Mock stage::snap mode 1 with equal blob OID but changed mode: cat-file runs once, both modes kept.
    let root = fixture("w4snap");
    let oid = "a".repeat(40);
    let cats = std::cell::Cell::new(0usize);
    let out = |b: Vec<u8>| {
        Ok(crate::spawn::Output { status: crate::spawn::ExitStatus::from_raw(0), stdout: b, stderr: vec![] })
    };
    let run = |args: &[&str], _: &[&std::ffi::OsStr], _: Option<fs::File>| match args[0] {
        "rev-parse" => out(format!("{oid}\n").into_bytes()),
        "ls-tree" => out(format!("100644 blob {oid}\ta.rs\0").into_bytes()),
        "ls-files" => out(format!("H 100755 {oid} 0\ta.rs\0").into_bytes()),
        "config" => out(b"true\n".to_vec()),
        "cat-file" => (cats.set(cats.get() + 1), out(b"hello\n".to_vec())).1,
        _ => out(vec![]),
    };
    let snap = crate::stage::snap(&run, &root, "a.rs".as_ref(), 1, true).unwrap();
    assert_eq!(cats.get(), 1, "mode 1 reuses single cat-file when HEAD and index share blob OID");
    let [Some((old_mode, old)), Some((new_mode, new))] = snap.sides else { panic!("missing side") };
    assert_eq!((old_mode.as_str(), new_mode.as_str()), ("100644", "100755"));
    assert_eq!(old.as_slice(), b"hello\n");
    assert_eq!(new.as_slice(), b"hello\n");
    assert!(std::rc::Rc::ptr_eq(&old, &new));
}

#[test]
fn buffer_find_ascii_case_insensitive_parity() {
    let b = Buffer::new("Return return RETURN\naAaA\nfoo_1 FOO_1\ncafe\u{301} Return\n");
    assert_eq!(b.find("return"), [Pos::new(0, 0), Pos::new(0, 7), Pos::new(0, 14), Pos::new(3, 6)]);
    assert_eq!(b.find("AA"), [Pos::new(1, 0), Pos::new(1, 2)]);
    assert_eq!(b.find("a"), [Pos::new(1, 0), Pos::new(1, 1), Pos::new(1, 2), Pos::new(1, 3), Pos::new(3, 1)]);
    assert_eq!(b.find("foo_1"), [Pos::new(2, 0), Pos::new(2, 6)]);
    // The last byte of the query is punctuation, even though '[' and '{' also differ by bit 5.
    assert_eq!(Buffer::new("x[X{").find("x{"), [Pos::new(0, 2)]);
    assert!(Buffer::new("pure ascii line").find("é").is_empty());
    assert!(b.find("").is_empty());
    // Long ASCII queries (> 64 B) use KMP with ASCII folding and leftmost non-overlapping matches.
    assert_eq!(Buffer::new(&"A".repeat(200)).find(&"aA".repeat(40)), [Pos::new(0, 0), Pos::new(0, 80)]);
    let long = format!("{}X", "Ab".repeat(40));
    let hay = format!("{}x{}y{}", "aB".repeat(40), long.to_lowercase(), long.to_uppercase());
    assert_eq!(Buffer::new(&hay).find(&long), [Pos::new(0, 0), Pos::new(0, 81), Pos::new(0, 163)]);
    let t = Instant::now();
    assert!(Buffer::new(&"a".repeat(200_000)).find(&format!("{}b", "A".repeat(100_000))).is_empty());
    assert!(t.elapsed() < Duration::from_secs(2), "long ASCII KMP must not stall: {:?}", t.elapsed());
}

#[cfg(feature = "git")]
#[test]
fn cached_gutter_checks_path_and_deadline() {
    let root = fs::canonicalize(fixture("w5guard")).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    git_idle(&mut app);
    let source = git::Source { id: (root.clone(), PathBuf::new(), None) };
    (app.git.source, app.git.settled, app.git.limit) = (Some(source.clone()), true, Some(Duration::ZERO));
    let t0 = app.gutter_tag().unwrap();
    let key = (source, vec![], app.git.pubs, (t0.0, t0.1, t0.2, t0.3, t0.4, 0));
    for base in [git::HeadBase::Off, git::HeadBase::Empty, git::HeadBase::Blob(std::sync::Arc::from(&b"old\n"[..]))] {
        (app.git.gutter.base, app.git.gutter.got) = (Some((key.clone(), base)), None);
        let tag = (type_text(&mut app, "x"), app.gutter_tag().unwrap()).1;
        assert!(!app.git.gutter_start(0, tag.clone(), Some(Some(std::sync::Arc::from("x\n"))), None));
        g2a_until(&mut app, |app| app.git.gutter.got.is_some() && app.git.gutter_free());
        assert_eq!(app.git.gutter.got.clone(), Some((tag, None)), "expired deadline drops cached result");
    }
    (app.git.limit, app.git.gutter.base) =
        (None, Some((key, git::HeadBase::Blob(std::sync::Arc::from(&b"old\n"[..])))));
    let tag = (type_text(&mut app, "y"), app.gutter_tag().unwrap()).1;
    assert!(!app.git.gutter_start(0, tag, Some(Some(std::sync::Arc::from("xy\n"))), None));
    g2a_until(&mut app, |app| g2a_gut(app) == g2a_marks(&[0]) && app.git.gutter_free());
    fs::remove_file(root.join("a.rs")).unwrap();
    std::os::unix::fs::symlink("z.toml", root.join("a.rs")).unwrap();
    let tag = (app.git.gutter.got = None, type_text(&mut app, "z"), app.gutter_tag().unwrap()).2;
    assert!(!app.git.gutter_start(0, tag.clone(), Some(Some(std::sync::Arc::from("xyz\n"))), None));
    g2a_until(&mut app, |app| app.git.gutter.got.is_some() && app.git.gutter_free());
    assert_eq!((app.git.gutter.got.clone(), g2a_gut(&app)), (Some((tag, None)), None), "symlink refused on cache hit");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[cfg(feature = "git")]
#[test]
fn g2a_w5_editor_head_base_cache_reuses_on_edits_and_invalidates() {
    let root = fixture("g2aw5cache");
    within(&spawned(move || {
        let Some(root) = g1_repo(root) else { return };
        git::STARTED.lock().unwrap().push((root.clone(), Vec::new()));
        let mut app = App::new_at(root.clone(), Some((root.join("z.toml"), None)));
        // Opening and editing before pressing F6 starts no hidden HEAD gutter jobs.
        g2a_until(&mut app, |app| app.doc.is_some() && app.git.settled && !app.git.busy());
        let count = || {
            let log = git::STARTED.lock().unwrap();
            let cmds = &log.iter().find(|r| r.0 == root).unwrap().1;
            cmds.iter().filter(|s| ["check-attr", "ls-tree", "cat-file"].contains(&s.as_str())).count()
        };
        let idle_due = Instant::now() + Duration::from_millis(160);
        g2a_until(&mut app, |_| Instant::now() >= idle_due);
        assert_eq!(count(), 0, "opening a file before F6 must start zero gutter git commands");
        assert!(app.git.gutter.starts.is_empty(), "lazy gutter stays unarmed before F6");
        // First F6 arms the gutter, runs immediately, and settles hunks.
        press(&mut app, KeyCode::F(6));
        g2a_until(&mut app, |app| g2a_gut(app) == g2a_marks(&[]) && !app.git.busy() && app.git.gutter_free());
        let before = count();
        assert!(before >= 3, "initial F6 gutter read ran git: {before}");
        type_text(&mut app, "x");
        g2a_until(&mut app, |app| g2a_gut(app) == g2a_marks(&[0]) && app.git.gutter_free());
        let s = app.git.gutter.starts.len();
        press(&mut app, KeyCode::Enter);
        g2a_until(&mut app, |app| app.git.gutter.starts.len() > s && app.git.gutter_free());
        assert_eq!(count(), before, "edits reuse cached HEAD base with zero git spawns");
        assert_eq!(g2a_gut(&app), g2a_marks(&[0]));
        // An unchanged idle base poll keeps `pubs` and `gutter.base` intact and backs off poll interval to 60s.
        let (pubs, s) = (app.git.pubs, app.git.gutter.starts.len());
        app.git.start(&root);
        g2a_until(&mut app, |app| !app.git.busy());
        assert_eq!(app.git.pubs, pubs, "unchanged base run must not bump pubs");
        assert_eq!(app.git.gutter.starts.len(), s, "unchanged base run must not restart gutter");
        assert_eq!(count(), before, "unchanged base run keeps cached HEAD base with zero git spawns");
        assert_eq!(app.git_interval(), crate::app::GIT_IDLE, "unchanged poll backs off to 60s");
        // Focus return (or a real repo change) invalidates cached HEAD base and resets interval to 5s.
        app.focus_gained();
        assert_eq!(app.git_interval(), crate::app::GIT_EVERY, "focus return resets git interval to 5s");
        g2a_until(&mut app, |app| app.git.pubs > pubs && app.git.gutter.starts.len() > s && app.git.gutter_free());
        assert!(count() >= before + 3, "changed/focus-in base publication invalidates cached HEAD base");
    }));
}

#[test]
fn prepared_filter_equivalence() {
    fn ref_match(name: &str, filter: &str) -> bool {
        if filter.is_empty() {
            return true;
        }
        let (nl, fl) = (name.to_lowercase(), filter.to_lowercase());
        if fl.contains('*') {
            let mut rest = nl.as_str();
            fl.split('*').all(|p| rest.find(p).map(|i| rest = &rest[i + p.len()..]).is_some())
        } else {
            nl.contains(&fl)
        }
    }
    let long_ascii = format!("{}Z.rs", "a".repeat(300));
    let long_lower = format!("{}z.rs", "a".repeat(300));
    let names_list = [
        "",
        "a",
        "A",
        "a.rs",
        "Main.RS",
        "foo.z",
        "FOO.Z",
        "Makefile",
        "report_2026.pdf",
        &long_ascii,
        &long_lower,
        "cafe\u{301}.rs",
        "ÜBER_Файл.RS",
        "\u{212a}elvin.txt",
        "straße.md",
        "日本語_Test.z",
        "a*b*c.rs",
    ];
    let stars8 = format!("{}z", "*".repeat(8));
    let long_stars = format!("a{}b{}rs", "*".repeat(256), "*".repeat(256));
    let filters = [
        "",
        "*",
        "**",
        "***",
        "a",
        "A",
        ".",
        "*.rs",
        "*.z",
        "*.",
        "***.",
        "***a***",
        "a**b",
        "*a*b*",
        "re*20*.pdf",
        "über",
        "файл",
        "\u{212a}",
        "k",
        "日*z",
        "*日*",
        "e\u{301}",
        "*missing*",
        &stars8,
        &long_stars,
    ];
    for &name in &names_list {
        for &f in &filters {
            let got = crate::tree::matches_filter(name, &f.to_lowercase());
            let want = ref_match(name, f);
            assert_eq!(got, want, "name={name:?} filter={f:?}");
        }
    }
    // End-to-end Tree rebuild check with broad `*`, `*.rs`, narrow `*.z`, and Unicode filter.
    let root = fixture("w2a-n09");
    for f in ["alpha.z", "BETA.Z", "ümlaut.rs", "日本語.z"] {
        fs::write(root.join(f), "").unwrap();
    }
    let mut tree = Tree::new(root.clone());
    for _ in 0..200 {
        if !tree.busy() {
            break;
        }
        tree.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    tree.select_root();
    for (filt, expect_has, expect_no) in [
        ("*", "a.rs", ""),
        ("*.rs", "ümlaut.rs", "alpha.z"),
        ("*.z", "BETA.Z", "a.rs"),
        ("ümlaut", "ümlaut.rs", "a.rs"),
        ("日本", "日本語.z", "alpha.z"),
    ] {
        tree.set_filter(filt.into());
        wait_filter(&mut tree);
        let shown = names(&tree);
        assert!(shown.contains(&expect_has), "{filt}: {shown:?}");
        if !expect_no.is_empty() {
            assert!(!shown.contains(&expect_no), "{filt}: {shown:?}");
        }
    }
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "watch")]
#[test]
fn watch_sync_gating_and_invalidation() {
    let _w2a = w2a_hold_guard();
    let root = fs::canonicalize(fixture("w2a-n10")).unwrap();
    let dir_a = root.join("dir_a");
    let dir_b = root.join("dir_b");
    let (dir_upper_a, sub) = (root.join("A"), root.join("A/sub"));
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();
    fs::create_dir_all(&sub).unwrap();
    fs::write(dir_a.join("f.txt"), "one\n").unwrap();
    fs::write(dir_b.join("f.txt"), "two\n").unwrap();
    std::os::unix::fs::symlink(&dir_a, root.join("link")).unwrap();
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.tree.busy()));
    let Some(mut w) = crate::watch::Watcher::new() else { return };
    let (mut resync, mut stamp) = (true, None);
    // Initial sync runs; subsequent redraws with unchanged targets skip sync.
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp), "initial sync runs");
    // A closed folder takes no watch: the tree shows none of its items.
    assert!(!resync && w.fully_watched() && !w.watching(&dir_upper_a) && !w.watching(&sub));
    assert!(!crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp), "unchanged redraw skips sync");
    // Timestamp-only file write in root does not bump watch_gen or trigger resync.
    let gen0 = app.tree.watch_gen;
    fs::write(root.join("a.rs"), "fn main() { /* edited */ }\n").unwrap();
    app.tree.refresh();
    assert!(until(&mut app, |a| !a.tree.busy()));
    assert_eq!(app.tree.watch_gen, gen0, "same stamp paths keep watch_gen");
    assert!(!crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    // Opening a folder adds its listing -> bumps watch_gen -> sync runs and watches A, not its closed child A/sub.
    pick(&mut app, "A");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy()));
    assert_ne!(app.tree.watch_gen, gen0);
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp), "added listing triggers sync");
    assert!(w.watching(&dir_upper_a) && !w.watching(&sub));
    assert!(!crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    // Closing A prunes its listing -> bumps watch_gen -> sync runs and unwatches A.
    let gen1 = app.tree.watch_gen;
    pick(&mut app, "A");
    press(&mut app, KeyCode::Left);
    assert_ne!(app.tree.watch_gen, gen1);
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp), "pruned listing triggers sync");
    assert!(!w.watching(&dir_upper_a));
    // Open `link` first and sync to baseline, then isolate ordered doc/pending_view/view parent changes with fixed watch_gen.
    pick(&mut app, "link");
    press(&mut app, KeyCode::Right);
    assert!(until(&mut app, |a| !a.tree.busy() && a.tree.row_index(&root.join("link/f.txt")).is_some()));
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp), "opening link triggers sync");
    assert!(!crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    let gen_fixed = app.tree.watch_gen;
    // 1. Preview (`view`) parent change alone (root -> link) with watch_gen fixed.
    app.tree.sel = 1 + app.tree.row_index(&root.join("link/f.txt")).unwrap();
    press(&mut app, KeyCode::Up);
    assert!(until(&mut app, |a| a.view.as_ref().is_some_and(|v| v.path == root.join("link/f.txt"))));
    assert_eq!(app.tree.watch_gen, gen_fixed, "preview parent change keeps watch_gen fixed");
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp), "view parent change triggers sync");
    assert!(!crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    // 2. Opening doc clears view (doc: None -> link, view: link -> None) with watch_gen fixed.
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && !a.tree.busy() && doc_is(a, "f.txt")));
    assert_eq!(app.tree.watch_gen, gen_fixed, "opening doc keeps watch_gen fixed");
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp), "doc+view change triggers sync");
    assert!(!crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    // 3. Isolated document-only parent change with rendered preview intact and watch_gen fixed.
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    open_file(&mut app, "a.rs");
    assert!(until(&mut app, |a| !a.busy() && !a.tree.busy() && doc_is(a, "a.rs")));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    pick(&mut app, "z.toml");
    assert!(until(&mut app, |a| a.view.as_ref().is_some_and(|v| v.path == root.join("z.toml"))));
    assert_eq!(app.tree.watch_gen, gen_fixed);
    assert_eq!(app.watch_parents(), [Some(root.as_path()), None, Some(root.as_path())]);
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp), "doc+view parent reset triggers sync");
    assert!(!crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    app.doc.as_mut().unwrap().path = root.join("link/f.txt");
    assert_eq!(app.tree.watch_gen, gen_fixed, "doc-only parent change keeps watch_gen fixed");
    assert_eq!(app.view.as_ref().map(|v| v.path.as_path()), Some(root.join("z.toml").as_path()));
    assert_eq!(app.watch_parents(), [Some(root.join("link").as_path()), None, Some(root.as_path())]);
    assert!(
        crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp),
        "isolated doc-only parent change triggers sync"
    );
    assert!(!crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    app.doc.as_mut().unwrap().path = root.join("a.rs");
    assert_eq!(app.tree.watch_gen, gen_fixed);
    assert_eq!(app.view.as_ref().map(|v| v.path.as_path()), Some(root.join("z.toml").as_path()));
    assert_eq!(app.watch_parents(), [Some(root.as_path()), None, Some(root.as_path())]);
    assert!(
        crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp),
        "isolated doc-only parent restore triggers sync"
    );
    assert!(!crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    // 4. Ordered doc/pending_view/view parent changes with watch_gen fixed.
    // Hold link/f.txt so preview_in_test(ZERO) populates pending_view ([root, link, root]) while watch_gen stays fixed.
    let link_f = root.join("link/f.txt");
    let _hlf = (Unhold(link_f.clone()), hold(&link_f));
    app.tree.sel = app.tree.row_index(&link_f).unwrap();
    app.preview_in_test(Duration::ZERO);
    assert_eq!(app.tree.watch_gen, gen_fixed, "pending_view parent change keeps watch_gen fixed");
    assert_eq!(app.watch_parents(), [Some(root.as_path()), Some(root.join("link").as_path()), Some(root.as_path())]);
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp), "pending_view parent change triggers sync");
    assert!(!crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    release(&link_f);
    assert!(until(&mut app, |a| a.watch_parents()[1].is_none()
        && a.watch_parents()[2] == Some(root.join("link").as_path())));
    assert_eq!(app.tree.watch_gen, gen_fixed);
    assert!(crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp), "pending_view -> view move triggers sync");
    assert!(!crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    // Ordered swap: [root, None, link] -> [link, None, root] with watch_gen fixed.
    press(&mut app, KeyCode::Enter);
    assert!(until(&mut app, |a| !a.busy() && !a.tree.busy() && doc_is(a, "f.txt")));
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    pick(&mut app, "a.rs");
    assert!(until(&mut app, |a| a.view.as_ref().is_some_and(|v| v.path == root.join("a.rs"))));
    assert_eq!(app.tree.watch_gen, gen_fixed);
    assert_eq!(app.watch_parents(), [Some(root.join("link").as_path()), None, Some(root.as_path())]);
    assert!(
        crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp),
        "ordered doc/view parent swap triggers sync"
    );
    assert!(!crate::sync_watches(&mut w, &mut app, &mut resync, &mut stamp));
    assert!(w.watching(&root.join("link")));
    // Symlink swap of watched folder `link` -> `dir_b`: drive topology rearm through production `watch_pass`.
    let tmp = root.join("link_new");
    std::os::unix::fs::symlink(&dir_b, &tmp).unwrap();
    fs::rename(&tmp, root.join("link")).unwrap();
    let (mut held, mut last_tick) = (None, Instant::now());
    let passed = crate::watch_pass(&mut w, &mut app, true, &mut held, &mut resync, &mut last_tick);
    assert!(passed.is_some() && held.is_none() && !resync, "watch_pass rearmed topology cleanly");
    assert!(w.fully_watched() && w.watching(&root.join("link")));
    fs::write(dir_b.join("f.txt"), "two-updated\n").unwrap();
    let hit2 = w.drain();
    assert!(hit2.dirs.is_empty(), "content-only modify on existing file must not mark folder dirty (S0)");
    assert!(
        hit2.files.iter().any(|p| p == &root.join("link").join("f.txt")),
        "swapped link receives content events from dir_b: {:?}",
        hit2.files
    );
    fs::write(dir_b.join("created.txt"), "new\n").unwrap();
    let hit3 = w.drain();
    assert!(hit3.dirs.iter().any(|p| p == &root.join("link")), "swapped link receives structural events from dir_b");
    let _ = (app.git.quit(), fs::remove_dir_all(&root));
}

#[cfg(feature = "extras")]
#[test]
fn lexer_differential_parity() {
    use Lang::*;
    use State::*;
    // Independent Vec<char> reference lexer (including Markdown) for differential token + state checking.
    fn ref_markdown(text: &str, state: State) -> (Vec<Token>, State) {
        let c: Vec<char> = text.chars().collect();
        let lead = c.iter().take_while(|ch| ch.is_whitespace()).count();
        let trimmed = &c[lead..];
        let mark = trimmed.first().copied().filter(|&m| m == '`' || m == '~');
        let run = mark.map_or(0, |m| trimmed.iter().take_while(|&&ch| ch == m).count());
        match (state, mark) {
            (Fence(m, n), _) => {
                let closes = mark == Some(m) && run >= n && trimmed[run..].iter().all(|ch| ch.is_whitespace());
                return (vec![Token::Code; c.len()], if closes { Normal } else { state });
            }
            (_, Some(m)) if run >= 3 => return (vec![Token::Code; c.len()], Fence(m, run)),
            _ => {}
        }
        let hashes = trimmed.iter().take_while(|&&ch| ch == '#').count();
        if (1..=6).contains(&hashes) && trimmed.get(hashes).is_none_or(|ch| ch.is_whitespace()) {
            return (vec![Token::Word; c.len()], Normal);
        }
        let mut t = vec![Token::Plain; c.len()];
        let mut i = 0;
        while i < c.len() {
            if c[i] != '`' {
                i += 1;
                continue;
            }
            let n = c[i..].iter().take_while(|&&ch| ch == '`').count();
            let mut j = i + n;
            let mut close = None;
            while j < c.len() {
                if c[j] != '`' {
                    j += 1;
                    continue;
                }
                let m = c[j..].iter().take_while(|&&ch| ch == '`').count();
                if m == n {
                    close = Some(j + m);
                    break;
                }
                j += m;
            }
            if let Some(end) = close {
                t[i..end].fill(Token::Code);
                i = end;
            } else {
                i += n;
            }
        }
        (t, Normal)
    }
    fn ref_line(lang: Lang, text: &str, mut state: State) -> (Vec<Token>, State) {
        if lang == Markdown {
            return ref_markdown(text, state);
        }
        let (comment, after_space, block, quotes, triple, multiline, words): (_, _, _, _, _, _, &[&str]) = match lang {
            Rust => (
                "//",
                false,
                true,
                "\"",
                false,
                true,
                &[
                    "Self", "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
                    "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
                    "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true", "type", "unsafe",
                    "use", "where", "while",
                ],
            ),
            Python => (
                "#",
                false,
                false,
                "\"'",
                true,
                false,
                &[
                    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
                    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in",
                    "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with",
                    "yield",
                ],
            ),
            Shell => (
                "#",
                true,
                false,
                "\"'",
                false,
                true,
                &[
                    "case", "do", "done", "elif", "else", "esac", "export", "fi", "for", "function", "if", "in",
                    "local", "return", "then", "until", "while",
                ],
            ),
            Toml => ("#", false, false, "\"'", true, false, &["false", "true"]),
            Json | Markdown => ("", false, false, "\"", false, false, &["false", "null", "true"]),
        };
        if lang == Toml && state == Normal && text.trim_start().starts_with('[') {
            return (vec![Token::Word; text.chars().count()], state);
        }
        let c: Vec<char> = text.chars().collect();
        let mut t = vec![Token::Plain; c.len()];
        let at = |i: usize, s: &str| s.chars().enumerate().all(|(j, x)| c.get(i + j) == Some(&x));
        let mut i = 0;
        while i < c.len() {
            let ch = c[i];
            match state {
                Block | Triple(_) => {
                    let (close, tok): (&[char], _) = match state {
                        Triple('"') => (&['"'; 3], Token::Str),
                        Triple(_) => (&['\''; 3], Token::Str),
                        _ => (&['*', '/'], Token::Comment),
                    };
                    let closes = c[i..].starts_with(close);
                    let esc = ch == '\\' && state == Triple('"');
                    let end = (i + if closes { close.len() } else { 1 + usize::from(esc) }).min(c.len());
                    t[i..end].fill(tok);
                    if closes {
                        state = Normal;
                    }
                    i = end;
                }
                Raw(n) => {
                    let closes = ch == '"' && c[i + 1..].iter().take(n).take_while(|&&x| x == '#').count() == n;
                    let end = if closes { i + n + 1 } else { i + 1 };
                    t[i..end].fill(Token::Str);
                    (state, i) = (if closes { Normal } else { state }, end);
                }
                Str(q) => {
                    t[i] = Token::Str;
                    if ch == '\\' && (q == '"' || lang == Python) && i + 1 < c.len() {
                        t[i + 1] = Token::Str;
                        i += 1;
                    } else if ch == q {
                        state = Normal;
                    }
                    i += 1;
                }
                Normal | Fence(..) => {
                    if !comment.is_empty() && at(i, comment) && (!after_space || i == 0 || c[i - 1].is_whitespace()) {
                        t[i..].fill(Token::Comment);
                        break;
                    }
                    if block && at(i, "/*") {
                        (state, t[i], t[i + 1], i) = (Block, Token::Comment, Token::Comment, i + 2);
                    } else if triple && (ch == '"' || ch == '\'') && c[i..].starts_with(&[ch; 3]) {
                        t[i..i + 3].fill(Token::Str);
                        (state, i) = (Triple(ch), i + 3);
                    } else if lang == Rust && ch == '\'' {
                        let close = if c.get(i + 1) == Some(&'\\') {
                            (i + 3..c.len().min(i + 12)).find(|&j| c[j] == '\'')
                        } else {
                            Some(i + 2).filter(|&j| c.get(j) == Some(&'\''))
                        };
                        let end = close.map_or(i + 1, |j| j + 1);
                        if close.is_some() {
                            t[i..end].fill(Token::Str);
                        }
                        i = end;
                    } else if quotes.contains(ch) {
                        (t[i], state, i) = (Token::Str, Str(ch), i + 1);
                    } else if ch.is_alphanumeric() || ch == '_' {
                        let start = i;
                        while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                            i += 1;
                        }
                        let w: String = c[start..i].iter().collect();
                        let n = c[i..].iter().take(255).take_while(|&&x| x == '#').count();
                        if lang == Rust && matches!(w.as_str(), "r" | "br" | "cr") && c.get(i + n) == Some(&'"') {
                            t[start..i + n + 1].fill(Token::Str);
                            (state, i) = (Raw(n), i + n + 1);
                        } else if !ch.is_ascii_digit()
                            && !(start > 0 && c[start - 1] == '$')
                            && words.contains(&w.as_str())
                        {
                            t[start..i].fill(Token::Word);
                        }
                    } else {
                        i += 1;
                    }
                }
            }
        }
        if matches!(state, Str(_)) && !multiline {
            state = Normal;
        }
        (t, state)
    }
    let long_raw = format!("let x = r{}\"; // tail", "#".repeat(256));
    let max_raw = format!("let x = br{}\"ok\"{};", "#".repeat(255), "#".repeat(255));
    let long_block = format!("/* {} */ pub", "a".repeat(2048));
    let long_vis_raw = format!("let s = r#\"{}\"#; pub", "b".repeat(2048));
    let samples = [
        "",
        "'",
        "'a",
        "'\\",
        "'\\n",
        "'a'",
        "pub fn main() -> Self { let mut x = 0; return x; } // comment",
        r###"let s = r"a" + r#"b"# + br##"c"## + cr#"d" + ar#"no" + _r#"no" + 0r#"no";"###,
        r###"let u = πr#"not" + —r#"yes"# + "esc\"—\\" + 'a' + '—' + '\u{10FFFF}' + 'life;"###,
        r###"let a = πr#"unclosed"###,
        r###"let a = —r#"unclosed"###,
        r###"let a = πbr##"unclosed"###,
        r###"let a = —br##"unclosed"###,
        r###"let a = 漢cr#"unclosed"###,
        r###"let a = ¶cr#"unclosed"###,
        r###"let a = —r"unclosed"###,
        "/* block */ let if_not = 1; /* unclosed —",
        "still comment */ return true;",
        "\"\"\"py triple \\\"\"\" and \\é\"\"\" # comment",
        "'''single \\' triple''' def fn_name(): return None",
        "echo $if if $# a#b\x0b# vt comment",
        "echo\u{00a0}# nbsp comment 'no\\esc' \"yes\\\"esc\"",
        "  [table.sub] # heading",
        "  [settings] # π—日本語",
        "key = true # comment",
        "nums = [0, 1, 23, 456, 0true, true, false] # end",
        r#"[0, 1, 23, 456, 0true, true, false, null, 'x', "s"]"#,
        r##"let q = a / b + $r#"raw"# + 0x_fn;"##,
        r#"{"k": "v\"—", "a": true, "b": false, "c": null}"#,
        "```rust",
        "~~~",
        "# heading `code`",
        "text `a` ``b`c`` ```unclosed",
        "unicodé `a` ``b`c`` ```unclosed",
        &long_raw,
        &max_raw,
        &long_block,
        &long_vis_raw,
    ];
    let states = [Normal, Block, Str('"'), Str('\''), Triple('"'), Triple('\''), Raw(0), Raw(1), Raw(2), Fence('`', 3)];
    for lang in [Rust, Python, Markdown, Json, Toml, Shell] {
        for &st in &states {
            if lang == Json && st != Normal {
                continue;
            }
            for &text in &samples {
                let got = syntax::line(lang, text, st);
                let want = ref_line(lang, text, st);
                assert_eq!(got, want, "tokens/state mismatch {lang:?} {st:?} {text:?}");
                assert_eq!(syntax::state_after(lang, text, st), want.1, "state_after {lang:?} {st:?} {text:?}");
            }
        }
    }
    // Explicit unclosed Unicode-adjacent raw-prefix state distinction: alphanumeric prefix -> Str('"'), non-ident -> Raw(n).
    for (src, want) in [
        (r###"let a = πr#"open"###, Str('"')),
        (r###"let a = —r#"open"###, Raw(1)),
        (r###"let a = πbr##"open"###, Str('"')),
        (r###"let a = —br##"open"###, Raw(2)),
        (r###"let a = 漢cr#"open"###, Str('"')),
        (r###"let a = ¶cr#"open"###, Raw(1)),
        (r###"let a = —r"open"###, Raw(0)),
    ] {
        assert_eq!(syntax::state_after(Rust, src, Normal), want, "state_after {src}");
        assert_eq!(syntax::line(Rust, src, Normal).1, want, "line state {src}");
    }
    // Multiline Syntax::tokens cases with independently expected tokens (skipping lines exercises advance_states).
    let lines = |xs: &[&str]| xs.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
    // 1. Rust: πr#" opens Str('"') (escape \" stays Str), —r#" opens Raw(1) (bare " stays Str until "#), plus /* block */.
    let rs =
        lines(&[r##"let a = πr#"open"##, r#"a\"b" pub"#, r##"let b = —r#"open"##, r##"x"y"# fn"##, "/* c", "d */ let"]);
    let mut syn_rs = Syntax::new(Path::new("t.rs"));
    // Jump directly to line 1 (skips line 0 via advance_states).
    assert_eq!(*syn_rs.tokens(&rs, 1), [vec![Token::Str; 5], vec![Token::Plain], vec![Token::Word; 3]].concat());
    // Jump directly to line 3 (skips line 2 via advance_states -> Raw(1)).
    assert_eq!(*syn_rs.tokens(&rs, 3), [vec![Token::Str; 5], vec![Token::Plain], vec![Token::Word; 2]].concat());
    // Jump directly to line 5 (skips line 4 -> Block).
    assert_eq!(*syn_rs.tokens(&rs, 5), [vec![Token::Comment; 4], vec![Token::Plain], vec![Token::Word; 3]].concat());
    // Edit line 2 to close on same line and verify edited() invalidates downstream states.
    let mut rs2 = rs.clone();
    rs2[2] = r##"let b = —r#"closed"#;"##.into();
    syn_rs.edited(2);
    assert_eq!(
        *syn_rs.tokens(&rs2, 3),
        vec![Token::Plain, Token::Str, Token::Str, Token::Str, Token::Plain, Token::Plain, Token::Word, Token::Word]
    );
    // 2. Markdown: fence -> skipped body -> closing fence -> heading -> inline code.
    let md = lines(&["```rust", "let x = 1;", "```", "# Hi", "a `b` c"]);
    let mut syn_md = Syntax::new(Path::new("t.md"));
    assert_eq!(*syn_md.tokens(&md, 1), vec![Token::Code; 10]);
    assert_eq!(*syn_md.tokens(&md, 2), vec![Token::Code; 3]);
    assert_eq!(*syn_md.tokens(&md, 3), vec![Token::Word; 4]);
    assert_eq!(
        *syn_md.tokens(&md, 4),
        vec![Token::Plain, Token::Plain, Token::Code, Token::Code, Token::Code, Token::Plain, Token::Plain]
    );
    // 3. Python triple-quoted multiline string across skipped line.
    let py = lines(&["s = \"\"\"start", "mid \\\"\"\" stay", "\"\"\" def"]);
    let mut syn_py = Syntax::new(Path::new("t.py"));
    assert_eq!(*syn_py.tokens(&py, 2), [vec![Token::Str; 3], vec![Token::Plain], vec![Token::Word; 3]].concat());
    // 4. Shell multiline quote across skipped line.
    let sh = lines(&["x=\"open", "mid", "\" if"]);
    let mut syn_sh = Syntax::new(Path::new("t.sh"));
    assert_eq!(*syn_sh.tokens(&sh, 2), vec![Token::Str, Token::Plain, Token::Word, Token::Word]);
}
