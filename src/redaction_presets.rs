//! Typed local literals for the disclosure scanner. No regex syntax or payload logging.
use std::{fmt, ops::Range};

pub(crate) const MAX_BYTES: usize = 32 * 1024;
const MAX_RULES: usize = 128;
const MAX_TERM_CHARS: usize = 192;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind { Text, Domain, Email }

#[derive(Clone, PartialEq, Eq)]
struct Rule {
    kind: Kind,
    literal: String,
}

#[derive(Clone, Default)]
pub struct Presets(Vec<Rule>);

impl fmt::Debug for Presets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Presets").field("rule_count", &self.len()).finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    note: &'static str,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 { write!(f, "{}", self.note) } else { write!(f, "Line {}: {}", self.line, self.note) }
    }
}
impl std::error::Error for ParseError {}

impl Presets {
    /// UTF-8 text: one name:, phrase:, domain:, or email: per line.
    /// Blank lines and lines starting with # are ignored.
    #[cold]
    #[inline(never)]
    pub fn parse(input: &str) -> Result<Self, ParseError> {
        if input.len() > MAX_BYTES {
            return Err(ParseError { line: 0, note: "The redaction rules file is larger than 32 KiB." });
        }
        let mut rules = Vec::new();
        let input = input.strip_prefix('\u{feff}').unwrap_or(input);
        for (line, value) in input.lines().enumerate() {
            let text = value.trim();
            if text.is_empty() || text.starts_with('#') { continue; }
            let err = |note| ParseError { line: line + 1, note };
            let (kind, value) = text.split_once(':').ok_or_else(|| err("Expected name:, phrase:, domain:, or email:."))?;
            let value = value.trim();
            let kind = if kind.trim().eq_ignore_ascii_case("name") || kind.trim().eq_ignore_ascii_case("phrase") {
                Kind::Text
            } else if kind.trim().eq_ignore_ascii_case("domain") {
                Kind::Domain
            } else if kind.trim().eq_ignore_ascii_case("email") {
                Kind::Email
            } else {
                return Err(err("Unknown redaction rule type."));
            };
            if !value.chars().any(char::is_alphanumeric)
                || value.chars().count() > MAX_TERM_CHARS
                || value.chars().any(|c| c.is_control() && c != '\t')
            {
                return Err(err("Use a nonempty literal of at most 192 characters."));
            }
            let literal = Normalized::new(value).text;
            match kind {
                Kind::Domain if !host(&literal) => return Err(err("Use a bare domain, without a scheme, wildcard or path.")),
                Kind::Email => {
                    let valid = literal.split_once('@').is_some_and(|(addr, domain)| {
                        !addr.is_empty() && !addr.starts_with('.') && !addr.ends_with('.')
                            && !addr.contains("..") && addr.chars().all(address_char) && host(domain)
                    });
                    if !valid { return Err(err("Use one complete email address.")); }
                }
                _ => {}
            }
            let rule = Rule { kind, literal };
            if !rules.contains(&rule) {
                if rules.len() == MAX_RULES { return Err(err("Use at most 128 distinct rules.")); }
                rules.push(rule);
            }
        }
        Ok(Self(rules))
    }

    pub fn len(&self) -> usize { self.0.len() }

    pub fn is_empty(&self) -> bool { self.0.is_empty() }

    /// Byte ranges in the original, un-normalized OCR line.
    pub fn spans(&self, line: &str) -> Vec<Range<usize>> {
        if self.is_empty() { return Vec::new(); }
        let view = Normalized::new(line);
        let mut hits = Vec::new();
        for Rule { kind, literal } in &self.0 {
            for (start, _) in view.text.match_indices(literal) {
                let end = start + literal.len();
                // A folded character may expand to multiple bytes/letters.
                // Only accept the complete original character at each edge.
                if (start > 0 && view.source[start - 1] == view.source[start])
                    || (end < view.source.len() && view.source[end - 1] == view.source[end])
                {
                    continue;
                }
                let before = &view.text[..start];
                let raw = view.source[start].start..view.source[end - 1].end;
                let start = match kind {
                    Kind::Text if !line[..raw.start].chars().next_back().is_some_and(word_char)
                        && !line[raw.end..].chars().next().is_some_and(word_char) => start,
                    Kind::Email if !before.chars().next_back().is_some_and(address_char)
                        && view.ends_host(line, end) => start,
                    Kind::Domain if view.ends_host(line, end) => match view.host_start(start) {
                        Some(from) => from,
                        None => continue,
                    },
                    _ => continue,
                };
                hits.push(view.source[start].start..view.source[end - 1].end);
            }
        }
        hits
    }
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || matches!(c, '\u{0300}'..='\u{036f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}')
}

fn label_char(c: char) -> bool { c.is_ascii_alphanumeric() || c == '-' }
fn address_char(c: char) -> bool { word_char(c) || matches!(c, '.' | '+' | '-') }

fn host_label(s: &str) -> bool {
    !s.is_empty() && s.len() <= 63 && !s.starts_with('-') && !s.ends_with('-') && s.chars().all(label_char)
}
fn host(s: &str) -> bool {
    s.contains('.') && s.len() <= 253 && s.split('.').all(host_label)
}

struct Normalized {
    text: String,
    source: Vec<Range<usize>>,
}

impl Normalized {
    #[inline(never)]
    fn new(original: &str) -> Self {
        let mut out = Self { text: String::new(), source: Vec::new() };
        let mut previous = None;
        let mut space: Option<Range<usize>> = None;
        for (i, raw) in original.char_indices() {
            let span = i..i + raw.len_utf8();
            if raw.is_whitespace() {
                if let Some(gap) = &mut space { gap.end = span.end; }
                else { space = Some(span); }
                continue;
            }
            let c = match raw {
                '\u{2018}' | '\u{2019}' => '\'',
                '\u{2010}' | '\u{2011}' | '\u{2212}' => '-',
                '\u{ff0e}' | '\u{3002}' => '.',
                '\u{ff20}' => '@',
                _ => raw,
            };
            if let Some(gap) = space.take().filter(|_| previous.is_some_and(|p| !tight(p) && !tight(c))) {
                out.add(' ', gap);
            }
            if matches!(c, 'ß' | 'ẞ') {
                out.add('s', span.clone());
                out.add('s', span);
            } else {
                for folded in c.to_lowercase() {
                    out.add(folded, span.clone());
                }
            }
            previous = Some(c);
        }
        out
    }

    fn add(&mut self, c: char, source: Range<usize>) {
        self.text.push(c);
        self.source.resize(self.text.len(), source);
    }

    /// Base domains may match true subdomains, but never suffixes in a
    /// longer label. Return the start of the whole matched host, not its suffix.
    fn host_start(&self, mut start: usize) -> Option<usize> {
        while let Some(left) = self.text[..start].strip_suffix('.') {
            let offset = left.rfind(|c| !label_char(c)).map_or(0, |i| {
                i + left[i..].chars().next().unwrap().len_utf8()
            });
            if !host_label(&left[offset..]) { return None; }
            start = offset;
        }
        (!self.text[..start].chars().next_back().is_some_and(|c| word_char(c) || c == '-')).then_some(start)
    }

    fn ends_host(&self, original: &str, end: usize) -> bool {
        let right = &self.text[end..];
        match right.chars().next() {
            Some(c) if word_char(c) || c == '-' => false,
            Some('.') if right[1..].chars().next().is_some_and(|c| word_char(c) || c == '-') => {
                // A terminal full stop attached to a host before a new
                // sentence is not itself a host label. Reject compact and
                // OCR-spaced suffix chains such as host.test . evil . com.
                let dot = &self.source[end];
                let following = &self.source[end + 1];
                let attached = dot.start == self.source[end - 1].end;
                let tail = &right[1..];
                let label_end = tail.find(|c| !label_char(c)).unwrap_or(tail.len());
                let another_label = tail[label_end..].strip_prefix('.')
                    .is_some_and(|t| t.chars().next().is_some_and(label_char));
                let starts_sentence = following.start > dot.end
                    && original[following.start..].chars().next().is_some_and(char::is_uppercase)
                    && !another_label;
                attached && starts_sentence
            }
            _ => true,
        }
    }
}

fn tight(c: char) -> bool { matches!(c, '.' | '@' | '/' | '\\' | ':' | ';' | ',' | '-' | '_' | '\'' | '+' | '&') }

#[cfg(test)]
mod tests {
    use super::*;

    fn matches<'a>(p: &Presets, line: &'a str) -> Vec<&'a str> {
        p.spans(line).into_iter().map(|r| &line[r]).collect()
    }

    #[test]
    fn case_punctuation_boundaries_and_exact_raw_spans() {
        let p = Presets::parse("\u{feff}# Work\nNAME: Anaïs O’Neil\nphrase: Project-Sea Glass\nphrase: Straße\nname: A&B Co.\n").unwrap();
        assert_eq!(matches(&p, "Via ANAÏS O ' NEIL, Project - Sea   Glass and STRASSE. A & B Co. signed."), ["ANAÏS O ' NEIL", "Project - Sea   Glass", "STRASSE", "A & B Co."]);
        assert!(matches(&p, "Xanaïs O’Neill and Project-Sea Glasses").is_empty());
    }

    #[test]
    fn unicode_case_keeps_original_byte_offsets_and_full_char_boundaries() {
        let p = Presets::parse("name: Алина Петрова\nname: 𐐀𐐁 Lead\nname: İpek\nphrase: Straße").unwrap();
        let line = "Hi АЛИНА   ПЕТРОВА, 𐐨𐐩 LEAD, İPEK and STRASSE.";
        assert_eq!(matches(&p, line), ["АЛИНА   ПЕТРОВА", "𐐨𐐩 LEAD", "İPEK", "STRASSE"]);

        let short = Presets::parse("name: i\nname: s").unwrap();
        assert!(matches(&short, "İ ß").is_empty());
        assert!(matches(&p, "xАЛИНА ПЕТРОВА and İPEKx").is_empty());
    }

    #[test]
    fn hosts_and_email_require_boundaries_but_accept_ocr_spaces() {
        let p = Presets::parse("domain: northlight.example\nemail: Ana+2@x.example").unwrap();
        assert_eq!(matches(&p, "https://blog . NORTHLIGHT . Example/login Ana + 2 @ X . EXAMPLE"), ["blog . NORTHLIGHT . Example", "Ana + 2 @ X . EXAMPLE"]);
        for s in ["mynorthlight.example", "not-northlight . example", "northlight.example.evil",
            "northlight.example . evil . test", "Ena+2@x.example", "xAna+2@x.example", "Ana+2@x.example.evil"]
        {
            assert!(matches(&p, s).is_empty(), "{s}");
        }
        assert_eq!(matches(&p, "See northlight.example. Thanks."), ["northlight.example"]);
    }

    #[test]
    fn duplicate_rules_and_parser_diagnostics_do_not_expose_terms() {
        let p = Presets::parse("# test\r\nName: Very Private\r\nname: vErY pRiVaTe\r\n").unwrap();
        assert_eq!(p.len(), 1);
        assert!(!format!("{p:?}").contains("private"));
        let e = Presets::parse("# test\nemail: Very Private").unwrap_err();
        assert_eq!(e.line, 2);
        assert!(!e.to_string().contains("Private"));
        assert!(Presets::parse("domain: https://x.test/").is_err());
        assert!(Presets::parse(&" ".repeat(MAX_BYTES + 1)).is_err());
    }
}
