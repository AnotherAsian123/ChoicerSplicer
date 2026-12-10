//! Turns a dub session plus a video source into one ffmpeg command.
//!
//! Timeline maths: every dub timestamp `t` is relative to the pack video. When the user brings
//! their own source, alignment gives `offset` (where pack-time 0 sits in the source, seconds) and
//! `ratio` (source seconds per pack second, e.g. 0.959 for a PAL speed-up). A line therefore lands
//! at source time `offset + t * ratio`, and at output time `offset + t * ratio - cut_start`.

use crate::ffmpeg::{FfmpegInfo, MediaInfo};
use crate::game::Line;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

pub const MIX_RATE: u32 = 48_000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    /// Video stream-copied (bit-identical) + FLAC in MKV.
    Archive,
    /// x264 `-qp 0` (pixel-identical) + FLAC in MKV.
    Lossless,
    /// H.264 CRF 14 + AAC 384k in MP4, YouTube's recommended upload format.
    Youtube,
}

impl Preset {
    pub fn extension(self) -> &'static str {
        match self {
            Preset::Archive | Preset::Lossless => "mkv",
            Preset::Youtube => "mp4",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// The pack's own `dub_video.ogv`.
    PackVideo,
    /// A clip the user already cut from their film (fine-aligned, then trimmed).
    PreCutClip,
    /// A whole film/episode; the scene is found and cut out.
    Film,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BackingChoice {
    /// Pack backing track if present, else the source minus its centre channel (5.1/7.1),
    /// else the source's full audio.
    Auto,
    PackBacking,
    /// Source audio with the dialogue (centre) channel removed. Needs 5.1 or 7.1.
    SourceNoCentre,
    SourceFull,
    /// A background file the user made themselves (e.g. vocals removed with UVR). It is lined
    /// up with the pack video automatically; see [`RenderRequest::custom_backing`].
    Custom,
    /// The source's own audio with the voices removed by the AI model (any source).
    AiVoices,
    /// 5.1/7.1 only: the AI cleans just the centre channel, which is folded back into a
    /// stereo downmix with every other channel untouched.
    AiCentre,
    None,
}

impl BackingChoice {
    pub fn is_ai(self) -> bool {
        matches!(self, BackingChoice::AiVoices | BackingChoice::AiCentre)
    }
}

/// The user's own background file and where it sits relative to the pack video
/// (`custom time = offset + pack time * ratio`, the same maths as the video source).
#[derive(Debug, Clone)]
pub struct CustomBacking {
    pub path: PathBuf,
    pub alignment: Alignment,
}

/// Default dip for the background under each line.
pub const DEFAULT_DUCK_DB: f64 = 10.0;
/// How far ahead of a line the background starts to dip, and how long it takes to come back.
pub const DUCK_ATTACK: f64 = 0.25;
pub const DUCK_RELEASE: f64 = 0.5;
/// Lines closer together than this (beyond the fades) share one dip instead of bobbing up.
pub const DUCK_HOLD: f64 = 1.0;
/// Used for ducking when a recording's length can't be read.
const FALLBACK_LINE_LEN: f64 = 3.0;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Alignment {
    pub offset: f64,
    pub ratio: f64,
}

impl Default for Alignment {
    fn default() -> Self {
        Self {
            offset: 0.0,
            ratio: 1.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RenderRequest {
    pub lines: Vec<Line>,
    pub pack_video: PathBuf,
    pub pack_duration: f64,
    pub pack_backing: Option<PathBuf>,
    pub source_kind: SourceKind,
    /// Required for `PreCutClip` / `Film`.
    pub source: Option<PathBuf>,
    /// Probe of the video source actually used (pack video or the user's file).
    pub source_info: MediaInfo,
    pub alignment: Alignment,
    pub preset: Preset,
    pub backing: BackingChoice,
    pub output: PathBuf,
    /// Downscale to at most this height (re-encoding presets only).
    pub max_height: Option<u32>,
    /// `h264_nvenc` / `h264_qsv` / `h264_amf` for the YouTube preset.
    pub hw_encoder: Option<String>,
    pub dub_gain_db: f64,
    pub backing_gain_db: f64,
    /// Lower the background by this many dB while a line plays (0 = off).
    pub duck_db: f64,
    /// Required for [`BackingChoice::Custom`].
    pub custom_backing: Option<CustomBacking>,
    /// Required for the AI choices: the separated background, already trimmed to the output
    /// (its first sample is output time 0). Made by [`crate::separate::make_background`] for
    /// the span [`ai_span`] returns.
    pub ai_backing: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderPlan {
    pub args: Vec<String>,
    pub filter_script: String,
    /// Output duration in seconds (drives the progress bar).
    pub duration: f64,
    pub cut_start: f64,
    pub warnings: Vec<String>,
    pub backing_used: BackingChoice,
}

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("this source needs a file to be chosen")]
    MissingSource,
    #[error("the Archive preset copies the video untouched, so it can't cut a scene out of a whole film. Use Lossless or YouTube, or cut the clip first.")]
    ArchiveCannotCut,
    #[error("the Archive preset needs the pack video or a pre-cut clip")]
    ArchiveNeedsCopySource,
    #[error("your ffmpeg has no libx264 encoder. Install a full build (winget install Gyan.FFmpeg) or use Archive.")]
    NoX264,
    #[error("none of the dub lines has a start time, so nothing can be placed")]
    NoTimedLines,
    #[error("the scene would start after the end of your clip (offset {0:.3}s)")]
    NothingToRender(f64),
    #[error("the output can't be written into the game's folder or over an input file")]
    UnsafeOutput,
    #[error("choose your background file first")]
    MissingCustomBacking,
    #[error("the voices haven't been removed yet")]
    MissingAiBacking,
}

fn db(v: f64) -> String {
    format!("{v:.2}dB")
}

/// Formats seconds for ffmpeg with microsecond precision.
pub fn secs(v: f64) -> String {
    format!("{:.6}", v.max(0.0))
}

const NORM: &str = "aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo";

/// Places an audio chain at output time `at` (seconds); negative times trim the start instead.
fn place(label_in: &str, at: f64, label_out: &str, extra: &str, g: &mut String) {
    let pre = if extra.is_empty() {
        String::new()
    } else {
        format!("{extra},")
    };
    if at >= 0.0 {
        let samples = (at * MIX_RATE as f64).round() as i64;
        let _ = writeln!(
            g,
            "{label_in}{pre}{NORM},adelay=delays={samples}S:all=1{label_out};"
        );
    } else {
        let _ = writeln!(
            g,
            "{label_in}{pre}{NORM},atrim=start={},asetpts=PTS-STARTPTS{label_out};",
            secs(-at)
        );
    }
}

/// Builds a `volume` expression that dips by `duck_db` while any line plays, with a short
/// fade down before each line and a gentle return after. `spans` are output-time intervals.
pub fn duck_expression(spans: &[(f64, f64)], duck_db: f64) -> Option<String> {
    if duck_db <= 0.0 || spans.is_empty() {
        return None;
    }
    let mut v: Vec<(f64, f64)> = spans.to_vec();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Merge lines whose fades would touch, so the background stays down between close lines.
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (a, b) in v {
        match merged.last_mut() {
            Some(last) if a - DUCK_ATTACK <= last.1 + DUCK_RELEASE + DUCK_HOLD => {
                last.1 = last.1.max(b)
            }
            _ => merged.push((a, b)),
        }
    }
    let terms: Vec<String> = merged
        .iter()
        .map(|(a, b)| {
            format!(
                "clip((t-{:.4})/{DUCK_ATTACK},0,1)*clip(({:.4}-t)/{DUCK_RELEASE},0,1)",
                a - DUCK_ATTACK,
                b + DUCK_RELEASE
            )
        })
        .collect();
    // The terms never overlap after merging, so their sum is a 0..1 envelope.
    Some(format!("pow(10,-{:.3}/20*({}))", duck_db, terms.join("+")))
}

/// Downmix that drops the centre (dialogue) channel, by channel index so it works for
/// `5.1`, `5.1(side)`, `7.1` alike. Order: FL FR FC LFE BL/SL BR/SR [SL SR].
pub fn no_centre_pan(channels: u32) -> Option<String> {
    match channels {
        6 => Some("pan=stereo|c0=c0+0.707*c4+0.5*c3|c1=c1+0.707*c5+0.5*c3".into()),
        8 => Some("pan=stereo|c0=c0+0.5*c4+0.5*c6+0.5*c3|c1=c1+0.5*c5+0.5*c7+0.5*c3".into()),
        _ => None,
    }
}

/// The alignment actually used: the pack video is its own timeline.
fn effective_alignment(req: &RenderRequest) -> Alignment {
    let mut al = if req.source_kind != SourceKind::PackVideo {
        req.alignment
    } else {
        Alignment::default()
    };
    if al.ratio <= 0.0 {
        al.ratio = 1.0;
    }
    al
}

/// Where the output starts in the source, how long it is, and whether the input is trimmed.
fn cut_range(
    req: &RenderRequest,
    warnings: &mut Vec<String>,
) -> Result<(f64, f64, bool), PlanError> {
    let al = effective_alignment(req);
    let ratio = al.ratio;
    let scene_len = req.pack_duration * ratio;
    let src_len = req.source_info.duration.unwrap_or(f64::MAX);
    // Where the output starts in the source, and how long it is.
    let (cut_start, duration, trim_input) = match (req.source_kind, req.preset) {
        (SourceKind::PackVideo, _) => (0.0, req.pack_duration, false),
        (SourceKind::PreCutClip, Preset::Archive) => {
            // Stream copy cannot cut frame-exactly, so keep the whole clip and shift the audio.
            if al.offset.abs() > 0.5 {
                warnings.push(format!(
                    "Archive keeps your whole clip; the scene starts {:.3}s into it.",
                    al.offset
                ));
            }
            (0.0, src_len.min(f64::MAX), false)
        }
        (SourceKind::PreCutClip, _) => {
            let start = al.offset.max(0.0);
            if start >= src_len {
                return Err(PlanError::NothingToRender(al.offset));
            }
            let dur = (al.offset + scene_len - start).min(src_len - start);
            (start, dur, start > 0.0 || dur < src_len - 0.01)
        }
        (SourceKind::Film, _) => {
            let start = al.offset.max(0.0);
            if start >= src_len {
                return Err(PlanError::NothingToRender(al.offset));
            }
            (
                start,
                (al.offset + scene_len - start).min(src_len - start),
                true,
            )
        }
    };
    let duration = if duration.is_finite() && duration < f64::MAX / 2.0 {
        duration
    } else {
        req.pack_duration
    };
    Ok((cut_start, duration, trim_input))
}

/// The span of the video source the AI background must cover: `(file, start, length)`.
/// `start`/`length` are `None` when the whole file is used.
pub fn ai_span(req: &RenderRequest) -> Result<(PathBuf, Option<f64>, Option<f64>), PlanError> {
    let src = if req.source_kind != SourceKind::PackVideo {
        req.source.clone().ok_or(PlanError::MissingSource)?
    } else {
        req.pack_video.clone()
    };
    let (cut_start, duration, trim) = cut_range(req, &mut Vec::new())?;
    Ok(if trim {
        (src, Some(cut_start), Some(duration))
    } else {
        (src, None, Some(duration))
    })
}

pub fn build_plan(
    req: &RenderRequest,
    ff: &FfmpegInfo,
    script_path: &Path,
    game_root: Option<&Path>,
) -> Result<RenderPlan, PlanError> {
    let mut warnings = Vec::new();
    let own = req.source_kind != SourceKind::PackVideo;
    let src = if own {
        req.source.clone().ok_or(PlanError::MissingSource)?
    } else {
        req.pack_video.clone()
    };

    // Safety: never write into the game folder or over an input.
    if let Some(root) = game_root {
        if crate::game::is_inside(&req.output, root) {
            return Err(PlanError::UnsafeOutput);
        }
    }
    if req.output == src
        || req.lines.iter().any(|l| l.wav == req.output)
        || req
            .custom_backing
            .as_ref()
            .is_some_and(|c| c.path == req.output)
    {
        return Err(PlanError::UnsafeOutput);
    }

    match (req.preset, req.source_kind) {
        (Preset::Archive, SourceKind::Film) => return Err(PlanError::ArchiveCannotCut),
        (Preset::Lossless, _) if !ff.has_libx264 => return Err(PlanError::NoX264),
        (Preset::Youtube, _) if !ff.has_libx264 && req.hw_encoder.is_none() => {
            return Err(PlanError::NoX264)
        }
        _ => {}
    }

    let al = effective_alignment(req);
    let ratio = al.ratio;
    let (cut_start, duration, trim_input) = cut_range(req, &mut warnings)?;

    // ---- Inputs ----
    let mut args: Vec<String> = [
        "-hide_banner",
        "-y",
        "-loglevel",
        "error",
        "-nostats",
        "-progress",
        "pipe:1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if trim_input {
        args.extend(["-ss".into(), secs(cut_start), "-t".into(), secs(duration)]);
    }
    args.extend(["-i".into(), src.to_string_lossy().into_owned()]);
    let mut next_input = 1usize;

    // ---- Backing choice ----
    let channels = req.source_info.audio_channels.unwrap_or(0);
    let backing = match req.backing {
        BackingChoice::Auto => {
            if req.pack_backing.is_some() {
                BackingChoice::PackBacking
            } else if own && no_centre_pan(channels).is_some() {
                BackingChoice::SourceNoCentre
            } else if req.source_info.has_audio {
                BackingChoice::SourceFull
            } else {
                BackingChoice::None
            }
        }
        BackingChoice::Custom if req.custom_backing.is_none() => {
            return Err(PlanError::MissingCustomBacking)
        }
        b if b.is_ai() && req.ai_backing.is_none() => return Err(PlanError::MissingAiBacking),
        BackingChoice::PackBacking if req.pack_backing.is_none() => {
            warnings.push("This pack has no backing track; using none.".into());
            BackingChoice::None
        }
        BackingChoice::SourceNoCentre if no_centre_pan(channels).is_none() => {
            warnings.push(format!(
                "The source has {channels} audio channels, not 5.1/7.1, so the voices can't be removed. Using its full audio."
            ));
            BackingChoice::SourceFull
        }
        b => b,
    };
    if backing == BackingChoice::SourceFull && req.source_info.has_audio {
        warnings.push("The original voices will still be audible under your dub.".into());
    }

    let mut g = String::new();
    let _ = writeln!(
        g,
        "anullsrc=r={MIX_RATE}:cl=stereo,atrim=duration={}[base];",
        secs(duration)
    );
    let mut mix = vec!["[base]".to_string()];

    match backing {
        BackingChoice::PackBacking => {
            let p = req.pack_backing.as_ref().unwrap();
            args.extend(["-i".into(), p.to_string_lossy().into_owned()]);
            let idx = next_input;
            next_input += 1;
            let mut extra = format!("volume={}", db(req.backing_gain_db));
            if (ratio - 1.0).abs() > 1e-4 {
                // Keep the pack's backing in step with a sped-up/slowed source.
                let _ = write!(extra, ",atempo={:.6}", 1.0 / ratio);
            }
            place(
                &format!("[{idx}:a]"),
                al.offset - cut_start,
                "[bgraw]",
                &extra,
                &mut g,
            );
        }
        BackingChoice::Custom => {
            let c = req.custom_backing.as_ref().unwrap();
            args.extend(["-i".into(), c.path.to_string_lossy().into_owned()]);
            let idx = next_input;
            next_input += 1;
            let c_ratio = if c.alignment.ratio > 0.0 {
                c.alignment.ratio
            } else {
                1.0
            };
            let mut extra = format!("volume={}", db(req.backing_gain_db));
            // Background seconds per output second is c_ratio / ratio; atempo speeds it to match.
            let tempo = c_ratio / ratio;
            if (tempo - 1.0).abs() > 1e-4 {
                let _ = write!(extra, ",atempo={tempo:.6}");
            }
            // Output time of the file's first sample.
            let at = al.offset - ratio * c.alignment.offset / c_ratio - cut_start;
            place(&format!("[{idx}:a]"), at, "[bgraw]", &extra, &mut g);
        }
        BackingChoice::AiVoices | BackingChoice::AiCentre => {
            let p = req.ai_backing.as_ref().unwrap();
            args.extend(["-i".into(), p.to_string_lossy().into_owned()]);
            let idx = next_input;
            next_input += 1;
            // Made from exactly the output's span, so it starts at output time 0.
            let extra = format!("volume={}", db(req.backing_gain_db));
            place(&format!("[{idx}:a]"), 0.0, "[bgraw]", &extra, &mut g);
        }
        BackingChoice::SourceNoCentre | BackingChoice::SourceFull => {
            let mut extra = String::new();
            if backing == BackingChoice::SourceNoCentre {
                extra = no_centre_pan(channels).unwrap();
                extra.push(',');
            }
            let _ = write!(extra, "volume={}", db(req.backing_gain_db));
            // Input 0 was already trimmed with -ss when cutting, so it starts at output 0.
            place("[0:a:0]", 0.0, "[bgraw]", &extra, &mut g);
        }
        _ => {}
    }
    let has_bg = matches!(
        backing,
        BackingChoice::PackBacking
            | BackingChoice::Custom
            | BackingChoice::AiVoices
            | BackingChoice::AiCentre
            | BackingChoice::SourceNoCentre
            | BackingChoice::SourceFull
    );
    let mut spans: Vec<(f64, f64)> = Vec::new();

    // ---- Dub lines ----
    let mut placed = 0usize;
    for line in &req.lines {
        let times: Vec<f64> = line
            .timestamps
            .iter()
            .map(|t| al.offset + t * ratio - cut_start)
            .filter(|&o| {
                let ok = o > -0.05 && o < duration;
                if !ok {
                    warnings.push(format!(
                        "Line {} falls outside the clip and was skipped.",
                        line.key
                    ));
                }
                ok
            })
            .collect();
        if times.is_empty() {
            continue;
        }
        let len = line.duration.unwrap_or(FALLBACK_LINE_LEN);
        spans.extend(times.iter().map(|&t| (t, t + len)));
        args.extend(["-i".into(), line.wav.to_string_lossy().into_owned()]);
        let idx = next_input;
        next_input += 1;
        let vol = format!("volume={}", db(req.dub_gain_db));
        if times.len() == 1 {
            let lbl = format!("[l{idx}]");
            place(&format!("[{idx}:a]"), times[0].max(0.0), &lbl, &vol, &mut g);
            mix.push(lbl);
        } else {
            let splits: Vec<String> = (0..times.len()).map(|k| format!("[s{idx}_{k}]")).collect();
            let _ = writeln!(g, "[{idx}:a]asplit={}{};", times.len(), splits.concat());
            for (k, t) in times.iter().enumerate() {
                let lbl = format!("[l{idx}_{k}]");
                place(&splits[k], t.max(0.0), &lbl, &vol, &mut g);
                mix.push(lbl);
            }
        }
        placed += 1;
    }
    if placed == 0 {
        return Err(PlanError::NoTimedLines);
    }
    let unplaced = req.lines.iter().filter(|l| l.timestamps.is_empty()).count();
    if unplaced > 0 {
        warnings.push(format!(
            "{unplaced} line(s) have no start time in the pack and were left out."
        ));
    }

    if has_bg {
        match duck_expression(&spans, req.duck_db) {
            Some(expr) => {
                // Small frames so the volume curve moves smoothly (10 ms steps at 48 kHz).
                let _ = writeln!(
                    g,
                    "[bgraw]asetnsamples=n=480:p=0,volume=volume='{expr}':eval=frame[bg];"
                );
            }
            None => {
                let _ = writeln!(g, "[bgraw]anull[bg];");
            }
        }
        mix.insert(1, "[bg]".into());
    }

    // Dubs are mixed at full level over the backing, so loud moments can go past 0 dB.
    // A look-ahead peak limiter catches only those peaks (no auto-levelling), and its
    // latency compensation keeps every line on its exact sample.
    let limiter = if ff.major == 0 || ff.major >= 6 {
        ",alimiter=limit=0.794:attack=5:release=50:level=0:latency=1"
    } else {
        warnings.push("This ffmpeg is too old for the peak limiter; loud moments may clip.".into());
        ""
    };
    let _ = write!(
        g,
        "{}amix=inputs={}:normalize=0:duration=first:dropout_transition=0{limiter}[aout]",
        mix.concat(),
        mix.len()
    );

    // ---- Filter graph from a file (avoids Windows' 32k command-line limit) ----
    if ff.supports_slash_options() {
        args.push("-/filter_complex".into());
    } else {
        args.push("-filter_complex_script".into());
    }
    args.push(script_path.to_string_lossy().into_owned());
    args.extend([
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "[aout]".into(),
    ]);

    // ---- Encoding ----
    let scale = req.max_height.and_then(|h| {
        let src_h = req.source_info.height.unwrap_or(u32::MAX);
        (h < src_h).then(|| format!("scale=-2:{h}:flags=lanczos"))
    });
    match req.preset {
        Preset::Archive => {
            if scale.is_some() {
                warnings.push("Archive never resizes; the max height setting was ignored.".into());
            }
            args.extend(["-c:v", "copy", "-c:a", "flac", "-sample_fmt", "s32"].map(String::from));
        }
        Preset::Lossless => {
            if let Some(s) = &scale {
                args.extend(["-vf".into(), s.clone()]);
                warnings
                    .push("Resizing makes the Lossless preset no longer pixel-identical.".into());
            }
            args.extend(
                [
                    "-c:v",
                    "libx264",
                    "-qp",
                    "0",
                    "-preset",
                    "slow",
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    "flac",
                    "-sample_fmt",
                    "s32",
                ]
                .map(String::from),
            );
        }
        Preset::Youtube => {
            if let Some(s) = &scale {
                args.extend(["-vf".into(), s.clone()]);
            }
            match req.hw_encoder.as_deref() {
                Some("h264_nvenc") => args.extend(
                    [
                        "-c:v",
                        "h264_nvenc",
                        "-preset",
                        "p6",
                        "-rc",
                        "vbr",
                        "-cq",
                        "16",
                        "-b:v",
                        "0",
                    ]
                    .map(String::from),
                ),
                Some("h264_qsv") => args.extend(
                    [
                        "-c:v",
                        "h264_qsv",
                        "-preset",
                        "slower",
                        "-global_quality",
                        "18",
                    ]
                    .map(String::from),
                ),
                Some("h264_amf") => args.extend(
                    [
                        "-c:v", "h264_amf", "-quality", "quality", "-rc", "cqp", "-qp_i", "16",
                        "-qp_p", "18",
                    ]
                    .map(String::from),
                ),
                _ => args.extend(
                    [
                        "-c:v",
                        "libx264",
                        "-crf",
                        "14",
                        "-preset",
                        "slow",
                        "-profile:v",
                        "high",
                    ]
                    .map(String::from),
                ),
            }
            args.extend(
                [
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    "aac",
                    "-b:a",
                    "384k",
                    "-ar",
                    "48000",
                    "-movflags",
                    "+faststart",
                ]
                .map(String::from),
            );
        }
    }
    args.extend(["-t".into(), secs(duration)]);
    args.push(req.output.to_string_lossy().into_owned());

    Ok(RenderPlan {
        args,
        filter_script: g,
        duration,
        cut_start,
        warnings,
        backing_used: backing,
    })
}

/// Parses `out_time_us=` / `out_time_ms=` lines from `-progress` output into seconds.
pub fn parse_progress_line(line: &str) -> Option<f64> {
    let (k, v) = line.trim().split_once('=')?;
    match k {
        // Both keys are microseconds (the `_ms` name is a historical ffmpeg quirk).
        "out_time_us" | "out_time_ms" => v.parse::<f64>().ok().map(|us| us / 1_000_000.0),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ff(major: u32) -> FfmpegInfo {
        FfmpegInfo {
            ffmpeg: "ffmpeg".into(),
            ffprobe: None,
            version: format!("{major}.0"),
            major,
            has_libx264: true,
            has_flac: true,
            has_libtheora: true,
            has_libvorbis: true,
            has_zscale: true,
            hw_encoders: vec![],
        }
    }

    fn line(key: &str, ts: &[f64]) -> Line {
        Line {
            key: key.into(),
            wav: format!("/rec/_dubrecord_{key}.wav").into(),
            character: None,
            timestamps: ts.to_vec(),
            timing_source: Some("pack".into()),
            duration: Some(1.5),
        }
    }

    fn req(kind: SourceKind, preset: Preset) -> RenderRequest {
        RenderRequest {
            lines: vec![
                line("01_A", &[2.0]),
                line("02_B", &[5.0, 9.5]),
                line("03_C", &[]),
            ],
            pack_video: "/pack/dub_video.ogv".into(),
            pack_duration: 12.0,
            pack_backing: Some("/pack/_backing_track.ogg".into()),
            source_kind: kind,
            source: (kind != SourceKind::PackVideo).then(|| "/films/movie.mkv".into()),
            source_info: MediaInfo {
                duration: Some(7200.0),
                audio_channels: Some(6),
                has_audio: true,
                height: Some(2160),
                ..Default::default()
            },
            alignment: Alignment {
                offset: 100.0,
                ratio: 1.0,
            },
            preset,
            backing: BackingChoice::Auto,
            output: "/out/x.mkv".into(),
            max_height: None,
            hw_encoder: None,
            dub_gain_db: 0.0,
            backing_gain_db: 0.0,
            duck_db: 0.0,
            custom_backing: None,
            ai_backing: None,
        }
    }

    #[test]
    fn pack_archive_plan() {
        let p = build_plan(
            &req(SourceKind::PackVideo, Preset::Archive),
            &ff(9),
            Path::new("/t/g.txt"),
            None,
        )
        .unwrap();
        assert!(p.args.windows(2).any(|w| w == ["-c:v", "copy"]));
        assert!(p.args.contains(&"-/filter_complex".to_string()));
        assert!(!p.args.contains(&"-ss".to_string()));
        assert!(p.filter_script.contains("adelay=delays=96000S:all=1"));
        assert!(p.filter_script.contains("asplit=2"));
        assert!(p.filter_script.contains("adelay=delays=456000S"));
        assert!(p
            .filter_script
            .contains("amix=inputs=5:normalize=0:duration=first"));
        assert_eq!(p.duration, 12.0);
        assert_eq!(p.backing_used, BackingChoice::PackBacking);
        assert!(p.warnings.iter().any(|w| w.contains("1 line(s)")));
    }

    #[test]
    fn old_ffmpeg_uses_script_option() {
        let p = build_plan(
            &req(SourceKind::PackVideo, Preset::Archive),
            &ff(6),
            Path::new("/t/g.txt"),
            None,
        )
        .unwrap();
        assert!(p.args.contains(&"-filter_complex_script".to_string()));
    }

    #[test]
    fn film_cut_youtube() {
        let mut r = req(SourceKind::Film, Preset::Youtube);
        r.pack_backing = None;
        r.output = "/out/x.mp4".into();
        let p = build_plan(&r, &ff(9), Path::new("/t/g.txt"), None).unwrap();
        let i = p.args.iter().position(|a| a == "-ss").unwrap();
        assert_eq!(p.args[i + 1], "100.000000");
        assert_eq!(p.backing_used, BackingChoice::SourceNoCentre);
        assert!(p.filter_script.contains("pan=stereo|c0=c0+0.707*c4"));
        // Line at pack 2.0s -> output 2.0s.
        assert!(p.filter_script.contains("adelay=delays=96000S"));
        assert!(p.args.contains(&"libx264".to_string()));
    }

    #[test]
    fn film_archive_refused() {
        let e = build_plan(
            &req(SourceKind::Film, Preset::Archive),
            &ff(9),
            Path::new("/t/g.txt"),
            None,
        );
        assert!(matches!(e, Err(PlanError::ArchiveCannotCut)));
    }

    #[test]
    fn precut_clip_negative_offset_and_speed() {
        // User's clip starts 0.5s *after* the scene, and runs 4% slow (PAL -> film).
        let mut r = req(SourceKind::PreCutClip, Preset::Lossless);
        r.source_info.duration = Some(13.0);
        r.alignment = Alignment {
            offset: -0.5,
            ratio: 0.96,
        };
        let p = build_plan(&r, &ff(9), Path::new("/t/g.txt"), None).unwrap();
        assert!(!p.args.contains(&"-ss".to_string()) || p.cut_start == 0.0);
        // Line at 2.0 -> -0.5 + 1.92 = 1.42s -> 68160 samples.
        assert!(p.filter_script.contains("adelay=delays=68160S"));
        // Backing starts 0.5s early -> trimmed, and tempo-corrected.
        assert!(p.filter_script.contains("atrim=start=0.500000"));
        assert!(p.filter_script.contains("atempo=1.041667"));
    }

    #[test]
    fn precut_archive_keeps_whole_clip() {
        let mut r = req(SourceKind::PreCutClip, Preset::Archive);
        r.source_info.duration = Some(15.0);
        r.alignment = Alignment {
            offset: 1.25,
            ratio: 1.0,
        };
        let p = build_plan(&r, &ff(9), Path::new("/t/g.txt"), None).unwrap();
        assert_eq!(p.cut_start, 0.0);
        assert_eq!(p.duration, 15.0);
        // Line at 2.0 -> 3.25s.
        assert!(p.filter_script.contains("adelay=delays=156000S"));
    }

    #[test]
    fn refuses_writing_into_game() {
        let tmp = std::env::temp_dir().join("cs_game_guard");
        std::fs::create_dir_all(&tmp).unwrap();
        let mut r = req(SourceKind::PackVideo, Preset::Archive);
        r.output = tmp.join("out.mkv");
        let e = build_plan(&r, &ff(9), Path::new("/t/g.txt"), Some(&tmp));
        assert!(matches!(e, Err(PlanError::UnsafeOutput)));
    }

    #[test]
    fn ducking_merges_close_lines() {
        assert!(duck_expression(&[(1.0, 2.0)], 0.0).is_none());
        let e = duck_expression(&[(10.0, 12.0), (1.0, 2.0), (2.5, 3.0)], 10.0).unwrap();
        // 1-2 and 2.5-3 merge; 10-12 stays separate.
        assert_eq!(e.matches("clip((t-").count(), 2);
        assert!(e.starts_with("pow(10,-10.000/20*("));
        assert!(e.contains("clip((t-0.7500)/0.25,0,1)*clip((3.5000-t)/0.5,0,1)"));
    }

    #[test]
    fn ducking_applies_to_background() {
        let mut r = req(SourceKind::PackVideo, Preset::Archive);
        r.duck_db = 10.0;
        let p = build_plan(&r, &ff(9), Path::new("/t/g.txt"), None).unwrap();
        assert!(p
            .filter_script
            .contains("[bgraw]asetnsamples=n=480:p=0,volume=volume='pow(10,-10.000/20*"));
        assert!(p.filter_script.contains(":eval=frame[bg];"));
        r.backing = BackingChoice::None;
        let p = build_plan(&r, &ff(9), Path::new("/t/g.txt"), None).unwrap();
        assert!(!p.filter_script.contains("[bg]"));
    }

    #[test]
    fn custom_background_is_placed_from_its_alignment() {
        let mut r = req(SourceKind::PackVideo, Preset::Archive);
        r.backing = BackingChoice::Custom;
        assert!(matches!(
            build_plan(&r, &ff(9), Path::new("/t/g.txt"), None),
            Err(PlanError::MissingCustomBacking)
        ));
        // A background made from a whole film: the scene starts 25 s into it.
        r.custom_backing = Some(CustomBacking {
            path: "/stems/film-novocals.flac".into(),
            alignment: Alignment {
                offset: 25.0,
                ratio: 1.0,
            },
        });
        let p = build_plan(&r, &ff(9), Path::new("/t/g.txt"), None).unwrap();
        assert!(p.args.contains(&"/stems/film-novocals.flac".to_string()));
        assert!(p.filter_script.contains("atrim=start=25.000000"));
        assert!(!p.filter_script.contains("atempo"));
        assert_eq!(p.backing_used, BackingChoice::Custom);
    }

    #[test]
    fn ai_background_covers_the_output_span() {
        let mut r = req(SourceKind::Film, Preset::Lossless);
        r.backing = BackingChoice::AiCentre;
        assert!(matches!(
            build_plan(&r, &ff(9), Path::new("/t/g.txt"), None),
            Err(PlanError::MissingAiBacking)
        ));
        // The film is cut from the scene's start, so the AI background must cover that span.
        let (file, start, len) = ai_span(&r).unwrap();
        assert_eq!(file, PathBuf::from("/films/movie.mkv"));
        assert_eq!(start, Some(100.0));
        assert_eq!(len, Some(12.0));
        r.ai_backing = Some("/cache/bg.wav".into());
        let p = build_plan(&r, &ff(9), Path::new("/t/g.txt"), None).unwrap();
        assert!(p.args.contains(&"/cache/bg.wav".to_string()));
        assert!(p.filter_script.contains("adelay=delays=0S"));
        assert_eq!(p.backing_used, BackingChoice::AiCentre);

        // The pack video is used whole.
        let mut r = req(SourceKind::PackVideo, Preset::Archive);
        r.backing = BackingChoice::AiVoices;
        let (file, start, len) = ai_span(&r).unwrap();
        assert_eq!(file, PathBuf::from("/pack/dub_video.ogv"));
        assert_eq!((start, len), (None, Some(12.0)));
    }

    #[test]
    fn progress() {
        assert_eq!(parse_progress_line("out_time_us=1500000"), Some(1.5));
        assert_eq!(parse_progress_line("frame=12"), None);
    }
}
