//! The `--listen` controls (fork): what the user does, from keys the
//! compositor binds and from the microphone.
//!
//! Wayland gives a client no global keys, and sway has no GlobalShortcuts
//! portal, so sway's own `bindsym` writes one command per line into a FIFO,
//! `$XDG_RUNTIME_DIR/freefall.ctl`:
//!
//! - `talk-start` / `talk-end`: push to talk (bind the press and the release)
//! - `talk`: push to talk as a toggle (one key, press to start and to end)
//! - `stop`: stop everything, as Esc twice
//! - `text REQUEST`: a typed request
//!
//! The microphone (`pw-record`, PCM16 24 kHz mono) records while the client
//! runs, so a talk starts without a start-up delay and keeps the word said
//! with the key press: the last [`PREROLL_MS`] go out first. Nothing recorded
//! leaves this process except during a talk (or all the time in Live mode).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use freefall_client_core::runner::Control;

use crate::monitor::Signal;

/// 24 kHz mono PCM16: bytes per second.
pub const BYTES_PER_SECOND: usize = 24_000 * 2;
/// One read from the recorder: 20 ms.
pub const CHUNK: usize = BYTES_PER_SECOND / 50;
/// Audio from before the key press that goes out with it.
pub const PREROLL_MS: usize = 300;
/// A talk nobody ended (a lost key release) ends by itself.
pub const MAX_TALK: Duration = Duration::from_secs(20);

/// What the microphone does with what it records.
const IDLE: u8 = 0;
const TALK: u8 = 1;
/// Throw the talk away without running it (the stop key).
const CANCEL: u8 = 2;

/// The FIFO the key bindings write to.
pub fn fifo_path() -> Result<PathBuf, String> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
    Ok(PathBuf::from(dir).join("freefall.ctl"))
}

/// One line from the FIFO.
#[derive(Debug, Clone, PartialEq)]
pub enum Ctl {
    TalkStart,
    TalkEnd,
    TalkToggle,
    Stop,
    Text(String),
}

pub fn parse(line: &str) -> Option<Ctl> {
    let line = line.trim();
    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
    match word {
        "talk-start" => Some(Ctl::TalkStart),
        "talk-end" => Some(Ctl::TalkEnd),
        "talk" => Some(Ctl::TalkToggle),
        "stop" => Some(Ctl::Stop),
        "text" if !rest.trim().is_empty() => Some(Ctl::Text(rest.trim().to_string())),
        _ => None,
    }
}

/// Start the FIFO reader and the microphone. `stop` gets the stop key (it
/// feeds the session's user monitor, so a stop is Esc twice); `controls`
/// gets the requests and the audio. `live`: the microphone streams all the
/// time and the talk keys do nothing.
pub fn start(stop: Sender<Signal>, controls: Sender<Control>, live: bool) -> Result<PathBuf, String> {
    let path = fifo_path()?;
    make_fifo(&path)?;
    // Read and write: the FIFO always has a writer, so reads never see EOF
    // between two key presses and opening never blocks.
    let fifo = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    let state = Arc::new(AtomicU8::new(if live { TALK } else { IDLE }));
    let mic_state = state.clone();
    let mic_controls = controls.clone();
    std::thread::Builder::new()
        .name("freefall-mic".into())
        .spawn(move || {
            if let Err(e) = record(mic_state, mic_controls, live) {
                eprintln!("microphone: {e} (typed requests still work: echo 'text ...' > the control FIFO)");
            }
        })
        .map_err(|e| format!("mic thread: {e}"))?;
    std::thread::Builder::new()
        .name("freefall-control".into())
        .spawn(move || {
            for line in BufReader::new(fifo).lines() {
                let Ok(line) = line else { return };
                match parse(&line) {
                    Some(Ctl::Stop) => {
                        if !live {
                            state.store(CANCEL, Ordering::SeqCst);
                        }
                        if stop.send(Signal::Stop).is_err() {
                            return;
                        }
                    }
                    Some(_) if live => {}
                    Some(Ctl::TalkStart) => state.store(TALK, Ordering::SeqCst),
                    Some(Ctl::TalkEnd) => {
                        let _ = state.compare_exchange(TALK, IDLE, Ordering::SeqCst, Ordering::SeqCst);
                    }
                    Some(Ctl::TalkToggle) => {
                        let next = if state.load(Ordering::SeqCst) == TALK {
                            IDLE
                        } else {
                            TALK
                        };
                        state.store(next, Ordering::SeqCst);
                    }
                    Some(Ctl::Text(text)) => {
                        if controls.send(Control::Text(text)).is_err() {
                            return;
                        }
                    }
                    None => eprintln!("control: unknown command {line:?}"),
                }
            }
        })
        .map_err(|e| format!("control thread: {e}"))?;
    Ok(path)
}

fn make_fifo(path: &PathBuf) -> Result<(), String> {
    use std::os::unix::fs::FileTypeExt;
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_fifo() => return Ok(()),
        Ok(_) => std::fs::remove_file(path).map_err(|e| format!("remove {}: {e}", path.display()))?,
        Err(_) => {}
    }
    let ok = Command::new("mkfifo")
        .args(["-m", "600"])
        .arg(path)
        .status()
        .map_err(|e| format!("mkfifo: {e}"))?
        .success();
    if ok {
        Ok(())
    } else {
        Err(format!("mkfifo {} failed", path.display()))
    }
}

/// The microphone loop: keep the pre-roll, send the talk, end it.
/// `FREEFALL_MIC_CMD` replaces `pw-record` with a shell command that writes
/// the same raw PCM16 24 kHz mono to stdout (another recorder, a test file).
fn record(state: Arc<AtomicU8>, controls: Sender<Control>, live: bool) -> Result<(), String> {
    let mut cmd = match std::env::var("FREEFALL_MIC_CMD") {
        Ok(sh) if !sh.trim().is_empty() => {
            let mut c = Command::new("sh");
            c.args(["-c", &sh]);
            c
        }
        _ => {
            let mut c = Command::new("pw-record");
            c.args([
                "--raw",
                "--rate",
                "24000",
                "--channels",
                "1",
                "--format",
                "s16",
                "--latency",
                "20ms",
                "-",
            ]);
            c
        }
    };
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("microphone recorder: {e}"))?;
    let mut out = child.stdout.take().ok_or("the recorder has no stdout")?;
    let mut talk = Talk::new(live);
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = out.read(&mut buf).map_err(|e| format!("read: {e}"))?;
        if n == 0 {
            let _ = child.wait();
            return Err("pw-record ended".into());
        }
        let mut wanted = state.load(Ordering::SeqCst);
        if wanted == TALK && talk.too_long() {
            let _ = state.compare_exchange(TALK, IDLE, Ordering::SeqCst, Ordering::SeqCst);
            wanted = IDLE;
        }
        if wanted == CANCEL {
            let _ = state.compare_exchange(CANCEL, IDLE, Ordering::SeqCst, Ordering::SeqCst);
        }
        for c in talk.chunk(&buf[..n], wanted) {
            if controls.send(c).is_err() {
                let _ = child.kill();
                return Ok(());
            }
        }
    }
}

/// What one recorded chunk turns into, given what the keys want now.
pub struct Talk {
    preroll: VecDeque<u8>,
    on: Option<Instant>,
    live: bool,
}

impl Talk {
    pub fn new(live: bool) -> Self {
        Talk {
            preroll: VecDeque::with_capacity(BYTES_PER_SECOND * PREROLL_MS / 1000),
            on: None,
            live,
        }
    }

    fn too_long(&self) -> bool {
        !self.live && self.on.is_some_and(|t| t.elapsed() > MAX_TALK)
    }

    pub fn chunk(&mut self, pcm: &[u8], wanted: u8) -> Vec<Control> {
        let mut out = Vec::new();
        match (self.on.is_some(), wanted) {
            (false, TALK) => {
                self.on = Some(Instant::now());
                let mut first: Vec<u8> = self.preroll.drain(..).collect();
                first.extend_from_slice(pcm);
                out.push(Control::Audio(first));
            }
            (true, TALK) => out.push(Control::Audio(pcm.to_vec())),
            (true, IDLE) => {
                self.on = None;
                out.push(Control::AudioEnd);
            }
            (true, _) => self.on = None, // cancelled: the brain dropped it on the stop
            (false, _) => {
                self.preroll.extend(pcm);
                let keep = BYTES_PER_SECOND * PREROLL_MS / 1000;
                let extra = self.preroll.len().saturating_sub(keep);
                self.preroll.drain(..extra & !1); // whole samples
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_lines_parse() {
        assert_eq!(parse("talk-start\n"), Some(Ctl::TalkStart));
        assert_eq!(parse(" talk-end "), Some(Ctl::TalkEnd));
        assert_eq!(parse("talk"), Some(Ctl::TalkToggle));
        assert_eq!(parse("stop"), Some(Ctl::Stop));
        assert_eq!(parse("text open firefox"), Some(Ctl::Text("open firefox".into())));
        assert_eq!(parse("text   "), None);
        assert_eq!(parse("rm -rf"), None);
    }

    #[test]
    fn a_talk_starts_with_the_preroll_and_ends_once() {
        let mut t = Talk::new(false);
        let quiet = vec![1u8; CHUNK];
        for _ in 0..50 {
            assert!(t.chunk(&quiet, IDLE).is_empty());
        }
        // Only the last PREROLL_MS are kept.
        let keep = BYTES_PER_SECOND * PREROLL_MS / 1000;
        match t.chunk(&[2u8; CHUNK], TALK).as_slice() {
            [Control::Audio(first)] => assert_eq!(first.len(), keep + CHUNK),
            other => panic!("{other:?}"),
        }
        assert_eq!(t.chunk(&[3u8; CHUNK], TALK), vec![Control::Audio(vec![3u8; CHUNK])]);
        assert_eq!(t.chunk(&[4u8; CHUNK], IDLE), vec![Control::AudioEnd]);
        assert!(t.chunk(&[4u8; CHUNK], IDLE).is_empty());
    }

    #[test]
    fn a_cancelled_talk_sends_no_end() {
        let mut t = Talk::new(false);
        assert_eq!(t.chunk(&[2u8; CHUNK], TALK).len(), 1);
        assert!(t.chunk(&[2u8; CHUNK], CANCEL).is_empty());
        assert!(t.chunk(&[2u8; CHUNK], IDLE).is_empty());
    }
}
