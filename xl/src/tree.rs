//! The folder panel: a folder's subfolders and text files, read from disk when a folder is opened in the panel.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::results::is_text;

/// One line of the panel: how deep it sits, its path, and whether it is a folder.
pub type Row<'a> = (usize, &'a Path, bool);

pub struct Tree {
    pub root: PathBuf,
    /// The folders shown open, each with its entries: folders first, then files, by name.
    open: HashMap<PathBuf, Listing>,
}

/// A folder's entries, and the folder's modified time when they were read: it changes when an entry comes, goes or is renamed.
type Listing = (Option<SystemTime>, Vec<(PathBuf, bool)>);

fn modified(dir: &Path) -> Option<SystemTime> {
    fs::metadata(dir).and_then(|m| m.modified()).ok()
}

/// Where a new entry called `name` goes in `dir`. Refuses names that are paths, and names already taken.
fn target(dir: &Path, name: &str) -> io::Result<PathBuf> {
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':']) {
        return Err(io::Error::other("type a plain name, without / \\ or :"));
    }
    let path = dir.join(name);
    if path.exists() {
        return Err(io::Error::other("that name is already used here"));
    }
    Ok(path)
}

/// Makes an empty file, or a folder, called `name` in `dir`.
pub fn create(dir: &Path, name: &str, folder: bool) -> io::Result<PathBuf> {
    let path = target(dir, name)?;
    if folder { fs::create_dir(&path)? } else { drop(File::create_new(&path)?) }
    Ok(path)
}

/// Moves a file or folder into `dir` under `name`; a rename when `dir` is the folder it is already in.
pub fn move_to(old: &Path, dir: &Path, name: &str) -> io::Result<PathBuf> {
    let path = target(dir, name)?;
    if path.starts_with(old) {
        return Err(io::Error::other("a folder cannot go into itself"));
    }
    fs::rename(old, &path)?;
    Ok(path)
}

/// Copies a file or folder into `dir`. If its name is already used there, the copy is called "name - Copy".
pub fn copy_to(src: &Path, dir: &Path) -> io::Result<PathBuf> {
    if dir.starts_with(src) {
        return Err(io::Error::other("a folder cannot be copied into itself"));
    }
    let text = |s: Option<&std::ffi::OsStr>| s.map_or(String::new(), |s| s.to_string_lossy().into_owned());
    // Only files have an extension to keep at the end: "a - Copy.txt", but "my.folder - Copy".
    let (stem, ext) = match src.extension().filter(|_| !src.is_dir()) {
        Some(e) => (text(src.file_stem()), format!(".{}", e.to_string_lossy())),
        None => (text(src.file_name()), String::new()),
    };
    let name = |n: u32| match n {
        0 => format!("{stem}{ext}"),
        1 => format!("{stem} - Copy{ext}"),
        n => format!("{stem} - Copy ({n}){ext}"),
    };
    let path = (0..1000).map(|n| dir.join(name(n))).find(|p| !p.exists()).ok_or_else(|| io::Error::other("too many copies here"))?;
    copy_all(src, &path)?;
    Ok(path)
}

fn copy_all(src: &Path, to: &Path) -> io::Result<()> {
    if !src.is_dir() {
        return fs::copy(src, to).map(drop);
    }
    fs::create_dir(to)?;
    for e in fs::read_dir(src)? {
        let e = e?;
        // Links are left out: one that points back up would never end.
        if !e.file_type()?.is_symlink() {
            copy_all(&e.path(), &to.join(e.file_name()))?;
        }
    }
    Ok(())
}

/// Moves a file or folder to the Recycle Bin. Where there is none (some USB and network drives), Windows asks first.
#[cfg(windows)]
pub fn delete(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW};
    // The shell wants a full path, and two NULs at the end of its list of paths.
    let from: Vec<u16> = std::path::absolute(path)?.as_os_str().encode_wide().chain([0, 0]).collect();
    let flags = FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING;
    let mut op = SHFILEOPSTRUCTW {
        hwnd: null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: null(),
        fFlags: u16::try_from(flags).expect("the shell's flags fit in 16 bits"),
        fAnyOperationsAborted: 0,
        hNameMappings: null_mut(),
        lpszProgressTitle: null(),
    };
    // SAFETY: `op` and `from` outlive the call, and `from` ends with the two NULs the shell reads up to.
    let code = unsafe { SHFileOperationW(&mut op) };
    if code == 0 && op.fAnyOperationsAborted == 0 { Ok(()) } else { Err(io::Error::other(format!("Windows did not move it to the Recycle Bin (code {code})"))) }
}

#[cfg(not(windows))]
pub fn delete(_: &Path) -> io::Result<()> {
    Err(io::Error::other("the Recycle Bin is only on Windows"))
}

/// The subfolders of `dir` and the files XL can show as text (empty ones too); none if it cannot be read.
fn list(dir: &Path) -> Listing {
    // Windows gives changes a few ms apart the same time, so a fresh stamp is dropped and the next refresh reads again.
    let stamp = modified(dir).filter(|t| t.elapsed().is_ok_and(|age| age.as_millis() > 100));
    let mut out: Vec<(PathBuf, bool)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let (p, meta) = (e.path(), e.metadata().ok()?);
            (meta.is_dir() || meta.len() == 0 || is_text(&p)).then_some((p, meta.is_dir()))
        })
        .collect();
    out.sort_by_cached_key(|(p, is_dir)| (!is_dir, p.file_name().map(|n| n.to_string_lossy().to_lowercase())));
    (stamp, out)
}

impl Tree {
    pub fn new(root: PathBuf) -> Self {
        let mut t = Tree { root: root.clone(), open: HashMap::new() };
        t.toggle(&root);
        t
    }

    /// Opens or closes a folder. Opening reads it again, so closing and opening one picks up new files.
    pub fn toggle(&mut self, dir: &Path) {
        if self.open.remove(dir).is_none() {
            self.open.insert(dir.to_path_buf(), list(dir));
        }
    }

    /// Shows a folder open, with its entries as they are on disk now.
    pub fn show(&mut self, dir: &Path) {
        self.open.insert(dir.to_path_buf(), list(dir));
    }

    /// Reads again every open folder whose entries changed on disk.
    pub fn refresh(&mut self) {
        for (dir, listing) in &mut self.open {
            if modified(dir) != listing.0 {
                *listing = list(dir);
            }
        }
    }

    pub fn is_open(&self, dir: &Path) -> bool {
        self.open.contains_key(dir)
    }

    /// Every line to show, top to bottom.
    pub fn rows(&self) -> Vec<Row<'_>> {
        let mut out = Vec::new();
        self.add_rows(&self.root, 0, &mut out);
        out
    }

    fn add_rows<'a>(&'a self, dir: &Path, depth: usize, out: &mut Vec<Row<'a>>) {
        for (p, is_dir) in self.open.get(dir).into_iter().flat_map(|l| &l.1) {
            out.push((depth, p, *is_dir));
            if *is_dir {
                self.add_rows(p, depth + 1, out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_folders_first_then_text_files_and_reads_a_folder_again_when_reopened() {
        let dir = std::env::temp_dir().join(format!("xl-tree-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub/deep")).expect("dirs");
        fs::write(dir.join("b.txt"), "text").expect("write");
        fs::write(dir.join("A.rs"), "fn main() {}").expect("write");
        fs::write(dir.join("empty.log"), "").expect("write");
        fs::write(dir.join("image.bin"), b"\x89PNG\0\0").expect("write");
        fs::write(dir.join("sub/in.txt"), "x").expect("write");

        let mut t = Tree::new(dir.clone());
        let names = |t: &Tree| -> Vec<(usize, String, bool)> {
            t.rows().iter().map(|(d, p, is_dir)| (*d, p.file_name().expect("name").to_string_lossy().into_owned(), *is_dir)).collect()
        };
        let top = vec![(0, "sub".to_string(), true), (0, "A.rs".into(), false), (0, "b.txt".into(), false), (0, "empty.log".into(), false)];
        assert_eq!(names(&t), top, "the binary file is left out");

        t.toggle(&dir.join("sub"));
        assert!(t.is_open(&dir.join("sub")));
        assert_eq!(names(&t)[..3], [(0, "sub".to_string(), true), (1, "deep".into(), true), (1, "in.txt".into(), false)]);

        fs::write(dir.join("sub/new.txt"), "y").expect("write");
        t.toggle(&dir.join("sub"));
        assert_eq!(names(&t), top);
        t.toggle(&dir.join("sub"));
        assert_eq!(names(&t)[3], (1, "new.txt".to_string(), false));

        // New entries show up on refresh, without closing and opening the folder.
        let made = create(&dir.join("sub"), " notes.md ", false).expect("create");
        assert_eq!(made, dir.join("sub/notes.md"));
        create(&dir, "Made", true).expect("create folder");
        let moved = move_to(&dir.join("b.txt"), &dir, "c.txt").expect("rename");
        t.refresh();
        let now = names(&t);
        assert_eq!(now[..2], [(0, "Made".to_string(), true), (0, "sub".into(), true)]);
        assert!(now.contains(&(1, "notes.md".into(), false)) && now.contains(&(0, "c.txt".into(), false)) && !now.contains(&(0, "b.txt".into(), false)));
        assert_eq!(fs::read_to_string(&moved).expect("read"), "text");

        for bad in ["", "  ", "..", "a/b", "a\\b", "C:x", "A.rs", "sub"] {
            assert!(create(&dir, bad, false).is_err() && move_to(&moved, &dir, bad).is_err(), "{bad:?}");
        }
        assert_eq!(fs::read_to_string(dir.join("A.rs")).expect("read"), "fn main() {}", "an existing file is never replaced");

        // Move into a folder; copy beside itself; copy a folder with what is in it.
        let moved = move_to(&moved, &dir.join("Made"), "c.txt").expect("move");
        assert!(moved.ends_with("Made/c.txt") && !dir.join("c.txt").exists());
        assert!(move_to(&dir.join("sub"), &dir.join("sub/deep"), "sub").is_err(), "a folder cannot go into itself");
        assert!(copy_to(&dir.join("A.rs"), &dir).expect("copy").ends_with("A - Copy.rs"));
        assert!(copy_to(&dir.join("A.rs"), &dir).expect("copy").ends_with("A - Copy (2).rs"));
        assert!(copy_to(&dir.join("A.rs"), &dir.join("Made")).expect("copy").ends_with("Made/A.rs"));
        let twin = copy_to(&dir.join("sub"), &dir).expect("copy folder");
        assert!(twin.ends_with("sub - Copy") && twin.join("deep").is_dir());
        assert_eq!(fs::read_to_string(twin.join("in.txt")).expect("read"), "x");
        assert!(copy_to(&dir.join("sub"), &dir.join("sub/deep")).is_err(), "a folder cannot be copied into itself");
        assert_eq!(fs::read_to_string(dir.join("A.rs")).expect("read"), "fn main() {}");

        assert!(Tree::new(dir.join("missing")).rows().is_empty());
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
