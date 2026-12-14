#![windows_subsystem = "windows"]
//! XL: a minimal text editor built to open very large files instantly.

mod doc;
mod instance;
mod settings;
mod format;
mod recover;
mod results;
mod search;
mod syntax;
mod theme;
mod tree;

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use doc::{Doc, Encoding, Row};
use recover::Recover;
use settings::Settings;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use results::{Jump, Results};
use search::{How, Mode, is_word};
use syntax::Kind;
use theme::colors;
use eframe::egui::{
    self, Align2, Color32, Event, FontId, Key, Modifiers, MouseWheelUnit, Rect, RichText, Sense, Stroke, TextEdit, Vec2,
    TextFormat, ViewportCommand, pos2, text::LayoutJob, vec2,
};
use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

/// Bytes per display row when wrap is off; keeps one-line 100 MB files fast to draw.
const NO_WRAP: usize = 4096;
/// Tab width in columns, from the settings.
static TAB: AtomicUsize = AtomicUsize::new(4);
/// The running-instance note, for "open in tabs".
fn instance_note() -> Option<PathBuf> {
    settings::dir().map(|d| d.join("instance"))
}

fn main() -> eframe::Result {
    let files: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let settings = Settings::load();
    if !settings.windows && instance_note().is_some_and(|n| instance::send(&n, &files)) {
        return Ok(());
    }
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 750.0])
            .with_drag_and_drop(true)
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).expect("embedded icon is a valid PNG")),
        // OpenGL (glow) uses about 200 MB less memory than wgpu on integrated GPUs, which share system RAM.
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native("XL", opts, Box::new(move |cc| Ok(Box::new(App::new(&cc.egui_ctx, files, settings)))))
}

/// Calls `f(byte_offset, grapheme)` for each character as people see it: an emoji sequence like 👨‍👩‍👧 or
/// a letter with its accents is one grapheme. Invalid UTF-8 shows as U+FFFD.
fn each_cluster(buf: &[u8], mut f: impl FnMut(usize, &str)) {
    let mut off = 0;
    for c in buf.utf8_chunks() {
        c.valid().grapheme_indices(true).for_each(|(i, g)| f(off + i, g));
        off += c.valid().len();
        if !c.invalid().is_empty() {
            f(off, "\u{FFFD}");
            off += c.invalid().len();
        }
    }
}

/// Columns a grapheme takes: a tab runs to the next stop, wide CJK and emoji take 2, the rest 1.
/// Never 0, so the caret always has a place beside it.
fn cluster_cols(g: &str, col: usize) -> usize {
    let tab = TAB.load(Ordering::Relaxed);
    if g == "\t" { tab - col % tab } else { g.width().clamp(1, 2) }
}

fn is_control(g: &str) -> bool {
    g.chars().all(char::is_control)
}

fn col_of(buf: &[u8], rel: usize) -> usize {
    let mut col = 0;
    each_cluster(buf, |i, g| {
        if i < rel {
            col += cluster_cols(g, col);
        }
    });
    col
}

/// Byte offset of the grapheme boundary nearest to display column `target`.
fn rel_at_col(buf: &[u8], target: usize) -> usize {
    let (mut col, mut out) = (0, None);
    each_cluster(buf, |i, g| {
        let w = cluster_cols(g, col);
        if out.is_none() && col + w.div_ceil(2) > target {
            out = Some(i);
        }
        col += w;
    });
    out.unwrap_or(buf.len())
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn color(k: Kind) -> Color32 {
    colors().color(k)
}

/// Files above this size get the large-file warning.
const BIG_FILE: u64 = 1 << 30;
/// How often XL looks for files changed by other programs.
const TICK: Duration = Duration::from_secs(2);
/// Recovery copies are written on every this-many-th tick.
const KEEP_EVERY: u32 = 5;
/// An unchanged file up to this size is read again by itself when another program changes it; larger ones wait for F5.
const AUTO_RELOAD: usize = 64 << 20;

fn confirm(question: String) -> bool {
    MessageDialog::new().set_title("XL").set_description(question).set_buttons(MessageButtons::YesNo).show() == MessageDialogResult::Yes
}

/// What opening a large file costs, estimated from its first megabyte.
fn big_file_note(path: &std::path::Path, size: u64) -> String {
    use std::io::Read as _;
    let mut head = vec![0u8; 1 << 20];
    let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    let head = &head[..n];
    let nl = memchr::memchr_iter(b'\n', head).count() as u64;
    let lines = if nl == 0 { 1 } else { size / n.max(1) as u64 * nl };
    let gb = size as f64 / (1u64 << 30) as f64;
    let mut note = format!(
        "This file is {gb:.1} GB, about {} million lines (estimated).\n\n\
         • Opening reads the whole file once to find its lines: about {:.0} s from a fast SSD, longer from a hard disk, USB stick or network drive.\n\
         • Memory: about {} MB for the list of lines. The text itself stays on disk.\n\
         • Viewing, scrolling and searching stay fast.",
        lines.div_ceil(1_000_000),
        (gb * 2.0).ceil(),
        (lines * 8) >> 20,
    );
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
        note += &format!("\n• This file is UTF-16: XL converts it in memory, which needs about {:.1} GB of RAM.", gb * 1.5);
    }
    note += &format!("\n• Saving writes a full copy first, so it needs {gb:.1} GB free on that disk.");
    note
}

/// Matches of `q` in the rows from `top` to `last`, as document ranges.
fn visible_hits(d: &Doc, last: Row, top: Row, w: usize, q: &str, how: How) -> Vec<Range<usize>> {
    // One byte more on each side, so whole-word search sees what the first and last word touch.
    let start = d.row_start(top, w).saturating_sub(1);
    let view = Doc::from_bytes(&d.read(start..(d.row_end(last, w) + 1).min(d.len())));
    let mut hits = Vec::new();
    search::each(&view, q.as_bytes(), how, |m| {
        hits.push(start + m.start..start + m.end);
        true
    });
    hits
}

/// Syntax colors for the visible rows, lexed from a little earlier so comments and strings start right.
fn visible_marks(d: &Doc, lang: &syntax::Lang, top: Row, rows: usize, w: usize, cache: &mut syntax::Checkpoints) -> Vec<(usize, Kind)> {
    const WARM: usize = 64 * 1024;
    let mut last = top;
    for _ in 0..rows {
        let Some(r) = d.next_row(last, w) else { break };
        last = r;
    }
    let (rs, end) = (d.row_start(top, w), d.row_end(last, w));
    let ls = d.line_start(top.line);
    let (start, mut st) = if rs - ls > WARM {
        cache.before(lang, (d.rev(), top.line), ls..d.line_end(top.line), rs, |r| d.read(r))
    } else {
        // Back up some lines so a block comment opened above is seen.
        let mut l = top.line;
        while l > 0 && top.line - l < 200 && rs - d.line_start(l - 1) <= WARM {
            l -= 1;
        }
        (d.line_start(l), syntax::State::default())
    };
    let mut marks: Vec<(usize, Kind)> = Vec::new();
    syntax::lex(lang, &d.read(start..end), &mut st, |i, k| {
        if marks.last().is_none_or(|&(_, last)| last != k) {
            marks.push((start + i, k));
        }
    });
    marks
}

struct Tab {
    doc: Doc,
    cursor: usize,
    anchor: usize,
    /// Byte offset of the first visible row.
    top: usize,
    hcol: usize,
    want_col: Option<usize>,
    wheel: Vec2,
    /// Widest visible row last frame, in columns; sizes the horizontal scrollbar.
    width: usize,
    /// Stable id, so Find All results can jump back to this tab.
    id: u64,
    /// Shown instead of the file name, for results tabs.
    title: Option<String>,
    /// (line, target) for results tabs: double-clicking that line jumps to the target.
    jumps: Vec<(usize, Jump)>,
    /// Text whose matches are always highlighted (results tabs).
    hl: Option<(String, How)>,
    /// Shows the settings page instead of text.
    settings: bool,
    /// Lexer states along the long line on screen, for syntax colors.
    lex: syntax::Checkpoints,
    /// The document revision in the recovery copy on disk, if there is one.
    kept: Option<u64>,
    /// Another program changed the file and XL still shows the old text.
    stale: bool,
    /// The encoding picked with Reopen with Encoding, kept when the file is read again.
    read_as: Option<Encoding>,
}

static NEXT_TAB_ID: AtomicU64 = AtomicU64::new(1);

impl Tab {
    fn new(doc: Doc) -> Self {
        let id = NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed);
        Tab { doc, cursor: 0, anchor: 0, top: 0, hcol: 0, want_col: None, wheel: Vec2::ZERO, width: 0, id, title: None, jumps: Vec::new(), hl: None, settings: false, lex: syntax::Checkpoints::default(), kept: None, stale: false, read_as: None }
    }

    /// Swaps in the file as it is on disk now, keeping the view where it was.
    fn reload(&mut self) -> std::io::Result<()> {
        let Some(path) = self.doc.path.clone() else { return Ok(()) };
        self.doc = Doc::open_as(&path, self.read_as)?;
        self.lex = syntax::Checkpoints::default();
        self.stale = false;
        let len = self.doc.len();
        (self.cursor, self.anchor, self.top) = (self.cursor.min(len), self.anchor.min(len), self.top.min(len));
        Ok(())
    }

    fn name(&self) -> String {
        if let Some(t) = &self.title {
            return t.clone();
        }
        self.doc.path.as_ref().and_then(|p| p.file_name()).map_or("untitled".into(), |n| n.to_string_lossy().into_owned())
    }

    /// An empty, unnamed, unchanged tab that opening a file may reuse.
    fn is_blank(&self) -> bool {
        self.doc.path.is_none() && self.title.is_none() && !self.doc.dirty && self.doc.len() == 0
    }

    fn sel(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }

    fn set(&mut self, pos: usize, extend: bool) {
        self.cursor = pos;
        if !extend {
            self.anchor = pos;
        }
    }

    fn insert(&mut self, s: &[u8]) {
        let r = self.sel();
        self.doc.replace(r.clone(), s);
        self.set(r.start + s.len(), false);
    }

    fn row_bytes(&self, r: Row, w: usize) -> (usize, Vec<u8>) {
        let s = self.doc.row_start(r, w);
        (s, self.doc.read(s..self.doc.row_end(r, w)))
    }

    fn col_in_row(&self, pos: usize, w: usize) -> (Row, usize) {
        let r = self.doc.row_of(pos, w);
        let (s, b) = self.row_bytes(r, w);
        (r, col_of(&b, pos - s))
    }

    fn pos_at(&self, r: Row, col: usize, w: usize) -> usize {
        let (s, b) = self.row_bytes(r, w);
        s + rel_at_col(&b, col)
    }

    fn walk(&self, mut r: Row, n: usize, down: bool, w: usize) -> Row {
        for _ in 0..n {
            let next = if down { self.doc.next_row(r, w) } else { self.doc.prev_row(r, w) };
            let Some(x) = next else { break };
            r = x;
        }
        r
    }

    /// The grapheme boundary after `pos`, so arrows and Delete never split an emoji or an accent from its letter.
    fn next_cluster(&self, pos: usize) -> usize {
        let b = self.doc.read(pos..(pos + 64).min(self.doc.len()));
        let valid = b.utf8_chunks().next().map_or("", |c| c.valid());
        match valid.graphemes(true).next() {
            Some(g) => pos + g.len(),
            None => self.doc.next_char(pos),
        }
    }

    /// The grapheme boundary before `pos`.
    fn prev_cluster(&self, pos: usize) -> usize {
        let mut start = pos.saturating_sub(64);
        while start < pos && self.doc.byte(start).is_some_and(|b| b & 0xC0 == 0x80) {
            start += 1;
        }
        let b = self.doc.read(start..pos);
        match std::str::from_utf8(&b).ok().and_then(|s| s.graphemes(true).next_back()) {
            Some(g) => pos - g.len(),
            None => self.doc.prev_char(pos),
        }
    }

    fn word_at(&self, p: usize) -> Range<usize> {
        let (mut s, mut e) = (p, p);
        while s > 0 && self.doc.byte(s - 1).is_some_and(is_word) {
            s -= 1;
        }
        while self.doc.byte(e).is_some_and(is_word) {
            e += 1;
        }
        s..e
    }

    fn word_left(&self, mut p: usize) -> usize {
        while p > 0 && !self.doc.byte(p - 1).is_some_and(is_word) {
            p -= 1;
        }
        self.word_at(p).start
    }

    fn word_right(&self, mut p: usize) -> usize {
        while self.doc.byte(p).is_some_and(|b| !is_word(b)) {
            p += 1;
        }
        self.word_at(p).end
    }

    /// Returns true if the key was an editor command.
    fn on_key(&mut self, key: Key, m: Modifiers, w: usize, page: usize) -> bool {
        let (shift, ctrl) = (m.shift, m.command);
        if !matches!(key, Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown) {
            self.want_col = None;
        }
        let d = &self.doc;
        let sel = self.sel();
        match key {
            Key::ArrowLeft if !shift && !ctrl && !sel.is_empty() => self.set(sel.start, false),
            Key::ArrowRight if !shift && !ctrl && !sel.is_empty() => self.set(sel.end, false),
            Key::ArrowLeft => self.set(if ctrl { self.word_left(self.cursor) } else { self.prev_cluster(self.cursor) }, shift),
            Key::ArrowRight => self.set(if ctrl { self.word_right(self.cursor) } else { self.next_cluster(self.cursor) }, shift),
            Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown => {
                let down = matches!(key, Key::ArrowDown | Key::PageDown);
                let n = if matches!(key, Key::PageUp | Key::PageDown) { page } else { 1 };
                let (r, col) = self.col_in_row(self.cursor, w);
                let col = *self.want_col.get_or_insert(col);
                let t = self.walk(r, n, down, w);
                let p = if t != r { self.pos_at(t, col, w) } else if down { d.len() } else { 0 };
                if n > 1 {
                    self.top = d.row_start(self.walk(d.row_of(self.top, w), n, down, w), w);
                }
                self.set(p, shift);
            }
            Key::Home => self.set(if ctrl { 0 } else { d.row_start(d.row_of(self.cursor, w), w) }, shift),
            Key::End if ctrl => self.set(d.len(), shift),
            Key::End => {
                let r = d.row_of(self.cursor, w);
                let e = d.row_end(r, w);
                // A wrapped row ends where the next starts; stay on this row.
                self.set(if e < d.line_end(r.line) { self.prev_cluster(e) } else { e }, shift);
            }
            Key::Backspace | Key::Delete => {
                if sel.is_empty() {
                    self.anchor = match (key == Key::Backspace, ctrl) {
                        (true, true) => self.word_left(self.cursor),
                        (true, false) => self.prev_cluster(self.cursor),
                        (false, true) => self.word_right(self.cursor),
                        (false, false) => self.next_cluster(self.cursor),
                    };
                }
                self.insert(b"");
            }
            Key::Enter => self.insert(self.doc.newline()),
            Key::A if ctrl => (self.anchor, self.cursor) = (0, d.len()),
            Key::Z if ctrl && shift => self.redo(),
            Key::Y if ctrl => self.redo(),
            Key::Z if ctrl => self.undo(),
            _ => return false,
        }
        true
    }

    fn undo(&mut self) {
        if let Some(c) = self.doc.undo() {
            self.set(c, false);
        }
    }

    fn redo(&mut self) {
        if let Some(c) = self.doc.redo() {
            self.set(c, false);
        }
    }

    /// Selects the text of whole lines, without the last line break so the caret stays on the line;
    /// pressed again on whole lines it takes the next line too.
    fn select_lines(&mut self) {
        let s = self.sel();
        let (first, mut last) = (self.doc.line_of(s.start), self.doc.line_of(s.end));
        let whole = s.start == self.doc.line_start(first) && s.end == self.doc.line_end(last) && !s.is_empty();
        if whole && last + 1 < self.doc.line_count() {
            last += 1;
        }
        (self.anchor, self.cursor) = (self.doc.line_start(first), self.doc.line_end(last));
    }

    /// Scrolls so the cursor is on screen: one row for a step past the edge, centered for a jump.
    fn reveal(&mut self, w: usize, rows: usize, cols: usize) {
        let d = &self.doc;
        let cr = d.row_of(self.cursor, w);
        let start = d.row_start(cr, w);
        let top = d.row_of(self.top, w);
        let last = self.walk(top, rows - 1, true, w);
        if start < self.top {
            let step = d.prev_row(top, w) == Some(cr);
            self.top = if step { start } else { d.row_start(self.walk(cr, rows / 2, false, w), w) };
        } else if start > d.row_start(last, w) {
            let step = d.next_row(last, w) == Some(cr);
            self.top = d.row_start(self.walk(cr, if step { rows - 1 } else { rows / 2 }, false, w), w);
        }
        let (_, c) = self.col_in_row(self.cursor, w);
        if c < self.hcol {
            self.hcol = c;
        } else if c >= self.hcol + cols {
            self.hcol = c + 1 - cols;
        }
    }
}

/// Everything the menus and shortcuts can do.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cmd {
    New,
    Settings,
    Open,
    OpenFolder,
    CloseFolder,
    /// Fold the folder panel away, or bring it back.
    FoldPanel,
    Save,
    SaveAs,
    CloseTab,
    CloseAll,
    NextTab,
    PrevTab,
    Exit,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    SelectLine,
    SelectWord,
    Find,
    FindNext,
    GotoLine,
    FindAll,
    Replace,
    ReplaceOne,
    ReplaceAll,
    FindInFiles,
    SearchFiles,
    Format,
    Wrap,
    Mode(Mode),
    WholeWord,
    Reload,
    /// Open the n-th recent file.
    Recent(usize),
    /// Read the file again as the n-th encoding of `doc::encodings`.
    ReopenAs(usize),
    /// Save in the n-th encoding from now on.
    Encode(usize),
}

/// A Find in Files search running on another thread.
struct Job {
    rx: mpsc::Receiver<Results>,
    total: Arc<AtomicUsize>,
    done: Arc<AtomicUsize>,
    hl: (String, How),
}

/// The search options as the results header names them.
fn how_name(h: How) -> String {
    format!("{}{}", mode_name(h.mode), if h.whole { ", whole word" } else { "" })
}

fn mode_name(m: Mode) -> &'static str {
    MODES.iter().find(|x| x.0 == m).map_or("", |x| x.1)
}

/// Search modes: name, find-bar icon, tooltip.
const MODES: [(Mode, &str, &str, &str); 3] = [
    (Mode::Exact, "Exact", "Aa", "Exact: same upper/lower case"),
    (Mode::Contains, "Contains", "a=A", "Contains: any upper/lower case"),
    (Mode::Similar, "Similar", "≈", "Similar: any case, ignores spaces, _ - . and accents"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Drag {
    Text,
    /// Started on this line number in the gutter.
    Lines(usize),
}

/// What the name box in the folder panel is for.
#[derive(Clone)]
enum Naming {
    /// A new file in this folder.
    File(PathBuf),
    /// A new folder in this folder.
    Folder(PathBuf),
    /// A new name for this file or folder.
    Rename(PathBuf),
}

/// What a right-click menu of the folder panel asked for.
enum Act {
    Name(Naming),
    /// Remember this file or folder for Paste; true to move it, false to copy it.
    Clip(PathBuf, bool),
    /// Put the remembered one into this folder.
    Paste(PathBuf),
    Delete(PathBuf),
}

/// The last part of a path, for messages; the whole path if it has none.
fn short(p: &std::path::Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

enum Bar {
    Find(String),
    Goto(String),
    Files { q: String, dir: String },
}

struct App {
    tabs: Vec<Tab>,
    cur: usize,
    wrap: bool,
    bar: Option<Bar>,
    focus_bar: bool,
    bar_focused: bool,
    reveal: bool,
    /// Find result shown in the bar, like "4 of 36".
    found: String,
    mode: Mode,
    /// Find skips matches inside longer words.
    whole: bool,
    /// Recently opened files, newest first.
    recent: Vec<PathBuf>,
    /// `None` if the recovery folder cannot be used.
    recover: Option<Recover>,
    last_tick: Instant,
    ticks: u32,
    /// Pointer offset inside the scrollbar thumb while it is dragged.
    grab: Option<f32>,
    /// The same for the horizontal scrollbar.
    hgrab: Option<f32>,
    drag: Option<Drag>,
    msg: String,
    title: String,
    closing: bool,
    /// Replace text; `Some` shows the replace row under Find.
    replace: Option<String>,
    job: Option<Job>,
    /// A results line was double-clicked; jump after drawing.
    jump: Option<Jump>,
    settings: Settings,
    /// The folder shown in the side panel.
    folder: Option<tree::Tree>,
    /// The name box of the folder panel: what it is for, the text typed so far, and whether to give it the keyboard.
    naming: Option<(Naming, String, bool)>,
    /// The folder panel is folded away to a narrow strip.
    folder_hidden: bool,
    /// The file or folder that Cut (true) or Copy (false) of the folder panel remembered.
    clip: Option<(PathBuf, bool)>,
    /// Files over 1 GB waiting for the user to confirm, with the note shown for each.
    pending_big: Vec<(PathBuf, String)>,
    /// The "don't show this again" box in that dialog.
    dont_warn: bool,
    /// Split view: the id of the tab in the half that is not the active one.
    split: Option<u64>,
    /// In split view, the active half is the right one.
    right: bool,
    /// The id of the tab the active half showed last frame.
    shown: u64,
    /// Files handed over by a second XL start (open in tabs).
    inbox: Option<mpsc::Receiver<Vec<PathBuf>>>,
}

impl App {
    fn new(ctx: &egui::Context, files: Vec<PathBuf>, settings: Settings) -> Self {
        TAB.store(settings.tab_width, Ordering::Relaxed);
        let mut app = App {
            tabs: vec![Tab::new(Doc::empty())],
            cur: 0,
            wrap: settings.wrap,
            bar: None,
            focus_bar: false,
            bar_focused: false,
            reveal: false,
            grab: None,
            hgrab: None,
            drag: None,
            found: String::new(),
            mode: settings.mode,
            whole: false,
            recent: settings::load_recent(),
            recover: None,
            last_tick: Instant::now(),
            ticks: 0,
            msg: String::new(),
            title: String::new(),
            closing: false,
            replace: None,
            job: None,
            jump: None,
            inbox: None,
            pending_big: Vec::new(),
            dont_warn: false,
            split: None,
            right: false,
            shown: 0,
            settings,
            folder: None,
            naming: None,
            clip: None,
            folder_hidden: false,
        };
        app.listen(ctx);
        // A window started for one file in windows mode must not reopen the whole saved list.
        if app.settings.remember_tabs && (!app.settings.windows || files.is_empty()) {
            let (tabs, active) = settings::load_session();
            for s in tabs.iter().filter(|s| s.path.is_file()) {
                app.open(s.path.clone());
                let t = app.tab();
                if t.doc.path.as_ref() == Some(&s.path) {
                    t.set(s.cursor.min(t.doc.len()), false);
                    t.top = s.top.min(t.doc.len());
                }
            }
            app.cur = active.min(app.tabs.len() - 1);
        }
        files.into_iter().for_each(|f| app.open(f));
        app.recover_unsaved();
        app
    }

    fn tab(&mut self) -> &mut Tab {
        &mut self.tabs[self.cur]
    }

    fn how(&self) -> How {
        How { mode: self.mode, whole: self.whole }
    }

    /// Shows a tab, in place of the current one if that is still blank.
    fn push_tab(&mut self, tab: Tab) {
        if self.tab().is_blank() {
            *self.tab() = tab;
        } else {
            self.tabs.push(tab);
            self.cur = self.tabs.len() - 1;
        }
    }

    /// Opens the unsaved documents an XL that crashed left behind, and starts keeping copies of ours.
    fn recover_unsaved(&mut self) {
        let Some(dir) = settings::dir().map(|d| d.join("recover")) else { return };
        match Recover::start(dir) {
            Ok((r, found)) => {
                self.recover = Some(r);
                let (mut ok, mut lost) = (0, Vec::new());
                for d in found {
                    match d {
                        Ok(doc) => {
                            self.push_tab(Tab::new(doc));
                            ok += 1;
                        }
                        Err(e) => lost.push(e.to_string()),
                    }
                }
                if ok + lost.len() > 0 {
                    self.msg = format!("XL did not close properly: recovered unsaved changes in {ok} tab{}", if ok == 1 { "" } else { "s" });
                    if !lost.is_empty() {
                        self.msg += &format!("; could not recover {}: {}", lost.len(), lost.join("; "));
                    }
                }
                self.keep_unsaved();
            }
            Err(e) => self.msg = format!("Crash recovery is off: {e}"),
        }
    }

    /// Brings the recovery copies on disk in line with the changed tabs.
    fn keep_unsaved(&mut self) {
        let Some(r) = &self.recover else { return };
        for t in &mut self.tabs {
            let rev = Some(t.doc.rev());
            if !t.doc.dirty || t.title.is_some() {
                if t.kept.take().is_some() {
                    r.forget(t.id);
                }
            } else if t.kept != rev {
                match t.doc.snapshot().map(|s| r.keep(t.id, &s)) {
                    Some(Ok(())) => t.kept = rev,
                    Some(Err(e)) => self.msg = format!("No recovery copy of {}: {e}", t.name()),
                    None => {}
                }
            }
        }
    }

    /// Notices files that another program changed: small unchanged ones are read again, the rest are marked.
    fn check_disk(&mut self) {
        let t = &mut self.tabs[self.cur];
        if !t.doc.changed_on_disk() {
            return;
        }
        if t.doc.dirty || t.doc.len() > AUTO_RELOAD {
            t.stale = true;
            return;
        }
        let name = t.name();
        self.msg = match t.reload() {
            Ok(()) => format!("{name} changed on disk: showing the new text"),
            Err(e) => format!("{name} changed on disk, and reading it again failed: {e}"),
        };
    }

    /// Reads the current file again, as `encoding` if given, after asking about unsaved changes.
    fn reload(&mut self, encoding: Option<Encoding>) {
        let t = &mut self.tabs[self.cur];
        if t.doc.path.is_none() {
            self.msg = "This tab has no file to read again".into();
            return;
        }
        let name = t.name();
        if t.doc.dirty && !confirm(format!("Read {name} again from disk? Your unsaved changes will be lost.")) {
            return;
        }
        t.read_as = encoding.or(t.read_as);
        self.msg = match t.reload() {
            Ok(()) => format!("Read {name} again as {}", t.doc.encoding.name()),
            Err(e) => format!("Cannot read {name} again: {e}"),
        };
    }

    /// Opens a file, first asking about files over 1 GB if the setting is on.
    fn open(&mut self, path: PathBuf) {
        if path.is_dir() {
            self.folder = Some(tree::Tree::new(path));
            self.folder_hidden = false;
            return;
        }
        let already = self.tabs.iter().any(|t| t.doc.path.as_ref() == Some(&path));
        let size = std::fs::metadata(&path).map_or(0, |m| m.len());
        if self.settings.warn_big && size > BIG_FILE && !(already && self.settings.reuse_tab) {
            if !self.pending_big.iter().any(|(p, _)| *p == path) {
                let note = big_file_note(&path, size);
                self.pending_big.push((path, note));
            }
            return;
        }
        self.open_now(path);
    }

    fn open_now(&mut self, path: PathBuf) {
        if self.settings.reuse_tab
            && let Some(i) = self.tabs.iter().position(|t| t.doc.path.as_ref() == Some(&path))
        {
            self.cur = i;
            return;
        }
        match Doc::open(&path) {
            Ok(doc) => {
                self.push_tab(Tab::new(doc));
                self.msg.clear();
                self.remember(&path);
            }
            Err(e) => self.msg = format!("Cannot open {}: {e}", path.display()),
        }
    }

    /// Puts a file first in the File menu's recent list.
    fn remember(&mut self, path: &std::path::Path) {
        if let Err(e) = settings::add_recent(&mut self.recent, path) {
            self.msg = format!("Recent files not saved: {e}");
        }
    }

    fn save(&mut self, i: usize, save_as: bool) -> bool {
        let t = &mut self.tabs[i];
        let path = match (&t.doc.path, save_as) {
            (Some(p), false) => p.clone(),
            _ => match FileDialog::new().set_file_name(t.name()).save_file() {
                Some(p) => p,
                None => return false,
            },
        };
        let same = t.doc.path.as_ref() == Some(&path);
        if same && t.doc.changed_on_disk() && !confirm(format!("Another program changed {} after XL read it. Replace it with your text?", t.name())) {
            return false;
        }
        let res = t.doc.save(&path);
        t.cursor = t.cursor.min(t.doc.len());
        t.anchor = t.anchor.min(t.doc.len());
        match res {
            Ok(()) => {
                t.stale = false;
                self.msg = format!("Saved {}", path.display());
                if !same {
                    self.remember(&path);
                }
                self.keep_unsaved();
                true
            }
            Err(e) => {
                self.msg = format!("Save failed: {e}");
                MessageDialog::new().set_level(MessageLevel::Error).set_title("XL").set_description(&self.msg).show();
                false
            }
        }
    }

    /// Returns false if the user cancelled.
    fn close_tab(&mut self, i: usize) -> bool {
        if self.tabs[i].doc.dirty {
            let ask = MessageDialog::new()
                .set_title("XL")
                .set_description(format!("Save changes to {}?", self.tabs[i].name()))
                .set_buttons(MessageButtons::YesNoCancel)
                .show();
            match ask {
                MessageDialogResult::Yes if self.save(i, false) => {}
                MessageDialogResult::No => {}
                _ => return false,
            }
        }
        let closed = self.tabs.remove(i);
        if let (Some(r), Some(_)) = (&self.recover, closed.kept) {
            r.forget(closed.id);
        }
        if self.tabs.is_empty() {
            self.tabs.push(Tab::new(Doc::empty()));
        }
        if self.cur > i || self.cur == self.tabs.len() {
            self.cur -= 1;
        }
        true
    }

    /// Selects the next match; `here` searches again from the selection start, for a mode change.
    fn find_next(&mut self, q: &str, here: bool) {
        let how = self.how();
        let t = self.tab();
        let from = if here { t.sel().start } else { t.sel().end };
        // shortcut: sync find + count, ~30 ms per 200 MB → thread if multi-GB lags
        match search::find(&t.doc, q.as_bytes(), how, from) {
            Some(m) => {
                (t.anchor, t.cursor) = (m.start, m.end);
                let (all, before) = search::count(&t.doc, q.as_bytes(), how, m.start);
                self.found = format!("{} of {all}", before + 1);
                self.reveal = true;
            }
            None => self.found = "No results".into(),
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let (c, cs) = (Modifiers::COMMAND, Modifiers::COMMAND | Modifiers::SHIFT);
        // Most specific first: consume_key ignores extra Shift.
        let keys = [
            (Modifiers::ALT | Modifiers::SHIFT, Key::F, Cmd::Format),
            (cs, Key::S, Cmd::SaveAs),
            (c, Key::S, Cmd::Save),
            (cs, Key::O, Cmd::OpenFolder),
            (c, Key::B, Cmd::FoldPanel),
            (c, Key::O, Cmd::Open),
            (c, Key::N, Cmd::New),
            (c, Key::Comma, Cmd::Settings),
            (cs, Key::W, Cmd::CloseAll),
            (c, Key::W, Cmd::CloseTab),
            (cs, Key::Tab, Cmd::PrevTab),
            (c, Key::Tab, Cmd::NextTab),
            (Modifiers::ALT, Key::Z, Cmd::Wrap),
            (cs, Key::F, Cmd::FindInFiles),
            (c, Key::F, Cmd::Find),
            (c, Key::H, Cmd::Replace),
            (Modifiers::ALT, Key::Enter, Cmd::FindAll),
            (c, Key::G, Cmd::GotoLine),
            (Modifiers::NONE, Key::F3, Cmd::FindNext),
            (Modifiers::NONE, Key::F5, Cmd::Reload),
            (Modifiers::ALT, Key::W, Cmd::WholeWord),
            (c, Key::L, Cmd::SelectLine),
            (c, Key::D, Cmd::SelectWord),
        ];
        for (m, k, cmd) in keys {
            if ctx.input_mut(|i| i.consume_key(m, k)) {
                if m.alt {
                    // Windows also sends the letter as text, which the find box would type.
                    ctx.input_mut(|i| i.events.retain(|e| !matches!(e, Event::Text(_))));
                }
                self.run(ctx, cmd);
            }
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.bar = None;
            self.naming = None;
        }
    }

    fn run(&mut self, ctx: &egui::Context, cmd: Cmd) {
        let n = self.tabs.len();
        match cmd {
            Cmd::Settings => match self.tabs.iter().position(|t| t.settings) {
                Some(i) => self.cur = i,
                None => {
                    let mut t = Tab::new(Doc::empty());
                    t.title = Some("Settings".into());
                    t.settings = true;
                    self.tabs.push(t);
                    self.cur = n;
                }
            },
            Cmd::New => {
                self.tabs.push(Tab::new(Doc::empty()));
                self.cur = n;
            }
            Cmd::OpenFolder => {
                if let Some(dir) = FileDialog::new().pick_folder() {
                    self.open(dir);
                }
            }
            Cmd::CloseFolder => self.folder = None,
            Cmd::FoldPanel => self.folder_hidden = !self.folder_hidden,
            Cmd::Open => {
                if let Some(files) = FileDialog::new().pick_files() {
                    files.into_iter().for_each(|f| self.open_user(f));
                }
            }
            Cmd::Save => _ = self.save(self.cur, false),
            Cmd::SaveAs => _ = self.save(self.cur, true),
            Cmd::CloseTab => _ = self.close_tab(self.cur),
            Cmd::CloseAll => {
                // Last to first, so each index stays valid; stop if the user cancels a save prompt.
                for i in (0..self.tabs.len()).rev() {
                    if !self.close_tab(i) {
                        break;
                    }
                }
            }
            Cmd::NextTab => self.cur = (self.cur + 1) % n,
            Cmd::PrevTab => self.cur = (self.cur + n - 1) % n,
            Cmd::Exit => ctx.send_viewport_cmd(ViewportCommand::Close),
            Cmd::Undo => self.tab().undo(),
            Cmd::Redo => self.tab().redo(),
            // egui turns these into the same Cut/Copy/Paste events the keyboard sends.
            Cmd::Cut => ctx.send_viewport_cmd(ViewportCommand::RequestCut),
            Cmd::Copy => ctx.send_viewport_cmd(ViewportCommand::RequestCopy),
            Cmd::Paste => ctx.send_viewport_cmd(ViewportCommand::RequestPaste),
            Cmd::SelectAll => {
                let t = self.tab();
                (t.anchor, t.cursor) = (0, t.doc.len());
            }
            Cmd::SelectLine => self.tab().select_lines(),
            Cmd::SelectWord => {
                let t = self.tab();
                let r = t.word_at(t.cursor);
                (t.anchor, t.cursor) = (r.start, r.end);
            }
            Cmd::Find | Cmd::Replace => {
                let q = self.selected_query();
                self.bar = Some(Bar::Find(q));
                self.replace = (cmd == Cmd::Replace).then(|| self.replace.take().unwrap_or_default());
                self.found.clear();
                self.focus_bar = true;
            }
            Cmd::FindInFiles => {
                let q = self.selected_query();
                let dir = self.tab().doc.path.as_ref().and_then(|p| p.parent()).map(|p| p.display().to_string());
                let dir = dir.or_else(|| std::env::current_dir().ok().map(|d| d.display().to_string())).unwrap_or_default();
                self.bar = Some(Bar::Files { q, dir });
                self.focus_bar = true;
            }
            Cmd::SearchFiles => self.search_files(ctx),
            Cmd::FindAll => {
                if let Some(Bar::Find(q)) = &self.bar
                    && !q.is_empty()
                {
                    let (q, how) = (q.clone(), self.how());
                    let t = &self.tabs[self.cur];
                    // shortcut: sync Find All, ~0.2 s per 200 MB → thread if multi-GB lags
                    let r = results::find_all(&t.doc, t.id, &t.name(), &q, how, &how_name(how));
                    self.open_results(r, (q, how));
                }
            }
            Cmd::WholeWord => {
                self.whole = !self.whole;
                self.find_again();
            }
            Cmd::Reload => self.reload(None),
            Cmd::Recent(i) => {
                if let Some(p) = self.recent.get(i).cloned() {
                    self.open_user(p);
                }
            }
            Cmd::ReopenAs(i) => self.reload(Some(doc::encodings()[i])),
            Cmd::Encode(i) => {
                let e = doc::encodings()[i];
                let t = self.tab();
                if t.doc.encoding != e {
                    (t.doc.encoding, t.doc.dirty) = (e, true);
                    self.msg = format!("The next save writes {}", e.name());
                }
            }
            Cmd::ReplaceOne | Cmd::ReplaceAll => self.replace(cmd == Cmd::ReplaceAll),
            Cmd::Format => self.format(),
            Cmd::FindNext => match &self.bar {
                Some(Bar::Find(q)) if !q.is_empty() => {
                    let q = q.clone();
                    self.find_next(&q, false);
                }
                _ => self.run(ctx, Cmd::Find),
            },
            Cmd::GotoLine => {
                self.bar = Some(Bar::Goto(String::new()));
                self.focus_bar = true;
            }
            Cmd::Wrap => self.wrap = !self.wrap,
            Cmd::Mode(m) => {
                if self.mode != m {
                    self.mode = m;
                    self.find_again();
                }
            }
        }
        self.reveal |= matches!(cmd, Cmd::Undo | Cmd::Redo | Cmd::SelectLine | Cmd::SelectWord);
    }

    /// Searches again from the selection, after the mode or whole-word choice changed.
    fn find_again(&mut self) {
        self.found.clear();
        if let Some(Bar::Find(q)) = &self.bar
            && !q.is_empty()
        {
            let q = q.clone();
            self.find_next(&q, true);
        }
    }

    /// Formats the selection, or the whole document, as JSON or XML; one undo step.
    fn format(&mut self) {
        let t = self.tab();
        let s = t.sel();
        let r = if s.is_empty() { 0..t.doc.len() } else { s };
        let src = t.doc.read(r.clone());
        let Some(kind) = format::detect(t.doc.path.as_deref(), &src) else {
            self.msg = "Format works on JSON and XML/HTML".into();
            return;
        };
        let out = format::format(kind, &src, t.doc.newline());
        if out == src {
            self.msg = "Already formatted".into();
            return;
        }
        t.doc.replace(r.clone(), &out);
        t.set(r.start, false);
        let name = if kind == format::Kind::Json { "JSON" } else { "XML" };
        self.msg = format!("Formatted as {name}: {} lines (Ctrl+Z to undo)", memchr::memchr_iter(b'\n', &out).count() + 1);
        self.reveal = true;
    }

    /// In tabs mode, take files from later XL starts.
    fn listen(&mut self, ctx: &egui::Context) {
        if self.settings.windows || self.inbox.is_some() {
            return;
        }
        let ctx = ctx.clone();
        self.inbox = instance_note().and_then(|n| instance::listen(&n, move || ctx.request_repaint()));
    }

    /// Opens a file the user picked or dropped: in windows mode a new XL window, unless this one is still blank.
    fn open_user(&mut self, path: PathBuf) {
        let open = self.settings.reuse_tab && self.tabs.iter().any(|t| t.doc.path.as_ref() == Some(&path));
        let here = self.tab().is_blank() || open;
        if !self.settings.windows || here {
            return self.open(path);
        }
        if let Err(e) = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg(&path).spawn()) {
            self.msg = format!("Cannot open a new window: {e}");
        }
    }

    /// Asks before opening a file over 1 GB.
    fn big_file_dialog(&mut self, ctx: &egui::Context) {
        let Some((path, note)) = self.pending_big.first() else { return };
        let name = path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
        let mut choice = None;
        let modal = egui::Modal::new(egui::Id::unique("big-file")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.heading(format!("Open {name}?"));
            ui.add_space(8.0);
            ui.label(note.as_str());
            ui.add_space(10.0);
            ui.checkbox(&mut self.dont_warn, "Don't show this again (Settings → Large files turns it back on)");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Open").clicked() {
                    choice = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    choice = Some(false);
                }
            });
        });
        let choice = choice.or_else(|| modal.should_close().then_some(false));
        let Some(open) = choice else { return };
        let (path, _) = self.pending_big.remove(0);
        if std::mem::take(&mut self.dont_warn) {
            self.settings.warn_big = false;
            if let Err(e) = self.settings.save() {
                self.msg = format!("Settings not saved: {e}");
            }
        }
        if open {
            self.open_now(path);
            if !self.settings.warn_big {
                // The user turned the warning off: open the rest of the queue too.
                std::mem::take(&mut self.pending_big).into_iter().for_each(|(p, _)| self.open_now(p));
            }
        }
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        let before = self.settings.clone();
        let s = &mut self.settings;
        egui::Frame::new().fill(colors().bg).inner_margin(28).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            ui.heading(RichText::new("Settings").color(colors().fg).size(22.0));
            ui.add_space(16.0);
            egui::Grid::new("settings").num_columns(2).spacing([32.0, 18.0]).show(ui, |ui| {
                ui.label(RichText::new("Theme").color(colors().fg));
                ui.horizontal(|ui| {
                    ui.radio_value(&mut s.theme, None, "Match Windows");
                    for (i, th) in theme::THEMES.iter().enumerate() {
                        ui.radio_value(&mut s.theme, Some(i), th.name);
                    }
                });
                ui.end_row();
                ui.label(RichText::new("Open files").color(colors().fg));
                ui.vertical(|ui| {
                    ui.radio_value(&mut s.windows, false, "As tabs in one window");
                    ui.radio_value(&mut s.windows, true, "Each in its own window");
                    ui.label(RichText::new("With tabs, files opened from Explorer join the XL window that is already open.").color(colors().dim));
                });
                ui.end_row();
                ui.label(RichText::new("Same file again").color(colors().fg));
                ui.checkbox(&mut s.reuse_tab, "Switch to its open tab instead of opening a new one");
                ui.end_row();
                ui.label(RichText::new("Remember tabs").color(colors().fg));
                ui.checkbox(&mut s.remember_tabs, "Reopen the files that were open when XL closed");
                ui.end_row();
                ui.label(RichText::new("Large files").color(colors().fg));
                ui.checkbox(&mut s.warn_big, "Warn before opening files over 1 GB");
                ui.end_row();
                ui.label(RichText::new("Word wrap").color(colors().fg));
                ui.checkbox(&mut s.wrap, "On");
                ui.end_row();
                ui.label(RichText::new("Font size").color(colors().fg));
                ui.add(egui::Slider::new(&mut s.font_size, 10.0..=28.0).step_by(1.0));
                ui.end_row();
                ui.label(RichText::new("Tab width").color(colors().fg));
                ui.horizontal(|ui| {
                    for w in [2, 4, 8] {
                        ui.radio_value(&mut s.tab_width, w, w.to_string());
                    }
                });
                ui.end_row();
                ui.label(RichText::new("Search mode").color(colors().fg));
                ui.horizontal(|ui| {
                    for (m, name, _, _) in MODES {
                        ui.radio_value(&mut s.mode, m, name);
                    }
                });
                ui.end_row();
            });
            ui.add_space(20.0);
            let path = settings::dir().map(|d| d.join("settings.ini").display().to_string()).unwrap_or_default();
            ui.label(RichText::new(format!("Changes apply now and are saved to {path}")).color(colors().dim));
        });
        let s = self.settings.clone();
        if s == before {
            return;
        }
        TAB.store(s.tab_width, Ordering::Relaxed);
        if s.wrap != before.wrap {
            self.wrap = s.wrap;
        }
        if s.mode != before.mode {
            self.mode = s.mode;
        }
        self.listen(&ui.ctx().clone());
        if let Err(e) = s.save() {
            self.msg = format!("Settings not saved: {e}");
        }
    }

    /// The selection as a search query, if it is short and on one line.
    fn selected_query(&mut self) -> String {
        let t = self.tab();
        let s = t.sel();
        let q = if s.len() < 1000 { lossy(&t.doc.read(s)) } else { String::new() };
        if q.contains('\n') { String::new() } else { q }
    }

    fn replace(&mut self, all: bool) {
        let (Some(Bar::Find(q)), Some(with)) = (&self.bar, &self.replace) else { return };
        if q.is_empty() {
            return;
        }
        let (q, with, mode) = (q.clone(), with.clone(), self.how());
        let t = self.tab();
        if all {
            let mut ranges = Vec::new();
            search::each(&t.doc, q.as_bytes(), mode, |m| {
                ranges.push(m);
                true
            });
            t.doc.replace_all(&ranges, with.as_bytes());
            let end = t.doc.len();
            t.set(t.cursor.min(end), false);
            self.msg = format!("Replaced {} matches", ranges.len());
            self.found.clear();
            return;
        }
        // Replace the selection only if it is the current match, then move to the next one.
        let s = t.sel();
        if !s.is_empty() && search::find(&t.doc, q.as_bytes(), mode, s.start) == Some(s.clone()) {
            t.doc.replace(s.clone(), with.as_bytes());
            t.set(s.start + with.len(), false);
        }
        self.find_next(&q, false);
    }

    fn search_files(&mut self, ctx: &egui::Context) {
        let Some(Bar::Files { q, dir }) = &self.bar else { return };
        if q.is_empty() || self.job.is_some() {
            return;
        }
        let (q, dir, mode) = (q.clone(), PathBuf::from(dir), self.how());
        let (tx, rx) = mpsc::channel();
        let (total, done) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (t, d, query, ctx) = (Arc::clone(&total), Arc::clone(&done), q.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = results::find_in_files(&dir, &query, mode, &how_name(mode), &t, &d);
            // The receiver is gone only if the app is closing; nothing left to show then.
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.job = Some(Job { rx, total, done, hl: (q, mode) });
    }

    /// Shows results in the "Find Results" tab, reusing it unless it was edited.
    fn open_results(&mut self, r: Results, hl: (String, How)) {
        let mut t = Tab::new(Doc::from_bytes(r.text.as_bytes()));
        t.title = Some("Find Results".into());
        t.jumps = r.jumps;
        t.hl = Some(hl);
        match self.tabs.iter().position(|x| x.title.as_deref() == Some("Find Results") && !x.doc.dirty) {
            Some(i) => {
                self.tabs[i] = t;
                self.cur = i;
            }
            None => {
                self.tabs.push(t);
                self.cur = self.tabs.len() - 1;
            }
        }
    }

    fn jump_to(&mut self, j: Jump) {
        match j {
            Jump::Tab(id, pos) => {
                let Some(i) = self.tabs.iter().position(|t| t.id == id) else {
                    self.msg = "That tab is closed".into();
                    return;
                };
                self.cur = i;
                let t = self.tab();
                t.set(pos.min(t.doc.len()), false);
            }
            Jump::File(path, line, col) => {
                self.open(path.clone());
                let t = self.tab();
                if t.doc.path.as_ref() != Some(&path) {
                    return;
                }
                let l = line.min(t.doc.line_count() - 1);
                t.set((t.doc.line_start(l) + col).min(t.doc.line_end(l)), false);
            }
        }
        self.reveal = true;
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) -> Option<Cmd> {
        let mut cmd = None;
        let (mode, wrap, whole) = (self.mode, self.wrap, self.whole);
        let recent: Vec<String> = self.recent.iter().map(|p| p.display().to_string()).collect();
        let (encoding, has_file, has_folder) = (self.tab().doc.encoding, self.tab().doc.path.is_some(), self.folder.is_some());
        let folded = self.folder_hidden;
        egui::MenuBar::new().ui(ui, |ui| {
            let mut item = |ui: &mut egui::Ui, label: &str, keys: &str, c: Cmd| {
                if ui.add(egui::Button::new(label).shortcut_text(RichText::new(keys).color(colors().dim))).clicked() {
                    cmd = Some(c);
                }
            };
            ui.menu_button("File", |ui| {
                item(ui, "New", "Ctrl+N", Cmd::New);
                item(ui, "Open…", "Ctrl+O", Cmd::Open);
                item(ui, "Open Folder…", "Ctrl+Shift+O", Cmd::OpenFolder);
                if has_folder {
                    item(ui, if folded { "Show Folder Panel" } else { "Hide Folder Panel" }, "Ctrl+B", Cmd::FoldPanel);
                    item(ui, "Close Folder", "", Cmd::CloseFolder);
                }
                ui.add_enabled_ui(!recent.is_empty(), |ui| {
                    ui.menu_button("Open Recent", |ui| {
                        for (i, path) in recent.iter().enumerate() {
                            item(ui, path, "", Cmd::Recent(i));
                        }
                    });
                });
                item(ui, "Save", "Ctrl+S", Cmd::Save);
                item(ui, "Save As…", "Ctrl+Shift+S", Cmd::SaveAs);
                ui.separator();
                ui.add_enabled_ui(has_file, |ui| {
                    item(ui, "Read Again from Disk", "F5", Cmd::Reload);
                    ui.menu_button("Reopen with Encoding", |ui| {
                        for (i, e) in doc::encodings().into_iter().enumerate() {
                            item(ui, e.name(), "", Cmd::ReopenAs(i));
                        }
                    });
                });
                ui.menu_button("Save with Encoding", |ui| {
                    for (i, e) in doc::encodings().into_iter().enumerate() {
                        let label = if e == encoding { format!("● {}", e.name()) } else { format!("○ {}", e.name()) };
                        item(ui, &label, "", Cmd::Encode(i));
                    }
                });
                ui.separator();
                item(ui, "Close Tab", "Ctrl+W", Cmd::CloseTab);
                item(ui, "Close All Files", "Ctrl+Shift+W", Cmd::CloseAll);
                item(ui, "Settings…", "Ctrl+,", Cmd::Settings);
                ui.separator();
                item(ui, "Exit", "", Cmd::Exit);
            });
            ui.menu_button("Edit", |ui| {
                item(ui, "Undo", "Ctrl+Z", Cmd::Undo);
                item(ui, "Redo", "Ctrl+Y", Cmd::Redo);
                ui.separator();
                item(ui, "Cut", "Ctrl+X", Cmd::Cut);
                item(ui, "Copy", "Ctrl+C", Cmd::Copy);
                item(ui, "Paste", "Ctrl+V", Cmd::Paste);
                ui.separator();
                item(ui, "Format JSON / XML", "Shift+Alt+F", Cmd::Format);
                item(ui, if wrap { "✔ Word Wrap" } else { "   Word Wrap" }, "Alt+Z", Cmd::Wrap);
            });
            ui.menu_button("Selection", |ui| {
                item(ui, "Select All", "Ctrl+A", Cmd::SelectAll);
                item(ui, "Select Line", "Ctrl+L", Cmd::SelectLine);
                item(ui, "Select Word", "Ctrl+D", Cmd::SelectWord);
            });
            ui.menu_button("Find", |ui| {
                item(ui, "Find…", "Ctrl+F", Cmd::Find);
                item(ui, "Find Next", "F3", Cmd::FindNext);
                item(ui, "Find All", "Alt+Enter", Cmd::FindAll);
                item(ui, "Replace…", "Ctrl+H", Cmd::Replace);
                item(ui, "Find in Files…", "Ctrl+Shift+F", Cmd::FindInFiles);
                item(ui, "Go to Line…", "Ctrl+G", Cmd::GotoLine);
                ui.separator();
                for (m, name, _, _) in MODES {
                    let label = if mode == m { format!("● {name}") } else { format!("○ {name}") };
                    item(ui, &label, "", Cmd::Mode(m));
                }
                item(ui, if whole { "✔ Whole Word" } else { "   Whole Word" }, "Alt+W", Cmd::WholeWord);
            });
        });
        cmd
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) || self.closing {
            return;
        }
        ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        if self.settings.remember_tabs {
            let tabs: Vec<_> = self
                .tabs
                .iter()
                .filter_map(|t| Some(settings::SessionTab { path: t.doc.path.clone()?, cursor: t.cursor, top: t.top }))
                .collect();
            let active = self.tabs[..self.cur].iter().filter(|t| t.doc.path.is_some()).count();
            if let Err(e) = settings::save_session(&tabs, active) {
                self.msg = format!("Open tabs not remembered: {e}");
            }
        }
        while let Some(i) = self.tabs.iter().position(|t| t.doc.dirty) {
            self.cur = i;
            if !self.close_tab(i) {
                return;
            }
        }
        if let Some(r) = &self.recover {
            r.clear();
        }
        self.closing = true;
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        let (mut pick, mut close, mut side, mut unsplit) = (None, None, None, false);
        let split = self.split;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 1.0;
            for (i, t) in self.tabs.iter().enumerate() {
                let (fill, fg) = match (i == self.cur, split == Some(t.id)) {
                    (true, _) => (colors().bg, colors().fg),
                    // The tab in the other half of a split view.
                    (false, true) => (colors().bg, colors().dim),
                    (false, false) => (colors().bg_dark, colors().dim),
                };
                egui::Frame::new().fill(fill).inner_margin(egui::Margin::symmetric(12, 6)).show(ui, |ui| {
                    let dot = if t.doc.dirty { " ●" } else { "" };
                    let label = egui::Label::new(RichText::new(format!("{}{dot}", t.name())).color(fg)).sense(Sense::click());
                    let r = ui.add(label).on_hover_text(t.doc.path.as_ref().map_or(String::new(), |p| p.display().to_string()));
                    if r.clicked() {
                        pick = Some(i);
                    }
                    r.context_menu(|ui| {
                        if ui.button("Show in Other Half").clicked() {
                            side = Some(i);
                            ui.close();
                        }
                        if split.is_some() && ui.button("Close Split View").clicked() {
                            unsplit = true;
                            ui.close();
                        }
                    });
                    if ui.add(egui::Button::new(RichText::new("×").color(fg)).frame(false)).clicked() {
                        close = Some(i);
                    }
                });
            }
        });
        if let Some(i) = pick {
            self.cur = i;
        }
        if let Some(i) = close {
            self.close_tab(i);
        }
        if unsplit {
            self.split = None;
        }
        if let Some(i) = side {
            self.show_beside(i);
        }
    }

    /// Splits the view in two, with tab `i` in the half that is not the active one.
    fn show_beside(&mut self, i: usize) {
        let n = self.tabs.len();
        if n < 2 {
            self.msg = "Split view needs two tabs: open a second file first".into();
            return;
        }
        if self.split.is_none() {
            self.right = false;
        }
        self.split = Some(self.tabs[i].id);
        // The active half cannot show the same tab: it moves on to the next one.
        if i == self.cur {
            self.cur = (i + 1) % n;
        }
        self.shown = self.tabs[self.cur].id;
    }

    /// Draws the tab `i` in one half. True if a mouse press made this half the active one.
    fn pane(&mut self, ui: &mut egui::Ui, i: usize, keys: bool, active: bool) -> bool {
        let act = std::mem::replace(&mut self.cur, i);
        let space = ui.available_rect_before_wrap();
        let took = if self.tabs[i].settings {
            self.settings_ui(ui);
            false
        } else {
            self.editor(ui, keys && active, active)
        };
        // The text is painted, not laid out: claim the space, or the half shrinks to nothing.
        ui.advance_cursor_after_rect(space);
        self.cur = act;
        took
    }

    /// The side panel: the open folder's tree. A click opens a file, or opens and closes a folder;
    /// a right-click offers the file operations.
    fn folder_ui(&mut self, ui: &mut egui::Ui) {
        // New and pasted entries go into `dir`; `entry` is the row the menu is for (none for the top folder).
        fn menu(ui: &mut egui::Ui, dir: &std::path::Path, entry: Option<&std::path::Path>, paste: bool, act: &mut Option<Act>) {
            let mut item = |ui: &mut egui::Ui, label: &str, a: Act| {
                if ui.button(label).clicked() {
                    *act = Some(a);
                }
            };
            item(ui, "New File…", Act::Name(Naming::File(dir.to_path_buf())));
            item(ui, "New Folder…", Act::Name(Naming::Folder(dir.to_path_buf())));
            if let Some(e) = entry {
                ui.separator();
                item(ui, "Rename…", Act::Name(Naming::Rename(e.to_path_buf())));
                item(ui, "Cut", Act::Clip(e.to_path_buf(), true));
                item(ui, "Copy", Act::Clip(e.to_path_buf(), false));
                item(ui, "Delete", Act::Delete(e.to_path_buf()));
            }
            if paste {
                ui.separator();
                item(ui, "Paste", Act::Paste(dir.to_path_buf()));
            }
            if act.is_some() {
                ui.close();
            }
        }
        let Some(tree) = &self.folder else { return };
        let current = self.tabs[self.cur].doc.path.clone();
        let paste = self.clip.is_some();
        let (mut close, mut fold, mut clicked, mut act, mut entered) = (false, false, None, None, false);
        ui.horizontal(|ui| {
            fold = ui.add(egui::Button::new(RichText::new("«").color(colors().fg)).frame(false)).on_hover_text("Hide this panel (Ctrl+B)").clicked();
            close = ui.add(egui::Button::new(RichText::new("×").color(colors().dim)).frame(false)).on_hover_text("Close Folder").clicked();
            let name = egui::Label::new(RichText::new(short(&tree.root)).color(colors().fg).strong()).truncate().sense(Sense::click());
            let tip = format!("{}\nRight-click anywhere in this panel for new, rename, cut, copy, paste and delete", tree.root.display());
            ui.add(name).on_hover_text(tip).context_menu(|ui| menu(ui, &tree.root, None, paste, &mut act));
        });
        if let Some((what, name, focus)) = &mut self.naming {
            let hint = match what {
                Naming::File(d) => format!("New file in {}: Enter makes it, Esc cancels", short(d)),
                Naming::Folder(d) => format!("New folder in {}: Enter makes it, Esc cancels", short(d)),
                Naming::Rename(p) => format!("New name for {}: Enter renames, Esc cancels", short(p)),
            };
            ui.label(RichText::new(hint).color(colors().caret));
            let r = ui.add(TextEdit::singleline(name).desired_width(f32::INFINITY));
            if std::mem::take(focus) {
                r.request_focus();
            }
            entered = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            self.bar_focused |= r.has_focus() || entered;
        }
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        let rows = tree.rows();
        let height = ui.text_style_height(&egui::TextStyle::Button);
        let mut list_end = 0.0;
        let area = egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, height, rows.len(), |ui, range| {
            for &(depth, path, kind) in &rows[range] {
                let is_dir = kind == tree::Kind::Folder;
                let mark = if !is_dir { "   " } else if tree.is_open(path) { "– " } else { "+ " };
                let text = format!("{}{mark}{}", "   ".repeat(depth), short(path));
                let here = current.as_deref() == Some(path);
                let color = match kind {
                    _ if here => colors().fg,
                    tree::Kind::Folder => colors().fg,
                    tree::Kind::Text => colors().dim,
                    // Greyed out further: listed, but not something XL can open.
                    tree::Kind::Other => colors().dim.gamma_multiply(0.5),
                };
                let mut r = ui.add(egui::Button::selectable(here, RichText::new(text).color(color)).frame_when_inactive(false));
                if kind == tree::Kind::Other {
                    r = r.on_hover_text("Not a text file: XL cannot open it. Right-click to rename, cut, copy or delete it.");
                }
                if r.clicked() {
                    clicked = Some((path.to_path_buf(), kind));
                }
                let dir = if is_dir { path } else { path.parent().unwrap_or(&tree.root) };
                r.context_menu(|ui| menu(ui, dir, Some(path), paste, &mut act));
            }
            list_end = ui.min_rect().bottom();
        });
        // The empty space under the last row stands for the top folder.
        let blank = Rect::from_min_max(pos2(area.inner_rect.left(), list_end.max(area.inner_rect.top())), area.inner_rect.max);
        if blank.is_positive() {
            ui.interact(blank, ui.scope_id().with("blank"), Sense::click()).context_menu(|ui| menu(ui, &tree.root, None, paste, &mut act));
        }
        match act {
            Some(Act::Name(what)) => {
                let name = if let Naming::Rename(p) = &what { short(p) } else { String::new() };
                self.naming = Some((what, name, true));
            }
            Some(Act::Clip(path, cut)) => {
                self.msg = format!("{} {}: right-click a folder and pick Paste", if cut { "Cut" } else { "Copied" }, short(&path));
                self.clip = Some((path, cut));
            }
            Some(Act::Paste(dir)) => self.paste(&dir),
            Some(Act::Delete(path)) => self.delete_entry(&path),
            None => {}
        }
        if entered {
            self.finish_naming();
        }
        self.folder_hidden |= fold;
        match clicked {
            Some((dir, tree::Kind::Folder)) => self.folder.as_mut().expect("checked above").toggle(&dir),
            Some((file, tree::Kind::Text)) => self.open_user(file),
            Some((file, tree::Kind::Other)) => self.msg = format!("{} is not a text file, so XL cannot open it", short(&file)),
            None if close => self.folder = None,
            None => {}
        }
    }

    /// Makes the file or folder, or does the rename, that the folder panel's name box asked for.
    fn finish_naming(&mut self) {
        let Some((what, name, _)) = self.naming.take() else { return };
        let made = match &what {
            Naming::File(d) => tree::create(d, &name, false),
            Naming::Folder(d) => tree::create(d, &name, true),
            Naming::Rename(old) => old.parent().ok_or_else(|| std::io::Error::other("this has no folder")).and_then(|dir| self.move_entry(old, dir, &name)),
        };
        match made {
            Ok(path) => {
                self.show_in_tree(path.parent());
                if matches!(what, Naming::File(_)) {
                    self.open_user(path);
                }
            }
            Err(e) => {
                self.msg = format!("Cannot use the name \"{}\": {e}", name.trim());
                self.naming = Some((what, name, true));
            }
        }
    }

    /// Reads the tree again after a file operation, with `dir` shown open.
    fn show_in_tree(&mut self, dir: Option<&std::path::Path>) {
        let Some(t) = &mut self.folder else { return };
        t.refresh();
        if let Some(d) = dir {
            t.show(d);
        }
    }

    /// Moves or renames a file or folder, and takes the open tabs of it, or of files in it, along.
    fn move_entry(&mut self, old: &std::path::Path, dir: &std::path::Path, name: &str) -> std::io::Result<PathBuf> {
        let inside = |t: &Tab| t.doc.path.as_ref().is_some_and(|p| p.starts_with(old));
        let unsaved: Vec<usize> = (0..self.tabs.len()).filter(|&i| self.tabs[i].doc.dirty && inside(&self.tabs[i])).collect();
        if old.is_dir() && !unsaved.is_empty() {
            let files = if unsaved.len() == 1 { format!("{} in {} has", self.tabs[unsaved[0]].name(), short(old)) } else { format!("{} files in {} have", unsaved.len(), short(old)) };
            // No keeps the changes in their tabs, still unsaved; a save that fails stops the move.
            if confirm(format!("{files} unsaved changes. Save before the folder is moved or renamed?")) && !unsaved.iter().all(|&i| self.save(i, false)) {
                return Err(std::io::Error::other("a file could not be saved"));
            }
        }
        // Windows refuses to move a folder while a file in it is open, so tabs of such files let go first.
        let mut held = Vec::new();
        if old.is_dir() {
            for t in &mut self.tabs {
                if t.doc.path.as_ref().is_some_and(|p| p.starts_with(old)) && t.doc.let_go() {
                    held.push(t.id);
                }
            }
        }
        let made = tree::move_to(old, dir, name);
        // A folder that was shown open stays open under its new name.
        if let (Ok(new), Some(t)) = (&made, &mut self.folder)
            && t.is_open(old)
        {
            t.show(new);
        }
        for t in &mut self.tabs {
            let Some(path) = &t.doc.path else { continue };
            if let (Ok(new), Ok(rest)) = (&made, path.strip_prefix(old)) {
                t.doc.path = Some(if rest.as_os_str().is_empty() { new.clone() } else { new.join(rest) });
                // The recovery copy still names the old path: write it again.
                t.kept = None;
            }
            // Take hold again, at the new path or, if the move failed, the old one.
            if held.contains(&t.id)
                && let Some(p) = t.doc.path.clone()
                && let Err(e) = t.doc.hold(&p)
            {
                // The text cannot be read without its file: show an empty tab, not a broken one.
                t.doc = Doc::empty();
                self.msg = format!("Lost the tab of {}: {e}", p.display());
            }
        }
        made
    }

    /// Puts the cut or copied file or folder into `dir`.
    fn paste(&mut self, dir: &std::path::Path) {
        let Some((src, cut)) = self.clip.clone() else { return };
        let done = if cut { self.move_entry(&src, dir, &short(&src)) } else { tree::copy_to(&src, dir) };
        match done {
            Ok(path) => {
                self.msg = format!("{} {} to {}", if cut { "Moved" } else { "Copied" }, short(&src), path.display());
                if cut {
                    self.clip = None;
                }
                self.show_in_tree(Some(dir));
            }
            Err(e) => self.msg = format!("Cannot paste {}: {e}", short(&src)),
        }
    }

    /// Moves a file or folder to the Recycle Bin, after asking. Its open tabs close first, and ask to save changes.
    fn delete_entry(&mut self, path: &std::path::Path) {
        if !confirm(format!("Move {} to the Recycle Bin?", short(path))) {
            return;
        }
        while let Some(i) = self.tabs.iter().position(|t| t.doc.path.as_ref().is_some_and(|p| p.starts_with(path))) {
            if !self.close_tab(i) {
                return;
            }
        }
        match tree::delete(path) {
            Ok(()) => {
                self.msg = format!("Moved {} to the Recycle Bin", short(path));
                self.clip.take_if(|c| c.0.starts_with(path));
            }
            Err(e) => self.msg = format!("Cannot delete {}: {e}", short(path)),
        }
        self.show_in_tree(None);
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let wrap = self.wrap;
        let msg = match &self.job {
            Some(j) => format!("Searching files… {} of {}", j.done.load(Ordering::Relaxed), j.total.load(Ordering::Relaxed)),
            None if self.tabs[self.cur].stale => "Changed on disk by another program: F5 reads it again".into(),
            None => self.msg.clone(),
        };
        let t = &self.tabs[self.cur];
        let d = &t.doc;
        let line = d.line_of(t.cursor);
        let into = t.cursor - d.line_start(line);
        // Counting chars on a 100 MB line every frame is too slow; show the byte offset instead.
        let pos = if into < 1 << 16 {
            format!("Line {}, Column {}", line + 1, col_of(&d.read(d.line_start(line)..t.cursor), into) + 1)
        } else {
            format!("Line {}, Byte {}", line + 1, into + 1)
        };
        let sel = t.sel().len();
        let formattable = format::detect(d.path.as_deref(), &d.read(0..d.len().min(256))).is_some();
        let (mut toggle, mut fmt) = (false, false);
        ui.horizontal(|ui| {
            ui.label(RichText::new(pos).color(colors().dim));
            if sel > 0 {
                ui.label(RichText::new(format!("{sel} bytes selected")).color(colors().dim));
            }
            ui.label(RichText::new(msg).color(colors().caret));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mb = d.len() as f64 / 1e6;
                for s in [format!("{mb:.1} MB"), d.encoding.name().into(), if d.crlf { "CRLF" } else { "LF" }.into()] {
                    ui.label(RichText::new(s).color(colors().dim));
                }
                if formattable {
                    let b = egui::Button::new(RichText::new("{ } Format").color(colors().caret)).fill(colors().bg);
                    fmt = ui.add(b).on_hover_text("Spread JSON / XML over indented lines (Shift+Alt+F)").clicked();
                }
                let w = if wrap { "Wrap: on" } else { "Wrap: off" };
                if ui.add(egui::Label::new(RichText::new(w).color(colors().dim)).sense(Sense::click())).on_hover_text("Alt+Z").clicked() {
                    toggle = true;
                }
            });
        });
        self.wrap ^= toggle;
        if fmt {
            self.run(&ui.ctx().clone(), Cmd::Format);
        }
    }

    fn bar_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let (focus, mode, whole) = (std::mem::take(&mut self.focus_bar), self.mode, self.whole);
        let (mut submit, mut act, mut focused, mut changed) = (false, None, false, false);
        let Some(bar) = &mut self.bar else { return };
        // A text box; returns (Enter pressed, text changed, has focus).
        let field = |ui: &mut egui::Ui, text: &mut String, width: f32, focus: bool| {
            let r = ui.add(TextEdit::singleline(text).desired_width(width).font(egui::TextStyle::Monospace));
            if focus {
                r.request_focus();
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if enter {
                r.request_focus();
            }
            (enter, r.changed(), r.has_focus() || enter)
        };
        let modes = |ui: &mut egui::Ui, act: &mut Option<Cmd>| {
            for (m, _, icon, tip) in MODES {
                let on = mode == m;
                let b = egui::Button::new(RichText::new(icon).monospace().color(if on { colors().caret } else { colors().dim }))
                    .fill(if on { colors().sel } else { colors().bg_dark })
                    .min_size(vec2(34.0, 0.0));
                if ui.add(b).on_hover_text(tip).clicked() {
                    *act = Some(Cmd::Mode(m));
                }
            }
            let b = egui::Button::new(RichText::new("|w|").monospace().color(if whole { colors().caret } else { colors().dim }))
                .fill(if whole { colors().sel } else { colors().bg_dark })
                .min_size(vec2(34.0, 0.0));
            if ui.add(b).on_hover_text("Whole word: skip matches inside longer words (Alt+W)").clicked() {
                *act = Some(Cmd::WholeWord);
            }
        };
        let hint = |ui: &mut egui::Ui, s: &str| ui.label(RichText::new(s).color(colors().dim));
        match bar {
            Bar::Find(q) => {
                ui.horizontal(|ui| {
                    ui.add_sized([60.0, 18.0], egui::Label::new("Find"));
                    let (e, c, f) = field(ui, q, 400.0, focus);
                    (submit, changed, focused) = (e, c, f);
                    modes(ui, &mut act);
                    if ui.button("Find All").on_hover_text("Alt+Enter: list every matching line").clicked() {
                        act = Some(Cmd::FindAll);
                    }
                    ui.label(RichText::new(&self.found).color(colors().caret).strong());
                    hint(ui, "Enter / F3: next   Esc: close");
                });
                if let Some(with) = &mut self.replace {
                    ui.horizontal(|ui| {
                        ui.add_sized([60.0, 18.0], egui::Label::new("Replace"));
                        let (e, _, f) = field(ui, with, 400.0, false);
                        focused |= f;
                        if ui.button("Replace").clicked() || e {
                            act = Some(Cmd::ReplaceOne);
                        }
                        if ui.button("Replace All").clicked() {
                            act = Some(Cmd::ReplaceAll);
                        }
                    });
                }
            }
            Bar::Goto(n) => {
                ui.horizontal(|ui| {
                    ui.label("Go to line");
                    (submit, _, focused) = field(ui, n, 120.0, focus);
                });
            }
            Bar::Files { q, dir } => {
                ui.horizontal(|ui| {
                    ui.label("Find in files");
                    let (e, _, f) = field(ui, q, 300.0, focus);
                    modes(ui, &mut act);
                    ui.label("in folder");
                    let (e2, _, f2) = field(ui, dir, 320.0, false);
                    if ui.button("…").on_hover_text("Pick a folder").clicked()
                        && let Some(d) = FileDialog::new().set_directory(&*dir).pick_folder()
                    {
                        *dir = d.display().to_string();
                    }
                    submit = e || e2 || ui.button("Search").clicked();
                    focused = f || f2;
                    hint(ui, "Searches every text file in the folder and its subfolders");
                });
            }
        }
        self.bar_focused |= focused;
        if changed {
            self.found.clear();
        }
        if let Some(c) = act {
            self.run(&ctx, c);
        }
        if !submit {
            return;
        }
        match &self.bar {
            Some(Bar::Find(q)) => {
                let q = q.clone();
                self.find_next(&q, false);
            }
            Some(Bar::Goto(n)) => {
                if let Ok(n) = n.trim().parse::<usize>() {
                    let t = self.tab();
                    let line = n.clamp(1, t.doc.line_count()) - 1;
                    t.set(t.doc.line_start(line), false);
                    self.reveal = true;
                }
                self.bar = None;
            }
            Some(Bar::Files { .. }) => self.run(&ctx, Cmd::SearchFiles),
            None => {}
        }
    }

    /// `active` is false for the other half of a split view. True if a mouse press landed in the text.
    fn editor(&mut self, ui: &mut egui::Ui, keys: bool, active: bool) -> bool {
        let ctx = ui.ctx().clone();
        let font = FontId::monospace(self.settings.font_size);
        let (rh, cw) = ctx.fonts_mut(|f| (f.row_height(&font), f.glyph_width(&font, 'M')));
        let full = ui.available_rect_before_wrap();
        let wrap = self.wrap;
        let reveal = active && std::mem::take(&mut self.reveal);
        let t = &mut self.tabs[self.cur];

        let digits = t.doc.line_count().to_string().len().max(3);
        let gutter = (digits + 3) as f32 * cw;
        let sb_w = 14.0;
        let mut text = Rect::from_min_max(full.min + vec2(gutter, 0.0), full.max - vec2(sb_w, 0.0));
        let track = Rect::from_min_max(pos2(text.right(), full.top()), full.max);
        let cols = ((text.width() / cw) as usize).max(1);
        // A horizontal scrollbar when wrap is off and a visible row was wider than the view last frame.
        let hbar_on = !wrap && t.width > cols;
        if hbar_on {
            text.max.y -= 12.0;
        }
        let htrack = Rect::from_min_max(pos2(text.left(), text.bottom()), pos2(text.right(), full.bottom()));
        let rows = ((text.height() / rh) as usize).max(1);
        let w = if wrap { cols.max(16) } else { NO_WRAP };
        if wrap {
            t.hcol = 0;
        }
        t.cursor = t.cursor.min(t.doc.len());
        t.anchor = t.anchor.min(t.doc.len());
        t.top = t.doc.row_start(t.doc.row_of(t.top.min(t.doc.len()), w), w);

        let mut moved = reveal;
        if keys {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab)) {
                t.insert(b"\t");
                moved = true;
            }
            let m = ctx.input(|i| i.modifiers);
            for e in ctx.input(|i| i.events.clone()) {
                match e {
                    // Ctrl+Tab and Alt+key also arrive as text; AltGr (Ctrl+Alt) is real typing.
                    Event::Text(s) if s.chars().all(char::is_control) || (m.alt && !m.ctrl) => continue,
                    Event::Text(s) => t.insert(s.as_bytes()),
                    Event::Paste(s) => {
                        let s = s.replace("\r\n", "\n");
                        t.insert(if t.doc.crlf { s.replace('\n', "\r\n") } else { s }.as_bytes());
                    }
                    Event::Copy | Event::Cut => {
                        let s = t.sel();
                        if !s.is_empty() {
                            ctx.copy_text(lossy(&t.doc.read(s)));
                            if matches!(e, Event::Cut) {
                                t.insert(b"");
                            }
                        }
                    }
                    Event::Key { key, pressed: true, modifiers, .. } => {
                        if !t.on_key(key, modifiers, w, rows) {
                            continue;
                        }
                    }
                    _ => continue,
                }
                moved = true;
            }
        }

        let area = ui.interact(Rect::from_min_max(full.min, text.max), ui.scope_id().with("text"), Sense::click_and_drag());
        let bar = ui.interact(track, ui.scope_id().with("scroll"), Sense::click_and_drag());
        let mut zoomed = false;
        // After a key press egui can lose the pointer until it moves; the wheel should still scroll then.
        if ctx.pointer_latest_pos().map_or(active, |p| full.contains(p)) {
            for e in ctx.input(|i| i.events.clone()) {
                let Event::MouseWheel { unit, delta, modifiers, .. } = e else { continue };
                // One notch = 3 lines, applied at once like Windows does; egui's default is ~2.4, animated.
                let d = match unit {
                    MouseWheelUnit::Line => delta * vec2(6.0, 3.0),
                    MouseWheelUnit::Point => delta / vec2(cw, rh),
                    MouseWheelUnit::Page => delta * rows as f32,
                };
                if modifiers.command {
                    // One notch = one font size, within the range of the Settings slider.
                    self.settings.font_size = (self.settings.font_size + d.y / 3.0).clamp(10.0, 28.0);
                    zoomed = true;
                    continue;
                }
                t.wheel += if modifiers.shift { vec2(d.y, d.x) } else { d };
            }
            let n = t.wheel.y.trunc();
            t.wheel.y -= n;
            t.top = t.doc.row_start(t.walk(t.doc.row_of(t.top, w), n.abs() as usize, n < 0.0, w), w);
            let h = t.wheel.x.trunc();
            t.wheel.x -= h;
            if !wrap {
                t.hcol = t.hcol.saturating_add_signed(-(h as isize));
            }
        }

        let (pressed, down, shift) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.modifiers.shift));
        if !down {
            self.drag = None;
        }
        let took = pressed && area.hovered();
        // Follow the raw pointer from the press on: egui's drag only starts after a few pixels, which made selection jump.
        if let Some(p) = ctx.pointer_latest_pos()
            && ((active && self.drag.is_some()) || took)
        {
            if !text.contains(p) {
                // Past an edge: scroll at a speed set by the distance, the same at any frame rate.
                let dt = ctx.input(|i| i.stable_dt).min(0.1);
                let speed = |d: f32| if d > 0.0 { dt * (6.0 + d / 4.0) } else { 0.0 };
                t.wheel.y += speed(text.top() - p.y) - speed(p.y - text.bottom());
                let n = t.wheel.y.trunc();
                t.wheel.y -= n;
                t.top = t.doc.row_start(t.walk(t.doc.row_of(t.top, w), n.abs() as usize, n < 0.0, w), w);
                if !wrap && self.drag == Some(Drag::Text) {
                    t.wheel.x += 4.0 * (speed(text.left() - p.x) - speed(p.x - text.right()));
                    let h = t.wheel.x.trunc();
                    t.wheel.x -= h;
                    t.hcol = t.hcol.saturating_add_signed(-(h as isize));
                }
                ctx.request_repaint();
            }
            let n = ((p.y - text.top()) / rh).clamp(0.0, (rows - 1) as f32) as usize;
            let row = t.walk(t.doc.row_of(t.top, w), n, true, w);
            if pressed {
                self.drag = Some(if p.x < text.left() { Drag::Lines(row.line) } else { Drag::Text });
                ui.memory_mut(|m| m.request_focus(area.id));
            }
            match self.drag {
                Some(Drag::Lines(first)) => {
                    // Lines from the pressed one to the one under the pointer, caret on the pointer's side, no trailing break.
                    (t.anchor, t.cursor) = if row.line >= first {
                        (t.doc.line_start(first), t.doc.line_end(row.line))
                    } else {
                        (t.doc.line_end(first), t.doc.line_start(row.line))
                    };
                }
                Some(Drag::Text) => {
                    let col = ((p.x - text.left() - 2.0) / cw).round().max(0.0) as usize + t.hcol;
                    t.set(t.pos_at(row, col, w), !pressed || shift);
                }
                None => {}
            }
            t.want_col = None;
        }
        if area.double_clicked() && ctx.pointer_latest_pos().is_some_and(|p| p.x >= text.left()) {
            let line = t.doc.line_of(t.cursor);
            if let Ok(i) = t.jumps.binary_search_by_key(&line, |j| j.0) {
                self.jump = Some(t.jumps[i].1.clone());
            } else {
                let r = t.word_at(t.cursor);
                (t.anchor, t.cursor) = (r.start, r.end);
            }
        }

        let est_rows = t.doc.line_count().max(t.doc.len() / w).max(1);
        let thumb_h = (track.height() * rows as f32 / est_rows as f32).clamp(24.0, track.height());
        let span = (track.height() - thumb_h).max(1.0);
        if bar.is_pointer_button_down_on()
            && let Some(p) = ctx.pointer_interact_pos()
        {
            // Keep the grabbed spot of the thumb under the pointer; a click on the bare track centers the thumb there.
            let grab = *self.grab.get_or_insert_with(|| {
                let y0 = track.top() + t.top as f32 / t.doc.len().max(1) as f32 * span;
                if (y0..=y0 + thumb_h).contains(&p.y) { p.y - y0 } else { thumb_h / 2.0 }
            });
            let f = f64::from(((p.y - track.top() - grab) / span).clamp(0.0, 1.0));
            t.top = t.doc.row_start(t.doc.row_of((f * t.doc.len() as f64) as usize, w), w);
        } else if !down {
            self.grab = None;
        }
        let max_h = t.width.saturating_sub(cols);
        let thumb_w = (htrack.width() * cols as f32 / t.width.max(1) as f32).clamp(24.0, htrack.width());
        let hspan = (htrack.width() - thumb_w).max(1.0);
        let hbar = hbar_on.then(|| ui.interact(htrack, ui.scope_id().with("hscroll"), Sense::click_and_drag()));
        if let Some(h) = &hbar
            && h.is_pointer_button_down_on()
            && let Some(p) = ctx.pointer_interact_pos()
        {
            let grab = *self.hgrab.get_or_insert_with(|| {
                let x0 = htrack.left() + t.hcol.min(max_h) as f32 / max_h.max(1) as f32 * hspan;
                if (x0..=x0 + thumb_w).contains(&p.x) { p.x - x0 } else { thumb_w / 2.0 }
            });
            t.hcol = (((p.x - htrack.left() - grab) / hspan).clamp(0.0, 1.0) * max_h as f32).round() as usize;
        } else if !down {
            self.hgrab = None;
        }
        if moved {
            t.reveal(w, rows, cols);
        }

        let painter = ui.painter_at(full);
        painter.rect_filled(full, 0.0, colors().bg);
        let tp = ui.painter_at(text);
        let x = |c: usize| text.left() + 2.0 + (c as f32 - t.hcol as f32) * cw;
        let d = &t.doc;
        let sel = t.sel();
        let cur_row = d.row_of(t.cursor, w);
        let pattern = t.hl.clone().or_else(|| match &self.bar {
            Some(Bar::Find(q)) if !q.is_empty() => Some((q.clone(), How { mode: self.mode, whole: self.whole })),
            _ => None,
        });
        let hits = pattern.map(|(q, mode)| visible_hits(d, t.walk(d.row_of(t.top, w), rows, true, w), d.row_of(t.top, w), w, &q, mode)).unwrap_or_default();
        let mut hi = 0;
        let top_row = d.row_of(t.top, w);
        let marks = syntax::for_path(d.path.as_deref()).map(|l| visible_marks(d, l, top_row, rows, w, &mut t.lex)).unwrap_or_default();
        let mut mi = 0;
        let mut row = Some(top_row);
        let mut widest = 0;
        for i in 0..=rows {
            let Some(r) = row else { break };
            let y = text.top() + i as f32 * rh;
            let (rs, re) = (d.row_start(r, w), d.row_end(r, w));
            let buf = d.read(rs..re);
            if r.k == 0 {
                let c = if r.line == cur_row.line { colors().fg } else { colors().dim };
                painter.text(pos2(text.left() - cw, y), Align2::RIGHT_TOP, (r.line + 1).to_string(), font.clone(), c);
            }
            while hits.get(hi).is_some_and(|h| h.end <= rs) {
                hi += 1;
            }
            for h in hits[hi..].iter().take_while(|h| h.start < re) {
                let c0 = col_of(&buf, h.start.max(rs) - rs);
                let c1 = col_of(&buf, h.end.min(re) - rs);
                let rect = Rect::from_x_y_ranges(x(c0)..=x(c1), y..=y + rh);
                tp.rect_filled(rect, 2.0, colors().hit());
                tp.rect_stroke(rect, 2.0, Stroke::new(1.0, colors().caret), egui::StrokeKind::Inside);
            }
            let line_end = re == d.line_end(r.line);
            if sel.start <= re && sel.end > rs && !(sel.start == re && !line_end) {
                let c0 = col_of(&buf, sel.start.max(rs) - rs);
                let c1 = col_of(&buf, sel.end.min(re) - rs) + usize::from(sel.end > re && line_end);
                tp.rect_filled(Rect::from_x_y_ranges(x(c0)..=x(c1), y..=y + rh), 0.0, colors().sel);
            }
            let mut job = LayoutJob::default();
            let (mut seg, mut seg_kind) = (String::new(), Kind::Text);
            // Column where the batched ASCII run being built starts.
            let mut run_col = t.hcol;
            let flush = |job: &mut LayoutJob, seg: &mut String, k: Kind| {
                job.append(seg, 0.0, TextFormat::simple(font.clone(), color(k)));
                seg.clear();
            };
            let mut col = 0;
            each_cluster(&buf, |rel, g| {
                let n = cluster_cols(g, col);
                if col + n > t.hcol && col <= t.hcol + cols {
                    let p = rs + rel;
                    while marks.get(mi + 1).is_some_and(|m| m.0 <= p) {
                        mi += 1;
                    }
                    let k = marks.get(mi).filter(|m| m.0 <= p).map_or(Kind::Text, |m| m.1);
                    if !g.is_ascii() {
                        // Fallback fonts have their own widths: draw each grapheme whole (so emoji sequences join) at its column.
                        flush(&mut job, &mut seg, seg_kind);
                        if !job.text.is_empty() {
                            tp.galley(pos2(x(run_col), y), tp.layout_job(std::mem::take(&mut job)), colors().fg);
                        }
                        let g = if is_control(g) { "·" } else { g };
                        tp.text(pos2(x(col) + n as f32 * cw / 2.0, y), Align2::CENTER_TOP, g, font.clone(), color(k));
                        run_col = col + n;
                        col += n;
                        return;
                    }
                    if seg.is_empty() && job.text.is_empty() {
                        run_col = col.max(t.hcol);
                    }
                    if k != seg_kind && !seg.is_empty() {
                        flush(&mut job, &mut seg, seg_kind);
                    }
                    seg_kind = k;
                    match g {
                        "\t" => (col.max(t.hcol)..col + n).for_each(|_| seg.push(' ')),
                        g if is_control(g) => seg.push('·'),
                        g => seg.push_str(g),
                    }
                }
                col += n;
            });
            flush(&mut job, &mut seg, seg_kind);
            tp.galley(pos2(x(run_col), y), tp.layout_job(job), colors().fg);
            // +1 leaves room for the caret after the last char.
            widest = widest.max(col + 1);
            if r == cur_row {
                let cx = x(col_of(&buf, t.cursor - rs));
                tp.line_segment([pos2(cx, y), pos2(cx, y + rh)], Stroke::new(2.0, if active { colors().caret } else { colors().dim }));
            }
            row = d.next_row(r, w);
        }

        let f = if d.len() == 0 { 0.0 } else { t.top as f32 / d.len() as f32 };
        let thumb = Rect::from_x_y_ranges(track.x_range().shrink(3.0), {
            let y0 = track.top() + f * span;
            y0..=y0 + thumb_h
        });
        let c = if bar.hovered() || bar.dragged() { colors().dim } else { colors().sel };
        painter.rect_filled(thumb, 4.0, c);
        if let Some(h) = hbar {
            let x0 = htrack.left() + t.hcol.min(max_h) as f32 / max_h.max(1) as f32 * hspan;
            let thumb = Rect::from_x_y_ranges(x0..=x0 + thumb_w, htrack.y_range().shrink(3.0));
            painter.rect_filled(thumb, 4.0, if h.hovered() || h.dragged() { colors().dim } else { colors().sel });
        }
        t.width = widest;
        if zoomed {
            ctx.request_repaint();
            if let Err(e) = self.settings.save() {
                self.msg = format!("Settings not saved: {e}");
            }
        }
        took
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        theme::apply(&ctx, theme::pick(self.settings.theme, ctx.system_theme()));
        self.handle_close(&ctx);
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        dropped.into_iter().for_each(|f| self.open_user(f));
        if let Some(list) = self.inbox.as_ref().and_then(|rx| rx.try_recv().ok()) {
            list.into_iter().for_each(|f| self.open(f));
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
        if self.last_tick.elapsed() >= TICK {
            self.last_tick = Instant::now();
            self.ticks += 1;
            self.check_disk();
            if let Some(t) = &mut self.folder {
                t.refresh();
            }
            if self.ticks.is_multiple_of(KEEP_EVERY) {
                self.keep_unsaved();
            }
        }
        ctx.request_repaint_after(TICK);

        // The editor takes keys unless the find/goto box had focus last frame.
        let keys = !self.bar_focused && self.pending_big.is_empty();
        if keys {
            ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
        self.bar_focused = false;
        self.shortcuts(&ctx);

        let title = format!("{}{} - XL", self.tab().name(), if self.tab().doc.dirty { " ●" } else { "" });
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        let menu = egui::Panel::top("menu")
            .frame(egui::Frame::new().fill(colors().bg_dark).inner_margin(egui::Margin::symmetric(6, 2)))
            .show(ui, |ui| self.menu_bar(ui))
            .inner;
        if let Some(cmd) = menu {
            self.run(&ctx, cmd);
        }
        egui::Panel::bottom("status")
            .frame(egui::Frame::new().fill(colors().bg_dark).inner_margin(egui::Margin::symmetric(10, 4)))
            .show(ui, |ui| self.status_bar(ui));
        // After the status bar and before the tabs, so the panel runs from the menu down to the status bar.
        if self.folder.is_some() && self.folder_hidden {
            // Folded away: a narrow strip with the button that brings the panel back.
            egui::Panel::left("folder-strip").resizable(false).size_range(22.0..=22.0).frame(egui::Frame::new().fill(colors().bg_dark).inner_margin(2)).show(ui, |ui| {
                let b = egui::Button::new(RichText::new("»").color(colors().fg)).frame(false);
                if ui.add(b).on_hover_text("Show the folder panel (Ctrl+B)").clicked() {
                    self.folder_hidden = false;
                }
            });
        } else if self.folder.is_some() {
            egui::Panel::left("folder")
                .resizable(true)
                .default_size(240.0)
                .size_range(120.0..=600.0)
                .frame(egui::Frame::new().fill(colors().bg_dark).inner_margin(egui::Margin::symmetric(6, 4)))
                .show(ui, |ui| self.folder_ui(ui));
        }
        egui::Panel::top("tabs").frame(egui::Frame::new().fill(colors().bg_dark)).show(ui, |ui| self.tab_bar(ui));
        if self.bar.is_some() {
            egui::Panel::bottom("bar")
                .frame(egui::Frame::new().fill(colors().bg_dark).inner_margin(egui::Margin::symmetric(10, 6)))
                .show(ui, |ui| self.bar_ui(ui));
        }
        let id = self.tabs[self.cur].id;
        // A click on the tab of the other half makes that half the active one.
        if self.split == Some(id) {
            self.split = Some(self.shown);
            self.right = !self.right;
        }
        self.shown = id;
        // The split ends when the tab of the other half is closed.
        let other = self.split.and_then(|id| self.tabs.iter().position(|t| t.id == id));
        self.split = other.map(|o| self.tabs[o].id);
        match other {
            None => _ = egui::CentralPanel::no_frame().show(ui, |ui| self.pane(ui, self.cur, keys, true)),
            Some(o) => {
                let (l, r) = if self.right { (o, self.cur) } else { (self.cur, o) };
                let width = ui.available_width();
                let mut act = self.cur;
                let half = egui::Panel::right("split").resizable(true).default_size(width / 2.0).size_range(120.0..=(width - 120.0).max(120.0));
                if half.frame(egui::Frame::new()).show(ui, |ui| self.pane(ui, r, keys, r == act)).inner {
                    act = r;
                }
                if egui::CentralPanel::no_frame().show(ui, |ui| self.pane(ui, l, keys, l == act)).inner {
                    act = l;
                }
                (self.cur, self.right) = (act, act == r);
                self.split = Some(self.tabs[if act == r { l } else { r }].id);
                self.shown = self.tabs[act].id;
            }
        }
        self.big_file_dialog(&ctx);
        if let Some(j) = self.jump.take() {
            self.jump_to(j);
            ctx.request_repaint();
        }
        if let Some(job) = &self.job {
            match job.rx.try_recv() {
                Ok(r) => {
                    let hl = job.hl.clone();
                    self.job = None;
                    self.open_results(r, hl);
                }
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(100)),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.job = None;
                    self.msg = "Find in Files stopped with an error".into();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_line_stays_on_the_line_and_repeats_onto_the_next() {
        let mut t = Tab::new(Doc::from_bytes(b"ab\ncd\n\nef"));
        t.set(4, false);
        let mut steps = Vec::new();
        for _ in 0..4 {
            t.select_lines();
            steps.push((t.anchor, t.cursor));
        }
        assert_eq!(steps, vec![(3, 5), (3, 6), (3, 9), (3, 9)]);
    }

    #[test]
    fn emoji_sequences_and_accents_are_one_unit_for_columns_and_the_caret() {
        // 👍🏽 = thumb + skin tone, 👨‍👩‍👧 = three faces joined, 🇯🇵 = two flag letters, é = e + combining accent.
        for (g, cols) in [("👍🏽", 2), ("👨\u{200d}👩\u{200d}👧", 2), ("🇯🇵", 2), ("e\u{301}", 1), ("❤\u{fe0f}", 2), ("🦀", 2)] {
            let s = format!("a{g}b");
            let b = s.as_bytes();
            assert_eq!(col_of(b, 1 + g.len()), 1 + cols, "{g:?}");
            assert_eq!(rel_at_col(b, 1 + cols), 1 + g.len(), "{g:?}: no caret spot inside it");
            let mut t = Tab::new(Doc::from_bytes(b));
            t.set(1, false);
            assert_eq!(t.next_cluster(1), 1 + g.len(), "{g:?}");
            assert_eq!(t.prev_cluster(1 + g.len()), 1, "{g:?}");
        }
    }

    #[test]
    fn wide_chars_take_two_columns_and_clicks_snap_to_the_nearest_side() {
        let s = "aあb".as_bytes();
        assert_eq!(col_of(s, 4), 3, "b sits after a (1) and あ (2)");
        assert_eq!(rel_at_col(s, 1), 1, "left half of あ → before it");
        assert_eq!(rel_at_col(s, 2), 4, "right half of あ → after it");
        assert_eq!(rel_at_col(s, 3), 4);
        assert_eq!(col_of("\tあ".as_bytes(), 4), 6);
    }
}
