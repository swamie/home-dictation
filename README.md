# Home dictation

Tap a key on the gaming PC, talk, tap again (or hold to talk). The laptop transcribes and the
text is typed into the focused app, or copied to the clipboard for games.

- `server/` runs on the Ubuntu laptop. Parakeet TDT on CPU, model kept loaded.
- `client/` runs on the Windows gaming PC. Idle cost is two blocked threads.

Using a coding agent to set this up? Point it at [AGENT_SETUP.md](AGENT_SETUP.md).

## 1. Laptop (Ubuntu)

```bash
# Rust, if not installed
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# Model (about 670 MB for int8)
pip install -U huggingface_hub
hf download altunenes/parakeet-rs --include "parakeet-tdt-0.6b-v3/*" --local-dir ~/models
```

RAM is tight on this laptop, so use the int8 files. The loader prefers the
full size `encoder-model.onnx` when both are present, so move or delete the
non int8 `.onnx` files (and their `.onnx.data` files) and keep
`encoder-model.int8.onnx`, `decoder_joint-model.int8.onnx` and the vocab and
config files.

```bash
cargo build --release -p dictation-server

# Benchmark first. Record 5 to 10 seconds of yourself as a WAV.
./target/release/dictation-server ~/models/parakeet-tdt-0.6b-v3 --bench clip.wav

# Run
DICT_TOKEN=pick-a-secret ./target/release/dictation-server ~/models/parakeet-tdt-0.6b-v3
```

Open the port on the LAN only: `sudo ufw allow from 192.168.1.0/24 to any port 7878 proto tcp`

Optional settings (environment variables):

| Variable | Default | Meaning |
|---|---|---|
| `DICT_BIND` | `0.0.0.0:7878` | Listen address |
| `DICT_TOKEN` | none | Shared secret, must match the client |
| `DICT_THREADS` | `6` | CPU threads for inference |
| `DICT_HOTWORDS` | none | Text file, one name or game term per line |

To start it on boot, save this as `~/.config/systemd/user/dictation.service`,
then run `systemctl --user enable --now dictation` and `loginctl enable-linger $USER`:

```ini
[Unit]
Description=Dictation server
After=network-online.target

[Service]
Environment=DICT_TOKEN=pick-a-secret
ExecStart=%h/dictation/target/release/dictation-server %h/models/parakeet-tdt-0.6b-v3
Restart=on-failure

[Install]
WantedBy=default.target
```

Stop the laptop sleeping when the lid closes: set `HandleLidSwitch=ignore`
in `/etc/systemd/logind.conf`, then `sudo systemctl restart systemd-logind`.

## 2. Gaming PC (Windows)

```powershell
# Rust from https://rustup.rs, then:
cargo build --release -p dictation-client
```

Copy `target\release\dictation-client.exe` and `client\dictation.conf` into
one folder. Edit `dictation.conf`: set `server` to the laptop's IP, set
`token`, and check `hotkey` and `mode`. Run the exe. It has no window. Errors go to
`dictation.log` in the same folder, and you hear the Windows error sound.

To start it with Windows, put a shortcut to the exe in `shell:startup`.

## How it behaves

- Default is Right Shift as a toggle: tap to start (you hear a sound), tap
  again to stop and send. Typing capitals with Right Shift does not trigger
  it, because only a quick tap on its own counts.
- Set `mode = hold` for hold to talk. Any key or combo can be the hotkey.
- A recording stops and sends by itself after `max_seconds`.
- Normal apps: the text is typed in.
- Apps listed in `clipboard_apps` (Overwatch and Albion by default): the text
  is only copied. You hear a short beep, then press Ctrl+V in chat yourself.
  No keystrokes are injected into those games.
- If the focused app cannot be identified, it also falls back to clipboard.
- Taps under 0.35 seconds and silent clips return nothing.
- Fillers removed: um, uh, er, ah, hmm, mm, and a comma bounded "you know".
  "like" is never removed.

## Things to check on day one

- The exe names in `clipboard_apps` match what Task Manager shows for your games.
- Right Shift is not bound to anything in either game. The tap still reaches
  the game, and it must not be your voice chat key.
  While you hold it, Discord or game voice still hears you unless you use
  push to talk there.
- If a normal app runs as administrator, the client must also run as
  administrator to type into it.
- If your first word gets clipped, tell me and the mic can be kept warm.
