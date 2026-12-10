//! The optional AI voice-removal models: what exists, where they live on disk, and downloading
//! them (plus the ONNX Runtime library) from the project's GitHub release.
//!
//! Nothing here is bundled with the app. The release carries a `models.json` manifest with the
//! size and SHA-256 of every file, and each download is checked against it before use.

use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Where the converted models and the runtime are published.
pub const RELEASE_BASE: &str =
    "https://github.com/AnotherAsian123/ChoicerSplicer/releases/download/models-v1";
pub const MANIFEST: &str = "models.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub file: String,
    pub sample_rate: u32,
    /// torchaudio-style normalised STFT.
    pub normalized: bool,
    /// The graph only accepts exactly `chunk_frames` STFT frames.
    pub fixed_frames: bool,
    pub chunk_frames: usize,
    /// Crossfade between chunks, seconds.
    pub fade_secs: f64,
    /// Approximate download size, for the UI before the manifest is read.
    pub approx_mb: u32,
    pub blurb: String,
    pub licence: String,
    pub credit: String,
    /// Filled from the manifest.
    #[serde(default)]
    pub sha256: String,
}

impl ModelInfo {
    pub fn chunk_samples(&self) -> usize {
        (self.chunk_frames - 1) * crate::separate::HOP
    }
}

pub const DEFAULT_MODEL: &str = "tiger-dnr";

/// The optional speech detector for the pack maker.
pub const VAD_MODEL: &str = "silero-vad";

/// Silero VAD v6 (16 kHz "sequence" export: many 32 ms frames per call). Not a voice-removal
/// model, so it isn't in [`catalogue`]; [`all_models`] includes it.
pub fn vad_model() -> ModelInfo {
    ModelInfo {
        id: VAD_MODEL.into(),
        name: "Silero speech detector".into(),
        file: "silero-vad-16k-sequence.onnx".into(),
        sample_rate: 16_000,
        normalized: false,
        fixed_frames: false,
        chunk_frames: 1,
        fade_secs: 0.0,
        approx_mb: 2,
        blurb: "Finds speech more reliably than the built-in level detector when the dialogue still has music or effects in it.".into(),
        licence: "MIT".into(),
        credit: "Silero VAD v6.3 by the Silero Team, https://github.com/snakers4/silero-vad".into(),
        sha256: String::new(),
    }
}

/// Every downloadable model: the voice-removal catalogue plus the speech detector.
pub fn all_models() -> Vec<ModelInfo> {
    let mut v = catalogue();
    v.push(vad_model());
    v
}

/// The built-in catalogue (TIGER-DnR first: it's the default).
pub fn catalogue() -> Vec<ModelInfo> {
    vec![
        ModelInfo {
            id: "tiger-dnr".into(),
            name: "TIGER-DnR (fast)".into(),
            file: "tiger-dnr-dialog.onnx".into(),
            sample_rate: 44_100,
            normalized: false,
            // 1024 frames = 11.9 s at 44.1 kHz; a multiple of 16 keeps the model's pooling exact.
            fixed_frames: true,
            chunk_frames: 1024,
            fade_secs: 1.5,
            approx_mb: 22,
            blurb: "Small and quick. Good for most scenes.".into(),
            licence: "Apache-2.0".into(),
            credit: "TIGER by Mohan Xu, Kai Li, Guo Chen and Xiaolin Hu (Tsinghua University), https://github.com/JusperLee/TIGER".into(),
            sha256: String::new(),
        },
        ModelInfo {
            id: "bandit-v2".into(),
            name: "Bandit v2 (best quality)".into(),
            file: "bandit-v2-speech.onnx".into(),
            sample_rate: 48_000,
            normalized: true,
            fixed_frames: false,
            // 8 s chunks, as the model was trained.
            chunk_frames: 751,
            fade_secs: 1.0,
            approx_mb: 84,
            blurb: "Trained on films in 30+ languages. Slower, usually cleaner.".into(),
            licence: "CC BY-SA 4.0 (weights), Apache-2.0 (code)".into(),
            credit: "Bandit v2 by Karn N. Watcharasupat, Chih-Wei Wu and Iroro Orife, https://github.com/kwatcharasupat/bandit-v2 (converted to ONNX for Choicer Splicer)".into(),
            sha256: String::new(),
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub file: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub models: Vec<FileEntry>,
    /// Keyed by platform, e.g. `windows-x86_64`. The first file is the ONNX Runtime library.
    pub runtime: std::collections::BTreeMap<String, Vec<FileEntry>>,
}

impl Manifest {
    pub fn model(&self, info: &ModelInfo) -> Option<&FileEntry> {
        self.models.iter().find(|m| m.file == info.file)
    }
    pub fn runtime_files(&self) -> Option<&Vec<FileEntry>> {
        self.runtime.get(&platform())
    }
}

pub fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn runtime_lib_name() -> &'static str {
    if cfg!(windows) {
        "onnxruntime.dll"
    } else if cfg!(target_os = "macos") {
        "libonnxruntime.dylib"
    } else {
        "libonnxruntime.so"
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("download failed: {0}")]
    Http(String),
    #[error("the downloaded file didn't match its checksum, so it was deleted. Try again.")]
    Checksum,
    #[error("no AI runtime is published for this computer ({0})")]
    NoRuntimeForPlatform(String),
    #[error("{0} isn't in the model list")]
    Unknown(String),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// Model files on disk: `<root>/models`, `<root>/runtime`, `<root>/cache`.
#[derive(Debug, Clone)]
pub struct Store {
    pub root: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelStatus {
    #[serde(flatten)]
    pub info: ModelInfo,
    pub installed: bool,
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// `%LOCALAPPDATA%\ChoicerSplicer\ai` on Windows, `~/.local/share/choicer-splicer/ai` elsewhere.
    pub fn default_location() -> Self {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(|p| PathBuf::from(p).join("ChoicerSplicer"))
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|h| PathBuf::from(h).join(".local/share/choicer-splicer"))
            })
            .unwrap_or_else(|| PathBuf::from("choicer-splicer-data"));
        Self::new(base.join("ai"))
    }

    pub fn models_dir(&self) -> PathBuf {
        self.root.join("models")
    }
    pub fn runtime_dir(&self) -> PathBuf {
        self.root.join("runtime")
    }
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join("cache")
    }
    pub fn model_path(&self, info: &ModelInfo) -> PathBuf {
        self.models_dir().join(&info.file)
    }

    /// The ONNX Runtime library: `ORT_DYLIB_PATH` if set, else the downloaded copy.
    pub fn runtime_path(&self) -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("ORT_DYLIB_PATH") {
            let p = PathBuf::from(p);
            if p.is_file() {
                return Some(p);
            }
        }
        let p = self.runtime_dir().join(runtime_lib_name());
        p.is_file().then_some(p)
    }

    /// Whether a model and the runtime are both on disk.
    pub fn ready(&self, id: &str) -> bool {
        self.runtime_path().is_some()
            && all_models()
                .iter()
                .any(|m| m.id == id && self.model_path(m).is_file())
    }

    pub fn vad_status(&self) -> ModelStatus {
        let info = vad_model();
        ModelStatus {
            installed: self.model_path(&info).is_file(),
            info,
        }
    }

    pub fn status(&self) -> Vec<ModelStatus> {
        catalogue()
            .into_iter()
            .map(|info| ModelStatus {
                installed: self.model_path(&info).is_file(),
                info,
            })
            .collect()
    }

    /// A model with its checksum filled in from the saved manifest, if any.
    pub fn model(&self, id: &str) -> Option<ModelInfo> {
        let mut m = all_models().into_iter().find(|m| m.id == id)?;
        if let Some(entry) = self.saved_manifest().and_then(|man| man.model(&m).cloned()) {
            m.sha256 = entry.sha256;
        }
        Some(m)
    }

    fn saved_manifest(&self) -> Option<Manifest> {
        let text = std::fs::read_to_string(self.root.join(MANIFEST)).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn remove(&self, id: &str) -> std::io::Result<()> {
        if let Some(m) = all_models().into_iter().find(|m| m.id == id) {
            let p = self.model_path(&m);
            if p.is_file() {
                std::fs::remove_file(p)?;
            }
        }
        Ok(())
    }

    /// Size of cached backgrounds, bytes.
    pub fn cache_size(&self) -> u64 {
        std::fs::read_dir(self.cache_dir())
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| e.metadata().ok())
                    .map(|m| m.len())
                    .sum()
            })
            .unwrap_or(0)
    }

    pub fn clear_cache(&self) -> std::io::Result<()> {
        let d = self.cache_dir();
        if d.is_dir() {
            std::fs::remove_dir_all(d)?;
        }
        Ok(())
    }

    /// Downloads a model (and the runtime, if missing). `progress(label, done, total)` returns
    /// false to cancel.
    pub fn download(
        &self,
        id: &str,
        progress: &mut dyn FnMut(&str, u64, u64) -> bool,
    ) -> Result<(), DownloadError> {
        let info = all_models()
            .into_iter()
            .find(|m| m.id == id)
            .ok_or_else(|| DownloadError::Unknown(id.into()))?;
        std::fs::create_dir_all(&self.root)?;
        let man_bytes = fetch(&format!("{RELEASE_BASE}/{MANIFEST}"))?;
        let manifest: Manifest = serde_json::from_slice(&man_bytes)
            .map_err(|e| DownloadError::Http(format!("bad model list: {e}")))?;
        std::fs::write(self.root.join(MANIFEST), &man_bytes)?;

        if self.runtime_path().is_none() {
            let files = manifest
                .runtime_files()
                .ok_or_else(|| DownloadError::NoRuntimeForPlatform(platform()))?;
            for f in files {
                download_file(
                    &format!("{RELEASE_BASE}/{}", f.file),
                    &self.runtime_dir().join(&f.file),
                    f,
                    &mut |d, t| progress("Downloading the AI runtime", d, t),
                )?;
            }
        }
        let entry = manifest
            .model(&info)
            .ok_or_else(|| DownloadError::Unknown(info.file.clone()))?;
        let label = format!("Downloading {}", info.name);
        download_file(
            &format!("{RELEASE_BASE}/{}", entry.file),
            &self.model_path(&info),
            entry,
            &mut |d, t| progress(&label, d, t),
        )
    }
}

/// An HTTP client that trusts the operating system's certificates, so downloads also work
/// behind antivirus HTTPS scanning or a company proxy. Every file is still checked against
/// its SHA-256 from the manifest.
fn agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig};
    ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

fn fetch(url: &str) -> Result<Vec<u8>, DownloadError> {
    let mut resp = agent()
        .get(url)
        .call()
        .map_err(|e| DownloadError::Http(e.to_string()))?;
    resp.body_mut()
        .with_config()
        .limit(10 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| DownloadError::Http(e.to_string()))
}

/// Streams `url` to `dest` via a `.part` file, checking size and SHA-256.
fn download_file(
    url: &str,
    dest: &Path,
    entry: &FileEntry,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<(), DownloadError> {
    if dest.is_file() && sha256_file(dest).ok().as_deref() == Some(entry.sha256.as_str()) {
        return Ok(());
    }
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let part = dest.with_extension("part");
    let resp = agent()
        .get(url)
        .call()
        .map_err(|e| DownloadError::Http(e.to_string()))?;
    let mut reader = resp.into_body().into_reader();
    let mut out = std::io::BufWriter::new(std::fs::File::create(&part)?);
    let mut hasher = sha2::Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| DownloadError::Http(e.to_string()))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        done += n as u64;
        if !progress(done, entry.size) {
            drop(out);
            let _ = std::fs::remove_file(&part);
            return Err(DownloadError::Cancelled);
        }
    }
    out.flush()?;
    drop(out);
    let hex = to_hex(&hasher.finalize());
    if hex != entry.sha256.to_lowercase() || done != entry.size {
        let _ = std::fs::remove_file(&part);
        return Err(DownloadError::Checksum);
    }
    std::fs::rename(&part, dest)?;
    Ok(())
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn sha256_file(p: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(to_hex(&h.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiger_is_the_default_and_listed_first() {
        let c = catalogue();
        assert_eq!(c[0].id, DEFAULT_MODEL);
        assert_eq!(c.len(), 2);
        // TIGER's static graph: 1024 frames of hop 512.
        assert_eq!(c[0].chunk_samples(), 1023 * 512);
    }

    #[test]
    fn manifest_parses() {
        let j = r#"{"version":1,"models":[{"file":"tiger-dnr-dialog.onnx","sha256":"ab","size":3}],
            "runtime":{"windows-x86_64":[{"file":"onnxruntime.dll","sha256":"cd","size":4}]}}"#;
        let m: Manifest = serde_json::from_str(j).unwrap();
        assert_eq!(m.model(&catalogue()[0]).unwrap().size, 3);
        assert!(m.model(&catalogue()[1]).is_none());
    }
}
