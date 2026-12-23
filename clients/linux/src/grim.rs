//! Fork: full-screen frames on sway from `grim`, one fresh capture per frame.
//!
//! The PipeWire stream of xdg-desktop-portal-luminous can stop for good
//! (MYS-412): the client then kept sending its last frame, the brain was told
//! that its clicks changed nothing, and it clicked again.
//!
//! `grim` itself asks nobody, so the portal's consent is enforced here: only
//! the one screen the user shared, and only while the portal session is open.

use std::cell::RefCell;
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::pixels::PixelFormat;
use crate::portal::{SOURCE_MONITOR, Stream};
use crate::portal_dbus::{FrameSource, RawFrame};

/// A capture that hangs (the output is off) must not hold up a stop.
const TIMEOUT_S: &str = "1";

pub struct GrimFrames {
    /// The shared screen's sway output. By name: a screen plugged in later
    /// can move the shared one, and is never captured itself.
    output: String,
    /// Whether the portal session is still open.
    shared: Box<dyn Fn() -> bool>,
    last: RefCell<Option<RawFrame>>,
}

impl GrimFrames {
    /// `None` when this is not sway, the shared screen cannot be told for
    /// sure, or `grim` does not work: use PipeWire, and say so.
    pub fn start(stream: &Stream, shared: Box<dyn Fn() -> bool>) -> Option<GrimFrames> {
        std::env::var_os("SWAYSOCK")?;
        let first = run("swaymsg", &["-r", "-t", "get_outputs"])
            .and_then(|json| shared_output(stream, &json))
            .and_then(|output| shoot(&output).map(|f| (output, f)));
        match first {
            Ok((output, f)) => {
                eprintln!("screen capture: grim, {output}");
                let last = RefCell::new(Some(f));
                Some(GrimFrames { output, shared, last })
            }
            Err(e) => {
                eprintln!("screen capture: {e}; using the portal's PipeWire stream");
                None
            }
        }
    }

    fn next(&self, shoot: impl FnOnce(&str) -> Result<RawFrame, String>) -> Option<RawFrame> {
        let shot = (self.shared)().then(|| shoot(&self.output));
        let mut last = self.last.borrow_mut();
        match shot {
            // Again after the shot: the session may have closed meanwhile.
            Some(shot) if (self.shared)() => match shot {
                Ok(f) => *last = Some(f),
                // The last frame, as with a silent stream: an error here would end the client.
                Err(e) => eprintln!("screen capture: {e}; the last frame is sent again"),
            },
            _ => {
                eprintln!("screen capture: the portal session is closed; nothing more is captured");
                *last = None;
            }
        }
        last.clone()
    }
}

impl FrameSource for GrimFrames {
    fn latest(&self) -> Option<RawFrame> {
        self.next(shoot)
    }

    fn size(&self) -> Option<[u32; 2]> {
        self.last.borrow().as_ref().map(|f| [f.width, f.height])
    }
}

/// The name of the one sway output the user shared. luminous sends no
/// position, and the size of all screens together, so without a position
/// only a lone screen of exactly that size is sure.
fn shared_output(stream: &Stream, get_outputs: &[u8]) -> Result<String, String> {
    if stream.source_type != Some(SOURCE_MONITOR) {
        return Err("the portal did not share a whole screen".into());
    }
    let outputs: Vec<Value> = serde_json::from_slice(get_outputs).map_err(|e| format!("swaymsg: {e}"))?;
    let active: Vec<&Value> = outputs.iter().filter(|o| o["active"] == true).collect();
    if stream.position.is_none() && active.len() != 1 {
        return Err(format!(
            "{} screens are on, and the portal does not say which one is shared",
            active.len()
        ));
    }
    let matches = |o: &&&Value| {
        let r = &o["rect"];
        stream.size.is_some_and(|[w, h]| r["width"] == w && r["height"] == h)
            && stream.position.is_none_or(|[x, y]| r["x"] == x && r["y"] == y)
    };
    let found: Vec<&&Value> = active.iter().filter(matches).collect();
    match found[..] {
        [o] => o["name"]
            .as_str()
            .map(String::from)
            .ok_or("swaymsg: a screen has no name".into()),
        _ => Err("no single screen has the shared place and size".into()),
    }
}

fn shoot(output: &str) -> Result<RawFrame, String> {
    parse_ppm(run("grim", &["-t", "ppm", "-o", output, "-"])?).ok_or_else(|| "grim: not a PPM image".into())
}

fn run(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("timeout")
        .args([TIMEOUT_S, program])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{program} failed ({}) {}", out.status, why.trim()));
    }
    Ok(out.stdout)
}

/// A binary PPM (`P6 WIDTH HEIGHT 255`, then RGB rows without padding).
fn parse_ppm(mut data: Vec<u8>) -> Option<RawFrame> {
    let mut at = 0;
    let mut word = || {
        let start = at;
        at += data[start..].iter().position(u8::is_ascii_whitespace)? + 1;
        std::str::from_utf8(&data[start..at - 1]).ok()
    };
    if word()? != "P6" {
        return None;
    }
    let (width, height): (u32, u32) = (word()?.parse().ok()?, word()?.parse().ok()?);
    if word()? != "255" || width == 0 || height == 0 {
        return None;
    }
    let stride = width as usize * 3;
    data.drain(..at);
    (data.len() == stride * height as usize).then_some(RawFrame {
        width,
        height,
        stride,
        format: PixelFormat {
            bits_per_pixel: 24,
            ..PixelFormat::RGBX
        },
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ppm_becomes_a_frame_with_its_colours_in_order() {
        let f = parse_ppm(b"P6\n2 1\n255\n\x01\x02\x03\n\x05\x06".to_vec()).unwrap();
        assert_eq!((f.width, f.height, f.stride), (2, 1, 6));
        let rgb = crate::pixels::to_rgb(&f.data, 2, 1, f.stride, f.format).unwrap();
        assert_eq!(rgb, [1, 2, 3, 10, 5, 6]);
        for bad in [
            &b"P6\n2 1\n255\n\x01\x02\x03"[..],
            b"P5\n1 1\n255\n\x01\x02\x03",
            b"P6\n2",
            b"",
        ] {
            assert!(parse_ppm(bad.to_vec()).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn only_the_one_shared_screen_is_captured() {
        let laptop = r#"{"name":"eDP-1","active":true,"rect":{"x":0,"y":0,"width":1536,"height":960}}"#;
        let second = r#"{"name":"DP-1","active":true,"rect":{"x":1536,"y":0,"width":1536,"height":960}}"#;
        let off = r#"{"name":"DP-2","active":false,"rect":{"x":0,"y":0,"width":0,"height":0}}"#;
        let one = format!("[{laptop},{off}]");
        let two = format!("[{laptop},{second}]");
        let mut s = Stream {
            size: Some([1536, 960]),
            source_type: Some(SOURCE_MONITOR),
            ..Default::default()
        };
        let name = |s: &Stream, json: &str| shared_output(s, json.as_bytes()).ok();
        assert_eq!(name(&s, &one).as_deref(), Some("eDP-1"));
        assert_eq!(
            name(&s, &two),
            None,
            "no position: either screen could be the shared one"
        );
        s.position = Some([1536, 0]);
        assert_eq!(name(&s, &two).as_deref(), Some("DP-1"));
        assert_eq!(name(&s, &one), None, "no screen there");
        s.position = None;
        s.size = Some([3072, 960]);
        assert_eq!(name(&s, &two), None, "luminous: the size of both screens");
        assert_eq!(name(&s, &one), None);
        s.size = Some([1536, 960]);
        for not_a_screen in [None, Some(crate::portal::SOURCE_WINDOW)] {
            s.source_type = not_a_screen;
            assert_eq!(name(&s, &one), None);
        }
    }

    #[test]
    fn a_closed_session_ends_the_capture_and_drops_the_last_frame() {
        let frame = || parse_ppm(b"P6\n1 1\n255\n\x01\x02\x03".to_vec()).unwrap();
        let open = std::rc::Rc::new(std::cell::Cell::new(true));
        let shared = open.clone();
        let g = GrimFrames {
            output: "eDP-1".into(),
            shared: Box::new(move || shared.get()),
            last: RefCell::new(None),
        };
        assert!(g.next(|_| Ok(frame())).is_some());
        assert!(
            g.next(|_| Err("off".into())).is_some(),
            "a failed shot repeats the last frame"
        );
        let closes_meanwhile = |_: &str| {
            open.set(false);
            Ok(frame())
        };
        assert!(g.next(closes_meanwhile).is_none());
        assert_eq!(g.size(), None);
        assert!(g.next(|_| panic!("captured after the session closed")).is_none());
    }
}
