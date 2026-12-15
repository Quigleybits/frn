//! Alt-C commits the disk version of one file or folder with one native `git commit --only`, or
//! the staged changes with a plain `git commit`.

use crate::git::{Deadline, OUTPUT_CAP, Source, command, finish_with, inside, monotonic, stdin_of, text};
use crate::spawn::{Output, Stdio};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

const EVENTS: [&str; 6] =
    ["pre-commit", "prepare-commit-msg", "commit-msg", "post-commit", "reference-transaction", "post-index-change"];
const UNREAD: &str = "git gave a status record that frn cannot read";
const FIXED: [&str; 8] =
    ["-c", "protocol.allow=never", "-c", "maintenance.auto=false", "-c", "gc.auto=0", "-c", "rerere.enabled=false"];

/// A checked scope: its `M`, `A`, `D` and `?` rows from the top folder, the branch (the note of a write), the HEAD oid
/// (None: unborn), the staged paths of the repo, and whether a path in the scope is staged and changed again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snap {
    pub rows: Vec<(char, PathBuf)>,
    pub branch: String,
    pub head: Option<String>,
    pub staged: Vec<PathBuf>,
    pub mixed: bool,
    pub inside: bool,
}

/// The write of a commit job: a commit with its message, the shown check and true for staged only, or a stage.
pub enum Write {
    Commit(String, Snap, bool),
    Stage(crate::stage::Act),
}

/// The commit bar of a scope (a folder when true). `step`: 0 asks a check, 1 checks, 2 is ready, 3 asks the write.
pub struct Commit {
    pub scope: (PathBuf, bool),
    pub token: u64,
    pub source: Source,
    pub snap: Snap,
    pub field: crate::pathbar::Bar,
    pub top: usize,
    pub step: u8,
    /// Some(true) commits the staged changes only, Some(false) as on disk, None when nothing is staged; and true once
    /// the staged paths showed.
    pub only: Option<bool>,
    pub seen: bool,
}

/// Checks `scope` in the bound repo `s` and gives its rows. With the message and the shown check it commits.
pub fn job(
    s: &Source,
    bind: &[OsString],
    scope: &(PathBuf, bool),
    write: Option<Write>,
    end: Deadline,
    stop: &AtomicBool,
) -> Result<Snap, String> {
    #[cfg(test)]
    let hook = std::cell::Cell::new(crate::git::HOOK.with(|h| h.take()));
    let ((top, git_dir, _), sandbox) = (&s.id, crate::sandbox::git().map_err(Option::unwrap_or_default)?);
    let rel = scope.0.strip_prefix(top).map_err(|_| "the scope is not in the repo")?.as_os_str().as_bytes();
    let below = |p: &[u8]| p.starts_with(rel) && p.get(rel.len()) == Some(&b'/');
    let within = |p: &[u8]| p == rel || scope.1 && (rel.is_empty() || below(p));
    let ok = |o: Output| if o.status.success() { Ok(o.stdout) } else { Err(why(&o)) };
    let git = |sandbox: &Arc<crate::sandbox::Sandbox>| {
        let mut git = command(sandbox, top, end);
        git.args(bind).args(FIXED).env("LC_ALL", "C").env("GIT_TERMINAL_PROMPT", "0").stderr(Stdio::piped());
        git.args(["--literal-pathspecs", "--no-replace-objects"]);
        git
    };
    let run = |args: &[&str], paths: &[&OsStr], input: Option<std::fs::File>| {
        let mut cmd = git(&sandbox);
        cmd.arg("--no-optional-locks").args(args).args(paths);
        _ = input.map(|input| cmd.stdin(input));
        finish_with(cmd, end, stop, Some(&AtomicBool::new(false)), OUTPUT_CAP, monotonic)?
            .ok_or_else(|| "git took over 10 seconds".to_string())
    };
    let read = |args: &[&str], paths: &[&OsStr]| run(args, paths, None).and_then(ok);
    // git commit --only refuses a merge and a cherry-pick itself; a staged-only commit checks them here.
    let (stage, only) = (matches!(write, Some(Write::Stage(_))), matches!(write, Some(Write::Commit(_, _, true))));
    let ops = [
        "commondir",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
        "MERGE_AUTOSTASH",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
    ];
    let ops = if only { &ops[..] } else { &ops[..6] };
    if let Some(op) = ops.iter().find(|op| git_dir.join(op).symlink_metadata().is_ok()) {
        return Err(format!("frn does not commit while .git/{op} is there"));
    }
    let real = std::fs::symlink_metadata(git_dir).is_ok_and(|m| m.is_dir()) && *git_dir == top.join(".git");
    // an index that is split already, also with core.splitIndex false.
    if !read(&["rev-parse", "--shared-index-path"], &[])?.is_empty() {
        return Err("frn does not commit while the index is split".into());
    }
    let info = read(&["rev-parse", "--show-ref-format", "--git-path", "hooks"], &[])?;
    let hooks = info.strip_prefix(b"files\n").and_then(|h| h.strip_suffix(b"\n"));
    let Some(hooks) = hooks.filter(|h| real && !h.contains(&b'\n')) else {
        return Err("frn commits only in a repo with its own .git folder and the files backend".into());
    };
    // A stage writes no commit, so it does not sign.
    let keys = ["core.ignoreCase", "core.splitIndex", "core.sparseCheckout", "index.sparse", "commit.gpgSign"];
    for key in &keys[..5 - usize::from(stage)] {
        if read(&["config", "--get", "--type=bool", "--default=false", key], &[])? != b"false\n" {
            return Err(format!("frn does not commit while {key} is true"));
        }
    }
    // Staging runs only the post-index-change hook.
    let hooks = top.join(OsStr::from_bytes(hooks));
    for event in &EVENTS[if stage { 5 } else { 0 }..] {
        if let Some(name) = self::hook(&|a| run(a, &[], None), &hooks.join(event), event)? {
            return Err(format!("frn does not commit with the {event} hook {name}"));
        }
    }
    let scan = || -> Result<Snap, String> {
        let args = ["status", "--porcelain=v2", "--branch", "-z", "--no-renames", "-uall", "--ignore-submodules=none"];
        let mut snap = status(&read(&args, &[])?, &within)?;
        let path = |p: &[u8]| PathBuf::from(OsStr::from_bytes(p));
        let flags = [
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-relative",
            "--ignore-submodules=none",
            "--ita-invisible-in-index",
        ];
        let staged = read(&crate::stage::diff_args(&flags, snap.head.as_deref()), &[])?;
        for p in crate::git::nul_fields(&staged) {
            if !p.is_empty() {
                snap.staged.push(path(p));
            }
        }
        snap.inside = snap.staged.iter().any(|p| within(p.as_os_str().as_bytes()));
        Ok(snap)
    };
    let snap = scan()?;
    // Each admin file that git writes in place is a regular file with one link in the pinned folder.
    let log = format!("logs/refs/heads/{}", snap.branch);
    for p in ["index", "COMMIT_EDITMSG", "HEAD", "logs/HEAD", log.as_str()] {
        for a in Path::new(p).ancestors() {
            let at = git_dir.join(a);
            if !plain(&at) {
                return Err(format!("frn does not commit with {} as it is", at.display()));
            }
        }
    }
    match snap.rows.iter().find(|r| inside(top, &top.join(&r.1)).is_none()) {
        Some((_, p)) => return Err(format!("frn does not commit {}: a link, a folder or a nested repo", p.display())),
        None if snap.rows.is_empty() => return Err(format!("{} has no changes to commit", scope.0.display())),
        None => {}
    }
    // no hidden index flag in the scope, and no name that is a file and a folder across its edge.
    let tree = match &snap.head {
        Some(oid) => read(&["ls-tree", "-r", "-z", "--full-tree", "--name-only", "--end-of-options", oid], &[])?,
        None => Vec::new(),
    };
    let index = read(&["ls-files", "--stage", "-v", "-z"], &[])?;
    let mut all: HashMap<&[u8], u32> = crate::new_map();
    for p in crate::git::nul_fields(&tree) {
        if !p.is_empty() {
            all.insert(p, 0);
        }
    }
    for e in crate::git::nul_fields(&index) {
        if e.is_empty() {
            continue;
        }
        let p = &e[e.iter().position(|&b| b == b'\t').ok_or("git gave an index entry that frn cannot read")? + 1..];
        if e[0] != b'H' && within(p) {
            return Err(format!("{} has a hidden index flag", text(p)));
        }
        all.insert(p, 0);
    }
    // Untracked paths too: git add of d/x drops a tracked file d from the index.
    for r in &snap.rows {
        all.insert(r.1.as_os_str().as_bytes(), 0);
    }
    for &p in all.keys() {
        let mut conflict = !scope.1 && below(p);
        if !conflict {
            for (i, &b) in p.iter().enumerate() {
                if b == b'/' {
                    let a = crate::text::slice_to(p, i);
                    if all.contains_key(a) && within(a) != within(p) {
                        conflict = true;
                        break;
                    }
                }
            }
        }
        if conflict {
            return Err(format!("{} is a file and a folder across the scope", text(p)));
        }
    }
    let mut paths = Vec::with_capacity(snap.rows.len());
    let mut attr_len = 0usize;
    for r in &snap.rows {
        let p = r.1.as_os_str();
        attr_len += p.len() + 1;
        paths.push(p);
    }
    let mut attr_in = Vec::with_capacity(attr_len);
    for p in &paths {
        attr_in.extend_from_slice(p.as_bytes());
        attr_in.push(0);
    }
    let attrs = ok(run(&["check-attr", "-z", "--stdin", "filter", "--"], &[], Some(stdin_of(&attr_in)?))?)?;
    if filtered(&attrs, &paths)? {
        return Err("frn does not commit a file with a filter attribute".into());
    }
    let write_in = |args: &[&str], paths: &[&OsStr], input: Option<std::fs::File>| {
        let writer =
            crate::sandbox::Sandbox::writer(git_dir).map_err(|e| format!("frn cannot make its sandbox: {e}"))?;
        let mut cmd = git(&Arc::new(writer));
        _ = input.map(|input| cmd.stdin(input));
        cmd.args(["-c", "core.hooksPath=/dev/null"]);
        for e in EVENTS {
            cmd.args(["-c", &format!("hook.{e}.enabled=false")]);
        }
        cmd.args(args).args(paths);
        #[cfg(test)]
        let (gate, input) = hook.take();
        #[cfg(test)]
        let _ = (input.map(|i| cmd.stdin(i)), crate::git::HOOK.with(|h| h.replace((gate, None))));
        let out = finish_with(cmd, end, stop, None, OUTPUT_CAP, monotonic)?;
        ok(out.ok_or("git took over 10 seconds, so its outcome is uncertain")?).map(|_| ())
    };
    let (msg, seen, only) = match write {
        None => return Ok(snap),
        Some(Write::Stage(act)) => {
            let note = crate::stage::job(&run, &write_in, top, act)?;
            return Ok(Snap { branch: note, ..Snap::default() });
        }
        Some(Write::Commit(msg, seen, only)) => (msg, seen, only),
    };
    #[cfg(test)]
    crate::tests::wait_if_held(&git_dir.join(".frn-commit"));
    // The last scan must show the same rows too, so a path staged between the scans is not committed unseen.
    let last = (snap.rows == seen.rows).then(scan).transpose()?.filter(|last| last.rows == seen.rows);
    let last = last.ok_or("the scope changed: Alt-C checks it again")?;
    if (&last.branch, &last.head) != (&seen.branch, &seen.head) {
        return Err("HEAD moved after the bar opened".into());
    }
    // the staged paths are the shown ones, and all in the scope.
    if only && (last.staged != seen.staged || last.staged.iter().any(|p| !within(p.as_os_str().as_bytes()))) {
        return Err("staged changes outside the scope".into());
    }
    let msg = stdin_of(format!("{msg}\n").as_bytes())?;
    let args = ["commit", "--quiet", "--cleanup=verbatim", "--no-gpg-sign", "-F", "-", "--only", "--"];
    let scope = OsStr::from_bytes(if rel.is_empty() { b"." } else { rel });
    let (args, paths) = if only { (&args[..6], &[][..]) } else { (&args[..], &[scope][..]) };
    write_in(args, paths, Some(msg)).map(|_| Snap { branch: "committed".into(), ..Snap::default() })
}

/// Why git refused: the first line of stderr, else the last line of stdout (where git ends its status with "nothing to
/// commit"), else the exit status.
pub fn why(o: &Output) -> String {
    let some = |l: &&str| !l.trim().is_empty();
    let (err, out) = (String::from_utf8_lossy(&o.stderr), String::from_utf8_lossy(&o.stdout));
    let line = err.lines().find(some).or_else(|| out.lines().rev().find(some)).map(|l| l.chars().take(200).collect());
    format!("git: {}", line.unwrap_or_else(|| o.status.to_string()))
}

/// The rows, branch, HEAD and `mixed` of `git status --porcelain=v2 --branch -z` for the paths `within` the scope.
/// every record ends with NUL, both branch headers are there, and no path is empty.
#[inline(never)]
pub fn status(out: &[u8], within: &dyn Fn(&[u8]) -> bool) -> Result<Snap, String> {
    let path = |p: &[u8]| PathBuf::from(OsStr::from_bytes(p));
    let (mut snap, mut oid) = (Snap::default(), false);
    for item in crate::git::nul_fields(out.strip_suffix(b"\0").ok_or(UNREAD)?) {
        // At most nine fields, with the entire path in the last one (including spaces).
        let mut fields = [&[][..]; 9];
        let mut count = 0;
        for field in crate::git::status_fields(item, if item.starts_with(b"?") { 2 } else { fields.len() }) {
            fields[count] = field;
            count += 1;
        }
        match fields[..count] {
            [b"#", b"branch.oid", o] if !o.is_empty() => {
                (snap.head, oid) = (Some(text(o)).filter(|o| o != "(initial)"), true)
            }
            [b"#", b"branch.head", name] if name != b"(detached)" => snap.branch = text(name),
            [b"#", b"branch.head", _] => return Err("frn commits only on a branch".into()),
            [b"#", b"branch.oid" | b"branch.head", ..] => return Err(UNREAD.into()),
            [b"#", ..] => {}
            [b"?" | b"1", .., b""] => return Err(UNREAD.into()),
            [b"?", p] if within(p) => snap.rows.push(('?', path(p))),
            [b"1", xy, _, mh, mi, mw, _, _, p] if within(p) => {
                if [mh, mi, mw].iter().any(|m| m.starts_with(b"12") || m.starts_with(b"16")) {
                    return Err(format!("frn does not commit {}: a link or a nested repo", text(p)));
                }
                snap.mixed |= !xy.contains(&b'.');
                let change = if mh == b"000000" {
                    'A'
                } else if mw == b"000000" {
                    'D'
                } else {
                    'M'
                };
                snap.rows.push((change, path(p)));
            }
            [b"?", _] | [b"1", _, _, _, _, _, _, _, _] => {}
            [b"u", ..] => return Err("frn does not commit while the repo has a conflict".into()),
            _ => return Err(UNREAD.into()),
        }
    }
    if snap.branch.is_empty() || !oid {
        return Err(UNREAD.into());
    }
    Ok(snap)
}

/// True when one of the paths has a filter attribute.
pub fn filtered(attrs: &[u8], paths: &[&OsStr]) -> Result<bool, String> {
    attributes_set(attrs, paths, &["filter"])
}

/// Validate every NUL-terminated (path, name, value) in the order requested, even after a match.
pub fn attributes_set(attrs: &[u8], paths: &[&OsStr], names: &[&str]) -> Result<bool, String> {
    const INVALID: &str = "git gave an attribute record that frn cannot read";
    let mut fields = crate::git::nul_fields(attrs);
    let mut set = false;
    for path in paths {
        for name in names {
            if fields.next() != Some(path.as_bytes()) || fields.next() != Some(name.as_bytes()) {
                return Err(INVALID.into());
            }
            let value = fields.next().filter(|v| !v.is_empty()).ok_or(INVALID)?;
            set |= !matches!(value, b"unspecified" | b"unset");
        }
    }
    if fields.next() != Some(&[][..]) || fields.next().is_some() {
        return Err(INVALID.into());
    }
    Ok(set)
}

/// Git lists the configured hooks for `event`. Check the hook file at `at` separately for noexec mounts.
pub fn hook(run: &dyn Fn(&[&str]) -> Result<Output, String>, at: &Path, event: &str) -> Result<Option<String>, String> {
    let out = run(&["-c", "core.hooksPath=/dev/null", "hook", "list", "-z", event])?;
    let none = format!("warning: no hooks found for event '{event}'\n");
    let names = match (out.status.code(), out.stdout.strip_suffix(b"\0")) {
        (Some(1), None) if out.stdout.is_empty() && out.stderr == none.as_bytes() => None,
        (Some(0), Some(names)) => Some(names),
        _ => return Err(format!("frn cannot read the {event} hooks")),
    };
    let on = names.and_then(|n| {
        crate::git::nul_fields(n).find(|n| !n.starts_with(b"disabled\t") && !n.starts_with(b"event-disabled\t"))
    });
    let name = on.map_or_else(|| at.display().to_string(), text);
    Ok((on.is_some() || runs(at)).then_some(name))
}

/// True when the admin path `at` is missing, a folder, or a regular file with one link.
pub fn plain(at: &Path) -> bool {
    at.symlink_metadata()
        .map_or_else(|e| e.kind() == std::io::ErrorKind::NotFound, |m| m.is_dir() || m.is_file() && m.nlink() == 1)
}

/// True when the host lets frn run `p` (X_OK).
pub fn runs(p: &Path) -> bool {
    let path = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap_or_default();
    // SAFETY: access only reads the C string.
    unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
}
