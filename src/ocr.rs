//! Offline text recognition: Windows' own engine; none yet on Linux.
use crate::frame::Frame;

#[derive(Clone, Debug)]
pub struct Word {
    pub text: String,
    /// x, y, w, h in frame pixels.
    pub r: [f32; 4],
    pub line: usize,
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanError {
    /// The recognizer or a matching installed OCR language is unavailable.
    Unavailable,
    /// An operation failed; an empty successful result is not this state.
    Failed,
    Cancelled,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug)]
struct Span {
    start: i32,
    end: i32,
    own_start: i32,
    own_end: i32,
}

#[cfg(any(windows, test))]
fn tile_axis(length: i32, limit: i32) -> Option<Vec<Span>> {
    if length <= 0 || limit <= 0 {
        return None;
    }
    if length <= limit {
        return Some(vec![Span { start: 0, end: length, own_start: 0, own_end: length }]);
    }
    // Overlap gives each tile some context at its ownership boundary without
    // resampling small glyphs.
    let overlap = (limit / 4).min(160);
    if overlap < 8 {
        return None;
    }
    let step = limit - overlap;
    let moves = (length - limit - 1) / step + 1;
    if moves >= 128 {
        return None;
    }
    Some((0..=moves).map(|i| {
        let start = i * step;
        let end = start.saturating_add(limit).min(length);
        Span {
            start,
            end,
            own_start: if i == 0 { 0 } else { start + overlap / 2 },
            own_end: if i == moves { length } else { end - (overlap - overlap / 2) },
        }
    }).collect())
}

#[cfg(any(windows, test))]
fn own_word(word: &mut Word, x: Span, y: Span) -> bool {
    for (axis, span) in [(0, x), (1, y)] {
        let (p, size) = (word.r[axis], word.r[axis + 2]);
        let centre = p + size / 2.0 + span.start as f32;
        if !p.is_finite() || !size.is_finite() || size <= 0.0
            || centre < span.own_start as f32 || centre >= span.own_end as f32
        {
            return false;
        }
        // Avoid clipped fragments at internal tile edges, especially in text
        // that a later pass checks for sensitive values.
        if (span.own_start > span.start && p < 2.0)
            || (span.own_end < span.end && p + size > (span.end - span.start - 2) as f32)
        {
            return false;
        }
        word.r[axis] += span.start as f32;
    }
    true
}

#[cfg(any(windows, test))]
fn regroup_tiles(mut words: Vec<Word>) -> Vec<Word> {
    fn middle(word: &Word) -> f32 { word.r[1] + word.r[3] / 2.0 }
    words.sort_by(|a, b| middle(a).total_cmp(&middle(b)).then(a.r[0].total_cmp(&b.r[0])));
    // Tile-local line numbers all restart at zero. Rebuild geometric rows so
    // a phrase spanning horizontal tiles is still on one OCR line.
    let mut lines: Vec<Vec<Word>> = Vec::new();
    for word in words {
        if let Some(line) = lines.last_mut().filter(|row| {
            (middle(&row[0]) - middle(&word)).abs() <= 0.45 * row[0].r[3].min(word.r[3])
        }) {
            line.push(word);
        } else {
            lines.push(vec![word]);
        }
    }
    let mut out: Vec<Word> = Vec::new();
    for (n, mut line) in lines.into_iter().enumerate() {
        line.sort_by(|a, b| a.r[0].total_cmp(&b.r[0]));
        for mut word in line {
            word.line = n;
            // OCR can jitter duplicate centres to different sides of a seam.
            if out.last().is_some_and(|last| {
                last.line == n && last.text == word.text
                    && last.r[0] + last.r[2] - word.r[0] > 0.65 * last.r[2].min(word.r[2])
            }) {
                continue;
            }
            out.push(word);
        }
    }
    out
}

/// Blocking; run on a worker. The caller can cancel between native OCR calls.
/// A successful empty vector means the frame was scanned and contained no text.
#[cfg(windows)]
pub fn full_words(f: &Frame, mut cancelled: impl FnMut() -> bool) -> Result<Vec<Word>, ScanError> {
    scan(f, &mut cancelled)
}

/// WinRT activation factories are cached for the whole process by windows-rs.
/// A worker can release its own apartment, but must not tear down the shared MTA.
#[cfg(windows)]
fn keep_process_mta_alive() -> Result<(), ScanError> {
    use std::sync::OnceLock;
    use windows::Win32::System::Com::CoIncrementMTAUsage;
    static PROCESS_MTA: OnceLock<Result<(), ScanError>> = OnceLock::new();

    *PROCESS_MTA.get_or_init(|| {
        // The cookie is only for decrementing usage; it has no Drop. Keep
        // this single reference until process exit, as long as cached WinRT
        // factories may exist. Don't acquire one per shot or per worker.
        unsafe { CoIncrementMTAUsage() }.map(|_cookie| ()).map_err(|_| ScanError::Failed)
    })
}

#[cfg(windows)]
fn scan(f: &Frame, cancelled: &mut dyn FnMut() -> bool) -> Result<Vec<Word>, ScanError> {
    use crate::geom::RECT;
    use windows::Media::Ocr::OcrEngine;
    use windows::Win32::Foundation::{E_NOTIMPL, E_POINTER, REGDB_E_CLASSNOTREG};
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::core::Error;

    if cancelled() {
        return Err(ScanError::Cancelled);
    }
    if f.w <= 0 || f.h <= 0
        || (f.w as usize).checked_mul(f.h as usize).and_then(|n| n.checked_mul(4)) != Some(f.px.len())
    {
        return Err(ScanError::Failed);
    }
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|_| ScanError::Failed)?;
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { RoUninitialize() }
        }
    }
    let _apartment = Apartment;
    keep_process_mta_alive()?;
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|err| {
        if [Error::empty().code(), E_POINTER, E_NOTIMPL, REGDB_E_CLASSNOTREG].contains(&err.code()) {
            // A null WinRT object (e.g. no matching language pack) becomes
            // Error::empty() in the windows crate's Type::from_abi.
            ScanError::Unavailable
        } else {
            ScanError::Failed
        }
    })?;
    let limit = OcrEngine::MaxImageDimension().ok().and_then(|n| i32::try_from(n).ok())
        .filter(|&n| n > 0).ok_or(ScanError::Failed)?;
    if f.w <= limit && f.h <= limit {
        let words = read_pixels(&engine, f).map_err(|_| ScanError::Failed)?;
        return if cancelled() { Err(ScanError::Cancelled) } else { Ok(words) };
    }
    let xs = tile_axis(f.w, limit).ok_or(ScanError::Failed)?;
    let ys = tile_axis(f.h, limit).ok_or(ScanError::Failed)?;
    if xs.len() * ys.len() > 128 {
        return Err(ScanError::Failed);
    }
    let mut out = Vec::new();
    for y in ys {
        for &x in &xs {
            if cancelled() {
                return Err(ScanError::Cancelled);
            }
            let tile = f.crop(RECT { left: x.start, top: y.start, right: x.end, bottom: y.end });
            let mut words = read_pixels(&engine, &tile).map_err(|_| ScanError::Failed)?;
            words.retain_mut(|word| own_word(word, x, y));
            out.append(&mut words);
        }
    }
    if cancelled() { Err(ScanError::Cancelled) } else { Ok(regroup_tiles(out)) }
}

#[cfg(windows)]
fn read_pixels(engine: &windows::Media::Ocr::OcrEngine, f: &Frame) -> windows::core::Result<Vec<Word>> {
    use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
    use windows::Storage::Streams::DataWriter;

    let w = DataWriter::new()?;
    w.WriteBytes(&f.px)?;
    let bmp = SoftwareBitmap::CreateCopyFromBuffer(&w.DetachBuffer()?, BitmapPixelFormat::Bgra8, f.w, f.h)?;
    let res = engine.RecognizeAsync(&bmp)?.join()?;
    let mut out = Vec::new();
    for (n, l) in res.Lines()?.into_iter().enumerate() {
        for word in l.Words()? {
            let r = word.BoundingRect()?;
            out.push(Word { text: word.Text()?.to_string(), r: [r.X, r.Y, r.Width, r.Height], line: n });
        }
    }
    Ok(out)
}

/// Existing callers can keep treating any failure as no result.
#[cfg(windows)]
pub fn words(f: &Frame) -> windows::core::Result<Vec<Word>> {
    full_words(f, || false).map_err(|_| windows::core::Error::empty())
}

/// No recognizer on Linux yet: shots are named after their app.
#[cfg(not(windows))]
pub fn words(_f: &Frame) -> Result<Vec<Word>, ()> {
    Err(())
}

pub fn text(words: &[Word]) -> String {
    let mut s = String::new();
    let mut line = 0;
    for w in words {
        if !s.is_empty() {
            s.push(if w.line == line { ' ' } else { '\n' });
        }
        line = w.line;
        s.push_str(&w.text);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_owners_cover_entire_axis_once_at_reported_limit() {
        for (size, limit) in [(1, 4096), (1920, 4096), (4095, 4096), (4096, 4096),
            (4097, 4096), (8540, 4096), (30_000, 4096), (1300, 405)] {
            let spans = tile_axis(size, limit).unwrap();
            assert_eq!(spans.first().unwrap().own_start, 0);
            assert_eq!(spans.last().unwrap().own_end, size);
            assert!(spans.iter().all(|s| {
                s.end - s.start <= limit && s.start <= s.own_start && s.own_end <= s.end
            }));
            assert!(spans.windows(2).all(|s| s[0].own_end == s[1].own_start));
        }
        assert!(tile_axis(i32::MAX, 4096).is_none());
        assert!(tile_axis(100, 0).is_none());
    }

    #[test]
    fn tile_ownership_and_regrouping_preserve_one_phrase_below_1600() {
        let columns = tile_axis(530, 400).unwrap();
        let rows = tile_axis(2000, 400).unwrap();
        let (x, x2, y) = (columns[0], columns[1], *rows.last().unwrap());
        let on = |name: &str, absolute: f32, span: Span| Word {
            text: name.into(),
            r: [absolute - span.start as f32, 60.0, 21.0, 12.0],
            line: 0,
        };
        let mut one = on("one", 329.0, x);
        let mut two = on("two", 354.0, x2);
        let mut non_owner = on("two", 354.0, x);
        assert!(own_word(&mut one, x, y));
        assert!(own_word(&mut two, x2, y));
        assert!(!own_word(&mut non_owner, x, y));
        assert!(two.r[1] > 1600.0);
        assert_eq!(text(&regroup_tiles(vec![two.clone(), one, two])), "one two");
    }

    #[test]
    fn clipped_internal_edge_fragment_is_not_emitted() {
        let columns = tile_axis(530, 400).unwrap();
        let y = tile_axis(150, 400).unwrap()[0];
        let mut clipped = Word { text: "fragment".into(), r: [280.0, 25.0, 120.0, 16.0], line: 0 };
        assert!(!own_word(&mut clipped, columns[0], y));
    }
}
