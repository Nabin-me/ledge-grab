//! One local background OCR job at a time. Pending jobs carry IDs, not images.
use super::{App, Notch, View, Work, post, read_shot};
use crate::{ocr, redaction_presets::Presets, search, store};
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, atomic::{AtomicU64, Ordering::Relaxed}};
use windows::Win32::Foundation::RECT;

#[derive(Default)]
pub(super) struct ShelfOcr {
    pending: VecDeque<Job>,
    active: Option<i64>,
    generation: Arc<AtomicU64>,
    index_toggle_epoch: u64,
    batch: Option<OcrBatch>,
    status: &'static str,
}

struct Job {
    id: i64,
    named: bool,
    backfill: bool,
    index_generation: Option<u64>,
}

pub(super) struct Finished {
    id: i64,
    generation: u64,
    backfill: bool,
    named: bool,
    capture_epoch: Option<u64>,
    presets: Arc<Presets>,
    title: Option<String>,
    body: Result<Option<search::SanitizedText>, ocr::ScanError>,
}

#[derive(Default)]
struct OcrBatch {
    pending: usize,
    indexed: usize,
    blank: usize,
    unavailable: usize,
    failed: usize,
}

impl App {
    fn ocr_epoch(&self) -> Option<u64> {
        self.store.search_enabled.then(|| self.shelf_ocr.generation.load(Relaxed))
    }

    // A PNG save queued before a policy reload should index under the new rules.
    // An off/on switch during that save, however, still cancels its index write.
    pub(super) fn ocr_capture_epoch(&self) -> Option<u64> {
        self.store.search_enabled.then_some(self.shelf_ocr.index_toggle_epoch)
    }

    pub(super) fn queue_ocr(&mut self, id: i64, named: bool, capture_epoch: Option<u64>) {
        let index_generation = if capture_epoch == self.ocr_capture_epoch() && capture_epoch.is_some() {
            self.ocr_epoch()
        } else {
            None
        };
        if index_generation.is_some() || named {
            self.shelf_ocr.pending.push_front(Job { id, named, backfill: false, index_generation });
            self.kick_ocr();
        }
    }

    pub fn configure_ocr_index(&mut self, on: bool) -> bool {
        if self.store.configure_search(on).is_err() {
            self.shelf_ocr.status = "Could not update the search index";
            return false;
        }
        self.shelf_ocr.index_toggle_epoch = self.shelf_ocr.index_toggle_epoch.wrapping_add(1);
        self.shelf_ocr.generation.fetch_add(1, Relaxed);
        self.shelf_ocr.pending.retain(|job| !job.backfill && job.named);
        self.shelf_ocr.batch = None;
        self.shelf_ocr.status = if on { "New screenshots are searchable" } else { "Index cleared" };
        self.kick_ocr();
        true
    }

    #[cold]
    #[inline(never)]
    pub fn reload_ocr_rules(&mut self) {
        match self.store.reload_ocr_policy() {
            Ok(true) => {
                self.shelf_ocr.generation.fetch_add(1, Relaxed);
                let generation = self.ocr_epoch();
                self.shelf_ocr.pending.retain_mut(|job| {
                    // Only revisit recent captures already queued, not backfill.
                    if job.backfill {
                        return false;
                    }
                    if job.index_generation.is_some() {
                        job.index_generation = generation;
                    }
                    job.named || job.index_generation.is_some()
                });
                self.shelf_ocr.batch = None;
                self.shelf_ocr.status = "Rules applied · index reset";
                self.kick_ocr();
            }
            Ok(false) => {
                if !self.ocr_backfilling() && self.shelf_ocr.batch.is_none() {
                    self.shelf_ocr.status = "Rules unchanged";
                }
            }
            Err(()) => {}
        }
    }

    pub fn start_ocr_backfill(&mut self) {
        if !self.store.search_enabled || self.ocr_backfilling() {
            return;
        }
        let Ok(existing) = self.store.unindexed_shots() else {
            self.shelf_ocr.batch = None;
            self.shelf_ocr.status = "Could not read the search index";
            return;
        };
        let index_generation = self.ocr_epoch();
        let pending = self.shelf_ocr.pending.iter().map(|job| job.id)
            .chain(self.shelf_ocr.active).collect::<HashSet<_>>();
        self.shelf_ocr.pending.extend(existing.into_iter().filter(|id| !pending.contains(id))
            .map(|id| Job { id, named: false, backfill: true, index_generation }));
        self.shelf_ocr.batch = Some(OcrBatch {
            pending: self.shelf_ocr.pending.iter().filter(|job| job.backfill).count(),
            ..Default::default()
        });
        self.kick_ocr();
    }

    pub fn ocr_backfilling(&self) -> bool {
        self.shelf_ocr.batch.as_ref().is_some_and(|b| b.pending > 0)
    }

    pub fn ocr_status(&self) -> String {
        if let Some(b) = &self.shelf_ocr.batch {
            if b.pending > 0 {
                return format!("{} left to scan", b.pending);
            }
            if b.unavailable > 0 || b.failed > 0 {
                return format!("{} unavailable · {} failed", b.unavailable, b.failed);
            }
            return format!("{} indexed · {} no text", b.indexed, b.blank);
        }
        self.shelf_ocr.status.into()
    }

    fn kick_ocr(&mut self) {
        if self.shelf_ocr.active.is_some() || self.quitting {
            return;
        }
        while let Some(Job { id, named, backfill, index_generation }) = self.shelf_ocr.pending.pop_front() {
            let index = index_generation.is_some() && index_generation == self.ocr_epoch();
            let Some((path, presets)) = self.store.get(id).zip(self.store.presets.as_ref())
                .map(|(i, p)| (i.path.clone(), p.clone())) else {
                if backfill && let Some(b) = &mut self.shelf_ocr.batch {
                    b.pending -= 1;
                }
                continue;
            };
            if !(index || named) {
                continue;
            }
            let main = self.main.0 as isize;
            let capture_epoch = if index { self.ocr_capture_epoch() } else { None };
            let epoch = self.shelf_ocr.generation.clone();
            let generation = epoch.load(Relaxed);
            self.shelf_ocr.active = Some(id);
            self.jobs += 1;
            std::thread::spawn(move || {
                let mut title = None;
                let body = (|| {
                    let f = read_shot(&path).ok_or(ocr::ScanError::Failed)?;
                    let name_from_top = || {
                        // Include a little context below the naming region so a
                        // split label/value at the boundary is classified together.
                        let top = f.crop(RECT { left: 0, top: 0, right: f.w.min(4000), bottom: f.h.min(1760) });
                        let words = ocr::words(&top).ok()?;
                        store::title_with_presets(&words, &presets, Some((4000.0, 1600.0)))
                    };
                    if index {
                        let words = match ocr::full_words(&f, || epoch.load(Relaxed) != generation) {
                            Ok(words) => words,
                            Err(ocr::ScanError::Cancelled) => {
                                // A Settings change cancels indexing, not the existing
                                // filename OCR done for newly saved captures.
                                if named {
                                    title = name_from_top();
                                }
                                return Err(ocr::ScanError::Cancelled);
                            }
                            Err(err) => return Err(err),
                        };
                        if named {
                            title = store::title_with_presets(&words, &presets, Some((4000.0, 1600.0)));
                        }
                        Ok(Some(search::sanitize_with_presets(&words, &presets)))
                    } else {
                        title = name_from_top();
                        Ok(None)
                    }
                })();
                post(main, Work::Indexed(Finished { id, generation, backfill, named, capture_epoch, presets, title, body }));
            });
            return;
        }
    }

    pub(super) fn finish_ocr(&mut self, n: &mut Notch, result: Finished) {
        let Finished { id, generation, backfill, named, capture_epoch, presets, title, body } = result;
        self.shelf_ocr.active = None;
        self.jobs -= 1;
        // A toggle alone may keep a filename. A changed policy must discard
        // even the old title, which could contain a newly protected term.
        if self.store.presets.as_ref().is_none_or(|p| !Arc::ptr_eq(p, &presets)) {
            if !backfill && self.store.get(id).is_some() {
                self.queue_ocr(id, named, capture_epoch);
            }
            self.kick_ocr();
            if n.view == View::Settings { n.repaint(); }
            return;
        }
        if let Some(t) = title.filter(|_| !n.modal) {
            self.name(id, &t);
        }
        if generation == self.shelf_ocr.generation.load(Relaxed) {
            match body {
                Ok(Some(body)) if self.store.search_enabled => {
                    let blank = body.is_empty();
                    let stored = self.store.save_search_text(id, &body);
                    self.shelf_ocr.status = match stored {
                        Ok(true) if blank => "No searchable text",
                        Ok(true) => "New screenshots are searchable",
                        Ok(false) => "Capture is no longer on the shelf",
                        Err(_) => "Could not save the OCR index",
                    };
                    if let Some(b) = self.shelf_ocr.batch.as_mut().filter(|_| backfill) {
                        match stored {
                            Ok(true) if blank => b.blank += 1,
                            Ok(true) => b.indexed += 1,
                            Ok(false) => {}
                            Err(_) => b.failed += 1,
                        }
                    }
                    if matches!(stored, Ok(true)) {
                        n.refresh_search(self);
                    }
                }
                Err(ocr::ScanError::Unavailable) => {
                    self.shelf_ocr.status = "Windows OCR unavailable";
                    if let Some(b) = self.shelf_ocr.batch.as_mut().filter(|_| backfill) {
                        b.unavailable += 1;
                    }
                }
                Err(ocr::ScanError::Failed) => {
                    self.shelf_ocr.status = "OCR scan failed";
                    if let Some(b) = self.shelf_ocr.batch.as_mut().filter(|_| backfill) {
                        b.failed += 1;
                    }
                }
                _ => {}
            }
            if let Some(b) = self.shelf_ocr.batch.as_mut().filter(|_| backfill) {
                b.pending -= 1;
            }
        }
        self.kick_ocr();
        if n.view == View::Settings {
            n.repaint();
        }
    }
}
