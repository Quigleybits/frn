//! The P1 syntax colors: a small built-in set for Rust, Python, Markdown, JSON, TOML and shell, with no crate.
//! Each line starts in the state that the line before it ends in, so a block comment or a code fence can span lines.
#[cfg(not(feature = "extras"))]
use std::path::Path;
#[cfg(not(feature = "extras"))]
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(feature = "extras"), allow(dead_code))]
pub enum Token {
    Plain,
    /// A keyword or a Markdown heading.
    Word,
    Str,
    Comment,
    /// Markdown code.
    Code,
}

#[cfg(feature = "extras")]
mod imp {
    use super::Token;
    use std::path::Path;
    use std::rc::Rc;

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub enum State {
        #[default]
        Normal,
        Block,
        Str(char),
        Triple(char),
        /// A Rust raw string that ends at a quote and this many `#`.
        Raw(usize),
        /// A Markdown code fence of this mark and length.
        Fence(char, usize),
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Lang {
        Rust,
        Python,
        Markdown,
        Json,
        Toml,
        Shell,
    }

    struct Rules {
        comment: &'static str,
        /// `#` starts a comment only at the line start or after a space, as in shell (`$#` is not a comment).
        comment_after_space: bool,
        block: bool,
        quotes: &'static str,
        triple: bool,
        /// A string with these quotes goes on to the next line.
        multiline: bool,
        /// Keywords as `key`s, sorted.
        words: &'static [u64],
    }

    /// A word's bytes in big-endian order, zero-padded at the right, so keys sort as the words do and words
    /// without a zero byte have distinct keys. `None` for an empty word or one longer than 8 bytes.
    const fn key(w: &[u8]) -> Option<u64> {
        if w.is_empty() || w.len() > 8 {
            return None;
        }
        let (mut k, mut i) = (0u64, 0);
        while i < w.len() {
            k = (k << 8) | w[i] as u64;
            i += 1;
        }
        Some(k << (8 * (8 - w.len())))
    }

    /// Keys of keywords, checked when compiling to be ASCII identifiers of 1 to 8 bytes, sorted and unique.
    const fn keys<const N: usize>(words: [&str; N]) -> [u64; N] {
        let mut out = [0; N];
        let mut i = 0;
        while i < N {
            let w = words[i].as_bytes();
            let mut j = 0;
            while j < w.len() {
                assert!(w[j].is_ascii_alphanumeric() || w[j] == b'_', "a keyword is not an ASCII identifier");
                j += 1;
            }
            let Some(k) = key(w) else { panic!("a keyword is empty or longer than 8 bytes") };
            assert!(i == 0 || out[i - 1] < k, "keywords are not sorted and unique");
            out[i] = k;
            i += 1;
        }
        out
    }

    /// The keys of sorted keyword literals, as a `&'static [u64]`.
    macro_rules! keywords {
    ($($w:literal),* $(,)?) => {{
        const KEYS: &[u64] = &keys([$($w),*]);
        KEYS
    }};
}

    const RUST: Rules = Rules {
        comment: "//",
        comment_after_space: false,
        block: true,
        quotes: "\"",
        triple: false,
        multiline: true,
        words: keywords![
            "Self", "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
            "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
            "return", "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while",
        ],
    };
    const PYTHON: Rules = Rules {
        comment: "#",
        comment_after_space: false,
        block: false,
        quotes: "\"'",
        triple: true,
        multiline: false,
        words: keywords![
            "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def",
            "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
            "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
        ],
    };
    const SHELL: Rules = Rules {
        comment: "#",
        comment_after_space: true,
        block: false,
        quotes: "\"'",
        triple: false,
        multiline: true,
        words: keywords![
            "case", "do", "done", "elif", "else", "esac", "export", "fi", "for", "function", "if", "in", "local",
            "return", "then", "until", "while",
        ],
    };
    const TOML: Rules = Rules {
        comment: "#",
        comment_after_space: false,
        block: false,
        quotes: "\"'",
        triple: true,
        multiline: false,
        words: keywords!["false", "true"],
    };
    const JSON: Rules = Rules {
        comment: "",
        comment_after_space: false,
        block: false,
        quotes: "\"",
        triple: false,
        multiline: false,
        words: keywords!["false", "null", "true"],
    };

    pub fn lang(path: &Path) -> Option<Lang> {
        let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
        Some(match ext {
            "rs" => Lang::Rust,
            "py" => Lang::Python,
            "md" | "markdown" => Lang::Markdown,
            "json" => Lang::Json,
            "toml" => Lang::Toml,
            "sh" | "bash" | "zsh" | "bashrc" | "zshrc" | "profile" => Lang::Shell,
            _ => return None,
        })
    }

    fn rules_for(lang: Lang) -> &'static Rules {
        match lang {
            Lang::Rust => &RUST,
            Lang::Python => &PYTHON,
            Lang::Json => &JSON,
            Lang::Toml => &TOML,
            Lang::Shell => &SHELL,
            Lang::Markdown => &JSON,
        }
    }

    /// Matches `char::is_whitespace` for all ASCII bytes, including vertical tab (0x0b).
    #[inline]
    fn is_ascii_ws(b: u8) -> bool {
        b.is_ascii_whitespace() || b == 0x0b
    }

    /// Zero-allocation ending `State` scanner for skipped lines, with rules hoisted by `advance_states`.
    #[inline(never)]
    fn state_after_code(lang: Lang, rules: &Rules, cmt: &[u8], cmt0: u8, text: &str, mut state: State) -> State {
        let b = text.as_bytes();
        if lang == Lang::Toml && state == State::Normal && text.trim_start().starts_with('[') {
            return state;
        }
        let mut i = 0;
        while i < b.len() {
            let ch = b[i];
            match state {
                State::Block => match b[i..].windows(2).position(|w| w == b"*/") {
                    Some(rel) => {
                        state = State::Normal;
                        i += rel + 2;
                    }
                    None => break,
                },
                State::Triple(q) => {
                    let qb = q as u8;
                    if b[i..].starts_with(&[qb; 3]) {
                        state = State::Normal;
                        i += 3;
                    } else if ch == b'\\' && qb == b'"' {
                        i = (i + 2).min(b.len());
                    } else {
                        i += 1;
                    }
                }
                State::Raw(n) => match b[i..].iter().position(|&x| x == b'"') {
                    Some(rel) => {
                        let q = i + rel;
                        let closes = b[q + 1..].iter().take(n).take_while(|&&x| x == b'#').count() == n;
                        if closes {
                            state = State::Normal;
                            i = q + n + 1;
                        } else {
                            i = q + 1;
                        }
                    }
                    None => break,
                },
                State::Str(q) => {
                    let (qb, esc) = (q as u8, q == '"' || lang == Lang::Python);
                    while i < b.len() {
                        let c = b[i];
                        if esc && c == b'\\' && i + 1 < b.len() {
                            i += 2;
                        } else if c == qb {
                            (state, i) = (State::Normal, i + 1);
                            break;
                        } else {
                            i += 1;
                        }
                    }
                }
                State::Normal | State::Fence(..) => {
                    let span = i;
                    let Some(rel) = b[i..].iter().position(|&c| c == cmt0 || c == b'"' || c == b'\'') else { break };
                    i += rel;
                    let ch = b[i];
                    if ch == cmt0 {
                        if cmt.len() == 1 || (i + 1 < b.len() && b[i + 1] == cmt[1]) {
                            let space = !rules.comment_after_space
                                || i == 0
                                || is_ascii_ws(b[i - 1])
                                || (b[i - 1] >= 0x80 && text[..i].chars().next_back().is_some_and(char::is_whitespace));
                            if space {
                                break;
                            }
                        } else if rules.block && i + 1 < b.len() && b[i + 1] == b'*' {
                            (state, i) = (State::Block, i + 2);
                            continue;
                        }
                        i += 1;
                    } else if rules.triple && i + 2 < b.len() && b[i + 1] == ch && b[i + 2] == ch {
                        (state, i) = (State::Triple(char::from(ch)), i + 3);
                    } else if lang == Lang::Rust && ch == b'\'' {
                        if b.get(i + 1) == Some(&b'\\') {
                            let mut chars = text[i + 2..].char_indices();
                            let close = chars.next().and_then(|_| chars.take(9).find(|&(_, c)| c == '\''));
                            i = close.map_or(i + 1, |(rel, _)| i + 2 + rel + 1);
                        } else {
                            let mut chars = text[i + 1..].chars();
                            let close = chars.next().filter(|_| chars.next() == Some('\''));
                            i += close.map_or(1, |c| 2 + c.len_utf8());
                        }
                    } else if lang == Lang::Rust {
                        let (raw, n) = if i > span && matches!(b[i - 1], b'#' | b'r') {
                            raw_prefix(text, b, span, i)
                        } else {
                            (false, 0)
                        };
                        (state, i) = (if raw { State::Raw(n) } else { State::Str('"') }, i + 1);
                    } else {
                        (state, i) = (State::Str(char::from(ch)), i + 1);
                    }
                }
            }
        }
        if matches!(state, State::Str(_)) && !rules.multiline {
            state = State::Normal;
        }
        state
    }

    /// Cap per-line syntax token allocation at 64 KiB so multi-megabyte minified lines render as plain text while still
    /// advancing multi-line lexer state accurately via zero-allocation byte scanning.
    pub(super) const MAX_LEX_LINE: usize = 65_536;

    #[inline]
    fn state_after_markdown(l: &str, st: State) -> State {
        let trimmed = l.trim_start();
        let mark = trimmed.as_bytes().first().copied().filter(|&m| m == b'`' || m == b'~').map(char::from);
        let run = mark.map_or(0, |m| trimmed.bytes().take_while(|&x| x == m as u8).count());
        match (st, mark) {
            (State::Fence(m, n), _) if mark == Some(m) && run >= n && trimmed[run..].trim().is_empty() => State::Normal,
            (State::Fence(..), _) => st,
            (_, Some(m)) if run >= 3 => State::Fence(m, run),
            _ => State::Normal,
        }
    }

    fn state_after_line(lang: Lang, l: &str, st: State) -> State {
        match lang {
            Lang::Json => State::Normal,
            Lang::Markdown => state_after_markdown(l, st),
            _ => {
                let rules = rules_for(lang);
                let cmt = rules.comment.as_bytes();
                let cmt0 = cmt.first().copied().unwrap_or(0);
                state_after_code(lang, rules, cmt, cmt0, l, st)
            }
        }
    }

    #[inline(never)]
    fn advance_states(lang: Lang, lines: &[String], starts: &mut Vec<State>, upto: usize) {
        let from = starts.len() - 1;
        if lang == Lang::Json {
            return starts.resize(upto + 1, State::Normal);
        }
        starts.reserve(upto - from);
        let mut st = starts[from];
        if lang == Lang::Markdown {
            for l in &lines[from..upto] {
                st = state_after_markdown(l, st);
                starts.push(st);
            }
            return;
        }
        let (rules, cmt) = (rules_for(lang), rules_for(lang).comment.as_bytes());
        let cmt0 = cmt.first().copied().unwrap_or(0);
        for l in &lines[from..upto] {
            st = state_after_code(lang, rules, cmt, cmt0, l, st);
            starts.push(st);
        }
    }

    #[cfg(test)]
    pub fn state_after(lang: Lang, text: &str, state: State) -> State {
        let mut starts = vec![state];
        advance_states(lang, &[text.to_string()], &mut starts, 1);
        starts[1]
    }

    #[inline]
    fn raw_prefix(text: &str, bytes: &[u8], span: usize, quote: usize) -> (bool, usize) {
        let mut end = quote;
        while end > span && bytes[end - 1] == b'#' {
            end -= 1;
        }
        let hashes = quote - end;
        if hashes > 255 || end == span || bytes[end - 1] != b'r' {
            return (false, hashes);
        }
        let mut start = end - 1;
        if start > span && matches!(bytes[start - 1], b'b' | b'c') {
            start -= 1;
        }
        let boundary = start == span || {
            let prev = bytes[start - 1];
            if prev.is_ascii() {
                !prev.is_ascii_alphanumeric() && prev != b'_'
            } else {
                text[span..start].chars().next_back().is_none_or(|c| !c.is_alphanumeric() && c != '_')
            }
        };
        (boundary, hashes)
    }

    enum Source<'a> {
        Ascii(&'a [u8]),
        Unicode(Vec<char>),
    }

    impl Source<'_> {
        fn get(&self, i: usize) -> Option<char> {
            match self {
                Self::Ascii(s) => s.get(i).copied().map(char::from),
                Self::Unicode(s) => s.get(i).copied(),
            }
        }

        fn at(&self, i: usize, p: &[u8]) -> bool {
            match self {
                Self::Ascii(s) => s[i..].starts_with(p),
                Self::Unicode(s) => p.iter().enumerate().all(|(j, &b)| s.get(i + j) == Some(&char::from(b))),
            }
        }

        fn is_ws(&self, i: usize) -> bool {
            match self {
                Self::Ascii(s) => is_ascii_ws(s[i]),
                Self::Unicode(s) => s[i].is_whitespace(),
            }
        }

        fn ident_end(&self, mut i: usize) -> usize {
            match self {
                Self::Ascii(s) => {
                    while i < s.len() && (s[i].is_ascii_alphanumeric() || s[i] == b'_') {
                        i += 1;
                    }
                }
                Self::Unicode(s) => {
                    while i < s.len() && (s[i].is_alphanumeric() || s[i] == '_') {
                        i += 1;
                    }
                }
            }
            i
        }

        fn plain_end(&self, mut i: usize, cmt0: u8) -> usize {
            if let Self::Ascii(s) = self {
                while i < s.len() {
                    let b = s[i];
                    if b == cmt0 || b == b'"' || b == b'\'' || b.is_ascii_alphanumeric() || b == b'_' {
                        break;
                    }
                    i += 1;
                }
            }
            i
        }

        fn keyword(&self, start: usize, end: usize) -> Option<u64> {
            match self {
                Self::Ascii(s) => key(&s[start..end]),
                Self::Unicode(s) => {
                    let mut buf = [0; 8];
                    let dst = buf.get_mut(..end - start)?;
                    for (d, &c) in dst.iter_mut().zip(&s[start..end]) {
                        *d = u8::try_from(c).ok().filter(u8::is_ascii)?;
                    }
                    key(dst)
                }
            }
        }
    }

    const RAW_KEYS: [u64; 3] = keys(["br", "cr", "r"]);

    /// The tokens of the characters of one line, and the state that the next line starts in.
    #[inline(never)]
    pub fn line(lang: Lang, text: &str, mut state: State) -> (Vec<Token>, State) {
        if lang == Lang::Markdown {
            return markdown(text, state);
        }
        if lang == Lang::Toml && state == State::Normal && text.trim_start().starts_with('[') {
            let len = if text.is_ascii() { text.len() } else { text.chars().count() };
            return (vec![Token::Word; len], state);
        }
        let source =
            if text.is_ascii() { Source::Ascii(text.as_bytes()) } else { Source::Unicode(text.chars().collect()) };
        let len = match &source {
            Source::Ascii(s) => s.len(),
            Source::Unicode(s) => s.len(),
        };
        let rules = rules_for(lang);
        let (cmt, quotes) = (rules.comment.as_bytes(), rules.quotes.as_bytes());
        let cmt0 = cmt.first().copied().unwrap_or(0);
        let mut t = vec![Token::Plain; len];
        let mut i = 0;
        while let Some(ch) = source.get(i) {
            match state {
                State::Block => {
                    let close = match &source {
                        Source::Ascii(s) => s[i..].windows(2).position(|w| w == b"*/"),
                        Source::Unicode(s) => s[i..].windows(2).position(|w| w == ['*', '/']),
                    };
                    let end = close.map_or(len, |rel| i + rel + 2);
                    t[i..end].fill(Token::Comment);
                    (state, i) = (if close.is_some() { State::Normal } else { state }, end);
                }
                State::Triple(q) => {
                    let closes = source.at(i, &[q as u8; 3]);
                    let end = (i + if closes { 3 } else { 1 + usize::from(ch == '\\' && q == '"') }).min(len);
                    t[i..end].fill(Token::Str);
                    (state, i) = (if closes { State::Normal } else { state }, end);
                }
                State::Raw(n) => {
                    let quote = match &source {
                        Source::Ascii(s) => s[i..].iter().position(|&b| b == b'"'),
                        Source::Unicode(s) => s[i..].iter().position(|&c| c == '"'),
                    };
                    let Some(q) = quote.map(|rel| i + rel) else {
                        t[i..].fill(Token::Str);
                        break;
                    };
                    let closes = (q + 1..len).take(n).take_while(|&j| source.get(j) == Some('#')).count() == n;
                    let end = if closes { q + n + 1 } else { q + 1 };
                    t[i..end].fill(Token::Str);
                    (state, i) = (if closes { State::Normal } else { state }, end);
                }
                State::Str(q) => {
                    t[i] = Token::Str;
                    if ch == '\\' && (q == '"' || lang == Lang::Python) && i + 1 < len {
                        t[i + 1] = Token::Str;
                        i += 1;
                    } else if ch == q {
                        state = State::Normal;
                    }
                    i += 1;
                }
                State::Normal | State::Fence(..) => {
                    if !cmt.is_empty()
                        && ch == char::from(cmt0)
                        && source.at(i, cmt)
                        && (!rules.comment_after_space || i == 0 || source.is_ws(i - 1))
                    {
                        t[i..].fill(Token::Comment);
                        break;
                    }
                    if rules.block && ch == '/' && source.get(i + 1) == Some('*') {
                        state = State::Block;
                        t[i..i + 2].fill(Token::Comment);
                        i += 2;
                    } else if rules.triple && (ch == '"' || ch == '\'') && source.at(i, &[ch as u8; 3]) {
                        t[i..i + 3].fill(Token::Str);
                        state = State::Triple(ch);
                        i += 3;
                    } else if lang == Lang::Rust && ch == '\'' {
                        let close = if source.get(i + 1) == Some('\\') {
                            (i + 3..len.min(i + 12)).find(|&j| source.get(j) == Some('\''))
                        } else {
                            Some(i + 2).filter(|&j| source.get(j) == Some('\''))
                        };
                        let end = close.map_or(i + 1, |j| j + 1);
                        if close.is_some() {
                            t[i..end].fill(Token::Str);
                        }
                        i = end;
                    } else if (ch == '"' || ch == '\'') && quotes.contains(&(ch as u8)) {
                        t[i] = Token::Str;
                        state = State::Str(ch);
                        i += 1;
                    } else if ch.is_ascii_alphanumeric() || ch == '_' || (!ch.is_ascii() && ch.is_alphanumeric()) {
                        let start = i;
                        i = source.ident_end(i + 1);
                        if ch.is_ascii_digit() {
                            continue;
                        }
                        let key = source.keyword(start, i);
                        if lang == Lang::Rust && i - start <= 2 && key.is_some_and(|k| RAW_KEYS.contains(&k)) {
                            let n = (i..len).take(255).take_while(|&j| source.get(j) == Some('#')).count();
                            if source.get(i + n) == Some('"') {
                                t[start..i + n + 1].fill(Token::Str);
                                (state, i) = (State::Raw(n), i + n + 1);
                                continue;
                            }
                        }
                        if (start == 0 || source.get(start - 1) != Some('$'))
                            && key.is_some_and(|k| rules.words.binary_search(&k).is_ok())
                        {
                            t[start..i].fill(Token::Word);
                        }
                    } else {
                        i = source.plain_end(i + 1, cmt0);
                    }
                }
            }
        }
        if matches!(state, State::Str(_)) && !rules.multiline {
            state = State::Normal;
        }
        (t, state)
    }

    /// Markdown: headings are keywords, code fences and `code` are code.
    fn markdown(text: &str, state: State) -> (Vec<Token>, State) {
        let trimmed = text.trim_start();
        let mark = trimmed.as_bytes().first().copied().filter(|&m| m == b'`' || m == b'~').map(char::from);
        let run = mark.map_or(0, |m| trimmed.bytes().take_while(|&x| x == m as u8).count());
        let char_len = || if text.is_ascii() { text.len() } else { text.chars().count() };
        // A fence ends only at a fence of the same mark, at least as long, with nothing after it.
        match (state, mark) {
            (State::Fence(m, n), _) => {
                let closes = mark == Some(m) && run >= n && trimmed[run..].trim().is_empty();
                return (vec![Token::Code; char_len()], if closes { State::Normal } else { state });
            }
            (_, Some(m)) if run >= 3 => return (vec![Token::Code; char_len()], State::Fence(m, run)),
            _ => {}
        }
        let hashes = trimmed.bytes().take_while(|&ch| ch == b'#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].chars().next().is_none_or(char::is_whitespace) {
            return (vec![Token::Word; char_len()], State::Normal);
        }
        if text.is_ascii() {
            let b = text.as_bytes();
            let mut t = vec![Token::Plain; b.len()];
            let mut i = 0;
            while let Some(at) = b[i..].iter().position(|&ch| ch == b'`').map(|p| i + p) {
                let n = ticks_bytes(&b[at..]);
                let mut j = at + n;
                let close = loop {
                    let Some(k) = b[j..].iter().position(|&ch| ch == b'`').map(|p| j + p) else { break None };
                    match ticks_bytes(&b[k..]) {
                        m if m == n => break Some(k + m),
                        m => j = k + m,
                    }
                };
                let Some(end) = close else {
                    counted_bytes(&b[at + n..], &mut t[at + n..]);
                    break;
                };
                t[at..end].fill(Token::Code);
                i = end;
            }
            return (t, State::Normal);
        }
        let c: Vec<char> = text.chars().collect();
        let mut t = vec![Token::Plain; c.len()];
        // A run of n backticks ends at the next run of exactly n backticks. Each run searches for its end, as before, until
        // a run has no end. Then a count of the runs that are still to come ends each search at once, so a line of runs
        // with no end is not read again for each run.
        let mut i = 0;
        while let Some(at) = c[i..].iter().position(|&ch| ch == '`').map(|p| i + p) {
            let n = ticks(&c[at..]);
            let mut j = at + n;
            let close = loop {
                let Some(k) = c[j..].iter().position(|&ch| ch == '`').map(|p| j + p) else { break None };
                match ticks(&c[k..]) {
                    m if m == n => break Some(k + m),
                    m => j = k + m,
                }
            };
            let Some(end) = close else {
                counted(&c[at + n..], &mut t[at + n..]);
                break;
            };
            t[at..end].fill(Token::Code);
            i = end;
        }
        (t, State::Normal)
    }

    fn ticks_bytes(b: &[u8]) -> usize {
        b.iter().take_while(|&&ch| ch == b'`').count()
    }

    fn counted_bytes(b: &[u8], t: &mut [Token]) {
        let runs = || {
            let mut i = 0;
            std::iter::from_fn(move || {
                i += b[i..].iter().position(|&ch| ch == b'`')?;
                let n = ticks_bytes(&b[i..]);
                i += n;
                Some((i - n, n))
            })
        };
        let (mut short, mut long) = ([0; 64], Vec::new());
        runs().for_each(|(_, n)| *left(&mut short, &mut long, n) += 1);
        let mut open = None;
        for (i, n) in runs() {
            let more = left(&mut short, &mut long, n);
            *more -= 1;
            match open {
                Some((from, m)) if m == n => (t[from..i + n].fill(Token::Code), open = None).1,
                None if *more > 0 => open = Some((i, n)),
                _ => {}
            }
        }
    }

    /// The number of backticks at the start of `c`.
    fn ticks(c: &[char]) -> usize {
        c.iter().take_while(|&&ch| ch == '`').count()
    }

    /// The code spans of `c`, from a count of the runs of each length that are still to come. The count keeps no list of
    /// the runs, so a line of many runs takes no more memory.
    fn counted(c: &[char], t: &mut [Token]) {
        let runs = || {
            let mut i = 0;
            std::iter::from_fn(move || {
                i += c[i..].iter().position(|&ch| ch == '`')?;
                let n = ticks(&c[i..]);
                i += n;
                Some((i - n, n))
            })
        };
        let (mut short, mut long) = ([0; 64], Vec::new());
        runs().for_each(|(_, n)| *left(&mut short, &mut long, n) += 1);
        let mut open = None;
        for (i, n) in runs() {
            let more = left(&mut short, &mut long, n);
            *more -= 1;
            match open {
                Some((from, m)) if m == n => (t[from..i + n].fill(Token::Code), open = None).1,
                None if *more > 0 => open = Some((i, n)),
                _ => {}
            }
        }
    }

    /// The count of the runs of `n` backticks: in a fixed array for short runs, in a tiny linear `Vec` for >= 64.
    fn left<'a>(short: &'a mut [usize; 64], long: &'a mut Vec<(usize, usize)>, n: usize) -> &'a mut usize {
        if n < 64 {
            return &mut short[n];
        }
        if let Some(i) = long.iter().position(|&(k, _)| k == n) {
            return &mut long[i].1;
        }
        long.push((n, 0));
        &mut long.last_mut().unwrap().1
    }

    /// The colors of one file, with the state at the start of each line kept, so a draw reads only the shown lines.
    pub struct Syntax {
        lang: Option<Lang>,
        starts: Vec<State>,
        /// Direct-mapped 512-slot token cache indexed by `line & 511` so cached lines never suffer full-map flushes.
        kept: Vec<Option<(usize, Rc<Vec<Token>>)>>,
        /// Shared empty token list reused for plain-text and overlong (>64 KiB) lines with zero allocation.
        empty: Rc<Vec<Token>>,
    }

    impl Syntax {
        pub fn new(path: &Path) -> Self {
            Self { lang: lang(path), starts: vec![State::Normal], kept: Vec::new(), empty: Rc::default() }
        }

        /// An edit changed `line`, so the states after it are not known now.
        pub fn edited(&mut self, line: usize) {
            if line == usize::MAX {
                return;
            }
            self.starts.truncate(line.saturating_add(1).max(1));
            for slot in &mut self.kept {
                if slot.as_ref().is_some_and(|(i, _)| *i >= line) {
                    *slot = None;
                }
            }
        }

        /// The tokens of line `i`. An empty list means plain text. Records the ending state alongside the cached tokens so
        /// advancing to line `i + 1` never re-lexes line `i`.
        pub fn tokens(&mut self, lines: &[String], i: usize) -> Rc<Vec<Token>> {
            let Some(lang) = self.lang else { return self.empty.clone() };
            if self.starts.len() <= i {
                advance_states(lang, lines, &mut self.starts, i);
            }
            if lines[i].len() > MAX_LEX_LINE {
                if self.starts.len() == i + 1 {
                    self.starts.push(state_after_line(lang, &lines[i], self.starts[i]));
                }
                return self.empty.clone();
            }
            if self.kept.is_empty() {
                self.kept.resize_with(512, || None);
            }
            let slot = i & 511;
            if let Some((k, toks)) = &self.kept[slot]
                && *k == i
            {
                return toks.clone();
            }
            let start = self.starts[i];
            let (toks, next) = line(lang, &lines[i], start);
            if self.starts.len() == i + 1 {
                self.starts.push(next);
            }
            let toks = Rc::new(toks);
            self.kept[slot] = Some((i, toks.clone()));
            toks
        }
    }
} // mod imp

#[cfg(feature = "extras")]
pub use imp::Syntax;
#[cfg(all(test, feature = "extras"))]
pub use imp::{Lang, State, lang, line, state_after};

#[cfg(not(feature = "extras"))]
pub struct Syntax(Rc<Vec<Token>>);

#[cfg(not(feature = "extras"))]
impl Syntax {
    pub fn new(_path: &Path) -> Self {
        Self(Rc::default())
    }

    pub fn edited(&mut self, _line: usize) {}

    pub fn tokens(&mut self, _lines: &[String], _i: usize) -> Rc<Vec<Token>> {
        self.0.clone()
    }
}

#[cfg(all(test, feature = "extras"))]
mod tests {
    use super::imp::MAX_LEX_LINE;
    use super::{Syntax, Token};
    use std::path::Path;

    #[test]
    fn overlong_line_closing_block_comment_preserves_next_line_state() {
        let lines = vec![
            "/* start block comment".to_string(),
            format!("{}*/", "x".repeat(65_536)),
            "let answer = 42;".to_string(),
        ];
        assert!(lines[1].len() > MAX_LEX_LINE);

        // Sequential path: visiting the overlong line skips token allocation while still advancing state to Normal.
        let mut seq = Syntax::new(Path::new("demo.rs"));
        assert!(seq.tokens(&lines, 0).iter().all(|&t| t == Token::Comment));
        assert!(seq.tokens(&lines, 1).is_empty(), "overlong line skips token allocation");
        let next = seq.tokens(&lines, 2);
        assert_eq!(&next[0..3], &[Token::Word, Token::Word, Token::Word], "next line must style `let` as Word");
        assert!(next.iter().all(|&t| t != Token::Comment), "closing */ on overlong line must end comment state");

        // Direct jump path: `advance_states` skips across the overlong line without corrupting state.
        let mut jump = Syntax::new(Path::new("demo.rs"));
        let next2 = jump.tokens(&lines, 2);
        assert_eq!(&next2[0..3], &[Token::Word, Token::Word, Token::Word]);
        assert!(next2.iter().all(|&t| t != Token::Comment));

        // Markdown fence closing on a line after an overlong fenced code line.
        let md = vec!["```rust".to_string(), "a".repeat(65_540), "```".to_string(), "# Heading".to_string()];
        let mut ms = Syntax::new(Path::new("doc.md"));
        assert!(ms.tokens(&md, 1).is_empty());
        let heading = ms.tokens(&md, 3);
        assert!(heading.iter().all(|&t| t == Token::Word), "heading after closed fence must style as Word");
    }
}
