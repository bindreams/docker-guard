use std::io::ErrorKind;

use super::*;

#[skuld::test]
fn accept_outcomes() {
    for (name, number, expected) in [
        ("EMFILE", libc::EMFILE, AcceptOutcome::WaitForRoom),
        ("ENOMEM", libc::ENOMEM, AcceptOutcome::WaitForMachine),
        ("ENFILE", libc::ENFILE, AcceptOutcome::WaitForMachine),
        ("ENOBUFS", libc::ENOBUFS, AcceptOutcome::WaitForMachine),
        ("ENOSPC", libc::ENOSPC, AcceptOutcome::WaitForMachine),
        ("EPERM", libc::EPERM, AcceptOutcome::WaitForMachine),
        ("ENONET", libc::ENONET, AcceptOutcome::Retry),
        ("EPROTO", libc::EPROTO, AcceptOutcome::Retry),
        ("ENOPROTOOPT", libc::ENOPROTOOPT, AcceptOutcome::Retry),
        ("EOPNOTSUPP", libc::EOPNOTSUPP, AcceptOutcome::Retry),
        ("ENETDOWN", libc::ENETDOWN, AcceptOutcome::Retry),
        ("ENETUNREACH", libc::ENETUNREACH, AcceptOutcome::Retry),
        ("EHOSTDOWN", libc::EHOSTDOWN, AcceptOutcome::Retry),
        ("EHOSTUNREACH", libc::EHOSTUNREACH, AcceptOutcome::Retry),
        ("ENOSR", libc::ENOSR, AcceptOutcome::Retry),
        ("ESOCKTNOSUPPORT", libc::ESOCKTNOSUPPORT, AcceptOutcome::Retry),
        ("EPROTONOSUPPORT", libc::EPROTONOSUPPORT, AcceptOutcome::Retry),
        ("ETIMEDOUT", libc::ETIMEDOUT, AcceptOutcome::Retry),
        ("ECONNABORTED", libc::ECONNABORTED, AcceptOutcome::Retry),
        // The listener itself does not work.
        ("EBADF", libc::EBADF, AcceptOutcome::Fatal),
        ("EINVAL", libc::EINVAL, AcceptOutcome::Fatal),
        ("ENOTSOCK", libc::ENOTSOCK, AcceptOutcome::Fatal),
    ] {
        let error = io::Error::from_raw_os_error(number);
        assert_eq!(accept_outcome(&error), expected, "{name}: {error}");
    }
    // Without a number.
    for (kind, expected) in [
        (ErrorKind::ConnectionAborted, AcceptOutcome::Retry),
        (ErrorKind::ConnectionReset, AcceptOutcome::Retry),
        (ErrorKind::Interrupted, AcceptOutcome::Retry),
        (ErrorKind::PermissionDenied, AcceptOutcome::Fatal),
    ] {
        assert_eq!(accept_outcome(&kind.into()), expected, "{kind}");
    }
}

/// The queue of a proxy that does not accept is full, so the bound has to end the connect.
#[skuld::test]
async fn ask_is_bounded_from_its_connect() {
    let name = format!("docker-guard/test/{}/full", std::process::id());
    let _listener = health_listen(&name).unwrap();
    let mut queued = Vec::new();
    let full = loop {
        match UnixStream::connect(format!("\0{name}")).await {
            Ok(stream) => queued.push(stream),
            Err(error) => break error,
        }
    };
    assert_eq!(full.kind(), ErrorKind::WouldBlock, "after {}: {full}", queued.len());
    let asked = health_line(&name, Duration::from_millis(50));
    assert!(matches!(asked, Err(HealthAskError::NoAnswer)), "{asked:?}");
}
