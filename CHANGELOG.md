# Changelog

All notable changes to XL are listed here, newest first.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.5.0] - 2026-12-13

### Added
- Split view: right-click a tab and pick Show in Other Half to see two tabs side by side. Each half scrolls on its own. A click in a half makes it the active one: typing, find and save act there. The line between the halves can be dragged, and Close Split View in the same menu ends it.

## [0.4.1] - 2026-12-13

### Changed
- The folder panel lists every file, not only text files. Files XL cannot open are greyed out: a click does not open them, but the right-click menu can rename, cut, copy, paste and delete them.

## [0.4.0] - 2026-12-13

### Added
- Folder panel: File → Open Folder (Ctrl+Shift+O), or a folder dropped on the window, shows the folder as a tree at the left. A click opens a file or opens and closes a subfolder. Only subfolders and text files are listed. The tree follows changes made by other programs within two seconds. A right-click anywhere in the panel offers New File, New Folder, Rename, Cut, Copy, Paste and Delete. Delete asks first and moves to the Recycle Bin. Open tabs follow a file or folder that is renamed or moved; if a file in a folder has unsaved changes, XL asks whether to save before the folder is renamed or moved. The « button, or Ctrl+B, folds the panel away.

## [0.3.0] - 2026-12-13

### Added
- Crash recovery: unsaved changes are copied to disk every 10 seconds. If XL or the PC stops without warning, the next start brings them back.
- XL notices when another program changes an open file. Files up to 64 MB with no unsaved changes show the new text by themselves; for others the status bar says so, and F5 (File → Read Again from Disk) reads the file again. Saving over a file that changed asks first.
- Whole-word search: the `|w|` button in the find bar, or Alt+W, skips matches inside longer words. It also works for Find All, Find in Files and Replace.
- File → Open Recent lists the last 12 files.
- Ctrl + mouse wheel changes the font size.
- More encodings: files that are neither UTF-8 nor UTF-16 open as windows-1252 and are saved back the same way. File → Reopen with Encoding and Save with Encoding offer windows-1250 to 1258, Shift_JIS, EUC-JP, GBK, Big5 and EUC-KR. A save that would lose characters is refused and leaves the file alone.

### Changed
- Typing in very large files no longer slows down with the number of lines: on a 1 GB file with 38 million lines a key press took 6 ms and now takes about 0.01 ms. The first key press at a new place far away takes about 30 ms once.
- README and project page now explain why to use XL, what speed and memory to expect, and what XL does not do.

### Fixed
- Alt+Z no longer types a "z" into the find box.

## [0.2.0] - 2026-12-10

### Added
- Themes: Dark, Midnight, Light and Sepia. By default XL matches the Windows light or dark setting and switches when it changes. Pick a theme in Settings.

## [0.1.0] - 2026-12-10

First public release.

### Added
- Opens huge files instantly: the file is read straight from disk, not loaded into memory. Tested with a 1 GB, 38-million-line file and 100 MB single-line JSON.
- Very long lines are split into rows, so one-line files stay fast to draw and scroll.
- Warning with time, memory and disk estimates before opening files over 1 GB, with "Don't show this again" and a setting.
- Tabs, menu bar (File, Edit, Selection, Find), status bar, dark theme and app icon.
- Undo and redo; typing is grouped into one undo step.
- Syntax colors for Rust, C-family, JavaScript/TypeScript, Go, Python, shell, PowerShell, batch, JSON, YAML/TOML/INI, SQL, HTML/XML, CSS and Lua, correct even deep inside 100 MB lines.
- Find with Exact, Contains and Similar modes and a "4 of 36" match counter; matches highlighted on screen.
- Find All and Find in Files, with results tabs that jump to the line on double-click.
- Replace and Replace All (one undo step, fast on huge files).
- Format JSON and XML/HTML into indented lines.
- Emoji (skin tones, joined emoji), accents and wide CJK characters line up and select correctly.
- Line number click and Ctrl+L select whole lines; mouse drag selection with edge auto-scroll.
- Word wrap, vertical and horizontal scrollbars, mouse wheel 3 lines per notch.
- Settings tab: open as tabs or windows, switch to an already open file, remember open tabs, large-file warning, word wrap, font size, tab width, search mode.
- Close All Files.
- Reads UTF-8, UTF-8 with BOM and UTF-16, LF and CRLF, and saves them back the same way. Saving writes a temporary copy first, so a failed save never damages the file.
- Installer for the current user: Start menu shortcut, "Open with XL" on right-click, "Open with" entries for common text types, uninstall from Windows Settings.

[Unreleased]: ../../compare/v0.5.0...HEAD
[0.5.0]: ../../compare/v0.4.1...v0.5.0
[0.4.1]: ../../compare/v0.4.0...v0.4.1
[0.4.0]: ../../compare/v0.3.0...v0.4.0
[0.3.0]: ../../compare/v0.2.0...v0.3.0
[0.2.0]: ../../compare/v0.1.0...v0.2.0
[0.1.0]: ../../releases/tag/v0.1.0
