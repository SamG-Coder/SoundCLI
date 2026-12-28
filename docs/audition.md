# Audition

An audition measures a session or a finished file and tells what stands out:
where, how strong, how sure, why it may be so and what may help. It is all
arithmetic. The same file always gets the same findings. It cannot tell whether
a song is good.

## The usual way

```sh
soundcli audition night-drive
soundcli audition_issues --severity medium --full
soundcli audition_evidence lead-covered-0041.20
soundcli session_fix night-drive
soundcli session_history night-drive --undo
```

`session_fix` makes a small change for each finding, renders and measures again,
and keeps only what helped. `--propose` shows its ideas without trying them.

For a finished song, hand over its stems when you have them. Without stems the
sound is measured, but nobody can say which part causes what.

```sh
soundcli audition mix.wav --stems stems --roles '{"vox 1": "lead-vocal"}'
```

## Reading a finding

- `class` says what kind of statement it is. `confirmedError` is a fault in the
  file, `measuredAnomaly` is unusual and measured, `artisticIssue` is a matter of
  taste, `intentionalEffect` is a fade or something you marked, and
  `insufficientEvidence` has several explanations.
- `severity` and `score` say how much attention it deserves.
- `confidence` says how sure the measurement is, not how important it is.
- `suggestedActions` are first steps to try. `audition_evidence` tries the first
  one and shows the reading before and after.

Fix faults first, then what hides the lead, then tone. Leave a finding alone when
the music wants it.

## Questions

| Question | Command |
|---|---|
| Which words are hard to hear? | `soundcli audition_issues --kind lead-covered --full` |
| What hides the voice, and where? | `soundcli audition_read --view tracks --track Voice` |
| How do the sections compare? | `soundcli audition_read --view sections` |
| What happens around 0:41? | `soundcli audition_read --view range --from 0:40 --to 0:43` |
| Where does it lose most on one speaker? | `soundcli audition_read --view rank --metric mono-loss --count 3` |
| Does it work on a phone? | `soundcli audition_read --view sound --topic playback` |
| Is the singer in tune? | `soundcli audition_read --view voices` |
| What did my change do? | `soundcli audition_compare BEFORE AFTER` |
| Can I see it? | `soundcli audition_sheet --sheet song-map` |
| Something to hand on? | `soundcli audition_report` |

## Kinds of findings

- **Faults:** clipping, flat-tops, true-peak, dropout, bad-splice, click,
  repeated-block, abrupt-start, abrupt-ending, dc-offset, mains-hum
- **Level and time:** limiting, pumping, silence, silent-start, silent-ending,
  fade-in, fade-out, level-jump, little-contrast
- **Tone:** tone-balance, broad-resonance, narrow-tone, steady-notes,
  low-end-swell, mud, boxy, harsh, bright, dull, thin
- **Stereo:** mono-loss, channel-imbalance, channel-delay, comb-filter, wide-bass
- **Between tracks:** lead-covered, lead-covered-throughout, shared-range,
  pile-up, no-part-forward, second-lead, reverb-over-words, kick-covered,
  bass-cancellation, percussion-flam, part-harsh, part-boomy, two-tunings,
  stem-position, stem-drift
- **Voices:** sibilance, plosive, off-pitch, pitch-jump, hard-tuning,
  voice-change, double-timing, double-pitch, ragged-entrance, ragged-ending

A kind that was looked for and not found is answered as such.

## On purpose

Mark what is meant to be so, in the session or in the call. It then counts as an
effect and no longer as a finding.

```text
"intended": [{"from": "17", "to": "18", "kinds": ["silence"], "why": "break before the chorus"}]
```

## Other limits

`--limits '{"audio": {"mono-loss-db": 3}}'` changes when something is reported.

| Group | Setting | Usual |
|---|---|---|
| audio | `true-peak-limit` in dBTP, `limiter-window-db` | -1, 0.3 |
| audio | `level-jump-lu`, `silence-dbfs`, `silence-seconds` | 6, -60, 0.25 |
| audio | `mono-loss-db`, `mono-seconds`, `balance-db` | 4, 0.2, 3 |
| audio | `tonal-shift-db`, `tone-balance-db`, `tone-db`, `tone-share` | 6, 6, 12, 0.5 |
| audio | `click-ratio`, `click-dbfs`, `dc-dbfs`, `mains-hz` | 14, -48, -60, [50, 60] |
| balance | `lead-audibility` from 0 to 1, `lead-seconds` | 0.45, 0.3 |
| balance | `contest-db`, `collision-ms`, `flam-ms` | 3, 30, [20, 60] |
| balance | `double-lead-db`, `reverb-db` | 3, 3 |
| voice | `low-hz`, `high-hz`, `periodicity`, `note-seconds` | 65, 900, 0.7, 0.08 |
| voice | `jump-semitones`, `double-ms`, `double-cents` | 3, 40, 35 |
| voice | `sibilance-db`, `phrase-gap` in seconds | 9, 0.35 |

## Where the numbers come from

Loudness follows ITU-R BS.1770 and EBU R 128. Whether a voice is heard follows
the weights of the speech intelligibility index, ANSI S3.5, over a model of
masking in the ear. The usual tone of released music is a smooth curve through
the description of Pestana, Ma, Reiss, Barbosa and Black (AES 135, 2013), so
treat it as a rough guide. None of this replaces a person who listens.
