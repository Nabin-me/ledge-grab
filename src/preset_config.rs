//! Load the single local literal list and derive a versioned OCR policy identity.
use crate::redaction_presets::{MAX_BYTES, Presets};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

#[cfg(windows)]
pub const FILE_NAME: &str = "redaction-presets.txt";

pub fn load(path: &Path) -> Result<(Presets, String), String> {
    let mut bytes = Vec::new();
    match std::fs::File::open(path) {
        Ok(f) => {
            f.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes).map_err(|_| "Could not read redaction rules")?;
            if bytes.len() > MAX_BYTES {
                return Err("Redaction rules exceed 32 KiB".into());
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("Could not open redaction rules".into()),
    }
    // UTF-8 BOM is common in Windows editors; normalize CRLF for portable edits.
    let text = std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
        .map_err(|_| "Redaction rules must be UTF-8")?.replace("\r\n", "\n");
    let presets = Presets::parse(&text).map_err(|e| e.to_string())?;
    let mut digest = Sha256::new();
    // Change the version whenever built-in matching would suppress more old tokens.
    digest.update(b"ledge-ocr-redaction-v2\0");
    // No literal rules are saved to SQLite; ignore edits to comments/blank lines.
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        digest.update(line.as_bytes());
        digest.update(b"\n");
    }
    Ok((presets, format!("{:x}", digest.finalize())))
}

#[cfg(windows)]
pub fn edit_file(path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut f) => f.write_all(b"# One rule per line (name:, domain:, email:, or phrase:).\n# Restart Ledge Grab after saving. A rule change clears only OCR search terms.\n# name: Example Studio\n# domain: example.test\n# email: editor@example.test\n# phrase: Project Placeholder\n"),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
