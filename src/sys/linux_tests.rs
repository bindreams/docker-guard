use std::io::ErrorKind;

use super::*;

#[skuld::test]
fn accept_outcomes() {
    // The numbers are those of `asm-generic/errno-base.h` and `asm-generic/errno.h`.
    for (name, number, expected) in [
        ("EMFILE", 24, AcceptOutcome::WaitForRoom),
        ("ENOMEM", 12, AcceptOutcome::WaitForMachine),
        ("ENFILE", 23, AcceptOutcome::WaitForMachine),
        ("ENOBUFS", 105, AcceptOutcome::WaitForMachine),
    ] {
        let error = io::Error::from_raw_os_error(number);
        assert_eq!(accept_outcome(&error), expected, "{name}: {error}");
    }
    for (name, number) in [
        ("ENONET", 64),
        ("EPROTO", 71),
        ("ENOPROTOOPT", 92),
        ("EOPNOTSUPP", 95),
        ("ENETDOWN", 100),
        ("ENETUNREACH", 101),
        ("EHOSTDOWN", 112),
        ("EHOSTUNREACH", 113),
    ] {
        let error = io::Error::from_raw_os_error(number);
        assert_eq!(accept_outcome(&error), AcceptOutcome::Retry, "{name}: {error}");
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
    let asked = health_ask(&name, Duration::from_millis(50));
    assert!(matches!(asked, Err(HealthAskError::NoAnswer)), "{asked:?}");
}
