//! How a client gets a subtitle track: a port of upstream's
//! `StreamBuilder.GetSubtitleProfile`.
//!
//! Clients list the subtitle formats they handle in their device profile
//! (`SubtitleProfiles`), each with a method: `Embed` (left in the stream),
//! `External` (fetched as a separate file), `Hls` (a subtitle playlist in
//! an HLS stream) or `Encode` (burned into the video). This picks the
//! cheapest method that works, falling back to burning in.

use jf_core::media::{MediaStream, is_text_subtitle};
use serde::Deserialize;

/// Upstream's `SubtitleDeliveryMethod`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
pub enum Method {
    #[default]
    Encode,
    Embed,
    External,
    Hls,
    Drop,
}

impl Method {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Encode => "Encode",
            Self::Embed => "Embed",
            Self::External => "External",
            Self::Hls => "Hls",
            Self::Drop => "Drop",
        }
    }
}

/// One entry of a device profile's `SubtitleProfiles`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SubtitleProfile {
    pub format: Option<String>,
    pub method: Method,
    pub language: Option<String>,
    pub container: Option<String>,
}

/// How the video itself is delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayMethod {
    DirectPlay,
    DirectStream,
    Transcode,
}

/// The chosen method and the format to deliver in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub method: Method,
    pub format: String,
}

/// Upstream's `ContainerHelper.ContainsContainer`: whether a
/// comma-separated profile list (empty means any, a leading `-` means
/// "all but") admits `value`.
fn list_contains(list: Option<&str>, value: Option<&str>) -> bool {
    let list = list.unwrap_or_default().trim();
    if list.is_empty() {
        return true;
    }
    let (negate, list) = match list.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, list),
    };
    let values: Vec<&str> = value
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .collect();
    let hit = list
        .split(',')
        .map(str::trim)
        .any(|l| values.iter().any(|v| v.eq_ignore_ascii_case(l)));
    hit != negate
}

fn supports_language(p: &SubtitleProfile, language: Option<&str>) -> bool {
    if p.language.as_deref().is_none_or(str::is_empty) {
        return true;
    }
    let lang = language.filter(|l| !l.is_empty()).unwrap_or("und");
    list_contains(p.language.as_deref(), Some(lang))
}

/// Upstream's `SupportsSubtitleConversionTo`: text to text, but nothing
/// from or to ASS/SSA (styling would be lost).
fn converts_to(s: &MediaStream, to: &str) -> bool {
    let from = s.codec.as_deref().unwrap_or_default();
    s.is_text_subtitle_stream
        && !["ass", "ssa"].iter().any(|f| from.eq_ignore_ascii_case(f))
        && !["ass", "ssa"].iter().any(|f| to.eq_ignore_ascii_case(f))
}

fn embed_supported(container: Option<&str>) -> bool {
    let Some(c) = container.filter(|c| !c.is_empty()) else {
        return false;
    };
    if list_contains(Some("ts,mpegts,mp4"), Some(c)) {
        return false;
    }
    list_contains(Some("mkv,matroska"), Some(c))
}

fn external(
    s: &MediaStream,
    profiles: &[SubtitleProfile],
    play: PlayMethod,
    allow_conversion: bool,
) -> Option<Choice> {
    let codec = s.codec.as_deref().unwrap_or_default();
    for p in profiles {
        if !matches!(p.method, Method::External | Method::Hls) {
            continue;
        }
        if p.method == Method::Hls && play != PlayMethod::Transcode {
            continue;
        }
        if !supports_language(p, s.language.as_deref()) {
            continue;
        }
        let format = p.format.as_deref().unwrap_or_default();
        let fits = (p.method == Method::External
            && s.is_text_subtitle_stream == is_text_subtitle(format))
            || (p.method == Method::Hls && s.is_text_subtitle_stream);
        if !fits {
            continue;
        }
        if codec.eq_ignore_ascii_case(format) {
            return Some(Choice {
                method: p.method,
                format: format.to_owned(),
            });
        }
        if allow_conversion
            && s.is_text_subtitle_stream
            && s.supports_external_stream
            && converts_to(s, format)
        {
            return Some(Choice {
                method: p.method,
                format: format.to_owned(),
            });
        }
    }
    None
}

/// Choose how to deliver subtitle stream `s`.
///
/// `container` is the container the client receives (the file's for
/// direct play, the transcode's otherwise); `hls` is whether a transcode is
/// delivered as HLS.
#[must_use]
pub fn choose(
    s: &MediaStream,
    profiles: &[SubtitleProfile],
    play: PlayMethod,
    container: Option<&str>,
    hls: bool,
) -> Choice {
    let codec = s.codec.as_deref().unwrap_or_default();
    if !s.is_external && (play != PlayMethod::Transcode || !hls) {
        let embeddable = |p: &&SubtitleProfile| {
            p.method == Method::Embed
                && supports_language(p, s.language.as_deref())
                && list_contains(p.container.as_deref(), container)
                && (play != PlayMethod::Transcode || embed_supported(container))
        };
        // The same format, then one it converts to.
        for p in profiles.iter().filter(embeddable) {
            let f = p.format.as_deref().unwrap_or_default();
            if s.is_text_subtitle_stream == is_text_subtitle(f) && f.eq_ignore_ascii_case(codec) {
                return Choice {
                    method: Method::Embed,
                    format: f.to_owned(),
                };
            }
        }
        // Converting needs a remux or transcode; direct play sends the file
        // as it is.
        for p in profiles
            .iter()
            .filter(embeddable)
            .filter(|_| play != PlayMethod::DirectPlay)
        {
            let f = p.format.as_deref().unwrap_or_default();
            if converts_to(s, f) {
                return Choice {
                    method: Method::Embed,
                    format: f.to_owned(),
                };
            }
        }
    }
    external(s, profiles, play, false)
        .or_else(|| external(s, profiles, play, true))
        .unwrap_or_else(|| Choice {
            method: Method::Encode,
            format: codec.to_owned(),
        })
}

/// The subtitle profiles of the official web client in a typical desktop
/// browser, used when a client sends no device profile.
#[must_use]
pub fn web_defaults() -> Vec<SubtitleProfile> {
    ["vtt", "ass", "ssa", "pgssub"]
        .iter()
        .map(|f| SubtitleProfile {
            format: Some((*f).to_owned()),
            method: Method::External,
            ..SubtitleProfile::default()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(codec: &str, external: bool) -> MediaStream {
        let mut s = MediaStream {
            kind: "Subtitle".into(),
            codec: Some(codec.into()),
            is_external: external,
            ..MediaStream::default()
        };
        s.finish();
        s
    }

    fn profile(f: &str, m: Method) -> SubtitleProfile {
        SubtitleProfile {
            format: Some(f.into()),
            method: m,
            ..SubtitleProfile::default()
        }
    }

    #[test]
    fn web_client() {
        let web = web_defaults();
        let c = |s: &MediaStream, play| choose(s, &web, play, Some("mkv"), true);
        // Text converts to WebVTT; ASS stays ASS for the JS renderer.
        assert_eq!(
            c(&sub("subrip", false), PlayMethod::DirectPlay).format,
            "vtt"
        );
        assert_eq!(c(&sub("ass", false), PlayMethod::DirectPlay).format, "ass");
        let pgs = c(&sub("PGSSUB", false), PlayMethod::DirectPlay);
        assert_eq!(pgs.method, Method::External);
        assert_eq!(pgs.format, "pgssub");
        // DVD bitmaps can only be burned in.
        assert_eq!(
            c(&sub("DVDSUB", false), PlayMethod::Transcode).method,
            Method::Encode
        );
    }

    #[test]
    fn embed_and_hls() {
        let profiles = vec![
            profile("srt", Method::Embed),
            profile("vtt", Method::Hls),
            profile("vtt", Method::External),
        ];
        let srt = sub("subrip", false);
        // Direct play of an mkv: "subrip" isn't "srt" by name, and the file
        // goes out unchanged, so it can't be embedded; a remux converts it.
        assert_eq!(
            choose(&srt, &profiles, PlayMethod::DirectPlay, Some("mkv"), false).method,
            Method::External
        );
        assert_eq!(
            choose(
                &srt,
                &profiles,
                PlayMethod::DirectStream,
                Some("mkv"),
                false
            )
            .method,
            Method::Embed
        );
        // HLS transcode: never embed, prefer the HLS playlist.
        assert_eq!(
            choose(&srt, &profiles, PlayMethod::Transcode, Some("ts"), true),
            Choice {
                method: Method::Hls,
                format: "vtt".into()
            }
        );
        // A transcode to mp4 can't carry embedded subs; the first fitting
        // non-embed profile wins, as upstream.
        assert_eq!(
            choose(&srt, &profiles, PlayMethod::Transcode, Some("mp4"), false).method,
            Method::Hls
        );
        assert_eq!(
            choose(
                &srt,
                &profiles[2..],
                PlayMethod::Transcode,
                Some("mp4"),
                false
            )
            .method,
            Method::External
        );
    }

    #[test]
    fn language_and_lists() {
        assert!(list_contains(None, Some("mkv")));
        assert!(list_contains(Some("mkv,webm"), Some("webm")));
        assert!(!list_contains(Some("-mkv"), Some("mkv")));
        let p = SubtitleProfile {
            language: Some("eng,und".into()),
            ..profile("vtt", Method::External)
        };
        assert!(supports_language(&p, None));
        assert!(!supports_language(&p, Some("ger")));
    }
}
