//! A proxy in front of the Docker socket that lets a client make exactly the requests its policy file lists.

pub mod policy;
pub mod request;

#[cfg(test)]
fn main() {
    skuld::run_all();
}
