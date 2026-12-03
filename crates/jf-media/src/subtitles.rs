//! Subtitle files next to a video: `Movie.srt`, `Movie.en.srt`,
//! `Movie.eng.forced.srt`, `Movie.English.sdh.ass`, ...

use std::path::Path;

use jf_core::media::MediaStream;

fn culture_code(token: &str) -> Option<String> {
    let lower = token.to_lowercase();
    jf_core::localization::cultures()
        .iter()
        .find(|c| {
            c.two_letter_iso_language_name == lower
                || c.three_letter_iso_language_name.as_deref() == Some(lower.as_str())
                || c.three_letter_iso_language_names.contains(&lower)
                || c.display_name.eq_ignore_ascii_case(token)
                || c.name.eq_ignore_ascii_case(token)
        })
        .map(|c| {
            c.three_letter_iso_language_name
                .clone()
                .unwrap_or_else(|| c.two_letter_iso_language_name.clone())
        })
}

fn codec_for(ext: &str) -> &'static str {
    match ext {
        "srt" => "subrip",
        "ass" => "ass",
        "ssa" => "ssa",
        "vtt" => "webvtt",
        "sub" => "sub",
        "sup" => "pgssub",
        "idx" => "dvdsub",
        "smi" | "sami" => "smi",
        "ttml" => "ttml",
        _ => "subrip",
    }
}

/// External subtitles for the video at `video_path`, numbered from
/// `first_index` (after the file's own streams).
#[must_use]
pub fn external_subtitles(video_path: &Path, first_index: i32) -> Vec<MediaStream> {
    let (Some(dir), Some(stem)) = (
        video_path.parent(),
        video_path.file_stem().and_then(|s| s.to_str()),
    ) else {
        return Vec::new();
    };
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let stem_lower = stem.to_lowercase();
    let mut files: Vec<(String, String)> = read
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            let path = e.path().to_str()?.to_owned();
            Some((name, path))
        })
        .filter(|(name, path)| {
            let lower = name.to_lowercase();
            jf_naming::extensions::is_subtitle(path)
                && lower.starts_with(&stem_lower)
                && lower[stem_lower.len()..].starts_with('.')
                // .sub files that come with an .idx are read through the .idx.
                && !(lower.ends_with(".sub")
                    && Path::new(path).with_extension("idx").exists())
        })
        .collect();
    files.sort();

    let mut out = Vec::new();
    for (i, (name, path)) in files.into_iter().enumerate() {
        let rest = &name[stem.len() + 1..];
        let mut tokens: Vec<&str> = rest.split('.').collect();
        let ext = tokens.pop().unwrap_or_default().to_lowercase();
        let mut s = MediaStream {
            kind: "Subtitle".into(),
            index: first_index + i32::try_from(i).unwrap_or(0),
            codec: Some(codec_for(&ext).to_owned()),
            is_external: true,
            path: Some(path),
            ..MediaStream::default()
        };
        let mut title = Vec::new();
        for t in tokens {
            match t.to_lowercase().as_str() {
                "forced" | "foreign" => s.is_forced = true,
                "default" => s.is_default = true,
                "sdh" | "cc" | "hi" => s.is_hearing_impaired = true,
                _ => match culture_code(t) {
                    Some(code) if s.language.is_none() => s.language = Some(code),
                    _ => title.push(t),
                },
            }
        }
        if !title.is_empty() {
            s.title = Some(title.join("."));
        }
        s.finish();
        out.push(s);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_and_labels_subtitles() {
        let dir = tempfile::tempdir().unwrap();
        for f in [
            "Movie (2000).mkv",
            "Movie (2000).srt",
            "Movie (2000).en.forced.srt",
            "Movie (2000).ger.sdh.ass",
            "Movie (2000).English.vtt",
            "Other.en.srt",
        ] {
            std::fs::write(dir.path().join(f), b"x").unwrap();
        }
        let subs = external_subtitles(&dir.path().join("Movie (2000).mkv"), 3);
        assert_eq!(subs.len(), 4);
        let by = |suffix: &str| {
            subs.iter()
                .find(|s| s.path.as_deref().unwrap().ends_with(suffix))
                .unwrap()
        };
        assert_eq!(by(".en.forced.srt").language.as_deref(), Some("eng"));
        assert!(by(".en.forced.srt").is_forced);
        assert!(by(".ger.sdh.ass").is_hearing_impaired);
        assert_eq!(by(".ger.sdh.ass").codec.as_deref(), Some("ass"));
        assert_eq!(by(".English.vtt").language.as_deref(), Some("eng"));
        assert_eq!(by("Movie (2000).srt").language, None);
        assert!(subs.iter().all(|s| s.is_external && s.index >= 3));
    }
}
