use std::io::{self, Read, Write};

use anyhow::{Result, ensure};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

pub(super) const MAGIC: &[u8] = b"TRUSTLIB\x01\0";
pub(super) const MAX_BYTES: u64 = 512 * 1024 * 1024;
pub(super) const MAX_BLOB: u64 = 100 * 1024 * 1024;
pub(super) const MAX_MANIFEST: usize = 8 * 1024 * 1024;
pub(super) const MAX_ROW: usize = 8 * 1024 * 1024;
pub(super) const MAX_ROWS: usize = 500_000;
pub(super) const MAX_OBJECTS: usize = 20_000;

/// All read/write paths count bytes. Format: magic, length-prefixed manifest,
/// one stream of length-prefixed rows per known table (0 ends a table),
/// then the manifest's sorted, distinct originals in binary, then checksum.
/// File names, SQL statements and schemas cannot be supplied by the file.
pub(super) struct Wire<T> {
    inner: T,
    hash: Sha256,
    count: u64,
}

impl<T> Wire<T> {
    pub(super) fn new(inner: T) -> Self {
        Self {
            inner,
            hash: Sha256::new(),
            count: 0,
        }
    }

    fn bounded(&self, len: usize) -> io::Result<usize> {
        if self.count >= MAX_BYTES && len > 0 {
            return Err(io::Error::other(
                "Portable library exceeds the 512 MiB limit",
            ));
        }
        Ok(len.min((MAX_BYTES - self.count) as usize))
    }

    fn account(&mut self, data: &[u8]) {
        self.count += data.len() as u64;
        self.hash.update(data);
    }
}

impl<T: Read> Read for Wire<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.bounded(buf.len())?;
        let read = self.inner.read(&mut buf[..n])?;
        self.account(&buf[..read]);
        Ok(read)
    }
}

impl<T: Write> Write for Wire<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.bounded(buf.len())?;
        let written = self.inner.write(&buf[..n])?;
        self.account(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<T: Write> Wire<T> {
    pub(super) fn put(&mut self, value: &impl Serialize, max: usize) -> Result<()> {
        let value = serde_json::to_vec(value)?;
        ensure!(
            value.len() <= max,
            "Portable library record exceeds the size limit"
        );
        self.write_all(&u32::try_from(value.len())?.to_le_bytes())?;
        self.write_all(&value)?;
        Ok(())
    }

    pub(super) fn end_rows(&mut self) -> Result<()> {
        self.write_all(&0u32.to_le_bytes())?;
        Ok(())
    }

    pub(super) fn finish_write(mut self) -> Result<String> {
        self.write_all(&self.hash.clone().finalize())?;
        self.flush()?;
        Ok(format!("{:x}", self.hash.finalize()))
    }
}

impl<T: Read> Wire<T> {
    pub(super) fn get<J: DeserializeOwned>(&mut self, max: usize) -> Result<Option<J>> {
        let mut size = [0; 4];
        self.read_exact(&mut size)?;
        let size = u32::from_le_bytes(size) as usize;
        ensure!(
            size <= max,
            "Portable library record exceeds the size limit"
        );
        if size == 0 {
            return Ok(None);
        }
        let mut data = vec![0; size];
        self.read_exact(&mut data)?;
        Ok(Some(serde_json::from_slice(&data)?))
    }

    pub(super) fn finish_read(mut self) -> Result<String> {
        let expected = self.hash.clone().finalize();
        let mut footer = [0; 32];
        self.read_exact(&mut footer)?;
        ensure!(expected[..] == footer, "Portable library checksum mismatch");
        ensure!(
            self.inner.read(&mut [0])? == 0,
            "Trailing data in portable library"
        );
        Ok(format!("{:x}", self.hash.finalize()))
    }
}

/// Copy a precisely bounded stream and hash exactly the bytes written.
pub(super) fn copy_hash(
    input: impl Read,
    mut output: impl Write,
    limit: u64,
) -> Result<(u64, String)> {
    let mut input = input.take(limit);
    let mut hash = Sha256::new();
    let mut total = 0;
    let mut buf = [0; 32 * 1024];
    loop {
        let got = input.read(&mut buf)?;
        if got == 0 {
            break;
        }
        let bytes = &buf[..got];
        output.write_all(bytes)?;
        hash.update(bytes);
        total += got as u64;
    }
    Ok((total, format!("{:x}", hash.finalize())))
}
