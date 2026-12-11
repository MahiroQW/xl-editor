//! "Open in tabs": a second XL hands its files to the running one and quits.
//! The running XL listens on 127.0.0.1 at a random port; the port and a secret token sit in a note file
//! in the user's own folder, so other programs can't feed it files.

use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;
use std::{fs, thread};

/// Sends `files` to the XL whose note is at `note`. False if none is running (or the note is stale).
pub fn send(note: &Path, files: &[PathBuf]) -> bool {
    let Some((port, token)) = fs::read_to_string(note).ok().and_then(|t| {
        let (p, k) = t.trim().split_once(' ')?;
        Some((p.parse::<u16>().ok()?, k.to_string()))
    }) else {
        return false;
    };
    let Ok(mut s) = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_millis(500)) else {
        return false;
    };
    let mut msg = token;
    for f in files {
        msg.push('\n');
        msg.push_str(&std::path::absolute(f).unwrap_or_else(|_| f.clone()).to_string_lossy());
    }
    // Wait for the reply so a stale port taken by some other program doesn't count as delivered.
    let mut ok = [0u8; 2];
    s.write_all(msg.as_bytes()).is_ok() && s.shutdown(std::net::Shutdown::Write).is_ok() && s.read_exact(&mut ok).is_ok() && &ok == b"ok"
}

/// Starts listening and writes the note. Each delivery arrives on the channel (an empty list means
/// "XL was started again without files"), after which `wake` is called.
pub fn listen(note: &Path, wake: impl Fn() + Send + 'static) -> Option<mpsc::Receiver<Vec<PathBuf>>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let mut h = std::hash::RandomState::new().build_hasher();
    h.write_u32(std::process::id());
    let token = format!("{:016x}", h.finish());
    fs::create_dir_all(note.parent()?).ok()?;
    fs::write(note, format!("{port} {token}")).ok()?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let mut msg = String::new();
            if s.set_read_timeout(Some(Duration::from_secs(2))).is_err() || s.read_to_string(&mut msg).is_err() {
                continue;
            }
            let mut lines = msg.lines();
            if lines.next() != Some(token.as_str()) {
                continue;
            }
            if tx.send(lines.map(PathBuf::from).collect()).is_err() {
                return;
            }
            // The sender only quits after this reply; if it is gone already there is nothing to do.
            let _ = s.write_all(b"ok");
            wake();
        }
    });
    Some(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_start_hands_its_files_to_the_running_one() {
        let note = std::env::temp_dir().join(format!("xl-instance-{}", std::process::id()));
        assert!(!send(&note, &[]), "no note yet");
        let rx = listen(&note, || {}).expect("listen");
        assert!(send(&note, &[PathBuf::from("C:\\a b\\x.txt"), PathBuf::from("C:\\y.json")]));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("got files"), vec![PathBuf::from("C:\\a b\\x.txt"), PathBuf::from("C:\\y.json")]);
        // A wrong token is ignored.
        let (port, _) = fs::read_to_string(&note).expect("note").split_once(' ').map(|(p, k)| (p.to_string(), k.to_string())).expect("fmt");
        fs::write(&note, format!("{port} wrongtoken")).expect("write");
        assert!(!send(&note, &[PathBuf::from("C:\\evil.txt")]));
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        fs::remove_file(&note).expect("cleanup");
    }
}
