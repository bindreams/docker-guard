use std::io::ErrorKind;

use super::*;

#[skuld::test]
fn accept_outcomes() {
    // The numbers are those of `asm-generic/errno-base.h` and `asm-generic/errno.h`.
    for (name, number) in [("ENOMEM", 12), ("ENFILE", 23), ("EMFILE", 24), ("ENOBUFS", 105)] {
        let error = io::Error::from_raw_os_error(number);
        assert_eq!(accept_outcome(&error), AcceptOutcome::WaitForRoom, "{name}: {error}");
    }
    for (kind, expected) in [
        (ErrorKind::ConnectionAborted, AcceptOutcome::Retry),
        (ErrorKind::ConnectionReset, AcceptOutcome::Retry),
        (ErrorKind::Interrupted, AcceptOutcome::Retry),
        (ErrorKind::PermissionDenied, AcceptOutcome::Fatal),
    ] {
        assert_eq!(accept_outcome(&kind.into()), expected, "{kind}");
    }
}
