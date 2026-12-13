//! Reads new log lines for the settings window and keeps a bounded history.

use std::{
    collections::VecDeque,
    fs,
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use gpui::SharedString;

const MAX_LOG_LINES: usize = 400;

pub struct LogTail {
    path: PathBuf,
    path_label: String,
    inode: Option<u64>,
    offset: u64,
    lines: VecDeque<(usize, SharedString)>,
    next_id: usize,
    status: &'static str,
    error: Option<String>,
}

impl LogTail {
    pub fn new(path: PathBuf) -> Self {
        let path_label = path.display().to_string();
        Self {
            path,
            path_label,
            inode: None,
            offset: 0,
            lines: VecDeque::new(),
            next_id: 0,
            status: "Waiting for log file",
            error: None,
        }
    }

    pub fn refresh(&mut self) {
        match self.read_new() {
            Ok(()) => {
                self.error = None;
                self.status = if self.lines.is_empty() {
                    "Log file is empty"
                } else {
                    "Live"
                };
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.offset = 0;
                self.error = None;
                self.lines.clear();
                self.status = "No log file yet";
            }
            Err(error) => {
                self.error = Some(format!("Could not read log: {error}"));
                self.status = "Log read error";
            }
        }
    }

    pub fn clear(&mut self) -> io::Result<()> {
        fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)?;
        self.offset = 0;
        self.lines.clear();
        self.error = None;
        self.status = "Log cleared";
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn path_label(&self) -> &str {
        &self.path_label
    }

    pub fn status(&self) -> &str {
        self.status
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn lines(&self) -> &VecDeque<(usize, SharedString)> {
        &self.lines
    }

    fn read_new(&mut self) -> io::Result<()> {
        let mut file = fs::File::open(&self.path)?;
        let metadata = file.metadata()?;
        let len = metadata.len();
        // A rotated file may already be larger than the previous one.
        if self.inode != Some(metadata.ino()) || len < self.offset {
            self.inode = Some(metadata.ino());
            self.offset = 0;
            self.lines.clear();
        }
        if len == self.offset {
            return Ok(());
        }

        file.seek(SeekFrom::Start(self.offset))?;

        let mut bytes = Vec::new();
        file.take(len - self.offset).read_to_end(&mut bytes)?;
        self.offset += bytes.len() as u64;

        // On first open, skip older entries before allocating strings for the viewer.
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<_> = text.lines().rev().take(MAX_LOG_LINES).collect();
        self.lines.retain_back(MAX_LOG_LINES - lines.len());
        for line in lines.into_iter().rev() {
            self.lines.push_back((self.next_id, line.to_owned().into()));
            self.next_id += 1;
        }
        Ok(())
    }
}
