//! Planned events to Linux input operations, and the background-mode rule.
//!
//! Background mode never touches the pointer or the keyboard: on Linux it
//! acts only through AT-SPI on the bound target's elements (`press #N`,
//! `type #N`, `focus #N`), so coordinate input is refused there. Drive mode
//! posts system input through XTest (X11) or the RemoteDesktop portal
//! (Wayland); both use the operations below.

use freefall_client_core::backend::Input;
use freefall_client_core::lines::Button;
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;

use crate::keysyms;

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Absolute pointer position in global points (X11 root pixels).
    Motion {
        x: f64,
        y: f64,
    },
    Button {
        button: Button,
        press: bool,
    },
    /// X button 4 to 7, `count` clicks.
    Scroll {
        x_button: u8,
        count: u32,
    },
    Key {
        keysym: u32,
        press: bool,
    },
    Sleep {
        ms: u64,
    },
}

pub fn ops(events: &[PlannedEvent]) -> Result<Vec<Op>, String> {
    let mut out = Vec::new();
    for e in events {
        match e {
            PlannedEvent::MouseMove { x, y } => out.push(Op::Motion { x: *x, y: *y }),
            PlannedEvent::MouseDown { button } => out.push(Op::Button {
                button: *button,
                press: true,
            }),
            PlannedEvent::MouseUp { button } => out.push(Op::Button {
                button: *button,
                press: false,
            }),
            PlannedEvent::Scroll { dx, dy } => {
                for (b, n) in keysyms::scroll_buttons(*dx, *dy) {
                    out.push(Op::Scroll { x_button: b, count: n });
                }
            }
            PlannedEvent::KeyDown { key } => out.push(Op::Key {
                keysym: keysyms::keysym(key)?,
                press: true,
            }),
            PlannedEvent::KeyUp { key } => out.push(Op::Key {
                keysym: keysyms::keysym(key)?,
                press: false,
            }),
            PlannedEvent::Unicode { text } => {
                for c in text.chars() {
                    let keysym = keysyms::char_keysym(c).ok_or("bad_command: control character in text")?;
                    out.push(Op::Key { keysym, press: true });
                    out.push(Op::Key { keysym, press: false });
                }
            }
            PlannedEvent::Sleep { ms } => out.push(Op::Sleep { ms: *ms }),
        }
    }
    Ok(out)
}

pub const BACKGROUND_REFUSAL: &str = "bad_command: background mode on Linux acts on elements only (press #N, type #N, focus #N); pointer and keys need drive mode";

/// Background and dry-run input: posts nothing. Drive mode gets a real backend.
pub struct ElementsOnly;

impl Input for ElementsOnly {
    fn name(&self) -> &'static str {
        "at-spi"
    }
    fn post(
        &mut self,
        _events: &[PlannedEvent],
        mode: Mode,
        _target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        match mode {
            Mode::Background => Err(BACKGROUND_REFUSAL.into()),
            Mode::Drive => Err("bad_command: drive mode was not set up for this session".into()),
            Mode::DryRun | Mode::Guide => Err("bad_command: this mode posts nothing".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_commands_keep_the_page_direction() {
        // Public #322: `scroll X Y DX DY` is in screenshot pixels, DY > 0
        // down. 120 px (the brain's NOTCH_PX) are one click.
        use freefall_client_core::lines::parse;
        use freefall_client_core::plan::{Mapping, plan};

        let map = Mapping {
            region: [0.0, 0.0, 128.0, 96.0],
            frame: [128, 96],
        };
        let scroll = |s: &str| ops(&plan(&parse(s).unwrap(), &map).unwrap()).unwrap();
        assert_eq!(
            scroll("scroll 64 48 0 360")[1..],
            [Op::Scroll { x_button: 5, count: 3 }]
        );
        assert_eq!(
            scroll("scroll 64 48 80 -120")[1..],
            [
                Op::Scroll { x_button: 4, count: 1 },
                Op::Scroll { x_button: 7, count: 1 },
            ]
        );
        assert_eq!(scroll("scroll 64 48 0 3")[1..], [Op::Scroll { x_button: 5, count: 1 }]);
        assert_eq!(
            scroll("scroll 64 48 -80000 0")[1..],
            [Op::Scroll {
                x_button: 6,
                count: 100
            }]
        );
    }

    #[test]
    fn events_to_ops() {
        let ev = vec![
            PlannedEvent::MouseMove { x: 10.5, y: 20.5 },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
            PlannedEvent::Scroll { dx: 0, dy: -6 },
            PlannedEvent::KeyDown { key: "ctrl".into() },
            PlannedEvent::KeyUp { key: "ctrl".into() },
            PlannedEvent::Unicode { text: "é\n".into() },
            PlannedEvent::Sleep { ms: 5 },
        ];
        let o = ops(&ev).unwrap();
        assert_eq!(o[0], Op::Motion { x: 10.5, y: 20.5 });
        assert_eq!(o[3], Op::Scroll { x_button: 5, count: 2 });
        assert_eq!(
            o[4],
            Op::Key {
                keysym: 0xffe3,
                press: true
            }
        );
        assert_eq!(
            &o[6..10],
            &[
                Op::Key {
                    keysym: 0xe9,
                    press: true
                },
                Op::Key {
                    keysym: 0xe9,
                    press: false
                },
                Op::Key {
                    keysym: 0xff0d,
                    press: true
                },
                Op::Key {
                    keysym: 0xff0d,
                    press: false
                },
            ]
        );
        assert!(ops(&[PlannedEvent::KeyDown { key: "hyper".into() }]).is_err());
        assert!(ops(&[PlannedEvent::Unicode { text: "\u{7}".into() }]).is_err());
    }

    #[test]
    fn background_never_posts_coordinates() {
        let mut i = ElementsOnly;
        let r = i.post(&[PlannedEvent::MouseMove { x: 1.0, y: 1.0 }], Mode::Background, None);
        assert_eq!(r, Err(BACKGROUND_REFUSAL.into()));
        assert!(i.post(&[], Mode::Guide, None).is_err());
    }
}

/// `open "name"` in drive mode (fork): the installed app whose desktop entry
/// is called `name` (its Name= or its file name, `firefox` for
/// `org.mozilla.firefox.desktop`). Returns the desktop file id.
pub fn find_app(name: &str, entries: &[(String, String)]) -> Option<String> {
    let want = name.trim().trim_end_matches(".desktop").to_lowercase();
    if want.is_empty() {
        return None;
    }
    let by_name = entries.iter().find(|(_, n)| n.to_lowercase() == want);
    let by_id = || {
        entries.iter().find(|(id, _)| {
            let id = id.to_lowercase();
            id == want || id.rsplit('.').next() == Some(want.as_str())
        })
    };
    let by_prefix = || entries.iter().find(|(_, n)| n.to_lowercase().starts_with(&want));
    by_name.or_else(by_id).or_else(by_prefix).map(|(id, _)| id.clone())
}

/// Desktop entries on this computer: (file id without `.desktop`, Name=).
pub fn desktop_entries() -> Vec<(String, String)> {
    let home = std::env::var("XDG_DATA_HOME")
        .ok()
        .or_else(|| std::env::var("HOME").ok().map(|h| format!("{h}/.local/share")));
    let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    let mut out = Vec::new();
    for dir in home.into_iter().chain(dirs.split(':').map(str::to_string)) {
        let Ok(read) = std::fs::read_dir(format!("{dir}/applications")) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            let Some(id) = path
                .file_name()
                .and_then(|f| f.to_str())
                .and_then(|f| f.strip_suffix(".desktop"))
            else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if text
                .lines()
                .any(|l| l.trim() == "NoDisplay=true" || l.trim() == "Hidden=true")
            {
                continue;
            }
            if let Some(n) = text.lines().find_map(|l| l.strip_prefix("Name=")) {
                out.push((id.to_string(), n.trim().to_string()));
            }
        }
    }
    out
}

/// What `open "name"` runs: `xdg-open` for a web or mail link (the scheme
/// filter is `lines::open_link`), else `gtk-launch` for the installed app's
/// desktop entry. `entries` is read only for an app.
pub fn open_command(
    name: &str,
    entries: impl FnOnce() -> Vec<(String, String)>,
) -> Result<(&'static str, String), String> {
    if let Some(url) = freefall_client_core::lines::open_link(name)? {
        return Ok(("xdg-open", url.to_string()));
    }
    let id = find_app(name, &entries()).ok_or_else(|| format!("bad_command: no installed app called {name:?}"))?;
    Ok(("gtk-launch", id))
}

/// Start the app through its desktop entry, or the link in the default
/// browser or mail client: no shell, one argument, only an installed app or
/// an http, https or mailto link.
pub fn launch_app(name: &str) -> Result<&'static str, String> {
    let (program, arg) = open_command(name, desktop_entries)?;
    start(program, &arg)?;
    Ok(program)
}

/// Run `program arg` and report a failure within a second (`xdg-open` exits
/// at once when no app handles the link). A program still running then is the
/// app itself, and is left alone.
fn start(program: &str, arg: &str) -> Result<(), String> {
    let mut child = std::process::Command::new(program)
        .arg(arg)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("open_failed: {program}: {e}"))?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(child.wait()));
    match rx.recv_timeout(std::time::Duration::from_secs(1)) {
        Ok(Ok(status)) if !status.success() => Err(format!("open_failed: {program} could not open it ({status})")),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod open_tests {
    use super::{find_app, open_command, start};

    #[test]
    fn a_program_that_fails_at_once_is_an_error_and_a_running_one_is_not() {
        assert!(start("false", "x").unwrap_err().starts_with("open_failed"));
        assert!(
            start("no-such-program-411", "x")
                .unwrap_err()
                .starts_with("open_failed")
        );
        assert_eq!(start("true", "x"), Ok(()));
        assert_eq!(start("sleep", "2"), Ok(()));
    }

    #[test]
    fn links_go_to_xdg_open_and_names_to_desktop_entries() {
        let apps = || vec![("org.mozilla.firefox".to_string(), "Firefox".to_string())];
        let none = || -> Vec<(String, String)> { panic!("a link reads no desktop entries") };
        assert_eq!(
            open_command("https://example.com", none),
            Ok(("xdg-open", "https://example.com".into()))
        );
        assert_eq!(
            open_command(" mailto:me@example.com ", none),
            Ok(("xdg-open", "mailto:me@example.com".into()))
        );
        assert_eq!(
            open_command("firefox", apps),
            Ok(("gtk-launch", "org.mozilla.firefox".into()))
        );
        assert!(
            open_command("file:///etc/passwd", none)
                .unwrap_err()
                .starts_with("open_scheme_refused")
        );
        assert!(
            open_command("https://a b.com", none)
                .unwrap_err()
                .starts_with("open_invalid_url")
        );
        assert!(
            open_command("photoshop", apps)
                .unwrap_err()
                .contains("no installed app")
        );
    }

    #[test]
    fn apps_match_by_name_then_file_id_then_prefix() {
        let e = |v: &[(&str, &str)]| {
            v.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect::<Vec<_>>()
        };
        let apps = e(&[
            ("org.mozilla.firefox", "Firefox"),
            ("org.gnome.Nautilus", "Files"),
            ("code", "Visual Studio Code"),
        ]);
        assert_eq!(find_app("firefox", &apps).as_deref(), Some("org.mozilla.firefox"));
        assert_eq!(find_app("Files", &apps).as_deref(), Some("org.gnome.Nautilus"));
        assert_eq!(find_app("nautilus", &apps).as_deref(), Some("org.gnome.Nautilus"));
        assert_eq!(find_app("visual studio", &apps).as_deref(), Some("code"));
        assert_eq!(find_app("", &apps), None);
        assert_eq!(find_app("photoshop", &apps), None);
    }
}
