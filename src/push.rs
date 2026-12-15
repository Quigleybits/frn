//! Alt-P pushes HEAD to its remote branch through a private transfer repo.

use crate::commit::{hook, runs};
use crate::git::{Deadline, OUTPUT_CAP, Source, command, finish_with, kept, monotonic, text};
use crate::sandbox::Sandbox;
use crate::spawn::{Output, Stdio};
use std::ffi::{OsStr, OsString};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// A step of a push run: the rows of the bar (one row replaces the first) and its `Bar::step`, or the end.
pub enum Step {
    Show(Vec<String>, u8),
    Done(Got),
}
pub type Got = Result<String, String>;

/// The push bar: rows, scroll, step (0 waits for the slot, 1 works, 2 asks Connect, 3 asks the push, 4 pushes), true
/// once the step is on the terminal, and the last Enter.
#[derive(Default)]
pub struct Bar {
    pub lines: Vec<String>,
    pub top: usize,
    pub step: u8,
    pub seen: bool,
    pub enter: Option<Instant>,
}

/// A held key repeats faster than this, so only a press this long after the last one is a fresh press.
pub const FRESH: Duration = Duration::from_secs(1);

/// What the bar and its run share: the newest step to show, the approved step and the stop.
#[derive(Default)]
pub struct Link {
    step: Mutex<Option<Step>>,
    pub go: AtomicU8,
    pub stop: AtomicBool,
}

impl Link {
    /// Puts up `step` for the main loop and wakes it.
    #[inline(never)]
    pub fn show(&self, step: Step) {
        *self.step.lock().unwrap_or_else(PoisonError::into_inner) = Some(step);
        crate::slow::wake();
    }

    pub fn take(&self) -> Option<Step> {
        self.step.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Waits for the approval of step `n`. A stop cancels, also one that came after the approval.
    #[inline(never)]
    fn wait(&self, n: u8) -> Result<(), String> {
        while self.go.load(Relaxed) < n && !self.stop.load(Relaxed) {
            std::thread::park();
        }
        need(!self.stop.load(Relaxed), "push cancelled")
    }
}

/// The launcher variables that a transfer git keeps, its fixed variables, its frozen config and its open protocols.
const VARS: [&str; 4] = ["HOME", "XDG_CONFIG_HOME", "XDG_RUNTIME_DIR", "SSH_AUTH_SOCK"];
const ENV: &str = "PATH=/usr/bin GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_NO_LAZY_FETCH=1 LC_ALL=C \
    GIT_TERMINAL_PROMPT=0 GIT_ASKPASS=/usr/bin/false SSH_ASKPASS_REQUIRE=never GCM_INTERACTIVE=never";
const FROZEN: &str = "protocol.allow=never core.hooksPath=/dev/null credential.interactive=false http.sslVerify=true \
    http.followRedirects=false protocol.version=2 maintenance.auto=false gc.auto=0";
const OPEN: &str = "[protocol \"https\"]\n\tallow = always\n[protocol \"ssh\"]\n\tallow = always\n";
const PUSH: &str = "push --porcelain --no-verify --no-signed --no-follow-tags --no-recurse-submodules";
const SSH: &str = "-F /dev/null -o BatchMode=yes -o StrictHostKeyChecking=yes -o ControlMaster=no \
    -o ControlPath=none -o IdentityFile=none";
const AUTH: &str = "Authentication unavailable. Configure unattended credentials in the shell";
const REFUSED: [&str; 3] = ["Authentication failed", "could not read Username", "Permission denied"];
#[cfg(test)]
type Vars = Vec<(&'static str, OsString)>;

#[cfg(test)]
thread_local! {
    /// For the tests: the variables and the SSH program of the next run on this thread.
    pub static TEST: std::cell::Cell<Option<(Vars, PathBuf)>> = const { std::cell::Cell::new(None) };
}

/// The transfer folder, removed when the run ends, after the reap of its last git. Its gits write no file in it.
struct Gone(PathBuf);

/// The parts of a transfer folder, the last one first.
const PARTS: [&str; 7] = ["objects/info/alternates", "objects/info", "objects", "refs", "HEAD", "config", ""];

impl Drop for Gone {
    fn drop(&mut self) {
        for p in PARTS {
            let p = self.0.join(p);
            let remove = |flags| crate::fsio::unlink_at(libc::AT_FDCWD, &p, flags);
            let _ = remove(0).or_else(|_| remove(libc::AT_REMOVEDIR));
        }
    }
}

/// What each git of a run needs: the checkout and its binding, the launcher variables, the stop and the read sandbox.
struct Run<'a> {
    top: &'a Path,
    bind: &'a [OsString],
    vars: Vec<(&'static str, OsString)>,
    stop: &'a AtomicBool,
    reader: Arc<Sandbox>,
}

impl Run<'_> {
    /// One git in `b`: `fixed` and `args` in `at`, the checkout with its binding, or elsewhere with the frozen config
    /// and variables. None after `secs` or a stop; the tracking write in the checkout runs to its end.
    #[inline(never)]
    fn git(&self, b: &Arc<Sandbox>, at: &Path, fixed: &str, args: &[&str], secs: u64, write: bool) -> Ran {
        let (end, alone) =
            (Deadline::after(Duration::from_secs(secs)).map_err(|e| e.to_string())?, AtomicBool::new(false));
        let mut cmd = command(b, at, end);
        if at == self.top {
            cmd.args(self.bind).args(["-c", "protocol.allow=never", "--no-replace-objects"]).env("LC_ALL", "C");
            #[cfg(test)]
            let _ = cmd.envs(self.vars.iter().filter(|v| v.0.ends_with("HOME")).map(|v| (v.0, &v.1)));
        } else {
            cmd.env_clear();
            for e in ENV.split(' ') {
                if let Some((k, v)) = e.split_once('=') {
                    cmd.env(k, v);
                }
            }
            for (k, v) in &self.vars {
                cmd.env(k, v);
            }
            for c in FROZEN.split(' ') {
                cmd.args(["-c", c]);
            }
            cmd.arg("--no-replace-objects");
        }
        cmd.args(fixed.split_whitespace()).args(args).stderr(Stdio::piped());
        let stop = if write && at == self.top { &alone } else { self.stop };
        finish_with(cmd, end, stop, (!write).then_some(&alone), OUTPUT_CAP, monotonic)
    }

    /// A git in the read sandbox that ends within 10 seconds.
    #[inline(never)]
    fn run(&self, at: &Path, fixed: &str, args: &[&str]) -> Result<Output, String> {
        self.git(&self.reader, at, fixed, args, 10, false)?.ok_or_else(|| "git took over 10 seconds".into())
    }

    #[inline(never)]
    fn read(&self, at: &Path, fixed: &str, args: &[&str]) -> Result<Vec<u8>, String> {
        self.run(at, fixed, args).and_then(ok)
    }
}
type Ran = Result<Option<Output>, String>;

/// The push run of the bound repo `s`. It shows each step on `link` and waits there for each approval.
pub fn job(s: &Source, bind: &[OsString], link: &Link) -> Got {
    let ((top, git_dir, _), reader) = (&s.id, crate::sandbox::git().map_err(Option::unwrap_or_default)?);
    let mut vars = Vec::new();
    for n in VARS {
        if let Some(v) = kept(std::env::var_os(n)) {
            vars.push((n, v));
        }
    }
    let ssh = PathBuf::from("/usr/bin/ssh");
    #[cfg(test)]
    let (vars, ssh) = TEST.take().unwrap_or((vars, ssh));
    let g = Run { top, bind, vars, stop: &link.stop, reader };
    let var = |n: &str| g.vars.iter().find(|v| v.0 == n).map(|v| PathBuf::from(&v.1));
    let only = |s: &[u8], x: &[u8]| !s.is_empty() && s.iter().all(|&c| c.is_ascii_alphanumeric() || x.contains(&c));
    let rp = "rev-parse --show-object-format --show-ref-format --is-shallow-repository --git-path hooks HEAD^{commit}";
    let info = g.read(top, rp, &["--symbolic-full-name", "HEAD"])?;
    let (list, objects) = (g.read(top, "config --list -z", &[])?, git_dir.join("objects"));
    let cfg = pairs(&list);
    let setting = |k: &[&[u8]]| value(&cfg, &k.concat());
    let id = |p: &Path| p.symlink_metadata().ok().filter(|m| m.is_dir()).map(|m| (m.dev(), m.ino()));
    let (ids, path) = (|| [id(git_dir), id(&objects)], objects.as_os_str().as_bytes());
    let lines: Vec<&[u8]> = info.split(|&c| c == b'\n').collect();
    let [fmt @ (b"sha1" | b"sha256"), b"files", b"false", hooks, a, head, b""] = lines[..] else {
        return Err("frn pushes only a branch with a commit, from a full clone with the files backend".into());
    };
    let mut promisor = cfg.iter().any(|e| e.0 == b"extensions.partialclone" || e.0.ends_with(b".promisor"));
    if !promisor && let Ok(rd) = std::fs::read_dir(objects.join("pack")) {
        for entry in rd {
            if let Ok(p) = entry
                && p.path().extension() == Some(OsStr::new("promisor"))
            {
                promisor = true;
                break;
            }
        }
    }
    let lone = own_objects(git_dir, &objects) && !path.iter().any(|c| b"\r\n".contains(c));
    let ids0 = ids();
    let full = *git_dir == top.join(".git") && !ids0.contains(&None) && !promisor && lone;
    need(full, "frn pushes only from a full clone with its own .git and object folders")?;
    let Some(b) = head.strip_prefix(b"refs/heads/") else { return Err("frn pushes only a branch".into()) };
    let (fmt, a, hooks) = (text(fmt), text(a), top.join(OsStr::from_bytes(hooks)));
    let (merge, multiple) = setting(&[b"branch.", b, b".merge"]);
    let up = setting(&[b"branch.", b, b".remote"]).0;
    let mut sole: Option<&[u8]> = None;
    let mut multi = false;
    for e in &cfg {
        if let Some(n) = e.0.strip_prefix(b"remote.").and_then(|k| k.strip_suffix(b".url")) {
            match sole {
                None => sole = Some(n),
                Some(first) if first != n => multi = true,
                _ => {}
            }
        }
    }
    let sole = sole.filter(|_| !multi);
    let r =
        setting(&[b"branch.", b, b".pushremote"]).0.or_else(|| value(&cfg, b"remote.pushdefault").0).or(up).or(sole);
    let r = r.filter(|r| !r.starts_with(b"-") && only(r, b"._-")).map(text).ok_or("frn finds no plain remote name")?;
    need(!multiple, "the branch has more than one merge ref")?;
    let d = merge.filter(|_| up == Some(r.as_bytes())).unwrap_or(head);
    let d = std::str::from_utf8(d).ok().filter(|d| d.starts_with("refs/heads/"));
    let d = d.filter(|d| g.run(top, "check-ref-format", &[d]).is_ok_and(|o| o.status.success()));
    let d = d.ok_or("frn pushes only to a branch with a valid name")?;
    let d2 = || -> Result<(), String> {
        need(ids() == ids0, "the repo changed after the preview: Alt-P again")?;
        need(own_objects(git_dir, &objects), "frn pushes only from a full clone with its own .git and object folders")?;
        let pre = hook(&|a| g.run(top, "", a), &hooks.join("pre-push"), "pre-push")?;
        if let Some(name) = pre {
            return Err(format!("frn does not push with the pre-push hook {name}"));
        }
        let sign = g.read(top, "config --get --type=bool --default=false push.gpgSign", &[]);
        need(sign.as_deref() == Ok(b"false\n"), "frn does not push with push.gpgSign set")
    };
    d2()?;
    let (get, put) = ("remote get-url --all", "remote get-url --all --push");
    let urls = |at: &Path, r: &str, how: &str| g.read(at, how, &[r]);
    let shown = urls(top, &r, put)?;
    let valid_url = |s: &&str| {
        let on = s.strip_prefix("https://").is_some_and(|h| !h.as_bytes().contains(&b'@')) || s.starts_with("ssh://");
        (on || cfg!(test) && s.starts_with("file://")) && !crate::text::has(s, "::") && only(s.as_bytes(), b"._~/:@%+-")
    };
    let s =
        std::str::from_utf8(&shown).ok().and_then(|s| s.strip_suffix('\n')).filter(valid_url).ok_or_else(|| {
            format!("frn pushes only to one https:// URL with no user name, or one ssh:// URL, for {r}")
        })?;
    let file = var("XDG_CONFIG_HOME").or_else(|| Some(var("HOME")?.join(".config"))).unwrap_or_default();
    let file = file.join("frn/push.gitconfig");
    let f = file.to_str().filter(|_| owned(&file) && file.is_file() && !file.starts_with(top));
    let trusted = g.read(Path::new("/"), "config --no-includes -z -l --file", &[f.unwrap_or("/dev/null")])?;
    let conf = pairs(&trusted);
    let (helper, multiple) = value(&conf, b"credential.helper");
    let usable = |p: &Path| owned(p) && p.is_file() && runs(p);
    let valid = helper.is_none_or(|h| only(h, b"._/+-") && usable(Path::new(OsStr::from_bytes(h))));
    let direct = conf.iter().any(|e| e.0 == b"frn.directpushurl" && e.1 == s.as_bytes());
    let trust = direct && !multiple && valid && (!s.starts_with("ssh://") || usable(&ssh));
    let file = file.display();
    need_s(trust, || format!("frn pushes to {s} only with frn.directPushUrl, a trusted helper and SSH, in {file}"))?;
    let (t, spec) = (format!("refs/remotes/{r}/{}", crate::text::str_from(d, 11)), format!("remote.{r}.fetch"));
    let fetch = || g.read(top, "config --get-all", &[&spec]);
    let tracked = || g.read(top, "for-each-ref --format=%(objectname)%20%(symref)", &[&t]);
    let snap = || (ids(), urls(top, &r, get), urls(top, &r, put), fetch(), tracked());
    let was = snap();
    let private = |p: &PathBuf| owned(p) && p.metadata().is_ok_and(|m| m.mode() & 0o077 == 0);
    let base = var("XDG_RUNTIME_DIR").filter(private).ok_or("frn needs a private XDG_RUNTIME_DIR to push")?;
    let dir = base.join(format!("frn-push-{}-{}", crate::fsio::pid(), crate::buffer::fresh_id()));
    let make = |p: &str| crate::fsio::mkdir_700(&dir.join(p));
    make("").map_err(|e| e.to_string())?;
    let _gone = Gone(dir.clone());
    let helper = helper.map_or(String::new(), |h| format!("[credential]\n\thelper = {}\n", text(h)));
    let extra = if cfg!(test) { "[protocol \"file\"]\n\tallow = always\n" } else { "" };
    let config = format!(
        "[core]\n\trepositoryformatversion = 1\n\tbare = true\n\tsshCommand = {} {SSH}\n\
         [extensions]\n\tobjectformat = {fmt}\n[remote \"frn\"]\n\turl = {s}\n\tpushurl = {s}\n\
         {OPEN}{extra}{helper}",
        ssh.display()
    );
    let prepare = || -> std::io::Result<()> {
        make(PARTS[2])?;
        make(PARTS[1])?;
        make(PARTS[3])?;
        std::fs::write(dir.join(PARTS[4]), b"ref: refs/heads/unborn\n")?;
        std::fs::write(dir.join(PARTS[5]), config.as_bytes())?;
        std::fs::write(dir.join(PARTS[0]), [path, b"\n"].concat())
    };
    prepare().map_err(|e| e.to_string())?;
    let frozen = urls(&dir, "frn", get)? == shown && urls(&dir, "frn", put)? == shown;
    need(frozen, "the transfer repo has other URLs than the shown one")?;
    let net = Arc::new(Sandbox::net().map_err(|e| e.to_string())?);
    let auth = |o: &Output| {
        let err = String::from_utf8_lossy(&o.stderr);
        REFUSED.iter().any(|p| crate::text::has(&err, p))
    };
    link.show(Step::Show(vec![format!("Connect to {r}? Enter / Esc"), s.to_owned(), d.to_owned()], 2));
    link.wait(2)?;
    link.show(Step::Show(vec![format!("Checking {r}")], 1));
    let ls = match g.git(&net, &dir, "ls-remote --symref --branches frn", &[d], 30, false)? {
        Some(o) if !o.status.success() && auth(&o) => return Err(AUTH.into()),
        Some(o) => text(&ok(o)?),
        None => return Err("Timed out. Check unattended credentials in the shell".into()),
    };
    let mut first = None;
    let mut multiple = false;
    for l in ls.split_terminator('\n') {
        let Some((id, rname)) = l.split_once('\t') else {
            return Err(format!("{r} sent a malformed row"));
        };
        if rname == d {
            multiple |= first.is_some();
            first.get_or_insert(id);
        }
    }
    let zero = "0".repeat(a.len());
    let id = first.ok_or_else(|| format!("{r} has no branch {d}"))?;
    if !multiple && id == a {
        return Ok(format!("Nothing to push: {r} {d} is at {a}"));
    }
    if let Some(alias) = id.strip_prefix("ref: ") {
        return Err(format!("{d} on {r} is an alias of {alias}"));
    }
    if multiple || id.len() != a.len() || id == zero || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("{r} gave {d} more than once or with no full ID"));
    }
    let e = id.to_ascii_lowercase();
    let local = g.read(&dir, "cat-file -t", &[&e]).as_deref() == Ok(b"commit\n");
    need_s(local, || format!("{r} {d} is at {e}, which is not in this repo. Fetch in the shell first"))?;
    let code = g.run(&dir, "merge-base --is-ancestor", &[&e, &a])?.status.code();
    need_s(code != Some(1), || format!("{r} {d} has commits that HEAD does not have: frn pushes only a fast-forward"))?;
    need(code == Some(0), "frn cannot check the history: git merge-base failed")?;
    let log = g.read(&dir, "log -z --format=%H%x00%s -n 1001", &[&a, &format!("^{e}"), "--"])?;
    const LIMIT: &str = "frn shows at most 1,000 commits and 256 KiB of history: push in the shell";
    let log = log.strip_suffix(b"\0").filter(|l| l.len() < 256 << 10).ok_or(LIMIT)?;
    let mut fields = crate::git::nul_fields(log);
    let mut lines = vec![String::new(), s.to_owned(), format!("{d}: {e} → {a}")];
    let mut n = 0;
    while let Some(hash) = fields.next() {
        let subject = fields.next().ok_or(LIMIT)?;
        n += 1;
        if n > 1000 {
            return Err(LIMIT.into());
        }
        lines.push(format!("{} {}", String::from_utf8_lossy(hash), String::from_utf8_lossy(subject)));
    }
    lines[0] = format!("Push {n} commits? Enter / Esc");
    link.show(Step::Show(lines, 3));
    link.wait(3)?;
    link.show(Step::Show(vec![format!("Pushing {n} commits to {r}")], 4));
    d2()?;
    let (lease, spec) = (format!("--force-with-lease={d}:{e}"), format!("{a}^{{commit}}:{d}"));
    let unsure = format!("{r} may or may not have the commits. Alt-P to check");
    let o = match g.git(&net, &dir, PUSH, &[&lease, "frn", &spec], 120, true) {
        Ok(Some(o)) => o,
        Ok(None) => return Err(format!("{unsure} (stopped, or over 120 seconds)")),
        Err(e) => return Err(format!("{unsure} ({e})")),
    };
    let (tab, out) = (format!("\t{spec}\t"), text(&o.stdout));
    let mut rows = out.lines().filter(|l| l.get(1..).is_some_and(|l| l.starts_with(&tab)));
    let row = rows.next().filter(|_| rows.next().is_none());
    let mut note = match (o.status.code(), row) {
        (Some(0), Some(row)) if row.starts_with(' ') => format!("Pushed {a}"),
        (Some(0), Some(row)) if row.starts_with('=') => format!("{r} {d} is already at {a}"),
        (_, Some(row)) if row.ends_with("\t[rejected] (stale info)") => return Err(format!("{r} moved. Alt-P again")),
        // A lost server report is no refusal: the remote can have the commits.
        (_, Some(row)) if crate::text::has(row, "\t[remote failure]") => return Err(unsure),
        (_, Some(row)) if row.starts_with('!') => {
            return Err(format!("{r} refused the push: {}", &row[1 + tab.len()..]));
        }
        _ if auth(&o) => return Err(AUTH.into()),
        _ => return Err(unsure),
    };
    let mapped = was.3.as_deref() == Ok(format!("+refs/heads/*:refs/remotes/{r}/*\n").as_bytes());
    let plain = Path::new(&format!("logs/{t}")).ancestors().all(|p| crate::commit::plain(&git_dir.join(p)));
    let rt = "reference-transaction";
    let follows = mapped
        && plain
        && own_objects(git_dir, &objects)
        && snap() == was
        && hook(&|a| g.run(top, "", a), &hooks.join(rt), rt) == Ok(None);
    let old = was.4.ok().and_then(|v| if v.is_empty() { Some(zero) } else { v.strip_suffix(b" \n").map(text) });
    let write = |old: String| -> Result<bool, String> {
        let writer = Arc::new(Sandbox::writer(git_dir).map_err(|e| e.to_string())?);
        let pin =
            "-c core.hooksPath=/dev/null -c hook.reference-transaction.enabled=false update-ref --no-deref -m push";
        Ok(g.git(&writer, top, pin, &[&t, &a, &old], 10, true)?.is_some_and(|o| o.status.success()))
    };
    note += if follows && old.map(write) == Some(Ok(true)) { "" } else { "; tracking ref not updated" };
    note += if merge.is_none() { "; no upstream set: set it in the shell" } else { "" };
    Ok(note)
}

/// The output of a git that ended well, or its first error line.
#[inline(never)]
fn ok(o: Output) -> Result<Vec<u8>, String> {
    let why = || format!("git: {}", String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or_default());
    if o.status.success() { Ok(o.stdout) } else { Err(why()) }
}

/// `Ok` when `ok`, else the refusal `why`.
#[inline(never)]
fn need(ok: bool, why: &str) -> Result<(), String> {
    if ok { Ok(()) } else { Err(why.to_owned()) }
}

fn need_s(ok: bool, why: impl FnOnce() -> String) -> Result<(), String> {
    if ok { Ok(()) } else { Err(why()) }
}

/// The `key\nvalue` records of `git config --list -z`.
#[inline(never)]
fn pairs(list: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = Vec::new();
    for e in crate::git::nul_fields(list) {
        let nl = e.iter().position(|&c| c == b'\n').unwrap_or(e.len());
        if nl > 0 {
            out.push((crate::text::slice_to(e, nl), e.get(nl + 1..).unwrap_or(&[])));
        }
    }
    out
}

/// The last value of a key and whether it occurred more than once. Some settings must be unique.
#[inline(never)]
fn value<'a>(pairs: &[(&'a [u8], &'a [u8])], key: &[u8]) -> (Option<&'a [u8]>, bool) {
    let mut last = None;
    let mut multiple = false;
    for &(k, v) in pairs {
        if k == key {
            multiple |= last.replace(v).is_some();
        }
    }
    (last, multiple)
}

/// True when `.git/commondir` and `.git/objects/info/alternates` are absent (fail-closed) and no immediate entry of
/// `.git/objects/`, `.git/objects/info/`, or `.git/objects/pack/` is a symlink.
#[inline(never)]
fn own_objects(git_dir: &Path, objects: &Path) -> bool {
    let missing = |p: PathBuf| {
        matches!(
            p.symlink_metadata(),
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR))
        )
    };
    if !missing(git_dir.join("commondir")) || !missing(objects.join("info/alternates")) {
        return false;
    }
    let no_symlinks = |dir: &Path, required: bool| -> bool {
        match dir.symlink_metadata() {
            Ok(meta) if meta.file_type().is_dir() => {}
            Err(e) if !required && e.raw_os_error() == Some(libc::ENOENT) => return true,
            _ => return false,
        }
        let Ok(entries) = std::fs::read_dir(dir) else { return false };
        for entry in entries {
            let Ok(entry) = entry else { return false };
            let Ok(ft) = entry.file_type() else { return false };
            if ft.is_symlink() {
                return false;
            }
        }
        true
    };
    no_symlinks(objects, true) && no_symlinks(&objects.join("info"), false) && no_symlinks(&objects.join("pack"), false)
}

/// True when `p` is canonical and root or the user owns each of its parts, which no group or other user can write.
#[inline(never)]
fn owned(p: &Path) -> bool {
    // SAFETY: getuid only reads the id of this process.
    let uid = unsafe { libc::getuid() };
    let ok = |a: &Path| a.symlink_metadata().is_ok_and(|m| [0, uid].contains(&m.uid()) && m.mode() & 0o022 == 0);
    std::fs::canonicalize(p).is_ok_and(|c| c == p) && p.ancestors().all(ok)
}
