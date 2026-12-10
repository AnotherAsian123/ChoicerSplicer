//! "Make a pack" commands: movie clip -> Choicer Voicer dub pack.
//! The heavy lifting is in `splicer_core::packmaker`; this keeps the prepared clip in memory
//! between the editor's calls.

use super::{claim, AppState, Progress};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use splicer_core::ffmpeg::{self, MediaInfo};
use splicer_core::packmaker::{self, lines, media, text};
use splicer_core::separate;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter, Manager, State};

/// The clip being edited.
pub struct PmSession {
    source: PathBuf,
    info: MediaInfo,
    start: f64,
    end: f64,
    prepared: media::Prepared,
}

#[derive(Deserialize)]
pub struct PrepareArgs {
    source: String,
    start: f64,
    end: f64,
    dialogue: media::DialogueSource,
    preview: bool,
}

#[derive(Serialize)]
pub struct PrepareView {
    duration: f64,
    /// (min, max) per 10 ms, flattened: [min0, max0, min1, max1, ...].
    peaks: Vec<f32>,
    /// Loudness per 10 ms (dBFS), for snapping edges and finding pauses.
    db: Vec<f32>,
    threshold_db: f32,
    regions: Vec<(f64, f64)>,
    preview: Option<String>,
    has_backing: bool,
    warnings: Vec<String>,
}

fn view_of(s: &PmSession) -> PrepareView {
    let p = &s.prepared;
    PrepareView {
        duration: p.duration,
        peaks: p.peaks.iter().flat_map(|&(a, b)| [a, b]).collect(),
        db: p.speech.db.clone(),
        threshold_db: p.speech.threshold_db,
        regions: p.speech.regions.clone(),
        preview: p.preview.as_ref().map(|x| x.to_string_lossy().into_owned()),
        has_backing: p.backing_wav.is_some(),
        warnings: p.warnings.clone(),
    }
}

/// A work folder per source + range + dialogue choice, so reopening a project is instant.
fn work_dir(state: &AppState, a: &PrepareArgs, info: &MediaInfo) -> PathBuf {
    use sha2::Digest;
    let mtime = std::fs::metadata(&a.source)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut h = sha2::Sha256::new();
    h.update(format!(
        "{}|{mtime}|{:?}|{}|{}|{:?}|{}",
        a.source,
        info.duration.map(|d| (d * 1000.0) as i64),
        (a.start * 1000.0).round() as i64,
        (a.end * 1000.0).round() as i64,
        a.dialogue,
        a.preview
    ));
    let key: String = h
        .finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect();
    state.work_root.join(key)
}

/// Keeps the newest few work folders and removes the rest (they can be large).
fn prune_work(root: &Path, keep: &Path) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| e.path().is_dir() && e.path() != keep)
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.0));
    for (_, d) in dirs.into_iter().skip(2) {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tauri::command]
pub async fn pm_prepare(
    app: AppHandle,
    state: State<'_, AppState>,
    args: PrepareArgs,
) -> Result<PrepareView, String> {
    let _guard = claim(&state)?;
    let ff = state.ff()?;
    let src = PathBuf::from(&args.source);
    if !src.is_file() {
        return Err("That video file no longer exists.".into());
    }
    let info = {
        let ff = ff.clone();
        let src = src.clone();
        tauri::async_runtime::spawn_blocking(move || ffmpeg::probe(&ff, &src))
            .await
            .map_err(|e| e.to_string())?
    };
    let total = info.duration.unwrap_or(f64::MAX);
    let start = args.start.max(0.0);
    let end = args.end.min(total);
    if end - start < 0.5 {
        return Err("Choose a range of at least half a second.".into());
    }
    if end - start > 900.0 {
        return Err("Scenes are limited to 15 minutes. Choose a shorter range.".into());
    }
    let work = work_dir(&state, &args, &info);
    let _ = app.asset_protocol_scope().allow_directory(&work, false);
    let cached: Option<media::Prepared> = std::fs::read(work.join("prepared.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<media::Prepared>(&b).ok())
        .filter(|p| p.dialogue_wav.is_file())
        // Find the speech again once the Silero detector has been downloaded.
        .filter(|p| {
            p.speech.detector != splicer_core::packmaker::speech::Detector::Level
                || !state.store.ready(splicer_core::models::VAD_MODEL)
        });
    let prepared = match cached {
        Some(p) => p,
        None => {
            let (store, model, gpu) = {
                let s = state.settings.lock().unwrap();
                let id = s
                    .ai_model
                    .clone()
                    .unwrap_or_else(|| splicer_core::models::DEFAULT_MODEL.into());
                (
                    state.store.clone(),
                    state.store.model(&id),
                    s.ai_gpu.unwrap_or(true),
                )
            };
            if args.dialogue == media::DialogueSource::Ai && model.is_none() {
                return Err("Choose an AI voice model first.".into());
            }
            let cancel = state.cancel.clone();
            let app2 = app.clone();
            let info2 = info.clone();
            let src2 = src.clone();
            let work2 = work.clone();
            let dialogue = args.dialogue;
            let preview = args.preview;
            let res = tauri::async_runtime::spawn_blocking(move || {
                let job = media::PrepareJob {
                    source: &src2,
                    info: &info2,
                    start,
                    duration: end - start,
                    dialogue,
                    ai: model.as_ref().map(|m| (&store, m, gpu)),
                    work_dir: &work2,
                    make_preview: preview,
                    vad: Some(&store),
                };
                media::prepare(&ff, &job, &cancel, &mut |stage, f| {
                    let _ = app2.emit(
                        "progress",
                        Progress {
                            task: "pm-prepare",
                            fraction: f,
                            stage: stage.to_string(),
                        },
                    );
                    !cancel.load(std::sync::atomic::Ordering::SeqCst)
                })
            })
            .await
            .map_err(|e| e.to_string())?;
            let p = match res {
                Ok(p) => p,
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&work);
                    return Err(e.to_string());
                }
            };
            let _ = std::fs::write(
                work.join("prepared.json"),
                serde_json::to_vec(&p).unwrap_or_default(),
            );
            p
        }
    };
    prune_work(&state.work_root, &work);
    let session = PmSession {
        source: src,
        info,
        start,
        end,
        prepared,
    };
    let view = view_of(&session);
    *state.pm.lock().unwrap() = Some(session);
    Ok(view)
}

#[tauri::command]
pub fn pm_read_text(path: String) -> Result<text::ParsedText, String> {
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    if bytes.len() > 5_000_000 {
        return Err("That file is too big to be a script or subtitles.".into());
    }
    // UTF-8, or UTF-16 with a byte-order mark (common for subtitles from Windows tools).
    let content = if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| {
                if le {
                    u16::from_le_bytes(c)
                } else {
                    u16::from_be_bytes(c)
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let name = Path::new(&path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parsed = text::parse_any(&name, &content);
    if parsed.cues.is_empty() {
        return Err("No dialogue found in that file. Supported: .srt, .vtt, .ass, a script with NAME: lines or screenplay layout, or a list of start times.".into());
    }
    Ok(parsed)
}

#[derive(Serialize)]
pub struct BuiltLines {
    lines: Vec<lines::PackLine>,
    report: packmaker::PlaceReport,
}

#[tauri::command]
pub fn pm_build_lines(
    state: State<AppState>,
    parsed: Option<text::ParsedText>,
    offset: Option<f64>,
) -> Result<BuiltLines, String> {
    let guard = state.pm.lock().unwrap();
    let s = guard.as_ref().ok_or("Prepare a clip first.")?;
    let (lines, report) = packmaker::build_lines(
        parsed.as_ref(),
        &s.prepared.speech,
        s.start,
        &lines::CutSettings::default(),
        offset,
    );
    Ok(BuiltLines { lines, report })
}

/// Re-checks flags after the user edits lines (sorted, renumbered).
#[tauri::command]
pub fn pm_check_lines(mut lines: Vec<lines::PackLine>) -> Vec<lines::PackLine> {
    lines.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for (i, l) in lines.iter_mut().enumerate() {
        l.id = i as u32 + 1;
    }
    lines::refresh_flags(&mut lines, &lines::CutSettings::default());
    lines
}

/// 16-bit PCM WAV bytes.
fn wav16(rate: u32, channels: u16, samples: &[f32]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&channels.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
    b.extend_from_slice(&(channels * 2).to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    b
}

/// A short piece of audio as a WAV data URL, to listen to a line.
/// `which`: "dialogue" (the clean line), "backing", or "mix" (the original scene).
#[tauri::command]
pub async fn pm_audio(
    state: State<'_, AppState>,
    start: f64,
    end: f64,
    which: String,
) -> Result<String, String> {
    let ff = state.ff()?;
    let (file, offset, filter, channels) = {
        let guard = state.pm.lock().unwrap();
        let s = guard.as_ref().ok_or("Prepare a clip first.")?;
        match which.as_str() {
            "dialogue" => (s.prepared.dialogue_wav.clone(), 0.0, "anull", 1u32),
            "backing" => (
                s.prepared
                    .backing_wav
                    .clone()
                    .ok_or("This clip has no backing track.")?,
                0.0,
                "anull",
                2,
            ),
            _ => (s.source.clone(), s.start, "anull", 2),
        }
    };
    let dur = (end - start).clamp(0.05, 30.0);
    tauri::async_runtime::spawn_blocking(move || {
        let x = separate::decode(
            &ff,
            &file,
            48_000,
            filter,
            channels,
            Some(offset + start.max(0.0)),
            Some(dur),
        )
        .map_err(|e| e.to_string())?;
        Ok(format!(
            "data:audio/wav;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(wav16(48_000, channels as u16, &x))
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A frame of the source at clip time `at`, for the editor's film strip.
#[tauri::command]
pub async fn pm_frame(state: State<'_, AppState>, at: f64) -> Result<String, String> {
    let (src, start) = {
        let guard = state.pm.lock().unwrap();
        let s = guard.as_ref().ok_or("Prepare a clip first.")?;
        (s.source.to_string_lossy().into_owned(), s.start)
    };
    super::thumbnail_at(&state, src, start + at.max(0.0), 160).await
}

#[derive(Deserialize)]
pub struct ExportArgs {
    lines: Vec<lines::PackLine>,
    title: String,
    height: u32,
    normalize: bool,
    /// Folder to create the pack in; `None` = the game's `packs_voice` folder.
    out_parent: Option<String>,
}

#[tauri::command]
pub async fn pm_export(
    app: AppHandle,
    state: State<'_, AppState>,
    args: ExportArgs,
) -> Result<media::ExportResult, String> {
    let _guard = claim(&state)?;
    let ff = state.ff()?;
    let out_parent = match &args.out_parent {
        Some(p) => PathBuf::from(p),
        None => {
            let root = state.game_root()?;
            let packs = root.join("packs_voice");
            if !packs.is_dir() {
                return Err("The game's packs_voice folder wasn't found. Check the game folder in Settings.".into());
            }
            packs
        }
    };
    let (source, info, start, end, prepared) = {
        let guard = state.pm.lock().unwrap();
        let s = guard.as_ref().ok_or("Prepare a clip first.")?;
        (
            s.source.clone(),
            s.info.clone(),
            s.start,
            s.end,
            s.prepared.clone(),
        )
    };
    let cancel = state.cancel.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let options = media::ExportOptions {
            title: args.title,
            height: args.height,
            normalize: args.normalize,
        };
        let job = media::ExportJob {
            source: &source,
            info: &info,
            start,
            duration: end - start,
            prepared: &prepared,
            lines: &args.lines,
            out_parent: &out_parent,
            options: &options,
        };
        media::export(&ff, &job, &cancel, &mut |stage, f| {
            let _ = app.emit(
                "progress",
                Progress {
                    task: "pm-export",
                    fraction: f,
                    stage: stage.to_string(),
                },
            );
        })
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn pm_save_project(path: String, project: packmaker::Project) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(&project).map_err(|e| e.to_string())?;
    let tmp = PathBuf::from(format!("{path}.part"));
    std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn pm_load_project(path: String) -> Result<packmaker::Project, String> {
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    let p: packmaker::Project = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Not a Choicer Splicer pack project: {e}"))?;
    if p.version > packmaker::Project::VERSION {
        return Err("This project was saved by a newer Choicer Splicer.".into());
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header() {
        let b = wav16(48_000, 2, &[0.0, 1.0, -1.0, 0.5]);
        assert_eq!(&b[0..4], b"RIFF");
        assert_eq!(b.len(), 44 + 8);
        assert_eq!(i16::from_le_bytes([b[46], b[47]]), 32767);
    }
}
