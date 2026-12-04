//! Explicit opt-in smoke test for the installed Windows Media OCR engine.
//! It draws only synthetic text in an offscreen DIB and uses an in-memory DB.

use crate::{frame::Frame, ocr, search};
use rusqlite::Connection;
use std::{sync::Arc, thread};
use windows::Win32::Foundation::COLORREF;
use windows::Win32::Graphics::Gdi::*;
use windows::core::w;

const ADDRESS: &str = "ada@northlight.example";
const MARKER: &str = "CINEMA";

struct Object(HGDIOBJ);
impl Drop for Object {
    fn drop(&mut self) {
        unsafe { let _ = DeleteObject(self.0); }
    }
}
struct MemoryDc(HDC);
impl Drop for MemoryDc {
    fn drop(&mut self) {
        unsafe { let _ = DeleteDC(self.0); }
    }
}

fn fixture() -> Frame {
    // Don't query a WinRT factory here. On the Windows 11 machine that
    // reproduced the crash, the engine limit is 10,000 px, so this also
    // exercises multiple tiles and catches a return to top-only OCR.
    let (width, height) = (1100, 10_256);
    let byte_count = (width * height * 4) as usize;
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down BGRA
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = Object(CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)
            .expect("create offscreen OCR fixture").into());
        assert!(!bits.is_null(), "DIB did not expose pixels");
        std::ptr::write_bytes(bits.cast::<u8>(), 255, byte_count);
        let font = Object(CreateFontW(
            -60, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0,
            DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY, DEFAULT_PITCH.0 as u32, w!("Arial"),
        ).into());
        assert!(!font.0.is_invalid(), "create plain OCR fixture font");
        // Drop the DC before deleting either selected GDI object, even if the test fails.
        let dc = MemoryDc(CreateCompatibleDC(None));
        assert!(!dc.0.is_invalid(), "create offscreen drawing context");
        assert!(!SelectObject(dc.0, bitmap.0).is_invalid(), "select fixture bitmap");
        assert!(!SelectObject(dc.0, font.0).is_invalid(), "select fixture font");
        SetBkMode(dc.0, TRANSPARENT);
        SetTextColor(dc.0, COLORREF(0));
        for (text, y) in [(ADDRESS, 180), (MARKER, height - 182)] {
            let text: Vec<u16> = text.encode_utf16().collect();
            assert!(TextOutW(dc.0, 96, y, &text).as_bool(), "draw OCR fixture text");
        }
        assert!(GdiFlush().as_bool(), "flush synthetic image drawing");
        let mut px = std::slice::from_raw_parts(bits.cast::<u8>(), byte_count).to_vec();
        // The alpha byte on pixels written by GDI is unspecified.
        for p in px.chunks_exact_mut(4) {
            p[3] = 255;
        }
        Frame { w: width, h: height, px }
    }
}

#[test]
#[ignore = "requires Windows Media OCR and an installed English OCR language"]
fn live_media_ocr_indexes_tall_frame_without_dummy_address() {
    let frame = Arc::new(fixture());
    // Deliberately no outer COM initialization. Join worker 1 before even
    // spawning worker 2, so no live thread can mask a torn-down MTA.
    for pass in 1..=2 {
        let frame = Arc::clone(&frame);
        let words = thread::spawn(move || ocr::full_words(&frame, || false))
            .join().expect("native OCR worker panicked")
            .expect("run native Windows OCR (install the English OCR language if unavailable)");
        assert_scan(&words);
        eprintln!("Native OCR worker {pass}: tall marker indexed; dummy email excluded.");
    }
}

fn assert_scan(words: &[ocr::Word]) {
    let recognized = ocr::text(words).to_ascii_lowercase();
    let compact: String = recognized.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        compact.contains(ADDRESS),
        "OCR must recognize the complete dummy address before testing sanitization: {recognized:?}"
    );
    assert!(
        words.iter().any(|w| w.text.eq_ignore_ascii_case(MARKER) && w.r[1] > 10_000.0),
        "OCR did not find the marker in the bottom of the tall fixture: {recognized:?}"
    );

    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE kv(k TEXT PRIMARY KEY, v TEXT NOT NULL);
         CREATE TABLE items(id INTEGER PRIMARY KEY, kind INTEGER, hidden INTEGER, pinned INTEGER, ord REAL);
         INSERT INTO items VALUES(1,0,0,0,0);",
    ).unwrap();
    search::init(&db).unwrap();
    assert!(search::put(&mut db, 1, &search::sanitize(words)).unwrap());
    assert_eq!(search::find(&db, MARKER, false).unwrap(), [1]);
    for term in ["ada", "northlight", "example"] {
        assert!(search::find(&db, term, false).unwrap().is_empty(), "indexed dummy address fragment: {term}");
    }
}
