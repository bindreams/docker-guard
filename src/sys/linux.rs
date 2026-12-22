use std::io;

use crate::accept::AcceptOutcome;

const ENOMEM: i32 = 12;
const ENFILE: i32 = 23;
const EMFILE: i32 = 24;
const ENOBUFS: i32 = 105;

pub fn accept_outcome(error: &io::Error) -> AcceptOutcome {
    match error.raw_os_error() {
        Some(ENOMEM | ENFILE | EMFILE | ENOBUFS) => AcceptOutcome::WaitForRoom,
        _ => AcceptOutcome::of_kind(error.kind()),
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod linux_tests;
