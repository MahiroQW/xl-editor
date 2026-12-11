//! A small restartable highlighter. It only colors the visible text, so it costs the same on any file size.

use std::ops::Range;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Text,
    Comment,
    String,
    Number,
    Keyword,
    Function,
    Key,
    Operator,
}

/// What carries over from one line to the next.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum State {
    #[default]
    Normal,
    Block,
    Backtick,
    /// Inside a quoted string that did not close before the text ran out.
    Str(u8),
    /// Inside a `//` comment that did not reach a line break before the text ran out.
    Line,
}

pub struct Lang {
    exts: &'static [&'static str],
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    quotes: &'static [u8],
    /// `` ` `` strings that span lines (JS templates, Go raw strings).
    backtick: bool,
    /// `'` only quotes short char literals, so Rust lifetimes stay plain.
    char_lit: bool,
    /// A name or string followed by `:` or `=` is a key.
    keys: bool,
    /// Names right after `<` or `</` are tags.
    tags: bool,
    ignore_case: bool,
    keywords: &'static [&'static str],
}

const BASE: Lang = Lang {
    exts: &[],
    line: &[],
    block: None,
    quotes: b"\"'",
    backtick: false,
    char_lit: false,
    keys: false,
    tags: false,
    ignore_case: false,
    keywords: &[],
};

const RUST_KW: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn", "for",
    "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static",
    "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "Some", "None", "Ok", "Err", "i8", "i16",
    "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize", "f32", "f64", "bool", "char", "str",
    "String", "Vec", "Option", "Result", "Box",
];
const C_KW: &[&str] = &[
    "auto", "break", "case", "catch", "char", "class", "const", "continue", "default", "delete", "do", "double", "else",
    "enum", "export", "extends", "extern", "false", "final", "finally", "float", "for", "func", "function", "go", "goto",
    "if", "implements", "import", "in", "instanceof", "int", "interface", "let", "long", "namespace", "new", "null", "nil",
    "override", "package", "private", "protected", "public", "return", "short", "signed", "sizeof", "static", "string",
    "struct", "super", "switch", "template", "this", "throw", "throws", "true", "try", "typedef", "typeof", "undefined",
    "union", "unsigned", "using", "var", "virtual", "void", "volatile", "while", "yield", "async", "await", "bool",
    "boolean", "byte", "chan", "defer", "range", "select", "map", "type", "from", "of", "fun", "val", "when", "is", "as",
    "readonly", "abstract", "sealed", "object", "def", "echo", "elif", "#include", "#define", "#if", "#endif", "#ifdef",
];
const PY_KW: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except", "False",
    "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass",
    "raise", "return", "True", "try", "while", "with", "yield", "self", "match", "case",
];
const SH_KW: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "until", "case", "esac", "function", "return",
    "local", "export", "echo", "exit", "set", "unset", "source", "alias", "param", "foreach", "switch", "begin", "process",
    "end", "throw", "try", "catch", "finally", "elseif",
];
const BAT_KW: &[&str] = &[
    "echo", "set", "if", "else", "goto", "call", "exit", "for", "in", "do", "not", "exist", "defined", "setlocal",
    "endlocal", "pushd", "popd", "shift", "start", "cd",
];
const SQL_KW: &[&str] = &[
    "select", "from", "where", "insert", "into", "values", "update", "set", "delete", "create", "table", "drop", "alter",
    "add", "join", "left", "right", "inner", "outer", "full", "cross", "on", "group", "by", "order", "having", "limit",
    "offset", "as", "and", "or", "not", "null", "is", "in", "like", "between", "distinct", "union", "all", "primary",
    "key", "foreign", "references", "index", "view", "case", "when", "then", "else", "end", "exists", "default", "int",
    "integer", "varchar", "text", "begin", "commit", "rollback", "with", "asc", "desc", "true", "false",
];
const LUA_KW: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if", "in", "local", "nil", "not",
    "or", "repeat", "return", "then", "true", "until", "while",
];

static LANGS: &[Lang] = &[
    Lang { exts: &["rs"], line: &["//"], block: Some(("/*", "*/")), quotes: b"\"", char_lit: true, keywords: RUST_KW, ..BASE },
    Lang {
        exts: &[
            "c", "h", "cpp", "hpp", "cc", "cxx", "hh", "cs", "java", "kt", "kts", "swift", "dart", "scala", "php", "go",
            "js", "mjs", "cjs", "jsx", "ts", "tsx", "glsl", "hlsl", "wgsl", "zig", "groovy", "gradle",
        ],
        line: &["//"],
        block: Some(("/*", "*/")),
        backtick: true,
        keywords: C_KW,
        ..BASE
    },
    Lang { exts: &["py", "pyw", "pyi"], line: &["#"], block: Some(("\"\"\"", "\"\"\"")), keywords: PY_KW, ..BASE },
    Lang { exts: &["sh", "bash", "zsh", "fish", "ps1", "psm1", "psd1"], line: &["#"], keywords: SH_KW, ..BASE },
    Lang { exts: &["bat", "cmd"], line: &["::", "rem ", "@rem "], ignore_case: true, keywords: BAT_KW, ..BASE },
    Lang {
        exts: &["json", "jsonc", "json5", "geojson", "webmanifest", "har", "ipynb"],
        line: &["//"],
        block: Some(("/*", "*/")),
        quotes: b"\"",
        keys: true,
        keywords: &["true", "false", "null"],
        ..BASE
    },
    Lang {
        exts: &["toml", "ini", "cfg", "conf", "yaml", "yml", "properties", "env", "editorconfig", "gitconfig", "inf", "reg"],
        line: &["#", ";"],
        keys: true,
        keywords: &["true", "false", "yes", "no", "on", "off", "null"],
        ..BASE
    },
    Lang { exts: &["sql"], line: &["--"], block: Some(("/*", "*/")), ignore_case: true, keywords: SQL_KW, ..BASE },
    Lang {
        exts: &["html", "htm", "xhtml", "xml", "svg", "xaml", "vue", "svelte", "csproj", "vcxproj", "props", "plist", "config"],
        block: Some(("<!--", "-->")),
        quotes: b"\"",
        tags: true,
        ..BASE
    },
    Lang {
        exts: &["css", "scss", "sass", "less"],
        line: &["//"],
        block: Some(("/*", "*/")),
        keys: true,
        keywords: &["important", "inherit", "initial", "none", "auto"],
        ..BASE
    },
    Lang { exts: &["lua"], line: &["--"], block: Some(("--[[", "]]")), keywords: LUA_KW, ..BASE },
];

pub fn for_path(path: Option<&Path>) -> Option<&'static Lang> {
    let ext = path?.extension()?.to_str()?.to_ascii_lowercase();
    LANGS.iter().find(|l| l.exts.contains(&ext.as_str()))
}

/// Lexer states along one long line every STEP bytes, so a view deep inside a 100 MB line starts in the
/// right state (inside a string or not) without lexing from the line start every frame.
#[derive(Default)]
pub struct Checkpoints {
    /// (document revision, line) the points belong to.
    key: (u64, usize),
    points: Vec<(usize, State)>,
}

impl Checkpoints {
    const STEP: usize = 256 * 1024;

    /// A position at or before `pos` and the lexer state there. `read` returns document bytes, `line` is the line's text range.
    pub fn before(&mut self, lang: &Lang, key: (u64, usize), line: Range<usize>, pos: usize, read: impl Fn(Range<usize>) -> Vec<u8>) -> (usize, State) {
        if self.key != key || self.points.is_empty() {
            *self = Checkpoints { key, points: vec![(line.start, State::Normal)] };
        }
        let (mut p, mut st) = self.points[self.points.partition_point(|&(q, _)| q <= pos) - 1];
        while pos - p > Self::STEP {
            let buf = read(p..(p + Self::STEP + 64).min(line.end));
            // Don't cut between a backslash and the char it escapes, or inside `//`, `/*`, `<!--`, `--`.
            let mut e = Self::STEP.min(buf.len());
            while e < buf.len() && b"\\/*-<!`".contains(&buf[e - 1]) {
                e += 1;
            }
            lex(lang, &buf[..e], &mut st, |_, _| {});
            p += e;
            if self.points.last().is_some_and(|&(q, _)| p > q) {
                self.points.push((p, st));
            }
        }
        (p, st)
    }
}

fn is_ident(b: u8, dash: bool) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80 || (dash && b == b'-')
}

fn next_non_space(b: &[u8], i: usize) -> Option<u8> {
    b.get(i..)?.iter().find(|&&c| c != b' ' && c != b'\t').copied()
}

/// Index just past the closing quote, or at the newline for an unclosed single-line string.
fn string_end(b: &[u8], mut i: usize, q: u8, multiline: bool) -> Option<usize> {
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            c if c == q => return Some(i + 1),
            b'\n' if !multiline => return Some(i),
            _ => i += 1,
        }
    }
    None
}

/// Calls `mark(offset, kind)` at the start of every token; whitespace keeps the previous kind.
pub fn lex(lang: &Lang, b: &[u8], st: &mut State, mut mark: impl FnMut(usize, Kind)) {
    let mut i = 0;
    while i < b.len() {
        let rest = &b[i..];
        let c = b[i];
        match *st {
            State::Block => {
                let end = lang.block.map_or("", |(_, e)| e);
                mark(i, Kind::Comment);
                i = match memchr::memmem::find(rest, end.as_bytes()) {
                    Some(j) if !end.is_empty() => {
                        *st = State::Normal;
                        i + j + end.len()
                    }
                    _ => b.len(),
                };
            }
            State::Line => {
                mark(i, Kind::Comment);
                i = match memchr::memchr(b'\n', rest) {
                    Some(j) => {
                        *st = State::Normal;
                        i + j
                    }
                    None => b.len(),
                };
            }
            State::Str(q) => {
                mark(i, Kind::String);
                i = match string_end(b, i, q, false) {
                    Some(e) => {
                        *st = State::Normal;
                        e
                    }
                    None => b.len(),
                };
            }
            State::Backtick => {
                mark(i, Kind::String);
                i = match string_end(b, i, b'`', true) {
                    Some(e) => {
                        *st = State::Normal;
                        e
                    }
                    None => b.len(),
                };
            }
            State::Normal if matches!(c, b' ' | b'\t' | b'\r' | b'\n') => i += 1,
            State::Normal => {
                if let Some((open, _)) = lang.block
                    && rest.starts_with(open.as_bytes())
                {
                    mark(i, Kind::Comment);
                    *st = State::Block;
                    i += open.len();
                } else if lang.line.iter().any(|p| rest.len() >= p.len() && rest[..p.len()].eq_ignore_ascii_case(p.as_bytes())) {
                    mark(i, Kind::Comment);
                    i = memchr::memchr(b'\n', rest).map_or_else(
                        || {
                            *st = State::Line;
                            b.len()
                        },
                        |j| i + j,
                    );
                } else if c == b'`' && lang.backtick {
                    mark(i, Kind::String);
                    *st = State::Backtick;
                    i += 1;
                } else if c == b'\'' && lang.char_lit {
                    let j = rest.iter().skip(1).take(10).position(|&x| x == b'\'');
                    match j {
                        Some(j) if j == 1 || rest[1] == b'\\' || !rest[1..=j].iter().any(u8::is_ascii_whitespace) => {
                            mark(i, Kind::String);
                            i += j + 2;
                        }
                        _ => {
                            mark(i, Kind::Text);
                            i += 1;
                        }
                    }
                } else if lang.quotes.contains(&c) {
                    let Some(e) = string_end(b, i + 1, c, false) else {
                        // The text ends inside the string: the next piece continues it.
                        mark(i, Kind::String);
                        *st = State::Str(c);
                        i = b.len();
                        continue;
                    };
                    let key = lang.keys && next_non_space(b, e) == Some(b':');
                    mark(i, if key { Kind::Key } else { Kind::String });
                    i = e;
                } else if c.is_ascii_digit() {
                    mark(i, Kind::Number);
                    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.' || b[i] == b'_') {
                        i += 1;
                    }
                } else if is_ident(c, false) || (c == b'#' && lang.keywords.contains(&"#include")) {
                    let s = i;
                    i += 1;
                    while i < b.len() && is_ident(b[i], lang.keys || lang.tags) {
                        i += 1;
                    }
                    let w = &b[s..i];
                    let kw = lang
                        .keywords
                        .iter()
                        .any(|k| if lang.ignore_case { k.as_bytes().eq_ignore_ascii_case(w) } else { k.as_bytes() == w });
                    let tag = lang.tags && s > 0 && (b[s - 1] == b'<' || (b[s - 1] == b'/' && s > 1 && b[s - 2] == b'<'));
                    let next = next_non_space(b, i);
                    let kind = if kw || tag {
                        Kind::Keyword
                    } else if lang.keys && matches!(next, Some(b':' | b'=')) {
                        Kind::Key
                    } else if next == Some(b'(') {
                        Kind::Function
                    } else {
                        Kind::Text
                    };
                    mark(s, kind);
                } else {
                    mark(i, if b"=+-*/%<>!&|^~?:".contains(&c) { Kind::Operator } else { Kind::Text });
                    i += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(ext: &str, src: &str) -> Vec<(String, Kind)> {
        let lang = for_path(Some(Path::new(&format!("a.{ext}")))).expect("known language");
        let mut marks: Vec<(usize, Kind)> = Vec::new();
        lex(lang, src.as_bytes(), &mut State::Normal, |i, k| marks.push((i, k)));
        let ends = marks.iter().skip(1).map(|m| m.0).chain([src.len()]);
        marks.iter().zip(ends).map(|(&(s, k), e)| (src[s..e].trim().to_string(), k)).filter(|(t, _)| !t.is_empty()).collect()
    }

    #[test]
    fn rust_tokens_get_the_right_kinds() {
        let k = kinds("rs", "fn f<'a>(x: &'a str) -> u8 { g(\"s\\\"\", 'c', 42) } // end");
        let find = |t: &str| k.iter().find(|(s, _)| s == t).map(|p| p.1);
        assert_eq!(find("fn"), Some(Kind::Keyword));
        assert_eq!(find("f"), Some(Kind::Text));
        assert_eq!(find("g"), Some(Kind::Function));
        assert_eq!(find("\"s\\\"\""), Some(Kind::String));
        assert_eq!(find("'c'"), Some(Kind::String));
        assert_eq!(find("42"), Some(Kind::Number));
        assert_eq!(find("// end"), Some(Kind::Comment));
        assert!(k.iter().all(|(s, kind)| !s.contains("'a") || *kind != Kind::String), "lifetimes are not strings: {k:?}");
    }

    #[test]
    fn a_string_cut_in_two_continues_in_the_next_piece() {
        let lang = for_path(Some(Path::new("a.json"))).expect("json");
        let mut st = State::Normal;
        lex(lang, br#"{"a": "xx"#, &mut st, |_, _| {});
        assert_eq!(st, State::Str(b'"'));
        let mut marks = Vec::new();
        lex(lang, br#"yy//z", "b": 1}"#, &mut st, |i, k| marks.push((i, k)));
        assert_eq!(marks[0], (0, Kind::String), "the // inside the string is not a comment");
        assert!(marks.contains(&(8, Kind::Key)) && marks.contains(&(13, Kind::Number)), "{marks:?}");
        assert_eq!(st, State::Normal);
    }

    #[test]
    fn checkpoints_give_the_same_state_as_lexing_from_the_line_start() {
        let lang = for_path(Some(Path::new("a.jsonc"))).expect("json");
        let step = Checkpoints::STEP;
        // 1: one giant string full of escaped quotes and `//`, with an escape exactly on the first step edge.
        let mut big = br#"{"k": ""#.to_vec();
        while big.len() < 3 * step {
            big.extend_from_slice(br#"ab\"c//d x"#);
        }
        big[step - 2] = b'a';
        big[step - 1] = b'\\';
        big[step] = b'"';
        // Right after the edge: inside the string this is text; if the edge wrongly closed it, a comment.
        big[step + 1..step + 8].copy_from_slice(b"//xxxxx");
        big.extend_from_slice(br#"", "z": [1, 2]}"#);
        // 2: a `//` comment running past a step edge, then more text on the same line.
        let mut comment = b"[1, // note".to_vec();
        comment.resize(2 * step, b'x');
        comment.extend_from_slice(br#" "still comment" ]"#);
        for b in [big, comment] {
            let mut cp = Checkpoints::default();
            for pos in [step / 2, step + 10, 2 * step + 3, b.len() - 7, b.len() - 4] {
                let mut truth = State::Normal;
                lex(lang, &b[..pos], &mut truth, |_, _| {});
                let (p, mut st) = cp.before(lang, (0, 0), 0..b.len(), pos, |r| b[r].to_vec());
                lex(lang, &b[p..pos], &mut st, |_, _| {});
                assert_eq!(st, truth, "at {pos}");
            }
        }
    }

    #[test]
    fn block_comments_carry_over_between_calls() {
        let lang = for_path(Some(Path::new("a.c"))).expect("c");
        let mut st = State::Normal;
        lex(lang, b"x /* start", &mut st, |_, _| {});
        assert_eq!(st, State::Block);
        let mut first = None;
        lex(lang, b"still */ y", &mut st, |i, k| _ = first.get_or_insert((i, k)));
        assert_eq!((first, st), (Some((0, Kind::Comment)), State::Normal));
    }

    #[test]
    fn json_keys_differ_from_values() {
        let k = kinds("json", r#"{"name": "v", "n": 1.5, "ok": true}"#);
        assert!(k.contains(&("\"name\"".into(), Kind::Key)));
        assert!(k.contains(&("\"v\"".into(), Kind::String)));
        assert!(k.contains(&("true".into(), Kind::Keyword)));
    }
}

#[cfg(test)]
mod large {
    use super::*;

    /// `cargo test --release -- --ignored --nocapture`: first jump to the end of the one-line ../catalog.json.
    #[test]
    #[ignore = "needs the large sample file"]
    fn checkpoints_reach_the_end_of_a_100_mb_line_fast() {
        let b = std::fs::read("../catalog.json").expect("sample file");
        let lang = for_path(Some(Path::new("a.json"))).expect("json");
        let mut cp = Checkpoints::default();
        let t = std::time::Instant::now();
        let (p, st) = cp.before(lang, (0, 0), 0..b.len(), b.len() - 10, |r| b[r].to_vec());
        let first = t.elapsed();
        let t = std::time::Instant::now();
        cp.before(lang, (0, 0), 0..b.len(), 60_000_000, |r| b[r].to_vec());
        println!("first jump to the end: {first:?} (state {st:?} at {p}); later jump to 60 MB: {:?}", t.elapsed());
    }
}
