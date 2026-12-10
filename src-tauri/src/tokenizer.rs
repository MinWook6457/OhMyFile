//! CJK-aware tokenizer for tantivy.
//!
//! Latin/digit runs become lowercase words; Hangul/Han/Kana runs become overlapping bigrams
//! ("보고서를" → 보고, 고서, 서를) with consecutive positions, so a phrase query over the
//! bigrams of "보고서" finds it inside "보고서를" — substring-like search for Korean without
//! a morphological dictionary.

use tantivy::tokenizer::{Token, TokenStream, Tokenizer};

pub const TOKENIZER_NAME: &str = "omf_cjk";
const MAX_WORD_BYTES: usize = 64;

#[inline]
pub fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x11FF      // Hangul Jamo
        | 0x3040..=0x30FF    // Hiragana, Katakana
        | 0x3130..=0x318F    // Hangul Compatibility Jamo
        | 0x31F0..=0x31FF    // Katakana ext
        | 0x3400..=0x4DBF    // CJK ext A
        | 0x4E00..=0x9FFF    // CJK unified
        | 0xA960..=0xA97F    // Hangul Jamo ext A
        | 0xAC00..=0xD7AF    // Hangul syllables
        | 0xD7B0..=0xD7FF    // Hangul Jamo ext B
        | 0xF900..=0xFAFF    // CJK compatibility
        | 0xFF66..=0xFF9F    // Halfwidth Katakana
        | 0x20000..=0x2FA1F) // CJK ext B..
}

#[derive(Clone, Default)]
pub struct CjkTokenizer;

pub struct CjkTokenStream<'a> {
    text: &'a str,
    pos: usize,
    /// The previous token was a bigram whose second char sits at `pos`.
    in_run: bool,
    next_position: usize,
    token: Token,
}

impl Tokenizer for CjkTokenizer {
    type TokenStream<'a> = CjkTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> CjkTokenStream<'a> {
        CjkTokenStream { text, pos: 0, in_run: false, next_position: 0, token: Token::default() }
    }
}

impl<'a> CjkTokenStream<'a> {
    fn set(&mut self, from: usize, to: usize, lower: bool) {
        self.token.offset_from = from;
        self.token.offset_to = to;
        self.token.position = self.next_position;
        self.token.position_length = 1;
        self.next_position += 1;
        self.token.text.clear();
        let s = &self.text[from..to];
        if !lower {
            self.token.text.push_str(s);
        } else if s.is_ascii() {
            self.token.text.push_str(s);
            self.token.text.make_ascii_lowercase();
        } else {
            for ch in s.chars() {
                self.token.text.extend(ch.to_lowercase());
            }
        }
    }
}

impl<'a> TokenStream for CjkTokenStream<'a> {
    fn advance(&mut self) -> bool {
        loop {
            let rest = &self.text[self.pos..];
            let Some((skip, c)) = rest.char_indices().find(|&(_, c)| is_cjk(c) || c.is_alphanumeric()) else {
                self.pos = self.text.len();
                return false;
            };
            if skip > 0 {
                self.in_run = false;
            }
            let start = self.pos + skip;
            let after = start + c.len_utf8();
            if is_cjk(c) {
                match self.text[after..].chars().next() {
                    Some(n) if is_cjk(n) => {
                        self.set(start, after + n.len_utf8(), false);
                        self.pos = after;
                        self.in_run = true;
                        return true;
                    }
                    _ => {
                        self.pos = after;
                        if self.in_run {
                            // Last char of a run: already covered by the previous bigram.
                            self.in_run = false;
                            continue;
                        }
                        self.set(start, after, false);
                        return true;
                    }
                }
            } else {
                let mut end = after;
                for ch in self.text[after..].chars() {
                    if is_cjk(ch) || !ch.is_alphanumeric() {
                        break;
                    }
                    end += ch.len_utf8();
                }
                self.pos = end;
                self.in_run = false;
                if end - start > MAX_WORD_BYTES {
                    continue;
                }
                self.set(start, end, true);
                return true;
            }
        }
    }

    fn token(&self) -> &Token {
        &self.token
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.token
    }
}

/// Token texts in order (used to build queries with the same analysis as the index).
pub fn tokenize(text: &str) -> Vec<String> {
    let mut t = CjkTokenizer;
    let mut s = t.token_stream(text);
    let mut v = Vec::new();
    while s.advance() {
        v.push(s.token().text.clone());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn korean_bigrams() {
        assert_eq!(tokenize("보고서를 작성"), vec!["보고", "고서", "서를", "작성"]);
        assert_eq!(tokenize("책 한 권"), vec!["책", "한", "권"]);
    }

    #[test]
    fn mixed_scripts() {
        assert_eq!(tokenize("Hello, World 2024년 AI모델"), vec!["hello", "world", "2024", "년", "ai", "모델"]);
    }

    #[test]
    fn positions_are_consecutive() {
        let mut t = CjkTokenizer;
        let mut s = t.token_stream("가나다 abc");
        let mut pos = Vec::new();
        while s.advance() {
            pos.push(s.token().position);
        }
        assert_eq!(pos, vec![0, 1, 2]);
    }
}
