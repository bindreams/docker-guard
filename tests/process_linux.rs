//! `serve` and `health` of the built binary, which work on Linux only.

#[cfg(target_os = "linux")]
#[path = "process_linux/health.rs"]
mod health;
#[cfg(target_os = "linux")]
#[path = "process_linux/program.rs"]
mod program;
#[cfg(target_os = "linux")]
#[path = "process_linux/serve.rs"]
mod serve;

fn main() {
    skuld::run_all();
}
