//! One local background OCR job at a time. Pending jobs carry IDs, not images.
use super::{App, Notch, View, Work, post, read_shot};
use crate::{ocr, search, store};
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, atomic::{AtomicU64, Ordering::Relaxed}};
use windows::Win32::Foundation::RECT;

#[derive(Default)]
pub(super) struct ShelfOcr {
    pending: VecDeque<Job>,
    active: Option<i64>,
    generation: Arc<AtomicU64>,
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
    pub(super) fn ocr_epoch(&self) -> Option<u64> {
        self.store.search_enabled.then(|| self.shelf_ocr.generation.load(Relaxed))
    }

    pub(super) fn queue_ocr(&mut self, id: i64, named: bool, index_generation: Option<u64>) {
        let index_generation = index_generation.filter(|&epoch| Some(epoch) == self.ocr_epoch());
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
        self.shelf_ocr.generation.fetch_add(1, Relaxed);
        self.shelf_ocr.pending.retain(|job| !job.backfill && job.named);
        self.shelf_ocr.batch = None;
        self.shelf_ocr.status = if on { "New screenshots are searchable" } else { "Index cleared" };
        self.kick_ocr();
        true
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
            let Some(path) = self.store.get(id).map(|i| i.path.clone()) else {
                if backfill && let Some(b) = &mut self.shelf_ocr.batch {
                    b.pending -= 1;
                }
                continue;
            };
            if !(index || named) {
                continue;
            }
            let main = self.main.0 as isize;
            let epoch = self.shelf_ocr.generation.clone();
            let generation = epoch.load(Relaxed);
            self.shelf_ocr.active = Some(id);
            self.jobs += 1;
            std::thread::spawn(move || {
                let mut title = None;
                let body = (|| {
                    let f = read_shot(&path).ok_or(ocr::ScanError::Failed)?;
                    let name_from_top = || {
                        let top = f.crop(RECT { left: 0, top: 0, right: f.w.min(4000), bottom: f.h.min(1600) });
                        ocr::words(&top).ok().and_then(|w| store::title(&w))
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
                            // Keep the familiar filename policy; index uses the entire shot.
                            let head = words.chunk_by(|a, b| a.line == b.line)
                                .filter(|line| line.iter().all(|w| w.r[0] + w.r[2] <= 4000.0
                                    && w.r[1] + w.r[3] <= 1600.0))
                                .flatten().cloned().collect::<Vec<_>>();
                            title = store::title(&head);
                        }
                        Ok(Some(crate::search::sanitize(&words)))
                    } else {
                        title = name_from_top();
                        Ok(None)
                    }
                })();
                post(main, Work::Indexed(Finished { id, generation, title, body, backfill }));
            });
            return;
        }
    }

    pub(super) fn finish_ocr(&mut self, n: &mut Notch, result: Finished) {
        let Finished { id, generation, title, body, backfill } = result;
        self.shelf_ocr.active = None;
        self.jobs -= 1;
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
