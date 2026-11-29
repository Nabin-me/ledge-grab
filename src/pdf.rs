//! PNGs to PDF, using original image data where possible.
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref};
use std::path::PathBuf;

struct Png {
    w: u32,
    h: u32,
    data: Vec<u8>,
}

/// Header and raw IDAT stream of one of our own RGB8 PNGs.
fn parse(b: &[u8]) -> Option<Png> {
    let word = |i: usize| Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?));
    if b.get(..8)? != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let (w, h) = (word(16)?, word(20)?);
    // 8-bit RGB, not interlaced
    if b.get(24..26)? != [8, 2] || *b.get(28)? != 0 {
        return None;
    }
    let mut data = Vec::new();
    let mut i = 8;
    while let Some(n) = word(i) {
        let n = n as usize;
        match b.get(i + 4..i + 8)? {
            b"IDAT" => data.extend_from_slice(b.get(i + 8..i + 8 + n)?),
            b"IEND" => break,
            _ => {}
        }
        i += n + 12;
    }
    Some(Png { w, h, data })
}

fn load(bytes: Vec<u8>) -> Option<Png> {
    parse(&bytes).or_else(|| parse(&crate::store::encode_png(&crate::store::decode_png(&bytes)?)))
}

pub fn merge(files: &[PathBuf]) -> Option<Vec<u8>> {
    let pages: Vec<Png> = files.iter().filter_map(|f| load(std::fs::read(f).ok()?)).collect();
    if pages.len() != files.len() || pages.is_empty() {
        return None;
    }
    write_pages(pages, false)
}

/// Split an image-only scroll capture into printable Letter pages.
pub fn scroll_pages(frame: &crate::frame::Frame) -> Option<(Vec<u8>, usize)> {
    let width = usize::try_from(frame.w).ok()?;
    let rows = crate::scroll_pdf_core::page_ranges(&frame.px, width);
    let count = rows.len();
    let pages: Option<Vec<Png>> = rows.into_iter().map(|r| {
        let page = crate::frame::Frame {
            w: frame.w, h: r.len() as i32, px: frame.px[r.start * width * 4..r.end * width * 4].to_vec(),
        };
        parse(&crate::store::encode_png(&page))
    }).collect();
    Some((write_pages(pages?, true)?, count))
}

fn write_pages(pages: Vec<Png>, letter: bool) -> Option<Vec<u8>> {
    if pages.is_empty() { return None; }
    let mut pdf = Pdf::new();
    let (cat, tree) = (Ref::new(1), Ref::new(2));
    let id = |n: usize, k: i32| Ref::new(3 + n as i32 * 3 + k);
    pdf.catalog(cat).pages(tree);
    pdf.pages(tree).kids((0..pages.len()).map(|n| id(n, 0))).count(pages.len() as i32);
    for (n, p) in pages.iter().enumerate() {
        // 96 px per inch
        let (page_w, page_h, x, y, w, h) = if letter {
            let w = 540.0f32;
            let h = w * p.h as f32 / p.w as f32;
            (612.0, 792.0, 36.0, 756.0 - h, w, h)
        } else {
            let (w, h) = (p.w as f32 * 0.75, p.h as f32 * 0.75);
            (w, h, 0.0, 0.0, w, h)
        };
        let mut page = pdf.page(id(n, 0));
        page.media_box(Rect::new(0.0, 0.0, page_w, page_h)).parent(tree).contents(id(n, 1));
        page.resources().x_objects().pair(Name(b"I"), id(n, 2));
        page.finish();
        let mut c = Content::new();
        c.save_state();
        c.transform([w, 0.0, 0.0, h, x, y]);
        c.x_object(Name(b"I"));
        c.restore_state();
        pdf.stream(id(n, 1), &c.finish());
        let mut im = pdf.image_xobject(id(n, 2), &p.data);
        im.filter(Filter::FlateDecode);
        im.width(p.w as i32);
        im.height(p.h as i32);
        im.color_space().device_rgb();
        im.bits_per_component(8);
        im.decode_parms().predictor(pdf_writer::types::Predictor::PngOptimum).colors(3).columns(p.w as i32);
        im.finish();
    }
    Some(pdf.finish())
}

#[cfg(test)]
mod tests {
    use crate::frame::Frame;

    #[test]
    fn merges_in_order() {
        let dir = std::env::temp_dir().join("ledge-grab-pdf-test");
        std::fs::create_dir_all(&dir).unwrap();
        let files: Vec<_> = [(40, 20), (30, 60), (100, 10)]
            .iter()
            .enumerate()
            .map(|(n, (w, h))| {
                let mut f = Frame::new(*w, *h);
                f.px.iter_mut().enumerate().for_each(|(i, p)| *p = (i * 7 + n) as u8);
                let p = dir.join(format!("{n}.png"));
                std::fs::write(&p, crate::store::encode_png(&f)).unwrap();
                p
            })
            .collect();
        let out = super::merge(&files).unwrap();
        let s = String::from_utf8_lossy(&out);
        assert!(out.starts_with(b"%PDF"));
        let pos: Vec<_> = ["[0 0 30 15]", "[0 0 22.5 45]", "[0 0 75 7.5]"].iter().map(|m| s.find(m).expect(m)).collect();
        assert!(pos[0] < pos[1] && pos[1] < pos[2]);
        if let Some(keep) = std::env::var_os("LEDGE_GRAB_PDF_OUT") {
            std::fs::write(keep, &out).unwrap();
        }
        assert!(super::merge(&[dir.join("missing.png")]).is_none());
    }

    #[test]
    fn scroll_pdf_has_letter_pages_and_preserves_the_last_rows() {
        let mut frame = Frame::new(300, 905);
        frame.px.chunks_exact_mut(4).enumerate().for_each(|(i, p)| {
            let level = (i as u8).wrapping_mul(17);
            p.copy_from_slice(&[level, level, level, 255]);
        });
        let (pdf, count) = super::scroll_pages(&frame).unwrap();
        assert_eq!(count, 3);
        let raw = String::from_utf8_lossy(&pdf);
        assert_eq!(raw.matches("[0 0 612 792]").count(), 3);
        assert!(raw.contains("/Height 105"));
        assert!(super::scroll_pages(&Frame::new(0, 0)).is_none());
    }

    #[test]
    fn scroll_pdf_stitches_fixture_frames_into_letter_pdf() {
        use crate::scroll_pdf_core::{PushOutcome, Stitcher};
        if let Some(dir) = std::env::var_os("LEDGE_GRAB_FIXTURE_FRAMES_DIR") {
            let mut files: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("png"))
                .collect();
            files.sort();
            assert!(!files.is_empty());
            let first = crate::store::decode_png(&std::fs::read(&files[0]).unwrap()).unwrap();
            let (w, h) = (first.w as usize, first.h as usize);
            let mut st = Stitcher::new(first.px, w, h, 48_000, 72_000_000);
            for path in &files[1..] {
                let f = crate::store::decode_png(&std::fs::read(path).unwrap()).unwrap();
                match st.push(f.px) {
                    PushOutcome::Advanced | PushOutcome::Still => {}
                    other => panic!("unexpected stitch outcome {other:?} on {}", path.display()),
                }
            }
            let stitched = Frame { w: st.width as i32, h: st.total_h as i32, px: st.stitched };
            let (pdf, count) = super::scroll_pages(&stitched).unwrap();
            assert!(count >= 1);
            assert!(pdf.starts_with(b"%PDF"));
            if let Some(out_path) = std::env::var_os("LEDGE_GRAB_SAMPLE_PDF") {
                std::fs::write(out_path, &pdf).unwrap();
            }
            return;
        }

        // Default self-contained multi-page test with sticky header + blink + delayed tail.
        let (w, h, total) = (300usize, 320usize, 1100usize);
        let stride = w * 4;
        let mut sheet = vec![250u8; total * stride];
        for y in 0..total {
            if y % 37 < 24 {
                for x in 20..w - 20 {
                    let v = if (x * 17 ^ y * 53) % 13 < 4 { 20 } else { 246 };
                    let i = (y * w + x) * 4;
                    sheet[i..i + 3].fill(v);
                }
            }
        }
        let mut hdr = vec![40u8; 36 * stride];
        for y in 10..26 {
            for x in 30..180 {
                if (x + y) % 3 == 0 {
                    let i = (y * w + x) * 4;
                    hdr[i..i + 3].fill(240);
                }
            }
        }
        let shot = |top: usize| {
            let mut px = Vec::with_capacity(h * stride);
            px.extend_from_slice(&hdr);
            px.extend_from_slice(&sheet[(36 + top) * stride..(top + h) * stride]);
            px
        };
        let mut st = Stitcher::new(shot(0), w, h, 48_000, 72_000_000);
        for top in [120, 240, 360, 500, 650, 780] {
            assert_eq!(st.push(shot(top)), PushOutcome::Advanced);
        }
        assert_eq!(st.sticky_bars(), (36, 0));
        let stitched = Frame { w: st.width as i32, h: st.total_h as i32, px: st.stitched };
        let (pdf, count) = super::scroll_pages(&stitched).unwrap();
        assert!(count >= 3);
        let raw = String::from_utf8_lossy(&pdf);
        assert_eq!(raw.matches("[0 0 612 792]").count(), count);
    }

    #[test]
    fn png_round_trip() {
        let mut f = Frame::new(33, 17);
        f.px.chunks_exact_mut(4).enumerate().for_each(|(i, p)| p.copy_from_slice(&[i as u8, (i * 3) as u8, (i * 5) as u8, 255]));
        assert_eq!(crate::store::decode_png(&crate::store::encode_png(&f)).unwrap().px, f.px);
    }
}
