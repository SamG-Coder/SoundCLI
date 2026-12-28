# Experiments

Ideas that are tried out with soundCLI and are not part of it. They are not
built, tested or released with the program, and they may change or disappear.

An experiment is a program of its own. It uses soundCLI like everybody else: it
runs commands and reads the JSON answers.

## Pictures that follow sound

| What it needs | Where it comes from |
|---|---|
| Bars and beats | `soundcli listen song.wav --detail beats` |
| Every hit | `soundcli listen drums.wav --detail attacks` |
| When somebody sings | `soundcli listen voice.wav --detail phrases` |
| The melody with its times | `soundcli notes voice.wav` |
| One track alone | `soundcli session_render song --stems` |
| The sound under the finished picture | `soundcli mux picture.mp4 song.wav` |

## 3D performer

The first experiment is a digital singer with a band. A game engine renders them,
and they move to a recording. The people in it are real, so their models and
photos stay private, and the code that depends on them is not here. soundCLI
makes the sound for it and puts it under the picture with `mux`.
