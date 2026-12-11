//! Format: spread one-line JSON or XML over indented lines. Works in one pass and never needs valid input.

use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Json,
    Xml,
}

/// Picks the format from the file extension, else from the first non-blank byte.
pub fn detect(path: Option<&Path>, text: &[u8]) -> Option<Kind> {
    let ext = path.and_then(|p| p.extension()).and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("json" | "jsonc" | "json5" | "geojson" | "webmanifest" | "har" | "ipynb") => return Some(Kind::Json),
        Some("xml" | "html" | "htm" | "xhtml" | "svg" | "xaml" | "csproj" | "vcxproj" | "props" | "plist" | "config") => {
            return Some(Kind::Xml);
        }
        _ => {}
    }
    match text.iter().find(|b| !b.is_ascii_whitespace()) {
        Some(b'{' | b'[') => Some(Kind::Json),
        Some(b'<') => Some(Kind::Xml),
        _ => None,
    }
}

pub fn format(kind: Kind, src: &[u8], nl: &[u8]) -> Vec<u8> {
    match kind {
        Kind::Json => json(src, nl),
        Kind::Xml => xml(src, nl),
    }
}

fn newline(out: &mut Vec<u8>, nl: &[u8], depth: usize) {
    out.extend_from_slice(nl);
    out.resize(out.len() + depth * 2, b' ');
}

/// Index just past the string that starts with the quote at `i` (or the end of the text if it never closes).
fn string_end(src: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < src.len() {
        match src[j] {
            b'\\' => j += 2,
            b'"' => return j + 1,
            _ => j += 1,
        }
    }
    src.len()
}

fn json(src: &[u8], nl: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len() + src.len() / 2);
    let (mut depth, mut i, mut gap) = (0usize, 0, false);
    while i < src.len() {
        let c = src[i];
        let next = src.get(i + 1).copied();
        match c {
            b'"' => {
                let e = string_end(src, i);
                out.extend_from_slice(&src[i..e]);
                i = e;
                continue;
            }
            b'/' if next == Some(b'/') => {
                let e = memchr::memchr(b'\n', &src[i..]).map_or(src.len(), |j| i + j);
                out.extend_from_slice(src[i..e].trim_ascii_end());
                newline(&mut out, nl, depth);
                i = e;
                continue;
            }
            b'/' if next == Some(b'*') => {
                let e = memchr::memmem::find(&src[i + 2..], b"*/").map_or(src.len(), |j| i + 2 + j + 2);
                out.extend_from_slice(&src[i..e]);
                i = e;
                continue;
            }
            b'{' | b'[' => {
                let close = if c == b'{' { b'}' } else { b']' };
                let j = src[i + 1..].iter().position(|b| !b.is_ascii_whitespace()).map_or(src.len(), |j| i + 1 + j);
                if src.get(j) == Some(&close) {
                    out.extend_from_slice(&[c, close]);
                    i = j + 1;
                    continue;
                }
                out.push(c);
                depth += 1;
                newline(&mut out, nl, depth);
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                // A trailing comma already started this line: don't leave it blank.
                while out.last() == Some(&b' ') {
                    out.pop();
                }
                if !out.is_empty() && !out.ends_with(nl) {
                    out.extend_from_slice(nl);
                }
                out.resize(out.len() + depth * 2, b' ');
                out.push(c);
            }
            b',' => {
                out.push(c);
                newline(&mut out, nl, depth);
            }
            b':' => out.extend_from_slice(b": "),
            b' ' | b'\t' | b'\r' | b'\n' => gap = true,
            _ => {
                // Keep one space between two words that blanks separated, so broken input like `1 2` stays readable.
                if gap && out.last().is_some_and(|b| b.is_ascii_alphanumeric()) && c.is_ascii_alphanumeric() {
                    out.push(b' ');
                }
                out.push(c);
            }
        }
        if !c.is_ascii_whitespace() {
            gap = false;
        }
        i += 1;
    }
    out
}

/// HTML elements that never have a closing tag.
const VOID: [&[u8]; 14] =
    [b"area", b"base", b"br", b"col", b"embed", b"hr", b"img", b"input", b"link", b"meta", b"param", b"source", b"track", b"wbr"];
/// Elements whose content is copied as it is.
const RAW: [&[u8]; 4] = [b"script", b"style", b"pre", b"textarea"];

enum Tok<'a> {
    Open(&'a [u8], &'a [u8]),
    Close(&'a [u8]),
    /// Self-closing tags, comments, `<?…?>`, `<!…>`.
    Single(&'a [u8]),
    Text(&'a [u8]),
}

/// Lowercase tag name of a tag like `<a href=…>` or `</a>`.
fn tag_name(tag: &[u8]) -> Vec<u8> {
    let s = tag.strip_prefix(b"</").or_else(|| tag.strip_prefix(b"<")).unwrap_or(tag);
    s.iter().take_while(|b| !b.is_ascii_whitespace() && !matches!(b, b'>' | b'/')).map(u8::to_ascii_lowercase).collect()
}

/// End of the tag starting at `i`, skipping `>` inside quoted attributes.
fn tag_end(src: &[u8], i: usize) -> usize {
    for (prefix, end) in [(&b"<!--"[..], &b"-->"[..]), (b"<![CDATA[", b"]]>")] {
        if src[i..].starts_with(prefix) {
            return memchr::memmem::find(&src[i..], end).map_or(src.len(), |j| i + j + end.len());
        }
    }
    let mut q = 0;
    for (j, &b) in src.iter().enumerate().skip(i + 1) {
        match b {
            b'"' | b'\'' if q == 0 => q = b,
            b if b == q => q = 0,
            b'>' if q == 0 => return j + 1,
            _ => {}
        }
    }
    src.len()
}

fn tokens(src: &[u8]) -> Vec<Tok<'_>> {
    let (mut toks, mut i) = (Vec::new(), 0);
    while i < src.len() {
        if src[i] != b'<' {
            let e = memchr::memchr(b'<', &src[i..]).map_or(src.len(), |j| i + j);
            toks.push(Tok::Text(&src[i..e]));
            i = e;
            continue;
        }
        let e = tag_end(src, i);
        let tag = &src[i..e];
        let name = tag_name(tag);
        if tag.starts_with(b"</") {
            toks.push(Tok::Close(tag));
        } else if tag.starts_with(b"<!") || tag.starts_with(b"<?") || tag.ends_with(b"/>") || VOID.contains(&&name[..]) {
            toks.push(Tok::Single(tag));
        } else if RAW.contains(&&name[..]) {
            // Copy everything up to the matching closing tag untouched.
            let close: Vec<u8> = [&b"</"[..], &name].concat();
            let lower: Vec<u8> = src[e..].iter().map(u8::to_ascii_lowercase).collect();
            let c = memchr::memmem::find(&lower, &close).map_or(src.len(), |j| e + j);
            toks.push(Tok::Open(tag, &src[e..c]));
            i = c;
            continue;
        } else {
            toks.push(Tok::Open(tag, b""));
        }
        i = e;
    }
    toks
}

fn xml(src: &[u8], nl: &[u8]) -> Vec<u8> {
    let toks = tokens(src);
    let mut out = Vec::with_capacity(src.len() + src.len() / 2);
    let mut depth = 0usize;
    let mut i = 0;
    let line = |out: &mut Vec<u8>, depth: usize| {
        if !out.is_empty() {
            newline(out, nl, depth);
        }
    };
    while i < toks.len() {
        match toks[i] {
            Tok::Open(tag, raw) => {
                line(&mut out, depth);
                out.extend_from_slice(tag);
                out.extend_from_slice(raw);
                // `<a>short text</a>` stays on one line.
                if let (Some(Tok::Text(t)), Some(Tok::Close(c))) = (toks.get(i + 1), toks.get(i + 2))
                    && !t.contains(&b'\n')
                    && tag_name(c) == tag_name(tag)
                {
                    out.extend_from_slice(t.trim_ascii());
                    out.extend_from_slice(c);
                    i += 3;
                    continue;
                }
                if let Some(Tok::Close(c)) = toks.get(i + 1)
                    && tag_name(c) == tag_name(tag)
                {
                    out.extend_from_slice(c);
                    i += 2;
                    continue;
                }
                depth += 1;
            }
            Tok::Close(tag) => {
                depth = depth.saturating_sub(1);
                line(&mut out, depth);
                out.extend_from_slice(tag);
            }
            Tok::Single(tag) => {
                line(&mut out, depth);
                out.extend_from_slice(tag);
            }
            Tok::Text(t) => {
                let t = t.trim_ascii();
                if !t.is_empty() {
                    line(&mut out, depth);
                    out.extend_from_slice(t);
                }
            }
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(kind: Kind, s: &str) -> String {
        String::from_utf8(format(kind, s.as_bytes(), b"\n")).expect("utf8")
    }

    #[test]
    fn json_is_indented_and_strings_stay_untouched() {
        let got = f(Kind::Json, r#"{"a":[1,2,{}],"s":"x,{y}:\"z\"","e":[ ],"t":true}"#);
        let want = "{\n  \"a\": [\n    1,\n    2,\n    {}\n  ],\n  \"s\": \"x,{y}:\\\"z\\\"\",\n  \"e\": [],\n  \"t\": true\n}";
        assert_eq!(got, want);
        // Formatting again changes nothing.
        assert_eq!(f(Kind::Json, &got), want);
    }

    #[test]
    fn json_keeps_comments_and_survives_broken_input() {
        assert_eq!(f(Kind::Json, "{// note\n\"a\":1}"), "{\n  // note\n  \"a\": 1\n}");
        assert_eq!(f(Kind::Json, "[1,2,]"), "[\n  1,\n  2,\n]");
        assert_eq!(f(Kind::Json, "]] {\"open"), "]\n]{\n  \"open");
        assert_eq!(f(Kind::Json, "[1 2]"), "[\n  1 2\n]");
    }

    #[test]
    fn xml_puts_tags_on_lines_keeps_short_text_inline_and_raw_blocks_whole() {
        let got = f(Kind::Xml, "<?xml v=\"1\"?><a x=\"1>2\"><b>hi</b><c/><d></d><br><script>if(a<b){}</script></a>");
        let want = "<?xml v=\"1\"?>\n<a x=\"1>2\">\n  <b>hi</b>\n  <c/>\n  <d></d>\n  <br>\n  <script>if(a<b){}</script>\n</a>";
        assert_eq!(got, want);
        assert_eq!(f(Kind::Xml, &got), want);
    }

    #[test]
    fn detect_uses_extension_then_first_byte() {
        assert_eq!(detect(Some(Path::new("a.JSON")), b"x"), Some(Kind::Json));
        assert_eq!(detect(None, b"  \n[1]"), Some(Kind::Json));
        assert_eq!(detect(None, b"<a/>"), Some(Kind::Xml));
        assert_eq!(detect(Some(Path::new("a.txt")), b"plain"), None);
    }
}

#[cfg(test)]
mod large {
    /// `cargo test --release -- --ignored --nocapture`: formats ../catalog.json into the temp folder.
    #[test]
    #[ignore = "needs the large sample file"]
    fn catalog_json_formats_fast() {
        let src = std::fs::read("../catalog.json").expect("sample file");
        let t = std::time::Instant::now();
        let out = super::format(super::Kind::Json, &src, b"\n");
        println!("format {} MB → {} MB, {} lines in {:?}", src.len() >> 20, out.len() >> 20, memchr::memchr_iter(b'\n', &out).count(), t.elapsed());
        std::fs::write(std::env::temp_dir().join("xl-formatted.json"), out).expect("write");
    }
}
