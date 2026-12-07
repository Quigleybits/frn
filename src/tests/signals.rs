use super::*;

/// For a forked job: blocks the signals and makes the signalfds, as `main` and `init` do.
fn job_setup() -> bool {
    crate::input::block_signals().is_ok() && crate::catch_signals().is_ok()
}

/// For a forked job: sends `sig` to its one thread, as `kill` from outside does to a process of one thread. The guard
/// in `kill.rs` sends only to a child, and refuses the process group of the caller, which this job leads.
fn to_me(sig: libc::c_int) {
    // SAFETY: raise takes an integer only.
    unsafe { libc::raise(sig) };
}

#[test]
fn the_main_loop_takes_each_signal_from_its_signalfd() {
    // A blocked signal waits in the kernel until the main loop reads it. TERM, INT and HUP keep
    // their default action, and SIGQUIT has the action that ends frn with 131.
    use std::sync::atomic::Ordering::SeqCst;
    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        for (i, sig) in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT].into_iter().enumerate() {
            crate::SIGNAL.store(0, SeqCst);
            to_me(sig);
            if crate::input::ended_by().is_some() || !crate::input::interrupting() {
                return 10 + i as i32;
            }
            crate::input::read_signals();
            if crate::input::ended_by() != Some(sig) {
                return 20 + i as i32;
            }
            if (action(sig) == libc::SIG_DFL) != (sig != libc::SIGQUIT) || action(sig) == libc::SIG_IGN {
                return 30 + i as i32;
            }
        }
        // in the session, SIGTTIN and SIGTTOU have an action, which makes a refused terminal call EINTR.
        if [libc::SIGTTIN, libc::SIGTTOU].into_iter().any(|sig| matches!(action(sig), libc::SIG_DFL | libc::SIG_IGN)) {
            return 35;
        }
        to_me(libc::SIGCONT);
        if !crate::input::take_cont() || crate::input::take_cont() {
            return 40;
        }
        0
    });
    assert_eq!(next_state(&pid), Some(Job::Exited(0)));
}

#[test]
fn a_waiting_stop_is_a_real_job_stop_unless_an_ending_signal_or_a_later_continue_comes_first() {
    // SIGTSTP waits in the kernel, and `stop_here` lets Linux act on it, in a group that is not orphaned.
    use crate::input::{stop_here, stop_pending, take_cont};
    let (tstp, cont, term) = (libc::SIGTSTP, libc::SIGCONT, libc::SIGTERM);
    // A stop, then TERM while frn is stopped. Linux keeps TERM for a stopped job until it continues, as `kill` of
    // bash sends SIGCONT after TERM, and then TERM ends frn before it runs again.
    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        to_me(tstp);
        if !stop_pending() {
            return 2;
        }
        if stop_here().is_err() {
            return 4;
        }
        3
    });
    assert_eq!(next_state(&pid), Some(Job::Stopped(tstp)));
    signal(&pid, term);
    signal(&pid, cont);
    assert_eq!(next_state(&pid), Some(Job::Killed(term)), "TERM ends a stopped frn when it continues");
    // TERM that waits at the last step goes before the stop.
    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        to_me(tstp);
        to_me(term);
        if stop_here().is_err() {
            return 4;
        }
        2
    });
    assert_eq!(next_state(&pid), Some(Job::Killed(term)), "a waiting TERM, and no stop");
    // A continue after the stop request: Linux drops the request, and the continue waits for the main loop.
    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        to_me(tstp);
        to_me(cont);
        if stop_pending() {
            return 2;
        }
        if !matches!(stop_here(), Ok(true)) || !take_cont() {
            return 3;
        }
        0
    });
    assert_eq!(next_state(&pid), Some(Job::Exited(0)), "a continue after the request: no stop");
    // A stop request after a continue: a stop, and the continue of the shell ends it.
    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        to_me(cont);
        to_me(tstp);
        if !matches!(stop_here(), Ok(true)) || !take_cont() {
            return 2;
        }
        0
    });
    assert_eq!(next_state(&pid), Some(Job::Stopped(tstp)));
    signal(&pid, cont);
    assert_eq!(next_state(&pid), Some(Job::Exited(0)), "the stop came after the continue");
}

#[test]
fn a_quit_ends_frn_with_131_at_a_stop_and_at_the_end_of_the_session() {
    // a QUIT that waits when frn stops, or that comes at the end of the session, ends frn with the
    // status of the signal, and no core.
    let quit = libc::SIGQUIT;
    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        to_me(libc::SIGTSTP);
        to_me(quit);
        if crate::input::stop_here().is_err() {
            return 4;
        }
        2
    });
    assert_eq!(next_state(&pid), Some(Job::Exited(131)), "a waiting QUIT goes before the stop");
    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        to_me(quit);
        crate::input::end_session();
        2
    });
    assert_eq!(next_state(&pid), Some(Job::Exited(131)), "a QUIT that waits at the end of the session");
    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        crate::input::end_session();
        to_me(quit);
        2
    });
    assert_eq!(next_state(&pid), Some(Job::Exited(131)), "a QUIT during the cwd write");
}

#[test]
fn an_ending_that_waits_at_the_end_of_the_session_acts_before_a_stop_can() {
    // `end_session` opens the ending signals before SIGTTIN and SIGTTOU get their default action
    // again. So a SIGTTOU between the two steps cannot stop frn while a SIGTERM waits blocked.
    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        to_me(libc::SIGTERM);
        crate::input::END_GAP.store(libc::SIGTTOU, std::sync::atomic::Ordering::SeqCst);
        crate::input::end_session();
        2
    });
    assert_eq!(next_state(&pid), Some(Job::Killed(libc::SIGTERM)), "a stop held the waiting ending back");
}

#[test]
fn an_ending_after_a_failed_job_step_ends_frn_with_its_own_status_after_the_session() {
    // a job step whose put-back of the mask failed keeps `noted` as the action of the ending
    // signals. `end_session` puts back their actions from before the session first, so an ending that comes when it
    // opens them ends frn with its own status, and not with the status of the session error. An ending that `noted`
    // kept after the last look of `finish` ends frn there too.
    let failed = || Err(std::io::Error::other("the session failed"));
    let gap = fork_job(move || {
        if !job_setup() {
            return 1;
        }
        crate::input::leave_noted();
        crate::input::END_GAP.store(libc::SIGTERM, std::sync::atomic::Ordering::SeqCst);
        crate::finish(Ok(()), failed(), None, &mut |_| {})
    });
    assert_eq!(next_state(&gap), Some(Job::Killed(libc::SIGTERM)), "an ending as the ending signals open");
    let kept = fork_job(move || {
        if !job_setup() {
            return 1;
        }
        crate::input::leave_noted();
        crate::input::SIGNAL.store(libc::SIGHUP, std::sync::atomic::Ordering::SeqCst);
        crate::input::end_session();
        2
    });
    assert_eq!(next_state(&kept), Some(Job::Killed(libc::SIGHUP)), "an ending that noted kept");
}

#[test]
fn a_worker_starts_with_the_job_control_of_the_terminal_blocked_and_its_caller_keeps_its_mask() {
    // only the main thread takes SIGTTIN and SIGTTOU, so a job step can hold SIGTTOU back.
    let job = [libc::SIGTTIN, libc::SIGTTOU];
    let open = job.map(crate::input::blocked_here);
    let (tx, rx) = std::sync::mpsc::channel();
    crate::input::spawn(move || _ = tx.send(job.map(crate::input::blocked_here))).unwrap().join().unwrap();
    let worker = rx.recv().unwrap();
    assert_eq!(worker, [true, true], "a worker can take the job control of the terminal");
    assert_eq!(job.map(crate::input::blocked_here), open, "the caller did not get its mask back");
}

#[cfg(feature = "desktop")]
#[test]
fn each_child_gets_the_signal_mask_that_frn_started_with() {
    // Linux and Rust keep the signal mask through exec, so a child of frn would keep TERM, INT, HUP,
    // QUIT and TSTP blocked.
    fn blocked(status: &str) -> Option<String> {
        status.lines().find_map(|l| l.strip_prefix("SigBlk:")).map(|v| v.trim().to_string())
    }
    fn child(cmd: &mut crate::spawn::Command) -> Option<String> {
        let out = cmd.args(["SigBlk", "/proc/self/status"]).output().ok()?;
        blocked(&String::from_utf8_lossy(&out.stdout))
    }
    let pid = fork_job(|| {
        let Some(first) = std::fs::read_to_string("/proc/thread-self/status").ok().as_deref().and_then(blocked) else {
            return 1;
        };
        if !job_setup() {
            return 2;
        }
        // With no step, the child keeps the mask of frn, so the test can tell the two apart.
        let plain = child(&mut crate::spawn::Command::new("grep"));
        if plain.is_none() || plain.as_deref() == Some(first.as_str()) {
            return 3;
        }
        if child(crate::input::child_mask(&mut crate::spawn::Command::new("grep"))) != Some(first) {
            return 4;
        }
        0
    });
    assert_eq!(next_state(&pid), Some(Job::Exited(0)));
}

#[test]
fn job_control_puts_the_terminal_back_stops_and_takes_the_terminal_again_once() {
    // Real SIGTSTP stop handling: a failed put-back means no stop and a note. A resume takes the continues
    // before it, and a continue during the resume gives one more. In the background, frn takes the terminal again.
    use crate::input::{stop_here, stop_pending};
    use std::cell::Cell;
    let ok = || Ok(());
    let real_stop = || stop_here().map(drop);
    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        to_me(libc::SIGTSTP);
        let resumes = Cell::new(0);
        let resume = || {
            resumes.set(resumes.get() + 1);
            Ok(())
        };
        if !matches!(crate::job_control(false, ok, real_stop, resume), Ok(Some((true, None)))) || resumes.get() != 1 {
            return 2;
        }
        // The resume took the continue that ended the stop.
        if !matches!(crate::job_control(false, ok, real_stop, resume), Ok(Some((false, None)))) {
            return 3;
        }
        0
    });
    assert_eq!(next_state(&pid), Some(Job::Stopped(libc::SIGTSTP)));
    signal(&pid, libc::SIGCONT);
    assert_eq!(next_state(&pid), Some(Job::Exited(0)), "one stop, then one resume");

    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        to_me(libc::SIGTSTP);
        let failed = || Err(std::io::Error::other("the terminal did not take the display cleanup"));
        match crate::job_control(false, failed, real_stop, ok) {
            Ok(Some((true, Some(note)))) if note.starts_with("frn did not stop: the terminal did not take") => {}
            _ => return 2,
        }
        if stop_pending() {
            return 3;
        }
        0
    });
    assert_eq!(next_state(&pid), Some(Job::Exited(0)), "a failed put-back: no stop, a note, and a resume");

    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        to_me(libc::SIGCONT);
        let resumes = Cell::new(0);
        let resume = || {
            resumes.set(resumes.get() + 1);
            if resumes.get() == 1 {
                to_me(libc::SIGCONT);
            }
            Ok(())
        };
        let steps = [(false, true), (false, true), (false, false), (true, true)];
        for (i, (background, took)) in steps.into_iter().enumerate() {
            if !matches!(crate::job_control(background, ok, real_stop, resume), Ok(Some((t, None))) if t == took) {
                return 10 + i as i32;
            }
        }
        if resumes.get() != 3 {
            return 2;
        }
        0
    });
    assert_eq!(next_state(&pid), Some(Job::Exited(0)), "a continue during the resume gives one more resume");

    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        to_me(libc::SIGTSTP);
        let restore = || {
            to_me(libc::SIGTERM);
            Ok(())
        };
        let _ = crate::job_control(false, restore, real_stop, ok);
        2
    });
    assert_eq!(next_state(&pid), Some(Job::Killed(libc::SIGTERM)), "TERM during the put-back ends frn");

    // an ending signal in the resume gives None, so the main loop ends at once.
    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        // The ending signal, as `noted` records it in the wait for the foreground.
        let ended = || {
            crate::input::SIGNAL.store(libc::SIGTERM, std::sync::atomic::Ordering::SeqCst);
            Err(std::io::Error::other("frn is ending"))
        };
        if !matches!(crate::job_control(true, ok, real_stop, ended), Ok(None)) {
            return 2;
        }
        0
    });
    assert_eq!(next_state(&pid), Some(Job::Exited(0)), "an ending in the resume gives None");

    // an ending signal that comes during a resume that works waits in the signalfd, and job control
    // reads it before more work.
    let pid = fork_job(|| {
        if !job_setup() {
            return 1;
        }
        let ending = || {
            to_me(libc::SIGTERM);
            Ok(())
        };
        if !matches!(crate::job_control(true, ok, real_stop, ending), Ok(None)) {
            return 2;
        }
        0
    });
    assert_eq!(next_state(&pid), Some(Job::Exited(0)), "an ending during a resume that works gives None");
}

#[test]
fn the_exit_puts_a_failed_put_back_first_then_an_ending_signal_then_the_result() {
    // the status, the lines and the cwd write of `finish`. Each case runs in a forked job, as `finish`
    // opens the ending signals.
    // both lines of a failed put-back go out in one write. An ending signal that still waits in the
    // kernel at a failed put-back does not end frn, so the put-back goes before `end_session`.
    let dir = private_dir("finish");
    let cwd = dir.join("cwd");
    let dest = cwd.as_path();
    let failed = || Err(std::io::Error::other("x"));
    let restore = "frn: cannot restore the terminal: x";
    let both = "frn: cannot restore the terminal: x\nfrn: x";
    // (put-back failed, ending signal: 0 none, 1 read, 2 still in the kernel, session failed, status, text, cwd written)
    let cases = [
        (true, 1, false, 1, Some(restore), false),
        (true, 2, false, 1, Some(restore), false),
        (true, 0, true, 1, Some(both), false),
        (false, 1, false, 128 + libc::SIGTERM, None, false),
        (false, 0, true, 1, Some("frn: x"), false),
        (false, 0, false, 0, None, true),
    ];
    for (i, (unrestored, ended, fails, status, text, written)) in cases.into_iter().enumerate() {
        let _ = std::fs::remove_file(&cwd);
        let pid = fork_job(|| {
            if !job_setup() {
                return 1;
            }
            match ended {
                1 => crate::input::SIGNAL.store(libc::SIGTERM, std::sync::atomic::Ordering::SeqCst),
                2 => to_me(libc::SIGTERM),
                _ => {}
            }
            let restored = if unrestored { failed() } else { Ok(()) };
            let outcome = if fails { failed().map(|()| None) } else { Ok(Some(std::path::PathBuf::from("/"))) };
            let mut told = Vec::new();
            let code = crate::finish(restored, outcome, Some(dest), &mut |line: String| told.push(line));
            if code != status || told.len() != usize::from(text.is_some()) || told.first().map(String::as_str) != text {
                return 2;
            }
            // after an ending that frn took, SIGTTIN and SIGTTOU keep their handler.
            if ended == 1 && [libc::SIGTTIN, libc::SIGTTOU].into_iter().any(|sig| action(sig) == libc::SIG_DFL) {
                return 3;
            }
            0
        });
        assert_eq!(next_state(&pid), Some(Job::Exited(0)), "case {i}");
        assert_eq!(cwd.exists(), written, "case {i}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_quit_or_job_control_that_the_burst_poll_takes_goes_before_the_frame() {
    // the poll in a paste burst can end a save that quits, and job control can come during it. The
    // frame then stays owed and is not drawn. A scripted poll stands for the end of the save. Job control is set in a
    // child, so no other test sees it. No signal.
    let root = private_dir("burst");
    let mut app = App::new_at(root.clone(), None);
    let mut frames = 0;
    let quits = |app: &mut App| {
        app.quit = true;
        true
    };
    let mut frame = |_: &mut App| {
        frames += 1;
        Ok(true)
    };
    assert!(matches!(crate::burst_poll(&mut app, quits, &mut frame), Ok(Some(true))), "a quit owes the frame");
    app.quit = false;
    assert!(matches!(crate::burst_poll(&mut app, |_| true, &mut frame), Ok(Some(false))), "control");
    assert!(matches!(crate::burst_poll(&mut app, |_| false, &mut frame), Ok(None)), "no change");
    assert_eq!(frames, 1, "only the control drew");
    // The child uses the app of the parent, so it starts no thread after the fork.
    let kid = fork_job(|| {
        let job = |_: &mut App| {
            crate::input::MID.store(true, std::sync::atomic::Ordering::SeqCst);
            crate::input::mid_pass();
            true
        };
        let drawn = std::cell::Cell::new(false);
        let out = crate::burst_poll(&mut app, job, |_| {
            drawn.set(true);
            Ok(true)
        });
        if matches!(out, Ok(Some(true))) && !drawn.get() { 0 } else { 2 }
    });
    assert_eq!(next_state(&kid), Some(Job::Exited(0)), "job control owes the frame");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_line_for_a_stderr_that_takes_no_bytes_waits_only_its_limit() {
    // the exit line cannot hold the exit when stderr stopped taking bytes.
    struct Stuck(std::sync::mpsc::Receiver<()>);
    impl std::io::Write for Stuck {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.recv();
            Ok(0)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (_held, rx) = std::sync::mpsc::channel();
    let start = std::time::Instant::now();
    crate::tell_to(Stuck(rx), "frn: x".into(), std::time::Duration::from_millis(100), || false);
    let took = start.elapsed();
    assert!(took >= std::time::Duration::from_millis(100) && took < std::time::Duration::from_secs(1), "{took:?}");
}

#[test]
fn a_line_whose_check_of_its_terminal_hangs_waits_only_its_limit() {
    // `tcgetpgrp` of a file on a FUSE mount can wait for its server, so the check is in the limit.
    let start = Instant::now();
    let hangs = || {
        std::thread::sleep(Duration::from_secs(3));
        false
    };
    crate::tell_to(std::io::sink(), "frn: x".into(), Duration::from_millis(100), hangs);
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(100) && took < Duration::from_secs(1), "{took:?}");
}

#[test]
fn a_quiet_line_writes_nothing_and_does_not_wait() {
    // when another group holds the terminal of stderr, the exit line goes nowhere.
    struct Sink(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl std::io::Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let wrote = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let start = std::time::Instant::now();
    crate::tell_to(Sink(wrote.clone()), "frn: x".into(), std::time::Duration::from_secs(5), || true);
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(!wrote.load(std::sync::atomic::Ordering::SeqCst));
    crate::tell_to(Sink(wrote.clone()), "frn: x".into(), std::time::Duration::from_secs(5), || false);
    assert!(wrote.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn the_exit_lines_go_to_stderr_in_one_write() {
    // `writeln!` can make a write for each part of the text. The lines go out in one write.
    struct Record(std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>);
    impl std::io::Write for Record {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().push(b.to_vec());
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let writes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    crate::tell_to(Record(writes.clone()), "frn: a\nfrn: b".into(), Duration::from_secs(5), || false);
    assert_eq!(*writes.lock().unwrap(), [b"frn: a\nfrn: b\n".to_vec()]);
}

#[test]
fn a_link_that_another_call_uses_shows_as_a_folder_and_is_read_again() {
    // Non-UTF-8 and invalid-path handling regressions.
    let root = fixture("linkbusy");
    let link = root.join("L");
    std::os::unix::fs::symlink(root.join("A"), &link).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    crate::slow::spawn(&link, move || {
        let _ = rx.recv_timeout(Duration::from_secs(10));
    });
    let (rows, sure, ..) = crate::tree::read_dir(&root).unwrap();
    let mut fresh = true;
    let in_bar = crate::tree::link_dir(&link, &mut fresh);
    drop(tx);
    assert!(rows.iter().any(|r| r.name == "L" && r.dir), "a busy link shows as a folder");
    assert!(!sure && in_bar && !fresh);
    let _ = fs::remove_dir_all(&root);
}

#[cfg(feature = "git")]
#[test]
fn a_root_below_the_repo_top_gets_its_marks_from_the_git_prefix() {
    // X23: the top folder comes from `rev-parse --show-prefix`, with no read of a path.
    let root = std::fs::canonicalize(fixture("gitprefix")).unwrap();
    if !git_sandbox_here(&root) {
        return;
    }
    let _ = fs::remove_dir_all(root.join(".git"));
    let git = |args: &[&str]| {
        cmd_output(
            std::process::Command::new("git")
                .args(["-c", "user.name=frn", "-c", "user.email=frn@example.invalid", "-c", "init.defaultBranch=main"])
                .args(args)
                .current_dir(&root),
        )
        .is_ok_and(|o| o.status.success())
    };
    if !git(&["init", "-q"]) {
        return no_repo_here("this test");
    }
    fs::create_dir_all(root.join("c/d")).unwrap();
    fs::write(root.join("c/d/old.txt"), "old\n").unwrap();
    assert!(git(&["add", "."]) && git(&["commit", "-q", "-m", "one"]));
    fs::write(root.join("c/d/old.txt"), "changed\n").unwrap();
    let sub = root.join("c");
    let mut app = App::new(sub.clone());
    for _ in 0..400 {
        app.git.poll(&sub);
        if !app.git.busy() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(app.git.mark(&sub.join("d").join("old.txt"), false), Some(Mark::Changed));
    let _ = fs::remove_dir_all(&root);
}

/// Each raw signal call that can reach another process is the one line in `kill::Real::deliver`, behind the checks of
/// `kill::send` so no code can accidentally signal an unrelated PID or process group. The scan reads each `.rs` file under `src`
/// for the raw calls kill, killpg, tgkill, tkill, sigqueue and the pidfd signal call, for their raw syscall numbers,
/// and for the kill method of `std::process::Child`, which makes none of the checks. It allows `raise` and
/// `pthread_kill`, which reach only a thread of this process. It matches these spellings only, also in comments, so
/// a new kind of signal call needs a new needle.
#[test]
fn each_signal_goes_through_the_guard() {
    fn sources(dir: &std::path::Path, out: &mut Vec<(std::path::PathBuf, String)>) {
        for entry in std::fs::read_dir(dir).expect("read src") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).expect("read source");
                out.push((path, text));
            }
        }
    }
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    assert!(files.len() > 10, "found only {} source files", files.len());
    // The needles are built at run time, so the scan does not find this test.
    let needles = [
        ["libc::", "kill"],
        ["kill", "pg("],
        ["tg", "kill("],
        ["tk", "ill("],
        ["pidfd_send", "_signal"],
        ["sig", "queue("],
        ["SYS_", "kill"],
        ["SYS_", "tkill"],
        ["SYS_", "tgkill"],
        ["SYS_", "pidfd_send"],
        [".ki", "ll("],
    ]
    .map(|p| p.concat());
    let allowed = (src.join("kill.rs"), ["unsafe { libc::", "kill(pid, sig) }"].concat());
    let mut sites = Vec::new();
    for (path, text) in &files {
        for (n, line) in text.lines().enumerate() {
            if needles.iter().any(|needle| line.contains(needle.as_str())) {
                sites.push((path.clone(), n + 1, line.trim().to_string()));
            }
        }
    }
    assert_eq!(sites.len(), 1, "raw signal calls outside the guard: {sites:?}");
    assert_eq!((&sites[0].0, &sites[0].2), (&allowed.0, &allowed.1), "{sites:?}");
}

#[test]
fn no_code_waits_for_any_child() {
    // the pidfd of git and the signal guard reach git by its id only while frn is its only reaper. So
    // no code of frn waits for any child: no wait for the id -1 or 0, for a process group, or with `wait` or `wait4`.
    // Comment lines do not count. The needles are built at run time, so the scan does not find this test.
    fn sources(dir: &std::path::Path, out: &mut Vec<(std::path::PathBuf, String)>) {
        for entry in std::fs::read_dir(dir).expect("read src") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push((path.clone(), std::fs::read_to_string(&path).expect("read source")));
            }
        }
    }
    let mut files = Vec::new();
    sources(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
    assert!(files.len() > 10, "found only {} source files", files.len());
    let needles = [
        ["P_", "ALL"],
        ["P_", "PGID"],
        ["libc::", "wait("],
        ["waitpid(", "-"],
        ["waitpid(", "0,"],
        ["wait", "4("],
        ["SYS_", "wait"],
    ]
    .map(|p| p.concat());
    let mut sites = Vec::new();
    for (path, text) in &files {
        for (n, line) in text.lines().enumerate() {
            let code = !line.trim_start().starts_with("//");
            if code && needles.iter().any(|needle| line.contains(needle.as_str())) {
                sites.push((path.clone(), n + 1, line.trim().to_string()));
            }
        }
    }
    assert!(sites.is_empty(), "waits for any child: {sites:?}");
}

#[test]
fn keys_that_frn_read_before_a_hangup_run_and_their_save_ends() {
    // Keys that frn read before the terminal closed run with no frame; a Ctrl-S among them still saves,
    // also when the save runs past the wait of its key, and a save that
    // runs past the wait of the drain does not keep frn.
    let root = fixture("hangup");
    fs::write(root.join("note.txt"), "old").unwrap();
    let mut app = App::new(root.clone());
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    assert_eq!((app.focus, app.doc_shown()), (Focus::Edit, true));
    let path = app.doc.as_ref().unwrap().path.clone();
    let key = |code, modifiers| crate::input::InputEvent::Key(KeyEvent::new(code, modifiers));
    hold(&path);
    let mut held = Some(Unhold(path.clone()));
    let mut keys = std::collections::VecDeque::from([
        key(KeyCode::Char('x'), KeyModifiers::NONE),
        key(KeyCode::Char('s'), KeyModifiers::CONTROL),
    ]);
    // The save stays held until the keys have run, so it ends only in the wait of the drain.
    let next = || {
        keys.pop_front().or_else(|| {
            held.take();
            None
        })
    };
    crate::drain(&mut app, next, Duration::from_secs(10));
    assert!(!app.saving(), "the drain did not wait for the save");
    assert_eq!(fs::read_to_string(&path).unwrap(), "xold");
    // The save stays held past the wait of the drain. The hold ends when the drain returns, or after 10 s.
    hold(&path);
    let unhold = Unhold(path.clone());
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let release = std::thread::spawn(move || {
        let _ = wait.recv_timeout(Duration::from_secs(10));
        drop(unhold);
    });
    let mut late = std::collections::VecDeque::from([
        key(KeyCode::Char('y'), KeyModifiers::NONE),
        key(KeyCode::Char('s'), KeyModifiers::CONTROL),
    ]);
    // the hold ends only after the drain or after 3 s, so a drain that waits for the save
    // returns with no save. This needs no time check of the drain, which a pause of the test thread can break.
    crate::drain(&mut app, || late.pop_front(), Duration::ZERO);
    let saving = app.saving();
    let _ = done.send(());
    release.join().unwrap();
    assert!(saving, "the drain waited past its time for the save");
    assert!(until(&mut app, |app| !app.saving()));
    assert_eq!(fs::read_to_string(&path).unwrap(), "xyold");
}

#[test]
fn a_terminal_whose_other_side_closed_polls_as_closed() {
    // The drain at a hangup also runs when the terminal closed before its SIGHUP came.
    let (mut master, mut slave) = (0, 0);
    // SAFETY: `openpty` writes two new descriptors; the name, termios and size may be null.
    let rc =
        unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) };
    assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
    assert!(!crate::input::closed(slave), "an open terminal polls as closed");
    // SAFETY: the test owns both descriptors and closes each once.
    unsafe { libc::close(master) };
    let closed = crate::input::closed(slave);
    // SAFETY: as above.
    unsafe { libc::close(slave) };
    assert!(closed, "a terminal whose other side closed does not poll as closed");
}

#[cfg(feature = "extras")]
#[test]
fn a_click_that_frn_read_before_a_hangup_runs_before_the_keys_after_it() {
    // the drain runs a click, so the keys after it act on the row that it chose. A move
    // of the mouse does nothing.
    let mut app = App::new(fixture("hangup-click"));
    assert_ne!(names(&app.tree)[app.tree.sel], "a.rs");
    let at =
        |kind| crate::input::InputEvent::Mouse(MouseEvent { kind, column: 3, row: 3, modifiers: KeyModifiers::NONE });
    let enter = crate::input::InputEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let mut events = std::collections::VecDeque::from([
        at(MouseEventKind::Moved),
        at(MouseEventKind::Down(MouseButton::Left)),
        enter,
    ]);
    crate::drain(&mut app, || events.pop_front(), Duration::from_secs(10));
    assert_eq!(names(&app.tree)[app.tree.sel], "a.rs", "the drain dropped the click");
    let open = app.doc.as_ref().and_then(|doc| doc.path.file_name()).and_then(|name| name.to_str());
    assert_eq!(open, Some("a.rs"), "the Enter after the click did not open the clicked row");
}

#[test]
fn a_hangup_waits_for_a_write_in_place_and_then_lets_no_new_one_start() {
    // a write in place has no order that is safe to cut, so the drain waits past
    // its time while one runs. Then it closes the gate, so a write in place that starts later gives an error and keeps
    // its temporary file; the save waits in its write before the drain starts, and the drain
    // always closes the gate.
    let root = fixture("hangup-in-place");
    let (file, other) = (root.join("a.rs"), root.join("b.rs"));
    fs::write(&file, "old text\n").unwrap();
    fs::hard_link(&file, &other).unwrap();
    let mut app = App::new(root.clone());
    open_file(&mut app, "a.rs");
    for _ in 0..4 {
        press(&mut app, KeyCode::Delete);
    }
    let gate = root.join(".frn-in-place");
    hold(&gate);
    let unhold = Unhold(gate.clone());
    ctrl(&mut app, 's');
    let end = std::time::Instant::now() + Duration::from_secs(5);
    while waiting(&gate) == 0 && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(waiting(&gate) > 0, "the save did not start its write in place");
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(unhold);
    });
    crate::drain(&mut app, || None, Duration::ZERO);
    let texts = || (fs::read_to_string(&file).unwrap(), fs::read_to_string(&other).unwrap());
    assert_eq!(texts(), ("text\n".into(), "text\n".into()), "the drain did not wait for the write in place");
    release.join().unwrap();
    assert!(until(&mut app, |app| !app.saving()));
    assert!(temp_files(&root).is_empty(), "the save in place kept its temporary file");
    type_text(&mut app, "Y");
    ctrl(&mut app, 's');
    assert!(until(&mut app, |app| !app.saving()));
    assert_eq!(texts(), ("text\n".into(), "text\n".into()), "a write in place started after the gate closed");
    let temp = staged(&root);
    assert_eq!(temp.len(), 1, "the temporary file with the text stays");
    assert_eq!(fs::read_to_string(root.join(&temp[0])).unwrap(), "Ytext\n", "the temporary file has the whole text");
}
