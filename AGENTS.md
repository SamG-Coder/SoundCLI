# For agents

## Using soundCLI

Run `soundcli guide` first, then the topic you need. The short version:

- One call does one thing and answers in JSON. Read `warnings` and `hint`.
- Work in a loop: `session_edit`, `session_render`, `audition`, again.
- You cannot hear. Say what was measured, never that something sounds good.
- Never switch a microphone on unless the person asked for it. Prefer
  `record_open`, so they press Record themselves.
- Do not play sounds or publish files without being asked.
- Send many changes in one `session_edit`, and many steps in one `batch`.

## Changing the code

| Folder | Holds |
|---|---|
| `src/cli.rs`, `src/mcp.rs` | The two ways in. Both only read arguments and call a tool |
| `src/tools/` | Every tool: name, text, settings, example, function |
| `src/session/` | The session format, changes, versions, rendering, repairs |
| `src/music/`, `src/clock.rs` | Notes, chords, rhythms, bars and tempo |
| `src/synth/` | Instruments |
| `src/fx/` | Effects and ready-made chains |
| `src/audition/` | Measurements, findings, pictures, reports |
| `src/listen.rs`, `src/separate.rs`, `src/clean.rs`, `src/master.rs` | Work on single files |
| `src/param.rs`, `src/files.rs`, `src/cache.rs` | Settings, the project folder, stored results |
| `src/dsp.rs`, `src/filter.rs`, `src/meter.rs`, `src/stretch.rs` | Shared signal processing |
| `src/record/` | Recording and its window |
| `docs/` | The guide. It is built into the program |

Rules that keep it whole:

- `cargo test`, `cargo clippy --all-targets` and `cargo fmt --check` stay clean.
- A new setting goes into the list of its tool or effect. Help, JSON Schema,
  checks of the range and hints follow from that list by themselves.
- Settings are small letters with dashes, measured results are camelCase.
- A mistake is answered with `problem(code, message, hint)`. The hint says what to
  do. A new code goes into `docs/problems.md`.
- Every example in `docs/` is run through the parser by a test.
- The same input has to give the same samples. Chance comes from a fixed seed.
- Never replace a file of the user. `files::output` finds a free name.
- No learned models, no network, no telemetry.
- Tests make their own sounds. Do not add recordings of people.
