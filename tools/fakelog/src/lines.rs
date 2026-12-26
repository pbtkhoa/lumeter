use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};

pub struct LineFile {
    path: PathBuf,
    out: BufWriter<File>,
    bytes: u64,
    last_ms: i64,
}

impl LineFile {
    pub fn create(path: &Path) -> Result<Self> {
        Self::open(
            path,
            OpenOptions::new().write(true).create(true).truncate(true),
        )
    }

    pub fn append(path: &Path) -> Result<Self> {
        Self::open(path, OpenOptions::new().create(true).append(true))
    }

    fn open(path: &Path, options: &OpenOptions) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = options
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        Ok(Self::wrap(path, file))
    }

    fn wrap(path: &Path, file: File) -> Self {
        Self {
            path: path.to_path_buf(),
            out: BufWriter::with_capacity(1 << 20, file),
            bytes: 0,
            last_ms: 0,
        }
    }

    pub fn line(&mut self, line: &str, at_ms: i64) -> Result<()> {
        self.out.write_all(line.as_bytes())?;
        self.out.write_all(b"\n")?;
        self.bytes += line.len() as u64 + 1;
        self.last_ms = self.last_ms.max(at_ms);
        Ok(())
    }

    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn finish(mut self) -> Result<u64> {
        self.out.flush()?;
        let file = self
            .out
            .into_inner()
            .map_err(std::io::IntoInnerError::into_error)?;
        if self.last_ms > 0 {
            let at = SystemTime::UNIX_EPOCH + Duration::from_millis(self.last_ms.unsigned_abs());
            file.set_modified(at)
                .with_context(|| format!("setting mtime of {}", self.path.display()))?;
        }
        Ok(self.bytes)
    }
}
