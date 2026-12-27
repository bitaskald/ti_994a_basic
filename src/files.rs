//! Sequential DISPLAY files, mapped to ordinary host text files.

use crate::interp::{Stop, R};
use crate::parser::Mode;
use crate::screen::Output;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Seek, Write};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

/// "I/O ERROR xy": x is the operation (0 open, 1 close, 2 input, 3 print,
/// 4 restore, 5 old, 6 save, 7 delete), y the cause.
pub fn io_error(op: u8, cause: u8) -> Stop {
    Stop::Err(format!("I/O ERROR {op}{cause}"))
}

/// Host path for a BASIC file name, expanding a leading "~/".
pub fn path(name: &[u8]) -> PathBuf {
    if let (Some(rest), Some(home)) = (name.strip_prefix(b"~/"), std::env::var_os("HOME")) {
        return PathBuf::from(home).join(OsString::from_vec(rest.to_vec()));
    }
    OsString::from_vec(name.to_vec()).into()
}

pub struct File {
    pub path: PathBuf,
    reader: Option<BufReader<fs::File>>,
    writer: Option<BufWriter<fs::File>>,
    /// Record length; PRINT wraps to a new record beyond it.
    width: usize,
    col: usize,
    failed: bool,
}

impl File {
    pub fn open(name: &[u8], mode: Mode, width: usize) -> R<File> {
        let path = path(name);
        let e = |_| io_error(0, 7);
        let (mut reader, mut writer) = (None, None);
        if mode == Mode::Output {
            fs::File::create(&path).map_err(e)?;
        }
        if mode != Mode::Input {
            let f = fs::OpenOptions::new().append(true).create(true).open(&path).map_err(e)?;
            writer = Some(BufWriter::new(f));
        }
        if matches!(mode, Mode::Input | Mode::Update) {
            reader = Some(BufReader::new(fs::File::open(&path).map_err(e)?));
        }
        Ok(File { path, reader, writer, width, col: 0, failed: false })
    }

    fn sync(&mut self) -> R<()> {
        match &mut self.writer {
            Some(w) => w.flush().map_err(|_| io_error(3, 6)),
            None => Ok(()),
        }
    }

    pub fn read(&mut self) -> R<Vec<u8>> {
        self.sync()?;
        let r = self.reader.as_mut().ok_or_else(|| io_error(2, 3))?;
        let mut rec = Vec::new();
        if r.read_until(b'\n', &mut rec).map_err(|_| io_error(2, 6))? == 0 {
            return Err(io_error(2, 5)); // past the end
        }
        while matches!(rec.last(), Some(b'\n' | b'\r')) {
            rec.pop();
        }
        Ok(rec)
    }

    pub fn eof(&mut self) -> R<bool> {
        self.sync()?;
        match &mut self.reader {
            Some(r) => Ok(r.fill_buf().map_err(|_| io_error(2, 6))?.is_empty()),
            None => Ok(true),
        }
    }

    pub fn rewind(&mut self) -> R<()> {
        self.sync()?;
        let r = self.reader.as_mut().ok_or_else(|| io_error(4, 3))?;
        r.rewind().map_err(|_| io_error(4, 6))
    }

    /// Report any failure since the last PRINT began.
    pub fn check(&mut self) -> R<()> {
        if std::mem::take(&mut self.failed) { Err(io_error(3, 6)) } else { Ok(()) }
    }

    pub fn finish(&mut self) -> R<()> {
        if self.col > 0 {
            self.newline();
        }
        self.sync()?;
        self.check()
    }

    fn write(&mut self, c: u8) {
        self.failed |= match &mut self.writer {
            Some(w) => w.write_all(&[c]).is_err(),
            None => true,
        };
    }
}

impl Output for File {
    fn width(&self) -> usize {
        self.width
    }
    fn col(&self) -> usize {
        self.col
    }
    fn put(&mut self, c: u8) {
        if self.col == self.width {
            self.newline();
        }
        self.write(c);
        self.col += 1;
    }
    fn newline(&mut self) {
        self.write(b'\n');
        self.col = 0;
    }
}
