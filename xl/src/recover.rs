//! Crash recovery: the unsaved state of each changed tab is kept in %APPDATA%\XL\recover as `<pid>-<tab>.xlr`
//! and removed when the tab is saved or closed. Files left by an XL that died are loaded on the next start.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use crate::doc::Doc;

pub struct Recover {
    dir: PathBuf,
    /// Stays locked while this XL runs, so other XL windows leave its files alone.
    _lock: File,
}

/// The process id in a recovery file name, and whether it is a `.xlr` copy (not a `.lock`).
fn owner(p: &Path) -> Option<(u32, bool)> {
    let pid = p.file_stem()?.to_str()?.split('-').next()?.parse().ok()?;
    match p.extension()?.to_str()? {
        "xlr" => Some((pid, true)),
        "lock" => Some((pid, false)),
        _ => None,
    }
}

impl Recover {
    /// Starts keeping recovery copies in `dir`. Also returns the documents left there by XL processes that died.
    pub fn start(dir: PathBuf) -> io::Result<(Recover, Vec<io::Result<Doc>>)> {
        fs::create_dir_all(&dir)?;
        let me = std::process::id();
        let lock_of = |pid: u32| dir.join(format!("{pid}.lock"));
        let lock = File::create(lock_of(me))?;
        lock.lock()?;
        // Anything under our own id is from an earlier process that had the same id.
        let dead = |pid: u32| pid == me || File::open(lock_of(pid)).map_or(true, |f| f.try_lock().is_ok());
        let mut found = Vec::new();
        for p in fs::read_dir(&dir)?.flatten().map(|e| e.path()) {
            match owner(&p) {
                Some((pid, true)) if dead(pid) => {
                    let snap = fs::read(&p);
                    // Removed before it is parsed: a copy that cannot be read must not fail again on every start.
                    fs::remove_file(&p)?;
                    found.push(snap.and_then(|s| Doc::restore(&s)));
                }
                Some((pid, false)) if pid != me && dead(pid) => fs::remove_file(&p)?,
                _ => {}
            }
        }
        Ok((Recover { dir, _lock: lock }, found))
    }

    fn file(&self, tab: u64) -> PathBuf {
        self.dir.join(format!("{}-{tab}.xlr", std::process::id()))
    }

    /// Writes the recovery copy of a tab; a temp file first, so a crash while writing leaves the old copy whole.
    pub fn keep(&self, tab: u64, snap: &[u8]) -> io::Result<()> {
        let tmp = self.dir.join(format!("{}-{tab}.tmp", std::process::id()));
        fs::write(&tmp, snap)?;
        fs::rename(tmp, self.file(tab))
    }

    /// Removes a tab's recovery copy; nothing happens if it has none.
    pub fn forget(&self, tab: u64) {
        // Best effort: a copy that stays behind is offered again on the next start, which loses nothing.
        let _ = fs::remove_file(self.file(tab));
    }

    /// Removes everything of this process, on a clean exit.
    pub fn clear(&self) {
        let me = std::process::id();
        for p in fs::read_dir(&self.dir).into_iter().flatten().flatten().map(|e| e.path()) {
            let mine = p.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.split('-').next() == Some(&me.to_string()));
            if mine {
                let _ = fs::remove_file(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_of_a_dead_process_are_handed_over_once_and_live_ones_are_left_alone() {
        let dir = std::env::temp_dir().join(format!("xl-handover-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        let mut d = Doc::from_bytes(b"unsaved");
        d.replace(0..0, b"my ");
        let snap = d.snapshot().expect("small");
        // 1 is no XL: no lock file, so dead. 2 holds its lock, so it is alive.
        fs::write(dir.join("1-7.xlr"), &snap).expect("write");
        fs::write(dir.join("1.lock"), "").expect("write");
        fs::write(dir.join("2-1.xlr"), &snap).expect("write");
        let alive = File::create(dir.join("2.lock")).expect("lock file");
        alive.lock().expect("lock");
        fs::write(dir.join("3-1.xlr"), "not a recovery copy").expect("write");

        let (r, found) = Recover::start(dir.clone()).expect("start");
        let texts: Vec<_> = found.iter().map(|d| d.as_ref().ok().map(|d| d.read(0..d.len()))).collect();
        assert_eq!(texts.iter().filter(|t| t.as_deref() == Some(b"my unsaved")).count(), 1);
        assert_eq!(texts.iter().filter(|t| t.is_none()).count(), 1, "the damaged copy is reported, not loaded");
        assert!(dir.join("2-1.xlr").exists() && !dir.join("1-7.xlr").exists() && !dir.join("3-1.xlr").exists() && !dir.join("1.lock").exists());

        r.keep(5, &snap).expect("keep");
        assert!(r.file(5).exists());
        r.forget(5);
        r.keep(6, &snap).expect("keep");
        r.clear();
        assert!(!r.file(5).exists() && !r.file(6).exists() && dir.join("2-1.xlr").exists());
        drop((r, alive));
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
