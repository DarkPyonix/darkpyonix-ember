//! Opening a file for reading without blocking on a FIFO (SPEC `FR-D3`, `FR-S11`, #430).

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

/// Open `path` for reading with `O_NONBLOCK` on unix, so a FIFO at the path returns at once
/// instead of waiting for a writer; the caller checks the handle's kind before reading. On
/// Windows a plain read open, which does not wait on a named pipe that has no server.
pub fn open_read_nonblocking(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_d3_a_regular_file_opens_and_reads() {
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "abc").unwrap();
        let mut text = String::new();
        open_read_nonblocking(&path)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "abc");
        assert!(open_read_nonblocking(&dir.path().join("missing")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn fr_d3_a_fifo_without_a_writer_opens_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("fifo");
        if !matches!(std::process::Command::new("mkfifo").arg(&fifo).status(), Ok(s) if s.success())
        {
            return; // no mkfifo on this machine
        }
        // A blocking open would wait for a writer forever; the test gives it 5 s.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ =
                tx.send(open_read_nonblocking(&fifo).map(|f| f.metadata().map(|m| m.is_file())));
        });
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("opening a FIFO must not block");
        assert!(
            matches!(got, Ok(Ok(false))),
            "the handle is open and is not a regular file: {got:?}"
        );
    }
}
