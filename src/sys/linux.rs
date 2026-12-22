use std::io;

use crate::accept::AcceptOutcome;

const ENOMEM: i32 = 12;
const ENFILE: i32 = 23;
const EMFILE: i32 = 24;
const ENOBUFS: i32 = 105;

// Errors of the network on the new connection, which accept(2) says to retry after.
const ENONET: i32 = 64;
const EPROTO: i32 = 71;
const ENOPROTOOPT: i32 = 92;
const EOPNOTSUPP: i32 = 95;
const ENETDOWN: i32 = 100;
const ENETUNREACH: i32 = 101;
const EHOSTDOWN: i32 = 112;
const EHOSTUNREACH: i32 = 113;

pub fn accept_outcome(error: &io::Error) -> AcceptOutcome {
    match error.raw_os_error() {
        Some(ENOMEM | ENFILE | EMFILE | ENOBUFS) => AcceptOutcome::WaitForRoom,
        Some(ENONET | EPROTO | ENOPROTOOPT | EOPNOTSUPP | ENETDOWN | ENETUNREACH | EHOSTDOWN | EHOSTUNREACH) => {
            AcceptOutcome::Retry
        }
        _ => AcceptOutcome::of_kind(error.kind()),
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod linux_tests;
