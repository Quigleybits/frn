//! Zero-sized stub module when the `git` Cargo feature is disabled (`frn-lite`).
use std::path::Path;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[allow(dead_code)]
pub enum Mark {
    New,
    Staged,
    Changed,
    Conflict,
    Ahead,
}

impl Mark {
    pub fn letter(self) -> &'static str {
        match self {
            Mark::Changed => "M",
            Mark::New => "U",
            Mark::Staged => "S",
            Mark::Conflict => "!",
            Mark::Ahead => "↑",
        }
    }
}

pub type Tag = ();

#[derive(Clone, Debug, PartialEq)]
pub enum Gut {
    Off,
}

#[derive(Default)]
pub struct Git {
    pub settled: bool,
    pub source: Option<()>,
}

impl Git {
    pub fn renew(&mut self) -> Self {
        Self::default()
    }

    pub fn shown(&self, _path: &Path, _dir: bool, _open: bool) -> (Option<Mark>, Option<Mark>) {
        (None, None)
    }

    pub fn mark(&self, _path: &Path, _dir: bool) -> Option<Mark> {
        None
    }

    pub fn gut(&self, _tag: Option<&Tag>) -> Option<&Gut> {
        None
    }

    pub fn watchdog_at(&self) -> Option<Instant> {
        None
    }

    pub fn quit(&mut self) -> Option<String> {
        None
    }

    pub fn writing(&self) -> bool {
        false
    }

    pub fn invalidate_on_next_base(&mut self) {}
}
