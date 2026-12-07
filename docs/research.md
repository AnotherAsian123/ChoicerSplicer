# Choicer Splicer: Research Report

*Prepared 7 December 2026. Covers: how The Choicer Voicer stores dubs, lossless ffmpeg merging, and lightweight Windows GUI options.*

## TL;DR

1. **A "recording" is not a video.** The game saves **one WAV per dubbed line** in a timestamped session folder. The scene video is the voice pack's `dub_video.ogv` (Theora), and the timing comes from per-line `dub_timestamps = [...]` in the pack. Choicer Splicer's job is to **place each WAV at its timestamp, mix it over the backing track, and mux it onto the pack video**.
2. **Truly lossless is achievable**: copy the Theora video stream untouched (bit-identical, verified) into **MKV** and encode the mixed audio as **FLAC**. It takes seconds and loses nothing. MP4 cannot hold Theora, so an MP4 output has to re-encode the video. That can be mathematically lossless (x264 `-qp 0`, verified pixel-identical), but such files play in few places. The practical "share" preset is H.264 CRF 16 with AAC.
3. **GUI recommendation: Tauri 2** (Rust backend, web UI in WebView2). It gives a small installer, a modern look, MIT/Apache licensing and a large contributor pool, and it runs on Linux too, where the game also runs. **Avalonia 12 on .NET 10** is the best pick if you would rather write it all in C#.
4. **ffmpeg**: per your instruction, use the **system ffmpeg** (found on PATH or set by the user) and never bundle it. Running it as a separate process also keeps the app's own licence clean.

---

## 1. How The Choicer Voicer saves recordings

**About the game.** It is made by YeahMaybe in **Godot**, for Windows and Linux (Mac is planned). It is in early access on itch.io. Dub Mode records your mic over a pack's scene video. Sources: [itch.io page](https://yeahmaybe.itch.io/the-choicer-voicer), [Saved recordings thread](https://itch.io/t/6748673/saved-recordings).

**Where the files live.** The most reliable evidence is the source code of the community [ChoicerVoicer-Dub-Exporter](https://github.com/nars290/ChoicerVoicer-Dub-Exporter) (C#, WinForms), which reads real game data:

```
%APPDATA%\YeahMaybe\ChoicerVoicer\                 <- Godot user:// (custom user dir)
└── game\
    ├── recordings\
    │   └── dub_recordings\
    │       └── <pack relative path>\               <- mirrors the pack's folder under packs_voice
    │           └── 2026-12-07T13_05_42\            <- one folder per dub session
    │               ├── _dubrecord_01_Mario.wav
    │               ├── _dubrecord_02_Luigi_44-048.wav
    │               └── ...
    └── packs_voice\
        └── <pack relative path>\
            ├── dub_video.ogv                       <- the scene (Theora; the only format Godot plays)
            ├── _backing_track.(ogg|mp3|wav)        <- optional: scene audio with the voices removed
            ├── _pack_info.ini                      <- title="Pack Name"
            ├── 01_Mario.wav / .ogg                 <- original sample lines
            ├── 01_Mario.ini (or .txt)              <- dub_timestamps = [12.48, 63.2]
            └── ...
```

**Key facts for the parser**

| Item | Detail | Confidence |
|---|---|---|
| Root | `%APPDATA%\YeahMaybe\ChoicerVoicer\game` (a community post also shows a misspelt `ChocierVoicer`, so probe both and allow a manual override) | High (exporter source) |
| Session folder | Exporter matches `yyyy-MM-ddTHH_mm_ss`. A [community guide](https://choicervoicer.info/guide/dub-save-location) says v0.5.2 switched to a **space** between date and time. **Parse both.** | Medium |
| Line file | `_dubrecord_<key>.wav`, where `<key>` matches the pack sample's file name without its extension | High |
| Timing | `<pack>\<key>.ini` or `.txt` holds `dub_timestamps = [s1, s2, ...]` in **seconds**. One line can play **several times**. | High |
| Fallback timing | Some pack authors put the start time in the name, e.g. `07_MyClip_44-048` means 44.048 s ([TCV Hub pack guide](https://thechoicervoicer.neocities.org/v2/content_guide/dub_packs)) | Convention only |
| Backing audio | `_backing_track.*` if present. Otherwise use the video's own audio (which still contains the original voices), or silence. | High |
| Video | Always `dub_video.ogv` (Theora) | High |
| Temp clips | Since about v0.5.3 a temp folder holds in-progress clips for crash recovery (location unknown). Ignore it. | Low |
| Linux root | Probably `~/.local/share/YeahMaybe/ChoicerVoicer/game` (Godot's convention). **Not verified.** | Low |
| WAV format | Godot `AudioEffectRecord`: most likely 16-bit PCM at the project mix rate (44.1 or 48 kHz). **Check with `ffprobe` on a real file.** | Low |

**Known game quirks that affect us**
- The game's own dub playback can **drift out of sync** because of frame stalls ([desync thread](https://itch.io/t/6879896/dub-desync-issues)). Rendering offline with ffmpeg avoids this, which is a selling point.
- Some users find their recordings silent, caused by a Godot `AudioEffectRecord` bug. The app should detect near-silent WAVs (`volumedetect`) and warn the user.

**Existing community tools (prior art)**
- [ChoicerVoicer-Dub-Exporter](https://github.com/nars290/ChoicerVoicer-Dub-Exporter): WinForms, **lossy** (`libx264 -crf 18` + AAC 192k), uses `adelay` (ms) + `amix` + `alimiter`, and requires `ffmpeg.exe` beside the exe.
- A GameBanana "Dub Renderer" (gamebanana.com/tools/23587) and [tcv-mods](https://github.com/zeriaxdev/tcv-mods), which adds video saving. GitHub's fetch limit stopped me reading the tcv-mods page, so it is worth a look later.
- **Our differentiators**: a truly lossless mode, sample-accurate placement, system ffmpeg, a modern UI and an open source licence.

> **Gap:** the project folder has no sample recordings yet. One real session folder plus its pack would let us confirm the session name format, WAV specs and the `.ini` syntax.

---

## 2. Lossless ffmpeg merging

**Current ffmpeg:** **9.1** (Gyan build dated 2026-11-20). Install with `winget install Gyan.FFmpeg` (full) or `winget install Gyan.FFmpeg.Essentials`. Both include libx264 and libtheora, and FLAC is ffmpeg's own built-in encoder. Source: [gyan.dev builds](https://www.gyan.dev/ffmpeg/builds/).

### What "lossless" can mean here

| Preset | Video | Audio | Container | Lossless? | Plays on |
|---|---|---|---|---|---|
| **Archive (default)** | Theora **stream copy** | FLAC | `.mkv` | **Yes, bit-identical video** (verified with framemd5) | VLC, mpv, MPC-HC; not browsers or Discord |
| **Lossless MP4** | H.264 `-qp 0` | FLAC | `.mp4` | **Yes, pixel-identical** (verified). Files about 3x larger. | VLC, mpv; poor on phones, browsers and editors (High 4:4:4 Predictive profile) |
| **Share** | H.264 CRF 16 `-preset slow` | AAC 256k | `.mp4` | Visually lossless | Everywhere |

Mixing the audio means decoding it, so audio is *never* a stream copy. Encoding the mix to FLAC keeps it lossless with respect to the mix itself. MP4 cannot hold Theora at all: ffmpeg says *"Could not find tag for codec theora… not currently supported in container"* (tested).

### The core command (Archive preset)

```bat
ffmpeg -hide_banner -y ^
  -i "packs_voice\Pack\dub_video.ogv" ^
  -i "packs_voice\Pack\_backing_track.ogg" ^
  -i "...\2026-12-07T13_05_42\_dubrecord_01_Mario.wav" ^
  -i "...\2026-12-07T13_05_42\_dubrecord_02_Luigi.wav" ^
  -/filter_complex mix.txt ^
  -map 0:v:0 -map "[aout]" ^
  -c:v copy -c:a flac -sample_fmt s32 ^
  -progress pipe:1 -nostats ^
  "Pack - 2026-12-07 13-05.mkv"
```

`mix.txt`, generated by the app (48 kHz; delay = round(timestamp × 48000) samples):

```
[1:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo[bg];
[2:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,adelay=delays=599040S:all=1[d0];
[3:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,asplit=2[l3a][l3b];
[l3a]adelay=delays=2116304S:all=1[d1];
[l3b]adelay=delays=3033600S:all=1[d2];
[bg][d0][d1][d2]amix=inputs=4:normalize=0:duration=first:dropout_transition=0[aout]
```

**Why each piece is there**
- **`aresample` + `aformat`**: game WAVs, backing tracks and video audio can differ in rate and channel count, so the app normalises them before mixing.
- **`adelay=…S`**: the `S` suffix means delay in **samples**, which is sample-accurate. The existing exporter rounds to milliseconds. **`all=1`** applies the delay to every channel.
- **`asplit`**: a line that plays at several timestamps is decoded once and split. You could also add the same WAV once per cue as its own `-i`.
- **`amix normalize=0`**: keeps the original levels. The default divides each input by the number of inputs, which makes the result far too quiet. Use `duration=first` so the output ends with the backing track. With no backing file, put a silent `anullsrc` first or use the video audio, and add `-shortest`.
- **Clipping**: the mix is calculated in 32-bit float, and FLAC `s32` keeps any peaks above 0 dBFS from being cut off harshly. A limiter (`alimiter`) changes samples, so offer it as an option for the Share preset only.
- **`-/filter_complex file`** (ffmpeg **7.0+**) reads the graph from a file. Long scenes with dozens of inputs would otherwise hit Windows' 32,767-character command-line limit. On ffmpeg 6.x, fall back to `-filter_complex_script mix.txt` (deprecated, but it works). Tested: 6.1 rejects `-/`.
- **`-progress pipe:1 -nostats`**: machine-readable `out_time_us=` lines that drive the progress bar. Get the total duration from `ffprobe -show_entries format=duration`.

**Other presets** swap only the output options:
```
Lossless MP4:  -c:v libx264 -qp 0 -preset veryslow -pix_fmt yuv420p -c:a flac  out.mp4
Share:         -c:v libx264 -crf 16 -preset slow -pix_fmt yuv420p -c:a aac -b:a 256k -movflags +faststart  out.mp4
```
Theora is 4:2:0, so `-pix_fmt yuv420p` loses nothing. The lossless MP4 was confirmed frame-for-frame identical in testing.

### Using the system ffmpeg

- **Discovery order:** the path saved in the user's settings, then `ffmpeg` on `PATH` (`where ffmpeg`), then common winget, Scoop and Chocolatey install locations. If none is found, show a friendly screen with the `winget install Gyan.FFmpeg` command and a "Browse…" button.
- **Capability check on start:** `ffmpeg -version` (parse the major version to choose `-/filter_complex` or `-filter_complex_script`) and `ffmpeg -hide_banner -encoders` (confirm `libx264` exists before offering the MP4 presets; Archive needs only `flac`).
- **Licensing:** the app runs ffmpeg as a separate process and never links it, so Choicer Splicer can be MIT-licensed whichever ffmpeg build (LGPL or GPL) the user has installed.

### Verified in this research (ffmpeg 6.1 in a test sandbox, synthetic files)
- Theora copy into MKV and OGV with FLAC audio: works, with video frame hashes identical to the source.
- Theora copy into MP4: fails, as expected.
- x264 `-qp 0` with yuv420p: pixel-identical to the Theora source. MP4 with FLAC audio works.
- `adelay` with sample (`S`) delays and `amix normalize=0`: works.

---

## 3. Lightweight Windows GUI options

The app needs a pack and session browser, line and timestamp details, a preset picker, an output folder, a progress bar and an "Open folder" button. That is a small UI. The work happens in ffmpeg, so the GUI should be small, fast to start and pleasant to look at.

| Framework (latest) | Language | Installer / RAM (rough) | Licence | Look | Notes |
|---|---|---|---|---|---|
| **Tauri 2.13** (Nov 2026) | Rust + HTML/TS | ~3–10 MB / 30–60 MB | MIT/Apache-2.0 | Modern web UI, fully custom | Uses WebView2, which is preinstalled on Win 10/11. Cross-platform. Huge ecosystem. [release](https://v2.tauri.app/de/release/tauri/v2.13.0/) |
| **Avalonia 12.2** (Apr 2026, .NET 10) | C# / XAML | ~20–40 MB with Native AOT | MIT | Fluent theme, custom-drawn (Skia) | One language, WPF-like, strong on Linux. Compiled bindings by default. [blog](https://avaloniaui.net/blog/avalonia-12) |
| **Slint 1.17** (Jun 2026) | Rust (or C++/JS) + `.slint` DSL | ~1–5 MB / very low | GPLv3 **or** royalty-free (attribution) | Fluent/Material styles | Smallest and most "bleeding edge". New tray, tooltip and drag-and-drop features. Smaller widget set. [blog](https://slint.dev/blog/slint-1.17-released) |
| **Wails v3.0** (late 2026) | Go + HTML/TS | ~10–30 MB | MIT | Web UI | Just reached v3 stable. Go is simple for contributors. Newer and less proven than Tauri. |
| **WinUI 3 / Windows App SDK 2.7** (Nov 2026) | C# or C++ | Larger (runtime and packaging) | MIT | **Most native Windows 11 look** | Windows-only. Packaging and deployment are fiddlier. [notes](https://learn.microsoft.com/en-us/windows/apps/windows-app-sdk/release-notes/windows-app-sdk-2-0) |
| egui / iced | Rust | ~3–8 MB | MIT/Apache | Tool-like | Fast to build but looks like a dev tool. |
| Electron | JS | 150–300 MB / 100+ MB | MIT | Web | Not lightweight. Ruled out. |

Size and RAM figures are rough third-party estimates ([comparison](https://ttlab.hopto.org/blog/culture/2026-05-14-desktop-app-frameworks-2026-tauri-electron-wails-compose-multiplatform-maui-flutter-comparison-deep-dive-2026?lang=en)), not measurements.

### Recommendation: Tauri 2

- **Fits the job:** the Rust side does folder scanning, `.ini` parsing, filter-graph generation and runs ffmpeg as a child process, streaming `-progress` to the UI as events. The web side gives a modern, themeable interface that is easy to make look good.
- **Lightweight:** single-digit-MB installers, because it uses the system WebView2 instead of shipping Chromium. That matches the system-ffmpeg philosophy of using what is already installed.
- **Open source friendly:** MIT/Apache, the largest contributor pool of the lightweight options, and GitHub Actions templates for Windows and Linux builds.
- **Linux for free:** the game runs on Linux, and Tauri lets us ship there later.
- **One caveat:** Chromium-based WebView2 has dropped Theora playback, so don't count on previewing `dub_video.ogv` inside the UI. Show a thumbnail instead (`ffmpeg -ss 5 -i dub_video.ogv -frames:v 1 thumb.jpg`), or offer "Open in default player" after the render.

**Pick Avalonia 12 instead** if you want a single language (C#) and a native-feeling Fluent desktop app. **Pick Slint** if the absolute smallest binary matters most and the GPL or royalty-free licence terms suit you.

### Suggested user flow
1. On first launch, auto-detect the game folder and ffmpeg. If either is missing, show a clear fix-it screen.
2. Show a list of dub sessions grouped by pack: title, date, line count and status (Ready, Pack missing, Silent lines).
3. Select a session and the detail pane shows the thumbnail, the lines with their timestamps and a preset picker (Archive, Lossless MP4, Share).
4. Press **Render full scene**. A progress bar runs, then the app shows **Open file** and **Show in folder** buttons.

---

## 4. Bring your own source clip (higher quality, for YouTube)

**Goal:** you supply the original film or episode in high quality. Choicer Splicer finds exactly where the pack's `dub_video.ogv` sits inside it, cuts that span, and lays the dub on top.

### Finding the exact timestamps automatically
The pack video is a low-quality copy of a section of the film, so its **audio matches the film's audio**. Matching the two soundtracks gives a sample-accurate offset.
1. **Decode both soundtracks to a small analysis format** using the system ffmpeg: `ffmpeg -i movie.mkv -vn -ac 1 -ar 8000 -f f32le pipe:1` (and the same for `dub_video.ogv`).
2. **Coarse search (whole film):** compare spectral fingerprints of short windows (or Chromaprint, `-f chromaprint`, available in Gyan *full* builds) to find the rough location in a few seconds.
3. **Fine alignment:** run an FFT cross-correlation around that spot at 48 kHz to get the offset to the exact sample. Snap the result to the film's nearest frame for cutting.
4. **Check for drift:** repeat the match at the start, middle and end of the clip.
   - If the offsets agree, it is a straight cut: **start = offset, end = offset + clip duration**.
   - If they slowly diverge, the speeds differ (for example a PAL 25 fps release against 23.976 fps, about 4%). The app scales the dub timestamps by the measured ratio.
   - If they jump, the pack author edited the clip. The app warns you and shows the matched segments.
5. **Manual fallback:** a start-time box with ±1 frame / ±10 ms nudge buttons, plus a quick preview render of the first 10 s.

The app shows the result as, for example, `Start 01:12:03.417 / End 01:13:41.208 (98.791 s)`, with a **Copy timestamps** button so you can also cut the film yourself in any editor.

**Mapping the dub lines:** each line's time in the film = offset + (`dub_timestamp` × speed ratio).

### Cutting the film exactly
- `-c copy` (no re-encode) can only cut on **keyframes**, which are often 2–10 s apart, so it is **not frame-exact**.
- **Recommended for YouTube:** YouTube re-encodes every upload anyway, so do a single high-quality encode: accurate seek with `-ss` placed after `-i`, then `-c:v libx264 -crf 14 -preset slow -pix_fmt yuv420p` (or `libx265`/`libsvtav1` for smaller files). After YouTube's own re-encode this looks the same as the source.
- **Optional "smart cut" (stretch goal):** re-encode only the frames from the cut point up to the next keyframe and stream-copy the rest. This is lossless for most of the clip but fiddly, because the codec parameters must match. Leave it for a later version.

```bat
ffmpeg -i "Movie.mkv" -i backing.flac -i _dubrecord_01.wav ... ^
  -/filter_complex mix.txt ^
  -map 0:v:0 -map "[aout]" -ss 4323.417 -t 98.791 ^
  -c:v libx264 -crf 14 -preset slow -pix_fmt yuv420p ^
  -c:a aac -b:a 384k -ar 48000 -movflags +faststart "Dub for YouTube.mp4"
```
(With `-ss` placed after the inputs, every input is trimmed together, so delays in `mix.txt` are relative to the clip start. The app can instead trim inputs with `atrim`/`trim` inside the filter graph for full control.)

### Getting rid of the original voices
The dub must replace the original dialogue, so the background audio needs the voices removed:
1. **Pack `_backing_track`**, if present. It is already aligned to the pack clip, so place it at the same offset. It is low quality, but the voices are already gone.
2. **5.1 surround trick (best quality):** in almost every film, dialogue sits in the **centre channel**. Downmix everything except FC to get a clean, full-quality background: `pan=stereo|FL=FL+0.5*SL+0.3*LFE|FR=FR+0.5*SR+0.3*LFE`. The app detects the channel layout with `ffprobe`.
3. **Stereo-only source:** this needs AI stem separation (for example Demucs or UVR). That runs outside ffmpeg, so it could be an optional add-on later.
4. **Last resort:** use the film's full audio, ducked (lowered) while each dub line plays.

### YouTube output settings
- Use MP4, H.264 High profile, `yuv420p`, AAC-LC at 48 kHz (384 kbps stereo), and `+faststart`. These are YouTube's long-standing recommended upload settings. Higher bitrates are fine because YouTube re-encodes everything.
- **Heads-up:** film and TV clips usually trigger **Content ID**. Videos often still upload, but they may be claimed, monetised by the rights holder, or blocked in some countries. For friends and family, an **Unlisted** upload is the low-fuss option. This is general information, not legal advice.

### Memory and 4K sources (follow-up)
**The app never loads the video into memory.** ffmpeg streams it, so RAM use does not grow with file size.
- **Scene finding uses audio only.** `-vn` tells ffmpeg not to decode any video. The soundtrack is resampled to 8 kHz mono and analysed in chunks of a few seconds, which needs **a few MB of RAM**. For comparison, holding a whole 2-hour soundtrack at that rate would take about 230 MB.
- **The real cost is disk reading.** To pull the audio out, ffmpeg still has to read through the file. A 60 GB 4K remux takes about 2 minutes on an SSD and 6–8 minutes on a hard drive. An optional **"roughly where is it?" hint** (for example "around 1h10m") lets the app seek straight there (`-ss` before `-i`) and read only a few minutes of the file.
- **Rendering** decodes and encodes only the cut span, frame by frame. A 4K H.264 encode uses roughly **1–2 GB of RAM while it runs** (that is ffmpeg, not the GUI) and is CPU-heavy. To keep it fast, offer **1080p/1440p output** or a **hardware encoder** (NVENC, Quick Sync or AMF, if the user's ffmpeg build and GPU support it).

### Supported workflows (decided 7 Dec 2026: all three)
1. **Find timestamps only:** point the app at the film. It analyses the audio and shows `Start / End` with a **Copy** button, and you cut the film yourself in any tool. Nothing heavy runs.
2. **Bring a pre-cut clip:** give the app a clip you cut yourself. It still runs a quick fine alignment (seconds, because the clip is short), so a cut a few frames off is corrected automatically. This is the lightest path for 4K.
3. **Full auto:** the app finds the scene, cuts it and renders it in one go.

An audio-only file of the film (for example an extracted `.flac` or `.m4a`) works as the matching source too. Either way, the pack's own `dub_video.ogv` audio is the reference that gets matched.

---

## 4b. Portable build

- **Release assets on GitHub (built by GitHub Actions with `tauri-action`):**
  - `ChoicerSplicer-x.y.z-portable-x64.zip`: one `.exe`, about 5–10 MB. Unzip and run, with no install.
  - `ChoicerSplicer-x.y.z-setup.exe` (NSIS), for people who want Start-menu shortcuts and an uninstaller.
- **Portable mode:** if a `portable` marker file sits beside the exe, settings and cache go in a `data\` folder next to it. Otherwise they go in `%APPDATA%\ChoicerSplicer`.
- **Runtime dependency:** Tauri needs the **WebView2 runtime**. It is built into Windows 11 and delivered to Windows 10 through Edge updates, so it is effectively always present. The app should still show a friendly link if it is missing. *(Avalonia with Native AOT has no such dependency, about a 30 MB single exe, and is the fallback if this ever becomes a problem.)*
- **ffmpeg (not bundled, per Jono):** to stay "download and go", the first-run screen detects ffmpeg in the saved path, on PATH, in winget/Scoop/Chocolatey locations, or as an `ffmpeg.exe` the user dropped beside the app. If none is found, it offers:
  1. a **"Install ffmpeg for me"** button that runs `winget install --id Gyan.FFmpeg -e` after the user confirms, or
  2. **Browse to ffmpeg.exe**, or
  3. a link to gyan.dev builds.
- **Code signing:** an unsigned exe triggers a SmartScreen warning. A free option for open source projects is SignPath Foundation. Otherwise, the README should explain "More info → Run anyway".

---

## 5. Proposed next steps (awaiting your go-ahead, sir)
1. Drop one real session folder (and, if you like, the matching film file) and its pack into `Choicer Splicer\samples\` so the parser can be built against real data.
2. Confirm the GUI choice (Tauri 2 is recommended) and the licence (MIT is suggested).
3. Create the public GitHub repository, scaffold the project, and add CI that builds a Windows installer.
