//! "Last used" memory: the splice settings from the most recent render, restored the next
//! time the app opens. It lives inside `settings.json`, so in portable mode it stays in the
//! `data` folder beside the exe and travels with the app.
//!
//! Two kinds of memory are kept:
//! - [`LastSplice`]: the choices from the most recent render (video source type, quality,
//!   background, ducking, volumes, size, encoder). These become the defaults for every dub.
//! - [`PackMemory`]: per voice pack, the video and background files used for that scene and
//!   how the video was lined up, so re-rendering a scene doesn't mean finding it in the film
//!   again. A remembered line-up is only reused while the video file is unchanged.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::UNIX_EPOCH;

/// Packs remembered at most; the least recently rendered are forgotten first.
pub const MAX_PACKS: usize = 200;

/// Choices from the most recent render. Kept as plain strings and numbers rather than the
/// core enums, so a settings file from an older or newer version never stops the app
/// opening; the window ignores any value it doesn't recognise.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LastSplice {
    pub source_kind: Option<String>,
    pub preset: Option<String>,
    pub backing: Option<String>,
    /// `Some(0)` means "keep original".
    pub max_height: Option<u32>,
    /// `Some("")` means the CPU (x264) encoder.
    pub hw_encoder: Option<String>,
    pub dub_gain_db: Option<f64>,
    pub backing_gain_db: Option<f64>,
    pub duck_db: Option<f64>,
}

impl LastSplice {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Size and modified time of a file, to tell whether it changed since it was lined up.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    pub modified: u64,
}

impl FileStamp {
    pub fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        Some(Self {
            size: meta.len(),
            modified,
        })
    }
}

/// How the user's video was lined up with the pack, as shown in the window.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct SavedMatch {
    pub offset: f64,
    pub ratio: f64,
    pub start: f64,
    pub end: f64,
    pub confidence: f64,
}

/// What was used for one voice pack's scene.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PackMemory {
    pub source_kind: Option<String>,
    pub source_path: Option<String>,
    pub source_stamp: Option<FileStamp>,
    pub alignment: Option<SavedMatch>,
    pub custom_backing_path: Option<String>,
    /// Unix seconds of the last render, for forgetting the oldest.
    pub used: u64,
}

impl PackMemory {
    /// The memory as it applies now: files that no longer exist are dropped, and the
    /// line-up is dropped if the video file was changed or replaced since.
    pub fn checked(&self) -> Self {
        let mut m = self.clone();
        let exists = |p: &Option<String>| p.as_deref().is_some_and(|p| Path::new(p).is_file());
        if !exists(&m.source_path) {
            m.source_path = None;
        }
        let stamp_now = m
            .source_path
            .as_deref()
            .and_then(|p| FileStamp::of(Path::new(p)));
        if stamp_now.is_none() || stamp_now != m.source_stamp {
            m.alignment = None;
        }
        if !exists(&m.custom_backing_path) {
            m.custom_backing_path = None;
        }
        m
    }
}

/// Everything remembered, as stored in `settings.json` under `"remembered"`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Memory {
    pub last: LastSplice,
    /// Keyed by the pack's path relative to `packs_voice` (`Session::pack_rel`).
    pub packs: BTreeMap<String, PackMemory>,
}

impl Memory {
    /// Records a render's pack memory, forgetting the oldest packs past [`MAX_PACKS`].
    pub fn remember_pack(&mut self, pack_rel: &str, mut mem: PackMemory, now: u64) {
        mem.used = now;
        self.packs.insert(pack_rel.to_string(), mem);
        while self.packs.len() > MAX_PACKS {
            let Some(oldest) = self
                .packs
                .iter()
                .min_by_key(|(_, m)| m.used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.packs.remove(&oldest);
        }
    }

    pub fn pack(&self, pack_rel: &str) -> Option<PackMemory> {
        self.packs.get(pack_rel).map(PackMemory::checked)
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "choicer-splicer-remember-{}-{name}",
            std::process::id()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn old_settings_files_still_load() {
        // A settings file from before this feature, and one with values from the future.
        let m: Memory = serde_json::from_str("{}").unwrap();
        assert!(m.last.is_empty());
        let m: Memory = serde_json::from_str(
            r#"{"last":{"preset":"youtube","backing":"something_new","duck_db":12,"extra":1}}"#,
        )
        .unwrap();
        assert_eq!(m.last.preset.as_deref(), Some("youtube"));
        assert_eq!(m.last.backing.as_deref(), Some("something_new"));
        assert_eq!(m.last.duck_db, Some(12.0));
    }

    #[test]
    fn round_trips() {
        let mut m = Memory {
            last: LastSplice {
                source_kind: Some("film".into()),
                preset: Some("lossless".into()),
                backing: Some("ai_voices".into()),
                max_height: Some(0),
                hw_encoder: Some(String::new()),
                dub_gain_db: Some(1.5),
                backing_gain_db: Some(-3.0),
                duck_db: Some(0.0),
            },
            ..Memory::default()
        };
        m.remember_pack("Kung Fu Panda/Shifu", PackMemory::default(), 5);
        let back: Memory = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn forgets_missing_files_and_stale_lineups() {
        let dir = tmp("stale");
        let film = dir.join("film.mkv");
        std::fs::write(&film, b"0123456789").unwrap();
        let film_s = film.to_string_lossy().into_owned();
        let saved = PackMemory {
            source_kind: Some("film".into()),
            source_path: Some(film_s.clone()),
            source_stamp: FileStamp::of(&film),
            alignment: Some(SavedMatch {
                offset: 100.0,
                ratio: 1.0,
                start: 100.0,
                end: 160.0,
                confidence: 0.9,
            }),
            custom_backing_path: Some(dir.join("gone.wav").to_string_lossy().into_owned()),
            used: 0,
        };

        let now = saved.checked();
        assert_eq!(now.source_path.as_deref(), Some(film_s.as_str()));
        assert!(now.alignment.is_some(), "unchanged file keeps its line-up");
        assert!(now.custom_backing_path.is_none(), "missing file is dropped");

        std::fs::write(&film, b"a different, longer file").unwrap();
        let now = saved.checked();
        assert!(now.source_path.is_some());
        assert!(
            now.alignment.is_none(),
            "changed file must be lined up again"
        );

        std::fs::remove_file(&film).unwrap();
        let now = saved.checked();
        assert!(now.source_path.is_none() && now.alignment.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn keeps_only_the_most_recent_packs() {
        let mut m = Memory::default();
        for i in 0..(MAX_PACKS as u64 + 5) {
            m.remember_pack(&format!("pack {i}"), PackMemory::default(), i);
        }
        assert_eq!(m.packs.len(), MAX_PACKS);
        assert!(!m.packs.contains_key("pack 0"));
        assert!(m.packs.contains_key(&format!("pack {}", MAX_PACKS + 4)));
    }
}
