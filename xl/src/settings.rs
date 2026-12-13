//! User settings, kept as `key=value` lines in %APPDATA%\XL\settings.ini.

use std::path::PathBuf;
use std::{fs, io};

use crate::search::Mode;
use crate::theme::THEMES;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Open each file in its own window instead of a tab of the running one.
    pub windows: bool,
    pub wrap: bool,
    pub font_size: f32,
    pub tab_width: usize,
    pub mode: Mode,
    /// Opening a file that is already open switches to its tab instead of opening it again.
    pub reuse_tab: bool,
    /// Reopen the tabs that were open when XL closed.
    pub remember_tabs: bool,
    /// Ask before opening files over 1 GB.
    pub warn_big: bool,
    /// Index into THEMES; None follows the Windows light/dark setting.
    pub theme: Option<usize>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { windows: false, wrap: false, font_size: 14.0, tab_width: 4, mode: Mode::Contains, reuse_tab: true, remember_tabs: true, warn_big: true, theme: None }
    }
}

/// %APPDATA%\XL, where settings and the running-instance note live.
pub fn dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("XL"))
}

fn mode_key(m: Mode) -> &'static str {
    match m {
        Mode::Exact => "exact",
        Mode::Contains => "contains",
        Mode::Similar => "similar",
    }
}

impl Settings {
    /// Reads the settings file; anything missing or unreadable keeps its default.
    pub fn load() -> Self {
        dir().and_then(|d| fs::read_to_string(d.join("settings.ini")).ok()).map_or_else(Settings::default, |t| Self::parse(&t))
    }

    pub fn save(&self) -> io::Result<()> {
        let d = dir().ok_or_else(|| io::Error::other("APPDATA is not set"))?;
        fs::create_dir_all(&d)?;
        fs::write(d.join("settings.ini"), self.to_text())
    }

    fn parse(text: &str) -> Self {
        let mut s = Settings::default();
        for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
            let v = v.trim();
            match k.trim() {
                "open_in" => s.windows = v == "windows",
                "wrap" => s.wrap = v == "true",
                "reuse_open_tab" => s.reuse_tab = v != "false",
                "remember_tabs" => s.remember_tabs = v != "false",
                "warn_large_files" => s.warn_big = v != "false",
                "font_size" => s.font_size = v.parse::<f32>().ok().filter(|f| (8.0..=40.0).contains(f)).unwrap_or(s.font_size),
                "tab_width" => s.tab_width = v.parse().ok().filter(|w| (1..=16).contains(w)).unwrap_or(s.tab_width),
                "theme" => s.theme = THEMES.iter().position(|t| t.key == v),
                "search_mode" => {
                    s.mode = [Mode::Exact, Mode::Contains, Mode::Similar].into_iter().find(|&m| mode_key(m) == v).unwrap_or(s.mode);
                }
                _ => {}
            }
        }
        s
    }

    fn to_text(&self) -> String {
        format!(
            "open_in={}\nwrap={}\nfont_size={}\ntab_width={}\nsearch_mode={}\nreuse_open_tab={}\nremember_tabs={}\nwarn_large_files={}\ntheme={}\n",
            if self.windows { "windows" } else { "tabs" },
            self.wrap,
            self.font_size,
            self.tab_width,
            mode_key(self.mode),
            self.reuse_tab,
            self.remember_tabs,
            self.warn_big,
            self.theme.map_or("system", |i| THEMES[i].key)
        )
    }
}

/// The File menu lists this many recently opened files.
const RECENT: usize = 12;

/// Recently opened files, newest first, one path per line in %APPDATA%\XL\recent.
pub fn load_recent() -> Vec<PathBuf> {
    let text = dir().and_then(|d| fs::read_to_string(d.join("recent")).ok()).unwrap_or_default();
    text.lines().filter(|l| !l.is_empty()).take(RECENT).map(PathBuf::from).collect()
}

/// Puts `path` first in `list`, drops the oldest past the limit, and saves the list.
pub fn add_recent(list: &mut Vec<PathBuf>, path: &std::path::Path) -> io::Result<()> {
    list.retain(|p| p != path);
    list.insert(0, path.to_path_buf());
    list.truncate(RECENT);
    let d = dir().ok_or_else(|| io::Error::other("APPDATA is not set"))?;
    fs::create_dir_all(&d)?;
    fs::write(d.join("recent"), list.iter().map(|p| format!("{}\n", p.display())).collect::<String>())
}

/// One remembered tab.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionTab {
    pub path: PathBuf,
    pub cursor: usize,
    pub top: usize,
}

/// The remembered tabs and which one was active, as `cursor<TAB>top<TAB>path` lines after `active=N`.
pub fn save_session(tabs: &[SessionTab], active: usize) -> io::Result<()> {
    let d = dir().ok_or_else(|| io::Error::other("APPDATA is not set"))?;
    fs::create_dir_all(&d)?;
    fs::write(d.join("session"), session_text(tabs, active))
}

pub fn load_session() -> (Vec<SessionTab>, usize) {
    dir().and_then(|d| fs::read_to_string(d.join("session")).ok()).map_or((Vec::new(), 0), |t| parse_session(&t))
}

fn session_text(tabs: &[SessionTab], active: usize) -> String {
    let mut out = format!("active={active}\n");
    for t in tabs {
        out += &format!("{}\t{}\t{}\n", t.cursor, t.top, t.path.display());
    }
    out
}

fn parse_session(text: &str) -> (Vec<SessionTab>, usize) {
    let mut lines = text.lines();
    let active = lines.next().and_then(|l| l.strip_prefix("active=")).and_then(|n| n.parse().ok()).unwrap_or(0);
    let tabs = lines
        .filter_map(|l| {
            let mut parts = l.splitn(3, '\t');
            let (cursor, top, path) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?);
            Some(SessionTab { path: PathBuf::from(path), cursor, top })
        })
        .collect();
    (tabs, active)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_round_trips_and_skips_broken_lines() {
        let tabs = vec![
            SessionTab { path: PathBuf::from("C:\\a b\\x.txt"), cursor: 5, top: 0 },
            SessionTab { path: PathBuf::from("D:\\y.json"), cursor: 0, top: 4096 },
        ];
        assert_eq!(parse_session(&session_text(&tabs, 1)), (tabs.clone(), 1));
        assert_eq!(parse_session("active=x\nbroken\n3\t4\tC:\\z").0, vec![SessionTab { path: PathBuf::from("C:\\z"), cursor: 3, top: 4 }]);
    }

    #[test]
    fn settings_round_trip_and_bad_values_keep_defaults() {
        let s = Settings { windows: true, wrap: true, font_size: 17.5, tab_width: 2, mode: Mode::Similar, reuse_tab: false, remember_tabs: false, warn_big: false, theme: Some(3) };
        assert_eq!(Settings::parse(&s.to_text()), s);
        let bad = Settings::parse("font_size=999\ntab_width=x\nsearch_mode=fuzzy\nnoise\nopen_in=tabs\ntheme=neon");
        assert_eq!(bad, Settings::default());
    }
}
