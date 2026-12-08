//! Whether `-v` asks for more detail, for the whole process. The logger of
//! <https://github.com/jkuball/presswerk/issues/129> replaces this switch.

use std::sync::atomic::{AtomicBool, Ordering};

static VERBOSE: AtomicBool = AtomicBool::new(false);

/// Show more detail from now on, or stop showing it.
pub fn set_verbose(verbose: bool) {
    VERBOSE.store(verbose, Ordering::Relaxed);
}

/// Whether to show more detail.
#[must_use]
pub fn verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}
