//! What differs by platform. Each platform's module offers the same functions.

#[cfg(target_os = "linux")]
#[path = "sys/linux.rs"]
mod platform;
#[cfg(not(target_os = "linux"))]
#[path = "sys/other.rs"]
mod platform;

pub use platform::accept_outcome;
