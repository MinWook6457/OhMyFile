//! Plain-text extraction for content indexing: text files (UTF-8/16, EUC-KR/CP949 …),
//! PDF, OOXML (docx/xlsx/pptx), HWPX, ODF and HWP.

use crate::util::nfc;
use std::borrow::Cow;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

/// Upper bound of extracted text kept per document.
pub const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_ZIP_ENTRY: u64 = 64 * 1024 * 1024;

pub fn default_extensions() -> Vec<String> {
    [
        // documents
        "pdf", "hwp", "hwpx", "docx", "xlsx", "pptx", "odt", "ods", "odp", "txt", "md", "markdown", "rtf", "csv",
        "tsv", "log", "tex", "rst", "srt",
        // data / config
        "json", "xml", "yaml", "yml", "toml", "ini", "cfg", "conf", "properties", "env", "sql",
        // web / code
        "html", "htm", "css", "scss", "js", "mjs", "ts", "jsx", "tsx", "vue", "svelte", "py", "ipynb", "r", "rs",
        "go", "java", "kt", "kts", "scala", "c", "h", "cpp", "hpp", "cc", "cs", "swift", "m", "rb", "php", "pl",
        "lua", "dart", "sh", "bash", "zsh", "ps1", "bat", "cmd", "gradle",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Extract text from `path`; `ext` is the folded extension. None when nothing usable.
pub fn extract(path: &Path, ext: &str) -> Option<String> {
    let raw = match ext {
        "pdf" => extract_pdf(path),
        "docx" | "docm" | "dotx" => extract_zip_xml(path, &|n: &str| {
            n == "word/document.xml"
                || n == "word/footnotes.xml"
                || n == "word/endnotes.xml"
                || ((n.starts_with("word/header") || n.starts_with("word/footer")) && n.ends_with(".xml"))
        }),
        "xlsx" | "xlsm" => extract_zip_xml(path, &|n: &str| n == "xl/sharedStrings.xml"),
        "pptx" | "ppsx" => extract_zip_xml(path, &|n: &str| {
            (n.starts_with("ppt/slides/slide") || n.starts_with("ppt/notesSlides/notesSlide")) && n.ends_with(".xml")
        }),
        "hwpx" => extract_zip_xml(path, &|n: &str| n.starts_with("Contents/section") && n.ends_with(".xml")),
        "odt" | "ods" | "odp" => extract_zip_xml(path, &|n: &str| n == "content.xml"),
        "hwp" => crate::hwp::extract(path),
        _ => extract_plain(path),
    }?;
    let text = finish(raw);
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

fn finish(s: String) -> String {
    let owned: Option<String> = match nfc(&s) {
        Cow::Owned(o) => Some(o),
        Cow::Borrowed(_) => None,
    };
    let mut s = owned.unwrap_or(s);
    if s.len() > MAX_TEXT_BYTES {
        let mut cut = MAX_TEXT_BYTES;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
    s
}

fn extract_plain(path: &Path) -> Option<String> {
    let f = File::open(path).ok()?;
    let mut buf = Vec::new();
    f.take(MAX_TEXT_BYTES as u64).read_to_end(&mut buf).ok()?;
    decode_text(&buf)
}

/// Decode bytes of unknown encoding. Binary data (NUL bytes) is rejected.
pub fn decode_text(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return Some(String::from_utf8_lossy(rest).into_owned());
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Some(encoding_rs::UTF_16LE.decode_with_bom_removal(bytes).0.into_owned());
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Some(encoding_rs::UTF_16BE.decode_with_bom_removal(bytes).0.into_owned());
    }
    let head = &bytes[..bytes.len().min(8192)];
    if memchr::memchr(0, head).is_some() {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => return Some(s.to_owned()),
        // Only the tail is cut mid-character (we read a prefix of the file).
        Err(e) if e.error_len().is_none() => {
            return Some(String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned());
        }
        Err(_) => {}
    }
    let mut det = chardetng::EncodingDetector::new();
    det.feed(bytes, true);
    let enc = det.guess(Some(b"kr"), true);
    Some(enc.decode(bytes).0.into_owned())
}

fn extract_pdf(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    // pdf-extract may panic on malformed files; never let that take down the indexer.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pdf_extract::extract_text_from_mem(&bytes))) {
        Ok(Ok(s)) => Some(s),
        _ => None,
    }
}

fn extract_zip_xml(path: &Path, want: &dyn Fn(&str) -> bool) -> Option<String> {
    let f = File::open(path).ok()?;
    let mut zip = zip::ZipArchive::new(BufReader::new(f)).ok()?;
    let mut names: Vec<String> = zip.file_names().filter(|n| want(n)).map(String::from).collect();
    names.sort_by(|a, b| natural_key(a).cmp(&natural_key(b)));
    let mut out = String::new();
    for n in names {
        let Ok(entry) = zip.by_name(&n) else { continue };
        let mut buf = Vec::new();
        if entry.take(MAX_ZIP_ENTRY).read_to_end(&mut buf).is_err() {
            continue;
        }
        xml_text(&String::from_utf8_lossy(&buf), &mut out);
        out.push('\n');
        if out.len() > MAX_TEXT_BYTES {
            break;
        }
    }
    Some(out)
}

/// "ppt/slides/slide10.xml" → ("ppt/slides/slide", 10) so slide2 sorts before slide10.
fn natural_key(s: &str) -> (String, u64) {
    let stem = s.strip_suffix(".xml").unwrap_or(s);
    let cut = stem.rfind(|c: char| !c.is_ascii_digit()).map(|i| i + 1).unwrap_or(0);
    (stem[..cut].to_string(), stem[cut..].parse().unwrap_or(0))
}

/// Strip XML markup, keeping text and turning paragraph/line/tab elements into whitespace.
pub fn xml_text(xml: &str, out: &mut String) {
    let b = xml.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        if b[i] != b'<' {
            let j = memchr::memchr(b'<', &b[i..]).map(|k| i + k).unwrap_or(n);
            decode_entities(&xml[i..j], out);
            i = j;
            continue;
        }
        let rest = &xml[i..];
        if rest.starts_with("<!--") {
            i = rest.find("-->").map(|k| i + k + 3).unwrap_or(n);
            continue;
        }
        if let Some(cdata) = rest.strip_prefix("<![CDATA[") {
            let end = cdata.find("]]>").unwrap_or(cdata.len());
            out.push_str(&cdata[..end]);
            i += 9 + end + 3;
            continue;
        }
        // Find the end of the tag, honoring quoted attribute values.
        let mut j = i + 1;
        let mut quote = 0u8;
        while j < n {
            let c = b[j];
            if quote != 0 {
                if c == quote {
                    quote = 0;
                }
            } else if c == b'"' || c == b'\'' {
                quote = c;
            } else if c == b'>' {
                break;
            }
            j += 1;
        }
        let tag = &xml[i + 1..j.min(n)];
        let closing = tag.starts_with('/');
        let name = tag.trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        let local = name.rsplit(':').next().unwrap_or(name);
        match local {
            "p" | "h" | "si" | "tr" if closing => out.push('\n'),
            "br" | "cr" | "lineBreak" | "line-break" if !closing => out.push('\n'),
            "tab" if !closing => out.push('\t'),
            "tc" | "td" | "table-cell" if closing => out.push('\t'),
            _ => {}
        }
        i = j + 1;
    }
}

fn decode_entities(s: &str, out: &mut String) {
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        let window = &after.as_bytes()[..after.len().min(12)];
        let Some(semi) = window.iter().position(|&c| c == b';') else {
            out.push('&');
            rest = &after[1..];
            continue;
        };
        let ent = &after[1..semi];
        let decoded = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => {
                if let Some(h) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                    u32::from_str_radix(h, 16).ok().and_then(char::from_u32)
                } else if let Some(d) = ent.strip_prefix('#') {
                    d.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    None
                }
            }
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &after[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &after[1..];
            }
        }
    }
    out.push_str(rest);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_paragraphs_and_entities() {
        let xml = r#"<?xml version="1.0"?><w:document><w:body><w:p><w:r><w:t>연구 &amp; 개발</w:t></w:r></w:p><w:p><w:r><w:t xml:space="preserve">2단계 </w:t><w:tab/><w:t>&#xD55C;&#44544;</w:t></w:r></w:p></w:body></w:document>"#;
        let mut out = String::new();
        xml_text(xml, &mut out);
        assert_eq!(out, "연구 & 개발\n2단계 \t한글\n");
    }

    #[test]
    fn decodes_euc_kr_and_utf16() {
        let (bytes, _, _) = encoding_rs::EUC_KR.encode("국가 연구개발 사업 보고서입니다. 예산 집행 내역을 정리합니다.");
        assert_eq!(decode_text(&bytes).unwrap(), "국가 연구개발 사업 보고서입니다. 예산 집행 내역을 정리합니다.");
        let mut u16 = vec![0xFF, 0xFE];
        u16.extend("한글".encode_utf16().flat_map(|c| c.to_le_bytes()));
        assert_eq!(decode_text(&u16).unwrap(), "한글");
        assert!(decode_text(b"\x00\x01\x02binary").is_none());
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["ppt/slides/slide10.xml", "ppt/slides/slide2.xml", "ppt/slides/slide1.xml"];
        v.sort_by(|a, b| natural_key(a).cmp(&natural_key(b)));
        assert_eq!(v, vec!["ppt/slides/slide1.xml", "ppt/slides/slide2.xml", "ppt/slides/slide10.xml"]);
    }
}
