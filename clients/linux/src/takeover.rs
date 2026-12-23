//! Fork (MYS-408): on Wayland your own mouse and keys take over from the
//! agent, and the overlay's companion follows the pointer.
//!
//! A Wayland client sees neither global input nor the pointer. A small system
//! service, `freefall-input-relay`, reads `/dev/input/event*` (it alone is in
//! the `input` group) and passes on only what the arbiter needs: the pointer
//! moved by (dx, dy), a button went down, a key went down (Esc or not), a
//! wheel turned. No key code leaves the relay, and nothing logs one. It
//! writes lines ([`Wire`]) to a socket only the user can open
//! (`/run/freefall-input.sock`, systemd socket activation, see
//! `packaging/sway/README.md`).
//!
//! The agent's own input never shows up there: the RemoteDesktop portal
//! (luminous) injects through wlroots' virtual pointer and keyboard, which
//! live inside sway and have no device node. uinput devices (ydotool, other
//! portals) do, under `/devices/virtual/input`: the relay skips them
//! ([`watched`]).
//!
//! The pointer is dead-reckoned from relative motion ([`Pointer`]): scaled
//! per device from sway's libinput settings, clamped to the outputs, and put
//! back where the agent moved it on every agent move ([`anchor`]).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use freefall_client_core::safety::UserEventKind;

pub const DEFAULT_SOCKET: &str = "/run/freefall-input.sock";

/// The relay's socket; `FREEFALL_INPUT_SOCK` names another (tests).
pub fn socket_path() -> std::path::PathBuf {
    std::env::var_os("FREEFALL_INPUT_SOCK")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_SOCKET.into())
        .into()
}

/// One line from the relay.
#[derive(Debug, Clone, PartialEq)]
pub enum Wire {
    /// `/dev/input/event{n}` is watched; `id` is sway's input identifier.
    Dev {
        n: u32,
        id: String,
    },
    /// Relative motion in 1000-dpi units (mouse counts, touchpad converted).
    Move {
        n: u32,
        dx: f64,
        dy: f64,
    },
    Down,
    /// A key went down; only whether it was Esc, never which key.
    Key {
        esc: bool,
    },
    Scroll,
}

impl Wire {
    pub fn line(&self) -> String {
        match self {
            Wire::Dev { n, id } => format!("dev {n} {id}\n"),
            Wire::Move { n, dx, dy } => format!("move {n} {dx:.2} {dy:.2}\n"),
            Wire::Down => "down\n".into(),
            Wire::Key { esc: true } => "esc\n".into(),
            Wire::Key { esc: false } => "key\n".into(),
            Wire::Scroll => "scroll\n".into(),
        }
    }

    pub fn parse(line: &str) -> Option<Wire> {
        let mut it = line.split_whitespace();
        let w = match it.next()? {
            "dev" => Wire::Dev {
                n: it.next()?.parse().ok()?,
                id: it.next()?.to_string(),
            },
            "move" => Wire::Move {
                n: it.next()?.parse().ok()?,
                dx: it.next()?.parse().ok().filter(|v: &f64| v.is_finite())?,
                dy: it.next()?.parse().ok().filter(|v: &f64| v.is_finite())?,
            },
            "down" => Wire::Down,
            "esc" => Wire::Key { esc: true },
            "key" => Wire::Key { esc: false },
            "scroll" => Wire::Scroll,
            _ => return None,
        };
        Some(w)
    }

    /// What the core arbiter sees (`Dev` is bookkeeping only).
    pub fn user_kind(&self) -> Option<UserEventKind> {
        match self {
            Wire::Dev { .. } => None,
            Wire::Move { .. } => Some(UserEventKind::MouseMove),
            Wire::Down => Some(UserEventKind::MouseDown),
            Wire::Key { esc } => Some(UserEventKind::KeyDown { escape: *esc }),
            Wire::Scroll => Some(UserEventKind::Scroll),
        }
    }
}

// ------------------------------------------------------------ devices

/// One block of `/proc/bus/input/devices`.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    /// The `N` of its `eventN` handler.
    pub n: u32,
    pub name: String,
    pub bus: u16,
    pub vendor: u16,
    pub product: u16,
    pub sysfs: String,
}

impl Device {
    /// sway's identifier ("vendor:product:name", decimal, spaces to `_`),
    /// so the client can look up the device's libinput settings.
    pub fn sway_id(&self) -> String {
        format!(
            "{}:{}:{}",
            self.vendor,
            self.product,
            self.name.trim().replace(' ', "_")
        )
    }
}

pub fn devices(proc_text: &str) -> Vec<Device> {
    proc_text
        .split("\n\n")
        .filter_map(|block| {
            let mut d = Device {
                n: u32::MAX,
                name: String::new(),
                bus: 0,
                vendor: 0,
                product: 0,
                sysfs: String::new(),
            };
            for line in block.lines() {
                if let Some(rest) = line.strip_prefix("I: ") {
                    for kv in rest.split_whitespace() {
                        let hex = |v: &str| u16::from_str_radix(v, 16).unwrap_or(0);
                        match kv.split_once('=') {
                            Some(("Bus", v)) => d.bus = hex(v),
                            Some(("Vendor", v)) => d.vendor = hex(v),
                            Some(("Product", v)) => d.product = hex(v),
                            _ => {}
                        }
                    }
                } else if let Some(rest) = line.strip_prefix("N: Name=") {
                    d.name = rest.trim_matches('"').to_string();
                } else if let Some(rest) = line.strip_prefix("S: Sysfs=") {
                    d.sysfs = rest.to_string();
                } else if let Some(rest) = line.strip_prefix("H: Handlers=") {
                    if let Some(n) = rest
                        .split_whitespace()
                        .find_map(|h| h.strip_prefix("event")?.parse().ok())
                    {
                        d.n = n;
                    }
                }
            }
            (d.n != u32::MAX).then_some(d)
        })
        .collect()
}

const BUS_VIRTUAL: u16 = 0x06;

/// The agent-input filter. Only physical devices count as the user: uinput
/// devices (a portal or tool that injects through the kernel) sit under
/// `/devices/virtual/input` or on the virtual bus. Not all of
/// `/devices/virtual`: real Bluetooth mice and keyboards are under its
/// `misc/uhid`. The luminous portal the fork uses injects inside sway and
/// never appears here at all.
pub fn watched(d: &Device) -> bool {
    d.bus != BUS_VIRTUAL && !d.sysfs.starts_with("/devices/virtual/input/")
}

/// The uid of the seat's active session, from logind's
/// `/run/systemd/seats/seat0` (`ACTIVE_UID=1000`). None when no session is
/// active.
pub fn active_uid(text: &str) -> Option<u32> {
    text.lines()
        .find_map(|l| l.strip_prefix("ACTIVE_UID=")?.trim().parse().ok())
}

// ------------------------------------------------------------ events

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_REL: u16 = 2;
pub const EV_ABS: u16 = 3;
const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;
const KEY_ESC: u16 = 1;
const BTN_MOUSE: std::ops::RangeInclusive<u16> = 0x110..=0x117; // BTN_LEFT..BTN_TASK
const BTN_ALL: std::ops::RangeInclusive<u16> = 0x100..=0x15f; // BTN_MISC..BTN_GEAR_UP
const BTN_TOUCH: u16 = 0x14a;
const BTN_TOOL_MULTI: [u16; 4] = [0x14d, 0x14e, 0x14f, 0x148]; // double, triple, quad, quint tap
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const REL_WHEELS: [u16; 4] = [6, 8, 11, 12]; // HWHEEL, WHEEL and their hi-res
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;

/// One device's kernel events to [`Wire`] lines: motion summed per frame
/// (`SYN_REPORT`), touchpad positions turned into deltas while a finger is
/// down, two or more fingers as a scroll. Key releases and repeats say
/// nothing.
#[derive(Debug, Clone)]
pub struct Mapper {
    n: u32,
    /// 1000-dpi units per absolute unit, per axis (touchpads).
    per_unit: Option<(f64, f64)>,
    rel: (f64, f64),
    scroll: bool,
    touch: bool,
    /// The `BTN_TOOL_*TAP` that is down (two or more fingers), else 0.
    fingers: u16,
    abs: [Option<i32>; 2],
    last: [Option<i32>; 2],
}

impl Mapper {
    /// `res`: the touchpad's ABS_X / ABS_Y resolution (units per mm), when it has one.
    pub fn new(n: u32, res: Option<(i32, i32)>) -> Mapper {
        let per = |r: i32| 1000.0 / 25.4 / r as f64;
        Mapper {
            n,
            per_unit: res.filter(|(x, y)| *x > 0 && *y > 0).map(|(x, y)| (per(x), per(y))),
            rel: (0.0, 0.0),
            scroll: false,
            touch: false,
            fingers: 0,
            abs: [None; 2],
            last: [None; 2],
        }
    }

    pub fn feed(&mut self, typ: u16, code: u16, value: i32, out: &mut Vec<Wire>) {
        match typ {
            EV_KEY if code == BTN_TOUCH => {
                self.touch = value != 0;
                self.last = [None; 2]; // a new touch starts from where the finger lands
                if value == 1 {
                    out.push(Wire::Down);
                }
            }
            EV_KEY if BTN_TOOL_MULTI.contains(&code) => {
                // From three fingers to two, the kernel says "double down"
                // before "triple up": only the tool that is down clears itself.
                if value != 0 {
                    self.fingers = code;
                } else if self.fingers == code {
                    self.fingers = 0;
                }
                // ABS_X / ABS_Y may now follow another finger: no jump.
                self.last = [None; 2];
            }
            EV_KEY if value != 1 => {} // release or autorepeat
            EV_KEY if BTN_MOUSE.contains(&code) => out.push(Wire::Down),
            EV_KEY if BTN_ALL.contains(&code) => {}
            EV_KEY => out.push(Wire::Key { esc: code == KEY_ESC }),
            EV_REL if code == REL_X => self.rel.0 += value as f64,
            EV_REL if code == REL_Y => self.rel.1 += value as f64,
            EV_REL if REL_WHEELS.contains(&code) => self.scroll = true,
            EV_ABS if code == ABS_X || code == ABS_Y => self.abs[code as usize] = Some(value),
            EV_SYN if code == SYN_REPORT => self.frame(out),
            EV_SYN if code == SYN_DROPPED => {
                self.rel = (0.0, 0.0);
                self.abs = [None; 2];
                self.last = [None; 2];
            }
            _ => {}
        }
    }

    fn frame(&mut self, out: &mut Vec<Wire>) {
        if let (true, Some(per)) = (self.touch, self.per_unit) {
            let scale = [per.0, per.1];
            for i in 0..2 {
                if let (Some(a), Some(l)) = (self.abs[i], self.last[i]) {
                    let d = (a - l) as f64 * scale[i];
                    if i == 0 { self.rel.0 += d } else { self.rel.1 += d }
                }
                if self.abs[i].is_some() {
                    self.last[i] = self.abs[i];
                }
            }
        }
        self.abs = [None; 2];
        if self.rel != (0.0, 0.0) {
            if self.fingers != 0 {
                self.scroll = true; // two fingers on a touchpad scroll
            } else {
                out.push(Wire::Move {
                    n: self.n,
                    dx: self.rel.0,
                    dy: self.rel.1,
                });
            }
        }
        if self.scroll {
            out.push(Wire::Scroll);
        }
        self.rel = (0.0, 0.0);
        self.scroll = false;
    }
}

// ------------------------------------------------------------ the pointer

/// Overlay pointer events, at most 30 a second.
pub const POINTER_EVERY: Duration = Duration::from_millis(33);

/// How sway turns a device's motion (1000-dpi units) into pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Accel {
    /// One gain: libinput's flat profile is exactly 1 + speed.
    Gain(f64),
    /// libinput's adaptive touchpad curve, times its speed setting's factor.
    Touchpad(f64),
}

/// libinput's touchpad_accel_profile_linear (filter-touchpad.c, 1.33):
/// the factor for a finger speed in mm/s at speed setting 0.
fn touchpad_factor(mm_s: f64) -> f64 {
    const THRESHOLD: f64 = 130.0;
    let f = if mm_s < 7.0 {
        (0.1 * mm_s + 0.3).min(0.9)
    } else if mm_s < THRESHOLD {
        0.9
    } else {
        let v = mm_s.min(4.0 * THRESHOLD);
        0.0025 * (v / THRESHOLD) * (v - THRESHOLD) + 0.9
    };
    f * 0.2968 // TP_MAGIC_SLOWDOWN
}

/// The finger speed over the last 10 ms of motion: closest to the real
/// pointer on the Dell's touchpad (median 29 px off over a 45 s capture,
/// against 148 px with one fixed gain).
const TOUCHPAD_WINDOW: Duration = Duration::from_millis(10);

/// One device's motion state.
#[derive(Debug, Clone)]
struct Track {
    accel: Accel,
    /// Recent (time, distance) of each motion line, for the finger speed.
    recent: std::collections::VecDeque<(Instant, f64)>,
    last_v: f64,
}

/// Where the pointer probably is: dead reckoning from relative motion.
#[derive(Debug, Clone)]
pub struct Pointer {
    pub x: f64,
    pub y: f64,
    bounds: [f64; 4],
    /// Per sway input identifier, from its libinput settings.
    by_id: HashMap<String, Accel>,
    dev: HashMap<u32, Track>,
    sent: Option<(Instant, (f64, f64))>,
}

impl Pointer {
    /// `bounds`: x0, y0, x1, y1 of the outputs; starts in the middle,
    /// unsent: the companion moves only once the pointer does.
    pub fn new(bounds: [f64; 4], by_id: HashMap<String, Accel>) -> Pointer {
        let (x, y) = ((bounds[0] + bounds[2]) / 2.0, (bounds[1] + bounds[3]) / 2.0);
        Pointer {
            x,
            y,
            bounds,
            by_id,
            dev: HashMap::new(),
            sent: Some((Instant::now(), (x, y))),
        }
    }

    pub fn dev(&mut self, n: u32, id: &str) {
        let accel = self.by_id.get(id).copied().unwrap_or(Accel::Gain(1.0));
        self.dev.insert(n, Track { accel, recent: Default::default(), last_v: 0.0 });
    }

    /// Motion of device `n`, `at` when its line arrived.
    pub fn moved(&mut self, n: u32, dx: f64, dy: f64, at: Instant) {
        let t = self.dev.entry(n).or_insert_with(|| Track {
            accel: Accel::Gain(1.0),
            recent: Default::default(),
            last_v: 0.0,
        });
        let g = match t.accel {
            Accel::Gain(g) => g,
            Accel::Touchpad(speed) => {
                // A pause (finger lifted) starts the speed from rest.
                if t.recent.back().is_some_and(|(p, _)| at.duration_since(*p) > Duration::from_millis(200)) {
                    t.recent.clear();
                    t.last_v = 0.0;
                }
                let d = dx.hypot(dy);
                t.recent.retain(|(p, _)| at.duration_since(*p) <= TOUCHPAD_WINDOW);
                t.recent.push_back((at, d));
                let span = at.duration_since(t.recent[0].0).as_secs_f64().max(0.007);
                let v = if t.recent.len() > 1 {
                    t.recent.iter().skip(1).map(|r| r.1).sum::<f64>() / span
                } else {
                    d / 0.01
                } * 25.4
                    / 1000.0; // 1000-dpi units/s to mm/s
                // libinput averages the factor from the last speed to this one (Simpson's rule).
                let (a, b) = (t.last_v, v);
                t.last_v = v;
                speed * (touchpad_factor(a) + touchpad_factor(b) + 4.0 * touchpad_factor((a + b) / 2.0)) / 6.0
            }
        };
        self.put(self.x + dx * g, self.y + dy * g);
    }

    pub fn put(&mut self, x: f64, y: f64) {
        let [x0, y0, x1, y1] = self.bounds;
        self.x = x.clamp(x0, (x1 - 1.0).max(x0));
        self.y = y.clamp(y0, (y1 - 1.0).max(y0));
    }

    /// The position to send now, when it changed and the last one is old enough.
    pub fn due(&mut self, now: Instant) -> Option<(f64, f64)> {
        let at = (self.x.round(), self.y.round());
        match self.sent {
            Some((_, p)) if (p.0.round(), p.1.round()) == at => None,
            Some((t, _)) if now.duration_since(t) < POINTER_EVERY => None,
            _ => {
                self.sent = Some((now, at));
                Some(at)
            }
        }
    }
}

/// Acceleration per device from `swaymsg -r -t get_inputs`: 1 + speed for
/// pointers (exact for the flat profile) and flat touchpads, libinput's
/// curve for adaptive touchpads (its default).
pub fn gains(inputs_json: &str) -> HashMap<String, Accel> {
    let Ok(serde_json::Value::Array(list)) = serde_json::from_str(inputs_json) else {
        return HashMap::new();
    };
    list.iter()
        .filter_map(|d| {
            let id = d["identifier"].as_str()?;
            let speed = d["libinput"]["accel_speed"].as_f64().unwrap_or(0.0).clamp(-1.0, 1.0);
            let flat = d["libinput"]["accel_profile"].as_str() == Some("flat");
            let a = match d["type"].as_str()? {
                // libinput's speed_factor (filter-touchpad.c).
                "touchpad" if !flat => Accel::Touchpad((speed + 1.0).powf(2.38) * 0.95 + 0.05),
                "touchpad" | "pointer" => Accel::Gain((1.0 + speed).max(0.05)),
                _ => return None,
            };
            Some((id.to_string(), a))
        })
        .collect()
}

/// The box around the active outputs from `swaymsg -r -t get_outputs`.
pub fn bounds(outputs_json: &str) -> Option<[f64; 4]> {
    let serde_json::Value::Array(list) = serde_json::from_str(outputs_json).ok()? else {
        return None;
    };
    list.iter()
        .filter(|o| o["active"].as_bool() != Some(false))
        .filter_map(|o| {
            let r = &o["rect"];
            let (x, y) = (r["x"].as_f64()?, r["y"].as_f64()?);
            Some([x, y, x + r["width"].as_f64()?, y + r["height"].as_f64()?])
        })
        .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
        .filter(|b| b[2] > b[0] && b[3] > b[1])
}

static POINTER: std::sync::OnceLock<std::sync::Mutex<Pointer>> = std::sync::OnceLock::new();

/// The agent's input moved the real pointer here: put the estimate there.
/// Nothing happens before the monitor started.
pub fn anchor(x: f64, y: f64) {
    if let Some(p) = POINTER.get()
        && let Ok(mut p) = p.lock()
    {
        p.put(x, y);
    }
}

#[cfg(target_os = "linux")]
pub use linux::{relay_main, start};

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex};

    use freefall_client_core::safety::UserEvent;

    use crate::monitor::Signal;

    fn sway(what: &str) -> String {
        std::process::Command::new("swaymsg")
            .args(["-r", "-t", what])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    }

    /// The client side: a thread that reads the relay, feeds the session's
    /// arbiter and sends the overlay `pointer {x, y}`. Without a relay it
    /// says so once and keeps trying; the stop key still works.
    pub fn start(tx: Sender<Signal>) {
        let _ = std::thread::Builder::new()
            .name("freefall-takeover".into())
            .spawn(move || {
                let b = bounds(&sway("get_outputs")).unwrap_or([0.0, 0.0, 1920.0, 1080.0]);
                let pointer = POINTER.get_or_init(|| {
                    let mut p = Pointer::new(b, gains(&sway("get_inputs")));
                    // The devices as the relay names them, in case its `dev`
                    // lines never come (a relay older than this client).
                    let text = std::fs::read_to_string("/proc/bus/input/devices").unwrap_or_default();
                    for d in devices(&text) {
                        p.dev(d.n, &d.sway_id());
                    }
                    Mutex::new(p)
                });
                let sink = crate::overlay::Sink::new();
                let start = Instant::now();
                let path = socket_path();
                let mut told = false;
                loop {
                    let stream = match UnixStream::connect(&path) {
                        Ok(s) => s,
                        Err(err) => {
                            if !told {
                                eprintln!(
                                    "takeover: no input relay at {} ({err}); only the stop key stops the agent \
                                     (packaging/sway/README.md)",
                                    path.display()
                                );
                                told = true;
                            }
                            std::thread::sleep(Duration::from_secs(2));
                            continue;
                        }
                    };
                    told = false;
                    let _ = stream.set_read_timeout(Some(POINTER_EVERY));
                    let mut r = BufReader::new(stream);
                    let mut buf = Vec::new();
                    loop {
                        match r.read_until(b'\n', &mut buf) {
                            Ok(0) => break,
                            Ok(_) if buf.ends_with(b"\n") => {
                                let wire = std::str::from_utf8(&buf).ok().and_then(Wire::parse);
                                buf.clear();
                                let Some(wire) = wire else { continue };
                                if let Ok(mut p) = pointer.lock() {
                                    match &wire {
                                        Wire::Dev { n, id } => p.dev(*n, id),
                                        Wire::Move { n, dx, dy } => p.moved(*n, *dx, *dy, Instant::now()),
                                        _ => {}
                                    }
                                }
                                if let Some(kind) = wire.user_kind() {
                                    let e = UserEvent {
                                        kind,
                                        tag: 0,
                                        t: start.elapsed().as_secs_f64(),
                                    };
                                    if tx.send(Signal::User(e)).is_err() {
                                        return; // the session ended
                                    }
                                }
                            }
                            Ok(_) => {}
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                                ) => {}
                            Err(_) => break,
                        }
                        let due = pointer.lock().ok().and_then(|mut p| p.due(Instant::now()));
                        if let (Some((x, y)), Some(s)) = (due, sink.as_ref()) {
                            s.send(&serde_json::json!({ "ev": "pointer", "x": x, "y": y }));
                        }
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            });
    }

    // ------------------------------------------------------------ the relay

    /// Each client with its uid (SO_PEERCRED).
    type Clients = Arc<Mutex<Vec<(UnixStream, u32)>>>;
    type Watched = Arc<Mutex<BTreeMap<u32, String>>>;

    /// The seat's active uid, `u32::MAX` for none; refreshed every 250 ms.
    static ACTIVE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

    /// Send `line` to every client `to` accepts.
    fn broadcast(clients: &Clients, line: &str, to: impl Fn(u32) -> bool) {
        if let Ok(mut c) = clients.lock() {
            // A client that can not keep up is dropped; it connects again.
            c.retain_mut(|(s, uid)| !to(*uid) || s.write_all(line.as_bytes()).is_ok());
        }
    }

    /// Input goes only to the user whose session is in front: another user's
    /// key timing is theirs.
    fn in_front(uid: u32) -> bool {
        uid != u32::MAX && uid == ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn peer_uid(s: &UnixStream) -> Option<u32> {
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: SO_PEERCRED fills one ucred.
        let rc = unsafe {
            libc::getsockopt(
                s.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        (rc == 0).then_some(cred.uid)
    }

    /// The listening socket, from systemd (`LISTEN_FDS`).
    fn listener() -> Result<UnixListener, String> {
        let ours = std::env::var("LISTEN_PID").ok() == Some(std::process::id().to_string());
        if ours && std::env::var("LISTEN_FDS").ok().as_deref() == Some("1") {
            // SAFETY: systemd passed exactly one listening socket as fd 3.
            return Ok(unsafe { UnixListener::from_raw_fd(3) });
        }
        Err("no socket: systemd starts this from freefall-input.socket".into())
    }

    /// The touchpad's resolution on ABS_X and ABS_Y (EVIOCGABS).
    fn resolution(f: &std::fs::File) -> Option<(i32, i32)> {
        let res = |axis: u16| {
            let mut info: libc::input_absinfo = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of::<libc::input_absinfo>() as libc::c_ulong;
            let req = (2 << 30) | (size << 16) | ((b'E' as libc::c_ulong) << 8) | (0x40 + axis as libc::c_ulong);
            // SAFETY: EVIOCGABS fills one input_absinfo.
            let rc = unsafe { libc::ioctl(f.as_raw_fd(), req as _, &mut info) };
            (rc == 0).then_some(info.resolution)
        };
        Some((res(ABS_X)?, res(ABS_Y)?))
    }

    fn watch(d: Device, clients: Clients, watched: Watched) {
        let path = format!("/dev/input/event{}", d.n);
        // A device just plugged in is root's until udev gives it to `input`.
        let open = || std::fs::File::open(&path);
        let mut f = match open().or_else(|_| {
            std::thread::sleep(Duration::from_secs(1));
            open()
        }) {
            Ok(f) => f,
            Err(err) => {
                // Stays in `watched` (empty): tried again only once it comes back.
                eprintln!("freefall-input-relay: {path} ({}): {err}", d.name);
                return;
            }
        };
        let dev = Wire::Dev {
            n: d.n,
            id: d.sway_id(),
        }
        .line();
        if let Ok(mut w) = watched.lock() {
            w.insert(d.n, dev.clone());
        }
        broadcast(&clients, &dev, |_| true);
        eprintln!("freefall-input-relay: watching {path} ({})", d.name);
        let mut mapper = Mapper::new(d.n, resolution(&f));
        // struct input_event: a timeval, then u16 type, u16 code, i32 value.
        let size = std::mem::size_of::<libc::input_event>();
        let mut buf = vec![0u8; size * 64];
        let mut out = Vec::new();
        while let Ok(got) = f.read(&mut buf) {
            if got == 0 {
                break;
            }
            for ev in buf[..got - got % size].chunks_exact(size) {
                let tail = &ev[size - 8..];
                let typ = u16::from_ne_bytes([tail[0], tail[1]]);
                let code = u16::from_ne_bytes([tail[2], tail[3]]);
                let value = i32::from_ne_bytes([tail[4], tail[5], tail[6], tail[7]]);
                mapper.feed(typ, code, value, &mut out);
            }
            for w in out.drain(..) {
                broadcast(&clients, &w.line(), in_front);
            }
        }
        eprintln!("freefall-input-relay: {path} is gone");
        if let Ok(mut w) = watched.lock() {
            w.remove(&d.n);
        }
    }

    /// `freefall-input-relay`: watch every physical input device (new ones
    /// within 2 s) and tell every connected client what happened, never
    /// which key.
    pub fn relay_main() -> i32 {
        let l = match listener() {
            Ok(l) => l,
            Err(e) => {
                eprintln!("freefall-input-relay: {e}");
                return 2;
            }
        };
        let clients: Clients = Arc::default();
        let watched: Watched = Arc::default();
        // Not read per event: mice send about 1000 a second.
        std::thread::spawn(|| {
            loop {
                let text = std::fs::read_to_string("/run/systemd/seats/seat0").unwrap_or_default();
                ACTIVE.store(
                    active_uid(&text).unwrap_or(u32::MAX),
                    std::sync::atomic::Ordering::Relaxed,
                );
                std::thread::sleep(Duration::from_millis(250));
            }
        });
        let (c, w) = (clients.clone(), watched.clone());
        std::thread::spawn(move || {
            loop {
                let text = std::fs::read_to_string("/proc/bus/input/devices").unwrap_or_default();
                let found: Vec<Device> = devices(&text).into_iter().filter(super::watched).collect();
                if let Ok(mut m) = w.lock() {
                    m.retain(|n, line| !line.is_empty() || found.iter().any(|d| d.n == *n));
                }
                for d in found {
                    // Never overwrite: the value is the `dev` line a client
                    // gets when it connects (watch() fills it in).
                    let fresh = w.lock().is_ok_and(|mut m| {
                        let new = !m.contains_key(&d.n);
                        m.entry(d.n).or_default();
                        new
                    });
                    if fresh {
                        let (c, w) = (c.clone(), w.clone());
                        std::thread::spawn(move || watch(d, c, w));
                    }
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        });
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let Some(uid) = peer_uid(&s) else { continue };
            let _ = s.set_nonblocking(true);
            // Locked until the client is in: a `dev` line sent meanwhile waits
            // for it instead of getting lost.
            let Ok(mut c) = clients.lock() else { continue };
            let known: String = watched
                .lock()
                .map(|w| w.values().cloned().collect())
                .unwrap_or_default();
            if s.write_all(known.as_bytes()).is_ok() {
                c.push((s, uid));
            }
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROC: &str = "I: Bus=0011 Vendor=0001 Product=0001 Version=ab41
N: Name=\"AT Translated Set 2 keyboard\"
P: Phys=isa0060/serio0/input0
S: Sysfs=/devices/platform/i8042/serio0/input/input3
H: Handlers=sysrq kbd leds event3
B: EV=120013

I: Bus=0018 Vendor=04f3 Product=332d Version=0100
N: Name=\"VEN_04F3:00 04F3:332D Touchpad\"
S: Sysfs=/devices/pci0000:00/0000:00:15.1/i2c_designware.1/i2c-1/i2c-VEN_04F3:00/0018:04F3:332D.0001/input/input7
H: Handlers=event7 mouse1

I: Bus=0006 Vendor=2333 Product=6666 Version=0001
N: Name=\"ydotoold virtual device\"
S: Sysfs=/devices/virtual/input/input30
H: Handlers=sysrq kbd mouse3 event20

I: Bus=0003 Vendor=1234 Product=5678 Version=0001
N: Name=\"remote desktop pointer\"
S: Sysfs=/devices/virtual/input/input31
H: Handlers=mouse4 event21

I: Bus=0005 Vendor=046d Product=b023 Version=0015
N: Name=\"MX Master 3 Mouse\"
S: Sysfs=/devices/virtual/misc/uhid/0005:046D:B023.0007/input/input32
H: Handlers=mouse5 event22

I: Bus=0019 Vendor=0000 Product=0005 Version=0000
N: Name=\"Lid Switch\"
S: Sysfs=/devices/LNXSYSTM:00/LNXSYBUS:00/PNP0C0D:00/input/input0
H: Handlers=event0
";

    #[test]
    fn active_uid_reads_loginds_seat_file() {
        let seat = "# This is private data. Do not parse.\nIS_SEAT0=1\nACTIVE=4\nACTIVE_UID=1000\nUIDS=1000 1001\n";
        assert_eq!(active_uid(seat), Some(1000));
        assert_eq!(active_uid("IS_SEAT0=1\nCAN_TTY=1\n"), None); // greeter, no session in front
        assert_eq!(active_uid("ACTIVE_UID=\n"), None);
        assert_eq!(active_uid(""), None);
    }

    #[test]
    fn devices_parse_and_the_agents_virtual_ones_are_skipped() {
        let all = devices(PROC);
        assert_eq!(all.iter().map(|d| d.n).collect::<Vec<_>>(), [3, 7, 20, 21, 22, 0]);
        assert_eq!(all[0].sway_id(), "1:1:AT_Translated_Set_2_keyboard");
        // The identifier sway prints in get_inputs for the Dell's touchpad.
        assert_eq!(all[1].sway_id(), "1267:13101:VEN_04F3:00_04F3:332D_Touchpad");
        let kept: Vec<u32> = all.iter().filter(|d| watched(d)).map(|d| d.n).collect();
        assert_eq!(
            kept,
            [3, 7, 22, 0],
            "uinput devices are the agent's; a Bluetooth mouse (uhid) is yours"
        );
    }

    fn run(m: &mut Mapper, evs: &[(u16, u16, i32)]) -> Vec<Wire> {
        let mut out = Vec::new();
        for &(t, c, v) in evs {
            m.feed(t, c, v, &mut out);
        }
        out
    }

    const SYN: (u16, u16, i32) = (EV_SYN, 0, 0);

    #[test]
    fn keys_say_only_esc_or_not_and_releases_say_nothing() {
        let mut m = Mapper::new(3, None);
        let out = run(
            &mut m,
            &[
                (EV_KEY, 1, 1),
                SYN,
                (EV_KEY, 1, 0),
                SYN,
                (EV_KEY, 30, 1),
                (EV_KEY, 30, 2),
                (EV_KEY, 30, 0),
                SYN,
            ],
        );
        assert_eq!(out, [Wire::Key { esc: true }, Wire::Key { esc: false }]);
        assert_eq!(Wire::Key { esc: false }.line(), "key\n", "no key code on the wire");
        assert_eq!(
            Wire::Key { esc: true }.user_kind(),
            Some(UserEventKind::KeyDown { escape: true })
        );
    }

    #[test]
    fn mouse_motion_is_summed_per_frame_buttons_and_wheels_map() {
        let mut m = Mapper::new(8, None);
        let out = run(
            &mut m,
            &[
                (EV_REL, REL_X, 3),
                (EV_REL, REL_X, 2),
                (EV_REL, REL_Y, -1),
                SYN,
                (EV_KEY, 0x110, 1),
                SYN,
                (EV_KEY, 0x110, 0),
                SYN,
                (EV_REL, 8, -1),
                (EV_REL, 11, -120),
                SYN,
                SYN,
            ],
        );
        assert_eq!(
            out,
            [
                Wire::Move {
                    n: 8,
                    dx: 5.0,
                    dy: -1.0
                },
                Wire::Down,
                Wire::Scroll
            ],
            "one scroll for the wheel and its hi-res twin, nothing on an empty frame"
        );
        assert_eq!(Wire::Down.user_kind(), Some(UserEventKind::MouseDown));
        assert_eq!(Wire::Scroll.user_kind(), Some(UserEventKind::Scroll));
    }

    #[test]
    fn a_touchpad_moves_by_deltas_while_touched_and_scrolls_with_two_fingers() {
        // 10 units/mm on both axes: one unit is 1000 / 254 of a 1000-dpi count.
        let mut m = Mapper::new(7, Some((10, 10)));
        let u = 1000.0 / 254.0;
        let out = run(
            &mut m,
            &[
                (EV_ABS, ABS_X, 500),
                (EV_ABS, ABS_Y, 300),
                (EV_KEY, BTN_TOUCH, 1),
                SYN,
                (EV_ABS, ABS_X, 510),
                SYN,
                (EV_ABS, ABS_Y, 290),
                SYN,
                (EV_KEY, BTN_TOUCH, 0),
                SYN,
                // A new touch elsewhere is no jump.
                (EV_ABS, ABS_X, 900),
                (EV_ABS, ABS_Y, 100),
                (EV_KEY, BTN_TOUCH, 1),
                SYN,
                (EV_KEY, 0x14d, 1),
                (EV_ABS, ABS_Y, 200),
                SYN,
                (EV_ABS, ABS_Y, 210),
                SYN,
            ],
        );
        assert_eq!(
            out,
            [
                Wire::Down,
                Wire::Move {
                    n: 7,
                    dx: 10.0 * u,
                    dy: 0.0
                },
                Wire::Move {
                    n: 7,
                    dx: 0.0,
                    dy: -10.0 * u
                },
                Wire::Down,
                Wire::Scroll,
            ]
        );
        // Without a resolution (not a touchpad) absolute axes say nothing.
        let mut m = Mapper::new(9, None);
        assert!(
            run(
                &mut m,
                &[(EV_KEY, BTN_TOUCH, 1), (EV_ABS, ABS_X, 1), SYN, (EV_ABS, ABS_X, 9), SYN]
            ) == [Wire::Down]
        );
    }

    #[test]
    fn lifting_one_of_several_fingers_never_moves_the_pointer() {
        const DOUBLE: u16 = 0x14d;
        const TRIPLE: u16 = 0x14e;
        let mut m = Mapper::new(7, Some((10, 10)));
        run(
            &mut m,
            &[
                (EV_KEY, BTN_TOUCH, 1),
                (EV_KEY, TRIPLE, 1),
                (EV_ABS, ABS_X, 100),
                (EV_ABS, ABS_Y, 100),
                SYN,
            ],
        );
        // Three to two: still a scroll, though "triple up" comes last.
        run(&mut m, &[(EV_KEY, DOUBLE, 1), (EV_KEY, TRIPLE, 0), SYN]);
        run(&mut m, &[(EV_ABS, ABS_Y, 110), SYN]);
        assert_eq!(run(&mut m, &[(EV_ABS, ABS_Y, 120), SYN]), [Wire::Scroll]);
        // The first finger lifts: ABS_X jumps to the other one, 40 mm away.
        assert_eq!(run(&mut m, &[(EV_KEY, DOUBLE, 0), (EV_ABS, ABS_X, 500), SYN]), []);
        let out = run(&mut m, &[(EV_ABS, ABS_X, 510), SYN]);
        assert!(matches!(out[..], [Wire::Move { dx, .. }] if dx < 40.0), "{out:?}");
    }

    #[test]
    fn relay_lines_take_over_and_esc_twice_stops_in_the_core_arbiter() {
        use freefall_client_core::safety::{Decision, InputArbiter, UserEvent};
        let ev = |line: &str, t: f64| UserEvent {
            kind: Wire::parse(line).unwrap().user_kind().unwrap(),
            tag: 0,
            t,
        };
        let mut a = InputArbiter::new();
        assert_eq!(a.observe(ev("down", 0.0), true), Decision::Interrupt);
        assert_eq!(a.observe(ev("key", 0.1), true), Decision::Interrupt);
        assert_eq!(a.observe(ev("scroll", 0.2), true), Decision::Interrupt);
        assert_eq!(
            a.observe(ev("down", 0.3), false),
            Decision::Ignore,
            "idle agent: nothing to take over"
        );
        let moves: Vec<Decision> = (0..3)
            .map(|i| a.observe(ev("move 8 1 0", 1.0 + i as f64 * 0.01), true))
            .collect();
        assert_eq!(
            moves,
            [Decision::Ignore, Decision::Ignore, Decision::Interrupt],
            "a bump is not a takeover"
        );
        assert_eq!(a.observe(ev("esc", 5.0), false), Decision::Ignore);
        assert_eq!(a.observe(ev("esc", 5.2), false), Decision::KillAll);
    }

    #[test]
    fn wire_lines_round_trip_and_junk_is_dropped() {
        for w in [
            Wire::Dev {
                n: 7,
                id: "1267:13101:VEN_04F3:00_04F3:332D_Touchpad".into(),
            },
            Wire::Move {
                n: 7,
                dx: 1.5,
                dy: -2.25,
            },
            Wire::Down,
            Wire::Key { esc: true },
            Wire::Key { esc: false },
            Wire::Scroll,
        ] {
            assert_eq!(Wire::parse(&w.line()), Some(w.clone()), "{w:?}");
        }
        for junk in ["", "move 1 x 2", "move 1 NaN 0", "move 1 inf 0", "dev x id", "hello"] {
            assert_eq!(Wire::parse(junk), None, "{junk:?}");
        }
        assert_eq!(Wire::Dev { n: 1, id: "a".into() }.user_kind(), None);
    }

    #[test]
    fn the_pointer_scales_clamps_anchors_and_sends_30_a_second() {
        let inputs = r#"[
            {"identifier":"2:1:PS/2_Generic_Mouse","type":"pointer","libinput":{"accel_profile":"flat","accel_speed":-0.3}},
            {"identifier":"1267:13101:T","type":"touchpad","libinput":{"accel_speed":0.0}},
            {"identifier":"1:1:K","type":"keyboard"}]"#;
        let g = gains(inputs);
        assert!(matches!(g["2:1:PS/2_Generic_Mouse"], Accel::Gain(x) if (x - 0.7).abs() < 1e-9));
        assert_eq!(g["1267:13101:T"], Accel::Touchpad(1.0));
        assert!(!g.contains_key("1:1:K"));
        let outputs = r#"[{"name":"eDP-1","active":true,"rect":{"x":0,"y":0,"width":1920,"height":1200}},
                          {"name":"HDMI-A-1","active":false,"rect":{"x":0,"y":0,"width":0,"height":0}}]"#;
        let b = bounds(outputs).unwrap();
        assert_eq!(b, [0.0, 0.0, 1920.0, 1200.0]);
        assert_eq!(bounds("[]"), None);
        assert_eq!(bounds("nope"), None);

        let at = Instant::now();
        let mut p = Pointer::new(b, g);
        assert_eq!((p.x, p.y), (960.0, 600.0));
        assert_eq!(
            p.due(Instant::now() + POINTER_EVERY),
            None,
            "no jump before the pointer moves"
        );
        p.dev(8, "2:1:PS/2_Generic_Mouse");
        p.moved(8, 100.0, -10.0, at);
        assert!((p.x - 1030.0).abs() < 1e-9 && (p.y - 593.0).abs() < 1e-9);
        p.moved(99, 5000.0, 5000.0, at); // unknown device: gain 1, clamped to the output
        assert_eq!((p.x, p.y), (1919.0, 1199.0));

        let t0 = Instant::now() + POINTER_EVERY;
        assert_eq!(p.due(t0), Some((1919.0, 1199.0)));
        p.moved(99, -10.0, 0.0, at);
        assert_eq!(p.due(t0 + Duration::from_millis(10)), None, "too soon");
        assert_eq!(p.due(t0 + POINTER_EVERY), Some((1909.0, 1199.0)));
        assert_eq!(p.due(t0 + POINTER_EVERY * 3), None, "unchanged");
        p.put(400.0, 300.0); // the agent moved it
        assert_eq!((p.x, p.y), (400.0, 300.0));
        assert_eq!(p.due(t0 + POINTER_EVERY * 4), Some((400.0, 300.0)));
    }

    #[test]
    fn a_touchpad_follows_libinputs_curve_slow_moves_less_fast_moves_more() {
        // libinput 1.33's numbers: deceleration below 7 mm/s, the 0.9
        // plateau to 130 mm/s, then up to 4.8 at 520 mm/s and above.
        assert!((touchpad_factor(0.0) - 0.3 * 0.2968).abs() < 1e-9);
        assert!((touchpad_factor(50.0) - 0.9 * 0.2968).abs() < 1e-9);
        assert!((touchpad_factor(520.0) - 4.8 * 0.2968).abs() < 1e-9);
        assert_eq!(touchpad_factor(2000.0), touchpad_factor(520.0));
        let inputs = r#"[{"identifier":"T","type":"touchpad","libinput":{"accel_profile":"adaptive","accel_speed":0.0}},
                         {"identifier":"F","type":"touchpad","libinput":{"accel_profile":"flat","accel_speed":0.5}}]"#;
        let g = gains(inputs);
        assert_eq!(g["F"], Accel::Gain(1.5));
        // The same 400 units, in 8 ms steps: slowly (2 units a step), then fast (40).
        let run = |step: f64| {
            let mut p = Pointer::new([0.0, 0.0, 4000.0, 1000.0], g.clone());
            p.dev(7, "T");
            let t0 = Instant::now();
            for i in 0..(400.0 / step) as u32 {
                p.moved(7, step, 0.0, t0 + Duration::from_millis(8 * i as u64));
            }
            p.x - 2000.0
        };
        let (slow, fast) = (run(2.0), run(40.0));
        // 2 units / 8 ms is 6.35 mm/s; 40 / 8 ms is 127 mm/s, on the plateau.
        assert!(slow > 0.0 && slow < 0.9 * 0.2968 * 400.0, "slow {slow}");
        assert!((fast - 0.9 * 0.2968 * 400.0).abs() < 3.0, "fast {fast}");
    }
}
