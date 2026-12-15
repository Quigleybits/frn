//! The path bar on the top row: edit the root path, Tab completion of folder names, Enter and Esc.
use crate::buffer::{Pos, place};
use crate::event::KeyCode;
use crate::slow::OneRx;
use crate::text::{cell_width, clusters, show};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use unicode_segmentation::GraphemeCursor;

pub fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// A pasted `path:line` or `path:line:column`: the path and the place.
pub fn split_place(text: &str) -> Option<(&str, Pos)> {
    let (rest, _) = text.rsplit_once(':')?;
    let path = rest.rsplit_once(':').filter(|(_, line)| place(line).is_some()).map_or(rest, |(path, _)| path);
    (!path.is_empty()).then_some((path, place(crate::text::str_from(text, path.len() + 1))?))
}

/// The path that `text` names. `~` is the home folder, and a relative path starts at `root`. Quotes around a pasted
/// path go away, with the spaces around them. With no quotes, a final space is part of the name.
pub fn expand(text: &str, root: &Path) -> PathBuf {
    let text = text.trim_start();
    let text =
        if text.trim_end().ends_with('"') { text.trim_end().trim_matches('"') } else { text.trim_start_matches('"') };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match (text.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => root.join(text),
    }
}

#[inline]
fn fold_char(c: char) -> impl Iterator<Item = char> {
    c.to_lowercase().map(|l| if l == 'ς' { 'σ' } else { l })
}

#[inline]
fn next_folded(chars: &mut std::str::Chars<'_>, cur: &mut Option<std::char::ToLowercase>) -> Option<char> {
    loop {
        if let Some(it) = cur.as_mut()
            && let Some(c) = it.next()
        {
            return Some(if c == 'ς' { 'σ' } else { c });
        }
        *cur = Some(chars.next()?.to_lowercase());
    }
}

/// Case-insensitive prefix strip using the same Unicode folding as `tree::fold`.
/// Returns the remaining suffix slice of `name` on match (never slices mid-character), streaming `partial` lazily
/// with zero allocations so mismatched long inputs reject in O(1).
pub(crate) fn strip_prefix_ci<'a>(name: &'a str, partial: &str) -> Option<&'a str> {
    let Some(&want) = partial.as_bytes().first() else { return Some(name) };
    let first = *name.as_bytes().first()?;
    if first.is_ascii() && want.is_ascii() {
        if !first.eq_ignore_ascii_case(&want) {
            return None;
        }
        if let Some((start, rest)) = name.split_at_checked(partial.len())
            && start.is_ascii()
            && partial.is_ascii()
        {
            return start.eq_ignore_ascii_case(partial).then_some(rest);
        }
    }
    let mut p_chars = partial.chars();
    let mut p_cur = None;
    let mut peek_p = next_folded(&mut p_chars, &mut p_cur);
    for (at, c) in name.char_indices() {
        for fc in fold_char(c) {
            if peek_p != Some(fc) {
                return None;
            }
            peek_p = next_folded(&mut p_chars, &mut p_cur);
        }
        if peek_p.is_none() {
            return Some(crate::text::str_from(name, at + c.len_utf8()));
        }
    }
    None
}

/// Resolves an absolute path that does not exist verbatim on disk by walking from `/` and resolving
/// missing components case-insensitively (using `tree::fold`). Exact on-disk components always win;
/// any component with 0 or >= 2 case-insensitive matches fails closed and returns `None`.
pub(crate) fn resolve_ci_path(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    if !path.is_absolute() {
        return None;
    }
    let mut cur = PathBuf::new();
    let mut changed = false;
    for comp in path.components() {
        match comp {
            Component::Normal(name) => {
                let next = cur.join(name);
                match std::fs::symlink_metadata(&next) {
                    Ok(_) => cur = next,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        let want = name.to_str()?;
                        let want_ascii = want.is_ascii();
                        let want_folded = crate::tree::fold(want);
                        let want_key = want_folded.as_deref().unwrap_or(want);
                        let mut matched: Option<std::ffi::OsString> = None;
                        for entry in std::fs::read_dir(&cur).ok()? {
                            let Ok(entry) = entry else { continue };
                            let ename = entry.file_name();
                            let Some(s) = ename.to_str() else { continue };
                            let hit = if want_ascii && s.is_ascii() {
                                s.eq_ignore_ascii_case(want)
                            } else {
                                let fs = crate::tree::fold(s);
                                fs.as_deref().unwrap_or(s) == want_key
                            };
                            if hit {
                                if matched.is_some() {
                                    return None;
                                }
                                matched = Some(ename);
                            }
                        }
                        cur.push(matched?);
                        changed = true;
                    }
                    Err(_) => return None,
                }
            }
            other => cur.push(other),
        }
    }
    (changed && cur != path).then_some(cur)
}

pub(crate) fn effective_base(base: &str, root: &Path, resolved: Option<&Path>, home: Option<&Path>) -> String {
    let Some(resolved) = resolved else {
        return base.to_string();
    };
    let trimmed = base.trim_start().trim_start_matches('"');
    if let Some(rest) = trimmed.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with('/'))
        && let Some(home) = home
        && let Ok(rel) = resolved.strip_prefix(home)
    {
        return if rel.as_os_str().is_empty() {
            "~/".to_string()
        } else {
            format!("~/{}/", shown(rel).trim_end_matches('/'))
        };
    }
    if !trimmed.starts_with('/')
        && let Ok(rel) = resolved.strip_prefix(root)
    {
        return if rel.as_os_str().is_empty() {
            String::new()
        } else {
            format!("{}/", shown(rel).trim_end_matches('/'))
        };
    }
    let s = shown(resolved);
    if s.ends_with('/') { s } else { format!("{s}/") }
}

type DirEntries = (Option<PathBuf>, Vec<String>);

/// The resolved folder (when `dir` matched case-insensitively) and the sorted names of the folders in it.
/// It runs on a reader thread. Only a link costs a stat.
fn folders(dir: &Path) -> DirEntries {
    let (resolved, entries) = match std::fs::read_dir(dir) {
        Ok(entries) => (None, Some(entries)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match resolve_ci_path(dir).and_then(|r| std::fs::read_dir(&r).ok().map(|e| (r, e))) {
                Some((r, entries)) => (Some(r), Some(entries)),
                None => (None, None),
            }
        }
        Err(_) => (None, None),
    };
    let mut names = Vec::new();
    if let Some(entries) = entries {
        for e in entries {
            let Ok(e) = e else { continue };
            let is_dir =
                |t: std::fs::FileType| t.is_dir() || (t.is_symlink() && crate::tree::link_dir(&e.path(), &mut true));
            if e.file_type().is_ok_and(is_dir) {
                names.push(e.file_name().to_string_lossy().into_owned());
            }
        }
    }
    (resolved, crate::tree::sorted_names(names.into_iter()))
}

/// The longest case-insensitive start that all `names` share, preserving the casing of `names[0]`.
fn common(names: &[String]) -> &str {
    let mut prefix = names[0].as_str();
    for name in &names[1..] {
        if prefix.is_ascii() && name.is_ascii() {
            let end = prefix.bytes().zip(name.bytes()).take_while(|(a, b)| a.eq_ignore_ascii_case(b)).count();
            prefix = crate::text::str_to(prefix, end);
        } else {
            let mut end = 0;
            let mut b_chars = name.chars();
            let mut b_cur: Option<std::iter::Peekable<std::char::ToLowercase>> = None;
            'outer: for (at, a) in prefix.char_indices() {
                for fa in fold_char(a) {
                    let fb = loop {
                        if let Some(it) = b_cur.as_mut()
                            && let Some(c) = it.next()
                        {
                            break if c == 'ς' { 'σ' } else { c };
                        }
                        let Some(next_b) = b_chars.next() else { break 'outer };
                        b_cur = Some(next_b.to_lowercase().peekable());
                    };
                    if fa != fb {
                        break 'outer;
                    }
                }
                if b_cur.as_mut().is_none_or(|it| it.peek().is_none()) {
                    end = at + a.len_utf8();
                }
            }
            prefix = crate::text::str_to(prefix, end);
        }
        if prefix.is_empty() {
            break;
        }
    }
    prefix
}

type Dirs = (PathBuf, Option<DirEntries>, OneRx<DirEntries>);

#[inline]
fn is_plain(b: u8) -> bool {
    (0x20..=0x7e).contains(&b)
}

fn plain_ascii(s: &str) -> bool {
    crate::simd::printable(s.as_bytes()) == s.len()
}

#[inline]
fn word_class(g: &str) -> u8 {
    let c = g.chars().next().unwrap_or(' ');
    if c.is_alphanumeric() || c == '_' { 2 } else { u8::from(!c.is_whitespace() && c != '/') }
}

#[inline]
fn count_chars(s: &str) -> usize {
    if s.is_ascii() { s.len() } else { s.chars().count() }
}

#[derive(Clone, Copy)]
struct TextCache {
    len_chars: usize,
    ascii: bool,
    plain: bool,
    marks: [(usize, usize); 3],
}

impl TextCache {
    fn from_str(s: &str) -> Self {
        let ascii = s.is_ascii();
        let plain = ascii && plain_ascii(s);
        let len_chars = if ascii { s.len() } else { s.chars().count() };
        Self { len_chars, ascii, plain, marks: [(0, 0), (len_chars, s.len()), (0, 0)] }
    }
}

/// Maximum byte distance at which a cached `GraphemeCursor` (or byte 0) is walked instead of created cold.
const GCUR_REUSE_MAX: usize = 16_384;

/// Shared grapheme display and cell-width helper for drawing, scrolling, and hit-testing.
fn cluster_cell<'a>(g: &'a str, cx: usize, width: usize, is_caret: bool, scratch: &'a mut String) -> (&'a str, usize) {
    if g.len() == 1 && is_plain(g.as_bytes()[0]) {
        return (g, 1);
    }
    scratch.clear();
    show(scratch, g, cx, if width == 0 { usize::MAX } else { width });
    let w = if scratch.is_ascii() { scratch.len() } else { usize::from(cell_width(scratch)) };
    if w == 0 && is_caret { (" ", 1) } else { (scratch.as_str(), w) }
}

/// 4-state tab-phase backward DP step: prepends `g` ahead of suffix widths `suf[cx % 4]`, capped at `width + 1`.
fn dp_step(suf: [usize; 4], g: &str, width: usize, is_caret: bool, scratch: &mut String) -> [usize; 4] {
    let cap = width + 1;
    let mut next = [0; 4];
    if g == "\t" {
        for (p, dst) in next.iter_mut().enumerate() {
            let w = (4 - p).min(width);
            *dst = w.saturating_add(suf[(p + w) & 3]).min(cap);
        }
    } else {
        let w = cluster_cell(g, 0, width, is_caret, scratch).1;
        for (p, dst) in next.iter_mut().enumerate() {
            *dst = w.saturating_add(suf[(p + w) & 3]).min(cap);
        }
    }
    next
}

pub struct Bar {
    text: String,
    /// The cursor, in characters.
    pub cur: usize,
    pub anchor: Option<usize>,
    pub scroll: usize,
    /// The rest of the first match, shown dim after the cursor.
    pub hint: String,
    /// Full on-disk completion target (`{effective_base}{first}/`) applied by `accept_hint`.
    hint_target: Option<String>,
    /// Cached char length, ASCII/plain flags, and three true-LRU `(char, byte)` bookmarks for O(1) navigation.
    cache: Cell<TextCache>,
    /// Three true-LRU warm `GraphemeCursor` slots keeping `cur`, `scroll`, and `anchor` hot simultaneously.
    gcurs: Cell<[Option<GraphemeCursor>; 3]>,
    /// Cached validated `(raw_anchor, snapped_char, snapped_byte)` boundary so distant selections stay O(1).
    anchor_snap: Cell<Option<(usize, usize, usize)>>,
    /// Monotonic counter incremented whenever `self.text` content actually changes.
    edits: u64,
    /// After the second Tab: the text before the name, the matches and the shown match.
    cycle: Option<(String, Vec<String>, usize)>,
    /// The folder of the last name, its folder names when the read ended, and the read on a thread.
    dirs: Option<Dirs>,
}

impl Bar {
    pub fn new(text: String) -> Self {
        let c = TextCache::from_str(&text);
        Self {
            cur: c.len_chars,
            anchor: None,
            scroll: 0,
            text,
            hint: String::new(),
            hint_target: None,
            cache: Cell::new(c),
            gcurs: Cell::new([None, None, None]),
            anchor_snap: Cell::new(None),
            edits: 0,
            cycle: None,
            dirs: None,
        }
    }

    /// The text from byte `start` up to byte `end`.
    fn segment(&self, start: usize, end: usize) -> &str {
        crate::text::str_span(&self.text, start, end)
    }

    /// The text from byte `start`.
    fn suffix(&self, start: usize) -> &str {
        crate::text::str_from(&self.text, start)
    }
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn edits(&self) -> u64 {
        self.edits
    }

    #[inline]
    fn cache(&self) -> TextCache {
        self.cache.get()
    }

    pub fn len_chars(&self) -> usize {
        self.cache().len_chars
    }

    fn save_gcur(&self, gc: GraphemeCursor) {
        let pos = gc.cur_cursor();
        if pos <= 128 {
            return;
        }
        let mut slots = self.gcurs.take();
        let hit = slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| slot.as_ref().map(|c| (i, c.cur_cursor().abs_diff(pos))))
            .filter(|&(_, d)| d <= 64)
            .min_by_key(|&(_, d)| d)
            .map(|(i, _)| i);
        match hit {
            Some(0) => slots[0] = Some(gc),
            Some(1) => slots = [Some(gc), slots[0].take(), slots[2].take()],
            Some(2) | None => slots = [Some(gc), slots[0].take(), slots[1].take()],
            Some(_) => unreachable!(),
        }
        self.gcurs.set(slots);
    }

    /// Reuses and promotes to MRU the closest cached `GraphemeCursor` within `GCUR_REUSE_MAX` of `b` (or byte 0 if `b <= 128`).
    fn take_gcur(&self, b: usize) -> Option<GraphemeCursor> {
        let mut slots = self.gcurs.take();
        let best = slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| slot.as_ref().map(|c| (i, c.cur_cursor().abs_diff(b))))
            .min_by_key(|&(_, d)| d);
        let out = if let Some((i, _)) = best.filter(|&(_, d)| d <= GCUR_REUSE_MAX && d < b) {
            let gc = slots[i].clone().unwrap();
            match i {
                1 => slots.swap(0, 1),
                2 => slots.rotate_right(1),
                _ => {}
            }
            Some(gc)
        } else if b <= 128 {
            Some(GraphemeCursor::new(0, self.text.len(), true))
        } else {
            None
        };
        self.gcurs.set(slots);
        out
    }

    /// Returns a `GraphemeCursor` at `b` (which must already be a grapheme boundary), reusing a warm cached cursor.
    fn gcur_at_boundary(&self, b: usize) -> GraphemeCursor {
        let len_b = self.text.len();
        if b == 0 {
            return GraphemeCursor::new(0, len_b, true);
        }
        let Some(mut gc) = self.take_gcur(b) else {
            return GraphemeCursor::new(b, len_b, true);
        };
        while gc.cur_cursor() > b {
            if gc.prev_boundary(&self.text, 0).ok().flatten().is_none() {
                break;
            }
        }
        while gc.cur_cursor() < b {
            if gc.next_boundary(&self.text, 0).ok().flatten().is_none() {
                break;
            }
        }
        gc
    }

    /// Returns `(gc, start_b, end_b)` for the grapheme containing byte offset `b` (or `(gc, len_b, len_b)` at end),
    /// with `gc` positioned at `end_b` and saved in `self.gcurs`.
    fn grapheme_bounds_at(&self, b: usize) -> (GraphemeCursor, usize, usize) {
        let len_b = self.text.len();
        if b >= len_b {
            let gc = self.gcur_at_boundary(len_b);
            self.save_gcur(gc.clone());
            return (gc, len_b, len_b);
        }
        if let Some(mut gc) = self.take_gcur(b) {
            while gc.cur_cursor() > b {
                if gc.prev_boundary(&self.text, 0).ok().flatten().is_none() {
                    break;
                }
            }
            loop {
                let st = gc.cur_cursor();
                let en = gc.next_boundary(&self.text, 0).ok().flatten().unwrap_or(len_b);
                if b < en || en >= len_b {
                    self.save_gcur(gc.clone());
                    return (gc, st, en);
                }
            }
        }
        let mut gc = GraphemeCursor::new(b, len_b, true);
        let start_b = if gc.is_boundary(&self.text, 0).unwrap_or(true) {
            b
        } else {
            gc.prev_boundary(&self.text, 0).ok().flatten().unwrap_or(0)
        };
        let end_b = gc.next_boundary(&self.text, 0).ok().flatten().unwrap_or(len_b);
        self.save_gcur(gc.clone());
        (gc, start_b, end_b)
    }

    fn char_to_byte(&self, col: usize) -> (usize, usize) {
        let mut c = self.cache();
        let len_b = self.text.len();
        if c.ascii {
            let i = col.min(len_b);
            return (i, i);
        }
        if col == 0 {
            return (0, 0);
        }
        if col >= c.len_chars {
            return (c.len_chars, len_b);
        }
        if let Some((_, sc, sb)) = self.anchor_snap.get()
            && col == sc
        {
            return (sc, sb);
        }
        let bytes = self.text.as_bytes();
        let (mut best_slot, mut best, mut best_dist) = (None, (0usize, 0usize), col);
        if c.len_chars - col < best_dist {
            best = (c.len_chars, len_b);
            best_dist = c.len_chars - col;
        }
        if let Some((_, sc, sb)) = self.anchor_snap.get() {
            let d = col.abs_diff(sc);
            if d < best_dist {
                (best_slot, best, best_dist) = (None, (sc, sb), d);
            }
        }
        for (slot, &(mc, mb)) in c.marks.iter().enumerate() {
            let d = col.abs_diff(mc);
            if d < best_dist {
                (best_slot, best, best_dist) = (Some(slot), (mc, mb), d);
            }
        }
        let (ac, mut b) = best;
        if col > ac {
            let mut rem = col - ac;
            while rem > 0 && b < bytes.len() {
                b += 1;
                while b < bytes.len() && (bytes[b] & 0xc0) == 0x80 {
                    b += 1;
                }
                rem -= 1;
            }
        } else if col < ac {
            let mut rem = ac - col;
            while rem > 0 && b > 0 {
                b -= 1;
                while b > 0 && (bytes[b] & 0xc0) == 0x80 {
                    b -= 1;
                }
                rem -= 1;
            }
        }
        match best_slot {
            Some(0) if best_dist <= 16 => c.marks[0] = (col, b),
            Some(1) if best_dist <= 16 => c.marks = [(col, b), c.marks[0], c.marks[2]],
            Some(2) if best_dist <= 16 => c.marks = [(col, b), c.marks[0], c.marks[1]],
            _ => c.marks = [(col, b), c.marks[0], c.marks[1]],
        }
        self.cache.set(c);
        (col, b)
    }

    fn byte_at(&self, col: usize) -> usize {
        self.char_to_byte(col).1
    }

    /// `(start, end)` char indices of the grapheme cluster containing `col` (or `(len, len)` at end) in O(1).
    fn snap_bounds(&self, col: usize) -> (usize, usize) {
        let c = self.cache();
        if c.ascii {
            let bytes = self.text.as_bytes();
            let i = col.min(bytes.len());
            if i == bytes.len() {
                return (i, i);
            }
            if i > 0 && bytes[i - 1] == b'\r' && bytes[i] == b'\n' {
                return (i - 1, i + 1);
            }
            if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                return (i, i + 2);
            }
            return (i, i + 1);
        }
        let (ci, b) = self.char_to_byte(col);
        if b >= self.text.len() {
            return (ci, ci);
        }
        let (_, start_b, end_b) = self.grapheme_bounds_at(b);
        let start_c = ci - count_chars(self.segment(start_b, b));
        let end_c = start_c + count_chars(self.segment(start_b, end_b));
        (start_c, end_c)
    }

    pub fn snap(&self, col: usize) -> usize {
        self.snap_bounds(col).0
    }

    fn snap_end(&self, col: usize) -> usize {
        let (st, en) = self.snap_bounds(col);
        if col > st && col < en { en } else { st }
    }

    fn step(&self, col: usize, forward: bool) -> usize {
        if self.cache().ascii {
            let (st, en) = self.snap_bounds(col);
            if forward {
                return en;
            }
            if st == 0 {
                return 0;
            }
            let b = self.text.as_bytes();
            return if st >= 2 && b[st - 2] == b'\r' && b[st - 1] == b'\n' { st - 2 } else { st - 1 };
        }
        let (ci, b) = self.char_to_byte(col);
        let (mut gc, st_b, en_b) = self.grapheme_bounds_at(b);
        let st = ci - count_chars(self.segment(st_b, b));
        if forward {
            return st + count_chars(self.segment(st_b, en_b));
        }
        if st == 0 {
            return 0;
        }
        if gc.cur_cursor() > st_b {
            _ = gc.prev_boundary(&self.text, 0);
        }
        let prev_b = gc.prev_boundary(&self.text, 0).ok().flatten().unwrap_or(0);
        self.save_gcur(gc);
        st - count_chars(self.segment(prev_b, st_b))
    }

    fn snap_anchor(&self, col: usize) -> usize {
        if let Some((raw, sc, _)) = self.anchor_snap.get()
            && (col == raw || col == sc)
        {
            return sc;
        }
        let sc = self.snap(col);
        let sb = self.byte_at(sc);
        self.anchor_snap.set(Some((col, sc, sb)));
        sc
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        let (cur, a) = (self.snap(self.cur), self.snap_anchor(self.anchor?));
        (a != cur).then(|| (a.min(cur), a.max(cur)))
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|(a, b)| self.segment(self.byte_at(a), self.byte_at(b)))
    }

    pub fn select_all(&mut self) {
        self.set_selection(0, self.len_chars());
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    pub fn set_selection(&mut self, a: usize, b: usize) {
        let (a, b) = (self.snap_anchor(a), self.snap(b));
        (self.cur, self.anchor) = (b, (a != b).then_some(a));
        if self.anchor.is_some() {
            self.clear_hint();
        }
    }

    fn del(&mut self, a: usize, b: usize) -> bool {
        let (a, b) = (self.snap(a), self.snap(b));
        if a >= b {
            return false;
        }
        let (_, ab) = self.char_to_byte(a);
        let (_, bb) = self.char_to_byte(b);
        let mut c = self.cache();
        let (dc, db) = (b - a, bb - ab);
        crate::text::replace(&mut self.text, ab..bb, "");
        c.len_chars = c.len_chars.saturating_sub(dc);
        if self.text.is_empty() {
            (c.ascii, c.plain) = (true, true);
        }
        for m in &mut c.marks {
            if m.0 >= b {
                (m.0, m.1) = (m.0 - dc, m.1 - db);
            } else if m.0 > a {
                *m = (a, ab);
            }
        }
        self.cache.set(c);
        self.gcurs.set([None, None, None]);
        self.anchor_snap.set(None);
        self.edits = self.edits.wrapping_add(1);
        self.cur = self.snap(a);
        self.anchor = None;
        self.scroll = self.snap(self.scroll.min(self.cur));
        true
    }

    pub fn delete_selection(&mut self) -> bool {
        self.selection().is_some_and(|(a, b)| self.del(a, b))
    }

    /// Truncates the field to at most `max_bytes` UTF-8 bytes on a grapheme boundary. Returns true if truncated.
    #[inline(never)]
    pub fn truncate_bytes(&mut self, max_bytes: usize) -> bool {
        if self.text.len() <= max_bytes {
            return false;
        }
        let mut cut = max_bytes;
        while cut > 0 && !self.text.is_char_boundary(cut) {
            cut -= 1;
        }
        let end = count_chars(crate::text::str_to(&self.text, cut));
        let all = self.len_chars();
        self.del(end, all)
    }

    #[cfg(any(feature = "extras", test))]
    pub fn word_at(&self, col: usize) -> (usize, usize) {
        let (st, st_b) = self.char_to_byte(self.snap(col));
        let Some(first) = clusters(self.suffix(st_b)).next() else { return (st, st) };
        let c = word_class(first);
        let mut left = 0;
        let mut gc = self.gcur_at_boundary(st_b);
        let mut end_b = st_b;
        while let Some(prev_b) = gc.prev_boundary(&self.text, 0).ok().flatten() {
            let g = self.segment(prev_b, end_b);
            if word_class(g) != c {
                break;
            }
            left += count_chars(g);
            end_b = prev_b;
        }
        self.save_gcur(gc);
        let right: usize = clusters(self.suffix(st_b)).take_while(|g| word_class(g) == c).map(count_chars).sum();
        (st - left, st + right)
    }

    /// The text keys of all single-line fields. Returns false for other keys.
    pub fn edit_key(&mut self, code: KeyCode, ctrl: bool, alt: bool, shift: bool) -> bool {
        match code {
            KeyCode::Char('a') if ctrl && !alt => self.select_all(),
            KeyCode::Char('h' | 'w') if ctrl && !alt => self.delete_word(false),
            KeyCode::Char(_) if ctrl || alt => return false,
            KeyCode::Char(c) => self.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Backspace if ctrl || alt => self.delete_word(false),
            KeyCode::Backspace => self.delete(false),
            KeyCode::Delete if ctrl || alt => self.delete_word(true),
            KeyCode::Delete => self.delete(true),
            KeyCode::Left | KeyCode::Right if ctrl && !shift && !alt => return false,
            KeyCode::Left | KeyCode::Right if (alt && !ctrl) || (ctrl && shift && !alt) => {
                self.move_word(code == KeyCode::Right, shift)
            }
            KeyCode::Left | KeyCode::Right if !ctrl && !alt => {
                let r = code == KeyCode::Right;
                let to = (!shift)
                    .then(|| self.selection())
                    .flatten()
                    .map_or_else(|| self.step(self.cur, r), |(a, b)| if r { b } else { a });
                self.move_to(to, shift);
            }
            KeyCode::Home if !alt => self.move_to(0, shift),
            KeyCode::End if !alt => self.move_to(usize::MAX, shift),
            _ => return false,
        }
        true
    }

    fn word_target(&self, forward: bool) -> usize {
        let (cur, cur_b) = self.char_to_byte(self.snap(self.cur));
        if forward {
            let mut it = clusters(self.suffix(cur_b)).peekable();
            let mut n = 0;
            while let Some(&g) = it.peek() {
                if word_class(g) != 0 {
                    break;
                }
                n += g.chars().count();
                it.next();
            }
            if let Some(&first) = it.peek() {
                let c = word_class(first);
                for g in it.take_while(|g| word_class(g) == c) {
                    n += g.chars().count();
                }
            }
            cur + n
        } else {
            let mut gc = self.gcur_at_boundary(cur_b);
            let mut end_b = cur_b;
            let mut n = 0;
            let mut target_class = None;
            while let Some(prev_b) = gc.prev_boundary(&self.text, 0).ok().flatten() {
                let g = self.segment(prev_b, end_b);
                let wc = word_class(g);
                match target_class {
                    None if wc == 0 => {}
                    None => target_class = Some(wc),
                    Some(c) if wc == c => {}
                    Some(_) => break,
                }
                n += count_chars(g);
                end_b = prev_b;
            }
            self.save_gcur(gc);
            cur - n
        }
    }

    pub fn move_word(&mut self, forward: bool, select: bool) {
        self.move_to(self.word_target(forward), select);
    }

    pub fn delete_word(&mut self, forward: bool) {
        if !self.delete_selection() {
            self.cur = self.snap(self.cur);
            let t = self.word_target(forward);
            self.del(self.cur.min(t), self.cur.max(t));
        }
    }

    pub fn insert(&mut self, s: &str) {
        let mut clean;
        let s = if plain_ascii(s) || !s.contains(char::is_control) {
            s
        } else {
            clean = String::with_capacity(s.len());
            for c in s.chars() {
                if !c.is_control() {
                    clean.push(c);
                }
            }
            clean.as_str()
        };
        if s.is_empty() {
            return;
        }
        let (a, b) = self.selection().unwrap_or_else(|| {
            let cur = self.snap(self.cur);
            (cur, cur)
        });
        let (_, ab) = self.char_to_byte(a);
        let (_, bb) = if a == b { (a, ab) } else { self.char_to_byte(b) };
        if a < b && self.segment(ab, bb) == s {
            (self.cur, self.anchor) = (b, None);
            return;
        }
        let mut c = self.cache();
        let old_len = c.len_chars;
        let (dc, db) = (b - a, bb - ab);
        let s_ascii = s.is_ascii();
        // After removing controls, every remaining ASCII byte is printable.
        let added = if s_ascii { s.len() } else { s.chars().count() };
        crate::text::replace(&mut self.text, ab..bb, s);
        c.len_chars = c.len_chars - dc + added;
        if a == 0 && b == old_len {
            (c.ascii, c.plain) = (s_ascii, s_ascii);
        } else {
            c.ascii &= s_ascii;
            c.plain &= s_ascii;
        }
        for m in &mut c.marks {
            if m.0 >= b {
                (m.0, m.1) = (m.0 - dc + added, m.1 - db + s.len());
            } else if m.0 > a {
                *m = (a, ab);
            }
        }
        self.cache.set(c);
        self.gcurs.set([None, None, None]);
        self.anchor_snap.set(None);
        self.edits = self.edits.wrapping_add(1);
        (self.cur, self.anchor) = (self.snap_end(a + added), None);
        self.scroll = self.snap(self.scroll.min(self.cur));
    }

    pub fn delete(&mut self, forward: bool) {
        if !self.delete_selection() {
            self.cur = self.snap(self.cur);
            let t = self.step(self.cur, forward);
            self.del(self.cur.min(t), self.cur.max(t));
        }
    }

    fn clear_hint(&mut self) {
        self.hint.clear();
        self.hint_target = None;
    }

    pub fn move_to(&mut self, cur: usize, select: bool) {
        let from = self.snap(self.cur);
        let anchor = select.then(|| self.anchor.map_or_else(|| self.snap_anchor(from), |a| self.snap_anchor(a)));
        (self.anchor, self.cur) = (anchor, self.snap(cur));
        if self.anchor == Some(self.cur) {
            self.clear_selection();
        } else if self.anchor.is_some() {
            self.clear_hint();
        }
    }

    pub fn at_end(&self) -> bool {
        self.cur >= self.len_chars()
    }

    /// Accepts the dim completion hint at the end of the path bar, using the true on-disk casing and appending `/`.
    pub fn accept_hint(&mut self) -> bool {
        if self.hint.is_empty() || !self.at_end() || self.selection().is_some() {
            return false;
        }
        let target = self.hint_target.take().unwrap_or_else(|| format!("{}{}/", self.text, self.hint));
        self.set(target);
        self.clear_hint();
        self.cycle = None;
        true
    }

    pub fn set(&mut self, text: String) {
        if text != self.text {
            self.cache.set(TextCache::from_str(&text));
            self.gcurs.set([None, None, None]);
            self.anchor_snap.set(None);
            self.edits = self.edits.wrapping_add(1);
            self.text = text;
            self.clear_hint();
        }
        self.cur = self.len_chars();
        self.anchor = None;
        self.scroll = self.snap(self.scroll.min(self.cur));
    }

    /// Display width capped at `cap` cells, stopping early in O(cap) with zero per-grapheme allocations.
    pub fn display_width_capped(&self, cap: usize) -> usize {
        if self.cache().plain {
            return self.text.len().min(cap);
        }
        let (mut cx, mut scratch) = (0, String::new());
        for g in clusters(&self.text) {
            cx += cluster_cell(g, cx, 0, false, &mut scratch).1;
            if cx >= cap {
                return cap;
            }
        }
        cx
    }

    /// Rendered cells drawn within `width` cells from the current `scroll` (used by `ui::seek_rect` fallback).
    #[cfg(feature = "extras")]
    pub fn drawn_width(&self, width: usize) -> usize {
        if width == 0 {
            return 0;
        }
        let cur = self.snap(self.cur);
        let scroll = self.snap(self.scroll);
        if self.cache().plain {
            let len = self.text.len();
            let s = scroll.min(len);
            let cx = (len - s).min(width);
            return cx + usize::from(s + cx >= len && cur >= len && cx < width);
        }
        let (scroll, scroll_b) = self.char_to_byte(scroll);
        let (mut cx, mut ci, mut drawn_b, mut scratch) = (0, scroll, scroll_b, String::new());
        for g in clusters(self.suffix(scroll_b)) {
            let n = g.chars().count();
            let (_, cw) = cluster_cell(g, cx, width, cur >= ci && cur < ci + n, &mut scratch);
            if cx + cw > width {
                break;
            }
            (cx, ci, drawn_b) = (cx + cw, ci + n, drawn_b + g.len());
        }
        if drawn_b >= self.text.len() && cur >= ci && cx < width {
            cx += 1;
        }
        cx.min(width)
    }

    /// Measures `self.text[sb..]` from `cx = 0` in O(width), returning `(cur_fits, tail_w_if_fits, has_tab)`.
    #[allow(clippy::too_many_arguments)]
    fn measure_from(
        &self,
        sb: usize,
        sc: usize,
        cur: usize,
        cur_b: usize,
        width: usize,
        ew: usize,
        scratch: &mut String,
    ) -> (bool, Option<usize>, bool) {
        let (mut cx, mut ci, mut cur_fits, mut has_tab) = (0usize, sc, false, false);
        for g in clusters(self.suffix(sb)) {
            let n = g.chars().count();
            let is_cur = cur >= ci && cur < ci + n;
            has_tab |= g == "\t";
            let (_, cw) = cluster_cell(g, cx, width, is_cur, scratch);
            if cx + cw > width {
                return (cur_fits, None, has_tab);
            }
            if is_cur {
                cur_fits = true;
            }
            (cx, ci) = (cx + cw, ci + n);
        }
        if cur_b >= self.text.len() {
            cur_fits = cx + ew <= width;
        }
        (cur_fits, (cx + ew <= width).then_some(cx), has_tab)
    }

    /// Keeps `scroll` sticky when `cur` is visible in `width` cells, otherwise adjusts `scroll` minimally in O(width).
    pub fn sync_scroll(&mut self, width: usize) {
        self.cur = self.snap(self.cur);
        self.anchor = self.anchor.map(|a| self.snap_anchor(a)).filter(|&a| a != self.cur);
        self.scroll = self.snap(self.scroll);
        if width == 0 {
            return;
        }
        let mut scratch = String::new();
        let ew = if self.selection().is_some() || self.hint.is_empty() || plain_ascii(&self.hint) {
            1
        } else {
            clusters(&self.hint).next().map_or(1, |g| cluster_cell(g, 0, width, true, &mut scratch).1)
        }
        .min(width);
        if self.cache().plain {
            let len = self.text.len();
            let cw = if self.cur < len { 1 } else { ew };
            let s = self.scroll.min(self.cur).max((self.cur + cw).saturating_sub(width));
            return self.scroll = s.min((len + ew).saturating_sub(width));
        }
        let len_b = self.text.len();
        let (cur, cur_b) = self.char_to_byte(self.cur);
        let mut scroll_b = if self.scroll <= cur { self.byte_at(self.scroll) } else { cur_b };
        if self.scroll > cur {
            self.scroll = cur;
        } else if !self.measure_from(scroll_b, self.scroll, cur, cur_b, width, ew, &mut scratch).0 {
            let mut suf = if cur_b == len_b {
                [ew; 4]
            } else {
                let g = clusters(self.suffix(cur_b)).next().unwrap();
                dp_step([0; 4], g, width, true, &mut scratch)
            };
            let mut gc = self.gcur_at_boundary(cur_b);
            let (mut sb, mut sc) = (cur_b, cur);
            while let Some(prev_b) = gc.prev_boundary(&self.text, 0).ok().flatten() {
                let g = self.segment(prev_b, sb);
                let next = dp_step(suf, g, width, false, &mut scratch);
                if next[0] > width {
                    break;
                }
                (sb, sc, suf) = (prev_b, sc - count_chars(g), next);
            }
            self.save_gcur(gc);
            (self.scroll, scroll_b) = (sc, sb);
        }
        if scroll_b > 0 {
            let (_, Some(tail_w), has_tab) =
                self.measure_from(scroll_b, self.scroll, cur, cur_b, width, ew, &mut scratch)
            else {
                return;
            };
            let (mut gc, mut suf) = if has_tab {
                let mut gc = self.gcur_at_boundary(len_b);
                let (mut end_b, mut suf) = (len_b, [ew; 4]);
                while end_b > scroll_b {
                    let Some(prev_b) = gc.prev_boundary(&self.text, 0).ok().flatten() else { break };
                    let g = self.segment(prev_b, end_b);
                    suf = dp_step(suf, g, width, prev_b == cur_b && cur_b < len_b, &mut scratch);
                    end_b = prev_b;
                }
                debug_assert_eq!(suf[0], tail_w + ew);
                (gc, suf)
            } else {
                (self.gcur_at_boundary(scroll_b), [tail_w + ew; 4])
            };
            while let Some(prev_b) = gc.prev_boundary(&self.text, 0).ok().flatten() {
                let g = self.segment(prev_b, scroll_b);
                let next = dp_step(suf, g, width, false, &mut scratch);
                if next[0] > width {
                    break;
                }
                scroll_b = prev_b;
                self.scroll -= count_chars(g);
                suf = next;
            }
            self.save_gcur(gc);
        }
    }

    /// Emits visible `(text, style_idx)` pieces (`0=plain, 1=sel, 2=caret, 3=hint`) in `width` cells in O(width).
    pub fn visit_visible(&mut self, width: usize, mut emit: impl FnMut(&str, usize)) {
        self.sync_scroll(width);
        if width == 0 {
            return;
        }
        let (sel, cur) = (self.selection(), self.cur);
        let st_of = |st: usize, en: usize| {
            if cur >= st && cur < en {
                2
            } else if sel.is_some_and(|(a, b)| st >= a && st < b) {
                1
            } else {
                0
            }
        };
        let (mut cx, mut ci, mut scratch) = (0, self.scroll, String::new());
        let at_tail = if self.cache().plain {
            let len = self.text.len();
            let s = self.scroll.min(len);
            let e = (s + width).min(len);
            (s..e).for_each(|i| emit(self.segment(i, i + 1), st_of(i, i + 1)));
            (cx, ci) = (e - s, e);
            e >= len
        } else {
            let scroll_b = self.byte_at(self.scroll);
            let mut drawn_b = scroll_b;
            for g in clusters(self.suffix(scroll_b)) {
                let n = g.chars().count();
                let (shown, cw) = cluster_cell(g, cx, width, cur >= ci && cur < ci + n, &mut scratch);
                if cx + cw > width {
                    break;
                }
                if cw > 0 {
                    emit(shown, st_of(ci, ci + n));
                }
                (cx, ci, drawn_b) = (cx + cw, ci + n, drawn_b + g.len());
            }
            drawn_b >= self.text.len()
        };
        if at_tail && cur >= ci && cx < width {
            if sel.is_none()
                && let Some(first) = clusters(&self.hint).next()
            {
                let (s, _) = cluster_cell(first, 0, width - cx, true, &mut scratch);
                emit(s, 2);
                if first.len() < self.hint.len() {
                    emit(&crate::text::clean(crate::text::str_from(&self.hint, first.len())), 3);
                }
            } else {
                emit(" ", 2);
            }
        }
    }

    /// Maps screen column `col_x` relative to `[x, max_x)` to a grapheme-aligned char index (nudging at field and
    /// physical terminal boundaries on drag) in O(width) with exact draw/caret cell-width parity.
    #[cfg(any(feature = "extras", test))]
    pub fn hit(&self, width: usize, col_x: u16, x: u16, max_x: u16, term_w: u16, drag: bool) -> usize {
        let scroll = self.snap(self.scroll);
        if drag && (col_x < x || (x == 0 && col_x == 0 && scroll > 0)) {
            return self.step(scroll, false);
        }
        if width == 0 {
            return scroll;
        }
        let cur = self.snap(self.cur);
        let rel = usize::from(col_x.saturating_sub(x));
        let (hit_at, drawn, more_right) = if self.cache().plain {
            let len = self.text.len();
            let s = scroll.min(len);
            let d = (s + width).min(len);
            (s.saturating_add(rel).min(d), d, d < len || (d - s) >= width)
        } else {
            let (scroll, scroll_b) = self.char_to_byte(scroll);
            let (mut cx, mut ci, mut hit_at, mut more_right, mut scratch) = (0, scroll, None, false, String::new());
            for g in clusters(self.suffix(scroll_b)) {
                let n = g.chars().count();
                let (_, cw) = cluster_cell(g, cx, width, cur >= ci && cur < ci + n, &mut scratch);
                if cx + cw > width {
                    more_right = true;
                    break;
                }
                if hit_at.is_none() && rel < cx + cw {
                    hit_at = Some(ci);
                }
                (cx, ci) = (cx + cw, ci + n);
            }
            if cx >= width {
                more_right = true;
            }
            (hit_at.unwrap_or(ci), ci, more_right)
        };
        let phys_right = drag && max_x >= term_w && term_w > 0 && col_x >= term_w - 1 && more_right;
        if (drag && col_x >= max_x) || phys_right {
            if drawn <= cur { self.step(cur, true) } else { drawn }
        } else {
            hit_at
        }
    }

    /// The corrected base, partial name, and matching folders. Prefer exact case
    /// across the whole listing before trying case-insensitive matches. The iterator
    /// borrows the cached names, so a hint needs no list of its own.
    fn matches(&mut self, root: &Path) -> (String, &str, impl Iterator<Item = &String>) {
        let cut = self.text.rfind('/').map_or(0, |i| i + 1);
        let (base, partial) = self.text.split_at(cut);
        let dir = if base.is_empty() { root.to_path_buf() } else { expand(base, root) };
        if self.dirs.as_ref().is_none_or(|d| d.0 != dir) {
            let (tx, rx) = crate::slow::once();
            let path = dir.clone();
            crate::slow::spawn(&dir, move || tx.send(folders(&path)));
            self.dirs = Some((dir, rx.recv_timeout(crate::slow::WAIT).ok(), rx));
        }
        let (resolved, all) = match self.dirs.as_ref().and_then(|d| d.1.as_ref()) {
            Some((resolved, names)) => (resolved.as_deref(), names.as_slice()),
            None => (None, &[][..]),
        };
        let initial = partial.as_bytes().first();
        let first = all
            .iter()
            .position(|name| initial.is_none() || (initial == name.as_bytes().first() && name.starts_with(partial)));
        let found = all[first.unwrap_or(0)..].iter().filter(move |name| {
            if first.is_some() { name.starts_with(partial) } else { strip_prefix_ci(name, partial).is_some() }
        });
        let home = (resolved.is_some() && base.trim_start().trim_start_matches('"').starts_with('~'))
            .then(|| std::env::var_os("HOME").map(PathBuf::from))
            .flatten();
        (effective_base(base, root, resolved, home.as_deref()), partial, found)
    }

    /// Takes the folder read when it ends, and shows the hint. Returns true when it ended.
    pub fn poll(&mut self, root: &Path) -> bool {
        let Some((_, names, rx)) = self.dirs.as_mut().filter(|d| d.1.is_none()) else { return false };
        // A read whose thread did not start gives no names, so the bar does not wait for it.
        let got = match rx.try_recv() {
            Ok(got) => got,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => (None, Vec::new()),
        };
        *names = Some(got);
        self.changed(root, true);
        true
    }

    #[cfg(test)]
    pub fn busy(&self) -> bool {
        self.dirs.as_ref().is_some_and(|d| d.1.is_none())
    }

    /// A folder read that has not ended. The test holds the sender.
    #[cfg(all(test, feature = "git"))]
    pub fn start_held(&mut self, dir: PathBuf) -> crate::slow::OneTx<(Option<PathBuf>, Vec<String>)> {
        let (tx, rx) = crate::slow::once();
        self.dirs = Some((dir, None, rx));
        tx
    }

    /// Tab: completes the longest case-insensitive common start of the matching folders. When that adds nothing,
    /// each Tab shows the next match.
    pub fn tab(&mut self, root: &Path) {
        self.clear_selection();
        if let Some((base, names, i)) = &mut self.cycle {
            *i = (*i + 1) % names.len();
            let text = format!("{base}{}", names[*i]);
            return self.set(text);
        }
        // Tab reads the folder again, so a folder made after the last read is a match.
        self.dirs = self.dirs.take().filter(|d| d.1.is_none());
        let (effective_base, partial, matched) = self.matches(root);
        let names: Vec<_> = matched.cloned().collect();
        if names.is_empty() {
            return;
        }
        if names.len() == 1 {
            self.set(format!("{effective_base}{}/", names[0]));
        } else {
            let shared = common(&names);
            if strip_prefix_ci(shared, partial).is_some_and(|rest| !rest.is_empty()) {
                self.set(format!("{effective_base}{shared}"));
            } else {
                self.set(format!("{effective_base}{}", names[0]));
                self.cycle = Some((effective_base, names, 0));
            }
        }
    }

    /// Finds the new hint after a key. Any key but Tab ends the cycle.
    pub fn changed(&mut self, root: &Path, tab: bool) {
        if !tab {
            self.cycle = None;
        }
        self.clear_hint();
        if self.at_end()
            && self.selection().is_none()
            && !self.text.is_empty()
            && let Some((hint, target)) = self.suggestion(root)
        {
            self.hint = hint;
            self.hint_target = Some(target);
        }
    }

    fn suggestion(&mut self, root: &Path) -> Option<(String, String)> {
        let (base, partial, mut names) = self.matches(root);
        if partial.is_empty() {
            return None;
        }
        let first = names.next()?;
        let rest = strip_prefix_ci(first, partial)?;
        (!rest.is_empty()).then(|| (rest.to_string(), format!("{base}{first}/")))
    }
}
