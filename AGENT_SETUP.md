# Agent setup

Instructions for a coding agent that has just cloned this repository. Follow
the section for the machine you are running on. Work through the steps in
order and stop at the first step that fails, then report the exact error.

Detect the machine first:

- Linux (the laptop, Ubuntu): do "Laptop: server".
- Windows (the gaming PC): do "Gaming PC: client".

Rules for both machines:

- Do not commit secrets. The token lives in `~/.config/dictation/env` on the
  laptop and in `dictation.conf` next to the exe on the gaming PC. Neither
  path is inside this repository.
- Do not change the wire format in `server/src/main.rs` or
  `client/src/app.rs` unless you change both sides together.
- Ask the user before using `sudo`, opening firewall ports, or changing
  system settings. Everything else can be done without asking.
- This code has been type-checked and the filler filter is unit tested, but
  it has never been built or run end to end. Expect to fix small build
  errors. Keep fixes minimal and commit them on a branch.

## Laptop: server

Target machine: Lenovo ThinkBook 14 G2 ARE, Ryzen 5 4500U (6 cores),
integrated Radeon graphics, about 5 GB usable RAM, Ubuntu. There is no
NVIDIA GPU, so inference is CPU only. RAM is the tight resource.

### 1. System packages

Check for a C toolchain and curl. Install only what is missing (needs sudo,
so ask first):

```bash
sudo apt-get update
sudo apt-get install -y build-essential pkg-config curl git python3-pip pipx
```

### 2. Rust

```bash
command -v cargo || curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
. "$HOME/.cargo/env"
rustc --version
```

### 3. Model

Download Parakeet TDT 0.6b v3 into `~/models`:

```bash
pipx install huggingface_hub || pip install --user -U huggingface_hub
hf download altunenes/parakeet-rs --include "parakeet-tdt-0.6b-v3/*" --local-dir ~/models
ls -la ~/models/parakeet-tdt-0.6b-v3
```

The loader prefers the full size encoder when both versions are present.
To keep RAM low, the int8 files must be the only model files in the folder.
If `encoder-model.int8.onnx` and `decoder_joint-model.int8.onnx` exist, move
the other `.onnx` and `.onnx.data` files out of the way:

```bash
cd ~/models/parakeet-tdt-0.6b-v3
mkdir -p ../parakeet-fp32-unused
for f in *.onnx *.onnx.data *.onnx_data; do
  [ -e "$f" ] || continue
  case "$f" in *.int8.onnx) ;; *) mv "$f" ../parakeet-fp32-unused/ ;; esac
done
ls -la
```

If the folder has no int8 files, leave it as it is and tell the user. The
full size model needs roughly 2.5 GB of RAM, which is too much for this
laptop while other things are running.

Keep the vocab and config files (`vocab.txt`, `*.json`) where they are.

### 4. Build and test

The build downloads ONNX Runtime from `cdn.pyke.io`. It needs internet.

```bash
cd <repo>
cargo test -p dictation-server
cargo build --release -p dictation-server
```

### 5. Benchmark

Record a short clip, or ask the user for one:

```bash
arecord -f S16_LE -r 16000 -c 1 -d 8 /tmp/clip.wav
./target/release/dictation-server ~/models/parakeet-tdt-0.6b-v3 --bench /tmp/clip.wav
```

Report to the user: model load time, the "x real time" figure from run 2,
the transcript, and peak memory (`/usr/bin/time -v` in front of the command
shows "Maximum resident set size"). The goal is run 2 finishing in about a
second or less for an 8 second clip, with under 1.5 GB of RAM.

### 6. Token and service

Create the token once. Do not print it into any file in the repository.

```bash
mkdir -p ~/.config/dictation
[ -f ~/.config/dictation/env ] || echo "DICT_TOKEN=$(openssl rand -hex 16)" > ~/.config/dictation/env
chmod 600 ~/.config/dictation/env
```

Install the server binary and a user service:

```bash
mkdir -p ~/.local/bin ~/.config/systemd/user
cp --remove-destination target/release/dictation-server ~/.local/bin/
cat > ~/.config/systemd/user/dictation.service <<'UNIT'
[Unit]
Description=Dictation server
After=network-online.target

[Service]
EnvironmentFile=%h/.config/dictation/env
ExecStart=%h/.local/bin/dictation-server %h/models/parakeet-tdt-0.6b-v3
Restart=on-failure

[Install]
WantedBy=default.target
UNIT
systemctl --user daemon-reload
systemctl --user enable --now dictation
systemctl --user status dictation --no-pager
journalctl --user -u dictation -n 20 --no-pager
```

The log should show "model loaded" and "listening on 0.0.0.0:7878".

### 7. System settings (ask the user first)

- Keep the service running after logout: `loginctl enable-linger $USER`
- Allow the port from the LAN only. Find the subnet with `ip -4 addr`, then:
  `sudo ufw allow from <subnet>/24 to any port 7878 proto tcp`
- Stop sleep on lid close: set `HandleLidSwitch=ignore` in
  `/etc/systemd/logind.conf`, then `sudo systemctl restart systemd-logind`.

### 8. Hand over

Tell the user:

- The laptop's LAN IP (`hostname -I`).
- The token, read from `~/.config/dictation/env`. They need both for the
  gaming PC.
- The benchmark numbers from step 5.

Optional: game terms and names go in a text file, one per line. Add
`DICT_HOTWORDS=/home/<user>/.config/dictation/hotwords.txt` to the env file
and restart the service.

## Gaming PC: client

Target machine: Windows. The client must stay near zero load while idle, so
do not add background polling, timers, tray icons, keyboard hooks or extra
threads.

### 1. Rust

```powershell
winget install Rustlang.Rustup
rustup default stable-msvc
```

The MSVC toolchain needs the Visual Studio Build Tools with the "Desktop
development with C++" workload. If the build fails with a linker error,
install them with `winget install Microsoft.VisualStudio.2022.BuildTools`
and add that workload, or switch to `rustup default stable-gnu`.

### 2. Build

```powershell
cd <repo>
cargo build --release -p dictation-client
```

### 3. Install

```powershell
$dir = "$env:LOCALAPPDATA\Dictation"
New-Item -ItemType Directory -Force $dir | Out-Null
# A running client locks the exe. Stop it first (or use Quit in its tray menu).
Stop-Process -Name dictation-client -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 500
Copy-Item target\release\dictation-client.exe $dir
if (-not (Test-Path "$dir\dictation.conf")) { Copy-Item client\dictation.conf $dir }
```

Edit `%LOCALAPPDATA%\Dictation\dictation.conf`:

- `server`: the laptop IP and port, for example `192.168.1.50:7878`. Ask the
  user for the IP.
- `token`: the value from the laptop. Ask the user for it.
- `hotkey` and `mode`: the user chose `RightShift` with `mode = toggle`
  (tap to start, tap to stop). That is the default in the file. Lone
  modifier hotkeys are read through Raw Input in `client/src/rawkey.rs` and
  are not taken away from other apps. Confirm Right Shift is not bound in
  Overwatch or Albion Online and is not their voice chat key.
- `clipboard_apps`: confirm the exe names with the user from Task Manager
  while each game is running. The Albion name in the default file is a guess.

### 4. Test

1. Check the laptop is reachable: `Test-NetConnection <laptop-ip> -Port 7878`
2. Start `dictation-client.exe`. It has no window, only a microphone icon in
   the system tray (it may be under the ^ arrow). Right click it for settings.
3. Open Notepad, tap Right Shift (a chime plays, a small pill appears at
   the bottom of the screen with a transcript panel above it), say a
   sentence with an "um" in it, tap Right Shift again. The sentence should
   be pasted in without the "um", and it should also be on the clipboard.
4. Talk for 30 seconds with normal pauses. Words should appear in the
   panel a few seconds behind you, and the text should paste in one go
   within a couple of seconds of stopping. On the laptop, each
   `piece N: ... behind live` line in the log should stay under a few
   seconds. If it keeps growing, the laptop cannot keep up.
5. Type a capital letter using Right Shift. No sound should play and
   nothing should be recorded.
6. If nothing appears, show the user the last 30 lines of
   `%LOCALAPPDATA%\Dictation\dictation.log` and the laptop's
   `journalctl --user -u dictation -n 30 --no-pager`. Every step is logged.
7. Check idle cost in Task Manager: CPU should read 0% and memory should be
   a few MB. With a modifier hotkey the process wakes briefly on each
   keystroke, which should still read as 0%.

Do not test by typing into a game. In the games listed in `clipboard_apps`
the client only copies text to the clipboard and the user pastes it.

### 5. Start with Windows

Create a shortcut to the exe in the Startup folder:

```powershell
$s = (New-Object -ComObject WScript.Shell).CreateShortcut("$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Startup\Dictation.lnk")
$s.TargetPath = "$env:LOCALAPPDATA\Dictation\dictation-client.exe"
$s.WorkingDirectory = "$env:LOCALAPPDATA\Dictation"
$s.Save()
```

## Known limits

- English works best. The model supports 25 languages but nothing here sets
  one.
- If the first word of a clip is cut off, the microphone is opening too
  slowly. Report it instead of working around it.
- There is no LLM cleanup pass. That is deliberate for this laptop.
