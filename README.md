<p align="center"><img src="src-tauri/icons/icon.png" width="96" alt="Choicer Splicer logo"></p>

<h1 align="center">Choicer Splicer</h1>

<p align="center">Turn the dubs you record in <b>The Choicer Voicer</b> into one full-scene video, without losing quality.</p>

---

The Choicer Voicer saves each dubbed line as its own WAV file and never saves a finished video. Choicer Splicer finds your saved dubs, puts every line at the right moment, mixes it over the scene's background audio, and renders the whole scene with **ffmpeg**.

## Features

- **Finds your dubs automatically** in `%APPDATA%\YeahMaybe\ChoicerVoicer\game`, grouped by voice pack. It only ever *reads* the game's files and never changes or deletes them.
- **Three ways to get the video:**
  1. **Pack video**: use the clip the game uses.
  2. **My clip**: bring a scene you cut yourself from a higher-quality copy. Choicer Splicer lines your dub up with it automatically, so a cut a few frames out is corrected.
  3. **My film**: point it at the whole film or episode. It finds the scene by matching soundtracks (frame-accurate, and it handles PAL speed-up) and cuts it for you. It also shows **Start and End timestamps you can copy** if you'd rather cut the film yourself.
- **Three quality presets:**

  | Preset | Video | Audio | File |
  |---|---|---|---|
  | **Archive** | copied untouched (bit-identical) | FLAC (lossless) | `.mkv` |
  | **Lossless** | x264 `-qp 0` (pixel-identical) | FLAC (lossless) | `.mkv` |
  | **YouTube** | H.264 CRF 14 (or NVENC / Quick Sync / AMF) | AAC 384k | `.mp4` |

- **Keeps your voice on top:**
  - **Ducking.** The background dips (10 dB by default, adjustable or off) while each of your lines plays, with short fades in and out. Lines close together share one dip, so the music doesn't bob up and down between them.
  - **Removes the original voices** when your film has 5.1/7.1 audio, by dropping the centre (dialogue) channel. It uses the pack's backing track when there is one.
  - **AI voice removal (optional download).** *More options → Background audio → Remove voices with AI* takes the original dialogue out of any video while keeping the music and sound effects. For 5.1/7.1 films, *centre channel cleaned by AI* runs the AI on the centre channel only and keeps every other channel untouched, which usually sounds best. Two models, both run entirely on your PC:

    | Model | Download | Notes | Licence |
    |---|---|---|---|
    | **TIGER-DnR** (default) | about 22 MB | Small and quick | Apache-2.0 |
    | **Bandit v2** | about 84 MB | Trained on films in 30+ languages; slower, usually cleaner | CC BY-SA 4.0 |

    The app downloads the model you pick, plus the ONNX Runtime library it runs on (about 37 MB, once), from this project's [`models-v1` release](https://github.com/AnotherAsian123/ChoicerSplicer/releases/tag/models-v1) and checks every file's SHA-256. It uses your graphics card through DirectML when it can and falls back to the processor. The first render of a scene takes a few minutes on a processor; the result is kept, so re-rendering is instant. See [`tools/models`](tools/models) for how the models are converted.
  - **Your own background file.** Make a voices-removed version of the scene once (for example with [Ultimate Vocal Remover](https://github.com/Anjok07/ultimatevocalremovergui)) and choose it under *More options → Background audio*. It can be cut from the scene, the pack video or the whole film: Choicer Splicer lines it up with the scene automatically.
- **Make your own dub packs** (*Make a pack* tab): turn a scene from any film into a pack the game can play.
  1. Choose the film and the time range. A 4K HDR remux becomes a 1080p (or smaller 720p) Theora `dub_video.ogv`, tone-mapped to normal colour, at a constant frame rate.
  2. The voices come from the **centre channel** of a 5.1/7.1 film (best), or from the **AI voice model** for stereo sources. Everything else becomes `_backing_track.ogg`.
  3. Optionally add **subtitles** (`.srt`, `.vtt`, `.ass`), a **script** (`SHIFU: line` or screenplay layout) or a list of start times. Subtitles are lined up with the speech automatically (offset and frame-rate fixes); a script is matched to the speech in order and names the characters for you. Without either, every stretch of speech becomes a line and you give each one a character.
     Speech is found with a built-in level detector, or with the optional [Silero](https://github.com/snakers4/silero-vad) speech detector (MIT, about 1 MB, one click to download), which ignores music, effects and other noise that isn't a voice.
  4. Lines are cut to the game's 6-second guideline at real pauses, padded slightly and trimmed at quiet points.
  5. Fix anything in the **editor**: one lane per character, drag edges (they snap to quiet points), drag blocks between characters, split (`S`), merge (`M`), keys `1`–`9` to set the character, `N` for the next line that needs a look, full undo. Save the project and come back later.
  6. **Export** to any folder, or **Install into game**, which always creates a new pack folder and never overwrites one.
- **Lightweight**: a single small exe built with [Tauri 2](https://tauri.app). Video is never loaded into memory, and scene finding reads only the audio.
- **Portable**: unzip and run. No installer needed.

## Download

Grab the latest build from **[Releases](../../releases)**:

- `ChoicerSplicer-vX.Y.Z-portable-x64.zip`: unzip anywhere and run `Choicer Splicer.exe`. Settings stay in a `data` folder beside it.
- `Choicer Splicer_X.Y.Z_x64-setup.exe`: a normal installer, if you prefer Start-menu shortcuts.

Windows 10 and 11 already include the Microsoft Edge WebView2 runtime the app uses.

> **SmartScreen:** builds aren't code-signed yet, so Windows may say it "protected your PC". Click **More info → Run anyway**.

### ffmpeg (required, not bundled)

Choicer Splicer uses the **ffmpeg already installed on your PC**, so you choose and update it yourself. If it isn't found, the app offers to install it for you, or you can run:

```powershell
winget install Gyan.FFmpeg
```

It looks for ffmpeg on your `PATH`, in winget, Scoop and Chocolatey locations, or as an `ffmpeg.exe` placed next to the app. You can also browse to one in **Settings**. ffmpeg 7 or newer is recommended. 6.x works too.

## How it works

```
game\recordings\dub_recordings\<pack>\<date time>\_dubrecord_<line>.wav   ← your lines (16-bit, 48 kHz)
game\packs_voice\<pack>\dub_video.ogv                                     ← the scene (Theora)
game\packs_voice\<pack>\<line>.ini                                        ← dub_timestamps = [seconds, ...]
game\packs_voice\<pack>\_backing_track.*                                  ← background audio (optional)
```

Each line is delayed to its timestamp with sample accuracy (`adelay=…S`) and mixed at its original level (`amix normalize=0`) over the background audio. The result is muxed with the video. The full filter graph goes to ffmpeg as a file, so long scenes don't hit Windows' command-line length limit.

Scene finding decodes just the soundtrack at 4 kHz and streams it through an FFT cross-correlation. It then refines the match at 16 kHz near the start and end of the scene to get the exact offset and speed ratio. See [`docs/research.md`](docs/research.md) for the full background.

## Command line

The same engine is available as `splicer-cli` for scripting:

```powershell
splicer-cli sessions
splicer-cli find   "<session folder>" "D:\Films\Movie.mkv" --hint 4300
splicer-cli render "<session folder>" out.mp4 --preset youtube --film "D:\Films\Movie.mkv"
```

```powershell
splicer-cli pack "D:\Films\Movie.mkv" "D:\Packs" --start 4300 --end 4410 --text Movie.srt --title "My scene"
```

`pack` uses Silero for speech when it's downloaded (`splicer-cli models download silero-vad`; `--vad level` turns it off). `splicer-cli vad FILE` prints the speech it finds in any audio or video. `pack` also takes `--dialogue centre|ai|mix`, `--height 1080|720` (default 1080), `--normalize` (louder lines) and `--lines-only` (print the lines without writing anything).

`render` also takes `--backing auto|pack|nocentre|source|custom|ai|aicentre|none` (`none` gives your voices alone), `--background FILE` (your own voices-removed background, lined up automatically), `--duck DB` (how far the background dips under each line, default 10, `0` to turn it off), `--max-height 1080` and `--hw h264_nvenc|h264_qsv|h264_amf`. With `ai`/`aicentre`, `--model tiger-dnr|bandit-v2` picks the model and `--cpu` skips the graphics card. `splicer-cli models download tiger-dnr` fetches a model, and `splicer-cli separate IN OUT.wav [--centre]` writes a voices-removed WAV on its own.

The mix runs through a gentle peak limiter (−2 dBFS ceiling, no levelling), so loud moments where a dub sits on top of the music don't clip. It never shifts timing: every line still lands on its exact sample.

## Building from source

Requirements: [Rust](https://rustup.rs) (stable), [Node.js](https://nodejs.org) 20+, and on Windows the "Desktop development with C++" build tools.

```powershell
npm install
npm run dev              # run the app with live reload
npm run build            # release exe + NSIS installer (target\release\)
cargo test --workspace   # engine tests (no ffmpeg needed)
```

The UI is plain HTML, CSS and JS in [`ui/`](ui), with no bundler. The engine lives in [`crates/splicer-core`](crates/splicer-core), and the Tauri shell is in [`src-tauri`](src-tauri).

## Sharing on YouTube

Use the **YouTube** preset. Clips from films and TV often trigger Content ID claims. Uploading as **Unlisted** is the easiest way to share with friends and family. (This is general information, not legal advice.)

## Licence

[MIT](LICENSE). Choicer Splicer is a fan-made tool and is not affiliated with YeahMaybe or The Choicer Voicer. ffmpeg is a separate program installed by the user and is not distributed with this project. The optional AI models keep their own licences: TIGER-DnR (Apache-2.0, Xu, Li, Chen and Hu) and Bandit v2 (weights CC BY-SA 4.0, Watcharasupat, Wu and Orife); the ONNX conversions are shared under the same terms.
