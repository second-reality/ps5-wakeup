//! What the protocols have in common.

use std::io::{self, ErrorKind};

/// Whether receiving failed only because there is no answer yet: go on until
/// the deadline.
pub(crate) fn no_answer_yet(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::WouldBlock
            | ErrorKind::TimedOut
            // The process was suspended then resumed.
            | ErrorKind::Interrupted
            // Windows tells this way that nothing listened on the port when
            // the last request was sent. The next one may be answered.
            | ErrorKind::ConnectionReset
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_without_answer() {
        assert!(no_answer_yet(&ErrorKind::WouldBlock.into()));
        assert!(no_answer_yet(&ErrorKind::ConnectionReset.into()));
        assert!(!no_answer_yet(&ErrorKind::PermissionDenied.into()));
    }
}
