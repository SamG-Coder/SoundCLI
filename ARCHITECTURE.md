# How a request becomes a file

1. `src/bin/soundcli.rs` starts the program. `src/cli.rs` reads shell arguments and `src/mcp.rs` handles one local newline-delimited JSON-RPC connection. MCP jobs share one project. Progress and cancellation travel separately from the result.
2. `src/tools/` defines the parameters, examples and implementation of each operation. `src/param.rs` checks values. Keep the schema and shell surface together by changing this definition first.
3. `src/files.rs` selects the project, resolves inputs and names new exports. `src/media.rs` probes files and decodes audio. WAV support lives in `src/wav.rs`. External codecs use FFmpeg.
4. `src/session/` resolves notes and recordings onto the timeline. Instruments and effects live in `src/synth/` and `src/fx/`. `src/cache.rs` reuses intermediate renders. `build.rs` fingerprints source and lockfile changes.
5. `src/audition/` measures the signal, stores reusable stage results, classifies findings and renders sheets. A measured overlap can be intentional. Check evidence and remeasure edits before accepting them.

## Two paths worth tracing

**Recorder.** Start at `src/tools/record.rs` for permission checks, then `src/record/mod.rs` for project locks, worker launch and recovery. The recorder runs beyond the requesting command. The Windows window and audio input are separate from the CLI. File replay exercises take handling without a microphone.

**Portrait export.** `src/tools/portrait.rs` probes the source, scans reduced grayscale frames and estimates a horizontal centre from motion and edges. Shot boundaries allow a new centre without dragging the crop through a cut. A saved plan separates analysis from rendering. Inspect its keyframes, then render with the same source and wide intervals. The review sheet samples the result. It cannot certify subject identity or every frame.

See [AGENTS.md](AGENTS.md) for the module map and [contributing](CONTRIBUTING.md) for regression tests.
