//! The gutter line diff: a record keeps its exact LF, CRLF or absent terminator, so a lone CR is text.
use std::collections::HashMap;

/// The most bytes and records of each side.
pub const BYTES: usize = 2 << 20;
pub const RECORDS: usize = 20_000;
/// The most edits that Myers looks for. More marks both middles as one replacement.
const EDITS: usize = 512;
/// The most frontier and match steps of Myers. More gives no result.
const STEPS: usize = 2_000_000;

/// The sorted rows of the hunk stops in the new text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hunks {
    pub stops: Vec<usize>,
}

/// True when `text` is UTF-8 with no NUL within the caps, checked before any record table is made.
fn fits(text: &[u8]) -> bool {
    let records =
        text.iter().filter(|&&b| b == b'\n').count() + usize::from(!text.ends_with(b"\n") && !text.is_empty());
    text.len() <= BYTES && records <= RECORDS && std::str::from_utf8(text).is_ok() && !text.contains(&0)
}

/// The records of a hunk: old start and end, new start and end.
pub type Edit = (usize, usize, usize, usize);
/// A row of the Alt-D view: the sign, the old and the new record, and the text.
pub type Row = (char, Option<usize>, Option<usize>, String);

/// The hunks of `new` against `old`. None when a side passes a cap, Myers passes its step cap, or `cancel` holds.
pub fn hunks(old: &[u8], new: &[u8], cancel: &dyn Fn() -> bool) -> Option<Hunks> {
    align(old, new, cancel, None)
}

/// The record ranges of the hunks of `rows`, in order.
#[cfg(feature = "git-write")]
pub fn edits(old: &[u8], new: &[u8]) -> Option<Vec<Edit>> {
    let mut edits = Vec::new();
    align(old, new, &|| false, Some(&mut edits)).map(|_| edits)
}

/// The Alt-D rows of `new` against `old`: a header and the changed records of each hunk, with one context
/// record before and after it where there is one. A record between two hunks goes to the earlier one.
pub fn rows(old: &[u8], new: &[u8], cancel: &dyn Fn() -> bool) -> Option<Vec<Row>> {
    let mut edits = Vec::new();
    align(old, new, cancel, Some(&mut edits))?;
    if edits.is_empty() {
        return Some(Vec::new());
    }
    let (a, b): (Vec<_>, Vec<_>) =
        (old.split_inclusive(|&b| b == b'\n').collect(), new.split_inclusive(|&b| b == b'\n').collect());
    let text = |r: &[u8]| {
        let s = r.strip_suffix(b"\n").map_or(r, |r| r.strip_suffix(b"\r").unwrap_or(r));
        std::str::from_utf8(s).unwrap_or_default().to_owned()
    };
    let mut rows = Vec::new();
    for (k, &(a0, a1, b0, b1)) in edits.iter().enumerate() {
        let pre = usize::from(a0 > 0 && (k == 0 || edits[k - 1].1 + 1 < a0));
        let post = usize::from(a1 < a.len() && !old.is_empty());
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

fn align(old: &[u8], new: &[u8], cancel: &dyn Fn() -> bool, mut edits: Option<&mut Vec<Edit>>) -> Option<Hunks> {
    let same = old == new;
    if !fits(old) || (!same && !fits(new)) || cancel() {
        return None;
    }
    if same {
        return Some(Hunks::default());
    }
    let ra: Vec<&[u8]> = old.split_inclusive(|&b| b == b'\n').collect();
    let rb: Vec<&[u8]> = new.split_inclusive(|&b| b == b'\n').collect();
    let p = ra.iter().zip(&rb).take_while(|(x, y)| x == y).count();
    let s = ra[p..].iter().rev().zip(rb[p..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (ma, mb) = (&ra[p..ra.len() - s], &rb[p..rb.len() - s]);
    let mut ids: HashMap<&[u8], u32> = HashMap::new();
    let mut id = |record| -> u32 {
        let next = ids.len() as u32;
        *ids.entry(record).or_insert(next)
    };
    let (mut a, mut b) = (Vec::with_capacity(ma.len()), Vec::with_capacity(mb.len()));
    for &r in ma {
        a.push(id(r));
    }
    for &r in mb {
        b.push(id(r));
    }
    let na = a.iter().copied().max().map_or(0, |m| m + 1);
    let all = || (vec![true; a.len()], vec![true; b.len()]);
    let (del, ins) = if b.iter().any(|&x| x < na) { myers(&a, &b, cancel)?.unwrap_or_else(all) } else { all() };
    let (mut stops, last) = (Vec::new(), rb.len().saturating_sub(1));
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && !del[i] && !ins[j] {
            (i, j) = (i + 1, j + 1);
            continue;
        }
        let (i0, j0) = (i, j);
        while (i < a.len() && del[i]) || (j < b.len() && ins[j]) {
            if i < a.len() && del[i] { i += 1 } else { j += 1 }
        }
        edits.iter_mut().for_each(|e| e.push((p + i0, p + i, p + j0, p + j)));
        // A pure deletion anchors at the first line after the hunk, the last line at the end, or row 0 when empty.
        stops.push(if j > j0 { p + j0 } else { (p + j).min(last) });
    }
    stops.dedup();
    Some(Hunks { stops })
}

/// The removed records of `a` and the added records of `b` by Myers: Some(None) at the edit cap, None at the step cap.
#[allow(clippy::type_complexity)]
fn myers(a: &[u32], b: &[u32], cancel: &dyn Fn() -> bool) -> Option<Option<(Vec<bool>, Vec<bool>)>> {
    let (n, m, off) = (a.len() as isize, b.len() as isize, EDITS as isize + 1);
    let (mut v, mut trace, mut steps) = (vec![0isize; 2 * off as usize + 1], Vec::new(), 0);
    for d in 0..=EDITS as isize {
        if cancel() {
            return None;
        }
        for k in (-d..=d).step_by(2) {
            let down = k == -d || (k != d && v[(off + k - 1) as usize] < v[(off + k + 1) as usize]);
            let mut x = if down { v[(off + k + 1) as usize] } else { v[(off + k - 1) as usize] + 1 };
            while steps < STEPS && x < n && x - k < m && x - k >= 0 && a[x as usize] == b[(x - k) as usize] {
                (x, steps) = (x + 1, steps + 1);
            }
            steps += 1;
            if steps > STEPS {
                return None;
            }
            v[(off + k) as usize] = x;
            if x >= n && x - k >= m {
                return Some(Some(back(&trace, d, (n, m), (a.len(), b.len()))));
            }
        }
        trace.extend((-d..=d).step_by(2).map(|k| v[(off + k) as usize]));
    }
    Some(None)
}

fn back(trace: &[isize], d: isize, (mut x, mut y): (isize, isize), lens: (usize, usize)) -> (Vec<bool>, Vec<bool>) {
    let (mut del, mut ins) = (vec![false; lens.0], vec![false; lens.1]);
    // The frontier after edit count e starts at e(e+1)/2 in the trace, with diagonal k at (k + e) / 2.
    let at = |e: isize, k: isize| trace[(e * (e + 1) / 2 + (k + e) / 2) as usize];
    for d in (1..=d).rev() {
        let k = x - y;
        let down = k == -d || (k != d && at(d - 1, k - 1) < at(d - 1, k + 1));
        let pk = if down { k + 1 } else { k - 1 };
        (x, y) = (at(d - 1, pk), at(d - 1, pk) - pk);
        if down { ins[y as usize] = true } else { del[x as usize] = true }
    }
    (del, ins)
}
