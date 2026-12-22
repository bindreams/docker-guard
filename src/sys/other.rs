use std::io;

use crate::accept::AcceptOutcome;

pub fn accept_outcome(error: &io::Error) -> AcceptOutcome {
    AcceptOutcome::of_kind(error.kind())
}
