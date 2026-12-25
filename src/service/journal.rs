//! JSON-lines files in which a line counts as written only once FlushFileBuffers succeeded.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

pub struct Journal {
    file: File,
    /// End of the last line that is safely on disk. A failed attempt is overwritten from here.
    len: u64,
    waiting: VecDeque<String>,
}

impl Journal {
    /// Opens or creates the file. Others may read it, but there is only ever one writer.
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(FILE_SHARE_READ)
            .open(path)?;
        let mut j = Journal { len: file.metadata()?.len(), file, waiting: VecDeque::new() };
        // A power cut can leave half a line. It stays, but the next one starts on its own line.
        if j.len > 0 {
            let mut last = [0u8];
            j.file.seek_read(&mut last, j.len - 1)?;
            if last[0] != b'\n' {
                j.write_all(b"\n")?;
            }
        }
        Ok(j)
    }

    fn write_all(&mut self, mut b: &[u8]) -> io::Result<()> {
        let mut at = self.len;
        while !b.is_empty() {
            match self.file.seek_write(b, at)? {
                0 => return Err(io::ErrorKind::WriteZero.into()),
                n => {
                    at += n as u64;
                    b = &b[n..];
                }
            }
        }
        self.file.sync_all()?; // FlushFileBuffers
        self.len = at;
        Ok(())
    }

    /// Writes the line to disk. On failure it is kept and tried again by `retry`.
    pub fn append(&mut self, line: String) -> io::Result<()> {
        self.waiting.push_back(line + "\n");
        self.retry()
    }

    pub fn retry(&mut self) -> io::Result<()> {
        while let Some(l) = self.waiting.pop_front() {
            if let Err(e) = self.write_all(l.as_bytes()) {
                self.waiting.push_front(l);
                return Err(e);
            }
        }
        Ok(())
    }

    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }
}

/// Raw text of a top-level value in a line written by this program; strings without quotes.
pub fn value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = &line[line.find(&format!("\"{key}\":"))? + key.len() + 3..];
    match rest.strip_prefix('"') {
        Some(s) => s.find('"').map(|e| &s[..e]),
        None => rest.find([',', '}']).map(|e| &rest[..e]),
    }
}

/// Complete and incomplete lines, oldest first. A missing file has no lines.
pub fn lines(path: &Path) -> io::Result<Vec<String>> {
    match std::fs::read(path) {
        Ok(b) => Ok(b
            .split(|&c| c == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| String::from_utf8_lossy(l).into_owned())
            .collect()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Highest number used so far. Counts half-written lines too, so no number is given out twice.
pub fn last_number(lines: &[String]) -> u64 {
    lines.iter().filter_map(|l| value(l, "nr")?.parse().ok()).max().unwrap_or(0)
}
