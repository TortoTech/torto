use super::ReadingMode;
use rebook_layout::{ReaderStyle, ReaderTypesetting, SpreadMode};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReadingLayout {
    pub mode: ReadingMode,
    // Focus scrolls, but switching back to Classic should restore its last spread.
    pub spread: SpreadMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModeChoice {
    Classic(SpreadMode),
    Focus,
}

impl ModeChoice {
    pub fn layout(self, last_spread: SpreadMode) -> ReadingLayout {
        match self {
            Self::Classic(spread) => ReadingLayout {
                mode: ReadingMode::Classic,
                spread,
            },
            Self::Focus => ReadingLayout {
                mode: ReadingMode::Focus,
                spread: last_spread,
            },
        }
    }
}

impl ReadingLayout {
    pub fn resolve(fixed: bool, mode: ReadingMode, spread: SpreadMode) -> Self {
        if fixed && mode == ReadingMode::Focus {
            Self {
                mode: ReadingMode::Classic,
                spread: SpreadMode::Scroll,
            }
        } else {
            Self { mode, spread }
        }
    }
    pub fn effective_spread(self) -> SpreadMode {
        if self.mode == ReadingMode::Focus {
            SpreadMode::Scroll
        } else {
            self.spread
        }
    }

    pub fn apply(self, style: &mut ReaderStyle, configured: &ReaderTypesetting) {
        let focus = self.mode == ReadingMode::Focus;
        style.spread = self.effective_spread();
        style.minimum_paragraph_gap = 0.0;
        style.minimum_content_width = if focus { 400.0 } else { 0.0 };
        style.minimum_horizontal_margin = if focus { 24.0 } else { 0.0 };
        style.typesetting = rebook_app_core::reading::effective_typesetting(focus, configured);
    }
}
