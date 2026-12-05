//! Lossless screenshot PDFs. Each page uses the smallest image object we tried.
use libdeflater::{CompressionLvl, Compressor, Decompressor};
use pdf_writer::{Chunk, Content, Filter, Finish, Name, Pdf, Rect, Ref, types::Predictor};
use std::{borrow::Cow, collections::HashMap, fs::File, io::Read, ops::Range};

#[derive(PartialEq, Eq, Hash)]
struct Png {
    w: u32,
    h: u32,
    bytes: Vec<u8>,
}

enum Encoding {
    Rgb,
    PngRows,
    HorizontalDifferences,
    PackedHorizontalDifferences,
    ChannelDifferences,
    Indexed { palette: Vec<u8>, bits: u8 },
}

impl Encoding {
    fn samples<'a>(&self, width: usize, rgb: Cow<'a, [u8]>, filtered: &'a [u8], indices: &'a [u8]) -> Option<Cow<'a, [u8]>> {
        let data = match self {
            Self::Rgb => rgb,
            Self::PngRows => Cow::Borrowed(filtered),
            Self::Indexed { bits: 8, .. } => Cow::Borrowed(indices),
            Self::Indexed { bits, .. } => Cow::Owned(pack_indices(indices, width, *bits)),
            Self::ChannelDifferences => {
                // [R, G-R, B-G] maps gray text and backgrounds to [R, 0, 0].
                let mut channels = rgb.into_owned();
                for pixel in channels.chunks_exact_mut(3) {
                    pixel[2] = pixel[2].wrapping_sub(pixel[1]);
                    pixel[1] = pixel[1].wrapping_sub(pixel[0]);
                }
                Cow::Owned(channels)
            }
            Self::HorizontalDifferences | Self::PackedHorizontalDifferences => {
                let mut deltas = rgb.into_owned();
                for row in deltas.chunks_exact_mut(width * 3) {
                    for i in (3..row.len()).rev() {
                        row[i] = row[i].wrapping_sub(row[i - 3]);
                    }
                }
                if matches!(self, Self::PackedHorizontalDifferences) {
                    // A stored-block stream carries the PDF predictor. RunLength
                    // collapses its zero runs before the final Flate compression.
                    let mut store = Compressor::new(CompressionLvl::new(0).ok()?);
                    let mut stored = vec![0; store.zlib_compress_bound(deltas.len())];
                    let size = store.zlib_compress(&deltas, &mut stored).ok()?;
                    drop(deltas);
                    Cow::Owned(run_length_encode(&stored[..size]))
                } else {
                    Cow::Owned(deltas)
                }
            }
        };
        Some(data)
    }
}

/// Sample consecutive rows from up to eight bands spread over the whole image.
/// Keeping complete rows preserves the horizontal and PNG predictor statistics.
fn sample_bands(width: usize, height: usize) -> Vec<Range<usize>> {
    let rows = (512 * 1024 / (width * 3)).clamp(1, height);
    if rows == height { return vec![0..height]; }
    let bands = rows.min(8);
    let per_band = rows / bands;
    (0..bands).map(|i| {
        let start = if bands == 1 { height / 2 } else { i * (height - per_band) / (bands - 1) };
        start..start + per_band
    }).collect()
}

fn sample_rows<'a>(rows: &'a [u8], stride: usize, bands: &[Range<usize>]) -> Cow<'a, [u8]> {
    if let [band] = bands {
        return Cow::Borrowed(&rows[band.start * stride..band.end * stride]);
    }
    let mut sample = Vec::with_capacity(bands.iter().map(|r| r.len()).sum::<usize>() * stride);
    for band in bands {
        sample.extend_from_slice(&rows[band.start * stride..band.end * stride]);
    }
    Cow::Owned(sample)
}

impl Png {
    /// Capture PNGs are non-interlaced RGB8. Normalize other inputs using the
    /// same white-background conversion as the rest of the app.
    fn load(mut bytes: Vec<u8>) -> Option<Self> {
        if bytes.get(..16)? != b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR" { return None; }
        if bytes.get(24..29)? != [8, 2, 0, 0, 0] {
            bytes = crate::store::encode_png(&crate::store::decode_png(&bytes)?);
        }
        let w = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
        let h = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
        if w == 0 || h == 0 || w > i32::MAX as u32 || h > i32::MAX as u32 { return None; }
        Some(Self { w, h, bytes })
    }

    fn idat(&self) -> Option<Vec<u8>> {
        let mut chunks = self.bytes.get(8..)?;
        let mut data = Vec::new();
        loop {
            let size = u32::from_be_bytes(chunks.get(..4)?.try_into().ok()?) as usize;
            let chunk_end = size.checked_add(8)?;
            match chunks.get(4..8)? {
                b"IDAT" => data.extend_from_slice(chunks.get(8..chunk_end)?),
                b"IEND" => return (!data.is_empty()).then_some(data),
                _ => {}
            }
            chunks = chunks.get(chunk_end.checked_add(4)?..)?;
        }
    }

    fn image_chunk(&self, id: Ref, data: &[u8], encoding: &Encoding) -> Chunk {
        let mut chunk = Chunk::with_capacity(data.len() + 256);
        let mut image = chunk.image_xobject(id, data);
        image.width(self.w as i32).height(self.h as i32);
        if let Encoding::Indexed { palette, bits } = encoding {
            image.color_space().indexed(Name(b"DeviceRGB"), (palette.len() / 3 - 1) as i32, palette);
            image.bits_per_component(i32::from(*bits));
        } else {
            image.color_space().device_rgb();
            image.bits_per_component(8);
        }
        if matches!(encoding, Encoding::PackedHorizontalDifferences) {
            image.insert(Name(b"Filter")).array().items([
                Name(b"FlateDecode"), Name(b"RunLengthDecode"), Name(b"FlateDecode"),
            ]);
            let mut params = image.insert(Name(b"DecodeParms")).array();
            params.item(pdf_writer::Null).item(pdf_writer::Null);
            params.push().start::<pdf_writer::writers::DecodeParms>()
                .predictor(Predictor::Tiff).colors(3).columns(self.w as i32);
        } else {
            image.filter(Filter::FlateDecode);
            let prediction = match encoding {
                Encoding::PngRows => Some((Predictor::PngOptimum, 3, self.w as i32)),
                Encoding::HorizontalDifferences => Some((Predictor::Tiff, 3, self.w as i32)),
                // Each predictor row contains the three channels of just one pixel.
                Encoding::ChannelDifferences => Some((Predictor::Tiff, 1, 3)),
                _ => None,
            };
            if let Some((predictor, colors, columns)) = prediction {
                image.decode_parms().predictor(predictor).colors(colors).columns(columns);
            }
        }
        image.finish();
        chunk
    }

    fn optimized_image(&self, id: Ref) -> Option<Chunk> {
        let idat = self.idat()?;
        let mut best = self.image_chunk(id, &idat, &Encoding::PngRows);

        let mut reader = png::Decoder::new(std::io::Cursor::new(&self.bytes)).read_info().ok()?;
        let mut rgb = vec![0; reader.output_buffer_size()?];
        reader.next_frame(&mut rgb).ok()?;
        drop(reader);
        let mut filtered = vec![0; rgb.len().checked_add(self.h as usize)?];
        let count = Decompressor::new().zlib_decompress(&idat, &mut filtered).ok()?;
        if count != filtered.len() { return None; }
        drop(idat);
        let mut encodings = vec![
            Encoding::PngRows, Encoding::Rgb, Encoding::ChannelDifferences,
            Encoding::HorizontalDifferences, Encoding::PackedHorizontalDifferences,
        ];
        // Palette eligibility depends on every original pixel, including rows
        // outside the sample.
        let mut indices = Vec::new();
        if let Some((exact_indices, palette)) = exact_palette(&rgb) {
            indices = exact_indices;
            let bits = match palette.len() / 3 { 1..=2 => 1, 3..=4 => 2, 5..=16 => 4, _ => 8 };
            if bits < 8 { encodings.push(Encoding::Indexed { palette: palette.clone(), bits }); }
            encodings.push(Encoding::Indexed { palette, bits: 8 });
        }

        let width = self.w as usize;
        let bands = sample_bands(width, self.h as usize);
        let sampled_height: usize = bands.iter().map(|band| band.len()).sum();
        let sampled_rgb = sample_rows(&rgb, width * 3, &bands);
        let sampled_filtered = sample_rows(&filtered, width * 3 + 1, &bands);
        let sampled_indices = if indices.is_empty() { Cow::Borrowed(&[][..]) } else { sample_rows(&indices, width, &bands) };
        let mut fast = Compressor::new(CompressionLvl::new(3).ok()?);
        let mut winning_size = u64::MAX;
        let mut winner = Encoding::Rgb;
        for encoding in encodings {
            let samples = encoding.samples(width, Cow::Borrowed(&sampled_rgb), &sampled_filtered, &sampled_indices)?;
            let mut compressed = vec![0; fast.zlib_compress_bound(samples.len())];
            let size = fast.zlib_compress(&samples, &mut compressed).ok()?;
            let candidate = self.image_chunk(id, &compressed[..size], &encoding);
            // Only the stream grows with the number of rows. Dictionaries and
            // color tables contribute their actual, fixed cost.
            let estimated = size as u64 * u64::from(self.h) / sampled_height as u64 + (candidate.len() - size) as u64;
            if estimated < winning_size {
                winning_size = estimated;
                winner = encoding;
            }
            if sampled_height == self.h as usize && candidate.len() < best.len() { best = candidate; }
        }
        drop((sampled_rgb, sampled_filtered, sampled_indices, fast));

        // The strongest compressor runs once on the full winning layout. The
        // original image stream remains eligible even if a sample was atypical.
        if !matches!(winner, Encoding::PngRows) { filtered = Vec::new(); }
        if !matches!(winner, Encoding::Indexed { .. }) { indices = Vec::new(); }
        let samples = winner.samples(width, Cow::Owned(rgb), &filtered, &indices)?;
        let mut final_compressor = Compressor::new(CompressionLvl::best());
        let mut compressed = vec![0; best.len()];
        if let Ok(size) = final_compressor.zlib_compress(&samples, &mut compressed) {
            let candidate = self.image_chunk(id, &compressed[..size], &winner);
            if candidate.len() < best.len() { best = candidate; }
        }
        Some(best)
    }
}

/// PDF RunLengthDecode uses packets of 1 to 128 literals or 2 to 128 repeats.
/// A three-byte run earns back its packet header even between two literals.
fn run_length_encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cursor = 0;
    let mut literals = 0;
    let flush = |out: &mut Vec<u8>, bytes: &[u8]| {
        if !bytes.is_empty() {
            out.push((bytes.len() - 1) as u8);
            out.extend_from_slice(bytes);
        }
    };
    while cursor < data.len() {
        let mut end = cursor + 1;
        while end < data.len() && end - cursor < 128 && data[end] == data[cursor] {
            end += 1;
        }
        if end - cursor >= 3 {
            flush(&mut out, &data[literals..cursor]);
            out.extend_from_slice(&[(257 - (end - cursor)) as u8, data[cursor]]);
            cursor = end;
            literals = cursor;
        } else {
            cursor += 1;
            if cursor - literals == 128 {
                flush(&mut out, &data[literals..cursor]);
                literals = cursor;
            }
        }
    }
    flush(&mut out, &data[literals..]);
    out.push(128);
    out
}

/// A palette is eligible only when it represents every original RGB triplet.
fn exact_palette(rgb: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut colors = HashMap::<[u8; 3], u8>::new();
    let mut palette = Vec::new();
    let mut indices = Vec::new();
    for pixel in rgb.chunks_exact(3) {
        let pixel: [u8; 3] = pixel.try_into().ok()?;
        let index = match colors.entry(pixel) {
            std::collections::hash_map::Entry::Occupied(e) => *e.get(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let index = u8::try_from(palette.len() / 3).ok()?;
                palette.extend_from_slice(&pixel);
                *e.insert(index)
            }
        };
        indices.push(index);
    }
    Some((indices, palette))
}

/// PDF packs the first sample into the high bits and pads each row to a byte.
fn pack_indices(indices: &[u8], width: usize, bits: u8) -> Vec<u8> {
    let per_byte = 8 / bits as usize;
    let mut packed = Vec::new();
    for row in indices.chunks_exact(width) {
        for group in row.chunks(per_byte) {
            let mut byte = 0;
            for (i, &index) in group.iter().enumerate() {
                byte |= index << ((per_byte - i - 1) * bits as usize);
            }
            packed.push(byte);
        }
    }
    packed
}

pub fn merge_open(files: Vec<File>) -> Option<Vec<u8>> {
    let pages: Option<Vec<_>> = files.into_iter().map(|mut file| {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        Png::load(bytes)
    }).collect();
    write_pages(pages?, false)
}

#[cfg(test)]
fn merge(files: &[std::path::PathBuf]) -> Option<Vec<u8>> {
    merge_open(files.iter().map(File::open).collect::<std::io::Result<_>>().ok()?)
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
        Png::load(crate::store::encode_png(&page))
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
    let mut images = Vec::new();
    let mut seen = HashMap::new();
    for (n, p) in pages.iter().enumerate() {
        let image_id = *seen.entry(p).or_insert_with(|| {
            let image_id = id(n, 2);
            images.push((p, image_id));
            image_id
        });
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
        page.resources().x_objects().pair(Name(b"I"), image_id);
        page.finish();
        let mut c = Content::new();
        c.save_state();
        c.transform([w, 0.0, 0.0, h, x, y]);
        c.x_object(Name(b"I"));
        c.restore_state();
        pdf.stream(id(n, 1), &c.finish());
    }
    // Process up to eight pages together. Beyond 32 megapixels per batch,
    // reduce parallelism to bound the RGB and compression buffers in memory.
    let max_pixels = images.iter().map(|(p, _)| p.w as u64 * p.h as u64).max()?;
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get())
        .min((32_000_000 / max_pixels).clamp(1, 8) as usize);
    for batch in images.chunks(workers) {
        std::thread::scope(|scope| {
            let jobs: Vec<_> = batch.iter().map(|&(p, id)| scope.spawn(move || p.optimized_image(id))).collect();
            for job in jobs {
                pdf.extend(&job.join().ok()??);
            }
            Some(())
        })?;
    }
    Some(pdf.finish())
}

#[cfg(test)]
mod tests {
    use crate::frame::Frame;

    #[test]
    fn sample_bands_cover_small_and_unusual_dimensions() {
        assert_eq!(super::sample_bands(11, 1), [0..1]);
        assert_eq!(super::sample_bands(200_000, 7), [3..4]);
        let bands = super::sample_bands(17, 20_000);
        assert_eq!(bands.len(), 8);
        assert_eq!(bands[0].start, 0);
        assert_eq!(bands[7].end, 20_000);
        assert!(bands.windows(2).all(|r| r[0].end <= r[1].start));
        let rows: Vec<_> = (0..20_000_u32).flat_map(u32::to_le_bytes).collect();
        let sample = super::sample_rows(&rows, 4, &bands);
        assert_eq!(&sample[..4], &0u32.to_le_bytes());
        assert_eq!(&sample[sample.len()-4..], &19_999u32.to_le_bytes());
    }

    #[test]
    fn color_outside_sample_still_counts_for_palette_eligibility() {
        let (w, h) = (2049, 120);
        let bands = super::sample_bands(w, h);
        let unsampled = (0..h).find(|row| !bands.iter().any(|band| band.contains(row))).unwrap();
        let mut frame = Frame::new(w as i32, h as i32);
        for x in 0..257 {
            let start = (unsampled * w + x) * 4;
            frame.px[start..start+4].copy_from_slice(&[x as u8, (x / 256) as u8, 0, 255]);
        }
        let png = super::Png::load(crate::store::encode_png(&frame)).unwrap();
        let id = pdf_writer::Ref::new(7);
        let original = png.image_chunk(id, &png.idat().unwrap(), &super::Encoding::PngRows);
        let optimized = png.optimized_image(id).unwrap();
        assert!(optimized.len() <= original.len());
        assert!(String::from_utf8_lossy(optimized.as_bytes()).contains("/ColorSpace /DeviceRGB"));
    }

    #[test]
    fn run_length_packets_obey_pdf_boundaries() {
        assert_eq!(super::run_length_encode(&[]), [128]);
        assert_eq!(super::run_length_encode(&[1, 2, 2, 3, 3, 3, 4]), [2, 1, 2, 2, 254, 3, 0, 4, 128]);
        assert_eq!(super::run_length_encode(&[42; 129]), [129, 42, 0, 42, 128]);
        let bytes: Vec<_> = (0..129u8).collect();
        let packed = super::run_length_encode(&bytes);
        assert_eq!(packed[0], 127);
        assert_eq!(&packed[1..129], &bytes[..128]);
        assert_eq!(&packed[129..], &[0, 128, 128]);
    }

    #[test]
    fn palette_is_exact_and_sub_byte_rows_have_separate_padding() {
        let rgb: Vec<_> = (0..=255).flat_map(|red| [red, 20, 30]).collect();
        let (indices, palette) = super::exact_palette(&rgb).unwrap();
        assert_eq!(palette, rgb);
        assert_eq!(indices, (0..=255).collect::<Vec<u8>>());
        let mut more_colors = rgb;
        more_colors.extend_from_slice(&[0, 20, 31]);
        assert!(super::exact_palette(&more_colors).is_none());
        assert_eq!(super::pack_indices(&[1, 0, 1, 0, 1, 0], 3, 1), [0xa0, 0x40]);
        assert_eq!(super::pack_indices(&[3, 2, 1, 0, 1, 2], 3, 2), [0xe4, 0x18]);
    }

    #[test]
    fn duplicate_screenshots_share_an_image_and_keep_both_pages() {
        let png = crate::store::encode_png(&Frame::new(19, 9));
        let pages = vec![super::Png::load(png.clone()).unwrap(), super::Png::load(png).unwrap()];
        let output = super::write_pages(pages, false).unwrap();
        let pdf = String::from_utf8_lossy(&output);
        assert_eq!(pdf.matches("/Subtype /Image").count(), 1);
        assert_eq!(pdf.matches("/I 5 0 R").count(), 2);
    }

    #[test]
    fn channel_prediction_restores_every_rgb_pixel() {
        // Over 256 near-gray colors, arranged so neighboring pixels are unrelated.
        let mut frame = Frame::new(179, 97);
        let mut state = 23u32;
        let mut expected = Vec::new();
        for (i, pixel) in frame.px.chunks_exact_mut(4).enumerate() {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let r = (state >> 24) as u8;
            let g = r.wrapping_add((i % 3) as u8);
            let b = g.wrapping_sub(1);
            pixel.copy_from_slice(&[b, g, r, 255]);
            expected.extend_from_slice(&[r, g, b]);
        }
        let png = super::Png::load(crate::store::encode_png(&frame)).unwrap();
        let chunk = png.optimized_image(pdf_writer::Ref::new(7)).unwrap();
        let bytes = chunk.as_bytes();
        let start = bytes.windows(8).position(|s| s == b"\nstream\n").unwrap();
        let dictionary = std::str::from_utf8(&bytes[..start]).unwrap();
        assert!(dictionary.contains("/Predictor 2") && dictionary.contains("/Colors 1") && dictionary.contains("/Columns 3"));
        let mut decoded = vec![0; expected.len()];
        let length = libdeflater::Decompressor::new().zlib_decompress(&bytes[start + 8..], &mut decoded).unwrap();
        assert_eq!(length, expected.len());
        for pixel in decoded.chunks_exact_mut(3) {
            pixel[1] = pixel[1].wrapping_add(pixel[0]);
            pixel[2] = pixel[2].wrapping_add(pixel[1]);
        }
        assert_eq!(decoded, expected);
    }

    #[test]
    #[ignore = "run through tests/benchmark_pdf.py with a PDF of screenshots"]
    fn benchmark_merge() {
        let dir = std::env::var_os("LEDGE_GRAB_BENCH_DIR").unwrap();
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "png"))
            .collect();
        files.sort();
        let start = std::time::Instant::now();
        let pdf = super::merge(&files).unwrap();
        println!("merge_ms={}", start.elapsed().as_millis());
        std::fs::write(std::env::var_os("LEDGE_GRAB_BENCH_PDF").unwrap(), pdf).unwrap();
    }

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
