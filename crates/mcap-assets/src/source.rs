//! Layered, indexed access to resource files inside client/mod jars.
//!
//! Opening only parses each jar's central directory; entries are inflated on demand. Readers
//! are cheap to clone (shared file handle + shared directory) so many threads can decode at once.

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use zip::ZipArchive;

const BUF: usize = 16 * 1024;

/// Positional, buffered, cloneable file reader (no shared cursor, so clones are independent).
pub(crate) struct SharedFile {
    file: Arc<File>,
    len: u64,
    pos: u64,
    buf: Vec<u8>,
    buf_start: u64,
}

impl Clone for SharedFile {
    fn clone(&self) -> Self {
        SharedFile { file: self.file.clone(), len: self.len, pos: self.pos, buf: Vec::new(), buf_start: 0 }
    }
}

impl SharedFile {
    fn open(path: &PathBuf) -> io::Result<Self> {
        let f = File::open(path)?;
        let len = f.metadata()?.len();
        Ok(SharedFile { file: Arc::new(f), len, pos: 0, buf: Vec::new(), buf_start: 0 })
    }

    fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize> {
        #[cfg(windows)]
        {
            std::os::windows::fs::FileExt::seek_read(&*self.file, buf, at)
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::read_at(&*self.file, buf, at)
        }
    }
}

impl Read for SharedFile {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || out.is_empty() {
            return Ok(0);
        }
        let end = self.buf_start + self.buf.len() as u64;
        if self.pos >= self.buf_start && self.pos < end {
            let off = (self.pos - self.buf_start) as usize;
            let n = out.len().min(self.buf.len() - off);
            out[..n].copy_from_slice(&self.buf[off..off + n]);
            self.pos += n as u64;
            return Ok(n);
        }
        if out.len() >= BUF {
            let n = self.read_at(out, self.pos)?;
            self.pos += n as u64;
            return Ok(n);
        }
        let mut buf = std::mem::take(&mut self.buf);
        buf.resize(BUF, 0);
        let n = self.read_at(&mut buf[..], self.pos)?;
        self.buf = buf;
        self.buf.truncate(n);
        self.buf_start = self.pos;
        if n == 0 {
            return Ok(0);
        }
        let m = out.len().min(n);
        out[..m].copy_from_slice(&self.buf[..m]);
        self.pos += m as u64;
        Ok(m)
    }
}

impl Seek for SharedFile {
    fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
        let new = match p {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(d) => self.len as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

pub(crate) type Archive = ZipArchive<SharedFile>;

/// Index of `assets/**` resources across jars; later jars override earlier ones.
pub(crate) struct Sources {
    pub archives: Vec<Archive>,
    /// path inside jar -> (jar index, entry index)
    pub files: HashMap<String, (u16, u32)>,
}

fn wanted(name: &str) -> bool {
    name.starts_with("assets/")
        && (name.contains("/blockstates/") || name.contains("/models/") || name.contains("/textures/"))
}

impl Sources {
    pub fn open(jars: &[PathBuf]) -> Result<Sources> {
        let mut archives = Vec::with_capacity(jars.len());
        let mut files: HashMap<String, (u16, u32)> = HashMap::new();
        for (ji, path) in jars.iter().enumerate() {
            let f = SharedFile::open(path).with_context(|| format!("open {}", path.display()))?;
            let z = ZipArchive::new(f).with_context(|| format!("read zip {}", path.display()))?;
            for i in 0..z.len() {
                let Some(n) = z.name_for_index(i) else { continue };
                if wanted(n) && !n.ends_with('/') {
                    files.insert(n.replace('\\', "/"), (ji as u16, i as u32));
                }
            }
            archives.push(z);
        }
        Ok(Sources { archives, files })
    }

/// Read a file using a (possibly thread-local) set of archive handles.
    pub fn read_with(&self, arcs: &mut [Archive], path: &str) -> Option<Vec<u8>> {
        let &(ji, ei) = self.files.get(path)?;
        let mut e = arcs[ji as usize].by_index(ei as usize).ok()?;
        let mut v = Vec::with_capacity(e.size() as usize);
        e.read_to_end(&mut v).ok()?;
        Some(v)
    }

    pub fn handles(&self) -> Vec<Archive> {
        self.archives.clone()
    }
}
