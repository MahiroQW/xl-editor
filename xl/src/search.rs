//! Find and count in a document of any size, reading it in blocks.

use std::ops::Range;

use memchr::memmem::Finder;

use crate::doc::Doc;

/// Search reads this many bytes at a time, so huge files never need one big copy.
const BLOCK: usize = 1 << 22;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Same upper/lower case.
    Exact,
    /// Any case (ASCII letters).
    Contains,
    /// Any case, ignoring spaces, `_ - .` and accents.
    Similar,
}

fn is_sep(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'_' | b'-' | b'.')
}

/// For ASCII byte `b`: its lowercase form and 1 if Similar keeps it, 0 for a separator.
const ASCII: [(u8, u8); 128] = {
    let mut t = [(0, 0); 128];
    let mut b = 0;
    while b < 128 {
        let c = b as u8;
        t[b] = (c.to_ascii_lowercase(), !matches!(c, b' ' | b'\t' | b'_' | b'-' | b'.') as u8);
        b += 1;
    }
    t
};

fn char_len(lead: u8) -> usize {
    match lead {
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    }
}

fn fold_accent(c: char) -> Option<u8> {
    Some(match c {
        'À'..='Å' | 'à'..='å' => b'a',
        'Ç' | 'ç' => b'c',
        'È'..='Ë' | 'è'..='ë' => b'e',
        'Ì'..='Ï' | 'ì'..='ï' => b'i',
        'Ñ' | 'ñ' => b'n',
        'Ò'..='Ö' | 'Ø' | 'ò'..='ö' | 'ø' => b'o',
        'Ù'..='Ü' | 'ù'..='ü' => b'u',
        'Ý' | 'ý' | 'ÿ' => b'y',
        _ => return None,
    })
}

fn folds(c: &[u8]) -> Option<u8> {
    std::str::from_utf8(c).ok().and_then(|s| s.chars().next()).and_then(fold_accent)
}

/// One input char at `i`: (input bytes, output bytes) in the Similar form.
fn unit(buf: &[u8], i: usize) -> (usize, usize) {
    let b = buf[i];
    if b < 0x80 {
        return (1, usize::from(!is_sep(b)));
    }
    let n = char_len(b).min(buf.len() - i);
    (n, if folds(&buf[i..i + n]).is_some() { 1 } else { n })
}

/// Checkpoints (input offset, output offset) every 64 input bytes; offsets between them are re-walked on demand.
struct Map(Vec<(usize, usize)>);

impl Map {
    /// Input range that output bytes `k..k + len` came from, in one walk.
    fn raw(&self, buf: &[u8], k: usize, len: usize) -> Range<usize> {
        let (mut r, mut o) = self.0[self.0.partition_point(|&(_, o)| o <= k) - 1];
        let mut start = None;
        loop {
            let (ni, no) = unit(buf, r);
            if start.is_none() && o + no > k {
                start = Some(if no == ni { r + (k - o) } else { r });
            }
            if o + no >= k + len {
                let end = if no == ni { r + (k + len - o) } else { r + ni };
                return start.unwrap_or(r)..end;
            }
            (r, o) = (r + ni, o + no);
        }
    }

    /// The first output offset whose source is at or after input offset `raw`.
    fn out(&self, buf: &[u8], raw: usize) -> usize {
        let (mut r, mut o) = self.0[self.0.partition_point(|&(r, _)| r <= raw) - 1];
        while r < raw.min(buf.len()) {
            let (ni, no) = unit(buf, r);
            (r, o) = (r + ni, o + no);
        }
        o
    }
}

/// Writes the Similar form of `buf` to `out`, with checkpoints in `map`.
fn normalize(buf: &[u8], out: &mut Vec<u8>, map: &mut Map) {
    normalize_with(buf, out, map, true);
}

/// `simd: false` forces the scalar path, so tests can compare both.
fn normalize_with(buf: &[u8], out: &mut Vec<u8>, map: &mut Map, simd: bool) {
    out.clear();
    // 64 spare bytes: the AVX-512 path always stores a full vector.
    out.resize(buf.len() + 64, 0);
    map.0.clear();
    let (mut i, mut o) = (0, 0);
    #[cfg(target_arch = "x86_64")]
    if simd && is_x86_feature_detected!("avx512f") && is_x86_feature_detected!("avx512bw") && is_x86_feature_detected!("avx512vbmi2") {
        // SAFETY: the CPU features this function needs were just detected.
        (i, o) = unsafe { normalize_avx512(buf, out, map) };
    }
    let _ = simd;
    while i < buf.len() {
        map.0.push((i, o));
        (i, o) = normalize_span(buf, i, (i + 64).min(buf.len()), out, o);
    }
    out.truncate(o);
}

/// Scalar Similar form of `buf[i..end]` (it may run past `end` to finish a char); returns the new (i, o).
fn normalize_span(buf: &[u8], mut i: usize, end: usize, out: &mut [u8], mut o: usize) -> (usize, usize) {
    while i < end {
        let b = buf[i];
        if b < 0x80 {
            // Write every byte, advance only past kept ones: no branch to mispredict on spaces.
            let (low, keep) = ASCII[usize::from(b)];
            out[o] = low;
            o += usize::from(keep);
            i += 1;
            continue;
        }
        let n = char_len(b).min(buf.len() - i);
        if let Some(c) = folds(&buf[i..i + n]) {
            out[o] = c;
            o += 1;
        } else {
            out[o..o + n].copy_from_slice(&buf[i..i + n]);
            o += n;
        }
        i += n;
    }
    (i, o)
}

/// 64 bytes per step: lowercase, drop separators and pack with `vpcompressb`. Chunks with non-ASCII go scalar.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512bw,avx512vbmi2")]
fn normalize_avx512(buf: &[u8], out: &mut [u8], map: &mut Map) -> (usize, usize) {
    use std::arch::x86_64::*;
    let (mut i, mut o) = (0, 0);
    let (a, n26, d32) = (_mm512_set1_epi8(b'A' as i8), _mm512_set1_epi8(26), _mm512_set1_epi8(32));
    let seps = *b" \t_-.";
    let seps = seps.map(|c| _mm512_set1_epi8(c as i8));
    while i + 64 <= buf.len() {
        map.0.push((i, o));
        // SAFETY: i + 64 <= buf.len(), and loadu has no alignment need.
        let v = unsafe { _mm512_loadu_si512(buf.as_ptr().add(i).cast()) };
        if _mm512_movepi8_mask(v) != 0 {
            (i, o) = normalize_span(buf, i, i + 64, out, o);
            continue;
        }
        let upper = _mm512_cmplt_epu8_mask(_mm512_sub_epi8(v, a), n26);
        let low = _mm512_mask_add_epi8(v, upper, v, d32);
        let sep = seps.iter().fold(0, |m, &s| m | _mm512_cmpeq_epi8_mask(v, s));
        // Compress in a register, then store: compress-to-memory is slow on Zen 4.
        let packed = _mm512_maskz_compress_epi8(!sep, low);
        assert!(o + 64 <= out.len(), "out has 64 spare bytes and o <= i");
        // SAFETY: the assert above keeps the 64-byte store inside `out`.
        unsafe { _mm512_storeu_si512(out.as_mut_ptr().add(o).cast(), packed) };
        o += (!sep).count_ones() as usize;
        i += 64;
    }
    (i, o)
}

fn pattern(needle: &[u8], mode: Mode) -> Vec<u8> {
    match mode {
        Mode::Exact => needle.to_vec(),
        Mode::Contains => needle.to_ascii_lowercase(),
        Mode::Similar => {
            let (mut out, mut map) = (Vec::new(), Map(Vec::new()));
            normalize(needle, &mut out, &mut map);
            out
        }
    }
}

/// Calls `f` with each non-overlapping match that starts in `r`, in order, until `f` returns false.
fn scan(d: &Doc, needle: &[u8], mode: Mode, r: Range<usize>, mut f: impl FnMut(Range<usize>) -> bool) {
    let pat = pattern(needle, mode);
    if pat.is_empty() {
        return;
    }
    let finder = Finder::new(&pat);
    // shortcut: Similar overlap 4×needle+256 → more seps across 4 MB edge = missed
    let overlap = if mode == Mode::Similar { pat.len() * 4 + 256 } else { pat.len() - 1 };
    let (mut buf, mut norm, mut map) = (Vec::new(), Vec::new(), Map(Vec::new()));
    let (mut start, mut next) = (r.start, r.start);
    while start < r.end {
        let block_end = (start + BLOCK).min(r.end);
        buf.clear();
        d.read_into(start..(block_end + overlap).min(d.len()), &mut buf);
        let hay: &[u8] = match mode {
            Mode::Exact => &buf,
            Mode::Contains => {
                buf.make_ascii_lowercase();
                &buf
            }
            Mode::Similar => {
                normalize(&buf, &mut norm, &mut map);
                &norm
            }
        };
        // A match that ran past the last block's end decides where this block may start matching.
        let skip = next.max(start) - start;
        let from = if mode == Mode::Similar { map.out(&buf, skip) } else { skip.min(hay.len()) };
        for i in finder.find_iter(&hay[from..]) {
            let i = from + i;
            let m = if mode == Mode::Similar {
                let m = map.raw(&buf, i, pat.len());
                start + m.start..start + m.end
            } else {
                start + i..start + i + pat.len()
            };
            if m.start >= block_end {
                break;
            }
            next = m.end;
            if !f(m) {
                return;
            }
        }
        start = block_end;
    }
}

/// The first match at or after `from`, wrapping around to the start.
pub fn find(d: &Doc, needle: &[u8], mode: Mode, from: usize) -> Option<Range<usize>> {
    let mut hit = None;
    for r in [from..d.len(), 0..from] {
        scan(d, needle, mode, r, |m| {
            hit = Some(m);
            false
        });
        if hit.is_some() {
            break;
        }
    }
    hit
}

/// Calls `f` with every match in the document, in order, until `f` returns false.
pub fn each(d: &Doc, needle: &[u8], mode: Mode, f: impl FnMut(Range<usize>) -> bool) {
    scan(d, needle, mode, 0..d.len(), f);
}

/// Counts matches: `(all, starting before at)`.
pub fn count(d: &Doc, needle: &[u8], mode: Mode, at: usize) -> (usize, usize) {
    let (mut all, mut before) = (0, 0);
    scan(d, needle, mode, 0..d.len(), |m| {
        all += 1;
        before += usize::from(m.start < at);
        true
    });
    (all, before)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(d: &Doc, needle: &str, mode: Mode, from: usize) -> Option<String> {
        find(d, needle.as_bytes(), mode, from).map(|m| String::from_utf8_lossy(&d.read(m)).into_owned())
    }

    #[test]
    fn simd_and_scalar_normalize_agree() {
        let pieces: [&[u8]; 9] = [b"Hello", b" ", b"_", b"-.", b"\t", "ñÉé".as_bytes(), "日本".as_bytes(), b"\xff", b"ZzAa@[`{"];
        let mut seed = 7u64;
        for len in 0..400 {
            let mut buf = Vec::new();
            while buf.len() < len {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let k = usize::try_from(seed >> 33).expect("fits") % pieces.len();
                // Mostly plain ASCII so whole 64-byte chunks take the SIMD path.
                buf.extend_from_slice(if k < 5 || seed % 7 != 0 { pieces[k % 5] } else { pieces[k] });
            }
            let all: Vec<u8> = (0u8..128).collect();
            buf.extend_from_slice(&all);
            let (mut a, mut b) = ((Vec::new(), Map(Vec::new())), (Vec::new(), Map(Vec::new())));
            normalize_with(&buf, &mut a.0, &mut a.1, true);
            normalize_with(&buf, &mut b.0, &mut b.1, false);
            assert_eq!((&a.0, &a.1.0), (&b.0, &b.1.0), "len {len}");
        }
    }

    #[test]
    fn find_crosses_piece_boundaries_and_wraps() {
        let mut d = Doc::from_bytes(b"abcdef abc");
        d.replace(3..3, b"X");
        assert_eq!(find(&d, b"cX", Mode::Exact, 0), Some(2..4));
        assert_eq!(find(&d, b"abc", Mode::Exact, 5), Some(8..11));
        assert_eq!(find(&d, b"Xd", Mode::Exact, 6), Some(3..5));
        assert_eq!(find(&d, b"zz", Mode::Exact, 0), None);
    }

    #[test]
    fn modes_match_case_separators_and_accents_as_named() {
        let d = Doc::from_bytes("x Call_Indirect y call.indirect z CALL-INDIRECT cañón café!".as_bytes());
        assert_eq!(count(&d, b"call", Mode::Exact, 0).0, 1);
        assert_eq!(count(&d, b"call", Mode::Contains, 0).0, 3);
        assert_eq!(count(&d, b"call indirect", Mode::Contains, 0).0, 0);
        assert_eq!(count(&d, b"call indirect", Mode::Similar, 0).0, 3);
        assert_eq!(found(&d, "call indirect", Mode::Similar, 0).as_deref(), Some("Call_Indirect"));
        assert_eq!(found(&d, "canon", Mode::Similar, 0).as_deref(), Some("cañón"));
        assert_eq!(found(&d, "CAÑON", Mode::Similar, 0).as_deref(), Some("cañón"));
        assert_eq!(found(&d, "cafe", Mode::Similar, 0).as_deref(), Some("café"), "a match ending in an accent");
        assert_eq!(count(&d, b" - ", Mode::Similar, 0), (0, 0));
    }

    #[test]
    fn count_matches_find_next_steps_including_across_blocks_and_pieces() {
        let mut d = Doc::from_bytes(b"aaaaa ab ab");
        assert_eq!(count(&d, b"aa", Mode::Exact, 0), (2, 0));
        assert_eq!(count(&d, b"ab", Mode::Exact, 9), (2, 1));
        d.replace(5..5, b"b");
        assert_eq!(count(&d, b"ab", Mode::Exact, d.len()), (3, 3), "the 'a' is original text, the 'b' an edit");
        assert_eq!(count(&d, b"", Mode::Exact, 0), (0, 0));
        let mut big = vec![b'x'; BLOCK - 1];
        big.extend_from_slice(b"abxab");
        let d = Doc::from_bytes(&big);
        assert_eq!(count(&d, b"ab", Mode::Exact, BLOCK), (2, 1));
        // One leading 'x' makes a match straddle the block edge, so the next block must not reuse its last 'a'.
        let mut run = vec![b'x'];
        run.resize(BLOCK + 4, b'a');
        let d = Doc::from_bytes(&run);
        for mode in [Mode::Exact, Mode::Contains, Mode::Similar] {
            assert_eq!(count(&d, b"aa", mode, 0).0, (BLOCK + 3) / 2, "{mode:?}");
        }
    }

    #[test]
    fn similar_match_across_block_edge_maps_back_to_raw_bytes() {
        let mut big = vec![b'x'; BLOCK - 2];
        big.extend_from_slice("Ca_ñón".as_bytes());
        let d = Doc::from_bytes(&big);
        assert_eq!(found(&d, "canon", Mode::Similar, 0).as_deref(), Some("Ca_ñón"));
    }
}
