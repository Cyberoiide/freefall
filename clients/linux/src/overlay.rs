//! Fork: events for the on-screen overlay (`packaging/sway/freefall-overlay`),
//! one JSON object per datagram to `$XDG_RUNTIME_DIR/freefall-overlay.sock`.
//! Sends never block and are dropped when no overlay runs.

use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;

pub fn socket_path() -> Option<PathBuf> {
    // A private overlay socket for a test client next to the installed one.
    if let Some(p) = std::env::var_os("FREEFALL_OVERLAY_SOCK") {
        return Some(PathBuf::from(p));
    }
    std::env::var_os("XDG_RUNTIME_DIR").map(|d| PathBuf::from(d).join("freefall-overlay.sock"))
}

pub struct Sink {
    sock: UnixDatagram,
    path: PathBuf,
}

impl Sink {
    pub fn new() -> Option<Sink> {
        let sock = UnixDatagram::unbound().ok()?;
        sock.set_nonblocking(true).ok()?;
        Some(Sink {
            sock,
            path: socket_path()?,
        })
    }

    /// Whether an overlay took it (false: none is listening).
    pub fn send(&self, v: &serde_json::Value) -> bool {
        self.sock.send_to(v.to_string().as_bytes(), &self.path).is_ok()
    }
}

/// The session's `notify` hook.
pub fn notifier() -> Option<Box<dyn FnMut(serde_json::Value) -> bool>> {
    let sink = Sink::new()?;
    Some(Box::new(move |v| {
        // The agent put the pointer there: the takeover estimate follows (MYS-408).
        if matches!(v["ev"].as_str(), Some("move" | "click"))
            && let (Some(x), Some(y)) = (v["x"].as_f64(), v["y"].as_f64())
        {
            crate::takeover::anchor(x, y);
        }
        sink.send(&v)
    }))
}
