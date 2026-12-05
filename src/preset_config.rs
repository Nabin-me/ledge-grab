//! Load the single local literal list and derive a versioned OCR policy identity.
use crate::redaction_presets::{MAX_BYTES, Presets};
#[cfg(not(windows))]
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::path::Path;

pub const FILE_NAME: &str = "redaction-presets.txt";

#[cold]
#[inline(never)]
pub fn load(path: &Path) -> Result<(Presets, String), String> {
    let bytes = match read_limited(path, MAX_BYTES) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return Err("Could not read redaction rules (UTF-8 file up to 32 KiB)".into()),
    };
    parse_loaded(&bytes)
}

pub(crate) fn parse_loaded(bytes: &[u8]) -> Result<(Presets, String), String> {
    // Both the parser and fingerprint use lines(), which treats CRLF as LF.
    let text = std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes))
        .map_err(|_| "Redaction rules must be UTF-8")?;
    let presets = Presets::parse(text).map_err(|e| e.to_string())?;
    // Change the version whenever built-in matching would suppress more old tokens.
    let mut canonical = b"ledge-ocr-redaction-v2\0".to_vec();
    // No literal rules are saved to SQLite; ignore edits to comments/blank lines.
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        canonical.extend_from_slice(line.as_bytes());
        canonical.push(b'\n');
    }
    Ok((presets, sha256_hex(&canonical)?))
}

/// Read exactly the observed file length, refusing both truncation and growth.
#[cold]
#[inline(never)]
pub(crate) fn read_limited(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let bounded_len = |meta: std::fs::Metadata| {
        let size = usize::try_from(meta.len()).ok().filter(|&n| n <= limit);
        size.filter(|_| meta.is_file()).ok_or(io::ErrorKind::InvalidData)
    };
    bounded_len(std::fs::metadata(path)?)?;
    let mut file = std::fs::File::open(path)?;
    let count = bounded_len(file.metadata()?)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(count).map_err(|_| io::ErrorKind::OutOfMemory)?;
    bytes.resize(count, 0);
    file.read_exact(&mut bytes)?;
    if file.read(&mut [0])? != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

pub(crate) fn sha256_hex(input: &[u8]) -> Result<String, &'static str> {
    let digest = sha256(input)?;
    let mut hex = [0u8; 64];
    let digits = b"0123456789abcdef";
    for (dst, b) in hex.chunks_exact_mut(2).zip(digest) {
        dst[0] = digits[(b >> 4) as usize];
        dst[1] = digits[(b & 15) as usize];
    }
    Ok(std::str::from_utf8(&hex).expect("hex is ASCII").into())
}

#[cfg(not(windows))]
fn sha256(input: &[u8]) -> Result<[u8; 32], &'static str> {
    Ok(Sha256::digest(input).into())
}

#[cfg(windows)]
fn sha256(input: &[u8]) -> Result<[u8; 32], &'static str> {
    use std::ffi::c_void;
    // Windows 10+ CNG SHA-256 pseudo-handle (BCRYPT_SHA256_ALG_HANDLE in the SDK).
    const SHA256: *mut c_void = 65usize as *mut c_void;
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptHash(
            algorithm: *mut c_void, secret: *const u8, secret_len: u32,
            input: *const u8, input_len: u32, output: *mut u8, output_len: u32,
        ) -> i32;
    }
    let size = u32::try_from(input.len()).map_err(|_| "Could not compute SHA-256")?;
    let mut out = [0; 32];
    let status = unsafe {
        BCryptHash(SHA256, std::ptr::null(), 0, input.as_ptr(), size, out.as_mut_ptr(), 32)
    };
    if status < 0 { Err("Could not compute SHA-256") } else { Ok(out) }
}

#[cfg(windows)]
pub fn edit_file(path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut f) => f.write_all(b"# One rule per line (name:, domain:, email:, or phrase:).\n# After saving, click Reload rules in Ledge Grab Settings. A rule change clears only OCR search terms.\n# name: Example Studio\n# domain: example.test\n# email: editor@example.test\n# phrase: Project Placeholder\n"),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_sha_matches_the_known_sha256_vector() {
        assert_eq!(sha256_hex(b"abc").unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn policy_identity_uses_rules_not_line_endings_comments_or_bom() {
        let temp = std::env::temp_dir().join(format!(
            "ledge-ocr-config-{}-{}.txt", std::process::id(), crate::store::now_ms()
        ));
        let empty = load(&temp).unwrap().1;
        std::fs::write(&temp, "# local\nphrase: Project Lantern\n").unwrap();
        let first = load(&temp).unwrap().1;
        assert_ne!(empty, first);
        std::fs::write(&temp, "\u{feff}# comment changed\r\n\r\nphrase: Project Lantern\r\n").unwrap();
        assert_eq!(load(&temp).unwrap().1, first);
        std::fs::write(&temp, "phrase: Project Birch\n").unwrap();
        assert_ne!(load(&temp).unwrap().1, first);
        std::fs::write(&temp, "unknown: Fictional\n").unwrap();
        assert!(load(&temp).is_err());
        std::fs::remove_file(temp).unwrap();
    }
}
