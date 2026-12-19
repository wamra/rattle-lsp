//! Conformance over the upstream corpus of `.rt` files.
//!
//! Set `RATTLE_CORPUS` to a clone of the upstream repository. Without it the test
//! prints a note and passes. The test fails only on a panic or a lossless
//! violation; the zero-error ratio is reported, not asserted.
//!
//! Run with `-- --nocapture` to see the report. `RATTLE_CORPUS_VERBOSE=N` also
//! prints up to N errors of the expected-valid files, with their source line.

use rattle_syntax::{parse, SyntaxError};
use std::collections::HashMap;
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            walk(&path, out);
        } else if path.extension().is_some_and(|e| e == "rt")
            && (kind.is_file() || (kind.is_symlink() && path.is_file()))
        {
            // Symbolic links to files count; links to directories are not followed.
            out.push(path);
        }
    }
}

fn line_of(text: &str, offset: usize) -> usize {
    text.as_bytes()
        .iter()
        .take(offset)
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

#[derive(Default)]
struct Group {
    files: usize,
    clean: usize,
    /// message -> (count, first example)
    messages: HashMap<String, (usize, String)>,
}

impl Group {
    fn add(&mut self, path: &str, text: &str, errors: &[SyntaxError]) {
        self.files += 1;
        if errors.is_empty() {
            self.clean += 1;
        }
        for error in errors {
            let line = line_of(text, usize::from(error.range.start()));
            let entry = self
                .messages
                .entry(error.message.clone())
                .or_insert((0, format!("{path}:{line}")));
            entry.0 += 1;
        }
    }

    fn report(&self, title: &str) {
        println!(
            "{title}: {} files, {} with zero syntax errors ({:.2}%)",
            self.files,
            self.clean,
            if self.files == 0 {
                0.0
            } else {
                100.0 * self.clean as f64 / self.files as f64
            }
        );
        let mut messages: Vec<_> = self.messages.iter().collect();
        messages.sort_by(|a, b| b.1 .0.cmp(&a.1 .0).then(a.0.cmp(b.0)));
        println!("  top error messages:");
        for (message, (count, example)) in messages.into_iter().take(30) {
            println!("  {count:6}  {message}  (e.g. {example})");
        }
    }
}

fn run(root: PathBuf) {
    let mut files = Vec::new();
    walk(&root, &mut files);
    let verbose: usize = std::env::var("RATTLE_CORPUS_VERBOSE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut shown = 0usize;
    let mut valid = Group::default();
    let mut invalid = Group::default();
    let (mut panics, mut lossy, mut unreadable) = (0usize, 0usize, 0usize);
    for path in &files {
        let relative = path.strip_prefix(&root).unwrap_or(path);
        let name = relative.to_string_lossy().replace('\\', "/");
        let Ok(bytes) = fs::read(path) else {
            unreadable += 1;
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            unreadable += 1;
            continue;
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let result = parse(&text);
            let round_trip = result.syntax().text().to_string() == text;
            (round_trip, result.errors().to_vec())
        }));
        let Ok((round_trip, errors)) = outcome else {
            panics += 1;
            println!("PANIC: {name}");
            continue;
        };
        if !round_trip {
            lossy += 1;
            println!("NOT LOSSLESS: {name}");
        }
        let expected_invalid = name.contains("rattle/tests/errors/");
        if expected_invalid {
            invalid.add(&name, &text, &errors);
        } else {
            valid.add(&name, &text, &errors);
            if verbose > 0 {
                for error in &errors {
                    if shown >= verbose {
                        break;
                    }
                    shown += 1;
                    let start = usize::from(error.range.start());
                    let line = line_of(&text, start);
                    let source = text.lines().nth(line - 1).unwrap_or("");
                    println!("{name}:{line}: {} | {}", error.message, source.trim());
                }
            }
        }
    }
    println!("corpus: {} files ({} unreadable)", files.len(), unreadable);
    println!("panics: {panics}");
    println!("lossless failures: {lossy}");
    valid.report("expected valid (outside rattle/tests/errors)");
    invalid.report("rattle/tests/errors");
    assert_eq!(panics, 0, "the parser panicked");
    assert_eq!(lossy, 0, "the tree did not reproduce its input");
}

#[test]
fn corpus_round_trips_and_conforms() {
    let Some(root) = std::env::var_os("RATTLE_CORPUS") else {
        println!("RATTLE_CORPUS is not set: skipping the corpus test");
        return;
    };
    let root = PathBuf::from(root);
    // On the test's own thread (2 MiB), so that stack use is part of what is tested.
    run(root);
}
