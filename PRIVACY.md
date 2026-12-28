# What stays on disk

SoundCLI processes media locally. It has no telemetry or cloud account. A shell, agent, MCP client or subprocess is a separate program with its own privacy settings. The client can send tool results to a remote provider.

| Location | What to protect |
| --- | --- |
| `takes/` | Recorded audio and take information |
| `sessions/` | Editable arrangements, lyrics and paths to source material |
| `out/` | Mixes, reports, stems, shot plans, contact sheets and video |
| `.soundcli/` | Local state including history, cached renders, measurements and recorder settings |

**Use a separate project per artist.** Keep source recordings and working folders out of a public checkout. Reports, pictures and diagnostics can include names, paths and device information. Review them before sharing. A Git ignore rule cannot remove a previously committed file.

## Consent and cleanup

- `record_open` prepares the Windows controls and waits for a click. `record_start` requests immediate capture. Ask the performer first. Use `record_status` and `record_stop` from the same project. Closing an agent session is not a stop command.
- For a microphone-free test, use [file replay](docs/recording.md). Only configure the host permissions described there for trusted clients.
- MCP can include images and short audio in responses. Use a project with synthetic inputs when demonstrating the software.
- `cache_clear` removes cached files under `.soundcli/cache`. It does not erase project history, recordings, external copies or MCP conversations. When archiving, keep the source media and project together.
