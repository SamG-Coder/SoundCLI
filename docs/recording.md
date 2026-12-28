# Recording

The recorder is the only window of soundCLI. It shows one button, the length, the
level and what is happening. An agent prepares it, a person sings or plays.

## The usual way

```sh
soundcli record_open verse --with night-drive --at 9 --without Voice --say "Second verse, softly"
soundcli record_status --wait 600
```

1. `record_open` shows the window with everything prepared. The microphone is off.
2. The person presses Record, hears one bar of clicks and then the backing in
   their headphones, and sings. Stop ends the take, and so does the end of the
   backing.
3. `record_status --wait` answers when the take is finished: the file, its length,
   its levels, `advice` in plain words, and a `clip`.
4. Put the `clip` into the session as it is. It names the place in the song and
   the second at which the backing began, so the take lies in time.

```sh
soundcli session_edit night-drive "add tracks = {\"name\": \"Voice\", \"role\": \"lead-vocal\", \"clips\": [{\"file\": \"takes/verse.wav\", \"at\": \"9\", \"from\": 2.5}], \"fx\": \"vocal-lead\"}"
```

## Microphone access

Use `record_open` on Windows when someone is ready to sing. They choose
when to press Record. The command returns before the take starts. Wait with
`record_status` and use `record_stop` to finish. The current project owns the
take. Use the same root in each command.

`record_start` is immediate. Ask for permission for this take before using it.
In normal Windows builds it waits for the recorder window. If the window
cannot open, recording fails. Closing the recorder ends the take. The window
can be obscured or minimized. Live device support needs the record feature.

Two independent settings are read from the host environment. Only set them
for a specific trusted process.

| Setting | Effect |
|---|---|
| `SOUNDCLI_MCP_MIC=1` | Lets an MCP client request immediate microphone capture, including in a batch. Off by default. |
| `SOUNDCLI_HEADLESS=1` | Allows immediate capture without a window. Required for live recording on Linux and macOS. Off by default. |

Both are required for immediate MCP capture without a window. Neither is
needed for `--replay`. A replay reads a file in real time instead of opening
the microphone. For a quick check use a local recording you can discard.

```sh
soundcli record_start practice --replay sample.wav --seconds 5
soundcli record_status --wait 10
```

Recording metadata and takes can identify people. Keep them out of public
issues and source control. See [privacy](../PRIVACY.md).

## Settings

| Setting | Meaning |
|---|---|
| `name` | The take becomes `takes/NAME.wav`. An older one is never replaced |
| `with`, `at`, `without` | Backing from a session or a file, where it begins, tracks to leave out |
| `count-in`, `tempo`, `click` | Beats before the backing, their tempo, clicks through the whole take |
| `backing-gain` | Level in the headphones in dB |
| `silence` | End by itself after this many seconds of silence |
| `seconds` | Longest take |
| `device`, `inputs` | Another microphone, or one socket of an interface |
| `say` | Lyrics or a hint, shown in the window |
| `replay` | Use a file instead of a microphone, to try things out |

`record_devices` lists the microphones without switching one on. A person can
also choose one with a right click in the window. `record_takes` lists what has
been recorded.

## Good to know

- Use headphones. Otherwise the microphone records the backing as well.
- `advice` tells when a take is too quiet, cut off at the top, or has dropouts.
  Then ask for another take. `clean` can repair the rest.
- A take is written to disk while it runs. It survives when something stops the
  program.
- The recording itself is never changed. Effects belong on the track.
- The window exists on Windows. On other systems `record_start` and `record_stop`
  require explicit headless opt-in for live takes.
