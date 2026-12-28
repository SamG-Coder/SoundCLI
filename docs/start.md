# Start

soundCLI is a sound studio without knobs. You say what you want in text or JSON,
it answers in JSON with numbers and file names. You cannot hear, so work in a
loop: change, measure, read what the numbers say, change again.

## The loop

1. `soundcli session_new night-drive song --tempo 96 --key "A minor"` starts a
   production from a template. `empty` starts with nothing.
2. `soundcli session_show night-drive` shows tracks, levels and which bars each
   track plays.
3. `soundcli session_edit night-drive "tracks.Bass.gain = -4"` changes it. Send
   many changes in one call. Either all of them apply or none.
4. `soundcli session_render night-drive` writes the mix and reports loudness,
   peaks and every track. Add `--section Chorus` for one section only.
5. `soundcli audition night-drive` measures it completely and names what stands
   out: where, how strong, why, and what may help. `soundcli session_fix
   night-drive` tries those repairs and keeps the ones that helped.
6. Decide what is still worth changing. Go back to 3, or hand the file over.

Single files need no session:

```sh
soundcli listen song.mp3
soundcli clean takes/voice.wav --trim
soundcli process voice.wav --fx "vocal-lead | reverb mix=0.12"
soundcli master mix.wav --loudness streaming --style gentle
soundcli convert mix-master.wav --format mp3 --format flac
```

To record a person, prepare the only window there is and wait:

```sh
soundcli record_open verse --with night-drive --at 9
soundcli record_status --wait 600
```

`soundcli guide` lists the topics that explain each of these: sessions, mixing,
audition, files, recording and problems.

## Rules worth knowing

- One project folder. Everything is written inside it: `sessions/`, `takes/` for
  recordings, `out/` for results, `.soundcli/` for stored measurements.
- Nothing is replaced. A second `mix.wav` becomes `mix (2).wav`, and every change
  to a session is a version you can return to with `session_history --undo`.
- Never switch a microphone on unless the person asked for it.
- Same input, same output. Rendering twice gives the same sound, so a difference
  between two results comes from your change.
- Levels are LUFS for loudness and dBTP for peaks. Places in a session are bars
  such as `5`, `5.3` (bar 5, beat 3) or seconds as a number. Lengths are note
  values such as `1/8`, `"2 bars"`, or seconds.
- Names of settings are written in small letters with dashes. A wrong name is
  answered with the right one.
- A failed call answers `{"error": {"code", "message", "hint"}}`. Follow the hint.

## Finding things

```sh
soundcli catalog
soundcli catalog compressor
soundcli catalog keys
soundcli catalog --find warm
soundcli help session_render
soundcli guide sessions
```

Settings can be given as `--setting value`, as `setting=value`, as one JSON
object, from a file with `@settings.json`, or from standard input with `-`. The
last two avoid quoting problems in PowerShell.
