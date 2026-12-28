# Mixing

Numbers cannot tell taste, but they show most mistakes. Start with levels, then
space, then tone. Change few things at a time and compare.

## Levels

All instruments play equally loud at `gain` 0, about -23 LUFS. Good first levels:

| Track | Gain |
|---|---|
| Drums | 0 |
| Bass | -2 to -4 |
| Lead voice or melody | 0 to -3 |
| Guitars, keys | -6 to -9 |
| Pads, strings | -10 to -14 |
| Textures, noise | -18 to -24 |

`session_render` lists the loudness of each track. In a song the lead usually
sits 3 to 6 LU above the parts around it. Recordings are not levelled: use
`normalize to=-23` as their first effect, then set the fader.

## Chains to start from

| Sound | Chain |
|---|---|
| Lead voice | `vocal-lead`, then a send to a room at about -12 |
| Backing voices | `vocal-backing`, panned to both sides, 6 dB below the lead |
| Speech | `speech` |
| Drums | `drum-bus` |
| Bass | `bass-solid \| duck by=Drums amount=3` |
| Acoustic guitar, piano | `high-pass freq=100 \| bell freq=300 gain=-2` |
| Overdriven guitar | `guitar-crunch` on `electric-guitar` |
| Shared room | bus with `reverb kind=room decay=1.4 mix=1 \| high-pass freq=200` |

## Space

- One or two shared reverbs as buses. Send everything a little, not one track a
  lot. Cut the low end of the return at 200 Hz.
- Keep kick, bass and lead in the middle. Pan pairs of parts to opposite sides,
  0.3 to 0.6. Play the mix in mono in mind: `width` above 1.5 costs level there.
- `delay time=1/8. mix=0.15` gives a lead depth without washing it out.

## Tone

- `high-pass` on everything that is not bass or kick, 80 to 200 Hz.
- Two parts in the same range hide each other. `carve by=Voice` on the other part
  lowers only the frequencies the voice needs, only while it sings. Or cut one by
  2 to 3 dB where the other matters, or move it an octave.
- Mud lies around 200 to 400 Hz, harshness around 2.5 to 5 kHz, hiss of S sounds
  around 6 to 9 kHz (`de-esser`).

## Arrangement

A mix is easier when fewer things happen at once. Give each section one thing
that is new and take one away before it. Use `riser`, `impact`, a drum fill or
half a bar of silence before a chorus. The map in `session_show` makes empty and
crowded bars visible.

## Loudness goals

| Goal | LUFS | dBTP |
|---|---|---|
| `streaming` | -14 | -1 |
| `apple`, `podcast` | -16 | -1 |
| `broadcast` | -23 | -1 |
| `club` | -9 | -0.5 |

The report of the master tells how hard the limiter works. More than 4 dB often
means that one track has peaks which a `compressor` or `clipper` should hold.

## Checking

`audition` finds most of what goes wrong in a mix: a covered voice, mud, a
harsh part, level lost on one loudspeaker. Its topic in the guide explains how.
