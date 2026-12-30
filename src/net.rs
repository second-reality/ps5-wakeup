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

/// Replace the control characters of a text received from the network: a
/// terminal would obey them.
pub(crate) fn printable(text: &str) -> String {
    text.replace(char::is_control, " ")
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

    #[test]
    fn control_characters_are_replaced() {
        assert_eq!(printable("PS5\x1b[31m\r\n\u{9b}é"), "PS5 [31m   é");
    }
}
