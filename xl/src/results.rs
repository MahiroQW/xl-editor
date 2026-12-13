//! Find All and Find in Files: a results document listing each matching line, and where each line leads.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Read as _;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::doc::Doc;
use crate::search::{self, How};

/// Where a results line leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Jump {
    /// A byte offset in an open tab, by tab id.
    Tab(u64, usize),
    /// A file, line and byte offset in that line.
    File(PathBuf, usize, usize),
}

pub struct Results {
    pub text: String,
    /// (results line, target), sorted by line.
    pub jumps: Vec<(usize, Jump)>,
}

/// The list stops here: searching "e" across a few GB would otherwise build a list of millions of lines.
const MAX_LINES: usize = 200_000;
/// Characters of each matching line shown.
const SNIPPET: usize = 240;
/// Lines before the first result: the summary and a blank line.
const HEADER: usize = 2;

/// The text of `line` around match `m`, at most SNIPPET chars, with tabs and controls as spaces.
fn snippet(d: &Doc, line: usize, m: &Range<usize>) -> String {
    let (ls, le) = (d.line_start(line), d.line_end(line));
    let mut start = if m.start - ls > SNIPPET / 2 { m.start - SNIPPET / 2 } else { ls };
    while start > ls && d.byte(start).is_some_and(|b| b & 0xC0 == 0x80) {
        start -= 1;
    }
    let end = le.min(start + SNIPPET * 4);
    let text = String::from_utf8_lossy(&d.read(start..end)).into_owned();
    let mut out: String = if start > ls { "…".into() } else { String::new() };
    let mut chars = text.chars();
    out.extend(chars.by_ref().take(SNIPPET).map(|c| if c.is_control() { ' ' } else { c }));
    if chars.next().is_some() || end < le {
        out.push('…');
    }
    out
}

/// Calls `f(line, first match on it)` once per line that has a match, until `f` returns false.
/// Returns the number of matches in the whole document.
fn matching_lines(d: &Doc, q: &str, how: How, mut f: impl FnMut(usize, Range<usize>) -> bool) -> usize {
    let (mut count, mut last, mut more) = (0, usize::MAX, true);
    search::each(d, q.as_bytes(), how, |m| {
        count += 1;
        let line = d.line_of(m.start);
        if more && line != last {
            last = line;
            more = f(line, m);
        }
        true
    });
    count
}

fn cut_note(lines: usize) -> &'static str {
    if lines >= MAX_LINES { " (list cut at 200000 lines)" } else { "" }
}

/// Lists every line of `d` that matches. `tab` is the id results lines jump back to.
pub fn find_all(d: &Doc, tab: u64, name: &str, q: &str, how: How, mode_name: &str) -> Results {
    let (mut body, mut jumps) = (String::new(), Vec::new());
    let matches = matching_lines(d, q, how, |line, m| {
        jumps.push((HEADER + jumps.len(), Jump::Tab(tab, m.start)));
        let _ = writeln!(body, "{:>9}: {}", line + 1, snippet(d, line, &m));
        jumps.len() < MAX_LINES
    });
    let lines = jumps.len();
    let text = format!("Find All \"{q}\" ({mode_name}) in {name}: {matches} matches on {lines} lines{}\n\n{body}", cut_note(lines));
    Results { text, jumps }
}

/// True for files worth searching: not empty, and no NUL byte in the first 8 KB unless it is UTF-16.
pub fn is_text(path: &Path) -> bool {
    let mut head = [0u8; 8192];
    let Ok(n) = File::open(path).and_then(|mut f| f.read(&mut head)) else { return false };
    let head = &head[..n];
    n > 0 && (head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) || !head.contains(&0))
}

/// Every file under `dir`, skipping version-control and package folders and links (which can loop).
fn list_files(dir: &Path) -> Vec<PathBuf> {
    let (mut files, mut stack) = (Vec::new(), vec![dir.to_path_buf()]);
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let name = e.file_name();
            if t.is_dir() && !matches!(name.to_str(), Some(".git" | ".svn" | ".hg" | "node_modules")) {
                stack.push(e.path());
            } else if t.is_file() {
                files.push(e.path());
            }
        }
    }
    files.sort();
    files
}

/// Matches in one file: (count, (line, byte offset in line, snippet) per matching line).
type FileHits = (usize, Vec<(usize, usize, String)>);

fn search_file(path: &Path, q: &str, how: How) -> Option<FileHits> {
    if !is_text(path) {
        return None;
    }
    let d = Doc::open(path).ok()?;
    let mut lines = Vec::new();
    let n = matching_lines(&d, q, how, |line, m| {
        lines.push((line, m.start - d.line_start(line), snippet(&d, line, &m)));
        lines.len() < MAX_LINES
    });
    (n > 0).then_some((n, lines))
}

/// Searches every text file under `dir` on all cores; `total` and `done` report progress.
pub fn find_in_files(dir: &Path, q: &str, how: How, mode_name: &str, total: &AtomicUsize, done: &AtomicUsize) -> Results {
    let files = list_files(dir);
    total.store(files.len(), Ordering::Relaxed);
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut hits: Vec<(usize, FileHits)> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    let mut out = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(f) = files.get(i) else { break };
                        if let Some(h) = search_file(f, q, how) {
                            out.push((i, h));
                        }
                        done.fetch_add(1, Ordering::Relaxed);
                    }
                    out
                })
            })
            .collect();
        workers.into_iter().flat_map(|w| w.join().expect("find in files thread panicked")).collect()
    });
    hits.sort_by_key(|h| h.0);

    let (mut body, mut jumps, mut matches) = (String::new(), Vec::new(), 0);
    let mut line_no = HEADER;
    for (i, (n, lines)) in &hits {
        matches += n;
        if jumps.len() >= MAX_LINES {
            continue;
        }
        let _ = writeln!(body, "{}:", files[*i].display());
        line_no += 1;
        for (line, col, text) in lines.iter().take(MAX_LINES - jumps.len()) {
            let _ = writeln!(body, "{:>9}: {text}", line + 1);
            jumps.push((line_no, Jump::File(files[*i].clone(), *line, *col)));
            line_no += 1;
        }
        body.push('\n');
        line_no += 1;
    }
    let text = format!(
        "Find in Files \"{q}\" ({mode_name}) in {}: {matches} matches in {} files ({} files searched){}\n\n{body}",
        dir.display(),
        hits.len(),
        files.len(),
        cut_note(jumps.len())
    );
    Results { text, jumps }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::Mode;

    #[test]
    fn find_all_lists_each_matching_line_once_and_jumps_to_its_first_match() {
        let d = Doc::from_bytes(b"one cat\ntwo\ncat cat three\n");
        let r = find_all(&d, 7, "t.txt", "cat", Mode::Exact.into(), "Exact");
        let lines: Vec<&str> = r.text.lines().collect();
        assert!(lines[0].contains("3 matches on 2 lines"), "{}", lines[0]);
        assert_eq!(lines[2].trim(), "1: one cat");
        assert_eq!(lines[3].trim(), "3: cat cat three");
        assert_eq!(r.jumps, vec![(2, Jump::Tab(7, 4)), (3, Jump::Tab(7, 12))]);
    }

    #[test]
    fn find_in_files_skips_binaries_and_points_at_file_line_and_column() {
        let dir = std::env::temp_dir().join(format!("xl-fif-{}", std::process::id()));
        fs::create_dir_all(dir.join("sub")).expect("dirs");
        fs::create_dir_all(dir.join(".git")).expect("dirs");
        fs::write(dir.join("a.txt"), "no\nhay needle\n").expect("write");
        fs::write(dir.join("sub/b.rs"), "needle at start").expect("write");
        fs::write(dir.join("bin.dat"), b"needle\0\x01").expect("write");
        fs::write(dir.join(".git/c.txt"), "needle").expect("write");
        let (total, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let r = find_in_files(&dir, "needle", Mode::Exact.into(), "Exact", &total, &done);
        assert_eq!((total.load(Ordering::Relaxed), done.load(Ordering::Relaxed)), (3, 3), "bin.dat counted, .git skipped");
        assert!(r.text.starts_with("Find in Files \"needle\""), "{}", r.text);
        assert!(r.text.contains("2 matches in 2 files (3 files searched)"), "{}", r.text);
        assert_eq!(r.jumps, vec![(3, Jump::File(dir.join("a.txt"), 1, 4)), (6, Jump::File(dir.join("sub").join("b.rs"), 0, 0))]);
        let lines: Vec<&str> = r.text.lines().collect();
        assert_eq!(lines[3].trim(), "2: hay needle");
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
