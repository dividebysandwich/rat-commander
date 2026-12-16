//! The character encoding a text buffer was read in, so it is written back in
//! the same one.
//!
//! A file that is valid UTF-8 is UTF-8. Anything else is read as Windows-1252
//! — the WHATWG mapping, in which every one of the 256 byte values stands for
//! exactly one character (the five bytes the code page leaves undefined map to
//! the C1 control characters of the same number). That makes the round trip
//! lossless: a file whose bytes are not UTF-8 comes back byte for byte when
//! saved untouched, and the Latin-1 and Windows-1252 text that such files
//! mostly hold is shown with the right letters. Decoding it as UTF-8 instead
//! would turn every such byte into U+FFFD and destroy it on save.

/// How a buffer's text is turned back into bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextEncoding {
    #[default]
    Utf8,
    /// Windows-1252 (a superset of Latin-1's printable range).
    Windows1252,
}

impl TextEncoding {
    /// A short name for the status line.
    pub fn label(self) -> &'static str {
        match self {
            TextEncoding::Utf8 => "UTF-8",
            TextEncoding::Windows1252 => "Windows-1252",
        }
    }
}

/// The characters of bytes 0x80–0x9F in Windows-1252 (WHATWG). The rest map
/// to the code point of the same number: 0x00–0x7F as ASCII, 0xA0–0xFF as
/// Latin-1.
const HIGH: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

/// Read `bytes` as text: UTF-8 when they are valid UTF-8, Windows-1252
/// otherwise.
pub fn decode(bytes: &[u8]) -> (String, TextEncoding) {
    match std::str::from_utf8(bytes) {
        Ok(s) => (s.to_string(), TextEncoding::Utf8),
        Err(_) => (decode_as(bytes, TextEncoding::Windows1252), TextEncoding::Windows1252),
    }
}

/// Read `bytes` in a known encoding (UTF-8 lossily, for text that is not a
/// file being edited).
pub fn decode_as(bytes: &[u8], encoding: TextEncoding) -> String {
    match encoding {
        TextEncoding::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
        TextEncoding::Windows1252 => bytes.iter().map(|&b| byte_char(b)).collect(),
    }
}

fn byte_char(b: u8) -> char {
    match b {
        0x80..=0x9F => HIGH[(b - 0x80) as usize],
        _ => char::from(b),
    }
}

fn char_byte(c: char) -> Option<u8> {
    match c as u32 {
        n @ (0..=0x7F | 0xA0..=0xFF) => Some(n as u8),
        _ => HIGH.iter().position(|&h| h == c).map(|i| 0x80 + i as u8),
    }
}

/// A character the encoding has no byte for, and where it is (a character
/// index into the text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unencodable {
    pub ch: char,
    pub at: usize,
}

/// Write `text` back as bytes in `encoding`.
pub fn encode(text: &str, encoding: TextEncoding) -> Result<Vec<u8>, Unencodable> {
    match encoding {
        TextEncoding::Utf8 => Ok(text.as_bytes().to_vec()),
        TextEncoding::Windows1252 => text
            .chars()
            .enumerate()
            .map(|(at, ch)| char_byte(ch).ok_or(Unencodable { ch, at }))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_byte_survives_the_round_trip() {
        let all: Vec<u8> = (0..=255u8).collect();
        let (text, enc) = decode(&all);
        assert_eq!(enc, TextEncoding::Windows1252);
        assert_eq!(text.chars().count(), 256, "one character per byte");
        assert_eq!(encode(&text, enc).unwrap(), all);
    }

    #[test]
    fn utf8_stays_utf8_and_latin1_reads_as_letters() {
        let (text, enc) = decode("grüße €".as_bytes());
        assert_eq!((text.as_str(), enc), ("grüße €", TextEncoding::Utf8));
        let (text, enc) = decode(b"caf\xe9 \x80 \x93quoted\x94");
        assert_eq!(enc, TextEncoding::Windows1252);
        assert_eq!(text, "café € “quoted”");
        assert_eq!(encode(&text, enc).unwrap(), b"caf\xe9 \x80 \x93quoted\x94");
    }

    #[test]
    fn a_character_the_code_page_lacks_is_reported() {
        let err = encode("ok ✓", TextEncoding::Windows1252).unwrap_err();
        assert_eq!(err, Unencodable { ch: '✓', at: 3 });
        assert_eq!(encode("ok ✓", TextEncoding::Utf8).unwrap(), "ok ✓".as_bytes());
    }
}
