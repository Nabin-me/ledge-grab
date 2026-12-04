//! Export-only review state. No shelf writes, OCR, PDF encoding, or window probing.
//! The encoder sees the selected pages in order and only the opted-in metadata.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Redaction {
    /// The exact export pixels were scanned. This is not a safety guarantee.
    Scanned,
    /// Masks or findings need review, or the requested scan couldn't finish.
    NeedsReview,
    /// No scan or redaction was claimed for these export pixels.
    #[default]
    Unredacted,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Coverage {
    #[default]
    Still,
    /// Known interruption, limit, or unusable seam; the saved prefix is partial.
    ScrollPartial,
    /// No more movement was observed, but full coverage was not established.
    ScrollUncertain,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FooterFlags {
    pub capture_time: bool,
    pub app_name: bool,
    /// Separate opt-in: an app name is not permission to include a title.
    pub window_title: bool,
}

#[derive(Default)]
pub struct Metadata {
    /// Epoch milliseconds. Missing capture time must not become export time.
    pub captured_at_ms: Option<i64>,
    pub app_name: Option<String>,
    pub window_title: Option<String>,
}

pub struct Page<S> {
    source: S,
    metadata: Metadata,
    redaction: Redaction,
    coverage: Coverage,
}

impl<S> Page<S> {
    pub fn new(source: S, metadata: Metadata, coverage: Coverage) -> Self {
        Self { source, metadata, redaction: Redaction::Unredacted, coverage }
    }

    /// Supply the exact pixels (or path to those pixels) that the status refers to.
    /// In particular, pass the masked copy, not the shelf original, after masking.
    pub fn set_export_source(&mut self, source: S, status: Redaction) {
        self.source = source;
        self.redaction = status;
    }

    /// An explicit override, not a guess from the filename or app name.
    pub fn set_window_title(&mut self, title: Option<String>) {
        self.metadata.window_title = title;
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Footer<'a> {
    pub captured_at_ms: Option<i64>,
    pub app_name: Option<&'a str>,
    pub window_title: Option<&'a str>,
}

pub struct ExportPage<'a, S> {
    pub source: &'a S,
    pub footer: Footer<'a>,
    pub redaction: Redaction,
    pub coverage: Coverage,
}

/// A borrowing pass over a frozen review plan. The sink doesn't receive the
/// unselected pages or the private (non-opted-in) metadata.
pub trait Encoder<S> {
    type Output;
    type Error;
    fn encode<'a>(
        &mut self,
        pages: impl ExactSizeIterator<Item = ExportPage<'a, S>>,
    ) -> Result<Self::Output, Self::Error>
    where
        S: 'a;
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExportError<E> {
    Empty,
    Encoder(E),
}

pub enum Move {
    Up,
    Down,
}

pub struct Plan<S> {
    pages: Vec<Page<S>>,
    pub footers: FooterFlags,
}

impl<S> Plan<S> {
    pub fn new(pages: Vec<Page<S>>) -> Self {
        Self { pages, footers: FooterFlags::default() }
    }

    pub fn page_mut(&mut self, index: usize) -> Option<&mut Page<S>> {
        self.pages.get_mut(index)
    }

    /// No wraparound; boundaries and stale indices are no-ops.
    pub fn move_page(&mut self, index: usize, direction: Move) -> bool {
        let dest = match direction {
            Move::Up => index.checked_sub(1),
            Move::Down => index.checked_add(1),
        };
        let Some(dest) = dest.filter(|j| *j < self.pages.len() && index < self.pages.len())
            else { return false };
        self.pages.swap(index, dest);
        true
    }

    /// Only the plan changes. The original shelf entry/file is never removed.
    pub fn drop_page(&mut self, index: usize) -> bool {
        if index >= self.pages.len() { return false; }
        self.pages.remove(index);
        true
    }

    pub fn pages(&self) -> impl ExactSizeIterator<Item = ExportPage<'_, S>> {
        fn visible(value: &Option<String>, enabled: bool) -> Option<&str> {
            if enabled { value.as_deref().map(str::trim).filter(|s| !s.is_empty()) } else { None }
        }
        self.pages.iter().map(|p| ExportPage {
            source: &p.source,
            footer: Footer {
                captured_at_ms: p.metadata.captured_at_ms.filter(|_| self.footers.capture_time),
                app_name: visible(&p.metadata.app_name, self.footers.app_name),
                window_title: visible(&p.metadata.window_title, self.footers.window_title),
            },
            redaction: p.redaction,
            coverage: p.coverage,
        })
    }

    pub fn encode<E: Encoder<S>>(&self, encoder: &mut E) -> Result<E::Output, ExportError<E::Error>> {
        if self.pages.is_empty() { return Err(ExportError::Empty); }
        encoder.encode(self.pages()).map_err(ExportError::Encoder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(source: i32, coverage: Coverage) -> Page<i32> {
        Page::new(source, Metadata::default(), coverage)
    }

    #[derive(Default)]
    struct Sink {
        seen: Vec<(i32, Redaction, Coverage)>,
    }

    impl Encoder<i32> for Sink {
        type Output = usize;
        type Error = ();
        fn encode<'a>(
            &mut self,
            pages: impl ExactSizeIterator<Item = ExportPage<'a, i32>>,
        ) -> Result<usize, ()> where i32: 'a {
            let count = pages.len();
            self.seen.extend(pages.map(|p| (*p.source, p.redaction, p.coverage)));
            Ok(count)
        }
    }

    #[test]
    fn ordered_export_keeps_status_with_page_and_skips_dropped_sources() {
        let mut plan = Plan::new(vec![page(1, Coverage::Still), page(2, Coverage::ScrollPartial),
            page(3, Coverage::ScrollUncertain), page(4, Coverage::Still)]);
        plan.page_mut(1).unwrap().set_export_source(20, Redaction::NeedsReview);
        plan.page_mut(2).unwrap().set_export_source(30, Redaction::Scanned);
        assert!(plan.move_page(1, Move::Up));
        assert!(plan.move_page(1, Move::Down));
        assert!(plan.drop_page(3));
        assert!(!plan.move_page(0, Move::Up));
        assert!(!plan.move_page(2, Move::Down));
        assert!(!plan.move_page(3, Move::Up));
        assert!(!plan.move_page(usize::MAX, Move::Down));
        assert!(!plan.drop_page(3));
        let mut sink = Sink::default();
        assert_eq!(plan.encode(&mut sink), Ok(3));
        assert_eq!(sink.seen, [(20, Redaction::NeedsReview, Coverage::ScrollPartial),
            (30, Redaction::Scanned, Coverage::ScrollUncertain), (1, Redaction::Unredacted, Coverage::Still)]);
    }

    #[test]
    fn footers_are_opt_in_and_unknown_title_never_falls_back() {
        let mut plan = Plan::new(vec![Page::new(1, Metadata {
            captured_at_ms: Some(1_700_000_000_000),
            app_name: Some("Premiere Pro".into()),
            window_title: Some("  Private sequence  ".into()),
        }, Coverage::Still), page(2, Coverage::Still)]);
        let first = |p: &Plan<i32>| p.pages().next().unwrap().footer == Footer::default();
        assert!(first(&plan));
        plan.footers.capture_time = true;
        plan.footers.app_name = true;
        let f = plan.pages().next().unwrap().footer;
        assert_eq!(f.captured_at_ms, Some(1_700_000_000_000));
        assert_eq!(f.app_name, Some("Premiere Pro"));
        assert_eq!(f.window_title, None);
        plan.footers.window_title = true;
        assert_eq!(plan.pages().next().unwrap().footer.window_title, Some("Private sequence"));
        assert_eq!(plan.pages().nth(1).unwrap().footer, Footer::default());
        plan.page_mut(0).unwrap().set_window_title(Some("   ".into()));
        assert_eq!(plan.pages().next().unwrap().footer.window_title, None);
        plan.page_mut(0).unwrap().set_window_title(Some("Approved title".into()));
        assert_eq!(plan.pages().next().unwrap().footer.window_title, Some("Approved title"));
        plan.page_mut(0).unwrap().set_window_title(None);
        assert_eq!(plan.pages().next().unwrap().footer.window_title, None);
    }

    #[test]
    fn empty_plan_does_not_call_encoder() {
        let mut plan = Plan::new(vec![page(1, Coverage::Still)]);
        assert!(plan.drop_page(0));
        assert_eq!(plan.encode(&mut Sink::default()), Err(ExportError::Empty));
    }
}
