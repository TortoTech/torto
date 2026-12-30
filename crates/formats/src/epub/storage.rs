//! An open descriptor pins the book across path replacements. Each reader has
//! its own offset, so foreground and prefetch reads cannot move each other's cursor.
use std::{
    borrow::Cow,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    sync::Arc,
    time::SystemTime,
};

use super::{EpubError, EpubLimits, ensure_limit};

#[derive(Debug, Clone)]
pub(crate) enum Storage {
    Bytes(Arc<[u8]>),
    // Keep an import's existing allocation alive for the staged write and
    // lazy cover reads. Converting Vec to Arc<[u8]> would copy every page.
    Import(Arc<Vec<u8>>),
    File {
        handle: Arc<File>,
        len: u64,
        modified: Option<SystemTime>,
    },
}

impl From<Arc<[u8]>> for Storage {
    fn from(bytes: Arc<[u8]>) -> Self {
        Self::Bytes(bytes)
    }
}

impl From<Vec<u8>> for Storage {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(bytes.into())
    }
}

impl Storage {
    pub(crate) fn open(path: &Path) -> Result<Self, EpubError> {
        let storage = Self::open_file(path)?;
        ensure_limit(
            storage.len() <= EpubLimits::default().archive_bytes,
            "archive exceeds configured byte limit",
        )?;
        Ok(storage)
    }

    pub(crate) fn open_file(path: &Path) -> io::Result<Self> {
        let handle = Arc::new(File::open(path)?);
        let metadata = handle.metadata()?;
        Ok(Self::File {
            handle,
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }

    pub(crate) fn len(&self) -> u64 {
        match self {
            Self::Bytes(data) => data.len() as u64,
            Self::Import(data) => data.len() as u64,
            Self::File { len, .. } => *len,
        }
    }

    pub(crate) fn check(&self) -> io::Result<()> {
        if let Self::File {
            handle,
            len,
            modified,
        } = self
        {
            let now = handle.metadata()?;
            if *len != now.len() || *modified != now.modified().ok() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "publication changed while open",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn reader(&self, offset: u64) -> impl Read + Seek + '_ {
        Reader {
            source: self,
            offset,
        }
    }

    /// Hash exactly the open file, including when restoring the disk index.
    /// Keep the hash inputs identical to byte-based imports.
    pub(crate) fn scan(&self, mut visit: impl FnMut(&[u8])) -> io::Result<()> {
        if let Self::Bytes(bytes) = self {
            visit(bytes);
            return Ok(());
        }
        let mut reader = self.reader(0);
        let mut buf = vec![0; 128 * 1024];
        let mut remaining = self.len();
        while remaining != 0 {
            let n = remaining.min(buf.len() as u64) as usize;
            reader.read_exact(&mut buf[..n])?;
            visit(&buf[..n]);
            remaining -= n as u64;
        }
        self.check()
    }

    /// The compatibility scanner needs a contiguous slice only when the ZIP
    /// directory is damaged. Do not retain this allocation in the recovered index.
    pub(crate) fn recovery_bytes(&self) -> io::Result<Cow<'_, [u8]>> {
        if let Self::Bytes(b) = self {
            return Ok(Cow::Borrowed(b));
        }
        let mut buf = vec![0; self.len() as usize];
        self.reader(0).read_exact(&mut buf)?;
        self.check()?;
        Ok(Cow::Owned(buf))
    }
}

struct Reader<'a> {
    source: &'a Storage,
    offset: u64,
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let size = self
            .source
            .len()
            .saturating_sub(self.offset)
            .min(buf.len() as u64) as usize;
        if size == 0 {
            return Ok(0);
        }
        let buf = &mut buf[..size];
        let n = match self.source {
            Storage::Import(data) => {
                let start = self.offset as usize;
                buf.copy_from_slice(&data[start..start + size]);
                size
            }
            Storage::Bytes(data) => {
                let start = self.offset as usize;
                buf.copy_from_slice(&data[start..start + size]);
                size
            }
            Storage::File { handle, .. } => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::FileExt;
                    handle.read_at(buf, self.offset)?
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::FileExt;
                    handle.seek_read(buf, self.offset)?
                }
            }
        };
        self.offset += n as u64;
        Ok(n)
    }
}

impl Seek for Reader<'_> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.offset = match from {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(delta) => self.source.len().checked_add_signed(delta),
            SeekFrom::Current(delta) => self.offset.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid ZIP seek"))?;
        Ok(self.offset)
    }

    fn stream_position(&mut self) -> io::Result<u64> {
        Ok(self.offset)
    }
}
