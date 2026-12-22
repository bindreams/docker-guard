//! The proxy in front of this machine's Docker, on Linux.

#[cfg(target_os = "linux")]
#[path = "real_docker/containers.rs"]
mod containers;
#[cfg(target_os = "linux")]
#[path = "real_docker/through_the_proxy.rs"]
mod through_the_proxy;

fn main() {
    skuld::run_all();
}
