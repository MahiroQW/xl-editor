#![windows_subsystem = "windows"]
//! XL installer: one exe that carries the editor, installs it for the current user (no admin),
//! and removes it again when run as `uninstall.exe --uninstall`.

use std::env;
use std::fs;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

/// Built by `build.ps1` before this crate.
const EDITOR: &[u8] = include_bytes!("../../target/release/xl.exe");
/// Installed next to the editor: the licenses ask that their notices go with every copy.
const NOTICES: [(&str, &[u8]); 2] = [
    ("LICENSE.md", include_bytes!("../../LICENSE.md")),
    ("THIRD_PARTY_LICENSES.txt", include_bytes!("../../THIRD_PARTY_LICENSES.txt")),
];
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\XL";
const CONTEXT_KEY: &str = r"Software\Classes\*\shell\XL";
const APP_KEY: &str = r"Software\Classes\Applications\xl.exe";
const EXTENSIONS: [&str; 14] =
    [".txt", ".log", ".json", ".csv", ".tsv", ".xml", ".md", ".ini", ".cfg", ".yaml", ".yml", ".toml", ".sql", ".html"];
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn env_dir(var: &str) -> io::Result<PathBuf> {
    env::var_os(var).map(PathBuf::from).ok_or_else(|| io::Error::other(format!("{var} is not set")))
}

fn install_dir() -> io::Result<PathBuf> {
    Ok(env_dir("LOCALAPPDATA")?.join(r"Programs\XL"))
}

fn shortcut() -> io::Result<PathBuf> {
    Ok(env_dir("APPDATA")?.join(r"Microsoft\Windows\Start Menu\Programs\XL.lnk"))
}

fn install() -> io::Result<PathBuf> {
    let dir = install_dir()?;
    fs::create_dir_all(&dir)?;
    let exe = dir.join("xl.exe");
    fs::write(&exe, EDITOR).map_err(|e| io::Error::other(format!("{e} (close XL if it is running)")))?;
    for (name, bytes) in NOTICES {
        fs::write(dir.join(name), bytes)?;
    }
    let uninstaller = dir.join("uninstall.exe");
    fs::copy(env::current_exe()?, &uninstaller)?;
    mslnk::ShellLink::new(&exe)
        .and_then(|l| l.create_lnk(shortcut()?))
        .map_err(|e| io::Error::other(format!("start menu shortcut: {e}")))?;

    let hk = RegKey::predef(HKEY_CURRENT_USER);
    let exe_s = exe.display().to_string();
    let open = format!("\"{exe_s}\" \"%1\"");
    let (k, _) = hk.create_subkey(CONTEXT_KEY)?;
    k.set_value("", &"Open with XL")?;
    k.set_value("Icon", &exe_s)?;
    hk.create_subkey(format!(r"{CONTEXT_KEY}\command"))?.0.set_value("", &open)?;
    hk.create_subkey(format!(r"{APP_KEY}\shell\open\command"))?.0.set_value("", &open)?;
    for ext in EXTENSIONS {
        hk.create_subkey(format!(r"Software\Classes\{ext}\OpenWithList\xl.exe"))?;
    }
    let (u, _) = hk.create_subkey(UNINSTALL_KEY)?;
    u.set_value("DisplayName", &"XL")?;
    u.set_value("DisplayVersion", &env!("CARGO_PKG_VERSION"))?;
    u.set_value("DisplayIcon", &exe_s)?;
    u.set_value("InstallLocation", &dir.display().to_string())?;
    u.set_value("UninstallString", &format!("\"{}\" --uninstall", uninstaller.display()))?;
    u.set_value("EstimatedSize", &u32::try_from(EDITOR.len() / 1024).unwrap_or(u32::MAX))?;
    u.set_value("NoModify", &1u32)?;
    u.set_value("NoRepair", &1u32)?;
    Ok(exe)
}

fn ignore_missing(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

fn uninstall() -> io::Result<()> {
    let hk = RegKey::predef(HKEY_CURRENT_USER);
    for key in [CONTEXT_KEY, APP_KEY, UNINSTALL_KEY] {
        ignore_missing(hk.delete_subkey_all(key))?;
    }
    for ext in EXTENSIONS {
        ignore_missing(hk.delete_subkey_all(format!(r"Software\Classes\{ext}\OpenWithList\xl.exe")))?;
    }
    ignore_missing(fs::remove_file(shortcut()?))?;
    let dir = install_dir()?;
    ignore_missing(fs::remove_file(dir.join("xl.exe")))
        .map_err(|e| io::Error::other(format!("{e} (close XL if it is running)")))?;
    // This exe is uninstall.exe and can't delete itself; cmd removes the folder after we exit.
    Command::new("cmd")
        .raw_arg(format!("/C ping -n 3 127.0.0.1 >nul & rmdir /S /Q \"{}\"", dir.display()))
        .current_dir(env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    Ok(())
}

fn ask(text: &str) -> bool {
    MessageDialog::new().set_title("XL Setup").set_description(text).set_buttons(MessageButtons::YesNo).show()
        == MessageDialogResult::Yes
}

fn tell(level: MessageLevel, text: &str) {
    MessageDialog::new().set_title("XL Setup").set_level(level).set_description(text).show();
}

fn main() {
    if env::args().any(|a| a == "--uninstall") {
        if ask("Remove XL from this computer?") {
            match uninstall() {
                Ok(()) => tell(MessageLevel::Info, "XL was removed."),
                Err(e) => tell(MessageLevel::Error, &format!("Uninstall failed: {e}")),
            }
        }
        return;
    }
    let dir = install_dir().map_or_else(|e| e.to_string(), |d| d.display().to_string());
    if !ask(&format!("Install XL {} to\n{dir}?", env!("CARGO_PKG_VERSION"))) {
        return;
    }
    match install() {
        Ok(exe) => {
            tell(MessageLevel::Info, "XL is installed.\nFind it in the Start menu, or right-click any file → Open with XL.");
            // Spawning only fails if the exe vanished right after install; nothing useful to report then.
            let _ = Command::new(exe).spawn();
        }
        Err(e) => tell(MessageLevel::Error, &format!("Install failed: {e}")),
    }
}
