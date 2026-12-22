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
  Wayland gives no pointer position, so it rests where the agent acted, or at the bottom right.
- `open "App"` starts an installed app through its desktop entry (`gtk-launch`).

Setup: build luminous from the AUR with `makepkg`, then

```sh
clients/linux/packaging/sway/luminous-user.sh xdg-desktop-portal-luminous-*.pkg.tar.zst
uv venv -p 3.12 .venv && uv pip install -p .venv/bin/python -e ".[voice,local-stt]"
.venv/bin/freefall speech-model install parakeet:v3
clients/linux/packaging/sway/install.sh
```

Logs: `journalctl --user -fu freefall-client`, timings: `freefall replay ~/.local/state/freefall/runs`.
