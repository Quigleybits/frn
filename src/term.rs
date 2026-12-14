//! Lightweight double-buffered ANSI diff terminal renderer built directly on Linux `libc`.
use crate::text::{cell_width, clusters};

mod linux;
use self::linux as terminal;
pub use self::linux::{gate, gate_after, looked};
use std::io;
use std::ops::BitOr;
#[cfg(test)]
use std::ops::Index;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Color {
    #[default]
    Reset,
    Ansi(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifier(u8);

impl Modifier {
    pub const EMPTY: Self = Self(0);
    pub const BOLD: Self = Self(1);
    pub const ITALIC: Self = Self(2);
    pub const REVERSED: Self = Self(4);
    /// Faint (SGR 2): the help text of the most-used keys in a terminal theme.
    pub const DIM: Self = Self(8);

    #[cfg(test)]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[cfg(test)]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }
}

impl BitOr for Modifier {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

// A palette style fits in one word. Keep it aligned so drawing can load it in one go.
// Cells store their color and modifiers separately and pay no padding for this.
#[repr(align(8))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub fg: Color,
    pub modifier: Modifier,
}

impl Style {
    pub const fn new() -> Self {
        Self { fg: Color::Reset, modifier: Modifier::EMPTY }
    }

    pub const fn fg(mut self, color: Color) -> Self {
        self.fg = color;
        self
    }

    pub const fn add_modifier(mut self, m: Modifier) -> Self {
        self.modifier = Modifier(self.modifier.0 | m.0);
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    pub const fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        Self { x, y, width, height }
    }
}

/// Inline UTF-8 cell symbol up to 12 bytes (covers all ASCII, single chars, VS16 emoji, flags, and combining marks
/// with zero heap allocation), spilling to `Box<str>` only for rare long clusters.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Sym {
    Inline([u8; 12], u8),
    Heap(Box<str>),
}

impl Sym {
    const SPACE: Self = Self::Inline([b' ', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 1);

    #[inline]
    fn from_ascii(b: u8) -> Self {
        let mut buf = [0u8; 12];
        buf[0] = b;
        Self::Inline(buf, 1)
    }

    #[inline]
    fn from_char(c: char) -> Self {
        let mut buf = [0u8; 12];
        let n = c.encode_utf8(&mut buf).len() as u8;
        Self::Inline(buf, n)
    }

    #[inline]
    fn from_str(s: &str) -> Self {
        let bytes = s.as_bytes();
        if bytes.len() <= 12 {
            let mut buf = [0u8; 12];
            buf[..bytes.len()].copy_from_slice(bytes);
            Self::Inline(buf, bytes.len() as u8)
        } else {
            Self::Heap(s.into())
        }
    }

    #[inline]
    fn as_str(&self) -> &str {
        match self {
            Self::Inline(buf, len) => {
                // SAFETY: `Inline` is only ever constructed from valid ASCII/UTF-8 bytes of length `len <= 12`.
                unsafe { std::str::from_utf8_unchecked(&buf[..usize::from(*len)]) }
            }
            Self::Heap(s) => s,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    sym: Sym,
    pub fg: Color,
    /// Display width of `sym` in terminal cells (0 on continuation cells).
    width: u16,
    pub modifier: Modifier,
    /// True on trailing cells occupied by a preceding wide character.
    skip: bool,
}

impl Cell {
    const EMPTY: Self = Self { sym: Sym::SPACE, fg: Color::Reset, width: 1, modifier: Modifier::EMPTY, skip: false };

    fn ascii(b: u8, style: Style) -> Self {
        let sym = if (0x20..=0x7e).contains(&b) { Sym::from_ascii(b) } else { Sym::from_char('\u{fffd}') };
        Self { sym, fg: style.fg, width: 1, modifier: style.modifier, skip: false }
    }

    #[cfg(test)]
    #[inline]
    pub fn symbol(&self) -> &str {
        self.sym.as_str()
    }
}

pub struct Buffer {
    pub area: Rect,
    cells: Vec<Cell>,
    /// Exclusive right edge of writes to each row. Everything beyond it is still empty.
    written: Vec<u16>,
}

impl Buffer {
    pub fn empty(area: Rect) -> Self {
        let mut buffer = Self { area, cells: Vec::new(), written: Vec::new() };
        buffer.resize(area);
        buffer
    }

    pub fn resize(&mut self, area: Rect) {
        self.area = area;
        let n = usize::from(area.width) * usize::from(area.height);
        self.cells.clear();
        self.cells.resize_with(n, || Cell::EMPTY);
        self.written.clear();
        self.written.resize(usize::from(area.height), 0);
    }

    pub fn reset(&mut self) {
        let width = usize::from(self.area.width);
        for (y, end) in self.written.iter_mut().enumerate() {
            let start = y * width;
            for cell in &mut self.cells[start..start + usize::from(*end)] {
                *cell = Cell::EMPTY;
            }
            *end = 0;
        }
    }

    /// Return the clipped write span, clearing any wide glyph that crosses either edge.
    /// The caller overwrites every cell in the span.
    fn span(&mut self, x: u16, y: u16, max_x: u16, count: usize) -> &mut [Cell] {
        let room = max_x.min(self.area.width).saturating_sub(x);
        let len = usize::from(room).min(count);
        if y >= self.area.height || len == 0 {
            return &mut [];
        }
        let end = &mut self.written[usize::from(y)];
        *end = (*end).max(x + len as u16);
        let width = usize::from(self.area.width);
        let start = usize::from(y) * width;
        let row = &mut self.cells[start..start + width];
        let (before, tail) = row.split_at_mut(usize::from(x));
        let (span, after) = tail.split_at_mut(len);
        if span[0].skip {
            for cell in before.iter_mut().rev() {
                let lead = !cell.skip;
                *cell = Cell::EMPTY;
                if lead {
                    break;
                }
            }
        }
        for cell in after.iter_mut().take_while(|cell| cell.skip) {
            *cell = Cell::EMPTY;
        }
        span
    }

    pub fn put_ascii(&mut self, x: u16, y: u16, b: u8, style: Style) {
        if let Some(cell) = self.span(x, y, self.area.width, 1).first_mut() {
            *cell = Cell::ascii(b, style);
        }
    }

    fn put_bytes(&mut self, x: u16, y: u16, max_x: u16, bytes: &[u8], style: Style) -> u16 {
        self.put_ascii_run(x, y, max_x, bytes, |_| style)
    }

    /// Write one clipped run, replacing non-printable bytes just as for a single cell.
    pub fn put_ascii_run(&mut self, x: u16, y: u16, max_x: u16, bytes: &[u8], style: impl Fn(usize) -> Style) -> u16 {
        let cells = self.span(x, y, max_x, bytes.len());
        for (i, (cell, &b)) in cells.iter_mut().zip(bytes).enumerate() {
            *cell = Cell::ascii(b, style(i));
        }
        x + cells.len() as u16
    }

    #[inline]
    pub fn put_char(&mut self, x: u16, y: u16, c: char, style: Style) -> u16 {
        if x >= self.area.width || y >= self.area.height {
            return x;
        }
        if c.is_ascii() {
            self.put_ascii(x, y, c as u8, style);
            return x + 1;
        }
        let c = if crate::text::bad_char(c) { '\u{fffd}' } else { c };
        let mut buf = [0u8; 4];
        let s = c.encode_utf8(&mut buf);
        // One encoded character is one cluster, so the cluster writer makes the same width checks.
        self.put_cluster(x, y, self.area.width, s, cell_width(s), style)
    }

    /// Writes one grapheme cluster `g` of precomputed display width `w` at `(x, y)` if it fits within `max_x`.
    #[inline]
    pub fn put_cluster(&mut self, x: u16, y: u16, max_x: u16, g: &str, w: u16, style: Style) -> u16 {
        let limit = max_x.min(self.area.width);
        if w > limit.saturating_sub(x) {
            return x;
        }
        let Some((first, rest)) = self.span(x, y, limit, usize::from(w)).split_first_mut() else { return x };
        *first = Cell { sym: Sym::from_str(g), fg: style.fg, width: w, modifier: style.modifier, skip: false };
        for cell in rest {
            *cell = Cell { sym: Sym::SPACE, fg: style.fg, width: 0, modifier: style.modifier, skip: true };
        }
        x + w
    }

    /// Writes `s` horizontally starting at `(x, y)` clipped to `max_x`, returning the next column.
    pub fn put_str(&mut self, mut x: u16, y: u16, max_x: u16, s: &str, style: Style) -> u16 {
        let limit = max_x.min(self.area.width);
        if y >= self.area.height || x >= limit {
            return x;
        }
        if s.is_ascii() {
            return self.put_bytes(x, y, limit, s.as_bytes(), style);
        }
        for g in clusters(s) {
            let g = crate::text::bounded_cluster(g);
            let w = cell_width(&g);
            if w == 0 {
                continue;
            }
            if w > limit.saturating_sub(x) {
                break;
            }
            x = self.put_cluster(x, y, limit, &g, w, style);
        }
        x
    }

    /// Writes `count` spaces at `(x, y)` clipped to `max_x`.
    pub fn put_spaces(&mut self, x: u16, y: u16, max_x: u16, count: usize, style: Style) -> u16 {
        let cells = self.span(x, y, max_x, count);
        for cell in &mut *cells {
            *cell = Cell { sym: Sym::SPACE, fg: style.fg, width: 1, modifier: style.modifier, skip: false };
        }
        x + cells.len() as u16
    }

    /// Writes a right-aligned 1-based line number followed by a space without allocating.
    #[inline]
    pub fn put_line_num(&mut self, x: u16, y: u16, max_x: u16, digits: usize, num: usize, style: Style) -> u16 {
        let mut tmp = [b' '; 24];
        let mut n = num;
        let mut pos = 23;
        tmp[pos] = b' ';
        loop {
            pos -= 1;
            tmp[pos] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 || pos == 0 {
                break;
            }
        }
        let start = 23usize.saturating_sub(digits).min(pos);
        self.put_bytes(x, y, max_x, &tmp[start..], style)
    }

    /// Fills row `y` across `x0..x1` with spaces in `style`.
    pub fn fill_row(&mut self, y: u16, x0: u16, x1: u16, style: Style) {
        let _ = self.put_spaces(x0, y, x1, usize::from(x1.saturating_sub(x0)), style);
    }

    /// Draws a 1-column vertical divider `ch` across rows `y0..y1`.
    pub fn put_vline(&mut self, x: u16, y0: u16, y1: u16, ch: char, style: Style) {
        if x >= self.area.width {
            return;
        }
        let end = y1.min(self.area.height);
        for y in y0..end {
            self.put_char(x, y, ch, style);
        }
    }
}

#[cfg(test)]
impl Index<(u16, u16)> for Buffer {
    type Output = Cell;
    fn index(&self, (x, y): (u16, u16)) -> &Cell {
        &self.cells[usize::from(y) * usize::from(self.area.width) + usize::from(x)]
    }
}

pub struct Frame<'a> {
    buf: &'a mut Buffer,
}

impl Frame<'_> {
    #[inline]
    pub fn area(&self) -> Rect {
        self.buf.area
    }

    #[inline]
    pub fn buffer_mut(&mut self) -> &mut Buffer {
        self.buf
    }
}

/// Live terminal backend that diffs `curr` against `prev` and flushes minimal ANSI escapes in one write.
pub struct LiveBackend {
    prev: Buffer,
    curr: Buffer,
    out: Vec<u8>,
    full_repaint: bool,
    last_title: String,
    last_cwd: std::path::PathBuf,
    host: String,
    /// The terminal size, read at the start and again only on a resize, so a frame makes no `ioctl`.
    size: (u16, u16),
    /// The display modes go out before the next frame: after the start, and after a continue.
    show_due: bool,
}

impl LiveBackend {
    pub fn new(w: u16, h: u16) -> Self {
        let area = Rect::new(0, 0, w, h);
        Self {
            size: (w, h),
            prev: Buffer::empty(area),
            curr: Buffer::empty(area),
            out: Vec::with_capacity(8192),
            full_repaint: true,
            last_title: String::new(),
            last_cwd: std::path::PathBuf::new(),
            host: local_hostname(),
            show_due: true,
        }
    }

    /// Takes the terminal again after frn was stopped and continued. A shell can reset the attributes and the screen
    /// while frn is stopped, so this sets raw mode again, reads the size and repaints all, and the display modes go
    /// out with the next frame. `enable_raw_mode` waits while frn is in the background, as after `bg`.
    pub fn resume(&mut self) -> io::Result<()> {
        terminal::enable_raw_mode()?;
        self.show_due = true;
        self.resized();
        self.cut();
        Ok(())
    }

    /// The terminal may show less than the last frame, so the next frame repaints all and sends the title and cwd.
    fn cut(&mut self) {
        self.full_repaint = true;
        self.last_title.clear();
        self.last_cwd.clear();
    }

    /// Reads the terminal size again after SIGWINCH. Only the kernel size counts, and a zero or failed sample keeps the
    /// last good size.
    pub fn resized(&mut self) {
        if let Some(size) = terminal::kernel_size() {
            self.size = size;
        }
    }

    /// Renders the frame into the back buffer without flushing to stdout yet; pair with `flush_meta`.
    pub fn render(&mut self, f: impl FnOnce(&mut Frame<'_>)) -> io::Result<()> {
        let (w, h) = self.size;
        let area = Rect::new(0, 0, w, h);
        if area != self.curr.area {
            self.curr.resize(area);
            self.prev.resize(area);
            self.full_repaint = true;
        } else {
            self.curr.reset();
        }
        let mut frame = Frame { buf: &mut self.curr };
        f(&mut frame);
        Ok(())
    }

    /// Flushes the ANSI cell diff plus any changed OSC 0 window title and OSC 7 cwd in one single stdout write.
    /// When `title` is `None`, OSC 0 is omitted so rapid tree preview scrolling does not spam title updates.
    /// A signal that ends or stops frn, a key while the terminal takes no bytes, or the loss of the terminal cuts the
    /// write short. Gives false then: the frame is owed, and the next one repaints all.
    pub fn flush_meta(&mut self, title: Option<&str>, cwd: &std::path::Path) -> io::Result<bool> {
        if self.show_due {
            match show() {
                Ok(()) => self.show_due = false,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                    self.cut();
                    return Ok(false);
                }
                Err(e) => return Err(e),
            }
        }
        self.render_diff();
        if let Some(title) = title
            && title != self.last_title
        {
            push_osc0(&mut self.out, title);
            self.last_title.clear();
            self.last_title.push_str(title);
        }
        if cwd != self.last_cwd {
            push_osc7(&mut self.out, &self.host, cwd);
            self.last_cwd.clear();
            self.last_cwd.push(cwd);
        }
        if !self.out.is_empty() {
            match terminal::screen(None, crate::input::interrupting, true).and_then(|mut out| out.write(&self.out)) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                    self.cut();
                    return Ok(false);
                }
                done => done?,
            }
        }
        Ok(true)
    }

    /// Computes minimal ANSI diff bytes between `curr` and `prev` into `self.out`, wrapped in DEC 2026 synchronized
    /// output brackets, then swaps buffers.
    fn render_diff(&mut self) {
        self.out.clear();
        self.out.extend_from_slice(b"\x1b[?2026h");
        let body_start = self.out.len();
        if self.full_repaint {
            self.out.extend_from_slice(b"\x1b[0m\x1b[2J");
        }
        let (w, h) = (self.curr.area.width, self.curr.area.height);
        let mut cur_fg = Color::Reset;
        let mut cur_mod = Modifier::EMPTY;
        let mut cx: Option<(u16, u16)> = None;

        for y in 0..h {
            let row_off = usize::from(y) * usize::from(w);
            // The previous frame may have been wider. Clear any old tail even on a now-empty row.
            let width = self.curr.written[usize::from(y)].max(self.prev.written[usize::from(y)]);
            let mut end_x = width;
            let mut dirty = 0;
            if !self.full_repaint {
                while end_x > 0 {
                    let i = row_off + usize::from(end_x - 1);
                    if self.curr.cells[i] != Cell::EMPTY {
                        break;
                    }
                    end_x -= 1;
                    // Four dirty cells pay for erasing the tail. Beyond that, only its start matters.
                    if dirty < 4 && self.prev.cells[i] != Cell::EMPTY {
                        dirty += 1;
                    }
                }
                if (1..4).contains(&dirty) {
                    end_x = width;
                }
            }
            for x in 0..end_x {
                let i = row_off + usize::from(x);
                let cell = &self.curr.cells[i];
                if cell.skip {
                    continue;
                }
                if self.full_repaint {
                    if *cell == Cell::EMPTY {
                        continue;
                    }
                } else if *cell == self.prev.cells[i] {
                    continue;
                }
                if cx != Some((x, y)) {
                    push_cup(&mut self.out, x, y);
                }
                if cell.fg != cur_fg || cell.modifier != cur_mod {
                    push_sgr(&mut self.out, cur_fg, cur_mod, cell.fg, cell.modifier);
                    cur_fg = cell.fg;
                    cur_mod = cell.modifier;
                }
                self.out.extend_from_slice(cell.sym.as_str().as_bytes());
                // Only assume terminal cursor advance for single-byte ASCII; after wide or multi-codepoint glyphs
                // (e.g. VS16 emoji on older xterm), emit explicit CUP on the next cell so widths never drift.
                cx =
                    if cell.width == 1 && cell.sym.as_str().len() == 1 { Some((x.saturating_add(1), y)) } else { None };
            }
            if dirty >= 4 {
                if cx != Some((end_x, y)) {
                    push_cup(&mut self.out, end_x, y);
                }
                if cur_fg != Color::Reset || cur_mod != Modifier::EMPTY {
                    self.out.extend_from_slice(b"\x1b[0m");
                    cur_fg = Color::Reset;
                    cur_mod = Modifier::EMPTY;
                }
                self.out.extend_from_slice(b"\x1b[K");
                cx = None;
            }
        }
        if cur_fg != Color::Reset || cur_mod != Modifier::EMPTY {
            self.out.extend_from_slice(b"\x1b[0m");
        }
        if self.out.len() == body_start {
            self.out.clear();
        } else {
            self.out.extend_from_slice(b"\x1b[?2026l");
        }
        std::mem::swap(&mut self.curr, &mut self.prev);
        self.full_repaint = false;
    }

    #[cfg(test)]
    pub fn diff_frame(&mut self, f: impl FnOnce(&mut Frame<'_>)) -> Vec<u8> {
        self.curr.reset();
        let mut frame = Frame { buf: &mut self.curr };
        f(&mut frame);
        self.render_diff();
        self.out.clone()
    }
}

#[inline]
fn push_u16(out: &mut Vec<u8>, mut n: u16) {
    let mut buf = [0u8; 5];
    let mut i = 5;
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(crate::text::slice_from(&buf, i));
}

#[inline]
fn push_cup(out: &mut Vec<u8>, x: u16, y: u16) {
    out.extend_from_slice(b"\x1b[");
    push_u16(out, y + 1);
    out.push(b';');
    push_u16(out, x + 1);
    out.push(b'H');
}

fn push_sgr(out: &mut Vec<u8>, mut old_fg: Color, mut old_mod: Modifier, new_fg: Color, new_mod: Modifier) {
    // If any modifier bit turned off, emit SGR 0 first so terminals clear all attributes uniformly.
    let turned_off = (old_mod.0 & !new_mod.0) != 0;
    let mut need_sep = false;
    out.extend_from_slice(b"\x1b[");
    if turned_off {
        out.push(b'0');
        old_fg = Color::Reset;
        old_mod = Modifier::EMPTY;
        need_sep = true;
    }
    let added = new_mod.0 & !old_mod.0;
    for (bit, code) in
        [(Modifier::BOLD, b'1'), (Modifier::DIM, b'2'), (Modifier::ITALIC, b'3'), (Modifier::REVERSED, b'7')]
    {
        if added & bit.0 != 0 {
            if need_sep {
                out.push(b';');
            }
            out.push(code);
            need_sep = true;
        }
    }
    if new_fg != old_fg {
        if need_sep {
            out.push(b';');
        }
        match new_fg {
            Color::Reset => out.extend_from_slice(b"39"),
            Color::Ansi(c) => {
                let code = if c < 8 { 30 + u16::from(c) } else { 90 + u16::from((c - 8).min(7)) };
                push_u16(out, code);
            }
            Color::Rgb(r, g, b) => {
                out.extend_from_slice(b"38;2;");
                push_u16(out, u16::from(r));
                out.push(b';');
                push_u16(out, u16::from(g));
                out.push(b';');
                push_u16(out, u16::from(b));
            }
        }
    }
    out.push(b'm');
}

/// Appends a sanitized OSC 0 window-title escape, stripping all control, bidi, and invisible tag characters.
pub fn push_osc0(out: &mut Vec<u8>, title: &str) {
    out.extend_from_slice(b"\x1b]0;");
    for c in title.chars() {
        if crate::text::bad_char(c) {
            out.push(b' ');
        } else {
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
    }
    out.push(b'\x07');
}

/// Appends a sanitized OSC 7 current-working-directory URI (`file://<host>/<percent-encoded-path>`).
pub fn push_osc7(out: &mut Vec<u8>, host: &str, cwd: &std::path::Path) {
    out.extend_from_slice(b"\x1b]7;file://");
    for &b in host.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_') {
            out.push(b);
        }
    }
    let raw = std::os::unix::ffi::OsStrExt::as_bytes(cwd.as_os_str());
    if !raw.starts_with(b"/") {
        out.push(b'/');
    }
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in raw {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(b);
        } else {
            out.push(b'%');
            out.push(HEX[usize::from(b >> 4)]);
            out.push(HEX[usize::from(b & 0x0f)]);
        }
    }
    out.push(b'\x07');
}

fn local_hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is valid writable storage of length `buf.len()`.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        if let Ok(s) = std::str::from_utf8(crate::text::slice_to(&buf, len)) {
            return s.to_string();
        }
    }
    String::new()
}

/// DEC display modes that `show` turns on (idempotent on resume): alternate screen, hidden cursor, focus reports,
/// mouse reports (click, button drag, RXVT and SGR, no hover), and bracketed paste.
#[cfg(feature = "extras")]
const SHOW_DEC: &[u8] = b"\x1b[?1049h\x1b[?25l\x1b[?1004h\x1b[?1000h\x1b[?1002h\x1b[?1015h\x1b[?1006h\x1b[?2004h";
#[cfg(not(feature = "extras"))]
const SHOW_DEC: &[u8] = b"\x1b[?1049h\x1b[?25l\x1b[?1004h\x1b[?2004h";
/// Kitty keyboard disambiguate + event-type reporting pushed once per active alt-screen session (`CSI > 3 u`), then
/// xterm `modifyOtherKeys` level 2 (`CSI > 4 ; 2 m`): tmux forwards Ctrl-Shift and other extended keys to a pane only
/// when the program asks with `modifyOtherKeys`, and a terminal with the Kitty protocol on keeps using that.
const KITTY_PUSH: &[u8] = b"\x1b[>3u";
const MODIFY_ON: &[u8] = b"\x1b[>4;2m";
#[cfg(test)]
pub(crate) const KEYS_PUSH: &[u8] = b"\x1b[>3u\x1b[>4;2m";
/// Display modes that `show` turns on initially: `SHOW_DEC` followed by `KEYS_PUSH` on the alternate screen so
/// terminals that support it report key repeats distinct from presses.
#[cfg(all(test, feature = "extras"))]
pub(crate) const SHOW: &[u8] =
    b"\x1b[?1049h\x1b[?25l\x1b[?1004h\x1b[?1000h\x1b[?1002h\x1b[?1015h\x1b[?1006h\x1b[?2004h\x1b[>3u\x1b[>4;2m";
#[cfg(all(test, not(feature = "extras")))]
pub(crate) const SHOW: &[u8] = b"\x1b[?1049h\x1b[?25l\x1b[?1004h\x1b[?2004h\x1b[>3u\x1b[>4;2m";
/// Cleanup prefix: CAN ends any escape sequence that a cut write left open, then DEC 2026 synchronized update ends.
const HIDE_HEAD: &[u8] = b"\x18\x1b[?2026l";
/// Turns `modifyOtherKeys` off (`CSI > 4 ; 0 m`) and pops Kitty keyboard mode from the alternate screen stack
/// (`CSI < u`) before leaving the alternate screen.
pub(crate) const KEYS_POP: &[u8] = b"\x1b[>4;0m\x1b[<u";
/// Leaves the alternate screen, resets SGR, and restores the remaining DEC modes.
#[cfg(feature = "extras")]
const HIDE_TAIL: &[u8] =
    b"\x1b[?1049l\x1b[0m\x1b[?2004l\x1b[?1006l\x1b[?1015l\x1b[?1002l\x1b[?1000l\x1b[?1004l\x1b[?25h";
#[cfg(not(feature = "extras"))]
const HIDE_TAIL: &[u8] = b"\x1b[?1049l\x1b[0m\x1b[?2004l\x1b[?1004l\x1b[?25h";
/// Undoes `SHOW`: `HIDE_HEAD` + `KEYS_POP` + `HIDE_TAIL`.
#[cfg(all(test, feature = "extras"))]
pub(crate) const HIDE: &[u8] =
    b"\x18\x1b[?2026l\x1b[>4;0m\x1b[<u\x1b[?1049l\x1b[0m\x1b[?2004l\x1b[?1006l\x1b[?1015l\x1b[?1002l\x1b[?1000l\x1b[?1004l\x1b[?25h";
#[cfg(all(test, not(feature = "extras")))]
pub(crate) const HIDE: &[u8] = b"\x18\x1b[?2026l\x1b[>4;0m\x1b[<u\x1b[?1049l\x1b[0m\x1b[?2004l\x1b[?1004l\x1b[?25h";
/// Pushes and pops the window title (CSI 22;0t and CSI 23;0t).
const TITLE_PUSH: &[u8] = b"\x1b[22;0t";
const TITLE_POP: &[u8] = b"\x1b[23;0t";
/// Longest wait for the terminal to take the cleanup bytes when frn exits or stops.
const HIDE_LIMIT: Duration = Duration::from_millis(250);
/// Longest wait for the terminal to take screen bytes outside a frame, such as an OSC 52 copy.
const SEND_LIMIT: Duration = Duration::from_secs(2);

/// Pushes the title once, turns the idempotent DEC display modes on, and pushes Kitty keyboard mode only if not
/// already active (`modes.kitty_kbd`), all under one hold of the writer so resume (`SIGCONT` while running) never
/// double-pushes the keyboard stack and cleanup cannot race with mode flags.
fn show() -> io::Result<()> {
    let mut out = terminal::screen(None, crate::input::interrupting, true)?;
    if !out.modes.titled {
        out.write(TITLE_PUSH)?;
        out.modes.titled = true;
    }
    out.modes.shown = true;
    out.write(SHOW_DEC)?;
    if !out.modes.kitty_kbd {
        out.write(KITTY_PUSH)?;
        // A cut during the following, idempotent request still owes this pop.
        out.modes.kitty_kbd = true;
    }
    out.write(MODIFY_ON)
}

/// Takes the terminal: opens it, reads its size and sets raw mode. The display modes go out with the first frame.
pub fn enter() -> io::Result<LiveBackend> {
    terminal::open()?;
    // A terminal with no usable size fails before raw mode, so nothing needs restoring.
    let (w, h) = terminal::size()?;
    terminal::enable_raw_mode()?;
    Ok(LiveBackend::new(w, h))
}

/// The terminal of frn, for the keys.
pub fn tty_fd() -> io::Result<i32> {
    terminal::fd()
}

/// True when frn does not know that it owns its terminal, so it must wait for the foreground.
pub fn background() -> bool {
    terminal::background()
}

/// One look at the owner of the terminal: true when frn owns it, false when another job owns it, and None when frn
/// cannot tell, as on a terminal that hung up.
pub fn owner() -> Option<bool> {
    terminal::fd().and_then(terminal::foreground).ok()
}

/// Screen bytes outside a frame, such as an OSC 52 copy. The write gives up after `SEND_LIMIT` or at a signal.
pub fn send(bytes: &[u8]) -> io::Result<()> {
    terminal::screen(Some(crate::slow::deadline(SEND_LIMIT)), crate::input::interrupting, false)?.write(bytes)
}

/// For the panic hook: no screen bytes go out after this, raw mode does not come back, and a frame write that waits
/// gives up.
pub fn close() {
    terminal::close();
}

/// Puts the terminal back. The attributes go first, so a terminal that does not take the cleanup bytes cannot leave
/// the shell raw. Then the display modes that `show` may have set are undone, with a bounded write. Returns the first
/// error. A cleanup that fails stays recorded, so a later call tries again, and after a full cleanup a second call
/// does nothing.
pub fn leave() -> io::Result<()> {
    let raw = terminal::disable_raw_mode();
    let display = hide();
    raw.and(display)
}

/// Undoes the display modes and pops the title before `HIDE_LIMIT`, under the writer lock, so a second
/// cleanup finds the modes off and pops nothing. With no mode on, the write still sends the CAN that a cut
/// write is owed, so the next bytes of the shell cannot end a cut escape sequence. A frn that does not own the
/// terminal, or cannot tell, writes nothing there and keeps the modes, so a later cleanup can still undo them. If a
/// cleanup is owed, that is an error, so the exit does not take it as done.
fn hide() -> io::Result<()> {
    let Ok(fd) = terminal::fd() else { return Ok(()) };
    let failed = |e: io::Error| io::Error::new(e.kind(), format!("the terminal did not take the display cleanup: {e}"));
    let mut out = terminal::cleanup(crate::slow::deadline(HIDE_LIMIT)).map_err(failed)?;
    if !terminal::foreground(fd).unwrap_or(false) {
        if out.modes.shown || out.modes.titled || out.modes.kitty_kbd || terminal::cut_owed() {
            return Err(io::Error::other("another job owns the terminal, so frn did not undo its display modes"));
        }
        return Ok(());
    }
    // Keep the panic path allocation-free on success. Record each completed pop before the next fallible write.
    if out.modes.shown {
        out.write(HIDE_HEAD).map_err(failed)?;
    }
    if out.modes.kitty_kbd {
        out.write(KEYS_POP).map_err(failed)?;
        out.modes.kitty_kbd = false;
    }
    if out.modes.shown {
        out.write(HIDE_TAIL).map_err(failed)?;
        out.modes.shown = false;
    }
    if out.modes.titled {
        out.write(TITLE_POP).map_err(failed)?;
        out.modes.titled = false;
    } else if terminal::cut_owed() {
        out.write(&[]).map_err(failed)?;
    }
    Ok(())
}

#[cfg(test)]
pub struct TestBackend {
    buf: Buffer,
}

#[cfg(test)]
impl TestBackend {
    pub fn new(w: u16, h: u16) -> Self {
        Self { buf: Buffer::empty(Rect::new(0, 0, w, h)) }
    }

    pub fn buffer(&self) -> &Buffer {
        &self.buf
    }
}

#[cfg(test)]
pub struct Terminal<B> {
    backend: B,
}

#[cfg(test)]
impl Terminal<TestBackend> {
    pub fn new(backend: TestBackend) -> io::Result<Self> {
        Ok(Self { backend })
    }

    pub fn backend(&self) -> &TestBackend {
        &self.backend
    }

    pub fn draw(&mut self, f: impl FnOnce(&mut Frame<'_>)) -> io::Result<()> {
        self.backend.buf.reset();
        let mut frame = Frame { buf: &mut self.backend.buf };
        f(&mut frame);
        Ok(())
    }
}

#[cfg(test)]
mod buffer_tests {
    use super::*;

    #[test]
    fn put_spaces_clears_left_and_right_wide_overlaps() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 1));
        let fg_col = Color::Rgb(10, 200, 30);
        let st = Style::new().fg(fg_col);
        // Place three 2-column CJK glyphs at x=0..2, 2..4, 4..6.
        assert_eq!(buf.put_str(0, 0, 10, "中文测试", Style::default()), 8);
        // Overwrite columns 1..5: cuts the right half of '中' (x=0..2), swallows '文' (x=2..4), and cuts the left half
        // of '测' (x=4..6), leaving '试' at x=6..8 untouched.
        assert_eq!(buf.put_spaces(1, 0, 10, 4, st), 5);
        assert_eq!(buf[(0, 0)], Cell::EMPTY, "leading half of left-overlapped wide glyph cleared");
        for x in 1..5 {
            assert_eq!(buf[(x, 0)].symbol(), " ");
            assert_eq!(buf[(x, 0)].fg, fg_col);
            assert!(!buf[(x, 0)].skip);
        }
        assert_eq!(buf[(5, 0)], Cell::EMPTY, "trailing continuation of right-overlapped wide glyph cleared");
        assert_eq!(buf[(6, 0)].symbol(), "试");
        assert!(buf[(7, 0)].skip);
    }

    #[test]
    fn clipped_ascii_runs_match_individual_writes_over_wide_cells() {
        let style = Style::new().fg(Color::Rgb(10, 200, 30));
        let ascii: String = (0..=127u8).map(char::from).collect();
        for x in 0..=11 {
            for limit in 0..=12 {
                let mut run = Buffer::empty(Rect::new(0, 0, 10, 2));
                let mut single = Buffer::empty(run.area);
                for piece in ascii.as_bytes().chunks(9) {
                    for buf in [&mut run, &mut single] {
                        buf.put_str(0, 0, 10, "中文测试中", Style::default());
                    }
                    let mut at = x;
                    for &b in piece {
                        if at >= limit.min(10) {
                            break;
                        }
                        single.put_ascii(at, 0, b, style);
                        at += 1;
                    }
                    assert_eq!(run.put_str(x, 0, limit, std::str::from_utf8(piece).unwrap(), style), at);
                    assert_eq!(run.cells, single.cells);
                }
            }
        }
    }

    #[test]
    fn clearing_a_frame_includes_gaps_and_the_last_wide_glyph_after_a_shorter_write() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 12, 3));
        let style = Style::new().fg(Color::Ansi(1));
        buf.put_str(10, 2, 12, "界", style);
        buf.put_line_num(0, 2, 12, 3, 1, style);
        buf.put_spaces(6, 0, 12, 4, style);
        buf.reset();
        assert!(buf.cells.iter().all(|c| *c == Cell::EMPTY));
        buf.put_ascii(11, 2, b'x', style);
        buf.resize(Rect::new(0, 0, 2, 3));
        buf.reset();
        assert!(buf.cells.iter().all(|c| *c == Cell::EMPTY));
    }

    #[test]
    fn a_wide_glyph_cannot_wrap_the_column_counter() {
        let max = u16::MAX;
        let mut buf = Buffer::empty(Rect::new(0, 0, max, 2));
        let style = Style::new();
        assert_eq!(buf.put_cluster(max, 0, max, "x", 1, style), max);
        assert_eq!(buf.put_cluster(max - 1, 0, max, "界", 2, style), max - 1);
        assert_eq!(buf.put_str(max - 1, 0, max, "界", style), max - 1);
        assert_eq!(buf[(max - 1, 0)], Cell::EMPTY);
        assert_eq!(buf[(0, 1)], Cell::EMPTY);
        assert_eq!(buf.put_str(max - 2, 0, max, "界", style), max);
        assert!(buf[(max - 1, 0)].skip);
    }
}
