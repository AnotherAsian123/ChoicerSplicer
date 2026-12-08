//! Discovers The Choicer Voicer's saved dubs and the voice packs they belong to.
//!
//! Layout (Godot `user://` folder, Windows: `%APPDATA%\YeahMaybe\ChoicerVoicer`):
//!
//! ```text
//! game\recordings\dub_recordings\<pack path>\<session>\_dubrecord_<key>.wav
//! game\packs_voice\<pack path>\dub_video.ogv
//! game\packs_voice\<pack path>\<key>.ini | <key>.txt   (dub_timestamps = [s, ...])
//! game\packs_voice\<pack path>\_backing_track.*        (optional)
//! game\packs_voice\<pack path>\_pack_info.ini          (title = "...")
//! ```
//!
//! Everything here is strictly read-only: nothing in the game folder is ever written.

use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

pub const RECORD_PREFIX: &str = "_dubrecord_";
const AUDIO_EXTS: &[&str] = &["wav", "ogg", "mp3", "flac", "opus", "m4a", "aac"];
const VIDEO_NAMES: &[&str] = &[
    "dub_video.ogv",
    "dub_video.webm",
    "dub_video.mp4",
    "dub_video.mkv",
];

/// Likely locations of the game's `game` folder on this machine, existing or not.
pub fn candidate_game_roots() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let names = ["ChoicerVoicer", "ChocierVoicer", "The Choicer Voicer"];
    if let Some(appdata) = std::env::var_os("APPDATA") {
        for n in names {
            out.push(
                PathBuf::from(&appdata)
                    .join("YeahMaybe")
                    .join(n)
                    .join("game"),
            );
        }
    }
    // Linux (Godot uses $XDG_DATA_HOME or ~/.local/share). Unverified but cheap to probe.
    let xdg = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    if let Some(base) = xdg {
        for n in names {
            out.push(base.join("YeahMaybe").join(n).join("game"));
        }
    }
    out
}

/// First candidate that actually contains `recordings` or `packs_voice`.
pub fn detect_game_root() -> Option<PathBuf> {
    candidate_game_roots().into_iter().find(|p| is_game_root(p))
}

pub fn is_game_root(p: &Path) -> bool {
    p.join("recordings").is_dir() || p.join("packs_voice").is_dir()
}

/// Accepts the `game` folder itself, its parent, or the `dub_recordings` folder.
pub fn normalise_game_root(p: &Path) -> PathBuf {
    if is_game_root(p) {
        return p.to_path_buf();
    }
    if is_game_root(&p.join("game")) {
        return p.join("game");
    }
    // .../game/recordings/dub_recordings -> .../game
    if let Some(game) = p.parent().and_then(|r| r.parent()) {
        if is_game_root(game) {
            return game.to_path_buf();
        }
    }
    p.to_path_buf()
}

#[derive(Debug, Clone, Serialize)]
pub struct Line {
    /// Sample key, e.g. `01_Tai Lung` (file name without `_dubrecord_` and extension).
    pub key: String,
    pub wav: PathBuf,
    /// Character name guessed from the key (`01_Tai Lung` -> `Tai Lung`).
    pub character: Option<String>,
    /// Start times in seconds, relative to the pack video. Empty if unknown.
    pub timestamps: Vec<f64>,
    /// Where the timing came from: "pack" (ini/txt) or "filename".
    pub timing_source: Option<String>,
    /// Length of the recording in seconds, read from the WAV header (None if unknown).
    pub duration: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Pack {
    pub dir: PathBuf,
    pub title: String,
    pub video: Option<PathBuf>,
    pub backing: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Session {
    /// Stable id: path of the session folder relative to `dub_recordings`, with `/` separators.
    pub id: String,
    pub dir: PathBuf,
    /// Pack path relative to `dub_recordings` / `packs_voice`.
    pub pack_rel: String,
    pub title: String,
    /// `YYYY-MM-DD HH:MM:SS` when the folder name could be parsed.
    pub recorded_at: Option<String>,
    pub pack: Option<Pack>,
    pub lines: Vec<Line>,
    pub status: SessionStatus,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Ready,
    PackMissing,
    VideoMissing,
    NoTimings,
}

/// Parses session folder names. Seen in the wild:
/// `2026-11-28 02_28_16` (v0.5.2+) and `2026-11-28T02_28_16` (older).
pub fn parse_session_name(name: &str) -> Option<String> {
    let b = name.as_bytes();
    if b.len() != 19 {
        return None;
    }
    let digits = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
    if !digits.iter().all(|&i| b[i].is_ascii_digit()) {
        return None;
    }
    if b[4] != b'-' || b[7] != b'-' || !(b[10] == b' ' || b[10] == b'T' || b[10] == b'_') {
        return None;
    }
    let sep_ok = |c: u8| c == b'_' || c == b'-' || c == b':' || c == b'.';
    if !sep_ok(b[13]) || !sep_ok(b[16]) {
        return None;
    }
    Some(format!(
        "{} {}:{}:{}",
        &name[0..10],
        &name[11..13],
        &name[14..16],
        &name[17..19]
    ))
}

/// Extracts `dub_timestamps = [1.5, 20]` from a pack metadata file (Godot ConfigFile or loose text).
pub fn parse_timestamps(text: &str) -> Option<Vec<f64>> {
    let lower = text.to_ascii_lowercase();
    let idx = lower.find("dub_timestamps")?;
    let rest = &text[idx..];
    let open = rest.find('[')?;
    let close = rest[open..].find(']')? + open;
    let inner = &rest[open + 1..close];
    let vals: Vec<f64> = inner
        .split(',')
        .filter_map(|s| s.trim().trim_matches('"').parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .collect();
    Some(vals)
}

/// Pack-author convention: `07_MyClip_44-048` means it starts at 44.048 s.
pub fn infer_timestamp_from_key(key: &str) -> Option<f64> {
    let (head, frac) = key.rsplit_once('-')?;
    let secs: String = head
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if secs.is_empty()
        || frac.is_empty()
        || frac.len() > 3
        || !frac.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let before = &head[..head.len() - secs.len()];
    if !(before.is_empty() || before.ends_with('_')) {
        return None;
    }
    format!("{secs}.{frac:0<3}").parse().ok()
}

fn character_from_key(key: &str) -> Option<String> {
    let (num, rest) = key.split_once('_')?;
    if num.is_empty() || !num.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    // Drop a trailing time suffix like `_44-048`.
    let name = match rest.rsplit_once('_') {
        Some((n, t)) if infer_timestamp_from_key(&format!("_{t}")).is_some() => n,
        _ => rest,
    };
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

fn read_text(p: &Path) -> Option<String> {
    let bytes = fs::read(p).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn read_pack_title(dir: &Path) -> Option<String> {
    let text = read_text(&dir.join("_pack_info.ini"))?;
    for line in text.lines() {
        let l = line.trim();
        if let Some((k, v)) = l.split_once('=') {
            if k.trim().eq_ignore_ascii_case("title") {
                let v = v.trim().trim_matches('"').trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

pub fn load_pack(dir: &Path) -> Pack {
    let video = VIDEO_NAMES
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file());
    let backing = find_backing(dir);
    let title = read_pack_title(dir).unwrap_or_else(|| file_name(dir));
    Pack {
        dir: dir.to_path_buf(),
        title,
        video,
        backing,
    }
}

fn find_backing(dir: &Path) -> Option<PathBuf> {
    let stems = ["_backing_track", "backing_track", "_backing", "backing"];
    for s in stems {
        for e in AUDIO_EXTS {
            let p = dir.join(format!("{s}.{e}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// The pack's original line clips (`<key>.mp3` etc. beside `<key>.txt`) with the pack times
/// each one plays at. Used to rebuild the scene's sound when the pack video is silent.
pub fn pack_line_clips(pack_dir: &Path) -> Vec<(PathBuf, Vec<f64>)> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(pack_dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = file_name(&p);
        let Some((stem, ext)) = name.rsplit_once('.') else {
            continue;
        };
        if stem.starts_with('_')
            || !AUDIO_EXTS.iter().any(|x| x.eq_ignore_ascii_case(ext))
            || !p.is_file()
        {
            continue;
        }
        let times = match pack_timestamps(pack_dir, stem) {
            Some(v) if !v.is_empty() => v,
            _ => match infer_timestamp_from_key(stem) {
                Some(t) => vec![t],
                None => continue,
            },
        };
        out.push((p, times));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Timestamps for one sample key from `<key>.ini` / `<key>.txt` in the pack.
pub fn pack_timestamps(pack_dir: &Path, key: &str) -> Option<Vec<f64>> {
    for ext in ["ini", "txt", "cfg", "tres"] {
        if let Some(t) = read_text(&pack_dir.join(format!("{key}.{ext}"))) {
            if let Some(v) = parse_timestamps(&t) {
                return Some(v);
            }
        }
    }
    None
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn rel_string(base: &Path, p: &Path) -> String {
    p.strip_prefix(base)
        .unwrap_or(p)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Finds the pack for a session: exact mirrored path first, then by folder name or title.
pub fn find_pack_dir(packs_root: &Path, pack_rel: &str) -> Option<PathBuf> {
    let exact = pack_rel
        .split('/')
        .fold(packs_root.to_path_buf(), |acc, part| acc.join(part));
    if exact.is_dir() {
        return Some(exact);
    }
    let leaf = pack_rel.rsplit('/').next().unwrap_or(pack_rel);
    let mut hits = Vec::new();
    walk_dirs(packs_root, 4, &mut |d| {
        let name_hit = file_name(d).eq_ignore_ascii_case(leaf);
        let title_hit = read_pack_title(d).is_some_and(|t| t.eq_ignore_ascii_case(leaf));
        if (name_hit || title_hit) && VIDEO_NAMES.iter().any(|n| d.join(n).is_file()) {
            hits.push(d.to_path_buf());
        }
    });
    (hits.len() == 1).then(|| hits.remove(0))
}

fn walk_dirs(dir: &Path, depth: usize, f: &mut dyn FnMut(&Path)) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            f(&p);
            if depth > 0 {
                walk_dirs(&p, depth - 1, f);
            }
        }
    }
}

/// Builds the line list for a session folder, resolving timings from the pack.
pub fn load_lines(session_dir: &Path, pack_dir: Option<&Path>) -> Vec<Line> {
    let mut lines = Vec::new();
    let Ok(rd) = fs::read_dir(session_dir) else {
        return lines;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = file_name(&p);
        let Some(rest) = name.strip_prefix(RECORD_PREFIX) else {
            continue;
        };
        let Some((key, ext)) = rest.rsplit_once('.') else {
            continue;
        };
        if !AUDIO_EXTS.iter().any(|x| x.eq_ignore_ascii_case(ext)) || !p.is_file() {
            continue;
        }
        let (timestamps, src) = match pack_dir.and_then(|d| pack_timestamps(d, key)) {
            Some(v) if !v.is_empty() => (v, Some("pack")),
            _ => match infer_timestamp_from_key(key) {
                Some(t) => (vec![t], Some("filename")),
                None => (vec![], None),
            },
        };
        lines.push(Line {
            key: key.to_string(),
            wav: p.clone(),
            character: character_from_key(key),
            timestamps,
            timing_source: src.map(str::to_string),
            duration: wav_duration(&p),
        });
    }
    lines.sort_by(|a, b| {
        let ta = a.timestamps.first().copied().unwrap_or(f64::MAX);
        let tb = b.timestamps.first().copied().unwrap_or(f64::MAX);
        ta.total_cmp(&tb)
            .then_with(|| natural_key(&a.key).cmp(&natural_key(&b.key)))
    });
    lines
}

/// Reads a WAV file's length from its header without loading the audio.
pub fn wav_duration(p: &Path) -> Option<f64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(p).ok()?;
    let file_len = f.metadata().ok()?.len();
    let mut hdr = [0u8; 12];
    f.read_exact(&mut hdr).ok()?;
    if &hdr[0..4] != b"RIFF" || &hdr[8..12] != b"WAVE" {
        return None;
    }
    let mut byte_rate = None;
    let mut pos = 12u64;
    while pos + 8 <= file_len {
        let mut ch = [0u8; 8];
        f.seek(SeekFrom::Start(pos)).ok()?;
        f.read_exact(&mut ch).ok()?;
        let size = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]) as u64;
        match &ch[0..4] {
            b"fmt " => {
                let mut fmt = [0u8; 12];
                f.read_exact(&mut fmt).ok()?;
                byte_rate = Some(u32::from_le_bytes([fmt[8], fmt[9], fmt[10], fmt[11]]) as u64);
            }
            b"data" => {
                let avail = file_len - (pos + 8);
                let size = if size == 0 || size == u32::MAX as u64 {
                    avail
                } else {
                    size.min(avail)
                };
                let rate = byte_rate.filter(|&r| r > 0)?;
                return Some(size as f64 / rate as f64);
            }
            _ => {}
        }
        pos += 8 + size + (size & 1);
    }
    None
}

fn natural_key(k: &str) -> (u64, String) {
    let n: String = k.chars().take_while(|c| c.is_ascii_digit()).collect();
    (n.parse().unwrap_or(u64::MAX), k.to_string())
}

/// Builds one session from its folder.
pub fn load_session(game_root: &Path, session_dir: &Path) -> Session {
    let rec_root = game_root.join("recordings").join("dub_recordings");
    let packs_root = game_root.join("packs_voice");
    let parent = session_dir.parent().unwrap_or(session_dir);
    let pack_rel = rel_string(&rec_root, parent);
    let pack_dir = find_pack_dir(&packs_root, &pack_rel);
    let pack = pack_dir.as_deref().map(load_pack);
    let lines = load_lines(session_dir, pack_dir.as_deref());
    let status = match &pack {
        None => SessionStatus::PackMissing,
        Some(p) if p.video.is_none() => SessionStatus::VideoMissing,
        _ if lines.iter().all(|l| l.timestamps.is_empty()) => SessionStatus::NoTimings,
        _ => SessionStatus::Ready,
    };
    let title = pack
        .as_ref()
        .map(|p| p.title.clone())
        .unwrap_or_else(|| file_name(parent));
    Session {
        id: rel_string(&rec_root, session_dir),
        dir: session_dir.to_path_buf(),
        pack_rel,
        title,
        recorded_at: parse_session_name(&file_name(session_dir)),
        pack,
        lines,
        status,
    }
}

/// Lists every dub session under `<game>/recordings/dub_recordings`, newest first.
pub fn scan_sessions(game_root: &Path) -> Vec<Session> {
    let rec_root = game_root.join("recordings").join("dub_recordings");
    let mut dirs = Vec::new();
    walk_dirs(&rec_root, 5, &mut |d| {
        let has_wav = fs::read_dir(d).map(|rd| {
            rd.flatten()
                .any(|e| file_name(&e.path()).starts_with(RECORD_PREFIX))
        });
        if has_wav.unwrap_or(false) {
            dirs.push(d.to_path_buf());
        }
    });
    let mut sessions: Vec<Session> = dirs.iter().map(|d| load_session(game_root, d)).collect();
    sessions.sort_by(|a, b| b.recorded_at.cmp(&a.recorded_at).then(a.id.cmp(&b.id)));
    sessions
}

/// True if `candidate` is inside the game folder. Used to refuse writing outputs there.
pub fn is_inside(candidate: &Path, root: &Path) -> bool {
    fn resolve(p: &Path) -> PathBuf {
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            std::env::current_dir().unwrap_or_default().join(p)
        };
        if let Ok(c) = fs::canonicalize(&abs) {
            return c;
        }
        // The file may not exist yet: resolve the nearest existing ancestor.
        let mut tail = Vec::new();
        let mut cur = abs.as_path();
        while let Some(parent) = cur.parent() {
            tail.push(
                cur.file_name()
                    .map(|s| s.to_os_string())
                    .unwrap_or_default(),
            );
            if let Ok(c) = fs::canonicalize(parent) {
                return tail.iter().rev().fold(c, |acc, t| acc.join(t));
            }
            cur = parent;
        }
        abs
    }
    let (c, r) = (resolve(candidate), resolve(root));
    #[cfg(windows)]
    {
        let lc = |p: &Path| p.to_string_lossy().to_lowercase();
        return lc(&c).starts_with(&lc(&r));
    }
    #[allow(unreachable_code)]
    c.starts_with(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_names() {
        assert_eq!(
            parse_session_name("2026-11-28 02_28_16").as_deref(),
            Some("2026-11-28 02:28:16")
        );
        assert_eq!(
            parse_session_name("2026-11-28T02_28_16").as_deref(),
            Some("2026-11-28 02:28:16")
        );
        assert_eq!(parse_session_name("Kung Fu Panda"), None);
    }

    #[test]
    fn timestamps() {
        let t = "[metadata]\ndub_timestamps=[12.5, 40, 63.25]\ncaption=\"x\"";
        assert_eq!(parse_timestamps(t), Some(vec![12.5, 40.0, 63.25]));
        assert_eq!(parse_timestamps("dub_timestamps = []"), Some(vec![]));
        assert_eq!(parse_timestamps("nothing"), None);
    }

    #[test]
    fn key_inference() {
        assert_eq!(infer_timestamp_from_key("07_MyClip_44-048"), Some(44.048));
        assert_eq!(infer_timestamp_from_key("07_MyClip_44-5"), Some(44.5));
        assert_eq!(infer_timestamp_from_key("01_Tai Lung"), None);
        assert_eq!(
            character_from_key("01_Tai Lung").as_deref(),
            Some("Tai Lung")
        );
        assert_eq!(
            character_from_key("07_MyClip_44-048").as_deref(),
            Some("MyClip")
        );
    }

    #[test]
    fn scans_fake_game() {
        let tmp = tempfile::tempdir().unwrap();
        let game = tmp.path().join("game");
        let pack = game.join("packs_voice").join("KFP - Shifu vs Tai Lung");
        let sess =
            game.join("recordings/dub_recordings/KFP - Shifu vs Tai Lung/2026-11-28 02_28_16");
        fs::create_dir_all(&pack).unwrap();
        fs::create_dir_all(&sess).unwrap();
        fs::write(pack.join("dub_video.ogv"), b"x").unwrap();
        fs::write(pack.join("_pack_info.ini"), "title=\"Shifu vs Tai Lung\"").unwrap();
        fs::write(pack.join("01_Tai Lung.ini"), "dub_timestamps=[3.5]").unwrap();
        fs::write(pack.join("_backing_track.ogg"), b"x").unwrap();
        fs::write(sess.join("_dubrecord_01_Tai Lung.wav"), b"x").unwrap();
        fs::write(sess.join("_dubrecord_02_Po_10-25.wav"), b"x").unwrap();

        assert_eq!(
            normalise_game_root(&game.join("recordings/dub_recordings")),
            game
        );
        let s = scan_sessions(&game);
        assert_eq!(s.len(), 1);
        let s = &s[0];
        assert_eq!(s.status, SessionStatus::Ready);
        assert_eq!(s.title, "Shifu vs Tai Lung");
        assert_eq!(s.recorded_at.as_deref(), Some("2026-11-28 02:28:16"));
        assert!(s.pack.as_ref().unwrap().backing.is_some());
        assert_eq!(s.lines.len(), 2);
        assert_eq!(s.lines[0].timestamps, vec![3.5]);
        assert_eq!(s.lines[1].timestamps, vec![10.25]);
        assert_eq!(s.lines[1].timing_source.as_deref(), Some("filename"));
        fs::write(pack.join("01_Tai Lung.mp3"), b"x").unwrap();
        let clips = pack_line_clips(&pack);
        assert_eq!(
            clips.len(),
            1,
            "backing track must not count as a line: {clips:?}"
        );
        assert_eq!(clips[0].1, vec![3.5]);
        assert!(is_inside(&game.join("packs_voice/new/out.mkv"), &game));
        assert!(!is_inside(&tmp.path().join("out.mkv"), &game));
    }
}
