//! AI voice removal: runs a dialogue/music/effects (DnR) separator on a source's audio and
//! writes a "background" WAV (the original audio minus the separated dialogue).
//!
//! The ONNX models only contain the neural network; the STFT and inverse STFT happen here in
//! Rust so the exported graphs stay simple and exact. Both models take one mono spectrogram
//! `[1, 2, 1025, frames]` (real, imaginary) and return the dialogue spectrogram in the same shape.
//!
//! Two ways of feeding the model:
//! * [`SepMode::Mid`]: any source. The model hears `(L+R)/2`; film dialogue sits in the middle
//!   of a stereo mix, so the estimate is taken out of both channels.
//! * [`SepMode::Centre`]: 5.1/7.1 sources. The model hears only the centre channel, where the
//!   dialogue lives, and the cleaned centre is folded back into a stereo downmix with the
//!   other channels untouched.

use crate::ffmpeg::{command, FfmpegInfo};
use crate::models::{ModelInfo, Store};
use realfft::num_complex::Complex32;
use realfft::RealFftPlanner;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

pub const N_FFT: usize = 2048;
pub const HOP: usize = 512;
const N_BINS: usize = N_FFT / 2 + 1;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SepMode {
    Mid,
    Centre,
}

#[derive(Debug, thiserror::Error)]
pub enum SepError {
    #[error("the {0} model isn't downloaded yet")]
    NotDownloaded(String),
    #[error("the AI runtime isn't downloaded yet")]
    NoRuntime,
    #[error("couldn't start the AI runtime: {0}")]
    Runtime(String),
    #[error("couldn't read the audio: {0}")]
    Decode(String),
    #[error("cleaning the centre channel needs a 5.1 or 7.1 source (this one has {0} channels)")]
    NotSurround(u32),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("cancelled")]
    Cancelled,
}

impl From<ort::Error> for SepError {
    fn from(e: ort::Error) -> Self {
        SepError::Runtime(e.to_string())
    }
}

// ---------------------------------------------------------------------------------------------
// STFT matching torch.stft(center=True, pad_mode="reflect", window=hann(periodic)).

pub struct Stft {
    window: Vec<f32>,
    fwd: std::sync::Arc<dyn realfft::RealToComplex<f32>>,
    inv: std::sync::Arc<dyn realfft::ComplexToReal<f32>>,
    /// torchaudio's `normalized=True`: spectra divided by sqrt(sum(window^2)).
    scale: f32,
}

impl Stft {
    pub fn new(normalized: bool) -> Self {
        let window: Vec<f32> = (0..N_FFT)
            .map(|n| {
                let x = std::f64::consts::PI * 2.0 * n as f64 / N_FFT as f64;
                (0.5 - 0.5 * x.cos()) as f32
            })
            .collect();
        let scale = if normalized {
            1.0 / window.iter().map(|w| w * w).sum::<f32>().sqrt()
        } else {
            1.0
        };
        let mut p = RealFftPlanner::<f32>::new();
        Self {
            fwd: p.plan_fft_forward(N_FFT),
            inv: p.plan_fft_inverse(N_FFT),
            window,
            scale,
        }
    }

    pub fn frames(len: usize) -> usize {
        1 + len / HOP
    }

    /// Returns `[2][N_BINS][frames]` flattened (real plane, then imaginary plane).
    pub fn forward(&self, x: &[f32]) -> (Vec<f32>, usize) {
        let pad = N_FFT / 2;
        let n = x.len();
        let frames = Self::frames(n);
        let get = |i: isize| -> f32 {
            // Reflect padding (no edge repeat), as torch does.
            let mut j = i;
            if n == 1 {
                return x[0];
            }
            let period = 2 * (n as isize - 1);
            j = j.rem_euclid(period);
            if j >= n as isize {
                j = period - j;
            }
            x[j as usize]
        };
        let mut out = vec![0f32; 2 * N_BINS * frames];
        let mut buf = vec![0f32; N_FFT];
        let mut spec = vec![Complex32::new(0.0, 0.0); N_BINS];
        for t in 0..frames {
            let start = (t * HOP) as isize - pad as isize;
            for (k, (b, w)) in buf.iter_mut().zip(&self.window).enumerate() {
                *b = get(start + k as isize) * w;
            }
            self.fwd.process(&mut buf, &mut spec).expect("fft size");
            for f in 0..N_BINS {
                out[f * frames + t] = spec[f].re * self.scale;
                out[N_BINS * frames + f * frames + t] = spec[f].im * self.scale;
            }
        }
        (out, frames)
    }

    /// Inverse of [`Stft::forward`], like torch.istft(length=len).
    pub fn inverse(&self, s: &[f32], frames: usize, len: usize) -> Vec<f32> {
        let pad = N_FFT / 2;
        let total = N_FFT + HOP * (frames - 1);
        let mut y = vec![0f32; total];
        let mut env = vec![0f32; total];
        let mut spec = vec![Complex32::new(0.0, 0.0); N_BINS];
        let mut buf = vec![0f32; N_FFT];
        let unscale = 1.0 / (self.scale * N_FFT as f32);
        for t in 0..frames {
            for f in 0..N_BINS {
                spec[f] = Complex32::new(
                    s[f * frames + t] * unscale,
                    s[N_BINS * frames + f * frames + t] * unscale,
                );
            }
            spec[0].im = 0.0;
            spec[N_BINS - 1].im = 0.0;
            self.inv.process(&mut spec, &mut buf).expect("ifft size");
            let o = t * HOP;
            for k in 0..N_FFT {
                y[o + k] += buf[k] * self.window[k];
                env[o + k] += self.window[k] * self.window[k];
            }
        }
        (0..len)
            .map(|i| {
                let j = i + pad;
                if j < total && env[j] > 1e-11 {
                    y[j] / env[j]
                } else {
                    0.0
                }
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------------------------
// ONNX Runtime.

static ORT_ENV: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();

/// Loads the ONNX Runtime library once per process.
pub fn init_runtime(dylib: &Path) -> Result<&'static ort::environment::Environment, SepError> {
    ORT_ENV
        .get_or_init(|| {
            ort::init_from(dylib)
                .map_err(|e| e.to_string())?
                .with_name("choicer-splicer")
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|e| SepError::Runtime(e.clone()))
}

pub struct Separator {
    session: ort::session::Session,
    stft: Stft,
    info: ModelInfo,
    pub used_gpu: bool,
}

impl Separator {
    pub fn load(store: &Store, info: &ModelInfo, gpu: bool) -> Result<Self, SepError> {
        let rt = store.runtime_path().ok_or(SepError::NoRuntime)?;
        let env = init_runtime(&rt)?;
        let path = store.model_path(info);
        if !path.is_file() {
            return Err(SepError::NotDownloaded(info.name.clone()));
        }
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let build = |gpu: bool| -> Result<ort::session::Session, ort::Error> {
            let mut b = ort::session::Session::builder(env)?
                .with_intra_threads(threads)
                .map_err(|e| -> ort::Error { e.into() })?;
            #[cfg(windows)]
            if gpu {
                b = b
                    .with_execution_providers([ort::ep::DirectML::default().build()])
                    .map_err(|e| -> ort::Error { e.into() })?;
            }
            let _ = gpu;
            b.commit_from_file(&path)
        };
        let (session, used_gpu) = match build(gpu) {
            Ok(s) => (s, gpu && cfg!(windows)),
            Err(e) if gpu => {
                log(&format!("GPU session failed ({e}); using the CPU"));
                (build(false)?, false)
            }
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            session,
            stft: Stft::new(info.normalized),
            info: info.clone(),
            used_gpu,
        })
    }

    pub fn info(&self) -> &ModelInfo {
        &self.info
    }

    /// Dialogue estimate for one chunk of mono audio (`x.len()` samples, any length when the
    /// model has dynamic frames, otherwise exactly the model's chunk length).
    fn chunk(&mut self, x: &[f32]) -> Result<Vec<f32>, SepError> {
        let (spec, frames) = self.stft.forward(x);
        let input = ort::value::Tensor::from_array(([1usize, 2, N_BINS, frames], spec))?;
        let outputs = self.session.run(ort::inputs![input])?;
        let (_, d) = outputs[0].try_extract_tensor::<f32>()?;
        Ok(self.stft.inverse(d, frames, x.len()))
    }

    /// Separates the dialogue from a whole mono signal, chunk by chunk with crossfades.
    /// `progress` gets 0..1 and returns false to cancel.
    pub fn dialogue(
        &mut self,
        x: &[f32],
        progress: &mut dyn FnMut(f64) -> bool,
    ) -> Result<Vec<f32>, SepError> {
        let rate = self.info.sample_rate as f64;
        let chunk = self.info.chunk_samples();
        let fade = ((self.info.fade_secs * rate) as usize)
            .min(chunk / 4)
            .max(1);
        let hop = chunk - fade;
        let n = x.len();
        let mut acc = vec![0f32; n];
        let mut wsum = vec![0f32; n];
        let starts: Vec<usize> = if n <= chunk {
            vec![0]
        } else {
            let mut v: Vec<usize> = (0..)
                .map(|k| k * hop)
                .take_while(|&s| s + chunk < n)
                .collect();
            v.push(n - chunk);
            v.dedup();
            v
        };
        let total = starts.len();
        for (ci, &s) in starts.iter().enumerate() {
            let e = (s + chunk).min(n);
            let mut seg = x[s..e].to_vec();
            if self.info.fixed_frames && seg.len() < chunk {
                seg.resize(chunk, 0.0);
            }
            let d = self.chunk(&seg)?;
            let first = ci == 0;
            let last = ci + 1 == total;
            for i in 0..(e - s) {
                let mut w = 1.0f32;
                if !first && i < fade {
                    w = 0.5 - 0.5 * (std::f32::consts::PI * (i as f32 + 0.5) / fade as f32).cos();
                }
                let from_end = (e - s) - 1 - i;
                if !last && from_end < fade {
                    w *= 0.5
                        - 0.5
                            * (std::f32::consts::PI * (from_end as f32 + 0.5) / fade as f32).cos();
                }
                acc[s + i] += d[i] * w;
                wsum[s + i] += w;
            }
            if !progress((ci + 1) as f64 / total as f64) {
                return Err(SepError::Cancelled);
            }
        }
        Ok(acc
            .iter()
            .zip(&wsum)
            .map(|(a, w)| if *w > 1e-6 { a / w } else { 0.0 })
            .collect())
    }
}

fn log(msg: &str) {
    eprintln!("[separate] {msg}");
}

// ---------------------------------------------------------------------------------------------
// Audio in/out.

/// The stereo bed filter, the mono filter for what the model hears (`None` = the bed's mid,
/// `(L+R)/2`), and how much of the dialogue estimate to take out of each bed channel.
pub fn filters(mode: SepMode, channels: u32) -> Result<(String, Option<String>, f32), SepError> {
    match mode {
        // ffmpeg's own downmix (via -ac 2) for surround sources.
        SepMode::Mid => Ok(("anull".into(), None, 1.0)),
        SepMode::Centre => {
            // Same gains as the no-centre downmix, with the centre added back at -3 dB.
            let bed = match channels {
                6 => "pan=stereo|c0=c0+0.707*c2+0.707*c4+0.5*c3|c1=c1+0.707*c2+0.707*c5+0.5*c3",
                8 => "pan=stereo|c0=c0+0.707*c2+0.5*c4+0.5*c6+0.5*c3|c1=c1+0.707*c2+0.5*c5+0.5*c7+0.5*c3",
                n => return Err(SepError::NotSurround(n)),
            };
            Ok((bed.into(), Some("pan=mono|c0=c2".into()), 0.707))
        }
    }
}

/// Decodes `file` (optionally a span of it) through `filter` to interleaved f32 at `rate`.
pub fn decode(
    ff: &FfmpegInfo,
    file: &Path,
    rate: u32,
    filter: &str,
    out_channels: u32,
    start: Option<f64>,
    dur: Option<f64>,
) -> Result<Vec<f32>, SepError> {
    let mut c = command(&ff.ffmpeg);
    c.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    if let Some(s) = start {
        c.args(["-ss", &format!("{:.6}", s.max(0.0))]);
    }
    if let Some(d) = dur {
        c.args(["-t", &format!("{d:.6}")]);
    }
    c.arg("-i").arg(file);
    c.args(["-vn", "-sn", "-dn", "-map", "0:a:0", "-af"]);
    c.arg(format!("{filter},aresample={rate}"));
    c.args(["-ac", &out_channels.to_string(), "-ar", &rate.to_string()]);
    c.args(["-f", "f32le", "pipe:1"]);
    let mut child = c
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut bytes = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut bytes)?;
    let mut err = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    let status = child.wait()?;
    if !status.success() || bytes.is_empty() {
        return Err(SepError::Decode(
            err.lines().last().unwrap_or("no audio decoded").to_string(),
        ));
    }
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect())
}

/// Writes interleaved float samples as a 32-bit float WAV.
pub fn write_wav(path: &Path, rate: u32, channels: u16, samples: &[f32]) -> std::io::Result<()> {
    let tmp = path.with_extension("part");
    {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        let data_len = (samples.len() * 4) as u32;
        let block = channels as u32 * 4;
        f.write_all(b"RIFF")?;
        f.write_all(&(36 + data_len).to_le_bytes())?;
        f.write_all(b"WAVEfmt ")?;
        f.write_all(&16u32.to_le_bytes())?;
        f.write_all(&3u16.to_le_bytes())?; // IEEE float
        f.write_all(&channels.to_le_bytes())?;
        f.write_all(&rate.to_le_bytes())?;
        f.write_all(&(rate * block).to_le_bytes())?;
        f.write_all(&(block as u16).to_le_bytes())?;
        f.write_all(&32u16.to_le_bytes())?;
        f.write_all(b"data")?;
        f.write_all(&data_len.to_le_bytes())?;
        for s in samples {
            f.write_all(&s.to_le_bytes())?;
        }
        f.flush()?;
    }
    std::fs::rename(&tmp, path)
}

/// What to separate: a span of a source file.
#[derive(Debug, Clone)]
pub struct SepJob {
    pub source: PathBuf,
    /// Start in the source (seconds) and length; `None` for the whole file.
    pub start: Option<f64>,
    pub duration: Option<f64>,
    pub channels: u32,
    pub mode: SepMode,
}

impl SepJob {
    /// Cache file name: same source, span, mode and model give the same background.
    pub fn cache_key(&self, model: &ModelInfo) -> String {
        use sha2::Digest;
        let meta = std::fs::metadata(&self.source).ok();
        let mtime = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let size = meta.map(|m| m.len()).unwrap_or(0);
        let mut h = sha2::Sha256::new();
        h.update(format!(
            "{}|{size}|{mtime}|{:?}|{:?}|{:?}|{}|{}",
            self.source.display(),
            self.start.map(|v| (v * 1000.0).round() as i64),
            self.duration.map(|v| (v * 1000.0).round() as i64),
            self.mode,
            model.id,
            model.sha256
        ));
        let d = h.finalize();
        d.iter().take(10).map(|b| format!("{b:02x}")).collect()
    }
}

/// Runs the separator for `job` and returns the background WAV path, reusing a cached one.
/// `progress(stage, fraction)` returns false to cancel.
pub fn make_background(
    ff: &FfmpegInfo,
    store: &Store,
    model: &ModelInfo,
    gpu: bool,
    job: &SepJob,
    progress: &mut dyn FnMut(&str, f64) -> bool,
) -> Result<PathBuf, SepError> {
    let cache = store.cache_dir();
    std::fs::create_dir_all(&cache)?;
    let out = cache.join(format!("bg-{}-{}.wav", model.id, job.cache_key(model)));
    if out.is_file() {
        return Ok(out);
    }
    if !progress("Reading the audio", 0.0) {
        return Err(SepError::Cancelled);
    }
    let rate = model.sample_rate;
    let (bed_f, ana_f, gain) = filters(job.mode, job.channels)?;
    let bed = decode(ff, &job.source, rate, &bed_f, 2, job.start, job.duration)?;
    let ana = match ana_f {
        Some(f) => decode(ff, &job.source, rate, &f, 1, job.start, job.duration)?,
        None => bed
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| 0.5 * (c[0] + c[1]))
            .collect(),
    };
    let n = (bed.len() / 2).min(ana.len());
    if !progress("Loading the AI model", 0.0) {
        return Err(SepError::Cancelled);
    }
    let mut sep = Separator::load(store, model, gpu)?;
    let label = if sep.used_gpu {
        "Removing voices (graphics card)"
    } else {
        "Removing voices"
    };
    let d = sep.dialogue(&ana[..n], &mut |f| progress(label, f))?;
    let mut bg = Vec::with_capacity(n * 2);
    for i in 0..n {
        bg.push(bed[2 * i] - gain * d[i]);
        bg.push(bed[2 * i + 1] - gain * d[i]);
    }
    write_wav(&out, rate, 2, &bg)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stft_round_trip_is_exact() {
        for normalized in [false, true] {
            let s = Stft::new(normalized);
            let x: Vec<f32> = (0..20_000)
                .map(|i| {
                    ((i as f32) * 0.013).sin() * 0.5
                        + ((i * 7919 % 1000) as f32 / 1000.0 - 0.5) * 0.1
                })
                .collect();
            let (spec, frames) = s.forward(&x);
            assert_eq!(frames, 1 + 20_000 / HOP);
            let y = s.inverse(&spec, frames, x.len());
            let err = x
                .iter()
                .zip(&y)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f32::max);
            assert!(err < 1e-4, "round trip error {err}");
        }
    }

    #[test]
    fn stft_matches_a_direct_dft_bin() {
        let s = Stft::new(false);
        let x: Vec<f32> = (0..4096).map(|i| (i as f32 * 0.05).sin()).collect();
        let (spec, frames) = s.forward(&x);
        // Frame 3 starts at 3*HOP - N_FFT/2 = 512 (no padding involved); check bin 10.
        let t = 3;
        let (mut re, mut im) = (0f64, 0f64);
        for k in 0..N_FFT {
            let w = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * k as f64 / N_FFT as f64).cos();
            let v = x[t * HOP - N_FFT / 2 + k] as f64 * w;
            let a = -2.0 * std::f64::consts::PI * 10.0 * k as f64 / N_FFT as f64;
            re += v * a.cos();
            im += v * a.sin();
        }
        assert!((spec[10 * frames + t] as f64 - re).abs() < 1e-2);
        assert!((spec[N_BINS * frames + 10 * frames + t] as f64 - im).abs() < 1e-2);
    }

    #[test]
    fn centre_mode_needs_surround() {
        assert!(matches!(
            filters(SepMode::Centre, 2),
            Err(SepError::NotSurround(2))
        ));
        assert_eq!(filters(SepMode::Centre, 8).unwrap().2, 0.707);
        assert_eq!(filters(SepMode::Mid, 2).unwrap().2, 1.0);
    }
}
