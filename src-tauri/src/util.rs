//! Small helpers shared by the indexes: Unicode folding, path joins, root handling.

use std::borrow::Cow;
use std::time::{SystemTime, UNIX_EPOCH};
use unicode_normalization::{is_nfc_quick, IsNormalized, UnicodeNormalization};

pub const SEP: char = std::path::MAIN_SEPARATOR;

/// NFC-normalize (macOS hands out NFD file names; Korean queries are typed in NFC).
pub fn nfc(s: &str) -> Cow<'_, str> {
    if s.is_ascii() {
        return Cow::Borrowed(s);
    }
    match is_nfc_quick(s.chars()) {
        IsNormalized::Yes => Cow::Borrowed(s),
        _ => Cow::Owned(s.nfc().collect()),
    }
}

/// Case-folded + NFC form used for every case-insensitive comparison.
pub fn fold(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    nfc(s).to_lowercase()
}

#[inline]
pub fn is_sep(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// On Windows accept `/` in user input as a path separator.
pub fn normalize_seps(s: &str) -> String {
    if cfg!(windows) {
        s.replace('/', "\\")
    } else {
        s.to_string()
    }
}

pub fn time_secs(t: std::io::Result<SystemTime>) -> i64 {
    match t {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs() as i64),
        },
        Err(_) => 0,
    }
}

pub fn now_secs() -> i64 {
    time_secs(Ok(SystemTime::now()))
}

/// Extension without the dot ("" for none or dot-files).
pub fn ext_of(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => &name[i + 1..],
        _ => "",
    }
}

pub fn join_path(base: &str, name: &str) -> String {
    let mut s = String::with_capacity(base.len() + 1 + name.len());
    s.push_str(base);
    if !s.is_empty() && !s.ends_with(is_sep) {
        s.push(SEP);
    }
    s.push_str(name);
    s
}

/// If folded `path` equals or lies inside folded `root`, returns the byte offset where the
/// relative part starts.
pub fn rel_start(path: &str, root: &str) -> Option<usize> {
    if !path.starts_with(root) {
        return None;
    }
    if path.len() == root.len() {
        return Some(path.len());
    }
    if root.ends_with(is_sep) {
        return Some(root.len());
    }
    let next = path[root.len()..].chars().next()?;
    if is_sep(next) {
        Some(root.len() + next.len_utf8())
    } else {
        None
    }
}

pub fn strip_verbatim(s: String) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return rest.to_string();
    }
    s
}

/// Canonical form of a configured root (real casing, no `\\?\`), or None if it is not a directory.
pub fn normalize_root(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let p = std::fs::canonicalize(t).ok()?;
    if !p.is_dir() {
        return None;
    }
    Some(strip_verbatim(p.to_string_lossy().into_owned()))
}

/// Normalize, dedupe and drop roots nested inside other roots.
pub fn normalize_roots(list: &[String]) -> Vec<String> {
    let mut v: Vec<String> = list.iter().filter_map(|s| normalize_root(s)).collect();
    v.sort();
    v.dedup();
    let folded: Vec<String> = v.iter().map(|s| fold(s)).collect();
    v.iter()
        .enumerate()
        .filter(|(i, _)| {
            !folded
                .iter()
                .enumerate()
                .any(|(j, o)| j != *i && folded[*i] != *o && rel_start(&folded[*i], o).is_some())
        })
        .map(|(_, s)| s.clone())
        .collect()
}

#[cfg(windows)]
pub fn default_file_roots() -> Vec<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const DRIVE_FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i as u8) as char);
        let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
        if unsafe { GetDriveTypeW(wide.as_ptr()) } == DRIVE_FIXED {
            out.push(root);
        }
    }
    if out.is_empty() {
        out.push("C:\\".to_string());
    }
    out
}

#[cfg(not(windows))]
pub fn default_file_roots() -> Vec<String> {
    let mut v = Vec::new();
    if let Some(h) = dirs::home_dir() {
        v.push(h.to_string_lossy().into_owned());
    }
    if std::path::Path::new("/Applications").is_dir() {
        v.push("/Applications".to_string());
    }
    v
}

pub fn platform() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding_composes_nfd_hangul() {
        let nfd: String = "한글".nfd().collect();
        assert_ne!(nfd, "한글");
        assert_eq!(fold(&nfd), "한글");
        assert_eq!(fold("ReadMe.TXT"), "readme.txt");
    }

    #[test]
    fn rel_start_respects_component_boundaries() {
        let root = format!("c:{SEP}users");
        assert_eq!(rel_start(&format!("c:{SEP}users{SEP}me"), &root), Some(root.len() + 1));
        assert_eq!(rel_start(&format!("c:{SEP}usersx"), &root), None);
        assert_eq!(rel_start(&root, &root), Some(root.len()));
    }

    #[test]
    fn ext_detection() {
        assert_eq!(ext_of("a.tar.gz"), "gz");
        assert_eq!(ext_of(".bashrc"), "");
        assert_eq!(ext_of("noext"), "");
    }
}
