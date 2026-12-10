//! Pack maker: turns a movie clip into a Choicer Voicer dub pack.
//!
//! 1. [`media::prepare`] cuts the chosen range, splits dialogue from backing and finds speech.
//! 2. [`text`] reads the user's subtitles, script or timestamp list (optional).
//! 3. [`place`] puts that text on the clip's timeline; [`lines::cut`] makes game-sized lines.
//! 4. The user fixes anything in the editor; the [`Project`] is saved as JSON.
//! 5. [`media::export`] writes a fresh pack folder.

pub mod lines;
pub mod media;
pub mod pack;
pub mod place;
pub mod silero;
pub mod speech;
pub mod text;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// How the lines were first made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineSource {
    Subtitles,
    Script,
    Timestamps,
    SpeechOnly,
}

/// Report of how the text was placed, for the UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaceReport {
    pub source: LineSource,
    pub sync: Option<place::SubtitleSync>,
    pub placed: usize,
    pub missing: usize,
}

/// Places `text` (or nothing) on the prepared clip and cuts it into lines.
/// `range_start` is where the clip starts in the film, for subtitle and timestamp times.
pub fn build_lines(
    parsed: Option<&text::ParsedText>,
    speech: &speech::SpeechMap,
    range_start: f64,
    settings: &lines::CutSettings,
    subtitle_offset: Option<f64>,
) -> (Vec<lines::PackLine>, PlaceReport) {
    // With text to go on, speech either detector found counts (the text says where to look);
    // without it, only the better detector's.
    let guided;
    let speech = if parsed.is_some() {
        guided = speech.with_level_regions();
        &guided
    } else {
        speech
    };
    let (placed, source, sync) = match parsed {
        None => (
            place::place_speech_only(speech),
            LineSource::SpeechOnly,
            None,
        ),
        Some(p) => match p.kind {
            text::TextKind::Subtitles => {
                // The user's own offset (the auto sync can be fooled by a quiet scene).
                let s = match subtitle_offset {
                    Some(o) => place::fixed_sync(&p.cues, speech, range_start, o, 1.0),
                    None => place::sync_subtitles(&p.cues, speech, range_start, 30.0),
                };
                (
                    place::place_subtitles(&p.cues, speech, range_start, &s),
                    LineSource::Subtitles,
                    Some(s),
                )
            }
            text::TextKind::Script => (
                place::place_script(&p.cues, speech),
                LineSource::Script,
                None,
            ),
            text::TextKind::Timestamps => {
                // Times may be clip-relative already; use whichever reading lands in the clip.
                let film = place::place_timestamps(&p.cues, speech, range_start);
                let placed = if film.is_empty() {
                    place::place_timestamps(&p.cues, speech, 0.0)
                } else {
                    film
                };
                (placed, LineSource::Timestamps, None)
            }
        },
    };
    let missing = placed.iter().filter(|p| p.missing).count();
    let report = PlaceReport {
        source,
        sync,
        placed: placed.len() - missing,
        missing,
    };
    (lines::cut(&placed, speech, settings), report)
}

/// Everything needed to reopen a pack in the editor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub version: u32,
    pub title: String,
    pub source: PathBuf,
    /// The chosen range of the source, in seconds.
    pub start: f64,
    pub end: f64,
    pub dialogue: media::DialogueSource,
    pub characters: Vec<String>,
    pub lines: Vec<lines::PackLine>,
    pub text_file: Option<PathBuf>,
}

impl Project {
    pub const VERSION: u32 = 1;
}

#[cfg(test)]
mod tests {
    use super::speech::{detect, tests::synth, VadSettings};
    use super::*;

    #[test]
    fn end_to_end_srt_to_lines_and_metadata() {
        // Clip from 600 s into the film: three spoken lines, the middle one 8 s long.
        let speech = detect(
            &synth(&[(1.0, 2.5), (4.0, 7.8), (8.2, 12.0), (14.0, 15.0)], 17.0),
            16_000,
            &VadSettings::default(),
        );
        let srt = "1\n00:10:00,900 --> 00:10:02,600\nSHIFU: You will not leave.\n\n2\n00:10:03,900 --> 00:10:12,100\nTAI LUNG: All these years I waited, rotting in that prison, thinking of the scroll.\n\n3\n00:10:13,900 --> 00:10:15,100\nSHIFU: Enough.\n";
        let parsed = text::parse_any("kfp.srt", srt);
        let (lines, report) = build_lines(
            Some(&parsed),
            &speech,
            600.0,
            &lines::CutSettings::default(),
            None,
        );
        assert_eq!(report.source, LineSource::Subtitles);
        assert!(
            report.sync.as_ref().unwrap().offset.abs() < 0.2,
            "{report:?}"
        );
        assert_eq!(lines.len(), 4, "{lines:#?}");
        assert!(lines.iter().all(|l| l.len() <= 6.3), "{lines:#?}");
        assert_eq!(lines[1].speaker.as_deref(), Some("Tai Lung"));
        assert_eq!(lines[2].speaker.as_deref(), Some("Tai Lung"));
        // The long line was split at its real pause (7.8..8.2 s).
        assert!((lines[1].end - 8.0).abs() < 0.25, "{lines:#?}");
        let keys = pack::line_keys(&lines);
        assert_eq!(
            keys,
            vec!["01_Shifu", "02_Tai Lung", "03_Tai Lung", "04_Shifu"]
        );
        let meta = pack::line_metadata(&lines[3], None);
        assert!(meta.contains("dub_characters=[\"Shifu\"]"));
        assert!(meta.contains("caption=\"\u{201C}Enough.\u{201D}\""));
    }

    #[test]
    fn no_text_gives_speech_lines_without_speakers() {
        let speech = detect(
            &synth(&[(1.0, 2.0), (3.0, 4.0)], 5.0),
            16_000,
            &VadSettings::default(),
        );
        let (lines, report) = build_lines(None, &speech, 0.0, &lines::CutSettings::default(), None);
        assert_eq!(report.source, LineSource::SpeechOnly);
        assert_eq!(lines.len(), 2);
        assert!(lines
            .iter()
            .all(|l| l.flags.contains(&lines::Flag::NoSpeaker)));
    }
}
