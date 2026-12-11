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

- **Editing**: tabs, undo and redo, word wrap, line numbers, Go to Line, four themes (Dark, Midnight, Light, Sepia) that follow the Windows light or dark setting by default.
- **Find**: three modes (Exact, Contains, and Similar, which ignores case, spaces, `_ - .` and accents), with a `3 of 101616` counter.
- **Find All** and **Find in Files**: every matching line in a results tab; double-click a line to jump there.
- **Replace** and **Replace All**: hundreds of thousands of replacements in one pass, undone with one Ctrl+Z.
- **Format** one-line JSON or XML/HTML into indented lines.
- **Syntax colors** for Rust, C/C++/C#/Java/JS/TS/Go, Python, shell, PowerShell, batch, JSON, YAML/TOML/INI, SQL, HTML/XML, CSS and Lua.
- **Unicode**: emoji (with skin tones and joined emoji), accents, Chinese, Japanese and Korean line up and select correctly.
- **Safe saving**: XL writes a temporary copy first, so a failed save never damages the file. Encoding (UTF-8, UTF-8 with BOM, UTF-16) and line endings (LF, CRLF) are kept as they were.

![Emoji and many scripts in XL](docs/img/unicode.png)

## What it does not do

XL is a plain editor, not a development environment. Know these limits before you install:

- Windows 10 and 11 only.
- No plugins, no autocomplete, no Git, no terminal, no project tree.
- No regular-expression search and no multiple cursors.
- Reads UTF-8 and UTF-16. Bytes in other encodings (such as Windows-1252) show as `�`.
- A UTF-16 file is converted in memory, so it needs about 1.5 times its size in RAM.
- Saving needs as much free disk space as the size of the file.
- Above about 50 million lines, viewing and searching stay fast but typing may lag.
- Find All lists the first 200,000 matching lines.
- Do not let another program shrink a file while XL has it open: XL reads the file from disk as you scroll.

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
