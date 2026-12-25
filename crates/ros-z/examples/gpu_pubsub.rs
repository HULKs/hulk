//! Camera-free, cross-process GPU transport check. Run on the Orin:
//! cargo run -p ros-z --features gpu --example gpu_pubsub

#[cfg(target_os = "linux")]
#[path = "gpu_pubsub/linux.rs"]
mod linux;

#[cfg(target_os = "linux")]
use linux::main;

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("gpu_pubsub requires Linux with CUDA and POSIX file descriptor sharing.");
    std::process::ExitCode::FAILURE
}
