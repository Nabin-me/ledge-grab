//! Offline, bounded v1 evidence package. No paths or OCR text enter the manifest.
use crate::{export_redaction::{MAX_SHOTS, ShotStatus, numbered_file}, preset_config::sha256_hex, store::EXPORT_PNG_BYTES};
use std::{fs::{self, File, OpenOptions}, io::Read, path::{Component, Path, PathBuf}};

pub(crate) const MANIFEST: &str = "manifest.json";
const HEAD: &str = r#"{"schema_version":1,"pages":["#;
const MAX_MANIFEST: usize = 24 * 1024;
const INVALID: &str = "Malformed or unsupported evidence manifest.";
type Result<T> = std::result::Result<T, &'static str>;

struct Page {
    bytes: usize,
    sha: String,
    status: &'static str,
}

#[derive(Default)]
pub(crate) struct Manifest(Vec<Page>);

impl Manifest {
    pub(crate) fn record(&mut self, bytes: &[u8], status: ShotStatus) -> Result<()> {
        if bytes.is_empty() || bytes.len() > EXPORT_PNG_BYTES || self.0.len() >= MAX_SHOTS {
            return Err("Evidence page exceeds the export bounds.");
        }
        let status = match status {
            ShotStatus::Scanned => "scanned",
            ShotStatus::NeedsReview { .. } => "needs_review",
            ShotStatus::CouldNotScan(_) => return Err("Cannot record an unscanned evidence page."),
        };
        self.0.push(Page { bytes: bytes.len(), sha: sha256_hex(bytes)?, status });
        Ok(())
    }

    pub(crate) fn encode(&self) -> Result<String> {
        use std::fmt::Write;
        if self.0.is_empty() { return Err(INVALID); }
        let mut out = format!("{HEAD}\n");
        for (i, page) in self.0.iter().enumerate() {
            let name = numbered_file(i + 1);
            let name = std::str::from_utf8(&name).map_err(|_| INVALID)?;
            if i != 0 { out.push_str(",\n"); }
            write!(out, r#"{{"order":{},"filename":"{}","bytes":{},"sha256":"{}","status":"{}","coverage":"unknown"}}"#,
                i + 1, name, page.bytes, page.sha, page.status).map_err(|_| INVALID)?;
        }
        out.push_str("\n]}\n");
        Ok(out)
    }
}

// V1 is a closed, canonical JSON grammar, not general JSON. Compare literal
// keys/positions and require the entire record to be consumed. No duplicate
// keys, escapes, free-form strings, alternate filenames or arbitrary numbers.
fn parse_page(line: &str, position: usize) -> Result<Page> {
    let i = position.to_string();
    let name = numbered_file(position);
    let name = std::str::from_utf8(&name).map_err(|_| INVALID)?;
    let rest = line.strip_prefix(r#"{"order":"#)
        .and_then(|s| s.strip_prefix(&i))
        .and_then(|s| s.strip_prefix(r#","filename":""#))
        .and_then(|s| s.strip_prefix(name))
        .and_then(|s| s.strip_prefix(r#"","bytes":"#)).ok_or(INVALID)?;
    let (bytes, rest) = rest.split_once(r#","sha256":""#).ok_or(INVALID)?;
    if bytes.is_empty() || bytes.starts_with('0') || !bytes.bytes().all(|c| c.is_ascii_digit()) {
        return Err(INVALID);
    }
    let bytes = bytes.parse::<usize>().ok().filter(|&n| n <= EXPORT_PNG_BYTES).ok_or(INVALID)?;
    let (sha, rest) = rest.split_once(r#"","status":""#).ok_or(INVALID)?;
    if sha.len() != 64 || !sha.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
        return Err(INVALID);
    }
    let status = match rest.strip_suffix(r#"","coverage":"unknown"}"#).ok_or(INVALID)? {
        "scanned" => "scanned",
        "needs_review" => "needs_review",
        _ => return Err(INVALID),
    };
    Ok(Page { bytes, sha: sha.to_owned(), status })
}

fn parse(raw: &[u8]) -> Result<Vec<Page>> {
    let mut lines = std::str::from_utf8(raw).map_err(|_| INVALID)?.lines();
    if lines.next() != Some(HEAD) || lines.next_back() != Some("]}") { return Err(INVALID); }
    let mut out = Vec::new();
    let mut rows = lines.peekable();
    while let Some(line) = rows.next() {
        if out.len() == MAX_SHOTS { return Err(INVALID); }
        let line = if rows.peek().is_some() { line.strip_suffix(',').ok_or(INVALID)? } else { line };
        out.push(parse_page(line, out.len() + 1)?);
    }
    if out.is_empty() { return Err(INVALID); }
    Ok(out)
}

fn redirected(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
    }
    #[cfg(not(windows))]
    { meta.file_type().is_symlink() }
}

#[cfg(windows)]
fn local_volume(path: &Path) -> bool {
    use std::path::Prefix;
    use windows::{Win32::Storage::FileSystem::GetDriveTypeW, core::PCWSTR};
    let Some(Component::Prefix(p)) = path.components().next() else { return false };
    let drive = match p.kind() {
        Prefix::Disk(d) | Prefix::VerbatimDisk(d) => d,
        _ => return false, // UNC, devices, or a non-drive namespace.
    };
    let root = [drive as u16, b':' as u16, b'\\' as u16, 0];
    // Removable, fixed, optical or RAM disk. Not mapped network drives.
    matches!(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }, 2 | 3 | 5 | 6)
}

#[cfg(windows)]
fn open_no_redirect(path: &Path, directory: bool) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let mut options = OpenOptions::new();
    options.read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    if directory {
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0);
    } else {
        options.share_mode(FILE_SHARE_READ.0);
    }
    options.open(path)
}

#[cfg(unix)]
fn open_no_redirect(path: &Path, directory: bool) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | if directory { libc::O_DIRECTORY } else { 0 })
        .open(path)
}

pub(crate) fn absolute(path: &Path) -> Result<PathBuf> {
    // In particular reject unexpected parent components rather than following a
    // lexical ".." across a symlink or a mount.
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Parent components are not allowed in evidence paths.");
    }
    let path = std::path::absolute(path).map_err(|_| "Invalid evidence path.")?;
    #[cfg(windows)]
    if !local_volume(&path) {
        return Err("Evidence paths must use a local drive.");
    }
    Ok(path)
}

/// Inspect each directory hop, root first. Keep the directory handles for
/// the operation; on Windows share-delete is off, so hops cannot be renamed
/// or replaced under us. The leaf is opened separately without following it.
fn directory_chain(path: &Path, allow_missing: bool) -> Result<Option<Vec<File>>> {
    let mut chain = path.ancestors().filter(|p| p.has_root()).collect::<Vec<_>>();
    chain.reverse();
    let mut handles = Vec::new();
    for dir in chain {
        let handle = match open_no_redirect(dir, true) {
            Ok(handle) => handle,
            Err(error) if allow_missing && error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("Evidence directory missing or redirected."),
        };
        let meta = handle.metadata().map_err(|_| "Could not inspect evidence directory.")?;
        if !meta.is_dir() || redirected(&meta) {
            return Err("Evidence directory is not a regular directory or is redirected.");
        }
        handles.push(handle);
    }
    if handles.is_empty() { return Err("Invalid evidence directory."); }
    Ok(Some(handles))
}

pub(crate) fn checked_dir(path: &Path) -> Result<Vec<File>> {
    directory_chain(path, false)?.ok_or("Evidence directory missing.")
}

fn regular_leaf(path: &Path) -> Result<File> {
    let meta = fs::symlink_metadata(path).map_err(|_| "Evidence file missing or unreadable.")?;
    if !meta.is_file() || redirected(&meta) { return Err("Evidence file is not a regular file or is redirected."); }
    let file = open_no_redirect(path, false).map_err(|_| "Evidence file missing, busy or redirected.")?;
    let meta = file.metadata().map_err(|_| "Could not inspect evidence file.")?;
    if !meta.is_file() || redirected(&meta) { return Err("Evidence file is not a regular file or is redirected."); }
    Ok(file)
}

#[cfg(windows)]
pub(crate) fn read_input(path: &Path, limit: usize, allow_missing: bool) -> Result<Vec<u8>> {
    let path = absolute(path)?;
    let parent = path.parent().ok_or("Invalid evidence input.")?;
    let Some(_directories) = directory_chain(parent, allow_missing)? else { return Ok(Vec::new()); };
    if allow_missing && fs::symlink_metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Ok(Vec::new());
    }
    read_leaf(&path, limit, None)
}

pub(crate) fn read_leaf(path: &Path, limit: usize, exact: Option<usize>) -> Result<Vec<u8>> {
    let mut file = regular_leaf(path)?;
    let size = file.metadata().ok().and_then(|m| usize::try_from(m.len()).ok())
        .filter(|&n| n <= limit && exact.is_none_or(|want| n == want))
        .ok_or("Evidence file length does not match or exceeds the limit.")?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(|_| "Not enough memory to read evidence file.")?;
    bytes.resize(size, 0);
    file.read_exact(&mut bytes).map_err(|_| "Evidence file changed or could not be read.")?;
    if file.read(&mut [0]).ok() != Some(0) { return Err("Evidence file changed while reading."); }
    Ok(bytes)
}

fn check_names(dir: &Path, count: usize) -> Result<()> {
    let mut seen_manifest = false;
    let mut seen_pages = [false; MAX_SHOTS];
    let entries = fs::read_dir(dir).map_err(|_| "Could not list evidence directory.")?;
    for entry in entries {
        let entry = entry.map_err(|_| "Could not list evidence directory.")?;
        let name = entry.file_name();
        let name = name.to_str().ok_or("Unexpected file in evidence directory.")?;
        if name == MANIFEST && !seen_manifest {
            seen_manifest = true;
            continue;
        }
        let b = name.as_bytes();
        if b.len() == 15 && b[0].is_ascii_digit() && b[1].is_ascii_digit() {
            let n = usize::from(b[0] - b'0') * 10 + usize::from(b[1] - b'0');
            if (1..=count).contains(&n) && b == numbered_file(n) && !seen_pages[n - 1] {
                seen_pages[n - 1] = true;
                continue;
            }
        }
        return Err("Unexpected file in evidence directory.");
    }
    if !seen_manifest || seen_pages[..count].contains(&false) { return Err("Evidence directory is missing a required file."); }
    Ok(())
}

#[cold]
#[inline(never)]
pub(crate) fn verify(directory: &Path) -> Result<usize> {
    let dir = absolute(directory)?;
    let _directories = checked_dir(&dir)?;
    let manifest_path = dir.join(MANIFEST);
    let raw = read_leaf(&manifest_path, MAX_MANIFEST, None)?;
    let pages = parse(&raw)?;
    check_names(&dir, pages.len())?;
    for (i, page) in pages.iter().enumerate() {
        let name = numbered_file(i + 1);
        let name = std::str::from_utf8(&name).map_err(|_| INVALID)?;
        let bytes = read_leaf(&dir.join(name), EXPORT_PNG_BYTES, Some(page.bytes))?;
        if sha256_hex(&bytes)? != page.sha { return Err("Evidence page SHA-256 does not match."); }
    }
    check_names(&dir, pages.len())?;
    if read_leaf(&manifest_path, MAX_MANIFEST, Some(raw.len()))? != raw {
        return Err("Evidence manifest changed while verifying.");
    }
    Ok(pages.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{export_redaction::{ScanFailure, ShotExport, batch_with_manifest}, frame::Frame};

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().canonicalize().unwrap().join(format!("lg-evidence-{}-{}-{}",
                std::process::id(), crate::store::now_ms(), NEXT.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    fn frame(value: u8) -> Frame {
        Frame { w: 2, h: 2, px: [value, value, value, 255].repeat(4) }
    }

    fn write_bundle(root: &Path) -> PathBuf {
        let first = root.join("Secret first.png");
        let second = root.join("Confidential second.png");
        let original = crate::store::encode_png(&frame(123));
        fs::write(&first, &original).unwrap();
        fs::write(&second, &original).unwrap();
        let dest = root.join("bundle");
        let mut outcomes = Vec::new();
        batch_with_manifest(&[first.clone(), second.clone()], &dest, true, |p| {
            if p == first {
                ShotExport::Scanned { frame: frame(123) }
            } else {
                ShotExport::NeedsReview { frame: frame(0), mask_count: 1 }
            }
        }, |index, status| outcomes.push((index, status))).unwrap();
        assert_eq!(fs::read(first).unwrap(), original);
        assert_eq!(fs::read(second).unwrap(), original);
        assert_eq!(outcomes, [(1, ShotStatus::Scanned), (2, ShotStatus::NeedsReview { mask_count: 1 })]);
        dest
    }

    #[test]
    fn exact_bytes_order_and_status_of_export_copies() {
        let root = Temp::new();
        let dest = write_bundle(&root.0);
        let raw = fs::read(dest.join(MANIFEST)).unwrap();
        assert_eq!(verify(&dest), Ok(2));
        let pages = parse(&raw).unwrap();
        assert_eq!(pages.iter().map(|p| p.status).collect::<Vec<_>>(), ["scanned", "needs_review"]);
        let masked_bytes = fs::read(dest.join("02-redacted.png")).unwrap();
        assert_eq!(crate::store::decode_png(&masked_bytes).unwrap().px, frame(0).px);
        assert_eq!(pages[1].sha, sha256_hex(&masked_bytes).unwrap());
        let text = String::from_utf8(raw).unwrap();
        assert!(text.contains(r#""coverage":"unknown""#));
        for name in ["Secret first", "Confidential second", "safe"] { assert!(!text.contains(name)); }
    }

    #[test]
    fn modified_missing_extra_and_renamed_pages_fail_verification() {
        let root = Temp::new();
        let dest = write_bundle(&root.0);
        let page = dest.join("01-redacted.png");
        let have = fs::read(&page).unwrap();
        let mut changed = have.clone();
        *changed.last_mut().unwrap() ^= 1;
        fs::write(&page, changed).unwrap();
        assert_eq!(verify(&dest), Err("Evidence page SHA-256 does not match."));
        fs::write(&page, &have).unwrap();
        let extra = dest.join("03-redacted.png");
        fs::write(&extra, &have).unwrap();
        assert!(verify(&dest).is_err());
        fs::remove_file(extra).unwrap();
        let renamed = dest.join("wrong.png");
        fs::rename(&page, &renamed).unwrap();
        assert!(verify(&dest).is_err());
        fs::remove_file(&renamed).unwrap();
        assert!(verify(&dest).is_err());
        fs::write(&page, &have).unwrap();
        let extra = dest.join("extra");
        fs::create_dir(&extra).unwrap();
        assert!(verify(&dest).is_err());
        fs::remove_dir(extra).unwrap();
        assert_eq!(verify(&dest), Ok(2));
        assert_eq!(fs::read(page).unwrap(), have);
    }

    #[test]
    fn malformed_unknown_and_duplicate_keys_are_not_interpreted() {
        let root = Temp::new();
        let dest = write_bundle(&root.0);
        let raw = fs::read_to_string(dest.join(MANIFEST)).unwrap();
        let crlf = raw.replace('\n', "\r\n");
        assert!(parse(crlf.as_bytes()).is_ok());
        let lines: Vec<_> = raw.lines().collect();
        let swapped = format!("{}\n{},\n{}\n{}\n", lines[0], lines[2],
            lines[1].strip_suffix(',').unwrap(), lines[3]);
        for invalid in [
            swapped,
            raw.replace(r#""schema_version":1"#, r#""schema_version":1,"schema_version":1"#),
            raw.replace(r#""schema_version":1"#, r#""schema_version":2"#),
            raw.replace(r#""order":1"#, r#""order":1,"order":1"#),
            raw.replace(r#""status":"scanned""#, r#""status":"scanned","status":"scanned""#),
            raw.replace("02-redacted.png", "01-redacted.png"),
            raw.replace("01-redacted.png", "../outside.png"),
            raw.replace(r#""coverage":"unknown""#, r#""coverage":"complete""#),
            raw.replacen(r#""bytes":"#, r#""bytes":0"#, 1),
        ] {
            assert!(parse(invalid.as_bytes()).is_err(), "{invalid}");
        }
    }

    #[test]
    fn failed_scan_or_late_destination_collision_leaves_no_staged_files() {
        let root = Temp::new();
        let dest = root.0.join("bundle");
        let input = [PathBuf::from("one.png"), PathBuf::from("two.png")];
        let fail = batch_with_manifest(&input, &dest, true, |p| {
            if p == Path::new("one.png") { ShotExport::Scanned { frame: frame(17) } }
            else { ShotExport::CouldNotScan(ScanFailure::Failed) }
        }, |_, _| {});
        assert!(fail.is_err());
        assert!(!dest.exists());
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);

        let collide = batch_with_manifest(&input[..1], &dest, true, |_| {
            fs::create_dir(&dest).unwrap();
            fs::write(dest.join("keep"), b"do not replace").unwrap();
            ShotExport::Scanned { frame: frame(17) }
        }, |_, _| {});
        assert!(collide.is_err());
        assert_eq!(fs::read(dest.join("keep")).unwrap(), b"do not replace");
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn redirected_bundle_ancestor_manifest_and_page_all_fail() {
        use std::os::unix::fs::symlink;
        let root = Temp::new();
        let dest = write_bundle(&root.0);
        let alias = root.0.join("alias");
        symlink(&dest, &alias).unwrap();
        assert!(verify(&alias).is_err());
        fs::remove_file(&alias).unwrap();
        symlink(&root.0, &alias).unwrap();
        assert!(verify(&alias.join("bundle")).is_err());
        for name in ["02-redacted.png", MANIFEST] {
            let path = dest.join(name);
            let other = root.0.join(name);
            fs::rename(&path, &other).unwrap();
            symlink(&other, &path).unwrap(); // right bytes, wrong object
            assert!(verify(&dest).is_err());
            fs::remove_file(&path).unwrap();
            fs::rename(other, path).unwrap();
        }
        assert_eq!(verify(&dest), Ok(2));
    }
}
