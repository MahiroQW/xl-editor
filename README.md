<p align="center"><img src="docs/img/icon.png" width="96" alt="XL icon"></p>

<h1 align="center">XL</h1>

<p align="center">A small Windows text editor for files that are too big for your other editor.</p>

<p align="center"><a href="../../releases/latest/download/XL-Setup.exe"><b>Download XL-Setup.exe</b></a> (8 MB) · <a href="CHANGELOG.md">Changelog</a> · <a href="LICENSE.md">License</a></p>

![XL showing Rust code with syntax colors](docs/img/code.png)

## Why use it

Most editors load the whole file into memory before they show anything. With a multi-gigabyte log or a 100 MB JSON on one line, they take minutes, freeze, or refuse. XL leaves the text on disk and reads only the part on screen, so the size of the file hardly matters.

Use XL when you need to:

- **Look inside a huge file**: a server log, a database dump, a CSV export.
- **Read minified JSON or XML**: one very long line scrolls smoothly, and one command turns it into indented lines.
- **Search a huge file**: count the matches of a word, or list every matching line and jump to it.
- **Change a huge file**: type, paste, Replace All, undo, then save.
- **Open small files quickly too**: XL starts at once and has nothing to set up.

## What to expect

Measured on a 1 GB file with 38 million lines:

| Action | Time |
|---|---|
| Open | 0.2 to 0.7 s (about 2 s the first time, from a fast SSD) |
| Count every match of a word | 0.1 s |
| List every line with a word (Find All) | 0.4 s |
| Save | 1.2 s |

Memory use for that file is about 300 MB: 8 bytes for each line, and none for the text itself. Before opening a file over 1 GB, XL shows its own estimate of time, memory and disk space for that file.

## What it does

- **Editing**: tabs, undo and redo, word wrap, line numbers, Go to Line, a recent files list, zoom with Ctrl + mouse wheel, four themes (Dark, Midnight, Light, Sepia) that follow the Windows light or dark setting by default.
- **Split view**: right-click a tab and pick Show in Other Half to see two tabs side by side. Each half scrolls on its own. A click in a half makes it the active one: typing, find and save act there. The line between the halves can be dragged, and Close Split View in the same menu ends it.
- **Folder panel**: File → Open Folder shows a folder as a tree at the left, with its subfolders and files. A click opens a text file; other files are greyed out and cannot be opened, but can be renamed, moved, copied and deleted; a right-click offers new file, new folder, rename, cut, copy, paste and delete (to the Recycle Bin). The tree follows changes made by other programs, and Ctrl+B folds the panel away.
- **Find**: three modes (Exact, Contains, and Similar, which ignores case, spaces, `_ - .` and accents), a whole-word switch, and a `3 of 101616` counter.
- **Find All** and **Find in Files**: every matching line in a results tab; double-click a line to jump there.
- **Replace** and **Replace All**: hundreds of thousands of replacements in one pass, undone with one Ctrl+Z.
- **Format** one-line JSON or XML/HTML into indented lines.
- **Syntax colors** for Rust, C/C++/C#/Java/JS/TS/Go, Python, shell, PowerShell, batch, JSON, YAML/TOML/INI, SQL, HTML/XML, CSS and Lua.
- **Unicode**: emoji (with skin tones and joined emoji), accents, Chinese, Japanese and Korean line up and select correctly.
- **Safe saving**: XL writes a temporary copy first, so a failed save never damages the file. Line endings (LF, CRLF) are kept as they were.
- **Encodings**: UTF-8, UTF-16, and older ones such as windows-1252, Shift_JIS, GBK, Big5 and EUC-KR. A file is saved back in the encoding it had; the File menu can reopen or save it in another one.
- **Crash recovery**: unsaved changes are copied to disk every 10 seconds. If XL or the PC stops without warning, the next start brings them back.
- **Changes by other programs**: when another program adds to a file that is open, XL shows the new text (files up to 64 MB with no unsaved changes), or tells you so that F5 can read it again.

![Emoji and many scripts in XL](docs/img/unicode.png)

## What it does not do

XL is a plain editor, not a development environment. Know these limits before you install:

- Windows 10 and 11 only.
- No plugins, no autocomplete, no Git, no terminal, no project tree.
- No regular-expression search and no multiple cursors.
- The encoding is a guess: a file that is neither UTF-8 nor UTF-16 opens as windows-1252. Pick another one in File → Reopen with Encoding.
- Only UTF-8 files stay on disk. Other encodings are converted in memory, so they need about their own size in RAM (UTF-16: 1.5 times). Above 256 MB such a file opens as UTF-8 and shows `�` until you pick its encoding.
- While a file is open in XL, other programs can add to it but cannot replace or delete it.
- No recovery copy is kept for a tab with more than 256 MB of unsaved text.
- Saving needs as much free disk space as the size of the file.
- Find All lists the first 200,000 matching lines.

## Install

Download **XL-Setup.exe** from the [latest release](../../releases/latest) and run it. It installs for your user only (no admin rights), adds a Start menu entry and "Open with XL" on right-click, and uninstalls from Windows Settings.

Windows may warn that the publisher is unknown, because the installer is not code-signed.

## Build from source

Needs a recent stable [Rust](https://rustup.rs) (developed with 1.100) and the Visual Studio C++ build tools on Windows.

```powershell
.\build.ps1          # builds xl.exe, then dist\XL-Setup.exe that embeds it
cargo test           # unit tests
```

After changing dependencies, refresh the license list with `python tools/third_party.py`.

## License

XL is free for personal, hobby, research and other **noncommercial** use under the [PolyForm Noncommercial License 1.0.0](LICENSE.md). You may change it and share it, as long as you keep the copyright notice crediting **MahiroQW** and the license. **Commercial use is not allowed.**

XL is built with open-source libraries that keep their own licenses (MIT, Apache 2.0 and similar); see [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt).
