//! Display columns and word wrap. File text is shown clean: tabs expand to four columns, and control and bidi
//! characters show as U+FFFD, so that file text cannot send escape sequences to the terminal.
use crate::width_table;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;

/// One code per scalar for syntax, or per cluster member for word motion.
/// Keep ASCII literal. A non-ASCII code cannot complete a keyword or be a delimiter.
pub const NON_ASCII_WORD: u8 = 0x80;
const OTHER: u8 = 0x81;

#[inline]
pub fn word_code(c: char) -> u8 {
    if c.is_ascii() {
        c as u8
    } else if c.is_alphanumeric() {
        NON_ASCII_WORD
    } else if c.is_whitespace() {
        b' '
    } else {
        OTHER
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WordClass {
    Space,
    Identifier,
    Punctuation,
}

#[inline]
pub fn word_class(code: u8) -> WordClass {
    use WordClass::*;
    const CLASSES: [WordClass; 256] = {
        let mut table = [Punctuation; 256];
        let mut i = 0;
        while i < 128 {
            let b = i as u8;
            if b.is_ascii_alphanumeric() || b == b'_' {
                table[i] = Identifier;
            } else if b.is_ascii_whitespace() || b == 0x0b {
                // char::is_whitespace also includes vertical tab.
                table[i] = Space;
            }
            i += 1;
        }
        table[NON_ASCII_WORD as usize] = Identifier;
        table
    };
    CLASSES[usize::from(code)]
}

/// Terminal display width of a non-control grapheme cluster. Each halfwidth voiced or semi-voiced katakana mark
/// (U+FF9E, U+FF9F) in the cluster adds one column.
#[inline]
pub fn cell_width(s: &str) -> u16 {
    if s.len() == 1 {
        1
    } else {
        let extra =
            u16::try_from(s.chars().filter(|&c| matches!(c, '\u{ff9e}' | '\u{ff9f}')).count()).unwrap_or(u16::MAX);
        u16::try_from(width_table::str_width(s)).unwrap_or(u16::MAX).saturating_add(extra)
    }
}

/// Bounds any single grapheme cluster in rendered/measured cells so pathological combining runs cannot
/// bloat terminal buffers or diverge between layout, hit-testing, and rendering.
pub const MAX_CELL_BYTES: usize = 64;
pub const MAX_CELL_SCALARS: usize = 16;

pub fn cap_cluster(g: &str) -> &str {
    if g.len() <= MAX_CELL_BYTES && (g.len() <= MAX_CELL_SCALARS || g.chars().count() <= MAX_CELL_SCALARS) {
        return g;
    }
    let mut end = 0;
    for (n, (i, c)) in g.char_indices().enumerate() {
        let next = i + c.len_utf8();
        if n >= MAX_CELL_SCALARS || next > MAX_CELL_BYTES {
            break;
        }
        end = next;
    }
    if end == 0 { "\u{fffd}" } else { str_to(g, end) }
}

/// Sanitizes and bounds one grapheme cluster identically across renderer, editor layout, and path-bar hit-testing.
pub fn bounded_cluster(g: &str) -> std::borrow::Cow<'_, str> {
    let g = cap_cluster(g);
    if g.chars().any(bad_char) {
        let mut clean = sanitize_cluster(g);
        clean.truncate(cap_cluster(&clean).len());
        std::borrow::Cow::Owned(clean)
    } else {
        std::borrow::Cow::Borrowed(g)
    }
}

/// Terminal display width of an entire string counted by grapheme clusters with `cell_width`, so truncation
/// agrees with the renderer on VS16 emoji, halfwidth dakuten marks, and bounded clusters.
#[inline]
pub fn str_width(s: &str) -> usize {
    if s.is_ascii() { s.len() } else { clusters(s).map(|g| usize::from(cell_width(&bounded_cluster(g)))).sum() }
}

/// Control, bidi format, zero-width/invisible filler, Unicode line/paragraph separator, and invisible tag characters
/// that can spoof text or inject sequences in a terminal or shell. Deliberately excludes U+200D (ZWJ) so ZWJ emoji
/// sequences in file text remain intact.
pub fn bad_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00ad}'
                | '\u{061c}'
                | '\u{200b}'
                | '\u{200c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{3164}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{e0000}'..='\u{e007f}'
        )
}

/// The character that shows for `c`, and its width at display column `x` of its line.
pub fn cell(c: char, x: usize) -> (char, usize) {
    match c {
        // Printable ASCII takes one column without a width lookup.
        ' '..='~' => (c, 1),
        '\t' => (' ', 4 - x % 4),
        _ if bad_char(c) => ('\u{fffd}', 1),
        // Terminals draw halfwidth voiced sound marks one cell wider than UAX #11 measures them.
        '\u{ff9e}' | '\u{ff9f}' => (c, usize::from(cell_width(c.encode_utf8(&mut [0; 4])))),
        _ => (c, width_table::char_width(c)),
    }
}

/// Sanitizes a multi-character grapheme cluster that contains a `bad_char`, replacing each unsafe code point with
/// U+FFFD so `columns` and `show` agree on width and never emit raw tag/bidi characters.
fn sanitize_cluster(g: &str) -> String {
    g.chars().map(|c| if bad_char(c) { '\u{fffd}' } else { c }).collect()
}

/// The display column at the start of each character of `line`, and one more entry for the end of the line. A
/// grapheme cluster takes the width that `term.rs` draws it with (an emoji with VS16 is 2), all on its first character,
/// so the other characters of the cluster take no column.
pub fn columns(line: &str) -> Vec<usize> {
    let ascii = line.is_ascii();
    let mut xs = Vec::with_capacity((if ascii { line.len() } else { line.chars().count() }) + 1);
    let mut x = 0;
    // An ASCII line has one character in each cluster, and the cluster scan is slow on a long line. Each ASCII
    // character takes one column, as `cell` gives it, except a tab.
    if ascii {
        for b in line.bytes() {
            xs.push(x);
            x += if b == b'\t' { 4 - x % 4 } else { 1 };
        }
    } else {
        for g in clusters(line) {
            let mut chars = g.chars();
            let first = chars.next().unwrap_or(' ');
            xs.push(x);
            // A tab or a control character is a cluster of its own.
            x +=
                if chars.as_str().is_empty() { cell(first, x).1 } else { usize::from(cell_width(&bounded_cluster(g))) };
            xs.extend(chars.map(|_| x));
        }
    }
    xs.push(x);
    xs
}

/// The first character of each display row when `line` wraps at `width` columns. Rows break after a space when
/// the row has one, else inside the word, and never inside a cluster: a character with no width stays with the one
/// before it.
pub fn wrap(line: &str, xs: &[usize], width: usize) -> Vec<usize> {
    let width = width.max(1);
    let mut starts = Vec::with_capacity(xs[xs.len() - 1] / width + 2);
    starts.push(0);
    let mut space = None;
    let mut start = 0;
    // One step at character `i`, the same for ASCII bytes and for other characters. `blank` is a space or a tab.
    let mut step = |i: usize, blank: bool| {
        let next = xs[i + 1];
        if next > xs[i] && next - xs[start] > width && i > start {
            let s = space.filter(|&s| s > start && xs[s + 1] > xs[s]).unwrap_or(i);
            starts.push(s);
            start = s;
            // The word after the space can still be too wide for the new row: then it breaks before `i` too.
            if next - xs[s] > width && i > s {
                starts.push(i);
                start = i;
            }
            space = None;
        }
        if blank {
            space = Some(i + 1);
        }
    };
    if line.is_ascii() {
        for (i, &b) in line.as_bytes().iter().enumerate() {
            step(i, b == b' ' || b == b'\t');
        }
    } else {
        for (i, c) in line.chars().enumerate() {
            step(i, c == ' ' || c == '\t');
        }
    }
    // A full last row gets an empty row after it, for the cursor at the end of the line.
    if xs[xs.len() - 1] - xs[start] >= width {
        starts.push(xs.len() - 1);
    }
    starts
}

/// Exact word-wrap for tab-free ASCII lines with zero column-table allocation: every byte has width 1, so each
/// row searches backwards from `start + width` for the last space, skipping straight past long words.
pub fn wrap_plain_ascii(bytes: &[u8], width: usize) -> Vec<usize> {
    let width = width.max(1);
    let mut starts = Vec::with_capacity(bytes.len() / width + 2);
    starts.push(0);
    wrap_more(bytes, width, &mut starts);
    starts
}

fn wrap_more(bytes: &[u8], width: usize, starts: &mut Vec<usize>) {
    let mut start = *starts.last().unwrap();
    while bytes.len() - start > width {
        if let Some(space) = crate::simd::last_space(&bytes[start..start + width]) {
            start += space + 1;
            starts.push(start);
        } else {
            // A long word fills whole rows up to its next space.
            let rest = &bytes[start + width..];
            let extra = crate::simd::find_byte(rest, b' ').unwrap_or(rest.len());
            for _ in 0..=extra / width {
                start += width;
                starts.push(start);
            }
        }
    }
    if bytes.len() - start == width {
        starts.push(bytes.len());
    }
}

/// Byte offset after `count` Unicode scalar values, or the end of a shorter string.
pub fn byte_offset(text: &str, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    let mut chars = text.chars();
    let _ = chars.nth(count - 1);
    text.len() - chars.as_str().len()
}

/// The first character of the cluster that holds character `col`.
pub fn cluster_start(xs: &[usize], col: usize) -> usize {
    (0..=col).rev().find(|&i| i == 0 || i + 1 >= xs.len() || xs[i + 1] > xs[i]).unwrap_or(0)
}

/// Display rows for one line. ASCII lines need no byte offsets because each character occupies one byte.
/// Only tab-free ASCII leaves `xs` empty, since every character then takes exactly one column.
pub struct Rows {
    line_no: usize,
    pub chars: usize,
    pub xs: Vec<usize>,
    pub starts: Vec<usize>,
    bytes: Vec<usize>,
}

impl Rows {
    /// Lay out one line, including an empty cursor row when the last row is full.
    pub fn new(line_no: usize, line: &str, width: usize) -> Self {
        let ascii = line.is_ascii();
        if ascii && crate::simd::find_byte(line.as_bytes(), b'\t').is_none() {
            let starts = wrap_plain_ascii(line.as_bytes(), width);
            return Self { line_no, chars: line.len(), xs: Vec::new(), starts, bytes: Vec::new() };
        }
        let xs = columns(line);
        let starts = wrap(line, &xs, width);
        let mut bytes = Vec::new();
        if !ascii {
            bytes.reserve(starts.len());
            let (mut byte, mut col) = (0, 0);
            for &start in &starts {
                byte += byte_offset(str_from(line, byte), start - col);
                col = start;
                bytes.push(byte);
            }
        }
        Self { line_no, chars: xs.len() - 1, xs, starts, bytes }
    }

    /// Non-ASCII lines have a byte offset for every display row, including the first.
    pub fn is_ascii(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Starting byte of each display row. ASCII uses one byte per character.
    pub fn byte_starts(&self) -> &[usize] {
        if self.is_ascii() { &self.starts } else { &self.bytes }
    }

    #[inline]
    pub fn col(&self, i: usize) -> usize {
        if self.xs.is_empty() { i } else { self.xs[i] }
    }

    #[inline]
    pub fn byte_at(&self, r: usize) -> usize {
        self.byte_starts()[r]
    }

    #[inline]
    pub fn cluster_start(&self, col: usize) -> usize {
        if self.xs.is_empty() { col } else { cluster_start(&self.xs, col) }
    }

    #[inline]
    pub fn col_at(&self, start: usize, end: usize, x: usize) -> usize {
        if self.xs.is_empty() { start.saturating_add(x).min(end) } else { col_at(&self.xs, start, end, x) }
    }
}

/// Cache display rows until the line or width changes. Short documents need only one slot per line.
/// Longer documents share a bounded direct-mapped table, so a long line never triggers a full cache reset.
#[derive(Default)]
pub struct Wraps {
    width: usize,
    // The line number lives in the layout, so each slot holds only a pointer.
    lines: Vec<Option<Arc<Rows>>>,
}

impl Wraps {
    const SLOTS: usize = 512;

    pub fn get(&mut self, lines: &[String], i: usize, width: usize) -> Arc<Rows> {
        if width != self.width {
            self.width = width;
            self.lines.clear();
        }
        let slot = i % Self::SLOTS;
        if slot >= self.lines.len() {
            self.lines.resize_with(lines.len().min(Self::SLOTS), || None);
        }
        let entry = &mut self.lines[slot];
        if let Some(rows) = entry
            && rows.line_no == i
        {
            return rows.clone();
        }
        let rows = Arc::new(Rows::new(i, &lines[i], width));
        *entry = Some(rows.clone());
        rows
    }

    /// A tab-free ASCII suffix was appended. Only the last row can reflow. If the last
    /// row was empty after an exact-width fit, the preceding row can now break at a space.
    pub fn append_ascii(&mut self, i: usize, line: &str) {
        let Some(slot) = self.lines.get_mut(i % Self::SLOTS) else { return };
        let Some(cached) = slot.as_mut().filter(|rows| rows.line_no == i) else { return };
        if cached.xs.is_empty()
            && let Some(rows) = Arc::get_mut(cached)
        {
            if rows.starts.len() > 1 {
                rows.starts.pop();
            }
            wrap_more(line.as_bytes(), self.width.max(1), &mut rows.starts);
            rows.chars = line.len();
        } else {
            *slot = None;
        }
    }

    /// Line `i` changed, so its rows are made again at the next use.
    pub fn forget(&mut self, i: usize) {
        if let Some(slot) = self.lines.get_mut(i % Self::SLOTS)
            && slot.as_ref().is_some_and(|rows| rows.line_no == i)
        {
            *slot = None;
        }
    }

    /// The place `delta` screen rows from row `row` of line `line`, across lines.
    pub fn step(&mut self, lines: &[String], at: (usize, usize), delta: isize, w: usize) -> (usize, usize) {
        let (mut line, mut row) = at;
        for _ in 0..delta.unsigned_abs() {
            let n = self.get(lines, line, w).starts.len();
            if delta > 0 && row + 1 < n {
                row += 1;
            } else if delta > 0 && line + 1 < lines.len() {
                (line, row) = (line + 1, 0);
            } else if delta < 0 && row > 0 {
                row = row.min(n) - 1;
            } else if delta < 0 && line > 0 {
                line -= 1;
                row = self.get(lines, line, w).starts.len() - 1;
            }
        }
        (line, row)
    }
}

/// The character index in the row `start..end` that shows at column `x` of the row.
pub fn col_at(xs: &[usize], start: usize, end: usize, x: usize) -> usize {
    if start >= end {
        return end;
    }
    let base = xs[start];
    start + xs[start + 1..=end].partition_point(|&v| v - base <= x)
}

/// The grapheme clusters of `s`. The setup of the iterator is ~120 bytes of code at each use, so the uses share this
/// one copy.
#[inline(never)]
pub fn clusters(s: &str) -> unicode_segmentation::Graphemes<'_> {
    s.graphemes(true)
}

/// True when `hay` holds `needle`, as `str::contains`. It looks at the bytes: one UTF-8 text is in another only at a
/// character boundary. The texts are short notes, so the plain search is enough, and the search of `str` for a `&str`
/// (a two-way searcher of ~1 KB at each use) stays out of frn.
#[inline(never)]
pub fn has(hay: &str, needle: &str) -> bool {
    crate::simd::find(hay, needle).is_some()
}

/// Replaces every non-overlapping occurrence of non-empty `from` in `s` with `to`, without `core::str::pattern`.
#[inline(never)]
pub fn replace_str(s: &str, from: &str, to: &str) -> String {
    if from.is_empty() {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = crate::simd::find(rest, from) {
        out.push_str(str_to(rest, i));
        out.push_str(to);
        rest = str_from(rest, i + from.len());
    }
    out.push_str(rest);
    out
}

/// `s[range]` becomes `with`, as `String::replace_range`, which is ~1 KB of code for a splice of single bytes. An
/// insert or a delete moves the end of the text once, as before. No new memory unless the text grows.
#[inline(never)]
pub fn replace(s: &mut String, range: std::ops::Range<usize>, with: &str) {
    let at = range.start;
    s.drain(range);
    if !with.is_empty() {
        s.insert_str(at, with);
    }
}

// Checked slices that many places share. Each still panics on a bad index, as the slice syntax does, but from one
// place, so the callers keep no panic location of their own.

/// `text` from byte `at`.
#[inline(never)]
pub fn str_from(text: &str, at: usize) -> &str {
    &text[at..]
}

/// `text` up to byte `at`.
#[inline(never)]
pub fn str_to(text: &str, at: usize) -> &str {
    &text[..at]
}

/// `text` from byte `from` up to byte `to`.
#[inline(never)]
pub fn str_span(text: &str, from: usize, to: usize) -> &str {
    &text[from..to]
}

/// `items` from index `at`.
#[inline(never)]
pub fn slice_from<T>(items: &[T], at: usize) -> &[T] {
    &items[at..]
}

/// `items` up to index `at`.
#[inline(never)]
pub fn slice_to<T>(items: &[T], at: usize) -> &[T] {
    &items[..at]
}

/// Expands tabs and replaces control and bidi characters, for one row of text such as a name. A `\r` is a control
/// character like any other, so a Linux name that ends with one shows it.
pub fn clean(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    push_clean(&mut out, line);
    out
}

/// Append one independently sanitized field. Tab stops start at column zero for each field.
pub fn push_clean(out: &mut String, line: &str) {
    // Each printable ASCII character shows as it is, in one column.
    let mut x = crate::simd::printable(line.as_bytes());
    out.push_str(str_to(line, x));
    for c in str_from(line, x).chars() {
        let (shown, w) = cell(c, x);
        out.extend(std::iter::repeat_n(shown, if c == '\t' { w } else { 1 }));
        x += w;
    }
}

/// The byte where the end of `s` that is at most `room` columns wide starts, as a cut of one character at a time from
/// the front. A long field costs about one read, not one read for each character that goes.
pub fn tail(s: &str, room: usize) -> usize {
    let fits = |i: usize, room: usize| width_table::str_width(str_from(s, i)) <= room;
    if fits(0, room) {
        return 0;
    }
    // A shorter end can be a little wider than a longer one (a flag or an emoji that loses its joiner), but not by 8
    // columns. So no end longer than an end wider than room + 8 fits, and the cut of one character at a time can start
    // there. The search for that end goes from the end in steps that double.
    let ends = s.char_indices().rev().map(|(i, _)| i).enumerate();
    let from = ends.filter(|(n, _)| (n + 1).is_power_of_two()).find(|&(_, i)| !fits(i, room + 8)).map_or(0, |e| e.1);
    str_from(s, from).char_indices().map(|(i, _)| from + i).find(|&i| fits(i, room)).unwrap_or(s.len())
}

/// Adds to `out` the text that shows for cluster `g` at column `x` of its line, in an edit pane `room` cells wide. A
/// tab takes the cells that the pane has, and a wider cluster shows as `…`, so no row is wider than the pane.
pub fn show(out: &mut String, g: &str, x: usize, room: usize) {
    let mut chars = g.chars();
    let first = chars.next().unwrap_or(' ');
    let one = chars.as_str().is_empty();
    if !one {
        let bounded = bounded_cluster(g);
        if usize::from(cell_width(&bounded)) > room {
            out.push('\u{2026}');
        } else {
            out.push_str(&bounded);
        }
        return;
    }
    let (shown, cols) = cell(first, x);
    match first {
        '\t' => out.extend(std::iter::repeat_n(' ', cols.min(room))),
        _ if cols > room => out.push('\u{2026}'),
        _ => out.push(shown),
    }
}

#[cfg(test)]
mod tests {
    use super::{Wraps, columns};

    #[test]
    fn columns_sizes_capacity_by_char_count_on_multibyte_utf8() {
        let line = "😀".repeat(1024);
        assert_eq!(line.len(), 4096);
        let xs = columns(&line);
        assert_eq!(xs.len(), 1025);
        assert_eq!(xs.capacity(), 1025, "must size by char count + 1, not byte len + 1");
        assert_eq!(xs[0], 0);
        assert_eq!(xs[1024], 2048);

        let mixed = format!("a{}é\t{}", "e\u{301}".repeat(64), "𐐷".repeat(64));
        let want = mixed.chars().count() + 1;
        let mxs = columns(&mixed);
        assert_eq!(mxs.len(), want);
        assert_eq!(mxs.capacity(), want);

        let ascii = "hello\tworld";
        let axs = columns(ascii);
        assert_eq!(axs.len(), ascii.len() + 1);
        assert_eq!(axs.capacity(), ascii.len() + 1);
    }

    #[test]
    fn a_short_wrap_cache_grows_to_its_limit_and_checks_colliding_line_numbers() {
        let mut wraps = Wraps::default();
        let mut lines = vec![String::from("x")];
        let first = wraps.get(&lines, 0, 10);
        assert_eq!(wraps.lines.len(), 1);

        lines.resize(Wraps::SLOTS + 1, String::from("three"));
        assert_eq!(wraps.get(&lines, 1, 10).chars, 5);
        assert_eq!(wraps.lines.len(), Wraps::SLOTS);
        let other = wraps.get(&lines, Wraps::SLOTS, 10);
        assert_eq!(other.chars, 5);
        wraps.forget(0);
        assert!(std::sync::Arc::ptr_eq(&other, &wraps.get(&lines, Wraps::SLOTS, 10)));
        assert_eq!(wraps.get(&lines, 0, 10).chars, 1);
        assert_eq!(first.chars, 1);
        assert_eq!(wraps.get(&lines, Wraps::SLOTS, 2).starts, [0, 2, 4]);
    }
}
