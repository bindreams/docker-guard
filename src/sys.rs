//! What differs by platform. Each platform's module offers the same functions.

#[cfg(target_os = "linux")]
#[path = "sys/linux.rs"]
mod platform;
#[cfg(not(target_os = "linux"))]
#[path = "sys/other.rs"]
mod platform;

pub use platform::{HealthListener, Stream, accept_outcome, connect, health_line, health_listen, stop_signal};
