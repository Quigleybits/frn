//! Zero-sized git UI stub when the `git` Cargo feature is disabled (`frn-lite`).
use super::*;

impl App {
    pub fn gutter_tag(&self) -> Option<Tag> {
        None
    }

    pub(super) fn gutter_at(&self) -> Option<(Instant, usize)> {
        None
    }

    pub fn poll_gutter(&mut self) -> bool {
        false
    }

    pub(super) fn git_run(&mut self) {}
    pub(super) fn git_run_soon(&mut self) {}

    pub fn poll_git(&mut self) -> bool {
        false
    }

    pub fn tick_git(&mut self) {}

    pub fn git_wait(&self) -> Duration {
        Duration::from_secs(60)
    }

    pub(super) fn reset_git_interval(&mut self) {}

    pub(super) fn schedule_git_debounce(&mut self) {}

    pub(super) fn toggle_pick(&mut self) {}
}
