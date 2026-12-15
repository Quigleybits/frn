//! Drawing: the ANSI-16 / Catppuccin Mocha / mono color palette, path row, tree, divider, and edit pane.
//! Writes cells directly into `term::Buffer` without intermediate widget/Paragraph allocations.
use crate::app::{App, FieldKind, FieldRect, Focus, Layout, Naming, Prompt, Seek, Tone};
use crate::buffer::Pos;
use crate::git::{Gut, Mark};
use crate::pathbar::Bar;
use crate::preview::{Content, human};
use crate::syntax::{Syntax, Token};
use crate::term::{Buffer, Color, Frame, Modifier, Rect, Style};
use crate::text::{Wraps, bounded_cluster, cell, cell_width, clean, clusters, show, str_width, tail};
use crate::trash;
use crate::tree::{Row, ScanEnd};
use std::borrow::Cow;
use std::ffi::OsStr;
use std::sync::atomic::{AtomicU8, Ordering};
use unicode_segmentation::UnicodeSegmentation;

pub const VERSION: &str = concat!("frn ", env!("CARGO_PKG_VERSION"));

// Catppuccin Mocha palette (`--theme mocha`) on the terminal's default background.
pub const TEXT: Color = Color::Rgb(205, 214, 244);
pub const DIM: Color = Color::Rgb(147, 153, 178);
pub const DIVIDER: Color = Color::Rgb(108, 112, 134);
pub const BLUE: Color = Color::Rgb(137, 180, 250);
pub const TEAL: Color = Color::Rgb(148, 226, 213);
pub const PURPLE: Color = Color::Rgb(155, 140, 255);
/// Half way between TEXT and DIM: the text of the most-used keys in F1.
pub const HALF: Color = Color::Rgb(176, 184, 211);
// Status accents: unsaved/modified, saved/new, and errors/conflicts.
pub const YELLOW: Color = Color::Rgb(249, 226, 175);
pub const GREEN: Color = Color::Rgb(166, 227, 161);
pub const RED: Color = Color::Rgb(243, 139, 168);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Theme {
    Mocha = 0,
    Ansi = 1,
    Mono = 2,
}

/// `main` always stores the resolved theme. Until then (unit tests) frn draws with Mocha, whose colors are all distinct.
static THEME: AtomicU8 = AtomicU8::new(Theme::Mocha as u8);

pub fn set_theme(theme: Theme) {
    THEME.store(theme as u8, Ordering::Relaxed);
}

#[inline]
pub fn theme() -> Theme {
    match THEME.load(Ordering::Relaxed) {
        1 => Theme::Ansi,
        2 => Theme::Mono,
        _ => Theme::Mocha,
    }
}

/// Resolves theme precedence: explicit CLI `--theme` > `FRN_THEME` > non-empty `NO_COLOR` > ANSI-16. ANSI-16 uses the
/// terminal's own palette, so it follows the Omarchy theme, light or dark, and live theme switches.
pub fn resolve_theme(flag: Option<&str>, env_theme: Option<&str>, no_color: Option<&OsStr>) -> Result<Theme, String> {
    let parse = |raw: &str| match raw.trim().to_ascii_lowercase().as_str() {
        "ansi" => Ok(Theme::Ansi),
        "mocha" => Ok(Theme::Mocha),
        "mono" => Ok(Theme::Mono),
        _ => Err(format!("unknown theme '{}': expected ansi, mocha, or mono", clean(raw))),
    };
    if let Some(flag) = flag {
        return parse(flag);
    }
    if let Some(env) = env_theme.filter(|s| !s.trim().is_empty()) {
        return parse(env);
    }
    if no_color.is_some_and(|v| !v.is_empty()) {
        return Ok(Theme::Mono);
    }
    Ok(Theme::Ansi)
}

struct Palette {
    text: Color,
    /// Comments, line numbers, hints, dotfiles, sizes and notes.
    dim: Style,
    divider: Color,
    blue: Color,
    teal: Color,
    purple: Color,
    yellow: Color,
    green: Color,
    red: Color,
}

const MOCHA: Palette = Palette {
    text: TEXT,
    dim: fg(DIM),
    divider: DIVIDER,
    blue: BLUE,
    teal: TEAL,
    purple: PURPLE,
    yellow: YELLOW,
    green: GREEN,
    red: RED,
};

/// Dim text is color 8, the muted color of each theme, dark or light. A comment is that color in italic, not faint.
const ANSI: Palette = Palette {
    text: Color::Reset,
    dim: fg(Color::Ansi(8)),
    divider: Color::Ansi(8),
    blue: Color::Ansi(4),
    teal: Color::Ansi(6),
    purple: Color::Ansi(5),
    yellow: Color::Ansi(3),
    green: Color::Ansi(2),
    red: Color::Ansi(1),
};

const MONO: Palette = Palette {
    text: Color::Reset,
    dim: fg(Color::Reset),
    divider: Color::Reset,
    blue: Color::Reset,
    teal: Color::Reset,
    purple: Color::Reset,
    yellow: Color::Reset,
    green: Color::Reset,
    red: Color::Reset,
};

#[inline]
fn palette() -> &'static Palette {
    palette_of(theme())
}

#[inline]
const fn palette_of(theme: Theme) -> &'static Palette {
    match theme {
        Theme::Mocha => &MOCHA,
        Theme::Ansi => &ANSI,
        Theme::Mono => &MONO,
    }
}

#[inline]
const fn fg(color: Color) -> Style {
    Style::new().fg(color)
}

#[cfg(test)]
pub fn file_color(name: &str, dir: bool) -> Color {
    file_style(palette(), name, dir).fg
}

#[cfg(test)]
pub fn file_style_for(theme: Theme, name: &str, dir: bool) -> Style {
    file_style(palette_of(theme), name, dir)
}

/// The dim text, a comment and the divider of `theme`.
#[cfg(test)]
pub fn dim_for(theme: Theme) -> (Style, Style, Color) {
    let p = palette_of(theme);
    (p.dim, token_style(Some(&Token::Comment), p), p.divider)
}

fn file_style(p: &Palette, name: &str, dir: bool) -> Style {
    if dir {
        return fg(p.blue);
    }
    if name.starts_with('.') {
        return p.dim;
    }
    let Some((_, ext)) = name.rsplit_once('.') else { return fg(p.text) };
    if crate::preview::ext_in(ext, &["md", "markdown", "txt", "rst"]) {
        fg(p.teal)
    } else if crate::preview::ext_in(ext, &["json", "toml", "yaml", "yml", "lock", "ini", "cfg"]) {
        fg(p.purple)
    } else if ext.eq_ignore_ascii_case("env") {
        p.dim
    } else {
        fg(p.text)
    }
}

fn field_styles(p: &Palette) -> [Style; 4] {
    [
        fg(p.text),
        fg(p.text).add_modifier(Modifier::REVERSED),
        fg(p.blue).add_modifier(Modifier::REVERSED | Modifier::BOLD),
        p.dim.add_modifier(Modifier::DIM),
    ]
}

#[cfg(all(test, feature = "extras"))]
pub fn field_styles_for(theme: Theme) -> [Style; 4] {
    field_styles(palette_of(theme))
}

fn draw_field(buf: &mut Buffer, x: u16, y: u16, max_x: u16, bar: &mut Bar) -> u16 {
    let (styles, mut cx) = (field_styles(palette()), x);
    bar.visit_visible(usize::from(max_x.saturating_sub(x)), |s, st| cx = buf.put_str(cx, y, max_x, s, styles[st]));
    cx
}

struct SeekPlan {
    extras: bool,
    name_room: usize,
    dirty_only: bool,
    label: &'static str,
    counter: Option<(String, bool)>,
    #[cfg_attr(not(feature = "extras"), allow(dead_code))]
    off: u16,
    max: u16,
}

/// Try the most informative counter that leaves room for the query and cursor.
/// A counter with no separating space can only follow the cursor at the end.
fn find_counter(n: usize, at: usize, capped: bool, at_end: bool, need: usize, room: usize) -> Option<String> {
    let fits = |s: &str, query| s.len() + need.min(query) <= room;
    let pos = if n == 0 { 0 } else { at + 1 };
    let more = capped && n != 0;
    let mut label = match n {
        0 => "  no match".into(),
        _ if more => format!("  {pos} of {n}+ (more than {n} matches)"),
        _ => format!("  {pos} of {n}"),
    };
    if fits(&label, 12) {
        return Some(label);
    }
    if more {
        label = format!(" more than {n} matches");
    } else {
        label.remove(0);
    }
    if fits(&label, 4) {
        return Some(label);
    }
    let suffix = if more { "+" } else { "" };
    let mut short = format!(" {pos}/{n}{suffix}");
    if at_end && !fits(&short, 2) {
        short.remove(0);
    }
    fits(&short, 2).then_some(short)
}

fn seek_plan(avail: usize, name: &str, dirty: bool, ew: usize, seek: &Seek, bar: &Bar) -> SeekPlan {
    let label = if matches!(seek, Seek::Line) { "line: " } else { "find: " };
    let at_end = bar.at_end();
    let need = (bar.display_width_capped(avail) + usize::from(at_end)).max(1);
    let counter = match seek {
        Seek::Find { found, at, .. } if !bar.text().is_empty() => {
            let n = found.len();
            find_counter(n, *at, found.capped, at_end, need, avail.saturating_sub(label.len())).map(|s| (s, n == 0))
        }
        _ => None,
    };
    let suf_w = counter.as_ref().map_or(0, |(s, _)| s.len());
    let (pre_room, nw, dw) =
        (avail.saturating_sub(label.len() + need.clamp(12, 16) + suf_w), str_width(name), usize::from(dirty) * 2);
    let (extras, name_room, dirty_only, pw) = match (nw > 0, pre_room.saturating_sub(dw + 2)) {
        (true, _) if nw + dw + ew + 2 <= pre_room => (true, nw, false, nw + dw + ew + 2),
        (true, _) if nw + dw + 2 <= pre_room => (false, nw, false, nw + dw + 2),
        (true, r) if r >= 4 => (false, r, false, str_width(&fit(name, r)) + dw + 2),
        _ if dirty && avail.saturating_sub(label.len() + need.min(12) + suf_w) >= 3 => (false, 0, true, 3),
        _ => (false, 0, false, 0),
    };
    let off = (pw + label.len()).min(avail) as u16;
    let max = avail.saturating_sub(suf_w).max(usize::from(off)) as u16;
    SeekPlan { extras, name_room, dirty_only, label, counter, off, max }
}

/// Fallback geometry for an open Find / Go to Line field when `mouse()` runs before `draw()`.
#[cfg(feature = "extras")]
pub fn seek_rect(app: &App) -> Option<FieldRect> {
    let ok = app.doc_shown()
        && app.help.is_none()
        && !app.has_git_overlay()
        && app.opening.is_none()
        && app.prompt.is_none();
    let (doc, (seek, bar)) = (ok.then_some(app.doc.as_ref()).flatten()?, app.seek.as_ref()?);
    let (tw, tag) = (app.tree_w(), app.gutter_tag());
    let (ix, avail) =
        (tw.saturating_add(1).min(app.size.0), usize::from(app.size.0.saturating_sub(tw.saturating_add(1))));
    let digits = |n: usize| n.ilog10() as usize + 1;
    let ew = "  ln , col ".len()
        + digits(doc.buf.cur.line + 1)
        + digits(doc.buf.cur.col + 1)
        + doc.out_link.as_ref().map_or(0, |t| 12 + str_width(&clean(&crate::pathbar::shown(t))))
        + if doc.links > 1 { "   links".len() + doc.links.ilog10() as usize + 1 } else { 0 }
        + usize::from(doc.changed) * 17
        + usize::from(app.git.gut(tag.as_ref()) == Some(&Gut::Off)) * 31
        + usize::from(doc.follow) * 19
        + app.msg.as_ref().map_or(0, |(m, _)| 2 + str_width(&clean(m)));
    let plan = seek_plan(avail, &name_of(&doc.path), doc.buf.dirty(), ew, seek, bar);
    let field_x = ix + plan.off;
    let field_max = ix + plan.max;
    let rect_max = if plan.counter.is_some() {
        field_x + bar.drawn_width(usize::from(field_max.saturating_sub(field_x))) as u16
    } else {
        field_max
    };
    Some(FieldRect { kind: FieldKind::Seek, y: app.size.1.saturating_sub(1), x: field_x, max_x: rect_max })
}

/// Draws one tree row directly into `buf`. During F2 the name field takes the place of the name.
#[allow(clippy::too_many_arguments)]
fn draw_tree_row(
    buf: &mut Buffer,
    p: &Palette,
    y: u16,
    width: u16,
    row: &Row,
    (depth, open): (usize, bool),
    selected: bool,
    focused: bool,
    rename: Option<&mut Bar>,
    (mark, letter): (Option<Mark>, Option<Mark>),
    loading: bool,
    unreadable: bool,
    moving: bool,
) {
    let tone = |mark: Option<Mark>| match mark {
        Some(Mark::Changed) => fg(p.yellow),
        Some(Mark::New) => fg(p.green),
        Some(Mark::Staged) => fg(p.purple),
        Some(Mark::Conflict) => fg(p.red),
        Some(Mark::Ahead) => p.dim,
        None => file_style(p, &row.name, row.dir),
    };
    let sel_mod = if selected && focused && rename.is_none() { Modifier::REVERSED } else { Modifier::EMPTY };
    let mut x = buf.put_spaces(0, y, width, depth.saturating_mul(2), Style::default());
    if row.dir {
        let chevron = if open { "▾ " } else { "▸ " };
        x = buf.put_str(x, y, width, chevron, fg(p.blue).add_modifier(sel_mod));
    } else {
        x = buf.put_spaces(x, y, width, 2, Style::default());
    }
    if row.note {
        let mut style = p.dim.add_modifier(sel_mod);
        if selected && !focused {
            style = style.add_modifier(Modifier::BOLD);
        }
        buf.put_str(x, y, width, row.display_name(), style);
        return;
    }
    if let Some(bar) = rename {
        x = draw_field(buf, x, y, width, bar);
    } else {
        let mut name_style = tone(mark).add_modifier(sel_mod);
        if selected && !focused {
            name_style = name_style.add_modifier(Modifier::BOLD);
        }
        // Faint and italic mark the item that Ctrl-X marked or a drag moves, also a dotfile in the dim color.
        if moving {
            name_style = name_style.add_modifier(Modifier::DIM | Modifier::ITALIC);
        }
        // A long name is cut, so the git letter shows at the end of the row.
        let room = if letter.is_some() { usize::from(width).saturating_sub(depth * 2 + 4) } else { usize::MAX };
        let cleaned = row.display_name();
        if room == usize::MAX || cleaned.len() <= room && cleaned.is_ascii() {
            x = buf.put_str(x, y, width, cleaned, name_style);
        } else {
            let shown = fit(cleaned, room);
            x = buf.put_str(x, y, width, &shown, name_style);
        }
        // The git letter sits at the end of the row, in its own color. Gap spaces stay unreversed.
        if let Some(m) = letter
            && x < width
        {
            x = buf.put_str(width - 1, y, width, m.letter(), tone(Some(m)).add_modifier(sel_mod));
        }
    }
    // Leave suffixes outside the selection and keep them visible during F2 rename.
    if loading {
        x = buf.put_str(x, y, width, " loading", p.dim);
    }
    if unreadable {
        buf.put_str(x, y, width, " cannot read", fg(p.red));
    }
}

/// Inspect an unselected row without changing the process-wide theme in parallel tests.
#[cfg(test)]
pub fn tree_name_modifiers(theme: Theme, row: &Row, mark: Option<Mark>, moving: bool) -> Modifier {
    let mut buf = Buffer::empty(Rect::new(0, 0, 32, 1));
    let p = palette_of(theme);
    draw_tree_row(&mut buf, p, 0, 32, row, (0, false), false, true, None, (mark, mark), false, false, moving);
    buf[(2, 0)].modifier
}

/// The built-in syntax colors.
#[inline]
const fn token_style(token: Option<&Token>, p: &Palette) -> Style {
    match token {
        Some(Token::Word) => fg(p.blue),
        Some(Token::Str) => fg(p.green),
        Some(Token::Comment) => p.dim.add_modifier(Modifier::ITALIC),
        Some(Token::Code) => fg(p.teal),
        _ => fg(p.text),
    }
}

/// The color of a name on the bottom row: the git color of its tree mark, so the pane and the tree agree, or `plain`.
fn name_tone(p: &Palette, git: &crate::git::Git, path: &std::path::Path, plain: Color) -> Color {
    match git.mark(path, false) {
        Some(Mark::Changed) => p.yellow,
        Some(Mark::New) => p.green,
        Some(Mark::Staged) => p.purple,
        Some(Mark::Conflict) => p.red,
        Some(Mark::Ahead) | None => plain,
    }
}

/// Draws text directly into `buf` with line numbers, word wrap and syntax colors from row `row` of line `top`, and
/// updates the layout with the rows for the mouse. The space after the line number stays blank: frn draws no gutter
/// marks in the text, and the name on the bottom row takes the git color instead.
fn draw_text(
    buf: &mut Buffer,
    area: Rect,
    lines: &[String],
    (top, row): (usize, usize),
    cursor: Option<(Pos, Option<(Pos, Pos)>)>,
    (syntax, wraps): (&mut Syntax, &mut Wraps),
    layout: &mut Layout,
) {
    let p = palette();
    let digits = lines.len().max(1).ilog10() as usize + 1;
    let w = usize::from(area.width).saturating_sub(digits + 1).max(1);
    let h = usize::from(area.height);
    let text_x = area.x.saturating_add(digits as u16 + 1);
    let max_x = area.x + area.width;
    (layout.x, layout.y, layout.w, layout.h) = (text_x, area.y, w, h);
    layout.rows.reserve(h);
    let (cur, sel) = (cursor.map(|c| c.0), cursor.and_then(|c| c.1));
    let mut scratch = String::new();
    let mut drawn = 0usize;
    for (i, line) in lines.iter().enumerate().skip(top) {
        let rows = wraps.get(lines, i, w);
        let starts = &rows.starts;
        let tokens = syntax.tokens(lines, i);
        let num_style = if cur.is_some_and(|c| c.line == i) { fg(p.text) } else { p.dim };
        let cur_col = cur.filter(|c| c.line == i).map(|c| c.col);
        let line_sel = sel.and_then(|(a, b)| {
            if i < a.line || i > b.line {
                return None;
            }
            let s = if i == a.line { a.col } else { 0 };
            let e = if i == b.line { b.col } else { usize::MAX };
            (s < e).then_some((s, e))
        });
        let style_at = |col: usize, here: bool| {
            if here {
                fg(p.blue).add_modifier(Modifier::REVERSED)
            } else if line_sel.is_some_and(|(sa, sb)| col >= sa && col < sb) {
                token_style(tokens.get(col), p).add_modifier(Modifier::REVERSED)
            } else {
                token_style(tokens.get(col), p)
            }
        };
        for (r, &start) in starts.iter().enumerate().skip(if i == top { row.min(starts.len() - 1) } else { 0 }) {
            if drawn >= h {
                break;
            }
            let y = area.y + drawn as u16;
            let last = r + 1 == starts.len();
            let end = starts.get(r + 1).copied().unwrap_or(rows.chars);
            if r == 0 {
                buf.put_line_num(area.x, y, max_x, digits, i + 1, num_style);
            } else {
                buf.put_spaces(area.x, y, max_x, digits + 1, num_style);
            }
            let mut cx = text_x;
            if rows.is_ascii() {
                // Every byte except a tab takes one cell. A line without tabs needs only one clipped write per row.
                let mut col = start;
                while col < end {
                    let bytes = &line.as_bytes()[col..end];
                    let run = if rows.xs.is_empty() {
                        bytes
                    } else {
                        &bytes[..crate::simd::find_byte(bytes, b'\t').unwrap_or(bytes.len())]
                    };
                    cx = buf.put_ascii_run(cx, y, max_x, run, |j| style_at(col + j, cur_col == Some(col + j)));
                    col += run.len();
                    if col < end {
                        let cols = (4 - rows.col(col) % 4).min(w);
                        cx = buf.put_spaces(cx, y, max_x, cols, style_at(col, cur_col == Some(col)));
                        col += 1;
                    }
                }
                if last && cur_col == Some(end) && cx < max_x {
                    buf.put_ascii(cx, y, b' ', fg(p.blue).add_modifier(Modifier::REVERSED));
                }
            } else {
                let mut gs = clusters(crate::text::str_from(line, rows.byte_at(r)));
                let mut col = start;
                while col < end || (last && col == end) {
                    let g = gs.next();
                    let n = g.map_or(1, |g| g.chars().count());
                    let here = cur_col.is_some_and(|cc| (col..col + n).contains(&cc));
                    let style = style_at(col, here);
                    let Some(g) = g else {
                        if here && cx < max_x {
                            buf.put_ascii(cx, y, b' ', style);
                        }
                        break;
                    };
                    let mut gc = g.chars();
                    let first = gc.next().unwrap_or(' ');
                    if gc.as_str().is_empty() {
                        let (shown, cols) = cell(first, rows.col(col));
                        if first == '\t' {
                            cx = buf.put_spaces(cx, y, max_x, cols.min(w), style);
                        } else if cols > w {
                            cx = buf.put_char(cx, y, '\u{2026}', style);
                        } else if cols > 0 {
                            cx = buf.put_cluster(cx, y, max_x, shown.encode_utf8(&mut [0; 4]), cols as u16, style);
                        }
                    } else {
                        scratch.clear();
                        show(&mut scratch, g, rows.col(col), w);
                        cx = buf.put_str(cx, y, max_x, &scratch, style);
                    }
                    col += n;
                }
            }
            layout.rows.push((i, start, end, last));
            drawn += 1;
        }
        if drawn >= h {
            break;
        }
    }
}

/// F1: the keys. A row with no tab is a heading, and an empty line is a gap. A key that starts with `*` is one of the
/// most-used ones, and its text shows half way between bright and dim (`half`).
const HELP_CORE_TOP: &str = concat!(
    "Tree or editor\n",
    "F1 or Alt-H\tthis help, also from the path bar, a name field or Find\n",
    "Ctrl-L\tedit the path bar\n",
    "Ctrl-F\tfind in the file. A selection on one line, up to 256 characters, is the text to find\n",
    "Ctrl-Shift-F, Alt-/\tsearch text across the folder (case-insensitive ASCII); Enter opens, Esc closes\n",
    "Ctrl-G\tgo to a line, or to line:column\n",
    "F4 or Alt-K\tcopy a reference: the path from the root, and in the edit pane the line or lines\n",
    "Ctrl-O\tback to the previous edited file, at its cursor and scroll place\n",
);
#[cfg(feature = "desktop")]
const HELP_DESKTOP_TOP: &str = "Alt-O\topen the active file or selected item with the system external opener\n";
#[cfg(feature = "git")]
const HELP_GIT_TOP: &str = concat!(
    "F7 or Alt-N\tthe next changed file in the tree (a git letter), from the top again at the end\n",
    "Alt-G\tshow only the changed and deleted files in the tree, or all files again (also Esc)\n",
);
const HELP_SAVE: &str = "*Ctrl-S\tsave\n";
#[cfg(feature = "git-write")]
const HELP_GIT_WRITE_TOP: &str = concat!(
    "Alt-C\tcommit the shown file or the selected item, from Ctrl-L the root, with the message in the bar\n",
    "\tTab in the bar commits the staged changes only or the files as on disk\n",
    "Alt-S, Alt-U\tstage or unstage the file selected in the tree\n",
    "Alt-P\tpush HEAD to the remote branch: Enter connects, Enter again pushes the shown commits, Esc cancels\n",
);
const HELP_CORE_MID: &str = concat!(
    "*Ctrl-Q\tquit frn, also from the path bar, a name field, Find or help\n",
    "*Ctrl-Left\tgo to the tree; press again in the tree to reveal the open file\n",
    "*Ctrl-Right\tedit the shown file, also from the path bar or a name field\n",
    "\n",
    "Tree\n",
    "Up, Down\tmove, and the right pane shows the file\n",
    "Up/Left at top\tselect the root path. Right or Shift-Right edits it\n",
    "PgUp, PgDn\tmove by a page\n",
    "Home, End\tgo to the first or last row\n",
    "Right\topen a folder or go into it\n",
    "Left\tclose a folder or go to its parent\n",
    "Alt-Up, Ctrl-Up\tmake the parent folder the root\n",
);
#[cfg(feature = "desktop")]
const HELP_TREE_ENTER: &str =
    "*Enter\tedit the file, open media, a document or an archive externally, or open or close the folder\n";
#[cfg(not(feature = "desktop"))]
const HELP_TREE_ENTER: &str = "*Enter\tedit the file, or open or close the folder\n";
const HELP_CORE_EDIT: &str = concat!(
    "*Ctrl-N\tnew file, or a folder if the name ends in /\n",
    "*F2 or Alt-R\trename; Up, Down or Ctrl-Right saves and moves\n",
    "*Right, Shift-Right\trename a file, a folder; again at end selects all\n",
    "Delete\tsend to the Trash\n",
    "Ctrl-X, Ctrl-V\tmove: mark the item, then put it in the selected folder, beside the selected file, or in the root from its row. Esc cancels\n",
    "Ctrl-Z\tundo the last move or rename of an item\n",
    "Ctrl-D\tduplicate the file in its folder as <name> copy\n",
    "Ctrl-C\tcopy the full path of the item\n",
    "letters\tsearch the folder or file's parent recursively. * matches any text, / searches paths. Esc clears\n",
    "\n",
    "Edit pane\n",
    "arrows, Home, End\tmove the cursor\n",
    "PgUp, PgDn\tmove by a page\n",
    "Ctrl-Home, Ctrl-End\tgo to the start or end of the file\n",
    "Alt-Left/Right, Alt-B/W\tmove by words, also in text fields; with Shift, or Ctrl-Shift-Left/Right, select by word\n",
    "Ctrl/Alt-Backspace\tdelete the previous word (also Ctrl-W), Ctrl/Alt-Delete the next word\n",
    "Shift + a move key\tselect (including Shift-Home/End in text fields)\n",
    "Ctrl-A\tselect all, also in text fields\n",
    "Ctrl-C, Ctrl-X\tcopy, cut, also in text fields\n",
    "Ctrl-V\tpaste, also in the path bar, a name field or Find\n",
    "Ctrl-Z, Ctrl-Y / Ctrl-Shift-Z\tundo, redo\n",
    "Tab\ta tab or 4 spaces, as the file uses\n",
    "Esc\tclear the selection\n",
);
#[cfg(feature = "git")]
const HELP_GIT_EDIT: &str = concat!(
    "F6, Alt-.\tgo to the next change against HEAD, from the top again after the last\n",
    "Shift-F6, Alt-,\tgo to the change before\n",
    "Alt-D\tshow the disk file against the index, or close it. Up, Down, PgUp, PgDn and F6 move, Enter opens the line\n",
);
#[cfg(feature = "git-write")]
const HELP_GIT_WRITE_EDIT: &str = "\tTab shows the index against HEAD, then the disk against HEAD. s stages and u unstages the hunk, S and U the file\n";
#[cfg(all(feature = "git", not(feature = "git-write")))]
const HELP_GIT_WRITE_EDIT: &str = "\tTab shows the index against HEAD, then the disk against HEAD\n";
#[cfg(feature = "git")]
const HELP_GIT_LOG: &str = concat!(
    "Alt-L\tshow the last 1000 commits, or close them. Enter shows a commit's stat and patch, Esc goes back\n",
    "\tCtrl-Left closes the log or the diff and goes to the tree\n",
);
#[cfg(feature = "extras")]
const HELP_FOLLOW: &str = "F8 or Alt-F\tfollow the end of the file while a program adds to it. F8, Alt-F, a move, an edit or the wheel ends it\n";
const HELP_CORE_BOT: &str = concat!(
    "\n",
    "Path bar\n",
    "Tab\tcomplete a folder, again for the next one\n",
    "Right at end\taccept hint, or select all (again collapses to end)\n",
    "Down\tdrop to the first item of the tree\n",
    "Enter\tgo there, or open the file\n",
    "path:line:column\tEnter opens the file at that line and column\n",
    "Ctrl-C\tcopy the selection, or copy the path in the bar\n",
    "Esc\tcancel\n",
    "\n",
    "Find and go to line\n",
    "Enter, Down\tnext match\n",
    "Up\tprevious match\n",
    "Enter (Ctrl-G)\tgo to the line\n",
    "Esc\tclose\n",
    "\n",
    "Prompts\n",
    "S, D, Esc\tunsaved edits: save, discard, cancel\n",
    "S, D, Esc\tchanged on disk: save over it, reload, cancel\n",
    "Enter, Esc\tdelete: move it, cancel\n",
    "\n",
    "~/.config/frn/keys\tcustom keys (edit directly or ask your agent — see README / llms.txt)\n",
);
#[cfg(feature = "extras")]
const HELP_MOUSE: &str = concat!(
    "\n",
    "Mouse\n",
    "click\tselect a file, or edit the text at that point\n",
    "click a folder\topen or close it\n",
    "click the top row\tedit the path bar; double click selects the full path\n",
    "double click\tedit a file, open an image, video or audio file, or select and copy a word\n",
    "drag\tselect and copy text, also in this help, select in a text field, or move the divider\n",
    "drag in the tree\tmove the item into a folder, beside a file, or to the root on the top row. Release elsewhere to cancel\n",
    "wheel\tmove in the tree and path bar, or scroll the text or this help\n",
);
#[cfg(feature = "git")]
const HELP_GIT_HEAD: &str = "\nGit letters\n";

/// One row of the F1 help view: optional colored left text, and right text that is bright or dim.
pub(crate) type HelpRow = (String, Color, String, bool);

/// Cached wrapped F1 help rows keyed by `(pane_width, Theme)` so scrolling/dragging avoids rebuilds.
pub(crate) type HelpCache = Option<(usize, Theme, Vec<HelpRow>)>;

/// Help and push notices wrap like editor text, including the empty row after a full one.
#[inline(never)]
fn rows_of(text: &str, room: usize, lead: usize) -> Vec<String> {
    let layout = crate::text::Rows::new(0, text, room);
    let starts = layout.byte_starts();
    let pad = crate::text::str_to("    ", lead);
    let mut rows = Vec::with_capacity(starts.len());
    let mut from = 0;
    for &end in starts.iter().skip(1) {
        rows.push([pad, crate::text::str_span(text, from, end)].concat());
        from = end;
    }
    rows.push([pad, crate::text::str_from(text, from)].concat());
    rows
}

/// The text of the most-used keys in F1: half way between the text and the dim text. A terminal theme gives no color
/// to mix, so there the text of the most-used keys is the plain text.
pub fn half(theme: Theme) -> Style {
    fg(if theme == Theme::Mocha { HALF } else { Color::Reset })
}

fn help_lines(width: usize, keys: &crate::keymap::KeyMap) -> Vec<HelpRow> {
    let p = palette();
    // In a pane of 31 columns or less, or for a key of 20 columns or more, the key has its own row and the text goes
    // under it.
    let narrow = width < 32;
    const SPACES: &str = "                      ";
    let row = |out: &mut Vec<HelpRow>, key: &str, color: Color, what: &str| {
        let (key, bright) = key.strip_prefix('*').map_or((key, false), |key| (key, true));
        let kw = str_width(key);
        let stack = narrow || kw >= 20;
        let (pad, room) = if stack {
            let pad = 4.min(width / 2);
            (pad, width.saturating_sub(pad).max(1))
        } else {
            (22, width.saturating_sub(22).max(10))
        };
        if stack {
            let lead = 2.min(width / 2);
            for left in rows_of(key, width.saturating_sub(lead).max(1), lead) {
                out.push((left, color, String::new(), bright));
            }
        }
        for (i, what) in rows_of(what, room, 0).into_iter().enumerate() {
            let left = if i == 0 && !stack {
                ["  ", key, crate::text::str_to(SPACES, 20usize.saturating_sub(kw))].concat()
            } else {
                crate::text::str_to(SPACES, pad).to_string()
            };
            out.push((left, color, what, bright));
        }
    };
    // The rules of `~/.config/frn/keys` go first, so F1 shows the keys that work.
    let custom = keys.help();
    let sections: &[&str] = &[
        &custom,
        HELP_CORE_TOP,
        #[cfg(feature = "desktop")]
        HELP_DESKTOP_TOP,
        #[cfg(feature = "git")]
        HELP_GIT_TOP,
        HELP_SAVE,
        #[cfg(feature = "git-write")]
        HELP_GIT_WRITE_TOP,
        HELP_CORE_MID,
        HELP_TREE_ENTER,
        HELP_CORE_EDIT,
        #[cfg(feature = "git")]
        HELP_GIT_EDIT,
        #[cfg(feature = "git")]
        HELP_GIT_WRITE_EDIT,
        #[cfg(feature = "git")]
        HELP_GIT_LOG,
        #[cfg(feature = "extras")]
        HELP_FOLLOW,
        HELP_CORE_BOT,
        #[cfg(feature = "extras")]
        HELP_MOUSE,
        #[cfg(feature = "git")]
        HELP_GIT_HEAD,
    ];
    let mut out = Vec::new();
    for sec in sections {
        for line in sec.lines() {
            match line.split_once('\t') {
                None => out.push((line.to_string(), p.blue, String::new(), false)),
                Some((key, what)) => row(&mut out, key, p.text, what),
            }
        }
    }
    #[cfg(feature = "git")]
    {
        let git_help = [
            ("M", p.yellow, "changed: modified, deleted or renamed, not all staged"),
            ("U", p.green, "new: untracked, or added and changed since"),
            ("S", p.purple, "staged: every change is ready to commit"),
            ("!", p.red, "merge conflict"),
            ("closed folder", p.text, "S color if all staged, U color if all new, else M color"),
        ];
        for (letter, color, what) in git_help {
            row(&mut out, letter, color, what);
        }
    }
    out
}

/// The parts of the help rows that a drag from one (row, column) to another covers, as in the edit pane the end not
/// in, as (row, column, text).
#[cfg(feature = "extras")]
#[inline(never)]
fn help_cut(rows: &[HelpRow], [a, z]: [(usize, usize); 2]) -> Vec<(usize, usize, String)> {
    let (a, z) = (a.min(z), a.max(z));
    let last = (z.0 + 1).min(rows.len());
    let mut out = Vec::new();
    for (i, (left, _, right, _)) in rows.iter().enumerate().take(last).skip(a.0) {
        let mut chars: Vec<char> = left.chars().collect();
        chars.extend(right.chars());
        let start = if i == a.0 { a.1.min(chars.len()) } else { 0 };
        let end = if i == z.0 { z.1.clamp(start, chars.len()) } else { chars.len() };
        out.push((i, start, chars[start..end].iter().collect()));
    }
    out
}

#[inline(never)]
fn cached_help_lines<'a>(cache: &'a mut HelpCache, width: usize, keys: &crate::keymap::KeyMap) -> &'a [HelpRow] {
    let cur = theme();
    if !cache.as_ref().is_some_and(|(w, t, _)| *w == width && *t == cur) {
        *cache = Some((width, cur, help_lines(width, keys)));
    }
    &cache.as_ref().unwrap().2
}

/// The text of the help that a drag covers in a pane `width` columns wide, a line for each row.
#[cfg(feature = "extras")]
pub fn help_copy(
    cache: &mut HelpCache,
    width: usize,
    sel: [(usize, usize); 2],
    keys: &crate::keymap::KeyMap,
) -> String {
    let rows = help_cut(cached_help_lines(cache, width, keys), sel);
    let mut out = String::new();
    for (i, (.., text)) in rows.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(text.trim_end());
    }
    out
}

fn name_of(path: &std::path::Path) -> String {
    path.file_name().map(|n| clean(&n.to_string_lossy())).unwrap_or_default()
}

/// Window title for OSC 0: active file (with `+` when unsaved) or root folder name.
pub fn window_title(app: &App) -> String {
    let (name, dirty) = if let Some(doc) = app.doc.as_ref().filter(|_| app.doc_shown()) {
        (doc.path.file_name(), doc.buf.dirty())
    } else {
        let name = app.view.as_ref().and_then(|v| v.path.file_name()).or_else(|| app.tree.root.file_name());
        if name.is_none() {
            return "frn".into();
        }
        (name, false)
    };
    let mut title = String::with_capacity(8 + name.map_or(0, OsStr::len));
    title.push_str("frn - ");
    if let Some(name) = name {
        crate::text::push_clean(&mut title, &name.to_string_lossy());
    }
    if dirty {
        title.push_str(" +");
    }
    title
}

type Status = Vec<(Cow<'static, str>, Style)>;

#[inline(never)]
fn push_lit(status: &mut Status, s: &'static str, style: Style) {
    status.push((Cow::Borrowed(s), style));
}

#[inline(never)]
fn push_own(status: &mut Status, s: String, style: Style) {
    status.push((Cow::Owned(s), style));
}

#[inline(never)]
fn num_str(buf: &mut [u8; 20], mut n: usize) -> &str {
    let mut i = 20usize;
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    std::str::from_utf8(crate::text::slice_from(buf, i)).unwrap_or("")
}

/// Walks grapheme clusters of `s`: when `at_least` is true, returns the first byte offset with width `>= limit`;
/// when false, returns the last byte offset with width `<= limit`.
#[inline(never)]
fn walk_cells(s: &str, limit: usize, at_least: bool) -> usize {
    let (mut off, mut used) = (0usize, 0usize);
    for g in clusters(s) {
        if at_least && used >= limit {
            break;
        }
        let w = usize::from(cell_width(&bounded_cluster(g)));
        if !at_least && used + w > limit {
            break;
        }
        used += w;
        off += g.len();
    }
    off
}

/// Windows `s` to fit within `avail` display cells while allocating cells to `[m_start..m_start + m_len]` first.
#[inline(never)]
fn window_snippet(s: &str, m_start: usize, m_len: usize, avail: usize) -> (bool, &str, bool) {
    if avail == 0 || s.is_empty() {
        return (false, "", false);
    }
    let m_start = m_start.min(s.len());
    let m_end = m_start.saturating_add(m_len).min(s.len());
    let (pre, rest) = s.split_at(m_start);
    let (mid, suf) = rest.split_at(m_end - m_start);
    let (pre_w, mw, suf_w) = (str_width(pre), str_width(mid), str_width(suf));
    if pre_w + mw + suf_w <= avail {
        return (false, s, false);
    }
    let extra = avail.saturating_sub(mw);
    let left_init = (extra / 3).max(usize::from(extra > 0 && pre_w > 0)).min(pre_w);
    let right_room = (extra - left_init).min(suf_w);
    let left_room = (extra - right_room).min(pre_w);
    let (lsub, llim, lead) =
        if pre_w <= left_room { ("", 0, false) } else { (pre, pre_w + 1 - left_room, left_room > 0) };
    let start_b = walk_cells(lsub, llim, true);
    let (rsub, base, rlim, trail) = if mw > avail {
        (rest, m_start, avail - 1, true)
    } else if suf_w <= right_room {
        ("", s.len(), 0, false)
    } else if right_room == 0 {
        ("", m_end, 0, false)
    } else {
        (suf, m_end, right_room - 1, true)
    };
    let end_b = base + walk_cells(rsub, rlim, false);
    let slice = crate::text::str_span(s, start_b, end_b);
    (lead && !slice.starts_with("…"), slice, trail && !slice.ends_with("…"))
}

#[inline(never)]
fn fit_tail(s: &str, room: usize) -> String {
    let w = str_width(s);
    if w <= room {
        return s.to_string();
    }
    let mut out = String::from("…");
    out.push_str(crate::text::str_from(s, walk_cells(s, w + 1 - room, true)));
    out
}

#[inline(never)]
fn draw_psearch(
    buf: &mut Buffer,
    text: Rect,
    p: &Palette,
    ps: &mut crate::search::ProjectSearch,
    field_rect: &mut Option<FieldRect>,
    status: &mut Status,
) {
    let (max_x, max_y, mut y) = (text.x + text.width, text.y + text.height, text.y);
    if y < max_y {
        let fx = buf.put_str(text.x, y, max_x, "search: ", fg(p.blue));
        draw_field(buf, fx, y, max_x, &mut ps.bar);
        *field_rect = Some(FieldRect { kind: FieldKind::Search, y, x: fx, max_x });
        y += 1;
    }
    let mut nb = [0u8; 20];
    if y < max_y {
        let st = p.dim;
        let mut x = text.x;
        let msg = if ps.bar.text().is_empty() {
            Some((if ps.query_capped { "type to search" } else { "type to search · Enter opens · Esc closes" }, st))
        } else if ps.unreadable {
            Some(("cannot read this folder", fg(p.red)))
        } else if ps.waiting {
            Some(("resolving folder…", st))
        } else {
            None
        };
        if let Some((m, s)) = msg {
            x = buf.put_str(x, y, max_x, m, s);
        } else {
            if ps.running {
                x = buf.put_str(x, y, max_x, "searching… ", st);
            }
            let n = ps.hits.len();
            x = buf.put_str(x, y, max_x, num_str(&mut nb, n), st);
            if ps.capped {
                x = buf.put_str(x, y, max_x, "+ (capped)", st);
            }
            x = buf.put_str(x, y, max_x, if n == 1 && !ps.capped { " match" } else { " matches" }, st);
            if ps.skipped_large > 0 {
                x = buf.put_str(x, y, max_x, " · ", st);
                x = buf.put_str(x, y, max_x, num_str(&mut nb, ps.skipped_large as usize), st);
                x = buf.put_str(x, y, max_x, " large skipped", st);
            }
            if ps.partial {
                x = buf.put_str(x, y, max_x, " · partial", st);
            }
        }
        if ps.query_capped {
            buf.put_str(x, y, max_x, " · limit 1024 B", st);
        }
        y += 1;
    }
    let body = usize::from(max_y.saturating_sub(y));
    ps.scroll_into_view(body);
    let max_loc = usize::from(text.width) / 2;
    let end = ps.hits.len().min(ps.top + body);
    for (offset, hit) in ps.hits[ps.top..end].iter().enumerate() {
        let row_y = y + offset as u16;
        let sel_mod = if ps.top + offset == ps.sel { Modifier::REVERSED } else { Modifier::EMPTY };
        let (loc_st, txt_st) = (fg(p.blue).add_modifier(sel_mod), fg(p.text).add_modifier(sel_mod));
        let rel = hit.display_path();
        let lnum = num_str(&mut nb, hit.line as usize);
        let fitted;
        let rel_show = if max_loc >= 8 && str_width(rel) + lnum.len() + 5 > usize::from(text.width) {
            fitted = fit(rel, max_loc.saturating_sub(lnum.len() + 1));
            fitted.as_str()
        } else {
            rel
        };
        let cx = buf.put_str(text.x, row_y, max_x, rel_show, loc_st);
        let cx = buf.put_str(cx, row_y, max_x, ":", loc_st);
        let cx = buf.put_str(cx, row_y, max_x, lnum, loc_st);
        let mut cx = buf.put_str(cx, row_y, max_x, "  ", txt_st);
        let avail = usize::from(max_x.saturating_sub(cx));
        let (lead, vis, trail) =
            window_snippet(&hit.snippet, usize::from(hit.match_start), usize::from(hit.match_len), avail);
        if lead {
            cx = buf.put_str(cx, row_y, max_x, "…", txt_st);
        }
        cx = buf.put_str(cx, row_y, max_x, vis, txt_st);
        if trail {
            buf.put_str(cx, row_y, max_x, "…", txt_st);
        }
    }
    push_lit(status, "Up/Down move · Enter open · Esc close", p.dim);
}

#[inline(never)]
fn draw_help(buf: &mut Buffer, text: Rect, p: &Palette, app: &mut App, status: &mut Status, top: usize) {
    let lines = cached_help_lines(&mut app.help_cache, usize::from(text.width), &app.keymap);
    let top = top.min(lines.len().saturating_sub(usize::from(text.height)));
    app.help = Some(top);
    let max_x = text.x + text.width;
    let end = lines.len().min(top + usize::from(text.height));
    for (offset, (left, color, right, bright)) in lines[top..end].iter().enumerate() {
        let y = text.y + offset as u16;
        let x = buf.put_str(text.x, y, max_x, left, fg(*color));
        if !right.is_empty() {
            buf.put_str(x, y, max_x, right, if *bright { half(theme()) } else { p.dim });
        }
    }
    #[cfg(feature = "extras")]
    if let Some(sel) = app.help_sel {
        for (i, start, part) in help_cut(lines, sel) {
            if let Some(y) = i.checked_sub(top).filter(|&y| y < usize::from(text.height)) {
                let x = text.x.saturating_add(start as u16);
                buf.put_str(x, text.y + y as u16, max_x, &part, fg(p.text).add_modifier(Modifier::REVERSED));
            }
        }
    }
    #[cfg(feature = "git")]
    let hint =
        "keys and git letters: F1, Alt-H, Esc or Shift-Right closes, Up, Down or the wheel scroll, a drag copies";
    #[cfg(not(feature = "git"))]
    let hint = "keys: F1, Alt-H, Esc or Shift-Right closes, Up or Down scrolls";
    push_lit(status, hint, p.dim);
}

#[cfg(feature = "git-write")]
#[inline(never)]
fn draw_commit(
    buf: &mut Buffer,
    text: Rect,
    p: &Palette,
    c: &mut crate::commit::Commit,
    field_rect: &mut Option<FieldRect>,
) {
    let head = match c.step {
        0 | 1 => "checking scope...".to_string(),
        2 => {
            let only = ["", "[as on disk] ", "[staged only] "][c.only.map_or(0, |o| 1 + usize::from(o))];
            format!("{only}{} on {}", crate::pathbar::shown(&c.scope.0), c.snap.branch)
        }
        _ => "committing...".to_string(),
    };
    let body = usize::from(text.height).saturating_sub(2);
    // staged only shows the staged paths, and Enter waits for them to show.
    c.seen |= c.only == Some(true) && c.step == 2;
    let mut all: Vec<(char, &std::path::PathBuf)> = Vec::new();
    if c.only == Some(true) {
        for f in &c.snap.staged {
            all.push(('S', f));
        }
    } else {
        for r in &c.snap.rows {
            all.push((r.0, &r.1));
        }
    }
    c.top = c.top.min(all.len().saturating_sub(body));
    let max_x = text.x + text.width;
    let max_y = text.y + text.height.saturating_sub(1);
    let mut y = text.y;
    if y < max_y {
        buf.put_str(text.x, y, max_x, &clean(&head), fg(p.blue));
        y += 1;
    }
    for &(m, f) in all.iter().skip(c.top) {
        if y >= max_y {
            break;
        }
        let color = match m {
            'A' => fg(p.green),
            'D' => fg(p.red),
            '?' => p.dim,
            _ => fg(p.yellow),
        };
        buf.put_str(text.x, y, max_x, &clean(&format!("{m} {}", f.to_string_lossy())), color);
        y += 1;
    }
    if text.height > 1 {
        let cy = text.y + text.height - 1;
        draw_field(buf, text.x, cy, max_x, &mut c.field);
        if c.step <= 2 {
            *field_rect = Some(FieldRect { kind: FieldKind::Commit, y: cy, x: text.x, max_x });
        }
    }
}

#[cfg(feature = "git-write")]
#[inline(never)]
fn draw_push(buf: &mut Buffer, text: Rect, p: &Palette, b: &mut crate::push::Bar) {
    let mut rows = Vec::new();
    let w = usize::from(text.width);
    for l in &b.lines {
        rows.extend(rows_of(&clean(l), w, 0));
    }
    (b.top, b.seen) = (b.top.min(rows.len().saturating_sub(usize::from(text.height))), true);
    for (y, s) in (text.y..text.y + text.height).zip(&rows[b.top..]) {
        buf.put_str(text.x, y, text.x + text.width, s, fg(p.text));
    }
}

#[cfg(feature = "git")]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_diff(
    buf: &mut Buffer,
    text: Rect,
    p: &Palette,
    app: &mut App,
    tag: Option<&crate::git::Tag>,
    status: &mut Status,
) {
    let gut = app.git.gut(tag);
    let note = app.diff_note(gut).to_string();
    let pending = gut.and(tag).is_some_and(|t| app.git.pending(t));
    let Some(d) = &mut app.diff else { return };
    let rows = if let Some(Gut::Rows(rows, ..) | Gut::Log(rows, ..)) = gut { &rows[..] } else { &[] };
    d.seen = if let Some(Gut::Rows(_, _, key)) = gut { Some(key.clone()) } else { None };
    let busy = if pending { "refreshing · " } else { "" };
    let modes = ["[unstaged: index → disk] ", "[staged: HEAD → index] ", "[all: HEAD → disk] ", "[log] "];
    let (log, kind) = (d.log.is_some(), modes[if d.log.is_some() { 3 } else { usize::from(d.mode) }]);
    let room = usize::from(text.width).saturating_sub(str_width(busy) + str_width(kind));
    let path = if room == 0 { String::new() } else { fit(&clean(&crate::pathbar::shown(&d.path)), room) };
    let head = format!("{busy}{kind}{path}");
    let dirty = app.doc.as_ref().is_some_and(|doc| doc.path == d.path && doc.buf.dirty());
    let body = usize::from(text.height).saturating_sub(1 + usize::from(dirty)).max(1);
    d.sel = d.sel.min(rows.len().saturating_sub(1));
    let mut max_line: Option<usize> = None;
    for r in rows {
        if let Some(m) = r.1.max(r.2) {
            max_line = Some(max_line.map_or(m, |cur| cur.max(m)));
        }
    }
    let w = max_line.map_or(1, |n| (n + 1).ilog10() as usize + 1);
    match gut {
        Some(Gut::Log(rows, _, more)) if d.path.as_os_str().is_empty() => {
            let n = match (rows.len(), more) {
                (n, true) => format!("the last {n} commits"),
                (1, _) => "1 commit".into(),
                (n, _) => format!("{n} commits"),
            };
            push_own(status, format!("{n} · Esc goes back"), p.dim);
        }
        _ if log => push_lit(status, "Esc goes back", p.dim),
        _ => {}
    }
    let max_x = text.x + text.width;
    let max_y = text.y + text.height;
    let mut y = text.y;
    if y < max_y {
        buf.put_str(text.x, y, max_x, &head, fg(p.blue));
        y += 1;
    }
    if dirty && y < max_y {
        buf.put_str(text.x, y, max_x, "unsaved edits are not in this diff", fg(p.yellow));
        y += 1;
    }
    if !note.is_empty() && y < max_y {
        buf.put_str(text.x, y, max_x, &note, p.dim);
        y += 1;
    }
    let skip = d.sel / body * body;
    for (i, (sign, old, new, s)) in rows.iter().enumerate().skip(skip) {
        if y >= max_y {
            break;
        }
        let color = fg(match *sign {
            '@' => p.blue,
            '+' => p.green,
            '-' => p.red,
            _ => p.text,
        });
        let style = if i == d.sel { color.add_modifier(Modifier::REVERSED) } else { color };
        let line = if log {
            clean(s)
        } else {
            let o = old.map_or(String::new(), |n| (n + 1).to_string());
            let n = new.map_or(String::new(), |n| (n + 1).to_string());
            format!("{o:>w$} {n:>w$} {sign}{}", clean(s))
        };
        buf.put_str(text.x, y, max_x, &line, style);
        y += 1;
    }
}

pub fn draw(frame: &mut Frame<'_>, app: &mut App) {
    let p = palette();
    let area = frame.area();
    // A new size moves the rows under a drag, so the drag ends.
    #[cfg(feature = "extras")]
    if app.size != (area.width, area.height) {
        app.tree_drag = None;
    }
    app.size = (area.width, area.height);
    app.field_rect = None;
    let tree_w = app.tree_w();
    let body_h = area.height.saturating_sub(1);
    let buf = frame.buffer_mut();

    // Row 0 ends with the name and version only: no branch badge.
    let version_w = (VERSION.len() as u16).min(area.width);
    let path_w = area.width.saturating_sub(version_w + 1);
    match &mut app.bar {
        Some(bar) => {
            _ = draw_field(buf, 0, 0, path_w, bar);
            app.field_rect = Some(FieldRect { kind: FieldKind::Path, y: 0, x: 0, max_x: path_w });
        }
        None => {
            let mut style = fg(p.blue);
            #[cfg(feature = "extras")]
            let target = app
                .tree_drag
                .as_ref()
                .and_then(|d| d.dst.as_ref())
                .is_some_and(|p| p.as_os_str() == app.tree.root.as_os_str());
            #[cfg(not(feature = "extras"))]
            let target = false;
            if app.tree.root_selected || target {
                style = style.add_modifier(if app.focus == Focus::Tree { Modifier::REVERSED } else { Modifier::BOLD });
            }
            // Highlight only the path text, matching the tree rows.
            buf.put_str(0, 0, path_w, &clean(&crate::pathbar::shown(&app.tree.root)), style);
        }
    }
    let ver_x = area.width.saturating_sub(version_w);
    buf.put_str(ver_x, 0, area.width, VERSION, p.dim);

    let tree_h = app.tree_h();
    app.tree.scroll_into_view(tree_h);
    let focused = app.focus == Focus::Tree;
    // Alt-G has no listing, so it shows its own note when it has no row.
    let (pick, git) = (app.tree.picking(), &app.git);
    let filtering = !app.tree.filter.is_empty();
    let scanning = app.tree.scanning();
    let end = app.tree.filter_end();
    if filtering && app.tree.rows.is_empty() && tree_h > 0 {
        let (note, color) = match end {
            _ if scanning => ("searching...", p.dim),
            ScanEnd::Unreadable => ("cannot read this folder", fg(p.red)),
            ScanEnd::Capped | ScanEnd::CappedPartial => ("search limit reached", p.dim),
            ScanEnd::Partial => ("incomplete search", p.dim),
            _ => ("no matches", p.dim),
        };
        buf.put_str(0, 1, tree_w, note, color);
    } else if pick && app.tree.rows.is_empty() && tree_h > 0 {
        let note = ["changed files unavailable", "no changed files"][usize::from(git.source.is_some())];
        buf.put_str(0, 1, tree_w, if git.settled { note } else { "loading" }, p.dim);
    } else if !filtering && !pick && app.tree.loading(&app.tree.root) {
        if tree_h > 0 {
            buf.put_str(0, 1, tree_w, "loading", p.dim);
        }
    } else if !filtering && !pick && app.tree.unreadable(&app.tree.root) && app.tree.rows.is_empty() {
        if tree_h > 0 {
            buf.put_str(0, 1, tree_w, "cannot read this folder", fg(p.red));
        }
    } else {
        let start = app.tree.top.min(app.tree.rows.len());
        let end = start.saturating_add(tree_h).min(app.tree.rows.len());
        // The item that Ctrl-X marked shows faint. During a drag, the dragged item does, and the target shows selected.
        let sel = (app.bar.is_none() && !app.tree.root_selected).then_some(app.tree.sel);
        let moving = app.cut.as_ref().map(|c| c.0.as_path());
        #[cfg(feature = "extras")]
        let drag = app.tree_drag.as_ref().filter(|d| d.active);
        // One path buffer serves every row, and only the rows on screen are compared with the marked and dragged items.
        let mut row_path = std::path::PathBuf::new();
        for (offset, i) in (start..end).enumerate() {
            let r = &app.tree.rows[i];
            let y = 1 + offset as u16;
            let field = match &mut app.naming {
                Some((Naming::Rename(path, _), bar)) if r.path_eq(path) => Some(bar),
                _ => None,
            };
            let rpath = r.path_in(&mut row_path);
            // A file that Alt-G lists as deleted is not the item at its path: a folder there can be.
            let gone = !r.dir && app.tree.deletions().is_some_and(|paths| paths.contains(rpath));
            // With the path bar open, the selector is on the path line, so no tree row shows as selected.
            let is = |p: &std::path::Path| !r.note && !gone && rpath == p;
            let (selected, moving) = (sel == Some(i), moving.is_some_and(is));
            #[cfg(feature = "extras")]
            let (selected, moving) = match drag {
                Some(d) => (d.dst.as_deref().is_some_and(is), is(&d.src)),
                None => (selected, moving),
            };
            let shape @ (depth, open) = app.tree.rows.shape(i);
            let shown = app.git.shown(rpath, r.dir, open);
            let shown = if gone { (Some(Mark::Ahead), shown.1) } else { shown };
            let loading = !filtering && !pick && open && app.tree.loading(rpath);
            let unreadable = !filtering && !pick && open && app.tree.unreadable(rpath);
            let is_ren = field.is_some();
            draw_tree_row(buf, p, y, tree_w, r, shape, selected, focused, field, shown, loading, unreadable, moving);
            if is_ren {
                let fx = (depth.saturating_mul(2) + 2).min(usize::from(tree_w)) as u16;
                app.field_rect = Some(FieldRect { kind: FieldKind::Rename, y, x: fx, max_x: tree_w });
            }
        }
    }
    // The last tree row holds the name field of Ctrl-N, or the filter.
    let last_y = 1 + tree_h as u16;
    match &mut app.naming {
        Some((Naming::New(..), bar)) => {
            let x = buf.put_str(0, last_y, tree_w, "new: ", p.dim);
            draw_field(buf, x, last_y, tree_w, bar);
            app.field_rect = Some(FieldRect { kind: FieldKind::New, y: last_y, x, max_x: tree_w });
        }
        _ if filtering => {
            let query = clean(&app.tree.filter);
            let width = usize::from(tree_w);
            let mut remaining = width;
            let mut start = query.len();
            for (i, cluster) in query.grapheme_indices(true).rev() {
                let cols = usize::from(cell_width(&bounded_cluster(cluster)));
                if cols > remaining {
                    break;
                }
                remaining -= cols;
                start = i;
            }
            let mut x = 0;
            if start == 0 && remaining >= 8 {
                x = buf.put_str(0, last_y, tree_w, "filter", p.dim);
                if remaining > 11
                    && let Some(scope) = app.tree.filter_scope().and_then(|p| p.strip_prefix(&app.tree.root).ok())
                    && !scope.as_os_str().is_empty()
                {
                    let rel = clean(&scope.to_string_lossy());
                    let room = remaining - 11;
                    let name = if str_width(&rel) <= room {
                        rel
                    } else {
                        clean(&scope.file_name().unwrap_or_default().to_string_lossy())
                    };
                    x = buf.put_str(x, last_y, tree_w, " (", p.dim);
                    let end = buf.put_str(x, last_y, x + room as u16, &name, p.dim);
                    if end == x {
                        x = buf.put_str(x, last_y, tree_w, "…", p.dim);
                    } else {
                        x = end;
                    }
                    x = buf.put_str(x, last_y, tree_w, ")", p.dim);
                }
                x = buf.put_str(x, last_y, tree_w, ": ", p.dim);
            }
            let visible = if start == query.len() { "…" } else { crate::text::str_from(&query, start) };
            let x = buf.put_str(x, last_y, tree_w, visible, fg(p.text));
            let suffix = match end {
                _ if scanning => " …",
                ScanEnd::Capped => " capped",
                ScanEnd::Partial => " incomplete",
                ScanEnd::CappedPartial if tree_w.saturating_sub(x) >= 19 => " capped, incomplete",
                ScanEnd::CappedPartial => " capped",
                _ => "",
            };
            if str_width(suffix) <= usize::from(tree_w.saturating_sub(x)) {
                buf.put_str(x, last_y, tree_w, suffix, p.dim);
            }
        }
        _ => {}
    }

    // 1-column vertical divider between the tree and the edit pane.
    if tree_w < area.width {
        buf.put_vline(tree_w, 1, 1 + body_h, '│', fg(p.divider));
    }
    let inner = Rect::new(
        tree_w.saturating_add(1).min(area.width),
        1,
        area.width.saturating_sub(tree_w.saturating_add(1)),
        body_h,
    );
    let text = Rect::new(inner.x, inner.y, inner.width, inner.height.saturating_sub(1));
    // A message goes after the name and its mark, at `msg_at`.
    // An unsaved file during a preview takes the last two spans, its name and its mark.
    let (mut status, mut msg_at, mut unsaved): (Status, usize, bool) = (Vec::new(), 0, false);
    let mut seek_dirty = None;
    let shown = app.doc_shown();
    let tag = app.gutter_tag();
    // A pane that changed its size keeps the cursor row on the screen. The width is that of draw_text.
    let digits = app.doc.as_ref().filter(|_| shown).map(|d| d.buf.lines.len().max(1).ilog10() as usize + 1);
    let w = digits.map(|n| usize::from(text.width).saturating_sub(n + 1).max(1));
    if let Some(size) = w.map(|w| (w, usize::from(text.height))).filter(|&size| size != app.doc_size) {
        (app.doc_size, (app.layout.w, app.layout.h)) = (size, size);
        app.reveal();
    }
    app.layout.rows.clear();
    let gut_off = app.git.gut(tag.as_ref()) == Some(&Gut::Off);
    let mut overlay_drawn = false;
    if let Some(top) = app.help {
        draw_help(buf, text, p, app, &mut status, top);
        overlay_drawn = true;
    }
    if !overlay_drawn && let Some(ps) = &mut app.psearch {
        draw_psearch(buf, text, p, ps, &mut app.field_rect, &mut status);
        overlay_drawn = true;
    }
    #[cfg(feature = "git-write")]
    if !overlay_drawn && let Some(c) = &mut app.commit {
        draw_commit(buf, text, p, c, &mut app.field_rect);
        overlay_drawn = true;
    }
    #[cfg(feature = "git-write")]
    if !overlay_drawn && let Some(b) = &mut app.push {
        draw_push(buf, text, p, b);
        overlay_drawn = true;
    }
    #[cfg(feature = "git")]
    if !overlay_drawn && app.diff.is_some() {
        draw_diff(buf, text, p, app, tag.as_ref(), &mut status);
        overlay_drawn = true;
    }
    if overlay_drawn {
    } else if let Some(path) = &app.opening {
        if text.height > 0 {
            buf.put_str(text.x, text.y, text.x + text.width, &format!("loading {}", name_of(path)), p.dim);
        }
    } else if let (true, Some(doc)) = (shown, &mut app.doc) {
        doc.syntax.edited(std::mem::replace(&mut doc.buf.touched, usize::MAX));
        let (cursor, wraps) = (Some((doc.buf.cur, doc.buf.selection())), &mut doc.buf.wraps);
        let (lines, syntax) = (&doc.buf.lines, &mut doc.syntax);
        draw_text(buf, text, lines, (doc.top, doc.row), cursor, (syntax, wraps), &mut app.layout);
        let b = &doc.buf;
        let plain = if app.focus == Focus::Edit { p.blue } else { p.text };
        push_own(&mut status, name_of(&doc.path), fg(name_tone(p, &app.git, &doc.path, plain)));
        if b.dirty() {
            push_lit(&mut status, " +", fg(p.yellow));
        }
        if doc.save_failed {
            push_lit(&mut status, "  not saved", fg(p.red));
        }
        msg_at = status.len();
        push_own(&mut status, format!("  ln {}, col {}", b.cur.line + 1, b.cur.col + 1), p.dim);
        if let Some(target) = &doc.out_link {
            push_own(&mut status, format!("  symlink → {}", clean(&crate::pathbar::shown(target))), fg(p.yellow));
        }
        if doc.links > 1 {
            push_own(&mut status, format!("  {} links", doc.links), fg(p.yellow));
        }
        if doc.changed {
            push_lit(&mut status, "  changed on disk", fg(p.yellow));
        }
        if gut_off {
            push_lit(&mut status, "  gutter off (filter attribute)", p.dim);
        }
        if doc.follow {
            push_lit(&mut status, "  following the end", fg(p.teal));
        }
        if app.seek.is_some() {
            seek_dirty = Some(b.dirty());
        }
    } else if let Some(view) = &mut app.view {
        let size = view.size().map(human).unwrap_or_default();
        push_own(&mut status, name_of(&view.path), fg(name_tone(p, &app.git, &view.path, p.text)));
        msg_at = 1;
        push_own(&mut status, format!("  {size}"), p.dim);
        match &view.content {
            Content::Text { lines, partial, .. } => {
                let (syntax, wraps) = (&mut view.syntax, &mut view.wraps);
                draw_text(buf, text, lines, (view.scroll, view.row), None, (syntax, wraps), &mut app.layout);
                let end = app.layout.rows.last().map_or(0, |r| r.0 + 1);
                let more = if *partial { ", first 64 KB" } else { "" };
                let range = format!("  lines {}-{end} of {}{more}", (view.scroll + 1).min(end), lines.len());
                push_own(&mut status, range, p.dim);
            }
            Content::Image(info) => {
                let tag = match info.dims {
                    Some((w, h)) => format!("  {} {w}x{h}", info.format),
                    None => format!("  {}", info.format),
                };
                push_own(&mut status, tag, p.dim);
                let title = format!("{} image", info.format);
                let detail = match info.dims {
                    Some((w, h)) => format!("{w} x {h}, {}", human(info.size)),
                    None => human(info.size),
                };
                let hint = if crate::preview::is_image_ext(&view.path) {
                    "Enter or Alt-O to open externally"
                } else {
                    "Alt-O to open externally"
                };
                let hint_row = if text.height >= 4 { 3 } else { 2 };
                for (row, line, color) in
                    [(0u16, title.as_str(), fg(p.blue)), (1, detail.as_str(), fg(p.text)), (hint_row, hint, p.dim)]
                {
                    if row < text.height {
                        buf.put_str(text.x, text.y + row, text.x + text.width, line, color);
                    }
                }
            }
            Content::Note(note) | Content::Media(_, note) => {
                if text.height > 0 {
                    buf.put_str(text.x, text.y, text.x + text.width, note, p.dim);
                }
            }
        }
        if let Some(doc) = app.doc.as_ref().filter(|d| d.buf.dirty()) {
            push_own(&mut status, format!("  {}", name_of(&doc.path)), fg(p.yellow));
            push_lit(&mut status, " +", fg(p.yellow));
            unsaved = true;
        }
    }
    let doc_name = || app.doc.as_ref().map(|d| name_of(&d.path)).unwrap_or_default();
    let (hint, over) = move_hint(app);
    let ask = match (&app.prompt, app.msg.as_ref().filter(|_| !over)) {
        (Some(Prompt::Unsaved(_)), _) => {
            Some(("", doc_name(), " has unsaved edits: S save, D discard, Esc cancel".into(), p.yellow))
        }
        (Some(Prompt::Delete(path, _)), _) => {
            Some(("delete ", name_of(path), format!("? Enter moves it to {}, Esc cancels", trash::BIN), p.red))
        }
        // A save that would write another file than the open one names that file in full.
        (Some(Prompt::Overwrite(_, real, _)), _) => {
            let after = " changed on disk: S save over it, D reload, Esc cancel";
            let other = app.doc.as_ref().is_some_and(|d| crate::slow::key(&d.path) != crate::slow::key(real));
            // A long path loses its start, so the end that names the file shows.
            let room = usize::from(area.width).saturating_sub(after.len());
            let name = if other { fit_tail(&clean(&crate::pathbar::shown(real)), room) } else { doc_name() };
            Some(("", name, after.into(), p.yellow))
        }
        (Some(Prompt::LinkSave(_, _, target, _)), _) => {
            let before = "save through symlink to ";
            let after = "? S save, Esc cancel";
            let room = usize::from(area.width).saturating_sub(before.len() + after.len());
            let shown = fit_tail(&clean(&crate::pathbar::shown(target)), room);
            Some((before, shown, after.into(), p.yellow))
        }
        (None, Some((msg, tone))) => {
            let (n, color) = match *tone {
                Tone::Bad => (0, p.red),
                Tone::Named(n) => (n, p.green),
                Tone::Copied(n) => (n, p.yellow),
            };
            let n = crate::text::byte_offset(msg, n);
            put_notice(&mut status, msg_at, clean(crate::text::str_from(msg, n)), fg(color));
            put_notice(&mut status, msg_at, format!("  {}", clean(crate::text::str_to(msg, n))), p.dim);
            None
        }
        (None, None) => {
            if let Some(hint) = hint {
                put_notice(&mut status, msg_at, format!("  {}", clean(&hint)), fg(p.blue));
            }
            None
        }
    };
    let (status_y, status_max) = (text.y + text.height, inner.x + inner.width);
    if ask.is_none()
        && let Some(doc_dirty) = seek_dirty
        && let Some((seek, bar)) = &mut app.seek
    {
        let ew: usize = status[msg_at..].iter().map(|(s, _)| str_width(s)).sum();
        let plan = seek_plan(usize::from(inner.width), &status[0].0, doc_dirty, ew, seek, bar);
        if plan.name_room == 0 {
            status.clear();
            if plan.dirty_only {
                push_lit(&mut status, "+", fg(p.yellow));
            }
        } else if !plan.extras {
            status.truncate(1 + usize::from(doc_dirty));
            if plan.name_room < str_width(&status[0].0) {
                status[0].0 = Cow::Owned(fit(&status[0].0, plan.name_room));
            }
        }
        if !status.is_empty() {
            status.push((Cow::Borrowed("  "), Style::default()));
        }
        push_lit(&mut status, plan.label, p.dim);
        let field_x = status.iter().fold(inner.x, |x, (s, st)| buf.put_str(x, status_y, status_max, s, *st));
        let field_max = inner.x + plan.max;
        let drawn_end = draw_field(buf, field_x, status_y, field_max, bar);
        let rect_max = if plan.counter.is_some() { drawn_end } else { field_max };
        app.field_rect = Some(FieldRect { kind: FieldKind::Seek, y: status_y, x: field_x, max_x: rect_max });
        let mut sx = drawn_end;
        if let Some((cnt, red)) = &plan.counter {
            sx = buf.put_str(sx, status_y, status_max, cnt, if *red { fg(p.red) } else { p.dim });
        }
        if !plan.extras
            && let Some((msg, tone)) = &app.msg
            && sx < status_max
        {
            let color = match *tone {
                Tone::Bad => p.red,
                Tone::Named(_) => p.green,
                Tone::Copied(_) => p.yellow,
            };
            buf.put_str(sx, status_y, status_max, &format!("  {}", clean(msg)), fg(color));
        }
        return;
    }
    // The names give way first, that of an unsaved file last, so the message and the mark after it show.
    let mut over = status.iter().map(|(s, _)| str_width(s)).sum::<usize>().saturating_sub(usize::from(inner.width));
    let unsaved = status.len().checked_sub(2).filter(|_| unsaved);
    if msg_at > 0 {
        for at in [Some(0), unsaved] {
            if let Some(at) = at
                && over > 0
            {
                let (content, _) = &mut status[at];
                let old_w = str_width(content);
                let cut = fit(content, old_w.saturating_sub(over));
                over = over.saturating_sub(old_w.saturating_sub(str_width(&cut)));
                *content = Cow::Owned(cut);
            }
        }
    }
    let bare = status.is_empty();
    let mut sx = inner.x;
    for (s, style) in &status {
        sx = buf.put_str(sx, status_y, status_max, s, *style);
    }
    // A prompt takes the whole bottom row, and a long name is cut first, so its keys show.
    let Some((before, name, after, color)) = ask else {
        // Only the help and save keys that work show, and only while the tree or editor owns the keys.
        if !app.modal_open() {
            if bare {
                buf.put_str(sx, status_y, status_max, app.keymap.hint(2), p.dim);
            } else {
                // The help key goes at the right end, two cells clear of the status, and gives way to it.
                let label = app.keymap.hint(usize::from(app.focus == Focus::Tree));
                let w = label.len() as u16;
                if w > 0 && sx.saturating_add(2).saturating_add(w) <= status_max {
                    buf.put_str(status_max - w, status_y, status_max, label, p.dim);
                }
            }
        }
        return;
    };
    let py = area.height.saturating_sub(1);
    let name = fit(&name, usize::from(area.width).saturating_sub(before.len() + str_width(&after)));
    // In a very narrow window the start goes too, so the keys at the end still show.
    let ask = format!("{before}{name}{after}");
    buf.fill_row(py, 0, area.width, Style::default());
    buf.put_str(0, py, area.width, crate::text::str_from(&ask, tail(&ask, usize::from(area.width))), fg(color));
}

/// The bottom row of a tree move: the target of a drag, which goes over a notice (true), or the keys for the item
/// that Ctrl-X marked while those keys reach the tree. Esc clears a filter before the mark.
#[inline(never)]
fn move_hint(app: &App) -> (Option<String>, bool) {
    use crate::fsio::leaf_text;
    #[cfg(feature = "extras")]
    if let Some(d) = app.tree_drag.as_ref().filter(|d| d.active) {
        let to = d.dst.as_ref().and_then(|p| p.strip_prefix(&app.tree.root).ok());
        let (how, to) = to.map_or((": release to cancel", std::path::Path::new("")), |to| (" to ./", to));
        return (Some(format!("move {}{how}{}", leaf_text(&d.src), to.display())), true);
    }
    let esc = if app.tree.filter.is_empty() { "Esc cancels" } else { "Esc twice cancels" };
    let cut = app.cut.as_ref().filter(|_| app.tree_has_keys());
    // A filter with no match leaves no row and no root row, so Ctrl-V has nowhere to move the item.
    let paste =
        if app.tree.root_selected || app.tree.selected().is_some_and(|r| !r.note) { "Ctrl-V here, " } else { "" };
    (cut.map(|c| format!("move {}: {paste}{esc}", leaf_text(&c.0))), false)
}

/// `text` cut to `width` columns on whole grapheme clusters using renderer cell widths, with "…" when cut.
#[inline(never)]
fn fit(text: &str, width: usize) -> String {
    if str_width(text) <= width {
        return text.to_string();
    }
    let mut out = crate::text::str_to(text, walk_cells(text, width.saturating_sub(1), false)).to_string();
    out.push('…');
    out
}

/// Puts `text` in color `c` into the bottom row at part `n`, before the parts after it.
#[inline(never)]
fn put_notice(s: &mut Status, n: usize, text: String, style: Style) {
    s.insert(n, (Cow::Owned(text), style));
}
