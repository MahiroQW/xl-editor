<p align="center"><img src="docs/img/icon.png" width="96" alt="XL icon"></p>

<h1 align="center">XL</h1>

<p align="center">A minimal text editor for Windows that opens <b>huge</b> files instantly.<br>
Written fully in Rust.</p>

<p align="center"><a href="../../releases/latest/download/XL-Setup.exe"><b>Download XL-Setup.exe</b></a> · <a href="CHANGELOG.md">Changelog</a> · <a href="LICENSE.md">License</a></p>

![XL showing Rust code with syntax colors](docs/img/code.png)

## Features

- **Huge files**: files of tens of GB open; very long single lines (minified JSON) are split into rows so nothing freezes. A warning explains the cost before opening files over 1 GB.
- **Tabs**, light and dark themes (follows Windows by default), line numbers, word wrap, horizontal and vertical scrollbars.
- **Syntax colors** for Rust, C/C++/C#/Java/JS/TS/Go, Python, shell, PowerShell, JSON, YAML/TOML/INI, SQL, HTML/XML, CSS, Lua.
- **Find** with three modes (Exact, Contains, Similar: ignores case, spaces, `_ - .` and accents), a `3 of 101616` counter, **Find All**, **Find in Files** across folders, **Replace** and **Replace All** (one undo step).
- **Format** one-line JSON or XML/HTML into indented lines.
- **Unicode**: emoji (including skin tones and joined emoji), accents, Chinese, Japanese, Korean and more.
- **Settings**: open files as tabs or windows, remember open tabs, font size, tab width, default search mode.
- **Installer** for the current user (no admin): Start menu entry, "Open with XL" on right-click, clean uninstall.

![Emoji and many scripts in XL](docs/img/unicode.png)

## Install

Download **XL-Setup.exe** from the [latest release](../../releases/latest) and run it. Windows may warn that the publisher is unknown, because the installer is not code-signed.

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
