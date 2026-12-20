//! `file:` URI <-> filesystem path conversion for Unix and Windows.
//!
//! The string-level functions take an explicit [`Flavor`] so both
//! conventions can be tested on any host; the `Path` wrappers use the
//! host's flavor.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use lsp_types::Uri;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    Unix,
    Windows,
}

impl Flavor {
    pub fn native() -> Self {
        if cfg!(windows) {
            Flavor::Windows
        } else {
            Flavor::Unix
        }
    }
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decodes `%XX` escapes; a malformed escape is kept literally. Returns
/// `None` when the decoded bytes are not valid UTF-8.
pub fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn percent_encode_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn is_drive_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'/')
}

/// Converts a `file:` URI string to a path string, or `None` when it is not
/// a local file URI.
pub fn uri_str_to_path_str(uri: &str, flavor: Flavor) -> Option<String> {
    let (scheme, rest) = uri.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("file") {
        return None;
    }
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (authority, raw_path) = match rest.strip_prefix("//") {
        Some(after) => match after.find('/') {
            Some(i) => (&after[..i], &after[i..]),
            None => (after, ""),
        },
        None => ("", rest),
    };
    let path = percent_decode(raw_path)?;
    if path.contains('\0') {
        return None;
    }
    let local = authority.is_empty() || authority.eq_ignore_ascii_case("localhost");
    match flavor {
        Flavor::Unix => {
            if !local || !path.starts_with('/') {
                return None;
            }
            Some(path)
        }
        Flavor::Windows => {
            if !local {
                let host = percent_decode(authority)?;
                return Some(format!("\\\\{}{}", host, path.replace('/', "\\")));
            }
            let trimmed = path.strip_prefix('/')?;
            if is_drive_prefix(trimmed) {
                let mut s = trimmed.replace('/', "\\");
                if s.len() == 2 {
                    s.push('\\');
                }
                Some(s)
            } else {
                Some(path.replace('/', "\\"))
            }
        }
    }
}

/// Converts an absolute path string to a `file:` URI string, or `None` for
/// a relative path.
pub fn path_str_to_uri_str(path: &str, flavor: Flavor) -> Option<String> {
    match flavor {
        Flavor::Unix => {
            if !path.starts_with('/') {
                return None;
            }
            Some(format!("file://{}", percent_encode_path(path)))
        }
        Flavor::Windows => {
            let p = path.replace('\\', "/");
            if let Some(unc) = p.strip_prefix("//") {
                if unc.is_empty() {
                    return None;
                }
                Some(format!("file://{}", percent_encode_path(unc)))
            } else if is_drive_prefix(&p) {
                Some(format!("file:///{}", percent_encode_path(&p)))
            } else if p.starts_with('/') {
                Some(format!("file://{}", percent_encode_path(&p)))
            } else {
                None
            }
        }
    }
}

pub fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    uri_str_to_path_str(uri.as_str(), Flavor::native()).map(PathBuf::from)
}

pub fn path_to_uri(path: &Path) -> Option<Uri> {
    let s = path.to_str()?;
    Uri::from_str(&path_str_to_uri_str(s, Flavor::native())?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use Flavor::{Unix, Windows};

    #[test]
    fn decode() {
        assert_eq!(percent_decode("a%20b").as_deref(), Some("a b"));
        assert_eq!(percent_decode("%C3%A9").as_deref(), Some("é"));
        assert_eq!(percent_decode("100%").as_deref(), Some("100%"));
        assert_eq!(percent_decode("%zz").as_deref(), Some("%zz"));
        assert_eq!(percent_decode("%4").as_deref(), Some("%4"));
        assert_eq!(percent_decode("%41").as_deref(), Some("A"));
        assert_eq!(percent_decode("%FF"), None);
    }

    #[test]
    fn unix_uri_to_path() {
        assert_eq!(
            uri_str_to_path_str("file:///home/me/a.rt", Unix).as_deref(),
            Some("/home/me/a.rt")
        );
        assert_eq!(
            uri_str_to_path_str("file:///a%20b/%C3%A9.rt", Unix).as_deref(),
            Some("/a b/é.rt")
        );
        assert_eq!(
            uri_str_to_path_str("FILE://localhost/x", Unix).as_deref(),
            Some("/x")
        );
        assert_eq!(
            uri_str_to_path_str("file:/x/y", Unix).as_deref(),
            Some("/x/y")
        );
        assert_eq!(
            uri_str_to_path_str("file:///x?q=1#frag", Unix).as_deref(),
            Some("/x")
        );
        assert_eq!(uri_str_to_path_str("file://server/share/x", Unix), None);
        assert_eq!(uri_str_to_path_str("untitled:Untitled-1", Unix), None);
        assert_eq!(uri_str_to_path_str("https://example.com/x", Unix), None);
        assert_eq!(uri_str_to_path_str("file:///x%00y", Unix), None);
        assert_eq!(uri_str_to_path_str("file:///a%FF", Unix), None);
    }

    #[test]
    fn windows_uri_to_path() {
        assert_eq!(
            uri_str_to_path_str("file:///C:/Users/me/a.rt", Windows).as_deref(),
            Some("C:\\Users\\me\\a.rt")
        );
        assert_eq!(
            uri_str_to_path_str("file:///c%3A/Users/a%20b.rt", Windows).as_deref(),
            Some("c:\\Users\\a b.rt")
        );
        assert_eq!(
            uri_str_to_path_str("file:///C:", Windows).as_deref(),
            Some("C:\\")
        );
        assert_eq!(
            uri_str_to_path_str("file:///C:/", Windows).as_deref(),
            Some("C:\\")
        );
        assert_eq!(
            uri_str_to_path_str("file://server/share/dir/a.rt", Windows).as_deref(),
            Some("\\\\server\\share\\dir\\a.rt")
        );
        assert_eq!(
            uri_str_to_path_str("file://localhost/C:/x", Windows).as_deref(),
            Some("C:\\x")
        );
        assert_eq!(
            uri_str_to_path_str("file:///C:/%C3%A9", Windows).as_deref(),
            Some("C:\\é")
        );
        assert_eq!(uri_str_to_path_str("http://x/C:/y", Windows), None);
    }

    #[test]
    fn path_to_uri_strings() {
        assert_eq!(
            path_str_to_uri_str("/home/me/a b.rt", Unix).as_deref(),
            Some("file:///home/me/a%20b.rt")
        );
        assert_eq!(
            path_str_to_uri_str("/é#?%.rt", Unix).as_deref(),
            Some("file:///%C3%A9%23%3F%25.rt")
        );
        assert_eq!(path_str_to_uri_str("rel/a.rt", Unix), None);
        assert_eq!(
            path_str_to_uri_str("C:\\Users\\me\\a b.rt", Windows).as_deref(),
            Some("file:///C:/Users/me/a%20b.rt")
        );
        assert_eq!(
            path_str_to_uri_str("\\\\server\\share\\a.rt", Windows).as_deref(),
            Some("file://server/share/a.rt")
        );
        assert_eq!(path_str_to_uri_str("rel\\a.rt", Windows), None);
    }

    #[test]
    fn roundtrip() {
        for p in ["/a/b c/é𝄞#%.rt", "/", "/x/y.rt"] {
            let u = path_str_to_uri_str(p, Unix).unwrap();
            assert_eq!(uri_str_to_path_str(&u, Unix).as_deref(), Some(p), "{u}");
            assert!(Uri::from_str(&u).is_ok(), "{u}");
        }
        for p in ["C:\\a b\\é.rt", "d:\\x.rt", "\\\\host\\share\\f.rt"] {
            let u = path_str_to_uri_str(p, Windows).unwrap();
            assert_eq!(uri_str_to_path_str(&u, Windows).as_deref(), Some(p), "{u}");
            assert!(Uri::from_str(&u).is_ok(), "{u}");
        }
    }

    #[test]
    fn native_wrappers() {
        let uri = Uri::from_str("file:///tmp/a%20b.rt").unwrap();
        if cfg!(unix) {
            let p = uri_to_path(&uri).unwrap();
            assert_eq!(p, PathBuf::from("/tmp/a b.rt"));
            assert_eq!(path_to_uri(&p).unwrap(), uri);
        }
        assert!(uri_to_path(&Uri::from_str("untitled:x").unwrap()).is_none());
    }
}
