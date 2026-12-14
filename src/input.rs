//! Bounded streaming VT input parser and Unix `poll(2)` event multiplexer.
//! Caps bracketed paste accumulation at `MAX_BYTES` (draining oversized pastes in O(1) memory and resynchronizing on
//! `ESC [ 201 ~`), parses CSI u (e.g. foot's `Shift-Return`), modifyOtherKeys, SGR/X10 mouse, and focus events, and
//! multiplexes TTY input, Linux `inotify`, and `SIGTERM`/`SIGWINCH` signals in a single `poll(2)` call.

use crate::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent};
#[cfg(feature = "extras")]
use crate::event::{MouseButton, MouseEventKind};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Upper bound on non-paste escape sequences so malformed terminal output cannot grow memory.
const MAX_SEQ_BYTES: usize = 256;
/// Disambiguation window for a bare Escape byte versus an Alt-prefixed or split escape sequence.
const ESC_WAIT: Duration = Duration::from_millis(25);

#[cfg(test)]
mod compatibility_tests;

/// What the read of `look_ahead` gave.
enum Ahead {
    /// The next byte, which the poll saw before the end of the wait (`unix_io::Ready::Within`).
    Within(u8),
    /// The next byte, which the poll saw with the end of the wait, so it can have come after that end.
    Late(u8),
    /// The wait ended with no byte.
    Over,
    /// No byte, as job control came first or the read gave none.
    Nothing,
    /// Another job took the terminal.
    Lost,
}

/// A chunk can end with the start of an Escape sequence after keys that the main loop runs first, and the rest of the
/// start can come while they run. So frn first reads the next bytes one at a time, until the start is settled, as a
/// sequence, an Alt chord or an Escape, and at most until the Escape wait of that start ends. A string introducer, such
/// as `ESC ]`, that comes within that wait gets its own wait. So the bytes of a reply whose next byte comes within the
/// wait of the introducer wait in `Held` for its BEL or ST, and typing that comes after that wait follows the Alt chord
///. Later bytes stay in the kernel for the next read. So the keys wait at most two Escape
/// waits, also while a terminal keeps sending. `read(due)` polls for the next byte with a kernel timer
/// that ends at `due` (`unix_io::key_ready`). A byte
/// that the poll saw before the end continues the start, also when this thread runs again only after the wait: frn
/// feeds it at a time within the wait. A byte that the poll saw with the end can have come after it, so
/// a pause of this thread before or in the poll cannot make a later key part of the start. After a
/// lone Escape that byte is a key of its own. After an introducer the parser holds it until it can tell a reply from
/// typing (`State::Held`). A lone Escape whose wait ended takes no look. An introducer always takes one, so a byte that
/// is there then is held, and not typed after an Alt chord. A new lone Escape that a byte makes gets its wait again
/// after the keys ran (`resume_wait`). Gives true when another job took the terminal.
fn look_ahead(
    parser: &mut VtParser,
    now: impl Fn() -> Instant,
    mut read: impl FnMut(Instant) -> std::io::Result<Ahead>,
) -> std::io::Result<bool> {
    if !parser.has_queued() {
        return Ok(false);
    }
    let Some(first) = parser.start_deadline() else { return Ok(false) };
    while let Some(own) = parser.start_deadline() {
        // Only a string introducer has a later end than the first wait: it came within that wait.
        let intro = parser.string_wait().is_some();
        let due = if intro { own } else { first };
        if !intro && now() >= due {
            break;
        }
        match read(due)? {
            Ahead::Within(b) => parser.feed_seen(&[b], now(), Some(due)),
            Ahead::Late(b) => {
                parser.feed(&[b], now().max(due));
                break;
            }
            Ahead::Over => {
                parser.flush_esc(now().max(due));
                break;
            }
            Ahead::Nothing => break,
            Ahead::Lost => return Ok(true),
        }
    }
    Ok(false)
}

#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "extras"), allow(dead_code))]
pub enum InputEvent {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    PasteTooLarge,
    /// Number of key and mouse events dropped because they arrived after a paste end marker in the same `feed()` call.
    PasteKeysIgnored(usize),
    FocusGained,
    FocusLost,
    Resize,
}

enum State {
    Normal {
        buf: Vec<u8>,
        esc_since: Option<Instant>,
    },
    /// Inside a bracketed paste. Keep a possible terminator separate from the payload.
    /// On overflow, release the data and keep looking for the same terminator.
    Paste {
        data: Option<Vec<u8>>,
        matched: usize,
    },
    /// An OSC/DCS/APC/PM introducer (`ESC ]`, `ESC P`, `ESC _` or `ESC ^`) with no body byte yet.
    ///
    /// The introducers double as legacy Alt-], Alt-P, Alt-_ and Alt-^, so one expires after `ESC_WAIT` as its Alt
    /// chord. A byte after it that can start a reply (`may_start_reply`) goes on in `Held`, and another byte gives the
    /// chord and that byte at once. Separate keys that frn reads together while it is busy, such as `Esc`, `]` and
    /// `1`, can look like a string, so frn drops bytes only at the BEL or ST of a reply.
    Intro {
        intro: u8,
        /// Arrival time of the introducer.
        last: Instant,
    },
    /// An introducer and the bytes after it, while frn cannot tell a terminal reply from typing. A
    /// BEL or an ST after them shows a reply, which frn drops. Any other control byte, an Escape sequence, more than
    /// `MAX_SEQ_BYTES` bytes, or an Escape wait with no byte shows typing: frn gives the Alt chord of the introducer
    /// and then the bytes as keys, in order.
    Held {
        intro: u8,
        bytes: Vec<u8>,
        saw_esc: bool,
        /// When frn fed the latest byte.
        last: Instant,
    },
    /// Discarding an overlong CSI through its final byte; `ESC` resynchronizes.
    CsiSkip,
}

const PASTE_END: &[u8] = b"\x1b[201~";

fn append_paste(data: &mut Option<Vec<u8>>, bytes: &[u8], max: usize) {
    if let Some(out) = data {
        if bytes.len() > max - out.len() {
            *data = None;
        } else {
            out.extend_from_slice(bytes);
        }
    }
}

impl State {
    fn normal() -> Self {
        State::Normal { buf: Vec::with_capacity(32), esc_since: None }
    }

    /// Normal state holding a pending `ESC`, used when `ESC` interrupts a skipped sequence.
    fn pending_esc(now: Instant) -> Self {
        State::Normal { buf: vec![0x1b], esc_since: Some(now) }
    }
}

pub struct VtParser {
    max_paste: usize,
    state: State,
    queue: VecDeque<InputEvent>,
    /// The start of an Escape sequence came behind keys in the queue. Its wait starts again once, when those keys
    /// have run (`resume_wait`).
    behind: bool,
}

impl VtParser {
    pub fn new(max_paste: usize) -> Self {
        Self { max_paste, state: State::normal(), queue: VecDeque::new(), behind: false }
    }

    pub fn next_event(&mut self) -> Option<InputEvent> {
        self.queue.pop_front()
    }

    pub fn has_queued(&self) -> bool {
        !self.queue.is_empty()
    }

    /// When a lone `ESC` or an ambiguous string introducer expires.
    fn start_deadline(&self) -> Option<Instant> {
        let since = match &self.state {
            State::Normal { buf, esc_since: Some(since) } if buf.as_slice() == [0x1b] => *since,
            _ => self.string_wait()?.0,
        };
        Some(since + ESC_WAIT)
    }

    /// When a lone `ESC`, an ambiguous string introducer or a held run (`State::Held`) expires.
    pub fn esc_deadline(&self) -> Option<Instant> {
        match &self.state {
            State::Held { last, .. } => Some(*last + ESC_WAIT),
            _ => self.start_deadline(),
        }
    }

    /// Remaining time before a lone `ESC` or an ambiguous string introducer expires.
    #[cfg(test)]
    pub fn esc_timeout(&self, now: Instant) -> Option<Duration> {
        self.esc_deadline().map(|due| due.saturating_duration_since(now))
    }

    /// Emits a lone pending `ESC` byte, the Alt chord of an expired string introducer, or the keys of a held run whose
    /// wait ended.
    pub fn flush_esc(&mut self, now: Instant) -> bool {
        if let State::Normal { buf, esc_since } = &mut self.state
            && buf.as_slice() == [0x1b]
            && esc_since.is_some_and(|t| now.saturating_duration_since(t) >= ESC_WAIT)
        {
            buf.clear();
            *esc_since = None;
            self.queue.push_back(InputEvent::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
            return true;
        }
        if let State::Held { last, .. } = &self.state
            && now.saturating_duration_since(*last) >= ESC_WAIT
        {
            self.replay(now);
            return true;
        }
        self.expire_string(now)
    }

    /// Feeds bytes that frn read at `now`, after a poll that saw the first of them before the end `due` of the wait
    /// that the parser held then. That byte continues the start or the held run, also when `now` is
    /// after that end. The rest can have come later, so they get `now`. With no `due`, as `feed`.
    pub fn feed_seen(&mut self, bytes: &[u8], now: Instant, due: Option<Instant>) {
        let _ = self.feed_seen_paste(bytes, now, due);
    }

    /// As `feed_seen`, and returns true when a bracketed paste ended during the fed bytes.
    pub(crate) fn feed_seen_paste(&mut self, bytes: &[u8], now: Instant, due: Option<Instant>) -> bool {
        match (bytes.split_first(), due) {
            (Some((&first, rest)), Some(due)) => {
                let a = self.feed_inner(&[first], now.min(due - Duration::from_nanos(1)), false).0;
                let b = if rest.is_empty() { false } else { self.feed_inner(rest, now, false).0 };
                a || b
            }
            _ => self.feed_inner(bytes, now, false).0,
        }
    }

    pub fn feed(&mut self, bytes: &[u8], now: Instant) {
        let _ = self.feed_inner(bytes, now, false);
    }

    /// Feeds trailing bytes from a tainted post-paste burst, dropping key and mouse events while keeping the rest
    /// and returning how many keys were dropped.
    pub(crate) fn feed_tainted(&mut self, bytes: &[u8], now: Instant) -> usize {
        self.feed_inner(bytes, now, true).1
    }

    /// Discards an incomplete Escape/introducer/held/CSI-skip sequence left behind by a tainted post-paste tail so it
    /// cannot later expire into an Esc/Alt chord or swallow subsequent genuine keys such as `Ctrl-Q`.
    pub(crate) fn discard_pending_esc(&mut self) -> bool {
        let pending = matches!(&self.state, State::Normal { buf, .. } if !buf.is_empty())
            || matches!(&self.state, State::Intro { .. } | State::Held { .. } | State::CsiSkip);
        if pending {
            self.state = State::normal();
            self.behind = false;
        }
        pending
    }

    /// Appends or coalesces a `PasteKeysIgnored` notice at the back of the event queue.
    pub(crate) fn push_paste_ignored(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        if let Some(InputEvent::PasteKeysIgnored(prev)) = self.queue.back_mut() {
            *prev = prev.saturating_add(count);
        } else {
            self.queue.push_back(InputEvent::PasteKeysIgnored(count));
        }
    }

    fn feed_inner(&mut self, bytes: &[u8], now: Instant, tainted: bool) -> (bool, usize) {
        // An introducer whose wait ended holds the bytes that frn cannot date within that wait, as they can be a
        // reply or typing. It starts its wait again, so its first byte meets the first-byte check of
        // the `Intro` arm, as a byte that comes within the wait does.
        let tainted_start = self.queue.len();
        if !bytes.is_empty()
            && let Some((since, intro)) = self.string_wait()
            && now.saturating_duration_since(since) >= ESC_WAIT
        {
            self.state = State::Intro { intro, last: now };
        }
        // Resolve an expired Escape or introducer before later bytes are interpreted as its chord or body
        self.flush_esc(now);
        let start = if tainted { tainted_start } else { self.queue.len() };
        let mut rest = bytes;
        while let Some((&b, tail)) = rest.split_first() {
            if let State::Paste { data, matched: 0 } = &mut self.state
                && b != PASTE_END[0]
            {
                // Everything up to the next Escape is paste data, even across input reads.
                let n = crate::simd::find_byte(rest, PASTE_END[0]).unwrap_or(rest.len());
                let (plain, next) = rest.split_at(n);
                append_paste(data, plain, self.max_paste);
                rest = next;
            } else {
                self.push_byte(b, now);
                rest = tail;
            }
        }
        let saw_paste =
            self.queue.iter().skip(start).position(|e| matches!(e, InputEvent::Paste(_) | InputEvent::PasteTooLarge));
        let mut dropped = 0usize;
        if tainted {
            dropped = self.drop_tainted_from(start);
        } else if let Some(rel) = saw_paste {
            // Defend against bracketed-paste end-marker injection: if a paste ended during this `feed()`
            // call, drop every Key and Mouse event queued after it by the same call while preserving Paste/Focus/Resize.
            let n = self.drop_tainted_from(start + rel + 1);
            self.push_paste_ignored(n);
        }
        self.behind = self.has_queued() && self.esc_deadline().is_some();
        (saw_paste.is_some(), dropped)
    }

    #[inline(never)]
    fn drop_tainted_from(&mut self, from: usize) -> usize {
        let mut seen = 0;
        let len = self.queue.len();
        self.queue.retain(|ev| {
            seen += 1;
            seen <= from || !matches!(ev, InputEvent::Key(_) | InputEvent::Mouse(_))
        });
        len - self.queue.len()
    }

    /// Starts the Escape wait again for a lone Escape that came behind keys, once those keys have run. frn reads no
    /// byte while the main loop runs keys, so the rest of the start can wait in the kernel then, and the time of a
    /// later read does not show when it came. The wait starts again only once for each start, so a bare Escape there is
    /// due at most `ESC_WAIT` after the keys before it ran. A string introducer does not get its wait
    /// again: typing after its wait would else wait in `Held` as a possible reply. The look-ahead reads the next byte of
    /// a reply within the wait. A held run gets its wait again
    /// too, as the rest of a reply can come while the keys run.
    pub fn resume_wait(&mut self, now: Instant) {
        if !self.behind || self.has_queued() {
            return;
        }
        self.behind = false;
        match &mut self.state {
            State::Normal { buf, esc_since: Some(since) } if buf.as_slice() == [0x1b] => *since = now,
            State::Held { last, .. } => *last = now,
            _ => {}
        }
    }

    /// A pending introducer and the start of its disambiguation window.
    fn string_wait(&self) -> Option<(Instant, u8)> {
        match self.state {
            State::Intro { intro, last } => Some((last, intro)),
            _ => None,
        }
    }

    /// Expires a pending introducer as its Alt chord.
    fn expire_string(&mut self, now: Instant) -> bool {
        match self.string_wait() {
            Some((since, intro)) if now.saturating_duration_since(since) >= ESC_WAIT => {
                self.state = State::normal();
                self.push_single(&[intro], KeyModifiers::ALT);
                true
            }
            _ => false,
        }
    }

    /// Gives the Alt chord of a held introducer and then the held bytes as keys, in order.
    fn replay(&mut self, now: Instant) {
        if !matches!(self.state, State::Held { .. }) {
            return;
        }
        if let State::Held { intro, bytes, .. } = std::mem::replace(&mut self.state, State::normal()) {
            self.push_single(&[intro], KeyModifiers::ALT);
            for b in bytes {
                self.push_byte(b, now);
            }
        }
    }

    fn push_single(&mut self, bytes: &[u8], extra: KeyModifiers) {
        if let ParseAction::Emit(ev) = parse_single(bytes, extra) {
            self.queue.push_back(ev);
        }
    }

    fn push_byte(&mut self, b: u8, now: Instant) {
        match &mut self.state {
            State::Paste { data, matched } => {
                if b == PASTE_END[*matched] {
                    *matched += 1;
                    if *matched == PASTE_END.len() {
                        let text = data.take().and_then(|v| decode_paste(v, self.max_paste));
                        self.state = State::normal();
                        self.queue.push_back(text.map_or(InputEvent::PasteTooLarge, InputEvent::Paste));
                    }
                } else {
                    // The only Escape in the marker is its first byte. A mismatch
                    // releases the whole prefix, and this byte can start a new one.
                    append_paste(data, &PASTE_END[..*matched], self.max_paste);
                    *matched = usize::from(b == PASTE_END[0]);
                    if *matched == 0 {
                        append_paste(data, &[b], self.max_paste);
                    }
                }
            }
            State::CsiSkip => {
                if b == 0x1b {
                    self.state = State::pending_esc(now);
                } else if (0x40..=0x7e).contains(&b) {
                    self.state = State::normal();
                }
            }
            State::Intro { intro, .. } => {
                // When the first byte cannot start a reply, handle the chord and the byte immediately.
                let intro = *intro;
                self.state = State::Held { intro, bytes: Vec::new(), saw_esc: false, last: now };
                if !may_start_reply(intro, b) {
                    self.replay(now);
                }
                self.push_byte(b, now);
            }
            State::Held { bytes, saw_esc, last, .. } => {
                *last = now;
                if b == 0x07 || (*saw_esc && b == b'\\') {
                    // BEL or ST ends a terminal reply, which frn drops.
                    self.state = State::normal();
                } else if *saw_esc || (b < 0x20 && b != 0x1b) || b == 0x7f || bytes.len() >= MAX_SEQ_BYTES {
                    // Another control byte, an Escape sequence or a long run is typing.
                    self.replay(now);
                    self.push_byte(b, now);
                } else {
                    *saw_esc = b == 0x1b;
                    bytes.push(b);
                }
            }
            State::Normal { buf, esc_since } => {
                if buf.is_empty() && b == 0x1b {
                    buf.push(b);
                    *esc_since = Some(now);
                    return;
                }
                if buf.len() >= MAX_SEQ_BYTES {
                    // Discard an overlong CSI through its final byte rather than typing its tail as text.
                    let csi = buf.starts_with(b"\x1b[");
                    buf.clear();
                    *esc_since = None;
                    if csi {
                        self.state = State::CsiSkip;
                        self.push_byte(b, now);
                    }
                    return;
                }
                buf.push(b);
                let action = parse_normal(buf);
                match action {
                    ParseAction::More => {}
                    ParseAction::StartPaste => {
                        self.state = State::Paste { data: Some(Vec::new()), matched: 0 };
                    }
                    ParseAction::SkipString => {
                        // `b` is the introducer of `ESC ]`, `ESC P`, `ESC _` or `ESC ^`.
                        self.state = State::Intro { intro: b, last: now };
                    }
                    ParseAction::Emit(ev) => {
                        buf.clear();
                        *esc_since = None;
                        self.queue.push_back(ev);
                    }
                    ParseAction::EmitEscKeepEsc => {
                        buf.clear();
                        buf.push(0x1b);
                        *esc_since = Some(now);
                        self.queue.push_back(InputEvent::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
                    }
                    ParseAction::Drop => {
                        buf.clear();
                        *esc_since = None;
                    }
                    ParseAction::Retry => {
                        buf.clear();
                        *esc_since = None;
                        self.push_byte(b, now);
                    }
                }
            }
        }
    }
}

/// True when `b` is one of the first bytes that frn knows for the body of a terminal reply after the introducer
/// `intro`: a number (OSC colours and clipboard, DCS DECRQSS and XTGETTCAP), `>` or `!` (DCS XTVERSION and DA3) or
/// `G` (APC kitty graphics). PM has no reply, and no reply has an empty body, so a BEL (also a legacy `Ctrl-G`) or an
/// `Esc` right after the introducer is typing. Other replies, such as a title
/// report (`OSC l`) or a kitty remote-control answer (`DCS @kitty-cmd`), become keys.
fn may_start_reply(intro: u8, b: u8) -> bool {
    match intro {
        b']' => b.is_ascii_digit(),
        b'P' => b.is_ascii_digit() || b == b'>' || b == b'!',
        b'_' => b == b'G',
        _ => false,
    }
}

enum ParseAction {
    More,
    StartPaste,
    SkipString,
    Emit(InputEvent),
    EmitEscKeepEsc,
    Drop,
    /// Discard a malformed UTF-8 prefix and re-parse its interrupting (last) byte once from a clean state.
    Retry,
}

/// Lossily decodes a paste like `String::from_utf8_lossy` (one U+FFFD per invalid chunk), rejecting it as soon as the
/// decoded length would exceed `max` without allocating the converted text, then allocating exactly once.
pub(crate) fn decode_paste(raw: Vec<u8>, max: usize) -> Option<String> {
    if raw.len() > max {
        return None;
    }
    let raw = match String::from_utf8(raw) {
        Ok(text) => return Some(text),
        Err(e) => e.into_bytes(),
    };
    let replacement = char::REPLACEMENT_CHARACTER.len_utf8();
    let mut len = 0usize;
    for chunk in raw.utf8_chunks() {
        len = len.checked_add(chunk.valid().len() + if chunk.invalid().is_empty() { 0 } else { replacement })?;
        if len > max {
            return None;
        }
    }
    let mut text = String::with_capacity(len);
    for chunk in raw.utf8_chunks() {
        text.push_str(chunk.valid());
        if !chunk.invalid().is_empty() {
            text.push(char::REPLACEMENT_CHARACTER);
        }
    }
    Some(text)
}

/// Final bytes shared by SS3 and CSI cursor and function keys. CSI R
/// has a separate, stricter check because it can be a cursor report.
fn cursor_or_function(b: u8) -> Option<KeyCode> {
    Some(match b {
        b'P'..=b'S' => KeyCode::F(b - b'P' + 1),
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        _ => return None,
    })
}

#[inline(never)]
fn parse_normal(buf: &[u8]) -> ParseAction {
    match buf {
        [0x1b] | [0x1b, b'O'] => ParseAction::More,
        [0x1b, b'[', ..] => parse_csi(buf),
        [0x1b, b'O', last, ..] => match cursor_or_function(*last) {
            Some(code) => ParseAction::Emit(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))),
            None => ParseAction::Drop,
        },
        [0x1b, b']' | b'P' | b'_' | b'^', ..] => ParseAction::SkipString,
        [0x1b, 0x1b, ..] => ParseAction::EmitEscKeepEsc,
        [0x1b, 0x7f | 0x08, ..] => {
            ParseAction::Emit(InputEvent::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT)))
        }
        [0x1b, rest @ ..] => parse_single(rest, KeyModifiers::ALT),
        _ => parse_single(buf, KeyModifiers::NONE),
    }
}

fn parse_single(slice: &[u8], extra: KeyModifiers) -> ParseAction {
    let b = slice[0];
    if b < 0x80 {
        let (code, mods) = match b {
            0x00 => (KeyCode::Char(' '), KeyModifiers::CONTROL),
            0x08 => (KeyCode::Char('h'), KeyModifiers::CONTROL),
            0x09 => (KeyCode::Tab, KeyModifiers::NONE),
            0x0a | 0x0d => (KeyCode::Enter, KeyModifiers::NONE),
            0x7f => (KeyCode::Backspace, KeyModifiers::NONE),
            0x01..=0x1a => (KeyCode::Char((b - 1 + b'a') as char), KeyModifiers::CONTROL),
            0x20..=0x7e => (KeyCode::Char(b as char), KeyModifiers::NONE),
            _ => return ParseAction::Drop,
        };
        return ParseAction::Emit(InputEvent::Key(KeyEvent::new(code, mods | extra)));
    }
    let need = match b {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return ParseAction::Drop,
    };
    // A non-continuation byte ends a malformed prefix: discard the prefix and let the caller retry that byte.
    if slice.len() > 1 && (slice[slice.len() - 1] & 0xC0) != 0x80 {
        return ParseAction::Retry;
    }
    if slice.len() < need {
        return ParseAction::More;
    }
    match std::str::from_utf8(slice) {
        Ok(s) => match s.chars().next() {
            Some(c) => ParseAction::Emit(InputEvent::Key(KeyEvent::new(KeyCode::Char(c), extra))),
            None => ParseAction::Drop,
        },
        Err(_) => ParseAction::Drop,
    }
}

#[inline]
fn parse_csi(buf: &[u8]) -> ParseAction {
    if buf.len() < 3 {
        return ParseAction::More;
    }
    // Linux console F1-F5 send `ESC [ [ A..E`; the second `[` is not a final byte here.
    if buf[2] == b'[' {
        return match buf.get(3) {
            None => ParseAction::More,
            Some(&c) if (b'A'..=b'E').contains(&c) => {
                ParseAction::Emit(InputEvent::Key(KeyEvent::new(KeyCode::F(c - b'A' + 1), KeyModifiers::NONE)))
            }
            Some(_) => ParseAction::Drop,
        };
    }
    // X10 legacy mouse: ESC [ M <cb> <cx> <cy> (6 bytes total).
    if buf[2] == b'M' {
        if buf.len() < 6 {
            return ParseAction::More;
        }
        #[cfg(feature = "extras")]
        return parse_x10_mouse(buf[3], buf[4], buf[5]).map_or(ParseAction::Drop, ParseAction::Emit);
        #[cfg(not(feature = "extras"))]
        return ParseAction::Drop;
    }
    let last = buf[buf.len() - 1];
    if !(0x40..=0x7e).contains(&last) {
        return ParseAction::More;
    }
    if buf == b"\x1b[200~" {
        return ParseAction::StartPaste;
    }
    if buf == b"\x1b[I" {
        return ParseAction::Emit(InputEvent::FocusGained);
    }
    if buf == b"\x1b[O" {
        return ParseAction::Emit(InputEvent::FocusLost);
    }
    if buf == b"\x1b[Z" {
        return ParseAction::Emit(InputEvent::Key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)));
    }
    if buf[2] == b'<' && matches!(last, b'M' | b'm') {
        #[cfg(feature = "extras")]
        return parse_sgr_mouse(&buf[3..buf.len() - 1], last == b'm').map_or(ParseAction::Drop, ParseAction::Emit);
        #[cfg(not(feature = "extras"))]
        return ParseAction::Drop;
    }
    let Ok(body) = std::str::from_utf8(&buf[2..buf.len() - 1]) else { return ParseAction::Drop };
    match last {
        b'u' => parse_csi_u(body).map_or(ParseAction::Drop, ParseAction::Emit),
        b'~' => parse_csi_tilde(body).map_or(ParseAction::Drop, ParseAction::Emit),
        b'R' => {
            // `ESC [ <row>; <col> R` is a cursor position report (CPR). Only `1;<mod>` (modified xterm F3, or
            // kitty `1;<mod>:<kind>`) decodes as F3; unmodified F3 arrives as SS3 `ESC O R`.
            let mut parts = body.split(';');
            let (Some("1"), Some(second), None) = (parts.next(), parts.next(), parts.next()) else {
                return ParseAction::Drop;
            };
            let Some((mods, kind)) = parse_strict_mod_kind(second) else {
                return ParseAction::Drop;
            };
            if mods == KeyModifiers::NONE && !second.as_bytes().contains(&b':') {
                return ParseAction::Drop;
            }
            ParseAction::Emit(InputEvent::Key(KeyEvent::new_with_kind(KeyCode::F(3), mods, kind)))
        }
        _ => {
            let Some(code) = cursor_or_function(last) else { return ParseAction::Drop };
            let (mods, kind) = if body.is_empty() {
                (KeyModifiers::NONE, KeyEventKind::Press)
            } else {
                let mut parts = body.split(';');
                let _ = parts.next();
                match parts.next() {
                    None => (KeyModifiers::NONE, KeyEventKind::Press),
                    Some(field) => match parse_mod_kind(field) {
                        Some(mk) => mk,
                        None => return ParseAction::Drop,
                    },
                }
            };
            ParseAction::Emit(InputEvent::Key(KeyEvent::new_with_kind(code, mods, kind)))
        }
    }
}

fn mods_from_mask(mask: u8) -> KeyModifiers {
    let mut mods = KeyModifiers::empty();
    if mask & 1 != 0 {
        mods |= KeyModifiers::SHIFT;
    }
    if mask & 2 != 0 {
        mods |= KeyModifiers::ALT;
    }
    if mask & 4 != 0 {
        mods |= KeyModifiers::CONTROL;
    }
    // Super, Hyper and Meta (8, 16, 32) all count as Super, so such a chord is not plain Alt or Ctrl. Caps
    // Lock and Num Lock (64, 128) are no modifiers.
    if mask & 56 != 0 {
        mods |= KeyModifiers::SUPER;
    }
    mods
}

/// Decodes Kitty/xterm `<mod>[:<kind>]` where `<mod>` is `1..=256` (mask `0..=255`; empty defaults to `1`) and
/// `<kind>` is absent/`1` (Press), `2` (Repeat), or `3` (Release). Rejects out-of-range modifiers and unknown kinds.
fn parse_mod_kind(field: &str) -> Option<(KeyModifiers, KeyEventKind)> {
    if field.is_empty() {
        return Some((KeyModifiers::NONE, KeyEventKind::Press));
    }
    let mut sub = field.split(':');
    let mod_str = sub.next()?;
    let raw_mod =
        if mod_str.is_empty() { 1u16 } else { mod_str.parse::<u16>().ok().filter(|&v| (1..=256).contains(&v))? };
    let kind = match sub.next() {
        None | Some("1") => KeyEventKind::Press,
        Some("2") => KeyEventKind::Repeat,
        Some("3") => KeyEventKind::Release,
        Some(_) => return None,
    };
    if sub.next().is_some() {
        return None;
    }
    Some((mods_from_mask((raw_mod - 1) as u8), kind))
}

/// Strict modifier[:kind] parser for `ESC [ 1; <mod>[:<kind>] R` so malformed fields like `1;:R` are dropped.
fn parse_strict_mod_kind(field: &str) -> Option<(KeyModifiers, KeyEventKind)> {
    let mut sub = field.split(':');
    let raw_mod = sub.next()?.parse::<u16>().ok().filter(|&v| (1..=256).contains(&v))?;
    let kind = match sub.next() {
        None | Some("1") => KeyEventKind::Press,
        Some("2") => KeyEventKind::Repeat,
        Some("3") => KeyEventKind::Release,
        Some(_) => return None,
    };
    if sub.next().is_some() {
        return None;
    }
    Some((mods_from_mask((raw_mod - 1) as u8), kind))
}

fn map_codepoint(cp: u32) -> Option<KeyCode> {
    Some(match cp {
        8 | 127 => KeyCode::Backspace,
        9 => KeyCode::Tab,
        13 | 57414 => KeyCode::Enter,
        27 => KeyCode::Esc,
        57399..=57408 => KeyCode::Char(char::from_u32(b'0' as u32 + (cp - 57399))?),
        57409 => KeyCode::Char('.'),
        57410 => KeyCode::Char('/'),
        57411 => KeyCode::Char('*'),
        57412 => KeyCode::Char('-'),
        57413 => KeyCode::Char('+'),
        57415 => KeyCode::Char('='),
        57416 => KeyCode::Char(','),
        57417 => KeyCode::Left,
        57418 => KeyCode::Right,
        57419 => KeyCode::Up,
        57420 => KeyCode::Down,
        57421 => KeyCode::PageUp,
        57422 => KeyCode::PageDown,
        57423 => KeyCode::Home,
        57424 => KeyCode::End,
        57425 => KeyCode::Insert,
        57426 => KeyCode::Delete,
        // Drop unmapped Kitty PUA functional/modifier keys instead of emitting PUA characters.
        0xE000..=0xF8FF => return None,
        _ => KeyCode::Char(char::from_u32(cp)?),
    })
}

#[inline(never)]
fn parse_csi_u(body: &str) -> Option<InputEvent> {
    let mut parts = body.split(';');
    let code_field = parts.next()?;
    let mut subs = code_field.split(':');
    let primary = subs.next()?.parse::<u32>().ok()?;
    let shifted = subs.next().and_then(|s| s.parse::<u32>().ok());
    let (mods, kind) = parts.next().map_or(Some((KeyModifiers::NONE, KeyEventKind::Press)), parse_mod_kind)?;
    let cp = if mods.contains(KeyModifiers::SHIFT)
        && let Some(sh) = shifted
    {
        sh
    } else {
        primary
    };
    let code = if cp == 9 && mods == KeyModifiers::SHIFT { KeyCode::BackTab } else { map_codepoint(cp)? };
    Some(InputEvent::Key(KeyEvent::new_with_kind(code, mods, kind)))
}

fn parse_csi_tilde(body: &str) -> Option<InputEvent> {
    let mut parts = body.split(';');
    let first = parts.next()?.parse::<u32>().ok()?;
    // xterm modifyOtherKeys: ESC [ 27; <mod>; <codepoint> ~
    if first == 27 {
        let (mods, kind) = parts.next().map_or(Some((KeyModifiers::NONE, KeyEventKind::Press)), parse_mod_kind)?;
        let cp = parts.next()?.parse::<u32>().ok()?;
        return Some(InputEvent::Key(KeyEvent::new_with_kind(map_codepoint(cp)?, mods, kind)));
    }
    let (mods, kind) = parts.next().map_or(Some((KeyModifiers::NONE, KeyEventKind::Press)), parse_mod_kind)?;
    let code = match first {
        1 | 7 => KeyCode::Home,
        2 => KeyCode::Insert,
        3 => KeyCode::Delete,
        4 | 8 => KeyCode::End,
        5 => KeyCode::PageUp,
        6 => KeyCode::PageDown,
        11..=15 => KeyCode::F((first - 10) as u8),
        17..=21 => KeyCode::F((first - 11) as u8),
        23..=24 => KeyCode::F((first - 12) as u8),
        _ => return None,
    };
    Some(InputEvent::Key(KeyEvent::new_with_kind(code, mods, kind)))
}

#[cfg(feature = "extras")]
fn mouse_mods(cb: u8) -> KeyModifiers {
    let mut mods = KeyModifiers::empty();
    if cb & 4 != 0 {
        mods |= KeyModifiers::SHIFT;
    }
    if cb & 8 != 0 {
        mods |= KeyModifiers::ALT;
    }
    if cb & 16 != 0 {
        mods |= KeyModifiers::CONTROL;
    }
    mods
}

#[cfg(feature = "extras")]
#[inline(never)]
fn parse_sgr_mouse(body: &[u8], release: bool) -> Option<InputEvent> {
    let s = std::str::from_utf8(body).ok()?;
    let mut parts = s.split(';');
    let cb = parts.next()?.parse::<u8>().ok()?;
    let col = parts.next()?.parse::<u16>().ok()?.saturating_sub(1);
    let row = parts.next()?.parse::<u16>().ok()?.saturating_sub(1);
    let mods = mouse_mods(cb);
    let drag = cb & 32 != 0;
    let code = cb & 0b1100_0011;
    let kind = match (code, drag, release) {
        (0, false, false) => MouseEventKind::Down(MouseButton::Left),
        (1, false, false) => MouseEventKind::Down(MouseButton::Middle),
        (2, false, false) => MouseEventKind::Down(MouseButton::Right),
        (0, false, true) => MouseEventKind::Up(MouseButton::Left),
        (1, false, true) => MouseEventKind::Up(MouseButton::Middle),
        (2, false, true) => MouseEventKind::Up(MouseButton::Right),
        (0, true, false) => MouseEventKind::Drag(MouseButton::Left),
        (1, true, false) => MouseEventKind::Drag(MouseButton::Middle),
        (2, true, false) => MouseEventKind::Drag(MouseButton::Right),
        (3, true, _) => MouseEventKind::Moved,
        (64, false, false) => MouseEventKind::ScrollUp,
        (65, false, false) => MouseEventKind::ScrollDown,
        _ => return None,
    };
    Some(InputEvent::Mouse(MouseEvent { kind, column: col, row, modifiers: mods }))
}

#[cfg(feature = "extras")]
fn parse_x10_mouse(cb_raw: u8, cx: u8, cy: u8) -> Option<InputEvent> {
    let cb = cb_raw.checked_sub(32)?;
    let col = u16::from(cx.saturating_sub(33));
    let row = u16::from(cy.saturating_sub(33));
    decode_legacy_mouse(cb, col, row)
}

/// X10 button, modifier, motion and wheel decoding for an unbiased `cb`.
#[cfg(feature = "extras")]
fn decode_legacy_mouse(cb: u8, col: u16, row: u16) -> Option<InputEvent> {
    let mods = mouse_mods(cb);
    let drag = cb & 32 != 0;
    let kind = match (cb & 0b0100_0011, drag) {
        (0, false) => MouseEventKind::Down(MouseButton::Left),
        (1, false) => MouseEventKind::Down(MouseButton::Middle),
        (2, false) => MouseEventKind::Down(MouseButton::Right),
        (3, false) => MouseEventKind::Up(MouseButton::Left),
        (0, true) => MouseEventKind::Drag(MouseButton::Left),
        (1, true) => MouseEventKind::Drag(MouseButton::Middle),
        (2, true) => MouseEventKind::Drag(MouseButton::Right),
        (3, true) => MouseEventKind::Moved,
        (64, false) => MouseEventKind::ScrollUp,
        (65, false) => MouseEventKind::ScrollDown,
        _ => return None,
    };
    Some(InputEvent::Mouse(MouseEvent { kind, column: col, row, modifiers: mods }))
}

mod unix_io {
    use super::{InputEvent, VtParser};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    /// The number of the signal that ends frn (SIGTERM, SIGINT, SIGHUP or SIGQUIT), or 0.
    pub static SIGNAL: AtomicI32 = AtomicI32::new(0);
    static SIG_WINCH: AtomicBool = AtomicBool::new(false);
    /// A SIGCONT came that no resume took yet.
    static CONT: AtomicBool = AtomicBool::new(false);
    /// The parser holds events that the main loop did not take yet. A frame that waits for the terminal gives way to
    /// them, as it does to a key that comes in during the wait.
    static QUEUED: AtomicBool = AtomicBool::new(false);

    /// When the Escape or Alt chord that the parser holds is due, in nanoseconds after `EPOCH`, or 0. A frame that
    /// waits for the terminal gives way to it then, as no key may come that would make the parser run
    static ESC_DUE: AtomicU64 = AtomicU64::new(0);
    static EPOCH: OnceLock<Instant> = OnceLock::new();

    /// For the tests: sets `EPOCH` before a fork, so the child copies no setup of it that another thread runs.
    #[cfg(test)]
    pub fn settle_epoch() {
        EPOCH.get_or_init(Instant::now);
    }

    fn dur_ns(d: Duration) -> u64 {
        d.as_secs().saturating_mul(1_000_000_000).saturating_add(u64::from(d.subsec_nanos()))
    }

    fn nanos(at: Instant) -> u64 {
        let epoch = *EPOCH.get_or_init(Instant::now);
        dur_ns(at.saturating_duration_since(epoch)).max(1)
    }

    /// Publishes the queue state and the Escape deadline of `parser`, for a frame that waits for the terminal. It
    /// stores only a change and reads no clock, as it runs after each event.
    pub(crate) fn publish(parser: &VtParser) {
        let queued = parser.has_queued();
        if QUEUED.load(Ordering::Relaxed) != queued {
            QUEUED.store(queued, Ordering::SeqCst);
        }
        let due = parser.esc_deadline().map_or(0, nanos);
        if ESC_DUE.load(Ordering::Relaxed) != due {
            ESC_DUE.store(due, Ordering::SeqCst);
        }
    }

    /// The time until the Escape that the parser holds is due. A frame that waits for the terminal waits at most that
    /// long, so it gives way to the Escape when it is due.
    pub fn esc_left() -> Option<Duration> {
        let due = ESC_DUE.load(Ordering::SeqCst);
        (due != 0).then(|| Duration::from_nanos(due.saturating_sub(nanos(Instant::now()))))
    }

    /// True while the parser holds events that the main loop did not take, or an Escape that is due.
    pub fn queued() -> bool {
        let due = ESC_DUE.load(Ordering::SeqCst);
        QUEUED.load(Ordering::SeqCst) || (due != 0 && nanos(Instant::now()) >= due)
    }

    /// A signal that a test sends after the read of a tty chunk and before the read of the signalfd, as a signal that
    /// comes during the read does.
    #[cfg(test)]
    pub static LATE: AtomicI32 = AtomicI32::new(0);

    /// For a test: the ms that the next main wait sleeps after its poll, as a thread that runs late after its wake
    #[cfg(test)]
    pub static LATE_WAKE: AtomicU64 = AtomicU64::new(0);

    /// For a test: runs once just before the poll of the next main wait, after its first read of the terminal, so
    /// bytes that it sends come while the poll waits.
    #[cfg(test)]
    pub static BEFORE_POLL: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> = std::sync::Mutex::new(None);

    /// For a test: set when a poll of the main wait saw the terminal with no end of the Escape wait, so it dates the
    /// first byte at that poll. A test clears it.
    #[cfg(test)]
    pub static SAW_OPEN: AtomicBool = AtomicBool::new(false);

    #[cfg(test)]
    pub(crate) fn late_signal() {
        let sig = LATE.swap(0, Ordering::SeqCst);
        if sig != 0 {
            // SAFETY: raise takes an integer only.
            unsafe { libc::raise(sig) };
        }
    }

    #[cfg(test)]
    pub fn set_queued(on: bool) {
        QUEUED.store(on, Ordering::SeqCst);
    }
    /// The signalfd that the main loop reads, and the signalfd of SIGTSTP, which it polls and never reads.
    static FDS: OnceLock<(OwnedFd, OwnedFd)> = OnceLock::new();

    /// Signals that end frn. Raw mode turns off ISIG, so they come only from outside: `kill`, or a closed terminal.
    /// Where they are open, TERM, INT and HUP end frn with their default action, and SIGQUIT with `quit`. In the
    /// wait for the foreground, `noted` takes all four (see `job_step`).
    const ENDS: [libc::c_int; 4] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT];
    /// The signals that the main loop reads from its signalfd.
    const READ: [libc::c_int; 6] =
        [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT, libc::SIGCONT, libc::SIGWINCH];
    /// Signals that `block_signals` leaves open: the end of a child, and the job control of the terminal. Each thread
    /// that `spawn` starts has `JOB` blocked for its life, so only `SIGCHLD` stays open in every thread.
    const DEFAULTS: [libc::c_int; 3] = [libc::SIGCHLD, libc::SIGTTOU, libc::SIGTTIN];
    /// The signals that Linux sends when a background job uses its terminal.
    const JOB: [libc::c_int; 2] = [libc::SIGTTIN, libc::SIGTTOU];
    /// The signal mask that frn started with, which each child gets back.
    static FIRST_MASK: OnceLock<libc::sigset_t> = OnceLock::new();
    /// The actions of the ending signals before the session: the ones that frn started with, and `quit` for SIGQUIT.
    /// `end_session` puts them back.
    static FIRST_ACTIONS: OnceLock<[libc::sigaction; 4]> = OnceLock::new();

    /// The action of SIGQUIT: frn ends at once with status 131, as a SIGQUIT gives, and dumps no core. It runs only
    /// where SIGQUIT is open: before and after the terminal session, and in a job step, where frn does not hold the
    /// terminal raw. In the session the main loop reads SIGQUIT and ends with the same status.
    extern "C" fn quit(_: libc::c_int) {
        // SAFETY: `_exit` is async-signal-safe.
        unsafe { libc::_exit(128 + libc::SIGQUIT) }
    }

    /// The action of SIGTTIN and SIGTTOU in the terminal session. It only keeps the loss, and it has no SA_RESTART, so
    /// a read, an attribute change or a TOSTOP write that Linux refuses in the background gives EINTR, and frn does
    /// not stop in that call with its ending signals blocked. frn then waits for the foreground in a job step
    ///. Linux still refuses the call, as the signal is neither ignored nor blocked. Linux sends the signal to
    /// the process group, and it can deliver it to any thread of frn that does not block it. The call gives EINTR when
    /// the main thread, which makes these calls, takes it. Linux tries the leader of the thread group first, which is
    /// that thread, but that is not a guarantee. So the action keeps the loss for job control (`lose`),
    /// and a look at the owner after the call cannot hide it, also when the terminal came back first or another thread
    /// took the signal. The store of an atomic is async-signal-safe. The action also adds 1 to the
    /// wake eventfd that the main loop polls, so a loss that comes after the last look of the loop before its poll, or
    /// on another thread, wakes it with no key and no timer. That `write` is async-signal-safe too, and the action puts
    /// errno back.
    extern "C" fn refused(_: libc::c_int) {
        // SAFETY: the errno of this thread, which goes back below, so the call that the signal cut short keeps its own.
        let errno = unsafe { *libc::__errno_location() };
        LOST.store(true, Ordering::SeqCst);
        let fd = LOST_WAKE.load(Ordering::SeqCst);
        if fd >= 0 {
            let one = 1u64;
            // SAFETY: writes the 8 bytes of a live `u64` to the non-blocking eventfd. A full counter still polls
            // readable.
            unsafe { libc::write(fd, (&raw const one).cast(), 8) };
        }
        // SAFETY: as above.
        unsafe { *libc::__errno_location() = errno };
    }

    /// The wake eventfd of the main loop, for `refused`. -1 until `catch_signals` sets it.
    static LOST_WAKE: AtomicI32 = AtomicI32::new(-1);

    /// The action `refused`, as Linux runs it on another thread, for a test.
    #[cfg(test)]
    pub fn refuse() {
        refused(libc::SIGTTOU);
    }

    /// The action of the ending signals, also SIGQUIT, while frn waits for the foreground. It notes the signal for
    /// the main loop, and it has no SA_RESTART, so the wait gives EINTR. frn then ends through its normal exit, which
    /// puts the terminal back when frn owns it. A default action there could end frn while it still owes the
    /// terminal its raw mode and display cleanup, after another job took the terminal during the session
    ///. It also gives SIGTTIN and SIGTTOU the action `refused` (`keep_refused`). So the wait does not stop frn
    /// after an ending signal that frn took while it ran: one that waited when the step opened the ending signals, or
    /// one that came after the last check. Linux picks the action of a signal when it delivers it, and
    /// gives the lower signal number first, so a SIGTTOU that waits with an ending signal runs `refused` too. A
    /// terminal call in the background then gives EINTR, and Linux does not run it. With SIGTTOU ignored, Linux would
    /// run it: on a serial line, `TIOCCBRK` would end a break of the job that owns the terminal. A child that a worker
    /// starts at this time gets the default action of SIGTTOU, as exec resets a handler but keeps an ignore
    ///. The step puts back the actions of SIGTTIN and SIGTTOU. The handler sets `refused` before it keeps the
    /// ending, so no default tty stop can meet an ending that frn took. The handler keeps errno.
    extern "C" fn noted(sig: libc::c_int) {
        // SAFETY: errno is an int of this thread, which the handler puts back before it returns.
        let errno = unsafe { *libc::__errno_location() };
        keep_refused();
        let _ = SIGNAL.compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst);
        // SAFETY: as above.
        unsafe { *libc::__errno_location() = errno };
    }

    /// Gives SIGTTIN and SIGTTOU the action `refused`, so a terminal call in the background gives EINTR and does not
    /// stop frn. `sigfillset` and `sigaction` are async-signal-safe, so `noted` calls it too.
    fn keep_refused() {
        // SAFETY: an all-zero `sigaction` is valid, and with a handler and a full mask it is complete. The old action is
        // not needed.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = refused as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigfillset(&raw mut sa.sa_mask);
            for sig in JOB {
                libc::sigaction(sig, &raw const sa, std::ptr::null_mut());
            }
        }
    }

    /// An ending signal that a test sends once, while a step that waits for the foreground changes the action of
    /// SIGTTOU.
    #[cfg(test)]
    pub static SWAP_LATE: AtomicI32 = AtomicI32::new(0);

    /// For a test: set when a step that waits for the foreground gave SIGTTIN or SIGTTOU its default action after
    /// frn took an ending, at the change itself.
    #[cfg(test)]
    pub static DEFAULT_AFTER_END: AtomicBool = AtomicBool::new(false);

    /// For a test: set when a step that waits for the foreground gave SIGTTOU its default action while this thread
    /// did not block it, at the change itself, where the ending signals are blocked.
    #[cfg(test)]
    pub static TTOU_OPEN: AtomicBool = AtomicBool::new(false);

    #[cfg(test)]
    fn swap_signal() {
        if SIGNAL.load(Ordering::SeqCst) != 0 && JOB.into_iter().any(default_action) {
            DEFAULT_AFTER_END.store(true, Ordering::SeqCst);
        }
        if default_action(libc::SIGTTOU) && !blocked_here(libc::SIGTTOU) {
            TTOU_OPEN.store(true, Ordering::SeqCst);
        }
        raise_once(&SWAP_LATE);
    }

    /// True when this thread blocks `sig`, for a test.
    #[cfg(test)]
    pub fn blocked_here(sig: libc::c_int) -> bool {
        // SAFETY: an all-zero sigset is valid storage, which the call fills. A null new set changes nothing.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &raw mut set) == 0
                && libc::sigismember(&raw const set, sig) == 1
        }
    }

    /// A signal that a test sends once, between the two steps of `end_session`.
    #[cfg(test)]
    pub static END_GAP: AtomicI32 = AtomicI32::new(0);

    /// Raises the signal in `slot` once, for a test.
    #[cfg(test)]
    fn raise_once(slot: &AtomicI32) {
        let sig = slot.swap(0, Ordering::SeqCst);
        if sig != 0 {
            // SAFETY: raise takes an integer only.
            unsafe { libc::raise(sig) };
        }
    }

    /// Makes job control come once, after a stage of the pass after the keys began, for a test.
    #[cfg(test)]
    pub static MID: AtomicBool = AtomicBool::new(false);

    #[cfg(test)]
    pub fn mid_pass() {
        if MID.swap(false, Ordering::SeqCst) {
            let _ = SIGNAL.compare_exchange(0, libc::SIGTERM, Ordering::SeqCst, Ordering::SeqCst);
        }
    }

    fn set_of(sigs: &[libc::c_int]) -> libc::sigset_t {
        // SAFETY: zeroed storage initialises all 128 bytes of `sigset_t` (glibc `sigemptyset` writes only the first
        // 8 bytes on x86-64), and `sigaddset` adds valid signal numbers to it.
        unsafe {
            let mut set = std::mem::MaybeUninit::<libc::sigset_t>::zeroed();
            libc::sigemptyset(set.as_mut_ptr());
            for &sig in sigs {
                libc::sigaddset(set.as_mut_ptr(), sig);
            }
            set.assume_init()
        }
    }

    #[cfg(test)]
    pub fn test_set_of(sigs: &[libc::c_int]) -> libc::sigset_t {
        set_of(sigs)
    }

    fn mask(how: libc::c_int, sigs: &[libc::c_int]) -> io::Result<()> {
        let set = set_of(sigs);
        // SAFETY: `set` is an initialised sigset; the old mask is not needed.
        let rc = unsafe { libc::pthread_sigmask(how, &raw const set, std::ptr::null_mut()) };
        if rc != 0 {
            return Err(crate::fsio::os_err(rc));
        }
        Ok(())
    }

    /// For `main`, before any thread starts. Blocks the signals of frn, so each one waits in the kernel until the main
    /// loop reads it from a signalfd, and unblocks the `DEFAULTS`. A thread keeps the mask of the thread that started
    /// it, so no worker takes one of these signals. Linux and Rust keep the mask through exec, so `child_mask` gives
    /// each child the first mask again. The only handlers are `quit`, `refused` in the session, and
    /// `noted` in the wait for the foreground, so the main loop alone owns the order of the signals.
    pub fn block_signals() -> io::Result<()> {
        let mut set = set_of(&READ);
        let mut old = std::mem::MaybeUninit::<libc::sigset_t>::zeroed();
        // SAFETY: `set` is an initialised sigset, and the call fills `old`, which is read only when it succeeds.
        let rc = unsafe {
            libc::sigaddset(&raw mut set, libc::SIGTSTP);
            libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, old.as_mut_ptr())
        };
        if rc != 0 {
            return Err(crate::fsio::os_err(rc));
        }
        // SAFETY: the call succeeded, so it filled `old`.
        let _ = FIRST_MASK.set(unsafe { old.assume_init() });
        mask(libc::SIG_UNBLOCK, &DEFAULTS)?;
        set_action(libc::SIGQUIT, quit as extern "C" fn(libc::c_int) as libc::sighandler_t)?;
        let [term, int, hup, end] = ENDS.map(action_of);
        let _ = FIRST_ACTIONS.set([term?, int?, hup?, end?]);
        Ok(())
    }

    /// The action of `sig` now.
    fn action_of(sig: libc::c_int) -> io::Result<libc::sigaction> {
        // SAFETY: an all-zero sigaction is valid storage, which the call fills. A null new action changes nothing.
        unsafe {
            let mut act: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(sig, std::ptr::null(), &raw mut act) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(act)
        }
    }

    /// Adds a step to `cmd` that gives the child the signal mask that frn started with, before exec. Else a program
    /// that frn starts, and the programs that it starts in turn, keep TERM, INT, HUP, QUIT and TSTP blocked
    ///. A step makes Rust use fork and exec, never posix_spawn, for `cmd`.
    #[cfg(feature = "desktop")]
    pub fn child_mask(cmd: &mut crate::spawn::Command) -> &mut crate::spawn::Command {
        // SAFETY: the step runs in the forked child before exec. It reads a set value and calls `pthread_sigmask`,
        // which is async-signal-safe, and makes an error without allocating.
        unsafe {
            cmd.pre_exec(|| {
                if let Some(first) = FIRST_MASK.get() {
                    let rc = libc::pthread_sigmask(libc::SIG_SETMASK, first, std::ptr::null_mut());
                    if rc != 0 {
                        return Err(crate::fsio::os_err(rc));
                    }
                }
                Ok(())
            })
        }
    }

    /// `child_mask`, but with `open` also open in the child, also when frn started with it blocked. For a child whose
    /// own earlier step needs that signal up to exec, such as the alarm of `git::arm`.
    #[cfg(feature = "git")]
    pub fn child_mask_open(cmd: &mut crate::spawn::Command, open: libc::c_int) -> &mut crate::spawn::Command {
        // SAFETY: the step runs in the forked child before exec. It copies a set value to the stack and calls
        // `sigdelset` and `pthread_sigmask`, which are async-signal-safe, and makes an error without allocating.
        unsafe {
            cmd.pre_exec(move || {
                if let Some(first) = FIRST_MASK.get() {
                    let mut set = *first;
                    libc::sigdelset(&raw mut set, open);
                    let rc = libc::pthread_sigmask(libc::SIG_SETMASK, &raw const set, std::ptr::null_mut());
                    if rc != 0 {
                        return Err(crate::fsio::os_err(rc));
                    }
                }
                Ok(())
            })
        }
    }

    /// Starts a worker thread with SIGTTIN and SIGTTOU blocked. Linux sends them to the process group when a process
    /// of it uses the terminal from the background, and it can deliver them to any thread that does not block them. So
    /// only the main thread takes them, which makes the calls on the terminal and changes their actions, and a job step
    /// can hold SIGTTOU back while it changes its action. A new thread starts with the mask of this
    /// thread, so the block is there before it runs, and this thread gets its own mask back after the start. The
    /// stderr helper of `tell_to`, the only worker that writes to a terminal, blocks SIGTTOU for its write anyway, and
    /// each child gets the first mask back (`child_mask`).
    pub fn spawn(f: impl FnOnce() + Send + 'static) -> io::Result<std::thread::JoinHandle<()>> {
        // SAFETY: `f` borrows nothing.
        unsafe { start(Box::new(f)) }
    }

    /// # Safety
    /// What `f` borrows must live to the end of the thread, so a caller whose `f` borrows joins the thread.
    #[inline(never)]
    pub unsafe fn start(f: Box<dyn FnOnce() + Send + '_>) -> io::Result<std::thread::JoinHandle<()>> {
        let set = set_of(&JOB);
        let mut old = std::mem::MaybeUninit::<libc::sigset_t>::zeroed();
        // SAFETY: `set` is a live sigset, and `old` is writable storage for one.
        let rc = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, old.as_mut_ptr()) };
        if rc != 0 {
            return Err(crate::fsio::os_err(rc));
        }
        // SAFETY: the caller keeps what `f` borrows alive.
        let out = unsafe { std::thread::Builder::new().spawn_unchecked(f) };
        // SAFETY: the call above filled `old`.
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, old.as_ptr(), std::ptr::null_mut()) };
        out
    }

    /// Runs `f` with the ending signals open, for a wait before the terminal is raw, so Ctrl-C ends frn there.
    pub fn with_endings_open<T>(f: impl FnOnce() -> T) -> T {
        let _ = mask(libc::SIG_UNBLOCK, &ENDS);
        let out = f();
        let _ = mask(libc::SIG_BLOCK, &ENDS);
        out
    }

    /// Sets the action of `sig`, with no flags, so no SA_RESTART. Gives the action from before. A handler runs with
    /// all signals blocked: else Linux can act on a SIGTSTP that waits before the code of the handler runs, and a
    /// `quit` that waited stops frn first.
    fn swap_action(sig: libc::c_int, handler: libc::sighandler_t) -> io::Result<libc::sigaction> {
        // SAFETY: an all-zero `sigaction` is valid (empty mask, no flags, no restorer); the handler is set below.
        let mut sa: libc::sigaction = unsafe { std::mem::MaybeUninit::zeroed().assume_init() };
        sa.sa_sigaction = handler;
        if handler != libc::SIG_DFL && handler != libc::SIG_IGN {
            // SAFETY: `sa.sa_mask` is a live sigset in `sa`.
            unsafe { libc::sigfillset(&raw mut sa.sa_mask) };
        }
        // SAFETY: as above, for the storage of the old action.
        let mut old: libc::sigaction = unsafe { std::mem::MaybeUninit::zeroed().assume_init() };
        // SAFETY: `sa` is a live, initialised `sigaction`, and `old` is writable.
        if unsafe { libc::sigaction(sig, &raw const sa, &raw mut old) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(old)
    }

    fn set_action(sig: libc::c_int, handler: libc::sighandler_t) -> io::Result<()> {
        swap_action(sig, handler).map(drop)
    }

    /// Sets the action of `sig` back to `old`, from `swap_action`.
    fn put_action(sig: libc::c_int, old: &libc::sigaction) -> io::Result<()> {
        // SAFETY: `old` is a live `sigaction` that the kernel gave; the old action is not needed.
        if unsafe { libc::sigaction(sig, old, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn signalfd(sigs: &[libc::c_int]) -> io::Result<OwnedFd> {
        let set = set_of(sigs);
        // SAFETY: `set` is an initialised sigset; -1 asks for a new descriptor.
        let fd = unsafe { libc::signalfd(-1, &raw const set, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the kernel gave a new descriptor, which nothing else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Gives each signal of frn its action for the terminal session, also one that the launcher set to be ignored, and
    /// makes the signalfds. frn calls it before raw mode starts. A blocked signal waits in the kernel at its default
    /// action too, also SIGWINCH and SIGCONT, whose default action is to be ignored. SIGQUIT keeps `quit`. SIGCHLD stays
    /// at SIG_DFL, so child PIDs stay waitable for `waitid(..., WNOWAIT)`. SIGTTOU and SIGTTIN get `refused` and
    /// stay open, so a background frn gets EINTR when it touches the terminal: Linux lets the call through when
    /// SIGTTOU is ignored or blocked, and frn would then change a terminal that the shell owns.
    pub fn catch_signals() -> io::Result<()> {
        SIGNAL.store(0, Ordering::SeqCst);
        SIG_WINCH.store(false, Ordering::SeqCst);
        CONT.store(false, Ordering::SeqCst);
        LOST.store(false, Ordering::SeqCst);
        let dfl =
            [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGCONT, libc::SIGWINCH, libc::SIGTSTP, libc::SIGCHLD];
        for sig in dfl {
            set_action(sig, libc::SIG_DFL)?;
        }
        set_action(libc::SIGQUIT, quit as extern "C" fn(libc::c_int) as libc::sighandler_t)?;
        if let Some(fd) = crate::slow::wake_fd() {
            LOST_WAKE.store(fd, Ordering::SeqCst);
        }
        for sig in JOB {
            set_action(sig, refused as extern "C" fn(libc::c_int) as libc::sighandler_t)?;
        }
        if FDS.get().is_none() {
            let _ = FDS.set((signalfd(&READ)?, signalfd(&[libc::SIGTSTP])?));
        }
        Ok(())
    }

    fn fds() -> Option<(i32, i32)> {
        FDS.get().map(|(read, stop)| (read.as_raw_fd(), stop.as_raw_fd()))
    }

    /// Reads each signal that waits in the signalfd, and records it. The main loop calls it after each wake.
    pub fn read_signals() {
        let Some((fd, _)) = fds() else { return };
        let size = size_of::<libc::signalfd_siginfo>();
        loop {
            let mut info = std::mem::MaybeUninit::<libc::signalfd_siginfo>::zeroed();
            // SAFETY: `info` is writable storage of `size` bytes.
            if unsafe { libc::read(fd, info.as_mut_ptr().cast(), size) } != size as isize {
                return;
            }
            // SAFETY: the read filled all of `info`.
            match unsafe { info.assume_init() }.ssi_signo as libc::c_int {
                libc::SIGWINCH => SIG_WINCH.store(true, Ordering::SeqCst),
                libc::SIGCONT => CONT.store(true, Ordering::SeqCst),
                sig => {
                    let _ = SIGNAL.compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst);
                }
            }
        }
    }

    /// True when the terminal `fd` polls as `POLLHUP`. Linux gives that from the moment that it hangs the terminal up,
    /// also before the shell sends its SIGHUP, and after another ending signal that frn took first.
    pub fn closed(fd: i32) -> bool {
        let mut poll = libc::pollfd { fd, events: 0, revents: 0 };
        // SAFETY: `poll` is one valid pollfd, and the timeout is zero.
        let n = unsafe { libc::poll(&mut poll, 1, 0) };
        n > 0 && poll.revents & libc::POLLHUP != 0
    }

    /// True when one of `sigs` waits in the kernel for this thread or for the process.
    fn pending(sigs: impl IntoIterator<Item = libc::c_int>) -> bool {
        let mut set = std::mem::MaybeUninit::<libc::sigset_t>::zeroed();
        // SAFETY: `set` is writable storage for one sigset, which `sigpending` fills.
        if unsafe { libc::sigpending(set.as_mut_ptr()) } != 0 {
            return false;
        }
        // SAFETY: `sigpending` initialised the set.
        sigs.into_iter().any(|sig| unsafe { libc::sigismember(set.as_ptr(), sig) } == 1)
    }

    /// True while a signal asks frn to end, to stop or to take the terminal again after a continue, so a screen write
    /// that waits for the terminal gives up and the main loop can take the signal. After a SIGSTOP and a
    /// continue, the shell can have reset the screen, so the frame of before is out of date.
    /// It uses the same state as the main loop, so a SIGCONT that a tty read already took from the signalfd ends the
    /// wait too.
    pub fn interrupting() -> bool {
        job_pending()
    }

    /// The signal that ended frn, if any.
    pub fn ended_by() -> Option<i32> {
        let sig = SIGNAL.load(Ordering::SeqCst);
        (sig != 0).then_some(sig)
    }

    /// True while a SIGTSTP waits. It waits in the kernel until `stop_here`, and frn does not read it, so the kernel
    /// keeps the order of stop and continue: when Linux makes a SIGCONT it drops each waiting stop signal, and when it
    /// makes a stop signal it drops each waiting SIGCONT.
    pub fn stop_pending() -> bool {
        pending([libc::SIGTSTP])
    }

    /// Takes a waiting SIGTSTP without a stop, after a put-back that failed.
    pub fn drop_stop() {
        let set = set_of(&[libc::SIGTSTP]);
        let zero = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `set` is an initialised sigset; the info is not needed, and the timeout is zero.
        unsafe { libc::sigtimedwait(&raw const set, std::ptr::null_mut(), &raw const zero) };
    }

    /// True once for the SIGCONTs that came since the last call. A resume takes them first, so a continue during the
    /// resume gives one more.
    pub fn take_cont() -> bool {
        read_signals();
        CONT.swap(false, Ordering::SeqCst)
    }

    /// A loss of the terminal that a read of keys or the frame writer saw. It stays until job control takes it, also
    /// when the terminal comes back first with no continue, as frn ran all the time. The job that had the terminal can
    /// have put it in canonical mode, so frn sets raw mode again and repaints all.
    static LOST: AtomicBool = AtomicBool::new(false);

    /// A kind of call on the terminal that Linux can refuse with EIO.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum TtyOp {
        /// A read of keys.
        Read,
        /// A write of bytes.
        Write,
        /// A set of the attributes.
        Set,
    }

    /// For each `TtyOp`: a call of that kind gave EIO while frn owned the terminal, and no call of that kind that
    /// worked came after it. A second such EIO is an error (`eio_is_loss`). Each kind has its own record, so a read
    /// that gives EIO again and again is an error also while the writes of each repaint work.
    static EIO_OWNED: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];

    /// True when a call on the terminal that gave EIO is a loss of the terminal, with `owner` from one look after the
    /// call: a read of keys, a write, or a set of the attributes. Linux refuses these calls from the background in an
    /// orphaned process group with EIO and no signal (a write only with TOSTOP), and a terminal that is gone gives EIO
    /// too. Another owner is a loss. With frn as the owner, the terminal can have come back after the refusal, so the
    /// first such EIO is a loss too. A second one of the same kind `op` in a row, with no call of that kind that
    /// worked between them (`tty_works`), is an error, as is a failed look
    ///. Another owner starts all records again, as frn gets the terminal back only through a handback.
    pub fn eio_is_loss(op: TtyOp, owner: Option<bool>) -> bool {
        match owner {
            Some(false) => {
                other_owner();
                true
            }
            Some(true) => !EIO_OWNED[op as usize].swap(true, Ordering::SeqCst),
            None => false,
        }
    }

    /// `eio_is_loss` with one look at the owner now, for a call of the kind `op` that gave EIO.
    pub fn eio_refused(op: TtyOp) -> bool {
        let owner = crate::term::owner();
        crate::term::looked();
        eio_is_loss(op, owner)
    }

    /// Notes a call of the kind `op` on the terminal that worked: a read with bytes, a read that finds none with
    /// EAGAIN, a write of bytes, or a set of the attributes. A later EIO of that kind while frn owns the terminal is
    /// then a first one again, as after a new handback. A call of another kind does not count, so
    /// a terminal that takes sets and refuses all writes still gives an error.
    pub fn tty_works(op: TtyOp) {
        EIO_OWNED[op as usize].store(false, Ordering::SeqCst);
    }

    /// Notes a look that saw another job own the terminal. `term::foreground` calls it at each such look, also in the
    /// main loop. frn gets the terminal back only through a handback after it, so all EIO records
    /// start again. An EIO with frn as the owner, after a handback that frn only infers, keeps them
    pub fn other_owner() {
        EIO_OWNED.iter().for_each(|owned| owned.store(false, Ordering::SeqCst));
    }

    /// Keeps a loss of the terminal for job control. Gives true. The frame writer calls it too.
    pub fn lose() -> bool {
        LOST.store(true, Ordering::SeqCst);
        true
    }

    /// True once for the losses of the terminal that came since the last call.
    pub fn take_lost() -> bool {
        LOST.swap(false, Ordering::SeqCst)
    }

    /// True while a stop, a continue, a loss of the terminal or an ending signal waits for the main loop. The main
    /// loop then takes it before any key.
    pub fn job_pending() -> bool {
        SIGNAL.load(Ordering::SeqCst) != 0
            || CONT.load(Ordering::SeqCst)
            || LOST.load(Ordering::SeqCst)
            || pending(ENDS.into_iter().chain([libc::SIGTSTP, libc::SIGCONT]))
    }

    /// Lets the kernel act on job control during `step`. The ending signals are open, and SIGTSTP too with `tstp`.
    /// Without `tstp`, SIGTTIN and SIGTTOU have their default action, which stops frn. Without `note`, an ending
    /// signal that waits ends frn in the step, and one that comes while frn is stopped there ends it when the job
    /// continues, before frn runs again. That is only for `stop_here`, which runs after the put-back of
    /// the terminal, so `quit` and the default actions need no cleanup. With `note`, an ending signal has the action
    /// `noted`, and it opens only when that action is set, so the step gives EINTR and frn ends through the main loop,
    /// which can still owe the terminal its cleanup. Linux keeps such a signal for a stopped job, and
    /// `kill` of bash sends SIGCONT after TERM and HUP. Linux delivers the lowest signal number first, so a waiting
    /// ending signal goes before SIGTSTP when both wait for the process (`stop_here` covers one for the thread). With
    /// `tstp`, the ending signals open first and stay open while SIGTSTP opens after `between`, so an ending signal
    /// that comes before SIGTSTP opens ends frn before the stop. The ending signals open before
    /// any other change, and `between` runs just after that. Another process of the group that uses the terminal can
    /// make Linux send SIGTTIN or SIGTTOU at any time. So a stop step, which makes no call on the terminal, keeps their
    /// action `refused`, and a step that waits for the foreground gives SIGTTOU alone its default action, as only
    /// SIGTTOU stops frn for its call, and only after the ending signals open: an ending that waits acts first
    ///. SIGTTIN keeps `refused`. The ending signals are blocked again while frn looks for an ending and
    /// changes SIGTTOU. So an ending that frn took before keeps SIGTTOU `refused`, and one that comes during the
    /// change waits until they open again, where `noted` sets `refused` before it keeps the ending
    ///. An orphaned process group does not stop, as no shell could continue it. Gives the result of
    /// `step`, and true when a SIGCONT came after the stop. Gives an error when a change of an action or of the mask
    /// fails, and then the changes before it go back and `step` does not run.
    fn job_step<T>(tstp: bool, note: bool, between: impl FnOnce(), step: impl FnOnce() -> T) -> io::Result<(T, bool)> {
        let mut swapped = Swapped { saved: [None; 6], ends: true };
        if note {
            let handler = noted as extern "C" fn(libc::c_int) as libc::sighandler_t;
            for sig in ENDS {
                swapped.swap(sig, handler)?;
            }
        }
        let open = set_of(&ENDS);
        let mut old = std::mem::MaybeUninit::<libc::sigset_t>::zeroed();
        // SAFETY: `open` is a live sigset, and `old` is writable storage for one.
        let rc = unsafe { libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const open, old.as_mut_ptr()) };
        if rc != 0 {
            return Err(crate::fsio::os_err(rc));
        }
        between();
        // The ending signals stay open here. Linux delivers a signal for the thread before one for the process, so a
        // SIGTSTP that opened with them could else go before a SIGTERM for the process.
        let stop = if tstp {
            let stop = set_of(&[libc::SIGTSTP]);
            // SAFETY: `stop` is a live sigset.
            Ok(unsafe { libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const stop, std::ptr::null_mut()) })
        } else {
            // No ending can come between the look and the change, as the ending signals are blocked for them. An
            // ending that frn took keeps the action `refused`, so no other process of the group can stop frn after
            // it. SIGTTOU is blocked with them, and the workers block it always (`spawn`), so no
            // other process of the group can stop frn while an ending waits blocked. The ending signals open first,
            // so a waiting ending runs `noted`, which sets `refused`, before SIGTTOU opens. The step
            // runs only with SIGTTOU open, as Linux lets a terminal call in the background go on while it is blocked.
            let held = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT, libc::SIGTTOU];
            let set = mask(libc::SIG_BLOCK, &held).and_then(|()| {
                let taken = note && SIGNAL.load(Ordering::SeqCst) != 0;
                let set = if taken { Ok(()) } else { swapped.swap(libc::SIGTTOU, libc::SIG_DFL) };
                #[cfg(test)]
                swap_signal();
                let open = mask(libc::SIG_UNBLOCK, &ENDS).and_then(|()| mask(libc::SIG_UNBLOCK, &[libc::SIGTTOU]));
                set.and(open)
            });
            set.map(|()| 0)
        };
        let out = matches!(stop, Ok(0)).then(step);
        // SIGTTIN and SIGTTOU get their actions back while the ending signals are still open, so a stop that another
        // process of the group makes cannot come while an ending waits blocked.
        let job = swapped.restore_job();
        #[cfg(test)]
        EXIT_KEPT.store(JOB.into_iter().all(|sig| !default_action(sig)), Ordering::SeqCst);
        // SAFETY: the first call filled `old`.
        let rc = unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, old.as_ptr(), std::ptr::null_mut()) };
        if rc != 0 {
            // The ending signals can still be open, so they keep the actions of the step, and frn ends through its
            // normal exit.
            swapped.ends = false;
            return Err(crate::fsio::os_err(rc));
        }
        let Some(out) = out else {
            return Err(match stop {
                Err(e) => e,
                Ok(rc) => crate::fsio::os_err(rc),
            });
        };
        // The ending signals are blocked again before their actions go back. A failed put-back is an error, as frn
        // could keep an action of the step in its session.
        job?;
        swapped.restore()?;
        Ok((out, pending([libc::SIGCONT])))
    }

    /// The actions that a job step set, with the actions from before, which go back in the reverse order on drop.
    struct Swapped {
        saved: [Option<(libc::c_int, libc::sigaction)>; 6],
        /// The ending signals get their actions back too. Off when the mask could not be put back.
        ends: bool,
    }

    impl Swapped {
        fn swap(&mut self, sig: libc::c_int, handler: libc::sighandler_t) -> io::Result<()> {
            let old = swap_action(sig, handler)?;
            if let Some(slot) = self.saved.iter_mut().find(|slot| slot.is_none()) {
                *slot = Some((sig, old));
            }
            Ok(())
        }

        /// Puts back the actions of SIGTTIN and SIGTTOU now, in the reverse order, and gives the first error.
        fn restore_job(&mut self) -> io::Result<()> {
            let mut first = Ok(());
            for slot in self.saved.iter_mut().rev() {
                if let Some((sig, old)) = slot.take_if(|entry| JOB.contains(&entry.0)) {
                    let put = put_action(sig, &old);
                    if first.is_ok() {
                        first = put;
                    }
                }
            }
            first
        }

        /// Puts back each action now, in the reverse order, and gives the first error.
        fn restore(mut self) -> io::Result<()> {
            let mut first = Ok(());
            for slot in self.saved.iter_mut().rev() {
                if let Some((sig, old)) = slot.take() {
                    let put = put_action(sig, &old);
                    if first.is_ok() {
                        first = put;
                    }
                }
            }
            first
        }
    }

    /// For a test: true when SIGTTIN and SIGTTOU had their actions back, not the default, just before a step blocked
    /// the ending signals again.
    #[cfg(test)]
    pub static EXIT_KEPT: AtomicBool = AtomicBool::new(false);

    /// True when `sig` has its default action now.
    #[cfg(test)]
    fn default_action(sig: libc::c_int) -> bool {
        // SAFETY: an all-zero sigaction is valid storage, which the call fills.
        unsafe {
            let mut act: libc::sigaction = std::mem::zeroed();
            libc::sigaction(sig, std::ptr::null(), &raw mut act) == 0 && act.sa_sigaction == libc::SIG_DFL
        }
    }

    /// On an early return of `job_step`, the put-back gives no error: the error of that return goes out.
    impl Drop for Swapped {
        fn drop(&mut self) {
            for (sig, old) in self.saved.iter().rev().flatten() {
                if self.ends || !ENDS.contains(sig) {
                    let _ = put_action(*sig, old);
                }
            }
        }
    }

    /// Stops frn on a waiting SIGTSTP, through `job_step`. True when a SIGCONT came after the stop. The ending signals
    /// open first and stay open while SIGTSTP opens, so one that waits, or that comes before SIGTSTP opens, ends frn
    /// before the stop. Linux delivers a signal for the thread before one for the process, whatever their numbers, so a
    /// SIGTSTP for the thread could else stop frn with a SIGTERM for the process still waiting
    pub fn stop_here() -> io::Result<bool> {
        stop_after(|| ())
    }

    /// `stop_here`, with `between` after the ending signals open and before SIGTSTP opens. Only a test gives a
    /// `between` that does something.
    pub fn stop_after(between: impl FnOnce()) -> io::Result<bool> {
        job_step(true, false, between, || ()).map(|(_, cont)| cont)
    }

    /// Runs `step`, a terminal call that Linux checks for the foreground, through `job_step` with `noted` as the
    /// action of the ending signals. In the background Linux stops frn with SIGTTOU and runs the call again after the
    /// continue. An ending signal makes the call give EINTR, and `ended_by` gives it.
    /// After an ending signal, `noted` gives SIGTTOU the action `refused`, so Linux refuses the call in the background
    /// with EINTR and does not run it. A handback that makes frn the foreground before the call reaches
    /// Linux lets it run, as the check of the foreground and the call are separate: on a serial line, `TIOCCBRK` then
    /// ends a break.
    pub fn foreground_step<T>(step: impl FnOnce() -> T) -> io::Result<T> {
        job_step(false, true, || (), step).map(|(out, _)| out)
    }

    /// Gives the ending signals the action `noted`, as a job step whose put-back of the mask failed leaves them, for a
    /// test.
    #[cfg(test)]
    pub fn leave_noted() {
        for sig in ENDS {
            let _ = set_action(sig, noted as extern "C" fn(libc::c_int) as libc::sighandler_t);
        }
    }

    /// `foreground_step`, with `between` just after the ending signals open, for a test.
    #[cfg(test)]
    pub fn foreground_step_after<T>(between: impl FnOnce(), step: impl FnOnce() -> T) -> io::Result<T> {
        job_step(false, true, between, step).map(|(out, _)| out)
    }

    /// Opens the ending signals after the terminal session: one that waits ends frn now, with its own status, and one
    /// that comes later ends it at once, also during the cwd write. SIGQUIT ends it with `quit`
    ///. SIGTTIN and SIGTTOU get their default action again, so a write to a background stderr with TOSTOP
    /// stops frn with the ending signals open, and does not give EINTR again and again. The ending signals open
    /// first, so one that waits acts before a stop of that default action can. The ending signals
    /// first get back their actions from before the session, as a job step whose put-back of the mask failed keeps
    /// `noted` for them. An ending that `noted` kept after the last look of `finish` is sent again to frn, so it ends
    /// frn with its own status when they open.
    pub fn end_session() {
        if let Some(first) = FIRST_ACTIONS.get() {
            for (sig, act) in ENDS.into_iter().zip(first) {
                let _ = put_action(sig, act);
            }
        }
        let kept = SIGNAL.load(Ordering::SeqCst);
        if kept != 0 {
            // SAFETY: raise takes an integer only.
            unsafe { libc::raise(kept) };
        }
        let _ = mask(libc::SIG_UNBLOCK, &ENDS);
        #[cfg(test)]
        raise_once(&END_GAP);
        for sig in JOB {
            let _ = set_action(sig, libc::SIG_DFL);
        }
    }

    /// The longest poll of `key_ready` between two looks at job control.
    const LOOK_SLICE: Duration = Duration::from_millis(5);

    /// What the poll of `key_ready` saw.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Ready {
        /// A byte, which the poll saw before it saw the end of the wait, so it came before that end.
        Within,
        /// A byte, and the end of the wait in the same look, so the byte can have come after that end.
        Late,
        /// The end of the wait, with no byte.
        Over,
        /// No look, as job control waits, the terminal hung up, or the poll failed.
        Nothing,
    }

    /// Makes the kernel timer of the Escape waits, on the clock of `Instant`.
    pub fn esc_timer() -> io::Result<OwnedFd> {
        // SAFETY: timerfd_create takes integers only.
        let fd = unsafe { libc::timerfd_create(libc::CLOCK_MONOTONIC, libc::TFD_CLOEXEC | libc::TFD_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is a new descriptor that nothing else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Sets `timer` to end at `due`. frn reads the clock before `Instant::now`, so the timer ends at `due` or some
    /// nanoseconds before it. A time that passed makes the timer end at once.
    fn arm(timer: i32, due: Instant) -> io::Result<()> {
        let mut base = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `base` is a live timespec for the call.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut base) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let rest = due.saturating_duration_since(Instant::now());
        // A time of zero would stop the timer.
        let at = (Duration::new(base.tv_sec as u64, base.tv_nsec as u32) + rest).max(Duration::from_nanos(1));
        let value = libc::timespec { tv_sec: at.as_secs() as libc::time_t, tv_nsec: at.subsec_nanos() as libc::c_long };
        let spec = libc::itimerspec { it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 }, it_value: value };
        let old = std::ptr::null_mut();
        // SAFETY: a live itimerspec for the call, and no old value.
        let set = unsafe { libc::timerfd_settime(timer, libc::TFD_TIMER_ABSTIME, &raw const spec, old) };
        if set != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Looks for a byte of the terminal until `due`, and gives what the poll saw. The kernel `timer` ends at `due`
    /// (`arm`), so a pause of this thread before or in the poll cannot make a byte that came later one within the wait.
    /// Linux looks at the descriptors of a poll in the order of the array in each pass, and the terminal comes before
    /// the timer. So a byte with no end of the timer in the same pass came before the end, up to the latency of the
    /// timer, and a byte with the end can have come after it. A timer set to a time that passed can
    /// end some microseconds after the set, so a look that starts after `due` takes a byte that is there as late, with
    /// no wait. The poll also wakes for the signals of the main loop, for a SIGTSTP and for the
    /// wake eventfd of the main loop, which a loss on another thread writes. frn reads none of them here. One that is
    /// readable with no job control, as for a SIGWINCH or the end of a background call, leaves the poll. The poll looks
    /// at job control again at least every `LOOK_SLICE`. A poll that fails for a cause other than
    /// a signal ends the look, as it would fail again at once.
    pub fn key_ready(tty: i32, wake: i32, timer: i32, due: Instant) -> Ready {
        let armed = arm(timer, due).is_ok();
        let past = Instant::now() >= due;
        if !armed && !past {
            return Ready::Nothing;
        }
        let (signals, stops) = fds().unwrap_or((-1, -1));
        let wanted = [tty, if past { -1 } else { timer }, signals, stops, wake];
        let mut polls = wanted.map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        let nanos = if past { 0 } else { libc::c_long::try_from(dur_ns(LOOK_SLICE)).unwrap_or(0) };
        let slice = libc::timespec { tv_sec: 0, tv_nsec: nanos };
        loop {
            if job_pending() {
                return Ready::Nothing;
            }
            // SAFETY: an array of five live pollfds and a live timespec for the call. A null mask keeps the mask.
            let rc = unsafe { libc::ppoll(polls.as_mut_ptr(), 5, &raw const slice, std::ptr::null()) };
            if rc < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Ready::Nothing;
            }
            if job_pending() {
                return Ready::Nothing;
            }
            let ended = past || polls[1].revents & libc::POLLIN != 0;
            if polls[0].revents != 0 {
                return match (polls[0].revents & libc::POLLIN != 0, ended) {
                    (false, _) => Ready::Nothing,
                    (true, false) => Ready::Within,
                    (true, true) => Ready::Late,
                };
            }
            if ended {
                return Ready::Over;
            }
            for p in &mut polls[2..] {
                if p.revents != 0 {
                    p.fd = -1;
                }
            }
        }
    }

    pub struct Wake {
        pub input: bool,
        pub watch: bool,
        pub term: bool,
        /// The terminal can take bytes again, for a frame that it cut short.
        pub writable: bool,
    }

    pub struct UnixInput {
        /// The terminal of `term`, which is never closed.
        tty: i32,
        /// `slow::wake_fd`: readable when a background call ended.
        wake_fd: i32,
        /// The kernel timer of the Escape waits (`key_ready`).
        timer: OwnedFd,
        parser: VtParser,
        /// True while draining immediately queued bytes that followed a bracketed-paste end marker across `read()`
        /// boundaries such as Linux's 4095-byte `N_TTY` chunks.
        paste_tainted: bool,
        paste_dropped: usize,
        /// Quiet-grace deadline carried across chunk/time-bounded yields after a paste end or tainted read so
        /// in-flight tail bytes cannot escape if the next pass briefly sees an empty line discipline.
        paste_quiet_until: Option<Instant>,
        #[cfg(test)]
        last_taint_chunks: usize,
        #[cfg(test)]
        taint_quiet_for_test: Duration,
        #[cfg(test)]
        after_pump_hook: Option<Box<dyn FnOnce()>>,
    }

    #[derive(Copy, Clone, Eq, PartialEq, Debug)]
    pub(crate) enum ReadyNow {
        Yes,
        /// Successful post-deadline `poll()` strictly returned `rc == 0` (proven empty tty).
        Empty,
        /// `poll()` failed (`rc < 0`), retry after `EINTR` failed, or `tty` reported `POLLERR`/`POLLNVAL`/`POLLHUP`
        /// without `POLLIN`: suppression MUST be preserved (never cleared on an inconclusive observation).
        Inconclusive,
        Stop,
    }

    /// Maximum consecutive 4 KiB chunks drained in one `drain_tty` call after a paste ends so an infinite stream
    /// cannot starve signals or drawing; `paste_tainted` and `paste_quiet_until` survive across calls until quiet.
    pub(crate) const MAX_TAINT_CHUNKS: usize = 64;
    /// Optional test pipe fd that receives 1 byte after `saw_paste` and after each tainted read chunk, letting PTY
    /// tests synchronize lock-step with the exact reader chunk boundary.
    #[cfg(test)]
    pub(crate) static TAINT_CHUNK_PIPE: AtomicI32 = AtomicI32::new(-1);
    /// Optional test pipe fd that receives 1 byte only AFTER `drain_tty` observes an empty PTY (`read == 0`) while
    /// tainted, eliminating scheduling races in empty-pass quiet-grace tests.
    #[cfg(test)]
    pub(crate) static TAINT_EMPTY_PIPE: AtomicI32 = AtomicI32::new(-1);
    /// Optional test hook invoked right after a short/non-blocking `tty_ready_until` returns `ReadyNow::Empty` and
    /// before `try_clear_paste_taint`, allowing deterministic simulation of descheduling across `paste_quiet_until`.
    #[cfg(test)]
    pub(crate) static AFTER_SHORT_POLL: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
        std::sync::Mutex::new(None);
    /// Test-only switch forcing the next `poll()` inside `tty_ready_until` to fail with `ENOMEM` (`rc = -1`).
    #[cfg(test)]
    pub(crate) static FAIL_POLL_ONCE: AtomicBool = AtomicBool::new(false);

    #[cfg(test)]
    fn ping_pipe(slot: &AtomicI32) {
        let fd = slot.load(Ordering::SeqCst);
        if fd >= 0 {
            let b = [1u8];
            // SAFETY: test owns open write-end pipe fd `fd` and `b` is 1 live byte.
            let _ = unsafe { libc::write(fd, b.as_ptr().cast(), 1) };
        }
    }
    /// Maximum wall-clock duration spent inside one `drain_tty` pass while tainted so a steady post-paste drip
    /// cannot stall UI repaints across successive quiet-grace renewals.
    const MAX_DRAIN_PASS: Duration = Duration::from_millis(8);
    /// Quiet-grace window kept after a bracketed paste ends or any tainted burst chunk (including short chunks) is
    /// read so split writes across SSH jitter or line-discipline boundaries cannot leak injected keys.
    const FLUSH_GRACE_MS: u64 = 60;

    /// Converts a duration to `poll(2)` milliseconds using ceiling rounding so any positive duration stays >= 1 ms
    /// instead of truncating down to 0 ms.
    fn dur_ms_ceil(d: Duration) -> i32 {
        d.as_secs()
            .saturating_mul(1000)
            .saturating_add(u64::from(d.subsec_nanos()).div_ceil(1_000_000))
            .min(i32::MAX as u64) as i32
    }

    /// Converts a remaining quiet-grace deadline to `poll(2)` milliseconds using ceiling rounding so any positive
    /// remaining grace stays >= 1 ms instead of truncating down to 0 ms.
    pub(crate) fn poll_ms_ceil(deadline: Option<Instant>, now: Instant) -> i32 {
        deadline.map_or(0, |d| dur_ms_ceil(d.saturating_duration_since(now)))
    }

    fn poll_tty_fds(polls: &mut [libc::pollfd; 3], ms: i32) -> libc::c_int {
        #[cfg(test)]
        if FAIL_POLL_ONCE.swap(false, Ordering::SeqCst) {
            // SAFETY: sets thread-local errno for simulated poll failure.
            unsafe { *libc::__errno_location() = libc::ENOMEM };
            return -1;
        }
        // SAFETY: `polls` has 3 live pollfd entries.
        unsafe { libc::poll(polls.as_mut_ptr(), 3, ms) }
    }

    #[inline(never)]
    pub(crate) fn tty_ready_until(tty: i32, deadline: Option<Instant>) -> ReadyNow {
        if tty < 0 {
            return ReadyNow::Inconclusive;
        }
        let (signals, stops) = fds().unwrap_or((-1, -1));
        loop {
            if job_pending() || SIGNAL.load(Ordering::SeqCst) != 0 {
                return ReadyNow::Stop;
            }
            let now = Instant::now();
            let ms = poll_ms_ceil(deadline, now);
            let mut polls = [
                libc::pollfd { fd: tty, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: signals, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: stops, events: libc::POLLIN, revents: 0 },
            ];
            let rc = poll_tty_fds(&mut polls, ms);
            if rc < 0 {
                if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    return ReadyNow::Inconclusive;
                }
                if job_pending() || SIGNAL.load(Ordering::SeqCst) != 0 {
                    return ReadyNow::Stop;
                }
                if deadline.is_none_or(|d| Instant::now() >= d) {
                    polls.iter_mut().for_each(|p| p.revents = 0);
                    let rc0 = poll_tty_fds(&mut polls, 0);
                    if rc0 > 0 && ((polls[1].revents | polls[2].revents) & libc::POLLIN != 0) {
                        return ReadyNow::Stop;
                    }
                    if rc0 > 0 && (polls[0].revents & libc::POLLIN) != 0 {
                        return ReadyNow::Yes;
                    }
                    return if rc0 == 0 { ReadyNow::Empty } else { ReadyNow::Inconclusive };
                }
                continue;
            }
            if job_pending() || SIGNAL.load(Ordering::SeqCst) != 0 {
                return ReadyNow::Stop;
            }
            if rc > 0 && ((polls[1].revents | polls[2].revents) & libc::POLLIN != 0) {
                return ReadyNow::Stop;
            }
            if rc > 0 && (polls[0].revents & libc::POLLIN) != 0 {
                return ReadyNow::Yes;
            }
            if rc > 0 {
                return ReadyNow::Inconclusive;
            }
            if deadline.is_some_and(|d| Instant::now() < d) {
                continue;
            }
            return ReadyNow::Empty;
        }
    }

    impl UnixInput {
        /// Reads keys from the terminal that frn draws on, so `term::enter` comes first.
        pub fn new(max_paste: usize) -> io::Result<Self> {
            let tty = crate::term::tty_fd()?;
            let wake_fd = crate::slow::wake_fd().ok_or_else(|| io::Error::other("cannot make the wake eventfd"))?;
            Ok(Self {
                tty,
                wake_fd,
                timer: esc_timer()?,
                parser: VtParser::new(max_paste),
                paste_tainted: false,
                paste_dropped: 0,
                paste_quiet_until: None,
                #[cfg(test)]
                last_taint_chunks: 0,
                #[cfg(test)]
                taint_quiet_for_test: Duration::from_millis(FLUSH_GRACE_MS),
                #[cfg(test)]
                after_pump_hook: None,
            })
        }

        #[cfg(test)]
        pub(crate) fn paste_taint_state(&self) -> (bool, bool) {
            (self.paste_tainted, self.paste_quiet_until.is_some())
        }

        #[cfg(test)]
        pub(crate) fn last_taint_chunks(&self) -> usize {
            self.last_taint_chunks
        }

        #[cfg(test)]
        pub(crate) fn set_taint_quiet_for_test(&mut self, d: Duration) {
            self.taint_quiet_for_test = d;
            if let Some(until) = self.paste_quiet_until {
                self.paste_quiet_until = Some(until.min(crate::slow::deadline(d)));
            }
        }

        #[cfg(test)]
        pub(crate) fn drain_tty_for_test(&mut self, wait_limit: Option<Duration>) -> io::Result<bool> {
            self.drain_tty(None, wait_limit)
        }

        pub fn next_event(&mut self) -> Option<InputEvent> {
            if SIG_WINCH.swap(false, Ordering::SeqCst) {
                return Some(InputEvent::Resize);
            }
            let ev = self.parser.next_event();
            publish(&self.parser);
            ev
        }

        pub fn terminated(&self) -> bool {
            SIGNAL.load(Ordering::SeqCst) != 0
        }

        #[cfg(test)]
        pub(crate) fn set_terminated_for_test(&self, sig: i32) {
            SIGNAL.store(sig, Ordering::SeqCst);
        }

        #[cfg(test)]
        pub(crate) fn set_after_pump_for_test(&mut self, hook: Box<dyn FnOnce()>) {
            self.after_pump_hook = Some(hook);
        }

        /// A SIGHUP came or waits, or the terminal closed.
        pub fn hung_up(&self) -> bool {
            SIGNAL.load(Ordering::SeqCst) == libc::SIGHUP || pending([libc::SIGHUP]) || closed(self.tty)
        }

        pub fn has_pending(&mut self) -> io::Result<bool> {
            if self.terminated() || SIG_WINCH.load(Ordering::SeqCst) || self.parser.has_queued() {
                return Ok(true);
            }
            // A loss of the terminal comes back at the next wait. Keep tainted drains non-blocking here so the main
            // loop can repaint promptly while `paste_tainted` / `paste_quiet_until` carry into the next `wait()`.
            self.drain_tty(None, None)?;
            self.flush_esc(Instant::now());
            #[cfg(test)]
            if let Some(hook) = self.after_pump_hook.take() {
                hook();
            }
            Ok(self.parser.has_queued())
        }

        /// Returns the next queued event, performing one non-blocking pump when the queue is empty so `main::run`
        /// keeps input/paste-taint bookkeeping encapsulated inside `UnixInput`. Never returns an event
        /// once a termination or job-control signal is observed.
        #[inline(never)]
        pub fn next_pending(&mut self) -> io::Result<Option<InputEvent>> {
            if self.terminated() || super::job_pending() {
                return Ok(None);
            }
            if let Some(ev) = self.next_event() {
                return Ok(Some(ev));
            }
            if !self.has_pending()? || self.terminated() || super::job_pending() {
                return Ok(None);
            }
            Ok(self.next_event())
        }

        /// Ends an Escape or Alt chord whose wait is over, and publishes the queue state, so a frame that waits for
        /// the terminal gives way to it too.
        fn flush_esc(&mut self, now: Instant) {
            if self.paste_tainted {
                return;
            }
            self.parser.flush_esc(now);
            publish(&self.parser);
        }

        fn note_tainted_read(&mut self, now: Instant) {
            #[cfg(test)]
            let grace = self.taint_quiet_for_test;
            #[cfg(not(test))]
            let grace = Duration::from_millis(FLUSH_GRACE_MS);
            self.paste_quiet_until = Some(now + grace);
        }

        fn finish_paste_taint(&mut self) {
            if self.parser.discard_pending_esc() {
                self.paste_dropped = self.paste_dropped.saturating_add(1);
            }
            self.parser.push_paste_ignored(self.paste_dropped);
            self.paste_dropped = 0;
            self.paste_tainted = false;
            self.paste_quiet_until = None;
        }

        /// Clears paste suppression ONLY after confirming `Instant::now() >= paste_quiet_until` AND observing a FRESH
        /// non-blocking `poll(tty, 0)` at/after that deadline returning strictly `rc == 0` (`ReadyNow::Empty`). Any
        /// failed/inconclusive poll preserves `paste_tainted = true`, and queued bytes return `ReadyNow::Yes` so the
        /// caller drains them as tainted.
        fn try_clear_paste_taint(&mut self) -> ReadyNow {
            if self.paste_quiet_until.is_some_and(|q| Instant::now() < q) {
                return ReadyNow::Inconclusive;
            }
            match tty_ready_until(self.tty, None) {
                ReadyNow::Yes => ReadyNow::Yes,
                ReadyNow::Stop => ReadyNow::Stop,
                ReadyNow::Inconclusive => ReadyNow::Inconclusive,
                ReadyNow::Empty => {
                    self.finish_paste_taint();
                    ReadyNow::Empty
                }
            }
        }

        #[inline(never)]
        fn drain_tainted_loop(
            &mut self,
            buf: &mut [u8; 4096],
            pass_end: Option<Instant>,
            allow_wait: bool,
            already_read: usize,
        ) -> io::Result<bool> {
            #[cfg(test)]
            {
                self.last_taint_chunks = already_read;
            }
            for iter in already_read..MAX_TAINT_CHUNKS {
                let now = Instant::now();
                if iter > already_read && pass_end.is_some_and(|end| now >= end) {
                    break;
                }
                let wait_until = if allow_wait {
                    match self.paste_quiet_until {
                        Some(quiet) if quiet <= now => None,
                        Some(quiet) => Some(pass_end.map_or(quiet, |end| quiet.min(end))),
                        None => None,
                    }
                } else {
                    None
                };
                let ready = match tty_ready_until(self.tty, wait_until) {
                    ReadyNow::Empty => {
                        #[cfg(test)]
                        if let Some(hook) = AFTER_SHORT_POLL.lock().unwrap().take() {
                            hook();
                        }
                        self.try_clear_paste_taint()
                    }
                    other => other,
                };
                match ready {
                    ReadyNow::Stop | ReadyNow::Empty | ReadyNow::Inconclusive => break,
                    ReadyNow::Yes => {
                        let Some(m) = Self::read_keys(self.tty, buf)? else { return Ok(true) };
                        if m == 0 {
                            let _ = self.try_clear_paste_taint();
                            break;
                        }
                        #[cfg(test)]
                        {
                            self.last_taint_chunks += 1;
                            ping_pipe(&TAINT_CHUNK_PIPE);
                        }
                        let now = Instant::now();
                        self.note_tainted_read(now);
                        let d = self.parser.feed_tainted(crate::text::slice_to(buf, m), now);
                        self.paste_dropped = self.paste_dropped.saturating_add(d);
                    }
                }
            }
            publish(&self.parser);
            #[cfg(test)]
            late_signal();
            read_signals();
            Ok(false)
        }

        /// Waits until terminal input, the end of a background call, an optional `watch_fd` (`inotify`), a signal, or
        /// `timeout` fires. With `owed`, also until the terminal can take bytes again, so a frame that it cut short is
        /// drawn again also when no event asks for a frame.
        #[inline(never)]
        pub fn wait(&mut self, timeout: Option<Duration>, watch_fd: Option<i32>, owed: bool) -> io::Result<Wake> {
            read_signals();
            if let Some(wake) = self.ready() {
                return Ok(wake);
            }
            if self.drain_tty(None, Some(MAX_DRAIN_PASS))? {
                return Ok(self.lost());
            }
            let now = Instant::now();
            self.flush_esc(now);
            // The tty read also reads the signalfd, so a signal that came after the first check is only in a flag now.
            // The poll would not wake for it.
            if let Some(wake) = self.ready() {
                return Ok(wake);
            }
            // The end of an Escape wait is a time of the kernel timer, which comes after the terminal in the poll. So a
            // byte that the poll shows with no end of the timer came within the wait, also when this thread runs only
            // later. With no timer, the poll ends at the wait itself.
            let due = self.parser.esc_deadline();
            let timer = match due {
                Some(due) if arm(self.timer.as_raw_fd(), due).is_ok() => self.timer.as_raw_fd(),
                _ => -1,
            };
            // A timer set to a time that passed can end some microseconds later (`key_ready`).
            let open = timer >= 0 && due.is_some_and(|due| Instant::now() < due);
            let esc = due.filter(|_| timer < 0).map(|due| due.saturating_duration_since(now));
            let taint = self
                .paste_tainted
                .then(|| self.paste_quiet_until.map_or(Duration::ZERO, |d| d.saturating_duration_since(now)));
            let mut effective = timeout;
            if let Some(d) = esc {
                effective = Some(effective.map_or(d, |e| e.min(d)));
            }
            if let Some(d) = taint {
                effective = Some(effective.map_or(d, |e| e.min(d)));
            }
            let ms: i32 = effective.map_or(-1, dur_ms_ceil);
            let (signals, stops) = fds().unwrap_or((-1, -1));
            let tty_events = if owed { libc::POLLIN | libc::POLLOUT } else { libc::POLLIN };
            let mut fds = [
                libc::pollfd { fd: self.tty, events: tty_events, revents: 0 },
                libc::pollfd { fd: timer, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.wake_fd, events: libc::POLLIN, revents: 0 },
                // A signal for the main loop, and a waiting SIGTSTP, which stays in the kernel.
                libc::pollfd { fd: signals, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: stops, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: watch_fd.unwrap_or(-1), events: libc::POLLIN, revents: 0 },
            ];
            let nfds: libc::nfds_t = if watch_fd.is_some() { 6 } else { 5 };
            #[cfg(test)]
            if let Some(hook) = BEFORE_POLL.lock().unwrap().take() {
                hook();
            }
            // SAFETY: `fds` has at least `nfds` valid entries.
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), nfds, ms) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
            #[cfg(test)]
            std::thread::sleep(Duration::from_millis(LATE_WAKE.swap(0, Ordering::SeqCst)));
            // The main loop takes every finished result and signal flag after each wake, so the counter resets before
            // it looks.
            if fds[2].revents & libc::POLLIN != 0 {
                crate::slow::drain_wake();
            }
            read_signals();
            let ended = fds[1].revents & libc::POLLIN != 0;
            // The poll saw the first byte before the end of the wait.
            let seen = due.filter(|_| open && !ended);
            #[cfg(test)]
            if seen.is_some() && fds[0].revents & libc::POLLIN != 0 {
                SAW_OPEN.store(true, Ordering::SeqCst);
            }
            if fds[0].revents & libc::POLLIN != 0 {
                if self.drain_tty(seen, Some(MAX_DRAIN_PASS))? {
                    return Ok(self.lost());
                }
            } else if self.paste_tainted
                && self.paste_quiet_until.is_none_or(|d| Instant::now() >= d)
                && self.drain_tty(None, Some(MAX_DRAIN_PASS))?
            {
                return Ok(self.lost());
            }
            // A hung-up, failed or invalid tty with nothing queued ends the session even if POLLIN is also set:
            // POLLIN|POLLHUP with no usable bytes would otherwise spin.
            if (fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 && !self.parser.has_queued() {
                return Ok(Wake { input: false, watch: false, term: true, writable: false });
            }
            // The timer ended, so the wait is over, also when the clock of `Instant` gives a time some nanoseconds
            // before its end (`arm`).
            let now = Instant::now();
            self.flush_esc(due.filter(|_| ended).map_or(now, |due| now.max(due)));
            Ok(Wake {
                input: self.parser.has_queued() || SIG_WINCH.load(Ordering::SeqCst),
                watch: nfds == 6 && (fds[5].revents & libc::POLLIN) != 0,
                term: self.terminated(),
                writable: owed && (fds[0].revents & libc::POLLOUT) != 0,
            })
        }

        /// The wake after a loss of the terminal: the main loop then waits for the foreground in job control.
        fn lost(&self) -> Wake {
            Wake { input: false, watch: false, term: self.terminated(), writable: false }
        }

        /// The wake for an ending signal, a job-control signal, a resize or a queued event, which the main loop takes
        /// before any wait.
        fn ready(&self) -> Option<Wake> {
            let at_once = |input: bool, term: bool| Some(Wake { input, watch: false, term, writable: false });
            if self.terminated() {
                at_once(false, true)
            } else if job_pending() {
                at_once(false, false)
            } else if SIG_WINCH.load(Ordering::SeqCst) || self.parser.has_queued() {
                at_once(true, false)
            } else {
                None
            }
        }

        /// Reads at most one 4096-byte chunk so a busy producer cannot grow the queue unboundedly in one call; the
        /// parser keeps partial sequences and callers pump further reads while the fd polls readable. Gives true when
        /// frn found that another job owns the terminal. The main loop then waits for the foreground, and the poll
        /// would not wake for that. The poll of `wait` saw the first byte before `seen`, the end of
        /// an Escape wait (`VtParser::feed_seen`).
        #[inline(never)]
        fn drain_tty(&mut self, seen: Option<Instant>, wait_limit: Option<Duration>) -> io::Result<bool> {
            // The keys before a start that the parser holds have run now, so its wait starts again.
            self.parser.resume_wait(Instant::now());
            // A stop or continue goes first, and frn reads no key while another job owns the terminal: the main loop
            // then waits for the foreground. When frn cannot tell, as on a terminal that hung up, the
            // poll gives the end.
            if job_pending() {
                return Ok(false);
            }
            // One look at the owner, so a loss and a handback between two looks cannot hide the loss. A loss stays
            // until job control takes it.
            match crate::term::owner() {
                Some(true) => {}
                Some(false) => return Ok(lose()),
                None => return Ok(false),
            }
            let allow_wait = wait_limit.is_some();
            let pass_end = Some(crate::slow::deadline(wait_limit.unwrap_or(MAX_DRAIN_PASS)));
            let mut buf = [0u8; 4096];
            let (tty, wake, timer) = (self.tty, self.wake_fd, self.timer.as_raw_fd());
            let Some(n) = Self::read_keys(tty, &mut buf)? else { return Ok(true) };
            if n == 0 {
                if self.paste_tainted {
                    #[cfg(test)]
                    ping_pipe(&TAINT_EMPTY_PIPE);
                    return self.drain_tainted_loop(&mut buf, pass_end, allow_wait, 0);
                }
                return Ok(false);
            }
            let now = Instant::now();
            let was_tainted = self.paste_tainted;
            let saw_paste = if was_tainted {
                let d = self.parser.feed_tainted(crate::text::slice_to(&buf, n), now);
                self.paste_dropped = self.paste_dropped.saturating_add(d);
                true
            } else {
                self.parser.feed_seen_paste(crate::text::slice_to(&buf, n), now, seen)
            };
            if saw_paste {
                self.paste_tainted = true;
                self.note_tainted_read(now);
                #[cfg(test)]
                ping_pipe(&TAINT_CHUNK_PIPE);
                return self.drain_tainted_loop(&mut buf, pass_end, allow_wait, usize::from(was_tainted));
            }
            // The rest of an Escape start after keys, one byte at a time. Job
            // control goes first, so a stop or an ending does not wait for it (`key_ready`).
            let lost = super::look_ahead(&mut self.parser, Instant::now, |due| {
                let within = match key_ready(tty, wake, timer, due) {
                    Ready::Within => true,
                    Ready::Late => false,
                    Ready::Over => return Ok(super::Ahead::Over),
                    Ready::Nothing => return Ok(super::Ahead::Nothing),
                };
                let mut one = [0u8; 1];
                Ok(match Self::read_keys(tty, &mut one)? {
                    Some(0) => super::Ahead::Nothing,
                    Some(_) if within => super::Ahead::Within(one[0]),
                    Some(_) => super::Ahead::Late(one[0]),
                    None => super::Ahead::Lost,
                })
            })?;
            publish(&self.parser);
            #[cfg(test)]
            late_signal();
            // A SIGWINCH that came before these bytes is read now, so `next_event` gives the resize before a click in
            // them, also in the middle of an input batch.
            read_signals();
            Ok(lost)
        }

        /// One read of keys. None when another job took the terminal after the last look, and the loss then stays for
        /// job control (`lose`). Linux refuses that read with SIGTTIN, and `refused` keeps the loss and makes the read
        /// give EINTR, so it gives nothing, as with no key. In an orphaned process group, Linux refuses it with EIO,
        /// and frn does not end on that error (`eio_is_loss`). frn also looks at the owner once after each read that
        /// gives nothing. A read with bytes, or one that finds none with EAGAIN, shows a
        /// terminal that works for frn (`tty_works`), so the EIO of a later handback is a first one again
        ///. Only a read counts for a read. EINTR reads as no key, so the caller tries
        /// again at its next wake.
        fn read_keys(tty: i32, buf: &mut [u8]) -> io::Result<Option<usize>> {
            crate::term::gate(tty);
            // SAFETY: `buf` is valid writable storage of `buf.len()` bytes.
            let n = unsafe { libc::read(tty, buf.as_mut_ptr().cast(), buf.len()) };
            // The error is read before the test step after the read, which makes calls of its own.
            let read = if n >= 0 { Ok(n as usize) } else { Err(io::Error::last_os_error()) };
            crate::term::gate_after(tty);
            let n = match read {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    tty_works(TtyOp::Read);
                    0
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => 0,
                Err(e) if e.raw_os_error() == Some(libc::EIO) => {
                    if !eio_refused(TtyOp::Read) {
                        return Err(e);
                    }
                    lose();
                    return Ok(None);
                }
                Err(e) => return Err(e),
            };
            if n > 0 {
                tty_works(TtyOp::Read);
            } else if crate::term::owner() == Some(false) {
                lose();
                return Ok(None);
            }
            Ok(Some(n))
        }
    }
}

#[cfg(feature = "desktop")]
pub use unix_io::child_mask;
#[cfg(feature = "git")]
pub use unix_io::child_mask_open;
#[cfg(test)]
pub(crate) use unix_io::{
    AFTER_SHORT_POLL, FAIL_POLL_ONCE, MAX_TAINT_CHUNKS, ReadyNow, TAINT_CHUNK_PIPE, TAINT_EMPTY_PIPE, late_signal,
    poll_ms_ceil, publish, tty_ready_until,
};
#[cfg(test)]
pub use unix_io::{
    BEFORE_POLL, LATE, LATE_WAKE, SAW_OPEN, SIGNAL, closed, eio_is_loss, set_queued, settle_epoch, stop_after,
};
#[cfg(test)]
pub use unix_io::{
    DEFAULT_AFTER_END, END_GAP, EXIT_KEPT, MID, Ready, SWAP_LATE, TTOU_OPEN, blocked_here, esc_timer,
    foreground_step_after, key_ready, leave_noted, mid_pass, refuse, test_set_of,
};
pub use unix_io::{
    TtyOp, UnixInput, block_signals, catch_signals, drop_stop, end_session, ended_by, esc_left, foreground_step,
    interrupting, job_pending, lose, other_owner, queued, read_signals, spawn, start, stop_here, stop_pending,
    take_cont, take_lost, with_endings_open,
};
pub use unix_io::{eio_refused, tty_works};

#[cfg(test)]
mod parser_regressions {
    use super::{
        Ahead, Duration, ESC_WAIT, InputEvent, Instant, KeyCode, KeyModifiers, VtParser, decode_paste, look_ahead,
    };

    fn events(max_paste: usize, chunks: &[&[u8]]) -> Vec<InputEvent> {
        let (mut parser, now) = (VtParser::new(max_paste), Instant::now());
        for chunk in chunks {
            parser.feed(chunk, now);
        }
        std::iter::from_fn(|| parser.next_event()).collect()
    }

    fn keys(chunks: &[&[u8]]) -> Vec<KeyCode> {
        events(64, chunks)
            .into_iter()
            .map(|ev| match ev {
                InputEvent::Key(key) => key.code,
                other => panic!("unexpected event {other:?}"),
            })
            .collect()
    }

    /// A scripted terminal: each byte with the time in ms when it comes, and a scripted clock.
    struct Script {
        start: Instant,
        ms: std::cell::Cell<u64>,
        bytes: std::cell::RefCell<std::collections::VecDeque<(u64, u8)>>,
        /// The ms after a byte of the look-ahead before the thread runs again.
        lag: std::cell::Cell<u64>,
        /// The ms that the thread pauses once, before the first look of the look-ahead.
        pause: std::cell::Cell<u64>,
        /// The ms after a wake of the main wait before the thread runs again.
        late: std::cell::Cell<u64>,
    }

    impl Script {
        fn new(sends: &[(u64, &[u8])]) -> Self {
            let bytes = sends.iter().flat_map(|&(ms, chunk)| chunk.iter().map(move |&b| (ms, b))).collect();
            let (ms, lag) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
            let (pause, late) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
            Self { start: Instant::now(), ms, bytes: std::cell::RefCell::new(bytes), lag, pause, late }
        }

        fn now(&self) -> Instant {
            self.start + Duration::from_millis(self.ms.get())
        }

        /// The first ms of the script at or after `at`.
        fn after(&self, at: Instant) -> u64 {
            at.duration_since(self.start).as_nanos().div_ceil(1_000_000) as u64
        }

        /// When the next byte comes.
        fn next(&self) -> Option<Instant> {
            self.bytes.borrow().front().map(|&(ms, _)| self.start + Duration::from_millis(ms))
        }

        /// A read of one chunk: each byte that came by now.
        fn chunk(&self) -> Vec<u8> {
            let mut bytes = self.bytes.borrow_mut();
            let mut out = Vec::new();
            while let Some(&(ms, b)) = bytes.front()
                && ms <= self.ms.get()
            {
                out.push(b);
                bytes.pop_front();
            }
            out
        }

        /// The read of `look_ahead`, as `key_ready` and a read. A byte that comes before `due` is within the wait. A
        /// look that starts at or after `due` takes a byte that is there as late. With no byte, the wait ends at `due`.
        fn one(&self, due: Instant) -> std::io::Result<Ahead> {
            self.ms.set(self.ms.get() + self.pause.take());
            let (now, next) = (self.now(), self.next());
            let mut bytes = self.bytes.borrow_mut();
            Ok(match next {
                Some(next) if now >= due && next <= now => Ahead::Late(bytes.pop_front().unwrap().1),
                Some(next) if now < due && next < due => {
                    self.ms.set(self.after(next.max(now)) + self.lag.get());
                    Ahead::Within(bytes.pop_front().unwrap().1)
                }
                _ if now >= due => Ahead::Over,
                _ => {
                    self.ms.set(self.after(due));
                    Ahead::Over
                }
            })
        }

        /// The reads of `UnixInput::drain_tty`: the wait of a start behind keys that ran starts again, then one chunk,
        /// whose first byte the poll of the main wait saw before the end `seen` of a wait, and the look-ahead after it.
        fn drain(&self, parser: &mut VtParser, seen: Option<Instant>) {
            parser.resume_wait(self.now());
            let chunk = self.chunk();
            if !chunk.is_empty() {
                parser.feed_seen(&chunk, self.now(), seen);
                assert!(!look_ahead(parser, || self.now(), |due| self.one(due)).unwrap());
            }
            parser.flush_esc(self.now());
        }

        /// The main loop in the order of `UnixInput`: a wait until the next byte or the end of an Escape wait, the
        /// reads, and the keys, which take `per_key` ms each, with the reads again when the queue is empty. A byte that
        /// comes before the end of the wait is within it, as the timer comes after the terminal in the poll, and the
        /// thread runs `late` ms after a wake. Gives each key with the time when it ran.
        fn run(&self, per_key: u64) -> Vec<(u64, (KeyCode, KeyModifiers))> {
            let mut parser = VtParser::new(64);
            let mut out = Vec::new();
            for _ in 0..1000 {
                if !parser.has_queued() {
                    // The reads of `wait` before its poll start the wait of a start behind keys again.
                    parser.resume_wait(self.now());
                    let (due, next) = (parser.esc_deadline(), self.next());
                    let Some(at) = next.into_iter().chain(due).min() else { return out };
                    if at <= self.now() {
                        self.drain(&mut parser, None);
                    } else {
                        let seen = due.filter(|&due| next.is_some_and(|next| next < due));
                        self.ms.set(self.after(at) + self.late.get());
                        if let (None, Some(due)) = (seen, due) {
                            // The timer ended before a byte came.
                            parser.flush_esc(self.now().max(due));
                        }
                        self.drain(&mut parser, seen);
                    }
                }
                while let Some(ev) = parser.next_event() {
                    let InputEvent::Key(key) = ev else { panic!("unexpected event {ev:?}") };
                    out.push((self.ms.get(), (key.code, key.modifiers)));
                    self.ms.set(self.ms.get() + per_key);
                    if !parser.has_queued() {
                        self.drain(&mut parser, None);
                    }
                }
            }
            panic!("the script did not end");
        }
    }

    #[test]
    fn a_key_before_an_escape_start_runs_within_one_escape_wait_while_the_terminal_keeps_sending() {
        // an arrow key and a new start come every 20 ms, so a start is open at the end of each chunk,
        // and the keys take 50 ms each. frn reads one byte past each start, so x runs within one Escape wait, and
        // no key waits for the end of the stream. The rest of each start waits in the kernel for the next read.
        let mut sends: Vec<(u64, &[u8])> = vec![(0, b"x\x1b")];
        sends.extend((1..=10).map(|i| (i * 20, &b"[Ay\x1b"[..])));
        sends.push((220, b"[B"));
        let ran = Script::new(&sends).run(50);
        let none = KeyModifiers::NONE;
        let mut want = vec![(KeyCode::Char('x'), none)];
        for _ in 0..10 {
            want.extend([(KeyCode::Up, none), (KeyCode::Char('y'), none)]);
        }
        want.push((KeyCode::Down, none));
        assert_eq!(ran.iter().map(|&(_, key)| key).collect::<Vec<_>>(), want);
        assert!(ran[0].0 <= ESC_WAIT.as_millis() as u64, "x ran at {} ms", ran[0].0);
    }

    #[test]
    fn a_continuation_ready_within_the_escape_wait_continues_its_start_when_frn_feeds_it_late() {
        // the look-ahead finds the `[` of an arrow key at 24 ms, within the Escape wait of the start,
        // and the thread runs again only at 26 ms, after the wait. The byte still continues the start, and the rest
        // of the key comes with the next read.
        let script = Script::new(&[(0, b"x\x1b"), (24, b"[A")]);
        script.lag.set(2);
        let keys: Vec<_> = script.run(50).into_iter().map(|(_, key)| key.0).collect();
        assert_eq!(keys, [KeyCode::Char('x'), KeyCode::Up]);
    }

    #[test]
    fn a_string_introducer_behind_slow_keys_keeps_later_typing_and_drops_a_reply() {
        // the look-ahead takes `]` behind `x`, and the key `x` takes 100 ms. Typing that comes
        // after the Escape wait is text, and `ESC ]` is an Alt chord. A reply whose next byte comes within the wait
        // is a control string, which frn drops.
        let keys = |sends: &[(u64, &[u8])]| -> Vec<_> {
            Script::new(sends).run(100).into_iter().map(|(_, key)| key).collect()
        };
        let (none, alt) = (KeyModifiers::NONE, KeyModifiers::ALT);
        let typed = keys(&[(0, b"x\x1b"), (5, b"]"), (80, b"ab")]);
        let char = |c| (KeyCode::Char(c), none);
        assert_eq!(typed, [char('x'), (KeyCode::Char(']'), alt), char('a'), char('b')]);
        let reply = keys(&[(0, b"x\x1b"), (5, b"]11;rgb:0/0/0\x1b\\"), (300, b"a")]);
        assert_eq!(reply, [char('x'), char('a')]);
    }

    #[test]
    fn a_string_introducer_within_the_escape_wait_gets_its_own_wait_for_its_reply() {
        // `]` comes at 24 ms, within the Escape wait of the start, and the reply body at 30 ms, after
        // that wait but within the wait of the introducer. The key `x` takes 100 ms. The reply is a control string,
        // and typing after the wait of the introducer is text.
        let keys = |sends: &[(u64, &[u8])]| -> Vec<_> {
            Script::new(sends).run(100).into_iter().map(|(_, key)| key).collect()
        };
        let char = |c| (KeyCode::Char(c), KeyModifiers::NONE);
        let reply = keys(&[(0, b"x\x1b"), (24, b"]"), (30, b"11;rgb:0/0/0\x1b\\"), (300, b"a")]);
        assert_eq!(reply, [char('x'), char('a')]);
        let typed = keys(&[(0, b"x\x1b"), (24, b"]"), (60, b"ab")]);
        assert_eq!(typed, [char('x'), (KeyCode::Char(']'), KeyModifiers::ALT), char('a'), char('b')]);
    }

    #[test]
    fn a_reply_within_the_escape_wait_stays_a_control_string_when_the_thread_runs_late_after_its_introducer() {
        // the whole reply comes at 24 ms, within the Escape wait, and the thread runs again only
        // 30 ms after the look-ahead saw `]`, after the wait of the introducer too. The poll sees the end of that wait
        // with the next byte, so frn holds the bytes. The reply ends with ST, so frn drops it, also
        // when the key `x` runs before its rest. Typing after it is text.
        let script = Script::new(&[(0, b"x\x1b"), (24, b"]11;rgb:0/0/0\x1b\\"), (300, b"a")]);
        script.lag.set(30);
        let keys: Vec<_> = script.run(100).into_iter().map(|(_, key)| key.0).collect();
        assert_eq!(keys, [KeyCode::Char('x'), KeyCode::Char('a')]);
    }

    #[test]
    fn a_late_thread_after_an_introducer_keeps_later_typing_and_drops_a_reply() {
        // `]` comes at 24 ms, within the Escape wait, and the thread runs again only at 80 ms, after the
        // wait of the introducer too. Typing from 70 ms is there then, as is a reply that came at 24 ms. frn cannot
        // tell them apart by time, so it holds the bytes. The typing runs after the Alt chord when no byte comes for an
        // Escape wait, and the reply ends with ST, so frn drops it.
        let keys = |sends: &[(u64, &[u8])]| -> Vec<_> {
            let script = Script::new(sends);
            script.lag.set(56);
            script.run(100).into_iter().map(|(_, key)| key).collect()
        };
        let char = |c| (KeyCode::Char(c), KeyModifiers::NONE);
        let typed = keys(&[(0, b"x\x1b"), (24, b"]"), (70, b"ab")]);
        assert_eq!(typed, [char('x'), (KeyCode::Char(']'), KeyModifiers::ALT), char('a'), char('b')]);
        let reply = keys(&[(0, b"x\x1b"), (24, b"]11;rgb:0/0/0\x1b\\"), (300, b"a")]);
        assert_eq!(reply, [char('x'), char('a')]);
    }

    #[test]
    fn a_byte_that_the_main_wait_sees_within_an_escape_wait_continues_its_start_when_the_thread_runs_late() {
        // a start comes with no key before it, so the main wait looks for its next byte. The poll
        // sees that byte at 24 ms, within the Escape wait, and the thread runs only at 30 ms. The byte continues the
        // start: the arrow key is a key, and the reply is a control string when its rest comes within the Escape wait
        // of its last part. Typing after the wait is text after the Alt chord.
        let keys = |sends: &[(u64, &[u8])]| -> Vec<_> {
            let script = Script::new(sends);
            script.late.set(6);
            script.run(10).into_iter().map(|(_, key)| key).collect()
        };
        let char = |c| (KeyCode::Char(c), KeyModifiers::NONE);
        assert_eq!(keys(&[(0, b"\x1b"), (24, b"[A")]), [(KeyCode::Up, KeyModifiers::NONE)]);
        let reply = keys(&[(0, b"\x1b]"), (24, b"11;rgb:0/0"), (40, b"/0\x1b\\"), (300, b"a")]);
        assert_eq!(reply, [char('a')]);
        let typed = keys(&[(0, b"\x1b]"), (40, b"ab")]);
        assert_eq!(typed, [(KeyCode::Char(']'), KeyModifiers::ALT), char('a'), char('b')]);
    }

    #[test]
    fn a_key_after_the_escape_wait_is_no_alt_chord_when_the_look_ahead_starts_its_look_late() {
        // the thread pauses 95 ms before the first look of the look-ahead, and `y` comes at
        // 80 ms, after the Escape wait. A look that starts after the wait takes no byte, so the Escape is a key and
        // `y` is text.
        let script = Script::new(&[(0, b"x\x1b"), (80, b"y")]);
        script.pause.set(95);
        let keys: Vec<_> = script.run(10).into_iter().map(|(_, key)| key).collect();
        let none = KeyModifiers::NONE;
        assert_eq!(keys, [(KeyCode::Char('x'), none), (KeyCode::Esc, none), (KeyCode::Char('y'), none)]);
    }

    #[test]
    fn a_start_behind_keys_gets_its_escape_wait_again_once_after_the_keys_ran() {
        // the look-ahead reads an ESC that starts a new sequence behind keys. Its rest waits in the
        // kernel while the keys run, so its Escape wait starts again after them, once. A start with no keys ahead,
        // and a start whose keys still wait, keep their wait. The look-ahead reads up to the end of the wait of the
        // first start, so `x` runs at 25 ms. A string introducer does not get its wait again.
        let ran = Script::new(&[(0, b"x\x1b"), (10, b"\x1b"), (40, b"[A")]).run(50);
        let none = KeyModifiers::NONE;
        assert_eq!(ran, [(25, (KeyCode::Char('x'), none)), (75, (KeyCode::Esc, none)), (125, (KeyCode::Up, none))]);
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let rest = |intro: &[u8], keys_ran: bool, resumes: &[u64], now: u64| {
            let mut parser = VtParser::new(64);
            parser.feed(intro, at(0));
            if keys_ran {
                assert!(parser.next_event().is_some());
            }
            for &ms in resumes {
                parser.resume_wait(at(ms));
            }
            parser.esc_timeout(at(now))
        };
        let ms = |n| Some(Duration::from_millis(n));
        assert_eq!(rest(b"x\x1b", true, &[100], 100), Some(ESC_WAIT));
        assert_eq!(rest(b"x\x1b]", true, &[100], 100), Some(Duration::ZERO));
        assert_eq!(rest(b"x\x1b", true, &[100, 110], 110), ms(15));
        assert_eq!(rest(b"\x1b", false, &[10], 10), ms(15));
        assert_eq!(rest(b"x\x1b", false, &[10], 10), ms(15));
    }

    #[test]
    fn an_escape_whose_wait_is_over_ends_before_the_next_key() {
        // a lone ESC that is due when the next bytes come is an Escape, and the bytes are keys of
        // their own. A byte in the window still makes an Alt chord.
        let keys_after = |after: Duration| {
            let (mut parser, start) = (VtParser::new(64), Instant::now());
            parser.feed(b"\x1b", start);
            parser.feed(b"x", start + after);
            std::iter::from_fn(|| parser.next_event())
                .map(|ev| match ev {
                    InputEvent::Key(key) => (key.code, key.modifiers),
                    other => panic!("unexpected event {other:?}"),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            keys_after(ESC_WAIT + Duration::from_millis(15)),
            [(KeyCode::Esc, KeyModifiers::NONE), (KeyCode::Char('x'), KeyModifiers::NONE)]
        );
        assert_eq!(keys_after(ESC_WAIT / 2), [(KeyCode::Char('x'), KeyModifiers::ALT)]);
    }

    fn framed(head: &[u8], fill: u8, n: usize, tail: &[u8]) -> Vec<u8> {
        let mut out = head.to_vec();
        out.resize(head.len() + n, fill);
        out.extend_from_slice(tail);
        out
    }

    /// The keys of `chunks`, each fed at its ms, when the Escape waits end after the last chunk.
    fn timed(chunks: &[(u64, &[u8])]) -> Vec<(KeyCode, KeyModifiers)> {
        let (mut parser, start) = (VtParser::new(64), Instant::now());
        for &(ms, chunk) in chunks {
            parser.feed(chunk, start + Duration::from_millis(ms));
        }
        parser.flush_esc(start + Duration::from_secs(10));
        std::iter::from_fn(|| parser.next_event())
            .map(|ev| match ev {
                InputEvent::Key(key) => (key.code, key.modifiers),
                other => panic!("unexpected event {other:?}"),
            })
            .collect()
    }

    fn one(bytes: &[u8]) -> (KeyCode, KeyModifiers) {
        timed(&[(0, bytes)])[0]
    }

    fn alt(c: u8) -> (KeyCode, KeyModifiers) {
        match super::parse_single(&[c], KeyModifiers::ALT) {
            super::ParseAction::Emit(InputEvent::Key(key)) => (key.code, key.modifiers),
            _ => panic!("no Alt chord for {c}"),
        }
    }

    #[test]
    fn lone_string_introducers_expire_as_alt_chords() {
        let start = Instant::now();
        for c in *b"]P_^" {
            let chord = alt(c);
            assert_eq!(chord.0, KeyCode::Char(char::from(c)));
            assert!(chord.1.contains(KeyModifiers::ALT));
            assert_eq!(timed(&[(0, &[0x1b, c]), (30, b"x")]), [chord, one(b"x")]);
            let mut parser = VtParser::new(64);
            parser.feed(&[0x1b, c], start);
            assert_eq!(parser.esc_timeout(start), Some(ESC_WAIT));
            assert!(!parser.flush_esc(start + Duration::from_millis(24)));
            assert!(parser.flush_esc(start + ESC_WAIT));
            assert!(matches!(parser.next_event(), Some(InputEvent::Key(k)) if (k.code, k.modifiers) == chord));
            assert_eq!(parser.esc_timeout(start + ESC_WAIT), None);
        }
    }

    #[test]
    fn ctrl_q_stays_immediate_beside_ambiguous_introducer() {
        let (chord, ctrl_q, x) = (alt(b']'), one(b"\x11"), one(b"x"));
        assert_eq!(timed(&[(0, b"\x1b]\x11x")]), [chord, ctrl_q, x]);
        assert_eq!(timed(&[(0, b"\x1b]"), (10, b"\x11")]), [chord, ctrl_q]);
        assert_eq!(timed(&[(0, b"\x1b]"), (40, b"\x11")]), [chord, ctrl_q]);
    }

    #[test]
    fn bytes_after_an_introducer_that_frn_cannot_date_within_its_wait_are_held_until_they_show_a_reply_or_typing() {
        // the bytes after `ESC ]` come after its wait, or frn cannot tell, so it holds them. A BEL or
        // an ST shows a reply, which frn drops, and the key after it is a key. Another control key (also a busy
        // Ctrl-Q), an Escape sequence, a long run or an Escape wait with no byte shows typing, which runs after the Alt
        // chord, in order.
        let start = Instant::now();
        let keys = |sends: &[(u64, &[u8])], end: u64| {
            let mut parser = VtParser::new(64);
            for &(ms, chunk) in sends {
                parser.feed(chunk, start + Duration::from_millis(ms));
            }
            parser.flush_esc(start + Duration::from_millis(end));
            std::iter::from_fn(|| parser.next_event())
                .map(|ev| match ev {
                    InputEvent::Key(key) => (key.code, key.modifiers),
                    other => panic!("unexpected event {other:?}"),
                })
                .collect::<Vec<_>>()
        };
        let (chord, a, b) = (alt(b']'), one(b"a"), one(b"b"));
        // The bytes start with a digit, which can start a reply, so frn holds them.
        let open: (u64, &[u8]) = (0, b"\x1b]");
        let d = one(b"1");
        assert!(keys(&[open, (40, b"1ab")], 64).is_empty(), "the typing ran before the end of its wait");
        assert_eq!(keys(&[open, (40, b"1ab")], 65), [chord, d, a, b]);
        assert_eq!(keys(&[open, (40, b"1ab"), (45, b"\x11")], 45), [chord, d, a, b, one(b"\x11")]);
        assert_eq!(keys(&[open, (40, b"1a\r")], 40), [chord, d, a, one(b"\r")]);
        assert_eq!(keys(&[open, (40, b"1a\x7f")], 40), [chord, d, a, one(b"\x7f")]);
        assert_eq!(keys(&[open, (40, b"1a\x1b[A")], 40), [chord, d, a, one(b"\x1b[A")]);
        assert_eq!(keys(&[open, (40, b"11;rgb:0/0/0\x07b")], 40), [b]);
        assert_eq!(keys(&[open, (40, b"11;rgb:0/0/0\x1b"), (41, b"\\b")], 41), [b]);
        let body = [b"1".as_slice(), &[b'a'; 300]].concat();
        let long = keys(&[open, (40, &body)], 40);
        assert_eq!((long.len(), long[0], long[1], long[301]), (302, chord, d, a));
        // bytes that frn cannot date meet the first-byte check too, so typing and a bound
        // Ctrl-G after an expired introducer are keys at once.
        assert_eq!(keys(&[open, (40, b"x\x07")], 40), [chord, one(b"x"), one(b"\x07")]);
    }

    #[test]
    fn an_introducer_with_an_empty_body_is_typing() {
        // no reply has an empty body, so `Esc` `]` and a legacy `Ctrl-G` are the
        // Alt chord and Go to Line, and an ST right after an introducer is two Alt chords.
        let x = one(b"x");
        assert_eq!(timed(&[(0, b"\x1b]\x07x")]), [alt(b']'), one(b"\x07"), x]);
        assert_eq!(timed(&[(0, b"\x1b_\x1b"), (10, b"\\x")]), [alt(b'_'), alt(b'\\'), x]);
    }

    #[test]
    fn a_string_drops_only_when_its_parts_come_within_the_escape_wait_and_end_with_bel_or_st() {
        // frn drops a reply only at its BEL or ST. A part that comes after a gap of more than
        // `ESC_WAIT` shows typing, so the bytes come back as keys after the Alt chord.
        let y = one(b"y");
        assert_eq!(timed(&[(0, b"\x1b]11;rgb"), (20, b":0/0"), (40, b"/0\x1b"), (45, b"\\y")]), [y]);
        assert_eq!(timed(&[(0, b"\x1bP1$r"), (20, b"0m"), (40, b"\x07y")]), [y]);
        let split = timed(&[(0, b"\x1b]0;t"), (100, b"x")]);
        assert_eq!(split, [alt(b']'), one(b"0"), one(b";"), one(b"t"), one(b"x")]);
    }

    #[test]
    fn separate_keys_that_a_busy_frn_reads_as_a_string_start_come_back_as_keys() {
        // `Esc`, `]` and `x` that a busy frn reads in one chunk start a
        // string. The typing after them is not dropped: it comes back as keys after the Alt chord, and a control key
        // comes at once.
        let open: (u64, &[u8]) = (0, b"\x1b]x");
        let (chord, x) = (alt(b']'), one(b"x"));
        assert_eq!(timed(&[open, (75, b"y"), (150, b"z")]), [chord, x, one(b"y"), one(b"z")]);
        assert_eq!(timed(&[open, (5, b"\x18")]), [chord, x, one(b"\x18")]);
        assert_eq!(timed(&[open, (5, b"\x1a")]), [chord, x, one(b"\x1a")]);
        assert_eq!(timed(&[open, (5, b"\x11")]), [chord, x, one(b"\x11")]);
        assert_eq!(timed(&[(0, b"\x1b]\x1a")]), [chord, one(b"\x1a")], "Ctrl-Z right after the chord is a key");
        assert_eq!(timed(&[(0, b"\x1b]\x18")]), [chord, one(b"\x18")], "Ctrl-X right after the chord is a key");
        // a first byte that starts no reply runs at once, so a bound Ctrl-G after it is a key.
        let ctrl_g = one(b"\x07");
        assert_eq!(timed(&[(0, b"\x1b]x\x07")]), [chord, x, ctrl_g]);
        assert_eq!(timed(&[(0, b"\x1bPx\x07")]), [alt(b'P'), x, ctrl_g]);
        assert_eq!(timed(&[(0, b"\x1b_x\x07")]), [alt(b'_'), x, ctrl_g]);
        assert_eq!(timed(&[(0, b"\x1b^1\x07")]), [alt(b'^'), one(b"1"), ctrl_g]);
    }

    #[test]
    fn an_overlong_string_comes_back_as_keys() {
        // A body longer than `MAX_SEQ_BYTES` shows typing, so the bytes come back as keys after
        // the Alt chord, and the bytes after the cap are keys too.
        let got = keys(&[&framed(b"\x1b]1", b'a', 300, b"\x07x")]);
        assert_eq!(
            (got.len(), got[0], got[1], got[2], got[303]),
            (304, KeyCode::Char(']'), KeyCode::Char('1'), KeyCode::Char('a'), KeyCode::Char('x'))
        );
    }

    #[test]
    fn overlong_csi_discards_to_final() {
        assert_eq!(keys(&[&framed(b"\x1b[", b'1', 400, b"mx")]), [KeyCode::Char('x')]);
        assert_eq!(keys(&[&framed(b"\x1b[", b';', 400, b"\x1b[A")]), [KeyCode::Up]);
    }

    #[test]
    fn linux_console_function_keys() {
        assert_eq!(keys(&[b"\x1b[[Ax\x1b[[E"]), [KeyCode::F(1), KeyCode::Char('x'), KeyCode::F(5)]);
    }

    #[test]
    fn partial_paste_markers_are_data_at_every_read_boundary() {
        let text = "ab\x1b[20x\x1b\x1b[201";
        let bytes = format!("\x1b[200~{text}\x1b[201~");
        for i in 0..=bytes.len() {
            let parts = [&bytes.as_bytes()[..i], &bytes.as_bytes()[i..]];
            assert_eq!(events(text.len(), &parts), [InputEvent::Paste(text.into())]);
            assert_eq!(events(text.len() - 1, &parts), [InputEvent::PasteTooLarge]);
        }
        // Discard keys after either paste, but retain the second paste and focus change.
        assert_eq!(
            events(1, &[b"\x1b[200~ab\x1b[201~x\x1b[200~z\x1b[201~y\x1b[I"]),
            [
                InputEvent::PasteTooLarge,
                InputEvent::Paste("z".into()),
                InputEvent::FocusGained,
                InputEvent::PasteKeysIgnored(2)
            ]
        );
    }

    #[test]
    fn invalid_utf8_paste_is_bounded_after_replacement() {
        let paste = framed(b"\x1b[200~", 0xff, 8, b"\x1b[201~");
        let evs = events(8, &[&paste, b"x"]);
        assert!(
            matches!(evs.as_slice(), [InputEvent::PasteTooLarge, InputEvent::Key(k)] if k.code == KeyCode::Char('x'))
        );
        // Trailing keys arriving in the same feed() as the paste end marker are dropped.
        let injected = framed(b"\x1b[200~", 0xff, 8, b"\x1b[201~x");
        assert_eq!(events(8, &[&injected]), [InputEvent::PasteTooLarge, InputEvent::PasteKeysIgnored(1)]);
        assert_eq!(events(8, &[b"\x1b[200~abc\xffde\x1b[201~"]), [InputEvent::Paste("abc\u{FFFD}de".into())]);
        assert_eq!(decode_paste(vec![0xff; 3], 9).as_deref(), Some("\u{FFFD}\u{FFFD}\u{FFFD}"));
        assert_eq!(decode_paste(vec![0xff; 3], 8), None);
    }

    #[cfg(feature = "extras")]
    #[test]
    fn paste_taint_drops_forged_sgr_mouse_events_and_keeps_focus() {
        let mut p = VtParser::new(1024);
        let now = Instant::now();
        // Same-feed forged paste end followed by SGR mouse press + release + FocusGained + key.
        p.feed(b"\x1b[200~ok\x1b[201~\x1b[<0;5;2M\x1b[<0;5;2m\x1b[Ix", now);
        let evs: Vec<InputEvent> = std::iter::from_fn(|| p.next_event()).collect();
        assert_eq!(
            evs,
            [InputEvent::Paste("ok".into()), InputEvent::FocusGained, InputEvent::PasteKeysIgnored(3)],
            "same-feed SGR press+release and key must be dropped while FocusGained survives: {evs:?}"
        );
        // Subsequent tainted chunk with SGR mouse press+release and FocusLost: mouse dropped, FocusLost kept.
        let dropped = p.feed_tainted(b"\x1b[<0;10;4M\x1b[<0;10;4m\x1b[O", now + Duration::from_millis(10));
        assert_eq!(dropped, 2, "tainted SGR press+release must count as 2 dropped events");
        let evs2: Vec<InputEvent> = std::iter::from_fn(|| p.next_event()).collect();
        assert_eq!(evs2, [InputEvent::FocusLost]);
    }
}
