//! Loading a `.procreate` archive without holding all of it in memory.
//!
//! Most of a large archive is often timelapse video, which is never decoded.
//! [`SparseFile::fetch`] reads the zip index, then only the byte ranges of
//! the entries needed to decode the document.

pub use crate::error::SilicaError as Error;
use crate::{error::SilicaError, limits, types::file::ProcreateFile};
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use zip::ZipArchive;

/// Read from the end of the file first. Covers the end-of-central-directory
/// record even behind the longest comment a zip can have (64 KiB).
const TAIL_BYTES: u64 = 128 * 1024;
/// Size of the first extra read if the index starts before the tail.
const INITIAL_INDEX_READ: u64 = 1024 * 1024;
/// Most bytes read looking for a zip index before giving up on the file.
const MAX_INDEX_BYTES: u64 = 64 * 1024 * 1024;
/// Needed entries at most this far apart are read together.
const MAX_MERGE_GAP: u64 = 64 * 1024;
/// Largest single read, to keep temporary buffers small.
const MAX_READ: u64 = 8 * 1024 * 1024;
/// Fixed-size part of a zip local file header.
const LOCAL_HEADER_BYTES: u64 = 30;

const NOTHING_MISSING: u64 = u64::MAX;

/// A file with only some of its bytes in memory, at their original offsets.
#[derive(Debug)]
pub struct SparseFile {
    len: u64,
    /// Non-overlapping, sorted by offset.
    segments: Vec<(u64, Vec<u8>)>,
    /// Offset of the first read that failed because its bytes aren't loaded.
    missing: AtomicU64,
}

impl SparseFile {
    /// Load the parts of a `.procreate` archive that decoding it needs.
    ///
    /// `fetch` reads one byte range of the file, which is `len` bytes long.
    /// The document and every tile of its layers, masks and composite are
    /// loaded; anything else, such as video, is left out.
    pub async fn fetch(
        len: u64,
        fetch: impl AsyncFn(Range<u64>) -> Result<Vec<u8>, SilicaError>,
    ) -> Result<Self, SilicaError> {
        limits::check_archive_size(len)?;
        let mut file = Self {
            len,
            segments: Vec::new(),
            missing: AtomicU64::new(NOTHING_MISSING),
        };
        file.load(len.saturating_sub(TAIL_BYTES)..len, &fetch).await?;

        // The zip parser finds the index by itself. Whenever it reads bytes
        // that aren't loaded yet, load them and start over.
        let mut index_read = INITIAL_INDEX_READ;
        let entries = loop {
            let entries = Entry::list(&file);
            let missing = file.missing.swap(NOTHING_MISSING, Ordering::Relaxed);
            if missing == NOTHING_MISSING {
                break entries?;
            }
            if file.loaded_bytes() + index_read > MAX_INDEX_BYTES {
                return Err(SilicaError::ResourceLimitExceeded {
                    resource: "zip index",
                    limit: MAX_INDEX_BYTES,
                    actual: file.loaded_bytes() + index_read,
                });
            }
            file.load(missing..missing.saturating_add(index_read), &fetch)
                .await?;
            index_read *= 2;
        };

        if let Some(document) = entries.iter().find(|e| e.name == "Document.archive") {
            if document.compressed_size > limits::MAX_DOCUMENT_ARCHIVE_BYTES {
                return Err(SilicaError::ResourceLimitExceeded {
                    resource: "Document.archive",
                    limit: limits::MAX_DOCUMENT_ARCHIVE_BYTES,
                    actual: document.compressed_size,
                });
            }
            file.load(document.span.clone(), &fetch).await?;
        }
        let info = ProcreateFile::from_archive(&mut ZipArchive::new(file.reader())?)?;

        let directories = info.tile_directories();
        let mut spans: Vec<Range<u64>> = Vec::new();
        // `entries` is sorted by offset.
        for entry in &entries {
            let is_tile = entry
                .name
                .split_once('/')
                .is_some_and(|(directory, _)| directories.contains(directory));
            if !is_tile {
                continue;
            }
            match spans.last_mut() {
                Some(last) if entry.span.start <= last.end.saturating_add(MAX_MERGE_GAP) => {
                    last.end = last.end.max(entry.span.end);
                }
                _ => spans.push(entry.span.clone()),
            }
        }
        for span in spans {
            file.load(span, &fetch).await?;
        }
        Ok(file)
    }

    /// Length of the whole file, including the parts not in memory.
    pub fn file_len(&self) -> u64 {
        self.len
    }

    /// How many bytes of the file are in memory.
    pub fn loaded_bytes(&self) -> u64 {
        self.segments.iter().map(|(_, data)| data.len() as u64).sum()
    }

    /// Read the file as if it were whole. Reading a part that wasn't loaded
    /// is an error.
    pub fn reader(&self) -> SparseReader<'_> {
        SparseReader { file: self, pos: 0 }
    }

    /// Fetch whatever part of `range` isn't in memory yet.
    async fn load(
        &mut self,
        range: Range<u64>,
        fetch: &impl AsyncFn(Range<u64>) -> Result<Vec<u8>, SilicaError>,
    ) -> Result<(), SilicaError> {
        let end = range.end.min(self.len);
        let mut pos = range.start;
        while pos < end {
            let next = self.segments.partition_point(|(start, _)| *start <= pos);
            if let Some((start, data)) = next.checked_sub(1).map(|i| &self.segments[i])
                && pos < start + data.len() as u64
            {
                pos = start + data.len() as u64;
                continue;
            }
            let gap_end = self.segments.get(next).map_or(end, |(start, _)| end.min(*start));
            let read_end = gap_end.min(pos + MAX_READ);
            let data = fetch(pos..read_end).await?;
            if data.len() as u64 != read_end - pos {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            self.segments.insert(next, (pos, data));
            pos = read_end;
        }
        Ok(())
    }
}

/// Where an archive entry lies in the file.
struct Entry {
    name: String,
    compressed_size: u64,
    /// The entry's local header and data.
    span: Range<u64>,
}

impl Entry {
    /// Every entry in the archive, sorted by offset.
    fn list(file: &SparseFile) -> Result<Vec<Self>, SilicaError> {
        let archive = ZipArchive::new(file.reader())?;
        let mut entries = (0..archive.len())
            .map(|index| {
                let entry = archive.by_index_data(index)?;
                let start = entry.header_start();
                let min_len = LOCAL_HEADER_BYTES
                    .saturating_add(entry.name_raw().len() as u64)
                    .saturating_add(entry.compressed_size());
                Ok(Self {
                    name: entry.name()?.into_owned(),
                    compressed_size: entry.compressed_size(),
                    span: start..start.saturating_add(min_len),
                })
            })
            .collect::<Result<Vec<_>, SilicaError>>()?;
        entries.sort_by_key(|entry| entry.span.start);

        // The local header's extra field can be any length up to 64 KiB, and
        // only the header itself says how long. Allow for it by extending
        // each entry towards the next one.
        let mut next = archive.central_directory_start();
        for entry in entries.iter_mut().rev() {
            let start = entry.span.start;
            let max_end = entry.span.end.saturating_add(u64::from(u16::MAX));
            entry.span.end = entry.span.end.max(next.min(max_end));
            next = start;
        }
        Ok(entries)
    }
}

/// Reads a [`SparseFile`]. Cheap to clone.
#[derive(Clone, Debug)]
pub struct SparseReader<'a> {
    file: &'a SparseFile,
    pos: u64,
}

impl Read for SparseReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.file.len {
            return Ok(0);
        }
        let segments = &self.file.segments;
        let next = segments.partition_point(|(start, _)| *start <= self.pos);
        let loaded = next
            .checked_sub(1)
            .and_then(|i| {
                let (start, data) = &segments[i];
                data.get(usize::try_from(self.pos - start).ok()?..)
            })
            .unwrap_or_default();
        if loaded.is_empty() {
            // Keep the first failure; the parser may carry on after it.
            let _ = self.file.missing.compare_exchange(
                NOTHING_MISSING,
                self.pos,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            return Err(io::Error::other(format!(
                "byte {} of the archive was not loaded",
                self.pos
            )));
        }
        let len = loaded.len().min(buf.len());
        buf[..len].copy_from_slice(&loaded[..len]);
        self.pos += len as u64;
        Ok(len)
    }
}

impl Seek for SparseReader<'_> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let pos = match from {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::End(offset) => self.file.len.checked_add_signed(offset),
            SeekFrom::Current(offset) => self.pos.checked_add_signed(offset),
        };
        self.pos = pos.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}
