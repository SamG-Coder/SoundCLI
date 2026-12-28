# Contributing to SoundCLI

Install the prerequisites in [the README](README.md). Tests use FFmpeg and FFprobe with H.264 and AAC. Run the following in the source directory on a trusted checkout.

```text
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo check --locked --no-default-features --all-targets
cargo test --locked --no-fail-fast
cargo build --release --locked --bins
```

The default suite uses generated fixtures. Recorder tests replay files, including a recovery case that stops its own worker. They do not certify physical device routing. Windows is the target for the visible recorder. Test the minimum Rust version with `cargo +1.90.0 check --locked --all-targets`.

## Make a change

- Follow [the module map](ARCHITECTURE.md). Put settings in the tool definition. Include units, defaults, a useful failure hint and one working example.
- Add a regression test. For DSP, state sample rate, channel count, tolerances and the property measured. For video, generate a short FFmpeg test pattern and verify both timing and geometry.
- Update `docs/` alongside the code. The built-in guide uses these files. Tests parse shell and JSON examples and check tool names and error codes.
- Never contribute a real recording, identity reference, private project, credential or absolute user path. Use generated fixtures. Keep production code local and model-free.
- Describe the change, tests, operating system, and anything you could not check. Redact logs. Use [private reporting](SECURITY.md) for sensitive problems.

## Package a candidate

Use PowerShell 7 from the source folder. The second command expects a fresh Windows release build under `target/release`.

```text
pwsh -File scripts/package.ps1 -Source
pwsh -File scripts/package.ps1
```

Each command writes an archive, a SHA-256 sidecar and a staging directory under `dist/`. Choose a fresh `-Destination` for repeat builds. The script refuses to overwrite an existing candidate. Check the hash with `Get-FileHash` and inspect the extracted source, including dotfiles. Run the test suite again there. The manual release workflow produces review artifacts only. It does not create a tag or publish a release.

Before publication verify the project URL and license notices, check the CI matrix, test the packaged executable in a new directory, and review [remaining manual checks](ROADMAP.md).
