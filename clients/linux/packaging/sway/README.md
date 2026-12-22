# Freefall on sway: talk, it clicks (fork)

This fork makes the Linux client drive the mouse and keyboard on sway, by voice:

- `freefall-linux --listen --mode drive` keeps one session open. It takes request after request from a FIFO
  (`$XDG_RUNTIME_DIR/freefall.ctl`) and from the microphone (`pw-record`, with 300 ms kept from before the key press).
- Press **Super+Z** and talk; it acts when you stop talking (or press Super+Z again). **Super+Escape** stops everything (`freefall.sway`).
  `echo 'text open firefox' > $XDG_RUNTIME_DIR/freefall.ctl` types a request.
- Before a risky step (send, delete, pay, a password) the companion shows the macOS confirm pill with a
  countdown (at most 10 s): **Super+Y** does it, **Super+Shift+N** or **Super+Escape** cancels it, and the
  countdown running out cancels it. A yes in the first 0.5 s, or right after the agent's own input, does not count.
- `--live` streams the microphone all the time to a Live model (needs `GEMINI_API_KEY` or an OpenAI key).
- Mouse and keys go through the RemoteDesktop portal of xdg-desktop-portal-luminous (`luminous-user.sh`
  installs it for one user, no root). The portal remembers the screen and "AlwaysAllow" for `ai.freefall.app`.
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
- The pointer position is an estimate: the relay's motion scaled by your libinput speed (`swaymsg -t get_inputs`),
  clamped to the outputs, and reset to where the agent moved it on every agent move. The overlay gets
  `pointer {x, y}` at most 30 times a second and springs to pointer + (24, 20), except while working or waiting.
  It starts in the middle of the screen and can drift on a touchpad (acceleration depends on finger speed).

Install once (root):

```sh
clients/linux/packaging/sway/install.sh                 # builds freefall-input-relay too
sudo clients/linux/packaging/sway/input-relay-install.sh
systemctl --user restart freefall-client
```

Without the relay, `freefall-client` logs `takeover: no input relay at /run/freefall-input.sock` once and only
Super+Escape stops the agent. Relay logs: `journalctl -u freefall-input` (device names only).

Logs: `journalctl --user -fu freefall-client`, timings: `freefall replay ~/.local/state/freefall/runs`.
