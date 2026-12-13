//! Document storage built for huge files: a piece table over a memory-mapped original,
//! a line-start index, and display rows that split very long lines into fixed-size chunks.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use memmap2::Mmap;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Encoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// An older one-language encoding, such as windows-1252 or Shift_JIS.
    Legacy(&'static encoding_rs::Encoding),
}

impl Encoding {
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf8Bom => "UTF-8 with BOM",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
            Encoding::Legacy(e) => e.name(),
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        encodings().into_iter().find(|e| e.name() == name)
    }
}

/// The encodings the menus offer.
pub fn encodings() -> [Encoding; 18] {
    use encoding_rs::{BIG5, EUC_JP, EUC_KR, GBK, SHIFT_JIS, WINDOWS_1250, WINDOWS_1251, WINDOWS_1252, WINDOWS_1253, WINDOWS_1254, WINDOWS_1255, WINDOWS_1256, WINDOWS_1257, WINDOWS_1258};
    let legacy = [
        WINDOWS_1252, WINDOWS_1250, WINDOWS_1251, WINDOWS_1253, WINDOWS_1254, WINDOWS_1255, WINDOWS_1256, WINDOWS_1257, WINDOWS_1258,
        SHIFT_JIS, EUC_JP, GBK, BIG5, EUC_KR,
    ];
    let mut all = [Encoding::Utf8; 18];
    all[1..4].copy_from_slice(&[Encoding::Utf8Bom, Encoding::Utf16Le, Encoding::Utf16Be]);
    for (slot, e) in all[4..].iter_mut().zip(legacy) {
        *slot = Encoding::Legacy(e);
    }
    all
}

/// A file's modified time and size when XL last read or wrote it.
pub type Stamp = (SystemTime, u64);

fn stamp_of(path: &Path) -> Option<Stamp> {
    let m = fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

enum Orig {
    Map(Mmap),
    Mem(Vec<u8>),
}

impl Orig {
    fn bytes(&self) -> &[u8] {
        match self {
            Orig::Map(m) => m,
            Orig::Mem(v) => v,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Piece {
    add: bool,
    start: usize,
    len: usize,
}

/// One recorded change, in offsets from before its undo step: at `pos`, `del` was removed and `ins` put in its place.
struct Edit {
    pos: usize,
    del: Vec<u8>,
    ins: Vec<u8>,
}

/// A display row: chunk `k` of logical line `line`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Row {
    pub line: usize,
    pub k: usize,
}

/// Line starts, split where the last edit was: `head` holds the starts up to it, `tail` the later ones,
/// reversed and still without `shift`. Typing at one spot then moves no entries.
#[derive(Default)]
struct Lines {
    head: Vec<usize>,
    tail: Vec<usize>,
    shift: isize,
}

impl Lines {
    fn new(head: Vec<usize>) -> Self {
        Lines { head, tail: Vec::new(), shift: 0 }
    }

    fn len(&self) -> usize {
        self.head.len() + self.tail.len()
    }

    fn get(&self, i: usize) -> Option<usize> {
        match self.head.get(i) {
            Some(&s) => Some(s),
            None => {
                let k = self.tail.len().checked_sub(i - self.head.len() + 1)?;
                Some(self.tail[k].wrapping_add_signed(self.shift))
            }
        }
    }

    /// How many lines start at or before `pos`.
    fn upto(&self, pos: usize) -> usize {
        let later = self.tail.partition_point(|&s| s.wrapping_add_signed(self.shift) > pos);
        if later < self.tail.len() { self.len() - later } else { self.head.partition_point(|&s| s <= pos) }
    }

    /// Makes room for `n` more entries, growing by an eighth: doubling a list of 50 million lines wastes 400 MB.
    fn room(v: &mut Vec<usize>, n: usize) {
        if v.capacity() - v.len() < n {
            v.reserve_exact(n + v.len() / 8 + 4096);
        }
    }

    /// Moves the entries of `from` after the first `keep` onto `to`, reversed, adding `shift` to each.
    fn pour(from: &mut Vec<usize>, keep: usize, to: &mut Vec<usize>, shift: isize) {
        let n = from.len() - keep;
        Self::room(to, n);
        to.extend(from.drain(keep..).rev().map(|s| s.wrapping_add_signed(shift)));
        // A large move leaves `from` mostly unused; give that memory back.
        if n > 1 << 20 {
            from.shrink_to(keep + keep / 8 + 4096);
        }
    }

    /// Moves the split so `head` holds `n` lines.
    fn split_at(&mut self, n: usize) {
        if n < self.head.len() {
            Self::pour(&mut self.head, n, &mut self.tail, -self.shift);
        } else {
            let keep = self.tail.len() - (n - self.head.len());
            Self::pour(&mut self.tail, keep, &mut self.head, self.shift);
        }
    }

    /// One edit: at `pos`, `del` bytes out and `ins` in.
    fn edit(&mut self, pos: usize, del: usize, ins: &[u8]) {
        let (a, b) = (self.upto(pos), self.upto(pos + del));
        self.split_at(a);
        self.tail.truncate(self.tail.len() - (b - a));
        Self::room(&mut self.head, memchr::memchr_iter(b'\n', ins).count());
        self.head.extend(memchr::memchr_iter(b'\n', ins).map(|j| pos + j + 1));
        self.shift += ins.len().cast_signed() - del.cast_signed();
    }

    fn into_vec(mut self) -> Vec<usize> {
        self.split_at(self.len());
        self.head
    }
}

pub struct Doc {
    pub path: Option<PathBuf>,
    pub encoding: Encoding,
    pub crlf: bool,
    pub dirty: bool,
    /// The file on disk as XL last saw it; `None` for a document with no file.
    stamp: Option<Stamp>,
    orig: Orig,
    add: Vec<u8>,
    pieces: Vec<Piece>,
    /// End offset of each piece, so a position finds its piece by binary search.
    ends: Vec<usize>,
    len: usize,
    /// Start offset of every line; the first is 0.
    lines: Lines,
    /// Undo steps; Replace All makes one step of many edits.
    undo: Vec<Vec<Edit>>,
    redo: Vec<Vec<Edit>>,
    /// Counts edits, so caches about the text know when they are stale.
    rev: u64,
}

/// An edit to apply: at `pos` remove `del` bytes and insert the slice.
type Change<'a> = (usize, usize, &'a [u8]);

/// Copies document bytes `at..end` as piece slices; `i` is the piece that holds `at`.
fn copy_pieces(pieces: &[Piece], ends: &[usize], out: &mut Vec<Piece>, i: &mut usize, at: &mut usize, end: usize) {
    while *at < end {
        let p = pieces[*i];
        let s = ends[*i] - p.len;
        let (a, b) = (*at - s, end.min(ends[*i]) - s);
        out.push(Piece { start: p.start + a, len: b - a, ..p });
        *at = s + b;
        if *at == ends[*i] {
            *i += 1;
        }
    }
}

fn is_cont(b: u8) -> bool {
    b & 0xC0 == 0x80
}

/// A file read from disk: its text as UTF-8 bytes, and how many leading bytes (a BOM) to skip.
struct Loaded {
    orig: Orig,
    skip: usize,
    encoding: Encoding,
    stamp: Stamp,
}

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
/// Larger files that are not UTF-8 stay on disk and show `�`; decoding would copy them into memory.
const LEGACY_AUTO_MAX: usize = 256 << 20;

/// Guesses the encoding from the BOM, then from whether the first 64 MB read as UTF-8.
fn detect(b: &[u8]) -> Encoding {
    if b.starts_with(UTF8_BOM) {
        return Encoding::Utf8Bom;
    }
    match b.get(..2) {
        Some([0xFF, 0xFE]) => return Encoding::Utf16Le,
        Some([0xFE, 0xFF]) => return Encoding::Utf16Be,
        _ => {}
    }
    let head = &b[..b.len().min(64 << 20)];
    // An error with no length is only a character cut off at the end of `head`.
    if b.len() > LEGACY_AUTO_MAX || std::str::from_utf8(head).map_or_else(|e| e.error_len().is_none(), |_| true) {
        return Encoding::Utf8;
    }
    // A few stray bytes in UTF-8 text are damage; many, with no real UTF-8 characters, are another encoding.
    let (mut good, mut bad) = (0usize, 0usize);
    for c in head.utf8_chunks() {
        good += c.valid().bytes().filter(|&x| x >= 0xC0).count();
        bad += usize::from(!c.invalid().is_empty());
    }
    // shortcut: non-UTF-8 → guess windows-1252, no detector → user picks Reopen with Encoding
    if bad > good { Encoding::Legacy(encoding_rs::WINDOWS_1252) } else { Encoding::Utf8 }
}

/// Reads a file as `force`, or as the encoding it looks like. UTF-8 is mapped; the others are decoded into memory.
fn load(path: &Path, force: Option<Encoding>) -> io::Result<Loaded> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    let stamp = (meta.modified()?, meta.len());
    if meta.len() == 0 {
        return Ok(Loaded { orig: Orig::Mem(Vec::new()), skip: 0, encoding: force.unwrap_or(Encoding::Utf8), stamp });
    }
    // SAFETY: the map is read-only, and Windows refuses to shrink, replace or delete a file while it is mapped.
    let map = unsafe { Mmap::map(&file)? };
    let encoding = force.unwrap_or_else(|| detect(&map));
    let (orig, skip) = match encoding {
        Encoding::Utf8 | Encoding::Utf8Bom => {
            let skip = if map.starts_with(UTF8_BOM) { 3 } else { 0 };
            (Orig::Map(map), skip)
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let be = encoding == Encoding::Utf16Be;
            let bom = matches!(map.get(..2), Some([0xFF, 0xFE] | [0xFE, 0xFF]));
            let units = map[if bom { 2 } else { 0 }..].as_chunks::<2>().0.iter().map(|&p| if be { u16::from_be_bytes(p) } else { u16::from_le_bytes(p) });
            let s: String = char::decode_utf16(units).map(|c| c.unwrap_or('\u{FFFD}')).collect();
            (Orig::Mem(s.into_bytes()), 0)
        }
        Encoding::Legacy(e) => (Orig::Mem(e.decode_without_bom_handling(&map).0.into_owned().into_bytes()), 0),
    };
    Ok(Loaded { orig, skip, encoding, stamp })
}

/// Finds every line start, split across all cores (about 1 s per few GB).
fn index_lines(b: &[u8]) -> Vec<usize> {
    if b.len() < 1 << 20 {
        return std::iter::once(0).chain(memchr::memchr_iter(b'\n', b).map(|p| p + 1)).collect();
    }
    let n = std::thread::available_parallelism().map_or(1, |n| n.get());
    let chunk = b.len().div_ceil(n).max(1 << 20);
    // Count first, then fill one exact-size list in place: no growing per-thread lists, no joining copy.
    let counts: Vec<usize> = std::thread::scope(|s| {
        let jobs: Vec<_> = b.chunks(chunk).map(|c| s.spawn(move || memchr::memchr_iter(b'\n', c).count())).collect();
        jobs.into_iter().map(|j| j.join().expect("line count thread panicked")).collect()
    });
    let mut lines = vec![0; 1 + counts.iter().sum::<usize>()];
    std::thread::scope(|s| {
        let mut rest = &mut lines[1..];
        for (i, (c, &n)) in b.chunks(chunk).zip(&counts).enumerate() {
            let (mine, tail) = rest.split_at_mut(n);
            rest = tail;
            s.spawn(move || {
                for (slot, p) in mine.iter_mut().zip(memchr::memchr_iter(b'\n', c)) {
                    *slot = i * chunk + p + 1;
                }
            });
        }
    });
    lines
}

impl Doc {
    pub fn empty() -> Self {
        Self::from_orig(Orig::Mem(Vec::new()), 0, Encoding::Utf8, None)
    }

    pub fn from_bytes(b: &[u8]) -> Self {
        Self::from_orig(Orig::Mem(b.to_vec()), 0, Encoding::Utf8, None)
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_as(path, None)
    }

    /// Opens a file as `encoding`, or as the encoding it looks like.
    pub fn open_as(path: &Path, encoding: Option<Encoding>) -> io::Result<Self> {
        let l = load(path, encoding)?;
        let mut d = Self::from_orig(l.orig, l.skip, l.encoding, Some(path.to_path_buf()));
        d.stamp = Some(l.stamp);
        Ok(d)
    }

    fn from_orig(orig: Orig, skip: usize, encoding: Encoding, path: Option<PathBuf>) -> Self {
        let body = &orig.bytes()[skip..];
        let lines = Lines::new(index_lines(body));
        let crlf = memchr::memchr(b'\n', body).is_some_and(|i| i > 0 && body[i - 1] == b'\r');
        let len = body.len();
        let pieces = if len == 0 { Vec::new() } else { vec![Piece { add: false, start: skip, len }] };
        let mut d = Doc {
            path,
            encoding,
            crlf,
            dirty: false,
            stamp: None,
            orig,
            add: Vec::new(),
            pieces: Vec::new(),
            ends: Vec::new(),
            len: 0,
            lines,
            undo: Vec::new(),
            redo: Vec::new(),
            rev: 0,
        };
        d.set_pieces(pieces);
        d
    }

    /// Lets go of the file on disk, so Windows can rename the folder it is in. True if `hold` must follow;
    /// until then the text cannot be read.
    pub fn let_go(&mut self) -> bool {
        let mapped = matches!(self.orig, Orig::Map(_));
        if mapped {
            self.orig = Orig::Mem(Vec::new());
        }
        mapped
    }

    /// Takes hold of the file again after `let_go`, at the path it has now.
    pub fn hold(&mut self, path: &Path) -> io::Result<()> {
        // The edits point into the file's raw bytes, so map it as it is.
        let l = load(path, Some(Encoding::Utf8))?;
        if !self.pieces.iter().all(|p| p.add || p.start + p.len <= l.orig.bytes().len()) {
            return Err(io::Error::other(format!("{} got shorter meanwhile", path.display())));
        }
        self.orig = l.orig;
        self.path = Some(path.to_path_buf());
        Ok(())
    }

    /// True if the file was changed by another program since XL read or wrote it.
    pub fn changed_on_disk(&self) -> bool {
        self.path.as_deref().and_then(stamp_of).is_some_and(|s| Some(s) != self.stamp)
    }

    fn set_pieces(&mut self, pieces: Vec<Piece>) {
        let mut end = 0;
        self.ends = pieces
            .iter()
            .map(|p| {
                end += p.len;
                end
            })
            .collect();
        self.pieces = pieces;
        self.len = end;
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn newline(&self) -> &'static [u8] {
        if self.crlf { b"\r\n" } else { b"\n" }
    }

    fn src(&self, p: &Piece) -> &[u8] {
        let buf = if p.add { &self.add[..] } else { self.orig.bytes() };
        &buf[p.start..p.start + p.len]
    }

    pub fn read_into(&self, r: Range<usize>, out: &mut Vec<u8>) {
        let mut i = self.ends.partition_point(|&e| e <= r.start);
        while let Some(p) = self.pieces.get(i) {
            let s = self.ends[i] - p.len;
            if s >= r.end {
                break;
            }
            out.extend_from_slice(&self.src(p)[r.start.max(s) - s..r.end.min(self.ends[i]) - s]);
            i += 1;
        }
    }

    pub fn read(&self, r: Range<usize>) -> Vec<u8> {
        let mut v = Vec::with_capacity(r.len());
        self.read_into(r, &mut v);
        v
    }

    pub fn byte(&self, pos: usize) -> Option<u8> {
        let i = self.ends.partition_point(|&e| e <= pos);
        let p = self.pieces.get(i)?;
        Some(self.src(p)[pos - (self.ends[i] - p.len)])
    }

    pub fn line_start(&self, line: usize) -> usize {
        self.lines.get(line).expect("line number is below line_count")
    }

    pub fn line_of(&self, pos: usize) -> usize {
        self.lines.upto(pos) - 1
    }

    /// End of the line's text, before any `\n` or `\r\n`.
    pub fn line_end(&self, line: usize) -> usize {
        let Some(next) = self.lines.get(line + 1) else { return self.len };
        let nl = next - 1;
        if nl > self.line_start(line) && self.byte(nl - 1) == Some(b'\r') { nl - 1 } else { nl }
    }

    pub fn next_char(&self, pos: usize) -> usize {
        if pos >= self.len {
            return self.len;
        }
        if self.byte(pos) == Some(b'\r') && self.byte(pos + 1) == Some(b'\n') {
            return pos + 2;
        }
        let mut p = pos + 1;
        while p < self.len && p < pos + 4 && self.byte(p).is_some_and(is_cont) {
            p += 1;
        }
        p
    }

    pub fn prev_char(&self, pos: usize) -> usize {
        if pos == 0 {
            return 0;
        }
        if pos >= 2 && self.byte(pos - 1) == Some(b'\n') && self.byte(pos - 2) == Some(b'\r') {
            return pos - 2;
        }
        let mut p = pos - 1;
        while p > 0 && p + 3 > pos && self.byte(p).is_some_and(is_cont) {
            p -= 1;
        }
        p
    }

    // Rows: a line of length L is cut into chunks of `w` bytes, each start moved back to a char boundary.

    pub fn rows_in_line(&self, line: usize, w: usize) -> usize {
        let l = self.line_end(line) - self.line_start(line);
        if l == 0 { 1 } else { (l - 1) / w + 1 }
    }

    pub fn row_start(&self, r: Row, w: usize) -> usize {
        let ls = self.line_start(r.line);
        let mut p = ls + r.k * w;
        while p > ls && self.byte(p).is_some_and(is_cont) {
            p -= 1;
        }
        p
    }

    pub fn row_end(&self, r: Row, w: usize) -> usize {
        if r.k + 1 < self.rows_in_line(r.line, w) {
            self.row_start(Row { line: r.line, k: r.k + 1 }, w)
        } else {
            self.line_end(r.line)
        }
    }

    pub fn row_of(&self, pos: usize, w: usize) -> Row {
        let line = self.line_of(pos.min(self.len));
        let rows = self.rows_in_line(line, w);
        let k = ((pos - self.line_start(line)) / w).min(rows - 1);
        // Row starts move back up to 3 bytes to a char boundary, so `pos` may already be in the next row.
        let next = Row { line, k: k + 1 };
        if k + 1 < rows && pos >= self.row_start(next, w) { next } else { Row { line, k } }
    }

    pub fn next_row(&self, r: Row, w: usize) -> Option<Row> {
        if r.k + 1 < self.rows_in_line(r.line, w) {
            Some(Row { line: r.line, k: r.k + 1 })
        } else if r.line + 1 < self.line_count() {
            Some(Row { line: r.line + 1, k: 0 })
        } else {
            None
        }
    }

    pub fn prev_row(&self, r: Row, w: usize) -> Option<Row> {
        if r.k > 0 {
            Some(Row { line: r.line, k: r.k - 1 })
        } else if r.line > 0 {
            Some(Row { line: r.line - 1, k: self.rows_in_line(r.line - 1, w) - 1 })
        } else {
            None
        }
    }

    /// Replaces `r` with `ins` and records it for undo.
    pub fn replace(&mut self, r: Range<usize>, ins: &[u8]) {
        if r.is_empty() && ins.is_empty() {
            return;
        }
        let del = self.read(r.clone());
        self.apply(&[(r.start, r.len(), ins)]);
        self.redo.clear();
        self.dirty = true;
        // Typing a run of characters becomes one undo step.
        if let Some([last]) = self.undo.last_mut().map(Vec::as_mut_slice)
            && del.is_empty()
            && last.del.is_empty()
            && last.pos + last.ins.len() == r.start
            && !ins.contains(&b'\n')
        {
            last.ins.extend_from_slice(ins);
            return;
        }
        self.undo.push(vec![Edit { pos: r.start, del, ins: ins.to_vec() }]);
    }

    /// Replaces every range (sorted, not overlapping) with `with`, as one undo step.
    pub fn replace_all(&mut self, ranges: &[Range<usize>], with: &[u8]) {
        if ranges.is_empty() {
            return;
        }
        let group: Vec<Edit> = ranges.iter().map(|r| Edit { pos: r.start, del: self.read(r.clone()), ins: with.to_vec() }).collect();
        self.apply(&group.iter().map(|e| (e.pos, e.del.len(), &e.ins[..])).collect::<Vec<_>>());
        self.undo.push(group);
        self.redo.clear();
        self.dirty = true;
    }

    /// Returns the cursor position after the undone step.
    pub fn undo(&mut self) -> Option<usize> {
        let group = self.undo.pop()?;
        // The step's later edits sit at offsets shifted by the earlier ones.
        let mut shift = 0isize;
        let inverse: Vec<Change> = group
            .iter()
            .map(|e| {
                let pos = e.pos.wrapping_add_signed(shift);
                shift += e.ins.len().cast_signed() - e.del.len().cast_signed();
                (pos, e.ins.len(), &e.del[..])
            })
            .collect();
        let cursor = inverse.last().map(|&(p, _, d)| p + d.len());
        self.apply(&inverse);
        self.redo.push(group);
        self.dirty = true;
        cursor
    }

    pub fn redo(&mut self) -> Option<usize> {
        let group = self.redo.pop()?;
        self.apply(&group.iter().map(|e| (e.pos, e.del.len(), &e.ins[..])).collect::<Vec<_>>());
        let before_last: isize = group[..group.len() - 1].iter().map(|e| e.ins.len().cast_signed() - e.del.len().cast_signed()).sum();
        let cursor = group.last().map(|e| e.pos.wrapping_add_signed(before_last) + e.ins.len());
        self.undo.push(group);
        self.dirty = true;
        cursor
    }

    /// Applies sorted, non-overlapping changes given in offsets from before any of them, in one pass.
    pub fn rev(&self) -> u64 {
        self.rev
    }

    fn apply(&mut self, changes: &[Change]) {
        self.rev += 1;
        let mut out = Vec::with_capacity(self.pieces.len() + 2 * changes.len());
        let (mut i, mut at) = (0, 0);
        for &(pos, del, ins) in changes {
            copy_pieces(&self.pieces, &self.ends, &mut out, &mut i, &mut at, pos);
            if !ins.is_empty() {
                let start = self.add.len();
                match out.last_mut() {
                    Some(l) if l.add && l.start + l.len == start => l.len += ins.len(),
                    _ => out.push(Piece { add: true, start, len: ins.len() }),
                }
                self.add.extend_from_slice(ins);
            }
            at = pos + del;
            while i < self.pieces.len() && self.ends[i] <= at {
                i += 1;
            }
        }
        copy_pieces(&self.pieces, &self.ends, &mut out, &mut i, &mut at, self.len);
        self.set_pieces(out);

        if let [(pos, del, ins)] = *changes {
            self.lines.edit(pos, del, ins);
            return;
        }
        let old = std::mem::take(&mut self.lines).into_vec();
        let mut lines = Vec::with_capacity(old.len());
        let (mut li, mut delta) = (0, 0isize);
        for &(pos, del, ins) in changes {
            while li < old.len() && old[li] <= pos {
                lines.push(old[li].wrapping_add_signed(delta));
                li += 1;
            }
            let p = pos.wrapping_add_signed(delta);
            lines.extend(memchr::memchr_iter(b'\n', ins).map(|j| p + j + 1));
            while li < old.len() && old[li] <= pos + del {
                li += 1;
            }
            delta += ins.len().cast_signed() - del.cast_signed();
        }
        lines.extend(old[li..].iter().map(|s| s.wrapping_add_signed(delta)));
        self.lines = Lines::new(lines);
    }

    /// Writes to a temp file, then swaps it in, so a failed save never damages the original.
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        let name = path.file_name().map_or("file".into(), |n| n.to_string_lossy());
        let tmp = path.with_file_name(format!(".{name}.xl-tmp"));
        // Encodings other than UTF-8 are converted in memory first, so a failed conversion writes nothing.
        let converted = match self.encoding {
            Encoding::Utf8 | Encoding::Utf8Bom => None,
            Encoding::Utf16Le | Encoding::Utf16Be => {
                let be = self.encoding == Encoding::Utf16Be;
                let text = String::from_utf8_lossy(&self.read(0..self.len)).into_owned();
                let mut out = Vec::with_capacity(2 + text.len() * 2);
                for u in std::iter::once(0xFEFF).chain(text.encode_utf16()) {
                    out.extend_from_slice(&if be { u.to_be_bytes() } else { u.to_le_bytes() });
                }
                Some(out)
            }
            Encoding::Legacy(e) => {
                let text = String::from_utf8_lossy(&self.read(0..self.len)).into_owned();
                let (out, _, lost) = e.encode(&text);
                if lost {
                    let fix = "pick File → Save with Encoding → UTF-8";
                    return Err(io::Error::other(format!("some characters do not exist in {}; {fix}", e.name())));
                }
                Some(out.into_owned())
            }
        };
        {
            let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
            if self.encoding == Encoding::Utf8Bom {
                w.write_all(UTF8_BOM)?;
            }
            match &converted {
                Some(out) => w.write_all(out)?,
                None => {
                    for p in &self.pieces {
                        w.write_all(self.src(p))?;
                    }
                }
            }
            w.into_inner().map_err(io::IntoInnerError::into_error)?.sync_all()?;
        }
        drop(converted);
        // Windows refuses to replace a file that is still mapped, so drop our map first.
        self.orig = Orig::Mem(Vec::new());
        let renamed = fs::rename(&tmp, path);
        let backing = if renamed.is_ok() { path } else { &tmp };
        match load(backing, Some(self.encoding)) {
            Ok(l) if l.orig.bytes().len() - l.skip == self.len => {
                self.orig = l.orig;
                self.add.clear();
                self.set_pieces(if self.len == 0 { Vec::new() } else { vec![Piece { add: false, start: l.skip, len: self.len }] });
                self.stamp = Some(l.stamp);
            }
            // The conversion changed the text (bytes that were not valid UTF-8): show what is on disk now.
            Ok(l) => {
                *self = Self::from_orig(l.orig, l.skip, l.encoding, self.path.take());
                self.stamp = Some(l.stamp);
            }
            Err(e) => {
                // The text is safe on disk but no longer in memory: drop the path so an empty doc can't overwrite it.
                *self = Doc::empty();
                return Err(io::Error::other(format!("saved to {}, but reopening failed: {e}", backing.display())));
            }
        }
        renamed.map_err(|e| io::Error::other(format!("could not replace file ({e}); your text is in {}", tmp.display())))?;
        self.path = Some(path.to_path_buf());
        self.dirty = false;
        Ok(())
    }

    /// The unsaved state for crash recovery: only the edits when the original file is still mapped, else the whole text.
    /// `None` if that is too large to write every few seconds.
    pub fn snapshot(&self) -> Option<Vec<u8>> {
        // shortcut: unsaved text > 256 MB → no recovery copy
        const MAX: usize = 256 << 20;
        let mapped = matches!(self.orig, Orig::Map(_)) && !self.changed_on_disk();
        let size = if mapped { self.add.len() + self.pieces.len() * 32 } else { self.len };
        if size > MAX {
            return None;
        }
        let path = self.path.as_ref().map_or(String::new(), |p| p.display().to_string());
        let ends = if self.crlf { "crlf" } else { "lf" };
        let mut out = format!("XL recovery 1\n{path}\n{}\n{ends}\n", self.encoding.name()).into_bytes();
        let line = |out: &mut Vec<u8>, s: String| out.extend_from_slice(s.as_bytes());
        match self.stamp.filter(|_| mapped) {
            Some((time, len)) => {
                let t = time.duration_since(UNIX_EPOCH).unwrap_or_default();
                line(&mut out, format!("file {len} {} {}\npieces {}\n", t.as_secs(), t.subsec_nanos(), self.pieces.len()));
                for p in &self.pieces {
                    line(&mut out, format!("{} {} {}\n", u8::from(p.add), p.start, p.len));
                }
                line(&mut out, format!("add {}\n", self.add.len()));
                out.extend_from_slice(&self.add);
            }
            None => {
                line(&mut out, format!("text\npieces 1\n1 0 {0}\nadd {0}\n", self.len));
                self.read_into(0..self.len, &mut out);
            }
        }
        Some(out)
    }

    /// Rebuilds a document from `snapshot` bytes. Fails if they are damaged or the original file has changed.
    pub fn restore(snap: &[u8]) -> io::Result<Doc> {
        let bad = || io::Error::other("the recovery copy is damaged");
        let mut rest = snap;
        let mut next = || -> io::Result<&str> {
            let i = memchr::memchr(b'\n', rest).ok_or_else(bad)?;
            let (l, r) = (&rest[..i], &rest[i + 1..]);
            rest = r;
            std::str::from_utf8(l).map_err(|_| bad())
        };
        let num = |s: Option<&str>| s.and_then(|s| s.parse::<u64>().ok()).ok_or_else(bad);
        if next()? != "XL recovery 1" {
            return Err(bad());
        }
        let path = Some(next()?).filter(|p| !p.is_empty()).map(PathBuf::from);
        let encoding = Encoding::from_name(next()?).ok_or_else(bad)?;
        let crlf = next()? == "crlf";
        let mut kind = next()?.split(' ');
        let (orig, stamp) = match (kind.next(), &path) {
            (Some("file"), Some(p)) => {
                let (len, secs, nanos) = (num(kind.next())?, num(kind.next())?, num(kind.next())?);
                let nanos = u32::try_from(nanos).ok().filter(|&n| n < 1_000_000_000).ok_or_else(bad)?;
                let then = UNIX_EPOCH.checked_add(Duration::new(secs, nanos)).ok_or_else(bad)?;
                // The edits point into the file's raw bytes, so map it as it is.
                let l = load(p, Some(Encoding::Utf8))?;
                if l.stamp != (then, len) {
                    return Err(io::Error::other(format!("{} changed after the crash", p.display())));
                }
                (l.orig, Some(l.stamp))
            }
            (Some("text"), _) => (Orig::Mem(Vec::new()), None),
            _ => return Err(bad()),
        };
        let count = num(next()?.strip_prefix("pieces "))?;
        let mut pieces = Vec::new();
        for _ in 0..count {
            let mut p = next()?.split(' ');
            let (add, start, len) = (num(p.next())? == 1, num(p.next())?, num(p.next())?);
            let (start, len) = (usize::try_from(start).map_err(|_| bad())?, usize::try_from(len).map_err(|_| bad())?);
            pieces.push(Piece { add, start, len });
        }
        let add_len = num(next()?.strip_prefix("add "))?;
        if u64::try_from(rest.len()).ok() != Some(add_len) {
            return Err(bad());
        }
        let add = rest.to_vec();
        let fits = |p: &Piece| p.start.checked_add(p.len).is_some_and(|e| e <= if p.add { add.len() } else { orig.bytes().len() });
        if !pieces.iter().all(fits) {
            return Err(bad());
        }
        pieces.retain(|p| p.len > 0);
        let mut d = Self::from_orig(Orig::Mem(Vec::new()), 0, encoding, path);
        (d.orig, d.add, d.crlf, d.stamp, d.dirty) = (orig, add, crlf, stamp, true);
        d.set_pieces(pieces);
        let (mut lines, mut at) = (vec![0], 0);
        for p in &d.pieces {
            lines.extend(memchr::memchr_iter(b'\n', d.src(p)).map(|j| at + j + 1));
            at += p.len;
        }
        d.lines = Lines::new(lines);
        Ok(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(d: &Doc) -> Vec<u8> {
        d.read(0..d.len())
    }

    fn starts(d: &Doc) -> Vec<usize> {
        let all: Vec<usize> = (0..d.line_count()).map(|i| d.line_start(i)).collect();
        for (i, &s) in all.iter().enumerate() {
            assert_eq!(d.line_of(s), i, "line {i} starts at {s}");
            assert!(s == 0 || d.line_of(s - 1) == i - 1, "the byte before {s} is on line {}", i - 1);
        }
        all
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xl-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn recovery_copy_restores_edits_and_refuses_a_changed_or_damaged_original() {
        let dir = temp_dir("recover");
        let p = dir.join("r.txt");
        fs::write(&p, "\u{FEFF}one\r\ntwo\r\nthree").expect("write");
        let mut d = Doc::open(&p).expect("open");
        d.replace(3..3, b" 1\r\nnew");
        d.replace(0..1, b"O");
        let snap = d.snapshot().expect("small");
        let r = Doc::restore(&snap).expect("restore");
        assert_eq!((text(&r), starts(&r)), (text(&d), starts(&d)));
        assert_eq!((r.path.clone(), r.encoding, r.crlf, r.dirty), (Some(p.clone()), Encoding::Utf8Bom, true, true));
        assert!(!r.changed_on_disk());
        // Windows lets no one rewrite a file that is still mapped.
        drop((d, r));

        let mut untitled = Doc::from_bytes(b"a\nb");
        untitled.replace(1..1, b"X");
        let r = Doc::restore(&untitled.snapshot().expect("small")).expect("restore");
        assert_eq!((text(&r), starts(&r), r.path.clone()), (b"aX\nb".to_vec(), vec![0, 3], None));

        for cut in 0..snap.len() {
            assert!(Doc::restore(&snap[..cut]).is_err(), "cut at {cut}");
        }
        let far = String::from_utf8_lossy(&snap).replace("\n0 4 2\n", "\n0 4 999\n");
        assert_ne!(far.as_bytes(), snap);
        assert!(Doc::restore(far.as_bytes()).is_err(), "a piece past the end of the file");
        fs::write(&p, "\u{FEFF}one\r\ntwo\r\nthree, changed").expect("write");
        assert!(Doc::restore(&snap).is_err(), "the original changed");
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn a_folder_can_be_renamed_once_its_open_file_is_let_go_and_edits_survive() {
        let dir = temp_dir("hold");
        fs::create_dir_all(dir.join("old")).expect("dir");
        fs::write(dir.join("old/f.txt"), "one\ntwo").expect("write");
        let mut d = Doc::open(&dir.join("old/f.txt")).expect("open");
        d.replace(3..3, b" and a half");
        assert!(fs::rename(dir.join("old"), dir.join("new")).is_err(), "Windows refuses while the file is mapped");
        assert!(d.let_go());
        fs::rename(dir.join("old"), dir.join("new")).expect("rename");
        d.hold(&dir.join("new/f.txt")).expect("hold");
        assert_eq!((text(&d), d.dirty, d.changed_on_disk()), (b"one and a half\ntwo".to_vec(), true, false));
        d.undo();
        assert_eq!(text(&d), b"one\ntwo");
        d.redo();
        d.save(&dir.join("new/f.txt")).expect("save");
        assert_eq!(fs::read(dir.join("new/f.txt")).expect("read"), b"one and a half\ntwo");

        assert!(d.let_go());
        fs::write(dir.join("new/f.txt"), "x").expect("write");
        assert!(d.hold(&dir.join("new/f.txt")).is_err(), "a shorter file cannot hold the text");
        assert!(!Doc::from_bytes(b"in memory").let_go());
        drop(d);
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn other_encodings_are_detected_read_and_saved_back_the_same() {
        let dir = temp_dir("enc");
        let p = dir.join("e.txt");
        let latin = b"caf\xE9 na\xEFve \x80 5\r\nd\xE9j\xE0";
        fs::write(&p, latin).expect("write");
        let mut d = Doc::open(&p).expect("open");
        assert_eq!((d.encoding.name(), text(&d)), ("windows-1252", "café naïve € 5\r\ndéjà".as_bytes().to_vec()));
        d.save(&p).expect("save");
        assert_eq!(fs::read(&p).expect("read"), latin);
        d.replace(0..0, "日".as_bytes());
        assert!(d.save(&p).is_err(), "日 does not exist in windows-1252");
        assert_eq!(fs::read(&p).expect("read"), latin, "a failed save leaves the file alone");
        d.encoding = Encoding::Utf8;
        d.save(&p).expect("save");
        assert_eq!(fs::read(&p).expect("read"), "日café naïve € 5\r\ndéjà".as_bytes());
        assert_eq!(Doc::open(&p).expect("open").encoding, Encoding::Utf8);

        // Windows lets no one rewrite a file that is still mapped.
        drop(d);
        let sjis = encoding_rs::SHIFT_JIS.encode("日本語\nテスト").0.into_owned();
        fs::write(&p, &sjis).expect("write");
        let mut d = Doc::open_as(&p, Encoding::from_name("Shift_JIS")).expect("open");
        assert_eq!(text(&d), "日本語\nテスト".as_bytes());
        d.replace(0..0, "新".as_bytes());
        d.save(&p).expect("save");
        assert_eq!(fs::read(&p).expect("read"), encoding_rs::SHIFT_JIS.encode("新日本語\nテスト").0.into_owned());
        assert_eq!(text(&d), "新日本語\nテスト".as_bytes());

        drop(d);
        // One damaged byte in real UTF-8 text is not another encoding.
        fs::write(&p, b"caf\xC3\xA9 d\xC3\xA9j\xC3\xA0 \xFF").expect("write");
        assert_eq!(Doc::open(&p).expect("open").encoding, Encoding::Utf8);
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn a_change_by_another_program_is_noticed_until_the_file_is_read_again() {
        let dir = temp_dir("stamp");
        let p = dir.join("s.txt");
        fs::write(&p, "one").expect("write");
        let mut d = Doc::open(&p).expect("open");
        assert!(!d.changed_on_disk());
        fs::OpenOptions::new().append(true).open(&p).expect("append").write_all(b" two").expect("write");
        assert!(d.changed_on_disk());
        assert!(!Doc::open(&p).expect("reopen").changed_on_disk());
        d.replace(0..0, b"zero ");
        d.save(&p).expect("save");
        assert!(!d.changed_on_disk(), "our own save is not a change");
        assert!(!Doc::from_bytes(b"x").changed_on_disk());
        drop(d);
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn random_edits_match_a_plain_vec_and_undo_restores_everything() {
        let start = b"hello\nworld\r\n\xc3\xa9t\xc3\xa9\n".repeat(20);
        let mut d = Doc::from_bytes(&start);
        let mut model = start.clone();
        let mut seed = 12345u64;
        let mut rnd = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            usize::try_from(seed >> 33).expect("fits") % n.max(1)
        };
        for _ in 0..500 {
            let pos = rnd(model.len() + 1);
            let del = rnd(8).min(model.len() - pos);
            let ins: &[u8] = [&b"ab"[..], b"\n", b"x\ny\n", b"", b"\r\n"][rnd(5)];
            d.replace(pos..pos + del, ins);
            model.splice(pos..pos + del, ins.iter().copied());
            assert_eq!(text(&d), model);
            assert_eq!(starts(&d), index_lines(&model));
        }
        while d.undo().is_some() {}
        assert_eq!(text(&d), start);
        assert_eq!(starts(&d), index_lines(&start));
        while d.redo().is_some() {}
        assert_eq!(text(&d), model);
    }

    #[test]
    fn replace_all_matches_a_plain_vec_and_undoes_as_one_step() {
        let start = b"ab\ncd ab\n\nabab x ab".repeat(30);
        let mut d = Doc::from_bytes(&start);
        let mut model = start.clone();
        d.replace(3..3, b"Z\n");
        model.splice(3..3, b"Z\n".iter().copied());
        for with in [&b"\nXYZ\n"[..], b"", b"q"] {
            let ranges: Vec<_> = model.windows(2).enumerate().filter(|(_, w)| *w == b"ab").map(|(i, _)| i..i + 2).collect();
            let mut ranges: Vec<Range<usize>> = ranges.into_iter().fold(Vec::new(), |mut v, r| {
                if v.last().is_none_or(|l: &Range<usize>| l.end <= r.start) {
                    v.push(r);
                }
                v
            });
            ranges.truncate(40);
            let before = model.clone();
            d.replace_all(&ranges, with);
            for r in ranges.iter().rev() {
                model.splice(r.clone(), with.iter().copied());
            }
            assert_eq!(text(&d), model);
            assert_eq!(starts(&d), index_lines(&model));
            d.undo();
            assert_eq!(text(&d), before);
            assert_eq!(starts(&d), index_lines(&before));
            d.redo();
            assert_eq!(text(&d), model);
            assert_eq!(starts(&d), index_lines(&model));
            assert!(d.find_piece_bytes_match(&model));
        }
    }

    impl Doc {
        /// Reads every byte through `byte()`, which uses the piece index.
        fn find_piece_bytes_match(&self, model: &[u8]) -> bool {
            (0..self.len).all(|i| self.byte(i) == Some(model[i])) && self.byte(self.len).is_none()
        }
    }

    #[test]
    fn multi_core_line_index_matches_a_plain_scan() {
        let mut seed = 99u64;
        let big: Vec<u8> = (0..3 << 20)
            .map(|_| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                if seed >> 59 == 0 { b'\n' } else { b'a' }
            })
            .collect();
        let plain: Vec<usize> = std::iter::once(0).chain(big.iter().enumerate().filter(|(_, b)| **b == b'\n').map(|(i, _)| i + 1)).collect();
        assert_eq!(index_lines(&big), plain);
    }

    #[test]
    fn long_lines_split_into_rows_on_char_boundaries() {
        let d = Doc::from_bytes("aé".repeat(10).as_bytes());
        let w = 8;
        let mut r = Some(d.row_of(0, w));
        let mut joined = Vec::new();
        while let Some(row) = r {
            let (s, e) = (d.row_start(row, w), d.row_end(row, w));
            assert!(std::str::from_utf8(&d.read(s..e)).is_ok());
            assert_eq!(d.row_of(s, w), row);
            joined.extend(d.read(s..e));
            r = d.next_row(row, w);
        }
        assert_eq!(joined, text(&d));
        assert_eq!(d.row_of(d.len(), w), d.prev_row(Row { line: 1, k: 0 }, w).expect("last row"));
    }

    /// `cargo test --release -- --ignored --nocapture` with the sample files in the repo root.
    #[test]
    #[ignore = "needs the large sample files"]
    fn large_sample_files_open_edit_and_search_fast() {
        for name in ["../wasm_dec.txt", "../catalog.json"] {
            let t = std::time::Instant::now();
            let mut d = Doc::open(Path::new(name)).expect("sample file");
            let open = t.elapsed();
            let t = std::time::Instant::now();
            d.replace(10..10, b"x\n");
            let edit = t.elapsed();
            let t = std::time::Instant::now();
            let hit = crate::search::find(&d, b"no such text anywhere", crate::search::Mode::Exact, 0);
            let miss = t.elapsed();
            println!("{name}: {} MB, {} lines, open {open:?}, edit {edit:?}, full search {miss:?}", d.len() >> 20, d.line_count());
            assert!(hit.is_none());
            for mode in [crate::search::Mode::Exact, crate::search::Mode::Contains, crate::search::Mode::Similar] {
                let t = std::time::Instant::now();
                let (n, _) = crate::search::count(&d, b"call indirect", mode, 0);
                println!("  count {mode:?}: {n} in {:?}", t.elapsed());
            }
        }
    }

    #[test]
    fn save_round_trips_utf8_bom_and_utf16() {
        let dir = std::env::temp_dir().join(format!("xl-test-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        for raw in [&b"\xEF\xBB\xBFa\r\nb"[..], b"\xFF\xFEa\0\n\0", b"plain"] {
            let p = dir.join("t.txt");
            fs::write(&p, raw).expect("write");
            let mut d = Doc::open(&p).expect("open");
            d.save(&p).expect("save");
            assert_eq!(fs::read(&p).expect("read"), raw);
            d.replace(0..0, b"Z");
            d.save(&p).expect("save");
            assert_eq!(text(&Doc::open(&p).expect("reopen"))[0], b'Z');
        }
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}

#[cfg(test)]
mod bench {
    use super::*;
    use crate::search::{self, Mode};
    use std::time::Instant;

    /// `XL_BIG_FILE=path cargo test --release big_file -- --ignored --nocapture`: times the main operations on any file.
    #[test]
    #[ignore = "needs XL_BIG_FILE"]
    fn big_file_timings() {
        let path = PathBuf::from(std::env::var_os("XL_BIG_FILE").expect("set XL_BIG_FILE"));
        let t = Instant::now();
        let mut d = Doc::open(&path).expect("open");
        println!("open + line index: {:?}, {} MB, {} lines", t.elapsed(), d.len() >> 20, d.line_count());
        let mid = d.line_start(d.line_count() / 2);
        let t = Instant::now();
        d.replace(mid..mid, b"x");
        println!("one keypress in the middle: {:?}", t.elapsed());
        let t = Instant::now();
        d.replace(mid + 1..mid + 1, b"y");
        d.replace(mid + 1..mid + 2, b"");
        println!("two more keypresses there: {:?}", t.elapsed());
        let t = Instant::now();
        d.replace(mid + 1..mid + 1, b"\n");
        d.replace(mid + 1..mid + 2, b"");
        println!("Enter and Backspace there: {:?}", t.elapsed());
        for mode in [Mode::Exact, Mode::Contains, Mode::Similar] {
            let t = Instant::now();
            let (n, _) = search::count(&d, b"call indirect", mode, 0);
            println!("count {mode:?}: {n} in {:?}", t.elapsed());
        }
        let t = Instant::now();
        let r = crate::results::find_all(&d, 0, "big", "call_indirect", Mode::Exact.into(), "Exact");
        println!("Find All: {} result lines in {:?}", r.jumps.len(), t.elapsed());
        let t = Instant::now();
        d.replace(mid..mid + 1, b"");
        let out = path.with_extension("saved.txt");
        d.save(&out).expect("save");
        println!("save a copy: {:?}", t.elapsed());
        let (a, b) = (fs::read(&path).expect("read"), fs::read(&out).expect("read"));
        println!("saved copy identical: {}", a == b);
        fs::remove_file(&out).expect("cleanup");
    }
}
