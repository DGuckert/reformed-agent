---
name: elevenlabs-sound-design
description: Write ElevenLabs sound effect prompts, loops and packs.
version: 1.2.0
author: Teknium (teknium1), Hermes Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  hermes:
    tags: [audio, sound-effects, elevenlabs, game-audio, foley]
    related_skills: []
---

# ElevenLabs Sound Design

Turns a request for a sound ("a coin pickup for my platformer", "rain ambience I can loop", "a UI
sound pack") into good `elevenlabs_sound_effect` calls, picks the file format for where the sound is
going, converts it locally when the destination needs it, and delivers it. Every generation is billed
to the user's ElevenLabs account; local processing is free.

Adapted from the `elevenlabs-sound-design` skill of the `elevenlabs-sound-effects` Hermes Agent
plugin. Its Python post-processing script (`loopcheck`, `loopfix`, `pack`) is not included; use
`ffmpeg` directly as described below.

## When to Use

- The user asks for a sound effect, foley, ambience, UI sound, stinger, whoosh, drum loop or a set of them.
- The user wants a generated sound converted (ogg/wav/mp3), made mono or levelled.
- The user is building game audio: positional one-shots, variation sets for an engine's random picker, loops.
- Don't use for: speech or voices (the text-to-speech tools), full songs.

## Prerequisites

- The `elevenlabs_sound_effect` tool: set `ELEVENLABS_API_KEY` and enable the
  `elevenlabs_sound_effects` toolset. A restricted ElevenLabs key needs the **Sound Effects**
  permission. When ElevenLabs refuses a key over a missing permission, the tool passes its error
  through: tell the user to enable that permission on the key.
- Optional, for conversion: `ffmpeg` on PATH of the machine the agent runs on. Check with
  `terminal(command="ffmpeg -version")`; without it skip processing and deliver the original.

## Tool arguments (exact names from the tool schema)

| Argument | Values | Notes |
|---|---|---|
| `prompt` | text, at most 450 characters | Required. What the sound is. The tool refuses longer prompts before any request. |
| `duration_seconds` | 0.5-30 | Omit to let ElevenLabs choose (billed a flat amount). Set it for anything that must fit a slot (UI blip, cut); billed per second of the request. When the user names a length, pass it here, not in the prompt: the tool refuses a prompt that names a length without it. |
| `loop` | true/false | Seamless loop (ambience, beds, engine hums). |
| `prompt_influence` | 0-1 (default 0.3) | Higher = more literal, lower = more varied. |
| `model` | `eleven_text_to_sound_v2`, `eleven_text_to_sound_v3` | Omit to use the user's setting. |

The format is a user setting (`elevenlabs_sound_effects.output_format` in config.yaml: mp3, Ogg Opus
or 48/44.1 kHz WAV), not an argument; convert locally when one sound needs another format. Never
invent other arguments.

## Writing the prompt (ElevenLabs' prompting guide)

Source: ElevenLabs, "Sound effects → Prompting guide",
https://elevenlabs.io/docs/capabilities/sound-effects

1. Simple effects: a clear, concise description of source + action + surface/space:
   "Glass shattering on concrete", "Heavy wooden door creaking open", "Thunder rumbling in the distance".
2. Sequences: describe the order of events with "then"/"followed by":
   "Footsteps on gravel, then a metallic door opens".
3. Musical elements: genre, tempo, key: "90s hip-hop drum loop, 90 BPM", "Vintage brass stabs in F minor".
4. Audio terms the model understands: impact, whoosh, ambience, one-shot, loop, stem, braam, glitch, drone.
5. Add what you know about the destination: "short, dry, no reverb" for UI; "distant, wide stereo"
   for ambience; "single hit, no tail" for one-shots that a game engine will layer.

Keep one sound per call. For a set, make one call per sound with a consistent style phrase
("soft, rounded, wooden, short decay") repeated in every prompt so the pack sounds like one family.

## Loops

- Set `loop: true` and a `duration_seconds` long enough to avoid obvious repetition (6-20 s for
  ambience, a whole number of bars for music: at 90 BPM one 4/4 bar is 2.667 s).
- Loops can come back longer than requested, and the bill follows the request. Measure the file
  before quoting its length: `ffprobe -v error -show_entries format=duration -of csv=p=0 FILE`.
- Never fade a loop's edges: fades dip to silence at every repeat.
- MP3 adds a short silence at the start (encoder padding), so never use MP3 for gapless loops in an
  engine; convert loops to OGG or WAV.

## Format by destination

| Destination | Deliver | Why |
|---|---|---|
| Godot, Unity, Unreal, web games | OGG (Vorbis) for music/ambience loops, WAV for short one-shots; mono for positional sounds, stereo for ambience, music and UI | engines import both; OGG keeps loops small, WAV avoids decode cost and MP3 padding on one-shots. A sound placed in the world (footstep, hit, door, creature) is a point source the engine attenuates and pans, so it ships mono by convention |
| Video editing | WAV 48 kHz | the video standard; no generation loss |
| App/UI sounds | WAV (or OGG on Android/web) | short, sample-accurate start |
| Chat (Telegram, Discord, Slack, WhatsApp) | MP3 | plays inline on most chat apps; Ogg Opus and WAV may arrive as plain file attachments |

## Converting with ffmpeg

Run these with `terminal`; `-n` makes ffmpeg refuse to overwrite an existing file.

```
ffmpeg -n -i IN -c:a libvorbis -q:a 5 OUT.ogg           # OGG Vorbis
ffmpeg -n -i IN -c:a pcm_s16le OUT.wav                  # 16-bit WAV
ffmpeg -n -i IN -ac 1 OUT.wav                           # mono, for positional sounds
ffmpeg -n -i IN -af loudnorm=I=-16:TP=-1.5 OUT.wav      # level a one-shot to -16 LUFS
```

-16 LUFS suits chat and web, -23 broadcast video, -14 to -18 games.

## Game sound sets (variations)

Sounds a game repeats (footsteps, impacts, sword swings, pickups) need several takes that the engine
picks between at random, or the repetition is obvious. ElevenLabs has no seed or batch option: each
take is its own call.

1. Brief: the sound, its surface or material, and how many takes (4-8 for footsteps and impacts,
   3-4 for rarer sounds). Quote the cost: takes x the per-sound bill.
2. Generate each take with the SAME prompt, the same `duration_seconds`, and `prompt_influence`
   around 0.2-0.3 so the takes differ. Add the destination to the prompt ("single hit, no tail,
   dry"): the engine adds the room.
3. Level every take to one target (the `loudnorm` line above), and downmix positional sounds to mono.
   Takes at different loudness stand out when the engine picks at random.
4. Name the takes with one base name, numbered (`footstep_gravel_01.wav`, `_02`...), which is how
   engine random containers expect them.
5. In the engine (say so when you deliver): import the files, then put the takes in its random
   picker: a Sound Cue Random node or a MetaSound in Unreal, an Audio Random Container in Unity 6, an
   `AudioStreamRandomizer` in Godot 4. Loops need the engine's loop flag set on import.

## Procedure

1. Settle the brief before spending: what the sound is, where it goes (engine, video, UI, chat), and
   the length. Ask only for what you can't infer. Completion: you can fill `prompt`, `duration_seconds`
   and `loop`.
2. State the cost before a set or a long sound. The tool's `billed_characters` reports the real
   charge when ElevenLabs sends it: read it from the first result and use it for the rest of a set.
   Completion: the user knows the size of the spend.
3. Call `elevenlabs_sound_effect`. For variations, call it again with the same prompt (and a lower
   `prompt_influence` for more variety). Completion: each call returned `success` and a `sound_id`.
4. Convert only when the user asked for it or the destination needs it.
   Completion: ffmpeg exited 0 for every file, or you report its error.
5. Deliver: put each sound's `media_tag` (`MEDIA:<file_path>`) on its own line in your reply, with one
   line of text before it. Files you made from it go on their own `MEDIA:<abs path>` lines after it;
   say which one to use for what. The file path appears ONLY on its `MEDIA:` line, never in prose.
   Completion: every sound produced is on exactly one `MEDIA:` line.
6. End with what was made: per sound the format and the credits billed. Offer the next step
   (variations, shorter/longer, a loop, the other model).

## Pitfalls

- The format can't be chosen per call; convert locally instead of changing the user's setting.
- ElevenLabs documents 44.1 kHz WAV for its Pro plan and above and 192 kbps MP3 for Creator and
  above. If the account's plan refuses a format, the tool reports "ElevenLabs returned HTTP 4xx: ...":
  report it and suggest the default format.
- Prompts over 450 characters are refused by the tool before any request; shorten them.
- Conversion runs where the `terminal` tool runs. With a non-local terminal backend (Docker, SSH,
  Modal) the generated files are not there; deliver the original sound and say conversion needs the
  local terminal.

## Verification

- Each delivered sound came from a successful tool result (`success: true`).
- Every length you quoted was measured with `ffprobe`, not taken from the request.
- Each delivered file appears on exactly one `MEDIA:` line.
