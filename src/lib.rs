//! A proxy in front of the Docker socket that lets a client make exactly the requests its policy file lists.

pub mod accept;
mod causes;
pub mod docker;
pub mod engine;
pub mod health;
pub mod log;
pub mod policy;
pub mod reply;
pub mod request;
pub mod server;
mod sys;

pub use causes::with_causes;
pub use sys::stop_signal;

#[cfg(test)]
fn main() {
    skuld::run_all();
}
