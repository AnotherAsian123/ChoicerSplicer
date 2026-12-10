//! Finds speech in a clean dialogue track (a film's centre channel, or the dialogue stem from
//! the AI separator). Because music and effects are already mostly gone, a level detector with
//! an adaptive noise floor and hysteresis is reliable here, needs no model download, and runs
//! in milliseconds. It also keeps the 10 ms loudness envelope, which the line cutter uses to
//! find pauses and the quietest point to cut at.

use serde::{Deserialize, Serialize};

/// Analysis rate: 100 frames per second.
pub const HOP_SECS: f64 = 0.01;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct VadSettings {
    /// Speech must rise this far above the noise floor (dB).
    pub above_floor_db: f32,
    /// ...and be no more than this far below the loud end of the dialogue (dB).
    pub below_peak_db: f32,
    /// Hysteresis: once speaking, stay "on" until this many dB under the on-threshold.
    pub hysteresis_db: f32,
    /// Gaps shorter than this are bridged (seconds).
    pub min_gap: f64,
    /// Regions shorter than this are dropped (seconds).
    pub min_speech: f64,
    /// Padding added to both ends of every region (seconds).
    pub pad: f64,
}

impl Default for VadSettings {
    fn default() -> Self {
        Self {
            above_floor_db: 12.0,
            below_peak_db: 32.0,
            hysteresis_db: 6.0,
            min_gap: 0.25,
            min_speech: 0.12,
            pad: 0.05,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeechMap {
    /// Loudness in dBFS per 10 ms frame.
    pub db: Vec<f32>,
    pub threshold_db: f32,
    pub floor_db: f32,
    /// Speech regions in seconds, sorted, non-overlapping.
    pub regions: Vec<(f64, f64)>,
    /// What found the regions.
    #[serde(default)]
    pub detector: Detector,
    /// Silero's speech probability per 10 ms frame, when it ran.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prob: Vec<f32>,
    /// The level detector's regions, kept when Silero replaced them: Silero can miss lines
    /// shouted over loud music, so text-guided placement looks at both.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub level_regions: Vec<(f64, f64)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Detector {
    /// The built-in level detector.
    #[default]
    Level,
    /// Silero VAD.
    Silero,
}

impl SpeechMap {
    pub fn duration(&self) -> f64 {
        self.db.len() as f64 * HOP_SECS
    }

    pub fn frame(t: f64) -> usize {
        (t / HOP_SECS).floor().max(0.0) as usize
    }

    /// Loudness at a time (dBFS), or -120 outside the track.
    pub fn level(&self, t: f64) -> f32 {
        self.db.get(Self::frame(t)).copied().unwrap_or(-120.0)
    }

    /// A copy whose regions also include the level detector's (see `level_regions`).
    pub fn with_level_regions(&self) -> SpeechMap {
        let mut m = self.clone();
        if m.level_regions.is_empty() {
            return m;
        }
        let mut all: Vec<(f64, f64)> = m.regions.iter().chain(&m.level_regions).copied().collect();
        all.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut merged: Vec<(f64, f64)> = Vec::new();
        for r in all {
            match merged.last_mut() {
                Some(last) if r.0 <= last.1 => last.1 = last.1.max(r.1),
                _ => merged.push(r),
            }
        }
        m.regions = merged;
        m
    }

    /// Whether time `t` is inside a speech region.
    pub fn is_speech(&self, t: f64) -> bool {
        self.regions.iter().any(|&(a, b)| t >= a && t < b)
    }

    /// The quietest frame centre within `t ± radius`, ties going to the one nearest `t`.
    pub fn quietest_near(&self, t: f64, radius: f64) -> f64 {
        let lo = Self::frame((t - radius).max(0.0));
        let hi = Self::frame(t + radius).min(self.db.len().saturating_sub(1));
        if self.db.is_empty() || lo > hi {
            return t;
        }
        let mut best = (f32::MAX, f64::MAX, t);
        for (i, &level) in self.db.iter().enumerate().take(hi + 1).skip(lo) {
            let c = (i as f64 + 0.5) * HOP_SECS;
            let key = (level, (c - t).abs());
            if key.0 < best.0 - 0.5 || ((key.0 - best.0).abs() <= 0.5 && key.1 < best.1) {
                best = (key.0, key.1, c);
            }
        }
        best.2
    }

    /// Pauses inside `[a, b]`: `(centre, depth_db, length)` for each run of frames at least
    /// `min_len` long whose smoothed level is under the speech threshold, deepest first.
    pub fn pauses_within(&self, a: f64, b: f64, min_len: f64) -> Vec<(f64, f32, f64)> {
        let lo = Self::frame(a);
        let hi = Self::frame(b).min(self.db.len());
        let sm = smooth(&self.db[lo.min(hi)..hi], 3);
        let thr = self.threshold_db;
        let mut out = Vec::new();
        let mut i = 0;
        while i < sm.len() {
            if sm[i] < thr {
                let s = i;
                let mut min = sm[i];
                while i < sm.len() && sm[i] < thr {
                    min = min.min(sm[i]);
                    i += 1;
                }
                let len = (i - s) as f64 * HOP_SECS;
                // Only pauses with speech on both sides.
                if len >= min_len && s > 0 && i < sm.len() {
                    let centre = (lo + s) as f64 * HOP_SECS + len / 2.0;
                    out.push((centre, thr - min, len));
                }
            } else {
                i += 1;
            }
        }
        out.sort_by(|x, y| {
            (y.1 as f64 * y.2)
                .partial_cmp(&(x.1 as f64 * x.2))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out
    }
}

/// Moving average over `±r` frames.
fn smooth(x: &[f32], r: usize) -> Vec<f32> {
    let n = x.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let a = i.saturating_sub(r);
        let b = (i + r + 1).min(n);
        out.push(x[a..b].iter().sum::<f32>() / (b - a) as f32);
    }
    out
}

fn percentile(sorted: &[f32], p: f64) -> f32 {
    if sorted.is_empty() {
        return -120.0;
    }
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i]
}

/// Builds the loudness envelope of mono `samples` at `rate`.
pub fn envelope(samples: &[f32], rate: u32) -> Vec<f32> {
    let hop = ((rate as f64) * HOP_SECS).round().max(1.0) as usize;
    let win = hop * 2; // 20 ms window, 10 ms hop
    let frames = samples.len().div_ceil(hop);
    (0..frames)
        .map(|f| {
            let a = (f * hop).saturating_sub(hop / 2);
            let b = (a + win).min(samples.len());
            if b <= a {
                return -120.0;
            }
            let e: f64 = samples[a..b].iter().map(|&s| (s as f64) * (s as f64)).sum();
            let rms = (e / (b - a) as f64).sqrt();
            (20.0 * rms.max(1e-6).log10()) as f32
        })
        .collect()
}

/// Detects speech in mono `samples` (any rate; 16 kHz is plenty).
pub fn detect(samples: &[f32], rate: u32, s: &VadSettings) -> SpeechMap {
    let db = envelope(samples, rate);
    detect_from_envelope(db, s)
}

pub fn detect_from_envelope(db: Vec<f32>, s: &VadSettings) -> SpeechMap {
    let mut sorted: Vec<f32> = db.iter().copied().filter(|v| *v > -119.0).collect();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let floor = percentile(&sorted, 0.10).max(-90.0);
    let peak = percentile(&sorted, 0.98);
    let on = (floor + s.above_floor_db)
        .max(peak - s.below_peak_db)
        .max(-60.0);
    let off = on - s.hysteresis_db;
    let sm = smooth(&db, 1);

    let mut raw: Vec<(f64, f64)> = Vec::new();
    let mut active: Option<usize> = None;
    for (i, &v) in sm.iter().enumerate() {
        match active {
            None if v >= on => active = Some(i),
            Some(st) if v < off => {
                raw.push((st as f64 * HOP_SECS, i as f64 * HOP_SECS));
                active = None;
            }
            _ => {}
        }
    }
    if let Some(st) = active {
        raw.push((st as f64 * HOP_SECS, sm.len() as f64 * HOP_SECS));
    }
    let regions = tidy_regions(raw, db.len() as f64 * HOP_SECS, s);
    SpeechMap {
        db,
        threshold_db: on,
        floor_db: floor,
        regions,
        detector: Detector::Level,
        prob: Vec::new(),
        level_regions: Vec::new(),
    }
}

/// Bridges short gaps, drops blips and pads raw regions.
fn tidy_regions(raw: Vec<(f64, f64)>, dur: f64, s: &VadSettings) -> Vec<(f64, f64)> {
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for r in raw {
        match merged.last_mut() {
            Some(last) if r.0 - last.1 < s.min_gap => last.1 = r.1,
            _ => merged.push(r),
        }
    }
    let mut regions: Vec<(f64, f64)> = merged
        .into_iter()
        .filter(|(a, b)| b - a >= s.min_speech)
        .map(|(a, b)| ((a - s.pad).max(0.0), (b + s.pad).min(dur)))
        .collect();
    // Padding can make neighbours touch.
    let mut i = 1;
    while i < regions.len() {
        if regions[i].0 <= regions[i - 1].1 {
            regions[i - 1].1 = regions[i].1;
            regions.remove(i);
        } else {
            i += 1;
        }
    }
    regions
}

/// How much the level swings within ±0.15 s, 0..1 (20 dB = 1). Speech comes in syllables,
/// so it swings hard; a held note, a choir or a rumble barely moves. This tells shouted lines
/// from loud music when both are about as loud.
pub fn modulation(db: &[f32]) -> Vec<f32> {
    const W: usize = 15;
    let n = db.len();
    (0..n)
        .map(|i| {
            let s = &db[i.saturating_sub(W)..(i + W + 1).min(n)];
            let hi = s.iter().copied().fold(f32::MIN, f32::max);
            let lo = s.iter().copied().fold(f32::MAX, f32::min);
            ((hi - lo) / 20.0).clamp(0.0, 1.0)
        })
        .collect()
}

/// Replaces the regions with ones from per-frame speech probabilities (Silero), keeping the
/// loudness envelope for cutting. Uses Silero's own hysteresis: on at `on`, off below
/// `on - 0.15`. Region edges are then pulled in to where the dialogue is actually audible,
/// since a 32 ms frame is coarser than the 10 ms envelope.
pub fn apply_probabilities(
    map: &mut SpeechMap,
    probs: &[f32],
    frame_secs: f64,
    on: f32,
    s: &VadSettings,
) {
    let off = (on - 0.15).max(0.01);
    let mut raw: Vec<(f64, f64)> = Vec::new();
    let mut active: Option<usize> = None;
    for (i, &p) in probs.iter().enumerate() {
        match active {
            None if p >= on => active = Some(i),
            Some(st) if p < off => {
                raw.push((st as f64 * frame_secs, i as f64 * frame_secs));
                active = None;
            }
            _ => {}
        }
    }
    if let Some(st) = active {
        raw.push((st as f64 * frame_secs, probs.len() as f64 * frame_secs));
    }
    let dur = map.duration().max(probs.len() as f64 * frame_secs);

    // Tighten each edge by up to 0.1 s (Silero tends to switch off a few frames late) to the
    // first/last 10 ms that is audibly above the noise floor.
    let quiet = map.floor_db + 6.0;
    let reach = 0.1;
    let raw = raw
        .into_iter()
        .map(|(a, b)| {
            let mut a2 = a;
            while a2 < (a + reach).min(b) && map.level(a2) < quiet {
                a2 += HOP_SECS;
            }
            let mut b2 = b;
            while b2 > (b - reach).max(a2) && map.level(b2 - HOP_SECS) < quiet {
                b2 -= HOP_SECS;
            }
            (a2, b2)
        })
        .collect::<Vec<_>>();
    map.level_regions = std::mem::take(&mut map.regions);
    map.regions = tidy_regions(raw, dur, s);
    map.detector = Detector::Silero;
    map.prob = (0..map.db.len())
        .map(|i| {
            let k = ((i as f64 + 0.5) * HOP_SECS / frame_secs) as usize;
            probs
                .get(k.min(probs.len().saturating_sub(1)))
                .copied()
                .unwrap_or(0.0)
        })
        .collect();
}

/// Min/max peaks per `bucket` samples, for drawing a waveform.
pub fn peaks(samples: &[f32], bucket: usize) -> Vec<(f32, f32)> {
    samples
        .chunks(bucket.max(1))
        .map(|c| {
            c.iter()
                .fold((0f32, 0f32), |(lo, hi), &v| (lo.min(v), hi.max(v)))
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Speech-like bursts (a modulated tone) over quiet noise at 16 kHz.
    pub fn synth(spans: &[(f64, f64)], total: f64) -> Vec<f32> {
        let rate = 16_000.0;
        let n = (total * rate) as usize;
        let mut seed = 12345u32;
        (0..n)
            .map(|i| {
                let t = i as f64 / rate;
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = ((seed >> 8) as f32 / 16_777_216.0 - 0.5) * 0.002;
                let on = spans.iter().any(|&(a, b)| t >= a && t < b);
                let v = if on {
                    let syl = 0.6 + 0.4 * (t * 2.0 * std::f64::consts::PI * 4.0).sin().abs();
                    (0.3 * syl * (t * 2.0 * std::f64::consts::PI * 180.0).sin()) as f32
                } else {
                    0.0
                };
                v + noise
            })
            .collect()
    }

    #[test]
    fn finds_bursts_and_bridges_short_gaps() {
        let x = synth(&[(1.0, 2.0), (2.1, 3.0), (5.0, 6.5)], 8.0);
        let m = detect(&x, 16_000, &VadSettings::default());
        assert_eq!(m.regions.len(), 2, "{:?}", m.regions);
        let (a, b) = m.regions[0];
        assert!((a - 1.0).abs() < 0.1 && (b - 3.0).abs() < 0.1, "{a} {b}");
        let (a, b) = m.regions[1];
        assert!((a - 5.0).abs() < 0.1 && (b - 6.5).abs() < 0.1, "{a} {b}");
        assert!(m.is_speech(1.5) && !m.is_speech(4.0));
    }

    #[test]
    fn finds_pauses_and_quiet_points() {
        let x = synth(&[(1.0, 2.0), (2.5, 4.0)], 5.0);
        let m = detect(&x, 16_000, &VadSettings::default());
        let p = m.pauses_within(1.0, 4.0, 0.2);
        assert_eq!(p.len(), 1);
        assert!((p[0].0 - 2.25).abs() < 0.08, "{:?}", p);
        let q = m.quietest_near(2.05, 0.1);
        assert!(q > 2.0 && q < 2.2, "{q}");
    }

    #[test]
    fn peaks_cover_the_signal() {
        let p = peaks(&[0.1, -0.5, 0.2, 0.9], 2);
        assert_eq!(p, vec![(-0.5, 0.1), (0.0, 0.9)]);
    }

    #[test]
    fn silero_probabilities_replace_the_regions() {
        // Two real bursts; a loud non-speech noise at 6-7 s that the level detector takes.
        let audio = synth(&[(1.0, 2.5), (4.0, 5.0), (6.0, 7.0)], 8.0);
        let s = VadSettings::default();
        let mut map = detect(&audio, 16_000, &s);
        assert_eq!(map.regions.len(), 3);
        let fs = 0.032;
        let probs: Vec<f32> = (0..250)
            .map(|i| {
                let t = i as f64 * fs;
                // Silero says speech for 0.95-2.6 s (a frame early/late) and 4.0-5.0 s, with a
                // brief dip to 0.4 (above the off threshold) in the middle of the second.
                if (0.95..2.6).contains(&t) {
                    0.9
                } else if (4.0..5.0).contains(&t) {
                    if (4.4..4.5).contains(&t) {
                        0.4
                    } else {
                        0.8
                    }
                } else {
                    0.05
                }
            })
            .collect();
        apply_probabilities(&mut map, &probs, fs, 0.5, &s);
        assert_eq!(map.detector, Detector::Silero);
        assert_eq!(map.regions.len(), 2, "{:?}", map.regions);
        let (a, b) = map.regions[0];
        // Edges are pulled in towards the audible speech (1.0-2.5 s), then padded.
        assert!(
            (a - 0.95).abs() < 0.03 && (b - 2.55).abs() < 0.04,
            "{a} {b}"
        );
        assert!(!map.is_speech(6.5));
    }
}
