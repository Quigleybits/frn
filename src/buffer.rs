//! The text of the open file: lines, the cursor, the selection, and undo and redo.
use crate::text::{WordClass, Wraps, clusters, word_class, word_code};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

/// Cap retained undo history so repeated large edits cannot grow memory without bound.
const MAX_UNDO_BYTES: usize = 32 * 1024 * 1024;
/// Maximum number of Find matches recorded before stopping and reporting "more than N matches".
pub const MAX_MATCHES: usize = 1_000_000;

#[cfg(test)]
thread_local! {
    static TEST_MATCH_CAP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub fn with_match_cap<T>(cap: usize, f: impl FnOnce() -> T) -> T {
    let prev = TEST_MATCH_CAP.with(|c| c.replace(Some(cap)));
    let out = f();
    TEST_MATCH_CAP.with(|c| c.set(prev));
    out
}

fn match_cap() -> usize {
    #[cfg(test)]
    if let Some(cap) = TEST_MATCH_CAP.with(|c| c.get()) {
        return cap;
    }
    MAX_MATCHES
}
static NEXT_BUF_ID: AtomicU64 = AtomicU64::new(1);

pub fn fresh_id() -> u64 {
    NEXT_BUF_ID.fetch_add(1, Ordering::Relaxed)
}

fn change_bytes(c: &Change) -> usize {
    c.removed.len().saturating_add(c.inserted.len()).saturating_add(c.ends.len()).saturating_add(size_of::<Change>())
}

/// A place in the text. `col` counts characters, not bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

impl Pos {
    pub fn new(line: usize, col: usize) -> Self {
        Self { line, col }
    }
}

/// Find match starts stored as 32-bit coordinates in the common case, widening transparently if coordinates exceed
/// `u32::MAX` after large in-memory edits.
#[derive(Clone, Debug, PartialEq, Eq)]
enum MatchList {
    Compact(Vec<(u32, u32)>),
    Wide(Vec<Pos>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Matches {
    list: MatchList,
    /// True when the search hit the match cap and stopped recording further hits.
    pub capped: bool,
}

impl Default for Matches {
    fn default() -> Self {
        Self { list: MatchList::Compact(Vec::new()), capped: false }
    }
}

impl Matches {
    #[cfg(test)]
    pub fn is_compact(&self) -> bool {
        matches!(self.list, MatchList::Compact(_))
    }

    pub fn len(&self) -> usize {
        match &self.list {
            MatchList::Compact(v) => v.len(),
            MatchList::Wide(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, i: usize) -> Option<Pos> {
        match &self.list {
            MatchList::Compact(v) => v.get(i).map(|&(l, c)| Pos::new(l as usize, c as usize)),
            MatchList::Wide(v) => v.get(i).copied(),
        }
    }

    #[cfg(test)]
    pub fn last(&self) -> Option<Pos> {
        self.len().checked_sub(1).and_then(|i| self.get(i))
    }

    #[inline]
    pub fn push(&mut self, p: Pos) {
        if let MatchList::Compact(v) = &mut self.list
            && let (Ok(l), Ok(c)) = (u32::try_from(p.line), u32::try_from(p.col))
        {
            v.push((l, c));
        } else {
            self.push_wide(p);
        }
    }

    #[cold]
    fn push_wide(&mut self, p: Pos) {
        match &mut self.list {
            MatchList::Compact(v) => {
                let mut wide = Vec::with_capacity(v.len().saturating_add(1));
                wide.extend(v.iter().map(|&(l, c)| Pos::new(l as usize, c as usize)));
                wide.push(p);
                self.list = MatchList::Wide(wide);
            }
            MatchList::Wide(v) => v.push(p),
        }
    }

    pub fn partition_point_from(&self, from: Pos) -> usize {
        match &self.list {
            MatchList::Compact(v) => match (u32::try_from(from.line), u32::try_from(from.col)) {
                (Ok(l), Ok(c)) => v.partition_point(|&m| m < (l, c)),
                (Err(_), _) => v.len(),
                (Ok(l), Err(_)) => v.partition_point(|&(ml, _)| ml <= l),
            },
            MatchList::Wide(v) => v.partition_point(|&m| m < from),
        }
    }
}

#[cfg(test)]
impl<const N: usize> PartialEq<[Pos; N]> for Matches {
    fn eq(&self, other: &[Pos; N]) -> bool {
        self.len() == N && (0..N).all(|i| self.get(i) == Some(other[i]))
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Type,
    Delete,
    Other,
}

/// One edit: `inserted` replaced `removed` at `start`, ending at `after` (`end_of(start, &inserted)`). `ends` has the
/// ending of each removed line.
struct Change {
    start: Pos,
    after: Pos,
    removed: String,
    ends: Vec<bool>,
    inserted: String,
    before: Pos,
    kind: Kind,
}

pub struct Buffer {
    pub lines: Vec<String>,
    /// Cached ASCII-ness parallel to `lines`: `true` guarantees `lines[i].is_ascii()`; `false` may be stale after
    /// deleting non-ASCII characters (perf-only, never incorrect).
    ascii: Vec<bool>,
    /// The ending after each line: true for CRLF, false for LF. The last line has its ending only with `final_newline`,
    /// and else keeps the ending of the line before it for Enter.
    pub crlf: Vec<bool>,
    pub final_newline: bool,
    /// The file indents with tabs, so Tab inserts a tab.
    pub tabs: bool,
    pub cur: Pos,
    pub anchor: Option<Pos>,
    /// The display column that Up and Down keep.
    goal: Option<usize>,
    undo: VecDeque<Change>,
    undo_bytes: usize,
    redo: Vec<Change>,
    /// The undo depth at the last save. `usize::MAX` when the saved state is gone.
    pub saved: usize,
    /// Unique buffer identity, so an auto-reload replacing `doc.buf` never collides with an earlier `edit_gen`.
    pub buf_id: u64,
    /// Monotonic edit counter; incremented on every mutation so `saved()` skips rebuilding the full text when unedited.
    pub edit_gen: u64,
    /// The first line that an edit changed since the syntax colors last read it.
    pub touched: usize,
    /// The display rows of the lines, kept until a line changes.
    pub wraps: Wraps,
}

/// The lines of `text`, without line endings. A final newline adds no line. A `\r` is part of a line ending only with
/// the `\n` after it, so a final `\r` with no `\n` stays in its line and shows.
pub fn split(text: &str) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut out = Vec::new();
    for l in text.split_inclusive('\n') {
        let s = l.strip_suffix('\n').map_or(l, |l| l.strip_suffix('\r').unwrap_or(l));
        out.push(s.to_string());
    }
    out
}

fn byte_at(line: &str, col: usize, ascii: bool) -> usize {
    if ascii { col.min(line.len()) } else { crate::text::byte_offset(line, col) }
}

fn len_of(line: &str, ascii: bool) -> usize {
    if ascii { line.len() } else { line.chars().count() }
}

fn len(line: &str) -> usize {
    len_of(line, line.is_ascii())
}

/// The place after `text` when it is inserted at `start`.
fn end_of(start: Pos, text: &str) -> Pos {
    match text.rsplit_once('\n') {
        None => Pos::new(start.line, start.col + len(text)),
        Some((head, last)) => Pos::new(start.line + crate::simd::newlines(head.as_bytes()) + 1, len(last)),
    }
}

/// Each character of a cluster takes its first character's class. ASCII lines
/// already have a byte per character and a cluster per byte.
fn word_codes(line: &str, ascii: bool) -> Cow<'_, [u8]> {
    if ascii || line.is_ascii() {
        return Cow::Borrowed(line.as_bytes());
    }
    let mut out = Vec::with_capacity(line.len());
    for g in clusters(line) {
        if let [byte] = g.as_bytes() {
            out.push(*byte);
            continue;
        }
        let mut chars = g.chars();
        let code = word_code(chars.next().expect("nonempty cluster"));
        out.push(code);
        for _ in chars {
            out.push(code);
        }
    }
    Cow::Owned(out)
}

/// Without a starting class, skip whitespace and then consume one run.
fn word_edge(bytes: &[u8], col: usize, forward: bool, mut class: Option<WordClass>) -> usize {
    let same = |&&b: &&u8| {
        let next = word_class(b);
        if class.is_none() && next != WordClass::Space {
            class = Some(next);
        }
        class.is_none_or(|c| c == next)
    };
    if forward {
        col + crate::text::slice_from(bytes, col).iter().take_while(same).count()
    } else {
        col - crate::text::slice_to(bytes, col).iter().rev().take_while(same).count()
    }
}

/// A place typed as `line` or `line:column`, both from 1, as a place from 0.
pub fn place(text: &str) -> Option<Pos> {
    let (line, col) = text.split_once(':').unwrap_or((text, "1"));
    let num = |s: &str| s.parse::<usize>().ok().filter(|&n| n > 0);
    Some(Pos::new(num(line)? - 1, num(col)? - 1))
}

struct Parsed {
    lines: Vec<String>,
    crlf: Vec<bool>,
    ascii: Vec<bool>,
    tabs: bool,
}

/// A final lone CR is data unless a newline follows. Undo supplies the original endings,
/// so in that case every CR in the removed text is data.
fn parse(text: &str, last_ends: bool, restore: Option<&[bool]>) -> Parsed {
    let n = crate::simd::newlines(text.as_bytes()) + 1;
    let (mut lines, mut crlf, mut ascii) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n));
    let mut votes = 0isize;
    let mut rest = text;
    for i in 0..n {
        let p = if let Some(end) = crate::simd::find_byte(rest.as_bytes(), b'\n') {
            let (line, tail) = rest.split_at(end);
            rest = &tail[1..];
            line
        } else {
            rest
        };
        let cut = p.strip_suffix('\r').filter(|_| restore.is_none() && (i + 1 < n || last_ends));
        let s = cut.unwrap_or(p);
        // Vote while each first byte is hot, before allocating the next line.
        match s.as_bytes().first() {
            Some(b'\t') => votes += 1,
            Some(b' ') => votes -= 1,
            _ => {}
        }
        lines.push(s.to_string());
        crlf.push(cut.is_some());
        ascii.push(s.is_ascii());
    }
    if let Some(ends) = restore {
        crlf[..n - 1].copy_from_slice(ends);
    } else if !last_ends && n > 1 {
        crlf[n - 1] = crlf[n - 2];
    }
    Parsed { lines, crlf, ascii, tabs: votes > 0 }
}

/// The lines that `Buffer::new(text)` makes, counted with no allocation.
pub fn lines_of(text: &str) -> usize {
    crate::simd::newlines(text.strip_suffix('\n').unwrap_or(text).as_bytes()) + 1
}

/// The line breaks of `text` after the paste makes each `\r\n` and each lone `\r` a `\n`.
pub fn breaks(text: &str) -> usize {
    let b = text.as_bytes();
    if crate::simd::find_byte(b, b'\r').is_none() {
        return crate::simd::newlines(b);
    }
    (0..b.len()).filter(|&i| b[i] == b'\n' || (b[i] == b'\r' && b.get(i + 1) != Some(&b'\n'))).count()
}

impl Buffer {
    pub fn new(text: &str) -> Self {
        let final_newline = text.ends_with('\n');
        let Parsed { lines, crlf, ascii, tabs } = parse(text.strip_suffix('\n').unwrap_or(text), final_newline, None);
        Self {
            ascii,
            crlf,
            final_newline,
            tabs,
            lines,
            cur: Pos::default(),
            anchor: None,
            goal: None,
            undo: VecDeque::new(),
            undo_bytes: 0,
            redo: Vec::new(),
            saved: 0,
            buf_id: NEXT_BUF_ID.fetch_add(1, Ordering::Relaxed),
            edit_gen: 0,
            touched: 0,
            wraps: Wraps::default(),
        }
    }

    fn terminated(&self, i: usize) -> bool {
        i + 1 < self.lines.len() || self.final_newline
    }

    /// The file text, with the line endings and the final newline of the file.
    pub fn text(&self) -> String {
        let mut text = String::with_capacity(self.size());
        for (i, line) in self.lines.iter().enumerate() {
            text.push_str(line);
            if self.terminated(i) {
                text.push_str(if self.crlf[i] { "\r\n" } else { "\n" });
            }
        }
        text
    }

    /// Compare a completed save with the live buffer without copying the edited file.
    pub fn matches_text(&self, text: &str) -> bool {
        let bytes = text.as_bytes();
        let mut start = 0;
        for (i, line) in self.lines.iter().enumerate() {
            let end = start + line.len();
            if !line.is_empty() && bytes.get(start..end) != Some(line.as_bytes()) {
                return false;
            }
            if !self.terminated(i) {
                return end == bytes.len();
            }
            let crlf = self.crlf[i];
            let lf = end + usize::from(crlf);
            if (crlf && bytes.get(end) != Some(&b'\r')) || bytes.get(lf) != Some(&b'\n') {
                return false;
            }
            start = lf + 1;
        }
        start == bytes.len()
    }

    /// The records of `text()`: an empty last row with no final newline adds none.
    #[cfg(any(feature = "git", test))]
    pub fn records(&self) -> usize {
        self.lines.len() - usize::from(!self.final_newline && self.lines.last().is_some_and(String::is_empty))
    }

    /// The bytes of `text()`, including the original line endings, counted without a copy.
    pub fn size(&self) -> usize {
        let ends = self.crlf.iter().take(self.lines.len() - usize::from(!self.final_newline));
        self.lines.iter().map(String::len).sum::<usize>() + ends.map(|&crlf| 1 + usize::from(crlf)).sum::<usize>()
    }

    pub fn dirty(&self) -> bool {
        self.undo.len() != self.saved
    }

    pub fn mark_saved(&mut self) {
        self.saved = self.undo.len();
    }

    /// Line `i` and whether it is all ASCII. The callers share these two checked indexes.
    #[inline(never)]
    fn line_ascii(&self, i: usize) -> (&str, bool) {
        (&self.lines[i], self.ascii[i])
    }

    fn line_len(&self, line: usize) -> usize {
        let (text, ascii) = self.line_ascii(line);
        len_of(text, ascii)
    }

    pub fn end(&self) -> Pos {
        let last = self.lines.len() - 1;
        Pos::new(last, self.line_len(last))
    }

    /// Keeps `p` inside the text.
    pub fn clamp(&self, p: Pos) -> Pos {
        let line = p.line.min(self.lines.len() - 1);
        Pos::new(line, p.col.min(self.line_len(line)))
    }

    /// Keeps `p` inside the text, at the start of the grapheme cluster that holds it.
    pub fn snap(&self, p: Pos) -> Pos {
        let line = p.line.min(self.lines.len() - 1);
        let (text, ascii) = self.line_ascii(line);
        if ascii {
            return Pos::new(line, p.col.min(text.len()));
        }
        // The walk stops at the column and counts no more of the line.
        let mut at = 0;
        for n in clusters(text).map(|g| g.chars().count()) {
            if at + n > p.col {
                break;
            }
            at += n;
        }
        Pos::new(line, at)
    }

    /// The selection from its first to its last place, if any text is selected.
    pub fn selection(&self) -> Option<(Pos, Pos)> {
        let a = self.anchor.filter(|&a| a != self.cur)?;
        Some((a.min(self.cur), a.max(self.cur)))
    }

    /// The text from `a` to `b`, with plain newlines.
    pub fn slice(&self, a: Pos, b: Pos) -> String {
        let (la, aa) = self.line_ascii(a.line);
        if a.line == b.line {
            return crate::text::str_span(la, byte_at(la, a.col, aa), byte_at(la, b.col, aa)).to_string();
        }
        let head = crate::text::str_from(la, byte_at(la, a.col, aa));
        let (lb, ab) = self.line_ascii(b.line);
        let tail = crate::text::str_to(lb, byte_at(lb, b.col, ab));
        let middle = &self.lines[a.line + 1..b.line];
        let cap = head.len() + tail.len() + middle.iter().map(String::len).sum::<usize>() + (b.line - a.line);
        let mut out = String::with_capacity(cap);
        out.push_str(head);
        for line in middle {
            out.push('\n');
            out.push_str(line);
        }
        out.push('\n');
        out.push_str(tail);
        out
    }

    /// Replaces the text from `a` to `b` with `text`, and returns the removed text with plain newlines and the ending
    /// of each removed line. With `ends`, each newline of `text` takes its ending from `ends` and a `\r` stays in its
    /// line, so undo puts back each line as it was. Else a `\r\n` in `text` is a CRLF ending.
    /// The last new line keeps the ending of line `b`.
    fn splice(&mut self, a: Pos, b: Pos, text: &str, ends: Option<&[bool]>) -> (String, Vec<bool>) {
        self.edit_gen = self.edit_gen.wrapping_add(1);
        self.touched = self.touched.min(a.line);
        // A change inside one line edits it in place and keeps the rows of the other lines.
        if a.line == b.line && crate::simd::find_byte(text.as_bytes(), b'\n').is_none() {
            let ascii = &mut self.ascii[a.line];
            let line = &mut self.lines[a.line];
            let range = byte_at(line, a.col, *ascii)..byte_at(line, b.col, *ascii);
            let whole = range.start == 0 && range.end == line.len();
            let appending = range.start == line.len();
            let removed = crate::text::str_span(line, range.start, range.end).to_string();
            crate::text::replace(line, range, text);
            *ascii = (whole || *ascii) && text.is_ascii();
            if appending && *ascii && !text.as_bytes().contains(&b'\t') {
                self.wraps.append_ascii(a.line, line);
            } else {
                self.wraps.forget(a.line);
            }
            return (removed, Vec::new());
        }
        let removed = (self.slice(a, b), self.crlf[a.line..b.line].to_vec());
        self.wraps = Wraps::default();
        let ((la, aa), (lb, ab)) = (self.line_ascii(a.line), self.line_ascii(b.line));
        // Only `text` is parsed, so a `\r` at the end of the old text stays in its line.
        let Parsed { mut lines, mut crlf, mut ascii, .. } = parse(text, false, ends);
        let n = lines.len();
        let prefix = crate::text::str_to(la, byte_at(la, a.col, aa));
        let suffix = crate::text::str_from(lb, byte_at(lb, b.col, ab));
        lines[0].insert_str(0, prefix);
        lines[n - 1].push_str(suffix);
        if !prefix.is_empty() {
            ascii[0] &= aa;
        }
        if !suffix.is_empty() {
            ascii[n - 1] &= ab;
        }
        crlf[n - 1] = self.crlf[b.line];
        self.lines.splice(a.line..=b.line, lines);
        splice_bools(&mut self.crlf, a.line, b.line + 1, &crlf);
        splice_bools(&mut self.ascii, a.line, b.line + 1, &ascii);
        removed
    }

    /// The one way to change the text: records the change for undo and moves the cursor after `text`.
    pub fn replace(&mut self, a: Pos, b: Pos, text: &str, kind: Kind) {
        let (removed, ends) = self.splice(a, b, text, None);
        let after = end_of(a, text);
        self.redo.clear();
        if self.saved > self.undo.len() {
            self.saved = usize::MAX;
        }
        let saved_here = self.saved == self.undo.len();
        let merged = match self.undo.back_mut() {
            Some(last) if last.kind == kind && kind != Kind::Other && !saved_here => {
                if kind == Kind::Type && removed.is_empty() && last.after == a {
                    last.inserted.push_str(text);
                    last.after = after;
                    self.undo_bytes = self.undo_bytes.saturating_add(text.len());
                    true
                } else if kind == Kind::Delete && b == last.start {
                    last.start = a;
                    last.after = end_of(a, &last.inserted);
                    self.undo_bytes = self.undo_bytes.saturating_add(removed.len().saturating_add(ends.len()));
                    last.removed.insert_str(0, &removed);
                    splice_bools(&mut last.ends, 0, 0, &ends);
                    true
                } else if kind == Kind::Delete && a == last.start {
                    self.undo_bytes = self.undo_bytes.saturating_add(removed.len().saturating_add(ends.len()));
                    last.removed.push_str(&removed);
                    last.ends.extend(&ends);
                    true
                } else {
                    false
                }
            }
            _ => false,
        };
        if !merged {
            let change = Change { start: a, after, removed, ends, inserted: text.to_string(), before: self.cur, kind };
            self.undo_bytes = self.undo_bytes.saturating_add(change_bytes(&change));
            self.undo.push_back(change);
        }
        self.trim_undo();
        self.cur = after;
        self.anchor = None;
        self.goal = None;
    }

    fn trim_undo(&mut self) {
        // Strictly enforce MAX_UNDO_BYTES even if a single oversized change exceeds the budget.
        while self.undo_bytes > MAX_UNDO_BYTES {
            let Some(old) = self.undo.pop_front() else { break };
            self.undo_bytes = self.undo_bytes.saturating_sub(change_bytes(&old));
            if self.saved == 0 {
                self.saved = usize::MAX;
            } else if self.saved != usize::MAX {
                self.saved -= 1;
            }
        }
    }

    /// Types `text` over the selection, or at the cursor. Each newline takes the ending of the line where it goes.
    pub fn insert(&mut self, text: &str, kind: Kind) {
        let (a, b) = self.selection().unwrap_or((self.cur, self.cur));
        let kind = if a == b { kind } else { Kind::Other };
        let owned;
        let text = if self.crlf[a.line] && crate::simd::find_byte(text.as_bytes(), b'\n').is_some() {
            owned = crate::text::replace_str(text, "\n", "\r\n");
            owned.as_str()
        } else {
            text
        };
        self.replace(a, b, text, kind);
    }

    /// Backspace (`forward` false) or Delete: removes the selection, or one character.
    pub fn delete(&mut self, forward: bool) {
        let sel = self.selection();
        let (a, b) = match sel {
            Some(sel) => sel,
            None if forward => (self.cur, self.right(self.cur)),
            None => (self.left(self.cur), self.cur),
        };
        if a != b {
            self.replace(a, b, "", if sel.is_some() { Kind::Other } else { Kind::Delete });
        }
    }

    /// Ctrl/Alt-Backspace (`forward` false) or Ctrl/Alt-Delete: removes the selection, or one word.
    pub fn delete_word(&mut self, forward: bool) {
        let (a, b) = match self.selection() {
            Some(sel) => sel,
            None if forward => (self.cur, self.word(self.cur, true)),
            None => (self.word(self.cur, false), self.cur),
        };
        if a != b {
            self.replace(a, b, "", Kind::Other);
        }
    }

    pub fn undo(&mut self) {
        let Some(c) = self.undo.pop_back() else { return };
        self.undo_bytes = self.undo_bytes.saturating_sub(change_bytes(&c));
        self.splice(c.start, c.after, &c.removed, Some(&c.ends));
        self.cur = self.clamp(c.before);
        self.redo.push(c);
        self.anchor = None;
    }

    pub fn redo(&mut self) {
        let Some(c) = self.redo.pop() else { return };
        self.splice(c.start, end_of(c.start, &c.removed), &c.inserted, None);
        self.cur = c.after;
        self.undo_bytes = self.undo_bytes.saturating_add(change_bytes(&c));
        self.undo.push_back(c);
        self.trim_undo();
        self.anchor = None;
    }

    pub fn left(&self, p: Pos) -> Pos {
        match (p.col, p.line) {
            (0, 0) => p,
            (0, line) => Pos::new(line - 1, self.line_len(line - 1)),
            // Left and Right step over a whole grapheme cluster, as it shows on screen.
            (col, line) => {
                let (l, ascii) = self.line_ascii(line);
                if ascii {
                    return Pos::new(line, col - 1);
                }
                Pos::new(
                    line,
                    col - clusters(crate::text::str_to(l, byte_at(l, col, false)))
                        .next_back()
                        .map_or(1, |g| g.chars().count()),
                )
            }
        }
    }

    pub fn right(&self, p: Pos) -> Pos {
        let (l, ascii) = self.line_ascii(p.line);
        if p.col < len_of(l, ascii) {
            if ascii {
                return Pos::new(p.line, p.col + 1);
            }
            Pos::new(
                p.line,
                p.col
                    + clusters(crate::text::str_from(l, byte_at(l, p.col, false)))
                        .next()
                        .map_or(1, |g| g.chars().count()),
            )
        } else if p.line + 1 < self.lines.len() {
            Pos::new(p.line + 1, 0)
        } else {
            p
        }
    }

    /// The start of the word before `p` (Alt-Left), or the end of the word after `p` (Alt-Right).
    pub fn word(&self, p: Pos, forward: bool) -> Pos {
        let (line, ascii) = self.line_ascii(p.line);
        if !forward && p.col == 0 {
            return self.left(p);
        }
        let codes = word_codes(line, ascii);
        if forward && p.col == codes.len() {
            return self.right(p);
        }
        Pos::new(p.line, word_edge(&codes, p.col, forward, None))
    }

    /// The word around `p`, for a double click.
    #[cfg(any(feature = "extras", test))]
    pub fn word_at(&self, p: Pos) -> (Pos, Pos) {
        let (line, ascii) = self.line_ascii(p.line);
        let codes = word_codes(line, ascii);
        let Some(&b) = codes.get(p.col) else { return (p, p) };
        let class = Some(word_class(b));
        let edge = |forward| Pos::new(p.line, word_edge(&codes, p.col, forward, class));
        (edge(false), edge(true))
    }

    /// Moves the cursor. With `select`, the selection grows from its anchor. Moves other than Up and Down forget the
    /// goal column.
    pub fn move_to(&mut self, p: Pos, select: bool) {
        if select {
            self.anchor.get_or_insert(self.cur);
        } else {
            self.anchor = None;
        }
        self.cur = self.clamp(p);
    }

    pub fn horizontal(&mut self, p: Pos, select: bool) {
        self.move_to(p, select);
        self.goal = None;
    }

    /// Home goes to the first character that is not a space, then to the start of the line.
    pub fn home(&self) -> Pos {
        let indent = self.lines[self.cur.line].chars().take_while(|c| c.is_whitespace()).count();
        Pos::new(self.cur.line, if self.cur.col == indent { 0 } else { indent })
    }

    pub fn line_end(&self) -> Pos {
        Pos::new(self.cur.line, self.line_len(self.cur.line))
    }

    /// Up and Down by display rows of wrapped text, `width` columns wide.
    pub fn vertical(&mut self, rows: isize, width: usize, select: bool) {
        let r = self.wraps.get(&self.lines, self.cur.line, width);
        let row = r.starts.partition_point(|&s| s <= self.cur.col) - 1;
        let goal = *self.goal.get_or_insert(r.col(self.cur.col) - r.col(r.starts[row]));
        let (line, row) = self.wraps.step(&self.lines, (self.cur.line, row), rows, width);
        let r = self.wraps.get(&self.lines, line, width);
        let start = r.starts[row];
        let end = r.starts.get(row + 1).map_or(r.chars, |&s| r.cluster_start(s - 1).max(start));
        self.move_to(Pos::new(line, r.col_at(start, end, goal)), select);
        self.goal = Some(goal);
    }

    /// The starts of `query` in the text, without ASCII case. A match does not span lines, and ends the length of
    /// `query` after its start, so only the start is kept. Stops after `MAX_MATCHES`.
    pub fn find(&self, query: &str) -> Matches {
        self.find_capped(query, match_cap())
    }

    pub fn find_capped(&self, query: &str, cap: usize) -> Matches {
        let mut kmp_fail = None;
        let query = query.to_ascii_lowercase();
        let mut found = Matches::default();
        if query.is_empty() {
            return found;
        }
        let (qb, q_ascii) = (query.as_bytes(), query.is_ascii());
        'lines: for (i, line) in self.lines.iter().enumerate() {
            if line.len() < query.len() {
                continue;
            }
            if self.ascii[i] {
                if !q_ascii {
                    continue;
                }
                let (lb, qlen) = (line.as_bytes(), qb.len());
                let mut at = 0;
                while let Some(rel) = find_ci_bytes(crate::text::slice_from(lb, at), qb, &mut kmp_fail) {
                    let hit = at + rel;
                    if found.len() >= cap {
                        found.capped = true;
                        break 'lines;
                    }
                    found.push(Pos::new(i, hit));
                    at = hit + qlen;
                }
                continue;
            }
            let owned;
            let lower = if line.bytes().any(|b| b.is_ascii_uppercase()) {
                owned = line.to_ascii_lowercase();
                owned.as_str()
            } else {
                line.as_str()
            };
            // ASCII folding preserves byte offsets; the KMP prefix table is built at most once per call.
            find_in_line(line, lower, &query, &mut kmp_fail, |col| {
                if found.len() >= cap {
                    found.capped = true;
                    return false;
                }
                found.push(Pos::new(i, col));
                true
            });
            if found.capped {
                break 'lines;
            }
        }
        found
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(Pos::default());
        self.cur = self.end();
    }
}

/// Emits the scalar column of each leftmost non-overlapping match of `query` in `lower` (the ASCII-folded `line`, so
/// byte offsets agree) that starts and ends on grapheme boundaries. Accepted candidates come from one `match_indices`
/// pass and one grapheme walk. When a multi-scalar query has its first rejected raw match, the rest of the line is
/// scanned once with KMP, because `match_indices` can skip valid matches that overlap the rejected one. Single-scalar
/// queries cannot overlap, so they keep the plain pass. `table` caches the KMP prefix table of `query` across lines
/// and is only built when it is needed.
fn find_in_line(line: &str, lower: &str, query: &str, table: &mut Option<Fail>, mut emit: impl FnMut(usize) -> bool) {
    if query.is_empty() {
        return;
    }
    let mut walk = GraphemeWalk::new(line);
    let mut from = 0;
    while let Some(rel) = crate::simd::find(crate::text::str_from(lower, from), query) {
        let at = from + rel;
        from = at + query.len();
        if let Some(col) = walk.at(at)
            && walk.at(at + query.len()).is_some()
        {
            if !emit(col) {
                return;
            }
        } else if query.chars().nth(1).is_some() {
            // Earlier accepted matches end at or before `at`, so raw starts from `at + 1` need no skip until the next
            // accepted one. `walk` stays at or before every later end, so it serves as the end cursor. Only the start
            // cursor rescans the prefix.
            // At most eight later starts are checked directly, so a near-whole-line needle builds no table.
            let max_start = lower.len() - query.len();
            if at >= max_start {
                return;
            }
            let (mut start, mut pos) = (GraphemeWalk::new(line), 0);
            let mut check = |s: usize| -> bool {
                if s >= pos
                    && let Some(col) = start.at(s)
                    && walk.at(s + query.len()).is_some()
                {
                    if !emit(col) {
                        return false;
                    }
                    pos = s + query.len();
                }
                true
            };
            if max_start - at <= 8 {
                for s in at + 1..=max_start {
                    if crate::text::slice_from(lower.as_bytes(), s).starts_with(query.as_bytes()) && !check(s) {
                        return;
                    }
                }
            } else {
                let fail: &Fail = table.get_or_insert_with(|| kmp_table(query.as_bytes()));
                let raw = KmpMatches { hay: lower.as_bytes(), needle: query.as_bytes(), fail, at: at + 1, q: 0 };
                for s in raw {
                    if !check(s) {
                        return;
                    }
                }
            }
            return;
        }
    }
}

/// `fail[i]` is the length of the longest proper prefix of `needle[..=i]` that is also its suffix.
fn kmp_table(needle: &[u8]) -> Fail {
    let n = needle.len();
    let mut fail = if fits_u32(n) { Fail::Narrow(vec![0; n]) } else { Fail::Wide(vec![0; n]) };
    let mut k = 0;
    for (i, &b) in needle.iter().enumerate().skip(1) {
        while k > 0 && b != needle[k] {
            k = fail.get(k - 1);
        }
        if b == needle[k] {
            k += 1;
        }
        fail.set(i, k);
    }
    fail
}

/// A KMP prefix table, stored as `u32` whenever its largest possible entry (`needle.len() - 1`) fits.
pub(crate) enum Fail {
    Narrow(Vec<u32>),
    Wide(Vec<usize>),
}

/// First ASCII case-insensitive occurrence of lowercased `needle` in `hay`, with a linear-time KMP fallback.
// Let the caller reuse the first and last bytes and their case masks across matches.
#[inline(always)]
pub(crate) fn find_ci_bytes(hay: &[u8], needle: &[u8], kmp: &mut Option<Fail>) -> Option<usize> {
    let qlen = needle.len();
    if qlen == 0 {
        return Some(0);
    }
    if hay.len() < qlen {
        return None;
    }
    let q0 = needle[0];
    let mask0 = if q0.is_ascii_lowercase() { 0x20 } else { 0 };
    let limit = hay.len() - qlen;
    let last = needle[qlen - 1];
    let mask_last = if last.is_ascii_lowercase() { 0x20 } else { 0 };
    let (mut at, mut debt) = (0usize, 0usize);
    while at <= limit {
        if (hay[at] | mask0) != q0 {
            at += 1 + crate::simd::find_ascii_case(&hay[at + 1..=limit], q0)?;
        }
        if qlen == 1 {
            return Some(at);
        }
        if (hay[at + qlen - 1] | mask_last) == last {
            let mut k = 1;
            while k + 1 < qlen && hay[at + k].to_ascii_lowercase() == needle[k] {
                k += 1;
            }
            if k + 1 == qlen {
                return Some(at);
            }
            debt += k;
        }
        at += 1;
        if debt > at + 64 {
            let fail = kmp.get_or_insert_with(|| kmp_table(needle));
            return (KmpMatches { hay, needle, fail, at, q: 0 }).next();
        }
    }
    None
}

impl Fail {
    fn get(&self, i: usize) -> usize {
        match self {
            Self::Narrow(v) => v[i] as usize,
            Self::Wide(v) => v[i],
        }
    }

    fn set(&mut self, i: usize, k: usize) {
        match self {
            Self::Narrow(v) => {
                debug_assert!(u32::try_from(k).is_ok());
                v[i] = k as u32;
            }
            Self::Wide(v) => v[i] = k,
        }
    }
}

#[inline(never)]
fn splice_bools(dst: &mut Vec<bool>, start: usize, end: usize, src: &[bool]) {
    let old = end - start;
    let new = src.len();
    let len = dst.len();
    if new > old {
        let diff = new - old;
        dst.resize(len + diff, false);
        dst.copy_within(end..len, start + new);
    } else if old > new {
        dst.copy_within(end.., start + new);
        dst.truncate(len - (old - new));
    }
    dst[start..start + new].copy_from_slice(src);
}

/// Whether every prefix-table entry of a needle of `len` bytes fits in `u32`.
fn fits_u32(len: usize) -> bool {
    u32::try_from(len.saturating_sub(1)).is_ok()
}

/// Every start of a non-empty lowercased `needle` in `hay` at or after `at`, ASCII case-folded, in O(hay + needle).
struct KmpMatches<'a> {
    hay: &'a [u8],
    needle: &'a [u8],
    fail: &'a Fail,
    at: usize,
    q: usize,
}

impl Iterator for KmpMatches<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        while let Some(&b) = self.hay.get(self.at) {
            self.at += 1;
            let b = b.to_ascii_lowercase();
            while self.q > 0 && self.needle[self.q] != b {
                self.q = self.fail.get(self.q - 1);
            }
            if self.needle[self.q] == b {
                self.q += 1;
                if self.q == self.needle.len() {
                    self.q = self.fail.get(self.q - 1);
                    return Some(self.at - self.needle.len());
                }
            }
        }
        None
    }
}

/// A forward walk over the grapheme boundaries of a whole line, tracking its byte offset and scalar column.
struct GraphemeWalk<'a> {
    gs: unicode_segmentation::Graphemes<'a>,
    byte: usize,
    col: usize,
}

impl<'a> GraphemeWalk<'a> {
    fn new(line: &'a str) -> Self {
        Self { gs: clusters(line), byte: 0, col: 0 }
    }

    /// Moves to the first boundary at or after `target` without going back. Returns its column if that boundary is
    /// exactly `target`. The walk keeps any overshoot, so a later target inside the same cluster is also rejected.
    fn at(&mut self, target: usize) -> Option<usize> {
        while self.byte < target {
            let g = self.gs.next()?;
            self.byte += g.len();
            self.col += g.chars().count();
        }
        (self.byte == target).then_some(self.col)
    }
}

#[cfg(test)]
mod grapheme_find_tests {
    use super::{Fail, KmpMatches, find_in_line, fits_u32, kmp_table};
    use unicode_segmentation::UnicodeSegmentation;

    const CLUSTER: &str = "e\u{301}";

    fn run(line: &str, query: &str, table: &mut Option<Fail>) -> Vec<usize> {
        let mut out = Vec::new();
        find_in_line(line, &line.to_ascii_lowercase(), &query.to_ascii_lowercase(), table, |col| {
            out.push(col);
            true
        });
        out
    }

    /// Leftmost non-overlapping matches whose ends are both grapheme boundaries, by brute force.
    fn naive(line: &str, query: &str) -> Vec<usize> {
        let (lower, query) = (line.to_ascii_lowercase(), query.to_ascii_lowercase());
        let mut bounds: Vec<usize> = line.grapheme_indices(true).map(|(b, _)| b).collect();
        bounds.push(line.len());
        let (mut out, mut pos) = (Vec::new(), 0);
        for &b in &bounds {
            if b >= pos
                && lower.as_bytes()[b..].starts_with(query.as_bytes())
                && bounds.binary_search(&(b + query.len())).is_ok()
            {
                out.push(line[..b].chars().count());
                pos = b + query.len();
            }
        }
        out
    }

    #[test]
    fn kmp_reports_every_overlap() {
        let (hay, needle) = ("a".repeat(100), "a".repeat(40));
        let fail = kmp_table(needle.as_bytes());
        assert!(
            KmpMatches { hay: hay.as_bytes(), needle: needle.as_bytes(), fail: &fail, at: 0, q: 0 }.eq(0..=60_usize)
        );
        let fail = kmp_table(b"abab");
        assert!(KmpMatches { hay: b"abababab", needle: b"abab", fail: &fail, at: 0, q: 0 }.eq([0_usize, 2, 4]));
    }

    #[test]
    fn finds_match_after_long_rejected_run() {
        let query = format!("{}e", CLUSTER.repeat(12));
        let line = format!("{}{query}x", CLUSTER.repeat(200));
        let mut table = None;
        assert_eq!(run(&line, &query, &mut table), vec![400_usize]);
        assert!(table.is_some(), "the rejected run uses the KMP fallback");
        assert_eq!(run(&line, &query, &mut table), naive(&line, &query));
    }

    #[test]
    fn finds_two_separated_matches_with_rejections_between() {
        let query = format!("{}e", CLUSTER.repeat(12));
        let line = format!("{}e-{}e!", CLUSTER.repeat(20), CLUSTER.repeat(40));
        let mut table = None;
        assert_eq!(run(&line, &query, &mut table), vec![16_usize, 98]);
        assert_eq!(run(&line, &query, &mut table), naive(&line, &query));
    }

    #[test]
    fn dense_valid_long_matches_skip_the_fallback() {
        let query = format!("{}z", CLUSTER.repeat(12));
        let line = query.repeat(5);
        let mut table = None;
        assert_eq!(run(&line, &query, &mut table), vec![0_usize, 25, 50, 75, 100]);
        assert!(table.is_none());
    }

    #[test]
    fn near_whole_line_rejection_checks_overlaps_directly() {
        let query = format!("{}e", CLUSTER.repeat(2));
        let line = format!("{}e", CLUSTER.repeat(3));
        let mut table = None;
        assert_eq!(run(&line, &query, &mut table), vec![2_usize]);
        assert!(table.is_none(), "a short tail needs no KMP table");
        assert_eq!(run(&line, &query, &mut table), naive(&line, &query));
    }

    #[test]
    fn kmp_table_is_compact_when_entries_fit() {
        let fail = kmp_table(b"abab");
        assert!(matches!(fail, Fail::Narrow(_)));
        assert!((0..4).map(|i| fail.get(i)).eq([0, 0, 1, 2]));
        assert!(fits_u32(u32::MAX as usize));
        #[cfg(target_pointer_width = "64")]
        {
            assert!(fits_u32(u32::MAX as usize + 1));
            assert!(!fits_u32(u32::MAX as usize + 2));
        }
    }

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    #[test]
    fn matches_naive_grapheme_search_on_generated_corpus() {
        const PIECES: [&str; 8] = ["a", "A", "e", CLUSTER, "E\u{301}", "\u{301}", "\u{1F1EC}", "-"];
        let mut rng = Rng(0x2545_F491_4F6C_DD1D);
        for _ in 0..400 {
            let biased = rng.below(2) == 0;
            let mut lines = Vec::new();
            for _ in 0..3 {
                let mut line = String::new();
                for _ in 0..rng.below(90) {
                    line.push_str(if biased && rng.below(4) != 0 { CLUSTER } else { PIECES[rng.below(PIECES.len())] });
                }
                lines.push(line);
            }
            let chars: Vec<char> = lines[rng.below(3)].chars().collect();
            let query: String = if chars.is_empty() || rng.below(3) == 0 {
                format!("{}e", CLUSTER.repeat(1 + rng.below(14)))
            } else {
                let start = rng.below(chars.len());
                chars[start..].iter().take(1 + rng.below(40)).collect()
            };
            let mut table = None;
            for line in &lines {
                assert_eq!(run(line, &query, &mut table), naive(line, &query), "{line:?} / {query:?}");
            }
        }
    }
}

#[cfg(test)]
mod cache_tests {
    use super::{Buffer, Kind, Pos, end_of};

    fn assert_invariants(b: &Buffer) {
        assert_eq!(b.ascii.len(), b.lines.len(), "ascii cache length must match lines");
        assert_eq!(b.crlf.len(), b.lines.len(), "crlf length must match lines");
        for (i, (line, &is_ascii)) in b.lines.iter().zip(&b.ascii).enumerate() {
            assert!(!is_ascii || line.is_ascii(), "line {i} marked ASCII but contains non-ASCII: {line:?}");
        }
        for c in &b.undo {
            assert_eq!(c.after, end_of(c.start, &c.inserted), "undo Change::after mismatch");
        }
        for c in &b.redo {
            assert_eq!(c.after, end_of(c.start, &c.inserted), "redo Change::after mismatch");
        }
    }

    #[test]
    fn save_snapshots_preserve_each_ending_and_the_final_newline() {
        let files = ["", "\n", "\r", "\r\n", "\r\r\n", "é\r\n\nx", "é\n\nx", "é\r\n\nx\n", "é\r\n\nx\r\n"];
        for text in files {
            let mut b = Buffer::new(text);
            assert_eq!(b.text(), text);
            assert_eq!(b.size(), text.len());
            for candidate in files {
                assert_eq!(b.matches_text(candidate), candidate == text, "{text:?} vs {candidate:?}");
            }
            b.insert("a\nb", Kind::Other);
            assert!(!b.matches_text(text));
            assert!(b.matches_text(&b.text()));
            b.undo();
            assert!(b.matches_text(text));
        }
    }

    #[test]
    fn appends_reflow_exact_fits_and_leave_held_layouts_unchanged() {
        for width in [0, 1, 2, 4, 7, 40, usize::MAX] {
            let mut b = Buffer::new("a bc");
            b.cur = b.line_end();
            let original = b.wraps.get(&b.lines, 0, width);
            b.insert("!", Kind::Type);
            assert_eq!(original.chars, 4);
            for text in ["", "a", " ", "abc ", "012345678901234567890123456789", "     ", "a", "\t", "x", "é"] {
                b.insert(text, Kind::Type);
                let rows = b.wraps.get(&b.lines, 0, width);
                let line = &b.lines[0];
                let xs = crate::text::columns(line);
                assert_eq!(rows.starts, crate::text::wrap(line, &xs, width), "{line:?} at width {width}");
                assert_eq!(rows.chars, line.chars().count());
            }
        }
    }

    #[test]
    fn find_reports_more_only_after_an_extra_match() {
        let b = Buffer::new("AaAa\nAé\naa");
        let all = b.find("a");
        assert_eq!(all.len(), 7);
        for cap in 0..=8 {
            let result = b.find_capped("a", cap);
            assert_eq!(result.capped, cap < all.len());
            assert_eq!(result.len(), cap.min(all.len()));
            for i in 0..result.len() {
                assert_eq!(result.get(i), all.get(i));
            }
        }
    }

    #[test]
    fn ascii_cache_transitions_and_multiline_splice() {
        let mut b = Buffer::new("alpha\nbeta\ngamma\n");
        assert_eq!(b.ascii, vec![true, true, true]);
        assert_invariants(&b);

        // ASCII -> non-ASCII single-line insert flips only that line.
        b.replace(Pos::new(1, 2), Pos::new(1, 2), "é😀", Kind::Other);
        assert_eq!(b.lines[1], "beé😀ta");
        assert_eq!(b.ascii, vec![true, false, true]);
        assert_eq!(b.line_len(1), 6);
        assert_eq!(b.right(Pos::new(1, 2)), Pos::new(1, 3));
        assert_eq!(b.left(Pos::new(1, 4)), Pos::new(1, 3));
        assert_eq!(b.slice(Pos::new(1, 1), Pos::new(1, 5)), "eé😀t");
        assert_eq!(b.find("ta"), [Pos::new(1, 4)]);
        assert_invariants(&b);

        // Partial delete removing non-ASCII stays conservatively false (no rescan), still exact.
        b.replace(Pos::new(1, 2), Pos::new(1, 4), "", Kind::Other);
        assert_eq!(b.lines[1], "beta");
        assert!(!b.ascii[1], "partial delete stays conservatively false");
        assert_eq!(b.line_len(1), 4);
        assert_eq!(b.snap(Pos::new(1, 3)), Pos::new(1, 3));
        assert_eq!(b.word(Pos::new(1, 0), true), Pos::new(1, 4));
        assert_eq!(b.word_at(Pos::new(1, 2)), (Pos::new(1, 0), Pos::new(1, 4)));
        assert_eq!(b.find("beta"), [Pos::new(1, 0)]);
        assert_invariants(&b);

        // Replacing the whole line with pure ASCII restores `true`.
        b.replace(Pos::new(1, 0), Pos::new(1, 4), "plain", Kind::Other);
        assert_eq!(b.lines[1], "plain");
        assert!(b.ascii[1], "full-line ASCII replacement restores true");
        assert_invariants(&b);

        // Multiline splice spanning ASCII prefix + non-ASCII middle + ASCII suffix.
        b.replace(Pos::new(0, 2), Pos::new(2, 2), "λ\nmid\nμ", Kind::Other);
        assert_eq!(b.lines, ["alλ", "mid", "μmma"]);
        assert_eq!(b.ascii, vec![false, true, false]);
        assert_invariants(&b);

        // Joining lines where non-ASCII prefix is empty keeps suffix ASCII-ness.
        b.replace(Pos::new(0, 0), Pos::new(1, 0), "ok", Kind::Other);
        assert_eq!(b.lines, ["okmid", "μmma"]);
        assert_eq!(b.ascii, vec![true, false]);
        assert_invariants(&b);

        // Splitting an ASCII line keeps both halves true; splitting a non-ASCII line keeps both conservatively false.
        b.replace(Pos::new(0, 2), Pos::new(0, 2), "\n", Kind::Other);
        assert_eq!(b.lines[0..2], ["ok", "mid"]);
        assert_eq!(b.ascii[0..2], [true, true]);
        b.replace(Pos::new(2, 2), Pos::new(2, 2), "\n", Kind::Other);
        assert_eq!(b.lines[2..4], ["μm", "ma"]);
        assert_eq!(b.ascii[2..4], [false, false]);
        assert_invariants(&b);

        // Full undo back to initial state and redo forward.
        let end_text = b.text();
        let end_lines = b.lines.clone();
        while !b.undo.is_empty() {
            b.undo();
            assert_invariants(&b);
        }
        assert_eq!(b.text(), "alpha\nbeta\ngamma\n");
        assert_eq!(b.lines, ["alpha", "beta", "gamma"]);
        while !b.redo.is_empty() {
            b.redo();
            assert_invariants(&b);
        }
        assert_eq!(b.text(), end_text);
        assert_eq!(b.lines, end_lines);
    }

    #[test]
    fn cached_after_merged_typing_and_backspace_undo_redo() {
        let mut b = Buffer::new("start\r\nend\r\n");
        b.cur = Pos::new(0, 5);

        // Adjacent Type inserts (including CRLF newline and non-ASCII) merge via cached `after`.
        b.insert("1", Kind::Type);
        b.insert("2é", Kind::Type);
        b.insert("\n", Kind::Type);
        b.insert("z", Kind::Type);
        assert_eq!(b.undo.len(), 1, "contiguous Kind::Type inserts must merge into one Change");
        assert_eq!(b.cur, Pos::new(1, 1));
        assert_eq!(b.undo[0].after, Pos::new(1, 1));
        assert_eq!(b.text(), "start12é\r\nz\r\nend\r\n");
        assert_invariants(&b);

        // Undo & redo the merged Type change in one step, preserving CRLF and cursor.
        b.undo();
        assert_eq!((b.text().as_str(), b.cur), ("start\r\nend\r\n", Pos::new(0, 5)));
        assert_invariants(&b);
        b.redo();
        assert_eq!((b.text().as_str(), b.cur), ("start12é\r\nz\r\nend\r\n", Pos::new(1, 1)));
        assert_invariants(&b);

        // Non-adjacent Type insert does NOT merge.
        b.cur = Pos::new(0, 0);
        b.insert("!", Kind::Type);
        assert_eq!(b.undo.len(), 2, "non-adjacent Type must start a new Change");
        assert_invariants(&b);

        // Merged backspaces across ASCII, newline, combining cluster, and multi-byte UTF-8.
        b.cur = Pos::new(1, 1);
        b.insert("e\u{301}😀", Kind::Other);
        assert_eq!(b.lines[1], "ze\u{301}😀");
        assert_eq!(b.cur, Pos::new(1, 4));
        for _ in 0..5 {
            b.delete(false);
            assert_invariants(&b);
        }
        // Removed 😀, e\u{301}, z, newline, and é in one merged Kind::Delete entry.
        assert_eq!(b.lines[0], "!start12");
        assert_eq!(b.cur, Pos::new(0, 8));
        assert_eq!(b.undo.back().unwrap().start, Pos::new(0, 8));
        assert_eq!(b.undo.back().unwrap().after, Pos::new(0, 8));
        b.undo();
        assert_eq!(b.text(), "!start12é\r\nze\u{301}😀\r\nend\r\n");
        assert_eq!(b.cur, Pos::new(1, 4));
        assert_invariants(&b);
        b.redo();
        assert_eq!(b.text(), "!start12\r\nend\r\n");
        assert_eq!(b.cur, Pos::new(0, 8));
        assert_invariants(&b);

        // Merged forward-deletes across ASCII and newline (separate group from the previous backspace run).
        b.mark_saved();
        let undo_before = b.undo.len();
        b.cur = Pos::new(0, 7);
        for _ in 0..3 {
            b.delete(true);
            assert_invariants(&b);
        }
        assert_eq!(b.undo.len(), undo_before + 1, "contiguous forward-deletes must merge into one Change");
        assert_eq!(b.lines[0], "!start1nd");
        assert_eq!(b.cur, Pos::new(0, 7));
        b.undo();
        assert_eq!(b.text(), "!start12\r\nend\r\n");
        assert_eq!(b.cur, Pos::new(0, 7));
        assert_invariants(&b);
        b.redo();
        assert_eq!(b.text(), "!start1nd\r\n");
        assert_invariants(&b);

        // mark_saved prevents merging across the save boundary.
        b.mark_saved();
        b.cur = Pos::new(0, 9);
        b.insert("a", Kind::Type);
        b.mark_saved();
        b.insert("b", Kind::Type);
        assert_eq!(b.undo.len(), b.saved + 1);
        b.undo();
        assert!(!b.dirty(), "undo returns cleanly to saved state");
        assert_invariants(&b);
    }

    #[test]
    fn ascii_find_matches_naive_across_alignments_and_cases() {
        for pad in 0..24 {
            let prefix = ".".repeat(pad);
            let text = format!(
                "{prefix}Alpha beta ALPHA alPha_123 {prefix}xX{prefix}fooBar FOObar\n\
                 {prefix}zzzzz_needle_ZZZZZ_NeEdLe\n\
                 {prefix}0123456789!@#$%^&*()-=+[]{{}};:,./?<>|"
            );
            let b = Buffer::new(&text);
            for query in ["a", "Z", "alpha", "FOOBAR", "needle", "_", "!", "9!", "alPha_123", "missing"] {
                let got = b.find(query);
                let q = query.to_ascii_lowercase();
                let mut want = Vec::new();
                for (li, line) in b.lines.iter().enumerate() {
                    let lower = line.to_ascii_lowercase();
                    let mut at = 0;
                    while at + q.len() <= lower.len() {
                        if lower[at..].starts_with(&q) {
                            want.push(Pos::new(li, at));
                            at += q.len();
                        } else {
                            at += 1;
                        }
                    }
                }
                assert_eq!(got.len(), want.len(), "pad={pad} query={query:?}");
                for (k, w) in want.iter().enumerate() {
                    assert_eq!(got.get(k), Some(*w), "pad={pad} query={query:?} k={k}");
                }
            }
        }
    }

    #[test]
    fn find_ends_a_line_with_kmp_when_the_needle_repeats_and_matches_naive() {
        // Candidates that fail deep give the rest of the line to KMP. The matches before and after stay the same.
        for k in [1, 2, 7, 8, 63, 64, 65, 130] {
            let needle = format!("{}b", "a".repeat(k));
            let upper = needle.to_ascii_uppercase();
            let (run, caps, pairs) = ("a".repeat(200), "A".repeat(70), "ab".repeat(40));
            let text = format!("{needle}{upper}{run}{needle}{caps}{upper}{upper}{pairs}{needle}a");
            let b = Buffer::new(&text);
            let lower = text.to_ascii_lowercase();
            for query in [needle.as_str(), &needle[1..], "ab", "aab", "ba", "a"] {
                let (mut want, mut at) = (Vec::new(), 0);
                while let Some(hit) = lower[at..].find(query) {
                    want.push(Pos::new(0, at + hit));
                    at += hit + query.len();
                }
                let got = b.find(query);
                assert_eq!(got.len(), want.len(), "k={k} query={query:?}");
                for (n, w) in want.iter().enumerate() {
                    assert_eq!(got.get(n), Some(*w), "k={k} query={query:?} n={n}");
                }
            }
        }
    }
}
