# Freefall on sway: talk, it clicks (fork)

This fork makes the Linux client drive the mouse and keyboard on sway, by voice:

- `freefall-linux --listen --mode drive` keeps one session open. It takes request after request from a FIFO
  (`$XDG_RUNTIME_DIR/freefall.ctl`) and from the microphone (`pw-record`, with 300 ms kept from before the key press).
- Press **Super+Z** and talk; it acts when you stop talking (or press Super+Z again). **Super+Escape** stops everything (`freefall.sway`).
  `echo 'text open firefox' > $XDG_RUNTIME_DIR/freefall.ctl` types a request.
- Before a risky step (send, delete, pay, a password) the companion shows the macOS confirm pill with a
  countdown (at most 10 s): **Super+Y** does it, **Super+Shift+N** or **Super+Escape** cancels it, and the
  countdown running out cancels it. A yes in the first 0.5 s, or right after the agent's own input, does not count.
- **Super+Shift+Z** switches Live mode on and off (below). `--live` starts the client with Live on.
- **Super+Shift+F** turns Freefall off and on. Off stops the companion, the client (no screen capture, no
  microphone) and the brain; on starts them again, even after a crash loop, and so does the next login.
- Mouse and keys go through the RemoteDesktop portal of xdg-desktop-portal-luminous (`luminous-user.sh`
  installs it for one user, no root). The portal remembers the screen and "AlwaysAllow" for `ai.freefall.app`.
- Screenshots come from `grim` (install it), one fresh capture per frame: luminous's PipeWire stream can stop
  for good. The log says which one is in use (`screen capture: grim, eDP-1`). Only the shared screen is captured,
  and only while the portal session is open. With two screens on, luminous does not say which one is shared, so
  the PipeWire stream is used.
- `freefall-overlay` draws the macOS companion (the drop, its states, flight, trail, ripple, pill and speech
  bubble) on a click-through layer-shell surface, from events on `$XDG_RUNTIME_DIR/freefall-overlay.sock`.
  It follows your pointer when the input relay runs (below); otherwise it rests where the agent acted, or at the bottom right.
- `open "App"` starts an installed app through its desktop entry (`gtk-launch`).
- `--speak` (off by default) speaks every `say` reply as it arrives, on the machine, with no key and no network:
  piper (an on-device voice) and `pw-play`. A reply is spoken by its language's voice, English or French (the
  request's language when the reply has no words, as "56"). The say bubble shows when the voice starts and types on
  while it speaks. Super+Z (a new talk), Super+Escape and a typed request stop it at once; no reply starts during a
  talk, and the microphone keeps nothing it hears while the voice speaks. First sound after the reply, on the Dell:
  about 0.1 to 0.2 s in English, 0.3 to 0.5 s in French (its voice runs at 44.1 kHz), up to about 0.9 s when the first
  sentence is very long. Not with `--live` (its model has its own voice). Two piper processes stay loaded (about
  100 MB each). Install the voices once with `speech-setup.sh` (about 150 MB to `~/.local/share/freefall/speech`,
  each file checked against its SHA-256), then add `--speak` to `ExecStart` in `freefall-client.service`.
  `speech-setup.sh --en en_US-joe-medium --fr fr_FR-siwis-medium` changes a voice (the script lists the voices it knows); restart `freefall-client` after.
- Drawing (MYS-410): `--listen` sends the `draw` capability and the overlay draws what the Mac draws: the answer
  card, note cards, boxes, circles, arrows, steps, labels, ink, and Guide's `point` (the companion flies there, with
  a label and a box around an element). The overlay takes no clicks, so the answer card's Copy and close are keys:
  `echo copy > $XDG_RUNTIME_DIR/freefall.ctl` copies the answer (`wl-copy`), `echo clear > ...` clears the drawings
  (one Esc; the brain hears it), and Super+Escape clears and stops. An answer fades after a reading time (20 s to
  2 min) and one too long for the card is cut, with a note that Copy takes all of it. Suggested keys, not in
  `freefall.sway` yet: `bindsym $mod+c exec ... 'echo copy > ...'` and `bindsym $mod+x exec ... 'echo clear > ...'`.
  `freefall-overlay --render EVENTS.jsonl OUT.png` draws the overlay offscreen (no compositor needed).
- `--mode guide` explains, points and draws, and never acts.

Setup: build luminous from the AUR with `makepkg`, then

```sh
clients/linux/packaging/sway/luminous-user.sh xdg-desktop-portal-luminous-*.pkg.tar.zst
uv venv -p 3.12 .venv && uv pip install -p .venv/bin/python -e ".[voice,local-stt]"
.venv/bin/freefall speech-model install parakeet:v3
clients/linux/packaging/sway/speech-setup.sh   # only for --speak
clients/linux/packaging/sway/install.sh
```

## Your mouse and keys take over (MYS-408)

Touch the mouse, the touchpad or a key while the agent acts and it pauses, as on the Mac; Esc twice stops
everything. On Wayland no app sees global input, so this needs read access to `/dev/input/event*`.

The choice: **not** the `input` group (every program you run could then read every keystroke, passwords
included), but a small system service that reads them and passes on almost nothing:

- `freefall-input-relay` runs as a systemd *system* service under a throwaway `DynamicUser`, the only one with
  the `input` group, sandboxed (no network, no home, only input devices).
- It writes only `move N dx dy`, `down`, `key`, `esc`, `scroll` (and `dev N id` per device) to
  `/run/freefall-input.sock`, which only your user can open. No key code leaves it, and nothing logs one.
- The agent's own input never shows up: the luminous portal injects through sway's virtual pointer and keyboard,
  which have no device node. uinput devices (ydotool, other portals; bus 6, `/devices/virtual/input`) are skipped.
  So a key remapper that works through uinput (keyd, kanata) hides its keyboard from takeover.
- The pointer position is an estimate: the relay's motion scaled by your libinput settings (`swaymsg -t get_inputs`):
  1 + speed for mice and flat touchpads, libinput's speed-dependent curve for adaptive touchpads; clamped to the outputs, and reset to where the agent moved it on every agent move. The overlay gets
  `pointer {x, y}` at most 30 times a second and springs to pointer + (24, 20), except while working or waiting.
  It starts in the middle of the screen and drifts a little (on the Dell's touchpad, 25 px median over 45 s).

Install once (root):

```sh
clients/linux/packaging/sway/install.sh                 # builds freefall-input-relay too
sudo clients/linux/packaging/sway/input-relay-install.sh
systemctl --user restart freefall-client
```

Without the relay, `freefall-client` logs `takeover: no input relay at /run/freefall-input.sock` once and only
Super+Escape stops the agent. Relay logs: `journalctl -u freefall-input` (device names only).

## Live mode (MYS-404)

Live mode is OpenAI Skydive's trick: a realtime model hears you and watches the screen, and it is meant to act
while you are still talking, with no end of talk to wait for. On the fixture it has not done that yet: every
click came after the sentence ended (below). Press **Super+Shift+Z** (`echo live` into the FIFO) to switch it
on. The client prints who gets the microphone and the screen. The companion shows *Live*, a bubble with what you
say and one with what it answers (`--speak` does not read these out: the Live model has its own voice). Press
it again to switch Live off; push to talk (Super+Z) then works as before. Super+Escape or Esc twice stops
everything, Live included. When the brain refuses or loses Live (no key, quota, network), Live switches off by
itself and Super+Z works.

- While Live is on, the microphone and the screen go to the Live model, `live_provider` (default
  `gemini-live:gemini-live-1`, Google). The brain sends only speech, with 0.3 s before it and 1 s after it,
  and frames at most 768 px wide (one a second while you talk, one every 3 s otherwise). Targets are found
  on the full frame by the grounder (`gemini-computer-use:gemini-3.5-flash-lite`, the same key).
- The key: a free one from Google AI Studio (aistudio.google.com/apikey) goes in
  `~/.local/state/freefall/secrets.env` as `GEMINI_API_KEY=...`, mode 600. `freefall-brain.service` reads it
  with `EnvironmentFile=`. The config names only the variable; the key is never in git.
- With on-device speech (`stt = "parakeet:v3"`) the brain refuses Live, as if your voice had to stay on this
  computer. `live_allowed = true` in `~/.config/freefall/config.toml` allows it. Push to talk stays on device.
- Measured on the fixture screen (dry-run, `gemini-live-1`, 3 runs of one short sentence, with the Wi-Fi uplink
  full of other traffic: 240-330 ms ping). *Listening* shows 1.8-4 s after you start talking. The first click
  comes 13.7-25.6 s after you stop: 9-18 s in Gemini (the transcript and the tool call), then 5-9 s in the
  grounder. Gemini sent the tool call with the end of speech, never during it. The full uplink is the likely
  cause of the delay; a quiet line is not measured yet.
- The free key has a small quota: after a few test sessions Gemini closed with "You exceeded your current quota"
  (code 1011), and Live switched off.

Logs: `journalctl --user -fu freefall-client`, timings: `freefall replay ~/.local/state/freefall/runs`.
