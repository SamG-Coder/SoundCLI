# Changelog

## 0.1.0 — Public Alpha

- Local CLI and stdio MCP tools for sessions, synthesis, recording, mixing, mastering and timestamped analysis.
- Portrait motion tracing, editable shot plans, review sheets and paired audio exports.
- Strict project input option and explicit host permissions for direct MCP capture and headless recording.
- Separate cache removal. Replace `doctor --clear-cache` in older scripts with `cache_clear` after user approval. `doctor` only reports status.
- Portrait input checks for rotation, pixel aspect, frame rate and size. Use a normalized landscape source for unsupported formats.
- Source and Windows packaging, synthetic examples, automated tests and contributor documentation.
