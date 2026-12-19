//! Caps on how much an untrusted Procreate file can make us allocate.
//!
//! Sizes declared inside a zip are written by whoever made the file, so they
//! are checked before use and never trusted for the actual read.

use crate::error::SilicaError;
use std::io::Read;

/// Largest `.procreate` archive we will open.
pub const MAX_PROCREATE_ARCHIVE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Largest `Document.archive` plist we will read.
pub const MAX_DOCUMENT_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
/// Largest compressed tile chunk we will read.
pub const MAX_ENCODED_CHUNK_BYTES: u64 = 64 * 1024 * 1024;
/// Most memory reserved up front from a declared size. Larger entries grow
/// as they are actually read.
const MAX_INITIAL_READ_CAPACITY: u64 = 16 * 1024 * 1024;

/// Read at most `limit` bytes from `reader`.
///
/// `declared_size` is checked against `limit` first, then the read itself is
/// capped, so a reader that yields more than it declared still can't exceed
/// the limit.
pub fn read_bounded(
    reader: impl Read,
    declared_size: u64,
    resource: &'static str,
    limit: u64,
) -> Result<Vec<u8>, SilicaError> {
    let too_large = |actual| SilicaError::ResourceLimitExceeded {
        resource,
        limit,
        actual,
    };
    if declared_size > limit {
        return Err(too_large(declared_size));
    }

    // `declared_size <= MAX_INITIAL_READ_CAPACITY` fits in usize on every target.
    let capacity = declared_size.min(MAX_INITIAL_READ_CAPACITY) as usize;
    let mut bytes = Vec::with_capacity(capacity);
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    let actual = bytes.len() as u64;
    if actual > limit {
        return Err(too_large(actual));
    }
    Ok(bytes)
}

/// Fail if a whole archive is larger than [`MAX_PROCREATE_ARCHIVE_BYTES`].
pub fn check_archive_size(len: u64) -> Result<(), SilicaError> {
    if len > MAX_PROCREATE_ARCHIVE_BYTES {
        return Err(SilicaError::ResourceLimitExceeded {
            resource: "Procreate archive",
            limit: MAX_PROCREATE_ARCHIVE_BYTES,
            actual: len,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn is_limit_error(result: Result<Vec<u8>, SilicaError>, expected_actual: u64) -> bool {
        matches!(
            result,
            Err(SilicaError::ResourceLimitExceeded { actual, .. }) if actual == expected_actual
        )
    }

    #[test]
    fn reads_entry_within_limit() {
        let data = vec![7u8; 100];
        let bytes = read_bounded(Cursor::new(&data), 100, "test", 100).unwrap();
        assert_eq!(bytes, data);
    }

    #[test]
    fn rejects_oversized_declared_size_without_reading() {
        let result = read_bounded(Cursor::new(&[][..]), 101, "test", 100);
        assert!(is_limit_error(result, 101));
    }

    #[test]
    fn rejects_entry_larger_than_declared() {
        // Declares 10 bytes but yields far more than the limit.
        let data = vec![0u8; 10_000];
        let result = read_bounded(Cursor::new(&data), 10, "test", 100);
        assert!(is_limit_error(result, 101));
    }

    #[test]
    fn huge_declared_size_does_not_preallocate() {
        // A declared size at the limit must not reserve the whole limit.
        let bytes =
            read_bounded(Cursor::new(&[1u8, 2, 3][..]), u64::MAX, "test", u64::MAX).unwrap();
        assert_eq!(bytes, [1, 2, 3]);
    }

    #[test]
    fn archive_size_cap() {
        assert!(check_archive_size(MAX_PROCREATE_ARCHIVE_BYTES).is_ok());
        assert!(check_archive_size(MAX_PROCREATE_ARCHIVE_BYTES + 1).is_err());
    }
}
