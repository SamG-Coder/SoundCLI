# Reporting and operating safely

Report sensitive issues privately to the repository owner through GitHub private vulnerability reporting if enabled. If unavailable, request a private contact in an issue without posting sensitive details. Include the version, OS, a minimal synthetic reproduction and the observed impact. Never include private media, tokens or a full environment dump.

## Trust boundary

Run as an ordinary user in a dedicated, trusted local folder. By default the CLI can read files outside the project. Start an agent with `soundcli mcp --root /absolute/project --strict`. Configure the following in the **host environment**.

| Setting | Effect |
| --- | --- |
| `SOUNDCLI_STRICT=1` | Same explicit input path checks as `--strict`. The command-line @file shorthand is unavailable. |
| `SOUNDCLI_INPUT_DIRS` | Additional existing absolute read directories in strict mode. Separate with semicolons on Windows or colons on Unix. Leave unset for project-only inputs. |
| `SOUNDCLI_MCP_MIC=1` | Allows an MCP request for immediate recording. Leave unset for click-to-record on Windows. |
| `SOUNDCLI_HEADLESS=1` | Permits live capture without a window. An MCP server still needs the separate microphone permission. |

Strict mode checks resolved input paths. It is **not an OS sandbox**. Tools share the host process permissions. Use OS isolation for untrusted inputs. Avoid mutable shared directories, junctions, symlinks and media playlists containing nested references. Use trusted FFmpeg and FFprobe executables on PATH. Media commands limit FFmpeg input protocols to file and pipe. Keep decoders current and allow disk space for intermediate PCM and video.

Review each batch, especially writes, recording and cache removal. MCP annotations are client hints. Restrict the executable, environment and project directory at the host. A client with shell access can invoke the CLI directly.

See [privacy](PRIVACY.md) for retained data and [recording](docs/recording.md) for opt-in details.
