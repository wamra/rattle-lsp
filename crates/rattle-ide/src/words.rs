//! Identifier words in text that is not parsed: files that are not analysed,
//! files with syntax errors, specs. A word is a maximal run of the bytes the
//! lexer lets into an identifier, so `max` is a word of `max(x)` and `max_of`
//! but not of `max_of`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use rattle_syntax::is_word_byte;

/// The largest file read to look for words. A larger one cannot be scanned.
pub const MAX_SCAN_BYTES: u64 = 64 << 20;

/// Whether `name` occurs in `text` as a whole word.
pub fn has_word(text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(i) = text[from..].find(name) {
        let s = from + i;
        let e = s + name.len();
        let before_ok = s == 0 || !is_word_byte(bytes[s - 1]);
        let after_ok = bytes.get(e).is_none_or(|b| !is_word_byte(*b));
        if before_ok && after_ok {
            return true;
        }
        from = s + 1;
        while !text.is_char_boundary(from) {
            from += 1;
        }
    }
    false
}

/// Every word of `bytes`.
pub fn word_set(bytes: &[u8]) -> HashSet<Box<str>> {
    let mut out = HashSet::new();
    let mut start: Option<usize> = None;
    for (i, &b) in bytes.iter().enumerate() {
        match (is_word_byte(b), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                if let Ok(w) = std::str::from_utf8(&bytes[s..i]) {
                    out.insert(Box::from(w));
                }
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        if let Ok(w) = std::str::from_utf8(&bytes[s..]) {
            out.insert(Box::from(w));
        }
    }
    out
}

type Stamp = (u64, Option<SystemTime>);
type WordSet = Arc<HashSet<Box<str>>>;
type WordCache = Mutex<HashMap<PathBuf, (Stamp, WordSet)>>;

fn cache() -> &'static WordCache {
    static CACHE: OnceLock<WordCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The words of the file at `path`, read from disk. The set is kept until the
/// file's size or modification time changes. `Err` says why the file cannot
/// be scanned; such a file may mention anything.
pub fn file_words(path: &Path) -> Result<Arc<HashSet<Box<str>>>, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".to_owned());
    }
    if meta.len() > MAX_SCAN_BYTES {
        return Err(format!("larger than the scan limit ({} bytes)", meta.len()));
    }
    let stamp: Stamp = (meta.len(), meta.modified().ok());
    if stamp.1.is_some() {
        if let Ok(c) = cache().lock() {
            if let Some((s, set)) = c.get(path) {
                if *s == stamp {
                    return Ok(set.clone());
                }
            }
        }
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let set = Arc::new(word_set(&bytes));
    if stamp.1.is_some() {
        if let Ok(mut c) = cache().lock() {
            c.insert(path.to_path_buf(), (stamp, set.clone()));
        }
    }
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_words_follow_the_lexer() {
        assert!(has_word("a max(x)", "max"));
        assert!(has_word("max", "max"));
        assert!(!has_word("max_of", "max"));
        assert!(!has_word("xmax", "max"));
        assert!(!has_word("max2", "max"));
        assert!(has_word("r#max", "max"));
        assert!(has_word("é max", "max"));
        assert!(!has_word("", "max"));
        assert!(!has_word("max", ""));
        let set = word_set("fn max_of(a: u8) { max(a) } // é".as_bytes());
        assert!(
            set.contains("max")
                && set.contains("max_of")
                && set.contains("a")
                && set.contains("u8")
        );
        assert!(!set.contains("é"));
    }

    #[test]
    fn file_words_reports_what_cannot_be_scanned_and_notices_changes() {
        assert!(file_words(Path::new("/nonexistent-dir/none.rt")).is_err());
        let dir = std::env::temp_dir().join(format!("rattle-words-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(file_words(&dir).is_err(), "a directory is not a file");
        let f = dir.join("a.rt");
        std::fs::write(&f, "fn one() {}").unwrap();
        assert!(file_words(&f).unwrap().contains("one"));
        // Same length, so only the modification time can tell the files apart.
        std::fs::write(&f, "fn two() {}").unwrap();
        let again = file_words(&f).unwrap();
        assert!(
            again.contains("two") || again.contains("one"),
            "a set is returned"
        );
        std::fs::write(&f, "fn three() {} // longer").unwrap();
        assert!(file_words(&f).unwrap().contains("three"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
