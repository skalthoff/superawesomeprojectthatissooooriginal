//! Readers for SRT, WebVTT and ASS/SSA, and character set detection.

use crate::SubtitleError;
use crate::model::{Cue, TICKS_PER_MS, Track};

/// Decode subtitle bytes to text: a byte-order mark wins, then UTF-8 if
/// the bytes are valid UTF-8, then a guess from the content (old SRT files
/// are often Windows-1252, Windows-1251 or GBK).
#[must_use]
pub fn decode(bytes: &[u8]) -> String {
    if let Some((enc, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        return enc
            .decode_without_bom_handling(&bytes[bom..])
            .0
            .into_owned();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_owned();
    }
    let mut det = chardetng::EncodingDetector::new();
    det.feed(bytes, true);
    let enc = det.guess(None, true);
    enc.decode_without_bom_handling(bytes).0.into_owned()
}

/// Whether this crate can read `format` without ffmpeg.
#[must_use]
pub fn can_parse(format: &str) -> bool {
    matches!(
        crate::canonical_format(format).as_str(),
        "srt" | "vtt" | "ass" | "ssa"
    )
}

/// Parse subtitle text in `format` (`srt`, `vtt`, `ass`, `ssa`).
///
/// # Errors
/// If the format isn't one this crate reads.
pub fn parse(text: &str, format: &str) -> Result<Track, SubtitleError> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut track = match crate::canonical_format(format).as_str() {
        "srt" => parse_srt(&text),
        "vtt" => parse_vtt(&text),
        "ass" | "ssa" => parse_ass(&text),
        other => return Err(SubtitleError::UnsupportedFormat(other.to_owned())),
    };
    track.tidy();
    Ok(track)
}

/// `hh:mm:ss,mmm`, `hh:mm:ss.mmm`, `mm:ss.mmm` or ASS's `h:mm:ss.cc`, in
/// ticks.
fn parse_time(s: &str) -> Option<i64> {
    let s = s.trim();
    let (hms, frac) = match s.rfind([',', '.']) {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => (s, ""),
    };
    let mut parts = hms.split(':').map(|p| p.trim().parse::<i64>());
    let nums: Vec<i64> = parts.by_ref().collect::<Result<_, _>>().ok()?;
    let (h, m, sec) = match nums.as_slice() {
        [h, m, s] => (*h, *m, *s),
        [m, s] => (0, *m, *s),
        _ => return None,
    };
    let frac_digits: String = frac.chars().take_while(char::is_ascii_digit).collect();
    let ms = if frac_digits.is_empty() {
        0
    } else {
        // Scale any number of digits to milliseconds: "5" -> 500, "25" -> 250.
        let mut d = frac_digits;
        d.truncate(3);
        while d.len() < 3 {
            d.push('0');
        }
        d.parse::<i64>().ok()?
    };
    Some((((h * 60 + m) * 60 + sec) * 1000 + ms) * TICKS_PER_MS)
}

/// A `start --> end` timing line.
fn parse_timing(line: &str) -> Option<(i64, i64)> {
    let (a, b) = line.split_once("-->")?;
    // WebVTT puts cue settings after the end time.
    let b = b.split_whitespace().next()?;
    Some((parse_time(a)?, parse_time(b)?))
}

/// Keep `<i>`, `<b>` and `<u>`; drop other tags (`<font>`, VTT classes and
/// voices) and SRT's ASS-style `{\an8}` blocks.
fn clean_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(['<', '{']) {
        out.push_str(&rest[..i]);
        let close = if rest.as_bytes()[i] == b'<' { '>' } else { '}' };
        match rest[i..].find(close) {
            Some(j) => {
                let tag = &rest[i..=i + j];
                let lower = tag.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "<i>" | "</i>" | "<b>" | "</b>" | "<u>" | "</u>"
                ) {
                    out.push_str(&lower);
                } else if close == '}' && !tag.starts_with("{\\") {
                    // Literal braces in text.
                    out.push_str(tag);
                }
                rest = &rest[i + j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out.replace("&nbsp;", " ")
}

fn blocks(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.split("\n\n").map(|b| {
        b.lines()
            .map(|l| l.trim_end_matches([' ', '\t']))
            .skip_while(|l| l.is_empty())
            .collect()
    })
}

fn cue_from_block(lines: &[&str]) -> Option<Cue> {
    let t = lines.iter().position(|l| l.contains("-->"))?;
    let (start, end) = parse_timing(lines[t])?;
    let id = if t > 0 { lines[t - 1].trim() } else { "" };
    let text = lines[t + 1..]
        .iter()
        .map(|l| clean_markup(l.trim()))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Some(Cue {
        id: id.to_owned(),
        start,
        end,
        text,
    })
}

fn parse_srt(text: &str) -> Track {
    // Some files have no blank line between cues; split on timing lines
    // instead of trusting blank lines.
    let lines: Vec<&str> = text.trim_start_matches('\u{feff}').lines().collect();
    let timing: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains("-->") && parse_timing(l).is_some())
        .map(|(i, _)| i)
        .collect();
    let mut cues = Vec::with_capacity(timing.len());
    for (k, &t) in timing.iter().enumerate() {
        let mut end = timing.get(k + 1).copied().unwrap_or(lines.len());
        // The line before the next timing line is that cue's number.
        if k + 1 < timing.len() && end > t + 1 && lines[end - 1].trim().parse::<u64>().is_ok() {
            end -= 1;
        }
        let Some((start, stop)) = parse_timing(lines[t]) else {
            continue;
        };
        let text = lines[t + 1..end]
            .iter()
            .map(|l| clean_markup(l.trim()))
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let id = if t > 0 { lines[t - 1].trim() } else { "" };
        cues.push(Cue {
            id: id.to_owned(),
            start,
            end: stop,
            text,
        });
    }
    Track { cues }
}

fn parse_vtt(text: &str) -> Track {
    let cues = blocks(text)
        .filter(|b| {
            b.first().is_some_and(|l| {
                !l.starts_with("WEBVTT")
                    && !l.starts_with("NOTE")
                    && !l.starts_with("STYLE")
                    && !l.starts_with("REGION")
            })
        })
        .filter_map(|b| cue_from_block(&b))
        .collect();
    Track { cues }
}

/// ASS override blocks to `<i>`/`<b>`/`<u>`, `\N` to line breaks; drawings
/// (`\p1`) are dropped.
fn ass_text(raw: &str) -> String {
    let mut out = String::new();
    let mut drawing = false;
    let mut rest = raw;
    let mut open: Vec<&'static str> = Vec::new();
    while !rest.is_empty() {
        if let Some(body) = rest.strip_prefix('{')
            && let Some(j) = body.find('}')
        {
            let block = &body[..j];
            for tag in block.split('\\').skip(1) {
                let tag = tag.trim();
                let toggle =
                    |name: &'static str, on: bool, out: &mut String, open: &mut Vec<&str>| {
                        let is_open = open.contains(&name);
                        if on && !is_open {
                            out.push_str(&format!("<{name}>"));
                            open.push(name);
                        } else if !on && is_open {
                            out.push_str(&format!("</{name}>"));
                            open.retain(|n| *n != name);
                        }
                    };
                match tag {
                    "i1" => toggle("i", true, &mut out, &mut open),
                    "i0" | "i" => toggle("i", false, &mut out, &mut open),
                    "b1" => toggle("b", true, &mut out, &mut open),
                    "b0" | "b" => toggle("b", false, &mut out, &mut open),
                    "u1" => toggle("u", true, &mut out, &mut open),
                    "u0" | "u" => toggle("u", false, &mut out, &mut open),
                    "r" => {
                        for name in open.drain(..).rev() {
                            out.push_str(&format!("</{name}>"));
                        }
                    }
                    t if t.starts_with('p') && t[1..].parse::<u32>().is_ok() => {
                        drawing = t != "p0";
                    }
                    _ => {}
                }
            }
            rest = &body[j + 1..];
            continue;
        }
        if let Some(r) = rest
            .strip_prefix("\\N")
            .or_else(|| rest.strip_prefix("\\n"))
        {
            if !drawing {
                out.push('\n');
            }
            rest = r;
            continue;
        }
        if let Some(r) = rest.strip_prefix("\\h") {
            if !drawing {
                out.push(' ');
            }
            rest = r;
            continue;
        }
        let c = rest.chars().next().unwrap_or_default();
        if !drawing {
            out.push(c);
        }
        rest = &rest[c.len_utf8()..];
    }
    for name in open.into_iter().rev() {
        out.push_str(&format!("</{name}>"));
    }
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_ass(text: &str) -> Track {
    let mut in_events = false;
    let mut fields: Vec<String> = [
        "layer", "start", "end", "style", "name", "marginl", "marginr", "marginv", "effect", "text",
    ]
    .map(String::from)
    .to_vec();
    let mut cues = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_events = line.eq_ignore_ascii_case("[events]");
            continue;
        }
        if !in_events {
            continue;
        }
        if let Some(f) = line.strip_prefix("Format:") {
            fields = f
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .collect();
            continue;
        }
        let Some(rest) = line.strip_prefix("Dialogue:") else {
            continue;
        };
        let values: Vec<&str> = rest.trim_start().splitn(fields.len(), ',').collect();
        let get = |name: &str| {
            fields
                .iter()
                .position(|f| f == name)
                .and_then(|i| values.get(i).copied())
        };
        let (Some(start), Some(end), Some(raw)) = (
            get("start").and_then(parse_time),
            get("end").and_then(parse_time),
            get("text"),
        ) else {
            continue;
        };
        cues.push(Cue {
            id: String::new(),
            start,
            end,
            text: ass_text(raw),
        });
    }
    for (i, c) in cues.iter_mut().enumerate() {
        c.id = (i + 1).to_string();
    }
    Track { cues }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1000 * TICKS_PER_MS;

    #[test]
    fn srt() {
        let t = parse(
            "\u{feff}1\r\n00:00:01,500 --> 00:00:03,000\r\n<i>Hello</i>\r\n{\\an8}<font color=\"red\">world</font>\r\n\r\n\
             2\r\n00:01:00,000 --> 00:01:02,250\r\nSecond\r\n3\r\n00:01:05,000 --> 00:01:06,000\r\nNo gap before me\r\n",
            "subrip",
        )
        .unwrap();
        assert_eq!(t.cues.len(), 3);
        assert_eq!(t.cues[0].start, 1500 * TICKS_PER_MS);
        assert_eq!(t.cues[0].text, "<i>Hello</i>\nworld");
        assert_eq!(t.cues[1].end, 62 * S + 250 * TICKS_PER_MS);
        assert_eq!(t.cues[1].text, "Second");
        assert_eq!(t.cues[2].text, "No gap before me");
    }

    #[test]
    fn vtt() {
        let t = parse(
            "WEBVTT\n\nNOTE a comment\n\nSTYLE\n::cue { color: red }\n\n\
             intro\n00:05.000 --> 00:07.500 line:90%\n<v Bob>Hi <c.loud>there</c>\n\n\
             01:00:00.000 --> 01:00:01.000\nLate\n",
            "vtt",
        )
        .unwrap();
        assert_eq!(t.cues.len(), 2);
        assert_eq!(t.cues[0].id, "intro");
        assert_eq!(t.cues[0].start, 5 * S);
        assert_eq!(t.cues[0].text, "Hi there");
        assert_eq!(t.cues[1].start, 3600 * S);
    }

    #[test]
    fn ass() {
        let t = parse(
            "[Script Info]\nTitle: x\n\n[V4+ Styles]\nFormat: Name, Fontname\nStyle: Default,Arial\n\n\
             [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
             Dialogue: 0,0:00:02.00,0:00:04.50,Default,,0,0,0,,{\\i1}Hi{\\i0}, you\\Nthere\n\
             Comment: 0,0:00:03.00,0:00:04.00,Default,,0,0,0,,ignored\n\
             Dialogue: 0,0:00:01.00,0:00:02.00,Sign,,0,0,0,,{\\p1}m 0 0 l 100 0{\\p0}\n\
             Dialogue: 0,0:00:00.50,0:00:01.00,Default,,0,0,0,,First\\hword\n",
            "ass",
        )
        .unwrap();
        // The drawing-only cue is empty and dropped; the rest are sorted.
        assert_eq!(t.cues.len(), 2);
        assert_eq!(t.cues[0].text, "First word");
        assert_eq!(t.cues[1].start, 2 * S);
        assert_eq!(t.cues[1].end, 4 * S + 500 * TICKS_PER_MS);
        assert_eq!(t.cues[1].text, "<i>Hi</i>, you\nthere");
    }

    #[test]
    fn decodes_legacy_charsets() {
        // "Café" in Windows-1252, and with a UTF-16LE BOM.
        assert_eq!(
            decode(b"Caf\xe9 au lait, s'il vous pla\xeet"),
            "Café au lait, s'il vous plaît"
        );
        assert_eq!(decode(b"\xff\xfeC\0a\0f\0\xe9\0"), "Café");
        assert_eq!(decode("Grüße".as_bytes()), "Grüße");
    }
}
