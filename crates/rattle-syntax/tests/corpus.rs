//! Conformance over the upstream corpus of `.rt` files.
//!
//! Set `RATTLE_CORPUS` to a clone of the upstream repository (see
//! `scripts/fetch-corpus.sh`). Without it the test prints a note and passes. The
//! test fails on a panic, a lossless violation, or a regression of the numbers
//! pinned at the end of this file; everything else is reported.
//!
//! Acceptance (the other half of rejection): the expected-valid files parse
//! without errors. Strictness: the syntax errors that the compiler reports in
//! its `.stderr` goldens must be reported by this parser too, and on the same
//! line. Tree quality: real syntax must not end up in `ERROR` nodes or in
//! unparsed token trees.
//!
//! Run with `-- --nocapture` to see the report. `RATTLE_CORPUS_VERBOSE=N` also
//! prints up to N errors of the expected-valid files, with their source line.

use rattle_syntax::{parse, SyntaxError, SyntaxKind, SyntaxNode};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};

// ---- files ----

fn walk(dir: &Path, out: &mut Vec<PathBuf>, extensions: &[&str]) {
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
            walk(&path, out, extensions);
        } else if path
            .extension()
            .is_some_and(|e| extensions.iter().any(|x| e == *x))
            && (kind.is_file() || (kind.is_symlink() && path.is_file()))
        {
            // Symbolic links to files count; links to directories are not followed.
            out.push(path);
        }
    }
}

/// A file is expected to fail when it lies in a directory named `errors` that has
/// a directory named `tests` above it (`tests/errors`, `tests/language/errors`,
/// `compiler/traits/tests/errors`, ...).
fn is_error_path(relative: &str) -> bool {
    let parts: Vec<&str> = relative.split('/').collect();
    let dirs = parts.get(..parts.len().saturating_sub(1)).unwrap_or(&[]);
    dirs.iter()
        .enumerate()
        .any(|(i, d)| *d == "errors" && dirs.get(..i).is_some_and(|up| up.contains(&"tests")))
}

fn line_of(text: &str, offset: usize) -> usize {
    text.as_bytes()
        .iter()
        .take(offset)
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

fn relative_name(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

struct Parsed {
    round_trip: bool,
    errors: Vec<SyntaxError>,
    syntax: SyntaxNode,
}

fn parse_checked(text: &str) -> Option<Parsed> {
    catch_unwind(AssertUnwindSafe(|| {
        let result = parse(text);
        let syntax = result.syntax();
        Parsed {
            round_trip: syntax.text() == text,
            errors: result.errors().to_vec(),
            syntax,
        }
    }))
    .ok()
}

fn read_text(path: &Path) -> Option<String> {
    String::from_utf8(fs::read(path).ok()?).ok()
}

// ---- acceptance report ----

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

// ---- tree shape ----

/// Bytes that sit where real syntax should have been parsed structurally.
#[derive(Default)]
struct Shape {
    total: usize,
    under_error: usize,
    under_loose_trees: usize,
    /// Parent kind of the outermost loose token tree -> (bytes, example).
    loose_parents: BTreeMap<String, (usize, String)>,
    error_examples: Vec<String>,
}

fn is_ground(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::MACRO_RULES
            | SyntaxKind::MACRO_CALL
            | SyntaxKind::ATTR
            | SyntaxKind::CONTRACT_BODY
    )
}

impl Shape {
    fn add(&mut self, name: &str, text: &str, root: &SyntaxNode) {
        self.total += text.len();
        let mut preorder = root.preorder();
        while let Some(event) = preorder.next() {
            let rowan::WalkEvent::Enter(node) = event else {
                continue;
            };
            let kind = node.kind();
            let len = usize::from(node.text_range().len());
            if kind == SyntaxKind::ERROR {
                self.under_error += len;
                if self.error_examples.len() < 12 {
                    let line = line_of(text, usize::from(node.text_range().start()));
                    self.error_examples.push(format!("{name}:{line}"));
                }
                preorder.skip_subtree();
            } else if is_ground(kind) {
                preorder.skip_subtree();
            } else if kind == SyntaxKind::TOKEN_TREE {
                self.under_loose_trees += len;
                let parent = node
                    .parent()
                    .map_or_else(|| "<none>".to_string(), |p| format!("{:?}", p.kind()));
                let line = line_of(text, usize::from(node.text_range().start()));
                let entry = self
                    .loose_parents
                    .entry(parent)
                    .or_insert((0, format!("{name}:{line}")));
                entry.0 += len;
                preorder.skip_subtree();
            }
        }
    }

    fn report(&self) {
        let pct = |n: usize| {
            if self.total == 0 {
                0.0
            } else {
                100.0 * n as f64 / self.total as f64
            }
        };
        println!(
            "tree shape over expected-valid files ({} bytes): {} bytes ({:.4}%) under ERROR nodes; \
             {} bytes ({:.4}%) under TOKEN_TREE nodes outside macro rules, macro calls, attributes and contract bodies",
            self.total,
            self.under_error,
            pct(self.under_error),
            self.under_loose_trees,
            pct(self.under_loose_trees)
        );
        let mut parents: Vec<_> = self.loose_parents.iter().collect();
        parents.sort_by_key(|a| std::cmp::Reverse(a.1 .0));
        for (parent, (bytes, example)) in parents.into_iter().take(10) {
            println!("  loose token trees under {parent}: {bytes} bytes (e.g. {example})");
        }
        for example in &self.error_examples {
            println!("  ERROR node at {example}");
        }
    }
}

// ---- rejection: the compiler's own syntax errors ----

/// Messages that the compiler's syntax stage reports (`syntax_error` in
/// `compiler/cli/src/messages/compile.rt`). The type-checker's "expected `u8`,
/// found `bool`" is not one of them.
fn is_syntax_message(message: &str) -> bool {
    const EXPECTED: [&str; 6] = [
        "a name",
        "a string",
        "the end of the body",
        "an expression",
        "a pattern",
        "a type",
    ];
    const WHOLE: [&str; 9] = [
        "comparisons can't be chained",
        "a macro can't write a contract here",
        "this brace is never closed",
        "this item has no `;` or braces at its end",
        "no token starts with this character",
        "a source file can't hold this character",
        "this comment is never closed",
        "this keyword isn't supported yet",
        "unions aren't supported yet",
    ];
    if WHOLE.contains(&message)
        || message.starts_with("`...` isn't supported")
        || message.starts_with("`r#` can't come before this word")
        || message.starts_with("antt text of several lines")
        || message.ends_with(" is a keyword in a `.rt` file, so it can't be a name")
    {
        return true;
    }
    let Some(what) = message.strip_prefix("expected ") else {
        return false;
    };
    if EXPECTED.contains(&what) || matches!(what, "an item" | "`finally`" | "a pair of brackets") {
        return true;
    }
    // One token in backticks: `(`, `=>`, `fn`, ...
    matches!(
        what,
        "`const`"
            | "`ensures`"
            | "`fn`"
            | "`ghost`"
            | "`in`"
            | "`requires`"
            | "`(`"
            | "`)`"
            | "`[`"
            | "`]`"
            | "`{`"
            | "`}`"
            | "`<`"
            | "`>`"
            | "`|`"
            | "`=`"
            | "`=>`"
            | "`,`"
            | "`:`"
            | "`;`"
    )
}

struct Golden {
    stderr: String,
    source: PathBuf,
    source_name: String,
    line: usize,
    message: String,
}

/// The first `error:` of each diagnostic in a `.stderr` file, with its location.
fn read_golden(root: &Path, stderr: &Path) -> (Vec<Golden>, usize) {
    let Some(text) = read_text(stderr) else {
        return (Vec::new(), 0);
    };
    let dir = stderr.parent().unwrap_or(root);
    let lines: Vec<&str> = text.lines().collect();
    let (mut found, mut unresolved) = (Vec::new(), 0usize);
    for (i, line) in lines.iter().enumerate() {
        let Some(message) = line.strip_prefix("error: ") else {
            continue;
        };
        if !is_syntax_message(message) {
            continue;
        }
        let location = lines
            .get(i + 1..)
            .unwrap_or(&[])
            .iter()
            .take(2)
            .find_map(|l| l.trim_start().strip_prefix("--> "));
        let mut parts = location.unwrap_or("").rsplitn(3, ':');
        let (_column, line_no, path) = (parts.next(), parts.next(), parts.next());
        let (Some(line_no), Some(path)) = (line_no.and_then(|l| l.parse().ok()), path) else {
            unresolved += 1;
            continue;
        };
        let Some(source) = find_source(dir, path) else {
            unresolved += 1;
            continue;
        };
        found.push(Golden {
            stderr: relative_name(root, stderr),
            source_name: relative_name(root, &source),
            source,
            line: line_no,
            message: message.to_string(),
        });
    }
    (found, unresolved)
}

fn find_source(dir: &Path, path: &str) -> Option<PathBuf> {
    let direct = dir.join(path);
    if direct.is_file() {
        return Some(direct);
    }
    let base = Path::new(path).file_name()?.to_owned();
    let mut all = Vec::new();
    walk(dir, &mut all, &["rt", "rs"]);
    all.into_iter().find(|p| p.file_name() == Some(&base))
}

fn report_rejection(root: &Path) -> (usize, usize, usize) {
    let mut stderrs = Vec::new();
    walk(root, &mut stderrs, &["stderr"]);
    stderrs.retain(|p| is_error_path(&relative_name(root, p)));
    let (mut goldens, mut unresolved) = (Vec::new(), 0usize);
    for stderr in &stderrs {
        let (found, lost) = read_golden(root, stderr);
        goldens.extend(found);
        unresolved += lost;
    }
    let mut cache: HashMap<PathBuf, Option<(String, Vec<usize>)>> = HashMap::new();
    let (mut flagged, mut same_line) = (0usize, 0usize);
    let mut misses = Vec::new();
    let mut files = std::collections::BTreeSet::new();
    let mut files_flagged = std::collections::BTreeSet::new();
    for golden in &goldens {
        let entry = cache.entry(golden.source.clone()).or_insert_with(|| {
            let text = read_text(&golden.source)?;
            let parsed = parse_checked(&text)?;
            let lines = parsed
                .errors
                .iter()
                .map(|e| line_of(&text, usize::from(e.range.start())))
                .collect();
            Some((text, lines))
        });
        files.insert(golden.source.clone());
        let lines = entry.as_ref().map(|(_, l)| l.as_slice()).unwrap_or(&[]);
        let any = !lines.is_empty();
        let same = lines.contains(&golden.line);
        flagged += usize::from(any);
        same_line += usize::from(same);
        if any {
            files_flagged.insert(golden.source.clone());
        }
        if !same {
            let ours: Vec<String> = lines.iter().map(ToString::to_string).collect();
            misses.push(format!(
                "  MISS {}:{} (golden {}): compiler says \"{}\"; ours: {}",
                golden.source_name,
                golden.line,
                golden.stderr,
                golden.message,
                if any {
                    format!("errors on lines {}", ours.join(","))
                } else {
                    "no error".to_string()
                }
            ));
        }
    }
    println!(
        "rejection: {} syntax-error goldens in {} files ({} diagnostics unresolved): \
         {} files flagged at all ({} diagnostics in flagged files), {} diagnostics reported on the same line",
        goldens.len(),
        files.len(),
        unresolved,
        files_flagged.len(),
        flagged,
        same_line
    );
    for miss in &misses {
        println!("{miss}");
    }
    (goldens.len(), flagged, same_line)
}

// ---- upstream parser tests ----

/// What an upstream test case says about its text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wants {
    Accept,
    Reject,
}

struct Case {
    origin: String,
    /// The text as a file: a body is wrapped in `fn f() ..`.
    text: String,
    wants: Wants,
    /// The upstream test reads a body (`parse_body`) without the brace scan that a
    /// body in a file goes through first.
    body_only: bool,
}

/// Test inputs that cannot be judged here, and why.
const NOT_TRANSFERABLE: [(&str, &str); 1] = [(
    "fn f() { + } mod a;",
    "upstream `parse_file` skips each body, so the invalid body is not read",
)];

/// Rust string literals (as the upstream test files write them) from `at`.
fn string_literal(source: &str, at: usize) -> Option<(String, usize)> {
    let bytes = source.as_bytes();
    if bytes.get(at) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = at + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some((out, i + 1)),
            b'\\' => {
                let next = *bytes.get(i + 1)?;
                i += 2;
                match next {
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'0' => out.push('\0'),
                    b'\\' | b'"' | b'\'' => out.push(next as char),
                    b'u' => {
                        let close = source.get(i..)?.find('}')?;
                        let digits = source.get(i + 1..i + close)?;
                        out.push(char::from_u32(u32::from_str_radix(digits, 16).ok()?)?);
                        i += close + 1;
                    }
                    b'\n' => {
                        while bytes.get(i).is_some_and(|b| b.is_ascii_whitespace()) {
                            i += 1;
                        }
                    }
                    _ => return None,
                }
            }
            _ => {
                let c = source.get(i..)?.chars().next()?;
                out.push(c);
                i += c.len_utf8();
            }
        }
    }
    None
}

fn skip_space(source: &str, mut at: usize) -> usize {
    while source
        .as_bytes()
        .get(at)
        .is_some_and(|b| b.is_ascii_whitespace())
    {
        at += 1;
    }
    at
}

/// What follows a call tells whether the test expects the text to be valid.
fn expectation(tail: &str) -> Option<Wants> {
    if tail.contains("is_err") {
        Some(Wants::Reject)
    } else if tail.contains("is_ok") || tail.contains("is_empty") || tail.contains("expect(") {
        Some(Wants::Accept)
    } else {
        None
    }
}

/// The test cases that the upstream syntax tests state with literal strings.
fn upstream_cases(root: &Path) -> Vec<Case> {
    const CALLS: [&str; 6] = [
        "check_error(",
        "check_in_body(",
        "check_clause(",
        "check(",
        "parse_body(",
        "parse_file(",
    ];
    let dir = root.join("rattle/compiler/syntax/tests/src");
    let mut files = Vec::new();
    walk(&dir, &mut files, &["rt"]);
    let mut cases = Vec::new();
    for path in files {
        let Some(source) = read_text(&path) else {
            continue;
        };
        let file = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let mut add = |at: usize, text: String, wants: Wants, wrap: &str, body_only: bool| {
            let (before, after) = wrap.split_once('|').unwrap_or(("", ""));
            cases.push(Case {
                origin: format!("{file}.rt:{}", line_of(&source, at)),
                text: format!("{before}{text}{after}"),
                wants,
                body_only,
            });
        };
        let mut at = 0usize;
        while at < source.len() {
            let rest = source.get(at..).unwrap_or("");
            let named = source
                .get(..at)
                .is_some_and(|b| !b.ends_with(|c: char| c.is_alphanumeric() || c == '_'));
            if let Some(call) = CALLS.iter().find(|c| named && rest.starts_with(**c)) {
                let arg = skip_space(&source, at + call.len());
                at += call.len();
                let Some((text, after)) = string_literal(&source, arg) else {
                    continue;
                };
                let next = skip_space(&source, after);
                let tail = source
                    .get(next..(next + 160).min(source.len()))
                    .unwrap_or("");
                // The one-argument form: `name("..")`.
                let closes = tail.starts_with(')');
                match *call {
                    "check_error(" => add(arg, text, Wants::Reject, "|", false),
                    "check_in_body(" if closes => {
                        add(arg, text, Wants::Accept, "fn f() { |{} }", true);
                    }
                    "check_clause(" if closes => {
                        add(arg, text, Wants::Accept, "fn f() ensures {|};", false);
                    }
                    "check(" => match file.as_str() {
                        "errors" if !tail.contains("TokenKind::End") => {
                            add(arg, text, Wants::Reject, "fn f() |", true);
                        }
                        "items" => {
                            // The expected shape names the error, as in `Expected(CloseBrace) at`.
                            let expected = tail
                                .strip_prefix(',')
                                .and_then(|_| {
                                    string_literal(&source, skip_space(&source, next + 1))
                                })
                                .map(|(e, _)| e)
                                .unwrap_or_default();
                            let reject = expected.contains(" at ") && expected.contains('(')
                                || [
                                    "ForbiddenCharacter",
                                    "ExpectedItem",
                                    "ExpectedLineBreak",
                                    "UnclosedBrace",
                                ]
                                .iter()
                                .any(|e| expected.contains(e));
                            let wants = if reject { Wants::Reject } else { Wants::Accept };
                            add(arg, text, wants, "|", false);
                        }
                        "expressions" | "literals" => {
                            add(arg, text, Wants::Accept, "fn f() { | }", true);
                        }
                        "patterns" => add(arg, text, Wants::Accept, "fn f() { let | = a; }", true),
                        _ => {}
                    },
                    "parse_body(" | "parse_file(" if closes => {
                        if let Some(wants) = expectation(tail) {
                            let body = *call == "parse_body(";
                            add(arg, text, wants, if body { "fn f() |" } else { "|" }, body);
                        }
                    }
                    _ => {}
                }
            } else if rest.starts_with("for text in [") {
                // `for text in [ "..", ".." ] { assert!(parse_*(text).is_err()) }`; only
                // lists of bare literals (others build their texts).
                let mut j = at + "for text in [".len();
                let mut literals = Vec::new();
                let mut bare = true;
                loop {
                    j = skip_space(&source, j);
                    match string_literal(&source, j) {
                        Some((text, next)) => {
                            literals.push((j, text));
                            j = skip_space(&source, next);
                            match source.as_bytes().get(j) {
                                Some(b',') => j += 1,
                                Some(b']') => break,
                                _ => {
                                    bare = false;
                                    break;
                                }
                            }
                        }
                        None => {
                            if source.as_bytes().get(j) != Some(&b']') {
                                bare = false;
                            }
                            break;
                        }
                    }
                }
                let tail = source.get(j..(j + 220).min(source.len())).unwrap_or("");
                if let (true, Some(wants)) = (bare, expectation(tail)) {
                    let body = tail.contains("parse_body");
                    for (position, text) in literals {
                        add(
                            position,
                            text,
                            wants,
                            if body { "fn f() |" } else { "|" },
                            body,
                        );
                    }
                }
                at += "for text in [".len();
            } else {
                at += rest.chars().next().map_or(1, char::len_utf8);
            }
        }
    }
    cases
}

/// (cases agreeing, cases judged)
fn report_upstream_tests(root: &Path) -> (usize, usize) {
    let cases = upstream_cases(root);
    let (mut judged, mut agree, mut accepted, mut rejected) = (0usize, 0usize, 0usize, 0usize);
    let (mut accept_total, mut reject_total) = (0usize, 0usize);
    let mut notes = Vec::new();
    let (mut skipped, mut body_only) = (0usize, 0usize);
    for case in &cases {
        if let Some((_, why)) = NOT_TRANSFERABLE.iter().find(|(text, _)| *text == case.text) {
            skipped += 1;
            notes.push(format!("  NOT TRANSFERABLE {}: {why}", case.origin));
            continue;
        }
        let Some(parsed) = parse_checked(&case.text) else {
            judged += 1;
            notes.push(format!("  PANIC {}", case.origin));
            continue;
        };
        let accepts = parsed.errors.is_empty();
        // A body that upstream reads alone, and that the brace scan of a file would
        // end elsewhere: only the brace-count errors remain.
        let brace_only = !accepts
            && parsed.errors.iter().all(|e| {
                matches!(
                    e.message.as_str(),
                    "expected `}`" | "expected the end of the body" | "this brace is never closed"
                )
            });
        if case.body_only && case.wants == Wants::Accept && brace_only {
            body_only += 1;
            notes.push(format!(
                "  NOT TRANSFERABLE {}: a body that a file would delimit by its braces first",
                case.origin
            ));
            continue;
        }
        judged += 1;
        match case.wants {
            Wants::Accept => {
                accept_total += 1;
                accepted += usize::from(accepts);
            }
            Wants::Reject => {
                reject_total += 1;
                rejected += usize::from(!accepts);
            }
        }
        if accepts == (case.wants == Wants::Accept) {
            agree += 1;
        } else {
            notes.push(format!(
                "  DISAGREE {}: wants {} for {:?}; errors: {:?}",
                case.origin,
                if case.wants == Wants::Accept {
                    "accept"
                } else {
                    "reject"
                },
                case.text,
                parsed
                    .errors
                    .iter()
                    .map(|e| e.message.clone())
                    .collect::<Vec<_>>()
            ));
        }
    }
    println!(
        "upstream parser tests (compiler/syntax/tests/src): {} cases from literal strings, {} judged \
         ({skipped} not transferable, {body_only} body-only); accept cases accepted {accepted}/{accept_total}; \
         reject cases rejected {rejected}/{reject_total}; agreement {agree}/{judged}",
        cases.len(),
        judged
    );
    for line in &notes {
        println!("{line}");
    }
    (agree, judged)
}

// ---- driver ----

fn run(root: PathBuf) {
    let mut files = Vec::new();
    walk(&root, &mut files, &["rt"]);
    let verbose: usize = std::env::var("RATTLE_CORPUS_VERBOSE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut shown = 0usize;
    let mut valid = Group::default();
    let mut invalid = Group::default();
    let mut shape = Shape::default();
    let (mut panics, mut lossy, mut unreadable) = (0usize, 0usize, 0usize);
    for path in &files {
        let name = relative_name(&root, path);
        let Some(text) = read_text(path) else {
            unreadable += 1;
            continue;
        };
        let Some(parsed) = parse_checked(&text) else {
            panics += 1;
            println!("PANIC: {name}");
            continue;
        };
        if !parsed.round_trip {
            lossy += 1;
            println!("NOT LOSSLESS: {name}");
        }
        let errors = &parsed.errors;
        if is_error_path(&name) {
            invalid.add(&name, &text, errors);
        } else {
            valid.add(&name, &text, errors);
            shape.add(&name, &text, &parsed.syntax);
            if verbose > 0 {
                for error in errors {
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
    valid.report("expected valid (outside `tests/**/errors` directories)");
    invalid.report("`errors` directories under `tests`");
    shape.report();
    let (goldens, flagged, same_line) = report_rejection(&root);
    let (agree, cases) = report_upstream_tests(&root);
    assert_eq!(panics, 0, "the parser panicked");
    assert_eq!(lossy, 0, "the tree did not reproduce its input");
    // Regression guards, for the commit that `scripts/fetch-corpus.sh` pins.
    assert_eq!(
        valid.clean, valid.files,
        "a file that the compiler accepts has errors"
    );
    assert!(flagged >= same_line);
    assert!(
        goldens - same_line <= KNOWN_UNMATCHED_GOLDENS,
        "rejection regressed: {same_line} of {goldens} on the same line"
    );
    assert_eq!(
        agree, cases,
        "the parser disagrees with an upstream parser test"
    );
}

/// The syntax errors of the goldens that are not reported on their line:
/// `swallowed_macro.rt` (the compiler's item scan ends an item in a body at a
/// place that the scan ported from `ItemText.antt` does not reproduce) and
/// `misread.rs` (reported by the compiler's `#[test]` erasure pass, which reads
/// the tokens of a body; the file is lexically valid).
const KNOWN_UNMATCHED_GOLDENS: usize = 2;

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
