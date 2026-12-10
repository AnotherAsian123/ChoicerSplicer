//! Names and text files for a Choicer Voicer dub pack.
//!
//! ```text
//! <Pack>\dub_video.ogv          Theora, no audio
//! <Pack>\_backing_track.ogg     the scene with the voices removed
//! <Pack>\_pack_info.ini         title="..."
//! <Pack>\01_Shifu.ogg           one line, original voice only
//! <Pack>\01_Shifu.txt           [data] caption, dub_timestamps, dub_characters
//! ```

use super::lines::PackLine;
use std::path::{Path, PathBuf};

/// Characters Windows does not allow in file names, plus control characters.
pub fn safe_file_part(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if "\\/:*?\"<>|".contains(c) || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let out = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let out = out.trim_matches(['.', ' ']).to_string();
    // Reserved device names.
    let upper = out.to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&upper.as_str())
        || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit());
    if reserved {
        format!("{out}_")
    } else {
        out
    }
}

/// Sample keys in time order: `01_Shifu`, `02_Tai Lung`, ... (three digits past 99 lines).
pub fn line_keys(lines: &[PackLine]) -> Vec<String> {
    let width = if lines.len() > 99 { 3 } else { 2 };
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let who = l
                .speaker
                .as_deref()
                .map(safe_file_part)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Line".into());
            format!("{:0width$}_{who}", i + 1)
        })
        .collect()
}

/// A Godot `var_to_str` string literal.
pub fn godot_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A Godot float: millisecond precision, always with a decimal point (`12.0`, `13.626`).
pub fn godot_float(v: f64) -> String {
    let s = format!("{:.3}", (v * 1000.0).round() / 1000.0);
    let s = s.trim_end_matches('0');
    if s.ends_with('.') {
        format!("{s}0")
    } else {
        s.to_string()
    }
}

/// The text in a caption, wrapped in curly quotes as the game's own packs do.
pub fn quoted_caption(text: &str) -> String {
    let t = text.trim();
    let t = t
        .trim_matches(|c| c == '"' || c == '\u{201C}' || c == '\u{201D}')
        .trim();
    if t.is_empty() {
        return String::new();
    }
    format!("\u{201C}{t}\u{201D}")
}

/// The `<key>.txt` metadata for one line, laid out like the game's own packs: `[data]`, a
/// blank line, then caption, image, dub_timestamps, dub_characters; CRLF line endings and no
/// newline at the end.
pub fn line_metadata(line: &PackLine, image: Option<&str>) -> String {
    let mut rows = vec![
        "[data]".to_string(),
        String::new(),
        format!("caption={}", godot_string(&quoted_caption(&line.text))),
    ];
    if let Some(img) = image {
        rows.push(format!("image={}", godot_string(img)));
    }
    rows.push(format!("dub_timestamps=[{}]", godot_float(line.start)));
    rows.push(
        match line
            .speaker
            .as_deref()
            .map(str::trim)
            .filter(|x| !x.is_empty())
        {
            Some(who) => format!("dub_characters=[{}]", godot_string(who)),
            None => "dub_characters=[]".into(),
        },
    );
    rows.join("\r\n")
}

/// `_pack_info.ini` (the game's packs use a `[data]` section here too).
pub fn pack_info(title: &str, icon: Option<&str>) -> String {
    let mut rows = vec![
        "[data]".to_string(),
        String::new(),
        format!("title={}", godot_string(title.trim())),
    ];
    if let Some(i) = icon {
        rows.push(format!("icon={}", godot_string(i)));
    }
    rows.join("\r\n")
}

/// A folder under `parent` named after the pack that does not exist yet:
/// `Name`, then `Name (2)`, `Name (3)`... Existing folders are never reused.
pub fn fresh_folder(parent: &Path, title: &str) -> PathBuf {
    let base = {
        let b = safe_file_part(title);
        if b.is_empty() {
            "My pack".to_string()
        } else {
            b
        }
    };
    let mut p = parent.join(&base);
    let mut n = 2;
    while p.exists() {
        p = parent.join(format!("{base} ({n})"));
        n += 1;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(start: f64, who: Option<&str>, text: &str) -> PackLine {
        PackLine {
            id: 1,
            start,
            end: start + 1.0,
            speaker: who.map(String::from),
            text: text.into(),
            confidence: 1.0,
            flags: vec![],
        }
    }

    #[test]
    fn keys_and_names() {
        let lines = vec![
            line(1.0, Some("Shifu"), "a"),
            line(2.0, Some("Tai Lung?"), "b"),
            line(3.0, None, "c"),
        ];
        assert_eq!(
            line_keys(&lines),
            vec!["01_Shifu", "02_Tai Lung", "03_Line"]
        );
        assert_eq!(safe_file_part("  CON "), "CON_");
        assert_eq!(
            safe_file_part("Po: The \"Dragon\" Warrior."),
            "Po The Dragon Warrior"
        );
    }

    #[test]
    fn metadata_matches_godot_config_syntax() {
        let l = line(13.626, Some("Shifu"), "You will \"not\" leave.");
        assert_eq!(
            line_metadata(&l, Some("01_Shifu.png")),
            "[data]\r\n\r\ncaption=\"\u{201C}You will \\\"not\\\" leave.\u{201D}\"\r\nimage=\"01_Shifu.png\"\r\ndub_timestamps=[13.626]\r\ndub_characters=[\"Shifu\"]"
        );
        assert_eq!(quoted_caption("\"Enough.\""), "\u{201C}Enough.\u{201D}");
        assert_eq!(quoted_caption("  "), "");
        assert_eq!(pack_info("KFP", None), "[data]\r\n\r\ntitle=\"KFP\"");
        assert_eq!(godot_float(12.0), "12.0");
        assert_eq!(godot_float(0.1004), "0.1");
        assert!(crate::game::parse_timestamps(&line_metadata(&l, None)) == Some(vec![13.626]));
    }

    #[test]
    fn never_reuses_a_folder() {
        let d = tempfile::tempdir().unwrap();
        let a = fresh_folder(d.path(), "KFP: Shifu vs Tai Lung");
        assert_eq!(a.file_name().unwrap(), "KFP Shifu vs Tai Lung");
        std::fs::create_dir(&a).unwrap();
        let b = fresh_folder(d.path(), "KFP: Shifu vs Tai Lung");
        assert_eq!(b.file_name().unwrap(), "KFP Shifu vs Tai Lung (2)");
    }
}
