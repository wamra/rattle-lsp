//! Byte offset <-> LSP position conversion.
//!
//! LSP columns count code units of the negotiated position encoding: UTF-16
//! code units by default, or UTF-8 bytes when the client offers `utf-8`.
//! Line terminators are `\n`, `\r\n` and a lone `\r`. All conversions are
//! total: out-of-range input is clamped and mid-character input is rounded
//! down to the start of the character.

use std::sync::Arc;

use lsp_types::{Position, PositionEncodingKind, Range};

/// A half-open byte range `start..end` in a document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ByteRange {
    pub start: u32,
    pub end: u32,
}

impl ByteRange {
    pub fn new(start: u32, end: u32) -> Self {
        ByteRange { start, end }
    }
}

/// The unit in which LSP columns are counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PositionEncoding {
    Utf8,
    #[default]
    Utf16,
}

impl PositionEncoding {
    /// Picks `utf-8` when the client offers it, otherwise `utf-16`.
    pub fn negotiate(offered: Option<&[PositionEncodingKind]>) -> Self {
        match offered {
            Some(kinds) if kinds.contains(&PositionEncodingKind::UTF8) => PositionEncoding::Utf8,
            _ => PositionEncoding::Utf16,
        }
    }

    /// The value to advertise in `capabilities.positionEncoding`.
    pub fn kind(self) -> PositionEncodingKind {
        match self {
            PositionEncoding::Utf8 => PositionEncodingKind::UTF8,
            PositionEncoding::Utf16 => PositionEncodingKind::UTF16,
        }
    }

    fn units(self, c: char) -> u32 {
        match self {
            PositionEncoding::Utf8 => c.len_utf8() as u32,
            PositionEncoding::Utf16 => c.len_utf16() as u32,
        }
    }
}

fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Line table for one version of a document's text.
#[derive(Clone, Debug)]
pub struct LineIndex {
    text: Arc<str>,
    line_starts: Vec<usize>,
    encoding: PositionEncoding,
}

impl LineIndex {
    pub fn new(text: Arc<str>, encoding: PositionEncoding) -> Self {
        let bytes = text.as_bytes();
        let mut line_starts = vec![0];
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\n' => line_starts.push(i + 1),
                b'\r' => {
                    if bytes.get(i + 1) == Some(&b'\n') {
                        i += 1;
                    }
                    line_starts.push(i + 1);
                }
                _ => {}
            }
            i += 1;
        }
        LineIndex {
            text,
            line_starts,
            encoding,
        }
    }

    pub fn text(&self) -> &Arc<str> {
        &self.text
    }

    pub fn encoding(&self) -> PositionEncoding {
        self.encoding
    }

    /// Number of lines; a trailing terminator starts a final empty line.
    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// End of the line's content (exclusive), before its terminator.
    fn content_end(&self, line: usize) -> usize {
        let start = self.line_starts[line];
        match self.line_starts.get(line + 1) {
            None => self.text.len(),
            Some(&next) => {
                let bytes = self.text.as_bytes();
                let mut end = next;
                if end > start && bytes[end - 1] == b'\n' {
                    end -= 1;
                }
                if end > start && bytes[end - 1] == b'\r' {
                    end -= 1;
                }
                end
            }
        }
    }

    /// Converts a byte offset to a position. Offsets past the end clamp to
    /// the end; offsets inside a character or a line terminator clamp to the
    /// character start or the end of the line's content.
    pub fn position(&self, offset: u32) -> Position {
        let mut off = (offset as usize).min(self.text.len());
        while !self.text.is_char_boundary(off) {
            off -= 1;
        }
        let line = self.line_starts.partition_point(|&s| s <= off) - 1;
        let start = self.line_starts[line];
        let off = off.min(self.content_end(line));
        let col: u32 = self.text[start..off]
            .chars()
            .map(|c| self.encoding.units(c))
            .fold(0u32, u32::saturating_add);
        Position::new(to_u32(line), col)
    }

    /// Converts a position to a byte offset. Lines past the end clamp to the
    /// end of the text, columns past the end of a line clamp to its content
    /// end, and a column inside a character rounds down to its start.
    pub fn offset(&self, pos: Position) -> u32 {
        let line = pos.line as usize;
        if line >= self.line_starts.len() {
            return to_u32(self.text.len());
        }
        let start = self.line_starts[line];
        let end = self.content_end(line);
        let mut units = 0u32;
        let mut off = start;
        for c in self.text[start..end].chars() {
            let u = self.encoding.units(c);
            if units.saturating_add(u) > pos.character {
                break;
            }
            units += u;
            off += c.len_utf8();
        }
        to_u32(off)
    }

    pub fn range(&self, r: ByteRange) -> Range {
        Range::new(self.position(r.start), self.position(r.end))
    }

    /// Converts an LSP range to byte offsets; an inverted range collapses to
    /// an empty range at its start.
    pub fn byte_range(&self, r: Range) -> ByteRange {
        let start = self.offset(r.start);
        let end = self.offset(r.end).max(start);
        ByteRange { start, end }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idx(text: &str, enc: PositionEncoding) -> LineIndex {
        LineIndex::new(Arc::from(text), enc)
    }
    fn u16i(text: &str) -> LineIndex {
        idx(text, PositionEncoding::Utf16)
    }
    fn u8i(text: &str) -> LineIndex {
        idx(text, PositionEncoding::Utf8)
    }
    fn p(l: u32, c: u32) -> Position {
        Position::new(l, c)
    }

    #[test]
    fn negotiation() {
        assert_eq!(PositionEncoding::negotiate(None), PositionEncoding::Utf16);
        assert_eq!(
            PositionEncoding::negotiate(Some(&[])),
            PositionEncoding::Utf16
        );
        let u16_only = [PositionEncodingKind::UTF16];
        assert_eq!(
            PositionEncoding::negotiate(Some(&u16_only)),
            PositionEncoding::Utf16
        );
        let utf32 = [PositionEncodingKind::UTF32];
        assert_eq!(
            PositionEncoding::negotiate(Some(&utf32)),
            PositionEncoding::Utf16
        );
        let both = [PositionEncodingKind::UTF16, PositionEncodingKind::UTF8];
        assert_eq!(
            PositionEncoding::negotiate(Some(&both)),
            PositionEncoding::Utf8
        );
        assert_eq!(PositionEncoding::Utf8.kind().as_str(), "utf-8");
        assert_eq!(PositionEncoding::Utf16.kind().as_str(), "utf-16");
    }

    #[test]
    fn empty_text() {
        let i = u16i("");
        assert_eq!(i.line_count(), 1);
        assert_eq!(i.position(0), p(0, 0));
        assert_eq!(i.position(10), p(0, 0));
        assert_eq!(i.offset(p(0, 5)), 0);
        assert_eq!(i.offset(p(3, 0)), 0);
    }

    #[test]
    fn ascii_lf() {
        let i = u16i("ab\ncd\n");
        assert_eq!(i.line_count(), 3);
        assert_eq!(i.position(0), p(0, 0));
        assert_eq!(i.position(2), p(0, 2));
        assert_eq!(i.position(3), p(1, 0));
        assert_eq!(i.position(5), p(1, 2));
        assert_eq!(i.position(6), p(2, 0));
        assert_eq!(i.offset(p(1, 1)), 4);
        assert_eq!(i.offset(p(2, 0)), 6);
    }

    #[test]
    fn crlf_and_lone_cr() {
        let i = u16i("a\r\nb\rc\nd");
        assert_eq!(i.line_count(), 4);
        assert_eq!(i.position(3), p(1, 0)); // 'b'
        assert_eq!(i.position(5), p(2, 0)); // 'c'
        assert_eq!(i.position(7), p(3, 0)); // 'd'
        assert_eq!(i.offset(p(1, 0)), 3);
        assert_eq!(i.offset(p(2, 0)), 5);
        assert_eq!(i.offset(p(3, 1)), 8);
        // Column past the end of line 0 stops before "\r\n".
        assert_eq!(i.offset(p(0, 99)), 1);
        // Offset between '\r' and '\n' clamps to the end of the content.
        assert_eq!(i.position(2), p(0, 1));
        assert_eq!(i.position(1), p(0, 1));
        // Column past the end of the lone-\r line.
        assert_eq!(i.offset(p(1, 99)), 4);
    }

    #[test]
    fn cr_at_end_and_blank_lines() {
        let i = u16i("\r\n\r\n");
        assert_eq!(i.line_count(), 3);
        assert_eq!(i.position(2), p(1, 0));
        assert_eq!(i.position(4), p(2, 0));
        assert_eq!(i.offset(p(1, 7)), 2);
        let j = u16i("x\r");
        assert_eq!(j.line_count(), 2);
        assert_eq!(j.position(2), p(1, 0));
        assert_eq!(j.position(1), p(0, 1));
    }

    #[test]
    fn multibyte_utf16() {
        // 'é' is 2 bytes / 1 unit; U+1D11E is 4 bytes / 2 units; '中' 3 bytes / 1 unit.
        let t = "é𝄞中x";
        let i = u16i(t);
        assert_eq!(i.position(0), p(0, 0));
        assert_eq!(i.position(2), p(0, 1));
        assert_eq!(i.position(6), p(0, 3));
        assert_eq!(i.position(9), p(0, 4));
        assert_eq!(i.position(10), p(0, 5));
        assert_eq!(i.offset(p(0, 1)), 2);
        assert_eq!(i.offset(p(0, 3)), 6);
        assert_eq!(i.offset(p(0, 4)), 9);
        assert_eq!(i.offset(p(0, 5)), 10);
        // Inside the surrogate pair: rounds down to the start of the character.
        assert_eq!(i.offset(p(0, 2)), 2);
    }

    #[test]
    fn multibyte_utf8() {
        let t = "é𝄞中x";
        let i = u8i(t);
        assert_eq!(i.position(2), p(0, 2));
        assert_eq!(i.position(6), p(0, 6));
        assert_eq!(i.position(10), p(0, 10));
        assert_eq!(i.offset(p(0, 6)), 6);
        // Column inside a multi-byte character rounds down.
        assert_eq!(i.offset(p(0, 3)), 2);
        assert_eq!(i.offset(p(0, 8)), 6);
    }

    #[test]
    fn offset_inside_char_rounds_down() {
        let i = u16i("é𝄞");
        assert_eq!(i.position(1), p(0, 0));
        assert_eq!(i.position(3), p(0, 1));
        assert_eq!(i.position(5), p(0, 1));
    }

    #[test]
    fn clamping() {
        let i = u16i("ab\ncd");
        assert_eq!(i.offset(p(0, 100)), 2);
        assert_eq!(i.offset(p(1, 100)), 5);
        assert_eq!(i.offset(p(2, 0)), 5);
        assert_eq!(i.offset(p(u32::MAX, u32::MAX)), 5);
        assert_eq!(i.position(u32::MAX), p(1, 2));
        assert_eq!(i.offset(p(0, u32::MAX)), 2);
    }

    #[test]
    fn roundtrip_every_boundary() {
        for enc in [PositionEncoding::Utf8, PositionEncoding::Utf16] {
            let text = "fn é() {\r\n  𝄞 = 中;\r\n}\rlast\n";
            let i = idx(text, enc);
            for off in 0..=text.len() {
                if !text.is_char_boundary(off) {
                    continue;
                }
                let pos = i.position(off as u32);
                let back = i.offset(pos) as usize;
                // Offsets inside a terminator clamp back to the content end.
                if text[..off].ends_with('\r') && text[off..].starts_with('\n') {
                    assert!(back < off);
                } else {
                    assert_eq!(back, off, "enc {enc:?} offset {off}");
                }
            }
        }
    }

    #[test]
    fn ranges() {
        let i = u16i("a𝄞b\nc");
        let r = i.range(ByteRange::new(1, 6));
        assert_eq!(r, Range::new(p(0, 1), p(0, 4)));
        assert_eq!(i.byte_range(r), ByteRange::new(1, 6));
        let inverted = Range::new(p(1, 0), p(0, 0));
        assert_eq!(i.byte_range(inverted), ByteRange::new(7, 7));
    }
}
