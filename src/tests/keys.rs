//! `modifyOtherKeys`, the Omarchy-safe alternate keys, and the opt-in `~/.config/frn/keys` file.

use super::*;
use crate::input::{InputEvent, VtParser};
use crate::keymap::{self, KeyMap};
use std::os::unix::fs::PermissionsExt;

/// The key events that the parser makes of `bytes`.
fn keys_of(bytes: &[u8]) -> Vec<KeyEvent> {
    let (mut p, now) = (VtParser::new(1024), Instant::now());
    p.feed(bytes, now);
    p.flush_esc(now + Duration::from_secs(1));
    std::iter::from_fn(|| p.next_event())
        .filter_map(|e| if let InputEvent::Key(k) = e { Some(k) } else { None })
        .collect()
}

fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, mods)
}

const CS: KeyModifiers = KeyModifiers::from_bits(3);

/// An app on a new fixture with `a.rs` open as "foo bar baz", the cursor at column 4.
fn editing(name: &str) -> (PathBuf, App) {
    let root = fs::canonicalize(fixture(name)).unwrap();
    fs::write(root.join("a.rs"), "foo bar baz\n").unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    app.doc.as_mut().unwrap().buf.cur = Pos::new(0, 4);
    (root, app)
}

fn cur(app: &App) -> (usize, Option<(Pos, Pos)>) {
    let b = &app.doc.as_ref().unwrap().buf;
    (b.cur.col, b.selection())
}

#[test]
fn modify_other_keys_and_csi_u_give_ctrl_shift_f_z_alt_b_and_shift_enter_and_drop_bad_fields() {
    let (f, z) = (key(KeyCode::Char('f'), CS), key(KeyCode::Char('z'), CS));
    for (seq, want) in [
        (&b"\x1b[102;6u"[..], f),
        (b"\x1b[27;6;102~", f),
        (b"\x1b[27;6;70~", key(KeyCode::Char('F'), CS)),
        (b"\x1b[122;6u", z),
        (b"\x1b[27;6;122~", z),
        (b"\x1b[27;6;90~", key(KeyCode::Char('Z'), CS)),
        (b"\x1b[27;3;98~", key(KeyCode::Char('b'), KeyModifiers::ALT)),
        (b"\x1b[27;4;66~", key(KeyCode::Char('B'), KeyModifiers::from_bits(5))),
        (b"\x1b[27;2;13~", key(KeyCode::Enter, KeyModifiers::SHIFT)),
        (b"\x1b[27;5;127~", key(KeyCode::Backspace, KeyModifiers::CONTROL)),
    ] {
        assert_eq!(keys_of(seq), [want], "{seq:?}");
    }
    // Overflow, a missing or empty field, a fourth field, a modifier past 256, controls, surrogates and values past
    // U+10FFFF all drop the sequence, and the parser goes on with the next key.
    for seq in [
        &b"\x1b[27;6;99999999999~"[..],
        b"\x1b[27;300;102~",
        b"\x1b[27;6~",
        b"\x1b[27;;97~",
        b"\x1b[27;:2;97~",
        b"\x1b[27;6;102;1~",
        b"\x1b[27;5;1~",
        b"\x1b[27;5;155~",
        b"\x1b[27;5;55296~",
        b"\x1b[27;5;1114112~",
        b"\x1b[1;5u",
    ] {
        let mut bytes = seq.to_vec();
        bytes.push(b'x');
        assert_eq!(keys_of(&bytes), [key(KeyCode::Char('x'), KeyModifiers::NONE)], "{seq:?}");
    }
}

#[test]
fn the_terminal_asks_for_modify_other_keys_with_kitty_keys_and_turns_both_off_first() {
    let (on, off) = (std::str::from_utf8(crate::term::SHOW).unwrap(), std::str::from_utf8(crate::term::HIDE).unwrap());
    assert!(on.ends_with("\x1b[>3u\x1b[>4;2m"), "{on:?}");
    assert!(off.contains("\x1b[>4;0m\x1b[<u\x1b[?1049l"), "{off:?}");
    assert_eq!(crate::term::KEYS_PUSH, b"\x1b[>3u\x1b[>4;2m");
    assert_eq!(crate::term::KEYS_POP, b"\x1b[>4;0m\x1b[<u");
}

#[test]
fn ctrl_shift_z_from_tmux_or_xterm_redoes_and_ctrl_z_undoes() {
    let (root, mut app) = editing("keys-redo");
    type_text(&mut app, "x");
    ctrl(&mut app, 'z');
    assert_eq!(lines(&app)[0], "foo bar baz");
    for seq in [&b"\x1b[122;6u"[..], b"\x1b[27;6;122~", b"\x1b[27;6;90~"] {
        app.key(keys_of(seq)[0]);
        assert_eq!(lines(&app)[0], "foo xbar baz", "{seq:?} redoes");
        ctrl(&mut app, 'z');
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ctrl_up_makes_the_parent_the_root_in_the_tree_only() {
    let root = fs::canonicalize(fixture("ctrlup")).unwrap();
    let mut app = App::new(root.join("A"));
    app.key(key(KeyCode::Up, CS));
    assert_eq!(app.tree.root, root.join("A"), "Ctrl-Shift-Up does not change the root");
    app.key(keys_of(b"\x1b[1;5A")[0]);
    assert_eq!((app.tree.root.clone(), app.focus), (root.clone(), Focus::Tree));
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::Enter);
    let line = app.doc.as_ref().unwrap().buf.cur.line;
    app.key(key(KeyCode::Up, KeyModifiers::CONTROL));
    assert_eq!((app.tree.root.clone(), app.focus), (root.clone(), Focus::Edit), "no root move in the edit pane");
    assert_eq!(app.doc.as_ref().unwrap().buf.cur.line, line);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn alt_b_and_alt_w_move_and_select_by_words_in_the_editor_and_the_fields() {
    let (root, mut app) = editing("keys-altbw");
    let at = |app: &mut App, ev: KeyEvent| {
        app.doc.as_mut().unwrap().buf.cur = Pos::new(0, 4);
        app.doc.as_mut().unwrap().buf.anchor = None;
        app.key(ev);
        cur(app)
    };
    let (alt, alt_shift) = (KeyModifiers::ALT, KeyModifiers::from_bits(5));
    let left = at(&mut app, key(KeyCode::Left, alt));
    let right = at(&mut app, key(KeyCode::Right, alt));
    let sel_left = at(&mut app, key(KeyCode::Left, alt_shift));
    let sel_right = at(&mut app, key(KeyCode::Right, alt_shift));
    assert!(left.0 < 4 && right.0 > 4 && sel_left.1.is_some() && sel_right.1.is_some());
    assert_eq!(at(&mut app, key(KeyCode::Char('b'), alt)), left);
    assert_eq!(at(&mut app, key(KeyCode::Char('w'), alt)), right);
    // Shift comes as Alt-Shift-b, or as Alt-B from a terminal that sends ESC B.
    assert_eq!(at(&mut app, key(KeyCode::Char('b'), alt_shift)), sel_left);
    assert_eq!(at(&mut app, key(KeyCode::Char('B'), alt)), sel_left);
    assert_eq!(at(&mut app, key(KeyCode::Char('W'), alt_shift)), sel_right);
    assert_eq!(lines(&app)[0], "foo bar baz", "no letter typed");
    // Ctrl-W still deletes the word before the cursor, and AltGr (Ctrl+Alt) still types.
    app.doc.as_mut().unwrap().buf.cur = Pos::new(0, 7);
    ctrl(&mut app, 'w');
    assert_eq!(lines(&app)[0], "foo  baz");
    app.key(key(KeyCode::Char('w'), KeyModifiers::from_bits(6)));
    assert_eq!(lines(&app)[0], "foo w baz");
    // The path bar: Alt-B and Alt-W as Alt-Left and Alt-Right, with Shift selecting, and Ctrl-W deletes a word.
    bar_type(&mut app, "one two");
    let bar = |app: &mut App, ev: KeyEvent| {
        let b = app.bar.as_mut().unwrap();
        (b.cur, b.anchor) = (5, None);
        app.key(ev);
        let b = app.bar.as_ref().unwrap();
        (b.cur, b.selection())
    };
    assert_eq!(bar(&mut app, key(KeyCode::Char('b'), alt)), bar(&mut app, key(KeyCode::Left, alt)));
    assert_eq!(bar(&mut app, key(KeyCode::Char('w'), alt)), bar(&mut app, key(KeyCode::Right, alt)));
    assert_eq!(bar(&mut app, key(KeyCode::Char('B'), alt)), bar(&mut app, key(KeyCode::Left, alt_shift)));
    assert!(bar(&mut app, key(KeyCode::Char('W'), alt)).1.is_some());
    app.bar.as_mut().unwrap().anchor = None;
    ctrl(&mut app, 'w');
    assert_eq!(bar_text(&app), "one ");
    let _ = fs::remove_dir_all(&root);
}

/// A private folder with `frn/keys` holding `text` at `mode`.
fn keys_file(name: &str, text: &[u8], mode: u32) -> (PathBuf, PathBuf) {
    let dir = private_dir(name);
    fs::create_dir(dir.join("frn")).unwrap();
    let file = dir.join("frn/keys");
    fs::write(&file, text).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
    (dir, file)
}

#[test]
fn the_keys_file_is_only_at_xdg_config_home_or_home_dot_config() {
    let p = |x: &str, h: &str| keymap::path((!x.is_empty()).then(|| x.as_ref()), Some(h.as_ref()));
    assert_eq!(p("/x", "/h"), Some(PathBuf::from("/x/frn/keys")));
    assert_eq!(p("", "/h"), Some(PathBuf::from("/h/.config/frn/keys")));
    assert_eq!(p("rel", "/h"), Some(PathBuf::from("/h/.config/frn/keys")), "a relative XDG_CONFIG_HOME is ignored");
    assert_eq!(p("rel", "."), None, "a relative HOME is ignored too");
    assert_eq!(p("/a/../b", "/h"), Some(PathBuf::from("/h/.config/frn/keys")));
    assert_eq!(p("", "/../h"), None);
    assert_eq!(keymap::path(Some("".as_ref()), Some("".as_ref())), None);
    assert_eq!(keymap::path(None, None), None);
    // A keys file in the opened folder, or in a .config there, is never read.
    let root = fixture("keys-in-repo");
    fs::create_dir_all(root.join(".config/frn")).unwrap();
    for f in ["keys", ".config/frn/keys"] {
        fs::write(root.join(f), "find = none\nquit = alt+x\n").unwrap();
    }
    let mut app = App::new(root.clone());
    assert!(app.keymap.help().is_empty() && app.keymap.warn.is_none());
    open_file(&mut app, "a.rs");
    ctrl(&mut app, 'f');
    assert!(app.seek.is_some(), "Ctrl-F still finds");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_missing_keys_file_is_silent_and_a_good_one_loads() {
    let dir = private_dir("keys-none");
    let missing = KeyMap::load(Some(dir.join("frn/keys")));
    assert!(missing.warn.is_none() && missing.help().is_empty());
    let (dir2, file) = keys_file("keys-good", b"# CUA\n\nword_left = ctrl+left\r\nfind = none\n", 0o600);
    fs::set_permissions(&dir2, fs::Permissions::from_mode(0o1777)).unwrap();
    let map = KeyMap::load(Some(file.to_path_buf()));
    assert_eq!(map.warn, None, "a sticky parent like /tmp is allowed");
    assert!(map.help().ends_with("Ctrl-Left\tword_left\nnone\tfind\n\n"), "{}", map.help());
    let _ = (fs::remove_dir_all(&dir), fs::remove_dir_all(&dir2));
}

#[test]
fn an_unsafe_or_large_keys_file_is_not_loaded_and_frn_says_so() {
    let good = b"find = none\n";
    let check = |name: &str, file: &Path, why: &str| {
        let map = KeyMap::load(Some(file.to_path_buf()));
        let warn = map.warn.clone().unwrap_or_default();
        assert!(warn.starts_with("keys: ") && warn.contains(why), "{name}: {warn}");
        assert!(map.help().is_empty(), "{name}: no rule applies");
    };
    for mode in [0o664, 0o666, 0o620] {
        let (dir, file) = keys_file("keys-mode", good, mode);
        check(&format!("{mode:o}"), &file, "only the user can write");
        let _ = fs::remove_dir_all(&dir);
    }
    let (dir, file) = keys_file("keys-big", &vec![b'#'; keymap::MAX_BYTES + 1], 0o600);
    check("big", &file, "over 16 KiB");
    fs::write(&file, vec![b'#'; keymap::MAX_BYTES]).unwrap();
    assert_eq!(KeyMap::load(Some(file.to_path_buf())).warn, None, "16 KiB is fine");
    // A symlink as the file, or as a folder on its path.
    let (other, target) = keys_file("keys-target", good, 0o600);
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    check("symlink", &file, "symlink");
    std::os::unix::fs::symlink(other.join("frn"), dir.join("link")).unwrap();
    check("symlink folder", &dir.join("link/keys"), "symlink");
    assert!(KeyMap::load(Some(dir.join("link/absent"))).warn.is_none());
    std::os::unix::fs::symlink("absent", dir.join("dangling")).unwrap();
    check("dangling file", &dir.join("dangling"), "symlink");
    // A folder that a group can write, and a FIFO, which must not block.
    fs::set_permissions(target.parent().unwrap(), fs::Permissions::from_mode(0o770)).unwrap();
    check("group folder", &target, "another user can change");
    fs::set_permissions(target.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
    let fifo = dir.join("fifo");
    let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: `c` is a C string.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    check("fifo", &fifo, "only the user can write");
    let _ = (fs::remove_dir_all(&dir), fs::remove_dir_all(&other));
}

#[test]
fn bad_rules_warn_with_a_line_number_and_leave_the_good_rules_working() {
    let text = "bogus = ctrl+x\nfind = alt+[\npath_bar = super+l\nsave = x\ngoto_line\nhelp = ctrl+nope\n\
        quit = none\nfocus_tree = alt+t\n";
    let map = KeyMap::parse(text.as_bytes());
    assert_eq!(map.warn.as_deref(), Some("keys: line 1: unknown action"));
    for (rule, why) in [
        ("find = alt+[", "alt+["),
        ("path_bar = super+l", "super"),
        ("save = x", "needs ctrl or alt"),
        ("save = shift+x", "needs ctrl or alt"),
        ("goto_line", "<action> = <keys>"),
        ("help = ctrl+nope", "unknown key"),
        ("help = hyper+x", "unknown modifier"),
        ("quit = none", "Ctrl-Q"),
        ("save = ctrl+q", "Ctrl-Q stays quit"),
    ] {
        let warn = KeyMap::parse(rule.as_bytes()).warn.unwrap();
        assert!(warn.starts_with("keys: line 1: ") && warn.contains(why), "{rule}: {warn}");
    }
    assert!(map.help().contains("Alt-T\tfocus_tree\n") && !map.help().contains("quit"), "{}", map.help());
    for (i, bad) in [&b"find = none\0\n"[..], b"find = \xff\n"].into_iter().enumerate() {
        let (dir, file) = keys_file(&format!("keys-text{i}"), bad, 0o600);
        let map = KeyMap::load(Some(file));
        assert_eq!(map.warn.as_deref(), Some("keys: frn uses its own keys, as the file is not UTF-8 text"));
        assert!(map.help().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
    let many = "find = ctrl+f\n".repeat(keymap::MAX_RULES + 1);
    assert!(KeyMap::parse(many.as_bytes()).warn.unwrap().starts_with("keys: line 129: over 128 rules"));
    // A key in two rules of overlapping scopes goes to the later rule, with a warning.
    let map = KeyMap::parse(b"find = alt+x\nsave = alt+x\nrename = alt+j\nword_left = alt+j\n");
    assert!(map.warn.as_deref().unwrap().starts_with("keys: line 2: a key of this rule was on an earlier rule"));
    let help = map.help();
    assert!(help.contains("Alt-X\tsave\n") && help.contains("none\tfind\n"), "{help}");
    assert!(
        help.contains("Alt-J\trename\n") && help.contains("Alt-J\tword_left\n"),
        "tree and editor keys do not clash"
    );
}

#[test]
fn chords_name_signs_function_and_named_keys() {
    let map = KeyMap::parse(
        b"help = Ctrl++, ctrl+-, alt+minus, alt+PLUS\nfind = shift+f6, ctrl-shift-f, F12, alt+/\n\
          save = ctrl+pgup, alt+del, ctrl+backspace, ctrl+space\n",
    );
    assert_eq!(map.warn, None);
    assert_eq!(
        map.help(),
        "Your keys (frn/keys), in place of the keys below\nCtrl-+\thelp\nCtrl--\thelp\nAlt--\thelp\nAlt-+\thelp\n\
         Shift-F6\tfind\nCtrl-Shift-F\tfind\nF12\tfind\nAlt-/\tfind\nCtrl-PgUp\tsave\nAlt-Delete\tsave\n\
         Ctrl-Backspace\tsave\nCtrl-Space\tsave\n\n"
    );
}

#[test]
fn user_keys_swap_word_motion_and_focus_in_the_editor_and_the_path_bar() {
    let (root, mut app) = editing("keys-cua");
    app.keymap = KeyMap::parse(
        b"word_left = ctrl+left\nword_right = ctrl+right\nfocus_tree = alt+t\nfocus_editor = alt+e\n\
          tree_root_up = ctrl+up\n",
    );
    assert_eq!(app.keymap.warn, None);
    let at = |app: &mut App, ev: KeyEvent| {
        app.doc.as_mut().unwrap().buf.cur = Pos::new(0, 4);
        app.doc.as_mut().unwrap().buf.anchor = None;
        app.key(ev);
        (app.focus, cur(app))
    };
    let (c, cs) = (KeyModifiers::CONTROL, CS);
    assert_eq!(at(&mut app, key(KeyCode::Left, c)), (Focus::Edit, (0, None)), "Ctrl-Left moves a word");
    assert_eq!(at(&mut app, key(KeyCode::Right, c)).1.0, 7, "Ctrl-Right moves a word");
    let sel = at(&mut app, key(KeyCode::Left, cs));
    assert_eq!((sel.1.0, sel.1.1.is_some()), (0, true), "Ctrl-Shift-Left selects a word");
    let sel = at(&mut app, key(KeyCode::Right, cs));
    assert_eq!((sel.1.0, sel.1.1.is_some()), (7, true), "Ctrl-Shift-Right selects a word");
    // The old word keys are off in the editor; Alt-T and Alt-E move the focus.
    assert_eq!(at(&mut app, key(KeyCode::Left, KeyModifiers::ALT)), (Focus::Edit, (4, None)));
    assert_eq!(at(&mut app, key(KeyCode::Char('b'), KeyModifiers::ALT)), (Focus::Edit, (4, None)));
    app.key(key(KeyCode::Char('t'), KeyModifiers::ALT));
    assert_eq!(app.focus, Focus::Tree);
    app.key(key(KeyCode::Char('e'), KeyModifiers::ALT));
    assert_eq!(app.focus, Focus::Edit);
    // In the path bar Ctrl-Right moves a word and does not leave, and Alt-T leaves to the tree.
    bar_type(&mut app, "one two");
    app.bar.as_mut().unwrap().cur = 0;
    app.key(key(KeyCode::Right, c));
    assert_eq!(app.bar.as_ref().map(|b| b.cur), Some(3));
    app.key(key(KeyCode::Char('t'), KeyModifiers::ALT));
    assert_eq!((app.bar.is_none(), app.focus), (true, Focus::Tree));
    // In the tree, Ctrl-Up makes the parent the root and Alt-Up is off.
    app.key(key(KeyCode::Up, KeyModifiers::ALT));
    assert_eq!(app.tree.root, root);
    app.key(key(KeyCode::Up, c));
    assert_eq!(app.tree.root, root.parent().unwrap());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn none_takes_an_action_away_and_quit_keeps_ctrl_q() {
    let (root, mut app) = editing("keys-none-rule");
    app.keymap = KeyMap::parse(b"find = none\nquit = alt+x\nundo = alt+u\n");
    ctrl(&mut app, 'f');
    assert!(app.seek.is_none(), "Ctrl-F is off");
    ctrl(&mut app, 'g');
    assert!(app.seek.is_some(), "Ctrl-G still goes to a line");
    press(&mut app, KeyCode::Esc);
    type_text(&mut app, "x");
    ctrl(&mut app, 'z');
    assert_eq!(lines(&app)[0], "foo xbar baz", "Ctrl-Z is off");
    app.key(key(KeyCode::Char('u'), KeyModifiers::ALT));
    assert_eq!(lines(&app)[0], "foo bar baz", "Alt-U undoes");
    app.key(key(KeyCode::Char('x'), KeyModifiers::ALT));
    assert!(app.quit, "Alt-X quits");
    app.quit = false;
    ctrl(&mut app, 'q');
    assert!(app.quit, "Ctrl-Q still quits");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn f1_shows_the_user_keys_first() {
    let root = fixture("keys-help");
    let mut app = App::new(root.clone());
    app.keymap = KeyMap::parse(b"word_left = ctrl+left\nfind = none\nquit = alt+x\n");
    press(&mut app, KeyCode::F(1));
    let terminal = draw_at(&mut app, 140, 40);
    let screen: Vec<String> = (0..40).map(|y| screen_row(&terminal, y)).collect();
    let row = |text: &str| screen.iter().position(|r| r.contains(text)).unwrap_or_else(|| panic!("{text}: {screen:?}"));
    assert!(row("Your keys (frn/keys)") < row("this help"));
    for (keys, action) in [("Ctrl-Left", "word_left"), ("none", "find"), ("Ctrl-Q", "quit"), ("Alt-X", "quit")] {
        assert!(screen.iter().any(|r| r.contains(keys) && r.contains(action)), "{keys} {action}");
    }
    let plain = App::new(root.clone());
    assert!(plain.keymap.help().is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn duplicate_keys_and_partial_clashes_leave_only_live_help_rows() {
    let map = KeyMap::parse(b"quit=ctrl+q,alt+q,CTRL-Q\nsave=ctrl+s,ctrl+s,alt+s\nfind=alt+s\n");
    assert!(map.warn.as_deref().unwrap().starts_with("keys: line 3:"));
    assert_eq!(
        map.help().lines().skip(1).collect::<Vec<_>>(),
        ["Ctrl-Q\tquit", "Alt-Q\tquit", "Ctrl-S\tsave", "Alt-S\tfind", ""]
    );
    let text = format!("help={}F1", "f1,".repeat(5400));
    let map = KeyMap::parse(text.as_bytes());
    assert_eq!(map.warn, None);
    assert_eq!(map.help().matches("\thelp\n").count(), 1);
    let map = KeyMap::parse(b"save=F2,F3\nsave=F4,broken\n");
    assert!(map.help().ends_with("F2\tsave\nF3\tsave\n\n"), "a bad replacement is atomic");
}

#[test]
fn extended_and_legacy_chords_agree_and_unknown_modifiers_never_dispatch() {
    let (_, mut app) = editing("keys-protocol");
    app.keymap = KeyMap::parse(b"help=ctrl+plus,alt+-,shift+tab,alt+comma\nquit=alt+b\n");
    for seq in [
        &b"\x1b[43;5u"[..],
        b"\x1b[61:43;6u",
        b"\x1b[27;6;43~",
        b"\x1b-",
        b"\x1b,",
        b"\x1b[45;3u",
        b"\x1b[Z",
        b"\x1b[9;2u",
        b"\x1b[27;2;9~",
    ] {
        let ev = keys_of(seq)[0];
        if seq == b"\x1b[27;2;9~" {
            assert_eq!(ev.code, KeyCode::BackTab);
        }
        app.key(ev);
        assert!(app.help.take().is_some(), "{seq:?}");
    }
    for seq in [&b"\x1b[113;13u"[..], b"\x1b[98;11u", b"\x1b[1;13D"] {
        app.key(keys_of(seq)[0]);
    }
    app.key(key(KeyCode::Char('q'), KeyModifiers::from_bits(0x82)));
    assert!(!app.quit && app.focus == Focus::Edit && cur(&app) == (4, None));
    app.keymap = KeyMap::parse(b"word_left=ctrl+left\nhelp=ctrl+shift+left\n");
    app.key(keys_of(b"\x1b[1;6D")[0]);
    assert!(app.help.is_some(), "explicit Shift takes priority over inferred selection");
}

#[test]
fn prompts_help_fields_and_git_views_keep_their_own_controls() {
    let (_, mut app) = editing("keys-modal");
    app.keymap = KeyMap::parse(b"quit=esc,enter,tab,backspace,alt+x\nword_left=ctrl+left\nword_right=down\n");
    app.prompt = Some(Prompt::Unsaved(Then::Quit));
    press(&mut app, KeyCode::Esc);
    assert!(app.prompt.is_none() && !app.quit);
    press(&mut app, KeyCode::F(1));
    press(&mut app, KeyCode::Down);
    assert_eq!(app.help, Some(1));
    press(&mut app, KeyCode::Esc);
    assert!(app.help.is_none() && !app.quit);
    bar_type(&mut app, "one two");
    press(&mut app, KeyCode::Backspace);
    assert_eq!(bar_text(&app), "one tw");
    press(&mut app, KeyCode::Esc);
    assert!(app.bar.is_none() && !app.quit);
    #[cfg(feature = "git")]
    {
        app.key(key(KeyCode::Char('d'), KeyModifiers::ALT));
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.diff.as_ref().unwrap().mode, 1);
        press(&mut app, KeyCode::Esc);
        app.key(key(KeyCode::Char('l'), KeyModifiers::ALT));
        assert!(app.diff.as_ref().unwrap().log.is_some());
        ctrl_key(&mut app, KeyCode::Left);
        assert!(app.diff.is_none() && app.focus == Focus::Tree);
    }
    #[cfg(feature = "git-write")]
    {
        app.push = Some(Default::default());
        press(&mut app, KeyCode::Esc);
        assert!(app.push.is_none() && !app.quit);
    }
    press(&mut app, KeyCode::F(1));
    app.key(key(KeyCode::Char('x'), KeyModifiers::ALT));
    assert!(app.quit, "modified quit still works from help");
}

#[test]
fn legacy_and_extended_word_selection_reaches_every_text_field() {
    let (_, mut app) = editing("keys-fields");
    let check = |app: &mut App, bar: fn(&mut App) -> &mut pathbar::Bar| {
        bar(app).set("one two".into());
        app.key(keys_of(b"\x1bB")[0]);
        assert_eq!(bar(app).selected_text(), Some("two"));
        bar(app).cur = 0;
        bar(app).anchor = None;
        app.key(keys_of(b"\x1b[27;4;87~")[0]);
        assert_eq!(bar(app).selected_text(), Some("one"));
        press(app, KeyCode::Esc);
    };
    for c in ['f', 'g'] {
        ctrl(&mut app, c);
        check(&mut app, |a| &mut a.seek.as_mut().unwrap().1);
    }
    app.key(keys_of(b"\x1b[102;6u")[0]);
    check(&mut app, |a| &mut a.psearch.as_mut().unwrap().bar);
    #[cfg(feature = "git-write")]
    {
        app.git.source = Some(git::Source::default());
        app.key(key(KeyCode::Char('c'), KeyModifiers::ALT));
        check(&mut app, |a| &mut a.commit.as_mut().unwrap().field);
    }
    ctrl_key(&mut app, KeyCode::Left);
    pick(&mut app, "a.rs");
    press(&mut app, KeyCode::F(2));
    check(&mut app, |a| &mut a.naming.as_mut().unwrap().1);
    ctrl(&mut app, 'l');
    check(&mut app, |a| a.bar.as_mut().unwrap());
}

#[test]
fn remapped_tree_keys_copy_and_move_the_selected_file() {
    let root = fixture("keys-move");
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy() && a.root_resolved().is_some()));
    app.keymap = KeyMap::parse(b"copy_path=f9\nmove_cut=f10\nmove_paste=f11\nrename=none\n");
    pick(&mut app, "a.rs");
    app.key(key(KeyCode::Right, KeyModifiers::SHIFT));
    assert!(app.naming.is_none());
    press(&mut app, KeyCode::F(9));
    assert!(app.clip.ends_with("/a.rs"));
    press(&mut app, KeyCode::F(10));
    assert!(app.cut.is_some());
    pick(&mut app, "A");
    press(&mut app, KeyCode::F(11));
    assert!(until(&mut app, |a| !a.busy()));
    assert!(root.join("A/a.rs").is_file() && !root.join("a.rs").exists());
}

#[test]
fn each_action_translates_to_the_chord_handled_by_its_view() {
    use KeyCode::*;
    let (ctrl, alt, shift, plain) = (KeyModifiers::CONTROL, KeyModifiers::ALT, KeyModifiers::SHIFT, KeyModifiers::NONE);
    let (git, write) = (cfg!(feature = "git"), cfg!(feature = "git-write"));
    let (_, mut app) = editing("keys-actions");
    for (name, code, mods, enabled) in [
        ("quit", Char('q'), ctrl, true),
        ("help", F(1), plain, true),
        ("save", Char('s'), ctrl, true),
        ("path_bar", Char('l'), ctrl, true),
        ("focus_tree", Left, ctrl, true),
        ("focus_editor", Right, ctrl, true),
        ("find", Char('f'), ctrl, true),
        ("goto_line", Char('g'), ctrl, true),
        ("prev_file", Char('o'), ctrl, true),
        ("project_search", Char('f'), CS, true),
        ("open_external", Char('o'), alt, cfg!(feature = "desktop")),
        ("copy_ref", F(4), plain, true),
        ("next_changed", F(7), plain, git),
        ("follow", F(8), plain, cfg!(feature = "extras")),
        ("changed_only", Char('g'), alt, git),
        ("diff", Char('d'), alt, git),
        ("log", Char('l'), alt, git),
        ("commit", Char('c'), alt, write),
        ("stage", Char('s'), alt, write),
        ("unstage", Char('u'), alt, write),
        ("push", Char('p'), alt, write),
        ("next_hunk", F(6), plain, git),
        ("prev_hunk", F(6), shift, git),
        ("tree_root_up", Up, alt, true),
        ("new_item", Char('n'), ctrl, true),
        ("rename", F(2), plain, true),
        ("trash", Delete, plain, true),
        ("move_cut", Char('x'), ctrl, true),
        ("move_paste", Char('v'), ctrl, true),
        ("copy_path", Char('c'), ctrl, true),
        ("word_left", Left, alt, true),
        ("word_right", Right, alt, true),
        ("undo", Char('z'), ctrl, true),
        ("redo", Char('y'), ctrl, true),
        ("delete_word_back", Backspace, ctrl, true),
        ("delete_word_fwd", Delete, ctrl, true),
    ] {
        match name {
            "stage" | "tree_root_up" => app.focus = Focus::Tree,
            "next_hunk" | "word_left" => app.focus = Focus::Edit,
            _ => {}
        }
        app.keymap = KeyMap::parse(format!("{name}=f12").as_bytes());
        assert_eq!(app.keymap.warn.is_none(), enabled, "{name}");
        let ev = key(F(12), plain);
        let expected = if enabled { key(code, mods) } else { ev };
        assert_eq!(KeyMap::map(&app, ev, false), Some(expected), "{name}");
    }
}

#[test]
fn tree_undo_and_duplicate_take_user_keys_and_ctrl_z_still_undoes_text() {
    let (root, mut app) = editing("keys-tree-undo");
    app.keymap = KeyMap::parse(b"tree_undo = f9\nduplicate = alt+y\n");
    assert_eq!(app.keymap.warn, None);
    app.focus = Focus::Tree;
    let wait = |app: &mut App| assert!(until(app, |a| !a.busy()));
    pick(&mut app, "z.toml");
    ctrl(&mut app, 'd');
    wait(&mut app);
    assert!(!root.join("z copy.toml").exists(), "Ctrl-D is off");
    app.key(key(KeyCode::Char('y'), KeyModifiers::ALT));
    wait(&mut app);
    assert!(root.join("z copy.toml").is_file(), "Alt-Y duplicates: {:?}", app.msg);
    pick(&mut app, "z copy.toml");
    press(&mut app, KeyCode::F(2));
    ctrl(&mut app, 'a');
    type_text(&mut app, "y.toml");
    press(&mut app, KeyCode::Enter);
    wait(&mut app);
    ctrl(&mut app, 'z');
    wait(&mut app);
    assert!(root.join("y.toml").is_file() && app.last_move.is_some(), "Ctrl-Z is off in the tree");
    app.key(key(KeyCode::F(9), KeyModifiers::NONE));
    wait(&mut app);
    assert!(root.join("z copy.toml").is_file() && !root.join("y.toml").exists(), "F9 undoes: {:?}", app.msg);
    // The editor keeps Ctrl-Z.
    app.focus = Focus::Edit;
    type_text(&mut app, "x");
    ctrl(&mut app, 'z');
    assert_eq!(lines(&app)[0], "foo bar baz");
    let _ = fs::remove_dir_all(&root);
}

/// The bottom row of an 8-row screen `w` columns wide.
fn bottom(app: &mut App, w: u16) -> String {
    screen_row(&draw_at(app, w, 8), 7)
}

#[test]
fn the_help_key_shows_dim_at_the_right_end_and_gives_way_to_the_status() {
    let (root, mut app) = editing("keys-hint");
    let t = draw_at(&mut app, 80, 8);
    let row = screen_row(&t, 7);
    assert!(row.contains("a.rs  ln 1, col 5") && row.ends_with("  Keys: F1"), "{row:?}");
    let b = t.backend().buffer();
    let style = |x: u16, y: u16| (b[(x, y)].fg, b[(x, y)].modifier);
    assert!((72..80).all(|x| style(x, 7) == style(79, 0)), "the hint has the style of the version");
    // At each width the status row is the one with no hint, or that row with the hint two cells after its text.
    let (mut shown, mut hidden) = (0, 0);
    for w in 30..=80 {
        app.keymap = KeyMap::parse(b"help = none\n");
        let plain = bottom(&mut app, w);
        app.keymap = KeyMap::default();
        let row = bottom(&mut app, w);
        assert!(plain.contains("a.rs") && !plain.contains("Keys:"), "{plain:?}");
        if row == plain {
            hidden += 1;
        } else {
            assert_eq!(row.strip_suffix("  Keys: F1"), plain.strip_suffix(&" ".repeat(10)), "{w}: {row:?}");
            shown += 1;
        }
    }
    assert!(shown > 0 && hidden > 0, "{shown} {hidden}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_hint_names_the_first_live_help_key_and_hides_under_help_find_prompts_and_no_file() {
    let (root, mut app) = editing("keys-hint-rules");
    let cases: [(&[u8], Option<&str>); 4] = [
        (b"help = f2, alt+h\n", Some("  Keys: F2")),
        (b"help = alt+h\n", Some("  Keys: Alt-H")),
        (b"help = f2, f3\nsave = f2\n", Some("  Keys: F3")),
        (b"help = none\n", None),
    ];
    for (rules, hint) in cases {
        app.keymap = KeyMap::parse(rules);
        let row = bottom(&mut app, 80);
        assert!(hint.map_or(!row.contains("Keys:"), |h| row.ends_with(h)), "{row:?}");
    }
    app.keymap = KeyMap::default();
    press(&mut app, KeyCode::F(1));
    let t = draw_at(&mut app, 140, 200);
    let screen: Vec<String> = (0..200).map(|y| screen_row(&t, y)).collect();
    assert!(screen.iter().any(|r| r.contains("~/.config/frn/keys  custom keys (edit directly or ask your agent")));
    assert!(!screen[199].contains("Keys:"), "{:?}", screen[199]);
    press(&mut app, KeyCode::Esc);
    ctrl(&mut app, 'f');
    assert!(app.seek.is_some() && !bottom(&mut app, 80).contains("Keys:"));
    press(&mut app, KeyCode::Esc);
    type_text(&mut app, "x");
    ctrl(&mut app, 'q');
    assert!(app.prompt.is_some() && !bottom(&mut app, 80).contains("Keys:"));
    // With no file, the row keeps its one start hint.
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    let row = bottom(&mut app, 80);
    assert!(row.contains("F1 keys · Ctrl-S save · Ctrl-Q quit") && row.matches("F1").count() == 1, "{row:?}");
    assert!(!row.contains("Keys:"), "{row:?}");
    let _ = fs::remove_dir_all(&root);
}

/// The files in `root`, by name.
fn names_in(root: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        fs::read_dir(root).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

#[test]
fn only_a_press_of_exactly_ctrl_d_or_ctrl_z_changes_files_in_the_tree() {
    use crate::event::KeyEventKind::{self, Press, Release, Repeat};
    let (root, mut app) = editing("keys-tree-repeat");
    app.focus = Focus::Tree;
    let wait = |app: &mut App| assert!(until(app, |a| !a.busy()));
    let send = |app: &mut App, c: char, mods: KeyModifiers, kind: KeyEventKind| {
        app.key(KeyEvent::new_with_kind(KeyCode::Char(c), mods, kind));
        assert!(until(app, |a| !a.busy()));
    };
    let copies = |root: &Path| names_in(root).into_iter().filter(|n| n.contains("copy")).count();
    // A press copies once. A reported repeat after the copy ended, and the release, copy nothing more.
    pick(&mut app, "z.toml");
    send(&mut app, 'd', KeyModifiers::CONTROL, Press);
    assert_eq!(copies(&root), 1, "{:?}", names_in(&root));
    send(&mut app, 'd', KeyModifiers::CONTROL, Repeat);
    send(&mut app, 'd', KeyModifiers::CONTROL, Release);
    assert_eq!(copies(&root), 1, "no copy of the copy: {:?}", names_in(&root));
    // With duplicate = none, neither Ctrl-D nor Ctrl-Shift-D (xterm sends `D`, Kitty `d`) copies.
    app.keymap = KeyMap::parse(b"duplicate = none\n");
    pick(&mut app, "z.toml");
    for c in ['d', 'D'] {
        send(&mut app, c, CS, Press);
    }
    send(&mut app, 'd', KeyModifiers::CONTROL, Press);
    assert_eq!(copies(&root), 1, "{:?}", names_in(&root));
    // An explicit shifted rule copies on its press only.
    app.keymap = KeyMap::parse(b"duplicate = ctrl+shift+d\n");
    pick(&mut app, "z.toml");
    send(&mut app, 'd', CS, Press);
    assert_eq!(copies(&root), 2, "{:?}", names_in(&root));
    send(&mut app, 'd', CS, Repeat);
    assert_eq!(copies(&root), 2, "{:?}", names_in(&root));
    // A remapped F4 repeats nothing either.
    app.keymap = KeyMap::parse(b"duplicate = f4\n");
    pick(&mut app, "z.toml");
    app.key(KeyEvent::new_with_kind(KeyCode::F(4), KeyModifiers::NONE, Repeat));
    wait(&mut app);
    assert_eq!(copies(&root), 2, "{:?}", names_in(&root));
    // In the tree Ctrl-Shift-Z and a repeat of Ctrl-Z leave a rename in place, and a press of Ctrl-Z takes it back.
    app.keymap = KeyMap::default();
    pick(&mut app, "z.toml");
    press(&mut app, KeyCode::F(2));
    ctrl(&mut app, 'a');
    type_text(&mut app, "y.toml");
    press(&mut app, KeyCode::Enter);
    wait(&mut app);
    assert!(root.join("y.toml").is_file());
    for c in ['z', 'Z'] {
        send(&mut app, c, CS, Press);
    }
    send(&mut app, 'z', KeyModifiers::CONTROL, Repeat);
    assert!(root.join("y.toml").is_file() && app.last_move.is_some(), "{:?}", app.msg);
    send(&mut app, 'z', KeyModifiers::CONTROL, Press);
    assert!(root.join("z.toml").is_file() && !root.join("y.toml").exists(), "{:?}", app.msg);
    // Up and Down repeat in the tree as before.
    press(&mut app, KeyCode::Home);
    let at = app.tree.sel;
    app.key(KeyEvent::new_with_kind(KeyCode::Down, KeyModifiers::NONE, Repeat));
    assert_eq!(app.tree.sel, at + 1);
    // The editor keeps Ctrl-Shift-Z as redo.
    open_file(&mut app, "a.rs");
    type_text(&mut app, "x");
    ctrl(&mut app, 'z');
    assert_eq!(lines(&app)[0], "foo bar baz");
    app.key(key(KeyCode::Char('Z'), CS));
    assert_eq!(lines(&app)[0], "foo xbar baz");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_hint_and_the_start_row_name_only_help_and_save_keys_that_work_in_their_view() {
    let (root, mut app) = editing("keys-hint-scope");
    let tree_row = |app: &mut App| {
        app.focus = Focus::Tree;
        let row = bottom(app, 80);
        app.focus = Focus::Edit;
        row
    };
    // Find on F1: F1 opens Find in both views, and the hint names Alt-H, which still opens the help.
    app.keymap = KeyMap::parse(b"find = f1\n");
    assert!(bottom(&mut app, 80).ends_with("  Keys: Alt-H"), "{:?}", bottom(&mut app, 80));
    assert!(tree_row(&mut app).ends_with("  Keys: Alt-H"), "{:?}", tree_row(&mut app));
    press(&mut app, KeyCode::F(1));
    assert!(app.seek.is_some() && app.help.is_none());
    press(&mut app, KeyCode::Esc);
    app.key(key(KeyCode::Char('h'), KeyModifiers::ALT));
    assert!(app.help.is_some());
    press(&mut app, KeyCode::Esc);
    // With both built-in help keys taken, no hint shows.
    app.keymap = KeyMap::parse(b"find = f1, alt+h\n");
    assert!(!bottom(&mut app, 80).contains("Keys:") && !tree_row(&mut app).contains("Keys:"));
    // A tree key on F1 changes only the hint of the tree.
    app.keymap = KeyMap::parse(b"rename = f1\n");
    assert!(bottom(&mut app, 80).ends_with("  Keys: F1"), "{:?}", bottom(&mut app, 80));
    assert!(tree_row(&mut app).ends_with("  Keys: Alt-H"), "{:?}", tree_row(&mut app));
    // The label of a rule is made once with the keys, not on each frame.
    let map = KeyMap::parse(b"help = f2\n");
    assert!(std::ptr::eq(map.hint(0), map.hint(0)) && map.hint(0) == "Keys: F2" && map.hint(1) == "Keys: F2");
    assert_eq!(KeyMap::default().hint(0), "Keys: F1");
    // The start row with no file names only the help and save keys that work.
    let mut app = App::new(root.clone());
    assert!(until(&mut app, |a| !a.busy()));
    for (rules, want) in [
        (&b""[..], "F1 keys \u{b7} Ctrl-S save \u{b7} Ctrl-Q quit"),
        (b"help = none\n", "Ctrl-S save \u{b7} Ctrl-Q quit"),
        (b"save = none\n", "F1 keys \u{b7} Ctrl-Q quit"),
        (b"help = alt+j\nsave = f9\n", "Alt-J keys \u{b7} F9 save \u{b7} Ctrl-Q quit"),
        (b"rename = f1\nnew_item = ctrl+s\n", "Alt-H keys \u{b7} Ctrl-Q quit"),
    ] {
        app.keymap = KeyMap::parse(rules);
        let row = bottom(&mut app, 80);
        assert_eq!(row.trim_end().trim_start_matches(|c: char| c != want.chars().next().unwrap()), want, "{row:?}");
        assert!(!row.contains("Keys:"), "{row:?}");
    }
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "extras")]
#[test]
fn a_long_user_key_in_the_help_takes_its_own_row_so_its_action_keeps_every_letter() {
    let map = KeyMap::parse(b"project_search = ctrl+alt+shift+backspace\n");
    assert_eq!(map.warn, None);
    for width in [31, 32, 34] {
        let mut cache = None;
        let all = crate::ui::help_copy(&mut cache, width, [(0, 0), (3, usize::MAX)], &map);
        let lines: Vec<&str> = all.lines().collect();
        assert_eq!(lines[1].trim(), "Ctrl-Alt-Shift-Backspace", "{width}: {lines:?}");
        assert_eq!(lines[2].trim(), "project_search", "{width}: {lines:?}");
        assert!(lines[1..].iter().all(|l| l.chars().count() <= width), "{width}: {lines:?}");
    }
    // A short key keeps its column at a width of 32 and more.
    let map = KeyMap::parse(b"project_search = f9\n");
    let mut cache = None;
    let all = crate::ui::help_copy(&mut cache, 40, [(0, 0), (1, usize::MAX)], &map);
    assert!(all.lines().nth(1).is_some_and(|l| l.starts_with("  F9  ") && l.ends_with("project_search")), "{all:?}");
}

#[test]
fn hints_hide_while_path_bar_or_rename_owns_keys() {
    let (root, mut app) = editing("keys-hint-field");
    let rules = b"delete_word_back = f1\n";
    // 1. Bare start row hides its F1 hint while Ctrl-L (path bar) owns keys, where F1 deletes a word and Alt-H opens help.
    let mut bare_app = App::new(root.clone());
    assert!(until(&mut bare_app, |a| !a.busy()));
    bare_app.keymap = KeyMap::parse(rules);
    assert!(bottom(&mut bare_app, 80).contains("F1 keys"));
    ctrl(&mut bare_app, 'l');
    assert!(bare_app.bar.is_some());
    let row = bottom(&mut bare_app, 80);
    assert!(!row.contains("F1") && !row.contains("Keys:"), "{row:?}");
    let before = bare_app.bar.as_ref().unwrap().text().to_string();
    press(&mut bare_app, KeyCode::F(1));
    assert!(bare_app.help.is_none() && bare_app.bar.as_ref().unwrap().text().len() < before.len());
    bare_app.key(key(KeyCode::Char('h'), KeyModifiers::ALT));
    assert!(bare_app.help.is_some());
    // 2. Preview bottom-right hint hides under Ctrl-L and F2, and returns on Esc.
    app.keymap = KeyMap::parse(rules);
    app.focus = Focus::Tree;
    pick(&mut app, "z.toml");
    assert!(until(&mut app, |a| !a.busy()));
    assert!(bottom(&mut app, 80).ends_with("  Keys: F1"), "{:?}", bottom(&mut app, 80));
    ctrl(&mut app, 'l');
    assert!(app.bar.is_some() && !bottom(&mut app, 80).contains("Keys:"), "{:?}", bottom(&mut app, 80));
    press(&mut app, KeyCode::Esc);
    assert!(app.bar.is_none() && bottom(&mut app, 80).ends_with("  Keys: F1"));
    press(&mut app, KeyCode::F(2));
    assert!(app.naming.is_some() && !bottom(&mut app, 80).contains("Keys:"), "{:?}", bottom(&mut app, 80));
    press(&mut app, KeyCode::Esc);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn help_pane_at_24_columns_wraps_without_dropping_characters() {
    let (root, mut app) = editing("keys-help-24col");
    app.keymap = KeyMap::parse(b"project_search = ctrl+alt+shift+backspace\n");
    press(&mut app, KeyCode::F(1));
    let t = draw_at(&mut app, 24, 16);
    let b = t.backend().buffer();
    let pane: Vec<String> = (1..15).map(|y| (13..24).map(|x| b[(x, y)].symbol()).collect::<String>()).collect();
    let joined: String = pane.iter().skip(1).take(6).map(|r| r.trim()).collect();
    assert!(joined.contains("Ctrl-Alt-Shift-Backspace"), "pane={pane:?}");
    assert!(joined.contains("project_search"), "underscore dropped at 24 cols: pane={pane:?}");
    assert!(pane.iter().skip(1).take(6).any(|r| r.contains('_')), "pane={pane:?}");
    let _ = fs::remove_dir_all(&root);
}
