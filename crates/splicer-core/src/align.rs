//! Finds where a pack's scene sits inside the user's own film or clip, by matching soundtracks.
//!
//! Only audio is decoded (`-vn`), at low sample rates, and the film is streamed through an
//! FFT cross-correlation in fixed-size blocks, so memory stays at a few MB whatever the file size.
//!
//! Stages:
//! 1. Coarse: a ~12 s, band-limited 4 kHz excerpt of the pack audio is searched for across the
//!    whole source (or a window around the user's hint). Speed variants for PAL releases
//!    (25 vs 23.976 fps, pitch-shifted) are tried if the 1:1 match is weak.
//! 2. Fine: 8 s excerpts near the start and end of the scene are matched at 16 kHz in a narrow
//!    window, giving sub-millisecond offsets and the exact speed ratio.
//! 3. Check: a middle excerpt must land where start/end predict, else the pack was edited.

use crate::ffmpeg::{command, FfmpegInfo};
use rustfft::num_complex::Complex32;
use rustfft::FftPlanner;
use serde::Serialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

const COARSE_RATE: u32 = 4_000;
const FINE_RATE: u32 = 16_000;
const COARSE_FILTER: &str = "highpass=f=120,lowpass=f=1800";
const FINE_FILTER: &str = "highpass=f=120";
const COARSE_NEEDLE_S: f64 = 12.0;
const FINE_NEEDLE_S: f64 = 8.0;
/// Speed ratios tried (source seconds per pack second). 23.976/25 = PAL speed-up.
const RATIOS: [f64; 3] = [1.0, 24_000.0 / 1001.0 / 25.0, 25.0 / (24_000.0 / 1001.0)];
pub const GOOD_SCORE: f32 = 0.35;

#[derive(Debug, Clone, Serialize)]
pub struct SceneMatch {
    /// Source time (s) where pack time 0 sits. May be negative for a clip cut late.
    pub offset: f64,
    /// Source seconds per pack second.
    pub ratio: f64,
    /// 0..1 normalised correlation of the coarse match.
    pub confidence: f32,
    /// Coarse best score divided by the runner-up elsewhere (>1.5 = unambiguous).
    pub margin: f32,
    /// Suggested cut, in source seconds.
    pub start: f64,
    pub end: f64,
    pub warnings: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum AlignError {
    #[error("could not run ffmpeg: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("this pack's video has no sound, and the pack has no backing track or original line clips to match against either. Use \"Pack video\" as the source instead")]
    NoReference,
    #[error("no audio could be read from your file")]
    NoSourceAudio,
    #[error("cancelled")]
    Cancelled,
    #[error("couldn't find the scene in your file (best match {0:.0}% similar). Check it's the right film, or give a rough time hint.")]
    NotFound(f32),
}

fn spawn_decoder(
    ff: &FfmpegInfo,
    file: &Path,
    rate: u32,
    filter: &str,
    start: Option<f64>,
    dur: Option<f64>,
) -> std::io::Result<Child> {
    let mut c = command(&ff.ffmpeg);
    c.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    if let Some(s) = start {
        c.args(["-ss", &format!("{:.6}", s.max(0.0))]);
    }
    if let Some(d) = dur {
        c.args(["-t", &format!("{d:.6}")]);
    }
    c.arg("-i").arg(file);
    c.args([
        "-vn",
        "-sn",
        "-dn",
        "-map",
        "0:a:0",
        "-af",
        filter,
        "-ac",
        "1",
        "-ar",
        &rate.to_string(),
        "-f",
        "f32le",
        "pipe:1",
    ]);
    c.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

/// Decodes a (short) span of audio fully into memory.
pub fn decode(
    ff: &FfmpegInfo,
    file: &Path,
    rate: u32,
    filter: &str,
    start: Option<f64>,
    dur: Option<f64>,
) -> std::io::Result<Vec<f32>> {
    let mut child = spawn_decoder(ff, file, rate, filter, start, dur)?;
    let mut bytes = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut bytes)?;
    let _ = child.wait();
    Ok(bytes_to_f32(&bytes))
}

fn bytes_to_f32(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}

/// Best match of a needle within a haystack.
#[derive(Debug, Clone, Copy, Default)]
pub struct Hit {
    /// Sample index in the haystack where the needle starts.
    pub pos: i64,
    pub score: f32,
    /// Best score at least `exclusion` samples away from `pos`.
    pub runner_up: f32,
    /// Sub-sample refinement of `pos` (parabolic interpolation), in samples.
    pub frac: f64,
}

/// Streaming normalised cross-correlation (overlap-save).
pub struct Correlator {
    needle_len: usize,
    n: usize,
    needle_fft: Vec<Complex32>,
    needle_norm: f32,
    fft: std::sync::Arc<dyn rustfft::Fft<f32>>,
    ifft: std::sync::Arc<dyn rustfft::Fft<f32>>,
    buf: Vec<f32>,
    consumed: i64,
    best: Hit,
    exclusion: i64,
    // Per-block best candidates (pos, score) used to find the runner-up.
    cands: Vec<(i64, f32)>,
    prev_tail: Option<(i64, f32)>,
}

impl Correlator {
    pub fn new(needle: &[f32], exclusion: usize) -> Self {
        let m = needle.len().max(1);
        let n = (2 * m).next_power_of_two().max(1 << 14);
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(n);
        let ifft = planner.plan_fft_inverse(n);
        let mean = needle.iter().sum::<f32>() / m as f32;
        let mut nf: Vec<Complex32> = needle
            .iter()
            .map(|&x| Complex32::new(x - mean, 0.0))
            .collect();
        nf.resize(n, Complex32::new(0.0, 0.0));
        let needle_norm = nf.iter().map(|c| c.re * c.re).sum::<f32>().sqrt();
        fft.process(&mut nf);
        for c in nf.iter_mut() {
            *c = c.conj();
        }
        Self {
            needle_len: m,
            n,
            needle_fft: nf,
            needle_norm,
            fft,
            ifft,
            buf: Vec::with_capacity(n),
            consumed: 0,
            best: Hit {
                pos: 0,
                score: f32::MIN,
                runner_up: 0.0,
                frac: 0.0,
            },
            exclusion: exclusion as i64,
            cands: Vec::new(),
            prev_tail: None,
        }
    }

    fn step(&self) -> usize {
        self.n - self.needle_len + 1
    }

    pub fn push(&mut self, samples: &[f32]) {
        let mut rest = samples;
        while !rest.is_empty() {
            let take = (self.n - self.buf.len()).min(rest.len());
            self.buf.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.buf.len() == self.n {
                self.process_block(self.step());
                let s = self.step();
                self.buf.drain(..s);
                self.consumed += s as i64;
            }
        }
    }

    pub fn finish(mut self) -> Hit {
        if self.buf.len() >= self.needle_len {
            let valid = self.buf.len() - self.needle_len + 1;
            self.process_block(valid);
        }
        let best = self.best;
        let runner = self
            .cands
            .iter()
            .filter(|(p, _)| (p - best.pos).abs() > self.exclusion)
            .map(|c| c.1)
            .fold(0.0f32, f32::max);
        Hit {
            runner_up: runner,
            ..best
        }
    }

    fn process_block(&mut self, valid: usize) {
        let n = self.n;
        let m = self.needle_len;
        let len = self.buf.len();
        let mut x: Vec<Complex32> = self.buf.iter().map(|&v| Complex32::new(v, 0.0)).collect();
        x.resize(n, Complex32::new(0.0, 0.0));
        // Prefix sums for the window mean/energy (normalisation).
        let mut ps = vec![0f64; len + 1];
        let mut ps2 = vec![0f64; len + 1];
        for (i, &v) in self.buf.iter().enumerate() {
            ps[i + 1] = ps[i] + v as f64;
            ps2[i + 1] = ps2[i] + (v as f64) * (v as f64);
        }
        self.fft.process(&mut x);
        for (a, b) in x.iter_mut().zip(&self.needle_fft) {
            *a *= *b;
        }
        self.ifft.process(&mut x);
        let scale = 1.0 / n as f32;
        let score_at = |lag: usize| -> f32 {
            if lag + m > len {
                return 0.0;
            }
            let s = ps[lag + m] - ps[lag];
            let e = ps2[lag + m] - ps2[lag] - s * s / m as f64;
            if e <= 1e-9 || self.needle_norm <= 1e-9 {
                return 0.0;
            }
            // Needle is zero-mean, so the window's mean drops out of the dot product.
            (x[lag].re * scale) / (self.needle_norm * (e.sqrt() as f32))
        };
        let mut blk_best = (0usize, f32::MIN);
        for lag in 0..valid.min(len) {
            let sc = score_at(lag);
            if sc > blk_best.1 {
                blk_best = (lag, sc);
            }
        }
        if blk_best.1 > f32::MIN {
            let pos = self.consumed + blk_best.0 as i64;
            self.cands.push((pos, blk_best.1));
            if let Some(t) = self.prev_tail.take() {
                self.cands.push(t);
            }
            if blk_best.1 > self.best.score {
                // Parabolic interpolation around the peak.
                let l = blk_best.0;
                let frac = if l > 0 && l + 1 < valid {
                    let (a, b, c) = (
                        score_at(l - 1) as f64,
                        blk_best.1 as f64,
                        score_at(l + 1) as f64,
                    );
                    let d = a - 2.0 * b + c;
                    if d.abs() > 1e-12 {
                        (0.5 * (a - c) / d).clamp(-0.5, 0.5)
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                self.best = Hit {
                    pos,
                    score: blk_best.1,
                    runner_up: 0.0,
                    frac,
                };
            }
        }
        // Also remember a second local peak in this block, away from the block best,
        // so a single long block can still report an ambiguous runner-up.
        let mut second = (0usize, 0f32);
        for lag in (0..valid.min(len)).step_by(4) {
            if (lag as i64 - blk_best.0 as i64).abs() > self.exclusion {
                let sc = score_at(lag);
                if sc > second.1 {
                    second = (lag, sc);
                }
            }
        }
        if second.1 > 0.0 {
            self.prev_tail = Some((self.consumed + second.0 as i64, second.1));
        }
    }
}

/// One-shot search of `needle` in an in-memory `hay`.
pub fn search(needle: &[f32], hay: &[f32], exclusion: usize) -> Hit {
    let mut c = Correlator::new(needle, exclusion);
    c.push(hay);
    c.finish()
}

/// Most "active" (highest RMS) window of `len` samples whose start lies in `[from, to)`.
fn active_window(x: &[f32], len: usize, from: usize, to: usize) -> usize {
    if x.len() <= len {
        return 0;
    }
    let to = to.min(x.len() - len).max(from.min(x.len() - len));
    let from = from.min(to);
    let hop = (len / 8).max(1);
    let mut best = (from, -1.0f64);
    let mut s = from;
    while s <= to {
        let e: f64 = x[s..s + len].iter().map(|&v| (v as f64) * (v as f64)).sum();
        if e > best.1 {
            best = (s, e);
        }
        s += hop;
    }
    best.0
}

/// Resamples by linear interpolation so the needle lasts `ratio` times as long.
fn stretch(x: &[f32], ratio: f64) -> Vec<f32> {
    if (ratio - 1.0).abs() < 1e-9 {
        return x.to_vec();
    }
    let out_len = (x.len() as f64 * ratio).round() as usize;
    (0..out_len)
        .map(|i| {
            let src = i as f64 / ratio;
            let j = src.floor() as usize;
            let f = (src - j as f64) as f32;
            let a = x.get(j).copied().unwrap_or(0.0);
            let b = x.get(j + 1).copied().unwrap_or(a);
            a + (b - a) * f
        })
        .collect()
}

/// What the pack's scene sounds like, for matching against the user's file.
///
/// Normally the pack video's own soundtrack. Some packs ship a silent video (the game plays
/// the backing track and the original line clips over it instead), so the soundtrack is then
/// rebuilt from those: backing track plus every line clip at its `dub_timestamps`.
#[derive(Debug, Clone, Default)]
pub struct Reference {
    pub video: Option<PathBuf>,
    pub backing: Option<PathBuf>,
    /// Original line clips and the pack times (s) each plays at.
    pub lines: Vec<(PathBuf, Vec<f64>)>,
    /// Pack video length (s), so a rebuilt soundtrack lasts as long as the video.
    pub duration: Option<f64>,
}

impl Reference {
    pub fn from_pack(pack: &crate::game::Pack, video_duration: Option<f64>) -> Self {
        Reference {
            video: pack.video.clone(),
            backing: pack.backing.clone(),
            lines: crate::game::pack_line_clips(&pack.dir),
            duration: video_duration,
        }
    }

    /// Just a media file's own audio (tests, or a source used as a reference).
    pub fn file(p: &Path) -> Self {
        Reference {
            video: Some(p.to_path_buf()),
            ..Default::default()
        }
    }
}

/// Below this RMS (about -80 dBFS) a soundtrack counts as silent.
const SILENT_RMS: f64 = 1e-4;

fn usable(x: &[f32], rate: u32) -> bool {
    if x.len() < rate as usize * 2 {
        return false;
    }
    let e: f64 = x.iter().map(|&v| (v as f64) * (v as f64)).sum();
    (e / x.len() as f64).sqrt() >= SILENT_RMS
}

/// Decodes the reference soundtrack at `rate`. Returns it and whether it had to be rebuilt.
pub fn reference_audio(
    ff: &FfmpegInfo,
    r: &Reference,
    rate: u32,
    filter: &str,
) -> Result<(Vec<f32>, bool), AlignError> {
    if let Some(v) = &r.video {
        let x = decode(ff, v, rate, filter, None, None)?;
        if usable(&x, rate) {
            return Ok((x, false));
        }
    }
    let mut out: Vec<f32> = match &r.backing {
        Some(b) => decode(ff, b, rate, filter, None, None)?,
        None => Vec::new(),
    };
    // Line clips are decoded a few at a time; each is short.
    for group in r.lines.chunks(8) {
        let decoded: Vec<std::io::Result<Vec<f32>>> = std::thread::scope(|s| {
            let hs: Vec<_> = group
                .iter()
                .map(|(p, _)| s.spawn(move || decode(ff, p, rate, filter, None, None)))
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for ((_, times), clip) in group.iter().zip(decoded) {
            let clip = clip?;
            for &t in times {
                let at = (t * rate as f64).round() as usize;
                if out.len() < at + clip.len() {
                    out.resize(at + clip.len(), 0.0);
                }
                for (o, c) in out[at..at + clip.len()].iter_mut().zip(&clip) {
                    *o += c;
                }
            }
        }
    }
    if let Some(d) = r.duration {
        out.resize((d * rate as f64).round() as usize, 0.0);
    }
    if usable(&out, rate) {
        Ok((out, true))
    } else {
        Err(AlignError::NoReference)
    }
}

pub struct FindOptions<'a> {
    /// Rough location in the source (seconds) to search around first.
    pub hint: Option<f64>,
    /// Half-width of the hint window, seconds.
    pub hint_window: f64,
    pub source_duration: Option<f64>,
    pub cancel: &'a AtomicBool,
    pub progress: &'a (dyn Fn(f64, &str) + Sync),
}

/// Locates the pack's scene in `source`.
pub fn find_scene(
    ff: &FfmpegInfo,
    reference: &Reference,
    source: &Path,
    opts: &FindOptions,
) -> Result<SceneMatch, AlignError> {
    let cancelled = || opts.cancel.load(Ordering::Relaxed);
    (opts.progress)(0.0, "Reading the pack's audio");
    let (ref_c, rebuilt) = reference_audio(ff, reference, COARSE_RATE, COARSE_FILTER)?;
    let (ref_f, _) = reference_audio(ff, reference, FINE_RATE, FINE_FILTER)?;
    let pack_len = ref_f.len() as f64 / FINE_RATE as f64;

    // ---- Coarse ----
    let nlen = ((COARSE_NEEDLE_S * COARSE_RATE as f64) as usize).min(ref_c.len());
    let n_start = active_window(&ref_c, nlen, 0, ref_c.len());
    let needle = &ref_c[n_start..n_start + nlen];
    let needle_t = n_start as f64 / COARSE_RATE as f64;

    let (base, span) = match opts.hint {
        Some(h) => {
            let s = (h - opts.hint_window).max(0.0);
            (s, Some(opts.hint_window * 2.0 + pack_len))
        }
        None => (0.0, None),
    };
    let total = span.or(opts.source_duration).unwrap_or(0.0);

    let mut variants: Vec<(f64, Correlator)> = RATIOS
        .iter()
        .map(|&r| {
            (
                r,
                Correlator::new(&stretch(needle, r), COARSE_RATE as usize * 2),
            )
        })
        .collect();

    (opts.progress)(0.02, "Listening through your file");
    let mut child = spawn_decoder(ff, source, COARSE_RATE, COARSE_FILTER, Some(base), span)
        .map_err(AlignError::Spawn)?;
    let mut out = child.stdout.take().unwrap();
    let mut chunk = vec![0u8; 4 * COARSE_RATE as usize * 4]; // 4 s
    let mut carry: Vec<u8> = Vec::new();
    let mut read_samples: u64 = 0;
    loop {
        if cancelled() {
            let _ = child.kill();
            return Err(AlignError::Cancelled);
        }
        let k = out.read(&mut chunk)?;
        if k == 0 {
            break;
        }
        carry.extend_from_slice(&chunk[..k]);
        let usable = carry.len() / 4 * 4;
        let samples = bytes_to_f32(&carry[..usable]);
        carry.drain(..usable);
        read_samples += samples.len() as u64;
        for (_, c) in variants.iter_mut() {
            c.push(&samples);
        }
        if total > 0.0 {
            let f = read_samples as f64 / COARSE_RATE as f64 / total;
            (opts.progress)(0.02 + 0.78 * f.min(1.0), "Listening through your file");
        }
    }
    let _ = child.wait();
    if read_samples < nlen as u64 {
        return Err(AlignError::NoSourceAudio);
    }
    let (ratio0, hit) = variants
        .into_iter()
        .map(|(r, c)| (r, c.finish()))
        .max_by(|a, b| a.1.score.total_cmp(&b.1.score))
        .unwrap();
    let margin = if hit.runner_up > 0.0 {
        hit.score / hit.runner_up
    } else {
        99.0
    };
    if hit.score < GOOD_SCORE * 0.6 {
        return Err(AlignError::NotFound(hit.score.max(0.0) * 100.0));
    }
    let src_needle_t = base + (hit.pos as f64 + hit.frac) / COARSE_RATE as f64;
    let mut offset = src_needle_t - needle_t * ratio0;
    let mut ratio = ratio0;
    let mut warnings = Vec::new();
    if rebuilt {
        warnings.push(
            "This pack's video has no sound, so the scene was matched using its backing track and original lines instead."
                .into(),
        );
    }
    if hit.score < GOOD_SCORE {
        warnings.push(format!(
            "Weak match ({:.0}% similar). Please check the preview before rendering.",
            hit.score * 100.0
        ));
    }
    if margin < 1.5 {
        warnings.push(
            "The scene's audio appears in more than one place; double-check the start time.".into(),
        );
    }

    // ---- Fine (start + end) ----
    (opts.progress)(0.82, "Fine-tuning to the exact frame");
    let flen = ((FINE_NEEDLE_S * FINE_RATE as f64) as usize).min(ref_f.len());
    let third = ref_f.len() / 3;
    let a0 = active_window(&ref_f, flen, 0, third.max(1));
    let b0 = active_window(
        &ref_f,
        flen,
        ref_f.len().saturating_sub(third + flen),
        ref_f.len(),
    );
    let fine_at = |pack_s: usize,
                   ratio: f64,
                   offset: f64,
                   window: f64|
     -> Result<Option<(f64, f32)>, AlignError> {
        if cancelled() {
            return Err(AlignError::Cancelled);
        }
        let t = pack_s as f64 / FINE_RATE as f64;
        let needle = stretch(&ref_f[pack_s..pack_s + flen], ratio);
        let predicted = offset + t * ratio;
        let start = predicted - window;
        let lead = if start < 0.0 { -start } else { 0.0 };
        let hay = decode(
            ff,
            source,
            FINE_RATE,
            FINE_FILTER,
            Some(start.max(0.0)),
            Some(FINE_NEEDLE_S * ratio + 2.0 * window - lead),
        )?;
        if hay.len() < needle.len() {
            return Ok(None);
        }
        let h = search(&needle, &hay, FINE_RATE as usize / 10);
        let found = start.max(0.0) + (h.pos as f64 + h.frac) / FINE_RATE as f64;
        Ok(Some((found - t * ratio, h.score)))
    };
    if let Some((o, s)) = fine_at(a0, ratio, offset, 0.6)? {
        if s >= GOOD_SCORE * 0.6 {
            offset = o;
        }
    }
    let (ta, tb) = (a0 as f64 / FINE_RATE as f64, b0 as f64 / FINE_RATE as f64);
    if tb - ta > 10.0 {
        (opts.progress)(0.9, "Checking the speed matches");
        if let Some((ob, s)) = fine_at(b0, ratio, offset, 1.5)? {
            if s >= GOOD_SCORE * 0.6 {
                // offset_b = offset + tb*ratio_true - tb*ratio  =>  solve for the true ratio.
                let src_a = offset + ta * ratio;
                let src_b = ob + tb * ratio;
                let r = (src_b - src_a) / (tb - ta);
                if (r - 1.0).abs() < 2e-4 {
                    ratio = 1.0;
                } else if (r - ratio).abs() < 0.01 {
                    ratio = r;
                }
                offset = src_a - ta * ratio;
            } else {
                warnings.push(
                    "Couldn't confirm the end of the scene; the timing may drift slightly.".into(),
                );
            }
        }
        // ---- Middle consistency check ----
        let mid = active_window(&ref_f, flen, third, (2 * third).max(third + 1));
        if let Some((om, s)) = fine_at(mid, ratio, offset, 1.0)? {
            if s >= GOOD_SCORE * 0.6 && (om - offset).abs() > 0.08 {
                warnings.push(format!(
                    "The middle of the scene is {:.2}s off from the start and end. The pack's clip may be edited, so some lines could be slightly out of sync.",
                    om - offset
                ));
            }
        }
    }
    if (ratio - 1.0).abs() > 1e-3 {
        warnings.push(format!(
            "Your source runs at a different speed ({:.2}%), likely a PAL release. Timings were scaled to match.",
            (1.0 / ratio - 1.0) * 100.0
        ));
    }
    (opts.progress)(1.0, "Done");
    let start = offset.max(0.0);
    let end = offset + pack_len * ratio;
    Ok(SceneMatch {
        offset,
        ratio,
        confidence: hit.score.clamp(0.0, 1.0),
        margin,
        start,
        end: opts.source_duration.map_or(end, |d| end.min(d)),
        warnings,
    })
}

/// Formats seconds as `HH:MM:SS.mmm`.
pub fn timecode(s: f64) -> String {
    let neg = s < 0.0;
    let ms_total = (s.abs() * 1000.0).round() as u64;
    let (h, rem) = (ms_total / 3_600_000, ms_total % 3_600_000);
    let (m, rem) = (rem / 60_000, rem % 60_000);
    let (sec, ms) = (rem / 1000, rem % 1000);
    format!(
        "{}{h:02}:{m:02}:{sec:02}.{ms:03}",
        if neg { "-" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s as f32 / u32::MAX as f32) - 0.5
            })
            .collect()
    }

    /// A pack whose video is silent is matched from its backing track plus line clips.
    #[test]
    fn rebuilds_reference_from_backing_and_lines() {
        let Some(ff) = crate::ffmpeg::locate(None) else {
            eprintln!("ffmpeg not found; skipping");
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let gen = |args: &str, out: &str| {
            let ok = command(&ff.ffmpeg)
                .args(["-v", "error", "-y", "-f", "lavfi", "-i", args])
                .arg(tmp.path().join(out))
                .status()
                .unwrap()
                .success();
            assert!(ok, "ffmpeg failed making {out}");
        };
        gen("anullsrc=r=44100:cl=stereo:d=6", "silent.wav");
        gen("anoisesrc=c=pink:a=0.1:d=6:r=44100", "backing.wav");
        gen("sine=f=600:d=1:r=44100", "line.wav");
        let silent = Reference::file(&tmp.path().join("silent.wav"));
        assert!(matches!(
            reference_audio(&ff, &silent, FINE_RATE, FINE_FILTER),
            Err(AlignError::NoReference)
        ));
        let r = Reference {
            backing: Some(tmp.path().join("backing.wav")),
            lines: vec![(tmp.path().join("line.wav"), vec![2.0])],
            duration: Some(6.0),
            ..silent
        };
        let (x, rebuilt) = reference_audio(&ff, &r, FINE_RATE, "anull").unwrap();
        assert!(rebuilt);
        assert_eq!(x.len(), 6 * FINE_RATE as usize);
        // The tone sits on top of the noise from 2 s to 3 s only.
        let rms = |a: f64, b: f64| {
            let s = &x[(a * FINE_RATE as f64) as usize..(b * FINE_RATE as f64) as usize];
            (s.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / s.len() as f64).sqrt()
        };
        assert!(rms(2.1, 2.9) > rms(0.5, 1.5) * 2.0);
        let r = Reference { backing: None, ..r };
        assert!(reference_audio(&ff, &r, FINE_RATE, "anull").unwrap().1);
    }

    #[test]
    fn finds_offset_in_stream() {
        let hay = noise(400_000, 7);
        let needle = hay[123_456..123_456 + 20_000].to_vec();
        let mut c = Correlator::new(&needle, 1000);
        for ch in hay.chunks(7_777) {
            c.push(ch);
        }
        let h = c.finish();
        assert_eq!(h.pos, 123_456);
        assert!(h.score > 0.99, "score {}", h.score);
        assert!(h.runner_up < 0.1);
    }

    #[test]
    fn finds_offset_with_noise_and_gain() {
        let hay = noise(200_000, 3);
        let extra = noise(200_000, 99);
        let mixed: Vec<f32> = hay
            .iter()
            .zip(&extra)
            .map(|(a, b)| 0.3 * a + 0.1 * b)
            .collect();
        let needle = hay[50_000..62_000].to_vec();
        let h = search(&needle, &mixed, 500);
        assert_eq!(h.pos, 50_000);
        assert!(h.score > 0.8);
    }

    #[test]
    fn tc() {
        assert_eq!(timecode(4323.4171), "01:12:03.417");
        assert_eq!(timecode(-0.5), "-00:00:00.500");
    }
}
