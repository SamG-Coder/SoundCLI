# Sound files

Everything here takes files and writes new ones into `out/`. WAV works without
help. Other formats and videos need FFmpeg.

## Learn what is in a file

```sh
soundcli listen song.mp3
soundcli listen takes/voice.wav --detail phrases --detail notes
soundcli listen song.wav --picture
```

`listen` tells format, loudness, tempo, first bar, key, chords, the pitch range
of a single voice, tone, stereo width and whatever looks wrong. `--detail` adds
the times of `phrases`, `chords`, `beats`, `attacks` or `notes`, or the `tone`.

`notes` writes down a melody, for one voice or instrument at a time:

```sh
soundcli notes takes/hum.wav --tempo 96 --key "A minor" --grid 1/8
soundcli notes takes/hum.wav --midi hum
```

The note text fits into a session as it is. A hummed idea becomes a bass line or
a string part that way.

## Repair a recording

```sh
soundcli clean takes/voice.wav --trim
soundcli clean takes/voice.wav --propose
```

`clean` looks for cut peaks, clicks, hum, rumble, bursts of air, steady noise and
sharp S sounds. It treats only what is there, and takes a repair back when it
does not help or changes the sound itself. The answer holds the effects as text,
ready for a track of a session.

## Change the sound

```sh
soundcli process voice.wav --fx "vocal-lead | reverb mix=0.12"
soundcli process guitar.wav --fx "tune amount=0.6" --key "G major"
soundcli process loop.wav --fx "delay time=1/8. mix=0.2" --tempo 92
```

`catalog effects` lists the effects, `catalog chains` the ready-made ones, and
`catalog NAME` all settings of one.

## Finish and convert

```sh
soundcli master mix.wav --loudness streaming --style gentle
soundcli master mix.wav --reference reference.wav --match 0.4
soundcli convert mix-master.wav --format mp3 --format flac --tags '{"title": "Night Drive"}'
soundcli convert interview.mp4 --format wav --from 1:20 --to 2:05
```

Loudness goals are in `catalog loudness`.

## Take a mix apart

```sh
soundcli separate mix.wav --into drums
soundcli separate mix.wav --into voice
```

The two new files add up to the original exactly. There is no learned model
inside, so expect a rough lift: drums come out 3 to 7 dB clearer, a lead voice
gains less when it is already loud. Fine for practice tracks and loops, not for a
clean solo voice.

## Sound under a video

```sh
soundcli mux clip.mp4 out/mix.wav --out clip-final
soundcli mux clip.mp4 music.wav --at 3.5 --keep -12
```

The picture is copied, never encoded again. `--keep` mixes in the old sound.

## Portrait video

Use a constant-rate landscape source with square pixels. FFmpeg and FFprobe
must be available. The default H.264 encoder uses the CPU. Use NVENC on
supported NVIDIA hardware. All processing is local.

```sh
soundcli reframe clip.mp4 --out portrait
soundcli video_trace clip.mp4 --out shots
soundcli reframe clip.mp4 --plan out/shots.json --width 360 --wide '[[0,4]]' --out preview
soundcli reframe clip.mp4 --plan out/shots.json --encoder nvenc --sound mix.wav --out final
```

The trace follows motion and edges. It cannot identify a singer or read text.
Inspect the PNG review sheet for background motion, faces near the edge and
multiple performers. Each shot in the JSON has start and end times in seconds.
Its frames start with a key at the shot start. Each key has an absolute time
and a horizontal centre x from 0 to 1. Set pan to true on the destination key
to move from the previous key. Otherwise the position changes at that time.
You can also supply a studio vision.json plan. Use wide intervals to preserve
the entire picture for titles and credits. Repeat these intervals on export.

The default size is 1080 by 1920. The original audio version keeps AAC when
available. Other audio is encoded to AAC. The final version uses the supplied
aligned sound or gentle mastering at -14 LUFS with a -1.6 dBTP ceiling. Check
the final encode with audition. Silent sources without a sound get one version.

## Several steps at once

`batch` runs tools in one call and hands results on. `$1.file` is the file of
the first answer, `$last.file` that of the step before.

```sh
soundcli batch '[{"tool": "master", "files": "mix.wav"}, {"tool": "convert", "files": "$1.file", "format": "mp3"}]'
```
