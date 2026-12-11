# Changelog

All notable changes to XL are listed here, newest first.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed
- README and project page now explain why to use XL, what speed and memory to expect, and what XL does not do.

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

[Unreleased]: ../../compare/v0.2.0...HEAD
[0.2.0]: ../../compare/v0.1.0...v0.2.0
[0.1.0]: ../../releases/tag/v0.1.0
