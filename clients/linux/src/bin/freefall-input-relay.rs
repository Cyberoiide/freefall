//! Fork (MYS-408): reads /dev/input as a system service and tells the user's
//! Freefall client that the mouse or keys moved, never which key
//! (`freefall_linux::takeover`).

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(freefall_linux::takeover::relay_main());
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("freefall-input-relay runs on Linux only");
    std::process::exit(2);
}
