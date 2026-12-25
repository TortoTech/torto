//! Non-blocking segment access for a continuous, non-paginated viewport.
//! Display lists held by the viewport already pin their segments in the LRU.
use super::*;

pub enum ScrollNeighbor {
    Ready(Vec<ReaderSectionPage>),
    Pending,
    Boundary,
}

impl ReaderSession {
    /// Resolve one adjacent page on a blocking render worker. Unlike a turn,
    /// extending a retained strip must not move the live reading position.
    pub fn scroll_page_on_worker(
        &mut self,
        edge: ReaderPosition,
        direction: PageDirection,
    ) -> Result<Option<ReaderSectionPage>, ReaderError> {
        let next = match direction {
            PageDirection::Next => self.next_position(edge)?,
            PageDirection::Previous => self.previous_position(edge)?,
        };
        let Some(position) = next else { return Ok(None) };
        Ok(Some(ReaderSectionPage {
            position,
            page: self.page_at(position)?,
            placeholder: false,
            visible_top: None,
            visible_bottom: None,
        }))
    }

    /// The active segment is always compiled. Unlike a semantic reading unit,
    /// a segment is bounded and never shares blocks with its neighbours.
    pub fn current_scroll_segment(&self) -> Vec<ReaderSectionPage> {
        self.cached_segment_pages(self.current_key())
            .expect("current scroll segment must remain cached")
    }

    /// Extend one edge without navigating or saving progress. Register the wake
    /// before checking the channel so an already-running prefetch cannot race us.
    pub fn try_scroll_neighbor(
        &mut self,
        edge: ReaderPosition,
        direction: PageDirection,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<ScrollNeighbor, ReaderError> {
        self.prefetch_worker.wake.get_or_init(|| Box::new(wake));
        self.poll_prefetch()?;
        let mut key = SegmentKey {
            section_index: edge.section_index,
            segment_index: edge.segment_index,
        };
        let segment = self
            .cache
            .get(&key)
            .ok_or(ReaderError::PageOutOfBounds(edge))?;
        match direction {
            PageDirection::Next if key.segment_index + 1 < segment.section.segments.len() => {
                key.segment_index += 1;
            }
            PageDirection::Previous if key.segment_index > 0 => key.segment_index -= 1,
            PageDirection::Next => {
                let Some(next) = self.next_visible_section(edge.section_index) else {
                    return Ok(ScrollNeighbor::Boundary);
                };
                key.section_index = next;
                key.segment_index = 0;
            }
            PageDirection::Previous => {
                let Some(previous) = self.previous_visible_section(edge.section_index) else {
                    return Ok(ScrollNeighbor::Boundary);
                };
                key.section_index = previous;
                key.segment_index = 0;
                // Only the parsed section knows where its last segment begins.
                // Never load a section or wait for a parser on the UI thread.
                if let Some(section) = self.repository.get(previous) {
                    key.segment_index = section.segments.len().saturating_sub(1);
                } else if !self.try_ensure_segment(key)? {
                    return Ok(ScrollNeighbor::Pending);
                } else {
                    key.segment_index = self.cache[&key].section.segments.len().saturating_sub(1);
                }
            }
        }
        if !self.try_ensure_segment(key)? {
            return Ok(ScrollNeighbor::Pending);
        }
        Ok(ScrollNeighbor::Ready(
            self.cached_segment_pages(key)
                .expect("ready scroll segment"),
        ))
    }

    /// Adopt only a page retained by the current layout generation. A page
    /// from an old viewport must never cause a synchronous load or navigation.
    pub fn set_scroll_position(
        &mut self,
        entry: &ReaderSectionPage,
    ) -> Result<ReaderSnapshot, ReaderError> {
        let position = entry.position;
        let key = SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        };
        if !self
            .cache
            .get(&key)
            .and_then(|segment| segment.pages.get(position.page_index))
            .is_some_and(|page| Arc::ptr_eq(page, &entry.page))
        {
            return Err(ReaderError::PageOutOfBounds(position));
        }
        self.install_position(position);
        self.sync_reading_unit_to_position();
        Ok(self.snapshot())
    }
}
