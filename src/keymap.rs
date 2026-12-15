//! Opt-in user keys from `$XDG_CONFIG_HOME/frn/keys`, or `$HOME/.config/frn/keys`. frn never makes the file and
//! never searches the working or opened folder for it. With no file, frn uses its built-in keys.
//!
//! A rule is `<action> = <chord>[, <chord>...]` or `<action> = none`, and it replaces the built-in keys of the action.
//! frn turns a user chord into the first built-in key of its action before the normal key handling, so each action
//! keeps one code path. A bad, unsafe or too large file never stops frn: frn uses its own keys for what it cannot
//! read and shows one `keys: ...` notice on the first frame.

use crate::app::{App, Focus};
use crate::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::{Path, PathBuf};

/// The most bytes that frn reads from the keys file.
pub const MAX_BYTES: usize = 16 * 1024;
/// The most rules that frn takes from the keys file. `MAX_BYTES` bounds the chords.
pub const MAX_RULES: usize = 128;

/// Keep each action's name, scope order and built-in keys together. The first key is the dispatch target.
macro_rules! actions {
    ($($action:ident $name:literal => $(($key:expr, $mods:expr)),+;)+) => {
        #[repr(u8)]
        #[derive(Clone, Copy)]
        enum Action { $($action),+ }
        use Action::*;
        const NAMES: &[u8] = concat!($($name, " ",)+).as_bytes().trim_ascii_end();
        const DEFAULTS: &[(Action, u8, u8)] = &[$($(($action, $key, $mods),)+)+];
    };
}

actions! {
    Quit "quit" => (b'q', C);
    Help "help" => (f(1), 0), (b'h', M);
    Save "save" => (b's', C);
    PathBar "path_bar" => (b'l', C);
    FocusTree "focus_tree" => (LEFT, C);
    FocusEditor "focus_editor" => (RIGHT, C);
    Find "find" => (b'f', C);
    GotoLine "goto_line" => (b'g', C);
    PrevFile "prev_file" => (b'o', C);
    ProjectSearch "project_search" => (b'f', C | S), (b'/', M);
    OpenExternal "open_external" => (b'o', M);
    CopyRef "copy_ref" => (f(4), 0), (b'k', M);
    NextChanged "next_changed" => (f(7), 0), (b'n', M);
    Follow "follow" => (f(8), 0), (b'f', M);
    ChangedOnly "changed_only" => (b'g', M);
    Diff "diff" => (b'd', M);
    Log "log" => (b'l', M);
    Commit "commit" => (b'c', M);
    Stage "stage" => (b's', M);
    Unstage "unstage" => (b'u', M);
    Push "push" => (b'p', M);
    NextHunk "next_hunk" => (f(6), 0), (b'.', M);
    PrevHunk "prev_hunk" => (f(6), S), (b',', M);

    TreeRootUp "tree_root_up" => (UP, M), (UP, C);
    NewItem "new_item" => (b'n', C);
    Rename "rename" => (f(2), 0), (b'r', M), (RIGHT, S);
    Trash "trash" => (DEL, 0);
    MoveCut "move_cut" => (b'x', C);
    MovePaste "move_paste" => (b'v', C);
    CopyPath "copy_path" => (b'c', C);
    TreeUndo "tree_undo" => (b'z', C);
    Duplicate "duplicate" => (b'd', C);

    WordLeft "word_left" => (LEFT, M), (LEFT, C | S), (b'b', M);
    WordRight "word_right" => (RIGHT, M), (RIGHT, C | S), (b'w', M);
    Undo "undo" => (b'z', C);
    Redo "redo" => (b'y', C), (b'z', C | S);
    DeleteWordBack "delete_word_back" => (BS, C), (BS, M), (b'w', C), (b'h', C);
    DeleteWordFwd "delete_word_fwd" => (DEL, C), (DEL, M);
}

/// The first action of the tree, and the first of the editor and the text fields.
const TREE: u8 = TreeRootUp as u8;
const EDIT: u8 = WordLeft as u8;

/// Keep a single table across builds. A rule for a missing feature can never activate its entries.
const MISSING: u64 = (if cfg!(feature = "desktop") { 0 } else { bits(&[OpenExternal]) })
    | (if cfg!(feature = "git") { 0 } else { bits(&[NextChanged, ChangedOnly, Diff, Log, NextHunk, PrevHunk]) })
    | (if cfg!(feature = "git-write") { 0 } else { bits(&[Commit, Stage, Unstage, Push]) })
    | (if cfg!(feature = "extras") { 0 } else { bits(&[Follow]) });

const fn bits(list: &[Action]) -> u64 {
    let (mut out, mut i) = (0, 0);
    while i < list.len() {
        out |= 1 << list[i] as u8;
        i += 1;
    }
    out
}

/// Key bytes of a chord: printable ASCII as itself (letters in lower case), F1 to F12 as `0x81..=0x8c`, and these.
const LEFT: u8 = 1;
const RIGHT: u8 = 2;
const UP: u8 = 3;
const DEL: u8 = 11;
const ESC: u8 = 13;
const BS: u8 = 14;
/// Non-printing keys, numbered from one.
const SPECIAL: [KeyCode; 14] = [
    KeyCode::Left,
    KeyCode::Right,
    KeyCode::Up,
    KeyCode::Down,
    KeyCode::Home,
    KeyCode::End,
    KeyCode::PageUp,
    KeyCode::PageDown,
    KeyCode::Tab,
    KeyCode::Enter,
    KeyCode::Delete,
    KeyCode::Insert,
    KeyCode::Esc,
    KeyCode::Backspace,
];
/// The key names of the file, the first of each key as F1 shows it, and their key bytes.
const KEY_NAMES: &[u8] = b"Left Right Up Down Home End PgUp PgDn Tab Enter Delete Insert Esc Backspace Space F1 F2 F3 \
F4 F5 F6 F7 F8 F9 F10 F11 F12 PageUp PageDown Del Ins Escape BS Return Plus Minus Comma";
// F1 to F12 are 0x81 to 0x8c.
const KEY_BYTES: [u8; 37] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, ESC, BS, b' ', 0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a,
    0x8b, 0x8c, 7, 8, 11, 12, ESC, BS, 10, b'+', b'-', b',',
];
/// Modifier bits of a chord, as in `KeyModifiers`.
const S: u8 = 1;
const C: u8 = 2;
const M: u8 = 4;
const fn f(n: u8) -> u8 {
    0x80 | n
}

const fn pack(key: u8, mods: u8) -> u16 {
    (mods as u16) << 8 | key as u16
}

/// Ctrl-Q, which always quits.
const QUIT: u16 = pack(b'q', C);
/// The chord of a `none` rule, which no key has. It keeps the action in F1.
const NONE: u16 = 0;

/// The parts of `s` between the bytes `sep`.
fn parts(s: &[u8], sep: u8) -> impl Iterator<Item = &[u8]> {
    s.split(move |&b| b == sep)
}

/// The place of `name` in the list of names `list`, in any case.
fn find(list: &[u8], name: &[u8]) -> Option<usize> {
    parts(list, b' ').position(|n| n.eq_ignore_ascii_case(name))
}

/// The chord of a key, with letters in lower case and Shift as a modifier. None for a key that no rule can name.
#[inline(never)]
fn chord(ev: &KeyEvent) -> Option<u16> {
    if !ev.modifiers.supported() {
        return None;
    }
    let mut m = ev.modifiers.bits();
    let k = match ev.code {
        KeyCode::Char(c @ ' '..='~') => {
            if c.is_ascii_uppercase() {
                m |= S;
            }
            c.to_ascii_lowercase() as u8
        }
        KeyCode::F(n @ 1..=12) => f(n),
        KeyCode::BackTab => {
            m |= S;
            9
        }
        _ => SPECIAL.iter().position(|&key| key == ev.code)? as u8 + 1,
    };
    Some(pack(k, m))
}

/// A user chord or a built-in key that is off: (chord, action, the built-in key that a user chord stands for).
type Bind = (u16, u8, u16);

/// The actions of every view, and those of the editor and the text fields.
const GLOBAL: u64 = (1 << TREE) - 1;
const EDITOR: u64 = !((1 << EDIT) - 1);

/// Only translate actions the active view handles. An overlay owns its plain navigation and editing keys.
fn scope(app: &App, field: bool, ev: KeyEvent) -> u64 {
    const COMMON: u64 = bits(&[Quit, Help]);
    if app.prompt.is_some() {
        return 0;
    }
    if !field && app.help.is_none() && !app.has_git_overlay() {
        return if app.focus == Focus::Tree { !EDITOR } else { GLOBAL | EDITOR };
    }
    if ev.modifiers == KeyModifiers::NONE && !matches!(ev.code, KeyCode::F(_)) {
        return 0;
    }
    if app.help.is_some() {
        return COMMON;
    }
    if field {
        let mut active = COMMON | const { bits(&[WordLeft, WordRight, DeleteWordBack, DeleteWordFwd]) };
        if app.bar.is_some() {
            active |= const { bits(&[FocusTree, FocusEditor, PathBar, Commit]) };
        } else if app.naming.is_some() {
            active |= 1 << FocusEditor as u8;
        } else if app.psearch.is_some() {
            active |= 1 << ProjectSearch as u8;
        }
        if app.git.writing() {
            active |= 1 << Save as u8;
        }
        return active;
    }
    #[cfg(feature = "git")]
    if app.diff.is_some() {
        return COMMON | const { bits(&[Save, Push, Diff, Log, FocusTree, NextHunk, PrevHunk]) };
    }
    COMMON
}

/// Opt-in user keys: the user chords of each named action, and the built-in keys that are off.
#[derive(Default)]
pub struct KeyMap {
    /// The user chords (a `none` rule as `NONE`), then the built-in keys of the actions that a rule names, which
    /// stand for nothing (0) and so are off. Ctrl-Q always quits.
    binds: Vec<Bind>,
    /// Bit `a` is set when a rule names action `a`.
    over: u64,
    /// The first problem with the file, for the status row of the first frame.
    pub warn: Option<String>,
    /// With rules, the help hints of the editor and of the tree and the start row with no file, made once so a frame
    /// makes none. Each names only keys that work there.
    hints: Option<[String; 3]>,
}

const NOT_READ: &str = "cannot be read";

impl KeyMap {
    /// The user keys of the file at `p` (see `path`), with the checks of `read`. With no file, the built-in keys.
    #[inline(never)]
    pub fn load(p: Option<PathBuf>) -> Self {
        match p.map_or(Ok(None), |p| read(&p)) {
            Ok(Some(bytes)) => Self::parse(&bytes),
            Ok(None) => Self::default(),
            Err(why) => {
                let mut warn = String::from("keys: frn uses its own keys, as the file ");
                warn.push_str(why);
                Self { warn: Some(warn), ..Self::default() }
            }
        }
    }

    /// The rules of a keys file. A line that frn cannot use changes nothing, and the first one goes to `warn`.
    #[inline(never)]
    pub fn parse(bytes: &[u8]) -> Self {
        let mut map = Self::default();
        let mut rules = 0;
        for (i, line) in parts(bytes, b'\n').enumerate() {
            let line = line.trim_ascii();
            if line.first().is_none_or(|&b| b == b'#') {
                continue;
            }
            rules += 1;
            let why = if rules > MAX_RULES { Some("over 128 rules, so frn left out the rest") } else { map.rule(line) };
            if let Some(why) = why
                && map.warn.is_none()
            {
                map.warn = Some(format!("keys: line {}: {why}", i + 1));
            }
            if rules > MAX_RULES {
                break;
            }
        }
        // If a clash took the last key of an action, show one "none" row for it.
        let mut unbound = map.over;
        for &(c, a, _) in &map.binds {
            if c != NONE {
                unbound &= !(1 << a);
            }
        }
        map.binds.retain(|&(c, a, _)| {
            if c != NONE {
                return true;
            }
            let keep = unbound >> a & 1 != 0;
            unbound &= !(1 << a);
            keep
        });
        for &(a, k, m) in DEFAULTS {
            if map.over >> a as u8 & 1 != 0 {
                map.binds.push((pack(k, m), a as u8, 0));
            }
        }
        map.hints = Some([map.row(GLOBAL | EDITOR, false), map.row(!EDITOR, false), map.row(!EDITOR, true)]);
        map
    }

    /// The help hint (`Keys: F1`) of the scope `active`, or with `bare` its start row with no file. Each names the
    /// first key of help and of save that works there: the first key of the rule of the action, as a rule's keys
    /// belong to it alone, else the first of its built-in keys that no rule of the scope took.
    #[inline(never)]
    fn row(&self, active: u64, bare: bool) -> String {
        let mut s = Vec::new();
        for a in [Help, Save].into_iter().take(1 + usize::from(bare)) {
            let (keys, what): (&[u16], &str) = match a {
                Help => (&[pack(f(1), 0), pack(b'h', M)], " keys · "),
                _ => (&[pack(b's', C)], " save · "),
            };
            let a = a as u8;
            let c = if self.over >> a & 1 != 0 {
                self.binds.iter().find(|b| b.1 == a && b.2 != 0).map_or(NONE, |b| b.0)
            } else {
                let free = |&c: &u16| !self.binds.iter().any(|&(b, o, _)| b == c && active >> o & 1 != 0);
                keys.iter().copied().find(free).unwrap_or(NONE)
            };
            if c != NONE {
                s.extend_from_slice(if bare { b"" } else { b"Keys: " });
                show(c, &mut s);
                s.extend_from_slice(if bare { what.as_bytes() } else { b"" });
            }
        }
        s.extend_from_slice(if bare { b"Ctrl-Q quit" } else { b"" });
        String::from_utf8(s).unwrap_or_default()
    }

    /// Takes one rule, or returns why not. A chord that an earlier rule had in an overlapping scope moves to this
    /// rule, and that is returned as a problem too.
    #[inline(never)]
    fn rule(&mut self, line: &[u8]) -> Option<&'static str> {
        let Some(eq) = line.iter().position(|&b| b == b'=') else { return Some("a rule is <action> = <keys>") };
        let (name, keys) = line.split_at(eq);
        let Some(a) = find(NAMES, name.trim_ascii()) else { return Some("unknown action") };
        let a = a as u8;
        if MISSING >> a & 1 != 0 {
            return Some("that action is not in this build");
        }
        let to = DEFAULTS.iter().find(|d| d.0 as u8 == a).map_or(0, |d| pack(d.1, d.2));
        let keys = crate::text::slice_from(keys, 1).trim_ascii();
        // Ctrl-Q always quits, so it is the first key of a quit rule.
        // Three modifier bits and one key byte. Deduplicate aliases and test clashes in constant time per chord.
        let mut seen = [false; 1 << 11];
        let mut new = Vec::new();
        let mut add = |c: u16| {
            if !std::mem::replace(&mut seen[usize::from(c)], true) {
                new.push((c, a, to));
            }
        };
        if a == Quit as u8 {
            add(QUIT);
        }
        if !keys.eq_ignore_ascii_case(b"none") {
            for k in parts(keys, b',') {
                match parse_chord(k.trim_ascii()) {
                    Ok(QUIT) if a != Quit as u8 => return Some("Ctrl-Q stays quit"),
                    Ok(c) => add(c),
                    Err(why) => return Some(why),
                }
            }
        } else if a == Quit as u8 {
            return Some("quit keeps Ctrl-Q, so quit = none does nothing");
        } else {
            add(NONE);
        }
        // An earlier rule of another action that had one of these keys in an overlapping scope keeps `none` in its
        // place, so F1 shows that the key moved.
        let mut clash = None;
        self.binds.retain_mut(|(b, o, _)| {
            if *b != NONE && *o != a && seen[usize::from(*b)] && (*o < TREE || a < TREE || (*o < EDIT) == (a < EDIT)) {
                (*b, clash) = (NONE, Some("a key of this rule was on an earlier rule, which loses it"));
            }
            *o != a
        });
        self.binds.append(&mut new);
        self.over |= 1 << a;
        clash
    }

    /// The key that `ev` stands for under the user rules, or None when a rule took the key away from its action.
    #[inline(never)]
    pub fn map(app: &App, ev: KeyEvent, field: bool) -> Option<KeyEvent> {
        // With no rules only Alt-B/W need translating, including legacy ESC B/W.
        let binds = &app.keymap.binds;
        if binds.is_empty() && !matches!(ev.code, KeyCode::Char('b' | 'B' | 'w' | 'W')) {
            return Some(ev);
        }
        let Some(c) = chord(&ev) else { return Some(ev) };
        let active = scope(app, field, ev);
        let plain = c & !pack(0, S);
        let mut target = None;
        for &(b, a, to) in binds {
            if active >> a & 1 == 0 {
                continue;
            }
            // Exact user chords take priority over implicit Shift and both precede disabled defaults.
            if b == c {
                if to != 0 || target.is_none() {
                    target = Some(to);
                }
                break;
            }
            if b == plain && target.is_none() {
                if a == WordLeft as u8 || a == WordRight as u8 {
                    target = Some(if to == 0 { 0 } else { to | pack(0, S) });
                } else if (c as u8).is_ascii_punctuation() {
                    target = Some(to);
                }
            }
        }
        let to = match target {
            Some(0) => return None,
            Some(to) => to,
            None if active >> EDIT & 1 != 0 && plain == pack(b'b', M) => pack(LEFT, M) | (c & pack(0, S)),
            None if active >> EDIT & 1 != 0 && plain == pack(b'w', M) => pack(RIGHT, M) | (c & pack(0, S)),
            None => return Some(ev),
        };
        let (k, m) = (to as u8, (to >> 8) as u8);
        let code = match k {
            0x81.. => KeyCode::F(k & 0x7f),
            0x20.. => KeyCode::Char(char::from(k)),
            _ => *SPECIAL.get(usize::from(k.wrapping_sub(1)))?,
        };
        Some(KeyEvent::new_with_kind(code, KeyModifiers::from_bits(m), ev.kind))
    }

    /// The first rows of F1, in the form of the help text: each user key (or `none`) and its action, in the order of
    /// the file. Empty with no rules.
    #[inline(never)]
    pub fn help(&self) -> String {
        if self.over == 0 {
            return String::new();
        }
        let mut s = b"Your keys (frn/keys), in place of the keys below\n".to_vec();
        for &(c, a, _) in self.binds.iter().filter(|b| b.2 != 0) {
            show(c, &mut s);
            s.push(b'\t');
            s.extend_from_slice(parts(NAMES, b' ').nth(usize::from(a)).unwrap_or_default());
            s.push(b'\n');
        }
        s.push(b'\n');
        String::from_utf8(s).unwrap_or_default()
    }

    /// The help hint of the bottom row in the editor (0) or the tree (1), such as `Keys: F1`, or the start row with
    /// no file (2). A hint is empty when no help key works there.
    pub(crate) fn hint(&self, i: usize) -> &str {
        match &self.hints {
            Some(h) => h.get(i).map_or("", String::as_str),
            None => ["Keys: F1", "Keys: F1", "F1 keys · Ctrl-S save · Ctrl-Q quit"].get(i).copied().unwrap_or(""),
        }
    }
}

const MOD_NAMES: &[(u8, &[u8])] = &[(C, b"Ctrl-"), (M, b"Alt-"), (S, b"Shift-")];

/// A chord as F1 shows it, such as `Ctrl-Shift-F` or `Alt-Left`.
#[inline(never)]
fn show(c: u16, s: &mut Vec<u8>) {
    if c == NONE {
        return s.extend_from_slice(b"none");
    }
    let (m, k) = ((c >> 8) as u8, c as u8);
    for &(bit, name) in MOD_NAMES {
        if m & bit != 0 {
            s.extend_from_slice(name);
        }
    }
    match k {
        0x21..=0x7e => s.push(k.to_ascii_uppercase()),
        _ => {
            let i = KEY_BYTES.iter().position(|&key| key == k).unwrap_or_default();
            s.extend_from_slice(parts(KEY_NAMES, b' ').nth(i).unwrap_or_default());
        }
    }
}

/// One chord of a rule, in any case: modifiers `ctrl`, `alt` and `shift` joined by `+` or `-`, then a key name,
/// `f1` to `f12`, or one printable character.
#[inline(never)]
fn parse_chord(mut s: &[u8]) -> Result<u16, &'static str> {
    let mut m = 0;
    while let Some(i) = s.iter().position(|&b| b == b'+' || b == b'-').filter(|&i| i > 0 && i + 1 < s.len()) {
        let (head, rest) = s.split_at(i);
        match find(b"shift ctrl alt super", head) {
            Some(3) => return Err("super belongs to the window manager"),
            Some(bit) => m |= 1 << bit,
            None => return Err("unknown modifier"),
        }
        s = crate::text::slice_from(rest, 1);
    }
    let k = match *s {
        [b] if b.is_ascii_graphic() => b.to_ascii_lowercase(),
        _ => match find(KEY_NAMES, s).and_then(|i| KEY_BYTES.get(i)) {
            Some(&k) => k,
            None => return Err("unknown key"),
        },
    };
    if m & (C | M) == 0 && (b' '..=b'~').contains(&k) {
        return Err("a key that types text needs ctrl or alt");
    }
    if k == b'[' && m & (C | M) == M {
        return Err("alt+[ starts terminal escape codes");
    }
    Ok(pack(k, m))
}

/// The keys file: `$XDG_CONFIG_HOME/frn/keys` when that is an absolute path, else `$HOME/.config/frn/keys` when
/// `HOME` is absolute. Never a path from the working folder.
#[inline(never)]
pub fn path(xdg: Option<&std::ffi::OsStr>, home: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    fn abs(v: Option<&std::ffi::OsStr>) -> Option<&Path> {
        v.map(Path::new).filter(|p| p.is_absolute() && !p.components().any(|c| c == std::path::Component::ParentDir))
    }
    let (dir, tail) = match abs(xdg) {
        Some(x) => (x, "frn/keys"),
        None => (abs(home)?, ".config/frn/keys"),
    };
    Some(dir.join(tail))
}

/// Walk from the root, using each checked directory descriptor for the next open. No symlink is followed to
/// open a file. On a symlinked home a missing file still gives no notice.
#[inline(never)]
fn read(p: &Path) -> Result<Option<Vec<u8>>, &'static str> {
    use crate::fsio::{cstring, facts, openat2_raw};
    use std::io::Read;
    use std::os::fd::AsRawFd;
    if !p.is_absolute() {
        return Err(NOT_READ);
    }
    let mut parent = None;
    let mut parts = p.iter();
    let f = loop {
        let name = cstring(Path::new(parts.next().ok_or(NOT_READ)?)).map_err(|_| NOT_READ)?;
        let last = parts.as_path().as_os_str().is_empty();
        let flags = if last {
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY
        } else {
            libc::O_PATH | libc::O_DIRECTORY
        } | libc::O_CLOEXEC;
        let dir = parent.as_ref().map_or(libc::AT_FDCWD, AsRawFd::as_raw_fd);
        let fd = match openat2_raw(dir, &name, flags as u64, libc::RESOLVE_NO_SYMLINKS) {
            Ok(f) => f,
            Err(e) => match e.raw_os_error() {
                Some(libc::ENOENT) => return Ok(None),
                Some(libc::ELOOP | libc::ENOTDIR) => {
                    // Only a diagnostic. Never use the result to open or trust a file.
                    if !last && matches!(p.try_exists(), Ok(false)) {
                        return Ok(None);
                    }
                    return Err("is a symlink, or a folder on its path is one");
                }
                _ => return Err(NOT_READ),
            },
        };
        let fa = facts(&fd).map_err(|_| NOT_READ)?;
        if last {
            // SAFETY: geteuid only reads the id of this process.
            if fa.mode & libc::S_IFMT != libc::S_IFREG || fa.uid != unsafe { libc::geteuid() } || fa.mode & 0o022 != 0 {
                return Err("is not a file of the user that only the user can write");
            }
            break fd;
        }
        if !crate::trash::guards(&fa) {
            if matches!(p.try_exists(), Ok(false)) {
                return Ok(None);
            }
            return Err("is in a folder that another user can change");
        }
        parent = Some(fd);
    };
    // One byte past the cap tells a file that is too big.
    let mut bytes = Vec::new();
    (&f).take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes).map_err(|_| NOT_READ)?;
    if bytes.len() > MAX_BYTES {
        return Err("is over 16 KiB");
    }
    if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
        return Err("is not UTF-8 text");
    }
    Ok(Some(bytes))
}
