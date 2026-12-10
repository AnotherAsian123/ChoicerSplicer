//! Reads the text a user brings for a scene: subtitles (`.srt`, `.vtt`, `.ass`/`.ssa`),
//! a script or transcript (`SHIFU: line` or screenplay layout), or a plain list of
//! start times. Everything becomes a list of [`Cue`]s.

use serde::{Deserialize, Serialize};

/// One piece of dialogue from the user's text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cue {
    /// Seconds in the text's own timeline (the film's, for subtitles). `None` for scripts.
    pub start: Option<f64>,
    pub end: Option<f64>,
    pub speaker: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextKind {
    Subtitles,
    Script,
    Timestamps,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedText {
    pub kind: TextKind,
    pub cues: Vec<Cue>,
    /// Distinct speaker names in order of first appearance.
    pub speakers: Vec<String>,
}

/// Parses any supported text. `name` (the file name) helps pick the format.
pub fn parse_any(name: &str, content: &str) -> ParsedText {
    let content = content.trim_start_matches('\u{feff}');
    let lower = name.to_ascii_lowercase();
    let (kind, cues) =
        if lower.ends_with(".ass") || lower.ends_with(".ssa") || content.contains("[Events]") {
            (TextKind::Subtitles, parse_ass(content))
        } else if lower.ends_with(".vtt")
            || lower.ends_with(".srt")
            || content.starts_with("WEBVTT")
            || content.contains("-->")
        {
            // SRT and WebVTT share one reader.
            (TextKind::Subtitles, parse_srt_like(content))
        } else {
            let ts = parse_timestamps(content);
            let script = parse_script(content);
            // A list of times wins when most non-empty lines start with one.
            let lines = content
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count()
                .max(1);
            if ts.len() * 2 >= lines {
                (TextKind::Timestamps, ts)
            } else {
                (TextKind::Script, script)
            }
        };
    let mut speakers: Vec<String> = Vec::new();
    for c in &cues {
        if let Some(s) = &c.speaker {
            if !speakers.iter().any(|x| x.eq_ignore_ascii_case(s)) {
                speakers.push(s.clone());
            }
        }
    }
    ParsedText {
        kind,
        cues,
        speakers,
    }
}

// ---------------------------------------------------------------------------------------------
// Subtitles

/// `00:01:02,345`, `01:02.345`, `1:02:03.4` -> seconds.
pub fn parse_clock(s: &str) -> Option<f64> {
    let s = s.trim().replace(',', ".");
    let parts: Vec<&str> = s.split(':').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut total = 0.0;
    for (i, p) in parts.iter().enumerate() {
        if p.is_empty() {
            return None;
        }
        let last = i + 1 == parts.len();
        if !last && !p.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        if last && !p.chars().all(|c| c.is_ascii_digit() || c == '.') {
            return None;
        }
        total = total * 60.0 + p.parse::<f64>().ok()?;
    }
    total.is_finite().then_some(total)
}

/// Removes `<i>`, `{\an8}`, `<v Name>` and similar markup.
fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth_angle = false;
    let mut depth_brace = false;
    for c in s.chars() {
        match c {
            '<' => depth_angle = true,
            '>' if depth_angle => depth_angle = false,
            '{' => depth_brace = true,
            '}' if depth_brace => depth_brace = false,
            _ if depth_angle || depth_brace => {}
            _ => out.push(c),
        }
    }
    out.replace("\\N", " ")
        .replace("\\n", " ")
        .replace("\\h", " ")
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `SHIFU: text`, `[SHIFU] text`, `(Shifu) text` -> (speaker, text). Only clear name forms
/// count, so "Note: ..." in normal prose is not mistaken for a speaker unless upper case.
pub fn split_speaker(line: &str) -> (Option<String>, String) {
    let t = line.trim();
    for (open, close) in [('[', ']'), ('(', ')')] {
        if let Some(rest) = t.strip_prefix(open) {
            if let Some((name, after)) = rest.split_once(close) {
                let name = name.trim().trim_end_matches(':').trim();
                if looks_like_name(name) && !after.trim().is_empty() {
                    return (Some(tidy_name(name)), collapse_ws(after));
                }
            }
        }
    }
    if let Some((name, after)) = t.split_once(':') {
        let name = name.trim();
        // Times like "12:30" are not names.
        if looks_like_name(name)
            && !name.chars().all(|c| c.is_ascii_digit())
            && !after.trim().is_empty()
        {
            return (Some(tidy_name(name)), collapse_ws(after));
        }
    }
    (None, collapse_ws(t))
}

fn looks_like_name(name: &str) -> bool {
    let words = name.split_whitespace().count();
    !name.is_empty()
        && name.chars().count() <= 32
        && (1..=4).contains(&words)
        && name.chars().any(|c| c.is_alphabetic())
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || " .'-_&".contains(c))
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_uppercase() || c.is_ascii_digit())
}

/// `TAI LUNG` -> `Tai Lung`; mixed case is kept as written.
pub fn tidy_name(name: &str) -> String {
    let name = name.trim();
    if name.chars().any(|c| c.is_lowercase()) {
        return collapse_ws(name);
    }
    name.split_whitespace()
        .map(|w| {
            let mut cs = w.chars();
            match cs.next() {
                Some(f) => f.to_uppercase().collect::<String>() + &cs.as_str().to_lowercase(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// SRT and WebVTT.
pub fn parse_srt_like(content: &str) -> Vec<Cue> {
    let mut cues = Vec::new();
    let mut lines = content.lines().peekable();
    while let Some(line) = lines.next() {
        let Some((a, b)) = line.split_once("-->") else {
            continue;
        };
        let start = parse_clock(a);
        // VTT puts settings after the end time: "00:01.000 --> 00:02.000 align:start".
        let end = parse_clock(b.split_whitespace().next().unwrap_or(""));
        let (Some(start), Some(end)) = (start, end) else {
            continue;
        };
        let mut body: Vec<String> = Vec::new();
        while let Some(l) = lines.peek() {
            if l.trim().is_empty() {
                break;
            }
            body.push(lines.next().unwrap().to_string());
        }
        push_subtitle(&mut cues, start, end.max(start), &body);
    }
    cues
}

/// Adds one subtitle, splitting a two-speaker cue (`- Hi.` / `- Hello.`) in two.
fn push_subtitle(cues: &mut Vec<Cue>, start: f64, end: f64, body: &[String]) {
    // WebVTT voice tag: <v Shifu>text
    let voice = body.first().and_then(|l| {
        let rest = l.trim().strip_prefix("<v ")?;
        let name = rest.split('>').next()?.trim();
        (!name.is_empty()).then(|| tidy_name(name))
    });
    let dashed: Vec<String> = body
        .iter()
        .map(|l| strip_tags(l))
        .filter(|l| !l.trim().is_empty())
        .collect();
    let is_dialogue = dashed.len() >= 2 && dashed.iter().all(|l| l.trim_start().starts_with('-'));
    let parts: Vec<String> = if is_dialogue {
        dashed
            .iter()
            .map(|l| l.trim_start().trim_start_matches('-').trim().to_string())
            .collect()
    } else {
        vec![collapse_ws(&dashed.join(" "))]
    };
    let parts: Vec<(Option<String>, String)> = parts
        .iter()
        .map(|p| split_speaker(p))
        .filter(|(_, t)| !t.is_empty() && !is_sound_note(t))
        .collect();
    if parts.is_empty() {
        return;
    }
    // Share the cue's time by text length.
    let total: usize = parts.iter().map(|(_, t)| t.chars().count().max(1)).sum();
    let mut t0 = start;
    for (i, (spk, text)) in parts.iter().enumerate() {
        let share = text.chars().count().max(1) as f64 / total as f64;
        let t1 = if i + 1 == parts.len() {
            end
        } else {
            t0 + (end - start) * share
        };
        cues.push(Cue {
            start: Some(t0),
            end: Some(t1),
            speaker: spk.clone().or_else(|| voice.clone()),
            text: text.clone(),
        });
        t0 = t1;
    }
}

/// `[door slams]`, `♪ music ♪`: not dialogue.
fn is_sound_note(t: &str) -> bool {
    let t = t.trim();
    (t.starts_with('[') && t.ends_with(']'))
        || (t.starts_with('(') && t.ends_with(')'))
        || t.chars().all(|c| !c.is_alphanumeric())
        || (t.starts_with('♪') && t.ends_with('♪'))
}

/// Advanced SubStation Alpha: the `Name` field is the speaker.
pub fn parse_ass(content: &str) -> Vec<Cue> {
    let mut fields: Vec<String> = Vec::new();
    let mut cues = Vec::new();
    let mut in_events = false;
    for line in content.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_events = l.eq_ignore_ascii_case("[events]");
            continue;
        }
        if !in_events {
            continue;
        }
        if let Some(f) = l.strip_prefix("Format:") {
            fields = f
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .collect();
            continue;
        }
        let Some(rest) = l.strip_prefix("Dialogue:") else {
            continue;
        };
        if fields.is_empty() {
            fields = "layer,start,end,style,name,marginl,marginr,marginv,effect,text"
                .split(',')
                .map(String::from)
                .collect();
        }
        let vals: Vec<&str> = rest.splitn(fields.len(), ',').collect();
        let get = |k: &str| {
            fields
                .iter()
                .position(|f| f == k)
                .and_then(|i| vals.get(i))
                .map(|s| s.trim())
        };
        let (Some(s), Some(e), Some(text)) = (
            get("start").and_then(parse_clock),
            get("end").and_then(parse_clock),
            get("text"),
        ) else {
            continue;
        };
        let name = get("name").filter(|n| !n.is_empty()).map(tidy_name);
        let body: Vec<String> = text.split("\\N").map(String::from).collect();
        let before = cues.len();
        push_subtitle(&mut cues, s, e.max(s), &body);
        if let Some(n) = name {
            for c in &mut cues[before..] {
                c.speaker.get_or_insert_with(|| n.clone());
            }
        }
    }
    cues.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    cues
}

// ---------------------------------------------------------------------------------------------
// Scripts

/// `NAME: line` transcripts and screenplay layout (name on its own line in capitals, the
/// dialogue under it, parentheticals and scene text ignored).
pub fn parse_script(content: &str) -> Vec<Cue> {
    let mut cues: Vec<Cue> = Vec::new();
    let mut current: Option<String> = None; // screenplay speaker waiting for dialogue
    let mut buf: Vec<String> = Vec::new();
    let flush = |cues: &mut Vec<Cue>, who: &Option<String>, buf: &mut Vec<String>| {
        let text = collapse_ws(&buf.join(" "));
        if !text.is_empty() && who.is_some() {
            cues.push(Cue {
                start: None,
                end: None,
                speaker: who.clone(),
                text,
            });
        }
        buf.clear();
    };
    for raw in content.lines() {
        let l = raw.trim();
        if l.is_empty() {
            flush(&mut cues, &current, &mut buf);
            current = None;
            continue;
        }
        if current.is_some() {
            if l.starts_with('(') && l.ends_with(')') {
                continue; // (quietly)
            }
            buf.push(l.to_string());
            continue;
        }
        if let Some(name) = screenplay_name(l) {
            current = Some(name);
            continue;
        }
        let (spk, text) = split_speaker(l);
        if spk.is_some() && !is_sound_note(&text) {
            cues.push(Cue {
                start: None,
                end: None,
                speaker: spk,
                text: strip_parentheticals(&text),
            });
        }
    }
    flush(&mut cues, &current, &mut buf);
    cues.retain(|c| !c.text.is_empty());
    cues
}

/// A screenplay character cue: `SHIFU`, `TAI LUNG (CONT'D)`, `PO (V.O.)`.
fn screenplay_name(l: &str) -> Option<String> {
    let name = match l.find('(') {
        Some(i) => &l[..i],
        None => l,
    }
    .trim();
    let letters: Vec<char> = name.chars().filter(|c| c.is_alphabetic()).collect();
    let all_caps = !letters.is_empty() && letters.iter().all(|c| c.is_uppercase());
    let scene = [
        "INT.", "EXT.", "CUT TO", "FADE", "DISSOLVE", "INT/EXT", "THE END",
    ]
    .iter()
    .any(|p| name.starts_with(p));
    (all_caps && !scene && !name.ends_with(':') && looks_like_name(name)).then(|| tidy_name(name))
}

fn strip_parentheticals(t: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in t.chars() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            _ => out.push(c),
        }
    }
    collapse_ws(&out)
}

// ---------------------------------------------------------------------------------------------
// Timestamp lists

/// Lines that start with a time: `12.5 Shifu: text`, `0:12.500 - Tai Lung`, `00:00:12,500 Po`.
pub fn parse_timestamps(content: &str) -> Vec<Cue> {
    let mut cues = Vec::new();
    for raw in content.lines() {
        let l = raw.trim();
        let mut it = l.splitn(2, |c: char| c.is_whitespace() || c == '\t');
        let Some(first) = it.next() else { continue };
        let first = first.trim_end_matches([',', ';']);
        let Some(t) = parse_clock(first) else {
            continue;
        };
        let rest = it
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches(['-', '|', ',', ';'])
            .trim();
        let (speaker, text) = if let Some((n, txt)) = rest.split_once(':') {
            (Some(tidy_name(n)), collapse_ws(txt))
        } else if let Some((n, txt)) = rest.split_once(" - ") {
            (Some(tidy_name(n)), collapse_ws(txt))
        } else if rest.is_empty() {
            (None, String::new())
        } else {
            (Some(tidy_name(rest)), String::new())
        };
        cues.push(Cue {
            start: Some(t),
            end: None,
            speaker: speaker.filter(|s| !s.is_empty()),
            text,
        });
    }
    cues
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks() {
        assert_eq!(parse_clock("00:01:02,345"), Some(62.345));
        assert_eq!(parse_clock("01:02.5"), Some(62.5));
        assert_eq!(parse_clock("12.25"), Some(12.25));
        assert_eq!(parse_clock("1:00:00"), Some(3600.0));
        assert_eq!(parse_clock("abc"), None);
        assert_eq!(parse_clock("1:x"), None);
    }

    #[test]
    fn srt_with_speakers_dashes_and_sound_notes() {
        let srt = "1\n00:00:01,000 --> 00:00:03,000\n<i>SHIFU: You will not leave.</i>\n\n2\n00:00:04,000 --> 00:00:06,000\n- Who said that?\n- I did.\n\n3\n00:00:07,000 --> 00:00:08,000\n[thunder rumbles]\n";
        let p = parse_any("kfp.srt", srt);
        assert_eq!(p.kind, TextKind::Subtitles);
        assert_eq!(p.cues.len(), 3);
        assert_eq!(p.cues[0].speaker.as_deref(), Some("Shifu"));
        assert_eq!(p.cues[0].text, "You will not leave.");
        assert_eq!(p.cues[1].text, "Who said that?");
        assert_eq!(p.cues[2].text, "I did.");
        // The two-speaker cue is shared by text length and stays inside 4..6 s.
        assert_eq!(p.cues[1].start, Some(4.0));
        assert!((p.cues[1].end.unwrap() - p.cues[2].start.unwrap()).abs() < 1e-9);
        assert_eq!(p.cues[2].end, Some(6.0));
    }

    #[test]
    fn vtt_voice_tags() {
        let vtt =
            "WEBVTT\n\n00:01.000 --> 00:02.500 align:start\n<v Tai Lung>I have come home.</v>\n";
        let p = parse_any("a.vtt", vtt);
        assert_eq!(p.cues.len(), 1);
        assert_eq!(p.cues[0].speaker.as_deref(), Some("Tai Lung"));
        assert_eq!(p.cues[0].text, "I have come home.");
        assert_eq!(p.cues[0].end, Some(2.5));
    }

    #[test]
    fn ass_name_field() {
        let ass = "[Script Info]\nTitle: x\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:05.00,0:00:07.20,Default,Shifu,0,0,0,,{\\i1}Hello, there,\\Nfriend.\n";
        let p = parse_any("a.ass", ass);
        assert_eq!(p.cues.len(), 1);
        assert_eq!(p.cues[0].speaker.as_deref(), Some("Shifu"));
        assert_eq!(p.cues[0].text, "Hello, there, friend.");
        assert_eq!(p.cues[0].start, Some(5.0));
    }

    #[test]
    fn transcript_and_screenplay() {
        let t = "SHIFU: You will not leave.\nTAI LUNG: (laughs) Watch me.\nThe wind howls.\n\n                PO (V.O.)\n        (whispering)\n        Is he gone?\n        I think he's gone.\n\nINT. JADE PALACE - NIGHT\n";
        let p = parse_any("script.txt", t);
        assert_eq!(p.kind, TextKind::Script);
        let got: Vec<(&str, &str)> = p
            .cues
            .iter()
            .map(|c| (c.speaker.as_deref().unwrap(), c.text.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("Shifu", "You will not leave."),
                ("Tai Lung", "Watch me."),
                ("Po", "Is he gone? I think he's gone."),
            ]
        );
        assert_eq!(p.speakers, vec!["Shifu", "Tai Lung", "Po"]);
    }

    #[test]
    fn timestamp_lists() {
        let t = "1.5 Shifu: You will not leave.\n0:04.200 - Tai Lung\n00:00:07,000 Po - Hello\n";
        let p = parse_any("times.txt", t);
        assert_eq!(p.kind, TextKind::Timestamps);
        assert_eq!(p.cues.len(), 3);
        assert_eq!(p.cues[0].start, Some(1.5));
        assert_eq!(p.cues[0].speaker.as_deref(), Some("Shifu"));
        assert_eq!(p.cues[1].start, Some(4.2));
        assert_eq!(p.cues[1].speaker.as_deref(), Some("Tai Lung"));
        assert_eq!(p.cues[2].speaker.as_deref(), Some("Po"));
        assert_eq!(p.cues[2].text, "Hello");
    }

    #[test]
    fn prose_colon_is_not_a_speaker() {
        assert_eq!(split_speaker("note: this is lower case").0, None);
        assert_eq!(split_speaker("12:30 is the time").0, None);
        assert_eq!(
            split_speaker("[TAI LUNG] Where is it?").0.as_deref(),
            Some("Tai Lung")
        );
    }
}
