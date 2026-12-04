//! Media facts about a file (streams, chapters, container), stored in the
//! JSON shape of Jellyfin's `MediaStream` so the API can serve them as-is.

use serde::{Deserialize, Serialize};

/// A stream inside a media file, or an external subtitle file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct MediaStream {
    /// `Video`, `Audio`, `Subtitle`, `EmbeddedImage`, `Data`, `Lyric`.
    #[serde(rename = "Type")]
    pub kind: String,
    pub index: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bit_rate: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_frame_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub real_frame_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pixel_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_frames: Option<i32>,
    pub is_interlaced: bool,
    #[serde(rename = "IsAVC", skip_serializing_if = "Option::is_none")]
    pub is_avc: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_anamorphic: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_range: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_space: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_transfer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_primaries: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dv_version_major: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dv_version_minor: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dv_profile: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dv_level: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpu_present_flag: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub el_present_flag: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bl_present_flag: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dv_bl_signal_compatibility_id: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_layout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<i32>,
    pub is_default: bool,
    pub is_forced: bool,
    pub is_hearing_impaired: bool,
    pub is_original: bool,
    pub is_external: bool,
    /// For external subtitles: the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,

    // Derived by `finish`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_range: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_range_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_do_vi_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_spatial_format: Option<String>,
    pub is_text_subtitle_stream: bool,
    pub supports_external_stream: bool,
}

/// Language codes that say nothing about the language.
const SPECIAL_CODES: &[&str] = &["mis", "mul", "und", "zxx"];

fn first_upper(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

fn language_name(code: &str) -> String {
    let lower = code.to_ascii_lowercase();
    crate::localization::cultures()
        .iter()
        .find(|c| {
            c.three_letter_iso_language_names.contains(&lower)
                || c.three_letter_iso_language_name.as_deref() == Some(lower.as_str())
                || c.two_letter_iso_language_name == lower
        })
        .map_or_else(|| code.to_owned(), |c| c.display_name.clone())
}

/// Upstream's `IsTextFormat`: everything but bitmap subtitle formats.
#[must_use]
pub fn is_text_subtitle(codec: &str) -> bool {
    let c = codec.to_ascii_lowercase();
    c.contains("microdvd")
        || (!c.contains("pgs")
            && !c.contains("dvdsub")
            && !c.contains("vobsub")
            && !c.contains("dvbsub")
            && c != "sup"
            && c != "sub")
}

/// Upstream's `IsPgsFormat`.
#[must_use]
pub fn is_pgs_subtitle(codec: &str) -> bool {
    let c = codec.to_ascii_lowercase();
    c.contains("pgs") || c == "sup"
}

/// Upstream's `AudioCodec.GetFriendlyName`.
#[must_use]
pub fn audio_codec_name(codec: &str) -> String {
    match codec.to_ascii_lowercase().as_str() {
        "ac3" => "Dolby Digital".to_owned(),
        "eac3" => "Dolby Digital+".to_owned(),
        "dca" => "DTS".to_owned(),
        _ => codec.to_uppercase(),
    }
}

fn with_title(title: Option<&str>, attributes: &[String], sep: &str) -> String {
    match title.filter(|t| !t.is_empty()) {
        Some(t) => {
            let lower = t.to_lowercase();
            let mut out = t.to_owned();
            for a in attributes {
                if !lower.contains(&a.to_lowercase()) {
                    out.push_str(" - ");
                    out.push_str(a);
                }
            }
            out
        }
        None => attributes.join(sep),
    }
}

impl MediaStream {
    /// Fill in the derived fields, as upstream's `MediaStream` computes
    /// them.
    pub fn finish(&mut self) {
        let (range, range_type) = self.color_range();
        self.video_range = range.map(str::to_owned);
        self.video_range_type = range_type.map(str::to_owned);
        self.video_do_vi_title = self.dovi_title();
        self.audio_spatial_format = (self.kind == "Audio").then(|| {
            let p = self.profile.as_deref().unwrap_or_default().to_lowercase();
            if p.contains("dolby atmos") {
                "DolbyAtmos"
            } else if p.contains("dts:x") {
                "DTSX"
            } else {
                "None"
            }
            .to_owned()
        });
        self.is_text_subtitle_stream =
            self.kind == "Subtitle" && self.codec.as_deref().is_some_and(is_text_subtitle);
        // Upstream's `StreamSupportsExternalStream`: external files, text,
        // and PGS (extracted to .sup for clients that draw it themselves).
        self.supports_external_stream = self.kind == "Subtitle"
            && (self.is_external
                || self.is_text_subtitle_stream
                || self.codec.as_deref().is_some_and(is_pgs_subtitle));
        self.display_title = self.compute_display_title();
    }

    fn resolution_text(&self) -> Option<&'static str> {
        let (w, h) = (self.width?, self.height?);
        let i = self.is_interlaced;
        let pick = |p: &'static str, il: &'static str| if i { il } else { p };
        Some(match (w, h) {
            (..=256, ..=144) => pick("144p", "144i"),
            (..=426, ..=240) => pick("240p", "240i"),
            (..=640, ..=360) => pick("360p", "360i"),
            (..=682, ..=384) => pick("384p", "384i"),
            (..=720, ..=404) => pick("404p", "404i"),
            (..=854, ..=480) => pick("480p", "480i"),
            (..=960, ..=544) => pick("540p", "540i"),
            (..=1024, ..=576) => pick("576p", "576i"),
            (..=1280, ..=962) => pick("720p", "720i"),
            (..=2560, ..=1440) => pick("1080p", "1080i"),
            (..=4096, ..=3072) => "4K",
            (..=8192, ..=6144) => "8K",
            _ => return None,
        })
    }

    fn dovi_title(&self) -> Option<String> {
        let profile = self.dv_profile?;
        if self.rpu_present_flag != Some(1)
            || self.bl_present_flag != Some(1)
            || !matches!(profile, 4 | 5 | 7 | 8 | 9 | 10)
        {
            return None;
        }
        let compat = self.dv_bl_signal_compatibility_id.unwrap_or(0);
        let mut title = format!("Dolby Vision Profile {profile}");
        if compat > 0 {
            title.push_str(&format!(".{compat}"));
        }
        Some(match compat {
            1 | 6 => format!("{title} (HDR10)"),
            2 => format!("{title} (SDR)"),
            4 => format!("{title} (HLG)"),
            _ => title,
        })
    }

    /// Upstream's `GetVideoColorRange` (HDR10+ detection, which needs a
    /// frame scan, is not done).
    fn color_range(&self) -> (Option<&'static str>, Option<&'static str>) {
        if self.kind != "Video" {
            return (None, None);
        }
        let eq =
            |a: &Option<String>, b: &str| a.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(b));
        let is_pq = eq(&self.color_transfer, "smpte2084");
        let is_hlg = eq(&self.color_transfer, "arib-std-b67");
        let base = if is_pq || is_hlg { "HDR" } else { "SDR" };
        let profile = self.dv_profile.unwrap_or(0);
        let compat = self.dv_bl_signal_compatibility_id.unwrap_or(-1);
        let is_dovi_profile = matches!(profile, 5 | 7 | 8 | 10);
        let is_dovi_flag = self.rpu_present_flag == Some(1)
            && self.bl_present_flag == Some(1)
            && matches!(compat, 0 | 1 | 4 | 2 | 6);
        let dovi_tag = ["dovi", "dvh1", "dvhe", "dav1"]
            .iter()
            .any(|t| eq(&self.codec_tag, t));
        if (is_dovi_profile && is_dovi_flag) || dovi_tag {
            let set = match profile {
                5 => ("HDR", "DOVI"),
                8 => match compat {
                    1 => ("HDR", "DOVIWithHDR10"),
                    4 => ("HDR", "DOVIWithHLG"),
                    2 => ("SDR", "DOVIWithSDR"),
                    _ => (base, "DOVIInvalid"),
                },
                7 => ("HDR", "DOVIWithEL"),
                10 => match compat {
                    0 => ("HDR", "DOVI"),
                    1 => ("HDR", "DOVIWithHDR10"),
                    2 => ("SDR", "DOVIWithSDR"),
                    4 => ("HDR", "DOVIWithHLG"),
                    _ => (base, "DOVIInvalid"),
                },
                _ => ("SDR", "SDR"),
            };
            let expected = match set.1 {
                "DOVIWithHDR10" | "DOVIWithEL" => Some("smpte2084"),
                "DOVIWithHLG" => Some("arib-std-b67"),
                _ => None,
            };
            if let Some(t) = expected
                && (!eq(&self.color_space, "bt2020nc")
                    || !eq(&self.color_transfer, t)
                    || !eq(&self.color_primaries, "bt2020"))
            {
                return (Some(base), Some("DOVIInvalid"));
            }
            return (Some(set.0), Some(set.1));
        }
        if is_pq {
            (Some("HDR"), Some("HDR10"))
        } else if is_hlg {
            (Some("HDR"), Some("HLG"))
        } else {
            (Some("SDR"), Some("SDR"))
        }
    }

    fn compute_display_title(&self) -> Option<String> {
        let language = self.language.as_deref().filter(|l| !l.is_empty());
        match self.kind.as_str() {
            "Audio" => {
                let mut a = Vec::new();
                if let Some(l) = language
                    && !SPECIAL_CODES.iter().any(|s| s.eq_ignore_ascii_case(l))
                {
                    a.push(first_upper(&language_name(l)));
                }
                match (&self.profile, &self.codec) {
                    (Some(p), _) if !p.is_empty() && !p.eq_ignore_ascii_case("lc") => {
                        a.push(p.clone());
                    }
                    (_, Some(c)) if !c.is_empty() => a.push(audio_codec_name(c)),
                    _ => {}
                }
                if let Some(cl) = self.channel_layout.as_deref().filter(|c| !c.is_empty()) {
                    a.push(first_upper(cl));
                } else if let Some(ch) = self.channels {
                    a.push(format!("{ch} ch"));
                }
                if self.is_default {
                    a.push("Default".into());
                }
                if self.is_external {
                    a.push("External".into());
                }
                if self.is_original {
                    a.push("Original".into());
                }
                Some(with_title(self.title.as_deref(), &a, " - "))
            }
            "Video" => {
                let mut a = Vec::new();
                if let Some(r) = self.resolution_text() {
                    a.push(r.to_owned());
                }
                if let Some(c) = self.codec.as_deref().filter(|c| !c.is_empty()) {
                    a.push(c.to_uppercase());
                }
                if let Some(t) = &self.video_do_vi_title {
                    a.push(t.clone());
                } else if let Some(r) = &self.video_range {
                    a.push(r.clone());
                }
                Some(with_title(self.title.as_deref(), &a, " "))
            }
            "Subtitle" => {
                let mut a = vec![match language {
                    Some(l) => first_upper(&language_name(l)),
                    None => "Und".to_owned(),
                }];
                if self.is_hearing_impaired {
                    a.push("Hearing Impaired".into());
                }
                if self.is_default {
                    a.push("Default".into());
                }
                if self.is_forced {
                    a.push("Forced".into());
                }
                if let Some(c) = self.codec.as_deref().filter(|c| !c.is_empty()) {
                    a.push(c.to_uppercase());
                }
                if self.is_external {
                    a.push("External".into());
                }
                Some(with_title(self.title.as_deref(), &a, " - "))
            }
            _ => None,
        }
    }
}

/// A chapter marker.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Chapter {
    pub start_position_ticks: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// What a probe of a media file found.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct MediaInfo {
    /// Jellyfin-style container name: `mkv`, `mp4`, `avi`, ...
    pub container: Option<String>,
    pub bitrate: Option<i64>,
    pub run_time_ticks: Option<i64>,
    pub streams: Vec<MediaStream>,
    pub chapters: Vec<Chapter>,
    /// Container-level tags (title, artist, album, ...), lowercased keys.
    pub tags: std::collections::BTreeMap<String, String>,
}

impl MediaInfo {
    /// Do the stream indexes look like ffprobe's? A file's streams are
    /// numbered from 0 with no repeats. Jellyfin numbered sidecar
    /// subtitles first and shifted the file's own streams up; info
    /// imported that way (before the importer renumbered) starts above 0,
    /// and its indexes point at the wrong streams or past the last one.
    #[must_use]
    pub fn stream_indexes_ok(&self) -> bool {
        let mut seen = std::collections::HashSet::new();
        self.streams.is_empty()
            || (self
                .streams
                .iter()
                .all(|s| s.index >= 0 && seen.insert(s.index))
                && self.streams.iter().any(|s| s.index == 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifted_stream_indexes() {
        let st = |index, kind: &str| MediaStream {
            index,
            kind: kind.into(),
            ..MediaStream::default()
        };
        let mut m = MediaInfo {
            streams: vec![st(0, "Video"), st(1, "Audio"), st(3, "Subtitle")],
            ..MediaInfo::default()
        };
        assert!(m.stream_indexes_ok());
        m.streams = vec![st(1, "Video"), st(2, "Audio")];
        assert!(!m.stream_indexes_ok());
        m.streams = vec![st(0, "Video"), st(0, "Audio")];
        assert!(!m.stream_indexes_ok());
        assert!(MediaInfo::default().stream_indexes_ok());
    }

    #[test]
    fn display_titles() {
        let mut v = MediaStream {
            kind: "Video".into(),
            codec: Some("hevc".into()),
            width: Some(3840),
            height: Some(2160),
            color_transfer: Some("smpte2084".into()),
            ..MediaStream::default()
        };
        v.finish();
        assert_eq!(v.display_title.as_deref(), Some("4K HEVC HDR"));
        assert_eq!(v.video_range_type.as_deref(), Some("HDR10"));

        let mut a = MediaStream {
            kind: "Audio".into(),
            codec: Some("eac3".into()),
            language: Some("eng".into()),
            channel_layout: Some("5.1(side)".into()),
            is_default: true,
            ..MediaStream::default()
        };
        a.finish();
        assert_eq!(
            a.display_title.as_deref(),
            Some("English - Dolby Digital+ - 5.1(side) - Default")
        );

        let mut s = MediaStream {
            kind: "Subtitle".into(),
            codec: Some("subrip".into()),
            language: Some("ger".into()),
            is_forced: true,
            ..MediaStream::default()
        };
        s.finish();
        assert_eq!(s.display_title.as_deref(), Some("German - Forced - SUBRIP"));
        assert!(s.is_text_subtitle_stream);

        let mut pgs = MediaStream {
            kind: "Subtitle".into(),
            codec: Some("hdmv_pgs_subtitle".into()),
            ..MediaStream::default()
        };
        pgs.finish();
        assert!(!pgs.is_text_subtitle_stream);
    }
}
