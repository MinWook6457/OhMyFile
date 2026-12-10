//! Text extraction from HWP 5.x (한글) binary documents.
//!
//! An HWP file is an OLE compound file. Body text lives in `BodyText/Section{N}` streams
//! (raw-deflate compressed when the FileHeader says so) as a sequence of records; paragraph
//! text is record tag 67 (HWPTAG_PARA_TEXT), UTF-16LE with inline control codes.

use flate2::read::DeflateDecoder;
use std::io::Read;
use std::path::Path;

const HWPTAG_PARA_TEXT: u32 = 67;

pub fn extract(path: &Path) -> Option<String> {
    let mut cf = cfb::open(path).ok()?;
    let mut header = Vec::new();
    cf.open_stream("/FileHeader").ok()?.read_to_end(&mut header).ok()?;
    if header.len() < 40 || !header.starts_with(b"HWP Document File") {
        return None;
    }
    let props = u32::from_le_bytes([header[36], header[37], header[38], header[39]]);
    let compressed = props & 0x1 != 0;
    let encrypted = props & 0x2 != 0;
    let distribution = props & 0x4 != 0;
    if encrypted {
        return None;
    }
    if !distribution {
        let mut sections: Vec<(u32, String)> = match cf.read_storage("/BodyText") {
            Ok(entries) => entries
                .filter(|e| e.is_stream())
                .filter_map(|e| {
                    let k: u32 = e.name().strip_prefix("Section")?.parse().ok()?;
                    Some((k, e.path().to_string_lossy().into_owned()))
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        sections.sort();
        let mut out = String::new();
        for (_, p) in sections {
            let mut raw = Vec::new();
            if cf.open_stream(&p).and_then(|mut s| s.read_to_end(&mut raw)).is_err() {
                continue;
            }
            let data = if compressed {
                let mut d = Vec::new();
                let _ = DeflateDecoder::new(&raw[..]).take(512 << 20).read_to_end(&mut d);
                d
            } else {
                raw
            };
            parse_records(&data, &mut out);
            if out.len() > crate::extract::MAX_TEXT_BYTES {
                break;
            }
        }
        if !out.trim().is_empty() {
            return Some(out);
        }
    }
    // Distribution documents keep the body encrypted; the preview text is still readable.
    let mut prv = Vec::new();
    cf.open_stream("/PrvText").ok()?.read_to_end(&mut prv).ok()?;
    let u16s: Vec<u16> = prv.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(String::from_utf16_lossy(&u16s))
}

pub fn parse_records(data: &[u8], out: &mut String) {
    let mut i = 0usize;
    while i + 4 <= data.len() {
        let h = u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
        i += 4;
        let tag = h & 0x3FF;
        let mut size = (h >> 20) as usize;
        if size == 0xFFF {
            if i + 4 > data.len() {
                break;
            }
            size = u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]) as usize;
            i += 4;
        }
        if i + size > data.len() {
            break;
        }
        if tag == HWPTAG_PARA_TEXT {
            para_text(&data[i..i + size], out);
            out.push('\n');
        }
        i += size;
    }
}

/// Decode PARA_TEXT, skipping inline/extended controls (8 WCHARs each).
fn para_text(b: &[u8], out: &mut String) {
    let n = b.len() / 2;
    let wc = |k: usize| u16::from_le_bytes([b[2 * k], b[2 * k + 1]]);
    let mut buf: Vec<u16> = Vec::with_capacity(n);
    let mut k = 0;
    while k < n {
        let c = wc(k);
        if c >= 32 {
            buf.push(c);
            k += 1;
            continue;
        }
        match c {
            9 => {
                buf.push(b'\t' as u16);
                k += 8;
            }
            10 => {
                buf.push(b'\n' as u16);
                k += 1;
            }
            30 | 31 => {
                buf.push(b' ' as u16);
                k += 1;
            }
            0 | 13 | 24..=29 => k += 1,
            _ => k += 8,
        }
    }
    out.push_str(&String::from_utf16_lossy(&buf));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(tag: u32, payload: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        let h = tag | ((payload.len() as u32) << 20);
        v.extend_from_slice(&h.to_le_bytes());
        v.extend_from_slice(payload);
        v
    }

    #[test]
    fn para_text_skips_controls() {
        let mut p: Vec<u16> = "안녕".encode_utf16().collect();
        // extended control (11 = table) occupies 8 WCHARs
        p.extend([11u16, 0, 0, 0, 0, 0, 0, 11]);
        p.extend("하세요".encode_utf16());
        p.push(13);
        let bytes: Vec<u8> = p.iter().flat_map(|c| c.to_le_bytes()).collect();
        let mut data = record(66, &[1, 2, 3]);
        data.extend(record(HWPTAG_PARA_TEXT, &bytes));
        let mut out = String::new();
        parse_records(&data, &mut out);
        assert_eq!(out, "안녕하세요\n");
    }
}
