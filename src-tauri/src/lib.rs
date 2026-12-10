//! Tauri shell for Choicer Splicer. All real work lives in `splicer-core`.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use splicer_core::{align, ffmpeg, game, models, render, run, separate};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

mod packmaker;

// ---------- Settings (portable-aware) ----------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    ffmpeg_path: Option<String>,
    game_root: Option<String>,
    output_dir: Option<String>,
    /// AI voice removal: chosen model and whether to try the graphics card.
    ai_model: Option<String>,
    ai_gpu: Option<bool>,
}

struct AppState {
    settings: Mutex<Settings>,
    settings_file: PathBuf,
    portable: bool,
    ffmpeg: Mutex<Option<ffmpeg::FfmpegInfo>>,
    cancel: Arc<AtomicBool>,
    busy: AtomicBool,
    store: models::Store,
    /// Pack maker: the clip being edited, and where its stems are cached.
    pm: Mutex<Option<packmaker::PmSession>>,
    work_root: PathBuf,
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

/// Portable mode: a file named `portable` or `portable.txt` beside the exe keeps all
/// settings in a `data` folder next to it instead of `%APPDATA%`.
fn portable_marker() -> bool {
    let d = exe_dir();
    d.join("portable").exists() || d.join("portable.txt").exists()
}

impl AppState {
    fn save(&self) {
        let s = self.settings.lock().unwrap().clone();
        if let Some(dir) = self.settings_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(
            &self.settings_file,
            serde_json::to_vec_pretty(&s).unwrap_or_default(),
        );
    }

    fn ff(&self) -> Result<ffmpeg::FfmpegInfo, String> {
        self.ffmpeg
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "ffmpeg isn't set up yet.".to_string())
    }

    fn game_root(&self) -> Result<PathBuf, String> {
        self.settings
            .lock()
            .unwrap()
            .game_root
            .clone()
            .map(PathBuf::from)
            .ok_or_else(|| "Choose The Choicer Voicer's game folder first.".to_string())
    }

    fn output_dir(&self) -> PathBuf {
        self.settings
            .lock()
            .unwrap()
            .output_dir
            .clone()
            .map(PathBuf::from)
            .unwrap_or_else(default_output_dir)
    }
}

fn default_output_dir() -> PathBuf {
    let base = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_default();
    base.join("Videos").join("Choicer Splicer")
}

// ---------- DTOs ----------

#[derive(Serialize)]
struct Status {
    ffmpeg: Option<ffmpeg::FfmpegInfo>,
    game_root: Option<String>,
    game_root_valid: bool,
    output_dir: String,
    portable: bool,
    windows: bool,
    version: &'static str,
}

#[derive(Serialize, Clone)]
struct Progress {
    task: &'static str,
    fraction: f64,
    stage: String,
}

#[derive(Deserialize)]
struct RenderArgs {
    session_id: String,
    source_kind: render::SourceKind,
    source_path: Option<String>,
    offset: Option<f64>,
    ratio: Option<f64>,
    preset: render::Preset,
    backing: render::BackingChoice,
    output_path: String,
    max_height: Option<u32>,
    hw_encoder: Option<String>,
    dub_gain_db: Option<f64>,
    backing_gain_db: Option<f64>,
    duck_db: Option<f64>,
    custom_backing_path: Option<String>,
    ai_model: Option<String>,
    ai_gpu: Option<bool>,
}

#[derive(Serialize)]
struct AiStatus {
    models: Vec<models::ModelStatus>,
    /// The optional speech detector for the pack maker.
    vad: models::ModelStatus,
    runtime_installed: bool,
    selected: String,
    gpu: bool,
    cache_mb: f64,
    folder: String,
}

#[derive(Serialize)]
struct RenderResult {
    output: String,
    warnings: Vec<String>,
    seconds: f64,
}

// ---------- Helpers ----------

fn status_of(state: &AppState) -> Status {
    let s = state.settings.lock().unwrap().clone();
    Status {
        ffmpeg: state.ffmpeg.lock().unwrap().clone(),
        game_root_valid: s
            .game_root
            .as_deref()
            .is_some_and(|p| game::is_game_root(Path::new(p))),
        game_root: s.game_root,
        output_dir: state.output_dir().to_string_lossy().into_owned(),
        portable: state.portable,
        windows: cfg!(windows),
        version: env!("CARGO_PKG_VERSION"),
    }
}

fn load_session(state: &AppState, id: &str) -> Result<game::Session, String> {
    let root = state.game_root()?;
    let dir = id
        .split('/')
        .fold(root.join("recordings").join("dub_recordings"), |acc, p| {
            acc.join(p)
        });
    if !dir.is_dir() {
        return Err("That recording no longer exists.".into());
    }
    Ok(game::load_session(&root, &dir))
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if r#"<>:"/\|?*"#.contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .trim_end_matches('.')
        .to_string()
}

fn temp_file(stem: &str, ext: &str) -> PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "choicer-splicer-{stem}-{}-{n}.{ext}",
        std::process::id()
    ))
}

struct BusyGuard<'a>(&'a AtomicBool);
impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn claim(state: &AppState) -> Result<BusyGuard<'_>, String> {
    if state.busy.swap(true, Ordering::SeqCst) {
        return Err("Something is already running. Wait for it or press Cancel.".into());
    }
    state.cancel.store(false, Ordering::SeqCst);
    Ok(BusyGuard(&state.busy))
}

// ---------- Commands ----------

#[tauri::command]
fn get_status(state: State<AppState>) -> Status {
    status_of(&state)
}

#[tauri::command]
fn set_ffmpeg_path(state: State<AppState>, path: Option<String>) -> Result<Status, String> {
    let found = match &path {
        Some(p) => {
            let pb = PathBuf::from(p);
            let cand = if pb.is_dir() {
                ffmpeg::candidates(Some(&pb))
                    .into_iter()
                    .take(2)
                    .find(|c| c.is_file())
            } else {
                Some(pb)
            };
            let info = cand.and_then(|c| ffmpeg::inspect(&c)).ok_or(
                "That didn't run as ffmpeg. Pick ffmpeg.exe from an ffmpeg build's bin folder.",
            )?;
            Some(info)
        }
        None => ffmpeg::locate(None),
    };
    state.settings.lock().unwrap().ffmpeg_path = path;
    *state.ffmpeg.lock().unwrap() = found;
    state.save();
    Ok(status_of(&state))
}

#[tauri::command]
fn set_game_root(state: State<AppState>, path: String) -> Result<Status, String> {
    let root = game::normalise_game_root(Path::new(&path));
    if !game::is_game_root(&root) {
        return Err("That folder doesn't look like The Choicer Voicer's game folder (it should contain 'recordings' or 'packs_voice').".into());
    }
    state.settings.lock().unwrap().game_root = Some(root.to_string_lossy().into_owned());
    state.save();
    Ok(status_of(&state))
}

#[tauri::command]
fn set_output_dir(state: State<AppState>, path: String) -> Result<Status, String> {
    if let Ok(root) = state.game_root() {
        if game::is_inside(Path::new(&path), &root) {
            return Err("Outputs can't go inside the game's folder. Choose somewhere else.".into());
        }
    }
    state.settings.lock().unwrap().output_dir = Some(path);
    state.save();
    Ok(status_of(&state))
}

#[tauri::command]
async fn list_sessions(state: State<'_, AppState>) -> Result<Vec<game::Session>, String> {
    let root = state.game_root()?;
    tauri::async_runtime::spawn_blocking(move || game::scan_sessions(&root))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn probe_media(
    state: State<'_, AppState>,
    path: String,
) -> Result<ffmpeg::MediaInfo, String> {
    let ff = state.ff()?;
    tauri::async_runtime::spawn_blocking(move || ffmpeg::probe(&ff, Path::new(&path)))
        .await
        .map_err(|e| e.to_string())
}

/// A JPEG thumbnail of a video as a data URL (never written next to the source).
#[tauri::command]
async fn thumbnail(
    state: State<'_, AppState>,
    path: String,
    at: Option<f64>,
) -> Result<String, String> {
    thumbnail_at(&state, path, at.unwrap_or(3.0), 480).await
}

async fn thumbnail_at(
    state: &AppState,
    path: String,
    at: f64,
    width: u32,
) -> Result<String, String> {
    let ff = state.ff()?;
    tauri::async_runtime::spawn_blocking(move || {
        let out = temp_file("thumb", "jpg");
        let status = ffmpeg::command(&ff.ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-ss"])
            .arg(format!("{at:.3}"))
            .arg("-i")
            .arg(&path)
            .args(["-frames:v", "1", "-vf"])
            .arg(format!("scale={width}:-2"))
            .args(["-q:v", "4"])
            .arg(&out)
            .stdin(std::process::Stdio::null())
            .status()
            .map_err(|e| e.to_string())?;
        let bytes =
            std::fs::read(&out).map_err(|_| format!("couldn't make a thumbnail ({status})"))?;
        let _ = std::fs::remove_file(&out);
        Ok(format!(
            "data:image/jpeg;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn find_scene(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    source_path: String,
    hint: Option<f64>,
) -> Result<align::SceneMatch, String> {
    let _guard = claim(&state)?;
    let ff = state.ff()?;
    let session = load_session(&state, &session_id)?;
    let pack = session
        .pack
        .ok_or("This recording's voice pack is missing.")?;
    if pack.video.is_none() {
        return Err("This recording's voice pack has no dub_video.".into());
    }
    let cancel = state.cancel.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let video_duration = pack
            .video
            .as_ref()
            .and_then(|v| ffmpeg::probe(&ff, v).duration);
        let reference = align::Reference::from_pack(&pack, video_duration);
        let src = PathBuf::from(&source_path);
        let info = ffmpeg::probe(&ff, &src);
        let progress = |f: f64, stage: &str| {
            let _ = app.emit(
                "progress",
                Progress {
                    task: "find",
                    fraction: f,
                    stage: stage.to_string(),
                },
            );
        };
        align::find_scene(
            &ff,
            &reference,
            &src,
            &align::FindOptions {
                hint,
                hint_window: 300.0,
                source_duration: info.duration,
                cancel: &cancel,
                progress: &progress,
            },
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn start_render(
    app: AppHandle,
    state: State<'_, AppState>,
    args: RenderArgs,
) -> Result<RenderResult, String> {
    let _guard = claim(&state)?;
    let ff = state.ff()?;
    let root = state.game_root()?;
    let session = load_session(&state, &args.session_id)?;
    let pack = session
        .pack
        .clone()
        .ok_or("This recording's voice pack is missing.")?;
    let video = pack
        .video
        .clone()
        .ok_or("The voice pack has no dub_video.")?;
    let cancel = state.cancel.clone();
    let store = state.store.clone();
    if args.backing.is_ai() {
        let mut st = state.settings.lock().unwrap();
        st.ai_model = args.ai_model.clone();
        st.ai_gpu = args.ai_gpu;
    }
    state.save();
    let output = PathBuf::from(&args.output_path);
    if let Some(dir) = output.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("Couldn't create the output folder: {e}"))?;
    }
    tauri::async_runtime::spawn_blocking(move || {
        let started = std::time::Instant::now();
        let pack_info = ffmpeg::probe(&ff, &video);
        let source = args.source_path.as_ref().map(PathBuf::from);
        let source_info = match &source {
            Some(p) if args.source_kind != render::SourceKind::PackVideo => ffmpeg::probe(&ff, p),
            _ => pack_info.clone(),
        };
        let custom_backing = match (&args.backing, &args.custom_backing_path) {
            (render::BackingChoice::Custom, Some(p)) if !p.is_empty() => {
                let path = PathBuf::from(p);
                let info = ffmpeg::probe(&ff, &path);
                let progress = |f: f64, _: &str| {
                    let _ = app.emit(
                        "progress",
                        Progress {
                            task: "render",
                            fraction: f,
                            stage: "Lining up your background".into(),
                        },
                    );
                };
                let reference = align::Reference::from_pack(&pack, pack_info.duration);
                let m = align::find_scene(
                    &ff,
                    &reference,
                    &path,
                    &align::FindOptions {
                        hint: None,
                        hint_window: 300.0,
                        source_duration: info.duration,
                        cancel: &cancel,
                        progress: &progress,
                    },
                )
                .map_err(|e| format!("Couldn't line up your background file: {e}"))?;
                Some(render::CustomBacking {
                    path,
                    alignment: render::Alignment {
                        offset: m.offset,
                        ratio: m.ratio,
                    },
                })
            }
            _ => None,
        };
        let req = render::RenderRequest {
            lines: session.lines,
            pack_video: video,
            pack_duration: pack_info
                .duration
                .ok_or("Couldn't read the pack video's length.")?,
            pack_backing: pack.backing,
            source_kind: args.source_kind,
            source,
            source_info,
            alignment: render::Alignment {
                offset: args.offset.unwrap_or(0.0),
                ratio: args.ratio.unwrap_or(1.0),
            },
            preset: args.preset,
            backing: args.backing,
            output,
            max_height: args.max_height,
            hw_encoder: args.hw_encoder.filter(|s| !s.is_empty()),
            dub_gain_db: args.dub_gain_db.unwrap_or(0.0),
            backing_gain_db: args.backing_gain_db.unwrap_or(0.0),
            duck_db: args
                .duck_db
                .unwrap_or(render::DEFAULT_DUCK_DB)
                .clamp(0.0, 40.0),
            custom_backing,
            ai_backing: None,
        };
        let mut req = req;
        if req.backing.is_ai() {
            let model_id = args
                .ai_model
                .clone()
                .unwrap_or_else(|| models::DEFAULT_MODEL.into());
            let model = store
                .model(&model_id)
                .ok_or_else(|| format!("Unknown AI model {model_id}."))?;
            let (source, start, duration) = render::ai_span(&req).map_err(|e| e.to_string())?;
            let job = separate::SepJob {
                source,
                start,
                duration,
                channels: req.source_info.audio_channels.unwrap_or(2),
                mode: if req.backing == render::BackingChoice::AiCentre {
                    separate::SepMode::Centre
                } else {
                    separate::SepMode::Mid
                },
            };
            let mut progress = |stage: &str, f: f64| {
                let _ = app.emit(
                    "progress",
                    Progress {
                        task: "render",
                        fraction: f,
                        stage: stage.to_string(),
                    },
                );
                !cancel.load(Ordering::SeqCst)
            };
            let bg = separate::make_background(
                &ff,
                &store,
                &model,
                args.ai_gpu.unwrap_or(true),
                &job,
                &mut progress,
            )
            .map_err(|e| match e {
                separate::SepError::Cancelled => "cancelled".to_string(),
                e => format!("Couldn't remove the voices: {e}"),
            })?;
            req.ai_backing = Some(bg);
        }
        let script = temp_file("graph", "txt");
        let plan =
            render::build_plan(&req, &ff, &script, Some(&root)).map_err(|e| e.to_string())?;
        let progress = |f: f64| {
            let _ = app.emit(
                "progress",
                Progress {
                    task: "render",
                    fraction: f,
                    stage: "Rendering".into(),
                },
            );
        };
        run::execute(&ff, &plan, &script, &cancel, &progress).map_err(|e| e.to_string())?;
        Ok(RenderResult {
            output: req.output.to_string_lossy().into_owned(),
            warnings: plan.warnings,
            seconds: started.elapsed().as_secs_f64(),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

fn ai_status_of(state: &AppState) -> AiStatus {
    let s = state.settings.lock().unwrap().clone();
    AiStatus {
        models: state.store.status(),
        vad: state.store.vad_status(),
        runtime_installed: state.store.runtime_path().is_some(),
        selected: s
            .ai_model
            .filter(|m| models::catalogue().iter().any(|c| &c.id == m))
            .unwrap_or_else(|| models::DEFAULT_MODEL.into()),
        gpu: s.ai_gpu.unwrap_or(true),
        cache_mb: state.store.cache_size() as f64 / 1e6,
        folder: state.store.root.to_string_lossy().into_owned(),
    }
}

#[tauri::command]
fn ai_status(state: State<AppState>) -> AiStatus {
    ai_status_of(&state)
}

#[tauri::command]
fn ai_select(state: State<AppState>, model: String, gpu: bool) -> AiStatus {
    {
        let mut s = state.settings.lock().unwrap();
        s.ai_model = Some(model);
        s.ai_gpu = Some(gpu);
    }
    state.save();
    ai_status_of(&state)
}

#[tauri::command]
async fn ai_download(
    app: AppHandle,
    state: State<'_, AppState>,
    model: String,
) -> Result<AiStatus, String> {
    let _guard = claim(&state)?;
    let store = state.store.clone();
    let cancel = state.cancel.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store.download(&model, &mut |label, done, total| {
            let _ = app.emit(
                "progress",
                Progress {
                    task: "ai-download",
                    fraction: if total > 0 {
                        done as f64 / total as f64
                    } else {
                        0.0
                    },
                    stage: format!(
                        "{label} ({:.0} of {:.0} MB)",
                        done as f64 / 1e6,
                        total as f64 / 1e6
                    ),
                },
            );
            !cancel.load(Ordering::SeqCst)
        })
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| match e {
        models::DownloadError::Cancelled => "cancelled".to_string(),
        e => e.to_string(),
    })?;
    Ok(ai_status_of(&state))
}

#[tauri::command]
fn ai_remove(state: State<AppState>, model: String) -> Result<AiStatus, String> {
    if state.busy.load(Ordering::SeqCst) {
        return Err("Wait for the current job to finish first.".into());
    }
    state.store.remove(&model).map_err(|e| e.to_string())?;
    Ok(ai_status_of(&state))
}

#[tauri::command]
fn ai_clear_cache(state: State<AppState>) -> Result<AiStatus, String> {
    if state.busy.load(Ordering::SeqCst) {
        return Err("Wait for the current job to finish first.".into());
    }
    state.store.clear_cache().map_err(|e| e.to_string())?;
    Ok(ai_status_of(&state))
}

#[tauri::command]
fn cancel(state: State<AppState>) {
    state.cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
fn suggest_output(
    state: State<AppState>,
    session_id: String,
    preset: render::Preset,
    suffix: Option<String>,
) -> Result<String, String> {
    let s = load_session(&state, &session_id)?;
    let when = s.recorded_at.unwrap_or_default().replace(':', "-");
    let mut name = sanitize(&format!("{} - {}", s.title, when));
    if let Some(x) = suffix.filter(|x| !x.is_empty()) {
        name.push_str(&format!(" ({})", sanitize(&x)));
    }
    let dir = state.output_dir();
    let mut path = dir.join(format!("{name}.{}", preset.extension()));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{name} ({n}).{}", preset.extension()));
        n += 1;
    }
    Ok(path.to_string_lossy().into_owned())
}

/// Installs ffmpeg with winget (Windows only). The UI asks the user first.
#[tauri::command]
async fn install_ffmpeg(state: State<'_, AppState>) -> Result<Status, String> {
    if !cfg!(windows) {
        return Err("Automatic install is only available on Windows. Install ffmpeg with your package manager.".into());
    }
    let _guard = claim(&state)?;
    let out = tauri::async_runtime::spawn_blocking(|| {
        ffmpeg::command(Path::new("winget"))
            .args(ffmpeg::WINGET_INSTALL_ARGS)
            .stdin(std::process::Stdio::null())
            .output()
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|_| "winget isn't available on this PC. Use 'Browse for ffmpeg.exe' instead, or install it from gyan.dev.".to_string())?;
    let found = ffmpeg::locate(None);
    if found.is_none() {
        let msg = String::from_utf8_lossy(&out.stdout);
        let last = msg
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim();
        return Err(format!(
            "winget finished but ffmpeg still wasn't found. {last}"
        ));
    }
    *state.ffmpeg.lock().unwrap() = found;
    Ok(status_of(&state))
}

#[tauri::command]
fn open_path(app: AppHandle, path: String) -> Result<(), String> {
    app.opener()
        .open_path(path, None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn reveal_path(app: AppHandle, path: String) -> Result<(), String> {
    app.opener()
        .reveal_item_in_dir(path)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn open_url(app: AppHandle, url: String) -> Result<(), String> {
    const ALLOWED: &[&str] = &[
        "https://www.gyan.dev/ffmpeg/builds/",
        "https://github.com/AnotherAsian123/ChoicerSplicer",
    ];
    if !ALLOWED.iter().any(|a| url.starts_with(a)) {
        return Err("link not allowed".into());
    }
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| e.to_string())
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let portable = portable_marker();
            let dir = if portable {
                exe_dir().join("data")
            } else {
                app.path()
                    .app_config_dir()
                    .unwrap_or_else(|_| exe_dir().join("data"))
            };
            let settings_file = dir.join("settings.json");
            let mut settings: Settings = std::fs::read(&settings_file)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            if settings
                .game_root
                .as_deref()
                .is_none_or(|p| !game::is_game_root(Path::new(p)))
            {
                if let Some(g) = game::detect_game_root() {
                    settings.game_root = Some(g.to_string_lossy().into_owned());
                }
            }
            let ff = ffmpeg::locate(settings.ffmpeg_path.as_deref().map(Path::new));
            // AI models: beside the app in portable mode, else in the local (not roaming)
            // app-data folder since they're large.
            let store = if portable {
                models::Store::new(exe_dir().join("data").join("ai"))
            } else {
                app.path()
                    .app_local_data_dir()
                    .map(|d| models::Store::new(d.join("ai")))
                    .unwrap_or_else(|_| models::Store::default_location())
            };
            // Pack maker scratch space (stems, previews): next to the AI models.
            let work_root = store
                .root
                .parent()
                .map(|p| p.join("pack-work"))
                .unwrap_or_else(|| std::env::temp_dir().join("choicer-splicer-pack-work"));
            app.manage(AppState {
                settings: Mutex::new(settings),
                settings_file,
                portable,
                ffmpeg: Mutex::new(ff),
                cancel: Arc::new(AtomicBool::new(false)),
                busy: AtomicBool::new(false),
                store,
                pm: Mutex::new(None),
                work_root,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_status,
            set_ffmpeg_path,
            set_game_root,
            set_output_dir,
            list_sessions,
            probe_media,
            thumbnail,
            find_scene,
            start_render,
            packmaker::pm_prepare,
            packmaker::pm_read_text,
            packmaker::pm_build_lines,
            packmaker::pm_check_lines,
            packmaker::pm_audio,
            packmaker::pm_frame,
            packmaker::pm_export,
            packmaker::pm_save_project,
            packmaker::pm_load_project,
            cancel,
            suggest_output,
            install_ffmpeg,
            open_path,
            reveal_path,
            open_url,
            ai_status,
            ai_select,
            ai_download,
            ai_remove,
            ai_clear_cache
        ])
        .run(tauri::generate_context!())
        .expect("error while running Choicer Splicer");
}
