//! Fork: full-screen frames on sway from `grim`, one fresh capture per frame.
//!
//! The PipeWire stream of xdg-desktop-portal-luminous can stop for good
//! (MYS-412): the client then kept sending its last frame, the brain was told
//! that its clicks changed nothing, and it clicked again. The portal still
//! gives the consent, the screen's place and size, and the input.

use std::cell::RefCell;
use std::process::{Command, Stdio};

use crate::pixels::PixelFormat;
use crate::portal::{SOURCE_WINDOW, Stream};
use crate::portal_dbus::{FrameSource, RawFrame};

/// A capture that hangs (the output is off) must not hold up a stop.
const TIMEOUT_S: &str = "1";

pub struct GrimFrames {
    /// `X,Y WxH` of the portal's screen, in logical points.
    region: String,
    last: RefCell<Option<RawFrame>>,
}

impl GrimFrames {
    /// `None` when this is not sway, the stream is not a screen of a known
    /// size, or `grim` does not work: use PipeWire, and say so.
    pub fn start(stream: &Stream) -> Option<GrimFrames> {
        std::env::var_os("SWAYSOCK")?;
        let first = region(stream)
            .ok_or_else(|| format!("no screen size from the portal ({stream:?})"))
            .and_then(|r| shoot(&r).map(|f| (r, f)));
        match first {
            Ok((region, f)) => {
                eprintln!("screen capture: grim, {region}");
                let last = RefCell::new(Some(f));
                Some(GrimFrames { region, last })
            }
            Err(e) => {
                eprintln!("screen capture: {e}; using the portal's PipeWire stream");
                None
            }
        }
    }
}

impl FrameSource for GrimFrames {
    fn latest(&self) -> Option<RawFrame> {
        match shoot(&self.region) {
            Ok(f) => *self.last.borrow_mut() = Some(f),
            // The last frame, as with a silent stream: an error here would end the client.
            Err(e) => eprintln!("screen capture: {e}; the last frame is sent again"),
        }
        self.last.borrow().clone()
    }

    fn size(&self) -> Option<[u32; 2]> {
        self.last.borrow().as_ref().map(|f| [f.width, f.height])
    }
}

/// The area the portal's coordinates cover, as `Stream::bounds` reads them.
/// luminous sends no position, and the size of all screens together.
fn region(stream: &Stream) -> Option<String> {
    let ([x, y], [w, h]) = (stream.position.unwrap_or([0, 0]), stream.size?);
    (stream.source_type != Some(SOURCE_WINDOW) && w > 0 && h > 0).then(|| format!("{x},{y} {w}x{h}"))
}

fn shoot(region: &str) -> Result<RawFrame, String> {
    let out = Command::new("timeout")
        .args([TIMEOUT_S, "grim", "-t", "ppm", "-g", region, "-"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("grim: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(format!("grim failed ({}) {}", out.status, why.trim()));
    }
    parse_ppm(out.stdout).ok_or_else(|| "grim: not a PPM image".into())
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
    fn only_a_screen_of_a_known_size_is_captured() {
        let mut s = Stream {
            position: Some([-1920, 0]),
            size: Some([1536, 960]),
            ..Default::default()
        };
        assert_eq!(region(&s).as_deref(), Some("-1920,0 1536x960"));
        s.position = None; // luminous
        assert_eq!(region(&s).as_deref(), Some("0,0 1536x960"));
        s.source_type = Some(SOURCE_WINDOW);
        assert_eq!(region(&s), None);
        assert_eq!(region(&Stream::default()), None);
    }
}
