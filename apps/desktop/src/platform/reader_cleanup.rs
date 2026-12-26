use std::time::{Duration, Instant};

const TRIM_AFTER: Duration = Duration::from_secs(5);
const CLEAR_AFTER: Duration = Duration::from_secs(15);
const HIDDEN_AFTER: Duration = Duration::from_secs(10);
const COOLDOWN: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cleanup {
    Trim,
    Clear,
    ClearAndEvictOffscreen,
    ClearHiddenLayers,
}

#[derive(Default)]
enum Activity {
    #[default]
    Clean,
    Busy,
    Idle {
        since: Instant,
        trimmed: bool,
    },
}

#[derive(Default)]
pub(super) struct ReaderCleanup {
    activity: Activity,
    last_clear: Option<Instant>,
    hidden_since: Option<Instant>,
    evicted: bool,
}

impl ReaderCleanup {
    pub(super) fn frame(&mut self, now: Instant, rendered: bool, busy: bool, scrolled: bool) {
        if rendered {
            self.evicted = false;
        }
        if busy {
            self.activity = Activity::Busy;
        } else if rendered || scrolled || matches!(self.activity, Activity::Busy) {
            self.activity = Activity::Idle {
                since: now,
                trimmed: false,
            };
        }
    }

    pub(super) fn set_hidden(&mut self, now: Instant, hidden: bool) {
        if hidden {
            self.hidden_since.get_or_insert(now);
        } else if self.hidden_since.take().is_some()
            && let Activity::Idle { since, .. } = &mut self.activity
        {
            *since = now;
        }
    }

    // The event loop only stores its next wake time. Rechecking the current
    // state after input/redraw makes old wakeups harmless, even across books.
    pub(super) fn deadline(&self) -> Option<Instant> {
        if let Some(hidden) = self.hidden_since {
            return (!self.evicted).then_some(hidden + HIDDEN_AFTER);
        }
        let Activity::Idle { since, trimmed } = self.activity else {
            return None;
        };
        let due = since + if trimmed { CLEAR_AFTER } else { TRIM_AFTER };
        Some(self.last_clear.map_or(due, |at| due.max(at + COOLDOWN)))
    }

    pub(super) fn pressure(&mut self, now: Instant) -> Cleanup {
        self.activity = Activity::Clean;
        self.last_clear = Some(now);
        // Visible windows still need a separate eviction if hidden later.
        self.evicted = self.hidden_since.is_some();
        if self.evicted {
            Cleanup::ClearHiddenLayers
        } else {
            Cleanup::ClearAndEvictOffscreen
        }
    }

    pub(super) fn take_due(&mut self, now: Instant) -> Option<Cleanup> {
        if now < self.deadline()? {
            return None;
        }
        if self.hidden_since.is_some() {
            return Some(self.pressure(now));
        }
        if let Activity::Idle { since, trimmed } = &mut self.activity
            && now < *since + CLEAR_AFTER
        {
            *trimmed = true;
            return Some(Cleanup::Trim);
        }
        self.activity = Activity::Clean;
        self.last_clear = Some(now);
        Some(Cleanup::Clear)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_only_frames_do_not_postpone_one_shot_cleanup() {
        let mut state = ReaderCleanup::default();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        state.frame(start, true, false, false);
        state.frame(at(4), false, false, false);
        assert_eq!(state.take_due(at(4)), None);
        assert_eq!(state.take_due(at(5)), Some(Cleanup::Trim));
        assert_eq!(state.deadline(), Some(at(15)));
        assert_eq!(state.take_due(at(15)), Some(Cleanup::Clear));
        assert_eq!(state.deadline(), None);
        state.frame(at(16), true, false, false);
        assert_eq!(state.deadline(), Some(at(35)));
        assert_eq!(state.take_due(at(35)), Some(Cleanup::Clear));
    }

    #[test]
    fn interaction_and_new_render_invalidate_old_deadlines() {
        let mut state = ReaderCleanup::default();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        state.frame(start, true, false, false);
        state.frame(at(4), false, true, false);
        assert_eq!(state.take_due(at(25)), None);
        state.frame(at(26), false, false, false);
        state.frame(at(30), false, false, true);
        assert_eq!(state.take_due(at(31)), None);
        assert_eq!(state.take_due(at(35)), Some(Cleanup::Trim));
        state.frame(at(44), true, false, false);
        assert_eq!(state.take_due(at(45)), None);
        assert_eq!(state.deadline(), Some(at(49)));
    }

    #[test]
    fn restore_cancels_eviction_and_duplicate_hide_does_not_postpone_it() {
        let mut state = ReaderCleanup::default();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        state.frame(start, true, false, false);
        state.set_hidden(at(4), true);
        state.set_hidden(at(13), false);
        assert_eq!(state.take_due(at(14)), None);
        assert_eq!(state.take_due(at(28)), Some(Cleanup::Clear));
        state.set_hidden(at(29), true);
        state.set_hidden(at(33), true);
        assert_eq!(
            state.take_due(at(39)),
            Some(Cleanup::ClearHiddenLayers)
        );
        assert_eq!(state.deadline(), None);
        state.set_hidden(at(41), false);
        assert_eq!(state.deadline(), None);
    }

    #[test]
    fn pressure_bypasses_interaction_and_cooldown() {
        let mut state = ReaderCleanup::default();
        let start = Instant::now();
        state.frame(start, true, true, false);
        state.set_hidden(start, true);
        assert_eq!(state.pressure(start), Cleanup::ClearHiddenLayers);
        assert_eq!(state.deadline(), None);
        state.set_hidden(start, false);
        state.frame(start, true, false, false);
        assert_eq!(state.pressure(start), Cleanup::ClearAndEvictOffscreen);
        assert_eq!(state.deadline(), None);
        state.set_hidden(start, true);
        assert_eq!(state.take_due(start + HIDDEN_AFTER), Some(Cleanup::ClearHiddenLayers));
    }
}
