//! Reader session with section, layout, and display-list caches.
pub mod fixed_viewport;
mod toc_navigation;
mod scroll;
pub use scroll::ScrollNeighbor;

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::{self, JoinHandle};

use rebook_layout::{
    LayoutEngine, LayoutError, LayoutViewport, PageItem, PageTextStart, ReaderFontBlob, ReaderStyle,
    TypesettingMode,
};
use rebook_publication::{
    Block, Book, BookSource, Inline, LocatorV1, PublicationError, PublicationUrl, RenditionLayout,
    Section, SectionAnchor, SourceAnchor, SourceRange, TableOfContentsOrigin, TextBlock,
    TextBlockKind, TextRun, TocEntry,
};
use rebook_renderer::{DisplayListCompiler, PageDisplayList, PageImageHit, PageTextHit};
use thiserror::Error;
use unicode_segmentation::UnicodeSegmentation;

const PREFETCH_DISTANCE: usize = 2;
const DEFAULT_SEGMENT_CACHE_CAPACITY: usize = PREFETCH_DISTANCE * 2 + 3;
// Together with the desktop's 32 MiB scene budget, layout metadata has a
// 96 MiB soft budget. Raster allocations are shared and accounted separately.
const LAYOUT_CACHE_BUDGET: usize = 64 * 1024 * 1024;
const RASTER_CACHE_BUDGET: usize = 128 * 1024 * 1024;
const FRAGMENT_TEXT_BUDGET: usize = 4_096;
const LARGE_SECTION_TEXT_BUDGET: usize = FRAGMENT_TEXT_BUDGET * 8;
const FRAGMENT_BLOCK_BUDGET: usize = 64;

/// Per-session soft budgets. A visible segment may exceed these limits; it is
/// never discarded while the user is reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReaderCachePolicy {
    pub layout_bytes: usize,
    pub raster_bytes: usize,
    pub prefetch_distance: usize,
}
impl Default for ReaderCachePolicy {
    fn default() -> Self {
        Self { layout_bytes: LAYOUT_CACHE_BUDGET, raster_bytes: RASTER_CACHE_BUDGET, prefetch_distance: PREFETCH_DISTANCE }
    }
}

/// Direction requested by keyboard, pointer, or command navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageDirection {
    Next,
    Previous,
}

/// Semantic unit used to expand pointer-driven text selections.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SelectionGranularity {
    #[default]
    Free,
    Word,
    Sentence,
    Paragraph,
}

/// Returns contiguous sentence ranges in `text` using the shared multilingual
/// reader segmenter and a generic language fallback.
pub fn sentence_byte_ranges(text: &str) -> Vec<Range<usize>> {
    sentence_byte_ranges_with_language(text, "en")
}

mod sentence_protection;

/// Returns sentence ranges as UTF-8 byte offsets while preserving every source
/// character, including boundary whitespace and punctuation.
pub fn sentence_byte_ranges_with_language(text: &str, language_hint: &str) -> Vec<Range<usize>> {
    let language = sentence_language_for_text(text, language_hint);
    let mut protected = initialism_byte_ranges(text);
    protected.extend(sentence_protection::abbreviation_ranges(text));
    protected.sort_unstable_by_key(|r| r.start);
    let mut initialisms: Vec<Range<usize>> = Vec::with_capacity(protected.len());
    for span in protected {
        if let Some(previous) = initialisms.last_mut() && span.start <= previous.end {
            previous.end = previous.end.max(span.end);
        } else { initialisms.push(span); }
    }
    let segmentation_text = sentence_protection::segmentation_text(text);
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut protected_index = 0;
    for boundary in sentencex::get_sentence_boundaries(&language, &segmentation_text) {
        while protected_index < initialisms.len() && ranges.last().is_some_and(|r| initialisms[protected_index].end <= r.end) {
            protected_index += 1;
        }
        if let Some(previous) = ranges.last_mut()
            && initialisms.get(protected_index).is_some_and(|span| span.start < previous.end && previous.end < span.end)
        {
            previous.end = boundary.end_byte;
        } else {
            ranges.push(boundary.start_byte..boundary.end_byte);
        }
    }
    ranges
}

/// Protect dotted initials and their connection to a Chinese transliterated
/// name. Otherwise the last dot remains eligible as a sentence boundary, and
/// separate paragraphs must never be joined.
fn initialism_byte_ranges(text: &str) -> Vec<Range<usize>> {
    let chars = text.char_indices().collect::<Vec<_>>();
    let mut ranges = Vec::new();
    let mut index = 0;
    while index + 1 < chars.len() {
        if !chars[index].1.is_ascii_uppercase()
            || chars[index + 1].1 != '.'
            || index.checked_sub(1).is_some_and(|previous| {
                chars[previous].1.is_ascii_alphanumeric() || chars[previous].1 == '_'
            })
        {
            index += 1;
            continue;
        }
        let start = index;
        let mut cursor = index;
        let mut end = index;
        let mut initials = 0;
        while cursor + 1 < chars.len()
            && chars[cursor].1.is_ascii_uppercase()
            && chars[cursor + 1].1 == '.'
        {
            initials += 1;
            cursor += 2;
            end = cursor;
            while cursor < chars.len()
                && chars[cursor].1.is_whitespace()
                && !matches!(chars[cursor].1, '\n' | '\r' | '\u{2028}' | '\u{2029}')
            {
                cursor += 1;
            }
        }
        if let Some(name_end) = transliterated_name_prefix_end(&chars, cursor) {
            // Translation spacing can produce “由R.布鲁斯·林赛”. SentenceX's
            // whitespace-based word lookup then misses the initial. Include
            // the following name prefix so the initial's last dot is protected
            // too, without hiding any punctuation after the name.
            ranges.push(chars[start].0..chars.get(name_end).map_or(text.len(), |(byte, _)| *byte));
        } else if let Some(name_end) = sentence_protection::latin_name_end(&chars, cursor) {
            ranges.push(chars[start].0..chars.get(name_end).map_or(text.len(), |(byte,_)|*byte));
        } else if initials >= 2 {
            ranges.push(chars[start].0..chars.get(end).map_or(text.len(), |(byte, _)| *byte));
        }
        index = end;
    }
    ranges
}

fn transliterated_name_prefix_end(chars: &[(usize, char)], start: usize) -> Option<usize> {
    let is_han = |character: char| matches!(character, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{2fa1f}');
    let mut index = start;
    while chars.get(index).is_some_and(|(_, ch)| is_han(*ch)) {
        index += 1;
    }
    // A name separator between Han components supplies positive evidence;
    // an initial before arbitrary Chinese prose (e.g. “选项A. 下一句”) does not.
    (index > start
        && chars
            .get(index)
            .is_some_and(|(_, ch)| matches!(ch, '·' | '・' | '‧'))
        && chars.get(index + 1).is_some_and(|(_, ch)| is_han(*ch)))
    .then_some(index + 2)
}

/// Returns sentence ranges as Unicode scalar indices. This is used by derived
/// Inline views whose diagnostic text keeps the same character count as the
/// original source but may intentionally mask formulas or footnotes.
pub fn sentence_char_ranges(text: &str, language_hint: &str) -> Vec<Range<usize>> {
    let mut byte_cursor = 0;
    let mut char_cursor = 0;
    sentence_byte_ranges_with_language(text, language_hint)
        .into_iter()
        .map(|range| {
            let start = char_cursor + text[byte_cursor..range.start].chars().count();
            let end = start + text[range.clone()].chars().count();
            byte_cursor = range.end;
            char_cursor = end;
            start..end
        })
        .collect()
}

fn sentence_language_for_text(text: &str, language_hint: &str) -> String {
    let mut kana=0;let mut han=0;let mut alphabet=0;
    for c in text.chars().take(1024) {
        match c {
            '\u{3040}'..='\u{30ff}' => kana+=1,
            '\u{3400}'..='\u{9fff}'=>han+=1,
            _ if c.is_alphabetic()=>alphabet+=1,
            _=>()
        }
    }
    if kana>0 && kana*3+han>alphabet {return "ja".into();}
    if han>alphabet && !language_hint.starts_with("ja"){return "zh".into();}
    if let Some(tag)=rebook_publication::TextLanguage::from_bcp47(language_hint).tag(){
        return tag.split('-').next().unwrap().to_owned();
    }
    language_hint
        .split(['-', '_'])
        .next()
        .map(str::trim)
        .filter(|language| !language.is_empty())
        .unwrap_or("en")
        .to_ascii_lowercase()
}

/// Stable current position exposed to the application shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReaderLocation {
    pub section_index: usize,
    pub segment_index: usize,
    pub segment_count: usize,
    pub page_index: usize,
    pub page_count: usize,
}

/// Resolved random-access destination in the current pagination generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReaderPosition {
    pub section_index: usize,
    pub segment_index: usize,
    pub page_index: usize,
}

/// A pointer-resolved text position tied to the current pagination generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderTextHit {
    position: ReaderPosition,
    region_index: usize,
    byte_index: usize,
    cluster_start: usize,
    cluster_end: usize,
}

impl ReaderTextHit {
    pub fn ordering_key(&self) -> (usize,usize,usize,usize,usize) {
        (self.position.section_index,self.position.segment_index,self.position.page_index,self.region_index,self.byte_index)
    }
}

/// Page-coordinate rectangle used to paint a native selection and anchor its
/// floating action toolbar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReaderSelectionRect {
    pub position: ReaderPosition,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Durable source ranges plus transient geometry for the active native text
/// selection. Each range belongs to one source-backed text block.
#[derive(Debug, Clone, PartialEq)]
pub struct ReaderSelection {
    pub ranges: Vec<SourceRange>,
    pub text: String,
    pub rects: Vec<ReaderSelectionRect>,
}

/// Display raster resolved from a point in the visible reader spread.
/// `origin` permits loading full resolution pixels for preview/copy on demand.
#[derive(Clone)]
pub struct ReaderImage {
    /// Authored identity distinguishes repeated uses of the same image resource.
    pub source: Option<SourceRange>,
    pub origin: Option<rebook_layout::RasterOrigin>,
    pub formula: Option<rebook_publication::MathSource>,
    pub position: ReaderPosition,
    /// Left edge in the coordinate space used for the image query.
    pub x: f32,
    /// Top edge in the coordinate space used for the image query.
    pub y: f32,
    pub display_width: f32,
    pub display_height: f32,
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<[u8]>,
}

/// One source-backed text fragment retained on a logical page in the current
/// visible spread. The source range remains stable while `position` identifies
/// the page that supplied the visible quote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderVisibleTextFragment {
    pub position: ReaderPosition,
    pub range: SourceRange,
    pub text: String,
}

/// One visual reader surface assembled from adjacent logical pages. In double
/// mode the secondary page may come from the next layout segment or authored
/// spine section.
pub struct ReaderSpread {
    pub primary: Arc<PageDisplayList>,
    pub secondary: Option<Arc<PageDisplayList>>,
    pub primary_offset_x: f32,
    pub secondary_offset_x: f32,
}

impl ReaderSpread {
    fn contains_selected_text(&self, ranges: &[SourceRange]) -> bool {
        let contains = |anchor: &SourceAnchor| {
            self.primary.contains_source_anchor(anchor)
                || self.secondary.as_ref().is_some_and(|page| page.contains_source_anchor(anchor))
        };
        ranges.iter().all(|range| {
            let mut last = range.end.clone();
            last.text_offset = last.text_offset.saturating_sub(1);
            contains(&range.start) && contains(&last)
        })
    }
}

/// One compiled logical page in the active authored section.
#[derive(Clone)]
pub struct ReaderSectionPage {
    pub position: ReaderPosition,
    pub page: Arc<PageDisplayList>,
    /// Whether this page only reserves fixed-page geometry and still needs its
    /// real raster/display list to be materialized near the viewport.
    pub placeholder: bool,
    /// Optional top crop in logical page coordinates for semantic reading views.
    pub visible_top: Option<f32>,
    /// Optional bottom crop in logical page coordinates for semantic reading views.
    pub visible_bottom: Option<f32>,
}

/// Position inside the semantic table-of-contents units of the current view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadingUnitLocation {
    pub index: usize,
    pub count: usize,
}

/// Flattened, presentation-ready table-of-contents item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocViewItem {
    pub id: String,
    pub label: String,
    pub target: Option<PublicationUrl>,
    pub depth: usize,
    pub ancestors: Vec<String>,
    pub has_children: bool,
}

/// Source metadata resolved without pagination or changing the reader position.
#[derive(Debug, Clone)]
pub struct ReaderSourceContext {
    pub section_index: usize,
    pub node_order: Option<usize>,
    pub toc: Option<TocViewItem>,
}

/// Complete reader state after a command has been applied.
#[derive(Debug, Clone, PartialEq)]
pub struct ReaderSnapshot {
    pub location: ReaderLocation,
    pub total_progression: f64,
    pub active_toc_id: Option<String>,
    pub active_toc_path: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationOutcome {
    Moved,
    Boundary,
}

/// Navigation always returns the resulting state, including at book boundaries.
#[derive(Debug, Clone, PartialEq)]
pub struct NavigationResult {
    pub outcome: NavigationOutcome,
    pub snapshot: ReaderSnapshot,
}

/// Result of an interactive navigation attempt. A pending result means the
/// destination is being prepared by the background pagination worker and the
/// caller should retry without blocking its event loop.
#[derive(Debug, Clone, PartialEq)]
pub enum NavigationAttempt {
    Ready(NavigationResult),
    Pending,
}

enum PositionAttempt {
    Ready(Option<ReaderPosition>),
    Pending,
}

struct CachedSegment {
    layout: Arc<SegmentLayout>,
    continuous_unit: Option<Arc<ContinuousReadingUnit>>,
}

impl std::ops::Deref for CachedSegment {
    type Target = SegmentLayout;

    fn deref(&self) -> &Self::Target {
        &self.layout
    }
}

struct SegmentLayout {
    section: Arc<PreparedSection>,
    pages: Vec<Arc<PageDisplayList>>,
    anchor_pages: HashMap<String, usize>,
    visible_pages: usize,
    continuation_offset_x: f32,
}

struct ReadingUnitPart {
    section_index: usize,
    unit_index: usize,
    section: Arc<PreparedSection>,
}

struct ContinuousReadingUnit {
    parts: Vec<ReadingUnitPart>,
    layouts: Vec<(SegmentKey, Arc<SegmentLayout>)>,
}

struct PreparedSection {
    estimated_bytes: usize,
    fragments: Vec<ContentFragment>,
    segments: Vec<LayoutSegment>,
    anchor_segments: HashMap<String, usize>,
    reading_units: Vec<ReadingUnit>,
    source_fragments: HashMap<String, Vec<(Range<u64>, usize)>>,
    source_order: HashMap<String, usize>,
    toc_targets: HashMap<String, toc_navigation::Target>,
}

impl PreparedSection {
    fn fragment_for_source(&self, anchor: &SourceAnchor) -> Option<usize> {
        self.source_fragments.get(&anchor.node)?.iter().find_map(|(range, fragment)|
            (range.contains(&anchor.text_offset)
                || (range.is_empty() && anchor.text_offset == range.start)).then_some(*fragment))
    }
}

struct ContentFragment {
    blocks: Vec<Block>,
    anchors: Vec<rebook_publication::SectionAnchor>,
}

struct LayoutSegment {
    fragment_range: Range<usize>,
}

struct ReadingUnit {
    fragment_range: Range<usize>,
    start: Option<SourceAnchor>,
}

/// Semantic reading units for fixed-layout publications. A PDF physical page
/// is represented by one spine section, so a TOC leaf unit can span several
/// authored sections without cropping any of those pages.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FixedReadingUnit {
    section_range: Range<usize>,
}

struct SectionRepository {
    source: Arc<dyn BookSource>,
    navigation: Vec<Vec<TocViewItem>>,
    sections: Vec<SectionSlot>,
}

struct SectionSlot {
    state: Mutex<SectionSlotState>,
    ready: Condvar,
}

enum SectionSlotState {
    Empty,
    Loading,
    Ready(Weak<PreparedSection>),
}

impl SectionRepository {
    fn new(source: Arc<dyn BookSource>) -> Self {
        let section_count = source.book().sections.len();
        let mut paths = HashMap::new();
        for (i, section) in source.book().sections.iter().enumerate() {
            paths.entry(section.href.path()).or_insert(i);
        }
        let mut navigation = vec![Vec::new(); section_count];
        for row in flatten_toc(&source.book().table_of_contents) {
            if let Some(&i) = row.target.as_ref().and_then(|t| paths.get(t.path())) { navigation[i].push(row); }
        }
        Self {
            source,
            navigation,
            sections: (0..section_count)
                .map(|_| SectionSlot {
                    state: Mutex::new(SectionSlotState::Empty),
                    ready: Condvar::new(),
                })
                .collect(),
        }
    }

    fn get(&self, index: usize) -> Option<Arc<PreparedSection>> {
        let slot = self.sections.get(index)?;
        let state = slot.state.lock().ok()?;
        match &*state {
            SectionSlotState::Ready(section) => section.upgrade(),
            SectionSlotState::Empty | SectionSlotState::Loading => None,
        }
    }

    fn load(&self, index: usize) -> Result<Arc<PreparedSection>, ReaderError> {
        let slot = self
            .sections
            .get(index)
            .ok_or(ReaderError::SectionOutOfBounds(index))?;
        loop {
            let mut state = slot
                .state
                .lock()
                .map_err(|_| ReaderError::SectionRepositoryPoisoned)?;
            match &*state {
                SectionSlotState::Ready(section) => {
                    if let Some(section) = section.upgrade() {
                        return Ok(section);
                    }
                    *state = SectionSlotState::Loading;
                }
                SectionSlotState::Empty => *state = SectionSlotState::Loading,
                SectionSlotState::Loading => {
                    drop(
                        slot.ready
                            .wait(state)
                            .map_err(|_| ReaderError::SectionRepositoryPoisoned)?,
                    );
                    continue;
                }
            }
            drop(state);

            let parsed = {
                let _timing =
                    rebook_layout::timing::stage(rebook_layout::timing::TimingStage::SectionParse);
                self.source.parse_section(index).and_then(|mut section| {
                    let navigation = toc_navigation::prepare(self.source.as_ref(), index, &self.navigation[index], &mut section)?;
                    let mut prepared = prepare_section(section, &navigation.layout, &navigation.reading);
                    if self.source.book().sections[index].is_fixed_canvas() {
                        // Named anchors are destinations on the same physical page.
                        prepared.reading_units.truncate(1);
                        if let Some(unit) = prepared.reading_units.first_mut() {
                            unit.fragment_range = 0..prepared.fragments.len();
                        }
                        prepared.segments.truncate(1);
                        prepared.segments[0].fragment_range = 0..prepared.fragments.len();
                        for segment in prepared.anchor_segments.values_mut() { *segment = 0; }
                    }
                    prepared.estimated_bytes += navigation.targets.iter().map(|(id,t)| id.len() + t.href.to_string().len() + std::mem::size_of::<toc_navigation::Target>()).sum::<usize>();
                    prepared.toc_targets = navigation.targets;
                    Ok(prepared)
                })
            };
            let mut state = slot
                .state
                .lock()
                .map_err(|_| ReaderError::SectionRepositoryPoisoned)?;
            match parsed {
                Ok(section) => {
                    let section = Arc::new(section);
                    *state = SectionSlotState::Ready(Arc::downgrade(&section));
                    slot.ready.notify_all();
                    return Ok(section);
                }
                Err(error) => {
                    *state = SectionSlotState::Empty;
                    slot.ready.notify_all();
                    return Err(error.into());
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SegmentKey {
    section_index: usize,
    segment_index: usize,
}

struct PrefetchRequest {
    key: SegmentKey,
    page_text_start: Option<PageTextStart>,
    viewport: LayoutViewport,
    style: ReaderStyle,
    generation: u64,
}

struct PrefetchResult {
    key: SegmentKey,
    generation: u64,
    segment: Result<Arc<CachedSegment>, ReaderError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PrefetchKey {
    generation: u64,
    segment: SegmentKey,
}

type PrefetchWake = std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>;

struct PrefetchWorker {
    wake: Arc<PrefetchWake>,
    requests: Option<Sender<PrefetchRequest>>,
    results: Mutex<Receiver<PrefetchResult>>,
    active_generation: Arc<AtomicU64>,
    active_request: Arc<Mutex<Option<PrefetchKey>>>,
    cancelled: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl PrefetchWorker {
    fn spawn(
        source: Arc<dyn BookSource>,
        repository: Arc<SectionRepository>,
        fonts: Arc<[ReaderFontBlob]>,
        raster_generation: u64,
        deferred_images: bool,
    ) -> Result<Self, ReaderError> {
        let (request_sender, request_receiver) = mpsc::channel::<PrefetchRequest>();
        let (result_sender, result_receiver) = mpsc::channel::<PrefetchResult>();
        let active_generation = Arc::new(AtomicU64::new(0));
        let active_request = Arc::new(Mutex::new(None));
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_generation = Arc::clone(&active_generation);
        let worker_active_request = Arc::clone(&active_request);
        let worker_cancelled = Arc::clone(&cancelled);
        let wake = Arc::new(PrefetchWake::new());
        let worker_wake = Arc::clone(&wake);
        let handle = thread::Builder::new()
            .name("rebook-prefetch".into())
            .spawn(move || {
                let mut layout_engine = LayoutEngine::with_fonts(fonts.iter().cloned());
                layout_engine.set_raster_cache_generation(raster_generation);
                layout_engine.set_deferred_images(deferred_images);
                let display_compiler = DisplayListCompiler;
                while let Ok(request) = request_receiver.recv() {
                    if worker_cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    if worker_generation.load(Ordering::Acquire) != request.generation {
                        continue;
                    }
                    let request_key = PrefetchKey {
                        generation: request.generation,
                        segment: request.key,
                    };
                    if let Ok(mut active) = worker_active_request.lock() {
                        *active = Some(request_key);
                    }
                    layout_engine.set_page_text_start(request.page_text_start);
                    let segment = repository
                        .load(request.key.section_index)
                        .and_then(|section| {
                            if worker_cancelled.load(Ordering::Acquire)
                                || worker_generation.load(Ordering::Acquire) != request.generation
                            {
                                return Err(ReaderError::PrefetchWorkerStopped);
                            }
                            compile_segment(
                                repository.as_ref(),
                                source.as_ref(),
                                section,
                                request.key,
                                request.viewport,
                                &request.style,
                                &mut layout_engine,
                                &display_compiler,
                            )
                            .map(Arc::new)
                        });
                    if let Ok(mut active) = worker_active_request.lock()
                        && *active == Some(request_key)
                    {
                        *active = None;
                    }
                    if worker_cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    if worker_generation.load(Ordering::Acquire) != request.generation {
                        continue;
                    }
                    if result_sender
                        .send(PrefetchResult {
                            key: request.key,
                            generation: request.generation,
                            segment,
                        })
                        .is_err()
                    {
                        break;
                    }
                    if let Some(notify) = worker_wake.get() {
                        notify();
                    }
                }
            })
            .map_err(ReaderError::PrefetchWorkerStart)?;
        Ok(Self {
            wake,
            requests: Some(request_sender),
            results: Mutex::new(result_receiver),
            active_generation,
            active_request,
            cancelled,
            handle: Some(handle),
        })
    }

    fn generation(&self) -> u64 {
        self.active_generation.load(Ordering::Acquire)
    }

    fn invalidate(&self) -> u64 {
        self.active_generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn active_key(&self) -> Option<PrefetchKey> {
        self.active_request.lock().ok().and_then(|active| *active)
    }

    fn send(&self, request: PrefetchRequest) -> Result<(), ReaderError> {
        self.requests
            .as_ref()
            .ok_or(ReaderError::PrefetchWorkerStopped)?
            .send(request)
            .map_err(|_| ReaderError::PrefetchWorkerStopped)
    }

    fn recv(&self) -> Result<PrefetchResult, ReaderError> {
        self.results
            .lock()
            .map_err(|_| ReaderError::PrefetchWorkerStopped)?
            .recv()
            .map_err(|_| ReaderError::PrefetchWorkerStopped)
    }

    fn try_recv(&self) -> Result<PrefetchResult, TryRecvError> {
        self.results
            .lock()
            .map_or(Err(TryRecvError::Disconnected), |results| {
                results.try_recv()
            })
    }
}

impl Drop for PrefetchWorker {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.requests.take();
        // A reader refresh/drop runs on the UI thread. The worker owns all its
        // inputs; let an in-progress compile finish and observe cancellation
        // without synchronously waiting for it here.
        self.handle.take();
    }
}

struct TocIndex {
    items_by_section: Vec<Vec<usize>>,
    preceding_section_by_section: Vec<Option<usize>>,
}

impl TocIndex {
    fn new(
        items: &[TocViewItem],
        section_indices_by_path: &HashMap<String, usize>,
        section_count: usize,
    ) -> Self {
        let mut items_by_section = vec![Vec::new(); section_count];
        for (item_index, item) in items.iter().enumerate() {
            let Some(section_index) = item
                .target
                .as_ref()
                .and_then(|target| section_indices_by_path.get(target.path()))
                .copied()
            else {
                continue;
            };
            items_by_section[section_index].push(item_index);
        }

        let mut preceding_section_by_section = Vec::with_capacity(section_count);
        let mut preceding_section = None;
        for (section_index, section_items) in items_by_section.iter().enumerate() {
            preceding_section_by_section.push(preceding_section);
            if !section_items.is_empty() {
                preceding_section = Some(section_index);
            }
        }

        Self {
            items_by_section,
            preceding_section_by_section,
        }
    }
}

/// Single-owner reader orchestration. The parser and renderer communicate only
/// through the publication and layout IR crates.
pub struct ReaderSession {
    source: Arc<dyn BookSource>,
    repository: Arc<SectionRepository>,
    fonts: Arc<[ReaderFontBlob]>,
    layout_engine: LayoutEngine,
    display_compiler: DisplayListCompiler,
    viewport: LayoutViewport,
    style: ReaderStyle,
    toc_items: Arc<[TocViewItem]>,
    toc_index: TocIndex,
    section_indices_by_path: HashMap<String, usize>,
    hidden_sections: HashSet<usize>,
    cache_capacity: usize,
    cache_policy: ReaderCachePolicy,
    cache: HashMap<SegmentKey, Arc<CachedSegment>>,
    lru: VecDeque<SegmentKey>,
    prefetch_worker: PrefetchWorker,
    prefetch_inflight: HashSet<PrefetchKey>,
    prefetch_failures: HashMap<SegmentKey, ReaderError>,
    current_section: usize,
    current_segment: usize,
    current_page: usize,
    current_reading_unit: usize,
    fixed_reading_units: Option<Vec<FixedReadingUnit>>,
}

#[derive(Default, Clone, Copy)]
pub struct ReaderCacheStats {
    pub layout_bytes: usize,
    pub raster_bytes: usize,
    pub pinned_bytes: usize,
    pub segments: usize,
}

/// Constructed on a worker, never during a UI frame. A fixed PDF page can
/// swap these registrations without changing its original pixels or geometry.
pub struct PreparedReaderFonts {
    engine: LayoutEngine,
    fonts: Arc<[ReaderFontBlob]>,
}

impl PreparedReaderFonts {
    pub fn new(fonts: Arc<[ReaderFontBlob]>) -> Self {
        let engine = LayoutEngine::with_fonts(fonts.iter().cloned());
        Self { engine, fonts }
    }

    fn inherit_layout_options(&mut self, engine: &LayoutEngine) {
        self.engine.set_raster_cache_generation(engine.raster_cache_generation());
        self.engine.set_deferred_images(engine.deferred_images());
    }
}

pub struct ReaderRefreshRequest {
    page_text_start: Option<PageTextStart>,
    source: Arc<dyn BookSource>,
    fonts: Arc<[ReaderFontBlob]>,
    viewport: LayoutViewport,
    style: ReaderStyle,
    locator: LocatorV1,
    raster_generation: u64,
    deferred_images: bool,
    cache_policy: ReaderCachePolicy,
}

impl ReaderRefreshRequest {
    pub fn with_page_text_start(mut self, start: PageTextStart) -> Self {
        self.page_text_start = Some(start);
        self
    }

    pub fn prepare(self) -> Result<ReaderSession, ReaderError> {
        let mut reader = ReaderSession::new_unpositioned(
            self.source,
            self.viewport,
            self.style,
            self.fonts,
            Some(self.raster_generation),
            self.deferred_images,
        )?;
        reader.set_cache_policy(self.cache_policy);
        reader.layout_engine.set_page_text_start(self.page_text_start);
        reader.restore_locator(&self.locator)?;
        reader.cache_capacity = usize::MAX;
        // Scroll/focus mode must not compile additional pages on the UI thread
        // immediately after the refreshed current page is adopted.
        reader.current_reading_unit_pages()?;
        reader.cache_capacity = reader
            .cache
            .len()
            .saturating_add(DEFAULT_SEGMENT_CACHE_CAPACITY);
        Ok(reader)
    }
}

impl ReaderSession {
    pub fn original_image(
        &self,
        origin: &rebook_layout::RasterOrigin,
    ) -> Result<rebook_layout::RasterImage, ReaderError> {
        Ok(rebook_layout::load_original_raster(
            self.source.as_ref(),
            &origin.href,
        )?)
    }
    pub fn prepare_refresh_request(&self, source: Option<SourceRange>) -> ReaderRefreshRequest {
        let mut locator = self.current_locator();
        if let Some(source) = source {
            if let Some(section) = self
                .source
                .book()
                .sections
                .iter()
                .find(|section| section.id == source.start.spine)
            {
                locator.href = section.href.clone();
            }
            locator.source = Some(source);
        }
        ReaderRefreshRequest {
            page_text_start: None,
            source: self.source.clone(),
            fonts: self.fonts.clone(),
            viewport: self.viewport,
            style: self.style.clone(),
            locator,
            raster_generation: self.layout_engine.raster_cache_generation(),
            deferred_images: self.layout_engine.deferred_images(),
            cache_policy: self.cache_policy,
        }
    }

    /// Prepare a viewport change without compiling or waiting on the UI thread.
    pub fn prepare_resize_request(
        &self,
        viewport: LayoutViewport,
        source: Option<SourceRange>,
    ) -> ReaderRefreshRequest {
        let mut request = self.prepare_refresh_request(source);
        if viewport == self.viewport {
            request.page_text_start = self.layout_engine.page_text_start().cloned();
        }
        request.viewport = viewport;
        request
    }

    pub fn paginated_text_start(&self) -> Option<PageTextStart> {
        if self.book().metadata.layout == RenditionLayout::PrePaginated {
            return None;
        }
        self.current_page().leading_text_start(self.layout_engine.page_text_start())
    }

    /// Restore only within already-compiled pages; never start foreground work.
    pub fn restore_cached_anchor(&mut self, anchor: &SourceAnchor) -> bool {
        let mut cached = self.cache.iter().collect::<Vec<_>>();
        cached.sort_by_key(|(key, _)| (key.section_index, key.segment_index));
        let exact = cached.iter().find_map(|(key, segment)| {
            segment
                .pages
                .iter()
                .position(|page| page.contains_source_anchor(anchor))
                .map(|page| (**key, page))
        });
        let target = exact.or_else(|| {
            let mut ranges = vec![SourceRange {
                start: anchor.clone(),
                end: anchor.clone(),
            }];
            for (_, segment) in &cached {
                for block in segment
                    .section
                    .fragments
                    .iter()
                    .flat_map(|fragment| &fragment.blocks)
                {
                    if block_source(block).is_some_and(|source| {
                        source.start.spine == anchor.spine && source.start.node == anchor.node
                    }) {
                        append_block_geometry_sources(block, &mut ranges);
                    }
                }
            }
            cached.iter().find_map(|(key, segment)| {
                segment
                    .pages
                    .iter()
                    .position(|page| page.source_content_bounds(&ranges).is_some())
                    .map(|page| (**key, page))
            })
        });
        let Some((key, page)) = target else {
            return false;
        };
        self.current_section = key.section_index;
        self.current_segment = key.segment_index;
        self.current_page = page;
        self.sync_reading_unit_to_position();
        true
    }
    /// Opens the first section and compiles its pages once.
    pub fn open(
        source: Arc<dyn BookSource>,
        viewport: LayoutViewport,
        style: ReaderStyle,
    ) -> Result<Self, ReaderError> {
        Self::open_with_fonts(source, viewport, style, Arc::default())
    }

    /// Opens a reader with application-provided fonts registered in both the
    /// foreground and background pagination engines.
    pub fn open_with_fonts(
        source: Arc<dyn BookSource>,
        viewport: LayoutViewport,
        style: ReaderStyle,
        fonts: Arc<[ReaderFontBlob]>,
    ) -> Result<Self, ReaderError> {
        let mut session = Self::new_unpositioned(source, viewport, style, fonts, None, false)?;
        session.ensure_segment(session.current_key())?;
        Ok(session)
    }

    /// Opens directly at a durable locator without first compiling the first
    /// section. This avoids duplicate parsing and pagination when resuming a
    /// book away from its beginning.
    pub fn open_with_fonts_at_locator(
        source: Arc<dyn BookSource>,
        viewport: LayoutViewport,
        style: ReaderStyle,
        fonts: Arc<[ReaderFontBlob]>,
        locator: &LocatorV1,
    ) -> Result<Self, ReaderError> {
        let mut session = Self::new_unpositioned(source, viewport, style, fonts, None, false)?;
        session.restore_locator(locator)?;
        Ok(session)
    }

    /// Read interactively with pixel-free image placements. Eager entry points
    /// remain available for complete rendering and exports.
    pub fn open_deferred_with_fonts(
        source: Arc<dyn BookSource>,
        viewport: LayoutViewport,
        style: ReaderStyle,
        fonts: Arc<[ReaderFontBlob]>,
        locator: Option<&LocatorV1>,
    ) -> Result<Self, ReaderError> {
        let mut session = Self::new_unpositioned(source, viewport, style, fonts, None, true)?;
        if let Some(locator) = locator {
            session.restore_locator(locator)?;
        } else {
            session.ensure_segment(session.current_key())?;
        }
        Ok(session)
    }

    fn new_unpositioned(
        source: Arc<dyn BookSource>,
        viewport: LayoutViewport,
        mut style: ReaderStyle,
        fonts: Arc<[ReaderFontBlob]>,
        raster_generation: Option<u64>,
        deferred_images: bool,
    ) -> Result<Self, ReaderError> {
        if source.book().sections.is_empty() {
            return Err(ReaderError::EmptyBook);
        }
        if source.book().is_fixed_canvas() {
            style.typesetting.mode = rebook_layout::TypesettingMode::Book;
        }
        style.writing_system = source.book().metadata.writing_system();
        let mut section_indices_by_path = HashMap::with_capacity(source.book().sections.len());
        for (index, section) in source.book().sections.iter().enumerate() {
            section_indices_by_path
                .entry(section.href.path().to_owned())
                .or_insert(index);
        }
        let hidden_sections = hidden_sections_for_style(source.book(), &style);
        let toc_items: Arc<[TocViewItem]> = flatten_reader_toc(
            &source.book().table_of_contents,
            &section_indices_by_path,
            &hidden_sections,
        )
        .into();
        let toc_index = TocIndex::new(
            &toc_items,
            &section_indices_by_path,
            source.book().sections.len(),
        );
        let fixed_reading_units =
            build_fixed_reading_units(source.as_ref(), &toc_items, &section_indices_by_path);
        let repository = Arc::new(SectionRepository::new(Arc::clone(&source)));
        let mut layout_engine = LayoutEngine::with_fonts(fonts.iter().cloned());
        layout_engine.set_deferred_images(deferred_images);
        if let Some(generation) = raster_generation {
            layout_engine.set_raster_cache_generation(generation);
        }
        let mut available_fonts = layout_engine.available_reader_font_families();
        available_fonts.include_downloadable_defaults();
        available_fonts.repair_typography(&mut style.typography);
        let prefetch_worker = PrefetchWorker::spawn(
            Arc::clone(&source),
            Arc::clone(&repository),
            Arc::clone(&fonts),
            layout_engine.raster_cache_generation(),
            deferred_images,
        )?;
        let current_section =
            first_visible_section(source.book().sections.len(), &hidden_sections).unwrap_or(0);
        Ok(Self {
            source,
            repository,
            layout_engine,
            fonts,
            display_compiler: DisplayListCompiler,
            viewport,
            style,
            toc_items,
            toc_index,
            section_indices_by_path,
            hidden_sections,
            cache_capacity: DEFAULT_SEGMENT_CACHE_CAPACITY,
            cache_policy: ReaderCachePolicy::default(),
            cache: HashMap::new(),
            lru: VecDeque::new(),
            prefetch_worker,
            prefetch_inflight: HashSet::new(),
            prefetch_failures: HashMap::new(),
            current_section,
            current_segment: 0,
            current_page: 0,
            current_reading_unit: 0,
            fixed_reading_units,
        })
    }

    pub fn book(&self) -> &Book {
        self.source.book()
    }

    pub fn viewport(&self) -> LayoutViewport {
        self.viewport
    }

    pub fn style(&self) -> ReaderStyle {
        self.style.clone()
    }

    /// Only valid for original PDF pages without rendered replacement text.
    /// Already composed pages remain usable. Future layout and prefetch must
    /// both use the new generation, including after a switch to text reflow.
    pub fn replace_pdf_fonts(
        &mut self,
        mut prepared: PreparedReaderFonts,
        typography: rebook_layout::ReaderTypography,
    ) -> Result<(), ReaderError> {
        prepared.inherit_layout_options(&self.layout_engine);
        let PreparedReaderFonts { engine, fonts } = prepared;
        let worker = PrefetchWorker::spawn(
            self.source.clone(),
            self.repository.clone(),
            fonts.clone(),
            engine.raster_cache_generation(),
            engine.deferred_images(),
        )?;
        self.prefetch_worker = worker;
        self.prefetch_inflight.clear();
        self.prefetch_failures.clear();
        self.fonts = fonts;
        self.layout_engine = engine;
        self.style.typography = typography;
        Ok(())
    }

    pub fn font_snapshot(&self) -> Arc<[ReaderFontBlob]> {
        self.fonts.clone()
    }

    pub fn render_formula(
        &self, source: &rebook_publication::MathSource, size: f32, color: &str,
    ) -> Result<rebook_layout::MathResult, String> {
        self.layout_engine.render_formula(source, size, color, &self.style.typography)
    }

    pub fn available_font_families(&mut self) -> Vec<String> {
        self.layout_engine.available_font_families()
    }

    /// Compare immutable registrations without doing discovery or reading files.
    pub fn uses_fonts(&self, fonts: &[ReaderFontBlob]) -> bool {
        self.fonts.len() == fonts.len()
            && self.fonts.iter().zip(fonts).all(|(a, b)| a.id() == b.id())
    }

    pub fn toc_items(&self) -> &[TocViewItem] {
        &self.toc_items
    }

    pub fn section_count(&self) -> usize {
        self.source.book().sections.len()
    }

    fn next_visible_section(&self, section_index: usize) -> Option<usize> {
        (section_index + 1..self.section_count())
            .find(|index| !self.hidden_sections.contains(index))
    }

    fn previous_visible_section(&self, section_index: usize) -> Option<usize> {
        (0..section_index)
            .rev()
            .find(|index| !self.hidden_sections.contains(index))
    }

    fn nearest_visible_section(&self, section_index: usize) -> Option<usize> {
        if section_index < self.section_count() && !self.hidden_sections.contains(&section_index) {
            return Some(section_index);
        }
        self.next_visible_section(section_index)
            .or_else(|| self.previous_visible_section(section_index))
    }

    fn rebuild_toc_index(&mut self) {
        let toc_items: Arc<[TocViewItem]> = flatten_reader_toc(
            &self.source.book().table_of_contents,
            &self.section_indices_by_path,
            &self.hidden_sections,
        )
        .into();
        self.toc_index = TocIndex::new(
            &toc_items,
            &self.section_indices_by_path,
            self.source.book().sections.len(),
        );
        self.fixed_reading_units = build_fixed_reading_units(
            self.source.as_ref(),
            &toc_items,
            &self.section_indices_by_path,
        );
        self.toc_items = toc_items;
    }

    pub fn location(&self) -> ReaderLocation {
        let segment_count = self.current_section_data().segments.len();
        ReaderLocation {
            section_index: self.current_section,
            segment_index: self.current_segment,
            segment_count,
            page_index: self.current_page,
            page_count: self.current_page_count(),
        }
    }

    pub fn snapshot(&self) -> ReaderSnapshot {
        let location = self.location();
        let active_toc = self.current_page().leading_source_range().as_ref()
            .and_then(|range|self.active_toc_at_source(&range.start))
            .or_else(|| active_toc_item_for_location_by_item(
                &self.toc_items,
                &self.toc_index.items_by_section[location.section_index],
                self.toc_index.preceding_section_by_section[location.section_index]
                    .map_or(&[],|section|self.toc_index.items_by_section[section].as_slice()),
                location.section_index,location.segment_index,location.page_index,
                |item|self.toc_position(item),
            ));
        let (active_toc_id, active_toc_path) = active_toc.map_or_else(
            || (None, Vec::new()),
            |item| {
                let mut path = item.ancestors.clone();
                if item.has_children {
                    path.push(item.id.clone());
                }
                (Some(item.id.clone()), path)
            },
        );
        ReaderSnapshot {
            location,
            total_progression: total_progression(location, self.source.book().sections.len()),
            active_toc_id,
            active_toc_path,
        }
    }

    /// Captures a durable, versioned locator for the first visible content.
    #[allow(clippy::cast_precision_loss)]
    pub fn current_locator(&self) -> LocatorV1 {
        let location = self.location();
        let segment_count = location.segment_count.max(1);
        let page_progression = if location.page_count <= 1 {
            0.0
        } else {
            location.page_index as f64 / (location.page_count - 1) as f64
        };
        let progression = (location.segment_index as f64 + page_progression) / segment_count as f64;
        let section = &self.source.book().sections[location.section_index];
        LocatorV1 {
            version: LocatorV1::VERSION,
            publication_id: self.source.book().id.clone(),
            href: section.href.clone(),
            progression: Some(progression.clamp(0.0, 1.0)),
            total_progression: Some(self.snapshot().total_progression),
            position: None,
            source: self.current_page().leading_source_range(),
            partial_cfi: None,
            text: None,
        }
    }

    /// Restores a durable locator, preferring source anchors over layout-relative
    /// progression so typography and viewport changes do not move the reader.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    pub fn restore_locator(
        &mut self,
        locator: &LocatorV1,
    ) -> Result<NavigationResult, ReaderError> {
        locator.validate()?;
        if locator.publication_id != self.source.book().id {
            return Err(ReaderError::NavigationTargetNotFound(
                locator.publication_id.to_string(),
            ));
        }
        if let Some(source) = &locator.source
            && let Ok(result) = self.go_to_source(&source.start)
        {
            return Ok(result);
        }

        if locator.source.is_none()
            && locator.progression.is_none()
            && locator.href.fragment().is_some()
        {
            return self.go_to_href(&locator.href);
        }
        let (requested_section, mut progression) =
            if let Some(index) = self.section_index_for_href(&locator.href) {
                (index, locator.progression.unwrap_or(0.0))
            } else if let Some(total) = locator.total_progression {
                let section_count = self.source.book().sections.len();
                let scaled = total.clamp(0.0, 1.0) * section_count as f64;
                let index = (scaled.floor() as usize).min(section_count.saturating_sub(1));
                (index, if total >= 1.0 { 1.0 } else { scaled.fract() })
            } else {
                return self.go_to_href(&locator.href);
            };
        let section_index = self
            .nearest_visible_section(requested_section)
            .ok_or(ReaderError::EmptyBook)?;
        if section_index != requested_section {
            progression = 0.0;
        }
        let section = self.repository.load(section_index)?;
        let segment_count = section.segments.len().max(1);
        let scaled = progression.clamp(0.0, 1.0) * segment_count as f64;
        let segment_index = if progression >= 1.0 {
            segment_count - 1
        } else {
            (scaled.floor() as usize).min(segment_count - 1)
        };
        let key = SegmentKey {
            section_index,
            segment_index,
        };
        self.ensure_segment(key)?;
        let page_count = self
            .cache
            .get(&key)
            .map_or(1, |segment| segment.pages.len().max(1));
        let within_segment = if progression >= 1.0 {
            1.0
        } else {
            scaled.fract()
        };
        let page_index = if page_count <= 1 {
            0
        } else {
            (within_segment * (page_count - 1) as f64).round() as usize
        };
        self.install_position(ReaderPosition {
            section_index,
            segment_index,
            page_index,
        });
        Ok(self.moved())
    }

    /// Returns the compiled display list for the current page.
    ///
    /// # Panics
    ///
    /// Panics if the reader's internal invariant is broken and the current
    /// section or page is missing from the cache.
    /// Retain the immutable current display list while a mobile scroll window advances.
    pub fn current_page_arc(&self) -> Arc<PageDisplayList> {
        self.cache.get(&self.current_key()).expect("current segment remains cached").pages[self.current_page].clone()
    }

    pub fn current_page(&self) -> &PageDisplayList {
        self.cache
            .get(&self.current_key())
            .expect("current layout segment must remain cached")
            .pages[self.current_page]
            .as_ref()
    }

    /// Returns the logical pages visible in the current reader viewport.
    /// Adjacent content is resolved across layout-segment and spine-section
    /// boundaries so those implementation boundaries never create a blank
    /// right page.
    pub fn current_spread(&mut self) -> Result<ReaderSpread, ReaderError> {
        self.poll_prefetch()?;
        let position = self.current_position();
        let (primary, visible_pages, secondary_offset_x) = self
            .cache
            .get(&self.current_key())
            .and_then(|segment| {
                segment.pages.get(self.current_page).map(|page| {
                    (
                        Arc::clone(page),
                        segment.visible_pages,
                        segment.continuation_offset_x,
                    )
                })
            })
            .ok_or(ReaderError::PageOutOfBounds(position))?;
        let secondary = if self.spread_count(position, visible_pages) > 1 {
            self.next_position(position)?
                .map(|position| self.page_at(position))
                .transpose()?
        } else {
            None
        };
        let item = &self.book().sections[position.section_index];
        let rtl = item.fixed_property(rebook_publication::FIXED_CANVAS_RTL);
        let compact = self.style.column_gap == 0.0;
        let (primary_offset_x, secondary_offset_x) = match secondary.as_deref() {
            Some(left) if rtl => {
                let (l, r) =
                    resolve_spread_offsets(left, Some(&primary), secondary_offset_x, compact);
                (r, l)
            }
            None if visible_pages > 1 && item.is_fixed_canvas() => {
                let right = item.fixed_property(rebook_publication::FIXED_CANVAS_RIGHT);
                let left = item.fixed_property(rebook_publication::FIXED_CANVAS_LEFT);
                let x = if item.fixed_property(rebook_publication::FIXED_CANVAS_CENTER) || left {
                    0.0
                } else if right {
                    secondary_offset_x
                } else {
                    secondary_offset_x * 0.5
                };
                (x, secondary_offset_x)
            }
            other => resolve_spread_offsets(&primary, other, secondary_offset_x, compact),
        };
        Ok(ReaderSpread {
            primary,
            secondary,
            primary_offset_x,
            secondary_offset_x,
        })
    }

    /// Positions a prepared paginated view to keep the selected source visible.
    /// This can compile adjacent segments and should run on the layout worker.
    pub fn reveal_selected_text(&mut self, ranges: &[SourceRange]) -> Result<(), ReaderError> {
        let Some(first) = ranges.first() else {
            return Ok(());
        };
        if self.current_spread()?.contains_selected_text(ranges) {
            return Ok(());
        }
        let original = self.current_position();
        let Ok(target) = self.position_for_source_anchor(&first.start) else {
            return Ok(());
        };
        // If the selection is ahead, first try showing its start on the right
        // page. Otherwise start with the selected text to leave room for its end.
        if self.style.spread == rebook_layout::SpreadMode::Double
            && target > original
            && let Some(previous) = self.previous_position(target)?
            && previous > original
        {
            self.install_position(previous);
            if self.current_spread()?.contains_selected_text(ranges) {
                self.sync_reading_unit_to_position();
                return Ok(());
            }
        }
        self.install_position(target);
        self.sync_reading_unit_to_position();
        self.current_spread()?;
        Ok(())
    }

    /// Compiles and returns every logical page in the active authored section.
    /// Pages are retained by the returned `Arc`s even when the segment LRU later
    /// evicts their owning compiled segment.
    pub fn current_section_pages(&mut self) -> Result<Vec<ReaderSectionPage>, ReaderError> {
        self.section_pages(self.current_section)
    }

    /// A chapter's own prelude may continue in unlisted spine files before its
    /// first child. Only an unambiguous parent-only TOC file owns such a range;
    /// any following TOC target (including a fragment target) ends it.
    fn chapter_prelude_sections(&self, section_index: usize) -> Range<usize> {
        let own = section_index..section_index + 1;
        if self.fixed_reading_units.is_some() || self.hidden_sections.contains(&section_index) {
            return own;
        }
        let entries = &self.toc_index.items_by_section[section_index];
        let owner = if entries.is_empty() {
            let Some(owner) = self.toc_index.preceding_section_by_section[section_index] else {
                return own;
            };
            owner
        } else {
            section_index
        };
        let owner_entries = &self.toc_index.items_by_section[owner];
        if owner_entries.len() != 1 || !self.toc_items[owner_entries[0]].has_children {
            return own;
        }
        let sections = &self.source.book().sections;
        if !sections[owner].linear || self.hidden_sections.contains(&owner) {
            return own;
        }
        let mut end = owner + 1;
        while end < sections.len()
            && sections[end].linear
            && !self.hidden_sections.contains(&end)
            && self.toc_index.items_by_section[end].is_empty()
        {
            end += 1;
        }
        if section_index < end { owner..end } else { own }
    }

    /// Physical sections contributing to the current reflowable TOC unit.
    /// Source anchors remain in their original spine, even when the view joins files.
    pub fn current_reading_unit_sections(&self) -> Range<usize> {
        if let Some(unit) = self.current_continuous_unit() {
            return unit.parts.first().unwrap().section_index
                ..unit.parts.last().unwrap().section_index + 1;
        }
        self.chapter_prelude_sections(self.current_section)
    }

    fn current_continuous_unit(&self) -> Option<&Arc<ContinuousReadingUnit>> {
        self.cache
            .get(&self.current_key())?
            .continuous_unit
            .as_ref()
    }

    /// Content from the same prepared snapshot as the active unit's pages.
    /// Copies only its fragments and never reparses the publication source.
    pub fn current_reading_unit_content(&self) -> Result<Vec<(usize, Section)>, ReaderError> {
        self.reading_unit_content(true)
    }

    /// Read a prepared snapshot without waiting for a section worker or parsing.
    /// UI preview routing may defer when the snapshot is not ready yet.
    pub fn cached_reading_unit_content(&self) -> Option<Vec<(usize, Section)>> {
        self.reading_unit_content(false).ok()
    }

    fn reading_unit_content(&self, allow_load: bool) -> Result<Vec<(usize, Section)>, ReaderError> {
        if let Some(unit) = self.current_continuous_unit() {
            return Ok(unit
                .parts
                .iter()
                .map(|part| {
                    let range = part.section.reading_units[part.unit_index]
                        .fragment_range
                        .clone();
                    (
                        part.section_index,
                        self.section_snapshot(part.section_index, &part.section.fragments[range]),
                    )
                })
                .collect());
        }
        let fixed = self
            .fixed_reading_units
            .as_ref()
            .and_then(|units| units.get(self.current_reading_unit));
        let group = fixed.map_or_else(
            || self.current_reading_unit_sections(),
            |unit| unit.section_range.clone(),
        );
        let grouped = group.len() > 1;
        group
            .map(|index| {
                let prepared = if allow_load { self.repository.load(index)? } else {
                    self.repository.get(index).ok_or(ReaderError::SectionOutOfBounds(index))?
                };
                let unit_index = if grouped {
                    0
                } else {
                    self.current_reading_unit
                };
                let range = if fixed.is_some() {
                    0..prepared.fragments.len()
                } else {
                    prepared
                        .reading_units
                        .get(unit_index)
                        .or_else(|| prepared.reading_units.first())
                        .map_or(0..prepared.fragments.len(), |unit| {
                            unit.fragment_range.clone()
                        })
                };
                Ok((
                    index,
                    self.section_snapshot(index, &prepared.fragments[range]),
                ))
            })
            .collect()
    }

    /// Reconstructs a cached section for linked notes without calling the source.
    pub fn cached_section_content(&self, index: usize) -> Option<Section> {
        let prepared = self.repository.get(index)?;
        Some(self.section_snapshot(index, &prepared.fragments))
    }

    fn section_snapshot(&self, index: usize, fragments: &[ContentFragment]) -> Section {
        let descriptor = &self.source.book().sections[index];
        let mut blocks = Vec::new();
        for block in fragments.iter().flat_map(|fragment| &fragment.blocks) {
            append_snapshot_block(&mut blocks, block);
        }
        Section {
            id: descriptor.id.clone(),
            href: descriptor.href.clone(),
            blocks,
            anchors: fragments
                .iter()
                .flat_map(|fragment| fragment.anchors.iter().cloned())
                .collect(),
        }
    }

    /// Returns the pages intersecting the active semantic table-of-contents unit.
    /// The first and last page carry semantic crop bounds so continuous views do
    /// not expose neighboring units that share those physical pages.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "renderer page coordinates are viewport-bounded f32 values stored in kurbo f64"
    )]
    pub fn current_reading_unit_pages(&mut self) -> Result<Vec<ReaderSectionPage>, ReaderError> {
        if let Some(unit) = self.current_continuous_unit() {
            let mut pages = Vec::new();
            for part in &unit.parts {
                let range = part.section.reading_units[part.unit_index]
                    .fragment_range
                    .clone();
                let mut sources = Vec::new();
                for block in part.section.fragments[range]
                    .iter()
                    .flat_map(|fragment| &fragment.blocks)
                {
                    append_block_geometry_sources(block, &mut sources);
                }
                let entries = unit
                    .layouts
                    .iter()
                    .filter(|(key, _)| key.section_index == part.section_index)
                    .flat_map(|(key, layout)| {
                        layout.pages.iter().enumerate().map(|(page_index, page)| {
                            ReaderSectionPage {
                                position: ReaderPosition {
                                    section_index: key.section_index,
                                    segment_index: key.segment_index,
                                    page_index,
                                },
                                page: page.clone(),
                                placeholder: false,
                                visible_top: None,
                                visible_bottom: None,
                            }
                        })
                    })
                    .collect();
                pages.extend(crop_reading_unit_pages(entries, &sources));
            }
            return Ok(pages);
        }
        if let Some(unit) = self
            .fixed_reading_units
            .as_ref()
            .and_then(|units| units.get(self.current_reading_unit))
            .cloned()
        {
            let mut pages = Vec::new();
            for section_index in unit.section_range {
                if section_index == self.current_section {
                    pages.extend(self.section_pages(section_index)?);
                    continue;
                }
                let Some(dimensions) = self.source.fixed_page_dimensions(section_index)? else {
                    pages.extend(self.section_pages(section_index)?);
                    continue;
                };
                if let Some(cached) = self.cached_segment_pages(SegmentKey { section_index, segment_index: 0 }) {
                    pages.extend(cached);
                } else {
                    let layout = self.layout_engine.layout_fixed_page_placeholder(
                        dimensions,
                        self.viewport,
                        &self.style,
                    );
                    pages.extend(layout.pages.iter().enumerate().map(|(page_index, page)| {
                        ReaderSectionPage {
                            position: ReaderPosition {
                                section_index,
                                segment_index: 0,
                                page_index,
                            },
                            page: Arc::new(self.display_compiler.compile(page)),
                            placeholder: true,
                            visible_top: None,
                            visible_bottom: None,
                        }
                    }));
                }
            }
            return Ok(pages);
        }
        let group = self.current_reading_unit_sections();
        if group.len() > 1 {
            let mut pages = Vec::new();
            for section_index in group {
                pages.extend(self.reading_unit_pages_for_section(section_index, 0)?);
            }
            return Ok(pages);
        }
        self.reading_unit_pages_for_section(self.current_section, self.current_reading_unit)
    }

    /// Already-prepared pages in the active semantic unit. Viewport scheduling
    /// must not parse or compile a neighboring segment on the UI thread.
    pub fn cached_reading_unit_pages(&self) -> Vec<ReaderSectionPage> {
        let entries = |key: SegmentKey, layout: &SegmentLayout| {
            layout
                .pages
                .iter()
                .enumerate()
                .map(|(page_index, page)| ReaderSectionPage {
                    position: ReaderPosition {
                        section_index: key.section_index,
                        segment_index: key.segment_index,
                        page_index,
                    },
                    page: page.clone(),
                    placeholder: false,
                    visible_top: None,
                    visible_bottom: None,
                })
                .collect::<Vec<_>>()
        };
        let mut pages = Vec::new();
        if let Some(unit) = self.current_continuous_unit() {
            for part in &unit.parts {
                let mut ranges = Vec::new();
                for block in part.section.fragments[part.section.reading_units[part.unit_index]
                    .fragment_range
                    .clone()]
                .iter()
                .flat_map(|f| &f.blocks)
                {
                    append_block_geometry_sources(block, &mut ranges);
                }
                let section_pages = unit
                    .layouts
                    .iter()
                    .filter(|(key, _)| key.section_index == part.section_index)
                    .flat_map(|(key, layout)| entries(*key, layout))
                    .collect();
                pages.extend(crop_reading_unit_pages(section_pages, &ranges));
            }
            return pages;
        }
        let group = self.current_reading_unit_sections();
        for section_index in group.clone() {
            let mut cached = self
                .cache
                .iter()
                .filter(|(key, _)| key.section_index == section_index)
                .collect::<Vec<_>>();
            cached.sort_by_key(|(key, _)| key.segment_index);
            let Some((_, first)) = cached.first() else {
                continue;
            };
            let unit_index = if group.len() > 1 {
                0
            } else {
                self.current_reading_unit
            };
            let Some(unit) = first.section.reading_units.get(unit_index) else {
                continue;
            };
            let mut ranges = Vec::new();
            for block in first.section.fragments[unit.fragment_range.clone()]
                .iter()
                .flat_map(|f| &f.blocks)
            {
                append_block_geometry_sources(block, &mut ranges);
            }
            let section_pages = cached
                .into_iter()
                .filter(|(key, layout)| {
                    let segment = &layout.section.segments[key.segment_index];
                    segment.fragment_range.start < unit.fragment_range.end
                        && unit.fragment_range.start < segment.fragment_range.end
                })
                .flat_map(|(key, layout)| entries(*key, layout))
                .collect();
            pages.extend(crop_reading_unit_pages(section_pages, &ranges));
        }
        pages
    }

    fn reading_unit_pages_for_section(
        &mut self,
        section_index: usize,
        unit_index: usize,
    ) -> Result<Vec<ReaderSectionPage>, ReaderError> {
        let section = self.repository.load(section_index)?;
        let Some(unit) = section
            .reading_units
            .get(unit_index)
            .or_else(|| section.reading_units.first())
        else {
            return self.section_pages(section_index);
        };
        let mut ranges = Vec::new();
        for block in section.fragments[unit.fragment_range.clone()]
            .iter()
            .flat_map(|fragment| &fragment.blocks)
        {
            append_block_geometry_sources(block, &mut ranges);
        }
        // A reading unit may occupy only a small part of a large spine file.
        // Compile intersecting segments before applying the existing page crops,
        // rather than laying out every sibling unit just to discard its pages.
        let segments = section
            .segments
            .iter()
            .enumerate()
            .filter_map(|(index, segment)| {
                (segment.fragment_range.start < unit.fragment_range.end
                    && unit.fragment_range.start < segment.fragment_range.end)
                    .then_some(index)
            });
        let pages = self.segment_pages(section_index, segments)?;
        Ok(crop_reading_unit_pages(pages, &ranges))
    }

    /// Durable block ranges belonging to the active semantic TOC unit.
    pub fn current_reading_unit_source_ranges(&mut self) -> Result<Vec<SourceRange>, ReaderError> {
        if let Some(unit) = self.current_continuous_unit() {
            return Ok(unit
                .parts
                .iter()
                .flat_map(|part| {
                    let range = part.section.reading_units[part.unit_index]
                        .fragment_range
                        .clone();
                    part.section.fragments[range]
                        .iter()
                        .flat_map(|fragment| &fragment.blocks)
                        .filter_map(block_source)
                        .cloned()
                })
                .collect());
        }
        if let Some(unit) = self
            .fixed_reading_units
            .as_ref()
            .and_then(|units| units.get(self.current_reading_unit))
            .cloned()
        {
            let mut ranges = Vec::new();
            for section_index in unit.section_range {
                let section = self.repository.load(section_index)?;
                ranges.extend(
                    section
                        .fragments
                        .iter()
                        .flat_map(|fragment| &fragment.blocks)
                        .filter_map(block_source)
                        .cloned(),
                );
            }
            return Ok(ranges);
        }
        let group = self.current_reading_unit_sections();
        if group.len() > 1 {
            let mut ranges = Vec::new();
            for section_index in group {
                let section = self.repository.load(section_index)?;
                ranges.extend(
                    section
                        .fragments
                        .iter()
                        .flat_map(|fragment| &fragment.blocks)
                        .filter_map(block_source)
                        .cloned(),
                );
            }
            return Ok(ranges);
        }
        let section = self.repository.load(self.current_section)?;
        let Some(unit) = section
            .reading_units
            .get(self.current_reading_unit)
            .or_else(|| section.reading_units.first())
        else {
            return Ok(Vec::new());
        };
        Ok(section.fragments[unit.fragment_range.clone()]
            .iter()
            .flat_map(|fragment| &fragment.blocks)
            .filter_map(block_source)
            .cloned()
            .collect())
    }

    pub fn reading_unit_location(&mut self) -> ReadingUnitLocation {
        if let Some(unit) = self.current_continuous_unit() {
            let owner = &unit.parts[0];
            return ReadingUnitLocation {
                index: owner.unit_index,
                count: owner.section.reading_units.len().max(1),
            };
        }
        if let Some(units) = &self.fixed_reading_units {
            let count = units.len().max(1);
            return ReadingUnitLocation {
                index: self.current_reading_unit.min(count - 1),
                count,
            };
        }
        let count = self
            .repository
            .load(self.current_section)
            .map_or(1, |section| section.reading_units.len().max(1));
        ReadingUnitLocation {
            index: self.current_reading_unit.min(count - 1),
            count,
        }
    }

    pub fn current_reading_unit_anchor(&self) -> Option<SourceAnchor> {
        if let Some(unit) = self.current_continuous_unit() {
            let owner = &unit.parts[0];
            return owner.section.reading_units[owner.unit_index].start.clone();
        }
        if self.fixed_reading_units.is_some() {
            return None;
        }
        self.repository
            .get(self.current_section)?
            .reading_units
            .get(self.current_reading_unit)?
            .start
            .clone()
    }

    /// Navigates between semantic TOC units, crossing a spine boundary only
    /// after the active section's first or last unit.
    pub fn go_to_adjacent_reading_unit(
        &mut self,
        direction: PageDirection,
    ) -> Result<NavigationResult, ReaderError> {
        if let Some(units) = &self.fixed_reading_units {
            let target = match direction {
                PageDirection::Previous => self.current_reading_unit.checked_sub(1),
                PageDirection::Next => (self.current_reading_unit + 1 < units.len())
                    .then_some(self.current_reading_unit + 1),
            };
            let Some(unit_index) = target else {
                return Ok(self.boundary());
            };
            let section_index = units[unit_index].section_range.start;
            let result = self.go_to_section(section_index)?;
            self.current_reading_unit = unit_index;
            return Ok(result);
        }
        let group = self.current_reading_unit_sections();
        let (active_section, active_unit) = self.current_continuous_unit().map_or(
            (self.current_section, self.current_reading_unit),
            |unit| {
                let part = match direction {
                    PageDirection::Previous => unit.parts.first().unwrap(),
                    PageDirection::Next => unit.parts.last().unwrap(),
                };
                (part.section_index, part.unit_index)
            },
        );
        let count = self.repository.load(active_section)?.reading_units.len();
        let target = match direction {
            PageDirection::Previous if active_unit > 0 => Some((active_section, active_unit - 1)),
            PageDirection::Next if active_unit + 1 < count => {
                Some((active_section, active_unit + 1))
            }
            PageDirection::Previous => {
                if let Some(section) = self.previous_visible_section(group.start) {
                    let count = self.repository.load(section)?.reading_units.len().max(1);
                    Some((section, count - 1))
                } else {
                    None
                }
            }
            PageDirection::Next => self
                .next_visible_section(group.end - 1)
                .map(|section| (section, 0)),
        };
        let Some((section_index, unit_index)) = target else {
            return Ok(self.boundary());
        };
        self.go_to_reading_unit(section_index, unit_index)
    }

    /// Attempts to move between semantic TOC units without laying out or
    /// waiting on the caller thread. Explicit navigation takes priority over
    /// speculative prefetch work, so a requested chapter cannot sit behind a
    /// stale look-ahead queue.
    pub fn try_go_to_adjacent_reading_unit(
        &mut self,
        direction: PageDirection,
    ) -> Result<NavigationAttempt, ReaderError> {
        self.poll_prefetch()?;
        if let Some(units) = &self.fixed_reading_units {
            let target = match direction {
                PageDirection::Previous => self.current_reading_unit.checked_sub(1),
                PageDirection::Next => (self.current_reading_unit + 1 < units.len())
                    .then_some(self.current_reading_unit + 1),
            };
            let Some(unit_index) = target else {
                return Ok(NavigationAttempt::Ready(self.boundary()));
            };
            let section_index = units[unit_index].section_range.start;
            let key = SegmentKey {
                section_index,
                segment_index: 0,
            };
            if !self.try_ensure_navigation_segment(key)? {
                return Ok(NavigationAttempt::Pending);
            }
            let result = self.go_to_section(section_index)?;
            self.current_reading_unit = unit_index;
            return Ok(NavigationAttempt::Ready(result));
        }

        let group = self.current_reading_unit_sections();
        let (active_section, active_unit) = self.current_continuous_unit().map_or(
            (self.current_section, self.current_reading_unit),
            |unit| {
                let part = match direction {
                    PageDirection::Previous => unit.parts.first().unwrap(),
                    PageDirection::Next => unit.parts.last().unwrap(),
                };
                (part.section_index, part.unit_index)
            },
        );
        let count = self.repository.load(active_section)?.reading_units.len();
        let target = match direction {
            PageDirection::Previous if active_unit > 0 => Some((active_section, active_unit - 1)),
            PageDirection::Next if active_unit + 1 < count => {
                Some((active_section, active_unit + 1))
            }
            PageDirection::Previous => {
                if let Some(section) = self.previous_visible_section(group.start) {
                    if self.repository.get(section).is_none()
                        && !self.try_ensure_navigation_segment(SegmentKey {
                            section_index: section,
                            segment_index: 0,
                        })?
                    {
                        return Ok(NavigationAttempt::Pending);
                    }
                    let count = self.repository.load(section)?.reading_units.len().max(1);
                    Some((section, count - 1))
                } else {
                    None
                }
            }
            PageDirection::Next => self
                .next_visible_section(group.end - 1)
                .map(|section| (section, 0)),
        };
        let Some((section_index, unit_index)) = target else {
            return Ok(NavigationAttempt::Ready(self.boundary()));
        };
        let section_index = self.chapter_prelude_sections(section_index).start;
        let key = if unit_index == 0 {
            SegmentKey {
                section_index,
                segment_index: 0,
            }
        } else {
            self.reading_unit_segment_key(section_index, unit_index)?
        };
        if !self.try_ensure_navigation_segment(key)? {
            return Ok(NavigationAttempt::Pending);
        }
        Ok(NavigationAttempt::Ready(
            self.go_to_reading_unit(section_index, unit_index)?,
        ))
    }

    fn section_pages(
        &mut self,
        section_index: usize,
    ) -> Result<Vec<ReaderSectionPage>, ReaderError> {
        let segment_count = self.repository.load(section_index)?.segments.len();
        self.segment_pages(section_index, 0..segment_count)
    }

    fn segment_pages(
        &mut self,
        section_index: usize,
        segments: impl IntoIterator<Item = usize>,
    ) -> Result<Vec<ReaderSectionPage>, ReaderError> {
        self.poll_prefetch()?;
        let mut pages = Vec::new();
        for segment_index in segments {
            let key = SegmentKey {
                section_index,
                segment_index,
            };
            self.ensure_segment(key)?;
            let segment_pages = self
                .cache
                .get(&key)
                .ok_or(ReaderError::SegmentOutOfBounds {
                    section: section_index,
                    segment: segment_index,
                })?
                .pages
                .clone();
            pages.extend(
                segment_pages
                    .into_iter()
                    .enumerate()
                    .map(|(page_index, page)| ReaderSectionPage {
                        position: ReaderPosition {
                            section_index,
                            segment_index,
                            page_index,
                        },
                        page,
                        placeholder: false,
                        visible_top: None,
                        visible_bottom: None,
                    }),
            );
        }
        Ok(pages)
    }

    fn cached_segment_pages(&self, key: SegmentKey) -> Option<Vec<ReaderSectionPage>> {
        let segment = self.cache.get(&key)?;
        Some(
            segment
                .pages
                .iter()
                .enumerate()
                .map(|(page_index, page)| ReaderSectionPage {
                    position: ReaderPosition {
                        section_index: key.section_index,
                        segment_index: key.segment_index,
                        page_index,
                    },
                    page: Arc::clone(page),
                    placeholder: false,
                    visible_top: None,
                    visible_bottom: None,
                })
                .collect(),
        )
    }

    /// Returns the logical positions currently composed into the fixed-page
    /// spread, in logical reading order (including right-to-left books).
    pub fn current_spread_positions(&mut self) -> Result<Vec<ReaderPosition>, ReaderError> {
        Ok(self
            .current_spread_pages()?
            .into_iter()
            .map(|(position, _, _)| position)
            .collect())
    }

    /// Updates the durable reading position to the first page visible in a
    /// continuous section view without changing layout or authored section.
    pub fn set_visible_position(
        &mut self,
        position: ReaderPosition,
    ) -> Result<ReaderSnapshot, ReaderError> {
        let section_is_visible = self
            .current_reading_unit_sections()
            .contains(&position.section_index)
            || self
                .fixed_reading_units
                .as_ref()
                .and_then(|units| units.get(self.current_reading_unit))
                .is_some_and(|unit| unit.section_range.contains(&position.section_index));
        if !section_is_visible {
            return Err(ReaderError::SectionOutOfBounds(position.section_index));
        }
        let key = SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        };
        self.ensure_segment(key)?;
        let page_exists = self
            .cache
            .get(&key)
            .is_some_and(|segment| position.page_index < segment.pages.len());
        if !page_exists {
            return Err(ReaderError::PageOutOfBounds(position));
        }
        self.install_position(position);
        self.sync_reading_unit_to_position();
        Ok(self.snapshot())
    }

    /// Polls or queues the compiled segment for a fixed-page placeholder
    /// without ever parsing, laying out, or waiting on the caller thread.
    pub fn try_materialize_position(
        &mut self,
        position: ReaderPosition,
    ) -> Result<bool, ReaderError> {
        self.poll_prefetch()?;
        let section_is_visible = self
            .current_reading_unit_sections()
            .contains(&position.section_index)
            || self
                .fixed_reading_units
                .as_ref()
                .and_then(|units| units.get(self.current_reading_unit))
                .is_some_and(|unit| unit.section_range.contains(&position.section_index));
        if !section_is_visible {
            return Err(ReaderError::SectionOutOfBounds(position.section_index));
        }
        let key = SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        };
        if !self.try_ensure_segment(key)? {
            return Ok(false);
        }
        Ok(self
            .cache
            .get(&key)
            .is_some_and(|segment| position.page_index < segment.pages.len()))
    }

    pub fn hit_test_page(
        &mut self,
        position: ReaderPosition,
        x: f32,
        y: f32,
        exact: bool,
    ) -> Result<Option<ReaderTextHit>, ReaderError> {
        let key = SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        };
        self.ensure_segment(key)?;
        Ok(self
            .page_at(position)?
            .hit_test_text(x, y, exact)
            .map(|hit| reader_text_hit(position, hit)))
    }

    /// Resolves a semantic footnote icon on one logical page.
    pub fn footnote_source_at_page(
        &mut self,
        position: ReaderPosition,
        x: f32,
        y: f32,
    ) -> Result<Option<SourceRange>, ReaderError> {
        let key = SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        };
        self.ensure_segment(key)?;
        Ok(self.page_at(position)?.footnote_source_at(x, y))
    }

    pub fn footnote_reference_at_page(
        &mut self,
        position: ReaderPosition,
        x: f32,
        y: f32,
    ) -> Result<Option<(u64, u32)>, ReaderError> {
        self.ensure_segment(SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        })?;
        Ok(self.page_at(position)?.footnote_reference_at(x, y))
    }

    pub fn inline_citation_at_page(
        &mut self,
        position: ReaderPosition,
        x: f32,
        y: f32,
    ) -> Result<Option<(SourceRange, u32)>, ReaderError> {
        let key = SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        };
        self.ensure_segment(key)?;
        Ok(self.page_at(position)?.inline_citation_at(x, y))
    }

    pub fn media_reference_at_page(
        &mut self, position: ReaderPosition, x: f32, y: f32,
    ) -> Result<Option<rebook_renderer::MediaReferenceHit>, ReaderError> {
        self.ensure_segment(SegmentKey { section_index: position.section_index, segment_index: position.segment_index })?;
        Ok(self.page_at(position)?.media_reference_at(x, y))
    }

    pub fn media_reference_at_current_spread(
        &mut self, x: f32, y: f32,
    ) -> Result<Option<rebook_renderer::MediaReferenceHit>, ReaderError> {
        Ok(self.current_spread_pages()?.iter().rev().find_map(|(_, page, offset)| page.media_reference_at(x - *offset, y)))
    }

    pub fn website_at_page(
        &mut self,
        position: ReaderPosition,
        x: f32,
        y: f32,
    ) -> Result<Option<String>, ReaderError> {
        self.ensure_segment(SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        })?;
        Ok(self.page_at(position)?.website_at(x, y))
    }

    pub fn website_at_current_spread(
        &mut self,
        x: f32,
        y: f32,
    ) -> Result<Option<String>, ReaderError> {
        Ok(self
            .current_spread_pages()?
            .iter()
            .rev()
            .find_map(|(_, page, offset)| page.website_at(x - *offset, y)))
    }

    pub fn website_region_at_page(
        &mut self,
        position: ReaderPosition,
        x: f32,
        y: f32,
    ) -> Result<Option<(String, [f32; 4])>, ReaderError> {
        self.ensure_segment(SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        })?;
        Ok(self.page_at(position)?.website_region_at(x, y))
    }

    pub fn website_region_at_current_spread(
        &mut self,
        x: f32,
        y: f32,
    ) -> Result<Option<(String, [f32; 4])>, ReaderError> {
        Ok(self
            .current_spread_pages()?
            .iter()
            .rev()
            .find_map(|(_, page, offset)| {
                page.website_region_at(x - *offset, y)
                    .map(|(url, mut bounds)| {
                        bounds[0] += *offset;
                        bounds[2] += *offset;
                        (url, bounds)
                    })
            }))
    }

    pub fn image_at_page(
        &mut self,
        position: ReaderPosition,
        x: f32,
        y: f32,
    ) -> Result<Option<ReaderImage>, ReaderError> {
        let key = SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        };
        self.ensure_segment(key)?;
        Ok(self
            .page_at(position)?
            .image_at(x, y)
            .map(|hit| reader_image(position, hit, 0.0)))
    }

    pub fn source_ranges_contain_point_on_page(
        &mut self,
        position: ReaderPosition,
        ranges: &[SourceRange],
        x: f32,
        y: f32,
    ) -> Result<bool, ReaderError> {
        let key = SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        };
        self.ensure_segment(key)?;
        Ok(self
            .page_at(position)?
            .source_ranges_contain_point(ranges, x, y))
    }

    /// Returns the authored spine sections represented by the currently
    /// visible logical pages, in visual order and without duplicates.
    pub fn current_spread_section_indices(&mut self) -> Result<Vec<usize>, ReaderError> {
        let mut indices = Vec::with_capacity(self.current_visible_pages());
        for (position, _, _) in self.current_spread_pages()? {
            if indices.last().copied() != Some(position.section_index) {
                indices.push(position.section_index);
            }
        }
        Ok(indices)
    }

    pub fn current_visible_content_sources(
        &mut self,
    ) -> Result<Vec<(usize, Vec<SourceRange>)>, ReaderError> {
        Ok(self
            .current_spread_pages()?
            .into_iter()
            .map(|(position, page, _)| {
                (
                    position.section_index,
                    page.visible_content_sources(0.0, page.height() as f32),
                )
            })
            .collect())
    }

    /// Returns the source-backed text actually retained on the currently
    /// visible logical pages. In double-page mode this includes both pages in
    /// visual order and excludes text outside the displayed spread.
    pub fn current_visible_text_fragments(
        &mut self,
    ) -> Result<Vec<ReaderVisibleTextFragment>, ReaderError> {
        let mut fragments = Vec::new();
        for (position, page, _) in self.current_spread_pages()? {
            append_visible_text_fragments(&mut fragments, position, &page);
        }
        Ok(fragments)
    }

    /// Returns source-backed text retained on the requested cached logical
    /// pages. This lets continuous-scroll consumers describe their actual
    /// viewport instead of falling back to the session's leading page.
    pub fn visible_text_fragments_for_pages(
        &self,
        positions: &[ReaderPosition],
    ) -> Result<Vec<ReaderVisibleTextFragment>, ReaderError> {
        let mut fragments = Vec::new();
        for &position in positions {
            let page = self.page_at(position)?;
            append_visible_text_fragments(&mut fragments, position, &page);
        }
        Ok(fragments)
    }

    /// Returns source-backed text for the requested logical pages that are
    /// already compiled in the reader cache. Fixed-layout scroll views can
    /// contain lightweight placeholders while adjacent PDF pages are still
    /// materializing; those positions are intentionally skipped here.
    pub fn cached_visible_text_fragments_for_pages(
        &self,
        positions: &[ReaderPosition],
    ) -> Vec<ReaderVisibleTextFragment> {
        let mut fragments = Vec::new();
        for &position in positions {
            let Ok(page) = self.page_at(position) else {
                continue;
            };
            append_visible_text_fragments(&mut fragments, position, &page);
        }
        fragments
    }

    /// Resolves a canvas point against the currently visible logical pages.
    /// Exact hits start a selection; nearest hits extend an active drag through
    /// whitespace in the same page or across a two-page spread.
    pub fn hit_test_current_spread(
        &mut self,
        x: f32,
        y: f32,
        exact: bool,
    ) -> Result<Option<ReaderTextHit>, ReaderError> {
        let pages = self.current_spread_pages()?;
        if pages.is_empty() {
            return Ok(None);
        }
        if exact {
            return Ok(pages.iter().find_map(|(position, page, offset_x)| {
                page.hit_test_text(x - *offset_x, y, true)
                    .map(|hit| reader_text_hit(*position, hit))
            }));
        }
        // An authored page can be much narrower than its slot. Its offset
        // translates local coordinates and does not mark the inner paper edge.
        let page_index = usize::from(pages.get(1).is_some_and(|(_, right, offset)| {
            let split = match (pages[0].1.authored_paper(), right.authored_paper()) {
                (Some((left, _)), Some((right, _))) => f32::midpoint(
                    logical_coordinate(left.x1) + pages[0].2,
                    logical_coordinate(right.x0) + offset,
                ),
                _ => *offset,
            };
            x >= split
        }));
        let (position, page, offset_x) = &pages[page_index];
        Ok(page
            .hit_test_text(x - *offset_x, y, false)
            .map(|hit| reader_text_hit(*position, hit)))
    }

    /// Resolves the top-most raster image under a visible spread coordinate.
    pub fn image_at_current_spread(
        &mut self,
        x: f32,
        y: f32,
    ) -> Result<Option<ReaderImage>, ReaderError> {
        Ok(self
            .current_spread_pages()?
            .iter()
            .rev()
            .find_map(|(position, page, offset_x)| {
                page.image_at(x - *offset_x, y)
                    .map(|hit| reader_image(*position, hit, *offset_x))
            }))
    }

    /// Resolves a semantic footnote icon under a visible spread coordinate.
    pub fn footnote_source_at_current_spread(
        &mut self,
        x: f32,
        y: f32,
    ) -> Result<Option<(ReaderPosition, SourceRange)>, ReaderError> {
        Ok(self
            .current_spread_pages()?
            .iter()
            .rev()
            .find_map(|(position, page, offset_x)| {
                page.footnote_source_at(x - *offset_x, y)
                    .map(|source| (*position, source))
            }))
    }

    pub fn footnote_reference_at_current_spread(
        &mut self,
        x: f32,
        y: f32,
    ) -> Result<Option<(ReaderPosition, (u64, u32))>, ReaderError> {
        Ok(self
            .current_spread_pages()?
            .iter()
            .rev()
            .find_map(|(position, page, offset)| {
                page.footnote_reference_at(x - *offset, y)
                    .map(|reference| (*position, reference))
            }))
    }

    pub fn inline_citation_at_current_spread(
        &mut self,
        x: f32,
        y: f32,
    ) -> Result<Option<(ReaderPosition, (SourceRange, u32))>, ReaderError> {
        Ok(self
            .current_spread_pages()?
            .iter()
            .rev()
            .find_map(|(position, page, offset_x)| {
                page.inline_citation_at(x - *offset_x, y)
                    .map(|source| (*position, source))
            }))
    }

    /// Builds a source-backed selection between two pointer hits. Native
    /// The returned per-block ranges remain stable after repagination. A
    /// continuous section view may select across multiple logical pages.
    pub fn selection_between(
        &mut self,
        anchor: &ReaderTextHit,
        focus: &ReaderTextHit,
    ) -> Result<Option<ReaderSelection>, ReaderError> {
        self.selection_between_with_granularity(anchor, focus, SelectionGranularity::Free)
    }

    /// Builds a source-backed selection whose endpoints expand to semantic
    /// text units. Word, sentence, and paragraph ranges may continue across
    /// logical page boundaries within the current authored section.
    pub fn selection_between_with_granularity(
        &mut self,
        anchor: &ReaderTextHit,
        focus: &ReaderTextHit,
        granularity: SelectionGranularity,
    ) -> Result<Option<ReaderSelection>, ReaderError> {
        let pages = self.selection_pages(anchor, focus, granularity)?;
        let Some(anchor_page) = pages
            .iter()
            .position(|(position, _, _)| *position == anchor.position)
        else {
            return Ok(None);
        };
        let Some(focus_page) = pages
            .iter()
            .position(|(position, _, _)| *position == focus.position)
        else {
            return Ok(None);
        };
        let anchor_order = (anchor_page, anchor.region_index, anchor.byte_index);
        let focus_order = (focus_page, focus.region_index, focus.byte_index);
        let (start_hit, end_hit, mut start, mut end) = if anchor_order <= focus_order {
            (
                anchor,
                focus,
                SelectionBoundary::new(anchor_page, anchor.region_index, anchor.cluster_start),
                SelectionBoundary::new(focus_page, focus.region_index, focus.byte_index),
            )
        } else {
            (
                focus,
                anchor,
                SelectionBoundary::new(focus_page, focus.region_index, focus.byte_index),
                SelectionBoundary::new(anchor_page, anchor.region_index, anchor.cluster_end),
            )
        };
        if granularity != SelectionGranularity::Free {
            let language_hint = self
                .source
                .book()
                .metadata
                .languages
                .first()
                .map_or("en", String::as_str);
            let start_range = semantic_source_range(
                &pages[start.page].1,
                start_hit,
                granularity,
                false,
                language_hint,
            );
            let end_range = semantic_source_range(
                &pages[end.page].1,
                end_hit,
                granularity,
                false,
                language_hint,
            );
            let (Some(start_range), Some(end_range)) = (start_range, end_range) else {
                return Ok(None);
            };
            let end_range = if granularity == SelectionGranularity::Word && start_range != end_range
            {
                semantic_source_range(
                    &pages[end.page].1,
                    end_hit,
                    granularity,
                    true,
                    language_hint,
                )
                .unwrap_or(end_range)
            } else {
                end_range
            };
            let start_range = if granularity == SelectionGranularity::Paragraph {
                expand_paragraph_source_range(&pages, start_range)
            } else {
                start_range
            };
            let end_range = if granularity == SelectionGranularity::Paragraph {
                expand_paragraph_source_range(&pages, end_range)
            } else {
                end_range
            };
            let Some(expanded_start) = first_source_boundary(&pages, &start_range) else {
                return Ok(None);
            };
            let Some(expanded_end) = last_source_boundary(&pages, &end_range) else {
                return Ok(None);
            };
            start = expanded_start;
            end = expanded_end;
        }
        Ok(build_reader_selection(&pages, start, end))
    }

    /// Returns whether a canvas point falls inside the resolved geometry for a
    /// set of durable source ranges on the current spread.
    pub fn source_ranges_contain_point(
        &mut self,
        ranges: &[SourceRange],
        x: f32,
        y: f32,
    ) -> Result<bool, ReaderError> {
        Ok(self
            .current_spread_pages()?
            .iter()
            .any(|(_, page, offset_x)| page.source_ranges_contain_point(ranges, x - *offset_x, y)))
    }

    /// Navigates to a durable source anchor, resolving its page again under
    /// the current viewport and reader style.
    pub fn go_to_source(&mut self, anchor: &SourceAnchor) -> Result<NavigationResult, ReaderError> {
        let mut restored = anchor.clone();
        self.book().rebind_txt_anchor(&mut restored);
        let anchor = &restored;
        let position = self.position_for_source_anchor(anchor)?;
        if self.hidden_sections.contains(&position.section_index) {
            let section_index = self
                .nearest_visible_section(position.section_index)
                .ok_or(ReaderError::EmptyBook)?;
            return self.go_to_section(section_index);
        }
        self.install_position(position);
        self.sync_reading_unit_to_anchor(anchor);
        Ok(self.moved())
    }

    /// Resolves a publication URL to its containing spine section.
    pub fn section_index_for_href(&self, href: &PublicationUrl) -> Option<usize> {
        self.section_indices_by_path.get(href.path()).copied()
    }

    /// Resolves a publication URL to the layout segment and page containing its
    /// authored anchor.
    ///
    /// A missing or unknown fragment falls back to the beginning of the section,
    /// matching [`Self::go_to_href`]. Page indexes are available for compiled
    /// segments; the current segment is always compiled.
    pub fn position_for_href(&self, href: &PublicationUrl) -> Option<ReaderPosition> {
        let section_index = self.section_index_for_href(href)?;
        if self.hidden_sections.contains(&section_index) {
            return None;
        }
        let section = self.repository.get(section_index);
        let segment_index = href
            .fragment()
            .and_then(|fragment| {
                section
                    .as_ref()
                    .and_then(|section| section.anchor_segments.get(fragment))
            })
            .copied()
            .unwrap_or(0);
        let key = SegmentKey {
            section_index,
            segment_index,
        };
        let page_index = href
            .fragment()
            .and_then(|fragment| {
                self.cached_layout(key)
                    .and_then(|cached| cached.anchor_pages.get(fragment))
            })
            .copied()
            .unwrap_or(0);
        Some(ReaderPosition {
            section_index,
            segment_index,
            page_index,
        })
    }

    /// Resolves an authored URL fragment to its exact durable source anchor.
    ///
    /// Unlike [`Self::position_for_href`], this keeps paragraph-level precision
    /// when multiple contents entries share one laid-out page.
    pub fn source_anchor_for_href(&self, href: &PublicationUrl) -> Option<SourceAnchor> {
        let section_index = self.section_index_for_href(href)?;
        if self.hidden_sections.contains(&section_index) {
            return None;
        }
        let fragment = href.fragment()?;
        self.repository
            .get(section_index)?
            .fragments
            .iter()
            .flat_map(|content| &content.anchors)
            .find(|anchor| anchor.fragment == fragment)
            .map(|anchor| anchor.source.clone())
    }

    /// Navigates to the beginning of a spine section.
    pub fn go_to_section(&mut self, index: usize) -> Result<NavigationResult, ReaderError> {
        self.poll_prefetch()?;
        if index >= self.source.book().sections.len() {
            return Err(ReaderError::SectionOutOfBounds(index));
        }
        let index = self
            .nearest_visible_section(index)
            .ok_or(ReaderError::EmptyBook)?;
        let key = SegmentKey {
            section_index: index,
            segment_index: 0,
        };
        self.ensure_segment(key)?;
        self.current_section = index;
        self.current_segment = 0;
        self.current_page = 0;
        self.sync_reading_unit_to_position();
        self.touch(key);
        Ok(self.moved())
    }

    /// Navigates a TOC or link target to its authored anchor when available.
    pub fn go_to_href(&mut self, href: &PublicationUrl) -> Result<NavigationResult, ReaderError> {
        let index = self
            .section_index_for_href(href)
            .ok_or_else(|| ReaderError::NavigationTargetNotFound(href.to_string()))?;
        if self.hidden_sections.contains(&index) {
            let section_index = self
                .nearest_visible_section(index)
                .ok_or(ReaderError::EmptyBook)?;
            return self.go_to_section(section_index);
        }
        let section = self.repository.load(index)?;
        let segment_index = href
            .fragment()
            .and_then(|fragment| section.anchor_segments.get(fragment))
            .copied()
            .unwrap_or(0);
        let key = SegmentKey {
            section_index: index,
            segment_index,
        };
        self.ensure_segment(key)?;
        self.current_section = index;
        self.current_segment = segment_index;
        self.current_page = href
            .fragment()
            .and_then(|fragment| {
                self.cache
                    .get(&key)
                    .and_then(|cached| cached.anchor_pages.get(fragment))
            })
            .copied()
            .unwrap_or(0);
        if let Some(anchor) = href.fragment().and_then(|fragment| {
            section
                .fragments
                .iter()
                .flat_map(|content| &content.anchors)
                .find(|anchor| anchor.fragment == fragment)
                .map(|anchor| anchor.source.clone())
        }) {
            self.sync_reading_unit_to_anchor(&anchor);
        } else {
            self.sync_reading_unit_to_position();
        }
        self.touch(key);
        Ok(self.moved_to_toc_target(href))
    }

    /// Moves in constant time while pages are cached. Section boundaries compile
    /// only the destination section, never the previous one again.
    pub fn turn_page(&mut self, direction: PageDirection) -> Result<NavigationResult, ReaderError> {
        self.poll_prefetch()?;
        match direction {
            PageDirection::Next => self.next_page(),
            PageDirection::Previous => self.previous_page(),
        }
    }

    /// Attempts to turn a page without parsing, laying out, or waiting on the
    /// caller thread. When the destination is not cached, this queues exactly
    /// the required segment and returns [`NavigationAttempt::Pending`].
    pub fn try_turn_page(
        &mut self,
        direction: PageDirection,
    ) -> Result<NavigationAttempt, ReaderError> {
        self.poll_prefetch()?;
        match direction {
            PageDirection::Next => self.try_next_page(),
            PageDirection::Previous => self.try_previous_page(),
        }
    }

    /// Queues a small layout-segment window around the current position for background
    /// pagination and display-list compilation. Crossing forward over an
    /// authored section boundary queues the start of the following sections.
    /// This method never performs layout on the caller thread.
    pub fn prefetch_adjacent(&mut self) -> Result<(), ReaderError> {
        self.poll_prefetch()?;
        self.evict();
        let memory = self.cache_stats();
        if memory.layout_bytes >= self.cache_policy.layout_bytes * 4 / 5
            || memory.raster_bytes >= self.cache_policy.raster_bytes * 4 / 5
        {
            return Ok(());
        }
        let section_count = self.source.book().sections.len();
        let segment_count = self.current_section_data().segments.len();
        // A double spread advances by two logical pages. Queue the whole next
        // spread plus the normal lookahead so a turn never leaves its second
        // page for synchronous layout on the UI thread.
        let forward_distance = self.cache_policy.prefetch_distance + self.current_visible_pages().saturating_sub(1);
        for distance in 1..=forward_distance {
            if let Some(segment_index) = self.current_segment.checked_add(distance)
                && segment_index < segment_count
            {
                self.queue_prefetch(SegmentKey {
                    section_index: self.current_section,
                    segment_index,
                })?;
            } else {
                let overflow = self.current_segment + distance - segment_count;
                let section_index = self.current_section + overflow + 1;
                if section_index < section_count {
                    self.queue_prefetch(SegmentKey {
                        section_index,
                        segment_index: 0,
                    })?;
                }
            }
        }
        for distance in 1..=self.cache_policy.prefetch_distance {
            if let Some(segment_index) = self.current_segment.checked_sub(distance) {
                self.queue_prefetch(SegmentKey {
                    section_index: self.current_section,
                    segment_index,
                })?;
            } else {
                let section_distance = distance - self.current_segment - 1;
                let Some(section_index) = self.current_section.checked_sub(section_distance + 1)
                else {
                    continue;
                };
                self.queue_prefetch(SegmentKey {
                    section_index,
                    // Segment zero is known from the publication spine without
                    // parsing the previous section on the caller thread. Books
                    // with multiple authored segments resolve their exact last
                    // reading unit through prioritized navigation when needed.
                    segment_index: 0,
                })?;
            }
        }
        self.touch(self.current_key());
        Ok(())
    }

    /// Blocks until all currently queued prefetch work has been collected.
    /// Intended for diagnostics and deterministic tests, not interactive shells.
    pub fn wait_for_prefetch(&mut self) -> Result<(), ReaderError> {
        let generation = self.prefetch_worker.generation();
        while self
            .prefetch_inflight
            .iter()
            .any(|key| key.generation == generation)
        {
            let result = self.prefetch_worker.recv()?;
            self.install_prefetch(result);
        }
        if let Some(key) = self.prefetch_failures.keys().next().copied()
            && let Some(error) = self.prefetch_failures.remove(&key)
        {
            return Err(error);
        }
        Ok(())
    }

    /// Invalidates layout/display caches while preserving approximate progress
    /// inside the active section.
    pub fn resize(&mut self, viewport: LayoutViewport) -> Result<ReaderSnapshot, ReaderError> {
        if self.viewport == viewport {
            return Ok(self.snapshot());
        }
        let old_count = self.current_page_count();
        let fraction = page_fraction(self.current_page, old_count);
        self.viewport = viewport;
        self.invalidate_layout(fraction)?;
        Ok(self.snapshot())
    }

    pub fn set_style(&mut self, mut style: ReaderStyle) -> Result<ReaderSnapshot, ReaderError> {
        if self.source.book().is_fixed_canvas() {
            style.typesetting.mode = rebook_layout::TypesettingMode::Book;
        }
        style.writing_system = self.source.book().metadata.writing_system();
        if self.style == style {
            return Ok(self.snapshot());
        }
        let mut fraction = page_fraction(self.current_page, self.current_page_count());
        let hidden_sections = hidden_sections_for_style(self.source.book(), &style);
        let relocated_section = if hidden_sections.contains(&self.current_section) {
            nearest_visible_section(
                self.current_section,
                self.source.book().sections.len(),
                &hidden_sections,
            )
        } else {
            None
        };
        self.style = style;
        self.hidden_sections = hidden_sections;
        self.rebuild_toc_index();
        if let Some(section_index) = relocated_section {
            self.current_section = section_index;
            self.current_segment = 0;
            self.current_page = 0;
            self.current_reading_unit = 0;
            fraction = 0.0;
        }
        self.invalidate_layout(fraction)?;
        self.sync_reading_unit_to_position();
        Ok(self.snapshot())
    }

    /// Reparses the publication through its current source layer, invalidates
    /// every parsed/layout cache, and preserves approximate progress inside the
    /// active section. This is used by non-persistent document overlays such as
    /// AI-assisted block rewrites.
    pub fn refresh_source(&mut self) -> Result<ReaderSnapshot, ReaderError> {
        self.refresh_source_with_style(self.style.clone())
    }

    /// Rebuilds the active source and applies pagination-affecting style changes
    /// in one pass. This avoids compiling the current section twice when a
    /// source mode and its page geometry change together.
    pub fn refresh_source_with_style(
        &mut self,
        style: ReaderStyle,
    ) -> Result<ReaderSnapshot, ReaderError> {
        self.refresh_source_with_style_at_href(style, None)
    }

    /// Rebuilds the active source and optionally restores a destination in the
    /// new publication structure. This is used when an overlay changes the
    /// number or identity of spine sections, such as PDF OCR reflow.
    pub fn refresh_source_with_style_at_href(
        &mut self,
        style: ReaderStyle,
        target: Option<&PublicationUrl>,
    ) -> Result<ReaderSnapshot, ReaderError> {
        self.refresh_source_with_fonts_at_href(style, target, None)
    }

    /// Stage the new source and registrations together. Failed PDF mode changes
    /// keep the previous layout, fonts and prefetch worker intact.
    pub fn refresh_source_with_fonts_at_href(
        &mut self,
        mut style: ReaderStyle,
        target: Option<&PublicationUrl>,
        mut prepared: Option<Box<PreparedReaderFonts>>,
    ) -> Result<ReaderSnapshot, ReaderError> {
        if self.source.book().is_fixed_canvas() {
            style.typesetting.mode = rebook_layout::TypesettingMode::Book;
        }
        style.writing_system = self.source.book().metadata.writing_system();
        let fraction = page_fraction(self.current_page, self.current_page_count());
        let visible_source_anchor = target
            .is_none()
            .then(|| self.current_page().leading_source_range())
            .flatten()
            .map(|range| range.start);
        let mut section_indices_by_path = HashMap::with_capacity(self.source.book().sections.len());
        for (index, section) in self.source.book().sections.iter().enumerate() {
            section_indices_by_path
                .entry(section.href.path().to_owned())
                .or_insert(index);
        }
        let hidden_sections = hidden_sections_for_style(self.source.book(), &style);
        let toc_items: Arc<[TocViewItem]> = flatten_reader_toc(
            &self.source.book().table_of_contents,
            &section_indices_by_path,
            &hidden_sections,
        )
        .into();
        let toc_index = TocIndex::new(
            &toc_items,
            &section_indices_by_path,
            self.source.book().sections.len(),
        );
        let fixed_reading_units =
            build_fixed_reading_units(self.source.as_ref(), &toc_items, &section_indices_by_path);
        let repository = Arc::new(SectionRepository::new(Arc::clone(&self.source)));
        let requested_section = target.map_or_else(
            || {
                self.current_section
                    .min(self.source.book().sections.len().saturating_sub(1))
            },
            |href| {
                section_indices_by_path
                    .get(href.path())
                    .copied()
                    .unwrap_or(0)
            },
        );
        let section_index = nearest_visible_section(
            requested_section,
            self.source.book().sections.len(),
            &hidden_sections,
        )
        .unwrap_or(requested_section);
        let section = repository.load(section_index)?;
        let segment_index = (section_index == requested_section)
            .then_some(target)
            .flatten()
            .and_then(PublicationUrl::fragment)
            .and_then(|fragment| section.anchor_segments.get(fragment))
            .copied()
            .unwrap_or_else(|| {
                self.current_segment
                    .min(section.segments.len().saturating_sub(1))
            });
        let key = SegmentKey {
            section_index,
            segment_index,
        };
        let (engine, fonts) = if let Some(next) = &mut prepared {
            next.inherit_layout_options(&self.layout_engine);
            (&mut next.engine, &next.fonts)
        } else {
            (&mut self.layout_engine, &self.fonts)
        };
        let segment = compile_segment(
            repository.as_ref(),
            self.source.as_ref(),
            section,
            key,
            self.viewport,
            &style,
            engine,
            &self.display_compiler,
        )?;
        let prefetch_worker = PrefetchWorker::spawn(
            Arc::clone(&self.source),
            Arc::clone(&repository),
            Arc::clone(fonts),
            engine.raster_cache_generation(),
            engine.deferred_images(),
        )?;
        let target_page = target
            .and_then(PublicationUrl::fragment)
            .and_then(|fragment| segment.anchor_pages.get(fragment))
            .copied()
            .or_else(|| {
                visible_source_anchor.as_ref().and_then(|anchor| {
                    segment
                        .pages
                        .iter()
                        .position(|page| page.contains_source_anchor(anchor))
                })
            });

        if let Some(next) = prepared {
            self.layout_engine = next.engine;
            self.fonts = next.fonts;
        }
        self.repository = repository;
        self.prefetch_worker = prefetch_worker;
        self.toc_items = toc_items;
        self.toc_index = toc_index;
        self.section_indices_by_path = section_indices_by_path;
        self.hidden_sections = hidden_sections;
        self.fixed_reading_units = fixed_reading_units;
        self.prefetch_inflight.clear();
        self.prefetch_failures.clear();
        self.cache.clear();
        self.lru.clear();
        self.style = style;
        self.current_section = section_index;
        self.current_segment = segment_index;
        self.cache.insert(key, Arc::new(segment));
        self.touch(key);
        self.current_page =
            target_page.unwrap_or_else(|| page_for_fraction(fraction, self.current_page_count()));
        self.current_reading_unit = 0;
        self.sync_reading_unit_to_position();
        Ok(self.snapshot())
    }

    /// Returns the closest authored anchor at or before the current page whose
    /// fragment starts with `prefix`.
    pub fn current_preceding_anchor(&self, prefix: &str) -> Option<String> {
        let section = self.current_section_data();
        let current_segment = section.segments.get(self.current_segment)?;
        let cached = self.cache.get(&SegmentKey {
            section_index: self.current_section,
            segment_index: self.current_segment,
        })?;
        section
            .fragments
            .iter()
            .enumerate()
            .take(current_segment.fragment_range.end)
            .flat_map(|(fragment_index, fragment)| {
                fragment
                    .anchors
                    .iter()
                    .filter(move |anchor| {
                        anchor.fragment.starts_with(prefix)
                            && (fragment_index < current_segment.fragment_range.start
                                || cached
                                    .anchor_pages
                                    .get(&anchor.fragment)
                                    .is_some_and(|page| *page <= self.current_page))
                    })
                    .map(|anchor| anchor.fragment.clone())
            })
            .next_back()
    }

    pub fn cached_segment_count(&self) -> usize {
        self.cache.len()
    }

    /// Logical pages, in reading order, and their horizontal offsets in the spread.
    pub fn current_spread_pages(
        &mut self,
    ) -> Result<Vec<(ReaderPosition, Arc<PageDisplayList>, f32)>, ReaderError> {
        let position = self.current_position();
        let spread = self.current_spread()?;
        let mut pages = vec![(position, spread.primary, spread.primary_offset_x)];
        if let Some(secondary) = spread.secondary
            && let Some(position) = self.next_position(position)?
        {
            pages.push((position, secondary, spread.secondary_offset_x));
        }
        Ok(pages)
    }

    fn selection_pages(
        &mut self,
        anchor: &ReaderTextHit,
        focus: &ReaderTextHit,
        granularity: SelectionGranularity,
    ) -> Result<Vec<SelectionPage>, ReaderError> {
        let visible = self.current_spread_pages()?;
        if anchor.position.section_index != focus.position.section_index {
            // Preserve the existing cross-spine selection behavior.
            return Ok(visible);
        }
        if granularity == SelectionGranularity::Free
            && [anchor, focus].iter().all(|hit| {
                visible
                    .iter()
                    .any(|(position, _, _)| *position == hit.position)
            })
        {
            return Ok(visible);
        }
        let section_index = anchor.position.section_index;
        let mut first = anchor
            .position
            .segment_index
            .min(focus.position.segment_index);
        let mut last = anchor
            .position
            .segment_index
            .max(focus.position.segment_index);
        if granularity != SelectionGranularity::Free {
            // Read endpoint source identities from their pages. A paragraph may
            // have been split across layout segments at a TOC/fragment boundary.
            // Locate its continuations in the prepared IR without compiling the
            // other units of this spine file.
            let mut endpoints = Vec::new();
            for hit in [anchor, focus] {
                let key = SegmentKey {
                    section_index,
                    segment_index: hit.position.segment_index,
                };
                self.ensure_segment(key)?;
                if let Some(page) = self
                    .cache
                    .get(&key)
                    .and_then(|s| s.pages.get(hit.position.page_index))
                    && let Some(range) = semantic_source_range(
                        page,
                        hit,
                        granularity,
                        true,
                        self.source
                            .book()
                            .metadata
                            .languages
                            .first()
                            .map_or("en", String::as_str),
                    )
                {
                    endpoints.push(range);
                }
            }
            let section = self.repository.load(section_index)?;
            let mut sources = Vec::new();
            for (index, segment) in section.segments.iter().enumerate() {
                if (first..=last).contains(&index) {
                    continue;
                }
                let continues = section.fragments[segment.fragment_range.clone()]
                    .iter()
                    .flat_map(|fragment| &fragment.blocks)
                    .any(|block| {
                        sources.clear();
                        append_block_geometry_sources(block, &mut sources);
                        sources.iter().any(|source| {
                            endpoints.iter().any(|endpoint| {
                                source.start.spine == endpoint.start.spine
                                    && source.start.node == endpoint.start.node
                                    && (granularity == SelectionGranularity::Paragraph
                                        || (source.start.text_offset < endpoint.end.text_offset
                                            && endpoint.start.text_offset < source.end.text_offset))
                            })
                        })
                    });
                if continues {
                    first = first.min(index);
                    last = last.max(index);
                }
            }
        }
        Ok(self
            .segment_pages(section_index, first..=last)?
            .into_iter()
            .map(|entry| {
                let offset = visible
                    .iter()
                    .find(|(position, _, _)| *position == entry.position)
                    .map_or(0.0, |(_, _, offset)| *offset);
                (entry.position, entry.page, offset)
            })
            .collect())
    }

    fn next_page(&mut self) -> Result<NavigationResult, ReaderError> {
        let mut destination = self.current_position();
        for _ in 0..self.current_visible_pages() {
            let Some(next) = self.next_position(destination)? else {
                return Ok(self.boundary());
            };
            destination = next;
        }
        self.install_position(destination);
        Ok(self.moved())
    }

    /// Attempts to navigate to an authored link without blocking the caller on
    /// destination pagination. The requested segment is promoted ahead of
    /// speculative prefetch work.
    pub fn try_go_to_href(
        &mut self,
        href: &PublicationUrl,
    ) -> Result<NavigationAttempt, ReaderError> {
        self.poll_prefetch()?;
        let index = self
            .section_index_for_href(href)
            .ok_or_else(|| ReaderError::NavigationTargetNotFound(href.to_string()))?;
        if self.hidden_sections.contains(&index) {
            let section_index = self
                .nearest_visible_section(index)
                .ok_or(ReaderError::EmptyBook)?;
            let key = SegmentKey {
                section_index,
                segment_index: 0,
            };
            if !self.try_ensure_navigation_segment(key)? {
                return Ok(NavigationAttempt::Pending);
            }
            return Ok(NavigationAttempt::Ready(self.go_to_section(section_index)?));
        }
        if href.fragment().is_some()
            && self.repository.get(index).is_none()
            && !self.try_ensure_navigation_segment(SegmentKey {
                section_index: index,
                segment_index: 0,
            })?
        {
            return Ok(NavigationAttempt::Pending);
        }
        let segment_index = self.repository.get(index).map_or(0, |section| {
            href.fragment()
                .and_then(|fragment| section.anchor_segments.get(fragment))
                .copied()
                .unwrap_or(0)
        });
        if !self.try_ensure_navigation_segment(SegmentKey {
            section_index: index,
            segment_index,
        })? {
            return Ok(NavigationAttempt::Pending);
        }
        Ok(NavigationAttempt::Ready(self.go_to_href(href)?))
    }

    fn previous_page(&mut self) -> Result<NavigationResult, ReaderError> {
        let original = self.current_position();
        let mut destination = original;
        for _ in 0..self.previous_spread_steps() {
            let Some(previous) = self.previous_position(destination)? else {
                break;
            };
            destination = previous;
        }
        if destination == original {
            return Ok(self.boundary());
        }
        self.install_position(destination);
        Ok(self.moved())
    }

    fn try_next_page(&mut self) -> Result<NavigationAttempt, ReaderError> {
        let mut destination = self.current_position();
        for _ in 0..self.current_visible_pages() {
            match self.try_next_position(destination)? {
                PositionAttempt::Ready(Some(next)) => destination = next,
                PositionAttempt::Ready(None) => {
                    return Ok(NavigationAttempt::Ready(self.boundary()));
                }
                PositionAttempt::Pending => return Ok(NavigationAttempt::Pending),
            }
        }
        if !self.try_spread_ready_at(destination)? {
            return Ok(NavigationAttempt::Pending);
        }
        self.install_position(destination);
        Ok(NavigationAttempt::Ready(self.moved()))
    }

    fn try_previous_page(&mut self) -> Result<NavigationAttempt, ReaderError> {
        let original = self.current_position();
        let mut destination = original;
        for _ in 0..self.previous_spread_steps() {
            match self.try_previous_position(destination)? {
                PositionAttempt::Ready(Some(previous)) => destination = previous,
                PositionAttempt::Ready(None) => break,
                PositionAttempt::Pending => return Ok(NavigationAttempt::Pending),
            }
        }
        if destination == original {
            return Ok(NavigationAttempt::Ready(self.boundary()));
        }
        if !self.try_spread_ready_at(destination)? {
            return Ok(NavigationAttempt::Pending);
        }
        self.install_position(destination);
        Ok(NavigationAttempt::Ready(self.moved()))
    }

    fn try_spread_ready_at(&mut self, position: ReaderPosition) -> Result<bool, ReaderError> {
        let key = SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        };
        if !self.try_ensure_segment(key)? {
            return Ok(false);
        }
        let visible_pages = self
            .cache
            .get(&key)
            .expect("ready layout segment must remain cached")
            .visible_pages;
        if self.spread_count(position, visible_pages) <= 1 {
            return Ok(true);
        }
        Ok(matches!(
            self.try_next_position(position)?,
            PositionAttempt::Ready(_)
        ))
    }

    fn try_next_position(
        &mut self,
        position: ReaderPosition,
    ) -> Result<PositionAttempt, ReaderError> {
        let key = SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        };
        if !self.try_ensure_segment(key)? {
            return Ok(PositionAttempt::Pending);
        }
        let segment = self
            .cache
            .get(&key)
            .expect("ready layout segment must remain cached");
        if position.page_index + 1 < segment.pages.len() {
            return Ok(PositionAttempt::Ready(Some(ReaderPosition {
                page_index: position.page_index + 1,
                ..position
            })));
        }
        let next_key = if position.segment_index + 1 < segment.section.segments.len() {
            SegmentKey {
                section_index: position.section_index,
                segment_index: position.segment_index + 1,
            }
        } else {
            let Some(section_index) = self.next_visible_section(position.section_index) else {
                return Ok(PositionAttempt::Ready(None));
            };
            SegmentKey {
                section_index,
                segment_index: 0,
            }
        };
        if !self.try_ensure_segment(next_key)? {
            return Ok(PositionAttempt::Pending);
        }
        Ok(PositionAttempt::Ready(Some(ReaderPosition {
            section_index: next_key.section_index,
            segment_index: next_key.segment_index,
            page_index: 0,
        })))
    }

    fn try_previous_position(
        &mut self,
        position: ReaderPosition,
    ) -> Result<PositionAttempt, ReaderError> {
        if position.page_index > 0 {
            return Ok(PositionAttempt::Ready(Some(ReaderPosition {
                page_index: position.page_index - 1,
                ..position
            })));
        }
        let previous_key = if let Some(segment_index) = position.segment_index.checked_sub(1) {
            SegmentKey {
                section_index: position.section_index,
                segment_index,
            }
        } else {
            let Some(section_index) = self.previous_visible_section(position.section_index) else {
                return Ok(PositionAttempt::Ready(None));
            };
            let first_key = SegmentKey {
                section_index,
                segment_index: 0,
            };
            if !self.try_ensure_segment(first_key)? {
                return Ok(PositionAttempt::Pending);
            }
            let segment_index = self
                .cache
                .get(&first_key)
                .expect("ready layout segment must remain cached")
                .section
                .segments
                .len()
                .saturating_sub(1);
            SegmentKey {
                section_index,
                segment_index,
            }
        };
        if !self.try_ensure_segment(previous_key)? {
            return Ok(PositionAttempt::Pending);
        }
        let page_index = self
            .cache
            .get(&previous_key)
            .expect("ready layout segment must remain cached")
            .pages
            .len()
            .saturating_sub(1);
        Ok(PositionAttempt::Ready(Some(ReaderPosition {
            section_index: previous_key.section_index,
            segment_index: previous_key.segment_index,
            page_index,
        })))
    }

    fn next_position(
        &mut self,
        position: ReaderPosition,
    ) -> Result<Option<ReaderPosition>, ReaderError> {
        let key = SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        };
        self.ensure_segment(key)?;
        let segment = self
            .cache
            .get(&key)
            .expect("ensured layout segment must remain cached");
        if position.page_index + 1 < segment.pages.len() {
            return Ok(Some(ReaderPosition {
                page_index: position.page_index + 1,
                ..position
            }));
        }
        let next_key = if position.segment_index + 1 < segment.section.segments.len() {
            SegmentKey {
                section_index: position.section_index,
                segment_index: position.segment_index + 1,
            }
        } else {
            let Some(section_index) = self.next_visible_section(position.section_index) else {
                return Ok(None);
            };
            SegmentKey {
                section_index,
                segment_index: 0,
            }
        };
        self.ensure_segment(next_key)?;
        Ok(Some(ReaderPosition {
            section_index: next_key.section_index,
            segment_index: next_key.segment_index,
            page_index: 0,
        }))
    }

    fn previous_position(
        &mut self,
        position: ReaderPosition,
    ) -> Result<Option<ReaderPosition>, ReaderError> {
        if position.page_index > 0 {
            return Ok(Some(ReaderPosition {
                page_index: position.page_index - 1,
                ..position
            }));
        }
        let previous_key = if let Some(segment_index) = position.segment_index.checked_sub(1) {
            SegmentKey {
                section_index: position.section_index,
                segment_index,
            }
        } else {
            let Some(section_index) = self.previous_visible_section(position.section_index) else {
                return Ok(None);
            };
            let section = self.repository.load(section_index)?;
            SegmentKey {
                section_index,
                segment_index: section.segments.len().saturating_sub(1),
            }
        };
        self.ensure_segment(previous_key)?;
        let page_index = self
            .cache
            .get(&previous_key)
            .expect("ensured layout segment must remain cached")
            .pages
            .len()
            .saturating_sub(1);
        Ok(Some(ReaderPosition {
            section_index: previous_key.section_index,
            segment_index: previous_key.segment_index,
            page_index,
        }))
    }

    fn page_at(&self, position: ReaderPosition) -> Result<Arc<PageDisplayList>, ReaderError> {
        self.cached_layout(SegmentKey {
            section_index: position.section_index,
            segment_index: position.segment_index,
        })
        .and_then(|segment| segment.pages.get(position.page_index))
        .cloned()
        .ok_or(ReaderError::PageOutOfBounds(position))
    }

    fn cached_layout(&self, key: SegmentKey) -> Option<&SegmentLayout> {
        self.cache
            .get(&key)
            .map(|segment| segment.layout.as_ref())
            .or_else(|| {
                self.cache.values().find_map(|segment| {
                    segment
                        .continuous_unit
                        .as_ref()?
                        .layouts
                        .iter()
                        .find(|(candidate, _)| *candidate == key)
                        .map(|(_, layout)| layout.as_ref())
                })
            })
    }

    fn current_position(&self) -> ReaderPosition {
        ReaderPosition {
            section_index: self.current_section,
            segment_index: self.current_segment,
            page_index: self.current_page,
        }
    }

    fn sync_reading_unit_to_position(&mut self) {
        if let Some(units) = &self.fixed_reading_units {
            self.current_reading_unit = units
                .partition_point(|unit| unit.section_range.start <= self.current_section)
                .saturating_sub(1)
                .min(units.len().saturating_sub(1));
            return;
        }
        let Ok(section) = self.repository.load(self.current_section) else {
            self.current_reading_unit = 0;
            return;
        };
        // Layout segments are split at every reading-unit boundary. Updating
        // the visible page therefore needs only fragment metadata, never the
        // rendered page positions of all sibling units (which compile them).
        let fragment = section
            .segments
            .get(self.current_segment)
            .map(|segment| segment.fragment_range.start);
        self.current_reading_unit = fragment
            .and_then(|fragment| {
                section
                    .reading_units
                    .iter()
                    .position(|unit| unit.fragment_range.contains(&fragment))
            })
            .unwrap_or(0);
    }

    fn sync_reading_unit_to_anchor(&mut self, anchor: &SourceAnchor) {
        if self.fixed_reading_units.is_some() {
            if let Some(section_index) = self
                .source
                .book()
                .sections
                .iter()
                .position(|section| section.id == anchor.spine)
            {
                self.current_section = section_index;
                self.sync_reading_unit_to_position();
            }
            return;
        }
        let Ok(section) = self.repository.load(self.current_section) else {
            self.current_reading_unit = 0;
            return;
        };
        if let Some(fragment) = section.fragment_for_source(anchor)
            && let Some(unit) = section.reading_units.iter()
                .position(|unit| unit.fragment_range.contains(&fragment)) {
            self.current_reading_unit = unit;
        }
    }

    fn position_for_source_anchor(
        &mut self,
        anchor: &SourceAnchor,
    ) -> Result<ReaderPosition, ReaderError> {
        let section_index = self
            .source
            .book()
            .sections
            .iter()
            .position(|section| section.id == anchor.spine)
            .ok_or_else(|| ReaderError::NavigationTargetNotFound(anchor.node.clone()))?;
        let section = self.repository.load(section_index)?;
        let fragment_index = section.fragment_for_source(anchor)
            .ok_or_else(|| ReaderError::NavigationTargetNotFound(anchor.node.clone()))?;
        let segment_index = section
            .segments
            .iter()
            .position(|segment| segment.fragment_range.contains(&fragment_index))
            .unwrap_or(0);
        let key = SegmentKey {
            section_index,
            segment_index,
        };
        self.ensure_segment(key)?;
        let page_index = self
            .cache
            .get(&key)
            .and_then(|segment| {
                segment
                    .pages
                    .iter()
                    .position(|page| page.contains_source_anchor(anchor))
            })
            .unwrap_or(0);
        Ok(ReaderPosition {
            section_index,
            segment_index,
            page_index,
        })
    }

    fn go_to_reading_unit(
        &mut self,
        section_index: usize,
        unit_index: usize,
    ) -> Result<NavigationResult, ReaderError> {
        let section_index = self.chapter_prelude_sections(section_index).start;
        let key = self.reading_unit_segment_key(section_index, unit_index)?;
        self.ensure_segment(key)?;
        let (section_index, unit_index) = self
            .cache
            .get(&key)
            .and_then(|segment| segment.continuous_unit.as_ref())
            .map_or((section_index, unit_index), |unit| {
                let owner = &unit.parts[0];
                (owner.section_index, owner.unit_index)
            });
        let section = self.repository.load(section_index)?;
        let unit = section
            .reading_units
            .get(unit_index)
            .ok_or(ReaderError::SectionOutOfBounds(section_index))?;
        let start = unit.start.clone();
        let result = if unit_index == 0 {
            self.go_to_section(section_index)?
        } else if let Some(start) = start {
            self.go_to_source(&start)?
        } else {
            self.go_to_section(section_index)?
        };
        self.current_reading_unit = unit_index;
        Ok(result)
    }

    fn reading_unit_segment_key(
        &self,
        section_index: usize,
        unit_index: usize,
    ) -> Result<SegmentKey, ReaderError> {
        let section = self.repository.load(section_index)?;
        let unit = section
            .reading_units
            .get(unit_index)
            .ok_or(ReaderError::SectionOutOfBounds(section_index))?;
        let segment_index = section.segments.iter()
            .position(|segment| segment.fragment_range.contains(&unit.fragment_range.start))
            .ok_or(ReaderError::SegmentOutOfBounds { section: section_index, segment: unit_index })?;
        Ok(SegmentKey {
            section_index,
            segment_index,
        })
    }

    fn spread_count(&self, pos: ReaderPosition, raw: usize) -> usize {
        let page = &self.book().sections[pos.section_index];
        if raw > 1
            && page.is_fixed_canvas()
            && (!page.fixed_property(rebook_publication::FIXED_CANVAS_PAIR)
                || !self
                    .next_visible_section(pos.section_index)
                    .is_some_and(|next| {
                        self.book().sections[next]
                            .fixed_property(rebook_publication::FIXED_CANVAS_SECOND)
                    }))
        {
            return 1;
        }
        raw.max(1)
    }

    // The preceding spread can have a different page count (e.g. a solo cover).
    fn previous_spread_steps(&self) -> usize {
        let raw = self
            .cache
            .get(&self.current_key())
            .map_or(1, |s| s.visible_pages.max(1));
        if raw > 1
            && self.current_page == 0
            && self.current_segment == 0
            && let Some(prev) = self.previous_visible_section(self.current_section)
            && self.book().sections[prev].is_fixed_canvas()
        {
            return if self.book().sections[prev]
                .fixed_property(rebook_publication::FIXED_CANVAS_SECOND)
                && self.previous_visible_section(prev).is_some_and(|i| {
                    self.book().sections[i].fixed_property(rebook_publication::FIXED_CANVAS_PAIR)
                }) {
                2
            } else {
                1
            };
        }
        raw
    }

    fn current_visible_pages(&self) -> usize {
        self.cache
            .get(&self.current_key())
            .map_or(1, |segment| self.spread_count(self.current_position(), segment.visible_pages))
    }

    fn install_position(&mut self, position: ReaderPosition) {
        self.current_section = position.section_index;
        self.current_segment = position.segment_index;
        self.current_page = position.page_index;
        self.touch(self.current_key());
    }

    fn reuse_continuous_segment(&mut self, key: SegmentKey) {
        if self.cache.contains_key(&key) {
            return;
        }
        let cached = self.cache.values().find_map(|segment| {
            let unit = segment.continuous_unit.as_ref()?;
            let (_, layout) = unit
                .layouts
                .iter()
                .find(|(candidate, _)| *candidate == key)?;
            Some(Arc::new(CachedSegment {
                layout: layout.clone(),
                continuous_unit: Some(unit.clone()),
            }))
        });
        if let Some(segment) = cached {
            self.cache.insert(key, segment);
            self.touch(key);
            self.evict();
        }
    }

    fn ensure_segment(&mut self, key: SegmentKey) -> Result<(), ReaderError> {
        self.reuse_continuous_segment(key);
        if self.cache.contains_key(&key) {
            self.touch(key);
            return Ok(());
        }
        if let Some(error) = self.prefetch_failures.remove(&key) {
            return Err(error);
        }
        let prefetch_key = PrefetchKey {
            generation: self.prefetch_worker.generation(),
            segment: key,
        };
        if self.prefetch_inflight.contains(&prefetch_key) {
            self.wait_for_segment(key)?;
            if self.cache.contains_key(&key) {
                self.touch(key);
                return Ok(());
            }
        }
        let section = self.repository.load(key.section_index)?;
        let segment = compile_segment(
            self.repository.as_ref(),
            self.source.as_ref(),
            section,
            key,
            self.viewport,
            &self.style,
            &mut self.layout_engine,
            &self.display_compiler,
        )?;
        self.cache.insert(key, Arc::new(segment));
        self.touch(key);
        self.evict();
        Ok(())
    }

    fn try_ensure_segment(&mut self, key: SegmentKey) -> Result<bool, ReaderError> {
        self.reuse_continuous_segment(key);
        if self.cache.contains_key(&key) {
            self.touch(key);
            return Ok(true);
        }
        if let Some(error) = self.prefetch_failures.remove(&key) {
            return Err(error);
        }
        let prefetch_key = PrefetchKey {
            generation: self.prefetch_worker.generation(),
            segment: key,
        };
        if !self.prefetch_inflight.contains(&prefetch_key) {
            self.queue_prefetch(key)?;
        }
        Ok(false)
    }

    fn try_ensure_navigation_segment(&mut self, key: SegmentKey) -> Result<bool, ReaderError> {
        self.reuse_continuous_segment(key);
        if self.cache.contains_key(&key) {
            self.touch(key);
            return Ok(true);
        }
        if let Some(error) = self.prefetch_failures.remove(&key) {
            return Err(error);
        }
        let prefetch_key = PrefetchKey {
            generation: self.prefetch_worker.generation(),
            segment: key,
        };
        if self.prefetch_inflight.contains(&prefetch_key)
            && (self.prefetch_inflight.len() == 1
                || self.prefetch_worker.active_key() == Some(prefetch_key))
        {
            return Ok(false);
        }

        // A direct user request must not wait behind speculative work. Advancing
        // the generation cheaply discards queued look-ahead requests; a segment
        // already being compiled finishes normally, then the worker immediately
        // picks up this destination.
        self.prefetch_worker.invalidate();
        self.prefetch_inflight.clear();
        self.prefetch_failures.clear();
        self.queue_prefetch(key)?;
        Ok(false)
    }

    fn invalidate_layout(&mut self, fraction: f32) -> Result<(), ReaderError> {
        self.layout_engine.set_page_text_start(None);
        self.prefetch_worker.invalidate();
        self.prefetch_inflight.clear();
        self.prefetch_failures.clear();
        let current_section = self.repository.load(self.current_section)?;
        self.current_segment = self
            .current_segment
            .min(current_section.segments.len().saturating_sub(1));
        self.cache.clear();
        self.lru.clear();
        let key = self.current_key();
        let segment = compile_segment(
            self.repository.as_ref(),
            self.source.as_ref(),
            current_section,
            key,
            self.viewport,
            &self.style,
            &mut self.layout_engine,
            &self.display_compiler,
        )?;
        self.cache.insert(key, Arc::new(segment));
        self.touch(key);
        let count = self.current_page_count();
        self.current_page = page_for_fraction(fraction, count);
        Ok(())
    }

    fn queue_prefetch(&mut self, segment: SegmentKey) -> Result<(), ReaderError> {
        self.reuse_continuous_segment(segment);
        let key = PrefetchKey {
            generation: self.prefetch_worker.generation(),
            segment,
        };
        if self.cache.contains_key(&segment) || self.prefetch_inflight.contains(&key) {
            return Ok(());
        }
        self.prefetch_worker.send(PrefetchRequest {
            key: segment,
            page_text_start: self.layout_engine.page_text_start().cloned(),
            viewport: self.viewport,
            style: self.style.clone(),
            generation: key.generation,
        })?;
        self.prefetch_inflight.insert(key);
        Ok(())
    }

    fn poll_prefetch(&mut self) -> Result<(), ReaderError> {
        loop {
            match self.prefetch_worker.try_recv() {
                Ok(result) => self.install_prefetch(result),
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) if self.prefetch_inflight.is_empty() => {
                    return Ok(());
                }
                Err(TryRecvError::Disconnected) => {
                    return Err(ReaderError::PrefetchWorkerStopped);
                }
            }
        }
    }

    fn wait_for_segment(&mut self, segment: SegmentKey) -> Result<(), ReaderError> {
        let key = PrefetchKey {
            generation: self.prefetch_worker.generation(),
            segment,
        };
        while self.prefetch_inflight.contains(&key) {
            let result = self.prefetch_worker.recv()?;
            self.install_prefetch(result);
        }
        if let Some(error) = self.prefetch_failures.remove(&segment) {
            return Err(error);
        }
        Ok(())
    }

    fn install_prefetch(&mut self, result: PrefetchResult) {
        let key = PrefetchKey {
            generation: result.generation,
            segment: result.key,
        };
        self.prefetch_inflight.remove(&key);
        if result.generation != self.prefetch_worker.generation() {
            return;
        }
        let segment = match result.segment {
            Ok(segment) => segment,
            Err(error) => {
                self.prefetch_failures.insert(result.key, error);
                return;
            }
        };
        // A concurrent navigation may already have materialized this key.
        // Retain its display-list identity for pinned scrolling viewports.
        if let std::collections::hash_map::Entry::Vacant(entry) = self.cache.entry(result.key) {
            entry.insert(segment);
            self.touch(result.key);
            self.evict();
        }
        self.touch(self.current_key());
    }

    fn current_page_count(&self) -> usize {
        self.cache
            .get(&self.current_key())
            .map_or(0, |segment| segment.pages.len())
    }

    fn current_key(&self) -> SegmentKey {
        SegmentKey {
            section_index: self.current_section,
            segment_index: self.current_segment,
        }
    }

    fn current_section_data(&self) -> &Arc<PreparedSection> {
        &self
            .cache
            .get(&self.current_key())
            .expect("current layout segment must remain cached")
            .section
    }

    fn touch(&mut self, key: SegmentKey) {
        self.lru.retain(|cached| *cached != key);
        self.lru.push_back(key);
    }

    fn evict(&mut self) {
        // Newly requested navigation/layout must remain available to its caller,
        // even when that one segment exceeds a budget. Pages retained by a
        // scroll/focus reading unit are pinned until the desktop releases them.
        let newest = self.lru.back().copied();
        for _ in 0..self.lru.len() {
            let memory = self.cache_stats();
            if self.cache.len() <= self.cache_capacity
                && memory.layout_bytes <= self.cache_policy.layout_bytes
                && memory.raster_bytes <= self.cache_policy.raster_bytes
            {
                break;
            }
            let Some(candidate) = self.lru.pop_front() else {
                break;
            };
            let pinned = self.cache.get(&candidate).is_some_and(|segment| {
                segment.pages.iter().any(|page| Arc::strong_count(page) > 1)
                    || segment.continuous_unit.as_ref().is_some_and(|unit| {
                        unit.layouts.iter().any(|(_, layout)| {
                            layout.pages.iter().any(|page| Arc::strong_count(page) > 1)
                        })
                    })
            });
            if candidate == self.current_key() || Some(candidate) == newest || pinned {
                self.lru.push_back(candidate);
                continue;
            }
            self.cache.remove(&candidate);
        }
    }

    /// Applied by the host when device memory or foreground state changes.
    pub fn set_cache_policy(&mut self, policy: ReaderCachePolicy) {
        self.cache_policy = ReaderCachePolicy {
            layout_bytes: policy.layout_bytes.max(1024 * 1024),
            raster_bytes: policy.raster_bytes.max(1024 * 1024),
            prefetch_distance: policy.prefetch_distance.min(PREFETCH_DISTANCE),
        };
        self.evict();
    }

    pub fn cache_stats(&self) -> ReaderCacheStats {
        let mut stats = ReaderCacheStats {
            segments: self.cache.len(),
            ..Default::default()
        };
        let mut sections = HashSet::new();
        let mut images = HashSet::new();
        let mut pages = HashSet::new();
        let mut layouts = HashSet::new();
        let mut pinned_sections = HashSet::new();
        let mut pinned_images = HashSet::new();
        let current_unit = self.current_continuous_unit();
        let mut segment_ids = HashSet::new();
        let cached_layouts = self.cache.iter().flat_map(|(key, segment)| {
            std::iter::once((*key, segment.layout.as_ref())).chain(
                segment.continuous_unit.iter().flat_map(|unit| {
                    unit.layouts
                        .iter()
                        .map(|(key, layout)| (*key, layout.as_ref()))
                }),
            )
        });
        for (key, segment) in cached_layouts {
            if !segment_ids.insert(segment as *const SegmentLayout as usize) {
                continue;
            }
            let active = key == self.current_key()
                || current_unit.is_some_and(|unit| {
                    unit.layouts.iter().any(|(candidate, _)| *candidate == key)
                });
            if sections.insert(Arc::as_ptr(&segment.section) as usize) {
                stats.layout_bytes += segment.section.estimated_bytes;
            }
            if (active || segment.pages.iter().any(|page| Arc::strong_count(page) > 1))
                && pinned_sections.insert(Arc::as_ptr(&segment.section) as usize)
            {
                stats.pinned_bytes += segment.section.estimated_bytes;
            }
            for page in &segment.pages {
                if !pages.insert(Arc::as_ptr(page) as usize) {
                    continue;
                }
                let bytes = page.accumulate_layout_bytes(&mut layouts);
                stats.layout_bytes += bytes;
                let pinned = active || Arc::strong_count(page) > 1;
                if pinned {
                    stats.pinned_bytes += bytes;
                }
                for (id, len) in page.raster_allocations() {
                    if images.insert(id) {
                        stats.raster_bytes += len;
                    }
                    if pinned && pinned_images.insert(id) {
                        stats.pinned_bytes += len;
                    }
                }
            }
        }
        stats.segments = segment_ids.len();
        stats
    }

    fn moved(&self) -> NavigationResult {
        NavigationResult {
            outcome: NavigationOutcome::Moved,
            snapshot: self.snapshot(),
        }
    }

    fn moved_to_toc_target(&self, target: &PublicationUrl) -> NavigationResult {
        let mut snapshot = self.snapshot();
        if let Some(item) = self
            .toc_items
            .iter()
            .find(|item| item.target.as_ref() == Some(target))
        {
            snapshot.active_toc_id = Some(item.id.clone());
            snapshot.active_toc_path.clone_from(&item.ancestors);
            if item.has_children {
                snapshot.active_toc_path.push(item.id.clone());
            }
        }
        NavigationResult {
            outcome: NavigationOutcome::Moved,
            snapshot,
        }
    }

    fn boundary(&self) -> NavigationResult {
        NavigationResult {
            outcome: NavigationOutcome::Boundary,
            snapshot: self.snapshot(),
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "viewport-bounded renderer coordinates"
)]
fn crop_reading_unit_pages(
    mut pages: Vec<ReaderSectionPage>,
    ranges: &[SourceRange],
) -> Vec<ReaderSectionPage> {
    let visible = pages
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            entry
                .page
                .source_content_bounds(ranges)
                .map(|bounds| (index, bounds.y0 as f32, bounds.y1 as f32))
        })
        .collect::<Vec<_>>();
    let (Some((first, first_top, _)), Some((last, _, last_bottom))) =
        (visible.first().copied(), visible.last().copied())
    else {
        return pages;
    };
    pages = pages.drain(first..=last).collect();
    if let Some(page) = pages.first_mut() {
        page.visible_top = Some(first_top);
    }
    if let Some(page) = pages.last_mut() {
        page.visible_bottom = Some(last_bottom);
    }
    pages
}

fn compile_segment(
    repository: &SectionRepository,
    source: &dyn BookSource,
    section: Arc<PreparedSection>,
    key: SegmentKey,
    viewport: LayoutViewport,
    style: &ReaderStyle,
    layout_engine: &mut LayoutEngine,
    display_compiler: &DisplayListCompiler,
) -> Result<CachedSegment, ReaderError> {
    let fragment = section
        .segments
        .get(key.segment_index)
        .ok_or(ReaderError::SegmentOutOfBounds {
            section: key.section_index,
            segment: key.segment_index,
        })?
        .fragment_range
        .start;
    let unit_index = section
        .reading_units
        .iter()
        .position(|unit| unit.fragment_range.contains(&fragment))
        .unwrap_or(0);
    let layout = Arc::new(compile_segment_layout(
        source,
        section.clone(),
        key,
        viewport,
        style,
        layout_engine,
        display_compiler,
    )?);
    let parts =
        continuous_reading_unit_parts(repository, source.book(), key.section_index, unit_index)?;
    if parts.len() <= 1 {
        return Ok(CachedSegment {
            layout,
            continuous_unit: None,
        });
    }
    let mut layouts = Vec::new();
    for part in &parts {
        let unit = &part.section.reading_units[part.unit_index];
        for (segment_index, segment) in part.section.segments.iter().enumerate() {
            if segment.fragment_range.start >= unit.fragment_range.end
                || unit.fragment_range.start >= segment.fragment_range.end
            {
                continue;
            }
            let part_key = SegmentKey {
                section_index: part.section_index,
                segment_index,
            };
            let part_layout = if part_key == key {
                layout.clone()
            } else {
                Arc::new(compile_segment_layout(
                    source,
                    part.section.clone(),
                    part_key,
                    viewport,
                    style,
                    layout_engine,
                    display_compiler,
                )?)
            };
            layouts.push((part_key, part_layout));
        }
    }
    Ok(CachedSegment {
        layout,
        continuous_unit: Some(Arc::new(ContinuousReadingUnit { parts, layouts })),
    })
}

fn continuous_reading_unit_parts(
    repository: &SectionRepository,
    book: &Book,
    section_index: usize,
    unit_index: usize,
) -> Result<Vec<ReadingUnitPart>, ReaderError> {
    let continuation = |index: usize| {
        book.sections.get(index).is_some_and(|section| {
            section.linear
                && !section.is_note_section()
                && section
                    .properties
                    .iter()
                    .any(|property| property == rebook_publication::CONTINUATION_SECTION_PROPERTY)
        })
    };
    if !continuation(section_index) && !continuation(section_index + 1) {
        return Ok(Vec::new());
    }
    let mut owner = section_index;
    let mut section = repository.load(owner)?;
    let mut unit = unit_index;
    while owner > 0
        && continuation(owner)
        && unit == 0
        && section
            .reading_units
            .first()
            .is_some_and(|unit| unit.start.is_none())
        && book.sections[owner - 1].linear
        && !book.sections[owner - 1].is_note_section()
    {
        owner -= 1;
        section = repository.load(owner)?;
        unit = section.reading_units.len().saturating_sub(1);
    }
    let mut parts = vec![ReadingUnitPart {
        section_index: owner,
        unit_index: unit,
        section,
    }];
    loop {
        let last = parts.last().expect("continuous unit has an owner");
        let next = last.section_index + 1;
        if last.unit_index + 1 < last.section.reading_units.len() || !continuation(next) {
            break;
        }
        let section = repository.load(next)?;
        if !section
            .reading_units
            .first()
            .is_some_and(|unit| unit.start.is_none())
        {
            break;
        }
        parts.push(ReadingUnitPart {
            section_index: next,
            unit_index: 0,
            section,
        });
    }
    Ok(parts)
}

fn compile_segment_layout(
    source: &dyn BookSource,
    section: Arc<PreparedSection>,
    key: SegmentKey,
    viewport: LayoutViewport,
    style: &ReaderStyle,
    layout_engine: &mut LayoutEngine,
    display_compiler: &DisplayListCompiler,
) -> Result<SegmentLayout, ReaderError> {
    let segment =
        section
            .segments
            .get(key.segment_index)
            .ok_or(ReaderError::SegmentOutOfBounds {
                section: key.section_index,
                segment: key.segment_index,
            })?;
    let fragments = section.fragments[segment.fragment_range.clone()]
        .iter()
        .map(|fragment| fragment.blocks.as_slice())
        .collect::<Vec<_>>();
    let layout = match layout_engine.layout_fixed_document(source, key.section_index, viewport, style)? {
        Some(fixed) => fixed,
        None => layout_engine.layout_fragments(source, &fragments, viewport, style)?,
    };
    let visible_pages = layout.visible_pages;
    let continuation_offset_x = layout.continuation_offset_x;
    let anchor_pages = section.fragments[segment.fragment_range.clone()]
        .iter()
        .flat_map(|fragment| &fragment.anchors)
        .filter_map(|anchor| {
            layout
                .pages
                .iter()
                .position(|page| {
                    page.items.iter().any(|item| match item {
                        PageItem::Fixed(_) => true,
                        PageItem::Text(placement) => placement
                            .sources()
                            .any(|range| source_range_contains(range, &anchor.source)),
                        PageItem::Quote(placement) => placement
                            .sources
                            .iter()
                            .any(|range| source_range_contains(range, &anchor.source)),
                        PageItem::Table(placement) => placement.cells.iter().any(|cell| {
                            cell.text
                                .as_ref()
                                .and_then(|text| text.source.as_ref())
                                .is_some_and(|range| source_range_contains(range, &anchor.source))
                        }),
                        PageItem::Image(placement) => placement
                            .source
                            .as_ref()
                            .is_some_and(|range| source_range_contains(range, &anchor.source)),
                        PageItem::Separator(_) | PageItem::FigureBody(_) => false,
                    })
                })
                .map(|page| (anchor.fragment.clone(), page))
        })
        .collect();
    let pages = {
        let _timing = rebook_layout::timing::stage(rebook_layout::timing::TimingStage::DisplayList);
        layout
            .pages
            .iter()
            .map(|page| Arc::new(display_compiler.compile(page)))
            .collect()
    };
    Ok(SegmentLayout {
        section,
        pages,
        anchor_pages,
        visible_pages,
        continuation_offset_x,
    })
}

fn prepare_section(
    section: Section,
    layout_boundaries: &HashSet<String>,
    reading_boundaries: &[Option<String>],
) -> PreparedSection {
    let Section {
        blocks, anchors, ..
    } = section;
    let section_text = blocks.iter().map(block_text_len).sum::<usize>();
    let use_layout_boundaries = section_text >= LARGE_SECTION_TEXT_BUDGET;
    let boundary_sources = anchors
        .iter()
        .filter(|anchor| {
            (use_layout_boundaries && layout_boundaries.contains(&anchor.fragment))
                || reading_boundaries
                    .iter()
                    .any(|fragment| fragment.as_deref() == Some(&anchor.fragment))
        })
        .map(|anchor| anchor.source.clone())
        .collect::<Vec<_>>();
    let fragments = fragment_section_blocks(blocks, &boundary_sources);
    let (fragments, resolved_anchors) = resolve_fragment_anchors(fragments, anchors);
    let reading_units = build_reading_units(&resolved_anchors, reading_boundaries, &fragments);
    let reading_unit_starts = reading_units
        .iter()
        .map(|unit| unit.fragment_range.start)
        .collect::<HashSet<_>>();
    let (segments, anchor_segments) = build_layout_segments(
        &resolved_anchors,
        layout_boundaries,
        use_layout_boundaries,
        &reading_unit_starts,
        fragments.len(),
    );

    // Build once on the section worker. Navigation then looks up the exact
    // child node without walking whole figures/tables on every search click.
    let mut source_fragments: HashMap<String, Vec<(Range<u64>, usize)>> = HashMap::new();
    let mut source_order = HashMap::new();
    for (index, fragment) in fragments.iter().enumerate() {
        let mut ranges = Vec::new();
        for block in &fragment.blocks {
            append_block_geometry_sources(block, &mut ranges);
        }
        for range in ranges {
            let order = source_order.len();
            source_order
                .entry(range.start.node.clone())
                .or_insert(order);
            let end = if range.start.node == range.end.node {
                range.end.text_offset
            } else {
                range.start.text_offset.saturating_add(1)
            };
            let entry = (range.start.text_offset..end, index);
            let entries = source_fragments.entry(range.start.node).or_default();
            if !entries.contains(&entry) {
                entries.push(entry);
            }
        }
    }
    let index_bytes = source_fragments.capacity()
        * std::mem::size_of::<(String, Vec<(Range<u64>, usize)>)>()
        + source_fragments
            .iter()
            .map(|(node, entries)| {
                node.capacity() + entries.capacity() * std::mem::size_of::<(Range<u64>, usize)>()
            })
            .sum::<usize>();
    PreparedSection {
        estimated_bytes: index_bytes
            + source_order
                .iter()
                .map(|(n, _)| n.len() + std::mem::size_of::<(String, usize)>())
                .sum::<usize>()
            + section_text.saturating_mul(4)
            + fragments
                .iter()
                .map(|fragment| fragment.blocks.len() * std::mem::size_of::<Block>())
                .sum::<usize>()
            + fragments.len() * std::mem::size_of::<ContentFragment>()
            + segments.len() * std::mem::size_of::<LayoutSegment>(),
        fragments,
        segments,
        anchor_segments,
        reading_units,
        source_fragments,
        source_order,
        toc_targets: HashMap::new(),
    }
}

// Pagination can split a long authored text block into budgeted fragments.
// Restore its identity, margins and full text before exposing focus content.
fn append_snapshot_block(blocks: &mut Vec<Block>, block: &Block) {
    if let Block::Text(next) = block
        && let Some(Block::Text(previous)) = blocks.last_mut()
        && let (Some(left), Some(right)) = (&mut previous.source, &next.source)
        && left.start.spine == left.end.spine
        && left.start.node == left.end.node
        && right.start.spine == right.end.spine
        && right.start.node == right.end.node
        && left.end == right.start
        && left.start.text_offset < left.end.text_offset
    {
        previous.content.extend(next.content.iter().cloned());
        previous.style.margin_after = next.style.margin_after;
        left.end = right.end.clone();
        return;
    }
    blocks.push(block.clone());
}

fn build_reading_units(
    resolved_anchors: &[(String, usize)],
    reading_boundaries: &[Option<String>],
    fragments: &[ContentFragment],
) -> Vec<ReadingUnit> {
    let resolved = resolved_anchors
        .iter()
        .map(|(fragment, index)| (fragment.as_str(), *index))
        .collect::<HashMap<_, _>>();
    let mut starts = reading_boundaries
        .iter()
        .filter_map(|fragment| {
            let Some(fragment) = fragment else {
                return Some((0, None));
            };
            let index = resolved.get(fragment.as_str()).copied()?;
            let source = fragments
                .get(index)?
                .anchors
                .iter()
                .find(|anchor| anchor.fragment == *fragment)?
                .source
                .clone();
            Some((index, Some(source)))
        })
        .collect::<Vec<_>>();
    // An actual heading at offset zero wins over a synthetic continuation
    // boundary at the same offset; there is no preceding prose to attach.
    starts.sort_by_key(|(index, source)| (*index, source.is_none()));
    starts.dedup_by(|left, right| left.0 == right.0 || left.1 == right.1);

    if starts.is_empty() {
        return vec![ReadingUnit {
            fragment_range: 0..fragments.len(),
            start: None,
        }];
    }

    let mut units = starts
        .iter()
        .enumerate()
        .map(|(index, (start_fragment, start))| ReadingUnit {
            fragment_range: if index == 0 { 0 } else { *start_fragment }
                ..starts
                    .get(index + 1)
                    .map_or(fragments.len(), |(next, _)| *next),
            start: start.clone(),
        })
        .collect::<Vec<_>>();

    // A navigable chapter/parent anchor can precede its first child while only
    // contributing headings. It is not a useful standalone reading step: fold
    // it into the following subsection. Images and tables remain activatable,
    // so illustrated preludes are deliberately kept independent.
    let mut index = 0;
    while index + 1 < units.len() {
        if reading_unit_has_activatable_content(&units[index], fragments) {
            index += 1;
            continue;
        }
        let start = units[index].fragment_range.start;
        units[index + 1].fragment_range.start = start;
        units.remove(index);
    }
    units
}

fn reading_unit_has_activatable_content(unit: &ReadingUnit, fragments: &[ContentFragment]) -> bool {
    fragments[unit.fragment_range.clone()]
        .iter()
        .flat_map(|fragment| &fragment.blocks)
        .any(|block| match block {
            Block::Text(text) => !text.kind.is_heading() && block_text_len(block) > 0,
            Block::Quote(_) | Block::Image(_) | Block::Figure(_) | Block::Table(_) => true,
            Block::Note(_) | Block::Separator(_) | Block::LineBreak | Block::PageBreak => false,
        })
}

fn fragment_section_blocks(
    blocks: Vec<Block>,
    boundary_sources: &[SourceAnchor],
) -> Vec<ContentFragment> {
    let mut block_groups = Vec::<Vec<Block>>::new();
    let mut current = Vec::new();
    let mut current_text = 0_usize;

    let flush =
        |current: &mut Vec<Block>, current_text: &mut usize, block_groups: &mut Vec<Vec<Block>>| {
            if !current.is_empty() {
                block_groups.push(std::mem::take(current));
                *current_text = 0;
            }
        };

    let mut append = |pieces: Vec<Block>| {
        // A TOC anchor commonly targets the title, after its separate ordinal.
        // Keep the semantic pair atomic for both TOC and budget boundaries so
        // layout can compose it and focus reading cannot leave the ordinal behind.
        let starts_layout_segment = !current.is_empty()
            && pieces.iter().any(|piece| {
                boundary_sources.iter().any(|anchor| block_contains_source_anchor(piece, anchor))
            });
        let text_len = pieces.iter().map(block_text_len).sum::<usize>();
        if starts_layout_segment
            || (!current.is_empty()
                && (current.len().saturating_add(pieces.len()) > FRAGMENT_BLOCK_BUDGET
                    || current_text.saturating_add(text_len) > FRAGMENT_TEXT_BUDGET))
        {
            flush(&mut current, &mut current_text, &mut block_groups);
        }
        current_text = current_text.saturating_add(text_len);
        current.extend(pieces);
        if current.len() >= FRAGMENT_BLOCK_BUDGET || current_text >= FRAGMENT_TEXT_BUDGET {
            flush(&mut current, &mut current_text, &mut block_groups);
        }
    };

    let mut blocks = blocks.into_iter().peekable();
    while let Some(block) = blocks.next() {
        let heading_pair = matches!(
            (&block, blocks.peek()),
            (Block::Text(ordinal), Some(Block::Text(title)))
                if matches!(ordinal.kind, TextBlockKind::HeadingOrdinal(level)
                    if title.kind == TextBlockKind::Heading(level))
        );
        if heading_pair {
            append(vec![block, blocks.next().expect("peeked heading title")]);
        } else {
            match block {
                Block::Text(text) => {
                    for piece in split_text_block(text) {
                        append(vec![Block::Text(piece)]);
                    }
                }
                block => append(vec![block]),
            }
        }
    }
    flush(&mut current, &mut current_text, &mut block_groups);
    if block_groups.is_empty() {
        block_groups.push(Vec::new());
    }

    block_groups
        .into_iter()
        .map(|blocks| ContentFragment {
            blocks,
            anchors: Vec::new(),
        })
        .collect()
}

fn resolve_fragment_anchors(
    mut fragments: Vec<ContentFragment>,
    anchors: Vec<SectionAnchor>,
) -> (Vec<ContentFragment>, Vec<(String, usize)>) {
    // Large KF8 documents can have tens of thousands of blocks and anchors.
    // Resolve each anchor against only its node's ranges, retaining the old
    // first-containing-fragment rule for split paragraphs and nested media.
    let mut by_node: HashMap<String, Vec<(SourceRange, usize)>> = HashMap::new();
    for (index, fragment) in fragments.iter().enumerate() {
        let mut ranges = Vec::new();
        for block in &fragment.blocks {
            append_block_geometry_sources(block, &mut ranges);
        }
        for range in ranges {
            by_node
                .entry(range.start.node.clone())
                .or_default()
                .push((range, index));
        }
    }
    let mut resolved_anchors = Vec::with_capacity(anchors.len());
    for anchor in anchors {
        let fragment_index = by_node
            .get(&anchor.source.node)
            .and_then(|entries| {
                entries.iter().find_map(|(range, index)| {
                    source_range_contains(range, &anchor.source).then_some(*index)
                })
            })
            .unwrap_or(0);
        resolved_anchors.push((anchor.fragment.clone(), fragment_index));
        fragments[fragment_index].anchors.push(anchor);
    }
    (fragments, resolved_anchors)
}

fn build_layout_segments(
    resolved_anchors: &[(String, usize)],
    layout_boundaries: &HashSet<String>,
    use_layout_boundaries: bool,
    reading_unit_starts: &HashSet<usize>,
    fragment_count: usize,
) -> (Vec<LayoutSegment>, HashMap<String, usize>) {
    let mut segment_starts = resolved_anchors
        .iter()
        .filter(|(fragment, _)| use_layout_boundaries && layout_boundaries.contains(fragment))
        .map(|(_, fragment_index)| *fragment_index)
        .collect::<Vec<_>>();
    segment_starts.extend(reading_unit_starts.iter().copied());
    segment_starts.push(0);
    segment_starts.sort_unstable();
    segment_starts.dedup();
    let segments = segment_starts
        .iter()
        .enumerate()
        .map(|(index, start)| LayoutSegment {
            fragment_range: *start
                ..segment_starts
                    .get(index + 1)
                    .copied()
                    .unwrap_or(fragment_count),
        })
        .collect::<Vec<_>>();
    let anchor_segments = resolved_anchors
        .iter()
        .map(|(fragment, fragment_index)| {
            let segment_index = segment_starts
                .partition_point(|start| *start <= *fragment_index)
                .saturating_sub(1);
            (fragment.clone(), segment_index)
        })
        .collect();
    (segments, anchor_segments)
}

fn build_fixed_reading_units(
    source: &dyn BookSource,
    toc_items: &[TocViewItem],
    section_indices_by_path: &HashMap<String, usize>,
) -> Option<Vec<FixedReadingUnit>> {
    if source.book().metadata.layout != RenditionLayout::PrePaginated {
        return None;
    }
    let section_count = source.book().sections.len();
    let mut starts = if source.table_of_contents_origin() == TableOfContentsOrigin::Fallback
        || toc_items.is_empty()
    {
        // A mechanical PDF TOC contains one entry per physical page. Preserve
        // that behavior when no authored/generated semantic outline exists.
        (0..section_count).collect::<Vec<_>>()
    } else {
        toc_items
            .iter()
            .filter_map(|item| item.target.as_ref())
            .filter_map(|target| section_indices_by_path.get(target.path()))
            .copied()
            .collect::<Vec<_>>()
    };
    starts.push(0);
    starts.sort_unstable();
    starts.dedup();
    Some(
        starts
            .iter()
            .enumerate()
            .filter_map(|(index, start)| {
                let end = starts.get(index + 1).copied().unwrap_or(section_count);
                (*start < end).then_some(FixedReadingUnit {
                    section_range: *start..end,
                })
            })
            .collect(),
    )
}

fn split_text_block(block: TextBlock) -> Vec<TextBlock> {
    let content_len = inline_content_len(&block.content);
    if content_len <= FRAGMENT_TEXT_BUDGET {
        return vec![block];
    }

    let TextBlock {
        kind,
        content,
        style,
        source,
    } = block;
    let content_parts = split_inline_content(content);
    let part_count = content_parts.len();
    let mut source_offset = 0_usize;
    content_parts
        .into_iter()
        .enumerate()
        .map(|(index, (content, length))| {
            let mut part_style = style.clone();
            let part_kind = if index > 0
                && matches!(kind, rebook_publication::TextBlockKind::ListItem { .. })
            {
                rebook_publication::TextBlockKind::Paragraph
            } else {
                kind
            };
            if index > 0 {
                part_style.margin_before = 0.0;
                part_style.indent = 0.0;
            }
            if index + 1 < part_count {
                part_style.margin_after = 0.0;
            }
            let part_source = source
                .as_ref()
                .map(|range| slice_source_range(range, source_offset, source_offset + length));
            source_offset += length;
            TextBlock {
                kind: part_kind,
                content,
                style: part_style,
                source: part_source,
            }
        })
        .collect()
}

fn split_inline_content(content: Vec<Inline>) -> Vec<(Vec<Inline>, usize)> {
    let mut parts = Vec::new();
    let mut current = Vec::new();
    let mut current_len = 0_usize;

    let flush = |current: &mut Vec<Inline>,
                 current_len: &mut usize,
                 parts: &mut Vec<(Vec<Inline>, usize)>| {
        if !current.is_empty() {
            parts.push((std::mem::take(current), *current_len));
            *current_len = 0;
        }
    };

    for inline in content {
        match inline {
            Inline::Ruby(run) => {
                let length: usize = run.base.iter().map(|r| r.text.chars().count()).sum();
                if current_len > 0 && current_len.saturating_add(length) > FRAGMENT_TEXT_BUDGET {
                    flush(&mut current, &mut current_len, &mut parts);
                }
                current_len += length;
                current.push(Inline::Ruby(run));
            }
            Inline::Break => {
                if current_len >= FRAGMENT_TEXT_BUDGET {
                    flush(&mut current, &mut current_len, &mut parts);
                }
                current.push(Inline::Break);
                current_len += 1;
            }
            Inline::Text(run) => {
                let TextRun { text, style, link } = run;
                let mut remaining = text.as_str();
                while !remaining.is_empty() {
                    if current_len >= FRAGMENT_TEXT_BUDGET {
                        flush(&mut current, &mut current_len, &mut parts);
                    }
                    let capacity = FRAGMENT_TEXT_BUDGET - current_len;
                    let split_at = byte_index_after_chars(remaining, capacity);
                    let (slice, rest) = remaining.split_at(split_at);
                    current.push(Inline::Text(TextRun {
                        text: slice.to_owned(),
                        style,
                        link: link.clone(),
                    }));
                    current_len += slice.chars().count();
                    remaining = rest;
                }
            }
            Inline::Math(run) => {
                let length = run.source_char_len();
                if current_len > 0 && current_len.saturating_add(length) > FRAGMENT_TEXT_BUDGET {
                    flush(&mut current, &mut current_len, &mut parts);
                }
                current_len += length;
                current.push(Inline::Math(run));
            }
            Inline::Image(run) => current.push(Inline::Image(run)),
        }
    }
    flush(&mut current, &mut current_len, &mut parts);
    parts
}

fn byte_index_after_chars(text: &str, count: usize) -> usize {
    text.char_indices()
        .nth(count)
        .map_or(text.len(), |(index, _)| index)
}

fn slice_source_range(range: &SourceRange, start: usize, end: usize) -> SourceRange {
    if range.start.spine == range.end.spine && range.start.node == range.end.node {
        let offset = |value: usize| {
            range
                .start
                .text_offset
                .saturating_add(u64::try_from(value).unwrap_or(u64::MAX))
                .min(range.end.text_offset)
        };
        SourceRange {
            start: SourceAnchor {
                spine: range.start.spine.clone(),
                node: range.start.node.clone(),
                text_offset: offset(start),
            },
            end: SourceAnchor {
                spine: range.end.spine.clone(),
                node: range.end.node.clone(),
                text_offset: offset(end),
            },
        }
    } else {
        range.clone()
    }
}

fn inline_content_len(content: &[Inline]) -> usize {
    content
        .iter()
        .map(|inline| match inline {
            Inline::Ruby(run) => run.base.iter().map(|r| r.text.chars().count()).sum(),
            Inline::Text(run) => run.text.chars().count(),
            Inline::Math(run) => run.source_char_len(),
            Inline::Image(_) => 0,
            Inline::Break => 1,
        })
        .sum()
}

fn block_text_len(block: &Block) -> usize {
    match block {
        Block::Text(block) => inline_content_len(&block.content),
        Block::Quote(quote) => quote
            .body
            .iter()
            .chain(quote.attribution.iter())
            .map(|block| inline_content_len(&block.content))
            .sum(),
        Block::Table(table) => table
            .text_blocks()
            .map(|text| inline_content_len(&text.content))
            .sum(),
        Block::Figure(figure) => figure.text_blocks()
            .map(|caption| inline_content_len(&caption.content))
            .sum(),
        Block::Note(note) => note.blocks.iter().map(block_text_len).sum(),
        Block::Image(_) | Block::Separator(_) | Block::LineBreak | Block::PageBreak => 0,
    }
}

fn append_visible_text_fragments(
    fragments: &mut Vec<ReaderVisibleTextFragment>,
    position: ReaderPosition,
    page: &PageDisplayList,
) {
    for region_index in 0..page.text_region_count() {
        let Some(visible_range) = page.text_region_visible_range(region_index) else {
            continue;
        };
        let Some(fragment) = page.selection_fragment(region_index, visible_range) else {
            continue;
        };
        if fragment.quote.trim().is_empty() {
            continue;
        }
        fragments.push(ReaderVisibleTextFragment {
            position,
            range: fragment.range,
            text: fragment.quote,
        });
    }
}

// Composite ranges can span several nodes; retained text geometry resolves
// individual node ranges. Include children when calculating subsection clips,
// otherwise a leading/trailing quote, table or figure can disappear.
fn append_block_geometry_sources(block: &Block, ranges: &mut Vec<SourceRange>) {
    ranges.extend(block_source(block).cloned());
    match block {
        Block::Quote(quote) => ranges.extend(
            quote
                .body
                .iter()
                .chain(quote.attribution.iter())
                .filter_map(|text| text.source.clone()),
        ),
        Block::Table(table) => {
            ranges.extend(table.text_blocks().filter_map(|text| text.source.clone()))
        }
        Block::Figure(figure) => {
            for child in &figure.body { append_block_geometry_sources(child, ranges); }
            ranges.extend(
                figure
                    .images
                    .iter()
                    .filter_map(|image| image.source.clone()),
            );
            ranges.extend(figure.captions.iter().filter_map(|caption| caption.source.clone()));
        }
        Block::Note(note) => {
            for child in &note.blocks {
                append_block_geometry_sources(child, ranges);
            }
        }
        _ => {}
    }
}

fn block_source(block: &Block) -> Option<&SourceRange> {
    match block {
        Block::Text(block) => block.source.as_ref(),
        Block::Quote(block) => block.source.as_ref(),
        Block::Table(block) => block.source.as_ref(),
        Block::Image(block) => block.source.as_ref(),
        Block::Figure(block) => block.source.as_ref(),
        Block::Note(block) => block.source.as_ref(),
        Block::Separator(_) | Block::LineBreak | Block::PageBreak => None,
    }
}

// A composite's outer range only records its first and last node. Search,
// saved locations and reading units must also resolve each retained child.
fn block_contains_source_anchor(block: &Block, anchor: &SourceAnchor) -> bool {
    if block_source(block).is_some_and(|range| source_range_contains(range, anchor)) {
        return true;
    }
    let text_contains = |text: &TextBlock| text.source.as_ref()
        .is_some_and(|range| source_range_contains(range, anchor));
    match block {
        Block::Quote(quote) => quote.body.iter().chain(quote.attribution.iter()).any(text_contains),
        Block::Table(table) => table.text_blocks().any(text_contains),
        Block::Figure(figure) => figure.body.iter().any(|child| block_contains_source_anchor(child, anchor))
            || figure.images.iter().any(|image| image.source.as_ref()
                .is_some_and(|range| source_range_contains(range, anchor)))
            || figure.captions.iter().any(text_contains),
        Block::Note(note) => note.blocks.iter().any(|child| block_contains_source_anchor(child, anchor)),
        _ => false,
    }
}

fn source_range_contains(range: &SourceRange, anchor: &SourceAnchor) -> bool {
    if range.start.spine != anchor.spine || range.start.node != anchor.node {
        return false;
    }
    if range.start.spine != range.end.spine || range.start.node != range.end.node {
        return range.start == *anchor;
    }
    anchor.text_offset >= range.start.text_offset
        && (anchor.text_offset < range.end.text_offset
            || (range.start.text_offset == range.end.text_offset
                && anchor.text_offset == range.start.text_offset))
}

fn reader_text_hit(position: ReaderPosition, hit: PageTextHit) -> ReaderTextHit {
    ReaderTextHit {
        position,
        region_index: hit.region_index,
        byte_index: hit.byte_index,
        cluster_start: hit.cluster_start,
        cluster_end: hit.cluster_end,
    }
}

type SelectionPage = (ReaderPosition, Arc<PageDisplayList>, f32);

#[derive(Clone, Copy)]
struct SelectionBoundary {
    page: usize,
    region: usize,
    byte: usize,
}

impl SelectionBoundary {
    const fn new(page_index: usize, region_index: usize, byte_index: usize) -> Self {
        Self {
            page: page_index,
            region: region_index,
            byte: byte_index,
        }
    }
}

fn semantic_source_range(
    page: &PageDisplayList,
    hit: &ReaderTextHit,
    granularity: SelectionGranularity,
    include_trailing_boundary_punctuation: bool,
    language_hint: &str,
) -> Option<SourceRange> {
    let text = page.text_region_text(hit.region_index)?;
    let selectable = page.text_region_selectable_range(hit.region_index)?;
    let mut byte_range =
        semantic_byte_range(text, selectable.clone(), hit, granularity, language_hint)?;
    if include_trailing_boundary_punctuation && granularity == SelectionGranularity::Word {
        byte_range =
            extend_word_to_sentence_or_paragraph_end(text, selectable, byte_range, language_hint);
    }
    page.text_region_source_range(hit.region_index, byte_range)
}

fn extend_word_to_sentence_or_paragraph_end(
    text: &str,
    selectable: Range<usize>,
    word: Range<usize>,
    language_hint: &str,
) -> Range<usize> {
    let Some(source_text) = text.get(selectable.clone()) else {
        return word;
    };
    let mut punctuation_end = word.end;
    let mut has_sentence_terminal = false;
    for character in text
        .get(word.end..selectable.end)
        .unwrap_or_default()
        .chars()
    {
        if !is_selection_trailing_punctuation(character) {
            break;
        }
        punctuation_end += character.len_utf8();
        has_sentence_terminal |= is_sentence_terminal(character);
    }
    if punctuation_end > word.end && has_sentence_terminal {
        return word.start..punctuation_end;
    }
    let sentence_end = sentence_byte_ranges_with_language(source_text, language_hint)
        .into_iter()
        .find_map(|range| {
            let sentence_range = selectable.start + range.start..selectable.start + range.end;
            let trimmed = trim_whitespace_range(text, sentence_range)?;
            range_ends_with_word(text, &trimmed, &word).then_some(trimmed.end)
        });
    let paragraph_end = trim_whitespace_range(text, selectable)
        .filter(|range| range_ends_with_word(text, range, &word))
        .map(|range| range.end);
    let Some(end) = sentence_end.or(paragraph_end) else {
        return word;
    };
    let Some(trailing) = text.get(word.end..end) else {
        return word;
    };
    if trailing.is_empty() || !trailing.chars().all(is_selection_trailing_punctuation) {
        return word;
    }
    word.start..end
}

fn range_ends_with_word(text: &str, range: &Range<usize>, word: &Range<usize>) -> bool {
    text.get(range.clone())
        .and_then(|value| value.unicode_word_indices().next_back())
        .is_some_and(|(start, value)| {
            range.start + start == word.start && range.start + start + value.len() == word.end
        })
}

/// Returns whether a character terminates a sentence for semantic selection.
///
/// OCR reflow also uses this rule so page-boundary merging and sentence
/// selection agree on CJK and Latin terminal punctuation.
pub fn is_sentence_terminal(character: char) -> bool {
    matches!(character, '.' | '!' | '?' | '。' | '！' | '？' | '…' | '‥')
}

fn is_selection_trailing_punctuation(character: char) -> bool {
    matches!(
        character,
        '.' | ','
            | ';'
            | ':'
            | '!'
            | '?'
            | '\''
            | '"'
            | ')'
            | ']'
            | '}'
            | '。'
            | '，'
            | '、'
            | '；'
            | '：'
            | '！'
            | '？'
            | '…'
            | '‥'
            | '’'
            | '”'
            | '»'
            | '›'
            | '）'
            | '】'
            | '》'
            | '〉'
            | '」'
            | '』'
            | '〕'
            | '〗'
            | '〙'
            | '〛'
    )
}

fn semantic_byte_range(
    text: &str,
    selectable: Range<usize>,
    hit: &ReaderTextHit,
    granularity: SelectionGranularity,
    language_hint: &str,
) -> Option<Range<usize>> {
    let source_text = text.get(selectable.clone())?;
    if source_text.is_empty() {
        return None;
    }
    if granularity == SelectionGranularity::Paragraph {
        return Some(selectable);
    }
    let ranges = match granularity {
        SelectionGranularity::Word if source_text.chars().any(|c| matches!(c,'\u{3040}'..='\u{30ff}'|'\u{3400}'..='\u{9fff}')) => {
            let segmenter = icu_segmenter::WordSegmenter::new_dictionary(Default::default());
            let mut previous=0;
            segmenter.segment_str(source_text).filter_map(|end| {
                let start=std::mem::replace(&mut previous,end);
                source_text[start..end].chars().any(char::is_alphanumeric)
                    .then_some(selectable.start+start..selectable.start+end)
            }).collect()
        }
        SelectionGranularity::Word => source_text
            .unicode_word_indices()
            .map(|(start, word)| selectable.start + start..selectable.start + start + word.len())
            .collect::<Vec<_>>(),
        SelectionGranularity::Sentence => {
            sentence_byte_ranges_with_language(source_text, language_hint)
                .into_iter()
                .filter_map(|range| {
                    trim_whitespace_range(
                        text,
                        selectable.start + range.start..selectable.start + range.end,
                    )
                })
                .collect::<Vec<_>>()
        }
        SelectionGranularity::Free | SelectionGranularity::Paragraph => return None,
    };
    nearest_semantic_range(
        &ranges,
        hit.cluster_start.max(selectable.start)..hit.cluster_end.min(selectable.end),
        hit.byte_index.clamp(selectable.start, selectable.end),
    )
}

fn nearest_semantic_range(
    ranges: &[Range<usize>],
    cluster: Range<usize>,
    caret: usize,
) -> Option<Range<usize>> {
    ranges
        .iter()
        .min_by_key(|range| {
            if range.start < cluster.end && range.end > cluster.start {
                0
            } else if caret < range.start {
                range.start - caret
            } else {
                caret.saturating_sub(range.end)
            }
        })
        .cloned()
}

fn trim_whitespace_range(text: &str, mut range: Range<usize>) -> Option<Range<usize>> {
    while range.start < range.end {
        let character = text.get(range.start..range.end)?.chars().next()?;
        if !character.is_whitespace() {
            break;
        }
        range.start += character.len_utf8();
    }
    while range.start < range.end {
        let character = text.get(range.start..range.end)?.chars().next_back()?;
        if !character.is_whitespace() {
            break;
        }
        range.end -= character.len_utf8();
    }
    (range.start < range.end).then_some(range)
}

fn first_source_boundary(
    pages: &[SelectionPage],
    range: &SourceRange,
) -> Option<SelectionBoundary> {
    pages
        .iter()
        .enumerate()
        .find_map(|(page_index, (_, page, _))| {
            (0..page.text_region_count()).find_map(|region_index| {
                page.text_region_byte_range_for_source(region_index, range)
                    .map(|bytes| SelectionBoundary::new(page_index, region_index, bytes.start))
            })
        })
}

fn expand_paragraph_source_range(
    pages: &[SelectionPage],
    mut paragraph: SourceRange,
) -> SourceRange {
    for (_, page, _) in pages {
        for region_index in 0..page.text_region_count() {
            let Some(selectable) = page.text_region_selectable_range(region_index) else {
                continue;
            };
            let Some(candidate) = page.text_region_source_range(region_index, selectable) else {
                continue;
            };
            if candidate.start.spine != paragraph.start.spine
                || candidate.start.node != paragraph.start.node
            {
                continue;
            }
            if candidate.start.text_offset < paragraph.start.text_offset {
                paragraph.start = candidate.start;
            }
            if candidate.end.text_offset > paragraph.end.text_offset {
                paragraph.end = candidate.end;
            }
        }
    }
    paragraph
}

fn last_source_boundary(pages: &[SelectionPage], range: &SourceRange) -> Option<SelectionBoundary> {
    pages
        .iter()
        .enumerate()
        .rev()
        .find_map(|(page_index, (_, page, _))| {
            (0..page.text_region_count())
                .rev()
                .find_map(|region_index| {
                    page.text_region_byte_range_for_source(region_index, range)
                        .map(|bytes| SelectionBoundary::new(page_index, region_index, bytes.end))
                })
        })
}

fn build_reader_selection(
    pages: &[SelectionPage],
    start: SelectionBoundary,
    end: SelectionBoundary,
) -> Option<ReaderSelection> {
    let mut ranges = Vec::new();
    let mut quote = String::new();
    let mut rects = Vec::new();
    let mut previous_region: Option<(usize, usize)> = None;
    for (page_index, (position, page, offset_x)) in
        pages.iter().enumerate().take(end.page + 1).skip(start.page)
    {
        let first_region = if page_index == start.page {
            start.region
        } else {
            0
        };
        let last_region = if page_index == end.page {
            end.region
        } else {
            page.text_region_count().saturating_sub(1)
        };
        for region_index in first_region..=last_region {
            let Some(visible) = page.text_region_visible_range(region_index) else {
                continue;
            };
            let byte_start = if page_index == start.page && region_index == start.region {
                start.byte
            } else {
                visible.start
            };
            let byte_end = if page_index == end.page && region_index == end.region {
                end.byte
            } else {
                visible.end
            };
            let Some(fragment) = page.selection_fragment(region_index, byte_start..byte_end) else {
                continue;
            };
            let source_continues = ranges.last().is_some_and(|previous: &SourceRange| {
                previous.end.spine == fragment.range.start.spine
                    && previous.end.node == fragment.range.start.node
                    && previous.end.text_offset == fragment.range.start.text_offset
            });
            let joiner = previous_region.and_then(|(previous_page, previous_index)| {
                page.text_region_joiner(&pages[previous_page].1, previous_index, region_index)
            });
            if !source_continues && let Some(joiner) = joiner {
                quote.push_str(joiner);
            }
            append_selection_quote(
                &mut quote,
                &fragment.quote,
                source_continues || joiner.is_some(),
            );
            previous_region = Some((page_index, region_index));
            push_source_range(&mut ranges, fragment.range);
            rects.extend(fragment.rects.into_iter().map(|rect| ReaderSelectionRect {
                position: *position,
                x: logical_coordinate(rect.x0) + *offset_x,
                y: logical_coordinate(rect.y0),
                width: logical_coordinate(rect.width()),
                height: logical_coordinate(rect.height()),
            }));
        }
    }
    (!ranges.is_empty() && !quote.trim().is_empty() && !rects.is_empty()).then_some(
        ReaderSelection {
            ranges,
            text: quote,
            rects,
        },
    )
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "page geometry is already represented as bounded f32 layout coordinates"
)]
fn reader_image(position: ReaderPosition, hit: PageImageHit, offset_x: f32) -> ReaderImage {
    ReaderImage {
        source: hit.source,
        origin: hit.origin,
        formula: hit.formula,
        position,
        x: hit.bounds.x0 as f32 + offset_x,
        y: hit.bounds.y0 as f32,
        display_width: hit.bounds.width() as f32,
        display_height: hit.bounds.height() as f32,
        width: hit.width,
        height: hit.height,
        pixels: hit.pixels,
    }
}

fn append_selection_quote(output: &mut String, value: &str, source_continues: bool) {
    if value.is_empty() {
        return;
    }
    if !source_continues
        && !output.is_empty()
        && output
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
        && value.chars().next().is_some_and(char::is_alphanumeric)
    {
        output.push(' ');
    }
    output.push_str(value);
}

fn push_source_range(ranges: &mut Vec<SourceRange>, range: SourceRange) {
    if let Some(previous) = ranges.last_mut()
        && previous.end.spine == range.start.spine
        && previous.end.node == range.start.node
        && previous.end.text_offset >= range.start.text_offset
    {
        if range.end.text_offset > previous.end.text_offset {
            previous.end = range.end;
        }
        return;
    }
    ranges.push(range);
}

fn flatten_toc(entries: &[TocEntry]) -> Vec<TocViewItem> {
    flatten_toc_excluding_sections(entries, &HashMap::new(), &HashSet::new())
}

fn flatten_reader_toc(
    entries: &[TocEntry],
    section_indices_by_path: &HashMap<String, usize>,
    hidden_sections: &HashSet<usize>,
) -> Vec<TocViewItem> {
    if hidden_sections.is_empty() {
        flatten_toc(entries)
    } else {
        flatten_toc_excluding_sections(entries, section_indices_by_path, hidden_sections)
    }
}

fn flatten_toc_excluding_sections(
    entries: &[TocEntry],
    section_indices_by_path: &HashMap<String, usize>,
    hidden_sections: &HashSet<usize>,
) -> Vec<TocViewItem> {
    fn visible(
        entry: &TocEntry,
        section_indices_by_path: &HashMap<String, usize>,
        hidden_sections: &HashSet<usize>,
    ) -> bool {
        if entry
            .href
            .as_ref()
            .and_then(|href| section_indices_by_path.get(href.path()))
            .is_some_and(|section| hidden_sections.contains(section))
        {
            return false;
        }
        true
    }

    fn append(
        entries: &[TocEntry],
        depth: usize,
        ancestors: &[String],
        section_indices_by_path: &HashMap<String, usize>,
        hidden_sections: &HashSet<usize>,
        items: &mut Vec<TocViewItem>,
    ) {
        for (index, entry) in entries.iter().enumerate() {
            if !visible(entry, section_indices_by_path, hidden_sections) {
                continue;
            }
            let id = ancestors
                .last()
                .map_or_else(|| index.to_string(), |parent| format!("{parent}/{index}"));
            items.push(TocViewItem {
                id: id.clone(),
                label: entry.label.clone(),
                target: entry.href.clone(),
                depth,
                ancestors: ancestors.to_vec(),
                has_children: entry
                    .children
                    .iter()
                    .any(|child| visible(child, section_indices_by_path, hidden_sections)),
            });
            let mut child_ancestors = ancestors.to_vec();
            child_ancestors.push(id);
            append(
                &entry.children,
                depth + 1,
                &child_ancestors,
                section_indices_by_path,
                hidden_sections,
                items,
            );
        }
    }

    let mut items = Vec::new();
    append(
        entries,
        0,
        &[],
        section_indices_by_path,
        hidden_sections,
        &mut items,
    );
    items
}

fn hidden_sections_for_style(book: &Book, style: &ReaderStyle) -> HashSet<usize> {
    if style.typesetting.mode != TypesettingMode::Unified {
        return HashSet::new();
    }
    let hidden = book
        .sections
        .iter()
        .enumerate()
        .filter_map(|(index, section)| section.is_note_section().then_some(index))
        .collect::<HashSet<_>>();
    // A malformed publication made entirely from a notes resource must remain
    // openable. The filter only removes destinations when another readable
    // section exists to receive navigation.
    if hidden.len() == book.sections.len() {
        HashSet::new()
    } else {
        hidden
    }
}

fn first_visible_section(section_count: usize, hidden_sections: &HashSet<usize>) -> Option<usize> {
    (0..section_count).find(|index| !hidden_sections.contains(index))
}

fn nearest_visible_section(
    section_index: usize,
    section_count: usize,
    hidden_sections: &HashSet<usize>,
) -> Option<usize> {
    if section_index < section_count && !hidden_sections.contains(&section_index) {
        return Some(section_index);
    }
    (section_index + 1..section_count)
        .find(|index| !hidden_sections.contains(index))
        .or_else(|| {
            (0..section_index.min(section_count))
                .rev()
                .find(|index| !hidden_sections.contains(index))
        })
}

#[cfg(test)]
fn active_toc_item_for_location<'a>(
    items: &'a [TocViewItem],
    current: &[usize],
    preceding: &[usize],
    section: usize,
    segment: usize,
    page: usize,
    mut resolve: impl FnMut(&PublicationUrl) -> Option<ReaderPosition>,
) -> Option<&'a TocViewItem> {
    active_toc_item_for_location_by_item(
        items,
        current,
        preceding,
        section,
        segment,
        page,
        |item| item.target.as_ref().and_then(&mut resolve),
    )
}

fn active_toc_item_for_location_by_item<'a>(
    items: &'a [TocViewItem],
    current_section_items: &[usize],
    preceding_section_items: &[usize],
    current_section: usize,
    current_segment: usize,
    current_page: usize,
    mut resolve: impl FnMut(&TocViewItem) -> Option<ReaderPosition>,
) -> Option<&'a TocViewItem> {
    let mut first_in_current_section = None;
    // Previous-section entries only stand in while the current section has no
    // entry at or before the reading position (for example when a section is not
    // itself listed in the table of contents). Their segment and page indexes are
    // measured inside their own section, so they must never be ranked against the
    // current section's entries: a long previous chapter would otherwise keep
    // winning well into the next one.
    let mut best_preceding = None;
    let mut best_current = None;

    for &order in preceding_section_items {
        let Some(item) = items.get(order) else {
            continue;
        };
        let Some(position) = resolve(item) else {
            continue;
        };
        if position.section_index >= current_section {
            continue;
        }
        let key = (position.segment_index, position.page_index, order);
        if best_preceding.is_none_or(|(best_key, _)| key > best_key) {
            best_preceding = Some((key, item));
        }
    }

    for &order in current_section_items {
        let Some(item) = items.get(order) else {
            continue;
        };
        let Some(position) = resolve(item) else {
            continue;
        };
        let ReaderPosition {
            section_index,
            segment_index,
            page_index,
        } = position;
        if section_index != current_section {
            continue;
        }
        if first_in_current_section.is_none() {
            first_in_current_section = Some(item);
        }
        if (segment_index, page_index) > (current_segment, current_page) {
            continue;
        }
        let key = (segment_index, page_index, order);
        if best_current.is_none_or(|(best_key, _)| key > best_key) {
            best_current = Some((key, item));
        }
    }

    best_current
        .or(best_preceding)
        .map(|(_, item)| item)
        .or(first_in_current_section)
}

fn total_progression(location: ReaderLocation, section_count: usize) -> f64 {
    let to_f64 = |value: usize| f64::from(u32::try_from(value).unwrap_or(u32::MAX));
    let section_count = to_f64(section_count.max(1));
    let segment_count = to_f64(location.segment_count.max(1));
    let page_count = to_f64(location.page_count.max(1));
    let segment_progress = (to_f64(location.segment_index)
        + to_f64(location.page_index + 1) / page_count)
        / segment_count;
    ((to_f64(location.section_index) + segment_progress) / section_count).clamp(0.0, 1.0)
}

// Spread bounds use kurbo's f64 geometry while reader composition uses bounded
// logical f32 coordinates.
#[allow(clippy::cast_possible_truncation)]
fn resolve_spread_offsets(
    primary: &PageDisplayList,
    secondary: Option<&PageDisplayList>,
    default_secondary_offset_x: f32,
    compact_images: bool,
) -> (f32, f32) {
    let Some(secondary) = secondary.filter(|_| compact_images) else {
        return (0.0, default_secondary_offset_x);
    };
    let bounds = |page: &PageDisplayList| {
        page.authored_paper()
            .map(|p| p.0)
            .or_else(|| page.image_bounds())
    };
    let (Some(primary_bounds), Some(secondary_bounds)) = (bounds(primary), bounds(secondary))
    else {
        return (0.0, default_secondary_offset_x);
    };
    let viewport_width = f64::from(primary.width());
    let primary_offset_x = f64::midpoint(
        viewport_width - primary_bounds.x0 - primary_bounds.x1 - secondary_bounds.x1,
        secondary_bounds.x0,
    );
    let secondary_offset_x = primary_bounds.x1 + primary_offset_x - secondary_bounds.x0;
    if !primary_offset_x.is_finite() || !secondary_offset_x.is_finite() {
        return (0.0, default_secondary_offset_x);
    }
    (primary_offset_x as f32, secondary_offset_x as f32)
}

// Renderer geometry uses f64 (kurbo), while pointer events and the reader's
// public logical-pixel geometry use f32. Page coordinates are viewport-bounded,
// so the conversion cannot overflow and only discards unused sub-pixel precision.
#[allow(clippy::cast_possible_truncation)]
fn logical_coordinate(value: f64) -> f32 {
    debug_assert!(value.is_finite());
    debug_assert!((f64::from(f32::MIN)..=f64::from(f32::MAX)).contains(&value));
    value as f32
}

// Page counts are bounded by the pages that fit in memory, so they remain far
// below f32's exact-integer limit. These conversions intentionally map the
// discrete page index to and from a normalized viewport-resize progress value.
#[allow(clippy::cast_precision_loss)]
fn page_fraction(page: usize, count: usize) -> f32 {
    if count <= 1 {
        0.0
    } else {
        page as f32 / (count - 1) as f32
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn page_for_fraction(fraction: f32, count: usize) -> usize {
    if count <= 1 {
        0
    } else {
        (fraction.clamp(0.0, 1.0) * (count - 1) as f32).round() as usize
    }
}

#[derive(Debug, Error)]
pub enum ReaderError {
    #[error("publication has no readable sections")]
    EmptyBook,
    #[error("section index is outside the reading order: {0}")]
    SectionOutOfBounds(usize),
    #[error("layout segment {segment} is outside section {section}")]
    SegmentOutOfBounds { section: usize, segment: usize },
    #[error("logical page is outside the compiled reader cache: {0:?}")]
    PageOutOfBounds(ReaderPosition),
    #[error("navigation target is not in the reading order: {0}")]
    NavigationTargetNotFound(String),
    #[error(transparent)]
    Publication(#[from] PublicationError),
    #[error(transparent)]
    Layout(#[from] LayoutError),
    #[error("failed to start the section prefetch worker: {0}")]
    PrefetchWorkerStart(std::io::Error),
    #[error("section prefetch worker stopped unexpectedly")]
    PrefetchWorkerStopped,
    #[error("parsed section repository lock is poisoned")]
    SectionRepositoryPoisoned,
}

#[cfg(test)]
mod tests {

    #[test]
    fn fragment_anchor_index_matches_recursive_lookup_for_large_and_split_sources() {
        let spine = SpineItemId::new("chapter").unwrap();
        let anchor = |node: &str, offset| SourceAnchor {
            spine: spine.clone(),
            node: node.into(),
            text_offset: offset,
        };
        let text = |node: &str, start, end| TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "abcdef".into(),
                style: Default::default(),
                link: None,
            })],
            style: Default::default(),
            source: Some(SourceRange {
                start: anchor(node, start),
                end: anchor(node, end),
            }),
        };
        let mut fragments = (0..1200)
            .map(|n| ContentFragment {
                blocks: vec![Block::Text(text(&format!("n{n}"), 0, 6))],
                anchors: vec![],
            })
            .collect::<Vec<_>>();
        fragments.push(ContentFragment {
            blocks: vec![Block::Text(text("split", 0, 3))],
            anchors: vec![],
        });
        fragments.push(ContentFragment {
            blocks: vec![Block::Text(text("split", 3, 6))],
            anchors: vec![],
        });
        fragments.push(ContentFragment {
            blocks: vec![Block::Quote(rebook_publication::QuoteBlock {
                body: vec![text("child", 0, 6)],
                attribution: None,
                source: None,
            })],
            anchors: vec![],
        });
        let mut targets = (0..1200)
            .map(|n| anchor(&format!("n{n}"), 0))
            .collect::<Vec<_>>();
        targets.extend([
            anchor("split", 0),
            anchor("split", 3),
            anchor("split", 5),
            anchor("split", 6),
            anchor("child", 2),
            anchor("missing", 0),
        ]);
        let anchors = targets
            .into_iter()
            .enumerate()
            .map(|(n, source)| SectionAnchor {
                fragment: format!("a{n}"),
                source,
                page_label: None,
            })
            .collect::<Vec<_>>();
        let expected = anchors
            .iter()
            .map(|a| {
                (
                    a.fragment.clone(),
                    fragments
                        .iter()
                        .position(|f| {
                            f.blocks
                                .iter()
                                .any(|b| block_contains_source_anchor(b, &a.source))
                        })
                        .unwrap_or(0),
                )
            })
            .collect::<Vec<_>>();
        let (fragments, resolved) = resolve_fragment_anchors(fragments, anchors);
        assert_eq!(resolved, expected);
        assert_eq!(
            fragments.iter().map(|f| f.anchors.len()).sum::<usize>(),
            resolved.len()
        );
    }
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use rebook_layout::{ReaderDefaultFont, ReaderTypesetting, SpreadMode};
    use rebook_publication::{
        Block, BlockStyle, FixedPageDimensions, ImageBlock, ImageStyle, Inline, Metadata,
        NOTE_SECTION_PROPERTY, PublicationId, PublicationUrl, RasterResource, Resource, Section,
        SectionAnchor, SourceAnchor, SourceRange, SpineItem, SpineItemId, TextBlock, TextBlockKind,
        TextRun, TextStyle, TocEntry,
    };

    use super::*;

    struct CountingSource {
        book: Book,
        sections: Vec<Section>,
        parse_counts: Vec<AtomicUsize>,
        background_delay: Duration,
    }

    struct LazyFixedSource {
        book: Book,
        parse_counts: Vec<AtomicUsize>,
        raster_counts: Vec<AtomicUsize>,
    }

    impl LazyFixedSource {
        fn new(section_count: usize) -> Arc<Self> {
            let sections = (0..section_count)
                .map(|index| SpineItem {
                    id: SpineItemId::new(format!("page-{index}")).unwrap(),
                    href: PublicationUrl::parse(&format!("page-{index}.xhtml")).unwrap(),
                    media_type: "application/xhtml+xml".into(),
                    linear: true,
                    properties: Vec::new(),
                })
                .collect::<Vec<_>>();
            let first = sections[0].href.clone();
            Arc::new(Self {
                book: Book {
                    id: PublicationId::new("lazy-fixed-reader-test").unwrap(),
                    metadata: Metadata {
                        title: "Lazy fixed pages".into(),
                        authors: Vec::new(),
                        languages: Vec::new(),
                        layout: RenditionLayout::PrePaginated,
                        ..Metadata::default()
                    },
                    sections,
                    table_of_contents: vec![TocEntry {
                        label: "Whole chapter".into(),
                        href: Some(first),
                        children: Vec::new(),
                    }],
                    cover: None,
                },
                parse_counts: (0..section_count).map(|_| AtomicUsize::new(0)).collect(),
                raster_counts: (0..section_count).map(|_| AtomicUsize::new(0)).collect(),
            })
        }

        fn href(index: usize) -> PublicationUrl {
            PublicationUrl::parse(&format!("images/page-{index}.rgba")).unwrap()
        }
    }

    impl BookSource for LazyFixedSource {
        fn book(&self) -> &Book {
            &self.book
        }

        fn parse_section(&self, index: usize) -> Result<Section, PublicationError> {
            self.parse_counts[index].fetch_add(1, Ordering::Relaxed);
            let descriptor = &self.book.sections[index];
            Ok(Section {
                id: descriptor.id.clone(),
                href: descriptor.href.clone(),
                blocks: vec![Block::Image(ImageBlock {
                    decoration: None,
                    ocr_text: None,
                    formula_image: false,
                    formula: None,
                    href: Self::href(index),
                    alt: format!("Page {}", index + 1),
                    style: ImageStyle::default(),
                    source: None,
                    text_layer: None,
                })],
                anchors: Vec::new(),
            })
        }

        fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
            Err(PublicationError::ResourceNotFound(href.to_string()))
        }

        fn raster_resource(
            &self,
            href: &PublicationUrl,
        ) -> Result<Option<RasterResource>, PublicationError> {
            let index = href
                .path()
                .strip_prefix("images/page-")
                .and_then(|value| value.strip_suffix(".rgba"))
                .and_then(|value| value.parse::<usize>().ok())
                .ok_or_else(|| PublicationError::ResourceNotFound(href.to_string()))?;
            self.raster_counts[index].fetch_add(1, Ordering::Relaxed);
            Ok(Some(RasterResource {
                width: 2,
                height: 3,
                pixels: vec![255; 2 * 3 * 4].into(),
            }))
        }

        fn fixed_document(
            &self,
            index: usize,
        ) -> Result<Option<rebook_publication::FixedDocument>, PublicationError> {
            Ok(self.book.sections[index]
                .is_fixed_canvas()
                .then(|| rebook_publication::FixedDocument::Image(Self::href(index))))
        }

        fn fixed_page_dimensions(
            &self,
            section_index: usize,
        ) -> Result<Option<FixedPageDimensions>, PublicationError> {
            self.book
                .sections
                .get(section_index)
                .ok_or(PublicationError::ResourceNotFound(format!(
                    "section {section_index}"
                )))?;
            Ok(Some(FixedPageDimensions {
                width: 2,
                height: 3,
            }))
        }
    }

    impl CountingSource {
        fn new(texts: &[String]) -> Arc<Self> {
            Self::with_background_delay(texts, Duration::ZERO)
        }

        fn with_background_delay(texts: &[String], background_delay: Duration) -> Arc<Self> {
            let mut descriptors = Vec::with_capacity(texts.len());
            let mut sections = Vec::with_capacity(texts.len());
            for (index, text) in texts.iter().enumerate() {
                let id = SpineItemId::new(format!("section-{index}")).unwrap();
                let href = PublicationUrl::parse(&format!("section-{index}.xhtml")).unwrap();
                let text_len = u64::try_from(text.chars().count()).unwrap();
                descriptors.push(SpineItem {
                    id: id.clone(),
                    href: href.clone(),
                    media_type: "application/xhtml+xml".into(),
                    linear: true,
                    properties: Vec::new(),
                });
                sections.push(Section {
                    id: id.clone(),
                    href,
                    blocks: vec![Block::Text(TextBlock {
                        kind: TextBlockKind::Paragraph,
                        content: vec![Inline::Text(TextRun {
                            text: text.clone(),
                            style: TextStyle::default(),
                            link: None,
                        })],
                        style: BlockStyle::default(),
                        source: Some(SourceRange {
                            start: SourceAnchor {
                                spine: id.clone(),
                                node: "paragraph-0".into(),
                                text_offset: 0,
                            },
                            end: SourceAnchor {
                                spine: id.clone(),
                                node: "paragraph-0".into(),
                                text_offset: text_len,
                            },
                        }),
                    })],
                    anchors: Vec::new(),
                });
            }

            Arc::new(Self {
                book: Book {
                    id: PublicationId::new("reader-test").unwrap(),
                    metadata: Metadata::default(),
                    cover: None,
                    sections: descriptors,
                    table_of_contents: Vec::new(),
                },
                parse_counts: (0..sections.len()).map(|_| AtomicUsize::new(0)).collect(),
                sections,
                background_delay,
            })
        }

        fn parse_count(&self, index: usize) -> usize {
            self.parse_counts[index].load(Ordering::Relaxed)
        }
    }

    impl BookSource for CountingSource {
        fn book(&self) -> &Book {
            &self.book
        }

        fn parse_section(&self, index: usize) -> Result<Section, PublicationError> {
            if index > 0 {
                thread::sleep(self.background_delay);
            }
            let section =
                self.sections.get(index).cloned().ok_or_else(|| {
                    PublicationError::ResourceNotFound(format!("section {index}"))
                })?;
            self.parse_counts[index].fetch_add(1, Ordering::Relaxed);
            Ok(section)
        }

        fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
            Err(PublicationError::ResourceNotFound(href.to_string()))
        }
    }

    struct SwitchingSource {
        original_book: Book,
        original_sections: Vec<Section>,
        derived_book: Book,
        derived_sections: Vec<Section>,
        derived: AtomicBool,
    }

    impl SwitchingSource {
        fn new(original: &Arc<CountingSource>, derived: &Arc<CountingSource>) -> Arc<Self> {
            Arc::new(Self {
                original_book: original.book.clone(),
                original_sections: original.sections.clone(),
                derived_book: derived.book.clone(),
                derived_sections: derived.sections.clone(),
                derived: AtomicBool::new(false),
            })
        }

        fn set_derived(&self, derived: bool) {
            self.derived.store(derived, Ordering::Release);
        }

        fn active(&self) -> (&Book, &[Section]) {
            if self.derived.load(Ordering::Acquire) {
                (&self.derived_book, &self.derived_sections)
            } else {
                (&self.original_book, &self.original_sections)
            }
        }
    }

    impl BookSource for SwitchingSource {
        fn book(&self) -> &Book {
            self.active().0
        }

        fn parse_section(&self, index: usize) -> Result<Section, PublicationError> {
            self.active()
                .1
                .get(index)
                .cloned()
                .ok_or_else(|| PublicationError::ResourceNotFound(format!("section {index}")))
        }

        fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
            Err(PublicationError::ResourceNotFound(href.to_string()))
        }
    }

    fn viewport(width: u32, height: u32) -> LayoutViewport {
        LayoutViewport::new(width, height).unwrap()
    }

    fn image_page(image_x: f32) -> PageDisplayList {
        DisplayListCompiler.compile(&rebook_layout::PageLayout {
            decorations: Vec::new(),
            viewport: viewport(1_200, 700),
            background: rebook_publication::Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![rebook_layout::PageItem::Image(
                rebook_layout::ImagePlacement {
                    clip: None,
                    formula_presentation: None,
                    image: rebook_layout::RasterImage {
                        deferred: None,
                        origin: None,
                        blob: None,
                        width: 400,
                        height: 600,
                        pixels: vec![255; 400 * 600 * 4].into(),
                    },
                    x: image_x,
                    y: 0.0,
                    width: 400.0,
                    height: 600.0,
                    source: None,
                    text_layer: None,
                    replacement: None,
                },
            )],
        })
    }

    #[test]
    fn compact_image_spread_touches_and_centers_page_edges() {
        let primary = image_page(150.0);
        let secondary = image_page(150.0);
        let (primary_offset, secondary_offset) =
            resolve_spread_offsets(&primary, Some(&secondary), 600.0, true);
        let primary_bounds = primary.image_bounds().unwrap();
        let secondary_bounds = secondary.image_bounds().unwrap();
        let primary_left = primary_bounds.x0 + f64::from(primary_offset);
        let primary_right = primary_bounds.x1 + f64::from(primary_offset);
        let secondary_left = secondary_bounds.x0 + f64::from(secondary_offset);
        let secondary_right = secondary_bounds.x1 + f64::from(secondary_offset);

        assert!((primary_right - secondary_left).abs() < f64::EPSILON);
        assert!((f64::midpoint(primary_left, secondary_right) - 600.0).abs() < f64::EPSILON);
    }

    #[test]
    fn cached_page_turns_and_boundaries_do_not_reparse() {
        let source = CountingSource::new(&["缓存翻页测试。".repeat(600)]);
        let mut reader =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();
        assert!(reader.location().page_count > 2);
        assert_eq!(source.parse_count(0), 1);

        assert!(matches!(
            reader.turn_page(PageDirection::Previous).unwrap().outcome,
            NavigationOutcome::Boundary
        ));
        let mut moved = 0;
        loop {
            let result = reader.turn_page(PageDirection::Next).unwrap();
            if result.outcome == NavigationOutcome::Boundary {
                break;
            }
            moved += 1;
            assert!(moved < 10_000);
        }
        assert!(moved > 2);
        assert_eq!(source.parse_count(0), 1);
    }

    #[test]
    fn unified_typesetting_omits_whole_note_sections_from_toc_and_navigation() {
        let source = CountingSource::new(&[
            "chapter before notes".into(),
            "authored note definitions".into(),
            "back matter after notes".into(),
        ]);
        let mut source = Arc::try_unwrap(source)
            .ok()
            .expect("new counting source has one owner");
        source.book.sections[1]
            .properties
            .push(NOTE_SECTION_PROPERTY.into());
        source.book.table_of_contents = source
            .book
            .sections
            .iter()
            .enumerate()
            .map(|(index, section)| TocEntry {
                label: ["Chapter", "Notes", "Bibliography"][index].into(),
                href: Some(section.href.clone()),
                children: Vec::new(),
            })
            .collect();
        let notes_href = source.book.sections[1].href.clone();
        let source = Arc::new(source);

        let mut reader = ReaderSession::open(
            source,
            viewport(600, 400),
            ReaderStyle {
                typesetting: ReaderTypesetting::unified(),
                ..ReaderStyle::default()
            },
        )
        .unwrap();

        assert_eq!(
            reader
                .toc_items()
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            ["Chapter", "Bibliography"]
        );
        assert_eq!(
            reader
                .go_to_section(1)
                .unwrap()
                .snapshot
                .location
                .section_index,
            2
        );
        assert_eq!(
            reader
                .go_to_href(&notes_href)
                .unwrap()
                .snapshot
                .location
                .section_index,
            2
        );
        assert_eq!(
            reader
                .go_to_adjacent_reading_unit(PageDirection::Previous)
                .unwrap()
                .snapshot
                .location
                .section_index,
            0
        );
    }

    #[test]
    fn switching_to_unified_typesetting_relocates_an_open_note_section() {
        let source = CountingSource::new(&[
            "chapter before notes".into(),
            "authored note definitions".into(),
            "back matter after notes".into(),
        ]);
        let mut source = Arc::try_unwrap(source)
            .ok()
            .expect("new counting source has one owner");
        source.book.sections[1]
            .properties
            .push(NOTE_SECTION_PROPERTY.into());
        let mut reader =
            ReaderSession::open(Arc::new(source), viewport(600, 400), ReaderStyle::default())
                .unwrap();
        reader.go_to_section(1).unwrap();

        let snapshot = reader
            .set_style(ReaderStyle {
                typesetting: ReaderTypesetting::unified(),
                ..ReaderStyle::default()
            })
            .unwrap();

        assert_eq!(snapshot.location.section_index, 2);
        assert!(reader.current_page().content_top().is_some());
    }

    #[test]
    fn continuous_section_pages_cover_every_segment_and_update_visible_position() {
        let source = CountingSource::new(&["连续章节滑动测试。".repeat(1_500)]);
        let mut reader = ReaderSession::open(
            source.clone(),
            viewport(600, 400),
            ReaderStyle {
                spread: SpreadMode::Scroll,
                ..ReaderStyle::default()
            },
        )
        .unwrap();
        let initial = reader.location();
        let pages = reader.current_section_pages().unwrap();

        assert!(pages.len() >= initial.page_count);
        assert!(pages.len() > 1);
        assert_eq!(
            pages
                .iter()
                .map(|entry| entry.position.segment_index)
                .collect::<HashSet<_>>()
                .len(),
            initial.segment_count,
        );
        assert!(pages.windows(2).all(|pair| {
            let left = pair[0].position;
            let right = pair[1].position;
            (left.section_index, left.segment_index, left.page_index)
                < (right.section_index, right.segment_index, right.page_index)
        }));
        assert_eq!(source.parse_count(0), 1);

        let last = pages.last().unwrap().position;
        let snapshot = reader.set_visible_position(last).unwrap();
        assert_eq!(snapshot.location.section_index, last.section_index);
        assert_eq!(snapshot.location.segment_index, last.segment_index);
        assert_eq!(snapshot.location.page_index, last.page_index);
    }

    #[test]
    fn joined_table_caption_selection_and_number_anchor_keep_both_sources() {
        use rebook_publication::{TableBlock, TableCell, TableRow};
        let mut source = CountingSource::new(&["placeholder".into()]);
        let section = &mut Arc::get_mut(&mut source).unwrap().sections[0];
        let block = |node: &str, value: &str, kind| TextBlock {
            kind,
            style: BlockStyle::default(),
            content: vec![Inline::Text(TextRun {
                text: value.into(),
                style: TextStyle::default(),
                link: None,
            })],
            source: Some(SourceRange {
                start: SourceAnchor {
                    spine: section.id.clone(),
                    node: node.into(),
                    text_offset: 0,
                },
                end: SourceAnchor {
                    spine: section.id.clone(),
                    node: node.into(),
                    text_offset: value.chars().count() as u64,
                },
            }),
        };
        let label = block("label", "TABLE 3.1:", TextBlockKind::Caption);
        let title = block("title", "Benchmark phenomena", TextBlockKind::Caption);
        let ranges = [label.source.clone().unwrap(), title.source.clone().unwrap()];
        let cell = |text, span| TableCell {
            text,
            authored_alignment: None,
            column_span: span,
            row_span: 1,
            header: false,
        };
        let table = TableBlock { visualization: None,
            source: None,
            before: vec![label],
            after: vec![],
            rows: vec![
                TableRow {
                    cells: vec![cell(title, 2)],
                },
                TableRow {
                    cells: vec![
                        cell(block("a", "Category", TextBlockKind::Paragraph), 1),
                        cell(block("b", "Description", TextBlockKind::Paragraph), 1),
                    ],
                },
            ],
        };
        section.blocks = vec![Block::Table(table)];
        section.anchors = vec![SectionAnchor {
            page_label: None,
            fragment: "table-label".into(),
            source: ranges[0].start.clone(),
        }];
        let reader = ReaderSession::open(
            source,
            viewport(800, 600),
            ReaderStyle {
                spread: SpreadMode::Single,
                typesetting: ReaderTypesetting::unified(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            reader
                .cache
                .values()
                .any(|segment| segment.anchor_pages.contains_key("table-label"))
        );
        let page = reader.current_page();
        let boundaries = ranges
            .iter()
            .map(|range| {
                (0..page.text_region_count())
                    .find_map(|index| {
                        page.text_region_byte_range_for_source(index, range)
                            .map(|bytes| (index, bytes))
                    })
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let pages = vec![(
            ReaderPosition {
                section_index: 0,
                segment_index: 0,
                page_index: 0,
            },
            Arc::new(page.clone()),
            0.0,
        )];
        let selected = build_reader_selection(
            &pages,
            SelectionBoundary::new(0, boundaries[0].0, boundaries[0].1.start),
            SelectionBoundary::new(0, boundaries[1].0, boundaries[1].1.end),
        )
        .unwrap();
        assert_eq!(selected.text, "TABLE 3.1: Benchmark phenomena");
        assert_eq!(selected.ranges, ranges);
    }

    #[test]
    fn native_selection_round_trips_to_source_ranges_and_geometry() {
        let source = CountingSource::new(&["选择文字行为".into()]);
        let mut reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();
        let selected_source = SourceRange {
            start: SourceAnchor {
                spine: SpineItemId::new("section-0").unwrap(),
                node: "paragraph-0".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: SpineItemId::new("section-0").unwrap(),
                node: "paragraph-0".into(),
                text_offset: 4,
            },
        };
        let rect = reader
            .current_page()
            .source_rects(std::slice::from_ref(&selected_source))[0];
        let first_character = SourceRange {
            start: selected_source.start.clone(),
            end: SourceAnchor {
                text_offset: 1,
                ..selected_source.start.clone()
            },
        };
        let last_character = SourceRange {
            start: SourceAnchor {
                text_offset: 3,
                ..selected_source.start.clone()
            },
            end: selected_source.end.clone(),
        };
        let first_rect = reader
            .current_page()
            .source_rects(std::slice::from_ref(&first_character))[0];
        let last_rect = reader
            .current_page()
            .source_rects(std::slice::from_ref(&last_character))[0];
        let y = logical_coordinate(rect.center().y);
        let anchor = reader
            .hit_test_current_spread(logical_coordinate(first_rect.x1) - 0.1, y, true)
            .unwrap()
            .unwrap();
        let focus = reader
            .hit_test_current_spread(logical_coordinate(rect.x1) - 0.1, y, true)
            .unwrap()
            .unwrap();
        let selection = reader.selection_between(&anchor, &focus).unwrap().unwrap();

        assert_eq!(selection.text, "选择文字");
        assert!(!selection.ranges.is_empty());
        assert!(!selection.rects.is_empty());
        assert!(
            reader
                .source_ranges_contain_point(
                    &selection.ranges,
                    selection.rects[0].x + selection.rects[0].width / 2.0,
                    selection.rects[0].y + selection.rects[0].height / 2.0,
                )
                .unwrap()
        );

        let reverse_anchor = reader
            .hit_test_current_spread(logical_coordinate(last_rect.x0) + 0.1, y, true)
            .unwrap()
            .unwrap();
        let reverse_focus = reader
            .hit_test_current_spread(logical_coordinate(rect.x0) + 0.1, y, true)
            .unwrap()
            .unwrap();
        let reverse_selection = reader
            .selection_between(&reverse_anchor, &reverse_focus)
            .unwrap()
            .unwrap();
        assert_eq!(reverse_selection.text, "选择文字");
    }

    #[test]
    fn language_specific_sentence_boundaries_survive_mixed_script_titles() {
        for (lang, text) in [
            ("pt-BR", "A Sra. Silva saiu. Ele chegou."),
            ("ru", "Он живёт в г. Москве. Это его дом."),
            ("fr", "Mme Dupont parle à M. Martin. Il répond."),
            ("ja", "彼は「猫だ」と言った。明日は晴れだ。"),
        ] {
            assert_eq!(sentence_byte_ranges_with_language(text,lang).len(), 2, "{lang}");
        }
        assert_eq!(sentence_language_for_text("A Sra. Silva lê 猫.", "pt-BR"), "pt");
    }

    #[test]
    fn semantic_selection_expands_to_word_sentence_and_paragraph_boundaries() {
        let text = "Hello, world! 下一句。";
        let word_start = text.find("world").unwrap();
        let hit = ReaderTextHit {
            position: ReaderPosition {
                section_index: 0,
                segment_index: 0,
                page_index: 0,
            },
            region_index: 0,
            byte_index: word_start + 2,
            cluster_start: word_start + 1,
            cluster_end: word_start + 2,
        };

        assert_eq!(
            semantic_byte_range(text, 0..text.len(), &hit, SelectionGranularity::Word, "en"),
            Some(word_start..word_start + "world".len())
        );
        assert_eq!(
            semantic_byte_range(
                text,
                0..text.len(),
                &hit,
                SelectionGranularity::Sentence,
                "en",
            ),
            Some(0.."Hello, world!".len())
        );
        assert_eq!(
            semantic_byte_range(
                text,
                0..text.len(),
                &hit,
                SelectionGranularity::Paragraph,
                "en",
            ),
            Some(0..text.len())
        );
    }

    #[test]
    fn initialism_protection_does_not_cover_sentences_or_paragraph_breaks() {
        for text in [
            "Alpha. Beta.",
            "A.\nB.",
            "A.\r\nB.",
            "A.\u{2028}B.",
            "3.14",
            "wordA. B.",
        ] {
            assert!(initialism_byte_ranges(text).is_empty(), "{text}");
        }
        let text = "Read C. O. D. Then continue.";
        let spans = initialism_byte_ranges(text);
        assert_eq!(spans.len(), 1);
        assert_eq!(&text[spans[0].clone()], "C. O. D.");
        let sentences = sentence_byte_ranges_with_language(text, "en");
        assert_eq!(
            sentences
                .iter()
                .map(|range| &text[range.clone()])
                .collect::<Vec<_>>(),
            ["Read C. O. D. ", "Then continue."]
        );
    }

    #[test]
    fn translated_caption_sentence_ranges_keep_name_initials_with_chinese_names() {
        let expected = [
            "图P.2由R.布鲁斯·林赛绘制的图表，展示了声学领域的覆盖范围与广度。",
            "本书重点深入探讨的主题以深蓝色高亮标出，部分涉及的主题则以浅蓝色标出。",
            "改编自R.布鲁斯·林赛所著《声学：历史与哲学发展》，道登、哈钦森与罗斯出版公司，宾夕法尼亚州斯特劳兹堡，1973年。",
        ];
        let text = expected.concat();
        let ranges = sentence_byte_ranges_with_language(&text, "en");
        assert_eq!(
            ranges
                .iter()
                .map(|range| &text[range.clone()])
                .collect::<Vec<_>>(),
            expected
        );
        let chars = text.chars().collect::<Vec<_>>();
        assert_eq!(
            sentence_char_ranges(&text, "en")
                .into_iter()
                .map(|range| chars[range].iter().collect::<String>())
                .collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn transliterated_initials_preserve_real_sentence_and_paragraph_boundaries() {
        for name in [
            "R.布鲁斯·林赛",
            "R. 布鲁斯·林赛",
            "R.\u{a0}布鲁斯·林赛",
            "J. R. R.约翰·托尔金",
            "H.汉斯‧克里斯蒂安",
        ] {
            let first = format!("由{name}绘制，数值为3.14。");
            let text = format!("{first}下一句。");
            let sentences = sentence_byte_ranges_with_language(&text, "en-US");
            assert_eq!(
                sentences
                    .iter()
                    .map(|range| &text[range.clone()])
                    .collect::<Vec<_>>(),
                [first.as_str(), "下一句。"],
                "{name}"
            );
        }
        for text in [
            "答案为A. 下一句。",
            "R.\n布鲁斯·林赛",
            "R.\r\n布鲁斯·林赛",
            "R.\u{2028}布鲁斯·林赛",
            "wordR.布鲁斯·林赛",
            "3.14",
        ] {
            assert!(initialism_byte_ranges(text).is_empty(), "{text}");
        }
        let text = "改编自R.布鲁斯·林赛。下一句。";
        let ranges = sentence_byte_ranges_with_language(text, "en");
        assert_eq!(ranges.len(), 2);
        assert_eq!(text[ranges[0].clone()].chars().last(), Some('。'));
        assert_eq!(
            ranges
                .iter()
                .map(|range| &text[range.clone()])
                .collect::<String>(),
            text
        );
    }

    #[test]
    fn sentence_ranges_keep_spaced_initialisms_intact() {
        let text = "前一句。C. O. D.对justify的解释是：";
        let byte_ranges = sentence_byte_ranges_with_language(text, "zh");
        let sentences = byte_ranges
            .iter()
            .map(|range| &text[range.clone()])
            .collect::<Vec<_>>();
        assert_eq!(sentences, ["前一句。", "C. O. D.对justify的解释是："]);
        for abbreviation in ["C.O.D.", "C. O. D.", "C.\u{a0}O.\u{a0}D.", "J. R. R."] {
            let text = format!("🙂前句。{abbreviation}的释义如下。后句。");
            let ranges = sentence_byte_ranges_with_language(&text, "zh");
            assert_eq!(ranges.len(), 3, "{text}");
            let chars = text.chars().collect::<Vec<_>>();
            let character_ranges = sentence_char_ranges(&text, "zh");
            assert_eq!(
                ranges
                    .iter()
                    .map(|range| text[range.clone()].to_owned())
                    .collect::<Vec<_>>(),
                character_ranges
                    .iter()
                    .map(|range| chars[range.clone()].iter().collect::<String>())
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                ranges
                    .iter()
                    .map(|range| &text[range.clone()])
                    .collect::<String>(),
                text
            );
        }
    }

    #[test]
    fn sentence_selection_keeps_a_leading_quoted_term_with_the_next_sentence() {
        let text = "本书需要作一些说明。“现代”一词很简单。然后继续。";
        let modern = text.find("现代").unwrap();
        let hit = ReaderTextHit {
            position: ReaderPosition {
                section_index: 0,
                segment_index: 0,
                page_index: 0,
            },
            region_index: 0,
            byte_index: modern,
            cluster_start: modern,
            cluster_end: modern + "现".len(),
        };

        let range = semantic_byte_range(
            text,
            0..text.len(),
            &hit,
            SelectionGranularity::Sentence,
            "en",
        )
        .unwrap();

        assert_eq!(&text[range], "“现代”一词很简单。");
        assert_eq!(
            sentence_byte_ranges_with_language(text, "en")
                .into_iter()
                .map(|range| &text[range])
                .collect::<String>(),
            text
        );
    }

    #[test]
    fn word_boundary_extension_includes_only_terminal_punctuation() {
        let sentence = "Alpha beta! Gamma.";
        let beta = sentence.find("beta").unwrap();
        assert_eq!(
            extend_word_to_sentence_or_paragraph_end(
                sentence,
                0..sentence.len(),
                beta..beta + "beta".len(),
                "en",
            ),
            beta..beta + "beta!".len()
        );

        let middle = "Alpha beta, gamma.";
        let beta = middle.find("beta").unwrap();
        assert_eq!(
            extend_word_to_sentence_or_paragraph_end(
                middle,
                0..middle.len(),
                beta..beta + "beta".len(),
                "en",
            ),
            beta..beta + "beta".len()
        );

        let quoted = "内容。” 下一句。";
        assert_eq!(
            extend_word_to_sentence_or_paragraph_end(
                quoted,
                0..quoted.len(),
                0.."内容".len(),
                "zh",
            ),
            0.."内容。”".len()
        );
    }

    #[test]
    fn dragging_words_to_sentence_end_includes_punctuation_but_clicking_does_not() {
        let text = "Alpha beta! Gamma delta.";
        let source = CountingSource::new(&[text.into()]);
        let mut reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();
        let source_range = |start, end| SourceRange {
            start: SourceAnchor {
                spine: SpineItemId::new("section-0").unwrap(),
                node: "paragraph-0".into(),
                text_offset: start,
            },
            end: SourceAnchor {
                spine: SpineItemId::new("section-0").unwrap(),
                node: "paragraph-0".into(),
                text_offset: end,
            },
        };
        let hit_for = |reader: &mut ReaderSession, range: SourceRange| {
            let rect = reader.current_page().source_rects(&[range])[0];
            reader
                .hit_test_current_spread(
                    logical_coordinate(rect.center().x),
                    logical_coordinate(rect.center().y),
                    true,
                )
                .unwrap()
                .unwrap()
        };
        let alpha = hit_for(&mut reader, source_range(0, 1));
        let beta = hit_for(&mut reader, source_range(7, 8));

        let dragged = reader
            .selection_between_with_granularity(&alpha, &beta, SelectionGranularity::Word)
            .unwrap()
            .unwrap();
        assert_eq!(dragged.text, "Alpha beta!");

        let clicked = reader
            .selection_between_with_granularity(&beta, &beta, SelectionGranularity::Word)
            .unwrap()
            .unwrap();
        assert_eq!(clicked.text, "beta");
    }

    #[test]
    fn semantic_selection_on_the_right_page_keeps_its_spread_offset() {
        let source = CountingSource::new(&["word ".repeat(FRAGMENT_TEXT_BUDGET)]);
        let mut reader = ReaderSession::open(
            source,
            viewport(1_200, 700),
            ReaderStyle {
                spread: SpreadMode::Double,
                ..ReaderStyle::default()
            },
        )
        .unwrap();
        let spread = reader.current_spread().unwrap();
        let secondary = spread.secondary.unwrap();
        let offset_x = spread.secondary_offset_x;
        let leading = secondary.leading_source_range().unwrap();
        let target = secondary
            .source_rects(std::slice::from_ref(&leading))
            .into_iter()
            .next()
            .unwrap();
        let hit = reader
            .hit_test_current_spread(
                logical_coordinate(target.center().x) + offset_x,
                logical_coordinate(target.center().y),
                true,
            )
            .unwrap()
            .unwrap();

        let selection = reader
            .selection_between_with_granularity(&hit, &hit, SelectionGranularity::Word)
            .unwrap()
            .unwrap();

        assert!(
            selection
                .rects
                .iter()
                .all(|rect| rect.position == hit.position)
        );
        assert!(selection.rects.iter().all(|rect| rect.x >= offset_x));

        let drag_anchor = reader
            .hit_test_current_spread(
                logical_coordinate(target.x0) + offset_x + 1.0,
                logical_coordinate(target.center().y),
                false,
            )
            .unwrap()
            .unwrap();
        let drag_focus = reader
            .hit_test_current_spread(
                logical_coordinate(target.x1) + offset_x - 1.0,
                logical_coordinate(target.center().y),
                false,
            )
            .unwrap()
            .unwrap();
        let dragged = reader
            .selection_between(&drag_anchor, &drag_focus)
            .unwrap()
            .unwrap();

        assert_eq!(drag_anchor.position, drag_focus.position);
        assert!(dragged.rects.iter().all(|rect| rect.x >= offset_x));
    }

    #[test]
    fn paragraph_selection_covers_continuations_across_logical_pages() {
        let text = "alpha beta gamma delta. ".repeat(800);
        let source = CountingSource::new(std::slice::from_ref(&text));
        let style = ReaderStyle {
            spread: SpreadMode::Single,
            ..ReaderStyle::default()
        };
        let mut reader = ReaderSession::open(source, viewport(320, 180), style).unwrap();
        let first_character = SourceRange {
            start: SourceAnchor {
                spine: SpineItemId::new("section-0").unwrap(),
                node: "paragraph-0".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: SpineItemId::new("section-0").unwrap(),
                node: "paragraph-0".into(),
                text_offset: 1,
            },
        };
        let rect = reader
            .current_page()
            .source_rects(std::slice::from_ref(&first_character))[0];
        let hit = reader
            .hit_test_current_spread(
                logical_coordinate(rect.center().x),
                logical_coordinate(rect.center().y),
                true,
            )
            .unwrap()
            .unwrap();

        let selection = reader
            .selection_between_with_granularity(&hit, &hit, SelectionGranularity::Paragraph)
            .unwrap()
            .unwrap();

        assert_eq!(selection.ranges.first().unwrap().start.text_offset, 0);
        assert_eq!(
            selection.ranges.last().unwrap().end.text_offset,
            u64::try_from(text.chars().count()).unwrap()
        );
        assert_eq!(selection.text, text);
        assert_ne!(
            selection.rects.first().unwrap().position,
            selection.rects.last().unwrap().position
        );
    }

    #[test]
    fn selection_compiles_only_endpoint_segments_and_paragraph_continuations() {
        let text = "alpha beta gamma delta. ".repeat(800);
        let mut source = CountingSource::new(std::slice::from_ref(&text));
        let data = Arc::get_mut(&mut source).unwrap();
        let mut sibling = data.sections[0].blocks[0].clone();
        if let Block::Text(block) = &mut sibling {
            let range = block.source.as_mut().unwrap();
            range.start.node = "unrelated".into();
            range.end.node = "unrelated".into();
        }
        data.sections[0].blocks.push(sibling);
        let original = block_source(&data.sections[0].blocks[0])
            .unwrap()
            .start
            .clone();
        let mut middle = original.clone();
        middle.text_offset = (text.len() / 2) as u64;
        let unrelated = block_source(&data.sections[0].blocks[1])
            .unwrap()
            .start
            .clone();
        data.sections[0].anchors = vec![
            SectionAnchor {
                page_label: None,
                fragment: "middle".into(),
                source: middle,
            },
            SectionAnchor {
                page_label: None,
                fragment: "unrelated".into(),
                source: unrelated,
            },
        ];
        data.book.table_of_contents = [
            "section-0.xhtml",
            "section-0.xhtml#middle",
            "section-0.xhtml#unrelated",
        ]
        .into_iter()
        .map(|href| TocEntry {
            label: href.into(),
            href: Some(PublicationUrl::parse(href).unwrap()),
            children: Vec::new(),
        })
        .collect();
        let mut reader = ReaderSession::open(
            source,
            viewport(320, 180),
            ReaderStyle {
                spread: SpreadMode::Single,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(reader.location().segment_count, 3);
        let hit = |reader: &mut ReaderSession, offset: u64| {
            let mut start = original.clone();
            start.text_offset = offset;
            reader.go_to_source(&start).unwrap();
            let mut end = start.clone();
            end.text_offset += 1;
            let rect = reader
                .current_page()
                .source_rects(&[SourceRange { start, end }])[0];
            reader
                .hit_test_current_spread(
                    logical_coordinate(rect.center().x),
                    logical_coordinate(rect.center().y),
                    true,
                )
                .unwrap()
                .unwrap()
        };
        let first = hit(&mut reader, 1);
        for granularity in [
            SelectionGranularity::Word,
            SelectionGranularity::Sentence,
            SelectionGranularity::Paragraph,
        ] {
            let selection = reader
                .selection_between_with_granularity(&first, &first, granularity)
                .unwrap()
                .unwrap();
            assert!(!selection.text.is_empty());
            assert!(reader.cache.keys().all(|key| key.segment_index < 2));
            if granularity == SelectionGranularity::Paragraph {
                assert_eq!(selection.text, text);
                assert_eq!(selection.ranges.first().unwrap().start.text_offset, 0);
                assert_eq!(
                    selection.ranges.last().unwrap().end.text_offset,
                    text.len() as u64
                );
            }
        }
        let last = hit(&mut reader, (text.len() - 8) as u64);
        let forward = reader.selection_between(&first, &last).unwrap().unwrap();
        let backward = reader.selection_between(&last, &first).unwrap().unwrap();
        // Free selection keeps its existing direction-dependent cluster edge.
        for selection in [&forward, &backward] {
            assert!(selection.text.len() > text.len() - 20);
            assert!(
                selection
                    .rects
                    .iter()
                    .any(|rect| rect.position.segment_index == 0)
            );
            assert!(
                selection
                    .rects
                    .iter()
                    .any(|rect| rect.position.segment_index == 1)
            );
        }
        let forward_paragraph = reader
            .selection_between_with_granularity(&first, &last, SelectionGranularity::Paragraph)
            .unwrap()
            .unwrap();
        let backward_paragraph = reader
            .selection_between_with_granularity(&last, &first, SelectionGranularity::Paragraph)
            .unwrap()
            .unwrap();
        assert!(forward_paragraph == backward_paragraph);
        assert!(
            forward
                .rects
                .iter()
                .any(|rect| rect.position.segment_index == 0)
        );
        assert!(
            forward
                .rects
                .iter()
                .any(|rect| rect.position.segment_index == 1)
        );
        assert!(reader.cache.keys().all(|key| key.segment_index < 2));
    }

    #[test]
    fn visible_text_fragments_follow_the_current_page() {
        let source = CountingSource::new(&["visible page text ".repeat(1_200)]);
        let style = ReaderStyle {
            spread: SpreadMode::Single,
            ..ReaderStyle::default()
        };
        let mut reader = ReaderSession::open(source, viewport(600, 400), style).unwrap();

        let first = reader.current_visible_text_fragments().unwrap();
        assert!(!first.is_empty());
        assert!(first.iter().all(|fragment| {
            fragment.position
                == ReaderPosition {
                    section_index: reader.location().section_index,
                    segment_index: reader.location().segment_index,
                    page_index: reader.location().page_index,
                }
        }));
        let first_ranges = first
            .iter()
            .map(|fragment| fragment.range.clone())
            .collect::<Vec<_>>();
        let first_position = first[0].position;
        assert_eq!(
            reader
                .visible_text_fragments_for_pages(&[first_position])
                .unwrap(),
            first
        );

        assert_eq!(
            reader.turn_page(PageDirection::Next).unwrap().outcome,
            NavigationOutcome::Moved
        );
        let second = reader.current_visible_text_fragments().unwrap();
        assert!(!second.is_empty());
        assert!(second.iter().all(|fragment| {
            fragment.position
                == ReaderPosition {
                    section_index: reader.location().section_index,
                    segment_index: reader.location().segment_index,
                    page_index: reader.location().page_index,
                }
        }));
        assert_ne!(
            first_ranges,
            second
                .iter()
                .map(|fragment| fragment.range.clone())
                .collect::<Vec<_>>()
        );
        let combined = reader
            .visible_text_fragments_for_pages(&[first_position, second[0].position])
            .unwrap();
        assert!(
            combined
                .iter()
                .any(|fragment| fragment.position == first_position)
        );
        assert!(
            combined
                .iter()
                .any(|fragment| fragment.position == second[0].position)
        );
    }

    #[test]
    fn cached_visible_text_fragments_skip_pages_that_are_not_compiled_yet() {
        let source =
            CountingSource::new(&["visible page text".into(), "not compiled page text".into()]);
        let mut reader = ReaderSession::open(
            source,
            viewport(600, 400),
            ReaderStyle {
                spread: SpreadMode::Single,
                ..ReaderStyle::default()
            },
        )
        .unwrap();
        let visible = reader.current_visible_text_fragments().unwrap();
        assert!(!visible.is_empty());
        let visible_position = visible[0].position;
        let pending_position = ReaderPosition {
            section_index: 1,
            segment_index: 0,
            page_index: 0,
        };

        assert_eq!(
            reader.cached_visible_text_fragments_for_pages(&[visible_position, pending_position,]),
            visible
        );
        assert!(!reader.cache.contains_key(&SegmentKey {
            section_index: 1,
            segment_index: 0,
        }));
    }

    #[test]
    fn durable_source_navigation_resolves_the_page_after_pagination() {
        let source = CountingSource::new(&["navigation target ".repeat(900)]);
        let mut reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();
        let anchor = SourceAnchor {
            spine: SpineItemId::new("section-0").unwrap(),
            node: "paragraph-0".into(),
            text_offset: 8_000,
        };

        reader.go_to_source(&anchor).unwrap();
        assert!(reader.location().page_index > 0);
        assert!(reader.current_page().contains_source_anchor(&anchor));
    }

    #[test]
    fn nested_sources_navigate_to_their_segment_page_and_reading_unit() {
        use rebook_publication::{CaptionPosition, FigureBlock, QuoteBlock, TableBlock, TableCell, TableRow};
        let mut source = CountingSource::new(&["Introduction. ".repeat(3200)]);
        let section = &mut Arc::get_mut(&mut source).unwrap().sections[0];
        let text = |node: &str, value: &str, kind| TextBlock {
            kind, style: BlockStyle::default(),
            content: vec![Inline::Text(TextRun { text: value.into(), style: TextStyle::default(), link: None })],
            source: Some(SourceRange {
                start: SourceAnchor { spine: section.id.clone(), node: node.into(), text_offset: 0 },
                end: SourceAnchor { spine: section.id.clone(), node: node.into(), text_offset: value.chars().count() as u64 },
            }),
        };
        let caption = text("caption", "Source: a photograph.", TextBlockKind::Caption);
        let alt = text("alt", "Alt text: a mural.", TextBlockKind::Caption);
        let cell = text("cell", "Value: 42", TextBlockKind::Paragraph);
        let quote = text("quote", "Quoted text: retained.", TextBlockKind::Blockquote);
        let targets = [&caption, &alt, &cell, &quote].map(|t| {
            let mut a = t.source.as_ref().unwrap().start.clone(); a.text_offset = 6; a
        });
        let heading = text("heading", "Figures and sources", TextBlockKind::Heading(1));
        let outer = Some(SourceRange { start: caption.source.as_ref().unwrap().start.clone(), end: alt.source.as_ref().unwrap().end.clone() });
        section.anchors.push(SectionAnchor { fragment: "details".into(), source: heading.source.as_ref().unwrap().start.clone(), page_label: None });
        section.blocks.extend([
            Block::Text(heading),
            Block::Figure(FigureBlock { body: vec![], images: vec![], captions: vec![caption, alt], caption_position: CaptionPosition::After, style: BlockStyle::default(), source: outer }),
            Block::Table(TableBlock { visualization: None, before: vec![], after: vec![], rows: vec![TableRow { cells: vec![TableCell { text: cell, authored_alignment: None, column_span: 1, row_span: 1, header: false }] }], source: None }),
            Block::Quote(QuoteBlock { body: vec![quote], attribution: None, source: None }),
        ]);
        let data = Arc::get_mut(&mut source).unwrap();
        data.book.table_of_contents = vec![
            TocEntry { label: "Intro".into(), href: Some(data.book.sections[0].href.clone()), children: vec![] },
            TocEntry { label: "Details".into(), href: Some(data.book.sections[0].href.resolve("#details").unwrap()), children: vec![] },
        ];
        let mut reader = ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();
        for anchor in targets {
            reader.go_to_source(&anchor).unwrap();
            assert!(reader.location().segment_index > 0, "{}", anchor.node);
            assert!(reader.current_page().contains_source_anchor(&anchor), "{}", anchor.node);
            let prepared = reader.repository.load(0).unwrap();
            assert!(prepared.reading_units[reader.current_reading_unit].fragment_range.clone().any(|i|
                prepared.fragments[i].blocks.iter().any(|b| block_contains_source_anchor(b, &anchor))));
            let locator = reader.current_locator();
            reader.go_to_section(0).unwrap();
            reader.restore_locator(&locator).unwrap();
            assert!(reader.location().segment_index > 0);
        }
        let before = reader.location();
        assert!(reader.go_to_source(&SourceAnchor { spine: SpineItemId::new("section-0").unwrap(), node: "missing".into(), text_offset: 0 }).is_err());
        assert_eq!(reader.location(), before);
    }

    #[test]
    fn durable_locator_restores_after_viewport_repagination() {
        let source = CountingSource::new(&["durable locator ".repeat(1_200)]);
        let mut first =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();
        first
            .go_to_source(&SourceAnchor {
                spine: SpineItemId::new("section-0").unwrap(),
                node: "paragraph-0".into(),
                text_offset: 9_000,
            })
            .unwrap();
        let locator = first.current_locator();
        let source_anchor = locator.source.as_ref().unwrap().start.clone();

        let mut restored =
            ReaderSession::open(source, viewport(820, 620), ReaderStyle::default()).unwrap();
        restored.restore_locator(&locator).unwrap();

        assert!(
            restored
                .current_page()
                .contains_source_anchor(&source_anchor)
        );
        assert_eq!(
            restored.current_locator().publication_id,
            locator.publication_id
        );
    }

    #[test]
    fn opening_at_a_locator_skips_the_unneeded_first_section() {
        let source =
            CountingSource::new(&["first section".repeat(200), "resumed section".repeat(200)]);
        let locator = LocatorV1 {
            version: LocatorV1::VERSION,
            publication_id: source.book.id.clone(),
            href: source.book.sections[1].href.clone(),
            progression: Some(0.0),
            total_progression: Some(0.5),
            position: None,
            source: None,
            partial_cfi: None,
            text: None,
        };

        let reader = ReaderSession::open_with_fonts_at_locator(
            source.clone(),
            viewport(600, 400),
            ReaderStyle::default(),
            Arc::default(),
            &locator,
        )
        .unwrap();

        assert_eq!(reader.location().section_index, 1);
        assert_eq!(source.parse_count(0), 0);
        assert_eq!(source.parse_count(1), 1);
    }

    #[test]
    fn oversized_text_block_is_split_into_stable_source_ranged_fragments() {
        let source = CountingSource::new(&["a".repeat(FRAGMENT_TEXT_BUDGET * 2 + 17)]);
        let mut section = source.sections[0].clone();
        let spine = section.id.clone();
        section.blocks[0] = Block::Text(TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "a".repeat(FRAGMENT_TEXT_BUDGET * 2 + 17),
                style: TextStyle::default(),
                link: None,
            })],
            style: BlockStyle::default(),
            source: Some(SourceRange {
                start: SourceAnchor {
                    spine: spine.clone(),
                    node: "n0".into(),
                    text_offset: 0,
                },
                end: SourceAnchor {
                    spine,
                    node: "n0".into(),
                    text_offset: u64::try_from(FRAGMENT_TEXT_BUDGET * 2 + 17).unwrap(),
                },
            }),
        });

        let prepared = prepare_section(section, &HashSet::new(), &[]);

        assert_eq!(prepared.fragments.len(), 3);
        assert_eq!(prepared.segments.len(), 1);
        assert_eq!(block_text_len(&prepared.fragments[0].blocks[0]), 4_096);
        assert_eq!(block_text_len(&prepared.fragments[1].blocks[0]), 4_096);
        assert_eq!(block_text_len(&prepared.fragments[2].blocks[0]), 17);
        let ranges = prepared
            .fragments
            .iter()
            .map(|fragment| block_source(&fragment.blocks[0]).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(ranges[0].start.text_offset, 0);
        assert_eq!(ranges[0].end.text_offset, 4_096);
        assert_eq!(ranges[1].start.text_offset, 4_096);
        assert_eq!(ranges[1].end.text_offset, 8_192);
        assert_eq!(ranges[2].start.text_offset, 8_192);
        assert_eq!(ranges[2].end.text_offset, 8_209);
    }

    #[test]
    fn ruby_fragment_boundaries_count_only_prose_and_keep_pairs_intact() {
        let run = |text: String| TextRun {
            text,
            style: Default::default(),
            link: None,
        };
        let ruby = |text: String| {
            Inline::Ruby(Box::new(rebook_publication::RubyRun {
                base: vec![run(text)],
                annotation: vec![run("やまみち".into())],
                below: false,
            }))
        };
        let parts = split_inline_content(vec![
            Inline::Text(run("前".repeat(FRAGMENT_TEXT_BUDGET - 1))),
            ruby("山路".into()),
            Inline::Text(run("後".into())),
        ]);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].1, FRAGMENT_TEXT_BUDGET - 1);
        assert_eq!(parts[1].1, 3);
        assert!(matches!(parts[1].0[0], Inline::Ruby(_)));
        let parts = split_inline_content(vec![
            ruby("山".repeat(FRAGMENT_TEXT_BUDGET + 1)),
            Inline::Text(run("後".into())),
        ]);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].1, FRAGMENT_TEXT_BUDGET + 1);
        assert_eq!(parts[1].1, 1);
    }

    #[test]
    fn content_fragment_boundaries_never_commit_partial_pages() {
        let text_len = FRAGMENT_TEXT_BUDGET * 3 + 100;
        let source = CountingSource::new(&["a".repeat(text_len)]);
        let mut section = source.sections[0].clone();
        let spine = section.id.clone();
        let Block::Text(block) = &mut section.blocks[0] else {
            unreachable!();
        };
        block.source = Some(SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "n0".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "n0".into(),
                text_offset: u64::try_from(text_len).unwrap(),
            },
        });
        let prepared = prepare_section(section, &HashSet::new(), &[]);
        let segment = &prepared.segments[0];
        let fragments = prepared.fragments[segment.fragment_range.clone()]
            .iter()
            .map(|fragment| fragment.blocks.as_slice())
            .collect::<Vec<_>>();

        let layout = LayoutEngine::new()
            .layout_fragments(
                source.as_ref(),
                &fragments,
                viewport(600, 50_000),
                &ReaderStyle::default(),
            )
            .unwrap();

        assert_eq!(prepared.fragments.len(), 4);
        assert_eq!(prepared.segments.len(), 1);
        assert_eq!(layout.pages.len(), 1);
        let ranges = layout.pages[0]
            .items
            .iter()
            .filter_map(|item| match item {
                PageItem::Text(placement) => placement.source.as_ref(),
                PageItem::Image(placement) => placement.source.as_ref(),
                PageItem::Fixed(_) | PageItem::Quote(_) | PageItem::Table(_) | PageItem::Separator(_) | PageItem::FigureBody(_) => None,
            })
            .collect::<Vec<_>>();
        assert!(
            ranges
                .iter()
                .any(|range| range.end.text_offset == u64::try_from(FRAGMENT_TEXT_BUDGET).unwrap())
        );
        assert!(ranges.iter().any(|range| {
            range.start.text_offset == u64::try_from(FRAGMENT_TEXT_BUDGET).unwrap()
        }));
        assert!(
            ranges
                .iter()
                .any(|range| { range.end.text_offset == u64::try_from(text_len).unwrap() })
        );
    }

    #[test]
    fn title_toc_boundary_keeps_its_ordinal_in_the_new_reading_unit() {
        let source = CountingSource::new(&["Previous subsection".into()]);
        let mut section = source.sections[0].clone();
        let template = section.blocks[0].clone();
        let block = |node: &str, text: &str, kind| {
            let Block::Text(mut block) = template.clone() else {
                unreachable!();
            };
            block.kind = kind;
            block.content = vec![Inline::Text(TextRun {
                text: text.into(),
                style: Default::default(),
                link: None,
            })];
            block.source = Some(SourceRange {
                start: SourceAnchor {
                    spine: section.id.clone(),
                    node: node.into(),
                    text_offset: 0,
                },
                end: SourceAnchor {
                    spine: section.id.clone(),
                    node: node.into(),
                    text_offset: u64::try_from(text.len()).unwrap(),
                },
            });
            Block::Text(block)
        };
        section.blocks = vec![
            block("previous", "Previous subsection", TextBlockKind::Paragraph),
            block("ordinal", "2.5", TextBlockKind::HeadingOrdinal(3)),
            block("title", "Brief Overview", TextBlockKind::Heading(3)),
            block("body", "New subsection", TextBlockKind::Paragraph),
        ];
        let title_source = block_source(&section.blocks[2]).unwrap().start.clone();
        section.anchors = vec![SectionAnchor {
            page_label: None,
            fragment: "section-2-5".into(),
            source: title_source.clone(),
        }];
        let prepared = prepare_section(
            section.clone(),
            &HashSet::new(),
            &[None, Some("section-2-5".into())],
        );
        assert_eq!(prepared.reading_units.len(), 2);
        let previous = &prepared.reading_units[0];
        let next = &prepared.reading_units[1];
        assert_eq!(
            prepared.fragments[previous.fragment_range.start]
                .blocks
                .len(),
            1
        );
        let heading = &prepared.fragments[next.fragment_range.start];
        assert_eq!(
            block_source(&heading.blocks[0]).unwrap().start.node,
            "ordinal"
        );
        assert_eq!(
            block_source(&heading.blocks[1]).unwrap().start.node,
            "title"
        );
        assert_eq!(next.start.as_ref(), Some(&title_source));
        assert_eq!(prepared.anchor_segments["section-2-5"], 1);

        // Ordinary numeric paragraphs and headings of another level remain
        // separate; only the semantic ordinal/title pair moves together.
        for kind in [TextBlockKind::Paragraph, TextBlockKind::HeadingOrdinal(2)] {
            let Block::Text(ordinal) = &mut section.blocks[1] else {
                unreachable!();
            };
            ordinal.kind = kind;
            let prepared = prepare_section(
                section.clone(),
                &HashSet::new(),
                &[None, Some("section-2-5".into())],
            );
            let heading = &prepared.fragments[prepared.reading_units[1].fragment_range.start];
            assert_eq!(
                block_source(&heading.blocks[0]).unwrap().start.node,
                "title"
            );
        }
    }

    #[test]
    fn fragment_budgets_keep_heading_ordinal_and_title_together() {
        for (preceding_blocks, preceding_text) in [
            (1, "a".repeat(FRAGMENT_TEXT_BUDGET - 4)),
            (FRAGMENT_BLOCK_BUDGET - 1, "a".into()),
        ] {
            let source = CountingSource::new(&[preceding_text]);
            let mut section = source.sections[0].clone();
            let mut ordinal = section.blocks[0].clone();
            let mut title = ordinal.clone();
            for (block, text, kind) in [
                (&mut ordinal, "2.5", TextBlockKind::HeadingOrdinal(3)),
                (&mut title, "Brief Overview", TextBlockKind::Heading(3)),
            ] {
                let Block::Text(block) = block else {
                    unreachable!()
                };
                block.kind = kind;
                block.content = vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: Default::default(),
                    link: None,
                })];
                block.source = None;
            }
            section.blocks = vec![section.blocks[0].clone(); preceding_blocks];
            section.blocks.extend([ordinal, title]);
            let prepared = prepare_section(section, &HashSet::new(), &[]);
            assert_eq!(prepared.fragments.len(), 2);
            assert_eq!(prepared.fragments[1].blocks.len(), 2);
        }
    }

    #[test]
    fn continued_list_item_does_not_repeat_its_marker() {
        let parts = split_text_block(TextBlock {
            kind: TextBlockKind::ListItem {
                ordered: true,
                ordinal: 7,
                depth: 0,
                marker_visible: true,
            },
            content: vec![Inline::Text(TextRun {
                text: "item ".repeat(FRAGMENT_TEXT_BUDGET),
                style: TextStyle::default(),
                link: None,
            })],
            style: BlockStyle {
                indent: 24.0,
                ..BlockStyle::default()
            },
            source: None,
        });

        assert!(parts.len() > 1);
        assert!(matches!(
            parts[0].kind,
            TextBlockKind::ListItem {
                ordered: true,
                ordinal: 7,
                depth: 0,
                marker_visible: true,
            }
        ));
        assert!(
            parts[1..]
                .iter()
                .all(|part| part.kind == TextBlockKind::Paragraph)
        );
        assert!(parts[1..].iter().all(|part| part.style.indent == 0.0));
    }

    #[test]
    fn page_turns_across_content_fragments_do_not_reparse_the_authored_section() {
        let source = CountingSource::new(&["long text ".repeat(FRAGMENT_TEXT_BUDGET)]);
        let mut reader =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();
        assert_eq!(reader.location().segment_count, 1);
        assert!(reader.location().page_count > 10);

        for _ in 0..10 {
            assert_eq!(
                reader.turn_page(PageDirection::Next).unwrap().outcome,
                NavigationOutcome::Moved
            );
        }
        assert_eq!(reader.location().segment_index, 0);
        assert_eq!(reader.location().page_index, 10);
        assert_eq!(source.parse_count(0), 1);

        assert_eq!(
            reader.turn_page(PageDirection::Previous).unwrap().outcome,
            NavigationOutcome::Moved
        );
        assert_eq!(reader.location().segment_index, 0);
        assert_eq!(reader.location().page_index, 9);
        assert_eq!(source.parse_count(0), 1);
    }

    #[test]
    fn double_spread_composes_adjacent_pages_from_one_continuous_section() {
        let source = CountingSource::new(&["long text ".repeat(FRAGMENT_TEXT_BUDGET)]);
        let mut reader = ReaderSession::open(
            source,
            viewport(1_200, 700),
            ReaderStyle {
                spread: rebook_layout::SpreadMode::Double,
                ..ReaderStyle::default()
            },
        )
        .unwrap();
        assert_eq!(reader.location().segment_count, 1);
        assert!(reader.current_page_count() > 2);
        reader.current_page = reader.current_page_count() - 2;

        let next = reader
            .next_position(reader.current_position())
            .unwrap()
            .expect("another logical page should follow");
        assert_eq!(next.section_index, 0);
        assert_eq!(next.segment_index, 0);
        let spread = reader.current_spread().unwrap();
        assert!(spread.secondary.is_some());
    }

    #[test]
    fn segment_window_prefetch_makes_short_section_switches_cache_only() {
        let source = CountingSource::new(&["第一章".into(), "第二章".into(), "第三章".into()]);
        let mut reader =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();

        reader.prefetch_adjacent().unwrap();
        reader.wait_for_prefetch().unwrap();
        assert_eq!(reader.cached_segment_count(), 3);
        assert_eq!(source.parse_count(1), 1);
        assert_eq!(source.parse_count(2), 1);
        reader.turn_page(PageDirection::Next).unwrap();
        assert_eq!(reader.location().section_index, 1);
        assert_eq!(source.parse_count(1), 1);

        reader.prefetch_adjacent().unwrap();
        reader.wait_for_prefetch().unwrap();
        assert_eq!(reader.cached_segment_count(), 3);
        assert_eq!(source.parse_count(2), 1);
        reader.turn_page(PageDirection::Next).unwrap();
        assert_eq!(reader.location().section_index, 2);
        assert_eq!(source.parse_count(2), 1);
    }

    #[test]
    fn double_spread_composes_across_section_boundaries_without_repeating_pages() {
        let source = CountingSource::new(&[
            "left page".into(),
            "right page".into(),
            "next spread".into(),
        ]);
        let mut reader = ReaderSession::open(
            source.clone(),
            viewport(1_200, 700),
            ReaderStyle {
                spread: rebook_layout::SpreadMode::Double,
                ..ReaderStyle::default()
            },
        )
        .unwrap();

        let spread = reader.current_spread().unwrap();
        let secondary = spread.secondary.as_ref().unwrap();
        let secondary_offset_x = spread.secondary_offset_x;
        assert!(spread.primary.command_count() > 0);
        assert!(
            spread
                .secondary
                .as_ref()
                .is_some_and(|page| page.command_count() > 0)
        );
        assert_eq!(source.parse_count(1), 1);
        assert_eq!(reader.current_spread_section_indices().unwrap(), [0, 1]);

        let leading = secondary.leading_source_range().unwrap();
        let target = secondary
            .source_rects(std::slice::from_ref(&leading))
            .into_iter()
            .next()
            .unwrap();
        let hit = reader
            .hit_test_current_spread(
                logical_coordinate(target.x0) + secondary_offset_x + 1.0,
                logical_coordinate(target.center().y),
                true,
            )
            .unwrap()
            .unwrap();
        let selection = reader
            .selection_between_with_granularity(&hit, &hit, SelectionGranularity::Word)
            .unwrap()
            .unwrap();
        assert_eq!(selection.text, "right");
        assert!(
            selection
                .rects
                .iter()
                .all(|rect| rect.position.section_index == 1 && rect.x >= secondary_offset_x)
        );

        assert_eq!(
            reader.turn_page(PageDirection::Next).unwrap().outcome,
            NavigationOutcome::Moved
        );
        assert_eq!(reader.location().section_index, 2);
        assert_eq!(
            reader.turn_page(PageDirection::Previous).unwrap().outcome,
            NavigationOutcome::Moved
        );
        assert_eq!(reader.location().section_index, 0);
    }

    #[test]
    fn double_spread_prefetches_every_page_needed_by_the_next_spread() {
        let source = CountingSource::new(&[
            "page one".into(),
            "page two".into(),
            "page three".into(),
            "page four".into(),
            "page five".into(),
        ]);
        let mut reader = ReaderSession::open(
            source.clone(),
            viewport(1_200, 700),
            ReaderStyle {
                spread: rebook_layout::SpreadMode::Double,
                ..ReaderStyle::default()
            },
        )
        .unwrap();

        reader.prefetch_adjacent().unwrap();
        reader.wait_for_prefetch().unwrap();

        assert_eq!(source.parse_count(1), 1);
        assert_eq!(source.parse_count(2), 1);
        assert_eq!(source.parse_count(3), 1);
    }

    #[test]
    fn prepared_content_restores_long_paragraphs_without_reparsing() {
        let text = "Long authored paragraph. ".repeat(1000);
        let mut source = CountingSource::new(std::slice::from_ref(&text));
        let Block::Text(block) = &mut Arc::get_mut(&mut source).unwrap().sections[0].blocks[0]
        else {
            unreachable!()
        };
        block.style.margin_before = 17.0;
        block.style.margin_after = 23.0;
        block.style.indent = 11.0;
        let expected = block.clone();
        let reader =
            ReaderSession::open(source.clone(), viewport(800, 600), ReaderStyle::default())
                .unwrap();
        for _ in 0..3 {
            let content = reader.current_reading_unit_content().unwrap();
            assert_eq!(content.len(), 1);
            assert_eq!(content[0].1.blocks.len(), 1);
            let Block::Text(restored) = &content[0].1.blocks[0] else {
                unreachable!()
            };
            assert_eq!(restored.source, expected.source);
            assert_eq!(restored.style, expected.style);
            assert_eq!(restored.kind, expected.kind);
            let restored_text = restored
                .content
                .iter()
                .filter_map(|inline| match inline {
                    Inline::Text(run) => Some(run.text.as_str()),
                    _ => None,
                })
                .collect::<String>();
            assert_eq!(restored_text, text);
        }
        assert_eq!(source.parse_count(0), 1);
    }

    #[test]
    fn prepared_content_is_scoped_to_current_toc_unit() {
        let mut source = CountingSource::new(&["First unit".into()]);
        let source_mut = Arc::get_mut(&mut source).unwrap();
        let mut second = source_mut.sections[0].blocks[0].clone();
        let Block::Text(block) = &mut second else {
            unreachable!()
        };
        block.source.as_mut().unwrap().start.node = "second".into();
        block.source.as_mut().unwrap().end.node = "second".into();
        block.source.as_mut().unwrap().end.text_offset = 11;
        block.content = vec![Inline::Text(TextRun {
            text: "Second unit".into(),
            style: Default::default(),
            link: None,
        })];
        let anchor = block.source.as_ref().unwrap().start.clone();
        source_mut.sections[0].blocks.push(second);
        source_mut.sections[0].anchors.push(SectionAnchor {
            page_label: None,
            fragment: "second".into(),
            source: anchor,
        });
        source_mut.book.table_of_contents = vec![TocEntry {
            label: "First unit".into(),
            href: Some(PublicationUrl::parse("section-0.xhtml").unwrap()),
            children: Vec::new(),
        }];
        source_mut.book.table_of_contents.push(TocEntry {
            label: "Second unit".into(),
            href: Some(PublicationUrl::parse("section-0.xhtml#second").unwrap()),
            children: Vec::new(),
        });
        let mut reader =
            ReaderSession::open(source.clone(), viewport(800, 600), ReaderStyle::default())
                .unwrap();
        assert_eq!(
            reader.current_reading_unit_content().unwrap()[0]
                .1
                .blocks
                .len(),
            1
        );
        reader
            .go_to_href(&PublicationUrl::parse("section-0.xhtml#second").unwrap())
            .unwrap();
        let content = reader.current_reading_unit_content().unwrap();
        assert_eq!(content[0].1.blocks.len(), 1);
        assert_eq!(
            block_source(&content[0].1.blocks[0]).unwrap().start.node,
            "second"
        );
        assert_eq!(reader.cached_section_content(0).unwrap().blocks.len(), 2);
        assert_eq!(source.parse_count(0), 1);
    }

    #[test]
    fn toc_href_navigation_resolves_segments_and_reuses_parsed_sections() {
        let mut source = CountingSource::new(&[
            "第一章".repeat(100),
            "第二章".repeat(100),
            "第三章".repeat(100),
        ]);
        let target_section = &mut Arc::get_mut(&mut source).unwrap().sections[1];
        let spine = target_section.id.clone();
        let source_range = |node: &str, length: u64| SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: node.to_owned(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: node.to_owned(),
                text_offset: length,
            },
        };
        target_section.blocks = vec![
            Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: "目标之前的长正文。".repeat(2_000),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle::default(),
                source: Some(source_range("n0", 18_000)),
            }),
            Block::Text(TextBlock {
                kind: TextBlockKind::Heading(2),
                content: vec![Inline::Text(TextRun {
                    text: "目录目标".to_owned(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle::default(),
                source: Some(source_range("n1", 4)),
            }),
        ];
        target_section.anchors = vec![SectionAnchor {
            page_label: None,
            fragment: "part-2".to_owned(),
            source: source_range("n1", 4).start,
        }];
        let mut reader =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();
        reader.prefetch_adjacent().unwrap();
        reader.wait_for_prefetch().unwrap();

        let target = PublicationUrl::parse("section-1.xhtml#part-2").unwrap();
        assert_eq!(reader.section_index_for_href(&target), Some(1));
        let target_location = reader.position_for_href(&target).unwrap();
        assert_eq!(target_location.section_index, 1);
        assert_eq!(target_location.segment_index, 0);
        reader.go_to_href(&target).unwrap();
        let resolved_location = reader.position_for_href(&target).unwrap();

        assert_eq!(reader.location().section_index, 1);
        assert_eq!(
            reader.location().segment_index,
            target_location.segment_index
        );
        assert_eq!(reader.location().page_index, resolved_location.page_index);
        assert!(reader.location().page_index > 0);
        assert_eq!(source.parse_count(1), 1);
        let parsed_first = source.parse_count(0);
        let mut locator = LocatorV1::at_start(source.book().id.clone(), target);
        locator.progression = None;
        let direct = ReaderSession::open_deferred_with_fonts(
            source.clone(),
            viewport(600, 400),
            ReaderStyle::default(),
            Arc::default(),
            Some(&locator),
        )
        .unwrap();
        assert_eq!(direct.location().section_index, 1);
        assert_eq!(direct.location().page_index, resolved_location.page_index);
        assert_eq!(
            source.parse_count(0),
            parsed_first,
            "opening at a TOC fragment must not parse the cover"
        );
    }

    #[test]
    fn explicit_toc_navigation_keeps_the_clicked_item_active_on_shared_pages() {
        let mut source = CountingSource::new(&["Shared page content".into()]);
        let source_mut = Arc::get_mut(&mut source).unwrap();
        let spine = source_mut.sections[0].id.clone();
        let source_range = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "n0".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "n0".into(),
                text_offset: 19,
            },
        };
        source_mut.sections[0].anchors = vec![
            SectionAnchor {
                page_label: None,
                fragment: "first".into(),
                source: source_range.start.clone(),
            },
            SectionAnchor {
                page_label: None,
                fragment: "second".into(),
                source: SourceAnchor {
                    text_offset: 1,
                    ..source_range.start
                },
            },
        ];
        source_mut.book.table_of_contents = vec![
            TocEntry {
                label: "First".into(),
                href: Some(PublicationUrl::parse("section-0.xhtml#first").unwrap()),
                children: Vec::new(),
            },
            TocEntry {
                label: "Second".into(),
                href: Some(PublicationUrl::parse("section-0.xhtml#second").unwrap()),
                children: Vec::new(),
            },
        ];
        let second_anchor = source_mut.sections[0].anchors[1].source.clone();
        let mut reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();

        assert_eq!(reader.snapshot().active_toc_id.as_deref(), Some("1"));
        let result = reader
            .go_to_href(&PublicationUrl::parse("section-0.xhtml#first").unwrap())
            .unwrap();

        assert_eq!(result.snapshot.active_toc_id.as_deref(), Some("0"));
        assert_eq!(
            reader
                .source_anchor_for_href(&PublicationUrl::parse("section-0.xhtml#second").unwrap())
                .as_ref(),
            Some(&second_anchor)
        );
    }

    #[test]
    fn distant_anchor_navigation_resolves_within_continuous_section_layout() {
        let mut source = CountingSource::new(&["placeholder".into()]);
        let source_mut = Arc::get_mut(&mut source).unwrap();
        let spine = source_mut.sections[0].id.clone();
        let preceding_text_len = FRAGMENT_TEXT_BUDGET * 6 + 100;
        let source_range = |node: &str, length: usize| SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: u64::try_from(length).unwrap(),
            },
        };
        source_mut.sections[0].blocks = vec![
            Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: "a ".repeat(preceding_text_len / 2),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle::default(),
                source: Some(source_range("n0", preceding_text_len)),
            }),
            Block::Text(TextBlock {
                kind: TextBlockKind::Heading(2),
                content: vec![Inline::Text(TextRun {
                    text: "Target".into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle::default(),
                source: Some(source_range("n1", 6)),
            }),
        ];
        source_mut.sections[0].anchors = vec![SectionAnchor {
            page_label: None,
            fragment: "target".into(),
            source: source_range("n1", 6).start,
        }];
        let mut reader =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();
        let target = PublicationUrl::parse("section-0.xhtml#target").unwrap();
        let target_position = reader.position_for_href(&target).unwrap();
        assert_eq!(target_position.segment_index, 0);
        assert!(target_position.page_index > 0);

        reader.go_to_href(&target).unwrap();

        assert_eq!(reader.location().segment_index, 0);
        assert_eq!(reader.location().page_index, target_position.page_index);
        assert!(reader.cache.contains_key(&SegmentKey {
            section_index: 0,
            segment_index: 0,
        }));
        assert_eq!(reader.cache.len(), 1);
        assert_eq!(source.parse_count(0), 1);
    }

    #[test]
    fn large_single_file_books_segment_at_top_level_toc_boundaries() {
        let mut source = CountingSource::new(&["placeholder".into()]);
        let source_mut = Arc::get_mut(&mut source).unwrap();
        let spine = source_mut.sections[0].id.clone();
        let chapter_text_len = LARGE_SECTION_TEXT_BUDGET / 2;
        let source_range = |node: &str| SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: u64::try_from(chapter_text_len).unwrap(),
            },
        };
        source_mut.sections[0].blocks = ["chapter-1", "chapter-2", "chapter-3"]
            .into_iter()
            .map(|node| {
                Block::Text(TextBlock {
                    kind: TextBlockKind::Paragraph,
                    content: vec![Inline::Text(TextRun {
                        text: "a".repeat(chapter_text_len),
                        style: TextStyle::default(),
                        link: None,
                    })],
                    style: BlockStyle::default(),
                    source: Some(source_range(node)),
                })
            })
            .collect();
        source_mut.sections[0].anchors = ["chapter-2", "chapter-3"]
            .into_iter()
            .map(|fragment| SectionAnchor {
                page_label: None,
                fragment: fragment.into(),
                source: source_range(fragment).start,
            })
            .collect();
        source_mut.book.table_of_contents = vec![
            TocEntry {
                label: "Chapter 1".into(),
                href: Some(PublicationUrl::parse("section-0.xhtml").unwrap()),
                children: Vec::new(),
            },
            TocEntry {
                label: "Chapter 2".into(),
                href: Some(PublicationUrl::parse("section-0.xhtml#chapter-2").unwrap()),
                children: Vec::new(),
            },
            TocEntry {
                label: "Chapter 3".into(),
                href: Some(PublicationUrl::parse("section-0.xhtml#chapter-3").unwrap()),
                children: Vec::new(),
            },
        ];

        let mut reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();
        assert_eq!(reader.location().segment_count, 3);

        let target = PublicationUrl::parse("section-0.xhtml#chapter-3").unwrap();
        reader.go_to_href(&target).unwrap();
        assert_eq!(reader.location().segment_index, 2);

        assert_eq!(reader.location().page_index, 0);
    }

    #[test]
    fn toc_and_total_progression_advance_across_page_boundaries() {
        let mut source = CountingSource::new(&["placeholder".into()]);
        let source_mut = Arc::get_mut(&mut source).unwrap();
        let spine = source_mut.sections[0].id.clone();
        let preceding_text_len = FRAGMENT_TEXT_BUDGET * 4 + 100;
        let source_range = |node: &str, length: u64| SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: length,
            },
        };
        source_mut.sections[0].blocks = vec![
            Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: "a ".repeat(preceding_text_len / 2),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle::default(),
                source: Some(source_range(
                    "n0",
                    u64::try_from(preceding_text_len).unwrap(),
                )),
            }),
            Block::Text(TextBlock {
                kind: TextBlockKind::Heading(2),
                content: vec![Inline::Text(TextRun {
                    text: "Later".into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle::default(),
                source: Some(source_range("n1", 5)),
            }),
        ];
        source_mut.sections[0].anchors = vec![SectionAnchor {
            page_label: None,
            fragment: "later".into(),
            source: source_range("n1", 5).start,
        }];
        source_mut.book.table_of_contents = vec![
            TocEntry {
                label: "Start".into(),
                href: Some(PublicationUrl::parse("section-0.xhtml").unwrap()),
                children: Vec::new(),
            },
            TocEntry {
                label: "Later".into(),
                href: Some(PublicationUrl::parse("section-0.xhtml#later").unwrap()),
                children: Vec::new(),
            },
        ];
        let mut reader =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();
        assert_eq!(reader.snapshot().active_toc_id.as_deref(), Some("0"));
        let mut previous_progress = reader.snapshot().total_progression;

        for _ in 0..100 {
            let result = reader.turn_page(PageDirection::Next).unwrap();
            assert!(result.snapshot.total_progression > previous_progress);
            previous_progress = result.snapshot.total_progression;
            if result.snapshot.active_toc_id.as_deref() == Some("1") {
                assert_eq!(result.snapshot.location.segment_index, 1);
                assert_eq!(result.snapshot.location.page_index, 0);
                assert_eq!(source.parse_count(0), 1);
                return;
            }
        }
        panic!("reader did not reach the later fragment TOC anchor");
    }

    fn ready_scroll_neighbor(
        reader: &mut ReaderSession,
        page: &ReaderSectionPage,
        direction: PageDirection,
    ) -> ReaderSectionPage {
        for _ in 0..3 {
            match reader.try_scroll_neighbor(page.position, direction, || {}).unwrap() {
                ScrollNeighbor::Ready(pages) => return pages.into_iter().next().unwrap(),
                ScrollNeighbor::Pending => reader.wait_for_prefetch().unwrap(),
                ScrollNeighbor::Boundary => panic!("expected another segment"),
            }
        }
        panic!("neighbour never became ready");
    }

    #[test]
    fn scroll_prefetch_wakes_without_navigation_and_rejects_stale_pages() {
        let source = CountingSource::with_background_delay(
            &["first".into(), "second".into()],
            Duration::from_millis(200),
        );
        let mut reader = ReaderSession::open(source, viewport(600, 400), ReaderStyle {
            spread: SpreadMode::Scroll,
            ..ReaderStyle::default()
        }).unwrap();
        let first = reader.current_scroll_segment().remove(0);
        let (tx, rx) = std::sync::mpsc::channel();
        let started = Instant::now();
        let next = reader.try_scroll_neighbor(first.position, PageDirection::Next, move || {
            let _ = tx.send(());
        }).unwrap();
        assert!(matches!(next, ScrollNeighbor::Pending));
        assert!(started.elapsed() < Duration::from_millis(150));
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let second = ready_scroll_neighbor(&mut reader, &first, PageDirection::Next);
        assert_eq!(reader.current_position(), first.position);
        assert_eq!(second.position.section_index, 1);
        assert!(matches!(reader.try_scroll_neighbor(second.position, PageDirection::Next, || {}).unwrap(), ScrollNeighbor::Boundary));
        reader.set_scroll_position(&second).unwrap();
        let previous = ready_scroll_neighbor(&mut reader, &second, PageDirection::Previous);
        assert!(Arc::ptr_eq(&first.page, &previous.page));
        reader.set_scroll_position(&previous).unwrap();
        reader.refresh_source().unwrap();
        assert!(reader.set_scroll_position(&previous).is_err());
    }

    #[test]
    fn adjacent_prefetch_never_blocks_the_caller_thread() {
        let source = CountingSource::with_background_delay(
            &["第一章".into(), "第二章".into()],
            Duration::from_millis(300),
        );
        let mut reader =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();

        let started = Instant::now();
        reader.prefetch_adjacent().unwrap();
        assert!(started.elapsed() < Duration::from_millis(100));

        reader.wait_for_prefetch().unwrap();
        assert_eq!(source.parse_count(1), 1);
    }

    #[test]
    fn interactive_page_turn_waits_in_background_instead_of_blocking() {
        let blocking_source = CountingSource::with_background_delay(
            &["first".into(), "second".into()],
            Duration::from_millis(300),
        );
        let mut blocking_reader =
            ReaderSession::open(blocking_source, viewport(600, 400), ReaderStyle::default())
                .unwrap();
        let blocking_started = Instant::now();
        let blocking_result = blocking_reader.turn_page(PageDirection::Next).unwrap();
        let blocking_elapsed = blocking_started.elapsed();
        assert_eq!(blocking_result.outcome, NavigationOutcome::Moved);
        assert!(blocking_elapsed >= Duration::from_millis(250));

        let source = CountingSource::with_background_delay(
            &["first".into(), "second".into()],
            Duration::from_millis(300),
        );
        let mut reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();
        let nonblocking_started = Instant::now();
        let attempt = reader.try_turn_page(PageDirection::Next).unwrap();
        let nonblocking_elapsed = nonblocking_started.elapsed();

        assert_eq!(attempt, NavigationAttempt::Pending);
        assert!(nonblocking_elapsed < Duration::from_millis(100));
        assert!(blocking_elapsed > nonblocking_elapsed * 2);
        assert_eq!(reader.location().section_index, 0);

        reader.wait_for_prefetch().unwrap();
        let attempt = reader.try_turn_page(PageDirection::Next).unwrap();
        let NavigationAttempt::Ready(result) = attempt else {
            panic!("prefetched destination should be ready");
        };
        assert_eq!(result.outcome, NavigationOutcome::Moved);
        assert_eq!(result.snapshot.location.section_index, 1);
    }

    #[test]
    fn interactive_focus_chapter_turn_waits_in_background_in_both_directions() {
        let source = CountingSource::with_background_delay(
            &["first".into(), "large target".into(), "third".into()],
            Duration::from_millis(300),
        );
        let mut reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();

        let started = Instant::now();
        let attempt = reader
            .try_go_to_adjacent_reading_unit(PageDirection::Next)
            .unwrap();
        assert_eq!(attempt, NavigationAttempt::Pending);
        assert!(started.elapsed() < Duration::from_millis(100));
        reader.wait_for_prefetch().unwrap();
        let NavigationAttempt::Ready(result) = reader
            .try_go_to_adjacent_reading_unit(PageDirection::Next)
            .unwrap()
        else {
            panic!("next chapter should be ready after prefetch");
        };
        assert_eq!(result.snapshot.location.section_index, 1);

        let source = CountingSource::with_background_delay(
            &["first".into(), "large target".into(), "third".into()],
            Duration::from_millis(300),
        );
        let mut reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();
        reader.go_to_section(2).unwrap();
        let started = Instant::now();
        let attempt = reader
            .try_go_to_adjacent_reading_unit(PageDirection::Previous)
            .unwrap();
        assert_eq!(attempt, NavigationAttempt::Pending);
        assert!(started.elapsed() < Duration::from_millis(100));
        reader.wait_for_prefetch().unwrap();
        let NavigationAttempt::Ready(result) = reader
            .try_go_to_adjacent_reading_unit(PageDirection::Previous)
            .unwrap()
        else {
            panic!("previous chapter should be ready after prefetch");
        };
        assert_eq!(result.snapshot.location.section_index, 1);
    }

    #[test]
    fn interactive_toc_navigation_does_not_parse_the_target_on_the_caller() {
        for by_id in [false, true] {
            let mut source = CountingSource::with_background_delay(
                &["first".into(), "large target".into()],
                Duration::from_millis(300),
            );
            Arc::get_mut(&mut source).unwrap().book.table_of_contents = vec![TocEntry {
                label: "Target".into(),
                href: Some(PublicationUrl::parse("section-1.xhtml#target").unwrap()),
                children: Vec::new(),
            }];
            let target = PublicationUrl::parse("section-1.xhtml#target").unwrap();
            let mut reader =
                ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();

            let started = Instant::now();
            let attempt = if by_id {
                reader.try_go_to_toc("0")
            } else {
                reader.try_go_to_href(&target)
            }
            .unwrap();
            assert_eq!(attempt, NavigationAttempt::Pending);
            assert!(started.elapsed() < Duration::from_millis(100));
            reader.wait_for_prefetch().unwrap();
            let NavigationAttempt::Ready(result) = (if by_id {
                reader.try_go_to_toc("0")
            } else {
                reader.try_go_to_href(&target)
            })
            .unwrap() else {
                panic!("TOC target should be ready after prefetch");
            };
            assert_eq!(result.snapshot.location.section_index, 1);
        }
    }

    #[test]
    fn background_section_parse_does_not_block_snapshot_updates() {
        let mut source = CountingSource::with_background_delay(
            &["first".into(), "second".into()],
            Duration::from_millis(300),
        );
        Arc::get_mut(&mut source).unwrap().book.table_of_contents = vec![TocEntry {
            label: "Second".into(),
            href: Some(PublicationUrl::parse("section-1.xhtml").unwrap()),
            children: Vec::new(),
        }];
        let mut reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();
        reader.prefetch_adjacent().unwrap();
        thread::sleep(Duration::from_millis(30));

        let started = Instant::now();
        let _snapshot = reader.snapshot();

        assert!(started.elapsed() < Duration::from_millis(100));
        reader.wait_for_prefetch().unwrap();
    }

    #[test]
    fn resize_rebuilds_layout_and_preserves_approximate_progress() {
        let source = CountingSource::new(&["调整窗口后保持阅读进度。".repeat(600)]);
        let mut reader =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();
        let old_count = reader.location().page_count;
        assert!(old_count > 4);
        for _ in 0..old_count / 2 {
            reader.turn_page(PageDirection::Next).unwrap();
        }
        let old_fraction = page_fraction(reader.location().page_index, old_count);

        reader.resize(viewport(500, 300)).unwrap();

        let location = reader.location();
        let new_fraction = page_fraction(location.page_index, location.page_count);
        let one_page = page_fraction(1, location.page_count);
        assert!((new_fraction - old_fraction).abs() <= one_page);
        assert_eq!(source.parse_count(0), 1);
        assert_eq!(reader.cached_segment_count(), 1);
    }

    #[test]
    fn font_family_change_rebuilds_layout_and_preserves_approximate_progress() {
        let source = CountingSource::new(&["字体切换后保持阅读进度。".repeat(600)]);
        let mut reader =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();
        let old_count = reader.location().page_count;
        assert!(old_count > 4);
        for _ in 0..old_count / 2 {
            reader.turn_page(PageDirection::Next).unwrap();
        }
        let old_fraction = page_fraction(reader.location().page_index, old_count);

        let mut style = reader.style();
        style.typography.default_font = ReaderDefaultFont::SansSerif;
        reader.set_style(style).unwrap();

        let location = reader.location();
        let new_fraction = page_fraction(location.page_index, location.page_count);
        let one_page = page_fraction(1, location.page_count);
        assert!((new_fraction - old_fraction).abs() <= one_page);
        assert_eq!(
            reader.style().typography.default_font,
            ReaderDefaultFont::SansSerif
        );
        assert_eq!(source.parse_count(0), 1);
        assert_eq!(reader.cached_segment_count(), 1);
    }

    #[test]
    fn source_refresh_reparses_and_preserves_approximate_progress() {
        let source = CountingSource::new(&["派生正文刷新后保持阅读进度。".repeat(600)]);
        let mut reader =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();
        let old_count = reader.location().page_count;
        for _ in 0..old_count / 2 {
            reader.turn_page(PageDirection::Next).unwrap();
        }
        let old_fraction = page_fraction(reader.location().page_index, old_count);

        reader.refresh_source().unwrap();

        let location = reader.location();
        let new_fraction = page_fraction(location.page_index, location.page_count);
        let one_page = page_fraction(1, location.page_count);
        assert!((new_fraction - old_fraction).abs() <= one_page);
        assert_eq!(source.parse_count(0), 2);
        assert_eq!(reader.cached_segment_count(), 1);
    }

    #[test]
    fn source_refresh_preserves_the_first_visible_source_anchor_after_repagination() {
        let original = CountingSource::new(&["stable anchor ".repeat(1_600)]);
        let derived = CountingSource::new(&["stable anchor ".repeat(2_400)]);
        let source = SwitchingSource::new(&original, &derived);
        let mut reader =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();
        for _ in 0..reader.location().page_count / 2 {
            reader.turn_page(PageDirection::Next).unwrap();
        }
        let anchor = reader.current_page().leading_source_range().unwrap().start;

        source.set_derived(true);
        reader.refresh_source().unwrap();

        assert!(reader.current_page().contains_source_anchor(&anchor));
    }

    #[test]
    fn source_refresh_rebuilds_navigation_when_reading_order_changes() {
        let original = CountingSource::new(&[
            "Original page one".into(),
            "Original page two".into(),
            "Original page three".into(),
        ]);
        let derived = CountingSource::new(&["Continuous OCR section".into()]);
        let source = SwitchingSource::new(&original, &derived);
        let mut reader =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();

        source.set_derived(true);
        let derived_target = source.derived_book.sections[0].href.clone();
        let snapshot = reader
            .refresh_source_with_style_at_href(ReaderStyle::default(), Some(&derived_target))
            .unwrap();
        assert_eq!(snapshot.location.section_index, 0);
        assert_eq!(reader.section_index_for_href(&derived_target), Some(0));
        assert_eq!(reader.section_count(), 1);

        source.set_derived(false);
        let original_target = source.original_book.sections[2].href.clone();
        let snapshot = reader
            .refresh_source_with_style_at_href(ReaderStyle::default(), Some(&original_target))
            .unwrap();
        assert_eq!(snapshot.location.section_index, 2);
        assert_eq!(reader.section_index_for_href(&original_target), Some(2));
        assert_eq!(reader.section_count(), 3);
    }

    #[test]
    fn toc_items_preserve_reading_order_depth_and_ancestry() {
        let first_target = PublicationUrl::parse("text/chapter-1.xhtml").unwrap();
        let child_target = PublicationUrl::parse("text/chapter-1.xhtml#part-1").unwrap();
        let items = flatten_toc(&[
            TocEntry {
                label: "第一章".into(),
                href: Some(first_target.clone()),
                children: vec![TocEntry {
                    label: "第一节".into(),
                    href: Some(child_target.clone()),
                    children: Vec::new(),
                }],
            },
            TocEntry {
                label: "第二章".into(),
                href: None,
                children: Vec::new(),
            },
        ]);

        assert_eq!(items.len(), 3);
        assert_eq!((items[0].label.as_str(), items[0].depth), ("第一章", 0));
        assert_eq!(items[0].target.as_ref(), Some(&first_target));
        assert!(items[0].has_children);
        assert!(items[0].ancestors.is_empty());
        assert_eq!((items[1].label.as_str(), items[1].depth), ("第一节", 1));
        assert_eq!(items[1].target.as_ref(), Some(&child_target));
        assert_eq!(items[1].ancestors, ["0"]);
        assert_eq!((items[2].label.as_str(), items[2].depth), ("第二章", 0));
        assert!(items[2].target.is_none());
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "the fixture mirrors one complete TOC hierarchy"
    )]
    fn chapter_prelude_and_leaf_targets_are_independent_reading_units() {
        let mut source = CountingSource::new(&["placeholder".into()]);
        let source_mut = Arc::get_mut(&mut source).unwrap();
        let spine = source_mut.sections[0].id.clone();
        let block = |node: &str, text: &str| {
            Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle::default(),
                source: Some(SourceRange {
                    start: SourceAnchor {
                        spine: spine.clone(),
                        node: node.into(),
                        text_offset: 0,
                    },
                    end: SourceAnchor {
                        spine: spine.clone(),
                        node: node.into(),
                        text_offset: u64::try_from(text.chars().count()).unwrap(),
                    },
                }),
            })
        };
        source_mut.sections[0].blocks = vec![
            block("intro", "Introduction"),
            block("leaf-a", "First leaf"),
            block("leaf-b", "Second leaf"),
        ];
        source_mut.sections[0].anchors = vec![
            SectionAnchor {
                page_label: None,
                fragment: "chapter".into(),
                source: SourceAnchor {
                    spine: spine.clone(),
                    node: "intro".into(),
                    text_offset: 0,
                },
            },
            SectionAnchor {
                page_label: None,
                fragment: "leaf-a".into(),
                source: SourceAnchor {
                    spine: spine.clone(),
                    node: "leaf-a".into(),
                    text_offset: 0,
                },
            },
            SectionAnchor {
                page_label: None,
                fragment: "leaf-b".into(),
                source: SourceAnchor {
                    spine: spine.clone(),
                    node: "leaf-b".into(),
                    text_offset: 0,
                },
            },
        ];
        source_mut.book.table_of_contents = vec![TocEntry {
            label: "Chapter".into(),
            href: Some(PublicationUrl::parse("section-0.xhtml#chapter").unwrap()),
            children: vec![
                TocEntry {
                    label: "Leaf A".into(),
                    href: Some(PublicationUrl::parse("section-0.xhtml#leaf-a").unwrap()),
                    children: Vec::new(),
                },
                TocEntry {
                    label: "Leaf B".into(),
                    href: Some(PublicationUrl::parse("section-0.xhtml#leaf-b").unwrap()),
                    children: Vec::new(),
                },
            ],
        }];

        let mut reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();
        assert_eq!(
            reader.reading_unit_location(),
            ReadingUnitLocation { index: 0, count: 3 }
        );
        assert_eq!(reader.location().segment_count, 3);
        let start = reader.current_scroll_segment().remove(0);
        let a = ready_scroll_neighbor(&mut reader, &start, PageDirection::Next);
        let b = ready_scroll_neighbor(&mut reader, &a, PageDirection::Next);
        assert_eq!(reader.reading_unit_location().index, 0);
        assert_eq!(reader.set_scroll_position(&b).unwrap().active_toc_id.as_deref(), Some("0/1"));
        assert_eq!(reader.reading_unit_location().index, 2);
        reader.set_scroll_position(&start).unwrap();
        let prelude_ranges = reader.current_reading_unit_source_ranges().unwrap();
        assert_eq!(prelude_ranges.len(), 1);
        assert_eq!(prelude_ranges[0].start.node, "intro");

        let result = reader
            .go_to_adjacent_reading_unit(PageDirection::Next)
            .unwrap();
        assert_eq!(result.outcome, NavigationOutcome::Moved);
        assert_eq!(
            reader.reading_unit_location(),
            ReadingUnitLocation { index: 1, count: 3 }
        );
        let first_leaf_ranges = reader.current_reading_unit_source_ranges().unwrap();
        assert_eq!(first_leaf_ranges.len(), 1);
        assert_eq!(first_leaf_ranges[0].start.node, "leaf-a");
        assert_eq!(reader.location().segment_index, 1);

        reader
            .go_to_adjacent_reading_unit(PageDirection::Next)
            .unwrap();
        let second_leaf_ranges = reader.current_reading_unit_source_ranges().unwrap();
        assert_eq!(second_leaf_ranges.len(), 1);
        assert_eq!(second_leaf_ranges[0].start.node, "leaf-b");
        assert_eq!(reader.location().segment_index, 2);

        // A resize invalidates every sibling layout. Asking for the current
        // unit must not repopulate those siblings, including after navigation.
        for (unit, width) in [(2, 510), (0, 520), (1, 530)] {
            reader.go_to_reading_unit(0, unit).unwrap();
            reader.resize(viewport(width, 180)).unwrap();
            let pages = reader.current_reading_unit_pages().unwrap();
            assert!(!pages.is_empty());
            assert!(pages.iter().all(|page| page.position.segment_index == unit));
            assert!(reader.cache.keys().all(|key| key.segment_index == unit));
            assert!(pages.first().unwrap().visible_top.is_some());
            assert!(pages.last().unwrap().visible_bottom.is_some());
            for page in &pages {
                reader.set_visible_position(page.position).unwrap();
                assert_eq!(reader.reading_unit_location().index, unit);
                assert!(reader.cache.keys().all(|key| key.segment_index == unit));
            }
        }

        // A unit can intersect more than one layout segment. Keep every
        // intersecting segment without pulling in the next sibling.
        let mut prepared = prepare_section(
            reader.source.parse_section(0).unwrap(),
            &HashSet::new(),
            &[None, Some("leaf-a".into()), Some("leaf-b".into())],
        );
        assert_eq!(prepared.segments.len(), 3);
        prepared.reading_units[0].fragment_range.end = prepared.reading_units[1].fragment_range.end;
        let prepared = Arc::new(prepared);
        *reader.repository.sections[0].state.lock().unwrap() =
            SectionSlotState::Ready(Arc::downgrade(&prepared));
        reader.cache.clear();
        reader.lru.clear();
        let pages = reader.reading_unit_pages_for_section(0, 0).unwrap();
        assert!(pages.iter().any(|page| page.position.segment_index == 0));
        assert!(pages.iter().any(|page| page.position.segment_index == 1));
        assert!(pages.iter().all(|page| page.position.segment_index < 2));
        assert!(reader.cache.keys().all(|key| key.segment_index < 2));
    }

    #[test]
    fn reading_unit_clipping_keeps_leading_and_trailing_quote_children() {
        let mut source = CountingSource::new(&["placeholder".into()]);
        let data = Arc::get_mut(&mut source).unwrap();
        let spine = data.sections[0].id.clone();
        let text = |node: &str, kind| TextBlock {
            kind,
            content: vec![Inline::Text(TextRun {
                text: node.into(),
                style: Default::default(),
                link: None,
            })],
            style: Default::default(),
            source: Some(SourceRange {
                start: SourceAnchor {
                    spine: spine.clone(),
                    node: node.into(),
                    text_offset: 0,
                },
                end: SourceAnchor {
                    spine: spine.clone(),
                    node: node.into(),
                    text_offset: node.len() as u64,
                },
            }),
        };
        let quote = |body: &str, author: &str| {
            let body = text(body, TextBlockKind::Blockquote);
            let author = text(author, TextBlockKind::QuoteAttribution);
            Block::Quote(rebook_publication::QuoteBlock {
                source: Some(SourceRange {
                    start: body.source.as_ref().unwrap().start.clone(),
                    end: author.source.as_ref().unwrap().end.clone(),
                }),
                body: vec![body],
                attribution: Some(author),
            })
        };
        data.sections[0].blocks = vec![
            quote("Opening quotation", "Opening author"),
            Block::Text(text("Middle prose", TextBlockKind::Paragraph)),
            quote("Closing quotation", "Closing author"),
        ];
        let mut expected = Vec::new();
        for block in &data.sections[0].blocks {
            append_block_geometry_sources(block, &mut expected);
        }
        let mut reader = ReaderSession::open(
            source,
            viewport(800, 1200),
            ReaderStyle {
                spread: rebook_layout::SpreadMode::Scroll,
                typesetting: rebook_layout::ReaderTypesetting::unified(),
                ..Default::default()
            },
        )
        .unwrap();
        let pages = reader.current_reading_unit_pages().unwrap();
        assert_eq!(pages.len(), 1);
        let page = &pages[0];
        let bounds = page.page.source_content_bounds(&expected).unwrap();
        assert!(f64::from(page.visible_top.unwrap()) <= bounds.y0 + 0.01);
        assert!(f64::from(page.visible_bottom.unwrap()) >= bounds.y1 - 0.01);
        assert_eq!(page.page.source_quote_bounds(&expected).len(), 2);
    }

    #[test]
    fn chapter_prelude_spans_unlisted_files_without_absorbing_child_preludes() {
        let mut source =
            CountingSource::new(&["Title".into(), "Overview".into(), "Child preface".into()]);
        let data = Arc::get_mut(&mut source).unwrap();
        let text_block = |section: usize, node: &str, kind, text: &str| {
            Block::Text(TextBlock {
                kind,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: Default::default(),
                    link: None,
                })],
                style: Default::default(),
                source: Some(SourceRange {
                    start: SourceAnchor {
                        spine: SpineItemId::new(format!("section-{section}")).unwrap(),
                        node: node.into(),
                        text_offset: 0,
                    },
                    end: SourceAnchor {
                        spine: SpineItemId::new(format!("section-{section}")).unwrap(),
                        node: node.into(),
                        text_offset: text.chars().count() as u64,
                    },
                }),
            })
        };
        data.sections[0].blocks =
            vec![text_block(0, "title", TextBlockKind::Heading(1), "Chapter")];
        data.sections[1].blocks = vec![
            text_block(1, "intro-1", TextBlockKind::Paragraph, "First overview."),
            text_block(1, "intro-2", TextBlockKind::Paragraph, "Second overview."),
        ];
        data.sections[2].blocks = vec![
            text_block(
                2,
                "preface",
                TextBlockKind::Paragraph,
                "Child preface remains here.",
            ),
            text_block(2, "heading-a", TextBlockKind::Heading(2), "Child A"),
            text_block(2, "body-a", TextBlockKind::Paragraph, "Child A body."),
            text_block(2, "heading-b", TextBlockKind::Heading(2), "Child B"),
            text_block(2, "body-b", TextBlockKind::Paragraph, "Child B body."),
        ];
        let child_anchor = block_source(&data.sections[2].blocks[3])
            .unwrap()
            .start
            .clone();
        data.sections[2].anchors.push(SectionAnchor {
            page_label: None,
            fragment: "b".into(),
            source: child_anchor,
        });
        data.book.table_of_contents = vec![TocEntry {
            label: "Chapter".into(),
            href: Some(data.book.sections[0].href.clone()),
            children: vec![
                TocEntry {
                    label: "Child A".into(),
                    href: Some(data.book.sections[2].href.clone()),
                    children: Vec::new(),
                },
                TocEntry {
                    label: "Child B".into(),
                    href: Some(PublicationUrl::parse("section-2.xhtml#b").unwrap()),
                    children: Vec::new(),
                },
            ],
        }];
        let mut reader =
            ReaderSession::open(source.clone(), viewport(800, 600), ReaderStyle::default())
                .unwrap();
        assert_eq!(reader.current_reading_unit_sections(), 0..2);
        let ranges = reader.current_reading_unit_source_ranges().unwrap();
        assert_eq!(
            ranges
                .iter()
                .map(|range| range.start.node.as_str())
                .collect::<Vec<_>>(),
            ["title", "intro-1", "intro-2"]
        );
        let pages = reader.current_reading_unit_pages().unwrap();
        assert!(pages.iter().any(|page| page.position.section_index == 0));
        assert!(pages.iter().any(|page| page.position.section_index == 1));
        assert!(pages.iter().all(|page| page.position.section_index < 2));
        let overview_position = pages
            .iter()
            .find(|page| page.position.section_index == 1)
            .unwrap()
            .position;
        reader.set_visible_position(overview_position).unwrap();
        assert_eq!(reader.current_reading_unit_sections(), 0..2);
        assert!(
            reader
                .set_visible_position(ReaderPosition {
                    section_index: 2,
                    segment_index: 0,
                    page_index: 0
                })
                .is_err()
        );
        reader.go_to_source(&ranges[2].start).unwrap();
        assert_eq!(reader.current_reading_unit_sections(), 0..2);
        let locator = reader.current_locator();
        let mut restored = ReaderSession::open_with_fonts_at_locator(
            source.clone(),
            viewport(800, 600),
            ReaderStyle::default(),
            Arc::default(),
            &locator,
        )
        .unwrap();
        assert_eq!(
            restored.current_reading_unit_source_ranges().unwrap(),
            ranges
        );
        restored
            .go_to_adjacent_reading_unit(PageDirection::Next)
            .unwrap();
        assert_eq!(restored.current_reading_unit_sections(), 2..3);
        let child = restored.current_reading_unit_source_ranges().unwrap();
        assert_eq!(
            child
                .iter()
                .map(|range| range.start.node.as_str())
                .collect::<Vec<_>>(),
            ["preface", "heading-a", "body-a"]
        );
        restored
            .go_to_adjacent_reading_unit(PageDirection::Previous)
            .unwrap();
        assert_eq!(
            restored.current_reading_unit_source_ranges().unwrap(),
            ranges
        );
        for direction in [PageDirection::Next, PageDirection::Previous] {
            loop {
                match restored.try_go_to_adjacent_reading_unit(direction).unwrap() {
                    NavigationAttempt::Ready(_) => break,
                    NavigationAttempt::Pending => restored.wait_for_prefetch().unwrap(),
                }
            }
        }
        assert_eq!(
            restored.current_reading_unit_source_ranges().unwrap(),
            ranges
        );
    }

    #[test]
    fn heading_only_chapter_prelude_joins_the_first_subsection() {
        let spine = SpineItemId::new("chapter").unwrap();
        let block = |node: &str, kind: TextBlockKind, text: &str| {
            Block::Text(TextBlock {
                kind,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle::default(),
                source: Some(SourceRange {
                    start: SourceAnchor {
                        spine: spine.clone(),
                        node: node.into(),
                        text_offset: 0,
                    },
                    end: SourceAnchor {
                        spine: spine.clone(),
                        node: node.into(),
                        text_offset: u64::try_from(text.chars().count()).unwrap(),
                    },
                }),
            })
        };
        let anchor = |fragment: &str, node: &str| SectionAnchor {
            page_label: None,
            fragment: fragment.into(),
            source: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 0,
            },
        };
        let fragments = vec![
            ContentFragment {
                blocks: vec![block("heading", TextBlockKind::Heading(1), "Prelude")],
                anchors: vec![anchor("chapter", "heading")],
            },
            ContentFragment {
                blocks: vec![block("body", TextBlockKind::Paragraph, "First subsection")],
                anchors: vec![anchor("leaf", "body")],
            },
        ];
        let units = build_reading_units(
            &[("chapter".into(), 0), ("leaf".into(), 1)],
            &[Some("chapter".into()), Some("leaf".into())],
            &fragments,
        );

        assert_eq!(units.len(), 1);
        assert_eq!(units[0].fragment_range, 0..2);
        assert_eq!(units[0].start.as_ref().unwrap().node, "body");
    }

    #[test]
    fn fixed_layout_toc_units_span_complete_physical_pages() {
        let mut source = CountingSource::new(&[
            "Chapter title".into(),
            "Section one page one".into(),
            "Section one page two".into(),
            "Next chapter".into(),
            "Section two".into(),
        ]);
        let source_mut = Arc::get_mut(&mut source).unwrap();
        source_mut.book.metadata.layout = RenditionLayout::PrePaginated;
        let target = |index: usize| source_mut.book.sections[index].href.clone();
        source_mut.book.table_of_contents = vec![
            TocEntry {
                label: "Chapter 1".into(),
                href: Some(target(0)),
                children: vec![TocEntry {
                    label: "Section 1.1".into(),
                    href: Some(target(1)),
                    children: Vec::new(),
                }],
            },
            TocEntry {
                label: "Chapter 2".into(),
                href: Some(target(3)),
                children: vec![TocEntry {
                    label: "Section 2.1".into(),
                    href: Some(target(4)),
                    children: Vec::new(),
                }],
            },
        ];

        let mut reader = ReaderSession::open(
            source,
            viewport(600, 400),
            ReaderStyle {
                spread: SpreadMode::Scroll,
                ..ReaderStyle::default()
            },
        )
        .unwrap();
        assert_eq!(
            reader.reading_unit_location(),
            ReadingUnitLocation { index: 0, count: 4 }
        );
        assert_eq!(reader.current_reading_unit_pages().unwrap().len(), 1);

        let start = reader.current_scroll_segment().remove(0);
        let a = ready_scroll_neighbor(&mut reader, &start, PageDirection::Next);
        let b = ready_scroll_neighbor(&mut reader, &a, PageDirection::Next);
        let c = ready_scroll_neighbor(&mut reader, &b, PageDirection::Next);
        assert_eq!(reader.reading_unit_location().index, 0);
        reader.set_scroll_position(&c).unwrap();
        assert_eq!(reader.reading_unit_location().index, 2);
        reader.set_scroll_position(&start).unwrap();

        reader
            .go_to_adjacent_reading_unit(PageDirection::Next)
            .unwrap();
        let pages = reader.current_reading_unit_pages().unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].position.section_index, 1);
        assert_eq!(pages[1].position.section_index, 2);
        let snapshot = reader.set_visible_position(pages[1].position).unwrap();
        assert_eq!(snapshot.location.section_index, 2);
        assert_eq!(
            reader.reading_unit_location(),
            ReadingUnitLocation { index: 1, count: 4 }
        );
    }

    #[test]
    fn rtl_cover_and_pairs_keep_spine_order_when_turning_both_ways() {
        use rebook_publication::{
            FIXED_CANVAS_PAIR, FIXED_CANVAS_PROPERTY, FIXED_CANVAS_RTL, FIXED_CANVAS_SECOND,
        };
        let mut source = LazyFixedSource::new(4);
        let pages = &mut Arc::get_mut(&mut source).unwrap().book.sections;
        for (page, marker) in pages.iter_mut().zip([
            rebook_publication::FIXED_CANVAS_LEFT,
            FIXED_CANVAS_PAIR,
            FIXED_CANVAS_SECOND,
            rebook_publication::FIXED_CANVAS_RIGHT,
        ]) {
            page.properties = vec![
                FIXED_CANVAS_PROPERTY.into(),
                FIXED_CANVAS_RTL.into(),
                marker.into(),
            ];
        }
        let mut reader = ReaderSession::open(
            source,
            viewport(1200, 900),
            ReaderStyle {
                spread: SpreadMode::Double,
                ..ReaderStyle::default()
            },
        )
        .unwrap();
        let cover = reader.current_spread().unwrap();
        assert!(cover.secondary.is_none() && cover.primary_offset_x == 0.);
        reader.turn_page(PageDirection::Next).unwrap();
        let pair = reader.current_spread_pages().unwrap();
        assert_eq!((pair[0].0.section_index, pair[1].0.section_index), (1, 2));
        assert!(pair[0].2 > pair[1].2);
        reader.turn_page(PageDirection::Next).unwrap();
        let last = reader.current_spread().unwrap();
        assert!(last.secondary.is_none() && last.primary_offset_x > 0.);
        assert!(matches!(
            reader.try_turn_page(PageDirection::Previous).unwrap(),
            NavigationAttempt::Ready(_)
        ));
        assert_eq!(reader.current_position().section_index, 1);
        reader.turn_page(PageDirection::Previous).unwrap();
        assert_eq!(reader.current_position().section_index, 0);
    }

    #[test]
    fn fixed_layout_scroll_units_materialize_only_nearby_pages() {
        let source = LazyFixedSource::new(3);
        let mut reader = ReaderSession::open(
            Arc::clone(&source) as Arc<dyn BookSource>,
            viewport(600, 400),
            ReaderStyle {
                spread: SpreadMode::Scroll,
                ..ReaderStyle::default()
            },
        )
        .unwrap();

        let pages = reader.current_reading_unit_pages().unwrap();
        assert_eq!(pages.len(), 3);
        assert!(!pages[0].placeholder);
        assert!(pages[1].placeholder);
        assert!(pages[2].placeholder);
        assert_eq!(source.parse_counts[0].load(Ordering::Relaxed), 1);
        assert_eq!(source.parse_counts[1].load(Ordering::Relaxed), 0);
        assert_eq!(source.parse_counts[2].load(Ordering::Relaxed), 0);
        assert_eq!(source.raster_counts[0].load(Ordering::Relaxed), 1);
        assert_eq!(source.raster_counts[1].load(Ordering::Relaxed), 0);

        let target = pages[1].position;
        assert!(!reader.try_materialize_position(target).unwrap());
        let deadline = Instant::now() + Duration::from_secs(2);
        while !reader.try_materialize_position(target).unwrap() {
            assert!(Instant::now() < deadline, "background page did not finish");
            std::thread::yield_now();
        }

        let pages = reader.current_reading_unit_pages().unwrap();
        assert!(!pages[1].placeholder);
        assert!(pages[2].placeholder);
        assert_eq!(source.parse_counts[1].load(Ordering::Relaxed), 1);
        assert_eq!(source.raster_counts[1].load(Ordering::Relaxed), 1);
        assert_eq!(source.parse_counts[2].load(Ordering::Relaxed), 0);
    }

    #[test]
    fn parent_only_toc_keeps_the_spine_as_one_reading_unit() {
        let mut source = CountingSource::new(&["content".into()]);
        Arc::get_mut(&mut source).unwrap().book.table_of_contents = vec![TocEntry {
            label: "Chapter".into(),
            href: Some(PublicationUrl::parse("section-0.xhtml#chapter").unwrap()),
            children: vec![TocEntry {
                label: "Non-navigable leaf".into(),
                href: None,
                children: Vec::new(),
            }],
        }];
        let mut reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();

        assert_eq!(
            reader.reading_unit_location(),
            ReadingUnitLocation { index: 0, count: 1 }
        );
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "the fixture covers both source chunks, TOC navigation and locator restoration"
    )]
    fn storage_chunk_prefix_joins_the_previous_reading_unit_until_the_real_heading() {
        let mut source =
            CountingSource::new(&["Direct manipulation".into(), "Continuation".into()]);
        let data = Arc::get_mut(&mut source).unwrap();
        let block = |section: usize, node: &str, text: &str, kind| {
            let Block::Text(mut block) = data.sections[section].blocks[0].clone() else {
                unreachable!();
            };
            block.kind = kind;
            block.content = vec![Inline::Text(TextRun {
                text: text.into(),
                style: Default::default(),
                link: None,
            })];
            block.source = Some(SourceRange {
                start: SourceAnchor {
                    spine: data.sections[section].id.clone(),
                    node: node.into(),
                    text_offset: 0,
                },
                end: SourceAnchor {
                    spine: data.sections[section].id.clone(),
                    node: node.into(),
                    text_offset: u64::try_from(text.len()).unwrap(),
                },
            });
            Block::Text(block)
        };
        let previous = vec![
            block(
                0,
                "direct",
                "2.5.1.3 Direct Manipulation",
                TextBlockKind::Heading(5),
            ),
            block(
                0,
                "direct-body",
                "First part of the subsection.",
                TextBlockKind::Paragraph,
            ),
        ];
        let continuation = vec![
            block(
                1,
                "caption",
                "Figure 2.24 A command line interface.",
                TextBlockKind::Paragraph,
            ),
            block(
                1,
                "continued-body",
                "by Ivan Sutherland in Sketchpad.",
                TextBlockKind::Paragraph,
            ),
            block(
                1,
                "windows",
                "2.5.1.4 Window Managers",
                TextBlockKind::Heading(5),
            ),
            block(
                1,
                "windows-body",
                "A window manager is a software package.",
                TextBlockKind::Paragraph,
            ),
            block(
                1,
                "drawing",
                "2.5.1.5 Drawing Programs",
                TextBlockKind::Heading(5),
            ),
            block(
                1,
                "drawing-body",
                "For creating graphics.",
                TextBlockKind::Paragraph,
            ),
        ];
        data.sections[0].blocks = previous;
        data.sections[1].blocks = continuation;
        data.sections[0].anchors = vec![SectionAnchor {
            page_label: None,
            fragment: "direct".into(),
            source: block_source(&data.sections[0].blocks[0])
                .unwrap()
                .start
                .clone(),
        }];
        data.sections[1].anchors = [2, 4]
            .into_iter()
            .map(|index| {
                let source = block_source(&data.sections[1].blocks[index])
                    .unwrap()
                    .start
                    .clone();
                SectionAnchor {
                    page_label: None,
                    fragment: source.node.clone(),
                    source,
                }
            })
            .collect();
        data.book.sections[1]
            .properties
            .push(rebook_publication::CONTINUATION_SECTION_PROPERTY.into());
        data.book.table_of_contents = [(0, "direct"), (1, "windows"), (1, "drawing")]
            .into_iter()
            .map(|(section, fragment)| TocEntry {
                label: fragment.into(),
                href: Some(
                    data.book.sections[section]
                        .href
                        .resolve(&format!("#{fragment}"))
                        .unwrap(),
                ),
                children: Vec::new(),
            })
            .collect();
        let windows = data.book.table_of_contents[1].href.clone().unwrap();
        let prefix_nodes = |reader: &mut ReaderSession| {
            reader
                .current_reading_unit_source_ranges()
                .unwrap()
                .into_iter()
                .map(|range| range.start.node)
                .collect::<Vec<_>>()
        };
        for typesetting in [TypesettingMode::Book, TypesettingMode::Unified] {
            let mut style = ReaderStyle::default();
            style.typesetting.mode = typesetting;
            let mut reader =
                ReaderSession::open(source.clone(), viewport(800, 600), style).unwrap();
            let expected = ["direct", "direct-body", "caption", "continued-body"];
            assert_eq!(reader.snapshot().active_toc_id.as_deref(), Some("0"));
            assert_eq!(prefix_nodes(&mut reader), expected);
            assert_eq!(reader.current_reading_unit_sections(), 0..2);
            assert_eq!(reader.reading_unit_location().index, 0);
            let group = Arc::downgrade(reader.current_continuous_unit().unwrap());
            let memory = reader.cache_stats();
            assert_eq!(memory.segments, 2);
            assert!(
                reader
                    .current_continuous_unit()
                    .unwrap()
                    .layouts
                    .iter()
                    .all(|(_, layout)| {
                        layout.pages.iter().all(|page| Arc::strong_count(page) == 1)
                    })
            );
            let pages = reader.current_reading_unit_pages().unwrap();
            assert!(pages.iter().any(|page| page.position.section_index == 0));
            let continuation = pages
                .iter()
                .find(|page| page.position.section_index == 1)
                .unwrap();
            assert!(continuation.visible_top.is_some());
            assert!(continuation.visible_bottom.is_some());
            let position = continuation.position;
            assert!(
                !reader
                    .cached_visible_text_fragments_for_pages(&[position])
                    .is_empty()
            );
            drop(pages);
            reader.set_visible_position(position).unwrap();
            assert_eq!(reader.cache_stats().layout_bytes, memory.layout_bytes);
            assert_eq!(reader.current_reading_unit_sections(), 0..2);
            assert_eq!(reader.reading_unit_location().index, 0);
            assert_eq!(prefix_nodes(&mut reader), expected);
            let locator = reader.current_locator();
            reader
                .go_to_adjacent_reading_unit(PageDirection::Next)
                .unwrap();
            assert_eq!(reader.snapshot().active_toc_id.as_deref(), Some("1"));
            assert_eq!(reader.current_reading_unit_sections(), 1..2);
            assert_eq!(prefix_nodes(&mut reader), ["windows", "windows-body"]);
            reader.cache_capacity = 1;
            reader.evict();
            assert!(
                group.upgrade().is_none(),
                "obsolete joined views must be evictable"
            );
            reader
                .go_to_adjacent_reading_unit(PageDirection::Previous)
                .unwrap();
            assert_eq!(reader.current_position().section_index, 0);
            assert_eq!(prefix_nodes(&mut reader), expected);
            assert_eq!(reader.snapshot().active_toc_id.as_deref(), Some("0"));
            reader.go_to_href(&windows).unwrap();
            assert_eq!(prefix_nodes(&mut reader), ["windows", "windows-body"]);
            let mut restored = ReaderSession::open_with_fonts_at_locator(
                source.clone(),
                viewport(760, 580),
                reader.style().clone(),
                Arc::default(),
                &locator,
            )
            .unwrap();
            restored.resize(viewport(650, 480)).unwrap();
            assert_eq!(prefix_nodes(&mut restored), expected);
            assert_eq!(restored.reading_unit_location().index, 0);
            assert_eq!(restored.snapshot().active_toc_id.as_deref(), Some("0"));
            for (direction, expected_toc) in
                [(PageDirection::Next, "1"), (PageDirection::Previous, "0")]
            {
                loop {
                    match restored.try_go_to_adjacent_reading_unit(direction).unwrap() {
                        NavigationAttempt::Pending => restored.wait_for_prefetch().unwrap(),
                        NavigationAttempt::Ready(_) => break,
                    }
                }
                assert_eq!(
                    restored.snapshot().active_toc_id.as_deref(),
                    Some(expected_toc)
                );
            }
            assert_eq!(prefix_nodes(&mut restored), expected);
        }
    }

    #[test]
    fn continuation_units_cross_multiple_chunks_and_stop_at_a_leading_toc_target() {
        let mut source = CountingSource::new(&[
            "First part.".into(),
            "Middle part.".into(),
            "Last part.".into(),
            "Next subsection.".into(),
            "Unrelated chapter.".into(),
        ]);
        let data = Arc::get_mut(&mut source).unwrap();
        for index in 1..=3 {
            data.book.sections[index]
                .properties
                .push(rebook_publication::CONTINUATION_SECTION_PROPERTY.into());
        }
        for index in [0, 3] {
            let anchor = block_source(&data.sections[index].blocks[0])
                .unwrap()
                .start
                .clone();
            data.sections[index].anchors.push(SectionAnchor {
                page_label: None,
                fragment: "heading".into(),
                source: anchor,
            });
            data.book.table_of_contents.push(TocEntry {
                label: format!("Subsection {index}"),
                href: Some(data.book.sections[index].href.resolve("#heading").unwrap()),
                children: Vec::new(),
            });
        }
        let mut reader =
            ReaderSession::open(source.clone(), viewport(800, 600), ReaderStyle::default())
                .unwrap();
        assert_eq!(reader.current_reading_unit_sections(), 0..3);
        assert_eq!(reader.current_reading_unit_content().unwrap().len(), 3);
        let pages = reader.current_reading_unit_pages().unwrap();
        let last = pages.last().unwrap().position;
        assert_eq!(last.section_index, 2);
        drop(pages);
        reader.set_visible_position(last).unwrap();
        assert_eq!(reader.current_reading_unit_sections(), 0..3);
        assert_eq!(reader.reading_unit_location().index, 0);
        reader
            .go_to_adjacent_reading_unit(PageDirection::Next)
            .unwrap();
        assert_eq!(reader.current_position().section_index, 3);
        assert_eq!(reader.current_reading_unit_sections(), 3..4);
        reader
            .go_to_adjacent_reading_unit(PageDirection::Previous)
            .unwrap();
        assert_eq!(reader.current_position().section_index, 0);
        assert_eq!(reader.current_reading_unit_content().unwrap().len(), 3);
        assert_eq!(source.parse_count(4), 0);
    }

    #[test]
    fn active_toc_follows_the_nearest_preceding_segment_page() {
        let items = vec![
            TocViewItem {
                id: "previous".into(),
                label: "Previous".into(),
                target: Some(PublicationUrl::parse("section-0.xhtml#previous").unwrap()),
                depth: 0,
                ancestors: Vec::new(),
                has_children: false,
            },
            TocViewItem {
                id: "chapter".into(),
                label: "Chapter".into(),
                target: Some(PublicationUrl::parse("section-1.xhtml#chapter").unwrap()),
                depth: 0,
                ancestors: Vec::new(),
                has_children: true,
            },
            TocViewItem {
                id: "subsection".into(),
                label: "Subsection".into(),
                target: Some(PublicationUrl::parse("section-1.xhtml#subsection").unwrap()),
                depth: 1,
                ancestors: vec!["chapter".into()],
                has_children: false,
            },
            TocViewItem {
                id: "future".into(),
                label: "Future".into(),
                target: Some(PublicationUrl::parse("section-2.xhtml#future").unwrap()),
                depth: 0,
                ancestors: Vec::new(),
                has_children: false,
            },
        ];
        let position = |section_index, segment_index, page_index| ReaderPosition {
            section_index,
            segment_index,
            page_index,
        };
        let resolve = |target: &PublicationUrl| match (target.path(), target.fragment()) {
            ("section-0.xhtml", _) => Some(position(0, 0, 4)),
            ("section-1.xhtml", Some("chapter")) => Some(position(1, 1, 2)),
            ("section-1.xhtml", Some("subsection")) => Some(position(1, 2, 0)),
            ("section-2.xhtml", _) => Some(position(2, 0, 0)),
            _ => None,
        };

        assert_eq!(
            active_toc_item_for_location(&items, &[1, 2], &[0], 1, 0, 1, resolve)
                .unwrap()
                .id,
            "previous"
        );
        assert_eq!(
            active_toc_item_for_location(&items, &[1, 2], &[0], 1, 1, 2, resolve)
                .unwrap()
                .id,
            "chapter"
        );
        assert_eq!(
            active_toc_item_for_location(&items, &[1, 2], &[0], 1, 2, 0, resolve)
                .unwrap()
                .id,
            "subsection"
        );
    }

    #[test]
    fn previous_section_entries_never_outrank_the_current_section() {
        let items = vec![
            TocViewItem {
                id: "previous".into(),
                label: "Previous".into(),
                target: Some(PublicationUrl::parse("section-0.xhtml#late").unwrap()),
                depth: 0,
                ancestors: Vec::new(),
                has_children: false,
            },
            TocViewItem {
                id: "chapter".into(),
                label: "Chapter".into(),
                target: Some(PublicationUrl::parse("section-1.xhtml#chapter").unwrap()),
                depth: 0,
                ancestors: Vec::new(),
                has_children: false,
            },
            TocViewItem {
                id: "subsection".into(),
                label: "Subsection".into(),
                target: Some(PublicationUrl::parse("section-1.xhtml#subsection").unwrap()),
                depth: 1,
                ancestors: vec!["chapter".into()],
                has_children: false,
            },
        ];
        let position = |section_index, segment_index, page_index| ReaderPosition {
            section_index,
            segment_index,
            page_index,
        };
        // The previous section's last entry sits deep inside a long chapter,
        // while the current section starts on its first page.
        let resolve = |target: &PublicationUrl| match (target.path(), target.fragment()) {
            ("section-0.xhtml", _) => Some(position(0, 8, 9)),
            ("section-1.xhtml", Some("chapter")) => Some(position(1, 0, 0)),
            ("section-1.xhtml", Some("subsection")) => Some(position(1, 3, 0)),
            _ => None,
        };

        assert_eq!(
            active_toc_item_for_location(&items, &[1, 2], &[0], 1, 0, 0, resolve)
                .unwrap()
                .id,
            "chapter"
        );
        assert_eq!(
            active_toc_item_for_location(&items, &[1, 2], &[0], 1, 2, 0, resolve)
                .unwrap()
                .id,
            "chapter"
        );
        assert_eq!(
            active_toc_item_for_location(&items, &[1, 2], &[0], 1, 3, 0, resolve)
                .unwrap()
                .id,
            "subsection"
        );
    }

    #[test]
    fn large_toc_snapshot_resolves_only_neighboring_sections() {
        let item_count = 2_034;
        let items = (0..item_count)
            .map(|index| TocViewItem {
                id: index.to_string(),
                label: format!("Chapter {index}"),
                target: Some(PublicationUrl::parse(&format!("section-{index}.xhtml")).unwrap()),
                depth: 0,
                ancestors: Vec::new(),
                has_children: false,
            })
            .collect::<Vec<_>>();
        let section_indices = items
            .iter()
            .enumerate()
            .map(|(index, item)| (item.target.as_ref().unwrap().path().to_owned(), index))
            .collect::<HashMap<_, _>>();
        let index = TocIndex::new(&items, &section_indices, item_count);
        let current_section = 1_500;
        let preceding_section = index.preceding_section_by_section[current_section].unwrap();
        let resolve_count = AtomicUsize::new(0);

        let active = active_toc_item_for_location(
            &items,
            &index.items_by_section[current_section],
            &index.items_by_section[preceding_section],
            current_section,
            0,
            0,
            |target| {
                resolve_count.fetch_add(1, Ordering::Relaxed);
                let section_index = section_indices.get(target.path()).copied()?;
                Some(ReaderPosition {
                    section_index,
                    segment_index: 0,
                    page_index: 0,
                })
            },
        )
        .unwrap();

        assert_eq!(active.id, current_section.to_string());
        assert_eq!(resolve_count.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn mobile_cache_limits_survive_refresh_and_preserve_current_page() {
        let source = CountingSource::new(&["reader cache ".repeat(600)]);
        let mut reader = ReaderSession::open(source, viewport(360, 640), ReaderStyle::default()).unwrap();
        reader.turn_page(PageDirection::Next).unwrap();
        let locator = reader.current_locator();
        reader.set_cache_policy(ReaderCachePolicy { layout_bytes: 1, raster_bytes: 1, prefetch_distance: 0 });
        assert_eq!(reader.cache_policy.layout_bytes, 1024 * 1024);
        assert!(!reader.current_visible_text_fragments().unwrap().is_empty());
        let refreshed = reader.prepare_refresh_request(None).prepare().unwrap();
        assert_eq!(refreshed.cache_policy.prefetch_distance, 0);
        assert_eq!(refreshed.cache_policy.raster_bytes, 1024 * 1024);
        assert_eq!(refreshed.current_locator().source, locator.source);
    }

    #[test]
    fn snapshot_owns_active_toc_state_and_progression() {
        let mut source = CountingSource::new(&["正文".repeat(600)]);
        Arc::get_mut(&mut source).unwrap().book.table_of_contents = vec![TocEntry {
            label: "Chapter".into(),
            href: Some(PublicationUrl::parse("section-0.xhtml").unwrap()),
            children: vec![TocEntry {
                label: "Child".into(),
                href: Some(PublicationUrl::parse("section-0.xhtml").unwrap()),
                children: Vec::new(),
            }],
        }];
        let reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();

        let snapshot = reader.snapshot();
        assert_eq!(snapshot.active_toc_id.as_deref(), Some("0/0"));
        assert_eq!(snapshot.active_toc_path, ["0"]);
        assert!(snapshot.total_progression > 0.0);
        assert!(snapshot.total_progression <= 1.0);
    }

    #[test]
    fn stale_prefetch_result_cannot_clear_current_generation_request() {
        let source = CountingSource::new(&["第一章".into(), "第二章".into()]);
        let mut reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();
        let stale_generation = reader.prefetch_worker.generation();
        let current_generation = reader.prefetch_worker.invalidate();
        let segment = SegmentKey {
            section_index: 1,
            segment_index: 0,
        };
        let current_key = PrefetchKey {
            generation: current_generation,
            segment,
        };
        reader.prefetch_inflight.insert(current_key);
        let section = Arc::clone(reader.current_section_data());

        reader.install_prefetch(PrefetchResult {
            key: segment,
            generation: stale_generation,
            segment: Ok(Arc::new(CachedSegment {
                layout: Arc::new(SegmentLayout {
                    section,
                    pages: Vec::new(),
                    anchor_pages: HashMap::new(),
                    visible_pages: 1,
                    continuation_offset_x: 0.0,
                }),
                continuous_unit: None,
            })),
        });

        assert!(reader.prefetch_inflight.contains(&current_key));
    }

    #[test]
    fn byte_pressure_evicts_old_segments_and_keeps_pinned_pages() {
        let source = CountingSource::new(&["one".into(), "two".into(), "three".into()]);
        let mut reader =
            ReaderSession::open(source, viewport(600, 400), ReaderStyle::default()).unwrap();
        let current = reader.current_key();
        let pinned_page = Arc::clone(&reader.cache[&current].pages[0]);
        let expensive = Arc::new(PreparedSection {
            estimated_bytes: LAYOUT_CACHE_BUDGET + 1,
            fragments: Vec::new(),
            segments: Vec::new(),
            anchor_segments: HashMap::new(),
            reading_units: Vec::new(),
            source_fragments: HashMap::new(),
            source_order: HashMap::new(),
            toc_targets: HashMap::new(),
        });
        let old = SegmentKey {
            section_index: 1,
            segment_index: 0,
        };
        let newest = SegmentKey {
            section_index: 2,
            segment_index: 0,
        };
        for key in [old, newest] {
            reader.cache.insert(
                key,
                Arc::new(CachedSegment {
                    layout: Arc::new(SegmentLayout {
                        section: Arc::clone(&expensive),
                        pages: Vec::new(),
                        anchor_pages: HashMap::new(),
                        visible_pages: 1,
                        continuation_offset_x: 0.0,
                    }),
                    continuous_unit: None,
                }),
            );
            reader.touch(key);
        }
        reader.evict();
        assert!(!reader.cache.contains_key(&old));
        assert!(reader.cache.contains_key(&current));
        assert!(reader.cache.contains_key(&newest));
        assert!(Arc::ptr_eq(&pinned_page, &reader.cache[&current].pages[0]));
        // Pinned overage is reported and speculative work stops; it must not
        // cause an endless eviction loop or block direct navigation.
        reader.prefetch_adjacent().unwrap();
        assert!(reader.prefetch_inflight.is_empty());
    }

    #[test]
    fn dropping_reader_eventually_releases_worker_source() {
        let source = CountingSource::new(&["正文".into()]);
        let weak = Arc::downgrade(&source);
        let reader =
            ReaderSession::open(source.clone(), viewport(600, 400), ReaderStyle::default())
                .unwrap();
        drop(source);

        assert!(weak.upgrade().is_some());
        drop(reader);
        let deadline = Instant::now() + Duration::from_secs(5);
        while weak.upgrade().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn dropping_prefetch_worker_does_not_wait_for_an_active_parse() {
        struct Blocked {
            inner: Arc<CountingSource>,
            started: Sender<()>,
            release: Mutex<Receiver<()>>,
        }
        impl BookSource for Blocked {
            fn book(&self) -> &Book {
                self.inner.book()
            }
            fn parse_section(&self, index: usize) -> Result<Section, PublicationError> {
                self.started.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
                self.inner.parse_section(index)
            }
            fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
                self.inner.resource(href)
            }
        }
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let source: Arc<dyn BookSource> = Arc::new(Blocked {
            inner: CountingSource::new(&["Text".into()]),
            started: started_tx,
            release: Mutex::new(release_rx),
        });
        let worker = PrefetchWorker::spawn(
            source.clone(),
            Arc::new(SectionRepository::new(source)),
            Arc::default(),
            LayoutEngine::new().raster_cache_generation(),
            false,
        )
        .unwrap();
        worker
            .send(PrefetchRequest {
                page_text_start: None,
                key: SegmentKey {
                    section_index: 0,
                    segment_index: 0,
                },
                viewport: viewport(600, 400),
                style: ReaderStyle::default(),
                generation: 0,
            })
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let (done_tx, done_rx) = mpsc::channel();
        let dropping = thread::spawn(move || {
            drop(worker);
            done_tx.send(()).unwrap();
        });
        let released = done_rx.recv_timeout(Duration::from_secs(1));
        release_tx.send(()).unwrap();
        dropping.join().unwrap();
        assert!(
            released.is_ok(),
            "dropping the worker must not join an unfinished parser"
        );
    }
}
