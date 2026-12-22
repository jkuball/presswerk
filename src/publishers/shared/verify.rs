//! Checking a write that a registry accepted but may not show yet.

use crate::publication::PublicationError;
use std::thread;
use std::time::Duration;

/// How long `publish` waits, one delay after another, for a registry to show what it accepted,
/// since some serve reads from a cache.
pub const VERIFY_DELAYS: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// Reads what a write left behind, again after each of `delays` as long as the write does not
/// show. Any other result, such as a conflict or an error, is final.
pub fn read_after_write<T>(
    delays: &[Duration],
    read: impl Fn() -> Result<T, PublicationError>,
    is_missing: impl Fn(&T) -> bool,
) -> Result<T, PublicationError> {
    for delay in delays {
        let found = read()?;
        if !is_missing(&found) {
            return Ok(found);
        }
        thread::sleep(*delay);
    }
    read()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn only_a_missing_write_is_read_again() {
        let reads = Cell::new(0);
        let read = |result: fn(usize) -> Result<bool, PublicationError>| {
            reads.set(0);
            read_after_write(
                &[Duration::ZERO; 3],
                || {
                    reads.set(reads.get() + 1);
                    result(reads.get())
                },
                |shown| !shown,
            )
        };

        assert!(read(|_| Ok(true)).unwrap());
        assert_eq!(reads.get(), 1);
        assert!(read(|read| Ok(read == 3)).unwrap());
        assert_eq!(reads.get(), 3);
        assert!(!read(|_| Ok(false)).unwrap());
        assert_eq!(reads.get(), 4);
        read(|_| Err(PublicationError::new("denied"))).unwrap_err();
        assert_eq!(reads.get(), 1);
    }
}
