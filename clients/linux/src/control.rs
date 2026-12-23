//! The `--listen` controls (fork): what the user does, from keys the
//! compositor binds and from the microphone.
//!
//! Wayland gives a client no global keys, and sway has no GlobalShortcuts
//! portal, so sway's own `bindsym` writes one command per line into a FIFO,
//! `$XDG_RUNTIME_DIR/freefall.ctl`:
//!
//! - `talk-start` / `talk-end`: push to talk (bind the press and the release)
//! - `talk`: push to talk as a toggle (one key, press to start and to end)
//! - `stop`: stop everything, as Esc twice (and answer a confirmation no;
//!   Live mode too)
//! - `confirm-yes` / `confirm-no`: answer the confirmation on screen
//! - `live`: Live mode on or off (fork, MYS-404): the microphone streams to
//!   a realtime model that acts while the user talks
//! - `clear`: clear the drawings, as one Esc (fork, MYS-410)
//! - `copy`: copy the answer card's text (fork, MYS-410; the overlay runs `wl-copy`)
//! - `text REQUEST`: a typed request
//!
//! The microphone (`pw-record`, PCM16 24 kHz mono) records while the client
//! runs, so a talk starts without a start-up delay and keeps the word said
//! with the key press: the last [`PREROLL_MS`] go out first. Nothing recorded
//! leaves this process except during a talk (or all the time Live is on).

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
/// Live mode: stream everything, a talk never ends by itself.
const LIVE: u8 = 3;

/// The FIFO the key bindings write to.
pub fn fifo_path() -> Result<PathBuf, String> {
    // A private FIFO for a test client next to the installed one.
    if let Some(p) = std::env::var_os("FREEFALL_CTL") {
        return Ok(PathBuf::from(p));
    }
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
    ConfirmYes,
    ConfirmNo,
    Live,
    Clear,
    Copy,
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
        "confirm-yes" => Some(Ctl::ConfirmYes),
        "confirm-no" => Some(Ctl::ConfirmNo),
        "live" => Some(Ctl::Live),
        "clear" => Some(Ctl::Clear),
        "copy" => Some(Ctl::Copy),
        "text" if !rest.trim().is_empty() => Some(Ctl::Text(rest.trim().to_string())),
        _ => None,
    }
}

/// Start the FIFO reader and the microphone. `stop` gets the stop key (it
/// feeds the session's user monitor, so a stop is Esc twice); `controls`
/// gets the requests and the audio. `live`: Live mode from the start. While
/// Live is on the microphone streams all the time and the talk keys do
/// nothing; `live` switches it, `stop` ends it.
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
    let state = Arc::new(AtomicU8::new(if live { LIVE } else { IDLE }));
    let mic_state = state.clone();
    let mic_controls = controls.clone();
    std::thread::Builder::new()
        .name("freefall-mic".into())
        .spawn(move || {
            let ended = record(mic_state, mic_controls);
            crate::speech::listening(false); // no talk goes on without a microphone
            if let Err(e) = ended {
                eprintln!("microphone: {e} (typed requests still work: echo 'text ...' > the control FIFO)");
            }
        })
        .map_err(|e| format!("mic thread: {e}"))?;
    std::thread::Builder::new()
        .name("freefall-control".into())
        .spawn(move || {
            for line in BufReader::new(fifo).lines() {
                let Ok(line) = line else { return };
                let live = state.load(Ordering::SeqCst) == LIVE;
                match parse(&line) {
                    Some(Ctl::Stop) => {
                        crate::speech::stop();
                        // The stop ends Live on the brain: the stream stops too.
                        state.store(if live { IDLE } else { CANCEL }, Ordering::SeqCst);
                        if stop.send(Signal::Stop).is_err() {
                            return;
                        }
                    }
                    Some(Ctl::Live) => state.store(if live { IDLE } else { LIVE }, Ordering::SeqCst),
                    Some(Ctl::Text(text)) => {
                        crate::speech::stop();
                        if controls.send(Control::Text(text)).is_err() {
                            return;
                        }
                    }
                    // Live mode asks too: these work in both.
                    Some(c @ (Ctl::ConfirmYes | Ctl::ConfirmNo)) => {
                        if controls
                            .send(Control::Confirm(c == Ctl::ConfirmYes, Instant::now()))
                            .is_err()
                        {
                            return;
                        }
                    }
                    Some(Ctl::Clear) => {
                        if stop.send(Signal::Escape).is_err() {
                            return;
                        }
                    }
                    // The overlay holds the answer it shows; it copies it.
                    Some(Ctl::Copy) => {
                        if let Some(sink) = crate::overlay::Sink::new() {
                            sink.send(&serde_json::json!({ "ev": "draw.copy" }));
                        }
                    }
                    Some(_) if live => {}
                    Some(Ctl::TalkStart) => {
                        crate::speech::stop();
                        state.store(TALK, Ordering::SeqCst);
                    }
                    Some(Ctl::TalkEnd) => {
                        let _ = state.compare_exchange(TALK, IDLE, Ordering::SeqCst, Ordering::SeqCst);
                    }
                    Some(Ctl::TalkToggle) => {
                        let next = if state.load(Ordering::SeqCst) == TALK {
                            IDLE
                        } else {
                            crate::speech::stop();
                            TALK
                        };
                        state.store(next, Ordering::SeqCst);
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
fn record(state: Arc<AtomicU8>, controls: Sender<Control>) -> Result<(), String> {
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
    let mut talk = Talk::new();
    let overlay = crate::overlay::Sink::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = out.read(&mut buf).map_err(|e| format!("read: {e}"))?;
        if n == 0 {
            let _ = child.wait();
            return Err("pw-record ended".into());
        }
        if freefall_client_core::runner::take_live_ended() {
            // Live ended without the Live key (refused, lost, a stop): leave it.
            let _ = state.compare_exchange(LIVE, IDLE, Ordering::SeqCst, Ordering::SeqCst);
        }
        let mut wanted = state.load(Ordering::SeqCst);
        if wanted == TALK && talk.too_long() {
            let _ = state.compare_exchange(TALK, IDLE, Ordering::SeqCst, Ordering::SeqCst);
            wanted = IDLE;
        }
        if wanted == CANCEL {
            let _ = state.compare_exchange(CANCEL, IDLE, Ordering::SeqCst, Ordering::SeqCst);
        }
        let (was_on, was_live) = (talk.on.is_some(), talk.live);
        if !was_on && !was_live && wanted == IDLE && crate::speech::speaking() {
            // The room is the agent's own voice (--speak): keep none of it.
            talk.forget();
            continue;
        }
        let out = talk.chunk(&buf[..n], wanted);
        crate::speech::listening(talk.on.is_some());
        if let Some(o) = &overlay {
            // Live has no talks: the brain's live events set the overlay's state.
            match (was_on, talk.on.is_some()) {
                (false, true) if !talk.live => {
                    o.send(&serde_json::json!({ "ev": "talk", "on": true }));
                }
                (true, false) if !was_live => {
                    o.send(&serde_json::json!({ "ev": "talk", "on": false }));
                }
                (_, true) => {
                    o.send(&serde_json::json!({ "ev": "level", "db": dbfs(&buf[..n]) }));
                }
                _ => {}
            }
        }
        if wanted == TALK && out.last() == Some(&Control::AudioEnd) {
            let _ = state.compare_exchange(TALK, IDLE, Ordering::SeqCst, Ordering::SeqCst);
        }
        for c in out {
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
    /// Live mode is on (the last chunk wanted LIVE).
    live: bool,
    /// The room's level (dBFS), learned while nobody talks.
    floor: f64,
    /// This talk: speech heard so far, and the quiet since the last speech.
    speech_ms: usize,
    quiet_ms: usize,
}

/// A talk ends by itself after this much quiet once speech was heard, so
/// one press of the talk key is enough: say it, stop, and it acts.
/// Measured on the Dell (MYS-412): pauses inside a request reach 560 ms.
pub const END_QUIET_MS: usize = 900;
/// Speech shorter than this does not count (a click, a cough).
pub const MIN_SPEECH_MS: usize = 200;
/// A talk with no speech at all ends after this.
pub const NO_SPEECH_MS: usize = 6000;
/// Speech is this far above the room's level.
pub const SPEECH_ABOVE_FLOOR_DB: f64 = 10.0;

/// The level of PCM16 little-endian samples, in dBFS.
pub fn dbfs(pcm: &[u8]) -> f64 {
    let n = pcm.len() / 2;
    if n == 0 {
        return -100.0;
    }
    let sum: f64 = pcm
        .chunks_exact(2)
        .map(|b| f64::from(i16::from_le_bytes([b[0], b[1]])).powi(2))
        .sum();
    let rms = (sum / n as f64).sqrt().max(1.0);
    20.0 * (rms / 32768.0).log10()
}

impl Default for Talk {
    fn default() -> Self {
        Self::new()
    }
}

impl Talk {
    pub fn new() -> Self {
        Talk {
            preroll: VecDeque::with_capacity(BYTES_PER_SECOND * PREROLL_MS / 1000),
            on: None,
            live: false,
            floor: -50.0,
            speech_ms: 0,
            quiet_ms: 0,
        }
    }

    /// Whether this talk is over by itself: quiet after speech, or no speech at all.
    fn heard_the_end(&mut self, pcm: &[u8]) -> bool {
        let ms = pcm.len() * 1000 / BYTES_PER_SECOND;
        if dbfs(pcm) > self.floor + SPEECH_ABOVE_FLOOR_DB {
            self.speech_ms += ms;
            self.quiet_ms = 0;
        } else {
            self.quiet_ms += ms;
        }
        if self.speech_ms >= MIN_SPEECH_MS {
            self.quiet_ms >= END_QUIET_MS
        } else {
            self.quiet_ms >= NO_SPEECH_MS
        }
    }

    /// Drop the pre-roll (it holds the agent's own voice).
    pub fn forget(&mut self) {
        self.preroll.clear();
    }

    fn too_long(&self) -> bool {
        !self.live && self.on.is_some_and(|t| t.elapsed() > MAX_TALK)
    }

    /// What one recorded chunk turns into. `AudioEnd` while `wanted` is
    /// TALK means the talk ended by itself (the caller sets the keys back).
    /// Live switching on or off comes first, before any audio of this chunk.
    pub fn chunk(&mut self, pcm: &[u8], wanted: u8) -> Vec<Control> {
        let mut out = Vec::new();
        if (wanted == LIVE) != self.live {
            self.live = wanted == LIVE;
            out.push(Control::Live(self.live));
            if !self.live {
                self.on = None; // a Live stream has no end of talk to send
            }
        }
        match (self.on.is_some(), wanted) {
            (false, TALK | LIVE) => {
                self.on = Some(Instant::now());
                (self.speech_ms, self.quiet_ms) = (0, 0);
                let mut first: Vec<u8> = self.preroll.drain(..).collect();
                first.extend_from_slice(pcm);
                out.push(Control::Audio(first));
            }
            (true, TALK | LIVE) => {
                out.push(Control::Audio(pcm.to_vec()));
                if !self.live && self.heard_the_end(pcm) {
                    self.on = None;
                    out.push(Control::AudioEnd);
                }
            }
            (true, IDLE) => {
                self.on = None;
                out.push(Control::AudioEnd);
            }
            (true, _) => self.on = None, // cancelled: the brain dropped it on the stop
            (false, _) => {
                // The room's level follows quiet fast and loud slowly.
                let db = dbfs(pcm);
                let k = if db < self.floor { 0.3 } else { 0.01 };
                self.floor += k * (db - self.floor);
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
        assert_eq!(parse("confirm-yes"), Some(Ctl::ConfirmYes));
        assert_eq!(parse("confirm-no\n"), Some(Ctl::ConfirmNo));
        assert_eq!(parse("clear"), Some(Ctl::Clear));
        assert_eq!(parse("copy"), Some(Ctl::Copy));
        assert_eq!(parse("text open firefox"), Some(Ctl::Text("open firefox".into())));
        assert_eq!(parse("text   "), None);
        assert_eq!(parse("rm -rf"), None);
    }

    #[test]
    fn a_talk_starts_with_the_preroll_and_ends_once() {
        let mut t = Talk::new();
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
    fn a_talk_ends_by_itself_after_speech_then_quiet() {
        let loud: Vec<u8> = (0..CHUNK / 2)
            .flat_map(|i| (if i % 2 == 0 { 8000i16 } else { -8000 }).to_le_bytes())
            .collect();
        let quiet = vec![0u8; CHUNK];
        let mut t = Talk::new();
        for _ in 0..20 {
            t.chunk(&quiet, IDLE);
        }
        t.chunk(&loud, TALK);
        for _ in 0..(MIN_SPEECH_MS / 20) {
            assert!(!t.chunk(&loud, TALK).contains(&Control::AudioEnd));
        }
        let mut ended = false;
        for _ in 0..(END_QUIET_MS / 20 + 1) {
            ended |= t.chunk(&quiet, TALK).contains(&Control::AudioEnd);
        }
        assert!(ended);
        assert!(dbfs(&loud) > -15.0 && dbfs(&quiet) < -90.0);
    }

    #[test]
    fn live_streams_until_switched_off_and_never_ends_a_talk() {
        let quiet = vec![0u8; CHUNK];
        let mut t = Talk::new();
        assert!(t.chunk(&quiet, IDLE).is_empty());
        match t.chunk(&quiet, LIVE).as_slice() {
            [Control::Live(true), Control::Audio(first)] => assert_eq!(first.len(), 2 * CHUNK),
            other => panic!("{other:?}"),
        }
        // Long quiet never ends it, nor does the talk time limit.
        for _ in 0..(NO_SPEECH_MS / 20 + 10) {
            assert_eq!(t.chunk(&quiet, LIVE), vec![Control::Audio(quiet.clone())]);
        }
        assert!(!t.too_long());
        // Off: no AudioEnd (the brain would transcribe the Live stream).
        assert_eq!(t.chunk(&quiet, IDLE), vec![Control::Live(false)]);
        assert!(t.chunk(&quiet, IDLE).is_empty());
        // A talk going Live keeps streaming; the brain drops the talk.
        t.chunk(&quiet, TALK);
        assert_eq!(
            t.chunk(&quiet, LIVE),
            vec![Control::Live(true), Control::Audio(quiet.clone())]
        );
        assert_eq!(parse("live"), Some(Ctl::Live));
    }

    #[test]
    fn a_cancelled_talk_sends_no_end() {
        let mut t = Talk::new();
        assert_eq!(t.chunk(&[2u8; CHUNK], TALK).len(), 1);
        assert!(t.chunk(&[2u8; CHUNK], CANCEL).is_empty());
        assert!(t.chunk(&[2u8; CHUNK], IDLE).is_empty());
    }
}
