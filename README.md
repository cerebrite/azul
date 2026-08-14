# rewind

A replay buffer for Windows. It holds the last N seconds of your screen in
memory, writes them to an MP4 when you press a key, and does nothing else.

Measured at 1920×1080/60, over twelve seconds each, with the replay buffer
running throughout:

| | CPU | |
| --- | --- | --- |
| Capture, convert and encode, no window | 3.1% of one core | what the work itself costs |
| Application, panel put away | 3.2% of one core | how it sits while you play |
| Application, panel open | 3.8% of one core | |

About 157 MB resident, 60.0 fps, no dropped frames.

## Install

Grab the installer from [Releases](../../releases). It puts `rewind` in the
Start Menu, offers to start it with Windows, and uninstalls from Add/Remove
Programs like anything else.

You need an NVIDIA GPU. See [Requirements](#requirements).

## What it does

- **Replay buffer** — rolling N seconds in RAM, saved by a global hotkey.
- **Manual recording** — start/stop, staged to disk so a crash still leaves a
  playable file.
- **Separate audio tracks** — game, chat and microphone as distinct tracks in
  the MP4, so they can be muted and balanced in an editor rather than being
  mixed down at capture time.
- **Trim editor** — with a decoded preview, exporting by copying frames rather
  than re-encoding them.

## How it stays cheap

Frames never touch system memory or the CPU:

```
Windows Graphics Capture → D3D11 texture (stays on the GPU)
  → compute shader, BGRA → NV12
  → NVENC, DirectX device type (no CUDA)
  → encoded packets → ring buffer in RAM
```

Encoded packets are buffered rather than raw frames, which is what makes a long
buffer affordable: two minutes of 1440p is tens of megabytes, not tens of
gigabytes.

A few decisions that matter more than they look:

- **Colour conversion is ours.** NVENC's built-in ARGB conversion picks a
  matrix and range you cannot control, which is the usual cause of washed-out
  clips. The shader takes its coefficients from a constant buffer, so BT.709 /
  BT.601 and limited / full range are settings, and the choice is written into
  the file so players reproduce it. Verified against the reference values.
- **Eviction drops a whole group of pictures at a time.** Dropping individual
  packets would leave the buffer starting on a frame referencing pictures that
  are gone, which no decoder can open.
- **Every keyframe repeats its parameter sets**, so any buffered range is
  self-describing and can be cut anywhere.
- **Audio gaps are filled with silence.** WASAPI loopback delivers *nothing*
  while the render device is idle, so a briefly silent game produces a gap, not
  silence — which would shorten the audio track against video and make
  everything after it play early.
- **Trimming copies bytes.** No quality loss, no encoder time. The cost is that
  a cut can only start at a keyframe, so the in-point snaps backwards and the
  editor tells you by how much.

## Requirements

- Windows 10 2004 or newer (per-process audio capture needs it)
- An NVIDIA GPU with NVENC; the driver's `nvEncodeAPI64.dll` is loaded at
  runtime, so the binary still starts without one and reports why
- Rust 1.82+, MSVC build tools, LLVM (for `bindgen`)

## Building

```
cargo build --release
```

The NVENC bindings are generated from a vendored `nvEncodeAPI.h`. If `bindgen`
cannot find `libclang`, set `LIBCLANG_PATH` (`.cargo/config.toml` points at the
usual location).

## Using it

```
rewind                     open the window
rewind --headless          run with no window
rewind --list              list capturable displays and windows
rewind --recover           mux a recording interrupted by a crash
rewind --trim in.mp4 out.mp4 2.5 8.0
                           cut a clip without re-encoding it
```

Settings live in `%APPDATA%\Rewind\config.toml`, written with defaults on first
run, and every one of them is editable in the Settings tab: codec, preset,
tuning, rate control, GOP length, B-frames, lookahead, adaptive quantisation,
colour matrix and range, buffer length, memory ceiling, audio sources and
hotkeys.

Default hotkeys are `Ctrl+Shift+F9` to save a clip and `Ctrl+Shift+F10` to
start or stop a recording.

## Layout

| crate | what it does |
| --- | --- |
| `nvenc-sys` | Raw NVENC FFI, generated from a vendored header, loaded from the driver at runtime |
| `nvenc` | Safe encoder over D3D11 textures |
| `capture` | Windows Graphics Capture and the NV12 conversion shader |
| `audio` | WASAPI capture, per-process isolation, AAC via Media Foundation |
| `mux` | MP4 writer and reader, written from scratch |
| `core` | Replay buffer, recording, trimming, config, hotkeys |
| `app` | The window and the command line |

## Tests

```
cargo test
```

82 tests. The ones worth knowing about check things that are easy to get subtly
wrong and hard to notice later: the colour conversion against reference BT.709
values, that the ring buffer always yields a decodable range, that MP4 chunk
offsets point at the right bytes, and that a trimmed clip's samples are
byte-identical to the source's.
