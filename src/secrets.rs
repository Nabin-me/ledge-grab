//! Things on screen most people would not want in a screenshot.
use crate::frame::Frame;
use crate::ocr::Word;
use crate::redaction_presets::Presets;
use regex_lite::Regex;
use std::ops::Range;
use std::sync::OnceLock;

fn rules() -> &'static [(Regex, fn(&str) -> bool)] {
    static R: OnceLock<Vec<(Regex, fn(&str) -> bool)>> = OnceLock::new();
    R.get_or_init(|| {
        let any: fn(&str) -> bool = |_| true;
        // Text recognition likes to put a space around @ and dots.
        [
            (r"[A-Za-z0-9][\w.+-]*\s?@\s?[A-Za-z0-9][\w-]*(\s?\.\s?[A-Za-z][\w-]*)+", any),
            (r"\b(sk|pk|rk|ghp|gho|ghs|ghu|glpat|npm|hf|xox[abpr])[-_][A-Za-z0-9_-]{10,}", any),
            (r"\b(github_pat_|AKIA|ASIA|AIza|ya29\.)[A-Za-z0-9_-]{10,}", any),
            (r"\beyJ[A-Za-z0-9_-]{8,}(\.[A-Za-z0-9_-]+)*", any),
            (r"\b[A-Z]{2}\d{2}(\s?[A-Z0-9]{4}){3,7}(\s?[A-Z0-9]{1,3})?\b", iban as fn(&str) -> bool),
            (r"\b\d([ -]?\d){12,18}\b", luhn),
            (r"\b\d{3}-\d{2}-\d{4}\b", any),
            (r"\+?\(?\d[\d ().-]{7,18}\d", phone),
            (r"\b\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}\b", ip),
            (r"[A-Za-z0-9][A-Za-z0-9_+=-]{15,}", key),
        ]
        .into_iter()
        .map(|(p, f)| (Regex::new(p).unwrap(), f))
        .collect()
    })
}

/// "password: hunter2" gives away the part after the colon.
fn labelled() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r"(?i)\b(pass(?:word|code|phrase)|pwd|pin|secret|token|api[ _-]?key|key|cvv|cvc|otp)\s*[:=]\s*(\S{3,}(?: ?[A-Za-z0-9]{4,})?)",
        )
        .unwrap()
    })
}

fn digits(s: &str) -> Vec<u32> {
    s.chars().filter_map(|c| c.to_digit(10)).collect()
}

fn luhn(s: &str) -> bool {
    let d = digits(s);
    (13..=19).contains(&d.len())
        && d.iter().rev().enumerate().map(|(i, &v)| if i % 2 == 1 { (v * 2) / 10 + (v * 2) % 10 } else { v }).sum::<u32>() % 10 == 0
        && d.iter().any(|v| *v != d[0])
}

fn iban(s: &str) -> bool {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if !(15..=34).contains(&s.len()) {
        return false;
    }
    let turned = s[4..].chars().chain(s[..4].chars());
    let mut m = 0u32;
    for c in turned {
        let v = c.to_digit(36).unwrap_or(0);
        m = if v > 9 { (m * 100 + v) % 97 } else { (m * 10 + v) % 97 };
    }
    m == 1
}

fn phone(s: &str) -> bool {
    let n = digits(s).len();
    let dates = s.matches('-').count() == 2 && n == 8 || s.matches('.').count() >= 3;
    let breaks = s.chars().filter(|c| " -().".contains(*c)).count();
    !dates && (s.starts_with('+') && (8..=15).contains(&n) || (10..=12).contains(&n) && breaks >= 2)
}

fn ip(s: &str) -> bool {
    s.split('.').all(|p| p.parse::<u32>().is_ok_and(|v| v < 256)) && !s.starts_with("0.")
}

/// Long, with letters and digits shuffled together: not a word anyone would read.
fn key(s: &str) -> bool {
    let (mut turns, mut last, mut up, mut low, mut dig) = (0, 0, 0, 0, 0);
    for c in s.chars() {
        let k = if c.is_ascii_digit() {
            dig += 1;
            1
        } else if c.is_ascii_alphabetic() {
            if c.is_ascii_uppercase() { up += 1 } else { low += 1 }
            2
        } else {
            continue;
        };
        turns += (k != last && last != 0) as usize;
        last = k;
    }
    let date = s.len() <= 19 && up + low <= 1;
    dig >= 3 && up + low >= 4 && turns >= 4 && !date
}

/// Byte ranges of one line.
pub fn spans(line: &str) -> Vec<Range<usize>> {
    let mut v: Vec<Range<usize>> = Vec::new();
    for (re, ok) in rules() {
        for m in re.find_iter(line).filter(|m| ok(m.as_str())) {
            v.push(m.range());
        }
    }
    v.extend(labelled().captures_iter(line).filter_map(|c| c.get(2)).map(|m| m.range()));
    v.sort_by_key(|r| r.start);
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in v {
        match out.last_mut() {
            Some(l) if r.start <= l.end => l.end = l.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

/// One classifier for naming, indexing, overlay suggestions and batch output.
#[inline(never)]
pub fn sensitive_words(words: &[Word], presets: &Presets) -> Vec<bool> {
    let mut hidden = vec![false; words.len()];
    let mut offset = 0;
    let mut previous = None;
    let mut text = String::new();
    let mut at = Vec::new();
    for line in words.chunk_by(|a, b| a.line == b.line) {
        let marks = &mut hidden[offset..offset + line.len()];
        offset += line.len();
        text.clear();
        at.clear();
        for w in line {
            if !text.is_empty() { text.push(' '); }
            let start = text.len();
            text.push_str(&w.text);
            at.push(start..text.len());
        }
        let mut hits = spans(&text);
        hits.extend(presets.spans(&text));
        hits.sort_unstable_by_key(|span| span.start);
        let mut hits = hits.iter().peekable();
        for (mark, w) in marks.iter_mut().zip(&at) {
            while hits.peek().is_some_and(|r| r.end <= w.start) { hits.next(); }
            *mark = !w.is_empty() && hits.peek().is_some_and(|r| r.start < w.end);
        }
        if let Some((label, anchor)) = previous {
            if let Some((start, value)) = line.iter().enumerate().find(|(_, w)| !w.text.trim().is_empty()) {
                if adjacent_lines(anchor, value) {
                    let count = wrapped_value(label, &line[start..]);
                    marks[start..start + count].fill(true);
                }
            }
        }
        previous = label_only(&text).map(|label| (label, &line[0]));
        // Windows OCR sometimes splits a single key into almost-touching pieces.
        let mut first = 0;
        for end in 1..=line.len() {
            if end == line.len() || !touching(&line[end - 1], &line[end]) {
                if marks[first..end].iter().any(|&mark| mark) { marks[first..end].fill(true); }
                first = end;
            }
        }
    }
    hidden
}

#[derive(Clone, Copy)]
enum Label { Password, Passphrase, Digits }

fn label_only(line: &str) -> Option<Label> {
    let text = line.trim_end().strip_suffix([':', '='])?.trim();
    // Only a real standalone prompt, not prose ending in "your password:".
    let compact: String = text.chars().filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_'))
        .map(|c| c.to_ascii_lowercase()).collect();
    match compact.as_str() {
        "pass" | "password" | "passcode" | "pwd" | "secret" | "token" | "apikey" | "key" => Some(Label::Password),
        "passphrase" => Some(Label::Passphrase),
        "pin" | "cvv" | "cvc" | "otp" => Some(Label::Digits),
        _ => None,
    }
}

fn touching(a: &Word, b: &Word) -> bool {
    let (a, b) = (a.r, b.r);
    let gap = (a[0] - (b[0] + b[2])).max(b[0] - (a[0] + a[2]));
    a[2] > 0.0 && b[2] > 0.0 && gap < 0.2 * a[3].max(b[3])
}

fn adjacent_lines(label: &Word, value: &Word) -> bool {
    if label.line.checked_add(1) != Some(value.line) { return false; }
    let (a, b) = (label.r, value.r);
    if [a, b].iter().any(|r| {
        r[2] <= 0.0 || r[3] <= 0.0 || r.iter().any(|n| !n.is_finite())
    }) {
        return true; // Caller supplied logical ordering but no usable geometry.
    }
    let scale = a[3].max(b[3]);
    let gap = b[1] - (a[1] + a[3]);
    gap >= -0.3 * scale && gap <= 1.6 * scale
        && b[0] >= a[0] - 1.5 * scale && b[0] <= a[0] + a[2] + 2.0 * scale
}

fn wrapped_value(label: Label, line: &[Word]) -> usize {
    let Some(first) = line.first() else { return 0 };
    let head = first.text.trim();
    if head.ends_with([':', '?'])
        || ["required", "optional", "reset", "show", "hide", "help", "settings", "forgot"]
            .iter().any(|s| head.eq_ignore_ascii_case(s))
    {
        return 0;
    }
    if matches!(label, Label::Digits) {
        let mut digits = 0;
        let mut end = 0;
        for w in line {
            let value = w.text.trim();
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit())
                || digits + value.len() > 10
            {
                break;
            }
            digits += value.len();
            end += 1;
        }
        return if digits >= 3 { end } else { 0 };
    }
    if matches!(label, Label::Passphrase) && (2..=12).contains(&line.len())
        && line.iter().all(|w| !w.text.is_empty() && w.text.chars().all(|c| c.is_alphanumeric() || c == '-'))
    {
        return line.len();
    }
    let mut count = 1;
    while count < line.len() && touching(&line[count - 1], &line[count]) { count += 1; }
    if head.chars().count() < 3 && count == 1 { return 0; }
    // Reject ordinary follow-up sentences. A single wrapped word is valid;
    // with other independently spaced words it must look more like a value.
    if count < line.len() && !line[..count].iter().any(|w| {
        w.text.chars().any(|c| c.is_ascii_digit() || "@_+=/-".contains(c))
    }) { return 0; }
    count
}

/// Rectangles (x, y, w, h), coalesced within each line only.
#[inline(never)]
pub fn find_with_presets(words: &[Word], presets: &Presets) -> Vec<[f32; 4]> {
    let marks = sensitive_words(words, presets);
    let mut out: Vec<[f32; 4]> = Vec::new();
    let mut previous = None;
    for (w, mark) in words.iter().zip(marks) {
        if !mark {
            previous = None;
            continue;
        }
        let b = w.r;
        if previous == Some(w.line) {
            let a = out.last_mut().unwrap();
            let x = a[0].min(b[0]);
            let y = a[1].min(b[1]);
            *a = [x, y, (a[0] + a[2]).max(b[0] + b[2]) - x, (a[1] + a[3]).max(b[1] + b[3]) - y];
        } else {
            out.push(b);
        }
        previous = Some(w.line);
    }
    out
}

#[allow(dead_code)]
pub fn find(words: &[Word]) -> Vec<[f32; 4]> {
    find_with_presets(words, &Presets::default())
}

/// Recognition sometimes drops the last letter. Grow sideways to where the ink really ends,
/// but never over a word it did read. Scraps of a letter or two may be the missing end.
pub fn snug(f: &Frame, words: &[Word], r: [f32; 4]) -> [f32; 4] {
    let (x0, x1) = ((r[0] as i32).clamp(0, f.w), ((r[0] + r[2]).ceil() as i32).clamp(0, f.w));
    let (y0, y1) = ((r[1] as i32).clamp(0, f.h), ((r[1] + r[3]).ceil() as i32).clamp(0, f.h));
    let at = |x: i32, y: i32| {
        let i = ((y * f.w + x) * 4) as usize;
        [f.px[i], f.px[i + 1], f.px[i + 2]]
    };
    let mut seen: std::collections::HashMap<[u8; 3], (u32, [u8; 3])> = Default::default();
    for y in y0..y1 {
        for x in x0..x1 {
            let c = at(x, y);
            seen.entry(c.map(|v| v >> 4)).or_insert((0, c)).0 += 1;
        }
    }
    let Some((_, paper)) = seen.into_values().max_by_key(|v| v.0) else { return r };
    let ink = |x: i32| (y0..y1).any(|y| (0..3).any(|k| at(x, y)[k].abs_diff(paper[k]) > 48));
    // Letters of one word sit closer together than words do.
    let gap = ((r[3] * 0.36) as i32).max(2);
    let beside = || words.iter().filter(|w| w.text.len() > 2).map(|w| w.r).filter(|w| w[1] < r[1] + r[3] && r[1] < w[1] + w[3]);
    let lo = beside().map(|w| w[0] + w[2]).filter(|x| *x <= r[0] + 2.0).fold(0.0, f32::max) as i32;
    let hi = beside().map(|w| w[0]).filter(|x| *x >= r[0] + r[2] - 2.0).fold(f.w as f32, f32::min) as i32;
    let reach = (r[3] * 4.0) as i32;
    let walk = |from: i32, step: i32| {
        let (mut edge, mut x) = (from, from);
        while (x - edge).abs() <= gap && (x - from).abs() < reach && (lo..hi).contains(&x) {
            if ink(x) {
                edge = x;
            }
            x += step;
        }
        edge
    };
    let (a, b) = (walk(x0, -1), walk((x1 - 1).max(x0), 1) + 1);
    [a as f32, r[1], (b - a) as f32, r[3]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_matters() {
        for s in [
            "ada@northlight.example",
            "mail ada @ northlight . example now",
            concat!("ghp_", "16C7e42F292c6912E7710c838347Ae178B4a"),
            "nl-demo-7QX2-KM9P-40TV",
            concat!("AKIA", "IOSFODNN7EXAMPLE"),
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIi.abc",
            "card 4242 4242 4242 4242",
            "GB82 WEST 1234 5698 7654 32",
            "+977 984-1234567",
            "(415) 555-0132",
            "Password: hunter2",
            "192.168.1.20",
        ] {
            assert!(!spans(s).is_empty(), "missed {s}");
        }
    }

    #[test]
    fn leaves_the_rest() {
        for s in [
            "Quarter in review",
            "2026-11-23 19.22.06",
            "$1,240.00 on 4 Mar",
            "https docs rs windows latest",
            "internationalization_configuration",
            "version 10.0.26300 build",
            "1234 5678 9012 3456",
            "src/overlay.rs:1067",
        ] {
            assert!(spans(s).is_empty(), "wrongly hid {s}: {:?}", spans(s).iter().map(|r| &s[r.clone()]).collect::<Vec<_>>());
        }
    }

    #[test]
    fn grows_to_the_ink() {
        let mut f = Frame::new(200, 40);
        f.px.fill(255);
        // Letters 5 wide, 3 apart; a word gap of 9 before x = 10 and after x = 120.
        for x in (4..10).chain((19..120).filter(|x| (x - 19) % 8 < 5)).chain(129..150) {
            for y in 12..22 {
                let i = ((y * 200 + x) * 4) as usize;
                f.px[i..i + 3].fill(20);
            }
        }
        let word = |x: f32, w: f32| Word { text: "abc".into(), r: [x, 10.0, w, 14.0], line: 0 };
        let r = snug(&f, &[word(4.0, 6.0), word(129.0, 21.0)], [19.0, 9.0, 85.0, 20.0]);
        assert_eq!((r[0], r[0] + r[2]), (19.0, 120.0));
    }

    fn word(t: &str, line: usize, x: f32, y: f32) -> Word {
        Word { text: t.into(), r: [x, y, t.chars().count() as f32 * 6.0, 12.0], line }
    }

    #[test]
    fn wrapped_label_marks_value_not_prompt() {
        let words = [
            word("Password", 0, 12., 10.), word(":", 0, 62., 10.),
            word("sampleword", 1, 18., 27.),
            word("OTP:", 2, 12., 48.), word("123", 3, 12., 65.),
            word("456", 3, 37., 65.), word("not", 3, 62., 65.),
        ];
        let p = Presets::default();
        assert_eq!(sensitive_words(&words, &p), [false, false, true, false, true, true, false]);
        assert_eq!(find_with_presets(&words, &p), [[18., 27., 60., 12.], [12., 65., 43., 12.]]);
    }

    #[test]
    fn doesnt_treat_other_columns_headings_or_prose_as_wrapped_secrets() {
        let p = Presets::default();
        let label = word("Password:", 0, 12., 10.);
        for next in [
            word("sampleword", 1, 220., 27.), word("sampleword", 1, 12., 88.),
            word("sampleword", 2, 12., 27.), word("Required", 1, 12., 27.),
            word("Reset?", 1, 12., 27.),
        ] {
            assert!(find_with_presets(&[label.clone(), next], &p).is_empty());
        }
        assert!(find_with_presets(&[
            label, word("See", 1, 12., 27.), word("the", 1, 37., 27.), word("guide", 1, 62., 27.),
        ], &p).is_empty());
        assert!(find_with_presets(&[
            word("Change your password:", 0, 12., 10.), word("sampleword", 1, 12., 27.),
        ], &p).is_empty());
    }

    #[test]
    fn normalized_custom_match_marks_original_word_indices() {
        let p = Presets::parse("name: Zoë Studio\nphrase: Project-Sea Glass").unwrap();
        let words = [
            word("Talk", 1, 5., 12.), word("ZOË", 1, 42., 12.),
            word("Studio,", 1, 75., 12.), word("today", 1, 132., 12.),
            word("Project", 2, 5., 30.), word("-", 2, 54., 30.), word("Sea", 2, 70., 30.),
            word("Glass", 2, 100., 30.), word("report", 2, 146., 30.),
        ];
        assert_eq!(sensitive_words(&words, &p), [false, true, true, false, true, true, true, true, false]);
        assert_eq!(find_with_presets(&words, &p), [[42., 12., 75., 12.], [5., 30., 125., 12.]]);
    }

    #[test]
    fn covers_split_words() {
        let w = |t: &str, x: f32| Word { text: t.into(), r: [x, 10.0, 50.0, 12.0], line: 0 };
        let r = find(&[w("To:", 0.0), w("ada@", 60.0), w("sun.example", 112.0), w("today", 200.0)]);
        assert_eq!(r, vec![[60.0, 10.0, 102.0, 12.0]]);
        let r = find(&[w("Key", 0.0), w("sk-demo_7QX2KM9P40TVaa1", 60.0), w("2", 111.0), w("ok", 170.0)]);
        assert_eq!(r, vec![[60.0, 10.0, 101.0, 12.0]]);
    }
}
