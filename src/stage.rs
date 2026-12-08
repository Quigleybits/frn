//! The Tab modes of Alt-D and the stage keys, on an exact snapshot of one path, with native git.

use crate::git::{Gut, stdin_of};
use crate::spawn::Output;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
use std::path::Path;
#[cfg(feature = "git-write")]
use std::path::PathBuf;

/// A git run: its arguments, paths and stdin, and its output (the Read class) or none (the Write class).
pub type Run<'a, T = Output> = &'a dyn Fn(&[&str], &[&OsStr], Option<File>) -> Result<T, String>;
/// The index part (HEAD, its entry, the index records, intent) and the disk part (presence, exec bit, clean OID).
pub type Key = (Vec<u8>, Vec<u8>);
/// A stage key (`s`, `u`, `S` or `U`) on a path from the top folder, in a mode, on a hunk (from 1) of the drawn key,
/// or with no key for Alt-S and Alt-U, which take a fresh snapshot.
#[cfg(feature = "git-write")]
pub type Act = (PathBuf, char, u8, usize, Option<Key>);
/// A side of the diff when present: its mode and its text.
type Side = Option<(String, Vec<u8>)>;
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
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (flags | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS;
    // SAFETY: `top` is a valid directory handle and `c` / `how` remain live for the syscall.
    let fd = unsafe { libc::syscall(libc::SYS_openat2, top.as_raw_fd(), c.as_ptr(), &how, size_of_val(&how)) };
    if fd >= 0 {
        // SAFETY: `openat2` returned a newly opened descriptor owned exclusively here.
        return Ok(Some(unsafe { File::from_raw_fd(fd as i32) }));
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::NotFound { Ok(None) } else { Err(err) }
}

/// The snapshot of `raw` in `mode` (0 index → disk, 1 HEAD → index, 2 HEAD → disk), with the side texts when `text`.
pub fn snap(run: Run, top: &Path, raw: &OsStr, mode: u8, text: bool) -> Result<Snap, String> {
    let failed = || "no diff: git failed or took over 10 seconds".to_string();
    let call = |a: &[&str], p: &[&OsStr], i| run(a, p, i).ok().filter(|o| o.status.success()).map(|o| o.stdout);
    let head = call(&["rev-parse", "--verify", "-q", "HEAD"], &[], None).unwrap_or_default();
    let (head, end) = (String::from_utf8_lossy(head.trim_ascii_end()).into_owned(), "--end-of-options");
    let rev = if head.is_empty() { vec![] } else { vec![end, head.as_str()] };
    let tree = if head.is_empty() {
        Some(vec![])
    } else {
        call(&["ls-tree", "-z", "--full-tree", end, head.as_str()], &[raw], None)
    };
    let index = call(&["ls-files", "--stage", "-v", "-z", "--"], &[raw], None).ok_or_else(failed)?;
    let tree = tree.ok_or_else(failed)?;
    let (h, i) = (pick_record(&tree, raw, 0), pick_record(&index, raw, 1));
    // Only a stage-0 record is staged content: a conflict or malformed index record has no view and no stage key.
    let stage = pick_record(&index, raw, 3);
    let stage_ok = match (&i, &stage) {
        (None, None) => true,
        (Some(_), Some((s, _))) => s == "0",
        _ => false,
    };
    stage_ok.then_some(()).ok_or("frn does not stage a file with a conflict")?;
    // Intent-to-add gives no exact record without a HEAD entry and `D` with one.
    let intent = match &i {
        Some(i) if EMPTY.contains(&&*i.1) => {
            let args = ["diff", "--cached", "--name-status", "-z", "--no-renames", "--ita-invisible-in-index"];
            let out = call(&[&args[..], &rev, &["--"]].concat(), &[raw], None).ok_or_else(failed)?;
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
        false => i.as_ref().map_or("100644", |i| &i.0),
    };
    let blob = |(m, oid): &(String, String)| -> Result<(String, Vec<u8>), String> {
        let got = if text {
            call(&["cat-file", "--filters"], &[at.as_os_str(), end.as_ref(), oid.as_ref()], None)
        } else {
            Some(vec![])
        };
        Ok((m.clone(), got.ok_or_else(failed)?))
    };
    let on_disk = meta.as_ref().map(|_| (mode_of.to_string(), bytes.clone()));
    let sides = match mode {
        0 => [i.as_ref().map(blob).transpose()?, on_disk],
        1 => match (h.as_ref(), i.as_ref()) {
            (Some(ha), Some(ib)) if ha.1 == ib.1 => {
                let b = blob(ha)?;
                [Some(b.clone()), Some((ib.0.clone(), b.1))]
            }
            _ => [h.as_ref().map(blob).transpose()?, i.as_ref().map(blob).transpose()?],
        },
        _ => [h.as_ref().map(blob).transpose()?, on_disk],
    };
    let key = (
        [head.as_bytes(), &tree, &index, &[u8::from(intent)]].join(&0),
        [&[u8::from(meta.is_some()), u8::from(exec)][..], &clean.unwrap_or_default()].concat(),
    );
    // with HEAD ≠ index, only the status of git decides index ≠ disk for two present files (Read class).
    // Status refreshes in memory only; a git diff would rewrite the index of a stat-dirty file under frn's reads.
    let probe = ["-c", "core.filemode=false", "-c", "core.safecrlf=false", "status", "--porcelain=v2", "-z"];
    let differs = || match run(&[&probe[..], &["--no-renames", "--untracked-files=no", "--"]].concat(), &[raw], None) {
        Ok(o) if o.stderr.split(|&b| b == b'\n').any(|l| l.starts_with(b"error:")) => Err(String::new()),
        // The worktree letter of the `1` record: a `# stash` header can come first (status.showStash).
        Ok(o) if o.status.success() => {
            Ok(o.stdout.split(|&b| b == 0).any(|r| r.starts_with(b"1 ") && r.get(3).is_some_and(|&b| b != b'.')))
        }
        _ => Err(String::new()),
    };
    let mixed = match (h.map(|h| h.1) != i.as_ref().map(|i| i.1.clone()), i.is_some(), meta.is_some()) {
        (true, true, true) if !text => differs().map_err(|_| "git cannot compare the index and the disk".into()),
        (staged, index, disk) => Ok(staged && index != disk),
    };
    Ok(Snap { key, sides, disk: crate::fsio::digest(&bytes[..]), unborn: head.is_empty(), mixed })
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
    let hunks = crate::diff::rows(a, b, cancelled);
    let note = note.or_else(|| hunks.is_none().then(|| "no diff: a side is not text or passes the diff caps".into()));
    let mut rows = Vec::new();
    for h in head.into_iter().chain(note) {
        rows.push(('#', None, None, h));
    }
    if let Some(hunks) = hunks {
        rows.extend(hunks);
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
    let attrs = run(&["check-attr", "-z", "ident", "working-tree-encoding", "filter", "--"], &[raw], None)?;
    let set = attrs.stdout.split(|&b| b == 0).skip(2).step_by(3).any(|v| v != b"unspecified" && v != b"unset");
    if set || !attrs.status.success() || old.1.contains(&b'\r') || new.1.contains(&b'\r') {
        return Err("line endings convert here: stage the file".into());
    }
    let edits = crate::diff::edits(&old.1, &new.1).unwrap_or_default();
    let edit = *edits.get(act.3.wrapping_sub(1)).ok_or("changed: diff refreshed")?;
    let args = ["-c", "apply.ignoreWhitespace=no", "apply", "--cached", "--whitespace=nowarn", "--reverse"];
    let input = stdin_of(&patch(raw.as_bytes(), &old.1, &new.1, edit, key == 's'))?;
    write(&args[..5 + usize::from(key == 'u')], &[], Some(input))?;
    Ok(if key == 's' { "staged the hunk" } else { "unstaged the hunk" }.into())
}

/// One unified patch of the hunk `edit` of `old` → `new` at `raw`, with a record of context on each side where
/// there is one. Both starts are the index offset: the old start for `s` (`at_old`), else the new start.
#[cfg(feature = "git-write")]
pub fn patch(raw: &[u8], old: &[u8], new: &[u8], (a0, a1, b0, b1): crate::diff::Edit, at_old: bool) -> Vec<u8> {
    let a: Vec<&[u8]> = old.split_inclusive(|&b| b == b'\n').collect();
    let b: Vec<&[u8]> = new.split_inclusive(|&b| b == b'\n').collect();
    let (pre, post) = (usize::from(a0 > 0), usize::from(a1 < a.len()));
    let (oc, nc) = (a1 - a0 + pre + post, b1 - b0 + pre + post);
    let at = if at_old { a0 - pre + usize::from(oc > 0) } else { b0 - pre + usize::from(nc > 0) };
    let quote = |&c: &u8| match c {
        b'"' | b'\\' => format!("\\{}", c as char),
        0x20..=0x7e => (c as char).to_string(),
        _ => format!("\\{c:03o}"),
    };
    let name: String = raw.iter().map(quote).collect();
    let mut p = format!("diff --git \"a/{name}\" \"b/{name}\"\n--- \"a/{name}\"\n+++ \"b/{name}\"\n").into_bytes();
    p.extend(format!("@@ -{at},{oc} +{at},{nc} @@\n").bytes());
    let mut emit = |sign: u8, slice: &[&[u8]]| {
        for r in slice {
            p.push(sign);
            p.extend_from_slice(r);
            if !r.ends_with(b"\n") {
                p.extend(b"\n\\ No newline at end of file\n");
            }
        }
    };
    emit(b' ', &a[a0 - pre..a0]);
    emit(b'-', &a[a0..a1]);
    emit(b'+', &b[b0..b1]);
    emit(b' ', &a[a1..a1 + post]);
    p
}

/// The field at `m` and the OID (field 2) of the NUL-terminated `ls-tree` or `ls-files --stage -v` record for `raw`.
/// Returns `None` without panicking if the record has fewer fields than needed.
fn pick_record(out: &[u8], raw: &OsStr, m: usize) -> Option<(String, String)> {
    out.split(|&b| b == 0).find_map(|r| {
        let (meta, path) = r.split_at(r.iter().position(|&b| b == b'\t')?);
        if path[1..] != *raw.as_bytes() {
            return None;
        }
        let lossy = String::from_utf8_lossy(meta);
        let f: Vec<&str> = lossy.split(' ').collect();
        f.get(m).zip(f.get(2)).map(|(&field, &oid)| (field.to_owned(), oid.to_owned()))
    })
}

#[cfg(all(test, feature = "git-write"))]
mod tests {
    use super::*;

    #[test]
    fn malformed_three_field_index_record_does_not_panic_and_fails_closed() {
        let raw = OsStr::new("a.rs");
        let malformed = b"H 100644 deadbeef\ta.rs\0";
        assert_eq!(pick_record(malformed, raw, 1), Some(("100644".into(), "deadbeef".into())));
        assert_eq!(pick_record(malformed, raw, 3), None);
        assert_eq!(pick_record(b"H 100644\ta.rs\0", raw, 1), None);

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
