//! The Tab modes of Alt-D and the stage keys, on an exact snapshot of one path, with native git.

use crate::git::{Gut, stdin_of};
use crate::spawn::Output;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
use std::path::Path;
#[cfg(feature = "git-write")]
use std::path::PathBuf;
use std::rc::Rc;

/// A git run: its arguments, paths and stdin, and its output (the Read class) or none (the Write class).
pub type Run<'a, T = Output> = &'a dyn Fn(&[&str], &[&OsStr], Option<File>) -> Result<T, String>;
/// The index part (HEAD, its entry, the index records, intent) and the disk part (presence, exec bit, clean OID).
pub type Key = (Vec<u8>, Vec<u8>);
/// A stage key (`s`, `u`, `S` or `U`) on a path from the top folder, in a mode, on a hunk (from 1) of the drawn key,
/// or with no key for Alt-S and Alt-U, which take a fresh snapshot.
#[cfg(feature = "git-write")]
pub type Act = (PathBuf, char, u8, usize, Option<Key>);
/// A side of the diff when present: its mode and its text.
/// A mode-only change has two modes but needs just one copy of the blob.
type Blob = (String, Rc<Vec<u8>>);
type Side = Option<Blob>;
const EMPTY: [&str; 2] =
    ["e69de29bb2d1d6434b8b29ae775ad8c2e48c5391", "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813"];

/// The snapshot of a path: its key, the sides of the mode, the hash of the disk text, whether HEAD is unborn, and
/// for a snapshot with no text whether the index differs from both HEAD and the disk.
#[cfg_attr(not(feature = "git-write"), allow(dead_code))]
pub struct Snap {
    pub key: Key,
    pub sides: [Side; 2],
    pub disk: u64,
    pub unborn: bool,
    pub mixed: Result<bool, String>,
}

/// Opens `raw` beneath the pinned `top` directory handle without following symlinks or escaping `top`.
fn open_beneath(top: &File, raw: &OsStr, flags: libc::c_int) -> std::io::Result<Option<File>> {
    let c = std::ffi::CString::new(raw.as_bytes()).map_err(std::io::Error::other)?;
    let resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS;
    match crate::fsio::openat2_raw(top.as_raw_fd(), &c, (flags | libc::O_CLOEXEC) as u64, resolve) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Complete a cached diff command with the exact revision (unless unborn) and
/// an option terminator before any paths.
pub fn diff_args<'a>(flags: &[&'a str], head: Option<&'a str>) -> Vec<&'a str> {
    let mut args = Vec::with_capacity(flags.len() + 3);
    args.extend_from_slice(flags);
    if let Some(oid) = head {
        args.extend(["--end-of-options", oid]);
    }
    args.push("--");
    args
}

/// The snapshot of `raw` in `mode` (0 index → disk, 1 HEAD → index, 2 HEAD → disk), with the side texts when `text`.
pub fn snap(run: Run, top: &Path, raw: &OsStr, mode: u8, text: bool) -> Result<Snap, String> {
    let failed = || "no diff: git failed or took over 10 seconds".to_string();
    let call = |a: &[&str], p: &[&OsStr], i| run(a, p, i).ok().filter(|o| o.status.success()).map(|o| o.stdout);
    let head = call(&["rev-parse", "--verify", "-q", "HEAD"], &[], None).unwrap_or_default();
    let (head, end) = (crate::git::text(head.trim_ascii_end()), "--end-of-options");
    let tree = if head.is_empty() {
        Some(vec![])
    } else {
        call(&["ls-tree", "-z", "--full-tree", end, head.as_str()], &[raw], None)
    };
    let index = call(&["ls-files", "--stage", "-v", "-z", "--"], &[raw], None).ok_or_else(failed)?;
    let tree = tree.ok_or_else(failed)?;
    let h = pick_record(&tree, raw, false)?;
    let i = pick_record(&index, raw, true)?;
    // Intent-to-add gives no exact record without a HEAD entry and `D` with one.
    let intent = match i {
        Some((_, oid)) if EMPTY.contains(&oid) => {
            let args = ["diff", "--cached", "--name-status", "-z", "--no-renames", "--ita-invisible-in-index"];
            let args = diff_args(&args, (!head.is_empty()).then_some(head.as_str()));
            let out = call(&args, &[raw], None).ok_or_else(failed)?;
            if h.is_some() { out.starts_with(b"D\0") } else { out.is_empty() }
        }
        _ => false,
    };
    let i = i.filter(|_| !intent);
    let top_fd = crate::fsio::here(top, true).map_err(|e| format!("cannot read the file: {e}"))?;
    let file = open_beneath(&top_fd, raw, libc::O_RDONLY | libc::O_NONBLOCK)
        .map_err(|e| format!("cannot read the file: {e}"))?;
    let meta = file.as_ref().map(File::metadata).transpose().map_err(|e| e.to_string())?;
    if meta.as_ref().is_some_and(|m| !m.is_file()) {
        return Err("frn stages only files".into());
    }
    let bytes = if text
        && mode != 1
        && let (Some(f), Some(m)) = (file.as_ref(), meta.as_ref())
    {
        let before = Some(crate::preview::fingerprint(m));
        let (s, partial) =
            crate::preview::read_known(&crate::fsio::fd_path(f), Ok(m.clone()), crate::diff::BYTES as u64)?;
        let fp = |r: std::io::Result<std::fs::Metadata>| r.ok().as_ref().map(crate::preview::fingerprint);
        let at_now = open_beneath(&top_fd, raw, libc::O_PATH).ok().flatten().and_then(|p| fp(p.metadata()));
        if fp(f.metadata()) != before || at_now != before {
            return Err("the file changed while frn read it".into());
        }
        if partial {
            return Err("no diff: the file is over 2 MiB".into());
        }
        s.into_bytes()
    } else {
        vec![]
    };
    let mut at = OsString::from("--path=");
    at.push(raw);
    // The clean OID of the shown bytes, or of the checked file itself when no disk text shows ([staged] and `u`).
    let input = if text && mode != 1 { meta.as_ref().map(|_| stdin_of(&bytes)).transpose()? } else { file };
    let hash = ["-c", "core.safecrlf=false", "hash-object", "--stdin"];
    let clean = input.map(|f| call(&hash, &[at.as_os_str()], Some(f)).ok_or_else(failed)).transpose()?;
    let exec = meta.as_ref().is_some_and(|m| m.permissions().mode() & 0o100 != 0);
    let trust = call(&["config", "--get", "--type=bool", "--default=true", "core.fileMode"], &[], None);
    let mode_of = match trust.ok_or_else(failed)? == b"true\n" {
        true => ["100644", "100755"][usize::from(exec)],
        false => i.map_or("100644", |(mode, _)| mode),
    };
    let blob = |(m, oid): (&str, &str)| -> Result<Blob, String> {
        let got = if text {
            call(&["cat-file", "--filters"], &[at.as_os_str(), end.as_ref(), oid.as_ref()], None)
        } else {
            Some(vec![])
        };
        Ok((m.to_owned(), Rc::new(got.ok_or_else(failed)?)))
    };
    let disk = crate::fsio::digest(&bytes);
    let on_disk = meta.as_ref().map(|_| (mode_of.to_string(), Rc::new(bytes)));
    let sides = match mode {
        0 => [i.map(blob).transpose()?, on_disk],
        1 => match (h, i) {
            (Some(ha), Some(ib)) if ha.1 == ib.1 => {
                let (mode, bytes) = blob(ha)?;
                [Some((mode, Rc::clone(&bytes))), Some((ib.0.to_owned(), bytes))]
            }
            _ => [h.map(blob).transpose()?, i.map(blob).transpose()?],
        },
        _ => [h.map(blob).transpose()?, on_disk],
    };
    let key = (
        [head.as_bytes(), &tree, &index, &[u8::from(intent)]].join(&0),
        [&[u8::from(meta.is_some()), u8::from(exec)][..], &clean.unwrap_or_default()].concat(),
    );
    // with HEAD ≠ index, only the status of git decides index ≠ disk for two present files (Read class).
    // Status refreshes in memory only; a git diff would rewrite the index of a stat-dirty file under frn's reads.
    let probe = [
        "-c",
        "core.filemode=false",
        "-c",
        "core.safecrlf=false",
        "status",
        "--porcelain=v2",
        "-z",
        "--no-renames",
        "--untracked-files=no",
        "--",
    ];
    let differs = || match run(&probe, &[raw], None) {
        Ok(o) if o.stderr.split(|&b| b == b'\n').any(|l| l.starts_with(b"error:")) => Err(String::new()),
        // The worktree letter of the `1` record: a `# stash` header can come first (status.showStash).
        Ok(o) if o.status.success() => {
            Ok(crate::git::nul_fields(&o.stdout).any(|r| r.starts_with(b"1 ") && r.get(3).is_some_and(|&b| b != b'.')))
        }
        _ => Err(String::new()),
    };
    let mixed = match (h.map(|h| h.1) != i.map(|i| i.1), i.is_some(), meta.is_some()) {
        (true, true, true) if !text => differs().map_err(|_| "git cannot compare the index and the disk".into()),
        (staged, index, disk) => Ok(staged && index != disk),
    };
    Ok(Snap { key, sides, disk, unborn: head.is_empty(), mixed })
}

/// The Alt-D rows of `raw` in `mode`: a header row for a presence or mode change, then the hunks. A file with no
/// text diff (binary or past the caps) gets its note as a header row, so `S` and `U` take its file snapshot.
pub fn view(run: Run, top: &Path, raw: &OsStr, mode: u8, cancelled: &dyn Fn() -> bool) -> Option<Gut> {
    let (s, note) = match snap(run, top, raw, mode, true) {
        Ok(s) => (s, None),
        Err(note) => match snap(run, top, raw, mode, false) {
            Ok(s) => (s, Some(note)),
            Err(_) => return (!cancelled()).then_some(Gut::Note(note)),
        },
    };
    let [old, new] = &s.sides;
    let head = match (old.as_ref().map(|s| &s.0), new.as_ref().map(|s| &s.0)) {
        (None, Some(m)) => Some(format!("new file {m}")),
        (Some(m), None) => Some(format!("deleted file {m}")),
        (Some(a), Some(b)) if a != b => Some(format!("mode {a} → {b}")),
        _ => None,
    };
    let (a, b) = (old.as_ref().map_or(&[][..], |s| &s.1[..]), new.as_ref().map_or(&[][..], |s| &s.1[..]));
    let (mut rows, note) = match crate::diff::rows(a, b, cancelled) {
        Some(rows) => (rows, note),
        None => (Vec::new(), note.or_else(|| Some("no diff: a side is not text or passes the diff caps".into()))),
    };
    for header in note.into_iter().chain(head) {
        rows.insert(0, ('#', None, None, header));
    }
    (!cancelled()).then_some(Gut::Rows(rows, s.disk, s.key))
}

/// The stage write of `act` in the commit job, after commit preflight checks. `write` runs git in the Write class.
#[cfg(feature = "git-write")]
pub fn job(run: Run, write: Run<()>, top: &Path, act: Act) -> Result<String, String> {
    let (raw, key, hunk) = (act.0.as_os_str(), act.1, act.1.is_ascii_lowercase());
    let now = snap(run, top, raw, act.2, hunk)?;
    // `u` takes nothing from the disk, so a disk change does not stop it.
    if act.4.is_some_and(|s| s.0 != now.key.0 || key != 'u' && s.1 != now.key.1) {
        return Err("changed: diff refreshed".into());
    }
    if !hunk {
        if now.mixed? {
            return Err("use the hunks".into());
        }
        let args: &[&str] = match key {
            'S' => &["-c", "add.ignoreErrors=false", "add", "--"],
            _ if now.unborn => &["reset", "-q", "--"],
            _ => &["restore", "--staged", "--"],
        };
        return write(args, &[raw], None)
            .map(|_| if key == 'S' { "staged the file" } else { "unstaged the file" }.into());
    }
    let [Some(old), Some(new)] = &now.sides else { return Err("the file is new or gone: use S or U".into()) };
    let query = ["check-attr", "-z", "ident", "working-tree-encoding", "filter", "--"];
    let attrs = run(&query, &[raw], None)?;
    if !attrs.status.success() {
        return Err(crate::commit::why(&attrs));
    }
    let set = crate::commit::attributes_set(&attrs.stdout, &[raw], &query[2..5])?;
    if set || old.1.contains(&b'\r') || new.1.contains(&b'\r') {
        return Err("line endings convert here: stage the file".into());
    }
    let args = ["-c", "apply.ignoreWhitespace=no", "apply", "--cached", "--whitespace=nowarn", "--reverse"];
    let bytes = patch(raw.as_bytes(), &old.1, &new.1, act.3, key == 's').ok_or("changed: diff refreshed")?;
    let input = stdin_of(&bytes)?;
    drop(bytes);
    write(&args[..5 + usize::from(key == 'u')], &[], Some(input))?;
    Ok(if key == 's' { "staged the hunk" } else { "unstaged the hunk" }.into())
}

/// One unified patch of the 1-based hunk of `old` → `new`, with one record of context on each side where possible.
/// Both starts are the index offset: the old start for `s` (`at_old`), else the new start.
#[cfg(feature = "git-write")]
pub fn patch(raw: &[u8], old: &[u8], new: &[u8], hunk: usize, at_old: bool) -> Option<Vec<u8>> {
    let crate::diff::Changes { old: a, new: b, edits } = crate::diff::align(old, new, &|| false)?;
    let &(a0, a1, b0, b1) = edits.get(hunk.checked_sub(1)?)?;
    let (pre, post) = (usize::from(a0 > 0), usize::from(a1 < a.len()));
    let (oc, nc) = (a1 - a0 + pre + post, b1 - b0 + pre + post);
    let at = if at_old { a0 - pre + usize::from(oc > 0) } else { b0 - pre + usize::from(nc > 0) };
    let mut name = String::with_capacity(raw.len());
    for &c in raw {
        if matches!(c, b'"' | b'\\') {
            name.push('\\');
        }
        if (0x20..=0x7e).contains(&c) {
            name.push(char::from(c));
        } else {
            name.push('\\');
            for shift in [6, 3, 0] {
                name.push(char::from(b'0' + ((c >> shift) & 7)));
            }
        }
    }
    let mut p = format!(
        "diff --git \"a/{name}\" \"b/{name}\"\n--- \"a/{name}\"\n+++ \"b/{name}\"\n@@ -{at},{oc} +{at},{nc} @@\n"
    )
    .into_bytes();
    let mut emit = |sign: u8, slice: &[&str]| {
        for r in slice {
            p.push(sign);
            p.extend_from_slice(r.as_bytes());
            if !r.ends_with('\n') {
                p.extend(b"\n\\ No newline at end of file\n");
            }
        }
    };
    emit(b' ', &a[a0 - pre..a0]);
    emit(b'-', &a[a0..a1]);
    emit(b'+', &b[b0..b1]);
    emit(b' ', &a[a1..a1 + post]);
    Some(p)
}

/// Borrow the mode and object ID of the exact path in `ls-tree` or `ls-files --stage -v`.
/// An index entry is usable only at stage zero. Never pair fields from different records.
fn pick_record<'a>(out: &'a [u8], raw: &OsStr, index: bool) -> Result<Option<(&'a str, &'a str)>, &'static str> {
    const INVALID: &str = "git gave a file record that frn cannot read";
    if out.is_empty() {
        return Ok(None);
    }
    for record in crate::git::nul_fields(out.strip_suffix(b"\0").ok_or(INVALID)?) {
        let (meta, path) = record.split_at(record.iter().position(|&b| b == b'\t').ok_or(INVALID)?);
        if &path[1..] != raw.as_bytes() {
            continue;
        }
        let mut fields = std::str::from_utf8(meta).map_err(|_| INVALID)?.split(' ');
        let first = fields.next().ok_or(INVALID)?;
        let second = fields.next().ok_or(INVALID)?;
        let oid = fields.next().ok_or(INVALID)?;
        if index && fields.next() != Some("0") {
            return Err("frn does not stage a file with a conflict");
        }
        if first.is_empty() || second.is_empty() || oid.is_empty() || fields.next().is_some() {
            return Err(INVALID);
        }
        return Ok(Some((if index { second } else { first }, oid)));
    }
    Ok(None)
}

#[cfg(all(test, feature = "git-write"))]
mod tests {
    use super::*;

    #[test]
    fn malformed_three_field_index_record_does_not_panic_and_fails_closed() {
        let raw = OsStr::new("a.rs");
        let malformed = b"H 100644 deadbeef\ta.rs\0";
        assert!(pick_record(malformed, raw, true).is_err());
        assert!(pick_record(b"H 100644\ta.rs\0", raw, true).is_err());
        assert!(pick_record(b"H 100644 abcd 0\ta.rs", raw, true).is_err());
        assert!(pick_record(b"H 100644 abcd 1\ta.rs\0", raw, true).is_err());
        assert_eq!(pick_record(b"H 100644 abcd 0\ta.rs\0", raw, true), Ok(Some(("100644", "abcd"))));
        assert_eq!(pick_record(b"100755 blob abcd\ta.rs\0", raw, false), Ok(Some(("100755", "abcd"))));

        let ok_out =
            |stdout: Vec<u8>| Ok(Output { status: crate::spawn::ExitStatus::from_raw(0), stdout, stderr: Vec::new() });
        let run = |args: &[&str], _paths: &[&OsStr], _input: Option<File>| -> Result<Output, String> {
            match args.first().copied() {
                Some("rev-parse") => ok_out(Vec::new()),
                Some("ls-files") => ok_out(malformed.to_vec()),
                _ => ok_out(Vec::new()),
            }
        };
        let err = snap(&run, Path::new("/"), raw, 0, false).err().expect("malformed 3-field record must fail closed");
        assert_eq!(err, "frn does not stage a file with a conflict");
    }
}
