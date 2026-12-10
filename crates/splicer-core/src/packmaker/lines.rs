//! Turns placed dialogue into game-sized lines: one speaker each, no longer than the game's
//! recommended 6 seconds, split at real pauses, padded a little and cut at quiet points.

use super::place::Placed;
use super::speech::SpeechMap;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CutSettings {
    /// Longest line (seconds). The dub pack guide asks for under 6.
    pub max_len: f64,
    /// Shortest piece a split may leave (seconds).
    pub min_piece: f64,
    /// Lead-in and tail added around the speech (seconds).
    pub lead: f64,
    pub tail: f64,
    /// How far an edge may move to find a quiet point (seconds).
    pub snap: f64,
}

impl Default for CutSettings {
    fn default() -> Self {
        Self {
            max_len: 6.0,
            min_piece: 0.8,
            lead: 0.08,
            tail: 0.15,
            snap: 0.03,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Flag {
    /// No character chosen yet.
    NoSpeaker,
    /// Longer than the recommended maximum.
    TooLong,
    /// Very short; may be a breath or noise.
    TooShort,
    /// Placement is a guess.
    LowConfidence,
    /// The text was not found in the audio.
    NotFound,
    /// Overlaps another line.
    Overlap,
    /// Had to be cut mid-speech (no pause found).
    HardCut,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackLine {
    pub id: u32,
    /// Seconds from the start of the scene video.
    pub start: f64,
    pub end: f64,
    pub speaker: Option<String>,
    pub text: String,
    pub confidence: f32,
    pub flags: Vec<Flag>,
}

impl PackLine {
    pub fn len(&self) -> f64 {
        self.end - self.start
    }
}

/// Splits `[a, b]` so no piece is longer than `max`, cutting at the deepest pause that leaves
/// both sides at least `min_piece` long. Returns the cut times and whether any was forced.
pub fn split_points(speech: &SpeechMap, a: f64, b: f64, s: &CutSettings) -> (Vec<f64>, bool) {
    if b - a <= s.max_len {
        return (Vec::new(), false);
    }
    let mid = (a + b) / 2.0;
    let candidate = speech
        .pauses_within(a, b, 0.06)
        .into_iter()
        .filter(|p| p.0 - a >= s.min_piece && b - p.0 >= s.min_piece)
        // Deep, long pauses near the middle are best.
        .max_by(|x, y| {
            let score = |p: &(f64, f32, f64)| {
                p.1 as f64 * p.2.min(0.6) - 2.0 * ((p.0 - mid).abs() / (b - a))
            };
            score(x).partial_cmp(&score(y)).unwrap()
        });
    let (cut, forced) = match candidate {
        Some(p) => (speech.quietest_near(p.0, p.2 / 2.0), false),
        None => (speech.quietest_near(mid, 0.4), true),
    };
    let (mut left, f1) = split_points(speech, a, cut, s);
    let (right, f2) = split_points(speech, cut, b, s);
    left.push(cut);
    left.extend(right);
    (left, forced || f1 || f2)
}

/// Splits `text` at the word boundary nearest each fraction in `fracs` (0..1, ascending).
pub fn split_text(text: &str, fracs: &[f64]) -> Vec<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return vec![String::new(); fracs.len() + 1];
    }
    let total: usize = words.iter().map(|w| w.chars().count() + 1).sum();
    let mut bounds = Vec::new(); // word index where each piece starts
    for f in fracs {
        let target = f * total as f64;
        let mut acc = 0usize;
        let mut best = (f64::MAX, 0usize);
        for (i, w) in words.iter().enumerate() {
            let d = (acc as f64 - target).abs();
            if d < best.0 {
                best = (d, i);
            }
            acc += w.chars().count() + 1;
        }
        let prev = bounds.last().copied().unwrap_or(0);
        bounds.push(best.1.max(prev));
    }
    let mut out = Vec::new();
    let mut s = 0;
    for &b in &bounds {
        out.push(words[s..b].join(" "));
        s = b;
    }
    out.push(words[s..].join(" "));
    out
}

/// Cuts placed dialogue into lines, sorted by start time, with ids from 1.
pub fn cut(placed: &[Placed], speech: &SpeechMap, s: &CutSettings) -> Vec<PackLine> {
    let mut lines: Vec<PackLine> = Vec::new();
    for p in placed {
        if p.missing || !p.start.is_finite() {
            lines.push(PackLine {
                id: 0,
                start: if p.start.is_finite() { p.start } else { 0.0 },
                end: if p.start.is_finite() { p.start } else { 0.0 },
                speaker: p.speaker.clone(),
                text: p.text.clone(),
                confidence: 0.0,
                flags: vec![Flag::NotFound],
            });
            continue;
        }
        let (cuts, forced) = split_points(speech, p.start, p.end, s);
        let len = p.end - p.start;
        let fracs: Vec<f64> = cuts.iter().map(|c| (c - p.start) / len).collect();
        let texts = split_text(&p.text, &fracs);
        let mut edges = vec![p.start];
        edges.extend(&cuts);
        edges.push(p.end);
        for (k, w) in edges.windows(2).enumerate() {
            let mut flags = Vec::new();
            if forced {
                flags.push(Flag::HardCut);
            }
            if p.confidence < 0.5 {
                flags.push(Flag::LowConfidence);
            }
            lines.push(PackLine {
                id: 0,
                start: w[0],
                end: w[1],
                speaker: p.speaker.clone(),
                text: texts.get(k).cloned().unwrap_or_default(),
                confidence: p.confidence,
                flags,
            });
        }
    }
    lines.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap());
    pad_and_snap(&mut lines, speech, s);
    for (i, l) in lines.iter_mut().enumerate() {
        l.id = i as u32 + 1;
    }
    refresh_flags(&mut lines, s);
    lines
}

/// Adds lead-in and tail without running into neighbours, then moves edges to quiet points.
/// Pieces that came from one split keep touching at their shared cut.
pub fn pad_and_snap(lines: &mut [PackLine], speech: &SpeechMap, s: &CutSettings) {
    let n = lines.len();
    let dur = speech.duration();
    let orig: Vec<(f64, f64)> = lines.iter().map(|l| (l.start, l.end)).collect();
    for i in 0..n {
        if lines[i].flags.contains(&Flag::NotFound) {
            continue;
        }
        let (a, b) = orig[i];
        let prev_end = (0..i)
            .rev()
            .find(|&k| !lines[k].flags.contains(&Flag::NotFound))
            .map(|k| orig[k].1);
        let next_start = (i + 1..n)
            .find(|&k| !lines[k].flags.contains(&Flag::NotFound))
            .map(|k| orig[k].0);
        let touching_prev = prev_end.is_some_and(|p| (p - a).abs() < 1e-6);
        let touching_next = next_start.is_some_and(|q| (q - b).abs() < 1e-6);
        let mut start = if touching_prev {
            a
        } else {
            let limit = prev_end.map_or(0.0, |p| (p + a) / 2.0).max(0.0);
            speech
                .quietest_near((a - s.lead).max(limit), s.snap)
                .max(limit)
        };
        let mut end = if touching_next {
            b
        } else {
            let limit = next_start.map_or(dur, |q| (q + b) / 2.0).min(dur);
            speech
                .quietest_near((b + s.tail).min(limit), s.snap)
                .min(limit)
        };
        if end <= start {
            start = a;
            end = b;
        }
        lines[i].start = (start * 1000.0).round() / 1000.0;
        lines[i].end = (end * 1000.0).round() / 1000.0;
    }
}

/// Recomputes the flags that depend on times and speakers (after edits too).
pub fn refresh_flags(lines: &mut [PackLine], s: &CutSettings) {
    let spans: Vec<(f64, f64, Option<String>)> = lines
        .iter()
        .map(|l| (l.start, l.end, l.speaker.clone()))
        .collect();
    for (i, l) in lines.iter_mut().enumerate() {
        l.flags
            .retain(|f| matches!(f, Flag::LowConfidence | Flag::NotFound | Flag::HardCut));
        if l.flags.contains(&Flag::NotFound) {
            continue;
        }
        if l.speaker.as_deref().is_none_or(|x| x.trim().is_empty()) {
            l.flags.push(Flag::NoSpeaker);
        }
        if l.len() > s.max_len + 0.3 {
            l.flags.push(Flag::TooLong);
        }
        if l.len() < 0.35 {
            l.flags.push(Flag::TooShort);
        }
        let overlaps = spans
            .iter()
            .enumerate()
            .any(|(k, (a, b, _))| k != i && *a < l.end - 0.02 && *b > l.start + 0.02);
        if overlaps {
            l.flags.push(Flag::Overlap);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::speech::{detect, tests::synth, VadSettings};
    use super::*;

    fn placed(a: f64, b: f64, who: Option<&str>, text: &str) -> Placed {
        Placed {
            start: a,
            end: b,
            speaker: who.map(String::from),
            text: text.into(),
            confidence: 0.9,
            missing: false,
        }
    }

    #[test]
    fn long_speech_splits_at_the_pause() {
        // 9 s of speech with a clear pause at 5.0..5.4.
        let speech = detect(
            &synth(&[(1.0, 5.0), (5.4, 10.0)], 12.0),
            16_000,
            &VadSettings::default(),
        );
        let p = vec![placed(
            1.0,
            10.0,
            Some("Tai Lung"),
            "one two three four five six seven eight",
        )];
        let lines = cut(&p, &speech, &CutSettings::default());
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!((lines[0].end - 5.2).abs() < 0.25, "{lines:?}");
        assert_eq!(lines[0].end, lines[1].start);
        assert!(lines.iter().all(|l| l.len() <= 6.0));
        assert!(!lines[0].flags.contains(&Flag::HardCut));
        assert_eq!(
            format!("{} | {}", lines[0].text, lines[1].text)
                .split_whitespace()
                .count(),
            9
        );
        assert_eq!(lines[0].id, 1);
        assert_eq!(lines[1].id, 2);
    }

    #[test]
    fn padding_never_crosses_a_neighbour() {
        let speech = detect(
            &synth(&[(1.0, 2.0), (2.1, 3.0)], 4.0),
            16_000,
            &VadSettings::default(),
        );
        let p = vec![
            placed(1.0, 2.0, Some("A"), "a"),
            placed(2.1, 3.0, Some("B"), "b"),
        ];
        let lines = cut(&p, &speech, &CutSettings::default());
        assert!(lines[0].end <= lines[1].start, "{lines:?}");
        assert!(lines[0].start < 1.0 && lines[1].end > 3.0, "{lines:?}");
        assert!(lines.iter().all(|l| !l.flags.contains(&Flag::Overlap)));
    }

    #[test]
    fn flags_missing_speaker_and_short_lines() {
        let speech = detect(
            &synth(&[(1.0, 1.2), (3.0, 4.0)], 5.0),
            16_000,
            &VadSettings::default(),
        );
        let p = vec![
            placed(1.0, 1.2, None, ""),
            placed(3.0, 4.0, Some("A"), "hi"),
        ];
        let lines = cut(&p, &speech, &CutSettings::default());
        assert!(lines[0].flags.contains(&Flag::NoSpeaker));
        assert!(!lines[1].flags.contains(&Flag::NoSpeaker));
    }

    #[test]
    fn text_splits_on_word_boundaries() {
        assert_eq!(split_text("aa bb cc dd", &[0.5]), vec!["aa bb", "cc dd"]);
        assert_eq!(split_text("", &[0.5]), vec!["", ""]);
        assert_eq!(split_text("one", &[0.5]).concat(), "one");
    }
}
