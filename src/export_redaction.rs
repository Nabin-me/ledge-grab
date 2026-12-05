//! Opt-in local export of flattened, OCR-masked copies. Never writes shelf
//! images or OCR text. A successful scan is not proof a shot is safe to share.
use crate::evidence_bundle::{self as evidence, MANIFEST, Manifest};
use crate::frame::Frame;
use crate::ocr::Word;
use crate::redaction_presets::Presets;
#[cfg(windows)]
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::store::EXPORT_PNG_BYTES;
pub(crate) const MAX_SHOTS: usize = 99;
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
            Self::CouldNotScan(_) => "Couldn't scan",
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

#[cfg(test)]
fn opaque_copy(f: &Frame) -> Result<Frame, ScanFailure> {
    let n = usize::try_from(f.w).ok().and_then(|w| w.checked_mul(usize::try_from(f.h).ok()?))
        .and_then(|n| n.checked_mul(4)).filter(|n| *n > 0 && *n <= EXPORT_PNG_BYTES)
        .ok_or(ScanFailure::InvalidImage)?;
    if f.px.len() != n {
        return Err(ScanFailure::InvalidImage);
    }
    let mut out = f.clone();
    for p in out.px.chunks_exact_mut(4) {
        let a = u32::from(p[3]);
        for c in &mut p[..3] {
            *c = ((u32::from(*c) * a + 255 * (255 - a)) / 255) as u8;
        }
        p[3] = 255;
    }
    Ok(out)
}

fn decode_png(bytes: &[u8]) -> Result<Frame, ScanFailure> {
    crate::store::decode_png_for_export(bytes).ok_or(ScanFailure::InvalidImage)
}

fn read_png(path: &Path) -> Result<Frame, ScanFailure> {
    if !path.extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("png")) {
        return Err(ScanFailure::InvalidImage);
    }
    let bytes = crate::preset_config::read_limited(path, EXPORT_PNG_BYTES)
        .map_err(|_| ScanFailure::InvalidImage)?;
    decode_png(&bytes)
}

/// The scanner returns flattened export pixels. Refuse any unexpected alpha.
fn encode_png(f: &Frame) -> Result<Vec<u8>, ScanFailure> {
    if f.px.len() > EXPORT_PNG_BYTES || f.px.chunks_exact(4).any(|p| p[3] != 255) {
        return Err(ScanFailure::InvalidImage);
    }
    crate::store::try_encode_png(f).ok_or(ScanFailure::Failed)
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

#[cold]
#[inline(never)]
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

#[cold]
#[inline(never)]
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
#[cold]
#[inline(never)]
pub fn scan_png(path: &Path, presets: &Presets, cancelled: &mut dyn FnMut() -> bool) -> ShotExport {
    if cancelled() {
        return ShotExport::CouldNotScan(ScanFailure::Cancelled);
    }
    match read_png(path) {
        Ok(copy) => scan_owned(copy, presets, cancelled, native_words),
        Err(err) => ShotExport::CouldNotScan(err),
    }
}

struct StagedDir {
    path: Option<PathBuf>,
    created: [bool; MAX_SHOTS],
    manifest: bool,
}

pub(crate) fn numbered_file(index: usize) -> [u8; 15] {
    let mut name = *b"00-redacted.png";
    name[0] += (index / 10) as u8;
    name[1] += (index % 10) as u8;
    name
}

impl StagedDir {
    fn new(parent: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stamp = crate::store::now_ms();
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
                Ok(()) => return Ok(Self { path: Some(path), created: [false; MAX_SHOTS], manifest: false }),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("unpublished staging path")
    }

    fn publish(mut self, dest: &Path) -> bool {
        if rename_new_directory(self.path(), dest) {
            self.path = None;
            true
        } else {
            false
        }
    }
}

impl Drop for StagedDir {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            for (i, _) in self.created.iter().enumerate().filter(|(_, created)| **created) {
                let name = numbered_file(i + 1);
                if let Ok(name) = std::str::from_utf8(&name) {
                    let _ = fs::remove_file(path.join(name));
                }
            }
            if self.manifest {
                let _ = fs::remove_file(path.join(MANIFEST));
            }
            // Only touch our tracked files. Never recursively remove data.
            let _ = fs::remove_dir(path);
        }
    }
}

#[cfg(windows)]
#[cold]
#[inline(never)]
fn rename_new_directory(src: &Path, dest: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::MoveFileW;
    use windows::core::PCWSTR;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain(std::iter::once(0)).collect::<Vec<_>>();
    let (src, dest) = (wide(src), wide(dest));
    // MoveFile, unlike MoveFileEx(REPLACE_EXISTING), does not replace an existing target.
    unsafe { MoveFileW(PCWSTR(src.as_ptr()), PCWSTR(dest.as_ptr())) }.is_ok()
}

#[cfg(target_os = "linux")]
fn rename_new_directory(src: &Path, dest: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let (Ok(src), Ok(dest)) = (std::ffi::CString::new(src.as_os_str().as_bytes()),
        std::ffi::CString::new(dest.as_os_str().as_bytes())) else { return false };
    // Atomically publish a complete directory and fail if the target appeared while scanning.
    let result = unsafe { libc::renameat2(libc::AT_FDCWD, src.as_ptr(), libc::AT_FDCWD,
        dest.as_ptr(), libc::RENAME_NOREPLACE) };
    result == 0
}

#[cfg(not(any(windows, target_os = "linux")))]
fn rename_new_directory(_: &Path, _: &Path) -> bool { false }

#[cold]
#[inline(never)]
pub(crate) fn batch_with_manifest(
    input: &[PathBuf],
    output: &Path,
    with_manifest: bool,
    mut scan_shot: impl FnMut(&Path) -> ShotExport,
    mut report: impl FnMut(usize, ShotStatus),
) -> Result<(), &'static str> {
    if input.is_empty() || input.len() > MAX_SHOTS {
        return Err("Choose 1 to 99 PNG screenshots.");
    }
    let parent = output.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = output.file_name().ok_or("Choose a new output directory.")?;
    let parent = if with_manifest {
        evidence::absolute(parent)?
    } else {
        std::path::absolute(parent).map_err(|_| "Choose an existing output parent directory.")?
    };
    let _parent_handles = if with_manifest { Some(evidence::checked_dir(&parent)?) } else { None };
    if !parent.is_dir() {
        return Err("Choose an existing output parent directory.");
    }
    let output = parent.join(name);
    match fs::symlink_metadata(&output) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        _ => return Err("Output directory already exists or could not be checked."),
    }
    let mut staging = StagedDir::new(&parent).map_err(|_| "Could not stage export in the output parent directory.")?;
    let mut failed = false;
    let mut manifest = with_manifest.then(Manifest::default);
    for (index, path) in input.iter().enumerate() {
        let shot = scan_shot(path);
        let status = shot.status();
        report(index + 1, status);
        let Some(frame) = shot.into_frame() else {
            failed = true;
            continue;
        };
        let bytes = encode_png(&frame).map_err(|_| "Could not encode the export. No output was published.")?;
        if let Some(m) = &mut manifest { m.record(&bytes, status)?; }
        let bytes_name = numbered_file(index + 1);
        let name = std::str::from_utf8(&bytes_name).map_err(|_| "Could not stage the export.")?;
        let mut file = File::options().write(true).create_new(true).open(staging.path().join(name))
            .map_err(|_| "Could not stage the export. No output was published.")?;
        staging.created[index] = true;
        file.write_all(&bytes).and_then(|()| file.sync_all()).map_err(|_| "Could not stage the export. No output was published.")?;
    }
    if failed {
        return Err("No export was published because at least one shot couldn't be scanned.");
    }
    if let Some(manifest) = manifest {
        let path = staging.path().join(MANIFEST);
        let mut file = File::options().write(true).create_new(true).open(&path)
            .map_err(|_| "Could not stage evidence manifest.")?;
        staging.manifest = true;
        file.write_all(manifest.encode()?.as_bytes()).and_then(|()| file.sync_all())
            .map_err(|_| "Could not write evidence manifest.")?;
        drop(file);
        // Use the same closed-set verifier that recipients can run before we publish.
        evidence::verify(staging.path())?;
    }
    if staging.publish(&output) { Ok(()) }
    else { Err("Could not publish atomically to a new directory. No output was published.") }
}

#[cfg(test)]
fn batch(
    input: &[PathBuf],
    output: &Path,
    scan: impl FnMut(&Path) -> ShotExport,
    report: impl FnMut(usize, ShotStatus),
) -> Result<(), &'static str> {
    batch_with_manifest(input, output, false, scan, report)
}

#[cfg(windows)]
fn scan_evidence(path: &Path, presets: &Presets) -> ShotExport {
    let frame = path.extension().and_then(|x| x.to_str()).filter(|x| x.eq_ignore_ascii_case("png"))
        .and_then(|_| evidence::read_input(path, EXPORT_PNG_BYTES, false).ok())
        .and_then(|bytes| decode_png(&bytes).ok());
    match frame {
        Some(frame) => scan_owned(frame, presets, &mut || false, native_words),
        None => ShotExport::CouldNotScan(ScanFailure::InvalidImage),
    }
}

/// Explicit standalone command; no source filenames, paths, or OCR words in the report.
#[cfg(windows)]
#[cold]
#[inline(never)]
pub fn cli(args: impl IntoIterator<Item = OsString>, with_manifest: bool) -> Result<(), &'static str> {
    let usage = if with_manifest {
        "Usage: --export-evidence --out NEW_DIR [--presets PATH] INPUT.png ..."
    } else {
        "Usage: --redact-pngs --out NEW_DIR [--presets PATH] INPUT.png ..."
    };
    let mut input = Vec::new();
    let mut output = None;
    let mut config = None;
    let mut options = true;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if options && arg == "--" {
            options = false;
        } else if options && (arg == "--out" || arg == "--presets") {
            let value = args.next().filter(|v| !v.is_empty()).ok_or(usage)?;
            let option = if arg == "--out" { &mut output } else { &mut config };
            if option.replace(PathBuf::from(value)).is_some() {
                return Err(usage);
            }
        } else if options && arg.to_str().is_some_and(|s| s.starts_with('-')) {
            return Err(usage);
        } else {
            input.push(PathBuf::from(arg));
        }
    }
    let output = output.ok_or(usage)?;
    use crate::preset_config;
    let implicit = config.is_none();
    let config = config.unwrap_or_else(|| crate::store::app_data().join(preset_config::FILE_NAME));
    let (presets, _) = if with_manifest {
        let bytes = evidence::read_input(&config, crate::redaction_presets::MAX_BYTES, implicit)?;
        preset_config::parse_loaded(&bytes)
    } else {
        if !implicit && !config.is_file() { return Err("Preset file could not be read."); }
        preset_config::load(&config)
    }.map_err(|_| "Preset file could not be loaded; check the line format.")?;
    batch_with_manifest(&input, &output, with_manifest, |path| {
        if with_manifest { scan_evidence(path, &presets) } else { scan_png(path, &presets, &mut || false) }
    }, |index, status| {
        if let ShotStatus::NeedsReview { mask_count } = status {
            crate::win::cli_line(&format!("Shot {index:02}: {} ({mask_count} masks)\n", status.label()), false);
        } else {
            crate::win::cli_line(&format!("Shot {index:02}: {}\n", status.label()), false);
        }
    })?;
    crate::win::cli_line("Review copies exported. Visually review every image before sharing.\n", false);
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
        let mut bad_crc = bytes.clone();
        *bad_crc.last_mut().unwrap() ^= 1;
        assert!(matches!(decode_png(&bad_crc), Err(ScanFailure::InvalidImage)));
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
        assert_eq!(crate::store::decode_png(&animated).unwrap().px, [3, 2, 1, 255]);

        let mut source = Vec::new();
        let mut encoder = png::Encoder::new(&mut source, 1, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.add_text_chunk("Comment".to_string(), "source-only fixture metadata".to_string()).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[1, 2, 3]).unwrap();
        writer.finish().unwrap();
        let output = encode_png(&decode_png(&source).unwrap()).unwrap();
        let reader = png::Decoder::new(std::io::Cursor::new(&output)).read_info().unwrap();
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
