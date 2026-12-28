# SoundCLI

[![Tests](https://github.com/SamG-Coder/SoundCLI/actions/workflows/test.yml/badge.svg)](https://github.com/SamG-Coder/SoundCLI/actions/workflows/test.yml)
[Download v0.1.0 Public Alpha](https://github.com/SamG-Coder/SoundCLI/releases/tag/v0.1.0) · [Report an issue](https://github.com/SamG-Coder/SoundCLI/issues)

**A local Rust studio for audio production and vertical video.** Run it from a terminal or connect an agent over MCP. Turn a session into a mix and individual stems, inspect problems down to a timestamp, and export a portrait cut with original and mastered audio. The same tools serve both interfaces.

![A generated song map showing the stereo waveform, loudness, spectrogram, mono loss and timestamped findings](assets/audition.png)

The example above comes from the tutorial below. No account, model weights or hosted service are needed. Audio analysis uses signal processing. A finding is a reason to check a passage, never a verdict on a performance.

## Install

From the source folder with [Rust](https://rustup.rs) 1.90 or newer and a native linker installed, run

```text
cargo install --locked --path .
soundcli doctor
```

For a prebuilt Windows archive, extract it and run `.\soundcli.exe doctor` in PowerShell. Put its folder on PATH to use the shorter commands below. On Windows, use the MSVC Rust toolchain with Visual Studio C++ Build Tools and a Windows SDK. The recorder window is Windows-only. On Linux install `pkg-config` and ALSA headers (Debian/Ubuntu `libasound2-dev`). For an audio workstation without live capture, add `--no-default-features` to the Cargo command.

WAV and synthesis work in Rust. For compressed audio and video, put [FFmpeg and FFprobe](https://ffmpeg.org/download.html) on PATH. Use a build with libx264 and AAC for the default video workflow. NVENC is optional. Check both commands with `-version` from the same environment as your agent.

## First mix in an empty folder

Make a new project directory, enter it, and run these commands. The built-in song uses generated instruments and needs no external samples.

```sh
soundcli session_new night-drive song
soundcli session_render night-drive
soundcli audition night-drive
soundcli audition_sheet --sheet song-map
```

Open the WAV named in the render result and the PNG named by `picture`. The waveform shows peaks, the loudness graph follows perceived level, the spectrogram shows which frequencies are busy, and mono loss shows where combining left and right weakens the sound. Match the time of a finding to the other rows before deciding what to change.

Try one small edit and measure again.

```sh
soundcli session_edit night-drive "tracks.Bass.gain = -4"
soundcli session_render night-drive --stems
soundcli audition night-drive
soundcli session_history night-drive
```

Sessions live in `sessions/`, renders in `out/` and recordings in `takes/`. Keep the entire project, including `.soundcli/` and referenced source files, when moving between machines. Use `--root` to choose a project explicitly. Read [the session guide](docs/sessions.md) for notes, bars, buses and automation.

## Turn a landscape video into a vertical cut

Place a constant-frame-rate, square-pixel landscape MP4 called `clip.mp4` in the project. Start with a small preview.

```sh
soundcli video_trace clip.mp4 --out shots
soundcli reframe clip.mp4 --plan out/shots.json --width 360 --out preview
soundcli reframe clip.mp4 --plan out/shots.json --out portrait
```

Use the actual returned plan path if the name was taken. Review the contact sheet **before** the last command. Motion and edges guide the crop, so a moving background can win over a still performer. [Adjust the shot centres or protect titles](docs/files.md#portrait-video) as necessary. The default export is 1080 × 1920. With source audio, compare the original-sound and mastered versions. Check the first and last words, sync, and framing at every cut.

## Recording and agents

<img src="assets/recorder.png" width="336" alt="Recorder with time, level and a single Record button">

On Windows, `soundcli record_open` prepares a take and waits for a person to press Record. See [recording](docs/recording.md) for backing tracks, count-ins, replay tests and microphone permissions.

For shell automation, start with `soundcli guide`. Use `soundcli tools` for JSON schemas. For a local MCP client, replace the project path below with an existing absolute directory. Use forward slashes on Windows, for example `C:/Music/Project`.

```json
{"mcpServers":{"soundcli":{"command":"soundcli","args":["mcp","--root","/path/to/your/project","--strict"]}}}
```

The server uses standard input and output. The client can receive measurements, paths, images and requested audio excerpts. Immediate microphone capture via MCP defaults to disabled. Read [privacy](PRIVACY.md) and the [trust boundary](SECURITY.md) before granting access.

## Tools

| Tool | What it does |
|---|---|
| **Produce** | |
| `session_new`, `session_show`, `session_edit` | A whole production as one JSON file: notes, chords, rhythms, recordings, effects, buses, master |
| `session_render` | Make the sound: the mix, a section, or every track |
| `session_history` | Every version, what changed, and the way back |
| **Measure and repair a mix** | |
| `audition` | Measure everything and name what stands out, with time, cause and a suggestion |
| `audition_issues`, `audition_read` | Filter the findings, ask about a place, a track or a reading |
| `audition_evidence`, `audition_sheet` | The passage as sound and picture, with a trial of the repair |
| `audition_compare`, `audition_report` | Two versions side by side, a report for people |
| `session_fix` | Try the repairs and keep the ones that helped |
| **Record a person** | |
| `record_open`, `record_start` | Prepare the window, with backing, count-in and lyrics |
| `record_status`, `record_stop` | Watch the take, end it, get its levels and its place in the song |
| `record_devices`, `record_takes` | Microphones and earlier recordings |
| **Single files** | |
| `listen` | Tempo, key, chords, loudness, tone, pitch and faults of a file |
| `notes` | Write down a hummed or played melody, as text or MIDI |
| `clean` | Repair a recording: clicks, hum, noise, bursts, cut peaks |
| `process` | Run effects on a file |
| `separate` | Lift drums or the centre out of a mix, roughly |
| `master` | Loudness, tone and peaks for streaming, podcast, broadcast or club |
| `cache_clear` | Remove cached measurements and renders after approval |
| `convert`, `mux` | Formats, tags and cuts, sound under a video |
| `video_trace`, `reframe` | Follow motion across cuts, edit shot framing and export 9:16 video with original and mastered sound. See [portrait video](docs/files.md#portrait-video). |
| **Everything else** | |
| `batch` | Several steps in one call |
| `catalog`, `guide`, `doctor` | Look things up, learn, check the computer |

`soundcli help TOOL` shows every setting with its range and unit.

## What it cannot do

- It does not hear. Measurements find faults and show balance. Whether a song is
  good is for a person to say.
- It does not sing words, and its instruments are calculated, not sampled. A
  SoundFont can be loaded for more natural ones.
- Taking a mix apart without a learned model stays rough.
- It does not load VST or other plug-ins.

## Documentation

The guide of the program and the documentation are the same files:
[start](docs/start.md), [sessions](docs/sessions.md), [mixing](docs/mixing.md),
[audition](docs/audition.md), [files](docs/files.md),
[recording](docs/recording.md) and [problems](docs/problems.md).

## Taking part

See [contributing](CONTRIBUTING.md) for the test matrix, [architecture](ARCHITECTURE.md) for the processing paths, [changes](CHANGELOG.md) and [roadmap](ROADMAP.md) for release scope. `cargo test` checks the documented command syntax and runs generated audio and video fixtures.
[AGENTS.md](AGENTS.md) explains how the code is laid out. [Experiments](experiments/README.md)
are ideas beside the program, such as pictures that follow sound.

## Licence

[MIT](LICENSE). The licences of the libraries and of the font Fira Sans are in
[THIRD-PARTY.txt](THIRD-PARTY.txt).
