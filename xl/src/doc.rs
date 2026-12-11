//! Document storage built for huge files: a piece table over a memory-mapped original,
//! a line-start index, and display rows that split very long lines into fixed-size chunks.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use memmap2::Mmap;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Encoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

impl Encoding {
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf8Bom => "UTF-8 with BOM",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
        }
    }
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

pub struct Doc {
    pub path: Option<PathBuf>,
    pub encoding: Encoding,
    pub crlf: bool,
    pub dirty: bool,
    orig: Orig,
    add: Vec<u8>,
    pieces: Vec<Piece>,
    /// End offset of each piece, so a position finds its piece by binary search.
    ends: Vec<usize>,
    len: usize,
    /// Start offset of every line; `lines[0] == 0`.
    lines: Vec<usize>,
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

/// Maps a file and decodes it into UTF-8 bytes. Returns the bytes and how many leading bytes (a BOM) to skip.
fn load(path: &Path) -> io::Result<(Orig, usize, Encoding)> {
    let file = File::open(path)?;
    if file.metadata()?.len() == 0 {
        return Ok((Orig::Mem(Vec::new()), 0, Encoding::Utf8));
    }
    // SAFETY: the map is read-only. If another program truncates the file while it is open, reads can fault;
    // every editor that maps files accepts this to open multi-GB files instantly.
    let map = unsafe { Mmap::map(&file)? };
    let utf16 = |be: bool| {
        let units = map[2..].as_chunks::<2>().0.iter().map(|&p| if be { u16::from_be_bytes(p) } else { u16::from_le_bytes(p) });
        let s: String = char::decode_utf16(units).map(|c| c.unwrap_or('\u{FFFD}')).collect();
        Orig::Mem(s.into_bytes())
    };
    Ok(match map.get(..3) {
        Some([0xEF, 0xBB, 0xBF]) => (Orig::Map(map), 3, Encoding::Utf8Bom),
        _ if map.starts_with(&[0xFF, 0xFE]) => (utf16(false), 0, Encoding::Utf16Le),
        _ if map.starts_with(&[0xFE, 0xFF]) => (utf16(true), 0, Encoding::Utf16Be),
        _ => (Orig::Map(map), 0, Encoding::Utf8),
    })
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
        let (orig, skip, enc) = load(path)?;
        Ok(Self::from_orig(orig, skip, enc, Some(path.to_path_buf())))
    }

    fn from_orig(orig: Orig, skip: usize, encoding: Encoding, path: Option<PathBuf>) -> Self {
        let body = &orig.bytes()[skip..];
        let lines = index_lines(body);
        let crlf = memchr::memchr(b'\n', body).is_some_and(|i| i > 0 && body[i - 1] == b'\r');
        let len = body.len();
        let pieces = if len == 0 { Vec::new() } else { vec![Piece { add: false, start: skip, len }] };
        let mut d = Doc {
            path,
            encoding,
            crlf,
            dirty: false,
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
        self.lines[line]
    }

    pub fn line_of(&self, pos: usize) -> usize {
        self.lines.partition_point(|&s| s <= pos) - 1
    }

    /// End of the line's text, before any `\n` or `\r\n`.
    pub fn line_end(&self, line: usize) -> usize {
        let Some(&next) = self.lines.get(line + 1) else { return self.len };
        let nl = next - 1;
        if nl > self.lines[line] && self.byte(nl - 1) == Some(b'\r') { nl - 1 } else { nl }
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
        let l = self.line_end(line) - self.lines[line];
        if l == 0 { 1 } else { (l - 1) / w + 1 }
    }

    pub fn row_start(&self, r: Row, w: usize) -> usize {
        let ls = self.lines[r.line];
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
        let k = ((pos - self.lines[line]) / w).min(rows - 1);
        // Row starts move back up to 3 bytes to a char boundary, so `pos` may already be in the next row.
        let next = Row { line, k: k + 1 };
        if k + 1 < rows && pos >= self.row_start(next, w) { next } else { Row { line, k } }
    }

    pub fn next_row(&self, r: Row, w: usize) -> Option<Row> {
        if r.k + 1 < self.rows_in_line(r.line, w) {
            Some(Row { line: r.line, k: r.k + 1 })
        } else if r.line + 1 < self.lines.len() {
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

        // One edit (typing): shift later line starts in place, no new 10M-entry index.
        if let [(pos, del, ins)] = *changes {
            // shortcut: shift all later line starts per keystroke → ~ms on 10M lines; tree if typing lags
            let a = self.lines.partition_point(|&s| s <= pos);
            let b = self.lines.partition_point(|&s| s <= pos + del);
            let n = memchr::memchr_iter(b'\n', ins).count();
            self.lines.splice(a..b, memchr::memchr_iter(b'\n', ins).map(|j| pos + j + 1));
            let delta = ins.len().cast_signed() - del.cast_signed();
            self.lines[a + n..].iter_mut().for_each(|s| *s = s.wrapping_add_signed(delta));
            return;
        }
        let old = &self.lines;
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
        self.lines = lines;
    }

    /// Writes to a temp file, then swaps it in, so a failed save never damages the original.
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        let name = path.file_name().map_or("file".into(), |n| n.to_string_lossy());
        let tmp = path.with_file_name(format!(".{name}.xl-tmp"));
        {
            let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
            match self.encoding {
                Encoding::Utf8 | Encoding::Utf8Bom => {
                    if self.encoding == Encoding::Utf8Bom {
                        w.write_all(&[0xEF, 0xBB, 0xBF])?;
                    }
                    for p in &self.pieces {
                        w.write_all(self.src(p))?;
                    }
                }
                Encoding::Utf16Le | Encoding::Utf16Be => {
                    let be = self.encoding == Encoding::Utf16Be;
                    let text = String::from_utf8_lossy(&self.read(0..self.len)).into_owned();
                    let mut out = Vec::with_capacity(2 + text.len() * 2);
                    for u in std::iter::once(0xFEFF).chain(text.encode_utf16()) {
                        out.extend_from_slice(&if be { u.to_be_bytes() } else { u.to_le_bytes() });
                    }
                    w.write_all(&out)?;
                }
            }
            w.into_inner().map_err(io::IntoInnerError::into_error)?.sync_all()?;
        }
        // Windows refuses to replace a file that is still mapped, so drop our map first.
        self.orig = Orig::Mem(Vec::new());
        let renamed = fs::rename(&tmp, path);
        let backing = if renamed.is_ok() { path } else { &tmp };
        match load(backing) {
            Ok((orig, skip, _)) => {
                self.orig = orig;
                self.add.clear();
                self.set_pieces(if self.len == 0 { Vec::new() } else { vec![Piece { add: false, start: skip, len: self.len }] });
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(d: &Doc) -> Vec<u8> {
        d.read(0..d.len())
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
            assert_eq!(d.lines, index_lines(&model));
        }
        while d.undo().is_some() {}
        assert_eq!(text(&d), start);
        assert_eq!(d.lines, index_lines(&start));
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
            assert_eq!(d.lines, index_lines(&model));
            d.undo();
            assert_eq!(text(&d), before);
            assert_eq!(d.lines, index_lines(&before));
            d.redo();
            assert_eq!(text(&d), model);
            assert_eq!(d.lines, index_lines(&model));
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
        for mode in [Mode::Exact, Mode::Contains, Mode::Similar] {
            let t = Instant::now();
            let (n, _) = search::count(&d, b"call indirect", mode, 0);
            println!("count {mode:?}: {n} in {:?}", t.elapsed());
        }
        let t = Instant::now();
        let r = crate::results::find_all(&d, 0, "big", "call_indirect", Mode::Exact, "Exact");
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
