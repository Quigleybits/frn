//! The gutter line diff: a record keeps its exact LF, CRLF or absent terminator, so a lone CR is text.
use std::collections::HashMap;

/// The most bytes and records of each side.
pub const BYTES: usize = 2 << 20;
pub const RECORDS: usize = 20_000;
/// The most edits that Myers looks for. More marks both middles as one replacement.
const EDITS: usize = 512;
// The trace stores a record position plus at most one advance per edit.
const _: () = assert!(RECORDS + EDITS <= u16::MAX as usize);
/// The most frontier and match steps of Myers. More gives no result.
const STEPS: usize = 2_000_000;

/// The sorted rows of the hunk stops in the new text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hunks {
    pub stops: Vec<usize>,
}

/// Check both caps and the text before allocating any record tables.
fn checked(text: &[u8]) -> Option<(&str, usize)> {
    if text.len() > BYTES {
        return None;
    }
    let count = crate::simd::newlines(text) + usize::from(!text.ends_with(b"\n") && !text.is_empty());
    if count > RECORDS || crate::simd::find_byte(text, 0).is_some() {
        return None;
    }
    Some((std::str::from_utf8(text).ok()?, count))
}

/// The records of a hunk: old start and end, new start and end.
pub type Edit = (usize, usize, usize, usize);
/// A row of the Alt-D view: the sign, the old and the new record, and the text.
pub type Row = (char, Option<usize>, Option<usize>, String);

/// The hunks of `new` against `old`. None when a side passes a cap, Myers passes its step cap, or `cancel` holds.
pub fn hunks(old: &[u8], new: &[u8], cancel: &dyn Fn() -> bool) -> Option<Hunks> {
    let changes = align(old, new, cancel)?;
    // A pure deletion anchors at the next line, the last line at the end, or row 0 when empty.
    let last = changes.new.len().saturating_sub(1);
    let mut stops: Vec<_> = changes.edits.into_iter().map(|(_, _, start, _)| start.min(last)).collect();
    stops.dedup();
    Some(Hunks { stops })
}

/// Each edit indexes the same two record tables for alignment, display and staging.
#[derive(Default)]
pub struct Changes<'a> {
    pub old: Vec<&'a str>,
    pub new: Vec<&'a str>,
    pub edits: Vec<Edit>,
}

/// The Alt-D rows of `new` against `old`: a header and the changed records of each hunk, with one context
/// record before and after it where there is one. A record between two hunks goes to the earlier one.
pub fn rows(old: &[u8], new: &[u8], cancel: &dyn Fn() -> bool) -> Option<Vec<Row>> {
    let Changes { old: a, new: b, edits } = align(old, new, cancel)?;
    let text = |r: &str| r.strip_suffix('\n').map_or(r, |r| r.strip_suffix('\r').unwrap_or(r)).to_owned();
    let mut rows = Vec::new();
    for (k, &(a0, a1, b0, b1)) in edits.iter().enumerate() {
        let pre = usize::from(a0 > 0 && (k == 0 || edits[k - 1].1 + 1 < a0));
        let post = usize::from(a1 < a.len());
        // A range with no records starts at the record before it, as in `git diff`.
        let (oc, nc) = (a1 - a0 + pre + post, b1 - b0 + pre + post);
        let head = format!("@ -{},{oc} +{},{nc} @@", a0 - pre + usize::from(oc > 0), b0 - pre + usize::from(nc > 0));
        rows.push(('@', None, None, head));
        for i in a0 - pre..a0 {
            rows.push((' ', Some(i), Some(b0 - 1), text(b[b0 - 1])));
        }
        for (off, r) in a[a0..a1].iter().enumerate() {
            rows.push(('-', Some(a0 + off), None, text(r)));
        }
        for (off, r) in b[b0..b1].iter().enumerate() {
            rows.push(('+', None, Some(b0 + off), text(r)));
        }
        for i in a1..a1 + post {
            rows.push((' ', Some(i), Some(b1), text(b[b1])));
        }
    }
    Some(rows)
}

/// Retain terminators for exact comparisons and the missing-final-newline marker in patches.
fn records((text, count): (&str, usize)) -> Vec<&str> {
    let mut lines = Vec::with_capacity(count);
    let mut rest = text;
    while let Some(i) = crate::simd::find_byte(rest.as_bytes(), b'\n') {
        let (line, tail) = rest.split_at(i + 1);
        lines.push(line);
        rest = tail;
    }
    if !rest.is_empty() {
        lines.push(rest);
    }
    lines
}

pub fn align<'a>(old: &'a [u8], new: &'a [u8], cancel: &dyn Fn() -> bool) -> Option<Changes<'a>> {
    let a = checked(old)?;
    // A mode-only change can borrow the same blob for both slices.
    if std::ptr::eq(old, new) || old == new {
        return (!cancel()).then(Changes::default);
    }
    let b = checked(new)?;
    if cancel() {
        return None;
    }
    let (old, new) = (records(a), records(b));
    let edits = edits(&old, &new, cancel)?;
    Some(Changes { old, new, edits })
}

fn edits(ra: &[&str], rb: &[&str], cancel: &dyn Fn() -> bool) -> Option<Vec<Edit>> {
    let p = ra.iter().zip(rb).take_while(|(x, y)| x == y).count();
    let s = ra[p..].iter().rev().zip(rb[p..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (ma, mb) = (&ra[p..ra.len() - s], &rb[p..rb.len() - s]);
    let single = || Some(vec![(p, p + ma.len(), p, p + mb.len())]);
    if ma.is_empty() || mb.is_empty() || (ma.len() == 1 && mb.len() == 1) {
        return single();
    }
    // A shared record gets the same ID on both sides. Only IDs below `na` can match the old side.
    fn intern<'a>(lines: &[&'a str], ids: &mut HashMap<&'a [u8], u32>) -> Vec<u32> {
        let mut out = Vec::with_capacity(lines.len());
        for line in lines {
            let next = ids.len() as u32;
            out.push(*ids.entry(line.as_bytes()).or_insert(next));
        }
        out
    }
    let mut ids = crate::new_map();
    let a = intern(ma, &mut ids);
    let na = ids.len() as u32;
    let b = intern(mb, &mut ids);
    if !b.iter().any(|&x| x < na) {
        return single();
    }
    let Some((del, ins)) = myers(&a, &b, cancel)? else { return single() };
    let mut edits = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < del.len() || j < ins.len() {
        let (i0, j0) = (i, j);
        while i < del.len() && del[i] {
            i += 1;
        }
        while j < ins.len() && ins[j] {
            j += 1;
        }
        if i != i0 || j != j0 {
            edits.push((p + i0, p + i, p + j0, p + j));
        }
        // The next pair is unchanged, or we reached the ends of both sides.
        i += 1;
        j += 1;
    }
    Some(edits)
}

/// Both passes choose the same predecessor, preferring a deletion on a tie. The previous
/// frontier starts at (d-1)*d/2. Its two candidates are adjacent, except at the edges.
fn previous(trace: &[u16], d: isize, k: isize) -> (isize, isize) {
    let right = ((d - 1) * d / 2 + (k + d) / 2) as usize;
    if k == -d || (k != d && trace[right - 1] < trace[right]) {
        (trace[right] as isize, k + 1)
    } else {
        (trace[right - 1] as isize, k - 1)
    }
}

/// The removed records of `a` and the added records of `b` by Myers: Some(None) at the edit cap, None at the step cap.
#[allow(clippy::type_complexity)]
fn myers(a: &[u32], b: &[u32], cancel: &dyn Fn() -> bool) -> Option<Option<(Vec<bool>, Vec<bool>)>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let (mut trace, mut steps) = (Vec::new(), 0);
    for d in 0..=EDITS as isize {
        if cancel() {
            return None;
        }
        for k in (-d..=d).step_by(2) {
            let mut x = if d == 0 {
                0
            } else {
                let (x, prev) = previous(&trace, d, k);
                x + isize::from(prev < k)
            };
            while steps < STEPS && x < n && x - k < m && x - k >= 0 && a[x as usize] == b[(x - k) as usize] {
                (x, steps) = (x + 1, steps + 1);
            }
            steps += 1;
            if steps > STEPS {
                return None;
            }
            if x >= n && x - k >= m {
                return Some(Some(back(&trace, d, (n, m), (a.len(), b.len()))));
            }
            trace.push(x as u16);
        }
    }
    Some(None)
}

fn back(trace: &[u16], d: isize, (mut x, mut y): (isize, isize), lens: (usize, usize)) -> (Vec<bool>, Vec<bool>) {
    let (mut del, mut ins) = (vec![false; lens.0], vec![false; lens.1]);
    for d in (1..=d).rev() {
        let k = x - y;
        let (px, prev) = previous(trace, d, k);
        (x, y) = (px, px - prev);
        if prev > k { ins[y as usize] = true } else { del[x as usize] = true }
    }
    (del, ins)
}
