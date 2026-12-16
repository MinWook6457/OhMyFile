//! Everything-style query language for the file-name index.
//!
//! * `foo bar`        – both substrings (AND), case-insensitive
//! * `jpg|png`        – OR
//! * `!temp`          – NOT
//! * `"a b"`          – literal containing spaces (no wildcard / OR parsing)
//! * `*.hwp`, `a?c`   – wildcards matched against the whole name
//! * `docs\report`    – a separator switches the term to full-path matching
//! * `ext:pdf;hwp`, `size:>10mb`, `file:`, `folder:`, `path:x`, `regex:^IMG_\d+`

use crate::fileindex::FileIndex;
use crate::util::{ext_of, fold, is_sep, normalize_seps};
use memchr::memmem::Finder;
use regex::Regex;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
}

pub enum Kind {
    Name(Finder<'static>),
    NameWild(Wild),
    NameRegex(Regex),
    Path(Finder<'static>),
    PathWild(Wild),
    Ext(Vec<String>),
    Size(Cmp, u64),
    Files,
    Dirs,
    Any(Vec<Kind>),
    All(Vec<Kind>),
    Nothing,
}

pub struct Term {
    pub neg: bool,
    pub kind: Kind,
}

pub struct Query {
    pub terms: Vec<Term>,
    /// Plain fragments the UI may highlight in names.
    pub highlight: Vec<String>,
}

/// Split on whitespace, honoring quotes and a leading `!`.
/// Returns (negated, text, contained_quotes).
pub fn split_tokens(s: &str) -> Vec<(bool, String, bool)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut in_q, mut quoted, mut neg, mut started) = (false, false, false, false);
    for c in s.chars() {
        if in_q {
            if c == '"' {
                in_q = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '"' => {
                in_q = true;
                quoted = true;
                started = true;
            }
            c if c.is_whitespace() => {
                if started {
                    out.push((neg, std::mem::take(&mut cur), quoted));
                }
                neg = false;
                quoted = false;
                started = false;
            }
            '!' if !started => neg = !neg,
            _ => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push((neg, cur, quoted));
    }
    out
}

impl Query {
    pub fn parse(input: &str) -> Query {
        let mut terms = Vec::new();
        let mut highlight = Vec::new();
        for (neg, text, quoted) in split_tokens(input) {
            if text.is_empty() {
                continue;
            }
            let mut scratch = Vec::new();
            let hl = if neg { &mut scratch } else { &mut highlight };
            let kind = if !quoted && text.contains('|') {
                let alts: Vec<Kind> = text.split('|').filter(|s| !s.is_empty()).map(|s| parse_atom(s, false, hl)).collect();
                if alts.is_empty() {
                    continue;
                }
                Kind::Any(alts)
            } else {
                parse_atom(&text, quoted, hl)
            };
            terms.push(Term { neg, kind });
        }
        // Cheap predicates first.
        terms.sort_by_key(|t| t.kind.cost());
        highlight.retain(|h| !h.is_empty());
        highlight.sort_by_key(|h| std::cmp::Reverse(h.len()));
        highlight.dedup();
        Query { terms, highlight }
    }

    #[inline]
    pub fn matches(&self, ix: &FileIndex, i: u32) -> bool {
        let mut path: Option<String> = None;
        self.terms.iter().all(|t| t.kind.eval(ix, i, &mut path) != t.neg)
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Whether everything this query matches is certain to match `base` too, so it can be answered
    /// by filtering the results of `base`. May say no when the answer is yes, never the reverse.
    pub fn refines(&self, base: &Query) -> bool {
        base.terms.iter().all(|b| {
            self.terms.iter().any(|t| match (t.neg, b.neg) {
                (false, false) => t.kind.implies(&b.kind),
                // "not t" gives "not b" when b gives t.
                (true, true) => b.kind.implies(&t.kind),
                _ => false,
            })
        })
    }

    /// Whether a live metadata update (a new size) can make an existing entry start to match.
    pub fn depends_on_size(&self) -> bool {
        self.terms.iter().any(|t| t.kind.depends_on_size())
    }
}

fn parse_atom(raw: &str, literal: bool, hl: &mut Vec<String>) -> Kind {
    if let Some((key, val)) = raw.split_once(':') {
        let key_l = key.to_ascii_lowercase();
        // Single letters are drive letters ("c:\..."), not modifiers.
        if key_l.len() > 1 && key_l.chars().all(|c| c.is_ascii_alphabetic()) {
            match key_l.as_str() {
                "ext" => {
                    let list: Vec<String> = fold(val)
                        .split([';', ',', '|'])
                        .map(|e| e.trim().trim_start_matches("*.").trim_start_matches('.').to_string())
                        .filter(|e| !e.is_empty())
                        .collect();
                    return Kind::Ext(list);
                }
                "size" => {
                    if let Some((c, v)) = parse_size(&fold(val)) {
                        return Kind::Size(c, v);
                    }
                }
                "file" | "files" => {
                    return if val.is_empty() { Kind::Files } else { Kind::All(vec![Kind::Files, plain(val, literal, hl)]) };
                }
                "folder" | "folders" | "dir" => {
                    return if val.is_empty() { Kind::Dirs } else { Kind::All(vec![Kind::Dirs, plain(val, literal, hl)]) };
                }
                "path" => return path_kind(&fold(val), literal, hl),
                "regex" => {
                    return Regex::new(&format!("(?i){val}")).map(Kind::NameRegex).unwrap_or(Kind::Nothing);
                }
                _ => {}
            }
        }
    }
    plain(raw, literal, hl)
}

fn plain(raw: &str, literal: bool, hl: &mut Vec<String>) -> Kind {
    let norm = normalize_seps(&fold(raw));
    if norm.contains(is_sep) {
        return path_kind(&norm, literal, hl);
    }
    if !literal && norm.contains(['*', '?']) {
        hl.extend(norm.split(['*', '?']).filter(|s| !s.is_empty()).map(String::from));
        return wildcard(&norm, true).map(Kind::NameWild).unwrap_or(Kind::Nothing);
    }
    hl.push(norm.clone());
    Kind::Name(Finder::new(norm.as_bytes()).into_owned())
}

fn path_kind(folded: &str, literal: bool, hl: &mut Vec<String>) -> Kind {
    let norm = normalize_seps(folded);
    if let Some(last) = norm.rsplit(is_sep).next() {
        hl.extend(last.split(['*', '?']).filter(|s| !s.is_empty()).map(String::from));
    }
    if !literal && norm.contains(['*', '?']) {
        // Anchored at the end only, so "docs\*.pdf" matches anywhere in the tree.
        return wildcard(&norm, false).map(Kind::PathWild).unwrap_or(Kind::Nothing);
    }
    Kind::Path(Finder::new(norm.as_bytes()).into_owned())
}

/// A wildcard pattern. `*`-only patterns (the common `*.hwp`) are matched with plain byte
/// prefix/suffix/substring checks; patterns with `?` fall back to a regex.
pub enum Wild {
    Glob { first: Vec<u8>, mids: Vec<Finder<'static>>, last: Vec<u8> },
    Re(Regex),
}

impl Wild {
    #[inline]
    pub fn is_match(&self, s: &str) -> bool {
        match self {
            Wild::Re(r) => r.is_match(s),
            Wild::Glob { first, mids, last } => {
                let b = s.as_bytes();
                if b.len() < first.len() + last.len() || !b.starts_with(first) || !b.ends_with(last) {
                    return false;
                }
                let mut rest = &b[first.len()..b.len() - last.len()];
                for f in mids {
                    match f.find(rest) {
                        Some(p) => rest = &rest[p + f.needle().len()..],
                        None => return false,
                    }
                }
                true
            }
        }
    }

    /// `needle` is part of a literal piece of the pattern, so every match contains it.
    fn contains(&self, needle: &[u8]) -> bool {
        match self {
            Wild::Re(_) => false,
            Wild::Glob { first, mids, last } => {
                has(first, needle) || has(last, needle) || mids.iter().any(|m| has(m.needle(), needle))
            }
        }
    }

    fn same(&self, other: &Wild) -> bool {
        match (self, other) {
            (Wild::Re(a), Wild::Re(b)) => a.as_str() == b.as_str(),
            (Wild::Glob { first: f1, mids: m1, last: l1 }, Wild::Glob { first: f2, mids: m2, last: l2 }) => {
                f1 == f2 && l1 == l2 && m1.iter().map(|m| m.needle()).eq(m2.iter().map(|m| m.needle()))
            }
            _ => false,
        }
    }
}

fn has(hay: &[u8], needle: &[u8]) -> bool {
    memchr::memmem::find(hay, needle).is_some()
}

fn wildcard(pat: &str, anchor_start: bool) -> Option<Wild> {
    if !pat.contains('?') && pat.contains('*') {
        let mut parts: Vec<&str> = pat.split('*').collect();
        let last = parts.pop().unwrap_or("").as_bytes().to_vec();
        let first = if anchor_start { parts.remove(0).as_bytes().to_vec() } else { Vec::new() };
        let mids = parts.into_iter().filter(|p| !p.is_empty()).map(|p| Finder::new(p.as_bytes()).into_owned()).collect();
        return Some(Wild::Glob { first, mids, last });
    }
    wildcard_re(pat, anchor_start).map(Wild::Re)
}

fn wildcard_re(pat: &str, anchor_start: bool) -> Option<Regex> {
    let mut re = String::with_capacity(pat.len() * 2 + 8);
    re.push_str("(?s)");
    if anchor_start {
        re.push('^');
    }
    let mut buf = [0u8; 4];
    for c in pat.chars() {
        match c {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            _ => re.push_str(&regex::escape(c.encode_utf8(&mut buf))),
        }
    }
    re.push('$');
    Regex::new(&re).ok()
}

pub fn parse_size(s: &str) -> Option<(Cmp, u64)> {
    let s = s.trim();
    let (cmp, rest) = if let Some(r) = s.strip_prefix(">=") {
        (Cmp::Ge, r)
    } else if let Some(r) = s.strip_prefix("<=") {
        (Cmp::Le, r)
    } else if let Some(r) = s.strip_prefix('>') {
        (Cmp::Gt, r)
    } else if let Some(r) = s.strip_prefix('<') {
        (Cmp::Lt, r)
    } else if let Some(r) = s.strip_prefix('=') {
        (Cmp::Eq, r)
    } else {
        (Cmp::Ge, s)
    };
    let rest = rest.trim();
    let idx = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
    let num: f64 = rest[..idx].parse().ok()?;
    let mul = match rest[idx..].trim() {
        "" | "b" => 1.0,
        "k" | "kb" => 1024.0,
        "m" | "mb" => 1024f64.powi(2),
        "g" | "gb" => 1024f64.powi(3),
        "t" | "tb" => 1024f64.powi(4),
        _ => return None,
    };
    Some((cmp, (num * mul) as u64))
}

impl Kind {
    fn cost(&self) -> u8 {
        match self {
            Kind::Files | Kind::Dirs | Kind::Ext(_) | Kind::Size(..) | Kind::Nothing => 0,
            Kind::Name(_) => 1,
            Kind::NameWild(_) | Kind::NameRegex(_) => 2,
            Kind::Any(v) | Kind::All(v) => v.iter().map(|k| k.cost()).max().unwrap_or(0),
            Kind::Path(_) | Kind::PathWild(_) => 3,
        }
    }

    /// Every entry matching `self` also matches `b` (conservative: `false` when unsure).
    fn implies(&self, b: &Kind) -> bool {
        match (self, b) {
            (Kind::Nothing, _) => true,
            (Kind::Any(v), _) => v.iter().all(|k| k.implies(b)),
            (_, Kind::All(v)) => v.iter().all(|k| self.implies(k)),
            (_, Kind::Any(v)) => v.iter().any(|k| self.implies(k)),
            (Kind::All(v), _) => v.iter().any(|k| k.implies(b)),
            // A path ends with the name, so a name match is a path match as well.
            (Kind::Name(x), Kind::Name(y) | Kind::Path(y)) | (Kind::Path(x), Kind::Path(y)) => has(x.needle(), y.needle()),
            (Kind::NameWild(w), Kind::Name(y) | Kind::Path(y)) | (Kind::PathWild(w), Kind::Path(y)) => w.contains(y.needle()),
            (Kind::NameWild(x), Kind::NameWild(y)) | (Kind::PathWild(x), Kind::PathWild(y)) => x.same(y),
            (Kind::NameRegex(x), Kind::NameRegex(y)) => x.as_str() == y.as_str(),
            (Kind::Ext(x), Kind::Ext(y)) => x.iter().all(|e| y.contains(e)),
            (Kind::Ext(_) | Kind::Files, Kind::Files) | (Kind::Dirs, Kind::Dirs) => true,
            _ => false,
        }
    }

    fn depends_on_size(&self) -> bool {
        match self {
            Kind::Size(..) => true,
            Kind::Any(v) | Kind::All(v) => v.iter().any(|k| k.depends_on_size()),
            _ => false,
        }
    }

    #[inline]
    fn eval(&self, ix: &FileIndex, i: u32, path: &mut Option<String>) -> bool {
        match self {
            Kind::Name(f) => f.find(ix.lower(i).as_bytes()).is_some(),
            Kind::NameWild(r) => r.is_match(ix.lower(i)),
            Kind::NameRegex(r) => r.is_match(ix.name(i)),
            Kind::Path(f) => {
                let p = path.get_or_insert_with(|| ix.full_path_lower(i));
                f.find(p.as_bytes()).is_some()
            }
            Kind::PathWild(r) => {
                let p = path.get_or_insert_with(|| ix.full_path_lower(i));
                r.is_match(p)
            }
            Kind::Ext(list) => !ix.is_dir(i) && {
                let e = ext_of(ix.lower(i));
                list.iter().any(|x| x == e)
            },
            Kind::Size(c, v) => {
                if ix.is_dir(i) {
                    return false;
                }
                let s = ix.size(i);
                match c {
                    Cmp::Lt => s < *v,
                    Cmp::Le => s <= *v,
                    Cmp::Gt => s > *v,
                    Cmp::Ge => s >= *v,
                    Cmp::Eq => s == *v,
                }
            }
            Kind::Files => !ix.is_dir(i),
            Kind::Dirs => ix.is_dir(i),
            Kind::Any(v) => v.iter().any(|k| k.eval(ix, i, path)),
            Kind::All(v) => v.iter().all(|k| k.eval(ix, i, path)),
            Kind::Nothing => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_glob_matches_like_regex() {
        let cases = ["*.hwp", "보고*.pdf", "a*b*c", "*report*", "img_*", "*", "**x", "ab*ab"];
        let names = ["연간.hwp", "보고서.pdf", "보고.pdf", "abc", "aXbYc", "acb", "my report.txt", "img_01.jpg", "x", "ab", "abab", "aab"];
        for p in cases {
            for anchor in [true, false] {
                let g = wildcard(p, anchor).unwrap();
                assert!(matches!(g, Wild::Glob { .. }));
                let r = wildcard_re(p, anchor).unwrap();
                for n in names {
                    assert_eq!(g.is_match(n), r.is_match(n), "pattern {p} anchor {anchor} name {n}");
                }
            }
        }
    }

    #[test]
    fn refinement_rules() {
        let refines = |new: &str, old: &str| Query::parse(new).refines(&Query::parse(old));
        for (new, old) in [
            ("보고서", "보고"),
            ("report", "REP"),
            ("report 2026", "report 20"),
            ("보고서 ext:hwp", "보고서"),
            ("jpg|png", "jpg|pn"),
            ("jpg", "jpg|png"),
            ("보고*", "보고"),
            ("*.hwp 계획", "*.hwp"),
            ("ext:pdf", "ext:hwp;pdf"),
            ("ext:pdf", "file:"),
            ("file:report", "file:rep"),
            ("보고서 !임시 초안", "보고 !임시"),
            ("!임", "!임시"),
            ("path:docs2", "path:docs"),
            ("docs", "path:docs"),
            ("보고서", "보고서"),
        ] {
            assert!(refines(new, old), "{new:?} should refine {old:?}");
        }
        for (new, old) in [
            ("보고", "보고서"),
            ("복", "보"),
            ("보고서 !임시", "보고서 !임"),
            ("보고서", "보고서 !임시"),
            ("!보고서", "보고"),
            ("jpg|png", "jpg"),
            ("*보고서", "*보고"),
            ("ab?cd", "ab"),
            ("ext:pdf", "ext:pd"),
            ("path:docs", "docs"),
            ("folder:", "file:"),
        ] {
            assert!(!refines(new, old), "{new:?} must not refine {old:?}");
        }
        assert!(Query::parse("a size:>1mb").depends_on_size());
        assert!(!Query::parse("a ext:pdf").depends_on_size());
    }

    #[test]
    fn tokens_quotes_and_negation() {
        let t = split_tokens(r#"보고서 !임시 "연간 계획" ext:pdf"#);
        assert_eq!(t.len(), 4);
        assert_eq!(t[1], (true, "임시".to_string(), false));
        assert_eq!(t[2], (false, "연간 계획".to_string(), true));
    }

    #[test]
    fn size_parsing() {
        assert_eq!(parse_size(">10mb"), Some((Cmp::Gt, 10 * 1024 * 1024)));
        assert_eq!(parse_size("<=1.5k"), Some((Cmp::Le, 1536)));
        assert_eq!(parse_size("abc"), None);
    }
}
