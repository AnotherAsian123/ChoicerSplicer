//! ffmpeg work for pack making: the dialogue and backing stems, the editor preview, and the
//! final Theora video, Vorbis backing and per-line clips. Uses the system ffmpeg only.

use super::lines::PackLine;
use super::pack;
use super::silero;
use super::speech::{self, SpeechMap, VadSettings};
use crate::ffmpeg::{command, FfmpegInfo, MediaInfo};
use crate::models::{self, ModelInfo, Store};
use crate::render::{no_centre_pan, parse_progress_line};
use crate::separate::{self, SepError, Separator};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

/// Where the clean dialogue comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DialogueSource {
    /// 5.1/7.1: the centre channel is the dialogue, the rest is the backing.
    Centre,
    /// Any source: the AI separator splits dialogue from music and effects.
    Ai,
    /// No separation: lines keep the music; no backing track.
    Mix,
}

#[derive(Debug, thiserror::Error)]
pub enum PackError {
    #[error("{0}")]
    Sep(#[from] SepError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("ffmpeg failed: {0}")]
    Ffmpeg(String),
    #[error("this ffmpeg can't make Choicer Voicer packs: it has no {0} encoder. The full build from gyan.dev has it.")]
    MissingEncoder(&'static str),
    #[error("this video has no audio track")]
    NoAudio,
    #[error("the centre channel needs a 5.1 or 7.1 source (this one has {0} channels)")]
    NotSurround(u32),
    #[error("the chosen range is empty")]
    EmptyRange,
    #[error("there are no lines to export")]
    NoLines,
    #[error("cancelled")]
    Cancelled,
}

/// Output size presets for `dub_video.ogv`.
pub fn video_height(source_height: Option<u32>, target: u32) -> Option<u32> {
    match source_height {
        Some(h) if h <= target => None,
        _ => Some(target),
    }
}

/// The `-vf` chain for the game video: shrink first (cheap), then tone-map HDR to SDR.
pub fn video_filter(info: &MediaInfo, target_height: u32, has_zscale: bool) -> String {
    let scale = video_height(info.height, target_height);
    let mut f: Vec<String> = Vec::new();
    if info.is_hdr() && has_zscale {
        if let Some(h) = scale {
            f.push(format!("zscale=w=-2:h={h}:f=spline36"));
        }
        f.push("zscale=t=linear:npl=100".into());
        f.push("format=gbrpf32le".into());
        f.push("zscale=p=bt709".into());
        f.push("tonemap=tonemap=hable:desat=0".into());
        f.push("zscale=t=bt709:m=bt709:r=tv".into());
    } else if let Some(h) = scale {
        f.push(format!("scale=-2:{h}:flags=lanczos"));
    }
    f.push("format=yuv420p".into());
    f.join(",")
}

/// A constant output frame rate for the game: the source's own rate (as an exact NTSC
/// fraction where it is one), capped at 60. `None` keeps ffmpeg's choice.
pub fn output_rate(fps: Option<f64>) -> Option<String> {
    let f = fps.filter(|f| f.is_finite() && *f >= 5.0)?;
    for (num, den) in [(24000, 1001), (30000, 1001), (60000, 1001)] {
        if (f - num as f64 / den as f64).abs() < 0.01 {
            return Some(format!("{num}/{den}"));
        }
    }
    let f = f.min(60.0);
    if (f - f.round()).abs() < 0.01 {
        Some(format!("{}", f.round() as u32))
    } else {
        Some(format!("{f:.3}"))
    }
}

fn range_args(start: f64, dur: f64) -> Vec<String> {
    vec![
        "-ss".into(),
        format!("{:.3}", start.max(0.0)),
        "-t".into(),
        format!("{dur:.3}"),
    ]
}

/// Arguments for `dub_video.ogv`: Theora q6, keyframe every 64 frames, constant frame rate,
/// no audio (dialogue is in the line clips, everything else in the backing track).
pub fn video_args(
    ff: &FfmpegInfo,
    src: &Path,
    info: &MediaInfo,
    start: f64,
    dur: f64,
    target_height: u32,
    out: &Path,
) -> Vec<String> {
    let mut a: Vec<String> = vec!["-hide_banner".into(), "-nostdin".into(), "-y".into()];
    a.extend(range_args(start, dur));
    a.extend(["-i".into(), src.display().to_string()]);
    a.extend([
        "-map".into(),
        "0:v:0".into(),
        "-an".into(),
        "-sn".into(),
        "-dn".into(),
    ]);
    a.extend([
        "-vf".into(),
        video_filter(info, target_height, ff.has_zscale),
    ]);
    if let Some(r) = output_rate(info.fps) {
        a.extend(["-r".into(), r]);
    }
    if ff.major == 0 || ff.major >= 5 {
        a.extend(["-fps_mode".into(), "cfr".into()]);
    } else {
        a.extend(["-vsync".into(), "cfr".into()]);
    }
    a.extend([
        "-c:v".into(),
        "libtheora".into(),
        "-q:v".into(),
        "6".into(),
        "-g:v".into(),
        "64".into(),
        "-progress".into(),
        "pipe:1".into(),
        "-nostats".into(),
        out.display().to_string(),
    ]);
    a
}

/// A small preview the editor's web view can play (H.264 + AAC in MP4), or `None` when this
/// ffmpeg has no x264.
pub fn preview_args(
    ff: &FfmpegInfo,
    src: &Path,
    start: f64,
    dur: f64,
    out: &Path,
) -> Option<Vec<String>> {
    if !ff.has_libx264 {
        return None;
    }
    let mut a: Vec<String> = vec!["-hide_banner".into(), "-nostdin".into(), "-y".into()];
    a.extend(range_args(start, dur));
    a.extend(["-i".into(), src.display().to_string()]);
    a.extend(
        [
            "-map",
            "0:v:0",
            "-map",
            "0:a:0?",
            "-vf",
            "scale=-2:360,format=yuv420p",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "30",
            "-g",
            "24",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-ac",
            "2",
            "-movflags",
            "+faststart",
            "-progress",
            "pipe:1",
            "-nostats",
        ]
        .map(String::from),
    );
    a.push(out.display().to_string());
    Some(a)
}

/// One line clip from the dialogue stem: 5 ms fades, optional gain, Ogg Vorbis q6 at 48 kHz.
pub fn line_clip_args(dialogue: &Path, line: &PackLine, gain_db: f64, out: &Path) -> Vec<String> {
    let dur = line.len().max(0.05);
    let fade = 0.005f64.min(dur / 4.0);
    let mut af = format!(
        "afade=t=in:d={fade:.3},afade=t=out:st={:.3}:d={fade:.3}",
        (dur - fade).max(0.0)
    );
    if gain_db.abs() > 0.05 {
        af.push_str(&format!(",volume={gain_db:.2}dB"));
    }
    let mut a: Vec<String> = vec!["-hide_banner".into(), "-nostdin".into(), "-y".into()];
    a.extend(range_args(line.start, dur));
    a.extend(["-i".into(), dialogue.display().to_string()]);
    a.extend(["-af".into(), af]);
    a.extend(["-ar", "48000", "-c:a", "libvorbis", "-q:a", "6"].map(String::from));
    a.push(out.display().to_string());
    a
}

/// The backing stem as `_backing_track.ogg`.
pub fn backing_args(backing: &Path, out: &Path) -> Vec<String> {
    let mut a: Vec<String> = vec!["-hide_banner".into(), "-nostdin".into(), "-y".into()];
    a.extend(["-i".into(), backing.display().to_string()]);
    a.extend(["-ar", "48000", "-ac", "2", "-c:a", "libvorbis", "-q:a", "6"].map(String::from));
    a.push(out.display().to_string());
    a
}

/// Runs ffmpeg with `args`, reporting progress (0..1) against `duration` when the args ask
/// for `-progress pipe:1`. Removes `output` on failure or cancel.
pub fn run_ffmpeg(
    ff: &FfmpegInfo,
    args: &[String],
    duration: f64,
    output: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f64),
) -> Result<(), PackError> {
    let mut child = command(&ff.ffmpeg)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let stdout = BufReader::new(child.stdout.take().unwrap());
    for line in stdout.lines().map_while(Result::ok) {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(output);
            return Err(PackError::Cancelled);
        }
        if let Some(t) = parse_progress_line(&line) {
            if duration > 0.0 {
                progress((t / duration).clamp(0.0, 1.0));
            }
        }
    }
    let status = child.wait()?;
    let err = err_thread.join().unwrap_or_default();
    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(output);
        return Err(PackError::Cancelled);
    }
    if !status.success() {
        let _ = std::fs::remove_file(output);
        let msg = err
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .unwrap_or("unknown error")
            .to_string();
        return Err(PackError::Ffmpeg(msg));
    }
    progress(1.0);
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Preparing a clip for editing

/// Everything the editor needs about a prepared clip.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prepared {
    pub duration: f64,
    pub dialogue_wav: PathBuf,
    pub backing_wav: Option<PathBuf>,
    pub preview: Option<PathBuf>,
    pub speech: SpeechMap,
    /// Waveform of the dialogue: (min, max) per 10 ms.
    pub peaks: Vec<(f32, f32)>,
    pub warnings: Vec<String>,
}

pub struct PrepareJob<'a> {
    pub source: &'a Path,
    pub info: &'a MediaInfo,
    pub start: f64,
    pub duration: f64,
    pub dialogue: DialogueSource,
    /// Needed for [`DialogueSource::Ai`].
    pub ai: Option<(&'a Store, &'a ModelInfo, bool)>,
    pub work_dir: &'a Path,
    pub make_preview: bool,
    /// Find speech with Silero VAD from this store, if it's downloaded there.
    pub vad: Option<&'a Store>,
}

/// Cuts the range out of the source, splits dialogue from backing, finds the speech and
/// makes the preview. `progress(stage, fraction)` returns false to cancel.
pub fn prepare(
    ff: &FfmpegInfo,
    job: &PrepareJob,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&str, f64) -> bool,
) -> Result<Prepared, PackError> {
    if job.duration <= 0.05 {
        return Err(PackError::EmptyRange);
    }
    if !job.info.has_audio {
        return Err(PackError::NoAudio);
    }
    std::fs::create_dir_all(job.work_dir)?;
    let channels = job.info.audio_channels.unwrap_or(2);
    let (start, dur) = (Some(job.start), Some(job.duration));
    let dialogue_wav = job.work_dir.join("dialogue.wav");
    let backing_wav = job.work_dir.join("backing.wav");
    let mut warnings = Vec::new();
    if !progress("Reading the audio", 0.0) {
        return Err(PackError::Cancelled);
    }
    let has_backing = match job.dialogue {
        DialogueSource::Centre => {
            let pan = no_centre_pan(channels).ok_or(PackError::NotSurround(channels))?;
            let d = separate::decode(ff, job.source, 48_000, "pan=mono|c0=c2", 1, start, dur)?;
            separate::write_wav(&dialogue_wav, 48_000, 1, &d)?;
            let b = separate::decode(ff, job.source, 48_000, &pan, 2, start, dur)?;
            separate::write_wav(&backing_wav, 48_000, 2, &b)?;
            true
        }
        DialogueSource::Mix => {
            let d = separate::decode(ff, job.source, 48_000, "anull", 1, start, dur)?;
            separate::write_wav(&dialogue_wav, 48_000, 1, &d)?;
            warnings.push(
                "No voice separation: line clips will include the music and effects, and the pack gets no backing track."
                    .into(),
            );
            false
        }
        DialogueSource::Ai => {
            let (store, model, gpu) = job
                .ai
                .ok_or_else(|| SepError::NotDownloaded("voice removal".into()))?;
            let rate = model.sample_rate;
            // Surround: the model hears the centre channel only; the backing keeps the rest.
            let surround = channels >= 6;
            let (bed_f, ana_f, gain) = separate::filters(
                if surround {
                    separate::SepMode::Centre
                } else {
                    separate::SepMode::Mid
                },
                channels,
            )?;
            let bed = separate::decode(ff, job.source, rate, &bed_f, 2, start, dur)?;
            let ana = match ana_f {
                Some(f) => separate::decode(ff, job.source, rate, &f, 1, start, dur)?,
                None => bed
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| 0.5 * (c[0] + c[1]))
                    .collect(),
            };
            let n = (bed.len() / 2).min(ana.len());
            if !progress("Loading the AI model", 0.0) {
                return Err(PackError::Cancelled);
            }
            let mut sep = Separator::load(store, model, gpu)?;
            let label = if sep.used_gpu {
                "Separating voices (graphics card)"
            } else {
                "Separating voices"
            };
            let d = sep
                .dialogue(&ana[..n], &mut |f| {
                    !cancel.load(Ordering::Relaxed) && progress(label, f)
                })
                .map_err(|e| match e {
                    SepError::Cancelled => PackError::Cancelled,
                    e => e.into(),
                })?;
            let mut bg = Vec::with_capacity(n * 2);
            for i in 0..n {
                bg.push(bed[2 * i] - gain * d[i]);
                bg.push(bed[2 * i + 1] - gain * d[i]);
            }
            let dialogue: Vec<f32> = d.iter().map(|v| v * gain).collect();
            separate::write_wav(&dialogue_wav, rate, 1, &dialogue)?;
            separate::write_wav(&backing_wav, rate, 2, &bg)?;
            true
        }
    };
    if !has_backing {
        let _ = std::fs::remove_file(&backing_wav);
    }
    if !progress("Finding speech", 0.0) {
        return Err(PackError::Cancelled);
    }
    let ana = separate::decode(
        ff,
        &dialogue_wav,
        16_000,
        "highpass=f=90,lowpass=f=5000",
        1,
        None,
        None,
    )?;
    let settings = VadSettings::default();
    let mut speech = speech::detect(&ana, 16_000, &settings);
    let peaks = speech::peaks(&ana, 160);
    drop(ana);
    if let Some(store) = job.vad.filter(|s| s.ready(models::VAD_MODEL)) {
        let found = (|| -> Result<Vec<f32>, PackError> {
            let raw = separate::decode(ff, &dialogue_wav, silero::RATE, "anull", 1, None, None)?;
            let mut vad = silero::Vad::load(store, &models::vad_model())?;
            vad.probabilities(&raw, cancel).map_err(|e| match e {
                SepError::Cancelled => PackError::Cancelled,
                e => e.into(),
            })
        })();
        match found {
            Ok(p) => {
                speech::apply_probabilities(&mut speech, &p, silero::FRAME_SECS, 0.5, &settings)
            }
            Err(PackError::Cancelled) => return Err(PackError::Cancelled),
            Err(e) => warnings.push(format!(
                "The Silero speech detector didn't run ({e}), so the built-in one was used."
            )),
        }
    }
    let mut preview = None;
    if job.make_preview {
        let out = job.work_dir.join("preview.mp4");
        match preview_args(ff, job.source, job.start, job.duration, &out) {
            Some(args) => {
                let mut p = |f: f64| {
                    progress("Making the preview", f);
                };
                match run_ffmpeg(ff, &args, job.duration, &out, cancel, &mut p) {
                    Ok(()) => preview = Some(out),
                    Err(PackError::Cancelled) => return Err(PackError::Cancelled),
                    Err(e) => warnings.push(format!("No video preview: {e}")),
                }
            }
            None => {
                warnings.push("No video preview: this ffmpeg has no H.264 (x264) encoder.".into())
            }
        }
    }
    Ok(Prepared {
        duration: job.duration,
        dialogue_wav,
        backing_wav: has_backing.then_some(backing_wav),
        preview,
        speech,
        peaks,
        warnings,
    })
}

// ---------------------------------------------------------------------------------------------
// Export

/// Saves one frame of `video` at `at` seconds as a PNG through `filter`. True on success.
fn still(ff: &FfmpegInfo, video: &Path, at: f64, filter: &str, out: &Path) -> bool {
    let ok = command(&ff.ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-y",
            "-ss",
        ])
        .arg(format!("{at:.3}"))
        .arg("-i")
        .arg(video)
        .args(["-frames:v", "1", "-vf", filter, "-update", "1"])
        .arg(out)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    ok && out.is_file()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportOptions {
    pub title: String,
    /// Target video height (720 or 1080). Smaller sources are kept as they are.
    pub height: u32,
    /// Raise each line so its peak sits at -1 dBFS.
    pub normalize: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportResult {
    pub folder: PathBuf,
    pub lines: usize,
    pub warnings: Vec<String>,
}

pub struct ExportJob<'a> {
    pub source: &'a Path,
    pub info: &'a MediaInfo,
    pub start: f64,
    pub duration: f64,
    pub prepared: &'a Prepared,
    pub lines: &'a [PackLine],
    pub out_parent: &'a Path,
    pub options: &'a ExportOptions,
}

/// Peak of a span of the dialogue stem, in dBFS.
fn peak_db(samples: &[f32], rate: u32, a: f64, b: f64) -> f64 {
    let lo = ((a * rate as f64) as usize).min(samples.len());
    let hi = ((b * rate as f64) as usize).min(samples.len());
    let p = samples[lo..hi].iter().fold(0f32, |m, v| m.max(v.abs()));
    20.0 * (p.max(1e-6) as f64).log10()
}

/// Writes a new pack folder. Never touches an existing folder: the pack goes into a fresh
/// one, which is removed again if anything fails.
pub fn export(
    ff: &FfmpegInfo,
    job: &ExportJob,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&str, f64),
) -> Result<ExportResult, PackError> {
    if !ff.has_libtheora {
        return Err(PackError::MissingEncoder("Theora (libtheora)"));
    }
    if !ff.has_libvorbis {
        return Err(PackError::MissingEncoder("Vorbis (libvorbis)"));
    }
    let lines: Vec<&PackLine> = job
        .lines
        .iter()
        .filter(|l| l.len() > 0.05 && !l.flags.contains(&super::lines::Flag::NotFound))
        .collect();
    if lines.is_empty() {
        return Err(PackError::NoLines);
    }
    let left_out = job.lines.len() - lines.len();
    std::fs::create_dir_all(job.out_parent)?;
    let folder = pack::fresh_folder(job.out_parent, &job.options.title);
    std::fs::create_dir(&folder)?;
    let mut result = export_into(ff, job, &lines, &folder, cancel, progress);
    if let Ok(r) = &mut result {
        if left_out > 0 {
            r.warnings.insert(
                0,
                format!(
                    "{left_out} line{} left out because {} wasn't found in the audio (marked \"not found\" in the editor).",
                    if left_out == 1 { " was" } else { "s were" },
                    if left_out == 1 { "it" } else { "they" }
                ),
            );
        }
    }
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&folder);
    }
    result
}

fn export_into(
    ff: &FfmpegInfo,
    job: &ExportJob,
    lines: &[&PackLine],
    folder: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&str, f64),
) -> Result<ExportResult, PackError> {
    let mut warnings = Vec::new();
    let owned: Vec<PackLine> = lines.iter().map(|l| (*l).clone()).collect();
    let keys = pack::line_keys(&owned);
    // Normalising needs the stem's samples; the WAV is mono, so this is small.
    let stem = if job.options.normalize {
        Some(separate::decode(
            ff,
            &job.prepared.dialogue_wav,
            48_000,
            "anull",
            1,
            None,
            None,
        )?)
    } else {
        None
    };
    let n = owned.len();
    for (i, (line, key)) in owned.iter().zip(&keys).enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(PackError::Cancelled);
        }
        progress("Writing the lines", i as f64 / n as f64);
        let gain = match &stem {
            Some(s) => (-1.0 - peak_db(s, 48_000, line.start, line.end)).clamp(-12.0, 24.0),
            None => 0.0,
        };
        let out = folder.join(format!("{key}.ogg"));
        let args = line_clip_args(&job.prepared.dialogue_wav, line, gain, &out);
        run_ffmpeg(ff, &args, 0.0, &out, cancel, &mut |_| {})?;
        if line.speaker.is_none() {
            warnings.push(format!(
                "{key} has no character, so players can't choose to dub it."
            ));
        }
    }
    if let Some(b) = &job.prepared.backing_wav {
        progress("Writing the backing track", 0.0);
        let out = folder.join("_backing_track.ogg");
        run_ffmpeg(ff, &backing_args(b, &out), 0.0, &out, cancel, &mut |_| {})?;
    } else {
        warnings.push("No backing track: undubbed parts of the scene will be silent.".into());
    }
    let out = folder.join("dub_video.ogv");
    let args = video_args(
        ff,
        job.source,
        job.info,
        job.start,
        job.duration,
        job.options.height,
        &out,
    );
    if job.info.is_hdr() && !ff.has_zscale {
        warnings.push("This HDR video couldn't be tone-mapped (your ffmpeg has no zscale), so colours may look washed out.".into());
    }
    run_ffmpeg(ff, &args, job.duration, &out, cancel, &mut |f| {
        progress("Encoding the video", f)
    })?;
    // A still of each line (shown in the game's line list) and a pack icon, taken from the
    // finished video so they're already tone-mapped. A missing picture isn't fatal.
    let mut pictures = 0;
    for (i, (line, key)) in owned.iter().zip(&keys).enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(PackError::Cancelled);
        }
        progress("Taking pictures", i as f64 / n as f64);
        let name = format!("{key}.png");
        let at = (line.start + line.len() * 0.4)
            .min(job.duration - 0.05)
            .max(0.0);
        let image = still(
            ff,
            &out,
            at,
            "scale=-2:720:flags=lanczos",
            &folder.join(&name),
        )
        .then_some(name);
        pictures += image.is_some() as usize;
        std::fs::write(
            folder.join(format!("{key}.txt")),
            pack::line_metadata(line, image.as_deref()),
        )?;
    }
    if pictures < n {
        warnings.push(format!("{} line pictures couldn't be made.", n - pictures));
    }
    let middle = owned[n / 2].start + owned[n / 2].len() * 0.4;
    let icon = still(
        ff,
        &out,
        middle.min(job.duration - 0.05).max(0.0),
        "crop=ih:ih,scale=256:256:flags=lanczos",
        &folder.join("icon.png"),
    )
    .then_some("icon.png");
    std::fs::write(
        folder.join("_pack_info.ini"),
        pack::pack_info(&job.options.title, icon),
    )?;
    Ok(ExportResult {
        folder: folder.to_path_buf(),
        lines: n,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(h: u32, transfer: Option<&str>) -> MediaInfo {
        MediaInfo {
            height: Some(h),
            color_transfer: transfer.map(String::from),
            has_audio: true,
            ..Default::default()
        }
    }

    #[test]
    fn filters_scale_before_tonemapping() {
        let f = video_filter(&info(2160, Some("smpte2084")), 720, true);
        assert!(f.starts_with("zscale=w=-2:h=720"), "{f}");
        assert!(f.contains("tonemap=tonemap=hable"));
        assert!(f.ends_with("format=yuv420p"));
        assert_eq!(
            video_filter(&info(1080, None), 720, true),
            "scale=-2:720:flags=lanczos,format=yuv420p"
        );
        // Never upscale.
        assert_eq!(video_filter(&info(480, None), 720, true), "format=yuv420p");
    }

    #[test]
    fn video_args_are_theora_cfr_without_audio() {
        let ff = FfmpegInfo {
            ffmpeg: "ffmpeg".into(),
            ffprobe: None,
            version: "9.1".into(),
            major: 9,
            has_libx264: true,
            has_flac: true,
            has_libtheora: true,
            has_libvorbis: true,
            has_zscale: true,
            hw_encoders: vec![],
        };
        let a = video_args(
            &ff,
            Path::new("film.mkv"),
            &info(2160, None),
            60.0,
            30.0,
            720,
            Path::new("dub_video.ogv"),
        );
        let s = a.join(" ");
        assert!(s.contains("-ss 60.000 -t 30.000 -i film.mkv"), "{s}");
        assert!(s.contains("-an"));
        assert!(s.contains("-fps_mode cfr"));
        assert!(s.contains("-c:v libtheora -q:v 6 -g:v 64"));
        assert!(s.ends_with("dub_video.ogv"));
    }

    #[test]
    fn frame_rates() {
        assert_eq!(output_rate(Some(23.976023)).as_deref(), Some("24000/1001"));
        assert_eq!(output_rate(Some(25.0)).as_deref(), Some("25"));
        assert_eq!(output_rate(Some(1000.0)).as_deref(), Some("60"));
        assert_eq!(output_rate(None), None);
    }

    #[test]
    fn line_clip_has_fades_and_gain() {
        let l = PackLine {
            id: 1,
            start: 2.0,
            end: 3.5,
            speaker: None,
            text: String::new(),
            confidence: 1.0,
            flags: vec![],
        };
        let s = line_clip_args(Path::new("d.wav"), &l, 3.0, Path::new("01.ogg")).join(" ");
        assert!(s.contains("-ss 2.000 -t 1.500"), "{s}");
        assert!(s.contains("afade=t=out:st=1.495"), "{s}");
        assert!(s.contains("volume=3.00dB"));
        assert!(s.contains("libvorbis"));
    }
}
