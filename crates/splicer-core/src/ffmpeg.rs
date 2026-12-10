//! Locates and queries the *system* ffmpeg. Choicer Splicer never bundles ffmpeg.

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Serialize)]
pub struct FfmpegInfo {
    pub ffmpeg: PathBuf,
    pub ffprobe: Option<PathBuf>,
    pub version: String,
    /// Major version, 0 if it could not be parsed (e.g. git builds `N-12345-g...`).
    pub major: u32,
    pub has_libx264: bool,
    pub has_flac: bool,
    /// Needed to make Choicer Voicer packs (Theora video, Vorbis audio).
    pub has_libtheora: bool,
    pub has_libvorbis: bool,
    /// zscale (zimg) is needed to tone-map HDR sources.
    pub has_zscale: bool,
    /// Hardware H.264 encoders the build exposes (they may still fail without a matching GPU).
    pub hw_encoders: Vec<String>,
}

impl FfmpegInfo {
    /// ffmpeg 7.0+ reads option values from files with `-/option file`.
    /// Git builds (`major == 0`) are assumed recent.
    pub fn supports_slash_options(&self) -> bool {
        self.major == 0 || self.major >= 7
    }
}

/// Command with no console window on Windows.
pub fn command(program: &Path) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// Candidate ffmpeg paths, in priority order.
pub fn candidates(custom: Option<&Path>) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(c) = custom {
        if c.is_dir() {
            v.push(c.join(exe("ffmpeg")));
            v.push(c.join("bin").join(exe("ffmpeg")));
        } else {
            v.push(c.to_path_buf());
        }
    }
    // A copy the user dropped beside the app (portable use). We never ship one.
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        v.push(dir.join(exe("ffmpeg")));
    }
    if let Some(path) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&path) {
            v.push(d.join(exe("ffmpeg")));
        }
    }
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            // winget adds a link here, but a running app may not see the new PATH yet.
            v.push(local.join("Microsoft\\WinGet\\Links\\ffmpeg.exe"));
            let pkgs = local.join("Microsoft\\WinGet\\Packages");
            if let Ok(rd) = std::fs::read_dir(&pkgs) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().to_ascii_lowercase();
                    if n.contains("ffmpeg") {
                        if let Ok(inner) = std::fs::read_dir(e.path()) {
                            for i in inner.flatten() {
                                v.push(i.path().join("bin\\ffmpeg.exe"));
                            }
                        }
                    }
                }
            }
        }
        if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
            v.push(home.join("scoop\\shims\\ffmpeg.exe"));
        }
        v.push(PathBuf::from(r"C:\ProgramData\chocolatey\bin\ffmpeg.exe"));
        v.push(PathBuf::from(r"C:\ffmpeg\bin\ffmpeg.exe"));
    }
    v
}

/// Finds a working ffmpeg and inspects its capabilities.
pub fn locate(custom: Option<&Path>) -> Option<FfmpegInfo> {
    candidates(custom)
        .into_iter()
        .filter(|p| p.is_file())
        .find_map(|p| inspect(&p))
}

pub fn parse_version(first_line: &str) -> (String, u32) {
    // "ffmpeg version 9.1-full_build-www.gyan.dev Copyright ..."
    let ver = first_line
        .split_whitespace()
        .nth(2)
        .unwrap_or("unknown")
        .to_string();
    let major = ver
        .trim_start_matches('n')
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (ver, major)
}

pub fn inspect(path: &Path) -> Option<FfmpegInfo> {
    let out = command(path)
        .args(["-hide_banner", "-version"])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (version, major) = parse_version(text.lines().next().unwrap_or(""));
    let enc = command(path)
        .args(["-hide_banner", "-encoders"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let has = |name: &str| {
        enc.lines()
            .any(|l| l.split_whitespace().nth(1) == Some(name))
    };
    let hw_encoders = ["h264_nvenc", "h264_qsv", "h264_amf"]
        .iter()
        .filter(|n| has(n))
        .map(|s| s.to_string())
        .collect();
    let filters = command(path)
        .args(["-hide_banner", "-filters"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let has_zscale = filters
        .lines()
        .any(|l| l.split_whitespace().nth(1) == Some("zscale"));
    let probe = path.with_file_name(exe("ffprobe"));
    Some(FfmpegInfo {
        ffmpeg: path.to_path_buf(),
        ffprobe: probe.is_file().then_some(probe),
        version,
        major,
        has_libx264: has("libx264"),
        has_flac: has("flac"),
        has_libtheora: has("libtheora"),
        has_libvorbis: has("libvorbis"),
        has_zscale,
        hw_encoders,
    })
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MediaInfo {
    pub duration: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub video_codec: Option<String>,
    pub audio_channels: Option<u32>,
    pub audio_layout: Option<String>,
    pub has_audio: bool,
    /// Video transfer characteristic, e.g. `smpte2084` (HDR10) or `arib-std-b67` (HLG).
    pub color_transfer: Option<String>,
}

impl MediaInfo {
    /// HDR video needs tone-mapping before it can become 8-bit SDR Theora.
    pub fn is_hdr(&self) -> bool {
        matches!(
            self.color_transfer.as_deref(),
            Some("smpte2084") | Some("arib-std-b67")
        )
    }
}

/// Probes a media file with ffprobe (falls back to parsing `ffmpeg -i` output).
pub fn probe(info: &FfmpegInfo, file: &Path) -> MediaInfo {
    if let Some(fp) = &info.ffprobe {
        if let Ok(o) = command(fp)
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration:stream=codec_type,codec_name,width,height,avg_frame_rate,channels,channel_layout,color_transfer",
                "-of",
                "default=noprint_wrappers=0",
            ])
            .arg(file)
            .stdin(Stdio::null())
            .output()
        {
            return parse_ffprobe(&String::from_utf8_lossy(&o.stdout));
        }
    }
    let o = command(&info.ffmpeg)
        .arg("-hide_banner")
        .arg("-i")
        .arg(file)
        .stdin(Stdio::null())
        .output();
    let mut m = MediaInfo::default();
    if let Ok(o) = o {
        let err = String::from_utf8_lossy(&o.stderr);
        if let Some(i) = err.find("Duration: ") {
            m.duration = parse_hms(err[i + 10..].split(',').next().unwrap_or(""));
        }
        m.has_audio = err.contains("Audio:");
        if err.contains("5.1") {
            m.audio_layout = Some("5.1".into());
            m.audio_channels = Some(6);
        }
    }
    m
}

pub fn parse_hms(s: &str) -> Option<f64> {
    let p: Vec<&str> = s.trim().split(':').collect();
    if p.len() != 3 {
        return None;
    }
    Some(
        p[0].parse::<f64>().ok()? * 3600.0
            + p[1].parse::<f64>().ok()? * 60.0
            + p[2].parse::<f64>().ok()?,
    )
}

pub fn parse_ffprobe(text: &str) -> MediaInfo {
    let mut m = MediaInfo::default();
    let mut kind = "";
    for line in text.lines() {
        let line = line.trim();
        if line == "[STREAM]" || line == "[FORMAT]" {
            kind = "";
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k {
            "codec_type" => {
                kind = if v == "video" {
                    "v"
                } else if v == "audio" {
                    "a"
                } else {
                    ""
                };
                if kind == "a" {
                    m.has_audio = true;
                }
            }
            "codec_name" if kind == "v" && m.video_codec.is_none() => {
                m.video_codec = Some(v.into())
            }
            "width" if kind == "v" && m.width.is_none() => m.width = v.parse().ok(),
            "height" if kind == "v" && m.height.is_none() => m.height = v.parse().ok(),
            "avg_frame_rate" if kind == "v" && m.fps.is_none() => {
                if let Some((a, b)) = v.split_once('/') {
                    let (a, b): (f64, f64) = (a.parse().unwrap_or(0.0), b.parse().unwrap_or(0.0));
                    if b > 0.0 && a > 0.0 {
                        m.fps = Some(a / b);
                    }
                }
            }
            "channels" if kind == "a" && m.audio_channels.is_none() => {
                m.audio_channels = v.parse().ok()
            }
            "channel_layout" if kind == "a" && m.audio_layout.is_none() => {
                m.audio_layout = Some(v.into())
            }
            "color_transfer" if kind == "v" && m.color_transfer.is_none() && v != "unknown" => {
                m.color_transfer = Some(v.into())
            }
            "duration" if m.duration.is_none() => m.duration = v.parse().ok(),
            _ => {}
        }
    }
    m
}

/// The command a user can run (or the app runs after asking) to install ffmpeg on Windows.
pub const WINGET_INSTALL_ARGS: &[&str] = &[
    "install",
    "--id",
    "Gyan.FFmpeg",
    "-e",
    "--accept-source-agreements",
    "--accept-package-agreements",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(
            parse_version("ffmpeg version 9.1-full_build-www.gyan.dev Copyright (c)"),
            ("9.1-full_build-www.gyan.dev".into(), 9)
        );
        assert_eq!(
            parse_version("ffmpeg version 6.1.1-3ubuntu5 Copyright").1,
            6
        );
        assert_eq!(parse_version("ffmpeg version n7.1 Copyright").1, 7);
        assert_eq!(parse_version("ffmpeg version N-118000-gabc Copyright").1, 0);
    }

    #[test]
    fn ffprobe_parse() {
        let t = "[STREAM]\ncodec_type=video\ncodec_name=theora\nwidth=1280\nheight=720\navg_frame_rate=24000/1001\ncolor_transfer=smpte2084\n[/STREAM]\n[STREAM]\ncodec_type=audio\ncodec_name=vorbis\nchannels=6\nchannel_layout=5.1\n[/STREAM]\n[FORMAT]\nduration=98.5\n[/FORMAT]";
        let m = parse_ffprobe(t);
        assert_eq!(m.video_codec.as_deref(), Some("theora"));
        assert_eq!(m.width, Some(1280));
        assert!((m.fps.unwrap() - 23.976).abs() < 0.001);
        assert_eq!(m.audio_channels, Some(6));
        assert_eq!(m.duration, Some(98.5));
        assert!(m.has_audio);
        assert!(m.is_hdr());
    }

    #[test]
    fn hms() {
        assert_eq!(parse_hms("01:02:03.50"), Some(3723.5));
    }
}
