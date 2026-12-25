# Sound assets

Drop your audio files here with these exact names:

| File | When it plays |
|------|---------------|
| `shoot.wav` | Every shot fired — yours and everyone else's |
| `footstep.wav` | Every stride — yours and everyone else's |

`.wav`, `.ogg` and `.mp3` all work. Files are read at startup, so replacing one
only needs a restart, not a rebuild. If a file is missing the game still runs,
that effect is simply silent and a line is printed on the terminal.

## What makes a good file here

**Mono, and short.** Every sound is placed in the maze — panned left/right,
delayed on the far ear, muffled when it is behind you or through a wall — so any
stereo image in the source is discarded, and long clips overlap themselves.

* `shoot` — the whole clip is used, tail included. Under ~1.5 s is ideal.
* `footstep` — should be **one** footfall, roughly 0.2–0.4 s. Packs are often
  sold as a loop of somebody walking; the loader detects that and cuts out the
  first step, printing what it kept. A purpose-made single step still sounds
  better than an automatic cut.

Anything longer than 2.5 s is truncated.

Free sources: [freesound.org](https://freesound.org), [opengameart.org](https://opengameart.org),
[kenney.nl/assets/sci-fi-sounds](https://kenney.nl/assets/sci-fi-sounds).

## Tuning

Volumes, audible ranges, footstep cadence and how strongly walls muffle are all
named constants at the top of [`client/src/audio.rs`](../../src/audio.rs).
