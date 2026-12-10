//! Command-line front end, handy for testing and scripting.
//!
//! ```text
//! splicer-cli sessions [GAME_DIR]
//! splicer-cli find  <SESSION_DIR> <FILM_OR_CLIP> [--hint SECONDS] [--game GAME_DIR]
//! splicer-cli render <SESSION_DIR> <OUTPUT> [--preset archive|lossless|youtube]
//!                    [--film FILE | --clip FILE] [--hint SECONDS] [--game GAME_DIR] [--ffmpeg PATH]
//!                    [--backing auto|pack|nocentre|source|custom|ai|aicentre|none]
//!                    [--model tiger-dnr|bandit-v2] [--cpu]
//! splicer-cli models [download ID | remove ID]
//! splicer-cli vad <INPUT> [--probs]
//! splicer-cli separate <INPUT> <OUTPUT.wav> [--model ID] [--centre] [--start S] [--length S] [--cpu]
//! splicer-cli pack <MOVIE> <OUT_DIR> [--start S] [--end S] [--text SUBS_OR_SCRIPT]
//!                  [--dialogue centre|ai|mix] [--title T] [--height 1080|720] [--normalize]
//!                  [--lines-only] [--model ID] [--cpu] [--vad silero|level]
//!                  [--sync-offset S] [--dump-speech FILE]
//! ```
//!
//! The AI models live in `%LOCALAPPDATA%\ChoicerSplicer\ai` (override with `--models DIR`);
//! `ORT_DYLIB_PATH` points at an ONNX Runtime library instead of the downloaded one.

use splicer_core::{align, ffmpeg, game, models, packmaker, render, run, separate};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn game_root_for(session_dir: &Path, explicit: Option<String>) -> PathBuf {
    if let Some(g) = explicit {
        return game::normalise_game_root(Path::new(&g));
    }
    // <game>/recordings/dub_recordings/<pack...>/<session>
    session_dir
        .ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == "recordings"))
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .or_else(game::detect_game_root)
        .expect("couldn't work out the game folder; pass --game")
}

fn store(args: &[String]) -> models::Store {
    arg(args, "--models")
        .map(models::Store::new)
        .unwrap_or_else(models::Store::default_location)
}

fn model_of(args: &[String], store: &models::Store) -> models::ModelInfo {
    let id = arg(args, "--model").unwrap_or_else(|| models::DEFAULT_MODEL.into());
    store
        .model(&id)
        .unwrap_or_else(|| die(format!("unknown model {id}")))
}

fn sep_progress(stage: &str, f: f64) -> bool {
    eprint!("\r{stage}: {:>3.0}%   ", f * 100.0);
    true
}

fn die(msg: impl std::fmt::Display) -> ! {
    eprintln!("error: {msg}");
    std::process::exit(1)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ff = || {
        ffmpeg::locate(arg(&args, "--ffmpeg").as_deref().map(Path::new)).unwrap_or_else(|| {
            die("ffmpeg not found. Install it (winget install Gyan.FFmpeg) or pass --ffmpeg")
        })
    };
    match args.first().map(String::as_str) {
        Some("sessions") => {
            let root = args
                .get(1)
                .map(|p| game::normalise_game_root(Path::new(p)))
                .or_else(game::detect_game_root)
                .unwrap_or_else(|| die("game folder not found"));
            for s in game::scan_sessions(&root) {
                println!(
                    "{:?}  {}  {}  lines={}  timed={}",
                    s.status,
                    s.recorded_at.as_deref().unwrap_or("?"),
                    s.id,
                    s.lines.len(),
                    s.lines.iter().filter(|l| !l.timestamps.is_empty()).count()
                );
            }
        }
        Some("find") => {
            let sdir = PathBuf::from(args.get(1).unwrap_or_else(|| die("missing SESSION_DIR")));
            let src = PathBuf::from(args.get(2).unwrap_or_else(|| die("missing FILM_OR_CLIP")));
            let root = game_root_for(&sdir, arg(&args, "--game"));
            let s = game::load_session(&root, &sdir);
            let pack = s.pack.unwrap_or_else(|| die("voice pack not found"));
            let video = pack
                .video
                .clone()
                .unwrap_or_else(|| die("pack has no dub_video"));
            let f = ff();
            let info = ffmpeg::probe(&f, &src);
            let reference = align::Reference::from_pack(&pack, ffmpeg::probe(&f, &video).duration);
            let cancel = AtomicBool::new(false);
            let progress = |p: f64, stage: &str| eprint!("\r{stage}: {:>3.0}%   ", p * 100.0);
            let m = align::find_scene(
                &f,
                &reference,
                &src,
                &align::FindOptions {
                    hint: arg(&args, "--hint").and_then(|h| h.parse().ok()),
                    hint_window: 300.0,
                    source_duration: info.duration,
                    cancel: &cancel,
                    progress: &progress,
                },
            )
            .unwrap_or_else(|e| die(e));
            eprintln!();
            println!("Start  {}", align::timecode(m.start));
            println!("End    {}", align::timecode(m.end));
            println!(
                "Offset {:.4}s  ratio {:.6}  confidence {:.0}%  margin {:.1}",
                m.offset,
                m.ratio,
                m.confidence * 100.0,
                m.margin
            );
            for w in m.warnings {
                println!("note: {w}");
            }
        }
        Some("models") => {
            let st = store(&args);
            match (args.get(1).map(String::as_str), args.get(2)) {
                (Some("download"), Some(id)) => {
                    st.download(id, &mut |label, d, t| {
                        eprint!(
                            "\r{label}: {:.1} / {:.1} MB   ",
                            d as f64 / 1e6,
                            t as f64 / 1e6
                        );
                        true
                    })
                    .unwrap_or_else(|e| die(e));
                    eprintln!("\nDone.");
                }
                (Some("remove"), Some(id)) => st.remove(id).unwrap_or_else(|e| die(e)),
                _ => {
                    println!("Models folder: {}", st.root.display());
                    println!(
                        "Runtime: {}",
                        st.runtime_path()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "not downloaded".into())
                    );
                    for m in st.status().into_iter().chain([st.vad_status()]) {
                        println!(
                            "{:<10} {:<26} {}",
                            m.info.id,
                            m.info.name,
                            if m.installed {
                                "installed"
                            } else {
                                "not downloaded"
                            }
                        );
                    }
                }
            }
        }
        Some("vad") => {
            // Speech probabilities from Silero, one per 32 ms frame (mono mix of the input).
            use packmaker::silero;
            let input = PathBuf::from(args.get(1).unwrap_or_else(|| die("missing INPUT")));
            let f = ff();
            let st = store(&args);
            let samples = separate::decode(&f, &input, silero::RATE, "anull", 1, None, None)
                .unwrap_or_else(|e| die(e));
            let t = std::time::Instant::now();
            let mut vad = silero::Vad::load(&st, &models::vad_model()).unwrap_or_else(|e| die(e));
            let probs = vad
                .probabilities(&samples, &AtomicBool::new(false))
                .unwrap_or_else(|e| die(e));
            eprintln!(
                "{} frames in {:.2} s",
                probs.len(),
                t.elapsed().as_secs_f64()
            );
            if args.iter().any(|a| a == "--probs") {
                for p in &probs {
                    println!("{p:.6}");
                }
            } else {
                let mut map =
                    packmaker::speech::detect(&samples, silero::RATE, &Default::default());
                packmaker::speech::apply_probabilities(
                    &mut map,
                    &probs,
                    silero::FRAME_SECS,
                    0.5,
                    &Default::default(),
                );
                for (a, b) in &map.regions {
                    println!("{a:.3}\t{b:.3}");
                }
            }
        }
        Some("separate") => {
            let input = PathBuf::from(args.get(1).unwrap_or_else(|| die("missing INPUT")));
            let out = PathBuf::from(args.get(2).unwrap_or_else(|| die("missing OUTPUT.wav")));
            let f = ff();
            let st = store(&args);
            let model = model_of(&args, &st);
            let info = ffmpeg::probe(&f, &input);
            let job = separate::SepJob {
                source: input,
                start: arg(&args, "--start").and_then(|v| v.parse().ok()),
                duration: arg(&args, "--length").and_then(|v| v.parse().ok()),
                channels: info.audio_channels.unwrap_or(2),
                mode: if args.iter().any(|a| a == "--centre") {
                    separate::SepMode::Centre
                } else {
                    separate::SepMode::Mid
                },
            };
            let t = std::time::Instant::now();
            let bg = separate::make_background(
                &f,
                &st,
                &model,
                !args.iter().any(|a| a == "--cpu"),
                &job,
                &mut sep_progress,
            )
            .unwrap_or_else(|e| die(e));
            std::fs::copy(&bg, &out).unwrap_or_else(|e| die(e));
            eprintln!(
                "\nWrote {} in {:.1}s",
                out.display(),
                t.elapsed().as_secs_f64()
            );
        }
        Some("render") => {
            let sdir = PathBuf::from(args.get(1).unwrap_or_else(|| die("missing SESSION_DIR")));
            let out = PathBuf::from(args.get(2).unwrap_or_else(|| die("missing OUTPUT")));
            let root = game_root_for(&sdir, arg(&args, "--game"));
            let s = game::load_session(&root, &sdir);
            let pack = s.pack.unwrap_or_else(|| die("voice pack not found"));
            let video = pack
                .video
                .clone()
                .unwrap_or_else(|| die("pack has no dub_video"));
            let f = ff();
            let preset = match arg(&args, "--preset").as_deref() {
                None | Some("archive") => render::Preset::Archive,
                Some("lossless") => render::Preset::Lossless,
                Some("youtube") => render::Preset::Youtube,
                Some(p) => die(format!("unknown preset {p}")),
            };
            let (kind, source) = if let Some(p) = arg(&args, "--film") {
                (render::SourceKind::Film, Some(PathBuf::from(p)))
            } else if let Some(p) = arg(&args, "--clip") {
                (render::SourceKind::PreCutClip, Some(PathBuf::from(p)))
            } else {
                (render::SourceKind::PackVideo, None)
            };
            let pack_info = ffmpeg::probe(&f, &video);
            let reference = align::Reference::from_pack(&pack, pack_info.duration);
            let source_info = source
                .as_deref()
                .map(|p| ffmpeg::probe(&f, p))
                .unwrap_or_else(|| pack_info.clone());
            let alignment = if let Some(src) = &source {
                let cancel = AtomicBool::new(false);
                let progress = |p: f64, stage: &str| eprint!("\r{stage}: {:>3.0}%   ", p * 100.0);
                let m = align::find_scene(
                    &f,
                    &reference,
                    src,
                    &align::FindOptions {
                        hint: arg(&args, "--hint").and_then(|h| h.parse().ok()),
                        hint_window: 300.0,
                        source_duration: source_info.duration,
                        cancel: &cancel,
                        progress: &progress,
                    },
                )
                .unwrap_or_else(|e| die(e));
                eprintln!(
                    "\nScene at {} (ratio {:.6})",
                    align::timecode(m.offset),
                    m.ratio
                );
                render::Alignment {
                    offset: m.offset,
                    ratio: m.ratio,
                }
            } else {
                render::Alignment::default()
            };
            let custom_backing = arg(&args, "--background").map(|p| {
                let path = PathBuf::from(p);
                let info = ffmpeg::probe(&f, &path);
                let cancel = AtomicBool::new(false);
                let progress =
                    |p: f64, _: &str| eprint!("\rLining up background: {:>3.0}%   ", p * 100.0);
                let m = align::find_scene(
                    &f,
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
                .unwrap_or_else(|e| die(format!("couldn't line up the background file: {e}")));
                eprintln!(
                    "\nBackground lined up at {} (ratio {:.6})",
                    align::timecode(m.offset),
                    m.ratio
                );
                render::CustomBacking {
                    path,
                    alignment: render::Alignment {
                        offset: m.offset,
                        ratio: m.ratio,
                    },
                }
            });
            let req = render::RenderRequest {
                lines: s.lines,
                pack_video: video,
                pack_duration: pack_info
                    .duration
                    .unwrap_or_else(|| die("couldn't read the pack video's length")),
                pack_backing: pack.backing,
                source_kind: kind,
                source,
                source_info,
                alignment,
                preset,
                backing: match arg(&args, "--backing").as_deref() {
                    None if custom_backing.is_some() => render::BackingChoice::Custom,
                    Some("custom") => render::BackingChoice::Custom,
                    None | Some("auto") => render::BackingChoice::Auto,
                    Some("pack") => render::BackingChoice::PackBacking,
                    Some("nocentre") => render::BackingChoice::SourceNoCentre,
                    Some("source") => render::BackingChoice::SourceFull,
                    Some("ai") => render::BackingChoice::AiVoices,
                    Some("aicentre") => render::BackingChoice::AiCentre,
                    Some("none") => render::BackingChoice::None,
                    Some(b) => die(format!("unknown backing {b}")),
                },
                output: out,
                max_height: arg(&args, "--max-height").and_then(|h| h.parse().ok()),
                hw_encoder: arg(&args, "--hw"),
                dub_gain_db: 0.0,
                backing_gain_db: 0.0,
                duck_db: arg(&args, "--duck")
                    .map(|d| {
                        d.parse()
                            .unwrap_or_else(|_| die("--duck takes a number of dB"))
                    })
                    .unwrap_or(render::DEFAULT_DUCK_DB),
                custom_backing,
                ai_backing: None,
            };
            let mut req = req;
            if req.backing.is_ai() {
                let st = store(&args);
                let model = model_of(&args, &st);
                let (source, start, duration) = render::ai_span(&req).unwrap_or_else(|e| die(e));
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
                let bg = separate::make_background(
                    &f,
                    &st,
                    &model,
                    !args.iter().any(|a| a == "--cpu"),
                    &job,
                    &mut sep_progress,
                )
                .unwrap_or_else(|e| die(e));
                eprintln!();
                req.ai_backing = Some(bg);
            }
            let script =
                std::env::temp_dir().join(format!("choicer-splicer-{}.txt", std::process::id()));
            let plan =
                render::build_plan(&req, &f, &script, Some(&root)).unwrap_or_else(|e| die(e));
            for w in &plan.warnings {
                eprintln!("note: {w}");
            }
            if args.iter().any(|a| a == "--print") {
                println!(
                    "ffmpeg {}\n---\n{}",
                    plan.args.join(" "),
                    plan.filter_script
                );
            }
            let cancel = AtomicBool::new(false);
            run::execute(&f, &plan, &script, &cancel, &|p| {
                eprint!("\rRendering {:>3.0}%", p * 100.0)
            })
            .unwrap_or_else(|e| die(e));
            eprintln!("\nDone.");
        }
        Some("pack") => pack_cmd(&args, &ff()),
        _ => {
            eprintln!("usage: splicer-cli sessions [GAME_DIR] | find <SESSION_DIR> <FILE> | render <SESSION_DIR> <OUTPUT> [options] | pack <MOVIE> <OUT_DIR> [options]");
            std::process::exit(2);
        }
    }
}

/// Movie clip -> dub pack, end to end.
fn pack_cmd(args: &[String], f: &ffmpeg::FfmpegInfo) {
    use packmaker::{build_lines, lines, media, text};
    let src = PathBuf::from(
        args.get(1)
            .unwrap_or_else(|| die("pack needs a movie file")),
    );
    let out = PathBuf::from(
        args.get(2)
            .unwrap_or_else(|| die("pack needs an output folder")),
    );
    let info = ffmpeg::probe(f, &src);
    let total = info
        .duration
        .unwrap_or_else(|| die("couldn't read the movie's length"));
    let num = |k: &str| {
        arg(args, k).map(|v| v.parse::<f64>().unwrap_or_else(|_| die(format!("bad {k}"))))
    };
    let start = num("--start").unwrap_or(0.0);
    let end = num("--end").unwrap_or(total).min(total);
    let channels = info.audio_channels.unwrap_or(2);
    let dialogue = match arg(args, "--dialogue").as_deref() {
        Some("centre") => media::DialogueSource::Centre,
        Some("ai") => media::DialogueSource::Ai,
        Some("mix") => media::DialogueSource::Mix,
        None if channels >= 6 => media::DialogueSource::Centre,
        None => media::DialogueSource::Ai,
        Some(o) => die(format!("unknown --dialogue {o}")),
    };
    let st = store(args);
    let model = model_of(args, &st);
    let gpu = !args.iter().any(|a| a == "--cpu");
    let work = std::env::temp_dir().join(format!("choicer-pack-{}", std::process::id()));
    let cancel = AtomicBool::new(false);
    let job = media::PrepareJob {
        source: &src,
        info: &info,
        start,
        duration: end - start,
        dialogue,
        ai: Some((&st, &model, gpu)),
        work_dir: &work,
        make_preview: false,
        vad: match arg(args, "--vad").as_deref() {
            None | Some("silero") => Some(&st),
            Some("level") => None,
            Some(o) => die(format!("unknown --vad {o}")),
        },
    };
    let prepared = media::prepare(f, &job, &cancel, &mut sep_progress).unwrap_or_else(|e| die(e));
    eprintln!();
    for w in &prepared.warnings {
        eprintln!("note: {w}");
    }
    eprintln!(
        "speech ({:?}): {} regions, threshold {:.1} dBFS, floor {:.1} dBFS",
        prepared.speech.detector,
        prepared.speech.regions.len(),
        prepared.speech.threshold_db,
        prepared.speech.floor_db
    );
    let parsed = arg(args, "--text").map(|p| {
        let content = std::fs::read_to_string(&p).unwrap_or_else(|e| die(e));
        text::parse_any(&p, &content)
    });
    let (lines, report) = build_lines(
        parsed.as_ref(),
        &prepared.speech,
        start,
        &lines::CutSettings::default(),
        num("--sync-offset"),
    );
    eprintln!("{report:?}");
    if let Some(path) = arg(args, "--dump-speech") {
        // Compact enough to paste into a message: hex bytes per 10 ms frame.
        let sp = &prepared.speech;
        let db: String = sp
            .db
            .iter()
            .map(|v| format!("{:02x}", (-v.clamp(-127.0, 0.0)).round() as u8))
            .collect();
        let pr: String = sp
            .prob
            .iter()
            .map(|p| format!("{:02x}", (p.clamp(0.0, 1.0) * 255.0).round() as u8))
            .collect();
        let cues: Vec<String> = parsed
            .iter()
            .flat_map(|p| p.cues.iter())
            .filter_map(|c| Some((c.start?, c.end?)))
            .filter(|&(a, b)| b > start - 40.0 && a < end + 40.0)
            .map(|(a, b)| format!("{:.3}-{:.3}", a - start, b - start))
            .collect();
        let text = format!(
            "neg_db_hex={db}\nprob_u8_hex={pr}\ncues_clip_secs={}\n",
            cues.join(",")
        );
        std::fs::write(&path, text).unwrap_or_else(|e| die(e));
        eprintln!("speech dump written to {path}");
    }
    for (l, key) in lines.iter().zip(packmaker::pack::line_keys(&lines)) {
        println!(
            "{key:<24} {:>8.3} {:>8.3} {:>5.2}s  {:?}  {}",
            l.start,
            l.end,
            l.len(),
            l.flags,
            l.text
        );
    }
    if args.iter().any(|a| a == "--lines-only") {
        return;
    }
    let options = media::ExportOptions {
        title: arg(args, "--title").unwrap_or_else(|| {
            src.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "My pack".into())
        }),
        height: num("--height").map(|h| h as u32).unwrap_or(1080),
        normalize: args.iter().any(|a| a == "--normalize"),
    };
    let ej = media::ExportJob {
        source: &src,
        info: &info,
        start,
        duration: end - start,
        prepared: &prepared,
        lines: &lines,
        out_parent: &out,
        options: &options,
    };
    let res = media::export(f, &ej, &cancel, &mut |stage, p| {
        eprint!("\r{stage}: {:>3.0}%   ", p * 100.0)
    })
    .unwrap_or_else(|e| die(e));
    eprintln!();
    for w in &res.warnings {
        eprintln!("note: {w}");
    }
    println!("Wrote {} lines to {}", res.lines, res.folder.display());
    let _ = std::fs::remove_dir_all(&work);
}
