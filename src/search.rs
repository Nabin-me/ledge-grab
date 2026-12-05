//! Local, disposable OCR shelf index. Only this module can produce indexable text.
use crate::{ocr::Word, redaction_presets::Presets, secrets};
use rusqlite::{Connection, params};

const ENABLED_SQL: &str = "coalesce((SELECT v FROM kv WHERE k='ocr_search_enabled'), '1') = '1'";
pub struct SanitizedText(String);

impl SanitizedText {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Store terms, not transcripts or bounding boxes. If a detected span touches
/// a word, drop the entire word instead of leaving a fragment of a credential.
#[cfg(test)]
pub fn sanitize(words: &[Word]) -> SanitizedText {
    sanitize_with_presets(words, &Presets::default())
}

#[inline(never)]
pub fn sanitize_with_presets(words: &[Word], presets: &Presets) -> SanitizedText {
    let hidden = secrets::sensitive_words(words, presets);
    let mut terms = String::new();
    for (word, hide) in words.iter().zip(hidden) {
        if !hide && !word.text.is_empty() {
            if !terms.is_empty() {
                terms.push(' ');
            }
            terms.push_str(&word.text);
        }
    }
    SanitizedText(terms)
}

/// Run after the shelf's normal schema is ready, before any deletion.
pub fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "PRAGMA secure_delete=ON;
         CREATE VIRTUAL TABLE IF NOT EXISTS shelf_ocr USING fts5(
             terms, content='', contentless_delete=1, detail=none
         );
         CREATE TRIGGER IF NOT EXISTS shelf_ocr_delete AFTER DELETE ON items
         BEGIN DELETE FROM shelf_ocr WHERE rowid=OLD.id; END;",
    )
}

/// Search data is derived and may have been screened by an obsolete policy.
#[cfg(any(windows, test))]
#[cold]
#[inline(never)]
pub fn apply_redaction_policy(db: &Connection, policy: &str) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;
    let previous: Option<String> = db.query_row(
        "SELECT v FROM kv WHERE k='ocr_redaction_policy'", [], |r| r.get(0),
    ).optional()?;
    if previous.as_deref() == Some(policy) {
        return Ok(());
    }
    let tx = db.unchecked_transaction()?;
    tx.execute("INSERT INTO shelf_ocr(shelf_ocr) VALUES('delete-all')", [])?;
    tx.execute(
        "INSERT INTO kv(k,v) VALUES('ocr_redaction_policy',?1)
         ON CONFLICT(k) DO UPDATE SET v=excluded.v", [policy],
    )?;
    tx.commit()?;
    let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    Ok(())
}

pub fn enabled(db: &Connection) -> rusqlite::Result<bool> {
    let query = ["SELECT ", ENABLED_SQL].concat();
    db.prepare_cached(&query)?.query_row([], |r| r.get(0))
}

/// Turning indexing off and clearing it are a single transaction. This
/// doesn't change source images or promise forensic erasure of backups.
pub fn set_enabled(db: &mut Connection, on: bool) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO kv(k,v) VALUES('ocr_search_enabled',?1)
         ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        [if on { "1" } else { "0" }],
    )?;
    if !on {
        // FTS5 delete-all removes the term index itself, not just its rows'
        // visibility. SQLite secure_delete applies to the freed DB space.
        tx.execute("INSERT INTO shelf_ocr(shelf_ocr) VALUES('delete-all')", [])?;
    }
    tx.commit()?;
    if !on {
        // Best effort: an active reader may pin the WAL. This is not needed
        // for the logical wipe, and a busy checkpoint must not undo it.
        let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    }
    Ok(())
}

/// Valid scans that produced no safe text still get an empty row. Unavailable
/// and failed scans should not call this, so manual backfill can retry them.
pub fn put(db: &mut Connection, id: i64, body: &SanitizedText) -> rusqlite::Result<bool> {
    let query = [
        "INSERT OR REPLACE INTO shelf_ocr(rowid,terms)
         SELECT id,?2 FROM items WHERE id=?1 AND kind=0 AND ",
        ENABLED_SQL,
    ]
    .concat();
    Ok(db.prepare_cached(&query)?.execute(params![id, &body.0])? != 0)
}

/// One pass even for a large shelf; the caller still filters out unsaved shots.
#[cfg(windows)]
pub fn unindexed(db: &Connection) -> rusqlite::Result<Vec<i64>> {
    let mut q = db.prepare_cached(
        "SELECT i.id FROM items i WHERE i.kind=0
         AND NOT EXISTS(SELECT 1 FROM shelf_ocr WHERE rowid=i.id)
         ORDER BY i.created DESC, i.id DESC",
    )?;
    q.query_map([], |r| r.get(0))?.collect()
}

#[cfg(test)]
fn indexed(db: &Connection, id: i64) -> rusqlite::Result<bool> {
    db.prepare_cached("SELECT EXISTS(SELECT 1 FROM shelf_ocr WHERE rowid=?1)")?
        .query_row([id], |r| r.get(0))
}

#[cfg(test)]
fn count(db: &Connection) -> rusqlite::Result<i64> {
    db.prepare_cached("SELECT count(*) FROM shelf_ocr")?.query_row([], |r| r.get(0))
}

// unicode61 keeps these diacritics *inside* a token and folds them itself.
// Match SQLite's sqlite3Fts5UnicodeIsdiacritic mask, without changing the index
// or pulling in a second Unicode normalization table.
fn fts_diacritic(ch: char) -> bool {
    let bit = (ch as u32).wrapping_sub(0x300);
    bit < 50 && (0x0003_61f8_0802_9fdf_u64 >> bit) & 1 != 0
}

/// The input is plain words, never raw MATCH syntax. A prefix on each word
/// lets a partially typed query find a hit without a second prefix index.
fn match_query(query: &str) -> String {
    let mut out = String::new();
    for word in query.split(|ch: char| !ch.is_alphanumeric() && !fts_diacritic(ch))
        .map(|s| s.trim_start_matches(fts_diacritic)).filter(|s| !s.is_empty()).take(12)
    {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push('"');
        out.extend(word.chars().take(64));
        out.push_str("\"*");
    }
    out
}

pub fn find(db: &Connection, query: &str, hidden: bool) -> rusqlite::Result<Vec<i64>> {
    let terms = match_query(query);
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let sql = [
        "SELECT i.id FROM shelf_ocr JOIN items i ON i.id=shelf_ocr.rowid
         WHERE shelf_ocr MATCH ?1 AND i.kind=0 AND i.hidden=?2 AND ",
        ENABLED_SQL,
        " ORDER BY i.pinned DESC, i.ord DESC, i.id DESC",
    ]
    .concat();
    let mut q = db.prepare_cached(&sql)?;
    q.query_map(params![terms, hidden], |r| r.get(0))?.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE kv(k TEXT PRIMARY KEY,v TEXT NOT NULL);
             CREATE TABLE items(
                 id INTEGER PRIMARY KEY,kind INTEGER NOT NULL,hidden INTEGER NOT NULL,
                 pinned INTEGER NOT NULL,ord REAL NOT NULL
             );
             INSERT INTO items VALUES (11,0,0,0,1),(12,0,1,1,2),(13,2,0,0,3),(14,0,0,0,4);",
        ).unwrap();
        init(&db).unwrap();
        db
    }

    fn line(s: &str) -> SanitizedText {
        sanitize(&s.split_whitespace().map(|t| Word {
            text: t.into(), r: [0.; 4], line: 0,
        }).collect::<Vec<_>>())
    }

    #[test]
    fn punctuation_is_literal_and_hidden_requires_hidden_filter() {
        let mut db = fixture();
        assert!(enabled(&db).unwrap());
        let text = line("Deadline Saturday near Lahore");
        assert!(put(&mut db, 11, &text).unwrap());
        assert!(put(&mut db, 12, &text).unwrap());
        assert!(!put(&mut db, 13, &text).unwrap()); // Clips aren't OCR shots.
        assert!(!put(&mut db, 404, &text).unwrap()); // Shot expired while OCR ran.
        assert_eq!(find(&db, "\"dead: Satur(", false).unwrap(), [11]);
        assert_eq!(find(&db, "DEAD", true).unwrap(), [12]);
        assert!(find(&db, "!*()", false).unwrap().is_empty());
        assert!(find(&db, "deadline OR absent", false).unwrap().is_empty());
        assert_eq!(match_query(&"a ".repeat(120)).split_whitespace().count(), 12);
    }

    #[test]
    fn existing_unicode61_index_accepts_decomposed_queries() {
        let mut db = fixture();
        // Use the unchanged schema and ordinary OCR index writer.
        assert!(put(&mut db, 11, &line("Noël Montréal")).unwrap());
        assert!(put(&mut db, 12, &line("Noe\u{308}l Montre\u{301}al")).unwrap());
        for query in ["Noël", "Noe\u{308}l", "NOE\u{308}L", "Noel", "Noe\u{308}", "Noe\u{308}l Montre\u{301}al"] {
            assert_eq!(find(&db, query, false).unwrap(), [11], "{query}");
            assert_eq!(find(&db, query, true).unwrap(), [12], "{query}");
        }
        assert!(find(&db, "\u{308}", false).unwrap().is_empty());
        assert!(find(&db, "Noe\u{308}l absent", false).unwrap().is_empty());
        assert_eq!(match_query("\u{308} noel + mont"), "\"noel\"* \"mont\"*");
    }

    #[test]
    fn discard_entire_secret_words_and_keep_other_lines() {
        let mut db = fixture();
        let mut words: Vec<_> = [
            "Contact", "ada", "@", "studio", ".", "example", "for", "Screening",
            "Key:", "secretnameX122",
        ].into_iter().enumerate().map(|(i, text)| Word {
            text: text.into(), r: [0.; 4], line: usize::from(i >= 8),
        }).collect();
        words.insert(1, Word { text: String::new(), r: [0.; 4], line: 0 });
        let safe = sanitize(&words);
        assert!(!safe.is_empty());
        assert!(put(&mut db, 11, &safe).unwrap());
        for fragment in ["ada", "studio", "example", "secretnamex122"] {
            assert!(find(&db, fragment, false).unwrap().is_empty(), "{fragment}");
        }
        assert_eq!(find(&db, "contact screening", false).unwrap(), [11]);
        // No transcript is recoverable from the FTS content column.
        let body: Option<String> = db.query_row(
            "SELECT terms FROM shelf_ocr WHERE rowid=11", [], |r| r.get(0),
        ).unwrap();
        assert_eq!(body, None);
    }

    #[test]
    fn drops_split_secret_suffix() {
        let words = [
            ("Demo", 0., 28.), ("sk-test_1234fakeABCD", 40., 125.),
            ("xyz", 166., 18.), ("invoice", 196., 42.),
        ].map(|(text, x, w)| Word {text: text.into(), r: [x, 0., w, 12.], line: 0});
        assert_eq!(sanitize(&words).0, "Demo invoice");
    }

    #[test]
    fn custom_domain_and_phrase_are_excluded_from_the_index() {
        let mut db = fixture();
        let presets = Presets::parse("domain: northlight.example\nphrase: Project Lantern").unwrap();
        let words = ["Outline", "PROJECT", "LANTERN", "portal", ".", "northlight", ".", "example"]
            .into_iter().map(|text| Word { text: text.into(), line: 0, r: [0.; 4] }).collect::<Vec<_>>();
        let sanitized = sanitize_with_presets(&words, &presets);
        assert!(put(&mut db, 11, &sanitized).unwrap());
        assert_eq!(find(&db, "outline", false).unwrap(), [11]);
        for term in ["project", "lantern", "portal", "northlight", "example"] {
            assert!(find(&db, term, false).unwrap().is_empty());
        }
    }

    #[test]
    fn upgraded_policy_clears_obsolete_terms_without_touching_shelf() {
        let mut db = fixture();
        // Stage what slice 1 would have stored for a split label/value.
        put(&mut db, 11, &line("ordinary hiddenvalue")).unwrap();
        assert_eq!(find(&db, "hiddenvalue", false).unwrap(), [11]);
        apply_redaction_policy(&db, "v2-config-a").unwrap();
        assert!(find(&db, "hiddenvalue", false).unwrap().is_empty());
        assert!(!indexed(&db, 11).unwrap());
        assert_eq!(db.query_row("SELECT count(*) FROM items", [], |r| r.get::<_, i64>(0)).unwrap(), 4);
        assert!(enabled(&db).unwrap());
        let words = ["Password:", "hiddenvalue", "ordinary"].into_iter().enumerate()
            .map(|(line, text)| Word { text: text.into(), line, r: [20., 20. * line as f32, 80., 14.] })
            .collect::<Vec<_>>();
        put(&mut db, 11, &sanitize(&words)).unwrap();
        apply_redaction_policy(&db, "v2-config-a").unwrap();
        assert_eq!(find(&db, "ordinary", false).unwrap(), [11]);
        assert!(find(&db, "hiddenvalue", false).unwrap().is_empty());
        set_enabled(&mut db, false).unwrap();
        apply_redaction_policy(&db, "v2-config-b").unwrap();
        assert!(!enabled(&db).unwrap());
    }

    #[test]
    fn upsert_blank_delete_and_toggle_are_consistent() {
        let mut db = fixture();
        assert!(!indexed(&db, 11).unwrap());
        put(&mut db, 11, &line("original")).unwrap();
        put(&mut db, 11, &line("replacement")).unwrap();
        assert_eq!(count(&db).unwrap(), 1);
        assert!(find(&db, "original", false).unwrap().is_empty());
        assert_eq!(find(&db, "replacement", false).unwrap(), [11]);
        put(&mut db, 14, &sanitize(&[])).unwrap();
        assert!(indexed(&db, 14).unwrap());
        db.execute("DELETE FROM items WHERE id=11", []).unwrap();
        assert!(!indexed(&db, 11).unwrap());
        assert_eq!(count(&db).unwrap(), 1);
        set_enabled(&mut db, false).unwrap();
        init(&db).unwrap();
        assert!(!enabled(&db).unwrap());
        assert_eq!(count(&db).unwrap(), 0);
        assert!(!put(&mut db, 14, &line("blocked")).unwrap());
        set_enabled(&mut db, true).unwrap();
        assert!(enabled(&db).unwrap());
        assert!(!indexed(&db, 14).unwrap());
        assert!(find(&db, "blocked", false).unwrap().is_empty());
    }
}
