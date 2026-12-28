# Sessions

A session is one JSON file in `sessions/`. This one is complete:

```json
{
  "soundcli": "session/1",
  "title": "Night Drive",
  "tempo": 100,
  "meter": "4/4",
  "key": "A minor",
  "swing": 0.2,
  "sections": [["1", "Verse"], ["5", "Chorus"]],
  "tracks": [
    {"name": "Drums", "instrument": "drums",
     "parts": [{"at": "1", "times": 8, "pattern": {"kick": "x...x...x...x...", "snare": "....x.......x...", "hat": "x.x.x.x.x.x.x.x."}}]},
    {"name": "Bass", "instrument": "bass-guitar", "gain": -3,
     "parts": [{"chords": "Am7 | Dm7 G7 | Cmaj7 | E7", "times": 2, "play": {"line": "1 - . 1 5 - 1 ."}}],
     "fx": "compressor ratio=4 | duck by=Drums amount=4"},
    {"name": "Lead", "instrument": "lead", "gain": -4, "pan": 0.15, "sends": {"Room": -12},
     "parts": [{"at": "5", "notes": "A4:1/4 C5 E5:1/2 | D5:1/4 B4 G4:1/2 | C5:1/4 B4 G4 E4 | E4:4"}]}
  ],
  "buses": [{"name": "Room", "fx": "reverb kind=hall decay=2 mix=1"}],
  "master": {"fx": "master-gentle", "loudness": -14, "ceiling": -1}
}
```

## The whole

| Setting | Meaning |
|---|---|
| `tempo` | BPM, or changes: `[["1", 90], ["9", 96], ["17", 96, "ramp"], ["25", 80]]` |
| `meter` | `"4/4"`, or changes: `[["1", "4/4"], ["9", "6/8"]]` |
| `key` | `"A minor"`, `"F# dorian"`. Makes Roman numerals possible in chords and guides pitch effects |
| `swing` | 0 straight to 1 triplets on eighths, or `{"amount": 0.6, "note": "1/16"}` |
| `loose` | 0 exact to 1 human. Small differences in time and strength |
| `length`, `loop` | Fixed length such as `"8 bars"`. With `"loop": true` the end flows back into the start |
| `sections` | Names for places. `session_render --section Chorus` renders one |
| `intended` | Places that are meant to be so, for the audition: `[{"from": "17", "to": "18", "kinds": ["silence"], "why": "break"}]` |

Places: `"5"` is bar 5, `"5.3"` its third beat, `"5.3+1/8"` an eighth later,
`"5-1/8"` an eighth before. A number is seconds, `"1:02.5"` too.
Lengths: `"1/8"`, `"1/4."` (dotted), `"1/8t"` (triplet), `"2 bars"`, `"3 beats"`,
`"250 ms"`, or seconds as a number.

## Tracks

`name`, `role`, `instrument` with `parts`, or `clips` of recordings, or both.
Then `fx`, `gain` in dB, `pan` from -1 to 1, `sends` to buses in dB, `to` for a
bus instead of the master, `mute`, `solo`, and `swing` or `loose` of its own.

`gain`, `pan`, sends and many effect settings can move:
`"gain": [["1", -6], ["9", -6], ["10", -2]]` holds, then rises over one bar.
A third value `"hold"` jumps instead.

`role` tells the audition what the track is for: `lead-vocal`, `backing-vocal`,
`drums`, `kick`, `snare`, `percussion`, `bass`, `guitar`, `piano`, `keys`,
`pad`, `strings`, `synth`, `lead`, `texture`, `music`, `effect`. Without it the
name and the instrument decide.

`instrument` is a name from `catalog instruments` or an object with settings:
`{"type": "synth-bass", "cutoff": 600}`. `{"type": "sampler", "file": "a.wav"}`
plays a sound file, `{"type": "soundfont", "file": "a.sf2", "sound": "Strings"}`
a sound of a SoundFont.

## Parts

Each part has one of `notes`, `chords`, `pattern` or `midi`, and may have `at`
(place, otherwise the start), `times` or `until` to repeat, `length` of one
round, `transpose` in semitones, `force` and `gate` as factors.

**Notes** are text. A length is a note value such as `:1/4`, or a number of beats
such as `:4`, and stays until the next one. `R` rests, `|` checks that the bar is full, `~` joins a note to the one before, `@0.5` plays softly and
brackets hold a chord:

```json
{"at": "1", "notes": "C4:1/4 E4 G4:1/8@0.5 R [C4 E4 G4]:1/4 | ~G4:1/2 A4:1/4. R:1/8"}
```

or a list of `[beat, note, length, force]`, with beats from 0:

```json
{"at": "1", "notes": [[0, "C4", 1, 0.8], [1.5, "E4", 0.5], [2, ["C4", "G4"], "1/2"]]}
```

**Chords** share their bar evenly. `C:3 G/B:1` gives beats, `%` repeats the bar,
`-` rests. Names such as `Am7 Cmaj9 F#m7b5 Gsus4 E7#9 D/F#`, or with a key
`i iv7 V7 bVI`.

```json
{"at": "1", "times": 2, "chords": "Am7 | Dm7 G7 | Cmaj7 | %", "play": {"style": "strum", "pattern": "D.DU.UDU"}}
```

| `play.style` | What it does |
|---|---|
| `hold` | Whole chords, led smoothly from one to the next. `low: true` adds a left hand |
| `strum` | Guitar shapes. D down, U up, X damped, . rest |
| `pick` | Single strings: `"line": "b 3 2 3 1 3 2 3"`, 1 is the highest string, b the bass |
| `arp` | One note after another: `order` up, down, up-down, random, `octaves`, `steps` |
| `stabs` | Chords in a rhythm: `"pattern": "x..x..x."` |
| `bass` | The usual one for basses: `"line": "1 - 5 8"` with 1 root, 3 and 5 chord tones, 8 octave, - hold, . rest. Or `pattern` for the root alone |

`steps` sets the length of a step, usually `1/8`. `centre` moves the chords.

**Patterns** are rows of steps, sixteenths unless `steps` says otherwise. x hit,
X strong, o soft, 1 to 9 exact, r roll, . rest, `E(5,16)` spreads five hits over
sixteen steps. Rows are drums (`catalog drums` lists all) or notes such as `C2`:

```json
{"name": "Kit", "instrument": "808-drums", "parts": [{"at": "1", "times": 4, "steps": "1/16", "pattern": {"kick": "X.....x...x.....", "clap": "....x.......x...", "hat": "x.x.x.xrx.x.x.x.", "cowbell": "E(5,16)"}}]}
```

**MIDI**: `{"midi": "song.mid", "track": "Piano"}` plays a file. Without `track`
all of it.

## Clips

```text
{"file": "takes/voice.wav", "at": "5", "from": 2.5, "to": 34.2, "gain": -2}
```

`from` and `to` are seconds inside the file. `fade-in`, `fade-out`, `reverse`,
`pitch` in semitones (`voice: true` keeps the character of a voice), `channel`
(left, right, mono), `loop` with a count or `until` a place. To fit a tempo use
one of `stretch` (2 is twice as long), `bpm` (tempo of the recording), `fit`
(`"4 bars"`), or `warp` with pairs of file seconds and places:
`[[0.21, "5"], [2.68, "6"]]`.

## Effects

`fx` is text, `"high-pass freq=80 | compressor ratio=3 attack=8"`, the name of a
chain such as `vocal-lead`, or a list of objects:
`[{"type": "compressor", "ratio": 3}]`. Every effect also takes `mix` (0 to 1),
`channel` (left, right, mid, side), `during` (`["5", "9"]`) and `on`.
Some listen to another track: `duck by=Kick`, `gate by=Snare`, `vocoder by=Voice`.

## Buses and master

A bus collects tracks that name it in `to` or `sends`. Use sends for a shared
room (`reverb mix=1`), `to` for a group such as all drums. `master` has `fx`,
`gain`, `loudness` (LUFS, or `streaming`, `podcast`, `broadcast`, `club`) and
`ceiling` in dBTP.

## Changing a session

```sh
soundcli session_edit night-drive "tracks.Bass.gain = -4" "tracks.Lead.pan = 0.2"
soundcli session_edit night-drive "add tracks.Bass.fx = bell freq=250 gain=-3"
soundcli session_edit night-drive "tracks.Bass.fx.compressor.ratio = 5"
soundcli session_edit night-drive "rename tracks.Lead = Solo" "move tracks.Solo = 0"
soundcli session_edit night-drive "remove tracks.Pad" --note "Too much at once"
```

`add tracks = {...}` adds a track, `duplicate tracks.Vox = Vox 2` copies one,
`merge tracks.Bass = {"gain": -3, "pan": 0}` sets several values at once. List
entries are reached by name, by effect type, or by number from 0.
