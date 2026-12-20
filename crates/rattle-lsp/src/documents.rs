//! In-memory store of open documents with full and incremental sync.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use lsp_types::{TextDocumentContentChangeEvent, Uri};

use crate::line_index::{LineIndex, PositionEncoding};

/// One open document: text, client version and line table.
#[derive(Clone, Debug)]
pub struct Document {
    pub text: Arc<str>,
    pub version: i32,
    pub index: LineIndex,
}

/// A change was sent for a document that is not open.
#[derive(Debug, PartialEq, Eq)]
pub struct NotOpen(pub String);

impl fmt::Display for NotOpen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "document is not open: {}", self.0)
    }
}

impl std::error::Error for NotOpen {}

#[derive(Debug)]
pub struct Documents {
    docs: HashMap<Uri, Document>,
    encoding: PositionEncoding,
}

impl Documents {
    pub fn new(encoding: PositionEncoding) -> Self {
        Documents {
            docs: HashMap::new(),
            encoding,
        }
    }

    pub fn encoding(&self) -> PositionEncoding {
        self.encoding
    }

    pub fn get(&self, uri: &Uri) -> Option<&Document> {
        self.docs.get(uri)
    }

    /// The URIs of the open documents.
    pub fn uris(&self) -> Vec<Uri> {
        self.docs.keys().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    /// Opens (or replaces) a document.
    pub fn open(&mut self, uri: Uri, version: i32, text: String) -> &Document {
        let text: Arc<str> = Arc::from(text);
        let index = LineIndex::new(text.clone(), self.encoding);
        let doc = Document {
            text,
            version,
            index,
        };
        self.docs.insert(uri.clone(), doc);
        &self.docs[&uri]
    }

    /// Applies content changes in order. A change without a range replaces
    /// the whole text.
    pub fn change(
        &mut self,
        uri: &Uri,
        version: i32,
        changes: Vec<TextDocumentContentChangeEvent>,
    ) -> Result<&Document, NotOpen> {
        let encoding = self.encoding;
        let doc = self
            .docs
            .get_mut(uri)
            .ok_or_else(|| NotOpen(uri.as_str().to_owned()))?;
        let mut text = doc.text.clone();
        let mut index = doc.index.clone();
        for change in changes {
            let new_text: Arc<str> = match change.range {
                None => Arc::from(change.text),
                Some(range) => {
                    let r = index.byte_range(range);
                    let (start, end) = (r.start as usize, r.end as usize);
                    let mut s =
                        String::with_capacity(text.len() - (end - start) + change.text.len());
                    s.push_str(&text[..start]);
                    s.push_str(&change.text);
                    s.push_str(&text[end..]);
                    Arc::from(s)
                }
            };
            index = LineIndex::new(new_text.clone(), encoding);
            text = new_text;
        }
        *doc = Document {
            text,
            version,
            index,
        };
        Ok(&*doc)
    }

    /// Closes a document; returns whether it was open.
    pub fn close(&mut self, uri: &Uri) -> bool {
        self.docs.remove(uri).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{Position, Range};
    use std::str::FromStr;

    fn uri(s: &str) -> Uri {
        Uri::from_str(s).unwrap()
    }
    fn ranged(sl: u32, sc: u32, el: u32, ec: u32, text: &str) -> TextDocumentContentChangeEvent {
        TextDocumentContentChangeEvent {
            range: Some(Range::new(Position::new(sl, sc), Position::new(el, ec))),
            range_length: None,
            text: text.to_owned(),
        }
    }
    fn full(text: &str) -> TextDocumentContentChangeEvent {
        TextDocumentContentChangeEvent {
            range: None,
            range_length: None,
            text: text.to_owned(),
        }
    }

    #[test]
    fn open_get_close() {
        let mut d = Documents::new(PositionEncoding::Utf16);
        let u = uri("file:///a.rt");
        assert!(d.is_empty());
        assert_eq!(&*d.open(u.clone(), 3, "hi".into()).text, "hi");
        assert_eq!(d.get(&u).map(|x| x.version), Some(3));
        assert_eq!(d.len(), 1);
        assert!(d.close(&u));
        assert!(!d.close(&u));
        assert!(d.get(&u).is_none());
    }

    #[test]
    fn full_sync_replaces() {
        let mut d = Documents::new(PositionEncoding::Utf16);
        let u = uri("file:///a.rt");
        d.open(u.clone(), 1, "old".into());
        let doc = d.change(&u, 2, vec![full("new\ntext")]).unwrap();
        assert_eq!(&*doc.text, "new\ntext");
        assert_eq!(doc.version, 2);
        assert_eq!(doc.index.line_count(), 2);
    }

    #[test]
    fn incremental_in_order() {
        let mut d = Documents::new(PositionEncoding::Utf16);
        let u = uri("file:///a.rt");
        d.open(u.clone(), 1, "let x = 1;\nlet y = 2;\n".into());
        // Second edit's range refers to the text after the first edit.
        let doc = d
            .change(
                &u,
                2,
                vec![ranged(0, 4, 0, 5, "xyz"), ranged(0, 10, 0, 11, "42")],
            )
            .unwrap();
        assert_eq!(&*doc.text, "let xyz = 42;\nlet y = 2;\n");
        // Insert (empty range) and delete (empty text).
        let doc = d
            .change(
                &u,
                3,
                vec![ranged(1, 0, 1, 0, "// c\n"), ranged(0, 3, 0, 7, "")],
            )
            .unwrap();
        assert_eq!(&*doc.text, "let = 42;\n// c\nlet y = 2;\n");
    }

    #[test]
    fn incremental_multibyte_utf16() {
        let mut d = Documents::new(PositionEncoding::Utf16);
        let u = uri("file:///a.rt");
        d.open(u.clone(), 1, "a𝄞é = 1\n".into());
        // 'a'=1 unit, '𝄞'=2, 'é'=1 -> '=' at col 5; replace "= 1" (cols 5..8).
        let doc = d.change(&u, 2, vec![ranged(0, 5, 0, 8, "中")]).unwrap();
        assert_eq!(&*doc.text, "a𝄞é 中\n");
        // Replace the surrogate pair as a whole.
        let doc = d.change(&u, 3, vec![ranged(0, 1, 0, 3, "-")]).unwrap();
        assert_eq!(&*doc.text, "a-é 中\n");
    }

    #[test]
    fn incremental_multibyte_utf8() {
        let mut d = Documents::new(PositionEncoding::Utf8);
        let u = uri("file:///a.rt");
        d.open(u.clone(), 1, "a𝄞é = 1\n".into());
        // bytes: a(1) 𝄞(4) é(2) -> ' ' at 7, '=' at 8.
        let doc = d.change(&u, 2, vec![ranged(0, 8, 0, 11, "中")]).unwrap();
        assert_eq!(&*doc.text, "a𝄞é 中\n");
    }

    #[test]
    fn edits_across_lines_and_crlf() {
        let mut d = Documents::new(PositionEncoding::Utf16);
        let u = uri("file:///a.rt");
        d.open(u.clone(), 1, "one\r\ntwo\r\nthree".into());
        let doc = d.change(&u, 2, vec![ranged(0, 1, 2, 2, "-")]).unwrap();
        assert_eq!(&*doc.text, "o-ree");
        assert_eq!(doc.index.line_count(), 1);
    }

    #[test]
    fn out_of_range_edit_is_clamped() {
        let mut d = Documents::new(PositionEncoding::Utf16);
        let u = uri("file:///a.rt");
        d.open(u.clone(), 1, "abc".into());
        let doc = d.change(&u, 2, vec![ranged(5, 0, 9, 9, "Z")]).unwrap();
        assert_eq!(&*doc.text, "abcZ");
    }

    #[test]
    fn change_on_unopened_document_fails() {
        let mut d = Documents::new(PositionEncoding::Utf16);
        let u = uri("file:///nope.rt");
        assert_eq!(
            d.change(&u, 1, vec![full("x")]).unwrap_err(),
            NotOpen(u.as_str().to_owned())
        );
    }
}
