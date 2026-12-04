//! Opt-in local export of flattened, OCR-masked copies. Never writes shelf
//! images or OCR text. A successful scan is not proof a shot is safe to share.
use crate::frame::Frame;
use crate::ocr::Word;
use crate::redaction_presets::Presets;
#[cfg(windows)]
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_PIXELS: usize = 32 * 1024 * 1024;
const MAX_PNG_BYTES: usize = 128 * 1024 * 1024;
const MAX_SHOTS: usize = 99;
const MAX_WORDS: usize = 100_000;
const OPAQUE_BLACK: [u8; 4] = [0, 0, 0, 255];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanFailure {
    Unavailable,
    InvalidImage,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShotStatus {
    Scanned,
    NeedsReview { mask_count: usize },
    CouldNotScan(ScanFailure),
}

impl ShotStatus {
    #[cfg(windows)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Scanned => "Scanned",
            Self::NeedsReview { .. } => "Needs review",
            Self::CouldNotScan(_) => "Couldn’t scan",
        }
    }
}

pub enum ShotExport {
    Scanned { frame: Frame },
    NeedsReview { frame: Frame, mask_count: usize },
    CouldNotScan(ScanFailure),
}

impl ShotExport {
    pub fn status(&self) -> ShotStatus {
        match self {
            Self::Scanned { .. } => ShotStatus::Scanned,
            Self::NeedsReview { mask_count, .. } => ShotStatus::NeedsReview { mask_count: *mask_count },
            Self::CouldNotScan(err) => ShotStatus::CouldNotScan(*err),
        }
    }

    pub fn into_frame(self) -> Option<Frame> {
        match self {
            Self::Scanned { frame } | Self::NeedsReview { frame, .. } => Some(frame),
            Self::CouldNotScan(_) => None,
        }
    }
}

fn checked_bytes(w: i32, h: i32) -> Option<usize> {
    let w = usize::try_from(w).ok()?;
    let h = usize::try_from(h).ok()?;
    let count = w.checked_mul(h)?;
    (count > 0 && count <= MAX_PIXELS).then_some(count * 4)
}

fn valid_frame(f: &Frame) -> bool {
    checked_bytes(f.w, f.h) == Some(f.px.len())
}

fn alloc_bytes(n: usize) -> Result<Vec<u8>, ScanFailure> {
    let mut out = Vec::new();
    out.try_reserve_exact(n).map_err(|_| ScanFailure::Failed)?;
    Ok(out)
}

fn white(c: u8, a: u8) -> u8 {
    let a = u32::from(a);
    ((u32::from(c) * a + 255 * (255 - a)) / 255) as u8
}

#[cfg(test)]
fn opaque_copy(f: &Frame) -> Result<Frame, ScanFailure> {
    if !valid_frame(f) {
        return Err(ScanFailure::InvalidImage);
    }
    let mut px = alloc_bytes(f.px.len())?;
    for p in f.px.chunks_exact(4) {
        px.extend_from_slice(&[white(p[0], p[3]), white(p[1], p[3]), white(p[2], p[3]), 255]);
    }
    Ok(Frame { w: f.w, h: f.h, px })
}

fn decode_png(bytes: &[u8]) -> Result<Frame, ScanFailure> {
    if bytes.len() > MAX_PNG_BYTES {
        return Err(ScanFailure::InvalidImage);
    }
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|_| ScanFailure::InvalidImage)?;
    // A static shot is required. Never scan the first frame of an animation
    // and imply its other frames were also processed.
    if reader.info().animation_control.is_some() {
        return Err(ScanFailure::InvalidImage);
    }
    let w = i32::try_from(reader.info().width).map_err(|_| ScanFailure::InvalidImage)?;
    let h = i32::try_from(reader.info().height).map_err(|_| ScanFailure::InvalidImage)?;
    let max = checked_bytes(w, h).ok_or(ScanFailure::InvalidImage)?;
    let size = reader.output_buffer_size().filter(|n| *n > 0 && *n <= max)
        .ok_or(ScanFailure::InvalidImage)?;
    let mut decoded = alloc_bytes(size)?;
    decoded.resize(size, 0);
    let frame = reader.next_frame(&mut decoded).map_err(|_| ScanFailure::InvalidImage)?;
    reader.finish().map_err(|_| ScanFailure::InvalidImage)?;
    let channels = frame.color_type.samples();
    if frame.width != w as u32 || frame.height != h as u32 || frame.bit_depth != png::BitDepth::Eight
        || frame.color_type == png::ColorType::Indexed || frame.buffer_size() != max / 4 * channels {
        return Err(ScanFailure::InvalidImage);
    }
    let mut px = alloc_bytes(max)?;
    for p in decoded[..frame.buffer_size()].chunks_exact(channels) {
        let bgra = match p {
            [r, g, b] => [*b, *g, *r, 255],
            [r, g, b, a] => [white(*b, *a), white(*g, *a), white(*r, *a), 255],
            [v] => [*v, *v, *v, 255],
            [v, a] => {
                let c = white(*v, *a);
                [c, c, c, 255]
            }
            _ => return Err(ScanFailure::InvalidImage),
        };
        px.extend_from_slice(&bgra);
    }
    Ok(Frame { w, h, px })
}

fn read_png(path: &Path) -> Result<Frame, ScanFailure> {
    if !path.extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("png"))
        || !fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_PNG_BYTES as u64)
    {
        return Err(ScanFailure::InvalidImage);
    }
    let file = File::open(path).map_err(|_| ScanFailure::InvalidImage)?;
    let mut data = Vec::new();
    file.take(MAX_PNG_BYTES as u64 + 1).read_to_end(&mut data).map_err(|_| ScanFailure::InvalidImage)?;
    decode_png(&data)
}

/// Opaque lossless export; encode only the pixels, never source metadata.
pub fn encode_png(f: &Frame) -> Result<Vec<u8>, ScanFailure> {
    if !valid_frame(f) {
        return Err(ScanFailure::InvalidImage);
    }
    let mut rgb = alloc_bytes(f.px.len() / 4 * 3)?;
    for p in f.px.chunks_exact(4) {
        rgb.extend_from_slice(&[white(p[2], p[3]), white(p[1], p[3]), white(p[0], p[3])]);
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, f.w as u32, f.h as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().map_err(|_| ScanFailure::Failed)?;
    writer.write_image_data(&rgb).map_err(|_| ScanFailure::Failed)?;
    writer.finish().map_err(|_| ScanFailure::Failed)?;
    Ok(out)
}

fn clip_rect(f: &Frame, r: [f32; 4], pad: f32) -> Option<[usize; 4]> {
    if !r.iter().all(|x| x.is_finite()) || r[2] <= 0.0 || r[3] <= 0.0 {
        return None;
    }
    let [x, y, w, h] = r.map(f64::from);
    let right = x + w;
    let bottom = y + h;
    if right <= 0.0 || bottom <= 0.0 || x >= f.w as f64 || y >= f.h as f64 {
        return None;
    }
    let pad = f64::from(pad);
    let left = (x - pad).floor().clamp(0.0, f.w as f64) as usize;
    let top = (y - pad).floor().clamp(0.0, f.h as f64) as usize;
    let right = (right + pad).ceil().clamp(0.0, f.w as f64) as usize;
    let bottom = (bottom + pad).ceil().clamp(0.0, f.h as f64) as usize;
    (left < right && top < bottom).then_some([left, top, right, bottom])
}

fn paint_masks(f: &mut Frame, boxes: Vec<[f32; 4]>, cancelled: &mut dyn FnMut() -> bool)
    -> Result<usize, ScanFailure>
{
    let mut unique = std::collections::HashSet::new();
    let mut work = 0usize;
    for r in boxes {
        let rect = clip_rect(f, r, (r[3] * 0.22).clamp(2.0, 30.0)).ok_or(ScanFailure::Failed)?;
        if unique.insert(rect) {
            let [l, t, rr, b] = rect;
            work = work.checked_add((rr - l) * (b - t)).ok_or(ScanFailure::Failed)?;
            if work > (f.px.len() / 4) * 8 {
                return Err(ScanFailure::Failed);
            }
        }
    }
    let stride = f.w as usize * 4;
    for [l, t, r, b] in &unique {
        if cancelled() {
            return Err(ScanFailure::Cancelled);
        }
        for y in *t..*b {
            for p in f.px[y * stride + l * 4..y * stride + r * 4].chunks_exact_mut(4) {
                p.copy_from_slice(&OPAQUE_BLACK);
            }
        }
    }
    Ok(unique.len())
}

fn scan_owned(
    mut frame: Frame,
    presets: &Presets,
    cancelled: &mut dyn FnMut() -> bool,
    read_words: impl FnOnce(&Frame, &mut dyn FnMut() -> bool) -> Result<Vec<Word>, ScanFailure>,
) -> ShotExport {
    let result = (|| {
        if cancelled() {
            return Err(ScanFailure::Cancelled);
        }
        let words = read_words(&frame, cancelled)?;
        if words.len() > MAX_WORDS || words.iter().any(|w| clip_rect(&frame, w.r, 0.0).is_none()) {
            return Err(ScanFailure::Failed);
        }
        let boxes = crate::secrets::find_with_presets(&words, presets);
        let mask_count = paint_masks(&mut frame, boxes, cancelled)?;
        if cancelled() {
            return Err(ScanFailure::Cancelled);
        }
        Ok(mask_count)
    })();
    match result {
        Ok(0) => ShotExport::Scanned { frame },
        Ok(mask_count) => ShotExport::NeedsReview { frame, mask_count },
        Err(err) => ShotExport::CouldNotScan(err),
    }
}

#[cfg(windows)]
fn native_words(f: &Frame, cancelled: &mut dyn FnMut() -> bool) -> Result<Vec<Word>, ScanFailure> {
    use crate::ocr::ScanError;
    crate::ocr::full_words(f, cancelled).map_err(|err| match err {
        ScanError::Unavailable => ScanFailure::Unavailable,
        ScanError::Failed => ScanFailure::Failed,
        ScanError::Cancelled => ScanFailure::Cancelled,
    })
}

#[cfg(not(windows))]
fn native_words(_: &Frame, _: &mut dyn FnMut() -> bool) -> Result<Vec<Word>, ScanFailure> {
    Err(ScanFailure::Unavailable)
}

/// Blocking. Call off the UI thread. On failure no pixel frame is exposed.
#[cfg(test)]
fn scan(frame: &Frame, presets: &Presets, mut cancelled: impl FnMut() -> bool) -> ShotExport {
    if cancelled() {
        return ShotExport::CouldNotScan(ScanFailure::Cancelled);
    }
    match opaque_copy(frame) {
        Ok(copy) => scan_owned(copy, presets, &mut cancelled, native_words),
        Err(err) => ShotExport::CouldNotScan(err),
    }
}

/// Blocking read-only scan using the same decoder and pixels as the exported PNG.
pub fn scan_png(path: &Path, presets: &Presets, cancelled: &mut dyn FnMut() -> bool) -> ShotExport {
    if cancelled() {
        return ShotExport::CouldNotScan(ScanFailure::Cancelled);
    }
    match read_png(path) {
        Ok(copy) => scan_owned(copy, presets, cancelled, native_words),
        Err(err) => ShotExport::CouldNotScan(err),
    }
}

struct StagedDir(Option<PathBuf>);

impl StagedDir {
    fn new(parent: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default().as_nanos();
        for _ in 0..32 {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(".ledge-redaction-{}-{stamp:x}-{sequence:x}.part", std::process::id()));
            let builder = fs::DirBuilder::new();
            #[cfg(unix)]
            let builder = {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = builder;
                builder.mode(0o700);
                builder
            };
            match builder.create(&path) {
                Ok(()) => return Ok(Self(Some(path))),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "staging directory unavailable"))
    }

    fn path(&self) -> &Path {
        self.0.as_deref().expect("unpublished staging path")
    }

    fn publish(mut self, dest: &Path) -> io::Result<()> {
        rename_new_directory(self.path(), dest)?;
        self.0 = None;
        Ok(())
    }
}

impl Drop for StagedDir {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_dir_all(path);
        }
    }
}

#[cfg(windows)]
fn rename_new_directory(src: &Path, dest: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::MoveFileW;
    use windows::core::PCWSTR;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain(std::iter::once(0)).collect::<Vec<_>>();
    let (src, dest) = (wide(src), wide(dest));
    // MoveFile, unlike MoveFileEx(REPLACE_EXISTING), does not replace an existing target.
    unsafe { MoveFileW(PCWSTR(src.as_ptr()), PCWSTR(dest.as_ptr())) }.map_err(io::Error::other)
}

#[cfg(target_os = "linux")]
fn rename_new_directory(src: &Path, dest: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let src = std::ffi::CString::new(src.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let dest = std::ffi::CString::new(dest.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // Atomically publish a complete directory and fail if the target appeared while scanning.
    let result = unsafe { libc::renameat2(libc::AT_FDCWD, src.as_ptr(), libc::AT_FDCWD,
        dest.as_ptr(), libc::RENAME_NOREPLACE) };
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn rename_new_directory(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "atomic directory publish unavailable"))
}

fn batch(
    input: &[PathBuf],
    output: &Path,
    mut scan_shot: impl FnMut(&Path) -> ShotExport,
    mut report: impl FnMut(usize, ShotStatus),
) -> Result<(), String> {
    if input.is_empty() || input.len() > MAX_SHOTS {
        return Err(format!("Choose 1 to {MAX_SHOTS} PNG screenshots."));
    }
    let parent = output.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = output.file_name().ok_or("Choose a new output directory.")?;
    let parent = fs::canonicalize(parent).map_err(|_| "Choose an existing output parent directory.")?;
    let output = parent.join(name);
    match fs::symlink_metadata(&output) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        _ => return Err("Output directory already exists or could not be checked.".into()),
    }
    let staging = StagedDir::new(&parent).map_err(|_| "Could not stage export in the output parent directory.")?;
    let mut failed = false;
    for (index, path) in input.iter().enumerate() {
        let shot = scan_shot(path);
        report(index + 1, shot.status());
        let Some(frame) = shot.into_frame() else {
            failed = true;
            continue;
        };
        let bytes = encode_png(&frame).map_err(|_| "Could not encode the export. No output was published.")?;
        let name = format!("{:02}-redacted.png", index + 1);
        let mut file = File::options().write(true).create_new(true).open(staging.path().join(name))
            .map_err(|_| "Could not stage the export. No output was published.")?;
        file.write_all(&bytes).and_then(|()| file.sync_all()).map_err(|_| "Could not stage the export. No output was published.")?;
    }
    if failed {
        return Err("No export was published because at least one shot couldn’t be scanned.".into());
    }
    staging.publish(&output).map_err(|_| "Could not publish atomically to a new directory. No output was published.".into())
}

/// Explicit standalone command; no source filenames, paths, or OCR words in the report.
#[cfg(windows)]
pub fn cli(args: impl IntoIterator<Item = OsString>) -> Result<(), String> {
    const USAGE: &str = "Usage: --redact-pngs --out NEW_DIR [--presets PATH] INPUT.png ...";
    let mut input = Vec::new();
    let mut output = None;
    let mut config = None;
    let mut options = true;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if options && arg == "--" {
            options = false;
        } else if options && (arg == "--out" || arg == "--presets") {
            let value = args.next().filter(|v| !v.is_empty()).ok_or(USAGE)?;
            let option = if arg == "--out" { &mut output } else { &mut config };
            if option.replace(PathBuf::from(value)).is_some() {
                return Err(USAGE.into());
            }
        } else if options && arg.to_str().is_some_and(|s| s.starts_with('-')) {
            return Err(USAGE.into());
        } else {
            input.push(PathBuf::from(arg));
        }
    }
    let output = output.ok_or(USAGE)?;
    let config = match config {
        Some(path) if path.is_file() => path,
        Some(_) => return Err("Preset file could not be read.".into()),
        None => crate::store::app_data().join(crate::preset_config::FILE_NAME),
    };
    let (presets, _) = crate::preset_config::load(&config).map_err(|_| "Preset file could not be loaded; check the line format.")?;
    batch(&input, &output, |path| scan_png(path, &presets, &mut || false), |index, status| {
        if let ShotStatus::NeedsReview { mask_count } = status {
            println!("Shot {index:02}: {} ({mask_count} masks)", status.label());
        } else {
            println!("Shot {index:02}: {}", status.label());
        }
    })?;
    println!("Redacted copies exported. Visually review every image before sharing.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture() -> Frame {
        let mut f = Frame::new(30, 18);
        for (i, p) in f.px.chunks_exact_mut(4).enumerate() {
            p.copy_from_slice(&[(i % 251) as u8, 121, 183, 255]);
        }
        f
    }

    fn pixel(f: &Frame, x: usize, y: usize) -> &[u8] {
        let i = (y * f.w as usize + x) * 4;
        &f.px[i..i + 4]
    }

    fn words() -> Vec<Word> {
        vec![Word { text: "viewer@example.com".into(), r: [5.25, 7.25, 11.50, 4.25], line: 0 }]
    }

    fn fake_copy(input: &Frame) -> ShotExport {
        scan_owned(opaque_copy(input).unwrap(), &Presets::default(), &mut || false, |_, _| Ok(words()))
    }

    #[test]
    fn matched_box_is_opaque_and_outside_pixels_and_source_are_bit_exact() {
        let source = picture();
        let original = source.px.clone();
        let hit = fake_copy(&source);
        assert_eq!(hit.status(), ShotStatus::NeedsReview { mask_count: 1 });
        let f = hit.into_frame().unwrap();
        for y in 0..18 {
            for x in 0..30 {
                let expected = if (3..19).contains(&x) && (5..14).contains(&y) {
                    OPAQUE_BLACK.as_slice()
                } else {
                    pixel(&source, x, y)
                };
                assert_eq!(pixel(&f, x, y), expected);
            }
        }
        assert_eq!(source.px, original);
        assert_eq!(decode_png(&encode_png(&f).unwrap()).unwrap().px, f.px);
    }

    #[test]
    fn transparent_source_is_composited_before_ocr_and_hidden_rgb_is_not_exported() {
        let f = Frame { w: 1, h: 1, px: vec![16, 77, 90, 0] };
        let result = scan_owned(opaque_copy(&f).unwrap(), &Presets::default(), &mut || false, |seen, _| {
            assert_eq!(seen.px, [255, 255, 255, 255]);
            Ok(Vec::new())
        });
        assert_eq!(result.status(), ShotStatus::Scanned);
        let export = encode_png(&result.into_frame().unwrap()).unwrap();
        assert_eq!(decode_png(&export).unwrap().px, [255, 255, 255, 255]);
        assert_eq!(f.px, [16, 77, 90, 0]);
    }

    #[test]
    fn clean_scan_preserves_pixels_but_errors_cancel_or_bad_geometry_have_no_copy() {
        let f = picture();
        let p = Presets::default();
        let ok = scan_owned(f.clone(), &p, &mut || false, |_, _| Ok(Vec::new()));
        assert_eq!(ok.status(), ShotStatus::Scanned);
        assert_eq!(ok.into_frame().unwrap().px, f.px);
        for reason in [ScanFailure::Unavailable, ScanFailure::Failed, ScanFailure::Cancelled] {
            let err = scan_owned(f.clone(), &p, &mut || false, |_, _| Err(reason));
            assert_eq!(err.status(), ShotStatus::CouldNotScan(reason));
            assert!(err.into_frame().is_none());
        }
        let cancelled = scan(&f, &p, || true);
        assert_eq!(cancelled.status(), ShotStatus::CouldNotScan(ScanFailure::Cancelled));
        let invalid = scan(&Frame { w: 1, h: 1, px: vec![] }, &p, || false);
        assert_eq!(invalid.status(), ShotStatus::CouldNotScan(ScanFailure::InvalidImage));
        let invalid = scan_owned(f, &p, &mut || false, |_, _| Ok(vec![Word {
            text: "viewer@example.com".into(), r: [f32::NAN, 1.0, 3.0, 4.0], line: 0,
        }]));
        assert_eq!(invalid.status(), ShotStatus::CouldNotScan(ScanFailure::Failed));
        assert!(invalid.into_frame().is_none());
    }

    #[test]
    fn unsafe_bounds_are_rejected_and_png_with_bad_end_is_not_scanned() {
        let mut f = picture();
        assert!(paint_masks(&mut f, vec![[100.0, 2.0, 10.0, 9.0]], &mut || false).is_err());
        assert_eq!(paint_masks(&mut f, vec![[-1.0, 0.0, 3.1, 2.0]], &mut || false), Ok(1));
        assert_eq!(pixel(&f, 0, 0), OPAQUE_BLACK);
        let mut bytes = encode_png(&f).unwrap();
        bytes.truncate(bytes.len() - 9);
        assert!(matches!(decode_png(&bytes), Err(ScanFailure::InvalidImage)));
    }

    #[test]
    fn apng_is_rejected_and_png_text_metadata_is_not_exported() {
        let mut animated = Vec::new();
        let mut encoder = png::Encoder::new(&mut animated, 1, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[1, 2, 3]).unwrap();
        writer.write_image_data(&[4, 5, 6]).unwrap();
        writer.finish().unwrap();
        assert!(matches!(decode_png(&animated), Err(ScanFailure::InvalidImage)));

        let mut source = Vec::new();
        let mut encoder = png::Encoder::new(&mut source, 1, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.add_text_chunk("Comment".to_string(), "source-only fixture metadata".to_string()).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[1, 2, 3]).unwrap();
        writer.finish().unwrap();
        let output = encode_png(&decode_png(&source).unwrap()).unwrap();
        let reader = png::Decoder::new(Cursor::new(&output)).read_info().unwrap();
        assert!(reader.info().uncompressed_latin1_text.is_empty());
        assert_eq!(decode_png(&output).unwrap().px, [3, 2, 1, 255]);
    }

    #[test]
    fn batch_exports_only_numbered_copies_and_never_writes_the_original() {
        let root = StagedDir::new(&std::env::temp_dir()).unwrap();
        let f = picture();
        let input = root.path().join("original.png");
        let original = encode_png(&f).unwrap();
        fs::write(&input, &original).unwrap();
        let dest = root.path().join("new-export");
        let mut reports = Vec::new();
        batch(&[input.clone()], &dest, |path| fake_copy(&read_png(path).unwrap()), |i, s| reports.push((i, s))).unwrap();
        assert_eq!(reports, [(1, ShotStatus::NeedsReview { mask_count: 1 })]);
        assert_eq!(fs::read(&input).unwrap(), original);
        let exported = read_png(&dest.join("01-redacted.png")).unwrap();
        assert_eq!(pixel(&exported, 7, 9), OPAQUE_BLACK);
        assert_eq!(pixel(&exported, 25, 15), pixel(&f, 25, 15));
        assert!(batch(&[input], &dest, |_| panic!("must reject existing output before scanning"), |_, _| {}).is_err());
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
    }

    #[test]
    fn failed_batch_keeps_no_outputs_and_reports_all_selected_shots() {
        let root = StagedDir::new(&std::env::temp_dir()).unwrap();
        let output = root.path().join("redacted");
        let mut reports = Vec::new();
        let names = ["one", "two", "three"].map(PathBuf::from);
        assert!(batch(&names, &output, |p| {
            if p == Path::new("two") { ShotExport::CouldNotScan(ScanFailure::Unavailable) }
            else { ShotExport::Scanned { frame: picture() } }
        }, |i, s| reports.push((i, s))).is_err());
        assert_eq!(reports, [(1, ShotStatus::Scanned),
            (2, ShotStatus::CouldNotScan(ScanFailure::Unavailable)), (3, ShotStatus::Scanned)]);
        assert!(!output.exists());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn atomic_publication_does_not_replace_a_directory_created_during_scan() {
        let root = StagedDir::new(&std::env::temp_dir()).unwrap();
        let output = root.path().join("created-during-scan");
        let input = [PathBuf::from("one")];
        assert!(batch(&input, &output, |_| {
            fs::create_dir(&output).unwrap();
            ShotExport::Scanned { frame: picture() }
        }, |_, _| {}).is_err());
        assert_eq!(fs::read_dir(&output).unwrap().count(), 0);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[cfg(not(windows))]
    #[test]
    fn unsupported_ocr_fails_closed_for_an_actual_png() {
        let root = StagedDir::new(&std::env::temp_dir()).unwrap();
        let input = root.path().join("photo.png");
        fs::write(&input, encode_png(&picture()).unwrap()).unwrap();
        let result = scan_png(&input, &Presets::default(), &mut || false);
        assert_eq!(result.status(), ShotStatus::CouldNotScan(ScanFailure::Unavailable));
        assert!(result.into_frame().is_none());
    }
}
