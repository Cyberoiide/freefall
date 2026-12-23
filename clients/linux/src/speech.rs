//! Fork (MYS-409): spoken replies, `--speak`. Every `say` line is spoken as
//! it arrives, on this machine, with no key and no network: piper (an
//! on-device neural voice) writes one WAV per sentence into
//! `$XDG_RUNTIME_DIR`, and `pw-play` plays it. One piper per language stays
//! loaded, so a reply starts fast; a line is spoken by the voice of its
//! language (English or French, [`lang_of`]).
//!
//! piper and the voices are not in git: `packaging/sway/speech-setup.sh`
//! downloads them to `~/.local/share/freefall/speech/` and checks them.
//!
//! The overlay's say bubble shows when its voice starts and types on over
//! the time it speaks. A talk, the stop key or a typed request stops the
//! voice at once; no line starts during a talk, and the microphone keeps
//! nothing it hears while the voice speaks (control.rs), so a reply is never
//! heard back as a request.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// piper's length scale: 0.83 speaks about 20 % faster than the voice's own pace.
pub const LENGTH_SCALE: &str = "0.83";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Fr,
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Fr => "fr",
        }
    }
}

/// Where speech-setup.sh puts piper (`piper/piper`) and the voices (`en.onnx`, `fr.onnx`).
pub fn dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share/freefall/speech"))
}

/// The language of a reply: French when its small words and accents read
/// as French, English when they read as English (a tie too), None when
/// nothing tells ("56": the request's language then).
pub fn lang_of(text: &str) -> Option<Lang> {
    const FR: &[&str] = &[
        "le", "la", "les", "un", "une", "des", "du", "de", "et", "est", "je", "tu", "il", "elle", "nous", "vous",
        "pas", "que", "qui", "pour", "dans", "sur", "avec", "voilà", "oui", "ai", "ton", "ta", "mon", "ma", "mes",
        "au", "aux", "ce", "cette", "fait", "ouvert", "fini", "voici", "rien", "plus", "très", "bien", "bonjour",
        "salut", "merci", "dis", "combien", "fois", "font",
    ];
    const EN: &[&str] = &[
        "the", "an", "and", "is", "are", "i", "you", "it", "to", "of", "for", "with", "this", "that", "done", "opened",
        "your", "my", "not", "yes", "here", "there", "what", "can", "now", "open", "found", "all", "hello", "hi",
        "say", "tell", "me", "how", "much", "times", "sure",
    ];
    let lower = text.to_lowercase().replace('’', "'");
    let (mut fr, mut en) = (0, 0);
    for word in lower.split(|c: char| !(c.is_alphabetic() || c == '\'')) {
        if word.is_empty() {
            continue;
        }
        let elided = ["l'", "d'", "j'", "c'", "qu'", "n'", "s'", "m'", "t'"]
            .iter()
            .find_map(|p| word.strip_prefix(p));
        if let Some(rest) = elided {
            fr += 1 + usize::from(FR.contains(&rest));
            continue;
        }
        if ["'s", "n't", "'m", "'re", "'ll", "'ve"]
            .iter()
            .any(|s| word.ends_with(s))
        {
            en += 1;
        }
        fr += usize::from(FR.contains(&word)) + usize::from(word.chars().any(|c| "éèêàçùûôîœë".contains(c)));
        en += usize::from(EN.contains(&word));
    }
    match (fr, en) {
        (0, 0) => None,
        _ if fr > en => Some(Lang::Fr),
        _ => Some(Lang::En),
    }
}

/// A line cut into sentences, each spoken as soon as piper has it: the
/// first sound waits for the first sentence only.
pub fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        cur.push(c);
        if matches!(c, '.' | '!' | '?' | '…') && chars.peek().is_none_or(|n| n.is_whitespace()) {
            let s = cur.trim();
            if !s.is_empty() {
                out.push(s.to_string());
            }
            cur.clear();
        }
    }
    let s = cur.trim();
    if !s.is_empty() {
        out.push(s.to_string());
    }
    out
}

/// How long a PCM16 WAV (piper writes a 44-byte header) plays, in ms.
pub fn wav_ms(header: &[u8], file_len: u64) -> Option<u64> {
    if header.len() < 44 || &header[..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return None;
    }
    let rate = u64::from(u32::from_le_bytes(header[24..28].try_into().ok()?));
    let channels = u64::from(u16::from_le_bytes(header[22..24].try_into().ok()?));
    let bytes_per_second = rate * channels * 2;
    (bytes_per_second > 0).then(|| file_len.saturating_sub(44) * 1000 / bytes_per_second)
}

fn wav_file_ms(path: &Path) -> Option<u64> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 44];
    f.read_exact(&mut header).ok()?;
    wav_ms(&header, f.metadata().ok()?.len())
}

/// Bumped by every stop: a line from before it never speaks.
static GEN: AtomicU64 = AtomicU64::new(0);
/// A talk is on: no line starts.
static TALKING: AtomicBool = AtomicBool::new(false);
/// The `pw-play` speaking now; a stop kills it.
static PLAYER: Mutex<Option<Child>> = Mutex::new(None);
/// The speaker's queue; set by [`enable`] when the voices are there.
static QUEUE: OnceLock<Sender<Line>> = OnceLock::new();

struct Line {
    text: String,
    lang: Lang,
    generation: u64,
    heard: Instant,
}

fn player() -> std::sync::MutexGuard<'static, Option<Child>> {
    PLAYER.lock().unwrap_or_else(|e| e.into_inner())
}

/// Silence the voice now and drop every line queued.
pub fn stop() {
    GEN.fetch_add(1, Ordering::SeqCst);
    if let Some(mut c) = player().take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// Whether the voice is speaking (the microphone ignores the room meanwhile).
pub fn speaking() -> bool {
    player().is_some()
}

/// The microphone's talk started or ended: a talk stops the voice.
pub fn listening(on: bool) {
    if TALKING.swap(on, Ordering::SeqCst) != on && on {
        stop();
    }
}

/// Turn spoken replies on: start one piper per voice found. Without piper
/// or any voice, say so and stay silent (the bubbles still show).
pub fn enable() -> Result<(), String> {
    let dir = dir().ok_or("HOME is not set")?;
    let bin = dir.join("piper/piper");
    let voices: Vec<(Lang, PathBuf)> = [Lang::En, Lang::Fr]
        .into_iter()
        .map(|l| (l, dir.join(format!("{}.onnx", l.code()))))
        .filter(|(_, p)| p.is_file())
        .collect();
    if !bin.is_file() || voices.is_empty() {
        return Err(format!(
            "no voice in {}: run clients/linux/packaging/sway/speech-setup.sh",
            dir.display()
        ));
    }
    // shortcut: a killed client leaves its two WAVs (RAM, under 1 MB) until logout; sweep dead pids if that grows.
    // Only XDG_RUNTIME_DIR: a fixed name under /tmp could be a symlink planted by another user.
    let out = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or("no XDG_RUNTIME_DIR: speech needs a private folder")?
        .join(format!("freefall-speech-{}", std::process::id()));
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let (tx, rx) = mpsc::channel();
    QUEUE.set(tx).map_err(|_| "speech is already on")?;
    std::thread::Builder::new()
        .name("freefall-speech".into())
        .spawn(move || Speaker::new(bin, voices, out).run(rx))
        .map_err(|e| format!("speech thread: {e}"))?;
    Ok(())
}

/// The session's `notify` hook with speech: a `say` goes to the voice (which
/// shows the bubble when it starts), a stop silences it; the rest, and
/// everything when speech is off, goes on to `inner` (the overlay).
pub fn notifier(inner: Option<Box<dyn FnMut(Value) -> bool>>) -> Option<Box<dyn FnMut(Value) -> bool>> {
    let Some(queue) = QUEUE.get() else { return inner };
    let mut inner = inner;
    let mut asked = Lang::En;
    Some(Box::new(move |v: Value| {
        match v["ev"].as_str() {
            Some("task") if v["state"] == "active" => {
                asked = v["title"].as_str().and_then(lang_of).unwrap_or(asked);
            }
            Some("say") => {
                let text = v["text"].as_str().unwrap_or_default().to_string();
                let line = Line {
                    lang: lang_of(&text).unwrap_or(asked),
                    text,
                    generation: GEN.load(Ordering::SeqCst),
                    heard: Instant::now(),
                };
                if queue.send(line).is_ok() {
                    return true;
                }
            }
            Some("stopped") => stop(),
            _ => {}
        }
        inner.as_mut().is_some_and(|n| n(v))
    }))
}

/// One loaded voice: piper reading JSON lines, answering each with the path
/// of the WAV it wrote.
struct Piper {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
}

impl Piper {
    fn spawn(bin: &Path, model: &Path, warm: &Path) -> Result<Piper, String> {
        let mut child = Command::new(bin)
            .args(["--quiet", "--json-input", "--length_scale", LENGTH_SCALE, "--model"])
            .arg(model)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{}: {e}", bin.display()))?;
        let stdin = child.stdin.take().ok_or("piper has no stdin")?;
        let out = BufReader::new(child.stdout.take().ok_or("piper has no stdout")?);
        let mut p = Piper { child, stdin, out };
        // The first sentence a model speaks is slow (about 0.5 s more): not a reply's.
        p.synth("Ready.", warm)?;
        let _ = std::fs::remove_file(warm);
        Ok(p)
    }

    /// Speak `text` into `wav`; returns once the file is written.
    fn synth(&mut self, text: &str, wav: &Path) -> Result<(), String> {
        let req = json!({ "text": text, "output_file": wav.to_string_lossy() });
        writeln!(self.stdin, "{req}")
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("piper: {e}"))?;
        let mut back = String::new();
        match self.out.read_line(&mut back) {
            Ok(0) | Err(_) => Err("piper ended".into()),
            Ok(_) => Ok(()),
        }
    }
}

impl Drop for Piper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Speaker {
    bin: PathBuf,
    voices: Vec<(Lang, PathBuf, Option<Piper>)>,
    out: PathBuf,
    overlay: Option<crate::overlay::Sink>,
}

impl Speaker {
    fn new(bin: PathBuf, voices: Vec<(Lang, PathBuf)>, out: PathBuf) -> Speaker {
        let mut s = Speaker {
            bin,
            voices: voices.into_iter().map(|(l, p)| (l, p, None)).collect(),
            out,
            overlay: crate::overlay::Sink::new(),
        };
        // Load every voice now: the first reply then waits for no model.
        for i in 0..s.voices.len() {
            s.piper(i);
        }
        s
    }

    fn piper(&mut self, i: usize) -> Option<&mut Piper> {
        let (lang, model, slot) = &mut self.voices[i];
        if slot.is_none() {
            match Piper::spawn(&self.bin, model, &self.out.join("warm.wav")) {
                Ok(p) => *slot = Some(p),
                Err(e) => eprintln!("speech ({}): {e}", lang.code()),
            }
        }
        slot.as_mut()
    }

    fn run(mut self, lines: Receiver<Line>) {
        for line in lines {
            self.speak(&line);
        }
    }

    fn show(&self, text: &str, ms: Option<u64>) {
        if let Some(o) = &self.overlay {
            o.send(&json!({ "ev": "say", "text": text, "ms": ms }));
        }
    }

    fn current(generation: u64) -> bool {
        GEN.load(Ordering::SeqCst) == generation
    }

    /// Speak one line, sentence by sentence; the next sentence is made
    /// while the one before plays.
    fn speak(&mut self, line: &Line) {
        if !Self::current(line.generation) {
            self.show(&line.text, None); // stopped while queued: silent, still readable
            return;
        }
        let lang = line.lang;
        let i = self.voices.iter().position(|v| v.0 == lang).unwrap_or(0);
        let parts = sentences(&line.text);
        let mut shown = false;
        for (n, part) in parts.iter().enumerate() {
            let wav = self.out.join(format!("{}.wav", n % 2));
            let made = match self.piper(i) {
                Some(p) => p.synth(part, &wav),
                None => Err("no voice".into()),
            };
            if let Err(e) = made {
                eprintln!("speech ({}): {e}", lang.code());
                self.voices[i].2 = None; // started again on the next line
                break;
            }
            if !wait(line.generation) || TALKING.load(Ordering::SeqCst) {
                break;
            }
            if !play(&wav, line.generation) {
                break;
            }
            if !shown {
                shown = true;
                let total: usize = parts.iter().map(|s| s.chars().count()).sum();
                let first = part.chars().count().max(1);
                let ms = wav_file_ms(&wav).map(|ms| ms * total as u64 / first as u64);
                self.show(&line.text, ms);
                eprintln!(
                    "speech ({}): first sound {} ms after the reply",
                    lang.code(),
                    line.heard.elapsed().as_millis()
                );
            }
        }
        wait(line.generation);
        if !shown {
            self.show(&line.text, None); // not spoken (a stop, a talk, no voice): the bubble still shows
        } else if let Some(o) = &self.overlay {
            o.send(&json!({ "ev": "say-end" })); // over or cut: the bubble shows the rest now
        }
    }
}

/// Start playing `wav`, unless a stop came first.
fn play(wav: &Path, generation: u64) -> bool {
    let child = Command::new("pw-play")
        .arg(wav)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            eprintln!("speech: pw-play: {e}");
            return false;
        }
    };
    let mut p = player();
    if !Speaker::current(generation) {
        let _ = child.kill();
        let _ = child.wait();
        return false;
    }
    *p = Some(child);
    true
}

/// Wait for the sentence playing to end; false when a stop ended it.
fn wait(generation: u64) -> bool {
    loop {
        {
            let mut p = player();
            match p.as_mut() {
                None => return Speaker::current(generation),
                Some(c) => {
                    if !matches!(c.try_wait(), Ok(None)) {
                        *p = None;
                        return Speaker::current(generation);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_is_spoken_in_its_language() {
        assert_eq!(lang_of("Done. I opened Firefox for you."), Some(Lang::En));
        assert_eq!(lang_of("C'est fait, j'ai ouvert Firefox."), Some(Lang::Fr));
        assert_eq!(lang_of("Voilà, le mode sombre est activé."), Some(Lang::Fr));
        assert_eq!(lang_of("It's on the desktop."), Some(Lang::En));
        assert_eq!(lang_of("Je n’ai rien trouvé."), Some(Lang::Fr));
        assert_eq!(lang_of("There are 3 tabs open in Firefox."), Some(Lang::En));
        assert_eq!(lang_of("56"), None);
        assert_eq!(lang_of("Firefox"), None);
        assert_eq!(lang_of("Hello!"), Some(Lang::En));
        assert_eq!(lang_of("combien font 7 fois 8"), Some(Lang::Fr));
    }

    #[test]
    fn a_talk_cuts_the_voice_and_drops_its_line() {
        let line = GEN.load(Ordering::SeqCst);
        *player() = Some(Command::new("sleep").arg("30").spawn().unwrap());
        assert!(speaking());
        listening(true);
        assert!(!speaking() && !wait(line));
        // Only the start of a talk stops: a line that comes during it stays current.
        let during = GEN.load(Ordering::SeqCst);
        listening(true);
        listening(false);
        assert!(Speaker::current(during));
    }

    #[test]
    fn a_line_splits_into_sentences() {
        assert_eq!(sentences("Done. Firefox is open!"), vec!["Done.", "Firefox is open!"]);
        assert_eq!(sentences("Version 3.5 is out"), vec!["Version 3.5 is out"]);
        assert_eq!(sentences("  Ok?  Yes…  "), vec!["Ok?", "Yes…"]);
        assert!(sentences("   ").is_empty());
    }

    #[test]
    fn a_wav_header_gives_its_length() {
        let mut h = [0u8; 44];
        h[..4].copy_from_slice(b"RIFF");
        h[8..12].copy_from_slice(b"WAVE");
        h[22..24].copy_from_slice(&1u16.to_le_bytes());
        h[24..28].copy_from_slice(&22_050u32.to_le_bytes());
        assert_eq!(wav_ms(&h, 44 + 44_100), Some(1000));
        assert_eq!(wav_ms(&[0u8; 44], 1000), None);
        assert_eq!(wav_ms(&h[..10], 1000), None);
    }
}
