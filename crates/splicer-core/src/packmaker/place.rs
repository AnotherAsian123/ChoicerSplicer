//! Puts the user's text on the clip's timeline.
//!
//! * Subtitles: find the one offset (and frame-rate ratio) that best lays the cues over the
//!   detected speech, then tighten each cue to the speech inside it.
//! * Scripts (no times): a dynamic-programming alignment of script lines, in order, to the
//!   speech segments, using how long each line should take to say.
//! * Timestamp lists: snap each time to the nearest speech onset.

use super::speech::{self, SpeechMap, HOP_SECS};
use super::text::Cue;
use serde::{Deserialize, Serialize};

/// A line of dialogue with clip-relative times, before cutting to game-sized pieces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Placed {
    pub start: f64,
    pub end: f64,
    pub speaker: Option<String>,
    pub text: String,
    /// 0..1, how sure the placement is.
    pub confidence: f32,
    /// True when no speech was found where the text says it should be.
    pub missing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleSync {
    /// Clip time = film time × ratio − range_start + offset.
    pub offset: f64,
    pub ratio: f64,
    /// Share of the cues' length that landed on speech (0..1).
    pub coverage: f64,
    pub cues_used: usize,
}

const RATIOS: [f64; 7] = [
    1.0,
    25.0 / 23.976,
    23.976 / 25.0,
    24.0 / 23.976,
    23.976 / 24.0,
    25.0 / 24.0,
    24.0 / 25.0,
];

/// Per-frame evidence of speech for syncing, as zero-mean prefix sums (O(1) interval scores).
///
/// How hard the level swings (see [`speech::modulation`]): syllables swing, music that's as
/// loud as the dialogue mostly doesn't. Silero's probability is mixed in when it ran, but not
/// relied on: it can miss lines shouted over loud music. Zero mean means a cue scores nothing
/// for landing on sound that's everywhere.
fn score_prefix(speech: &SpeechMap) -> Vec<f64> {
    let n = speech.db.len();
    // Swing only counts where there's sound: the step up out of silence swings too.
    let swing: Vec<f32> = speech::modulation(&speech.db)
        .iter()
        .zip(&speech.db)
        .map(|(&m, &d)| m * ((d - speech.floor_db) / 12.0).clamp(0.0, 1.0))
        .collect();
    let mut v: Vec<f64> = if speech.prob.len() == n {
        swing
            .iter()
            .zip(&speech.prob)
            .map(|(&m, &p)| 0.75 * m as f64 + 0.25 * p as f64)
            .collect()
    } else {
        swing.iter().map(|&m| m as f64).collect()
    };
    let mean = if n > 0 {
        v.iter().sum::<f64>() / n as f64
    } else {
        0.0
    };
    for x in &mut v {
        *x -= mean;
    }
    let mut pre = Vec::with_capacity(n + 1);
    pre.push(0.0);
    for x in v {
        pre.push(pre.last().unwrap() + x);
    }
    pre
}

/// How well one cue fits at clip times `a..b`. Subtitles appear as a line starts but stay up
/// for reading, so the start is what pins them: speech should begin right at `a` and not
/// just before it. The cue's whole length counts a little too.
fn cue_score(pre: &[f64], a: f64, b: f64) -> f64 {
    const EDGE: f64 = 0.5;
    // Subtitles usually come up a few frames before the voice.
    let a = a + SUBTITLE_LEAD;
    interval_score(pre, a, a + EDGE.min(b - a)) - interval_score(pre, a - EDGE, a)
        + 0.2 * interval_score(pre, a, b)
}

fn interval_score(pre: &[f64], a: f64, b: f64) -> f64 {
    let n = pre.len() - 1;
    // Outside the clip scores nothing either way.
    let lo = (a / HOP_SECS).round().clamp(0.0, n as f64) as usize;
    let hi = (b / HOP_SECS).round().clamp(0.0, n as f64) as usize;
    if hi > lo {
        pre[hi] - pre[lo]
    } else {
        0.0
    }
}

/// How far ahead of the voice a subtitle typically appears (seconds). Measured on a film's
/// own subtitle track against its centre channel: 0.15-0.2 s.
const SUBTITLE_LEAD: f64 = 0.15;

/// Subtitles made for the same cut of a film are rarely more than a second or two out, so an
/// offset this close to zero wins unless a farther one scores clearly better.
const NEAR_SHIFT: f64 = 2.5;
const NEAR_SHARE: f64 = 0.8;

/// Finds the offset and ratio that best fit subtitle `cues` (film times) to `speech`, for a
/// clip cut from the film at `range_start`. Searches ±`max_shift` seconds.
pub fn sync_subtitles(
    cues: &[Cue],
    speech: &SpeechMap,
    range_start: f64,
    max_shift: f64,
) -> SubtitleSync {
    let pre = score_prefix(speech);
    let len = speech.duration();
    let timed: Vec<(f64, f64)> = cues
        .iter()
        .filter_map(|c| Some((c.start?, c.end?)))
        .filter(|(a, b)| b > a)
        .collect();
    let mut best = SubtitleSync {
        offset: 0.0,
        ratio: 1.0,
        coverage: 0.0,
        cues_used: 0,
    };
    let steps = (max_shift / HOP_SECS).round() as i64;
    let near_steps = (NEAR_SHIFT / HOP_SECS).round() as i64;
    // (score, ratio, offset) of the best fit overall and the best close to zero shift.
    let mut far: Option<(f64, f64, f64)> = None;
    let mut near_best: Option<(f64, f64, f64)> = None;
    for &r in &RATIOS {
        // The cues that could land in the clip for any offset in the window.
        let near: Vec<(f64, f64)> = timed
            .iter()
            .map(|&(a, b)| (a * r - range_start, b * r - range_start))
            .filter(|&(a, b)| b > -max_shift && a < len + max_shift)
            .collect();
        if near.is_empty() {
            continue;
        }
        for k in -steps..=steps {
            let o = k as f64 * HOP_SECS;
            let mut score: f64 = near
                .iter()
                .map(|&(a, b)| cue_score(&pre, a + o, b + o))
                .sum();
            // Prefer the film's own frame rate unless another fits clearly better.
            if r != 1.0 {
                score = if score > 0.0 {
                    score * 0.9
                } else {
                    score * 1.1
                };
            }
            let better = |cur: &Option<(f64, f64, f64)>| match cur {
                None => true,
                Some((s, _, off)) => {
                    score > s + 1e-9 || ((score - s).abs() <= 1e-9 && o.abs() < off.abs())
                }
            };
            if better(&far) {
                far = Some((score, r, o));
            }
            if k.abs() <= near_steps && better(&near_best) {
                near_best = Some((score, r, o));
            }
        }
    }
    let pick = match (far, near_best) {
        (Some(f), Some(n)) if n.0 > 0.0 && n.0 >= NEAR_SHARE * f.0 => Some(n),
        (f, _) => f,
    };
    if let Some((_, r, o)) = pick {
        best.ratio = r;
        best.offset = o;
    }
    fixed_sync(cues, speech, range_start, best.offset, best.ratio)
}

/// A sync with a given offset and ratio (e.g. the user's own), with its coverage measured.
pub fn fixed_sync(
    cues: &[Cue],
    speech: &SpeechMap,
    range_start: f64,
    offset: f64,
    ratio: f64,
) -> SubtitleSync {
    let len = speech.duration();
    let timed: Vec<(f64, f64)> = cues
        .iter()
        .filter_map(|c| Some((c.start?, c.end?)))
        .filter(|(a, b)| b > a)
        .collect();
    let mut best = SubtitleSync {
        offset,
        ratio,
        coverage: 0.0,
        cues_used: 0,
    };
    // Coverage at the chosen fit.
    let (mut on, mut total, mut used) = (0.0, 0.0, 0);
    for &(a, b) in &timed {
        let (a, b) = (
            a * best.ratio - range_start + best.offset,
            b * best.ratio - range_start + best.offset,
        );
        if b <= 0.0 || a >= len {
            continue;
        }
        used += 1;
        let mut t = a.max(0.0);
        while t < b.min(len) {
            total += 1.0;
            if speech.is_speech(t) {
                on += 1.0;
            }
            t += HOP_SECS;
        }
    }
    best.coverage = if total > 0.0 { on / total } else { 0.0 };
    best.cues_used = used;
    best
}

/// Applies a sync and tightens every cue that lands in the clip to the speech inside it.
pub fn place_subtitles(
    cues: &[Cue],
    speech: &SpeechMap,
    range_start: f64,
    sync: &SubtitleSync,
) -> Vec<Placed> {
    let len = speech.duration();
    let mut out = Vec::new();
    let mut timed: Vec<(f64, f64, &Cue)> = cues
        .iter()
        .filter_map(|c| {
            Some((
                c.start? * sync.ratio - range_start + sync.offset,
                c.end? * sync.ratio - range_start + sync.offset,
                c,
            ))
        })
        // Mostly outside the clip: a line cut off by the range, not one to dub.
        .filter(|&(a, b, _)| {
            let inside = b.min(len) - a.max(0.0);
            inside >= 0.3 && inside >= 0.5 * (b - a)
        })
        .collect();
    timed.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    for (i, &(a, b, c)) in timed.iter().enumerate() {
        // A line can reach a little past its cue, but not into the next cue's voice or back
        // into the previous one's.
        let prev_end = if i > 0 { timed[i - 1].1 } else { f64::MIN };
        let next_start = timed.get(i + 1).map(|n| n.0).unwrap_or(f64::MAX);
        let (start, end, found) = tighten(speech, a.max(0.0), b.min(len), 0.3);
        let start = start.max(prev_end.min(a)).min(end);
        let end = end.min(next_start.max(b)).max(start);
        out.push(Placed {
            start,
            end,
            speaker: c.speaker.clone(),
            text: c.text.clone(),
            confidence: if found { sync.coverage as f32 } else { 0.2 },
            missing: !found,
        });
    }
    out
}

/// Shrinks `[a, b]` to the speech within it (searching `slack` seconds past each end).
/// Returns `(start, end, found_speech)`.
pub fn tighten(speech: &SpeechMap, a: f64, b: f64, slack: f64) -> (f64, f64, bool) {
    let lo = (a - slack).max(0.0);
    let hi = (b + slack).min(speech.duration());
    let mut first: Option<f64> = None;
    let mut last: Option<f64> = None;
    for &(ra, rb) in &speech.regions {
        let s = ra.max(lo);
        let e = rb.min(hi);
        if e > s {
            // Ignore speech that only touches the slack zone and belongs to a neighbour.
            if e <= a || s >= b {
                continue;
            }
            first = Some(first.map_or(s, |f: f64| f.min(s)));
            last = Some(last.map_or(e, |l: f64| l.max(e)));
        }
    }
    match (first, last) {
        (Some(f), Some(l)) if l - f > 0.1 => (f, l, true),
        _ => (a, b, false),
    }
}

/// Speech units for script alignment: speech regions split at clear pauses inside them.
pub fn speech_units(speech: &SpeechMap) -> Vec<(f64, f64)> {
    let mut units = Vec::new();
    for &(a, b) in &speech.regions {
        let mut cuts: Vec<f64> = speech
            .pauses_within(a, b, 0.15)
            .into_iter()
            .filter(|p| p.1 >= 3.0)
            .map(|p| p.0)
            .collect();
        cuts.sort_by(|x, y| x.partial_cmp(y).unwrap());
        let mut s = a;
        for c in cuts {
            if c - s > 0.2 && b - c > 0.2 {
                units.push((s, c));
                s = c;
            }
        }
        units.push((s, b));
    }
    units
}

/// How long a line should take to say, in seconds (about 14 characters a second).
pub fn expected_secs(text: &str) -> f64 {
    let chars = text.chars().filter(|c| c.is_alphanumeric()).count() as f64;
    (chars / 14.0).max(0.5)
}

#[derive(Clone, Copy)]
enum Step {
    None,
    /// Line i takes units j..j+k.
    Take(usize),
    /// Lines i..i+m share unit j.
    Share(usize),
    SkipLine,
    SkipUnit,
}

/// Aligns untimed script lines, in order, to the clip's speech.
pub fn place_script(cues: &[Cue], speech: &SpeechMap) -> Vec<Placed> {
    let units = speech_units(speech);
    let n = cues.len();
    let m = units.len();
    let exp: Vec<f64> = cues.iter().map(|c| expected_secs(&c.text)).collect();
    const MAX_TAKE: usize = 6;
    const MAX_SHARE: usize = 3;
    let skip_line = 1.8;
    let inf = f64::INFINITY;
    let mut cost = vec![vec![inf; m + 1]; n + 1];
    let mut back = vec![vec![Step::None; m + 1]; n + 1];
    cost[0][0] = 0.0;
    // Short lines vary a lot in pace, so compare with 0.6 s of slack.
    let fit = |actual: f64, expected: f64| ((actual + 0.6) / (expected + 0.6)).ln().abs();
    for i in 0..=n {
        for j in 0..=m {
            let c = cost[i][j];
            if !c.is_finite() {
                continue;
            }
            let mut relax = |ii: usize, jj: usize, v: f64, s: Step| {
                if v < cost[ii][jj] {
                    cost[ii][jj] = v;
                    back[ii][jj] = s;
                }
            };
            if j < m {
                let d = units[j].1 - units[j].0;
                // Leaving speech unused is cheap for blips, dear for real speech.
                relax(i, j + 1, c + 0.3 + 1.0 * d, Step::SkipUnit);
            }
            if i < n {
                relax(i + 1, j, c + skip_line, Step::SkipLine);
                for k in 1..=MAX_TAKE.min(m - j) {
                    let actual = units[j + k - 1].1 - units[j].0;
                    // Long silences inside one line are unlikely.
                    let gaps: f64 = (j..j + k - 1)
                        .map(|u| (units[u + 1].0 - units[u].1).max(0.0))
                        .sum();
                    relax(
                        i + 1,
                        j + k,
                        c + fit(actual, exp[i]) + gaps * 0.8,
                        Step::Take(k),
                    );
                }
                if j < m {
                    for mm in 2..=MAX_SHARE.min(n - i) {
                        let actual = units[j].1 - units[j].0;
                        let e: f64 = exp[i..i + mm].iter().sum();
                        relax(
                            i + mm,
                            j + 1,
                            c + fit(actual, e) + 1.0 * (mm - 1) as f64,
                            Step::Share(mm),
                        );
                    }
                }
            }
        }
    }
    // Walk back.
    let mut out: Vec<Placed> = Vec::new();
    let (mut i, mut j) = (n, m);
    while i > 0 || j > 0 {
        match back[i][j] {
            Step::SkipUnit => j -= 1,
            Step::SkipLine => {
                i -= 1;
                out.push(Placed {
                    start: f64::NAN,
                    end: f64::NAN,
                    speaker: cues[i].speaker.clone(),
                    text: cues[i].text.clone(),
                    confidence: 0.0,
                    missing: true,
                });
            }
            Step::Take(k) => {
                i -= 1;
                j -= k;
                let (a, b) = (units[j].0, units[j + k - 1].1);
                let conf = (1.0 - fit(b - a, exp[i]) / 2.0).clamp(0.1, 1.0) as f32;
                out.push(Placed {
                    start: a,
                    end: b,
                    speaker: cues[i].speaker.clone(),
                    text: cues[i].text.clone(),
                    confidence: conf,
                    missing: false,
                });
            }
            Step::Share(mm) => {
                i -= mm;
                j -= 1;
                let (a, b) = units[j];
                let e: f64 = exp[i..i + mm].iter().sum();
                // Split the unit by expected length, each cut moved to the quietest point.
                let mut t = a;
                let mut parts = Vec::new();
                for q in 0..mm {
                    let end = if q + 1 == mm {
                        b
                    } else {
                        let ideal = t + (b - a) * exp[i + q] / e;
                        speech.quietest_near(ideal, 0.25).clamp(t + 0.1, b - 0.1)
                    };
                    parts.push(Placed {
                        start: t,
                        end,
                        speaker: cues[i + q].speaker.clone(),
                        text: cues[i + q].text.clone(),
                        confidence: 0.4,
                        missing: false,
                    });
                    t = end;
                }
                out.extend(parts.into_iter().rev());
            }
            Step::None => break,
        }
    }
    out.reverse();
    // Missing lines sit between their neighbours, so the editor can show them in order.
    for k in 0..out.len() {
        if out[k].missing {
            let prev = out[..k].iter().rev().find(|p| !p.missing).map(|p| p.end);
            let next = out[k + 1..].iter().find(|p| !p.missing).map(|p| p.start);
            let t = match (prev, next) {
                (Some(p), Some(nx)) => (p + nx) / 2.0,
                (Some(p), None) => p,
                (None, Some(nx)) => nx,
                (None, None) => 0.0,
            };
            out[k].start = t;
            out[k].end = t;
        }
    }
    out
}

/// Timestamp lists: each time snaps to the nearest speech onset within half a second and
/// runs to the end of that speech (or the next listed time).
pub fn place_timestamps(cues: &[Cue], speech: &SpeechMap, range_start: f64) -> Vec<Placed> {
    let len = speech.duration();
    let mut times: Vec<(f64, &Cue)> = cues
        .iter()
        .filter_map(|c| Some((c.start? - range_start, c)))
        .filter(|(t, _)| *t >= -0.5 && *t < len)
        .collect();
    times.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let mut out = Vec::new();
    for (k, &(t, c)) in times.iter().enumerate() {
        let next = times.get(k + 1).map(|x| x.0).unwrap_or(len);
        let onset = speech
            .regions
            .iter()
            .map(|r| r.0)
            .filter(|s| (s - t).abs() <= 0.5)
            .min_by(|a, b| (a - t).abs().partial_cmp(&(b - t).abs()).unwrap());
        let start = onset.unwrap_or(t).max(0.0);
        let end = speech
            .regions
            .iter()
            .find(|r| r.1 > start && r.0 <= start + 0.01)
            .map(|r| r.1)
            .unwrap_or(start + 2.0)
            .min(next.max(start + 0.2))
            .min(len);
        out.push(Placed {
            start,
            end,
            speaker: c.speaker.clone(),
            text: c.text.clone(),
            confidence: if onset.is_some() { 0.8 } else { 0.3 },
            missing: false,
        });
    }
    out
}

/// No text at all: every speech region becomes a line with no speaker yet.
pub fn place_speech_only(speech: &SpeechMap) -> Vec<Placed> {
    speech
        .regions
        .iter()
        .map(|&(a, b)| Placed {
            start: a,
            end: b,
            speaker: None,
            text: String::new(),
            confidence: 0.5,
            missing: false,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::speech::{detect, tests::synth, VadSettings};
    use super::*;

    fn cue(a: Option<f64>, b: Option<f64>, who: &str, text: &str) -> Cue {
        Cue {
            start: a,
            end: b,
            speaker: Some(who.into()),
            text: text.into(),
        }
    }

    fn map(spans: &[(f64, f64)], total: f64) -> SpeechMap {
        detect(&synth(spans, total), 16_000, &VadSettings::default())
    }

    /// A film centre channel in a big scene: dialogue over loud, swelling music (choir and
    /// drums), where the music alone often beats the dialogue's level.
    fn loud_scene(speech: &[(f64, f64)], swells: &[(f64, f64)], total: f64) -> Vec<f32> {
        let rate = 16_000.0;
        let tau = 2.0 * std::f64::consts::PI;
        let mut seed = 99u32;
        (0..(total * rate) as usize)
            .map(|i| {
                let t = i as f64 / rate;
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = ((seed >> 8) as f64 / 16_777_216.0 - 0.5) * 0.02;
                let swell = swells
                    .iter()
                    .map(|&(a, b)| {
                        if t >= a && t < b {
                            (std::f64::consts::PI * (t - a) / (b - a)).sin()
                        } else {
                            0.0
                        }
                    })
                    .fold(0.0, f64::max);
                let chord =
                    (tau * 220.0 * t).sin() + (tau * 277.2 * t).sin() + (tau * 329.6 * t).sin();
                let music = (0.03 + 0.12 * swell) * chord / 3.0 + noise * (0.5 + swell);
                let on = speech.iter().any(|&(a, b)| t >= a && t < b);
                let voice = if on {
                    let syl = 0.2 + 0.8 * (t * tau * 2.5).sin().abs();
                    0.12 * syl * (tau * 150.0 * t).sin() * (1.0 + 0.3 * (tau * 300.0 * t).sin())
                } else {
                    0.0
                };
                (music + voice) as f32
            })
            .collect()
    }

    #[test]
    fn subtitles_sync_over_loud_music() {
        // Six lines in a 66 s clip, the subtitles 0.95 s early; music swells between and
        // under the lines, some of them about as long as a line.
        let lines = [
            (9.0, 11.0),
            (12.0, 14.5),
            (19.0, 23.5),
            (26.0, 30.0),
            (38.0, 41.5),
            (48.0, 54.0),
        ];
        let swells = [
            (0.0, 6.0),
            (15.0, 18.5),
            (31.0, 37.0),
            (42.0, 47.5),
            (55.0, 66.0),
        ];
        let speech = detect(
            &loud_scene(&lines, &swells, 66.0),
            16_000,
            &VadSettings::default(),
        );
        let cues: Vec<Cue> = lines
            .iter()
            .map(|&(a, b)| {
                cue(
                    Some(a + 8761.0 - 0.95 - 0.15),
                    Some(b + 8761.0 - 0.95),
                    "",
                    "line",
                )
            })
            .collect();
        let s = sync_subtitles(&cues, &speech, 8761.0, 30.0);
        assert_eq!(s.ratio, 1.0, "{s:?}");
        assert!((s.offset - 0.95).abs() < 0.25, "{s:?}");
    }

    #[test]
    fn subtitles_found_despite_offset() {
        // The clip starts 100 s into the film; the subtitles also run 1.3 s early (and, as
        // usual, each comes up a few frames before its line).
        let speech = map(&[(2.0, 3.5), (5.0, 7.0), (9.0, 10.0), (12.5, 14.0)], 16.0);
        let film = |t: f64| t + 100.0 - 1.3;
        let cue_at =
            |a: f64, b: f64, who, text| cue(Some(film(a - 0.15)), Some(film(b)), who, text);
        let cues = vec![
            cue_at(2.0, 3.5, "A", "one"),
            cue_at(5.0, 7.0, "B", "two"),
            cue_at(9.0, 10.0, "A", "three"),
            cue_at(12.5, 14.0, "B", "four"),
        ];
        let s = sync_subtitles(&cues, &speech, 100.0, 5.0);
        assert_eq!(s.ratio, 1.0);
        assert!((s.offset - 1.3).abs() < 0.06, "{s:?}");
        assert!(s.coverage > 0.9, "{s:?}");
        let p = place_subtitles(&cues, &speech, 100.0, &s);
        assert_eq!(p.len(), 4);
        assert!(
            (p[1].start - 5.0).abs() < 0.1 && (p[1].end - 7.0).abs() < 0.1,
            "{:?}",
            p[1]
        );
    }

    #[test]
    fn script_lines_follow_speech_in_order() {
        // Three lines: short, long, short; plus a stray noise region at 20 s.
        let speech = map(&[(1.0, 2.0), (3.0, 7.0), (8.5, 9.5), (20.0, 20.3)], 22.0);
        let cues = vec![
            cue(None, None, "Shifu", "Stop right there."),
            cue(
                None,
                None,
                "Tai Lung",
                "You have no idea what I have endured, old master, for twenty years.",
            ),
            cue(None, None, "Shifu", "Go back."),
        ];
        let p = place_script(&cues, &speech);
        assert_eq!(p.len(), 3);
        assert!((p[0].start - 1.0).abs() < 0.15, "{:?}", p);
        assert!(
            (p[1].start - 3.0).abs() < 0.15 && (p[1].end - 7.0).abs() < 0.15,
            "{:?}",
            p
        );
        assert!((p[2].start - 8.5).abs() < 0.15, "{:?}", p);
        assert!(p.iter().all(|x| !x.missing));
    }

    #[test]
    fn script_line_not_in_clip_is_marked_missing() {
        let speech = map(&[(1.0, 2.2), (4.0, 5.2)], 7.0);
        let cues = vec![
            cue(None, None, "A", "Hello there now."),
            cue(None, None, "B", "This whole speech was cut from the final film, it is long and never spoken here at all."),
            cue(None, None, "A", "Goodbye my friend."),
        ];
        let p = place_script(&cues, &speech);
        assert_eq!(p.len(), 3);
        assert!(p[1].missing, "{:?}", p);
        assert!(!p[0].missing && !p[2].missing);
    }

    #[test]
    fn timestamps_snap_to_onsets() {
        let speech = map(&[(2.0, 3.0), (6.0, 8.0)], 10.0);
        let cues = vec![
            cue(Some(51.8), None, "A", ""),
            cue(Some(56.3), None, "B", ""),
        ];
        let p = place_timestamps(&cues, &speech, 50.0);
        assert!(
            (p[0].start - 2.0).abs() < 0.1 && (p[0].end - 3.0).abs() < 0.1,
            "{:?}",
            p
        );
        assert!((p[1].start - 6.0).abs() < 0.1, "{:?}", p);
    }
}
