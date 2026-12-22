//! What the proxy does on Linux only.

#[cfg(target_os = "linux")]
#[path = "server_linux/descriptors.rs"]
mod descriptors;

fn main() {
    skuld::run_all();
}
