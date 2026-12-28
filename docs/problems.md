# When something goes wrong

For `bad-framing`, check the source frame rate, shot boundaries and crop centres.
Make a new plan with `video_trace` if the file has changed. Use a portrait width
divisible by 18 and keep wide ranges within the video.

A failed call ends with exit code 1 and answers with a code, what happened and
what to do. Over MCP the answer is marked as an error and holds the same text.

```json
{"error": {"code": "unknown-setting", "message": "session_render has no setting sectoin", "hint": "Did you mean section? It has session, out, format, …"}}
```

Follow the hint first. Nothing was changed when a call fails.

| Code | Meaning |
|---|---|
| `bad-value`, `bad-points` | A value of the wrong kind or outside its range |
| `missing-setting`, `unknown-setting` | A setting that is needed, or that does not exist |
| `bad-arguments`, `bad-json`, `unknown-tool` | The call itself cannot be read |
| `unknown-name`, `unknown-track`, `unknown-bus`, `unknown-section`, `unknown-row` | A name that the session or the answer does not have |
| `unknown-effect`, `unknown-instrument`, `unknown-preset` | Look it up with `catalog` |
| `bad-time`, `bad-tempo`, `bad-meter`, `bad-key`, `no-tempo` | Places, lengths and keys. Bars need a tempo |
| `bad-notes`, `bad-note`, `bad-chord`, `bad-rhythm`, `bad-part`, `bad-midi` | Music that cannot be read. The message names the spot |
| `bad-clip`, `bad-instrument`, `bad-soundfont`, `bad-chain`, `bad-section` | A track, an effect or a section that is not right |
| `bad-session`, `bad-operation`, `bad-path`, `loop` | A session or a change that does not fit. `loop` means tracks that wait for each other |
| `bad-layout` | Stems, roles or sections of an audition |
| `no-session`, `no-version`, `no-audition`, `no-finding`, `not-measured` | Nothing of that name has been made yet |
| `exists` | The name is taken |
| `no-file`, `no-folder`, `not-local`, `outside` | Files have to lie on this computer, and results inside the project |
| `unreadable`, `no-sound`, `no-picture`, `mono`, `no-melody`, `nothing-to-write` | The file does not hold what the tool needs |
| `not-written`, `no-ffmpeg` | Writing failed. Formats other than WAV need FFmpeg |
| `unstable` | An effect ran away. Choose gentler settings |
| `mic-permission` | Direct MCP capture is off. Prefer `record_open` or see the recording guide for host opt-in |
| `no-device`, `no-microphone`, `no-window`, `no-recording`, `nothing-running` | Nothing to record with, or nothing recorded |
| `busy`, `still-saving` | A take is running or being saved |
| `cancelled` | The client stopped the call |

## Common questions

- **Quotes get lost.** PowerShell removes quotes inside arguments. Put the
  settings into a file and write `soundcli session_edit @change.json`, or send
  them through standard input with `-`.
- **FFmpeg is missing.** `doctor` shows whether it was found. It has to be on the
  PATH.
- **A setting has no effect.** `session_render --details` shows what every effect
  did. A compressor whose `reductionDb` stays at 0 never reaches its threshold.
- **The disk fills up.** `soundcli cache_clear` removes stored
  measurements and sounds. They come back when they are needed.
- **It should sound as before.** `session_history` lists every version, `--undo`
  goes back one step, `--restore` to any of them.
