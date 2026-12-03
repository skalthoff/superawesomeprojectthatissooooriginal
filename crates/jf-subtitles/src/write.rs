//! Writers for the formats clients ask for, matching upstream's output.

use std::fmt::Write as _;

use crate::SubtitleError;
use crate::model::{TICKS_PER_MS, Track};

/// Whether this crate can write `format`.
#[must_use]
pub fn can_write(format: &str) -> bool {
    matches!(
        crate::canonical_format(format).as_str(),
        "srt" | "vtt" | "ass" | "ssa" | "ttml" | "json"
    )
}

/// Write `track` as `format`.
///
/// # Errors
/// If the format isn't one this crate writes.
pub fn write(track: &Track, format: &str) -> Result<String, SubtitleError> {
    Ok(match crate::canonical_format(format).as_str() {
        "vtt" => vtt(track),
        "srt" => srt(track),
        "ass" => ass(track, true),
        "ssa" => ass(track, false),
        "ttml" => ttml(track),
        "json" => json(track),
        other => return Err(SubtitleError::UnsupportedFormat(other.to_owned())),
    })
}

/// `(h, m, s, ms)` of a tick count; negative values clamp to zero.
fn hmsm(ticks: i64) -> (i64, i64, i64, i64) {
    let ms = ticks.max(0) / TICKS_PER_MS;
    (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

fn strip_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for c in text.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// Escape `&` and `<` that aren't one of our own style tags.
fn escape_html(text: &str) -> String {
    const TAGS: [&str; 6] = ["<i>", "</i>", "<b>", "</b>", "<u>", "</u>"];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if c == '<'
            && let Some(t) = TAGS.iter().find(|t| rest.starts_with(**t))
        {
            out.push_str(t);
            rest = &rest[t.len()..];
            continue;
        }
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            _ => out.push(c),
        }
        rest = &rest[c.len_utf8()..];
    }
    out
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn vtt(track: &Track) -> String {
    let mut out = String::from(
        "WEBVTT\n\nRegion: id:subtitle width:80% lines:3 regionanchor:50%,100% viewportanchor:50%,90%\n\n",
    );
    for c in &track.cues {
        // Start and end must differ, as upstream ensures.
        let end = if c.end <= c.start {
            c.start + TICKS_PER_MS
        } else {
            c.end
        };
        let (h1, m1, s1, f1) = hmsm(c.start);
        let (h2, m2, s2, f2) = hmsm(end);
        let _ = writeln!(
            out,
            "{h1:02}:{m1:02}:{s1:02}.{f1:03} --> {h2:02}:{m2:02}:{s2:02}.{f2:03} region:subtitle line:90%"
        );
        out.push_str(&escape_html(&c.text));
        out.push_str("\n\n");
    }
    out
}

fn srt(track: &Track) -> String {
    let mut out = String::new();
    for (i, c) in track.cues.iter().enumerate() {
        let (h1, m1, s1, f1) = hmsm(c.start);
        let (h2, m2, s2, f2) = hmsm(c.end);
        let _ = write!(
            out,
            "{}\n{h1:02}:{m1:02}:{s1:02},{f1:03} --> {h2:02}:{m2:02}:{s2:02},{f2:03}\n{}\n\n",
            i + 1,
            c.text
        );
    }
    out
}

fn ass_time(ticks: i64) -> String {
    let (h, m, s, ms) = hmsm(ticks);
    format!("{h}:{m:02}:{s:02}.{:02}", ms / 10)
}

fn ass_markup(text: &str) -> String {
    text.replace("<i>", "{\\i1}")
        .replace("</i>", "{\\i0}")
        .replace("<b>", "{\\b1}")
        .replace("</b>", "{\\b0}")
        .replace("<u>", "{\\u1}")
        .replace("</u>", "{\\u0}")
        .replace('\n', "\\N")
}

fn ass(track: &Track, v4plus: bool) -> String {
    let mut out = String::from("[Script Info]\nTitle: Jellyfin transcoded subtitle\n");
    if v4plus {
        out.push_str(
            "ScriptType: v4.00+\n\n[V4+ Styles]\n\
             Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
             Style: Default,Arial,20,&H00FFFFFF,&H00FFFFFF,&H19333333,&H910E0807,0,0,0,0,100,100,0,0,0,1,0,2,10,10,10,1\n\n\
             [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
        );
    } else {
        out.push_str(
            "ScriptType: v4.00\n\n[V4 Styles]\n\
             Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, TertiaryColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, AlphaLevel, Encoding\n\
             Style: Default,Arial,20,16777215,16777215,16777215,0,0,0,1,1,0,2,10,10,10,0,1\n\n\
             [Events]\nFormat: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
        );
    }
    let lead = if v4plus { "0" } else { "Marked=0" };
    for c in &track.cues {
        let _ = writeln!(
            out,
            "Dialogue: {lead},{},{},Default,,0,0,0,,{}",
            ass_time(c.start),
            ass_time(c.end),
            ass_markup(&c.text)
        );
    }
    out
}

fn ttml(track: &Track) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <tt xmlns=\"http://www.w3.org/ns/ttml\" xmlns:tts=\"http://www.w3.org/2006/04/ttaf1#styling\" lang=\"no\">\n\
         <head>\n<styling>\n<style id=\"italic\" tts:fontStyle=\"italic\" />\n\
         <style id=\"left\" tts:textAlign=\"left\" />\n<style id=\"center\" tts:textAlign=\"center\" />\n\
         <style id=\"right\" tts:textAlign=\"right\" />\n</styling>\n</head>\n<body>\n<div>\n",
    );
    for c in &track.cues {
        let text = xml_escape(&strip_tags(&c.text)).replace('\n', "<br/>");
        let (h1, m1, s1, f1) = hmsm(c.start);
        let (h2, m2, s2, f2) = hmsm(c.end);
        let _ = writeln!(
            out,
            "<p begin=\"{h1:02}:{m1:02}:{s1:02}.{f1:03}\" end=\"{h2:02}:{m2:02}:{s2:02}.{f2:03}\">{text}</p>"
        );
    }
    out.push_str("</div>\n</body>\n</tt>\n");
    out
}

fn json(track: &Track) -> String {
    let events: Vec<serde_json::Value> = track
        .cues
        .iter()
        .enumerate()
        .map(|(i, c)| {
            serde_json::json!({
                "Id": if c.id.is_empty() { (i + 1).to_string() } else { c.id.clone() },
                "Text": c.text,
                "StartPositionTicks": c.start,
                "EndPositionTicks": c.end,
            })
        })
        .collect();
    serde_json::json!({ "TrackEvents": events }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    fn sample() -> Track {
        parse(
            "1\n00:00:01,000 --> 00:00:02,500\n<i>Tom & Jerry</i>\nline two\n\n2\n01:02:03,040 --> 01:02:04,000\na < b\n",
            "srt",
        )
        .unwrap()
    }

    #[test]
    fn vtt_output() {
        let v = write(&sample(), "vtt").unwrap();
        assert!(v.starts_with("WEBVTT\n"));
        assert!(v.contains(
            "00:00:01.000 --> 00:00:02.500 region:subtitle line:90%\n<i>Tom &amp; Jerry</i>\nline two\n\n"
        ));
        assert!(v.contains("01:02:03.040 --> 01:02:04.000"));
        assert!(v.contains("a &lt; b"));
        // And it reads back.
        assert_eq!(parse(&v, "vtt").unwrap().cues.len(), 2);
    }

    #[test]
    fn srt_round_trip() {
        let s = write(&sample(), "srt").unwrap();
        assert!(
            s.starts_with("1\n00:00:01,000 --> 00:00:02,500\n<i>Tom & Jerry</i>\nline two\n\n2\n")
        );
        assert_eq!(parse(&s, "srt").unwrap(), {
            let mut t = sample();
            t.cues[0].id = "1".into();
            t.cues[1].id = "2".into();
            t
        });
    }

    #[test]
    fn ass_and_json() {
        let a = write(&sample(), "ass").unwrap();
        assert!(a.contains(
            "Dialogue: 0,0:00:01.00,0:00:02.50,Default,,0,0,0,,{\\i1}Tom & Jerry{\\i0}\\Nline two"
        ));
        let back = parse(&a, "ass").unwrap();
        assert_eq!(back.cues[0].text, "<i>Tom & Jerry</i>\nline two");

        let j: serde_json::Value = serde_json::from_str(&write(&sample(), "js").unwrap()).unwrap();
        assert_eq!(
            j["TrackEvents"][1]["StartPositionTicks"],
            37_230_400_000_i64
        );
        assert_eq!(j["TrackEvents"][0]["Id"], "1");
    }

    #[test]
    fn ttml_escapes() {
        let t = write(&sample(), "ttml").unwrap();
        assert!(t.contains(
            "<p begin=\"00:00:01.000\" end=\"00:00:02.500\">Tom &amp; Jerry<br/>line two</p>"
        ));
    }
}
